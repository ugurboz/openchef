# Security notes

What OpenChef protects and what it does not. Read this before you leave it running
overnight. The numbers in brackets (D-0xx) point to [`decisions/log.md`](decisions/log.md),
where each choice and its reason are written down.

## The short version

- OpenChef drives the agent CLIs (Claude Code, Codex, Antigravity, OpenCode, Cursor CLI,
  ACP agents such as Qwen Code) on your machine, as you, with your logins. Without
  `--sandbox`, an agent can do what you can. Your permission mode and rules decide
  what it may do without asking.
- A few protections apply always, in every mode: the built-in invariants and your deny
  rules.
- Qwen Code would run commands it takes for read-only without asking. OpenChef gives it a
  settings file so that each one meets your rules first; a system settings file of your
  administrator for Qwen Code is not read in OpenChef's sessions (D-169).
- `--sandbox` confines files, not the network. An agent in the sandbox can still send
  data out.
- Chef, the supervising agent, reads text that other agents wrote. Treat it as an
  agent that can be talked into things. Its powers are limited for that reason.
- Chef also reads, edits files and runs commands itself, in the project of the
  conversation it is handling; its commands start in that folder (D-089). It writes
  your open checkout directly under the permission mode you chose
  (D-126). Such a change gets no worktree, check or review. Before Chef's first change
  in a turn OpenChef keeps a copy of the folder, so that turn can be taken back; a
  folder it cannot copy gets no direct change. Files that run commands by themselves
  (`.husky`, `.vscode`, `.envrc`, `.mcp.json` and the like) it edits only after you say
  yes, unless a rule of yours allows edits. It moves a conversation
  to the project you name (`set_project`); its tools then act there. It meets a worker's rules there: the invariants below, your
  deny, ask and allow rules and your permission mode. What those rules would ask you
  about comes to you as a request box from Chef, in that conversation, and waits for
  your answer, as a worker's request does. While you are away nothing waits: it runs and
  is recorded, except what stays yours (see Away; D-136). One of its tools sends your project out:
  `publish` pushes the branch a task's work landed on, or for work with no task branch
  the existing branch you named, never whichever is checked out, to its remote, never by force, or to a GitHub repository it makes with
  your signed-in `gh` (private unless you said public), only when you asked for it in
  that conversation (D-104). Another writes your folder itself:
  `make_repository` runs `git init` and a first commit in a folder that is not a
  repository, only on your newest message in that conversation, never while a task works
  there. It leaves out build output, `.env` files and keys (D-103).
  `commit_changes` commits the files Chef names, and nothing else, on the branch you
  have open, only on your newest message in that conversation; your hooks do not run
  (D-127).
  `take_back` undoes a finished task's change with a new commit, or puts a plain folder
  back, only on your newest message and never over your uncommitted edits (D-116).
  Chef runs on the host, never in the sandbox.
- On Claude, Chef's session has your own Claude Code setup (D-133): your settings, hooks,
  plugins, skills, web tools and every connector you signed in to, such as mail or a
  hosting account. A repository's own settings, hooks and MCP servers stay out: Claude Code
  would run them without a question. Its skills are named to Chef, which reads them as
  files. Claude's own subagents work inside the turn, and their requests meet the same rules
  (D-135). Each use
  of a connector or the web asks you, also when your Claude Code settings allow it, unless
  you told OpenChef not to ask again or chose `bypassPermissions`. While you are away a
  connector you did not allow for good is refused; the web works and is recorded.
  Workers get none of this: their sessions stay
  restricted.

## Built-in invariants

These cannot be turned off by any mode, rule or setting (architecture §9.2):

- **Workspace:** no writes outside the task's workspace (its worktree, or the folder of
  a folder task, D-049).
- **OpenChef's own files:** agents may not read OpenChef's state and secrets in
  `~/.openchef` (the daemon token, the store), and may not edit `.openchef`, `.git` or
  `.claude` directories. A command that reads a folder holding those files (`grep -r
  token ~`) never runs without your approval, whatever the mode or rules say.
