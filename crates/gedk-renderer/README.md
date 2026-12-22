# `gedk-renderer`

Unified MIT-licensed rendering engine for [gedk](https://github.com/offlineartisan/gedk), cleanly decoupled from `gedk-platform`'s windowing, text, and accessibility layer behind the `gedk_platform::render` traits.

## Backends included

All `gedk` rendering methods live in this crate behind the MIT traits in `gedk_platform::render` (`ImageStore`, `SceneRenderer`, `WindowRenderer`):

1. **OpenGL 3.3 Core / GLES 3.0 Pull Renderer** (`csrc/pull_scene.c` + `src/scene_gl.rs`) — 48B hot / 80B cold SSBO/texture ring, GL 4.3 3-pass compute frustum culling + indirect draw, Slug quadratic Bézier path tiles, SIMD quad/glyph packers, and retained scroll replay.
2. **Apple Metal Pull Renderer** (`src/metal_pull.rs`) — macOS & iOS `CAMetalLayer` + `MTLBuffer` pull shaders sharing the exact `pull_scene.h` ABI.
3. **Windowed Renderer (`Renderer2D`)** (`src/windowed.rs`) — live-window presentation over Metal pull, OpenGL/GLES pull, legacy immediate-mode GL 2D (`draw_rect`, `draw_glyphs`), and optional CPU software-to-GL blit mode (`RenderMode::Software`).
4. **Offscreen GPU Renderer (`OffscreenGlRenderer`)** (`src/offscreen_gl.rs`) — independent EGL/WGL/CGL FBO rendering, GPU timer queries, and Linux DMA-BUF / SHM export.
5. **CPU Software Rasterizer (`SoftwareRasterizer`)** (`src/software.rs`) — pure-Rust zero-GPU rasterizer and Linux `fbdev` scanout sink.
6. **Unified Offscreen Facade (`OffscreenRenderer`)** (`src/unified.rs`) — single entry point selecting GPU or CPU software rendering via `RenderMode::Auto | RenderMode::Gpu | RenderMode::Software`.

## Feature flags

- `default = ["gpu", "software"]`
- `gpu` — enables OpenGL/GLES pull, Metal pull, `Renderer2D`, and `OffscreenGlRenderer`.
- `software` — enables pure-Rust `SoftwareRasterizer` and `FbdevSink` with zero C compiler or GPU dependencies (ideal for embedded / Nerves targets).

## Prebuilt static library linking

When `gpu` is enabled, `build.rs` resolves the freestanding C11 pull core (`libokit_pull_scene.a` / `okit_pull_scene.lib`) in this order:

1. **`GEDK_RENDERER_LIB_DIR`** — links a prebuilt static library from the specified directory (no C compiler or `csrc/` required).
2. **`csrc/pull_scene.c`** — compiles the freestanding C11 source (`-ffreestanding -fno-builtin -fPIC`, zero libc/CRT dependencies) when present locally.

## License

Copyright (c) 2026 Nicholas Bowen (offlineartisan).

Licensed under the [MIT License](LICENSE), matching the rest of the `gedk` workspace (`gedk-platform`, `gedk`, `gedk-workbench`, `gedk-fx-*`). Applications may still opt out of `gedk-renderer` and supply custom implementations of `gedk_platform::render::{ImageStore, SceneRenderer, WindowRenderer}`.
