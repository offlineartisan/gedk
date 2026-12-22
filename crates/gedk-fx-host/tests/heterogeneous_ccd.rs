//! Integration tests for Pure Rust Backport B2:
//! - Track 4 Heterogeneous CCD-Aware Placement (`ParallelPolicy::HeterogeneousCcd`,
//!   `CpuTopology::is_asymmetric_l3`, `CpuTopology::classify_ccd`, `HostGraph` Pass 0 placement,
//!   0-ULP parity vs `Sequential`, 0 RT heap allocations, and real-hardware CCD0/CCD1 verification).
//! - Track 3 Zero-Alloc 64-Sample Equal-Power `CrossfadeTable` / `CrossfadeState`,
//!   12-Slot Bitmask `PendingSlotUpdates`, and `#[repr(C)] PackedPluginCallCtx`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use gedk_fx_host::{
    AudioDagPool, AudioPortInfo, CROSSFADE_SAMPLES, CcdAffinity, CcdInfo, CpuTopology,
    CrossfadeState, CrossfadeTable, DEFAULT_VCACHE_AGGREGATE_THRESHOLD,
    DEFAULT_VCACHE_INSTANCE_THRESHOLD, HostError, HostEvent, HostGraph, MultiBusProcessor,
    PENDING_SLOT_COUNT, PENDING_SLOT_MASK, PackedPluginCallCtx, ParallelConfig, ParallelPolicy,
    PendingSlotUpdates, PluginOutEvent, TransportInfo, WorkingSetProfile,
};

// ---------------------------------------------------------------------------
// Strict audio-thread + worker-thread global allocator instrumentation
// ---------------------------------------------------------------------------

thread_local! {
    static COUNTING_THREAD: Cell<bool> = const { Cell::new(false) };
}

static COUNTING_GLOBAL: AtomicBool = AtomicBool::new(false);
static THREAD_ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
static GLOBAL_ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);

/// Coordinates exclusive tests (zero-alloc checks & timing comparisons) against concurrent tests.
static EXCLUSIVE_GATE: RwLock<()> = RwLock::new(());

struct HeteroCountingAlloc;

