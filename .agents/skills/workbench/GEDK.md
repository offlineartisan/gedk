# `gedk` gotchas & verified patterns

Consult this reference before writing or auditing `src/views/*.rs`, `src/app.rs`, or `src/lib.rs` for Workbench apps. For the full widget inventory, view-rail snippet, and activity/wavetable docs, read the authoritative sources in `crates/gedk-workbench/src/workbench/template.rs` (`GEDK_API_CHEAT_SHEET`, `VIEW_RAIL`, `ACTIVITY_RAIL`) and `docs/workbench/{activity,wavetable}.md`. Import everything with `use gedk::prelude::*;`.

## Multi-view (`HostView`), auto-sizing & hot-reload state

- **Declared views (`[[package.metadata.workbench.views]]`):** keep `[lib] crate-type = ["rlib"]` and omit any `gedk_module` export; the Workbench generates one `Tier::View` adapter per view (`crates/gedk-workbench/src/workbench/adapter.rs`). Implement `gedk::host::HostView` + `Render` in `src/views/<id>.rs`, emit `Open(&'static str)` (`impl EventEmitter<Open> for View {}`) to request another view, and keep shared state/sample data in `src/model.rs`.
- **Standalone & OTP export parity:** keep `src/app.rs` (`AppView` holding every view entity and routing `Open`), `pub fn create_app(app: &mut App) -> Entity<app::AppView>` in `src/lib.rs`, and `src/main.rs` on declared-view crates so standalone execution, ZIP export, and `export_nerves_otp_app` (`has_sandbox_entry`) all work from the same crate.
- **Automatic frame sizing:** defining `pub fn window_options() -> WindowOptions` in `src/lib.rs` causes the generated Sandbox/View adapter to export `gedk_window_size_v1()`. Frames registered with `Preset::App(w, h)` or `Preset::Live(w)` adopt those exact logical dimensions automatically (and resize sibling views in the same `AppPlan`), whereas fixed presets such as `Preset::Medium` stay locked to their preset dimensions.
- **Opt-in hot-reload state carry for Sandboxes:** add `pub mod workbench_state;` in `src/lib.rs` exposing a nonzero `pub const SCHEMA: u64`, `pub fn save(view: &AppView) -> Vec<f64>`, and `pub fn restore(view: &mut AppView, data: &[f64]) -> bool`. The Sandbox adapter wires `HostView::save_with_app` / `restore_with_app` automatically. Declared `Tier::View` panels inherit `HostView` state carry directly.

## Verified APIs that diverge from guesswork

- **`canvas(...)` vs `canvas_with_prepaint(...)`:** `canvas` takes ONE closure `|bounds, win, app|`; use `canvas_with_prepaint(|bounds, win, app| data, |bounds, data, win, app| ...)` when paint needs prepaint state or resolved hit geometry. Both GPU Workbench and CPU `SoftwareRunner` rasterize quads (`win.paint_quad`, `win.paint_disjoint_solid_quads`), vector paths (`PathBuilder::fill()` / `PathBuilder::stroke(px(..))` via `win.paint_path_builder(&mut pb, color)`), and OKLab gradients.
- **OKLab gradients need `.bg_fill(...)`:** `.bg(...)` takes solid `Rgba`, and `linear_gradient(...)` defaults to `ColorSpace::Srgb`. Pass OKLab gradients explicitly through `.bg_fill(...)`:
  ```rust
  .bg_fill(Background::LinearGradient {
      angle: 135.0,
      color_space: ColorSpace::Oklab,
      stops: [
          linear_color_stop(rgb(c0), 0.0),
          linear_color_stop(rgb(c1), 1.0),
      ],
  })
  ```
- **`text_input` / `text_area` (`TextInputState`):** create via `TextInputState::new(icx).placeholder("..").on_submit(|text, win, app| ..)` or `TextInputState::new_multiline(icx)`. Read via `entity.read(cx).text()`, mutate via `.set_text(..)`, `.clear()`, `.set_placeholder(..)`, or `.set_a11y_label(..)`. Style `.bg(..)`, `.text_color(..)`, `.border_1()`, `.border_color(..)` explicitly on custom palettes, and wrap flex inputs in `.flex_1().min_w(px(0.0))` so long placeholders stay inside borders.
- **Native activity feedback (`docs/workbench/activity.md`):** map every wait to real state with `activity_indicator("id", "Label").pattern(ActivityPattern::Ring|Sweep|Dots|Rays|...).size(px(16.))` (named indeterminate progress role), `ActivityPattern::Dots.decoration(px(16.), theme.accent)` in a fixed-size slot beside an existing named busy container (`.a11y_busy(pending)`), `progress_indicator("id").label("..").range(0.0..=total).value(done)` for measured totals, and `skeleton(w, h)` or shared `Shimmer::new(window, bounds)` (`Shimmer::default()` for still/held previews). Built-ins honor `window.prefers_reduced_motion()` and share the window clock; render user-wait and terminal states still, and rely on the shared window clock rather than timers inside paint.
- **Native 3D wavetable & impulse-response pickers (`docs/workbench/wavetable.md`):** use `wavetable("id", &self.tables, idx)` (`Rc<[Wavetable]>`) and `impulse_response("id", &self.spaces, idx)` (`Rc<[ImpulseResponse]>`) sized at least `150×96` px. Apply `.look(WavetableStyle::for_design(design_id).unwrap())` — all 30 Workbench design systems have verified looks (omit `.look(..)` to follow `window.theme`). Start with `Wavetable::factory()` for zero-asset computed tables, pass `.live(Some(p))` while sounding, `.still()` for static renders, and `.on_gesture(..)` for host automation; decode `.wav`/`.aiff`/`.wt` on a background thread.
- **Sliders, buttons, uniform lists & accessible names:** give sliders an explicit `.width(px(..))` plus a formatted value readout; pass compact non-empty button labels (`button("id", "Label")`); style custom-surface `uniform_list` scrollbars with `.scrollbar_colors(track, thumb)`; give every custom control an accessible role and name so **Fix right here…** and `TestApp::open_window` target it unambiguously.

