<p align="center">
  <img src="docs/assets/openchef.svg" width="96" height="96" alt="OpenChef">
</p>

<h1 align="center">OpenChef</h1>

<p align="center">
  <b>Yes, Chef.</b><br>
  Approve the plan and go to sleep. OpenChef runs the Claude Code, Codex and Antigravity you already have as one team, until the work is done.
</p>

<p align="center">
  <img src="docs/assets/demo.gif" width="900" alt="A request to Chef in the OpenChef terminal UI: Chef starts a task, a Claude Code agent implements it, the step is verified and merged, and Chef reports back">
  <br><sub>One request to Chef: an agent implements it, OpenChef verifies and merges it, Chef reports. A real run on Claude Haiku, sped up.</sub>
</p>

<p align="center">
  <a href="https://github.com/ugurboz/openchef/actions/workflows/ci.yml"><img src="https://github.com/ugurboz/openchef/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-f2b33d" alt="License: Apache-2.0"></a>
  <img src="https://img.shields.io/badge/status-work%20in%20progress-e3b55b" alt="Status: work in progress">
  <img src="https://img.shields.io/badge/rust-1.100-8d877d" alt="Rust 1.100">
  <a href="#contributing"><img src="https://img.shields.io/badge/PRs-welcome-8fb573" alt="PRs welcome"></a>
  <a href="https://github.com/ugurboz/openchef/discussions"><img src="https://img.shields.io/badge/discussions-join-8fb573" alt="Discussions"></a>
</p>

<p align="center">
  <b>English</b> · <a href="README.tr.md">Türkçe</a> · <a href="https://openchef-agent.vercel.app">Website</a>
</p>

> [!WARNING]
> **Not released yet.** We are working towards **v0.1**: there are no install packages,
> things change every week and there are rough edges. Try it on projects you have backed
> up, and tell us what breaks.

---

OpenChef is **not another coding agent**, and it asks for **no API key, account or new
subscription**. It drives the Claude Code, Codex and Antigravity you already installed,
with your own logins, as one kitchen under one lead, **Chef**:

- **It works until the job is done.** Approve the plan at night; in the morning the
  project is built, tested and merged. Chef stands in for you: it thinks the work
  through, runs the other agents and gives the approvals you would give.
- **Every token is well spent.** Chef spends your limits better than you could by hand:
  the strongest model for hard steps, the cheapest for easy ones, the work on the
  subscription with the most room left.
- **It never stops.** When one subscription runs out, the next carries on from the last
  checked step with the plan and a short handover note, not by re-reading the project.
  When all are out, Chef waits for the reset and resumes.
- **Only checked work lands.** Every step of a task is tested by OpenChef itself and
  reviewed by an agent from a different provider before it is merged.

Chef is a full agent itself, like Claude Code: it finds the project you name, looks
things up, explains code and makes small changes in your folder itself, under your
permission mode. It can take its last change back when you ask. Anything bigger goes to
the other agents as a task, which OpenChef checks and you can undo. While you are away,
Chef changes nothing itself.

Chef decides the agents' requests for you, at your desk and away. What reaches the
operating system (system folders, your dotfiles, `sudo`) stays yours. When you are away,
a task that turns risky moves into the sandbox and keeps building there.

<p align="center">
  <img src="docs/assets/tui-agents.png" width="900" alt="The OpenChef terminal UI: Codex implements a step while Antigravity reviews it; Chef on Claude Opus; quotas, tasks and the stage tree on the right">
  <br><sub>Codex implements a step while Antigravity (Gemini) reviews it, and Chef runs on Claude Opus. Quotas, tasks and the stage tree are on the right. A real run, not a mock-up.</sub>
</p>

## Why OpenChef

- **Every subscription, fully used.** Claude Pro/Max, ChatGPT Plus/Pro and Google AI Pro
  each come with limits. OpenChef routes work by importance and remaining quota, fails
  over when a limit hits and resumes after the reset. You decide how many sessions each
  CLI may run at once; `init` suggests it from your plan.
- **Your cooks, your way.** Steps one after another (everyday work), side by side (big
  plans, merged through one queue), or checking each other (important work); switch with
  `ctrl+t` or `/mode`, or just tell Chef to be careful.
- **A lead that never goes silent.** Chef keeps the last 20 % of its own CLI's quota for
  itself, steps down to a lower effort and then a cheaper model as that runs low, and
  hands over to another agent when it runs out, so there is always someone to answer you.
- **Agents check each other.** A council critiques the plan, another provider reviews
  every step, and a third settles disagreements. Debate depth follows the importance you
  set, so small tasks stay cheap.
- **Verification decides, not the agent.** A step is done when its command passes
  (`cargo test`, `pytest`, `npm test` …) and its change is committed, not when an agent
  says so.
- **Your files stay yours.** In a git project every task works in its own worktree and
  branch. In any other folder OpenChef keeps every change in a private shadow repository,
  so `openchef undo` puts things back.
- **Walk away.** Tell Chef you are leaving (or `/away`): Chef settles routine requests,
  a host task that turns risky moves into the sandbox and carries on there, and a report
  tells you what happened while you were gone.

