//! Real-time GEDK Workbench screen recorder and live UI automation driver.
//!
//! Runs the real `DeskAppView` Workbench inside `OffscreenRunner` (GPU-rendered via
//! `gedk-renderer`), composites a crisp desktop pointer cursor + click ripple onto every frame,
//! streams raw BGRA frames in real wall-clock time to `ffmpeg` (H.264 MP4), and exposes a
//! JSON-over-Unix-socket control channel so an agent can drive every real Workbench menu,
//! dialog, canvas frame, and rail live on camera.
//!
//! Usage:
//!   workbench_record run --data-dir DIR --workspace DIR --video OUT.mp4 --sock CTL.sock \
//!                        [--width 1600] [--height 900] [--fps 24] [--cache-home DIR]
//!   workbench_record ctl CTL.sock <command> [args...]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static STOP_SIGNAL: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_stop_signal(_sig: libc::c_int) {
    STOP_SIGNAL.store(true, Ordering::SeqCst);
}

fn install_stop_signals() {
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_stop_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
    }
}

use gedk::fix_here::{
    AgentCapabilities, AgentModelSelection, AgentStartRequest, AgentStartResponse,
    AgentThreadSnapshot, AgentThreadSummary, AgentTransport, FixHereMessage,
};
use gedk::offscreen::OffscreenRunner;
use gedk::platform::{key_name_to_keycode, KeyLocation, Modifiers, PlatformEvent, WindowId};
use gedk_workbench::ui::theme::btv_theme;
use gedk_workbench::ui::{bind_desk_keys, DeskAppView};
use gedk_workbench::workbench::surface;

// ============================================================================
// Local Bridge Transport for Build Right Here / Fix Right Here dialogs
// ============================================================================

#[derive(Default)]
struct BridgeThread {
    id: String,
    title: String,
    project_dir: PathBuf,
    status: String,
    messages: Vec<FixHereMessage>,
    run_count: usize,
}

#[derive(Default)]
struct BridgeState {
    next_id: u64,
    active_thread: Option<String>,
    threads: HashMap<String, BridgeThread>,
}

struct LocalBridgeTransport {
    state: Arc<Mutex<BridgeState>>,
}

impl LocalBridgeTransport {
    fn new(state: Arc<Mutex<BridgeState>>) -> Self {
        Self { state }
    }
}

impl AgentTransport for LocalBridgeTransport {
    fn name(&self) -> &str {
        "GEDK Live Agent"
    }

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities {
            full_transcript: true,
            queue_while_busy: true,
            list_threads: true,
            interrupt: true,
            ..Default::default()
        }
    }

    fn start_thread(&self, req: &AgentStartRequest) -> Result<AgentStartResponse, String> {
        let mut st = self.state.lock().map_err(|e| e.to_string())?;
        st.next_id += 1;
        let id = format!("gedk-live-{}", st.next_id);
        let thread = BridgeThread {
            id: id.clone(),
            title: if req.title.is_empty() {
                "Workbench Session".to_owned()
            } else {
                req.title.clone()
            },
            project_dir: req.project_dir.clone(),
            status: "running".to_owned(),
            messages: vec![FixHereMessage::user(req.message.clone())],
            run_count: 1,
        };
        st.threads.insert(id.clone(), thread);
        st.active_thread = Some(id.clone());
        Ok(AgentStartResponse {
            thread_id: id,
            link: None,
            initial_reply: None,
            status: Some("running".to_owned()),
        })
    }

    fn send_message(&self, thread_id: &str, message: &str) -> Result<Option<String>, String> {
        let mut st = self.state.lock().map_err(|e| e.to_string())?;
        if let Some(t) = st.threads.get_mut(thread_id) {
            t.messages.push(FixHereMessage::user(message.to_owned()));
            t.status = "running".to_owned();
            t.run_count += 1;
            st.active_thread = Some(thread_id.to_owned());
            Ok(None)
        } else {
            Err(format!("unknown thread {thread_id}"))
        }
    }

    fn poll_thread(&self, thread_id: &str) -> Result<AgentThreadSnapshot, String> {
        let st = self.state.lock().map_err(|e| e.to_string())?;
        let Some(t) = st.threads.get(thread_id) else {
            return Err(format!("unknown thread {thread_id}"));
        };
        Ok(AgentThreadSnapshot {
            thread_id: t.id.clone(),
            status: t.status.clone(),
            messages: t.messages.clone(),
            title: Some(t.title.clone()),
            model: Some(AgentModelSelection::new("gedk", "live-agent")),
            run_count: t.run_count,
            item_count: t.messages.len(),
            ..Default::default()
        })
    }

    fn list_threads(&self, project_dir: &Path) -> Result<Vec<AgentThreadSummary>, String> {
        let st = self.state.lock().map_err(|e| e.to_string())?;
        let mut out: Vec<AgentThreadSummary> = st
            .threads
            .values()
            .filter(|t| t.project_dir == project_dir || project_dir.as_os_str().is_empty())
            .map(|t| AgentThreadSummary {
                thread_id: t.id.clone(),
                title: t.title.clone(),
                status: t.status.clone(),
                ..Default::default()
            })
            .collect();
        out.sort_by(|a, b| b.thread_id.cmp(&a.thread_id));
        Ok(out)
    }

    fn interrupt_thread(&self, thread_id: &str) -> Result<(), String> {
        let mut st = self.state.lock().map_err(|e| e.to_string())?;
        if let Some(t) = st.threads.get_mut(thread_id) {
            t.status = "completed".to_owned();
        }
        Ok(())
    }
}

// ============================================================================
// Crisp Anti-Aliased Cursor + Click Ripple Compositor (BGRA8)
// ============================================================================

