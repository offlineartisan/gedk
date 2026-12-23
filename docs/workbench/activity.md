# Activity feedback in GEDK

Choose the feedback from what the user can do next. Preserve their working surface and keyboard focus while a task runs. A quiet refresh can keep its last good result.

| State | Native treatment |
| --- | --- |
| Waiting for a local command | Reserve a small fixed slot beside the label. Use `Ring` or `Sweep` in that slot. Keep cancellation reachable. |
| Waiting for an agent or tool | Use `Dots` or `Rays` beside the step reported by the host. Give the status a name and busy state. Keep elapsed time outside the live region. |
| Waiting for a person | Stop motion. Present the actual question, approval or recovery action. A thread can remain open and interruptible during this wait. |
| First load with known layout | Use decorative skeletons matching the final dimensions. Put the busy state on the containing region. |
| Known total | Use `progress_indicator("export").label("Exporting stems").range(0.0..=8.0).value(6.0)`. Update from completed work. |
| Completed, failed or stopped | Remove the indicator. Show the result, error or recovery action in its place. |

## Use the controls

The [native elements](../../crates/gedk/src/elements/activity.rs) ship in `gedk::prelude::*`. The following function keeps the label and slot in place. In a real view, pass the task's pending flag and the active theme.

```rust
use gedk::prelude::*;

fn sync_status(pending: bool, theme: &Theme) -> Div {
    div().flex().items_center().gap(px(6.))
        .a11y_role(gedk::platform::AccessibilityRole::Container)
        .a11y_name("Library sync")
        .a11y_busy(pending)
        .child(div().w(px(16.)).h(px(16.)).flex_shrink_0()
            .when(pending, |slot| {
                slot.child(ActivityPattern::Ring.decoration(px(16.), theme.accent))
            }))
        .child(if pending { "Syncing" } else { "Synced" })
}
```

For standalone use, `activity_indicator("scan", "Scanning files").pattern(ActivityPattern::Sweep).size(px(18.))` supplies a named indeterminate progress role. The period defaults to 1.2 seconds. Set a duration with `.period(...)` or freeze one sample with `.phase(0.4)`. The window shares the clock across all slots. The built-in controls automatically honor reduced motion. Low-level `ActivityPattern::paint` draws just the requested sample for a custom canvas whose caller owns timing.

For a single line use `skeleton(px(140.), px(12.))`. To align the light across irregular geometry, construct one `Shimmer::new(window, bounds)` inside a canvas and call `.paint(window, part_bounds, radius, ink)` for each part. Use translucent ink over the panel. `Shimmer::default()` keeps cached or inactive previews still.

The default `activity-feedback` [rail](../../crates/gedk-workbench/src/workbench/template.rs) gives interaction, motion, accessibility and visual review instructions to Build, Fix Right Here and the managed workspace instructions. These are prompts. The controls implement the motion preference and frame scheduling. The app still owns task state.

## Rehearse all patterns

From the repository root run

```sh
cargo run --offline -p gedk-workbench --example activity_lab -- target/activity
```

The [lab](../../crates/gedk-workbench/examples/activity_lab.rs) draws one native sheet per configuration with the software renderer, bundled fonts and a controlled clock. All 36 patterns share the same frame. It writes 12 PNGs covering 14, 24 and 40 px, dark and light Workbench themes, and normal and reduced motion. Footer tasks are fixtures. Each run samples a full 3.6-second common cycle and its endpoint. It checks named busy roles, dimensions, nonblank glyphs, movement, stationary reduced frames, frame requests and exact loop closure. Inspect the sheets for legibility and collisions as well.

For a 30 fps preview, add `--frames` after the output directory. This also writes 108 frames of the large dark sheet. Encode them locally with

```sh
ffmpeg -framerate 30 -i target/activity/frame-%03d.png -c:v libx264 -crf 15 -pix_fmt yuv420p target/activity/loop.mp4
```

## Reference map

The truncated links were resolved by owner, prefix and subject. These are original Rust studies of the interaction and motion families. The lab runs offline without fetching any of the reference projects.

| Reference | What to inspect in GEDK |
| --- | --- |
| [affectUI](https://github.com/flohoeller/affectui) | Agent status, input waits, busy versus elapsed time, a coordinated shimmer across a preview |
| [SVG Spinners](https://github.com/n3r4zzurr0/svg-spinners) | Small variable arcs, radiating signals and block patterns on a 24-unit grid |
| [React Loading Skeleton](https://github.com/dvtng/react-loading-skeleton) | Content-sized placeholders, themed ink and a stationary reduced state |
| [loaders.css](https://github.com/ConnorAtherton/loaders.css) | Phase offsets, triangle travel, pulses and scales within fixed layout bounds |
| [ldrs](https://github.com/GriffinJohnston/ldrs) | Helix, merging drops, pendulum, cradle and infinity paths |
| [SpinKit](https://github.com/tobiasahlin/SpinKit) | Chase, wave, folding tiles, projected flip and grid choreography |
| [react-spinners](https://github.com/davidhu2000/react-spinners) | Conditional mounting and adjustable size, color and period |
| [CSS Loaders](https://github.com/lukehaas/css-loaders) | Compact rings, radial fading and repeated marks in one drawing slot |
| [SVG Loaders](https://github.com/SamHerbert/SVG-Loaders) | Expanding strokes, levels, heart and moving dots |
