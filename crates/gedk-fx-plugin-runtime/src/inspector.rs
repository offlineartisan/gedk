//! Test-only audio-thread allocation counter and thin `gedk_fx_inspector_*` C aliases.
//!
//! Built only with the `inspector` feature, which `gedk-fx plugin build` enables
//! solely for tests. Production binaries export none of these symbols.
//! Instance registration and telemetry reads live in [`crate::dev_telemetry`].

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

thread_local! {
    static IN_AUDIO_DEPTH: Cell<u32> = const { Cell::new(0) };
    static THREAD_AUDIO_ALLOCS: Cell<u64> = const { Cell::new(0) };
}

static AUDIO_ALLOCS: AtomicU64 = AtomicU64::new(0);

/// Global allocator that counts allocations made inside an [`AudioScope`].
pub struct CountingAlloc;

fn note_alloc() {
    if IN_AUDIO_DEPTH.try_with(Cell::get).unwrap_or(0) > 0 {
        AUDIO_ALLOCS.fetch_add(1, Ordering::Relaxed);
        let _ = THREAD_AUDIO_ALLOCS.try_with(|c| c.set(c.get().saturating_add(1)));
    }
}

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note_alloc();
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note_alloc();
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note_alloc();
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

/// Marks the current thread as running audio code until dropped.
pub struct AudioScope {
    start_thread_allocs: u64,
}

impl AudioScope {
    pub fn enter() -> Self {
        let start_thread_allocs = THREAD_AUDIO_ALLOCS.try_with(Cell::get).unwrap_or(0);
        let _ = IN_AUDIO_DEPTH.try_with(|d| d.set(d.get().saturating_add(1)));
        AudioScope {
            start_thread_allocs,
        }
    }

    /// Allocations on the current thread since entering this scope.
    pub fn thread_allocs(&self) -> u64 {
        let now = THREAD_AUDIO_ALLOCS.try_with(Cell::get).unwrap_or(0);
        now.saturating_sub(self.start_thread_allocs)
    }
}

impl Drop for AudioScope {
    fn drop(&mut self) {
        let _ = IN_AUDIO_DEPTH.try_with(|d| d.set(d.get().saturating_sub(1)));
    }
}

pub fn audio_allocs() -> u64 {
    AUDIO_ALLOCS.load(Ordering::Relaxed)
}

pub fn reset_audio_allocs() {
    AUDIO_ALLOCS.store(0, Ordering::Relaxed);
}

/// Defines the `gedk_fx_inspector_*` C exports in test binaries.
///
/// [`crate::inspector`] handles allocation tracking. [`crate::dev_telemetry`] handles
/// instance and telemetry symbols.
#[macro_export]
macro_rules! export_inspector {
    () => {
        #[doc(hidden)]
        mod __gedk_fx_inspector {
            use $crate::dev_telemetry as dt;
            use $crate::inspector as ins;

            #[unsafe(no_mangle)]
            pub extern "C" fn gedk_fx_inspector_instance_count() -> u32 {
                dt::instance_count()
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn gedk_fx_inspector_param(i: u32, idx: u32, out: *mut f64) -> bool {
                unsafe { dt::c_abi::write_param(dt::entry_by_index(i), idx, out) }
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn gedk_fx_inspector_probe_count(i: u32) -> u32 {
                dt::c_abi::probe_count(dt::entry_by_index(i))
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn gedk_fx_inspector_probe_value(
                i: u32,
                idx: u32,
                out: *mut f64,
            ) -> bool {
                unsafe { dt::c_abi::write_probe_value(dt::entry_by_index(i), idx, out) }
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn gedk_fx_inspector_display_count(i: u32) -> u32 {
                dt::c_abi::display_count(dt::entry_by_index(i))
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn gedk_fx_inspector_display_read(
                i: u32,
                idx: u32,
                dst: *mut f64,
                cap: u32,
            ) -> u32 {
                unsafe { dt::c_abi::read_display(dt::entry_by_index(i), idx, dst, cap) }
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn gedk_fx_inspector_render(
                i: u32,
                w: *mut u32,
                h: *mut u32,
            ) -> bool {
                unsafe { dt::c_abi::render_size(dt::entry_by_index(i), w, h) }
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn gedk_fx_inspector_mouse(
                i: u32,
                mods: u32,
                x: i32,
                y: i32,
                buttons: u32,
                wheel: f64,
                hwheel: f64,
            ) -> bool {
                dt::c_abi::mouse(dt::entry_by_index(i), mods, x, y, buttons, wheel, hwheel)
            }

            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn gedk_fx_inspector_pop_gesture(
                i: u32,
                kind: *mut u32,
                param: *mut u32,
                value: *mut f64,
            ) -> bool {
                unsafe { dt::c_abi::pop_gesture(dt::entry_by_index(i), kind, param, value) }
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn gedk_fx_inspector_audio_allocs() -> u64 {
                ins::audio_allocs()
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn gedk_fx_inspector_reset_audio_allocs() {
                ins::reset_audio_allocs()
            }
        }
    };
}