/// 16x22 classic high-contrast desktop pointer bitmap:
/// 0 = transparent, 1 = white outline, 2 = dark fill, 3 = soft drop shadow.
const CURSOR_W: usize = 16;
const CURSOR_H: usize = 22;
#[rustfmt::skip]
const CURSOR_SPRITE: [[u8; CURSOR_W]; CURSOR_H] = [
    [1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
    [1,1,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
    [1,2,1,0,0,0,0,0,0,0,0,0,0,0,0,0],
    [1,2,2,1,0,0,0,0,0,0,0,0,0,0,0,0],
    [1,2,2,2,1,0,0,0,0,0,0,0,0,0,0,0],
    [1,2,2,2,2,1,0,0,0,0,0,0,0,0,0,0],
    [1,2,2,2,2,2,1,0,0,0,0,0,0,0,0,0],
    [1,2,2,2,2,2,2,1,0,0,0,0,0,0,0,0],
    [1,2,2,2,2,2,2,2,1,0,0,0,0,0,0,0],
    [1,2,2,2,2,2,2,2,2,1,0,0,0,0,0,0],
    [1,2,2,2,2,2,2,2,2,2,1,0,0,0,0,0],
    [1,2,2,2,2,2,2,2,2,2,2,1,0,0,0,0],
    [1,2,2,2,2,2,2,1,1,1,1,1,1,0,0,0],
    [1,2,2,2,1,2,2,1,0,0,0,0,0,0,0,0],
    [1,2,2,1,0,1,2,2,1,0,0,0,0,0,0,0],
    [1,2,1,0,0,1,2,2,1,0,0,0,0,0,0,0],
    [1,1,0,0,0,0,1,2,2,1,0,0,0,0,0,0],
    [0,0,0,0,0,0,1,2,2,1,0,0,0,0,0,0],
    [0,0,0,0,0,0,0,1,2,2,1,0,0,0,0,0],
    [0,0,0,0,0,0,0,1,2,2,1,0,0,0,0,0],
    [0,0,0,0,0,0,0,0,1,1,0,0,0,0,0,0],
    [0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
];

#[derive(Clone, Copy)]
struct ClickRipple {
    x: f32,
    y: f32,
    started: Instant,
    right: bool,
}

fn blend_bgra(buf: &mut [u8], w: u32, h: u32, x: i32, y: i32, b: u8, g: u8, r: u8, a: u8) {
    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 || a == 0 {
        return;
    }
    let idx = ((y as u32 * w + x as u32) * 4) as usize;
    if idx + 3 >= buf.len() {
        return;
    }
    if a == 255 {
        buf[idx] = b;
        buf[idx + 1] = g;
        buf[idx + 2] = r;
        buf[idx + 3] = 255;
        return;
    }
    let alpha = a as u32;
    let inv = 255 - alpha;
    buf[idx] = ((b as u32 * alpha + buf[idx] as u32 * inv + 127) / 255) as u8;
    buf[idx + 1] = ((g as u32 * alpha + buf[idx + 1] as u32 * inv + 127) / 255) as u8;
    buf[idx + 2] = ((r as u32 * alpha + buf[idx + 2] as u32 * inv + 127) / 255) as u8;
    buf[idx + 3] = 255;
}

fn composite_cursor_and_ripples(
    buf: &mut [u8],
    w: u32,
    h: u32,
    cx: f32,
    cy: f32,
    ripples: &[ClickRipple],
    now: Instant,
) {
    // 1. Expanding click ripples
    for rip in ripples {
        let t = now.duration_since(rip.started).as_secs_f32() / 0.34;
        if !(0.0..=1.0).contains(&t) {
            continue;
        }
        let radius = 6.0 + t * 22.0;
        let alpha = ((1.0 - t).powf(1.4) * 190.0) as u8;
        let (rb, rg, rr) = if rip.right {
            (0x24u8, 0x9eu8, 0xf5u8) // warm amber for right-click
        } else {
            (0xd4u8, 0xeau8, 0x5eu8) // GEDK mint for left-click
        };
        let min_x = (rip.x - radius - 2.0).floor() as i32;
        let max_x = (rip.x + radius + 2.0).ceil() as i32;
        let min_y = (rip.y - radius - 2.0).floor() as i32;
        let max_y = (rip.y + radius + 2.0).ceil() as i32;
        for py in min_y..=max_y {
            for px in min_x..=max_x {
                let dx = px as f32 - rip.x;
                let dy = py as f32 - rip.y;
                let dist = (dx * dx + dy * dy).sqrt();
                let ring = (dist - radius).abs();
                if ring < 2.1 {
                    let cov = ((2.1 - ring) / 2.1).clamp(0.0, 1.0);
                    let a = (alpha as f32 * cov) as u8;
                    blend_bgra(buf, w, h, px, py, rb, rg, rr, a);
                }
            }
        }
    }

    // 2. Soft cursor drop shadow
    let ix = cx.round() as i32;
    let iy = cy.round() as i32;
    for (sy, row) in CURSOR_SPRITE.iter().enumerate() {
        for (sx, &cell) in row.iter().enumerate() {
            if cell != 0 {
                blend_bgra(buf, w, h, ix + sx as i32 + 2, iy + sy as i32 + 2, 0, 0, 0, 75);
            }
        }
    }
    // 3. Crisp cursor body
    for (sy, row) in CURSOR_SPRITE.iter().enumerate() {
        for (sx, &cell) in row.iter().enumerate() {
            match cell {
                1 => blend_bgra(buf, w, h, ix + sx as i32, iy + sy as i32, 255, 255, 255, 255),
                2 => blend_bgra(buf, w, h, ix + sx as i32, iy + sy as i32, 0x1e, 0x18, 0x14, 255),
                _ => {}
            }
        }
    }
}

// ============================================================================
// Video Pipe (ffmpeg H.264 real-time encoder)
// ============================================================================

struct VideoWriter {
    child: Child,
    stdin: Option<ChildStdin>,
    width: u32,
    height: u32,
    fps: u32,
    started: Instant,
    frames_written: u64,
    scratch: Vec<u8>,
}

impl VideoWriter {
    fn spawn(path: &Path, width: u32, height: u32, fps: u32) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        let size_arg = format!("{width}x{height}");
        let fps_arg = fps.to_string();
        let gop_arg = (fps * 2).to_string();
        let mut child = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "bgra",
                "-s",
                &size_arg,
                "-r",
                &fps_arg,
                "-i",
                "pipe:0",
                "-c:v",
                "libx264",
                "-preset",
                "superfast",
                "-crf",
                "22",
                "-pix_fmt",
                "yuv420p",
                "-g",
                &gop_arg,
                "-movflags",
                "+faststart",
            ])
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("spawn ffmpeg: {e}"))?;
        let stdin = child.stdin.take();
        Ok(Self {
            child,
            stdin,
            width,
            height,
            fps,
            started: Instant::now(),
            frames_written: 0,
            scratch: vec![0u8; (width * height * 4) as usize],
        })
    }

    fn elapsed_secs(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    fn flush_to_wall_clock(
        &mut self,
        base_bgra: &[u8],
        cx: f32,
        cy: f32,
        ripples: &[ClickRipple],
    ) -> Result<(), String> {
        let now = Instant::now();
        let target = (self.started.elapsed().as_secs_f64() * self.fps as f64).floor() as u64 + 1;
        if self.frames_written >= target {
            return Ok(());
        }
        let Some(stdin) = self.stdin.as_mut() else {
            return Ok(());
        };
        let expected_len = (self.width * self.height * 4) as usize;
        if base_bgra.len() != expected_len {
            return Err(format!(
                "frame size mismatch: got {}, expected {expected_len}",
                base_bgra.len()
            ));
        }
        self.scratch.copy_from_slice(base_bgra);
        composite_cursor_and_ripples(&mut self.scratch, self.width, self.height, cx, cy, ripples, now);
        // Write all due frames (cap at 6 per tick so a brief stall catches up cleanly without freezing).
        let due = (target - self.frames_written).min(6);
        for _ in 0..due {
            stdin
                .write_all(&self.scratch)
                .map_err(|e| format!("ffmpeg pipe write: {e}"))?;
            self.frames_written += 1;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(u64, f64), String> {
        let elapsed = self.elapsed_secs();
        let frames = self.frames_written;
        if let Some(mut stdin) = self.stdin.take() {
            let _ = stdin.flush();
        }
        let status = self.child.wait().map_err(|e| format!("wait ffmpeg: {e}"))?;
        if !status.success() {
            return Err(format!("ffmpeg exited with {status}"));
        }
        Ok((frames, elapsed))
    }
}

// ============================================================================
// Live Recorder Session
// ============================================================================

struct RecorderSession {
    runner: OffscreenRunner<DeskAppView>,
    bridge: Arc<Mutex<BridgeState>>,
    video: VideoWriter,
    width: u32,
    height: u32,
    cursor_x: f32,
    cursor_y: f32,
    ripples: Vec<ClickRipple>,
    cached_bgra: Vec<u8>,
    last_render: Instant,
    last_surface_pub: u64,
    force_render: bool,
    stop_requested: bool,
}

impl RecorderSession {
    fn tick_frame(&mut self) -> Result<(), String> {
        self.runner.app.update_entity(&self.runner.root, |desk, cx| {
            desk.poll_background(cx);
        });
        let pub_now = surface::published_count();
        let has_ripple = !self.ripples.is_empty();
        let now = Instant::now();
        self.ripples.retain(|r| now.duration_since(r.started) < Duration::from_millis(360));

        // Re-render when dirty, when a worker publishes a frame, or at least at ~8 Hz for timers/animations.
        let need_render = self.force_render
            || pub_now != self.last_surface_pub
            || self.runner.window.needs_redraw(&self.runner.app)
            || has_ripple
            || now.duration_since(self.last_render) >= Duration::from_millis(120);

        if need_render {
            self.runner.app.update_entity(&self.runner.root, |_, cx| {
                cx.notify();
            });
            self.runner
                .frame([0.07, 0.08, 0.10, 1.0])
                .map_err(|e| format!("render frame: {e}"))?;
            self.cached_bgra.clear();
            self.cached_bgra.extend_from_slice(self.runner.pixels());
            self.last_render = now;
            self.last_surface_pub = pub_now;
            self.force_render = false;
        }
        self.video
            .flush_to_wall_clock(&self.cached_bgra, self.cursor_x, self.cursor_y, &self.ripples)?;
        Ok(())
    }

    fn pump_for(&mut self, dur: Duration) -> Result<(), String> {
        let until = Instant::now() + dur;
        while Instant::now() < until {
            self.tick_frame()?;
            let rem = until.saturating_duration_since(Instant::now());
            std::thread::sleep(rem.min(Duration::from_millis(18)));
        }
        self.tick_frame()
    }

    fn smooth_move_to(&mut self, tx: f32, ty: f32, dur_ms: u64) -> Result<(), String> {
        let sx = self.cursor_x;
        let sy = self.cursor_y;
        let dist = ((tx - sx).powi(2) + (ty - sy).powi(2)).sqrt();
        if dist < 1.5 {
            self.cursor_x = tx;
            self.cursor_y = ty;
            return self.tick_frame();
        }
        let ms = if dur_ms > 0 {
            dur_ms
        } else {
            (180.0 + (dist / 1600.0) * 260.0).clamp(180.0, 440.0) as u64
        };
        let dur = Duration::from_millis(ms);
        let started = Instant::now();
        let mut prev_x = sx;
        let mut prev_y = sy;
        loop {
            let raw_t = (started.elapsed().as_secs_f32() / dur.as_secs_f32()).clamp(0.0, 1.0);
            let ease = raw_t * raw_t * (3.0 - 2.0 * raw_t);
            let nx = sx + (tx - sx) * ease;
            let ny = sy + (ty - sy) * ease;
            self.cursor_x = nx;
            self.cursor_y = ny;
            self.runner.event(&PlatformEvent::PointerMoved {
                window_id: WindowId::PRIMARY,
                x: nx,
                y: ny,
                delta_x: nx - prev_x,
                delta_y: ny - prev_y,
                modifiers: Modifiers::empty(),
            });
            prev_x = nx;
            prev_y = ny;
            self.force_render = true;
            self.tick_frame()?;
            if raw_t >= 1.0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        Ok(())
    }

    fn click_point(
        &mut self,
        x: f32,
        y: f32,
        button: u32,
        double: bool,
        modifiers: Modifiers,
    ) -> Result<(), String> {
        self.smooth_move_to(x, y, 0)?;
        self.pump_for(Duration::from_millis(90))?;
        let clicks = if double { 2 } else { 1 };
        for i in 0..clicks {
            self.ripples.push(ClickRipple {
                x,
                y,
                started: Instant::now(),
                right: button == 2,
            });
            self.runner.event(&PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button,
                pressed: true,
                x,
                y,
                modifiers,
            });
            self.force_render = true;
            self.pump_for(Duration::from_millis(70))?;
            self.runner.event(&PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button,
                pressed: false,
                x,
                y,
                modifiers,
            });
            self.force_render = true;
            if i + 1 < clicks {
                self.pump_for(Duration::from_millis(85))?;
            }
        }
        self.pump_for(Duration::from_millis(180))
    }

    fn drag_points(
        &mut self,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        dur_ms: u64,
    ) -> Result<(), String> {
        self.smooth_move_to(x1, y1, 0)?;
        self.pump_for(Duration::from_millis(70))?;
        self.runner.event(&PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: 1,
            pressed: true,
            x: x1,
            y: y1,
            modifiers: Modifiers::empty(),
        });
        self.force_render = true;
        self.pump_for(Duration::from_millis(60))?;

        let dur = Duration::from_millis(dur_ms.max(120));
        let started = Instant::now();
        let mut prev_x = x1;
        let mut prev_y = y1;
        loop {
            let raw_t = (started.elapsed().as_secs_f32() / dur.as_secs_f32()).clamp(0.0, 1.0);
            let ease = raw_t * raw_t * (3.0 - 2.0 * raw_t);
            let nx = x1 + (x2 - x1) * ease;
            let ny = y1 + (y2 - y1) * ease;
            self.cursor_x = nx;
            self.cursor_y = ny;
            self.runner.event(&PlatformEvent::PointerMoved {
                window_id: WindowId::PRIMARY,
                x: nx,
                y: ny,
                delta_x: nx - prev_x,
                delta_y: ny - prev_y,
                modifiers: Modifiers::empty(),
            });
            prev_x = nx;
            prev_y = ny;
            self.force_render = true;
            self.tick_frame()?;
            if raw_t >= 1.0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        self.runner.event(&PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: 1,
            pressed: false,
            x: x2,
            y: y2,
            modifiers: Modifiers::empty(),
        });
        self.force_render = true;
        self.pump_for(Duration::from_millis(160))
    }

    fn type_text(&mut self, text: &str, char_ms: u64) -> Result<(), String> {
        let delay = Duration::from_millis(char_ms.max(8));
        for ch in text.chars() {
            if ch == '\n' {
                self.send_key("enter", Modifiers::empty())?;
            } else {
                self.runner.event(&PlatformEvent::TextInput {
                    window_id: WindowId::PRIMARY,
                    text: ch.to_string(),
                });
                self.force_render = true;
                self.pump_for(delay)?;
            }
        }
        self.pump_for(Duration::from_millis(120))
    }

    fn send_key(&mut self, key_name: &str, modifiers: Modifiers) -> Result<(), String> {
        let lower = key_name.to_ascii_lowercase();
        let keycode = key_name_to_keycode(&lower)
            .ok_or_else(|| format!("unknown key name: {key_name}"))?;
        let unicode = if lower.chars().count() == 1 && modifiers.is_empty() {
            lower.chars().next()
        } else {
            None
        };
        self.runner.event(&PlatformEvent::Key {
            window_id: WindowId::PRIMARY,
            keycode,
            physical_keycode: keycode,
            unicode,
            location: KeyLocation::Unspecified,
            pressed: true,
            echo: false,
            modifiers,
        });
        self.force_render = true;
        self.pump_for(Duration::from_millis(45))?;
        self.runner.event(&PlatformEvent::Key {
            window_id: WindowId::PRIMARY,
            keycode,
            physical_keycode: keycode,
            unicode: None,
            location: KeyLocation::Unspecified,
            pressed: false,
            echo: false,
            modifiers,
        });
        self.force_render = true;
        self.pump_for(Duration::from_millis(100))
    }

    fn find_a11y_bounds(&self, name: &str, contains: bool) -> Option<(f32, f32, String)> {
        let needle = name.to_ascii_lowercase();
        // Exact match first, then optional substring match.
        let specs = self.runner.window.accessibility_specs();
        if let Some(s) = specs
            .iter()
            .find(|s| !s.hidden && s.name.as_deref().is_some_and(|n| n == name))
        {
            let cx = s.bounds.origin.x.0 + s.bounds.size.width.0 * 0.5;
            let cy = s.bounds.origin.y.0 + s.bounds.size.height.0 * 0.5;
            return Some((cx, cy, s.name.clone().unwrap_or_default()));
        }
        if contains {
            if let Some(s) = specs.iter().find(|s| {
                !s.hidden
                    && s.name
                        .as_deref()
                        .is_some_and(|n| n.to_ascii_lowercase().contains(&needle))
            }) {
                let cx = s.bounds.origin.x.0 + s.bounds.size.width.0 * 0.5;
                let cy = s.bounds.origin.y.0 + s.bounds.size.height.0 * 0.5;
                return Some((cx, cy, s.name.clone().unwrap_or_default()));
            }
        }
        None
    }

    fn status_json(&self) -> serde_json::Value {
        let wb_json = self
            .runner
            .root
            .read(&self.runner.app)
            .workbench()
            .map(|wb| wb.read(&self.runner.app).live_status_json(&self.runner.window, &self.runner.app))
            .unwrap_or_else(|| serde_json::json!({}));
        serde_json::json!({
            "ok": true,
            "elapsed_sec": (self.video.elapsed_secs() * 100.0).round() / 100.0,
            "frames_written": self.video.frames_written,
            "cursor": [self.cursor_x, self.cursor_y],
            "workbench": wb_json,
        })
    }

    fn frame_info_for(&self, pkg: &str) -> Option<serde_json::Value> {
        let wb = self.runner.root.read(&self.runner.app).workbench()?;
        let frames = wb
            .read(&self.runner.app)
            .visible_frame_screen_info(&self.runner.window);
        frames
            .into_iter()
            .find(|f| f.get("package").and_then(|v| v.as_str()) == Some(pkg))
    }

    fn write_screenshot(&mut self, path: &Path) -> Result<(), String> {
        self.force_render = true;
        self.tick_frame()?;
        let mut bgra = self.cached_bgra.clone();
        composite_cursor_and_ripples(
            &mut bgra,
            self.width,
            self.height,
            self.cursor_x,
            self.cursor_y,
            &self.ripples,
            Instant::now(),
        );
        for px in bgra.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let png = gedk_workbench::workbench::png::encode_rgba(self.width, self.height, &bgra);
        std::fs::write(path, png).map_err(|e| format!("write {}: {e}", path.display()))
    }

    fn handle_command(&mut self, req: serde_json::Value) -> serde_json::Value {
        let cmd = req.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
        match cmd {
            "status" => self.status_json(),
            "a11y" => {
                let filter = req.get("filter").and_then(|v| v.as_str()).map(|s| s.to_ascii_lowercase());
                let nodes: Vec<serde_json::Value> = self
                    .runner
                    .window
                    .accessibility_specs()
                    .iter()
                    .filter(|s| !s.hidden)
                    .filter(|s| {
                        let Some(f) = filter.as_deref() else {
                            return true;
                        };
                        s.name
                            .as_deref()
                            .is_some_and(|n| n.to_ascii_lowercase().contains(f))
                    })
                    .map(|s| {
                        serde_json::json!({
                            "name": s.name,
                            "role": format!("{:?}", s.role),
                            "x": s.bounds.origin.x.0.round(),
                            "y": s.bounds.origin.y.0.round(),
                            "w": s.bounds.size.width.0.round(),
                            "h": s.bounds.size.height.0.round(),
                        })
                    })
                    .collect();
                serde_json::json!({ "ok": true, "count": nodes.len(), "nodes": nodes })
            }
            "click-name" => {
                let name = req.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let contains = req.get("contains").and_then(|v| v.as_bool()).unwrap_or(false);
                let right = req.get("right").and_then(|v| v.as_bool()).unwrap_or(false);
                let double = req.get("double").and_then(|v| v.as_bool()).unwrap_or(false);
                let mods = parse_mods(&req);
                let Some((x, y, matched)) = self.find_a11y_bounds(name, contains) else {
                    return serde_json::json!({ "ok": false, "error": format!("a11y node not found: {name}") });
                };
                match self.click_point(x, y, if right { 2 } else { 1 }, double, mods) {
                    Ok(()) => serde_json::json!({ "ok": true, "matched": matched, "at": [x, y], "elapsed_sec": self.video.elapsed_secs() }),
                    Err(e) => serde_json::json!({ "ok": false, "error": e }),
                }
            }
            "hover-name" => {
                let name = req.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let contains = req.get("contains").and_then(|v| v.as_bool()).unwrap_or(false);
                let Some((x, y, matched)) = self.find_a11y_bounds(name, contains) else {
                    return serde_json::json!({ "ok": false, "error": format!("a11y node not found: {name}") });
                };
                match self.smooth_move_to(x, y, 0).and_then(|_| self.pump_for(Duration::from_millis(200))) {
                    Ok(()) => serde_json::json!({ "ok": true, "matched": matched, "at": [x, y] }),
                    Err(e) => serde_json::json!({ "ok": false, "error": e }),
                }
            }
            "click-at" => {
                let x = req.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let y = req.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let right = req.get("right").and_then(|v| v.as_bool()).unwrap_or(false);
                let double = req.get("double").and_then(|v| v.as_bool()).unwrap_or(false);
                let mods = parse_mods(&req);
                match self.click_point(x, y, if right { 2 } else { 1 }, double, mods) {
                    Ok(()) => serde_json::json!({ "ok": true, "at": [x, y], "elapsed_sec": self.video.elapsed_secs() }),
                    Err(e) => serde_json::json!({ "ok": false, "error": e }),
                }
            }
            "click-in-frame" => {
                let pkg = req.get("pkg").and_then(|v| v.as_str()).unwrap_or("");
                let lx = req.get("lx").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let ly = req.get("ly").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let right = req.get("right").and_then(|v| v.as_bool()).unwrap_or(false);
                let double = req.get("double").and_then(|v| v.as_bool()).unwrap_or(false);
                let mods = parse_mods(&req);
                let Some(info) = self.frame_info_for(pkg) else {
                    return serde_json::json!({ "ok": false, "error": format!("frame not visible: {pkg}") });
                };
                let rect = info["content_rect"].as_array().cloned().unwrap_or_default();
                let lw = info["logical_w"].as_f64().unwrap_or(800.0) as f32;
                let lh = info["logical_h"].as_f64().unwrap_or(600.0) as f32;
                let rx = rect[0].as_f64().unwrap_or(0.0) as f32;
                let ry = rect[1].as_f64().unwrap_or(0.0) as f32;
                let rw = rect[2].as_f64().unwrap_or(800.0) as f32;
                let rh = rect[3].as_f64().unwrap_or(600.0) as f32;
                let sx = rx + (lx / lw) * rw;
                let sy = ry + (ly / lh) * rh;
                match self.click_point(sx, sy, if right { 2 } else { 1 }, double, mods) {
                    Ok(()) => serde_json::json!({ "ok": true, "pkg": pkg, "logical": [lx, ly], "screen": [sx, sy], "elapsed_sec": self.video.elapsed_secs() }),
                    Err(e) => serde_json::json!({ "ok": false, "error": e }),
                }
            }
            "right-click-frame-title" => {
                let pkg = req.get("pkg").and_then(|v| v.as_str()).unwrap_or("");
                let Some(info) = self.frame_info_for(pkg) else {
                    return serde_json::json!({ "ok": false, "error": format!("frame not visible: {pkg}") });
                };
                let rect = info["title_rect"].as_array().cloned().unwrap_or_default();
                let sx = rect[0].as_f64().unwrap_or(0.0) as f32 + (rect[2].as_f64().unwrap_or(160.0) as f32 * 0.25).clamp(24.0, 120.0);
                let sy = rect[1].as_f64().unwrap_or(0.0) as f32 + rect[3].as_f64().unwrap_or(24.0) as f32 * 0.5;
                match self.click_point(sx, sy, 2, false, Modifiers::empty()) {
                    Ok(()) => serde_json::json!({ "ok": true, "pkg": pkg, "screen": [sx, sy] }),
                    Err(e) => serde_json::json!({ "ok": false, "error": e }),
                }
            }
            "move-to" => {
                let x = req.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let y = req.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let ms = req.get("ms").and_then(|v| v.as_u64()).unwrap_or(0);
                match self.smooth_move_to(x, y, ms) {
                    Ok(()) => serde_json::json!({ "ok": true, "at": [x, y] }),
                    Err(e) => serde_json::json!({ "ok": false, "error": e }),
                }
            }
            "drag" => {
                let x1 = req.get("x1").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let y1 = req.get("y1").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let x2 = req.get("x2").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let y2 = req.get("y2").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let ms = req.get("ms").and_then(|v| v.as_u64()).unwrap_or(500);
                match self.drag_points(x1, y1, x2, y2, ms) {
                    Ok(()) => serde_json::json!({ "ok": true, "elapsed_sec": self.video.elapsed_secs() }),
                    Err(e) => serde_json::json!({ "ok": false, "error": e }),
                }
            }
            "scroll-at" => {
                let x = req.get("x").and_then(|v| v.as_f64()).unwrap_or(600.0) as f32;
                let y = req.get("y").and_then(|v| v.as_f64()).unwrap_or(450.0) as f32;
                let dx = req.get("dx").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let dy = req.get("dy").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let steps = req.get("steps").and_then(|v| v.as_u64()).unwrap_or(6).max(1);
                if let Err(e) = self.smooth_move_to(x, y, 220) {
                    return serde_json::json!({ "ok": false, "error": e });
                }
                for _ in 0..steps {
                    self.runner.event(&PlatformEvent::PointerScroll {
                        window_id: WindowId::PRIMARY,
                        delta_x: dx / steps as f32,
                        delta_y: dy / steps as f32,
                        x,
                        y,
                        modifiers: Modifiers::empty(),
                    });
                    self.force_render = true;
                    if let Err(e) = self.pump_for(Duration::from_millis(55)) {
                        return serde_json::json!({ "ok": false, "error": e });
                    }
                }
                serde_json::json!({ "ok": true, "elapsed_sec": self.video.elapsed_secs() })
            }
            "type" => {
                let text = req.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let char_ms = req.get("char_ms").and_then(|v| v.as_u64()).unwrap_or(28);
                match self.type_text(text, char_ms) {
                    Ok(()) => serde_json::json!({ "ok": true, "chars": text.chars().count(), "elapsed_sec": self.video.elapsed_secs() }),
                    Err(e) => serde_json::json!({ "ok": false, "error": e }),
                }
            }
            "key" => {
                let key = req.get("key").and_then(|v| v.as_str()).unwrap_or("");
                let mods = parse_mods(&req);
                match self.send_key(key, mods) {
                    Ok(()) => serde_json::json!({ "ok": true, "key": key, "elapsed_sec": self.video.elapsed_secs() }),
                    Err(e) => serde_json::json!({ "ok": false, "error": e }),
                }
            }
            "wait" => {
                let secs = req.get("secs").and_then(|v| v.as_f64()).unwrap_or(1.0).clamp(0.05, 120.0);
                match self.pump_for(Duration::from_secs_f64(secs)) {
                    Ok(()) => serde_json::json!({ "ok": true, "elapsed_sec": self.video.elapsed_secs() }),
                    Err(e) => serde_json::json!({ "ok": false, "error": e }),
                }
            }
            "wait-running" => {
                let pkg = req.get("pkg").and_then(|v| v.as_str()).map(str::to_owned);
                let timeout = req.get("timeout").and_then(|v| v.as_f64()).unwrap_or(180.0);
                let after_reloads = req.get("after_reloads").and_then(|v| v.as_u64());
                let after_pub = req.get("after_pub").and_then(|v| v.as_u64());
                let deadline = Instant::now() + Duration::from_secs_f64(timeout);
                loop {
                    if let Err(e) = self.tick_frame() {
                        return serde_json::json!({ "ok": false, "error": e });
                    }
                    let st = self.status_json();
                    let wb = &st["workbench"];
                    let opened_ok = pkg
                        .as_deref()
                        .is_none_or(|p| wb["opened"].as_str() == Some(p));
                    let has_frame = wb["surface_has_frame"].as_bool().unwrap_or(false);
                    let pub_ok = after_pub
                        .is_none_or(|n| wb["surface_published"].as_u64().unwrap_or(0) > n);
                    let reloads_ok = after_reloads
                        .is_none_or(|n| wb["reloads"].as_u64().unwrap_or(0) > n);
                    let build_running = wb["build_running"].as_bool().unwrap_or(false);
                    let run_state = wb["run_state"].as_str().unwrap_or("");
                    let err_count = wb["error_count"].as_u64().unwrap_or(0);
                    let notice = wb["notice"].as_str().unwrap_or("");
                    if opened_ok && !build_running && err_count > 0 && notice.contains("Build failed") {
                        return serde_json::json!({
                            "ok": false,
                            "build_failed": true,
                            "error_count": err_count,
                            "diagnostics": wb["diagnostics"],
                            "elapsed_sec": self.video.elapsed_secs(),
                        });
                    }
                    if opened_ok
                        && has_frame
                        && pub_ok
                        && reloads_ok
                        && !build_running
                        && run_state == "Running"
                    {
                        let _ = self.pump_for(Duration::from_millis(450));
                        return self.status_json();
                    }
                    if Instant::now() >= deadline {
                        return serde_json::json!({
                            "ok": false,
                            "error": "timed out waiting for running frame",
                            "status": st,
                        });
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            "wait-frames" => {
                let min_count = req.get("count").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                let timeout = req.get("timeout").and_then(|v| v.as_f64()).unwrap_or(60.0);
                let deadline = Instant::now() + Duration::from_secs_f64(timeout);
                loop {
                    if let Err(e) = self.tick_frame() {
                        return serde_json::json!({ "ok": false, "error": e });
                    }
                    let st = self.status_json();
                    let n = st["workbench"]["frames"]
                        .as_array()
                        .map(|a| a.len())
                        .unwrap_or(0);
                    if n >= min_count {
                        let _ = self.pump_for(Duration::from_millis(250));
                        return self.status_json();
                    }
                    if Instant::now() >= deadline {
                        return serde_json::json!({
                            "ok": false,
                            "error": format!("timed out waiting for {min_count} frames (have {n})"),
                            "status": st,
                        });
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
            "rediscover" => {
                let ws = PathBuf::from(req.get("path").and_then(|v| v.as_str()).unwrap_or(""));
                let started = if let Some(wb) = self.runner.root.read(&self.runner.app).workbench() {
                    self.runner.app.update_entity(&wb, |wb, _| wb.rediscover_workspace(&ws))
                } else {
                    false
                };
                let _ = self.pump_for(Duration::from_millis(300));
                serde_json::json!({ "ok": true, "started": started, "elapsed_sec": self.video.elapsed_secs() })
            }
            "agent-say" => {
                let text = req.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let done = req.get("done").and_then(|v| v.as_bool()).unwrap_or(false);
                if let Ok(mut st) = self.bridge.lock() {
                    if let Some(tid) = st.active_thread.clone() {
                        if let Some(t) = st.threads.get_mut(&tid) {
                            if !text.is_empty() {
                                t.messages.push(FixHereMessage::agent(text.to_owned()));
                            }
                            t.status = if done { "completed" } else { "running" }.to_owned();
                        }
                    }
                }
                let _ = self.pump_for(Duration::from_millis(350));
                serde_json::json!({ "ok": true, "done": done, "elapsed_sec": self.video.elapsed_secs() })
            }
            "screenshot" => {
                let out = PathBuf::from(req.get("path").and_then(|v| v.as_str()).unwrap_or("shot.png"));
                match self.write_screenshot(&out) {
                    Ok(()) => serde_json::json!({ "ok": true, "path": out.display().to_string(), "elapsed_sec": self.video.elapsed_secs() }),
                    Err(e) => serde_json::json!({ "ok": false, "error": e }),
                }
            }
            "stop" => {
                self.stop_requested = true;
                serde_json::json!({ "ok": true, "elapsed_sec": self.video.elapsed_secs(), "frames_written": self.video.frames_written })
            }
            other => serde_json::json!({ "ok": false, "error": format!("unknown cmd: {other}") }),
        }
    }
}

fn parse_mods(req: &serde_json::Value) -> Modifiers {
    let mut m = Modifiers::empty();
    if req.get("shift").and_then(|v| v.as_bool()).unwrap_or(false) {
        m |= Modifiers::SHIFT;
    }
    if req.get("ctrl").and_then(|v| v.as_bool()).unwrap_or(false) {
        m |= Modifiers::CTRL;
    }
    if req.get("alt").and_then(|v| v.as_bool()).unwrap_or(false) {
        m |= Modifiers::ALT;
    }
    m
}

// ============================================================================
// Server & Client Entry Points
// ============================================================================

fn run_server(args: &[String]) {
    let mut data_dir: Option<PathBuf> = None;
    let mut workspace: Option<PathBuf> = None;
    let mut video_path: Option<PathBuf> = None;
    let mut sock_path: Option<PathBuf> = None;
    let mut cache_home: Option<PathBuf> = None;
    let mut width: u32 = 1600;
    let mut height: u32 = 900;
    let mut fps: u32 = 24;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--data-dir" => {
                i += 1;
                data_dir = args.get(i).map(PathBuf::from);
            }
            "--workspace" => {
                i += 1;
                workspace = args.get(i).map(PathBuf::from);
            }
            "--video" => {
                i += 1;
                video_path = args.get(i).map(PathBuf::from);
            }
            "--sock" => {
                i += 1;
                sock_path = args.get(i).map(PathBuf::from);
            }
            "--cache-home" => {
                i += 1;
                cache_home = args.get(i).map(PathBuf::from);
            }
            "--width" => {
                i += 1;
                width = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(1600);
            }
            "--height" => {
                i += 1;
                height = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(900);
            }
            "--fps" => {
                i += 1;
                fps = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(24);
            }
            other => {
                eprintln!("unknown run arg: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }

    let data_dir = data_dir.expect("--data-dir required");
    let workspace = workspace.expect("--workspace required");
    let video_path = video_path.expect("--video required");
    let sock_path = sock_path.expect("--sock required");

    std::fs::create_dir_all(&data_dir).expect("create data dir");
    std::fs::create_dir_all(&workspace).expect("create workspace dir");
    if let Some(ch) = &cache_home {
        std::fs::create_dir_all(ch).expect("create cache home");
        // SAFETY: single-threaded before Workbench spawns any worker threads.
        unsafe { std::env::set_var("XDG_CACHE_HOME", ch) };
    }
    if let Some(parent) = sock_path.parent() {
        std::fs::create_dir_all(parent).expect("create sock parent");
    }
    let _ = std::fs::remove_file(&sock_path);

    let bridge = Arc::new(Mutex::new(BridgeState::default()));
    let transport: Arc<dyn AgentTransport> = Arc::new(LocalBridgeTransport::new(Arc::clone(&bridge)));

    let mut runner = OffscreenRunner::new((width, height), 1.0, |app, _| {
        gedk_workbench::ui::css::install_desk_fonts(app);
        app.set_theme(btv_theme(true, false));
        bind_desk_keys(app);
        app.new_entity(|cx| {
            let mut desk = DeskAppView::new_headless(cx);
            desk.set_agent_transport(Arc::clone(&transport), cx);
            desk.set_workbench_data_dir(data_dir.clone());
            desk.set_workbench_default_workspace(workspace.clone());
            desk
        })
    })
    .expect("create OffscreenRunner");

    runner.app.update_entity(&runner.root, |desk, cx| {
        desk.open_workbench(cx);
    });

    let listener = UnixListener::bind(&sock_path).expect("bind control socket");
    listener
        .set_nonblocking(true)
        .expect("set nonblocking socket");

    let video = VideoWriter::spawn(&video_path, width, height, fps).expect("spawn ffmpeg");
    let mut session = RecorderSession {
        runner,
        bridge,
        video,
        width,
        height,
        cursor_x: width as f32 * 0.5,
        cursor_y: height as f32 * 0.45,
        ripples: Vec::new(),
        cached_bgra: vec![0u8; (width * height * 4) as usize],
        last_render: Instant::now() - Duration::from_secs(1),
        last_surface_pub: 0,
        force_render: true,
        stop_requested: false,
    };

    install_stop_signals();
    session.tick_frame().expect("initial frame");
    eprintln!(
        "workbench_record READY sock={} video={} size={}x{}@{}fps",
        sock_path.display(),
        video_path.display(),
        width,
        height,
        fps
    );

    while !session.stop_requested && !STOP_SIGNAL.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() && !line.trim().is_empty() {
                    let resp = match serde_json::from_str::<serde_json::Value>(&line) {
                        Ok(req) => session.handle_command(req),
                        Err(e) => serde_json::json!({ "ok": false, "error": format!("bad json: {e}") }),
                    };
                    let mut writer = stream;
                    let _ = writeln!(writer, "{resp}");
                    let _ = writer.flush();
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => {
                eprintln!("accept error: {e}");
            }
        }
        if let Err(e) = session.tick_frame() {
            eprintln!("tick error: {e}");
            break;
        }
        std::thread::sleep(Duration::from_millis(16));
    }

    // Final settle + clean Workbench shutdown (reaps workers & BEAM nodes).
    let _ = session.pump_for(Duration::from_millis(400));
    session
        .runner
        .app
        .update_entity(&session.runner.root, |desk, cx| desk.shutdown(cx));
    let _ = std::fs::remove_file(&sock_path);
    match session.video.finish() {
        Ok((frames, secs)) => {
            eprintln!(
                "workbench_record DONE video={} frames={} duration={:.2}s",
                video_path.display(),
                frames,
                secs
            );
        }
        Err(e) => {
            eprintln!("workbench_record FFMPEG ERROR: {e}");
            std::process::exit(1);
        }
    }
}

fn run_ctl(args: &[String]) {
    if args.len() < 2 {
        eprintln!("usage: workbench_record ctl <sock> <cmd> [args...]");
        std::process::exit(2);
    }
    let sock = &args[0];
    let cmd = args[1].as_str();
    let rest = &args[2..];

    let has_flag = |f: &str| rest.iter().any(|a| a == f);
    let get_opt = |f: &str| -> Option<String> {
        rest.iter()
            .position(|a| a == f)
            .and_then(|idx| rest.get(idx + 1))
            .cloned()
    };
    let positional: Vec<&str> = {
        let mut out = Vec::new();
        let mut idx = 0;
        let value_flags = [
            "--filter",
            "--ms",
            "--steps",
            "--char-ms",
            "--pkg",
            "--timeout",
            "--after-reloads",
            "--after-pub",
        ];
        while idx < rest.len() {
            if value_flags.contains(&rest[idx].as_str()) {
                idx += 2;
            } else if rest[idx].starts_with("--") {
                idx += 1;
            } else {
                out.push(rest[idx].as_str());
                idx += 1;
            }
        }
        out
    };

    let req = match cmd {
        "status" => serde_json::json!({ "cmd": "status" }),
        "stop" => serde_json::json!({ "cmd": "stop" }),
        "a11y" => serde_json::json!({ "cmd": "a11y", "filter": get_opt("--filter") }),
        "click-name" => serde_json::json!({
            "cmd": "click-name",
            "name": positional.first().copied().unwrap_or(""),
            "contains": has_flag("--contains"),
            "right": has_flag("--right"),
            "double": has_flag("--double"),
            "shift": has_flag("--shift"),
            "ctrl": has_flag("--ctrl"),
            "alt": has_flag("--alt"),
        }),
        "hover-name" => serde_json::json!({
            "cmd": "hover-name",
            "name": positional.first().copied().unwrap_or(""),
            "contains": has_flag("--contains"),
        }),
        "click-at" => serde_json::json!({
            "cmd": "click-at",
            "x": positional.first().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
            "y": positional.get(1).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
            "right": has_flag("--right"),
            "double": has_flag("--double"),
            "shift": has_flag("--shift"),
            "ctrl": has_flag("--ctrl"),
            "alt": has_flag("--alt"),
        }),
        "click-in-frame" => serde_json::json!({
            "cmd": "click-in-frame",
            "pkg": positional.first().copied().unwrap_or(""),
            "lx": positional.get(1).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
            "ly": positional.get(2).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
            "right": has_flag("--right"),
            "double": has_flag("--double"),
            "shift": has_flag("--shift"),
            "ctrl": has_flag("--ctrl"),
            "alt": has_flag("--alt"),
        }),
        "right-click-frame-title" => serde_json::json!({
            "cmd": "right-click-frame-title",
            "pkg": positional.first().copied().unwrap_or(""),
        }),
        "move-to" => serde_json::json!({
            "cmd": "move-to",
            "x": positional.first().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
            "y": positional.get(1).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
            "ms": get_opt("--ms").and_then(|s| s.parse::<u64>().ok()).unwrap_or(0),
        }),
        "drag" => serde_json::json!({
            "cmd": "drag",
            "x1": positional.first().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
            "y1": positional.get(1).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
            "x2": positional.get(2).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
            "y2": positional.get(3).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
            "ms": get_opt("--ms").and_then(|s| s.parse::<u64>().ok()).unwrap_or(500),
        }),
        "scroll-at" => serde_json::json!({
            "cmd": "scroll-at",
            "x": positional.first().and_then(|s| s.parse::<f64>().ok()).unwrap_or(600.0),
            "y": positional.get(1).and_then(|s| s.parse::<f64>().ok()).unwrap_or(450.0),
            "dx": positional.get(2).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
            "dy": positional.get(3).and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
            "steps": get_opt("--steps").and_then(|s| s.parse::<u64>().ok()).unwrap_or(6),
        }),
        "type" => serde_json::json!({
            "cmd": "type",
            "text": positional.join(" "),
            "char_ms": get_opt("--char-ms").and_then(|s| s.parse::<u64>().ok()).unwrap_or(28),
        }),
        "key" => serde_json::json!({
            "cmd": "key",
            "key": positional.first().copied().unwrap_or(""),
            "shift": has_flag("--shift"),
            "ctrl": has_flag("--ctrl"),
            "alt": has_flag("--alt"),
        }),
        "wait" => serde_json::json!({
            "cmd": "wait",
            "secs": positional.first().and_then(|s| s.parse::<f64>().ok()).unwrap_or(1.0),
        }),
        "wait-running" => serde_json::json!({
            "cmd": "wait-running",
            "pkg": get_opt("--pkg"),
            "timeout": get_opt("--timeout").and_then(|s| s.parse::<f64>().ok()).unwrap_or(180.0),
            "after_reloads": get_opt("--after-reloads").and_then(|s| s.parse::<u64>().ok()),
            "after_pub": get_opt("--after-pub").and_then(|s| s.parse::<u64>().ok()),
        }),
        "wait-frames" => serde_json::json!({
            "cmd": "wait-frames",
            "count": positional.first().and_then(|s| s.parse::<u64>().ok()).unwrap_or(1),
            "timeout": get_opt("--timeout").and_then(|s| s.parse::<f64>().ok()).unwrap_or(60.0),
        }),
        "rediscover" => serde_json::json!({
            "cmd": "rediscover",
            "path": positional.first().copied().unwrap_or(""),
        }),
        "agent-say" => serde_json::json!({
            "cmd": "agent-say",
            "text": positional.join(" "),
            "done": has_flag("--done"),
        }),
        "screenshot" => serde_json::json!({
            "cmd": "screenshot",
            "path": positional.first().copied().unwrap_or("shot.png"),
        }),
        other => {
            eprintln!("unknown ctl command: {other}");
            std::process::exit(2);
        }
    };

    let mut stream = UnixStream::connect(sock).unwrap_or_else(|e| {
        eprintln!("connect {sock}: {e}");
        std::process::exit(1);
    });
    stream
        .set_read_timeout(Some(Duration::from_secs(240)))
        .expect("set timeout");
    writeln!(stream, "{req}").expect("write request");
    stream.flush().expect("flush");
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).expect("read response");
    print!("{line}");
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
        if v.get("ok").and_then(|b| b.as_bool()) == Some(false) {
            std::process::exit(1);
        }
    }
}

fn main() {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == gedk_workbench::workbench::wire::WORKER_FLAG)
    {
        gedk_workbench::workbench::worker::run();
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("run") => run_server(&args[1..]),
        Some("ctl") => run_ctl(&args[1..]),
        _ => {
            eprintln!("usage: workbench_record <run|ctl> ...");
            std::process::exit(2);
        }
    }
}
