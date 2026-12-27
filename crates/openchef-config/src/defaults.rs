//! The configuration `openchef init` proposes for the installed runtimes.
//!
//! Model ids are deliberately not hard-coded where they change between releases: Claude
//! Code's aliases (`opus`, `sonnet`, `haiku`) are stable; Codex and agy use their own
//! default model when `model` is `None`.

use std::collections::BTreeMap;

use openchef_core::Tier;

use crate::model::{
    Agent, Billing, Config, EffortProfile, Phase, PhaseRouting, PlanTier, Pool, Provider, Quota,
    Runtime, Strategy,
};

/// An agent `init` generates: name, model alias, tier.
type GeneratedAgent = (&'static str, Option<&'static str>, Tier);

/// The pool and agents generated for one runtime.
struct RuntimeDefaults {
    pool: &'static str,
    provider: Provider,
    billing: Billing,
    /// `None`: OpenChef does not guess it; the CLI or the user names it.
    plan_tier: Option<PlanTier>,
    agents: &'static [GeneratedAgent],
}

fn runtime_defaults(runtime: Runtime) -> Option<RuntimeDefaults> {
    Some(match runtime {
        Runtime::Claude => RuntimeDefaults {
            pool: "claude",
            provider: Provider::Anthropic,
            billing: Billing::Subscription,
            plan_tier: Some(PlanTier::Pro),
            agents: &[
                ("opus", Some("opus"), Tier::Frontier),
                ("sonnet", Some("sonnet"), Tier::Standard),
                ("haiku", Some("haiku"), Tier::Fast),
            ],
        },
        Runtime::Codex => RuntimeDefaults {
            pool: "chatgpt",
            provider: Provider::OpenAi,
            billing: Billing::Subscription,
            plan_tier: Some(PlanTier::Plus),
            agents: &[("gpt", None, Tier::Frontier)],
        },
        Runtime::Agy => RuntimeDefaults {
            pool: "google",
            provider: Provider::Google,
            billing: Billing::Subscription,
            plan_tier: Some(PlanTier::Pro),
            agents: &[("gemini", None, Tier::Frontier)],
        },
        // Cursor CLI names its plan itself (`about`); no guess is written (#575).
        Runtime::Cursor => RuntimeDefaults {
            pool: "cursor",
            provider: Provider::Cursor,
            billing: Billing::Subscription,
            plan_tier: None,
            agents: &[("grok", None, Tier::Frontier)],
        },
        // OpenCode's own free models need no account; the providers the user added to
        // OpenCode become pools of their own when setup scans them (D-090).
        Runtime::OpenCode => RuntimeDefaults {
            pool: "opencode",
            provider: Provider::OpenCode,
            billing: Billing::Free,
            plan_tier: Some(PlanTier::Free),
            agents: &[("opencode", None, Tier::Standard)],
        },
        // Added per found agent by `with_acp_agents`.
        Runtime::Acp => return None,
    })
}

/// Preferred agent order per phase; agents that were not generated are skipped.
fn phase_order(phase: Phase) -> &'static [&'static str] {
    match phase {
        Phase::Plan => &["opus", "gpt", "gemini", "grok", "opencode"],
        Phase::Implement => &["opus", "gpt", "gemini", "grok", "sonnet", "opencode"],
        Phase::Review => &["gpt", "gemini", "grok", "opus", "opencode"],
        Phase::Helper => &["haiku", "gemini", "gpt", "grok", "opencode"],
    }
}

/// Builds a configuration for `runtimes`. `plan_tiers` overrides the plan per runtime,
/// e.g. `{Claude: Max}`.
#[must_use]
pub fn default_config(runtimes: &[Runtime], plan_tiers: &BTreeMap<Runtime, PlanTier>) -> Config {
    let mut pools = BTreeMap::new();
    let mut agents = BTreeMap::new();
    for &runtime in runtimes {
        let Some(RuntimeDefaults {
            pool: pool_name,
            provider,
            billing,
            plan_tier: default_tier,
            agents: generated,
        }) = runtime_defaults(runtime)
        else {
            continue;
        };
        let tier = plan_tiers.get(&runtime).copied().or(default_tier);
        let pool = Pool {
            provider,
            billing,
            plan_tier: tier,
            // An unknown plan gets an entry plan's sessions.
            max_concurrent: tier.unwrap_or(PlanTier::Free).suggested_sessions(),
            effort_profile: EffortProfile::Auto,
            api_key_env: None,
            daily_budget_usd: None,
            monthly_budget_usd: None,
            use_while_away: false,
        };
        let _previous = pools.insert(pool_name.to_owned(), pool);
        for &(name, model, tier) in generated {
            let agent = Agent {
                runtime,
                model: model.map(str::to_owned),
                pool: pool_name.to_owned(),
                tier,
                effort: None,
                acp: None,
                capabilities: None,
            };
            let _previous = agents.insert(name.to_owned(), agent);
        }
    }
    let mut routing = BTreeMap::new();
    for &phase in Phase::ALL {
        let chosen: Vec<String> = phase_order(phase)
            .iter()
            .filter(|a| agents.contains_key(**a))
            .map(|a| (*a).to_owned())
            .collect();
        if !chosen.is_empty() {
            let _previous = routing.insert(
                phase,
                PhaseRouting {
                    strategy: Strategy::Auto,
                    agents: chosen,
                    weights: BTreeMap::new(),
                },
            );
        }
    }
    Config {
        pools,
        agents,
        routing,
        quota: Quota::default(),
        debate: openchef_core::Debate::default(),
        tui: crate::model::Tui::default(),
        models: crate::models::Models::default(),
        unattended: crate::model::Unattended::default(),
        workspace: crate::model::Workspace::default(),
        chef: crate::model::Chef::default(),
        sandbox: crate::model::Sandbox::default(),
        retention: crate::model::Retention::default(),
        memory: crate::model::Memory::default(),
        clis_off: std::collections::BTreeSet::new(),
    }
}

