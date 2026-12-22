//! Renders the desk's Workbench offscreen with a real project or workspace open and writes PNGs,
//! so a change to the tab can be read in context without opening a window.
//!
//! ```sh
//! cargo run --example workbench_shot -- <project-dir> <out-dir> [--break] [--states] [--setup]
//! ```
//!
//! Use `--setup` to render only the new app flow without an agent or a running module.
//! Default mode writes `<out-dir>/workbench-running.png` once the module draws, and with
//! `--break` also `<out-dir>/workbench-failed.png` after it saves a compile error into the
//! selected member's `src/lib.rs` (restored afterwards).
//!
//! With `--states`, writes one 1420×900 PNG per canvas state into `<out-dir>`:
//! `canvas-empty.png`, `canvas-chat-design.png`, `canvas-ghost-building.png`,
//! `canvas-ghost-no-app.png`, `canvas-running.png`, `canvas-held-picture.png`,
//! `canvas-zoomed-out.png`, `canvas-failed.png`, `canvas-apps-menu.png`, and
//! `canvas-context-menu.png`.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gedk_workbench::ui::theme::btv_theme;
use gedk_workbench::ui::{bind_desk_keys, DeskAppView};
use gedk_workbench::workbench::project::ProjectStore;
use gedk_workbench::workbench::{surface, template};
use gedk::offscreen::OffscreenRunner;
use gedk::platform::{Modifiers, PlatformEvent, WindowId};
use gedk::prelude::*;

const SIZE: (u32, u32) = (1420, 900);

/// Restores a temporarily edited file even if a panic unwinds.
struct RestoreFile {
    path: PathBuf,
    original: String,
    restored: bool,
}

impl RestoreFile {
    fn edit_broken(path: PathBuf) -> Self {
        let original = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        std::fs::write(
            &path,
            format!("{original}\nfn broken() -> u32 {{ \"text\" }}\n"),
        )
        .unwrap_or_else(|e| panic!("write broken {}: {e}", path.display()));
        Self {
            path,
            original,
            restored: false,
        }
    }

    fn restore(&mut self) {
        if !self.restored {
            std::fs::write(&self.path, &self.original)
                .unwrap_or_else(|e| panic!("restore {}: {e}", self.path.display()));
            self.restored = true;
        }
    }
}

impl Drop for RestoreFile {
    fn drop(&mut self) {
        if !self.restored {
            let _ = std::fs::write(&self.path, &self.original);
            self.restored = true;
        }
    }
}

fn main() {
    // The Workbench starts module workers by running this same executable.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == gedk_workbench::workbench::wire::WORKER_FLAG)
    {
        gedk_workbench::workbench::worker::run();
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(project), Some(out)) = (args.first(), args.get(1)) else {
        eprintln!("usage: workbench_shot <project-dir> <out-dir> [--break] [--states] [--setup]");
        std::process::exit(2);
    };
    let project = PathBuf::from(project);
    let out = PathBuf::from(out);
    let broken = args.iter().any(|a| a == "--break");
    let states = args.iter().any(|a| a == "--states");
    let rails = args.iter().any(|a| a == "--rails");
    std::fs::create_dir_all(&out).expect("out dir");
    // Only redirect XDG_CACHE_HOME into `out` when `out` is not under /tmp (where tmpfs
    // quotas can block multi-hundred-MB Cargo target dirs); otherwise reuse the warm user cache.
    if std::env::var_os("XDG_CACHE_HOME").is_none() && !out.starts_with("/tmp") {
        // SAFETY: single-threaded at this point; nothing else reads the environment yet.
        unsafe { std::env::set_var("XDG_CACHE_HOME", out.join("cache")) };
    }

    let setup_only = args.iter().any(|a| a == "--setup");
    if states || setup_only {
        run_states(&project, &out, setup_only);
    } else {
        run_single(&project, &out, broken, rails);
    }
}

fn gedk_crate() -> Option<PathBuf> {
    let root = gedk::default_gedk_source_dir()?;
    let nested = root.join("crates").join("gedk");
    if nested.join("Cargo.toml").is_file() {
        Some(nested)
    } else if root.join("src").join("host").is_dir() {
        Some(root)
    } else {
        None
    }
}

