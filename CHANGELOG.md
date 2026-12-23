# Changelog

## 0.1.1 (beta)

**New**

- **Turn a CLI on and off.** In `/clis`, press `space` or click `[turn off]` to rest a CLI:
  it gets no new work and is never Chef until you turn it on again.

**Fixed**

- **`/model` changes the model.** Choosing a model uses and saves it at once; before, it
  needed a second key and was lost when the daemon stopped. `●` marks the column in use, and
  a change in another column says that it waits.
- `←` goes back on the `profile` and `selection` rows of `/model`.
- A model you chose for Chef is no longer passed over for a stronger agent of another CLI.
- **A handoff at a limit says what failed.** The agent that takes over gets the last failed
  check and its output, so it does not repeat what did not work.
- **An update applies when you open OpenChef.** The background daemon of the old version is
  replaced when nothing works on it; before, it kept running until you stopped it.
- `openchef init` and `openchef doctor` check your CLIs at the same time, so one slow CLI no
  longer holds up the others.

**Updating on Windows:** run `openchef daemon stop` before the install command. Windows does
not replace a program that is running
([#693](https://github.com/ugurboz/openchef/issues/693)).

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
