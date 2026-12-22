//! Standalone native UI shell for the Garden of Eden Development Kit (`gedk`) Workbench.

pub mod adw;
pub mod css;
mod t3_transport;
pub use t3_transport::AutoRegisterT3Transport;
pub mod theme;
#[doc(hidden)]
pub mod workbench;

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gedk::prelude::*;
use gedk::{AgentTransport, FocusId};

use crate::config::AppConfig;
use crate::workbench::WorkbenchConfig;

actions!(gedk_workbench, [DismissOverlay]);

pub fn bind_desk_keys(app: &mut App) {
    app.bind_keys([KeyBinding::new("escape", DismissOverlay, Some("GedkWorkbench"))]);
}

pub struct DeskAppView {
    root_focus: FocusHandle,
    close_requested: bool,
    window_drag_requested: bool,
    fix_here: Entity<FixHereController>,
    fix_here_transport: Arc<dyn AgentTransport>,
    workbench: Option<Entity<workbench::Workbench>>,
    workbench_data: PathBuf,
    workbench_default_workspace: Option<PathBuf>,
    window_shown: bool,
    workbench_entered: bool,
    next_deadline: Option<Instant>,
    pub(crate) drawn_frames: Option<u64>,
}

impl DeskAppView {
    pub fn new_live(config: AppConfig, cx: &mut Context<Self>) -> Self {
        let mut view = Self::build_common(
            config.t3_path,
            config.t3_home,
            Some(config.data_dir.join("workbench/t3-connection.json")),
            cx,
        );
        view.workbench_data = config.data_dir;
        view.ensure_workbench(cx).update(cx, |wb, cx| {
            wb.show_first_run(cx);
            wb.enable_sections();
        });
        view
    }

    pub fn new_headless(cx: &mut Context<Self>) -> Self {
        let os = cx.app().theme();
        theme::appearance(cx.app_mut(), os.is_dark, os.high_contrast);
        Self::build_common(gedk::default_t3_binary_path(), None, None, cx)
    }

    fn build_common(
        t3_path: PathBuf,
        t3_home: Option<PathBuf>,
        credential: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        let fix_here_transport: Arc<dyn AgentTransport> = Arc::new(
            t3_transport::AutoRegisterT3Transport::for_workbench(t3_path, t3_home, credential),
        );
        let fix_here_cfg = Self::build_fix_here_config(Arc::clone(&fix_here_transport), None);
        let fix_here = cx.new_entity(|fcx| FixHereController::new(fix_here_cfg, fcx));

        Self {
            root_focus: cx.focus_handle(),
            close_requested: false,
            window_drag_requested: false,
            fix_here,
            fix_here_transport,
            workbench: None,
            workbench_data: std::env::temp_dir()
                .join(format!("gedk-workbench-headless-{}", std::process::id())),
            workbench_default_workspace: None,
            window_shown: true,
            workbench_entered: false,
            next_deadline: None,
            drawn_frames: None,
        }
    }

    /// Sets the data directory the Workbench reads its projects from. Takes effect
    /// when the Workbench is first created.
    pub fn set_workbench_data_dir(&mut self, dir: PathBuf) {
        self.workbench_data = dir;
    }

    /// Overrides the workspace directory for apps created in Chat. Takes effect when the
    /// Workbench is first created.
    pub fn set_workbench_default_workspace(&mut self, dir: PathBuf) {
        self.workbench_default_workspace = Some(dir);
    }

    /// Replaces the chat and Fix Right Here transport before the Workbench is opened.
    pub fn set_agent_transport(&mut self, transport: Arc<dyn AgentTransport>, cx: &mut Context<Self>) {
        self.fix_here_transport = Arc::clone(&transport);
        let cfg = Self::build_fix_here_config(transport, None);
        self.fix_here = cx.new_entity(|fcx| FixHereController::new(cfg, fcx));
    }

    /// Creates the Workbench if needed and ensures it is active.
    pub fn open_workbench(&mut self, cx: &mut Context<Self>) {
        self.ensure_workbench(cx);
    }

