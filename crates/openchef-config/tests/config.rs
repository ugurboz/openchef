//! Ported from `internal/config/config_test.go` (Go reference, tag `go-reference`).

// Test helpers outside `#[test]` functions may unwrap too (AGENTS.md §5).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use std::collections::BTreeMap;

use openchef_config::{
    Config, DEFAULT_MAX_CONCURRENT, EffortProfile, Error, GlyphChoice, HOME_ENV, Layout, Memory,
    MergePolicy, Paths, Phase, PlanTier, Provider, Runtime, Strategy, default_config,
};

const VALID: &str = r#"
[pools.claude]
provider = "anthropic"
billing  = "subscription"
plan_tier = "max"

[pools.api]
provider    = "openai"
billing     = "api"
api_key_env = "OPENAI_API_KEY"
effort_profile = "economy"
max_concurrent = 4
daily_budget_usd = 10.0

[agents.opus]
runtime = "claude"
model   = "opus"
pool    = "claude"
tier    = "frontier"
effort  = "high"

[agents.gpt]
runtime = "codex"
pool    = "api"
tier    = "frontier"

[routing.implement]
strategy = "weighted"
agents   = ["opus", "gpt"]
weights  = { opus = 60, gpt = 40 }

[routing.review]
agents = ["gpt", "opus"]
"#;

fn problems(err: Error) -> Vec<String> {
    match err {
        Error::Invalid { problems, .. } => problems,
        other => panic!("want Error::Invalid, got {other:?}"),
    }
}

#[test]
fn parse_valid_applies_defaults() {
    let cfg = Config::parse(VALID).unwrap();
    let claude = &cfg.pools["claude"];
    assert_eq!(claude.max_concurrent, DEFAULT_MAX_CONCURRENT);
    assert_eq!(claude.effort_profile, EffortProfile::Auto);
    let api = &cfg.pools["api"];
    assert_eq!(
        (api.max_concurrent, api.effort_profile),
        (4, EffortProfile::Economy)
    );
    assert_eq!(cfg.routing[&Phase::Review].strategy, Strategy::Auto);
    assert_eq!(cfg.routing[&Phase::Implement].weights["opus"], 60);
}

