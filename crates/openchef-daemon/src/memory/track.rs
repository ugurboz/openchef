//! How the agents did at each kind of work, from their finished attempts (#334).

use std::collections::BTreeMap;

use openchef_core::memory::{WorkKind, classify_work};
use openchef_store::FinishedAttempt;

/// Fewer attempts than this say nothing about an agent.
const ENOUGH: u32 = 5;

/// One agent's finished attempts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Track {
    pub(crate) attempts: u32,
    pub(crate) verified: u32,
    pub(crate) findings: u32,
}

impl Track {
    fn add(&mut self, other: Self) {
        self.attempts += other.attempts;
        self.verified += other.verified;
        self.findings += other.findings;
    }

    /// 1 for an agent whose work always passed, never below 0.7: the record decides
    /// between agents with about the same quota left, not against the quota.
    fn factor(self) -> f64 {
        let attempts = f64::from(self.attempts);
        let failed = f64::from(self.attempts.saturating_sub(self.verified)) / attempts;
        let findings = f64::from(self.findings) / attempts;
        (1.0 - 0.3 * failed - 0.05 * findings).clamp(0.7, 1.0)
    }
}

/// Every agent's track record by kind of work.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Tracks(BTreeMap<String, BTreeMap<WorkKind, Track>>);

impl Tracks {
    pub(crate) fn of(attempts: &[FinishedAttempt]) -> Self {
        let mut tracks = Self::default();
        for a in attempts {
            let kinds = tracks.0.entry(a.agent.clone()).or_default();
            kinds
                .entry(classify_work(&a.title, &a.files))
                .or_default()
                .add(Track {
                    attempts: 1,
                    verified: u32::from(a.verified),
                    findings: a.findings,
                });
        }
        tracks
    }

    /// How much `agent` counts for `work`, in `[0.7, 1]`: by its record there, by its
    /// whole one when that is short, and 1 when nothing much is known.
    pub(crate) fn factor(&self, agent: &str, work: WorkKind) -> f64 {
        let Some(kinds) = self.0.get(agent) else {
            return 1.0;
        };
        let here = kinds.get(&work).copied().unwrap_or_default();
        let mut all = Track::default();
        for t in kinds.values() {
            all.add(*t);
        }
        [here, all]
            .into_iter()
            .find(|t| t.attempts >= ENOUGH)
            .map_or(1.0, Track::factor)
    }

    /// By agent and kind of work.
    pub(crate) fn rows(&self) -> impl Iterator<Item = (&str, WorkKind, Track)> {
        self.0
            .iter()
            .flat_map(|(agent, kinds)| kinds.iter().map(|(k, t)| (agent.as_str(), *k, *t)))
    }

    /// The record in words, a line per agent; empty when there is none.
    pub(crate) fn describe(&self) -> String {
        let mut lines = Vec::new();
        for (agent, kinds) in &self.0 {
            let kinds: Vec<String> = kinds
                .iter()
                .map(|(work, t)| {
                    let findings = match t.findings {
                        0 => String::new(),
                        n => format!(", {n} serious findings"),
                    };
                    format!("{work} {} of {}{findings}", t.verified, t.attempts)
                })
                .collect();
            lines.push(format!("- {agent}: {}\n", kinds.join("; ")));
        }
        lines.concat()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attempts(
        agent: &str,
        title: &str,
        verified: &[bool],
        findings: u32,
    ) -> Vec<FinishedAttempt> {
        verified
            .iter()
            .map(|v| FinishedAttempt {
                agent: agent.into(),
                runtime: "claude".into(),
                model: None,
                title: title.into(),
                files: Vec::new(),
                verified: *v,
                findings,
            })
            .collect()
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn a_short_record_counts_for_nothing() {
        let t = Tracks::of(&attempts("opus", "Fix it", &[false; 4], 3));
        assert!(close(t.factor("opus", WorkKind::Bugfix), 1.0));
        assert!(close(t.factor("nobody", WorkKind::Bugfix), 1.0));
    }

    #[test]
    fn the_kind_of_work_decides_before_the_whole_record() {
        let mut all = attempts("opus", "Fix it", &[true; 5], 0);
        all.extend(attempts("opus", "Add it", &[false; 5], 0));
        let t = Tracks::of(&all);
        assert!(close(t.factor("opus", WorkKind::Bugfix), 1.0));
        assert!(close(t.factor("opus", WorkKind::Feature), 0.7));
        // Nothing known about its documentation: half of its work passed.
        assert!(close(t.factor("opus", WorkKind::Docs), 0.85));
    }

    #[test]
    fn a_bad_record_never_costs_more_than_a_third() {
        let t = Tracks::of(&attempts("opus", "Fix it", &[false; 9], 9));
        assert!(close(t.factor("opus", WorkKind::Bugfix), 0.7));
    }

    #[test]
    fn a_record_reads_as_one_line_per_agent() {
        let mut all = attempts("opus", "Fix it", &[true, false], 1);
        all.extend(attempts("opus", "Add it", &[true], 0));
        all.extend(attempts("gpt", "Update the page", &[true], 0));
        assert_eq!(
            Tracks::of(&all).describe(),
            "- gpt: general 1 of 1\n- opus: bugfix 1 of 2, 2 serious findings; feature 1 of 1\n"
        );
        assert_eq!(Tracks::default().describe(), "");
    }
}
