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
    plan_tier: PlanTier,
    agents: &'static [GeneratedAgent],
}

fn runtime_defaults(runtime: Runtime) -> RuntimeDefaults {
    match runtime {
        Runtime::Claude => RuntimeDefaults {
            pool: "claude",
            provider: Provider::Anthropic,
            billing: Billing::Subscription,
            plan_tier: PlanTier::Pro,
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
            plan_tier: PlanTier::Plus,
            agents: &[("gpt", None, Tier::Frontier)],
        },
        Runtime::Agy => RuntimeDefaults {
            pool: "google",
            provider: Provider::Google,
            billing: Billing::Subscription,
            plan_tier: PlanTier::Pro,
            agents: &[("gemini", None, Tier::Frontier)],
        },
        // OpenCode's own free models need no account; the providers the user added to
        // OpenCode become pools of their own when setup scans them (D-090).
        Runtime::Cursor => RuntimeDefaults {
            pool: "cursor",
            provider: Provider::Cursor,
            billing: Billing::Subscription,
            plan_tier: PlanTier::Pro,
            agents: &[("grok", None, Tier::Frontier)],
        },
        Runtime::OpenCode => RuntimeDefaults {
            pool: "opencode",
            provider: Provider::OpenCode,
            billing: Billing::Free,
            plan_tier: PlanTier::Free,
            agents: &[("opencode", None, Tier::Standard)],
        },
    }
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
        let RuntimeDefaults {
            pool: pool_name,
            provider,
            billing,
            plan_tier: default_tier,
            agents: generated,
        } = runtime_defaults(runtime);
        let tier = plan_tiers.get(&runtime).copied().unwrap_or(default_tier);
        let pool = Pool {
            provider,
            billing,
            plan_tier: Some(tier),
            max_concurrent: tier.suggested_sessions(),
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
    }
}
