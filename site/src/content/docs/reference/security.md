---
title: Security model
description: What OpenChef protects, what it does not, and how to report a vulnerability.
---

OpenChef runs AI agents that execute commands on your machine. This page states what it
defends against. The full notes are in
[`docs/security.md`](https://github.com/ugurboz/openchef/blob/main/docs/security.md);
report a vulnerability privately to **iletisim.ugurboz@gmail.com**.

## What OpenChef enforces

- **Your working tree.** Agents work only in worktrees on `openchef/<task>` branches;
  your branch changes only when verified work is merged (by Chef, or by you with
  `merge = "ask"`).
- **Chef's own changes.** Chef makes small changes in your open folder directly, under the
  permission mode you chose, without a worktree, check or review. OpenChef keeps a copy
  first, so its last turn can be taken back: only the files that turn changed, and not
  when one of them changed since. While you are away it goes on without
  asking and records what it would have asked; `sudo`, system and private files, your own
  `ask` rules and connectors you did not allow for good still wait for you.
- **Permission rules.** Every request from every runtime goes through one evaluator.
  Deny rules and the built-in invariants hold in every mode.
- **Verification.** Success is decided by commands OpenChef runs, never by an agent's
  report. A check command an agent wrote runs only if it is read-only or routine, unless
  you approved the plan that contains it.
- **The sandbox, when enabled.** In sandbox mode (`/sandbox`), the operating system
  confines writes to the worktree and hides the rest of your home directory.
- **While you are away.** Routine requests are settled, Chef decides critical ones or
  leaves them for you, and a
  task on your machine never runs in `bypassPermissions`: its requests still meet the
  rules, and a risky one moves the task into the sandbox.
- **Your logins stay yours.** OpenChef never reads, stores or sends a CLI's login. It runs
  the unmodified CLIs, and asks each one for its usage with the CLI's own command.
- **Local only.** The daemon listens on a socket in `~/.openchef` that only your user can
  open. There is no network listener.
- **No telemetry.** OpenChef sends nothing about you or your work to anyone.

## What it does not protect against

- **Without the sandbox, the permission rules are not an isolation boundary.** An allowed
  command runs with your user's rights.
- **The network is open** in the sandbox. A confined agent can still send what it can read
  in the worktree to the internet.
- **Model providers** receive the code and prompts their CLI sends, under their terms.
- **Agent CLIs themselves** are trusted as installed. OpenChef drives them; it does not
  verify them.

## Release integrity

Release archives are built in GitHub Actions only after the full test suite passes on the
tagged commit. Each has a SHA-256 checksum and Sigstore build provenance
(`gh attestation verify <file> --repo ugurboz/openchef`), each binary embeds its
dependency list for `cargo audit bin`, and every release ships a CycloneDX SBOM.
