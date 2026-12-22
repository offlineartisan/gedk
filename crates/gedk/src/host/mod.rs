//! Author arbitrary retained UIs and numerical engines for the installed TouchDesigner host.
//!
//! Implement [`HostView`], use [`PanelApi::of`], and export a static [`Module`] from an
//! `extern "C" fn gedk_module() -> *const Module`. There is no SDK, native compiler or TD
//! dependency in the Rust workspace. The external host isolates each instance in a process.
mod abi;
mod engine;
mod panel;
mod view;
pub use abi::*;
pub use engine::{Engine, EngineChannel};
pub use view::{Edit, Edits, HostState, HostView};

use std::ffi::{CStr, c_char};

// SAFETY contracts are established by each public ABI callback. Native pointers cannot be
// proven valid; the external host runs all callbacks in a disposable child process.
unsafe fn text<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        ""
    } else {
        // SAFETY: caller promises a NUL-terminated string lasting through this callback.
        unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
    }
}
unsafe fn slice<'a, T>(p: *const T, n: usize) -> &'a [T] {
    if n == 0 {
        &[]
    } else {
        // SAFETY: caller promises n readable elements lasting through this callback.
        unsafe { std::slice::from_raw_parts(p, n) }
    }
}
unsafe fn write_text(value: &str, p: *mut c_char, n: usize) -> u32 {
    if p.is_null() || value.len() >= n {
        return 0;
    }
    // SAFETY: checked extent, caller promises exclusive buffer, which cannot alias value.
    unsafe {
        std::ptr::copy_nonoverlapping(value.as_ptr(), p.cast(), value.len());
        *p.add(value.len()) = 0;
    }
    1
}
fn valid(request: &CookRequest) -> bool {
    request.size as usize == size_of::<CookRequest>()
        && request.width > 0
        && request.height > 0
        && request.width <= MAX_DIMENSION
        && request.height <= MAX_DIMENSION
        && request.scale.is_finite()
        && (0.25..=16.0).contains(&request.scale)
        && request.seconds.is_finite()
        && request.channels <= MAX_CHANNELS
        && request.event_count <= MAX_EVENTS
        && (request.channels == 0 || (!request.names.is_null() && !request.values.is_null()))
        && (request.event_count == 0 || !request.events.is_null())
}
unsafe fn update(state: &mut HostState, r: &CookRequest) -> bool {
    // SAFETY: callback guarantees request buffers and valid() checks lengths/nulls.
    unsafe {
        let names = slice(r.names, r.channels);
        let values = slice(r.values, r.channels);
        state.update(
            names.iter().zip(values).map(|(n, v)| (text(*n), *v)),
            text(r.driven),
        )
    }
}

#[cfg(test)]
mod tests;
