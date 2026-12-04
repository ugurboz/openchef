<p align="center">
  <img src="docs/assets/openchef.svg" width="96" height="96" alt="OpenChef">
</p>

<h1 align="center">OpenChef</h1>

<p align="center">
  <b>One kitchen, many chefs.</b> A local orchestrator for the AI coding agents you already pay for.
</p>

<p align="center">
  <a href="https://github.com/ugurboz/openchef/actions/workflows/ci.yml"><img src="https://github.com/ugurboz/openchef/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-d97757" alt="License: Apache-2.0"></a>
  <img src="https://img.shields.io/badge/status-work%20in%20progress-e3b55b" alt="Status: work in progress">
  <img src="https://img.shields.io/badge/rust-1.100-8d877d" alt="Rust 1.100">
</p>

<p align="center">
  <b>English</b> · <a href="README.tr.md">Türkçe</a>
</p>

> [!WARNING]
> **OpenChef is under active development and has not been released yet.** We are working
> towards **v0.1**. Things change from week to week, there are no install packages yet,
> and you should expect rough edges. Try it on projects you have backed up, and please
> report what breaks.

---

OpenChef drives the agent CLIs you already use (**Claude Code**, **Codex** and
**Antigravity**) through one workflow: it plans the work, lets you approve the plan,
hands each step to the best agent that still has quota, checks the result with real
commands, and has an agent from a *different* provider review and fix it. When one
subscription runs out, the work moves to another; when all of them are out, it waits
for the reset and carries on.

You can start it in a project, or from anywhere: say "continue openchef" in your home
folder and it finds the project for you.

You talk to one lead, **Chef**. Chef never does the coding itself: it plans with you,
hands each task to the right CLI and model, runs several sessions at once within your
limits, checks every result and reports back. It keeps the last 20 % of its own CLI's
quota for itself, steps down to cheaper settings as that runs low, and hands over to
another agent when it runs out, so it never goes silent.

<p align="center">
  <img src="docs/assets/tui-agents.png" width="900" alt="The OpenChef terminal UI: Codex implements a step while Claude reviews it; quotas, tasks and the stage tree on the right">
  <br><sub>Codex implements a step while Claude (Opus) reviews it. Quotas, tasks and the stage tree are on the right. A real run, not a mock-up.</sub>
</p>

## Why

- **Use every subscription you have.** Claude Pro/Max, ChatGPT Plus/Pro and Google AI
  Pro each come with limits. OpenChef routes work by importance and remaining quota,
  fails over when a limit hits, and resumes after the reset.
- **Agents check each other.** The plan is critiqued by a council, every step is
  reviewed by another provider, and disagreements go to a third one. Debate depth
  follows the importance you set, so cheap tasks stay cheap.
- **Verification decides, not the agent.** A step is done when its command passes
  (`cargo test`, `pytest`, `npm test` …) and its change is committed, not when an
  agent says so.
- **Your files stay yours.** In a git project every task works in its own worktree
  and branch; you merge when you are happy. In other folders OpenChef tracks every
  change in a private shadow repository, so `openchef undo` can put things back.
- **Walk away.** With `--unattended`, routine requests are approved by rules, critical
  ones wait for you, and you get a report of what happened while you were gone.
- **Your limits, respected.** You choose how many sessions each CLI runs at once
  (`init` suggests it from your plan); a full CLI takes no more work until a slot frees.

## What works today

| Area | |
|---|---|
| Agents | Claude Code, Codex, Antigravity (agy): live sessions, resume, interrupts |
| Workflow | `pipeline` (plan → approve → implement → review → integrate) and single-step `run` |
| Modes | **isolated** (steps one after another) and **team** (independent steps in parallel, merged through a queue) |
| Quota | per-pool windows and resets, routing by importance, failover, waiting for resets, sessions at once per CLI |
| Review | plan council, cross-provider review and fix rounds, arbitration, circuit breakers |
| Permissions | the same modes and rule syntax as Claude Code, `acceptEdits` by default; read-only commands never ask, "don't ask again" is remembered per project, Chef settles routine requests first and the rest come to you |
| Chef | the lead, always on: talks with you in per-project conversations, starts and merges work with your recorded consent, answers routine requests, steers stuck agents, keeps a quota reserve and hands over when its quota ends (the TUI chat screen is in progress) |
| Unattended | risk classes, deferred requests (`openchef deferred`), keep-awake, `openchef report` |
| Sandbox | `--sandbox`: the OS confines agents and checks (Seatbelt on macOS, Landlock on Linux) |
| Folders | works in any folder, not only git repositories; `openchef undo` |
| Projects | remembers where you worked and finds a project by name from anywhere |
| Interfaces | a terminal UI (`openchef`) and a scriptable CLI, both clients of a local daemon |

**Platforms:** macOS and Linux. Windows runs, is tested on CI and has terminal parity
(console glyphs, pastes, `AltGr`); its sandbox is still being finished.

## Quick start

There are no release packages yet; build from source.

