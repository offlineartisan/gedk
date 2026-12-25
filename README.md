<img src="assets/icon.svg" width="64" height="64" alt="">

# gedk — Garden of Eden Development Kit

Pure-Rust native UI toolkit, MIT-licensed GPU and CPU rendering engine, standalone Workbench desktop studio, and functional DSP/MIDI and audio plugin stack.

[Design systems gallery](musicians/panels/README.md) · [New product setup wireframe](docs/workbench/new-product.html)

## Architecture

1. **UI Toolkit**
   - `crates/gedk-platform` — pure-Rust MIT platform abstraction, windowing, text engine, accessibility, `Scene` IR, and unified renderer traits (`ImageStore`, `SceneRenderer`, `WindowRenderer`)
   - `crates/gedk-renderer` — unified rendering engine (OpenGL 3.3 Core / GLES 3.0 pull renderer, Apple Metal pull renderer, immediate-mode GL, offscreen FBO/DMA-BUF renderer, and CPU software rasterizer; supports prebuilt staticlib linking via `GEDK_RENDERER_LIB_DIR`)
   - `crates/gedk-platform-dylib` — dynamic platform/renderer library for in-process hot reload (excluded from root workspace build)
   - `crates/gedk` — pure-Rust MIT UI framework, layout, controls, accessibility (AccessKit), and pluggable `SceneRunner` / `run_with_renderer` (compiles with zero `gedk-renderer` dependency when `default-features = false`)
2. **Standalone Workbench GUI**
   - `crates/gedk-workbench` — standalone native Workbench desktop studio (binary: `gedk`)
   - `crates/gedk-workbench-hot` — hot-reloadable Workbench UI library
   - `crates/gedk-workbench/sections` — the six independently reloadable Workbench UI sections
3. **Functional DSP/MIDI & Plugin Stack**
   - `crates/gedk-fx-spec` — language spec, DSP traits, port metadata, and catalogs
   - `crates/gedk-fx-compiler` — `.gedk` functional DSP/MIDI compiler (native Rust DSP, interpreter, REAPER JSFX)
   - `crates/gedk-ysfx-host` — `ysfx` JSFX host wrapper (`vendor/ysfx`)
   - `crates/gedk-fx-conformance` — specification conformance test suite
   - `crates/gedk-fx-ui` — audio widget and 2D viewport layer built on `gedk` (Rust `<entry>.panel.rs` device panels)
   - `crates/gedk-fx-audio` — audio I/O runtime
   - `crates/gedk-fx-plugin-runtime` — plugin runtime host integration (CLAP, LV2, Standalone, dynamic ABI, Rust `gedk` panel editors)
   - `crates/gedk-fx-plugin` — plugin target generator and builder
   - `crates/gedk-fx-host` — headless plugin host and measurement utilities
   - `crates/gedk-fx-cli` — CLI for checking, compiling, building, and measuring `.gedk` effects and devices (binary: `gedk-fx`)

## Build & Run

Run the standalone Workbench GUI:

```bash
cargo run --bin gedk
```

Install a desktop launcher so the newest local build opens from the app menu:

```bash
scripts/install-desktop.sh
```

Run the DSP/plugin CLI:

```bash
cargo run --bin gedk-fx
```

Build the entire workspace in release mode:

```bash
cargo build --release --workspace
```

## Designing in Workbench

Start in **Chat** on the left. Choose **Desktop app** or **Audio plugin** as the release target. Desktop apps pick a Linux, macOS or Windows window style and one of 10 flat desktop design systems. Audio plugins have no fixed size constraint — shrink tightly around their controls at dense plugin scale — and offer an optional **Live height** (169 px) checkbox.

Select **Choose design** to compare 20 audio plugin design systems or five desktop systems on Spool, Voicing and Calltime. On the canvas, click a preview to center it, drag to pan or use **Ctrl + scroll** to zoom. **Show all designs** returns to the full gallery.

The [Audio Instruments suite](musicians/panels/playable/README.md) adds 45 playable examples. With the suite installed, choose a matching design and use **Open Spool**, **Open Voicing** or **Open Calltime** in the gallery.

