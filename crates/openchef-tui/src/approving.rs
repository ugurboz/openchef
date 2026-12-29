//! Requests and plans waiting for the user (R6.3, §9.2, §7.5 phase 3): a focused box
//! for each; nothing is approved by a key outside it (§12.2).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use openchef_api::{DecideParams, EditParams, PlanResult, Remember, Verdict};
use openchef_core::{Approval, ApprovalKind};
use time::OffsetDateTime;

use crate::app::{App, Cmd, Modal};
use crate::input;

impl App {
    /// Replaces the waiting requests, keeping the shown one when it is still there.
    pub(crate) fn set_approvals(&mut self, list: Vec<Approval>) {
        let shown = match &self.modal {
            Some(Modal::Approvals { index, .. }) => self.approvals.get(*index).map(|a| a.id),
            _ => None,
        };
        self.approvals = list;
        if let Some(Modal::Approvals {
            index,
            answer,
            choice,
        }) = &mut self.modal
        {
            match shown.and_then(|id| self.approvals.iter().position(|a| a.id == id)) {
                Some(i) => *index = i,
                None if self.approvals.is_empty() => self.modal = None,
                None => {
                    // Another request takes the box: what was picked or typed, and a
                    // key pressed just now, were meant for the one that left (#206).
                    *index = (*index).min(self.approvals.len() - 1);
                    *answer = input::Line::default();
                    *choice = 0;
                    self.modal_opened = self.now;
                }
            }
        }
    }

    pub(crate) fn decided(&mut self, a: &Approval) -> Vec<Cmd> {
        self.notice = Some(format!("request {} {}", a.id, a.status));
        let rest: Vec<Approval> = self
            .approvals
            .iter()
            .filter(|x| x.id != a.id)
            .cloned()
            .collect();
        // The next request that takes the box gets the key guard too: a second Enter
        // was meant for this one (#704).
        self.set_approvals(rest);
        vec![Cmd::RefreshApprovals]
    }

    /// Whether task `id` has a plan waiting for approval.
    fn plan_waiting(&self, id: &str) -> bool {
        self.tasks
            .iter()
            .any(|t| t.id == id && t.status == "awaiting_approval")
            || self
                .details
                .get(id)
                .is_some_and(|d| d.task.status == "awaiting_approval")
            || self
                .opened
                .as_ref()
                .filter(|o| o.id == id)
                .and_then(|o| o.detail.as_ref())
                .is_some_and(|d| d.task.status == "awaiting_approval")
    }

    /// Whether task `id` runs in the OS sandbox, where the user may decide a request
    /// Chef is still deciding (D-068).
    fn sandboxed(&self, id: &str) -> bool {
        self.tasks.iter().any(|t| t.id == id && t.sandbox)
            || self.details.get(id).is_some_and(|d| d.task.sandbox)
    }

    /// Whether `a` opens its box by itself: the user's requests, and those Chef decides
    /// first (D-046) only when the user may step in: one of a sandboxed task, or one
    /// Chef allowed and holds for the user to stop (D-068). Chef's own request (D-089)
    /// opens wherever the user is: Chef is one agent and waits for it meanwhile.
    fn opens_itself(&self, a: &Approval) -> bool {
        a.conversation.is_some()
            || !a.chef
            || a.held_until.is_some()
            || a.task_id
                .as_ref()
                .is_some_and(|t| self.sandboxed(t.as_str()))
    }

    /// How many listed tasks have a plan waiting for approval.
    pub(crate) fn plans_waiting(&self) -> usize {
        let waits = |t: &&openchef_api::TaskWire| t.status == "awaiting_approval";
        self.tasks.iter().filter(waits).count()
    }

    /// `/plan`: the plan box of the opened task, else of the first task whose plan waits.
    pub(crate) fn open_plan(&mut self) -> Vec<Cmd> {
        let opened = self.opened.as_ref().map(|o| o.id.clone());
        let id = opened.filter(|id| self.plan_waiting(id)).or_else(|| {
            self.tasks
                .iter()
                .map(|t| t.id.clone())
                .chain(self.details.keys().cloned())
                .find(|id| self.plan_waiting(id))
        });
        let Some(id) = id else {
            self.notice = Some("no plan is waiting for approval".to_owned());
            return Vec::new();
        };
        self.dismissed_plans.remove(&id);
        self.plan_box(id)
    }

