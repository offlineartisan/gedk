---
name: gedk-native
description: Design, implement, port or review a native gedk desktop interface in Rust. Use for gedk Workbench projects, translating web layouts and design systems into native elements, dense professional controls, canvas instruments, keyboard operation, and rendered UX checks.
---

# Build a native gedk interface

Start in the actual project. Read its manifest, view entry point, shared styles, fonts and existing controls. Preserve its direct manipulation and keyboard conventions. Use the repo's Rust API for the full surface. Keep a Workbench root such as `create_app(&mut App) -> Entity<View>` free of platform startup logic. A standalone desktop main can call the same root.

## Decide what earns the space

Write the task in the user's words. For a drummer, “stay in time through one silent bar” tells you where the downbeat, silence setting and transport belong. Sketch the default, one edited state, an error and a recovery. Check the edited state's labels against the data. An edited six-against-four pattern must stop calling itself five against four.

Choose one primary working surface. Reserve supporting space for tools the user reaches for during that task. Fit the hardest real content first. Start with six voices, the longest name, an edited state and the smallest supported window. Reduce empty space and optional detail before shrinking a target. Keep mappings spatially stable as a number changes.

For visual direction and control placement, consult [native taste](../gedk-native-taste/SKILL.md). It pairs a tape machine, a keyboard and a rehearsal score with a repeatable check for spacing and reach. Read the closest implementation from the repository root.

- [Pulse](../../../musicians/pulse/src/ui.rs) pairs direct pad editing with one radial time reference. A voice keeps its color across both views.
- [Takebook](../../../musicians/takes/src/layout.rs) aligns the ruler, selection, source takes and comp to a common bar grid. The selected take and the committed choice are different states.
- [Foldback](../../../musicians/soundcheck/src/lib.rs) separates fixed transport and scene areas from a flexible bank. Try recalling a scene immediately after moving a fader.

## Translate the intent

| Familiar web pattern | Native implementation |
| --- | --- |
| Root stack and flexible work area | Import `gedk::prelude::*`. Use `div().size_full().flex().flex_col()`, `.flex_shrink_0()` for fixed tools and `.flex_1().min_w(px(0.)).min_h(px(0.))` for the content. Apply clipping only at intentional viewports. |
| Design tokens and type hierarchy | Define named roles next to the view, e.g. `const INK: u32`, then `.text_color(rgb(INK))`. Load the project's fonts in the root. With bundled fonts, call `app.load_bundled_fonts()` and use Inter for labels and JetBrains Mono for counters. Give digits fixed room. |
| Auto-fit tracks and gutters | Use [Tracks](../../../musicians/rails/src/tracks.rs) from the local gedk-native crate. `Tracks::fit(x, width, count, 3., 105.)` returns None when a strip cannot fit. Move the secondary panel or change rows there. `span(i)` returns the actual origin and extent, `hit(x)` excludes gaps. |
| Range input | Use a [bounded axis](../../../musicians/rails/src/axis.rs) to map values and coordinates both ways. For a vertical fader use `Axis::new([6., -36.], [20., height - 20.])`. Paint at `position(db)`, then call `value(pointer_y - origin_y)` on drag. Expose the same range with `.a11y_numeric()` and increment, decrement and set-value handlers. |
| Media query | Read `window.viewport_size()` in logical pixels. Calculate breakpoints from label, gutter and control minima. Check both sides of every breakpoint. |
| SVG plot or layered background | Use `canvas(move \|bounds, window, app\| { … })`. Add the supplied origin to plot coordinates. Cache sample peaks outside paint. Provide semantic controls and values for data encoded in the plot. |
| Hover, focus, press, disabled | For ordinary actions use gedk’s [button](../../../crates/gedk/src/elements/controls.rs) with a stable ID. Give custom controls IDs, roles and accessible names. Preserve a visible focus treatment and drive pointer, key and assistive actions through the same state change. Publish disabled state and suppress its action. |
| Single-line overflow | Reserve room for the most important words. For optional detail use `TextElement::truncate()` within a constrained parent. It clips text. Keep the complete name available to assistive technology. |

Declare the rails dependency as `gedk-native = { path = "../rails" }` in a sibling of the musician examples. Adjust the path to the actual crate. The shared [Spec](../../../musicians/rails/src/lib.rs) injects test content, dimensions, motion preference and an optional clock. Preserve production defaults when injecting a scenario.

## Make edits trustworthy

Use the same domain data for sound, export, readouts and paint. Update the model on input and call `cx.notify()`. Treat pending, saved and failed writes as different states. Provide undo for destructive edits. Keep I/O and synthesis out of the paint callback. Provide an honest fallback if a device cannot start. Keep an individual sample, recording or mix private unless explicitly authorized to share it.

## Verify before handing back

1. Use `gedk::testing::TestApp::open_window` to click, drag, press keys and check the exact domain effect. Test inverse actions and interruption. See [Takebook tests](../../../musicians/takes/src/lib.rs).
2. Render representative frames with [SoftwareRunner](../../../musicians/rehearsal/src/lib.rs). Match actionable role and name together. A nested StaticText can legitimately share its button's name. Recalculate coordinates after a layout change.
3. Check 1024 × 576 and 1680 × 945 for these instruments and the target project's own limits. Include a nonstandard aspect ratio for resizable views. Flag sides below 24 logical pixels as a desktop review threshold. Look at the actual letters and edges in full-size captures. Bounds checks alone miss cropped labels.
4. Change one variable at a time to reproduce a defect, fix it and rerun the same cases. Cross content with width rather than pairing one preset with one width. Distinguish automated cases, visual samples, hardware tests and user feedback in the report.

Run `musicians/lab pilot` for the repository examples. For a new product wire its view into the [driver](../../../musicians/rehearsal/src/main.rs) and replace the action list with its critical path. Use the companion motion skill for transitions and stageshow for capture.
