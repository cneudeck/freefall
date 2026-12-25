//! Coding agents from the configured helper. The bar is part of the shared screen,
//! so titles stay hidden while a session is active.
use super::*;
use crate::agents::{Agent, AgentState, changes};

#[derive(Debug, Default)]
pub(super) struct Agents {
    list: Option<Vec<Agent>>,
    error: Option<String>,
    notice: Option<String>,
}

impl Agents {
    pub(super) fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    fn count(&self, state: AgentState) -> usize {
        self.list
            .iter()
            .flatten()
            .filter(|agent| agent.state == state)
            .count()
    }
}

impl BarState {
    pub(super) fn update_agents(&mut self, result: Result<Vec<Agent>, String>) {
        let next = match result {
            Ok(next) => next,
            Err(error) => {
                // Keep the last reading so a change during the outage is still noticed.
                self.agents.error = Some(error);
                return;
            }
        };
        self.agents.error = None;
        if let Some(before) = self.agents.list.as_deref() {
            let changed = changes(before, &next);
            if !changed.is_empty() {
                // Notifications also appear on the shared screen, so leave out titles.
                let text = changed
                    .iter()
                    .map(|a| format!("{}: {} · {}", a.project, a.agent, a.state.label()))
                    .collect::<Vec<_>>()
                    .join("\n");
                let tone = if changed.iter().all(|a| a.state == AgentState::Done) {
                    Tone::Info
                } else {
                    Tone::Warning
                };
                self.apply_event(SessionEvent::Status {
                    text: text.replace('\n', ", "),
                    tone,
                });
                self.agents.notice = Some(text);
            }
        }
        self.agents.list = Some(next);
    }
}

