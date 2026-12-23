//! Skydive's drawings and replies for a phone that has no overlay of its own.
use std::{
    collections::VecDeque,
    io::{IsTerminal, Read},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail, ensure};
use bytes::Bytes;
use eframe::egui;
use image::RgbImage;
use serde_json::Value;
use tiny_skia::{IntSize, Pixmap};
use tokio::{
    io::AsyncWriteExt,
    process::{Child, ChildStdin},
    sync::watch,
    task::JoinHandle,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use crate::{
    frame::{FrameEncoding, RawPixelFormat, VideoFrame},
    ink::{Ink, is_reply},
    protocol::Screen,
    renderer::{Applied, Renderer, Request},
};

const MAX_FRAME: usize = 16 * 1024 * 1024;
const MAX_FRAME_PIXELS: u64 = 64 * 1024 * 1024;
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

struct WindowHandle {
    frames: watch::Sender<Bytes>,
    cancel: CancellationToken,
}

impl Drop for WindowHandle {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Paints ink over captured phone frames and shows the result in a window.
#[derive(Clone)]
pub struct Mirror {
    ink: Arc<Mutex<Ink>>,
    visible: Arc<AtomicBool>,
    window: Option<Arc<WindowHandle>>,
}

impl Mirror {
    pub fn open(screen: Screen, window: bool) -> Result<(Self, Renderer)> {
        let window = if window && !cfg!(test) {
            open_window(screen)
                .inspect_err(|e| eprintln!("[MIRROR] Window unavailable: {e:#}"))
                .ok()
        } else {
            None
        };
        Self::with_window(screen, window)
    }

    /// True while a mirror window child process is still open and accepting frames.
    pub fn is_window_open(&self) -> bool {
        self.window.as_ref().is_some_and(|w| !w.frames.is_closed())
    }

    fn with_window(screen: Screen, window: Option<Arc<WindowHandle>>) -> Result<(Self, Renderer)> {
        let mirror = Self {
            ink: Arc::new(Mutex::new(Ink::new(screen.width, screen.height))),
            visible: Arc::new(AtomicBool::new(true)),
            window,
        };
        let renderer = mirror.serve()?;
        Ok((mirror, renderer))
    }

    fn serve(&self) -> Result<Renderer> {
        let (renderer, mut requests) = Renderer::channel();
        let ink = self.ink.clone();
        let visible = self.visible.clone();
        thread::Builder::new()
            .name("mirror".into())
            .spawn(move || {
                while let Some(request) = requests.blocking_recv() {
                    match request {
                        Request::Apply(cmd, reply) => {
                            let cleared = ink.lock().unwrap().apply(&cmd);
                            let _ = reply.send(cleared.map(|cleared| Applied { step: 0, cleared }));
                        }
                        Request::Status(text, kind, reply) => {
                            ink.lock().unwrap().set_status(text, kind.tone());
                            let _ = reply.send(Ok(()));
                        }
                        Request::Visible(show, reply) => {
                            visible.store(show, Ordering::Release);
                            let _ = reply.send(Ok(()));
                        }
                        Request::Reset(reply) => {
                            ink.lock().unwrap().reset();
                            visible.store(true, Ordering::Release);
                            let _ = reply.send(Ok(()));
                        }
                        other => reject(other),
                    }
                }
            })?;
        Ok(renderer)
    }

    /// Paint the current ink over `frame` and update the window.
    pub fn compose(&self, frame: VideoFrame, encoding: FrameEncoding) -> Result<VideoFrame> {
        let mut rgb = match frame {
            VideoFrame::Raw {
                format: RawPixelFormat::Rgb24,
                width,
                height,
                data,
            } => RgbImage::from_raw(width, height, data.to_vec())
                .context("Unexpected phone frame layout")?,
            VideoFrame::Raw { .. } => bail!("Unsupported phone frame pixel format"),
            VideoFrame::Jpeg(data) => image::load_from_memory(&data)?.into_rgb8(),
        };
        if self.visible.load(Ordering::Acquire) {
            let ink = self.ink.lock().unwrap();
            if !ink.is_empty() {
                rgb = paint(&ink, &rgb)?;
            }
        }
        let frame = VideoFrame::from_rgb_image(rgb)?;
        let active_window = self.window.as_ref().filter(|w| !w.frames.is_closed());
        let jpeg = match (active_window, encoding) {
            (None, FrameEncoding::NativeRaw) => return Ok(frame),
            _ => frame.clone().into_jpeg_bytes()?,
        };
        if let Some(window) = active_window {
            window.frames.send_replace(jpeg.clone());
        }
        Ok(match encoding {
            FrameEncoding::NativeRaw => frame,
            FrameEncoding::Jpeg => VideoFrame::jpeg(jpeg),
        })
    }
}

fn paint(ink: &Ink, rgb: &RgbImage) -> Result<RgbImage> {
    let (width, height) = rgb.dimensions();
    let rgba = rgb
        .pixels()
        .flat_map(|p| [p[0], p[1], p[2], 255])
        .collect::<Vec<_>>();
    let size = IntSize::from_wh(width, height).context("Empty phone frame")?;
    let mut pixmap = Pixmap::from_vec(rgba, size).context("Invalid phone frame")?;
    ink.paint(&mut pixmap, width as i32, height as i32)?;
    let painted = pixmap
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, _]| [r, g, b])
        .collect();
    RgbImage::from_raw(width, height, painted).context("Invalid mirrored frame")
}

