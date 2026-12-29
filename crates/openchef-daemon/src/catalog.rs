//! The models Chef may choose for a task (D-092): each configured CLI's current models,
//! asked from the CLI at most once an hour, and the agents each CLI runs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use openchef_config::Runtime;
use openchef_config::catalog::{current, listed_models};

/// How long a CLI's listing is reused.
const FRESH: Duration = Duration::from_hours(1);
/// How long a failed listing is reused: a CLI that was slow once, or that the user signs
/// in to meanwhile, is not left without models for an hour. The open screen asks every
/// second, so a failure is kept a while too.
const FAILED_FRESH: Duration = Duration::from_mins(5);
/// How long one CLI may take to list its models.
const LIST_TIMEOUT: Duration = Duration::from_secs(20);
/// The most Chef waits for one CLI's listing, whatever holds it up (#646): the CLI's
/// own limit covers only its process, not what it leaves holding the pipe.
const LIST_CEILING: Duration = Duration::from_secs(30);

/// Lists every model of a CLI: `runtime`'s, from its executable.
pub(crate) type Lister = Arc<dyn Fn(Runtime) -> Result<Vec<String>, String> + Send + Sync>;

/// One CLI with its agents and every model it lists (or why it could not list them).
pub(crate) type Listed = (Runtime, Vec<String>, Result<Vec<String>, String>);

/// Whether a listing made `age` ago is still reused.
const fn is_fresh(age: Duration, listing: &Result<Vec<String>, String>) -> bool {
    let kept = if listing.is_ok() { FRESH } else { FAILED_FRESH };
    age.as_secs() < kept.as_secs()
}

/// Each CLI's listing, as of when it was made.
type Listings = BTreeMap<Runtime, (Instant, Result<Vec<String>, String>)>;

/// Each ACP agent's listing by agent name, as of when it was made.
type AcpListings = BTreeMap<String, (Instant, Result<Vec<String>, String>)>;

/// Lists an ACP agent's models from its handshake (D-095): the values its `model`
/// config option offers, exactly as it takes them back.
pub(crate) type AcpLister = Arc<
    dyn Fn(openchef_config::AcpCommand) -> futures_util_box::BoxFuture<Result<Vec<String>, String>>
        + Send
        + Sync,
>;

/// A boxed future, as the lister returns it.
mod futures_util_box {
    /// A boxed, sendable future.
    pub(crate) type BoxFuture<T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send>>;
}

/// An ACP agent's models, from a handshake on this machine (no prompt is sent).
pub(crate) fn system_acp_lister() -> AcpLister {
    Arc::new(|a: openchef_config::AcpCommand| {
        Box::pin(async move {
            let dir = std::env::temp_dir().join(format!("openchef-models-{}", a.id));
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let got = openchef_runtime::acp::probe(
                &a.command,
                &a.args,
                &dir,
                std::env::vars().collect(),
                LIST_TIMEOUT,
            )
            .await;
            // An empty folder left behind is harmless; the next listing reuses it.
            drop(std::fs::remove_dir_all(&dir));
            let p = got.map_err(|e| e.to_string())?;
            match (p.models.is_empty(), p.problem) {
                (false, _) => Ok(p.models),
                (true, Some(why)) => Err(why),
                (true, None) => Err("it offers no model choice".to_owned()),
            }
        })
    })
}

/// The configured agents by CLI, and what each CLI lists.
pub(crate) struct Catalog {
    agents: BTreeMap<Runtime, Vec<String>>,
    /// The ACP agents (D-095) by agent name: each lists its own models.
    acp: BTreeMap<String, openchef_config::AcpCommand>,
    acp_lister: AcpLister,
    /// A small leaf value, as `listings`: each ACP agent's listing by agent name.
    acp_listings: Mutex<AcpListings>,
    /// The model each agent is configured with, by agent name.
    own: BTreeMap<String, String>,
    /// What each agent takes in beyond text (D-096), by agent name.
    capabilities: BTreeMap<String, Vec<openchef_config::Capability>>,
    lister: Lister,
    /// A small leaf value: guards one map lookup or insert, never held across `.await`.
    listings: Mutex<Listings>,
    /// The CLIs whose listing runs in the background now (#563), so a second
    /// `settings/get` starts none. A small leaf value, as `listings`.
    reading: Mutex<BTreeSet<Runtime>>,
    /// One read of all lists at a time: a second one waits for it and finds its results.
    current: tokio::sync::Mutex<()>,
    /// How long one listing may take in all: [`LIST_CEILING`], shorter in tests.
    ceiling: Duration,
}

