//! Thin `cdylib` entrypoint for live hot-reloading GEDK's UI.
//!
//! Both `gedk` and `gedk-workbench-hot` dynamically link `gedk-platform-dylib`, so they share
//! a single allocator, `PlatformApp`, `Renderer2D`, and `gedk-platform` runtime while both
//! `gedk` UI code and `gedk` UI code can be rebuilt and hot-swapped live on Fix Right
//! Here edits.

#[allow(unused_imports)]
use gedk_platform_dylib as _;

#[no_mangle]
pub extern "C" fn gedk_desk_session_api() -> *const gedk_workbench::hot_session::DeskSessionApi {
    gedk_workbench::hot_session::desk_session_api()
}