## Theme, design system & OKLCH colour

- **Base theme:** `create_app` calls `app.set_theme_family(ThemeFamily::Workbench)` and `let _ = app.load_bundled_fonts();` before creating the root entity. Read `let theme = window.theme(cx.app());` during `render()` to follow OS appearance and high-contrast preferences; reserve `app.set_theme(...)` for deliberate fixed palettes.
- **Locked design system (`DESIGNS` in `sections/chat/src/view.rs`, rules in `chat.rs`):**
  - **10 Desktop systems (`DESIGNS[20..]`):** flat fills, OKLCH-derived neutrals stepping lightness at the palette hue, category colours sharing one OKLCH lightness and chroma, OKLab tint mixing and `ColorSpace::Oklab` gradients, and the chosen `DesktopPlatform` window chrome from `ReleaseTarget::guidance` (`chat.rs`). Keep third-party logos, wordmarks, and product names out of the UI.
  - **20 Audio plugin systems (`DESIGNS[..20]`):** 16 flat software instruments by default; 4 restrained hardware systems (`studio-heritage-v1`, `west-coast-modular-v1`, `broadcast-desk-v1`, `mastering-rack-v1`). Keep panel text minimal — terse silkscreen legends, tabular numeric readouts, and compact symbols (the host title bar names the app). See [`gedk-native-taste`](../gedk-native-taste/SKILL.md) for plugin and `169` px Live-height sizing.

## Fonts, weights & glyphs

- **Bold requires an explicit font family:** `resolve_font_with_weight` swaps in the bold face (`>= 600`: `SEMIBOLD`, `BOLD`) only when a font family is set on the element or an ancestor. Put `.font_family("Inter")` on the root `div` (and `"JetBrains Mono"` for tabular readouts); `MEDIUM` and below draw regular.
- **Glyph coverage:** bundled Inter includes standard text plus `✓ × → ← ↑ ↓ ● ○ ★ ☆ ▶ ◀ ▲ ▼ ■ □ • · …`. Draw all other icons with `PathBuilder` or rounded `quad(...)` calls in a `canvas` (other Unicode pictographs render as missing-glyph boxes).
- **Single-line clipping:** clip long labels with `TextElement::new(s).truncate()` inside a `.min_w(px(0.0)).overflow_hidden()` container so text ellipsizes cleanly within its cell.

## Layout invariants

- **Root container:** `div().size_full().flex().flex_col().bg(..).text_color(..).overflow_hidden()`, sized to the release target's `window_options()` and verified across desktop resize or `169` px Live height.
- **Scrollable body (Taffy shrink-wrap trap):** give every scroll container and its inner column `.flex().flex_col().w_full().flex_1().min_h(px(0.0)).overflow_y_scroll()`. Omitting `.w_full()` or `.flex().flex_col()` shrinks content to 55–75% width, leaving a blank right margin.
- **Split-pane main column:** give every `.flex_1()` sibling `.flex().flex_col().min_w(px(0.0))` and `.w_full()` on its child cards so panels stretch flush to the right edge.
- **No-wrap & aligned labels:** apply `.whitespace_nowrap()` on KPI numbers, badges, pills, and axis ticks. Align chart axis labels with matching `.px(px(inset))` plus equal `.flex_1()` centered slots (`.justify_around()` drifts off bar centers).
- **Dense grids & checkboxes:** size `checkbox(...)` lists at `10.5..=11.5` px and arrange multi-word choice buttons in uniform `.flex_1().min_w(px(0.0))` rows for consistent alignment.

## Math, Rust & BEAM traps

- **IEEE-754 `-0%` from empty `.sum()`:** `iter.sum::<f32>()` initializes to `-0.0`, formatting as `-0%`. Fold from `0.0_f32` and normalize `if v.abs() < 1e-6 { 0.0 } else { v }`.
- **Procedural choice uniqueness:** deduplicate generated multiple-choice answers so distinct formulas that collide numerically (e.g. `2 + 2 == 2 * 2`) produce unique options.
- **BEAM Node Bus hygiene:** connect with `NodeBusClient::connect_from_env(pkg)` (`BTV_NODE_BUS_SOCK`, `BTV_NODE_NAME`), call `self.poll_bus()` at the start of `render()`, reply to every handled `BusEvent::RpcCall`, and verify every `rpc_call("target@workbench", ...)` matches a handler on that peer. Publish a target package name onto `"workbench/navigate"` (`retain = false`) to switch suite frames via BEAM.
- **Offline crate isolation:** depend strictly on `gedk.workspace = true` (plus `std`) in member `Cargo.toml`s so `--offline` builds, standalone ZIPs, and BEAM/Nerves OTP exports build cleanly `--offline`.
