//! Local previews exist only while the disconnected Context pane is open.
use super::*;
use crate::task_memory::Listing;
use uuid::Uuid;

pub(super) type Job = (Uuid, tokio::task::JoinHandle<Result<Listing>>);

pub(super) async fn completed(job: &mut Option<Job>) -> BarEvent {
    let Some((id, task)) = job else {
        return std::future::pending().await;
    };
    BarEvent::Memory(*id, task.await.ok().and_then(Result::ok))
}

#[derive(Default)]
struct Filter {
    needle: String,
    scanned: usize,
    matches: Vec<usize>,
}

impl Filter {
    fn new(query: &str) -> Self {
        Self {
            needle: query.trim().to_lowercase(),
            ..Self::default()
        }
    }

    // Keep even a large archive responsive without launching work for stale queries.
    fn advance(&mut self, list: &Listing, budget: Duration) -> bool {
        if self.needle.is_empty() {
            return true;
        }
        let start = Instant::now();
        while self.scanned < list.rows.len() {
            let end = (self.scanned + 64).min(list.rows.len());
            self.matches.extend(
                (self.scanned..end)
                    .filter(|&i| list.rows[i].1.to_lowercase().contains(&self.needle)),
            );
            self.scanned = end;
            if start.elapsed() >= budget {
                break;
            }
        }
        self.scanned == list.rows.len()
    }
}

#[derive(Default)]
pub(super) struct Browser {
    view: Option<Uuid>,
    filter: Filter,
    pending: Option<Uuid>,
    deleting: bool,
    listing: Option<Listing>,
    query: String,
    confirm: Option<usize>,
}

impl std::fmt::Debug for Browser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Browser")
            .field("busy", &self.busy())
            .finish_non_exhaustive()
    }
}

impl Browser {
    pub(super) fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn close(&mut self) {
        // A confirmed write can still be running after its previews are gone.
        *self = Self {
            pending: self.pending,
            deleting: self.deleting,
            ..Self::default()
        };
    }

    fn request(&mut self, delete: Option<crate::task_memory::Deletion>) -> BarAction {
        let id = Uuid::new_v4();
        self.pending = Some(id);
        self.deleting = delete.is_some();
        self.listing = None;
        self.confirm = None;
        self.view = Some(id);
        self.filter = Filter::new(&self.query);
        BarAction::BrowseMemory(id, delete)
    }
}

impl BarState {
    pub(super) fn finish_history(&mut self, id: Uuid, listing: Option<Listing>) {
        if self.history.pending != Some(id) {
            return;
        }
        self.history.pending = None;
        if self.history.deleting && listing.is_none() {
            self.apply_event(SessionEvent::Status {
                text: "Couldn't confirm local deletion. Reload history to check.".into(),
                tone: Tone::Warning,
            });
        }
        self.history.deleting = false;
        if self.history.view == Some(id) {
            self.history.listing = listing;
        }
    }
}