fn open_desk(
    data_dir: PathBuf,
    default_workspace: Option<PathBuf>,
) -> OffscreenRunner<DeskAppView> {
    let mut runner = OffscreenRunner::new(SIZE, 1.0, |app, _| {
        gedk_workbench::ui::css::install_desk_fonts(app);
        app.set_theme(btv_theme(true, false));
        bind_desk_keys(app);
        app.new_entity(|cx| {
            let mut desk = DeskAppView::new_headless(cx);
            desk.set_workbench_data_dir(data_dir);
            if let Some(ws) = default_workspace {
                desk.set_workbench_default_workspace(ws);
            }
            desk
        })
    })
    .expect("offscreen renderer");
    runner.app.update_entity(&runner.root, |desk, cx| {
        desk.open_workbench(cx);
    });
    tick(&mut runner);
    runner
}

fn selected_lib_rs(runner: &OffscreenRunner<DeskAppView>, fallback_project: &Path) -> PathBuf {
    let manifest = runner
        .root
        .read(&runner.app)
        .workbench()
        .and_then(|wb| wb.read(&runner.app).selected_manifest());
    match manifest {
        Some(m) => m
            .parent()
            .map(|p| p.join("src/lib.rs"))
            .unwrap_or_else(|| fallback_project.join("src/lib.rs")),
        None => fallback_project.join("src/lib.rs"),
    }
}

fn run_single(project: &Path, out: &Path, broken: bool, rails: bool) {
    let btv_data = out.join("data");
    let _ = std::fs::remove_dir_all(&btv_data);
    let mut store = ProjectStore::load(&btv_data.join("workbench"));
    store.add(project).expect("add project");
    store.save().expect("save projects");

    let mut runner = open_desk(btv_data, None);

    pump(&mut runner, "running", Duration::from_secs(300), |text| {
        text.contains("Reloaded") || text.contains("running") || text.contains("fps")
    });
    // Let a few more frames arrive so timings fill in.
    settle(&mut runner, Duration::from_millis(1500));
    shoot(&mut runner, &out.join("workbench-running.png"));

    if rails {
        assert!(
            click_by_name(&mut runner, "Actions"),
            "click Actions menu"
        );
        settle(&mut runner, Duration::from_millis(150));
        shoot(&mut runner, &out.join("workbench-actions-menu.png"));
        // Dismiss the strip menu backdrop by clicking clear canvas space on the right.
        click_at(&mut runner, 920.0, 200.0);
        settle(&mut runner, Duration::from_millis(150));

        if let Some(frame_bounds) = runner
            .window
            .accessibility_specs()
            .iter()
            .find(|s| s.name.as_deref().is_some_and(|n| n.ends_with(" frame")))
            .map(|s| s.bounds)
        {
            right_click_at(
                &mut runner,
                frame_bounds.origin.x.0 + 80.0,
                frame_bounds.origin.y.0 + 10.0,
            );
            settle(&mut runner, Duration::from_millis(150));
            shoot(&mut runner, &out.join("workbench-context-menu.png"));
            // Dismiss context menu and open the Inspect rail tab to capture live Node Bus state.
            click_at(&mut runner, 920.0, 200.0);
            settle(&mut runner, Duration::from_millis(150));
        }

        click_by_name(&mut runner, "Tools");
        settle(&mut runner, Duration::from_millis(100));
        if click_by_name(&mut runner, "Inspect") {
            settle(&mut runner, Duration::from_millis(350));
            shoot(&mut runner, &out.join("workbench-node-bus.png"));
        }
    }

    if broken {
        let lib = selected_lib_rs(&runner, project);
        let mut guard = RestoreFile::edit_broken(lib);
        let _ = click_by_name(&mut runner, "Rebuild now (F5)");
        pump_text(&mut runner, "build failed", Duration::from_secs(60), |text| {
            text.contains("Build failed")
        });
        settle(&mut runner, Duration::from_millis(800));
        shoot(&mut runner, &out.join("workbench-failed.png"));
        guard.restore();
        let _ = click_by_name(&mut runner, "Rebuild now (F5)");
        pump_text(&mut runner, "recovered", Duration::from_secs(60), |text| {
            !text.contains("Build failed")
        });
        settle(&mut runner, Duration::from_millis(500));
    }
    runner
        .app
        .update_entity(&runner.root, |desk, cx| desk.shutdown(cx));
}

