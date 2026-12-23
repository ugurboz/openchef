---
title: Review and debate
description: Cross-provider review with hard limits, so critique improves the result without burning quota.
---

Agents from different providers critique each other's plans and code, but only inside a
bounded state machine: every extra turn needs a concrete defect, every loop has a hard
round limit, and verification stays the only judge of success.

## Findings

Reviewers answer with schema-validated findings: an id, a severity (`blocker`, `major` or
`nit`), a file and line, the claim, the evidence and a proposed fix. A blocker or major
that does not point at a file (or a named contract in the plan) is downgraded to `nit`.
Only blockers and majors cause another turn; nits go to the task's record.

## How deep, by importance

| Importance | Plan council | Step review | Review–fix rounds |
|---|---|---|---|
| `low` | none | none | 0 |
| `normal` | none | 1 reviewer, other provider | 1 |
| `high` | 1 critic, other provider, ≤ 2 rounds | 1 reviewer, other provider | 2 |
| `critical` | 2 critics, two other providers if available, ≤ 3 rounds | 1 frontier reviewer, other provider | 3 |

The defaults are frugal on purpose, because most people are on entry plans. Change them
in the `[debate]` table of the [configuration](../../guides/configuration/).

## A step's loop

1. The implementer works in the step's worktree.
2. OpenChef runs the verification command; failures go back to the implementer.
3. A reviewer from another provider reads the diff in read-only mode.
4. Blockers and majors open a fix turn in the implementer's session. The implementer may
   fix a finding or rebut it with evidence. A rebuttal goes to an arbiter on a third pool
   when one exists; otherwise the finding is marked `disputed` and costs no more turns.
5. Every fix is verified again before the next round.
6. The step is committed when verification passes and nothing blocking is open, or when
   the round limit is reached, with the open findings recorded.

## Circuit breakers

- **Stagnation.** The same verification failure twice in a row, a diff that returns to an
  earlier state, or a finding reopened after its fix stops the loop. One escalation turn
  goes to a frontier agent on another pool; if that does not settle it, the step needs
  your attention.
- **Quota.** Review and council turns that the pool cannot afford are skipped and
  recorded as "skipped for quota". A blocker fix waits for quota like any other turn.
- **Budget.** `[debate] max_turns_per_task` (default: 2 × steps + 4) caps all review,
  council and fix turns of a task together.

`openchef status <task>` shows the findings, who raised them and how they were resolved.
