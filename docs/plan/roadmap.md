# Roadmap — OpenChef v1 in Rust

Milestones R0–R8 from `docs/architecture.md` §19, broken into task cards with an owner,
dependencies and the Go reference each one ports. Cards for the current milestones are
written out in full in `docs/plan/tasks/` and opened as GitHub issues. Cards for later
milestones are written by the lead when the milestone starts, because their exact APIs
depend on what earlier milestones produce; the owners below are the plan, not a promise.

**People:** Lead = Claude (architecture, task cards, review, merges, and the cross-cutting
core), **Uğur** (macOS), **Elif** (macOS), **İbo** (Windows). Linux runs in CI.

Size: S ≈ one session, M ≈ 2–3 sessions, L ≈ a week of sessions.

## R0 Foundation

| Card | Title | Owner | Depends on | Go reference | Size |
|---|---|---|---|---|---|
| [R0.1](tasks/R0.1-workspace-ci.md) | Cargo workspace, lints, CI on 3 OSes, templates | Lead | — | `.github/`, `.golangci.yml` | M |
| [R0.2](tasks/R0.2-core-domain.md) | `openchef-core`: domain model and state machines | Lead | R0.1 | `internal/task` | M |
| [R0.3](tasks/R0.3-procs-unix.md) | `openchef-procs`: API + macOS/Linux supervision | Lead | R0.1 | `internal/procs` | L |
| [R0.4](tasks/R0.4-procs-windows.md) | `openchef-procs`: Windows Job Objects | İbo | R0.3 | `internal/procs/*windows*` | M |
| [R0.5](tasks/R0.5-store.md) | `openchef-store`: SQLite, migrations, repositories | Elif | R0.2 | `internal/store` | L |
| [R0.6](tasks/R0.6-config.md) | `openchef-config`: TOML config, paths, validation | Uğur | R0.1 | `internal/config` | M |
| [R0.7](tasks/R0.7-cli-doctor-init.md) | `openchef-cli`: clap skeleton, `version`, `doctor`, `init` | Uğur | R0.6 | `internal/doctor`, `internal/buildinfo`, `internal/cli`, `cmd/openchef` | M |
| [R0.8](tasks/R0.8-release-dry-run.md) | `cargo-dist` release dry run in CI | İbo | R0.7 | `.goreleaser.yaml` | S |

Exit: CI green on 3 OSes; leak tests pass on 3 OSes; `openchef doctor` detects the
installed CLIs.

## R1 Spikes (run in parallel with R0)

| Card | Title | Owner | Depends on | Size |
|---|---|---|---|---|
| [R1.1](tasks/R1.1-spike-macos-seatbelt.md) | S1 macOS Seatbelt (+ S5 keep-awake on macOS) | Elif | — | M |
| [R1.2](tasks/R1.2-spike-linux-landlock.md) | S2 Linux Landlock + seccomp (+ S5 on Linux) | Lead | R0.1 | M |
| [R1.3](tasks/R1.3-spike-windows.md) | S3 Windows: CLIs, Job Objects, AF_UNIX, confinement (+ S5 on Windows) | İbo | — | L |
| [R1.4](tasks/R1.4-spike-shell-parser.md) | S4 `brush-parser` against the Go bypass corpus | Uğur | R0.1 | M |

Exit: findings merged in `docs/research/`; the lead amends §9.2 and §21.3 with the results.

## R2 Runtimes (cards written at R2 start)

| Card | Title | Owner | Go reference |
|---|---|---|---|
| R2.1 | Runtime contract, events, `linerpc`, `rawlog`, turn queue | Lead | `internal/runtime`, `linerpc`, `rawlog`, `turnq` |
| R2.2 | `openchef-fake` scriptable fake CLI | Lead | `internal/runtime/*/fake_test.go` |
| R2.3 | Claude adapter (D-006…D-013) | Lead | `internal/runtime/claude` |
| R2.4 | Codex adapter (D-003…D-005) | Uğur | `internal/runtime/codex` |
| R2.5 | agy adapter (D-015…D-017) | Elif | `internal/runtime/agy` |
| R2.6 | Windows live verification of all three adapters; Windows CI fixes | İbo | — |