    fn ensure_workbench(&mut self, cx: &mut Context<Self>) -> Entity<workbench::Workbench> {
        if let Some(wb) = &self.workbench {
            return wb.clone();
        }
        let deps = workbench::WorkbenchDeps {
            cfg: WorkbenchConfig::for_desk(&self.workbench_data),
            transport: Arc::clone(&self.fix_here_transport),
            default_workspace: self.workbench_default_workspace.clone(),
        };
        let wb = cx.new_entity(|wcx| workbench::Workbench::new(deps, wcx));
        self.workbench = Some(wb.clone());
        wb
    }

    pub fn window_shown(&self) -> bool {
        self.window_shown
    }

    pub fn initial_focus_id(&self, app: &App) -> Option<FocusId> {
        self.workbench.as_ref().map(|w| w.read(app).focus.id)
    }

    pub fn focus_on_reopen(&self, window: &mut Window, app: &mut App) {
        if let Some(id) = self.initial_focus_id(app) {
            window.focus_id(id, app);
        }
    }

    /// Computes how long the OS event loop should wait before the next Workbench poll or cook.
    pub fn next_wait(&self) -> Option<Duration> {
        self.next_deadline
            .map(|at| at.saturating_duration_since(Instant::now()))
    }

    /// Returns the Workbench view entity once opened (test and screenshot harness hook).
    #[doc(hidden)]
    pub fn workbench(&self) -> Option<Entity<workbench::Workbench>> {
        self.workbench.clone()
    }

    /// Snapshot of live Workbench worker/reload/upload telemetry for JSON export.
    pub fn workbench_telemetry_json(&self, app: &App) -> serde_json::Value {
        use crate::workbench::{host, surface, TimingField};
        let (copy_count, copy_last_us, copy_avg_us, copy_max_us) = host::memfd_copy_stats();
        let Some(wb) = self.workbench.as_ref() else {
            return serde_json::json!({ "open": false });
        };
        let wb_ref = wb.read(app);
        let view = wb_ref.view();
        let t = view.timing;
        let now = Instant::now();
        serde_json::json!({
            "open": true,
            "sections": wb_ref.section_telemetry(),
            "target": view.target.map(|tgt| tgt.package.clone()),
            "run": format!("{:?}", view.session.run),
            "paused": view.session.paused,
            "viewport": {
                "width": view.session.viewport.width,
                "height": view.session.viewport.height,
                "scale": view.session.viewport.scale,
            },
            "fps": t.fps(now),
            "samples": t.len(),
            "prep_p50_ms": t.percentile(TimingField::Preparation, 0.5),
            "prep_p95_ms": t.percentile(TimingField::Preparation, 0.95),
            "readback_p50_ms": t.percentile(TimingField::Readback, 0.5),
            "readback_p95_ms": t.percentile(TimingField::Readback, 0.95),
            "convert_p50_ms": t.percentile(TimingField::Convert, 0.5),
            "convert_p95_ms": t.percentile(TimingField::Convert, 0.95),
            "rtt_p50_ms": t.percentile(TimingField::RoundTrip, 0.5),
            "rtt_p95_ms": t.percentile(TimingField::RoundTrip, 0.95),
            "last_build_ms": t.last_build_ms,
            "save_to_pixels_ms": t.save_to_pixels_ms,
            "reloads": view.session.history.len(),
            "worker_rss_bytes": view.rss,
            "surface_published": surface::published_count(),
            "surface_uploads": surface::upload_count(),
            "memfd_copy": {
                "count": copy_count,
                "last_us": copy_last_us,
                "avg_us": copy_avg_us,
                "max_us": copy_max_us,
            }
        })
    }

    pub fn fix_here(&self) -> &Entity<FixHereController> {
        &self.fix_here
    }

