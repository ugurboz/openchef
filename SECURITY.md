# Security

## Reporting a vulnerability

Report vulnerabilities privately through
[GitHub's private vulnerability reporting](https://github.com/ugurboz/openchef/security/advisories/new).
Do not open a public issue. Include the OpenChef version (`openchef version --json`), your
operating system, the steps to reproduce and what an attacker gains. We aim to
acknowledge reports within a week.

Please verify a finding against a real build before reporting it. Reports that only
restate a tool's or a model's output, without a reproduction, are closed.

Only the latest release receives security fixes.

## Threat model

OpenChef runs AI coding agents (Claude Code, Codex CLI, Antigravity and others) that read code and
run commands on your machine. Its job is to keep their work verifiable and contained.

### What OpenChef is responsible for

| Boundary | Guarantee |
|---|---|
| Your working tree | Tasks work only in git worktrees outside the repository. A task reaches your branch only through a merge, which refuses to touch a file with uncommitted changes. Chef, the lead agent, also makes small changes in the open checkout itself, under your permission mode and after a copy of the folder is kept; it changes nothing while you are away. |
| Permission rules | One evaluator decides every request from every runtime. Deny rules and the built-in invariants (no writes outside the worktree, no reads of OpenChef's state, no history-rewriting git) hold in every permission mode. Shell commands are parsed; anything not modelled is asked, never allowed. |
| The OS sandbox (`--sandbox`) | Agents and verification commands can write only to the task's worktree, temporary directory and tool caches, and cannot read the rest of your home directory. It fails closed: a task that cannot be confined is refused. |
| Credentials | OpenChef stores none. Quota probes read a CLI's stored login in memory per request, never refresh, log or persist it, and send it only to that provider's own host. |
| Local API | The daemon listens only on a socket in `~/.openchef` that only your user can open. There is no network listener. |
| Environment | Subscription sessions run without API-key variables, so they cannot bill an API account by accident. Child processes get a filtered environment. |

A way around any of these is a vulnerability.

### Out of scope

| Case | Why |
|---|---|
| An allowed command doing harm without `--sandbox` | Permission rules decide what runs; without the sandbox, allowed commands run with your user's rights by design. |
| Network access from inside the sandbox | The network is not confined in v1; agents need their model APIs and package registries. |
| Data sent to model providers | Governed by the provider's terms and the agent CLI you configured. |
| Vulnerabilities in the agent CLIs themselves | Report them to their maintainers. OpenChef treats installed CLIs as trusted. |
| Malicious edits to your own `~/.openchef` files | You control your own configuration. |
| Prompt injection that stays inside the permission rules and the sandbox | The agent can only do what the rules and the sandbox allow; that limit is the guarantee. |

## Supply chain

- `Cargo.lock` is committed; `cargo deny` checks advisories, licenses, bans and sources on
  every pull request.
- Every GitHub Action is pinned to a commit.
- Releases are built by `cargo-dist` in GitHub Actions only after the full test suite
  passes on the tagged commit. Each archive has a SHA-256 checksum and Sigstore build
  provenance (`gh attestation verify <file> --repo ugurboz/openchef`); each binary embeds
  its dependency list (`cargo audit bin`); each release ships a CycloneDX SBOM.
