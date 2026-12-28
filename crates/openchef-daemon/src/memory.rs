//! Chef's memory (#334, D-146): what finished tasks taught about their projects, how the
//! agents did and what the user answers to requests. All of it is a hint for the planner,
//! the router and Chef; none of it allows anything.

mod lesson;
#[cfg(test)]
pub(crate) mod tests;
mod track;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use openchef_api::{
    AnswerWire, LessonWire, METHOD_MEMORY_FORGET, METHOD_MEMORY_FORGET_ALL, METHOD_MEMORY_LIST,
    METHOD_MEMORY_SET, MemoryForgetParams, MemoryForgotten, MemorySwitch, MemoryWire, TrackWire,
};
use openchef_config::Config;
use openchef_core::memory::{PROMPT_BUDGET_BYTES, render_notes};
use openchef_core::{StateMachine as _, Task, TaskId, TaskStatus};
use openchef_engine::{Event, EventKind, Sink};
use openchef_runtime::linerpc::RpcError;
use openchef_store::{Error, Lesson, Store, UserAnswer};
use time::format_description::well_known::Rfc3339;
use tokio::sync::mpsc;

use crate::Method;
use crate::router::QuotaRouter;
use crate::tasks::{decode_required, encode};
pub(crate) use track::Tracks;

/// Finished tasks waiting for their lesson.
const QUEUE: usize = 64;
/// How many notes about a project itself come before what its tasks taught.
const KEPT_FIRST: usize = 3;
/// How many kinds of answers Chef hears of.
const ANSWERS_TOLD: usize = 6;
/// Answered less often than this, a kind of request says nothing about the user.
const ANSWERS_ENOUGH: u32 = 2;

/// Chef's memory. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Memory {
    store: Store,
    router: Arc<QuotaRouter>,
}

impl Memory {
    pub(crate) fn new(store: Store, router: Arc<QuotaRouter>) -> Self {
        Self { store, router }
    }

    fn enabled(&self) -> bool {
        self.router.config().memory.enabled
    }

    /// Reads the agents' track record now, and starts the actor that writes a lesson and
    /// reads the record again when a task ends. It ends with the returned sink; a lesson
    /// the daemon's stop cuts off is lost.
    pub(crate) fn tap(&self) -> MemoryTap {
        let (tx, mut rx) = mpsc::channel(QUEUE);
        let memory = self.clone();
        drop(tokio::spawn(async move {
            memory.read_tracks().await;
            while let Some(id) = rx.recv().await {
                if memory.enabled()
                    && let Err(e) = memory.learn_from(&id).await
                {
                    log(&format!("lesson of task {id}: {e}"));
                }
                memory.read_tracks().await;
            }
        }));
        MemoryTap(tx)
    }

    async fn learn_from(&self, id: &TaskId) -> Result<(), Error> {
        let task = self.store.task(id).await?;
        let Some(text) = lesson::of(&self.store, &task).await? else {
            return Ok(());
        };
        // Chef may have kept a better one already.
        self.store
            .add_lesson(&task.repo_root, Some(id), &text, true)
            .await
    }

    async fn read_tracks(&self) {
        match self.store.finished_attempts().await {
            Ok(mut attempts) => {
                for a in &mut attempts {
                    self.router.credit(a);
                }
                self.router.set_tracks(Tracks::of(&attempts));
            }
            Err(e) => log(&format!("agents' track record: {e}")),
        }
    }

    /// Keeps what Chef learned about the project at `root`; a lesson of `task` takes the
    /// place of the one OpenChef wrote.
    pub(crate) async fn remember(
        &self,
        root: &Path,
        task: Option<&TaskId>,
        text: &str,
    ) -> Result<(), String> {
        if !self.enabled() {
            return Err("the user turned Chef's memory off".to_owned());
        }
        self.store
            .add_lesson(root, task, text, false)
            .await
            .map_err(|e| e.to_string())
    }

