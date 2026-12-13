//! The models Chef may choose for a task (D-092): each configured CLI's current models,
//! asked from the CLI at most once an hour, and the agents each CLI runs.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use openchef_config::Runtime;
use openchef_config::catalog::{current, listed_models};

/// How long a CLI's listing is reused.
const FRESH: Duration = Duration::from_hours(1);
/// How long one CLI may take to list its models.
const LIST_TIMEOUT: Duration = Duration::from_secs(20);

/// Lists every model of a CLI: `runtime`'s, from its executable.
pub(crate) type Lister = Arc<dyn Fn(Runtime) -> Result<Vec<String>, String> + Send + Sync>;

/// One CLI with its agents and every model it lists (or why it could not list them).
pub(crate) type Listed = (Runtime, Vec<String>, Result<Vec<String>, String>);

/// Each CLI's listing, as of when it was made.
type Listings = BTreeMap<Runtime, (Instant, Result<Vec<String>, String>)>;

/// The configured agents by CLI, and what each CLI lists.
pub(crate) struct Catalog {
    agents: BTreeMap<Runtime, Vec<String>>,
    /// What each agent takes in beyond text (D-096), by agent name.
    capabilities: BTreeMap<String, Vec<openchef_config::Capability>>,
    lister: Lister,
    /// A small leaf value: guards one map lookup or insert, never held across `.await`.
    listings: Mutex<Listings>,
}

impl std::fmt::Debug for Catalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Catalog")
            .field("agents", &self.agents)
            .finish_non_exhaustive()
    }
}

/// The CLIs' own listings, run on this machine.
pub(crate) fn system_lister() -> Lister {
    Arc::new(|runtime: Runtime| {
        let path = openchef_runtime::resolve_program(Path::new(runtime.binary()))
            .map_err(|e| e.to_string())?;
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
        for (name, a) in &cfg.agents {
            agents.entry(a.runtime).or_default().push(name.clone());
        }
        let capabilities = cfg
            .agents
            .iter()
            .map(|(name, a)| (name.clone(), a.capabilities()))
            .collect();
        Self {
            agents,
            capabilities,
            lister,
            listings: Mutex::new(BTreeMap::new()),
        }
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

    /// The CLI an agent runs on.
    pub(crate) fn runtime_of(&self, agent: &str) -> Option<Runtime> {
        self.agents
            .iter()
            .find(|(_, names)| names.iter().any(|n| n == agent))
            .map(|(r, _)| *r)
    }

    /// Each configured CLI's agents and listed models (or why it could not list them).
    pub(crate) async fn current(self: &Arc<Self>) -> Vec<Listed> {
        let mut out = Vec::new();
        for (runtime, agents) in &self.agents {
            out.push((*runtime, agents.clone(), self.models_of(*runtime).await));
        }
        out
    }

    async fn models_of(self: &Arc<Self>, runtime: Runtime) -> Result<Vec<String>, String> {
        let cached = self
            .listings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&runtime)
            .filter(|(at, _)| at.elapsed() < FRESH)
            .map(|(_, l)| l.clone());
        if let Some(listing) = cached {
            return listing;
        }
        let lister = Arc::clone(&self.lister);
        let listing = tokio::task::spawn_blocking(move || lister(runtime))
            .await
            .unwrap_or_else(|e| Err(format!("listing models failed: {e}")));
        self.listings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(runtime, (Instant::now(), listing.clone()));
        listing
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
                    .find(|(r, _, models)| *r == runtime && fits(models))
                    .map(|(r, _, _)| (name.to_owned(), *r))
            }
            None => current
                .iter()
                .find(|(_, _, models)| models.as_ref().is_ok_and(|m| m.iter().any(|x| x == model)))
                .and_then(|(r, agents, _)| agents.first().map(|a| (a.clone(), *r))),
        };
        let (agent, runtime) = found.ok_or_else(|| {
            format!("{model} is not a model of a configured CLI here; list_models shows them")
        })?;
        Ok((agent, format!("{}:{model}", runtime.as_str())))
    }
}

/// `list_models`: what Chef may choose.
pub(crate) fn describe(listed: &[Listed]) -> String {
    let mut out = String::from(
        "Current models per CLI. Pass one as model to start_task or reassign; an older version only when the user names it.\n",
    );
    for (runtime, agents, models) in listed {
        let shown = match models {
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
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use openchef_config::Runtime;

    use super::{Catalog, describe};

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
}
