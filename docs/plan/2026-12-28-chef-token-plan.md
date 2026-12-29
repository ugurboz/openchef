# Chef spends fewer tokens — implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Cut what Chef itself spends on a big job by half or more, with the same abilities and the same quality of the result.

**Architecture:** Chef's actor asks the user before it leaves an open session while work is in hand. The daemon tells the CLI, through a hook of its own, when Chef's turn is over, so no request follows Chef's last message. The digest carries a waiting plan in short. The Claude adapter opens Chef's session with a shorter skill list, and with the user's connectors only once Chef needs them.

**Tech Stack:** the existing workspace (Rust, tokio, serde_json, clap); no new dependency. Claude Code's `PostToolUse` hook in exec form (`command` + `args`, 2.1.139 or later; an older one runs `openchef` without a command, which prints help and changes nothing).

**Spec:** decisions D-155 to D-158 in [`../decisions/log.md`](../decisions/log.md) and the measurements below.

## What was measured

One big job (seven modules, 115 checks), weighted tokens (input 1, one-hour cache write 2, cache read 0.05, output 5):

| Where Chef's 374k went | tokens |
|---|---|
| the change of model in the middle of the job | 115k |
| asking for the status and reading the whole plan | 33k |
| a closing text after `say` that nobody sees | 25k |
| the list of skills | 24k |
| the list of connectors | 19k |
| approving harmless commands (not in this plan) | 14k |
| `say` as a step of its own | 14k |
| managing the work | 129k |

Tried with Claude Code 2.1.352 before this plan was written:

- Two calls in one message run one after the other, in their order. A hook's `continue: false` on either ends the turn after both; the result is `success` with an empty text and `terminal_reason: hook_stopped`.
- A message the user writes meanwhile is not lost: Claude goes on with it, and `ResultMessage` handling (`unread`) already keeps the turn open for it.
- A session opened with `--strict-mcp-config` and continued with `--resume` without it keeps its cache.
- Skill list, tokens of the opening request: 34.0k at 40,000 characters, 30.6k at 30,000, 25.0k at 14,000, 24.3k with names only.

## Global Constraints

- Chef loses no ability: every tool, skill and connector stays reachable.
- No change to permission rules, the shell judge or the sandbox (private security work is under way there).
- No new dependency; strict lints as in the workspace; functions of at most 100 lines, tests too.
- Chef on Codex, Antigravity, Cursor or an ACP agent works as before.
- Text for the user is English and names the model as `Agent::runs()` does (`claude · opus`).
- Commits: Conventional Commits, no co-author and no "Generated with" line, explicit `git add <paths>`.
- Before each push: the gate (fmt, clippy, nextest, doc tests), `python3 -I scripts/check_docs.py` and a live check.
- Merge only if the same big job still scores 111 or more of 115.

## Review Focus

1. **The user writes while Chef's last message goes out.** The message gets its answer: `may_end` is false while it waits (Task 2), and one that comes later starts the next turn.
2. **The decision is refused in the same step as the message about it.** The user is told nothing false: the message is not said (Task 2).
3. **Nobody answers the question about the model** (asleep, away, box ignored). Chef works on without waiting, on its model (Task 1).
4. **The pool runs out while that question is open.** Chef hands over at once and the question goes away (Task 1).
5. **Chef edits a plan it only read in short.** `edit_plan` refuses, and the implementers never get instructions cut in half (Task 3).

---

### Task 1: Chef changes its agent during work only with a yes (D-155)

