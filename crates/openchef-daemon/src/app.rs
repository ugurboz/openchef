//! The composition root, ported from Go `internal/app/app.go`: it builds the daemon's
//! object graph (store, runtime adapters, router, engine, service, task API) from the
//! configuration. Nothing else constructs these pieces, so every other crate depends
//! only on traits and plain values.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use openchef_config::{Config, Paths, Phase};
use openchef_core::{APPROVAL_TIMEOUT, AttemptRole, Backend, PermissionMode, Task};
use openchef_engine::service::{Deps, Service};
use openchef_engine::{Agent, Config as EngineConfig, DynRuntime, Runtimes, SpecFor};
use openchef_runtime::agy::{AgyOptions, AgyRuntime};
use openchef_runtime::claude::{ClaudeOptions, ClaudeRuntime};
use openchef_runtime::codex::{CodexOptions, CodexRuntime};
use openchef_runtime::cursor::{CursorOptions, CursorRuntime};
use openchef_runtime::opencode::{OpenCodeOptions, OpenCodeRuntime};
use openchef_runtime::{McpServer, SessionSpec, WindowsShell};
use openchef_store::Store;
use time::{OffsetDateTime, UtcOffset};
use tokio_util::sync::CancellationToken;

use crate::approver::{ChefRoute, Granted, LateQueue, PolicyApprover};
use crate::awake::{KeepAwake, store_count, system_hold};
use crate::chef::{Chef, ChefTap, DaemonKitchen, Tee};
use crate::env::session_env;
use crate::memory::Memory;
use crate::notify::desktop_notifier;
use crate::policy::Policies;
use crate::quota::{
    DEFAULT_PROBE_INTERVAL, Quota, QuotaTap, Settings as QuotaSettings, budgets_for, probes_for,
    quota_methods,
};
use crate::router::QuotaRouter;
use crate::sandbox::{Sandboxes, with_env};
use crate::{Init, OnStop, Options, STOP_TIMEOUT, Services, service_methods};

/// How much longer than the approval queue an `ask_user` call may take.
const ASK_USER_GRACE: Duration = Duration::from_mins(1);

/// The service's share of [`STOP_TIMEOUT`], leaving time to close the store.
const SERVICE_STOP: Duration = Duration::from_secs(STOP_TIMEOUT.as_secs().saturating_sub(1));

// Chef stops alongside the service: its wait must end within the service's share.
const _: () = assert!(crate::chef::STOP_WAIT.as_secs() < SERVICE_STOP.as_secs());

/// The daemon's options: its [`Init`] (run while the daemon holds the lock) loads the
/// configuration, opens the store, recovers work left by a previous daemon and exposes
/// the task API. `local_offset` decides when API budgets' days and months begin; read
/// it before the async runtime starts threads, where Unix platforms can tell it
/// safely.
#[must_use]
pub fn daemon_options(
    paths: Paths,
    version: String,
    shutdown: CancellationToken,
    local_offset: UtcOffset,
) -> Options {
    let init: Init = {
        let (paths, version) = (paths.clone(), version.clone());
        Box::new(move |tokens| {
            Box::pin(async move { services(paths, version, local_offset, tokens).await })
        })
    };
    Options {
        paths,
        version,
        methods: HashMap::new(),
        on_stop: None,
        init: Some(init),
        shutdown,
    }
}

/// Hands Chef what the last daemon stopped on (D-122): the messages it had not answered
/// and the tasks it had said nothing about since they stopped or ended.
async fn answer_what_was_left(service: &Service, chef: &Chef) {
    // The daemon works without them.
    let said = crate::chat::unanswered(service).await.unwrap_or_else(|e| {
        log(&format!("read unanswered messages: {e}"));
        Vec::new()
    });
    let tasks = crate::chat::untold(service).await.unwrap_or_else(|e| {
        log(&format!("read untold tasks: {e}"));
        Vec::new()
    });
    chef.left(said, tasks).await;
}

fn log(line: &str) {
    use std::io::Write as _;
    // The daemon log is best effort.
    let _logged = writeln!(std::io::stderr(), "{line}");
}

