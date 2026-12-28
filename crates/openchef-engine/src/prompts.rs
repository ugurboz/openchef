//! Messages to agents. Every message restates the step in full (§7.2), so a resumed or
//! fresh session never depends on what an earlier turn said.

use std::fmt::Write as _;

use openchef_core::{Kind, Step, Task, Workspace};

use crate::verify::Outcome;

/// What separates a request from the changes the user made while the task ran (D-111).
pub(crate) const CHANGES: &str = "\n\nChanged by the user since:";

/// What the last step of a pipeline is held to, by its implementer, its reviewer and the
/// auditor. Seen live: every test passed and `serve` did not start; a planner told to
/// plan such a test left it out.
pub(crate) const STARTED: &str = "\
When this work is something people start (a server, a command, an app), the repository needs a \
test that starts it as its user does, in its own process, uses it once and stops it (a server \
on a free port: one real request). Tests that import its parts pass while the program does \
not start.";

/// The user's later changes of `request`, for an agent that is told about one step; empty
/// without any.
pub(crate) fn changes(request: &str) -> String {
    request
        .split_once(CHANGES)
        .map_or_else(String::new, |(_, list)| {
            format!(
                "\nThe user changed the request while the work ran. Where the step or the \
                 plan says otherwise, the change is right:{}\n",
                list.trim_end()
            )
        })
}

fn restate(t: &Task, s: &Step, total: usize) -> String {
    let mut b = format!(
        "Step {} of {total}: {}\n\n{}\n",
        s.index,
        s.title,
        s.prompt.trim()
    );
    // Writing to a String cannot fail.
    if !s.files.is_empty() {
        // The planner's guess, not a wall: told to work only there, an agent whose step
        // needed one more file wrote nothing at all.
        let _w = write!(
            b,
            "\nThe plan expects changes in {}. Keep to that; when the step cannot be finished \
             without another file, change that one too, as little as it takes, and name it in \
             your answer.\n",
            s.files.join(", ")
        );
    }
    if let Some(v) = &s.verify {
        let _w = write!(
            b,
            "\nWhen you finish, this command must pass in the workspace: {v}\n"
        );
    }
    b.push_str(
        "\nOpenChef commits your changes after verification. Do not run git commands that create commits or \
         move refs (commit, reset, rebase, checkout, switch, merge, push, tag). OpenChef also sends finished work to \
         GitHub: when the step asks for any of these, leave it out, do the rest and say so in your answer; do not \
         ask the user about it.\n",
    );
    if t.kind == Kind::Pipeline {
        let request = t.prompt.split(CHANGES).next().unwrap_or_default();
        let _w = write!(b, "\nOverall request: {}\n", request.trim());
        if s.index as usize == total {
            let _w = write!(
                b,
                "\nThis is the last step. {STARTED} Write that test when there is none, or say \
                 in your answer why it cannot run here.\n"
            );
        }
    }
    b.push_str(&changes(&t.prompt));
    b
}

pub(crate) fn step_prompt(t: &Task, s: &Step, total: usize) -> String {
    restate(t, s, total)
}

pub(crate) fn retry_prompt(t: &Task, s: &Step, total: usize, res: &Outcome) -> String {
    format!(
        "Verification {}. Fix the problem and finish the step.\n\n{}{}",
        res.summary(),
        restate(t, s, total),
        check_output(s, res)
    )
}

fn check_output(s: &Step, res: &Outcome) -> String {
    format!(
        "\nOutput of {}:\n```\n{}\n```\n",
        s.verify.as_deref().unwrap_or(""),
        res.output.trim_end_matches('\n')
    )
}

/// The deferred turn's message to the session that asked (R7.2): exactly what the
/// user approved, and nothing else to do.
pub(crate) fn deferred_prompt(summary: &str) -> String {
    format!(
        "The user approved: {summary}. Complete the part you deferred, remove its TODO, and stop."
    )
}

/// The deferred turn's message to a fresh session (R7.2): the step, then the approval.
pub(crate) fn deferred_fresh_prompt(t: &Task, s: &Step, total: usize, summary: &str) -> String {
    format!("{}\n{}\n", restate(t, s, total), deferred_prompt(summary))
}

pub(crate) fn loop_prompt(t: &Task, s: &Step, total: usize, repeats: u32) -> String {
    format!(
        "You repeated the same tool call {repeats} times in a row, so OpenChef stopped the turn. Step back, find \
         out why it is not working, and take a different approach.\n\n{}",
        restate(t, s, total)
    )
}

pub(crate) fn stall_prompt(t: &Task, s: &Step, total: usize, why: &str) -> String {
    format!(
        "OpenChef stopped the last turn: {why}. Continue from the current state of the workspace and finish the \
         step.\n\n{}",
        restate(t, s, total)
    )
}

/// Chef's message to the implementer (D-046).
pub(crate) fn chef_prompt(t: &Task, s: &Step, total: usize, message: &str) -> String {
    format!(
        "Your supervisor, Chef, stopped the last turn with a message: {message}\n\nTake it into \
         account and continue from the current state of the workspace.\n\n{}",
        restate(t, s, total)
    )
}

/// The first turn of a step Chef has tried again (D-108).
pub(crate) fn rescue_prompt(t: &Task, s: &Step, total: usize, advice: &str) -> String {
    format!(
        "Your supervisor, Chef, has this step tried again. {advice}\n\nThe earlier changes \
         are still in the workspace: look at them first, keep what is right and fix the \
         rest.\n\n{}",
        restate(t, s, total)
    )
}