    fn plan_box(&mut self, id: String) -> Vec<Cmd> {
        self.modal = Some(Modal::Plan {
            id: id.clone(),
            plan: None,
            scroll: 0,
            choice: 0,
            note: input::Line::default(),
        });
        vec![Cmd::GetPlan(id)]
    }

    /// `/approvals`: the box of the waiting requests, dismissed ones included; without
    /// one, the plan that waits.
    pub(crate) fn open_approvals(&mut self) -> Vec<Cmd> {
        if !self.approvals.is_empty() {
            self.show_request(0);
        } else if self.plans_waiting() > 0 {
            return self.open_plan();
        } else {
            self.notice = Some("no request is waiting".to_owned());
        }
        Vec::new()
    }

    /// Opens the request a card's `Answer ›` is about, not the first one waiting (#590).
    pub(crate) fn open_request(&mut self, id: i64) {
        if let Some(index) = self.approvals.iter().position(|a| a.id == id) {
            self.show_request(index);
        }
    }

    fn show_request(&mut self, index: usize) {
        self.dismissed.clear();
        self.modal = Some(Modal::Approvals {
            index,
            answer: input::Line::default(),
            choice: 0,
        });
    }

    /// Opens a waiting request or plan by itself, as Claude Code's permission prompt —
    /// but only on an empty input left alone for a moment, so typing never lands in it
    /// (D-047). Dismissed ones wait for `/approvals` or `/plan`, and so does everything
    /// while the user is away: Chef decides then (D-136).
    pub(crate) fn prompt_waiting(&mut self) -> Vec<Cmd> {
        // A plan answered elsewhere (CLI, Chef) takes its box with it (#146).
        if let Some(Modal::Plan { id, .. }) = &self.modal
            && !self.plan_waiting(id)
        {
            self.modal = None;
            self.modal_opened = None;
        }
        if self.modal.is_some()
            || self.popup.is_some()
            || !self.input.text().is_empty()
            || self.away.as_ref().is_some_and(|a| a.on)
        {
            return Vec::new();
        }
        if self
            .since(self.last_typed)
            .is_some_and(|d| d < crate::app::IDLE_BEFORE_BOX)
        {
            return Vec::new();
        }
        let request = self
            .approvals
            .iter()
            // `/approvals` shows the others too.
            .position(|a| self.opens_itself(a) && !self.dismissed.contains(&a.id));
        if let Some(index) = request {
            self.modal = Some(Modal::Approvals {
                index,
                answer: input::Line::default(),
                choice: 0,
            });
            self.modal_opened = self.now;
            return Vec::new();
        }
        let opened = self.opened.as_ref().map(|o| o.id.clone());
        let plan = opened
            .into_iter()
            .chain(self.tasks.iter().map(|t| t.id.clone()))
            .chain(self.details.keys().cloned())
            .find(|id| self.plan_waiting(id) && !self.dismissed_plans.contains(id));
        if let Some(id) = plan {
            self.modal_opened = self.now;
            return self.plan_box(id);
        }
        Vec::new()
    }

