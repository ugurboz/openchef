//! `openchef doctor`: installed agent CLIs, logins, configuration, a running daemon's
//! quota probes, the sandbox and keep-awake.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use openchef_api::{Client, ProbeStatus, QuotaParams};
use openchef_config::{
    AcpAgent, Config, Error as ConfigError, Login, NOT_ACP, Paths, Runtime, RuntimeStatus,
};
use openchef_procs::AwakeCheck;
use serde::Serialize;

use crate::commands::daemon::{CLIENT_NAME, client_runtime};
use crate::output::{or_dash, table};
use crate::{Deps, exit};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConfigStatus {
    Missing,
    Valid,
    Invalid,
}

#[derive(Debug, Serialize)]
pub(crate) struct ConfigReport {
    pub(crate) status: ConfigStatus,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) problems: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Report {
    pub(crate) paths: Paths,
    pub(crate) config: ConfigReport,
    pub(crate) runtimes: Vec<RuntimeStatus>,
    /// The other agent CLIs of the ACP registry installed here (D-095).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) acp_agents: Vec<AcpAgent>,
    pub(crate) sandbox: SandboxReport,
    /// How unattended tasks keep the machine awake and what still sleeps it (§21.1);
    /// optional, so it never makes the report unhealthy.
    pub(crate) keep_awake: AwakeCheck,
    /// The running daemon's quota probes (§10.2); empty without a daemon.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) probes: Vec<ProbeStatus>,
    /// Why a daemon whose socket exists gave no probes (not answering, another
    /// version); absent when no daemon runs. Like `probes`, it never affects `healthy`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) probes_error: Option<String>,
    /// `[unattended] i_take_full_responsibility` is on (D-055); shown only then.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) full_responsibility: bool,
    /// Every CLI that can work here runs only confined, so none can be Chef (#704).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) no_chef: bool,
    pub(crate) healthy: bool,
}

/// Whether the CLIs that can work here all run only confined (Cursor CLI, D-102), so
/// the first request would find no Chef (#704). Without any usable CLI, other words
/// say what is missing.
pub(crate) fn no_chef(runtimes: &[RuntimeStatus], acp: &[AcpAgent], probed: bool) -> bool {
    let confined: Vec<bool> = runtimes
        .iter()
        .filter(|r| r.usable())
        .map(|r| r.confined_only)
        .chain(
            acp.iter()
                .filter(|a| a.signed_in || (!probed && a.problem.is_none()))
                .map(|a| a.confined_only),
        )
        .collect();
    !confined.is_empty() && confined.iter().all(|c| *c)
}

/// What `doctor` says of an agent that decides its own edits (D-102, D-107).
const CONFINED_ONLY: &str = "decides its own permissions: runs only confined, never as Chef";

/// Why nothing can run when every CLI here runs only confined (#704).
pub(crate) const NO_CHEF: &str = "OpenChef cannot run yet: every CLI found here decides its own \
permissions and runs only confined, so none can be Chef. Install and log in to one of claude, \
codex, agy or opencode too.";

/// How long each step of an ACP agent's handshake may take in `doctor`.
const ACP_PROBE_WAIT: Duration = Duration::from_secs(10);

/// The registry's agents installed here, each checked by a handshake unless the tests
/// turn it off; a registry that cannot be read finds none (a test keeps the shipped
/// copy readable).
pub(crate) fn acp_agents(deps: &Deps) -> Vec<AcpAgent> {
    let registry = openchef_config::acp_registry::embedded().unwrap_or_default();
    let found = deps.detector.acp_agents(&registry);
    if !deps.probe_acp {
        return found.into_iter().map(AcpAgent::found).collect();
    }
    let rt = match client_runtime() {
        Ok(rt) => rt,
        Err(e) => {
            let why = format!("{e:#}");
            return found
                .into_iter()
                .map(|f| AcpAgent {
                    problem: Some(why.clone()),
                    ..AcpAgent::found(f)
                })
                .collect();
        }
    };
    let checked = rt.block_on(openchef_daemon::check_acp(found, ACP_PROBE_WAIT));
    rt.shutdown_background();
    checked
}

