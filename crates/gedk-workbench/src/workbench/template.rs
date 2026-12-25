//! The "New module" template: a counter-shaped module that carries state on its first save.

use std::fs;
use std::path::{Path, PathBuf};

use super::adapter::toml_str;

/// Marker line identifying the Workbench instructions block inside a workspace's `AGENTS.md`.
pub const AGENTS_MARKER: &str = "<!-- btv-workbench-agents:v1 -->";
/// Delimiters for the active Workbench rails block inside `AGENTS.md` (updated when rails change).
pub const AGENTS_RAILS_START: &str = "<!-- btv-workbench-rails:start -->";
pub const AGENTS_RAILS_END: &str = "<!-- btv-workbench-rails:end -->";

/// Shared by Build, Fix Right Here and the workspace instructions.
pub const ACTIVITY_RAIL: &str = r#"Interaction designer — Map each wait to real state. For a local command keep its label, focus and hit box fixed and reserve a 14–18 px Ring. For agent or background work use Dots or Rays with the current step from events. Show approvals and questions as actionable, still states. For missing content use skeletons matching final geometry. Keep usable content during refresh. Use progress_indicator(...).value(fraction) only for a measured total.
Motion designer — Choose one focal movement per task, using the selected theme's accent. For expressive waits try Wave, Helix, Grid, Ripple or Infinity. Keep audio meters and transport driven by real signal. Remove loops on success, failure, cancellation and input waits. Replace them with a result or recovery action. Respect reduced motion and avoid timers in paint.
Accessibility reviewer — Give each task one named busy region. Keep placeholders decorative. Announce state changes once, never elapsed ticks. Leave Stop or Retry reachable by keyboard.
Visual reviewer — Batch related states in one offscreen GEDK view. Check compact and final sizes, both themes, start, mid-loop, wrap, interruption, reduced motion and completion. Verify labels, nonblank pixels, stable bounds and no animation requests after settling."#;

/// Verified `gedk` API cheat sheet injected when the API cheat-sheet rail is active.
pub const GEDK_API_CHEAT_SHEET: &str = r#"Import: `use gedk::prelude::*;`
Theme: read `let theme = window.theme(cx.app());` (surfaces: `background`, `surface`, `surface_elevated`, `surface_hover`, `surface_active`, `input_background`; borders: `border`, `border_strong`, `focus_ring`; text: `text`, `text_muted`, `text_on_accent`, `text_disabled`; accents: `accent`, `accent_hover`, `accent_active`, `danger`, `success`, `warning`; colors: `rgb(0xRRGGBB)`, `rgba(0xRRGGBBAA)`, `white()`, `black()`, `transparent_black()`).
Layout (`div()`): `.size_full()`, `.w_full()`, `.h_full()`, `.w(px(..))`, `.h(px(..))`, `.min_w(px(..))`, `.min_h(px(0.0))`, `.max_w(px(..))`, `.flex()`, `.flex_row()`, `.flex_col()`, `.flex_wrap()`, `.flex_1()`, `.items_start()`, `.items_center()`, `.items_end()`, `.justify_start()`, `.justify_center()`, `.justify_between()`, `.gap(px(..))`, `.p(px(..))`, `.px(px(..))`, `.py(px(..))`, `.m(px(..))`, `.overflow_y_scroll()`, `.bg(..)`, `.border_1()`, `.border_color(..)`, `.rounded_sm()`, `.rounded_md()`, `.rounded_lg()`, `.rounded(px(..))`, `.text_color(..)`, `.text_size(px(..))`, `.font_weight(FontWeight::BOLD|SEMIBOLD|MEDIUM|NORMAL)`, `.hover(|s| ..)`, `.when(cond, |d| ..)`, `.child(..)`, `.children(iter)`.
Controls: `button("id", "Label").primary()/.secondary()/.ghost().track_focus(&focus).on_click(cx.listener(..))`, `checkbox("id", "Label", checked).on_change(cx.value_listener(..))`, `switch("id", "Label", on).on_change(cx.value_listener(..))`, `slider("id", val, 0.0..=100.0).step(1.0).label("..").on_change(cx.value_listener(..))`, `tabs("id", idx).items(["A", "B"]).on_change(cx.value_listener(..))`, `progress_indicator("id").label("..").value(0.5).width(px(240.0))`, `text_input(&entity)` / `text_area(&entity)` (entity via `cx.new_entity(|icx| TextInputState::new(icx).placeholder(".."))`; read with `entity.read(cx).text()`, mutate with `entity.update(cx, |s, _| s.clear())` or `.set_text(..)`, handle Enter with `.on_submit(|text, win, app| ..)`; style `.bg(..)` and `.text_color(..)` explicitly on custom light/dark palettes), `select("id", sel).label("..").option(SelectOption::new("k", "Label"))`, `radio_group("id", "Label").horizontal().child(radio("r1", "Opt", sel == 0).on_select(..))`.
For pending work, `activity_indicator("scan", "Scanning files").pattern(ActivityPattern::Ring).size(px(16.)).color(theme.accent)` animates while visible. For a status that already has a name, add `ActivityPattern::Dots.decoration(px(16.), theme.accent)` beside it. Optional indicator settings include `.period(std::time::Duration::from_millis(1200))` and `.phase(0.25)` for a still. `skeleton(px(120.), px(12.))` is decorative. For a grouped canvas use `let sweep = Shimmer::new(window, bounds);` once, then `sweep.paint(window, part_bounds, px(3.), theme.text.opacity(0.14));` per part.
Wavetables: `wavetable("osc-a", &self.tables, self.table).position(self.position).look(WavetableStyle::for_design("studio-heritage-v1").unwrap()).on_select(cx.value_listener(..)).on_position(cx.value_listener(..)).w(px(320.)).h(px(200.))` picks a table and draws it in 3D. `self.tables` is an `Rc<[Wavetable]>` from `Wavetable::factory().into()` or `Wavetable::decode(name, &bytes)`. Pass the sounding position with `.live(Some(p))`. Without `.look(..)` it follows the theme. `impulse_response("space", &self.spaces, self.space).length(self.length).on_select(..).on_length(..)` does the same for an `Rc<[ImpulseResponse]>` from `ImpulseResponse::installed().into()`.
Surgical edits: keep the target entry points intact  in `src/lib.rs`; register any new `src/<name>.rs` file with `pub mod <name>;` in `src/lib.rs`.
Verify: run `cargo check --offline -p <name>` before finishing so the Workbench loads a clean build on the first frame."#;

/// How an agent splits an app into views, declares them, and keeps a change to one view from
/// spilling into the others. The Workbench reads the manifest keys and the `Option:` lines, so
/// `project::parse_metadata` and `ui::workbench::scope` must agree with this text.
pub const VIEW_RAIL: &str = r#"Every new app has a canvas of its own in the Workbench, and every view of the app is a frame on it. Decide how many views the app needs before you write code. This applies to new apps: leave an app that declares no views as it is unless you are asked to split it.

**How to split**

- Give each view one moment of use: what someone does before, during or after the main job. Someone should be able to say what a view is for in a few words.
- Keep controls that are used together in the same view. Do not make someone switch views in the middle of one action.
- Move setup, libraries and rarely used settings out of the view people look at while they work.
- One view is the right answer for a small tool. Do not add views to look complete. Most apps need one to four.

**Declare the plan first**

Write every view into `<name>/Cargo.toml` before you build any of them. The Workbench draws each planned view on the canvas at once, so people can correct the plan while you work.

```toml
[lib]
crate-type = ["rlib"]

[package.metadata.workbench]
title = "Rehearsal player"

[[package.metadata.workbench.views]]
id = "setlist"
title = "Setlist"
purpose = "Pick tonight's songs"
when = "Before the band starts"
shows = "Songs in order, their length and what is ready"
leaves_out = "Transport and mixing"
opens = [{ view = "rehearse", label = "Play" }]

[[package.metadata.workbench.views]]
id = "rehearse"
title = "Rehearse"
purpose = "Follow the song and loop a section"
when = "While playing"
shows = "The current section, the next one and the loop"
leaves_out = "Editing sections"
opens = [{ view = "setlist", label = "Done" }]
```

`id` is short kebab-case. `opens` lists the views someone can go to from this one, and `label` names the control that takes them there. Use this format for an app with one view too.

**Then build one view at a time**

1. Start with a crate that compiles: `<name>/Cargo.toml` with the plan, a `<name>/src/lib.rs` that holds only `window_options`, and the member in the workspace manifest. Design every view for the size `window_options` gives.
2. Put each view in `src/views/<id>.rs` as a `HostView`. The crate stays a plain `rlib` and exports no entry point for its views, whatever another section says: the Workbench generates a host for each view.

```rust
// src/views/setlist.rs
use gedk::host::{Edits, HostState, HostView};
use gedk::prelude::*;

pub struct Setlist {
    state: HostState,
    edits: Edits,
    focus: FocusHandle,
}

impl HostView for Setlist {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            state: HostState::default(),
            edits: Edits::default(),
            focus: cx.focus_handle().tab_index(0),
        }
    }
    fn state(&mut self) -> &mut HostState {
        &mut self.state
    }
    fn edits(&self) -> &Edits {
        &self.edits
    }
    fn edits_mut(&mut self) -> &mut Edits {
        &mut self.edits
    }
}

// Then `impl Render for Setlist`, as for any view.
```

3. When a view compiles, add `panel = "crate::views::<id>::<Type>"` to its entry. That is what makes it run on the canvas. Finish one view before you start the next.
4. Each view runs in a process of its own on the canvas. Keep the shared model in `src/model.rs` with the same sample data for every view, and store what they share in one file.
5. Last, add `src/app.rs` with an `AppView` that holds every view as an entity, shows one at a time and moves between them along `opens`. That is the app people run outside the Workbench. A view asks for another one with an event, which does nothing on the canvas:

```rust
// src/model.rs: a view asks to open another one.
pub struct Open(pub &'static str);

// src/views/setlist.rs, on its "Play" button:
impl EventEmitter<Open> for Setlist {}
button("play", "Play").on_click(cx.listener(|_, _, _, cx| cx.emit(Open("rehearse"))))

// src/app.rs, in `AppView::new`, for each view:
let setlist = cx.new_entity(Setlist::new);
cx.subscribe(&setlist, |this, _, to: &Open, cx| this.go(to, cx)).detach();

// src/lib.rs, beside `window_options`:
pub fn create_app(app: &mut App) -> Entity<app::AppView> {
    app.set_theme_family(ThemeFamily::Workbench);
    let _ = app.load_bundled_fonts();
    app.new_entity(app::AppView::new)
}

// src/main.rs
fn main() -> gedk::platform::Result<()> {
    gedk::run(rehearsal_player::window_options(), |cx| rehearsal_player::create_app(cx.app))
}
```

If a message changes the plan while you build, update `Cargo.toml` first, then go on. In your first reply, say how you split the app and why, in two or three sentences. If one view is enough, say so.

**Messages about one view**

A message that starts with `[Editing view <id>: <title>]` is about that view only. Change its file and nothing that alters another view. A message that starts with `[Editing the whole app]` may change any view.

If a change to one view would also alter another, stop before you edit and ask which views to change. Use your question tool when you have one, and name the views to change in the label of each option, such as "Setlist and Rehearse". Otherwise end your reply with one line per option and nothing after them:

```text
Option: Setlist and Rehearse | setlist, rehearse | Colours match in both views.
Option: Only Setlist | setlist | Rehearse stays as it is.
```"#;

/// One discovered Workbench Cargo sandbox crate on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxEntry {
    /// Directory name, e.g. `sandbox-12345-1`.
    pub id: String,
    /// Sandbox directory path.
    pub dir: PathBuf,
    /// Sandbox `Cargo.toml` path.
    pub manifest: PathBuf,
}

/// Returns the default root directory where GEDK Workbench stores Cargo sandboxes
/// (`$XDG_CACHE_HOME/btv/workbench/sandboxes` or `~/.cache/btv/workbench/sandboxes`).
pub fn workbench_sandboxes_dir() -> PathBuf {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/"));
            home.join(".cache")
        });
    cache.join("btv").join("workbench").join("sandboxes")
}

/// Lists active GEDK Workbench Cargo sandboxes (newest modified first), skipping sibling
/// `*-preview` harness packages.
pub fn discover_workbench_sandboxes() -> Vec<SandboxEntry> {
    let primary = workbench_sandboxes_dir();
    let found = discover_sandboxes_in(&primary);
    if !found.is_empty() {
        return found;
    }
    if let Some(home) = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        let fallback = home
            .join(".cache")
            .join("btv")
            .join("workbench")
            .join("sandboxes");
        if fallback != primary {
            return discover_sandboxes_in(&fallback);
        }
    }
    Vec::new()
}

/// Lists Workbench Cargo sandboxes under `root`, newest modified first.
pub fn discover_sandboxes_in(root: &Path) -> Vec<SandboxEntry> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut found: Vec<(std::time::SystemTime, SandboxEntry)> = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Ok(id) = entry.file_name().into_string() else {
            continue;
        };
        if !(id.starts_with("sandbox-") || id.starts_with("cargo-")) || id.ends_with("-preview") {
            continue;
        }
        let manifest = dir.join("Cargo.toml");
        let lib_rs = dir.join("src").join("lib.rs");
        if !manifest.is_file() || !lib_rs.is_file() {
            continue;
        }
        let mtime = fs::metadata(&manifest)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        found.push((mtime, SandboxEntry { id, dir, manifest }));
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
    found.into_iter().map(|(_, s)| s).collect()
}