**Files:**
- Modify: `crates/openchef-daemon/src/chef.rs` (`Kitchen::ask_move`, the actor's new fields)
- Modify: `crates/openchef-daemon/src/chef/actor.rs` (`triggers`, `event`, `move_to`, `run`)
- Modify: `crates/openchef-daemon/src/chef/kitchen.rs`, `crates/openchef-daemon/src/chef/tools.rs` (the question through the approval queue)
- Modify: `crates/openchef-daemon/src/settings.rs` (`settings/set` tells Chef)
- Test: `crates/openchef-daemon/src/chef/tests.rs`, `tools.rs`, `settings.rs`

**Interfaces:**
- Produces: `Kitchen::ask_move(&self, conversation: i64, question: String, cancel: CancellationToken) -> BoxFuture<'static, bool>`, `true` only for "Move now"; the default answers `false`.
- Produces: `ChefTools::ask_move(&self, conversation: i64, question: String, cancel: CancellationToken) -> impl Future<Output = bool>`, over `ask_until_away` with `ApprovalKind::Question`, agent `CHEF_AGENT` and the options `MOVE_NOW = "Move now"`, `MOVE_LATER = "When the work is done"`.
- Actor: `working: BTreeSet<String>` (tasks planning, awaiting approval, running, reviewing or waiting for quota), `question: Option<MoveQuestion>` with `struct MoveQuestion { to: Agent, cancel: CancellationToken, now: Option<bool> }`, `fn at_work(&self) -> bool`, `fn wanted(&mut self) -> Option<(Agent, Agent)>` (home, target), `fn may_move(&mut self, to: &Agent) -> bool`.

- [ ] **Step 1: tests that fail** in `chef/tests.rs`; `TestKitchen` records questions in `questions: Arc<Mutex<Vec<String>>>` and answers with a `oneshot` the test holds:
  - `a_move_during_work_waits_for_the_users_yes`: a task runs, the room falls to 0.05, two turns: one question, both turns on `chef`; after "now" the next turn runs on `cheap`.
  - `without_a_yes_chef_moves_when_the_work_is_done`: the answer is `false`; the turn that hears the task's end is still on `chef`, the next one on `cheap`; no second question.
  - `a_choice_on_the_screen_asks_at_once`: `recheck()` with a task running and another agent wanted: a question without any turn.
  - `a_question_nobody_needs_any_more_is_withdrawn`: the wanted agent changes back, and in a second case the pool runs out: the token is cancelled; in the second case Chef is on the successor.
  - `the_ladder_lowers_effort_then_model_and_comes_back`, `a_new_session_opens_on_the_ladder`, `a_recheck_moves_chef_at_its_next_turn` and `chef_returns_home_with_its_summary` stay as they are (no task runs in them).
- [ ] **Step 2:** `cargo nextest run -p openchef-daemon chef::` — the new ones fail.
- [ ] **Step 3: implement.** `triggers` lets every `TaskStatus` through (waking stays with `wakes`). `at_work` is `working`, `attempts`, `ended`, `untold` or `telling` not empty. `move_to` keeps its throttle and its announcements; between them comes `may_move`. The question is asked once per target; `Command::Recheck` drops an answered question, then asks at once when Chef has a session. The answer comes back to the actor on a channel of its own, clears `rechecked` and is confirmed with one line (`I move to {to} with my next step.` / `I stay on {from} until this work is done.`); no line when nobody answered. `take_over` and a finished move withdraw the question. No conversation: no question, Chef stays.
  The question, exactly:
  `Move Chef from {from} to {to} now, with work in hand?\n{why}. A new session reads the work again, which costs quota. Until you answer, Chef stays on {from}.` with `why` as `move_to` words it today (`{pool} has {free} % left`).
- [ ] **Step 4:** `ChefTools` test `a_move_is_asked_like_any_question` (options, conversation, `true` only for the first option, `false` when away or expired); `settings/set` calls `chef.recheck()` when `router.chef()` answers another agent than before, with a test.
- [ ] **Step 5:** tests pass; commit `feat(chef): a change of model during work needs the user's yes (D-155)`.

### Task 2: Chef's last message ends its turn (D-156)

**Files:**
- Modify: `crates/openchef-api/src/chef.rs` (`finished` on four tools, `TURN_ENDS`, `turn_ends`)
- Modify: `crates/openchef-cli/src/cli.rs`, `crates/openchef-cli/src/commands/{mod,mcp}.rs` (hidden `openchef mcp turn-ends`)
- Modify: `crates/openchef-runtime/src/spec.rs` (`OwnSetup`, `ToolHook`), `crates/openchef-runtime/src/claude/args.rs` (the hook in `--settings`), every literal of `SessionSpec`
- Modify: `crates/openchef-daemon/src/chef/{actor,hands,kitchen}.rs`, `crates/openchef-daemon/src/chef.rs`
- Test: beside each

**Interfaces:**
- Produces, `openchef-api`: `pub const TURN_ENDS: &str = "your turn ends here";` and `pub fn turn_ends(hook_input: &str) -> String`: `{"continue":false,"stopReason":"Turn over: OpenChef has your decision and your message."}` when a text of `tool_response` holds `TURN_ENDS`, else `{}`; also for input that is no JSON.
- Produces, `openchef-runtime`: `SessionSpec::own_setup: Option<OwnSetup>` in place of the `bool`; `pub struct OwnSetup { pub after: Option<ToolHook> }`; `pub struct ToolHook { pub tools: Vec<String>, pub command: PathBuf, pub args: Vec<String> }`, the tools as the CLI names them.
- Produces, daemon: `Chef::must_read(&self, what: String)`, `Chef::unread(&self) -> Option<String>` (takes it), `Chef::ends(&self, decided: Option<i64>) -> bool`; `Chef::spoke(&self, conversation: i64, text: String)`.

- [ ] **Step 1: tests that fail.**
  - api: `the_hook_stops_only_on_the_daemons_word` (a marker in `tool_response` as blocks or as a string stops; one in `tool_input` does not; broken input answers `{}`), `chefs_last_words_can_be_marked` (`finished` is a boolean on `say`, `approve`, `deny`, `answer`, and required on `say`).
  - cli: `turn_ends_answers_the_hook` through `mcp_stdio`; it needs neither a token nor a daemon.
  - runtime: `the_users_own_setup_gets_its_hook`: `settings_json` has `hooks.PostToolUse[0].matcher` = the tools joined with `|`, `type` `command`, `command`, `args`, `timeout` 10; no `hooks` key without one.
  - daemon: `a_last_message_ends_the_turn` (the text of `say` with `finished` ends with `TURN_ENDS`; without it not), `a_turn_goes_on_while_something_waits` (a message of the user in the conversation meanwhile; a second request for Chef; the decided request itself does not count), `a_message_is_not_said_after_a_refused_decision` (`approve_plan` refused, then `say(finished)`: refused, nothing in the conversation; the next `say` goes out), `a_decision_refused_after_the_last_message_wakes_chef`, `a_silent_end_keeps_what_chef_said_as_its_note`.
- [ ] **Step 2:** they fail.
- [ ] **Step 3: implement.** `Hands::act` reads `finished`. A refused call other than `say`, a merge that became a conflict task and a stand-in agent of `start_task` go to `must_read`. `ends` is true while a turn runs, no message of the session's conversation waits in `said` and no request of Chef's but `decided` is open; it is remembered for the turn when Chef's agent runs on Claude, and a call refused after it becomes a trigger: `your call {tool} was refused after your last message ({why}): tell the user what is true`. `set_project` ends its turn the same way. An empty final text leaves the note at Chef's last `say`. `Kitchen::spec` passes the hook: the daemon's own program with `mcp turn-ends`, for `say`, `approve`, `deny`, `answer` and `set_project`.
- [ ] **Step 4: the role.** Replace the sentence that begins "After you start a task, tell the user once and end your turn" with: a decision and the message about it are one step, the decision first (`start_task`, `approve_plan`, `merge_task`, `retry` with `say(finished: true)`); when OpenChef refuses the decision the message is not said and Chef reads why; `finished: true` ends the turn, so nothing is written after it; `finished: false` only when Chef works on after the message; never ask for the status of a task just started, a digest wakes Chef.
- [ ] **Step 5:** tests pass; a live turn on Claude: `start_task` + `say(finished)` is one request, the next turn goes on in the same session. Commit `feat(chef): a decision and the message about it are one step, and the last message ends the turn (D-156)`.

### Task 3: the digest carries the waiting plan (D-157)

**Files:**
- Modify: `crates/openchef-daemon/src/chef/view.rs` (`plan_in_short`, `lands_on`), `kitchen.rs` (`digest`), `hands.rs` (`edit_plan`), `crates/openchef-daemon/src/chef.rs` (role)
- Test: `crates/openchef-daemon/src/chef/tests.rs`

**Interfaces:**
- Produces: `pub(crate) const PLAN_START: usize = 300;` and `pub(crate) fn plan_in_short(steps: &[openchef_core::Step]) -> serde_json::Value`, an array of `{step, title, importance, files, builds_on, cli, verify, instructions_start}`; empty and absent values are left out, at most 12 files and then `+N`.
- Produces: `pub(super) fn cut_instructions(plan: &Plan, now: &[Step]) -> Option<usize>`: the first step (from 1) whose prompt, without a final `…`, is only the start of a present step's longer prompt.

- [ ] **Step 1: tests that fail:** `a_waiting_plan_comes_with_the_digest` (in the digest of the wake, not in the next one; a long prompt is cut at 300), `edit_plan_refuses_shortened_instructions` (with and without the `…`; the same whole prompt and a really new one pass), `a_done_task_names_where_it_lands` (`lands_on` only for a done git task that is not merged).
- [ ] **Step 2–3:** they fail; implement. The refusal: `step {n} has only the start of its instructions: read the whole plan with task_status first`.
- [ ] **Step 4: the role.** The plan in the digest is enough to present or approve it; `task_status` for a step that looks wrong, for high or critical work, and always before `edit_plan`. `lands_on` is the branch a merge goes to, so merge and tell in one step.
- [ ] **Step 5:** tests pass; commit `feat(chef): the digest carries a waiting plan in short (D-157)`.

### Task 4: the skill list in short (D-158)

**Files:** Modify and test `crates/openchef-runtime/src/claude/session/process.rs` (`process_env`).

- [ ] **Step 1:** `the_users_own_setup_has_its_switches` expects `SLASH_COMMAND_TOOL_CHAR_BUDGET=14000` as well; it fails.
- [ ] **Step 2:** `const SKILL_LIST: &str = "14000";` in `process_env` for the user's own setup; passes. Commit `feat(claude): Chef's session lists the user's skills in short (D-158)`.

### Task 5: documents, trial, first pull request

- [ ] `docs/user-guide.md` and `docs/architecture.md`: the question about the model, what ends a turn, what a digest carries; `openchef --help` reference unchanged (the command is hidden).
- [ ] The gate, `check_docs.py`, then live in a throwaway home: a small task (start, plan, approval, merge) and the question about the model answered both ways in the real terminal.
- [ ] The big job once more in the same mode as before: tokens per role and score beside the earlier runs. Pull request, green CI, merge.

### Task 6: connectors when they are needed (second pull request, with its own decision entry)

**Files:**
- Modify: `crates/openchef-runtime/src/spec.rs` (`OwnSetup::connectors: bool`), `claude/args.rs` (`--strict-mcp-config` without them), `claude/session/process.rs` (`CLAUDE_CODE_MCP_STARTUP_WAIT_MS` 0 without, 15000 with them)
- Modify: `crates/openchef-api/src/chef.rs` (tool `use_connectors(reason)`), `crates/openchef-daemon/src/chef.rs` (`Kitchen::spec` gets `connectors: bool`; the role says they exist and how to get them), `chef/actor.rs` (`connected: BTreeSet<i64>`, `Session::Again`: close, then `resume` the same id with the new spec), `chef/hands.rs`

**Interfaces:** consumes `TURN_ENDS` and `Chef::ends` from Task 2. `use_connectors` answers `the user's connectors load now; {TURN_ENDS}`; the next turn begins by itself with `the user's connectors are loaded: go on with what you needed them for`. On a CLI other than Claude, and when they are loaded already, it says so and changes nothing.

- [ ] Tests: `connectors_load_when_chef_asks` (the same session goes on, the next turn starts without the user, the conversation keeps them), `a_session_without_connectors_is_strict` (arguments), `other_clis_have_no_connectors_to_load`.
- [ ] Live with a connector that only serves documentation: Chef finds it by itself when asked for something that needs it, and does not claim that it has none.
- [ ] Kept only if that trial passes and the opening gets smaller by 5k tokens or more.

## Later, not in this plan

Harmless commands without a decision of Chef (waits for the security work), a token count per job on the screen, a session per conversation that is resumed instead of opened anew, rarely used tools of Chef loaded on demand, how much of the flow (plan, audit) a job gets by its size.
