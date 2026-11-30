---
title: Quickstart
description: Configure OpenChef, run one verified step, then a planned and reviewed pipeline.
---

## 1. Create the configuration

```sh
openchef init
```

`init` finds the agent CLIs on your `PATH` (`claude`, `codex`, `agy`), checks their login
state, asks which plan each account is on and writes `~/.openchef/config.toml` with one
pool per subscription and a few agents per pool. It also asks whether OpenChef may read
your CLIs' logins to check plan usage ([quota probes](../../concepts/quota/)).

Preview the file without writing it, or answer the questions from flags:

```sh
openchef init --dry-run
openchef init --plan claude=max --plan codex=plus --quota-probes on
```

Then check that everything is usable:

```sh
openchef doctor
```

## 2. Run one step

Inside a git repository:

```sh
openchef run "add a --verbose flag to the CLI" --verify "cargo test"
```

OpenChef starts its daemon if it is not running, creates a worktree on a new branch
`openchef/<task>`, hands the prompt to the best available agent and streams what the agent
does. When the agent finishes, OpenChef runs `cargo test` in the worktree itself. A
failure goes back to the same agent session as the next turn; a pass is committed on the
task branch. Your own working tree is never touched.

`Ctrl-C` only detaches the view. The task keeps running in the daemon:

```sh
openchef status            # tasks and their state
openchef logs <task> -f    # follow the events again
openchef cancel <task>     # stop it
```

## 3. Plan, approve and review

For anything bigger than one step, use a pipeline:

```sh
openchef pipeline "add rate limiting to the public API" --verify "cargo test"
```

Add `--importance high` when a mistake would hurt (deeper review, stronger agents) and
`--mode team` to run independent steps in parallel.

A planner agent reads the repository in read-only mode and proposes up to seven steps,
each with its own files, verification and importance. The task then waits for you:

```sh
openchef plan <task>            # read the plan
openchef plan edit <task>       # change it in $EDITOR
openchef plan approve <task>    # run it
openchef plan reject <task> "too broad"
```

Each approved step is implemented, verified and, depending on its importance, reviewed
by an agent from a different provider ([review and debate](../../concepts/review/)).

## 4. Answer agents

When an agent asks for a permission your rules do not settle, or asks you a question, the
request waits in one queue:

```sh
openchef approvals
openchef approve <id>
openchef deny <id> "use the existing helper instead"
openchef answer <id> "yes, keep the old flag as an alias"
```

Unanswered requests are denied after 15 minutes.

## 5. Take the result

A finished task leaves its commits on `openchef/<task>`, like a pull request branch. Read
it with git, push it for review, or bring it into your current branch:

```sh
git log --stat main..openchef/<task>
openchef merge <task>
```

`merge` refuses uncommitted changes to tracked files, and aborts cleanly on a conflict.
