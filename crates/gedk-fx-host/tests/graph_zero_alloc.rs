//! Audio-thread zero-allocation verification for `HostGraph::process_block`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use gedk_fx_host::{
    AudioPortInfo, HostError, HostEvent, HostGraph, MultiBusProcessor, PluginOutEvent,
    TransportInfo,
};

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
}

static ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);

struct GraphCountingAlloc;

unsafe impl GlobalAlloc for GraphCountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.try_with(Cell::get).unwrap_or(false) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if COUNTING.try_with(Cell::get).unwrap_or(false) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.try_with(Cell::get).unwrap_or(false) {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: GraphCountingAlloc = GraphCountingAlloc;

struct GainNode {
    in_buses: Vec<AudioPortInfo>,
    out_buses: Vec<AudioPortInfo>,
    gain: f32,
}

impl GainNode {
    fn stereo(gain: f32) -> Self {
        Self {
            in_buses: vec![AudioPortInfo {
                index: 0,
                name: "Main In".to_string(),
                channel_count: 2,
                is_main: true,
            }],
            out_buses: vec![AudioPortInfo {
                index: 0,
                name: "Main Out".to_string(),
                channel_count: 2,
                is_main: true,
            }],
            gain,
        }
    }
}

impl MultiBusProcessor for GainNode {
    fn input_buses(&self) -> &[AudioPortInfo] {
        &self.in_buses
    }

    fn output_buses(&self) -> &[AudioPortInfo] {
        &self.out_buses
    }

    fn process_buses(
        &mut self,
        inputs: &[&[&[f32]]],
        outputs: &mut [&mut [&mut [f32]]],
        frames: usize,
        _in_events: &[HostEvent],
        _out_events: &mut [PluginOutEvent],
        _transport: Option<&TransportInfo>,
    ) -> Result<usize, HostError> {
        if let (Some(in_bus), Some(out_bus)) = (inputs.first(), outputs.first_mut()) {
            for (dst, src) in out_bus.iter_mut().zip(in_bus.iter()) {
                for i in 0..frames {
                    dst[i] = src[i] * self.gain;
                }
            }
        }
        Ok(0)
    }
}

#[test]
fn host_graph_process_block_performs_zero_heap_allocations() {
    let mut graph = HostGraph::new(48_000.0, 64);
    let n1 = graph.add_node(Box::new(GainNode::stereo(2.0)));
    let n2 = graph.add_node(Box::new(GainNode::stereo(0.5)));
    graph.set_graph_input(n1, 0).unwrap();
    graph.connect(n1, 0, n2, 0).unwrap();
    graph.set_graph_output(n2, 0).unwrap();
    graph.prepare(48_000.0, 64);

    let in_l = [0.75_f32; 64];
    let in_r = [-0.25_f32; 64];
    let mut out_l = [0.0_f32; 64];
    let mut out_r = [0.0_f32; 64];

    ALLOC_COUNT.store(0, Ordering::SeqCst);
    COUNTING.with(|c| c.set(true));
    for _ in 0..8 {
        let mut outs: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
        graph.process_block(&[&in_l, &in_r], &mut outs, 64).unwrap();
    }
    COUNTING.with(|c| c.set(false));

    assert_eq!(out_l[0], 0.75);
    assert_eq!(out_r[0], -0.25);
    assert_eq!(
        ALLOC_COUNT.load(Ordering::SeqCst),
        0,
        "HostGraph::process_block allocated on the audio thread"
    );
}
