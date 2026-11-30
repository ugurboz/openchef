---
title: How OpenChef works
description: The daemon, the pipeline phases and the rules every step follows.
---

OpenChef is a local orchestrator. It does not call model APIs and has no agent loop of its
own: it drives the agent CLIs you already have (Claude Code, Codex, Antigravity) through
their own machine protocols and turns them into one workflow.

## The pipeline

1. **Plan.** A strong model reads the repository in read-only `plan` mode and returns a
   plan as validated JSON: up to seven steps, each with a prompt, a file scope, a
   verification command, a size and an importance with a reason. For important tasks,
   agents from other providers critique the plan first.
2. **Approve.** You read the plan and approve, edit or reject it.
3. **Implement.** Each step goes to the best available agent, in its own git worktree.
4. **Verify.** OpenChef runs the step's verification command itself. Agent self-reports
   are never trusted; a failure goes back to the agent as its next turn.
5. **Review and fix.** An agent from a *different* provider reviews the step's diff.
   Blocking findings go back to the author for a bounded number of fix rounds, each one
   re-verified.

`openchef run` is the short path: one step, no plan, verify and commit.

## Rules every step follows

- **The kernel decides.** Success is the exit code of a verification command run by
  OpenChef, never an agent's claim.
- **One session per attempt chain.** Retries are new turns in the same agent session, so
  the agent keeps its context. A new session starts only when the step moves to another
  subscription.
- **State is durable before it is acted on.** The task store (SQLite) is written before
  every side effect, so a crash at any point is resumable.
- **Your tree is never modified.** Agents work in worktrees; only `openchef merge` writes
  your branch.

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