/// What [`Catalog::listed_now`] says of a CLI whose list is not read yet.
pub(crate) use openchef_api::LIST_READING as READING;

impl std::fmt::Debug for Catalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Catalog")
            .field("agents", &self.agents)
            .finish_non_exhaustive()
    }
}

/// Cursor CLI's models, from a handshake on this machine (D-107): called on a blocking
/// thread, as every [`Lister`] is.
fn cursor_cli_models(binary: &Path) -> Result<Vec<String>, String> {
    let dir = std::env::temp_dir().join("openchef-models-cursor");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let runtime = tokio::runtime::Handle::try_current().map_err(|e| e.to_string())?;
    let models = runtime.block_on(openchef_runtime::cursor::cli_models(
        binary,
        &dir,
        LIST_TIMEOUT,
    ));
    // A folder left behind is harmless; the next listing reuses it.
    drop(std::fs::remove_dir_all(&dir));
    models.map_err(|e| e.to_string())
}

/// The CLIs' own listings, run on this machine.
pub(crate) fn system_lister() -> Lister {
    Arc::new(|runtime: Runtime| {
        let binary = Path::new(runtime.binary());
        if runtime == Runtime::Cursor && openchef_runtime::cursor::is_cursor_cli(binary) {
            return cursor_cli_models(binary);
        }
        let path = openchef_runtime::resolve_program(binary).map_err(|e| e.to_string())?;
        listed_models(runtime, &path, &openchef_config::SystemRunner, LIST_TIMEOUT)
    })
}

impl Catalog {
    /// The catalog for `cfg`'s agents, listed by the CLIs on this machine.
    pub(crate) fn shared(cfg: &openchef_config::Config) -> Arc<Self> {
        Arc::new(Self::new(cfg, system_lister()))
    }

    /// The catalog for `cfg`'s agents.
    pub(crate) fn new(cfg: &openchef_config::Config, lister: Lister) -> Self {
        let mut agents: BTreeMap<Runtime, Vec<String>> = BTreeMap::new();
        let mut acp = BTreeMap::new();
        for (name, a) in &cfg.agents {
            match &a.acp {
                Some(command) => drop(acp.insert(name.clone(), command.clone())),
                None => agents.entry(a.runtime).or_default().push(name.clone()),
            }
        }
        let capabilities = cfg
            .agents
            .iter()
            .map(|(name, a)| (name.clone(), a.capabilities()))
            .collect();
        let own = cfg
            .agents
            .iter()
            .filter_map(|(name, a)| Some((name.clone(), a.model.clone()?)))
            .collect();
        Self {
            agents,
            own,
            acp,
            acp_lister: system_acp_lister(),
            acp_listings: Mutex::new(BTreeMap::new()),
            capabilities,
            lister,
            listings: Mutex::new(BTreeMap::new()),
            reading: Mutex::new(BTreeSet::new()),
            current: tokio::sync::Mutex::new(()),
            ceiling: LIST_CEILING,
        }
    }

    /// The same catalog giving up on a listing after `ceiling` (tests).
    #[cfg(test)]
    pub(crate) const fn with_ceiling(mut self, ceiling: Duration) -> Self {
        self.ceiling = ceiling;
        self
    }

    /// Why a listing that took longer than the ceiling is left out.
    fn too_slow(&self) -> String {
        format!(
            "it did not list its models within {}s",
            self.ceiling.as_secs()
        )
    }

    /// The same catalog listing ACP agents' models with `lister` (tests).
    #[cfg(test)]
    pub(crate) fn with_acp_lister(mut self, lister: AcpLister) -> Self {
        self.acp_lister = lister;
        self
    }

