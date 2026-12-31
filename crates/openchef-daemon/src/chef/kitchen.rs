//! [`DaemonKitchen`]: what Chef needs from the daemon, over the service, router and
//! quota.

#[allow(clippy::wildcard_imports)]
use super::*;

/// The daemon's [`Kitchen`]: the router picks Chef's agent; the service and quota
/// fill the digest. The service is connected after it is built (it needs this tap).
pub(crate) struct DaemonKitchen {
    pub(crate) router: Arc<crate::router::QuotaRouter>,
    pub(crate) quota: crate::quota::Quota,
    pub(crate) service: Arc<std::sync::OnceLock<openchef_engine::service::Service>>,
    /// Where Chef's own lines go (who took over, when it continues), once it exists.
    pub(crate) chat: Arc<std::sync::OnceLock<crate::chat::Chat>>,
    /// Chef's working directory and raw log (`<home>/chef`).
    pub(crate) dir: std::path::PathBuf,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) pools: BTreeMap<String, openchef_config::Pool>,
    /// This executable, which serves Chef's tools (`openchef mcp chef`).
    pub(crate) exe: std::path::PathBuf,
    /// The OpenChef home, so the tool server finds this daemon's socket.
    pub(crate) home: std::path::PathBuf,
    /// Chef's tool-only token (D-048).
    pub(crate) token: String,
    /// Decides Chef's tool requests, in the project the user spoke about last (D-089).
    pub(crate) tools: Arc<ChefTools>,
    /// What Chef learned, for its new sessions (#334).
    pub(crate) memory: crate::memory::Memory,
}

impl DaemonKitchen {
    fn line(&self, conversation: i64, text: String, more: bool) {
        let Some(chat) = self.chat.get().cloned() else {
            return;
        };
        drop(tokio::spawn(async move {
            // The line is best effort: a conversation deleted meanwhile has no reader.
            let _said = chat.line(conversation, &text, more).await;
        }));
    }
}

impl Kitchen for DaemonKitchen {
    fn heard(&self, acting: Option<Acting>) {
        self.tools.heard(acting);
    }

