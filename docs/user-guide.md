# OpenChef user guide

How to use OpenChef day to day. The design behind each feature is in
[`architecture.md`](architecture.md); the reasons are in
[`decisions/log.md`](decisions/log.md).

## Unattended mode: let a pipeline finish while you are away

Start a pipeline, approve its plan, and leave (or leave the machine on overnight).
OpenChef finishes the task without waiting for you; when you come back, a report says
what happened and what still needs you (§21).

### Set up once

`openchef init` writes an empty `[unattended]` table with commented examples to your
`config.toml` and recommends the sandbox. Run `openchef doctor` to see whether the
sandbox works on this machine and what can still put it to sleep (a closed lid on
battery, the sleep button).

### Start

```sh
openchef pipeline --unattended --sandbox --yes "add a cache for the report endpoint"
```

- `--unattended`: after the plan is approved nothing waits for you.
- `--sandbox`: the agents and every verification command run confined by the
  operating system (Seatbelt on macOS, Landlock on Linux, an AppContainer on Windows):
  they can write only in the task's worktree and cannot read your private files
  (`~/.ssh`, `~/.aws`, browser profiles, other repositories). The network stays open.
  Without `--sandbox`, OpenChef prints a one-line hint and runs the task anyway; with
  `--permission-mode bypassPermissions` it refuses, since nothing else would bound it.
- `--yes`: the plan runs as soon as it is valid. Without it, approve the plan with
  `openchef plan approve <task>` before you leave; the planner may still ask you
  questions until then.
- Add `--mode team` to run independent steps side by side.

### What OpenChef decides while you are away

| What an agent does | Decision |
|---|---|
| Reads and edits inside the workspace; builds, tests, linters, formatters; read-only git | **Allowed** and recorded |
| Network (`curl`, web fetches), package installs, `sudo`, environment and credential access, recursive deletes, anything OpenChef cannot parse | **Deferred**: refused for now and kept for you |
| File edits outside the workspace; `git push` and other changes to git history | **Refused**: OpenChef's built-in protections, away or not |
| Asks you a question | Answered at once: you are away, make the most reasonable assumption and say which |

Your deny rules and OpenChef's built-in protections still decide first. Other things
keep working as usual: when a subscription runs out of quota the step moves to another
provider (or waits for the reset), and a step whose verification keeps failing stops
on its own, with the task in `needs_attention`, while independent steps (team mode)
finish.

Tune the classes in `config.toml`, using the permission rule syntax:

```toml
[unattended]
routine  = ["Bash(make *)", "Bash(npm run *)"]  # allowed while you are away
critical = ["Bash(docker *)"]                   # always deferred; wins over routine
```

### When you come back

```sh
openchef report <task>          # steps, failovers, what was allowed, deferred and assumed
openchef deferred               # deferred requests of every task
openchef deferred approve <id>  # the agent that asked finishes that part
openchef deferred reject <id> [reason]
openchef merge <task>           # bring the work into your branch
```

An OS notification tells you when the task finishes or stops. Approving a deferred
request resumes the agent's session with that request allowed; the step is verified
again and the work committed with a `Deferred-Approval: <id>` trailer. The task then
returns to where it was. Approve after the task has stopped; `openchef retry <task>`
continues a step that needs attention.
