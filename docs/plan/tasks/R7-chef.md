# R7.C — Chef: the supervising agent

| Owner | Milestone | Depends on | Size |
|---|---|---|---|
| **Lead** | R7 | R7.1 (risk classes), R6.7d (`[models.*.chef]`) | L, four PRs |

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
   signal, a step boundary; plus a heartbeat at most every `[chef] heartbeat` (default
   5 min) while any attempt runs; none while idle.
3. Rotation: when the session's context passes 70 %, Chef writes a state summary, the
   session is replaced and starts from it.
4. `[chef] enabled = true`, `heartbeat`, `stall_after`; `/chef off|on`, `openchef chef
   status|off|on`.

### R7.C2 — Chef's tools (OpenChef MCP server, Chef session only)

`approve(request, reason)`, `deny(request, reason)`, `message(attempt, text)`,
`restart(attempt, reason)`, `reassign(step, runtime, reason)`, `edit_plan(task, plan,
reason)` (same validation as `plan edit`), `add_step` / `remove_step(task, …, reason)`
(not for verified steps), `cancel(task, reason)`, `notify_user(text)`. Each call is an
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

### R7.C4 — Visibility

TUI: Chef in the status line (model, effort, state), its decisions in the event line,
a Chef tab with the decision log; `status <task>` and the R7.4 report list Chef's
actions with reasons; Chef's pool in the quota column.

## Acceptance criteria

- [ ] Fake-runtime tests: routine request approved by Chef with a reason; critical on
      the host reaches the user; critical in a sandboxed task decided by Chef;
      unattended critical deferred; Chef silent → user after the timeout.
- [ ] Chef cannot widen permissions (tool refused, event recorded).
- [ ] Stall → digest → `restart` and `reassign` executed; `edit_plan` validated;
      `cancel` stops the task cleanly.
- [ ] No Chef turn while idle; heartbeat bounded; rotation keeps decisions.
- [ ] `/chef off` falls back immediately; status line shows the state.
