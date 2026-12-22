//! End-to-end Workbench check against a real gedk module: real cargo, the real worker,
//! real offscreen rendering. It builds the gedk counter as a standalone crate, presses its button,
//! edits the source, and checks that the hot reload shows the new build with the count kept.
//!
//! The first run compiles gedk (tens of seconds), so the test only runs when
//! `BTV_WORKBENCH_LIVE=1` is set. Later runs reuse the cache under `CARGO_TARGET_TMPDIR`.
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gedk_workbench::workbench::host::{Deadlines, ProcessLauncher, RgbaFrame};
use gedk_workbench::workbench::project::{self, Tier};
use gedk_workbench::workbench::wire::{kind, WireEvent};
use gedk_workbench::workbench::{Core, WorkbenchConfig};

const COUNTER_MANIFEST: &str = r#"[package]
name = "wb-live-counter"
version = "0.1.0"
edition = "2024"
[lib]
crate-type = ["cdylib", "rlib"]
[dependencies]
gedk = { path = "OK_CRATE", default-features = false, features = ["renderer"] }
[workspace]
"#;

fn live() -> bool {
    std::env::var_os("BTV_WORKBENCH_LIVE").is_some_and(|v| v == "1")
}

fn write_counter(dir: &Path, ok_root: &Path, background: &str) {
    let source = std::fs::read_to_string(
        ok_root.join("examples/workbench/counter/src/lib.rs"),
    )
    .expect("counter example source");
    let source = source.replace("0x16181d", background);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let ok_crate = ok_root.join("crates/gedk");
    std::fs::write(
        dir.join("Cargo.toml"),
        COUNTER_MANIFEST.replace("OK_CRATE", &ok_crate.display().to_string()),
    )
    .unwrap();
    // Write through a temporary file and a rename, the way editors save.
    let tmp = dir.join("src/.lib.rs.tmp");
    std::fs::write(&tmp, source).unwrap();
    std::fs::rename(&tmp, dir.join("src/lib.rs")).unwrap();
}

fn key(name: &str, pressed: bool) -> WireEvent {
    WireEvent {
        kind: kind::KEY,
        pressed,
        key: name.into(),
        ..Default::default()
    }
}

/// Returns the RGBA pixel at logical (x, y) of a scale-1 frame.
fn pixel(frame: &RgbaFrame, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * frame.width + x) * 4) as usize;
    frame.pixels[i..i + 4].try_into().unwrap()
}

fn wait_for(
    core: &mut Core,
    what: &str,
    limit: Duration,
    mut done: impl FnMut(&mut Core, Option<&Arc<RgbaFrame>>) -> bool,
) -> Option<Arc<RgbaFrame>> {
    let deadline = Instant::now() + limit;
    let mut last = None;
    loop {
        let polled = core.poll(Instant::now());
        if let Some(frame) = polled.new_frame {
            last = Some(frame);
        }
        if done(core, last.as_ref()) {
            return last;
        }
        if Instant::now() > deadline {
            let view = core.view();
            let log: Vec<String> = view.log.lines().iter().map(|l| format!("{l:?}")).collect();
            panic!(
                "timed out waiting for {what}: notice {:?}, build {:?}, diagnostics {:?}, log {log:#?}",
                view.notice.map(|n| n.to_string()),
                view.build.last,
                view.diagnostics.iter().map(|d| d.heading()).collect::<Vec<_>>(),
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_saved_edit_hot_reloads_the_counter_and_keeps_its_count() {
    if !live() {
        eprintln!("skipped: set BTV_WORKBENCH_LIVE=1 to build and run a real module");
        return;
    }
    let ok_root = gedk::default_gedk_source_dir().expect("gedk source");
    let scratch = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("workbench-live");
    let project_dir = scratch.join("counter");
    let _ = std::fs::remove_dir_all(&project_dir);
    write_counter(&project_dir, &ok_root, "0x16181d");

    let cargo = gedk_workbench::workbench::default_cargo();
    let discovery = project::discover(&cargo, &project_dir.join("Cargo.toml")).expect("discover");
    let target = discovery
        .targets
        .iter()
        .find(|t| t.package == "wb-live-counter")
        .expect("counter target")
        .clone();
    assert_eq!(target.tier, Tier::Module);

    let mut core = Core::new(WorkbenchConfig {
        worker_exe: PathBuf::from(env!("CARGO_BIN_EXE_gedk")),
        cargo,
        data_dir: scratch.join("data"),
        cache_dir: scratch.join("cache"),
        deadlines: Deadlines {
            first_cook: Duration::from_secs(60),
            ..Deadlines::default()
        },
        rss_cap: 4 << 30,
        launcher: Rc::new(ProcessLauncher),
    });
    core.set_visible(true);
    core.set_viewport(480, 280, 1.0);
    core.set_focus(true);
    core.open(&discovery, &target);

    let first = wait_for(&mut core, "the first frame", Duration::from_secs(300), |_, f| {
        f.is_some()
    })
    .unwrap();
    assert_eq!((first.width, first.height), (480, 280));
    assert_eq!(pixel(&first, 2, 2), [0x16, 0x18, 0x1d, 255], "first build's background");

    // Tab focuses the button and Space presses it; the module asks the host for Count = 1.
    for name in ["tab", "space"] {
        core.input(key(name, true));
        core.input(key(name, false));
    }
    wait_for(&mut core, "the Count edit", Duration::from_secs(20), |core, _| {
        core.view().session.channels.get("Count") == Some(&1.0)
    });

    // Save a new build. The reload must show its background and keep the host's count.
    let saved = Instant::now();
    write_counter(&project_dir, &ok_root, "0x402020");
    let reloaded = wait_for(&mut core, "the reloaded frame", Duration::from_secs(120), |_, f| {
        f.is_some_and(|f| pixel(f, 2, 2) == [0x40, 0x20, 0x20, 255])
    })
    .unwrap();
    let elapsed = saved.elapsed();
    let view = core.view();
    assert_eq!(view.session.channels.get("Count"), Some(&1.0), "count kept across reload");
    assert_eq!(view.session.history.len(), 2, "first load plus one reload");
    eprintln!(
        "save → pixels {:?} (timing says {:?} ms), frame {}x{}",
        elapsed, view.timing.save_to_pixels_ms, reloaded.width, reloaded.height
    );
    core.shutdown();
}
