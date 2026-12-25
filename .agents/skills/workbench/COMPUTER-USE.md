# Offscreen computer-use, canvas registration & export verification

Consult this reference during Steps 4–7 of `/workbench`. Repo paths below are relative to `/home/offlineartisan/.t3/projects/gedk`. Place every temporary harness, build output, and capture directory under `~/scratch/<task>/` (leaving `/tmp` free of Cargo targets and leaving the `gedk` repo untouched). Pin path dependencies on `crates/gedk` and `crates/gedk-workbench`, copy the `gedk` repo's `Cargo.lock`, and set `CARGO_TARGET_DIR=/home/offlineartisan/.t3/projects/gedk/target` (or `<workspace>/target`) to reuse warm builds.

## 1. Fast per-view / per-app capture via `SoftwareRunner`

Create a lightweight runner crate in `~/scratch/<task>/` depending on `gedk` and your workspace member crates, copy `<workspace>/Cargo.lock` into it, and run `CARGO_TARGET_DIR=<workspace>/target cargo run --offline --manifest-path ~/scratch/<task>/Cargo.toml -- <out-dir> [target ...]`.

Key `SoftwareRunner` facts (`gedk::software::SoftwareRunner`):
- Construct `SoftwareRunner::new((w, h), 1.0, |app| ...)` for every target size: `window_options()` logical dimensions (plus a resized desktop pass for `DesktopApp`, or `(<fitted width>, 169)` for `AudioPlugin { live_height: true }`). For declared views (`HostView`), render each view entity directly (`app.set_theme_family(ThemeFamily::Workbench); let _ = app.load_bundled_fonts(); app.new_entity(View::new)`) as well as `crate_ident::create_app(app)`.
- Call `let _ = runner.load_bundled_fonts();` before rendering.
- Run **2 frames** (`frame(clear)`, `window.mark_dirty()`, `frame(clear)`) so initial layout settles.
- `runner.pixels()` returns premultiplied **BGRA8** (top-left). Swap channels `0` and `2` (`R = px[2], G = px[1], B = px[0]`) and encode PNG directly with `gedk_workbench::workbench::png::encode_rgba(w, h, &rgba)` (or write RGBA/PPM for Python PIL contact-sheet stitching).
- Measure non-background pixel ratio to fail fast on blank renders, stitch a grid contact sheet (one row per view/app, one column per size/state), and open both the contact sheet and full-size PNGs with `read_file`.

For built-in activity or wavetable visual checks, run the repo's offline labs directly:
```sh
cargo run --offline -p gedk-workbench --example activity_lab -- ~/scratch/<task>/activity [--frames]
cargo run --release --offline -p gedk-workbench --example wavetable_lab -- ~/scratch/<task>/wavetable
```

## 2. Canvas registration & 2-tier QOI seeding

Workbench state lives in `~/.local/share/btv/workbench/{projects.json,canvas.json}` (`$GEDK_DATA/workbench` when set). Workbench loads these once at startup and rewrites them on every edit, so close Workbench before registering. Mutate state strictly through `ProjectStore` and `CanvasStore` so `apps`, `options`, `places`, `selection`, and `rails` stay intact. `AppKey.workspace` must equal the `workspace_root` reported by `cargo metadata`.

### A. Single app with declared views on its own `AppCanvas` (default for new apps)

