---
title: 快速上手
description: 配置 OpenChef，先运行一个经过自动验证的单步任务，再体验带规划与交叉审查的完整流水线。
---

:::note[尚未正式发布]
OpenChef 的首个正式版本（v0.1）即将发布。在正式版推出前暂不提供安装包，请使用 `cargo install --git https://github.com/ugurboz/openchef --locked openchef` 从源码构建（需先安装 [Rust](https://rustup.rs) 和 `git`）。下方的命令将在正式版发布后生效。
:::

## 1. 生成配置文件

```sh
openchef init
```

`init` 会在 `PATH` 中查找已安装的智能体 CLI（`claude`、`codex`、`agy`、`opencode`、`cursor-agent` 以及其他支持 ACP 的智能体），检查其登录状态，询问各个账号所属的订阅方案，并写入 `~/.openchef/config.toml`（为每个订阅创建一个资源池，每个池内配置若干智能体实例）。同时它还会询问是否允许 OpenChef 读取各 CLI 的登录凭证以查询额度用量（参见[额度探测](../../concepts/quota/)）。

你也可以仅预览配置文件而不写入磁盘，或直接通过命令行参数传入选项：

```sh
openchef init --dry-run
openchef init --plan claude=max --plan codex=plus --quota-probes on
```

随后验证各项配置是否就绪可用：

```sh
openchef doctor
```

## 2. 告诉 Chef 你的需求

进入项目目录（git 仓库或任意目录均可），启动 TUI：

```sh
openchef
```

与你对话的是主控智能体 Chef——它自己从不直接动手写代码。直接说明你要做什么：

```text
add a --verbose flag to the CLI
```

如果守护进程尚未启动，OpenChef 会自动启动它。对于简明的小需求，Chef 会将其作为单步任务直接派发，并附上项目的测试命令；对于规模较大的需求，或你要求先看方案的需求（例如注明 "plan it first"），则会先生成计划。实际改动会在新分支 `openchef/<task>` 对应的独立 worktree 中执行，运行期间不会触碰你当前检出的工作区。智能体完成后，OpenChef 会亲自运行验证命令：若未通过，会将失败信息作为下一轮对话发回同一个智能体会话继续修复；若通过，则自动提交到该任务分支。

不使用 TUI 时，也可以直接在终端通过命令行交互：

```sh
openchef chat "add a --verbose flag to the CLI"
```

关闭 TUI 只是断开界面连接，后台任务仍会在守护进程中继续运行：

```sh
openchef status            # tasks and their state
openchef logs <task> -f    # follow the events again
openchef cancel <task>     # stop it
openchef -c                # reopen this folder's last conversation with Chef
```

## 3. 规划、批准与审查

如果你想在动工前先过目方案，可以要求先制定计划；如果某处改动容错率低，可以叮嘱一句 "be careful"（将启用更深入的审查与更强的智能体）：

```text
add rate limiting to the public API; plan it first
```

规划智能体会以只读模式审阅代码库，并给出最多七个步骤的方案，每一步均明确列出涉及的文件、验证命令及重要程度；对于重要任务，另一家提供商的智能体还会先行对计划提出评审意见。计划会在 TUI 面板中打开，你可以直接批准、调用编辑器修改，或告诉 Chef 需要调整之处。也可以通过命令行操作：

```sh
openchef plan <task>            # read the plan
openchef plan edit <task>       # change it in $EDITOR
openchef plan approve <task>    # run it
openchef plan reject <task> "too broad"
```

计划获批后，每个步骤都会依次完成编码实现与自动验证，并根据重要程度交由另一家提供商的智能体进行代码审查（参见[审查与辩论](../../concepts/review/)）。

## 4. 响应智能体请求

当智能体申请现有规则未覆盖的权限，或向你提问确认时，请求会统一进入待办队列等待处理：

```sh
openchef approvals
openchef approve <id>
openchef deny <id> "use the existing helper instead"
openchef answer <id> "yes, keep the old flag as an alias"
```

超过 15 分钟未响应的请求将自动予以拒绝。

## 5. 合入成果

任务完成并通过验证后，Chef 会自动将改动合并回你的分支，并汇报变更摘要（默认配置为 `[chef] merge = "auto"`）。你的分支只会收到整洁的提交记录，而不会按步骤产生零碎提交。如果你希望手动控制合入时机，可在 `config.toml` 中设置 `[chef] merge = "ask"`：

```sh
git log --stat main..openchef/<task>
openchef merge <task>
openchef report <task>     # steps, checks, reviews, approvals
```

若已跟踪文件存在未提交的本地修改，`merge` 会拒绝执行；遇到合并冲突时也会安全中止并保持工作区干净。在未使用 git 的目录中，改动会直接落入当前目录，执行 `openchef undo <task>` 即可撤销回滚。
