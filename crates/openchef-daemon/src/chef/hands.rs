//! Chef's tools (R7.C2, R7.O2): what Chef may do to tasks, requests and the office,
//! each checked and recorded as a Chef action.

#[allow(clippy::wildcard_imports)]
use super::*;

/// The longest reason Chef may give, in characters.
pub(super) const MAX_REASON: usize = 500;

/// The longest text Chef may give an agent: exact instructions do not fit a reason.
const MAX_TEXT: usize = 4_000;

/// How often Chef has a stopped task tried again, with no step done since, before it is
/// the user's (D-108).
const MAX_RETRIES: usize = 2;
/// The same with the tries no agent got to work in: another agent may still do the task.
const MAX_STARTS: usize = 5;

/// Carries out Chef's tool calls after checking them (D-046): every call names a
/// reason, touches one existing task or request, and is recorded on that task. No tool
/// changes permissions, rules, Chef's authority or the debate budget.
#[derive(Clone)]
pub(crate) struct Hands {
    pub(crate) chef: Chef,
    pub(crate) service: Arc<std::sync::OnceLock<openchef_engine::service::Service>>,
    pub(crate) notify: Option<openchef_engine::service::Notify>,
    /// The configured agents' names, which a successor must be one of.
    pub(crate) agents: Vec<String>,
    /// The models Chef may choose (D-092); `None` where the daemon lists none.
    pub(crate) catalog: Option<Arc<crate::catalog::Catalog>>,
    /// The conversations Chef speaks in (R7.O2); `None` where the daemon serves none.
    pub(crate) chat: Option<crate::chat::Chat>,
    /// `config.toml`, read at each `start_task` for `[sandbox] default` (D-067): the
    /// user's `/sandbox` switch applies to Chef's next task without a restart. `None`
    /// is normal mode.
    pub(crate) config_file: Option<std::path::PathBuf>,
    /// The user's away switch (D-079): while it is on with its sandbox, Chef's new
    /// tasks start in the sandbox where this machine has one.
    pub(crate) away: Option<Arc<crate::away::Away>>,
    /// Finds the project a request names, for `find_project` (D-089); `None` where the
    /// daemon serves none.
    pub(crate) finder: Option<Arc<crate::projects::Finder>>,
    /// Chef's copies of the folders it changed, for `undo_chef_change` (D-126); `None`
    /// where the daemon keeps none.
    pub(crate) copies: Option<Arc<super::Copies>>,
    /// Where `remember` keeps what Chef learned (#334); `None` where the daemon keeps
    /// nothing.
    pub(crate) memory: Option<crate::memory::Memory>,
    /// The models the user's accounts refused, which `list_models` names.
    pub(crate) failures: crate::clis::Failures,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub(super) struct Args {
    pub(super) request: Option<i64>,
    pub(super) attempt: Option<i64>,
    pub(super) task: Option<String>,
    /// `edit_plan`: the plan, as an object (a JSON text is accepted too).
    pub(super) plan: Option<serde_json::Value>,
    pub(super) agent: Option<String>,
    pub(super) runtime: Option<String>,
    /// A model from `list_models` (D-092).
    pub(super) model: Option<String>,
    pub(super) text: Option<String>,
    /// `say`, `approve`, `deny`, `answer`: nothing is left to do after it (D-156).
    pub(super) finished: Option<bool>,
    pub(super) reason: Option<String>,
    pub(super) conversation: Option<i64>,
    pub(super) about: Option<String>,
    pub(super) consent: Option<i64>,
    pub(super) prompt: Option<String>,
    pub(super) kind: Option<String>,
    pub(super) importance: Option<String>,
    pub(super) mode: Option<String>,
    /// `say`: the conversation's name, given in Chef's first answer or when the work
    /// changes (#422).
    pub(super) name: Option<String>,
    /// `start_task`: the command that proves the work (#400); a run checks its step
    /// with it, a pipeline hands it to its planner and runs it at the end.
    pub(super) verify: Option<String>,
    /// `start_task`: what the work needs its agent to take in beyond text (D-096).
    pub(super) needs: Option<Vec<String>>,
    /// `start_task`: plan the pipeline by council (D-101).
    pub(super) council: Option<bool>,
    /// `start_task`: the user wants to be asked before it is merged (D-125).
    pub(super) ask_first: Option<bool>,
    /// `add_step`: the new step (an object); `remove_step`: its 1-based number.
    pub(super) step: Option<serde_json::Value>,
    pub(super) after: Option<i64>,
    /// `set_away`: the user is away (`true`) or back (`false`), D-079.
    pub(super) on: Option<bool>,
    /// `set_away`: new tasks start in the sandbox while away (default `true`).
    pub(super) sandbox: Option<bool>,
    /// `merge_task`: the commits the user's branch gets (D-078); none for one commit.
    pub(super) commits: Option<Vec<CommitArg>>,
    /// `say`: short answers to the question asked, shown as buttons (#575).
    pub(super) answers: Option<Vec<String>>,
    /// `merge_task`: the user wants the work in despite open review findings (#575).
    pub(super) as_is: Option<bool>,
    /// `set_project`: the project folder the conversation moves to (D-089);
    /// `undo_chef_change`: the folder to put back (D-126).
    pub(super) path: Option<String>,
    /// `set_project`: make the folder first when it does not exist yet.
    pub(super) create: Option<bool>,
    /// `publish`: anyone may read the GitHub repository it makes (D-104).
    pub(super) public: Option<bool>,
    /// `publish`: the branch the user named, for work with no task branch (#575).
    pub(super) branch: Option<String>,
    /// `commit_changes`: the files it commits, from the project's root (D-127).
    pub(super) files: Option<Vec<String>>,
}

/// The branch `publish`'s task began on (D-110): its merged work is there.
async fn task_branch(s: &Service, a: &Args, conversation: i64) -> Result<String, String> {
    let work = task_of("publish", a)?;
    let began = s.get(&work).await.map_err(|e| e.to_string())?.task;
    if began.conversation != Some(conversation) {
        return Err(format!(
            "task {work} was not started in conversation {conversation}"
        ));
    }
    began.base_branch.ok_or_else(|| {
        format!(
            "task {work} began on no branch, so there is none of its to push; ask the user which branch to send and call again with branch"
        )
    })
}

/// One commit of `merge_task` (D-078).
#[derive(Debug, Clone, serde::Deserialize)]
pub(super) struct CommitArg {
    pub(super) through_step: u32,
    pub(super) message: String,
}

/// The trimmed `what` of a call: up to [`MAX_TEXT`] characters for a text, else
/// [`MAX_REASON`].
pub(super) fn text_of(tool: &str, what: &str, field: Option<&str>) -> Result<String, String> {
    let max = if what == "text" { MAX_TEXT } else { MAX_REASON };
    let t = field.map_or("", str::trim);
    if t.is_empty() || t.chars().count() > max {
        return Err(format!("{tool} needs a {what} of 1 to {max} characters"));
    }
    Ok(t.to_owned())
}

/// What a call is known by across a failed turn and its retry (#206): the tool and its
/// arguments without the reason, which a retry words anew. `None` for a read.
pub(super) fn repeat_key(tool: &str, args: &serde_json::Value) -> Option<String> {
    if matches!(tool, "task_status" | "find_project" | "council_plans") {
        return None;
    }
    let mut args = args.clone();
    if let Some(o) = args.as_object_mut() {
        drop(o.remove("reason"));
        drop(o.remove("finished"));
    }
    Some(format!("{tool} {args}"))
}

pub(super) fn task_of(tool: &str, a: &Args) -> Result<openchef_core::TaskId, String> {
    a.task
        .as_deref()
        .ok_or_else(|| format!("{tool} needs a task"))?
        .parse()
        .map_err(|e: openchef_core::Error| e.to_string())
}

pub(super) type Service = openchef_engine::service::Service;

impl Hands {
    /// Chef's `model` checked against the catalog (D-092): the agent that runs it and
    /// the task's pin. With the user's agent, `user_agent`, the model must be on its CLI.
    async fn chef_model(
        &self,
        a: &Args,
        user_agent: Option<&str>,
    ) -> Result<Option<(String, String)>, String> {
        let Some(model) = a.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) else {
            return Ok(None);
        };
        let catalog = self
            .catalog
            .as_ref()
            .ok_or("no model list here: leave model out")?;
        let agent = user_agent.or(a.agent.as_deref().filter(|n| !n.is_empty()));
        catalog.choose(model, agent).await.map(Some)
    }

    /// `start_task`: the user's choices, Chef's model and what the work needs, checked
    /// before the task exists (D-097, D-096).
    async fn start(&self, s: &Service, me: &str, a: &Args) -> Result<String, String> {
        let chosen = match (&self.chat, a.conversation) {
            (Some(c), Some(id)) => c.choices(id).await.map_err(|e| e.to_string())?,
            _ => crate::chat::Choices::default(),
        };
        let sandbox = self.sandbox_mode().await;
        let model = self.chef_model(a, chosen.agent.as_deref()).await?;
        // D-097: Chef chooses every task's model (or agent), not the router.
        let picked = model.is_some()
            || chosen.agent.is_some()
            || a.agent.as_deref().is_some_and(|n| !n.is_empty());
        if self.catalog.is_some() && !picked {
            return Err(
                "start_task: choose the model for this work (see list_models), or an agent"
                    .to_owned(),
            );
        }
        let needs = needs_of(a)?;
        if let Some(catalog) = &self.catalog {
            let agent = chosen
                .agent
                .as_deref()
                .or(a.agent.as_deref().filter(|n| !n.is_empty()));
            catalog.check_needs(&needs, agent, model.as_ref())?;
        }
        let pick = Pick { model, needs };
        start_task(s, me, a, sandbox, &self.agents, &chosen, pick).await
    }

