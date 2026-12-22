//! Native `gedk` host shell for the Garden of Eden Development Kit (`gedk`).
//!
//! Owns `PlatformApp`, `Renderer2D`, the live OS window, POSIX `SIGINT`/`SIGTERM`/`SIGUSR1`
//! handlers, and Fix-Right-Here `exec` restarts, while driving the standalone Workbench UI behind
//! [`gedk_workbench::hot_session::HotDeskHost`] so UI edits hot-reload live.

use std::cell::RefCell;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gedk::platform::{
    AccessibilityMode, Backend, PlatformApp, PlatformConfig, PlatformEvent, PrimaryWindowMode,
    WindowId,
};
use gedk::renderer::Renderer2D;

use gedk_workbench::config::{AppConfig, CliAction};
use gedk_workbench::hot_session::{HostWindowSpec, HotDeskHost, HotSwapError};

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);
static TELEMETRY_DUMP_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_posix_signal(_sig: libc::c_int) {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
}

extern "C" fn handle_usr1_signal(_sig: libc::c_int) {
    TELEMETRY_DUMP_REQUESTED.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_posix_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());

        let mut usr1: libc::sigaction = std::mem::zeroed();
        usr1.sa_sigaction = handle_usr1_signal as *const () as usize;
        libc::sigemptyset(&mut usr1.sa_mask);
        usr1.sa_flags = 0;
        libc::sigaction(libc::SIGUSR1, &usr1, std::ptr::null_mut());
    }
}

const MIN_WINDOW: (u32, u32) = (668, 200);

