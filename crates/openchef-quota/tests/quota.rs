//! Ported from `internal/quota/quota_test.go`: merging, signals, health, exhaustion,
//! provider parsing, and the probe policy (with a fake fetcher).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm,
    clippy::float_cmp
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use openchef_quota::{
    BoxFuture, Error, Fetcher, Health, Observation, Prober, Source, State, Tracker, Window,
    from_signal, health_of, parse_claude, parse_codex, reset_at,
};
use openchef_runtime::{QuotaSignal, QuotaWindow};
use time::OffsetDateTime;
use time::macros::datetime;
use tokio_util::sync::CancellationToken;

const T0: OffsetDateTime = datetime!(2026-11-26 10:00 UTC);

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);

fn window(name: &str, utilization: f64, resets_at: Option<OffsetDateTime>) -> Window {
    Window {
        name: name.to_owned(),
        utilization,
        resets_at,
        duration: None,
    }
}

fn obs(at: OffsetDateTime, source: Source, windows: Vec<Window>) -> Observation {
    Observation {
        pool: "claude-max".to_owned(),
        source,
        at,
        windows,
        exhausted: false,
    }
}

#[test]
fn merge_within_and_across_windows() {
    let mut tr = Tracker::new();
    let reset = T0 + 3 * HOUR;
    tr.observe(&obs(
        T0,
        Source::Stream,
        vec![window("five_hour", 0.50, Some(reset))],
    ));
    // A later but lower reading of the same window (another source, rounding) does not
    // lower utilization; the reset differs by seconds only.
    tr.observe(&obs(
        T0 + MINUTE,
        Source::Probe,
        vec![window(
            "five_hour",
            0.40,
            Some(reset + Duration::from_secs(30)),
        )],
    ));
    let s = tr.state("claude-max", T0).unwrap();
    assert!(
        s.windows.len() == 1 && s.windows[0].utilization == 0.50 && s.sources.len() == 2,
        "same window: {s:?}"
    );
    // A later reset is a new window: it replaces the old one.
    tr.observe(&obs(
        T0 + 2 * MINUTE,
        Source::Stream,
        vec![window("five_hour", 0.05, Some(reset + 5 * HOUR))],
    ));
    let s = tr.state("claude-max", T0).unwrap();
    assert_eq!(s.windows[0].utilization, 0.05, "new window: {s:?}");
    // A stale observation of the replaced window is ignored.
    tr.observe(&obs(
        T0 + 3 * MINUTE,
        Source::Probe,
        vec![window("five_hour", 0.90, Some(reset))],
    ));
    let s = tr.state("claude-max", T0).unwrap();
    assert_eq!(
        s.windows[0].utilization, 0.05,
        "old window came back: {s:?}"
    );
    // Past its reset a window no longer counts.
    let s = tr.state("claude-max", T0 + 9 * HOUR).unwrap();
    assert!(s.windows.is_empty(), "expired window kept: {s:?}");
}

/// #704: a reading without a reset time, older than the start of a window that names
/// its reset, belongs to an earlier window: it does not stay red into the new one.
#[test]
fn a_reading_without_a_reset_does_not_last_into_a_new_window() {
    let five_hours = 5 * HOUR;
    let named = |utilization, resets_at| Window {
        duration: Some(five_hours),
        ..window("five_hour", utilization, Some(resets_at))
    };
    let mut tr = Tracker::new();
    tr.observe(&obs(
        T0,
        Source::Stream,
        vec![window("five_hour", 0.85, None)],
    ));
    // Its window began an hour before the reading: it may be the same one.
    tr.observe(&obs(
        T0 + MINUTE,
        Source::Probe,
        vec![named(0.05, T0 + 4 * HOUR)],
    ));
    let s = tr.state("claude-max", T0 + MINUTE).unwrap();
    assert_eq!(s.windows[0].utilization, 0.85, "same window: {s:?}");

    let mut tr = Tracker::new();
    tr.observe(&obs(
        T0,
        Source::Stream,
        vec![window("five_hour", 0.85, None)],
    ));
    // This window began after the reading.
    let later = T0 + 6 * HOUR;
    tr.observe(&obs(
        later,
        Source::Probe,
        vec![named(0.05, later + 4 * HOUR)],
    ));
    let s = tr.state("claude-max", later).unwrap();
    assert_eq!(s.windows[0].utilization, 0.05, "new window: {s:?}");
}

