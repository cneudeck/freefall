//! Direct Skydive through the existing ordered text channel, using frames already shared.
use std::{sync::Mutex, time::Duration};

use anyhow::{Context, Result, ensure};
use serde_json::json;
use tokio::{
    sync::{Notify, oneshot},
    time::{Instant, sleep_until, timeout},
};

use super::{Packet, PlannerStatus, Session, SessionEvent, marker_text};
use crate::{
    config::{PLANNER_INTERVAL, PlannerConfig, PlannerMode, PlannerTools, ReviewChange},
    options::Options,
    protocol,
};

mod codex;
mod task;
pub use codex::agent::prepare_planner;
use codex::{Call, Codex, Tool, agent::Agent};
use task::{Dispatch, Task};

const HOLD: &str = "[Planner] Hold. Stop work, release held inputs and wait for a new directive.";
const MAX_CONTINUOUS_REVIEW_FAILURES: u32 = 3;
const QUIET_TICK: Duration = Duration::from_millis(250);

#[derive(Default)]
struct State {
    config: PlannerConfig,
    task: Option<Task>,
    session_notes: String,
    paused: bool,
    checking_safety: bool,
    confirming: bool,
    urgent: bool,
    requested: Option<oneshot::Sender<(u64, Vec<u8>)>>,
}

impl State {
    fn review_at(&self, last: Instant) -> Instant {
        if self.urgent {
            return last;
        }
        let mut seconds = self.config.interval_seconds;
        if self.config.review_on_report
            && self
                .task
                .as_ref()
                .is_some_and(|t| t.progress.new_reports != 0)
        {
            seconds = seconds.min(*PLANNER_INTERVAL.start());
        }
        let next = last + Duration::from_secs(seconds);
        // Work that dries up after the last look needs new orders before the next routine review.
        match self.quiet_from() {
            Some(quiet) if quiet > last => {
                let earliest = last + Duration::from_secs(*PLANNER_INTERVAL.start());
                let quiet = quiet + Duration::from_secs(self.config.nudge_seconds);
                next.min(quiet.max(earliest))
            }
            _ => next,
        }
    }

    fn quiet_from(&self) -> Option<Instant> {
        if self.config.mode == PlannerMode::Step || self.config.nudge_seconds == 0 {
            return None;
        }
        self.task.as_ref()?.progress.quiet_from()
    }

    /// Orders that are safe to resend without asking the parent.
    fn nudge(&mut self) -> Option<(String, u32)> {
        self.active_directive()?;
        let seconds = self.config.nudge_seconds;
        let task = self.task.as_mut()?;
        if self.config.mode != PlannerMode::Continuous
            || task.routine.is_empty()
            || !task.queue.as_ref()?.accepted
            || !task.progress.nudge_due(seconds)
        {
            return None;
        }
        // Skydive only acts under a directive and may no longer have the original in its context.
        let text = format!(
            "Directive: {} You stopped acting. Resume now without replying. Finish any queue item \
             you still have, then loop the routine: {}",
            task.directive.as_ref()?.text,
            numbered(&task.routine)
        );
        Some((text, task.progress.nudged()))
    }

    fn review_summary(&self) -> String {
        let seconds = self.config.interval_seconds;
        let mut summary = if self.config.review_on_report && seconds > *PLANNER_INTERVAL.start() {
            format!("Reviews every {seconds}s, as early as 5s on reports.")
        } else {
            format!("Reviews every {seconds}s. Reports wait for the next review.")
        };
        if self.config.mode != PlannerMode::Step && self.config.nudge_seconds != 0 {
            summary.push_str(&format!(
                " Skydive is reminded to continue after {}s without activity.",
                self.config.nudge_seconds
            ));
        }
        summary
    }

    fn active(&self) -> bool {
        !self.paused
            && !self.checking_safety
            && !self.confirming
            && self
                .task
                .as_ref()
                .is_some_and(|task| task.waiting_for_user.is_none())
    }