    /// `esc` on a box: close it; what it showed does not reopen by itself.
    pub(crate) fn dismiss_modal(&mut self) {
        match self.modal.take() {
            Some(Modal::Approvals { .. }) => {
                // Not what Chef still decides: the user has not seen it, and it opens
                // once Chef hands it over or holds it for them.
                let seen = self.approvals.iter().filter(|a| self.opens_itself(a));
                let seen: Vec<i64> = seen.map(|a| a.id).collect();
                self.dismissed.extend(seen);
                self.notice = Some(format!(
                    "{} waiting · /approvals to open",
                    self.waiting_for_user().count()
                ));
            }
            Some(Modal::Plan { id, .. }) => {
                self.notice = Some(format!("plan of {id} waits · /plan to open"));
                self.dismissed_plans.insert(id);
            }
            Some(Modal::Sandbox { .. }) => {
                self.notice = Some(format!("kept {} mode", crate::sandbox::name(self.sandbox)));
            }
            Some(Modal::Away { .. }) => {
                self.notice = Some("still away · /away off when you are back".to_owned());
            }
            Some(
                Modal::Menu { .. }
                | Modal::Projects { .. }
                | Modal::Model { .. }
                | Modal::Resume { .. }
                | Modal::Settings { .. }
                | Modal::Memory { .. }
                | Modal::Quick { .. },
            )
            | None => {}
        }
        self.modal_opened = None;
    }

    pub(crate) fn got_plan(&mut self, p: Box<PlanResult>) {
        if let Some(Modal::Plan { id, plan, .. }) = &mut self.modal
            && *id == p.task.id
        {
            *plan = Some(p);
        }
    }

    pub(crate) fn edited(&mut self, id: &str, result: Result<String, String>) -> Vec<Cmd> {
        let text = match result {
            Ok(t) => t,
            Err(why) => {
                self.notice = Some(format!("plan not edited: {why}"));
                return Vec::new();
            }
        };
        match serde_json::from_str(&text) {
            Ok(plan) => vec![Cmd::SavePlan(Box::new(EditParams {
                id: id.to_owned(),
                plan,
            }))],
            Err(e) => {
                self.notice = Some(format!("plan not saved: not a plan document: {e}"));
                Vec::new()
            }
        }
    }

    pub(crate) fn modal_key(&mut self, k: KeyEvent) -> Vec<Cmd> {
        if self.scroll_request(k.code) {
            return Vec::new();
        }
        if k.code == KeyCode::Esc {
            if let Some(Modal::Model { picking, .. }) = &mut self.modal
                && picking.take().is_some()
            {
                return Vec::new();
            }
            // Esc on a permission request is "No", as in Claude Code.
            if let Some(Modal::Approvals { index, answer, .. }) = &self.modal
                && let Some(no) = self
                    .approvals
                    .get(*index)
                    .filter(|a| a.kind != ApprovalKind::Question)
                    .and_then(|a| {
                        choices(a)
                            .iter()
                            .position(|c| matches!(c, Choice::No | Choice::Stop))
                    })
            {
                let (index, answer) = (*index, answer.clone());
                self.modal = None;
                return self.approval_key(KeyEvent::from(KeyCode::Enter), index, answer, no);
            }
            self.dismiss_modal();
            return Vec::new();
        }
        if self.types_through(k) {
            // A letter is the start of a request, never a choice (D-047): the box
            // steps aside and the letter lands in the input. A plan opens again once the
            // input is empty (D-143): nothing runs until it is answered.
            if matches!(self.modal, Some(Modal::Plan { .. })) {
                self.modal = None;
                self.modal_opened = None;
            } else {
                self.dismiss_modal();
            }
            self.focus = crate::app::Focus::Input;
            return self.input_key(k);
        }
        match self.modal.take() {
            Some(Modal::Approvals {
                index,
                answer,
                choice,
            }) => self.approval_key(k, index, answer, choice),
            Some(Modal::Plan {
                id,
                plan,
                scroll,
                choice,
                note,
            }) => self.plan_key(k, id, plan, (scroll, choice), note),
            Some(Modal::Model {
                settings,
                row,
                column,
                picking: None,
            }) => self.model_key(k, settings, row, column),
            Some(Modal::Model {
                settings,
                row,
                column,
                picking: Some(at),
            }) => self.pick_key(k.code, settings, (row, column), at),
            Some(Modal::Resume { list, at }) => self.resume_key(k.code, list, at),
            Some(Modal::Settings { values, row }) => self.settings_key(k, values, row),
            Some(Modal::Memory { data, row }) => self.memory_key(k, data, row),
            Some(Modal::Sandbox { check, choice }) => self.sandbox_key(k.code, check, choice),
            Some(Modal::Away { choice }) => self.away_key(k.code, choice),
            Some(Modal::Projects { list, at }) => self.projects_key(k.code, list, at),
            Some(Modal::Menu { row, at }) => self.menu_key(k.code, row, at),
            Some(Modal::Quick { row, settings }) => self.quick_key(k.code, row, settings),
            None => Vec::new(),
        }
    }