#[test]
fn from_signal_canonicalizes_and_clamps() {
    let signal = QuotaSignal {
        exhausted: true,
        windows: vec![
            QuotaWindow {
                name: "seven_day".to_owned(),
                utilization: 1.3,
                resets_at: Some(T0 + HOUR),
                duration: None,
            },
            QuotaWindow {
                name: "five_hour".to_owned(),
                utilization: 0.2,
                resets_at: None,
                duration: None,
            },
        ],
    };
    let o = from_signal("p", T0, &signal);
    assert!(
        o.source == Source::Stream
            && o.exhausted
            && o.windows[0].name == "weekly"
            && o.windows[0].utilization == 1.0,
        "{o:?}"
    );
}

/// Live test 2026-12-07: Codex Plus has one 30-day window. The probe named it
/// `weekly` (anything from six days up) and the stream `window_43200m`, so the pool
/// showed it twice, once as "7d". Both sources now name a window by its length:
/// up to 6 h `five_hour`, 6 to 8 days `weekly`, 28 to 31 days `monthly`.
#[test]
fn a_30_day_window_is_monthly_from_both_sources() {
    let month = Duration::from_hours(30 * 24);
    let signal = QuotaSignal {
        exhausted: false,
        windows: vec![QuotaWindow {
            name: "window_43200m".to_owned(),
            utilization: 0.07,
            resets_at: Some(T0 + HOUR),
            duration: Some(month),
        }],
    };
    assert_eq!(from_signal("p", T0, &signal).windows[0].name, "monthly");
    let body = r#"{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":7,"windowDurationMins":43200,"resetsAt":1795701600}}}}"#;
    let o = parse_codex(body.as_bytes(), T0).unwrap();
    assert_eq!(o.windows[0].name, "monthly", "{o:?}");
    let odd = r#"{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":7,"windowDurationMins":20160,"resetsAt":1795701600}}}}"#;
    let o = parse_codex(odd.as_bytes(), T0).unwrap();
    assert_ne!(o.windows[0].name, "weekly", "14 days is not a week: {o:?}");
}

/// Live test 2026-12-08: observations stored before #366 named one 30-day window
/// `weekly` and `window_43200m`; replayed next to a new `monthly` they showed three.
#[test]
fn stored_old_names_merge_into_one_window_by_length() {
    let mut tr = Tracker::new();
    let reset = T0 + 15 * 24 * HOUR;
    let month = Some(Duration::from_hours(720));
    for (name, u) in [("weekly", 0.07), ("window_43200m", 0.07), ("monthly", 0.08)] {
        let mut w = window(name, u, Some(reset));
        w.duration = month;
        tr.observe(&obs(T0, Source::Probe, vec![w]));
    }
    let s = tr.state("claude-max", T0).unwrap();
    assert_eq!(s.windows.len(), 1, "{s:?}");
    assert_eq!(s.windows[0].name, "monthly");
    assert_eq!(s.windows[0].utilization, 0.08);
}

#[test]
fn health() {
    let at = |u: f64, age: Duration| {
        let s = State {
            windows: vec![window("weekly", 0.1, None), window("five_hour", u, None)],
            updated: Some(T0 - age),
            ..State::default()
        };
        health_of(&s, T0)
    };
    let twenty = 20 * MINUTE;
    let cases = [
        (0.10, Duration::ZERO, Health::Green),
        (0.599, Duration::ZERO, Health::Green),
        (0.60, Duration::ZERO, Health::Yellow),
        (0.849, Duration::ZERO, Health::Yellow),
        (0.85, Duration::ZERO, Health::Red),
        (0.989, Duration::ZERO, Health::Red),
        (0.99, Duration::ZERO, Health::Exhausted),
        (0.10, twenty, Health::Yellow),
        (0.70, twenty, Health::Red),
        (0.90, twenty, Health::Red),
        (1.0, 48 * HOUR, Health::Exhausted),
    ];
    for (u, age, want) in cases {
        assert_eq!(at(u, age), want, "u={u:.3} age={age:?}");
    }
    assert_eq!(health_of(&State::default(), T0), Health::Unknown, "no data");
    let reported = State {
        exhausted: true,
        windows: vec![window("", 0.2, None)],
        ..State::default()
    };
    assert_eq!(
        health_of(&reported, T0),
        Health::Exhausted,
        "reported exhaustion"
    );
}

