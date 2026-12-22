# gedk-platform

Pure-Rust platform layer for [`gedk`](https://github.com/offlineartisan/gedk): native windows
and popups (Wayland, X11, Windows, macOS, FreeBSD, Android, iOS, and headless), input and IME,
clipboard and drag-and-drop, complex text shaping (`harfrust`, `skrifa`, `icu_segmenter`,
`unicode-bidi`, `zeno`, and an in-house analytic edge rasterizer), screen-reader accessibility
trees (AT-SPI, UI Automation, NSAccessibility via AccessKit 0.25), the [`Scene`] IR, and unified
renderer traits (`render::{ImageStore, SceneRenderer, WindowRenderer}`).

Concrete rendering engines (OpenGL/GLES pull, Metal pull, offscreen FBO, and CPU software) live
in the separate `gedk-renderer` crate, or you can plug in any custom renderer implementing
`gedk_platform::render`.

Most applications should depend on [`gedk`](https://github.com/offlineartisan/gedk), which
re-exports this crate as `gedk::platform`. Use `gedk-platform` directly when you want
native windowing, shaping, accessibility, and 2D rendering without the retained UI layer.

## Architecture

Every backend is implemented in pure Rust with zero C, C++, or Objective-C compilation:

- **Linux Wayland:** `wayland-client` + `wayland-protocols` (pure-Rust wire client, no
  `libwayland-client` or `libdecor`), `wl_subsurface` + `wl_shm` client-side decorations,
  `text-input-v3` IME, `kbvm` XKB/Compose (`crate::xkb`), `zbus` desktop portals (no `libdbus-1`),
  and `crate::gl_linux` (EGL/OpenGL 3.3 Core with DMA-BUF or `wl_shm` presentation).
- **Linux X11:** `x11rb` (`RustConnection` only, no `libX11`/`libxcb`), `xim` + `kbvm` Compose
  fallback, `xcursor`, DRI3/Present or MIT-SHM presentation, and hosted X11 XID embedding.
- **Windows:** `windows-sys` / `windows` Win32, WGL 3.3 Core, IMM32, DirectWrite font discovery,
  hosted `HWND` child embedding, standalone offscreen WGL rendering, and `accesskit_windows` UI
  Automation.
- **macOS:** `objc2` / `objc2-app-kit` (with `exception` disabled so zero C/ObjC shims compile),
  `NSOpenGLContext` with a 3.2 Core profile request, `NSTextInputClient` IME, CoreText font discovery, hosted `NSView`
  embedding, and `accesskit_macos` `NSAccessibility`.
- **Text:** `harfrust` + `skrifa` + `icu_segmenter` + `unicode-bidi` + `zeno` + in-house analytic
  edge sweep (`src/text/analytic.rs`), plus pure-Rust OS font discovery (`fontconfig-parser` on
  Linux, DirectWrite on Windows, CoreText on macOS).
- **Accessibility:** `accesskit` 0.25 (`accesskit_unix`, `accesskit_windows`, `accesskit_macos`),
  optional via the default `accessibility` Cargo feature.

## Build prerequisites

Rust 1.95+ (edition 2024), a target linker and the platform SDK where required. No C/C++ compilation, CMake, `pkg-config`, vcpkg, or Homebrew native text
or windowing development packages are required. On Linux, the toolkit explicitly loads `libEGL.so.1` and `libGL.so.1`. See the
[building guide](https://github.com/offlineartisan/gedk/blob/master/docs/guide/building.md)
and [adopted crates](https://github.com/offlineartisan/gedk/blob/master/docs/adopted-crates.md).

## License

Copyright (c) 2026 Nicholas Bowen (offlineartisan).

Licensed under the MIT License. See [`LICENSE`](LICENSE).
