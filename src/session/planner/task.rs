use std::collections::VecDeque;

use serde::Serialize;
use serde_json::Value;
use tokio::time::Instant;

use crate::session::{PlannerActivity, PlannerMessage, PlannerReport};

#[derive(Serialize)]
pub(super) struct Dispatch {
    pub text: String,
    pub accepted: bool,
    #[serde(skip)]
    pub event_id: String,
}

impl Dispatch {
    pub fn new(event: &Value, text: String) -> Self {
        Self {
            event_id: event["event_id"].as_str().unwrap().to_owned(),
            text,
            accepted: false,
        }
    }
}

#[derive(Default, Serialize)]
pub(super) struct Task {
    pub goal: String,
    pub updates: VecDeque<String>,
    pub memory: String,
    pub directive: Option<Dispatch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue: Option<Dispatch>,
    pub last_message: Option<Dispatch>,
    pub waiting_for_user: Option<String>,
    pub progress: Progress,
    #[serde(skip)]
    pub exchange: Vec<Value>,
}

impl Task {
    pub fn activity(&self) -> Box<PlannerActivity> {
        let preview = |text: &String| match text.char_indices().nth(1024) {
            Some((end, _)) => format!("{}…", &text[..end]),
            None => text.clone(),
        };
        let message = |d: &Dispatch| PlannerMessage {
            text: d.text.clone(),
            accepted: d.accepted,
        };
        Box::new(PlannerActivity {
            goal: preview(&self.goal),
            latest_update: self.updates.back().map(preview),
            directive_number: self.progress.directive_number,
            directive: self.directive.as_ref().map(message),
            queue: self.queue.as_ref().map(message),
            message: self.last_message.as_ref().map(message),
            reports: self
                .progress
                .reports
                .iter()
                .rev()
                .take(4)
                .cloned()
                .collect(),
        })
    }

    pub fn update(&mut self, text: &str) {
        self.waiting_for_user = None;
        if self.goal.is_empty() {
            self.goal = text.to_owned();
        } else {
            push(&mut self.updates, text.to_owned());
        }
    }

    pub fn accept(&mut self, id: &str) -> bool {
        if self
            .directive
            .as_ref()
            .is_some_and(|d| !d.accepted && d.event_id == id)
        {
            self.progress.idle_from = Some(Instant::now());
        }
        // Standing orders and their initial queue share a single receipt.
        let mut changed = false;
        for dispatch in [&mut self.directive, &mut self.queue, &mut self.last_message]
            .into_iter()
            .flatten()
        {
            if dispatch.event_id == id && !dispatch.accepted {
                dispatch.accepted = true;
                changed = true;
            }
        }
        changed
    }

    pub fn hold(&mut self) -> bool {
        self.progress.idle_from = None;
        self.last_message = None;
        self.queue = None;
        self.directive.take().is_some()
    }
}

fn push<T>(queue: &mut VecDeque<T>, value: T) {
    if queue.len() == 16 {
        queue.pop_front();
    }
    queue.push_back(value);
}

#[derive(Default, Serialize)]
pub(super) struct Progress {
    pub directive_number: u64,
    succeeded: u64,
    failed: u64,
    recent_actions: VecDeque<Action>,
    observations: VecDeque<Observation>,
    reports: VecDeque<PlannerReport>,
    pub new_reports: u64,
    #[serde(skip)]
    idle_from: Option<Instant>,
}

#[derive(Serialize)]
struct Action {
    kind: &'static str,
    succeeded: bool,
    count: u64,
}

#[derive(Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Observation {
    Label(String),
    Reply(String),
}

impl Progress {
    pub fn input_idle_seconds(&self) -> Option<u64> {
        self.idle_from.map(|start| start.elapsed().as_secs())
    }

    pub fn observe(&mut self, text: &str, reply: bool) -> bool {
        let text = text.trim();
        if text.is_empty() {
            return false;
        }
        if let Some(report) = text.strip_prefix("[To Planner]") {
            let report = PlannerReport {
                directive_number: self.directive_number,
                text: report.trim().chars().take(512).collect(),
            };
            if report.text.is_empty() || self.reports.back() == Some(&report) {
                return false;
            }
            push(&mut self.reports, report);
            self.new_reports += 1;
            return true;
        }
        let observation = if reply {
            Observation::Reply(text.chars().take(512).collect())
        } else {
            Observation::Label(text.chars().take(256).collect())
        };
        if self.observations.back() != Some(&observation) {
            push(&mut self.observations, observation);
        }
        false
    }

    pub fn command(&mut self, kind: &str, succeeded: bool, reply: Option<&str>) -> bool {
        if succeeded {
            self.succeeded += 1;
            if matches!(
                kind,
                "computer.click"
                    | "computer.drag"
                    | "computer.scroll"
                    | "computer.press"
                    | "computer.hotkey"
                    | "computer.hold"
                    | "computer.text"
            ) {
                self.idle_from = Some(Instant::now());
            }
        } else {
            self.failed += 1;
        }
        // Never include typed text, key names, coordinates or local action arguments.
        let kind = match kind {
            "computer.click" => "click",
            "computer.drag" => "drag",
            "computer.move" => "move",
            "computer.scroll" => "scroll",
            "computer.press" | "computer.hotkey" | "computer.hold" | "computer.release" => {
                "key/button"
            }
            "computer.text" => "text",
            "computer.confirm" => "confirmation",
            "computer.sleep" | "computer.wait" => "wait",
            _ if crate::ink::is_drawing(kind) => "drawing",
            _ => "other",
        };
        if let Some(action) = self.recent_actions.back_mut()
            && action.kind == kind
            && action.succeeded == succeeded
        {
            action.count += 1;
        } else {
            push(
                &mut self.recent_actions,
                Action {
                    kind,
                    succeeded,
                    count: 1,
                },
            );
        }
        succeeded && reply.is_some_and(|text| self.observe(text, true))
    }
}

#[test]
fn waits_reports_and_failed_actions_do_not_mask_idle_time() {
    let mut task = Task {
        directive: Some(Dispatch::new(
            &serde_json::json!({"event_id":"orders"}),
            "Inspect".into(),
        )),
        ..Task::default()
    };
    task.accept("orders");
    assert!(task.progress.input_idle_seconds().is_some());
    let idle = Instant::now() - std::time::Duration::from_secs(10);
    task.progress.idle_from = Some(idle);
    task.accept("orders");
    task.progress.command("computer.sleep", true, None);
    task.progress
        .command("computer.ink", true, Some("[To Planner] Waiting"));
    task.progress.command("computer.click", false, None);
    assert_eq!(task.progress.idle_from, Some(idle));
    task.progress.command("computer.click", true, None);
    assert!(task.progress.idle_from.unwrap() > idle);
    task.hold();
    assert_eq!(task.progress.input_idle_seconds(), None);
}
