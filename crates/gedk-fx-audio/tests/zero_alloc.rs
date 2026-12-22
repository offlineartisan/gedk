use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use gedk_fx_audio::{
    DummyAudioDriver, PassthroughProcessor, RawMidiMessage, RouterControls, SignalSource,
};

thread_local! {
    static COUNTING_THIS_THREAD: Cell<bool> = const { Cell::new(false) };
}
static AUDIO_ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);

struct CountingAlloc;

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        COUNTING_THIS_THREAD.with(|flag| {
            if flag.get() {
                AUDIO_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            }
        });
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        COUNTING_THIS_THREAD.with(|flag| {
            if flag.get() {
                AUDIO_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            }
        });
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn measure_allocs<F: FnOnce()>(f: F) -> u64 {
    AUDIO_ALLOC_COUNT.store(0, Ordering::SeqCst);
    COUNTING_THIS_THREAD.with(|flag| flag.set(true));
    f();
    COUNTING_THIS_THREAD.with(|flag| flag.set(false));
    AUDIO_ALLOC_COUNT.load(Ordering::SeqCst)
}

#[test]
fn dummy_driver_processing_is_zero_alloc() {
    let mut driver = DummyAudioDriver::<PassthroughProcessor>::new(48_000.0, 256);
    driver
        .control_mut()
        .swap_processor(Some(PassthroughProcessor))
        .unwrap();
    driver
        .control_mut()
        .set_signal(SignalSource::Sine {
            frequency_hz: 440.0,
            gain_db: -6.0,
        })
        .unwrap();
    driver
        .control_mut()
        .set_router(RouterControls {
            input_gain_db: 0.0,
            output_trim_db: -3.0,
            wet_dry_mix: 0.75,
            bypass: false,
        })
        .unwrap();
    driver
        .control_mut()
        .send_event(RawMidiMessage {
            data: [0x90, 60, 100],
            sample_offset: 0,
        })
        .unwrap();

    let mut out_l = vec![0.0f32; 256];
    let mut out_r = vec![0.0f32; 256];

    // Warm up one block.
    driver
        .step_block_into(None, &mut out_l, &mut out_r, 256)
        .unwrap();

    let allocs = measure_allocs(|| {
        for _ in 0..8 {
            driver
                .step_block_into(None, &mut out_l, &mut out_r, 256)
                .unwrap();
        }
    });
    assert_eq!(allocs, 0, "gedk-fx-audio render loop must not allocate");
}

#[test]
fn crossfaded_swap_render_loop_is_zero_alloc() {
    let mut driver = DummyAudioDriver::<PassthroughProcessor>::new(48_000.0, 64);
    driver
        .control_mut()
        .swap_processor(Some(PassthroughProcessor))
        .unwrap();
    driver
        .control_mut()
        .set_signal(SignalSource::Sine {
            frequency_hz: 440.0,
            gain_db: -6.0,
        })
        .unwrap();

    let mut out_l = vec![0.0f32; 64];
    let mut out_r = vec![0.0f32; 64];

    // Warm up one block.
    driver
        .step_block_into(None, &mut out_l, &mut out_r, 64)
        .unwrap();

    // Queue a crossfaded swap off-thread before measuring RT audio-thread allocations.
    driver
        .control_mut()
        .swap_processor_crossfaded(Some(PassthroughProcessor))
        .unwrap();

    // Measure split-block crossfade (32 + 32 frames) + steady-state post-fade blocks.
    let allocs = measure_allocs(|| {
        for _ in 0..4 {
            driver
                .step_block_into(None, &mut out_l[..32], &mut out_r[..32], 32)
                .unwrap();
        }
    });
    assert_eq!(
        allocs, 0,
        "gedk-fx-audio crossfaded swap render path must not allocate"
    );
    assert_eq!(driver.control_mut().drain_retired_processors().len(), 1);
}