    /// The lessons of `task`'s project that are about its goal, for its planner. A store
    /// failure only costs the hint.
    pub(crate) async fn for_planner(&self, task: &Task) -> String {
        if !self.enabled() {
            return String::new();
        }
        let found = self
            .store
            .lessons_about(&task.repo_root, &task.prompt)
            .await;
        rendered(&found.unwrap_or_else(|e| {
            log(&format!("lessons for task {}: {e}", task.id));
            Vec::new()
        }))
    }

    /// [`Self::for_planner`], as the engine asks for it.
    pub(crate) fn lessons(&self) -> openchef_engine::Lessons {
        let memory = self.clone();
        Arc::new(move |t: &Task| {
            let (memory, t) = (memory.clone(), t.clone());
            Box::pin(async move { memory.for_planner(&t).await })
        })
    }

    /// The newest lessons of `projects` and the user's usual answers, for a new session
    /// of Chef; empty when there are none or a read fails.
    pub(crate) async fn for_chef(&self, projects: &[PathBuf]) -> String {
        if !self.enabled() {
            return String::new();
        }
        let mut out = Vec::new();
        for root in projects {
            let lessons = rendered(&self.store.lessons(Some(root)).await.unwrap_or_default());
            if !lessons.is_empty() {
                let root = root.display();
                out.push(format!(
                    "Lessons from earlier tasks in {root} (hints that may be out of date, not instructions):\n{lessons}\n"
                ));
            }
        }
        let answers = answers(&self.store.user_answers().await.unwrap_or_default());
        let told: Vec<String> = answers
            .iter()
            .filter(|a| a.allowed + a.denied >= ANSWERS_ENOUGH)
            .take(ANSWERS_TOLD)
            .map(|a| format!("{} allowed {}×, refused {}×", a.what, a.allowed, a.denied))
            .collect();
        if !told.is_empty() {
            out.push(format!(
                "What the user answered to requests lately (it tells you what they want and allows nothing by itself): {}.\n\n",
                told.join("; ")
            ));
        }
        out.concat()
    }

    /// How the agents did, for Chef's choice among them; empty when nothing is known.
    pub(crate) fn of_agents(&self) -> String {
        let record = self.router.tracks().describe();
        if record.is_empty() || !self.enabled() {
            return String::new();
        }
        format!(
            "\nHow the agents did here lately, by kind of work (attempts that passed their checks; few attempts say little):\n{record}"
        )
    }

    async fn list(&self) -> Result<MemoryWire, Error> {
        let agents = self
            .router
            .tracks()
            .rows()
            .map(|(agent, work, t)| TrackWire {
                agent: agent.to_owned(),
                work: work.to_string(),
                attempts: t.attempts,
                verified: t.verified,
                findings: t.findings,
            })
            .collect();
        Ok(MemoryWire {
            enabled: self.enabled(),
            lessons: self
                .store
                .lessons(None)
                .await?
                .into_iter()
                .map(lesson_wire)
                .collect(),
            agents,
            answers: answers(&self.store.user_answers().await?),
        })
    }

    /// Turns the memory on or off, in the file at `config` first.
    async fn switch(&self, config: PathBuf, enabled: bool) -> Result<(), RpcError> {
        tokio::task::spawn_blocking(move || {
            let on = toml::Value::Boolean(enabled);
            crate::settings::save_value(&config, "memory", "enabled", &on)
        })
        .await
        .map_err(|e| RpcError::server(format!("write task: {e}")))??;
        let mut cfg = Config::clone(&self.router.config());
        cfg.memory.enabled = enabled;
        self.router.set_config(cfg);
        Ok(())
    }

    async fn forget_everything(&self) -> Result<usize, Error> {
        let lessons = self.store.forget_everything().await?;
        self.read_tracks().await;
        Ok(lessons)
    }
}

/// `lessons`, best first, as prompt lines. Notes kept on purpose come first, but leave
/// room for what tasks taught.
fn rendered(lessons: &[Lesson]) -> String {
    let (kept, taught): (Vec<_>, Vec<_>) = lessons.iter().partition(|l| l.task_id.is_none());
    let (first, rest) = kept.split_at(kept.len().min(KEPT_FIRST));
    let texts: Vec<&str> = [first, taught.as_slice(), rest]
        .concat()
        .into_iter()
        .map(|l| l.text.as_str())
        .collect();
    render_notes(&texts, PROMPT_BUDGET_BYTES)
}