    fn active_directive(&self) -> Option<&str> {
        if !self.active() {
            return None;
        }
        let directive = self.task.as_ref()?.directive.as_ref()?;
        directive.accepted.then_some(&directive.event_id)
    }
}

pub(super) struct Planner {
    model: Codex,
    state: Mutex<State>,
    changed: Notify,
    reschedule: Notify,
    pub(super) release: Notify,
}

pub(super) struct Sample {
    requested: oneshot::Sender<(u64, Vec<u8>)>,
    jpeg: Vec<u8>,
}

impl Sample {
    pub(super) fn deliver(self, epoch: u64) {
        let _ = self.requested.send((epoch, self.jpeg));
    }
}

impl Planner {
    pub(super) fn new(opts: &Options) -> Option<Self> {
        if !opts.planner_enabled() {
            return None;
        }
        let mut state = State {
            config: opts.planner_config(),
            session_notes: opts.session_context().unwrap_or_default().to_owned(),
            ..Default::default()
        };
        if !opts.prompt().trim().is_empty() {
            state.task = Some(Task {
                goal: opts.prompt().trim().to_owned(),
                ..Task::default()
            });
        }
        Some(Self {
            model: Codex::default(),
            state: Mutex::new(state),
            changed: Notify::new(),
            reschedule: Notify::new(),
            release: Notify::new(),
        })
    }

    pub(super) fn sample(&self, frame: &crate::frame::VideoFrame) -> Option<Sample> {
        let requested = self.state.lock().unwrap().requested.take()?;
        if requested.is_closed() {
            return None;
        }
        let jpeg = frame.clone().into_jpeg_bytes().ok()?.to_vec();
        Some(Sample { requested, jpeg })
    }

    // A correction immediately retires the old directive, including commands queued under it.
    fn revise(&self, update: impl FnOnce(&mut State)) -> bool {
        let mut state = self.state.lock().unwrap();
        update(&mut state);
        let held = state.task.as_mut().is_some_and(Task::hold);
        if held {
            self.release.notify_one();
        }
        state.urgent = true;
        self.changed.notify_one();
        held
    }

    fn status(&self) -> String {
        let state = self.state.lock().unwrap();
        if state.paused {
            if state.task.is_some() {
                return "Paused. Goal and updates queued. Type /planner resume to continue.".into();
            }
            return "Paused. Type /planner resume to continue.".into();
        }
        let Some(task) = &state.task else {
            return "Waiting for a typed goal.".into();
        };
        if let Some(question) = &task.waiting_for_user {
            return question.clone();
        }
        match &task.directive {
            Some(d) if let Some(queue) = &task.queue => {
                let receipt = if queue.accepted {
                    "received"
                } else {
                    "awaiting receipt"
                };
                format!(
                    "Standing orders — {} · Queue ({receipt}) — {}",
                    d.text, queue.text
                )
            }
            Some(d) if d.accepted => format!("Active directive — {}", d.text),
            Some(d) => format!("Waiting for Skydive to accept — {}", d.text),
            None => "Planning. Skydive is on hold.".into(),
        }
    }

    pub(super) fn accepted(&self, event_id: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .task
            .as_mut()
            .is_some_and(|task| task.accept(event_id))
    }

    pub(super) fn directive_id(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap()
            .active_directive()
            .map(str::to_owned)
    }

    pub(super) fn permits(&self, id: Option<&str>) -> bool {
        id.is_some() && self.state.lock().unwrap().active_directive() == id
    }

    pub(super) fn safety_started(&self) {
        self.state.lock().unwrap().checking_safety = true;
        self.changed.notify_one();
    }

    pub(super) fn safety_finished(&self, blocked: bool) {
        let mut state = self.state.lock().unwrap();
        state.checking_safety = false;
        if blocked {
            state.task = None;
            self.release.notify_one();
        }
        self.changed.notify_one();
    }