    /// What each agent takes in beyond text (D-096), for Chef: one line per agent that
    /// has anything; the others take text and code only.
    pub(crate) fn describe_capabilities(&self) -> String {
        let mut out = String::from(
            "What each agent takes in beyond text and code (give work that needs it only to an agent that has it):\n",
        );
        let mut any = false;
        for (name, caps) in self.capabilities.iter().filter(|(_, c)| !c.is_empty()) {
            any = true;
            let caps: Vec<&str> = caps.iter().map(|c| c.as_str()).collect();
            for part in [name.as_str(), ": ", &caps.join(", "), "\n"] {
                out.push_str(part);
            }
        }
        if !any {
            out.push_str("(none: every agent takes text and code only)\n");
        }
        out
    }

    /// Whether the agent `agent` pins, else the agents of the CLI Chef's `model` runs
    /// on, else any agent takes in all of `needs` (D-096); refused with the agents that
    /// do, so Chef can choose again before a task exists.
    pub(crate) fn check_needs(
        &self,
        needs: &[openchef_config::Capability],
        agent: Option<&str>,
        model: Option<&(String, String)>,
    ) -> Result<(), String> {
        if needs.is_empty() {
            return Ok(());
        }
        let fits = |name: &String| {
            self.capabilities
                .get(name)
                .is_some_and(|has| needs.iter().all(|n| has.contains(n)))
        };
        let among: Vec<String> = match (agent, model) {
            (Some(a), _) => vec![a.to_owned()],
            (None, Some((a, _))) if self.acp.contains_key(a) => vec![a.clone()],
            (None, Some((a, _))) => self
                .runtime_of(a)
                .and_then(|r| self.agents.get(&r))
                .cloned()
                .unwrap_or_default(),
            (None, None) => self.capabilities.keys().cloned().collect(),
        };
        if among.iter().any(fits) {
            return Ok(());
        }
        let what: Vec<&str> = needs.iter().map(|n| n.as_str()).collect();
        let what = what.join(", ");
        let able: Vec<&str> = self
            .capabilities
            .keys()
            .filter(|n| fits(n))
            .map(String::as_str)
            .collect();
        Err(if able.is_empty() {
            format!(
                "start_task: no configured agent takes in {what}; split the work so each part fits an agent, or tell the user"
            )
        } else {
            format!(
                "start_task: {} cannot take in {what}; choose a model of, or pin, one of: {}",
                among.join(", "),
                able.join(", ")
            )
        })
    }

    /// The CLI an agent runs on.
    pub(crate) fn runtime_of(&self, agent: &str) -> Option<Runtime> {
        if self.acp.contains_key(agent) {
            return Some(Runtime::Acp);
        }
        self.agents
            .iter()
            .find(|(_, names)| names.iter().any(|n| n == agent))
            .map(|(r, _)| *r)
    }

    /// Each configured CLI's agents and listed models (or why it could not list them),
    /// all read at once (#646), so the slowest CLI alone sets the wait.
    pub(crate) async fn current(self: &Arc<Self>) -> Vec<Listed> {
        let _one = self.current.lock().await;
        let mut reads = Vec::new();
        for (runtime, agents) in &self.agents {
            let (c, r) = (Arc::clone(self), *runtime);
            reads.push((
                r,
                agents.clone(),
                tokio::spawn(async move { c.models_of(r).await }),
            ));
        }
        for name in self.acp.keys() {
            let (c, n) = (Arc::clone(self), name.clone());
            reads.push((
                Runtime::Acp,
                vec![name.clone()],
                tokio::spawn(async move { c.acp_models_of(&n).await }),
            ));
        }
        let mut out = Vec::new();
        for (runtime, agents, read) in reads {
            let listing = read
                .await
                .unwrap_or_else(|e| Err(format!("listing models failed: {e}")));
            out.push((runtime, agents, listing));
        }
        out
    }

    /// An ACP agent's models, from a handshake at most once an hour.
    async fn acp_models_of(self: &Arc<Self>, name: &str) -> Result<Vec<String>, String> {
        let cached = self
            .acp_listings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .filter(|(at, l)| is_fresh(at.elapsed(), l))
            .map(|(_, l)| l.clone());
        if let Some(listing) = cached {
            return listing;
        }
        let Some(command) = self.acp.get(name).cloned() else {
            return Err(format!("no ACP agent named {name}"));
        };
        let listing = tokio::time::timeout(self.ceiling, (self.acp_lister)(command))
            .await
            .unwrap_or_else(|_| Err(self.too_slow()));
        drop(
            self.acp_listings
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(name.to_owned(), (Instant::now(), listing.clone())),
        );
        listing
    }

