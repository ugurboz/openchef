---
title: Security model
description: What OpenChef protects, what it does not, and how to report a vulnerability.
---

OpenChef runs AI agents that execute commands on your machine. This page states what it
defends against. The full policy and the reporting address are in
[`SECURITY.md`](https://github.com/ugurboz/openchef/blob/main/SECURITY.md).

## What OpenChef enforces

- **Your working tree.** Agents work only in worktrees on `openchef/<task>` branches;
  your branch changes only through `openchef merge`.
- **Permission rules.** Every request from every runtime goes through one evaluator.
  Deny rules and the built-in invariants hold in every mode.
- **Verification.** Success is decided by commands OpenChef runs, never by an agent's
  report.
- **The sandbox, when enabled.** With the sandbox on (`/sandbox on`), the operating system confines writes
  to the worktree and hides the rest of your home directory.
- **No stored credentials.** OpenChef stores no tokens. Quota probes read a CLI's stored
  login in memory per request and send it only to that provider's host.
- **Local only.** The daemon listens on a socket in `~/.openchef` that only your user can
  open. There is no network listener.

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
