# OpenChef user guide

How to use OpenChef day to day. The design behind each feature is in
[`architecture.md`](architecture.md); the reasons are in
[`decisions/log.md`](decisions/log.md).

## A first task, from request to merged result

Two real requests, start to finish, on a tiny Python repository (`cart.py` with a
`subtotal()` function and one test). They were recorded in the TUI on 2026-12-09 with
Claude Code, Codex and Antigravity configured; Chef ran on `opus`. The output below is
trimmed but not edited.

### 1. Ask Chef

Run `openchef` inside the repository, or anywhere and name the project ("in shop, add a
discount code…"): Chef finds it and moves there, and picks up that project's last
conversation. Tell Chef what you want:

```text
add a discount code to the cart: SAVE10 takes 10% off the subtotal, unknown codes are refused
```

Chef decides how to run it. A look, an explanation or a change that one agent finishes in a
few minutes it does itself, like Claude Code: it edits your folder directly, asks before it
runs a command, and takes its last change back when you say so. On Claude it also has what
your own Claude Code has: your connectors (Gmail, Notion, Vercel …), your skills and the
project's, the web, and Claude's own subagents for a quick look in several places at once;
it loads your connectors only when the work needs one, asks before it uses one, and "don't
ask again" remembers your answer. Anything bigger is a task with its own worktree and
OpenChef's checks. A change like this one becomes a single-step task, which OpenChef checks; a larger one, or one you ask to see
first, gets a plan (step 2). Chef says what it started and why:

```text
chef › I started this as a single-step task (eh1zc7rfar). It will add the SAVE10 code, which
       takes 10% off the subtotal, refuse any unknown code with an error, and add tests for
       both cases plus a cart with no code. I'll tell you when it's done.
       ↳ task eh1zc7rfar
```

You can go on writing while Chef works: on Claude and Codex it reads your message between
two steps and changes course; on another CLI the message waits for its next turn. The line
under the conversation says what Chef does now, or that it waits for your answer. `esc` on
an empty input stops it. The conversation and the tasks it gave out go on.

The step runs in its own git worktree on the task's branch, so your checkout is not
touched. When the agent wants to do something your rules do not allow yet, a box asks
you, the same way Claude Code does:

```text
┌ request 1 ───────────────────────────────────────────────────────────┐
│ Bash command · opus · task eh1zc7rfar                                │
│                                                                      │
│   python3 -m unittest -v                                             │
│                                                                      │
│ Do you want to proceed?                                              │
│ ❯ 1. Yes                                                             │
│   2. Yes, and don't ask again for python3 commands in this project   │
│   3. No, and tell opus what to do differently (esc)                  │
│   4. Yes, and never ask again (any project)                          │
└──────────────────────────────────────────────────────────────────────┘
```

When the work is done, Chef tells you what changed and how sure it is:

```text
chef › The discount code is done and merged into your branch as commit 061a42f8c3a3.
       - cart.py has a new total(items, code=None) function. SAVE10 takes 10% off the
       subtotal, and an unknown code raises ValueError("Unknown discount code: ..."). With no
       code, the total is the subtotal.
       - tests/test_cart.py has 3 new tests: no code, SAVE10 (8.0 becomes 7.2) and an unknown
       code.
       The agent reports that all 4 tests pass, but OpenChef did not run a check on this
       step, so that result is only the agent's word.
```

The last line matters: a single-step task with no `verify` command is only as good as
the agent's report. Steps from a plan always carry one (step 2).

### 2. Ask for a plan first

Say so when you want to see the plan before any work starts:

```text
add shipping: orders with a subtotal of 50 or more ship free, smaller ones pay 4.99.
Plan it first and show me the plan before any work starts.
```

A planner agent reads the repository (it cannot change anything) and proposes the
steps; an agent of another provider critiques the plan before you see it (the plan
council). Chef states the assumptions it made, so you can correct them:

```text
chef › I started planning the shipping change as task 7yerregphb. No work will start until
       you've seen the plan and agreed to it.
       I've assumed the 50 threshold uses the subtotal before any discount code, and that the
       4.99 shipping is added after the discount. Tell me if you want it the other way.
```

The plan then opens in a box. `↑↓` move `❯` and `enter` chooses; `1` `2` `3` are
shortcuts. `1` starts the work, `2` opens the plan in your editor, and `3` opens a field
under it: what you type goes to Chef, which changes the plan or answers (an empty field
and `enter` go back to the choices). A long plan scrolls with `pgup` `pgdn`. `esc` keeps
it for later (`/plan` brings it back). To drop the plan, tell Chef ("cancel it") or run
`openchef plan reject`.

```text
┌ plan · 7yerregphb — ↑↓ enter · esc later ──────────────────────────────────┐
│ Add shipping to the cart (cart.py): orders with a subtotal of 50 or mor…   │
│                                                                            │
│ 1. Add shipping charge to total() with tests  [high]                       │
│    files   cart.py, tests/test_cart.py                                     │
│    verify  python3 -m unittest discover -s tests -t . -v                   │
│                                                                            │
│ Would you like to proceed?                                                 │
│ ❯ 1. Yes, start the work                                                   │
│   2. Edit the plan in your editor                                          │
│   3. No, tell Chef what to change                                          │
└────────────────────────────────────────────────────────────────────────────┘
```

Each step names the files it may change and the command that proves it. The planner
marked this step `high` because it handles money, so only a frontier-tier agent may take
it; OpenChef never quietly gives it to a weaker one.

### 3. The work

Open the task in the TUI (`tab`, then `enter`) or follow it with
`openchef logs 7yerregphb -f`:

```text
◆ planning
◉ chef start_task: for conversation 1: User asked for a plan to review before any work starts.
  agent opus
  ● Read  …/cart.py
  ● Read  …/tests/test_cart.py
  ◇ plan critique by gpt (round 1)
  ◇ plan council: no blockers or majors
⏸ plan ready: Add shipping to cart total (1 step)
◆ running (plan approved by the user)
▸ Step 1: Add shipping charge to total() with tests
  agent opus
  ● Write  …/cart.py
  ● Write  …/tests/test_cart.py
  ● Bash  python3 -m unittest discover -s tests -t . -v
  ? #2 opus Bash: python3 -m unittest discover -s tests -t . -v
  · #2 allowed
  ▶ verify  python3 -m unittest discover -s tests -t . -v
  ✓ verification passed in 54ms
  ◇ review by gpt (round 1)
  ◇ review: no blockers or majors
  ✓ step 1 done (452028e3b5d2)
◆ reviewing
  ▶ verify  python3 -m unittest discover -s tests -t . -v
  ✓ verification passed in 57ms
◇ integration audit by gpt
◇ integration audit: no blockers or majors (0 reported for the report)
✔ done
```

OpenChef runs the step's `verify` command itself after the agent says it is done; a step
counts as done only when it passes. An agent of a different provider reviews the step,
and the branch is checked and audited as a whole at the end; with that audit, a step of
normal importance needs no review of its own.

In the TUI each running agent has a line under the conversation that says what it does
at this moment. Press `↓` on an empty input, or type `/view`, to watch all of them live;
`enter` fills the screen with one, `esc` goes back.

**CLIs ›** at the bottom right, or `/clis`, shows each agent CLI: whether it is signed in,
how much of its quota is used and what is missing. The daemon checks them where its agents
start, and asks each ACP agent, such as Qwen Code, whether it is signed in. While the
daemon is not running, the screen checks the CLIs itself and says that the ACP agents'
sign-in is checked when they first run. When a task's turn failed because the CLI's login
no longer works, or its plan does not include the model, the screen says so in the CLI's
own words, even if the CLI still reports itself signed in, until a turn on it works.

`space` there, or a click on **[turn off]**, turns the selected CLI off: it gets no new
step, review or council plan and is never Chef, and what runs on it finishes. Chef moves to
another CLI before its next turn. A task you pinned to that CLI waits for you. It stays off
until you turn it on again (`[clis] off` in `config.toml`).

When Chef should change its model while it has work in hand, because you chose another one
or its quota runs low, it asks you first: the new model has to read the work again, which
costs quota. **Move now** moves it with its next step; **When the work is done**, or no
answer, leaves it where it is until then. Only a quota that is used up, or a CLI you turn
off, moves it without asking.

#### Steps side by side

Steps run one after another unless you choose team mode: `ctrl+t`, or `/mode team`. New
pipelines are then planned so that independent parts are steps of their own, and those run
at the same time, each in its own worktree and, when a CLI is busy, on another one. A step
waits for the steps whose results it uses and for those that change the same files; the plan
box names them in its `after` line. It saves time only when the work has independent parts. In
return more agents run at once.

You can say who does which part: "the server by Codex, the page by Gemini". The plan box
shows it in the step's `by` line. When that CLI is out of quota, another one takes the step
and the task says so.

### 4. The result

With the default `[chef] merge = "auto"`, Chef merges finished, verified work into your
branch by itself, then tells you:

```text
chef › Shipping is done and merged into your branch as commit c692b4d2b7bf. OpenChef ran the
       step's check and it passed, and GPT's review and audit found no problems.
       - Changed behaviour: total() now always includes shipping, so a cart below 50 with no
       code now totals the subtotal plus 4.99.
```

```console
$ git log --oneline
c692b4d Add shipping to the cart (cart.py): orders with a subtotal of 50 or mor…
061a42f Add discount code support to the cart: code SAVE10 takes 10% off the su…
193392a cart with subtotal
```

Under that message, **Changes** shows the patch in a box and **Undo** asks
Chef to undo it. When the project has an `index.html` at its root, **Open page** shows
it in your browser. `/diff` shows the patch of the opened task or of the last one
that finished, `/diff <task>` of any task, `openchef diff <task>` does it in a terminal.

Your branch gets clean commits, never one per step: one commit named after the task, or
for a large task the few commits Chef chose, each saying what it does. A task that only
looked or answered changes no file and has nothing to merge; Chef passes on what it found
(ask it to run `git log --oneline -3` and it quotes the lines).

Set `[chef] merge = "ask"` in `config.toml` to have Chef wait for you, then bring the
branch in yourself with `openchef merge 7yerregphb`. `openchef report 7yerregphb` sums
up what the task did: its steps, verifications, failovers and anything still waiting for
you.

### 5. Put it online

Ask for it, at the start or at any time later ("put it on GitHub", "publish it"). Chef
pushes the merged work to the project's remote. A project that has none gets a new GitHub
repository, private unless you say public; this uses GitHub's own program, signed in once
with `gh auth login`. Tasks themselves never push.

For a website, connect that repository once at its host (on Vercel:
<https://vercel.com/new>, *Import*, *Deploy*). Each later publish then updates the site.

## What Chef remembers

A finished task leaves a short lesson about its project: which checks passed, what failed
first and what the reviewers had fixed. Chef adds its own, and you can ask for one
("remember that the tests need Node 22"). The next plan in that project reads the ones that
fit. Chef also knows how each agent did at each kind of work, and what you usually allow or
refuse.

`/memory` shows all of it. Select a lesson with the arrow keys and press `d` to forget it;
`space` on the first row turns the memory off. `openchef memory forget --all` forgets
everything. It stays on this computer, secrets are taken out, and it never allows a command
by itself.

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
A task that was already running on the host moves into the sandbox the first time
it does something risky (the request itself still waits for you), and Chef may move
one there when its work turns risky. The move is one way, its session goes on with
its work, and it never happens when you said "no sandbox". While you are away, a task
on the host that runs in `bypassPermissions` works in `acceptEdits` instead, so its
requests meet the rules below.

### What is decided while you are away

No box opens on your screen. One that is open when you leave closes, and its request is
decided like the others:

| What a task's agent does | Decision |
|---|---|
| Reads and edits inside the workspace; builds, tests, linters, formatters; read-only git | **Allowed** and recorded |
| Network (`curl`, web fetches), package installs, environment access, recursive deletes, anything OpenChef cannot parse | **Chef decides**, as you would; what it leaves undecided is **deferred**: refused for now and kept for you |
| A command that names a file outside the workspace (`cat ~/notes.txt`, `cp out.txt ~/`) | **Chef decides** on your machine; **allowed** in the sandbox, which itself refuses what the task may not touch |
| `sudo`, system files, `~/.ssh` and other private files, what your own `ask` rules name | **Deferred**: always yours |
| File edits outside the workspace; `git push` and other changes to git history | **Refused**: OpenChef's built-in protections, away or not |
| Asks you a question | Answered at once: you are away, make the most reasonable assumption and say which |

Chef asks you nothing either: it starts at once instead of planning with you first, decides
what is open as you most likely want it, and says what it assumed when it tells you the
result.

Chef's own work in your folder goes on too. What it would have asked you about runs and is
recorded, after the copy that lets you take it back. It leaves these for you and tells you:
`sudo` and system files, private files, what your `ask` rules or `critical` name, files that
run commands by themselves (`.husky`, `.vscode`), and a connector you did not allow for good,
so no mail goes out in your name. In `plan` mode it still only reads.

Your deny rules and OpenChef's built-in protections still decide first. Other things
keep working as usual: when a subscription runs out of quota the step moves to another
provider (or waits for the reset), and a step whose verification keeps failing stops
on its own, with the task in `needs_attention`, while independent steps (team mode)
finish.

Tune the classes in `config.toml`, using the permission rule syntax:

```toml
[unattended]
routine  = ["Bash(make *)", "Bash(npm run *)"]  # allowed while you are away
critical = ["Bash(docker *)"]                   # never routine; Chef's own wait for you
```

### When you come back

```sh
openchef report <task>          # steps, failovers, what was allowed, deferred and assumed
openchef deferred               # deferred requests of every task
openchef deferred approve <id>  # the agent that asked finishes that part
openchef deferred reject <id> [reason]
openchef diff <task>            # what the task changed, as a patch
openchef merge <task>           # bring the work into your branch
```

An OS notification tells you when the task finishes or stops. Approving a deferred
request resumes the agent's session with that request allowed; the step is verified
again and the work committed with a `Deferred-Approval: <id>` trailer. The task then
returns to where it was. Approve after the task has stopped; `openchef retry <task>`
continues a step that needs attention. The list shows each task's state: one that is
`done` finished without the request, so approve it only if you still want it.
