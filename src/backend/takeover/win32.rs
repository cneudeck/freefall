//! Session-scoped, pass-through activity notifications. Do not read key codes,
//! scan codes, cursor coordinates or text. Never suppress a Windows event.
use std::{cell::OnceCell, io, ptr::null_mut, sync::mpsc, thread};

use anyhow::{Context, Result};
use windows_sys::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
    System::{
        LibraryLoader::GetModuleHandleW,
        Threading::{
            GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
        },
    },
    UI::{
        Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON},
        WindowsAndMessaging::{
            CallNextHookEx, GetMessageW, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLMHF_INJECTED,
            MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetTimer,
            SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_LBUTTONDOWN,
            WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP,
            WM_TIMER,
        },
    },
};

use super::{Arc, Duration, Instant, Takeover};

thread_local! {
    static ACTIVITY: OnceCell<(Arc<Takeover>, Duration)> = const { OnceCell::new() };
}

fn signal(down: u8, up: u8) {
    ACTIVITY.with(|slot| {
        if let Some((guard, grace)) = slot.get() {
            guard.activity(Instant::now(), *grace, down, up);
        }
    });
}

unsafe extern "system" fn keyboard(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: for HC_ACTION Windows supplies a KBDLLHOOKSTRUCT until we return.
    if code == 0 {
        key_activity(unsafe { (*(l as *const KBDLLHOOKSTRUCT)).flags });
    }
    unsafe { CallNextHookEx(null_mut(), code, w, l) }
}

unsafe extern "system" fn mouse(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: for HC_ACTION Windows supplies an MSLLHOOKSTRUCT until we return.
    if code == 0 {
        mouse_activity(w as u32, unsafe { (*(l as *const MSLLHOOKSTRUCT)).flags });
    }
    unsafe { CallNextHookEx(null_mut(), code, w, l) }
}

fn key_activity(flags: u32) {
    if flags & LLKHF_INJECTED == 0 {
        signal(0, 0);
    }
}

fn mouse_activity(message: u32, flags: u32) {
    if flags & LLMHF_INJECTED == 0 {
        let (down, up) = match message {
            WM_LBUTTONDOWN => (1, 0),
            WM_LBUTTONUP => (0, 1),
            WM_RBUTTONDOWN => (2, 0),
            WM_RBUTTONUP => (0, 2),
            WM_MBUTTONDOWN => (4, 0),
            WM_MBUTTONUP => (0, 4),
            _ => (0, 0),
        };
        signal(down, up);
    }
}

/// Windows hides a button release that lands on the secure desktop or an elevated
/// window. Without this check the pause would last until the next click.
#[derive(Default)]
struct LostRelease(u8);

impl LostRelease {
    fn check(&mut self, down: impl Fn() -> bool) {
        let holding = ACTIVITY.with(|slot| slot.get().is_some_and(|(guard, _)| guard.holding()));
        if !holding || down() {
            self.0 = 0;
            return;
        }
        // Hooks run before the button state changes, so one mismatch is not enough.
        self.0 += 1;
        if self.0 == 2 {
            self.0 = 0;
            signal(0, 7);
        }
    }
}

fn any_button_down() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON]
        .into_iter()
        .any(|key| unsafe { GetAsyncKeyState(key.into()) } < 0)
}

struct Hook(HHOOK);

impl Drop for Hook {
    fn drop(&mut self) {
        unsafe { UnhookWindowsHookEx(self.0) };
    }
}

pub(crate) struct Listener {
    thread_id: u32,
    worker: Option<thread::JoinHandle<()>>,
}

impl Listener {
    pub(crate) fn start(guard: Arc<Takeover>, grace: Duration) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("input-priority".into())
            .spawn(move || {
                ACTIVITY.with(|slot| {
                    let _ = slot.set((guard, grace));
                });
                // Low-level callbacks run on this thread. Create its message queue before
                // announcing readiness so a disconnect can post WM_QUIT immediately.
                unsafe {
                    // Windows holds back all desktop input while a callback waits to run.
                    SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
                    let mut msg = MSG::default();
                    PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
                    let module = GetModuleHandleW(std::ptr::null());
                    let mut hooks = Vec::new();
                    for (kind, callback) in [
                        (
                            WH_MOUSE_LL,
                            mouse as unsafe extern "system" fn(_, _, _) -> _,
                        ),
                        (WH_KEYBOARD_LL, keyboard),
                    ] {
                        let handle = SetWindowsHookExW(kind, Some(callback), module, 0);
                        if handle.is_null() {
                            let _ = tx.send(Err(io::Error::last_os_error()));
                            return;
                        }
                        hooks.push(Hook(handle));
                    }
                    if tx.send(Ok(GetCurrentThreadId())).is_ok() {
                        SetTimer(null_mut(), 0, 500, None);
                        let mut lost = LostRelease::default();
                        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                            if msg.message == WM_TIMER {
                                lost.check(any_button_down);
                            }
                        }
                    }
                }
            })?;
        let thread_id = rx.recv()?.context(
            "Starting Windows input priority (set windows_input_grace_ms = 0 to connect without it)",
        )?;
        Ok(Self {
            thread_id,
            worker: Some(worker),
        })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take()
            && (worker.is_finished()
                || unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) } != 0)
        {
            let _ = worker.join();
        }
    }
}

#[test]
fn only_physical_events_trigger_takeover() {
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_MOUSEMOVE;
    let guard = Arc::new(Takeover::default());
    ACTIVITY.with(|slot| assert!(slot.set((guard.clone(), Duration::from_secs(1))).is_ok()));
    let before = Instant::now();
    key_activity(LLKHF_INJECTED);
    mouse_activity(WM_LBUTTONDOWN, LLMHF_INJECTED);
    mouse_activity(WM_MOUSEMOVE, LLMHF_INJECTED);
    assert!(guard.permits(before));
    key_activity(0);
    assert!(!guard.permits(before));
    let later = before + Duration::from_secs(60);
    assert!(guard.permits(later));
    mouse_activity(WM_LBUTTONDOWN, 0);
    mouse_activity(WM_LBUTTONUP, LLMHF_INJECTED);
    assert!(!guard.permits(later));
    mouse_activity(WM_LBUTTONUP, 0);
    assert!(guard.permits(later));
}

#[test]
fn a_hidden_button_release_ends_the_hold_after_two_checks() {
    let guard = Arc::new(Takeover::default());
    ACTIVITY.with(|slot| assert!(slot.set((guard.clone(), Duration::ZERO)).is_ok()));
    let mut lost = LostRelease::default();
    mouse_activity(WM_LBUTTONDOWN, 0);
    lost.check(|| false);
    lost.check(|| true);
    lost.check(|| false);
    assert!(guard.holding());
    lost.check(|| false);
    assert!(!guard.holding());
}

#[test]
fn listener_starts_and_stops_repeatedly() -> Result<()> {
    for _ in 0..3 {
        drop(Listener::start(Arc::default(), Duration::from_secs(1))?);
    }
    Ok(())
}