    pub(super) fn confirmation_started(&self) {
        self.state.lock().unwrap().confirming = true;
        self.changed.notify_one();
    }

    pub(super) fn confirmation_finished(&self, approved: bool) -> bool {
        let mut state = self.state.lock().unwrap();
        state.confirming = false;
        let stopped = !approved && state.task.as_ref().is_some_and(|t| t.directive.is_some());
        if stopped {
            state.task = None;
            self.release.notify_one();
        }
        self.changed.notify_one();
        stopped
    }

    pub(super) fn label(&self, text: &str) -> bool {
        let mut state = self.state.lock().unwrap();
        if let Some(task) = &mut state.task
            && task.directive.as_ref().is_some_and(|d| d.accepted)
            && task.progress.observe(text, false)
        {
            self.reschedule.notify_one();
            return true;
        }
        false
    }

    pub(super) fn command(
        &self,
        directive: Option<&str>,
        kind: &str,
        succeeded: bool,
        reply: Option<&str>,
    ) -> bool {
        let mut state = self.state.lock().unwrap();
        if matches!(kind, "computer.stop" | "computer.hangup") {
            state.paused = true;
            self.changed.notify_one();
        } else if let Some(task) = &mut state.task
            && task
                .directive
                .as_ref()
                .is_some_and(|d| Some(d.event_id.as_str()) == directive)
            && task.progress.command(kind, succeeded, reply)
        {
            self.reschedule.notify_one();
            return true;
        }
        false
    }

    async fn next_frame(&self) -> (u64, Vec<u8>) {
        loop {
            let (tx, rx) = oneshot::channel();
            self.state.lock().unwrap().requested = Some(tx);
            if let Ok(frame) = rx.await {
                return frame;
            }
            // The queued frame was dropped or superseded before transmission.
        }
    }

    pub(super) async fn run(&self, session: &Session<'_>) -> Result<()> {
        session.ready.subscribe().wait_for(|ready| *ready).await?;
        tokio::select! {
            result = self.reviews(session) => result,
            result = self.keep_moving(session) => result,
        }
    }

    // Skydive's turn ends when it runs out of work and only a message starts another. Resending
    // the standing work locally avoids losing a planner round trip every time that happens.
    async fn keep_moving(&self, session: &Session<'_>) -> Result<()> {
        let mut tick = tokio::time::interval(QUIET_TICK);
        loop {
            tick.tick().await;
            if session.freshness.fresh_epoch().is_none() || session.actions.borrow().paused {
                continue;
            }
            let permit = session.outgoing.reserve().await.context("Peer closed")?;
            let Some((text, attempt)) = self.state.lock().unwrap().nudge() else {
                continue;
            };
            let event = protocol::text_event(&format!("[Planner] {}", marker_text(&text)));
            session.trace.record(
                "planner",
                &json!({"type":"planner.nudge","attempt":attempt,"sent_event_id":event["event_id"]}),
            );
            session.send_event(permit, event);
        }
    }

    async fn reviews(&self, session: &Session<'_>) -> Result<()> {
        {
            let state = self.state.lock().unwrap();
            session.planner_log(&format!(
                "{} · {} Use /planner interval 30, /planner reports on|off, /planner status, pause or resume.",
                state.config.model, state.review_summary()
            ));
            if state.config.tools == PlannerTools::Full {
                session.planner_log("Full access · Local Codex can search the web and run unrestricted commands without approval.");
            }
        }
        session.planner_notice(&self.status()).await?;
        let mut last_review = None;
        let mut agent = None;
        let mut consecutive_failures: u32 = 0;
        loop {
            let active = self.state.lock().unwrap().active();
            if !active {
                agent = None;
                consecutive_failures = 0;
            }
            tokio::select! {
                biased;
                _ = self.changed.notified() => {
                    agent = None;
                    consecutive_failures = 0;
                }
                result = self.review(session, &mut last_review, &mut agent), if active => {
                    match result {
                        Ok(()) => consecutive_failures = 0,
                        Err(error) => {
                            let keep_going = {
                                let state = self.state.lock().unwrap();
                                state.config.mode == PlannerMode::Continuous
                                    && state.active_directive().is_some()
                            };
                            if keep_going && consecutive_failures + 1 < MAX_CONTINUOUS_REVIEW_FAILURES {
                                consecutive_failures += 1;
                                agent = None;
                                session.planner_log(&format!(
                                    "Review failed ({error}). Keeping current plan and retrying ({consecutive_failures}/{MAX_CONTINUOUS_REVIEW_FAILURES})."
                                ));
                            } else {
                                consecutive_failures = 0;
                                let held = self.revise(|s| s.paused = true);
                                session.hold_if_needed(held).await?;
                                session.planner_notice(&format!("Review failed ({error}). Paused. Type /planner resume to retry.")).await?;
                            }
                        }
                    }
                }
            }
        }
    }

