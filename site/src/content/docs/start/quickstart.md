---
title: Quickstart
description: Configure OpenChef, run one verified step, then a planned and reviewed pipeline.
---

:::note[Not released yet]
OpenChef's first release (v0.1) is on its way. Until it ships there are no packages: build
it from source with `cargo install --git https://github.com/ugurboz/openchef --locked openchef`
(you need [Rust](https://rustup.rs) and `git`). The commands below work from the release on.
:::

## 1. Create the configuration

```sh
openchef init
```

`init` finds the agent CLIs on your `PATH` (`claude`, `codex`, `agy`, `opencode`, `cursor-agent` and others that speak ACP), checks their login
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

## 2. Tell Chef what you want

Inside a project folder (a git repository or any folder), start the TUI:

```sh
openchef
```

You talk to Chef, the lead agent. It makes small fixes in your folder itself and gives
bigger work to the other agents. Say what you want:

```text
add a --verbose flag to the CLI
```

OpenChef starts its daemon if it is not running. Chef runs a small, clear request as a
single-step task and passes the project's test command with it; a larger one, or one
you ask to see first ("plan it first"), gets a plan. The work happens in a worktree on a
new branch `openchef/<task>`, so your own checkout is not touched while it runs. When the
agent finishes, OpenChef runs the check itself: a failure goes back to the same agent
session as its next turn, a pass is committed on the task branch.

Without the TUI, the same works from the shell:

```sh
openchef chat "add a --verbose flag to the CLI"
```

Closing the TUI only detaches it. The work keeps running in the daemon:

```sh
openchef status            # tasks and their state
openchef logs <task> -f    # follow the events again
openchef cancel <task>     # stop it
openchef -c                # reopen this folder's last conversation with Chef
```

## 3. Plan, approve and review

Ask for a plan when you want to see the work before it starts, or say "be careful" when
a mistake would hurt (deeper review, stronger agents):

```text
add rate limiting to the public API; plan it first
```

A planner agent reads the repository in read-only mode and proposes up to seven steps,
each with its own files, verification command and importance; for important work, an
agent of another provider critiques the plan first. The plan opens in a box in the TUI,
where you approve it, edit it in your editor, or tell Chef what to change. From the
shell:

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

When a task is done and verified, Chef merges it into your branch by itself and tells
you what changed (`[chef] merge = "auto"`, the default). Your branch gets clean commits,
never one per step. Set `[chef] merge = "ask"` in `config.toml` to bring the work in
yourself:

```sh
git log --stat main..openchef/<task>
openchef merge <task>
openchef report <task>     # steps, checks, reviews, approvals
```

`merge` refuses uncommitted changes to tracked files, and aborts cleanly on a conflict.
In a folder without git, the work lands in the folder itself and `openchef undo <task>`
puts it back.