/// Whether the sandbox works here (§21.3); optional, so it never makes the report
/// unhealthy.
#[derive(Debug, Serialize)]
pub(crate) struct SandboxReport {
    pub(crate) available: bool,
    pub(crate) detail: String,
    /// Why Codex cannot start inside the sandbox yet, and what to do (#290).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) codex: Option<String>,
    /// Why agy, found here, takes no sandboxed task (Windows, #704).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) agy: Option<String>,
}

fn sandbox(deps: &Deps) -> SandboxReport {
    let checked = match &deps.sandbox {
        Some(probe) => probe(),
        None => openchef_sandbox::check()
            .map(|s| format!("{}: {}", s.mechanism, s.detail))
            .map_err(|e| e.to_string()),
    };
    match checked {
        Ok(detail) => SandboxReport {
            available: true,
            detail,
            codex: None,
            agy: None,
        },
        Err(detail) => SandboxReport {
            available: false,
            detail,
            codex: None,
            agy: None,
        },
    }
}

/// What `doctor` can see of #290 before Codex runs: a Codex state home without any
/// SQLite database means Codex never ran outside the sandbox, and inside it Codex
/// cannot create them, so it exits at start. A database that a newer Codex adds is
/// only known once Codex starts; the session failure says so then.
fn codex_without_databases(state: &Path) -> Option<String> {
    let any = std::fs::read_dir(state)
        .ok()?
        .filter_map(Result::ok)
        .any(|e| e.path().extension().is_some_and(|x| x == "sqlite"));
    (!any).then(|| {
        format!(
            "Codex has no databases yet, so it cannot start inside the sandbox: {}",
            openchef_runtime::codex::OUTSIDE_SANDBOX_HINT
        )
    })
}

pub(crate) fn report(deps: &Deps, paths: &Paths) -> Report {
    let loaded = Config::load(&paths.config);
    let full_responsibility = loaded
        .as_ref()
        .is_ok_and(|c| c.unattended.full_responsibility);
    let config = match loaded {
        Ok(_) => ConfigReport {
            status: ConfigStatus::Valid,
            problems: Vec::new(),
        },
        Err(ConfigError::NotFound { .. }) => ConfigReport {
            status: ConfigStatus::Missing,
            problems: Vec::new(),
        },
        Err(ConfigError::Invalid { problems, .. }) => ConfigReport {
            status: ConfigStatus::Invalid,
            problems,
        },
        Err(other) => ConfigReport {
            status: ConfigStatus::Invalid,
            problems: vec![other.to_string()],
        },
    };
    let runtimes = deps.detector.detect();
    let acp_agents = acp_agents(deps);
    // An ACP agent `init` would set up counts as one usable CLI (#704); unprobed, being
    // found is all `init` knows either.
    let acp_usable = acp_agents
        .iter()
        .any(|a| a.signed_in || (!deps.probe_acp && a.problem.is_none()));
    let no_chef = no_chef(&runtimes, &acp_agents, deps.probe_acp);
    let healthy = (runtimes.iter().any(RuntimeStatus::usable) || acp_usable)
        && !no_chef
        && config.status != ConfigStatus::Invalid;
    let daemon = daemon_probes(paths);
    let mut sandbox = sandbox(deps);
    if sandbox.available
        && runtimes
            .iter()
            .any(|r| r.runtime == Runtime::Codex && r.found)
    {
        // The daemon confines Codex's state home under the user's home, not CODEX_HOME.
        sandbox.codex =
            std::env::home_dir().and_then(|h| codex_without_databases(&h.join(".codex")));
    }
    if sandbox.available
        && runtimes
            .iter()
            .any(|r| r.runtime == Runtime::Agy && r.found)
    {
        sandbox.agy = openchef_sandbox::runtime_support(openchef_sandbox::AgentCli::Agy)
            .err()
            .map(|e| e.to_string());
    }
    Report {
        paths: paths.clone(),
        config,
        runtimes,
        acp_agents,
        sandbox,
        keep_awake: deps
            .awake
            .as_ref()
            .map_or_else(openchef_procs::awake_check, |probe| probe()),
        probes: daemon.probes,
        probes_error: daemon.error,
        full_responsibility,
        no_chef,
        healthy,
    }
}

