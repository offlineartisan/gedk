# Offscreen computer-use, canvas registration & export verification

Consult this reference during Steps 4–7 of `/workbench`. Paths below are relative to the gedk repo, `/home/offlineartisan/.t3/projects/gedk`. Build every temporary harness as its own crate in your scratch directory, with path dependencies on `crates/gedk` and `crates/gedk-workbench`, a copy of the gedk repo's `Cargo.lock`, and `CARGO_TARGET_DIR=/home/offlineartisan/.t3/projects/gedk/target` so it reuses the Workbench's warm build. The gedk repo then gains no files.

## 1. Fast per-app capture via `SoftwareRunner`

Create a lightweight runner crate in your scratch directory depending on `gedk` and the workspace member crates, copy `<workspace>/Cargo.lock` into it, and build with `CARGO_TARGET_DIR=<workspace>/target cargo run --offline --manifest-path <scratch>/Cargo.toml -- <out-dir> [pkg ...]`.

Key `SoftwareRunner` facts (`gedk::software::SoftwareRunner`):
- `SoftwareRunner::new((w, h), 1.0, |app| crate_ident::create_app(app))`, once per release-target size: `(800, 600)` desktop, tight control-fitted plugin bounds for `AudioPlugin { live_height: false }`, or `(<fitted width>, 169)` for optional Live height (`AudioPlugin { live_height: true }`).
- Call `let _ = runner.load_bundled_fonts();` before rendering.
- Run **2 frames** (`frame(clear)`, `window.mark_dirty()`, `frame(clear)`) so initial layout settles.
- `runner.pixels()` returns **premultiplied BGRA8** (top-left). Swap channels `0` and `2` (`R = px[2], G = px[1], B = px[0]`) when writing PPM/PNG/RGBA.
- Measure non-background pixel ratio to fail fast on blank renders, convert `.ppm` → `.png` with Python PIL, and stitch a contact sheet (half-size tiles, one row per app, one column per layout) so all apps can be inspected together and individually via `read_file`.

## 2. Canvas registration & 2-tier QOI seeding

Workbench state lives in `~/.local/share/btv/workbench/` (`$GEDK_DATA/workbench/` when set). It loads `projects.json` and `canvas.json` once at startup and rewrites them on every change, so quit the Workbench before registering, or its next save discards your edit. Register through the stores, never by hand-editing JSON. The stores carry `options`, `places` (sections and saved views), `selection` and `rails` that a hand edit drops or corrupts:

```rust
use gedk_workbench::workbench::canvas::{AppKey, CanvasStore, ReleaseTarget, Section};
use gedk_workbench::workbench::project::{Preset, ProjectStore};

let data = home.join(".local/share/btv/workbench");
let mut projects = ProjectStore::load(&data);
projects.add(&ws_manifest)?; // returns the existing index when already present
projects.save()?;

let mut canvas = CanvasStore::load(&data);
for pkg in &packages {
    let key = AppKey::new(&ws_root, pkg);
    canvas.ensure_frame(&key, Preset::Medium, 1.0); // free slot, 48-unit gap, 8-unit snap
    let f = canvas.frame_mut(&key).unwrap();
    f.design_system = Some(design_id.into());
    f.release_target = Some(release); // e.g. ReleaseTarget::AudioPlugin { live_height: false } (or true for optional 169 px Live height)
}
canvas.places.sections.retain(|s| s.name != suite_name);
canvas.places.sections.push(Section { name: suite_name.into(), members: keys.clone() });
canvas.select_only(entry_key);
canvas.save()?;
```

Check the field names against `canvas.rs` and `project.rs` before compiling. The `AppKey.workspace` must equal the workspace root `cargo metadata` reports. The stamped `design_system` and `release_target` are what feed the locked design and target into every later **Fix right here…** conversation on that frame.

