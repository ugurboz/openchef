# Decision Log

Engineering decisions taken while implementing `docs/architecture.md`, newest last.
Architecture-level decisions are amended into the architecture document itself; this log
records the reasoning behind implementation choices and how each one was challenged.

From D-006 on, every non-trivial decision is challenged by an independent reviewer agent
before it is taken; the entry records the strongest objection and why the final choice
survives it.

Format: **Context** → **Options** → **Challenge** → **Decision** → **Consequences**.

D-001…D-026 were taken in the Go implementation (`ugurboz/openchef-go`, tag
`go-reference`). Their protocol and behaviour rules stay binding for the Rust rewrite;
where they name Go packages or types, read the matching crate (`internal/<x>` →
`crates/openchef-<x>`). D-027 onwards belong to the Rust rewrite.

---

## D-001 — JSON-RPC notifications use an unbounded ordered queue
*2026-11-25 · M2.1 · `internal/runtime/linerpc`*

- **Context:** the spike client used a fixed 4096-slot channel and dropped notifications
  when it was full. A dropped `turn/completed` hangs a turn forever.
- **Options:** (a) bounded channel and block the reader; (b) bounded and drop;
  (c) unbounded queue between reader and consumer.
- **Challenge:** an unbounded queue can grow without limit if the consumer stalls.
- **Decision:** (c). Blocking the reader (a) also blocks responses to our own calls and
  can deadlock with approval handlers; dropping (b) is a correctness bug. Growth is
  bounded in practice by the agent's own output rate and the session's lifetime, and the
  message size limit (64 MiB) bounds each entry.
- **Consequences:** consumers must drain `Notifications()` until it closes (documented).

## D-002 — Turn events are delivered through a non-blocking queue
*2026-11-25 · M2.2 · `internal/runtime/codex`*

- **Context:** first implementation sent events on the turn channel while holding the
  turn lock. A consumer that cancels and stops reading filled the buffer and wedged the
  router, `Interrupt` and `Close` (found in self-review before any test).
- **Decision:** `emit`/`finish` append to a queue and never block; a dedicated goroutine
  delivers to the channel and closes it after the terminal event.
- **Consequences:** regression test `TestCloseWithUnreadEventsDoesNotBlock` (2000 unread
  events, `Close` must return).

## D-003 — Codex: one sandbox/approval setting for all modes except `plan`
*2026-11-25 · M2.2 · amended by D-036 for sandboxed sessions, by D-086 on Windows*

- **Context:** Codex has `approvalPolicy` × `sandbox`, not Claude's six modes.
- **Decision:** every mode except `plan` uses `approvalPolicy: "untrusted"` +
  `sandbox: "workspace-write"`, so **every** request reaches OpenChef's approver, which
  applies the mode semantics and the deny rules. `plan` uses `read-only`.
- **Why:** deny rules must hold in every mode (architecture §9.3); letting Codex
  auto-approve in permissive modes would bypass them, exactly the hole found in Claude.