Exit: every `testdata/` replay passes; one turn + resume live on each runtime.

## R3 Engine

| Card | Title | Owner | Go reference |
|---|---|---|---|
| R3.1 | `openchef-gitws`: worktrees, commits, patches, reset | Elif | `internal/gitws` |
| R3.2 | `openchef-api` + `openchef-daemon`: lock, socket, start/stop/status | Lead | `internal/api`, `internal/daemon` |
| [R3.3](tasks/R3.3-daemon-socket-windows.md) | Daemon socket on Windows (AF_UNIX + ACL) | İbo | `internal/daemon` (Windows parts) |
| R3.4 | Verification runner | Uğur | `internal/verify` (on `go-reference`) |
| R3.5 | Engine: step loop, retries, failover, recovery | Lead | `internal/engine` |
| R3.6 | Service + CLI `run`/`status`/`logs -f`/`cancel`/`retry`, live renderer, kill-the-daemon e2e | Lead + Uğur (CLI renderer) | `internal/service`, `internal/cli`, `internal/e2e` |

## R4 Permissions, quota, selection, sandbox

| Card | Title | Owner |
|---|---|---|
| R4.1 | Rules, layered settings, evaluator, shell parsing (from S4) | Uğur |
| R4.2 | Approval queue, modes, `ask_user` MCP server | Lead |
| R4.3 | Quota: windows, merge rules, health, L1/L2/L3, probes, kill switch | Elif |
| R4.4 | Router: tiers, effort, strategies; admission | Uğur |
| R4.5 | `openchef-sandbox` macOS (from S1) | Elif |
| R4.6 | `openchef-sandbox` Linux (from S2) | Lead |
| R4.7 | `openchef-sandbox` Windows (from S3) | İbo |
| R4.8 | Sandbox wiring into adapters and verification; `doctor` checks | Lead |

## R5 Pipeline and debate

| Card | Title | Owner |
|---|---|---|
| R5.1 | Planner, plan schema, repair turn, approval with edits | Lead |
| R5.2 | Findings schema, reviewer, review → fix loop | Lead |
| R5.3 | Plan council, arbiter, disputed findings | Uğur |
| R5.4 | Circuit breakers: stagnation, quota, budget | Lead |
| R5.5 | `team` mode, merge queue, `merge` | Elif |
| R5.6 | Integration audit + fake-CLI multi-provider e2e | İbo |

## R6 TUI — Elif (lead UI), Uğur (slash commands, approvals modal), İbo (Windows terminal parity)

| Card | Title | Owner |
|---|---|---|
| R6.1 | TUI skeleton: app loop, daemon connection, task list, live task view | Elif |
| R6.2 | Input line, submitting tasks, slash commands | Uğur |
| R6.3 | Approvals and questions modal; plan approval with edit | Uğur |
| R6.4 | Debate view (findings by phase and round) and diff rendering | Elif |
| R6.5 | ~~Progress tree widget~~ superseded by R6.7 (D-045) | — |
| [R6.6](tasks/R6.6-windows-terminal.md) | Windows terminal parity (after R6.7) | İbo |
| [R6.7](tasks/R6.7-tui-redesign.md) | TUI redesign: agent grid, quota column, stage tree, Claude Code footer, `/model` (a–e) | Lead |

R6.7 replaces the R6.5 progress tree (D-045): a fixed four-level stage tree in the right
column under the per-CLI quota and the task list, agents in a grid in the centre, and a
Claude Code style footer. A desktop version (macOS menu bar / Windows tray) is post-v1
with the graphical clients (§22).

## R7 Unattended — risk classes and deferred queue (Uğur), keep-awake (İbo), report (Elif), sandbox defaults and overnight e2e (Lead)