- **Git history:** agents may not commit, push, reset, rebase, check out, switch,
  merge, tag or delete branches. OpenChef owns the task's git history: it commits each
  verified step and merges finished work through `openchef merge`.

Your `deny` rules come right after the invariants and win over everything else. A rule for a
file (`Read(./.env)`) also refuses a command that names it (`cat .env`, `cp .env x`), and
allowing the command does not change that (D-138). OpenChef knows the arguments of the usual
file commands. For another program it cannot tell which words are files, so without a rule for
that program it asks.

A known limit: Claude Code is driven in `acceptEdits` mode, where it does not ask
OpenChef about every file edit, nor about simple file commands such as `rm a.txt` or
`touch` inside the workspace. There, "no writes outside the workspace" relies on
Claude Code's own working-directory boundary (D-007, D-008). The invariants and your
`deny` rules are given to Claude Code too, and it applies them to those commands. `bypassPermissions`
is refused in team mode for that reason. In a folder task (a folder without git) on the host,
nothing but your `deny` rules and the invariants bounds it: such a task can write anywhere
you can. Use `--sandbox` there when that is not what you want.

**Known gap on Windows:** Codex's own sandbox does not keep the writes of an approved
command in the workspace (D-003, D-086). OpenChef's permission rules are the only bound
there: a command that names a path outside the workspace asks, but a program that
writes elsewhere on its own is not stopped. The OS sandbox (`--sandbox`) bounds it;
while you are away, a task that turns risky moves into it (D-085).

## The OS sandbox (`--sandbox`)

`--sandbox` runs each agent session confined by the operating system (D-028, D-032,
D-036):

| Platform | How | State in v0.1 |
|---|---|---|
| macOS | Seatbelt profile per session (`sandbox-exec`) | Available |
| Linux | Landlock (and a seccomp deny list) applied by a helper before the agent starts | Available where the kernel enforces Landlock |
| Windows | AppContainer inside the task's Job Object (D-051) | Available on Windows 11 24H2 and later; refused on Windows Server, whose null device is closed to AppContainers |

- **Fail closed:** when the sandbox cannot be enforced (an old kernel, an unsupported
  platform), a `--sandbox` task is refused, and `openchef doctor` says why. It never
  runs unconfined in silence.
- **Not covered in v0.1: the network.** A sandboxed agent can still open connections.
  For that reason, network commands stay *critical* in unattended mode (they are
  deferred, see below). A Docker backend (v0.2, D-054) and network allowlists later
  address this.
- **Git directories:** a sandboxed session may write its worktree's own git admin
  directory and read the repository's objects and refs. OpenChef finds both from your
  repository, never from the worktree's `.git` file, which the agent can rewrite.
- **OpenChef's own git** in a task worktree (with or without `--sandbox`) is pinned to
  those same directories and runs no git hooks and no file system monitor, so a
  rewritten `.git` file or a hook does not make OpenChef run an agent's command. It does
  not look into a repository inside the worktree, and it stops when the worktree's own
  settings (`config.worktree`) hold something the repository's do not. Chef runs no git in
  a task's worktree: it reads the task's branch from the project's folder. It reads the
  files there without a question, with its file tool and its shell (D-170); a link that
  leads out of there asks.