/// Fork a self-contained Workbench sandbox without touching the source workspace.
/// The package gets its own bus identity. Keep the lib name so main.rs still imports it.
pub(crate) fn duplicate_sandbox(root: &Path, target: &super::project::Target, ok: &Path) -> Result<(PathBuf,String),String> {
    fn copy_tree(src:&Path,dst:&Path) -> std::io::Result<()> {
        fs::create_dir(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            let to = dst.join(entry.file_name());
            let kind = entry.file_type()?;
            if kind.is_dir() { copy_tree(&entry.path(),&to)?; }
            else if kind.is_file() { fs::copy(entry.path(),to)?; }
            else {return Err(std::io::Error::other("Linked assets require a manual copy"));}
        }
        Ok(())
    }
    let src = target.manifest.parent().ok_or("Missing sandbox directory")?;
    fs::create_dir_all(root).map_err(|e| could_not("create",root,&e))?;
    let dir = tempfile::Builder::new().prefix("sandbox-").tempdir_in(root).map_err(|e| could_not("create",root,&e))?;
    let suffix = dir.path().file_name().unwrap().to_string_lossy();
    let package = format!("{}-copy-{}",target.package, suffix.trim_start_matches("sandbox-").to_ascii_lowercase());
    for folder in ["src","assets","resources","tests","examples"] {
        let from = src.join(folder);
        if !from.exists() {continue;}
        if from.is_symlink() {return Err(format!("Cannot duplicate linked folder {folder}"));}
        copy_tree(&from,&dir.path().join(folder)).map_err(|e| could_not("copy",&from,&e))?;
    }
    let manifest = dir.path().join("Cargo.toml");
    let mut body = fs::read_to_string(&target.manifest).map_err(|e|could_not("read",&target.manifest,&e))?;
    let old = format!("name = {}",toml_str(&target.package));
    if !body.lines().any(|l| l.trim()==old) { return Err("Duplicate requires a Workbench sandbox manifest.".into()); }
    body = body.replacen(&old,&format!("name = {}",toml_str(&package)),1);
    if !body.lines().any(|l|l.trim()=="[lib]") {
        body.push_str(&format!("\n[lib]\nname = {}\n",toml_str(&target.lib_name)));
    }
    body = body.replace("gedk.workspace = true",&format!("gedk = {{ path = {} }}",toml_str(&ok.to_string_lossy())));
    write_new(&manifest,&body)?;
    pin_local_gedk(&manifest,ok)?;
    let lock = super::project::checkout_of(ok).join("Cargo.lock");
    if lock.exists() { fs::copy(&lock,dir.path().join("Cargo.lock")).map_err(|e|could_not("copy",&lock,&e))?; }
    let _ = dir.keep();
    Ok((manifest,package))
}

/// Scaffolds a fresh single-binary Cargo sandbox crate in `dir`
/// (`Cargo.toml`, `src/lib.rs`, `src/node_bus.rs`, `src/app.rs`, `src/main.rs`) pinned to `ok_crate`.
pub fn create_sandbox_app(dir: &Path, name: &str, ok_crate: &Path) -> Result<PathBuf, String> {
    if !valid_name(name) {
        return Err(
            "Use lowercase letters, digits, - and _ for the name, starting with a letter.".into(),
        );
    }
    if !ok_crate.join("Cargo.toml").is_file() {
        return Err(format!("There is no gedk crate at {}.", ok_crate.display()));
    }
    if dir.join("Cargo.toml").exists() {
        return Err(format!("A sandbox already exists at {}.", dir.display()));
    }
    fs::create_dir_all(dir.join("src")).map_err(|e| could_not("create", dir, &e))?;
    let crate_ident = name.replace('-', "_");
    let manifest = dir.join("Cargo.toml");
    let cargo_toml = format!(
        r#"[package]
name = {pkg}
version = "0.1.0"
edition = "2024"
publish = false

[dependencies]
gedk = {{ path = {ok} }}
"#,
        pkg = toml_str(name),
        ok = toml_str(&ok_crate.to_string_lossy()),
    );
    let lib_rs = format!(
        r#"pub mod app;
pub mod node_bus;

use gedk::prelude::*;

pub fn window_options() -> WindowOptions {{
    WindowOptions {{
        title: {title}.into(),
        width: 1024,
        height: 720,
        ..Default::default()
    }}
}}

pub fn create_app(app: &mut App) -> Entity<app::AppView> {{
    app.set_theme_family(ThemeFamily::Workbench);
    let _ = app.load_bundled_fonts();
    app.new_entity(app::AppView::new)
}}
"#,
        title = toml_str(name),
    );
    let node_bus_rs = include_str!("node_bus_client.rs");
    let main_rs = format!(
        r#"fn main() -> gedk::platform::Result<()> {{
    gedk::run({crate_ident}::window_options(), |cx| {{
        {crate_ident}::create_app(cx.app)
    }})
}}
"#
    );
    let app_rs = format!(
        r#"use gedk::prelude::*;

use crate::node_bus::{{BusEvent, NodeBusClient}};

pub struct AppView {{
    count: u32,
    bus: Option<NodeBusClient>,
    peer_count: usize,
    last_message: String,
    focus_inc: FocusHandle,
    focus_ping: FocusHandle,
}}

impl AppView {{
    pub fn new(cx: &mut Context<Self>) -> Self {{
        let bus = NodeBusClient::connect_from_env({title});
        if let Some(ref client) = bus {{
            let _ = client.join("workbench/canvas");
            let _ = client.list_peers();
        }}
        let last_message = if bus.is_some() {{
            "Connected to Workbench Node Bus".to_owned()
        }} else {{
            "No bus connection".to_owned()
        }};
        Self {{
            count: 0,
            bus,
            peer_count: 0,
            last_message,
            focus_inc: cx.focus_handle().tab_index(0),
            focus_ping: cx.focus_handle().tab_index(1),
        }}
    }}

    fn poll_bus(&mut self) {{
        let Some(ref bus) = self.bus else {{
            return;
        }};
        for ev in bus.drain_events() {{
            match ev {{
                BusEvent::Peers(peers) => {{
                    self.peer_count = peers.iter().filter(|(_, st)| *st == 1).count();
                }}
                BusEvent::Deliver {{
                    from,
                    topic,
                    payload,
                    ..
                }} => {{
                    let text = String::from_utf8_lossy(&payload);
                    self.last_message = format!("{{from}} [{{topic}}]: {{text}}");
                }}
                BusEvent::RpcCall {{
                    req_id,
                    from,
                    method,
                    ..
                }} => {{
                    let (ok, reply) = match method.as_str() {{
                        "ping" => (true, b"pong".to_vec()),
                        "stats" => (
                            true,
                            format!("count={{}};last={{}}", self.count, self.last_message)
                                .into_bytes(),
                        ),
                        _ => (false, format!("unknown method: {{method}}").into_bytes()),
                    }};
                    let _ = bus.rpc_reply(req_id, &from, ok, &reply);
                }}
                BusEvent::RpcReply {{
                    from, ok, payload, ..
                }} => {{
                    let text = String::from_utf8_lossy(&payload);
                    self.last_message = format!(
                        "rpc {{}} from {{from}}: {{text}}",
                        if ok {{ "ok" }} else {{ "err" }}
                    );
                }}
                BusEvent::Error {{ code, message }} => {{
                    self.last_message = format!("bus error {{code}}: {{message}}");
                }}
                BusEvent::Disconnected => {{
                    self.last_message = "Node Bus disconnected".to_owned();
                }}
            }}
        }}
    }}
}}

impl Render for AppView {{
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {{
        self.poll_bus();
        let theme = window.theme(cx.app());
        let on_inc = cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {{
            this.count += 1;
            if let Some(ref bus) = this.bus {{
                let payload = format!("count={{}}", this.count);
                let _ = bus.publish("workbench/canvas", payload.as_bytes(), true);
                let _ = bus.list_peers();
            }}
            cx.notify();
        }});
        let on_ping = cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {{
            if let Some(ref bus) = this.bus {{
                let payload = format!("ping from {{}}", bus.node_name());
                let _ = bus.publish("workbench/canvas", payload.as_bytes(), true);
                let _ = bus.list_peers();
            }}
            cx.notify();
        }});
        let status = match &self.bus {{
            Some(_) => format!("{{}} online", self.peer_count.max(1)),
            None => "Standalone".to_owned(),
        }};
        let compact = window.viewport_size().width.0 < 420.0;
        let inset = px(if compact {{ 16.0 }} else {{ 28.0 }});
        div()
            .size_full().flex().flex_col().overflow_y_scroll()
            .font_family("Inter").bg(theme.background).text_color(theme.text)
            .child(
                div().w_full().flex().items_center().gap(px(12.0)).px(inset).py(px(16.0))
                    .bg(theme.surface).border_b_1().border_color(theme.border)
                    .child(div().flex_1().min_w(px(0.0)).text_size(px(16.0))
                        .font_weight(FontWeight::SEMIBOLD).child(TextElement::new({title}).truncate()))
                    .child(div().text_size(px(12.0)).text_color(theme.text_muted).child(status)),
            )
            .child(
                div().w_full().flex_1().flex().flex_col().justify_center().items_center().p(inset)
                    .child(div().w_full().max_w(px(520.0)).flex().flex_col()
                        .a11y_role(AccessibilityRole::Region).a11y_name("Counter")
                        .child(div().text_color(theme.text_muted).text_size(px(13.0)).child("Count"))
                        .child(div().text_size(px(64.0)).font_weight(FontWeight::BOLD)
                            .text_color(theme.accent).child(self.count.to_string()))
                        .child(div().mt(px(18.0)).flex().flex_wrap().gap(px(8.0))
                            .child(button("sandbox-inc", "Increment & Publish").primary()
                                .track_focus(&self.focus_inc).on_click(on_inc))
                            .child(button("sandbox-ping", "Ping Mesh").secondary()
                                .disabled(self.bus.is_none())
                                .track_focus(&self.focus_ping).on_click(on_ping)))
                        .child(div().mt(px(28.0)).pt(px(16.0)).border_t_1().border_color(theme.border)
                            .flex().flex_col().gap(px(6.0)).text_size(px(12.0))
                            .child("Node Bus")
                            .child(div().text_color(theme.text_muted)
                                .child(TextElement::new(self.last_message.clone()).break_words())))),
            )
    }}
}}
"#,
        title = toml_str(name),
    );
    write_new(&manifest, &cargo_toml)?;
    write_new(&dir.join("src/lib.rs"), &lib_rs)?;
    write_new(&dir.join("src/node_bus.rs"), node_bus_rs)?;
    write_new(&dir.join("src/app.rs"), &app_rs)?;
    write_new(&dir.join("src/main.rs"), &main_rs)?;
    // Seed Cargo.lock from gedk's repo root when available so `--offline` builds immediately.
    if let Some(repo_root) = ok_crate.parent().and_then(Path::parent) {
        let lock = repo_root.join("Cargo.lock");
        if lock.is_file() {
            let _ = fs::copy(lock, dir.join("Cargo.lock"));
        }
    }
    Ok(manifest)
}

/// Hard rail: ensures `manifest` keeps its `gedk` dependency pinned to a valid local
/// path crate (preserving an existing valid local path, rewriting registry/git/broken specs,
/// and restoring a deleted `gedk` dependency under `[dependencies]` on non-workspace
/// package manifests). Returns `Ok(true)` if the file was updated.
pub fn pin_local_gedk(manifest: &Path, ok_crate: &Path) -> Result<bool, String> {
    let text = fs::read_to_string(manifest).map_err(|e| could_not("read", manifest, &e))?;
    // Leave workspace-inherited `gedk.workspace = true` members alone.
    if text.lines().any(|l| l.trim().starts_with("gedk.workspace")) {
        return Ok(false);
    }
    let manifest_dir = manifest.parent().unwrap_or_else(|| Path::new("."));
    let pinned_line = format!(
        "gedk = {{ path = {} }}",
        toml_str(&ok_crate.to_string_lossy())
    );
    let mut changed = false;
    let mut found = false;
    let mut out_lines: Vec<String> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("gedk")
            && trimmed
                .strip_prefix("gedk")
                .is_some_and(|r| r.trim_start().starts_with('='))
        {
            found = true;
            // Preserve any existing valid local path dependency so sandboxes keep their
            // own gedk checkout and Cargo.lock intact.
            let already_valid_local = trimmed
                .split_once("path")
                .and_then(|(_, rest)| rest.trim_start().strip_prefix('='))
                .map(str::trim_start)
                .and_then(|rest| {
                    if let Some(inner) = rest.strip_prefix('"') {
                        inner.split_once('"').map(|(p, _)| p)
                    } else if let Some(inner) = rest.strip_prefix('\'') {
                        inner.split_once('\'').map(|(p, _)| p)
                    } else {
                        None
                    }
                })
                .map(|p| {
                    let p = Path::new(p);
                    if p.is_absolute() {
                        p.to_path_buf()
                    } else {
                        manifest_dir.join(p)
                    }
                })
                .is_some_and(|p| p.join("Cargo.toml").is_file());
            if already_valid_local || trimmed == pinned_line {
                out_lines.push(line.to_owned());
            } else {
                out_lines.push(pinned_line.clone());
                changed = true;
            }
        } else {
            out_lines.push(line.to_owned());
        }
    }
    if !found {
        // Restore deleted `gedk` dependency on standalone package manifests.
        let has_package = out_lines.iter().any(|l| l.trim() == "[package]");
        if !has_package {
            return Ok(false);
        }
        if let Some(deps_idx) = out_lines.iter().position(|l| l.trim() == "[dependencies]") {
            out_lines.insert(deps_idx + 1, pinned_line);
        } else {
            if out_lines.last().is_some_and(|l| !l.trim().is_empty()) {
                out_lines.push(String::new());
            }
            out_lines.push("[dependencies]".to_owned());
            out_lines.push(pinned_line);
        }
        changed = true;
    }
    if changed {
        let mut updated = out_lines.join("\n");
        if text.ends_with('\n') || !updated.ends_with('\n') {
            updated.push('\n');
        }
        replace(manifest, &updated)?;
    }
    Ok(changed)
}

/// Packages a clean single-binary Cargo sandbox directory into `out_zip`, excluding build
/// caches, preview harnesses, VCS metadata, and logs.
pub fn export_sandbox_zip(sandbox_dir: &Path, out_zip: &Path) -> Result<PathBuf, String> {
    if !sandbox_dir.join("Cargo.toml").is_file() {
        return Err(format!(
            "No Cargo.toml found in sandbox directory {}.",
            sandbox_dir.display()
        ));
    }
    if let Some(parent) = out_zip.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| could_not("create", parent, &e))?;
        }
    }
    if out_zip.exists() {
        let _ = fs::remove_file(out_zip);
    }
    let output = std::process::Command::new("zip")
        .current_dir(sandbox_dir)
        .args([
            "-r",
            &out_zip.to_string_lossy(),
            ".",
            "-x",
            "target/*",
            ".preview/*",
            "nerves-export/*",
            "node_modules/*",
            ".git/*",
            "*.log",
        ])
        .output()
        .map_err(|e| format!("Could not run `zip`: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("`zip` failed: {}", stderr.trim()));
    }
    Ok(out_zip.to_path_buf())
}