    /// Whether new tasks run in the sandbox now (`[sandbox] default`); normal mode when
    /// the file does not load (the daemon reports its problems itself).
    pub(super) async fn sandbox_mode(&self) -> bool {
        if self.away.as_ref().is_some_and(|a| {
            let s = a.state();
            s.on && s.sandbox
        }) && tokio::task::spawn_blocking(openchef_sandbox::check)
            .await
            .is_ok_and(|c| c.is_ok())
        {
            return true;
        }
        let Some(path) = self.config_file.clone() else {
            return false;
        };
        tokio::task::spawn_blocking(move || {
            openchef_config::Config::load(&path).is_ok_and(|c| c.sandbox.default)
        })
        .await
        .unwrap_or(false)
    }

    /// Runs one tool call; a refusal is a result Chef reads, not an error.
    pub(crate) async fn act(
        &self,
        tool: &str,
        args: serde_json::Value,
    ) -> openchef_api::ChefActResult {
        let key = repeat_key(tool, &args);
        if let Some(key) = &key
            && let Some(done) = self.chef.ran(key.clone()).await
        {
            return openchef_api::ChefActResult {
                text: format!("{done} (done earlier in this turn; not run again)"),
                refused: false,
            };
        }
        let task = args
            .get("task")
            .and_then(serde_json::Value::as_str)
            .and_then(|t| t.parse::<openchef_core::TaskId>().ok());
        match self.run(tool, args).await {
            Ok(text) => {
                if let Some(key) = key {
                    self.chef.acted(key, format!("{tool}: {text}")).await;
                }
                if other_than_asked(tool, &text) {
                    self.chef.must_read(tool.to_owned(), text.clone()).await;
                }
                openchef_api::ChefActResult {
                    text,
                    refused: false,
                }
            }
            Err(text) => {
                // A refused call on a task is recorded too (D-046: Chef cannot widen
                // what it may do, and people can see it tried).
                if let (Some(task), Some(s)) = (task, self.service.get()) {
                    let tool: String = tool.chars().take(64).collect();
                    let why: String = format!("{REFUSED}{text}")
                        .chars()
                        .take(MAX_REASON)
                        .collect();
                    record(s.chef_action(&task, "chef", &tool, &why).await);
                }
                if tool != "say" {
                    self.chef.must_read(tool.to_owned(), text.clone()).await;
                }
                openchef_api::ChefActResult {
                    text,
                    refused: true,
                }
            }
        }
    }

    /// `done`, marked when Chef said it is `finished` and its turn may end with this call,
    /// which decided the request `decided` (D-156).
    async fn last_words(&self, done: String, finished: bool, decided: Option<i64>) -> String {
        if finished && self.chef.ends(decided).await {
            format!("{done}; {}", openchef_api::TURN_ENDS)
        } else {
            done
        }
    }

    pub(super) async fn run(&self, tool: &str, args: serde_json::Value) -> Result<String, String> {
        let a: Args = serde_json::from_value(args).map_err(|e| format!("{tool}: {e}"))?;
        let s = self
            .service
            .get()
            .cloned()
            .ok_or("the daemon is still starting")?;
        let status = self.chef.status().await;
        let me = status.agent.map_or_else(|| "chef".to_owned(), |a| a.name);
        self.not_the_users_choice(&s, tool, &a).await?;
        match tool {
            "use_connectors" => self.use_connectors(&a).await,
            "approve" | "deny" => {
                let done = decide(&s, &me, tool, &a).await?;
                let finished = a.finished == Some(true);
                Ok(self.last_words(done, finished, a.request).await)
            }
            "answer" | "hand_over" => {
                let done = answer(&s, &me, tool, &a).await?;
                let finished = tool == "answer" && a.finished == Some(true);
                Ok(self.last_words(done, finished, a.request).await)
            }
            "cancel" => {
                let (id, why) = (
                    task_of(tool, &a)?,
                    text_of(tool, "reason", a.reason.as_deref())?,
                );
                if !chef_started(&s, &id).await? {
                    return Err(format!(
                        "task {id} was started by the user; only the user cancels it: \
                         tell them with say or notify_user"
                    ));
                }
                s.cancel_by(&id, &format!("cancelled by Chef: {why}"))
                    .await
                    .map_err(|e| e.to_string())?;
                record(s.chef_action(&id, &me, tool, &why).await);
                Ok(format!("task {id} cancelled"))
            }
            "edit_plan" => edit_plan(&s, &me, &a).await,
            "add_step" | "remove_step" => change_step(&s, &me, tool, &a).await,
            "reassign" | "retry"
                if (tool == "reassign" || moves(&a))
                    && !self.user_away()
                    && !chef_started(&s, &task_of(tool, &a)?).await? =>
            {
                // D-079: the user's task moves to another agent only with their yes;
                // while they are away Chef may move it (an agent out of quota).
                Err("this is the user's task: ask them with say before you move it to another agent".to_owned())
            }
            "change_request" => change_request(&s, &me, &a).await,
            "message" | "restart" => steer(&s, &me, tool, &a, None).await,
            "reassign" => {
                let model = self.chef_model(&a, None).await?;
                steer(&s, &me, tool, &a, model).await
            }
            "retry" => self.retry(&s, &me, &a).await,
            "notify_user" => {
                let text = text_of(tool, "text", a.text.as_deref())?;
                let notify = self
                    .notify
                    .as_ref()
                    .ok_or("desktop notifications are unavailable here")?;
                notify("OpenChef — Chef", &text);
                Ok("the user was notified".to_owned())
            }
            "say" => self.say(&s, &me, &a).await,
            "find_project" => self.find_project(&a).await,
            "set_project" => self.set_project(&a).await,
            "set_away" => self.set_away(&s, &a).await,
            "make_repository" => self.make_repository(&s, &a).await,
            "commit_changes" => commit_changes(&s, &a).await,
            "publish" => self.publish(&s, &a).await,
            "sandbox_task" => self.sandbox_task(&s, &me, &a).await,
            "start_task" => self.start(&s, &me, &a).await,
            "task_status" => task_status(&s, &a).await,
            "council_plans" => council_plans(&s, &a).await,
            "list_models" => self.list_models().await,
            "approve_plan" => self.approve_plan(&s, &me, &a).await,
            "merge_task" => self.merge_task(&s, &me, &a).await,
            "goal_missed" => {
                let id = task_of(tool, &a)?;
                let why = text_of(tool, "reason", a.reason.as_deref())?;
                let _t = s.goal_missed(&id, &why).await.map_err(|e| e.to_string())?;
                record(s.chef_action(&id, &me, tool, &why).await);
                Ok(format!("task {id} now shows that its goal was not reached"))
            }
            "take_back" => take_back(&s, &me, &a).await,
            "undo_chef_change" => self.undo_chef_change(&a).await,
            "remember" => self.remember(&s, &a).await,
            "nominate_successor" => {
                let why = text_of(tool, "reason", a.reason.as_deref())?;
                let agent = a.agent.clone().ok_or("nominate_successor needs an agent")?;
                if !self.agents.contains(&agent) {
                    return Err(format!("no agent named {agent}"));
                }
                self.chef.nominate(agent.clone(), why).await;
                Ok(format!("{agent} nominated"))
            }
            other => Err(format!("unknown tool {other}")),
        }
    }
}

/// Where a message about a task is said (#487, #625): in the task's conversation `own`,
/// unless it answers what the user wrote elsewhere: Chef names the conversation of this
/// turn's message and the task did not just end, which its own conversation must hear.
pub(super) fn said_in(own: Option<i64>, named: Option<i64>, answering: bool) -> Option<i64> {
    if answering { named } else { own.or(named) }
}

impl Hands {
    /// Refuses to settle a task another way while Chef's question about it waits for the
    /// user (#629), also after a restart. Away, Chef decides for them; an answer given in
    /// another conversation counts when Chef names it as consent.
    async fn not_the_users_choice(&self, s: &Service, tool: &str, a: &Args) -> Result<(), String> {
        if !matches!(tool, "cancel" | "retry" | "reassign" | "change_request") || self.user_away() {
            return Ok(());
        }
        let id = task_of(tool, a)?;
        let Some(q) = s.open_question(&id).await.map_err(|e| e.to_string())? else {
            return Ok(());
        };
        if let Some(answer) = a.consent {
            let m = s.message(answer).await.map_err(|e| e.to_string())?;
            if m.role == openchef_store::Role::User && m.id > q.id {
                return Ok(());
            }
        }
        Err(format!(
            "you asked the user about {id} in conversation {} and they have not answered: the \
             choice is theirs, so leave the task as it is and start none in its place. If they \
             answered in another conversation, pass that message's id as consent",
            q.conversation
        ))
    }
}

/// Whether the call names another agent or model.
fn moves(a: &Args) -> bool {
    [&a.agent, &a.model]
        .iter()
        .any(|v| v.as_deref().is_some_and(|v| !v.trim().is_empty()))
}