/// Adds every ACP agent found here (D-095) to `config`: each on a pool of its own
/// (its own account, quota not measured, one session at a time until it is known) and
/// last in every phase, so the native CLIs, whose quota OpenChef reads, go first. An
/// id the configuration already names is left as it is.
pub fn with_acp_agents(config: &mut Config, found: &[crate::acp_registry::Found]) {
    for f in found {
        let id = f.agent.id.clone();
        if config.agents.contains_key(&id) || config.pools.contains_key(&id) {
            continue;
        }
        let pool = Pool {
            provider: Provider::Acp,
            billing: Billing::Subscription,
            plan_tier: None,
            max_concurrent: 1,
            effort_profile: EffortProfile::Auto,
            api_key_env: None,
            daily_budget_usd: None,
            monthly_budget_usd: None,
            use_while_away: false,
        };
        let _previous = config.pools.insert(id.clone(), pool);
        let agent = Agent {
            runtime: Runtime::Acp,
            model: None,
            pool: id.clone(),
            tier: Tier::Standard,
            effort: None,
            acp: Some(crate::model::AcpCommand {
                id: id.clone(),
                command: f.path.clone(),
                args: f.agent.args.clone(),
                confined_only: false,
            }),
            capabilities: None,
        };
        let _previous = config.agents.insert(id.clone(), agent);
        // With no native CLI there are no phases yet: each gets one.
        for &phase in Phase::ALL {
            config
                .routing
                .entry(phase)
                .or_insert_with(|| PhaseRouting {
                    strategy: Strategy::Auto,
                    agents: Vec::new(),
                    weights: BTreeMap::new(),
                })
                .agents
                .push(id.clone());
        }
    }
}

#[cfg(test)]
mod acp_tests {
    use std::collections::BTreeMap;

    use super::{default_config, with_acp_agents};
    use crate::acp_registry::{Agent as RegistryAgent, Found};
    use crate::{Config, Runtime};

    fn found(id: &str, command: &str, args: &[&str]) -> Found {
        Found {
            agent: RegistryAgent {
                id: id.into(),
                name: id.into(),
                version: "1".into(),
                commands: vec![command.into()],
                args: args.iter().map(|a| (*a).to_owned()).collect(),
            },
            path: format!("/bin/{command}").into(),
        }
    }

    /// D-095/D-096: an ACP agent's card follows what its handshake says its prompts take
    /// in (audio, image) and keeps the rest of its default; a card that matches the
    /// default stays unset.
    #[test]
    fn acp_handshake_sets_audio_and_image() {
        use crate::Capability::{Audio, Image, LongContext, Video};
        let mut cfg = default_config(&[], &BTreeMap::new());
        with_acp_agents(
            &mut cfg,
            &[
                found("qwen-code", "qwen", &["--acp"]),
                found("gemini", "gemini", &["--experimental-acp"]),
                found("goose", "goose", &["acp"]),
            ],
        );
        let agent = |cfg: &mut Config, id: &str| cfg.agents.get_mut(id).unwrap().clone();
        let mut qwen = agent(&mut cfg, "qwen-code");
        qwen.with_prompt_capabilities(false, true);
        assert_eq!(qwen.capabilities, None, "matches the default");
        qwen.with_prompt_capabilities(true, true);
        assert_eq!(qwen.capabilities(), [Audio, Image]);
        let mut gemini = agent(&mut cfg, "gemini");
        gemini.with_prompt_capabilities(false, true);
        assert_eq!(gemini.capabilities(), [Video, LongContext, Image]);
        let mut goose = agent(&mut cfg, "goose");
        goose.with_prompt_capabilities(false, false);
        assert_eq!(goose.capabilities, None);
        goose.with_prompt_capabilities(false, true);
        assert_eq!(goose.capabilities(), [Image]);
    }