    // Reports and timing changes can move the deadline without canceling an in-flight turn.
    async fn wait_for_review(&self, last: Instant) {
        loop {
            let deadline = self.state.lock().unwrap().review_at(last);
            if deadline <= Instant::now() {
                return;
            }
            // Going quiet moves the deadline without a notification.
            let wake = if self.state.lock().unwrap().quiet_from().is_some() {
                deadline.min(Instant::now() + QUIET_TICK)
            } else {
                deadline
            };
            tokio::select! {
                _ = sleep_until(wake) => {}
                _ = self.reschedule.notified() => {}
            }
        }
    }

    async fn review(
        &self,
        session: &Session<'_>,
        last_review: &mut Option<Instant>,
        agent: &mut Option<Agent>,
    ) -> Result<()> {
        if let Some(last) = *last_review {
            self.wait_for_review(last).await;
        }
        let (epoch, jpeg) = self.next_frame().await;
        if session.freshness.fresh_epoch() != Some(epoch) {
            return Ok(());
        }
        let (context, exchange, reports, blocking_reports, config) = {
            let mut state = self.state.lock().unwrap();
            // The interval may have been lengthened while waiting for this frame.
            if last_review.is_some_and(|last| state.review_at(last) > Instant::now()) {
                return Ok(());
            }
            state.urgent = false;
            let Some(task) = &state.task else {
                return Ok(());
            };
            let mut context = json!({
                "platform":session.opts.mode,
                "session_context":session.opts.context(),
                "session_notes":state.session_notes,
                "elapsed_seconds":session.start.elapsed().as_secs(),
                "task":task
            });
            // The local agent retains its first turn. Limited reviews are stateless.
            let brief = state.config.brief.trim();
            if !brief.is_empty() && (state.config.tools == PlannerTools::Limited || agent.is_none())
            {
                context["planner_brief"] = json!(brief);
            }
            if state.config.mode == PlannerMode::Continuous {
                context["input_idle_seconds"] = json!(task.progress.input_idle_seconds());
            }
            (
                context,
                task.exchange.clone(),
                task.progress.new_reports,
                task.progress.blocking_reports,
                state.config.clone(),
            )
        };
        let started = Instant::now();
        *last_review = Some(started);
        let call = match config.tools {
            PlannerTools::Limited => {
                timeout(
                    Duration::from_secs(25),
                    self.model.review(&config, &context, exchange, &jpeg),
                )
                .await
            }
            PlannerTools::Full => {
                timeout(
                    Duration::from_secs(90),
                    Agent::review(agent, &config, &context, &jpeg, session.trace),
                )
                .await
            }
        }
        .context("Planner timed out")??;
        let permit = session.outgoing.reserve().await.context("Peer closed")?;
        if session.freshness.fresh_epoch() != Some(epoch) {
            return Ok(());
        }
        let mut review = json!({
            "type":"planner.review", "mode":config.mode, "tools":config.tools, "tool":call.tool,
            "model":config.model,
            "reasoning_effort":config.reasoning_effort,
            "service_tier":config.request_service_tier(),
            "elapsed_ms":started.elapsed().as_millis(), "memory":call.memory,
            "text":call.text, "queue":call.queue, "routine":call.routine,
            "directive_number":context["task"]["progress"]["directive_number"],
            "input_idle_seconds":context["input_idle_seconds"],
        });
        let waiting = call.tool == Tool::WaitForUpdate;
        let outcome = self.apply(call, reports, blocking_reports)?;
        review["sent_event_id"] = json!(outcome.event.as_ref().map(|e| &e["event_id"]));
        review["applied"] = json!(outcome.notice.is_some() || waiting);
        if let Some(reason) = outcome.discarded_reason {
            review["discarded_reason"] = json!(reason);
        }
        session.trace.record("planner", &review);
        if outcome.release {
            self.release.notify_one();
        }
        if let Some(event) = outcome.event {
            session.send_event(permit, event);
        } else {
            drop(permit);
        }
        if let Some(message) = outcome.notice {
            session.planner_notice(&message).await?;
        }
        Ok(())
    }