- **The agent CLI's own files:** a sandboxed session may write the CLI's state
  (`~/.claude`, `~/.claude.json`, `~/.codex`, `~/.gemini`: transcripts, logins,
  caches), but not what makes the CLI run a command in later, unconfined sessions:
  Claude Code's `settings.json` and `settings.local.json`, its hooks, agents, commands,
  skills and plugins; Codex's `config.toml`, rules, prompts, skills and plugins; agy's
  settings (and OpenChef's own agy settings), extensions and binaries. On Linux and
  Windows the CLI also cannot create new entries directly in those state folders
  during the session. OpenChef creates the session folders beforehand, and an empty
  `-wal` and `-shm` next to each SQLite database there (#290). A database that a CLI
  has not made yet (its first run, or an upgrade that adds one) cannot be created in
  the sandbox. Codex then stops at start, and the session failure says to run Codex
  once outside the sandbox. `openchef doctor` says the same when Codex has no
  database at all.
- **Known gap:** `~/.claude.json` stays writable. Claude Code rewrites this one file
  during a session, and it also holds user-scope MCP servers. A sandboxed Claude
  session could add one, which a later unconfined Claude session would start.
- **Known gap on Windows:** a sandboxed process cannot open what it creates with an
  owner-only DACL (`OWNER RIGHTS`): the AppContainer check does not count it as the
  owner. Codex's stdio MCP servers do not start, so OpenChef's `ask_user` is missing
  for Codex in the sandbox (#407), and Python 3.13+ `tempfile.mkdtemp` (pip, pytest's
  `tmp_path`) fails with `PermissionError` (#432). Run such tasks without the sandbox.
- **The first sandboxed session on Windows** in a large project can take a while to
  start: Windows writes the sandbox's permission to every file the task may use. The task
  says so, and cancelling it stops the work (D-145).
- **Claude Code's commands on Windows:** Git Bash cannot start in an AppContainer, so a
  sandboxed Claude gets its PowerShell tool in place of Bash (D-129). Each call is judged
  as the command `powershell.exe -Command '…'`, by the same rules as every other command.
  A Claude Code without that tool is stopped, with the advice to update it.
- The sandbox does not replace the permission rules: the invariants and your deny
  rules still decide first.

## Away

While you are away (D-044, D-079: tell Chef, `/away`, or `openchef away on`), nothing
waits for a person once a plan is approved. Each request falls in one class:

| What an agent does | Decision |
|---|---|
| Reads and edits inside the workspace; builds, tests, linters, formatters; a Python program written into the command (D-171); read-only git | **Allowed** and recorded |
| Network, package installs, environment access, recursive deletes, anything OpenChef cannot parse | **Chef decides** (D-094); undecided: **deferred**, refused for now and kept for you |
| A command naming a file outside the workspace | **Chef decides** on the host; **allowed** in the sandbox, which refuses what the task may not touch (D-081) |
| `sudo`, system and private files, what your own `ask` rules name | **Deferred** |
| File edits outside the workspace; `git push` and other history changes | **Refused**: the invariants, away or not |
| Asks you a question | Answered at once with "assume the most reasonable option and say which" |

A test or a program an agent wrote can do whatever you can: these classes judge the command,
not the code it runs. The sandbox bounds the files that code reaches, not its network.

Chef's own requests in your folder meet the same bounds, but nobody else decides them:
what the rules would have asked you runs and is recorded (D-136). Refused and left for you
are `sudo`, system and private files, your `ask` rules and `critical` classes, files that
run commands by themselves, and connectors you did not allow for good. An agent that talks
Chef into a bad command therefore meets no person while you are away; your deny rules, the
invariants and the copy kept before its first change still hold. Choose `plan` mode for
that folder, or stay present, when that is not enough.

A task on the host that makes a deferred request moves into the OS sandbox, unless
you said "no sandbox", and Chef may move one there itself (`sandbox_task`); neither can
move a task out (D-085). A host task's session never runs in `bypassPermissions` while
you are away: it runs in `acceptEdits`, so its requests reach these classes.

When you come back, `openchef report <task>` lists what was allowed, deferred and
assumed. `openchef deferred approve <id>` lets the agent that asked do the deferred
part then (D-052). The [user guide](user-guide.md#away-let-the-work-finish-while-you-are-gone)
has the details and the `[unattended]` settings.

**`i_take_full_responsibility`** (D-055): a hidden setting in `[unattended]` that stops
deferring critical requests. They are allowed and recorded as "allowed because the user
took full responsibility". It is meant for a server or a throwaway machine. Even with
it, the invariants, your deny rules, your ask rules and mode changes still defer or
refuse. It is not in `openchef init`'s template or `--help`; the daemon log and
`openchef doctor` warn while it is on. If you set it, everything an agent can do on
that machine is your responsibility.

## Verification commands

Every check comes from an agent: the planner writes a plan step's command, and Chef
passes the command of a single-step task (#400). Before such a command runs, OpenChef
checks it as it checks an agent's command (#206, D-082):

- The invariants and your deny rules refuse it; an `allow` rule of yours or a
  read-only command lets it run.
- Otherwise the unattended risk classes decide: a routine command (builds, tests,
  linters) runs; a critical one (network, installs, anything OpenChef cannot parse)
  does not run, and the task waits for you in `needs_attention`. With
  `i_take_full_responsibility` it runs.
- The one exception is a plan you approved yourself in the plan box, which showed you
  each step's command (#309): those run as shown. The step's agent may also run
  exactly that command without asking you again (#398); a longer or chained command
  is asked as usual.
- OpenChef cannot yet ask you to approve a refused command; run it yourself if you
  trust it.

## Chef reads text that agents wrote

Chef is the agent that answers the others' permission requests and steers them
(D-046). It decides from digests that the daemon writes: task state, recent tool calls,
findings, quota. Those include summaries and commands that worker agents wrote, and in
the office Chef also reads your conversations. A worker agent can therefore try to
steer Chef with text (prompt injection). This is bounded:

- **What reaches Chef:** routine and medium requests on the host, and any request of a
  sandboxed task. A *critical* request on the host goes to you, not to Chef; while you
  are away it is deferred (D-046).
- **Order of authority:** invariants and deny rules, then `allow` rules, then the risk
  class, then Chef, then you. Chef can never allow what an invariant or a deny rule
  refuses.
- **Only OpenChef's tools:** Chef acts through a fixed list of tools: approve or deny
  a request routed to it, message, restart or reassign an attempt, cancel a task, edit
  a plan awaiting approval, notify you and name its successor. In the office it can
  also talk to you, start tasks, approve plans and merge work (D-060, D-061). It cannot change permissions,
  rules, budgets or its own authority. The daemon checks every call. Every call,
  refused ones included, is recorded on the task with its reason.
- **Consent is a recorded message** (D-061): Chef can approve a plan or merge work
  (with `merge = "ask"`) only by naming a message *you* wrote after Chef presented that
  task. Agent text cannot stand in for it. A yes counts once, for the one task Chef
  presented last before it: your yes to the plan does not also merge the result, and
  your yes to another task does not count. The report quotes the words Chef took as a
  yes.
- **Out of sight, not out of reach** (D-057): requests Chef is deciding do not open a
  box, but `/approvals` and `openchef approvals` list them, and you can decide them
  first.

## Capability tokens on the daemon socket

Agents run as your user, so they could connect to the daemon's socket like any client
(D-048). To stop an agent from approving its own requests or controlling the daemon:

- At every start, the daemon makes a new secret and writes a **user token** to
  `~/.openchef/user.token` (owner-only). Only clients that can read it, the CLI and
  the TUI, get full access.
- Each agent session gets an **ask-only token** for its own task. With it, the session
  can only ask for an approval for that task. It cannot decide one, start tasks or stop
  the daemon.
- A session's token reaches its CLI in a config file that only that session can
  read: beside its log in `~/.openchef` (Chef's in `~/.openchef/chef`), or in its
  own private temp folder when it runs in the sandbox. It is owner-only on Unix and
  removed when the session closes; it never goes in the shared system temp folder.
- Inside the sandbox an agent cannot read `user.token`. A client without the token is
  refused. `openchef daemon stop` keeps that refusal (#194): it stops a daemon by
  signal only when the daemon wrote no token at all (an OpenChef from before tokens,
  #137).
- Limit: an agent that runs **unsandboxed** in `bypassPermissions` can read the token
  file, as it can read anything you can.

## Usage probes

To route work by how much quota is left, OpenChef asks each CLI with its own command:
`claude -p /usage`, Codex's app-server, `agy usage`. They spend no tokens.

- OpenChef never reads the login a CLI stored, and calls no provider itself (D-128).
- Turn them off at any time with `openchef quota probes off`, or `quota.probes = false` in
  `config.toml`.

## Reporting a vulnerability

Please do not open a public issue for a security problem. Use GitHub's private
vulnerability report ("Report a vulnerability" on the repository's **Security** tab).
If it is not available, write to **iletisim.ugurboz@gmail.com**. Say what you found,
how to reproduce it, and which version (`openchef version`) you used.