Select **Write brief** to describe your app. Select **Review** or press **Ctrl+Enter** to check your choices. You can go back without losing your draft. Only **Build app** sends the brief, design system and target to T3 Code. The new app saves both choices for follow-up edits. [Try the setup wireframe](docs/workbench/new-product.html).

Each new app opens on a canvas of its own. The agent decides how many views the app needs, and the canvas shows the plan before the views are built. Select a view to change only that view: the chat says **Editing** and its name above the message box. Click the empty canvas to edit the whole app again. [How views work](docs/workbench/README.md#5-work-on-the-app-one-view-at-a-time).

Toggle **Tools** on the right to see Problems, Log and Inspect. It starts closed. **F8** opens Problems. Toggle **Chat** to free more canvas space, or press **N** on the canvas to focus it. Narrow windows show one panel at a time.

Use **Import folder** to add your own project, or drop a folder onto the canvas. The design gallery uses static studies. Choosing a style leaves your project list and brief unchanged.

Drag across empty canvas to select frames. Hold **Shift**, **Ctrl** or **Cmd** to add to the selection, or click a frame with the same modifier to toggle it. Drag a title bar to move the selection. Use the floating toolbar or right-click a selected frame to align, distribute or tidy frames into a grid. **Escape** cancels a drag. **Ctrl/Cmd+Z** undoes a layout change and **Ctrl/Cmd+Shift+Z** redoes it.

Open **Canvas** in the lower right to name a section from selected frames, save the current view or toggle snapping and guides. Choosing a section selects and fits its frames. A saved view restores the camera and leaves the selection alone. Click **Map** to navigate the minimap or **?** for canvas shortcuts. Click inside the active app to give it keyboard input.

New sandboxes use `ThemeFamily::Workbench` with compact controls, graphite or light surfaces, and mint accents that distinguish the app from the studio. Use `window.theme(cx.app())` when rendering to follow appearance and high-contrast preferences. An explicit `app.set_theme(...)` still takes precedence.

Right-click inside a sandbox and choose **Fix right here…** to work on the control under the pointer. **Alt + right-click** opens the dialog directly. **Shift + right-click** sends the click to the running app. Right-click the frame title for frame actions.

Live panels can identify the control by its accessibility role, name, bounds and ancestors. Give custom controls accessible names to make them easier to select. Held frames and older panels use the pointer coordinates and a screenshot when available. Each sandbox keeps its own conversation and draft.

Use **Expand** to see the selection beside the conversation. The design, behavior, accessibility and explanation starters add editable text to your draft. Nothing is sent until you submit the draft.

## Reload part of Workbench

On Linux and macOS, run `cargo run --bin gedk` from a source checkout. Workbench runs six UI sections as local supervised workers on demand and keeps the native fallback controls available during the first build:

- **Top strip** ([strip worker](crates/gedk-workbench/sections/strip/src/view.rs)) — Chat/Tools toggles, Actions/Apps/Preset/Scale/Import/Zoom triggers, status line and CPU/GPU/RAM/FPS metrics.
- **Run controls** ([run worker](crates/gedk-workbench/sections/run/src/lib.rs)) — Pause/Resume, Step, Rebuild and Ask agent (mounted when an app is selected). Left-clicking **Ask agent** still targets the canvas app.
- **Chat** ([chat worker](crates/gedk-workbench/sections/chat/src/view.rs)) — New app wizard (Target, Design, Brief, Review) and live App chat transcript and composer.
- **Tools** ([tools worker](crates/gedk-workbench/sections/tools/src/view.rs)) — Problems, Log and Inspect.
- **Canvas HUD** ([canvas worker](crates/gedk-workbench/sections/canvas/src/view.rs)) — Canvas dock, Options/Places panel, Shortcuts help and interactive Minimap.
- **Selection toolbar** ([selection worker](crates/gedk-workbench/sections/selection/src/view.rs)) — Floating Align, Distribute, Tidy, Fit and Remove bar (mounted when two or more frames are selected).

Right-click any section to open Fix Right Here against its own source. Try pausing an app and editing a Tools label, or typing a Chat brief and editing a Chat label. On save, Workbench tests a replacement worker against the current state before swapping it in. The app stays paused, drafts and scroll offsets survive reload, and every other section keeps its worker. A compile error leaves the last good build on screen. Shared worker code can rebuild all sections. Changes to the [message format](crates/gedk-workbench/sections/protocol.rs) also need a compatible host build.

The permanent native shell owns the window, layout, dropdown menus and popovers, infinite canvas gestures, canvas state and agent conversations. It sends display snapshots and receives scoped commands over a private instance of the BEAM/Nerves Node Bus. No Elixir runtime is required. The canvas project bus stays separate. Each worker has the local user's permissions and costs a process and frame buffers. Workers draw with the CPU rasterizer, so none of them opens a GPU context. A section hidden for 30 seconds has its worker stopped. Its native controls stand in while the worker restarts when the section reappears. Only run trusted code.

The host mirrors each worker's accessibility tree inside its region. Screen readers get each control's role, name, value, state and focus, and their Click presses the worker's control. Tooltips stay inside the workers. Use `GEDK_WORKBENCH_SECTIONS=0 cargo run --bin gedk` for the full native control tree and tooltips. Workbench also falls back to native controls when worker sources are unavailable, a worker cannot start or a section snapshot exceeds the bus packet limit.

Run the integration test with temporary copies of all six sections and disposable canvas apps. It exercises live workers, opens Fix Right Here and simulates source edits without contacting an agent.

```bash
cargo build -p gedk-workbench --bin gedk
cargo test -p gedk-workbench --lib workbench_reloads_only_the_edited_section -- --ignored
```

## Try independent UI sections

Run the [section shell prototype](crates/gedk-workbench/examples/section_shell/main.rs) on Linux or macOS from a GEDK checkout.

```bash
cargo run -p gedk-workbench --example section_shell
```

Choose **Opening** on the left, then **Take live** on the right. Cue **Encore**. Right-click **Take live** to open Fix Right Here for the desk. Try changing the heading from “Stage” to “Preview”. You can also edit the desk’s `src/app.rs` directly. The footer shows which build is running in each section. Only the desk should change builds. The list keeps showing **Opening** live and the rebuilt desk picks up **Encore**.

The example creates two editable projects once under `$GEDK_DATA/workbench/section-shell` (by default `~/.local/share/btv/workbench/section-shell`). It prints their paths and the Unix socket at launch. Each project has its own worker, watcher, staged libraries and Fix Right Here conversation. The native host owns window layout, input routing, the fix dialog and the Node Bus. The workers exchange UTF-8 scene names on two retained topics, `scene/selected` and `scene/live`. Retained values last until the host exits. Shared GEDK dependency edits can rebuild both projects.

Run either check in disposable projects. Both drive real workers, inspect the right-click target, break compilation, crash a replacement after it connects and then verify recovery. Neither submits an agent request. The second also runs an Elixir peer that reads the live scene and cues the next one.

```bash
cargo run -p gedk-workbench --example section_shell -- --check
cargo run -p gedk-workbench --example section_shell -- --check-beam
```

This example leaves the normal Workbench layout intact. Each section costs a process and frame buffers. The host polls workers and draws their RGBA images. It wires each pane with [`section_pane`](crates/gedk-workbench/src/ui/workbench/section_pane.rs), the module Workbench uses for its own sections. That module forwards pointer, scroll, key and typed-text input and mirrors the worker's accessibility tree into the pane. Input method composition, drag and drop across sections and durable state are outside this prototype. Workers run with the user's OS permissions. Use trusted project code.

## Tests

```bash
cargo test --workspace
```

## License

`gedk` — including `gedk-platform`, `gedk-renderer`, `gedk`, `gedk-workbench`, and `gedk-fx-*` — is licensed under the [MIT License](LICENSE), except where vendored third-party components (`vendor/ysfx`), bundled fonts, or historical attributions specify their own licenses. See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) and [IMPORTS.md](IMPORTS.md) for full details.