    /// pgup pgdn home end scroll a request taller than the screen (#370); its answers
    /// stay in view. ↑↓ keep choosing an answer. Whether `code` scrolled.
    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: only the page keys scroll"
    )]
    fn scroll_request(&mut self, code: KeyCode) -> bool {
        let Some(Modal::Approvals { index, .. }) = &self.modal else {
            return false;
        };
        let Some(id) = self.approvals.get(*index).map(|a| a.id) else {
            return false;
        };
        let page = self.request_page.get().max(1);
        let now = if self.request_scroll.0 == id {
            self.request_scroll.1
        } else {
            0
        };
        let to = match code {
            KeyCode::PageUp => now.saturating_sub(page),
            KeyCode::PageDown => now.saturating_add(page),
            KeyCode::Home => 0,
            KeyCode::End => usize::MAX,
            _ => return false,
        };
        self.request_scroll = (id, to.min(self.request_scroll_max.get()));
        true
    }

    /// Pasted `line` goes into the open question's answer box, or the note to Chef of
    /// a plan; other boxes take choices only, so a paste there does nothing.
    pub(crate) fn paste_answer(&mut self, line: &str) {
        if let Some(Modal::Plan { choice, note, .. }) = &mut self.modal {
            if *choice == PLAN_TELL {
                note.insert_str(line);
            }
            return;
        }
        let Some(Modal::Approvals { index, answer, .. }) = &mut self.modal else {
            return;
        };
        let question = self
            .approvals
            .get(*index)
            .is_some_and(|a| a.kind == ApprovalKind::Question);
        if question {
            answer.insert_str(line);
        }
    }

    /// Whether `k` is a letter typed at a box whose choices are digits: a permission
    /// request or a plan (a question's box takes text).
    fn types_through(&self, k: KeyEvent) -> bool {
        let KeyCode::Char(c) = k.code else {
            return false;
        };
        if c.is_ascii_digit() || k.modifiers.contains(KeyModifiers::CONTROL) {
            return false;
        }
        match &self.modal {
            // With "No" highlighted, letters tell the agent what to do instead.
            Some(Modal::Approvals { index, choice, .. }) => {
                self.approvals.get(*index).is_some_and(|a| {
                    a.kind != ApprovalKind::Question && choices(a).get(*choice) != Some(&Choice::No)
                })
            }
            // With "No, tell Chef" highlighted, letters are the note.
            Some(Modal::Plan { choice, .. }) => *choice != PLAN_TELL,
            Some(
                Modal::Sandbox { .. }
                | Modal::Away { .. }
                | Modal::Menu { .. }
                | Modal::Projects { .. },
            ) => true,
            // The panel's space changes a value.
            Some(
                Modal::Model { .. }
                | Modal::Resume { .. }
                | Modal::Settings { .. }
                | Modal::Memory { .. }
                | Modal::Quick { .. },
            )
            | None => false,
        }
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    fn approval_key(
        &mut self,
        key: KeyEvent,
        index: usize,
        mut answer: input::Line,
        choice: usize,
    ) -> Vec<Cmd> {
        let Some(request) = self.approvals.get(index).cloned() else {
            return Vec::new();
        };
        if request.kind == ApprovalKind::Question {
            return self.question_key(key, index, answer, &request);
        }
        let count = self.approvals.len();
        let options = choices(&request);
        let keep = |index: usize, answer: input::Line, choice: usize| {
            Some(Modal::Approvals {
                index,
                answer,
                choice,
            })
        };
        let pick = |picked: Choice, answer: &input::Line| {
            let text = Some(answer.text().trim().to_owned()).filter(|t| !t.is_empty());
            let (verdict, text, remember) = match picked {
                // "Let it run" runs what Chef allowed now (D-068).
                Choice::Yes | Choice::LetRun => (Verdict::Allow, None, None),
                Choice::Project => (Verdict::Allow, None, Some(Remember::Project)),
                Choice::Everything => (Verdict::Allow, None, Some(Remember::Everything)),
                Choice::No => (Verdict::Deny, text, None),
                Choice::Stop => (Verdict::Deny, None, None),
            };
            vec![Cmd::Decide(DecideParams {
                id: request.id,
                verdict,
                text,
                remember,
            })]
        };
        let last = options.len().saturating_sub(1);
        let mut cmds = Vec::new();
        self.modal = match key.code {
            KeyCode::Tab => keep((index + 1) % count, input::Line::default(), 0),
            KeyCode::BackTab => keep((index + count - 1) % count, input::Line::default(), 0),
            KeyCode::Down => keep(index, answer, (choice + 1).min(last)),
            KeyCode::Up => keep(index, answer, choice.saturating_sub(1)),
            KeyCode::Enter => {
                if let Some(picked) = options.get(choice) {
                    cmds = pick(*picked, &answer);
                }
                keep(index, input::Line::default(), 0)
            }
            KeyCode::Char(digit) if digit.is_ascii_digit() && answer.text().is_empty() => {
                let chosen = digit
                    .to_digit(10)
                    .and_then(|n| usize::try_from(n).ok())
                    .and_then(|n| n.checked_sub(1));
                match chosen.and_then(|at| options.get(at).map(|picked| (at, *picked))) {
                    // "No" by number highlights it, so a reason can be typed.
                    Some((at, Choice::No)) => keep(index, answer, at),
                    Some((_, picked)) => {
                        cmds = pick(picked, &answer);
                        keep(index, input::Line::default(), 0)
                    }
                    None => keep(index, answer, choice),
                }
            }
            KeyCode::Char(typed) if options.get(choice) == Some(&Choice::No) => {
                answer.insert(typed);
                keep(index, answer, choice)
            }
            KeyCode::Backspace => {
                answer.backspace();
                keep(index, answer, choice)
            }
            _ => keep(index, answer, choice),
        };
        cmds
    }

    /// A question: a digit picks a suggested answer, text is typed and sent.
    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    fn question_key(
        &mut self,
        k: KeyEvent,
        index: usize,
        mut answer: input::Line,
        a: &Approval,
    ) -> Vec<Cmd> {
        let n = self.approvals.len();
        let keep = |index: usize, answer: input::Line| {
            Some(Modal::Approvals {
                index,
                answer,
                choice: 0,
            })
        };
        let decide = |text: String| {
            vec![Cmd::Decide(DecideParams {
                id: a.id,
                verdict: Verdict::Answer,
                text: Some(text),
                remember: None,
            })]
        };
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let mut cmds = Vec::new();
        self.modal = match k.code {
            KeyCode::Tab | KeyCode::Down => keep((index + 1) % n, input::Line::default()),
            KeyCode::BackTab | KeyCode::Up => keep((index + n - 1) % n, input::Line::default()),
            KeyCode::Char(c) if answer.text().is_empty() && c.is_ascii_digit() => {
                let chosen = c
                    .to_digit(10)
                    .and_then(|d| usize::try_from(d).ok())
                    .and_then(|d| d.checked_sub(1))
                    .and_then(|d| a.options.get(d));
                if let Some(option) = chosen {
                    cmds = decide(option.clone());
                } else {
                    answer.insert(c);
                }
                keep(index, answer)
            }
            KeyCode::Char(c) if !ctrl => {
                answer.insert(c);
                keep(index, answer)
            }
            KeyCode::Backspace => {
                answer.backspace();
                keep(index, answer)
            }
            KeyCode::Enter if !answer.text().trim().is_empty() => {
                cmds = decide(answer.text().trim().to_owned());
                keep(index, input::Line::default())
            }
            _ => keep(index, answer),
        };
        cmds
    }

    /// The plan box (#421), as Claude Code's: ↑↓ move `❯`, enter chooses, digits are
    /// shortcuts, pgup pgdn home end scroll the plan. The third choice opens a field
    /// whose text goes to Chef; empty, enter goes back to the choices.
    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    fn plan_key(
        &mut self,
        k: KeyEvent,
        id: String,
        plan: Option<Box<PlanResult>>,
        (mut scroll, mut choice): (usize, usize),
        mut note: input::Line,
    ) -> Vec<Cmd> {
        let (last, page) = self.plan_scroll.get();
        let page = page.max(1);
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let mut picked = None;
        match k.code {
            KeyCode::PageDown => scroll = (scroll + page).min(last),
            KeyCode::PageUp => scroll = scroll.saturating_sub(page),
            KeyCode::Home => scroll = 0,
            KeyCode::End => scroll = last,
            KeyCode::Up => choice = choice.saturating_sub(1),
            KeyCode::Down => choice = (choice + 1).min(PLAN_TELL),
            KeyCode::Enter => picked = Some(choice),
            KeyCode::Char(d @ '1'..='3') if note.text().is_empty() => {
                picked = d
                    .to_digit(10)
                    .and_then(|n| usize::try_from(n).ok())
                    .map(|n| n - 1);
            }
            KeyCode::Char(c) if choice == PLAN_TELL && !ctrl => note.insert(c),
            KeyCode::Backspace if choice == PLAN_TELL => note.backspace(),
            _ => {}
        }
        let mut cmds = Vec::new();
        match picked {
            // Answered: the refresh already on its way must not open it again (#146).
            Some(PLAN_APPROVE) if plan.is_some() => {
                self.dismissed_plans.insert(id.clone());
                self.modal = None;
                return vec![Cmd::ApprovePlan(id)];
            }
            Some(PLAN_EDIT) => {
                choice = PLAN_EDIT;
                if let Some(text) = plan
                    .as_ref()
                    .and_then(|p| serde_json::to_string_pretty(&p.plan).ok())
                {
                    cmds.push(Cmd::EditPlan {
                        id: id.clone(),
                        text,
                    });
                }
            }
            Some(PLAN_TELL) if k.code == KeyCode::Enter => {
                let text = note.text().trim().to_owned();
                if text.is_empty() {
                    choice = PLAN_APPROVE;
                } else {
                    // Chef changes the plan or answers; the box waits until then.
                    self.dismissed_plans.insert(id.clone());
                    self.plan_told = Some(id.clone());
                    self.modal = None;
                    self.notice = Some(format!("sent to Chef · /plan to open {id} again"));
                    // To the conversation Chef presented it in, when the task says (#446).
                    let conversation = self
                        .tasks
                        .iter()
                        .find(|t| t.id == id)
                        .and_then(|t| t.conversation)
                        .or(self.chat.id);
                    return self
                        .say_in(conversation, format!("About the plan of task {id}: {text}"));
                }
            }
            Some(PLAN_TELL) => choice = PLAN_TELL,
            _ => {}
        }
        self.modal = Some(Modal::Plan {
            id,
            plan,
            scroll,
            choice,
            note,
        });
        cmds
    }
}

