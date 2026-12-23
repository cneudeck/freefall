//! Optional global shortcuts for the Windows control bar.
//! RegisterHotKey sends only the requested chords to the event loop.
use super::*;

const SHOW: i32 = 0x4610;
const STOP: i32 = 0x4611;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Chord {
    modifiers: u32,
    key: u8,
}

impl Chord {
    fn parse(label: &str) -> Option<Self> {
        // Win32 MOD_CONTROL (2) combined with MOD_ALT (1) or MOD_SHIFT (4).
        let (prefix, key) = label.rsplit_once('+')?;
        let modifiers = match prefix {
            "Ctrl+Alt" => 3,
            "Ctrl+Shift" => 6,
            _ => return None,
        };
        let [key] = *key.as_bytes() else { return None };
        (key.is_ascii_uppercase() || key.is_ascii_digit()).then_some(Self { modifiers, key })
    }

    fn matches(self, param: isize) -> bool {
        param == ((isize::from(self.key) << 16) | self.modifiers as isize)
    }
}

pub(super) enum Shortcut {
    Show,
    Stop,
}

#[derive(Default, Debug)]
pub(super) struct Bindings {
    registered: [Option<Chord>; 2],
    errors: [Option<&'static str>; 2],
}

impl Bindings {
    fn refresh(
        &mut self,
        cfg: &ConfigFile,
        mut bind: impl FnMut(i32, Option<Chord>) -> bool,
    ) -> bool {
        let labels = [
            cfg.windows_show_hotkey.as_deref(),
            cfg.windows_stop_hotkey.as_deref(),
        ];
        let mut wanted = labels.map(|label| label.and_then(Chord::parse));
        self.errors = [None; 2];
        for i in 0..2 {
            if labels[i].is_some() && wanted[i].is_none() {
                self.errors[i] = Some("Invalid shortcut");
            }
        }
        // Reserve duplicates for Stop even if Windows refuses the registration.
        if wanted[0].is_some() && wanted[0] == wanted[1] {
            wanted[0] = None;
            self.errors[0] = Some("Used by Stop");
        }

        // Release changed chords first so the two actions can swap keys.
        let ids = [SHOW, STOP];
        for (i, id) in ids.into_iter().enumerate() {
            if self.registered[i].is_some() && self.registered[i] != wanted[i] {
                if bind(id, None) {
                    self.registered[i] = None;
                } else {
                    // Keep ownership for cleanup, but never route the stale chord.
                    self.errors[i] = Some("Could not release shortcut");
                }
            }
        }
        for i in [1, 0] {
            if let Some(chord) = wanted[i]
                && self.registered[i].is_none()
            {
                if bind(ids[i], Some(chord)) {
                    self.registered[i] = Some(chord);
                } else {
                    self.errors[i] = Some("Unavailable");
                }
            }
        }
        self.errors.iter().any(Option::is_some)
    }

    pub(super) fn action(&self, id: i32, param: isize) -> Option<Shortcut> {
        let (i, action) = match id {
            SHOW => (0, Shortcut::Show),
            STOP => (1, Shortcut::Stop),
            _ => return None,
        };
        (self.errors[i].is_none() && self.registered[i]?.matches(param)).then_some(action)
    }

    pub(super) fn editor(&self, ui: &mut egui::Ui, p: &Palette, s: &mut SettingsEditor) -> bool {
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            row_label(ui, p, "Global shortcuts");
            for (index, label) in ["Show bar", "Stop"].into_iter().enumerate() {
                ui.label(label);
                let (slot, other) = if index == 0 {
                    (&mut s.windows_show_hotkey, &s.windows_stop_hotkey)
                } else {
                    (&mut s.windows_stop_hotkey, &s.windows_show_hotkey)
                };
                egui::ComboBox::from_id_salt(("windows_hotkey", index))
                    .selected_text(slot.as_deref().unwrap_or("Off"))
                    .width(136.0)
                    .truncate()
                    .show_ui(ui, |ui| {
                        changed |= ui.selectable_value(slot, None, "Off").clicked();
                        for prefix in ["Ctrl+Alt", "Ctrl+Shift"] {
                            for key in ('A'..='Z').chain('0'..='9') {
                                let name = format!("{prefix}+{key}");
                                if other.as_ref() != Some(&name) {
                                    changed |= ui
                                        .selectable_value(slot, Some(name.clone()), name)
                                        .clicked();
                                }
                            }
                        }
                    });
                if let Some(error) = self.errors[index] {
                    ui.label(RichText::new(error).color(p.amber))
                        .on_hover_text("Choose another combination or use Reload to retry.");
                }
            }
        });
        changed
    }
}