/// Writes or updates the delimited active rails block inside `ws/AGENTS.md` without disturbing
/// any user-authored sections.
pub fn sync_agents_rails(ws: &Path, rails_body: &str) -> Result<(), String> {
    ensure_agents_md(ws)?;
    let path = ws.join("AGENTS.md");
    let existing = fs::read_to_string(&path).map_err(|e| could_not("read", &path, &e))?;
    let block = format!("{AGENTS_RAILS_START}\n{rails_body}\n{AGENTS_RAILS_END}\n");
    let updated = if let (Some(start), Some(end_rel)) = (
        existing.find(AGENTS_RAILS_START),
        existing.find(AGENTS_RAILS_END),
    ) {
        if end_rel >= start {
            let after = end_rel + AGENTS_RAILS_END.len();
            let after = existing[after..]
                .strip_prefix('\n')
                .map_or(after, |_| after + 1);
            format!("{}{}{}", &existing[..start], block, &existing[after..])
        } else {
            format!("{existing}\n{block}")
        }
    } else {
        let sep = if existing.ends_with('\n') { "\n" } else { "\n\n" };
        format!("{existing}{sep}{block}")
    };
    if updated != existing {
        replace_file(&path, &updated)?;
    }
    Ok(())
}

/// Converts a Rust package name into an Elixir snake_case OTP application atom name.
fn elixir_app_name(package: &str) -> String {
    let mut out = String::new();
    for ch in package.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() || !trimmed.starts_with(|c: char| c.is_ascii_lowercase()) {
        format!("ok_{trimmed}")
    } else {
        trimmed.to_owned()
    }
}

/// Converts a snake_case OTP app name into a CamelCase Elixir module name.
fn elixir_module_name(app_snake: &str) -> String {
    app_snake
        .split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect()
}

/// How an exported BEAM/Nerves OTP native Rust Port constructs its root `gedk` view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportEntry {
    /// Workbench sandbox crate exporting `pub fn create_app(app: &mut App) -> Entity<...>`.
    SandboxCreateApp,
    /// Adapter crate naming a root view function (e.g. `crate::app::workbench_root`).
    AdapterRoot(String),
}

/// Exports a clean Elixir OTP / Nerves project wrapping a Cargo sandbox crate (`create_app`)
/// as a supervised OS-process Port speaking the exact `{:packet, 4}` Workbench Node Bus
/// protocol. Follows Nerves non-BEAM compilation rules: compiles native Rust artifacts under
/// `_build/.../priv/` via a Mix compiler hook and creates zero source `priv/` directory.
pub fn export_nerves_otp_app(
    out_dir: &Path,
    package_name: &str,
    sandbox_dir: &Path,
    ok_crate: &Path,
) -> Result<PathBuf, String> {
    export_nerves_otp_app_with_entry(
        out_dir,
        package_name,
        sandbox_dir,
        ok_crate,
        ExportEntry::SandboxCreateApp,
    )
}