/// The plan box's choices, top to bottom (#421).
pub const PLAN_APPROVE: usize = 0;
/// Opens the plan in the editor.
pub const PLAN_EDIT: usize = 1;
/// Tells Chef what to change.
pub const PLAN_TELL: usize = 2;

/// The plan box's question and choices, `❯` on the highlighted one; the third one's
/// field under it while it is highlighted.
#[must_use]
pub fn plan_choices(choice: usize, note: &str) -> Vec<String> {
    let mut out = vec![String::new(), "Would you like to proceed?".to_owned()];
    for (i, text) in [
        "Yes, start the work",
        "Edit the plan in your editor",
        "No, tell Chef what to change",
    ]
    .iter()
    .enumerate()
    {
        let mark = if i == choice { "❯" } else { " " };
        out.push(format!("{mark} {}. {text}", i + 1));
    }
    if choice == PLAN_TELL {
        out.push(format!("     › {note}"));
    }
    out
}

/// One answer to a permission request, in Claude Code's order (D-056).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// Allow this once.
    Yes,
    /// Allow it, and requests like it in this project from now on.
    Project,
    /// Refuse it; what is typed tells the agent what to do instead.
    No,
    /// Allow it, and never ask again anywhere.
    Everything,
    /// Run what Chef allowed now (D-068).
    LetRun,
    /// Stop what Chef allowed: the user overrules Chef (D-068).
    Stop,
}