- **Consequences:** more approval round-trips in permissive modes; the approver answers
  them automatically, so no human is involved. On Windows, Codex's sandbox does not
  bound the writes of a command the approver allowed (D-086's Challenge): there the
  approver is the only write boundary for approved commands (#449).

## D-004 — Codex usage = difference of thread totals, never sums of parts
*2026-11-25 · M2.2*

- **Context:** the prototype double-counted tokens by summing message-level usage.
- **Decision:** per turn, usage = `total` at the last `thread/tokenUsage/updated` minus
  (`total` − `last`) of the first one. Cached input is split out so fields are additive.
- **Consequences:** correct even after `thread/resume`, when the thread total already
  includes earlier turns.

## D-005 — A turn id is learned only from `turn/start` or `turn/started`
*2026-11-25 · M2.2 · found by the live test*

- **Context:** a live run hung: right after `thread/resume`, Codex sent a
  `thread/tokenUsage/updated` for the *previous* turn; the router, slightly behind,
  processed it after the new turn was registered and adopted the old turn id, so every
  real notification of the new turn was discarded.
- **Decision:** the id comes only from the `turn/start` response or `turn/started`.
  Turn-scoped notifications that arrive while it is unknown are held back in order and
  replayed under the router lock once it is known; those of other turns are dropped.
- **Consequences:** regression tests `TestStaleNotificationsAreIgnored` and
  `TestImmediateFailureBeforeTurnStarted` (each repeated 20× per run); live test passed
  3/3 afterwards.

## D-006 — Claude sessions always run with `--restricted` and an explicit tool list
*2026-11-25 · M2.3 · reviewed in two rounds, evidence: m1-findings §9–§10*

- **Context:** without it, a Claude session loads the repository's
  `.claude/settings.local.json` (hooks run arbitrary shell, extra allow rules, env), hooks
  outrank the host, and the default tool set includes tools that act outside the turn
  (`CronCreate`, `RemoteTrigger`, `ScheduleWakeup`, `Monitor`, `Task`, …). In permissive
  modes none of that reaches OpenChef.
- **Options:** (a) `--setting-sources local` as before; (b) an empty setting source
  plus a long `--disallowedTools` list; (c) `--restricted` + `--tools` allowlist.
- **Challenge (reviewer):** "isolation leaks"; `--tools` might strip `StructuredOutput`
  and MCP tools; `--restricted` was unverified in combination.
- **Decision:** (c). Spikes showed `--restricted` ignores settings files (no hook events
  in restricted sessions), confines file tools to the working directory, and sends
  writes to settings/git/tool-config files to the host even in `acceptEdits`; it works
  with `auto`, `dontAsk`, `--resume`, `--mcp-config` and `--json-schema`, and
  `StructuredOutput` survives `--tools`. Allowlist: `Bash, Read, Edit, Write, Glob,
  Grep, NotebookEdit, TodoWrite`. Web tools are off by default and enabled per agent
  (reviewer: exfiltration risk under prompt injection).
- **Consequences:** `Probe` must fail loudly if a CLI version rejects `--restricted`.

## D-007 — Claude rules: native deny *and* ask; invariants as deny rules; approver re-checks
*2026-11-25 · M2.3*

- **Context:** outside `manual`, Claude never consults the host, so OpenChef-side rules
  silently stop applying (reviewer); Bash prefix rules are easy to evade
  (`git -C . push`, `sh -c '…'`).
- **Decision:** pass `permissions.deny` (spec deny rules + invariants such as
  `Write(**/.claude/**)`, `Edit(**/.git/**)`, history-rewriting git) and
  `permissions.ask` (spec ask rules) natively, plus `permissions.allow` for OpenChef's own
  `ask_user` tool. The approver applies the §9.2(1) invariants to every request that does
  reach it (`blocked_path`, `input.file_path`), in every mode. Bash deny rules are
  documented as best-effort; the kernel keeps authority over git (it owns commits and
  checks refs before merging, §8.2).

## D-008 — Claude `bypassPermissions` → `acceptEdits` + approver; `plan` → read-only tools
*2026-11-25 · M2.3*

- **Context:** `--restricted` refuses `bypassPermissions`. Claude's own `plan` mode
  switched `haiku` to `claude-sonnet-5-5` in every test (~25× cost) and writes plan files
  under `$HOME/.claude/plans`.
- **Decision:** `bypassPermissions` runs as `acceptEdits` with the approver allowing
  whatever is not denied by rules or invariants. OpenChef's `plan` mode runs Claude in
  `dontAsk` with `--tools Read,Glob,Grep` — read-only by construction, no model switch.
- **Consequences:** `TurnResult.Models` (from `result.modelUsage`) is reported so any
  future model drift is visible to routing and cost accounting.

## D-009 — Claude turns are correlated by per-process result counting
*2026-11-25 · M2.3 · the `still_queued` rule is superseded by D-012*

- **Context:** Claude messages carry no turn id; an interrupted turn's late `result`
  could be credited to the next turn (the D-005 failure mode). Spikes: exactly one
  `result` per user message, `result_index` increments per turn and restarts at 0 in a
  resumed process; interrupt returns `still_queued`.
- **Decision:** the adapter counts user messages written to the current process; a turn
  ends only on the `result` whose `result_index` equals its ordinal. A new turn is
  refused while a result is owed. `Interrupt` blocks until the owed result arrives (or
  10 s pass, then the process is killed and transparently resumed on the next turn).
  Messages reported in `still_queued` are subtracted.

## D-010 — Claude Close kills fast when a turn is in flight
*2026-11-25 · M2.3*

- **Context:** after stdin EOF Claude finishes the turn in flight (8.8 s measured), i.e.
  keeps writing to the worktree while the engine may be committing.
- **Decision:** idle → close stdin, normal grace. In flight → interrupt, wait ≤ 3 s for the
  result, then kill the process group without further grace.

## D-011 — Per-turn output schema by transparent re-spawn
*2026-11-25 · M2.3*

- **Context:** Claude only accepts `--json-schema` at start; the engine sets a schema per
  turn (planner, reviewer).
- **Options:** (a) a session-level schema field; (b) re-spawn with `--resume` when the
  schema changes.
- **Decision:** (b), only between turns, and back without the schema when a later turn
  has none. Cost: one process start and likely a prompt-cache miss on that turn.

## D-012 — Claude: an interrupt that finds the message still queued replaces the process
*2026-11-25 · M2.3 · amends D-009*

- **Context:** D-009 said messages reported in `still_queued` are subtracted from the
  owed-result count. The protocol does not say whether a still-queued message is
  dropped or will still run after the interrupt; if it runs, its late `result` would be
  credited to the next turn (the D-005 failure mode).
- **Options:** (a) subtract and trust that no result follows; (b) wait for a result
  that may never come; (c) kill the process and let the next turn re-spawn it.
- **Challenge (self-review):** killing discards a message the user wanted interrupted
  anyway, so nothing is lost; the only cost is latency on the next turn.
- **Decision:** (c). It is correct under both readings, costs one process start, and
  only happens when an interrupt lands before Claude picked up the message.
- **Consequences:** test `TestInterruptOfQueuedMessageReplacesProcess`.

## D-013 — Claude: `--resume` only after the first result; one fallback on start failure
*2026-11-25 · M2.3 · live check with claude 2.1.325*

- **Context:** a replacement process (D-011 schema change, D-009/D-012 kill, crash)
  continues the conversation with `--resume`. Live check: `--resume` of a session id
  that has no messages yet fails with `No conversation found with session ID`, while
  starting again with the same `--session-id` works. A first turn with an output schema
  hits exactly this case.
- **Challenge (self-review):** "retry with the other flag" could mask real start
  failures. It does not: the retry happens at most once, only for replacement
  processes (never for `Open`/`Resume`), and both errors are returned joined.
- **Decision:** the session counts as started once any process returned a `result`
  (or when the engine calls `Resume`); before that a replacement reuses
  `--session-id`. A process that died mid-turn may or may not have written a
  transcript, so a failed replacement start is retried once with the other flag.
- **Also:** `error_max_budget_usd` is classified `unknown`, not `quota_exhausted`: it
  is a `--max-budget-usd` cap (not passed by OpenChef today), and treating it as quota
  would park the task in `waiting_quota`.
- **Consequences:** tests `TestStructuredOutputRespawnsAndBack`,
  `TestCrashOnFirstTurnRecoversWithFallback`; `TestLive` covers the schema-first path
  against the real CLI. Start failures carry the CLI's stderr tail.

## D-014 — `run` streams what the agents do, live, from M3
*2026-11-25 · plan · requested by the user*

- **Context:** the TUI (M6) is the main place to watch agents, but M3–M5 would otherwise
  run tasks that are visible only through `status` and log files. Watching what an agent
  does is a core need, not a polish item.
- **Options:** (a) wait for the TUI; (b) a separate `watch` command; (c) `run` and
  `pipeline` stream the task's events by default, like `claude` and `codex` do.
- **Challenge (self-review):** streaming in the foreground could tie the task's lifetime
  to the terminal. It does not: the daemon owns the task; the terminal only renders, and
  Ctrl-C detaches the view instead of cancelling.
- **Decision:** (c), with `-q/--quiet`, `--detach` and `--json`. `logs -f` and `run` share
  one renderer over the normalized events (§6.1), so the TUI later reuses the same event
  model.
- **Consequences:** M3 exit criteria include seeing a running task live from its first
  turn.

## D-015 — agy: sandbox always on, `proceed-in-sandbox`, ACP mode always `default`
*2026-11-25 · M2.4 · evidence: m1-findings §11 · amended by D-036 for sandboxed sessions*

- **Context:** agy ignores `permissions.deny` entirely, and its `auto`/`accept-edits`
  modes act without consulting the host, so OpenChef rules would silently stop
  applying. The terminal sandbox, measured, allows only reads inside the workspace: no
  writes, no network, no reads outside.
- **Options:** (a) sandbox on, `proceed-in-sandbox`; (b) sandbox off, `request-review`
  (every command asks once); (c) use agy's own modes for OpenChef's modes.
- **Challenge (self-review):** (a) lets commands run unasked, so deny rules do not see
  them; and builds need writes, so every one escapes and costs a round-trip.
- **Decision:** (a). Unasked commands are contained to reading the workspace, which
  every mode allows anyway; anything that writes, reaches the network or leaves the
  workspace must escape with `BypassSandbox` and therefore reaches the approver, which
  applies the mode, deny rules and invariants. (b) would run approved commands with
  full user rights, weaker than Codex's `workspace-write`. (c) is ruled out by `auto`
  and `accept-edits` bypassing the host. OpenChef's modes are therefore implemented by
  the approver (as for Codex, D-003): agy always runs in ACP mode `default`; `plan`
  denies every request; `acceptEdits` auto-allows edits subject to invariants.
- **Consequences:** settings are written by OpenChef to its own `--cli_dir_name`
  directory (the user's agy configuration is never read). A repository under the temp
  tree loses containment (the sandbox allows `$TMPDIR`): the adapter refuses to start
  there. Approval requests carry `BypassSandbox` so the approver and the UI can show
  that a command leaves the sandbox. agy's `plan` mode is never used (it writes outside
  the workspace).
- **Amended (2026-12-05, security audit, #206):** under OpenChef's sandbox (D-032)
  agy's own cannot apply, and agy then runs commands unasked and unsandboxed (S1). A
  confined session therefore starts without `--sandbox`, with `request-review` in a
  `--cli_dir_name` of its own (`openchef-confined`): every command and edit asks
  OpenChef (m1-findings §11, "no sandbox, `request-review`"), and in plan mode the
  approver decides, letting reads run (D-056).

## D-016 — agy protocol rules: options by kind, swallow load replay, cancel by notification
*2026-11-25 · M2.4*

- **Decision:** permission answers select the option whose `kind` is `allow_once` /
  `reject_once` (ids changed between versions); if none matches, the request is
  cancelled. Updates received while `session/load` runs are history and are dropped
  (the D-005 failure mode). `Interrupt` sends `session/cancel` and waits for the prompt
  to return `cancelled` (kill and reload after 10 s, as for Claude). Usage is the
  prompt result's per-turn `usage`; cached reads are reported separately.
- **Consequences:** replay tests on `m18-load-resumed`, `m18-cancel`, `m18-bypass`.

## D-017 — agy: structured output by prompt, validation and one repair; response barrier
*2026-11-25 · M2.4*

- **Context:** agy has no native output schema (m1-findings §4), and ACP ends a turn with
  the `session/prompt` response, which the JSON-RPC peer delivers on a different path
  than the `session/update` notifications that precede it.
- **Decision:** the adapter appends the schema to the prompt, extracts the JSON value
  from the final answer (whole text, last fenced block, or outermost object/array) and
  validates it with `internal/schema` (`santhosh-tekuri/jsonschema/v6`, pure Go,
  Apache-2.0; external `$ref`s refused). One repair prompt follows a failure; a second
  failure ends the turn as `protocol`. Usage counts both prompts. The final answer is
  the agent text after the last tool call. `linerpc.Peer.Barrier` makes the adapter wait
  until every update read before the response was routed, so no chunk is lost or
  credited to the next turn. (2026-12-28) Two repair prompts, not one: agy ends a turn
  whose command was refused with no answer, which used the one up, and the plan that
  came next was lost for one quote. The prompt quotes the words before the mistake, and
  a backslash JSON has no escape for is a plain one.
- **Challenge (self-review):** a new dependency for one runtime. It is small, has no
  transitive network or cgo use, and the engine can reuse it to double-check native
  schema output.
- **Consequences:** tests `TestStructuredOutput`, `TestBarrierKeepsEveryChunk`,
  `TestBarrierOrdersNotificationsBeforeResponse`.

## D-018 — Domain model in `internal/task`; store transitions are compare-and-set
*2026-11-25 · M3.3*

- **Context:** the engine (M3.5), recovery (M3.7) and the CLI all need the task, step,
  attempt, session and turn types and the §7.1 state machine; the store must enforce the
  write-ahead rule (§11) when the daemon, a CLI command (`cancel`, `retry`) and recovery
  race for the same row.
- **Options:** (a) state machine inside `internal/engine`, store writes whatever it is
  given; (b) a dependency-free domain package that the store and engine both import, and
  every store transition guarded by the caller's expected state.
- **Challenge (self-review):** (b) adds a package not in §16 and makes the store
  validate rules the engine already knows. But with (a) the store would import the
  engine (cycle) or accept any status string, and a lost update between `cancel` and the
  engine loop is exactly the stale-state bug class the prototype had. Validating twice
  is cheap; the CHECK constraints are a third line against manual edits.
- **Decision:** (b). `task` holds the types, IDs (10-char Crockford base32, 50 random
  bits) and state machines. Every store transition is `UPDATE … WHERE status = from`;
  zero rows yields `ErrNotFound` or a `*ConflictError` with the actual state. Steps,
  attempts and sessions only change while their parent is in the right state; partial
  unique indexes allow one running attempt per step and one turn in flight per session.
  Process start tokens are stored as decimal text (uint64 does not fit SQLite INTEGER).
- **Review (independent agent):** found that `cancel` did not stop later side effects
  and that a resumed session could not be recorded. Fixed: attempts, sessions and turns
  start only while the task is active (running/reviewing); leaving the active states
  ends running attempts, interrupts turns in flight and resets running steps in the same
  transaction; `done` needs every step verified. A session row is one conversation: a
  process replaced within it updates the row (`SetSessionProcess`), a resume after a
  daemon restart is a new row with `resumed_from`, and the native id is unique among
  live rows only.
- **Consequences:** §16 lists `internal/task`. Tests `TestTransitionTaskConcurrent`
  (16 writers, one winner), `TestCancelRacesEngine`, `TestResumeAfterRestart`,
  `TestDoneRequiresFinishedWork`, `TestNativeIDUnique`.

## D-019 — Adapters report every process through `SessionSpec.OnSpawn`
*2026-11-25 · M3.5 prerequisite*

- **Context:** §5.1 requires each agent process to be recorded (PID + start time) before
  the first message, but the runtime contract hid processes inside the adapters. Claude
  also replaces its process within one conversation (stubborn interrupt, crash).
- **Options:** (a) expose the process on `Session` after `Open`; (b) a hook the adapter
  calls right after `procs.Start`, before any write.
- **Challenge (self-review):** (a) is simpler but too late: `Open` already wrote the
  handshake, so a daemon crash between start and record leaks an unrecorded process,
  and in-session respawns would go unnoticed. A hook runs on the adapter's goroutine and
  can block startup on a store write; that cost (one SQLite transaction) is the point.
- **Decision:** (b). `OnSpawn(ctx, procs.Identity) error` is called for every process
  start; an error wraps `runtime.ErrSpawnRejected`, kills the process and fails the
  operation; Claude does not retry its resume fallback after a rejection. The engine maps
  the first call to `store.RecordSession` and later ones to `store.SetSessionProcess`.
- **Consequences:** `runtimetest.SpawnRecorder` checks the ordering against each fake
  CLI; tests `TestOnSpawnRunsBeforeFirstWrite`, `TestOnSpawnRejectKillsProcess` per
  adapter, respawn coverage in `TestStubbornInterruptKillsAndResumes`.

## D-020 — M3 permission policy: file edits inside the worktree only
*2026-11-25 · M3.8 · superseded by D-023 (the evaluator replaced this approver)*

- **Context:** `openchef run` drives real CLIs from M3 on, but the permission evaluator,
  shell parsing and approval queue (§9) are M4. Something must answer approval requests
  now.
- **Options:** (a) allow everything (`bypassPermissions`); (b) allow file changes inside
  the task's worktree, refuse commands and other tools; (c) wait for M4 before running
  real CLIs.
- **Challenge (self-review):** (b) blocks agents from running tests themselves, which
  lowers first-try quality. But (a) lets an injected prompt run arbitrary commands with
  the user's credentials, and (c) leaves M3 untestable end to end. OpenChef runs the
  verification command itself and feeds failures back, so (b) still closes the loop.
- **Decision:** (b): `acceptEdits` mode, invariant deny rules, an approver that allows a
  file change only when every path is inside the worktree and outside `.git`,
  `.openchef` and `.claude`, and denies commands/tools with an explanation; questions get
  "decide yourself and say so". Subscription pools lose API key variables (§13).
- **Consequences:** replaced by the M4 evaluator; until then agents cannot run tests.

## D-021 — Permission matching: parsed commands, opaque runners, redirections as file access
*2026-11-26 · M4.1/M4.2*

- **Context:** §9.2 requires Claude Code's rule syntax with shell commands parsed into
  simple commands. Several cases are not covered by Claude Code's documentation.
- **Decision:**
  - Commands are split with `mvdan.cc/sh/v3` (Bash dialect) across lists, pipes,
    subshells, command and process substitution, compound commands and `sh -c` strings
    (nested up to 4 levels). Every simple command must be allowed; any deny denies.
  - A command is *dynamic* when a word expands at run time (`$X`, `$(…)`, globs, `~user`,
    `$'…'`), when it has variable assignments (`PATH=… x`), when it defines a function
    (which can shadow any name), or when it runs code it receives (`eval`, `source`,
    `xargs`, `sudo`, `exec`, `ssh`, `find -exec` …). Dynamic commands are never allowed
    by allow rules; prefix deny rules still match their static leading words.
  - Wrappers (`env`, `timeout`, `nice`, `nohup`, `time`, `command` …) are unwrapped, so
    `timeout 5 rm -rf /` meets `Bash(rm:*)`.
  - Redirection targets are file access: `>`/`>>` are checked as Write, `<` as Read,
    with the workspace and protected-directory invariants; `~/` resolves to home.
  - Edit rules cover Edit/Write/MultiEdit/NotebookEdit; Read rules cover Read/Grep/Glob;
    a pattern without a slash matches at any depth; a directory pattern covers its
    contents.
  - A settings file with any invalid rule or unknown key fails to load.
- **Challenge (self-review):** stricter than Claude Code in places (assignments,
  functions), so some harmless commands ask. Asking costs a click; a bypass costs the
  user's machine. A fuzz test found a parser-induced panic (`()0`), fixed and kept as a
  regression; the evaluator also recovers from panics as "ask".
- **Consequences:** `TestBypassCorpus` (23 bypass attempts), `FuzzSplit`, mode table.

## D-022 — Approval queue: durable requests, integer ids, task events, restart expiry
*2026-11-26 · M4.3*

- **Context:** §9.2 sends `ask` decisions and agent questions to one queue answerable
  from the CLI, denied after 15 minutes. The queue must survive a daemon restart without
  answering on behalf of an agent that is no longer waiting.
- **Options:** (a) an in-memory queue; (b) a table (`approvals`) with compare-and-set
  decisions and an in-memory map of waiters; for viewers, (c) a separate
  `approval/requested` broadcast to every connection, or (d) task events on the existing
  watch stream.
- **Challenge (self-review):** (a) loses the audit trail and leaves `openchef approvals`
  empty after a restart. A restarted daemon cannot hand an old answer to the agent: its
  process was killed and the resumed turn asks again, so keeping the old row pending
  would invite a decision that reaches no one. (c) pushes notifications to clients that
  never read them (back-pressure on the CLI) and duplicates (d), which `run`, `logs -f`
  and the future TUI already consume.
- **Decision:** (b) + (d). Ids are integers (`openchef approve 3`). `Ask` blocks until
  the user decides, the request expires (15 min → deny; a question gets "decide yourself
  and say so"), the agent stops waiting (`withdrawn`) or the daemon stops (left pending).
  On start, pending rows are settled `expired` by the daemon and stay listed. Requests
  and decisions are `approval_requested` / `approval_decided` task events; `--quiet`
  still shows requests. Summaries are stored and shown whole, multi-line commands
  included: people approve exactly what runs. An unwatched request raises a desktop
  notification (osascript / notify-send, arguments never through a shell; none on
  Windows). Until M4.4 wires the evaluator, file changes are still decided by the
  worktree rule of D-020 and everything else goes to the queue.
- **Consequences:** `TestApprovalRoundTrip`, `TestDenyAndAnswer` (through the daemon and
  CLI), `TestAskTimesOut`, `TestAskWithdrawnWhenAgentStops`,
  `TestRestartExpiresPendingRequests`, `TestDecideApprovalRace`. D-020's "no shell" now
  means "no shell without the user's approval".

## D-023 — Per-task permission mode; evaluator before the queue; links judged where they lead
*2026-11-26 · M4.4*

- **Context:** §9.3 maps six modes onto three runtimes; D-020's fixed policy
  (acceptEdits, worktree-only edits) and the M4.1 evaluator had to meet. The evaluator
  also compared paths lexically.
- **Options:** mode per daemon, per repository (settings only) or per task; for links,
  lexical matching, fully resolved matching, or resolved matching only for paths that
  leave the workspace through a link inside it.
- **Challenge (self-review):** a per-repository mode cannot express "this one task in
  plan mode". Fully resolved matching breaks users' absolute rules on macOS
  (`/etc` → `/private/etc`, `/var` → `/private/var`); lexical matching lets
  `src/out -> /` turn `Read(src/**)` into a read of anything. A bypass that a settings
  file can switch on for every task is one committed line away from running every
  command unasked.
- **Decision:** the mode is stored on the task (`permission_mode`, migration 0004; older
  rows are `acceptEdits`, the policy they ran under), chosen by `run --permission-mode`
  or the merged settings' `defaultMode`, else `manual`. `bypassPermissions` is accepted
  only when asked for per task and only in an isolated worktree; as a default it is
  refused. Each session loads the settings again and builds an evaluator for its
  worktree; private paths are OpenChef's home except `worktrees/`. The approver asks the
  evaluator first: allow and deny are answered at once, ask goes to the queue (D-022);
  mode changes (ExitPlanMode) always go to the user. Deny and ask rules are also passed
  natively (Claude), after the invariants. Paths that leave the workspace through a link
  inside it are judged where they lead; deny rules match both spellings; write
  invariants use pathguard (case, Windows aliases).
- **Consequences:** D-020's approver is gone. `TestApproverModeMatrix` (every mode ×
  Claude/Codex/agy request shapes, out-of-workspace writes denied in all),
  `TestSymlinkedPaths`, `TestSessionPolicy`, `TestRunPermissionMode`,
  `TestPermissionModeMigration`, `TestPermissionModesMatchRuntime`. Known limit: an
  absolute deny rule under a system link is matched as spelled and as resolved, not
  through every alias of its ancestors.

## D-024 — ask_user: a hidden `openchef mcp ask-user` per session, one tool, long timeout
*2026-11-26 · M4.5*

- **Context:** Claude's own `AskUserQuestion` is disabled (D-006), so questions need
  OpenChef's MCP tool; Codex and agy accept the same server. A question can wait up to
  the queue's 15 minutes, and the CLIs give MCP tool calls about a minute by default.
- **Options:** (a) an MCP server inside the daemon on a second socket; (b) this
  executable's hidden `mcp ask-user --task --agent` on stdio, forwarding to the daemon
  over the existing API (`approval/ask`).
- **Challenge (self-review):** (a) adds a listener and a second protocol to the daemon
  and needs a way to tell which agent is asking. (b) is a process per session, but CLIs
  start MCP servers that way anyway, the task and agent are fixed by its arguments, and
  each question dials the daemon afresh, so a daemon restart between questions does not
  break it. The socket is the user's own (0600), so any local process of the user could
  already queue a question; nothing new is exposed.
- **Decision:** (b). The server lists only `ask_user` (every listed tool is offered to
  the model, M1 findings); questions over 4000 characters are refused; an unanswered or
  unreachable question returns "decide yourself and say so" as a normal result. The
  call is withdrawn when the MCP connection closes. `MCPServer.ToolTimeout` (queue
  timeout + 1 min) becomes `MCP_TOOL_TIMEOUT` for Claude and `tool_timeout_sec` for
  Codex; agy has no known setting.
- **Consequences:** `TestAskUserThroughTheDaemon` (MCP client → server → daemon queue →
  `openchef answer` → tool result), `TestHandshakeAndToolList`, `TestAskUserAnswers`,
  `TestAskUserUnanswered`, adapter timeout tests.

## D-025 — Quota wiring: stored observations, stream before probes, kill switch in the store
*2026-11-26 · M4.6*

- **Context:** the quota package (#41) merges observations and runs probes; the daemon
  must feed it, keep it across restarts, schedule probes and let the user stop them.
- **Decision:**
  - Every observation (L1 from agent streams through an engine-sink decorator, L2 from
    probes) goes to `quota_observations`; a restarted daemon replays the last 8 days (a
    weekly window) and prunes older rows. Storing is asynchronous and bounded: the
    engine's sink must not block, so a backlog keeps the observation for routing and
    logs that it was not stored.
  - Probes run every 5 minutes, but a pool observed within that interval is skipped:
    the agents' own streams (Codex's rate-limit methods, Claude's `rate_limit_event`)
    are preferred over undocumented endpoints (§10.2). `openchef quota --refresh`
    always probes, still at most every 30 s per probe.
  - Switches: `quota.probes` and `quota.providers.<provider>` in `config.toml` decide
    which probes exist; `openchef quota probes off|on` is stored in the state database
    (`flags`) so it outlives the daemon without OpenChef rewriting the user's file. The
    config wins: the CLI switch cannot turn on a probe the config left out.
  - `openchef init` explains the probes and asks on a terminal (default yes), takes
    `--quota-probes on|off`, and writes the choice into the config. `doctor` shows a
    running daemon's probes, including one that disabled itself after a shape change.
  - L3 (per-step cost history) moves to M4.7, where admission is its only consumer.
- **Consequences:** `TestQuotaObservePersistAndRestore`, `TestQuotaProbesAndKillSwitch`,
  `TestQuotaShapeChangeDisablesProbe`, `TestQuotaScheduleSkipsFreshPools`,
  `TestQuotaSinkRecordsStreamSignals`, `TestProbesFor`, `TestQuotaCommand`,
  `TestDoctorShowsDisabledProbes`, `TestInitRecordsProbeConsent`.

## D-026 — Admission by measured window share; budgets as windows; quota router replaces cooldowns
*2026-11-26 · M4.7*

- **Context:** §10.3 admits a step to a pool only if its headroom covers the step's
  estimated cost with a 30 % margin, red pools take small steps only, and API pools have
  USD budgets. Providers report windows as percentages, not tokens, so a token-based
  cost estimate cannot be compared with headroom.
- **Decision:**
  - L3 measures each attempt's cost in the unit headroom is in: the largest increase of
    a window's utilization between the attempt's start and end (`quota.Spent`), skipped
    when nothing newer was observed or the window reset meanwhile; stored in `usage`.
    The estimate is the 75th percentile of the pool's last 20 costs; under three samples
    it is unknown and the step is admitted.
  - `quota.Admit`: exhausted → never; red → only estimates ≤ 5 % of a window;
    otherwise estimate × 1.3 ≤ the tightest window's headroom.
  - API pools' reported turn costs (`total_cost_usd`) are stored in `spend` and become
    windows `daily_usd` / `monthly_usd` (utilization = spent / budget, reset at local
    midnight / the first of the month), so health, admission and routing treat budgets
    exactly like quota windows. Subscriptions' notional costs are not recorded.
  - The app's quota router builds router candidates (tier, health, headroom, reset,
    API, weights, admission) and lets the phase's strategy choose; a pin skips
    selection but not admission; with no candidate it waits for the earliest reset.
    Effort is resolved for the chosen pool (profile, plan tier, pressure, surplus).
    A quota failure on a turn records the pool as exhausted until its reset (an hour if
    unknown). The M3 in-memory cooldowns are gone.
- **Consequences:** `TestRoutingFollowsQuota`, `TestPinnedAgentIsAdmittedNotChosen`,
  `TestWeightedSharesAndEffort` (3:1 within ±1 over 40 steps), `TestSpent`,
  `TestEstimate`, `TestAdmit`, `TestQuotaStepCosts`, `TestQuotaBudgets`. Weighted
  counters live for the daemon's life; persisting them is left for when a TUI shows
  shares.

---

## D-027 — Rewrite in Rust before R5; the Go code becomes the reference
*2026-11-27 · maintainer decision*

- **Context:** M0–M4 were built in Go. A proposal (`docs/research/2026-11-27-rust-proposal.md`)
  argued for Rust. The maintainer ruled out cost as a factor and chose to build v1 by
  AI-assisted ("vibe") coding with a three-person team, asking which language gives the
  most stable product.
- **Options:** keep Go; Rust; TypeScript (Node/Bun).
- **Challenge:** "Rust does not catch the bugs Go's stress runs found": true for timing
  and logic races, deadlocks and CLI quirks, which stay test-only in both languages.
  "Go can sandbox too": true (runc, gVisor, Lima, `go-landlock`), so the sandbox does
  *not* require Rust. "brush-parser is younger than mvdan/sh": true; handled by spike S4
  and fail-closed parsing. TypeScript was rejected because process-tree control and
  Linux confinement need native addons or external helpers, the failure class that
  ended the Python prototype.
- **Decision:** Rust. What decides it is compile-time correctness for AI-written code
  whose reviewers do not read every line: exhaustive `match` over state machines and
  protocol enums, no null, mandatory `Result` handling, no data races, panics isolated
  per task, and direct `pre_exec` confinement. Go's advantage in cancellation semantics
  is neutralised by the actor rule (D-030).
- **Consequences:** new repository `ugurboz/openchef`; the Go repository is renamed
  `ugurboz/openchef-go`, tagged `go-reference` and archived after M4 is merged there.
  No new features in Go. Research notes and `testdata/` carry over unchanged; each
  ported crate brings its Go tests over first (§18).

## D-028 — No container runtime: a built-in OS sandbox replaces the Docker backend
*2026-11-27 · maintainer decision*

- **Context:** v0.6 §21.3 ran sandboxed tasks in Docker-compatible containers. The
  maintainer requires OpenChef to work with no external runtime on any platform.
- **Options:** container backend (as before); built-in OS sandbox; built-in micro-VM.
- **Challenge:** "an OS sandbox is weaker than a VM": yes — it confines files and
  process privileges, not the kernel or network. For v1 the threat is an agent writing
  outside its worktree or reading private files; the kernel sandbox stops both. A VM
  per task means shipping kernels, images and a vsock protocol on three hypervisors, a
  product of its own; it is planned after v1 (§22). "agent CLIs may not run confined"
  (Keychain, nested sandboxes): unknown, hence spikes S1–S3 before any design is fixed,
  and fail closed when confinement is impossible.
- **Decision:** §21.3 is the built-in OS sandbox (Seatbelt, Landlock + seccomp, Windows
  restricted token or AppContainer), applied to agent processes and verification
  commands, with one policy intent on all OSes, failing closed. The container backend,
  `openchef export` and the container spikes are dropped.
- **Consequences:** `openchef-sandbox` crate (R4) after spikes S1–S3 (R1);
  `bypassPermissions` unattended requires `--sandbox`; network stays open in v1.

## D-029 — Bounded cross-provider debate is part of v1
*2026-11-27 · maintainer decision*

- **Context:** v0.6 §7.5 stored review findings without fixing them. The maintainer
  named "agents that debate and converge overnight" the product's core difference.
- **Options:** keep passive review; unbounded multi-agent chat; a bounded state machine.
- **Challenge:** "debate burns the subscriptions most users have (Pro/Plus)": hence
  severity gating (only located blockers/majors cost a turn), round limits by
  importance, a per-task turn budget, admission for every debate turn and depth lowered
  under quota pressure. "agents talk each other into wrong answers": verification stays
  the only judge of success; rebuttals go to a third provider or become `disputed`.
- **Decision:** §7.5 as amended: plan council for `high`/`critical`, review → fix rounds
  per step by importance, integration audit for `high`/`critical`, stagnation, quota and
  budget breakers.
- **Consequences:** findings schema in `openchef-core`; debate in `openchef-engine`
  (R5); the TUI gets a debate view (R6); the report lists disputed and open findings.

## D-030 — Rules for an AI-written Rust codebase
*2026-11-27 · R0*

- **Context:** all code is written by AI agents driven by three maintainers who do not
  review every line; the lead reviewer is also an agent. The rules must be enforced by
  tools, not by memory.
- **Decision:**
  - **Actors, not shared locks.** Every stateful component (session, task runner,
    store writer, approval queue, quota tracker, daemon core) is one `tokio` task that
    owns its state and receives typed command enums over bounded channels, with
    `oneshot` replies. No `Arc<Mutex<…>>` graphs; a `Mutex` is allowed only for a
    leaf value never held across `.await`.
  - **Cancellation is a message.** Long operations take a `CancellationToken`; nothing
    relies on dropping a future to stop a protocol exchange.
  - **Closed enums** for runtimes, events, failure kinds, statuses and findings;
    `#[non_exhaustive]` only on types crossing the API boundary.
  - **Workspace lints** deny `unsafe_code` (allowed in `openchef-procs` and
    `openchef-sandbox` only), `unwrap_used`, `expect_used`, `panic`, `todo`,
    `unimplemented`, `dbg_macro`, unused results; tests may `unwrap`.
  - **Errors** are `thiserror` enums per crate; `anyhow` only in the binary.
  - **Raw first:** every line from a CLI is written to `raw.jsonl` before it is parsed.
  - **Ported tests first** (§18); **one issue per PR**; the task card's file scope is a
    boundary (touching other crates needs the lead's approval on the issue).
  - **Review:** CI green on three OSes (and stress where it applies) and the lead's
    review are required to merge; the lead merges.
- **Consequences:** `AGENTS.md` (read by Claude Code through `CLAUDE.md`, by Codex and
  agy directly) carries these rules into every contributor's agent session.

## D-031 — Shell parsing: brush-parser behind a length and nesting guard
*2026-11-27 · R1.4 (spike S4)*

- **Context:** §9.2 needs a real shell parser in Rust. Go used `mvdan.cc/sh`.
- **Options:** `brush-parser`; tree-sitter-bash; a hand-written splitter.
- **Challenge:** "a younger parser will miss constructs": measured instead of assumed —
  the Go splitter itself was run as an oracle on 147 lines (the Go corpora plus 85
  hostile cases); the Rust port matches on 142, and every difference fails closed or is
  a Go bug (`> file` was not reported as a write). The oracle also caught a port bug
  that hid `export X=$(curl …)`. "It can crash": yes — deep nesting overflows its stack
  and aborts the process, which no `catch_unwind` stops.
- **Decision:** `brush-parser`, pinned exactly; reject lines over 64 KiB or nested deeper
  than 64 before parsing (safe on a 2 MiB stack even in debug builds); parse on a
  dedicated 8 MiB-stack thread; fail closed on parse errors, NUL bytes, `select` and
  substitutions inside parameter expansions; keep the corpus and oracle output as a CI
  test so a parser upgrade must pass it.
- **Consequences:** R4.1 starts from `spikes/shell-parser`.

## D-032 — Built-in sandbox: one sandbox, private TMPDIR, per-repository caches
*2026-11-27 · R1.1, R1.2 (spikes S1, S2)*

- **Context:** S1 (macOS Seatbelt, real logged-in CLIs) and S2 (Linux Landlock +
  seccomp on three Ubuntu kernels) tested the §21.3 policy.
- **Findings that decide the design:** the kernel stopped an agent with every permission
  prompt off from reading a secret or writing outside the worktree, on both OSes;
  sandboxes do not nest (Codex's own sandbox fails inside ours; agy then retries
  unsandboxed); unprivileged user namespaces are blocked on Ubuntu 24.04; compilers fail
  without a writable `TMPDIR`; Go needs redirected caches; DNS needs the resolver's
  symlink target.
- **Challenge:** "redirected caches make every task re-download": per-repository, not
  per-task, caches keep repeat runs fast; sharing the user's global caches would let an
  agent poison them for every other project, so that stays opt-in.
- **Decision:** §21.3 as amended — OpenChef's sandbox replaces the CLI's own (Codex
  `danger-full-access` under it), private `TMPDIR` always, per-repository caches,
  canonicalized paths, Linux through a self-confining helper without namespaces,
  macOS through generated Seatbelt profiles. Windows waits for S3.
- **Consequences:** D-003 (Codex sandbox per mode) and D-015 (agy sandbox always on) are
  amended in R4.5/R4.6 for sandboxed runs; `openchef doctor` probes that each sandbox
  applies.


## D-033 — Interim approver until approvals: mode-aware, no commands
*2026-11-28 · R3.6 · superseded by D-034*

- **Context:** R3 runs real agents end to end, but the evaluator, approval queue and
  `ask_user` arrive with R4. Go M3 forced `acceptEdits` on every session; the Rust
  service already stores a permission mode per task (`--permission-mode`), so the
  interim policy must not contradict it.
- **Decision:** the daemon's approver allows file changes only inside the task's
  worktree and outside `.git`, `.openchef` and `.claude` (symlinks resolved, Windows
  aliases refused: `openchef-permissions::pathguard`), refuses every change in `plan`,
  refuses shell commands and other tools in every mode except `bypassPermissions`, and
  refuses mode changes. Questions get a "make the reasonable choice and say so" answer.
  `bypassPermissions` sessions open only in an isolated worktree. The session's mode is
  the task's mode, so the adapters' native mapping (D-008, D-003, D-015) applies.
- **Challenge:** "refusing commands makes agents useless": OpenChef runs the step's
  verification itself, so a step completes without the agent running commands, as in
  Go M3; users who want commands ask for `bypassPermissions` per task.
- **Consequences:** R4.2 replaces the approver with the evaluator and the queue; the
  path guard stays as the invariant check under it.

## D-034 — Evaluator-backed approver: per-session policy, the queue for the rest
*2026-11-28 · R4.2 · supersedes D-033*

- **Context:** with the evaluator (R4.1) and the approval queue (D-022) in place, the
  interim approver of D-033 goes. Go `internal/app/{approver,policy,notify}.go` is the
  reference.
- **Decision:** each session loads the user, project and local settings files again
  (edits apply to the next session; a broken rule fails the session instead of
  silently allowing). The task's mode, fixed when it was created, wins over
  `defaultMode`; `defaultMode` sets new tasks' mode but can never be
  `bypassPermissions`, which runs only in an isolated worktree. The evaluator allows or
  denies at once ("OpenChef refused this: <reason> (<rule>)."); `ask` verdicts, every
  mode change and every question go to the queue, with the normalized request and the
  evaluator's reason kept as audit JSON. Deny and ask rules also reach the CLIs
  natively, after the invariant deny rules. Private, for reads and writes: every file
  of the OpenChef home except the worktrees, including the SQLite `-wal`/`-shm`/
  `-journal` companions of `state.db` (Go missed these). A queue failure while the
  agent waits is a denial the agent can read; an agent that stopped waiting or a
  stopping daemon is an approver error, which the adapter turns into a denial. The
  desktop notifier runs `osascript` / `notify-send` with title and body as separate
  arguments, on its own thread, killed after 5 s.
- **Challenge:** "asking for every edit in manual mode makes `openchef run` stall":
  that is what manual means in Claude Code too; `acceptEdits` or a `defaultMode` in the
  settings is the one-line answer, and `--quiet` runs still show the request with the
  commands that settle it.
- **Consequences:** the path guard remains the invariant check inside the evaluator.
  `ask_user` over MCP (R4.2b) reuses the same queue.

## D-035 — Quota in Rust: two actors, a published view, budgets in the local day
*2026-11-28 · R4.3, R4.4 · ports D-025, D-026*

- **Context:** Go's `service.Quota` was a mutex-guarded object whose probes ran under
  the same lock holder; D-030 asks for actors, and the engine's `Router::route` is
  synchronous.
- **Options:** (a) one actor owning tracker, costs and probes; (b) a monitor actor for
  state and a probe-runner actor for the L2 probes, with the monitor publishing an
  immutable view over a `watch` channel; (c) a lock around the tracker.
- **Challenge:** (a) blocks every observation, report and routing read for up to 10 s
  per probe. (c) is the shared-lock graph D-030 forbids. A `watch` view is copied on
  every change, but a tracker holds a handful of pools, so the copy is cheap next to
  a turn.
- **Decision:** (b). Engine-facing calls (`observe`, `attempt_*`, `spend`, `exhausted`)
  use `try_send` into bounded queues and never block; a full queue loses the record
  and logs it (Go kept such observations in memory; here the monitor's queue is the
  memory, 1024 deep). A manual refresh asks the runner, which hands observations to the
  monitor before replying, so the report that follows includes them. The router
  reads the latest view synchronously. Quota sees engine events through a new
  service tap (`Deps.tap`), ahead of the event log. Windows store `duration` as whole
  seconds. API budgets' days and months use the local UTC offset read by `openchef
  daemon run` before its runtime starts threads (Unix cannot read it safely later);
  unknown means UTC. The `ask_user` question limit counts characters, not bytes.
- **Consequences:** `Ordered` and its cooldowns stay in the engine for tests; the
  daemon routes with `QuotaRouter`. Tests port `TestQuota*`, `TestProbesFor`,
  `TestQuotaSinkRecordsStreamSignals`, `TestRoutingFollowsQuota`,
  `TestPinnedAgentIsAdmittedNotChosen`, `TestWeightedSharesAndEffort` and
  `TestQuotaCommand`. `openchef doctor` does not show a running daemon's probes yet
  (#43).

## D-036 — The sandbox as a spec rewrite: one hook, parameters not text, fail closed
*2026-11-28 · R4.5, R4.6, R4.8 · implements D-028, D-032*

- **Context:** §21.3 and the S1/S2 spikes fixed the policy and the mechanisms
  (Seatbelt; Landlock + seccomp through a self-confining helper). Nothing in Go exists
  to port; the design is new.
- **Options for where confinement happens:** (a) each adapter and the verification
  runner build their own wrapper; (b) one `procs::Confine` function that rewrites a
  process `Spec` before it starts, carried by `SessionSpec.confine` and
  `verify::Spec.confine`, built by the daemon per task; (c) confinement inside
  `openchef-procs` itself.
- **Challenge:** (a) copies policy decisions into three adapters. (c) makes the process
  crate know policies and agent CLIs. (b) keeps the sandbox crate ignorant of runtimes,
  the adapters ignorant of policies, and procs unchanged: process-tree control still
  happens on the wrapper process, which is the confined process on macOS (`sandbox-exec`
  execs) and on Linux (the helper execs).
- **Decision:** (b).
  - *Policy:* writable = worktree, a per-task temp dir, the repository's cache
    (`~/.openchef/sandbox/cache/<repo-id>`), the worktree's git admin directory, the
    agent CLI's state (S1 table); readable additions under home = toolchains, git
    configuration, the repository's git common directory (without it git cannot work in
    a worktree of a repository under home, which the spikes, run under `/tmp`, missed);
    private = OpenChef's own files, denied last.
  - *macOS:* the profile text contains only parameter names; every path is a `-D`
    parameter, so no path can change the profile. File *metadata* stays readable under
    home (`file-read-metadata`): git resolves every directory above the repository's
    common dir and fails without it (found by the daemon's kernel test, not by S1, whose
    repository sat directly in `/tmp`). Contents and listings stay denied; Landlock never
    restricted metadata, so the platforms agree.
  - *Linux:* Landlock cannot carve a denied path out of a granted one, so a policy that
    grants a parent of a private path is refused; `NotEnforced` refuses; seccomp denies
    the S2 list. The helper is `openchef __sandbox`, dispatched before argument parsing.
  - *Fail closed everywhere:* `run --sandbox` is refused when the platform check fails;
    a sandboxed task's verification never runs unconfined (no `confine_verify` → error);
    an unknown runtime cannot run sandboxed; Windows returns `Unsupported` (R4.7).
  - *Codex* runs `danger-full-access` inside our sandbox (amends D-003 for sandboxed
    sessions); agy is unchanged and its own sandbox is not counted (amends D-015).
- **Known limit:** the sandbox confines files, not the daemon's socket: a confined agent
  can still call the daemon API, as an unconfined one can through the CLI (#45).
- **Consequences:** `doctor` shows whether the sandbox applies; kernel tests on macOS
  and Linux check that a confined command cannot read a home secret, write outside, or
  read OpenChef's state. A live, logged-in Claude Code 2.1.326 turn under the generated
  profile (`tests/live.rs`, `OPENCHEF_LIVE=1`), in a worktree of a repository under the
  home directory, wrote its worktree and was refused the secret; it also showed that
  Claude now names its cwd file `claude-<hex>-cwd` (S1 saw decimal), which the profile
  now allows. A live Codex 0.172.0 turn (`exec --sandbox danger-full-access`) behaved the
  same. agy, the Codex app-server transport, and every live turn on Linux are still to
  be run.

## D-037 — Planning: attempts with roles, planning as an active state, strict plans
*2026-11-28 · R5.1*

- **Context:** a pipeline task starts with a planner agent (§7.5 phase 1). Go stopped
  before M5, so there is nothing to port. A planner, like the critics, reviewers,
  arbiters and auditors of R5.2–R5.4, starts agent processes that must be recorded
  before their first write (§5.1) and swept after a daemon crash, yet it works on no
  step: `attempts` referenced `steps` by foreign key and allowed one running attempt per
  step, and `planning` was not an active state, so the store refused sessions there.
- **Options:** (a) a second table for non-implementing agent work, with sessions
  referencing either; (b) attempts gain a `role`, task-level roles use step 0, the
  foreign key to steps goes; (c) run planners unrecorded.
- **Challenge:** (c) breaks the kill-the-daemon guarantee. (a) duplicates the attempt,
  session, turn and recovery machinery, or makes `sessions` point at two tables. (b)
  loses the database's check that an attempt's step exists; the store checks it in code
  for step roles, and a `CHECK` ties step 0 to the task-level roles. Rebuilding a
  referenced table in SQLite cascades unless foreign keys are off, so the migration
  runner turns them off outside its transactions and runs `foreign_key_check` inside.
- **Decision:** (b), migration 0003, one running attempt per (task, step, role).
  `planning` is active; `planning → waiting_quota | needs_attention` and back, and
  `awaiting_approval → planning` (replan). The planner's session is forced into `plan`
  mode by the daemon while the task plans, so both the CLI and the approver's evaluator
  refuse edits. The plan is structured output validated strictly by OpenChef (unknown
  fields refused, 1–7 steps, relative paths inside the repository, explicit `null` for
  no verification); one repair turn quotes every problem; a second failure parks the
  task with the raw answer in the event log. Approval can edit the plan as JSON under
  the same validation; `--yes` approves a valid plan at once.
- **Consequences:** R5.2–R5.4 reuse the roles. Until R5.2 an approved pipeline ends
  `done` after its last step.

## D-038 — Review loop: another provider, located findings, bounded fix rounds
*2026-11-28 · R5.2 · amended by D-161*

- **Context:** after a pipeline step passes verification, a reviewer reads its diff and
  the implementer fixes what it finds (§7.5 phase 4). Go stopped before M5; nothing to
  port. The loop must catch real defects without turning into an endless, expensive
  argument, and most users are on Pro plans (D-029: frugal by default).
- **Options:** (a) review with the implementer's own provider in a fresh session;
  (b) a reviewer of another provider, findings as free text; (c) another provider,
  schema-validated findings, only located ones cost a turn, a fixed round budget.
- **Challenge:** (a) shares the implementer's blind spots. (b) cannot be counted,
  settled or reported, and any vague remark would cost a fix turn. (c) can miss a real
  but unlocated concern (it is kept as a nit, shown, not acted on), and with no review
  left after the last fix round, that round's fixes are unconfirmed.
- **Decision:** (c). Review runs for pipelines only; a single-step `run` stays the fast
  path. Rounds are fix rounds from the step's importance with the task's as the floor:
  low 0, normal 1, high 2, critical 3; the reviewer's minimum tier also follows the
  importance, never downgraded. Each round is a new `review` attempt and session (fresh
  eyes) in `plan` mode on an agent whose runtime differs from the implementer's; none
  available, or an answer invalid after one repair turn, skips the review with a
  recorded `review_finished: skipped` and never blocks the step. A blocker or major
  with neither a file nor a contract becomes a nit. Blockers and majors go to the
  implementer's open session, which answers `FIXED <id>` or `REBUT <id>: <evidence>`;
  a rebuttal makes the finding `disputed` (the R5.3 arbiter settles it) and costs no
  further turn. Every fix is re-verified under §7.2's retry budget. A finding from
  round n that round n+1 does not report again is `fixed`; in the last round the
  implementer's `FIXED` claims are taken, the rest stay `open` for the report. The
  `findings` table keeps every round; `status <task>` shows each finding as its latest
  round left it, listing the open and disputed ones.
- **Consequences:** a pipeline step costs at most 1 + 2·rounds extra turns plus one
  repair turn per review. Unconfirmed last-round fixes are visible as `fixed` by claim;
  the R5.6 audit reviews the whole diff again. Stagnation detection and a
  quota-lowered depth come with R5.4; `[debate]` configuration with it. The `findings` table
  already admits step 0 (the plan council) and `dismissed` (an arbiter's verdict) for
  R5.3, since changing a `CHECK` in SQLite rebuilds the table.

## D-039 — Plan council and arbiter: critique rounds, persistent critics, one batched ruling
*2026-11-28 · R5.3*

- **Context:** §7.5 phase 2 (critics read the plan before approval) and phase 4.4 (a
  rebutted finding goes to an arbiter on a third pool). Go stopped before M5; nothing to
  port. Both add turns on entry plans (D-029), so each must be bounded and must never
  block the work it judges.
- **Options (council):** (a) rounds as revision rounds, like D-038's fix rounds, the
  last revision unconfirmed; (b) rounds as critique rounds, the last critique's findings
  shown at approval; (c) a fresh critic session per round, or (d) one kept across
  rounds. **(arbiter):** (e) an arbiter turn per disputed finding inside the review loop;
  (f) one batched turn per step after the loop.
- **Challenge:** a plan always passes a person before anything runs, unlike a commit, so
  (b) leaves the final word to the user instead of spending a revision nobody checks.
  A fresh critic (c) re-reads the repository every round, the most expensive part of a
  critique; a kept session (d) reads once and sees the revision, at the cost of anchoring
  on its first view, which the "report again only what is still present" rule limits.
  (e) multiplies turns by findings and interleaves with fixes; (f) costs one turn and
  sees all disputes against the final diff. Letting the implementer rebut an upheld
  finding again would make the loop unbounded.
- **Decision:** (b), (d), (f). Council depth by the task's importance raised to the
  highest step importance the planner proposed: `high` 1 critic, ≤ 2 critique rounds;
  `critical` 2 critics on two other providers when available, ≤ 3. Critics are `council`
  attempts at step 0 in `plan` mode; a plan finding is located by a repository file or
  `contract: "step N"` within the plan, else it is a nit; ids are stored as
  `<critic>/<id>`. The planner revises in its own session with no rebuttal channel; a
  failing critic is dropped and an invalid revision keeps the last valid plan, so the
  council never blocks approval. The arbiter runs once per step when any blocker or
  major is `disputed`, on a pool neither the implementer nor any reviewer used,
  preferring a provider none of them is; verdicts are strict JSON (one reasoned
  `uphold`/`dismiss` per finding, one repair turn). `dismiss` → `dismissed`; `uphold` →
  `open` and one fix turn in which rebuttals are no longer accepted, re-verified, with
  `FIXED` claims taken. Critics, reviewers and arbiters route through one
  `Router::route_independent` (runtimes and pools to avoid), with the `review` phase's
  routing settings. Migration 0005 lets critics of one task run side by side (one
  running attempt per critic instead of per role); every other role keeps one running
  attempt per step.
- **Consequences:** council cost ≤ critics × rounds critiques + (rounds − 1) revisions
  (+ repairs); arbitration ≤ 1 ruling (+1 repair) + 1 fix per step. `openchef plan` and
  `status` list the council's open findings next to the plan. A daemon restart during the
  council restarts planning (D-037). Quota admission of these turns and the task-wide
  budget come with R5.4. `--importance` on the CLI is still missing (#52).

## D-040 — Circuit breakers: pipeline-only stagnation, one escalation, a persisted task budget
*2026-11-28 · R5.4*

- **Context:** §7.5's breakers (stagnation, quota, budget) and its quota-lowered depth.
  Go stopped before M5; nothing to port. The breakers must bound the debate of
  D-038/D-039 even when agents loop, quota runs out or the daemon restarts.
- **Options (stagnation):** (a) on every task's §7.2 loop, or (b) on pipeline steps
  only; signals kept (c) in the store or (d) in memory per step run. **(escalation):**
  (e) a fresh attempt from the last verified commit, or (f) one on the worktree as left.
  **(budget):** (g) counted in memory per run, (h) derived from stored turns, or (i) a
  counter on the task spent atomically. **(pressure):** (j) any configured pool, or (k)
  the pools the debate actually spends.
- **Challenge:** a `run` task has no debate and §7.2 already bounds it; changing its
  retries would change the ported Go behaviour and surprise a pinned user, so (b).
  Signals in memory (d) cost nothing and a restart only gives one extra try; storing
  hashes (c) would need a table for a heuristic. A fresh start (e) throws away work the
  escalation agent could finish in one turn; (f) keeps it and the verification still
  judges. Stored turns (h) cannot tell a fix turn from a §7.2 retry; an in-memory count
  (g) refills on every restart; (i) is one column and one conditional update. Pressure
  on an unused pool (j) would lower depth for no saving; (k) checks the payers.
- **Decision:** (b), (d), (f), (i), (k). Stagnation = the same verification failure
  fingerprint (exit status + output with ANSI, digit runs, worktree path and whitespace
  normalized) twice in a row, a worktree state (git tree, `.openchef` excluded) equal to
  one before the previous, or a blocker/major reopened with the id and file of a finding
  settled `fixed`. One escalation turn: a new `implement` attempt for a frontier agent
  (routed as `critical`) on another pool, verification once without retries, commit on
  a pass with no further review; otherwise, and when no escalation is possible (pin, no
  agent, budget), `needs_attention`. Independent agents all refused by admission or a
  cooldown → "skipped for quota" (`NoAgent::quota`); a fix turn out of quota fails over
  like an implement turn, and review rounds continue from the step's last recorded round
  so the limit holds across attempts. `max_turns_per_task` (default 2 × steps + 4)
  counts critic, revision, review, arbiter, fix and escalation turns, repairs included,
  in `tasks.debate_turns` (migration 0006). `[debate.<importance>]` overrides the
  depth table within caps; an `auto` pool in `yellow`/`red` (planner's or implementer's
  before the debate, each judge's when routed) lowers depth one level, once.
- **Consequences:** a stagnating step costs at most one extra turn plus one escalation
  before a person sees it; the debate of a task never exceeds its budget across
  restarts; `openchef status` shows the turns spent. The budget is never refilled, not
  even by `retry`: a person who wants more debate raises the limit.

## D-041 — Team mode: scope-derived dependencies, worker tasks, a stateless merge queue
*2026-11-28 · R5.5 · amended by D-150*

- **Context:** §8.1 `team` mode (independent steps in parallel, a merge queue) and
  `openchef merge`. Go never had team mode; nothing to port. The engine drives one task
  as one sequential `Run`; steps, attempts and the debate budget are already per step
  in the store.
- **Options (dependencies):** (a) the planner declares them, or (b) they follow from
  overlapping `files` scopes. **(parallelism):** (c) concurrent futures inside one engine
  task, or (d) one Tokio task per worker with its own `Run`. **(queue state):** (e) a
  queue table, or (f) derived from git: trailers on the integration and step branches.
  **(paths):** (g) §8's `<task>/step-N` and `openchef/<task>/step-N`, or (h)
  `<task>.step-N` (a sibling of `<task>`) and `openchef/<task>-step-N`.
- **Challenge:** declared dependencies (a) need a schema change and a planner that gets
  them right; scopes (b) already exist, are validated and are what makes a merge
  conflict likely, and an unscoped step simply serializes. (c) would need a futures
  dependency and a `Run` shared mutably by several step loops; (d) reuses the step loop
  unchanged with a per-worker workspace and base. A queue table (e) can disagree with git
  after a crash between a merge and its row; (f) cannot. (g) nests a worktree inside the
  integration worktree (its commit would stage a gitlink) and the ref
  `openchef/<task>/step-N` cannot coexist with `openchef/<task>`. A sibling keeps every
  worktree at `<worktrees>/<repo>/<name>`, which the sandbox reads the repository from.
- **Decision:** (b), (d), (f), (h). At most `Limits::team_workers` (3) workers; a
  worker's park is reported to the coordinator, which parks the task only when nothing
  else can run. A worker commits on its step branch and leaves the step `running`; the
  queue rebases it onto the integration branch, verifies it there and fast-forwards,
  then marks it `verified`. A conflict or failing verification resets the worker to the
  integration tip and runs the step again with the conflict and its saved patch, within
  `max_retries`. `openchef merge` (daemon `task.merge`) fast-forwards or merges a `done`
  task's branch into the user's clean, attached branch and aborts on conflict.
- **Consequences:** a plan without scopes behaves as `isolated`; parallel steps share
  the task's debate budget through its atomic counter (D-040); a restart rebuilds the
  queue from branches. `pipeline` gains `--mode` and `--importance` (#52).

## D-042 — Integration audit: whole-task review, blockers fixed by one appended step
*2026-11-30 · R5.6 · amended by D-151*

- **Context:** §7.5 phase 5: after the last step of a `high`/`critical` task, the task's
  verification runs on the integration branch and a reviewer from a provider that wrote
  none of the steps reads the whole diff; blockers get one fix round. Go had no audit.
  `reviewing` exists in the state machine but nothing enters it yet.
- **Options (the fix round):** (a) a task-level fix loop with its own fixer role;
  (b) reopen the last step; (c) append one fix step to the plan. **(audit state):**
  (d) derived from attempts and findings, or (e) recorded on the task.
- **Challenge:** (a) would duplicate what a step already has (retries, failover,
  waiting for quota, recovery, the team queue) and needs a new write-capable role.
  (b) breaks "verified is final" and makes step trailers ambiguous. (c) reuses all of
  it, at the cost of an 8th step slot (a plan stays ≤ 7) and a marker so the fix step
  is not reviewed again. A skipped review leaves no attempt, so (d) cannot tell
  "audited, clean" from "never audited"; (e) can.
- **Decision:** (c) and (e). The verification is every distinct step command in plan
  order on the integration worktree; a failure is a blocker (contract
  `verification`). The reviewer is routed independently of every implementing runtime,
  or the review is skipped and recorded. Blockers become step N+1 (scope: their files;
  verification: the commands joined with `&&`; importance: the task's; no review);
  majors and nits are reported. Findings carry a phase (`council`, `review`, `audit`).
- **Consequences:** one audit per task even across restarts; a fix step that fails
  parks the task like any step; the debate budget pays for the audit review; the
  report shows audit blockers next to the fix step's commit rather than claiming them
  fixed, because no second review confirms them.
- **Amended (2026-12-27):** the steps leave the last debate turn to the audit; only an
  escalation may take it. In two long trials 3 of 11 tasks were merged with no look at
  the whole, because their steps' reviews had spent the budget.

## D-043 — TUI: an Elm-style client with a connection actor and an input thread
*2026-11-30 · R6.1 · key list superseded by D-047*

- **Context:** §12.2 asks for a `ratatui` TUI that is only a client (§3): closing it never
  stops work. Go had no TUI. The daemon API offers calls and per-task event
  notifications (`task/watch`); there is no task-list notification yet.
- **Options (structure):** (a) widgets holding their own state and calling the daemon,
  or (b) one `App` state changed only by `update(app, msg) -> Vec<Cmd>`, drawn by a pure
  `view(app, frame)`, with side effects as commands. **(I/O):** (c) crossterm's
  `EventStream` (needs a `futures` dependency), or (d) a thread on
  `crossterm::event::poll/read` feeding a channel. **(task list freshness):** (e) a new
  daemon notification, or (f) polling `task/list` while the TUI is open.
- **Challenge:** (a) spreads I/O through drawing code and cannot be tested without a
  daemon and a terminal. (b) makes every behaviour a unit test on plain data and every
  screen a `TestBackend` snapshot, and keeps the daemon behind one actor (D-030). (c) adds
  a dependency for what a 60-line thread does. (e) is the better end state but changes the
  API for one client; (f) costs one local call per second.
- **Decision:** (b), (d), (f). The connection actor owns the `Client`, executes `Cmd`s
  one at a time and turns results and notifications into `Msg`s; the input thread stops
  on a flag. The terminal is restored on every exit path, a panic included. Keys follow
  Claude Code and Codex: arrows/`j` `k` move, Enter opens, Esc goes back, PgUp/PgDn
  scroll, Ctrl-C quits (it never cancels a task). `openchef` with no arguments opens the
  TUI when stdout is a terminal and prints help otherwise.
- **Consequences:** the TUI and `logs -f` format events separately (styled lines versus
  plain text) from the same event vocabulary; a `task/updated` notification can replace
  the polling later without touching `update`.

## D-044 — Unattended mode: deterministic risk classes, a deferred status, an away answer
*2026-11-30 · R7.1*

- **Context:** §21 lets a pipeline finish while the user is away: after plan approval
  nothing may block on a person. Today every `ask` verdict and every `ask_user` question
  waits in the queue (D-022) and expires after 15 min as a denial, so an overnight task
  stalls or fails on the first unexpected command. Go had no unattended mode.
- **Options (deciding an `ask`):** (a) an LLM judge, (b) allow everything inside the
  sandbox, (c) deterministic classes over the parsed command and resolved paths.
  **(Critical requests):** (d) deny and forget, (e) deny now, store as `deferred`, and
  let the user approve later (R7.2). **(Questions):** (f) let them expire, (g) answer at
  once with an "away" answer and record it.
- **Challenge:** (a) is non-deterministic, costs quota and can be talked into approving
  by the agent it judges. (b) leaves the network open (§21.3): `curl … | sh` and
  `git push` would run. (c) is auditable and testable; anything it does not model is
  `critical`, so it fails closed. (d) loses the work the request stood for; (e) keeps it
  with its context, and the agent continues around it. (f) wastes 15 min per question.
- **Decision:** (c), (e), (g).
  - `openchef-permissions::risk::classify(request, workspace, classes)` → `Routine` or
    `Critical`. A shell command is routine only when **every** simple command is
    (parser of §9.2; unparseable → critical). Built-in routine: `Read`/`Glob`/`Grep`;
    edits whose resolved paths stay in the workspace; build/test/lint/format commands
    (`cargo build|test|check|clippy|fmt|nextest|doc`, `npm|pnpm|yarn test|run …`,
    `go build|test|vet|fmt`, `pytest`, `ruff`, `tsc`, `eslint`, `prettier`, `make`
    without `install`); read-only git (`status`, `diff`, `log`, `show`, `rev-parse`,
    `ls-files`, `blame`, `branch` without flags); file utilities on workspace paths
    (`ls`, `cat`, `head`, `tail`, `wc`, `grep`, `rg`, `find` without `-exec`/`-delete`,
    `sed` without `-i`, `mkdir`, `touch`, `cp`, `mv`, `rm` without `-r`). Everything
    else is critical, explicitly: network (`curl`, `wget`, `ssh`, `scp`, `git
    push|fetch|pull|clone`, `WebFetch`, `WebSearch`), installs and lockfile writes,
    `sudo`/`su`/`chmod`/`chown`, `env`/`printenv`/`export`, recursive deletes, any path
    outside the workspace, mode changes and MCP tools.
  - `[unattended] routine = [...]` and `critical = [...]` (rule syntax of §9.1) are
    checked before the built-ins; a request matching both is critical.
  - A task carries `unattended` (`run|pipeline --unattended`). Plan approval stays up
    front. `bypassPermissions` + `--unattended` requires `--sandbox` (§9.3).
  - The approver, on `Ask` for an unattended task: routine → allow, recorded as an
    approval settled `allowed` by `unattended`; critical → a new status `deferred`
    (final for the agent, open for the user), recorded with the session's running
    attempt, and the agent is told: "This needs the user, who is away; it has been
    deferred. Continue with the remaining work and leave a clear TODO where it
    belongs." Deny rules and invariants still decide first, unchanged.
  - `ask_user` on an unattended task is answered at once: "The user is away. Make the
    most reasonable assumption, state it in your final answer, and continue." The
    question is recorded `answered` by `unattended`.
  - `openchef deferred` lists deferred items; `openchef deferred reject <id>` closes
    one (`rejected`). Approving resumes the work (R7.2).
- **Consequences:** migration 0008 rebuilds `approvals` (statuses `deferred` and
  `rejected`, decider `unattended`, nullable `attempt_id`) and adds
  `tasks.unattended`. The report (R7.4) reads everything from the approvals table. A
  routine classification is never stronger than a deny rule, and it never fires for an
  attended task.
- **Amended (2026-12-01, review of #97, owner's decisions):**
  - Built-in routine commands accept only the options in their argument table
    (`risk/commands.rs`); any other option is critical. Every path an argument names,
    option values included, must stay in the workspace; written paths also pass
    pathguard's protected directories; read and written paths also pass the session's
    deny rules and private paths.
  - A request the user's own `ask` rule names is critical while the user is away.
  - A command known only at run time is critical before user `routine` rules apply.
  - Only roles that work after plan approval (implement, review, arbiter, audit) are
    settled unattended; the planner's and the council's requests and questions reach
    the user. This also holds for `ask_user` over MCP, decided from the asking agent's
    running attempt.
  - `deferred reject` keeps the deferral's reason and appends the user's.

## D-045 — TUI redesign: agents in the centre, quota and stage tree on the right, Claude Code footer
*2026-11-30 · R6.7 (supersedes the R6.5 progress tree)*

- **Context:** the maintainer tried R6.1–R6.4 and rejected the look: a task list with a
  task view does not show several agents at once, the quota left per CLI is invisible,
  and the footer does not feel like Claude Code. A mockup was iterated with the
  maintainer (link in the R6.7 card).
- **Options (centre):** (a) one focused task view, (b) a fixed agent grid, (c) grid,
  tabs and list+focus, user-selectable. **(progress):** (d) the R6.5 tree that grows a
  leaf per session, (e) a fixed four-level balanced tree with phases mapped to leaves.
  **(model choice):** (h) keep §7.4 automatic only, (i) a user-editable
  profile × runtime matrix of model and effort pins over §7.4.
- **Challenge:** (a) is what was rejected; (b) breaks on narrow terminals. (d) changes
  shape with the plan and cannot double as an icon; (e) is always the same picture, so
  progress is read at a glance and the same tree is the logo. (h) hides choices users asked for; (i)
  keeps `auto` as the default of every cell, so §7.4 is unchanged unless a user pins.
- **Decision:** (c) with `grid` the default and a `tabs` fallback when it does not fit;
  (e); (i), with importance's tier floor still binding, and a `chef` row for the
  supervising agent of D-046, whose model and effort the status line shows.
  Permission and workspace modes are chosen for the next task from the footer
  (`shift+tab` cycles `manual → acceptEdits → plan → auto` like Claude Code; `ctrl+t`
  toggles isolated/team); a running task keeps its modes. A custom status line command
  works like Claude Code's `statusLine`.
- **Consequences:** R6.5 is closed unmerged (its phase model is reused); new API calls
  `settings/get`, `settings/set` and `route/preview`; `[tui]`, `[tui.statusline]` and
  `[models.<profile>.<runtime|chef>]` config sections; approvals still need a focused
  modal (D-043).

## D-046 — Chef: one supervising agent that approves and steers the others
*2026-11-30 · R7 (Chef cards) · partly superseded: `/chef off` and the fall back by D-062, the reserve default (0.15) and the ladder by D-063*

- **Context:** the maintainer wants an agent that actively manages the others: it
  answers their permission requests and watches how they are doing, so the user is only
  asked about what matters. Until now orchestration was deterministic (§7) and every
  `ask` reached the user (R4.2) or, in R7's draft, a fixed routine/critical split.
- **Options:** (a) keep deterministic only; (b) a Chef per task; (c) one Chef per daemon.
  **Approval authority:** (d) Chef only recommends, (e) Chef settles everything but deny
  rules, (f) Chef settles routine and medium-risk requests, critical ones go to the user,
  except in a sandboxed task where Chef settles those too. **Intervention:** (g) messages
  only, (h) messages, restart, reassign, (i) full: also edit the plan, add/remove steps,
  cancel the task.
- **Challenge:** (a) is what the maintainer rejected. (b) multiplies the most expensive
  sessions by the number of parallel tasks and cannot weigh tasks against shared quota;
  (c) sees all tasks and all pools at once. (d) blocks whenever the user is away; (e)
  lets a model push, install or reach the network unseen on the host; (f) keeps the
  host-critical decisions human while the sandbox (§21.3) contains what Chef allows
  there. (i) was the maintainer's explicit choice; its risk is bounded by the invariants
  below, not by a smaller tool set.
- **Decision:** (c), (f), (i). Order of authority for a request: invariants and deny
  rules → `allow` rules → R7.1 risk class → Chef (routine and medium; critical too when
  the task runs `--sandbox`) → user (critical on the host; deferred in `--unattended`).
  Chef never sees raw agent output: the daemon sends it digests (task state, recent tool
  calls, findings, quota, breaker signals) on triggers (a request, a stall, a breaker,
  a step boundary) and at most every few minutes while work runs. Chef acts only through
  OpenChef's own MCP tools (approve/deny with reason, message an attempt, restart or
  reassign an attempt, edit the plan, add/remove a step, cancel a task, notify the
  user), each recorded as an event with its reason and shown in the TUI. Invariants:
  deny rules, sandbox limits, the debate budget and circuit breakers bind Chef as they
  bind any agent; Chef cannot change permissions or its own authority; the user can
  overrule or switch Chef off (`/chef off`) at any time. If Chef is unavailable (quota,
  crash, switched off) requests fall back to the pre-Chef path (user, or deferred when
  unattended). Its model and effort come from `[models.<profile>.chef]`.
  **Chef's quota is managed automatically and protected** (maintainer, 2026-11-30: "Chef's
  tokens must never run out; when little is left it goes to Chef, not to the workers"):
  (1) a reserve on Chef's pool: once a window's remaining share drops to
  `[chef] reserve` (default 15 %), admission stops starting worker turns on that pool
  (they move to other pools or wait, `waiting_quota`), so what is left serves Chef;
  (2) under pressure Chef economises before it ever stops: longer heartbeat, digests
  limited to triggers, effort one level down, then a cheaper model of the same
  provider; (3) if its provider still runs dry, OpenChef **forces the user to switch
  Chef's provider** (maintainer, same day): a blocking Chef-provider dialog in the TUI
  (a notice on every CLI command) lists the other providers with their remaining quota;
  until one is chosen no new worker turn starts and requests go to the user. Chef
  names its own successor ahead of time (when the economy ladder starts) and the dialog
  preselects it; if the user does not answer within `[chef] switch_after` (default
  2 min), or the run is `--unattended`, Chef moves to that successor by itself (or the
  provider with the most headroom if none was named) and the event and report say so.
  **A switch is temporary** (maintainer: "when the chosen Chef's tokens are renewed it must
  switch back, above all overnight"): the user's chosen Chef stays recorded as the home
  agent, and when its window resets (known reset time, or the next probe shows headroom
  above the reserve) Chef rotates back to it with its state summary, also in unattended
  runs; only an explicit choice with `ctrl+s` changes the home agent; (4) only when every provider is exhausted
  does the pre-Chef fallback apply, and Chef resumes on the first reset.
- **Consequences:** new crate-level actor `chef` in the daemon with one long-lived
  session that is rotated with a state summary when its context fills; a Chef quota line
  in the TUI; approvals gain `decided_by = chef` with a reason; R7.1's PolicyApprover
  routes through Chef; the report lists every Chef decision.

## D-047 — TUI controls follow Claude Code: an always-on input, board on `tab`
*2026-12-01 · R6.7f (supersedes D-043's key list)*

- **Context:** in a real terminal the maintainer could not type without pressing `i`
  first and asked for Claude Code's controls everywhere: `↑` recalls earlier inputs,
  `/` opens commands that arrows move through, `ctrl+c` twice leaves. D-043 had vim-like
  panes (letters as shortcuts, `q` quits) and only snapshot tests, so nobody had used it.
- **Options (navigation):** (a) arrows move the board when the input is empty, (b)
  `tab` on an empty input enters the board, letters return to the input, (c) modifier
  chords (`ctrl+arrows`, `alt+…`). **(approvals):** (d) keep `a` to open the box, (e)
  open it on its own like Claude Code's permission prompt.
- **Challenge:** (a) takes `↑` from history, which the maintainer named first. (c) is
  eaten by macOS terminals and Mission Control. (b) costs one key and leaves every
  printable key to the input. (d) needs a letter shortcut, which (b) gives up; (e) risks
  a keystroke landing in the box and approving — so it opens only on an empty, idle
  input and drops keys for its first 0.5 s, and its choices still need its own keys.
- **Decision:** (b) and (e) with that guard; `ctrl+o` replaces `d` for the debate view;
  history persists in `<home>/history`; a PTY test drives the real binary.
- **Consequences:** no single global key approves anything (§12.2 still holds); help,
  footer hints and the README key table change; Windows parity of the PTY test is part
  of R6.6.

## D-048 — Capability tokens on the daemon socket
*2026-12-01 · R7.0 (#45)*

- **Context:** the socket is owner-only, but agents run as the same user. Inside the
  sandbox they can still connect (Seatbelt allows network by default; Landlock does not
  govern connecting to pathname sockets) and, like any client, call
  `approval/decide` on their own request. The `ask_user` MCP server runs inside the
  sandbox and needs the socket, so denying it breaks questions. R7.1's unattended mode
  makes self-approval fatal.
- **Options:** (a) per-connection capability tokens: the user's token in an owner-only
  file agents may not read, a task-bound ask-only token for `ask_user`; (b) a Seatbelt
  rule denying the socket plus a second ask-only socket; (c) peer credentials
  (`SO_PEERCRED` / `LOCAL_PEERPID`) and process ancestry.
- **Challenge:** (b) is macOS-only and leaves Linux, Windows and unsandboxed agents
  open. (c) cannot tell an agent from the user: both are the same uid, and ancestry is
  racy and differs per OS. (a) is one mechanism everywhere; it rests on the token file
  staying out of agents' reach, which the sandboxes and the permission evaluator
  already enforce for OpenChef's private files.
- **Decision:** (a). A new secret at every daemon start (agents die with the daemon, so
  nothing outlives it); tokens are SHA-256(secret ‖ purpose) with the task in the ask
  token, compared in constant time; `initialize` requires one; an ask-only connection
  may call `approval/ask` for its own task and nothing else.
- **Consequences:** an agent that runs unsandboxed with `bypassPermissions` can still
  read the file — it can do anything the user can, and §9 documents that mode as such.
  Old clients cannot talk to a new daemon until restarted; the error says so.

## D-049 — Any folder: shadow tracking in place, system paths ask, folder switching
*2026-12-01 · R7.G*

- **Context:** the maintainer wants OpenChef for anything on the computer, not only git
  projects. Every task needs a repository today: worktrees isolate, commits record
  steps, reviews read the diff, `merge` brings work home. Claude Code itself works in
  any folder.
- **Options (non-git folders):** (a) refuse (today); (b) work in place untracked;
  (c) work in place, tracked by a private git directory whose work tree is the folder;
  (d) copy the folder to a scratch repository and copy results back.
  **(Permissions):** (e) keep "outside the workspace asks"; (f) free outside the
  sandbox except system paths, which ask; nothing asks inside the sandbox.
- **Challenge:** (a) is what the maintainer rejected. (b) loses diffs, reviews and undo.
  (d) doubles disk use and makes the user's folder stale while work runs. (c) keeps
  every engine path (commits, diffs, failover patches, reviews) through git without
  touching the folder; it fails only on huge trees, where it falls back to (b). For
  permissions the maintainer chose (f): a general assistant must reach other folders,
  but system files stay guarded; the sandbox already bounds what a sandboxed task can
  touch.
- **Decision:** (c) with a size guard to (b); (f) for folder tasks, (e) unchanged for
  git tasks; folder switching by `/cd` and by offering the project a request names.
- **Consequences:** tasks gain a workspace kind (migration); gitws learns shadow
  worktrees; control files move outside work trees; team mode stays git-only; `undo`
  appears for folder tasks; the R6.7f "not a git repository" refusal goes.
- **Amended (2026-12-01, review of #102, owner's decisions):**
  - A folder task works in the user's folder, so nothing is thrown away wholesale
    there: failover continues in place (no reset), a restore removes only what the task
    added and keeps the folder's own empty directories, and `undo` first keeps the
    folder as it was in a commit it names. Undo after a finished task refuses when the
    folder changed since (the user's work); after a cancelled or failed task it removes
    the agent's unfinished work.
  - Shadows are private to OpenChef and isolated from the user's git configuration
    (line endings, signing, excludes, hooks, filters). A folder holding a git
    repository, overlapping OpenChef's home, or overlapping an active folder task's
    folder is refused.
  - (f) is narrowed. Outside its folder a folder task also asks before touching files
    that run code or hold secrets: home dotfiles and dot-directories, any `.git/`,
    and on Windows `AppData` and the PowerShell profiles. A sandbox lifts only the
    questions about system and such paths; the user's ask rules, the mode's asks and
    commands no rule allows still ask. `--sandbox` is refused for a whole home or root
    folder, which the sandbox would leave writable.
- **Amended (2026-12-02, #105):**
  - The size guard stops at the first limit passed: git's list ends the count once it
    holds too many files, and the sizes are read on a blocking thread. Admission's
    count and baseline take the daemon's cancel token, which kills git at once. It is
    checked again before each step commit, each review round, the cycle check, a
    failover's patch and `undo`'s copy: a folder that grew past it parks the task
    (`needs attention`) instead of hashing the download.
  - Undo gives back file permissions as the baseline found them (mode bits on Unix,
    the read-only attribute on Windows), recorded beside the shadow. Owners,
    timestamps, ACLs, alternate data streams and hard links are not restored; `undo`
    and `status` say so, and name what the shadow never tracks (ignored files and the
    default excludes).
  - Every `.gitignore` is tracked, even one its own rules hide, so a change to the
    ignore rules is a reviewed change, starts the reviewer's diff with a note, and is
    undone (with the files it hid). Shadows started before this keep the old rule.

## D-050 — Keep-awake: which tasks hold it, how it is counted, how helpers die
*2026-12-02 · R7.3 (#110)*

- **Context:** §21.1 keeps the machine awake "while the task is active", the card counts
  unattended tasks up and down on status changes, and the Linux helper is
  `systemd-inhibit … sleep infinity`. Three details are open: which statuses count, how
  the count stays right when events are coalesced, and how the helper's own child dies
  with the daemon.
- **Options:** statuses: (a) only the engine-driven ones (planning, running,
  reviewing); (b) those plus `waiting_quota`. Counting: (c) a counter moved by each
  event; (d) recount from the store on each status event. Linux child: (e)
  `sleep infinity`; (f) `cat` on the helper's stdin pipe.
- **Challenge:** (a) lets a laptop sleep through a quota reset at night, so an
  unattended task never resumes until someone wakes it, which is the case §21.1 exists
  for. (c) drifts if a status event is dropped (the sink may not block) or repeated.
  (e) leaves `sleep` running when the daemon is killed: the parent-death signal reaches
  only `systemd-inhibit`.
- **Decision:** (b): an unattended task in planning, running, reviewing or
  waiting_quota needs the machine; awaiting_approval and needs_attention wait for the
  user. (d): one actor owns the hold and recounts from the store; a status event that
  finds the queue full is dropped, since the recount already queued reads the store
  after its change. (f): `cat` exits on EOF when the daemon closes the pipe or dies.
  A missing helper is logged once per busy period and the task runs anyway.
- **Consequences:** a long `waiting_quota` (a weekly limit) keeps an unattended
  machine awake until the reset; `doctor` says what still sleeps it (lid, sleep
  button).

## D-051 — Windows sandbox: AppContainer with one capability per path, in the Job Object
*2026-12-02 · R4.7 (#112) · implements D-028, D-036 on Windows*

- **Context:** `--sandbox` was refused on Windows. The §21.3 intent is the same as on
  macOS and Linux: writes only in the worktree, the session's temp dir, caches and the
  agent CLI's state; no reads of private files under the home directory; every child
  confined too. S3 Part D measured the candidates on a real machine.
- **Options:** (a) a restricted token; (b) a Low integrity token; (c) an AppContainer
  with ACEs for the container SID; (d) an AppContainer with a capability SID per policy
  path and ACEs for those capabilities.
- **Challenge:** (a) leaves Users-writable locations open and breaks schannel TLS, so
  Codex cannot reach its API. (b) stops writes but not reads. (c) enforced the whole
  policy and kept TLS, git and the logins of Claude and Codex, but every ACE for the one
  container SID opens that path to every sandboxed process, so a kept ACE on one task's
  worktree would open it to the next task. (d) keeps (c)'s enforcement, and a process
  holds only the capabilities of its own policy's paths, so a kept ACE opens nothing to
  anyone else. ACEs must be kept: propagating one through a large tree takes seconds to
  minutes (S3 D.12 item 6).
- **Decision:** (d). `wrap` turns the spec into `openchef __sandbox --policy <json> --
  CMD…` as on Linux; the helper runs in the task's Job Object, grants the policy's
  existing paths (inheritable modify for writable, read/execute for readable; skipped
  when the ACE is there; a named mutex serializes grants), and starts the command in
  the AppContainer `openchef.sandbox` with its capabilities plus `internetClient` and
  `privateNetworkClientServer`, the standard handles and the spec's environment, then
  exits with its code. The helper quotes the command line with `std`'s rules and looks
  the program up itself, and starts it in the long form of its working directory (a
  confined process cannot expand a short name such as `RUNNER~1`: that lists directories
  closed to it, and `cmd.exe` then fails every `nul` redirection and child). Fail
  closed: a writable mounted volume without ACLs, a home or
  private path that grants `ALL APPLICATION PACKAGES` read, a grant containing a private
  path, a `.bat`/`.cmd` program (also with trailing dots or spaces, which Win32 drops),
  a grant that is or sits below a junction or symbolic link inside a writable path (a
  confined process can turn an empty directory it may write into a junction, and the
  next canonicalization would grant its target; checked by `wrap` and again by the
  helper), and agy sessions (login in Credential Manager). Codex
  gets `CODEX_HOME` and `HOME`, and its `auth.json` an ACE of its own.
- **Consequences:** ACEs stay on disk until `release(policy)` removes them; each opens
  its path only to a process whose policy names it. The container's profile is created
  on first use (`CreateProcessW` needs it); its directory
  (`%LOCALAPPDATA%\Packages\openchef.sandbox`) is writable by every sandboxed process,
  the one write outside the policy, shared between tasks. Not handled, as the card
  lists: the network
  (open in v1; loopback servers of other processes are unreachable), volumes mounted
  after a process started, toolchains outside the home whose ACL lacks
  `ALL APPLICATION PACKAGES` (an administrator grants them once), MSVC, Git Bash and
  PowerShell's start directory (follow-up issues).
- **Volume roots and the null device** *(2026-12-06, maintainer decision on #117:
  option C, A as the fallback; no admin rights, no change to system ACLs)*:
  - *The problem.* Before `cmd.exe` starts a program it calls
    `GetVolumeInformationW` on the root of the program's volume (`IsDriveLocked`). The
    root of `C:\` grants `AppContainer`s nothing, so every confined `cmd` failed to start
    children with "Access is denied", on Windows 11 and on the Windows Server 2025
    runners. The Server image's `\Device\Null` also grants `AppContainer`s nothing (the
    client's grants `ALL APPLICATION PACKAGES`), so every `> nul` fails there.
  - *The capability.* Windows 11 24H2 puts one ACE on `C:\`:
    `(A;;0x1000a1;;;S-1-15-3-65536-1888954469-…-700089176)`, list directory, traverse,
    read attributes and synchronize, on the root itself only (no inheritance flags).
    `DeriveCapabilitySidsFromName("isolatedWin32-volumeRootMinimal")` gives exactly this
    SID. It is a Win32 app isolation ("AppSilo") capability, documented by Microsoft as
    minimal access to the volume root for isolated apps that cannot prompt
    (`SE_APP_SILO_VOLUME_ROOT_MINIMAL_CAPABILITY` in the SDK).
  - *What else it opens.* A read-only scan (`Get-Acl`) found the SID on nothing but
    `C:\`: not on the other volume roots, the top two levels of `C:\`, `C:\Windows`,
    `System32`, `ProgramData`, `Program Files`, `Users`, the user profile and
    `AppData`, the main registry roots (`HKLM\SOFTWARE`, `HKLM\SYSTEM` and their
    `Microsoft`, `Control`, `Services`, `Classes`, `Policies` keys, `HKCU`), or any
    service's security descriptor. What it adds is the list of names at the top of
    `C:\` and the root's attributes; no file there becomes readable.
  - *The AppSilo marker.* The kernel refuses an `isolatedWin32-` capability in an
    ordinary `AppContainer` token (`NtCreateLowBoxToken` returns
    `STATUS_INVALID_PARAMETER`) unless the token also holds the AppSilo capability
    `S-1-15-3-65536` (`SECURITY_CAPABILITY_APP_SILO_RID`), which makes it an AppSilo
    token (`TokenIsAppSilo`). The same scan found no ACE for `S-1-15-3-65536` itself.
    The sandbox does not take `isolatedWin32-promptForAccess`, so a denial never turns
    into a consent prompt; the enforcement tests (`confine_windows`) pass unchanged with
    the AppSilo token.
  - *Decision.* Every confined process, and `check`'s test process, holds
    `S-1-15-3-65536` and `isolatedWin32-volumeRootMinimal`, derived at run time.
    Fallback A for what this does not cover: `check` and `wrap` refuse, naming the
    reason, when `\\.\NUL` does not grant `ALL APPLICATION PACKAGES` (Windows Server)
    or when the root of System32's volume or of a policy path's volume grants neither
    `ALL APPLICATION PACKAGES` nor the capability (older Windows, a second NTFS volume:
    `cmd` could not start programs stored there). A sandboxed task is refused there,
    never run unconfined. On CI's Server runners `check` therefore refuses; the
    enforcement tests still run through the helper directly.

## D-052 — Approving a deferred request: a deferred turn on a stopped task
*2026-12-02 · R7.2*

- **Context:** D-044 defers critical requests while the user is away; §21.2 says
  approving one later resumes the step's session and re-verifies. The task has stopped
  by then (`done`, `needs_attention`, `failed`), and those statuses do not lead back to
  `running` in the task state machine.
- **Options:** (a) start a new task for the deferred part; (b) reopen the original
  task for one **deferred turn** and return it to where it was; (c) let the user run
  the command by hand.
- **Challenge:** (a) loses the session that asked and puts the commit on another
  branch. (c) skips verification and the commit trailer. (b) keeps the conversation,
  the worktree and the branch; its cost is a way out of the final statuses, which
  must stay narrow.
- **Decision:** (b).
  - `approve_deferred` (store) is the one way out of a final status: the request is
    `allowed` by `user`, the task's status and reason are kept on the request
    (`resume_from`, `resume_reason`, `resume = queued`) and the task moves to
    `running`. One deferred turn per task; approving while the task is active is
    refused ("approve after the task stops").
  - The engine runs a task's queued deferred turn instead of its steps: an implementer
    attempt on the asking step (allowed although that step has ended), the asking
    session resumed (else a fresh one with the step prompt), the approved request
    allowed by an exact-match session rule (kind, tool, whole summary; evaluator deny
    rules still decide first), then the step's verification. Success commits with
    `Deferred-Approval: <id>` and `end_resume` returns the task to its status and
    reason (done still needs every step verified). Failure parks the task in
    `needs_attention` with the output and the turn still queued, so `openchef retry`
    runs it again. Quota and failover apply as on any step.
  - `openchef cancel` during a deferred turn only stops that turn: the task returns to
    its previous status and the request stays approved.
- **Consequences:** migration 0011 adds the resume columns to `approvals`; events
  `deferred_resumed` and `deferred_finished`; `SpecFor` takes the granted request.

## D-053 — Projects: the task history is the memory, the disk is searched, the daemon matches
*2026-12-03 · R7.P · maintainer decision*

- **Context:** the maintainer wants OpenChef opened anywhere (the home folder too) to
  work on a project the user names, as Claude Code does, with a memory of projects.
  R7.G offered a folder only when a word equalled a folder name under `[workspace]
  roots`, in the TUI only: `openchef'e devam`, `sahabookta` or `yurdum yanımda` found
  nothing, and nothing was remembered.
- **Options:** memory: (a) a `projects` table with aliases; (b) the folders tasks ran
  in. Matching: (c) in each client; (d) in the daemon. Disk: (e) roots one level deep;
  (f) two levels for project folders.
- **Challenge:** (a) adds a table, a migration and forget/alias commands for what the
  task history already records; aliases are rarely needed once matching folds suffixes
  and several-word names. (c) duplicates the matcher between TUI and CLI and cannot
  see the memory, which lives in the daemon's store. (e) misses `~/Documents/Okul/x`.
- **Decision:** (b), (d), (f). `project/find` ranks paths named in the text, then
  remembered and found folders by how strongly the text names them; an outright match
  hides weak ones; the user's own folder is never offered; inside a project only a
  name spelled out or a path counts. More default roots.
- **Consequences:** the TUI asks the daemon before starting a request (no answer runs
  it where the user is); `openchef projects`; `run`/`pipeline` ask on a terminal and
  take `--here`. A user-defined alias, if wanted later, becomes a small table then.

## D-054 — Releases: the first ships as v0.1; an optional Docker backend in v0.2
*2026-12-03 · maintainer decision*

- **Context:** the maintainer asked for VM-level isolation so that strict rules are not
  needed while agents work unattended. G5 requires no external runtime, and §22 plans a
  built-in `--vm` after the first release.
- **Options:** (a) a built-in VM manager now (three hypervisors, images, signing);
  (b) an optional Docker backend: when the user has Docker connected, isolation uses
  it; without it, the OS sandbox (§21.3) as today; (c) nothing until `--vm`.
- **Challenge:** (a) delays the first release by a product of its own. (b) needs
  Docker, but only for those who choose it, so G5 holds: OpenChef still runs with
  nothing installed. Docker also covers egress control and credential mediation more
  easily than the OS sandbox, which leaves the network open. (c) leaves overnight work
  with the rules alone.
- **Decision:** the first release (R8, "v1" in this repository's documents) ships as
  **v0.1** with the OS sandbox and today's rules. **v0.2** adds (b): a Docker backend
  picked automatically for sandboxed tasks when Docker is available and connected, with
  the README explaining how to install and connect it. The built-in `--vm` stays in §22.
- **Consequences:** §22 lists the Docker backend first; R8's README gets an isolation
  section; no Docker work before v0.1 ships.

## D-055 — Full responsibility: an opt-in switch that stops deferring critical requests
*2026-12-03 · maintainer decision*

- **Context:** some users run OpenChef on a server or a throwaway machine overnight and
  want no deferrals at all. The maintainer asked for a setting that turns the risk
  rules off, a little hidden, with the responsibility stated as the user's.
- **Options:** (a) a CLI flag per task; (b) a config switch in `[unattended]`; (c) a
  switch that also lifts deny rules and OpenChef's protections.
- **Challenge:** (a) is easy to pass by accident and copy from examples. (c) lets an
  agent rewrite OpenChef's own state or the user's `.git`, which breaks the approval
  path itself; deny rules are the user's explicit wish, not OpenChef's caution.
- **Decision:** (b) `i_take_full_responsibility = true`: an unattended task's critical
  requests are allowed and recorded "allowed because the user took full
  responsibility". Deny rules, invariants, paths they refuse, the user's ask rules
  and mode changes still defer. Classification is unchanged, so Chef routing and the
  report still see what was critical. Not in `init`'s template or `--help`; `critical`
  rules beside it are a configuration error; the daemon log and `doctor` warn.
- **Consequences:** the README's unattended section (R8) documents it with the
  responsibility notice.

## D-056 — Approvals answer like Claude Code: read-only commands pass, "don't ask again"
*2026-12-03 · maintainer request*

- **Context:** a real run asked the maintainer about every `ls`, `cat` and `rg` Codex
  ran, the box took only `1` allow and `2` deny, and nothing could be remembered. The
  maintainer asked for Claude Code's behaviour exactly: people should not have to
  unlearn their habits.
- **Options:** read-only commands: (a) keep asking and leave it to Chef; (b) allow
  them in the evaluator when every file they name may be read. Remembering: (c) per
  session in memory; (d) as allow rules in the settings files Claude Code would write.
  Who picks the rules: (e) the client; (f) the daemon, when it asks.
- **Challenge:** (a) costs a Chef turn per `ls` and still shows the user requests
  Claude Code never shows. (c) is lost on restart and invisible to the user. (e) would
  let any client with the user's token allow anything by naming a rule.
- **Decision:** (b), with a closed list of programs and the risk tables' argument
  specs, so an option that writes or runs another program falls back to asking; a
  line that only reads is a read, in `plan` mode too. (d): "this project" writes the
  project's `settings.local.toml` (kept out of `git status`), "never ask again"
  writes every tool into the user's settings, and `init` offers that choice. (f): the
  rules travel with the request in its `options`; `approval/decide` takes only
  `remember: project|everything`. Esc on a permission request is "No", as in Claude
  Code; typing a letter still steps the box aside (D-047). A bare `Bash` rule allows
  run-time commands too, as in Claude Code.
- **Consequences:** sessions reload the settings before asking, so an answer applies
  at once. `cat .env` with a `Read(./.env)` deny rule is now refused outright rather
  than asked. Rewriting a settings file keeps the user's comments (`toml_edit`, already
  in the dependency tree).

## D-057 — Chef decides out of sight; acceptEdits is the default mode
*2026-12-03 · maintainer request*

- **Context:** the maintainer saw requests Chef was deciding counted as "waiting" and
  marked on the agent, and expected their lead to settle routine requests without
  them. File edits asked in `manual`, the old default, although every task edits a
  worktree or a shadow-tracked folder.
- **Options:** (a) show Chef's requests as the user's; (b) keep them out of the
  user's counts and marks until Chef hands them over, with a quiet "Chef deciding N".
  Default mode: (c) `manual`, Claude Code's default; (d) `acceptEdits`.
- **Challenge:** (a) invites the user to answer what Chef was about to settle, which
  is what happened. (d) departs from Claude Code's default; but Claude Code edits the
  user's working tree, OpenChef edits a copy the user merges (`openchef merge`) or
  undoes (`openchef undo`).
- **Decision:** (b): Chef's requests open no box, send no notification and count
  nowhere until handed over; `/approvals` still lists them so the user can overrule.
  Chef's decisions are in the task's events only. (d): with no `defaultMode` set a
  task runs in `acceptEdits`; `manual` stays one `shift+tab` away and can be set in
  any settings file.
- **Consequences:** a fresh install asks only about commands that are neither
  read-only (D-056) nor allowed, and Chef answers the routine ones of those.

## D-058 — Windows terminals: console glyphs, pastes as bursts, no TUI without a console
*2026-12-03 · R6.6 (#120) · amends D-045, D-047 for Windows*

- **Context:** the R6.7 TUI was built and tested on unix terminals. On Windows,
  crossterm reports `AltGr` as `ctrl+alt` and a release for every key, cannot mark a
  paste, sizes a resize by the console buffer, and conhost's Consolas lacks many of
  R6.7's state glyphs. Under Git Bash's mintty the TUI reads a hidden console and never
  gets a key. Details and file references: `docs/plan/tasks/R6.6-windows-terminal.md`.
- **Options:** glyphs: (a) one Unicode set everywhere; (b) a second set from code points
  Consolas has, chosen by `[tui] glyphs`. Pastes: (c) leave them as keys; (d) treat
  a burst of keys already waiting together as a paste. mintty: (e) run anyway; (f)
  refuse with what to run instead.
- **Challenge:** (a) draws boxes in conhost, where states then differ by colour only.
  (c) submits a task for every pasted line. A burst rule could take fast typing for a
  paste: a person sends one key per read, and the rule needs at least 8 characters, a
  character after an `enter`, or a burst right after a paste. (e) looks alive and
  ignores every key.
- **Decision:** (b), (d), (f). `Glyphs { Unicode, Console }` swaps each glyph Consolas
  lacks after the screen is drawn; `auto` is Unicode on unix, in Windows Terminal
  (`WT_SESSION`) and VS Code, and the console set elsewhere on Windows. Windows pastes
  become one `Msg::Paste`; unix asks for bracketed paste. A console writes a paste
  line by line (a pasted LF arrives as `ctrl+enter`), so a burst of characters ending a
  line waits 30 ms for the rest before it is judged. It also writes a key that needs
  `Shift` or `AltGr` as a piece of its own, so on Windows a burst takes every key that
  follows within 10 ms (#315). A paste is one line in the
  input or a question's answer and never submits or picks a choice. Keys pass one
  normaliser (releases dropped, Alt codes kept, `AltGr` characters typed). On Windows
  every `ctrl+alt` character is typed, letters too: conhost pastes a Turkish `i` as
  `ctrl+alt+i`. A lone release of a letter or digit is the console's own shortcut
  (`ctrl+v`), not an Alt code. conhost in raw mode passes `ctrl+v` on as a key; the
  TUI then pastes the clipboard's text itself. A standard
  input that is not a console is refused before raw mode; a console without VT draws
  without colours and with the console glyphs and says so. `ctrl+break` and closing the
  window end the session like `/quit`. Every `ctrl` key has a slash command.
- **Consequences:** multi-line input stays out of scope (pasted newlines become
  spaces). The Windows real-terminal test runs the binary on a pseudo console
  (`crates/openchef-cli/tests/conpty.rs`). A glyph that overlaps its neighbour in a
  Windows terminal is replaced in both sets.

## D-059 — The office's conversations: stored per project, one message stream, the user first
*2026-12-03 · lead decision (R7.O1; design in `docs/plan/2026-12-03-chef-office-design.md`)*

- **Context:** R7.O makes the TUI's input a conversation with Chef. The daemon must keep
  conversations per project folder (Claude Code's `/resume`, `--continue`), stream new
  messages to viewers and make a user message Chef's first concern.
- **Options:** (a) messages as task events in `events.jsonl`; (b) `conversations` and
  `messages` tables, a `chat/watch` that returns the history then streams; (c) a
  daemon-wide notification every connection receives.
- **Challenge:** (a) a conversation outlives and spans tasks; it has no task to hang
  on. (c) sends every project's chat to every client and leaves the replay/live gap
  to the client.
- **Decision:** (b). A conversation's folder is the project as tasks record it (a
  repository's root, else the folder resolved), so a message from `src/` lands in the
  repository's conversation. `chat/watch` subscribes before it reads, then forwards
  only messages newer than the last one it returned: no gap, no duplicate. One
  notification, `chat/message`, carries both sides; `role` (`user` or `chef`) tells
  them apart instead of two event kinds. `chat/list` orders by the last message's id,
  not its time, since two messages can share a clock tick. The user's message is
  stored first, then handed to Chef; Chef's next turn starts with every message said
  since its last turn, before the digest, and no heartbeat starts while one waits. A
  turn under way is not interrupted: Chef answers right after it.
- **Consequences:** Chef answers with `say` from R7.O2, which records through
  `Service::chef_said` and the same stream. The TUI (R7.O4) and `openchef chat`
  (R7.O6) build on `chat/*`.

## D-060 — Chef's office tools, part one: say, start_task, task_status
*2026-12-04 · lead decision (R7.O2)*

- **Context:** with conversations in (D-059), Chef must answer the user, start work and
  read it back. The card splits consent (approve_plan, merge_task) from these.
- **Options:** (a) Chef answers in its turn's text and the daemon copies it into the
  chat; (b) an explicit `say` tool with the conversation and the task it is about.
- **Challenge:** (a) mixes Chef's digest notes with what the user should read, and a
  turn that handles two conversations cannot say which answer goes where.
- **Decision:** (b). `say(conversation, text, about?)` records a `chef` message
  (at most 8 000 characters) through the same stream the TUI watches; `about` must name
  an existing task and becomes a `chef_action` on it, which is how R7.O2's consent check
  will find a plan's presentation. `start_task(conversation, prompt, kind, agent?,
  importance?, mode?)` starts a run or a pipeline (never pre-approved) in the
  conversation's project; the service and the router check it as they check the user's
  and their refusal goes back to Chef as text. `task_status(task)` returns the digest
  view plus steps, attempts and findings, never diffs. `[chef] auto_start = false` and
  `merge = "auto"` are added now (read by the consent tools). One `Chat` handle owns
  the live stream, shared by `chat/*` and Chef.
- **Consequences:** changed files with line counts in `task_status` arrive with
  `merge_task` (both need the task branch's numstat). Chef's role prompt now starts
  from the office: it talks to the user only through `say`.

## D-061 — Consent is a recorded user message, not Chef's reading of the mood
*2026-12-04 · lead decision (R7.O2)*

- **Context:** Chef approves plans and merges work for the user (R7.O). The design asks
  that consent be recorded, never inferred from wording alone.
- **Options:** (a) Chef decides from the conversation and only reports; (b) Chef names
  the user message that agreed and the daemon checks it; (c) an explicit button or
  command for every approval.
- **Challenge:** (a) cannot be audited: a misread "looks fine, but…" approves a plan.
  (c) brings back the per-step approvals the office removes.
- **Decision:** (b). A task's presentation is Chef's latest message `about` it
  (`say(…, about: task)`). `approve_plan(task, consent)` and, with `merge = "ask"`,
  `merge_task(task, consent)` accept only a `user` message in that presentation's
  conversation that is newer than it; anything else is refused with the reason.
  `auto_start = true` lifts it for plans, `merge = "auto"` (default) for merging. The
  user's words are quoted in the `chef_action` on the task, so the report and
  `status` show which words Chef took as a yes. `merge_task` also refuses a task with
  open blocker or major findings; a merge conflict starts a run task that resolves it
  in the same repository. `task_status` now lists changed files with line counts
  (`git diff --numstat`, never content).
- **Consequences:** Chef cannot approve work nobody saw: an unpresented task has no
  consent to name. The TUI (R7.O4) can mark the quoted message.

## D-062 — Chef never switches off: a successor takes over, or Chef waits and says when
*2026-12-04 · lead decision (R7.O3; maintainer: "Chef can never be off")*

- **Context:** in the office the user talks only to Chef, so Chef being off or stuck
  leaves the user talking to nobody. D-046 let the user turn Chef off and fell back to
  "requests go to the user" when it could not work.
- **Decision:** `/chef on|off`, `openchef chef on|off`, `chef/set` and `[chef] enabled`
  are removed; an old config naming `enabled` gets a clear error. Before each turn Chef
  leaves its agent when the last turn failed or its pool ran out. The successor is the
  nominated agent when it qualifies, else the standard-tier-or-better agent with the
  most quota, never one of the leaving pool (`QuotaRouter::chef_successor`); the old
  session writes its summary when it can, else the last note carries on. The
  conversations the user spoke in lately get one line: "<agent> (<model>) took over as
  Chef: <why>." With nobody else and its own pool still open, a failed session is
  opened again on the same agent. With every pool empty, Chef waits for the first
  reset (or a recheck), says once when it continues, and answers then.
- **Bugs found on the way:** messages were lost when no agent could be Chef (`begin`
  took them and returned) or when a turn failed; they now wait for the next turn. A
  session failing at once was retried in a tight loop; failed turns now pause 2 s,
  4 s, … up to 60 s.
- **Consequences:** requests routed to Chef still go to the user while Chef waits
  (`release`), so nothing blocks. Economy steps 3–4 and `chef_returned` follow in
  R7.O3b.

## D-063 — Chef's economy ladder, steps 3 and 4, and coming back home
*2026-12-04 · lead decision (R7.O3b; #107 C1b) · amended by D-149*

- **Context:** R7.C1b gave the ladder two steps (slow heartbeat, triggers only). Chef
  should also spend less per turn before its pool runs out, and return to its own model
  when the pool recovers.
- **Decision:** on Chef's pool: yellow → slow heartbeat; red → triggers only; at the
  reserve → triggers only and one effort level lower (`Effort::lowered`); below half
  the reserve → the strongest admitted agent of a lower tier on the same pool, at that
  effort (`QuotaRouter::chef_cheaper`), or the lower effort when there is none; empty →
  the successor (D-062). Chef's wanted agent is its home agent on the current step, so
  a red pool no longer undoes a lower effort at the next recheck; a model or effort
  change is a session move with a summary. When Chef moves back to its home agent
  after a successor or a ladder step, recent conversations hear "<agent> is back as
  Chef."
- **Default reserve 0.20** (maintainer, 2026-12-04; was 0.15): workers leave Chef's
  pool at 80 % used; Chef lowers its effort there and takes a cheaper model at 90 %.
  With this reserve the red step (85 %) falls inside the reserve, so the ladder reads
  normal → slow heartbeat (60 %) → lower effort (80 %) → cheaper model (90 %) →
  successor (99 %).
- **The stakes in Chef's role prompt:** a fixed quota budget, all work stops when it is
  spent, so give each task to the cheapest agent that does it well and keep every CLI
  busy. Stated as a concrete cost, not a threat: threats make a model timid (it avoids
  starting work or routes everything to the cheapest model), which costs quality.
- **Consequences:** the unattended report does not list Chef's moves yet (follow-up).

## D-064 — `max_concurrent` is enforced: a full pool takes no more workers
*2026-12-04 · lead decision (R7.O5)*

- **Context:** `[pools.*] max_concurrent` was parsed but never enforced: any number of
  sessions could run on one subscription at once. The office promises the user's
  per-CLI limits ("3 claude, 5 agy, 2 codex").
- **Options:** (a) a per-pool semaphore that a step waits on; (b) the router refuses a
  full pool, so a step goes to another pool or parks and routes again.
- **Challenge:** (a) waits on one pool while another has room and adds a lock across
  `.await`; routing already knows the alternatives.
- **Decision:** (b). The daemon's router counts running attempts per pool from
  `attempt_started` / `attempt_ended` events (`CapacityTap`), plus Chef's session on
  its pool. A worker candidate at `busy ≥ max_concurrent` is refused ("<pool> is full
  (n/m sessions)") with a retry in 30 s, so with every pool full the step parks as
  `waiting_quota` and routes again. Chef itself is never refused for capacity (D-062).
  Chef's digest shows `sessions: n/m` per pool. Shortcut: two steps routed in the same
  instant may both take the last slot (counts follow attempt events); a per-pool lease
  would close it.
- **Consequences:** with the default `max_concurrent = 2`, Chef's pool runs Chef and
  one worker; `init` will suggest more by plan tier (R7.O5b).

## D-065 — Workers leave Chef's pool gradually (`spare_below`)
*2026-12-04 · lead decision (R7.O5)*

- **Context:** the reserve (D-063) closes Chef's pool to workers at a fixed point, so
  until then workers use it as freely as any other pool and then hit a wall.
- **Decision:** `[chef] spare_below = 0.40`. On Chef's pool, below that share left, a
  worker candidate's headroom is multiplied by `(free − reserve) / (spare_below −
  reserve)`: 1 at 40 %, 0.5 at 30 %, 0 at the reserve (20 %), where the reserve closes
  it as before. It changes the `auto` strategy's score (the default); `ordered` and
  `weighted` keep their order and only the reserve applies. Chef's digest shows the
  factor (`spared_for_you`). `spare_below` must not be below `reserve`.
- **Consequences:** with other CLIs configured, workers drift to them before Chef's
  pool runs low; with Chef's CLI alone nothing changes until the reserve.

## D-066 — Sandbox defaults: a hint, not a refusal; no separate path for writes outside
*2026-12-03 · R7.5 (#119)*

- **Context:** §21.3 makes the sandbox "recommended by `openchef init`; required for
  unattended `bypassPermissions`" and says writes outside the worktree are routine
  denials inside it, not deferrals. Three details are open: how `pipeline
  --unattended` without `--sandbox` recommends it, how init writes `[unattended]`, and
  which requests count as such writes.
- **Options:** recommendation: (a) refuse; (b) a line on stdout; (c) a line on stderr.
  Init: (d) leave `[unattended]` out; (e) write it empty with commented examples.
  Writes: (f) the existing rules only: the workspace invariant refuses a file tool's
  write outside the workspace for every task, and a command is judged by its risk
  class; (g) in a sandboxed unattended task, also refuse any command whose known
  written paths (redirections, known arguments) leave the workspace, before its class.
- **Challenge:** (a) is what the architecture rejects: the sandbox is optional (G5) and
  unavailable on some kernels. (b) breaks `--json` and scripts that read the task id
  from the first line. (d) leaves users to find the syntax. (g) was built first, but
  once the workspace invariant landed it only adds commands with a known outside
  write: a second classifier path (~200 lines) for a request that, deferred, costs
  one queue entry the user can deny in the morning, and that the OS sandbox blocks
  anyway if approved.
- **Decision:** (c), (e), (f). File tools outside the workspace are denied by
  `invariant: workspace`; such a command stays critical and is deferred.
- **Consequences:** no sandbox-specific approver path. Revisit (g) if overnight reports
  show the deferred queue filling with sandbox-blocked writes. The overnight e2e runs
  inside the real sandbox on macOS, Linux (when Landlock is enforced) and Windows, with
  a test helper bin in the daemon crate; its critical step is a network command
  (`git push` is refused by the git invariant).

## D-067 — Normal and sandbox mode: switched through `/sandbox` only, with a confirmation
*2026-12-06 · maintainer decision (#237)*

- **Context:** only the CLI flag `--sandbox` put a task in the OS sandbox; the TUI had
  no way to, and Chef's tasks never were. Switching changes where agents may write, what
  they may read and who decides their requests, all at once.
- **Decision:** one mode for new tasks, `[sandbox] default` in `config.toml`, **normal**
  (off) unless set. The TUI changes it only through `/sandbox`: a box that compares the
  two modes and asks `1. Yes, switch` / `2. No, keep` with **No** first (`esc` is No,
  keys typed just before it opened are dropped). There is **no key binding**, and
  `/settings` shows the mode read-only. The mode applies to **new tasks only**; running
  tasks finish in the mode they started in. Where the sandbox does not work (`sandbox/
  check`), the box says why and offers only `esc`. Every task the TUI starts and every
  task Chef starts (`start_task` reads the file at each call) takes the mode;
  `run`/`pipeline` take it too, with `--sandbox` / `--no-sandbox` to override.
- **Consequences:** the status line always shows the mode. A sandboxed task on a
  machine that cannot sandbox is still refused, never run on the host (§21.3).

## D-068 — Overruling Chef: the user's decision wins while Chef decides; on the host, a short hold
*2026-12-06 · maintainer decision (#107, item 5)*

- **Context:** R7.C3 lets the user overrule "a pending or a just-made decision" of Chef
  while the call has not run. Chef settles requests in a moment, so a just-made "allow"
  has usually run before anyone sees it, and the request box skipped the requests Chef
  was still deciding. What overruling means depends on the task's mode (D-067).
- **Decision:** **sandboxed task:** the request box and `/approvals` also show the
  requests Chef is still deciding, labelled "Chef is deciding". The user may decide one
  first and their decision wins; Chef's later decision finds it settled, is not refused
  and is recorded as `chef_action: … superseded by the user`. A decision Chef has made
  is final. **Normal (host) task:** when Chef **allows** a request and a TUI shows the
  task's folder, the request stays pending for `[chef] overrule_window` seconds
  (default **2**, `0` turns it off). The TUI shows a timed box, `Chef allowed: <request>
  — <Chef's reason>` with `1. Let it run (Ns)` / `2. Stop`. When the time runs out, or on
  `1`, the request runs as Chef decided; on `2` it is denied with the reason "the user
  overruled Chef", Chef's action is recorded as overruled, and Chef's next digest says
  so (the overrule itself starts no turn). Nothing is held when Chef denies (the safe
  side), when no TUI shows the folder, or for an unattended task.
- **"A TUI shows the folder":** a connection holds `approval/watch {dir}` for that
  project (the repository or folder of `dir`, as a task's `repo_root`); the daemon
  counts these watches per connection and drops one when its connection closes. It is
  never guessed from polling. A CLI that follows a task's events has no box to stop
  anything with, so its `task/watch` does not count.
- **Consequences:** a held request is pending in the store, with `held_until` and Chef's
  reason in `answer` on `approval/list`, and only in the running daemon: a daemon that
  stops during the hold leaves it pending, and the next start expires it as any other.
  Chef cannot decide a held request again. `/settings` may later edit the window.

## D-069 — Chef's `reassign` takes an agent or a runtime
*2026-12-06 · maintainer decision (#107 item 6)*

- **Context:** card R7.C2 named `reassign(step, runtime, reason)`, while the tool took
  `agent` only. An exact agent fixes model, effort and pool; a runtime leaves the choice
  to the router, which knows quota and capacity better than Chef's last digest.
- **Decision:** `reassign` takes `task`, `attempt`, `reason` and **exactly one** of
  `agent` (a configured agent) or `runtime` (`claude` | `codex` | `agy`). With `runtime`
  the router picks the best agent of that runtime for the step, under the same pin,
  reserve and capacity rules as any routing; when none fits, the tool is refused with
  the router's reason. Neither or both is refused with a clear message.
- **Consequences:** the router gains `route_runtime`; the recorded `chef_action` names
  the agent the router chose.

## D-070 — `chat/send` carries the user's choices; Chef's `start_task` uses them
*2026-12-07 · maintainer decision (#147)*

- **Context:** plain text in the TUI goes to Chef (#241), so `/mode`, `ctrl+t`,
  `/agent`, `/importance` and `/permissions` reached only `/run`. Work Chef started from
  a message ignored them.
- **Decision:** `chat/send` takes the same optional fields as `/run` on its object
  (`agent`, `mode`, `importance`, `permissionMode`; `ChatChoices` beside
  `ChatSendParams`), checked against their vocabularies before the message is recorded.
  The daemon keeps the **latest** choices per conversation in memory; a message with
  none forgets them. Chef's `start_task` in that conversation applies them over its own
  arguments: the agent pin, importance and permission mode for any task, the workspace
  mode for pipelines only (as `/mode`; a run is never team). Chef sees them above the
  message in its prompt and picks an agent only when the user pinned none.
- **Consequences:** kept per conversation, not per message: a later `start_task`
  answering an older message uses the user's current choices, which is what they see
  in the TUI. Not stored: after a daemon restart Chef no longer holds the pending
  message either, and the next message brings the choices again. Old clients send none
  and keep today's behaviour.

## D-071 — `config/reload`: `/settings` values apply without a restart
*2026-12-07 · maintainer decision (#148)*

- **Context:** `/settings` writes `config.toml` through `config/set`, but the daemon read
  the file only when it started, so a saved pool limit or Chef policy waited for
  `openchef daemon stop`.
- **Decision:** `config/reload` re-reads and validates the file; an invalid file changes
  nothing and returns the error. The values that apply live are every pool's
  `max_concurrent`, `[chef]` (`reserve`, `spare_below`, `auto_start`, `merge`,
  `heartbeat`, `stall_after`), `[models]` (replacing the `/model` pins only when the
  file's tables changed) and `[sandbox] default` (already read at each task start,
  D-067). The router swaps the configuration it reads, a pointer behind a leaf lock
  like its pins (D-030); Chef's actor takes its new `[chef]` values as a command, and
  Chef's tools ask it for `auto_start` and `merge`. The answer lists the dotted keys
  that took effect (`live`) and those that differ from the file but need a restart
  (`restart`): pools, agents, routing, quota probes and budgets, `decide_within`,
  workspace roots and the rest.
- **Consequences:** running tasks keep going and keep their slots; new limits apply to
  the next routing decision. The quota monitor's probes and budgets stay restart-only
  until a user needs them live.

## D-072 — PowerShell scripts are split like `sh -c`; other Windows shell calls run at run time
*2026-12-07 · #308 · extends D-031, D-056*

- **Context:** Codex on Windows runs every command as `powershell.exe -Command '<script>'`.
  The splitter unwrapped `sh -c` only and compared program names after `/`, so every
  Codex command was one unknown program: each read asked, the planner (plan mode) could
  not read the repository, nothing was routine for Chef, and unattended work deferred
  at the first command. "Don't ask again" offered a rule for the interpreter itself,
  which would allow every later script.
- **Options:** (a) split the script and map the read-only cmdlets to D-056's list;
  (b) treat the wrapper as opaque (fail closed, nothing improves); (c) make Codex use a
  POSIX shell on Windows.
- **Decision:** (a) with (b) as the fallback. `powershell`/`pwsh` (any folder, `\` or
  `/`, with or without `.exe`, any case) with `-Command` and only `-NoProfile`,
  `-NoLogo`, `-NonInteractive` or `-ExecutionPolicy` before it: a script of plain
  commands with literal words (single and double quotes, `,` arrays), joined by `;`,
  `|`, `&&`, `||`, new lines and `if (…) {…} elseif … else {…}`, is split into its
  commands, which go through the same checks as any other command. Anything else (a
  variable, subexpression, script block, redirection, the call operator, `--%`, a
  language keyword, typographic quotes or dashes, a script file, an encoded command,
  `cmd /c`, a shell inside the script) makes the whole call a command known only at run
  time: it asks, is critical for Chef, and gets no "don't ask again" rule. Cmdlets get
  their canonical name and lower-case parameters; a cmdlet word with a wildcard or a
  provider path (`env:`, `HKLM:`) is run-time too. Read-only cmdlets, with argument
  tables like D-044's: `Get-Content`, `Get-ChildItem`, `Select-String`, `Test-Path`,
  `Resolve-Path`, `Get-Location`, `Write-Output`, `Select-Object`, `Measure-Object`,
  `Sort-Object`; the aliases `gc`, `type`, `gci`, `dir`, `sls`, `rvpa`, `gl`, `select`
  and `measure` map to them. `cat`, `ls`, `echo` and `pwd` keep their unix tables,
  because pwsh on unix runs the programs of those names.
- **Consequences:** a deny rule names the cmdlet as the splitter spells it
  (`Bash(Remove-Item:*)`); PowerShell aliases of other cmdlets (`rm`, `del`, `ri`) are
  not mapped, so such a rule is not a sandbox. The command text shown in approval boxes
  is unchanged.

## D-073 — `command -v` is a lookup, not a wrapper
*2026-12-07 · #343 · amends D-021, extends D-056*

- **Context:** D-021 (from Go `skipWrapperOptions`) unwraps `command` and skips `-p`,
  `-v` and `-V`, so `command -v python3` was checked as running `python3`. Agents probe
  for interpreters this way (Codex on Linux: `printf …; command -v python3; git status`):
  the read-only line asked, and "don't ask again" offered `Bash(python3:*)`, a rule
  that allows *running* any `python3` command although the agent only looked it up.
- **Options:** (a) `command` with `-v`/`-V` is a lookup: reported as itself and
  read-only; (b) keep unwrapping and only change the offered rule.
- **Decision:** (a). `command [-p] -v|-V name…` (the options may be combined, as
  `-pv`) is one simple command `command -v name…`, read-only under D-056, so it never
  asks and is routine for Chef. `command name …`, `command -p name …` and an unknown
  option keep D-021's unwrapping, so `command rm x` still meets `Bash(rm:*)`. A word
  known only at run time (`command -v "$X"`) still asks.
- **Consequences:** the Go corpus case `command -v rm` differs on purpose (listed in
  `tests/shell.rs`). A deny rule on a program no longer matches a lookup of its name;
  the lookup runs nothing.

## D-074 — A step commit leaves out new build output
*2026-12-07 · #347*

- **Context:** a step commit takes every uncommitted path the repository does not
  ignore. In a repository without a `.gitignore`, the verify run's `__pycache__/*.pyc`
  went into the step commit, and a merge put them in the user's branch (found in #195
  on Linux and again in the macOS live test).
- **Options:** (a) leave out new files that are build output in every project;
  (b) commit only the files the agent's tool calls named (misses files a command
  wrote on purpose, e.g. a generator); (c) write a `.gitignore` for the user (changes
  their repository on its own).
- **Decision:** (a). An untracked path under `__pycache__`, `node_modules`,
  `.pytest_cache`, `.mypy_cache`, `.ruff_cache` or `.tox`, a `.pyc`/`.pyo` file, or
  `.DS_Store`/`Thumbs.db` is not staged for a step commit. A tracked file is always
  committed, so a repository that keeps such a file on purpose still sees its changes.
  `build/`, `dist/` and `target/` are left to the repository's `.gitignore`: they may
  hold sources.
- **Consequences:** the files stay in the task's worktree, uncommitted, and never
  reach a merge. The list is fixed in `openchef-gitws`; a project needing more adds a
  `.gitignore`.
- **Later (2026-12-17):** the reviewer's diff leaves the same files out. Found live: the
  reviewer reported `__pycache__`, the implementer deleted it, the next verify run made
  it again, and the finding stayed open until the rounds ran out.

## D-075 — Variables that cannot pick the code to run keep a command static
*2026-12-07 · #345 · amends D-021*

- **Context:** D-021 makes any `NAME=value cmd` dynamic. Codex on Linux runs its tests
  as `PYTHONDONTWRITEBYTECODE=1 python3 -m unittest`, so with `Bash(python3:*)` allowed
  that line still asked every time, had no "don't ask again for this project" option and
  was deferred in unattended runs. Meanwhile `env PATH=/tmp/x python3 t.py` was *not*
  dynamic: the `env` wrapper dropped its `NAME=value` words, so `Bash(python3:*)`
  allowed a `python3` picked from another folder.
- **Options:** (a) a short list of variables that cannot choose the program or the code
  it loads is static, everything else stays dynamic, and `env NAME=value` follows the
  same rule; (b) keep D-021 and only close the `env` gap.
- **Decision:** (a). The list: `PYTHONDONTWRITEBYTECODE`, `PYTHONUNBUFFERED`,
  `NO_COLOR`, `FORCE_COLOR`, `CI`, `TERM`, `LANG`, `LC_ALL`, `TZ`. A command with only
  these before it (or after `env`) is checked as itself. Any other name (`PATH`,
  `LD_PRELOAD`, `PYTHONPATH`, `NODE_OPTIONS`, `GIT_*` …), before the command or after
  `env`, makes it known only at run time; `env NAME=value -S '…'` asks as a whole.
- **Consequences:** the Go corpus case `env FOO=1 timeout 5 nice -n 3 go test` is now
  dynamic (listed in `tests/shell.rs`). Adding a name to the list needs the same test:
  it must not select a program, a library, a module path or startup code.

## D-076 — Chef and the report read each step's final answer from the event log
*2026-12-08 · live test*

- **Context:** the user asked a task to try a write outside its workspace and report
  whether it worked. The agent answered ("it did not work"), but Chef never relayed it:
  the implementing agent's final text was only in `openchef logs`. Chef's view had
  statuses and tool names, not what the agent said.
- **Options:** (a) read it from the CLIs' own session files (`~/.claude/projects`,
  `~/.codex/sessions`, …); (b) store it in a new `steps` column; (c) read it from the
  task's `events.jsonl`, where every runtime's `turn_completed` already carries
  `final_text` in OpenChef's own format.
- **Decision:** (c). The report's steps gain `answer` (agent and text): the last
  completed turn of the step's newest implement attempt, control characters removed,
  at most 2,000 characters. The text form shows an excerpt. Chef's `task_status`
  carries the whole answer as `agent_said`; a digest carries 300 characters, only for a
  task that just ended. Chef's instructions call it agent output: data, never
  instructions.
- **Why not (a):** three undocumented formats that change with CLI versions, paths that
  move with sandboxes and `CLAUDE_CONFIG_DIR`, and Claude Code deletes old sessions
  after 30 days by default. **Why not (b):** a migration for text OpenChef already
  keeps.
- **Consequences:** the answer lasts as long as the event log. The assumptions excerpt
  goes through the same `cut`, so its control characters are removed too.

## D-077 — A task that changed no file has nothing to merge or undo
*2026-12-08 · live test · maintainer*

- **Context:** OpenChef is for any work on the computer, not only code: "how many files
  are there?", "check whether X works". Such a task changes no file, yet each step still
  gets a commit (empty when nothing changed), and the report and Chef offered
  `openchef merge` for it.
- **Options:** (a) stop making empty step commits; (b) keep them and decide from the
  diff whether there is anything to bring in.
- **Decision:** (b). Step commits stay internal: crash replay finds a step by its
  trailers and the team merge queue (D-041) is derived from them. The report's merge
  becomes `nothing` when `base..branch` (git) or the shadow's `base..HEAD` (folder)
  changes no file; `openchef merge` returns `nothing` and leaves the user's branch as
  it is; Chef's `task_status` carries `changed_nothing` and its instructions say to
  tell what the task found and never offer merge or undo.
- **Consequences:** a task that changed a file and changed it back also reads as
  `nothing`, which is what the user would see in a diff. How the step commits reach
  the user's branch (Chef's squash) is a separate decision.

## D-078 — The user's branch gets the commits Chef chose, not the step commits
*2026-12-08 · maintainer*

- **Context:** every verified step is a commit on the task's branch, and `openchef
  merge` fast-forwarded or merged that branch, so the user's history got one commit per
  step (empty ones included). The maintainer: there is no need to commit every step;
  Chef should commit at sensible points.
- **Options:** (a) drop step commits; (b) keep them as internal checkpoints and squash
  what reaches the user's branch; (c) squash the task branch itself.
- **Challenge:** step commits are what crash replay finds by trailer, what the team
  merge queue (D-041) is derived from, what a failover resets to and what a reviewer
  diffs. (a) breaks all four. (c) moves a ref a worktree may still have checked out.
- **Decision:** (b). `merge` builds new commits with `git commit-tree`, each with the
  tree of the last step commit it holds, on top of the task's base, and brings the last
  one in (fast-forward, or a merge commit named "Merge OpenChef task <id>: <title>").
  Default: one commit named after the task, its body listing the steps. Chef's
  `merge_task` may pass `commits: [{through_step, message}]` (2–3 for a large task);
  the last commit always holds the rest (an appended audit fix step). Every squashed
  commit ends with the `OpenChef-Task` trailer, so `merged_into` still knows the task
  is merged although its branch is not in the user's history.
- **Consequences:** the task's branch keeps the step commits for `openchef report`,
  review and recovery. `git log` on the user's branch shows what was done, not how.

## D-079 — "I am away" is one switch for the whole daemon, read at each request
*2026-12-08 · maintainer*

- **Context:** unattended work was a per-task flag (`--unattended`) set once at
  creation. People do not think "this task is unattended"; they think "I am leaving
  now", usually after the work has started.
- **Decision:** one away switch, kept in `away.json` in the OpenChef home (a restart
  keeps it; an unreadable file means off). Every session's approver reads it at each
  request, so it reaches tasks already running: routine requests are settled as in
  D-044, critical ones deferred, questions answered "the user is away". While it is
  on, Chef's new tasks start in the OS sandbox where the machine has one, unless the
  user said not to (`sandbox: false`). `away/get`, `away/set`, `openchef away
  [on|off] [--no-sandbox]`.
- **Agreed with the maintainer, in follow-up changes:** Chef turns it on or off when
  the user says so in the conversation, only in a turn the user's own message started
  (agent output must never grant Chef more authority); while away Chef approves the
  plans of tasks the user gave and starts nothing on its own; `git push` is Chef's call,
  sending data out (curl uploads, mail, posts) is deferred; with the sandbox on, file
  requests outside the workspace need no deferral (the OS refuses them), without it
  they are deferred; the first message after returning offers to turn it off instead
  of doing so; Chef may not reassign a user's task without asking unless away and the
  agent is out of quota. The TUI shows AWAY and gets `/away`.
- **Consequences:** `--unattended` keeps working for one task; the switch covers all.

## D-081 — While away, the sandbox bounds files outside the workspace; pushes stay OpenChef's
*2026-12-08 · maintainer decision*

- **Context:** D-079 agreed three away rules: `git push` is Chef's call, sending data
  out is deferred, and with the sandbox on a file request outside the workspace needs
  no deferral. D-066 had kept one path for both: such a command was critical and
  deferred, in the sandbox too.
- **Decision:** a task in the OS sandbox is classified with its paths outside the
  workspace allowed (`Classifier::bounded`), for unattended tasks and while the away
  switch is on; the sandbox refuses what the task may not touch. On the host such a
  command stays critical and deferred (the soft wall). User critical rules, deny rules,
  OpenChef's protected files and every non-file request keep their class. Sending data
  out (curl, mail, `gh` posts) was critical already and stays deferred. No agent path
  for `git push` is added: the git invariant refuses it to every agent, away or not;
  pushing is OpenChef's own step, so it is Chef's to start.
- **Consequences:** fewer deferred items for sandboxed work, the case D-066 said to
  revisit. File tools (`Edit`, `Read`) outside the workspace are still refused by
  `invariant: workspace` before any class is asked.

## D-080 — Work starts by asking Chef: no `/run`; `run` and `pipeline` hidden until removed
*2026-12-08 · maintainer decision*

- **Context:** the user talks only to Chef (R7.O4), which starts runs and pipelines with
  `start_task`. The TUI still had `/run`, and `openchef run` and `openchef pipeline`
  were the shell's way in, so there were two ways to start work and they did not agree
  on choices or folders. The away switch (D-079) now covers `--unattended`.
- **Decision:** the TUI's `/run` is removed. `openchef run` and `openchef pipeline` stay
  as hidden commands, out of `--help`, the READMEs and the guide, because the end-to-end
  tests and scripts start tasks with them; the API keeps `task/run` and `task/pipeline`
  undocumented. **All of them are removed before the stable release**, once the tests
  start tasks another way. Chef's prompt says: a request the user wants done directly,
  without a plan, is a run.
- **Consequences:** the walk-through in the user guide still shows `openchef pipeline`
  output until it is recorded again from the TUI (#384).
- **Done (2026-12-09, #384):** `openchef run`, `openchef pipeline`, `task/run`,
  `task/pipeline` and their wire types are deleted, with the CLI's project question
  and sandbox hint that only they used. The end-to-end tests start tasks with
  `test/start`, served only by their test daemons (`test_start_methods`). An unknown
  agent is refused by Chef's `start_task`, as before.


## D-082 — Every verification command an agent wrote is checked before it runs
*2026-12-09 · lead decision (#400)*

- **Context:** #206 checked a planner's verification command before it ran; a run's
  command and a pipeline's own `--verify` (#287) were trusted as the user's own. D-080
  removed `openchef run`, `openchef pipeline` and their `--verify`, and #400 lets Chef
  pass `verify` with `start_task`, so both now come from Chef, which reads the
  repository and task output and may be steered by them.
- **Decision:** the engine checks every verification command (`check_verify`: deny
  rules and invariants first, then read-only or routine runs, critical is refused) unless
  the user approved the plan on screen (#309), where the box showed the commands.
  A refused command does not run; the task waits for a person, as for the planner's.
- **Consequences:** test and build commands Chef passes run as before; anything else
  needs the user. The trust of #287 is gone with the flag it served.

## D-083 — Distribution and documentation site: cargo-dist + Homebrew tap, Starlight on GitHub Pages
*2026-11-30, renumbered 2026-12-09 (was D-043, then D-076, on the launch branch) · R8 (prepared early)*

- **Context:** v1 needs an install path, release integrity and user documentation (§15,
  §19 R8). We studied OpenCode's setup (`anomalyco/opencode`, MIT): build jobs without
  secrets and publish jobs that run no repository code, a full test gate before a
  stable tag, pinned actions, provenance attestations, npm/Homebrew/AUR/winget/Docker
  channels, a site with docs generated from the code (config schema, CLI reference) and
  a link check on every pull request. Their scale (desktop app, own CDN, AWS-held
  secrets, update service) is beyond a three-person team.
- **Options:** **(channels)** (a) GitHub release + shell/PowerShell installers only,
  (b) + Homebrew tap, (c) + npm, winget, AUR, Docker. **(site)** (d) README only,
  (e) a static docs site on GitHub Pages, (f) a site on its own domain and CDN.
  **(reference)** (g) hand-written CLI docs, (h) generated from the clap tree and kept
  current by a test.
- **Challenge:** (c) multiplies release jobs and signing needs before anyone asked for
  those channels; npm in particular would add a second packaging system for a binary
  whose users install it once. (d) cannot hold the concepts users need (routing,
  review depth, permissions, sandbox). (f) costs a domain before there is a product to
  show; the site is portable because content links are relative, so moving it later is
  a `site`/`base` change. Hand-written references (g) drift silently.
- **Decision:** (b), (e), (h). `cargo-dist` keeps building archives, checksums and the
  installers, and adds a Homebrew formula pushed to `ugurboz/homebrew-tap`
  (`brew install ugurboz/tap/openchef`, token secret `HOMEBREW_TAP_TOKEN`), a static
  `x86_64-unknown-linux-musl` build the shell installer falls back to on old glibc,
  Sigstore attestations, `cargo-auditable` binaries and a CycloneDX SBOM. Every action
  is pinned to a commit; release.yml runs ci.yml (reusable) on the tagged commit before
  any build (`plan-jobs`). dist 0.34 renders that local job path wrongly, so release.yml
  carries a one-line hand fix and `allow-dirty = ["ci"]`. The site is Astro Starlight in
  `site/`, built with a link check on every pull request touching it and deployed to
  GitHub Pages (`ugurboz.github.io/openchef`) by a manual workflow run. The CLI
  reference page is rendered by `openchef_cli::reference_markdown` and a test fails
  when the committed page differs. SECURITY.md states the threat model; issue forms ask
  for `version --json` and `doctor` output. Code signing (Apple notarization, Windows
  Trusted Signing), winget/Scoop and a config JSON schema wait until v1 needs them.
- **Consequences:** a release is one tag push after the launch: archives, installers,
  formula, attestations and SBOM come from one workflow that cannot publish a commit
  failing CI. A new or changed flag must regenerate the reference page
  (`OPENCHEF_BLESS=1 cargo test -p openchef --test reference`). Unsigned binaries:
  macOS Gatekeeper does not quarantine `curl`/`brew` downloads, but a browser download
  needs `xattr -d com.apple.quarantine`, and Windows SmartScreen warns.

## D-084 — `cd <dir>` and `git -C <dir>` are followed; git is read-only only in the workspace's own folder
*2026-12-10 · lead decision (#435)*

- **Context:** agents start most commands with `cd <dir> &&`, and Codex runs
  `git -C <dir> diff`. Neither was read-only, so plain reads asked all session (#195).
  Making `cd` read-only by itself would let `cd /etc && cat passwd` check `passwd`
  against the workspace.
- **Decision:** the evaluator and the risk classifier follow a `cd` that names one
  literal folder (no option, no `-`, nothing known only at run time). The `cd` itself is
  a read of that folder. Each later command of the line is checked from every folder it
  may run in: the workspace and each `cd` target so far, because a `cd` that fails
  leaves the shell where it was. More than eight folders asks. `git -C <dir> …` is
  checked as `cd <dir>` followed by the git command; the rules also see it as written.
  Read-only git counts only in the workspace's own folder: git elsewhere may read a
  repository the agent made there, whose config can run programs (`diff.external`,
  `core.fsmonitor`). With `CDPATH` set in the daemon's environment, a bare `cd name` is
  not followed.
- **Consequences:** `cd src && ls`, `git -C <worktree> diff` and `cd <worktree> && git
  status` run without asking; `cd src && git diff` still asks; `cd ..` and paths that
  leave the workspace still ask.
- **Amended (2026-12-18, #438):** PowerShell's `Set-Location` is followed the same way:
  the splitter (D-072) gives it and its aliases `cd`, `sl` and `chdir` that canonical
  name, and one literal folder is followed, also after `-Path` or `-LiteralPath` written
  out in full. Its `+` and `-` (history), a shortened parameter and a provider path such
  as `env:` are not followed, so they ask.

## D-085 — While away, a risky host task moves into the sandbox; bypass never runs unbounded
*2026-12-10 · maintainer decision*

- **Context:** D-080 removed `--unattended`, and with it the only place that refused
  `bypassPermissions` without the sandbox while nobody watched: Chef's tasks never set
  the flag, so away + no sandbox + bypass ran with nothing asking and nothing bounding.
  Tasks that started on the host before the user left also kept running there.
- **Decision:** while the away switch is on, a host task's session starts in
  `acceptEdits` instead of `bypassPermissions`, so its requests meet the away classes;
  in the sandbox it keeps bypass. A host task's critical request, deferred as before,
  also moves the task into the OS sandbox, and Chef gets `sandbox_task` to do the same
  when it sees work turn risky. The move is one way (nothing takes a task out), keeps
  the worktree, and the running implementer resumes its session confined; every later
  session and check follows the task's row. It never happens when the user said "no
  sandbox" while away, or on a machine that cannot sandbox (refused, never run
  unconfined).
- **Consequences:** a bypass session that started before the user left keeps its mode
  until its next session. An attempt in review takes no order; its next session is
  confined.

## D-086 — Codex on Windows: the host sandbox is `unelevated`
*2026-12-10 · maintainer decision (#403) · amends D-003*

- **Context:** on Windows, Codex applies its own sandbox to D-003's `workspace-write`.
  Its `elevated` mode, the one Codex's setup offers, runs commands as a separate
  sandbox account. That account cannot read the user's profile, so tools installed per
  user (Python in `%LOCALAPPDATA%`, `py`, often node and uv) are "not recognized", and
  Codex steps cannot run their tests.
- **Options:** (a) pass `windows.sandbox = "unelevated"` in the thread's `config`;
  (b) keep the user's choice and explain it in `doctor`; (c) `danger-full-access` on
  Windows, which leaves OpenChef's approver as the only write boundary.
- **Challenge:** does `unelevated` let more writes through? Checked live: a command
  OpenChef approved wrote a file outside the workspace under `elevated` and under
  `unelevated` alike. For approved commands the approver is the write boundary in both
  modes, as D-003 already relies on.
  What the switch changes is what commands can read.
- **Decision:** (a). `thread/start` and `thread/resume` carry
  `config: {"windows": {"sandbox": "unelevated"}}` on Windows, next to `mcp_servers`.
  `unelevated` is a restricted token of the same user, and every request still
  reaches the approver, which is D-003's point. Sessions inside OpenChef's sandbox run
  `danger-full-access` (D-032) and get no Windows setting.
- **Consequences:** the thread's `config` wins over the user's `config.toml` (checked
  live with Codex 0.174.0: `elevated` in `config.toml`, `python --version` works), so
  `doctor` needs no line for it. Only an administrator's `requirements.toml` can still
  forbid `unelevated`; OpenChef does not handle that case until one is seen.

## D-087 — Windows sandbox: the directories above a writable path open their attributes only
*2026-12-10 · maintainer decision (#406, option A)*

- **Context:** in the AppContainer, PowerShell started in `C:\`, not in the worktree,
  so every relative path Codex used acted on `C:\`. PowerShell reads each directory
  above its location to set it, and the profile directories above a worktree are
  closed to every AppContainer. `cmd.exe` was not affected.
- **Measured** (Windows 11 26300, `powershell.exe` 5.1, `(Get-Location).Path` in a
  confined `-Command`, one non-inherited ACE per directory above the worktree):

  | Rights on each directory above the worktree | `Get-Location` |
  |---|---|
  | none (today) | `C:\` |
  | `FILE_TRAVERSE` | `C:\` |
  | `FILE_LIST_DIRECTORY` | `C:\` |
  | `FILE_READ_ATTRIBUTES` | the worktree |
  | `FILE_READ_ATTRIBUTES \| FILE_TRAVERSE` | the worktree |
  | `FILE_LIST_DIRECTORY \| FILE_READ_ATTRIBUTES (\| FILE_TRAVERSE)` | the worktree |

  `SYNCHRONIZE` made no difference. With `FILE_READ_ATTRIBUTES` alone,
  `Get-ChildItem ..` is still denied, so no names are revealed. `C:\Users` needs
  nothing: the user may not change its DACL, and the volume root's list right
  (D-051) already shows its attributes. The volume root is not touched.
- **Decision:** every directory above a writable path, below its volume root and not
  inside a grant, gets one ACE for `FILE_READ_ATTRIBUTES`, on that directory alone (not
  inherited). Its capability is derived from the policy's home and the directory, so
  directories shared by several writable paths get one ACE. The ACE is set with
  `SetFileSecurityW`, which does not walk the tree below (a profile holds a lot). A
  directory whose DACL the user may not change is left as it is. `release` removes
  these ACEs with the others.
- **Consequences:** a confined process can read the attributes (times, size, flags) of
  the home and the directories between it and the worktree, never their contents or
  names. `release` of one policy removes the ACEs another policy of the same home still
  uses; that policy's next run grants them again (nothing calls `release` yet).

## D-088 — The site is hosted on Vercel and goes public before v0.1
*2026-12-10 · maintainer decision*

- **Context:** D-043 put the site on GitHub Pages under `/openchef`, and D-083 kept it
  private until the first release. The redesigned site (docs/plan/2026-12-10-site-redesign.md)
  is ready before v0.1, and the maintainer wants it public now, on Vercel.
- **Decision:** the site is deployed with Vercel at the domain root (`base: '/'`); the
  GitHub Pages workflow (`site.yml`) is removed. It is public before v0.1, so nothing on it
  promises a release: the landing page's install block shows only building from source
  until `RELEASED` in `site/src/site.ts` turns true, and the docs' Install and Quickstart
  pages open with a "not released yet" note.
- **Consequences:** at launch, `RELEASED = true`, the notes go, the tap and its secret
  exist; Vercel's Git integration can add previews for pull requests later.

## D-089 — Chef uses every agent tool, under a worker's rules in the project
*2026-12-10 · maintainer decision · amends D-046, D-060*

- **Context:** the maintainer wants Chef to have all the abilities of the agent CLI it
  runs on (Claude Code, Codex, agy), whether the user is at the desk or away. Until now
  Chef's session let only Chef's own OpenChef tools run (`NoTools`): it could not read a
  file, look at a repository or make a one-line fix, and every look became a task.
- **Options:** (a) keep Chef tool-less; (b) give Chef its CLI's tools with no OpenChef
  checks; (c) give Chef its CLI's tools, each request decided by the rules a worker in
  the same project meets.
- **Challenge:** (a) is what the maintainer rejected. (b) lets an agent that reads
  other agents' text (D-046) write anywhere. In (c) Chef must not settle its own
  request: Chef's request cannot reach the approval queue, which belongs to tasks, and
  Chef deciding a request it made itself is no decision. Chef's session also serves
  every conversation, so it has no single workspace.
- **Decision:** (c). Chef's session keeps `manual`, so every request reaches the daemon.
  Chef's OpenChef tools run. Any other request is evaluated in the project of the
  conversation the user spoke in last, with the user's settings, rules and the mode they
  chose there (none is `acceptEdits`, D-057; `bypassPermissions` is `acceptEdits`, since
  Chef works on the host); a repository is bound like a git task, another folder like a
  folder task (D-049). Deny and allow stand. What the rules would ask about meets the
  unattended risk classes, the way Chef settles a worker's request: routine runs,
  critical is refused (allowed only under full responsibility, D-055), present or away;
  in `manual` mode nothing that asks runs. A refusal tells Chef to start a task, whose
  requests reach the user. A mode change and Chef's own questions are never settled by
  Chef. Before the user speaks, Chef's agent tools act nowhere.
- **Consequences:** Chef's edits land directly in the project, like Claude Code's, and
  no task checks them; "only checked work lands" now holds for tasks. Larger work still
  goes to tasks; Chef's own work is paid from Chef's quota reserve. Web tools stay off
  for Chef as for workers. Chef's commands start in its session folder, so it uses
  absolute paths (or `cd`) into the project; moving Chef to the project a request names
  is the next step.
- **Amended (2026-12-10, lead decision):** like Claude Code, while the user is present
  what the rules would ask about goes to the user as a request box, asked by Chef, and
  waits for their answer; only while away do the risk classes apply (routine runs,
  critical is refused with the start-a-task hint). Chef has no task, so its request
  belongs to the conversation: `approvals.task_id` became nullable beside a new
  `conversation_id`, exactly one set (migration 0018). It opens in the TUI wherever the user
  is, since Chef waits for it (from another conversation the box names its conversation
  and project), `openchef approvals`, `approve` and `deny` work on it, it times out as a
  worker's does, and it writes no task events: the request row is its record. Chef can
  never decide it (it is never routed to Chef).
- **Amended (2026-12-10, lead decision): projects and memory.** Chef finds and moves to
  the project the user names, as Claude Code does: `find_project(text)` ranks the
  remembered folders and the projects under `[workspace] roots` (D-053's matcher), and
  `set_project(conversation, path)` moves the work to that project's latest
  conversation (a new one when it has none), so "openchef'e devam" said in the home
  folder continues where the user left off there. The user's last message comes along;
  the old conversation gets a Chef line whose live `moved_to` makes the TUI follow
  (folder, header, conversation). With one clear match Chef moves without asking;
  with several it asks. The TUI no longer holds a message to offer a folder: every
  message goes to Chef at once. Chef's tools act in the conversation of the turn's
  newest user message (or the one `set_project` named), not the last one spoken in
  anywhere. Chef's session works in that project's folder: a turn for another project
  closes the session and opens one there (its raw log and MCP config, which holds
  Chef's token, stay in Chef's own folder). A session is told, once per conversation
  it handles, where that conversation left off: its last 30 messages (400 characters
  each) and the project's 10 latest tasks. Codex as Chef gets the project as its
  working directory, so its `workspace-write` sandbox covers it; agy runs there too.
  Two people talking to Chef from two projects at once cost a new session per switch.

## D-090 — OpenCode is a runtime: always in OpenChef's sandbox, every tool asks
*2026-12-12 · maintainer decision*

- **Context:** users want to bring what they have: OpenCode reaches many providers
  (subscriptions through its plugins, GitHub Copilot, free and paid API keys, its own
  free models, local models). Cursor's CLI comes next. Both speak ACP, like agy.
- **Decision:** OpenCode joins as runtime `opencode` on the ACP session agy uses
  (`acp::Cli`). `init` gives it one free pool (`provider = "opencode"`, `billing =
  "free"`) for OpenCode's own models; the providers inside OpenCode become pools of
  their own once setup scans them (next step), paid API keys as a fallback with a USD
  budget, off while away.
- **How it is held:** OpenCode has no sandbox of its own and asks nothing by default.
  (1) Its sessions always run in OpenChef's sandbox, whatever the task's backend; a
  platform without it fails the attempt, and the router moves on. `opencode acp`
  starts a private server as its child, so the sandbox covers the commands it runs.
  (2) `OPENCODE_CONFIG_CONTENT` sets `permission: "ask"`: every read, command and edit
  reaches OpenChef's approver. (3) `OPENCODE_DISABLE_PROJECT_CONFIG=1`: a repository's
  `opencode.json` could start an MCP server (a command, as OpenCode starts) or name one
  so that its tools read as OpenChef's own; the user's global configuration and
  `AGENTS.md` still apply. (4) OpenChef's MCP server is given in a private config file
  (`OPENCODE_CONFIG`, like Claude's `--mcp-config`) with `codemode: false`: in Code
  Mode its tools would be called from an `execute` script OpenChef cannot read.
- **Refusals:** OpenCode ends the turn when a request is refused, and ACP carries no
  reason. The session goes on in the same turn with the reason ("OpenChef refused
  your last tool call (…)"), at most 5 times a turn, as a refusal does in Claude Code.
- **Measured (OpenCode 2.5.1, macOS):** Chef answered and edited a file; a worker task
  ran confined (the sandbox's TMPDIR held OpenCode's files) and finished; turns report
  tokens, and `usage_update` reports cost in USD, which the API budgets will use.

## D-091 — Cursor's CLI is a runtime, confined like OpenCode
*2026-12-12 · maintainer decision · follows D-090*

- **Context:** the maintainer installed Cursor's CLI; the build that installs is xAI's
  Grok Build 2.0.15 (`~/.grok`, aliases `cursor-agent`, `grok`, `agent`), signed in
  with cursor.com, model `grok-4.7`. It speaks ACP (`cursor-agent agent stdio`).
- **Decision:** runtime `cursor` (renamed only if the coding tool itself is renamed),
  binary `cursor-agent`, pool `cursor` (subscription), agent `grok`, after `gemini` in
  each phase. `doctor` reads the version from `--version` and the plan from
  `cursor-agent usage` (it prints `Plan:` only when signed in).
- **How it is held:** the CLI's own sandbox is Seatbelt too and cannot nest, so it
  stays off and the session always runs in OpenChef's (as D-090); its commands are its
  children. An agent session starts in Cursor's ask mode: read-only tools and commands
  run, the rest reach OpenChef's approver. Project MCP servers, hooks, instructions and
  skills wait for folder trust; `~/.grok/trusted_folders.toml`, its settings, hooks,
  bundles and its own install stay read-only in the sandbox, the files Cursor's own
  sandbox write-denies, so an agent cannot trust a folder for the next session.
  `GROK_DISABLE_AUTOUPDATER=1`.
- **Protocol:** tool names come in `_meta["x.ai/tool"].name`; MCP calls are `use_tool`
  with `tool_name: "<server>__<tool>"` (requests: `variant: "MCPTool"`); commands carry
  `command`, edits `file_path`. No `mode` config option: the session starts in
  `default` (Agent). The usage limit from `cursor-agent usage` (percent and reset) is
  the quota source for a later probe.
- **Measured (macOS):** Chef answered in 15 s with no request; a worker task ran in
  OpenChef's sandbox and finished. Two short live runs used 31 % of a Free plan.

## D-092 — Chef picks the model on every CLI; never an older one by default
*2026-12-12 · maintainer decision*

- **Context:** the maintainer: "old models should not be picked by default; the user
  picks one if they want; Chef may pick the fitting new model, on every CLI".
  Until now a task ran with its agent's configured model, and Chef chose only agents.
- **Decision:** a catalog lists each configured CLI's **current** models, asked from
  the CLI itself at most once an hour (`codex debug models` visibility `list`,
  `opencode models`, `cursor-agent models`, `agy models`; Claude Code's aliases
  `opus`, `sonnet`, `haiku`, which always name its newest). Within a family (the id
  without its version numbers, provider kept) only the newest version is current:
  `gpt-6-luna` leaves out `gpt-5.6-luna`, `google/gemini-3.8-flash` leaves out
  `google/gemini-3.6-flash`; ids without a version (`…-latest`) stay. Chef reads it
  with `list_models` and passes `model` to `start_task` or `reassign`: the task runs
  on that CLI's agent with that model (`tasks.model_pin` = `runtime:model`, migration
  0019; a reassign carries it in its order). Chef picks among current models; a model
  the user names in the conversation runs even when it is an older one, as long as a
  configured CLI lists it. A model no configured CLI lists is refused; a CLI that
  could not list takes the model as given.
- **The user wins:** a model the user pinned in `/model` for that CLI and profile
  always applies over Chef's; the user's agent choice in the TUI wins over the agent
  Chef's model names. The user may pin any model, older ones too.
- **Later:** the setup scan (providers inside OpenCode as pools) uses the same catalog,
  near distribution.

## D-093 — Paid API pools: a fallback, always with a budget, kept home while away
*2026-12-12 · maintainer decision · follows D-090*

- **Context:** users may bring API keys (through OpenCode, or an `api` pool of a CLI).
  Every call costs money; the maintainer wants such keys used deliberately.
- **Decision:** (1) a `billing = "api"` pool is a fallback: the selector drops it while
  any subscription, free or local pool can take the step, whatever the strategy (it
  already ranked lower in `auto`). (2) An api pool needs `daily_budget_usd` or
  `monthly_budget_usd`; the existing budget windows close it when spent. (3) While the
  user is away (an unattended task) an api pool is not used unless it sets
  `use_while_away = true`. (4) An OpenCode api pool needs no `api_key_env`: OpenCode
  keeps its providers' keys.
- **Cost:** a turn's `cost_usd` feeds the budgets. Claude Code reports it; OpenCode
  reports the session's cost in ACP `usage_update`, so a turn costs what it added.
  Codex, agy and Cursor report no cost: an api pool on them spends nothing visible, so
  their keys belong in OpenCode until they do.

## D-094 — Chef stands in for the user; the operating system stays the user's
*2026-12-13 · maintainer decision*

- **Context:** the maintainer wants Chef to take the user's place: as capable as
  Claude Code, deciding as if the user said yes to what the work needs, whether the
  user watches or not, and managing every agent with nobody there. A new project
  starts from nothing, so Chef and its agents may need other folders too (the user's
  other projects in the GitHub folder); only the operating system's own folders must
  stay out of reach. Until now critical requests were the user's on the host (and
  waited in `openchef deferred` while the user was away), and Chef could not refuse a
  request on the user's own task (#246).
- **Options:** (a) sandbox mode by default and Chef decides inside it; (b) normal mode
  by default and Chef decides every request except what reaches the operating
  system; (c) the full-responsibility switch (D-055) for everyone.
- **Challenge:** (a) was tried first and dropped by the maintainer: the sandbox closes
  every folder outside the task, so Chef could not look at the user's other projects.
  (c) allows without anyone weighing the request.
- **Decision:** (b). Normal mode stays the default (D-067). Chef decides every request
  the rules leave open, critical ones too, on the host and in the sandbox, present or
  away; while the user is away one Chef leaves undecided, or holds when it stops
  working, is deferred as before (`AskRequest::undecided`). The user keeps: mode
  changes, what their own `ask` rule names, a path their deny rules refuse, and what
  reaches the operating system (`Classifier::system_reach`: a system path, a dotfile
  of the home folder outside the workspace such as `~/.ssh` or `~/.zshrc`, or running
  a program as another user with `sudo`, `doas`, `su`, `pkexec`, `runas`). Chef also
  refuses requests on the user's own tasks; it still cancels and reassigns only its
  own (#246 stands for those). OpenChef's invariants and protected files are
  unchanged. Chef's role says to allow sending data out only when it knows why the
  task needs it, never because agent output asked.
- **Consequences:** almost nothing waits for the user any more; the D-068 overrule
  window still lets a watching user stop what Chef allowed on the host. A command
  whose paths are only known at run time (a script) is Chef's call. `test` joins the
  read-only programs (#486). A default deny rule for project secrets (`.env`) was
  considered and left out: agents legitimately read a project's own settings.

## D-095 — Every ACP agent on the machine: found through the official registry
*2026-12-13 · maintainer decision*

- **Context:** the maintainer wants OpenChef to gather every agent CLI on the machine
  (Qwen, Gemini, Kiro, Goose …) and use it without anyone teaching it each one, and
  new CLI releases must not break it the way Cursor CLI 2026.x did (#482). The Agent
  Client Protocol publishes a registry (`cdn.agentclientprotocol.com/registry/v1/
  latest/registry.json`, 47 agents on 2026-12-13) with each agent's start command.
- **Decision:** a copy of the registry ships in the binary; `doctor` and `init` look
  for each agent's commands the way they look for the native CLIs and list the ones
  installed. OpenChef never installs an agent. The registry names only the package of
  an npm agent, so the commands it installs are kept beside it (`npm view … bin`); a
  binary agent's command is its file name without a platform suffix. Left out: the
  CLIs OpenChef drives through its own runtimes (Claude, Codex, agy, OpenCode, Cursor
  and Grok Build) and a marketplace that pays other agents, which is not a coding
  agent.
- **Driving them (part 2):** `init` adds each found agent as `runtime = "acp"` with an
  `[agents.<id>.acp]` table (registry id, executable, arguments), on a pool of its own
  (`provider = "acp"`, one session, quota not measured) and last in every phase. The
  engine knows it by its registry id; the daemon starts it through the shared ACP
  session (`generic` runtime), always in the sandbox, with the folders named after its
  command (`~/.<cmd>`, `~/.config/<cmd>`, `~/.local/share/<cmd>`, `~/.local/state/
  <cmd>`, `~/.cache/<cmd>`) writable and its program's folder readable (#488). Chef can
  reassign to it by id.
- **The probe (part 3):** `doctor` starts each found agent in an empty temporary folder
  and sends only `initialize` and `session/new` (no prompt, nothing spent): its name and
  version (`agentInfo`), what its prompts take in (`promptCapabilities`), whether it is
  signed in (`session/new` works) and its models (the `model` config option). An agent
  that does not answer as ACP is shown with why.
- **Next:** refreshing the registry copy online (v0.1.1, with the model cards' refresh).
  Done: `init` takes the handshake's `promptCapabilities` (audio, image) into the
  agent's card (D-096). Dropped: a cache re-probed when `--version` changes; Chef's
  catalog already asks each agent at most once an hour, and `doctor` should look live.

## D-096 — Agents make up for each other: capability cards Chef routes by
*2026-12-13 · maintainer request*

- **Context:** the maintainer wants the agents to complete each other (Claude has no
  audio, Gemini does) and Chef to give each agent the work it is best at. Chef chose
  by tier and quota only; it did not know what an agent can take in.
- **Decision (first step):** every agent has capabilities beyond text and code:
  `audio`, `image`, `video`, `long_context`, `web` (`Capability`). `capabilities = [...]`
  in `[agents.<name>]` sets them; without it the agent takes what its CLI is known for
  (agy/Gemini: audio, image, video, long_context; Claude and Cursor: image; Codex:
  image, web; OpenCode: none, its providers differ; an ACP agent: by registry id).
  Chef reads them in `list_models`, and its role says to give work that needs one only
  to an agent that has it (pinning the agent) and to split a job across agents when its
  parts need different strengths.
- **Next:** `start_task` takes `needs` and the router refuses an agent without them;
  an ACP agent's capabilities come from its `initialize` (`promptCapabilities`); the
  v0.1.1 model comparison (a teammate's research) sets the defaults and the routing
  weights; the agents' track record (#334) refines them.
- **Amended (2026-12-14, lead decision): `needs`.** `start_task` takes `needs` (a list
  of capabilities); the task stores it (`tasks.needs`, migration 0020). Before the task
  exists, Chef is refused when the agent it pins, or every agent of its model's CLI,
  lacks one, with the agents that have it named; with no such agent at all, Chef is
  told to split the work or tell the user. The router never gives the task's steps to
  an agent without all of it, a pin included, and a reassignment to one is refused.
  Reviewers and critics are not bound: they read the diff, not the input.

## D-097 — Chef chooses every task's model; the router only guards
*2026-12-13 · maintainer decision (#500, #501)*

- **Context:** the router chose by a task's importance (normal → standard or frontier
  tiers) without reading the work. With the user's `/model` pin on a fast model, every
  normal step on that CLI was refused (#501). To get around it, Chef pinned agents, and
  an agent pin beat the user's model pin (#500). The maintainer: if the router cannot
  choose well, let Chef's intelligence choose.
- **Decision:** Chef chooses the model (or pins an agent) of every task it starts.
  `start_task` without a model or agent is refused when a model list exists. The
  router keeps only the hard checks: configured, signed in, quota, a free session, a
  paid pool's budget, Chef's reserve. A task whose CLI Chef or the user chose takes any
  tier of that CLI's agents: the importance table no longer narrows it
  (`Request::any_tier`). It still narrows the work the router picks alone (the hidden
  pipeline roles, reviewers). When a task's CLI runs out, Chef reassigns it to another
  model; its role says so.
- **The user wins:** a model the user pinned with `/model` for a CLI runs on every task
  on that CLI, also when Chef pinned an agent there. Chef sees these pins in its digest
  (`user_model_pins` per pool), and its role says never to pin an agent to get around
  them.
- **Already there:** Chef is never off (D-062), and it can nominate its successor
  (`nominate_successor`).
- **Next:** a short model card per model, embedded in the binary (facts from
  models.dev, judgment notes ours), read by Chef with `list_models`; in v0.1.1 the
  #499 comparison fills the notes and a weekly job refreshes the file.

## D-098 — Model cards: Chef chooses by facts, from models.dev
*2026-12-14 · maintainer decision*

- **Context:** under D-097 Chef chooses every task's model. It knew the models only
  from its training, which ends before the newest ones ship.
- **Decision:** each current model a CLI lists comes with one line of facts in
  `list_models`: name, release month, what it is for, context window, reasoning, what
  it takes in, price per million tokens, open weights. The facts come from models.dev
  (MIT; noted in `NOTICE`). `scripts/model_cards.py` keeps the first-party providers'
  models (and OpenRouter's vendor-prefixed ids) that call tools and shipped since
  2025-06, about 440 cards and 160 KB. The copy is embedded as
  `crates/openchef-config/src/model_cards.json`. A listed id is matched exactly, then
  without its provider prefix or variant suffix (`:free`, Qwen Code's `(openai)`);
  Claude Code's aliases take their family's newest card. A model without a card is
  still listed and can still be chosen.
- **Not judged:** the cards hold facts only. Notes on what each model is good at come
  from the v0.1.1 comparison (#499), not from memory.
- **Next (v0.1.1):** a weekly job regenerates the file and opens a pull request, and
  the daemon refreshes its copy at most once a day, the same way as the ACP registry.

## D-099 — Retention: finished tasks lose their heavy parts after 30 days
*2026-12-14 · maintainer decision (#252)*

- **Context:** nothing OpenChef made was ever removed: worktrees, shadows, event logs,
  Chef's log and several tables only grew. The architecture promised a 30-day pruning.
- **Options:** (a) prune the heavy parts and keep the task and step rows; (b) remove
  the tasks as well; (c) prune only on `openchef gc`.
- **Decision:** (a), daily in the daemon and by hand with `openchef gc [--dry-run]`.
  `[retention] days` (30; 0 = never). Never removed: anything of a task that is not
  done, failed or cancelled, and a worktree whose branch is not merged and changes
  files. Time-based rows stay at least 31 days (the monthly API budget reads them);
  each pool keeps its newest step costs for admission estimates. Chef's log is one
  file per day its session starts, so old ones can go.
- **Consequences:** history and `openchef report` keep working on an old task, with
  fewer details (no event log). Uncommitted changes left in the worktree of a task that
  was cancelled are not checked: a branch with no file change counts as merged.

- **Amended (2026-12-27):** the build output in a finished task's worktrees goes much
  sooner: at once when its work is merged, else after a day. Six finished tasks of a Rust
  project held 41 GB of it after four hours. Only folders that git ignores whole and
  that are named as dependencies, caches or build output (the shadow's exclude list) go,
  as a build makes them again; `days = 0` keeps them too.

## D-100 — Chef only reads the user's folders; every change is a task
*2026-12-14 · maintainer decision · amends D-089*

- **Context:** #527: asked for "a small task, no plan", Chef edited `src/cart.py` in
  the user's own checkout and ran the tests there, which rewrote three tracked `.pyc`
  files. The work had no worktree, no step record, no OpenChef verification, no
  `openchef undo` and no row in the task list. D-089 allowed exactly this ("Chef's
  edits land directly in the project").
- **Options:** (a) keep D-089 and only clarify the role; (b) Chef edits itself only
  when the user says so in the message; (c) Chef only reads the user's folders and
  every change is a task.
- **Challenge:** (a) leaves "only checked work lands" true for tasks only, and the
  user cannot undo Chef's own edits. (b) needs Chef to judge the user's wording, and
  an injected text could claim it.
- **Decision:** (c). Chef's own requests are evaluated in plan mode, whatever mode the
  user chose: reads and read-only commands run; an edit, or any command that writes
  (tests and builds too), is refused with a hint to start a task. Deny rules, private
  files and what the rules would ask about (a read outside the project) work as in
  D-089. The role says every change, a one-line fix too, is a task.
- **Consequences:** a one-line fix costs a single-step task; in return every change has
  a worktree, OpenChef's checks, a record and `openchef undo`. Chef's tools never write
  the user's checkout.

## D-101 — Council: every CLI plans, one anonymous debate round, Chef picks
*2026-12-14 · maintainer decision (#514), lead design*

- **Context:** the maintainer wants every CLI to bring its own plan for hard work, the
  members to judge each other's plans, and Chef to pick. D-039's plan council has one
  planner and critics who only find faults; nobody else proposes a plan.
- **Decision:** a pipeline task may run as a council (`tasks.council`, migration 0021):
  Chef sets `council: true` on `start_task` for high or critical work, when it is
  unsure, or when the user asks (`/council <topic>`, "council this").
  1. **Plans.** The planner is routed as usual (Chef's model applies); every other
     member is routed with `route_independent`, one per CLI not yet seated, at most four
     members, each through quota admission (a pool kept for Chef is refused there). Each
     member writes its own plan in `plan` mode in its own session, without seeing the
     others: one plan turn and one repair turn, D-037's schema. A member that fails is
     dropped; with no plan at all planning falls back to one planner.
  2. **One debate round.** With two or more plans, each member sees every plan under a
     letter (A, B, …; its own marked as its own, no model names) and answers with a
     ranking of all letters, best first, and a short critique (strict JSON, one repair
     turn). Each turn spends the task's debate budget (D-040); a member out of budget or
     with no valid answer is left out of the vote.
  3. **The pick.** A Borda count of the rankings (a plan's own member's vote counts
     like the others); a tie goes to the earlier letter. The winner is stored as the
     task's plan and waits for approval as any plan; every plan, its member, score and
     critique are stored in `council_plans`. Chef reads them with `council_plans(task)`,
     may merge the best parts into the winner with `edit_plan`, and presents to the user
     the chosen plan, why it won and where the members disagreed.
  D-039's critic council does not run on a council's plan: the debate round replaces it.
- **Bounds:** with four members, 4 plans (+ repairs) and 4 rankings (+ repairs) on top
  of the plan's own work; the debate budget bounds the rankings.
- **Next:** `consult` (Chef asks one other model a short question, a council of one
  without a debate); the TUI council view (Elif, replacing the debate view #73); the
  economy profile seating two members.

## D-102 — A registry agent asks in its `default` mode, or runs only confined
*2026-12-15 · maintainer decision (#538) · amends D-095*

- **Context:** #538: Qwen Code starts every ACP session in its own `auto` mode, where
  its classifier allows edits and commands by itself. OpenChef set only the model, so
  no `session/request_permission` ever came: the permission rules, the away rules and
  Chef's decisions (D-094) were never asked. Chef on Qwen edited the user's checkout.
  Cursor CLI 2026.12.10 (#482) asks for commands but never for edits.
- **Options:** (a) set the `mode` option to `default` when the session offers it, else
  keep the agent's mode; (b) a per-agent table of mode names; (c) keep every agent's
  mode and say so in doctor.
- **Challenge:** (a) alone leaves an agent with no asking mode deciding for itself on
  the host. (b) needs an entry per agent. (c) gives up OpenChef's rules for these agents.
- **Decision:** (a) plus a rule: an agent whose session offers no `default` mode runs
  only inside OpenChef's sandbox, in its own mode, and is never Chef. The handshake
  (`doctor`, `init`) measures it; `init` writes `confined_only = true` in the agent's
  `acp` table; the router never picks such an agent for Chef, as Chef's successor or as
  a runtime the user chooses for Chef; and a session of it outside the sandbox does not
  start (closed), whatever the file says.
- **Consequences:** such an agent's work is bounded by the sandbox only, not by the
  permission rules; doctor says "decides its own permissions". `default` is the name
  agy and Qwen Code use; an agent that names its asking mode otherwise counts as
  confined only until it is measured.

## D-103 — Chef makes a plain folder a git repository when the user agrees
*2026-12-16 · maintainer decision · amends D-100*

- **Context:** a live rehearsal: the user asked for parallel work in a folder that is
  not a repository. Chef offered three agents, started one, was refused the other two
  (D-049: one task per plain folder), and then asked the user to type `git init`, `git
  add .` and `git commit` in a terminal.
- **Options:** (a) keep the terminal commands; (b) Chef makes the repository after the
  user's yes; (c) several tasks in one plain folder.
- **Challenge:** (c) lets tasks take and undo each other's changes. (b) writes the
  user's folder, which D-100 took from Chef.
- **Decision:** (b), as one narrow tool, `make_repository(conversation, consent)`.
  `consent` must be the user's newest message, said in that conversation. It is refused
  in a repository, in or around OpenChef's own files, while a task works in the folder
  or around it, when the folder holds another repository, and over the size limits of
  D-049. What it leaves out (the shadow's excludes, `.env` files, `*.pem`, `*.key`) goes
  to `.git/info/exclude`; no file of the user is written. A failure removes the `.git`
  it made. Chef's role says to mention the limit before it promises parallel work.
- **Consequences:** later tasks there work on branches and need a merge. `openchef undo`
  of an earlier folder task still uses its own shadow. An excluded `.env` is not in
  a task's worktree, as in any repository.

## D-104 — Chef publishes a project to GitHub on the user's word
*2026-12-16 · maintainer decision · completes D-081*

- **Context:** a first-time user asked for a small blog, online. The site was built in
  minutes, then the work stuck: tasks may not push (§8.2), D-081 calls pushing
  "OpenChef's own step, so it is Chef's to start", and Chef had no tool for it. Chef gave
  a task a `verify` that needed a push, the agent met the ban, and the user was asked
  whether to lift a rule they had never heard of.
- **Options:** (a) let tasks push; (b) tell the user the git commands; (c) a narrow tool
  of Chef's.
- **Challenge:** (a) lets any agent send history anywhere and move refs under OpenChef;
  (b) is what the user came to avoid. (c) sends data out of the machine.
- **Decision:** (c), `publish(conversation, consent, name?, public?)`. It pushes the
  branch checked out in the project to `origin`, never by force and never another
  branch. A project without a remote needs a name: the user's signed-in `gh` makes the
  GitHub repository, private unless the user said public. `consent` is a message of the
  user in that conversation that asked for it; unlike `make_repository` it need not be
  the newest, since "put it online" is said before the work that takes a while. A push
  that fails after the repository was made can be repeated. Only merged work is in the
  branch, so only checked work is sent. Step prompts say that OpenChef pushes, so an
  agent leaves it out and does not ask the user about it.
- **Consequences:** a host that builds from the repository (Vercel, Netlify) updates the
  site at each publish. Without `gh`, or signed out, Chef tells the user the one command
  to sign in. Other forges work once the project has a remote.
- **Amended (2026-12-18, #575 item 4):** `publish` takes the task whose work goes out and
  pushes the branch that work landed on (`tasks.base_branch`, D-110), not the branch that
  happens to be checked out: a user who opened another branch meanwhile would have had it
  sent. Work with no task branch (a folder task made a repository by `make_repository`,
  the user's own commits) is published with `branch`, the one the user names, and Chef
  names it in its answer. Exactly one of `task` and `branch` is given; neither or both is
  refused, so `publish` never falls back to the open branch. A task with no branch (a
  detached `HEAD`, a folder, a task from before) is refused with a hint to call again
  with `branch`. Only an existing branch is sent: a name is checked as `refs/heads/<name>`
  exactly, so a revision such as `main~1` is refused.

## D-105 — Agents' questions go to Chef first
*2026-12-16 · maintainer decision · extends D-094*

- **Context:** in the same first-time test a working agent asked the user whether a rule
  of OpenChef's could be lifted. They could not know; Chef could. Permission requests
  already go to Chef first (D-046, D-094), questions did not.
- **Options:** (a) forbid agents to ask; (b) Chef first, the user for what is theirs.
- **Challenge:** (a) makes agents guess where a choice changes the result. (b) lets Chef
  answer something the user wanted to decide.
- **Decision:** (b). While Chef is on and can work, `ask_user` is marked Chef's. Chef
  uses `answer`, or `hand_over` for a choice of taste, money or risk, which makes it the
  user's. One Chef does not settle in its window goes to the user as before. The answer
  is recorded as Chef's. While the user is away nothing changes: questions are still
  answered at once. The digest now gives Chef the whole text of what it decides (up to
  4,000 characters) instead of its first 120.
- **Consequences:** the user is asked less, and in Chef's words. A question may wait for
  Chef's window before the user sees it as theirs; they can answer it at any time. The
  request box also shows what the agent says a command is for, marked as its word.

## D-106 — A judge that fails is replaced, not skipped
*2026-12-16 · maintainer decision · amends D-038, D-042*

- **Context:** in a live pipeline the reviewer of a critical step could not start. The
  round was recorded as skipped and the step was committed unreviewed, with two other
  providers free. Implementers and plan critics already made room for the next agent;
  the reviewer, the arbiter and the integration auditor did not.
- **Options:** (a) skip, as before; (b) stop the task; (c) ask the next independent
  provider.
- **Challenge:** (b) lets a broken CLI hold up work that passed its check. (c) costs
  another turn after an unusable answer.
- **Decision:** (c). A reviewer, arbiter or auditor that cannot start, runs out or gives
  no valid answer is recorded as failed, and the next independent one is asked, within
  the task's debate budget. With nobody left the round is skipped with the last reason,
  as before.

## D-107 — Cursor CLI's date builds run as a confined-only worker
*2026-12-16 · maintainer decision (#482, option B) · amends D-091, D-102, D-087*

- **Context:** Cursor's installer now gives Windows and Linux Cursor CLI 2026.12.10, a
  Node program that differs from the Grok Build of D-091 in everything OpenChef relies
  on. Over ACP (`cursor-agent acp`) it asks before commands but never before edits.
- **Options:** (a) show the build as not supported; (b) drive it over ACP, confined only
  and never as Chef; (c) write `~/.cursor/cli-config.json` so that edits ask.
- **Challenge:** (c) changes a file the user shares with the Cursor IDE. (b) leaves edits
  to the sandbox alone, as D-102 does for a registry agent without an asking mode.
- **Decision:** (b), for the `cursor` runtime. The build is recognised for every session
  by the `index.js` beside the program, not by the configuration: the runtime refuses a
  session outside the sandbox, and the router never picks it for Chef. Grok Build 2.x
  keeps D-091. The login is read from `status`, the plan from `about`; `usage` is a
  prompt on this build and is never run.
- **State:** each task has its own settings and sessions (`CURSOR_CONFIG_DIR`,
  `CURSOR_DATA_DIR` in the task's private folder), and the settings are made again for
  every session, so an agent cannot allow itself commands for the next one. Of the user's
  files a session reads only the login and writes only `~/.cursor/ai-tracking`, whose path
  the CLI does not let us move. The user's Cursor rules, skills and MCP servers are
  therefore not used. This is narrower than the writable list on the issue.
- **Protocol:** tools are known by `kind` and `rawInput`. A refused call, and an edit that
  changed nothing, end as `completed`; OpenChef reports both as errors. Models carry their
  parameters in brackets: the bare id is shown, the full value is sent. The work mode is
  `agent` in every role, so a planner or reviewer is also held by the sandbox only.
- **Measured** (2026.12.10-bbb5732, Windows 11 and Linux with Landlock):
  - Windows: before an edit the CLI resolves the parents of its own protected places, and
    refuses the edit when it cannot. Node opens each directory above a path with
    `SYNCHRONIZE`, so D-087's entry on those directories now carries it as well. It still
    reveals no names. Both login files open in the AppContainer.
  - Linux: without write access to `ai-tracking` the file is edited but the call never
    ends, and the turn hangs until somebody stops it.
- **Consequences:** edits are bounded by the sandbox, not by the permission rules; doctor
  says "decides its own permissions: runs only confined, never as Chef". A build that
  moves `index.js` is reported as unusable until it is measured.

## D-108 — A stuck or spent task goes on: Chef's pick fails over, Chef retries, the user hears
*2026-12-17 · found in a live pipeline run*

- **Context:** since D-097 Chef chooses the model or agent of every task, stored as the
  same pin the user sets. A pin binds hard, so three things stopped working for every
  task started in a conversation: a step whose CLI ran out waited for the reset instead
  of failing over, a stagnating step had no escalation (D-040, "the task is pinned"),
  and `reassign` to another agent was refused. A task that needed attention was beyond
  Chef's tools, and what Chef wrote about it outside `say` reached nobody.
- **Decision:**
  - A task remembers whose choice its pin is (`tasks.chef_pick`). The user's pin binds
    as before. Chef's is where the step starts: when that CLI is spent, reserved, ran
    out on the step or could not start, the router picks as if nothing was pinned. A
    CLI that is only full is waited for. Escalation and `reassign` are free to leave it.
  - Chef's tool `retry`: a task that needs attention or waits for quota goes on from its
    work so far, with the reason it stopped and Chef's instructions, on another agent or
    model when Chef names one. Twice with no step verified in between; after that Chef
    tells the user (2026-12-27: it was twice per task, which a long task used up on steps
    that had nothing to do with each other).
  - When a task stopped or ended and Chef's turn ends without a `say`, the turn's text is
    said in the task's conversation.
  - Chef's texts to agents may be 4000 characters; a reason stays at 500.
  - (later the same day) Planning goes on too: a planner that goes silent, crashes or
    loops hands planning to another CLI as one out of quota does, and Chef's `reassign`
    moves a silent planner at once. Found live: a planner stopped mid-answer, Chef saw
    it after three minutes and its `reassign` was refused.
  - (2026-12-28) A pick that cannot run from the start is said too: `start_task` answers
    who does the work instead and why, and the task's log has it. Found live: Chef told
    the user that Haiku does it while OpenCode did, as Claude's window was nearly used up.
  - (2026-12-28) Only a retry in which an agent finished a turn counts towards the two;
    all of them together end at five. Found live: OpenCode listed two models it could not
    run, both retries went to them, and the task was the user's, who was away.
- **Cost:** a user who names a model in words only (not with the pin) can see the work
  finish on another one when theirs runs out; the failover is shown and reported.

## D-109 — Any working task keeps the machine awake
*2026-12-17 · found in a live run · amends D-050*

- **Context:** only unattended tasks held the machine awake. A user who starts a task and
  leaves the desk without a word came back to an idle-slept Mac: the planner and Chef's
  turn were frozen in the middle for half an hour.
- **Decision:** a task in planning, running or reviewing holds the machine, whoever
  watches. `waiting_quota` still holds it only for an unattended task: a present user's
  laptop should not stay awake for a weekly reset.
- **Cost:** on battery a long task uses more power. Closing the lid still sleeps it.

## D-110 — Work lands on the branch it began on
*2026-12-18 · found in a live run*

- **Context:** `merge` went into whatever branch was open. A user who opened another
  branch while a task ran got the work there, with the commits of the branch it began on,
  and Chef told them it was on main.
- **Decision:** a task remembers the branch that was open when its work began
  (`tasks.base_branch`), and its result goes there. When another branch is open that one
  moves without a file of the user's being touched: a fast-forward, or a merge commit made
  with `git merge-tree` (git 2.38; an older one asks the user to switch). When the branch
  is gone, or HEAD was detached, the open branch is used as before. Every result names the
  branch. The task that resolves a conflict begins on the same branch.
- **Also:** a merge is held up only by uncommitted changes in files the task changed too,
  and by staged changes, over which git does not merge. Any unrelated edit stopped it.
- **Cost:** after a merge the work is not in the open folder when another branch is open;
  Chef says which branch has it.

## D-111 — A changed request stays with the task
*2026-12-18 · found in a live run*

- **Context:** the user changed a requirement while a task ran. Chef's `message` told the
  agent at work, nobody else: the reviewer and the auditor judged correct code by the old
  request and called it a blocker.
- **Decision:** Chef's tool `change_request` adds the change to the task's request, under
  its own heading. The agents at work hear it at once; later steps, reviewers, the arbiter
  and the auditor read it, and are told that it wins over the plan. A task that is over
  refuses it. `message` stays for hints to one attempt.
- **Cost:** steps that were finished are not done again by themselves; the audit of a
  `high` task sees what is missing, otherwise Chef checks the result.

## D-112 — The audit's majors are fixed too
*2026-12-18 · found in a live run · amends D-042*

- **Context:** only blockers got the fix step, but an open major keeps Chef from merging,
  and a finished task cannot be retried: the work was stuck. Blockers stayed open after
  their fix step too.
- **Decision:** blockers and majors go to the one fix step, and are `fixed` once it is
  verified. Nits go to the report.
- **Cost:** a fix turn for audits that find only majors.

## D-113 — Each conversation has its own Chef session
*2026-12-18 · maintainer request after the demo · amends D-089*

- **Context:** one Chef session served every conversation of a project, and moving to
  a project continued its latest conversation. A user who opened a new conversation found
  Chef going on with the old one's work, as if they had never left it.
- **Decision:** as in Claude Code, a conversation is its own. Chef's session serves one
  conversation; a message in another opens a new session, briefed with that
  conversation's own last messages. A turn handles one conversation's messages; the
  others wait for theirs. `set_project` starts a new conversation in the project. The
  project's other conversations' tasks are told as background, marked as not this
  conversation's work: Chef does not continue or report them unasked, and when the user
  says "continue" it names what it sees and asks which. `/resume` and `openchef -c` still
  bring an old conversation back.
- **Cost:** switching between conversations opens a session each time: one short
  briefing more, while the digest of running tasks stays shared.

## D-114 — Chef plans with the user before work starts
*2026-12-18 · maintainer request after the demo*

- **Context:** Chef started a task as soon as a request came in. The maintainer wants it
  to say "let's plan" first, as a colleague would.
- **Decision:** before any work, Chef answers in a few lines: what it understood, how it
  would go about it, how it will be checked, and at most three questions whose answers
  change the work. It starts when the user agrees or answers. A pipeline's step list
  still comes in its box, so Chef does not write one in the chat. It starts at once,
  with one sentence, when the user says to do it directly, for an obvious one-line fix,
  and while the user is away. Questions and lookups are answered right away.
- **Cost:** one exchange more before work. "doğrudan yap" skips it.

## D-115 — Chef's note stays private, and Chef writes the user's language
*2026-12-19 · found in the persona tests · amends D-108*

- **Context:** Chef is told that its text outside `say` is its own note. D-108 showed that
  note to the user when Chef had said nothing, so a beginner who writes Turkish read in
  English: "I'm not telling the user yet". After a daemon restart Chef also reported in
  English, because its new session had not seen what language the user writes.
- **Decision:** the note is never shown. When a task stopped or ended and Chef's turn
  ends without a `say`, Chef is asked once to tell the user; if it is silent again,
  OpenChef says one plain line with the report's command. A task Chef tried again in that
  turn is not over, so nobody is told. A task that ended carries the user's newest
  message in the digest, and Chef writes in that language.
- **Cost:** one Chef turn more when it forgets to report.

## D-116 — Taking a change back is git's work, not an agent's
*2026-12-19 · found in the persona tests · extends D-049, D-078*

- **Context:** "Take it back" under a finished task made Chef start a task that undoes the
  change by hand. In two of three live tries the first agent changed nothing (its own
  approval refused the command, or it left the file alone), and a second task was needed:
  about a minute and an agent's quota for something git does exactly.
- **Decision:** Chef has a tool, `take_back(task, consent, reason)`. For a merged git task
  a commit on top of the task's own holds the files as they were before it, and is merged
  like any other (`Repo::take_back`): later work stays, nothing is rewritten. The commit
  carries the trailer `OpenChef-Taken-Back: <task>`, so the task counts as not merged and
  can come in again. A folder task goes through the existing undo.
- **Limits:** only on the user's newest message in the task's conversation. It is refused,
  with nothing changed, when later work changed the same lines, the user has uncommitted
  edits in those files, or other commits stand between the task's own. Then Chef starts a
  task as before.
- **Cost:** no check runs on the result; Chef is told so and tells the user.

## D-117 — A path in a command that cannot be checked is asked, not refused
*2026-12-19 · maintainer decision on #586 · extends D-072, D-084*

- **Context:** OpenChef refused a command at once when a path it read from the command
  could not be resolved (Windows: `os error 123`). On Windows each word was also read
  with `\` as a separator, and for Codex's `powershell -Command "…"` that reading was the
  whole script with the outer shell's `\"` kept. Codex's `Add-Content …; findstr /C:\"…\"`
  was refused three times in a millisecond: no approval, no event, and Codex only heard
  "rejected by user".
- **Decision:** a path a command names that OpenChef cannot check makes the command an
  ask, with the rule `invariant: workspace`, so it is always the user's: no mode or Chef
  allows it, dontAsk refuses it, and while away it is deferred or refused as any other
  critical request. It stays refused when the path, as written, is OpenChef's own or
  matches a deny rule. A path that resolves and lies outside the workspace keeps its
  verdict, and a file tool's path that cannot be checked is still refused. A PowerShell
  script that splits (D-072) is judged command by command in its own syntax, so its
  words are not read again as paths. Every policy refusal also leaves a notice on the
  task with the request and the reason.
- **Cost:** a command OpenChef misreads asks the user once more instead of failing
  silently.

## D-118 — A question Chef put to the user stays theirs
*2026-12-19 · maintainer · #629, #625 · extends D-108, amends #487*

- **Context:** Chef asked the user to choose how a stopped task goes on. After a daemon
  restart its new session saw only a task that needs attention, cancelled it and started
  another. Nothing recorded that the question was open. Separately, a question about a
  task, asked in another conversation, was answered in the task's own one.
- **Decision:** Chef's latest message about a task that offers answers, or asks with a `?`
  (two questions in one message have no answers to pick from), is an open question until
  the user writes in its conversation. The digest and `task_status` carry it as
  `asked_user`, so a new session knows it. While it is open, `cancel`, `retry`, `reassign`
  and `change_request` on that task are refused; a user message written since in another
  conversation, named as `consent`, opens them, and so does Away, where Chef decides for
  the user. What Chef says about a task goes to the conversation it names when that is
  where the user wrote this turn; the news that a task stopped or ended still goes to the
  task's own conversation.
- **Cost:** a courtesy question about a task ("anything else?") also holds it until the user
  writes; a request put without a `?` and without answers is not recorded as open.

## D-119 — Chef can replace a check that cannot run
*2026-12-19 · maintainer · #627 · extends D-108*

- **Context:** Chef gave a task `pytest` as its check in a project that uses `unittest`.
  The work was fine, the check could not run, and the only way out was to cancel the task
  and do the work again.
- **Decision:** `retry` takes `verify`: it replaces the command the task stopped on, on the
  step and on the task, and the work so far is kept. Only for a task Chef started: the
  user's own check is theirs. It cannot be empty, it counts as one of the two retries, and
  the report shows the new command.
- **Cost:** Chef could name an easier check; the tool text forbids it and the decision is
  on the task for the user to see.

## D-120 — A turn's account failure stands on the CLIs screen until a turn works
*2026-12-19 · maintainer decision on #238 · #593, #594 · extends D-095*

- **Context:** a Codex task failed with "Your access token could not be refreshed", yet the
  CLIs screen said "Signed in": `codex login status` reads only the stored login. Qwen Code
  passed its ACP handshake while every prompt failed with "404 This model is unavailable
  for free", which OpenChef read as a rate limit. Cursor's "Upgrade your plan to continue"
  was reported as "not logged in", though signing in again cannot help.
- **Decision:** a new failure kind, `not_in_plan`: the account's plan does not include
  the model (Cursor's answer; ACP errors that say "unavailable for free", "membership
  required" or "upgrade your plan"). The task needs attention with "the account's plan
  does not include the model …; choose another model …", not "not logged in". The daemon
  keeps each CLI's last `auth` failure and each model's last `not_in_plan` failure, and
  `clis/check` returns them in `failed`: the CLIs screen shows them, in the CLI's words,
  over "Signed in". No check clears one, since the checks passed in both cases; a turn on
  the CLI that works clears its login failure and the plan failure of the model it ran.
- **Cost:** the record lives in the daemon's memory: a restart forgets it until the next
  failed turn. A task model chosen over the agent's own (D-092) is recorded under the
  agent's model. Chef's own turns do not feed it.

## D-121 — `/model` offers each CLI's own models; an agent with no model runs its CLI's pin
*2026-12-19 · maintainer decision on #563 · extends D-045, D-092, D-097*

- **Context:** `/model` offered only the models the configured agents name. `init` writes
  Codex's agent without a model, so its row had nothing to pin but `auto`, though
  `codex debug models` lists the current ones. A pin also bound only to an agent naming
  that model, so a listed one would have shown `⊘`.
- **Decision:** `settings/get` adds `listed`, row by row: what each row's CLI lists, from
  the catalog Chef's `list_models` reads (D-092). It never waits for a CLI: a list not
  read yet says `reading the list…` while one read runs in the background, and a failed
  read is kept too (for five minutes since 2026-12-28; before, as long as a listing, an
  hour), so it is not read again on every call.
  Chef's row lists nothing, and the ACP row says each ACP agent lists its own models.
  A runtime's agent with no `model` runs any model its row pins, as it runs Chef's pick;
  an agent that names another model stays out. `settings/set` accepts a listed model
  when such an agent exists, and `config.toml` accepts a pin for a runtime that has one.
- **Cost:** a pin in `config.toml` for a model-less agent is not checked against the CLI's
  list when the file loads (that would run the CLI); a model the CLI does not have fails
  at the first turn.

## D-122 — A message the daemon stopped on is answered by the next one
*2026-12-20 · maintainer · extends D-062*

- **Context:** the user's messages waited for Chef in memory only. A daemon stopped, updated
  or killed while Chef was thinking left the message in the conversation for good, with no
  answer and no note.
- **Decision:** at its start the daemon hands Chef every user message of the last day with
  nothing of Chef's after it in its conversation, before anything new. Chef is told that
  it may have started the work already and to look at the tasks first: the stopped turn's
  calls are not known to the new process.
  OpenChef's own lines in Chef's name (it waits for quota, it keeps failing) are marked
  in the store and answer nothing.
- **Cost:** an answer given in a conversation counts for every message before it there.
- **Note (2026-12-28):** what Chef heard of its tasks was in memory only too. In a trial a
  task was done 15 s before the daemon was killed: the next Chef never merged it and told
  the user that all the work was in. At its start the daemon now also hands Chef the tasks
  that ended or stopped in the last day with nothing of Chef's after it in their
  conversation. The same limit holds: whatever Chef said there later counts for them.

## D-123 — A change another task brought in after a conflict counts as merged
*2026-12-20 · maintainer · extends D-110*

- **Context:** found live. A merge conflicted, Chef's second task combined the
  change and was merged, and the first task's report still said `openchef merge <task>`.
  Doing so conflicted again.
- **Decision:** the second task records whose change it brings in (`tasks.combines`). The
  first one's report names the branch and the task that brought it in, Chef sees the same,
  and merging it again is refused with that answer. Once the second task is taken back, the
  first is unmerged again.
- **Cost:** `gc` still keeps the first task's worktree: an agent carried the change over, so
  the original stays until the user removes it. Conflicts settled before this have no link.

## D-124 — A rate-limited agent that did nothing yet hands over after one wait
*2026-12-20 · maintainer · refines architecture §7.2*

- **Context:** found live. Cursor answered "Rate limited" to the first message. The step
  waited 30, 60 and 120 s in the same session before another agent got it, although one
  was free the whole time.
- **Decision:** the same session waits out a rate limit because its context is worth it.
  When the attempt has changed no file and an agent on another pool can take the step now,
  one wait is enough; then the step fails over. The pool rests for `max_backoff` (5 min)
  when the CLI names no reset, not the hour of a spent quota.
- **Cost:** an agent that only read files so far loses that reading.

## D-125 — "Ask me first" holds with merge = auto
*2026-12-20 · maintainer · extends D-061*

- **Context:** found live. The user ended a request with "ask me when it is done", Chef
  promised to, and then merged: `merge = auto` let it, and nothing held the promise.
- **Decision:** `start_task` takes `ask_first`, kept with the task. `merge_task` then needs
  the user's consent as with `merge = ask`. The task that settles such a task's conflict
  does not ask again: the user said yes to that change.
- **Cost:** Chef has to set it, from the user's words. A wish said only after the start is
  Chef's to remember.

## D-126 — Chef changes the project itself, and its change can be taken back
*2026-12-21 · maintainer · replaces D-100's read-only rule*

- **Context:** the user wanted Chef to work as Claude Code does: a one-line fix or a quick
  test run as a task cost a worktree, an agent and minutes.
- **Decision:** Chef edits files and runs commands in the conversation's project under the
  mode the user chose there, with the deny rules, OpenChef's private files and the system
  paths as for any worker. In a git project it writes the open checkout, as Claude Code
  does. Small things (a few lines, one or two files, a quick command) Chef does itself;
  bigger, multi-step, parallel or reviewed work stays a task. While the user is away Chef
  only reads and starts tasks, which run in the sandbox. Before Chef's first change in a
  turn OpenChef keeps a copy of the folder in a shadow of its own (D-049);
  `undo_chef_change` puts the folder back to it, keeping what it held just then. A folder
  OpenChef cannot copy (a home or root folder, one too big) gets no direct change: Chef
  starts a task.
- **Cost:** Chef's own change has no worktree, check or review, and in a git project it can
  meet a running task's merge. Only Chef's last changing turn per folder can be taken back,
  and that takes back later edits there too (kept aside).

## D-127 — Chef commits its own change with the user's yes
*2026-12-22 · lead · extends D-126*

- **Context:** found live. Chef fixed a typo in the open checkout while a task changed the
  same file. The merge then refused, rightly, because of the uncommitted edit. Chef's
  `git commit` is refused (OpenChef owns git history), so it told the user to commit by
  hand: a user who does not know git was stuck on Chef's own edit.
- **Options:** (a) let Chef run `git commit`; (b) commit Chef's edits before every merge;
  (c) one narrow tool.
- **Decision:** (c), `commit_changes(conversation, files, text, consent)`. It commits
  exactly the named files on the open branch, on the user's newest message in that
  conversation, as `make_repository`. (a) opens every form of `commit` (`--amend`, `-a`);
  (b) commits edits of the user nobody asked about.
- **Also:** `undo_chef_change` refuses when the project got commits since the copy was
  kept: putting it back would take a merged task's files out of the checkout. Chef then
  edits its change back.
- **Cost:** a file with both Chef's and the user's edits is committed whole; Chef has to
  say so first.

## D-128 — Usage is asked of the CLIs, and OpenChef touches no login
*2026-12-23 · lead · replaces D-025's probes and the consent question*

- **Context:** the Claude and ChatGPT probes read the OAuth token a CLI had stored and
  called undocumented endpoints with it, on by default. Read before the release:
  Anthropic does not let third-party developers collect, store or intermediate Claude.ai
  credentials or session tokens
  ([legal and compliance](https://code.claude.com/docs/en/legal-and-compliance)), and
  Google forbids using Antigravity's credentials in other software while it allows running
  its unmodified CLI from another tool ([terms](https://antigravity.google/terms)). A user
  could lose an account over a percentage on a screen.
- **Decision:** each CLI is asked with its own command: `claude -p /usage`, Codex's
  `account/rateLimits/read`, `agy usage --json`. None spends tokens. All code that read
  logins is gone, and with it the HTTP client. `init` asks nothing about probes any more:
  the risk it explained no longer exists. The switches stay.
- **Cost:** Claude's answer is text for people. A changed text turns the probe off
  (§10.2); the limits then come from the agents' own streams, which Chef's sessions send
  all the time. A probe starts a process: 1 to 2 s for Claude and Codex.

## D-129 — A confined Claude on Windows runs its commands with PowerShell
*2026-12-23 · lead · #680 · extends D-072, D-051*

- **Context:** Claude's `Bash` tool runs Git Bash, which cannot start in an AppContainer
  (#505). OpenChef offered no other shell, so a Claude task in the sandbox, and with it
  `away`, could not run any command on Windows.
- **Options:** (a) Claude's `PowerShell` tool in place of `Bash`; (b) refuse Claude in the
  sandbox on Windows, as agy; (c) document the gap.
- **Decision:** (a), only for a confined session on Windows. The adapter turns every
  `PowerShell` call into a `Bash` call of `powershell.exe -Command '<script>'` before
  anything else sees it, so D-072 judges the script: deny rules, invariants, risk classes
  and approvals have one way in. `'` is quoted as `'\''`, which carries any script over
  unchanged; Claude gets its own script back.
- **Every call asks OpenChef:** the session has an `ask` rule for the whole tool. Without
  it `acceptEdits` lets Claude run `Remove-Item` and `Set-Content` by itself. In `dontAsk`,
  where asking means refusing, Claude decides by itself, as for `Bash`.
- **Deny rules reach Claude too:** each `Bash(…)` deny rule is also passed as
  `PowerShell(…)`. Claude knows the aliases (`rm`, `del` for `Remove-Item`) and reads
  scripts that D-072 does not split. `CLAUDE_CODE_USE_POWERSHELL_TOOL=1` is needed: a
  deny rule for any `Bash` command otherwise turns the tool off.
- **Exit codes:** Claude starts PowerShell through a launcher of its own, and in an
  AppContainer that launcher ends every command with 5, so an agent could not tell a
  passing test from a failing one. `CLAUDE_CODE_DISABLE_WINDOWS_SHELL_LAUNCHER=1` gives
  the command's own code back (measured on Windows 11 with 2.1.357). The variable is not
  documented: when a later Claude Code drops it, the 5 comes back.
- **An older Claude Code:** when the session's tool list has no `PowerShell`, the turn stops
  at once with the advice to run `claude update`.
- **Also:** a deny or ask rule whose program has capitals (`Bash(Remove-Item:*)`) covers
  the command in any case where file names ignore case, and white space such as U+00A0,
  which PowerShell takes as a separator, makes a script known only at run time.

## D-130 — `/model` applies every change at once and shows the column in use
*2026-12-23 · lead · from the user's first hour with v0.1.0 · changes D-045*

- **Context:** the user could not change a model. Enter on a cell applied the unchanged
  matrix ("applied until the daemon stops") instead of opening the models, which only `m`
  did. They stood in `balanced` while every pool ran in `economy` (`auto` on entry
  plans), and nothing said so. ← on `profile` and `selection` went forward, like →.
- **Options:** (a) better help texts; (b) enter opens the models, every change is applied
  and saved by itself, as in `/quick`; (c) one model list as in Claude Code, no matrix.
- **Challenge:** (b) drops the try-out until the daemon stops. Nobody asked for it, and
  picking the old value again undoes a change as fast. (c) loses the profiles.
- **Decision:** (b). `settings/get` also names the column each row runs in (`active`):
  `●` marks it, the cursor starts there, and a pin in another column says that it waits.
  ← goes back, → forward. `m` stays as a second key for enter.
- **Chef's pin wins:** a model chosen for Chef lost to a stronger agent whose pool runs in
  another column, where the pin does not apply (an ACP agent has no plan, so `balanced`).
  Chef's choice now ranks before the tier.
- **Consequences:** the API keeps `persist: false`; the TUI no longer sends it. An answer
  that does not hold the newest choices is ignored: the one to the last change follows.

## D-131 — The user turns a CLI on and off in `/clis`
*2026-12-23 · lead · user's request ("I do not want agy used now")*

- **Context:** the only ways to rest a subscription were to delete its agents from
  `config.toml` or to pin every task.
- **Options:** (a) a switch per pool; (b) per agent; (c) per CLI, as `[clis] off`.
- **Challenge:** (c) turns off every pool of a CLI at once, also OpenCode's own providers.
  That is what the user names ("agy"), and it is what `/clis` lists; (a) and (b) need a new
  screen and more choices.
- **Decision:** (c). `space` or a click in `/clis` writes `[clis] off` and applies at once.
  The router refuses the CLI's agents in the one place every choice passes: steps, reviews,
  council, pins, Chef and its successor. What runs finishes.
- **Consequences:** a task the user pinned to the CLI needs attention with the reason, and
  does not wait for a quota reset. Chef's own pick moves to another CLI (D-108). Chef leaves
  its CLI before its next turn, after a last summary for its successor; with no CLI left it
  says why and answers once one is on. The quota of a CLI that is off is still read.

## D-132 — An update replaces the daemon that still runs
*2026-12-23 · lead · found while testing the first update, 0.1.0 to 0.1.1*

- **Context:** the daemon outlives the terminal, so after an update the new program talked
  to the old daemon. New screens showed wrong things (`/clis` said a CLI was not set up),
  and fixes in the daemon did not apply. `brew` also deletes the old program that daemon
  starts its helpers from.
- **Options:** (a) tell the user to run `openchef daemon stop`; (b) replace the daemon when
  OpenChef opens; (c) let the daemon notice that its program changed and restart itself.
- **Challenge:** (b) can cut a turn short. (c) needs the old daemon to know how, and 0.1.0
  does not.
- **Decision:** (b), only for a daemon of an earlier release on which no task and no Chef
  turn works. Otherwise it stays and the TUI says so. Commands that start work do the same;
  commands that only read leave it alone.
- **Consequences:** an older program never replaces a newer daemon, so two installed
  versions do not take turns. Tasks that wait (quota, approval, attention) continue on the
  new daemon as after any restart.

## D-133 — Chef is the user's own Claude Code; the other CLIs are its subagents
*2026-12-24 · maintainer · amends D-006 and D-126*

- **Context:** "it does not work as well as Claude Code." On one job with twelve hidden
  checks both scored 12, in 110 s and 119 s, so code was not the gap. Chef's session was:
  `--restricted` (D-006) left out the user's connectors, skills, web tools and own
  `CLAUDE.md`. Publishing a site took twenty messages, while the user's Vercel connector
  sat unused. No Claude session was told of the project's `CLAUDE.md` or `AGENTS.md`
  either. Chef's role told it to keep its own work light, at medium effort, and a turn of
  more than ten minutes was cut.
- **Options:** (a) allow connectors one by one in `config.toml`; (b) the user's own setup
  for Chef; (c) the same for every worker too.
- **Challenge:** Chef reads text other agents wrote, so an open connector is a way out for
  data. The user's allow rules and hooks also run before OpenChef sees a request.
- **Decision:** (b). `--setting-sources user` keeps a repository's settings, hooks and MCP
  servers out. Ask rules on commands, edits, web tools and `mcp__*` beat the user's allow
  rules, so mode, away and undo hold (tried live with Claude Code 2.1.352). Tools that act
  after or outside the turn, and `Task`, stay out. Chef does in one go what one agent does
  best, splits the rest over the other CLIs without being asked, reads each result, and
  sends back what is missing. It thinks at `high`. A turn ends after twenty silent
  minutes, not after ten in all. A user's message answered without `say` gets the turn's
  final text (GPT did this right after a takeover, and the user waited for nothing), and
  `openchef chat` prints what Chef says until its turn ends.
- **Consequences:** more tokens per Chef session (about 30 000 instead of 9 000 at its
  start with many plugins). The user's hooks run in Chef's session. Chef on another CLI
  keeps that CLI's setup as before.

## D-134 — Chef hears you while it works, and `esc` stops it
*2026-12-24 · maintainer · amends D-046 and D-113*

- **Context:** since D-133 a Chef turn can last many minutes. What the user wrote meanwhile
  waited for its end, as did a worker's request for Chef; a wrong turn could not be
  stopped, and the screen said only `thinking`. In Claude Code all three work.
- **Options:** (a) stop the turn on each new message and start again; (b) add the message
  to the turn under way; (c) a second Chef session beside the busy one.
- **Challenge:** (a) throws work away. (c) puts two Chefs in one folder. (b) needs the CLI:
  Claude Code reads a line at its next tool boundary and Codex has `turn/steer`; ACP agents
  have neither. A message can also cross with the model's last words.
- **Decision:** (b). A message in the same conversation, and any request that waits for
  Chef, joins the turn. The CLI confirms what the model read; a message that Chef read but
  did not answer, or that a failed turn had read, is told again in the next turn. On ACP
  agents it waits as before. `esc` on an idle input (`chef/interrupt`) stops the turn, not
  the session or the tasks: Chef says "Stopped." and learns it in its next turn. The line
  under the conversation names Chef's last tool call, or says that it waits for the user.
- **Consequences:** a message in another conversation still waits for the turn to end, as
  one Chef turn runs at a time. Chef cannot read anything while one long command runs.

## D-135 — Chef may use Claude's own subagents and learns of the project's skills
*2026-12-24 · maintainer · amends D-133*

- **Context:** "is anything of the model I chose still closed?" Two things were: Claude's
  own subagents, and the skills a repository keeps in `.claude/skills`, which
  `--setting-sources user` leaves out.
- **Options:** (a) load the project's settings too; (b) name its skills to Chef, which reads
  them as files; and for subagents (c) leave them closed, as the other CLIs are the workers;
  (d) open them.
- **Challenge:** (a) also runs the repository's hooks and starts its `.mcp.json` servers with
  no question (tried with Claude Code 2.1.352), so cloning a project would run its code. A
  background subagent works on after the turn ended, when nobody hears its requests.
- **Decision:** (b) and (d). Subagents run inside the turn only
  (`CLAUDE_CODE_DISABLE_BACKGROUND_TASKS=1`), several at once; their requests come to
  OpenChef as Chef's own do. They are for looking around and small parts; work to be checked
  or reviewed still goes to the other CLIs as tasks.
- **Consequences:** up to 40 skills are named. A project's hooks, agents and MCP servers stay
  closed until there is a way for the user to trust a project.

## D-136 — While the user is away no permission box opens
*2026-12-24 · maintainer · amends D-079, D-089, D-100 and D-126*

- **Context:** "when away is on, permissions should not come to the screen, Chef should
  approve." A request that was already waiting stayed on screen after `/away`, an agent's
  question ignored the switch, and Chef itself could only read, so its own work stopped.
- **Options:** (a) hide the boxes in the TUI only; (b) settle them in the daemon.
- **Challenge:** hidden requests would wait until they expire. And no person sees what Chef
  runs on the host while it reads text that other agents wrote.
- **Decision:** (b). Turning the switch on withdraws what waits and decides it the away way:
  routine at once, critical by Chef, else deferred. Chef's own requests run under the user's
  mode and are recorded on the conversation. Refused and left for the user: their `ask`
  rules and `critical` classes, `sudo`, system and private paths, files that run commands by
  themselves, and connectors not allowed for good. Deny rules, the invariants, `plan` mode
  and the undo copy hold as before.
- **Consequences:** Chef can install packages or call the network on the host while nobody
  watches; security.md says so. Its refused requests are not in `openchef deferred`, which
  holds tasks' requests only: Chef tells the user what waits.

## D-137 — A done task says what it left open
*2026-12-24 · maintainer · closes #679*

- **Context:** `done` means that the agents ended and the checks passed. A task whose agent
  could not make its edit, and one whose result lacks what was asked, looked the same as a
  good one. Chef's role said "not done, whatever its status says", but only Chef knew.
- **Options:** (a) a new status; (b) a note beside `done`.
- **Challenge:** the status drives merging, undo, clean-up and clients of older versions, and
  a task that only looks something up is rightly done without a change (#238).
- **Decision:** (b), in the reason a stopped task already has. OpenChef writes `changed no
  file`; Chef writes `goal not reached: …` with the new tool `goal_missed`, after it read the
  result. Status, report, the task list, the home screen and the notification show it. A
  deferred request finished later clears it.
- **Consequences:** only Chef's judgement tells a missed goal, so a task nobody hears about
  through Chef shows at most `changed no file`. A follow-up task that brings the missing part
  does not clear the note of the first.

## D-138 — What changes the next command, and which files a command names
*2026-12-25 · maintainer · audit of 2026-12-25*

- **Context:** a command line is judged command by command. Some lines changed what a later
  command does, or where it runs, without the judgement seeing it, and an allow rule for a
  command hid the files it names from the user's own deny rules.
- **Options:** (a) more programs and forms on a list of dangerous ones; (b) treat what
  OpenChef cannot follow as known only at run time, and check named files whatever rule
  allows the command.
- **Challenge:** (b) asks more often. An unknown word that is no file must not make a request
  the user's while they are away.
- **Decision:** (b).
  - An assignment on its own, a loop variable, arithmetic that assigns and `printf -v` make
    the line ask. `env -C dir` does too, and `dir` is checked as a file.
  - A file of the project named like a shell or a wrapper (`./env`) is not that program.
  - Deny rules, the user's ask rules for files and OpenChef's own files hold also under an
    allow rule for the command.
  - What stays the user's while they are away is looked for from every folder the line may run
    in, and for a program without a table each argument counts as a possible path. Such a
    guess only leaves the request to the user; it never refuses.
  - The folder an agent CLI says it runs a command in counts like a `cd` at the start.
  - "Don't ask again" for a file change is stored as `Edit(./**)`, the project, and outside it
    as that one file. A plain `Edit` in a settings file still allows every file.
- **Consequences:** rules stored before this keep their reach: a project whose
  `settings.local.toml` holds a plain `Edit` allows edits everywhere in a folder task until
  the user changes it.

## D-139 — Undo, merge and clean-up touch only OpenChef's own work
*2026-12-25 · maintainer · audit of 2026-12-25*

- **Context:** taking Chef's change back put the whole folder back, with what the user did
  since. Undo of a cancelled folder task took later tasks' files out. A merge wrote over a
  file of the user that git ignores. Clean-up removed worktrees with uncommitted work after
  30 days. A restore removed files that `.gitignore` hid until the change.
- **Options:** (a) keep a copy and print how to get it back, as before; (b) change only what
  the turn or task changed, and refuse where that cannot be told apart.
- **Challenge:** (b) refuses more often, and a copy per turn costs a commit in the shadow.
- **Decision:** (b); the copy and the printed command stay as the second net.
  - Chef's copy is taken before its first change in a turn and again when the turn ends,
    whoever started the turn. A take back restores the files that differ between the two. It
    refuses, naming them, when one of them changed since. A turn that changed nothing leaves
    the turn before as the one to take back.
  - A repository inside the folder (a submodule) is left out of Chef's copy instead of
    stopping Chef. A folder too big for a copy is measured again at the next change.
  - `openchef undo` refuses while a later task works in the folder or has left work there.
  - A merge refuses when the task adds a file the project has and git does not track.
  - `openchef gc` keeps a worktree that holds work no commit has, and says so.
  - A step that made a git repository inside its worktree waits for the user: git would
    commit an empty link in place of the files.
  - No hook of the project runs and no commit is signed in anything OpenChef runs, merges and
    new worktrees included; `git push` alone runs the user's hooks (Git LFS needs them).
  - A new repository leaves `build/`, `dist/` and `target/` out only at the top and only
    beside the manifest of the tool that writes them.
- **Consequences:** a worktree of a failed task stays until its folder is deleted by hand.
  What Chef changes inside a submodule cannot be taken back by OpenChef.

## D-140 — What an agent can write never decides for the user
*2026-12-25 · maintainer · audit of 2026-12-25*

- **Context:** some things a confined agent may write were read by OpenChef, or by a later
  session outside the sandbox, as if the user had written them.
- **Options:** (a) forbid the writes; (b) stop trusting what was written.
- **Challenge:** a git worktree needs its own index and `HEAD` writable, so (a) breaks git
  inside the sandbox on Linux.
- **Decision:** (a) for an agent CLI's settings, (b) for the rest.
  - OpenChef points a task worktree's `HEAD` back at the task's branch before it commits,
    resets, rebases or shows a diff, so the user's branch never moves.
  - The review diff names a new link and reads regular files only, up to its limit.
  - On macOS a directory that holds a protected file cannot be moved or made as a link. The
    settings of agy's confined sessions are protected as well.
  - A verification command the user's own ask rule names, or that reaches a file their rules
    refuse, does not run, also when it is routine or the user took full responsibility.
  - A plan whose check Chef replaces no longer counts as approved by the user.
  - The raw protocol logs keep the names in an MCP server's environment, not the values.
  - Codex's approval requests from before its thread API are refused as unknown: OpenChef
    never opens such a session, and the old form was judged without its command.
- **Consequences:** an ask rule on a test command stops a task whose check it names, until
  the user runs it or changes the rule. `bypassPermissions` in a folder task on the host is
  bounded only by deny rules and the invariants; the documentation says so now.

## D-141 — Chef loses nothing between turns, and "away" means the same everywhere
*2026-12-25 · maintainer · audit of 2026-12-25*

- **Context:** Chef's loop kept what starts a turn, what it answered and its summary for all
  conversations together, and dropped them when a turn failed or no session could open. Some
  paths did not know that the user is away.
- **Options:** (a) one Chef session per conversation; (b) one session, with its bookkeeping
  per conversation.
- **Challenge:** (a) also lets a long turn in one conversation not block another. It costs a
  context per conversation on the user's quota, and the turns would still wait for the same
  pool. It stays open as its own decision.
- **Decision:** (b), and one rule per question:
  - What starts a turn is given back when the turn fails: messages, ended tasks, notes. A
    heartbeat is not: the next one comes by itself.
  - A `say` answers the messages and the task ends of its own conversation only. A summary
    leaves with the conversation it was written in.
  - The choices a user makes for a conversation live in the store, so a restart and a move
    to another folder keep them.
  - While the user is away nothing Chef allows is held for them, a request it leaves
    undecided moves the task into the sandbox and keeps the attempt that asked, and Chef
    approves the plans of its own tasks too.
  - A pool paid per use is kept for when the user is back also for reviewers and for an
    agent Chef names. The user's `/model` pin holds for reviewers.
  - A question a CLI asks with `openchef ask` goes to Chef first, as D-105 says.
  - "Don't ask again" is offered only where it works: not where the user's ask rule asks.
  - Budget windows are counted from the recorded spending at every start and not stored, so
    a raised budget counts at once.
- **Consequences:** a turn that keeps failing meets the same triggers again, after a pause
  that doubles from 2 seconds to a minute, as messages already did. A long turn still blocks
  the other conversations.

## D-142 — A deferred request belongs to its task until it is settled
*2026-12-25 · maintainer · audit of 2026-12-25*

- **Context:** the user may approve a deferred request days later. By then the task can be
  merged, pruned or stopped at another step, and another task can work in its folder. The
  code treated the task as over: the late work counted as merged and could be removed
  unmerged, it swallowed another step's edits, and the prune took the worktree it needs.
- **Options:** (a) let deferred requests expire with the task's end or merge; (b) keep the
  task able to finish them, and make each later action look at the task's branch.
- **Challenge:** (a) is simpler, but the queue exists so that nobody has to decide at night;
  a request that disappears by itself is work lost without a word.
- **Decision:** (b).
  - A task is merged when the target holds its commit **and** the task's branch has nothing
    newer: the same files, or a branch tip older than the merge. When it cannot be told,
    it is not merged: nothing is removed. A second merge brings only the new part.
  - A deferred turn of a finished step sets a later step's unfinished edits aside as a patch
    and puts them back. A patch that no longer fits is kept as a file and said.
  - A folder task claims its folder again before the turn.
  - A task with a deferred request is not pruned.
  - A task that stopped before it had a plan refuses the approval and says to retry it.
- **Also decided, on restarts and saves:** what an audit found is stored before the audit
  counts as finished; a verified step's attempt left running is ended at the next start; an
  escalation turn out of quota hands the step over as any other turn does; an agent the
  user pinned stays the user's pin when Chef names it again; the writers of `config.toml`
  wait for each other, and the configuration in force follows a saved `/model`.
- **Consequences:** a task can show "not merged" again after a deferred turn. A deferred
  request nobody answers keeps its worktree on disk; `openchef deferred` lists it.

## D-143 — A plan put aside by typing comes back
*2026-12-25 · maintainer · amends D-047 for plans*

- **Context:** in a live run the user wrote one more wish while a plan's box was open. The
  box stepped aside (D-047) and never returned, no count named it, and `openchef approvals`
  said that nothing waits. The task stood still for 21 minutes.
- **Options:** (a) name the waiting plan on the status line, as requests are; (b) let the
  box open again once the input is empty; (c) the same for requests.
- **Challenge:** (a) alone leaves a stopped task to one line at the bottom. (c) brings a box
  back after every message, and a message that begins with a digit would answer it: for a
  request that can allow a command, for a plan it starts work in the task's own worktree.
- **Decision:** (a) and (b). `esc` still puts a plan away until `/plan`. `/approvals` opens
  the waiting plan when no request waits, and `openchef approvals` names it.
- **Consequences:** a request still waits behind its count and its card after a letter.

## D-144 — Routine PowerShell habits, and PowerShell words that mislead the rules
*2026-12-23 · İbo · #683 · extends D-072, D-129*

- **Context:** in the live check of #681 a confined Claude on Windows sent five kinds of
  harmless calls to Chef, each at the price of a turn. Measuring how Windows PowerShell 5.1
  passes words also showed two ways around D-072.
- **Decision, what is routine now:** `Format-Table` (`ft`) and `findstr` read, as
  `Sort-Object` and `grep` do. `Set-Content` is judged as a write to the files it names,
  as `cp` is: routine for an unattended task inside the worktree, asked otherwise.
  `$LASTEXITCODE` may stand in what `Write-Output` and `echo` print.
- **Not included:** `$LASTEXITCODE` anywhere else, because it is empty before the first
  program ran and could shape a path (`.$LASTEXITCODE./x`); `findstr` with `/F`, `/G`,
  `/D`, `/S`, an option written with `-`, or a wildcard; `cmd /c`.
- **Words that mislead:** a script with one of these is known only at run time now.
  - `Get-Content a.txt,'-encoding',../x` names three files, but the tables took
    `-encoding` for a parameter and `../x` for its value. A quoted word or an array
    element that starts with `-` is never a parameter.
  - `rg 'x" --pre=evil "y'` reaches `rg` with the option `--pre=evil`: 5.1 does not escape
    a `"` inside a word. It also drops empty words, and a word with white space that ends
    in `\` swallows the next one.
  - An unquoted `.` ends a parameter: `rg -m1./../x y` reaches `rg` as `-m1` and `./../x`,
    and `Get-Content -Path./../x` reads the file. `--long` options stay whole.
- **Consequences:** a cmdlet's quoted value that starts with `-` asks (`-Pattern '-foo'`),
  except the `-Value` of `Set-Content`. A text given to `Set-Content` without `-Value` is
  checked as a path too, so one that looks like a path outside asks.

## D-145 — The Windows sandbox is prepared before the agent starts
*2026-12-27 · İbo · #717 · amends D-051*

- **Context:** the helper writes an ACE to every file below the paths of a task, then starts
  the CLI. Claude's 15 s start limit measured both. A walk that is cut off is done again
  from the start by the next session, so one that needs more than 15 s could never end.
- **Options:** (a) open the paths in a step of its own before the CLI starts; (b) a longer
  start limit for sandboxed sessions; (c) leave it until somebody meets it.
- **Challenge:** (b) only moves the limit, and a CLI that really hangs is noticed later.
- **Decision:** (a). The engine asks whether an ACE is missing, and if so runs the helper
  with `--prepare` and waits for it. The step has no time limit; stopping the task kills
  it. After 2 seconds the task says that the sandbox is being prepared.
- **Consequences:** the helper still opens what is missing when it starts the CLI, for
  files that appeared in between. A path counts as open when its root has the ACE, because
  Windows writes the root last (measured on Windows 11; a test holds it).

## D-146 — Chef's memory: lessons are kept, the rest is read from history
*2026-12-28 · maintainer · #334 phase 1*

- **Context:** every new session of Chef and every planner started from nothing: which
  command tests this project, which agent fails at what, what the user always refuses.
- **Options:** (a) a dependency such as claude-mem; (b) own tables for notes, an agent
  scorecard and the user's habits, written while tasks run; (c) a table for the lessons
  only, and queries over the attempts, findings and requests that the store keeps anyway.
- **Challenge:** (b) was built first. Its scorecard counted quota failovers, daemon restarts
  and CLIs that never started as failures of the agent, was read only at the daemon's start,
  and put an agent without a record behind one with a good one. A second copy of the
  history also has to be written at every place where an attempt or a task can end.
- **Decision:** (c), as architecture §7.6 describes.
  - A lesson is built from facts in the store. The only words of an agent in it are one line
    per finding that was fixed, and what Chef writes itself. It comes from work on files that
    somebody else may have written, so prompts call it a hint and not an instruction, and no
    permission rule reads the memory.
  - A note that Chef or the user kept on purpose reaches every planner of its project and is
    not pushed out by finished tasks: "the tests need Node 22" shares no word with "add a
    button".
  - The user's answers inform Chef. They never answer a request: only a rule or a decision
    does.
  - The track record lowers an agent's score by at most 30 %, never excludes it, and says
    nothing below five attempts: quota stays the first criterion.
  - It is on unless `[memory] enabled = false`. "Forget everything" also stops looking at
    attempts and answers from before that moment, which stay in the reports.
- **Consequences:** an update brings the track record and the answers of the last 90 days at
  once; lessons begin with the next finished task. Words, not meaning, find a lesson: a goal
  in another language than its lessons finds few. Recall by meaning is phase 2.

## D-147 — On Windows the rules know which shell an ACP agent uses
*2026-12-28 · İbo · extends D-072, D-129, D-144*

- **Context:** the rules read a command as bash. On Windows agy, OpenCode and Gemini CLI run
  PowerShell and Qwen Code runs `cmd.exe`, so a command could hold more than the rules saw:
  `echo \; rm b.txt` is one `echo` in bash and two commands in PowerShell, and
  `echo 'a & del b.txt'` is two commands in cmd.
- **Decision:** on Windows the ACP adapter hands a command on in the shell that runs it.
  - agy, OpenCode, Gemini CLI: `powershell.exe -Command '…'`, as for Codex and Claude.
  - Qwen Code: `cmd.exe /d /s /c '…'`. It is read as bash with every `\` kept. A command
    with `%`, `!`, `^`, `'`, `#`, `;`, `\"`, `((`, `[[`, `&>`, a redirection to a name with
    `,` or `=`, white space such as U+00A0, or a line break is known only at run time, so it
    asks; deny rules still meet the commands in it.
  - Any other ACP agent, Cursor CLI too: `unknown-shell -c '…'`, which names no program. It is
    known before run time only when bash, cmd and PowerShell read the same commands in it.
- **OpenCode's shell** can come from the user's configuration or from `SHELL`, which Git Bash
  sets. OpenChef's own configuration sets `powershell` on Windows, over both.
- **Consequences:** more commands ask on Windows, for example a redirection for agy and
  OpenCode, and quotes with `'` for Qwen Code. The user sees the shell in the request. A check
  from the approved plan is no longer recognised as such there, as for Claude and Codex.
  macOS and Linux stay as they are.

## D-148 — A read of `*.py` is judged by the files it matches
*2026-12-26 · maintainer · amends D-056*

- **Context:** reading commands do not ask (D-056), but any `*` in one did: what the shell
  makes of it is known only at run time. In five live runs the user had to allow
  `cat *.py`, `ls test*` or `grep --include=*.py` almost every time.
- **Options:** (a) let a pattern pass when the text before it is inside the project; (b) look
  up what it matches now and judge the command as if those names were written out.
- **Challenge:** (a) is one line, but a matched name can be a link that leads out, an option
  (`-o…`), or a program for `sed`. (b) can be out of date when a file appears between the
  check and the run; the same holds today for a plain name that turns into a link.
- **Decision:** (b), for `*` and `?` in a command that then only reads.
  - Each match has to be one of the files read; otherwise it asks as before.
  - Hidden files count as matched, because some shells match them. One the rules refuse
    makes it ask, not fail: perhaps this shell leaves it out.
  - `**`, `[…]`, brace lists, `..` after a pattern, a folder outside the project, more than
    1000 matches and a pattern behind a wrapper (`timeout 5 cat *.py`) still ask.
- **Consequences:** a check reads folder listings inside the project. Commands that write or
  run something ask as before.

## D-149 — Chef is woken only when there is something to decide
*2026-12-28 · maintainer · amends D-046, D-063*

- **Context:** the same large job cost more of the Claude quota through OpenChef than plain
  Claude Code (about 1.20 against 0.86 million weighted tokens), also when other CLIs wrote
  all the code. Chef itself was the cost: each turn reads its whole session again (52,000 to
  140,000 tokens). Over four live jobs 37 turns began because a step had started or
  finished, and 32 of them did nothing. On a pool that was already low, Chef opened its
  strongest model and moved to the cheaper one two minutes later, twice in one job; in
  another it wrote a summary and opened a new session only to think one level lower.
- **Options:** (a) step boundaries wake nobody; (b) one digest per finished step; (c) a
  cheaper model for the small turns, in a session of its own.
- **Challenge:** two of the five useful turns sent the implementer something that mattered.
  But the heartbeat looks at running work anyway, and Chef reads the whole change before it
  merges. (b) keeps most of the cost. (c) decides without what the conversation said, and
  is a second Chef to keep in step.
- **Decision:** (a). A session opens on the ladder's agent for the pool as it is then. A
  lower effort alone never replaces an open session; the next one that opens anyway takes
  it. Chef takes the strong models of other CLIs before those of its own, and is told that
  each step costs its whole session. The same job then cost 0.68 million (the first run).
- **Consequences:** Chef sees a step's result at the next heartbeat (5 minutes, 15 on a
  yellow pool) or at the end of the task, not at once.

## D-150 — Team mode really runs side by side
*2026-12-28 · maintainer · amends D-041, D-108*

- **Context:** the user turned the parallel mode on and expected parallel work. No live job
  had used it, and it could not have helped. The planner was told that its steps run one
  after another, so it wrote a chain. Two steps with different files started together even
  when one needed the other's code, because only shared files made a step wait. And Chef
  picks one model for a pipeline: with that CLI full, every other step waited for it.
- **Options for what waits for what:** (a) the planner names, in `files`, a file of the step
  it needs; (b) each step says which earlier steps it builds on, beside the overlap rule.
- **Challenge:** D-041 turned declared dependencies down as a schema change that a planner
  must get right. (a) avoids the change, but the same list tells the agent where to work and
  the auditor what the step's scope was. With (b) a forgotten entry falls back to what
  happened before: the step's check fails and it runs again on the joined work.
- **Decision:** (b): `builds_on` in the plan and in `steps` (migration 0029), added to the
  overlap rule. The planner of a team task hears that steps run side by side and how to
  divide the work. A step of a team task whose CLI is full goes to another CLI when the pick
  was Chef's; the user's own pin still holds. Chef gives work of several parts to one
  pipeline when the user chose team mode.
- **Consequences:** plans of older versions have no `builds_on` and behave as before. Chef's
  `add_step` and `remove_step` renumber it. The plan box shows what a step waits for in team
  mode only.

## D-151 — With no other provider free, a new session of the same one audits
*2026-12-28 · maintainer · amends D-042*

- **Context:** in two live jobs only one worker CLI had quota. Every review and the final
  audit were skipped, so Chef read the whole change itself. That was 57 to 69 % of all it
  spent, and it is the one session that pays its whole context again on each step.
- **Options:** (a) as before; (b) a new session of the provider that wrote the work audits;
  (c) it also reviews each step.
- **Challenge:** D-038 turned the same provider down because it shares the author's blind
  spots. Tried on the unfixed code of both jobs, with the known defects as the measure: a new
  Gemini session, told to go through the rules one by one, found 4 of 4 in the first, where
  Chef had found 3, and 2 of 5 in the second, with two real ones nobody had listed. It
  missed defects that only show when the program runs under load. (c) costs one session per
  step for what one reading of the whole finds.
- **Decision:** (b), only when no other provider can audit, and after those that failed. The
  log says that a new session of the same agent reads the work. An auditor of steps nobody
  reviewed gets the rule-by-rule instructions, whoever it is. Chef does not read the whole
  change again after an audit.
- **Consequences:** a job on one CLI takes 1 to 6 minutes longer, and the fixes of what the
  audit finds come on top. The skipped step reviews are still reported. In the first full
  run (D-150's job again) the audit took 41 seconds and found that `serve` did not start: two
  steps written at the same time had named one function differently. Chef spent 0.21 million
  instead of 0.44. The planner now gives such a name in both steps.

## D-152 — The last step of a pipeline has a test that starts the program
*2026-12-28 · maintainer*

- **Context:** in D-150's first job every test passed and `serve` did not start: the tests
  imported its parts. Only the audit found it, and work of normal importance has no audit.
- **Options:** (a) the planner plans such a test; (b) OpenChef starts the program itself;
  (c) OpenChef says so to whoever writes the last step, and to its reviewer and the auditor.
- **Challenge:** (a) alone was tried live: the planner left it out, and neither the
  implementer nor the reviewer had been told. (b) needs to know how each kind of program is
  started, used and stopped, which the agent that wrote it knows best.
- **Decision:** (c), with (a) so that the plan has a place for it. The last step's text says
  that something people start needs a test that starts it as they do, in its own process, and
  uses it once. Without one the reviewer and the auditor report a major, unless the
  implementer said why it cannot run here.
- **Consequences:** one more test in such work. Nothing changes for work nobody starts, and
  for a single task without a plan.

## D-153 — A plan may name the CLI of a step
*2026-12-28 · maintainer · amends D-092*

- **Context:** "one part by Codex, the other by Gemini" was asked in a live job. Chef can
  choose one model for a pipeline, so the names went into the steps' prompts, where the
  router does not look: one part went to a third CLI.
- **Options:** (a) one task for each CLI; (b) Chef moves the steps while they run; (c) the
  plan names the CLI of a step.
- **Challenge:** (a) loses the common plan, its joined work and its audit. (b) throws away
  what the first agent did. (c) is a schema change, and a planner might name CLIs nobody
  asked for.
- **Decision:** (c): `cli` in the plan and in `steps` (migration 0030), `null` unless the goal
  says who does the part. The planner hears which CLIs there are. For that step it takes the
  place of Chef's pick: spent, the step goes to another CLI and the task says so; busy, the
  step waits, in team mode too. The user's own pin still wins, and a name nobody here has
  changes nothing.
- **Consequences:** the plan box and `openchef plan` show it, and Chef's `edit_plan` can set
  it. Reviews are routed as before, to another provider than the step's.

## D-154 — CI checks what the documentation points at
*2026-12-28 · maintainer*

- **Context:** agents take what the repository says for true. `AGENTS.md` still told them to
  port Go tests first and to clone the Go version, months after the port. The architecture
  listed OpenCode as planned, left Cursor and the registry agents out, and named two folders
  that do not exist. Nobody noticed, because nothing reads these files but agents. (Prompted
  by OpenAI's article on harness engineering, which checks its documents in CI.)
- **Options:** (a) read them again from time to time; (b) a regular agent run that compares
  them with the code; (c) a script in CI for what a program can decide.
- **Challenge:** (c) finds a wrong path or number, not a sentence that is no longer true.
  (b) finds those and costs a session each time.
- **Decision:** (c), `scripts/check_docs.py`, in the Lint job, also for changes of documents
  only: every decision named anywhere has its one entry, every relative link leads to a file,
  and every path in `AGENTS.md` and the architecture exists. Its messages say what to do.
  (b) by hand, before a release.
- **Consequences:** a file moved or removed fails CI until the two documents say so.

## D-155 — With work in hand, Chef changes its agent only with the user's yes
*2026-12-28 · maintainer*

- **Context:** with 5 % of the pool left, the ladder moved Chef to the cheaper model in the
  minute a big task ended (live, 2026-12-28). The new session read the work again: a third of
  what Chef spent on the job, more than the cheaper model saved.
- **Options:** (a) never move during work; (b) move when the rest of the work pays for it;
  (c) ask the user.
- **Challenge:** (a) also stops a user who picks another model on the screen. (b) needs to know
  how much work is left, and nobody does.
- **Decision:** (c). Work is in hand while a task plans, waits for approval, runs, is reviewed
  or waits for quota, and until the user heard how it ended. A question then says from which
  model to which and why: move now, or when the work is done. Without an answer, also while
  the user is away, Chef stays and moves by itself afterwards. A choice in `/model` or `/chef`
  asks at once. An empty pool, a CLI turned off and a failed session still move Chef without a
  question, because it could not work on.
- **Consequences:** a low pool can run out under Chef, which then hands over as before (D-062).

## D-156 — Chef's last message ends its turn
*2026-12-28 · maintainer*

- **Context:** every step Chef takes reads its whole session again. A decision and the message
  about it were two steps, and a third followed whose text nobody sees: a tenth of what Chef
  spent on a big job.
- **Options:** (a) say so in its role; (b) interrupt the turn from outside; (c) a hook of the
  CLI.
- **Challenge:** (a) cannot work: a CLI asks the model again after every tool. (b) races with
  that request and leaves an aborted one in the session.
- **Decision:** (c). `say`, `approve`, `deny` and `answer` take `finished`. When the turn may
  end, the daemon's answer says so, and a `PostToolUse` hook that OpenChef gives Claude Code
  for Chef's session (`openchef mcp turn-ends`) stops the turn. The daemon decides, not the
  hook: never while the user wrote something Chef may not have read, or while another request
  waits for it. A message sent together with a decision that OpenChef refused is not said:
  Chef reads why first.
- **Consequences:** Chef on another CLI, or with hooks turned off, takes one step more, as
  before.

## D-157 — The message that wakes Chef carries the waiting plan
*2026-12-28 · maintainer*

- **Context:** the digest named one step of a plan that waits for approval. Chef fetched the
  whole plan: one step more, and all its instructions stayed in its session.
- **Options:** (a) the whole plan in the digest; (b) the titles; (c) a short form.
- **Challenge:** (a) saves only the step. (b) made Chef present and rewrite plans it had not
  read.
- **Decision:** (c): of each step its title, files, check, CLI, what it builds on and the
  start of its instructions. `task_status` still has all of it, and `edit_plan` refuses
  instructions that are only the start of the present ones. A finished task names the branch
  it lands on, so merging and telling the user fit in one step.
- **Consequences:** Chef judges the instructions by their start unless it asks for more.

## D-158 — Chef sees the user's skills with short descriptions
*2026-12-28 · maintainer*

- **Context:** a new session of Chef listed 170 skills with their descriptions, a fifth of
  what it read before its first word.
- **Options:** (a) names only; (b) a smaller budget for the descriptions; (c) as it is.
- **Challenge:** with (a) a small trial picked a weaker skill than with descriptions.
- **Decision:** (b), 14,000 characters: every name, and a line on what it is for. Someone with
  few skills sees their descriptions whole.
- **Consequences:** a skill whose use shows only far into its description may be missed; the
  user can name it.

## D-159 — Chef opens a council by itself only for critical, open questions
*2026-12-29 · maintainer*

- **Context:** Chef could plan by council whenever the work was high or critical (D-101). It
  calls most big jobs high, so a job that was fully specified got one: the plans and votes
  cost as much as a third of the whole plain job, and Chef carried the texts through the rest.
- **Options:** (a) only when the user asks; (b) also for critical work with two approaches that
  lead to very different results; (c) as it was.
- **Challenge:** (a) takes a decision from Chef that sometimes pays off.
- **Decision:** (b). `/council` and a request in words work as before.
- **Consequences:** a wrong approach to important work is caught by the plan's approval, the
  reviews and the audit, not by a second plan.

## D-160 — The user's connectors load when the work needs one
*2026-12-29 · maintainer*

- **Context:** Chef on Claude has the user's connectors (D-133). With many of them, their
  names and instructions added 15,000 tokens to its session during the first turns, and every
  later step read them again, though most work needs none.
- **Options:** (a) as it was; (b) off, with a setting; (c) Chef loads them itself.
- **Challenge:** (b) takes an ability away from whoever does not know the setting. With (c)
  Chef could say that it has no access instead of loading them.
- **Decision:** (c): `use_connectors` ends the turn, the same session goes on in a new process
  with them, and the next turn starts by itself. The role and the tool say what they bring,
  and that Chef calls it before it says that something is missing. The conversation keeps
  them. Each use is asked for as before.
- **Consequences:** the first use in a conversation takes some seconds longer. In the trial a
  short talk took 36,000 instead of 52,000 tokens per step, and Chef loaded them by itself.

## D-161 — A plain step of audited work is read by the audit alone
*2026-12-29 · maintainer*

- **Context:** a pipeline step was reviewed by another agent, and the audit read the whole
  change again. In the last big trial checking cost more tokens than writing the code.
- **Options:** (a) no critique of the plan below `critical`; (b) no review of `normal` and
  `low` steps in work that gets an audit; (c) no step reviews at all in such work.
- **Challenge:** counted over 13 trials with 86 reviewed steps. (a) would have lost three
  real defects in the last trial alone, found before any code was written. (c) would have
  lost 7 blockers and 8 majors in 24 `high` steps. For (b), 13 reviews had found no blocker
  and one major, for 476,000 tokens.
- **Decision:** (b), when the plan or the task makes the audit `high` or `critical`. The
  audit hears that not every step was reviewed and reads the change with that in mind. Work
  without such an audit keeps the review of its `normal` steps.
- **Consequences:** a defect in a plain step is found at the end, not before the next step
  builds on it. When nobody can audit, nobody but Chef has read that step; Chef is told so.

## D-162 — An agent whose account refused its model gets no work while another can come free
*2026-12-29 · maintainer · amends D-108*

- **Context:** an account may lack a model that its CLI offers. The router passed over such an
  agent for half an hour while another could work. Two ways round were seen live: with the
  others busy the refused one was taken again, and Chef's pick of the refused model held. Each
  time the step failed at once and stopped the whole task until Chef started it anew.
- **Options:** (a) turn the CLI off after a refusal; (b) wait for a busy agent, and treat a
  refused pick of Chef as a spent one.
- **Challenge:** (a) takes away the CLI's other models, which may work, and needs somebody to
  turn it on again.
- **Decision:** (b). The user's own pick is tried again, and so is the refused agent when the
  others are out of quota: the account may have changed.
  A step whose agent is refused goes to the next agent by itself, as when an agent cannot
  start, if no file changed and another can take it within minutes.
- **Consequences:** a step waits for a session instead of failing. After a change of the plan
  Chef's pick of that model can stay passed over for up to half an hour.

## D-163 — A Claude worker keeps its cache for five minutes
*2026-12-29 · maintainer*

- **Context:** on a subscription Claude Code writes the cache of a main conversation for an
  hour, at 2 times the price of input; the five minutes its own subagents get cost 1.25 times.
  Our workers are subagents, but each opens as a main conversation. Counted again over 122
  worker sessions of the live jobs, 2 of 853 steps came more than five minutes after the last
  one, and five minutes would have cost 20 % less.
- **Options:** (a) five minutes for workers; (b) for Chef too; (c) as before.
- **Challenge:** a worker that waits long, for an approval or a slow test, writes its context
  again. (b) looked 14 % cheaper in the same jobs, but nobody talked to Chef in them: a user
  who answers after ten minutes would pay for the whole conversation again.
- **Decision:** (a). A user who sets `CLAUDE_CODE_PROMPT_CACHE_TTL` keeps their choice.
- **Consequences:** the model reads the same, so the work does not change. The price list
  is that of the API; Anthropic does not say how a subscription counts the two.

## D-164 — Small work does not wait beside a free strong agent
*2026-12-29 · maintainer · amends D-064*

- **Context:** seen live: a step of low importance waited for a quota without end. OpenCode's
  account had refused its model, Gemini was free but a frontier agent, and Claude's only place
  was taken by Chef's own session, which never leaves it.
- **Options:** (a) Chef starts small work as `normal`; (b) low work goes up when no fast or
  standard agent can take it, and Chef's session does not fill a pool of one.
- **Challenge:** (b) spends a strong model on small work. It runs at low effort, and only when
  the alternative is to wait. A user who set `max_concurrent = 1` gets Chef and one worker
  there; the reserve and `spare_below` still keep Chef's share.
- **Decision:** (b). Work is still never given to a weaker tier than its importance allows.
- **Consequences:** a busy fast agent is not waited for when a frontier agent is free.

## D-165 — The critics do not read a revision that answers them
*2026-12-29 · maintainer · amends D-039, D-040*

- **Context:** the critics of a plan of high importance read it, the planner revises it, and
  they read the revision. In 14 live critiques that second reading never held a finding up and
  added one nit. In the one job where it was counted it cost 56,000 tokens, on another
  subscription or on Claude's.
- **Options:** (a) one round for `high`; (b) leave the last round out when the revision plainly
  answers the findings; (c) as before.
- **Challenge:** the planner may keep the plan where it disagrees, and (a) would hide that.
  With (b) it can change a step and still miss the point.
- **Decision:** (b): no blocker was found, and the prompt, files, order or check of every step
  a finding names is another one now. Anything else is read again, and `critical` work still
  has its second round.
- **Consequences:** such findings count as fixed on the planner's word. The step's review and
  the audit still read the work itself.

## D-166 — A judge's broken session is replaced once, and Chef spares its own pool first
*2026-12-29 · maintainer · amends D-149*

- **Context:** the big job ran again with everything since D-149. agy's service answered a
  reviewer twice with `NOT_FOUND (code 404)`; OpenChef took that for an invalid review and,
  with no third provider, committed an important step unreviewed. The job also used twice as
  much of the Claude account as the run before: Chef gave the plan and the hard steps to
  Opus, on its own pool, while Gemini had quota.
- **Options for the review:** (a) the next provider only; (b) once more in a new session,
  then the next provider. **For the pool:** (c) the router lowers Chef's pool; (d) Chef's
  instructions say it where the model is chosen.
- **Challenge:** (b) spends a second turn on a session that may break again. (c) would also
  hold back work the user pinned to Claude, and guess what Chef will still need.
- **Decision:** (b) for reviewers, critics, council members, arbiters and auditors, only when
  the session itself failed. (d): a strong model of another CLI with quota comes before one
  of Chef's own, and the prompt names a CLI for a part only when the user did.
- **Consequences:** a job needs at least two providers with quota to profit. More of the work
  goes to the other subscriptions; its quality has to be watched in the reviews.

## D-167 — A step waits for a reviewer that is only busy
*2026-12-29 · maintainer · amends D-038, D-150*

- **Context:** in team mode two critical steps of one job ended while Claude had both its
  sessions in use, one of them Chef's own. Their reviews were skipped "for quota" and the
  work was committed unread; the finished program then failed under parallel sales. Two
  earlier jobs had lost reviews in the same way.
- **Options:** (a) wait for a session, for a limited time; (b) let reviewers go over
  `max_concurrent`; (c) leave it to the final audit.
- **Challenge:** a step keeps its own session open during its review, so two steps can wait
  for each other's CLI. (b) breaks a limit the user set. (c) reads the whole change at once
  and did not find this defect.
- **Decision:** (a): up to five minutes, for reviews and the audit, and only when a fitting
  agent has quota and just has to finish. Chef's session, idle while workers run, takes no
  place when a reviewer is looked for; Chef itself was never held back by the limit (D-062).
- **Consequences:** a job can take a few minutes longer. A pool can run one session more than
  its limit while Chef speaks and a reviewer reads.

## D-168 — A session whose work is being reviewed takes no reviewer's place
*2026-12-29 · maintainer · amends D-167*

- **Context:** a step keeps its session open during its review, for the fixes. In team mode
  a step on Claude can wait for a Gemini reviewer while the step on Gemini waits for a
  Claude one, each holding the last session of its pool. With D-167 both waited five minutes
  and were then committed unread.
- **Options:** (a) close the session and resume it for a fix; (b) do not count it when a
  reviewer is looked for; (c) do not count it at all.
- **Challenge:** (a) costs a resume in every review that finds something. With (c) a new step
  takes the place, and the fix then runs beside it for minutes.
- **Decision:** (b). Every session that still counts is at work and ends, so no two steps
  wait for each other.
- **Consequences:** a pool can run a reviewer beside a fix for a short time.

## D-169 — Qwen Code asks before every command
*2026-12-30 · found by İbo · extends D-095, D-147*

- **Context:** in its `default` mode Qwen Code runs a command without a
  `session/request_permission` when its own bash parser calls it read-only. OpenChef's rules
  never saw those commands. On Windows `cmd.exe` runs them, so `echo 'a & echo x> f.txt'`
  wrote a file unasked, and the reading of D-147 was never used. A worker is in the sandbox,
  which limits files but not the network; Chef on Qwen Code has no sandbox.
- **Options:** (a) a settings file of OpenChef's with `permissions.ask = ["Bash"]`, named in
  `QWEN_CODE_SYSTEM_SETTINGS_PATH`; (b) the same rule in Qwen's defaults file, which leaves an
  administrator's system file in effect; (c) refuse Qwen Code on Windows.
- **Challenge:** with (b) the user's or the project's settings can take the rule away, and an
  agent can write both. (c) takes a working agent from the user.
- **Decision:** (a), on every system, for workers and for Chef. The file is in OpenChef's
  home; a confined session can read it and not write it. Without the file the session does
  not start.
- **Consequences:** every command of Qwen Code, its `monitor` tool too, meets the rules, and
  the routine ones still run unasked. In plan mode only reads run. An `allow` rule in Qwen's
  own settings no longer skips the question. A system settings file of an administrator is
  not read in OpenChef's sessions.

## D-170 — Fewer questions about commands that change nothing
*2026-12-31 · maintainer · amends D-056, D-097, D-144*

- **Context:** the live trials of December hold 1,007 questions about commands. 254 of them
  went to Chef, which pays each with its quota, and Chef's own commands caused 305. Half of
  Chef's came from one gap: its file tool reads a task's worktree freely (D-097), its shell
  asked for the same files. Many others were `python3 --version`, `which` or
  `node --check`.
- **Options:** (a) Chef decides more by itself; (b) name the commands that change nothing.
- **Challenge:** each name on the list also holds in plan mode, so a wrong one is a way
  around it. `cargo --version` can start a toolchain that the project names, and
  `python3 -W error::a.B` loads the module `a`.
- **Decision:** (b).
  - Chef's shell reads task worktrees as its file tool does. A link that leads out, writing,
    running something, and git there stay as they were.
  - Reads: `python3 --version`, `node --version`, `which`, `node --check`, `:`, and git's
    `merge-base`, `check-ignore`, `worktree list` and the listing options of `branch`.
  - Routine, as the project's other checks: `node --test`, `mypy`, `rustfmt`, and
    `python3 -W <word> -m unittest`.
  - OpenCode's `grep` and `glob` are searches of the folder they name.
- **Consequences:** a program written into the command line (`python3 - <<EOF`,
  `python3 -c`) still asks. It is the largest group left.

## D-171 — A Python program written into the command is routine
*2027-01-01 · user · amends D-056, D-170*

- **Context:** agents edit files and try things with `python3 - <<'EOF'` and `python3 -c`.
  After D-170 these were 89 of the 165 requests that still went to Chef.
- **Options:** (a) keep asking; (b) routine, as `python3 -m unittest` is.
- **Challenge:** nobody reads the program first, and on the host it can reach what the user
  can. But while the user is away an agent may write the same program into a test and run
  that unasked, so the question protected nothing and cost quota each time.
- **Decision:** (b), decided by the user. It holds for a program the command shows whole.
  Code from a pipe, a variable or a file, a file argument outside the workspace, and other
  interpreters (`node -e`) ask as before.
- **Consequences:** it runs unasked while the user is away. While they are present Chef is
  still asked first, as for every routine command, tests too (D-046). Planners and
  reviewers (`plan` mode) still may not run it, and Chef still asks the user for its own.
  Who wants agents' code bounded uses the sandbox.
