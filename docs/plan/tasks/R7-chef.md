# R7.C — Chef: the supervising agent

| Owner | Milestone | Depends on | Size |
|---|---|---|---|
| **Lead** | R7 | R7.1 (risk classes), R6.7d (`[models.*.chef]`) | L, five PRs |

## Goal

One agent, Chef, manages the others for the whole daemon (D-046): it answers the
permission requests that rules do not settle, watches every running task through
digests, and steers when something goes wrong, so the user is asked only about
host-critical actions.

## Packages

### R7.C1 — Chef session and digests

1. Daemon actor `chef` (D-030) owning one long-lived session on the agent resolved from
   `[models.<active profile>.chef]` (default: the plan phase's frontier agent at
   `medium`). System prompt: role, authority (below), the tools, and "be brief".
2. Digest builder: per trigger a compact JSON-in-text message: open tasks (status,
   step, phase, elapsed, attempts, last 5 tool calls as `tool(arg)` one-liners, open
   findings), quota per pool, breaker signals, pending requests. Never raw output.
   Triggers: a request routed to Chef, a stall (no event for `stall_after`), a breaker
   signal; plus a heartbeat at most every `[chef] heartbeat` (default 5 min) while any
   attempt runs; none while idle. A step boundary no longer is one (D-149).
3. Rotation: when the session's context passes 70 %, Chef writes a state summary, the
   session is replaced and starts from it.
4. `[chef] enabled = true`, `heartbeat`, `stall_after`; `/chef off|on`, `openchef chef
   status|off|on`.

### R7.C1b — Chef never runs dry (automatic quota)

1. **Reserve:** `[chef] reserve = 0.15`. When the 5-hour or weekly window of Chef's
   pool has at most that share left, the admission gate (R4.4) refuses new worker
   turns on that pool: the router picks another pool, or the step waits
   (`waiting_quota`). Running worker turns finish. The TUI quota bar shows the reserve
   as a marker and `reserved for Chef` when it is active.
2. **Economy ladder** while Chef's pool is `yellow` or below the reserve, in order:
   heartbeat ×3, triggers only (no heartbeat), effort −1, the next cheaper model of the
   same provider (`[models.*.chef]` pin respected as the ceiling). Each step is an
   event; the ladder unwinds as quota recovers.
3. **Forced provider switch:** if Chef's provider has less than one Chef turn's
   estimated cost left (after the ladder), the daemon pauses new worker turns and
   emits `chef_provider_needed`. The TUI opens a blocking dialog (it cannot be
   dismissed, only answered) listing every other provider with an agent of at least
   `standard` tier and its remaining 5-hour/weekly quota; the choice writes
   `[models.<profile>.chef]` for the session (`ctrl+s` also to config) and Chef rotates
   onto it with its state summary, then workers resume. CLI commands print the same
   notice and `openchef chef use <agent>` answers it. Meanwhile requests go to the
   user. Chef nominates its successor when the economy ladder starts (tool
   `nominate_successor(agent, reason)`; default = most headroom); the dialog preselects
   it with a countdown and after `[chef] switch_after` (default 2 min) without an
   answer, or in `--unattended` runs, Chef rotates onto the successor by itself; the
   event and the report say so.
4. **Back home after the reset:** the agent chosen in `[models.<profile>.chef]` (or by
   the user with `ctrl+s`) is Chef's *home*; a quota switch, the dialog's session-only
   choice and the unattended move are temporary. The daemon schedules a check at the
   home pool's known reset time (and re-checks on every quota observation): once the
   home pool is above the reserve again, Chef rotates back with its state summary,
   unwinds the economy ladder, emits `chef_returned`, and the report lists the round
   trip. This works unattended (the whole point for overnight runs); a switch never
   becomes permanent by itself.
5. **Fallback** only when every pool is exhausted; Chef restarts from its last summary
   on the first reset.

### R7.C2 — Chef's tools (OpenChef MCP server, Chef session only)

`approve(request, reason)`, `deny(request, reason)`, `message(attempt, text, reason)`,
`restart(attempt, reason)`, `reassign(task, attempt, agent | runtime, reason)` (exactly
one of the two, D-069), `edit_plan(task, plan, reason)` (same validation as `plan edit`), `add_step` / `remove_step(task, …, reason)`
(not for verified steps), `cancel(task, reason)`, `notify_user(text)`, `nominate_successor(agent, reason)`. Each call is an
event `chef_action {tool, target, reason}` and is checked by the daemon before it acts:
a tool can never change permissions, rules, Chef's own authority or the debate budget.

### R7.C3 — Approval routing

Order: invariants, deny rules → allow rules → R7.1 risk class → Chef → user.
- routine and medium → Chef; critical → user, except `--sandbox` tasks → Chef;
  `--unattended` + critical on the host → deferred (R7.1).
- Chef must answer within `[chef] decide_within` (default 60 s); silence, Chef off or
  out of quota → the pre-Chef path. A request Chef decided records `decided_by = chef`
  and the reason; the user can overrule a pending or a just-made decision from the TUI
  while the call has not run.
- [x] Overruling Chef (D-068): in a sandboxed task the user may decide a request Chef
  is still deciding (shown as "Chef is deciding"), the user's decision wins and Chef's
  later one is recorded as superseded; Chef's made decision is final. On the host,
  Chef's "allow" waits `[chef] overrule_window` (default 2 s, `0` off) while a TUI shows
  the task's folder; "Stop" denies it as overruled and Chef sees it in its next digest.

### R7.C4 — Visibility

TUI: Chef in the status line (model, effort, state), its decisions in the event line,
a Chef tab with the decision log; `status <task>` and the R7.4 report list Chef's
actions with reasons; Chef's pool in the quota column.

## Acceptance criteria

- [x] Fake-runtime tests (#108): routine request approved by Chef with a reason; critical on
      the host reaches the user; critical in a sandboxed task decided by Chef;
      unattended critical deferred; Chef silent → user after the timeout.
- [x] Chef cannot widen permissions (tool refused, event recorded) (#108).
- [x] (#108) Stall → digest → `restart` and `reassign` executed; `edit_plan` validated;
      `cancel` stops the task cleanly.
- [x] (#108) No Chef turn while idle; heartbeat bounded; rotation keeps decisions.
- [x] ~~`/chef off` falls back immediately~~; status line shows the state. Superseded: Chef never
      switches off (R7.O3a, #164); the status line names Chef's model and economy step (#199).
- [x] Reserve: with Chef's pool at the reserve a worker step is routed elsewhere or
      waits, while Chef's own turn is admitted (#108); quota bar marks the reserve (#149).
- [x] Economy ladder steps and unwinds: steps 1-2 (#108), steps 3-4 and back home at
      reserve 0.20 (#166).
- [x] No answer within `switch_after` or unattended → automatic move to the nominated
      successor; after the home pool resets Chef returns to its home agent (also
      unattended); all pools exhausted → Chef waits and keeps its messages (R7.O3a, #164).
- [ ] Provider exhausted → workers paused + `chef_provider_needed`, the user's choice
      resumes them with the summary, and a session-only choice does not change home.
      Open: tracked in #107.