    /// `runtime`'s listing if it is fresh, a success or a failure.
    fn cached(&self, runtime: Runtime) -> Option<Result<Vec<String>, String>> {
        self.listings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&runtime)
            .filter(|(at, l)| is_fresh(at.elapsed(), l))
            .map(|(_, l)| l.clone())
    }

    /// `runtime`'s listing without waiting for the CLI (#563): the fresh one, else
    /// [`READING`] while a read starts in the background, once. A failed read is kept
    /// for [`FAILED_FRESH`], so it is not read again on every call.
    pub(crate) fn listed_now(self: &Arc<Self>, runtime: Runtime) -> Result<Vec<String>, String> {
        if let Some(listing) = self.cached(runtime) {
            return listing;
        }
        let first = self
            .reading
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(runtime);
        if first {
            let catalog = Arc::clone(self);
            // The read reports through the cache; the task needs no handle.
            drop(tokio::spawn(async move {
                let _kept = catalog.models_of(runtime).await;
                catalog
                    .reading
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&runtime);
            }));
        }
        Err(READING.to_owned())
    }

    async fn models_of(self: &Arc<Self>, runtime: Runtime) -> Result<Vec<String>, String> {
        if let Some(listing) = self.cached(runtime) {
            return listing;
        }
        let lister = Arc::clone(&self.lister);
        let read = tokio::task::spawn_blocking(move || lister(runtime));
        // A read past the ceiling goes on by itself on its thread; its result is lost.
        let listing = match tokio::time::timeout(self.ceiling, read).await {
            Ok(joined) => joined.unwrap_or_else(|e| Err(format!("listing models failed: {e}"))),
            Err(_) => Err(self.too_slow()),
        };
        self.listings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(runtime, (Instant::now(), listing.clone()));
        listing
    }

    /// The one of `agents` configured with `model`, else the first: any of them runs it.
    fn fitting(&self, agents: &[String], model: &str) -> Option<String> {
        agents
            .iter()
            .find(|a| self.own.get(*a).is_some_and(|m| m == model))
            .or_else(|| agents.first())
            .cloned()
    }

    /// Checks Chef's model for a task: on `agent`'s CLI when Chef names one, else on the
    /// CLI that lists it. An older model is allowed: the user may ask for one; Chef's own
    /// picks come from the current ones `list_models` shows. Returns the agent and the pin (`runtime:model`). A CLI that
    /// cannot list its models takes the model as given.
    ///
    /// # Errors
    ///
    /// The agent is unknown, or no configured CLI offers the model as a current one.
    pub(crate) async fn choose(
        self: &Arc<Self>,
        model: &str,
        agent: Option<&str>,
    ) -> Result<(String, String), String> {
        let current = self.current().await;
        let fits = |models: &Result<Vec<String>, String>| {
            models
                .as_ref()
                .map_or(true, |m| m.iter().any(|x| x == model))
        };
        let found = match agent {
            Some(name) => {
                let runtime = self
                    .runtime_of(name)
                    .ok_or_else(|| format!("no agent named {name}"))?;
                current
                    .iter()
                    .find(|(r, agents, models)| {
                        *r == runtime
                            && (runtime != Runtime::Acp || agents.iter().any(|a| a == name))
                            && fits(models)
                    })
                    .map(|(r, _, _)| (name.to_owned(), *r))
            }
            None => current
                .iter()
                .find(|(_, _, models)| models.as_ref().is_ok_and(|m| m.iter().any(|x| x == model)))
                .and_then(|(r, agents, _)| Some((self.fitting(agents, model)?, *r))),
        };
        let (agent, runtime) = found.ok_or_else(|| {
            format!("{model} is not a model of a configured CLI here; list_models shows them")
        })?;
        // An ACP agent's pin names the agent's own runtime (its registry id), which the
        // engine knows it by; the model is the exact value it offered.
        let prefix = self
            .acp
            .get(&agent)
            .map_or_else(|| runtime.as_str().to_owned(), |a| a.id.clone());
        Ok((agent, format!("{prefix}:{model}")))
    }
}