/// Accept written replies only. The session forwards them to the bar and terminal.
pub fn text_replies() -> Renderer {
    let (renderer, mut requests) = Renderer::channel();
    tokio::spawn(async move {
        while let Some(request) = requests.recv().await {
            match request {
                Request::Apply(cmd, reply) => {
                    let _ = reply.send(apply_text_reply(&cmd));
                }
                Request::Status(_, _, reply) | Request::Reset(reply) => {
                    let _ = reply.send(Ok(()));
                }
                other => reject(other),
            }
        }
    });
    renderer
}

fn apply_text_reply(cmd: &Value) -> Result<Applied> {
    let kind = cmd["type"].as_str().unwrap_or_default();
    let short = kind.rsplit('.').next().unwrap_or_default();
    if short == "clear" {
        return Ok(Applied {
            step: 0,
            cleared: true,
        });
    }
    ensure!(is_reply(cmd), "Only text1 replies are shown in this mode");
    let text = cmd["text"].as_str().context("Missing ink text")?;
    ensure!(
        !text.trim().is_empty() && !text.contains('\0') && text.len() <= 64 * 1024,
        "Invalid ink text"
    );
    Ok(Applied {
        step: 0,
        cleared: false,
    })
}

fn reject(request: Request) {
    let error = || anyhow::anyhow!("Not supported for a phone");
    match request {
        Request::Apply(_, reply) => drop(reply.send(Err(error()))),
        Request::Status(_, _, reply) | Request::Visible(_, reply) | Request::Reset(reply) => {
            drop(reply.send(Err(error())))
        }
        #[cfg(target_os = "linux")]
        Request::Retarget(_, reply) | Request::Typewriter(_, reply) => {
            drop(reply.send(Err(error())))
        }
        Request::Frame(reply) => drop(reply.send(Err(error()))),
        Request::RawFrame(reply) => drop(reply.send(Err(error()))),
    }
}

/// The bar already owns this process's event loop, so the window runs in a child.
fn open_window(screen: Screen) -> Result<Arc<WindowHandle>> {
    let mut cmd = crate::process::command(std::env::current_exe()?);
    cmd.arg("--mirror-window");
    if screen.width >= screen.height {
        cmd.env("FREEFALL_MIRROR_TARGET", "tv");
    }
    let child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .context("Cannot start the live mirror overlay")?;
    let (handle, _task) = drive_window(child, WRITE_TIMEOUT, SHUTDOWN_GRACE)?;
    Ok(handle)
}

async fn write_frame(stdin: &mut ChildStdin, frame: &[u8]) -> std::io::Result<()> {
    stdin.write_all(&(frame.len() as u32).to_be_bytes()).await?;
    stdin.write_all(frame).await?;
    stdin.flush().await
}

async fn reap(mut child: Child, grace: Duration) {
    if timeout(grace, child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
}

fn report_window_exit(status: std::io::Result<std::process::ExitStatus>) {
    match status {
        Ok(status) if status.success() => {
            println!("[MIRROR] Window closed. Reconnect to open it again.");
        }
        Ok(status) => {
            eprintln!("[MIRROR] Window exited ({status}).");
        }
        Err(e) => {
            eprintln!("[MIRROR] Window wait failed: {e}");
        }
    }
}

fn drive_window(
    mut child: Child,
    write_timeout: Duration,
    shutdown_grace: Duration,
) -> Result<(Arc<WindowHandle>, JoinHandle<()>)> {
    let mut stdin = child.stdin.take().context("Mirror input unavailable")?;
    let (frames, mut latest) = watch::channel(Bytes::new());
    let cancel = CancellationToken::new();
    let cancel_task = cancel.clone();
    let task = tokio::spawn(async move {
        loop {
            let frame = tokio::select! {
                biased;
                _ = cancel_task.cancelled() => break,
                status = child.wait() => {
                    report_window_exit(status);
                    return;
                }
                changed = latest.changed() => match changed {
                    Ok(()) => latest.borrow_and_update().clone(),
                    Err(_) => break,
                },
            };
            if !(1..=MAX_FRAME).contains(&frame.len()) {
                continue;
            }
            let write = tokio::select! {
                biased;
                _ = cancel_task.cancelled() => break,
                res = timeout(write_timeout, write_frame(&mut stdin, &frame)) => res,
            };
            match write {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    drop(stdin);
                    match timeout(shutdown_grace, child.wait()).await {
                        Ok(status) => report_window_exit(status),
                        Err(_) => {
                            let _ = child.kill().await;
                            eprintln!("[MIRROR] Window closed unexpectedly.");
                        }
                    }
                    return;
                }
                Err(_) => {
                    eprintln!("[MIRROR] Window stopped responding; closing it.");
                    drop(stdin);
                    let _ = child.kill().await;
                    return;
                }
            }
        }
        drop(stdin);
        reap(child, shutdown_grace).await;
    });
    Ok((Arc::new(WindowHandle { frames, cancel }), task))
}