/// How often Chef had the task tried again since its last step was verified: a long task
/// that stops on several steps is not one that is stuck. The tries in which an agent
/// worked, and all of them: a model the account refuses says nothing about the task.
pub(super) fn tried(
    steps: &[openchef_core::Step],
    done: &[openchef_store::ChefActionRow],
    attempts: &[openchef_core::Attempt],
    worked: &[i64],
) -> (usize, usize) {
    let verified = steps
        .iter()
        .filter(|s| s.status == openchef_core::StepStatus::Verified)
        .map(|s| s.updated_at)
        .max();
    let tries: Vec<_> = done
        .iter()
        .filter(|c| did(c, "retry"))
        .map(|c| c.at)
        .filter(|at| verified.is_none_or(|v| *at > v))
        .collect();
    let idle = tries.iter().enumerate().filter(|(i, from)| {
        let until = tries.get(i + 1);
        let mut of_try = attempts
            .iter()
            .filter(|a| a.started_at >= **from && until.is_none_or(|u| a.started_at < *u))
            .peekable();
        of_try.peek().is_some() && of_try.all(|a| !worked.contains(&a.id))
    });
    (tries.len() - idle.count(), tries.len())
}

impl Hands {
    /// `retry` (D-108): a task that stopped goes on with Chef's advice, on another agent
    /// when Chef names one.
    async fn retry(&self, s: &Service, me: &str, a: &Args) -> Result<String, String> {
        const TOOL: &str = "retry";
        let id = task_of(TOOL, a)?;
        let why = text_of(TOOL, "reason", a.reason.as_deref())?;
        let advice = text_of(TOOL, "text", a.text.as_deref())?;
        let d = s.get(&id).await.map_err(|e| e.to_string())?;
        let worked = s.worked_attempts(&id).await.map_err(|e| e.to_string())?;
        let (stuck, all) = tried(&d.steps, &d.chef, &d.attempts, &worked);
        if stuck >= MAX_RETRIES || all >= MAX_STARTS {
            return Err(format!(
                "task {id} was already tried again {all} times and no step was done since: \
                 tell the user with say what is wrong and what you suggest"
            ));
        }
        let pick = match self.chef_model(a, None).await? {
            Some((agent, model)) => Some((agent, Some(model))),
            None => a
                .agent
                .clone()
                .filter(|n| !n.trim().is_empty())
                .map(|agent| (agent, None)),
        };
        let mut on = pick.as_ref().map_or_else(String::new, |(agent, model)| {
            format!(" on {}", model.as_deref().unwrap_or(agent))
        });
        let verify = a.verify.as_deref().map(str::trim).filter(|v| !v.is_empty());
        if let Some(v) = verify {
            if !chef_started(s, &id).await? {
                return Err(format!(
                    "task {id} is the user's and so is its check: ask them with say before you change it"
                ));
            }
            on = format!("{on}, checked with `{v}`");
        }
        let rescue = openchef_engine::service::Rescue {
            advice,
            pick,
            verify: verify.map(str::to_owned),
        };
        s.rescue(&id, rescue).await.map_err(|e| e.to_string())?;
        record(
            s.chef_action(&id, me, TOOL, &format!("again{on}: {why}"))
                .await,
        );
        Ok(format!("task {id} goes on{on}"))
    }

    /// The models, what each agent takes in, and how the agents did so far.
    async fn list_models(&self) -> Result<String, String> {
        let catalog = self.catalog.as_ref().ok_or("no model list here")?;
        let mut out = crate::catalog::describe(&catalog.current().await);
        out.push_str(&self.failures.described());
        out.push_str(&catalog.describe_capabilities());
        if let Some(memory) = &self.memory {
            out.push_str(&memory.of_agents());
        }
        Ok(out)
    }

    /// `remember`: keeps a lesson about the conversation's project, or about a task's, in
    /// place of the one OpenChef wrote for it (#334).
    async fn remember(&self, s: &Service, a: &Args) -> Result<String, String> {
        const TOOL: &str = "remember";
        let text = text_of(TOOL, "text", a.text.as_deref())?;
        let memory = self.memory.as_ref().ok_or("there is no memory here")?;
        if a.task.is_some() {
            let id = task_of(TOOL, a)?;
            let root = s.get(&id).await.map_err(|e| e.to_string())?.task.repo_root;
            memory.remember(&root, Some(&id), &text).await?;
        } else {
            let id = a
                .conversation
                .ok_or("remember needs a conversation or a task")?;
            let (c, _) = s.conversation(id, 0).await.map_err(|e| e.to_string())?;
            memory.remember(&c.folder, None, &text).await?;
        }
        Ok("remembered for this project".to_owned())
    }

    /// D-126: puts a folder back as it was before Chef's last turn that changed it.
    async fn undo_chef_change(&self, a: &Args) -> Result<String, String> {
        text_of("undo_chef_change", "reason", a.reason.as_deref())?;
        let folder = a
            .path
            .as_deref()
            .ok_or("undo_chef_change needs the path of the folder")?;
        let copies = self.copies.as_ref().ok_or("no copies are kept here")?;
        let back = copies.take_back(std::path::Path::new(folder)).await?;
        Ok(format!(
            "what your last turn changed in {folder} is back as it was before: {}. Anything \
             the user changed since stays. What the folder held just now is kept; to get it \
             back: {}",
            back.files.join(", "),
            back.recover
        ))
    }

    /// `find_project`: the projects a text names, best first, as Chef sees them from
    /// the user's home folder (D-089).
    pub(super) async fn find_project(&self, a: &Args) -> Result<String, String> {
        let finder = self
            .finder
            .as_ref()
            .ok_or("projects cannot be searched here")?;
        let text = a.text.clone().unwrap_or_default();
        let home = std::env::home_dir().unwrap_or_default();
        let found = finder.find(text, home).await.map_err(|e| e.message)?;
        if found.is_empty() {
            return Ok("no project matches".to_owned());
        }
        serde_json::to_string(&found).map_err(|e| e.to_string())
    }

    /// `use_connectors`: the next turn has the user's connectors (D-160).
    async fn use_connectors(&self, a: &Args) -> Result<String, String> {
        text_of("use_connectors", "reason", a.reason.as_deref())?;
        match self.chef.connect().await {
            Connectors::Loading => {
                let done = "the user's connectors load as soon as this turn ends, and your \
                    next one starts by itself with them: end this turn now"
                    .to_owned();
                Ok(self.last_words(done, true, None).await)
            }
            Connectors::Loaded => {
                Ok("they are loaded: look for the tool you need with ToolSearch".to_owned())
            }
            Connectors::None => Err(
                "the user's connectors come only with Chef on Claude, during a turn: do it \
                 another way or tell the user what is missing"
                    .to_owned(),
            ),
        }
    }

    /// `set_project`: moves a conversation's work to a project (D-089): it continues
    /// in a new conversation there (D-113) with the user's last message, the user's
    /// screen follows, and Chef's tools act there from now on.
    pub(super) async fn set_project(&self, a: &Args) -> Result<String, String> {
        text_of("set_project", "reason", a.reason.as_deref())?;
        let chat = self
            .chat
            .as_ref()
            .ok_or("there are no conversations here")?;
        let from = a.conversation.ok_or("set_project needs a conversation")?;
        let path = a.path.as_deref().map_or("", str::trim);
        if path.is_empty() {
            return Err("set_project needs a path".to_owned());
        }
        let home = std::env::home_dir();
        let dir = crate::projects::expand(path, home.as_deref());
        may_work_in(&dir, home.as_deref())?;
        if a.create == Some(true) && !dir.exists() {
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("could not make {}: {e}", dir.display()))?;
        }
        if !dir.is_dir() {
            return Err(format!(
                "{} is not a folder; to make it, call again with create: true",
                dir.display()
            ));
        }
        let (folder, carried) = chat.moved(from, &dir).await.map_err(|e| e.to_string())?;
        let Some(said) = carried else {
            return Ok(format!(
                "conversation {from} already works in {}: go on here",
                folder.display()
            ));
        };
        let to = said.conversation;
        // Before the message waits in its new conversation.
        let ends = self.chef.ends(None).await;
        self.chef.moved(said).await;
        let moved = format!(
            "moved to {}: end this turn now, without reading or running anything; \
             your next turn runs in that project, in conversation {to}, and continues \
             the user's request there",
            folder.display()
        );
        Ok(if ends {
            format!("{moved}; {}", openchef_api::TURN_ENDS)
        } else {
            moved
        })
    }
}

/// Whether a call that ran did something else than Chef asked for, so that a message
/// written with it is not true.
fn other_than_asked(tool: &str, text: &str) -> bool {
    (tool == "start_task" && text.contains(NOT_YOUR_PICK))
        || (tool == "merge_task" && text.starts_with(CONFLICT))
}

/// `start_task`'s answer when another agent than the one chosen does the work.
const NOT_YOUR_PICK: &str = "does it, not your pick";
/// How `merge_task`'s answer begins when the work did not go in.
const CONFLICT: &str = "conflict in";

