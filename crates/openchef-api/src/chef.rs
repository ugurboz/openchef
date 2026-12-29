//! `chef/*` (R7.C1, D-046): the supervising agent's state. Chef cannot be switched off
//! (D-062).

use serde::{Deserialize, Serialize};

use crate::{Client, Error};

/// Chef's state.
pub const METHOD_CHEF_STATUS: &str = "chef/status";

/// Chef as `chef status` and the TUI show it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChefWire {
    /// `idle`, `thinking`, or why Chef cannot work.
    pub state: String,
    /// What Chef does in the turn under way: its last tool call in a few words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doing: Option<String>,
    /// The agent of the current session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Its model, as configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Its effort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Its pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    /// Turns since the daemon started.
    pub turns: u32,
    /// Sessions replaced because the context filled up.
    pub rotations: u32,
    /// Chef's last answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// What triggered the last digest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub why: Vec<String>,
    /// How Chef saves its pool when it runs low (`slow heartbeat`, `triggers only`);
    /// absent while it works normally (R7.C1b).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub economy: Option<String>,
    /// The runtime the user chose for Chef (`chef/set`); absent while the router
    /// chooses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen: Option<String>,
    /// Each runtime Chef may run on, with its pool's quota, so the quick panel can mark
    /// one that cannot work now (`chef/status` and `chef/set` only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runtimes: Vec<ChefRuntimeWire>,
}

/// A runtime Chef may run on and how much of its pool is left.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChefRuntimeWire {
    /// `claude`, `codex`, `agy`, `opencode`, `cursor`.
    pub runtime: String,
    /// The pool it would work on.
    pub pool: String,
    /// The pool's health: `green`, `yellow`, `red`, `exhausted` or `unknown`.
    pub health: String,
    /// The share of the tightest window used, 0–100; absent while nothing is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<u8>,
    /// Whether it can be Chef now.
    pub ready: bool,
    /// When it can be Chef again, while it cannot and the reset is known.
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub back_at: Option<time::OffsetDateTime>,
}

impl Client {
    /// Chef's state.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn chef(&self) -> Result<ChefWire, Error> {
        self.call(METHOD_CHEF_STATUS, &serde_json::json!({})).await
    }
}

/// Stops the turn Chef works on, as esc does in the CLIs; the tasks go on (D-134).
pub const METHOD_CHEF_INTERRUPT: &str = "chef/interrupt";

impl Client {
    /// Stops the turn Chef works on; answers Chef's state.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn interrupt_chef(&self) -> Result<ChefWire, Error> {
        self.call(METHOD_CHEF_INTERRUPT, &serde_json::json!({}))
            .await
    }
}

/// Chooses the runtime Chef runs on, from its next turn on, for the daemon's life.
pub const METHOD_CHEF_SET: &str = "chef/set";

/// `chef/set`'s parameters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChefSetParams {
    /// The runtime (`claude`, `codex`, `agy`); absent gives the choice back to the
    /// router. A runtime that cannot work now is skipped until it can.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
}

impl Client {
    /// Chooses the runtime Chef runs on; answers Chef's state.
    ///
    /// # Errors
    ///
    /// When the call fails, or no configured agent runs on the runtime.
    pub async fn set_chef(&self, p: &ChefSetParams) -> Result<ChefWire, Error> {
        self.call(METHOD_CHEF_SET, p).await
    }
}

/// Runs one of Chef's tools; the daemon checks it before it acts.
pub const METHOD_CHEF_ACT: &str = "chef/act";
/// The environment variable that hands Chef's MCP server its token (D-048): it allows
/// `chef/act` and nothing else.
pub const CHEF_TOKEN_ENV: &str = "OPENCHEF_CHEF_TOKEN";

/// `chef/act`'s parameters: a tool and its arguments as the model sent them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChefActParams {
    /// The tool's name.
    pub tool: String,
    /// Its arguments.
    #[serde(default)]
    pub args: serde_json::Value,
}