**You need:** [Rust](https://rustup.rs) (the pinned toolchain installs itself), `git`,
and at least one agent CLI, installed and logged in: `claude`, `codex` or `agy`.

```sh
git clone https://github.com/ugurboz/openchef
cd openchef
cargo install --path crates/openchef-cli --locked

openchef init      # finds your agent CLIs, asks sessions per CLI and Chef's reserve, writes ~/.openchef/config.toml
openchef doctor    # checks CLIs, logins, configuration and the sandbox
openchef           # opens the terminal UI
```

In the TUI, type what you want and press Enter: OpenChef plans it and shows you the
plan before anything changes. `/help` lists every command; `shift+tab` cycles the
permission mode, `ctrl+t` switches isolated/team, `/model` sets models and effort.

From the shell:

```sh
openchef pipeline "add rate limiting to the login endpoint"   # plan, approve, implement
openchef run --verify "cargo test" "fix the flaky retry test"  # one step, no plan
openchef status                     # tasks and their steps
openchef merge <task>               # bring a finished task into your branch
openchef pipeline --unattended --sandbox "migrate the config loader"   # overnight
openchef deferred                   # what waited for you while you were away
openchef report <task>              # what a task did
openchef projects myapp             # find a project by name
```

<p align="center">
  <img src="docs/assets/tui-done.png" width="900" alt="A finished pipeline in the TUI: implementation, approvals, verification, cross-provider review and the completed stage tree">
  <br><sub>A finished step: every approval, the verification and Opus's review are in the task's events.</sub>
</p>

## How it works

```mermaid
flowchart LR
    you([You]) -->|request| plan[Plan]
    plan --> council[Council critique]
    council -->|approve| impl[Implement in a worktree]
    impl --> verify{Verify}
    verify -->|fails| impl
    verify -->|passes| review[Cross-provider review]
    review -->|findings| impl
    review -->|clean| merge[Integrate and commit]
    merge --> report([Report])
```

A small daemon owns the state (SQLite), the agent sessions and the quota picture; the
TUI and the CLI are its clients over a local socket. Agents never touch your working
tree directly in a git project: each task gets a worktree and a branch, and
`openchef merge` brings the result home.

## Roadmap

**v0.1 (in progress)**
- [x] Agents, pipeline, quota routing and failover, cross-provider review
- [x] Terminal UI, permissions, Chef, unattended mode, report
- [x] macOS and Linux sandbox, any-folder tasks, project memory
- [x] The office, core: conversations with Chef, Chef's tools and recorded consent, Chef never switches off, per-CLI session limits
- [ ] The office in the TUI: the chat screen, `/settings`, `openchef chat`
- [ ] The overnight end-to-end run (sandbox defaults)
- [x] Windows terminal parity
- [ ] Windows sandbox
- [ ] Release: Homebrew tap, prebuilt binaries, documentation site

**v0.2**
- [ ] **Docker backend:** if you have Docker installed and connected, sandboxed tasks
  run in a container automatically, with stronger isolation for long unattended runs.
  Without Docker nothing changes: OpenChef never requires it.
- [ ] winget and Scoop packages for Windows

**Later**
- Built-in lightweight VM per task (Virtualization.framework, KVM, Windows hypervisor)
- Network allowlists and keeping real credentials out of the confined environment
- OpenCode as a fourth runtime
- A desktop / menu-bar companion

Details and task cards: [`docs/plan/roadmap.md`](docs/plan/roadmap.md).

## Safety notes

- OpenChef runs the agent CLIs on your machine with your logins. Without `--sandbox`
  they can do what you can; the permission mode and your rules decide what they may do
  without asking.
- `--sandbox` confines files, not the network: an agent can still send data out. The
  v0.2 Docker backend and later network allowlists address this.
- Quota probes read the CLIs' stored logins and call undocumented usage endpoints to
  show how much is left. They are on by default and can be turned off with
  `openchef quota probes off`.

## Documentation

- Architecture: [`docs/architecture.md`](docs/architecture.md)
- Decisions and their reasons: [`docs/decisions/log.md`](docs/decisions/log.md)
- Roadmap and task cards: [`docs/plan/`](docs/plan/roadmap.md)
- Contributing (people and agents): [`AGENTS.md`](AGENTS.md), [`docs/plan/team.md`](docs/plan/team.md)

## Team

Built by Uğur Boz, İbrahim Taşkıran and Elif ([@elifzehraunal](https://github.com/elifzehraunal)). OpenChef is the Rust rewrite of an earlier Go version, kept as the
behavioural reference at [`ugurboz/openchef-go`](https://github.com/ugurboz/openchef-go)
(tag `go-reference`).

## License

[Apache License 2.0](LICENSE). See [`NOTICE`](NOTICE).

OpenChef is an independent project. It is not affiliated with or endorsed by
Anthropic, OpenAI or Google. Claude Code, Codex and Antigravity are their owners'
products and are used through their official CLIs under your own accounts.