/// `list_models`: what Chef may choose.
pub(crate) fn describe(listed: &[Listed]) -> String {
    let mut out = String::from(
        "Current models per CLI. Pass one as model to start_task or reassign; an older version only when the user names it.\n",
    );
    for (runtime, agents, models) in listed {
        let shown = match models {
            // An ACP agent's models are its own choices, shown in full (D-095).
            Ok(m) if *runtime == Runtime::Acp => m.join(", "),
            Ok(m) => current(m).join(", "),
            Err(e) => format!("(could not list: {e}; its agents' own models apply)"),
        };
        for part in [
            runtime.as_str(),
            " (agents ",
            &agents.join(", "),
            "): ",
            &shown,
            "\n",
        ] {
            out.push_str(part);
        }
    }
    // D-097: Chef chooses each task's model by these facts, not by memory.
    let cards: std::collections::BTreeMap<String, String> = listed
        .iter()
        .filter_map(|(_, _, models)| models.as_ref().ok())
        .flat_map(|m| current(m))
        .filter_map(|m| {
            let card = openchef_config::model_cards::line(&m)?;
            Some((m, card))
        })
        .collect();
    if !cards.is_empty() {
        out.push_str("Model cards (facts from models.dev):\n");
        for (model, card) in cards {
            for part in ["- ", &model, ": ", &card, "\n"] {
                out.push_str(part);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use openchef_config::Runtime;

    use super::{Catalog, describe};

    /// D-095: an ACP agent lists its own models; Chef's pick on it is pinned under the
    /// agent's registry id with the exact value it offered (live: Qwen Code via
    /// `OpenRouter`, "…:free(openai)").
    #[tokio::test]
    async fn an_acp_agents_models_are_chosen_under_its_id() {
        let mut cfg =
            openchef_config::default_config(&[Runtime::Claude], &std::collections::BTreeMap::new());
        let found = openchef_config::acp_registry::Found {
            agent: openchef_config::acp_registry::Agent {
                id: "qwen-code".into(),
                name: "Qwen Code".into(),
                version: "1".into(),
                commands: vec!["qwen".into()],
                args: vec!["--acp".into()],
            },
            path: "/bin/qwen".into(),
        };
        openchef_config::with_acp_agents(&mut cfg, &[found]);
        let c = Arc::new(
            Catalog::new(&cfg, Arc::new(|_| Ok(vec!["opus".into()]))).with_acp_lister(Arc::new(
                |_| {
                    Box::pin(async {
                        Ok(vec![
                            "openai/gpt-oss-120b:free(openai)".to_owned(),
                            "meta/muse-ember-1.1:free(openai)".to_owned(),
                        ])
                    })
                },
            )),
        );
        let text = describe(&c.current().await);
        assert!(text.contains("acp (agents qwen-code): openai/gpt-oss-120b:free(openai), meta/muse-ember-1.1:free(openai)"), "{text}");
        assert_eq!(
            c.choose("openai/gpt-oss-120b:free(openai)", Some("qwen-code"))
                .await
                .unwrap(),
            (
                "qwen-code".to_owned(),
                "qwen-code:openai/gpt-oss-120b:free(openai)".to_owned()
            )
        );
        assert!(c.choose("gpt-1", Some("qwen-code")).await.is_err());
    }

    /// #646: a CLI that never answers costs Chef the ceiling, not its whole turn, and
    /// the other CLIs are read meanwhile, not after it.
    #[tokio::test]
    async fn a_listing_that_hangs_is_given_up_on() {
        let cfg = openchef_config::default_config(
            &[Runtime::Claude, Runtime::Codex],
            &std::collections::BTreeMap::new(),
        );
        let c = Arc::new(
            Catalog::new(
                &cfg,
                Arc::new(|r| {
                    if r == Runtime::Codex {
                        std::thread::sleep(std::time::Duration::from_secs(2));
                    }
                    Ok(vec![format!("{r:?}-model")])
                }),
            )
            .with_ceiling(std::time::Duration::from_millis(300)),
        );
        let started = std::time::Instant::now();
        let listed = c.current().await;
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        let of = |r| listed.iter().find(|(x, _, _)| *x == r).unwrap().2.clone();
        assert_eq!(of(Runtime::Claude).unwrap(), ["Claude-model"]);
        assert!(of(Runtime::Codex).unwrap_err().contains("within 0s"));
        assert!(
            c.cached(Runtime::Codex).unwrap().is_err(),
            "Chef does not wait for it again with its next call"
        );
    }

    /// A message has the lists read while Chef thinks: its `list_models` waits for that
    /// read, and runs no CLI a second time.
    #[tokio::test]
    async fn a_call_joins_the_read_that_runs() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let cfg = openchef_config::default_config(
            &[Runtime::Claude, Runtime::Codex],
            &std::collections::BTreeMap::new(),
        );
        let c = Arc::new(Catalog::new(
            &cfg,
            Arc::new(move |r| {
                counted.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(50));
                Ok(vec![format!("{r:?}-model")])
            }),
        ));
        let (first, second) = tokio::join!(c.current(), c.current());
        assert_eq!(first, second);
        assert_eq!(calls.load(Ordering::SeqCst), 2, "one read per CLI");
    }

    /// Live: agy took over 20 s once, and Chef had no Gemini model for an hour.
    #[test]
    fn a_failed_listing_is_read_again_sooner() {
        use std::time::Duration;
        let failed = Err("timed out after 20s".to_owned());
        assert!(super::is_fresh(Duration::from_mins(4), &failed));
        assert!(!super::is_fresh(Duration::from_mins(5), &failed));
        let listed = Ok(vec!["opus".to_owned()]);
        assert!(super::is_fresh(Duration::from_mins(59), &listed));
        assert!(!super::is_fresh(Duration::from_mins(60), &listed));
    }

    /// The screen asks for the list every second: a CLI that never answers is read once,
    /// not again and again, and the screen says why it has no list.
    #[tokio::test]
    async fn the_screen_reads_a_hanging_cli_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let cfg =
            openchef_config::default_config(&[Runtime::Codex], &std::collections::BTreeMap::new());
        let c = Arc::new(
            Catalog::new(&cfg, {
                let calls = Arc::clone(&calls);
                Arc::new(move |_| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    Ok(Vec::new())
                })
            })
            .with_ceiling(std::time::Duration::from_millis(50)),
        );
        let mut said = c.listed_now(Runtime::Codex);
        for _ in 0..100 {
            if said != Err(super::READING.to_owned()) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            said = c.listed_now(Runtime::Codex);
        }
        assert!(said.unwrap_err().contains("did not list its models"));
        assert!(c.listed_now(Runtime::Codex).is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1, "read once");
    }

    /// Chef names a model only: the agent configured with it takes the work, not the
    /// first of that CLI by name.
    #[tokio::test]
    async fn a_model_alone_picks_the_agent_configured_with_it() {
        let mut cfg =
            openchef_config::default_config(&[Runtime::Codex], &std::collections::BTreeMap::new());
        let mut deep = cfg.agents["gpt"].clone();
        deep.model = Some("gpt-6-sol".into());
        cfg.agents.insert("zed".into(), deep);
        let c = Arc::new(Catalog::new(
            &cfg,
            Arc::new(|_| Ok(vec!["gpt-6-luna".into(), "gpt-6-sol".into()])),
        ));
        assert_eq!(c.choose("gpt-6-sol", None).await.unwrap().0, "zed");
        assert_eq!(c.choose("gpt-6-luna", None).await.unwrap().0, "gpt");
    }

    /// D-096: Chef reads what each agent takes in beyond text.
    #[test]
    fn chef_reads_what_each_agent_takes_in() {
        let c = catalog(Arc::new(AtomicUsize::new(0)));
        let text = c.describe_capabilities();
        assert!(
            text.contains("gemini: audio, image, video, long_context"),
            "{text}"
        );
        assert!(text.contains("opus: image"), "{text}");
    }

    /// D-096: `start_task` is refused before a task exists when the pinned agent, or
    /// every agent of the chosen model's CLI, lacks what the work needs; the refusal
    /// names the agents that have it.
    #[test]
    fn start_task_needs_an_agent_that_takes_it_in() {
        use openchef_config::Capability::{Audio, Video, Web};
        let c = catalog(Arc::new(AtomicUsize::new(0)));
        assert!(c.check_needs(&[], Some("opus"), None).is_ok());
        let err = c.check_needs(&[Audio], Some("opus"), None).unwrap_err();
        assert!(err.contains("opus cannot take in audio"), "{err}");
        assert!(err.contains("gemini"), "{err}");
        let claude = ("opus".to_owned(), "claude:claude-opus-5-5".to_owned());
        assert!(c.check_needs(&[Audio], None, Some(&claude)).is_err());
        assert!(c.check_needs(&[Audio], Some("gemini"), None).is_ok());
        assert!(
            c.check_needs(&[Audio], None, None).is_ok(),
            "some agent has it"
        );
        let err = c.check_needs(&[Video, Web], None, None).unwrap_err();
        assert!(
            err.contains("no configured agent takes in video, web"),
            "{err}"
        );
    }

    fn catalog(calls: Arc<AtomicUsize>) -> Arc<Catalog> {
        let cfg = openchef_config::default_config(
            &[Runtime::Claude, Runtime::Codex, Runtime::Agy],
            &std::collections::BTreeMap::new(),
        );
        Arc::new(Catalog::new(
            &cfg,
            Arc::new(move |r: Runtime| {
                calls.fetch_add(1, Ordering::SeqCst);
                match r {
                    Runtime::Codex => Ok(vec!["gpt-6-luna".into(), "gpt-5.6-luna".into()]),
                    Runtime::Agy => Err("timed out".into()),
                    Runtime::Claude | Runtime::OpenCode | Runtime::Cursor | Runtime::Acp => {
                        Ok(vec!["opus".into(), "sonnet".into(), "haiku".into()])
                    }
                }
            }),
        ))
    }

    #[tokio::test]
    async fn chef_chooses_a_current_model_on_its_cli() {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = catalog(Arc::clone(&calls));
        assert_eq!(
            c.choose("gpt-6-luna", None).await.unwrap(),
            ("gpt".to_owned(), "codex:gpt-6-luna".to_owned())
        );
        assert_eq!(
            c.choose("sonnet", Some("opus")).await.unwrap(),
            ("opus".to_owned(), "claude:sonnet".to_owned())
        );
        assert_eq!(
            c.choose("gpt-5.6-luna", None).await.unwrap().1,
            "codex:gpt-5.6-luna",
            "an older model when the user names it"
        );
        assert!(c.choose("gpt-1", None).await.is_err(), "not listed");
        assert!(
            c.choose("gpt-6-luna", Some("opus")).await.is_err(),
            "not claude's"
        );
        assert!(c.choose("x", Some("ghost")).await.is_err());
        // agy could not list: its agent takes the model as given.
        assert_eq!(
            c.choose("gemini-9", Some("gemini")).await.unwrap(),
            ("gemini".to_owned(), "agy:gemini-9".to_owned())
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3, "listings are reused");
        let text = describe(&c.current().await);
        assert!(text.contains("codex (agents gpt): gpt-6-luna"), "{text}");
        assert!(
            text.contains("agy (agents gemini): (could not list: timed out"),
            "{text}"
        );
    }

    /// #563: `settings/get` never waits for a CLI. A list not read yet says so while
    /// one read runs in the background; a failed read is kept, not read again on every
    /// call.
    #[tokio::test]
    async fn a_listing_is_read_once_in_the_background() {
        let cfg = openchef_config::default_config(
            &[Runtime::Claude, Runtime::Codex],
            &std::collections::BTreeMap::new(),
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let c = Arc::new(Catalog::new(
            &cfg,
            Arc::new(move |r| {
                counted.fetch_add(1, Ordering::SeqCst);
                if r == Runtime::Codex {
                    Err("codex is not signed in".to_owned())
                } else {
                    Ok(vec!["opus".to_owned()])
                }
            }),
        ));
        let settled = |r: Runtime| {
            let c = Arc::clone(&c);
            async move {
                for _ in 0..1000 {
                    match c.listed_now(r) {
                        Err(e) if e == super::READING => {
                            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                        }
                        done => return done,
                    }
                }
                panic!("{r} was never listed")
            }
        };
        assert_eq!(
            c.listed_now(Runtime::Claude),
            Err(super::READING.to_owned())
        );
        assert_eq!(
            c.listed_now(Runtime::Claude),
            Err(super::READING.to_owned())
        );
        assert_eq!(settled(Runtime::Claude).await, Ok(vec!["opus".to_owned()]));
        assert_eq!(
            settled(Runtime::Codex).await,
            Err("codex is not signed in".to_owned())
        );
        for _ in 0..3 {
            assert!(c.listed_now(Runtime::Codex).is_err());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2, "one read per CLI");
    }
}
