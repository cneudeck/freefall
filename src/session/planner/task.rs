use std::collections::VecDeque;

use serde::{Serialize, Serializer};
use serde_json::Value;
use tokio::time::Instant;

use crate::session::{PlannerActivity, PlannerMessage, PlannerReport};

const MAX_NUDGES: u32 = 4;

fn age<S: Serializer>(since: &Instant, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_u64(since.elapsed().as_secs())
}

#[derive(Serialize)]
pub(super) struct Dispatch {
    pub text: String,
    pub accepted: bool,
    #[serde(skip)]
    pub event_id: String,
    #[serde(rename = "age_seconds", serialize_with = "age")]
    pub sent_at: Instant,
}

impl Dispatch {
    pub fn new(event: &Value, text: String) -> Self {
        Self {
            event_id: event["event_id"].as_str().unwrap().to_owned(),
            text,
            accepted: false,
            sent_at: Instant::now(),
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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub routine: Vec<String>,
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
                .map(|r| PlannerReport {
                    directive_number: r.directive_number,
                    text: r.text.clone(),
                })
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
        if changed {
            self.progress.stir();
            self.progress.nudges = 0;
        }
        changed
    }

    pub fn hold(&mut self) -> bool {
        self.progress.idle_from = None;
        self.progress.quiet_from = None;
        self.routine.clear();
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
    /// Counts order lists so a report can be matched to the orders it answers.
    pub queue_number: u64,
    succeeded: u64,
    failed: u64,
    recent_actions: VecDeque<Action>,
    observations: VecDeque<Observation>,
    reports: VecDeque<Report>,
    pub new_reports: u64,
    #[serde(skip)]
    pub blocking_reports: u64,
    #[serde(skip)]
    idle_from: Option<Instant>,
    /// Last sign of work of any kind. Unlike `idle_from`, movement and reports count.
    #[serde(skip)]
    quiet_from: Option<Instant>,
    #[serde(skip)]
    nudges: u32,
}

#[derive(Serialize)]
struct Report {
    directive_number: u64,
    queue_number: u64,
    text: String,
    #[serde(rename = "age_seconds", serialize_with = "age")]
    received_at: Instant,
}

/// Reports that need an answer. Orders written without seeing one may be wrong, whereas other
/// news only makes prompt orders more useful.
fn is_blocking_report(text: &str) -> bool {
    let text = text.to_ascii_lowercase().replace('\u{2019}', "'");
    text.contains('?')
        || text.contains("need input")
        || text
            .split(|c: char| !c.is_alphanumeric() && c != '\'')
            .any(|word| {
                matches!(
                    word,
                    "blocked"
                        | "stuck"
                        | "cannot"
                        | "can't"
                        | "unable"
                        | "error"
                        | "failed"
                        | "confirm"
                        | "permission"
                        | "approval"
                )
            })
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

    pub fn quiet_from(&self) -> Option<Instant> {
        self.quiet_from
    }

    fn stir(&mut self) {
        self.quiet_from = Some(Instant::now());
    }

    /// Unanswered reminders back off and then stop, leaving recovery to the parent.
    pub fn nudge_due(&self, seconds: u64) -> bool {
        seconds != 0
            && self.nudges < MAX_NUDGES
            && self
                .quiet_from
                .is_some_and(|t| t.elapsed().as_secs_f64() >= (seconds << self.nudges) as f64)
    }

    pub fn nudged(&mut self) -> u32 {
        self.nudges += 1;
        self.nudges
    }

    #[cfg(test)]
    pub fn quiet_for(&mut self, time: std::time::Duration) {
        self.quiet_from = Some(Instant::now() - time);
    }

    pub fn observe(&mut self, text: &str, reply: bool) -> bool {
        let text = text.trim();
        if text.is_empty() {
            return false;
        }
        self.stir();
        if let Some(report) = text.strip_prefix("[To Planner]") {
            let report = Report {
                directive_number: self.directive_number,
                queue_number: self.queue_number,
                text: report.trim().chars().take(512).collect(),
                received_at: Instant::now(),
            };
            if report.text.is_empty()
                || self.reports.back().is_some_and(|last| {
                    last.directive_number == report.directive_number
                        && last.queue_number == report.queue_number
                        && last.text == report.text
                })
            {
                return false;
            }
            if is_blocking_report(&report.text) {
                self.blocking_reports += 1;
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
        if !matches!(kind, "computer.sleep" | "computer.wait") {
            self.stir();
        }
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
                self.nudges = 0;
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

#[test]
fn unanswered_reminders_back_off_until_input_resumes() {
    let quiet = |p: &mut Progress, s| p.quiet_for(std::time::Duration::from_secs(s));
    let mut progress = Progress::default();
    assert!(!progress.nudge_due(2));
    quiet(&mut progress, 3);
    assert!(progress.nudge_due(2) && !progress.nudge_due(0));
    progress.nudged();
    assert!(!progress.nudge_due(2));
    quiet(&mut progress, 5);
    assert!(progress.nudge_due(2));
    for _ in 1..MAX_NUDGES {
        progress.nudged();
    }
    quiet(&mut progress, 3600);
    assert!(!progress.nudge_due(2));
    // Polling is not work.
    progress.command("computer.sleep", true, None);
    assert!(!progress.nudge_due(2));
    progress.command("computer.click", true, None);
    quiet(&mut progress, 3);
    assert!(progress.nudge_due(2));
}

#[test]
fn a_repeated_report_counts_again_after_new_orders() {
    let mut progress = Progress::default();
    assert!(progress.observe("[To Planner] Awaiting orders", false));
    assert!(!progress.observe("[To Planner] Awaiting orders", false));
    progress.queue_number += 1;
    assert!(progress.observe("[To Planner] Awaiting orders", false));
    let view = serde_json::json!(progress);
    assert_eq!(view["queue_number"], 1);
    assert_eq!(view["reports"][0]["queue_number"], 0);
    assert_eq!(view["reports"][1]["queue_number"], 1);
    assert_eq!(view["reports"][1]["age_seconds"], 0);
}

#[test]
fn only_reports_that_need_an_answer_block_pending_orders() {
    for text in [
        "Which queue?",
        "Export is blocked by a dialog",
        "Can\u{2019}t open the list",
        "Please confirm the total",
    ] {
        assert!(is_blocking_report(text), "{text}");
    }
    for text in [
        "Export confirmed",
        "Disk usage rising on two hosts",
        "No errors, helper idle",
    ] {
        assert!(!is_blocking_report(text), "{text}");
    }
}
