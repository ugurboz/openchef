//! Agent selection (§7.3–7.4): tier filtering by importance and the auto, weighted
//! and ordered strategies.

use std::collections::BTreeMap;
use std::time::Duration;

use openchef_config::Strategy;
use openchef_core::{Importance, Tier};
use openchef_quota::Health;

/// One configured agent with the state the router needs. Candidates are given in
/// config order, which breaks ties.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    /// The agent's name.
    pub agent: String,
    /// Its pool.
    pub pool: String,
    /// Its capability tier.
    pub tier: Tier,
    /// The pool's quota health.
    pub health: Health,
    /// The unused share of the pool's tightest window, in `[0, 1]`.
    pub headroom: f64,
    /// How soon that window resets (use it or lose it); `None` if unknown.
    pub reset_in: Option<Duration>,
    /// Pay-per-use pools rank below subscriptions.
    pub api: bool,
    /// Removed for this attempt (pool exhausted on this step, not admitted, …).
    pub excluded: bool,
    /// The agent's target share for the weighted strategy.
    pub weight: u32,
    /// How well it did at this kind of work so far, 1 when nothing speaks against it; the
    /// auto strategy counts its quota by it.
    pub track: f64,
}

/// One routing decision's parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    /// How to pick among eligible agents.
    pub strategy: Strategy,
    /// The step's importance.
    pub importance: Importance,
    /// Every tier may take the step: Chef or the user chose the model (D-097), so the
    /// importance table does not narrow it.
    pub any_tier: bool,
}

/// The weighted strategy's running state, by agent. The caller keeps it (and may
/// persist it) so shares hold across decisions.
pub type Counters = BTreeMap<String, i64>;

/// The chosen agent and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// The agent.
    pub agent: String,
    /// Why, for status and plan approval.
    pub reason: String,
}

/// No agent passed the filters.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "no eligible agent for {importance} importance (tiers {tiers}); a step is never silently downgraded"
)]
pub struct NoCandidate {
    /// The step's importance.
    pub importance: Importance,
    /// The tiers it allows, comma-separated.
    pub tiers: String,
}

/// The importance table of §7.4: the tiers a step may use.
#[must_use]
pub const fn allowed_tiers(i: Importance) -> &'static [Tier] {
    match i {
        Importance::Low => &[Tier::Fast, Tier::Standard],
        Importance::Normal => &[Tier::Standard, Tier::Frontier],
        Importance::High | Importance::Critical => &[Tier::Frontier],
    }
}

/// Filters candidates by tier and health and picks one with the strategy. Work of low
/// importance goes up to a frontier agent when no other can take it (D-164).
///
/// # Errors
///
/// [`NoCandidate`] when no candidate is eligible.
pub fn choose(
    req: Request,
    cands: &[Candidate],
    counters: &mut Counters,
) -> Result<Decision, NoCandidate> {
    const ALL: &[Tier] = &[Tier::Fast, Tier::Standard, Tier::Frontier];
    let mut tiers = if req.any_tier {
        ALL
    } else {
        allowed_tiers(req.importance)
    };
    let mut eligible = filter(cands, tiers);
    if eligible.is_empty() && req.importance == Importance::Low {
        tiers = ALL;
        eligible = filter(cands, tiers);
    }
    if eligible.is_empty() {
        let tiers: Vec<&str> = tiers.iter().map(|t| t.as_str()).collect();
        return Err(NoCandidate {
            importance: req.importance,
            tiers: tiers.join(", "),
        });
    }
    Ok(match req.strategy {
        Strategy::Ordered => Decision {
            agent: eligible[0].agent.clone(),
            reason: "first available in order".to_owned(),
        },
        Strategy::Weighted => weighted(&eligible, counters),
        Strategy::Auto => auto(&eligible),
    })
}

fn filter<'a>(cands: &'a [Candidate], tiers: &[Tier]) -> Vec<&'a Candidate> {
    let mut eligible: Vec<&Candidate> = cands
        .iter()
        .filter(|c| !c.excluded && c.health != Health::Exhausted && tiers.contains(&c.tier))
        .collect();
    // D-093: pay-per-use pools are a fallback, used only when nothing else can work.
    if eligible.iter().any(|c| !c.api) {
        eligible.retain(|c| !c.api);
    }
    eligible
}