#[test]
fn parse_rejects_unknown_keys_with_position() {
    let raw = format!(
        "{VALID}\n[agents.opus2]\nruntime = \"claude\"\npool = \"claude\"\ntier = \"fast\"\nmodel_id = \"haiku\"\n"
    );
    let err = Config::parse(&raw).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains(r#"unknown key "agents.opus2.model_id""#) && msg.contains("line "),
        "{msg}"
    );
    insta::assert_snapshot!(msg, @r#"
    invalid configuration:
      - line 39, column 1: unknown key "agents.opus2.model_id"
    "#);
}

#[test]
fn parse_reports_every_unknown_key() {
    let raw = format!("{VALID}\n[quota]\nprobe = true\n[agents.gpt2]\nruntme = \"codex\"\n");
    assert_eq!(problems(Config::parse(&raw).unwrap_err()).len(), 2);
}

#[test]
fn parse_syntax_error_has_position() {
    let err = Config::parse("[pools.claude\nprovider = 1").unwrap_err();
    assert!(matches!(err, Error::Syntax { line: 1, .. }), "{err:?}");
}

#[test]
fn wrong_value_type_has_position() {
    let err = Config::parse("[pools.p]\nprovider = 1\n").unwrap_err();
    assert!(matches!(err, Error::Syntax { line: 2, .. }), "{err:?}");
}

#[test]
fn validate_reports_every_problem() {
    let raw = r#"
[pools.p]
provider = "acme"
billing  = "api"
plan_tier = "gold"
effort_profile = "turbo"

[pools.q]
provider = "google"
billing  = "subscription"
api_key_env = "X"

[agents.a]
runtime = "windsurf"
pool    = "missing"
tier    = "ultra"
effort  = "xhigh"

[routing.deploy]
agents = []

[routing.implement]
strategy = "weighted"
agents = ["a", "a", "ghost"]
weights = { a = 0, other = 3 }

[routing.review]
agents = ["a"]
weights = { a = 1 }
"#;
    let got = problems(Config::parse(raw).unwrap_err());
    let want = [
        r#"pools.p.provider: "acme""#,
        "pools.p.api_key_env: required for api billing",
        "pools.p: an api pool needs daily_budget_usd or monthly_budget_usd",
        r#"pools.p.plan_tier: "gold""#,
        r#"pools.p.effort_profile: "turbo""#,
        "pools.q.api_key_env: only allowed",
        r#"agents.a.runtime: "windsurf""#,
        r#"agents.a.tier: "ultra""#,
        r#"agents.a.effort: "xhigh""#,
        r#"agents.a.pool: unknown pool "missing""#,
        r#"routing.deploy: "deploy" is not one of"#,
        "routing.deploy.agents: at least one agent",
        r#"routing.implement.agents: "a" listed twice"#,
        r#"routing.implement.agents: unknown agent "ghost""#,
        "routing.implement.weights.a: must be a positive integer",
        r#"routing.implement.weights: "other" is not in routing.implement.agents"#,
        r#"routing.review.weights: only used with strategy = "weighted""#,
    ];
    for fragment in want {
        assert!(
            got.iter().any(|p| p.contains(fragment)),
            "missing {fragment:?} in {got:#?}"
        );
    }
    assert_eq!(got.len(), want.len(), "{got:#?}");
}

#[test]
fn validate_empty() {
    let got = problems(Config::parse("").unwrap_err()).join("\n");
    assert!(
        got.contains("at least one pool") && got.contains("at least one agent"),
        "{got}"
    );
}

#[test]
fn weighted_needs_weights() {
    let raw = VALID.replacen("weights  = { opus = 60, gpt = 40 }", "", 1);
    let got = problems(Config::parse(&raw).unwrap_err()).join("\n");
    assert!(got.contains("weights: required"), "{got}");
}

#[test]
fn load() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.toml");
    assert!(matches!(
        Config::load(&missing),
        Err(Error::NotFound { .. })
    ));
    let path = dir.path().join("config.toml");
    std::fs::write(&path, VALID).unwrap();
    let _cfg = Config::load(&path).unwrap();
    std::fs::write(&path, "[pools.x]\nprovider = \"acme\"").unwrap();
    let err = Config::load(&path).unwrap_err();
    assert!(
        err.to_string().contains(&path.display().to_string()),
        "error should name the file: {err}"
    );
}

#[test]
fn default_round_trips() {
    let cases: [(&str, &[Runtime]); 4] = [
        ("all", &[Runtime::Claude, Runtime::Codex, Runtime::Agy]),
        ("claude only", &[Runtime::Claude]),
        ("codex only", &[Runtime::Codex]),
        ("agy only", &[Runtime::Agy]),
    ];
    let tiers = BTreeMap::from([(Runtime::Claude, PlanTier::Max)]);
    for (name, runtimes) in cases {
        let cfg = default_config(runtimes, &tiers);
        let text = cfg.to_toml().unwrap();
        assert!(
            !text.contains("[pools]\n"),
            "{name}: redundant parent table header:\n{text}"
        );
        let back = Config::parse(&text)
            .unwrap_or_else(|e| panic!("{name}: generated config does not validate: {e}\n{text}"));
        assert_eq!(back, cfg, "{name}: round trip");
        for phase in Phase::ALL {
            assert!(
                !back.routing[phase].agents.is_empty(),
                "{name}: phase {phase} has no agents"
            );
        }
    }
}

#[test]
fn default_content() {
    let cfg = default_config(
        &[Runtime::Claude, Runtime::Codex],
        &BTreeMap::from([(Runtime::Claude, PlanTier::Max)]),
    );
    assert_eq!(cfg.pools["claude"].plan_tier, Some(PlanTier::Max));
    assert_eq!(cfg.pools["chatgpt"].plan_tier, Some(PlanTier::Plus));
    assert!(
        !cfg.agents.contains_key("gemini"),
        "agy agent generated although agy is not installed"
    );
    assert_eq!(cfg.routing[&Phase::Review].agents, ["gpt", "opus"]);
    assert_eq!(cfg.routing[&Phase::Helper].agents, ["haiku", "gpt"]);
}

