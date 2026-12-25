---
name: workbench
description: Build, pixel-verify, and register single-app multi-view canvases or multi-app suites on GEDK Workbench via offscreen computer-use loops.
disable-model-invocation: true
---

Develop single apps (each on its own per-app canvas, split into declared views by moment of use for _view-scoped_ editing) or multi-app suites (on the shared canvas under one `Section`) using a _tight_, _pixel-verified_, _offline_ computer-use loop. Every crate compiles `--offline` against the local `gedk` checkout, stays _self-contained_ for standalone ZIP and BEAM/Nerves OTP export, and proves its UI through real PNG renders and live Workbench runs.

## Environment anchors (sources of truth)

Read these authoritative files directly on demand:

- **Local `gedk` crate to pin:** `/home/offlineartisan/.t3/projects/gedk/crates/gedk`
- **Rails, view contract, widget cheat sheet & exporters:** `crates/gedk-workbench/src/workbench/template.rs` (`VIEW_RAIL`, `ACTIVITY_RAIL`, `GEDK_API_CHEAT_SHEET`, `create_sandbox_app`, `export_sandbox_zip`, `export_nerves_otp_app`)
- **30 design systems (`DESIGNS` — 20 audio plugins first, 10 flat OKLCH desktop systems next):** `crates/gedk-workbench/sections/chat/src/view.rs`
- **Target chrome/layout rules & design lock:** `crates/gedk-workbench/src/ui/workbench/chat.rs` (`ReleaseTarget::guidance`, `apply_design`) and `docs/workbench/README.md`
- **Native activity & wavetable/IR guides:** `docs/workbench/activity.md` (`activity_lab`) and `docs/workbench/wavetable.md` (`wavetable_lab`)
- **Canvas, per-app canvas & project stores:** `crates/gedk-workbench/src/workbench/canvas.rs` (`CanvasStore`, `AppCanvas`, `AppKey`, `FrameRecord`, `ReleaseTarget`, `DesktopPlatform`, `Section`, `SavedView`, `view_slot`, `save_cached_qoi_tiers`, `arrange_sections`) and `project.rs` (`ProjectStore`, `Preset`, `AppPlan`, `ViewSpec`)
- **Live offscreen drivers:** `crates/gedk-workbench/examples/workbench_shot.rs` (`--views`, `--states`, `--setup`, `--break`, `--rails`, `--retina`) and `examples/workbench_record.rs` (real-time MP4 + Unix socket `ctl`)
- **Live state & cache:** `~/.local/share/btv/workbench/{projects.json,canvas.json}` (`$GEDK_DATA/workbench` when set) and `~/.cache/btv/workbench/frames/`

Legacy apps under `~/.local/share/btv/workbench/apps/` that still depend on `offline-kit` predate `gedk`; port them (`offline_kit::` → `gedk::`, repin the manifest) before registering.

## Disclosed references

- **Coding & audit gotchas:** read [`GEDK.md`](GEDK.md) before writing or reviewing any `src/views/*.rs`, `src/app.rs`, or `src/lib.rs` (`HostView` views, `workbench_state` hot-reload carry, `canvas` / `PathBuilder` / OKLab gradients, activity & wavetable controls, bold-font/glyph/shrink-wrap traps, Node Bus hygiene).
- **Capture, registration, live tours & exports:** read [`COMPUTER-USE.md`](COMPUTER-USE.md) at Steps 4–7 (`SoftwareRunner` harness, `AppCanvas` / `Section` registration, 2-tier QOI cache seeding, `workbench_shot --views` / `workbench_record` / `OffscreenRunner<DeskAppView>`, ZIP & OTP checks).
- **Desktop ergonomics & interaction tests:** read [`gedk-native`](../gedk-native/SKILL.md) for custom controls, bounded axes, and `TestApp::open_window` verification.
- **Audio plugin craft:** read [`gedk-native-taste`](../gedk-native-taste/SKILL.md) when targeting `AudioPlugin` for hardware lineages, plugin scale, and Live-height layout.
- **Transitions & loading states:** read [`gedk-native-motion`](../gedk-native-motion/SKILL.md) when implementing animations, springs, activity patterns, or reduced-motion fallbacks.

## Workflow

### 1. Lock the setup and view plan

Confirm three choices from the user's request, asking via the question tool for any omitted choice before scaffolding:

- **Release target (`ReleaseTarget`):**
  - `DesktopApp { platform }` with `DesktopPlatform::Linux` (default), `MacOs`, or `Windows`. Read `ReleaseTarget::guidance` in `chat.rs` for each platform's window chrome and natural desktop window proportions.
  - `AudioPlugin { live_height: false }` (unconstrained plugin-scale editor) or `AudioPlugin { live_height: true }` (`169` px Ableton Live device body).
- **Design system:** one versioned id from `DESIGNS` in `sections/chat/src/view.rs` — from the 10 flat OKLCH desktop systems (`DESIGNS[20..]`) for `DesktopApp`, or the 20 instrument systems (`DESIGNS[..20]`) for `AudioPlugin`. Read its `guide` and palette; one system governs the whole app or suite.
- **App shape & view split:**
  - **Single app (default):** split by moment of use into `1..=4` views (`VIEW_RAIL` in `template.rs`), keeping small tools to one view. Lock each view's `id`, `title`, `purpose`, `when`, `shows`, `leaves_out`, and `opens` transitions.
  - **Multi-app suite:** lock the member crate roster and shared-canvas `Section` name.

**Done when:** slug, `ReleaseTarget`, `DESIGNS` id, and the complete view table (or suite roster) are recorded and every later step consumes them.

### 2. Scaffold and warm one shared workspace

Create one Cargo workspace at `~/.local/share/btv/workbench/apps/<slug>/` sharing a single `Cargo.lock` and `target/`, with `[workspace.dependencies] gedk = { path = "/home/offlineartisan/.t3/projects/gedk/crates/gedk" }` and members using `gedk.workspace = true`. Copy `/home/offlineartisan/.t3/projects/gedk/Cargo.lock` into the workspace root so `--offline` resolves immediately.

Keep every member crate _self-contained_: place `src/node_bus.rs` (and any tiny shared wire helper) inside each crate's `src/` so standalone ZIP and BEAM/Nerves OTP exports compile on their own.

For a declared-view app, declare the plan in `<member>/Cargo.toml` first (`[lib] crate-type = ["rlib"]`, `[package.metadata.workbench]`, and every `[[package.metadata.workbench.views]]` entry without `panel` yet if streaming onto a live canvas) and define `pub fn window_options() -> WindowOptions` sized to the release target in `src/lib.rs`.

**Done when:** every manifest declares the full view plan (or suite members) and `cargo check --offline --workspace` exits `0`.

### 3. Implement views, standalone shell, and tests

Read [`GEDK.md`](GEDK.md) and build with `gedk` + `std` only, original CC0/BYO sample data, the locked `DESIGNS` palette and platform chrome, `self.poll_bus()` inside `render()`, native `activity_indicator` / `skeleton` / `Shimmer` for pending waits, and `wavetable` / `impulse_response` (styled via `WavetableStyle::for_design(id)`) when an instrument needs wavetable or IR pickers.

- **Declared-view app:** implement one view at a time as `HostView` + `Render` in `src/views/<id>.rs` (keeping shared state and `pub struct Open(pub &'static str)` in `src/model.rs`) and add `panel = "crate::views::<id>::<Type>"` to `Cargo.toml` as each compiles. Finish with `src/app.rs` (`AppView` composing every view entity and routing `Open`), `pub fn create_app(app: &mut App) -> Entity<app::AppView>` in `src/lib.rs`, and `src/main.rs` so standalone runs and exports work identically.
- **Single-surface sandbox or multi-app suite:** implement `src/app.rs` (`AppView`), `create_app`, `window_options`, and `src/main.rs`; add `pub mod workbench_state;` when live patch edits should survive hot reloads. For suites of 4+ crates, shard disjoint crate clusters across parallel builder subagents, passing each the `ReleaseTarget`, `DESIGNS` entry, and [`GEDK.md`](GEDK.md), scoped strictly to its assigned crates.
- **_View-scoped_ follow-up edits:** when a request carries `[Editing view <id>: <title>]` (or targets named views), edit only those views' files. If a change would alter another view or shared state, stop before editing and ask which views to change (using the question tool, or ending the reply with `Option: label | id, id | detail` lines per `VIEW_RAIL`).

Add focused domain and `TestApp::open_window` interaction tests covering core controls, state transitions, and edge cases.

