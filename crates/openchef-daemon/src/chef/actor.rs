//! Chef's actor: the one task that owns Chef's session, turns triggers into digests
//! and turns, and moves Chef between agents (D-046, R7.C1b).

#[allow(clippy::wildcard_imports)]
use super::*;

/// The notice that a CLI served another model than the one asked for.
fn model_swap(ev: &Event) -> Option<&str> {
    ev.message
        .as_deref()
        .filter(|m| m.starts_with(openchef_engine::MODEL_SWAP))
}

/// Whether Chef needs to see `ev` itself (the rest only updates activity).
pub(super) fn triggers(ev: &Event) -> bool {
    match ev.kind {
        EventKind::AttemptStarted
        | EventKind::AttemptEnded
        | EventKind::Stagnated
        // Requests and decisions: Chef decides its own (D-046) and tells the user
        // about theirs (#172).
        | EventKind::ApprovalRequested
        | EventKind::ApprovalDecided
        // Which tasks are under way (D-155); only some wake Chef.
        | EventKind::TaskStatus => true,
        EventKind::Agent => matches!(
            ev.runtime.as_ref().map(|r| &r.body),
            Some(EventBody::ToolCall(_))
        ),
        // A CLI ran another model than Chef chose (D-097, #497 c).
        EventKind::Notice => model_swap(ev).is_some(),
        // A step that begins or ends asks nothing of Chef, and a turn reads its whole
        // session again: the heartbeat looks, and the task's end wakes it (D-149).
        EventKind::StepStarted
        | EventKind::StepFinished
        | EventKind::VerifyStarted
        | EventKind::VerifyFinished
        | EventKind::ReviewStarted
        | EventKind::ReviewFinished
        | EventKind::CouncilStarted
        | EventKind::CouncilFinished
        | EventKind::ArbitrationStarted
        | EventKind::ArbitrationFinished
        | EventKind::StepIntegrated
        | EventKind::AuditStarted
        | EventKind::AuditFinished
        | EventKind::ChefAction
        | EventKind::DeferredResumed
        | EventKind::DeferredFinished => false,
    }
}

/// Whether a task's new status needs Chef: it ended (done, failed), needs the user, or
/// waits for its plan to be approved. Chef said it would report and merge; a cancel is
/// the user's own and wakes nobody.
pub(super) fn wakes(ev: &Event) -> bool {
    ev.status
        .as_deref()
        .and_then(|s| s.parse::<TaskStatus>().ok())
        .is_some_and(wakes_chef)
}

/// Whether Chef hears of a task that is now `status`: it ended or waits for someone.
const fn wakes_chef(status: TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Done
            | TaskStatus::Failed
            | TaskStatus::NeedsAttention
            | TaskStatus::AwaitingApproval
    )
}

/// Whether a task's new status leaves none of its attempts running, whether or not each
/// reported its end (a cancel, a deferred turn stopped, #245; a task parked after an
/// error of the engine's own).
fn ends(ev: &Event) -> bool {
    ev.status
        .as_deref()
        .and_then(|s| s.parse::<TaskStatus>().ok())
        .is_some_and(|s| s.is_terminal() || s == TaskStatus::NeedsAttention)
}

/// Whether the user stopped a request Chef allowed (D-068).
pub(super) fn overruled(a: &openchef_core::Approval) -> bool {
    a.chef
        && a.decided_by == Some(openchef_core::DecidedBy::User)
        && a.answer
            .as_deref()
            .is_some_and(|t| t.starts_with(openchef_engine::service::OVERRULED))
}

/// What started a turn besides the user's messages: a turn that fails gives it back, so
/// a finished task or a waiting request is not forgotten with it.
#[derive(Default)]
pub(super) struct Taken {
    pending: BTreeSet<String>,
    notes: Vec<String>,
    ended: BTreeSet<String>,
}

/// The question whether Chef may leave its session for `to` while work is in hand
/// (D-155). Dropped, it goes from the user's screen.
pub(super) struct MoveQuestion {
    to: Agent,
    conversation: i64,
    cancel: CancellationToken,
    /// Settled, and whether with a yes.
    now: Option<bool>,
}