**2-tier QOI frame cache (`~/.cache/btv/workbench/frames/`):** call `gedk_workbench::workbench::canvas::save_cached_qoi_tiers(&cache_dir, &AppKey::new(ws, pkg), w, h, &rgba)` for every app. This atomically writes both `<slug>-<hash>.qoi` (full-res) and `<slug>-<hash>.thumb.qoi` (overview thumbnail) so every frame renders crisp immediately on canvas load with minimal RAM.

## 3. Live `OffscreenRunner<DeskAppView>` computer-use tour

Two drivers exist:

- **Scripted:** model a scratch harness on `crates/gedk-workbench/examples/workbench_shot.rs` (`click_by_name`, `a11y_text`, ready-waits).
- **Interactive:** from the gedk repo, build with `cargo build --offline -p gedk-workbench --example workbench_record`, start `target/debug/examples/workbench_record run --data-dir <tour-data>/workbench --workspace <ws> --video <out>.mp4 --sock <ctl>.sock` in the background, then drive it step by step with `target/debug/examples/workbench_record ctl <ctl>.sock <command>` (`click-name`, `click-in-frame`, `wait-running`, `a11y`, `screenshot`, `stop`; the `ctl` match in the source lists every argument). It needs `ffmpeg`.

Either way:

- **Worker dispatch guard at top of `main()`** (scripted harness): forward `gedk_workbench::workbench::wire::WORKER_FLAG` to `gedk_workbench::workbench::worker::run()` so the Workbench can spawn module workers using the harness binary itself.
- **Isolated tour data dir:** register the suite (§2) into a temporary `<out>/tour-data/workbench/` so clicks never mutate the user's live state. Use a read-only copy of the live `projects.json`/`canvas.json` only for the full canvas overview.
- **Layout at startup:** **Chat** is open on the left and **Tools** is closed on the right; narrow windows show one panel at a time. Locate controls by accessibility name, never by fixed coordinates.

Tour actions:
1. Wait for `surface::current().is_some()` and `Reloaded`/`running`/`fps` in accessibility text → shoot the initial live frame.
2. Click **Tools** → **Inspect** → shoot the rail (live `node-bus.sock`, peer count, topics, build and round-trip timings). **Problems** and **Log** sit beside it.
3. Click **Actions** → shoot the menu (New Cargo sandbox, Launch BEAM/Nerves node, Export OTP app, Export sandbox ZIP, guardrails) → click clear canvas space to dismiss.
4. Click **Canvas** and choose the suite's section → shoot; the section selects and fits every suite frame.
5. **Fit before clicking other frames:** off-viewport frames are missing from `accessibility_specs()`, so fit first (the section, or **Zoom** → **Fit all**), then look up `"<pkg> frame"` bounds.
6. Record `surface::published_count()`, click the second frame's center, wait for `published_count() > before && surface::current().is_some()`, and shoot the hot-switched live frame. The first frame should now hold its QOI picture.
7. **Large full-canvas overview gotcha:** on a copied canvas with 100+ frames where the selected live frame starts off-screen, wait only for `surface::current().is_some()` (not for `"running"` in on-screen a11y text), then **Zoom** → **Fit all** and shoot.

Clicks on the canvas manipulate frames: a drag on empty canvas marquee-selects, a drag on a title bar moves the selection, and **Ctrl/Cmd+Z** undoes a layout change. Click inside the running app to give it keyboard input.

## 4. Export verification

Using `gedk_workbench::workbench::template`:
- **Standalone ZIP:** `export_sandbox_zip(&ws.join(pkg), &out_zip)` → assert archive size `> 4 KB`.
- **BEAM/Nerves OTP app:** `export_nerves_otp_app(&otp_dir, pkg, &ws.join(pkg), &gedk_crate)` (returns the `mix.exs` path inside `otp_dir`) → assert `otp_dir.join("mix.exs").is_file()`, `otp_dir.join("native/Cargo.toml").is_file()`, and `!otp_dir.join("priv").exists()`.
- **Live Elixir compile check:** run `mix compile` inside an exported `otp_dir` to confirm `Generated <pkg_ident> app` cleanly.