/// Refuses a folder `set_project` may not make the place of work, judged by where it
/// leads: inside its own folder Chef reads and edits without asking, so the operating
/// system's folders and the user's settings and secrets stay the user's to open (D-049).
fn may_work_in(dir: &std::path::Path, home: Option<&std::path::Path>) -> Result<(), String> {
    use openchef_permissions::{pathguard, system};
    if !dir.is_absolute() {
        return Err(format!("{} is not an absolute path", dir.display()));
    }
    let real = pathguard::resolve(None, dir).map_err(|e| e.to_string())?;
    let home = home.map_or_else(
        || std::path::PathBuf::from("/"),
        std::path::Path::to_path_buf,
    );
    let home = pathguard::resolve(None, &home).unwrap_or(home);
    let whose = if system::is_system(&real, &home) {
        "is in the operating system's folders"
    } else if system::is_sensitive(&real, &home)
        // Windows keeps it below `AppData`; elsewhere it is no one's settings either.
        && !pathguard::is_within(&std::env::temp_dir(), &real).unwrap_or(false)
    {
        "holds the user's settings or secrets"
    } else {
        return Ok(());
    };
    Err(format!(
        "{} {whose}: ask the user to start `openchef` there if they want you to work in it",
        dir.display()
    ))
}

/// The task that resolves the conflicts of `t`: as confined and as careful as `t` was.
pub(super) fn conflict_request(
    t: &openchef_core::Task,
    prompt: String,
    verify: Option<String>,
    sandbox: bool,
) -> openchef_engine::service::RunRequest {
    openchef_engine::service::RunRequest {
        prompt,
        dir: t.repo_root.clone(),
        verify,
        conversation: t.conversation,
        base_branch: t.base_branch.clone(),
        sandbox: sandbox || t.backend == openchef_core::Backend::Sandbox,
        // A task that may only plan resolves nothing.
        permissions: Some(t.permissions).filter(|p| *p != openchef_core::PermissionMode::Plan),
        ..openchef_engine::service::RunRequest::default()
    }
}

/// The longest message Chef may say at once: a plan's explanation fits, a dump does not.
pub(super) const MAX_SAY: usize = 8_000;

impl Hands {
    /// `say`: a message to the user in a conversation, shown to its watchers.
    pub(super) async fn say(&self, s: &Service, me: &str, a: &Args) -> Result<String, String> {
        let chat = self
            .chat
            .as_ref()
            .ok_or("this daemon serves no conversations")?;
        let text = a.text.as_deref().map_or("", str::trim);
        if text.is_empty() || text.chars().count() > MAX_SAY {
            return Err(format!("say needs a text of 1 to {MAX_SAY} characters"));
        }
        let finished = a.finished == Some(true);
        if finished && let Some(what) = self.chef.unread().await {
            return Err(format!(
                "not said, because a call before it did not do what you asked for ({what}). \
                 Go on from there; if your message already says so, send it again"
            ));
        }
        let about = a
            .about
            .as_deref()
            .map(str::parse::<openchef_core::TaskId>)
            .transpose()
            .map_err(|e| e.to_string())?;
        let own = match &about {
            Some(id) => {
                s.get(id)
                    .await
                    .map_err(|e| e.to_string())?
                    .task
                    .conversation
            }
            None => None,
        };
        let answering = match (a.conversation, &about) {
            (Some(c), Some(id)) => self.chef.answers(c, id.clone()).await,
            (Some(_) | None, _) => false,
        };
        let conversation =
            said_in(own, a.conversation, answering).ok_or("say needs a conversation")?;
        let tasks = about.iter().map(ToString::to_string).collect();
        let msg = chat
            .chef_said(
                conversation,
                text,
                tasks,
                a.answers.clone().unwrap_or_default(),
                a.name.as_deref(),
            )
            .await
            .map_err(|e| e.to_string())?;
        self.chef.spoke(conversation, text.to_owned()).await;
        if let Some(id) = &about {
            let note = format!("said in conversation {conversation}: {}", one_line(text));
            record(s.chef_action(id, me, "say", &note).await);
        }
        Ok(if a.conversation.is_some_and(|c| c != conversation) {
            format!(
                "said in conversation {conversation}, where the task belongs (message {}); a \
                 message of the user elsewhere still needs its own answer",
                msg.id
            )
        } else if let (Some(id), Some(own)) = (&about, own.filter(|o| *o != conversation)) {
            // Two requests that read alike arrive together: Chef took the other one's task
            // for the work asked for here and never started it (#684).
            format!(
                "said (message {}). {id} is work of conversation {own}, not of this one: if the \
                 user asked for work of their own here, it has not started. Start it with \
                 start_task and correct what you said",
                msg.id
            )
        } else {
            let done = format!("said (message {})", msg.id);
            self.last_words(done, finished, None).await
        })
    }
}

impl Hands {
    /// `approve_plan`: the plan goes ahead with the user's recorded yes, or by itself
    /// with `auto_start`.
    /// `set_away` (D-079): only the user's own newest message, said after the switch
    /// last changed, can move it; Chef names that message as consent. Agent output or
    /// a task event can never turn it on, which would let Chef approve plans.
    pub(super) async fn set_away(&self, s: &Service, a: &Args) -> Result<String, String> {
        const TOOL: &str = "set_away";
        let away = self
            .away
            .as_ref()
            .ok_or("the away switch is unavailable here")?;
        let on =
            a.on.ok_or("set_away needs on: true (leaving) or false (back)")?;
        let id = a
            .consent
            .ok_or("set_away needs consent: the id of the user's message that asked for it")?;
        let m = newest_user_message(s, TOOL, id).await?;
        if crate::away::millis(m.at) <= away.changed_at() {
            return Err(format!(
                "message {id} is older than the switch's last change; only a new message from the user can change it"
            ));
        }
        let state = away.set(crate::away::AwayState {
            on,
            sandbox: a.sandbox.unwrap_or(true),
        })?;
        Ok(match (state.on, state.sandbox) {
            (false, _) => "away off: requests go to the user again".to_owned(),
            (true, true) => "away on, new tasks in the sandbox".to_owned(),
            (true, false) => "away on, new tasks without the sandbox".to_owned(),
        })
    }

    /// `make_repository` (D-103): the conversation's plain folder becomes a git
    /// repository, so tasks there can run side by side. Only on the user's own newest
    /// message in that conversation: it writes their folder.
    pub(super) async fn make_repository(&self, s: &Service, a: &Args) -> Result<String, String> {
        const TOOL: &str = "make_repository";
        text_of(TOOL, "reason", a.reason.as_deref())?;
        let conversation = a
            .conversation
            .ok_or("make_repository needs a conversation")?;
        let id = a
            .consent
            .ok_or("make_repository needs consent: the id of the user's message that agreed")?;
        let m = newest_user_message(s, TOOL, id).await?;
        if m.conversation != conversation {
            return Err(format!(
                "message {id} was not said in conversation {conversation}"
            ));
        }
        let (c, _) = s
            .conversation(conversation, 1)
            .await
            .map_err(|e| e.to_string())?;
        let root = s
            .make_repository(&c.folder)
            .await
            .map_err(|e| e.to_string())?;
        Ok(format!(
            "{} is a git repository now, with its files in a first commit (dependencies, build output and .env files are left out). New tasks there work on their own branches and can run in parallel; their work needs merge_task",
            root.display()
        ))
    }

    /// `publish` (D-104): the branch the task's work landed on (D-110), or the one the user
    /// named, goes to its remote or to a GitHub repository made for it; never the branch
    /// that happens to be open. `consent` is any message of the user in this conversation
    /// that asked for it: "put it online" still stands when the work is done.
    pub(super) async fn publish(&self, s: &Service, a: &Args) -> Result<String, String> {
        text_of("publish", "reason", a.reason.as_deref())?;
        let conversation = a.conversation.ok_or("publish needs a conversation")?;
        let id = a
            .consent
            .ok_or("publish needs consent: the id of the user's message that asked for it")?;
        let asked = s.message(id).await.map_err(|e| e.to_string())?;
        if asked.role != openchef_store::Role::User || asked.conversation != conversation {
            return Err(format!(
                "message {id} is not the user's in conversation {conversation}"
            ));
        }
        let named = a.branch.as_deref().map(str::trim).filter(|b| !b.is_empty());
        let branch = match (a.task.is_some(), named) {
            (true, None) => task_branch(s, a, conversation).await?,
            (false, Some(named)) => named.to_owned(),
            (true, Some(_)) => return Err("publish takes a task or a branch, not both".to_owned()),
            (false, None) => {
                return Err(
                    "publish needs a task whose work goes out, or the branch the user named"
                        .to_owned(),
                );
            }
        };
        let (talk, _) = s
            .conversation(conversation, 1)
            .await
            .map_err(|e| e.to_string())?;
        let new = a.name.as_ref().map(|name| openchef_gitws::NewRemote {
            name: name.trim().to_owned(),
            public: a.public.unwrap_or(false),
        });
        let done = s
            .publish(&talk.folder, &branch, new.as_ref())
            .await
            .map_err(|e| e.to_string())?;
        let made = match (&new, done.created) {
            (Some(made), true) if made.public => "made the public GitHub repository and ",
            (_, true) => "made the private GitHub repository and ",
            (_, false) => "",
        };
        let left = if done.uncommitted {
            "; the folder has changes in no commit, which were not sent"
        } else {
            ""
        };
        Ok(format!(
            "{made}pushed branch {} to {}{left}",
            done.branch, done.remote
        ))
    }

