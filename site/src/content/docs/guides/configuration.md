---
title: Configuration
description: The config.toml file with pools, agents, routing, quota and debate limits.
---

OpenChef keeps its files in `~/.openchef` on every operating system, like `~/.claude` and
`~/.codex`. Set `OPENCHEF_HOME` or pass `--home <dir>` to use another directory.

| File | Contents |
|---|---|
| `~/.openchef/config.toml` | Pools, agents, routing, quota, debate limits. Written by `openchef init`. |
| `~/.openchef/settings.toml` | Your [permission rules](../permissions/). |
| `<repo>/.openchef/settings.toml` | The project's permission rules, committed. |
| `<repo>/.openchef/settings.local.toml` | Your personal rules for one project, not committed. |

Unknown keys are errors, reported with their position, so a typo never silently changes
behaviour. `openchef doctor` validates the file.

## Pools

One table per subscription or API account:

```toml
[pools.claude]
provider = "anthropic"        # anthropic | openai | google | opencode | cursor | acp
billing = "subscription"      # subscription | free | api
plan_tier = "max"             # recorded by init; drives the automatic effort start
max_concurrent = 2            # agents running on this pool at once
effort_profile = "auto"       # auto | minimal | economy | balanced | quality

[pools.openai-api]
provider = "openai"
billing = "api"
api_key_env = "OPENAI_API_KEY"   # API pools name their key variable explicitly
daily_budget_usd = 5.0
monthly_budget_usd = 50.0
```

An API pool needs a daily or a monthly budget. It is a fallback: a step goes to it only when
no subscription or free pool can take the step, and while you are away only with
`use_while_away = true`.

Subscription sessions get `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` and `GEMINI_API_KEY`
removed from their environment, so a subscription run can never bill an API account by
accident.

## Agents

```toml
[agents.opus]
runtime = "claude"     # claude | codex | agy | opencode | cursor | acp
model = "opus"         # optional: the CLI's default model when omitted
pool = "claude"
tier = "frontier"      # frontier | standard | fast
# effort = "high"      # optional: pins effort for this agent
```

## Routing

One table per phase: `plan`, `implement`, `review`, `helper`.

```toml
[routing.implement]
strategy = "weighted"                        # auto | weighted | ordered
agents = ["opus", "gpt", "gemini"]
weights = { opus = 50, gpt = 30, gemini = 20 }   # only with weighted
```

See [pools, agents and routing](../../concepts/routing/) for how the strategies choose.

## Quota

```toml
[quota]
probes = true                 # usage probes; see Quota

[quota.providers]
anthropic = false             # turn probes off for one provider
```

## Chef

```toml
[chef]
reserve = 0.20          # the share of Chef's own pool kept for Chef
merge = "auto"          # auto: Chef merges verified work; ask: it waits for you
auto_start = false      # true: Chef approves its plans itself and starts them
overrule_window = 2     # seconds you have to stop a request Chef allowed (0 = off)
```

`/settings` in the TUI changes these and saves them; `/chef` shows what Chef is doing, and
`/chef codex` or `/chef auto` chooses the CLI it runs on.

## CLIs

```toml
[clis]
off = ["agy"]           # CLIs that get no work for now
```

`/clis` in the TUI turns each CLI on and off with `space`. A CLI that is off gets no new
work and is never Chef. The names are the ones your agents run on: `claude`, `codex`, `agy`,
`cursor`, `opencode`, or an ACP agent's id such as `qwen-code`.

## Sandbox

```toml
[sandbox]
default = false         # sandbox mode for new tasks; change it with /sandbox
```

## Chef's memory

```toml
[memory]
enabled = true          # false: nothing is written or read
```

Finished tasks leave short lessons about their projects for the next plan, and Chef knows
how each agent did and what you usually allow. `/memory` in the TUI and
[`openchef memory`](../../reference/cli/#openchef-memory) show it, forget it and turn it on
or off. It stays on your computer.

## Debate limits

Override the review depth per importance, and the turn budget of a task:

```toml
[debate]
max_turns_per_task = 12

[debate.high]
council_critics = 1
council_rounds = 2
review_rounds = 2
```

The defaults are in [review and debate](../../concepts/review/).

## A generated example

`openchef init --dry-run` prints the configuration `init` would write for the CLIs on
your machine, without writing it.