    fn apply(&self, mut call: Call, reports: u64, blocking_reports: u64) -> Result<Outcome> {
        let mut state = self.state.lock().unwrap();
        let mode = state.config.mode;
        let task = state.task.as_mut().context("No current goal")?;
        let mut out = Outcome::default();
        if call.tool == Tool::FinishTask && task.progress.new_reports > reports {
            // Never declare a task finished if any late report arrived during inference.
            out.discarded_reason = Some("late_report");
            return Ok(out);
        }
        if call.tool == Tool::UpdateQueue && task.progress.blocking_reports > blocking_reports {
            // These orders may repeat the blocked work or miss the question. Look again at once.
            out.discarded_reason = Some("late_blocking_report");
            state.urgent = true;
            return Ok(out);
        }
        let result = match call.tool {
            Tool::SetDirective | Tool::SetPlan | Tool::UpdateQueue | Tool::MessageSkydive => {
                out.dispatch(mode, task, &call)?
            }
            Tool::WaitForUpdate => {
                ensure!(task.directive.is_some(), "Cannot wait without a directive");
                "Kept the current directive."
            }
            Tool::AskUser | Tool::FinishTask => {
                out.release = task.hold();
                if out.release {
                    out.event = Some(protocol::text_event(HOLD));
                }
                if call.tool == Tool::FinishTask {
                    out.notice = Some(format!("Finished — {}", call.text));
                    state.task = None;
                    return Ok(out);
                }
                task.waiting_for_user = Some(call.text.clone());
                out.notice = Some(format!("Question for you — {}", call.text));
                "Asked the user and suspended work. Check the latest typed update."
            }
        };
        task.progress.new_reports = task.progress.new_reports.saturating_sub(reports);
        task.progress.blocking_reports = task
            .progress
            .blocking_reports
            .saturating_sub(blocking_reports);
        if !call.memory.trim().is_empty() {
            task.memory = std::mem::take(&mut call.memory);
        }
        task.exchange = call.into_exchange(result);
        Ok(out)
    }
}

fn numbered(items: &[String]) -> String {
    items
        .iter()
        .enumerate()
        .map(|(i, item)| format!("{}. {item}", i + 1))
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Default)]
struct Outcome {
    event: Option<serde_json::Value>,
    notice: Option<String>,
    release: bool,
    discarded_reason: Option<&'static str>,
}