**Done when:** `cargo check --offline --workspace` passes with `0` errors and `0` crate warnings, and `cargo test --offline --workspace` exits `0`.

### 4. Render and visually audit (`audit_v1`)

Follow [`COMPUTER-USE.md`](COMPUTER-USE.md) §1 to build a temporary `SoftwareRunner` capture harness in `~/scratch/<task>/` (reusing `CARGO_TARGET_DIR=<workspace>/target`). Render every view and standalone app at every target size (`window_options()` dims, a resized desktop check, or `169` px Live height) for 2 frames with `load_bundled_fonts()`, plus pending and reduced-motion states whenever activity feedback or animation is present. Convert BGRA8 to PNG and stitch a contact sheet.

Open the contact sheet and every full-size PNG with `read_file`. Catalogue every concrete defect by view/crate: clipped controls, truncated or wrapped pills/axis labels, shrink-wrapped voids, overlapping elements, low-contrast text, drift from the locked `DESIGNS` palette or `DesktopPlatform` chrome, a Live-height body exceeding `169` px, missing focus/active states, and math or BEAM RPC defects.

**Done when:** every view/app renders non-blank (`audit_v1/*.png`) at every target size, every PNG has been inspected via `read_file`, and every defect is catalogued by view/crate.

### 5. Polish and re-verify (`audit_v2`)

Fix every catalogued visual, layout, math, and bus defect. For multi-app suites, dispatch parallel reviewer/polisher subagents per cluster to inspect `audit_v1/*.png` via `read_file`, audit pixels plus domain math and RPCs, re-check `--offline` (`0` warnings), re-render into `audit_v2/*.png`, and confirm every fix visually.

Stitch and inspect the full `audit_v2` contact sheet end-to-end.

**Done when:** every view/app in `audit_v2` passes pixel inspection with zero catalogued defects remaining, and `cargo test --offline --workspace` exits `0` with `0` warnings.

### 6. Register on Workbench, seed QOI cache, and verify live

Follow [`COMPUTER-USE.md`](COMPUTER-USE.md) §§2–3:

1. With the Workbench closed, register `<workspace>/Cargo.toml` through `ProjectStore` and register frames through `CanvasStore` — creating an `AppCanvas` with `AppKey::of_view` + `view_slot` placement for a declared-view app, or shared-canvas frames + one `Section` + `arrange_sections()` for a multi-app suite. Size frames with `Preset::App(w, h)` / `Preset::Live(w)` matching `window_options()` (or `Preset::for_target`) and stamp `design_system` and `release_target`.
2. Seed 2-tier `.qoi` and `.thumb.qoi` caches for every frame/view `AppKey` into `~/.cache/btv/workbench/frames/` via `save_cached_qoi_tiers`.
3. Drive the real Workbench offscreen against an isolated copy of data:
   - **Declared-view app:** run `workbench_shot --views` to verify the full plan → per-view build & picture → view selection → scoped edit → cross-view choice → canvas switcher flow.
   - **Shared-canvas app or suite:** run a scripted `OffscreenRunner<DeskAppView>` tour (or `workbench_record`) verifying live build/render, **Tools → Inspect** (`node-bus.sock` peers, topics, timings), **Actions**, section fit under **Canvas**, hot-switch + held QOI preview, and full-canvas overview.
   Inspect every captured PNG with `read_file`.

**Done when:** live Workbench PNGs confirm running views/frames, live `node-bus.sock` peers/topics in `Inspect`, intact held QOI previews on switch, and accurate canvas framing.

### 7. Verify standalone exports and clean up

Follow [`COMPUTER-USE.md`](COMPUTER-USE.md) §4 to run `template::export_sandbox_zip` across representative crates (at least one per cluster) and `template::export_nerves_otp_app` on at least one crate, confirming `mix.exs` and `native/Cargo.toml` exist and the source tree has no `priv/` directory. Run `mix compile` inside the exported OTP app when `mix` is installed.

Delete every temporary harness, raw pixel buffer, and scratch directory you created under `~/scratch/`. Compare `git status` in `/home/offlineartisan/.t3/projects/gedk` against its pre-task state so the user's uncommitted work stays intact and nothing temporary remains.

**Done when:** every ZIP and OTP export passes (`mix compile` green when available), all temporary scratch directories are deleted, and `git status` in `gedk` matches pre-task state.