async fn services(
    paths: Paths,
    version: String,
    offset: UtcOffset,
    tokens: crate::auth::Tokens,
) -> Result<Services, String> {
    // A missing file's error already names `openchef init`.
    let cfg = Config::load(&paths.config).map_err(|e| e.to_string())?;
    paths.ensure_dirs().map_err(|e| e.to_string())?;
    let store = Store::open(&paths.state).await.map_err(|e| e.to_string())?;
    let quota = match start_quota(&cfg, &store, offset).await {
        Ok(q) => q,
        Err(e) => return Err(close_after(store, e).await),
    };
    // Holds the machine awake while an unattended task is active (§21.1).
    let awake = KeepAwake::start(store_count(store.clone()), system_hold());
    let (service, router, chef, chat, away, failures) =
        match build(&cfg, &paths, &version, &store, &quota, tokens, &awake) {
            Ok(s) => s,
            Err(e) => {
                quota.stop().await;
                return Err(close_after(store, e).await);
            }
        };
    match service.start().await {
        Ok(0) => {}
        Ok(killed) => log(&format!(
            "killed processes left by a previous daemon: {killed}"
        )),
        Err(e) => {
            quota.stop().await;
            return Err(close_after(store, e.to_string()).await);
        }
    }
    // Recovered tasks resume without a status change.
    awake.recount().await;
    let mut methods = service_methods(service.clone());
    let ready = chef.ready();
    methods.extend(approval_methods(&service, &paths, &router, &away, ready));
    let reserve_of = Arc::clone(&router);
    methods.extend(quota_methods(
        quota.clone(),
        Arc::new(move |pool| reserve_of.chef_reserve(pool)),
    ));
    let finder = Arc::new(crate::projects::Finder::new(
        service.clone(),
        &cfg.workspace.roots,
    ));
    // One catalog: `/model` and Chef's `list_models` share its listings (#563).
    let catalog = crate::catalog::Catalog::shared(&cfg);
    let memory = Memory::new(store.clone(), Arc::clone(&router));
    let hands = crate::chef::Hands {
        finder: Some(Arc::clone(&finder)),
        chat: Some(chat.clone()),
        chef: chef.clone(),
        service: Arc::new(std::sync::OnceLock::from(service.clone())),
        notify: desktop_notifier(),
        agents: cfg.agents.keys().cloned().collect(),
        catalog: Some(Arc::clone(&catalog)),
        config_file: Some(paths.config.clone()),
        away: Some(Arc::clone(&away)),
        copies: Some(chef_copies(&paths.shadow)),
        memory: Some(memory.clone()),
        failures: failures.clone(),
    };
    methods.extend(crate::memory::memory_methods(memory, paths.config.clone()));
    methods.extend(crate::chef::chef_methods(
        chef.clone(),
        Arc::clone(&router),
        hands,
    ));
    methods.extend(crate::away::away_methods(away));
    methods.extend(crate::sandbox::system_check_methods());
    methods.extend(crate::clis::system_methods(failures));
    methods.extend(crate::chat::chat_methods(
        chat,
        on_said(chef.clone(), Arc::clone(&catalog)),
    ));
    answer_what_was_left(&service, &chef).await;
    methods.extend(crate::projects::project_methods(finder));
    methods.extend(crate::gc::start(&service, cfg.retention.days, &paths));
    methods.extend(crate::settings::settings_methods(
        router,
        chef.clone(),
        cfg.clone(),
        catalog,
        paths.config.clone(),
    ));
    let on_stop: OnStop = {
        let service = service.clone();
        Box::new(move || {
            Box::pin(async move {
                shut_down(
                    async { service.stop(SERVICE_STOP).await.map_err(|e| e.to_string()) },
                    chef.stop(),
                    awake.stop(),
                    quota.stop(),
                    async { store.close().await.map_err(|e| e.to_string()) },
                )
                .await
            })
        })
    };
    Ok(Services {
        methods,
        on_stop: Some(on_stop),
    })
}

/// Hands a message to Chef, and has the model lists read meanwhile: Chef asks for them
/// before it gives work out, and a CLI may take 20 s to answer.
fn on_said(chef: Chef, catalog: Arc<crate::catalog::Catalog>) -> crate::chat::OnSaid {
    Arc::new(move |said| {
        let (chef, catalog) = (chef.clone(), Arc::clone(&catalog));
        // What it reads is kept in the catalog; the task needs no handle.
        drop(tokio::spawn(async move { catalog.current().await }));
        Box::pin(async move { chef.said(said).await })
    })
}

/// Stops the daemon's parts. Every step runs even when stopping the service failed,
/// so the quota writer still stores its queued records (API spend) and Chef's CLI is
/// closed; only the store stays open then: runs that did not stop still use it, and
/// the process is exiting, so the database is left to the OS rather than closed under
/// them. Chef stops alongside the service, its turn being independent of the tasks'
/// runs, so the whole stays within [`STOP_TIMEOUT`].
async fn shut_down(
    service: impl Future<Output = Result<(), String>>,
    chef: impl Future<Output = ()>,
    awake: impl Future<Output = ()>,
    quota: impl Future<Output = ()>,
    close_store: impl Future<Output = Result<(), String>>,
) -> Result<(), String> {
    let (stopped, ()) = tokio::join!(service, chef);
    awake.await;
    // After the engine and Chef: their last events may still carry quota records.
    quota.await;
    stopped?;
    close_store.await
}

async fn close_after(store: Store, error: String) -> String {
    match store.close().await {
        Ok(()) => error,
        Err(e) => format!("{error}; close store: {e}"),
    }
}

/// Starts quota tracking: the probes the configuration allows, the API pools'
/// budgets, and the local day and month for them.
async fn start_quota(cfg: &Config, store: &Store, offset: UtcOffset) -> Result<Quota, String> {
    Quota::start(QuotaSettings {
        store: store.clone(),
        probes: probes_for(cfg),
        interval: DEFAULT_PROBE_INTERVAL,
        clock: Arc::new(OffsetDateTime::now_utc),
        budgets: budgets_for(cfg),
        pools: cfg.pools.keys().cloned().collect(),
        offset,
    })
    .await
}

