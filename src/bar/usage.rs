//! The Skydive trial may have a different allowance from ordinary Codex usage.
use super::*;
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq)]
struct Window {
    used: u8,
    trial: bool,
    seconds: Option<u64>,
    reset_at: Option<u64>,
}

impl Window {
    fn parse(data: &Value) -> Option<Self> {
        let used = data["used_percent"].as_f64()?;
        if !(0.0..=100.0).contains(&used) {
            return None;
        }
        Some(Self {
            used: used.floor() as u8,
            trial: data["is_trial"].as_bool().unwrap_or(false),
            seconds: data["limit_window_seconds"].as_u64(),
            reset_at: data["reset_at"].as_u64(),
        })
    }

    fn label(&self, index: usize) -> &'static str {
        match (self.trial, self.seconds) {
            (true, _) => "Trial",
            (_, Some(604800)) => "Weekly",
            (_, Some(18000)) => "5 hours",
            _ if index == 0 => "Primary",
            _ => "Secondary",
        }
    }

    fn threshold(&self) -> u8 {
        [50, 80, 95, 100]
            .into_iter()
            .rev()
            .find(|n| self.used >= *n)
            .unwrap_or(0)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Snapshot {
    windows: [Option<Window>; 2],
    reached: bool,
    credits: Option<f64>,
}

impl Snapshot {
    fn parse(data: &Value) -> Option<Self> {
        let limits = data
            .get("skydive_rate_limit")
            .filter(|v| !v.is_null())
            .unwrap_or(&data["rate_limit"]);
        let windows = ["primary_window", "secondary_window"].map(|key| Window::parse(&limits[key]));
        let reached = limits["limit_reached"].as_bool() == Some(true);
        if !reached && windows.iter().all(Option::is_none) {
            return None;
        }
        let value = &data["credits"]["balance"];
        let credits = value
            .as_f64()
            .or_else(|| value.as_str()?.parse().ok())
            .filter(|v| v.is_finite() && (0.0..=1e12).contains(v));
        Some(Self {
            windows,
            reached,
            credits,
        })
    }

    fn new_notice(&self, prior: Option<&Self>) -> bool {
        if self.reached && prior.is_none_or(|s| !s.reached) {
            return true;
        }
        self.windows.iter().enumerate().any(|(i, window)| {
            let Some(w) = window else { return false };
            let previous = prior.and_then(|s| s.windows[i].as_ref()).filter(|old| {
                (old.trial, old.seconds, old.reset_at) == (w.trial, w.seconds, w.reset_at)
            });
            w.threshold() > previous.map_or(0, Window::threshold)
        })
    }
}

pub(super) async fn fetch(accounts: &auth::Accounts) -> Option<Snapshot> {
    // Reuse the selected profile and its normal HTTPS-only, no-redirect client.
    // Do not send the body, account identity or network errors to the UI.
    let creds = auth::resolve_for(accounts).await.ok()?;
    let response = creds
        .client()
        .ok()?
        .get("https://chatgpt.com/backend-api/wham/usage?source=skydive")
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    Snapshot::parse(&response.json().await.ok()?)
}

#[derive(Default, Debug)]
pub(super) struct Meter {
    pending: Option<Uuid>,
    last: Option<(Instant, Snapshot)>,
    next: Option<Instant>,
    failed: bool,
    notice_until: Option<Instant>,
}

impl Meter {
    fn request(&mut self) -> Option<BarAction> {
        if self.pending.is_some() {
            return None;
        }
        let id = Uuid::new_v4();
        self.pending = Some(id);
        Some(BarAction::RefreshUsage(id))
    }

    pub(super) fn finish(&mut self, id: Uuid, result: Option<Snapshot>, now: Instant) {
        if self.pending != Some(id) {
            return;
        }
        self.pending = None;
        self.next = Some(now + INTERVAL);
        self.failed = result.is_none();
        if let Some(snapshot) = result {
            if snapshot.new_notice(self.last.as_ref().map(|(_, s)| s)) {
                self.notice_until = Some(now + Duration::from_secs(15));
            }
            self.last = Some((now, snapshot));
        } else {
            self.notice_until = None;
        }
    }

    pub(super) fn disconnected(&mut self) {
        self.next = None;
        self.pending = None;
        self.notice_until = None;
    }

    pub(super) fn notice(&self, ui: &mut egui::Ui, p: &Palette, now: Instant) {
        let Some(until) = self.notice_until.filter(|t| *t > now) else {
            return;
        };
        let Some((_, data)) = &self.last else { return };
        ui.ctx().request_repaint_after(until - now);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Skydive usage").color(p.amber));
            for (i, window) in data.windows.iter().enumerate() {
                if let Some(w) = window
                    && w.threshold() > 0
                {
                    ui.label(w.label(i));
                    ui.monospace(w.used.to_string());
                    ui.label("%");
                }
            }
            if data.reached {
                ui.label("Limit reached");
            }
        });
    }

    fn details(&self, ui: &mut egui::Ui, p: &Palette) {
        if self.failed {
            ui.label(RichText::new("Refresh failed").color(p.amber));
        }
        let Some((checked, data)) = &self.last else {
            return;
        };
        let age = checked.elapsed().as_secs();
        ui.ctx().request_repaint_after(Duration::from_secs(10));
        ui.horizontal_wrapped(|ui| {
            ui.label(if self.failed || age > 90 {
                "Last known usage"
            } else {
                "Checked"
            });
            ui.monospace(age.to_string());
            ui.label("s ago");
            if data.reached {
                ui.label(RichText::new("Limit reached").color(p.amber));
            }
            if let Some(balance) = data.credits {
                ui.label("Credits");
                ui.monospace(balance.to_string());
            }
        });
        for (i, window) in data.windows.iter().enumerate() {
            let Some(w) = window else { continue };
            ui.horizontal_wrapped(|ui| {
                ui.label(w.label(i));
                ui.add(egui::ProgressBar::new(f32::from(w.used) / 100.0).desired_width(110.0));
                ui.monospace(w.used.to_string());
                ui.label("% used");
                if let (Some(reset), Ok(now)) =
                    (w.reset_at, SystemTime::now().duration_since(UNIX_EPOCH))
                {
                    if reset > now.as_secs() {
                        let minutes = (reset - now.as_secs()).div_ceil(60);
                        ui.label("Resets in");
                        ui.monospace((minutes / 60).to_string());
                        ui.label("h");
                        ui.monospace((minutes % 60).to_string());
                        ui.label("min");
                    } else {
                        ui.label("Reset due");
                    }
                }
            });
        }
    }
}

