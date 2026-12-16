//! Closed vocabularies that are not state machines.

use crate::TaskStatus;

string_enum! {
    /// How a task was started.
    pub enum Kind: "task kind" {
        /// Single step, no plan; starts running.
        Run => "run",
        /// Plan → approve → implement → verify → review.
        Pipeline => "pipeline",
    }
}

impl Kind {
    /// The state a new task of this kind starts in.
    #[must_use]
    pub const fn initial_status(self) -> TaskStatus {
        match self {
            Self::Run => TaskStatus::Running,
            Self::Pipeline => TaskStatus::Planning,
        }
    }
}

string_enum! {
    /// The workspace mode (§8.1).
    pub enum Mode: "workspace mode" {
        /// One worktree, steps in sequence.
        Isolated => "isolated",
        /// Independent steps in parallel worktrees, integrated by a merge queue.
        Team => "team",
    }
}

string_enum! {
    /// What a task works in (D-049).
    pub enum Workspace: "workspace kind" {
        /// A git repository: a task worktree and branch, merged by the user.
        Git => "git",
        /// A plain folder, changed in place and tracked by a private shadow repository.
        Folder => "folder",
        /// A folder too big (or too broad) to track: changed in place, untracked.
        Plain => "plain",
    }
}

string_enum! {
    /// How a task's integration audit ended (§7.5 phase 5, D-042).
    pub enum Audit: "audit state" {
        /// Nothing to fix (or the review was skipped and verification passed).
        Clean => "clean",
        /// Blockers were found; the fix step was appended.
        Fixing => "fixing",
    }
}

string_enum! {
    /// Where a task's agents and verification run (§8.1, §21.3).
    pub enum Backend: "execution backend" {
        /// Directly on the host, in worktrees.
        Local => "local",
        /// Inside OpenChef's built-in OS sandbox, in the same worktrees.
        Sandbox => "sandbox",
    }
}

string_enum! {
    /// How much a mistake in a step would hurt (§7.4). Ordered lowest first.
    pub enum Importance: "importance" {
        /// Cheap to get wrong.
        Low => "low",
        /// The default.
        Normal => "normal",
        /// Needs a frontier agent.
        High => "high",
        /// Highlighted everywhere; deepest debate.
        Critical => "critical",
    }
}

impl Importance {
    /// The higher of `self` and `floor`.
    #[must_use]
    pub fn at_least(self, floor: Self) -> Self {
        self.max(floor)
    }
}

string_enum! {
    /// A permission mode in Claude Code's vocabulary (§9.1).
    pub enum PermissionMode: "permission mode" {
        /// Ask for everything not allowed by a rule (Claude Code's former `default`).
        Manual => "manual",
        /// File edits are accepted; commands still ask.
        AcceptEdits => "acceptEdits",
        /// Read-only by construction.
        Plan => "plan",
        /// The runtime's own classifier decides.
        Auto => "auto",
        /// Anything that would ask is refused.
        DontAsk => "dontAsk",
        /// Everything except deny rules and invariants is allowed.
        BypassPermissions => "bypassPermissions",
    }
}

string_enum! {
    /// Why a message was sent to a session (§7.2, §5.3).
    pub enum TurnKind: "turn kind" {
        /// The step prompt, first message of an attempt.
        Prompt => "prompt",
        /// The restated step plus verification failure output.
        Retry => "retry",
        /// Failover to another pool.
        Handoff => "handoff",
        /// The daemon restarted during the previous turn.
        Recovery => "recovery",
        /// A loop or idle period was detected; interrupted and redirected.
        Nudge => "nudge",
    }
}

string_enum! {
    /// How hard a model may think (§7.4). Ordered lowest first.
    pub enum Effort: "effort" {
        /// Least thinking.
        Low => "low",
        /// Balanced.
        Medium => "medium",
        /// More thinking.
        High => "high",
        /// The most the model offers.
        Max => "max",
    }
}

impl Effort {
    /// One level lower (`low` stays `low`): Chef's economy ladder (R7.O3b).
    #[must_use]
    pub const fn lowered(self) -> Self {
        match self {
            Self::Low | Self::Medium => Self::Low,
            Self::High => Self::Medium,
            Self::Max => Self::High,
        }
    }
}

string_enum! {
    /// What an attempt's agent does (D-037). Task-level roles (`plan`, `council`,
    /// `audit`) belong to step 0.
    pub enum AttemptRole: "attempt role" {
        /// Implements a step.
        Implement => "implement",
        /// Writes the plan.
        Plan => "plan",
        /// Reviews a step's diff.
        Review => "review",
        /// Critiques the plan.
        Council => "council",
        /// Settles a disputed finding.
        Arbiter => "arbiter",
        /// Reviews the whole task's diff.
        Audit => "audit",
    }
}

impl AttemptRole {
    /// Whether the role works on the task as a whole (step index 0).
    #[must_use]
    pub const fn task_level(self) -> bool {
        matches!(self, Self::Plan | Self::Council | Self::Audit)
    }
}

string_enum! {
    /// An agent's capability tier (§7.4). Ordered weakest first.
    pub enum Tier: "tier" {
        /// Haiku, Flash, free models.
        Fast => "fast",
        /// Mid-range models.
        Standard => "standard",
        /// The strongest models of each provider.
        Frontier => "frontier",
    }
}

string_enum! {
    /// How Chef changed agent (D-062, D-063), as the report lists it (#167).
    pub enum ChefMoveKind: "chef move" {
        /// Chef left an agent that failed or ran out; a successor took over.
        Successor => "successor",
        /// A step down the economy ladder: lower effort or a cheaper model.
        LadderStep => "ladder_step",
        /// Chef came back to its home agent.
        BackHome => "back_home",
    }
}

string_enum! {
    /// What an agent can take in beyond text and code (D-096): Chef gives work that
    /// needs one only to an agent that has it.
    pub enum Capability: "capability" {
        /// Understands audio (speech, recordings) without a separate transcription.
        Audio => "audio",
        /// Understands images and screenshots.
        Image => "image",
        /// Understands video.
        Video => "video",
        /// Holds very long inputs (around a million tokens).
        LongContext => "long_context",
        /// Searches and reads the web itself.
        Web => "web",
    }
}