impl Drop for MoveQuestion {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// How the turn under way ends (D-156).
#[derive(Default)]
pub(super) struct LastWords {
    /// What Chef said last.
    said: Option<String>,
    /// The tool of a call that was refused or went another way, and why: Chef may not
    /// have read it.
    unread: Option<(String, String)>,
    /// The CLI was told to end the turn.
    over: bool,
}

/// The agent Chef should be on instead of its session's.
struct Wanted {
    home: Agent,
    to: Agent,
    why: String,
}

/// A request that waits for a decision.
pub(super) struct Waits {
    task: String,
    agent: String,
    until: time::OffsetDateTime,
    /// Chef decides it.
    chef: bool,
}

/// The heartbeat's trigger: it has its own clock.
const HEARTBEAT: &str = "heartbeat";

impl From<&crate::chat::Said> for Acting {
    fn from(m: &crate::chat::Said) -> Self {
        Self {
            conversation: m.conversation,
            folder: m.folder.clone().into(),
            permissions: m.choices.permissions,
        }
    }
}

pub(super) struct Actor {
    pub(super) kitchen: Arc<dyn Kitchen>,
    pub(super) runtimes: Runtimes,
    pub(super) settings: Settings,
    pub(super) activity: Activity,
    pub(super) ready: Arc<std::sync::atomic::AtomicBool>,
    pub(super) session: Option<Box<dyn DynSession>>,
    pub(super) agent: Option<Agent>,
    pub(super) busy: bool,
    pub(super) pending: BTreeSet<String>,
    /// What the user said since Chef's last turn, oldest first; handled before anything
    /// else (R7.O1).
    pub(super) said: Vec<crate::chat::Said>,
    /// The messages of the turn under way: back in `said` if the turn fails, so a
    /// message is never lost to a failed session.
    pub(super) in_flight: Vec<crate::chat::Said>,
    /// What else the turn under way was started with.
    pub(super) taken: Taken,
    /// The calls Chef's tools carried out since its last turn that answered, by key, with
    /// what each did: a retried turn hears them and does not run them again (#206).
    pub(super) acted: BTreeMap<String, String>,
    /// Chef must leave its agent before the next turn, and why (D-062).
    pub(super) leave: Option<String>,
    /// The successor's session to open for the next turn.
    pub(super) successor_open: Option<Opening>,
    /// No agent can be Chef until then; messages wait (D-062).
    pub(super) wait_until: Option<Instant>,
    /// The conversations told that Chef waits, so each hears it once per wait.
    pub(super) told_waiting: bool,
    /// Failed turns in a row; each doubles the pause before the next (D-062).
    pub(super) failures: u32,
    /// The messages whose conversation heard that Chef's turns keep failing, so each is
    /// told once, until a turn answers (#598).
    pub(super) told_failing: BTreeSet<i64>,
    /// The home agent Chef left for a successor or a ladder step; the conversations
    /// hear when it is back (D-063).
    pub(super) left: Option<String>,
    /// Who took over after more than one failed turn in a row: told when it answers, as
    /// with no network every agent fails in turn.
    pub(super) heir: Option<String>,
    /// The conversations the user spoke in lately, newest last: where Chef's own lines
    /// (who took over, when it continues) go.
    pub(super) talked: Vec<i64>,
    /// The state summary a rotated session starts from.
    pub(super) summary: Option<String>,
    pub(super) tools: BTreeMap<String, VecDeque<String>>,
    /// Tasks that ended since the last digest: shown in it although no longer active.
    pub(super) ended: BTreeSet<String>,
    /// Tasks that stopped or ended since the last turn, whose outcome the user must hear;
    /// `telling` are those of the turn under way (D-108).
    pub(super) untold: Vec<openchef_core::TaskId>,
    pub(super) telling: Vec<openchef_core::TaskId>,
    /// Tasks whose end Chef was asked to tell after a silent turn (#600).
    pub(super) asked_to_tell: BTreeSet<String>,
    /// Running attempts: their task, where they belong (`task step N`) and their agent.
    pub(super) attempts: BTreeMap<i64, (String, String, String)>,
    /// The tasks under way: planned, waiting for their approval or for quota, running or
    /// reviewed.
    pub(super) working: BTreeSet<String>,
    /// What the user is asked, or was, about a move (D-155).
    pub(super) question: Option<MoveQuestion>,
    /// The way back to this actor for what it waits for elsewhere.
    pub(super) me: mpsc::WeakSender<Command>,
    /// Requests waiting for a decision. An attempt whose
    /// agent waits for one is not stalled (#206).
    pub(super) deciding: BTreeMap<i64, Waits>,
    /// Attempts already reported as stalled; cleared when they speak again.
    pub(super) stalled: BTreeSet<i64>,
    /// The user's open requests, told in the conversation (#172).
    pub(super) user_waits: waits::UserWaits,
    /// What Chef should know at its next turn, which they do not start: requests the
    /// user overruled (D-068).
    pub(super) notes: Vec<String>,
    /// What the heartbeat counts from: Chef's last turn, or the start of the work when
    /// Chef had been idle for longer than a heartbeat.
    pub(super) last_turn: Option<Instant>,
    /// When Chef last checked whether to move to another agent.
    pub(super) rechecked: Option<Instant>,
    /// The conversation Chef handles and its project (D-089): set by the newest user
    /// message of a turn, or by `set_project`. Chef's tools act there.
    pub(super) acting: Option<Acting>,
    /// The conversation the open session serves: each has its own (D-110 amends D-089),
    /// so a new conversation never goes on with another's talk.
    pub(super) session_for: Option<i64>,
    /// The conversations the open session already knows; another one is briefed with
    /// where it left off (D-089).
    pub(super) briefed: BTreeSet<i64>,
    /// The conversations whose sessions have the user's connectors (D-160).
    pub(super) connected: BTreeSet<i64>,
    /// The open session goes on in a new process, with them, at the next turn.
    pub(super) reopen: bool,
    /// Stops the turn under way (the daemon stopping).
    pub(super) stop: CancellationToken,
    /// Reaches the turn under way.
    pub(super) speak: Option<mpsc::UnboundedSender<Word>>,
    /// What the turn under way does, for the user's screen.
    pub(super) doing: Doing,
    /// When Chef last spoke in each conversation since its last turn that answered.
    pub(super) spoke: HashMap<i64, Instant>,
    pub(super) words: LastWords,
    pub(super) status: Status,
}

impl Actor {
    pub(super) async fn run(mut self, mut rx: mpsc::Receiver<Command>) {
        let (done_tx, mut done_rx) = mpsc::channel::<Done>(1);
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                cmd = rx.recv() => match cmd {
                    Some(Command::Event(ev)) => self.event(&ev),
                    Some(Command::Said(said)) => {
                        self.heard_in(said.conversation);
                        self.reach(&said);
                        self.said.push(said);
                        // The user may have repaired what failed: no pause for them.
                        if self.failures > 0 && !self.told_waiting {
                            self.wait_until = None;
                        }
                    }
                    Some(Command::Left(said, tasks)) => {
                        self.left_untold(&tasks);
                        self.left_unanswered(said);
                    }
                    Some(Command::Status(reply)) => {
                        let mut status = self.status.clone();
                        status.doing.clone_from(
                            &self.doing.lock().unwrap_or_else(PoisonError::into_inner),
                        );
                        drop(reply.send(status));
                    }
                    Some(Command::Interrupt(reply)) => {
                        self.speak(Word::Stop);
                        // The caller may have gone; Chef stops either way.
                        let _sent = reply.send(());
                    }
                    Some(Command::Settings(reply)) => {
                        // The caller may have gone; nothing changed.
                        let _sent = reply.send(self.settings);
                    }
                    Some(Command::Configure(settings, reply)) => {
                        // `recheck` is no `[chef]` key; the actor keeps its own.
                        let recheck = self.settings.recheck;
                        self.settings = Settings { recheck, ..settings };
                        // The caller may have gone; the values are held either way.
                        let _held = reply.send(());
                    }
                    Some(Command::Moved(said)) => self.goes_on_in(said),
                    Some(Command::Connect(reply)) => {
                        // The caller may have gone; they load either way.
                        let _sent = reply.send(self.connect());
                    }
                    Some(Command::Words(words)) => self.heard_words(words),
                    Some(Command::Nominate(agent, reason)) => {
                        self.status.successor = Some((agent, reason));
                    }
                    Some(Command::Recheck) => {
                        self.rechecked = None;
                        // A Chef waiting for an agent looks again now.
                        self.wait_until = self.wait_until.map(|_| Instant::now());
                        self.chosen_anew();
                    }
                    Some(Command::MoveAnswered(to, now)) => self.move_answered(&to, now),
                    Some(Command::Ran(key, reply)) => {
                        drop(reply.send(self.acted.get(&key).cloned()));
                    }
                    Some(Command::Answers(conversation, task, reply)) => {
                        let ended = self.telling.contains(&task) || self.untold.contains(&task);
                        // `said`: written while this turn runs, which it may have read.
                        let mut asked = self.in_flight.iter().chain(&self.said);
                        let asked = asked.any(|m| m.conversation == conversation);
                        // The caller may have gone; nothing changed.
                        let _sent = reply.send(asked && !ended);
                    }
                    Some(Command::Acted(key, done, reply)) => {
                        self.has_acted(key, done);
                        // The caller may have gone; the call is recorded either way.
                        let _held = reply.send(());
                    }
                    Some(Command::Stop(reply)) => {
                        self.stop.cancel();
                        if self.busy
                            && let Ok(Some(done)) = tokio::time::timeout(STOP_WAIT, done_rx.recv()).await
                        {
                            self.finished(done);
                        }
                        self.close().await;
                        // Stop's caller may have gone; the actor ends either way.
                        let _replied = reply.send(());
                        return;
                    }
                    None => {
                        self.close().await;
                        return;
                    }
                },
                Some(done) = done_rx.recv() => self.finished(done),
                _ = tick.tick() => self.tick(),
            }
            if !self.busy
                && self.wait_until.is_none_or(|t| Instant::now() >= t)
                && (!self.said.is_empty() || !self.pending.is_empty())
            {
                self.begin(done_tx.clone());
            }
        }
    }

    /// A call of the turn under way went through; only its retry can repeat it.
    fn has_acted(&mut self, key: String, done: String) {
        if !self.busy {
            return;
        }
        // A task that ended while this turn ran is told now; the next turn's note would
        // only say so again.
        if key.starts_with("say ") {
            self.untold.retain(|t| !key.contains(t.as_str()));
        }
        // Asked again, and this time it went through.
        let tool = key.split(' ').next();
        if self.words.unread.as_ref().map(|(t, _)| t.as_str()) == tool {
            self.words.unread = None;
        }
        self.acted.insert(key, done);
    }

    /// Chef needs the user's connectors: its session goes on with them at the next turn,
    /// which starts by itself. The conversation keeps them.
    fn connect(&mut self) -> Connectors {
        let claude = self.agent.as_ref().is_some_and(|a| a.runtime == "claude");
        let (true, true, Some(c)) = (claude, self.busy, self.conversation()) else {
            return Connectors::None;
        };
        if !self.connected.insert(c) {
            return if self.reopen {
                Connectors::Loading
            } else {
                Connectors::Loaded
            };
        }
        self.reopen = true;
        self.want(format!(
            "the user's connectors are loaded in conversation {c}: go on with what you needed them for"
        ));
        Connectors::Loading
    }

    fn heard_words(&mut self, words: Words) {
        match words {
            Words::Spoke(conversation, text) if self.busy => {
                let _before = self.spoke.insert(conversation, Instant::now());
                self.words.said = Some(text);
            }
            // Outside a turn there is nothing it could answer.
            Words::Spoke(..) => {}
            Words::MustRead(tool, why) => self.must_read(tool, why),
            Words::Unread(reply) => {
                let what = self.words.unread.take();
                // The caller may have gone; it was told either way.
                let _sent = reply.send(what.map(|(tool, why)| format!("{tool}: {why}")));
            }
            Words::Ends(decided, reply) => {
                // The caller may have gone; the turn then goes on by itself.
                let _sent = reply.send(self.turn_ends(decided));
            }
        }
    }

    /// A call of this turn was refused or went another way than asked for.
    fn must_read(&mut self, tool: String, why: String) {
        if !self.busy {
            return;
        }
        if self.words.over {
            // The user was told before it ran, and this turn reads nothing more.
            self.want(format!(
                "your call {tool} went another way after your last message ({}): tell the user \
                 what is true",
                one_line(&why)
            ));
        } else {
            self.words.unread = Some((tool, why));
        }
    }

    /// Whether the turn may end with the call under way, which decided the request
    /// `decided`: not while the user wrote something, another request waits for Chef or it
    /// has a refusal to read.
    fn turn_ends(&mut self, decided: Option<i64>) -> bool {
        let here = self.conversation();
        let wrote = self.said.iter().any(|m| Some(m.conversation) == here);
        let asked = |(id, w): (&i64, &Waits)| w.chef && Some(*id) != decided;
        let ends =
            self.busy && !wrote && self.words.unread.is_none() && !self.deciding.iter().any(asked);
        // Only Claude has the hook; elsewhere Chef reads on and sees what comes back.
        self.words.over |= ends && self.agent.as_ref().is_some_and(|a| a.runtime == "claude");
        ends
    }

    /// `set_project` moved the work. The moving turn's session stays confined to the old
    /// folder (#459): the next turn opens one in the project and goes on with `said`,
    /// before anything the user wrote elsewhere meanwhile.
    fn goes_on_in(&mut self, said: crate::chat::Said) {
        self.heard_in(said.conversation);
        self.notes.push(format!(
            "moved conversation {} to {}: continue the user's request there",
            said.conversation, said.folder
        ));
        self.acting = Some(Acting::from(&said));
        // The turn that moved the work still runs in the old folder.
        self.kitchen.heard(None);
        self.said.insert(0, said);
    }

    /// Tasks that stopped or ended while the last daemon went down: its Chef heard of them
    /// in memory only, and a done task nobody tells of is never merged.
    fn left_untold(&mut self, tasks: &[openchef_core::Task]) {
        for t in tasks.iter().filter(|t| wakes_chef(t.status)) {
            // One this daemon parked at its own start is heard of already.
            let id = t.id.as_str();
            if self.ended.contains(id) || self.taken.ended.contains(id) {
                continue;
            }
            self.notes.push(format!(
                "the daemon stopped before you told the user about task {}: you may have \
                 acted on it already, so look at it before you do",
                t.id
            ));
            self.task_stopped(&t.id, t.status.as_str());
        }
    }

    /// Messages the daemon stopped on. That turn may have acted before it was stopped, and
    /// what it did is not in this process: Chef looks before it acts again.
    fn left_unanswered(&mut self, left: Vec<crate::chat::Said>) {
        if left.is_empty() {
            return;
        }
        let ids: Vec<String> = left.iter().map(|m| m.id.to_string()).collect();
        self.notes.push(format!(
            "the daemon stopped before you answered message {}: you may have started the work \
             already, so look at the tasks in this digest before you start any",
            ids.join(", ")
        ));
        for m in &left {
            self.heard_in(m.conversation);
        }
        // Said before anything this daemon heard.
        self.said.splice(0..0, left);
    }

    pub(super) async fn close(&mut self) {
        if let Some(s) = self.session.take() {
            // Chef keeps no work in its session; a failed close leaves nothing behind.
            let _closed = s.close().await;
        }
    }

    /// A notice Chef must hear of: a CLI ran another model than it chose.
    fn noticed(&mut self, ev: &Event) {
        if let Some(note) = model_swap(ev) {
            self.want(format!("task {}: {note}", ev.task));
        }
    }

    /// A task ended or waits for someone.
    fn task_stopped(&mut self, task: &openchef_core::TaskId, status: &str) {
        self.ended.insert(task.to_string());
        self.asked_to_tell.remove(task.as_str());
        // A plan that waits shows itself in a box.
        if status != TaskStatus::AwaitingApproval.as_str() && !self.untold.contains(task) {
            self.untold.push(task.clone());
        }
        self.want(format!("task {task} {status}"));
    }

    /// Keeps which tasks are under way.
    fn under_way(&mut self, ev: &Event) {
        if ends(ev) {
            self.forget_attempts(ev.task.as_str());
            self.working.remove(ev.task.as_str());
        } else {
            self.working.insert(ev.task.to_string());
        }
    }

    pub(super) fn event(&mut self, ev: &Event) {
        let place = format!(
            "task {} step {}",
            ev.task,
            ev.step.map_or_else(|| "?".to_owned(), |s| s.to_string())
        );
        if ev.kind == EventKind::TaskStatus {
            self.under_way(ev);
        }
        match ev.kind {
            EventKind::AttemptStarted => {
                if let Some(a) = ev.attempt {
                    self.work_began();
                    let agent = ev.agent.clone().unwrap_or_default();
                    self.working.insert(ev.task.to_string());
                    self.attempts.insert(a, (ev.task.to_string(), place, agent));
                }
            }
            EventKind::AttemptEnded => {
                if let Some(a) = ev.attempt {
                    self.attempts.remove(&a);
                    self.stalled.remove(&a);
                }
            }
            EventKind::Stagnated => {
                let why = ev.message.clone().unwrap_or_default();
                self.want(
                    format!("breaker: {place} stagnated {why}")
                        .trim()
                        .to_owned(),
                );
            }
            EventKind::Agent => {
                if let Some(EventBody::ToolCall(call)) = ev.runtime.as_ref().map(|r| &r.body) {
                    let recent = self.tools.entry(ev.task.to_string()).or_default();
                    recent.push_back(one_line(&call.signature));
                    while recent.len() > RECENT_TOOLS {
                        recent.pop_front();
                    }
                }
            }
            EventKind::ApprovalRequested => {
                if let Some(a) = ev.approval.as_ref() {
                    self.user_waits.requested(a, Instant::now());
                    let waits = Waits {
                        task: a.on(),
                        agent: a.agent.clone(),
                        until: a.expires_at,
                        chef: a.chef,
                    };
                    self.deciding.insert(a.id, waits);
                }
                if let Some(a) = ev.approval.as_ref().filter(|a| a.chef) {
                    let why = format!(
                        "request {} waits for your decision: task {} {} {}",
                        a.id,
                        ev.task,
                        a.kind,
                        one_line(&a.summary)
                    );
                    // The agent stands still until Chef decides.
                    self.speak(Word::Request(why.clone()));
                    self.want(why);
                }
            }
            EventKind::ApprovalDecided => {
                if let Some(a) = ev.approval.as_ref() {
                    self.user_waits.decided(a.id);
                    self.deciding.remove(&a.id);
                    if overruled(a) {
                        self.notes.push(format!(
                            "the user overruled your allow of request {}: task {} {}",
                            a.id,
                            ev.task,
                            one_line(&a.summary)
                        ));
                    }
                }
            }
            EventKind::TaskStatus if wakes(ev) => {
                self.task_stopped(&ev.task, ev.status.as_deref().unwrap_or_default());
            }
            EventKind::Notice => self.noticed(ev),
            EventKind::TaskStatus
            | EventKind::StepStarted
            | EventKind::StepFinished
            | EventKind::VerifyStarted
            | EventKind::VerifyFinished
            | EventKind::ReviewStarted
            | EventKind::ReviewFinished
            | EventKind::CouncilStarted
            | EventKind::CouncilFinished
            | EventKind::ArbitrationStarted
            | EventKind::ArbitrationFinished
            | EventKind::StepIntegrated
            | EventKind::AuditStarted
            | EventKind::AuditFinished
            | EventKind::ChefAction
            | EventKind::DeferredResumed
            | EventKind::DeferredFinished => {}
        }
    }

    /// Drops the attempts of a task that ended: a stopped attempt can end without an
    /// `AttemptEnded` event, and its silence is never a stall (#195).
    fn forget_attempts(&mut self, task: &str) {
        let gone: Vec<i64> = self
            .attempts
            .iter()
            .filter(|(_, (t, _, _))| t == task)
            .map(|(a, _)| *a)
            .collect();
        for a in gone {
            self.attempts.remove(&a);
            self.stalled.remove(&a);
            self.activity.forget(a);
        }
    }

    /// Opens the way into the turn that begins.
    fn way_in(&mut self) -> Reach {
        let (speak, words) = mpsc::unbounded_channel();
        self.speak = Some(speak);
        // A value of its own per turn, so a late write of an older one shows nowhere.
        self.doing = Doing::default();
        Reach {
            words,
            doing: Arc::clone(&self.doing),
            reached: Reached::default(),
        }
    }

    /// Tells the turn under way; without one, or when its CLI takes nothing in while it
    /// works, the next turn hears it.
    fn speak(&self, word: Word) {
        if let Some(speak) = &self.speak {
            // A turn that just ended reads nothing more.
            let _sent = speak.send(word);
        }
    }

    /// The user wrote while Chef works in the same conversation: Chef hears it now, and
    /// the permissions they changed hold at once. Another conversation's message waits
    /// for its own session.
    fn reach(&mut self, said: &crate::chat::Said) {
        let here = |c: Option<i64>| c == Some(said.conversation);
        if !self.busy || !here(self.session_for) || !here(self.conversation()) {
            return;
        }
        let permissions = said.choices.permissions;
        if self.acting.as_ref().map(|a| a.permissions) != Some(permissions) {
            self.act_in(Acting::from(said));
        }
        self.speak(Word::Said(said.clone()));
    }

    pub(super) fn want(&mut self, why: String) {
        self.pending.insert(why);
    }

    /// An attempt begins: after a quiet time the heartbeat counts from here, because
    /// work that has just begun has nothing to look at.
    fn work_began(&mut self) {
        let quiet = self
            .last_turn
            .is_none_or(|t| t.elapsed() >= self.settings.heartbeat);
        if self.attempts.is_empty() && quiet {
            self.last_turn = Some(Instant::now());
        }
    }

    /// Stalls and the heartbeat; nothing while no attempt runs.
    pub(super) fn tick(&mut self) {
        for due in self
            .user_waits
            .due(Instant::now(), time::OffsetDateTime::now_utc())
        {
            match (due.conversation, due.task) {
                (Some(c), _) => self.kitchen.announce(c, due.line),
                (None, Some(t)) => self.kitchen.announce_task(t, self.talked.clone(), due.line),
                (None, None) => self.tell(&due.line),
            }
        }
        if self.attempts.is_empty() {
            return;
        }
        let now = Instant::now();
        let heard = self.activity.snapshot();
        // An attempt the tap forgot ended, even if its event did not reach the queue.
        self.attempts.retain(|a, _| heard.contains_key(a));
        self.stalled.retain(|a| heard.contains_key(a));
        if self.attempts.is_empty() {
            return;
        }
        // An expired request settles by itself, even if its event was lost.
        let wall = time::OffsetDateTime::now_utc();
        self.deciding.retain(|_, w| w.until > wall);
        let mut stalls = Vec::new();
        for (a, (task, place, agent)) in &self.attempts {
            let silent = heard.get(a).map_or(Duration::ZERO, |t| now - *t);
            let waiting = self
                .deciding
                .values()
                .any(|w| w.task == *task && w.agent == *agent);
            if silent >= self.settings.stall_after && !waiting {
                if !self.stalled.contains(a) {
                    stalls.push((
                        *a,
                        format!("stall: {place}, attempt {a}, silent {}s", silent.as_secs()),
                    ));
                }
            } else {
                self.stalled.remove(a);
            }
        }
        for (a, why) in stalls {
            self.stalled.insert(a);
            self.pending.insert(why);
        }
        if !self.pending.is_empty() || !self.said.is_empty() || self.busy {
            return;
        }
        let due = self
            .economy()
            .heartbeat(self.settings.heartbeat)
            .is_some_and(|every| self.last_turn.is_none_or(|t| now - t >= every));
        if due {
            self.pending.insert(HEARTBEAT.into());
        }
    }

    /// The economy ladder's step for Chef's pool now (R7.C1b).
    pub(super) fn economy(&mut self) -> Economy {
        let step = self.agent.as_ref().map_or(Economy::Normal, |a| {
            let (health, free) = self.kitchen.room(&a.pool);
            Economy::of(health, free, self.settings.reserve)
        });
        self.status.economy = step;
        step
    }

    /// Starts a turn on the pending triggers, opening a session first when there is
    /// none (the first turn, or after a rotation or a failure).
    pub(super) fn begin(&mut self, done: mpsc::Sender<Done>) {
        // The pool of the session Chef may leave now, which its summary uses.
        let before = self
            .agent
            .as_ref()
            .map_or_else(String::new, |a| a.pool.clone());
        // One conversation per turn: the others' messages wait for their own session.
        let first = self.said.first().map(|m| m.conversation);
        let (said, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.said)
            .into_iter()
            .partition(|m| Some(m.conversation) == first);
        self.said = later;
        // Before a successor opens, so it opens in this conversation's project.
        self.follow(&said);
        if let Some(why) = self.leaving()
            && !self.take_over(&why)
        {
            self.said.splice(0..0, said);
            return;
        }
        self.last_turn = Some(Instant::now());
        let session = match (self.successor_open.take(), self.session.take()) {
            (Some(open), Some(old)) => Session::Move(old, before, open),
            (Some(open), None) => Session::New(open),
            (None, Some(s)) => match self.move_to() {
                Some((agent, open)) => {
                    self.switch(agent);
                    Session::Move(s, before, open)
                }
                None => self.go_on(s),
            },
            (None, None) => match self.on_the_ladder().and_then(|a| self.opener(a)) {
                Ok((agent, open)) => {
                    self.switch(agent);
                    Session::New(open)
                }
                Err(e) => {
                    // Nothing was told: everything waits for an agent.
                    self.said.splice(0..0, said);
                    self.wait(&e, None);
                    return;
                }
            },
        };
        let brief = self.brief(&said, !matches!(session, Session::Open(_)));
        self.busy = true;
        self.words = LastWords::default();
        self.kitchen.turn_begins();
        self.in_flight.clone_from(&said);
        self.telling = std::mem::take(&mut self.untold);
        let telling = self.telling.clone();
        let why = self.take_triggers(&said);
        self.status.state = "thinking".into();
        self.status.why.clone_from(&why);
        let tools = self.recent_tools();
        let ended: Vec<String> = self.taken.ended.iter().cloned().collect();
        self.stop = CancellationToken::new();
        let stop = self.stop.clone();
        let reach = self.way_in();
        let summary = self.summary.take();
        let fallback = self.status.note.clone();
        let ran = already_ran(&self.acted);
        let kitchen = Arc::clone(&self.kitchen);
        let pool = self
            .agent
            .as_ref()
            .map_or_else(String::new, |a| a.pool.clone());
        drop(tokio::spawn(async move {
            let mut out = match session.ready(fallback, &stop, &*kitchen).await {
                Err((e, moved)) => Done {
                    session: None,
                    note: Err(e),
                    // Kept for the next session, which starts from it.
                    summary: moved.or(summary),
                    reached: Reached::default(),
                    homes: HashMap::new(),
                },
                Ok(r) => {
                    let memory = kitchen.memory(brief).await;
                    let digest = format!(
                        "{ran}{memory}{}{}",
                        user_messages(&said),
                        kitchen.digest(why, tools, ended).await
                    );
                    let text = match (r.fresh, r.moved.or(summary)) {
                        (_, Some(sum)) => format!(
                            "{SYSTEM}\n\nYour state summary before rotation:\n{sum}\n\n{digest}"
                        ),
                        (true, None) => format!("{SYSTEM}\n\n{digest}"),
                        (false, None) => digest,
                    };
                    turn(r.session, &text, &stop, (&*kitchen, &pool), reach).await
                }
            };
            kitchen.turn_ended().await;
            out.homes = kitchen.homes(telling).await;
            // The actor outlives its turns; if it stopped, nobody needs the result.
            let _sent = done.send(out).await;
        }));
    }

    /// Everything but the messages that starts this turn, kept until it is over; returns
    /// it all in words.
    fn take_triggers(&mut self, said: &[crate::chat::Said]) -> Vec<String> {
        self.taken = Taken {
            pending: std::mem::take(&mut self.pending),
            notes: std::mem::take(&mut self.notes),
            ended: std::mem::take(&mut self.ended),
        };
        said.iter()
            .map(|m| format!("user message in conversation {}", m.conversation))
            .chain(self.taken.pending.iter().cloned())
            .chain(self.taken.notes.iter().cloned())
            .collect()
    }

    /// The last tool calls for this turn's digest; tasks with nothing running are dropped
    /// after it.
    fn recent_tools(&mut self) -> Recent {
        let recent = self
            .tools
            .iter()
            .map(|(t, calls)| (t.clone(), calls.iter().cloned().collect()))
            .collect();
        let attempts = &self.attempts;
        self.tools
            .retain(|t, _| attempts.values().any(|(task, _, _)| task == t));
        recent
    }

    /// Why Chef must leave its agent now: its last turn failed, or its pool ran out.
    pub(super) fn leaving(&mut self) -> Option<String> {
        if let Some(why) = self.leave.take() {
            return Some(why);
        }
        let agent = self.agent.as_ref()?;
        if self.kitchen.turned_off(agent) {
            return Some(format!("you turned {} off", agent.runtime));
        }
        let pool = agent.pool.clone();
        let (health, free) = self.kitchen.room(&pool);
        (health == Health::Exhausted || free <= 0.0).then(|| format!("{pool} ran out of quota"))
    }

    /// Moves Chef to its successor before this turn (D-062): the nominated agent when it
    /// qualifies, else the one with the most quota. The conversations hear who took
    /// over. With nobody left, Chef waits for the first reset and says when.
    pub(super) fn take_over(&mut self, why: &str) -> bool {
        let leaving = self
            .agent
            .as_ref()
            .map_or_else(String::new, |a| a.pool.clone());
        let preferred = self.status.successor.as_ref().map(|(a, _)| a.clone());
        let next = self
            .kitchen
            .successor(&leaving, preferred.as_deref())
            .and_then(|a| self.opener(a).map_err(|e| (e, None)));
        match next {
            Ok((agent, open)) => {
                let line = format!(
                    "{} ({}) took over as Chef: {why}.",
                    agent.name,
                    agent.model.as_deref().unwrap_or(&agent.runtime)
                );
                if let Some(from) = &self.agent {
                    self.kitchen
                        .moved(ChefMoveKind::Successor, from, &agent, why);
                }
                // The last note is about the conversation Chef just handled.
                if self.summary.is_none() && self.session_for == self.conversation() {
                    self.summary = self.status.note.clone();
                }
                self.successor_open = Some(open);
                if let Some(from) = &self.agent {
                    self.left.get_or_insert_with(|| from.name.clone());
                }
                self.switch(agent);
                self.status.successor = None;
                if self.failures > 1 {
                    self.heir = Some(line);
                } else {
                    self.tell_takeover(&line);
                }
                true
            }
            Err((reason, at)) => {
                // Nobody else qualifies: a failed session is opened again on the same
                // agent while its pool has quota; only an empty pool makes Chef wait.
                let own = self
                    .agent
                    .as_ref()
                    .filter(|a| !self.kitchen.turned_off(a))
                    .map(|a| self.kitchen.room(&a.pool));
                if own.is_some_and(|(h, free)| h != Health::Exhausted && free > 0.0) {
                    return true;
                }
                self.wait(&reason, at);
                false
            }
        }
    }

    /// No agent can be Chef now: messages wait until `at` (or a recheck), and the
    /// conversations hear it once.
    pub(super) fn wait(&mut self, reason: &str, at: Option<time::OffsetDateTime>) {
        self.status.state = format!("waiting: {reason}");
        self.set_ready(false);
        let now = time::OffsetDateTime::now_utc();
        let delay = at
            .and_then(|t| std::time::Duration::try_from(t - now).ok())
            .unwrap_or(RECHECK);
        self.wait_until = Some(Instant::now() + delay);
        if !self.told_waiting {
            self.told_waiting = true;
            if reason == crate::router::NEVER_CHEF {
                self.tell(&format!("I cannot answer: {reason}."));
                return;
            }
            if at.is_none() && reason.contains(crate::router::TURNED_OFF) {
                self.tell(&format!(
                    "I cannot answer: {reason}. I answer as soon as a CLI that can be Chef is on."
                ));
                return;
            }
            let when = at.map_or_else(
                || "as soon as an agent has quota again".to_owned(),
                |t| {
                    format!(
                        "at {} UTC",
                        t.time().to_string().chars().take(5).collect::<String>()
                    )
                },
            );
            self.tell(&format!(
                "No agent has quota to be Chef right now. I continue {when} and answer then."
            ));
        }
    }

    /// Chef's own line in every conversation spoken in lately.
    pub(super) fn tell(&self, text: &str) {
        for c in &self.talked {
            self.kitchen.announce(*c, text.to_owned());
        }
    }

    /// Who is Chef now, in every conversation spoken in lately.
    fn tell_takeover(&self, line: &str) {
        for c in &self.talked {
            self.kitchen.announce_takeover(*c, line.to_owned());
        }
    }

    /// The newest user message names the conversation Chef handles now; a session
    /// of another conversation gives way to a new one in its project (D-089, D-113).
    fn follow(&mut self, said: &[crate::chat::Said]) {
        if let Some(acting) = said.last().map(Acting::from).or(self.acting.take()) {
            self.act_in(acting);
        }
        if self.session_for == self.conversation() {
            return;
        }
        // Another conversation's summary is not this one's, also when its session is
        // already gone.
        self.summary = None;
        if let Some(old) = self.session.take() {
            // Chef keeps no work in its session; a failed close leaves nothing behind.
            drop(tokio::spawn(async move {
                let _closed = old.close().await;
            }));
        }
    }

    /// The conversations this turn's session has not seen yet, to brief it on where
    /// they left off (D-089); a `fresh` session has seen none and works in the project.
    fn brief(&mut self, said: &[crate::chat::Said], fresh: bool) -> Vec<i64> {
        if fresh {
            self.session_for = self.conversation();
            self.briefed.clear();
        }
        let acting = self.acting.as_ref().map(|a| a.conversation);
        said.iter()
            .map(|m| m.conversation)
            .chain(acting)
            .filter(|c| self.briefed.insert(*c))
            .collect()
    }

    /// Chef handles `acting` now: its tools act in that project (D-089).
    pub(super) fn act_in(&mut self, acting: Acting) {
        self.kitchen.heard(Some(acting.clone()));
        self.acting = Some(acting);
    }

    /// The conversation Chef handles.
    fn conversation(&self) -> Option<i64> {
        self.acting.as_ref().map(|a| a.conversation)
    }

    /// Remembers that the user spoke in `conversation`.
    pub(super) fn heard_in(&mut self, conversation: i64) {
        self.talked.retain(|c| *c != conversation);
        self.talked.push(conversation);
        if self.talked.len() > TALKED {
            self.talked.remove(0);
        }
    }

    /// The agent a new session opens on: Chef's home agent on the ladder's step now, so a
    /// low pool does not pay for a session of the strongest model first (D-149).
    fn on_the_ladder(&mut self) -> Result<Agent, String> {
        let home = self.kitchen.agent()?;
        let agent = self.desired(&home);
        if agent != home && self.agent.as_ref() != Some(&agent) {
            let (_, free) = self.kitchen.room(&home.pool);
            let why = format!("{} has {:.0} % left", home.pool, free * 100.0);
            self.kitchen
                .moved(ChefMoveKind::LadderStep, &home, &agent, &why);
            self.left.get_or_insert(home.name);
        }
        Ok(agent)
    }

    /// Whether work is in hand: a task is under way, or the user has not heard yet how one
    /// ended.
    fn at_work(&self) -> bool {
        !(self.working.is_empty()
            && self.attempts.is_empty()
            && self.ended.is_empty()
            && self.untold.is_empty()
            && self.telling.is_empty())
    }

    /// The agent Chef should be on now when it is another one than its session's: the
    /// router's pick on the ladder's step, once its pool is above the reserve (R7.C1b).
    fn wanted(&mut self) -> Option<Wanted> {
        let home = self.kitchen.agent().ok()?;
        let to = self.desired(&home);
        // Thinking less is not worth a new session, which reads everything anew: the next
        // one that opens anyway does (D-149).
        let only_effort = self.agent.as_ref() == Some(&home) && to.model == home.model;
        if self.agent.as_ref() == Some(&to) || only_effort {
            return None;
        }
        let same_pool = self.agent.as_ref().is_some_and(|a| a.pool == to.pool);
        let (_, free) = self.kitchen.room(&to.pool);
        if !same_pool && free <= self.settings.reserve {
            return None;
        }
        let why = format!("{} has {:.0} % left", to.pool, free * 100.0);
        Some(Wanted { home, to, why })
    }

    /// Whether Chef may leave its session for the agent wanted. With work in hand only
    /// the user's yes allows it, because the new session reads everything again (D-155):
    /// they are asked once, and Chef stays until the work is done or they say yes.
    fn may_move(&mut self, w: &Wanted) -> bool {
        if !self.at_work() {
            return true;
        }
        if let Some(q) = self.question.as_ref().filter(|q| q.to == w.to) {
            return q.now == Some(true);
        }
        self.question = None;
        // Work nobody talks about has nobody to ask.
        let (Some(conversation), Some(from)) = (self.conversation(), &self.agent) else {
            return false;
        };
        let text = format!(
            "Move Chef from {from} to {} now, with work in hand?\n{}. A new session reads the \
             work again, which costs quota. Until you answer, Chef stays on {from}.",
            w.to.runs(),
            w.why,
            from = from.runs(),
        );
        let cancel = CancellationToken::new();
        let asked = self.kitchen.ask_move(conversation, text, cancel.clone());
        let (to, me) = (w.to.clone(), self.me.clone());
        self.question = Some(MoveQuestion {
            to: to.clone(),
            conversation,
            cancel,
            now: None,
        });
        drop(tokio::spawn(async move {
            let now = asked.await;
            if let Some(me) = me.upgrade() {
                // A stopped actor moves nowhere.
                let _sent = me.send(Command::MoveAnswered(to, now)).await;
            }
        }));
        false
    }

    /// The user chose where Chef works: with work in hand they are asked right away, also
    /// about a move they put off before, and not only at Chef's next turn.
    fn chosen_anew(&mut self) {
        if self.question.as_ref().is_some_and(|q| q.now.is_some()) {
            self.question = None;
        }
        let open = self.busy || self.session.is_some();
        let off = |a: &Agent| self.kitchen.turned_off(a);
        if !open || !self.at_work() || self.agent.as_ref().is_some_and(off) {
            return;
        }
        match self.wanted() {
            // It opens the question; the move itself is the next turn's.
            Some(w) => drop(self.may_move(&w)),
            None => self.question = None,
        }
    }

    /// The question about a move was settled; one asked before a newer one is not heard.
    fn move_answered(&mut self, to: &Agent, now: Option<bool>) {
        let Some(q) = self.question.as_mut().filter(|q| q.to == *to) else {
            return;
        };
        q.now = Some(now == Some(true));
        let line = match now {
            Some(true) => format!("I move to {} with my next step.", to.runs()),
            Some(false) => "I change my model when this work is done.".to_owned(),
            None => return,
        };
        self.rechecked = None;
        self.kitchen.announce(q.conversation, line);
    }

    /// The agent Chef should move to before this turn, checked at most every
    /// `recheck`. After a quota switch this is how Chef returns home once the home pool
    /// has reset.
    pub(super) fn move_to(&mut self) -> Option<(Agent, Opening)> {
        let now = Instant::now();
        if self
            .rechecked
            .is_some_and(|t| now - t < self.settings.recheck)
        {
            return None;
        }
        self.rechecked = Some(now);
        let Some(wanted) = self.wanted() else {
            self.question = None;
            return None;
        };
        if !self.may_move(&wanted) {
            return None;
        }
        let Wanted {
            home,
            to: agent,
            why,
        } = wanted;
        let from = self.agent.clone();
        self.heir = None;
        if agent == home {
            let back = self.left.take().is_some_and(|n| n == agent.name);
            // Not the one Chef left: the router has another home for it now.
            let other = from.as_ref().is_some_and(|f| f.name != agent.name);
            if back || other {
                let (kind, line) = if back {
                    (
                        ChefMoveKind::BackHome,
                        format!("{} is back as Chef.", agent.name),
                    )
                } else {
                    (
                        ChefMoveKind::Successor,
                        format!("{} is Chef now: {why}.", agent.name),
                    )
                };
                self.tell_takeover(&line);
                if let Some(from) = &from {
                    self.kitchen.moved(kind, from, &agent, &why);
                }
            }
        } else {
            self.left.get_or_insert(home.name);
            if let Some(from) = &from {
                self.kitchen
                    .moved(ChefMoveKind::LadderStep, from, &agent, &why);
            }
        }
        self.opener(agent).ok()
    }

    /// Chef's agent on the economy ladder's current step (D-063): `home` itself, one
    /// effort level lower at the reserve, the next cheaper model of the pool below half
    /// of it (or the lower effort when there is none).
    pub(super) fn desired(&mut self, home: &Agent) -> Agent {
        let lowered = Agent {
            effort: home.effort.map(openchef_core::Effort::lowered),
            ..home.clone()
        };
        let (health, free) = self.kitchen.room(&home.pool);
        match Economy::of(health, free, self.settings.reserve) {
            Economy::Normal | Economy::SlowHeartbeat | Economy::TriggersOnly => home.clone(),
            Economy::LowerEffort => lowered,
            Economy::CheaperModel => self.kitchen.cheaper(home).unwrap_or(lowered),
        }
    }

    /// Chef works on `agent` from this turn on; the router keeps its pool's reserve.
    pub(super) fn switch(&mut self, agent: Agent) {
        self.question = None;
        // Its session opens with what the conversation has.
        self.reopen = false;
        self.kitchen.chef_pool(Some(agent.pool.clone()));
        self.agent = Some(agent);
        self.status.agent.clone_from(&self.agent);
    }

    /// The future that opens a session for `agent`.
    /// The open session for the next turn, in a new process when its settings changed.
    fn go_on(&mut self, session: Box<dyn DynSession>) -> Session {
        if !std::mem::take(&mut self.reopen) {
            return Session::Open(session);
        }
        let parts = self.agent.clone().and_then(|agent| {
            let runtime = self.runtimes.get(&agent.runtime).cloned()?;
            let spec = self.session_spec(&agent).ok()?;
            Some((runtime, spec, self.opener(agent).ok()?.1))
        });
        // Without them the talk goes on as it was.
        let Some((runtime, spec, open)) = parts else {
            return Session::Open(session);
        };
        let id = session.session_ref().clone();
        let resume: Opening =
            Box::pin(async move { runtime.resume(id, spec).await.map_err(|e| e.to_string()) });
        Session::Again(session, resume, open)
    }

    fn session_spec(&self, agent: &Agent) -> Result<SessionSpec, String> {
        let dir = self.acting.as_ref().map(|a| a.folder.as_path());
        let here = self.conversation();
        let connectors = here.is_some_and(|c| self.connected.contains(&c));
        self.kitchen.spec(agent, dir, connectors)
    }

    pub(super) fn opener(&self, agent: Agent) -> Result<(Agent, Opening), String> {
        let spec = self.session_spec(&agent)?;
        let runtime = self
            .runtimes
            .get(&agent.runtime)
            .cloned()
            .ok_or_else(|| format!("runtime {} is not available", agent.runtime))?;
        let open: Opening =
            Box::pin(async move { runtime.open(spec).await.map_err(|e| e.to_string()) });
        Ok((agent, open))
    }

    /// Whether requests may go to Chef; when not, those waiting for it go to the user.
    pub(super) fn set_ready(&self, ready: bool) {
        self.ready
            .store(ready, std::sync::atomic::Ordering::Relaxed);
        if !ready {
            self.kitchen.release();
        }
    }

    /// Chef ended a turn without telling anyone how `tasks` ended. Its text outside `say`
    /// is its own note and stays private (#600): Chef is asked once to tell them, and a
    /// task it keeps silent about again is told in one plain line (D-115). A message that
    /// names the task tells it, and so does any message in the task's conversation, `homes`.
    fn tell_outcome(
        &mut self,
        tasks: Vec<openchef_core::TaskId>,
        homes: &HashMap<openchef_core::TaskId, i64>,
    ) {
        for task in tasks {
            let named = |k: &String| k.starts_with("say ") && k.contains(task.as_str());
            let there = homes
                .get(&task)
                .map_or(!self.spoke.is_empty(), |c| self.spoke.contains_key(c));
            if there || self.acted.keys().any(named) {
                continue;
            }
            // A task Chef has tried again is not over: its next end is told.
            let goes_on = self.acted.keys().any(|k| {
                (k.starts_with("retry ") || k.starts_with("reassign ")) && k.contains(task.as_str())
            });
            if goes_on {
                continue;
            }
            if self.asked_to_tell.insert(task.to_string()) {
                self.want(format!(
                    "the user has not heard how task {task} ended: tell them with say, \
                     in the language they write in"
                ));
                self.untold.push(task);
            } else {
                let line = format!("Task {task} stopped or ended: `openchef report {task}`.");
                self.kitchen.announce_task(task, self.talked.clone(), line);
            }
        }
    }

    /// The user wrote and Chef's turn ended without `say`: its final text is the answer. A
    /// model that forgets the tool must not leave them waiting (seen live with GPT after a
    /// takeover). An empty one is asked for once.
    fn tell_answer(&mut self, delivered: &[crate::chat::Said], note: &str) {
        let Some(c) = delivered.first().map(|m| m.conversation) else {
            return;
        };
        // After a move the next turn answers, in the conversation it moved to (D-113).
        if self.spoke.contains_key(&c) || self.conversation() != Some(c) {
            return;
        }
        if note.is_empty() {
            self.want(format!(
                "the user's message in conversation {c} has no answer yet: answer it with say"
            ));
        } else {
            self.kitchen.answer(c, note.to_owned());
        }
    }

    /// The messages the turn under way read and answered, out of those that wait. One that
    /// came after Chef last spoke in its conversation may have no answer: the next turn is
    /// asked for it.
    fn read(&mut self, reached: &[(i64, Instant)]) -> Vec<crate::chat::Said> {
        let answered = |m: &crate::chat::Said| {
            let read = reached.iter().find(|(read, _)| *read == m.id);
            let spoke = self.spoke.get(&m.conversation);
            read.is_some_and(|(_, at)| spoke.is_some_and(|said| said > at))
        };
        let (read, left) = std::mem::take(&mut self.said)
            .into_iter()
            .partition(answered);
        self.said = left;
        read
    }

    /// The user stopped the turn: it is over, its messages are not asked again, and Chef
    /// hears of the stop when it next works.
    fn stopped(&mut self, telling: Vec<openchef_core::TaskId>) {
        self.untold.splice(0..0, telling);
        self.status.note = Some("stopped by the user".into());
        self.notes.push(
            "the user stopped your last turn: do not go on with it unless they ask".to_owned(),
        );
        if let Some(c) = self.conversation() {
            let line = if self.attempts.is_empty() {
                "Stopped."
            } else {
                "Stopped. The tasks already given out go on."
            };
            // It settles the message: a restarted daemon must not take the work up again.
            self.kitchen.answer(c, line.to_owned());
        }
    }

    /// Chef's turns keep failing: each conversation that waits for an answer hears why,
    /// once per message (#598). One failure alone is retried quietly.
    fn tell_failing(&mut self, why: &str) {
        if self.failures < 2 || self.stop.is_cancelled() {
            return;
        }
        let waiting: BTreeSet<i64> = self
            .said
            .iter()
            .filter(|m| self.told_failing.insert(m.id))
            .map(|m| m.conversation)
            .collect();
        let agent = self.agent.as_ref().map_or("my agent", |a| &a.name);
        // The CLI's own words say it best; what OpenChef was doing is for the log.
        let why = why
            .rsplit_once("(stderr: ")
            .map_or(why, |(_, own)| own.trim_end_matches(')'));
        for c in waiting {
            self.kitchen.announce(
                c,
                format!(
                    "I cannot answer now: {agent} failed ({}). Your message is kept and I \
                     keep trying; /clis shows whether its CLI is signed in.",
                    one_line(why)
                ),
            );
        }
    }

    pub(super) fn finished(&mut self, done: Done) {
        self.busy = false;
        // A session that answered can take requests; one that failed opening cannot.
        self.set_ready(done.note.is_ok() || done.session.is_some());
        self.session = done.session;
        self.status.turns += 1;
        self.speak = None;
        self.doing = Doing::default();
        let mut delivered = std::mem::take(&mut self.in_flight);
        let telling = std::mem::take(&mut self.telling);
        let taken = std::mem::take(&mut self.taken);
        let reached = done.reached;
        if done.note.is_ok() {
            // What a turn that failed had read stays, and is told again.
            if reached.stopped {
                self.said
                    .retain(|m| !reached.said.iter().any(|(id, _)| *id == m.id));
            } else {
                delivered.extend(self.read(&reached.said));
            }
            self.pending.retain(|w| !reached.requests.contains(w));
        }
        match done.note {
            Ok(note) => {
                if let Some(line) = self.heir.take() {
                    self.tell_takeover(&line);
                }
                if reached.stopped {
                    self.stopped(telling);
                } else {
                    self.tell_answer(&delivered, &note);
                    self.tell_outcome(telling, &done.homes);
                    // A turn that ended with a message has no text of its own.
                    let said = self.words.said.take().filter(|_| note.is_empty());
                    self.status.note = Some(said.unwrap_or(note));
                }
                self.wait_until = None;
                self.told_waiting = false;
                self.failures = 0;
                self.told_failing.clear();
                self.acted.clear();
                self.spoke.clear();
            }
            Err(e) => {
                self.status.note = Some(format!("turn failed: {e}"));
                // A session failing at once must not spin: 2 s, 4 s, … up to a minute.
                self.failures = self.failures.saturating_add(1);
                let pause = FIRST_RETRY.saturating_mul(1 << self.failures.min(5).saturating_sub(1));
                self.wait_until = Some(Instant::now() + pause.min(RECHECK));
                self.leave = Some(format!("its session failed ({})", one_line(&e)));
                // Older first, then what arrived meanwhile: Chef may answer twice
                // rather than never.
                self.said.splice(0..0, delivered);
                self.untold.splice(0..0, telling);
                self.pending
                    .extend(taken.pending.into_iter().filter(|w| w != HEARTBEAT));
                self.notes.splice(0..0, taken.notes);
                self.ended.extend(taken.ended);
                self.tell_failing(&e);
            }
        }
        if let Some(s) = done.summary {
            self.status.rotations += 1;
            self.summary = Some(s);
        }
        self.status.state = idle();
        if !self.at_work() {
            // It moves by itself now, before its next turn.
            self.question = None;
        }
    }
}