/// Exports a clean Elixir OTP / Nerves project using an explicit [`ExportEntry`].
pub fn export_nerves_otp_app_with_entry(
    out_dir: &Path,
    package_name: &str,
    sandbox_dir: &Path,
    ok_crate: &Path,
    entry: ExportEntry,
) -> Result<PathBuf, String> {
    if package_name.trim().is_empty() {
        return Err("Package name cannot be empty.".into());
    }
    let app_snake = elixir_app_name(package_name);
    let mod_name = elixir_module_name(&app_snake);
    let bin_name = format!("{app_snake}_port");
    let crate_ident = package_name.replace('-', "_");

    fs::create_dir_all(out_dir.join("lib").join(&app_snake))
        .map_err(|e| could_not("create", out_dir, &e))?;
    fs::create_dir_all(out_dir.join("native").join("src"))
        .map_err(|e| could_not("create", out_dir, &e))?;

    let mix_exs = format!(
        r#"defmodule {mod_name}.MixProject do
  use Mix.Project

  def project do
    [
      app: :{app_snake},
      version: "0.1.0",
      elixir: "~> 1.16",
      start_permanent: Mix.env() == :prod,
      compilers: [:rust_port] ++ Mix.compilers(),
      deps: deps()
    ]
  end

  def application do
    [
      extra_applications: [:logger],
      mod: {{{mod_name}.Application, []}}
    ]
  end

  defp deps do
    []
  end
end

defmodule Mix.Tasks.Compile.RustPort do
  @moduledoc """
  Compiles the native gedk Rust UI port into `_build/.../priv/{bin_name}`.
  Never writes into a source `priv/` directory (per Nerves non-BEAM build rules).
  """
  use Mix.Task.Compiler

  @impl true
  def run(_args) do
    build_root = Path.join(Mix.Project.build_path(), "rust_port_target")
    priv_dir = Path.join(Mix.Project.app_path(), "priv")
    manifest = Path.expand("native/Cargo.toml", File.cwd!())
    File.mkdir_p!(priv_dir)

    cargo_args = [
      "build",
      "--manifest-path",
      manifest,
      "--release",
      "--offline",
      "--target-dir",
      build_root
    ]

    cargo_args =
      case System.get_env("RUST_TARGET") do
        nil -> cargo_args
        "" -> cargo_args
        triple -> cargo_args ++ ["--target", triple]
      end

    case System.cmd("cargo", cargo_args, into: IO.stream(:stdio, :line)) do
      {{_, 0}} ->
        bin_src =
          case System.get_env("RUST_TARGET") do
            nil -> Path.join([build_root, "release", "{bin_name}"])
            "" -> Path.join([build_root, "release", "{bin_name}"])
            triple -> Path.join([build_root, triple, "release", "{bin_name}"])
          end

        bin_dst = Path.join(priv_dir, "{bin_name}")
        File.cp!(bin_src, bin_dst)
        File.chmod!(bin_dst, 0o755)
        {{:ok, []}}

      {{_, code}} ->
        Mix.raise("cargo build for {bin_name} exited with status #{{code}}")
    end
  end
end
"#
    );

    let application_ex = format!(
        r#"defmodule {mod_name}.Application do
  @moduledoc false
  use Application

  @impl true
  def start(_type, _args) do
    children = [
      %{{
        id: :btv_node_bus_pg,
        start: {{:pg, :start_link, [:btv_node_bus]}}
      }},
      {mod_name}.NodeBus,
      {mod_name}.UiPort
    ]

    opts = [strategy: :one_for_one, name: {mod_name}.Supervisor]
    Supervisor.start_link(children, opts)
  end
end
"#
    );

    let node_bus_ex = format!(
        r#"defmodule {mod_name}.NodeBus do
  @moduledoc """
  BEAM/Nerves Node Bus supervisor backed by `:pg` and Distributed Erlang (`Node.list/0`).
  Retains latest topic state across OS-process UI Port crashes and restarts, replicates
  retained topics across connected BEAM nodes, and optionally bridges to a live BTV
  Workbench `LocalSocketBridge` when `BTV_NODE_BUS_SOCK` is set.
  """
  use GenServer

  @pg_scope :btv_node_bus
  @tag_hello 0x20
  @tag_join 0x21
  @tag_publish 0x23
  @tag_rpc_call 0x24
  @tag_rpc_reply 0x25
  @tag_peers 0xA0
  @tag_deliver 0xA1

  def start_link(opts \\ []) do
    GenServer.start_link(__MODULE__, opts, name: __MODULE__)
  end

  def join(topic, pid \\ self()) do
    GenServer.call(__MODULE__, {{:join, topic, pid}})
  end

  def publish(from, topic, payload, retain \\ false, sender \\ self()) do
    GenServer.cast(__MODULE__, {{:publish, from, topic, payload, retain, sender}})
  end

  def rpc_call(req_id, from, to, method, payload) do
    GenServer.cast(__MODULE__, {{:rpc_call, req_id, from, to, method, payload}})
  end

  def rpc_reply(req_id, from, to, ok, payload) do
    GenServer.cast(__MODULE__, {{:rpc_reply, req_id, from, to, ok, payload}})
  end

  def peers do
    GenServer.call(__MODULE__, :peers)
  end

  def retained do
    GenServer.call(__MODULE__, :retained)
  end

  def retained(topic) do
    GenServer.call(__MODULE__, {{:retained, topic}})
  end

  def bridge_connected? do
    GenServer.call(__MODULE__, :bridge_connected?)
  end

  @impl true
  def init(_opts) do
    :net_kernel.monitor_nodes(true)
    {{_pg_ref, existing_peers}} = :pg.monitor(@pg_scope, :node_bus_peers)
    :pg.join(@pg_scope, :node_bus_peers, self())

    # Ask any already-connected BEAM cluster peers for their retained topic snapshot.
    for pid <- existing_peers, pid != self() do
      send(pid, {{:sync_retained, self()}})
    end

    node_name = "{package_name}@" <> Atom.to_string(node())
    bridge_sock = maybe_connect_bridge(node_name)

    {{:ok,
      %{{
        node_name: node_name,
        retained: %{{}},
        peers: [node() | Node.list()],
        bridge_sock: bridge_sock,
        bridge_peers: []
      }}}}
  end

  @impl true
  def handle_call({{:join, topic, pid}}, _from, state) do
    :pg.join(@pg_scope, topic, pid)

    if is_binary(topic) and state.bridge_sock != nil do
      bridge_send(
        state.bridge_sock,
        <<@tag_join, byte_size(state.node_name)::16-big, state.node_name::binary,
          byte_size(topic)::16-big, topic::binary>>
      )
    end

    retained = Map.get(state.retained, topic)
    {{:reply, retained, state}}
  end

  def handle_call(:peers, _from, state) do
    beam_peers = [node() | Node.list()]
    {{:reply, Enum.uniq(beam_peers ++ state.bridge_peers), state}}
  end

  def handle_call(:retained, _from, state) do
    {{:reply, state.retained, state}}
  end

  def handle_call({{:retained, topic}}, _from, state) do
    {{:reply, Map.get(state.retained, topic), state}}
  end

  def handle_call(:bridge_connected?, _from, state) do
    {{:reply, state.bridge_sock != nil, state}}
  end

  @impl true
  def handle_cast({{:publish, from, topic, payload, retain, sender}}, state) do
    deliver_local_pg(from, topic, false, payload, sender)

    retained =
      if retain do
        # Replicate retained topic state to peer NodeBus processes in the BEAM cluster.
        for pid <- :pg.get_members(@pg_scope, :node_bus_peers), pid != self() do
          send(pid, {{:retain_update, from, topic, payload}})
        end

        Map.put(state.retained, topic, {{from, payload}})
      else
        state.retained
      end

    if is_binary(topic) and state.bridge_sock != nil do
      flag = if retain, do: 1, else: 0

      bridge_send(
        state.bridge_sock,
        <<@tag_publish, byte_size(from)::16-big, from::binary, byte_size(topic)::16-big,
          topic::binary, flag, byte_size(payload)::32-big, payload::binary>>
      )
    end

    {{:noreply, %{{state | retained: retained}}}}
  end

  def handle_cast({{:rpc_call, req_id, from, to, method, payload}}, state) do
    members = :pg.get_members(@pg_scope, {{:node, to}})

    Enum.each(members, fn pid ->
      send(pid, {{:node_bus_rpc_call, req_id, from, to, method, payload}})
    end)

    if members == [] and state.bridge_sock != nil do
      bridge_send(
        state.bridge_sock,
        <<@tag_rpc_call, req_id::32-big, byte_size(from)::16-big, from::binary,
          byte_size(to)::16-big, to::binary, byte_size(method)::16-big, method::binary,
          byte_size(payload)::32-big, payload::binary>>
      )
    end

    {{:noreply, state}}
  end

  def handle_cast({{:rpc_reply, req_id, from, to, ok, payload}}, state) do
    members = :pg.get_members(@pg_scope, {{:node, to}})

    Enum.each(members, fn pid ->
      send(pid, {{:node_bus_rpc_reply, req_id, from, to, ok, payload}})
    end)

    if members == [] and state.bridge_sock != nil do
      flag = if ok, do: 1, else: 0

      bridge_send(
        state.bridge_sock,
        <<@tag_rpc_reply, req_id::32-big, byte_size(from)::16-big, from::binary,
          byte_size(to)::16-big, to::binary, flag, byte_size(payload)::32-big, payload::binary>>
      )
    end

    {{:noreply, state}}
  end

  @impl true
  def handle_info({{:nodeup, peer}}, state) do
    {{:noreply, %{{state | peers: Enum.uniq([peer | state.peers])}}}}
  end

  def handle_info({{:nodedown, peer}}, state) do
    {{:noreply, %{{state | peers: List.delete(state.peers, peer)}}}}
  end

  def handle_info({{_ref, :join, :node_bus_peers, pids}}, state) do
    for pid <- pids, pid != self() do
      send(pid, {{:sync_retained, self()}})
    end

    {{:noreply, state}}
  end

  def handle_info({{_ref, :leave, :node_bus_peers, _pids}}, state) do
    {{:noreply, state}}
  end

  def handle_info({{:sync_retained, caller}}, state) do
    send(caller, {{:retained_snapshot, state.retained}})
    {{:noreply, state}}
  end

  def handle_info({{:retained_snapshot, remote_retained}}, state) when is_map(remote_retained) do
    Enum.each(remote_retained, fn {{topic, {{from, payload}}}} ->
      if not Map.has_key?(state.retained, topic) do
        Enum.each(:pg.get_local_members(@pg_scope, topic), fn pid ->
          send(pid, {{:node_bus_deliver, from, topic, true, payload}})
        end)
      end
    end)

    merged = Map.merge(remote_retained, state.retained)
    {{:noreply, %{{state | retained: merged}}}}
  end

  def handle_info({{:retain_update, from, topic, payload}}, state) do
    {{:noreply, %{{state | retained: Map.put(state.retained, topic, {{from, payload}})}}}}
  end

  def handle_info({{:tcp, sock, <<@tag_peers, count::16-big, rest::binary>>}}, %{{bridge_sock: sock}} = state) do
    peers = decode_peers(rest, count, [])
    {{:noreply, %{{state | bridge_peers: peers}}}}
  end

  def handle_info({{:tcp, sock, <<@tag_deliver, rest::binary>>}}, %{{bridge_sock: sock}} = state) do
    with {{from, rest}} <- decode_str(rest),
         {{topic, <<retained_flag, len::32-big, payload::binary-size(len), _::binary>>}} <-
           decode_str(rest) do
      retained_bool = retained_flag != 0
      deliver_local_pg(from, topic, retained_bool, payload, nil)

      retained =
        if retained_bool do
          Map.put(state.retained, topic, {{from, payload}})
        else
          state.retained
        end

      {{:noreply, %{{state | retained: retained}}}}
    else
      _ -> {{:noreply, state}}
    end
  end

  def handle_info(
        {{:tcp, sock, <<@tag_rpc_call, req_id::32-big, rest::binary>>}},
        %{{bridge_sock: sock}} = state
      ) do
    with {{from, rest}} <- decode_str(rest),
         {{to, rest}} <- decode_str(rest),
         {{method, <<len::32-big, payload::binary-size(len), _::binary>>}} <- decode_str(rest) do
      Enum.each(:pg.get_members(@pg_scope, {{:node, to}}), fn pid ->
        send(pid, {{:node_bus_rpc_call, req_id, from, to, method, payload}})
      end)
    end

    {{:noreply, state}}
  end

  def handle_info(
        {{:tcp, sock, <<@tag_rpc_reply, req_id::32-big, rest::binary>>}},
        %{{bridge_sock: sock}} = state
      ) do
    with {{from, rest}} <- decode_str(rest),
         {{to, <<ok, len::32-big, payload::binary-size(len), _::binary>>}} <- decode_str(rest) do
      Enum.each(:pg.get_members(@pg_scope, {{:node, to}}), fn pid ->
        send(pid, {{:node_bus_rpc_reply, req_id, from, to, ok != 0, payload}})
      end)
    end

    {{:noreply, state}}
  end

  def handle_info({{:tcp, sock, _other}}, %{{bridge_sock: sock}} = state) do
    {{:noreply, state}}
  end

  def handle_info({{:tcp_closed, sock}}, %{{bridge_sock: sock}} = state) do
    {{:noreply, %{{state | bridge_sock: nil}}}}
  end

  def handle_info({{:tcp_error, sock, _reason}}, %{{bridge_sock: sock}} = state) do
    {{:noreply, %{{state | bridge_sock: nil}}}}
  end

  defp deliver_local_pg(from, topic, retained, payload, sender) do
    Enum.each(:pg.get_members(@pg_scope, topic), fn pid ->
      if pid != sender do
        send(pid, {{:node_bus_deliver, from, topic, retained, payload}})
      end
    end)
  end

  defp maybe_connect_bridge(node_name) do
    case System.get_env("BTV_NODE_BUS_SOCK") do
      path when is_binary(path) and byte_size(path) > 0 ->
        case :gen_tcp.connect({{:local, String.to_charlist(path)}}, 0, [
               :binary,
               {{:packet, 4}},
               active: true
             ]) do
          {{:ok, sock}} ->
            bridge_send(
              sock,
              <<@tag_hello, byte_size(node_name)::16-big, node_name::binary, 1>>
            )

            sock

          _ ->
            nil
        end

      _ ->
        nil
    end
  end

  defp bridge_send(sock, body) do
    _ = :gen_tcp.send(sock, body)
    :ok
  end

  defp decode_str(<<len::16-big, text::binary-size(len), rest::binary>>), do: {{text, rest}}
  defp decode_str(_), do: :error

  defp decode_peers(_rest, 0, acc), do: Enum.reverse(acc)

  defp decode_peers(rest, remaining, acc) do
    case decode_str(rest) do
      {{name, <<_status, tail::binary>>}} ->
        decode_peers(tail, remaining - 1, [name | acc])

      _ ->
        Enum.reverse(acc)
    end
  end
end
"#
    );

    let ui_port_ex = format!(
        r#"defmodule {mod_name}.UiPort do
  @moduledoc """
  OTP GenServer supervising the native gedk Rust UI binary over Erlang's
  `{{:packet, 4}}` binary Port protocol (`[len: u32 BE][tag: u8][payload...]`).
  """
  use GenServer

  # Node Bus tags (compatible with GEDK Workbench NodeBus & gedk nerves_port)
  @cmd_ping 0x01
  @tag_hello 0x20
  @tag_join 0x21
  @tag_publish 0x23
  @tag_rpc_call 0x24
  @tag_rpc_reply 0x25
  @tag_list_peers 0x26
  @tag_peers 0xA0
  @tag_deliver 0xA1
  @tag_error 0x8E
  @evt_ready 0x80
  @evt_pong 0x81
  @evt_bye 0x8F

  def start_link(opts \\ []) do
    GenServer.start_link(__MODULE__, opts, name: __MODULE__)
  end

  def port_info do
    GenServer.call(__MODULE__, :port_info)
  end

  def ping(payload \\ "ping") when is_binary(payload) do
    GenServer.call(__MODULE__, {{:ping, payload}})
  end

  def send_raw(body) when is_binary(body) do
    GenServer.cast(__MODULE__, {{:send_raw, body}})
  end

  @impl true
  def init(_opts) do
    node_name = "{package_name}@" <> Atom.to_string(node())
    {mod_name}.NodeBus.join({{:node, node_name}}, self())

    if System.get_env("BTV_DISABLE_PORT") == "1" do
      {{:ok,
        %{{
          port: nil,
          os_pid: nil,
          node_name: node_name,
          ready: false,
          deliveries: 0,
          last_delivery: nil,
          last_error: nil,
          ping_waiter: nil
        }}}}
    else
      bin = Application.app_dir(:{app_snake}, "priv/{bin_name}")

      port =
        Port.open({{:spawn_executable, bin}}, [
          :binary,
          {{:packet, 4}},
          :exit_status,
          :use_stdio,
          args: ["--width", "800", "--height", "600"]
        ])

      os_pid =
        case Port.info(port, :os_pid) do
          {{:os_pid, pid}} -> pid
          _ -> nil
        end

      send_hello(port, node_name)

      {{:ok,
        %{{
          port: port,
          os_pid: os_pid,
          node_name: node_name,
          ready: false,
          deliveries: 0,
          last_delivery: nil,
          last_error: nil,
          ping_waiter: nil
        }}}}
    end
  end

  @impl true
  def handle_call(:port_info, _from, state) do
    info = %{{
      os_pid: state.os_pid,
      node_name: state.node_name,
      ready: state.ready,
      deliveries: state.deliveries,
      last_delivery: state.last_delivery,
      last_error: state.last_error
    }}

    {{:reply, info, state}}
  end

  def handle_call({{:ping, _payload}}, _from, %{{port: nil}} = state) do
    {{:reply, {{:error, :port_disabled}}, state}}
  end

  def handle_call({{:ping, payload}}, from, %{{port: port}} = state) do
    Port.command(port, <<@cmd_ping, payload::binary>>)
    {{:noreply, %{{state | ping_waiter: from}}}}
  end

  @impl true
  def handle_cast({{:send_raw, _body}}, %{{port: nil}} = state) do
    {{:noreply, state}}
  end

  def handle_cast({{:send_raw, body}}, %{{port: port}} = state) do
    Port.command(port, body)
    {{:noreply, state}}
  end

  @impl true
  def handle_info({{port, {{:data, <<@evt_ready, _::binary>>}}}}, %{{port: port}} = state) do
    {{:noreply, %{{state | ready: true}}}}
  end

  def handle_info({{port, {{:data, <<@evt_pong, payload::binary>>}}}}, %{{port: port}} = state) do
    if state.ping_waiter != nil do
      GenServer.reply(state.ping_waiter, {{:ok, payload}})
    end

    {{:noreply, %{{state | ping_waiter: nil}}}}
  end

  def handle_info({{port, {{:data, <<@evt_bye, _::binary>>}}}}, %{{port: port}} = state) do
    {{:noreply, state}}
  end

  def handle_info({{port, {{:data, <<@tag_join, rest::binary>>}}}}, %{{port: port}} = state) do
    with {{_node, rest}} <- decode_str(rest),
         {{topic, _}} <- decode_str(rest) do
      case {mod_name}.NodeBus.join(topic, self()) do
        {{from, payload}} ->
          send_deliver(port, from, topic, true, payload)

          {{:noreply,
            %{{
              state
              | deliveries: state.deliveries + 1,
                last_delivery: {{from, topic, true, payload}}
            }}}}

        nil ->
          {{:noreply, state}}
      end
    else
      _ -> {{:noreply, state}}
    end
  end

  def handle_info({{port, {{:data, <<@tag_publish, rest::binary>>}}}}, %{{port: port}} = state) do
    with {{from, rest}} <- decode_str(rest),
         {{topic, <<retain, len::32-big, payload::binary-size(len), _::binary>>}} <-
           decode_str(rest) do
      {mod_name}.NodeBus.publish(from, topic, payload, retain != 0, self())
    end

    {{:noreply, state}}
  end

  def handle_info({{port, {{:data, <<@tag_list_peers>>}}}}, %{{port: port}} = state) do
    peers = {mod_name}.NodeBus.peers()

    body =
      Enum.reduce(peers, <<@tag_peers, length(peers)::16-big>>, fn peer, acc ->
        name = if is_binary(peer), do: peer, else: Atom.to_string(peer)
        <<acc::binary, byte_size(name)::16-big, name::binary, 1>>
      end)

    Port.command(port, body)
    {{:noreply, state}}
  end

  def handle_info(
        {{port, {{:data, <<@tag_rpc_call, req_id::32-big, rest::binary>>}}}},
        %{{port: port}} = state
      ) do
    with {{from, rest}} <- decode_str(rest),
         {{to, rest}} <- decode_str(rest),
         {{method, <<len::32-big, payload::binary-size(len), _::binary>>}} <- decode_str(rest) do
      {mod_name}.NodeBus.rpc_call(req_id, from, to, method, payload)
    end

    {{:noreply, state}}
  end

  def handle_info(
        {{port, {{:data, <<@tag_rpc_reply, req_id::32-big, rest::binary>>}}}},
        %{{port: port}} = state
      ) do
    with {{from, rest}} <- decode_str(rest),
         {{to, <<ok, len::32-big, payload::binary-size(len), _::binary>>}} <- decode_str(rest) do
      {mod_name}.NodeBus.rpc_reply(req_id, from, to, ok != 0, payload)
    end

    {{:noreply, state}}
  end

  def handle_info({{port, {{:data, <<@tag_error, code, rest::binary>>}}}}, %{{port: port}} = state) do
    msg =
      case decode_str(rest) do
        {{text, _}} -> text
        :error -> ""
      end

    {{:noreply, %{{state | last_error: {{code, msg}}}}}}
  end

  def handle_info({{port, {{:data, <<@tag_error, _::binary>>}}}}, %{{port: port}} = state) do
    {{:noreply, %{{state | last_error: {{0, ""}}}}}}
  end

  def handle_info({{:node_bus_deliver, from, topic, retained, payload}}, state) do
    if state.port != nil do
      send_deliver(state.port, from, topic, retained, payload)
    end

    {{:noreply,
      %{{
        state
        | deliveries: state.deliveries + 1,
          last_delivery: {{from, topic, retained, payload}}
      }}}}
  end

  def handle_info(
        {{:node_bus_rpc_call, req_id, from, to, method, payload}},
        %{{port: port}} = state
      )
      when port != nil do
    Port.command(
      port,
      <<@tag_rpc_call, req_id::32-big, byte_size(from)::16-big, from::binary,
        byte_size(to)::16-big, to::binary, byte_size(method)::16-big, method::binary,
        byte_size(payload)::32-big, payload::binary>>
    )

    {{:noreply, state}}
  end

  def handle_info({{:node_bus_rpc_call, _req_id, _from, _to, _method, _payload}}, state) do
    {{:noreply, state}}
  end

  def handle_info(
        {{:node_bus_rpc_reply, req_id, from, to, ok, payload}},
        %{{port: port}} = state
      )
      when port != nil do
    flag = if ok, do: 1, else: 0

    Port.command(
      port,
      <<@tag_rpc_reply, req_id::32-big, byte_size(from)::16-big, from::binary,
        byte_size(to)::16-big, to::binary, flag, byte_size(payload)::32-big, payload::binary>>
    )

    {{:noreply, state}}
  end

  def handle_info({{:node_bus_rpc_reply, _req_id, _from, _to, _ok, _payload}}, state) do
    {{:noreply, state}}
  end

  def handle_info({{port, {{:exit_status, status}}}}, %{{port: port}} = state) do
    if state.ping_waiter != nil do
      GenServer.reply(state.ping_waiter, {{:error, {{:port_exit, status}}}})
    end

    {{:stop, {{:port_exit, status}}, state}}
  end

  defp send_hello(port, node_name) do
    Port.command(port, <<@tag_hello, byte_size(node_name)::16-big, node_name::binary, 1>>)
  end

  defp send_deliver(port, from, topic, retained, payload) do
    flag = if retained, do: 1, else: 0

    Port.command(
      port,
      <<@tag_deliver, byte_size(from)::16-big, from::binary, byte_size(topic)::16-big,
        topic::binary, flag, byte_size(payload)::32-big, payload::binary>>
    )
  end

  defp decode_str(<<len::16-big, text::binary-size(len), rest::binary>>), do: {{text, rest}}
  defp decode_str(_), do: :error
end
"#
    );

    let native_cargo_toml = format!(
        r#"[package]
name = {bin_name_toml}
version = "0.1.0"
edition = "2024"
publish = false

[workspace]

[dependencies]
gedk = {{ path = {ok_path}, default-features = false, features = ["bundled-fonts", "renderer-software"] }}
{pkg_toml} = {{ path = {sb_path} }}
"#,
        bin_name_toml = toml_str(&bin_name),
        ok_path = toml_str(&ok_crate.to_string_lossy()),
        pkg_toml = package_name,
        sb_path = toml_str(&sandbox_dir.to_string_lossy()),
    );

    let (adapter_shell_decl, runner_ctor) = match &entry {
        ExportEntry::SandboxCreateApp => (
            String::new(),
            format!("{crate_ident}::create_app(app)"),
        ),
        ExportEntry::AdapterRoot(root) => {
            let qualified = if let Some(rest) = root.strip_prefix("crate::") {
                format!("{crate_ident}::{rest}")
            } else if root.contains("::") {
                root.clone()
            } else {
                format!("{crate_ident}::{root}")
            };
            let decl = format!(
                r#"use gedk::prelude::*;
use gedk::AnyElement;

struct PortShell {{
    inner: Box<dyn Fn() -> AnyElement>,
}}

impl PortShell {{
    fn new(cx: &mut Context<Self>) -> Self {{
        let root = {qualified}(cx);
        Self {{
            inner: Box::new(move || root.clone().into_any_element()),
        }}
    }}
}}

impl Render for PortShell {{
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {{
        div().size_full().child((self.inner)())
    }}
}}
"#
            );
            (decl, "app.new_entity(PortShell::new)".to_owned())
        }
    };

    let native_main_rs = format!(
        r#"//! Supervised Nerves/BEAM OS-process Port entrypoint for `{package_name}`.
//! Speaks big-endian `{{:packet, 4}}` (`[len: u32 BE][tag: u8][payload...]`) over stdin/stdout.

use std::io::{{self, Read, Write}};

use gedk::software::SoftwareRunner;
{adapter_shell_decl}
const PROTO_VERSION: u8 = 1;
const MAX_PACKET_BYTES: usize = 64 * 1024;
const EVT_READY: u8 = 0x80;
const CMD_PING: u8 = 0x01;
const CMD_RENDER: u8 = 0x04;
const CMD_CRASH: u8 = 0x0F;
const CMD_SHUTDOWN: u8 = 0xFF;
const TAG_HELLO: u8 = 0x20;
const TAG_JOIN: u8 = 0x21;
const TAG_RPC_CALL: u8 = 0x24;
const TAG_RPC_REPLY: u8 = 0x25;
const TAG_DELIVER: u8 = 0xA1;
const TAG_ERROR: u8 = 0x8E;
const EVT_PONG: u8 = 0x81;
const EVT_BYE: u8 = 0x8F;
const CLEAR_COLOR: [f32; 4] = [0.06, 0.07, 0.09, 1.0];

fn read_packet(stdin: &mut impl Read) -> io::Result<Option<Vec<u8>>> {{
    let mut len_buf = [0u8; 4];
    let mut got = 0usize;
    while got < 4 {{
        match stdin.read(&mut len_buf[got..]) {{
            Ok(0) if got == 0 => return Ok(None),
            Ok(0) => {{
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated packet length header",
                ));
            }}
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }}
    }}
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_PACKET_BYTES {{
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid packet length"));
    }}
    let mut buf = vec![0u8; len];
    stdin.read_exact(&mut buf)?;
    Ok(Some(buf))
}}