/// Smooth weighted round-robin: deterministic, and exact shares over time. Agents
/// unavailable this time do not take part, so their share is redistributed
/// proportionally among the others.
fn weighted(eligible: &[&Candidate], counters: &mut Counters) -> Decision {
    let total: i64 = eligible.iter().map(|c| i64::from(c.weight)).sum();
    if total == 0 {
        return Decision {
            agent: eligible[0].agent.clone(),
            reason: "weighted (no weights; first available)".to_owned(),
        };
    }
    let mut best: Option<(&Candidate, i64)> = None;
    for c in eligible {
        let v = counters.get(&c.agent).copied().unwrap_or(0) + i64::from(c.weight);
        let _previous = counters.insert(c.agent.clone(), v);
        if best.is_none_or(|(_, bv)| v > bv) {
            best = Some((c, v));
        }
    }
    let Some((pick, value)) = best else {
        // `eligible` is never empty here; the first candidate is the safe answer.
        return Decision {
            agent: eligible[0].agent.clone(),
            reason: "weighted".to_owned(),
        };
    };
    let _previous = counters.insert(pick.agent.clone(), value - total);
    Decision {
        agent: pick.agent.clone(),
        reason: format!(
            "weighted ({}% target share)",
            100 * i64::from(pick.weight) / total
        ),
    }
}

/// Spends the subscriptions the user pays for evenly before their windows reset:
/// headroom, weighted up when the reset is near, discounted for a poor track record, for
/// API pools and for red health. Ties keep config order.
fn auto(eligible: &[&Candidate]) -> Decision {
    let mut best = eligible[0];
    let mut best_score = score(best);
    for c in &eligible[1..] {
        let s = score(c);
        if s > best_score {
            best = c;
            best_score = s;
        }
    }
    Decision {
        agent: best.agent.clone(),
        reason: format!(
            "auto (headroom {:.0}%, {})",
            100.0 * best.headroom,
            best.health.as_str()
        ),
    }
}

const DAY: Duration = Duration::from_hours(24);