/// Sends `text` and waits for the answer; rotates when the context is mostly used.
pub(super) async fn turn(
    mut session: Box<dyn DynSession>,
    text: &str,
    stop: &CancellationToken,
    meter: Meter<'_>,
    mut reach: Reach,
) -> Done {
    let answer = ask(&mut session, text, stop, meter, Some(&mut reach)).await;
    let mut reached = reach.reached;
    // It ended by itself before the stop got there: its answer counts.
    reached.stopped &= answer.is_err();
    let (note, used) = match answer {
        Ok(a) => a,
        // Not a failure: the session goes on where the user stopped it.
        Err(_) if reached.stopped => (String::new(), 0),
        Err(e) => {
            // A broken session is replaced on the next trigger.
            let _closed = session.close().await;
            return Done {
                session: None,
                note: Err(e),
                summary: None,
                reached,
                homes: HashMap::new(),
            };
        }
    };
    if used < ROTATE_AT {
        return Done {
            session: Some(session),
            note: Ok(note),
            summary: None,
            reached,
            homes: HashMap::new(),
        };
    }
    let summary = ask(
        &mut session,
        "Your context is nearly full. Write the state summary your successor needs: \
         open concerns per task, decisions made and why. At most 20 lines.",
        stop,
        meter,
        None,
    )
    .await
    .map_or_else(|_| note.clone(), |(s, _)| s);
    // The summary carries everything on; the old session is not needed.
    let _closed = session.close().await;
    Done {
        session: None,
        note: Ok(note),
        summary: Some(summary),
        reached,
        homes: HashMap::new(),
    }
}