fn main() -> ExitCode {
    // A Workbench module worker must touch none of the host's state, so it branches off first.
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(gedk_workbench::workbench::wire::WORKER_FLAG))
    {
        gedk_workbench::workbench::worker::run();
    }

    let config = match AppConfig::from_env_and_args(std::env::args()) {
        Ok(CliAction::Run(cfg)) => cfg,
        Ok(CliAction::Help(text)) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Ok(CliAction::Version(text)) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Err(err) => {
            eprintln!("gedk: {err}");
            return ExitCode::from(2);
        }
    };

    install_signal_handlers();

    let metrics_enabled = config.metrics_enabled;

    let platform = match PlatformApp::new(PlatformConfig {
        backend: Backend::Auto,
        accessibility_mode: AccessibilityMode::Auto,
        primary_window_mode: PrimaryWindowMode::Standard,
        app_id: Some("codes.t3.Gedk".to_string()),
        title: "Garden of Eden Development Kit".to_string(),
        width: 1420,
        height: 900,
        resizable: true,
        ..Default::default()
    }) {
        Ok(p) => Rc::new(RefCell::new(p)),
        Err(err) => {
            eprintln!("gedk: failed to initialize gedk platform: {err}");
            return ExitCode::FAILURE;
        }
    };

    let (mut renderer, appearance, a11y_prefs) = {
        let p = platform.borrow();
        let _ = p.set_window_min_size(WindowId::PRIMARY, MIN_WINDOW.0, MIN_WINDOW.1);
        let renderer = if p.active_backend() == Backend::Headless {
            None
        } else {
            match Renderer2D::new(&p) {
                Ok(r) => Some(r),
                Err(err) => {
                    eprintln!("gedk: failed to initialize GPU renderer: {err}");
                    return ExitCode::FAILURE;
                }
            }
        };
        let appearance = p.appearance().unwrap_or_default();
        let a11y_prefs = p.accessibility_preferences().unwrap_or_default();
        (renderer, appearance, a11y_prefs)
    };

    let initial_snapshot = HotDeskHost::take_restart_snapshot(&config.data_dir);
    let mut host = match HotDeskHost::start(
        &platform,
        &config,
        initial_snapshot,
        appearance,
        a11y_prefs,
    ) {
        Ok(h) => h,
        Err(err) => {
            eprintln!("gedk: {err}");
            return ExitCode::FAILURE;
        }
    };

    let mut current_appearance = appearance;
    let current_a11y_prefs = a11y_prefs;

    let metrics = platform
        .borrow()
        .window_metrics(WindowId::PRIMARY)
        .unwrap_or(gedk::platform::WindowMetrics::new(
            (1420, 900),
            (1420, 900),
            1.0,
        ));
    let mut window_spec = HostWindowSpec {
        window_id: WindowId::PRIMARY,
        width: metrics.logical_size.0 as f32,
        height: metrics.logical_size.1 as f32,
        scale_factor: metrics.scale_factor,
    };
    host.set_window(Some(window_spec), current_appearance, current_a11y_prefs);

    let mut restart_cmd: Option<Vec<String>> = None;
    let mut frames = 0u64;
    let mut waits = 0u64;
    let mut last_telemetry_write = Instant::now() - Duration::from_secs(10);
    let mut last_telemetry_frame = u64::MAX;

    loop {
        if SHUTDOWN_REQUESTED.load(Ordering::SeqCst) {
            break;
        }

        let t_poll = Instant::now();
        let events = match platform.borrow_mut().poll_platform_events() {
            Ok(ev) => ev,
            Err(err) => {
                eprintln!("gedk: platform event poll error: {err}");
                break;
            }
        };

        let mut close_requested = false;
        for event in events {
            match &event {
                PlatformEvent::AppearanceChanged { appearance: next } => {
                    current_appearance = *next;
                }
                PlatformEvent::WindowResized {
                    window_id,
                    logical_size,
                    scale_factor,
                    ..
                } if window_spec.window_id == *window_id => {
                    window_spec.width = logical_size.0 as f32;
                    window_spec.height = logical_size.1 as f32;
                    window_spec.scale_factor = *scale_factor;
                }
                _ => {}
            }
            if host.handle_event(&event) {
                close_requested = true;
            }
        }
        let poll_events_us = t_poll.elapsed().as_micros().min(u32::MAX as u128) as u32;

        if close_requested {
            break;
        }

        let t_tick = Instant::now();
        let actions = host.tick(true);
        let tick_us = t_tick.elapsed().as_micros().min(u32::MAX as u128) as u32;

        if actions.start_window_drag {
            let _ = platform.borrow().start_window_drag(window_spec.window_id);
        }
        if actions.close_window {
            break;
        }
        if let Some((staged_path, summary)) = actions.hot_reload {
            if let Err(err) = host.hot_swap(
                &staged_path,
                summary,
                &platform,
                &config,
                Some(window_spec),
                current_appearance,
                current_a11y_prefs,
            ) {
                match err {
                    HotSwapError::RestartRequired(msg) => {
                        eprintln!("gedk: live hot reload requires restart: {msg}");
                        host.report_restart_required(&msg);
                    }
                    HotSwapError::LoadFailed(msg) => {
                        eprintln!("gedk: live hot reload failed: {msg}");
                        host.report_reload_error(&msg);
                    }
                }
            }
            continue;
        }
        if let Some(opt_bin) = actions.restart_confirmed {
            host.persist_restart_snapshot(&config.data_dir);
            restart_cmd = Some(build_restart_cmd(opt_bin));
            break;
        }
        if actions.quit || SHUTDOWN_REQUESTED.load(Ordering::SeqCst) {
            break;
        }

        let (any_redrew, session_frames) =
            host.draw(&platform, renderer.as_mut(), poll_events_us, tick_us);
        frames = session_frames;

        let dump_requested = TELEMETRY_DUMP_REQUESTED.swap(false, Ordering::SeqCst);
        let now_tele = Instant::now();
        if dump_requested
            || (frames != last_telemetry_frame
                && now_tele.saturating_duration_since(last_telemetry_write)
                    >= Duration::from_millis(500))
        {
            host.write_telemetry(frames, waits);
            last_telemetry_write = now_tele;
            last_telemetry_frame = frames;
        }

        if any_redrew {
            continue;
        }
        let wait_ms = host.next_wait_ms(500);
        if wait_ms > 0 {
            waits += 1;
            let _ = platform.borrow().wait_events(Some(Duration::from_millis(wait_ms)));
        }
    }

    if metrics_enabled {
        host.print_metrics(frames, waits);
    }

    drop(host);

    if let Some(cmd) = restart_cmd {
        use std::os::unix::process::CommandExt;
        drop(renderer);
        drop(platform);
        let err = std::process::Command::new(&cmd[0]).args(&cmd[1..]).exec();
        eprintln!("gedk: restart into {} failed: {err}", cmd[0]);
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

fn build_restart_cmd(binary: Option<PathBuf>) -> Vec<String> {
    let exe = binary
        .filter(|p| p.is_file())
        .or_else(|| std::env::current_exe().ok())
        .unwrap_or_else(|| PathBuf::from("gedk"));
    let mut cmd = vec![exe.display().to_string()];
    cmd.extend(std::env::args().skip(1));
    cmd
}
