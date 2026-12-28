//! Ported from `internal/cli/doctor_init_test.go` and `cli_test.go` (Go reference), run
//! through `openchef_cli::run` with fake agent CLIs and a temporary home.

// Test helpers outside `#[test]` functions may unwrap too (AGENTS.md §5).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use openchef_cli::{Deps, exit, run};
use openchef_config::{CommandOutput, Config, Detector, Paths, PlanTier, Provider, Runner};

/// Fake CLIs: `installed` are on PATH; `logged_in` report a login.
struct FakeCli {
    logged_in: Vec<&'static str>,
}

impl Runner for FakeCli {
    fn run(
        &self,
        program: &Path,
        args: &[&str],
        _timeout: Duration,
    ) -> Result<CommandOutput, String> {
        let bin = program.file_name().unwrap().to_string_lossy().into_owned();
        let logged_in = self.logged_in.contains(&bin.as_str());
        let ok = |s: &str| {
            Ok(CommandOutput {
                stdout: s.into(),
                stderr: Vec::new(),
                code: 0,
            })
        };
        let fail = |s: &str| {
            Ok(CommandOutput {
                stdout: s.into(),
                stderr: Vec::new(),
                code: 1,
            })
        };
        match args.join(" ").as_str() {
            "--version" => ok("1.0.0"),
            "auth status" if logged_in => ok(r#"{"loggedIn":true,"authMethod":"claude.ai"}"#),
            "auth status" => fail(r#"{"loggedIn":false}"#),
            "login status" if logged_in => ok("Logged in using ChatGPT"),
            "login status" => fail("Not logged in"),
            other => Err(format!("unexpected command {other}")),
        }
    }
}

struct Env {
    deps: Deps,
    paths: Paths,
    _dir: tempfile::TempDir,
}

fn fake_env(installed: &[&'static str], logged_in: &[&'static str]) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let installed: Vec<&'static str> = installed.to_vec();
    let detector = Detector::new(
        move |bin| {
            installed
                .contains(&bin)
                .then(|| PathBuf::from(format!("/fake/{bin}")))
        },
        FakeCli {
            logged_in: logged_in.to_vec(),
        },
        Duration::from_secs(1),
    );
    let paths = Paths::in_home(&home).unwrap();
    Env {
        deps: Deps {
            detector,
            home: Some(home),
            interactive: false,
            start_daemon: None,
            cwd: None,
            mcp_stdio: None,
            sandbox: Some(std::sync::Arc::new(|| Ok("test sandbox".to_owned()))),
            awake: Some(std::sync::Arc::new(|| openchef_procs::AwakeCheck {
                available: true,
                mechanism: "test keep-awake".to_owned(),
                still_sleeps: vec!["closing the lid".to_owned()],
            })),
            probe_acp: false,
        },
        paths,
        _dir: dir,
    }
}

fn run_with(env: &Env, args: &[&str]) -> (i32, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(
        std::iter::once("openchef").chain(args.iter().copied()),
        &mut out,
        &mut err,
        &env.deps,
    );
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn doctor_without_config() {
    let env = fake_env(&["claude", "codex"], &["claude"]);
    let (code, out, _) = run_with(&env, &["doctor"]);
    assert_eq!(code, exit::OK, "{out}");
    for want in [
        "not found — run `openchef init`",
        "claude",
        "logged in (claude.ai)",
        "NOT logged in",
        "not installed",
    ] {
        assert!(out.contains(want), "missing {want:?}:\n{out}");
    }
}

/// #704: on Windows agy's login is in Credential Manager, out of the sandbox's reach;
/// `doctor` says so where it says the sandbox works.
#[cfg(windows)]
#[test]
fn doctor_says_agy_cannot_work_in_the_sandbox_on_windows() {
    let env = fake_env(&["agy"], &["agy"]);
    let (_, out, _) = run_with(&env, &["doctor"]);
    assert!(
        out.contains("Sandbox: available") && out.contains("Credential Manager"),
        "{out}"
    );
}

/// D-095: doctor lists the ACP registry's agents installed here, with what starts them.
#[test]
fn doctor_lists_installed_acp_agents() {
    let env = fake_env(&["claude", "qwen", "goose"], &["claude"]);
    let (code, out, _) = run_with(&env, &["doctor"]);
    assert_eq!(code, exit::OK, "{out}");
    for want in [
        "ACP agent",
        "qwen-code",
        "Qwen Code",
        "/fake/qwen",
        "goose",
        "/fake/goose",
    ] {
        assert!(out.contains(want), "missing {want:?}:\n{out}");
    }
    let (_, json, _) = run_with(&env, &["doctor", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    let qwen = v["acp_agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "qwen-code")
        .unwrap();
    // The registry's arguments first; a login this machine has may follow (Qwen's).
    assert_eq!(
        qwen["args"].as_array().unwrap()[..2],
        [
            serde_json::json!("--acp"),
            serde_json::json!("--experimental-skills")
        ]
    );
}

#[test]
fn doctor_unhealthy_when_nothing_usable() {
    let env = fake_env(&[], &[]);
    let (code, out, _) = run_with(&env, &["doctor"]);
    assert_eq!(code, exit::FAILURE);
    assert!(out.contains("install and log in"), "{out}");
}

#[test]
fn doctor_reports_invalid_config() {
    let env = fake_env(&["claude"], &["claude"]);
    env.paths.ensure_dirs().unwrap();
    std::fs::write(&env.paths.config, "[pools.x]\nprovider = \"acme\"\n").unwrap();
    let (code, out, _) = run_with(&env, &["doctor", "--json"]);
    assert_eq!(code, exit::FAILURE);
    let report: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["config"]["status"], "invalid");
    assert_ne!(report["config"]["problems"], serde_json::json!([]));
    assert_eq!(report["healthy"], false);
}

#[test]
fn doctor_json_is_stable() {
    let env = fake_env(&["claude", "codex"], &["claude"]);
    let (_, out, _) = run_with(&env, &["doctor", "--json"]);
    let mut report: serde_json::Value = serde_json::from_str(&out).unwrap();
    // Temporary paths differ per run.
    report["paths"] = serde_json::Value::String("<paths>".to_owned());
    insta::assert_json_snapshot!(report);
}

#[test]
fn init_writes_valid_config_and_doctor_accepts() {
    let env = fake_env(&["claude", "codex", "agy"], &["claude", "codex"]);
    let (code, out, err) = run_with(&env, &["init", "--plan", "claude=max"]);
    assert_eq!(code, exit::OK, "{out}{err}");
    assert!(
        out.contains(&format!("Wrote {}", env.paths.config.display()))
            && out.contains("claude=max"),
        "{out}"
    );
    let cfg = Config::load(&env.paths.config).unwrap();
    assert_eq!(
        cfg.pools.len(),
        3,
        "pools for claude, codex and agy (login unknown is usable)"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&env.paths.config)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    let (code, out, _) = run_with(&env, &["doctor"]);
    assert_eq!(code, exit::OK);
    assert!(
        out.contains(&format!("valid ({})", env.paths.config.display())),
        "{out}"
    );
}

#[test]
fn init_skips_unusable_runtimes() {
    let env = fake_env(&["claude", "codex"], &["codex"]);
    let (code, out, _) = run_with(&env, &["init"]);
    assert_eq!(code, exit::OK);
    assert!(out.contains("Skipped:  claude"), "{out}");
    let cfg = Config::load(&env.paths.config).unwrap();
    assert!(
        !cfg.agents.contains_key("opus"),
        "agents generated for a logged-out runtime"
    );
}

/// D-095: an ACP agent that joins the configuration is named with the other CLIs.
#[test]
fn init_names_the_acp_agents_it_set_up() {
    let env = fake_env(&["claude", "qwen"], &["claude"]);
    let (code, out, err) = run_with(&env, &["init"]);
    assert_eq!(code, exit::OK, "{out}{err}");
    assert!(out.contains("Runtimes: claude, qwen-code\n"), "{out}");
}

/// #704: with only an ACP agent (Qwen Code), what `init` set up `doctor` accepts.
#[test]
fn doctor_accepts_only_an_acp_agent() {
    let env = fake_env(&["qwen"], &[]);
    let (code, out, err) = run_with(&env, &["init"]);
    assert_eq!(code, exit::OK, "{out}{err}");
    let (code, out, _) = run_with(&env, &["doctor"]);
    assert_eq!(code, exit::OK, "{out}");
    assert!(!out.contains("cannot run yet"), "{out}");
}

#[test]
fn init_refuses_overwrite_unless_forced() {
    let env = fake_env(&["claude"], &["claude"]);
    assert_eq!(run_with(&env, &["init"]).0, exit::OK);
    let (code, _, err) = run_with(&env, &["init"]);
    assert_eq!(code, exit::FAILURE);
    assert!(err.contains("already exists"), "{err}");
    assert_eq!(
        run_with(&env, &["init", "--force", "--plan", "claude=ultra"]).0,
        exit::OK
    );
    let cfg = Config::load(&env.paths.config).unwrap();
    assert_eq!(
        cfg.pools["claude"].plan_tier,
        Some(PlanTier::Ultra),
        "forced overwrite not applied"
    );
}

/// #206: an existing configuration is refused before any question is asked.
#[test]
fn init_refuses_overwrite_before_asking() {
    let mut env = fake_env(&["claude"], &["claude"]);
    assert_eq!(run_with(&env, &["init"]).0, exit::OK);
    env.deps.interactive = true;
    let (code, out, err) = run_with(&env, &["init"]);
    assert_eq!(code, exit::FAILURE);
    assert!(err.contains("already exists"), "{err}");
    assert_eq!(out, "", "nothing asked");
}

/// Asking each CLI takes seconds: at a terminal init first says what it waits for. The
/// previewed file stays only the file.
#[test]
fn init_says_that_it_looks_for_the_clis() {
    let looking = "Looking for the AI coding tools";
    let mut env = fake_env(&[], &[]);
    assert!(!run_with(&env, &["init"]).1.contains(looking));
    env.deps.interactive = true;
    assert!(run_with(&env, &["init"]).1.starts_with(looking));
    let mut env = fake_env(&["claude"], &["claude"]);
    env.deps.interactive = true;
    let (code, out, _) = run_with(&env, &["init", "--dry-run"]);
    assert_eq!(code, exit::OK);
    assert!(!out.contains(looking), "{out}");
}

/// D-056: init asks how agents ask; "never" allows every tool in the user's settings,
/// "ask" (the default without a terminal) leaves them alone.
#[test]
fn init_offers_never_asking() {
    let env = fake_env(&["claude"], &["claude"]);
    let (code, out, _) = run_with(&env, &["init"]);
    assert_eq!(code, exit::OK);
    assert!(out.contains("Approvals: ask"), "{out}");
    assert!(out.contains("run `openchef` in your project"), "{out}");
    assert!(
        out.contains("never ask again"),
        "it says how to stop, not a file that is not there: {out}"
    );
    assert!(!env.paths.settings.exists(), "ask writes no settings");
    let (code, out, _) = run_with(&env, &["init", "--force", "--approvals", "never"]);
    assert_eq!(code, exit::OK);
    assert!(out.contains("Approvals: never ask"), "{out}");
    let policy = openchef_permissions::load(Some(&env.paths.settings), None).unwrap();
    let allowed: Vec<&str> = policy.allow.iter().map(|r| r.raw.as_str()).collect();
    assert_eq!(allowed, openchef_permissions::remember::EVERYTHING);

    // Set up again: nobody chose, so the earlier answer stays and is said; asked for
    // "ask", only the rules of "never" go.
    let (_, out, _) = run_with(&env, &["init", "--force"]);
    assert!(out.contains("Approvals: never ask"), "{out}");
    let own = ["Bash(make:*)".to_owned()];
    openchef_permissions::remember::allow(&env.paths.settings, &own).unwrap();
    let (code, out, _) = run_with(&env, &["init", "--force", "--approvals", "ask"]);
    assert_eq!(code, exit::OK);
    assert!(out.contains("Approvals: ask"), "{out}");
    let policy = openchef_permissions::load(Some(&env.paths.settings), None).unwrap();
    let allowed: Vec<&str> = policy.allow.iter().map(|r| r.raw.as_str()).collect();
    assert_eq!(allowed, own);
}

#[test]
fn init_dry_run_writes_nothing() {
    let env = fake_env(&["claude"], &["claude"]);
    let (code, out, _) = run_with(&env, &["init", "--dry-run"]);
    assert_eq!(code, exit::OK);
    assert!(out.contains("[pools.claude]"), "{out}");
    assert!(!env.paths.config.exists(), "dry run wrote a file");
}

/// R7.5: init recommends the sandbox for unattended work and writes an `[unattended]`
/// table whose commented examples parse once uncommented.
#[test]
fn init_recommends_the_sandbox_and_writes_unattended_examples() {
    let env = fake_env(&["claude"], &["claude"]);
    let (code, out, err) = run_with(&env, &["init"]);
    assert_eq!(code, exit::OK, "{out}{err}");
    assert!(
        out.contains("`openchef away on`: new tasks start in the sandbox"),
        "{out}"
    );
    let text = std::fs::read_to_string(&env.paths.config).unwrap();
    assert!(
        text.contains(
            "
[unattended]
"
        ),
        "{text}"
    );
    assert!(text.contains("# routine  = [\"Bash(make *)\""), "{text}");
    let cfg = Config::load(&env.paths.config).unwrap();
    assert!(cfg.unattended.routine.is_empty() && cfg.unattended.critical.is_empty());
    let uncommented = text
        .replace("# routine  = ", "routine  = ")
        .replace("# critical = ", "critical = ");
    let cfg = Config::parse(&uncommented).unwrap();
    assert_eq!(cfg.unattended.routine, ["Bash(make *)", "Bash(npm run *)"]);
    assert_eq!(cfg.unattended.critical, ["Bash(docker *)"]);
}

/// D-049: `--dir` picks the TUI's folder only; with another command it is refused,
/// not ignored (the task would run in the current directory instead).
#[test]
fn dir_is_only_for_the_tui() {
    let env = fake_env(&[], &[]);
    for args in [
        &["--dir", ".", "version"][..],
        &["--dir", ".", "status"],
        &["--continue", "status"],
    ] {
        let (code, _, err) = run_with(&env, args);
        assert_eq!(code, exit::FAILURE, "{args:?}");
        assert!(
            err.contains("--dir and --continue only set how the TUI starts"),
            "{args:?}: {err}"
        );
    }
}

#[test]
fn init_errors() {
    let none = fake_env(&[], &[]);
    let (code, _, err) = run_with(&none, &["init"]);
    assert_eq!(code, exit::FAILURE);
    assert!(err.contains("no usable agent CLI"), "{err}");
    assert!(err.contains("install and log in"), "{err}");
    // Installed but signed out: the way in, not "install one".
    let (code, _, err) = run_with(&fake_env(&["claude"], &[]), &["init"]);
    assert_eq!(code, exit::FAILURE);
    assert!(
        err.contains("claude: NOT logged in (run `claude auth login`)")
            && !err.contains("install and"),
        "{err}"
    );
    let env = fake_env(&["claude"], &["claude"]);
    for bad in ["windsurf=pro", "claude=gold", "claude"] {
        assert_eq!(
            run_with(&env, &["init", "--plan", bad]).0,
            exit::FAILURE,
            "--plan {bad}"
        );
    }
}

#[test]
fn init_records_the_probe_switch() {
    for (args, want) in [
        (&[][..], true),
        (&["--quota-probes", "off"][..], false),
        (&["--quota-probes", "on"][..], true),
    ] {
        let env = fake_env(&["claude"], &["claude"]);
        let mut all = vec!["init"];
        all.extend_from_slice(args);
        let (code, out, err) = run_with(&env, &all);
        assert_eq!(code, exit::OK, "{args:?}: {err}");
        let cfg = Config::load(&env.paths.config).unwrap();
        assert_eq!(cfg.quota.probes, Some(want), "{args:?}");
        assert_eq!(
            cfg.quota.probes_enabled(Provider::Anthropic),
            want,
            "{args:?}"
        );
        assert!(out.contains("Probes:"), "{args:?}: {out}");
        // #704: `openchef quota probes on` cannot undo `probes = false` in the file.
        assert_eq!(
            out.contains("probes = true"),
            !want,
            "{args:?}: off names the file's switch: {out}"
        );
    }
    let env = fake_env(&["claude"], &["claude"]);
    assert_eq!(
        run_with(&env, &["init", "--quota-probes", "maybe"]).0,
        exit::USAGE
    );
}

#[test]
fn version() {
    let env = fake_env(&[], &[]);
    let (code, out, _) = run_with(&env, &["version"]);
    assert_eq!(code, exit::OK);
    assert!(
        out.starts_with(&format!("openchef {}", env!("CARGO_PKG_VERSION"))),
        "{out}"
    );
    let (_, json, _) = run_with(&env, &["version", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    assert!(v["platform"].as_str().unwrap().contains('/'));
}

#[test]
fn pending_and_unknown_commands() {
    let env = fake_env(&[], &[]);
    let (code, _, err) = run_with(&env, &["attach"]);
    assert_eq!(code, exit::USAGE);
    assert!(err.contains("not implemented yet (R3)"), "{err}");
    let (code, _, err) = run_with(&env, &["frobnicate"]);
    assert_eq!(code, exit::USAGE);
    assert!(err.contains("unknown command"), "{err}");
}

#[test]
fn help_without_command() {
    let env = fake_env(&[], &[]);
    let (code, out, _) = run_with(&env, &[]);
    assert_eq!(code, exit::OK);
    assert!(
        out.contains("Usage: openchef") && out.contains("doctor") && out.contains("init"),
        "{out}"
    );
}

#[test]
fn binary_runs() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_openchef"))
        .arg("version")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .starts_with("openchef ")
    );
}

/// `/model` and a message to Chef have the CLIs list their models in the background. The
/// daemon's process ends without waiting for a slow one: dropping its runtime would.
#[cfg(unix)]
#[test]
fn a_slow_cli_does_not_keep_the_daemon_alive() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let (home, bin) = (dir.path().join("h"), dir.path().join("bin"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let asked = dir.path().join("asked");
    let agy = bin.join("agy");
    let script = format!("#!/bin/sh\ntouch '{}'\nexec sleep 18\n", asked.display());
    std::fs::write(&agy, script).unwrap();
    std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        home.join("config.toml"),
        "[pools.agy]\nprovider = \"google\"\nbilling = \"subscription\"\nplan_tier = \"pro\"\n\
         [agents.gemini]\nruntime = \"agy\"\npool = \"agy\"\ntier = \"standard\"\n\
         [quota]\nprobes = false\n",
    )
    .unwrap();
    let daemon = |verb: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_openchef"))
            .args(["daemon", verb])
            .env("OPENCHEF_HOME", &home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .output()
            .unwrap()
    };
    let started = daemon("start");
    assert!(started.status.success(), "{started:?}");
    let socket = Paths::in_home(&home).unwrap().socket;
    let process = tokio::runtime::Runtime::new().unwrap().block_on(async {
        let c = openchef_api::Client::dial(&socket, "test").await.unwrap();
        let _reading = c.settings().await.unwrap();
        while !asked.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let pid = c.daemon.pid;
        c.close();
        openchef_procs::Identity {
            pid,
            start_token: openchef_procs::start_token(pid).unwrap(),
        }
    });
    let stopped = daemon("stop");
    assert!(stopped.status.success(), "{stopped:?}");
    let stopping = std::time::Instant::now();
    while openchef_procs::alive(&process).unwrap() {
        assert!(stopping.elapsed() < Duration::from_secs(10), "still there");
        std::thread::sleep(Duration::from_millis(20));
    }
}
