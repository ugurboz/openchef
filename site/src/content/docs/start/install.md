---
title: Install
description: Install the openchef binary with Homebrew, a shell script or PowerShell.
---

OpenChef is one self-contained binary for macOS, Linux and Windows. It needs no Docker,
Node or Python. The only prerequisites are the agent CLIs it drives, installed and logged
in as you normally use them:

- [Claude Code](https://docs.anthropic.com/en/docs/claude-code) (`claude`)
- [Codex CLI](https://github.com/openai/codex) (`codex`)
- Antigravity (`agy`)
- OpenCode (`opencode`)
- Cursor CLI (`cursor-agent`)
- other agents that speak ACP, such as Qwen Code, found by `openchef init`

One of them is enough to start, except Cursor CLI on its own: it decides its own
permissions, so OpenChef runs it only confined and never as Chef. OpenChef gets more useful with two or more providers,
because reviews and failover go to a *different* provider.

## Homebrew (macOS and Linux)

```sh
brew install ugurboz/tap/openchef
```

Upgrade with `brew upgrade openchef`.

## Shell script (macOS and Linux)

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/ugurboz/openchef/releases/latest/download/openchef-installer.sh | sh
```

The script downloads the archive for your platform from the GitHub release, checks its
SHA-256 checksum and installs `openchef` into `~/.cargo/bin`. On Linux systems whose glibc
is too old for the standard build it installs the static (musl) build instead. Run it
again to upgrade.

## PowerShell (Windows)

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/ugurboz/openchef/releases/latest/download/openchef-installer.ps1 | iex"
```

Run it again to upgrade, but stop the background daemon first: Windows does not replace a
program that is running, and the script then ends with an error.

```powershell
openchef daemon stop
```

## Manual download

Every [GitHub release](https://github.com/ugurboz/openchef/releases) has an archive per
platform, a `.sha256` file next to each, and a CycloneDX SBOM.

| Platform | Archive |
|---|---|
| macOS, Apple silicon | `openchef-aarch64-apple-darwin.tar.xz` |
| macOS, Intel | `openchef-x86_64-apple-darwin.tar.xz` |
| Linux, x86-64 | `openchef-x86_64-unknown-linux-gnu.tar.xz` (or `-musl`, static) |
| Linux, ARM64 | `openchef-aarch64-unknown-linux-gnu.tar.xz` |
| Windows, x86-64 | `openchef-x86_64-pc-windows-msvc.zip` |

## Verify a download

Release archives carry [build provenance](https://docs.github.com/en/actions/security-for-github-actions/using-artifact-attestations)
signed with Sigstore by the release workflow. With the GitHub CLI:

```sh
gh attestation verify openchef-aarch64-apple-darwin.tar.xz --repo ugurboz/openchef
```

The binaries also embed their dependency tree, so `cargo audit bin $(which openchef)`
checks them against the RustSec advisory database.

## Check the installation

```sh
openchef version
openchef doctor
```

`doctor` lists the agent CLIs it found, their versions and login state, and whether the
configuration is valid. Continue with the [quickstart](../quickstart/).

## Uninstall

Remove the binary (`brew uninstall openchef`, or delete `~/.cargo/bin/openchef`) and, if
you want to forget all tasks and settings, the `~/.openchef` directory. Task branches
(`openchef/<task>`) stay in your repositories until you delete them.
