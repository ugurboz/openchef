//! `task/report` (§21.4): its result keeps to `schema/report.schema.json`, every
//! section filled or none, and the schema's vocabularies are the code's.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use openchef_api::{DeferredState, REPORT_SCHEMA, Report};
use openchef_core::{AttemptRole, StepStatus, TaskStatus};
use openchef_runtime::schema::Schema;
use serde_json::{Value, json};

const FULL: &str = include_str!("fixtures/report.json");

fn schema() -> (Schema, Value) {
    let raw: Value = serde_json::from_str(REPORT_SCHEMA).unwrap();
    (Schema::compile(&raw).unwrap(), raw)
}

#[test]
fn every_section_keeps_to_the_schema() {
    let (schema, _) = schema();
    let report: Report = serde_json::from_str(FULL).unwrap();
    let sent = serde_json::to_value(&report).unwrap();
    schema.validate(&sent).unwrap();
    let fixture: Value = serde_json::from_str(FULL).unwrap();
    assert_eq!(sent, fixture, "the fixture is the report's exact wire form");
    let keys: Vec<&str> = sent
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    for section in [
        "steps",
        "failovers",
        "quotaWaits",
        "granted",
        "deferred",
        "assumptions",
        "findings",
        "merge",
    ] {
        assert!(keys.contains(&section), "the fixture lacks {section}");
    }
}

#[test]
fn a_bare_report_keeps_to_the_schema() {
    let (schema, _) = schema();
    let bare = json!({"task": "aaaaaaaaa1", "title": "fix it", "status": "running"});
    let report: Report = serde_json::from_value(bare.clone()).unwrap();
    let sent = serde_json::to_value(&report).unwrap();
    assert_eq!(sent, bare, "empty sections are left out");
    schema.validate(&sent).unwrap();
    let folder = json!({"task": "aaaaaaaaa1", "title": "t", "status": "done",
        "merge": {"kind": "in_place", "folder": "/f", "undo": "openchef undo aaaaaaaaa1"}});
    let report: Report = serde_json::from_value(folder).unwrap();
    schema
        .validate(&serde_json::to_value(&report).unwrap())
        .unwrap();
}

#[test]
fn the_schema_refuses_what_the_report_never_sends() {
    let (schema, _) = schema();
    let mut extra: Value = serde_json::from_str(FULL).unwrap();
    extra["surprise"] = json!(1);
    assert!(schema.validate(&extra).is_err(), "an unknown section");
    let mut empty: Value = serde_json::from_str(FULL).unwrap();
    empty["failovers"] = json!([]);
    assert!(
        schema.validate(&empty).is_err(),
        "an empty section is left out"
    );
    let mut state: Value = serde_json::from_str(FULL).unwrap();
    state["deferred"][0]["state"] = json!("pending");
    assert!(
        schema.validate(&state).is_err(),
        "an unknown deferred state"
    );
}

/// The schema's enums, at a JSON pointer.
fn listed(raw: &Value, pointer: &str) -> Vec<String> {
    raw.pointer(pointer)
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("no enum at {pointer}"))
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

/// Every value of a closed vocabulary, as sent.
fn names<T: Copy>(all: &[T], text: fn(T) -> &'static str) -> Vec<String> {
    all.iter().map(|v| text(*v).to_owned()).collect()
}

#[test]
fn the_schema_lists_every_value_the_code_has() {
    let (_, raw) = schema();
    assert_eq!(
        listed(&raw, "/properties/status/enum"),
        names(TaskStatus::ALL, TaskStatus::as_str)
    );
    assert_eq!(
        listed(&raw, "/$defs/step/properties/status/enum"),
        names(StepStatus::ALL, StepStatus::as_str)
    );
    assert_eq!(
        listed(&raw, "/$defs/failover/properties/role/enum"),
        names(AttemptRole::ALL, AttemptRole::as_str)
    );
    assert_eq!(
        listed(&raw, "/$defs/deferred/properties/state/enum"),
        names(DeferredState::ALL, DeferredState::as_str)
    );
}