#[test]
fn default_toml_is_stable() {
    let cfg = default_config(
        &[Runtime::Claude, Runtime::Codex, Runtime::Agy],
        &BTreeMap::new(),
    );
    insta::assert_snapshot!(cfg.to_toml().unwrap());
}

#[test]
fn paths() {
    let dir = tempfile::tempdir().unwrap();
    let p = Paths::in_home(dir.path()).unwrap();
    assert_eq!(p.home, dir.path());
    assert_eq!(p.config, dir.path().join("config.toml"));
    assert_eq!(p.state, dir.path().join("state.db"));
    assert!(matches!(
        Paths::in_home(std::path::Path::new("")),
        Err(Error::NoHome)
    ));
    // HOME_ENV is read by `Paths::resolve`; setting it here would race other tests.
    assert_eq!(HOME_ENV, "OPENCHEF_HOME");
}

#[test]
fn ensure_dirs_and_save_are_private() {
    let dir = tempfile::tempdir().unwrap();
    let p = Paths::in_home(&dir.path().join("home")).unwrap();
    p.ensure_dirs().unwrap();
    let cfg = Config::parse(VALID).unwrap();
    cfg.save(&p.config).unwrap();
    assert_eq!(Config::load(&p.config).unwrap(), cfg);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode =
            |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&p.home), 0o700);
        assert_eq!(mode(&p.config), 0o600);
    }
}

#[test]
fn quota_switches() {
    let base = "[pools.p]\nprovider = \"anthropic\"\nbilling = \"subscription\"\n[agents.a]\nruntime = \"claude\"\npool = \"p\"\ntier = \"frontier\"\n";
    let cfg = Config::parse(base).unwrap();
    assert!(
        cfg.quota.probes_enabled(Provider::Anthropic),
        "probes are on by default (§10.2)"
    );
    let cfg = Config::parse(&format!(
        "{base}[quota]\nprobes = false\n[quota.providers]\nanthropic = true\n"
    ))
    .unwrap();
    assert!(
        !cfg.quota.probes_enabled(Provider::Anthropic),
        "global off must win"
    );
    let cfg = Config::parse(&format!("{base}[quota.providers]\nopenai = false\n")).unwrap();
    assert!(
        !cfg.quota.probes_enabled(Provider::OpenAi)
            && cfg.quota.probes_enabled(Provider::Anthropic)
    );
    assert!(
        Config::parse(&format!("{base}[quota.providers]\nmistral = false\n")).is_err(),
        "unknown provider accepted"
    );
}

#[test]
fn budgets() {
    let agent = "[agents.a]\nruntime = \"claude\"\npool = \"p\"\ntier = \"frontier\"\n";
    let ok = format!(
        "[pools.p]\nprovider = \"anthropic\"\nbilling = \"api\"\napi_key_env = \"ANTHROPIC_API_KEY\"\ndaily_budget_usd = 5\nmonthly_budget_usd = 50\n{agent}"
    );
    let cfg = Config::parse(&ok).unwrap();
    assert_eq!(
        (
            cfg.pools["p"].daily_budget_usd,
            cfg.pools["p"].monthly_budget_usd
        ),
        (Some(5.0), Some(50.0))
    );
    for bad in [
        format!(
            "[pools.p]\nprovider = \"anthropic\"\nbilling = \"subscription\"\ndaily_budget_usd = 5\n{agent}"
        ),
        format!(
            "[pools.p]\nprovider = \"anthropic\"\nbilling = \"api\"\napi_key_env = \"K\"\nmonthly_budget_usd = -1\n{agent}"
        ),
    ] {
        assert!(Config::parse(&bad).is_err(), "accepted:\n{bad}");
    }
}