/// The sandbox policies of this daemon's sessions.
fn sandboxes(
    cfg: &Config,
    paths: &Paths,
    policies: &Policies,
    exe: &std::path::Path,
) -> Result<Sandboxes, String> {
    Ok(Sandboxes {
        exe: exe.to_path_buf(),
        home: std::env::home_dir().ok_or("cannot locate the user's home directory")?,
        paths: paths.clone(),
        private: policies.private.clone(),
        acp: acp_commands(cfg),
    })
}

/// The ACP agents `cfg` configures (D-095): registry id → the executable it starts.
fn acp_commands(cfg: &Config) -> Arc<std::collections::BTreeMap<String, std::path::PathBuf>> {
    Arc::new(
        cfg.agents
            .values()
            .filter_map(|a| a.acp.as_ref())
            .map(|a| (a.id.clone(), a.command.clone()))
            .collect(),
    )
}

/// The router over `cfg`'s agents, told which CLI `cursor-agent` is here (D-107).
fn router(cfg: &Config, quota: &Quota, failures: crate::clis::Failures) -> Arc<QuotaRouter> {
    let cursor = std::path::Path::new(crate::sandbox::CURSOR);
    Arc::new(
        QuotaRouter::new(cfg, Arc::new(quota.clone()))
            .with_cursor_cli(openchef_runtime::cursor::is_cursor_cli(cursor))
            .with_failures(failures),
    )
}

/// The agent CLIs OpenChef drives: the native ones, and each ACP agent `cfg`
/// configures under its registry id (D-095).
fn runtimes(version: &str, cfg: &Config) -> Runtimes {
    let claude = ClaudeRuntime::new(ClaudeOptions::default());
    let codex = CodexRuntime::new(CodexOptions {
        client_version: version.to_owned(),
        ..CodexOptions::default()
    });
    let agy = AgyRuntime::new(AgyOptions {
        client_version: version.to_owned(),
        ..AgyOptions::default()
    });
    let opencode = OpenCodeRuntime::new(OpenCodeOptions {
        client_version: version.to_owned(),
        ..OpenCodeOptions::default()
    });
    let cursor = CursorRuntime::new(CursorOptions {
        client_version: version.to_owned(),
        ..CursorOptions::default()
    });
    let mut runtimes: Runtimes = HashMap::new();
    runtimes.insert("claude".into(), Arc::new(claude) as Arc<dyn DynRuntime>);
    runtimes.insert("codex".into(), Arc::new(codex) as Arc<dyn DynRuntime>);
    runtimes.insert("agy".into(), Arc::new(agy) as Arc<dyn DynRuntime>);
    runtimes.insert("opencode".into(), Arc::new(opencode) as Arc<dyn DynRuntime>);
    runtimes.insert("cursor".into(), Arc::new(cursor) as Arc<dyn DynRuntime>);
    for a in cfg.agents.values().filter_map(|a| a.acp.as_ref()) {
        let mut options = openchef_runtime::generic::GenericOptions::new(
            a.command.clone(),
            a.args.clone(),
            version.to_owned(),
        );
        let comspec = std::env::var("ComSpec").ok();
        options.shell = WindowsShell::of_agent(&a.id, comspec.as_deref());
        let runtime = openchef_runtime::generic::GenericRuntime::new(options);
        runtimes.insert(a.id.clone(), Arc::new(runtime) as Arc<dyn DynRuntime>);
    }
    runtimes
}

/// Chef's agent tools (D-089): the workers' policies and risk classes, the approval
/// queue for asking the user, and the away switch.
fn chef_tools(
    policies: &Policies,
    classes: &openchef_permissions::Classes,
    queue: &LateQueue,
    away: &Arc<crate::away::Away>,
    shadow: &std::path::Path,
) -> crate::chef::ChefTools {
    crate::chef::ChefTools::new(
        policies.clone(),
        classes.clone(),
        Arc::new(queue.clone()),
        Arc::clone(away),
        chef_copies(shadow),
    )
}

/// Chef's copies of the folders it changes (D-126), in OpenChef's shadow folder.
fn chef_copies(shadow: &std::path::Path) -> Arc<crate::chef::Copies> {
    Arc::new(crate::chef::Copies::new(
        shadow.join("chef"),
        std::env::home_dir(),
    ))
}

/// Chef over the daemon's agents (D-046); the service is connected through `cell`
/// once it exists.
fn start_chef(
    cfg: &Config,
    paths: &Paths,
    router: &Arc<QuotaRouter>,
    quota: &Quota,
    runtimes: Runtimes,
    (exe, token, tools, memory): (PathBuf, String, crate::chef::ChefTools, Memory),
    (cell, chat): (
        &Arc<std::sync::OnceLock<Service>>,
        &Arc<std::sync::OnceLock<crate::chat::Chat>>,
    ),
) -> Chef {
    Chef::start(
        Arc::new(DaemonKitchen {
            router: Arc::clone(router),
            quota: quota.clone(),
            service: Arc::clone(cell),
            chat: Arc::clone(chat),
            dir: paths.home.join(crate::policy::CHEF_DIR),
            env: std::env::vars().collect(),
            pools: cfg.pools.clone(),
            exe,
            home: paths.home.clone(),
            token,
            tools: Arc::new(tools),
            memory,
        }),
        runtimes,
        (&cfg.chef).into(),
    )
}