    fn ask_move(
        &self,
        conversation: i64,
        question: String,
        cancel: tokio_util::sync::CancellationToken,
    ) -> BoxFuture<'static, Option<bool>> {
        let tools = Arc::clone(&self.tools);
        Box::pin(async move { tools.ask_move(conversation, question, cancel).await })
    }

    fn turn_begins(&self) {
        self.tools.copies().begins();
    }

    fn turn_ended(&self) -> BoxFuture<'static, ()> {
        let copies = Arc::clone(self.tools.copies());
        Box::pin(async move { copies.ends().await })
    }

    fn memory(&self, conversations: Vec<i64>) -> BoxFuture<'static, String> {
        let service = self.service.get().cloned();
        let memory = self.memory.clone();
        Box::pin(async move {
            let Some(s) = service else {
                return String::new();
            };
            let mut out = String::new();
            let mut projects = Vec::new();
            for id in conversations {
                out.push_str(&left_off(&s, id).await);
                if let Ok((c, _)) = s.conversation(id, 0).await
                    && !projects.contains(&c.folder)
                {
                    projects.push(c.folder);
                }
            }
            out.push_str(&memory.for_chef(&projects).await);
            out
        })
    }

    fn agent(&self) -> Result<Agent, String> {
        self.router.chef().map_err(|e| e.reason)
    }

    fn spec(
        &self,
        agent: &Agent,
        dir: Option<&std::path::Path>,
        connectors: bool,
    ) -> Result<SessionSpec, String> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| format!("create {}: {e}", self.dir.display()))?;
        // The project Chef handles (D-089); its own folder when there is none or it is
        // gone. The raw log and the MCP config with Chef's token stay in its own folder.
        let work = dir
            .filter(|d| d.is_dir())
            .map_or_else(|| self.dir.clone(), std::path::Path::to_path_buf);
        let mut env = crate::env::session_env(&self.env, self.pools.get(&agent.pool));
        if let Some(ask) = crate::qwen::ask_settings(&agent.runtime, &self.home)? {
            env = crate::sandbox::with_env(env, ask.env);
        }
        Ok(SessionSpec {
            dir: work,
            model: agent.model.clone(),
            effort: agent.effort,
            // Manual: every tool comes to `ChefTools`, which applies the user's mode
            // and the worker's rules in the project (D-089).
            mode: openchef_core::PermissionMode::Manual,
            deny_rules: openchef_runtime::INVARIANT_DENY_RULES
                .iter()
                .map(|r| (*r).to_owned())
                .collect(),
            ask_rules: Vec::new(),
            web_access: false,
            own_setup: Some(openchef_runtime::OwnSetup {
                connectors,
                after: Some(openchef_runtime::ToolHook {
                    tools: [
                        "say",
                        "approve",
                        "deny",
                        "answer",
                        "set_project",
                        "use_connectors",
                    ]
                    .map(|t| format!("{}{t}", super::actor::CHEF_TOOLS))
                    .to_vec(),
                    command: self.exe.clone(),
                    args: vec!["mcp".to_owned(), "turn-ends".to_owned()],
                }),
            }),
            env,
            approver: Arc::clone(&self.tools) as Arc<dyn openchef_runtime::Approver>,
            ask_user: Some(openchef_runtime::McpServer {
                name: openchef_api::mcp::SERVER_NAME.to_owned(),
                command: self.exe.clone(),
                args: vec!["mcp".to_owned(), "chef".to_owned()],
                env: vec![
                    (
                        openchef_config::HOME_ENV.to_owned(),
                        self.home.to_string_lossy().into_owned(),
                    ),
                    (openchef_api::CHEF_TOKEN_ENV.to_owned(), self.token.clone()),
                ],
                tool_timeout: None,
            }),
            // One log per day Chef's session starts, so `gc` can drop old ones (#252).
            log_path: Some(self.dir.join(format!(
                "raw-{}.jsonl",
                time::OffsetDateTime::now_utc().date()
            ))),
            on_spawn: None,
            confine: None,
            // Chef checks a task's work by reading its worktree (#509); its approver
            // allows reads there and refuses edits.
            read_dirs: vec![self.tools.worktrees().to_path_buf()],
        })
    }

    fn digest(
        &self,
        why: Vec<String>,
        tools: Recent,
        ended: Vec<String>,
    ) -> BoxFuture<'static, String> {
        let service = self.service.get().cloned();
        let quota = self.quota.clone();
        let router = Arc::clone(&self.router);
        let away = self.tools.user_away();
        Box::pin(async move {
            let now = time::OffsetDateTime::now_utc();
            let mut tasks = Vec::new();
            let mut pending = Vec::new();
            if let Some(s) = &service {
                let filter = openchef_store::TaskFilter {
                    active: true,
                    limit: Some(20),
                };
                let mut ids: Vec<openchef_core::TaskId> = s
                    .list(filter)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .map(|t| t.id)
                    .collect();
                for e in ended.iter().filter_map(|e| e.parse().ok()) {
                    if !ids.contains(&e) {
                        ids.push(e);
                    }
                }
                for id in ids {
                    if let Ok(d) = s.get(&id).await {
                        let calls = tools.get(id.as_str()).cloned().unwrap_or_default();
                        let merged = s.merged_into(&d.task).await;
                        let mut view = task_view(&d, &calls, merged.as_deref(), now);
                        let asked = s.open_question(&id).await.unwrap_or_default();
                        add_question(&mut view, asked.as_ref());
                        // Only a task that just ended: its answer is news once.
                        if ended.iter().any(|e| e == id.as_str()) {
                            add_outcome(&mut view, s, &d).await;
                        }
                        tasks.push(view);
                    }
                }
                let put_off = openchef_store::ApprovalFilter {
                    deferred: true,
                    limit: Some(20),
                    ..openchef_store::ApprovalFilter::default()
                };
                let deferred = s.approvals(put_off).await.unwrap_or_default();
                for v in &mut tasks {
                    add_deferred(v, &deferred);
                }
                let open = openchef_store::ApprovalFilter {
                    pending: true,
                    limit: Some(20),
                    ..openchef_store::ApprovalFilter::default()
                };
                pending = s
                    .approvals(open)
                    .await
                    .unwrap_or_default()
                    .iter()
                    .map(pending_line)
                    .collect();
            }
            let pools = quota.report(false).await.map_or_else(
                |_| Vec::new(),
                |r| {
                    r.pools
                        .iter()
                        .map(|p| {
                            let mut v = pool_view(p);
                            // D-064: what Chef may still start there.
                            v["sessions"] = serde_json::json!(format!(
                                "{}/{}",
                                router.busy(&p.state.pool),
                                router.capacity(&p.state.pool)
                            ));
                            // D-097: the user's `/model` pins win over Chef's model.
                            let pins = router.user_pins(&p.state.pool);
                            if !pins.is_empty() {
                                v["user_model_pins"] = serde_json::json!(pins);
                            }
                            if router.pool_off(&p.state.pool) {
                                v["turned_off"] = serde_json::json!(true);
                            }
                            // D-065: how much workers still lean on Chef's own pool.
                            let spare = router.spare_factor(&p.state.pool);
                            if spare < 1.0 {
                                v["spared_for_you"] = serde_json::json!(format!(
                                    "workers weighed down to {:.0} %",
                                    spare * 100.0
                                ));
                            }
                            v
                        })
                        .collect()
                },
            );
            digest(&why, away, &tasks, &pools, &pending)
        })
    }

    fn chef_pool(&self, pool: Option<String>) {
        self.router.set_chef_pool(pool);
    }

    fn room(&self, pool: &str) -> (Health, f64) {
        self.router.room(pool)
    }

    fn turned_off(&self, agent: &Agent) -> bool {
        self.router.turned_off(&agent.runtime)
    }

    fn successor(
        &self,
        leaving_pool: &str,
        preferred: Option<&str>,
    ) -> Result<Agent, (String, Option<time::OffsetDateTime>)> {
        self.router
            .chef_successor(leaving_pool, preferred)
            .map_err(|e| (e.reason, e.resume_at))
    }

    fn cheaper(&self, agent: &Agent) -> Option<Agent> {
        self.router.chef_cheaper(agent)
    }

    fn announce(&self, conversation: i64, text: String) {
        self.line(conversation, text, false);
    }

    fn answer(&self, conversation: i64, text: String) {
        let Some(chat) = self.chat.get().cloned() else {
            return;
        };
        let text: String = text.chars().take(super::MAX_SAY).collect();
        drop(tokio::spawn(async move {
            // A conversation deleted meanwhile has no reader.
            let _said = chat
                .chef_said(conversation, &text, Vec::new(), Vec::new(), None)
                .await;
        }));
    }

    fn announce_takeover(&self, conversation: i64, text: String) {
        self.line(conversation, text, true);
    }

    fn announce_task(&self, task: TaskId, otherwise: Vec<i64>, text: String) {
        let (Some(chat), Some(service)) = (self.chat.get().cloned(), self.service.get().cloned())
        else {
            return;
        };
        drop(tokio::spawn(async move {
            let own = service
                .get(&task)
                .await
                .ok()
                .and_then(|d| d.task.conversation);
            for c in own.map_or(otherwise, |c| vec![c]) {
                // Best effort, as `announce`: a deleted conversation has no reader.
                let _said = chat.line(c, &text, false).await;
            }
        }));
    }

    fn homes(&self, tasks: Vec<TaskId>) -> BoxFuture<'static, HashMap<TaskId, i64>> {
        let service = self.service.get().cloned();
        Box::pin(async move {
            let mut out = HashMap::new();
            for t in tasks {
                if let Some(s) = &service
                    && let Ok(d) = s.get(&t).await
                    && let Some(c) = d.task.conversation
                {
                    let _new = out.insert(t, c);
                }
            }
            out
        })
    }

    fn release(&self) {
        if let Some(s) = self.service.get() {
            s.release_chef_all();
        }
    }

    fn metered(&self, pool: &str, ev: &openchef_runtime::Event) {
        // The engine reports its agents' quota failures itself; Chef's are reported here.
        if let EventBody::TurnFailed(f) = &ev.body
            && matches!(
                f.kind,
                openchef_runtime::FailureKind::QuotaExhausted
                    | openchef_runtime::FailureKind::RateLimited
            )
        {
            self.quota.exhausted(pool, f.resets_at);
        }
        self.quota.metered(pool, ev.at, &ev.body);
    }

    fn moved(&self, kind: ChefMoveKind, from: &Agent, to: &Agent, why: &str) {
        let Some(service) = self.service.get().cloned() else {
            return;
        };
        let (from, to, why) = (label(from), label(to), why.to_owned());
        drop(tokio::spawn(async move {
            if let Err(e) = service.chef_moved(kind, &from, &to, &why).await {
                use std::io::Write as _;
                // The daemon log is best effort; the conversations heard the move.
                let _logged = writeln!(std::io::stderr(), "chef: move not recorded: {e}");
            }
        }));
    }
}

