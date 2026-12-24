---
title: How OpenChef works
description: The daemon, the life of a task and the rules every step follows.
---

OpenChef is a local orchestrator. It does not call model APIs and has no agent loop of its
own: it drives the agent CLIs you already have (Claude Code, Codex, Antigravity, OpenCode, Cursor and others
that speak ACP) through
their own machine protocols and turns them into one workflow.

## From request to merged work

1. **Plan.** A strong model reads the repository in read-only `plan` mode and returns a
   plan as validated JSON: up to seven steps, each with a prompt, a file scope, a
   verification command, a size and an importance with a reason. For important tasks,
   agents from other providers critique the plan first.
2. **Approve.** You read the plan and approve it, edit it, or tell Chef what to change.
3. **Implement.** Each step goes to the best available agent, in its own git worktree.
4. **Verify.** OpenChef runs the step's verification command itself. Agent self-reports
   are never trusted; a failure goes back to the agent as its next turn.
5. **Review and fix.** An agent from a *different* provider reviews the step's diff.
   Blocking findings go back to the author for a bounded number of fix rounds, each one
   re-verified.
6. **Merge.** Chef merges the verified work into your branch as clean commits, not one
   per step, and tells you what changed. With `[chef] merge = "ask"` it waits for you.

You never start these steps yourself: you tell Chef, the lead agent, what you want, and
Chef starts the work. A small request takes the short path: one step, no plan, verify
and commit. When you say you are leaving, Chef stands in for you: it approves the plans of
your tasks and decides what would have asked you, and a task that turns risky moves into the
[sandbox](../../guides/sandbox/) and carries on there.

## Rules every step follows

- **The kernel decides.** Success is the exit code of a verification command run by
  OpenChef, never an agent's claim.
- **One session per attempt chain.** Retries are new turns in the same agent session, so
  the agent keeps its context. A new session starts only when the step moves to another
  subscription.
- **State is durable before it is acted on.** The task store (SQLite) is written before
  every side effect, so a crash at any point is resumable.
- **No task modifies your tree while it runs.** Agents work in worktrees; only a merge
  writes your branch: Chef's once the work is verified, or yours with `openchef merge`.

## One binary, one daemon

`openchef` is the CLI and the daemon (`openchef daemon`). The CLI starts the daemon on
demand. Tasks live in the daemon because they take hours, outlive terminal windows and
wait for quota resets. Agent processes are children of the daemon; if the daemon stops,
the agents stop with it, and on restart each task resumes through the CLI's own session
resume.

```sh
openchef daemon status
openchef daemon stop
```

Everything lives under `~/.openchef` (or `$OPENCHEF_HOME`): the configuration, the task
store, per-session event logs and the worktrees.
