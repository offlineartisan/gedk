---
name: workbench
description: Build, visually audit, and register gedk apps on the gedk Workbench canvas via offscreen computer-use loops.
disable-model-invocation: true
---

Develop single apps or multi-surface suites on the gedk Workbench using a _tight_, _pixel-verified_ offscreen computer-use loop. Every app compiles strictly `--offline` against the local `gedk` crate, stays _self-contained_ for standalone ZIP and BEAM/Nerves OTP export, and proves its UI by rendering real PNGs and driving the live Workbench offscreen.

## Environment anchors (sources of truth)

The Workbench is the `gedk` binary in `/home/offlineartisan/.t3/projects/gedk` (crate `crates/gedk-workbench`, Rust path `gedk_workbench::workbench::*`). Read these on demand rather than guessing paths or APIs:

- `gedk` crate to pin: `/home/offlineartisan/.t3/projects/gedk/crates/gedk`.
- Widget, theme and scaffold source: `crates/gedk-workbench/src/workbench/template.rs` (`GEDK_API_CHEAT_SHEET`, `create_sandbox_app`, which also writes the canonical `{:packet, 4}` `src/node_bus.rs`).
- Release targets and the five design systems (ids, guides, palettes): `crates/gedk-workbench/src/ui/workbench/chat.rs` (`DESIGNS`, `ReleaseTarget::guidance`), and the user-facing flow in `docs/workbench/README.md`.
- Canvas and project state API: `crates/gedk-workbench/src/workbench/canvas.rs` (`CanvasStore`, `FrameRecord`, `Section`, `SavedView`, `save_cached_qoi_tiers`) and `project.rs` (`ProjectStore`).
- Live offscreen drivers: `crates/gedk-workbench/examples/workbench_shot.rs` (still shots; `--setup` drives the chat setup flow) and `examples/workbench_record.rs` (real-time MP4 plus a socket control channel).
- Live state: `~/.local/share/btv/workbench/{projects.json,canvas.json}` (root overridable with `GEDK_DATA`) and the 2-tier frame cache `~/.cache/btv/workbench/frames/`.

Apps under `~/.local/share/btv/workbench/apps/` that still pin `offline-kit` predate gedk. The Workbench hosts only crates depending on `gedk`, so port them (`offline_kit::` → `gedk::`, repin the manifest) before registering them.

## Disclosed references

- Read [`GEDK.md`](GEDK.md) before writing or polishing any `src/app.rs`. It covers the single-closure `canvas` API, theming with `ThemeFamily::Workbench` and the locked design system, scroll/width shrink-wrap traps, and `--offline` crate rules.
- Read [`COMPUTER-USE.md`](COMPUTER-USE.md) when building the `SoftwareRunner` capture harness, registering frames and sections, seeding QOI caches, running the live `OffscreenRunner<DeskAppView>` tour, or verifying ZIP/OTP exports.
- For native design judgement, read [`gedk-native`](../gedk-native/SKILL.md), and [`gedk-native-taste`](../gedk-native-taste/SKILL.md) for music tools and the hardware lineages behind the five design systems.

## Workflow

### 1. Lock the setup

The Workbench no longer guesses: every new app carries a **release target** and a **design system**, as its chat setup does before **Build app**. Take both from the user's request, or ask with `AskUserQuestion` when it names neither:

- **Release target:** `DesktopApp` (`800×600`, the `Medium` frame), or `AudioPlugin { live_height: false }` (no fixed size constraint — a flat software instrument at plugin scale, as wide as its row of sections with a preset bar and the display on top: hero `36 px`, main `28 px`, trim `22 px` arc knobs, flat `28×18 px` buttons that fill with the accent, slim faders, no `-/+` buttons beside knobs, no web cards or headers), or `AudioPlugin { live_height: true }` (optional `169`-px-high Ableton Live device body with no fake title bar and width fitted cleanly to the left-to-right signal flow).
- **Design system:** one id from `DESIGNS` in `crates/gedk-workbench/sections/chat/src/view.rs` (5 core hardware lineages for `DesktopApp`: `studio-heritage-v1`, `japanese-industrial-v1`, `studio-digital-v1`, `scandinavian-portable-v1`, `west-coast-modular-v1`; all 20 specialized studio systems available for `AudioPlugin`). One system spans the whole suite.

**Done when:** the slug, the release target and the design system id are written down, and every later step uses them.

### 2. Scaffold and warm one shared workspace

Create one Cargo workspace at `~/.local/share/btv/workbench/apps/<slug>/`, sharing a single `Cargo.lock` and `target/` directory, with `[workspace.dependencies] gedk = { path = "/home/offlineartisan/.t3/projects/gedk/crates/gedk" }` and members using `gedk.workspace = true`. Seed the lock from `/home/offlineartisan/.t3/projects/gedk/Cargo.lock` so `--offline` resolves.