/// An agent as a report names it: `name (model, effort)`.
pub(super) fn label(a: &Agent) -> String {
    let model = a.model.as_deref().unwrap_or(&a.runtime);
    match a.effort {
        Some(e) => format!("{} ({model}, {e})", a.name),
        None => format!("{} ({model})", a.name),
    }
}

/// How many of a conversation's last messages a new session reads (D-089).
const MEMORY_MESSAGES: u32 = 30;
/// How far back the user's newest message is looked for: a job of hours has many of
/// Chef's own after it.
const USER_WITHIN: u32 = 500;
/// How many characters of each message it reads.
const MEMORY_CHARS: usize = 400;
/// How many of the project's latest tasks it reads.
const MEMORY_TASKS: usize = 10;

/// Adds how the task `d`, which just ended, went, and the user's own words.
async fn add_outcome(
    view: &mut serde_json::Value,
    s: &openchef_engine::service::Service,
    d: &openchef_engine::service::Detail,
) {
    let Ok(r) = s.report(&d.task.id).await else {
        return;
    };
    add_plan(view, d);
    add_answers(view, &r, DIGEST_ANSWER);
    // A session opened since does not know their language (#600).
    if let Some(words) = user_wrote(s, d.task.conversation, d.task.created_at).await {
        view["user_wrote"] = serde_json::json!(words);
    }
}

