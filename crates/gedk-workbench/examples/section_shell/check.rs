//! Drive the native shell and its real child processes. Only edit freshly scaffolded
//! scratch workspaces. Opening a Fix Right Here target never submits an agent turn.
use super::*;
use gedk::{
    platform::{Modifiers, PlatformEvent, WindowId},
    software::SoftwareRunner,
};

fn until(r: &mut SoftwareRunner<Shell>, label: &str, ready: impl Fn(&Shell, &App) -> bool) {
    let start = Instant::now();
    loop {
        r.frame([0.; 4]).unwrap();
        let shell = r.root.read(&r.app);
        if ready(shell, &r.app) {
            eprint!("{label} ({:.0?})", start.elapsed());
            for section in &shell.sections {
                let v = section.pane.core.view();
                eprint!(
                    "  {} build {} worker {:?}",
                    v.target.unwrap().package,
                    v.build.gen,
                    v.session.active.map(|w| w.0)
                );
            }
            eprintln!();
            return;
        }
        assert!(
            start.elapsed().as_secs() < 180,
            "timed out waiting for {label}"
        );
        std::thread::sleep(Duration::from_millis(12));
    }
}

fn click(r: &mut SoftwareRunner<Shell>, x: f32, y: f32, button: u32) {
    for pressed in [true, false] {
        r.event(&PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            x,
            y,
            button,
            pressed,
            modifiers: Modifiers::empty(),
        });
    }
}

/// Presses the mirrored control named `name` as assistive technology would, once the
/// worker's tree has reached the host.
fn a11y_click(r: &mut SoftwareRunner<Shell>, name: &str) {
    let start = Instant::now();
    loop {
        r.frame([0.; 4]).unwrap();
        let press = r
            .window
            .accessibility_specs()
            .iter()
            .find(|s| !s.hidden && !s.disabled && s.name.as_deref() == Some(name))
            .and_then(|s| s.on_click.clone());
        if let Some(press) = press {
            press(&mut r.window, &mut r.app);
            r.app.flush_effects();
            return;
        }
        assert!(start.elapsed().as_secs() < 60, "{name} was never mirrored");
        std::thread::sleep(Duration::from_millis(12));
    }
}

