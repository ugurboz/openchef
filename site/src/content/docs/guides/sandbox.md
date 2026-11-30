---
title: Sandbox
description: Confine agents and verification commands with the operating system's own sandbox.
---

```sh
openchef run "upgrade the http client" --verify "cargo test" --sandbox
```

With `--sandbox`, every agent process of the task and every verification command runs
confined by the operating system. There is no container, VM or helper to install, and the
worktrees and branches are the same as without it.

## Policy

- **Write:** the task's worktrees, a private temporary directory, the agent CLI's own
  state directory, and per-repository tool caches (npm, pip, Cargo, Go) under
  `~/.openchef/sandbox-cache/`.
- **Read:** system and toolchain locations, the worktree, the agent CLI's installation.
- **Denied:** everything else in your home directory: `~/.ssh`, `~/.aws`, `~/.gnupg`,
  browser profiles, your other repositories, OpenChef's own state.
- **Network:** open. Agents need their model APIs and package registries.

## Platforms

| OS | Mechanism |
|---|---|
| macOS | A Seatbelt profile generated per session. |
| Linux | Landlock and a seccomp deny list, applied by OpenChef to itself before it runs the command. |
| Windows | In progress. |

The sandbox **fails closed**: if the policy cannot be enforced (for example on a Linux
kernel without Landlock), the task is refused or the runtime that cannot run confined is
left out of routing. It never silently runs unconfined. `openchef doctor` shows what
enforces the sandbox on your machine, or why it cannot.

OS sandboxes do not nest, so inside OpenChef's sandbox the CLIs' own sandboxes are
replaced by it. Permission rules still apply on top.
