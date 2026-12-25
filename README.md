<p align="center">
  <img src="docs/assets/openchef.svg" width="96" height="96" alt="OpenChef">
</p>

<h1 align="center">OpenChef</h1>

<p align="center">
  <b>Yes, Chef.</b><br>
  When Claude Code hits its limit, Codex carries on. OpenChef runs the coding agents you already pay for as one team, under one lead.
</p>

<p align="center">
  <img src="docs/assets/demo.gif" width="900" alt="A request to Chef in the OpenChef terminal UI: Chef starts a task, a Claude Code agent implements it, the step is verified and merged, and Chef reports back">
  <br><sub>One request to Chef: an agent implements it, OpenChef verifies and merges it, Chef reports. A real run on Claude Haiku, sped up.</sub>
</p>

<p align="center">
  <a href="https://github.com/ugurboz/openchef/actions/workflows/ci.yml"><img src="https://github.com/ugurboz/openchef/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-f2b33d" alt="License: Apache-2.0"></a>
  <img src="https://img.shields.io/badge/status-beta-e3b55b" alt="Status: beta">
  <img src="https://img.shields.io/badge/rust-1.100-8d877d" alt="Rust 1.100">
  <a href="#contributing"><img src="https://img.shields.io/badge/PRs-welcome-8fb573" alt="PRs welcome"></a>
  <a href="https://github.com/ugurboz/openchef/discussions"><img src="https://img.shields.io/badge/discussions-join-8fb573" alt="Discussions"></a>
</p>

<p align="center">
  <b>English</b> · <a href="README.tr.md">Türkçe</a> · <a href="https://openchef-agent.vercel.app">Website</a>
</p>

You already have Claude Code, Codex or Antigravity, each with its own limits, and each
stops when its limit is reached. OpenChef puts them in one terminal. You talk to one lead
agent, **Chef**; it plans the work, gives each step to the agent that fits and has quota
left, checks the result and merges it.

- **It does not stop at a limit.** When one subscription runs out, the next agent carries
  on from the last finished step. When all are out, Chef waits for the reset.
- **No agent grades its own work.** OpenChef runs your tests itself, and an agent from
  another provider reviews anything beyond small jobs. When nothing checked a change, Chef
  says so.
- **You can walk away.** Say you are leaving: Chef answers the routine requests, risky work
  moves into a sandbox, and what needs you waits with a report.
- **Your project stays yours.** Tasks work in their own git worktree. Chef makes small
  changes in your folder itself, asks before it runs a command, and can take its last
  change back.

It asks for no API key, no account and no new subscription, sends no telemetry, and never
touches your logins: it runs the official CLIs you installed.

> [!NOTE]
> **This is a beta.** Try it on projects you have in git, and
> [tell us what breaks](https://github.com/ugurboz/openchef/issues/new).

## Install

**You need** `git` and at least one of these, installed and signed in: `claude`, `codex`,
`agy`, `opencode`, `cursor-agent`, or another agent that speaks ACP (Qwen Code and others).
`cursor-agent` alone is not enough: it decides its own permissions, so OpenChef runs it only
confined and never as Chef.

```sh
brew install ugurboz/tap/openchef
```

Other ways (shell installer, Windows, from source): the
[install guide](https://openchef-agent.vercel.app/start/install/).

```sh
openchef init      # finds your CLIs and writes ~/.openchef/config.toml
openchef doctor    # checks CLIs, logins and the sandbox
openchef           # opens the terminal UI
```

Go to a project, run `openchef`, and say what you want: *"add a --verbose flag, with a
test"*. A small job starts at once; for a larger one Chef shows you the plan first.
`/help` lists the commands. The [user guide](docs/user-guide.md) walks through a first task.

<p align="center">
  <img src="docs/assets/tui-agents.png" width="900" alt="The OpenChef terminal UI: Codex implements a step while Antigravity reviews it; Chef on Claude Opus; quotas, tasks and the stage tree on the right">
  <br><sub>Codex implements a step while Antigravity (Gemini) reviews it; Chef runs on Claude Opus. A real run.</sub>
</p>

## How it works

```mermaid
flowchart LR
    you([You]) <-->|conversation| chef{{Chef}}
    chef --> plan[Plan]
    plan -->|your yes| impl[An agent works in a worktree]
    impl --> verify{Your tests}
    verify -->|fail| impl
    verify -->|pass| review[Another provider reviews]
    review -->|findings| impl
    review -->|clean| merge[Merge]
    merge -->|report| chef
```

A small daemon on your machine keeps the state (SQLite), the agent sessions and the quota
picture, so closing the terminal stops nothing. How much review a task gets follows its
importance: none for small jobs, a second and third opinion on the plan for critical ones.
More in [how OpenChef works](https://openchef-agent.vercel.app/concepts/how-it-works/) and
the [architecture](docs/architecture.md).

## What to know before you rely on it

- **Agents run with your rights.** Outside sandbox mode they can do what you can; the
  permission mode (the same modes and rules as Claude Code) decides what they do without
  asking. In a project without tests nothing but a reviewer can check their work.
- **The sandbox confines files, not the network.** An agent in it can still send data out.
  Switch with `/sandbox`; `openchef doctor` says whether your machine supports it.
- **Platforms:** macOS and Linux. Windows works and is tested on every change; in its
  sandbox Codex cannot ask you questions yet
  ([#407](https://github.com/ugurboz/openchef/issues/407)), and agy cannot work there at
  all: its login is in Windows Credential Manager, which the sandbox cannot reach.
- **The providers' rules apply.** OpenChef drives their unmodified CLIs under your own
  account. Their limits are meant for one person's ordinary use, and their terms can
  change: read them before you run it around the clock.
- The full picture: [`docs/security.md`](docs/security.md).

## What is next

A Docker backend for stronger isolation, winget and Scoop packages, and Chef remembering
what it learned about a project. See the [roadmap](docs/plan/roadmap.md).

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