```rust
use gedk_workbench::workbench::canvas::{
    AppKey, CanvasStore, DesktopPlatform, ReleaseTarget, view_slot,
};
use gedk_workbench::workbench::project::{Preset, ProjectStore};

let data = home.join(".local/share/btv/workbench");
let mut projects = ProjectStore::load(&data);
projects.add(&ws_manifest)?; // returns existing index if already registered
projects.save()?;

let mut canvas = CanvasStore::load(&data);
let app_id = canvas
    .app_of(&ws_root, pkg)
    .map(|a| a.id.clone())
    .unwrap_or_else(|| canvas.add_app(app_title));
if let Some(app) = canvas.app_mut(&app_id) {
    app.name = app_title.into();
    app.workspace = Some(ws_root.clone());
    app.package = Some(pkg.into());
    app.design_system = Some(design_id.into());
    app.release_target = Some(release); // DesktopApp { platform } or AudioPlugin { live_height }
}
// Preset::App(w, h) / Preset::Live(w) follow window_options() automatically;
// Preset::for_target(Some(release)) gives Medium (fixed 800×600) for DesktopApp.
let preset = match release {
    ReleaseTarget::AudioPlugin { live_height: true } => Preset::Live(opts.width),
    _ => Preset::App(opts.width, opts.height),
};
let count = view_ids.len();
for (i, vid) in view_ids.iter().enumerate() {
    let key = AppKey::of_view(&ws_root, pkg, vid);
    let (x, y) = view_slot(i, count, preset);
    canvas.place_frame_at(&key, x, y, preset, 1.0);
    if let Some(f) = canvas.frame_mut(&key) {
        f.design_system = Some(design_id.into());
        f.release_target = Some(release);
    }
}
canvas.show(Some(&app_id));
canvas.clear_selection();
canvas.save()?;
```

### B. Multi-app suite on the Shared canvas (`Section`)

```rust
use gedk_workbench::workbench::canvas::{AppKey, CanvasStore, Section};
use gedk_workbench::workbench::project::Preset;

canvas.show(None);
let preset = Preset::for_target(Some(release));
for pkg in &packages {
    let key = AppKey::new(&ws_root, pkg);
    canvas.ensure_frame(&key, preset, 1.0);
    if let Some(f) = canvas.frame_mut(&key) {
        f.design_system = Some(design_id.into());
        f.release_target = Some(release);
    }
}
canvas.places.sections.retain(|s| s.name != suite_name);
canvas.places.sections.push(Section { name: suite_name.into(), members: keys.clone() });
canvas.arrange_sections(); // lays out each section on a non-overlapping shelf
canvas.select_only(entry_key);
canvas.save()?;
```

Stamping `design_system` and `release_target` on the `AppCanvas` and every `FrameRecord` feeds the locked design system and target chrome into every later **Chat** and **Fix right here…** conversation.

**2-tier QOI frame cache (`~/.cache/btv/workbench/frames/`):** call `gedk_workbench::workbench::canvas::save_cached_qoi_tiers(&cache_dir, &key, w, h, &rgba)` for every frame/view `AppKey` (using `AppKey::of_view(&ws_root, pkg, vid)` for declared views, which writes `<pkg>--<vid>-<hash>.qoi` and `.thumb.qoi`). `save_cached_qoi_tiers` accepts either `~/.cache/btv/workbench` or `~/.cache/btv/workbench/frames`. Re-seed after dimension changes so cached previews keep exact aspect ratios.

## 3. Live Workbench offscreen verification

Three lanes drive the real `DeskAppView` Workbench offscreen:

- **Declared-view end-to-end replay (`workbench_shot --views`):**
  ```sh
  cargo run --offline -p gedk-workbench --example workbench_shot -- <app-dir> ~/scratch/<task>/views-shot --views [--retina]
  ```
  Exercises the full multi-view lifecycle with a scripted agent (for multi-view crates following the `VIEW_RAIL` layout: declared views in `Cargo.toml`, `src/model.rs`, `src/views/<id>.rs`, `src/app.rs`, `src/lib.rs`, `src/main.rs`): setup → dashed planned views (`views-plan.png`) → incremental view builds and background picturing (`views-building.png`, `views-built.png`) → selecting a view (`views-selected.png`) → view-scoped chat edit (`views-one-view-run.png`, `views-one-view-done.png`) → cross-view `Option:` prompt (`views-choice.png`) → per-app canvas switcher (`views-canvases.png`). Other flags: `--setup`, `--states`, `--rails`, `--break`, `--retina`.
