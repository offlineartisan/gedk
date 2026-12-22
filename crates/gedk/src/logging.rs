#![allow(unused_macros, unused_imports)]

//! Optional structured diagnostic logging behind the `logging` Cargo feature (`dep:log`).
//!
//! When `logging` is disabled (default), every macro compiles to a zero-overhead no-op while
//! still type-checking its arguments.

#[cfg(feature = "logging")]
macro_rules! okit_warn {
    ($($arg:tt)*) => {
        ::log::warn!(target: "gedk", $($arg)*)
    };
}

#[cfg(not(feature = "logging"))]
macro_rules! okit_warn {
    ($($arg:tt)*) => {
        if false {
            let _ = format_args!($($arg)*);
        }
    };
}

#[cfg(feature = "logging")]
macro_rules! okit_error {
    ($($arg:tt)*) => {
        ::log::error!(target: "gedk", $($arg)*)
    };
}

#[cfg(not(feature = "logging"))]
macro_rules! okit_error {
    ($($arg:tt)*) => {
        if false {
            let _ = format_args!($($arg)*);
        }
    };
}

#[cfg(feature = "logging")]
macro_rules! okit_debug {
    ($($arg:tt)*) => {
        ::log::debug!(target: "gedk", $($arg)*)
    };
}

#[cfg(not(feature = "logging"))]
macro_rules! okit_debug {
    ($($arg:tt)*) => {
        if false {
            let _ = format_args!($($arg)*);
        }
    };
}

pub(crate) use {okit_debug, okit_error, okit_warn};