    /// #575: Cursor's plan is never guessed; the plan its CLI names, or --plan, is kept.
    #[test]
    fn cursor_plan_is_not_guessed() {
        let cfg = default_config(&[Runtime::Cursor], &BTreeMap::new());
        let pool = &cfg.pools["cursor"];
        assert_eq!((pool.plan_tier, pool.max_concurrent), (None, 2));
        let text = cfg.to_toml().unwrap();
        assert!(!text.contains("plan_tier"), "{text}");
        assert_eq!(Config::parse(&text).unwrap().pools["cursor"], *pool);
        let named = BTreeMap::from([(Runtime::Cursor, crate::PlanTier::Ultra)]);
        let cfg = default_config(&[Runtime::Cursor], &named);
        assert_eq!(cfg.pools["cursor"].plan_tier, Some(crate::PlanTier::Ultra));
    }

    /// D-095: a found ACP agent gets its own pool and comes last in every phase; the
    /// result parses back, alone too.
    #[test]
    fn acp_agents_join_the_config() {
        let mut cfg = default_config(&[Runtime::Claude], &BTreeMap::new());
        with_acp_agents(&mut cfg, &[found("qwen-code", "qwen", &["--acp"])]);
        let qwen = &cfg.agents["qwen-code"];
        assert_eq!(
            (
                qwen.runtime,
                qwen.runtime_name().as_str(),
                qwen.pool.as_str()
            ),
            (Runtime::Acp, "qwen-code", "qwen-code")
        );
        for routing in cfg.routing.values() {
            assert_eq!(routing.agents.last().map(String::as_str), Some("qwen-code"));
        }
        let back = Config::parse(&cfg.to_toml().unwrap()).unwrap();
        assert_eq!(back.agents["qwen-code"], *qwen);
        // D-102: an agent with no asking mode keeps that through the file.
        let mut own = cfg.clone();
        own.agents
            .get_mut("qwen-code")
            .unwrap()
            .acp
            .as_mut()
            .unwrap()
            .confined_only = true;
        let text = own.to_toml().unwrap();
        assert!(text.contains("confined_only = true"), "{text}");
        assert_eq!(
            Config::parse(&text).unwrap().agents["qwen-code"],
            own.agents["qwen-code"]
        );

        let mut alone = default_config(&[], &BTreeMap::new());
        with_acp_agents(&mut alone, &[found("goose", "goose", &["acp"])]);
        assert!(Config::parse(&alone.to_toml().unwrap()).is_ok());
    }

    /// An `acp` agent needs its table; another runtime may not have one; an id may not
    /// take a native runtime's name.
    #[test]
    fn acp_tables_are_validated() {
        let base = "[pools.p]\nprovider = \"acp\"\nbilling = \"subscription\"\n\
                    [routing.implement]\nagents = [\"a\"]\n[agents.a]\npool = \"p\"\ntier = \"standard\"\n";
        let bad = |rest: &str| {
            Config::parse(&format!("{base}{rest}"))
                .unwrap_err()
                .to_string()
        };
        assert!(bad("runtime = \"acp\"\n").contains("an acp agent needs id and command"));
        assert!(
            bad("runtime = \"claude\"\n[agents.a.acp]\nid = \"x\"\ncommand = \"x\"\n")
                .contains("only an agent with runtime")
        );
        assert!(
            bad("runtime = \"acp\"\n[agents.a.acp]\nid = \"codex\"\ncommand = \"codex\"\n")
                .contains("cannot name an acp agent")
        );
        assert!(
            Config::parse(&format!(
                "{base}runtime = \"acp\"\n[agents.a.acp]\nid = \"kiro\"\ncommand = \"/bin/kiro-cli\"\nargs = [\"acp\"]\n"
            ))
            .is_ok()
        );
    }
}

#[cfg(test)]
mod capability_tests {
    use std::collections::BTreeMap;

    use super::default_config;
    use crate::{Capability, Config, Runtime};

    /// D-096: an agent takes in what its CLI is known for unless the config says
    /// otherwise; a configured list round-trips and an unknown capability is refused.
    #[test]
    fn capabilities_default_and_configure() {
        let mut cfg = default_config(&[Runtime::Claude, Runtime::Agy], &BTreeMap::new());
        assert!(
            cfg.agents["gemini"]
                .capabilities()
                .contains(&Capability::Audio)
        );
        assert!(
            !cfg.agents["opus"]
                .capabilities()
                .contains(&Capability::Audio)
        );
        cfg.agents.get_mut("opus").unwrap().capabilities =
            Some(vec![Capability::Image, Capability::Web]);
        let text = cfg.to_toml().unwrap();
        assert!(
            text.contains("capabilities = [\"image\", \"web\"]"),
            "{text}"
        );
        let back = Config::parse(&text).unwrap();
        assert_eq!(
            back.agents["opus"].capabilities(),
            [Capability::Image, Capability::Web]
        );
        assert!(
            back.agents["gemini"].capabilities.is_none(),
            "defaults are not written"
        );
        let bad = text.replace("\"web\"]", "\"smell\"]");
        assert!(
            Config::parse(&bad)
                .unwrap_err()
                .to_string()
                .contains("capabilities")
        );
    }
}
