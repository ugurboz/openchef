//! `quota/report` on the wire: Chef's reserve (#145) is sent only on Chef's pool, and
//! a report from an older daemon without it still reads.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use openchef_api::QuotaResult;
use serde_json::{Value, json};

#[test]
fn chefs_reserve_round_trips_on_its_pool_only() {
    let wire = json!({
        "pools": [
            {"pool": "claude", "windows": [
                {"name": "five_hour", "utilization": 0.5, "resetsAt": "2026-11-30T13:42:00Z"}],
             "exhausted": false, "sources": ["L1"], "health": "green", "reserve": 0.15},
            {"pool": "chatgpt", "windows": [], "exhausted": false, "sources": [], "health": "unknown"}
        ],
        "probes": []
    });
    let r: QuotaResult = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(r.pools[0].reserve, Some(0.15));
    assert_eq!(r.pools[1].reserve, None);
    let sent: Value = serde_json::to_value(&r).unwrap();
    assert_eq!(sent["pools"][0]["reserve"], json!(0.15));
    assert!(
        sent["pools"][1].get("reserve").is_none(),
        "left out when absent: {sent}"
    );
    let again: QuotaResult = serde_json::from_value(sent).unwrap();
    assert_eq!(again, r);
}
