#[cfg(feature = "hot-reload")]
#[allow(unused_imports)]
use gedk_platform_dylib as _;

pub mod config;
pub mod hot_session;
pub mod t3;
pub mod ui;
mod wake;
pub mod workbench;

/// The monotonic clock.
pub(crate) mod clock {
    pub use std::time::Instant;
}

/// File modes for user-owned files.
pub(crate) mod unix_fs {
    #[allow(unused_imports)]
    pub use std::os::unix::fs::OpenOptionsExt;
}