#[test]
fn debate_table_and_budget() {
    use openchef_core::Importance;
    let base = "[pools.p]\nprovider = \"anthropic\"\nbilling = \"subscription\"\n[agents.a]\nruntime = \"claude\"\npool = \"p\"\ntier = \"frontier\"\n";
    let cfg = Config::parse(base).unwrap();
    assert_eq!(
        cfg.debate,
        openchef_core::Debate::default(),
        "§7.5 defaults"
    );
    assert!(
        !cfg.to_toml().unwrap().contains("[debate"),
        "defaults are not written out"
    );
    let cfg = Config::parse(&format!(
        "{base}[debate]\nmax_turns_per_task = 12\n[debate.normal]\nreview_rounds = 2\naudit = true\n[debate.high]\ncouncil_critics = 2\n"
    ))
    .unwrap();
    assert_eq!(cfg.debate.max_turns_per_task, Some(12));
    assert_eq!(cfg.debate.depth(Importance::Normal).review_rounds, 2);
    assert!(cfg.debate.depth(Importance::Normal).audit);
    let high = cfg.debate.depth(Importance::High);
    assert_eq!(
        (
            high.council_critics,
            high.council_rounds,
            high.review_rounds
        ),
        (2, 2, 2),
        "unset keys keep the table's value"
    );
    assert_eq!(
        Config::parse(&cfg.to_toml().unwrap()).unwrap(),
        cfg,
        "round trip"
    );
    let err = Config::parse(&format!(
        "{base}[debate]\nmax_turns_per_task = 0\n[debate.low]\ncouncil_critics = 1\n[debate.critical]\nreview_rounds = 9\ncouncil_rounds = -1\n"
    ))
    .unwrap_err();
    let got = problems(err);
    for want in [
        "debate.max_turns_per_task: must be positive",
        "debate.low: council_critics and council_rounds",
        "debate.critical: review_rounds: at most 5",
        "debate.critical.council_rounds: must be a non-negative integer",
    ] {
        assert!(got.iter().any(|p| p.contains(want)), "{want}: {got:?}");
    }
    assert!(
        Config::parse(&format!("{base}[debate.normal]\nreviewers = 2\n")).is_err(),
        "unknown key accepted"
    );
}

#[test]
fn tui_layout_defaults_to_grid_and_is_validated() {
    let cfg = Config::parse(VALID).unwrap();
    assert_eq!(cfg.tui.layout, Layout::Grid);
    assert!(
        !cfg.to_toml().unwrap().contains("[tui"),
        "the default is not written"
    );
    let cfg = Config::parse(&format!("{VALID}[tui]\nlayout = \"tabs\"\n")).unwrap();
    assert_eq!(cfg.tui.layout, Layout::Tabs);
    assert_eq!(
        Config::parse(&cfg.to_toml().unwrap()).unwrap().tui.layout,
        Layout::Tabs,
        "round trip"
    );
    let bad = Config::parse(&format!("{VALID}[tui]\nlayout = \"split\"\n")).unwrap_err();
    assert_eq!(
        problems(bad),
        ["tui.layout: \"split\" is not one of grid, tabs, list"]
    );
    let unknown = Config::parse(&format!("{VALID}[tui]\ntheme = \"dark\"\n")).unwrap_err();
    assert!(problems(unknown)[0].contains("unknown key \"tui.theme\""));
}

/// D-058: `[tui] glyphs` chooses the glyph set; `auto` (the default) is not written.
#[test]
fn tui_glyphs_default_to_auto_and_are_validated() {
    let cfg = Config::parse(VALID).unwrap();
    assert_eq!(cfg.tui.glyphs, GlyphChoice::Auto);
    let cfg = Config::parse(&format!("{VALID}[tui]\nglyphs = \"console\"\n")).unwrap();
    assert_eq!(cfg.tui.glyphs, GlyphChoice::Console);
    let toml = cfg.to_toml().unwrap();
    assert!(toml.contains("glyphs = \"console\""), "{toml}");
    assert_eq!(
        Config::parse(&toml).unwrap().tui.glyphs,
        GlyphChoice::Console,
        "round trip"
    );
    let unicode = Config::parse(&format!("{VALID}[tui]\nglyphs = \"unicode\"\n")).unwrap();
    assert_eq!(unicode.tui.glyphs, GlyphChoice::Unicode);
    let bad = Config::parse(&format!("{VALID}[tui]\nglyphs = \"emoji\"\n")).unwrap_err();
    assert_eq!(
        problems(bad),
        ["tui.glyphs: \"emoji\" is not one of auto, unicode, console"]
    );
}