fn run_states(project: &Path, out: &Path, setup_only: bool) {
    // --- States 1–4: empty workspace and ghost frame phases ---
    let empty_root = out.join("state-empty");
    let _ = std::fs::remove_dir_all(&empty_root);
    let empty_ws = empty_root.join("ok-modules");
    let empty_data = empty_root.join("data");
    let ok_crate = gedk_crate();
    template::ensure_workspace(&empty_ws, ok_crate.as_deref())
        .expect("create empty workspace with template::ensure_workspace");

    surface::clear();
    {
        let mut runner = open_desk(empty_data, Some(empty_ws));
        settle(&mut runner, Duration::from_millis(200));

        // 1. Empty canvas
        shoot(&mut runner, &out.join("canvas-empty.png"));

        // Exercise setup without sending a request to a live agent.
        for (name, frame) in [
            ("Panel layout", "choices"),
            ("Desktop app", "desktop"),
            ("macOS", "desktop-macos"),
            ("Choose design", "desktop-overview"),
            ("Terminal Amber · Voicing", "desktop-terminal"),
            ("Windows", "desktop-windows"),
            ("Show all designs", "all-desktop"),
            ("Change layout", "layout-again"),
            ("Panel layout", "choices-again"),
            ("Audio plugin", "audio"),
            ("Choose design", "overview"),
            ("Flight Deck · Calltime", "flight"),
            ("Show all designs", "all-audio"),
            ("Broadcast Desk · Spool", "broadcast"),
            ("Japanese Industrial", "industrial"),
            ("Scandinavian Portable", "portable"),
            ("West Coast Modular", "modular"),
            ("Studio Heritage", "design"),
            ("Show all designs", "gallery"),
            ("Studio Digital", "digital"),
            ("Voicing", "voicing"),
            ("Write brief", "prompt"),
        ] {
            assert!(click_by_name(&mut runner, name), "click {name}");
            settle(&mut runner, Duration::from_millis(460));
            shoot(&mut runner, &out.join(format!("canvas-chat-{frame}.png")));
        }
        runner.event(&PlatformEvent::TextInput {
            window_id: WindowId::PRIMARY,
            text: "Build a monitor mixer for our band. Give each performer a separate mix.".into(),
        });
        settle(&mut runner, Duration::from_millis(100));
        shoot(&mut runner, &out.join("canvas-chat-brief.png"));
        assert!(click_by_name(&mut runner, "Review"));
        settle(&mut runner, Duration::from_millis(100));
        shoot(&mut runner, &out.join("canvas-chat-review.png"));
        assert!(click_by_name(&mut runner, "Tools"));
        settle(&mut runner, Duration::from_millis(100));
        shoot(&mut runner, &out.join("canvas-tools.png"));

        // 3. Ghost building
        let wb = runner
            .root
            .read(&runner.app)
            .workbench()
            .expect("workbench opened");
        runner.app.update_entity(&wb, |wb, cx| {
            wb.set_ghost_building_for_test(cx);
        });
        settle(&mut runner, Duration::from_millis(200));
        shoot(&mut runner, &out.join("canvas-ghost-building.png"));

        // 4. Ghost finished-empty ("no app")
        runner.app.update_entity(&wb, |wb, cx| {
            wb.set_ghost_finished_empty_for_test(cx);
        });
        settle(&mut runner, Duration::from_millis(200));
        shoot(&mut runner, &out.join("canvas-ghost-no-app.png"));

        runner
            .app
            .update_entity(&runner.root, |desk, cx| desk.shutdown(cx));
    }

    if setup_only {
        return;
    }

    // --- States 5–10: workspace with apps ---
    let ws_data = out.join("state-workspace-data");
    let _ = std::fs::remove_dir_all(&ws_data);
    let mut store = ProjectStore::load(&ws_data.join("workbench"));
    store.add(project).expect("add workspace project");
    store.save().expect("save projects.json");

    surface::clear();
    let mut runner = open_desk(ws_data, None);

    // 5. Running (three apps placed, initial Fit all active, first app selected & running)
    pump(&mut runner, "first app running", Duration::from_secs(300), |text| {
        text.contains("Reloaded") || text.contains("running") || text.contains("fps")
    });
    settle(&mut runner, Duration::from_millis(1500));
    shoot(&mut runner, &out.join("canvas-running.png"));

    // 6. Held with last picture: click the second app's frame so the first becomes held with its picture
    let wb = runner
        .root
        .read(&runner.app)
        .workbench()
        .expect("workbench opened");
    let frames = wb.read(&runner.app).visible_frames();
    assert!(
        frames.len() >= 2,
        "expected at least 2 frames for canvas-held-picture, got {}",
        frames.len()
    );
    let second_pkg = frames[1].package.clone();
    let second_bounds = find_bounds_by_name(&runner, &format!("{second_pkg} frame"))
        .unwrap_or_else(|| panic!("missing a11y node for {second_pkg} frame"));
    let published_before = surface::published_count();
    let (sx, sy) = bounds_center(second_bounds);
    click_at(&mut runner, sx, sy);
    // Let sync_open clear the surface and start building the second app.
    settle(&mut runner, Duration::from_millis(120));
    pump_with_count(
        &mut runner,
        "second app running",
        Duration::from_secs(300),
        published_before,
        |text| text.contains("Reloaded") || text.contains("running") || text.contains("fps"),
    );
    settle(&mut runner, Duration::from_millis(1500));
    shoot(&mut runner, &out.join("canvas-held-picture.png"));

    // 7. Zoomed out to 50% (dot grid still visible)
    assert!(click_by_name(&mut runner, "Zoom"), "click Zoom button");
    settle(&mut runner, Duration::from_millis(100));
    assert!(click_by_name(&mut runner, "50%"), "click 50% zoom item");
    settle(&mut runner, Duration::from_millis(200));
    shoot(&mut runner, &out.join("canvas-zoomed-out.png"));

    // Return to Fit all for the remaining states.
    assert!(click_by_name(&mut runner, "Zoom"), "click Zoom button");
    settle(&mut runner, Duration::from_millis(100));
    assert!(click_by_name(&mut runner, "Fit all"), "click Fit all item");
    settle(&mut runner, Duration::from_millis(200));

    // 8. Failed build on the currently selected member
    let lib = selected_lib_rs(&runner, project);
    let mut guard = RestoreFile::edit_broken(lib);
    let _ = click_by_name(&mut runner, "Rebuild now (F5)");
    pump_text(&mut runner, "build failed", Duration::from_secs(60), |text| {
        text.contains("Build failed")
    });
    settle(&mut runner, Duration::from_millis(800));
    shoot(&mut runner, &out.join("canvas-failed.png"));

    // Restore and rebuild cleanly before shooting the menus.
    guard.restore();
    let _ = click_by_name(&mut runner, "Rebuild now (F5)");
    pump_text(&mut runner, "rebuilt after restore", Duration::from_secs(60), |text| {
        !text.contains("Build failed")
            && (text.contains("Reloaded") || text.contains("running") || text.contains("fps"))
    });
    settle(&mut runner, Duration::from_millis(500));

    // 9. Strip's "Apps" menu open
    assert!(click_by_name(&mut runner, "Apps"), "click Apps menu");
    settle(&mut runner, Duration::from_millis(150));
    shoot(&mut runner, &out.join("canvas-apps-menu.png"));
    // Close Apps menu
    assert!(click_by_name(&mut runner, "Apps"), "close Apps menu");
    settle(&mut runner, Duration::from_millis(100));

    // 10. Frame right-click context menu open (right-click the selected frame's title bar)
    let target_bounds = find_bounds_by_name(&runner, &format!("{second_pkg} frame"))
        .unwrap_or_else(|| panic!("missing frame bounds for {second_pkg}"));
    right_click_at(
        &mut runner,
        target_bounds.origin.x.0 + 80.0,
        target_bounds.origin.y.0 + 10.0,
    );
    settle(&mut runner, Duration::from_millis(150));
    assert!(
        find_bounds_by_name(&runner, "Remove from canvas").is_some(),
        "context menu did not open"
    );
    shoot(&mut runner, &out.join("canvas-context-menu.png"));

    runner
        .app
        .update_entity(&runner.root, |desk, cx| desk.shutdown(cx));
}

