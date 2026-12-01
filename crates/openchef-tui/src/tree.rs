//! The stage tree (R6.7b, D-045): a task's progress as a fixed four-level balanced
//! binary tree of 15 nodes, the same picture for every task, so it reads at a glance
//! and doubles as the logo.
//!
//! Nodes are numbered in heap order (children of `i` are `2i+1` and `2i+2`); the eight
//! leaves (7–14) are mapped from the task's real phases. A parent is done when both
//! children are; the tree fills in post-order and the current node is the first leaf
//! that is not done.

use openchef_api::{AttemptWire, TaskDetail};

/// Nodes in the tree.
pub const NODES: usize = 15;
/// Index of the first leaf.
const FIRST_LEAF: usize = 7;

/// Each node's name, in heap order, for the path under the tree.
pub const LABELS: [&str; NODES] = [
    "task",
    "plan",
    "delivery",
    "draft",
    "council",
    "implement",
    "audit",
    "prompt",
    "proposal",
    "critique",
    "decision",
    "first steps",
    "last steps",
    "review",
    "merge",
];

/// One node's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Node {
    /// Finished.
    Done,
    /// Where the task is now.
    Current,
    /// Not reached yet.
    Todo,
    /// Not part of this task (a `run` task has no plan).
    Skipped,
}

impl Node {
    /// Finished or not part of the task: a parent of two such nodes is finished.
    const fn complete(self) -> bool {
        matches!(self, Self::Done | Self::Skipped)
    }
}

/// The 15 nodes of `d`'s tree.
#[must_use]
pub fn stages(d: &TaskDetail) -> [Node; NODES] {
    let leaves = leaves(d);
    let mut nodes = [Node::Todo; NODES];
    for (i, done) in leaves.iter().enumerate() {
        nodes[FIRST_LEAF + i] = *done;
    }
    for i in (0..FIRST_LEAF).rev() {
        let (l, r) = (nodes[2 * i + 1], nodes[2 * i + 2]);
        nodes[i] = if l == Node::Skipped && r == Node::Skipped {
            Node::Skipped
        } else if l.complete() && r.complete() {
            Node::Done
        } else {
            Node::Todo
        };
    }
    // The current node: the first unfinished leaf, unless the task has ended.
    if !ended(&d.task.status)
        && let Some(i) = (FIRST_LEAF..NODES).find(|&i| nodes[i] == Node::Todo)
    {
        nodes[i] = Node::Current;
    }
    nodes
}

/// How many nodes are finished (skipped ones count, so a finished task shows 15/15).
#[must_use]
pub fn finished(nodes: &[Node; NODES]) -> usize {
    nodes.iter().filter(|n| n.complete()).count()
}

/// The names from the root to the current node, `task › plan › draft › prompt`.
#[must_use]
pub fn path(nodes: &[Node; NODES]) -> Vec<&'static str> {
    let Some(mut i) = nodes.iter().position(|n| *n == Node::Current) else {
        return vec![LABELS[0]];
    };
    let mut names = vec![LABELS[i]];
    while i > 0 {
        i = (i - 1) / 2;
        names.push(LABELS[i]);
    }
    names.reverse();
    names
}

fn ended(status: &str) -> bool {
    matches!(status, "done" | "failed" | "cancelled")
}

fn of_role<'a>(d: &'a TaskDetail, role: &'a str) -> impl Iterator<Item = &'a AttemptWire> {
    d.attempts.iter().filter(move |a| a.role == role)
}

/// The eight leaves, from the task's status, steps and attempts.
fn leaves(d: &TaskDetail) -> [Node; 8] {
    let status = d.task.status.as_str();
    let done = |b: bool| if b { Node::Done } else { Node::Todo };
    let started = d.steps.iter().any(|s| s.status != "pending");
    let decided = started || matches!(status, "running" | "reviewing" | "done");
    let plan = if d.task.kind == "pipeline" {
        let planned = of_role(d, "plan").any(|a| a.status != "running")
            || decided
            || status == "awaiting_approval";
        let critics: Vec<&AttemptWire> = of_role(d, "council").collect();
        let critiqued =
            decided || (!critics.is_empty() && critics.iter().all(|a| a.status != "running"));
        [
            done(of_role(d, "plan").next().is_some() || decided),
            done(planned),
            done(critiqued),
            done(decided),
        ]
    } else {
        [Node::Skipped; 4]
    };
    let verified = |steps: &[openchef_api::StepWire]| {
        !steps.is_empty() && steps.iter().all(|s| s.status == "verified")
    };
    let half = d.steps.len().div_ceil(2);
    let (first, last) = d.steps.split_at(half);
    let first_done = verified(first);
    let last_done = if last.is_empty() {
        first_done
    } else {
        verified(last)
    };
    let all_verified = first_done && last_done;
    let reviewed = all_verified && of_role(d, "review").all(|a| a.status != "running");
    let merged = status == "done";
    [
        plan[0],
        plan[1],
        plan[2],
        plan[3],
        done(first_done || merged),
        done(last_done || merged),
        done(reviewed || merged),
        done(merged),
    ]
}