- **Interactive offscreen recorder (`workbench_record`):**
  Build with `cargo build --offline -p gedk-workbench --example workbench_record`, start `target/debug/examples/workbench_record run --data-dir <tour-data>/workbench --workspace <ws> --video <out>.mp4 --sock <ctl>.sock [--width 1600 --height 900 --fps 24 --cache-home <dir>]` (requires `ffmpeg`), and drive with `target/debug/examples/workbench_record ctl <ctl>.sock <cmd>`: `status`, `a11y`, `click-name`, `hover-name`, `click-at`, `click-in-frame`, `right-click-frame-title`, `move-to`, `drag`, `scroll-at`, `type`, `key`, `wait`, `wait-running`, `wait-frames`, `rediscover`, `agent-say`, `screenshot`, `stop`.
- **Custom scripted harness (`OffscreenRunner<DeskAppView>`):**
  Model a scratch crate in `~/scratch/<task>/` on `crates/gedk-workbench/examples/workbench_shot.rs` (`click_by_name`, `a11y_text`, `pump` / `pump_with_count`). Forward `gedk_workbench::workbench::wire::WORKER_FLAG` to `gedk_workbench::workbench::worker::run()` at the top of `main()` so Workbench spawns workers with the harness binary.

Shared live-tour conventions:
- **Isolated data dir:** register into `~/scratch/<task>/tour-data/workbench/` so tour clicks leave live state untouched; copy live `projects.json`/`canvas.json` read-only only for a full-canvas overview shot.
- **Locate by accessibility name:** **Chat** opens on the left, **Tools** starts closed on the right, and narrow windows show one dock at a time. Workbench's six independently reloadable UI sections mirror their accessibility trees into the host; set `GEDK_WORKBENCH_SECTIONS=0` to debug against the pure native control tree. Resolve every button/frame/view by a11y name (`"<pkg> frame"` or `"<View Title> view"`).
- **Resting reopen:** a reopened canvas starts resting with no worker running until a frame or view is clicked (or a new app is selected). Select a frame before waiting for `surface::current().is_some()`.

Shared-canvas / suite tour sequence:
1. Wait for `surface::current().is_some()` and `Reloaded`/`running`/`fps` in a11y text → shoot initial live frame.
2. Click **Tools** → **Inspect** → shoot live `node-bus.sock`, peer count, topics, build and round-trip timings (**Problems** and **Log** sit beside it).
3. Click **Actions** → shoot the menu (New Cargo sandbox, Launch BEAM/Nerves node, Export OTP app, Export sandbox ZIP, guardrails) → click clear canvas space to dismiss.
4. Click **Canvas** and pick the suite's `Section` → shoot fitted suite (fit before looking up off-viewport frame bounds in `accessibility_specs()`).
5. Record `surface::published_count()`, click a second frame's center, wait for `published_count() > before && surface::current().is_some()`, and shoot the hot-switched live frame while the first holds its QOI picture.
6. On a copied 100+ frame canvas where the selected frame starts off-screen, wait only for `surface::current().is_some()`, then **Zoom → Fit all** and shoot.

Canvas manipulation shortcuts: drag empty canvas to marquee-select, hold **Shift/Ctrl/Cmd** to toggle selection, drag a title bar to move, **Ctrl/Cmd+Z** to undo layout edits, click inside the running frame to route keyboard input.

## 4. Export verification (`gedk_workbench::workbench::template`)

- **Standalone ZIP:** `export_sandbox_zip(&ws.join(pkg), &out_zip)` → assert archive size `> 4 KB`.
- **BEAM/Nerves OTP app:** `export_nerves_otp_app(&otp_dir, pkg, &ws.join(pkg), &gedk_crate)` (works for both single-surface sandboxes and declared-view apps exposing `pub fn create_app` in `src/lib.rs`) → assert `otp_dir.join("mix.exs").is_file()`, `otp_dir.join("native/Cargo.toml").is_file()`, and `!otp_dir.join("priv").exists()` (native Rust Port compiles into `_build/.../priv/`).
- **Live Elixir compile check:** run `mix compile` inside `otp_dir` (when `mix` is installed) and confirm `Generated <pkg_ident> app` cleanly.
