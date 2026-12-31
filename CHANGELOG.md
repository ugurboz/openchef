# Changelog

## 0.1.3 (beta)

**New**

- **Chef remembers.** It keeps the lessons its tasks taught in a project, how each agent did
  and what you answered. `/memory` and `openchef memory` show the lessons.
- **Team mode really runs side by side.** The plan says which step builds on which; the
  others start together, on every CLI that is free. You can say who does what ("the server by
  Codex, the pages by Gemini").
- **Chef uses fewer tokens and spares your Claude quota.** It wakes only when there is
  something to decide, its session is smaller, and strong models of your other CLIs come
  before Claude's. A plan is read again only when something in it is still open.
- **Your program is started once before a job counts as done**, by a test of its last step.
- **With work in hand, Chef changes its model only after your yes.**

**Fixed: work that got stuck or lost**

- An important step waits for a reviewer that is only busy, instead of going in unread, and
  a reviewer whose session breaks is asked again. With no other CLI free, a new session of
  the same one reads the finished work.
- When an account refuses a model, the work moves to another agent. One bad answer or two bad
  models no longer end a task, and small work no longer waits beside a free strong agent.
- Chef hears of a task that ended while OpenChef was stopped, and does not forget to merge it.
- A step may change a file the plan left out. A plan you put aside by typing comes back.
- A step that worked gives the task its retries back.

**Fixed: safety**

This version closes a security hole (GHSA-337h-549q-886f). Please update, above all on Windows.

- On Windows, OpenChef reads a command as the shell that runs it does. Some PowerShell and
  `cmd` spellings passed as harmless, although they read other files or started a program.
- More spellings that write a file or run a command ask first, on every system: brace lists,
  some redirections and tests, and start-up files of `bash`.
- Qwen Code asks before every command. It ran what it took for harmless without asking. Its
  administrator's settings file is not read in OpenChef's sessions.
- OpenChef's own git no longer runs a command that an agent hid in its worktree, and Chef
  runs no git there.
- A task that moves into the sandbox while it is reviewed stays in it for every later turn.
- "Don't ask again" for a program still asks before it changes `.git`, `.openchef` or
  `.claude`.

**Fixed: the rest**

- The first answer of a new chat does not wait for your connectors; they load when needed.
- While you are away, Chef knows it and asks you nothing. `openchef chat` says when Chef
  waits for a yes, instead of looking hung.
- An older OpenChef that still runs is named, with the command that restarts it.
- Boxes keep their width, and `/away` and `/model` behave as they say.

**Windows**

- The sandbox is prepared before the agent starts, so the agent's time does not run out
  meanwhile ([#717](https://github.com/ugurboz/openchef/issues/717)).

## 0.1.2 (beta)

**New**

- **Chef is your own Claude Code, with a team.** On Claude, Chef's session now has your
  connectors, skills, web tools and `CLAUDE.md`, and it uses Claude's own subagents. The
  other CLIs are the workers it manages. OpenChef still decides what may run.
- **Chef hears you while it works.** What you write during a turn reaches Chef between two
  steps (Claude and Codex). `esc` on an empty input stops the turn, not the tasks.
- **Away means no permission box.** With `/away` on, Chef decides the requests, also the one
  that is already open. `sudo`, system and private files and your own ask rules still wait
  for you. While you are away, Chef can install packages and use the network on your
  computer with nobody watching; `docs/security.md` says what stays closed.
- **A done task says what it left open**, such as `changed no file` or `goal not reached`.
- **Calmer screen:** formatted text in the chat, buttons on the task's own row, colours that
  can be read on a light terminal, and boxes that follow the chosen row in small windows.

**Fixed: your files and your work**

- Taking a change back touches only the files of Chef's turn, and is refused when one of
  them changed since. A merge no longer writes over a file that git ignores, and the
  clean-up keeps worktrees with uncommitted work.
- A request you approve after its task was merged is no longer lost: `openchef merge` brings
  the new part in.
- Chef loses no message when a turn fails, when you move to another folder, or at a restart.

**Fixed: safety**

- Command lines that change what a later command does are no longer read as harmless, and an
  allow rule does not open files you denied. "Don't ask again" for a file change covers the
  project, not every file on the computer.
- What an agent writes never counts as your approval, and the sandbox and the review of
  changes no longer follow links an agent planted.

**Fixed: the rest**

- Claude's cost counts each turn once, and `esc` stops the commands Codex started.
- `/away on` works like `/away`, and the count of waiting requests stays on the status line.
- `openchef daemon stop` also stops a daemon of another version.
- Errors say what is wrong in plain words, and the first start works without a config.

**Windows**

- The install command updates an OpenChef that is running; you no longer stop it first
  ([#693](https://github.com/ugurboz/openchef/issues/693)).
- `openchef doctor` says that Antigravity cannot work in the Windows sandbox. Its tasks fail
  in sandbox mode and while you are away.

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
