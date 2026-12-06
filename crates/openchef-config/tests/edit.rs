//! `with_value` (#148, R7.O6): `/settings` sets one key of `config.toml` in place,
//! keeping every other line, comment and the order as the user left them.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use openchef_config::{Config, Error, with_value, with_values};
use toml::Value;

const CONFIG: &str = r#"# my config, written by hand
[pools.claude]
provider = "anthropic"
billing  = "subscription"
max_concurrent = 2   # two at once on Pro

[pools."chatgpt"]
provider = "openai"
billing  = "subscription"

[agents.opus]
runtime = "claude"
model   = "opus"
pool    = "claude"
tier    = "frontier"

[agents.gpt]
runtime = "codex"
pool    = "chatgpt"
tier    = "frontier"

[routing.implement]
agents = ["opus", "gpt"]
"#;

#[test]
fn an_existing_key_changes_and_nothing_else_does() {
    let out = with_value(CONFIG, "pools.claude", "max_concurrent", &Value::Integer(4)).unwrap();
    assert_eq!(
        out,
        CONFIG.replace(
            "max_concurrent = 2   # two at once on Pro",
            "max_concurrent = 4   # two at once on Pro"
        ),
        "only the value changes; its comment and spacing stay"
    );
    assert_eq!(
        Config::parse(&out).unwrap().pools["claude"].max_concurrent,
        4
    );
}

#[test]
fn a_missing_key_goes_at_the_end_of_its_table() {
    let out = with_value(
        CONFIG,
        "pools.chatgpt",
        "max_concurrent",
        &Value::Integer(3),
    )
    .unwrap();
    assert_eq!(
        out,
        CONFIG.replace(
            "billing  = \"subscription\"\n\n[agents.opus]",
            "billing  = \"subscription\"\nmax_concurrent = 3\n\n[agents.opus]"
        ),
        "a quoted table name is the same table; the blank line before the next stays"
    );
    assert_eq!(
        Config::parse(&out).unwrap().pools["chatgpt"].max_concurrent,
        3
    );
}

#[test]
fn a_missing_table_is_added_at_the_end() {
    let out = with_value(CONFIG, "chef", "reserve", &Value::Float(0.2)).unwrap();
    assert_eq!(out, format!("{CONFIG}\n[chef]\nreserve = 0.2\n"));
    assert!((Config::parse(&out).unwrap().chef.reserve - 0.2).abs() < f64::EPSILON);
}

#[test]
fn a_value_the_configuration_refuses_is_not_written() {
    let err = with_value(CONFIG, "pools.claude", "max_concurrent", &Value::Integer(0)).unwrap_err();
    assert!(matches!(err, Error::Invalid { .. }), "{err}");
}

#[test]
fn a_file_it_cannot_edit_safely_is_refused() {
    // The key is set with a dotted key outside `[chef]`: editing `[chef]` would leave
    // two definitions, so the result never parses.
    let dotted = format!("chef.reserve = 0.1\n{CONFIG}");
    let err = with_value(&dotted, "chef", "reserve", &Value::Float(0.3)).unwrap_err();
    assert!(matches!(err, Error::Syntax { .. }), "{err}");
}

#[test]
fn windows_line_endings_stay() {
    let crlf = CONFIG.replace('\n', "\r\n");
    let out = with_value(&crlf, "pools.claude", "max_concurrent", &Value::Integer(4)).unwrap();
    assert_eq!(
        out,
        crlf.replace("max_concurrent = 2 ", "max_concurrent = 4 ")
    );
    let added = with_value(&crlf, "pools.chatgpt", "max_concurrent", &Value::Integer(3)).unwrap();
    assert!(added.contains("billing  = \"subscription\"\r\nmax_concurrent = 3\r\n\r\n"));
    assert!(
        !added.replace("\r\n", "").contains('\n'),
        "no bare \\n added"
    );
}

/// `/settings` saves every changed row at once: raising the reserve above the old
/// `spare_below` is valid only together with the higher `spare_below`.
#[test]
fn several_values_are_checked_together() {
    let reserve = ("chef", "reserve", Value::Float(0.45));
    let spare = ("chef", "spare_below", Value::Float(0.6));
    assert!(with_values(CONFIG, std::slice::from_ref(&reserve)).is_err());
    let text = with_values(CONFIG, &[reserve, spare]).unwrap();
    let cfg = Config::parse(&text).unwrap();
    assert!((cfg.chef.reserve - 0.45).abs() < f64::EPSILON);
    assert!((cfg.chef.spare_below - 0.6).abs() < f64::EPSILON);
    assert!(text.starts_with("# my config, written by hand\n"));
}