unsafe impl GlobalAlloc for HeteroCountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING_THREAD.try_with(Cell::get).unwrap_or(false) {
            THREAD_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        if COUNTING_GLOBAL.load(Ordering::Relaxed) {
            GLOBAL_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if COUNTING_THREAD.try_with(Cell::get).unwrap_or(false) {
            THREAD_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        if COUNTING_GLOBAL.load(Ordering::Relaxed) {
            GLOBAL_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING_THREAD.try_with(Cell::get).unwrap_or(false) {
            THREAD_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        if COUNTING_GLOBAL.load(Ordering::Relaxed) {
            GLOBAL_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: HeteroCountingAlloc = HeteroCountingAlloc;

struct AllocScope;

impl AllocScope {
    fn enter() -> Self {
        THREAD_ALLOC_COUNT.store(0, Ordering::SeqCst);
        GLOBAL_ALLOC_COUNT.store(0, Ordering::SeqCst);
        COUNTING_THREAD.with(|c| c.set(true));
        COUNTING_GLOBAL.store(true, Ordering::SeqCst);
        Self
    }

    fn finish(self) -> (u64, u64) {
        COUNTING_GLOBAL.store(false, Ordering::SeqCst);
        COUNTING_THREAD.with(|c| c.set(false));
        let thread_allocs = THREAD_ALLOC_COUNT.load(Ordering::SeqCst);
        let global_allocs = GLOBAL_ALLOC_COUNT.load(Ordering::SeqCst);
        std::mem::forget(self);
        (thread_allocs, global_allocs)
    }
}

impl Drop for AllocScope {
    fn drop(&mut self) {
        COUNTING_GLOBAL.store(false, Ordering::SeqCst);
        COUNTING_THREAD.with(|c| c.set(false));
    }
}

// ---------------------------------------------------------------------------
// Deterministic zero-alloc DSP test nodes (Large V-Cache Delay Bank + L2 Compute)
// ---------------------------------------------------------------------------

fn stereo_ports() -> (Vec<AudioPortInfo>, Vec<AudioPortInfo>) {
    (
        vec![AudioPortInfo {
            index: 0,
            name: "Main In".to_string(),
            channel_count: 2,
            is_main: true,
        }],
        vec![AudioPortInfo {
            index: 0,
            name: "Main Out".to_string(),
            channel_count: 2,
            is_main: true,
        }],
    )
}

fn record_cpu_mask(mask: &AtomicU64) {
    if let Some(cpu) = gedk_fx_host::scheduler::current_cpu()
        && cpu < 64
    {
        mask.fetch_or(1u64 << cpu, Ordering::Relaxed);
    }
}

fn mask_to_cpus(mask: u64) -> Vec<usize> {
    let mut out = Vec::new();
    for cpu in 0..64 {
        if (mask & (1u64 << cpu)) != 0 {
            out.push(cpu);
        }
    }
    out
}

/// Large working-set stereo multi-tap delay bank (`2 MiB` per node: `256 Ki` f32 samples x 2 ch).
/// Exercises L3 / 3D V-Cache capacity with zero RT allocations.
struct LargeDelayBankNode {
    in_buses: Vec<AudioPortInfo>,
    out_buses: Vec<AudioPortInfo>,
    delay_l: Vec<f32>,
    delay_r: Vec<f32>,
    write_pos: usize,
    tap_stride: usize,
    feedback: f32,
    affinity: CcdAffinity,
    cpu_mask: Arc<AtomicU64>,
}

impl LargeDelayBankNode {
    const SAMPLES_PER_CH: usize = 256 * 1024; // 256K * 4B * 2ch = 2 MiB exact

    fn new(seed: usize, affinity: CcdAffinity, cpu_mask: Arc<AtomicU64>) -> Self {
        let (in_buses, out_buses) = stereo_ports();
        let mut delay_l = vec![0.0f32; Self::SAMPLES_PER_CH];
        let mut delay_r = vec![0.0f32; Self::SAMPLES_PER_CH];
        // Deterministic non-zero initial state across the entire 2 MiB buffer.
        for i in (0..Self::SAMPLES_PER_CH).step_by(64) {
            let phase = ((seed * 131 + i) as f32) * 0.0013;
            delay_l[i] = phase.sin() * 0.04;
            delay_r[i] = phase.cos() * 0.04;
        }
        Self {
            in_buses,
            out_buses,
            delay_l,
            delay_r,
            write_pos: (seed * 4093) & (Self::SAMPLES_PER_CH - 1),
            tap_stride: 16_384 + (seed % 7) * 4_096,
            feedback: 0.31 + 0.01 * ((seed % 5) as f32),
            affinity,
            cpu_mask,
        }
    }
}

impl MultiBusProcessor for LargeDelayBankNode {
    fn input_buses(&self) -> &[AudioPortInfo] {
        &self.in_buses
    }

    fn output_buses(&self) -> &[AudioPortInfo] {
        &self.out_buses
    }

    fn working_set_bytes(&self) -> usize {
        (self.delay_l.len() + self.delay_r.len()) * std::mem::size_of::<f32>()
    }

    fn ccd_affinity(&self) -> CcdAffinity {
        self.affinity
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
        record_cpu_mask(&self.cpu_mask);
        let Some(in_bus) = inputs.first() else {
            return Ok(0);
        };
        let Some(out_bus) = outputs.first_mut() else {
            return Ok(0);
        };
        if in_bus.len() < 2 || out_bus.len() < 2 {
            return Ok(0);
        }

        let in_l = in_bus[0];
        let in_r = in_bus[1];
        let (out_l, out_r) = {
            let (first, rest) = out_bus.split_at_mut(1);
            (&mut first[0], &mut rest[0])
        };

        let mask = self.delay_l.len() - 1;
        let stride = self.tap_stride;
        let fb = self.feedback;
        let mut wp = self.write_pos;

        for i in 0..frames {
            // Read 4 widely spaced taps across the full 2 MiB buffer to genuinely hit L3/V-Cache.
            let t1 = (wp.wrapping_sub(stride)) & mask;
            let t2 = (wp.wrapping_sub(stride * 3)) & mask;
            let t3 = (wp.wrapping_sub(stride * 5)) & mask;
            let t4 = (wp.wrapping_sub(stride * 7)) & mask;

            let dl = 0.25 * (self.delay_l[t1] + self.delay_l[t2] + self.delay_l[t3] + self.delay_l[t4]);
            let dr = 0.25 * (self.delay_r[t1] + self.delay_r[t2] + self.delay_r[t3] + self.delay_r[t4]);

            let yl = (in_l[i] * 0.65 + dl * fb).clamp(-1.5, 1.5);
            let yr = (in_r[i] * 0.65 + dr * fb).clamp(-1.5, 1.5);

            self.delay_l[wp] = yl;
            self.delay_r[wp] = yr;
            out_l[i] = yl;
            out_r[i] = yr;
            // Advance with large prime-ish stride every sample to span cache lines deterministically.
            wp = (wp + 257) & mask;
        }
        self.write_pos = wp;
        Ok(0)
    }
}

/// L2-resident compute-heavy multi-voice resonant biquad + nonlinear waveshaper node.
struct ComputeVoiceNode {
    in_buses: Vec<AudioPortInfo>,
    out_buses: Vec<AudioPortInfo>,
    voices: usize,
    z1_l: Vec<f32>,
    z2_l: Vec<f32>,
    z1_r: Vec<f32>,
    z2_r: Vec<f32>,
    seed_drive: f32,
    affinity: CcdAffinity,
    cpu_mask: Arc<AtomicU64>,
}

impl ComputeVoiceNode {
    fn new(seed: usize, voices: usize, affinity: CcdAffinity, cpu_mask: Arc<AtomicU64>) -> Self {
        let (in_buses, out_buses) = stereo_ports();
        Self {
            in_buses,
            out_buses,
            voices,
            z1_l: vec![0.0; voices],
            z2_l: vec![0.0; voices],
            z1_r: vec![0.0; voices],
            z2_r: vec![0.0; voices],
            seed_drive: 1.05 + 0.03 * ((seed % 7) as f32),
            affinity,
            cpu_mask,
        }
    }
}

impl MultiBusProcessor for ComputeVoiceNode {
    fn input_buses(&self) -> &[AudioPortInfo] {
        &self.in_buses
    }

    fn output_buses(&self) -> &[AudioPortInfo] {
        &self.out_buses
    }

    fn working_set_bytes(&self) -> usize {
        self.voices * 4 * std::mem::size_of::<f32>()
    }

    fn ccd_affinity(&self) -> CcdAffinity {
        self.affinity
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
        record_cpu_mask(&self.cpu_mask);
        let Some(in_bus) = inputs.first() else {
            return Ok(0);
        };
        let Some(out_bus) = outputs.first_mut() else {
            return Ok(0);
        };
        if in_bus.len() < 2 || out_bus.len() < 2 {
            return Ok(0);
        }

        let in_l = in_bus[0];
        let in_r = in_bus[1];
        let (out_l, out_r) = {
            let (first, rest) = out_bus.split_at_mut(1);
            (&mut first[0], &mut rest[0])
        };

        out_l[..frames].fill(0.0);
        out_r[..frames].fill(0.0);
        let inv_v = 1.0 / (self.voices as f32);

        for v in 0..self.voices {
            let b0 = 0.18 + 0.002 * (v as f32);
            let b1 = 0.54 - 0.002 * (v as f32);
            let b2 = 0.28;
            let drive = self.seed_drive + 0.01 * (v as f32);
            let mut z1l = self.z1_l[v];
            let mut z2l = self.z2_l[v];
            let mut z1r = self.z1_r[v];
            let mut z2r = self.z2_r[v];

            for i in 0..frames {
                let xl = in_l[i] * drive;
                let xr = in_r[i] * drive;

                let yl = (b0 * xl + b1 * z1l + b2 * z2l).clamp(-1.5, 1.5);
                z2l = z1l;
                z1l = xl.clamp(-2.0, 2.0);
                let sl = yl - (yl * yl * yl) * (1.0 / 6.75);

                let yr = (b0 * xr + b1 * z1r + b2 * z2r).clamp(-1.5, 1.5);
                z2r = z1r;
                z1r = xr.clamp(-2.0, 2.0);
                let sr = yr - (yr * yr * yr) * (1.0 / 6.75);

                out_l[i] += sl * inv_v;
                out_r[i] += sr * inv_v;
            }
            self.z1_l[v] = z1l;
            self.z2_l[v] = z2l;
            self.z1_r[v] = z1r;
            self.z2_r[v] = z2r;
        }
        Ok(0)
    }
}

struct SummingMaster {
    in_buses: Vec<AudioPortInfo>,
    out_buses: Vec<AudioPortInfo>,
    trim: f32,
}

impl SummingMaster {
    fn new(trim: f32) -> Self {
        let (in_buses, out_buses) = stereo_ports();
        Self {
            in_buses,
            out_buses,
            trim,
        }
    }
}

impl MultiBusProcessor for SummingMaster {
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
        if let (Some(in_b), Some(out_b)) = (inputs.first(), outputs.first_mut()) {
            for (dst, src) in out_b.iter_mut().zip(in_b.iter()) {
                for i in 0..frames {
                    let x = src[i] * self.trim;
                    dst[i] = x / (1.0 + x.abs() * 0.125);
                }
            }
        }
        Ok(0)
    }
}

fn make_stereo_input(len: usize) -> (Vec<f32>, Vec<f32>) {
    let mut l = Vec::with_capacity(len);
    let mut r = Vec::with_capacity(len);
    for i in 0..len {
        let t = i as f32 / 48_000.0;
        l.push(0.45 * (2.0 * std::f32::consts::PI * 220.0 * t).sin() + 0.1 * (t * 613.0).cos());
        r.push(0.40 * (2.0 * std::f32::consts::PI * 330.0 * t).cos() - 0.1 * (t * 499.0).sin());
    }
    (l, r)
}

fn assert_zero_ulp(label: &str, expected: &[f32], actual: &[f32]) {
    assert_eq!(expected.len(), actual.len(), "{label}: length mismatch");
    for (idx, (&a, &b)) in expected.iter().zip(actual.iter()).enumerate() {
        assert_eq!(
            a.to_bits(),
            b.to_bits(),
            "{label}: sample {idx} ULP mismatch (expected {a} [0x{:08x}], got {b} [0x{:08x}])",
            a.to_bits(),
            b.to_bits()
        );
    }
}

// ---------------------------------------------------------------------------
// 1. CpuTopology::classify_ccd & HostGraph override tests (Synthetic + Real)
// ---------------------------------------------------------------------------

#[test]
fn classify_ccd_synthetic_asymmetric_symmetric_and_host_topology() {
    let _shared = EXCLUSIVE_GATE.read().unwrap_or_else(|e| e.into_inner());

    // Synthetic Ryzen 9 7900X3D topology: 96 MiB CCD0 / 32 MiB CCD1.
    let asym = CpuTopology::from_ccds(
        vec![
            CcdInfo {
                id: 1,
                physical_cores: vec![6, 7, 8, 9, 10, 11],
                l3_size_bytes: 32 * 1024 * 1024,
            },
            CcdInfo {
                id: 0,
                physical_cores: vec![0, 1, 2, 3, 4, 5],
                l3_size_bytes: 96 * 1024 * 1024,
            },
        ],
        24,
    );
    assert!(asym.is_asymmetric_l3());
    assert_eq!(asym.ccds[0].l3_size_mib(), 96);
    assert_eq!(asym.ccds[1].l3_size_mib(), 32);

    let ws_small = WorkingSetProfile {
        instance_bytes: 16 * 1024,
        aggregate_bytes: 128 * 1024,
    };
    let ws_2mib = WorkingSetProfile {
        instance_bytes: 2 * 1024 * 1024,
        aggregate_bytes: 48 * 1024 * 1024,
    };
    let ws_agg_24mib = WorkingSetProfile {
        instance_bytes: 512 * 1024,
        aggregate_bytes: DEFAULT_VCACHE_AGGREGATE_THRESHOLD,
    };

    // Strict CCD0 isolation for >= 1 MiB / >= 24 MiB aggregate / VCacheCcd0.
    assert_eq!(
        asym.classify_ccd(ws_small, CcdAffinity::VCacheCcd0, false),
        Some(0)
    );
    assert_eq!(
        asym.classify_ccd(ws_2mib, CcdAffinity::Auto, false),
        Some(0)
    );
    assert_eq!(
        asym.classify_ccd(ws_agg_24mib, CcdAffinity::Auto, false),
        Some(0)
    );
    assert_eq!(
        asym.classify_ccd(
            WorkingSetProfile {
                instance_bytes: DEFAULT_VCACHE_INSTANCE_THRESHOLD,
                aggregate_bytes: 0,
            },
            CcdAffinity::Auto,
            false
        ),
        Some(0)
    );

    // Strict CCD1 isolation for ComputeCcd1 and small Auto nodes with V-Cache peers.
    assert_eq!(
        asym.classify_ccd(ws_2mib, CcdAffinity::ComputeCcd1, true),
        Some(1)
    );
    assert_eq!(
        asym.classify_ccd(ws_small, CcdAffinity::Auto, true),
        Some(1)
    );
    // Balanced quota fill when no V-Cache peers exist.
    assert_eq!(
        asym.classify_ccd(ws_small, CcdAffinity::Auto, false),
        None
    );

    // Symmetric dual-CCD (32 MiB / 32 MiB) -> fallback to None (StrictCcd balanced).
    let sym = CpuTopology::from_ccds(
        vec![
            CcdInfo {
                id: 0,
                physical_cores: vec![0, 1, 2, 3],
                l3_size_bytes: 32 * 1024 * 1024,
            },
            CcdInfo {
                id: 1,
                physical_cores: vec![4, 5, 6, 7],
                l3_size_bytes: 32 * 1024 * 1024,
            },
        ],
        16,
    );
    assert!(!sym.is_asymmetric_l3());
    assert_eq!(sym.classify_ccd(ws_2mib, CcdAffinity::VCacheCcd0, true), None);
    assert_eq!(sym.classify_ccd(ws_small, CcdAffinity::ComputeCcd1, true), None);
    assert_eq!(sym.classify_ccd(ws_2mib, CcdAffinity::Auto, true), None);

    // Single-CCD -> fallback to None.
    let single = CpuTopology::from_ccds(
        vec![CcdInfo {
            id: 0,
            physical_cores: vec![0, 1, 2, 3, 4, 5],
            l3_size_bytes: 96 * 1024 * 1024,
        }],
        12,
    );
    assert!(!single.is_asymmetric_l3());
    assert_eq!(
        single.classify_ccd(ws_2mib, CcdAffinity::VCacheCcd0, true),
        None
    );

    // Real host topology verification.
    let host_topo = CpuTopology::detect();
    let pool = AudioDagPool::new(ParallelConfig::heterogeneous_ccd());
    assert_eq!(
        pool.is_heterogeneous_active(),
        host_topo.is_asymmetric_l3() && pool.active_ccd_count() >= 2
    );
    if host_topo.is_asymmetric_l3() {
        assert_eq!(
            host_topo.classify_ccd(ws_2mib, CcdAffinity::Auto, false),
            Some(0)
        );
        assert_eq!(
            host_topo.classify_ccd(ws_small, CcdAffinity::Auto, true),
            Some(1)
        );
    }
    drop(pool);
}

#[test]
fn host_graph_node_affinity_and_working_set_overrides_repartition_buckets() {
    let _shared = EXCLUSIVE_GATE.read().unwrap_or_else(|e| e.into_inner());

    let asym = CpuTopology::from_ccds(
        vec![
            CcdInfo {
                id: 0,
                physical_cores: vec![0, 1, 2, 3, 4, 5],
                l3_size_bytes: 96 * 1024 * 1024,
            },
            CcdInfo {
                id: 1,
                physical_cores: vec![6, 7, 8, 9, 10, 11],
                l3_size_bytes: 32 * 1024 * 1024,
            },
        ],
        24,
    );

    let mut graph = HostGraph::new(48_000.0, 64);
    let m0 = Arc::new(AtomicU64::new(0));
    let n0 = graph.add_node(Box::new(ComputeVoiceNode::new(0, 4, CcdAffinity::Auto, m0.clone())));
    let n1 = graph.add_node(Box::new(ComputeVoiceNode::new(1, 4, CcdAffinity::Auto, m0.clone())));
    let n2 = graph.add_node(Box::new(ComputeVoiceNode::new(2, 4, CcdAffinity::Auto, m0.clone())));
    let n3 = graph.add_node(Box::new(ComputeVoiceNode::new(3, 4, CcdAffinity::Auto, m0)));
    for n in [n0, n1, n2, n3] {
        graph.set_graph_input(n, 0).unwrap();
    }
    graph.enable_parallel_with_topology(ParallelConfig::heterogeneous_ccd(), asym);
    assert!(graph.parallel_pool().unwrap().is_heterogeneous_active());

    // Initially all 4 nodes are small Auto -> balanced 2 on CCD0, 2 on CCD1.
    let buckets = graph.topo_level_ccd_buckets(0).unwrap();
    assert_eq!(buckets[0].len(), 2);
    assert_eq!(buckets[1].len(), 2);

    // Override n2 and n3 to 2 MiB working set -> n2,n3 move strictly to CCD0 and small peers n0,n1 move strictly to CCD1!
    graph.set_node_working_set(n2, 2 * 1024 * 1024).unwrap();
    graph.set_node_working_set(n3, 2 * 1024 * 1024).unwrap();
    assert_eq!(graph.node_working_set(n2), Some(2 * 1024 * 1024));
    let buckets = graph.topo_level_ccd_buckets(0).unwrap();
    assert_eq!(buckets[0], vec![n2.0, n3.0]);
    assert_eq!(buckets[1], vec![n0.0, n1.0]);

    // Explicitly override n0 to VCacheCcd0 and n2 to ComputeCcd1.
    graph.set_node_affinity(n0, CcdAffinity::VCacheCcd0).unwrap();
    graph.set_node_affinity(n2, CcdAffinity::ComputeCcd1).unwrap();
    assert_eq!(graph.node_affinity(n0), Some(CcdAffinity::VCacheCcd0));
    assert_eq!(graph.node_affinity(n2), Some(CcdAffinity::ComputeCcd1));
    let buckets = graph.topo_level_ccd_buckets(0).unwrap();
    assert_eq!(buckets[0], vec![n0.0, n3.0]);
    assert_eq!(buckets[1], vec![n1.0, n2.0]);
}

// ---------------------------------------------------------------------------
// 2. End-to-End Mixed 48 MiB Delay Bank + Compute Graph:
//    0-ULP Parity, 0 RT Heap Allocations, CCD0/CCD1 Core Isolation & Timing
// ---------------------------------------------------------------------------

struct MixedGraphHandles {
    graph: HostGraph,
    vcache_masks: Vec<Arc<AtomicU64>>,
    compute_masks: Vec<Arc<AtomicU64>>,
}

fn build_mixed_48mib_graph(
    block_size: usize,
    vcache_nodes: usize,
    compute_nodes: usize,
    compute_voices: usize,
    policy: ParallelPolicy,
) -> MixedGraphHandles {
    let mut graph = HostGraph::new(48_000.0, block_size);
    let mut vcache_masks = Vec::with_capacity(vcache_nodes);
    let mut compute_masks = Vec::with_capacity(compute_nodes);
    let mut branch_ids = Vec::with_capacity(vcache_nodes + compute_nodes);

    // Interleave V-Cache (2 MiB each -> 24 * 2 MiB = 48 MiB total) and L2 compute branches
    // in insertion order so naive balanced StrictCcd would scatter them across both CCDs,
    // whereas HeterogeneousCcd must isolate every V-Cache node onto CCD0 and every compute
    // node onto CCD1!
    let total_pairs = vcache_nodes.max(compute_nodes);
    for i in 0..total_pairs {
        if i < vcache_nodes {
            let mask = Arc::new(AtomicU64::new(0));
            // Half Auto (classified by >= 1 MiB working_set_bytes), half explicit VCacheCcd0.
            let aff = if i % 2 == 0 {
                CcdAffinity::Auto
            } else {
                CcdAffinity::VCacheCcd0
            };
            let id = graph.add_node(Box::new(LargeDelayBankNode::new(i, aff, mask.clone())));
            graph.set_graph_input(id, 0).unwrap();
            vcache_masks.push(mask);
            branch_ids.push(id);
        }
        if i < compute_nodes {
            let mask = Arc::new(AtomicU64::new(0));
            // Half Auto (classified to CCD1 via has_vcache_peers), half explicit ComputeCcd1.
            let aff = if i % 2 == 0 {
                CcdAffinity::Auto
            } else {
                CcdAffinity::ComputeCcd1
            };
            let id = graph.add_node(Box::new(ComputeVoiceNode::new(
                i + 100,
                compute_voices,
                aff,
                mask.clone(),
            )));
            graph.set_graph_input(id, 0).unwrap();
            compute_masks.push(mask);
            branch_ids.push(id);
        }
    }

    let master = graph.add_node(Box::new(SummingMaster::new(
        1.0 / ((vcache_nodes + compute_nodes).max(1) as f32),
    )));
    for &b in &branch_ids {
        graph.connect(b, 0, master, 0).unwrap();
    }
    graph.set_graph_output(master, 0).unwrap();

    if policy != ParallelPolicy::Sequential {
        graph.enable_parallel(ParallelConfig {
            policy,
            max_threads: None,
            spin_iters: 262_144,
        });
    }
    graph.prepare(48_000.0, block_size);

    MixedGraphHandles {
        graph,
        vcache_masks,
        compute_masks,
    }
}

#[test]
fn heterogeneous_ccd_mixed_48mib_graph_is_zero_ulp_zero_alloc_and_isolated() {
    let _exclusive = EXCLUSIVE_GATE.write().unwrap_or_else(|e| e.into_inner());

    let topo = CpuTopology::detect();
    let vcache_nodes = 24usize; // 24 * 2 MiB = 48 MiB (> 32 MiB CCD1 L3, fits 96 MiB CCD0 V-Cache)
    let compute_nodes = 12usize;
    let compute_voices = if cfg!(debug_assertions) { 8 } else { 48 };
    let block_size = 256usize;
    let warmup_blocks = if cfg!(debug_assertions) { 2 } else { 16 };
    let bench_blocks = if cfg!(debug_assertions) { 8 } else { 96 };

    let (in_l, in_r) = make_stereo_input(block_size);

    let policies = [
        ("Sequential", ParallelPolicy::Sequential),
        ("StrictCcd", ParallelPolicy::StrictCcd),
        ("HeterogeneousCcd", ParallelPolicy::HeterogeneousCcd),
    ];

    println!(
        "\n=== HeterogeneousCcd Mixed Graph ({} x 2 MiB = {} MiB V-Cache + {} x {}v Compute, bs={}, blocks={}) ===",
        vcache_nodes,
        vcache_nodes * 2,
        compute_nodes,
        compute_voices,
        block_size,
        bench_blocks
    );

    let mut ref_l: Option<Vec<f32>> = None;
    let mut ref_r: Option<Vec<f32>> = None;
    let mut seq_us = 0.0f64;

    for (label, policy) in policies {
        let mut h = build_mixed_48mib_graph(
            block_size,
            vcache_nodes,
            compute_nodes,
            compute_voices,
            policy,
        );
        let mut out_l = vec![0.0f32; block_size];
        let mut out_r = vec![0.0f32; block_size];

        // Warmup
        for _ in 0..warmup_blocks {
            h.graph
                .process_block(&[&in_l, &in_r], &mut [&mut out_l, &mut out_r], block_size)
                .unwrap();
        }

        // Reset CPU masks right before the measured window.
        for m in h.vcache_masks.iter().chain(h.compute_masks.iter()) {
            m.store(0, Ordering::SeqCst);
        }

        // Zero-allocation + timing window.
        let t0 = Instant::now();
        let scope = AllocScope::enter();
        for _ in 0..bench_blocks {
            h.graph
                .process_block(&[&in_l, &in_r], &mut [&mut out_l, &mut out_r], block_size)
                .unwrap();
        }
        let (audio_allocs, global_allocs) = scope.finish();
        let elapsed = t0.elapsed();
        let us_per_blk = (elapsed.as_secs_f64() * 1e6) / (bench_blocks as f64);

        assert_eq!(
            audio_allocs, 0,
            "{label}: process_block allocated on audio thread"
        );
        assert_eq!(
            global_allocs, 0,
            "{label}: process_block allocated on worker threads"
        );

        let peak = out_l
            .iter()
            .chain(out_r.iter())
            .fold(0.0f32, |a, &b| a.max(b.abs()));
        assert!(peak > 0.01, "{label}: output unexpectedly silent ({peak})");
        assert!(
            out_l.iter().chain(out_r.iter()).all(|x| x.is_finite()),
            "{label}: non-finite output detected"
        );

        if policy == ParallelPolicy::Sequential {
            seq_us = us_per_blk;
            ref_l = Some(out_l.clone());
            ref_r = Some(out_r.clone());
        } else {
            assert_zero_ulp(&format!("{label} L"), ref_l.as_ref().unwrap(), &out_l);
            assert_zero_ulp(&format!("{label} R"), ref_r.as_ref().unwrap(), &out_r);
        }

        let vcache_union = h
            .vcache_masks
            .iter()
            .fold(0u64, |acc, m| acc | m.load(Ordering::Acquire));
        let compute_union = h
            .compute_masks
            .iter()
            .fold(0u64, |acc, m| acc | m.load(Ordering::Acquire));
        let vcache_cpus = mask_to_cpus(vcache_union);
        let compute_cpus = mask_to_cpus(compute_union);

        let speedup = if seq_us > 0.0 {
            seq_us / us_per_blk
        } else {
            1.0
        };
        println!(
            "  {label:<17}: {us_per_blk:>8.2} us/blk | speedup={speedup:>5.2}x | allocs=({audio_allocs},{global_allocs}) | 0-ULP OK | vcache_cpus={vcache_cpus:?} | compute_cpus={compute_cpus:?}"
        );

        // On asymmetric dual-CCD Linux hardware, verify strict physical CCD isolation under HeterogeneousCcd!
        #[cfg(target_os = "linux")]
        if policy == ParallelPolicy::HeterogeneousCcd && topo.is_asymmetric_l3() {
            let pool = h.graph.parallel_pool().expect("hetero pool active");
            assert!(pool.is_heterogeneous_active());

            let ccd0_cores = &topo.ccds[0].physical_cores;
            let ccd1_cores = &topo.ccds[1].physical_cores;

            // Verify precomputed CCD buckets placed all 24 V-Cache nodes on CCD0 and all 12 compute nodes on CCD1.
            let buckets = h.graph.topo_level_ccd_buckets(0).unwrap();
            assert_eq!(
                buckets[0].len(),
                vcache_nodes,
                "CCD0 bucket must hold exactly all {vcache_nodes} V-Cache nodes"
            );
            assert_eq!(
                buckets[1].len(),
                compute_nodes,
                "CCD1 bucket must hold exactly all {compute_nodes} compute nodes"
            );

            assert!(!vcache_cpus.is_empty(), "expected observed V-Cache CPUs");
            assert!(!compute_cpus.is_empty(), "expected observed compute CPUs");

            for (idx, m) in h.vcache_masks.iter().enumerate() {
                let cpus = mask_to_cpus(m.load(Ordering::Acquire));
                assert!(!cpus.is_empty(), "vcache node {idx} recorded no CPU");
                for cpu in cpus {
                    assert!(
                        ccd0_cores.contains(&cpu),
                        "vcache node {idx} ran on CPU {cpu} outside CCD0 {ccd0_cores:?}"
                    );
                }
            }
            for (idx, m) in h.compute_masks.iter().enumerate() {
                let cpus = mask_to_cpus(m.load(Ordering::Acquire));
                assert!(!cpus.is_empty(), "compute node {idx} recorded no CPU");
                for cpu in cpus {
                    assert!(
                        ccd1_cores.contains(&cpu),
                        "compute node {idx} ran on CPU {cpu} outside CCD1 {ccd1_cores:?}"
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 3. Track 3 Zero-Alloc CrossfadeTable, PendingSlotUpdates & PackedPluginCallCtx
// ---------------------------------------------------------------------------

#[test]
fn crossfade_table_and_pending_slot_updates_are_zero_alloc_and_exact() {
    let _exclusive = EXCLUSIVE_GATE.write().unwrap_or_else(|e| e.into_inner());

    // Precompute once off-RT.
    let table = CrossfadeTable::new();
    assert_eq!(table.g_old[CROSSFADE_SAMPLES - 1], 0.0);
    assert_eq!(table.g_new[CROSSFADE_SAMPLES - 1], 1.0);
    for k in 0..CROSSFADE_SAMPLES {
        let energy = table.g_old[k] * table.g_old[k] + table.g_new[k] * table.g_new[k];
        assert!(
            (energy - 1.0).abs() < 1e-14,
            "equal-power conservation violated at k={k}: energy={energy}"
        );
    }

    let mut state = CrossfadeState::idle();
    let mut pending = PendingSlotUpdates::new();

    // Prepare audio buffers with intentional NaN / +Inf / -Inf faults to test sanitization.
    let mut old_l = [0.8f64; 32];
    let mut old_r = [-0.6f64; 32];
    let mut new_l = [0.2f64; 32];
    let mut new_r = [0.4f64; 32];
    old_l[2] = f64::NAN;
    old_r[4] = f64::INFINITY;
    new_l[6] = f64::NEG_INFINITY;
    new_r[18] = f64::NAN; // post-fade passthrough sample in block 3

    let mut out_l = [0.0f64; 32];
    let mut out_r = [0.0f64; 32];

    // Everything inside AllocScope must perform strictly 0 heap allocations!
    let scope = AllocScope::enter();

    state.begin(42);
    // Split blocks: 16 + 32 + 32 = 64 fade samples + 16 passthrough samples.
    let r1 = state.mix_crossfade_planar(&table, &old_l, &old_r, &new_l, &new_r, &mut out_l, &mut out_r, 16);
    assert_eq!(r1, None);
    assert_eq!(state.fade_pos(), 16);
    assert!(out_l[..16].iter().all(|v| v.is_finite()));
    assert!(out_r[..16].iter().all(|v| v.is_finite()));

    let r2 = state.mix_crossfade_planar(&table, &old_l, &old_r, &new_l, &new_r, &mut out_l, &mut out_r, 32);
    assert_eq!(r2, None);
    assert_eq!(state.fade_pos(), 48);
    assert!(out_l[..32].iter().all(|v| v.is_finite()));
    assert!(out_r[..32].iter().all(|v| v.is_finite()));

    let r3 = state.mix_crossfade_planar(&table, &old_l, &old_r, &new_l, &new_r, &mut out_l, &mut out_r, 32);
    assert_eq!(r3, Some(42));
    assert_eq!(state.fade_pos(), CROSSFADE_SAMPLES);
    assert!(!state.is_fading());
    assert!(out_l[..32].iter().all(|v| v.is_finite()));
    assert!(out_r[..32].iter().all(|v| v.is_finite()));
    // Exact endpoint at fade index 63 (sample 15 of block 3) & sanitized passthrough at sample 18.
    assert_eq!(out_l[15], 0.2);
    assert_eq!(out_r[15], 0.4);
    assert_eq!(out_l[18], 0.2);
    assert_eq!(out_r[18], 0.0); // sanitized from NaN!

    // Exercise 12-slot bitmask queue + O(1) drain inside the zero-alloc scope.
    for s in 0..PENDING_SLOT_COUNT {
        assert!(pending.queue(s, (s as f64) * 0.1));
    }
    assert!(!pending.queue(PENDING_SLOT_COUNT, 9.9));
    assert_eq!(pending.mask(), PENDING_SLOT_MASK);
    assert_eq!(pending.pending_count(), PENDING_SLOT_COUNT);

    let mut drained_slots = [usize::MAX; PENDING_SLOT_COUNT];
    let mut drained_vals = [0.0f64; PENDING_SLOT_COUNT];
    let mut cursor = 0usize;
    let n_drained = pending.drain(|slot, val| {
        drained_slots[cursor] = slot;
        drained_vals[cursor] = val;
        cursor += 1;
    });
    assert_eq!(n_drained, PENDING_SLOT_COUNT);
    assert!(pending.is_empty());

    // Build packed C-ABI call context with zero heap allocations.
    let ctx = PackedPluginCallCtx::from_planar_slices(
        core::ptr::null_mut(),
        &old_l,
        &old_r,
        &mut out_l,
        &mut out_r,
        32,
    );
    assert!(ctx.is_valid());
    assert_eq!(ctx.frames, 32);

    let (thread_allocs, global_allocs) = scope.finish();
    assert_eq!(thread_allocs, 0, "RT crossfade/pending/ctx allocated on thread");
    assert_eq!(global_allocs, 0, "RT crossfade/pending/ctx allocated globally");

    for s in 0..PENDING_SLOT_COUNT {
        assert_eq!(drained_slots[s], s);
        assert!((drained_vals[s] - (s as f64) * 0.1).abs() < 1e-12);
    }
}
