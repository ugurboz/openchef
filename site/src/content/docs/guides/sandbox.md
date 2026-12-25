---
title: Sandbox
description: Confine agents and verification commands with the operating system's own sandbox.
---

Switch new tasks to sandbox mode with `/sandbox` in the TUI, which explains the difference
and asks before it changes anything, or with the Sandbox row of the quick panel (`ctrl+s`).

While you are away (`/away`, `openchef away on`, or telling Chef you are leaving), new
tasks start in the sandbox, and a task already running on your machine moves into it the
first time it does something risky: its session continues there with its work. Chef can
move a task into the sandbox too, but nothing moves a task out. If you said not to use the
sandbox while away (`/away nosandbox`), none of this happens.

In a sandboxed task, every agent process and every verification command runs confined
by the operating system. There is no container, VM or helper to install, and the
worktrees and branches are the same as without it.

## Policy

- **Write:** the task's worktrees, a private temporary directory, the agent CLI's own
  state directory, and per-repository tool caches (npm, pip, Cargo, Go) under
  `~/.openchef/sandbox-cache/`.
- **Read:** system and toolchain locations, the worktree, the agent CLI's installation.
- **Denied:** everything else in your home directory: `~/.ssh`, `~/.aws`, `~/.gnupg`,
  browser profiles, your other repositories, OpenChef's own state.
- **Network:** open. Agents need their model APIs and package registries.

OpenCode, Cursor and the other ACP agents always run in the sandbox, whatever the mode.

## Platforms

| OS | Mechanism |
|---|---|
| macOS | A Seatbelt profile generated per session. |
| Linux | Landlock and a seccomp deny list, applied by OpenChef to itself before it runs the command. |
| Windows | An AppContainer per session (still being finished for Codex). agy cannot work in it: its login is in Windows Credential Manager, which the sandbox cannot reach, so its sandboxed tasks fail. `openchef doctor` says so. |

The sandbox **fails closed**: if the policy cannot be enforced (for example on a Linux
kernel without Landlock), the task is refused or the runtime that cannot run confined is
left out of routing. It never silently runs unconfined. `openchef doctor` shows what
enforces the sandbox on your machine, or why it cannot.

OS sandboxes do not nest, so inside OpenChef's sandbox the CLIs' own sandboxes are
replaced by it. Permission rules still apply on top.