## What works today

| Area | |
|---|---|
| Agents | Claude Code, Codex, Antigravity (agy): live sessions, resume, interrupts |
| More agents | OpenCode, Cursor CLI, and the ACP registry's agents such as Qwen Code |
| Chef | the lead, always on: per-project conversations, starts and merges work with your recorded consent, settles routine requests, steers stuck agents, keeps a quota reserve and hands over when its quota ends |
| Workflow | you tell Chef; it runs a small request as one step and a larger one as a plan (plan → approve → implement → review → integrate) |
| Modes | **isolated** (steps one after another) and **team** (independent steps in parallel, merged through a queue) |
| Quota | per-pool windows and resets, routing by importance, failover, waiting for resets, sessions at once per CLI |
| Review | plan council, cross-provider review and fix rounds, arbitration, circuit breakers |
| Permissions | Claude Code's modes and rule syntax, `acceptEdits` by default; read-only commands never ask, "don't ask again" is remembered per project, Chef settles routine requests and the rest come to you |
| Away | `/away` or `openchef away on`: risk classes, a risky host task moves into the sandbox, deferred requests (`openchef deferred`), keep-awake, `openchef report` |
| Sandbox | `/sandbox`: the OS confines agents and checks (Seatbelt on macOS, Landlock on Linux, AppContainer on Windows, being finished) |
| Folders | any folder, not only git repositories; `openchef undo` |
| Projects | remembers where you worked and finds a project by name from anywhere |
| Interfaces | a terminal UI (`openchef`) with a chat with Chef, a quick settings panel (`ctrl+s`) and `/settings`; `openchef chat` and a scriptable CLI; all clients of a local daemon |

**Platforms:** macOS and Linux. Windows runs, is tested on CI and has terminal parity
(console glyphs, pastes, `AltGr`); its sandbox is still being finished.

