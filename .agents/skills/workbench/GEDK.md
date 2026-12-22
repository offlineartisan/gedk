# `gedk` gotchas & verified patterns

Consult this reference when writing or reviewing `src/app.rs` for Workbench apps. For the full widget list, read `GEDK_API_CHEAT_SHEET` in `/home/offlineartisan/.t3/projects/gedk/crates/gedk-workbench/src/workbench/template.rs`. Import everything with `use gedk::prelude::*;`.

## Verified signatures that diverge from guesswork

- **`canvas(...)` takes ONE closure**, not two, and renders quad-only primitives so GPU Workbench and CPU `SoftwareRunner` match pixel-for-pixel:
  ```rust
  canvas(move |bounds, win, _| {
      win.paint_quad(fill(
          Bounds::new(point(px(x), px(y)), size(px(w), px(h))),
          rgb(color),
      ));
  })
  .w_full()
  .h(px(140.0))
  ```
- **`text_input` / `text_area`** share `TextInputState`:
  - Single-line: `TextInputState::new(icx).placeholder("...").on_submit(move |text, _, app| { ... })`
  - Multi-line: `TextInputState::new_multiline(icx).placeholder("...")`
  - Read via `entity.read(cx).text()`, mutate via `entity.update(cx, |s, _| s.set_text(...))` or `.clear()`.
  - Always set explicit `.bg(...)`, `.text_color(...)`, `.border_1()`, `.border_color(...)` on custom palettes, and wrap flex inputs in `.flex_1().min_w(px(0.0))` so long placeholders never clip past the parent border.
- **Sliders:** set an explicit `.width(px(..))` and display the live formatted value in the label or adjacent text so the user can read the setting at a glance.
- **Buttons:** always supply a non-empty label string (`button("id", "Label")`); keep compact labels on dense toolbars so rows never clip off the right edge.
- **Accessible names:** give custom controls accessible names. **Fix right here…** selects the control under the pointer by role, name, bounds and ancestors, so a named control is one the user can target.

## Theme and design system

- **Base theme:** `create_app` calls `app.set_theme_family(ThemeFamily::Workbench)` and `let _ = app.load_bundled_fonts();` before `app.new_entity(...)`. Built-in controls then draw graphite or paper surfaces with mint accents, distinct from the Workbench's own chrome.
- **Read the theme while rendering:** `let theme = window.theme(cx.app());` follows OS appearance and high-contrast preferences. An explicit `app.set_theme(...)` overrides the family entirely, so reserve it for a deliberate fixed palette.
- **Locked design system:** the `DESIGNS` entry's `guide` sentence and three-colour palette (`chat.rs`) set the panel's visual language: faceplate, display, legend and accent choices. Carry its palette into custom `canvas` drawing and panel surfaces, and keep native `gedk` controls, accessible roles and keyboard focus.

## Fonts, weights and glyphs

- **Bold needs an explicit family.** The text resolver only swaps in the bold face (`wght` 700) when the element's font family is set, so set `.font_family("Inter")` on the root `div`. Without it every weight renders regular. Only two weights exist: `>= 600` (`SEMIBOLD`, `BOLD`) draws bold; `MEDIUM` and below draw regular.
- **No icon glyphs.** Bundled Inter covers only a few symbols (✓ × → ← ↑ ↓ ● ○ ★ ☆ ▶ ◀ ▲ ▼ ■ □ • · …); ⚙ ✎ ⌕ ☰ ⚑ ⏱ and similar render as tofu. Draw icons with rounded `quad(...)` calls in a `canvas` instead (see `~/.local/share/btv/workbench/apps/ed-district/*/src/ui.rs` `icon()`).
- **Clip long single-line text** with `TextElement::new(s).truncate()` inside a `.min_w(px(0.0)).overflow_hidden()` div; a plain `.whitespace_nowrap()` string spills over its neighbours.

## Layout invariants

- **Window size follows the release target:** desktop `800×600`; audio plugin (`AudioPlugin { live_height: false }`) has no fixed size constraint — a flat software instrument at plugin scale, as wide as its row of sections (preset bar, display across the top, hero `36 px`, main `28 px`, trim `22 px` arc knobs with name and value under each, flat `28×18 px` buttons that fill with the accent, slim faders, `6 px` section gaps); optional Live height (`AudioPlugin { live_height: true }`) is `169` px high with no drawn title bar and width fitted cleanly to the signal flow. Every invariant below holds at the size the app ships.
- **Minimal text, no corner banners:** keep panel text minimal — short `9` px printed legends, tabular numeric readouts, and compact symbols only. Never put big title/brand labels in corners or across the top/bottom; the host title bar already names the plugin.
- **Root container:** `div().size_full().flex().flex_col().bg(..).text_color(..).overflow_hidden()`, colours from `window.theme(cx.app())` or the design system.
- **Scrollable body (shrink-wrap trap):** give every scroll container and its inner column `.flex().flex_col().w_full().flex_1().min_h(px(0.0)).overflow_y_scroll()`. Omitting `.w_full()` or `.flex().flex_col()` causes Taffy to shrink-wrap content to 55–75% of the window width, leaving a dark void on the right.
- **Right/main panes in split layouts:** give every `.flex_1()` sibling `.flex().flex_col().min_w(px(0.0))` and `.w_full()` on its child card so it stretches flush to the right margin.
- **No-wrap labels:** apply `.whitespace_nowrap()` on KPI numbers, badges, pills, and chart axis labels (prevents `-352 W`, `Cycle 1`, or `Row 4` from splitting across two lines).
- **Aligned chart labels:** match canvas horizontal insets with `.px(px(inset))` + equal `.flex_1()` centered slots rather than `.justify_around()`, which drifts off bar centers.
- **Dense grids & checkboxes:** set explicit `.text_size(px(10.5..=11.5))` on `checkbox(...)` lists and use a uniform 2×2 `.flex_1().min_w(px(0.0))` grid for multi-word quiz options instead of `flex_wrap()`.

## Math, Rust & BEAM traps

- **IEEE-754 `-0%` from empty `.sum()`:** in Rust, `iter.sum::<f32>()` initializes to `-0.0`, which formats as `-0%`. Accumulate with `.fold(0.0_f32, |acc, v| acc + v)` and normalize `if v.abs() < 1e-6 { 0.0 } else { v }`.
- **Procedural option uniqueness:** every procedurally generated multiple-choice question must deduplicate choices (guarding edge cases where distinct formulas collide, e.g., `m=2, a=2` giving `m + a == m * a`).
- **BEAM Node Bus hygiene:** connect with `NodeBusClient::connect_from_env(pkg)` (reads `BTV_NODE_BUS_SOCK` and `BTV_NODE_NAME`), poll `self.poll_bus()` at the start of `render()`, reply to every handled `BusEvent::RpcCall`, and verify every `rpc_call("target@workbench", ...)` matches an actual handler on that peer.
- **Crate isolation:** keep member `Cargo.toml` dependencies strictly `gedk.workspace = true` (zero external crates), so `--offline` builds, standalone ZIPs, and Nerves OTP exports all succeed with zero network access.
