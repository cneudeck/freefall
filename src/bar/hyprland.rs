//! Wayland toplevels cannot request a global position or workspace pin.
//! Change only our mapped window. No persistent compositor rules or focus changes.
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use tokio::{runtime::Handle, sync::watch, time::sleep};

use crate::process::run;

use super::BAR_APP_ID as APP_ID;

#[derive(Deserialize)]
struct Client {
    address: String,
    class: String,
    pid: i64,
    mapped: bool,
    floating: bool,
    pinned: bool,
    monitor: i64,
    at: [i32; 2],
    size: [i32; 2],
}

impl Client {
    fn is_bar(&self, pid: u32) -> bool {
        self.mapped
            && self.pid == i64::from(pid)
            && self.class == APP_ID
            && self
                .address
                .strip_prefix("0x")
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()))
    }
}

#[derive(Deserialize)]
struct Monitor {
    id: i64,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    scale: f32,
    transform: u8,
    reserved: [i32; 4],
}

impl Monitor {
    fn position(&self, bar: &Client, previous: Option<([i32; 2], [i32; 2])>) -> [i32; 2] {
        let [left, top, right, bottom] = self.reserved;
        let (w, h) = if self.transform % 2 == 1 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        };
        let width = (w as f32 / self.scale).round() as i32 - left - right;
        let height = (h as f32 / self.scale).round() as i32 - top - bottom;
        let origin = [self.x + left, self.y + top];
        let free_x = (width - bar.size[0]).max(0);
        let free_y = (height - bar.size[1]).max(0);
        // A resize normally leaves the top left fixed. Keep the horizontal
        // centre instead, and use the new position if the user dragged it.
        let [x, y] = match previous {
            None => [origin[0] + free_x / 2, origin[1] + 10],
            Some((at, size)) if bar.at == at || bar.size != size => {
                [bar.at[0] + (size[0] - bar.size[0]) / 2, bar.at[1]]
            }
            Some(_) => bar.at,
        };
        [
            x.clamp(origin[0], origin[0] + free_x),
            y.clamp(origin[1], origin[1] + free_y),
        ]
    }
}

async fn dispatch(
    target: &str,
    method: &str,
    params: &str,
    legacy: &str,
    args: &str,
) -> Result<()> {
    let expr = format!("hl.dsp.window.{method}({{window='{target}',{params}}})");
    let reply = run("hyprctl", &["dispatch", &expr]).await?;
    if reply.eq_ignore_ascii_case("ok") {
        return Ok(());
    }
    // Hyprlang and older versions use legacy dispatchers.
    let out = run("hyprctl", &["dispatch", legacy, args]).await?;
    if !out.is_empty() && !out.eq_ignore_ascii_case("ok") {
        bail!("Hyprland {method} failed: {reply} / {out}");
    }
    Ok(())
}

async fn mapped_bar() -> Result<Client> {
    // A new Wayland surface has no client entry until the first frame commits.
    for delay in [0, 40, 80, 160, 320, 640, 1000] {
        sleep(Duration::from_millis(delay)).await;
        let clients: Vec<Client> =
            serde_json::from_str(&run("hyprctl", &["-j", "clients"]).await?)?;
        if let Some(client) = clients.into_iter().find(|c| c.is_bar(std::process::id())) {
            return Ok(client);
        }
    }
    bail!("No mapped Freefall bar")
}

#[derive(Default)]
struct Placement {
    last: Option<([i32; 2], [i32; 2])>,
    address: String,
}

impl Placement {
    async fn apply(&mut self) -> Result<()> {
        let bar = mapped_bar().await?;
        let target = format!("address:{}", bar.address);
        if !bar.floating {
            dispatch(&target, "float", "action='set'", "setfloating", &target).await?;
        }
        if !bar.pinned {
            dispatch(&target, "pin", "action='set'", "pin", &target).await?;
        }
        if self.address != bar.address {
            self.last = None;
            // Suppress the rectangular frame around the transparent corners.
            let commands = ["decorate 0", "border_size 0", "no_shadow 1", "no_blur 1"]
                .map(|property| format!("setprop {target} {property}"))
                .join(" ; ");
            let _ = run("hyprctl", &["--batch", &commands]).await;
            self.address = bar.address.clone();
        }
        let monitors: Vec<Monitor> =
            serde_json::from_str(&run("hyprctl", &["-j", "monitors"]).await?)?;
        let monitor = monitors
            .iter()
            .find(|m| m.id == bar.monitor && m.scale > 0.0)
            .context("Bar monitor unavailable")?;
        let [x, y] = monitor.position(&bar, self.last);
        if [x, y] != bar.at {
            dispatch(
                &target,
                "move",
                &format!("x={x},y={y},relative=false"),
                "movewindowpixel",
                &format!("exact {x} {y},{target}"),
            )
            .await?;
        }
        self.last = Some(([x, y], bar.size));
        Ok(())
    }
}

/// One serialized worker. Coalesce resize bursts and sleep while idle, including
/// while a live microphone causes repaints. Dropping the bar ends the worker.
pub(super) fn start(runtime: &Handle) -> watch::Sender<()> {
    let (tx, mut rx) = watch::channel(());
    runtime.spawn(async move {
        let mut placement = Placement::default();
        while rx.changed().await.is_ok() {
            sleep(Duration::from_millis(45)).await;
            rx.borrow_and_update();
            if let Err(err) = placement.apply().await {
                eprintln!("[BAR] Could not place the Hyprland bar: {err:#}");
            }
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar() -> Client {
        Client {
            address: "0xabc123".into(),
            class: APP_ID.into(),
            pid: 42,
            mapped: true,
            floating: true,
            pinned: false,
            monitor: 0,
            at: [0, 0],
            size: [320, 60],
        }
    }

    #[test]
    fn targets_only_our_mapped_bar() {
        let mut c = bar();
        assert!(c.is_bar(42));
        assert!(!c.is_bar(43));
        c.mapped = false;
        assert!(!c.is_bar(42));
        c.mapped = true;
        c.class = "overlay".into();
        assert!(!c.is_bar(42));
        c.class = APP_ID.into();
        c.address = "0x0; junk".into();
        assert!(!c.is_bar(42));
    }

    #[test]
    fn top_center_respects_scale_rotation_panels_and_drag() {
        let m = Monitor {
            id: 0,
            x: -1280,
            y: 20,
            width: 1080,
            height: 1920,
            scale: 1.5,
            transform: 1,
            reserved: [20, 30, 0, 10],
        };
        let mut c = bar();
        c.at = m.position(&c, None);
        assert_eq!(c.at, [-790, 60]);
        let prev = Some((c.at, c.size));
        c.size = [720, 500];
        assert_eq!(m.position(&c, prev), [-990, 60]);
        c.at = [-180, 630];
        assert_eq!(m.position(&c, prev), [-720, 230]);
        c.at = [-1020, 90];
        assert_eq!(m.position(&c, Some(([-990, 60], c.size))), c.at);
    }
}
