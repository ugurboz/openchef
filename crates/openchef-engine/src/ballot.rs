//! A council's debate round (D-101): each member sees every plan under a letter, its own
//! marked, and ranks them all with a short critique; a Borda count picks the plan.

use std::fmt::Write as _;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::plan::{Plan, json_body};

/// The longest critique kept, in characters.
const CRITIQUE_MAX: usize = 1200;

/// A member's ranking of the council's plans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ballot {
    /// Every plan's letter, best first.
    pub ranking: Vec<String>,
    /// What the member found in the other plans.
    pub critique: String,
}

#[derive(Deserialize)]
struct Raw {
    ranking: Vec<String>,
    #[serde(default)]
    critique: String,
}

/// The letter of the `n`th plan (0-based): `A`, `B`, ….
#[must_use]
pub fn letter(n: usize) -> String {
    u8::try_from(n)
        .ok()
        .and_then(|n| n.checked_add(b'A'))
        .filter(u8::is_ascii_uppercase)
        .map_or_else(|| format!("P{n}"), |c| char::from(c).to_string())
}

/// The ranking's JSON Schema.
#[must_use]
pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "ranking": { "type": "array", "items": { "type": "string" } },
            "critique": { "type": "string" }
        },
        "required": ["ranking", "critique"],
        "additionalProperties": false
    })
}

/// A member's instructions: the goal, every plan under its letter (`own` is the
/// member's), and the answer it gives.
#[must_use]
pub fn prompt(goal: &str, plans: &[Plan], own: usize) -> String {
    let mut listed = String::new();
    for (n, p) in plans.iter().enumerate() {
        let mine = if n == own { " (your own plan)" } else { "" };
        let body = serde_json::to_string_pretty(p).unwrap_or_else(|_| format!("{p:?}"));
        // Writing to a String cannot fail.
        let _written = write!(listed, "\n### Plan {}{mine}\n{body}\n", letter(n));
    }
    let letters: Vec<String> = (0..plans.len()).map(letter).collect();
    format!(
        "You sit on a council: every member wrote its own plan for the goal below, without \
         seeing the others. Who wrote which plan is hidden. Read every plan and the \
         repository (you cannot change anything), then rank all {count} plans, yours \
         included, best first: which one most surely meets the goal with the least risk \
         and work. Judge the plans, not their length or style.\n\
         \n\
         Answer with JSON only: {{\"ranking\": [every letter once, best first], \
         \"critique\": \"at most a few sentences: what each other plan misses or gets \
         wrong, and what the best one does better\"}}.\n\
         Letters: {letters}.\n\
         \n\
         Goal:\n{goal}\n{listed}",
        count = plans.len(),
        letters = letters.join(", "),
    )
}

/// The repair turn's instructions.
#[must_use]
pub fn repair_prompt(problems: &[String]) -> String {
    format!(
        "Your answer is not a valid ranking: {}. Answer again with JSON only: \
         {{\"ranking\": [every letter once, best first], \"critique\": \"...\"}}.",
        problems.join("; ")
    )
}

/// Reads a ranking of `count` plans: every letter exactly once.
///
/// # Errors
///
/// Every problem found.
pub fn parse(structured: Option<&Value>, text: &str, count: usize) -> Result<Ballot, Vec<String>> {
    let raw: Raw = if let Some(v) = structured {
        serde_json::from_value(v.clone()).map_err(|e| vec![format!("schema: {e}")])?
    } else {
        let body =
            json_body(text).ok_or_else(|| vec!["the answer contains no JSON object".to_owned()])?;
        serde_json::from_str(body).map_err(|e| vec![format!("schema: {e}")])?
    };
    let letters: Vec<String> = (0..count).map(letter).collect();
    let ranking: Vec<String> = raw
        .ranking
        .iter()
        .map(|l| l.trim().trim_start_matches("Plan ").trim().to_uppercase())
        .collect();
    let mut problems = Vec::new();
    for l in &letters {
        match ranking.iter().filter(|r| *r == l).count() {
            1 => {}
            0 => problems.push(format!("plan {l} is missing from the ranking")),
            _ => problems.push(format!("plan {l} is ranked more than once")),
        }
    }
    for r in ranking.iter().filter(|r| !letters.contains(r)) {
        problems.push(format!("{r:?} is not a plan's letter"));
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    Ok(Ballot {
        ranking,
        critique: raw.critique.trim().chars().take(CRITIQUE_MAX).collect(),
    })
}

/// The Borda score of each of `count` plans: on every ballot, the best of `count` plans
/// gets `count - 1` points and the last none.
#[must_use]
pub fn scores(count: usize, ballots: &[&Ballot]) -> Vec<u32> {
    let mut out = vec![0_u32; count];
    for b in ballots {
        for (place, l) in b.ranking.iter().enumerate() {
            if let Some(n) = (0..count).position(|n| letter(n) == *l) {
                let points = u32::try_from(count - 1 - place).unwrap_or(0);
                out[n] = out[n].saturating_add(points);
            }
        }
    }
    out
}

/// The winning plan: the highest score, the earlier letter on a tie.
#[must_use]
pub fn winner(scores: &[u32]) -> usize {
    let mut best = 0;
    for (n, s) in scores.iter().enumerate() {
        if *s > scores[best] {
            best = n;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::{Ballot, letter, parse, scores, winner};

    fn ballot(ranking: &[&str]) -> Ballot {
        Ballot {
            ranking: ranking.iter().map(|s| (*s).to_owned()).collect(),
            critique: String::new(),
        }
    }

    #[test]
    fn letters_run_a_to_z() {
        assert_eq!(
            (letter(0), letter(3), letter(25)),
            ("A".into(), "D".into(), "Z".into())
        );
    }

    /// Every letter once; `Plan b` reads as `B`; a missing, repeated or unknown letter
    /// is refused with every problem.
    #[test]
    fn a_ranking_names_every_plan_once() {
        let ok = parse(
            None,
            r#"{"ranking":["Plan b","A","c"],"critique":" fine "}"#,
            3,
        )
        .unwrap();
        assert_eq!(ok.ranking, ["B", "A", "C"]);
        assert_eq!(ok.critique, "fine");
        let bad = parse(None, r#"{"ranking":["A","A","D"],"critique":""}"#, 3).unwrap_err();
        assert_eq!(bad.len(), 4, "{bad:?}");
        assert!(parse(None, "no json", 2).is_err());
    }

    /// Borda: first of three gets 2, second 1; a tie goes to the earlier letter.
    #[test]
    fn borda_picks_the_plan_ranked_best_overall() {
        let (a, b, c) = (
            ballot(&["B", "A", "C"]),
            ballot(&["B", "C", "A"]),
            ballot(&["A", "B", "C"]),
        );
        let s = scores(3, &[&a, &b, &c]);
        assert_eq!(s, [3, 5, 1]);
        assert_eq!(winner(&s), 1);
        assert_eq!(winner(&[2, 2, 1]), 0);
    }
}
