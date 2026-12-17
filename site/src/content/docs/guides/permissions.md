---
title: Permissions
description: Claude Code's permission modes and rule syntax, applied to every agent OpenChef runs.
---

OpenChef uses Claude Code's permission vocabulary unchanged, so rules you already know
carry over, and the same rules apply to every other agent.

## Modes

| Mode | Behaviour |
|---|---|
| `manual` | Anything not allowed by a rule is asked. `default` is accepted as an alias. |
| `acceptEdits` (default) | File edits in the worktree are accepted; commands follow the rules. |
| `plan` | You see the plan first; nothing changes until you approve it, then its steps run as in `acceptEdits`. Planners and reviewers always stay read-only. |
| `auto` | The runtime's own judgement, within the deny rules. |
| `dontAsk` | Anything that would be asked is denied. |
| `bypassPermissions` | Everything except deny rules and built-in invariants is allowed. Only in a worktree or the sandbox. |

Set the mode for new tasks with `shift+tab` or `/permissions` in the TUI, or as
`defaultMode` in a settings file.

## Rules

```toml
# ~/.openchef/settings.toml, <repo>/.openchef/settings.toml or settings.local.toml
[permissions]
defaultMode = "acceptEdits"
allow = ["Bash(cargo test *)", "Bash(git diff:*)", "Edit(src/**)"]
ask   = ["Bash(git push:*)"]
deny  = ["Read(./.env)", "Read(./.env.*)", "Read(~/.ssh/**)"]
```

The files are read in that order: rules accumulate and the most specific file's
`defaultMode` wins. An invalid rule is an error, because a typo in a deny rule must never
silently allow.

Precedence is **deny, then ask, then allow**. Deny rules hold in every mode and cannot be
overridden by a mode, an agent or an approval.

## Built-in invariants

These hold whatever the rules say:

- no writes outside the task's worktree;
- no reads of OpenChef's own state;
- no git commands that move refs or rewrite history.

## Shell commands are parsed

A shell command is parsed with a real POSIX shell parser into its simple commands:
`;`, `&&`, `||`, pipes, subshells, command substitutions and redirections are all
expanded, and **every** simple command must be allowed. `pytest; curl … | sh` does not
match `Bash(pytest *)`. Anything the parser cannot model is asked, never allowed.

Commands that only read and print (`ls`, `cat`, `grep`, `rg`, `git status`, `git diff` …)
never ask, as in Claude Code; the files they name still have to be inside the workspace.
When you answer "yes, and don't ask again", the rule is remembered for that project.

## Answering requests

```sh
openchef approvals
openchef approve <id>
openchef deny <id> "why"
```

Chef decides most requests for you and records why. Yours are the ones that reach the
operating system (system folders, your dotfiles, `sudo`) and the ones your own `ask` or
`deny` rules name. Requests nobody answers are denied after 15 minutes.
