# Design: the office — the user talks only to Chef

*2026-12-03 · maintainer request · status: approved in principle; to be merged into the roadmap*

## Intent

Using OpenChef should feel like walking into an office and talking to the lead. The
user speaks only to Chef. Chef does not do the work: it understands the request, plans
it with the user when that is needed, prepares tasks, chooses which agent CLI does
each one, runs several at once, checks each result, gives the next task, settles the
approvals it may, and reports back. The other agents are staff the user can watch but
never has to talk to.

Today the input line turns every message into a task (plan → approve → implement →
review), and Chef only supervises in the background (D-046): it decides routed
approvals and steers stuck attempts. Nobody talks with the user, and Chef cannot start
work.

## Goals

1. **One conversation, with Chef.** The TUI's input line is a chat with Chef, Claude
   Code style: one conversation per project folder; each `openchef` start opens a new
   one, `/resume` picks an earlier one, `openchef --continue` reopens the last one. The
   history is kept by the daemon, so closing the TUI loses nothing.
2. **Planning together.** For larger work Chef starts the planning pipeline (planner +
   council, §7.5), then explains the plan in the chat in plain words, answers the
   user's questions, and applies changes (`edit_plan`). Work starts when the user says
   so ("başla"), or automatically on approval when the user chose that.
3. **Direct work.** For a clear, small request Chef skips planning and starts a single
   step at once. The user can override either way ("önce plan yapalım" / "direkt
   başla").
4. **Chef chooses the agent.** Per task Chef picks the CLI and model by difficulty and
   remaining quota: a simple task to the agent with the most quota left (e.g. agy), a
   hard one to the strongest (e.g. Claude Opus).
5. **Several agents at once.** Chef may run several sessions of the same CLI (e.g. 3
   Claude, 5 agy, 2 Codex) for a large project, within the user's per-CLI limits, and
   hands out the next task as each finishes.
6. **Chef protects its own quota.** When Chef runs on a pool (e.g. Opus on the Claude
   pool) and that pool drains, Chef gives fewer tasks to that pool and more to the
   others, before the hard reserve (R7.C1b) stops worker turns there.
7. **Everything the user chooses is a setting.** Per-CLI session limits, Chef's model,
   auto-start on plan approval, merge behaviour and the rest live in `config.toml` and
   in a TUI settings screen.

## Non-goals

- Chef writing code or plans itself. Planner, council, workers and reviewers do the
  work; Chef coordinates.
- Talking to worker agents directly. Their cells remain visible for watching only.
- A desktop or web client (§22).
- Several Chef "personalities". There is one Chef.

## Anti-goals (failure even if it works)

- The chat burns the user's Pro plan in an afternoon. Chef's turns must stay cheap: no
  raw diffs or logs in its context, summaries only (as today's digests).
- The user is asked more, not less. The office must reduce questions: Chef settles
  routine approvals (D-046/D-057), read-only commands never ask (D-056).
- Chef merges work that has not passed verification and review.
- Chef is a bottleneck: a running project stalls because Chef is busy talking.

## Constraints

- D-030 actors; D-046 Chef authority (deny rules bind Chef; Chef never widens
  permissions); D-048 capability tokens (Chef's token stays limited to its tools).
- Existing pieces to reuse: pipeline and council (§7.5), router and admission (§7.3,
  §10.3), team mode and merge queue (D-041), Chef session, digests, rotation, economy
  ladder and reserve (R7.C1, C1b), project memory (D-053, #125).
- Pools already have `max_concurrent`; it is the per-CLI session limit.

## Approaches considered

1. **Chef in front of the existing engine (chosen).** Chef gets tools to start tasks,
   approve plans, read status and write to the user; the pipeline, council, routing,
   review and merge queue do the work. Least new code; keeps cross-provider critique.
2. **Chef writes the plan in the chat.** Skips planner and council. Rejected: loses the
   council and a second provider's critique, and puts all planning on Chef's quota.
3. **A separate chat agent beside the supervising Chef.** Rejected by the maintainer:
   two brains break "one person to talk to" and double the standing quota cost.

## Design

### Conversation

- A conversation belongs to a project folder (the TUI's folder; a git repository's
  root). Stored by the daemon: `conversations` (id, folder, created, title) and
  `messages` (conversation, role user|chef, text, time, linked task ids). Events
  `chef_said` / `user_said` stream to the TUI like task events.
- The user's message is the highest-priority trigger for Chef: it is handled before
  any queued digest or heartbeat. Approval decisions Chef owes keep their own deadline
  (D-046 hand-over window), so a long chat never blocks an agent.
- Chef sees the conversation, the project's task history (D-053) and the usual digest.
  Rotation (R7.C1) summarises the conversation too.
- There is still one Chef session for the daemon (D-046). Every user message reaches it
  tagged with its conversation and folder; Chef answers with `say(conversation, …)`.
  Two projects open at once share the one Chef, as one lead serves several desks.
- **Chef is always there.** Chef is the product: there is no `/chef off` and no
  `[chef] enabled`. When Chef's quota runs out or its session fails, another model
  becomes Chef automatically (the successor of R7.C1b: the nominated one, else the
  standard-tier-or-better agent with the most quota left), resuming from Chef's last
  summary; the chat says who took over in one line. Only when every pool is exhausted
  does the chat wait for the first reset, saying when.

### Chef's new tools (OpenChef MCP server, Chef session only)

| Tool | Does |
|---|---|
| `say(conversation, text, about?)` | A message to the user in that conversation; `about` links the task a plan or result belongs to. |
| `start_task(conversation, prompt, kind=run\|pipeline, agent?, importance?, mode?)` | Starts a task for the conversation's folder. `agent` pins the CLI/model Chef chose; omitted → router decides. |
| `approve_plan(task, consent?)` | Approves a plan awaiting approval; `consent` is the user's message that agreed (see below), unless `auto_start` is on. |
| `task_status(task)` | Steps, attempts, verification and review verdicts, changed files (names and line counts, never diffs). |
| `merge_task(task)` | Merges a finished, verified and reviewed task into the user's branch and says so in the chat. With `merge = "ask"` it needs `consent` as above. |
| existing | `decide`, `message`, `restart`, `reassign`, `edit_plan`, `cancel`, `notify_user`, `nominate_successor` (R7.C2). |

The daemon checks every call as today. Consent is recorded, not inferred from wording:
Chef presents a plan with `say(…, about: task)`; `approve_plan` must name a user
message in that conversation that is newer than that presentation, unless `auto_start`
is on (the same holds for `merge_task` when `merge = "ask"`).
The message is shown with the action, so the user sees which words Chef took as a yes.
Each call is a `chef_action` event.

### Choosing agents and running many

- Chef's digest gains a **capacity line** per pool: sessions running / limit, quota
  left per window, health. Chef chooses `agent` per task from it, guided by its system
  prompt: simple → most quota left, hard → strongest tier, review → a different
  provider (already enforced by the router).
- The router keeps the final say: limits (`max_concurrent`), health, reserve and
  cooldown are enforced in code. A Chef choice the router refuses comes back as a
  tool error with the reason, and Chef picks again.
- Large projects use team mode (D-041): Chef starts one pipeline; independent steps
  run in parallel up to the limits; the merge queue integrates them. Between steps
  Chef reads `task_status` and may `edit_plan` / `reassign` / add work.

### Chef protects its pool

- New setting `[chef] spare_below = 0.40`: while Chef's pool has less than this share
  left in its 5-hour or weekly window, the router weighs that pool down for workers
  in proportion to how little is left (at `reserve` = 0.15 it is closed, as today).
  Chef's digest says so, so its own choices follow.

### Settings (all user choices)

`config.toml`, also shown and edited in a TUI `/settings` screen:

```toml
[pools.claude]
max_concurrent = 3          # sessions of this CLI at once; init suggests by plan tier

[chef]
spare_below = 0.40          # start sparing Chef's pool for workers
reserve = 0.15              # close Chef's pool for workers
auto_start = false          # start work when a plan is approved, without "başla"
merge = "auto"              # auto: Chef merges finished, verified, reviewed work; ask: Chef asks first
```

`openchef init` suggests `max_concurrent` per plan tier (Pro/Plus 2, Max/Pro-high 4,
Ultra 6) and asks. Chef's model stays in `/model` (`[models.*.chef]`).

### TUI

```
 ◉ OpenChef · ~/proje                                  │ Quota
 ─────────────────────────────────────────────────────│ claude 5h ▓▓▓░ 59%
 you  › login'e rate limit ekle                        │ ...
 chef › Planladım: 2 adım. Codex uygulayacak, Opus     │ Tasks
        inceleyecek. Başlayayım mı?                    │ ● ab12 rate limit
 you  › başla                                          │ Stage tree
 chef › Başladı. Bitince haber veririm.                │   ...
 ── watching: ◆ codex · ab12 step 1/2 implement 0m40s ─│
 › _                                                   │
```

- Centre: the conversation. Below it a one-line strip per running agent; `tab` moves
  focus to the strip and `enter` opens an agent's full view (today's grid/full view),
  `esc` returns to the chat.
- Approvals Chef hands over appear as today's Claude Code box (D-056), introduced by a
  Chef line in the chat.
- `/resume`, `/new`, `/settings`; other slash commands stay.

### Other entry points

`openchef run|pipeline` from the shell keep working and create tasks without a
conversation; Chef supervises them as today. `openchef chat "…"` sends one message to
the folder's latest conversation and prints Chef's answer (scripts, quick use).

## Delivery (one PR each, in order)

1. Store + API: conversations, messages, events; `chat/send`, `chat/list`, `chat/get`.
2. Chef tools `say`, `start_task`, `task_status`, `approve_plan`, `merge_task` with
   consent checks; user message as top-priority trigger.
3. TUI: chat centre, agent strip, `/resume`, `/new`, `--continue`.
4. Capacity line, `spare_below` weighting, `init` suggestions for `max_concurrent`.
5. `/settings` screen; `auto_start`, `merge` settings; `openchef chat`.
6. Docs: architecture §12 rewrite, D-058, README update.

## Left to the builder

- Exact Chef system-prompt wording for agent choice and plan explanations.
- Message storage limits and how many past conversations `/resume` lists.
- Layout details of the agent strip at narrow widths.

## Calls made without the maintainer (please check)

- One conversation per project folder, Claude Code style (`/resume`, `--continue`).
- Chef never writes plans; it explains and edits the planner's plan.
- Chef merges finished, verified and reviewed work by itself (`merge = "auto"`); a
  merge that conflicts is resolved by a task, never forced. (Maintainer: no asking.)
- `spare_below = 0.40` as the point where Chef starts sparing its pool.
- `init` suggestions for `max_concurrent`: Pro/Plus 2, Max 4, Ultra 6.
- Shell commands (`run`, `pipeline`) stay; `openchef chat` added.
- One Chef session serves every conversation. Chef cannot be switched off; a successor
  takes over automatically when its quota ends (maintainer decision).
- Consent for approving a plan or merging is a user message Chef must cite.
