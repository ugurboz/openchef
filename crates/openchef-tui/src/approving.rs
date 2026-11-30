//! Requests and plans waiting for the user (R6.3, §9.2, §7.5 phase 3): a focused box
//! for each; nothing is approved by a key outside it (§12.2).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use openchef_api::{DecideParams, EditParams, PlanResult, Verdict};
use openchef_core::{Approval, ApprovalKind};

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
        if let Some(Modal::Approvals { index, .. }) = &mut self.modal {
            match shown.and_then(|id| self.approvals.iter().position(|a| a.id == id)) {
                Some(i) => *index = i,
                None if self.approvals.is_empty() => self.modal = None,
                None => *index = (*index).min(self.approvals.len() - 1),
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
        self.set_approvals(rest);
        vec![Cmd::RefreshApprovals]
    }

    /// Opens the plan box for the opened task when it awaits approval.
    pub(crate) fn open_plan(&mut self) -> Vec<Cmd> {
        let Some(id) = self.opened.as_ref().map(|o| o.id.clone()) else {
            return Vec::new();
        };
        let awaiting = self
            .opened
            .as_ref()
            .and_then(|o| o.detail.as_ref())
            .is_some_and(|d| d.task.status == "awaiting_approval");
        if !awaiting {
            self.notice = Some(format!("task {id} has no plan waiting for approval"));
            return Vec::new();
        }
        self.modal = Some(Modal::Plan {
            id: id.clone(),
            plan: None,
            scroll: 0,
        });
        vec![Cmd::GetPlan(id)]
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
        if k.code == KeyCode::Esc {
            self.modal = None;
            return Vec::new();
        }
        match self.modal.take() {
            Some(Modal::Approvals { index, answer }) => self.approval_key(k, index, answer),
            Some(Modal::Plan { id, plan, scroll }) => self.plan_key(k.code, id, plan, scroll),
            Some(Modal::Model {
                settings,
                row,
                column,
            }) => self.model_key(k, settings, row, column),
            None => Vec::new(),
        }
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    fn approval_key(&mut self, k: KeyEvent, index: usize, mut answer: input::Line) -> Vec<Cmd> {
        let Some(a) = self.approvals.get(index).cloned() else {
            return Vec::new();
        };
        let n = self.approvals.len();
        let keep = |index: usize, answer: input::Line| Some(Modal::Approvals { index, answer });
        let decide = |verdict: Verdict, text: Option<String>| {
            vec![Cmd::Decide(DecideParams {
                id: a.id,
                verdict,
                text,
            })]
        };
        let question = a.kind == ApprovalKind::Question;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let mut cmds = Vec::new();
        self.modal = match k.code {
            KeyCode::Tab | KeyCode::Down => keep((index + 1) % n, input::Line::default()),
            KeyCode::BackTab | KeyCode::Up => keep((index + n - 1) % n, input::Line::default()),
            KeyCode::Char('y') if !question => {
                cmds = decide(Verdict::Allow, None);
                keep(index, answer)
            }
            KeyCode::Char('n') if !question => {
                cmds = decide(Verdict::Deny, None);
                keep(index, answer)
            }
            KeyCode::Char(c) if question && answer.text().is_empty() && c.is_ascii_digit() => {
                let chosen = c
                    .to_digit(10)
                    .and_then(|d| usize::try_from(d).ok())
                    .and_then(|d| d.checked_sub(1))
                    .and_then(|d| a.options.get(d));
                if let Some(option) = chosen {
                    cmds = decide(Verdict::Answer, Some(option.clone()));
                } else {
                    answer.insert(c);
                }
                keep(index, answer)
            }
            KeyCode::Char(c) if question && !ctrl => {
                answer.insert(c);
                keep(index, answer)
            }
            KeyCode::Backspace if question => {
                answer.backspace();
                keep(index, answer)
            }
            KeyCode::Enter if question && !answer.text().trim().is_empty() => {
                let text = answer.text().trim().to_owned();
                cmds = decide(Verdict::Answer, Some(text));
                keep(index, input::Line::default())
            }
            _ => keep(index, answer),
        };
        cmds
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    fn plan_key(
        &mut self,
        code: KeyCode,
        id: String,
        plan: Option<Box<PlanResult>>,
        scroll: usize,
    ) -> Vec<Cmd> {
        let loaded = plan.is_some();
        let reopen = |scroll: usize, plan: Option<Box<PlanResult>>, id: String| {
            Some(Modal::Plan { id, plan, scroll })
        };
        let (modal, cmds) = match code {
            KeyCode::Char('y') if loaded => (None, vec![Cmd::ApprovePlan(id)]),
            KeyCode::Char('x') if loaded => (None, vec![Cmd::RejectPlan(id)]),
            KeyCode::Char('e') => {
                let text = plan
                    .as_ref()
                    .and_then(|p| serde_json::to_string_pretty(&p.plan).ok());
                match text {
                    Some(text) => (
                        reopen(scroll, plan, id.clone()),
                        vec![Cmd::EditPlan { id, text }],
                    ),
                    None => (reopen(scroll, plan, id), Vec::new()),
                }
            }
            KeyCode::Down | KeyCode::Char('j') => (reopen(scroll + 1, plan, id), Vec::new()),
            KeyCode::Up | KeyCode::Char('k') => {
                (reopen(scroll.saturating_sub(1), plan, id), Vec::new())
            }
            _ => (reopen(scroll, plan, id), Vec::new()),
        };
        self.modal = modal;
        cmds
    }
}

/// A request as the lines its box shows.
#[must_use]
pub fn request_lines(a: &Approval) -> Vec<String> {
    let mut out = vec![format!(
        "{} · task {} · agent {}",
        a.kind, a.task_id, a.agent
    )];
    if let Some(tool) = &a.tool {
        out.push(format!("tool     {tool}"));
    }
    out.push(String::new());
    out.extend(a.summary.lines().map(crate::transcript::sanitize));
    out.push(String::new());
    if a.kind == ApprovalKind::Question {
        for (i, o) in a.options.iter().enumerate() {
            out.push(format!("  {}. {o}", i + 1));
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
        if let Some(v) = &s.verify {
            out.push(format!("   verify  {v}"));
        }
        out.push(format!(
            "   why     {}",
            crate::transcript::first_line(&s.reason, 100)
        ));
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