impl BarApp {
    pub(super) fn poll_usage(&mut self, ctx: &egui::Context) {
        if self.state.connection != ConnectionState::Connected
            || self.state.base_opts.loaded_config.usage_reminders != Some(true)
            || self.state.usage.pending.is_some()
        {
            return;
        }
        let now = Instant::now();
        if let Some(next) = self.state.usage.next.filter(|t| *t > now) {
            ctx.request_repaint_after(next - now);
        } else if let Some(action) = self.state.usage.request() {
            self.dispatch(action);
        }
    }

    pub(super) fn usage_ui(&mut self, ui: &mut egui::Ui, p: &Palette) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Skydive usage");
            let pending = self.state.usage.pending.is_some();
            if ui.add_enabled(!pending, egui::Button::new(if pending { "Checking…" } else { "Refresh" })).clicked()
                && let Some(action) = self.state.usage.request()
            {
                self.dispatch(action);
            }
            if toggle_chip(ui, p, &mut self.state.settings.usage_reminders, "Usage reminders", true, false)
                .on_hover_text("Check once a minute while connected. Reminders never pause the session or change billing.")
                .clicked() {
                self.save_settings_now(ui.ctx());
            }
        });
        self.state.usage.details(ui, p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn snapshot(used: u8, reset: u64) -> Snapshot {
        Snapshot::parse(&json!({"rate_limit":{"primary_window":{
            "used_percent": used, "reset_at":reset,"limit_window_seconds":604800,"is_trial":true
        }}}))
        .unwrap()
    }

    #[test]
    fn skydive_precedes_shared_usage_and_missing_is_not_zero() {
        let data = json!({
            "rate_limit":{"primary_window":{"used_percent":99}},
            "skydive_rate_limit":{"primary_window":{"used_percent":0,"is_trial":true},
                                  "secondary_window":{"used_percent":73.9,"limit_window_seconds":604800}},
            "credits":{"balance":"0"}
        });
        let snapshot = Snapshot::parse(&data).unwrap();
        let [Some(first), Some(second)] = snapshot.windows else {
            panic!()
        };
        assert_eq!((first.label(0), first.used), ("Trial", 0));
        assert_eq!((second.label(1), second.used), ("Weekly", 73));
        assert_eq!(snapshot.credits, Some(0.0));
        for invalid in [
            json!(null),
            json!({}),
            json!("unavailable"),
            json!(-1),
            json!(101),
        ] {
            assert!(
                Snapshot::parse(&json!({"rate_limit":{"primary_window":{"used_percent":invalid}}}))
                    .is_none()
            );
        }
        assert!(
            Snapshot::parse(&json!({"rate_limit":{"limit_reached":true}}))
                .unwrap()
                .reached
        );
    }

    #[test]
    fn reminders_fire_once_per_threshold_and_reset() {
        let mut last = None;
        for (used, reset, expected) in [
            (0, 1, false),
            (49, 1, false),
            (50, 1, true),
            (63, 1, false),
            (80, 1, true),
            (96, 1, true),
            (97, 1, false),
            (100, 1, true),
            (100, 1, false),
            (80, 2, true),
        ] {
            let now = snapshot(used, reset);
            assert_eq!(now.new_notice(last.as_ref()), expected);
            last = Some(now);
        }
    }

    #[test]
    fn a_late_response_cannot_repopulate_usage_after_an_account_change() {
        let mut state = BarState::new(Options::parse_from(["freefall", "--bar"]));
        let Some(BarAction::RefreshUsage(id)) = state.usage.request() else {
            panic!()
        };
        assert!(state.usage.request().is_none());
        state.apply_bar_event(BarEvent::AccountsChanged(Ok(auth::Accounts::default())));
        let Some(BarAction::RefreshUsage(current)) = state.usage.request() else {
            panic!()
        };
        state.apply_bar_event(BarEvent::Usage(id, Some(snapshot(100, 1))));
        assert!(state.usage.last.is_none());
        assert_eq!(state.usage.pending, Some(current));
        state.apply_bar_event(BarEvent::Usage(current, Some(snapshot(50, 1))));
        assert!(state.usage.notice_until.is_some());
        let Some(BarAction::RefreshUsage(retry)) = state.usage.request() else {
            panic!()
        };
        state.apply_bar_event(BarEvent::Usage(retry, None));
        assert!(state.usage.failed);
        assert!(state.usage.last.is_some());
        assert!(state.usage.notice_until.is_none());
        state.sign_out();
        assert!(state.usage.last.is_none());
    }
}