fn read_first_byte(input: &mut impl Read) -> std::io::Result<Option<u8>> {
    let mut byte = [0u8; 1];
    loop {
        match input.read(&mut byte) {
            Ok(0) => return Ok(None),
            Ok(_) => return Ok(Some(byte[0])),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

fn read_frame(input: &mut impl Read) -> Result<Option<egui::ColorImage>> {
    let Some(first) = read_first_byte(input)? else {
        return Ok(None);
    };
    let mut len = [first, 0, 0, 0];
    input.read_exact(&mut len[1..])?;
    let len = u32::from_be_bytes(len) as usize;
    ensure!((1..=MAX_FRAME).contains(&len), "Invalid mirror frame size");
    let mut data = vec![0; len];
    input.read_exact(&mut data)?;
    let dims = image::ImageReader::new(std::io::Cursor::new(&data))
        .with_guessed_format()?
        .into_dimensions()?;
    ensure!(
        dims.0 > 0 && dims.1 > 0 && u64::from(dims.0) * u64::from(dims.1) <= MAX_FRAME_PIXELS,
        "Invalid mirror frame dimensions"
    );
    let rgb = image::load_from_memory(&data)?.into_rgb8();
    let size = [rgb.width() as usize, rgb.height() as usize];
    Ok(Some(egui::ColorImage::from_rgb(size, rgb.as_raw())))
}

#[derive(Clone, Default)]
struct FrameSlot {
    latest: Arc<Mutex<Option<egui::ColorImage>>>,
    closed: Arc<AtomicBool>,
}

impl FrameSlot {
    fn replace(&self, image: egui::ColorImage) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        *self.latest.lock().unwrap() = Some(image);
        true
    }

    fn take(&self) -> Option<egui::ColorImage> {
        self.latest.lock().unwrap().take()
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.latest.lock().unwrap().take();
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

const MIRROR_APP_ID: &str = "freefall-mirror";
const HUD_HEIGHT: f32 = 30.0;
const STALE_FRAME_AFTER: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq)]
struct MirrorWindowSpec {
    title: &'static str,
    badge: &'static str,
    waiting_label: &'static str,
    default_size: [f32; 2],
    compact_size: [f32; 2],
    expanded_size: [f32; 2],
    min_size: [f32; 2],
}

fn mirror_window_spec(target: Option<&str>) -> MirrorWindowSpec {
    if target.is_some_and(|t| t.eq_ignore_ascii_case("tv")) {
        MirrorWindowSpec {
            title: "Freefall TV",
            badge: "TV",
            waiting_label: "Waiting for TV feed…",
            default_size: [640.0, 360.0 + HUD_HEIGHT],
            compact_size: [480.0, 270.0 + HUD_HEIGHT],
            expanded_size: [960.0, 540.0 + HUD_HEIGHT],
            min_size: [320.0, 180.0 + HUD_HEIGHT],
        }
    } else {
        MirrorWindowSpec {
            title: "Freefall phone",
            badge: "iPhone",
            waiting_label: "Waiting for phone feed…",
            default_size: [360.0, 780.0 + HUD_HEIGHT],
            compact_size: [260.0, 563.0 + HUD_HEIGHT],
            expanded_size: [440.0, 953.0 + HUD_HEIGHT],
            min_size: [200.0, 433.0 + HUD_HEIGHT],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlaySizePreset {
    Default,
    Compact,
    Expanded,
}

impl OverlaySizePreset {
    fn next(self) -> Self {
        match self {
            Self::Default => Self::Compact,
            Self::Compact => Self::Expanded,
            Self::Expanded => Self::Default,
        }
    }

    fn size(self, spec: MirrorWindowSpec) -> [f32; 2] {
        match self {
            Self::Default => spec.default_size,
            Self::Compact => spec.compact_size,
            Self::Expanded => spec.expanded_size,
        }
    }

    fn button_label(self) -> &'static str {
        match self {
            Self::Default => "Compact",
            Self::Compact => "Large",
            Self::Expanded => "Fit",
        }
    }
}

#[cfg(target_os = "linux")]
mod hyprland_overlay {
    use std::{process::Command, sync::mpsc, thread, time::Duration};

    use serde::Deserialize;

    use super::MIRROR_APP_ID;

    const RETRY_DELAYS_MS: &[u64] = &[40, 80, 160, 320, 640, 1000];
    const MARGIN_PX: i32 = 16;

    #[derive(Clone, Copy, Debug)]
    pub(super) enum OverlayCmd {
        SetPinned(bool),
    }

    #[derive(Clone, Debug, Deserialize)]
    struct Client {
        address: String,
        class: String,
        pid: i64,
        mapped: bool,
        #[serde(default)]
        xwayland: bool,
        floating: bool,
        pinned: bool,
        monitor: i64,
        size: [i32; 2],
    }

    #[derive(Clone, Debug, Deserialize)]
    pub(super) struct Monitor {
        pub(super) id: i64,
        pub(super) x: i32,
        pub(super) y: i32,
        pub(super) width: i32,
        pub(super) height: i32,
        pub(super) scale: f32,
        #[serde(default)]
        pub(super) transform: u8,
        #[serde(default)]
        pub(super) reserved: [i32; 4],
    }

    pub(super) fn bottom_right_position(mon: &Monitor, win_size: [i32; 2]) -> [i32; 2] {
        let [left, top, right, bottom] = mon.reserved;
        let (w, h) = if mon.transform % 2 == 1 {
            (mon.height, mon.width)
        } else {
            (mon.width, mon.height)
        };
        let usable_w = (w as f32 / mon.scale).round() as i32 - left - right;
        let usable_h = (h as f32 / mon.scale).round() as i32 - top - bottom;
        let origin_x = mon.x + left;
        let origin_y = mon.y + top;
        let max_x = origin_x + (usable_w - win_size[0]).max(0);
        let max_y = origin_y + (usable_h - win_size[1]).max(0);
        let x = (origin_x + usable_w - win_size[0] - MARGIN_PX).clamp(origin_x, max_x);
        let y = (origin_y + usable_h - win_size[1] - MARGIN_PX).clamp(origin_y, max_y);
        [x, y]
    }

    fn valid_address(address: &str) -> bool {
        address
            .strip_prefix("0x")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit()))
    }

    fn hyprctl(args: &[&str]) -> Option<String> {
        let out = Command::new("hyprctl").args(args).output().ok()?;
        if !out.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn dispatch(target: &str, method: &str, params: &str, legacy: &str, args: &str) {
        let expr = format!("hl.dsp.window.{method}({{window='{target}',{params}}})");
        if let Some(out) = hyprctl(&["dispatch", &expr])
            && out.trim().eq_ignore_ascii_case("ok")
        {
            return;
        }
        let _ = hyprctl(&["dispatch", legacy, args]);
    }

    fn find_client(pid: u32) -> Option<Client> {
        let raw = hyprctl(&["-j", "clients"])?;
        let clients: Vec<Client> = serde_json::from_str(&raw).ok()?;
        clients.into_iter().find(|c| {
            c.mapped
                && !c.xwayland
                && c.pid == i64::from(pid)
                && c.class == MIRROR_APP_ID
                && valid_address(&c.address)
        })
    }

    fn configure_initial(pid: u32, pinned: bool) -> Option<String> {
        let mut client = None;
        for &delay in RETRY_DELAYS_MS {
            thread::sleep(Duration::from_millis(delay));
            if let Some(found) = find_client(pid) {
                client = Some(found);
                break;
            }
        }
        let mut client = client?;
        let target = format!("address:{}", client.address);
        if !client.floating {
            dispatch(&target, "float", "action='set'", "setfloating", &target);
            if let Some(updated) = find_client(pid) {
                client = updated;
            }
        }
        if pinned && !client.pinned {
            dispatch(&target, "pin", "action='set'", "pin", &target);
        }
        let batch = format!("setprop {target} decorate 0 ; setprop {target} no_blur 1");
        let _ = hyprctl(&["--batch", &batch]);

        if client.floating
            && client.size[0] > 0
            && client.size[1] > 0
            && let Some(raw_mons) = hyprctl(&["-j", "monitors"])
            && let Ok(monitors) = serde_json::from_str::<Vec<Monitor>>(&raw_mons)
            && let Some(mon) = monitors
                .iter()
                .find(|m| m.id == client.monitor && m.scale.is_finite() && m.scale > 0.0)
        {
            let [x, y] = bottom_right_position(mon, client.size);
            dispatch(
                &target,
                "move",
                &format!("x={x},y={y},relative=false"),
                "movewindowpixel",
                &format!("exact {x} {y},{target}"),
            );
        }
        Some(client.address)
    }

    pub(super) fn spawn(initial_pinned: bool) -> Option<mpsc::Sender<OverlayCmd>> {
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none_or(|v| v.is_empty()) {
            return None;
        }
        let pid = std::process::id();
        let (tx, rx) = mpsc::channel::<OverlayCmd>();
        thread::Builder::new()
            .name("mirror-hyprland".into())
            .spawn(move || {
                let mut address = configure_initial(pid, initial_pinned);
                while let Ok(cmd) = rx.recv() {
                    let OverlayCmd::SetPinned(pin) = cmd;
                    if address.is_none() {
                        address = find_client(pid).map(|c| c.address);
                    }
                    let Some(addr) = address.as_deref() else {
                        continue;
                    };
                    if let Some(current) = find_client(pid)
                        && current.pinned == pin
                    {
                        continue;
                    }
                    let target = format!("address:{addr}");
                    let params = if pin {
                        "action='set'"
                    } else {
                        "action='unset'"
                    };
                    dispatch(&target, "pin", params, "pin", &target);
                }
            })
            .ok()?;
        Some(tx)
    }
}

struct MirrorApp {
    frames: FrameSlot,
    texture: Option<egui::TextureHandle>,
    spec: MirrorWindowSpec,
    pinned: bool,
    preset: OverlaySizePreset,
    last_frame_at: Option<Instant>,
    frame_times: VecDeque<Instant>,
    frame_resolution: Option<[usize; 2]>,
    #[cfg(target_os = "linux")]
    hyprland: Option<std::sync::mpsc::Sender<hyprland_overlay::OverlayCmd>>,
}

impl MirrorApp {
    fn record_frame(&mut self, resolution: [usize; 2], now: Instant) {
        self.last_frame_at = Some(now);
        self.frame_resolution = Some(resolution);
        self.frame_times.push_back(now);
        let cutoff = now.checked_sub(Duration::from_secs(2)).unwrap_or(now);
        while self.frame_times.front().is_some_and(|&t| t < cutoff) {
            self.frame_times.pop_front();
        }
    }

    fn measured_fps(&self, now: Instant) -> Option<f32> {
        let first = *self.frame_times.front()?;
        let count = self.frame_times.len();
        if count < 2 {
            return None;
        }
        let elapsed = now.saturating_duration_since(first).as_secs_f32();
        (elapsed > 0.15).then(|| (count - 1) as f32 / elapsed)
    }

    fn is_live(&self, now: Instant) -> bool {
        self.last_frame_at
            .is_some_and(|t| now.saturating_duration_since(t) <= STALE_FRAME_AFTER)
    }
}

impl Drop for MirrorApp {
    fn drop(&mut self) {
        self.frames.close();
    }
}

impl eframe::App for MirrorApp {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let now = Instant::now();
        if let Some(image) = self.frames.take() {
            self.record_frame(image.resolution(), now);
            let options = egui::TextureOptions::LINEAR;
            match &mut self.texture {
                Some(texture) => texture.set(image, options),
                None => self.texture = Some(ui.ctx().load_texture("mirror", image, options)),
            }
        }

        let live = self.is_live(now);
        let bg = egui::Color32::from_rgb(13, 15, 19);
        let hud_bg = egui::Color32::from_rgb(20, 22, 27);
        let border = egui::Color32::from_rgb(48, 53, 66);
        let text_primary = egui::Color32::from_rgb(235, 238, 245);
        let text_muted = egui::Color32::from_rgb(148, 156, 172);
        let dot_color = if live {
            egui::Color32::from_rgb(34, 197, 94)
        } else {
            egui::Color32::from_rgb(245, 158, 11)
        };
        let pin_fill = if self.pinned {
            egui::Color32::from_rgb(37, 99, 235)
        } else {
            egui::Color32::from_rgb(36, 40, 49)
        };

        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0.0, bg);

        let hud_rect = egui::Rect::from_min_max(
            full.min,
            egui::pos2(full.max.x, (full.min.y + HUD_HEIGHT).min(full.max.y)),
        );
        ui.painter().rect_filled(hud_rect, 0.0, hud_bg);
        ui.painter().line_segment(
            [
                egui::pos2(hud_rect.min.x, hud_rect.max.y),
                egui::pos2(hud_rect.max.x, hud_rect.max.y),
            ],
            egui::Stroke::new(1.0, border),
        );

        let mut hud_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(hud_rect.shrink2(egui::vec2(8.0, 2.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        hud_ui.spacing_mut().item_spacing.x = 6.0;

        let (dot_rect, _) = hud_ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
        hud_ui
            .painter()
            .circle_filled(dot_rect.center(), 3.5, dot_color);

        hud_ui.label(
            egui::RichText::new(format!("Freefall · {}", self.spec.badge))
                .size(12.0)
                .strong()
                .color(text_primary),
        );

        let telemetry = match (self.frame_resolution, self.measured_fps(now)) {
            (Some([w, h]), Some(fps)) if live => format!("{w}×{h} · {fps:.1} fps"),
            (Some([w, h]), _) if live => format!("{w}×{h}"),
            (Some([w, h]), _) => format!("{w}×{h} · paused"),
            (None, _) => "waiting".to_owned(),
        };
        let left_end = hud_ui
            .label(egui::RichText::new(telemetry).size(11.0).color(text_muted))
            .rect
            .right();

        let right_start = hud_ui
            .with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let close_btn = ui
                    .add(
                        egui::Button::new(egui::RichText::new("×").size(13.0).color(text_primary))
                            .fill(egui::Color32::from_rgb(36, 40, 49))
                            .corner_radius(4.0)
                            .min_size(egui::vec2(20.0, 20.0)),
                    )
                    .on_hover_text("Close live view");
                if close_btn.clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }

                let size_btn = ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new(self.preset.button_label())
                                .size(10.5)
                                .color(text_primary),
                        )
                        .fill(egui::Color32::from_rgb(36, 40, 49))
                        .corner_radius(4.0)
                        .min_size(egui::vec2(0.0, 20.0)),
                    )
                    .on_hover_text("Cycle overlay size (Compact / Large / Fit)");
                if size_btn.clicked() {
                    self.preset = self.preset.next();
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::InnerSize(
                        self.preset.size(self.spec).into(),
                    ));
                }

                let pin_btn = ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new(if self.pinned { "Pinned" } else { "Pin" })
                                .size(10.5)
                                .color(text_primary),
                        )
                        .fill(pin_fill)
                        .corner_radius(4.0)
                        .min_size(egui::vec2(0.0, 20.0)),
                    )
                    .on_hover_text("Keep overlay floating on top across workspaces");
                if pin_btn.clicked() {
                    self.pinned = !self.pinned;
                    let level = if self.pinned {
                        egui::WindowLevel::AlwaysOnTop
                    } else {
                        egui::WindowLevel::Normal
                    };
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
                    #[cfg(target_os = "linux")]
                    if let Some(tx) = &self.hyprland {
                        let _ = tx.send(hyprland_overlay::OverlayCmd::SetPinned(self.pinned));
                    }
                }
                pin_btn.rect.left()
            })
            .inner;

        let drag_rect = egui::Rect::from_min_max(
            egui::pos2(hud_rect.min.x, hud_rect.min.y),
            egui::pos2(right_start.max(left_end) - 4.0, hud_rect.max.y),
        );
        if drag_rect.width() > 8.0 {
            let drag = ui
                .interact(
                    drag_rect,
                    ui.scope_id().with("mirror_drag"),
                    egui::Sense::click_and_drag(),
                )
                .on_hover_cursor(egui::CursorIcon::Grab);
            if drag.is_pointer_button_down_on() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
        }

        let body_rect = egui::Rect::from_min_max(egui::pos2(full.min.x, hud_rect.max.y), full.max);
        let mut body_ui = ui.new_child(egui::UiBuilder::new().max_rect(body_rect));
        body_ui.centered_and_justified(|ui| match &self.texture {
            Some(texture) => ui.add(egui::Image::new(texture).shrink_to_fit()),
            None => ui.colored_label(text_muted, self.spec.waiting_label),
        });

        // Subtle bottom-right resize grip for frameless overlay resizing.
        let grip = egui::Rect::from_min_max(
            egui::pos2(
                (full.max.x - 16.0).max(full.min.x),
                (full.max.y - 16.0).max(hud_rect.max.y),
            ),
            full.max,
        );
        let resize = ui
            .interact(
                grip,
                ui.scope_id().with("mirror_resize"),
                egui::Sense::drag(),
            )
            .on_hover_cursor(egui::CursorIcon::ResizeNwSe);
        if resize.drag_started() || resize.is_pointer_button_down_on() {
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::BeginResize(
                    egui::ResizeDirection::SouthEast,
                ));
        }
        let p = ui.painter();
        for offset in [4.0, 8.0, 12.0] {
            p.line_segment(
                [
                    egui::pos2(full.max.x - offset, full.max.y - 2.0),
                    egui::pos2(full.max.x - 2.0, full.max.y - offset),
                ],
                egui::Stroke::new(
                    1.0,
                    egui::Color32::from_rgba_unmultiplied(200, 210, 230, 120),
                ),
            );
        }
        p.rect_stroke(
            full.shrink(0.5),
            0.0,
            egui::Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.frames.close();
    }
}