    /// `sandbox_task` (D-085): while the user is away, a task on the host moves into
    /// the OS sandbox. Chef can only tighten: nothing takes a task out, and the user's
    /// "no sandbox" stands.
    pub(super) async fn sandbox_task(
        &self,
        s: &Service,
        me: &str,
        a: &Args,
    ) -> Result<String, String> {
        const TOOL: &str = "sandbox_task";
        let (id, why) = (
            task_of(TOOL, a)?,
            text_of(TOOL, "reason", a.reason.as_deref())?,
        );
        let away = self.away.as_ref().map(|a| a.state());
        match away {
            Some(state) if state.on && state.sandbox => {}
            Some(state) if state.on => {
                return Err("the user said not to use the sandbox while away".to_owned());
            }
            Some(_) | None => {
                return Err("only while the user is away; ask them with say".to_owned());
            }
        }
        let moved = s.sandbox_task(&id, &why).await.map_err(|e| e.to_string())?;
        if !moved {
            return Ok(format!("task {id} is already in the sandbox or finished"));
        }
        record(s.chef_action(&id, me, TOOL, &why).await);
        Ok(format!(
            "task {id} moved into the sandbox; its session goes on there"
        ))
    }

    /// Whether the user is away now (D-079).
    pub(super) fn user_away(&self) -> bool {
        self.away.as_ref().is_some_and(|a| a.is_on())
    }

    pub(super) async fn approve_plan(
        &self,
        s: &Service,
        me: &str,
        a: &Args,
    ) -> Result<String, String> {
        pub(super) const TOOL: &str = "approve_plan";
        let id = task_of(TOOL, a)?;
        let why = text_of(TOOL, "reason", a.reason.as_deref())?;
        // `[chef] auto_start` and `merge` come from the actor: `config/reload` changes
        // them. A stopped actor counts as neither (the user's yes is needed).
        let auto_start = self.chef.settings().await.is_some_and(|c| c.auto_start);
        let yes = if auto_start {
            "auto_start".to_owned()
        } else if self.user_away() {
            // D-079: while the user is away Chef decides, also on the task they asked it
            // for before they left; nobody else could until they are back.
            "the user is away".to_owned()
        } else {
            consent(s, &id, a.consent).await?
        };
        s.approve_by_chef(&id).await.map_err(|e| e.to_string())?;
        record(s.chef_action(&id, me, TOOL, &format!("{why}; {yes}")).await);
        Ok(format!("plan of {id} approved ({yes})"))
    }