#[cfg(windows)]
impl Bindings {
    pub(super) fn sync(&mut self, cfg: &ConfigFile) -> bool {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
        };
        // SAFETY: A null HWND ties registration and delivery to this winit thread.
        // The bar applies settings and drops its bindings on that same thread.
        self.refresh(cfg, |id, chord| unsafe {
            match chord {
                Some(c) => {
                    RegisterHotKey(
                        std::ptr::null_mut(),
                        id,
                        c.modifiers | MOD_NOREPEAT,
                        u32::from(c.key),
                    ) != 0
                }
                None => UnregisterHotKey(std::ptr::null_mut(), id) != 0,
            }
        })
    }
}

#[cfg(windows)]
impl Drop for Bindings {
    fn drop(&mut self) {
        self.sync(&ConfigFile::default());
    }
}

#[cfg(windows)]
pub(super) fn on_message(
    sender: mpsc::UnboundedSender<BarEvent>,
    repaint: Arc<Mutex<Option<egui::Context>>>,
) -> eframe::EventLoopBuilderHook {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, WM_HOTKEY};
    use winit::platform::windows::EventLoopBuilderExtWindows;
    Box::new(move |builder| {
        builder.with_msg_hook(move |ptr| {
            // SAFETY: winit supplies a valid MSG for the duration of this callback.
            let msg = unsafe { &*ptr.cast::<MSG>() };
            if !msg.hwnd.is_null() || msg.message != WM_HOTKEY {
                return false;
            }
            let Ok(id @ (SHOW | STOP)) = i32::try_from(msg.wParam) else {
                return false;
            };
            emit(&sender, &repaint, BarEvent::Hotkey(id, msg.lParam));
            true
        });
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn message(key: u8) -> isize {
        (isize::from(key) << 16) | 3
    }

    fn example() -> ConfigFile {
        ConfigFile {
            windows_show_hotkey: Some("Ctrl+Alt+F".into()),
            windows_stop_hotkey: Some("Ctrl+Alt+S".into()),
            ..Default::default()
        }
    }

    #[test]
    fn shortcuts_are_opt_in_and_ignore_stale_messages() -> Result<()> {
        let mut bindings = Bindings::default();
        let mut calls = vec![];
        let mut bind = |id, chord| {
            calls.push((id, chord));
            true
        };
        assert!(!bindings.refresh(&ConfigFile::default(), &mut bind));
        assert!(!bindings.refresh(&example(), &mut bind));
        assert!(!bindings.refresh(&example(), &mut bind));
        assert!(bindings.action(STOP, message(b'S')).is_some());
        assert!(bindings.action(STOP, message(b'F')).is_none());
        assert!(bindings.action(STOP, message(b'S') ^ 1).is_none());
        assert!(bindings.action(999, message(b'S')).is_none());
        assert!(!bindings.refresh(&ConfigFile::default(), &mut bind));
        assert_eq!(calls.len(), 4);
        assert_eq!(&calls[2..], [(SHOW, None), (STOP, None)]);
        assert!(bindings.action(STOP, message(b'S')).is_none());
        let opts = Options::parse_from(["freefall", "--bar"]);
        let mut settings = SettingsEditor::from_options(&opts);
        settings.load_from_config(&example(), None);
        let saved = settings.to_config_file()?;
        assert_eq!(saved.windows_show_hotkey, example().windows_show_hotkey);
        assert_eq!(saved.windows_stop_hotkey, example().windows_stop_hotkey);
        Ok(())
    }

    #[test]
    fn reload_retries_only_the_conflicted_shortcut() {
        let mut bindings = Bindings::default();
        assert!(bindings.refresh(&example(), |id, _| id != STOP));
        assert!(bindings.action(STOP, message(b'S')).is_none());
        assert!(!bindings.refresh(&example(), |id, chord| {
            assert_eq!((id, chord), (STOP, Chord::parse("Ctrl+Alt+S")));
            true
        }));
        assert!(bindings.action(STOP, message(b'S')).is_some());
        bindings.refresh(&ConfigFile::default(), |_, _| true);
    }

    #[test]
    fn changing_show_keeps_stop_registered_and_swaps_release_both_first() {
        let mut cfg = example();
        let mut bindings = Bindings::default();
        bindings.refresh(&cfg, |_, _| true);
        cfg.windows_show_hotkey = Some("Ctrl+Alt+A".into());
        assert!(!bindings.refresh(&cfg, |id, _| {
            assert_eq!(id, SHOW);
            true
        }));
        assert!(bindings.action(SHOW, message(b'F')).is_none());
        assert!(bindings.action(SHOW, message(b'A')).is_some());

        std::mem::swap(&mut cfg.windows_show_hotkey, &mut cfg.windows_stop_hotkey);
        let mut released = vec![];
        assert!(!bindings.refresh(&cfg, |id, chord| {
            if chord.is_none() {
                released.push(id);
            } else {
                assert!(released.contains(&SHOW) && released.contains(&STOP));
            }
            true
        }));
        assert!(bindings.action(STOP, message(b'S')).is_none());
        assert!(bindings.action(STOP, message(b'A')).is_some());
        assert!(bindings.action(SHOW, message(b'S')).is_some());
        bindings.refresh(&ConfigFile::default(), |_, _| true);
    }

    #[test]
    fn failed_release_disables_dispatch_and_prevents_id_reuse_until_cleanup() {
        let mut cfg = example();
        let mut bindings = Bindings::default();
        bindings.refresh(&cfg, |_, _| true);
        cfg.windows_stop_hotkey = Some("Ctrl+Alt+X".into());
        assert!(bindings.refresh(&cfg, |id, chord| {
            assert_eq!((id, chord), (STOP, None));
            false
        }));
        assert!(bindings.action(STOP, message(b'S')).is_none());
        assert!(bindings.action(STOP, message(b'X')).is_none());
        assert!(bindings.action(SHOW, message(b'F')).is_some());
        let mut released = vec![];
        assert!(!bindings.refresh(&ConfigFile::default(), |id, chord| {
            assert!(chord.is_none());
            released.push(id);
            true
        }));
        assert_eq!(released, [SHOW, STOP]);
    }

    #[test]
    fn duplicate_never_falls_back_to_show_even_if_stop_is_unavailable() {
        let mut cfg = example();
        cfg.windows_show_hotkey = cfg.windows_stop_hotkey.clone();
        let mut bindings = Bindings::default();
        assert!(bindings.refresh(&cfg, |id, _| {
            assert_eq!(id, STOP);
            false
        }));
        assert!(bindings.action(SHOW, message(b'S')).is_none());
        assert!(bindings.refresh(&cfg, |_, _| true));
        assert_eq!(bindings.errors, [Some("Used by Stop"), None]);
        assert!(bindings.action(STOP, message(b'S')).is_some());
        bindings.refresh(&ConfigFile::default(), |_, _| true);
    }

    #[test]
    fn only_exact_supported_chords_register() {
        let mut cfg = example();
        cfg.windows_stop_hotkey = Some("Ctrl+Shift+0".into());
        let mut bindings = Bindings::default();
        for invalid in [
            "",
            "S",
            "Ctrl+Alt+ß",
            "Ctrl+Alt+SS",
            "Ctrl+Alt+!",
            "Ctrl+Alt+s",
            "Ctrl+Alt+S ",
            "Alt+Ctrl+S",
            "Ctrl+Alt+Shift+S",
            "Ctrl++S",
        ] {
            cfg.windows_show_hotkey = Some(invalid.into());
            assert!(bindings.refresh(&cfg, |id, _| {
                assert_eq!(id, STOP);
                true
            }));
            assert_eq!(bindings.errors, [Some("Invalid shortcut"), None]);
            assert!(
                bindings
                    .action(STOP, (isize::from(b'0') << 16) | 6)
                    .is_some()
            );
            assert!(bindings.action(STOP, message(b'0')).is_none());
        }
        bindings.refresh(&ConfigFile::default(), |_, _| true);
    }

    #[test]
    fn show_never_connects_and_repeated_stop_never_reconnects() {
        let mut state = BarState::new(Options::parse_from(["freefall", "--bar"]));
        state.shortcuts.refresh(&example(), |_, _| true);
        state.bar_visible = false;
        let show = state
            .apply_bar_event(BarEvent::Hotkey(SHOW, message(b'F')))
            .unwrap();
        assert!(show.focus && state.bar_visible && show.action.is_none());
        assert_eq!(show.visibility, Some(true));
        state.bar_visible = false;
        for phase in [
            ConnectionState::Connecting,
            ConnectionState::Connected,
            ConnectionState::Demo,
            ConnectionState::Disconnected,
        ] {
            state.connection = phase;
            let effect = state
                .apply_bar_event(BarEvent::Hotkey(STOP, message(b'S')))
                .unwrap();
            assert_eq!(effect.action, Some(BarAction::EmergencyStop));
            assert!(!effect.focus && effect.visibility.is_none() && !state.bar_visible);
            assert_eq!(state.connection, ConnectionState::Disconnected);
        }
        state.shortcuts.refresh(&ConfigFile::default(), |_, _| true);
    }
}
