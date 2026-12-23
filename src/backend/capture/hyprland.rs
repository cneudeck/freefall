use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use futures_util::future::join_all;
use image::{GenericImage, ImageFormat};
use serde_json::Value;
use tokio::time::Instant;

use super::{
    ActionBanner, Compositor, GRIM_TIMEOUT, GrimOutput, Monitor, OutputTransform, StaleCheck,
    capture_dimensions, composite_multi_monitor_rgb, decode_rgb, finish_rgb_frame, grim_command,
    output_video_bounds, scale_screen,
};
use crate::{
    cursor::Cursor,
    frame::{FrameEncoding, VideoFrame},
    process::{command, output},
};

const PROBE_INTERVAL: Duration = Duration::from_secs(1);

// Indexed by the fixed Monitor::outputs list. Seed with DPMS at startup, then
// only a successfully drawn tile can make an output available for input.
pub(super) struct HyprlandTiles {
    available: Vec<bool>,
    next_probe: Instant,
}

fn independent(v: &Value) -> bool {
    v["disabled"] != true && v["mirrorOf"].as_str().is_none_or(|m| m == "none")
}

impl Monitor {
    pub(super) fn hyprland_all(outputs: &[Value], focused: &str) -> Result<Self> {
        let enabled: Vec<_> = outputs.iter().filter(|v| independent(v)).collect();
        ensure!(!enabled.is_empty(), "No enabled Hyprland monitor");
        if let [single] = enabled.as_slice() {
            ensure!(
                single["dpmsStatus"] != false,
                "No powered-on Hyprland monitor"
            );
            let (name, (x, y, w, h)) = Self::hyprland_rect(single)?;
            return Ok(Self::grim_output(GrimOutput {
                compositor: Compositor::Hyprland,
                name,
                offset: (x, y),
                dimensions: (w, h),
                screen: scale_screen(w, h)?,
                transform: OutputTransform::Normal,
            }));
        }
        let layout = enabled
            .iter()
            .map(|v| Self::hyprland_rect(v))
            .collect::<Result<Vec<_>>>()?;
        let mut monitor = Self::layout(Compositor::Hyprland, &layout, focused)?;
        monitor.hyprland_tiles = Some(Arc::new(Mutex::new(HyprlandTiles {
            available: enabled.iter().map(|v| v["dpmsStatus"] != false).collect(),
            next_probe: Instant::now() + PROBE_INTERVAL,
        })));
        Ok(monitor)
    }

    async fn powered_outputs(&self) -> Result<Vec<bool>> {
        let bytes = output(
            command("hyprctl").args(["monitors", "-j"]),
            Duration::from_millis(300),
        )
        .await?;
        let outputs: Vec<Value> = serde_json::from_slice(&bytes)?;
        Ok(self
            .outputs
            .iter()
            .map(|target| {
                outputs.iter().any(|v| {
                    independent(v)
                        && v["dpmsStatus"] != false
                        && Self::hyprland_rect(v)
                            .is_ok_and(|(name, rect)| name == target.name && rect == target.rect)
                })
            })
            .collect())
    }

    pub(super) async fn capture_hyprland_tiles(
        &self,
        tiles: &Mutex<HyprlandTiles>,
        banner: Option<ActionBanner>,
        stale: Option<StaleCheck<'_>>,
        encoding: FrameEncoding,
    ) -> Result<Option<VideoFrame>> {
        let layout = self.logical_rect.context("Missing Hyprland layout")?;
        let screen = self.screen;
        let (mut targets, probe) = {
            let state = tiles.lock().unwrap();
            let probe = !state.available.contains(&true)
                || (state.available.contains(&false) && Instant::now() >= state.next_probe);
            (state.available.clone(), probe)
        };
        // A failed tile triggers a probe on the next frame. While degraded,
        // keep capturing working outputs even if hyprctl itself is unavailable.
        if probe {
            match self.powered_outputs().await {
                Ok(powered) => targets = powered,
                Err(e) if !targets.contains(&true) => {
                    return Err(e.context("Checking Hyprland monitors"));
                }
                Err(_) => {}
            }
        }
        let scale = f64::from(screen.height) / f64::from(layout.3);
        let captures = join_all(
            self.outputs
                .iter()
                .enumerate()
                .filter(|(i, _)| targets[*i])
                .map(|(i, target)| async move {
                    let bytes = output(
                        grim_command().args(["-o", &target.name, "-s", &scale.to_string(), "-"]),
                        GRIM_TIMEOUT,
                    )
                    .await
                    .with_context(|| format!("Capturing {}", target.name));
                    (target.rect, (i, bytes))
                }),
        )
        .await;
        if stale.is_some_and(StaleCheck::is_stale) {
            return Ok(None);
        }
        let (available, frame) = tokio::task::spawn_blocking(move || {
            let mut available = vec![false; targets.len()];
            let frame = if captures.is_empty() {
                Err(anyhow::anyhow!(
                    "No powered-on Hyprland monitor in the original layout"
                ))
            } else {
                composite_multi_monitor_rgb(
                    screen,
                    layout,
                    captures,
                    |(i, bytes), tile, canvas, (x, y)| {
                        let bytes = bytes?;
                        capture_dimensions(&bytes, ImageFormat::Jpeg)?;
                        let image = decode_rgb(&bytes, ImageFormat::Jpeg, tile)?;
                        canvas.copy_from(&image, x, y)?;
                        available[i] = true;
                        Ok(())
                    },
                )
                .and_then(|rgb| finish_rgb_frame(rgb, banner.as_ref(), encoding))
            };
            (available, frame)
        })
        .await?;
        let mut state = tiles.lock().unwrap();
        if state
            .available
            .iter()
            .zip(&available)
            .any(|(&was, &now)| was && !now)
        {
            state.next_probe = Instant::now();
        } else if probe {
            state.next_probe = Instant::now() + PROBE_INTERVAL;
        }
        state.available = available;
        frame.map(Some)
    }