fn score(c: &Candidate) -> f64 {
    let mut s = if c.health == Health::Unknown {
        0.5 // no data: neither preferred nor avoided
    } else {
        c.headroom
    };
    if let Some(reset) = c.reset_in.filter(|r| !r.is_zero() && *r < DAY) {
        // Use it or lose it: headroom that resets within the day is worth up to 50 % more.
        s *= 1.0 + 0.5 * (1.0 - reset.as_secs_f64() / DAY.as_secs_f64());
    }
    if c.api {
        s *= 0.3;
    }
    if c.health == Health::Red {
        s *= 0.5;
    }
    s * c.track
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use openchef_config::Strategy;
    use openchef_core::{Importance, Tier};
    use openchef_quota::Health;

    use super::{Candidate, Counters, Request, choose};

    fn cand(agent: &str, pool: &str, tier: Tier, headroom: f64, weight: u32) -> Candidate {
        Candidate {
            agent: agent.into(),
            pool: pool.into(),
            tier,
            health: Health::Green,
            headroom,
            reset_in: None,
            api: false,
            excluded: false,
            weight,
            track: 1.0,
        }
    }

    fn cands() -> Vec<Candidate> {
        vec![
            cand("opus", "claude", Tier::Frontier, 0.5, 50),
            cand("gpt", "chatgpt", Tier::Frontier, 0.5, 30),
            cand("gemini", "google", Tier::Frontier, 0.5, 20),
            cand("haiku", "claude", Tier::Fast, 0.9, 0),
        ]
    }

    fn req(strategy: Strategy, importance: Importance) -> Request {
        Request {
            strategy,
            importance,
            any_tier: false,
        }
    }

    #[test]
    fn tier_filter_never_downgrades() {
        let mut c = cands();
        let mut n = Counters::new();
        let d = choose(req(Strategy::Ordered, Importance::Low), &c, &mut n).unwrap();
        assert_eq!(d.agent, "haiku", "low importance takes the fast agent");
        for x in &mut c[..3] {
            x.health = Health::Exhausted;
        }
        let err = choose(req(Strategy::Ordered, Importance::High), &c, &mut n).unwrap_err();
        assert!(
            err.to_string().contains("never silently downgraded"),
            "{err}"
        );
        // D-097: a chosen model is not narrowed by the importance table (#501).
        let chosen = Request {
            any_tier: true,
            ..req(Strategy::Ordered, Importance::High)
        };
        assert_eq!(choose(chosen, &c, &mut n).unwrap().agent, "haiku");
    }

    /// D-164: seen live, a small job waited for a quota while a strong agent was free.
    #[test]
    fn low_work_goes_up_only_when_nobody_else_can_take_it() {
        let mut c = cands();
        let low = req(Strategy::Auto, Importance::Low);
        let mut n = Counters::new();
        assert_eq!(choose(low, &c, &mut n).unwrap().agent, "haiku");
        c[3].excluded = true;
        assert_eq!(choose(low, &c, &mut n).unwrap().agent, "opus");
        for x in &mut c {
            x.excluded = true;
        }
        let none = choose(low, &c, &mut n).unwrap_err();
        assert_eq!(none.tiers, "fast, standard, frontier");
    }

    /// #334: of two agents with the same quota left the one whose work holds up goes
    /// first; a much emptier quota still decides.
    #[test]
    fn a_track_record_breaks_the_tie() {
        let mut c = cands();
        c[0].track = 0.8;
        let pick = |c: &[Candidate]| {
            choose(
                req(Strategy::Auto, Importance::High),
                c,
                &mut Counters::new(),
            )
            .unwrap()
            .agent
        };
        assert_eq!(pick(&c), "gpt");
        c[0].headroom = 0.9;
        assert_eq!(pick(&c), "opus");
    }

    #[test]
    fn ordered() {
        let mut c = cands();
        c[0].excluded = true;
        let d = choose(
            req(Strategy::Ordered, Importance::Critical),
            &c,
            &mut Counters::new(),
        )
        .unwrap();
        assert_eq!(d.agent, "gpt");
    }

    /// The M4 exit criterion: weighted shares hold within ±1 step at every point.
    #[test]
    fn weighted_shares_within_one_step() {
        let c = &cands()[..3];
        let mut counters = Counters::new();
        let mut got: BTreeMap<String, u32> = BTreeMap::new();
        for n in 1..=1000_u32 {
            let d = choose(req(Strategy::Weighted, Importance::High), c, &mut counters).unwrap();
            *got.entry(d.agent).or_default() += 1;
            for cand in c {
                let ideal = f64::from(n) * f64::from(cand.weight) / 100.0;
                let have = f64::from(got.get(&cand.agent).copied().unwrap_or(0));
                assert!(
                    (have - ideal).abs() <= 1.0,
                    "after {n} picks {} has {have}, ideal {ideal:.1}",
                    cand.agent
                );
            }
        }
        assert_eq!((got["opus"], got["gpt"], got["gemini"]), (500, 300, 200));
    }

    /// An unavailable agent's share goes to the others in proportion.
    #[test]
    fn weighted_redistributes() {
        let mut c = cands()[..3].to_vec();
        c[1].excluded = true; // gpt unavailable
        let mut counters = Counters::new();
        let mut got: BTreeMap<String, u32> = BTreeMap::new();
        for _ in 0..700 {
            let d = choose(req(Strategy::Weighted, Importance::High), &c, &mut counters).unwrap();
            *got.entry(d.agent).or_default() += 1;
        }
        assert_eq!(got.get("gpt"), None);
        assert_eq!((got["opus"], got["gemini"]), (500, 200), "shares 5:2");
    }

    /// Counters persisted across "restarts" keep the sequence exact.
    #[test]
    fn weighted_counters_persist() {
        let c = &cands()[..3];
        let mut shared = Counters::new();
        let mut got: BTreeMap<String, u32> = BTreeMap::new();
        for _ in 0..10 {
            let mut restored = shared.clone();
            for _ in 0..10 {
                let d =
                    choose(req(Strategy::Weighted, Importance::High), c, &mut restored).unwrap();
                *got.entry(d.agent).or_default() += 1;
            }
            shared = restored;
        }
        assert_eq!((got["opus"], got["gpt"], got["gemini"]), (50, 30, 20));
    }

    #[test]
    fn auto_strategy() {
        let pick = |c: &[Candidate]| {
            choose(
                req(Strategy::Auto, Importance::High),
                c,
                &mut Counters::new(),
            )
            .unwrap()
            .agent
        };
        let mut c = cands();
        assert_eq!(pick(&c), "opus", "equal scores: ties keep config order");
        c[1].headroom = 0.9;
        assert_eq!(pick(&c), "gpt", "more headroom");
        c[2].headroom = 0.8;
        c[2].reset_in = Some(Duration::from_hours(1));
        assert_eq!(
            pick(&c),
            "gemini",
            "headroom that resets soon is worth more"
        );
        c[2].api = true;
        assert_eq!(pick(&c), "gpt", "API pools rank below subscriptions");
        // D-093: a fallback only; it works when nothing else can, whatever the strategy.
        c[2].headroom = 1.0;
        let all_but = |api: &str| {
            let mut c = c.clone();
            for x in &mut c {
                x.excluded = x.agent != api;
            }
            c
        };
        for strategy in [Strategy::Ordered, Strategy::Weighted, Strategy::Auto] {
            let req = Request {
                strategy,
                importance: Importance::Normal,
                any_tier: false,
            };
            let mut counters = Counters::default();
            assert_ne!(
                choose(req, &c, &mut counters).unwrap().agent,
                "gemini",
                "{strategy:?}"
            );
            assert_eq!(
                choose(req, &all_but("gemini"), &mut counters)
                    .unwrap()
                    .agent,
                "gemini",
                "{strategy:?}: the API pool when it is all there is"
            );
        }
    }
}