fn write_packet(stdout: &mut impl Write, payload: &[u8]) -> io::Result<()> {{
    let len = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "packet exceeds u32"))?;
    stdout.write_all(&len.to_be_bytes())?;
    stdout.write_all(payload)?;
    stdout.flush()
}}

fn push_str(out: &mut Vec<u8>, s: &str) {{
    let b = s.as_bytes();
    let len = b.len().min(u16::MAX as usize);
    out.extend_from_slice(&(len as u16).to_be_bytes());
    out.extend_from_slice(&b[..len]);
}}

fn read_str<'a>(buf: &'a [u8], off: &mut usize) -> Option<&'a str> {{
    let end_len = off.checked_add(2)?;
    let len = u16::from_be_bytes([*buf.get(*off)?, *buf.get(*off + 1)?]) as usize;
    let end = end_len.checked_add(len)?;
    let s = std::str::from_utf8(buf.get(end_len..end)?).ok()?;
    *off = end;
    Some(s)
}}

fn read_bytes<'a>(buf: &'a [u8], off: &mut usize) -> Option<&'a [u8]> {{
    let end_len = off.checked_add(4)?;
    let slice = buf.get(*off..end_len)?;
    let len = u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]) as usize;
    let end = end_len.checked_add(len)?;
    let data = buf.get(end_len..end)?;
    *off = end;
    Some(data)
}}

fn write_error(stdout: &mut impl Write, code: u8, msg: &str) -> io::Result<()> {{
    let mut out = vec![TAG_ERROR, code];
    push_str(&mut out, msg);
    write_packet(stdout, &out)
}}

fn main() -> Result<(), Box<dyn std::error::Error>> {{
    let mut width = 800u32;
    let mut height = 600u32;
    let mut scale = 1.0f32;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {{
        match arg.as_str() {{
            "--width" => {{
                if let Some(v) = it.next().and_then(|s| s.parse::<u32>().ok()) {{
                    width = v.clamp(64, 4096);
                }}
            }}
            "--height" => {{
                if let Some(v) = it.next().and_then(|s| s.parse::<u32>().ok()) {{
                    height = v.clamp(64, 4096);
                }}
            }}
            "--scale" => {{
                if let Some(v) = it.next().and_then(|s| s.parse::<f32>().ok()) {{
                    if v.is_finite() {{
                        scale = v.clamp(0.25, 4.0);
                    }}
                }}
            }}
            _ => {{}}
        }}
    }}

    let mut runner = SoftwareRunner::new((width, height), scale, |app| {{
        {runner_ctor}
    }})?;
    let _ = runner.load_bundled_fonts();
    let _ = runner.frame(CLEAR_COLOR)?;

    let mut stdin = io::stdin().lock();
    let mut stdout = io::stdout().lock();

    let mut ready = Vec::with_capacity(12);
    ready.push(EVT_READY);
    ready.push(PROTO_VERSION);
    ready.extend_from_slice(&width.to_be_bytes());
    ready.extend_from_slice(&height.to_be_bytes());
    ready.push(0); // memory sink
    ready.push(0); // CPU software path
    write_packet(&mut stdout, &ready)?;

    let mut node_name = "{package_name}@port".to_owned();
    let mut deliveries: u64 = 0;
    let mut last_topic = String::new();
    let mut last_payload = String::new();

    while let Some(packet) = read_packet(&mut stdin)? {{
        match packet[0] {{
            CMD_PING => {{
                let mut out = vec![EVT_PONG];
                out.extend_from_slice(&packet[1..]);
                write_packet(&mut stdout, &out)?;
            }}
            TAG_HELLO => {{
                let mut off = 1;
                if let Some(name) = read_str(&packet, &mut off) {{
                    node_name = name.to_owned();
                    let mut join = Vec::new();
                    join.push(TAG_JOIN);
                    push_str(&mut join, &node_name);
                    push_str(&mut join, "workbench/canvas");
                    write_packet(&mut stdout, &join)?;
                }} else {{
                    write_error(&mut stdout, 2, "malformed Hello packet")?;
                }}
            }}
            CMD_RENDER => {{
                let _ = runner.frame(CLEAR_COLOR)?;
            }}
            TAG_DELIVER => {{
                let mut off = 1;
                if let (Some(_from), Some(topic), Some(_retained), Some(payload)) = (
                    read_str(&packet, &mut off),
                    read_str(&packet, &mut off),
                    packet.get(off).copied().map(|b| {{
                        off += 1;
                        b != 0
                    }}),
                    read_bytes(&packet, &mut off),
                ) {{
                    deliveries = deliveries.saturating_add(1);
                    last_topic = topic.to_owned();
                    last_payload = String::from_utf8_lossy(payload).into_owned();
                    let _ = runner.frame(CLEAR_COLOR)?;
                }} else {{
                    write_error(&mut stdout, 3, "malformed Deliver packet")?;
                }}
            }}
            TAG_RPC_CALL => {{
                let mut off = 1;
                let req_id = packet
                    .get(off..off + 4)
                    .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
                off += 4;
                if let (Some(req_id), Some(from), Some(_to), Some(method), Some(_payload)) = (
                    req_id,
                    read_str(&packet, &mut off),
                    read_str(&packet, &mut off),
                    read_str(&packet, &mut off),
                    read_bytes(&packet, &mut off),
                ) {{
                    let (ok, reply_bytes): (bool, Vec<u8>) = match method {{
                        "ping" => (true, b"pong".to_vec()),
                        "stats" => (
                            true,
                            format!(
                                "deliveries={{deliveries}};last_topic={{last_topic}};last_payload={{last_payload}}"
                            )
                            .into_bytes(),
                        ),
                        _ => (false, format!("unknown method: {{method}}").into_bytes()),
                    }};
                    let mut out = Vec::new();
                    out.push(TAG_RPC_REPLY);
                    out.extend_from_slice(&req_id.to_be_bytes());
                    push_str(&mut out, &node_name);
                    push_str(&mut out, from);
                    out.push(u8::from(ok));
                    out.extend_from_slice(&(reply_bytes.len() as u32).to_be_bytes());
                    out.extend_from_slice(&reply_bytes);
                    write_packet(&mut stdout, &out)?;
                }} else {{
                    write_error(&mut stdout, 4, "malformed RpcCall packet")?;
                }}
            }}
            CMD_CRASH => {{
                if std::env::var("GEDK_ALLOW_CRASH_CMD").as_deref() == Ok("1") {{
                    std::process::abort();
                }} else {{
                    write_error(&mut stdout, 6, "crash command disabled")?;
                }}
            }}
            CMD_SHUTDOWN => {{
                write_packet(&mut stdout, &[EVT_BYE])?;
                break;
            }}
            other => {{
                write_error(&mut stdout, 7, &format!("unknown tag 0x{{other:02x}}"))?;
            }}
        }}
    }}
    Ok(())
}}
"#
    );

    let readme = format!(
        r#"# {mod_name} (BEAM/Nerves OTP Export)

Exported from GEDK Workbench for `{package_name}`.

## Architecture

- **Clean OS-process separation:** `{mod_name}.UiPort` supervises the native Rust `gedk`
  binary (`native/`) as an Erlang Port speaking `{{:packet, 4}}` over stdio. If the UI port
  crashes, the BEAM Supervisor restarts it and `{mod_name}.NodeBus` replays retained `:pg` topic
  state.
- **Nerves-compliant build:** `Mix.Tasks.Compile.RustPort` compiles into `_build/.../priv/{bin_name}`
  with zero source `priv/` directory.

## Build & Run

```sh
mix compile
iex -S mix
```
"#
    );

    replace_file(&out_dir.join("mix.exs"), &mix_exs)?;
    replace_file(
        &out_dir.join("lib").join(&app_snake).join("application.ex"),
        &application_ex,
    )?;
    replace_file(
        &out_dir.join("lib").join(&app_snake).join("node_bus.ex"),
        &node_bus_ex,
    )?;
    replace_file(
        &out_dir.join("lib").join(&app_snake).join("ui_port.ex"),
        &ui_port_ex,
    )?;
    replace_file(&out_dir.join("native").join("Cargo.toml"), &native_cargo_toml)?;
    replace_file(&out_dir.join("native").join("src").join("main.rs"), &native_main_rs)?;
    // Seed native/Cargo.lock from the sandbox or gedk root so `cargo build --offline` works out of the box.
    let lock_src = [
        sandbox_dir.join("Cargo.lock"),
        ok_crate
            .parent()
            .and_then(Path::parent)
            .map(|r| r.join("Cargo.lock"))
            .unwrap_or_default(),
    ]
    .into_iter()
    .find(|p| !p.as_os_str().is_empty() && p.is_file());
    if let Some(lock) = lock_src {
        let _ = fs::copy(lock, out_dir.join("native").join("Cargo.lock"));
    }
    replace_file(&out_dir.join("README.md"), &readme)?;

    Ok(out_dir.join("mix.exs"))
}

/// Returns `~/code/ok-modules`, the workspace new modules go into.
pub fn default_workspace() -> PathBuf {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    home.join("code").join("ok-modules")
}

/// Returns the folders in `ws` that currently hold a `Cargo.toml` (excluding `target`).
pub fn existing_member_dirs(ws: &Path) -> Vec<String> {
    crate_dirs(ws)
}

/// Generates the agent instructions block describing how to add an gedk module to a
/// Workbench workspace.
pub fn agents_instructions() -> String {
    format!("{AGENTS_MARKER}\n## GEDK Workbench apps\n\nUse a short lowercase kebab-case package name. Create <name>/Cargo.toml and <name>/src/lib.rs before listing the folder explicitly in [workspace] members. Follow the active target shape below. Workbench discovers the new member automatically and reloads it on save.\n")
}

// Recognize the exact generated v1 block so migration preserves custom notes.
fn legacy_module_instructions() -> String {
    let manifest = member_manifest("<name>");
    let source = member_source("<name>");
    format!(
        r#"{AGENTS_MARKER}
## GEDK Workbench gedk modules

Add each new app as a Cargo workspace member under `<name>/` in this workspace.

### Naming rule

Choose a short kebab-case package name from the request: 1–64 bytes of lowercase ASCII letters,
digits, `-` and `_`, starting with a lowercase ASCII letter (for example `synth-pad` or
`drum-grid`).

### Workspace manifest

Add `"<name>"` to `[workspace] members` in the root `Cargo.toml` as an explicit entry. Do not
use a `"*"` glob, because Cargo rejects any non-crate folder such as `.vscode` or `notes`.
Create `<name>/Cargo.toml` and `<name>/src/lib.rs` before adding `"<name>"` to `members` so
the workspace stays valid while you work.

### Member manifest (`<name>/Cargo.toml`)

```toml
{manifest}```

### Source skeleton (`<name>/src/lib.rs`)

```rust
{source}```

### Live pickup

Once `<name>/Cargo.toml` and `<name>/src/lib.rs` exist and `"<name>"` is listed in
`[workspace] members`, the GEDK Workbench discovers the new module automatically, places it on
the canvas, builds it, and hot-reloads it on every save.
"#
    )
}