    /// `merge_task`: a done task with no open blocking finding goes into the user's
    /// branch; a conflict becomes a task that resolves it.
    pub(super) async fn merge_task(
        &self,
        s: &Service,
        me: &str,
        a: &Args,
    ) -> Result<String, String> {
        pub(super) const TOOL: &str = "merge_task";
        let id = task_of(TOOL, a)?;
        let why = text_of(TOOL, "reason", a.reason.as_deref())?;
        let detail = s.get(&id).await.map_err(|e| e.to_string())?;
        named_after_a_change(&detail, a)?;
        let open: Vec<&openchef_store::FindingRow> = detail
            .findings
            .iter()
            .filter(|f| f.status == "open" && matches!(f.severity.as_str(), "blocker" | "major"))
            .collect();
        let blocking: Vec<&str> = open.iter().map(|f| f.finding.as_str()).collect();
        let yes = if blocking.is_empty() {
            let merge = self
                .chef
                .settings()
                .await
                .map_or(openchef_config::MergePolicy::Ask, |c| c.merge);
            let promised = s.ask_first(&id).await.map_err(|e| e.to_string())?;
            if promised || merge == openchef_config::MergePolicy::Ask {
                consent(s, &id, a.consent).await?
            } else {
                "merge = auto".to_owned()
            }
        } else if a.as_is == Some(true) {
            // Bringing in what a reviewer refused is the user's call, even with
            // merge = auto: always their yes to these findings.
            format!(
                "{}; as is, with open findings {}",
                consent(s, &id, a.consent).await?,
                blocking.join(", ")
            )
        } else {
            return Err(format!(
                "{id} has open review findings: {}; tell the user what they mean for them. \
                 If they want it in as it is, present that with say(about: {id}) and, after \
                 their yes, call merge_task with as_is: true and that consent",
                open.iter()
                    .map(|f| finding_line(f))
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        };
        let parts: Vec<openchef_engine::service::MergePart> = a
            .commits
            .iter()
            .flatten()
            .map(|c| openchef_engine::service::MergePart {
                through_step: c.through_step,
                message: c.message.clone(),
            })
            .collect();
        let (merged_task, merged) = s.merge_as(&id, &parts).await.map_err(|e| e.to_string())?;
        let outcome = match merged {
            None => "nothing to merge: the task changed the folder in place".to_owned(),
            Some(
                openchef_engine::service::Merged::FastForward(commit)
                | openchef_engine::service::Merged::Merge(commit),
            ) => merged_line(s, &merged_task, &commit).await,
            Some(openchef_engine::service::Merged::Nothing) => {
                "nothing to merge: the task changed no file".to_owned()
            }
            Some(openchef_engine::service::Merged::Conflict(files)) => {
                let changed = s.changed_files(&id).await.map_err(|e| e.to_string())?;
                let changed: Vec<String> = changed.into_iter().map(|f| f.path).collect();
                let mut steps = detail.steps.iter().rev();
                let verify = merged_task
                    .verify
                    .clone()
                    .or_else(|| steps.find_map(|st| st.verify.clone()));
                let prompt = conflict_prompt(
                    &id,
                    &openchef_engine::service::title(&merged_task.prompt),
                    merged_task.branch.as_deref().unwrap_or_default(),
                    &changed,
                    &files,
                );
                let sandbox = self.sandbox_mode().await;
                let fix = s
                    .run(conflict_request(&merged_task, prompt, verify, sandbox))
                    .await
                    .map_err(|e| format!("{id} conflicts in {}; {e}", files.join(", ")))?;
                resolves(s, me, &fix.id, &id).await;
                format!(
                    "{CONFLICT} {}; started {} to resolve it",
                    files.join(", "),
                    fix.id
                )
            }
        };
        record(
            s.chef_action(&id, me, TOOL, &format!("{why}; {yes}; {outcome}"))
                .await,
        );
        Ok(said_unchecked(outcome, &unchecked_steps(&detail)))
    }
}

/// Records that task `fix` brings in the change of `original`. It runs already: without
/// the link only the original's report is off.
async fn resolves(
    s: &Service,
    me: &str,
    fix: &openchef_core::TaskId,
    original: &openchef_core::TaskId,
) {
    record(s.combines(fix, original).await);
    let what = format!("resolves the conflict of {original}");
    // As `start_task`: the task is Chef's own, to retry with another check or to cancel.
    record(s.chef_action(fix, me, "start_task", &what).await);
}

/// The default commit is named after the first request. Once the user changed that on the
/// way it no longer says what was built, and their history would name a file that does not
/// exist, so Chef writes the message.
fn named_after_a_change(detail: &openchef_engine::service::Detail, a: &Args) -> Result<(), String> {
    let changed = detail.chef.iter().any(|c| did(c, "change_request"));
    if !changed || a.commits.as_ref().is_some_and(|c| !c.is_empty()) {
        return Ok(());
    }
    Err(format!(
        "the user changed {} on the way, so its title no longer says what was built; call \
         merge_task again with commits: one with through_step {} and a message that says what \
         is in it now",
        detail.task.id,
        detail.steps.len().max(1)
    ))
}

/// `take_back` (D-116): the user wants a finished task's change out again. Git does it, or
/// the folder's own history; only what they cannot do is left to a task.
async fn take_back(s: &Service, me: &str, a: &Args) -> Result<String, String> {
    const TOOL: &str = "take_back";
    const BY_TASK: &str = "nothing changed; start a task that undoes the change, with a verify that fails while it is still there";
    let id = task_of(TOOL, a)?;
    let why = text_of(TOOL, "reason", a.reason.as_deref())?;
    let asked = a
        .consent
        .ok_or("take_back needs consent: the id of the user's message that asked for it")?;
    let said = newest_user_message(s, TOOL, asked).await?;
    let task = s.get(&id).await.map_err(|e| e.to_string())?.task;
    if task.conversation != Some(said.conversation) {
        return Err(format!(
            "task {id} is not of conversation {}",
            said.conversation
        ));
    }
    let outcome = if task.workspace == openchef_core::Workspace::Folder {
        let undone = s.undo(&id).await.map_err(|e| format!("{e}; {BY_TASK}"))?;
        format!(
            "taken back: the folder is as it was before the task; `{}` brings the change in again",
            undone.recover
        )
    } else {
        let (t, back) = s
            .take_back(&id)
            .await
            .map_err(|e| format!("{e}; unless the user can clear that, {BY_TASK}"))?;
        let branch = t.base_branch.as_deref().unwrap_or("HEAD");
        match back {
            openchef_engine::service::Merged::FastForward(commit)
            | openchef_engine::service::Merged::Merge(commit) => format!(
                "taken back on {branch} at {}; no check ran on the result; merge_task brings the change in again",
                commit.chars().take(12).collect::<String>()
            ),
            openchef_engine::service::Merged::Nothing => {
                "nothing to take back: the task changed no file".to_owned()
            }
            openchef_engine::service::Merged::Conflict(files) => {
                return Err(format!(
                    "{branch} changed the same lines since, in {}; {BY_TASK}",
                    files.join(", ")
                ));
            }
        }
    };
    record(
        s.chef_action(&id, me, TOOL, &format!("{why}; {outcome}"))
            .await,
    );
    Ok(outcome)
}

/// What the task that resolves a merge conflict is told. An agent may not run `git merge`,
/// so it takes the branch's change over by hand: told only about the conflicting files, it
/// left the others out and their change was lost. The first line becomes the title in the
/// user's history, so it says what the work is, not how the branches are called.
// shortcut: the agent carries the change over; prepare its worktree with the merge applied
// when a branch is too big for that.
pub(super) fn conflict_prompt(
    id: &openchef_core::TaskId,
    title: &str,
    branch: &str,
    changed: &[String],
    conflicts: &[String],
) -> String {
    const COMBINED: &str = " (combined with newer changes)";
    // Such a task can conflict itself: the words are said once.
    let title = title.trim_end_matches(COMBINED);
    format!(
        "{title}{COMBINED}\n\
         Bring the change of branch {branch} (task {id}) into the current branch. Do not run git merge; take the change over yourself. `git diff HEAD...{branch}` \
         shows it, and `git show {branch}:<file>` prints a file as the branch has it.\n\
         The branch changes these files: {}. All of it must be in your result, tests and \
         files without a conflict too.\n\
         Both sides changed: {}. Keep the intent of both there.\n\
         At the end compare your result with `git diff HEAD...{branch}` file by file.",
        changed.join(", "),
        conflicts.join(", ")
    )
}

/// `commit_changes` (D-127): the named files of the conversation's project go into one
/// commit on the open branch, only on the user's newest message in that conversation.
async fn commit_changes(s: &Service, a: &Args) -> Result<String, String> {
    const TOOL: &str = "commit_changes";
    text_of(TOOL, "reason", a.reason.as_deref())?;
    let message = text_of(TOOL, "text", a.text.as_deref())?;
    let conversation = a
        .conversation
        .ok_or("commit_changes needs a conversation")?;
    let id = a
        .consent
        .ok_or("commit_changes needs consent: the id of the user's message that agreed")?;
    let m = newest_user_message(s, TOOL, id).await?;
    if m.conversation != conversation {
        return Err(format!(
            "message {id} was not said in conversation {conversation}"
        ));
    }
    let (c, _) = s
        .conversation(conversation, 1)
        .await
        .map_err(|e| e.to_string())?;
    let files = a.files.as_deref().unwrap_or_default();
    let (commit, hooks) = s
        .commit_files(&c.folder, files, &message)
        .await
        .map_err(|e| e.to_string())?;
    let mut said = format!(
        "committed {} as {}",
        files.join(", "),
        commit.chars().take(12).collect::<String>()
    );
    if !hooks.is_empty() {
        said.push_str("; tell the user: ");
        said.push_str(&openchef_engine::service::hooks_note(&hooks));
    }
    Ok(said)
}

/// Message `id`, when it is the user's and the newest they said in its conversation:
/// what `tool` may act on without a task to present first.
async fn newest_user_message(
    s: &Service,
    tool: &str,
    id: i64,
) -> Result<openchef_store::MessageRow, String> {
    let m = s.message(id).await.map_err(|e| e.to_string())?;
    if m.role != openchef_store::Role::User {
        return Err(format!("message {id} is not the user's"));
    }
    let (_, recent) = s
        .conversation(m.conversation, CONSENT_WINDOW)
        .await
        .map_err(|e| e.to_string())?;
    let newest = recent
        .iter()
        .filter(|r| r.role == openchef_store::Role::User)
        .map(|r| r.id)
        .max();
    if newest != Some(id) {
        return Err(format!(
            "{tool}: message {id} is not the user's newest message; act only on what they just said"
        ));
    }
    Ok(m)
}

/// How a spent consent is recorded in the task's `chef_action`; [`spent_consent`] reads
/// it back.
pub(super) const CONSENT_MARK: &str = "the user said (message ";

/// How many of a conversation's latest messages are searched for the presentation a
/// consent answers; an older yes is stale and Chef must present the task again.
pub(super) const CONSENT_WINDOW: u32 = 200;

/// The user's recorded yes for `task` (D-061): message `consent` must be the user's, in
/// the conversation where Chef last presented the task, and newer than that
/// presentation. It answers one task and one action: the presentation it answers is
/// Chef's last one before it, which must be this task's, and a yes already spent on the
/// task (a plan approval, a merge) does not count again: Chef presents the task anew
/// and the user agrees anew. Returns how it is recorded: the message and its words.
pub(super) async fn consent(
    s: &Service,
    task: &openchef_core::TaskId,
    consent: Option<i64>,
) -> Result<String, String> {
    let shown = s
        .presented(task)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| {
            format!(
                "present {task} to the user with say(about: {task}) and wait for their answer first"
            )
        })?;
    let id = consent.ok_or("name the user's message that agreed as consent")?;
    let m = s.message(id).await.map_err(|e| e.to_string())?;
    if m.role != openchef_store::Role::User {
        return Err(format!("message {id} is not the user's"));
    }
    if m.conversation != shown.conversation || m.id <= shown.id {
        return Err(format!(
            "message {id} does not answer your presentation of {task} (message {} in conversation {})",
            shown.id, shown.conversation
        ));
    }
    let detail = s.get(task).await.map_err(|e| e.to_string())?;
    if let Some(spent) = spent_consent(&detail.chef)
        && shown.id <= spent
    {
        return Err(format!(
            "the user's yes in message {spent} was already used for {task}; present what you ask for now with say(about: {task}) and wait for a new answer"
        ));
    }
    let (_, recent) = s
        .conversation(shown.conversation, CONSENT_WINDOW)
        .await
        .map_err(|e| e.to_string())?;
    let answered = recent
        .iter()
        .filter(|r| r.role == openchef_store::Role::Chef && !r.tasks.is_empty() && r.id < id)
        .map(|r| r.id)
        .max();
    if answered != Some(shown.id) {
        return Err(format!(
            "message {id} answers another presentation, not yours of {task} (message {}); present {task} again and wait for the user's answer",
            shown.id
        ));
    }
    Ok(format!("{CONSENT_MARK}{id}): \"{}\"", one_line(&m.text)))
}

/// The newest user message already spent as consent on a task, from its recorded
/// `approve_plan` and `merge_task` actions. Text Chef wrote into a reason can only add
/// ids here, which makes the check stricter, never looser.
pub(super) fn spent_consent(actions: &[openchef_store::ChefActionRow]) -> Option<i64> {
    actions
        .iter()
        .filter(|a| matches!(a.tool.as_str(), "approve_plan" | "merge_task"))
        .flat_map(|a| a.message.split(CONSENT_MARK).skip(1))
        .filter_map(|rest| rest.split(')').next()?.parse::<i64>().ok())
        .max()
}

/// `start_task`: a task in the conversation's project; the service and the router check
/// it as they check the user's, and a refusal goes back to Chef. The user's `chosen`
/// values in that conversation win over Chef's (D-070).
pub(super) async fn start_task(
    s: &Service,
    me: &str,
    a: &Args,
    sandbox: bool,
    agents: &[String],
    chosen: &crate::chat::Choices,
    pick: Pick,
) -> Result<String, String> {
    pub(super) const TOOL: &str = "start_task";
    let Pick { model, needs } = pick;
    let pipeline = match a.kind.as_deref() {
        Some("run") => false,
        Some("pipeline") => true,
        _ => return Err("start_task: kind must be run or pipeline".to_owned()),
    };
    // The user's choice of agent wins; Chef's model then only applies on its CLI. Chef's
    // model pins its CLI, not the agent that carries it, so the user's `/model` pin on
    // that CLI still wins (#484).
    let model_pin = model.map(|(_, pin)| pin);
    let chef_pick = chosen.agent.is_none();
    let agent = chosen
        .agent
        .clone()
        .or_else(|| a.agent.clone().filter(|a| !a.is_empty()));
    if let Some(name) = agent.as_deref().filter(|n| !agents.iter().any(|a| a == n)) {
        return Err(format!(
            "start_task: agent {name:?} is not configured; use one of: {}",
            agents.join(", ")
        ));
    }
    let conversation = a.conversation.ok_or("start_task needs a conversation")?;
    let why = text_of(TOOL, "reason", a.reason.as_deref())?;
    let prompt = a.prompt.as_deref().map_or("", str::trim);
    if prompt.is_empty() {
        return Err("start_task needs a prompt".to_owned());
    }
    let (conv, _) = s
        .conversation(conversation, 0)
        .await
        .map_err(|e| e.to_string())?;
    let mode = parsed("mode", a.mode.as_deref())?;
    let req = openchef_engine::service::RunRequest {
        prompt: prompt.to_owned(),
        dir: conv.folder.clone(),
        agent,
        model: model_pin,
        chef_pick,
        needs,
        council: pipeline && a.council.unwrap_or(false),
        importance: chosen
            .importance
            .or(parsed("importance", a.importance.as_deref())?),
        // As `/mode`: the user's workspace mode is for pipelines; a run is never team.
        mode: if pipeline { chosen.mode.or(mode) } else { mode },
        permissions: chosen.permissions,
        sandbox,
        verify: a.verify.clone(),
        conversation: Some(conversation),
        ..openchef_engine::service::RunRequest::default()
    };
    let task = if pipeline {
        s.pipeline(req, false).await
    } else {
        s.run(req).await
    }
    .map_err(|e| e.to_string())?;
    if a.ask_first == Some(true) {
        record(s.set_ask_first(&task.id).await);
    }
    let note = format!("for conversation {conversation}: {why}");
    record(s.chef_action(&task.id, me, TOOL, &note).await);
    let mut out = format!(
        "started {} {} in {}",
        task.kind,
        task.id,
        conv.folder.display()
    );
    let summary = chosen.summary();
    if !summary.is_empty() {
        out.push_str(" with the user's choices: ");
        out.push_str(&summary);
    }
    if let Some((agent, why)) = s.stands_in(&task) {
        let runs = agent.runs();
        let told = format!("; {runs} {NOT_YOUR_PICK}: {why}. Tell the user who does it");
        out.push_str(&told);
    }
    Ok(out)
}

/// What Chef chose for a new task: the model (agent, `runtime:model`) and what the work
/// needs its agent to take in (D-096).
pub(super) struct Pick {
    pub(super) model: Option<(String, String)>,
    pub(super) needs: Vec<openchef_core::Capability>,
}

/// `start_task`'s `needs`, parsed.
fn needs_of(a: &Args) -> Result<Vec<openchef_core::Capability>, String> {
    let mut out = Vec::new();
    for n in a.needs.iter().flatten() {
        let c = n.parse().map_err(|e| format!("start_task: needs: {e}"))?;
        if !out.contains(&c) {
            out.push(c);
        }
    }
    Ok(out)
}

/// `v` parsed, if given.
pub(super) fn parsed<T>(what: &str, v: Option<&str>) -> Result<Option<T>, String>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    v.filter(|v| !v.is_empty())
        .map(|v| v.parse().map_err(|e| format!("{what}: {e}")))
        .transpose()
}