/// Show length-prefixed JPEG frames from stdin until it closes.
pub fn run_window() -> Result<()> {
    ensure!(
        !std::io::stdin().is_terminal(),
        "--mirror-window is an internal helper that reads frames from stdin"
    );
    let target = std::env::var("FREEFALL_MIRROR_TARGET").ok();
    let spec = mirror_window_spec(target.as_deref());
    let initial_pinned = true;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(spec.title)
            .with_app_id(MIRROR_APP_ID)
            .with_inner_size(spec.default_size)
            .with_min_inner_size(spec.min_size)
            .with_decorations(false)
            .with_resizable(true)
            .with_window_level(egui::WindowLevel::AlwaysOnTop)
            .with_active(false),
        ..Default::default()
    };
    let reader_error: Arc<Mutex<Option<anyhow::Error>>> = Arc::new(Mutex::new(None));
    let error_slot = reader_error.clone();
    let result = eframe::run_native(
        MIRROR_APP_ID,
        options,
        Box::new(move |cc| {
            let frames = FrameSlot::default();
            let slot = frames.clone();
            let ctx = cc.egui_ctx.clone();
            #[cfg(target_os = "linux")]
            let hyprland = hyprland_overlay::spawn(initial_pinned);
            thread::spawn(move || {
                let mut input = std::io::stdin().lock();
                loop {
                    match read_frame(&mut input) {
                        Ok(Some(image)) => {
                            if !slot.replace(image) {
                                return;
                            }
                            ctx.request_repaint();
                        }
                        Ok(None) => break,
                        Err(err) => {
                            if !slot.is_closed() {
                                *error_slot.lock().unwrap() = Some(err);
                            }
                            break;
                        }
                    }
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                ctx.request_repaint();
            });
            Ok(Box::new(MirrorApp {
                frames,
                texture: None,
                spec,
                pinned: initial_pinned,
                preset: OverlaySizePreset::Default,
                last_frame_at: None,
                frame_times: VecDeque::new(),
                frame_resolution: None,
                #[cfg(target_os = "linux")]
                hyprland,
            }))
        }),
    );
    if let Err(e) = result {
        bail!("Live mirror overlay failed: {e}");
    }
    if let Some(err) = reader_error.lock().unwrap().take() {
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mirror_window_spec_adapts_for_phone_and_tv() {
        let phone = mirror_window_spec(None);
        assert_eq!(phone.title, "Freefall phone");
        assert_eq!(phone.badge, "iPhone");
        assert!(phone.default_size[0] < phone.default_size[1]);
        assert_eq!(
            OverlaySizePreset::Default.next(),
            OverlaySizePreset::Compact
        );
        assert_eq!(
            OverlaySizePreset::Compact.next(),
            OverlaySizePreset::Expanded
        );
        assert_eq!(
            OverlaySizePreset::Expanded.next(),
            OverlaySizePreset::Default
        );

        let tv = mirror_window_spec(Some("tv"));
        assert_eq!(tv.title, "Freefall TV");
        assert_eq!(tv.badge, "TV");
        assert!(tv.default_size[0] > tv.default_size[1]);
        assert_eq!(tv.expanded_size, [960.0, 540.0 + HUD_HEIGHT]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hyprland_overlay_positions_at_bottom_right_within_reserved_bounds() {
        let mon = hyprland_overlay::Monitor {
            id: 0,
            x: 0,
            y: 0,
            width: 3840,
            height: 2160,
            scale: 2.0,
            transform: 0,
            reserved: [0, 32, 0, 0],
        };
        // Logical area: 1920x1048 starting at (0, 32).
        let pos = hyprland_overlay::bottom_right_position(&mon, [360, 810]);
        assert_eq!(pos, [1920 - 360 - 16, 32 + 1048 - 810 - 16]);
    }

    const SCREEN: Screen = Screen {
        width: 540,
        height: 1170,
        ink: true,
    };

    fn blank() -> Result<VideoFrame> {
        VideoFrame::from_rgb_image(RgbImage::from_pixel(540, 1170, image::Rgb([40; 3])))
    }

    #[tokio::test]
    async fn ink_is_painted_over_phone_frames_until_hidden_or_reset() -> Result<()> {
        let (mirror, renderer) = Mirror::open(SCREEN, false)?;
        let raw = FrameEncoding::NativeRaw;
        assert_eq!(mirror.compose(blank()?, raw)?, blank()?);
        renderer
            .apply(&json!({"type":"computer.ink","tool":"pen","color":"cyan","size":12,"points":[[100,300],[400,300]]}))
            .await?;
        let drawn = mirror.compose(blank()?, raw)?;
        assert_ne!(drawn, blank()?);
        renderer.set_visible(false).await?;
        assert_eq!(mirror.compose(blank()?, raw)?, blank()?);
        renderer.set_visible(true).await?;
        assert_eq!(mirror.compose(blank()?, raw)?, drawn);
        assert!(mirror.compose(blank()?, FrameEncoding::Jpeg)?.is_jpeg());
        renderer.reset().await?;
        assert_eq!(mirror.compose(blank()?, raw)?, blank()?);
        Ok(())
    }

    #[tokio::test]
    async fn text_mode_accepts_replies_and_rejects_strokes_and_empty_text() -> Result<()> {
        let renderer = text_replies();
        let text = json!({"type":"computer.ink","tool":"text1","text":"Hi","points":[[10,10]]});
        assert!(!renderer.apply(&text).await?.cleared);
        let no_points = json!({"type":"computer.ink","tool":"text1","text":"No coords"});
        assert!(!renderer.apply(&no_points).await?.cleared);
        for clear in [
            json!({"type":"annotations.clear"}),
            json!({"type":"drawing.clear"}),
            json!({"type":"clear"}),
        ] {
            assert!(renderer.apply(&clear).await?.cleared);
        }
        for rejected in [
            json!({"type":"computer.ink","tool":"pen","points":[[10,10],[20,20]]}),
            json!({"type":"computer.ink","tool":"eraser","points":[[10,10]]}),
            json!({"type":"annotations.box","x":0,"y":0,"width":20,"height":20}),
            json!({"type":"computer.ink","tool":"text1","points":[[10,10]]}),
            json!({"type":"computer.ink","tool":"text1","text":"   ","points":[[10,10]]}),
            json!({"type":"computer.ink","tool":"text1","text":"bad\0text","points":[[10,10]]}),
        ] {
            assert!(renderer.apply(&rejected).await.is_err(), "{rejected}");
        }
        Ok(())
    }

    #[test]
    fn window_frames_distinguish_clean_eof_from_malformed_input() -> Result<()> {
        let jpeg = blank()?.into_jpeg_bytes()?;
        let mut packet = (jpeg.len() as u32).to_be_bytes().to_vec();
        packet.extend_from_slice(&jpeg);
        let mut stream = packet.as_slice();
        assert_eq!(
            read_frame(&mut stream)?.expect("first frame").resolution(),
            [540, 1170]
        );
        assert!(read_frame(&mut stream)?.is_none(), "clean EOF returns None");
        // Truncated 1-3 byte length header is an error, not clean EOF.
        assert!(read_frame(&mut &packet[..2]).is_err());
        // Zero length and oversized length are rejected.
        assert!(read_frame(&mut [0u8; 4].as_slice()).is_err());
        assert!(read_frame(&mut [0xff; 8].as_slice()).is_err());
        // Truncated JPEG payload and garbage bytes are rejected.
        assert!(read_frame(&mut &packet[..40]).is_err());
        let mut garbage = 4u32.to_be_bytes().to_vec();
        garbage.extend_from_slice(b"nope");
        assert!(read_frame(&mut garbage.as_slice()).is_err());
        Ok(())
    }

    #[test]
    fn frame_slot_replaces_unrendered_frames_without_queuing() {
        let slot = FrameSlot::default();
        let first = egui::ColorImage::filled([2, 2], egui::Color32::RED);
        let second = egui::ColorImage::filled([2, 2], egui::Color32::BLUE);
        assert!(slot.replace(first));
        assert!(slot.replace(second));
        let taken = slot.take().expect("latest frame");
        assert_eq!(taken.pixels()[0], egui::Color32::BLUE);
        assert!(slot.take().is_none());
        slot.close();
        assert!(!slot.replace(egui::ColorImage::filled([2, 2], egui::Color32::GREEN)));
        assert!(slot.take().is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn window_child_reaps_on_drop_early_exit_and_stuck_pipe() -> Result<()> {
        // 1. Normal shutdown: dropping Mirror closes stdin and reaps the child cleanly.
        let child = crate::process::command("sh")
            .args(["-c", "cat >/dev/null"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let (handle, task) = drive_window(
            child,
            Duration::from_millis(300),
            Duration::from_millis(500),
        )?;
        let (mirror, _) = Mirror::with_window(SCREEN, Some(handle))?;
        let frame = mirror.compose(blank()?, FrameEncoding::NativeRaw)?;
        assert!(frame.is_raw());
        drop(mirror);
        timeout(Duration::from_secs(2), task).await??;

        // 2. User closes window early: task detects exit, reaps child, and compose keeps working.
        let child = crate::process::command("sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let (handle, task) = drive_window(
            child,
            Duration::from_millis(300),
            Duration::from_millis(500),
        )?;
        let (mirror, _) = Mirror::with_window(SCREEN, Some(handle.clone()))?;
        timeout(Duration::from_secs(2), task).await??;
        assert!(handle.frames.is_closed());
        assert!(mirror.compose(blank()?, FrameEncoding::NativeRaw)?.is_raw());
        drop(mirror);

        // 3. Stuck child that never reads stdin and ignores SIGTERM: dropping Mirror cancels
        // the blocked write and kills/reaps it promptly.
        let child = crate::process::command("sh")
            .args(["-c", "trap '' TERM; while :; do sleep 1; done"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let (handle, task) =
            drive_window(child, Duration::from_secs(30), Duration::from_millis(100))?;
        let (mirror, _) = Mirror::with_window(SCREEN, Some(handle.clone()))?;
        // Push a large payload to fill the OS pipe buffer while the child never reads.
        handle
            .frames
            .send_replace(Bytes::from(vec![0xaa; 1024 * 1024]));
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(handle);
        drop(mirror);
        timeout(Duration::from_secs(2), task).await??;

        // 4. Stuck child during an active session: write timeout kills/reaps it without blocking compose.
        let child = crate::process::command("sh")
            .args(["-c", "while :; do sleep 1; done"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let (handle, task) = drive_window(
            child,
            Duration::from_millis(100),
            Duration::from_millis(100),
        )?;
        let (mirror, _) = Mirror::with_window(SCREEN, Some(handle.clone()))?;
        handle
            .frames
            .send_replace(Bytes::from(vec![0xbb; 1024 * 1024]));
        timeout(Duration::from_secs(2), task).await??;
        assert!(handle.frames.is_closed());
        assert!(mirror.compose(blank()?, FrameEncoding::NativeRaw)?.is_raw());
        drop(handle);
        drop(mirror);
        Ok(())
    }
}
