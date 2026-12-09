---
title: Worktrees and modes
description: Where agents work, how their commits are made, and how results reach your branch.
---

## Worktrees

Every task gets its own git worktree under `~/.openchef/worktrees/`, outside your
repository, on a branch named `openchef/<task>` created from your current `HEAD`. The
worktree never shows up in your `git status`, and your working tree and current branch are
never written by OpenChef, except by `openchef merge`.

- Step commits stage only the paths the agent changed and carry the trailers
  `OpenChef-Task`, `OpenChef-Step`, `OpenChef-Agent` and `OpenChef-Pool`.
- Agents may run read-only git commands. Commands that move refs or rewrite history
  (`commit`, `reset`, `rebase`, `checkout`, `switch`, `push`, `merge`, `branch -D`, `tag`)
  are refused: OpenChef owns git.

## Modes

Choose a mode per task with `--mode`:

- **`isolated`** (default): one worktree, the steps run one after another.
- **`team`**: steps whose file scopes do not overlap run in parallel, each in its own
  worker worktree. A merge queue integrates finished steps one at a time: rebase onto the
  task branch, verify again, fast-forward. A conflict goes back to the step's agent as its
  next turn, with the conflicting files.

Independently of the mode, the sandbox (`/sandbox on`) confines the agents and verification commands with
the operating system's sandbox. See [sandbox](../../guides/sandbox/).

## Taking the result

A finished task leaves its branch for you, like a pull request branch:

```sh
openchef merge <task>
```

`merge` fast-forwards your current branch to `openchef/<task>` when it can, and otherwise
makes a merge commit. It refuses a detached `HEAD` or uncommitted changes to tracked files,
and a conflict is aborted with its files listed, leaving your branch as it was. You can
equally push the branch and open a pull request.