    pub(in crate::backend) fn check_hyprland_pointer(&self, cursor: Cursor) -> Result<()> {
        let Some(tiles) = &self.hyprland_tiles else {
            return Ok(());
        };
        let layout = self.logical_rect.context("Missing Hyprland layout")?;
        let (sx, sy) = self.position(cursor);
        let tiles = tiles.lock().unwrap();
        ensure!(
            self.outputs
                .iter()
                .zip(&tiles.available)
                .any(|(target, &available)| {
                    let (x, y, w, h) = target.rect;
                    available
                        && sx >= x
                        && sy >= y
                        && sx.abs_diff(x) < w
                        && sy.abs_diff(y) < h
                        && output_video_bounds(layout, self.screen, target.rect).is_some_and(
                            |(x, y, w, h)| {
                                (x..x + w).contains(&cursor.x) && (y..y + h).contains(&cursor.y)
                            },
                        )
                }),
            "Pointer outside available Hyprland displays"
        );
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::{fs, path::Path};

    use anyhow::bail;
    use image::RgbImage;
    use serde_json::json;
    use tokio::time::{sleep, timeout};

    use super::*;
    use crate::{
        backend::{Capture, Linux},
        input_fixture::isolated_on,
        options::Monitors,
    };

    fn set_power(power: [bool; 3]) -> Result<()> {
        let monitors = power
            .iter()
            .enumerate()
            .map(|(i, on)| {
                json!({
                    "name": format!("DP-{}", i+1), "focused": i == 1,
                    "x": (i as i32 - 1)*120, "y": 0,
                    "width": 120, "height": 720, "dpmsStatus": on
                })
            })
            .collect::<Vec<_>>();
        fs::write("monitors", serde_json::to_vec(&monitors)?)?;
        Ok(())
    }

    async fn fixture(power: [bool; 3]) -> Result<Monitor> {
        set_power(power)?;
        fs::write(
            "grim",
            r#"#!/bin/sh
echo "grim $*" >> calls
test "$6" = -o || exit 1
if test -f "$7.sleep"; then
    echo "$$" > "$7.pid"
    exec "$SLEEP" 30
fi
exec "$CAT" "$7.jpg"
"#,
        )?;
        for (i, value) in [60, 120, 180].into_iter().enumerate() {
            RgbImage::from_pixel(120, 720, image::Rgb([value; 3]))
                .save(format!("DP-{}.jpg", i + 1))?;
        }
        Monitor::detect_with(Compositor::Hyprland, &Monitors::All).await
    }

    fn check_calls(expected: &[&str]) -> Result<()> {
        let calls = fs::read_to_string("calls")?;
        let mut actual: Vec<_> = calls.lines().filter(|s| s.starts_with("grim ")).collect();
        actual.sort();
        let expected: Vec<_> = expected
            .iter()
            .map(|name| format!("grim -c -t jpeg -q 75 -o {name} -s 1 -"))
            .collect();
        assert_eq!(actual, expected, "{calls}");
        fs::write("calls", "")?;
        Ok(())
    }

    async fn check_frame(capture: &Capture, values: [u8; 3]) -> Result<()> {
        let VideoFrame::Raw {
            width,
            height,
            data,
            ..
        } = capture.frame(FrameEncoding::NativeRaw).await?
        else {
            bail!("expected RGB frame");
        };
        assert_eq!((width, height), (360, 720));
        for (i, value) in values.into_iter().enumerate() {
            let offset = (360 * 360 + i * 120 + 60) * 3;
            assert_eq!(&data[offset..offset + 3], &[value; 3]);
        }
        Ok(())
    }

    #[test]
    fn sleeping_middle_is_never_in_grim_region_or_pointer_targets() -> Result<()> {
        isolated_on(
            "backend::capture::hyprland::tests::sleeping_middle_is_never_in_grim_region_or_pointer_targets",
            "HYPRLAND_INSTANCE_SIGNATURE",
            async {
                let monitor = fixture([true, false, true]).await?;
                assert_eq!(monitor.logical_rect, Some((-120, 0, 360, 720)));
                let (mut linux, capture) = Linux::new(monitor, None, false);
                check_frame(&capture, [60, 0, 180]).await?;
                check_calls(&["DP-1", "DP-3"])?;
                for (kind, cmd) in [
                    ("computer.move", json!({"x":180, "y":30})),
                    ("computer.click", json!({})),
                    ("computer.scroll", json!({"dy":1})),
                    ("computer.drag", json!({"from":{"x":60}, "to":{"x":300}})),
                ] {
                    let err = linux.execute(kind, &cmd).await.unwrap_err();
                    assert!(err.to_string().contains("outside available"), "{err:#}");
                }
                assert_eq!(fs::read_to_string("calls")?, "");
                Ok(())
            },
        )
    }

    #[test]
    fn all_off_fails_without_focused_fallback_and_retries() -> Result<()> {
        isolated_on(
            "backend::capture::hyprland::tests::all_off_fails_without_focused_fallback_and_retries",
            "HYPRLAND_INSTANCE_SIGNATURE",
            async {
                let monitor = fixture([false; 3]).await?;
                let (_linux, capture) = Linux::new(monitor, None, false);
                assert!(
                    capture
                        .jpeg()
                        .await
                        .unwrap_err()
                        .to_string()
                        .contains("No powered-on")
                );
                check_calls(&[])?;
                set_power([false, false, true])?;
                check_frame(&capture, [0, 0, 180]).await?;
                check_calls(&["DP-3"])?;
                Ok(())
            },
        )
    }

    #[test]
    fn broken_tile_and_failed_probe_do_not_hide_healthy_outputs() -> Result<()> {
        isolated_on(
            "backend::capture::hyprland::tests::broken_tile_and_failed_probe_do_not_hide_healthy_outputs",
            "HYPRLAND_INSTANCE_SIGNATURE",
            async {
                let monitor = fixture([true; 3]).await?;
                let (_linux, capture) = Linux::new(monitor, None, false);
                fs::write("DP-2.jpg", "invalid jpeg")?;
                check_frame(&capture, [60, 0, 180]).await?;
                check_calls(&["DP-1", "DP-2", "DP-3"])?;
                fs::write("monitors", "invalid json")?;
                check_frame(&capture, [60, 0, 180]).await?;
                check_calls(&["DP-1", "DP-3"])?;
                fs::remove_file("DP-1.jpg")?;
                fs::remove_file("DP-3.jpg")?;
                assert!(capture.jpeg().await.is_err());
                Ok(())
            },
        )
    }

    #[test]
    fn sleep_timeouts_run_concurrently_and_wake_restores_tiles() -> Result<()> {
        isolated_on(
            "backend::capture::hyprland::tests::sleep_timeouts_run_concurrently_and_wake_restores_tiles",
            "HYPRLAND_INSTANCE_SIGNATURE",
            async {
                let monitor = fixture([true; 3]).await?;
                let (_linux, capture) = Linux::new(monitor.clone(), None, false);
                check_frame(&capture, [60, 120, 180]).await?;
                check_calls(&["DP-1", "DP-2", "DP-3"])?;
                set_power([false, true, false])?;
                for name in ["DP-1", "DP-3"] {
                    fs::write(format!("{name}.sleep"), "")?;
                }
                timeout(Duration::from_secs(5), check_frame(&capture, [0, 120, 0])).await??;
                check_calls(&["DP-1", "DP-2", "DP-3"])?;
                for name in ["DP-1", "DP-3"] {
                    let pid = fs::read_to_string(format!("{name}.pid"))?;
                    let proc = format!("/proc/{}", pid.trim());
                    timeout(Duration::from_secs(1), async {
                        while Path::new(&proc).exists() {
                            sleep(Duration::from_millis(10)).await;
                        }
                    })
                    .await?;
                    fs::remove_file(format!("{name}.sleep"))?;
                }
                let left = Cursor { x: 60, y: 360 };
                assert!(monitor.check_hyprland_pointer(left).is_err());
                monitor.check_hyprland_pointer(Cursor::center(monitor.screen))?;
                check_frame(&capture, [0, 120, 0]).await?;
                assert!(fs::read_to_string("calls")?.contains("hyprctl monitors -j"));
                check_calls(&["DP-2"])?;
                set_power([true; 3])?;
                sleep(PROBE_INTERVAL).await;
                let jpeg = image::load_from_memory(&capture.jpeg().await?)?.into_rgb8();
                assert_eq!(jpeg.dimensions(), (360, 720));
                assert!(jpeg.get_pixel(60, 360)[0].abs_diff(60) <= 2);
                assert!(jpeg.get_pixel(300, 360)[0].abs_diff(180) <= 2);
                check_calls(&["DP-1", "DP-2", "DP-3"])?;
                monitor.check_hyprland_pointer(left)?;
                assert_eq!(monitor.position(left), (-60, 360));
                Ok(())
            },
        )
    }
}