#[test]
fn tui_statusline_command() {
    let cfg = Config::parse(&format!(
        "{VALID}[tui.statusline]\ncommand = \"~/.openchef/status.sh\"\n"
    ))
    .unwrap();
    assert_eq!(cfg.tui.statusline.as_deref(), Some("~/.openchef/status.sh"));
    let again = Config::parse(&cfg.to_toml().unwrap()).unwrap();
    assert_eq!(again.tui, cfg.tui, "round trip");
    let empty = Config::parse(&format!("{VALID}[tui.statusline]\ncommand = \" \"\n")).unwrap_err();
    assert_eq!(
        problems(empty),
        ["tui.statusline.command: must not be empty"]
    );
}

/// D-044: `[unattended]` is a known section; its rules parse and round-trip.
#[test]
fn unattended_rules_parse_and_round_trip() {
    let cfg = Config::parse(&format!(
        "{VALID}[unattended]\nroutine = [\"Bash(make test)\"]\ncritical = [\"Bash(make deploy)\"]\n"
    ))
    .unwrap();
    assert_eq!(cfg.unattended.routine, ["Bash(make test)"]);
    assert_eq!(cfg.unattended.critical, ["Bash(make deploy)"]);
    let again = Config::parse(&cfg.to_toml().unwrap()).unwrap();
    assert_eq!(again.unattended, cfg.unattended, "round trip");
}

/// D-046: `[chef]` defaults, overrides, validation and round trip.
#[test]
fn chef_settings() {
    let plain = Config::parse(VALID).unwrap();
    assert_eq!((plain.chef.heartbeat, plain.chef.stall_after), (300, 180));
    assert!(
        (plain.chef.reserve - 0.20).abs() < f64::EPSILON,
        "the last fifth is Chef's (D-063)"
    );
    let cfg = Config::parse(&format!(
        "{VALID}[chef]\nheartbeat = 600\nstall_after = 60\nreserve = 0.25\n"
    ))
    .unwrap();
    assert_eq!((cfg.chef.heartbeat, cfg.chef.stall_after), (600, 60));
    assert!((cfg.chef.reserve - 0.25).abs() < f64::EPSILON);
    let again = Config::parse(&cfg.to_toml().unwrap()).unwrap();
    assert_eq!(again.chef, cfg.chef, "round trip");
    assert!(
        !plain.to_toml().unwrap().contains("reserve"),
        "the default is not written"
    );
    let off = Config::parse(&format!("{VALID}[chef]\nenabled = false\n")).unwrap_err();
    assert_eq!(
        problems(off),
        ["chef.enabled: Chef cannot be switched off any more (D-062); delete this line"]
    );
    let bad = Config::parse(&format!("{VALID}[chef]\nheartbeat = 0\n")).unwrap_err();
    assert_eq!(
        problems(bad),
        ["chef.heartbeat: must be positive (seconds)"]
    );
    let late = Config::parse(&format!("{VALID}[chef]\ndecide_within = 900\n")).unwrap_err();
    assert_eq!(
        problems(late),
        ["chef.decide_within: must be shorter than the approval timeout (900 s)"]
    );
    for share in ["0.5", "-0.1", "nan"] {
        let bad = Config::parse(&format!("{VALID}[chef]\nreserve = {share}\n")).unwrap_err();
        assert_eq!(
            problems(bad),
            ["chef.reserve: must be a share from 0 to below 0.5"],
            "{share}"
        );
    }
}