impl BarApp {
    pub(super) fn history_ui(&mut self, ui: &mut egui::Ui) -> bool {
        let browser = &mut self.state.history;
        let open = browser.view.is_some();
        let mut refresh = false;
        let mut remove = None;
        let mut close = false;
        ui.horizontal_wrapped(|ui| {
            if !open {
                refresh = ui
                    .add_enabled(!browser.busy(), egui::Button::new("Local history"))
                    .on_hover_text("Show saved task previews. This may refresh your login.")
                    .clicked();
                return;
            }
            close = ui.button("Back to notes").clicked();
            ui.label(if self.state.base_opts.mode == Mode::Sandbox {
                "Sandbox"
            } else {
                "Desktop"
            });
            ui.label(self.state.base_opts.accounts.label());
            if browser.pending.is_some() {
                ui.spinner();
            } else {
                refresh = ui.button("Reload").clicked();
            }
        });
        if close {
            browser.close();
            return true;
        }
        if open && !browser.busy() && browser.listing.is_none() {
            ui.label("History unavailable or changed. Check your login and close other sessions before reloading.");
        }
        if let Some(list) = &browser.listing {
            if ui
                .add(
                    TextEdit::singleline(&mut browser.query)
                        .id_salt(("history_query", browser.view))
                        .hint_text("Search previews")
                        .char_limit(128),
                )
                .changed()
            {
                browser.confirm = None;
                browser.filter = Filter::new(&browser.query);
            }
            if list.pending {
                ui.label("Read-only while a task is active or queued.");
            } else {
                ui.label("Deleting a local task also removes linked files and items. Unlinked items and server data remain.");
            }
            let filter = &mut browser.filter;
            let done = filter.advance(list, Duration::from_millis(1));
            let all = filter.needle.is_empty();
            let count = if all {
                list.rows.len()
            } else {
                filter.matches.len()
            };
            if !done {
                ui.spinner();
                ui.ctx().request_repaint();
            } else if count == 0 {
                ui.label(if all {
                    "No local history"
                } else {
                    "No matching previews"
                });
            }
            ScrollArea::vertical()
                .id_salt(("archive", browser.view))
                .max_height(164.)
                .show_rows(ui, 26., count, |ui, range| {
                    for pos in range {
                        let index = if all { pos } else { filter.matches[pos] };
                        let (kind, text) = &list.rows[index];
                        ui.push_id(index, |ui| {
                            ui.horizontal(|ui| {
                                ui.set_height(26.);
                                ui.label(*kind);
                                ui.monospace((index + 1).to_string());
                                if !list.pending {
                                    if browser.confirm == Some(index) {
                                        if ui.button("Cancel").clicked() {
                                            browser.confirm = None;
                                        }
                                        if ui.button("Delete locally").clicked() {
                                            remove = Some(list.deletion(index));
                                        }
                                    } else if ui.button("Delete…").clicked() {
                                        browser.confirm = Some(index);
                                    }
                                }
                                ui.add(egui::Label::new(text.as_str()).truncate())
                                    .on_hover_text(text);
                            })
                        });
                    }
                });
        }
        if refresh || remove.is_some() {
            let action = browser.request(remove);
            self.dispatch(action);
        }
        open
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn listing() -> Listing {
        Listing {
            fingerprint: [1; 32],
            pending: false,
            rows: vec![("Task", "private title".into())],
        }
    }

    #[test]
    fn closing_during_delete_blocks_connect_and_discards_late_previews() {
        let mut state = BarState::new(Options::parse_from(["freefall", "--bar"]));
        state.prompt_draft = "next session".into();
        let BarAction::BrowseMemory(id, _) = state.history.request(Some(listing().deletion(0)))
        else {
            panic!()
        };
        state.handle_tray_command(TrayCommand::HideBar);
        assert!(state.connect_action().is_none());
        assert_eq!(state.prompt_draft, "next session");
        state.apply_bar_event(BarEvent::Memory(id, Some(listing())));
        assert!(state.history.listing.is_none());
        assert!(state.connect_action().is_some());
    }

    #[tokio::test]
    async fn failed_delete_after_close_warns_and_releases_connect() {
        let mut state = BarState::new(Options::parse_from(["freefall", "--bar"]));
        let BarAction::BrowseMemory(id, _) = state.history.request(Some(listing().deletion(0)))
        else {
            panic!()
        };
        state.history.close();
        let mut job = Some((
            id,
            tokio::spawn(async { anyhow::bail!("private failure details") }),
        ));
        state.apply_bar_event(completed(&mut job).await);
        assert!(matches!(state.status_tone, Tone::Warning));
        assert!(!state.status_line.contains("private"));
        assert!(state.connect_action().is_some());
    }

    #[test]
    fn account_change_clears_query_and_ignores_late_replies() {
        let mut state = BarState::new(Options::parse_from(["freefall", "--bar"]));
        state.history.query = "private search".into();
        let BarAction::BrowseMemory(id, _) = state.history.request(None) else {
            panic!()
        };
        state.apply_bar_event(BarEvent::AccountsChanged(Ok(auth::Accounts::default())));
        state.apply_bar_event(BarEvent::Memory(id, Some(listing())));
        assert!(state.history.query.is_empty());
        assert!(state.history.view.is_none());
        assert!(state.history.listing.is_none());
        assert!(!state.history.busy());
    }

    #[test]
    fn incremental_search_keeps_original_indices_and_does_not_rescan() {
        let mut list = listing();
        list.rows.resize(10_000, ("Item", "unrelated".into()));
        list.rows[9_999].1 = "Ελλάδα café".into();
        let mut filter = Filter::new("  CAFÉ  ");
        assert!(!filter.advance(&list, Duration::ZERO));
        assert!(filter.matches.is_empty());
        assert!(filter.advance(&list, Duration::MAX));
        assert_eq!(filter.matches, [9_999]);
        assert!(filter.advance(&list, Duration::ZERO));
        assert_eq!(filter.matches, [9_999]);
    }
}