/// Ensures `ws/AGENTS.md` contains the Workbench instructions block.
///
/// If `AGENTS.md` is missing it is created. If it exists without [`AGENTS_MARKER`], our block
/// is appended without modifying any existing content. If the marker is already present, the
/// file is left untouched.
pub fn ensure_agents_md(ws: &Path) -> Result<(), String> {
    fs::create_dir_all(ws).map_err(|e| could_not("create", ws, &e))?;
    let path = ws.join("AGENTS.md");
    let block = agents_instructions();
    match fs::read_to_string(&path) {
        Ok(existing) => {
            let legacy = legacy_module_instructions();
            if existing.contains(&legacy) {
                return replace_file(&path, &existing.replacen(&legacy, &block, 1));
            }
            if existing.contains(AGENTS_MARKER) {
                return Ok(());
            }
            let mut combined = existing;
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str(&block);
            replace_file(&path, &combined)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => write_new(&path, &block),
        Err(e) => Err(could_not("read", &path, &e)),
    }
}

/// Ensures `ws` exists as a Cargo workspace with `Cargo.toml` and `AGENTS.md`, returning the
/// workspace `Cargo.toml` path. Never scaffolds a member crate itself.
pub fn ensure_workspace(ws: &Path, ok_crate: Option<&Path>) -> Result<PathBuf, String> {
    let ws_manifest = ws.join("Cargo.toml");
    if !ws_manifest.is_file() {
        let ok = ok_crate.ok_or_else(|| {
            "The gedk source isn't on this computer, so a new app workspace has nothing to build against."
                .to_owned()
        })?;
        if !ok.join("Cargo.toml").is_file() {
            return Err(format!("There is no gedk crate at {}.", ok.display()));
        }
        fs::create_dir_all(ws).map_err(|e| could_not("create", ws, &e))?;
        write_new(&ws_manifest, &empty_workspace_manifest(ok))?;
    }
    if let Some(ok) = ok_crate {
        let lock = super::project::checkout_of(ok).join("Cargo.lock");
        let dest = ws.join("Cargo.lock");
        if lock.is_file() && !dest.exists() {
            let text = fs::read_to_string(&lock).map_err(|e| could_not("read",&lock,&e))?;
            write_new(&dest, &text)?;
        }
        let old = format!("gedk = {{ path = {}, default-features = false, features = [\"renderer\"] }}",toml_str(&ok.to_string_lossy()));
        let body = fs::read_to_string(&ws_manifest).map_err(|e| could_not("read",&ws_manifest,&e))?;
        if body.starts_with("# Modules made with the GEDK Workbench. Add each new module") && body.lines().any(|line| line == old) {
            replace_file(&ws_manifest, &body.replacen(&old, &format!("gedk = {{ path = {} }}",toml_str(&ok.to_string_lossy())),1))?;
        }
    }
    ensure_agents_md(ws)?;
    if !fs::read_to_string(ws.join("AGENTS.md")).unwrap_or_default().contains(AGENTS_RAILS_START) {
        sync_agents_rails(ws, &super::canvas::RailsConfig::default().agents_md_block())?;
    }
    Ok(ws_manifest)
}

/// Returns true when `name` is a usable package name: 1–64 bytes of lowercase ASCII letters,
/// digits, `-` and `_`, starting with a letter.
pub fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 64
        && bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Creates module `name` in workspace `ws` and returns the member's `Cargo.toml`.
///
/// When `ws/Cargo.toml` is missing it writes the workspace: `members = ["<name>"]` and
/// gedk at `ok_crate` as a workspace dependency with `default-features = false`. When
/// it exists, `name` is added to its `members` list, a `"*"` glob left by an earlier
/// Workbench is replaced by the folders that hold a `Cargo.toml`, and a member whose folder no
/// longer holds one is dropped. The member is a
/// `["cdylib", "rlib"]` crate with `STATE_SCHEMA = 1`, `save` and `restore`, and one button
/// that pushes an edit. The error is user-facing copy, such as "A module named counter
/// already exists."
pub fn create_module(ws: &Path, name: &str, ok_crate: &Path) -> Result<PathBuf, String> {
    if !valid_name(name) {
        return Err(
            "Use lowercase letters, digits, - and _ for the name, starting with a letter.".into(),
        );
    }
    let member = ws.join(name);
    if member.exists() {
        return Err(format!("A module named {name} already exists."));
    }
    let ws_manifest = ws.join("Cargo.toml");
    // The workspace manifest is read first, so one that cannot take the new member stops
    // here with nothing written.
    let updated = match fs::read_to_string(&ws_manifest) {
        Ok(text) => Some(with_member(&text, name, ws).ok_or_else(|| {
            format!(
                "Could not add {name} to the members in {}. Add \"{name}\" to [workspace] members there, then try again.",
                ws_manifest.display()
            )
        })?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(could_not("read", &ws_manifest, &e)),
    };
    if updated.is_none() {
        if !ok_crate.join("Cargo.toml").is_file() {
            return Err(format!(
                "There is no gedk crate at {}.",
                ok_crate.display()
            ));
        }
        fs::create_dir_all(ws).map_err(|e| could_not("create", ws, &e))?;
    }
    fs::create_dir_all(member.join("src")).map_err(|e| could_not("create", &member, &e))?;
    let manifest = member.join("Cargo.toml");
    // The member is complete before the workspace names it, so the workspace never lists a
    // folder without a Cargo.toml.
    let written = write_new(&manifest, &member_manifest(name))
        .and_then(|()| write_new(&member.join("src/lib.rs"), &member_source(name)))
        .and_then(|()| match &updated {
            None => write_new(&ws_manifest, &workspace_manifest(ok_crate, name)),
            Some(text) => replace(&ws_manifest, text),
        });
    if let Err(err) = written {
        let _ = fs::remove_dir_all(&member);
        return Err(err);
    }
    Ok(manifest)
}

fn could_not(verb: &str, path: &Path, err: &std::io::Error) -> String {
    format!("Could not {verb} {}: {err}", path.display())
}

/// Replaces a file through a temporary file and a rename, so a reader never sees half of it.
fn replace(path: &Path, content: &str) -> Result<(), String> {
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, content).map_err(|e| could_not("write", &tmp, &e))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        could_not("write", path, &e)
    })
}

/// Atomically replaces any text file via a sibling `.tmp` file.
fn replace_file(path: &Path, content: &str) -> Result<(), String> {
    let name = path
        .file_name()
        .map(|n| format!("{}.tmp", n.to_string_lossy()))
        .unwrap_or_else(|| "tmp".to_owned());
    let tmp = path.with_file_name(name);
    fs::write(&tmp, content).map_err(|e| could_not("write", &tmp, &e))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        could_not("write", path, &e)
    })
}

/// Returns workspace manifest `text` with `name` in `[workspace] members`, keeping the rest
/// of the file as written. A `"*"` member is replaced by the folders of `ws` that hold a
/// `Cargo.toml`, because cargo fails on any folder the glob matches without one (`.vscode`,
/// `.zed`, `notes`). For the same reason a member whose folder has no `Cargo.toml` any more,
/// such as a module deleted by hand, is dropped; other globs are kept as written. Returns
/// `None` when the file has no `[workspace]` table or its `members` is not a plain array of
/// strings.
fn with_member(text: &str, name: &str, ws: &Path) -> Option<String> {
    let table = workspace_table(text)?;
    let body = &text[table.clone()];
    let Some((key, open)) = members_key(body) else {
        // No members key yet: add one under the header.
        let mut out = text[..table.start].to_owned();
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!("members = [{}]\n", toml_str(name)));
        out.push_str(&text[table.start..]);
        return Some(out);
    };
    let (len, members) = string_array(&body[open..])?;
    let mut list: Vec<String> = Vec::new();
    for m in members {
        if m == "*" {
            for dir in crate_dirs(ws) {
                if !list.contains(&dir) {
                    list.push(dir);
                }
            }
        } else if !list.contains(&m)
            && (m.contains(['*', '?', '[']) || ws.join(&m).join("Cargo.toml").is_file())
        {
            list.push(m);
        }
    }
    if !list.iter().any(|m| m == name) {
        list.push(name.to_owned());
    }
    let array = if list.len() == 1 {
        format!("members = [{}]", toml_str(&list[0]))
    } else {
        let items: String = list
            .iter()
            .map(|m| format!("    {},\n", toml_str(m)))
            .collect();
        format!("members = [\n{items}]")
    };
    let (start, end) = (table.start + key, table.start + open + len);
    Some(format!("{}{array}{}", &text[..start], &text[end..]))
}

/// Returns the byte range of the `[workspace]` table's body: from the line after its header
/// to the next table header or the end.
fn workspace_table(text: &str) -> Option<std::ops::Range<usize>> {
    let mut offset = 0;
    let mut start = None;
    for line in text.split_inclusive('\n') {
        let t = line.trim();
        if let Some(s) = start {
            if t.starts_with('[') {
                return Some(s..offset);
            }
        } else if t.strip_prefix("[workspace]").is_some_and(|r| {
            let r = r.trim_start();
            r.is_empty() || r.starts_with('#')
        }) {
            start = Some(offset + line.len());
        }
        offset += line.len();
    }
    start.map(|s| s..text.len())
}

/// Finds the `members =` key in a table body and returns the offsets of the key and of the
/// value just after the `=`.
fn members_key(body: &str) -> Option<(usize, usize)> {
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        let indent = line.len() - line.trim_start().len();
        let rest = &line[indent..];
        if let Some(value) = rest
            .strip_prefix("members")
            .and_then(|a| a.trim_start().strip_prefix('='))
        {
            return Some((offset + indent, offset + line.len() - value.len()));
        }
        offset += line.len();
    }
    None
}

/// Parses a TOML array of strings at the start of `s` (after optional whitespace) and
/// returns how many bytes it took and its strings. Comments and line breaks between items
/// are allowed; anything else that is not a string is `None`.
fn string_array(s: &str) -> Option<(usize, Vec<String>)> {
    let mut chars = s.char_indices().peekable();
    while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {}
    chars.next().filter(|(_, c)| *c == '[')?;
    let mut values = Vec::new();
    while let Some((i, c)) = chars.next() {
        match c {
            ']' => return Some((i + 1, values)),
            ',' => {}
            c if c.is_whitespace() => {}
            '#' => while chars.next_if(|(_, c)| *c != '\n').is_some() {},
            '\'' => {
                let mut v = String::new();
                loop {
                    match chars.next()? {
                        (_, '\'') => break,
                        (_, '\n') => return None,
                        (_, c) => v.push(c),
                    }
                }
                values.push(v);
            }
            '"' => {
                let mut v = String::new();
                loop {
                    match chars.next()? {
                        (_, '"') => break,
                        (_, '\\') => match chars.next()? {
                            (_, '"') => v.push('"'),
                            (_, '\\') => v.push('\\'),
                            _ => return None,
                        },
                        (_, '\n') => return None,
                        (_, c) => v.push(c),
                    }
                }
                values.push(v);
            }
            _ => return None,
        }
    }
    None
}

/// Returns the names of `ws`'s folders that hold a `Cargo.toml`, sorted, leaving out
/// `target`.
fn crate_dirs(ws: &Path) -> Vec<String> {
    let mut dirs: Vec<String> = fs::read_dir(ws)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("Cargo.toml").is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n != "target")
        .collect();
    dirs.sort();
    dirs
}

/// Writes a file that must not exist yet, so a race with another writer never clobbers it.
fn write_new(path: &Path, content: &str) -> Result<(), String> {
    use std::io::Write;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| could_not("write", path, &e))?;
    f.write_all(content.as_bytes())
        .map_err(|e| could_not("write", path, &e))
}

fn empty_workspace_manifest(ok_crate: &Path) -> String {
    format!(
        r#"# Modules made with the GEDK Workbench. Add each new module to members explicitly.
# A "*" glob fails on any folder without a Cargo.toml, such as .vscode.
[workspace]
resolver = "2"
members = []

[workspace.dependencies]
gedk = {{ path = {ok} }}
"#,
        ok = toml_str(&ok_crate.to_string_lossy())
    )
}

fn workspace_manifest(ok_crate: &Path, first: &str) -> String {
    format!(
        r#"# Modules made with the GEDK Workbench, which adds each new module to members. The list
# is explicit because a "*" glob fails on any folder without a Cargo.toml, such as .vscode.
[workspace]
resolver = "2"
members = [{first}]

[workspace.dependencies]
gedk = {{ path = {ok}, default-features = false, features = ["renderer"] }}
"#,
        first = toml_str(first),
        ok = toml_str(&ok_crate.to_string_lossy())
    )
}

pub(super) fn member_manifest(name: &str) -> String {
    format!(
        r#"[package]
name = {name}
version = "0.1.0"
edition = "2024"
publish = false

[lib]
crate-type = ["cdylib", "rlib"]

[dependencies]
gedk.workspace = true
"#,
        name = toml_str(name)
    )
}

