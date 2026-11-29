//! `openchef doctor`: installed agent CLIs, logins, configuration and a running
//! daemon's quota probes.

use std::io::Write;

use openchef_api::{Client, ProbeStatus, QuotaParams};
use openchef_config::{Config, Error as ConfigError, Login, Paths, RuntimeStatus};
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
    pub(crate) sandbox: SandboxReport,
    /// The running daemon's quota probes (§10.2); empty without a daemon.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) probes: Vec<ProbeStatus>,
    pub(crate) healthy: bool,
}

/// Whether `--sandbox` can run here (§21.3); optional, so it never makes the report
/// unhealthy.
#[derive(Debug, Serialize)]
pub(crate) struct SandboxReport {
    pub(crate) available: bool,
    pub(crate) detail: String,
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
        },
        Err(detail) => SandboxReport {
            available: false,
            detail,
        },
    }
}

pub(crate) fn report(deps: &Deps, paths: &Paths) -> Report {
    let config = match Config::load(&paths.config) {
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
    let healthy =
        runtimes.iter().any(RuntimeStatus::usable) && config.status != ConfigStatus::Invalid;
    Report {
        paths: paths.clone(),
        config,
        runtimes,
        sandbox: sandbox(deps),
        probes: daemon_probes(paths),
        healthy,
    }
}

/// Asks a running daemon for its quota probes, so a probe that disabled itself after
/// a response changed shape shows here (§10.2). `doctor` never starts a daemon: no
/// daemon, or one that cannot answer, means no probes to report.
fn daemon_probes(paths: &Paths) -> Vec<ProbeStatus> {
    let Ok(rt) = client_runtime() else {
        return Vec::new();
    };
    rt.block_on(async {
        let Ok(c) = Client::dial(&paths.socket, CLIENT_NAME).await else {
            return Vec::new();
        };
        let probes = c
            .quota(&QuotaParams::default())
            .await
            .map_or_else(|_| Vec::new(), |r| r.probes);
        c.close();
        probes
    })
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
    match (&s.problem, s.login) {
        (Some(problem), _) => problem.clone(),
        (None, Login::LoggedIn) => with("logged in"),
        (None, Login::LoggedOut) => with("NOT logged in"),
        (None, Login::Unknown) => with("login unknown"),
    }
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
    render_probes(out, &r.probes)?;
    if r.sandbox.available {
        writeln!(out, "\nSandbox: available ({})", r.sandbox.detail)?;
    } else {
        writeln!(
            out,
            "\nSandbox: unavailable ({}); `--sandbox` tasks are refused",
            r.sandbox.detail
        )?;
    }
    if !r.healthy {
        if r.config.status == ConfigStatus::Invalid {
            writeln!(
                out,
                "\nOpenChef cannot run yet: fix the configuration above."
            )?;
        } else {
            writeln!(
                out,
                "\nOpenChef cannot run yet: install and log in to at least one of claude, codex or agy."
            )?;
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

    #[test]
    fn doctor_shows_disabled_probes() {
        let home = tempfile::tempdir().unwrap();
        let r = Report {
            paths: Paths::in_home(home.path()).unwrap(),
            config: ConfigReport {
                status: ConfigStatus::Valid,
                problems: Vec::new(),
            },
            runtimes: Vec::new(),
            sandbox: SandboxReport {
                available: true,
                detail: "test".to_owned(),
            },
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
            healthy: true,
        };
        let mut out = Vec::new();
        render(&mut out, &r).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains("changed shape") && out.contains("chatgpt"),
            "doctor:\n{out}"
        );
    }
}