    fn build_fix_here_config(
        transport: Arc<dyn AgentTransport>,
        hot_signals: Option<crate::hot_session::HotHostSignalSlot>,
    ) -> FixHereConfig {
        let gedk_app_src = PathBuf::from(env!("GEDK_APP_SOURCE_DIR"));
        let gedk_repo_root = gedk_app_src
            .ancestors()
            .find(|p| p.join(".git").exists())
            .map(PathBuf::from)
            .unwrap_or_else(|| gedk_app_src.clone());
        let mut cfg = FixHereConfig::for_t3_code(
            "Garden of Eden Development Kit",
            gedk_repo_root.clone(),
        )
        .transport(transport)
        .context_provider(move |_win, _app| {
            let mut pairs = vec![
                ("Active view".to_string(), "Workbench".to_string()),
                ("App source".to_string(), env!("GEDK_APP_SOURCE_DIR").to_string()),
            ];
            let sha = env!("GEDK_APP_BUILD_SHA");
            if !sha.is_empty() {
                pairs.push(("Build SHA".to_string(), sha.to_string()));
            }
            pairs
        });
        if let Some(signals) = hot_signals {
            let reloader = gedk_fix_here_reloader(&gedk_repo_root, &gedk_app_src);
            static SNAPSHOT_WARM: std::sync::Once = std::sync::Once::new();
            SNAPSHOT_WARM.call_once(|| {
                reloader.warm_pinned_snapshot_in_background();
            });
            let hot_sig = Rc::clone(&signals);
            let restart_sig = Rc::clone(&signals);
            cfg = cfg
                .reloader(reloader)
                .auto_reload(true)
                .on_hot_reload(move |prepared, win, _app| match prepared {
                    FixHereReloadPrepared::HotReady {
                        artifact_path: Some(path),
                        summary,
                    } => {
                        hot_sig.borrow_mut().pending_hot_reload =
                            Some((path.clone(), summary.clone()));
                        win.mark_dirty();
                        FixHereApplyResult::Applied(summary.clone())
                    }
                    FixHereReloadPrepared::HotReady {
                        artifact_path: None,
                        summary,
                    } => FixHereApplyResult::Applied(summary.clone()),
                    _ => FixHereApplyResult::Failed(
                        "Unexpected reload artifact for live swap.".to_string(),
                    ),
                })
                .on_restart_confirmed(move |binary_path, win, _app| {
                    restart_sig.borrow_mut().restart_confirmed =
                        Some(binary_path.map(std::path::Path::to_path_buf));
                    win.mark_dirty();
                    Ok(())
                });
        }
        cfg
    }

    pub(crate) fn attach_hot_host_signals(
        &mut self,
        signals: crate::hot_session::HotHostSignalSlot,
        cx: &mut Context<Self>,
    ) {
        let cfg =
            Self::build_fix_here_config(Arc::clone(&self.fix_here_transport), Some(signals));
        self.fix_here = cx.new_entity(|fcx| FixHereController::new(cfg, fcx));
    }

    pub(crate) fn capture_ui_snapshot(&self, cx: &App) -> crate::hot_session::DeskUiSnapshot {
        let fh = self.fix_here.read(cx);
        let fix_here_thread_id = fh.thread_id().map(str::to_string);
        let fix_here_scope = Some(match fh.scope() {
            FixHereScope::App => "app".to_string(),
            FixHereScope::Gedk => "gedk".to_string(),
        });
        let fix_here_open = fh.is_open();
        let reload_state = fh.reload_session_state();
        let (fix_here_workspace_baseline_head, fix_here_workspace_baseline_stamps) =
            match reload_state.workspace_baseline {
                Some(b) => (b.head_commit, b.dirty_stamps.into_iter().collect()),
                None => (None, Vec::new()),
            };
        crate::hot_session::DeskUiSnapshot {
            fix_here_thread_id,
            fix_here_scope,
            fix_here_open,
            fix_here_base_commit: reload_state.base_commit,
            fix_here_last_applied_fingerprint: reload_state.last_applied_fingerprint,
            fix_here_last_seen_run_count: reload_state.last_seen_run_count,
            fix_here_workspace_baseline_head,
            fix_here_workspace_baseline_stamps,
            post_reload_toast: None,
        }
    }