/// `chef/act`'s result: what Chef reads back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChefActResult {
    /// What happened, for the model.
    pub text: String,
    /// The call was refused or failed.
    #[serde(default)]
    pub refused: bool,
}

impl Client {
    /// Runs one of Chef's tools.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn chef_act(&self, p: &ChefActParams) -> Result<ChefActResult, Error> {
        self.call(METHOD_CHEF_ACT, p).await
    }
}

/// Chef's tools (D-046, R7.C2), as MCP specs. Every call names its reason; the daemon
/// records it with the action.
#[must_use]
#[allow(clippy::too_many_lines, reason = "one list")]
pub fn chef_tools() -> Vec<serde_json::Value> {
    use serde_json::json;
    let reason = reason();
    let answered = json!({ "type": "integer", "description": "Only when the task waits for the user's answer (asked_user) and they gave it in another conversation: that message's id." });
    let mut tools = vec![
        tool(
            "set_away",
            "Turn the user's away switch on (they are leaving) or off (they are back), only when their newest message says so; consent is that message's id. sandbox false when they said not to sandbox. Say what changed.",
            json!({ "on": { "type": "boolean" }, "sandbox": { "type": "boolean" }, "consent": { "type": "integer" }, "reason": reason }),
            &["on", "consent", "reason"],
        ),
        tool(
            "sandbox_task",
            "While the user is away, move a task that runs on the host into the OS sandbox when its work turns risky; its session goes on there with its work. One way: nothing takes a task out of the sandbox. Refused when the user said not to sandbox.",
            json!({ "task": { "type": "string" }, "reason": reason }),
            &["task", "reason"],
        ),
        tool(
            "approve",
            "Allow a pending permission request (not a question) from the digest.",
            json!({ "request": { "type": "integer" }, "finished": finished(), "reason": reason }),
            &["request", "reason"],
        ),
        tool(
            "deny",
            "Deny a pending permission request; the reason goes to the agent.",
            json!({ "request": { "type": "integer" }, "finished": finished(), "reason": reason }),
            &["request", "reason"],
        ),
        tool(
            "answer",
            "Answer an agent's question from the digest that is marked yours, for the user: text goes to the agent.",
            json!({ "request": { "type": "integer" }, "text": { "type": "string" }, "finished": finished(), "reason": reason }),
            &["request", "text", "reason"],
        ),
        tool(
            "hand_over",
            "Pass an agent's question marked yours on to the user, when only they can choose. First say in their words, without technical terms, what has to be chosen and what you suggest.",
            json!({ "request": { "type": "integer" }, "reason": reason }),
            &["request", "reason"],
        ),
        tool(
            "change_request",
            "The user wants something different in a task that is not finished: text is the change, complete in itself. It is kept with the task, so the steps, reviewers and the audit follow it, and agents at work are told now.",
            json!({ "consent": answered, "task": { "type": "string" }, "text": { "type": "string" } }),
            &["task", "text"],
        ),
        tool(
            "message",
            "Stop a running implementer's turn and give it a hint; it continues with it. Only that attempt hears it: what the user wants differently goes through change_request.",
            json!({ "task": { "type": "string" }, "attempt": { "type": "integer" }, "text": { "type": "string" }, "reason": reason }),
            &["task", "attempt", "text", "reason"],
        ),
        tool(
            "restart",
            "Discard a running implementer's unverified work and start the step afresh.",
            json!({ "task": { "type": "string" }, "attempt": { "type": "integer" }, "reason": reason }),
            &["task", "attempt", "reason"],
        ),
        tool(
            "reassign",
            "As restart, but the next attempt goes to the named agent (a silent planner can be moved too), or to the router's pick among a runtime's agents; give exactly one of agent or runtime; model (from list_models) picks the model too and names its CLI's agent.",
            json!({ "consent": answered, "task": { "type": "string" }, "attempt": { "type": "integer" }, "agent": { "type": "string" }, "runtime": { "type": "string" }, "model": { "type": "string" }, "reason": reason }),
            &["task", "attempt", "reason"],
        ),
        tool(
            "retry",
            "Have a task that needs attention or waits for quota go on from its work so far. text tells the agent exactly what went wrong and what to do; it sees no finding ids, so spell the open findings out; agent, or model (from list_models), moves the task there. verify: only when the check itself cannot run here or is wrong (a test tool that is not installed); it takes that check's place, never an easier one for work that fails. At most twice until the next step is verified.",
            json!({ "consent": answered, "task": { "type": "string" }, "text": { "type": "string" }, "agent": { "type": "string" }, "model": { "type": "string" }, "verify": { "type": "string" }, "reason": reason }),
            &["task", "text", "reason"],
        ),
        tool(
            "goal_missed",
            "You read a done task's result and it did not reach the goal: something asked for is missing or does not work. The task then shows \"goal not reached\" with your reason beside done; reason: what is missing, in the user's language, one sentence. Not for a task that only had to look something up and did.",
            json!({ "task": { "type": "string" }, "reason": reason }),
            &["task", "reason"],
        ),
        tool(
            "cancel",
            "Cancel a task that cannot succeed or wastes quota.",
            json!({ "consent": answered, "task": { "type": "string" }, "reason": reason }),
            &["task", "reason"],
        ),
        tool(
            "edit_plan",
            "Replace the plan of a task awaiting approval (same rules as the planner's). task_status shows the current plan; change what the note asks and keep the rest. verify replaces the task's own final check (\"\" drops it): give it when the note changes how the work is proven.",
            json!({ "task": { "type": "string" }, "plan": openchef_engine::plan::schema(), "verify": { "type": "string" }, "reason": reason }),
            &["task", "plan", "reason"],
        ),
        tool(
            "add_step",
            "Add one step to the plan of a task awaiting approval (a step object, same rules as the planner's), after step `after` (0 puts it first; default last).",
            json!({ "task": { "type": "string" }, "step": { "type": "object" }, "after": { "type": "integer" }, "reason": reason }),
            &["task", "step", "reason"],
        ),
        tool(
            "remove_step",
            "Remove step `step` (1-based) from the plan of a task awaiting approval; a verified step stays.",
            json!({ "task": { "type": "string" }, "step": { "type": "integer" }, "reason": reason }),
            &["task", "step", "reason"],
        ),
        tool(
            "use_connectors",
            "Load the user's own connectors (their MCP servers: mail, calendar, documents, issue trackers, databases, hosting and what else they linked) into your session. They are not there at the start. Call it once as soon as the work may need one, or when you would say that you have no access to something: your turn ends, and the next one starts by itself with them; ToolSearch then finds their tools.",
            json!({ "reason": reason }),
            &["reason"],
        ),
        tool(
            "notify_user",
            "Tell the user something that needs them, as a desktop notification.",
            json!({ "text": { "type": "string" } }),
            &["text"],
        ),
        tool(
            "nominate_successor",
            "Name the agent that should take over as Chef if your quota runs out.",
            json!({ "agent": { "type": "string" }, "reason": reason }),
            &["agent", "reason"],
        ),
    ];
    tools.extend(office_tools());
    tools.extend(project_tools());
    tools
}