/// The answers a permission request offers: "don't ask again in this project" only
/// when the daemon found rules for it, and "never ask again" after Claude Code's three.
#[must_use]
pub fn choices(a: &Approval) -> Vec<Choice> {
    if a.held_until.is_some() {
        return vec![Choice::LetRun, Choice::Stop];
    }
    let mut out = vec![Choice::Yes];
    if !a.options.is_empty() && a.kind != ApprovalKind::ModeChange {
        out.push(Choice::Project);
    }
    out.push(Choice::No);
    if a.kind != ApprovalKind::ModeChange {
        out.push(Choice::Everything);
    }
    out
}

/// What a remembered rule covers, in words: `Bash(npm test:*)` → `npm test`.
fn covers(rule: &str) -> String {
    if let Some(cmd) = rule
        .strip_prefix("Bash(")
        .and_then(|r| r.strip_suffix(":*)"))
    {
        return format!("{cmd} commands");
    }
    if let Some(dir) = rule
        .strip_prefix("Read(/")
        .and_then(|r| r.strip_suffix("/**)"))
    {
        return format!("reads in {dir}");
    }
    if let Some(host) = rule
        .strip_prefix("WebFetch(domain:")
        .and_then(|r| r.strip_suffix(')'))
    {
        return format!("fetches from {host}");
    }
    match rule {
        "Edit" => "file edits".to_owned(),
        "Edit(./**)" => "file edits in this project".to_owned(),
        other => other.to_owned(),
    }
}

