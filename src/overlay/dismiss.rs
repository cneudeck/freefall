//! Only the non-activating popup takes clicks. The ink window stays transparent.
use crate::ink::dismiss::Target;
use std::time::{Duration, Instant};

const DWELL: Duration = Duration::from_millis(320);

#[derive(Default)]
struct Hover {
    point: Option<(i32, i32)>,
    since: Option<Instant>,
    shown: Option<Target>,
    pressed: bool,
}

impl Hover {
    fn clear(&mut self) {
        *self = Self::default();
    }

    // Sample once per rest, including misses. Replaying labels on every
    // pointer movement can otherwise block the window's message pump.
    fn ready(&mut self, point: (i32, i32), now: Instant) -> bool {
        if self.point != Some(point) {
            self.point = Some(point);
            self.since = Some(now);
        }
        if self.since.is_some_and(|t| now.duration_since(t) >= DWELL) {
            self.since = None;
            return true;
        }
        false
    }

    fn click(&mut self, down: bool) -> Option<Target> {
        let was_pressed = self.pressed;
        self.pressed = down && self.shown.is_some();
        if was_pressed && !down {
            return self.shown;
        }
        None
    }
}

fn local_point(cursor: (i32, i32), origin: (i32, i32), size: (u32, u32)) -> Option<(i32, i32)> {
    let x = cursor.0.checked_sub(origin.0)?;
    let y = cursor.1.checked_sub(origin.1)?;
    ((0..size.0 as i32).contains(&x) && (0..size.1 as i32).contains(&y)).then_some((x, y))
}

fn placement((x, y): (i32, i32), size: (u32, u32), dpi: u32) -> Option<(i32, i32, i32)> {
    let (width, height) = (size.0 as i32, size.1 as i32);
    let side = (24 * dpi.max(96) / 96) as i32;
    if height < side {
        return None;
    }
    // Never cover the hover point or spill onto a neighbouring display.
    let left = if x + 4 + side <= width {
        x + 4
    } else if x >= 4 + side {
        x - 4 - side
    } else {
        return None;
    };
    Some((left, (y - side / 2).clamp(0, height - side), side))
}

#[cfg(windows)]
use crate::{
    ink::{Ink, View},
    overlay::win_surface::LayeredSurface,
};
#[cfg(windows)]
use std::ptr;
#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    UI::{
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON},
        WindowsAndMessaging::{
            CreateWindowExW, GetCursorPos, GetWindowRect, HWND_TOPMOST, MSG, SW_HIDE,
            SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowPos, ShowWindow, WM_LBUTTONDBLCLK,
            WM_LBUTTONDOWN, WM_LBUTTONUP, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
            WS_POPUP,
        },
    },
};

#[cfg(windows)]
pub(super) struct CloseButton {
    owner: HWND,
    hwnd: HWND,
    hover: Hover,
}

#[cfg(windows)]
fn cursor_position() -> Option<(i32, i32)> {
    let mut cursor = POINT::default();
    if unsafe { GetCursorPos(&mut cursor) } == 0 {
        return None;
    }
    Some((cursor.x, cursor.y))
}

#[cfg(windows)]
fn dragging() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON]
        .into_iter()
        .any(|key| unsafe { GetAsyncKeyState(i32::from(key)) < 0 })
}

#[cfg(windows)]
impl CloseButton {
    pub(super) fn new(owner: HWND) -> Self {
        // Owned popups are destroyed with their owner.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                windows_sys::w!("BUTTON"),
                windows_sys::w!("×"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                owner,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            eprintln!(
                "[OVERLAY] Close button unavailable: {}",
                std::io::Error::last_os_error()
            );
        }
        Self {
            owner,
            hwnd,
            hover: Hover::default(),
        }
    }

    pub(super) fn clear(&mut self) {
        if self.hover.shown.is_some() {
            unsafe {
                ShowWindow(self.hwnd, SW_HIDE);
            }
        }
        self.hover.clear();
    }

    pub(super) fn handles(&self, message: &MSG) -> bool {
        !self.hwnd.is_null()
            && message.hwnd == self.hwnd
            && matches!(
                message.message,
                WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK
            )
    }

    pub(super) fn click(&mut self, message: &MSG) -> Option<Target> {
        self.hover.click(message.message != WM_LBUTTONUP)
    }

    pub(super) fn poll(
        &mut self,
        ink: &Ink,
        surface: &LayeredSurface,
        view: Option<View>,
        offset: (i32, i32),
        size: (u32, u32),
    ) {
        let Some(cursor) = cursor_position() else {
            self.clear();
            return;
        };
        let Some(point) = local_point(cursor, offset, size) else {
            self.clear();
            return;
        };
        let held = dragging();
        if self.hover.shown.is_some() {
            let mut r = RECT::default();
            if unsafe { GetWindowRect(self.hwnd, &mut r) } != 0
                && (r.left - 8..r.right + 8).contains(&cursor.0)
                && (r.top - 8..r.bottom + 8).contains(&cursor.1)
                && (self.hover.pressed || !held)
            {
                if !held {
                    self.hover.pressed = false;
                }
                return;
            }
            self.clear();
        }
        if held {
            self.clear();
            return;
        }
        if self.hwnd.is_null() || !self.hover.ready(point, Instant::now()) {
            return;
        }
        let dpi = unsafe { GetDpiForWindow(self.owner) };
        let Some((x, y, side)) = placement(point, size, dpi) else {
            return;
        };
        let Some(target) = surface.hit(ink, point, view) else {
            return;
        };
        if cursor_position() != Some(cursor) || dragging() {
            self.clear();
            return;
        }
        if unsafe {
            SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                offset.0 + x,
                offset.1 + y,
                side,
                side,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        } != 0
        {
            self.hover.shown = Some(target);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_test_only_once_after_pointer_stops() {
        let mut hover = Hover::default();
        let start = Instant::now();
        assert!(!hover.ready((1, 1), start));
        assert!(!hover.ready((1, 2), start + DWELL));
        assert!(hover.ready((1, 2), start + DWELL * 2));
        assert!(!hover.ready((1, 2), start + DWELL * 3));
    }

    #[test]
    fn stale_release_cannot_dismiss_a_replacement() {
        let mut hover = Hover {
            shown: Some(Target::Item(0)),
            ..Default::default()
        };
        assert_eq!(hover.click(true), None);
        hover.clear();
        hover.shown = Some(Target::Item(0));
        assert_eq!(hover.click(false), None);
        assert_eq!(hover.click(true), None);
        assert_eq!(hover.click(false), Some(Target::Item(0)));
        assert_eq!(hover.click(false), None);
    }

    #[test]
    fn button_fits_on_scaled_output_without_covering_hover_point() {
        assert_eq!(placement((0, 0), (800, 600), 192), Some((4, 0, 48)));
        assert_eq!(placement((799, 599), (800, 600), 144), Some((759, 564, 36)));
        assert_eq!(placement((15, 15), (30, 30), 96), None);
    }

    #[test]
    fn hover_ends_at_monitor_boundary_on_negative_desktop() {
        let origin = (-1920, -200);
        let size = (1920, 1080);
        assert_eq!(local_point((-1, 0), origin, size), Some((1919, 200)));
        assert_eq!(local_point((0, 0), origin, size), None);
        assert_eq!(local_point((-1921, 0), origin, size), None);
        assert_eq!(local_point((-50, 880), origin, size), None);
    }
}