/// `council_plans`: every member's plan of a council task (D-101), its score, the one
/// chosen, and each member's ranking and critique.
pub(super) async fn council_plans(s: &Service, a: &Args) -> Result<String, String> {
    let id = task_of("council_plans", a)?;
    let plans = s.council(&id).await.map_err(|e| e.to_string())?;
    if plans.is_empty() {
        return Ok(format!("task {id} had no council"));
    }
    let mut out = format!("council of task {id} ({} plans):\n", plans.len());
    for p in &plans {
        let model = if p.model.is_empty() {
            "default"
        } else {
            p.model.as_str()
        };
        let chosen = if p.chosen { ", CHOSEN" } else { "" };
        for part in [
            format!(
                "\n## Plan {} — {} ({} · {model}), score {}{chosen}\n",
                p.label, p.agent, p.runtime, p.score
            ),
            format!("ranking: {}\n", p.ranking.as_deref().unwrap_or("none")),
            format!("critique: {}\n", p.critique.as_deref().unwrap_or("none")),
            format!("plan: {}\n", p.plan),
        ] {
            out.push_str(&part);
        }
    }
    Ok(out)
}

/// `task_status`: what a task did so far, without diffs.
pub(super) async fn task_status(s: &Service, a: &Args) -> Result<String, String> {
    let id = task_of("task_status", a)?;
    let d = s.get(&id).await.map_err(|e| e.to_string())?;
    let steps: Vec<String> = d
        .steps
        .iter()
        .map(|st| format!("{} {} — {}", st.index, st.status, one_line(&st.title)))
        .collect();
    let attempts: Vec<String> = d
        .attempts
        .iter()
        .map(|at| {
            format!(
                "{} {} {} on {}: {}",
                at.id,
                at.role,
                at.status,
                at.runs(),
                at.pool
            )
        })
        .collect();
    let findings: Vec<String> = d
        .findings
        .iter()
        .map(|f| format!("{} {}", f.status, finding_line(f)))
        .collect();
    let files: Vec<String> = s
        .changed_files(&id)
        .await
        .map_err(|e| e.to_string())?
        .iter()
        .map(|f| format!("{} +{} -{}", f.path, f.added, f.removed))
        .collect();
    let merged = s.merged_into(&d.task).await;
    let mut view = task_view(&d, &[], merged.as_deref(), time::OffsetDateTime::now_utc());
    let asked = s.open_question(&id).await.map_err(|e| e.to_string())?;
    add_question(&mut view, asked.as_ref());
    let away = openchef_store::ApprovalFilter {
        task: Some(id.clone()),
        deferred: true,
        limit: Some(20),
        ..openchef_store::ApprovalFilter::default()
    };
    add_deferred(
        &mut view,
        &s.approvals(away).await.map_err(|e| e.to_string())?,
    );
    let report = s.report(&id).await.map_err(|e| e.to_string())?;
    add_answers(&mut view, &report, openchef_engine::service::ANSWER);
    if report.merge == Some(openchef_engine::service::Merge::Nothing) {
        view["changed_nothing"] = serde_json::json!(true);
    }
    // The whole plan while it can be changed, in the form edit_plan takes: the steps'
    // titles alone made Chef present and rewrite a plan it had not read.
    if d.task.status == openchef_core::TaskStatus::AwaitingApproval {
        view["plan"] = serde_json::json!(openchef_engine::plan::Plan::from_steps(
            &openchef_engine::service::title(&d.task.prompt),
            &d.steps,
        ));
    }
    if let Some(o) = view.as_object_mut() {
        drop(o.insert("changed_files".into(), serde_json::json!(files)));
        drop(o.insert("steps".into(), serde_json::json!(steps)));
        drop(o.insert("attempt_list".into(), serde_json::json!(attempts)));
        drop(o.insert("findings".into(), serde_json::json!(findings)));
    }
    Ok(view.to_string())
}

/// A failed record leaves the action done; the daemon log says so.
pub(super) fn record(r: Result<(), openchef_engine::service::Error>) {
    if let Err(e) = r {
        use std::io::Write as _;
        // The daemon log is best effort.
        let _logged = writeln!(std::io::stderr(), "chef: action not recorded: {e}");
    }
}

/// Chef decided a request the user settled first (D-068): the user's decision stands,
/// and Chef's is recorded as superseded, not refused.
pub(super) async fn superseded(
    s: &Service,
    me: &str,
    tool: &str,
    id: i64,
    why: &str,
) -> Result<String, String> {
    let a = s.approval(id).await.map_err(|e| e.to_string())?;
    if !a.chef || a.decided_by != Some(openchef_core::DecidedBy::User) {
        return Err(format!("request {id} is not pending"));
    }
    let note = format!("request {id}: {why}; superseded by the user");
    if let Some(task) = &a.task_id {
        record(s.chef_action(task, me, tool, &note).await);
    }
    Ok(format!(
        "request {id} was already {} by the user; their decision stands",
        a.status
    ))
}

/// `approve` / `deny`: only a pending permission request, never a question.
pub(super) async fn decide(s: &Service, me: &str, tool: &str, a: &Args) -> Result<String, String> {
    let why = text_of(tool, "reason", a.reason.as_deref())?;
    let id = a
        .request
        .ok_or_else(|| format!("{tool} needs a request id"))?;
    let open = openchef_store::ApprovalFilter {
        pending: true,
        ..openchef_store::ApprovalFilter::default()
    };
    let pending = s.approvals(open).await.map_err(|e| e.to_string())?;
    let Some(req) = pending.iter().find(|r| r.id == id) else {
        return superseded(s, me, tool, id, &why).await;
    };
    if req.kind == openchef_core::ApprovalKind::Question {
        return Err(format!(
            "request {id} is a question: use answer or hand_over"
        ));
    }
    // Chef's own request (D-089) has no task and is never Chef's to decide.
    let (true, Some(task)) = (req.chef, req.task_id.clone()) else {
        return Err(format!("request {id} is the user's to decide"));
    };
    let (status, done) = if tool == "approve" {
        (openchef_core::ApprovalStatus::Allowed, "allowed")
    } else {
        (openchef_core::ApprovalStatus::Denied, "denied")
    };
    let decided = s
        .decide_as(
            id,
            status,
            Some(format!("Chef: {why}")),
            openchef_core::DecidedBy::Chef,
        )
        .await;
    match decided {
        Ok(_) => {}
        Err(e @ openchef_engine::service::Error::Settled { .. }) => {
            // Not the user's: Chef's own decision, held for the user (D-068), is final.
            return superseded(s, me, tool, id, &why)
                .await
                .map_err(|_| e.to_string());
        }
        Err(e) => return Err(e.to_string()),
    }
    record(
        s.chef_action(&task, me, tool, &format!("request {id}: {why}"))
            .await,
    );
    Ok(format!("request {id} {done}"))
}

/// `answer` and `hand_over` (D-105): an agent's question marked Chef's, answered for the
/// user or passed on to them.
pub(super) async fn answer(s: &Service, me: &str, tool: &str, a: &Args) -> Result<String, String> {
    let why = text_of(tool, "reason", a.reason.as_deref())?;
    let id = a
        .request
        .ok_or_else(|| format!("{tool} needs a request id"))?;
    let asked = s.approval(id).await.map_err(|e| e.to_string())?;
    if asked.kind != openchef_core::ApprovalKind::Question {
        return Err(format!("request {id} is no question: use approve or deny"));
    }
    if asked.status != openchef_core::ApprovalStatus::Pending {
        return superseded(s, me, tool, id, &why).await;
    }
    let (true, Some(task)) = (asked.chef, asked.task_id) else {
        return Err(format!("request {id} is the user's to answer"));
    };
    let done = if tool == "answer" {
        let text = text_of(tool, "text", a.text.as_deref())?;
        s.decide_as(
            id,
            openchef_core::ApprovalStatus::Answered,
            Some(text),
            openchef_core::DecidedBy::Chef,
        )
        .await
        .map_err(|e| e.to_string())?;
        "answered"
    } else {
        s.hand_over(id).await.map_err(|e| e.to_string())?;
        "with the user now"
    };
    record(
        s.chef_action(&task, me, tool, &format!("request {id}: {why}"))
            .await,
    );
    Ok(format!("request {id} {done}"))
}