Keep every member crate _self-contained_: copy `node_bus.rs` (and any small shared wire-protocol helper module) into each crate's `src/` so standalone ZIP and Nerves OTP exports compile with zero workspace path dependencies. Preserve `pub fn window_options() -> WindowOptions` (sized to the release target) and `pub fn create_app(app: &mut App) -> Entity<app::AppView>` in `src/lib.rs`.

**Done when:** `cargo check --offline --workspace` exits `0` with warmed dependencies.

### 3. Implement surfaces (scale out with parallel builders for suites)

Implement each app in `src/app.rs` using `gedk` + `std` only, quad-only `canvas(...)` charts (matching GPU Workbench and CPU `SoftwareRunner`), `self.poll_bus()` inside `render()`, the locked design system, and original CC0 / BYO sample data.

When building a multi-app suite (4+ apps), shard disjoint crate clusters across parallel implementation subagents (e.g., fast implementation models like Helium via `delegate_task`). Pass each builder the release target, the design system's `DESIGNS` entry, and the exact verified snippets from [`GEDK.md`](GEDK.md), and restrict its edits strictly to its assigned `src/app.rs` files.

**Done when:** every crate passes `cargo check --offline --workspace` with `0` errors and `0` crate warnings.

### 4. Render and visually audit (`audit_v1`)

Build a temporary offscreen `SoftwareRunner` harness in the conversation scratch directory (reusing `CARGO_TARGET_DIR=<workspace>/target` so builds take seconds). It renders every app at each release-target size for two frames with `load_bundled_fonts()`, converts BGRA8 to PNG, and stitches a grid contact sheet. See [`COMPUTER-USE.md`](COMPUTER-USE.md).

Open the contact sheet and per-app PNGs directly with `read_file`. Catalogue every concrete defect: clipped controls, wrapped pills/axis labels, shrink-wrapped blank voids, overlapping graph nodes, low-contrast KPIs, drift from the locked design system, a Live-height body that spills past `169` px, duplicate/ambiguous generated choices, and broken math/formulas.

**Done when:** every app renders non-blank (`audit_v1/*.png`) at every release-target size and every visible defect is listed by crate.

### 5. Polish and re-verify (`audit_v2`)

Fix every catalogued visual, layout, math, and bus-wiring defect. For multi-app suites, dispatch a _two-tier_ polish pass: parallel reviewer/polisher subagents (e.g., Neon via `delegate_task`), one per cluster, instructing each to:

1. Inspect its cluster's `audit_v1/*.png` screenshots via `read_file` first.
2. Audit both pixels and domain logic/math/BEAM RPC targets, editing only `src/app.rs`.
3. Re-check `--offline` (`0` errors, `0` crate warnings), re-render into `audit_v2/*.png`, and visually confirm every fix via `read_file`.

Stitch the updated `audit_v2` contact sheet and inspect it end-to-end.

**Done when:** every app in `audit_v2` passes pixel inspection with zero clipping/overlap and `cargo test --offline --workspace` exits `0`.

### 6. Register on canvas, seed QOI cache, and drive the live Workbench

Follow [`COMPUTER-USE.md`](COMPUTER-USE.md) to:

1. With the Workbench closed, register `<workspace>/Cargo.toml` through `ProjectStore` and place every frame through `CanvasStore`, stamping each `FrameRecord` with the locked `design_system` and `release_target` and naming one canvas `Section` for the suite. Existing frames, sections, saved views and options survive untouched.
2. Seed 2-tier `.qoi` and `.thumb.qoi` caches for every app into `~/.cache/btv/workbench/frames/` via `gedk_workbench::workbench::canvas::save_cached_qoi_tiers`.
3. Run a temporary `OffscreenRunner<DeskAppView>` tour driving the real Workbench: wait for the selected app to build and draw live, open **Tools** → **Inspect** (BEAM Node Bus peers/topics, build and round-trip timings), open **Actions** (sandbox, BEAM and export items), choose the suite's section under **Canvas** (selects and fits its frames), click a second frame to verify hot-switch plus held QOI preview, and capture the full canvas overview. Open the captured PNGs with `read_file`.

**Done when:** live Workbench screenshots show the app running, `Inspect` confirms live `node-bus.sock` peers/topics, the section fits the whole suite, hot-switch succeeds, and every temporary tour file is deleted.

### 7. Verify standalone exports and clean up

Run `template::export_sandbox_zip` across representative crates (at least one per cluster) and `template::export_nerves_otp_app` on at least one crate, confirming `mix.exs` and `native/Cargo.toml` exist and no source `priv/` directory is emitted. When `mix` is installed, run `mix compile` inside an exported OTP app to confirm an end-to-end release build.

Remove temporary harnesses, raw `.rgba`/`.ppm` buffers, and scratch export directories. The gedk repo often carries the user's own uncommitted work, so compare `git status` there with its state before you started.

**Done when:** all ZIP and OTP exports pass, `mix compile` succeeds (if available), and `git status` in the gedk repo shows nothing you added.