/// The unattended risk classes, checked once at start: a bad rule must not surface
/// only when a task is away. The daemon log warns while the user has taken full
/// responsibility (D-055).
fn unattended_classes(
    u: &openchef_config::Unattended,
) -> Result<openchef_permissions::Classes, String> {
    let mut classes = openchef_permissions::Classes::parse(&u.routine, &u.critical)
        .map_err(|e| format!("config [unattended]: {e}"))?;
    classes.full_responsibility = u.full_responsibility;
    if classes.full_responsibility {
        use std::io::Write as _;
        // The daemon log is best effort; `doctor` says it too.
        let _logged = writeln!(
            std::io::stderr(),
            "{}",
            openchef_config::FULL_RESPONSIBILITY_WARNING
        );
    }
    Ok(classes)
}

/// The approval methods: "never ask again" writes the user's settings file (D-056),
/// and what Chef allows waits for a client that shows its folder (D-068).
fn approval_methods(
    service: &Service,
    paths: &Paths,
    router: &Arc<QuotaRouter>,
    away: &Arc<crate::away::Away>,
    chef_ready: Arc<std::sync::atomic::AtomicBool>,
) -> std::collections::HashMap<String, crate::Method> {
    let attached = crate::approvals::Attached::default();
    let router = Arc::clone(router);
    service.set_overrule_window(crate::approvals::overrule_window(
        attached.clone(),
        Arc::clone(away),
        move || router.config().chef.overrule_window,
    ));
    crate::approvals::approval_methods_with(
        service.clone(),
        Some(paths.settings.clone()),
        attached,
        Some(Arc::clone(away)),
        chef_ready,
    )
}

fn build(
    cfg: &Config,
    paths: &Paths,
    version: &str,
    store: &Store,
    quota: &Quota,
    tokens: crate::auth::Tokens,
    awake: &KeepAwake,
) -> Result<Built, String> {
    // The user's away switch (D-079), one for every session and method.
    let away = Arc::new(crate::away::Away::load(&paths.home.join("away.json")));
    let runtimes = runtimes(version, cfg);
    let chef_runtimes = runtimes.clone();

    let failures = crate::clis::Failures::default();
    let router = router(cfg, quota, failures.clone());
    let policies = Policies::new(paths)?;
    let classes = unattended_classes(&cfg.unattended)?;
    let queue = LateQueue::default();
    let exe =
        std::env::current_exe().map_err(|e| format!("locate the openchef executable: {e}"))?;
    let sandboxes = sandboxes(cfg, paths, &policies, &exe)?;
    let cell = Arc::new(std::sync::OnceLock::new());
    let chat_cell = Arc::new(std::sync::OnceLock::new());
    let memory = Memory::new(store.clone(), Arc::clone(&router));
    let chef = start_chef(
        cfg,
        paths,
        &router,
        quota,
        chef_runtimes,
        (
            exe.clone(),
            tokens.chef(),
            chef_tools(&policies, &classes, &queue, &away, &paths.shadow),
            memory.clone(),
        ),
        (&cell, &chat_cell),
    );
    let session = SessionDeps {
        sandboxes: sandboxes.clone(),
        exe: exe.clone(),
        home: paths.home.clone(),
        env: std::env::vars().collect(),
        pools: cfg.pools.clone(),
        policies: policies.clone(),
        queue: queue.clone(),
        classes: classes.clone(),
        tokens,
        chef_ready: chef.ready(),
        away: Arc::clone(&away),
    };
    let spec_for = Arc::new(session).spec_for();
    let mut engine = EngineConfig::new(
        store.clone(),
        runtimes,
        Arc::clone(&router) as _,
        spec_for,
        &paths.home,
    );
    engine.verify_env = openchef_engine::verify::minimal_env(std::env::vars_os(), &[]);
    // One name for the shadows, which the policies keep private (D-049).
    engine.shadow_root.clone_from(&paths.shadow);
    engine.debate = cfg.debate.clone();
    engine.keep_finished = cfg.retention.days == 0;
    engine.prepare_sandbox = Some(sandboxes.clone().preparation());
    engine.confine_verify = Some(Arc::new(move |t: &Task| sandboxes.verify(t)));
    engine.check_verify = Some(crate::verify::check(
        &policies,
        &classes,
        Arc::new(queue.clone()),
        chef.ready(),
        Arc::clone(&away),
    ));
    engine.lessons = Some(memory.lessons());
    engine.pool_exhausted = Some({
        let q = quota.clone();
        Arc::new(move |pool: &str, until: Option<OffsetDateTime>| q.exhausted(pool, until))
    });
    let service = Service::new(Deps {
        engine,
        event_dir: paths.sessions.clone(),
        default_permissions: Some(Arc::new(move |repo| policies.default_mode(repo))),
        on_fail: Some(Arc::new(|message| {
            use std::io::Write as _;
            // The daemon log is best effort.
            let _logged = writeln!(std::io::stderr(), "event log: {message}");
        })),
        approval_timeout: None,
        chef_window: Some(std::time::Duration::from_secs(
            cfg.chef.decide_within.into(),
        )),
        notify: desktop_notifier(),
        tap: Some(Arc::new(Tee(vec![
            Arc::new(quota_tap(quota, cfg)),
            Arc::new(ChefTap(chef.clone())),
            Arc::new(crate::chef::CapacityTap(Arc::clone(&router))),
            Arc::new(awake.tap()),
            Arc::new(crate::clis::FailureTap::new(failures.clone(), cfg)),
            Arc::new(memory.tap()),
        ]))),
        sandbox_check: Some(Arc::new(|| {
            openchef_sandbox::check()
                .map(|_| ())
                .map_err(|e| e.to_string())
        })),
    })
    .map_err(|e| e.to_string())?;
    queue.set(service.clone());
    // Only this composition root sets the cell, once.
    let _first = cell.set(service.clone());
    // One stream for the chat methods and Chef's own lines (D-062).
    let chat = crate::chat::Chat::new(service.clone());
    let _first_chat = chat_cell.set(chat.clone());
    Ok((service, router, chef, chat, away, failures))
}