/// Ends the daemon's answer to a call after which Chef's turn is over (D-156).
pub const TURN_ENDS: &str = "your turn ends here";

/// What the hook after Chef's last words answers Claude Code, which hands it the call as
/// `hook_input`: stop the turn when the daemon's answer ends with [`TURN_ENDS`], else
/// nothing.
#[must_use]
pub fn turn_ends(hook_input: &str) -> String {
    fn marked(v: &serde_json::Value) -> bool {
        match v {
            serde_json::Value::String(s) => s.trim_end().ends_with(TURN_ENDS),
            serde_json::Value::Array(a) => a.iter().any(marked),
            serde_json::Value::Object(o) => o.values().any(marked),
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
                false
            }
        }
    }
    let call = serde_json::from_str::<serde_json::Value>(hook_input).unwrap_or_default();
    if marked(&call["tool_response"]) {
        serde_json::json!({
            "continue": false,
            "stopReason": "Turn over: OpenChef has your decision and your message.",
        })
        .to_string()
    } else {
        "{}".to_owned()
    }
}

/// `finished` on the tools a turn may end with (D-156).
fn finished() -> serde_json::Value {
    serde_json::json!({ "type": "boolean", "description": "true when nothing is left to do after this call: your turn ends with it. false when you work on afterwards." })
}