pub(super) fn member_source(name: &str) -> String {
    format!(
        r#"//! {name}: an gedk module. Save this file and the Workbench rebuilds it and swaps
//! it in while it runs.
//!
//! `clicks` lives in the module, so it survives a swap only because `STATE_SCHEMA` is set
//! and `save` and `restore` carry it. `Count` lives in the host: the button asks for it to
//! change with an edit, and the next cook shows the value the host accepted. Raise
//! `STATE_SCHEMA` when the saved layout changes, and the next swap starts fresh.
use gedk::host::{{Edits, HostState, HostView, Module, PanelApi}};
use gedk::prelude::*;

pub struct Counter {{
    state: HostState,
    edits: Edits,
    focus: FocusHandle,
    clicks: f64,
}}

impl HostView for Counter {{
    const STATE_SCHEMA: u64 = 1;

    fn new(cx: &mut Context<Self>) -> Self {{
        Self {{
            state: HostState::default(),
            edits: Edits::default(),
            focus: cx.focus_handle().tab_index(0),
            clicks: 0.0,
        }}
    }}
    fn save(&self) -> Vec<f64> {{
        vec![self.clicks]
    }}
    fn restore(&mut self, state: &[f64]) -> bool {{
        match state {{
            [clicks] if clicks.is_finite() => {{
                self.clicks = *clicks;
                true
            }}
            _ => false,
        }}
    }}
    fn state(&mut self) -> &mut HostState {{
        &mut self.state
    }}
    fn edits(&self) -> &Edits {{
        &self.edits
    }}
    fn edits_mut(&mut self) -> &mut Edits {{
        &mut self.edits
    }}
}}

impl Render for Counter {{
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {{
        let theme = window.theme(cx.app());
        div()
            .size_full()
            .flex()
            .flex_col()
            .p(px(20.0))
            .gap(px(16.0))
            .bg(theme.background)
            .text_color(theme.text)
            .child(div().text_size(px(14.0)).child("{name}"))
            .child(div().text_size(px(36.0)).text_color(theme.accent)
                .child(format!("Count: {{:.0}}", self.state.get("Count"))))
            .child(div().text_color(theme.text_muted)
                .child(format!("Clicks since the first build: {{:.0}}", self.clicks)))
            .child(
                button("increment", "Increment")
                    .primary()
                    .track_focus(&self.focus)
                    .on_click(cx.listener(|this, _, _, cx| {{
                        this.clicks += 1.0;
                        this.edits
                            .push("Count", f64::from(this.state.get("Count")) + 1.0);
                        cx.notify();
                    }})),
            )
    }}
}}

static PANEL: PanelApi = PanelApi::of::<Counter>();
static MODULE: Module = Module::new(c"{name}", c"0.1.0", Some(&PANEL), None);

#[unsafe(no_mangle)]
pub extern "C" fn gedk_module() -> *const Module {{
    &MODULE
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("btv-wb-template-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn names() {
        for ok in ["counter", "a", "my-module_2", &"a".repeat(64)] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in [
            "",
            "2x",
            "-x",
            "Counter",
            "a b",
            "a/b",
            "é",
            &"a".repeat(65),
        ] {
            assert!(!valid_name(bad), "{bad}");
        }
        assert!(default_workspace().ends_with("code/ok-modules"));
    }

    /// Writes a minimal gedk crate cargo can load and returns its directory.
    fn kit(dir: &Path) -> PathBuf {
        let ok = dir.join("kit/crates/gedk");
        fs::create_dir_all(ok.join("src")).expect("ok");
        fs::write(
            ok.join("Cargo.toml"),
            "[package]\nname = \"gedk\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .expect("ok manifest");
        fs::write(ok.join("src/lib.rs"), "").expect("ok lib");
        ok
    }

    /// Runs `cargo metadata --no-deps` on `manifest` and returns its stdout or stderr.
    fn metadata(manifest: &Path) -> Result<String, String> {
        let out = std::process::Command::new(crate::workbench::cargo_binary())
            .args([
                "metadata",
                "--offline",
                "--no-deps",
                "--format-version",
                "1",
            ])
            .arg("--manifest-path")
            .arg(manifest)
            .output()
            .expect("cargo runs");
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).into_owned())
        }
    }

    #[test]
    fn folders_without_a_manifest_do_not_break_the_workspace() {
        let dir = temp("dotdirs");
        let ok = kit(&dir);
        let ws = dir.join("ok-modules");
        let counter = create_module(&ws, "counter", &ok).expect("first module");
        // An editor opening the folder, a cargo config, and a plain notes folder.
        for d in [".vscode", ".cargo", "notes"] {
            fs::create_dir_all(ws.join(d)).expect("folder");
        }
        fs::write(ws.join(".vscode/settings.json"), "{}").expect("settings");
        let meter = create_module(&ws, "meter", &ok).expect("second module");
        for m in [&counter, &meter] {
            let json = metadata(m).unwrap_or_else(|e| panic!("cargo metadata failed: {e}"));
            assert!(json.contains("\"name\":\"counter\"") && json.contains("\"name\":\"meter\""));
        }
        let ws_toml = fs::read_to_string(ws.join("Cargo.toml")).expect("workspace");
        assert!(ws_toml.contains("members = [\n    \"counter\",\n    \"meter\",\n]"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_glob_from_an_earlier_workbench_becomes_a_list() {
        let dir = temp("legacy");
        let ok = kit(&dir);
        let ws = dir.join("ok-modules");
        fs::create_dir_all(ws.join("counter/src")).expect("counter");
        fs::write(ws.join("counter/Cargo.toml"), member_manifest("counter")).expect("member");
        fs::write(ws.join("counter/src/lib.rs"), "").expect("lib");
        fs::create_dir_all(ws.join(".zed")).expect("zed");
        fs::write(
            ws.join("Cargo.toml"),
            format!(
                "# Modules made with the GEDK Workbench. Every directory here is a member.\n\
                 [workspace]\nresolver = \"2\"\nmembers = [\"*\"]\n\
                 # A glob member needs a Cargo.toml, so build output and version control stay out of it.\n\
                 exclude = [\"target\", \".git\"]\n\n[workspace.dependencies]\n\
                 gedk = {{ path = {}, default-features = false }}\n",
                toml_str(&ok.to_string_lossy())
            ),
        )
        .expect("old workspace");
        let meter = create_module(&ws, "meter", &ok).expect("module");
        let ws_toml = fs::read_to_string(ws.join("Cargo.toml")).expect("workspace");
        assert!(ws_toml.contains("members = [\n    \"counter\",\n    \"meter\",\n]"));
        assert!(ws_toml.contains("[workspace.dependencies]\ngedk = { path ="));
        metadata(&meter).unwrap_or_else(|e| panic!("cargo metadata failed: {e}"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn members_are_added_to_a_hand_edited_workspace() {
        let dir = temp("hand");
        let ws = dir.as_path();
        for m in ["a", "b", "c"] {
            fs::create_dir_all(ws.join(m)).expect("member");
            fs::write(ws.join(m).join("Cargo.toml"), "[package]").expect("member manifest");
        }
        let text = "# mine\n[workspace] # modules\nmembers = [\n  'a', # first\n  \"b\",\n]\nresolver = \"2\"\n[workspace.dependencies]\nx = \"1\"\n";
        assert_eq!(
            with_member(text, "c", ws).as_deref(),
            Some(
                "# mine\n[workspace] # modules\nmembers = [\n    \"a\",\n    \"b\",\n    \"c\",\n]\nresolver = \"2\"\n[workspace.dependencies]\nx = \"1\"\n"
            )
        );
        // Already listed: the list is rewritten unchanged in content.
        assert_eq!(
            with_member("[workspace]\nmembers = [\"c\"]\n", "c", ws).as_deref(),
            Some("[workspace]\nmembers = [\"c\"]\n")
        );
        // No members key yet: one is added under the header.
        assert_eq!(
            with_member("[workspace]", "c", ws).as_deref(),
            Some("[workspace]\nmembers = [\"c\"]\n")
        );
        // Nothing the Workbench can edit safely.
        assert_eq!(with_member("# edited by hand\n", "c", ws), None);
        assert_eq!(with_member("[workspace]\nmembers = [1]\n", "c", ws), None);
        assert_eq!(
            with_member("[workspace]\nmembers = [\"a\"\n", "c", ws),
            None
        );
        // A folder without a Cargo.toml, or no folder at all, is dropped; globs stay.
        fs::create_dir_all(ws.join("notes")).expect("notes");
        assert_eq!(
            with_member(
                "[workspace]\nmembers = [\"a\", \"gone\", \"notes\", \"crates/*\"]\n",
                "d",
                ws
            )
            .as_deref(),
            Some("[workspace]\nmembers = [\n    \"a\",\n    \"crates/*\",\n    \"d\",\n]\n")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_deleted_module_leaves_the_members_when_the_next_is_made() {
        let dir = temp("deleted");
        let ok = kit(&dir);
        let ws = dir.join("ok-modules");
        create_module(&ws, "counter", &ok).expect("first module");
        create_module(&ws, "meter", &ok).expect("second module");
        // The user removes a module's folder by hand, which leaves cargo unable to load the
        // workspace.
        fs::remove_dir_all(ws.join("meter")).expect("remove meter");
        let gauge = create_module(&ws, "gauge", &ok).expect("third module");
        let ws_toml = fs::read_to_string(ws.join("Cargo.toml")).expect("workspace");
        assert!(
            ws_toml.contains("members = [\n    \"counter\",\n    \"gauge\",\n]"),
            "{ws_toml}"
        );
        // Comments and other tables outside the list stay as written.
        assert!(ws_toml.starts_with("# Modules made with the GEDK Workbench"));
        assert!(ws_toml.contains("[workspace.dependencies]\ngedk = { path ="));
        for m in [ws.join("counter/Cargo.toml"), gauge] {
            metadata(&m).unwrap_or_else(|e| panic!("cargo metadata failed: {e}"));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_writes_the_workspace_once_and_a_member_each_time() {
        let dir = temp("create");
        let ok = dir.join("kit/crates/gedk");
        fs::create_dir_all(&ok).expect("ok");
        fs::write(ok.join("Cargo.toml"), "[package]").expect("ok manifest");
        let ws = dir.join("ok-modules");

        let m = create_module(&ws, "counter", &ok).expect("first module");
        assert_eq!(m, ws.join("counter/Cargo.toml"));
        let ws_toml = fs::read_to_string(ws.join("Cargo.toml")).expect("workspace");
        assert!(ws_toml.contains("members = [\"counter\"]"));
        assert!(!ws_toml.contains("[\"*\"]"));
        assert!(ws_toml.contains(&format!(
            "gedk = {{ path = \"{}\", default-features = false, features = [\"renderer\"] }}",
            ok.display()
        )));
        let member = fs::read_to_string(&m).expect("member");
        assert!(member.contains("name = \"counter\""));
        assert!(member.contains("crate-type = [\"cdylib\", \"rlib\"]"));
        assert!(member.contains("gedk.workspace = true"));
        let src = fs::read_to_string(ws.join("counter/src/lib.rs")).expect("source");
        assert!(src.contains("const STATE_SCHEMA: u64 = 1;"));
        assert!(src.contains("fn save(&self) -> Vec<f64>"));
        assert!(src.contains("fn restore(&mut self, state: &[f64]) -> bool"));
        assert!(src.contains(".push(\"Count\""));
        assert!(src.contains(r#"Module::new(c"counter", c"0.1.0", Some(&PANEL), None)"#));
        assert!(src.contains("Count: {:.0}"));
        assert_eq!(src.matches('{').count(), src.matches('}').count());

        // A second module joins the workspace's members and keeps its gedk.
        create_module(&ws, "meter", &dir.join("nowhere")).expect("second module");
        let after = fs::read_to_string(ws.join("Cargo.toml")).expect("workspace");
        assert_eq!(
            after,
            ws_toml.replace(
                "members = [\"counter\"]",
                "members = [\n    \"counter\",\n    \"meter\",\n]"
            )
        );

        // A workspace the Workbench cannot edit stops before anything is written.
        fs::write(ws.join("Cargo.toml"), "# edited by hand\n").expect("edit workspace");
        let err = create_module(&ws, "gauge", &ok).expect_err("no [workspace]");
        assert!(
            err.starts_with("Could not add gauge to the members in"),
            "{err}"
        );
        assert!(!ws.join("gauge").exists());
        assert_eq!(
            fs::read_to_string(ws.join("Cargo.toml")).expect("workspace"),
            "# edited by hand\n"
        );

        assert_eq!(
            create_module(&ws, "counter", &ok),
            Err("A module named counter already exists.".to_owned())
        );
        assert!(create_module(&ws, "Bad Name", &ok).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_gedk_writes_nothing() {
        let dir = temp("no-ok");
        let ws = dir.join("ws");
        let err = create_module(&ws, "counter", &dir.join("nowhere")).expect_err("no kit");
        assert!(err.starts_with("There is no gedk crate at"));
        assert!(!ws.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_agents_md_writes_once_and_appends_without_rewriting_other_content() {
        let dir = temp("agents-md");
        let ws = dir.join("ok-modules");
        // Missing file: writes our block with the marker, manifest, skeleton, and rules.
        ensure_agents_md(&ws).expect("write agents");
        let text = fs::read_to_string(ws.join("AGENTS.md")).expect("read agents");
        assert!(text.contains(AGENTS_MARKER));
        assert!(!text.contains("gedk_module"));
        assert!(text.contains("[workspace] members"));
        assert!(text.contains("discovers the new member automatically"));

        // Existing file with marker: untouched even if user added notes below.
        let custom = format!("# My notes\n\n{text}\nCustom footer.\n");
        fs::write(ws.join("AGENTS.md"), &custom).expect("custom");
        ensure_agents_md(&ws).expect("keep existing");
        assert_eq!(
            fs::read_to_string(ws.join("AGENTS.md")).expect("read"),
            custom
        );

        // Existing file without marker: preserves content verbatim and appends our block.
        let mine = "# Workspace notes\nDo not rewrite this line.";
        fs::write(ws.join("AGENTS.md"), mine).expect("mine");
        ensure_agents_md(&ws).expect("append");
        let after = fs::read_to_string(ws.join("AGENTS.md")).expect("read appended");
        assert!(after.starts_with("# Workspace notes\nDo not rewrite this line.\n\n"));
        assert!(after.contains(AGENTS_MARKER));
        assert_eq!(after.matches(AGENTS_MARKER).count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sandbox_workspaces_seed_the_lock_once_and_document_only_the_selected_shape() {
        let dir=tempfile::tempdir().unwrap();
        let ok=kit(dir.path());
        let root=dir.path().join("kit");
        fs::write(root.join("Cargo.lock"),"version = 4\n").unwrap();
        let ws=dir.path().join("audio");
        ensure_workspace(&ws,Some(&ok)).unwrap();
        assert_eq!(fs::read_to_string(ws.join("Cargo.lock")).unwrap(),"version = 4\n");
        let agents=fs::read_to_string(ws.join("AGENTS.md")).unwrap();
        assert!(agents.contains("pub fn create_app("));
        assert!(agents.contains("[[package.metadata.workbench.views]]"));
        assert!(!agents.contains("fn gedk_module()") && !agents.contains("cdylib"));
        assert!(!fs::read_to_string(ws.join("Cargo.toml")).unwrap().contains("default-features = false"));
        fs::write(ws.join("Cargo.lock"),"# local").unwrap();
        ensure_workspace(&ws,Some(&ok)).unwrap();
        assert_eq!(fs::read_to_string(ws.join("Cargo.lock")).unwrap(),"# local");
        let module=crate::workbench::canvas::RailsConfig {target_shape:crate::workbench::canvas::TargetShape::Module,..Default::default()};
        sync_agents_rails(&ws,&module.agents_md_block()).unwrap();
        let agents=fs::read_to_string(ws.join("AGENTS.md")).unwrap();
        assert!(agents.contains("fn gedk_module()") && !agents.contains("Target shape (`sandbox`)"));
        assert!(agents.contains("[[package.metadata.workbench.views]]"));
    }

    #[test]
    fn duplicate_sandbox_gets_an_independent_package_and_sources() {
        let dir=tempfile::tempdir().unwrap();
        let ok=kit(dir.path());
        let src=dir.path().join("original");
        let manifest=create_sandbox_app(&src,"panel",&ok).unwrap();
        let target=crate::workbench::project::Target {
            package:"panel".into(),lib_name:"panel".into(),manifest,
            tier:crate::workbench::project::Tier::Sandbox {root:"crate::create_app".into()},
            ok_dir:Some(dir.path().join("kit")),ok_has_host:true,view:None,
        };
        let (copy,name)=duplicate_sandbox(&dir.path().join("copies"),&target,&ok).unwrap();
        assert!(name.starts_with("panel-copy-"));
        assert!(metadata(&copy).unwrap().contains(&name));
        let path=copy.parent().unwrap().join("src/lib.rs");
        let orig=src.join("src/lib.rs");
        assert_eq!(fs::read(&orig).unwrap(),fs::read(&path).unwrap());
        fs::write(&path,"").unwrap();
        assert!(!fs::read(orig).unwrap().is_empty());
    }

    #[test]
    fn ensure_workspace_creates_valid_empty_workspace_and_agents_md() {
        let dir = temp("ensure-ws");
        let ok = kit(&dir);
        let ws = dir.join("ok-modules");
        let manifest = ensure_workspace(&ws, Some(&ok)).expect("ensure workspace");
        assert_eq!(manifest, ws.join("Cargo.toml"));
        assert!(ws.join("AGENTS.md").is_file());
        let ws_toml = fs::read_to_string(&manifest).expect("ws toml");
        assert!(ws_toml.contains("members = []"));
        assert!(ws_toml.contains("gedk = { path ="));
        // Cargo metadata succeeds on the empty workspace.
        metadata(&manifest).unwrap_or_else(|e| panic!("cargo metadata failed: {e}"));
        // Calling again works even without ok_crate because Cargo.toml already exists.
        let manifest2 = ensure_workspace(&ws, None).expect("second call");
        assert_eq!(manifest2, manifest);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn discover_sandboxes_finds_cargo_dirs_and_skips_preview_and_other_dirs() {
        let dir = temp("discover-sb");
        let ok = kit(&dir);
        let sb_a = dir.join("sandbox-alpha");
        let sb_b = dir.join("cargo-beta");
        let preview = dir.join("cargo-alpha-preview");
        let other = dir.join("not-a-sandbox");
        create_sandbox_app(&sb_a, "alpha", &ok).expect("alpha");
        create_sandbox_app(&sb_b, "beta", &ok).expect("beta");
        create_sandbox_app(&preview, "alpha-preview", &ok).expect("preview");
        create_sandbox_app(&other, "other", &ok).expect("other");

        let found = discover_sandboxes_in(&dir);
        let ids: Vec<&str> = found.iter().map(|s| s.id.as_str()).collect();
        assert!(ids.contains(&"sandbox-alpha"));
        assert!(ids.contains(&"cargo-beta"));
        assert!(!ids.contains(&"cargo-alpha-preview"));
        assert!(!ids.contains(&"not-a-sandbox"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pin_local_gedk_preserves_valid_local_and_repins_registry_or_broken() {
        let dir = temp("pin-ok");
        let ok_a = kit(&dir);
        let ok_b = dir.join("other-ok");
        fs::create_dir_all(ok_b.join("src")).expect("ok_b");
        fs::write(
            ok_b.join("Cargo.toml"),
            "[package]\nname = \"gedk\"\nversion = \"0.1.0\"\n",
        )
        .expect("ok_b manifest");

        let m = dir.join("Cargo.toml");
        // Valid local path (ok_b) is preserved even when ok_a is passed.
        let local_toml = format!(
            "[package]\nname = \"sb\"\nversion = \"0.1.0\"\n[dependencies]\ngedk = {{ path = {} }}\n",
            toml_str(&ok_b.to_string_lossy())
        );
        fs::write(&m, &local_toml).expect("write local");
        assert!(!pin_local_gedk(&m, &ok_a).expect("keep local"));
        assert_eq!(fs::read_to_string(&m).expect("read"), local_toml);

        // Registry spec is re-pinned to ok_a.
        fs::write(
            &m,
            "[package]\nname = \"sb\"\nversion = \"0.1.0\"\n[dependencies]\ngedk = \"0.1.0\"\n",
        )
        .expect("write registry");
        assert!(pin_local_gedk(&m, &ok_a).expect("repin registry"));
        let after = fs::read_to_string(&m).expect("read");
        assert!(after.contains(&ok_a.to_string_lossy().to_string()));

        // Broken local path is re-pinned to ok_a.
        fs::write(
            &m,
            "[package]\nname = \"sb\"\nversion = \"0.1.0\"\n[dependencies]\ngedk = { path = \"/nonexistent/gedk\" }\n",
        )
        .expect("write broken");
        assert!(pin_local_gedk(&m, &ok_a).expect("repin broken"));
        assert!(fs::read_to_string(&m)
            .expect("read")
            .contains(&ok_a.to_string_lossy().to_string()));

        // Deleted gedk dependency is restored under [dependencies].
        fs::write(
            &m,
            "[package]\nname = \"sb\"\nversion = \"0.1.0\"\n\n[dependencies]\n",
        )
        .expect("write missing dep");
        assert!(pin_local_gedk(&m, &ok_a).expect("restore missing dep"));
        assert!(fs::read_to_string(&m)
            .expect("read")
            .contains(&ok_a.to_string_lossy().to_string()));

        // Workspace-inherited dependency is left untouched.
        let ws_toml = "[package]\nname = \"m\"\n[dependencies]\ngedk.workspace = true\n";
        fs::write(&m, ws_toml).expect("write ws");
        assert!(!pin_local_gedk(&m, &ok_a).expect("keep ws"));
        assert_eq!(fs::read_to_string(&m).expect("read"), ws_toml);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_sandbox_zip_creates_clean_archive_excluding_target() {
        let dir = temp("export-zip");
        let ok = kit(&dir);
        let sb = dir.join("sandbox-zipdemo");
        create_sandbox_app(&sb, "zipdemo", &ok).expect("scaffold");
        fs::create_dir_all(sb.join("target/debug")).expect("mkdir target");
        fs::write(sb.join("target/debug/junk"), b"skip me").expect("write junk");
        let zip_path = dir.join("out/zipdemo.zip");
        let got = export_sandbox_zip(&sb, &zip_path).expect("zip export");
        assert_eq!(got, zip_path);
        assert!(zip_path.is_file());
        let listing = std::process::Command::new("unzip")
            .args(["-l", &zip_path.to_string_lossy()])
            .output()
            .expect("unzip -l");
        assert!(listing.status.success());
        let text = String::from_utf8_lossy(&listing.stdout);
        assert!(text.contains("Cargo.toml"));
        assert!(text.contains("src/app.rs"));
        assert!(text.contains("src/node_bus.rs"));
        assert!(!text.contains("target/debug/junk"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_agents_rails_updates_delimited_block_without_touching_user_notes() {
        let dir = temp("sync-rails");
        let ws = dir.join("ws");
        fs::create_dir_all(&ws).expect("mkdir");
        fs::write(ws.join("AGENTS.md"), "# User header\nKeep this.\n").expect("write");

        sync_agents_rails(&ws, "## Active Workbench Rails\n- rail-a").expect("first sync");
        let first = fs::read_to_string(ws.join("AGENTS.md")).expect("read");
        assert!(first.contains("# User header\nKeep this."));
        assert!(first.contains("- rail-a"));
        assert_eq!(first.matches(AGENTS_RAILS_START).count(), 1);

        sync_agents_rails(&ws, "## Active Workbench Rails\n- rail-b").expect("second sync");
        let second = fs::read_to_string(ws.join("AGENTS.md")).expect("read");
        assert!(second.contains("# User header\nKeep this."));
        assert!(!second.contains("- rail-a"));
        assert!(second.contains("- rail-b"));
        assert_eq!(second.matches(AGENTS_RAILS_START).count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_nerves_otp_app_emits_clean_otp_structure_without_source_priv_dir() {
        let dir = temp("nerves-export");
        let ok = kit(&dir);
        let sb_dir = dir.join("cargo-demo");
        create_sandbox_app(&sb_dir, "demo-panel", &ok).expect("sandbox");
        let out_dir = dir.join("nerves-export/demo_panel");

        let mix_path =
            export_nerves_otp_app(&out_dir, "demo-panel", &sb_dir, &ok).expect("export otp");
        assert_eq!(mix_path, out_dir.join("mix.exs"));

        // Per Nerves non-BEAM compilation guide: zero source priv/ directory.
        assert!(
            !out_dir.join("priv").exists(),
            "exported OTP source tree must not contain a priv/ directory"
        );

        let mix_exs = fs::read_to_string(&mix_path).expect("mix.exs");
        assert!(mix_exs.contains("compilers: [:rust_port] ++ Mix.compilers()"));
        assert!(mix_exs.contains("Mix.Project.app_path(), \"priv\""));
        assert!(mix_exs.contains("Mix.Project.build_path()"));
        assert!(mix_exs.contains("\"--offline\""));

        let app_ex = fs::read_to_string(out_dir.join("lib/demo_panel/application.ex"))
            .expect("application.ex");
        assert!(app_ex.contains("Supervisor.start_link"));
        assert!(app_ex.contains(":btv_node_bus"));

        let bus_ex =
            fs::read_to_string(out_dir.join("lib/demo_panel/node_bus.ex")).expect("node_bus.ex");
        assert!(bus_ex.contains(":pg.join"));
        assert!(bus_ex.contains("Node.list()"));
        assert!(bus_ex.contains("retained"));

        let port_ex =
            fs::read_to_string(out_dir.join("lib/demo_panel/ui_port.ex")).expect("ui_port.ex");
        assert!(port_ex.contains("{:packet, 4}"));
        assert!(port_ex.contains("Application.app_dir(:demo_panel, \"priv/demo_panel_port\")"));

        let native_main =
            fs::read_to_string(out_dir.join("native/src/main.rs")).expect("native main.rs");
        assert!(native_main.contains("demo_panel::create_app(app)"));
        assert!(native_main.contains("SoftwareRunner::new"));
        assert!(bus_ex.contains("BTV_NODE_BUS_SOCK"));
        assert!(bus_ex.contains(":pg.monitor(@pg_scope, :node_bus_peers)"));
        assert!(port_ex.contains("BTV_DISABLE_PORT"));
        assert!(port_ex.contains("last_error"));
        assert!(native_main.contains("clamp(64, 4096)"));
        assert!(native_main.contains("GEDK_ALLOW_CRASH_CMD"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_nerves_otp_app_with_adapter_root_wraps_qualified_root_in_port_shell() {
        let dir = temp("nerves-export-adapter");
        let ok = kit(&dir);
        let sb_dir = dir.join("adapter-demo");
        create_sandbox_app(&sb_dir, "adapter-demo", &ok).expect("sandbox");
        let out_dir = dir.join("nerves-export/adapter_demo");

        export_nerves_otp_app_with_entry(
            &out_dir,
            "adapter-demo",
            &sb_dir,
            &ok,
            ExportEntry::AdapterRoot("crate::ui::root".to_owned()),
        )
        .expect("export adapter otp");

        let native_main =
            fs::read_to_string(out_dir.join("native/src/main.rs")).expect("native main.rs");
        assert!(native_main.contains("struct PortShell"));
        assert!(native_main.contains("let root = adapter_demo::ui::root(cx);"));
        assert!(native_main.contains("app.new_entity(PortShell::new)"));
        assert!(!native_main.contains("create_app(app)"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "runs a real release Cargo + Mix BEAM build against local sandbox/gedk"]
    fn export_nerves_otp_app_live_mix_compile_and_boot_under_beam() {
        let Some(ok) = gedk::default_gedk_source_dir()
            .map(|r| {
                let nested = r.join("crates/gedk");
                if nested.join("src/software.rs").is_file() {
                    nested
                } else {
                    r
                }
            })
            .filter(|p| p.join("src/software.rs").is_file())
            .or_else(|| {
                let fallback = PathBuf::from(
                    "/home/offlineartisan/code/gedk/crates/gedk",
                );
                fallback.join("src/software.rs").is_file().then_some(fallback)
            })
        else {
            panic!("no local gedk checkout with software.rs found");
        };

        let dir = temp("beam-live-e2e");
        let sb = dir.join("sandbox");
        let out = dir.join("otp");
        create_sandbox_app(&sb, "beam_demo", &ok).expect("scaffold sandbox");
        export_nerves_otp_app(&out, "beam_demo", &sb, &ok).expect("export");
        assert!(!out.join("priv").exists(), "must never create source priv/");

        let compile = std::process::Command::new("mix")
            .args(["compile", "--warnings-as-errors"])
            .current_dir(&out)
            .output()
            .expect("run mix compile");
        assert!(
            compile.status.success(),
            "mix compile failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&compile.stdout),
            String::from_utf8_lossy(&compile.stderr),
        );

        let bin = out.join("_build/dev/lib/beam_demo/priv/beam_demo_port");
        assert!(bin.is_file(), "expected compiled port binary at {}", bin.display());

        let script = r#"
          Process.sleep(250)
          peers = BeamDemo.NodeBus.peers()
          true = length(peers) >= 1
          :ok = BeamDemo.NodeBus.publish("probe@beam", "workbench/canvas", "hello-from-beam", true)
          retained = BeamDemo.NodeBus.join("workbench/canvas", self())
          {"probe@beam", "hello-from-beam"} = retained
          IO.puts("BEAM_LIVE_OK peers=#{inspect(peers)} retained=#{inspect(retained)}")
        "#;
        let run = std::process::Command::new("mix")
            .args(["run", "-e", script])
            .current_dir(&out)
            .output()
            .expect("run mix run");
        assert!(
            run.status.success(),
            "mix run failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr),
        );
        let stdout = String::from_utf8_lossy(&run.stdout);
        assert!(
            stdout.contains("BEAM_LIVE_OK"),
            "unexpected mix run stdout: {stdout}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