#[test]
fn exhaustion_ends_at_reset() {
    let mut tr = Tracker::new();
    let reset = T0 + HOUR;
    let mut o = obs(
        T0,
        Source::Stream,
        vec![window("five_hour", 1.0, Some(reset))],
    );
    o.exhausted = true;
    tr.observe(&o);
    let s = tr.state("claude-max", T0).unwrap();
    assert!(s.exhausted && reset_at(&s) == Some(reset), "{s:?}");
    let s = tr.state("claude-max", T0 + 2 * HOUR).unwrap();
    assert!(!s.exhausted, "still exhausted after the reset: {s:?}");
}

/// `claude -p /usage --output-format json` of 2.1.352, asked with `TZ=UTC`.
const CLAUDE_BODY: &str = r#"{"subtype":"success","num_turns":0,"result":"You are currently using your subscription to power your Claude Code usage\n\nCurrent session: 55% used · 4h 1m of 5h · resets Nov 26 at 12:50pm (UTC)\nCurrent week (all models): 7% used · day 2 of 7 · resets Nov 30 at 9am (UTC)\nCurrent week (Opus): 90% used · resets Nov 30 at 9am (UTC)\n\nWhat's contributing to your usage?\n  89%  Start fresh when you switch tasks"}"#;

/// `account/rateLimits/read` of Codex 0.172.
const CODEX_BODY: &str = r#"{"id":2,"result":{"ordinaryUsageAllowed":true,"rateLimits":{"limitId":"codex",
  "primary":{"usedPercent":42,"windowDurationMins":300,"resetsAt":1795701600},
  "secondary":{"usedPercent":7,"windowDurationMins":10080,"resetsAt":1796200000},
  "planType":"plus","rateLimitReachedType":null}}}"#;

fn claude_says(text: &str) -> String {
    serde_json::json!({ "result": text }).to_string()
}

#[test]
fn parse_claude_reads_both_windows() {
    let o = parse_claude(CLAUDE_BODY.as_bytes(), T0).unwrap();
    let got: Vec<_> = o
        .windows
        .iter()
        .map(|w| (w.name.as_str(), w.utilization, w.resets_at))
        .collect();
    assert_eq!(
        got,
        [
            ("five_hour", 0.55, Some(datetime!(2026-11-26 12:50 UTC))),
            ("weekly", 0.07, Some(datetime!(2026-11-30 9:00 UTC))),
        ]
    );
    for bad in ["<html>", r#"{"answer": 1}"#] {
        let e = parse_claude(bad.as_bytes(), T0);
        assert!(matches!(e, Err(Error::ShapeChanged { .. })), "{bad}: {e:?}");
    }
    let e = parse_claude(claude_says("Current session: a lot").as_bytes(), T0);
    assert!(matches!(e, Err(Error::ShapeChanged { .. })), "{e:?}");
    // Signed out, or the service is down: only this run fails.
    let e = parse_claude(claude_says("Failed to load usage data").as_bytes(), T0);
    assert!(
        matches!(&e, Err(Error::Request { reason, .. }) if reason.contains("Failed to load")),
        "{e:?}"
    );
}

#[test]
fn a_claude_reset_is_the_next_such_time() {
    let reset = |when: &str, at| {
        let said = claude_says(&format!("Current session: 1% used · resets {when}"));
        parse_claude(said.as_bytes(), at).unwrap().windows[0].resets_at
    };
    let new_year = datetime!(2026-12-31 22:00 UTC);
    assert_eq!(
        reset("Jan 1 at 12am (UTC)", new_year),
        Some(datetime!(2027-01-01 0:00 UTC))
    );
    assert_eq!(
        reset("Dec 31 at 9:59pm (UTC)", new_year),
        Some(datetime!(2026-12-31 21:59 UTC)),
        "it just passed"
    );
    assert_eq!(
        reset("Dec 31, 10pm (UTC)", new_year),
        Some(datetime!(2026-12-31 22:00 UTC)),
        "as 2.1.356 prints it"
    );
    assert_eq!(
        reset("Jan 1, 9:30am (UTC)", new_year),
        Some(datetime!(2027-01-01 9:30 UTC))
    );
    // #704: just after new year a reset that just passed is last year's, not next
    // year's; one passed longer ago is too, as within a year.
    let after = datetime!(2027-01-01 0:05 UTC);
    assert_eq!(
        reset("Dec 31 at 11:58pm (UTC)", after),
        Some(datetime!(2026-12-31 23:58 UTC))
    );
    assert_eq!(
        reset("Dec 31 at 9pm (UTC)", after),
        Some(datetime!(2026-12-31 21:00 UTC))
    );
    assert_eq!(
        reset("Jun 10 at 1am (UTC)", datetime!(2026-06-10 5:00 UTC)),
        Some(datetime!(2026-06-10 1:00 UTC))
    );
    for unread in [
        "Dec 31 at 9pm (Europe/Istanbul)",
        "in 2 hours",
        "Dec 31 at (UTC)",
    ] {
        assert_eq!(reset(unread, new_year), None, "{unread}");
    }
}