pub(super) fn run(
    build: impl FnOnce(&mut App) -> Entity<Shell>,
    root: &Path,
    bus: Arc<Mutex<NodeBus>>,
    beam: bool,
) {
    let mut r = SoftwareRunner::new((880, 420), 1., build).unwrap();
    r.load_bundled_fonts().unwrap();
    until(&mut r, "both live", |shell, _| {
        shell.sections.iter().all(|s| s.frame.is_some())
    });
    let initial = r
        .root
        .read(&r.app)
        .sections
        .iter()
        .map(|s| s.pane.core.view().session.active.unwrap())
        .collect::<Vec<_>>();
    let selected = |topic: &str, value: &str| {
        bus.lock()
            .unwrap()
            .retained(topic)
            .is_some_and(|m| m.payload == value.as_bytes())
    };
    let desk_before = r.root.read(&r.app).sections[1].frame.clone().unwrap();
    click(&mut r, 60., 130., 1);
    until(&mut r, "Opening cued", |shell, _| {
        selected("scene/selected", "Opening")
            && shell.sections[1].frame.as_ref().unwrap().pixels != desk_before.pixels
    });
    // The list's buttons are mirrored into the host's accessibility tree, and a screen
    // reader's Click on a mirror presses the worker's button.
    for scene in ["Soundcheck", "Opening"] {
        a11y_click(&mut r, scene);
        until(
            &mut r,
            &format!("{scene} pressed by accessibility"),
            |_, _| selected("scene/selected", scene),
        );
    }
    click(&mut r, 493., 128., 2);
    until(&mut r, "desk control inspected", |shell, app| {
        let fix = shell.sections[1].fix.read(app);
        fix.is_open() && fix.active_target().name.as_deref() == Some("Take live")
    });
    let fix = r.root.read(&r.app).sections[1].fix.clone();
    assert_eq!(
        fix.read(&r.app).config().project_root,
        root.join("scene-desk")
    );
    assert_eq!(fix.read(&r.app).active_target().pointer.x, px(53.));
    assert!(!r.root.read(&r.app).sections[0].fix.read(&r.app).is_open());
    let path = fix.read(&r.app).config().project_root.join("src/app.rs");
    r.app.update_entity(&fix, |f, cx| f.close(cx));
    r.frame([0.; 4]).unwrap();
    fs::write(&path, "compile_error!(\"broken edit\");").unwrap();
    until(&mut r, "bad edit rejected", |shell, _| {
        shell.sections[1]
            .pane
            .core
            .view()
            .build
            .last
            .as_ref()
            .is_some_and(|b| !b.ok)
    });
    assert_eq!(
        r.root.read(&r.app).sections[1]
            .pane
            .core
            .view()
            .session
            .active,
        Some(initial[1])
    );
    let old = r.root.read(&r.app).sections[1].frame.clone().unwrap();
    click(&mut r, 56., 178., 1);
    until(&mut r, "sibling still responds", |s, _| {
        selected("scene/selected", "Encore")
            && s.sections[1].frame.as_ref().unwrap().pixels != old.pixels
    });
    click(&mut r, 493., 128., 1);
    until(&mut r, "last good desk still responds", |_, _| {
        selected("scene/live", "Encore")
    });
    // Fail after registering on the socket, before the candidate can publish its first frame.
    let broken_start = SOURCES[1].1.replace(
        "cx.every(",
        "if !view.bus.node_name().is_empty() { std::process::exit(1) } cx.every(",
    );
    assert_ne!(broken_start, SOURCES[1].1);
    fs::write(&path, broken_start).unwrap();
    until(&mut r, "candidate failed after connecting", |shell, _| {
        matches!(
            shell.sections[1].pane.core.view().notice,
            Some(Notice::CandidateFailed { .. })
        )
    });
    assert_eq!(
        r.root.read(&r.app).sections[1]
            .pane
            .core
            .view()
            .session
            .active,
        Some(initial[1])
    );
    let old = r.root.read(&r.app).sections[1].frame.clone().unwrap();
    if beam {
        let status = std::process::Command::new("elixir")
            .args(["-e", include_str!("cue.exs"), "--"])
            .arg(root.join("bus"))
            .status()
            .expect("Elixir is required for --check-beam");
        assert!(status.success());
    } else {
        click(&mut r, 60., 80., 1);
    }
    until(&mut r, "new selection", |s, _| {
        selected("scene/selected", "Soundcheck")
            && s.sections[1].frame.as_ref().unwrap().pixels != old.pixels
    });
    // Compare the rendered cue line across the swap. The heading above it changes.
    let before = r.root.read(&r.app).sections[1].frame.clone().unwrap();
    fs::write(&path, SOURCES[1].1.replace("Stage", "Preview")).unwrap();
    until(&mut r, "desk swapped", |shell, _| {
        shell.sections[1]
            .pane
            .core
            .view()
            .session
            .active
            .is_some_and(|w| w != initial[1])
    });
    until(&mut r, "cue redrawn", |shell, _| {
        let frame = shell.sections[1].frame.as_ref().unwrap();
        let stride = frame.width as usize * 4;
        frame.pixels[64 * stride..100 * stride] == before.pixels[64 * stride..100 * stride]
            && frame.pixels[..60 * stride] != before.pixels[..60 * stride]
    });
    click(&mut r, 493., 128., 1);
    until(&mut r, "retained selection recovered", |_, _| {
        selected("scene/live", "Soundcheck")
    });
    click(&mut r, 56., 178., 2);
    until(&mut r, "list control inspected", |shell, app| {
        let fix = shell.sections[0].fix.read(app);
        fix.is_open() && fix.active_target().name.as_deref() == Some("Encore")
    });
    let list = r.root.read(&r.app).sections[0].fix.clone();
    assert_eq!(
        list.read(&r.app).config().project_root,
        root.join("scene-list")
    );
    assert!(!fix.read(&r.app).is_open());
    r.app.update_entity(&list, |f, cx| f.close(cx));
    let sibling = r.root.read(&r.app).sections[0].pane.core.view();
    assert_eq!(sibling.session.active, Some(initial[0]));
    assert_eq!(sibling.build.gen, 1);
    for size in [(660, 320), (1024, 576), (1680, 945), (760, 540)] {
        r.resize(size, 1.).unwrap();
        until(&mut r, "resized", |shell, _| {
            shell.sections.iter().all(|s| {
                let f = s.frame.as_ref().unwrap();
                f.width == size.0 / 2 && f.height == size.1 - FOOTER as u32
            })
        });
    }
}
