# OpenChef user guide

How to use OpenChef day to day. The design behind each feature is in
[`architecture.md`](architecture.md); the reasons are in
[`decisions/log.md`](decisions/log.md).

## A first task, from request to merged result

One real run, start to finish, on a tiny Python repository (`cart.py` with a
`subtotal()` function). It was recorded with only Claude configured, so the planner ran
on `haiku` and the step on `opus`; with more providers the same flow adds a review by a
different provider. The output below is trimmed but not edited. It was recorded before
work started only through Chef (D-080); the task Chef starts shows the same lines in
`openchef logs <task> -f` and in the TUI.

### 1. Ask for the change

From inside the repository, run `openchef` and tell Chef:

```text
add a discount code to the cart: SAVE10 takes 10% off the subtotal, unknown codes are refused
```

Chef starts a pipeline for it. A planner agent reads the repository (it cannot change anything) and proposes a plan.
The task then waits for you:

```text
task j63sknx5p3 on branch openchef/j63sknx5p3
◆ planning
  agent haiku
  ● Glob  **/*
  ● Read  …/cart.py
⏸ plan ready: Add SAVE10 discount code to the cart (1 step)
  1. Add discount code validation and 10% SAVE10 discount to cart.py  [high]
     verify: python3 -m unittest discover -s tests -t .
     files: cart.py, tests/test_cart.py
approve: openchef plan approve j63sknx5p3   edit: openchef plan edit j63sknx5p3   reject: openchef plan reject j63sknx5p3
```

Each step names the files it may change and the command that proves it. The planner
marked this step `high` because it handles money, so only a frontier-tier agent may take
it; OpenChef never quietly gives it to a weaker one.

### 2. Read and approve the plan

`openchef plan j63sknx5p3` shows the plan again; `--json` adds each step's full prompt.
Change it in your editor with `openchef plan edit j63sknx5p3`, or approve it:

```sh
openchef plan approve j63sknx5p3
```

In the TUI the plan opens in a box instead: `1` approves, `2` rejects, `3` edits.

### 3. The work

The step runs in its own git worktree on the task's branch, so your checkout is not
touched. Follow it with `openchef logs j63sknx5p3 -f`, or open the task in the TUI:

```text
▸ Step 1: Add discount code validation and 10% SAVE10 discount to cart.py
  agent opus
  ● Read  …/cart.py
  ● Write  …/cart.py
  ● Write  …/tests/test_cart.py
  ● Bash  python3 -m unittest discover -s tests -t . 2>&1; echo "exit=$?"
  ▶ verify  python3 -m unittest discover -s tests -t .
  ✓ verification passed in 63ms
  ✓ step 1 done (17574b58b8d4)
◆ reviewing
  ✓ verification passed in 70ms
✔ done
```

OpenChef runs the step's `verify` command itself after the agent says it is done; a step
counts as done only when it passes. Then the branch is checked as a whole.

### 4. The result

With the default `[chef] merge = "auto"`, Chef merges finished, verified work into your
branch by itself and says so in the task's events:

```text
◉ chef merge_task: Step 1 verified and task done; merging the SAVE10 discount work as requested.; merge = auto; merged at 17574b58b8d4
```

```console
$ git log --oneline
17574b5 Add discount code validation and 10% SAVE10 discount to cart.py
d67d109 init
```

Your branch gets clean commits, never one per step: one commit named after the task, or
for a large task the few commits Chef chose, each saying what it does. A task that only
looked or answered changes no file and has nothing to merge.

Set `[chef] merge = "ask"` in `config.toml` to have Chef wait for you, then bring the
branch in yourself with `openchef merge j63sknx5p3`. `openchef report j63sknx5p3` sums
up what the task did: its steps, verifications, failovers and anything still waiting for
you.

## Away: let the work finish while you are gone

Tell Chef you are leaving ("I'm off for the night", "ben gidiyorum"), type `/away` in
the TUI, or run `openchef away on`. Chef approves the plans of the tasks you gave it and
starts nothing new on its own; OpenChef finishes the work without waiting for you, and
when you come back a report says what happened and what still needs you (§21). The
first message you send afterwards asks whether to turn away off; it never turns off by
itself, since you may only be glancing.

### Set up once

`openchef init` writes an empty `[unattended]` table with commented examples to your
`config.toml` and recommends the sandbox. Run `openchef doctor` to see whether the
sandbox works on this machine and what can still put it to sleep (a closed lid on
battery, the sleep button).

### The sandbox while away

While away, new tasks start in the OS sandbox (Seatbelt on macOS, Landlock on Linux, an
AppContainer on Windows): the agents and every verification command can write only in
the task's worktree and cannot read your private files (`~/.ssh`, `~/.aws`, browser
profiles, other repositories). The network stays open. Say "no sandbox" to Chef, use
`/away nosandbox`, or run `openchef away on --no-sandbox` to keep new tasks on the host.
Tasks that were already running keep how they started.

### What OpenChef decides while you are away

| What an agent does | Decision |
|---|---|
| Reads and edits inside the workspace; builds, tests, linters, formatters; read-only git | **Allowed** and recorded |
| Network (`curl`, web fetches), package installs, `sudo`, environment and credential access, recursive deletes, anything OpenChef cannot parse | **Deferred**: refused for now and kept for you |
| A command that names a file outside the workspace (`cat ~/notes.txt`, `cp out.txt ~/`) | **Deferred** on your machine; **allowed** in the sandbox, which itself refuses what the task may not touch |
| File edits outside the workspace; `git push` and other changes to git history | **Refused**: OpenChef's built-in protections, away or not |
| Asks you a question | Answered at once: you are away, make the most reasonable assumption and say which |

Your deny rules and OpenChef's built-in protections still decide first. Other things
keep working as usual: when a subscription runs out of quota the step moves to another
provider (or waits for the reset), and a step whose verification keeps failing stops
on its own, with the task in `needs_attention`, while independent steps (team mode)
finish.

Tune the classes in `config.toml`, using the permission rule syntax:

```toml
[unattended]
routine  = ["Bash(make *)", "Bash(npm run *)"]  # allowed while you are away
critical = ["Bash(docker *)"]                   # always deferred; wins over routine
```

### When you come back

```sh
openchef report <task>          # steps, failovers, what was allowed, deferred and assumed
openchef deferred               # deferred requests of every task
openchef deferred approve <id>  # the agent that asked finishes that part
openchef deferred reject <id> [reason]
openchef merge <task>           # bring the work into your branch
```

An OS notification tells you when the task finishes or stops. Approving a deferred
request resumes the agent's session with that request allowed; the step is verified
again and the work committed with a `Deferred-Approval: <id>` trailer. The task then
returns to where it was. Approve after the task has stopped; `openchef retry <task>`
continues a step that needs attention.