/// D-068: `[chef] overrule_window`: 2 s by default, `0` turns it off, round trip.
#[test]
fn chef_overrule_window() {
    assert_eq!(Config::parse(VALID).unwrap().chef.overrule_window, 2);
    for (value, want) in [("0", 0), ("5", 5)] {
        let cfg = Config::parse(&format!("{VALID}[chef]\noverrule_window = {value}\n")).unwrap();
        assert_eq!(cfg.chef.overrule_window, want, "{value}");
        let again = Config::parse(&cfg.to_toml().unwrap()).unwrap();
        assert_eq!(again.chef, cfg.chef, "round trip");
    }
    let bad = Config::parse(&format!("{VALID}[chef]\noverrule_window = -1\n")).unwrap_err();
    assert_eq!(
        problems(bad),
        ["chef.overrule_window: must be a non-negative integer"]
    );
}

/// R7.O2: `[chef] auto_start` and `merge`: defaults, overrides, validation, round trip.
#[test]
fn chef_office_settings() {
    let plain = Config::parse(VALID).unwrap();
    assert!(!plain.chef.auto_start, "work waits for the user's yes");
    assert_eq!(plain.chef.merge, MergePolicy::Auto, "Chef merges by itself");
    let cfg = Config::parse(&format!(
        "{VALID}[chef]\nauto_start = true\nmerge = \"ask\"\n"
    ))
    .unwrap();
    assert!(cfg.chef.auto_start);
    assert_eq!(cfg.chef.merge, MergePolicy::Ask);
    let again = Config::parse(&cfg.to_toml().unwrap()).unwrap();
    assert_eq!(again.chef, cfg.chef, "round trip");
    let written = plain.to_toml().unwrap();
    assert!(
        !written.contains("auto_start") && !written.contains("merge"),
        "defaults not written"
    );
    assert!(
        (plain.chef.spare_below - 0.40).abs() < f64::EPSILON,
        "D-065 default"
    );
    let spare = Config::parse(&format!("{VALID}[chef]\nspare_below = 0.5\n")).unwrap();
    assert!((spare.chef.spare_below - 0.5).abs() < f64::EPSILON);
    let under = Config::parse(&format!("{VALID}[chef]\nspare_below = 0.1\n")).unwrap_err();
    assert_eq!(
        problems(under),
        ["chef.spare_below: must not be below chef.reserve"]
    );
    let bad = Config::parse(&format!("{VALID}[chef]\nmerge = \"never\"\n")).unwrap_err();
    assert_eq!(
        problems(bad),
        ["chef.merge: must be auto or ask, not \"never\""]
    );
}

/// D-049: `[workspace] roots` replaces the default project folders and round-trips.
#[test]
fn workspace_roots_default_and_round_trip() {
    let plain = Config::parse(VALID).unwrap();
    assert!(
        plain
            .workspace
            .roots
            .contains(&"~/Documents/GitHub".to_owned())
    );
    let cfg = Config::parse(&format!("{VALID}[workspace]\nroots = [\"~/work\"]\n")).unwrap();
    assert_eq!(cfg.workspace.roots, ["~/work"]);
    let again = Config::parse(&cfg.to_toml().unwrap()).unwrap();
    assert_eq!(again.workspace, cfg.workspace, "round trip");
}

/// D-055: the full-responsibility switch is off by default, round-trips, and refuses
/// critical rules it would make meaningless.
#[test]
fn full_responsibility_is_opt_in() {
    assert!(!Config::parse(VALID).unwrap().unattended.full_responsibility);
    let cfg = Config::parse(&format!(
        "{VALID}[unattended]\ni_take_full_responsibility = true\n"
    ))
    .unwrap();
    assert!(cfg.unattended.full_responsibility);
    let again = Config::parse(&cfg.to_toml().unwrap()).unwrap();
    assert_eq!(again.unattended, cfg.unattended, "round trip");
    let err = Config::parse(&format!(
        "{VALID}[unattended]\ni_take_full_responsibility = true\ncritical = [\"Bash(make deploy)\"]\n"
    ))
    .unwrap_err()
    .to_string();
    assert!(err.contains("i_take_full_responsibility"), "{err}");
}