| Card | Title | Owner |
|---|---|---|
| [R7.1](tasks/R7.1-unattended-risk.md) | `--unattended`, risk classes, deferred requests, away answers (D-044) | Uğur |
| [R7.2](tasks/R7.2-deferred-approve.md) | Approving a deferred request resumes the step and re-verifies | Lead |
| [R7.3](tasks/R7.3-keep-awake.md) | Keep-awake while an unattended task is active; `doctor` sleep checks | İbo |
| [R7.4](tasks/R7.4-report.md) | Unattended report: `openchef report`, notification, TUI view | Elif |
| [R7.P](tasks/R7.P-projects.md) | Projects: memory and local search, from any folder (D-053) | Lead |
| [R7.5](tasks/R7.5-sandbox-defaults-e2e.md) | Sandbox defaults and the overnight e2e (R7 exit) | Lead |

R7 also brings **Chef** (D-046, [card](tasks/R7-chef.md)): one supervising agent for the
daemon that answers permission requests rules leave open (critical ones stay with the
user unless the task is sandboxed) and steers the other agents with full authority over
plans and tasks. Order: R7.1 risk classes → R7.C1–C4 Chef → R7.2 onwards.

## R7.O The office — the user talks only to Chef (part of v0.1)

Design: [`2026-12-03-chef-office-design.md`](2026-12-03-chef-office-design.md); card:
[`R7.O-office.md`](tasks/R7.O-office.md). Chef is the product: the user talks only to
Chef, Chef plans with the user, prepares tasks, picks the CLI per task, runs several
sessions within the user's limits, checks results, merges, and never switches off.

| Card | Title | Owner |
|---|---|---|
| R7.O1 | Conversations: store, API, events | Lead |
| R7.O2 | Chef's office tools (`say`, `start_task`, `task_status`, `approve_plan`, `merge_task`) and recorded consent | Lead |
| R7.O3 | Chef never switches off: automatic successor, all-pools-exhausted wait (absorbs #107 C1b) | Lead |
| R7.O4 | TUI: chat in the centre, agent strip, `/resume`, `/new`, `--continue` | Elif |
| R7.O5 | Capacity line, Chef sparing its own pool (`spare_below`), `init` limit suggestions | Lead |
| R7.O6 | `/settings` screen, `auto_start` / `merge` settings, `openchef chat` | Elif |

Order: O1 → O2 → O3 (lead) while O4 waits for O1's API; O5 after O2; O6 last. R7.5's
overnight e2e runs through the office.

## R8 Release — `cargo-dist` + Homebrew tap (Uğur), winget/Scoop + Windows signing (İbo), docs and examples (Elif), security notes and v1.0.0 (Lead)

**R8.0 — Codebase hygiene audit (Lead), first in R8, before any release work.** The
maintainer asked (2026-12-01) that the repository be checked for clutter before launch:
unused dependencies and `pub` items, dead or duplicated helpers, modules over ~800 lines
that should split, stray or empty files, stale task cards and docs that no longer match
the code, and a consolidated decision log. Output: one issue per finding, fixed before
v1.0.0.

Prepared early on branch `infra/dist-site` (D-083), merged at launch: cargo-dist with the
Homebrew tap, musl fallback, attestations, SBOM, pinned actions and the CI gate before
release builds; the Starlight site in `site/` with the generated CLI reference;
SECURITY.md and issue forms. Remaining for R8: winget/Scoop and code signing, examples,
v1.0.0.

**Website (decided 2026-12-07).** The site's root is a landing page
(`site/src/pages/index.astro`, dressed as a kitchen: "Yes, Chef.", a working quota slider,
a real run as a kitchen ticket, real TUI captures); the docs stay under the same base.
Hosting for v0.1: **GitHub Pages** (`ugurboz.github.io/openchef`), already wired in
`site.yml`; no extra account. Later, maintainer's call: a custom domain (bought by the
maintainer; only `site` and `base` in `astro.config.mjs` change), and Vercel only if
per-PR site previews become worth an extra integration. Launch day: Settings → Pages →
Source "GitHub Actions", then run `site.yml` once from main.