/// Records the quota signals of every agent's turns against its pool.
fn quota_tap(quota: &Quota, cfg: &Config) -> QuotaTap {
    QuotaTap {
        quota: quota.clone(),
        pool_of: cfg
            .agents
            .iter()
            .map(|(name, a)| (name.clone(), a.pool.clone()))
            .collect(),
    }
}

/// What [`build`] makes: the service and the parts the daemon's methods share.
type Built = (
    Service,
    Arc<QuotaRouter>,
    Chef,
    crate::chat::Chat,
    Arc<crate::away::Away>,
    crate::clis::Failures,
);

/// What every session spec is built from.
struct SessionDeps {
    /// Policies for sandboxed tasks.
    sandboxes: Sandboxes,
    /// This executable, which serves `ask_user` (`openchef mcp ask-user`).
    exe: PathBuf,
    /// The OpenChef home, passed on so the server finds this daemon's socket.
    home: PathBuf,
    /// The daemon's environment, filtered per pool.
    env: Vec<(String, String)>,
    pools: BTreeMap<String, openchef_config::Pool>,
    policies: Policies,
    /// The service's approval queue, connected once the service exists.
    queue: LateQueue,
    /// `[unattended]` rules, for unattended tasks' sessions (D-044).
    classes: openchef_permissions::Classes,
    /// Mints each task's ask-only token (D-048).
    tokens: crate::auth::Tokens,
    /// Chef takes routed requests now (D-046).
    chef_ready: Arc<std::sync::atomic::AtomicBool>,
    /// The user's away switch (D-079), read by every session at each request.
    away: Arc<crate::away::Away>,
}

/// The task as a session sees it. While the user is away a task on the host never runs
/// in `bypassPermissions` (D-085): nothing would ask and nothing would bound it, so its
/// session runs in `acceptEdits` and its requests meet the away rules. In the sandbox
/// it keeps bypass.
fn away_task(t: &Task, away: bool) -> std::borrow::Cow<'_, Task> {
    if away && t.backend == Backend::Local && t.permissions == PermissionMode::BypassPermissions {
        let mut lowered = t.clone();
        lowered.permissions = PermissionMode::AcceptEdits;
        return std::borrow::Cow::Owned(lowered);
    }
    std::borrow::Cow::Borrowed(t)
}

impl SessionDeps {
    /// The engine's [`SpecFor`]: every session's settings come from these deps.
    fn spec_for(self: Arc<Self>) -> SpecFor {
        Arc::new(
            move |t: &Task,
                  a: &Agent,
                  role: AttemptRole,
                  granted: Option<&openchef_store::Resume>,
                  approved: Option<&str>| { self.spec(t, a, role, granted, approved) },
        )
    }

