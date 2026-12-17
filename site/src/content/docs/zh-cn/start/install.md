---
title: 安装
description: 使用 Homebrew、Shell 脚本或 PowerShell 安装 openchef 二进制程序。
---

:::note[尚未正式发布]
OpenChef 的首个正式版本（v0.1）即将发布。在正式版推出前暂不提供安装包，请使用 `cargo install --git https://github.com/ugurboz/openchef --locked openchef` 从源码构建（需先安装 [Rust](https://rustup.rs) 和 `git`）。下方的命令将在正式版发布后生效。
:::

OpenChef 是面向 macOS、Linux 和 Windows 的单个独立二进制程序，无需安装 Docker、Node 或 Python。唯一的前置条件是你日常使用的各智能体 CLI（已安装并完成登录）：

- [Claude Code](https://docs.anthropic.com/en/docs/claude-code) (`claude`)
- [Codex CLI](https://github.com/openai/codex) (`codex`)
- Antigravity (`agy`)
- OpenCode (`opencode`)
- Cursor CLI (`cursor-agent`)
- 其他支持 ACP 的智能体，例如 Qwen Code，由 `openchef init` 自动发现

只需安装其中一个即可起步；若配置两个或更多提供商，OpenChef 的优势会更明显——代码审查和故障切换会自动调度至*另一家*提供商。

## Homebrew（macOS 与 Linux）

```sh
brew install ugurboz/tap/openchef
```

升级请运行 `brew upgrade openchef`。

## Shell 脚本（macOS 与 Linux）

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/ugurboz/openchef/releases/latest/download/openchef-installer.sh | sh
```

该脚本会从 GitHub 发布页下载对应当前平台的归档包，校验 SHA-256 校验和，并将 `openchef` 安装到 `~/.cargo/bin`。在 glibc 版本较旧、无法运行标准构建的 Linux 系统上，脚本会自动改为安装静态链接（musl）版本。再次运行同一命令即可升级。

## PowerShell（Windows）

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/ugurboz/openchef/releases/latest/download/openchef-installer.ps1 | iex"
```

## 手动下载

每个 [GitHub 发布版本](https://github.com/ugurboz/openchef/releases) 都提供各平台的归档包、对应的 `.sha256` 校验文件以及 CycloneDX SBOM 清单。

| 平台 | 归档包 |
|---|---|
| macOS, Apple silicon | `openchef-aarch64-apple-darwin.tar.xz` |
| macOS, Intel | `openchef-x86_64-apple-darwin.tar.xz` |
| Linux, x86-64 | `openchef-x86_64-unknown-linux-gnu.tar.xz`（或静态链接的 `-musl` 版本） |
| Linux, ARM64 | `openchef-aarch64-unknown-linux-gnu.tar.xz` |
| Windows, x86-64 | `openchef-x86_64-pc-windows-msvc.zip` |

## 验证下载文件

发布归档包附带由发布工作流通过 Sigstore 签名的[构建溯源证明](https://docs.github.com/en/actions/security-for-github-actions/using-artifact-attestations)。可通过 GitHub CLI 验证：

```sh
gh attestation verify openchef-aarch64-apple-darwin.tar.xz --repo ugurboz/openchef
```

二进制文件内部还嵌入了依赖树信息，因此可运行 `cargo audit bin $(which openchef)` 对照 RustSec 漏洞数据库进行安全审计。

## 检查安装状态

```sh
openchef version
openchef doctor
```

`doctor` 会列出检测到的智能体 CLI、各自的版本与登录状态，以及当前配置是否有效。接下来请继续阅读[快速上手](../quickstart/)。

## 卸载

删除二进制文件（运行 `brew uninstall openchef`，或删除 `~/.cargo/bin/openchef`）；若想彻底清除所有任务记录和配置，一并删除 `~/.openchef` 目录即可。各仓库中的任务分支（`openchef/<task>`）会保留在原地，直至你手动删除。
