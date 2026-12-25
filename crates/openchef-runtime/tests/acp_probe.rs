//! D-095: the ACP probe against the scripted ACP server (`src/bin/fake-agy.rs`): what
//! an agent says about itself, whether it is signed in, and its models, without a
//! prompt.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use std::time::Duration;

use openchef_runtime::acp::probe;

fn env(scenario: &str, state: &std::path::Path) -> Vec<(String, String)> {
    vec![
        ("OPENCHEF_FAKE_AGY".into(), scenario.into()),
        (
            "OPENCHEF_FAKE_STATE".into(),
            state.to_string_lossy().into_owned(),
        ),
    ]
}

#[tokio::test]
async fn a_signed_in_agent_says_who_it_is_and_its_models() {
    let dir = tempfile::tempdir().unwrap();
    let got = probe(
        env!("CARGO_BIN_EXE_fake-agy").as_ref(),
        &[],
        dir.path(),
        env("1", dir.path()),
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    assert_eq!(
        (got.name.as_deref(), got.version.as_deref()),
        (Some("fake-agy"), Some("0.0.1"))
    );
    assert!(
        got.audio && got.image && got.signed_in && got.asks,
        "{got:?}"
    );
    assert!(!got.models.is_empty(), "{got:?}");
    assert_eq!(got.problem, None);
}

#[tokio::test]
async fn an_agent_without_a_login_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let got = probe(
        env!("CARGO_BIN_EXE_fake-agy").as_ref(),
        &[],
        dir.path(),
        env("noauth", dir.path()),
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    assert!(!got.signed_in, "{got:?}");
    assert!(
        got.problem
            .as_deref()
            .is_some_and(|p| p.contains("Authentication required")),
        "{got:?}"
    );
}

/// An agent that hides the reason behind "Internal error" is quoted with its details.
#[tokio::test]
async fn a_problem_keeps_the_agents_details() {
    let dir = tempfile::tempdir().unwrap();
    let got = probe(
        env!("CARGO_BIN_EXE_fake-agy").as_ref(),
        &[],
        dir.path(),
        env("membership", dir.path()),
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    assert_eq!(
        got.problem.as_deref(),
        Some("Internal error (membership required: upgrade your plan)")
    );
}

#[tokio::test]
async fn a_program_that_is_not_an_acp_agent_fails() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("no-such-agent");
    assert!(
        probe(
            &missing,
            &[],
            dir.path(),
            Vec::new(),
            Duration::from_secs(2)
        )
        .await
        .is_err()
    );
}

/// Live (`OPENCHEF_LIVE=1`): shakes hands with a real agent named by
/// `OPENCHEF_LIVE_ACP` ("program arg …"), e.g. `opencode acp`; no prompt is sent.
#[tokio::test]
#[ignore = "live: needs a real ACP agent"]
async fn live_probe() {
    if std::env::var("OPENCHEF_LIVE").as_deref() != Ok("1") {
        return;
    }
    let line = std::env::var("OPENCHEF_LIVE_ACP").unwrap();
    let mut words = line.split_whitespace().map(str::to_owned);
    let program = words.next().unwrap();
    let args: Vec<String> = words.collect();
    let dir = tempfile::tempdir().unwrap();
    let got = probe(
        program.as_ref(),
        &args,
        dir.path(),
        std::env::vars().collect(),
        Duration::from_secs(30),
    )
    .await;
    println!("{line}: {got:#?}");
    assert!(got.is_ok(), "{got:?}");
}

/// #535: a program that prints a line and exits (VS Code's Copilot stub) fails the
/// handshake with its own words in the reason, from stdout and stderr.
#[cfg(unix)]
#[tokio::test]
async fn a_failed_handshake_keeps_what_the_program_said() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let stub = dir.path().join("copilot");
    std::fs::write(
        &stub,
        "#!/bin/sh\necho 'GitHub Copilot CLI was not found. Run copilot to install it'\necho 'stub' >&2\n",
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    let err = probe(&stub, &[], dir.path(), Vec::new(), Duration::from_secs(5))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("GitHub Copilot CLI was not found"), "{err}");
    assert!(err.contains("stub"), "{err}");
}