    /// The session settings for an agent working on a task (the engine sets dir,
    /// model, effort, log path and `on_spawn`). The settings files are read again for
    /// every session, so edits apply to the next one; `bypassPermissions` runs only in
    /// an isolated worktree (§9.3).
    fn spec(
        &self,
        t: &Task,
        a: &Agent,
        role: AttemptRole,
        granted: Option<&openchef_store::Resume>,
        approved: Option<&str>,
    ) -> Result<SessionSpec, String> {
        let t = &*away_task(t, self.away.is_on());
        let policy = self.policies.session(t, role)?;
        let mut env = session_env(&self.env, self.pools.get(&a.pool));
        // OpenCode has no sandbox of its own: its sessions are always confined (D-090).
        let confine = if crate::sandbox::confined(t, &a.runtime) {
            let c = self.sandboxes.session(t, &a.runtime)?;
            env = with_env(env, c.env);
            Some(c.confine)
        } else {
            None
        };
        Ok(SessionSpec {
            dir: t.worktree.clone().unwrap_or_default(),
            model: None,
            effort: None,
            mode: policy.mode,
            deny_rules: policy.deny_rules,
            ask_rules: policy.ask_rules,
            web_access: false,
            own_setup: None,
            env,
            approver: Arc::new(PolicyApprover {
                queue: Arc::new(self.queue.clone()),
                eval: policy.eval,
                task: t.id.clone(),
                agent: a.name.clone(),
                unattended: self.away(t, role)?,
                switch: Some(crate::approver::AwaySwitch {
                    away: Arc::clone(&self.away),
                    classes: self.away_classifier(t)?,
                    sandboxed: t.backend == Backend::Sandbox,
                }),
                chef: Some(ChefRoute {
                    classes: self.classifier(t)?,
                    ready: Arc::clone(&self.chef_ready),
                }),
                reload: Some(self.reload(t, role)),
                granted: granted.and_then(Granted::of),
                approved_check: approved.map(str::to_owned),
            }),
            ask_user: Some(self.ask_user(t, a)),
            log_path: None,
            on_spawn: None,
            confine,
            read_dirs: Vec::new(),
        })
    }

    /// Builds the session's policy again from the settings files (D-056).
    fn reload(&self, t: &Task, role: AttemptRole) -> crate::approver::Reload {
        let policies = self.policies.clone();
        let task = t.clone();
        Arc::new(move || policies.session(&task, role).map(|p| p.eval))
    }

    /// An unattended task's classifier over its worktree (D-044), for the roles that
    /// work after plan approval; `None` when attended or still planning.
    fn away(
        &self,
        t: &Task,
        role: AttemptRole,
    ) -> Result<Option<Arc<openchef_permissions::Classifier>>, String> {
        if !t.unattended || !crate::approver::after_plan(role) {
            return Ok(None);
        }
        self.away_classifier(t).map(Some)
    }

    /// The classes requests are settled with while nobody watches: in the OS sandbox,
    /// a path outside the workspace is the sandbox's to refuse (D-081).
    fn away_classifier(&self, t: &Task) -> Result<Arc<openchef_permissions::Classifier>, String> {
        let classes = self.classifier(t)?;
        if t.backend != Backend::Sandbox {
            return Ok(classes);
        }
        Ok(Arc::new(Arc::unwrap_or_clone(classes).bounded()))
    }

    /// The task's risk classes over its worktree (D-044).
    fn classifier(&self, t: &Task) -> Result<Arc<openchef_permissions::Classifier>, String> {
        let workspace = t
            .worktree
            .as_deref()
            .ok_or_else(|| format!("task {} has no worktree yet", t.id))?;
        openchef_permissions::Classifier::new(self.classes.clone(), workspace, &self.policies.home)
            .map(Arc::new)
            .map_err(|e| e.to_string())
    }

    /// The `ask_user` MCP server for one task's agent: this executable's hidden `mcp
    /// ask-user` command, which forwards questions to the daemon's queue (D-024). The
    /// tool timeout outlasts the queue's, so the queue, not the CLI, ends a wait.
    fn ask_user(&self, t: &Task, a: &Agent) -> McpServer {
        McpServer {
            name: openchef_api::mcp::SERVER_NAME.to_owned(),
            command: self.exe.clone(),
            args: [
                "mcp",
                "ask-user",
                "--task",
                t.id.as_str(),
                "--agent",
                a.name.as_str(),
            ]
            .map(str::to_owned)
            .to_vec(),
            env: vec![
                (
                    openchef_config::HOME_ENV.to_owned(),
                    self.home.to_string_lossy().into_owned(),
                ),
                // Questions for this task only; it cannot settle a request (#45).
                (
                    openchef_api::ASK_TOKEN_ENV.to_owned(),
                    self.tokens.ask(t.id.as_str()),
                ),
            ],
            tool_timeout: Some(APPROVAL_TIMEOUT + ASK_USER_GRACE),
        }
    }
}

/// The configured agents in routing order: the implement phase's list first, then the
/// remaining agents by name.
#[must_use]
pub fn agents(cfg: &Config) -> Vec<Agent> {
    let mut order: Vec<String> = cfg
        .routing
        .get(&Phase::Implement)
        .map_or_else(Vec::new, |r| r.agents.clone());
    let rest: Vec<String> = cfg
        .agents
        .keys()
        .filter(|name| !order.contains(name))
        .cloned()
        .collect(); // a BTreeMap: already sorted by name
    order.extend(rest);
    order
        .into_iter()
        .filter_map(|name| {
            cfg.agents.get(&name).map(|a| Agent {
                runtime: a.runtime_name(),
                model: a.model.clone(),
                pool: a.pool.clone(),
                effort: a.effort,
                name,
            })
        })
        .collect()
}

#[cfg(test)]
mod overnight_e2e;

