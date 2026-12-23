# Changelog

## 0.1.0 (beta)

The first release of OpenChef: one lead agent, Chef, that runs the coding agents you
already have (Claude Code, Codex, Antigravity, OpenCode, Cursor CLI and agents that speak
ACP, such as Qwen Code) as one team in your terminal.

**What it does**

- **It does not stop at a limit.** When one subscription runs out, another agent carries on
  from the last finished step. When all are out, Chef waits for the reset.
- **No agent grades its own work.** OpenChef runs your tests itself, and an agent from
  another provider reviews anything beyond small jobs. When nothing checked a change, Chef
  says so.
- **You talk to one agent.** Chef plans bigger work with you, starts tasks in their own git
  worktrees, merges them, and takes a change back when you ask. Small changes it makes in
  your folder itself, under your permission mode.
- **You can walk away.** With `/away` Chef answers routine requests, risky work moves into
  the sandbox, and what needs you waits with a report.
- **Your logins stay yours.** OpenChef runs the official, unmodified CLIs and never reads
  their logins. No account, no telemetry.

**This is a beta.** Use it on projects you have in git, and
[tell us what breaks](https://github.com/ugurboz/openchef/issues/new).

**Known limits**

- The sandbox confines files, not the network.
- In the Windows sandbox Codex cannot ask you questions yet
  ([#407](https://github.com/ugurboz/openchef/issues/407)).
- Claude Code tells its limits as text; when that text changes, the reset time can be
  missing until OpenChef is updated.
- Read your providers' terms before you run agents around the clock: plan limits are meant
  for one person's ordinary use.

Start here: [install](https://openchef-agent.vercel.app/start/install/) ·
[quickstart](https://openchef-agent.vercel.app/start/quickstart/) ·
[security notes](https://github.com/ugurboz/openchef/blob/main/docs/security.md)