**In progress:** the Windows sandbox and the first release (Homebrew, prebuilt binaries).
See the [roadmap](#roadmap).

## Quick start

**You need:** `git` and at least one agent CLI installed and logged in: `claude`,
`codex`, `agy`, `opencode`, `cursor-agent` or another agent that speaks ACP.

```sh
brew install ugurboz/tap/openchef
```

Shell installer, PowerShell and manual downloads: the
[install guide](https://openchef-agent.vercel.app/start/install/). From source (needs
[Rust](https://rustup.rs)): `cargo install --git https://github.com/ugurboz/openchef openchef --locked`.

```sh
openchef init      # finds your CLIs, asks sessions per CLI and Chef's reserve, writes ~/.openchef/config.toml
openchef doctor    # checks CLIs, logins, configuration and the sandbox
openchef           # opens the terminal UI
```

In the TUI, tell Chef what you want and press Enter. Chef runs a small request at once and
plans a larger one, showing you the plan before anything changes. `/help` lists every
command; `ctrl+s` opens the quick settings (away, sandbox, Chef's model, mode, importance),
`/away` says you are leaving, `shift+tab` cycles the permission mode, `ctrl+t` switches
isolated/team, `/chef` shows what Chef is doing.

From the shell:

```sh
openchef status                     # tasks and their steps
openchef merge <task>               # bring a finished task into the branch it began on
openchef away on                    # you leave: routine requests pass, new tasks sandboxed
openchef deferred                   # what waited for you while you were away
openchef report <task>              # what a task did
openchef projects myapp             # find a project by name
```

A first task from request to merged result, step by step: [user guide](docs/user-guide.md#a-first-task-from-request-to-merged-result).

<p align="center">
  <img src="docs/assets/tui-done.png" width="900" alt="A finished pipeline in the TUI: implementation, verification, cross-provider review and the completed stage tree">
  <br><sub>A finished pipeline: Codex's change, the passing verification and Gemini's review, all in the task's events.</sub>
</p>

## How it works

```mermaid
flowchart LR
    you([You]) <-->|conversation| chef{{Chef}}
    chef --> plan[Plan + council]
    plan -->|your yes| impl[Implement in a worktree]
    impl --> verify{Verify}
    verify -->|fails| impl
    verify -->|passes| review[Cross-provider review]
    review -->|findings| impl
    review -->|clean| merge[Merge]
    merge -->|report| chef
```

A small daemon owns the state (SQLite), the agent sessions and the quota picture; the TUI
and the CLI talk to it over a local socket. In a git project agents never touch your
working tree: each task gets a worktree and a branch, and the result comes home through a
merge. Every decision has a written reason in [`docs/decisions/log.md`](docs/decisions/log.md).

## Roadmap

**v0.1 (in progress)**
- [x] Agents, pipeline, quota routing and failover, cross-provider review
- [x] Terminal UI, permissions, unattended mode, report
- [x] macOS and Linux sandbox, any-folder tasks, project memory
- [x] The office, core: conversations with Chef, Chef's tools and recorded consent, Chef never switches off, sessions per CLI
- [x] Windows terminal parity
- [x] The office in the TUI: chat with Chef, `/settings`, the quick panel, `openchef chat`
- [x] Away: one switch, Chef stands in, risky host tasks move into the sandbox
- [x] The overnight end-to-end run (sandbox defaults)
- [x] [Website](https://openchef-agent.vercel.app) in English, Turkish, Chinese and Spanish
- [ ] Windows sandbox
- [ ] Release: Homebrew tap, prebuilt binaries

**v0.2**
- [ ] **Docker backend:** with Docker installed, sandboxed tasks run in a container
  automatically for stronger isolation on long unattended runs. Without Docker nothing
  changes: OpenChef never requires it.
- [ ] winget and Scoop packages for Windows

**Later**
- A built-in lightweight VM per task (Virtualization.framework, KVM, Windows hypervisor)
- Network allowlists and keeping real credentials out of the confined environment
- A desktop / menu-bar companion

Details and task cards: [`docs/plan/roadmap.md`](docs/plan/roadmap.md).

## Contributing

OpenChef is built in the open and **we would love your help**, whether you write Rust or
not.

- **Try it and tell us what breaks.** [Open an issue](https://github.com/ugurboz/openchef/issues/new)
  with what you ran, what you expected and what happened.
- **Pick something up.** Issues labelled
  [`good first issue`](https://github.com/ugurboz/openchef/labels/good%20first%20issue)
  and [`help wanted`](https://github.com/ugurboz/openchef/labels/help%20wanted) are a good
  start. Say on the issue that you are on it, so nobody works twice.
- **Send a pull request.** One change per PR, based on `main`. Before you push, run the
  local gate in [`AGENTS.md`](AGENTS.md) (fmt, clippy, tests, docs, `cargo deny`). The
  same file holds the rules for AI agents working on this repository; if you code with
  one, point it there.
- **Ideas and bigger changes:** open an issue first so we can agree on the shape before
  you spend time on it.

## Support

- **Questions, ideas and showing what you built:** [GitHub Discussions](https://github.com/ugurboz/openchef/discussions)
  ([start here](https://github.com/ugurboz/openchef/discussions/336)).
- **Bugs:** [GitHub Issues](https://github.com/ugurboz/openchef/issues).
- **A security issue or anything you would rather not post in public:**
  write to **iletisim.ugurboz@gmail.com**.

## Safety notes

- OpenChef runs the agent CLIs on your machine with your logins. Outside sandbox mode they
  can do what you can; the permission mode and your rules decide what they may do without
  asking.
- Sandbox mode confines files, not the network: an agent can still send data out. The v0.2
  Docker backend and later network allowlists address this.
- Quota probes read the CLIs' stored logins and call undocumented usage endpoints to show
  how much is left. They are on by default and can be turned off with
  `openchef quota probes off`.
- What OpenChef protects and what it does not, before you run it overnight:
  [`docs/security.md`](docs/security.md).

### Normal and sandbox mode

New tasks run in **normal mode** by default: the agents work on your machine as you
would, within the permission mode and your rules. Chef stands in for you: it decides
every request, whether you are there or away, in the project and in your other
folders. What reaches the operating system (system folders, your dotfiles such as
`~/.ssh`, `sudo`) stays yours, and your own deny and ask rules bind Chef. In **sandbox mode** the agents and
every verification command run in OpenChef's OS sandbox: they write only in the task's
worktree and cannot read your private files, and Chef decides their requests within
those bounds. Switch with `/sandbox` in the TUI, which explains the difference and asks
before it changes anything; it applies to new tasks only. While you are away new tasks
start in the sandbox unless you say otherwise. `openchef doctor` says whether this
machine supports the sandbox.

## Documentation

- Website and docs: [openchef-agent.vercel.app](https://openchef-agent.vercel.app)
- User guide: [`docs/user-guide.md`](docs/user-guide.md)
- Architecture: [`docs/architecture.md`](docs/architecture.md)
- Decisions and their reasons: [`docs/decisions/log.md`](docs/decisions/log.md)
- Roadmap and task cards: [`docs/plan/`](docs/plan/roadmap.md)
- Contributing (people and agents): [`AGENTS.md`](AGENTS.md), [`docs/plan/team.md`](docs/plan/team.md)

## Team

| | | |
|---|---|---|
| **Uğur Boz** | [@ugurboz](https://github.com/ugurboz) | Lead and maintainer: architecture, engine, Chef and the office |
| **İbrahim Taşkıran** | [@Ibrahim-Taskiran](https://github.com/Ibrahim-Taskiran) | Windows: processes, sandbox, terminal parity |
| **Elif Zehra Ünal** | [@elifzehraunal](https://github.com/elifzehraunal) | Terminal UI and documentation |

OpenChef is the Rust rewrite of an earlier Go version, kept as the behavioural reference
at [`ugurboz/openchef-go`](https://github.com/ugurboz/openchef-go) (tag `go-reference`).

## License

[Apache License 2.0](LICENSE). See [`NOTICE`](NOTICE).

OpenChef is an independent project. It is not affiliated with or endorsed by Anthropic,
OpenAI or Google. Claude Code, Codex and Antigravity are their owners' products and are
used through their official CLIs under your own accounts.