/// Bounds the whole exchange with a running daemon: `doctor` is what people run when
/// something is wedged, so it must never wait on a daemon that does not answer.
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// What a running daemon said about its quota probes.
#[derive(Debug, Default)]
struct DaemonProbes {
    probes: Vec<ProbeStatus>,
    /// Why a daemon whose socket exists gave no probes; `None` when none is running.
    error: Option<String>,
}

/// Asks a running daemon for its quota probes, so a probe that disabled itself after
/// a response changed shape shows here (§10.2). `doctor` never starts a daemon, and no
/// running daemon is not an error.
fn daemon_probes(paths: &Paths) -> DaemonProbes {
    let rt = match client_runtime() {
        Ok(rt) => rt,
        Err(e) => {
            return DaemonProbes {
                probes: Vec::new(),
                error: Some(format!("{e:#}")),
            };
        }
    };
    let asked = rt.block_on(async {
        let c =
            tokio::time::timeout(PROBE_TIMEOUT, Client::dial(&paths.socket, CLIENT_NAME)).await??;
        let asked = tokio::time::timeout(PROBE_TIMEOUT, c.quota(&QuotaParams::default())).await;
        // Closing is the message that ends the exchange, also after a timeout.
        c.close();
        Ok::<_, ProbeError>(asked??.probes)
    });
    // A daemon that does not answer may leave the connection's blocking reader
    // waiting; do not wait for it on the way out.
    rt.shutdown_background();
    match asked {
        Ok(probes) => DaemonProbes {
            probes,
            error: None,
        },
        Err(ProbeError::Api(openchef_api::Error::NotRunning)) => DaemonProbes::default(),
        Err(ProbeError::Api(openchef_api::Error::VersionMismatch(versions))) => DaemonProbes {
            probes: Vec::new(),
            error: Some(format!(
                "daemon is another version ({versions}); restart it with `openchef daemon stop`"
            )),
        },
        Err(ProbeError::Api(e)) => DaemonProbes {
            probes: Vec::new(),
            error: Some(format!("daemon not answering ({e})")),
        },
        Err(ProbeError::Timeout) => DaemonProbes {
            probes: Vec::new(),
            error: Some("daemon not answering".to_owned()),
        },
    }
}

/// Why asking the daemon failed.
#[derive(Debug)]
enum ProbeError {
    Api(openchef_api::Error),
    Timeout,
}

impl From<openchef_api::Error> for ProbeError {
    fn from(e: openchef_api::Error) -> Self {
        Self::Api(e)
    }
}

impl From<tokio::time::error::Elapsed> for ProbeError {
    fn from(_: tokio::time::error::Elapsed) -> Self {
        Self::Timeout
    }
}

pub(crate) fn run(
    out: &mut dyn Write,
    deps: &Deps,
    paths: &Paths,
    json: bool,
) -> anyhow::Result<i32> {
    let r = report(deps, paths);
    if json {
        serde_json::to_writer_pretty(&mut *out, &r)?;
        writeln!(out)?;
    } else {
        render(out, &r)?;
    }
    Ok(if r.healthy { exit::OK } else { exit::FAILURE })
}

/// How a runtime looks in the table.
pub(crate) fn state(s: &RuntimeStatus) -> String {
    let with = |text: &str| match s.login_detail.as_deref() {
        Some(d) if !d.is_empty() => format!("{text} ({d})"),
        _ => text.to_owned(),
    };
    let mut state = match (&s.problem, s.login) {
        (Some(problem), _) => return problem.clone(),
        (None, Login::LoggedIn) => with("logged in"),
        (None, Login::LoggedOut) => with("NOT logged in"),
        (None, Login::Unknown) => with("login unknown"),
    };
    if s.confined_only {
        state.push_str(" · ");
        state.push_str(CONFINED_ONLY);
    }
    state
}