impl Outcome {
    fn dispatch(
        &mut self,
        mode: PlannerMode,
        task: &mut Task,
        call: &Call,
    ) -> Result<&'static str> {
        let accepted = |previous: &Option<Dispatch>, text: &str| {
            previous
                .as_ref()
                .is_some_and(|d| d.accepted && d.text == text)
        };
        let queue = numbered(&call.queue);
        // An update without a routine keeps the current one. A new plan starts over.
        let routine = if call.routine.is_empty() && call.tool == Tool::UpdateQueue {
            task.routine.clone()
        } else {
            call.routine.clone()
        };
        let orders = if routine.is_empty() {
            format!("Queue: {queue}")
        } else {
            format!(
                "Queue: {queue} Routine (loop whenever the queue is done or waiting): {}",
                numbered(&routine)
            )
        };
        let duplicate = "Already accepted. No duplicate sent.";
        let message = match call.tool {
            Tool::SetDirective | Tool::SetPlan => {
                let plan = call.tool == Tool::SetPlan;
                let expected = if plan {
                    PlannerMode::Continuous
                } else {
                    PlannerMode::Step
                };
                ensure!(mode == expected, "Wrong directive for planner mode");
                if accepted(&task.directive, &call.text)
                    && (!plan || (accepted(&task.queue, &queue) && routine == task.routine))
                {
                    self.discarded_reason = Some("duplicate");
                    return Ok(duplicate);
                }
                let mut message = format!("Directive: {}", call.text);
                if plan {
                    message.push_str(&format!(" {orders}"));
                }
                message
            }
            Tool::UpdateQueue => {
                ensure!(
                    mode == PlannerMode::Continuous
                        && task.directive.as_ref().is_some_and(|d| d.accepted),
                    "Cannot update the queue without accepted standing orders"
                );
                if accepted(&task.queue, &queue) && routine == task.routine {
                    self.discarded_reason = Some("duplicate");
                    return Ok(duplicate);
                }
                orders
            }
            Tool::MessageSkydive => {
                ensure!(
                    task.directive.is_some(),
                    "Cannot message without a directive"
                );
                if accepted(&task.last_message, &call.text) {
                    self.discarded_reason = Some("duplicate");
                    return Ok(duplicate);
                }
                format!("Message: {}", call.text)
            }
            _ => unreachable!(),
        };
        // The operator can resume from this event even if it stopped after a long wait.
        let message = marker_text(&message);
        let event = if call.tool == Tool::UpdateQueue {
            let orders = &task.directive.as_ref().unwrap().text;
            protocol::text_event(&format!("[Planner] Directive: {orders} {message}"))
        } else {
            protocol::text_event(&format!("[Planner] {message}"))
        };
        if matches!(call.tool, Tool::SetDirective | Tool::SetPlan) {
            self.release = task.hold();
            task.progress.directive_number += 1;
            task.directive = Some(Dispatch::new(&event, call.text.clone()));
        }
        // Only the directive owns the input gate. A new queue keeps its ID stable.
        if !queue.is_empty() {
            task.queue = Some(Dispatch::new(&event, queue));
            task.routine = routine;
            task.progress.queue_number += 1;
            task.last_message = None;
        }
        if call.tool == Tool::MessageSkydive {
            task.last_message = Some(Dispatch::new(&event, call.text.clone()));
        }
        self.event = Some(event);
        self.notice = Some(message);
        Ok("Sent. Check the accepted flag and observations in the next snapshot.")
    }
}