fn bounds_center(b: Bounds<Pixels>) -> (f32, f32) {
    (
        b.origin.x.0 + b.size.width.0 * 0.5,
        b.origin.y.0 + b.size.height.0 * 0.5,
    )
}

fn find_bounds_by_name(
    runner: &OffscreenRunner<DeskAppView>,
    name: &str,
) -> Option<Bounds<Pixels>> {
    runner
        .window
        .accessibility_specs()
        .iter()
        .find(|s| !s.hidden && s.name.as_deref() == Some(name))
        .map(|s| s.bounds)
}

fn click_by_name(runner: &mut OffscreenRunner<DeskAppView>, name: &str) -> bool {
    let Some(b) = find_bounds_by_name(runner, name) else {
        return false;
    };
    let (x, y) = bounds_center(b);
    click_at(runner, x, y);
    true
}

fn click_at(runner: &mut OffscreenRunner<DeskAppView>, x: f32, y: f32) {
    dispatch_button(runner, 1, x, y);
}

fn right_click_at(runner: &mut OffscreenRunner<DeskAppView>, x: f32, y: f32) {
    dispatch_button(runner, 2, x, y);
}

fn dispatch_button(runner: &mut OffscreenRunner<DeskAppView>, button: u32, x: f32, y: f32) {
    runner.event(&PlatformEvent::PointerMoved {
        window_id: WindowId::PRIMARY,
        x,
        y,
        delta_x: 0.0,
        delta_y: 0.0,
        modifiers: Modifiers::empty(),
    });
    runner.event(&PlatformEvent::PointerButton {
        window_id: WindowId::PRIMARY,
        button,
        pressed: true,
        x,
        y,
        modifiers: Modifiers::empty(),
    });
    runner.event(&PlatformEvent::PointerButton {
        window_id: WindowId::PRIMARY,
        button,
        pressed: false,
        x,
        y,
        modifiers: Modifiers::empty(),
    });
    tick(runner);
}