fn render(out: &mut dyn Write, r: &Report) -> anyhow::Result<()> {
    let config = match r.config.status {
        ConfigStatus::Valid => format!("valid ({})", r.paths.config.display()),
        ConfigStatus::Missing => "not found — run `openchef init`".to_owned(),
        ConfigStatus::Invalid => format!("invalid ({})", r.paths.config.display()),
    };
    write!(
        out,
        "{}",
        table(&[
            vec![
                "OpenChef home".to_owned(),
                r.paths.home.display().to_string()
            ],
            vec!["Config".to_owned(), config]
        ])
    )?;
    for problem in &r.config.problems {
        writeln!(out, "  - {problem}")?;
    }
    let mut rows = vec![vec![
        "Runtime".to_owned(),
        "Version".to_owned(),
        "Status".to_owned(),
        "Path".to_owned(),
    ]];
    for rt in &r.runtimes {
        rows.push(vec![
            rt.runtime.to_string(),
            or_dash(rt.version.as_deref()),
            state(rt),
            or_dash(rt.path.as_ref().and_then(|p| p.to_str())),
        ]);
    }
    write!(out, "\n{}", table(&rows))?;
    if !r.acp_agents.is_empty() {
        let mut rows = vec![vec![
            "ACP agent".to_owned(),
            "Name".to_owned(),
            "Status".to_owned(),
            "Path".to_owned(),
        ]];
        for a in &r.acp_agents {
            let status = match (&a.problem, a.signed_in) {
                (Some(p), false) if !p.starts_with(NOT_ACP) => {
                    format!("NOT signed in ({p})")
                }
                (Some(p), _) => p.clone(),
                (None, true) if a.models.is_empty() => "ready".to_owned(),
                (None, true) => format!("ready · {} models", a.models.len()),
                (None, false) => "found".to_owned(),
            };
            let status = if a.confined_only {
                format!("{status} · {CONFINED_ONLY}")
            } else {
                status
            };
            rows.push(vec![
                a.id.clone(),
                a.name.clone(),
                status,
                a.path.display().to_string(),
            ]);
        }
        write!(out, "\n{}", table(&rows))?;
    }
    render_probes(out, &r.probes)?;
    if let Some(error) = &r.probes_error {
        writeln!(out, "\nQuota probes: {error}")?;
    }
    if r.sandbox.available {
        writeln!(out, "\nSandbox: available ({})", r.sandbox.detail)?;
        for note in [&r.sandbox.codex, &r.sandbox.agy].into_iter().flatten() {
            writeln!(out, "  - {note}")?;
        }
    } else {
        writeln!(
            out,
            "\nSandbox: unavailable ({}); tasks in sandbox mode are refused",
            r.sandbox.detail
        )?;
    }
    render_awake(out, &r.keep_awake)?;
    if r.full_responsibility {
        writeln!(out, "\n{}", openchef_config::FULL_RESPONSIBILITY_WARNING)?;
    }
    verdict(out, r)
}

/// Why OpenChef cannot run yet, when it cannot.
fn verdict(out: &mut dyn Write, r: &Report) -> anyhow::Result<()> {
    if !r.healthy {
        if r.no_chef {
            writeln!(out, "\n{NO_CHEF}")?;
        } else if r.config.status == ConfigStatus::Invalid {
            writeln!(
                out,
                "\nOpenChef cannot run yet: fix the configuration above."
            )?;
        } else {
            writeln!(
                out,
                "\nOpenChef cannot run yet: install and log in to at least one of claude, codex, agy, opencode or cursor-agent."
            )?;
        }
    }
    Ok(())
}

/// The keep-awake line and what still sleeps the machine while tasks run.
fn render_awake(out: &mut dyn Write, a: &AwakeCheck) -> anyhow::Result<()> {
    if a.available {
        writeln!(
            out,
            "
Keep-awake: available ({})",
            a.mechanism
        )?;
    } else {
        writeln!(
            out,
            "
Keep-awake: unavailable ({}); unattended tasks run, but the machine may sleep",
            a.mechanism
        )?;
    }
    if !a.still_sleeps.is_empty() {
        writeln!(out, "Still sleeps the machine while tasks run:")?;
        for s in &a.still_sleeps {
            writeln!(out, "  - {s}")?;
        }
    }
    Ok(())
}