    pub(crate) fn restore_ui_snapshot(
        &mut self,
        snap: crate::hot_session::DeskUiSnapshot,
        cx: &mut Context<Self>,
    ) {
        self.ensure_workbench(cx);
        if let Some(thread_id) = snap.fix_here_thread_id {
            let scope = match snap.fix_here_scope.as_deref() {
                Some("gedk") => FixHereScope::Gedk,
                _ => FixHereScope::App,
            };
            let open = snap.fix_here_open;
            let workspace_baseline = if snap.fix_here_workspace_baseline_head.is_some()
                || !snap.fix_here_workspace_baseline_stamps.is_empty()
            {
                Some(gedk::WorkspaceBaseline {
                    head_commit: snap.fix_here_workspace_baseline_head,
                    dirty_stamps: snap
                        .fix_here_workspace_baseline_stamps
                        .into_iter()
                        .collect(),
                })
            } else {
                None
            };
            let reload_session_state = gedk::FixHereReloadSessionState {
                base_commit: snap.fix_here_base_commit,
                last_applied_fingerprint: snap.fix_here_last_applied_fingerprint,
                last_seen_run_count: snap.fix_here_last_seen_run_count,
                workspace_baseline,
            };
            self.fix_here.update(cx, |fh, fcx| {
                fh.restore_thread_session(thread_id, scope, open, fcx);
                fh.restore_reload_session_state(reload_session_state);
            });
        }
        if let Some(toast) = snap.post_reload_toast {
            self.fix_here.update(cx, |fh, fcx| {
                fh.show_reloaded_toast(toast, fcx);
            });
        }
    }

    pub fn shutdown(&mut self, cx: &mut Context<Self>) {
        if let Some(wb) = &self.workbench {
            wb.update(cx, |wb, cx| {
                wb.cancel_welcome(cx);
                wb.shutdown();
            });
        }
    }

    pub fn take_close_requested(&mut self) -> bool {
        std::mem::take(&mut self.close_requested)
    }

    pub fn take_window_drag_requested(&mut self) -> bool {
        std::mem::take(&mut self.window_drag_requested)
    }

    /// Drives one tick of Workbench polling/draining and updates `next_deadline`.
    pub fn tick_workbench(&mut self, window_shown: bool, cx: &mut Context<Self>) {
        self.window_shown = window_shown;
        let Some(wb) = self.workbench.clone() else {
            self.next_deadline = None;
            return;
        };
        let now = Instant::now();
        let entered_changed = window_shown != self.workbench_entered;
        self.workbench_entered = window_shown;
        let (changed, cook_at, service_at) = wb.update(cx, |wb, cx| {
            if entered_changed {
                if window_shown {
                    wb.on_enter(cx);
                } else {
                    wb.on_leave();
                }
            }
            let changed = if window_shown {
                wb.drain(cx, true)
            } else if wb.needs_poll(now) {
                wb.poll(cx);
                true
            } else {
                false
            };
            let (metrics_changed, metrics_at) =
                wb.metrics.tick(now, self.drawn_frames.filter(|_| window_shown));
            let changed = changed || metrics_changed;
            if changed {
                cx.notify();
            }
            let cook_at = if window_shown {
                wb.cook_deadline(now)
            } else {
                None
            };
            let service_at = wb.deadline().into_iter().chain(metrics_at).min();
            (changed, cook_at, service_at)
        });
        self.next_deadline = [cook_at, service_at].into_iter().flatten().min();
        if changed || entered_changed {
            cx.notify();
        }
    }

    /// Backwards-compatible entry point for harnesses that pump background work directly.
    pub fn poll_background(&mut self, cx: &mut Context<Self>) {
        self.tick_workbench(self.window_shown, cx);
    }

    fn dismiss_overlay(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(wb) = self.workbench.clone() {
            return wb.update(cx, |wb, _| wb.dismiss_overlay());
        }
        false
    }
}