/// A tool's MCP spec.
fn tool(
    name: &str,
    description: &str,
    props: serde_json::Value,
    required: &[&str],
) -> serde_json::Value {
    let mut schema = serde_json::json!({
        "type": "object",
        "required": required,
        "additionalProperties": false,
    });
    schema["properties"] = props;
    serde_json::json!({ "name": name, "description": description, "inputSchema": schema })
}

/// Every call names its reason; the daemon records it with the action.
fn reason() -> serde_json::Value {
    serde_json::json!({ "type": "string", "description": "Why, in one sentence; recorded." })
}

/// The tools for the conversation's project: where it is, its repository, its remote, what
/// to keep in mind about it.
fn project_tools() -> Vec<serde_json::Value> {
    use serde_json::json;
    let reason = reason();
    vec![
        tool(
            "find_project",
            "The projects a request names, best first: folders OpenChef worked in and projects under the user's project folders. Any case, Turkish letters and suffixes (openchef'e, sahabookta) match. An empty text lists the projects worked in, most recent first.",
            json!({ "text": { "type": "string" } }),
            &["text"],
        ),
        tool(
            "set_project",
            "Move a conversation to a project folder: the work continues in a new conversation there, the user's last message comes along, and the user's screen follows. Your tools then act in that folder. Call it without asking when the user names one project and find_project gives one clear match; when several match, ask which with say. create: true makes the folder first when it does not exist (work that writes a new folder), never in the operating system's folders.",
            json!({ "conversation": { "type": "integer" }, "path": { "type": "string" }, "create": { "type": "boolean" }, "reason": reason }),
            &["conversation", "path", "reason"],
        ),
        tool(
            "make_repository",
            "Make the conversation's folder a git repository with a first commit of its files, so tasks there run in parallel, each on its own branch. Writes the user's folder: ask with say first. consent: the id of the user's newest message, which agreed or asked for it.",
            json!({ "conversation": { "type": "integer" }, "consent": { "type": "integer" }, "reason": reason }),
            &["conversation", "consent", "reason"],
        ),
        tool(
            "commit_changes",
            "Commit files of the conversation's git project as they are now, on the branch the user has open: your own direct change, or edits of the user that a merge waits for. files: exactly the paths to commit, from the project's root; look at git status and git diff first, and tell the user when a file also holds edits that are not yours. Everything else stays uncommitted. text: the commit message (subject line, optional body), in the style of the project's log, without a Co-Authored-By or other credit for you or a model unless the user or the project asks for one. consent: the id of the user's newest message, which agreed or asked for it.",
            json!({ "conversation": { "type": "integer" }, "files": { "type": "array", "items": { "type": "string" }, "minItems": 1 }, "text": { "type": "string" }, "consent": { "type": "integer" }, "reason": reason }),
            &["conversation", "files", "text", "consent", "reason"],
        ),
        tool(
            "publish",
            "Send one branch to GitHub: a push to its remote, never forced, whichever branch the user has open. Give exactly one of task or branch. task: a merged task that began on a branch; its work goes out. branch: for work with no task branch (a folder task, the user's own commits), the branch the user named; name it to the user in your answer. A project without a remote needs name: a new GitHub repository is made with the user's signed-in gh, private unless public is true (only when the user said public). Tasks cannot commit or push, so merge the finished task first, then call this. consent: the id of the user's message in this conversation that asked to publish.",
            json!({ "conversation": { "type": "integer" }, "task": { "type": "string" }, "branch": { "type": "string" }, "consent": { "type": "integer" }, "name": { "type": "string" }, "public": { "type": "boolean" }, "reason": reason }),
            &["conversation", "consent", "reason"],
        ),
        tool(
            "remember",
            "Keep what will help later work in a project: how it builds or is tested, a trap you met, how the user wants things done there. One or two sentences of fact, no secrets, nothing the repository already says. You and the planners read it later. task: when a finished task taught it; it replaces the note OpenChef wrote for that task. Else give the conversation, whose project it is about.",
            json!({ "text": { "type": "string" }, "conversation": { "type": "integer" }, "task": { "type": "string" } }),
            &["text"],
        ),
    ]
}