/// One row per quota probe with its problem, or `-` when it is fine.
fn render_probes(out: &mut dyn Write, probes: &[ProbeStatus]) -> anyhow::Result<()> {
    if probes.is_empty() {
        return Ok(());
    }
    let mut rows = vec![vec![
        "Quota probe".to_owned(),
        "Pool".to_owned(),
        "Status".to_owned(),
    ]];
    for p in probes {
        rows.push(vec![
            p.name.clone(),
            p.pool.clone(),
            or_dash(p.problem.as_deref()),
        ]);
    }
    write!(out, "\n{}", table(&rows))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A healthy report without probes, rooted at `home`.
    fn report_in(home: &std::path::Path) -> Report {
        Report {
            paths: Paths::in_home(home).unwrap(),
            config: ConfigReport {
                status: ConfigStatus::Valid,
                problems: Vec::new(),
            },
            runtimes: Vec::new(),
            acp_agents: Vec::new(),
            sandbox: SandboxReport {
                available: true,
                detail: "test".to_owned(),
                codex: None,
                agy: None,
            },
            keep_awake: AwakeCheck {
                available: true,
                mechanism: "test".to_owned(),
                still_sleeps: Vec::new(),
            },
            probes: Vec::new(),
            probes_error: None,
            full_responsibility: false,
            no_chef: false,
            healthy: true,
        }
    }

    /// #704: with only Cursor CLI (it runs only confined) no CLI can be Chef, and
    /// `doctor` says so instead of a healthy report.
    #[test]
    fn doctor_says_when_no_cli_can_be_chef() {
        let cli = |runtime, confined_only| RuntimeStatus {
            runtime,
            binary: "x".into(),
            found: true,
            path: None,
            version: Some("1".into()),
            login: Login::LoggedIn,
            login_detail: None,
            problem: None,
            confined_only,
        };
        let cursor = [cli(Runtime::Cursor, true)];
        assert!(no_chef(&cursor, &[], true));
        assert!(!no_chef(
            &[cli(Runtime::Cursor, true), cli(Runtime::Codex, false)],
            &[],
            true
        ));
        assert!(!no_chef(&[], &[], true), "nothing usable says other words");
        let dir = tempfile::tempdir().unwrap();
        let mut r = report_in(dir.path());
        (r.no_chef, r.healthy) = (true, false);
        let mut out = Vec::new();
        render(&mut out, &r).unwrap();
        let shown = String::from_utf8(out).unwrap();
        assert!(shown.contains("none can be Chef"), "{shown}");
    }

    /// D-055: `doctor` warns while the user has taken full responsibility, and says
    /// nothing otherwise.
    #[test]
    fn doctor_warns_about_full_responsibility() {
        let dir = tempfile::tempdir().unwrap();
        let mut r = report_in(dir.path());
        let mut out = Vec::new();
        render(&mut out, &r).unwrap();
        assert!(
            !String::from_utf8(out)
                .unwrap()
                .contains("full_responsibility")
        );
        r.full_responsibility = true;
        let mut out = Vec::new();
        render(&mut out, &r).unwrap();
        assert!(
            String::from_utf8(out)
                .unwrap()
                .contains(openchef_config::FULL_RESPONSIBILITY_WARNING)
        );
    }

    #[test]
    fn doctor_shows_what_still_sleeps_the_machine() {
        let home = tempfile::tempdir().unwrap();
        let r = Report {
            keep_awake: AwakeCheck {
                available: false,
                mechanism: "systemd-inhibit --what=idle:sleep".to_owned(),
                still_sleeps: vec![
                    "idle sleep: systemd-inhibit was not found on PATH".to_owned(),
                    "closing the lid".to_owned(),
                ],
            },
            ..report_in(home.path())
        };
        let mut out = Vec::new();
        render(&mut out, &r).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains(
                "
Keep-awake: unavailable (systemd-inhibit --what=idle:sleep)"
            ) && out.contains(
                "  - idle sleep: systemd-inhibit was not found on PATH
"
            ) && out.contains(
                "  - closing the lid
"
            ),
            "doctor:
{out}"
        );
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["keep_awake"]["available"], false);
        assert_eq!(json["keep_awake"]["still_sleeps"][1], "closing the lid");
        assert_eq!(json["healthy"], true, "keep-awake never fails doctor");
    }

    /// The real check names a mechanism on every platform.
    #[test]
    fn doctor_checks_keep_awake_here() {
        let check = openchef_procs::awake_check();
        assert!(!check.mechanism.is_empty(), "{check:?}");
    }

    #[test]
    fn doctor_json_omits_empty_probes() {
        let home = tempfile::tempdir().unwrap();
        let json = serde_json::to_value(report_in(home.path())).unwrap();
        let keys: Vec<&String> = json.as_object().unwrap().keys().collect();
        assert!(
            !keys.iter().any(|k| *k == "probes" || *k == "probes_error"),
            "keys: {keys:?}"
        );
        let mut failed = report_in(home.path());
        failed.probes_error = Some("daemon not answering".to_owned());
        let json = serde_json::to_value(failed).unwrap();
        assert_eq!(json["probes_error"], "daemon not answering");
    }

    #[test]
    fn doctor_says_why_there_are_no_probes() {
        let home = tempfile::tempdir().unwrap();
        let mut r = report_in(home.path());
        r.probes_error = Some("daemon not answering".to_owned());
        let mut out = Vec::new();
        render(&mut out, &r).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains("\nQuota probes: daemon not answering\n"),
            "doctor:\n{out}"
        );
        let mut out = Vec::new();
        render(&mut out, &report_in(home.path())).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(!out.contains("Quota probes"), "doctor:\n{out}");
    }

    /// Nothing listens on the socket: no probes, no error, and no wait.
    #[test]
    fn daemon_probes_without_daemon() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::in_home(home.path()).unwrap();
        let started = std::time::Instant::now();
        let got = daemon_probes(&paths);
        assert!(got.probes.is_empty() && got.error.is_none(), "{got:?}");
        assert!(started.elapsed() < PROBE_TIMEOUT, "{:?}", started.elapsed());
    }

    #[test]
    fn doctor_shows_disabled_probes() {
        let home = tempfile::tempdir().unwrap();
        let r = Report {
            probes: vec![
                ProbeStatus {
                    name: "claude".to_owned(),
                    pool: "claude-max".to_owned(),
                    problem: Some("quota: probe response changed shape; probe disabled".to_owned()),
                },
                ProbeStatus {
                    name: "chatgpt".to_owned(),
                    pool: "chatgpt".to_owned(),
                    problem: None,
                },
            ],
            ..report_in(home.path())
        };
        let mut out = Vec::new();
        render(&mut out, &r).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains("changed shape") && out.contains("chatgpt"),
            "doctor:\n{out}"
        );
    }

    /// #290: Codex without any database cannot start in the sandbox; `doctor` says what
    /// to do, and says nothing once Codex has made them or when there is no state home.
    #[test]
    fn doctor_says_when_codex_has_no_databases() {
        let home = tempfile::tempdir().unwrap();
        let state = home.path().join(".codex");
        assert_eq!(codex_without_databases(&state), None, "no state home");
        std::fs::create_dir(&state).unwrap();
        std::fs::write(state.join("auth.json"), "{}").unwrap();
        let hint = codex_without_databases(&state).unwrap();
        assert!(
            hint.contains("run Codex once outside the sandbox"),
            "{hint}"
        );
        let mut r = report_in(home.path());
        r.sandbox.codex = Some(hint.clone());
        // #704: agy's note on Windows goes under it.
        r.sandbox.agy = Some("agy takes no sandboxed task here".to_owned());
        let mut out = Vec::new();
        render(&mut out, &r).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains(&format!(
                "Sandbox: available (test)\n  - {hint}\n  - agy takes no sandboxed task here\n"
            )),
            "{out}"
        );
        std::fs::write(state.join("state_5.sqlite"), "").unwrap();
        assert_eq!(codex_without_databases(&state), None);
    }
}
