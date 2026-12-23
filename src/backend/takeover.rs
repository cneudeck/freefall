//! Give the person at the computer priority over queued desktop actions.
//! The clock on an action is its first arrival, never its dequeue time.
use std::{
    fmt,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::Result;
use futures_util::FutureExt;
use tokio::{
    sync::Notify,
    time::{sleep, timeout},
};

#[cfg(windows)]
pub(crate) mod win32;

/// The command was refused before any of its input reached the desktop.
#[derive(Debug)]
pub(crate) struct LocalInput;

impl fmt::Display for LocalInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Local input took priority")
    }
}

impl std::error::Error for LocalInput {}

#[derive(Default)]
struct State {
    resume_at: Option<Instant>,
    buttons: u8,
}

#[derive(Default)]
pub(crate) struct Takeover {
    state: Mutex<State>,
    pub(crate) release: Notify,
    began: Notify,
}

impl Takeover {
    #[cfg(any(windows, test))]
    pub(crate) fn activity(&self, now: Instant, grace: Duration, down: u8, up: u8) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let entering = state.buttons == 0 && state.resume_at.is_none_or(|at| now >= at);
        state.buttons = (state.buttons | down) & !up;
        state.resume_at = Some(now + grace);
        drop(state);
        if entering {
            self.release.notify_one();
            self.began.notify_one();
        }
    }

    /// Reports when each pause starts and ends.
    pub(crate) async fn watch(&self, mut report: impl FnMut(bool)) -> Result<()> {
        loop {
            self.began.notified().await;
            if self.pause_left(Instant::now()).is_none() {
                continue;
            }
            report(true);
            while let Some(left) = self.pause_left(Instant::now()) {
                sleep(left).await;
            }
            report(false);
        }
    }

    fn permits(&self, received: Instant) -> bool {
        self.pause_left(received).is_none()
    }

    fn pause_left(&self, at: Instant) -> Option<Duration> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.buttons != 0 {
            return Some(Duration::from_millis(50));
        }
        state
            .resume_at
            .and_then(|resume| resume.checked_duration_since(at))
            .filter(|left| !left.is_zero())
    }

    /// Approving a command is local input too. Wait for it to go quiet and return
    /// when control came back, or `None` if the person kept working past `limit`.
    /// Call this only with no inputs held, because it discards pending releases.
    pub(crate) async fn settled(&self, limit: Duration) -> Option<Instant> {
        timeout(limit, async {
            loop {
                // Activity after this drain leaves a new notification behind.
                let _ = self.release.notified().now_or_never();
                let now = Instant::now();
                match self.pause_left(now) {
                    None => return now,
                    Some(left) => sleep(left).await,
                }
            }
        })
        .await
        .ok()
    }

    #[cfg(windows)]
    fn holding(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.buttons != 0
    }
}

/// Cloned into blocking input jobs so an intervening local action can still
/// invalidate them while they wait for a worker or the Enigo lock.
#[derive(Clone, Default)]
pub(crate) struct Permit(Option<(Arc<Takeover>, Instant)>);

impl Permit {
    pub(crate) fn new(takeover: Option<&Arc<Takeover>>, received: Instant) -> Self {
        Self(takeover.map(|guard| (guard.clone(), received)))
    }

    pub(crate) fn check(&self) -> Result<()> {
        match &self.0 {
            Some((guard, received)) if !guard.permits(*received) => Err(LocalInput.into()),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_interruption_invalidates_old_commands_even_after_the_quiet_period() {
        let guard = Arc::new(Takeover::default());
        let start = Instant::now();
        let delay = Duration::from_secs(2);
        let ticket = |ms| Permit::new(Some(&guard), start + Duration::from_millis(ms));
        let prior = ticket(0);
        assert!(prior.check().is_ok());
        guard.activity(start, delay, 0, 0);
        guard.release.notified().await;
        guard.activity(start + Duration::from_secs(1), delay, 0, 0);
        assert!(prior.check().is_err());
        assert!(ticket(2999).check().is_err());
        assert!(ticket(3000).check().is_ok());
        assert!(Permit::default().check().is_ok());
    }

    #[tokio::test]
    async fn settling_waits_for_quiet_and_discards_the_old_notification() {
        let guard = Takeover::default();
        let grace = Duration::from_millis(40);
        let start = Instant::now();
        guard.activity(start, grace, 1, 0);
        assert!(guard.settled(grace).await.is_none());
        guard.activity(Instant::now(), grace, 0, 1);
        let at = guard.settled(Duration::from_secs(5)).await.unwrap();
        assert!(at >= start + grace && guard.permits(at));
        assert!(guard.release.notified().now_or_never().is_none());
        guard.activity(Instant::now(), grace, 0, 0);
        assert!(!guard.permits(at));
        assert!(guard.release.notified().now_or_never().is_some());
    }

    #[tokio::test]
    async fn watching_reports_one_pause_for_continuous_input() {
        let guard = Takeover::default();
        let grace = Duration::from_millis(60);
        let mut seen = Vec::new();
        guard.activity(Instant::now(), grace, 1, 0);
        let person = async {
            sleep(grace * 2).await;
            guard.activity(Instant::now(), grace, 0, 1);
            guard.activity(Instant::now(), grace, 0, 0);
            sleep(grace * 5).await;
        };
        tokio::select! {
            _ = guard.watch(|active| seen.push(active)) => {}
            () = person => {}
        }
        assert_eq!(seen, [true, false]);
    }

    #[test]
    fn a_stationary_drag_blocks_until_each_button_is_released_and_idle() {
        let guard = Takeover::default();
        let t = Instant::now();
        let delay = Duration::from_secs(1);
        guard.activity(t, delay, 1, 0);
        guard.activity(t, delay, 2, 0);
        guard.activity(t + delay, delay, 0, 1);
        assert!(!guard.permits(t + delay * 10));
        guard.activity(t + delay * 10, delay, 0, 2);
        assert!(!guard.permits(t + delay * 10));
        assert!(guard.permits(t + delay * 11));
    }
}