/// Where a session's own use is recorded: the kitchen and the session's pool (#206).
pub(super) type Meter<'a> = (&'a dyn Kitchen, &'a str);

/// The way into a running turn, and what came through.
pub(super) struct Reach {
    words: mpsc::UnboundedReceiver<Word>,
    doing: Doing,
    reached: Reached,
}

/// The next word for the turn under way; none ever comes without a way in.
async fn next_word(reach: Option<&mut Reach>) -> Word {
    match reach {
        // The actor closes it only after the turn.
        Some(r) => match r.words.recv().await {
            Some(word) => word,
            None => std::future::pending().await,
        },
        None => std::future::pending().await,
    }
}

/// Hands `word` to the running turn and records what it took in; what it did not is for
/// the next turn.
async fn hand_over(
    session: &mut Box<dyn DynSession>,
    word: Word,
    reached: &mut Reached,
    kitchen: &dyn Kitchen,
    cancel: &CancellationToken,
) {
    match word {
        Word::Stop => {
            reached.stopped = true;
            if session.interrupt().await.is_err() {
                cancel.cancel();
            }
        }
        Word::Said(m) => {
            let (id, at) = (m.id, Instant::now());
            if session.add(added_message(m)).await.unwrap_or(false) {
                reached.said.push((id, at));
            }
        }
        Word::Request(why) => {
            let digest = kitchen
                .digest(vec![why.clone()], Recent::default(), Vec::new())
                .await;
            if session.add(digest).await.unwrap_or(false) {
                reached.requests.push(why);
            }
        }
    }
}

