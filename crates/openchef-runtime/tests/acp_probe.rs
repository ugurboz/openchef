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
    assert!(got.audio && got.image && got.signed_in, "{got:?}");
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