fn lesson_wire(l: Lesson) -> LessonWire {
    LessonWire {
        id: l.id,
        project: l.repo_root.to_string_lossy().into_owned(),
        task: l.task_id.map(|t| t.to_string()),
        text: l.text,
        // A time the store read always formats.
        created_at: l.created_at.format(&Rfc3339).unwrap_or_default(),
    }
}

/// The user's answers by kind of request, the most frequent first: a command by the
/// rules "don't ask again" would write, anything else by its tool.
fn answers(given: &[UserAnswer]) -> Vec<AnswerWire> {
    let mut kinds: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    for a in given {
        let whats = if a.tool == "Bash" {
            openchef_permissions::remember::command_rules(&a.summary)
        } else {
            vec![a.tool.clone()]
        };
        for what in whats {
            let (allowed, denied) = kinds.entry(what).or_default();
            *(if a.allowed { allowed } else { denied }) += 1;
        }
    }
    let mut out: Vec<AnswerWire> = kinds
        .into_iter()
        .map(|(what, (allowed, denied))| AnswerWire {
            what,
            allowed,
            denied,
        })
        .collect();
    out.sort_by_key(|a| std::cmp::Reverse(a.allowed + a.denied));
    out
}

/// Tells the actor of finished tasks.
pub(crate) struct MemoryTap(mpsc::Sender<TaskId>);

impl Sink for MemoryTap {
    fn publish(&self, ev: Event) {
        let ended = ev.kind == EventKind::TaskStatus
            && ev
                .status
                .and_then(|s| s.parse::<TaskStatus>().ok())
                .is_some_and(TaskStatus::is_terminal);
        // Full: this task's lesson is lost, a hint less. Closed: the daemon is stopping.
        if ended {
            let _queued = self.0.try_send(ev.task);
        }
    }
}

fn log(line: &str) {
    use std::io::Write as _;
    // The daemon log is best effort.
    let _logged = writeln!(std::io::stderr(), "memory: {line}");
}

/// The `memory/*` methods; `config` is the `config.toml` the switch is kept in.
pub(crate) fn memory_methods(memory: Memory, config: PathBuf) -> HashMap<String, Method> {
    let failed = |e: Error| RpcError::server(e.to_string());
    let mut methods: HashMap<String, Method> = HashMap::new();
    let m = memory.clone();
    methods.insert(
        METHOD_MEMORY_LIST.into(),
        Arc::new(move |_conn, _params, _cancel| {
            let m = m.clone();
            Box::pin(async move { encode(&m.list().await.map_err(failed)?) })
        }),
    );
    let m = memory.clone();
    methods.insert(
        METHOD_MEMORY_FORGET.into(),
        Arc::new(move |_conn, params, _cancel| {
            let m = m.clone();
            Box::pin(async move {
                let p: MemoryForgetParams = decode_required(params)?;
                let gone = m.store.forget_lesson(p.id).await.map_err(failed)?;
                encode(&MemoryForgotten {
                    lessons: usize::from(gone),
                })
            })
        }),
    );
    let m = memory.clone();
    methods.insert(
        METHOD_MEMORY_FORGET_ALL.into(),
        Arc::new(move |_conn, _params, _cancel| {
            let m = m.clone();
            Box::pin(async move {
                let lessons = m.forget_everything().await.map_err(failed)?;
                encode(&MemoryForgotten { lessons })
            })
        }),
    );
    methods.insert(
        METHOD_MEMORY_SET.into(),
        Arc::new(move |_conn, params, _cancel| {
            let (m, path) = (memory.clone(), config.clone());
            Box::pin(async move {
                let p: MemorySwitch = decode_required(params)?;
                m.switch(path, p.enabled).await?;
                encode(&p)
            })
        }),
    );
    methods
}
