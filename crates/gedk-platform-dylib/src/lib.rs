//! Dynamic library wrapper (`dylib`) for `gedk-platform` and (when enabled) `gedk-renderer`.
//!
//! Depending on `gedk-platform-dylib` in a host binary and its hot-reloadable UI modules
//! causes `rustc` to link `gedk-platform`, `gedk-renderer`, and `std` through a single shared
//! library so windows, OpenGL/Metal contexts, text shaping, accessibility bridges, the
//! allocator, and process-wide hot-reload counters stay resident while both `gedk` UI code
//! and application UI code hot-reload in place.

pub use gedk_platform;
#[cfg(feature = "renderer")]
pub use gedk_renderer;