impl Render for DeskAppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wb = self.ensure_workbench(cx);
        let palette = theme::current().desk;
        let viewport = window.viewport_size();
        let host = wb
            .read(cx.app())
            .fix_here_open(cx.app())
            .unwrap_or_else(|| self.fix_here.clone());

        div()
            .id("gedk-workbench-root")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.ground)
            .text_color(palette.ink)
            .track_focus(&self.root_focus)
            .key_context("GedkWorkbench")
            .capture_mouse_down(MouseButton::Left, |_, window, _| {
                if adw::dismiss_tooltip() {
                    window.mark_dirty();
                }
            })
            .capture_key_down(cx.listener(|this: &mut Self, ev: &KeyDownEvent, window, cx| {
                if adw::dismiss_tooltip() {
                    window.mark_dirty();
                }
                if ev.keystroke.key == "escape"
                    && !ev.is_held
                    && ev.keystroke.modifiers.is_empty()
                    && this.dismiss_overlay(cx)
                {
                    window.stop_propagation();
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this: &mut Self, _: &DismissOverlay, _, cx| {
                if this.dismiss_overlay(cx) {
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .child(wb),
            )
            .when_some(
                adw::tooltip_layer(viewport, window.mouse_position()),
                |d, tip| d.child(tip),
            )
            .fix_here_host(&host)
            .into_any_element()
    }
}

/// Builds the standard [`gedk::CargoFixHereReloader`] for GEDK.
pub fn gedk_fix_here_reloader(
    gedk_repo_root: &std::path::Path,
    _gedk_app_src: &std::path::Path,
) -> Arc<gedk::CargoFixHereReloader> {
    let manifest = gedk_repo_root.join("Cargo.toml").display().to_string();
    let release = env!("GEDK_BUILD_PROFILE") == "release";
    let profile_dir = if release { "release" } else { "debug" };
    let target_dir = gedk_repo_root.join("target").join(profile_dir);

    let mut hot_args = vec!["build".to_string()];
    if release {
        hot_args.push("--release".to_string());
    }
    hot_args.extend([
        "--manifest-path".to_string(),
        manifest.clone(),
        "-p".to_string(),
        "gedk-workbench-hot".to_string(),
    ]);
    let hot_build = gedk::CargoBuildSpec::cargo(
        hot_args,
        target_dir.join(crate::hot_session::hot_lib_filename()),
    )
    .working_dir(gedk_repo_root);

    let mut full_args = vec!["build".to_string()];
    if release {
        full_args.push("--release".to_string());
    }
    full_args.extend([
        "--manifest-path".to_string(),
        manifest,
        "-p".to_string(),
        "gedk-workbench".to_string(),
        "-p".to_string(),
        "gedk-workbench-hot".to_string(),
    ]);
    let full_build =
        gedk::CargoBuildSpec::cargo(full_args, target_dir.join("gedk"))
            .working_dir(gedk_repo_root);

    let mut reloader = gedk::CargoFixHereReloader::with_hot_reload(
        [
            "crates/gedk-workbench/src/",
            "crates/gedk-workbench/assets/",
            "crates/gedk/src/",
            "crates/gedk/assets/",
        ],
        hot_build,
        full_build,
    )
    .restart_paths([
        "crates/gedk-workbench/src/main.rs",
        "crates/gedk-workbench/src/hot_session.rs",
        "crates/gedk-workbench-hot/",
        "crates/gedk-workbench/Cargo.toml",
        "crates/gedk-workbench/build.rs",
        "Cargo.toml",
        "Cargo.lock",
        "crates/gedk-platform/",
        "crates/gedk-platform-dylib/",
        "crates/gedk/Cargo.toml",
        "crates/gedk/build.rs",
    ])
    .ignore_paths([
        "*.md",
        "docs/",
        ".agents/",
        ".claude/",
        ".gitignore",
        "scripts/",
        "crates/gedk-workbench/tests/",
        "crates/gedk-workbench/examples/",
        "crates/gedk-workbench/sections/",
        "examples/",
    ])
    .gedk_hot_reload(
        ["crates/gedk/src/", "crates/gedk/assets/"],
        [
            "crates/gedk-platform/",
            "crates/gedk-platform-dylib/",
            "crates/gedk/Cargo.toml",
            "crates/gedk/build.rs",
            "Cargo.toml",
            "Cargo.lock",
        ],
        ["*.md", "docs/", "benchmarks/", "tests/"],
    )
    .pin_gedk_snapshot(true)
    .hot_target_dir(gedk::default_hot_target_dir("gedk"))
    .stage_dir(crate::hot_session::hot_stage_dir());

    if let Some(kit_src) = gedk::default_gedk_source_dir() {
        reloader = reloader.gedk_source(kit_src);
    }

    Arc::new(reloader)
}