impl BarApp {
    pub(super) fn agents_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let p = self.palette;
        let open = self.state.pane == Some(BarPane::Agents);
        let running = self.state.agents.count(AgentState::Running);
        let tint = if self.state.agents.count(AgentState::Waiting) > 0 {
            p.warning_tint()
        } else if open || running > 0 {
            p.secondary_tint()
        } else {
            p.ghost_tint()
        };
        if button(
            ui,
            &format!("Agents ({running})"),
            tint,
            Lead::Pane(BarPane::Agents),
            true,
            ButtonSpec::TAB,
        )
        .on_hover_text("Coding agents running, waiting for you or recently finished")
        .clicked()
        {
            self.toggle_pane(ctx, BarPane::Agents);
            self.dispatch(BarAction::RefreshAgents);
        }
    }

    pub(super) fn agents_pane_ui(&mut self, ui: &mut egui::Ui) {
        let p = self.palette;
        let private = self.state.is_active();
        let agents = &self.state.agents;
        let mut refresh = false;
        let mut open = None;
        Frame::new()
            .fill(p.log_bg)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Agents").size(14.0).strong().color(p.text));
                    if private {
                        ui.label(
                            RichText::new("Titles are hidden while your screen is shared")
                                .size(12.0)
                                .color(p.muted),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        refresh = action_button(
                            ui,
                            &p,
                            "Refresh",
                            p.ghost_tint(),
                            true,
                            ButtonSpec::CHIP,
                        )
                        .clicked();
                    });
                });
                if let Some(error) = &agents.error {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("Couldn't refresh agents: {error}"))
                                .size(12.0)
                                .color(p.amber),
                        )
                        .wrap(),
                    );
                }
                let Some(list) = &agents.list else {
                    if agents.error.is_none() {
                        ui.spinner();
                    }
                    return;
                };
                if list.is_empty() {
                    ui.label(RichText::new("No recent agents").size(12.0).color(p.muted));
                }
                ScrollArea::vertical()
                    .id_salt("agents")
                    .max_height(220.0)
                    // The window grows to fit, so do not settle for the default 64 px.
                    .min_scrolled_height(220.0)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        for agent in list {
                            ui.horizontal(|ui| {
                                let color = match agent.state {
                                    AgentState::Waiting => p.amber,
                                    AgentState::Running => p.accent,
                                    AgentState::Failed => p.red_text,
                                    AgentState::Done => p.ok,
                                };
                                ui.allocate_ui_with_layout(
                                    Vec2::new(66.0, 20.0),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.set_min_width(66.0);
                                        ui.label(
                                            RichText::new(agent.state.label())
                                                .size(12.0)
                                                .color(color),
                                        );
                                    },
                                );
                                ui.label(
                                    RichText::new(&agent.project)
                                        .size(12.0)
                                        .strong()
                                        .color(p.text),
                                );
                                ui.label(RichText::new(&agent.agent).size(12.0).color(p.muted));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if let Some(link) = &agent.link
                                        && button(
                                            ui,
                                            "Open",
                                            p.ghost_tint(),
                                            Lead::None,
                                            true,
                                            ButtonSpec::GHOST,
                                        )
                                        .clicked()
                                    {
                                        open = Some(link.clone());
                                    }
                                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                        if !private {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&agent.title)
                                                        .size(12.0)
                                                        .color(p.text),
                                                )
                                                .truncate(),
                                            );
                                        }
                                    });
                                });
                            });
                        }
                    });
            });
        if refresh {
            self.dispatch(BarAction::RefreshAgents);
        }
        if let Some(link) = open
            && let Err(e) = auth::open_browser_url(&link)
        {
            self.state.apply_event(SessionEvent::Status {
                text: format!("Couldn't open the thread: {e:#}"),
                tone: Tone::Warning,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bar::planner::tests::{click, draw};
    use clap::Parser;

    fn agent(id: &str, state: AgentState) -> Agent {
        Agent {
            id: id.into(),
            project: "PlanMark".into(),
            title: format!("private {id}"),
            agent: "codex".into(),
            state,
            link: Some("https://app.t3.codes/threads/x".into()),
        }
    }

    #[test]
    fn alerts_name_the_project_but_never_the_title() {
        let mut state = BarState::new(Options::parse_from(["freefall", "--bar"]));
        // The first reading is the baseline.
        state.update_agents(Ok(vec![
            agent("a", AgentState::Running),
            agent("b", AgentState::Done),
        ]));
        assert_eq!(state.agents.take_notice(), None);
        state.update_agents(Err("offline".into()));
        assert_eq!(state.agents.count(AgentState::Running), 1);
        state.update_agents(Ok(vec![
            agent("a", AgentState::Done),
            agent("b", AgentState::Done),
        ]));
        let notice = state.agents.take_notice().unwrap();
        assert_eq!(notice, "PlanMark: codex · Finished");
        assert_eq!(state.status_line, notice);
        assert!(matches!(state.status_tone, Tone::Info));
        assert!(state.agents.error.is_none());
        state.update_agents(Ok(vec![agent("c", AgentState::Waiting)]));
        assert!(matches!(state.status_tone, Tone::Warning));
        assert!(state.logs.iter().all(|log| !log.text.contains("private")));
    }

    #[test]
    fn titles_are_hidden_while_the_screen_is_shared() -> Result<()> {
        let mut opts = Options::parse_from(["freefall", "--bar"]);
        opts.loaded_config.agents = Some(vec!["agents".into()]);
        let ctx = egui::Context::default();
        let logo = ctx.load_texture(
            "wordmark",
            load_wordmark(BarTheme::Dark)?,
            Default::default(),
        );
        let (tx, mut actions) = mpsc::unbounded_channel();
        let mut app = BarApp::new(
            opts,
            logo.clone(),
            logo.clone(),
            logo,
            tx,
            mpsc::unbounded_channel().1,
            Arc::default(),
            None,
            None,
            TrayHandle::disabled(),
        );
        configure_visuals(&ctx, &app.palette);
        app.state.expanded = true;
        app.state
            .update_agents(Ok(vec![agent("work", AgentState::Running)]));
        click(&mut app, &ctx, "Agents (1)");
        assert_eq!(app.state.pane, Some(BarPane::Agents));
        assert!(
            std::iter::from_fn(|| actions.try_recv().ok())
                .any(|action| matches!(action, BarAction::RefreshAgents))
        );
        let shows = |app: &mut BarApp, text: &str| {
            draw(app, &ctx, vec![]).shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text().contains(text))
            })
        };
        assert!(shows(&mut app, "private work"));
        for state in [ConnectionState::Connecting, ConnectionState::Connected] {
            app.state.apply_event(SessionEvent::State(state));
            assert!(!shows(&mut app, "private"));
            assert!(shows(&mut app, "PlanMark"));
        }
        Ok(())
    }
}