/// The question a permission request's box asks, by what it wants, and whose it is:
/// a task's, or Chef's own in this conversation or another (`name (project)`).
fn heading(a: &Approval, here: Option<i64>) -> String {
    let what = match a.kind {
        ApprovalKind::Command => "Bash command".to_owned(),
        ApprovalKind::FileChange => "Edit file".to_owned(),
        ApprovalKind::ModeChange => "Permission mode change".to_owned(),
        ApprovalKind::Question => "Question".to_owned(),
        ApprovalKind::Tool => a.tool.clone().unwrap_or_else(|| "Tool".to_owned()),
    };
    let deciding = if a.chef && a.held_until.is_none() {
        " · Chef is deciding"
    } else {
        ""
    };
    let on = match (&a.task_id, a.conversation) {
        (Some(t), _) => format!("task {t}"),
        (None, Some(c)) if Some(c) == here => "this conversation".to_owned(),
        (None, _) => a.about.clone().unwrap_or_else(|| a.on()),
    };
    format!("{what} · {} · {on}{deciding}", a.who())
}

/// A request Chef allowed and holds (D-068): what it allowed and why, and the seconds
/// left before it runs.
fn held_lines(
    a: &Approval,
    until: OffsetDateTime,
    choice: usize,
    now: Option<OffsetDateTime>,
) -> Vec<String> {
    let what: Vec<String> = a.summary.lines().map(crate::transcript::sanitize).collect();
    let why = a.answer.as_deref().unwrap_or_default();
    let why = why.strip_prefix("Chef: ").unwrap_or(why);
    let left = now.map_or(String::new(), |now| {
        let ms = (until - now).whole_milliseconds().max(0);
        format!(" ({}s)", (ms + 999) / 1000)
    });
    // Chef holds only a task's request (D-068).
    let mut out = vec![
        heading(a, None),
        String::new(),
        format!("Chef allowed: {} — {why}", what.join(" ")),
        String::new(),
    ];
    for (i, text) in [format!("Let it run{left}"), "Stop".to_owned()]
        .iter()
        .enumerate()
    {
        let mark = if i == choice { "❯" } else { " " };
        out.push(format!("{mark} {}. {text}", i + 1));
    }
    out
}

