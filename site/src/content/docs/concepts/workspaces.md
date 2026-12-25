---
title: Worktrees and modes
description: Where agents work, how their commits are made, and how results reach your branch.
---

## Worktrees

Every task gets its own git worktree under `~/.openchef/worktrees/`, outside your
repository, on a branch named `openchef/<task>` created from your current `HEAD`. The
worktree never shows up in your `git status`, and your working tree and current branch are
never written by a task until its finished work is merged. Chef's own small changes are the
exception: it makes them in your open checkout, after OpenChef keeps a copy of the folder,
and can take its last turn back: only the files that turn changed, and not when one of them
changed since. It commits files only when you say so.

- Step commits stage only the paths the agent changed and carry the trailers
  `OpenChef-Task`, `OpenChef-Step`, `OpenChef-Agent` and `OpenChef-Pool`. They are
  checkpoints on the task branch; your branch gets clean commits, not one per step.
- Agents may run read-only git commands. Commands that move refs or rewrite history
  (`commit`, `reset`, `rebase`, `checkout`, `switch`, `push`, `merge`, `branch -D`, `tag`)
  are refused: OpenChef owns git.

## Modes

Choose how the steps of new tasks run with `/mode` or `ctrl+t` in the TUI, or the
**Steps** row of the quick panel (`ctrl+s`). The TUI says *in turn* and *in parallel*;
the command line and the API call them `isolated` and `team`:

- **in turn** (`isolated`, the default): one worktree, the steps run one after another.
- **in parallel** (`team`): steps whose file scopes do not overlap run in parallel, each in
  its own worker worktree. A merge queue integrates finished steps one at a time: rebase
  onto the task branch, verify again, fast-forward. A conflict goes back to the step's agent
  as its next turn, with the conflicting files.

Independently of the mode, the sandbox (`/sandbox`) confines the agents and verification
commands with the operating system's sandbox. See [sandbox](../../guides/sandbox/).

## Taking the result

When a task is done and verified, Chef merges it into your branch and tells you what
changed (`[chef] merge = "auto"`, the default). With `[chef] merge = "ask"` the branch
waits for you, like a pull request branch:

```sh
openchef merge <task>
```

`merge` fast-forwards your current branch to `openchef/<task>` when it can, and otherwise
makes a merge commit. It refuses a detached `HEAD` or uncommitted changes to tracked files,
and a conflict is aborted with its files listed, leaving your branch as it was. You can
equally push the branch and open a pull request.

In a folder that is not a git repository, or whose repository has no commit yet, the work
lands in the folder itself, and `openchef undo <task>` puts the folder back as it was. It
refuses while a later task works in that folder or has left work there.