/// Chef's message added to the turn about to be sent (D-046): the pending prompt, a
/// retry's test output for example, keeps its place.
pub(crate) fn chef_note(msg: &str, message: &str) -> String {
    format!("{msg}\n\nYour supervisor, Chef, adds: {message}")
}

/// What Chef tells an agent whose session moved into the OS sandbox (D-085).
pub(crate) fn confined_note(reason: &str) -> String {
    format!(
        "OpenChef moved this task into the operating system's sandbox ({reason}). Your \
         session and work are unchanged; writes outside the workspace are now refused."
    )
}

pub(crate) fn resume_prompt(t: &Task, s: &Step, total: usize) -> String {
    format!(
        "Your previous process ended unexpectedly. Check the current state of the workspace and continue.\n\n{}",
        restate(t, s, total)
    )
}

/// After a turn that left every file as it was: a resumed one (#599), or one of a step
/// whose plan expects changes.
pub(crate) fn unchanged_prompt(t: &Task, s: &Step, total: usize) -> String {
    format!(
        "No file has changed in this step, and nothing interrupts you now. If the step needs a change, \
         make it. If it needs none, say why in one sentence.\n\n{}",
        restate(t, s, total)
    )
}

/// §5.3's note followed by the message the restart interrupted.
pub(crate) fn recovery_prompt(s: &Step, interrupted: &str) -> String {
    format!(
        "The orchestrator restarted during your last turn. Check the workspace state and continue Step {}.\n\n{interrupted}",
        s.index
    )
}

/// `failed`: the step's last verification, when it failed. The program's own record, so
/// the next agent does not repeat what did not work.
pub(crate) fn handoff_prompt(
    t: &Task,
    s: &Step,
    total: usize,
    from: &str,
    last_commit: &str,
    patch: Option<&str>,
    failed: Option<&Outcome>,
) -> String {
    let check = failed.map_or_else(String::new, |o| {
        format!(
            "\nBefore you took over, the last verification of this step {}. Do not repeat what led \
             to it.\n{}",
            o.summary(),
            check_output(s, o)
        )
    });
    if t.workspace != Workspace::Git {
        // A folder task is never reset (D-049): the unfinished work is where it was left.
        let mut b = format!(
            "You are taking over this step from another agent ({from}) that ran out of quota. Its \
             unfinished changes are still in the folder as it left them: check them, keep what is \
             right, and finish the step."
        );
        b.push_str("\n\n");
        b.push_str(&restate(t, s, total));
        b.push_str(&check);
        return b;
    }
    let mut b = format!(
        "You are taking over this step from another agent ({from}) that ran out of quota. The workspace has been \
         reset to the last verified commit {}.",
        short(last_commit)
    );
    if let Some(p) = patch {
        let _w = write!(
            b,
            " Its unfinished work is saved in {p}; read it, and apply it with `git apply --binary {p}` if it helps."
        );
    }
    b.push_str("\n\n");
    b.push_str(&restate(t, s, total));
    b.push_str(&check);
    b
}

/// The first 12 characters of a commit id.
pub(crate) fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// Why the merge queue sent a team step back (D-041).
pub(crate) enum Rejected<'a> {
    /// Rebasing onto the integration branch conflicted in these files.
    Conflict(&'a [String]),
    /// The step's verification failed on top of the integration branch.
    Verify(&'a Outcome),
}

/// The turn after the merge queue rejected a step's commit: the workspace is at the
/// integration branch's tip, with the step's earlier change saved as a patch.
pub(crate) fn integration_prompt(
    t: &Task,
    s: &Step,
    total: usize,
    tip: &str,
    why: &Rejected<'_>,
    patch: Option<&str>,
) -> String {
    let mut b = format!(
        "Other steps of this task were integrated while you worked, and your finished change for this step no \
         longer fits on top of them. The workspace has been reset to the integrated work, commit {}.",
        short(tip)
    );
    match why {
        Rejected::Conflict(files) => {
            let _w = write!(
                b,
                " Applying your change conflicted in: {}.",
                files.join(", ")
            );
        }
        Rejected::Verify(o) => {
            let _w = write!(
                b,
                " On top of them, verification {}.

Output of {}:
```
{}
```
",
                o.summary(),
                s.verify.as_deref().unwrap_or(""),
                o.output.trim_end_matches('\n')
            );
        }
    }
    if let Some(p) = patch {
        let _w = write!(
            b,
            " Your earlier change is saved in {p}; read it and redo the step on the current code, keeping the \
             other steps' work."
        );
    }
    b.push_str("\n\n");
    b.push_str(&restate(t, s, total));
    b
}

/// The escalation turn (§7.5, D-040): another agent's loop on this step stopped making
/// progress; one turn on the worktree as it was left.
pub(crate) fn escalation_prompt(
    t: &Task,
    s: &Step,
    total: usize,
    from: &str,
    why: &str,
    evidence: &str,
) -> String {
    let mut b = format!(
        "You are taking over this step from another agent ({from}) whose work stopped making progress: {why}. \
         The workspace holds its changes as it left them. Find the real cause and finish the step in this one \
         turn; verification runs once after your answer.\n"
    );
    if !evidence.trim().is_empty() {
        let _w = write!(
            b,
            "\nWhat kept failing:\n```\n{}\n```\n",
            evidence.trim_end()
        );
    }
    b.push_str(
        "\nIf it concerns reviewer findings, end your answer with one line per finding you fixed: `FIXED <id>`.\n\n",
    );
    b.push_str(&restate(t, s, total));
    b
}
