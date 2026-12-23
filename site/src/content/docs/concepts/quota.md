---
title: Quota
description: How OpenChef tracks each subscription's rate-limit windows, and how it asks each CLI.
---

OpenChef tracks every pool's rate-limit windows (the 5-hour and the weekly window) and
routes work to the pools with headroom.

```sh
openchef quota            # windows, health and resets per pool
openchef quota --refresh  # probe now (at most every 30 seconds)
```

## Sources

1. **In-stream:** the limits Claude Code and Codex report while they work.
2. **Probes:** each CLI is asked with its own usage command, which spends no tokens.
3. **Estimates:** the measured cost of past steps by phase and size.

## Health

| Health | Utilization of the worse window | Effect |
|---|---|---|
| green | below 60 % | normal |
| yellow | 60–85 % | effort lowered in `auto` |
| red | 85–99 % | small steps only |
| exhausted | 99 % and above | nothing until the reset |

Data older than 15 minutes counts one level worse. A step is given to a pool only if the
pool's expected headroom covers the step's estimated cost with a 30 % margin. API-key pools
use daily and monthly budgets in USD instead.

## Usage probes

OpenChef asks the CLIs themselves: `claude -p /usage`, Codex's app-server and
`agy usage`. It never reads the login a CLI stored, and it calls no provider itself.

- An unexpected answer disables that probe, and `openchef doctor` reports it.
- Three failures in a row pause a probe for 30 minutes.

Turn them off at any time:

```sh
openchef quota probes off
```

or in `config.toml`:

```toml
[quota]
probes = false

[quota.providers]
anthropic = false   # per provider
```
