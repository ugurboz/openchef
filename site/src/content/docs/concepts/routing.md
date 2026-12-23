---
title: Pools, agents and routing
description: How OpenChef chooses which agent does a step, and what happens when a subscription runs out.
---

## Terms

| Term | Meaning |
|---|---|
| **Provider** | A CLI family: `anthropic` (Claude Code), `openai` (Codex), `google` (Antigravity), `opencode`, `cursor`, or `acp` for the other agents. |
| **Pool** | One quota bucket you own, such as a Claude Max or ChatGPT Plus subscription. Quota is tracked per pool. |
| **Agent** | A named runtime, model and pool, such as `opus = claude / opus / claude`. Several agents can share a pool. |
| **Task** | One request you give Chef: a single step, or a plan of steps. |
| **Step** | One unit of a plan, with a prompt, a file scope and a verification command. At most seven per task. |
| **Attempt** | One agent working on one step in one session. Moving to another pool starts a new attempt. |

## Tiers and importance

Every agent has a capability **tier**: `frontier`, `standard` or `fast`. Every step has an
**importance**: `low`, `normal`, `high` or `critical`. The planner assigns importance with
a one-line reason; you can change it while approving the plan, and `/importance` in the
TUI (or asking Chef to be careful) sets the level for new tasks.

| Importance | Allowed tiers | Review |
|---|---|---|
| `low` | fast, standard | none |
| `normal` | standard, frontier | 1 reviewer from another provider |
| `high` | frontier | 1 reviewer from another provider |
| `critical` | frontier | 1 frontier reviewer from another provider |

When no allowed agent is available, the step waits. It is never silently given to a
weaker tier.

## Routing

Each phase (`plan`, `implement`, `review`, `helper`) lists the agents allowed for it in
`[routing.<phase>]`. The router keeps the agents whose pool is healthy, under its
concurrency limit and of an allowed tier, then chooses with the phase's strategy:

- **`auto`** (default): spend the subscriptions you already pay for evenly before their
  windows reset. Remaining headroom, time to reset, recent failures and cost (API pools
  rank below subscriptions) give each agent a score.
- **`weighted`**: fixed shares, such as 50 % Opus, 30 % GPT, 20 % Gemini, held exactly over
  time with a deterministic round-robin.
- **`ordered`**: the first available agent in the list.

Reviews prefer a provider different from the step's author. `/agent <name>` in the TUI
pins one agent for new tasks.

## Effort

Effort is how much a model may think: `low`, `medium`, `high`, `max`. It starts from the
step's importance and is shifted by the pool's `effort_profile`:

| Profile | Shift | Intended for |
|---|---|---|
| `minimal` | −2 | Tight quota |
| `economy` | −1 | Entry plans (Claude Pro, ChatGPT Plus, free tiers) |
| `balanced` | 0 | Large plans (Max, Ultra) and budgeted API pools |
| `quality` | +1 | Quality over quota |
| `auto` (default) | adaptive | Starts at `economy` on entry plans and `balanced` on large ones, then lowers effort when the pool is under pressure and raises it when quota would go unused at the reset |

On entry plans automatic effort never exceeds `high`. An agent's `effort` key pins it.

## Failover

When a pool runs out mid-step, OpenChef saves the partial work as a patch, gives the step
to an agent on a **different pool** and continues there. When every allowed pool is
exhausted, the task becomes `waiting_quota` and resumes after the earliest reset. See
[quota](../quota/).