/// D-044: a malformed `[unattended]` rule is reported when the configuration loads,
/// with the list and the position, not only when the daemon starts.
#[test]
fn bad_unattended_rules_are_refused() {
    let err = Config::parse(&format!(
        "{VALID}[unattended]\nroutine = [\"Bash(make test)\", \"Bash(\"]\ncritical = [\"Edit(\"]\n"
    ))
    .unwrap_err()
    .to_string();
    assert!(err.contains("unattended.routine[1]"), "{err}");
    assert!(err.contains("unattended.critical[0]"), "{err}");
}

#[test]
fn models_pins_parse_validate_and_round_trip() {
    use openchef_config::{Column, Pin, Target};
    let text = format!(
        "{VALID}[models]\nprofile = \"economy\"\nstrategy = \"ordered\"\n\
         [models.economy.claude]\nmodel = \"opus\"\neffort = \"low\"\n\
         [models.quality.chef]\nmodel = \"opus\"\n[models.balanced.codex]\neffort = \"auto\"\n"
    );
    let cfg = Config::parse(&text).unwrap();
    let m = &cfg.models;
    assert_eq!(m.profile, Some(EffortProfile::Economy));
    assert_eq!(m.strategy, Some(Strategy::Ordered));
    assert_eq!(
        m.pin(Column::Economy, Target::Runtime(Runtime::Claude)),
        Some(&Pin {
            model: Some("opus".into()),
            effort: Some(openchef_core::Effort::Low)
        })
    );
    assert_eq!(
        m.pin(Column::Quality, Target::Chef)
            .unwrap()
            .model
            .as_deref(),
        Some("opus")
    );
    assert_eq!(
        m.pin(Column::Balanced, Target::Runtime(Runtime::Codex)),
        None,
        "auto pins nothing"
    );
    let again = Config::parse(&cfg.to_toml().unwrap()).unwrap();
    assert_eq!(
        again
            .models
            .pin(Column::Economy, Target::Runtime(Runtime::Claude)),
        m.pin(Column::Economy, Target::Runtime(Runtime::Claude))
    );
    // #563: codex's agent names no model, so it runs any model its CLI pins; every
    // claude agent and Chef's row need an agent that names it.
    let listed = Config::parse(&format!(
        "{VALID}[models.economy.codex]\nmodel = \"gpt-6-luna\"\n"
    ))
    .unwrap();
    assert_eq!(
        listed
            .models
            .pin(Column::Economy, Target::Runtime(Runtime::Codex))
            .and_then(|p| p.model.as_deref()),
        Some("gpt-6-luna")
    );
    let bad = Config::parse(&format!(
        "{VALID}[models.economy.gemini]\neffort = \"low\"\n[models.economy.codex]\neffort = \"huge\"\n\
         [models.economy.claude]\nmodel = \"sonnet\"\n[models.economy.chef]\nmodel = \"gpt-6-luna\"\n"
    ))
    .unwrap_err();
    let mut p = problems(bad);
    p.sort();
    assert_eq!(
        p,
        [
            "models.economy.chef.model: no agent of chef has model \"gpt-6-luna\"",
            "models.economy.claude.model: no agent of claude has model \"sonnet\"",
            "models.economy.codex.effort: \"huge\" is not one of low, medium, high, max",
            "models.economy.gemini: not chef or a runtime (claude, codex, agy, opencode, cursor, acp)",
        ]
    );
}

#[test]
fn with_models_replaces_only_the_models_tables() {
    use openchef_config::{Column, Models, Pin, Target, with_models};
    let text = format!(
        "# my config\n{VALID}\n[models]\nprofile = \"quality\"\n[models.economy.claude]\nmodel = \"opus\"\n\n[tui]\n# keep me\nlayout = \"tabs\"\n"
    );
    let mut models = Models::default();
    models.pins.insert(
        (Column::Balanced, Target::Runtime(Runtime::Codex)),
        Pin {
            model: None,
            effort: Some(openchef_core::Effort::High),
        },
    );
    let out = with_models(&text, &models).unwrap();
    assert!(out.starts_with("# my config\n"));
    assert!(
        out.contains("[tui]\n# keep me\nlayout = \"tabs\"\n"),
        "{out}"
    );
    assert!(!out.contains("profile = \"quality\"") && !out.contains("[models.economy"));
    let cfg = Config::parse(&out).unwrap();
    assert_eq!(cfg.models, models);
    assert_eq!(cfg.tui.layout, Layout::Tabs);
    let cleared = with_models(&out, &Models::default()).unwrap();
    assert!(!cleared.contains("[models"));
}