#[test]
fn parse_codex_reads_windows_by_length() {
    let o = parse_codex(CODEX_BODY.as_bytes(), T0).unwrap();
    assert!(
        !o.exhausted
            && o.windows.len() == 2
            && o.windows[0].name == "five_hour"
            && o.windows[0].utilization == 0.42
            && o.windows[1].name == "weekly"
            && o.windows[1].duration == Some(7 * 24 * HOUR),
        "{o:?}"
    );
    let free = r#"{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":100,"windowDurationMins":43200,"resetsAt":1795701600},"secondary":null,"rateLimitReachedType":"primary"}}}"#;
    let o = parse_codex(free.as_bytes(), T0).unwrap();
    assert!(o.exhausted && o.windows.len() == 1, "free plan: {o:?}");
    let e = parse_codex(br#"{"id":2,"result":{"rateLimits":{}}}"#, T0);
    assert!(matches!(e, Err(Error::ShapeChanged { .. })), "{e:?}");
    let e = parse_codex(br#"{"id":2,"error":{"message":"not signed in"}}"#, T0);
    assert!(
        matches!(&e, Err(Error::Request { reason, .. }) if reason.contains("not signed in")),
        "{e:?}"
    );
}

/// A CLI that answers with a fixed body, or fails.
struct FakeFetcher {
    works: Arc<AtomicBool>,
    body: String,
}

impl Fetcher for FakeFetcher {
    fn fetch(&self, _cancel: CancellationToken) -> BoxFuture<'_, Result<Vec<u8>, Error>> {
        let works = self.works.load(Ordering::SeqCst);
        Box::pin(async move {
            if works {
                Ok(self.body.as_bytes().to_vec())
            } else {
                Err(Error::Request {
                    cli: "claude".to_owned(),
                    reason: "exit status: 1".to_owned(),
                })
            }
        })
    }
}

fn test_prober(works: &Arc<AtomicBool>, body: &str) -> Prober {
    let fetcher = FakeFetcher {
        works: Arc::clone(works),
        body: body.to_owned(),
    };
    Prober::new("claude-max", "claude", Box::new(fetcher), parse_claude)
}

#[tokio::test]
async fn prober_policy() {
    let cancel = CancellationToken::new;
    let mut now = T0;
    let works = Arc::new(AtomicBool::new(true));
    let mut p = test_prober(&works, CLAUDE_BODY);

    let o = p.run(now, cancel()).await.unwrap();
    assert!(
        o.pool == "claude-max" && o.source == Source::Probe && o.windows.len() == 2,
        "first run: {o:?}"
    );
    let second = p.run(now, cancel()).await;
    assert!(
        matches!(second, Err(Error::Muted { .. })),
        "second run within 30 s = {second:?}"
    );

    // Three failures in a row mute it for 30 min; a success between them starts over.
    for works_now in [false, false, true, false, false, false] {
        assert!(p.status(now).is_ok(), "muted too early");
        works.store(works_now, Ordering::SeqCst);
        now += MINUTE;
        assert_eq!(p.run(now, cancel()).await.is_ok(), works_now);
    }
    let Err(Error::Muted { until }) = p.status(now) else {
        panic!("after three failures = {:?}", p.status(now));
    };
    assert_eq!(until - now, 30 * MINUTE);
    now += 31 * MINUTE;

    // The kill switch.
    works.store(true, Ordering::SeqCst);
    p.set_enabled(false);
    let off = p.run(now, cancel()).await;
    assert!(matches!(off, Err(Error::Disabled)), "disabled = {off:?}");
    p.set_enabled(true);
    let on = p.run(now, cancel()).await;
    assert!(on.is_ok(), "re-enabled = {on:?}");
}

#[tokio::test]
async fn prober_disables_on_shape_change() {
    let works = Arc::new(AtomicBool::new(true));
    let mut p = test_prober(&works, &claude_says("Current session: a lot"));
    let first = p.run(T0, CancellationToken::new()).await;
    assert!(
        matches!(first, Err(Error::ShapeChanged { .. })),
        "run = {first:?}; want ShapeChanged"
    );
    let later = p.run(T0 + HOUR, CancellationToken::new()).await;
    assert!(
        matches!(later, Err(Error::ShapeChanged { .. })),
        "still disabled = {later:?}"
    );
    assert!(matches!(
        p.status(T0 + HOUR),
        Err(Error::ShapeChanged { .. })
    ));
}

#[test]
fn serde_matches_the_go_json() {
    let o = Observation {
        pool: "p".to_owned(),
        source: Source::Probe,
        at: T0,
        windows: vec![Window {
            name: "five_hour".to_owned(),
            utilization: 0.5,
            resets_at: Some(T0 + HOUR),
            duration: Some(5 * HOUR),
        }],
        exhausted: false,
    };
    let v = serde_json::to_value(&o).unwrap();
    assert_eq!(
        v,
        serde_json::json!({
            "pool": "p", "source": "L2", "at": "2026-11-26T10:00:00Z",
            "windows": [{"name": "five_hour", "utilization": 0.5,
                         "resetsAt": "2026-11-26T11:00:00Z", "duration": 18000}]
        })
    );
    let back: Observation = serde_json::from_value(v).unwrap();
    assert_eq!(back, o);
    let bare: Window = serde_json::from_str(r#"{"name": "weekly", "utilization": 0}"#).unwrap();
    assert_eq!(bare.resets_at, None);
    assert_eq!(bare.duration, None);
    assert_eq!(Health::Exhausted.as_str(), "exhausted");
}

#[test]
fn states_are_sorted_and_current() {
    let mut tr = Tracker::new();
    for pool in ["zeta", "alpha", ""] {
        tr.observe(&Observation {
            pool: pool.to_owned(),
            ..obs(
                T0,
                Source::Stream,
                vec![window("five_hour", 0.3, Some(T0 + HOUR))],
            )
        });
    }
    let states = tr.states(T0 + 2 * HOUR);
    let pools: Vec<&str> = states.iter().map(|s| s.pool.as_str()).collect();
    assert_eq!(
        pools,
        ["alpha", "zeta"],
        "an observation without a pool is ignored"
    );
    assert!(states.iter().all(|s| s.windows.is_empty()), "{states:?}");
    assert!(tr.state("missing", T0).is_none());
}

/// `agy usage --json` of agy 1.6.0: what is left, per model group; agy's Claude and GPT
/// models have limits of their own, which are not Gemini's.
#[test]
fn parse_agy_reads_geminis_limits() {
    let body = r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
        {"name":"Gemini Models","buckets":[
            {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.75,"reset_time":"2026-12-21T20:28:24Z"},
            {"id":"gemini-5h","window":"5h","remaining_fraction":0.9,"reset_time":"2026-12-18T02:15:52Z"}]},
        {"name":"Claude and GPT models","buckets":[
            {"id":"3p-weekly","window":"weekly","remaining_fraction":0,"reset_time":"2026-12-20T12:55:27Z"},
            {"id":"3p-5h","window":"5h","disabled":true,"remaining_fraction":1}]}]}}}"#;
    let o = openchef_quota::parse_agy(body.as_bytes(), T0).unwrap();
    let got: Vec<(&str, f64)> = o
        .windows
        .iter()
        .map(|w| (w.name.as_str(), (w.utilization * 100.0).round()))
        .collect();
    assert_eq!(got, [("weekly", 25.0), ("five_hour", 10.0)]);
    assert!(o.windows.iter().all(|w| w.resets_at.is_some()));
    for other in [r#"{"status":"SUCCESS","response":"hi"}"#, "Usage of agy:"] {
        assert!(
            openchef_quota::parse_agy(other.as_bytes(), T0).is_err(),
            "{other}"
        );
    }
}
