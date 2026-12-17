---
title: Quota
description: How OpenChef tracks each subscription's rate-limit windows, and what the usage probes read.
---

OpenChef tracks every pool's rate-limit windows (the 5-hour and the weekly window) and
routes work to the pools with headroom.

```sh
openchef quota            # windows, health and resets per pool
openchef quota --refresh  # probe now (at most every 30 seconds)
```

## Sources

1. **In-stream:** the limits Claude Code and Codex report while they work.
2. **Probes:** a usage request to the provider, using the login your CLI already stored.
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

:::caution
The Claude and ChatGPT usage endpoints that probes call are **undocumented**. They may
change, or be disallowed by the provider's terms, at any time. Use them at your own risk.
:::

`openchef init` explains the probes and asks before enabling them. When they are on:

- the stored login token is only read, in memory, per request; it is never refreshed,
  logged, stored or sent anywhere except the provider's own host;
- an unexpected response disables that probe and `openchef doctor` reports it;
- rate limits and server errors back off.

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

Codex reports its limits through its own app-server protocol, which is preferred over the
undocumented endpoint.
