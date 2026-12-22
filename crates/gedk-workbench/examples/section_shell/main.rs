//! Can one window keep two real GEDK sandboxes interactive across a bad edit and a
//! worker swap? Watch for crossed input, lost retained state and sibling rebuilds.
//! Keep pixels local to each section. Only small domain messages cross the bus.

mod check;

use gedk::{prelude::*, ImageSource};
use gedk_workbench::ui::{
    workbench::{
        preview_target, refine_hit,
        section_pane::{
            a11y_proxies, forward_keys, forward_pointer, local, A11yClick, PaneLens, SectionPane,
        },
    },
    AutoRegisterT3Transport,
};
use gedk_workbench::workbench::{
    host::RgbaFrame,
    node_bus::{LocalSocketBridge, NodeBus},
    project,
    session::Notice,
    template,
    worker, Core, WorkbenchConfig,
};
use std::{
    fs,
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const SOURCES: [(&str, &str); 2] = [
    ("scene-list", include_str!("list.rs")),
    ("scene-desk", include_str!("desk.rs")),
];

fn start(
    root: &Path,
    cfg: &WorkbenchConfig,
    sock: &Path,
) -> Result<Vec<Core>, Box<dyn std::error::Error>> {
    let kit = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../gedk")
        .canonicalize()?;
    let mut cores = vec![];
    for (name, source) in SOURCES {
        let dir = root.join(name);
        let manifest = dir.join("Cargo.toml");
        if !manifest.exists() {
            template::create_sandbox_app(&dir, name, &kit)?;
            fs::write(dir.join("src/app.rs"), source)?;
        }
        eprintln!("{}: {}", name, dir.display());
        let d = project::discover(&cfg.cargo, &manifest)?;
        let t = d
            .targets
            .iter()
            .find(|t| t.package == name)
            .ok_or_else(|| format!("No sandbox for {name}"))?;
        let mut core = Core::new(cfg.clone());
        core.set_offline(true);
        core.set_node_bus_sock(Some(sock.into()));
        core.set_visible(true);
        core.set_a11y_mirror(true);
        core.open(&d, t);
        cores.push(core);
    }
    Ok(cores)
}

struct Section {
    pane: SectionPane,
    frame: Option<Arc<RgbaFrame>>,
    fix: Entity<FixHereController>,
    status: String,
}

struct Shell {
    sections: Vec<Section>,
    _bridge: LocalSocketBridge,
}

impl Shell {
    fn create(app: &mut App, cores: Vec<Core>, bridge: LocalSocketBridge) -> Entity<Self> {
        let transport = Arc::new(AutoRegisterT3Transport::new(
            gedk_workbench::config::default_t3_path(),
            std::env::var_os("T3CODE_HOME").map(Into::into),
        ));
        app.new_entity(|cx| {
            let sections = cores
                .into_iter()
                .enumerate()
                .map(|(i, core)| {
                    let view = core.view();
                    let config = FixHereConfig::for_t3_code(
                        SOURCES[i].0,
                        view.discovery.unwrap().workspace_root.clone(),
                    )
                    .transport(transport.clone())
                    .vendored_gedk(None)
                    .default_use_worktree(false);
                    Section {
                        pane: SectionPane::new(core, cx.focus_handle().tab_index(i as i32)),
                        frame: None,
                        fix: cx.new_entity(|cx| FixHereController::new(config, cx)),
                        status: "Starting…".into(),
                    }
                })
                .collect();
            cx.every(Duration::from_millis(16), Self::poll).detach();
            Self {
                sections,
                _bridge: bridge,
            }
        })
    }

    fn fix_at(
        &mut self,
        index: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.stop_propagation();
        let section = &mut self.sections[index];
        let pos = local(window, event.position);
        let size = window.current_dispatch_bounds().unwrap().size;
        let bounds = Bounds::new(point(px(0.), px(0.)), size);
        let mut target = preview_target(&section.pane.core.view(), pos, bounds);
        target.app_context.push((
            "Section".into(),
            "Edit src/app.rs in this project. Keep the retained scene/selected and scene/live \
             topics (UTF-8 scene names). The host reloads this section on save."
                .into(),
        ));
        let revision = section.fix.update(cx, |fix, cx| {
            fix.open_for_target(target, FixHereScope::App, window, cx);
            fix.target_revision()
        });
        section.pane.core.inspect_at(revision, pos);
        cx.notify();
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        for s in &mut self.sections {
            let poll = s.pane.core.poll(Instant::now());
            if let Some(frame) = poll.new_frame {
                s.frame = Some(frame);
                cx.notify();
            }
            if let Some((revision, hit)) = s.pane.core.take_inspected() {
                s.fix.update(cx, |fix, cx| {
                    let mut target = fix.active_target().clone();
                    refine_hit(&mut target, &hit);
                    fix.refine_target(revision, target, cx);
                });
            }
            if poll.changed {
                let v = s.pane.core.view();
                let status = if v.build.running {
                    format!("Building v{}…", v.build.gen)
                } else if let Some(Notice::Reloaded { secs, .. }) = v.notice {
                    format!(
                        "Live v{}   /   Reloaded in {secs:.1} s",
                        v.session.gen_running.unwrap_or_default()
                    )
                } else if let Some(n) = v.notice {
                    n.to_string()
                } else if let Some(gen) = v.session.gen_running {
                    format!("Live v{gen}")
                } else {
                    "Starting…".into()
                };
                if status != s.status {
                    eprintln!("{}  {status}", v.target.unwrap().package);
                    if let Some(d) = v.diagnostics.first().filter(|_| !v.build.running) {
                        eprintln!("{}", d.heading());
                    }
                    s.status = status;
                    cx.notify();
                }
            }
        }
    }
}

const FOOTER: f32 = 36.;

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let size = window.viewport_size();
        let width = size.width.0 / self.sections.len() as f32;
        let height = size.height.0 - FOOTER;
        let mut row = div()
            .size_full()
            .flex()
            .bg(rgb(0x101419))
            .text_color(rgb(0xd9dee4))
            .font_family("Inter");
        for (i, s) in self.sections.iter_mut().enumerate() {
            let (w, h) = (
                width.clamp(1., 4096.) as u32,
                height.clamp(1., 4096.) as u32,
            );
            let vp = s.pane.core.view().session.viewport;
            if (vp.width, vp.height) != (w, h) {
                s.pane.core.set_viewport(w, h, 1.);
            }
            let name = SOURCES[i].0;
            // Opening a dialog synchronously blurs the pane inside its mouse listener.
            // Read focus here so that blur never re-enters the leased shell entity.
            s.pane.sync_focus(window);
            let lens: PaneLens<Self> =
                Rc::new(move |this: &mut Self| Some(&mut this.sections[i].pane));
            let pane = div()
                .id(name)
                .w_full()
                .h(px(height))
                .overflow_hidden()
                .relative()
                .track_focus(&s.pane.focus)
                .a11y_role(AccessibilityRole::Region)
                .a11y_name(name)
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, e, win, cx| {
                        this.fix_at(i, e, win, cx);
                    }),
                );
            let pane = forward_pointer(pane, cx, lens.clone(), false);
            let mut pane =
                forward_keys(pane, cx, lens, None).when_some(s.frame.as_ref(), |d, f| {
                    let source = ImageSource::from_rgba(f.width, f.height, f.pixels.clone());
                    d.child(img(source).size_full())
                });
            // Mirror the worker's controls so a screen reader can read and press them.
            if let Some(tree) = s.pane.core.a11y_tree() {
                let shell = cx.weak_entity();
                let click: A11yClick = Rc::new(move |app, at| {
                    let _ = shell.update(app, |this, _| this.sections[i].pane.click(at));
                });
                let (proxies, focused) = a11y_proxies(name, &tree, click);
                pane = pane
                    .children(proxies)
                    .when_some(focused, |d, key| d.a11y_active_descendant(key));
            }
            row = row.child(
                div()
                    .w(px(width))
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(pane)
                    .child(
                        div()
                            .h(px(FOOTER))
                            .px(px(14.))
                            .flex()
                            .items_center()
                            .text_size(px(12.))
                            .child(
                                TextElement::new(format!("{name}   /   {}", s.status)).truncate(),
                            ),
                    ),
            );
        }
        if let Some(s) = self
            .sections
            .iter()
            .find(|s| s.fix.read(cx.app()).is_open())
        {
            row.fix_here_host(&s.fix).into_any_element()
        } else {
            row.into_any_element()
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arg = std::env::args_os().nth(1);
    if arg.as_deref() == Some("--workbench-worker".as_ref()) {
        worker::run()
    }
    let beam = arg.as_deref() == Some("--check-beam".as_ref());
    let check = beam || arg.as_deref() == Some("--check".as_ref());
    if arg.is_some() && !check {
        return Err("expected --check or --check-beam".into());
    }
    let cfg = WorkbenchConfig::for_desk(&gedk_workbench::config::default_data_dir());
    let scratch = tempfile::Builder::new()
        .prefix("gedk-sections-")
        .tempdir()?;
    let root = if check {
        scratch.path().to_path_buf()
    } else {
        cfg.data_dir.join("section-shell")
    };
    let bus = Arc::new(Mutex::new(NodeBus::new()));
    let bridge = LocalSocketBridge::start(scratch.path().join("bus"), bus.clone())?;
    eprintln!("Node Bus: {}", bridge.path().display());
    let cores = start(&root, &cfg, bridge.path())?;
    let build = |app: &mut App| Shell::create(app, cores, bridge);
    if check {
        check::run(build, &root, bus, beam);
    } else {
        gedk::run(
            WindowOptions {
                title: "GEDK · Scene desk · Right-click a section to fix it".into(),
                width: 800,
                height: 360,
                min_size: Some((660, 320)),
                max_size: Some((8192, 4096)),
                ..Default::default()
            },
            |cx| build(cx.app),
        )?;
    }
    Ok(())
}
