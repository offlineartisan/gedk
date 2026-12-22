//! The allocation counter of a test binary. An [`AllocScope`] counts the allocations of
//! its own thread from its start to its end.

#[cfg(not(feature = "inspector"))]
mod counter {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static COUNTING_DEPTH: Cell<u32> = const { Cell::new(0) };
        static THREAD_ALLOC_COUNT: Cell<u64> = const { Cell::new(0) };
    }

    struct TestCountingAlloc;

    fn note_alloc() {
        if COUNTING_DEPTH.try_with(Cell::get).unwrap_or(0) > 0 {
            let _ = THREAD_ALLOC_COUNT.try_with(|c| c.set(c.get().saturating_add(1)));
        }
    }

    unsafe impl GlobalAlloc for TestCountingAlloc {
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
    static GLOBAL: TestCountingAlloc = TestCountingAlloc;

    pub struct AllocScope {
        start: u64,
    }

    impl AllocScope {
        pub fn enter() -> Self {
            let start = THREAD_ALLOC_COUNT.try_with(Cell::get).unwrap_or(0);
            let _ = COUNTING_DEPTH.try_with(|d| d.set(d.get().saturating_add(1)));
            Self { start }
        }

        pub fn count(&self) -> u64 {
            let now = THREAD_ALLOC_COUNT.try_with(Cell::get).unwrap_or(0);
            now.saturating_sub(self.start)
        }
    }

    impl Drop for AllocScope {
        fn drop(&mut self) {
            let _ = COUNTING_DEPTH.try_with(|d| d.set(d.get().saturating_sub(1)));
        }
    }
}

#[cfg(feature = "inspector")]
mod counter {
    pub struct AllocScope(gedk_fx_plugin_runtime::inspector::AudioScope);

    impl AllocScope {
        pub fn enter() -> Self {
            Self(gedk_fx_plugin_runtime::inspector::AudioScope::enter())
        }

        pub fn count(&self) -> u64 {
            self.0.thread_allocs()
        }
    }
}

pub use counter::AllocScope;