/// The office's tools (R7.O2): the conversation and the work it asks for.
fn office_tools() -> Vec<serde_json::Value> {
    use serde_json::json;
    let reason = reason();
    vec![
        tool(
            "say",
            "Say something to the user in a conversation: answers, a plan you present, a result. `about` links the task it concerns; present a plan with it before you approve it. `name` names the conversation, as a chat title: 2-6 words in the user's language, given in your first answer and again only when the work clearly changes. `answers`: when the text ends with one question that has short answers (yes/no, a choice of approaches), give them (at most 4, each at most 40 characters, in the user's language); the user clicks one or types their own.",
            json!({ "conversation": { "type": "integer" }, "text": { "type": "string", "description": "In the language of the user's newest message." }, "about": { "type": "string" }, "name": { "type": "string" }, "answers": { "type": "array", "items": { "type": "string" }, "maxItems": 4 }, "finished": finished() }),
            &["conversation", "text", "finished"],
        ),
        tool(
            "start_task",
            "Start a task in the conversation's project. kind: run (one step, small requests) or pipeline (planned first). Choose the model (from list_models): it runs the task with that model on its CLI; or pin an agent. One of them is required. The user's /model pin on that CLI wins. importance: low|normal|high|critical. mode: isolated (a pipeline's steps run one after another) or team (they run at the same time where the plan lets them; a step whose CLI is full goes to another). verify: the command that proves the change (the project's tests or build); OpenChef runs it and the step is done only when it passes. needs: what the work needs its agent to take in beyond text (audio, image, video, long_context, web; see list_models); only an agent that has all of it takes the task. council: true plans a pipeline by council: every CLI writes its own plan, the members rank them all anonymously, the best-ranked becomes the plan; read them all with council_plans. ask_first: true when the user wants to see the result or be asked before it goes in (\"ask me when it is done\"); merge_task then needs their consent, whatever merge is set to.",
            json!({
                "conversation": { "type": "integer" },
                "prompt": {
                    "type": "string",
                    "description": "The first line is the task's title, for the user's task list and the commit: what the work does, in the user's language, at most 60 characters. Everything the agent needs follows from the second line on.",
                },
                "kind": { "type": "string", "enum": ["run", "pipeline"] },
                "agent": { "type": "string" },
                "model": { "type": "string" },
                "importance": { "type": "string" },
                "mode": { "type": "string" },
                "verify": { "type": "string" },
                "needs": {
                    "type": "array",
                    "items": {
                        "type": "string",
                        "enum": openchef_core::Capability::ALL.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
                    },
                },
                "council": { "type": "boolean" },
                "ask_first": { "type": "boolean" },
                "reason": reason,
            }),
            &["conversation", "prompt", "kind", "reason"],
        ),
        tool(
            "list_models",
            "Each configured CLI's agents and current models (older versions are left out), for model on start_task or reassign, and how the agents did so far at each kind of work.",
            json!({}),
            &[],
        ),
        tool(
            "council_plans",
            "Every member's plan of a council task: who wrote it, its score, the one chosen, and each member's ranking and critique. Read it when a council's plan waits for approval.",
            json!({ "task": { "type": "string" } }),
            &["task"],
        ),
        tool(
            "task_status",
            "A task's steps, attempts, verification, review findings and changed files with line counts (no diffs).",
            json!({ "task": { "type": "string" } }),
            &["task"],
        ),
        tool(
            "approve_plan",
            "Approve a plan awaiting approval. consent: the id of the user's message that agreed, said after you presented the plan with say(about: task); not needed when auto_start is on.",
            json!({ "task": { "type": "string" }, "consent": { "type": "integer" }, "reason": reason }),
            &["task", "reason"],
        ),
        tool(
            "take_back",
            "Take a finished task's change out again when the user asks for it: git undoes exactly that change on the branch it was merged into, or the folder goes back to how it was; later work stays. Use it before any task that would undo something by hand. Refused when later work changed the same lines or the user has uncommitted edits there: then nothing changed. consent: the id of the user's newest message, which asked for it. A change that came in through a task that combined it after a conflict: give that task.",
            json!({ "task": { "type": "string" }, "consent": { "type": "integer" }, "reason": reason }),
            &["task", "consent", "reason"],
        ),
        tool(
            "undo_chef_change",
            "When the user asks to take back a change you made yourself (not a task's): the files your last turn that changed something in path, the folder, changed there go back to how they were before it; files you added go. What the user changed since stays. Refused when one of those files changed again since, or the project got commits since: then nothing changed, and you edit your part back yourself. Not covered: files git ignores and repositories inside the folder. The result names the files.",
            json!({ "path": { "type": "string" }, "reason": reason }),
            &["path", "reason"],
        ),
        tool(
            "merge_task",
            "Merge a done task into the user's branch and tell the user with say. Needs consent like approve_plan only when merge = ask or the task was started with ask_first. Open blocker or major review findings refuse the merge; when the user wants it in as it is, set as_is with their consent (always needed then). A conflict starts a task that resolves it. The user's branch gets clean commits, never the step commits: omit commits for one commit named after the task (most tasks); after a change_request give one whose message says what was built in the end; for a large task give 2-3 commits, each holding the steps up to through_step with a message (subject line, optional body) saying what it does. No Co-Authored-By or other credit for a model unless the user or the project asks for one.",
            json!({
                "task": { "type": "string" },
                "consent": { "type": "integer" },
                "reason": reason,
                "as_is": { "type": "boolean" },
                "commits": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "through_step": { "type": "integer", "minimum": 1 },
                            "message": { "type": "string" }
                        },
                        "required": ["through_step", "message"]
                    }
                }
            }),
            &["task", "reason"],
        ),
    ]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use serde_json::json;

    use super::{TURN_ENDS, chef_tools, turn_ends};

    /// D-156: only the daemon's answer ends the turn, never what Chef or a broken call says.
    #[test]
    fn the_hook_stops_only_on_the_daemons_word() {
        let said = format!("said (message 4); {TURN_ENDS}");
        let stops = |call: serde_json::Value| {
            let v: serde_json::Value = serde_json::from_str(&turn_ends(&call.to_string())).unwrap();
            v["continue"] == json!(false)
        };
        assert!(stops(
            json!({"tool_response": [{"type": "text", "text": said}]})
        ));
        assert!(stops(json!({"tool_response": said})));
        assert!(!stops(
            json!({"tool_response": format!("{said} was asked")})
        ));
        assert!(!stops(
            json!({"tool_input": {"text": said}, "tool_response": "said (message 4)"})
        ));
        assert_eq!(turn_ends("no json"), "{}");
    }

    /// D-156: the tools a turn may end with say so, and `say` always does.
    #[test]
    fn chefs_last_words_can_be_marked() {
        let tools = chef_tools();
        let marked: Vec<&str> = tools
            .iter()
            .filter(|t| t["inputSchema"]["properties"]["finished"]["type"] == "boolean")
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(marked, ["approve", "deny", "answer", "say"]);
        let say = tools.iter().find(|t| t["name"] == "say").unwrap();
        let required = say["inputSchema"]["required"].as_array().unwrap();
        assert!(required.contains(&json!("finished")));
    }
}