/// One turn: the final text and the context it used. `stop` cancels it; what the
/// session reports for quota goes to `meter`; `reach` is the way in while it runs.
pub(super) async fn ask(
    session: &mut Box<dyn DynSession>,
    text: &str,
    stop: &CancellationToken,
    (kitchen, pool): Meter<'_>,
    mut reach: Option<&mut Reach>,
) -> Result<(String, u64), String> {
    let cancel = stop.child_token();
    let mut rx = session
        .turn(TurnInput::text(text), cancel.clone())
        .await
        .map_err(|e| e.to_string())?;
    loop {
        tokio::select! {
            // As in the CLIs themselves, a turn may work for long; only silence ends it.
            heard = tokio::time::timeout(QUIET_LIMIT, rx.recv()) => {
                let Ok(ev) = heard else {
                    cancel.cancel();
                    let min = QUIET_LIMIT.as_secs() / 60;
                    return Err(format!("no sign of life in {min} min"));
                };
                match ev.map(|e| { kitchen.metered(pool, &e); e.body }) {
                Some(EventBody::TurnCompleted(r)) => {
                    // The turn's usage adds up every model call; the last call's
                    // prompt is the context, where the CLI reports it.
                    let used = r.context_tokens.unwrap_or(
                        r.usage.input_tokens + r.usage.cache_read_tokens + r.usage.cache_write_tokens,
                    );
                    return Ok((r.final_text.trim().to_owned(), used));
                }
                Some(EventBody::TurnFailed(f)) => return Err(f.message),
                Some(EventBody::ToolCall(call)) => {
                    if let (Some(r), Some(now)) = (reach.as_deref(), doing(&call)) {
                        *r.doing.lock().unwrap_or_else(PoisonError::into_inner) = Some(now);
                    }
                }
                Some(_) => {}
                None => return Err("the session ended mid-turn".into()),
                }
            }
            word = next_word(reach.as_deref_mut()) => {
                if let Some(r) = reach.as_deref_mut() {
                    hand_over(session, word, &mut r.reached, kitchen, &cancel).await;
                }
            }
            () = cancel.cancelled() => return Err("Chef was stopped".into()),
        }
    }
}

/// The prefix of Chef's own tools as agents' CLIs name them.
pub(super) const CHEF_TOOLS: &str = "mcp__openchef__";

/// The test kitchens' approver: Chef's own tools run, nothing else does. The daemon's
/// Chef uses [`super::ChefTools`] (D-089).
#[cfg(test)]
pub(super) struct NoTools;

#[cfg(test)]
impl openchef_runtime::Approver for NoTools {
    fn approve(
        &self,
        req: openchef_runtime::ApprovalRequest,
        _: CancellationToken,
    ) -> BoxFuture<'static, Result<openchef_runtime::Decision, openchef_runtime::ApproverError>>
    {
        let own = req.tool.starts_with(CHEF_TOOLS);
        Box::pin(async move {
            Ok(if own {
                openchef_runtime::Decision::allow()
            } else {
                openchef_runtime::Decision::deny(
                    "Chef works from the digest; use your OpenChef tools",
                )
            })
        })
    }

    fn answer(
        &self,
        _: openchef_runtime::Question,
        _: CancellationToken,
    ) -> BoxFuture<'static, Result<String, openchef_runtime::ApproverError>> {
        Box::pin(async { Ok(String::new()) })
    }
}