impl Session<'_> {
    pub(crate) fn planner_client(&self) -> Option<protocol::PlannerClient> {
        self.planner.as_ref().map(|p| p.model.client.clone())
    }

    fn planner_log(&self, message: &str) {
        let message = format!("[PLANNER] {}", marker_text(message));
        self.notify(SessionEvent::Log(message.clone()));
        if self.opts.ui {
            let _ = self
                .outgoing
                .try_send(Packet::Json(json!({"kind":"log","message":message})));
        } else {
            super::log(self.trace, &message);
        }
    }

    pub(super) async fn refresh_planner_activity(&self, planner: &Planner) -> Result<()> {
        if self.observer.is_none() && !self.opts.ui {
            return Ok(());
        }
        let activity = planner
            .state
            .lock()
            .unwrap()
            .task
            .as_ref()
            .map(Task::activity);
        if let Some(activity) = activity {
            if self.opts.ui {
                self.send(json!({"kind":"planner_activity","activity":activity}))
                    .await?;
            }
            self.notify(SessionEvent::PlannerActivity(activity));
        }
        Ok(())
    }

    pub(super) async fn planner_notice(&self, message: &str) -> Result<()> {
        let Some(planner) = &self.planner else {
            return Ok(());
        };
        let status = {
            let state = planner.state.lock().unwrap();
            PlannerStatus {
                model: state.config.model.clone(),
                activity: state.task.as_ref().map(Task::activity),
                text: marker_text(message),
                paused: state.paused,
                interval_seconds: state.config.interval_seconds,
                review_on_report: state.config.review_on_report,
                awaiting_reply: !state.paused
                    && state
                        .task
                        .as_ref()
                        .is_some_and(|t| t.waiting_for_user.is_some()),
            }
        };
        self.notify(SessionEvent::Planner(status.clone()));
        if self.opts.ui {
            self.send(json!({"kind":"planner","status":status})).await?;
        } else {
            super::log(self.trace, &format!("[PLANNER] {}", status.text));
        }
        Ok(())
    }

    async fn hold_if_needed(&self, held: bool) -> Result<()> {
        if held {
            self.confirm.resolve(None, false);
            self.event(protocol::text_event(HOLD)).await?;
        }
        Ok(())
    }

    pub(super) async fn update_session_context(&self, notes: &str) -> Result<()> {
        if let Some(planner) = &self.planner {
            let held = planner.revise(|s| s.session_notes = notes.to_owned());
            self.hold_if_needed(held).await?;
            self.planner_notice(&planner.status()).await
        } else {
            self.event(protocol::session_context_update_event(notes))
                .await
        }
    }

    pub(super) async fn update_planner_review(&self, change: ReviewChange) -> Result<()> {
        let Some(planner) = &self.planner else {
            return Ok(());
        };
        let summary = {
            let mut state = planner.state.lock().unwrap();
            if let Err(error) = state.config.apply_review_change(change) {
                self.planner_log(&error.to_string());
                return Ok(());
            }
            planner.reschedule.notify_one();
            state.review_summary()
        };
        self.planner_log(&summary);
        self.notify(SessionEvent::PlannerReview(change));
        if self.opts.ui {
            self.send(json!({"kind":"planner_setting","change":change}))
                .await?;
        }
        Ok(())
    }

    pub(super) async fn submit_text(&self, text: &str) -> Result<()> {
        let Some(planner) = &self.planner else {
            return self.event(protocol::text_event(text)).await;
        };
        let mut words = text.split_whitespace();
        let held = if words.next() == Some("/planner") {
            match (words.next(), words.next(), words.next()) {
                (Some("status"), None, None) => {
                    self.planner_log(&planner.state.lock().unwrap().review_summary());
                    return self.planner_notice(&planner.status()).await;
                }
                (Some("pause"), None, None) => planner.revise(|s| s.paused = true),
                (Some("resume"), None, None) => {
                    if !planner.state.lock().unwrap().paused {
                        return self.planner_notice(&planner.status()).await;
                    }
                    planner.revise(|s| s.paused = false)
                }
                (Some("interval"), Some(value), None) if let Ok(seconds) = value.parse() => {
                    return self
                        .update_planner_review(ReviewChange::IntervalSeconds(seconds))
                        .await;
                }
                (Some("reports"), Some(value @ ("on" | "off")), None) => {
                    return self
                        .update_planner_review(ReviewChange::ReviewOnReport(value == "on"))
                        .await;
                }
                _ => {
                    self.planner_log("Use /planner interval <5–3600>, /planner reports on|off, /planner status, /planner pause or /planner resume.");
                    return Ok(());
                }
            }
        } else {
            planner.revise(|s| s.task.get_or_insert_default().update(text))
        };
        self.hold_if_needed(held).await?;
        self.planner_notice(&planner.status()).await
    }
}

#[cfg(test)]
mod tests;