/// A request as the lines its box shows. A permission request reads as Claude Code's
/// prompt: what it wants, "Do you want to proceed?", the numbered answers with `❯` on
/// the highlighted one, and under "No" what the agent will be told. One Chef allowed
/// and holds counts down from `now` (D-068).
///
/// The lines from the third up to the next empty one are what it asks for; a box too
/// short for all of them scrolls only those (#370). `here` is the conversation the user
/// sees: Chef's own request from another one names where it belongs (D-089).
#[must_use]
pub fn request_lines(
    a: &Approval,
    choice: usize,
    answer: &str,
    (now, here): (Option<OffsetDateTime>, Option<i64>),
) -> Vec<String> {
    if let Some(until) = a.held_until {
        return held_lines(a, until, choice, now);
    }
    let mut out = vec![heading(a, here), String::new()];
    out.extend(
        a.summary
            .lines()
            .map(|l| format!("  {}", crate::transcript::sanitize(l))),
    );
    if let Some(purpose) = a.purpose.as_deref().filter(|p| !p.trim().is_empty()) {
        out.push(String::new());
        out.push(format!(
            "  What for, says {}: {}",
            a.who(),
            crate::transcript::first_line(purpose, 200)
        ));
    }
    out.push(String::new());
    if a.kind == ApprovalKind::Question {
        for (i, o) in a.options.iter().enumerate() {
            out.push(format!("  {}. {o}", i + 1));
        }
        out.push(format!("› {answer}"));
        return out;
    }
    out.push("Do you want to proceed?".to_owned());
    for (i, c) in choices(a).into_iter().enumerate() {
        let text = match c {
            Choice::Yes => "Yes".to_owned(),
            Choice::Project => format!(
                "Yes, and don't ask again for {} in this project",
                a.options
                    .iter()
                    .map(|r| covers(r))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Choice::No => format!("No, and tell {} what to do differently (esc)", a.who()),
            Choice::Everything => "Yes, and never ask again (any project)".to_owned(),
            // Only a held request offers these, in `held_lines`.
            Choice::LetRun => "Let it run".to_owned(),
            Choice::Stop => "Stop".to_owned(),
        };
        let mark = if i == choice { "❯" } else { " " };
        out.push(format!("{mark} {}. {text}", i + 1));
        if c == Choice::No && i == choice {
            out.push(format!("     › {answer}"));
        }
    }
    out
}

/// A plan as the lines its box shows: each step with importance, scope, verification
/// and reason, then the council's open findings.
#[must_use]
pub fn plan_lines(p: &PlanResult) -> Vec<String> {
    let mut out = vec![p.plan.title.clone(), String::new()];
    for (i, s) in p.plan.steps.iter().enumerate() {
        out.push(format!("{}. {}  [{}]", i + 1, s.title, s.importance));
        if !s.files.is_empty() {
            out.push(format!("   files   {}", s.files.join(", ")));
        }
        if p.task.mode == "team" && !s.builds_on.is_empty() {
            let after: Vec<String> = s.builds_on.iter().map(u32::to_string).collect();
            out.push(format!("   after   step {}", after.join(", ")));
        }
        if let Some(cli) = &s.cli {
            out.push(format!("   by      {cli}"));
        }
        if let Some(v) = &s.verify {
            out.push(format!("   verify  {v}"));
        }
        if !s.reason.trim().is_empty() {
            out.push(format!(
                "   why     {}",
                crate::transcript::first_line(&s.reason, 100)
            ));
        }
    }
    let open: Vec<&openchef_api::FindingWire> = p
        .findings
        .iter()
        .filter(|f| f.status == "open" || f.status == "disputed")
        .collect();
    if !open.is_empty() {
        out.push(String::new());
        out.push("Open council findings:".into());
        for f in open {
            out.push(format!("  {} [{}] {}", f.id, f.severity, f.claim));
        }
    }
    out
}
