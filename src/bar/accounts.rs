//! Profile controls share the existing Account tab, OAuth prompts and status.
use super::*;
use auth::AccountEdit;

#[derive(Debug, Default)]
pub(super) struct Editor {
    name: Option<String>,
    confirming: bool,
    error: Option<String>,
    pub pending: bool,
    pub(super) overview: Overview,
}

impl Editor {
    pub fn editing(&self) -> bool {
        self.pending || self.confirming || self.name.is_some()
    }
}

impl BarState {
    pub(super) fn accounts_changed(&mut self, result: Result<auth::Accounts, String>) {
        self.account_editor.pending = false;
        match result {
            Ok(accounts) => {
                if accounts.current != self.base_opts.accounts.current {
                    self.diagnostics = DiagnosticsState::default();
                    self.sign_in = SignInUiState::Idle;
                    self.status_line.clear();
                    self.status_tone = Tone::Info;
                }
                self.base_opts.accounts = accounts;
                self.account_editor = Editor::default();
                self.auth_status = AuthStatus::Unknown;
            }
            Err(error) => {
                self.account_editor.error = Some(error);
                self.account_editor.confirming = false;
            }
        }
    }
}

impl BarApp {
    pub(super) fn account_selector(&mut self, ui: &mut egui::Ui, p: &Palette) {
        let idle = !self.state.is_active()
            && !self.state.sign_in.is_in_progress()
            && !self.state.diagnostics.running
            && !self.state.account_editor.pending;
        let accounts = &self.state.base_opts.accounts;
        let editor = &mut self.state.account_editor;
        let mut action = None;
        let mut focus_name = false;
        ui.add_enabled_ui(idle, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Profile").size(12.).color(p.muted));
                let mut selected = accounts.current.clone();
                egui::ComboBox::from_id_salt("account_profile")
                    .width(190.)
                    .height(150.)
                    .truncate()
                    .selected_text(accounts.label())
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut selected, None, "Default");
                        for profile in &accounts.profiles {
                            ui.selectable_value(
                                &mut selected,
                                Some(profile.clone()),
                                &profile.name,
                            );
                        }
                    })
                    .response
                    .on_hover_text("Use this profile for future connections and wake starts");
                if selected != accounts.current {
                    action = Some(AccountEdit::Select(selected));
                }
                if editor.name.is_none() && !editor.confirming {
                    if action_button(
                        ui,
                        p,
                        "+ Add account",
                        p.secondary_tint(),
                        true,
                        ButtonSpec::CHIP,
                    )
                    .clicked()
                    {
                        focus_name = true;
                        editor.name = Some(String::new());
                        editor.error = None;
                    }
                    if accounts.current.is_some()
                        && button(
                            ui,
                            "Remove",
                            p.ghost_tint(),
                            Lead::None,
                            true,
                            ButtonSpec::CHIP,
                        )
                        .clicked()
                    {
                        editor.confirming = true;
                        editor.error = None;
                    }
                }
            });

            if editor.confirming {
                ui.label(
                    RichText::new(format!(
                        "Remove “{}” and its saved sign-in from this device?",
                        accounts.label()
                    ))
                    .color(p.amber)
                    .size(12.),
                );
            }
            if editor.name.is_some() || editor.confirming {
                ui.horizontal_wrapped(|ui| {
                    if let Some(name) = &mut editor.name {
                        let input = ui.add(
                            TextEdit::singleline(name)
                                .hint_text("Profile name, e.g. Work")
                                .char_limit(40)
                                .desired_width(210.),
                        );
                        if focus_name {
                            input.request_focus();
                        }
                        let submitted =
                            input.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        let create = action_button(
                            ui,
                            p,
                            "Create",
                            p.primary_tint(),
                            !name.trim().is_empty(),
                            ButtonSpec::CHIP,
                        );
                        if (submitted || create.clicked()) && !name.trim().is_empty() {
                            action = Some(AccountEdit::Add(name.clone()));
                        }
                    } else if button(
                        ui,
                        "Remove and use Default",
                        p.warning_tint(),
                        Lead::None,
                        true,
                        ButtonSpec::CHIP,
                    )
                    .clicked()
                    {
                        action = Some(AccountEdit::RemoveCurrent);
                    }
                    if button(
                        ui,
                        "Cancel",
                        p.ghost_tint(),
                        Lead::None,
                        true,
                        ButtonSpec::CHIP,
                    )
                    .clicked()
                    {
                        *editor = Editor::default();
                    }
                });
            }
        });
        if let Some(error) = &editor.error {
            ui.label(RichText::new(error).size(12.).color(p.red_text));
        }
        if let Some(edit) = action {
            editor.pending = true;
            self.dispatch(BarAction::EditAccount(edit));
        }
        ui.add_space(4.0);
    }
}