/// The start of the user's newest message in `conversation` that Chef was given: it spoke
/// there since, or the message is older than its task, which `began` then. A newer one
/// reaches it whole, and cut short here first it reads as a broken message.
pub(super) async fn user_wrote(
    s: &openchef_engine::service::Service,
    conversation: Option<i64>,
    began: time::OffsetDateTime,
) -> Option<String> {
    let (_, messages) = s.conversation(conversation?, USER_WITHIN).await.ok()?;
    let mut answered = false;
    let last = messages.iter().rev().find(|m| {
        let theirs = m.role == openchef_store::Role::User;
        answered |= !theirs;
        theirs && (answered || m.at <= began)
    })?;
    Some(short(&one_line(&last.text), 120))
}

/// Where conversation `id` left off (D-089): its last messages and its project's
/// latest tasks, bounded. Empty when there is nothing to tell or it cannot be read.
pub(super) async fn left_off(s: &openchef_engine::service::Service, id: i64) -> String {
    let Ok((conv, messages)) = s.conversation(id, MEMORY_MESSAGES).await else {
        return String::new();
    };
    let folder = conv.folder.to_string_lossy();
    let mut out = format!(
        "Where conversation {id} ({folder}) left off, before this turn (oldest first, long messages cut; a new one from the user also reaches you whole):\n"
    );
    for m in &messages {
        use std::fmt::Write as _;
        // Writing to a String cannot fail.
        let _written = writeln!(
            out,
            "- message {}, {}: {}",
            m.id,
            m.role,
            short(&m.text.lines().collect::<Vec<_>>().join(" "), MEMORY_CHARS)
        );
    }
    let filter = openchef_store::TaskFilter {
        active: false,
        limit: Some(200),
    };
    let line = |t: &openchef_core::Task| {
        format!(
            "- {} {}: {}\n",
            t.id,
            t.status,
            openchef_engine::service::title(&t.prompt)
        )
    };
    let (own, other): (Vec<_>, Vec<_>) = s
        .list(filter)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t.repo_root == conv.folder)
        .take(MEMORY_TASKS)
        .partition(|t| t.conversation == Some(id));
    if !own.is_empty() {
        out.push_str("This conversation's tasks, newest first:\n");
        out.extend(own.iter().map(line));
    }
    if !other.is_empty() {
        // D-113: a new conversation is a new start, as in Claude Code.
        out.push_str(
            "Tasks of this project's other conversations, newest first. They are not this \
             conversation's work: do not go on with them or report on them unless the user \
             asks; when they ask to continue, name what you see and ask which:\n",
        );
        out.extend(other.iter().map(line));
    }
    out.push('\n');
    out
}

/// A pending request in the digest. Chef decides its own on all of it, not on its
/// beginning; a request of the user's is one short line.
fn pending_line(a: &openchef_core::Approval) -> String {
    let whose = if a.chef { "yours" } else { "user's" };
    let on = a.task_id.as_ref().map_or_else(
        || format!("your own, conversation {}", a.conversation.unwrap_or(0)),
        |t| format!("task {t}"),
    );
    let head = format!("{} ({whose}) {on} {}: ", a.id, a.kind);
    if !a.chef {
        return one_line(&format!("{head}{}", a.summary));
    }
    let mut said = a.summary.lines().collect::<Vec<_>>().join(" ⏎ ");
    if a.kind == openchef_core::ApprovalKind::Question && !a.options.is_empty() {
        said = format!("{said} (suggested: {})", a.options.join(" / "));
    }
    format!("{head}{}", short(&said, DECIDED_ON))
}