#[cfg(test)]
mod unattended_e2e;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use openchef_config::{Agent, Config, PhaseRouting, Quota, Runtime, Strategy};
    use openchef_core::{Effort, Tier};

    use super::agents;

    fn agent(runtime: Runtime, pool: &str, effort: Option<Effort>) -> Agent {
        Agent {
            runtime,
            model: None,
            pool: pool.into(),
            tier: Tier::Standard,
            effort,
            acp: None,
            capabilities: None,
        }
    }

    #[test]
    fn agents_order() {
        let mut routing = BTreeMap::new();
        routing.insert(
            openchef_config::Phase::Implement,
            PhaseRouting {
                strategy: Strategy::Ordered,
                agents: vec!["c".into(), "ghost".into()],
                weights: BTreeMap::new(),
            },
        );
        let cfg = Config {
            pools: BTreeMap::new(),
            agents: BTreeMap::from([
                ("b".to_owned(), agent(Runtime::Codex, "p2", None)),
                (
                    "a".to_owned(),
                    agent(Runtime::Claude, "p1", Some(Effort::High)),
                ),
                ("c".to_owned(), agent(Runtime::Agy, "p3", None)),
            ]),
            routing,
            quota: Quota::default(),
            debate: openchef_core::Debate::default(),
            tui: openchef_config::Tui::default(),
            models: openchef_config::Models::default(),
            unattended: openchef_config::Unattended::default(),
            workspace: openchef_config::Workspace::default(),
            chef: openchef_config::Chef::default(),
            sandbox: openchef_config::Sandbox::default(),
            retention: openchef_config::Retention::default(),
            memory: openchef_config::Memory::default(),
            clis_off: std::collections::BTreeSet::new(),
        };
        let got = agents(&cfg);
        let names: Vec<&str> = got.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["c", "a", "b"]);
        assert_eq!(got[1].effort, Some(Effort::High));
        assert_eq!(got[0].runtime, "agy");
    }

    #[test]
    fn ask_user_server() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (policies, ws) = crate::policy::tests::test_policies(dir.path(), "");
        let session = super::SessionDeps {
            sandboxes: crate::sandbox::Sandboxes {
                exe: "/bin/openchef".into(),
                home: dir.path().to_path_buf(),
                paths: openchef_config::Paths::in_home(&dir.path().join("oc"))
                    .unwrap_or_else(|e| panic!("{e}")),
                private: Vec::new(),
                acp: std::sync::Arc::default(),
            },
            exe: "/bin/openchef".into(),
            home: dir.path().join("h"),
            env: Vec::new(),
            pools: BTreeMap::new(),
            policies,
            queue: crate::approver::LateQueue::default(),
            classes: openchef_permissions::Classes::default(),
            tokens: crate::auth::Tokens::from_secret([3; 32]),
            chef_ready: std::sync::Arc::default(),
            away: std::sync::Arc::new(crate::away::Away::in_memory(
                crate::away::AwayState::default(),
            )),
        };
        let t = crate::policy::tests::test_task(&ws, openchef_core::PermissionMode::AcceptEdits);
        let a = openchef_engine::Agent {
            name: "opus".into(),
            runtime: "claude".into(),
            model: None,
            pool: "p".into(),
            effort: None,
        };
        let spec = session
            .spec(&t, &a, openchef_core::AttemptRole::Implement, None, None)
            .unwrap_or_else(|e| panic!("{e}"));
        let m = spec
            .ask_user
            .unwrap_or_else(|| panic!("no ask_user server"));
        assert_eq!(m.name, "openchef");
        assert_eq!(m.command, std::path::Path::new("/bin/openchef"));
        assert_eq!(
            m.args,
            [
                "mcp",
                "ask-user",
                "--task",
                t.id.as_str(),
                "--agent",
                "opus"
            ]
        );
        assert_eq!(m.env[0].0, openchef_config::HOME_ENV);
        let tokens = crate::auth::Tokens::from_secret([3; 32]);
        assert_eq!(
            m.env[1],
            (
                openchef_api::ASK_TOKEN_ENV.to_owned(),
                tokens.ask(t.id.as_str())
            )
        );
        assert_eq!(
            tokens.grant(&m.env[1].1),
            Some(crate::auth::Grant::Ask(t.id.to_string())),
            "the server may ask for its own task only"
        );
        assert!(
            m.tool_timeout > Some(openchef_core::APPROVAL_TIMEOUT),
            "the queue, not the CLI, ends a wait"
        );
        assert_eq!(spec.mode, openchef_core::PermissionMode::AcceptEdits);
    }

    /// D-085: while the user is away a host task's session never runs in bypass; in the
    /// sandbox, and when the user is here, the task's own mode stands.
    #[test]
    fn away_lowers_bypass_on_the_host_only() {
        use openchef_core::{Backend, PermissionMode};
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (_policies, ws) = crate::policy::tests::test_policies(dir.path(), "");
        let host = crate::policy::tests::test_task(&ws, PermissionMode::BypassPermissions);
        let mut boxed = host.clone();
        boxed.backend = Backend::Sandbox;
        let manual = crate::policy::tests::test_task(&ws, PermissionMode::Manual);
        for (t, away, want) in [
            (&host, true, PermissionMode::AcceptEdits),
            (&host, false, PermissionMode::BypassPermissions),
            (&boxed, true, PermissionMode::BypassPermissions),
            (&manual, true, PermissionMode::Manual),
        ] {
            assert_eq!(
                super::away_task(t, away).permissions,
                want,
                "{} away={away}",
                t.backend
            );
        }
    }

    /// D-044: an unattended task settles requests itself only after plan approval. The
    /// planner's and the council's requests still go to the user's queue (here not yet
    /// connected, so asking fails), the other roles' are recorded as settled (failing
    /// the same way, but as a record).
    #[tokio::test]
    async fn unattended_settling_starts_after_plan_approval() {
        use openchef_core::AttemptRole;
        use openchef_runtime::{ApprovalRequest, RequestKind, SessionRef};
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (policies, ws) = crate::policy::tests::test_policies(dir.path(), "");
        let session = super::SessionDeps {
            sandboxes: crate::sandbox::Sandboxes {
                exe: "/bin/openchef".into(),
                home: dir.path().to_path_buf(),
                paths: openchef_config::Paths::in_home(&dir.path().join("oc"))
                    .unwrap_or_else(|e| panic!("{e}")),
                private: Vec::new(),
                acp: std::sync::Arc::default(),
            },
            exe: "/bin/openchef".into(),
            home: dir.path().join("h"),
            env: Vec::new(),
            pools: BTreeMap::new(),
            policies,
            queue: crate::approver::LateQueue::default(),
            classes: openchef_permissions::Classes::default(),
            tokens: crate::auth::Tokens::from_secret([3; 32]),
            chef_ready: std::sync::Arc::default(),
            away: std::sync::Arc::new(crate::away::Away::in_memory(
                crate::away::AwayState::default(),
            )),
        };
        let mut t = crate::policy::tests::test_task(&ws, openchef_core::PermissionMode::Manual);
        t.unattended = true;
        let a = openchef_engine::Agent {
            name: "opus".into(),
            runtime: "claude".into(),
            model: None,
            pool: "p".into(),
            effort: None,
        };
        // Reading outside the workspace asks in every mode, plan mode included.
        let outside = dir.path().join("elsewhere.txt");
        let read = ApprovalRequest {
            session: SessionRef {
                runtime: "claude".into(),
                id: "s".into(),
            },
            kind: RequestKind::Tool,
            tool: "Read".into(),
            command: None,
            paths: vec![outside.to_string_lossy().into_owned()],
            description: String::new(),
            input: serde_json::Value::Null,
            raw: serde_json::Value::Null,
        };
        for (role, away) in [
            (AttemptRole::Plan, false),
            (AttemptRole::Council, false),
            (AttemptRole::Implement, true),
            (AttemptRole::Audit, true),
        ] {
            let spec = session
                .spec(&t, &a, role, None, None)
                .unwrap_or_else(|e| panic!("{role}: {e}"));
            let d = spec
                .approver
                .approve(read.clone(), tokio_util::sync::CancellationToken::new())
                .await
                .unwrap_or_else(|e| panic!("{role}: {e}"));
            let want = if away {
                "could not record this while the user is away"
            } else {
                "could not ask the user"
            };
            assert!(!d.allow && d.message.contains(want), "{role}: {d:?}");
        }
    }

    /// Records the shutdown steps that ran.
    #[derive(Clone, Default)]
    struct Steps(std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>);

    impl Steps {
        fn ran(&self, step: &'static str) {
            self.0.lock().unwrap().push(step);
        }

        fn sorted(&self) -> Vec<&'static str> {
            let mut steps = self.0.lock().unwrap().clone();
            steps.sort_unstable();
            steps
        }
    }

    #[tokio::test]
    async fn shutdown_stops_chef_and_quota_when_the_runs_do_not_stop() {
        let steps = Steps::default();
        let got = super::shut_down(
            async { Err("runs still stopping".to_owned()) },
            async { steps.ran("chef") },
            async { steps.ran("awake") },
            async { steps.ran("quota") },
            async {
                steps.ran("store");
                Ok(())
            },
        )
        .await;
        assert_eq!(got, Err("runs still stopping".to_owned()));
        // The store stays open under the runs that did not stop.
        assert_eq!(steps.sorted(), ["awake", "chef", "quota"]);
    }

    #[tokio::test]
    async fn shutdown_stops_chef_while_the_runs_stop() {
        let steps = Steps::default();
        let (chef_stopped, stopped) = tokio::sync::oneshot::channel::<()>();
        // The service finishes only once Chef has stopped: run one after the other,
        // they would wait for each other forever.
        let got = tokio::time::timeout(
            Duration::from_secs(30),
            super::shut_down(
                async { stopped.await.map_err(|e| e.to_string()) },
                async { chef_stopped.send(()).unwrap() },
                async { steps.ran("awake") },
                async { steps.ran("quota") },
                async {
                    steps.ran("store");
                    Ok(())
                },
            ),
        )
        .await;
        assert_eq!(got, Ok(Ok(())));
        assert_eq!(steps.sorted(), ["awake", "quota", "store"]);
    }
}