// Each row uses its own profile identity. Avoid selecting an account in the
// store, even temporarily, and never send auth errors or raw JSON to the bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Usage {
    windows: [Option<(u8, bool)>; 2],
    reached: bool,
}

impl Usage {
    fn parse(data: &serde_json::Value) -> Option<Self> {
        let limit = data
            .get("skydive_rate_limit")
            .filter(|l| !l.is_null())
            .unwrap_or(&data["rate_limit"]);
        let windows = ["primary_window", "secondary_window"].map(|key| {
            let window = &limit[key];
            let used = window["used_percent"].as_f64()?;
            (0.0..=100.0).contains(&used).then(|| {
                (
                    used.floor() as u8,
                    window["is_trial"].as_bool() == Some(true),
                )
            })
        });
        let reached = limit["limit_reached"].as_bool() == Some(true);
        (reached || windows.iter().any(Option::is_some)).then_some(Self { windows, reached })
    }

    async fn fetch(account: &auth::Accounts) -> Option<Self> {
        let creds = auth::resolve_for(account).await.ok()?;
        let response = creds
            .client()
            .ok()?
            .get("https://chatgpt.com/backend-api/wham/usage?source=skydive")
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        Self::parse(&response.json().await.ok()?)
    }
}

fn profiles(accounts: &auth::Accounts) -> impl Iterator<Item = Option<auth::Profile>> + '_ {
    std::iter::once(None).chain(accounts.profiles.iter().cloned().map(Some))
}

pub(super) async fn refresh(
    id: uuid::Uuid,
    accounts: auth::Accounts,
    events: mpsc::UnboundedSender<BarEvent>,
    repaint: Arc<Mutex<Option<egui::Context>>>,
) {
    use futures_util::{StreamExt, stream};
    let jobs = profiles(&accounts).map(|profile| {
        let mut selected = accounts.clone();
        selected.current.clone_from(&profile);
        async move {
            let result = tokio::time::timeout(Duration::from_secs(20), Usage::fetch(&selected))
                .await
                .ok()
                .flatten();
            BarEvent::ProfileUsage(id, profile, result)
        }
    });
    let mut results = stream::iter(jobs).buffer_unordered(2);
    while let Some(event) = results.next().await {
        if events.is_closed() {
            break;
        }
        emit(&events, &repaint, event);
    }
}

#[derive(Debug)]
enum Reading {
    Checking,
    Unavailable,
    Known(Usage, Instant),
}

#[derive(Debug, Default)]
pub(super) struct Overview {
    id: Option<uuid::Uuid>,
    rows: Vec<(Option<auth::Profile>, Reading)>,
}

impl Overview {
    fn start(&mut self, accounts: &auth::Accounts) -> uuid::Uuid {
        let id = uuid::Uuid::new_v4();
        self.id = Some(id);
        self.rows = profiles(accounts).map(|p| (p, Reading::Checking)).collect();
        id
    }