/// R7.O5: a generated pool runs as many sessions at once as its plan suggests.
#[test]
fn generated_pools_follow_the_plan() {
    let plans = std::collections::BTreeMap::from([(Runtime::Claude, PlanTier::Max)]);
    let cfg = default_config(&[Runtime::Claude, Runtime::Codex], &plans);
    let sessions: Vec<(String, u32)> = cfg
        .pools
        .iter()
        .map(|(name, p)| (name.clone(), p.max_concurrent))
        .collect();
    assert_eq!(
        sessions,
        [("chatgpt".to_owned(), 2), ("claude".to_owned(), 4)],
        "Max suggests 4, Plus 2"
    );
    assert_eq!(PlanTier::Ultra.suggested_sessions(), 6);
}

/// D-067: `[sandbox] default` is normal mode unless set, and round-trips.
#[test]
fn sandbox_default_is_normal_and_round_trips() {
    let cfg = Config::parse(VALID).unwrap();
    assert!(!cfg.sandbox.default, "normal mode when missing");
    assert!(!cfg.to_toml().unwrap().contains("[sandbox"));
    let cfg = Config::parse(&format!("{VALID}[sandbox]\ndefault = true\n")).unwrap();
    assert!(cfg.sandbox.default);
    assert!(
        Config::parse(&cfg.to_toml().unwrap())
            .unwrap()
            .sandbox
            .default,
        "round trip"
    );
    assert!(Config::parse(&format!("{VALID}[sandbox]\ndefault = \"yes\"\n")).is_err());
}

/// #334: `[memory] enabled` is on unless set; the default is not written.
#[test]
fn memory_is_enabled_by_default_and_not_written() {
    let cfg = Config::parse(VALID).unwrap();
    assert!(cfg.memory.enabled, "on when missing");
    assert_eq!(cfg.memory, Memory::default());
    assert!(
        default_config(&[Runtime::Claude], &BTreeMap::new())
            .memory
            .enabled
    );
    assert!(!cfg.to_toml().unwrap().contains("[memory"));
    let explicit = Config::parse(&format!("{VALID}[memory]\nenabled = true\n")).unwrap();
    assert!(explicit.memory.enabled);
    assert!(
        !explicit.to_toml().unwrap().contains("[memory"),
        "a value equal to the default is not written"
    );
}

/// #334: `[memory] enabled = false` turns Chef's memory off and round-trips.
#[test]
fn memory_off_parses_and_round_trips() {
    let cfg = Config::parse(&format!("{VALID}[memory]\nenabled = false\n")).unwrap();
    assert!(!cfg.memory.enabled);
    let toml = cfg.to_toml().unwrap();
    assert!(toml.contains("[memory]"), "{toml}");
    assert!(toml.contains("enabled = false"), "{toml}");
    assert!(!Config::parse(&toml).unwrap().memory.enabled, "round trip");
}

/// #334: `[memory]` takes a boolean `enabled` and nothing else.
#[test]
fn memory_rejects_bad_values_and_unknown_keys() {
    assert!(Config::parse(&format!("{VALID}[memory]\nenabled = \"yes\"\n")).is_err());
    assert!(Config::parse(&format!("{VALID}[memory]\nenabled = 1\n")).is_err());
    let unknown = Config::parse(&format!("{VALID}[memory]\nlimit = 5\n")).unwrap_err();
    assert!(
        problems(unknown)[0].contains("unknown key \"memory.limit\""),
        "unknown key accepted"
    );
}