fn tick(runner: &mut OffscreenRunner<DeskAppView>) {
    runner.app.update_entity(&runner.root, |desk, cx| {
        desk.poll_background(cx);
        cx.notify();
    });
    runner.frame([0.0, 0.0, 0.0, 1.0]).expect("frame");
}

fn settle(runner: &mut OffscreenRunner<DeskAppView>, for_: Duration) {
    let until = Instant::now() + for_;
    while Instant::now() < until {
        tick(runner);
        std::thread::sleep(Duration::from_millis(16));
    }
}

fn a11y_text(runner: &OffscreenRunner<DeskAppView>) -> String {
    runner
        .window
        .accessibility_specs()
        .iter()
        .filter_map(|s| s.name.clone())
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Ticks until the a11y text satisfies `ready` and a live surface is published.
fn pump(
    runner: &mut OffscreenRunner<DeskAppView>,
    what: &str,
    limit: Duration,
    ready: impl Fn(&str) -> bool,
) {
    pump_with_count(runner, what, limit, 0, ready);
}

/// Ticks until `published_count() > after_count`, `surface::current().is_some()`, and `ready(&text)`.
fn pump_with_count(
    runner: &mut OffscreenRunner<DeskAppView>,
    what: &str,
    limit: Duration,
    after_count: u64,
    ready: impl Fn(&str) -> bool,
) {
    let until = Instant::now() + limit;
    loop {
        tick(runner);
        let text = a11y_text(runner);
        if surface::published_count() > after_count
            && surface::current().is_some()
            && ready(&text)
        {
            return;
        }
        if Instant::now() > until {
            panic!("timed out waiting for {what}; screen reads: {text}");
        }
        std::thread::sleep(Duration::from_millis(16));
    }
}

/// Ticks until the a11y text satisfies `ready`.
fn pump_text(
    runner: &mut OffscreenRunner<DeskAppView>,
    what: &str,
    limit: Duration,
    ready: impl Fn(&str) -> bool,
) {
    let until = Instant::now() + limit;
    loop {
        tick(runner);
        let text = a11y_text(runner);
        if ready(&text) {
            return;
        }
        if Instant::now() > until {
            panic!("timed out waiting for {what}; screen reads: {text}");
        }
        std::thread::sleep(Duration::from_millis(16));
    }
}

fn shoot(runner: &mut OffscreenRunner<DeskAppView>, path: &Path) {
    runner.window.mark_dirty();
    runner.frame([0.0, 0.0, 0.0, 1.0]).expect("frame");
    let mut rgba = runner.pixels().to_vec();
    for px in rgba.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let png = gedk_workbench::workbench::png::encode_rgba(SIZE.0, SIZE.1, &rgba);
    std::fs::write(path, png).expect("write png");
    eprintln!("wrote {}", path.display());
}