    pub(super) fn finish(
        &mut self,
        id: uuid::Uuid,
        profile: Option<auth::Profile>,
        usage: Option<Usage>,
    ) {
        if self.id != Some(id) {
            return;
        }
        if let Some((_, entry)) = self.rows.iter_mut().find(|(p, _)| *p == profile)
            && matches!(entry, Reading::Checking)
        {
            *entry = usage.map_or(Reading::Unavailable, |u| Reading::Known(u, Instant::now()));
        }
    }
}

impl BarApp {
    pub(super) fn profile_usage_ui(&mut self, ui: &mut egui::Ui) {
        let overview = &mut self.state.account_editor.overview;
        let busy = overview
            .rows
            .iter()
            .any(|(_, r)| matches!(r, Reading::Checking));
        let clicked = ui.add_enabled(!busy,egui::Button::new("Check all profiles"))
            .on_hover_text("Check Skydive usage once for Default and every named profile. Saved logins may refresh.").clicked();
        if clicked {
            let id = overview.start(&self.state.base_opts.accounts);
            self.dispatch(BarAction::RefreshProfiles(id));
            return;
        }
        for (profile, reading) in &overview.rows {
            ui.horizontal_wrapped(|ui| {
                if let Some(p) = profile {
                    ui.label(&p.name);
                } else {
                    ui.label("Default");
                }
                match reading {
                    Reading::Checking => {
                        ui.spinner();
                    }
                    Reading::Unavailable => {
                        ui.label("Unavailable");
                    }
                    Reading::Known(usage, time) => {
                        for (index, window) in usage.windows.iter().enumerate() {
                            if let Some((used, trial)) = window {
                                ui.label(if *trial {
                                    "Trial"
                                } else if index == 0 {
                                    "Primary"
                                } else {
                                    "Secondary"
                                });
                                ui.monospace(used.to_string());
                                ui.label("% used");
                            }
                        }
                        if usage.reached {
                            ui.label("Limit reached");
                        }
                        ui.monospace(time.elapsed().as_secs().to_string());
                        ui.label("s ago");
                        ui.ctx().request_repaint_after(Duration::from_secs(10));
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod overview_tests {
    use super::*;

    #[test]
    fn late_failure_and_duplicate_results_are_scoped_to_their_profile() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("freefall/auth.json");
        let accounts = auth::Accounts::default().edit_at(&path, AccountEdit::Add("工作".into()))?;
        let selected = accounts.current.clone();
        let mut view = Overview::default();
        let old = view.start(&accounts);
        let current = view.start(&accounts);
        let known = Usage::parse(&json!({"rate_limit":{"primary_window":{"used_percent":0}}}));
        view.finish(old, None, None);
        assert!(matches!(view.rows[0].1, Reading::Checking));
        view.finish(current, selected.clone(), known);
        view.finish(current, None, None);
        view.finish(current, selected.clone(), None);
        assert!(matches!(view.rows[0].1, Reading::Unavailable));
        assert!(matches!(view.rows[1].1, Reading::Known(..)));
        assert_eq!(
            auth::Accounts::load_at(Some(&path), None, false)?.current,
            selected
        );
        Ok(())
    }

    #[test]
    fn separate_trial_zero_missing_and_reached_values() {
        let u = Usage::parse(
            &json!({"skydive_rate_limit":{"primary_window":{"used_percent":0,"is_trial":true}},
            "rate_limit":{"primary_window":{"used_percent":91}}}),
        )
        .unwrap();
        assert_eq!(u.windows, [Some((0, true)), None]);
        assert!(
            Usage::parse(&json!({"rate_limit":{"limit_reached":true}}))
                .unwrap()
                .reached
        );
        for invalid in [json!(null), json!(101), json!("error"), json!(-1)] {
            assert!(
                Usage::parse(&json!({"rate_limit":{"primary_window":{"used_percent":invalid}}}))
                    .is_none()
            );
        }
    }
}