/// Whether Chef started `task` with `start_task`; every other task is the user's (#246).
pub(super) async fn chef_started(
    s: &Service,
    task: &openchef_core::TaskId,
) -> Result<bool, String> {
    let d = s.get(task).await.map_err(|e| e.to_string())?;
    Ok(started_by_chef(&d.chef))
}

/// Whether these recorded Chef actions include the task's `start_task`.
pub(super) fn started_by_chef(actions: &[openchef_store::ChefActionRow]) -> bool {
    actions.iter().any(|c| did(c, "start_task"))
}

/// How the record of a refused call begins.
const REFUSED: &str = "refused: ";

/// Whether this record is a call of `tool` that was carried out: a refused one is
/// recorded too, and gives Chef nothing.
pub(super) fn did(action: &openchef_store::ChefActionRow, tool: &str) -> bool {
    action.tool == tool && !action.message.starts_with(REFUSED)
}

/// `change_request`: what the user wants differently in work under way (D-111).
async fn change_request(s: &Service, me: &str, a: &Args) -> Result<String, String> {
    pub(super) const TOOL: &str = "change_request";
    let id = task_of(TOOL, a)?;
    let text = text_of(TOOL, "text", a.text.as_deref())?;
    let told = s
        .change_request(&id, &text)
        .await
        .map_err(|e| e.to_string())?;
    record(s.chef_action(&id, me, TOOL, &text).await);
    Ok(if told == 0 {
        "kept with the task; nobody is implementing right now, so steps already finished do not \
         have it: check the result for it, and start a task when it is missing"
            .to_owned()
    } else {
        format!("kept with the task, and {told} agent(s) at work were told")
    })
}

/// `message`, `restart`, `reassign`: an order to a running implementer (R7.C2b).
pub(super) async fn steer(
    s: &Service,
    me: &str,
    tool: &str,
    a: &Args,
    model: Option<(String, String)>,
) -> Result<String, String> {
    let id = task_of(tool, a)?;
    let attempt = a
        .attempt
        .ok_or_else(|| format!("{tool} needs an attempt"))?;
    let (order, note) = match tool {
        "message" => {
            let text = text_of(tool, "text", a.text.as_deref())?;
            let why = text_of(tool, "reason", a.reason.as_deref())?;
            let note = format!("{text} (reason: {why})");
            (openchef_engine::Order::Message(text), note)
        }
        "restart" => {
            let why = text_of(tool, "reason", a.reason.as_deref())?;
            (openchef_engine::Order::Restart(why.clone()), why)
        }
        _ => {
            let why = text_of(tool, "reason", a.reason.as_deref())?;
            let (agent, model) = match model {
                // Chef's model names its CLI's agent (D-092).
                Some((agent, pin)) => (agent, Some(pin)),
                None => (reassign_to(s, &id, attempt, a).await?, None),
            };
            let on = model
                .as_deref()
                .map_or_else(String::new, |m| format!(" ({m})"));
            let note = format!("to {agent}{on}: {why}");
            (
                openchef_engine::Order::Reassign {
                    agent,
                    reason: why,
                    model,
                },
                note,
            )
        }
    };
    s.steer(&id, attempt, order)
        .await
        .map_err(|e| e.to_string())?;
    record(
        s.chef_action(&id, me, tool, &format!("attempt {attempt}: {note}"))
            .await,
    );
    Ok(format!("attempt {attempt}: {tool} sent"))
}

/// The agent `reassign` moves the attempt to: the named `agent`, or the router's pick
/// among `runtime`'s agents (D-069); exactly one of the two.
pub(super) async fn reassign_to(
    s: &Service,
    id: &openchef_core::TaskId,
    attempt: i64,
    a: &Args,
) -> Result<String, String> {
    match (&a.agent, &a.runtime) {
        (Some(agent), None) => Ok(agent.clone()),
        // A native runtime or an ACP agent's registry id (D-095); one no agent runs on
        // is refused by the router.
        (None, Some(runtime)) => s
            .route_runtime(id, attempt, runtime.trim())
            .await
            .map_err(|e| e.to_string()),
        _ => Err("reassign needs exactly one of agent or runtime".to_owned()),
    }
}

/// `edit_plan`: the planner's validation applies.
pub(super) async fn edit_plan(s: &Service, me: &str, a: &Args) -> Result<String, String> {
    let tool = "edit_plan";
    let (id, why) = (
        task_of(tool, a)?,
        text_of(tool, "reason", a.reason.as_deref())?,
    );
    let given = a.plan.as_ref().ok_or("edit_plan needs a plan")?;
    let plan = given
        .as_str()
        .map_or_else(
            || openchef_engine::plan::parse(Some(given), ""),
            |text| openchef_engine::plan::parse(None, text),
        )
        .map_err(|problems| format!("the plan is not valid: {}", problems.join("; ")))?;
    let now = s.get(&id).await.map_err(|e| e.to_string())?.steps;
    if let Some(n) = cut_instructions(&plan, &now) {
        return Err(format!(
            "step {n} has only the start of its instructions: read the whole plan with \
             task_status first"
        ));
    }
    let steps = s
        .edit_plan_by_chef(&id, &plan)
        .await
        .map_err(|e| e.to_string())?;
    // #460: the task's own check follows the note, or it fails the finished work.
    let verify = match a.verify.as_deref().map(str::trim) {
        None => String::new(),
        Some(v) => {
            let v = Some(v.to_owned()).filter(|v| !v.is_empty());
            let said = v
                .as_deref()
                .map_or_else(|| "dropped".to_owned(), |v| format!("now `{v}`"));
            s.set_verify_by_chef(&id, v)
                .await
                .map_err(|e| e.to_string())?;
            format!("; the task's verification is {said}")
        }
    };
    record(
        s.chef_action(
            &id,
            me,
            tool,
            &format!("{} steps{verify}: {why}", steps.len()),
        )
        .await,
    );
    Ok(format!(
        "task {id}: plan replaced, {} steps{verify}",
        steps.len()
    ))
}

/// `add_step` / `remove_step`: one step of a plan awaiting approval, through
/// `edit_plan`'s consent and validation. A verified step is never removed.
pub(super) async fn change_step(
    s: &Service,
    me: &str,
    tool: &str,
    a: &Args,
) -> Result<String, String> {
    let (id, why) = (
        task_of(tool, a)?,
        text_of(tool, "reason", a.reason.as_deref())?,
    );
    let detail = s.get(&id).await.map_err(|e| e.to_string())?;
    let mut plan = openchef_engine::plan::Plan::from_steps(
        &openchef_engine::service::title(&detail.task.prompt),
        &detail.steps,
    );
    let note = if tool == "add_step" {
        let raw = a.step.clone().ok_or("add_step needs a step")?;
        let step: openchef_engine::plan::PlanStep =
            serde_json::from_value(raw).map_err(|e| format!("the step is not valid: {e}"))?;
        let len = plan.steps.len();
        let at = match a.after {
            None => len,
            Some(after) => usize::try_from(after)
                .ok()
                .filter(|at| *at <= len)
                .ok_or_else(|| format!("no step {after} to add after"))?,
        };
        let title = step.title.trim().to_owned();
        plan.insert(at, step);
        format!("step {} {title:?}", at + 1)
    } else {
        let number = a
            .step
            .as_ref()
            .and_then(serde_json::Value::as_i64)
            .ok_or("remove_step needs a step number")?;
        let pos = usize::try_from(number)
            .ok()
            .and_then(|k| k.checked_sub(1))
            .filter(|k| *k < plan.steps.len())
            .ok_or_else(|| format!("no step {number}"))?;
        if detail
            .steps
            .get(pos)
            .is_some_and(|st| st.verified_commit.is_some())
        {
            return Err(format!("step {number} is verified"));
        }
        let gone = plan.remove(pos);
        format!("step {number} {:?}", gone.title)
    };
    let steps = s
        .edit_plan_by_chef(&id, &plan)
        .await
        .map_err(|e| e.to_string())?;
    record(
        s.chef_action(&id, me, tool, &format!("{note}: {why}"))
            .await,
    );
    Ok(format!("task {id}: {} steps", steps.len()))
}

/// A merge's `outcome` with what the user must hear when no command checked the work:
/// it comes in all the same, but never silently.
fn said_unchecked(outcome: String, unchecked: &[u32]) -> String {
    if unchecked.is_empty() {
        return outcome;
    }
    let steps: Vec<String> = unchecked.iter().map(u32::to_string).collect();
    format!(
        "{outcome}; tell the user plainly: no command checked this work (step {})",
        steps.join(", ")
    )
}

/// `merge_task`'s answer for a merge that went in, with the project's hooks that did
/// not run (#575) for Chef to pass on.
async fn merged_line(s: &Service, t: &openchef_core::Task, commit: &str) -> String {
    let said = format!(
        "merged into {} at {}",
        t.base_branch.as_deref().unwrap_or("HEAD"),
        commit.chars().take(12).collect::<String>()
    );
    let hooks = s.commit_hooks(t).await;
    if hooks.is_empty() {
        said
    } else {
        format!(
            "{said}; tell the user: {}",
            openchef_engine::service::hooks_note(&hooks)
        )
    }
}
