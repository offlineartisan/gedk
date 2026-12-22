//! Integration, topology, 0-ULP parity, zero-allocation, and multi-core scaling tests
//! for CCD-pinned parallel `HostGraph` execution.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use gedk_fx_host::{
    AudioDagPool, AudioPortInfo, CpuTopology, HostError, HostEvent, HostGraph, MultiBusProcessor,
    ParallelConfig, ParallelPolicy, PluginOutEvent, TransportInfo,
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

/// Coordinates exclusive tests (zero-alloc check & scaling benchmark) against concurrent test threads.
static EXCLUSIVE_GATE: RwLock<()> = RwLock::new(());

struct ParallelCountingAlloc;

unsafe impl GlobalAlloc for ParallelCountingAlloc {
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
static GLOBAL: ParallelCountingAlloc = ParallelCountingAlloc;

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
// Deterministic stateful DSP test nodes (zero allocations in `process_buses`)
// ---------------------------------------------------------------------------

fn stereo_ports(in_buses: usize, out_buses: usize) -> (Vec<AudioPortInfo>, Vec<AudioPortInfo>) {
    let ins = (0..in_buses)
        .map(|i| AudioPortInfo {
            index: i as u32,
            name: if i == 0 {
                "Main In".to_string()
            } else {
                format!("Sidechain {i}")
            },
            channel_count: 2,
            is_main: i == 0,
        })
        .collect();
    let outs = (0..out_buses)
        .map(|i| AudioPortInfo {
            index: i as u32,
            name: format!("Out {i}"),
            channel_count: 2,
            is_main: i == 0,
        })
        .collect();
    (ins, outs)
}

/// Stateful stereo resonant comb + biquad + waveshaper DSP node responding to sidechain,
/// mid-block `HostEvent`s, and shared `TransportInfo`.
struct StatefulDspBranch {
    in_buses: Vec<AudioPortInfo>,
    out_buses: Vec<AudioPortInfo>,
    delay_l: Vec<f32>,
    delay_r: Vec<f32>,
    write_pos: usize,
    z1_l: f32,
    z2_l: f32,
    z1_r: f32,
    z2_r: f32,
    gain: f32,
    feedback: f32,
    drive: f32,
    note_bias: f32,
    has_sidechain: bool,
}

impl StatefulDspBranch {
    fn new(seed: usize, has_sidechain: bool) -> Self {
        let (in_buses, out_buses) = stereo_ports(if has_sidechain { 2 } else { 1 }, 1);
        let delay_len = 64 + (seed % 7) * 19;
        Self {
            in_buses,
            out_buses,
            delay_l: vec![0.0; delay_len],
            delay_r: vec![0.0; delay_len],
            write_pos: 0,
            z1_l: 0.0,
            z2_l: 0.0,
            z1_r: 0.0,
            z2_r: 0.0,
            gain: 0.35 + 0.05 * (seed as f32),
            feedback: 0.42 + 0.03 * ((seed % 5) as f32),
            drive: 1.15 + 0.1 * ((seed % 4) as f32),
            note_bias: 0.0,
            has_sidechain,
        }
    }
}

impl MultiBusProcessor for StatefulDspBranch {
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
        in_events: &[HostEvent],
        _out_events: &mut [PluginOutEvent],
        transport: Option<&TransportInfo>,
    ) -> Result<usize, HostError> {
        let main = inputs.first().copied().unwrap_or(&[]);
        let sc = if self.has_sidechain {
            inputs.get(1).copied().unwrap_or(&[])
        } else {
            &[]
        };
        let Some(out) = outputs.first_mut() else {
            return Ok(0);
        };
        let transport_mod = transport
            .map(|t| 1.0 + 0.02 * (t.beat_position as f32).sin())
            .unwrap_or(1.0);
        let dlen = self.delay_l.len();

        let mut ev_cursor = 0usize;
        for i in 0..frames {
            while ev_cursor < in_events.len() && (in_events[ev_cursor].sample_offset() as usize) <= i
            {
                match in_events[ev_cursor] {
                    HostEvent::ParamValue { value, .. } => {
                        self.gain = (value as f32).clamp(0.05, 2.0);
                    }
                    HostEvent::NoteOn { key, velocity, .. } => {
                        self.note_bias = (f32::from(key) * 0.001) * velocity;
                    }
                    HostEvent::NoteOff { .. } => {
                        self.note_bias = 0.0;
                    }
                    HostEvent::MidiCc { value, .. } => {
                        self.drive = 0.8 + value * 1.2;
                    }
                    _ => {}
                }
                ev_cursor += 1;
            }

            let in_l = main.first().and_then(|s| s.get(i)).copied().unwrap_or(0.0);
            let in_r = main.get(1).and_then(|s| s.get(i)).copied().unwrap_or(in_l);
            let sc_key = if self.has_sidechain {
                let sl = sc.first().and_then(|s| s.get(i)).copied().unwrap_or(0.0);
                let sr = sc.get(1).and_then(|s| s.get(i)).copied().unwrap_or(sl);
                (1.0 - 0.5 * (sl.abs() + sr.abs())).clamp(0.1, 1.0)
            } else {
                1.0
            };

            let read_pos = (self.write_pos + 1) % dlen;
            let dl = self.delay_l[read_pos];
            let dr = self.delay_r[read_pos];

            let xl = (in_l + self.note_bias) * self.gain * transport_mod + dl * self.feedback;
            let xr = (in_r - self.note_bias) * self.gain * transport_mod + dr * self.feedback;

            // Simple deterministic 2-pole filter + cubic soft clipper.
            let yl = 0.25 * xl + 0.5 * self.z1_l + 0.25 * self.z2_l;
            self.z2_l = self.z1_l;
            self.z1_l = xl;

            let yr = 0.25 * xr + 0.5 * self.z1_r + 0.25 * self.z2_r;
            self.z2_r = self.z1_r;
            self.z1_r = xr;

            let sat_l = (yl * self.drive).clamp(-1.5, 1.5);
            let sat_r = (yr * self.drive).clamp(-1.5, 1.5);
            let nl_l = (sat_l - (sat_l * sat_l * sat_l) * (1.0 / 6.75)) * sc_key;
            let nl_r = (sat_r - (sat_r * sat_r * sat_r) * (1.0 / 6.75)) * sc_key;

            self.delay_l[self.write_pos] = nl_l;
            self.delay_r[self.write_pos] = nl_r;
            self.write_pos = read_pos;

            if let Some(ch0) = out.first_mut() {
                ch0[i] = nl_l;
            }
            if let Some(ch1) = out.get_mut(1) {
                ch1[i] = nl_r;
            }
        }
        Ok(0)
    }
}

/// Deterministic sidechain envelope/LFO generator node (0 input buses, 1 stereo output bus).
struct SidechainKeyNode {
    out_buses: Vec<AudioPortInfo>,
    phase: f32,
    phase_inc: f32,
}

impl SidechainKeyNode {
    fn new(freq_hz: f32, sample_rate: f32) -> Self {
        let (_, out_buses) = stereo_ports(0, 1);
        Self {
            out_buses,
            phase: 0.0,
            phase_inc: (2.0 * std::f32::consts::PI * freq_hz) / sample_rate,
        }
    }
}

impl MultiBusProcessor for SidechainKeyNode {
    fn input_buses(&self) -> &[AudioPortInfo] {
        &[]
    }

    fn output_buses(&self) -> &[AudioPortInfo] {
        &self.out_buses
    }

    fn process_buses(
        &mut self,
        _inputs: &[&[&[f32]]],
        outputs: &mut [&mut [&mut [f32]]],
        frames: usize,
        _in_events: &[HostEvent],
        _out_events: &mut [PluginOutEvent],
        _transport: Option<&TransportInfo>,
    ) -> Result<usize, HostError> {
        let Some(out) = outputs.first_mut() else {
            return Ok(0);
        };
        for i in 0..frames {
            let v = 0.5 + 0.4 * self.phase.sin();
            self.phase += self.phase_inc;
            if self.phase >= 2.0 * std::f32::consts::PI {
                self.phase -= 2.0 * std::f32::consts::PI;
            }
            for ch in out.iter_mut() {
                ch[i] = v;
            }
        }
        Ok(0)
    }
}

/// Summing master bus that scales and soft-limits mixed upstream inputs.
struct SummingMasterBus {
    in_buses: Vec<AudioPortInfo>,
    out_buses: Vec<AudioPortInfo>,
    trim: f32,
}

impl SummingMasterBus {
    fn new(trim: f32) -> Self {
        let (in_buses, out_buses) = stereo_ports(1, 1);
        Self {
            in_buses,
            out_buses,
            trim,
        }
    }
}

impl MultiBusProcessor for SummingMasterBus {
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
                    let x = src[i] * self.trim;
                    dst[i] = x / (1.0 + x.abs() * 0.125);
                }
            }
        }
        Ok(0)
    }
}

/// Heavy zero-alloc multi-voice stereo Karplus-Strong + biquad DSP node for multi-core scaling tests.
struct HeavySynthBankNode {
    in_buses: Vec<AudioPortInfo>,
    out_buses: Vec<AudioPortInfo>,
    voices: usize,
    ring_len: usize,
    rings_l: Vec<f32>,
    rings_r: Vec<f32>,
    z1_l: Vec<f32>,
    z1_r: Vec<f32>,
    z2_l: Vec<f32>,
    z2_r: Vec<f32>,
    write_pos: usize,
    seed_gain: f32,
}

impl HeavySynthBankNode {
    fn new(seed: usize, voices: usize) -> Self {
        let (in_buses, out_buses) = stereo_ports(1, 1);
        let ring_len = 512usize; // power-of-two mask
        let mut rings_l = vec![0.0f32; voices * ring_len];
        let mut rings_r = vec![0.0f32; voices * ring_len];
        for v in 0..voices {
            for k in 0..ring_len {
                let phase = ((seed * 31 + v * 17 + k) as f32) * 0.037;
                rings_l[v * ring_len + k] = phase.sin() * 0.05;
                rings_r[v * ring_len + k] = phase.cos() * 0.05;
            }
        }
        Self {
            in_buses,
            out_buses,
            voices,
            ring_len,
            rings_l,
            rings_r,
            z1_l: vec![0.0; voices],
            z1_r: vec![0.0; voices],
            z2_l: vec![0.0; voices],
            z2_r: vec![0.0; voices],
            write_pos: 0,
            seed_gain: 0.75 + 0.04 * (seed as f32),
        }
    }
}

impl MultiBusProcessor for HeavySynthBankNode {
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
        let mask = self.ring_len - 1;
        let inv_voices = 1.0 / (self.voices as f32);

        let (out_l, out_r) = {
            let (first, rest) = out_bus.split_at_mut(1);
            (&mut first[0], &mut rest[0])
        };

        out_l[..frames].fill(0.0);
        out_r[..frames].fill(0.0);

        let mut wp = self.write_pos;
        for v in 0..self.voices {
            let base = v * self.ring_len;
            let tap = 37 + ((v * 13) & 255);
            let damp = 0.492 + 0.0002 * (v as f32);
            let mut z1l = self.z1_l[v];
            let mut z2l = self.z2_l[v];
            let mut z1r = self.z1_r[v];
            let mut z2r = self.z2_r[v];
            let rl = &mut self.rings_l[base..base + self.ring_len];
            let rr = &mut self.rings_r[base..base + self.ring_len];

            let mut cur_wp = wp;
            for i in 0..frames {
                let r1 = (cur_wp + self.ring_len - tap) & mask;
                let r2 = (r1 + self.ring_len - 1) & mask;

                let kl = (rl[r1] + rl[r2]) * damp + in_l[i] * 0.08 * self.seed_gain;
                let kr = (rr[r1] + rr[r2]) * damp + in_r[i] * 0.08 * self.seed_gain;

                // 2-pole resonant filter + bounded cubic soft-clipper per voice.
                let fl = (0.22 * kl + 0.56 * z1l + 0.22 * z2l).clamp(-1.5, 1.5);
                z2l = z1l;
                z1l = kl.clamp(-2.0, 2.0);
                let sl = fl - (fl * fl * fl) * (1.0 / 6.75);

                let fr = (0.22 * kr + 0.56 * z1r + 0.22 * z2r).clamp(-1.5, 1.5);
                z2r = z1r;
                z1r = kr.clamp(-2.0, 2.0);
                let sr = fr - (fr * fr * fr) * (1.0 / 6.75);

                rl[cur_wp] = sl;
                rr[cur_wp] = sr;
                out_l[i] += sl * inv_voices;
                out_r[i] += sr * inv_voices;
                cur_wp = (cur_wp + 1) & mask;
            }
            self.z1_l[v] = z1l;
            self.z2_l[v] = z2l;
            self.z1_r[v] = z1r;
            self.z2_r[v] = z2r;
        }
        wp = (wp + frames) & mask;
        self.write_pos = wp;
        Ok(0)
    }
}

struct FailingNode {
    in_buses: Vec<AudioPortInfo>,
    out_buses: Vec<AudioPortInfo>,
    label: &'static str,
}

impl FailingNode {
    fn new(label: &'static str) -> Self {
        let (in_buses, out_buses) = stereo_ports(1, 1);
        Self {
            in_buses,
            out_buses,
            label,
        }
    }
}

impl MultiBusProcessor for FailingNode {
    fn input_buses(&self) -> &[AudioPortInfo] {
        &self.in_buses
    }

    fn output_buses(&self) -> &[AudioPortInfo] {
        &self.out_buses
    }

    fn process_buses(
        &mut self,
        _inputs: &[&[&[f32]]],
        _outputs: &mut [&mut [&mut [f32]]],
        _frames: usize,
        _in_events: &[HostEvent],
        _out_events: &mut [PluginOutEvent],
        _transport: Option<&TransportInfo>,
    ) -> Result<usize, HostError> {
        Err(HostError::ProcessFailed(self.label.to_string()))
    }
}

fn make_stereo_signal(len: usize) -> (Vec<f32>, Vec<f32>) {
    let mut l = Vec::with_capacity(len);
    let mut r = Vec::with_capacity(len);
    for i in 0..len {
        let t = i as f32 / 48_000.0;
        l.push(0.45 * (2.0 * std::f32::consts::PI * 220.0 * t).sin() + 0.15 * (t * 811.0).cos());
        r.push(0.40 * (2.0 * std::f32::consts::PI * 330.0 * t).cos() - 0.12 * (t * 547.0).sin());
    }
    (l, r)
}

/// Builds a rich multi-stage parallel DAG:
/// - 2 sidechain key sources (level 0)
/// - 8 parallel 2-stage stateful DSP chains (`stage1_i -> stage2_i`, with sidechain taps on stage1)
/// - 1 summing master bus (final level)
fn build_complex_parity_graph(
    max_block_size: usize,
    policy: ParallelPolicy,
) -> (HostGraph, Vec<gedk_fx_host::NodeId>) {
    let mut g = HostGraph::new(48_000.0, max_block_size);
    let sc0 = g.add_node(Box::new(SidechainKeyNode::new(3.5, 48_000.0)));
    let sc1 = g.add_node(Box::new(SidechainKeyNode::new(5.25, 48_000.0)));

    let mut stage1_nodes = Vec::with_capacity(8);
    let mut stage2_nodes = Vec::with_capacity(8);
    for i in 0..8 {
        let s1 = g.add_node(Box::new(StatefulDspBranch::new(i, true)));
        let s2 = g.add_node(Box::new(StatefulDspBranch::new(i + 16, false)));
        g.set_graph_input(s1, 0).unwrap();
        g.connect_sidechain(if i < 4 { sc0 } else { sc1 }, 0, s1, 1)
            .unwrap();
        g.connect(s1, 0, s2, 0).unwrap();
        stage1_nodes.push(s1);
        stage2_nodes.push(s2);
    }

    let master = g.add_node(Box::new(SummingMasterBus::new(0.18)));
    for &s2 in &stage2_nodes {
        g.connect(s2, 0, master, 0).unwrap();
    }
    g.set_graph_output(master, 0).unwrap();

    g.set_transport(TransportInfo {
        tempo: 124.0,
        playing: true,
        recording: false,
        looping: true,
        position_samples: 0,
        position_seconds: 0.0,
        beat_position: 0.0,
        bar_start_beat: 0.0,
        time_sig_num: 4,
        time_sig_denom: 4,
        loop_start_beats: 0.0,
        loop_end_beats: 16.0,
    });

    if policy != ParallelPolicy::Sequential {
        g.enable_parallel(ParallelConfig {
            policy,
            max_threads: None,
            spin_iters: 65_536,
        });
    }
    g.prepare(48_000.0, max_block_size);
    (g, stage1_nodes)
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
// 1. CPU Topology & Physical Core Pinning Tests
// ---------------------------------------------------------------------------

#[test]
fn detects_physical_cpu_topology_with_zero_smt_siblings_and_l3_priority() {
    let _shared = EXCLUSIVE_GATE.read().unwrap_or_else(|e| e.into_inner());
    let topo = CpuTopology::detect();

    println!(
        "Detected CpuTopology: logical_cpus={}, physical_cores={}, ccd_count={}",
        topo.logical_cpus,
        topo.physical_core_count(),
        topo.ccd_count()
    );
    for ccd in &topo.ccds {
        println!(
            "  CCD{}: {} physical cores {:?}, L3 = {} MiB ({} bytes)",
            ccd.id,
            ccd.physical_cores.len(),
            ccd.physical_cores,
            ccd.l3_size_mib(),
            ccd.l3_size_bytes
        );
    }

    assert!(topo.ccd_count() >= 1);
    assert!(topo.physical_core_count() >= 1);
    assert!(topo.physical_core_count() <= topo.logical_cpus);

    // CCDs must be ordered by L3 cache size descending.
    for pair in topo.ccds.windows(2) {
        assert!(
            pair[0].l3_size_bytes >= pair[1].l3_size_bytes,
            "CCDs not sorted by L3 descending: {:?}",
            topo.ccds
        );
    }

    // All selected physical core IDs across all CCDs must be strictly unique.
    let all_cores = topo.all_physical_cores();
    let mut sorted = all_cores.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(all_cores.len(), sorted.len(), "duplicate physical core IDs");

    // Verify exact Ryzen 9 7900X3D topology when running on our 24-thread dual-CCD Linux host.
    #[cfg(target_os = "linux")]
    if topo.logical_cpus == 24 && topo.ccd_count() == 2 {
        assert_eq!(
            topo.physical_core_count(),
            12,
            "must select strictly 12 physical cores (0 SMT siblings)"
        );
        assert_eq!(topo.ccds[0].physical_cores, vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(
            topo.ccds[0].l3_size_mib(),
            96,
            "CCD0 must be the 96 MiB 3D V-Cache CCD"
        );
        assert_eq!(topo.ccds[1].physical_cores, vec![6, 7, 8, 9, 10, 11]);
        assert_eq!(
            topo.ccds[1].l3_size_mib(),
            32,
            "CCD1 must be the 32 MiB standard L3 CCD"
        );
    }

    // Verify AudioDagPool never spawns SMT siblings even if max_threads > physical_core_count,
    // pins workers cleanly on Linux, and exits cleanly on Drop.
    let pool = AudioDagPool::new(ParallelConfig::strict_ccd().with_max_threads(64));
    assert_eq!(pool.worker_count(), topo.physical_core_count());
    assert_eq!(pool.active_ccd_count(), topo.ccd_count());
    #[cfg(target_os = "linux")]
    assert_eq!(
        pool.pinned_worker_count(),
        pool.worker_count(),
        "every worker (including caller) must verify sched_setaffinity pinning"
    );
    drop(pool);
}

// ---------------------------------------------------------------------------
// 2. 0-ULP Bit-Exact Parity Across All Policies, Sidechains, Events & Splits
// ---------------------------------------------------------------------------

#[test]
fn parallel_policies_are_zero_ulp_bit_identical_to_sequential() {
    let _shared = EXCLUSIVE_GATE.read().unwrap_or_else(|e| e.into_inner());

    // Intentionally pick frames > max_block_size (350 = 128 + 128 + 94) to test multi-chunk splitting!
    let max_block = 128usize;
    let total_frames = 350usize;
    let (in_l, in_r) = make_stereo_signal(total_frames);

    let policies = [
        ParallelPolicy::Sequential,
        ParallelPolicy::SingleCcd0,
        ParallelPolicy::SingleCcd1,
        ParallelPolicy::StrictCcd,
    ];

    let mut outputs_by_policy: Vec<(ParallelPolicy, Vec<f32>, Vec<f32>, TransportInfo)> =
        Vec::new();

    for policy in policies {
        let (mut graph, stage1_nodes) = build_complex_parity_graph(max_block, policy);
        assert_eq!(
            graph.topo_levels().len(),
            4,
            "expected 4 topological levels: sidechains -> stage1(8) -> stage2(8) -> master"
        );

        let mut acc_l = Vec::new();
        let mut acc_r = Vec::new();
        let mut out_l = vec![0.0f32; total_frames];
        let mut out_r = vec![0.0f32; total_frames];

        for block_idx in 0..6 {
            // Queue mid-block parameter, note, and CC events on distinct branches!
            for (bi, &nid) in stage1_nodes.iter().enumerate() {
                graph
                    .send_event(
                        nid,
                        HostEvent::ParamValue {
                            param_id: 1,
                            value: 0.4 + 0.08 * ((block_idx + bi) % 6) as f64,
                            sample_offset: ((bi * 13 + block_idx * 7) % max_block) as u32,
                        },
                    )
                    .unwrap();
                if block_idx % 2 == 0 {
                    graph
                        .send_event(
                            nid,
                            HostEvent::NoteOn {
                                channel: 0,
                                key: (48 + bi * 3) as u8,
                                velocity: 0.85,
                                sample_offset: ((bi * 9) % max_block) as u32,
                            },
                        )
                        .unwrap();
                } else {
                    graph
                        .send_event(
                            nid,
                            HostEvent::MidiCc {
                                channel: 0,
                                cc: 74,
                                value: 0.25 + 0.1 * (bi as f32 / 8.0),
                                sample_offset: ((bi * 11) % max_block) as u32,
                            },
                        )
                        .unwrap();
                }
            }

            graph
                .process_block(&[&in_l, &in_r], &mut [&mut out_l, &mut out_r], total_frames)
                .expect("process_block failed");
            acc_l.extend_from_slice(&out_l);
            acc_r.extend_from_slice(&out_r);
        }

        let peak = acc_l
            .iter()
            .chain(acc_r.iter())
            .fold(0.0f32, |a, &b| a.max(b.abs()));
        assert!(peak > 0.05, "{policy:?} output unexpectedly silent: {peak}");

        let final_transport = *graph.transport();
        graph.disable_parallel();
        assert!(!graph.is_parallel_enabled());

        outputs_by_policy.push((policy, acc_l, acc_r, final_transport));
    }

    let (_, ref ref_l, ref ref_r, ref_transport) = outputs_by_policy[0];
    for (policy, out_l, out_r, transport) in &outputs_by_policy[1..] {
        assert_zero_ulp(&format!("{policy:?} L"), ref_l, out_l);
        assert_zero_ulp(&format!("{policy:?} R"), ref_r, out_r);
        assert_eq!(
            *transport, ref_transport,
            "{policy:?} final transport diverged from Sequential"
        );
    }
}

#[test]
fn parallel_error_propagation_is_deterministic() {
    let _shared = EXCLUSIVE_GATE.read().unwrap_or_else(|e| e.into_inner());

    let mut graph = HostGraph::new(48_000.0, 64);
    let ok0 = graph.add_node(Box::new(StatefulDspBranch::new(0, false)));
    let fail_a = graph.add_node(Box::new(FailingNode::new("fail_a")));
    let fail_b = graph.add_node(Box::new(FailingNode::new("fail_b")));
    let master = graph.add_node(Box::new(SummingMasterBus::new(0.5)));

    for n in [ok0, fail_a, fail_b] {
        graph.set_graph_input(n, 0).unwrap();
        graph.connect(n, 0, master, 0).unwrap();
    }
    graph.set_graph_output(master, 0).unwrap();
    graph.enable_parallel(ParallelConfig::strict_ccd());
    graph.prepare(48_000.0, 64);

    let in_l = [0.25f32; 64];
    let in_r = [-0.25f32; 64];
    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];

    let err = graph
        .process_block(&[&in_l, &in_r], &mut [&mut out_l, &mut out_r], 64)
        .expect_err("failing parallel node must return Err");
    assert!(
        err.to_string().contains("fail_a"),
        "expected deterministic first-node error 'fail_a', got: {err}"
    );
}

#[test]
fn strict_ccd_enforces_zero_cross_ccd_execution_and_hybrid_park_wakeup() {
    let _shared = EXCLUSIVE_GATE.read().unwrap_or_else(|e| e.into_inner());
    let topo = CpuTopology::detect();

    struct CpuRecorderNode {
        in_buses: Vec<AudioPortInfo>,
        out_buses: Vec<AudioPortInfo>,
        observed_cpus: std::sync::Arc<std::sync::Mutex<Vec<usize>>>,
    }

    impl CpuRecorderNode {
        fn new(observed_cpus: std::sync::Arc<std::sync::Mutex<Vec<usize>>>) -> Self {
            let (in_buses, out_buses) = stereo_ports(1, 1);
            Self {
                in_buses,
                out_buses,
                observed_cpus,
            }
        }
    }

    impl MultiBusProcessor for CpuRecorderNode {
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
            if let Some(cpu) = gedk_fx_host::scheduler::current_cpu() {
                self.observed_cpus.lock().unwrap().push(cpu);
            }
            if let (Some(in_b), Some(out_b)) = (inputs.first(), outputs.first_mut()) {
                for (dst, src) in out_b.iter_mut().zip(in_b.iter()) {
                    dst[..frames].copy_from_slice(&src[..frames]);
                }
            }
            Ok(0)
        }
    }

    // Build 8 two-stage chains (a_i -> b_i -> master) with small spin_iters so we also exercise
    // hybrid condvar park + wakeup across idle pauses with zero deadlocks.
    let mut graph = HostGraph::new(48_000.0, 64);
    let mut stage1_recorders = Vec::new();
    let mut stage2_recorders = Vec::new();
    let mut stage2_ids = Vec::new();

    for _ in 0..8 {
        let r1 = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let r2 = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let n1 = graph.add_node(Box::new(CpuRecorderNode::new(r1.clone())));
        let n2 = graph.add_node(Box::new(CpuRecorderNode::new(r2.clone())));
        graph.set_graph_input(n1, 0).unwrap();
        graph.connect(n1, 0, n2, 0).unwrap();
        stage1_recorders.push(r1);
        stage2_recorders.push(r2);
        stage2_ids.push(n2);
    }
    let master = graph.add_node(Box::new(SummingMasterBus::new(0.125)));
    for n2 in stage2_ids {
        graph.connect(n2, 0, master, 0).unwrap();
    }
    graph.set_graph_output(master, 0).unwrap();
    graph.enable_parallel(ParallelConfig::strict_ccd().with_spin_iters(64));
    graph.prepare(48_000.0, 64);

    let in_l = [0.5f32; 64];
    let in_r = [-0.5f32; 64];
    let mut out_l = [0.0f32; 64];
    let mut out_r = [0.0f32; 64];

    // Run blocks before and after an idle sleep to force hybrid backoff parking + clean wakeup.
    for _ in 0..4 {
        graph
            .process_block(&[&in_l, &in_r], &mut [&mut out_l, &mut out_r], 64)
            .unwrap();
    }
    std::thread::sleep(std::time::Duration::from_millis(5));
    for _ in 0..4 {
        graph
            .process_block(&[&in_l, &in_r], &mut [&mut out_l, &mut out_r], 64)
            .unwrap();
    }

    #[cfg(target_os = "linux")]
    if topo.ccd_count() == 2 {
        let ccd0_cores = &topo.ccds[0].physical_cores;
        let ccd1_cores = &topo.ccds[1].physical_cores;
        for i in 0..8 {
            let expected = if i < 4 { ccd0_cores } else { ccd1_cores };
            let seen1 = stage1_recorders[i].lock().unwrap();
            let seen2 = stage2_recorders[i].lock().unwrap();
            assert_eq!(seen1.len(), 8);
            assert_eq!(seen2.len(), 8);
            for &cpu in seen1.iter().chain(seen2.iter()) {
                assert!(
                    expected.contains(&cpu),
                    "branch {i} executed on CPU {cpu} outside its home CCD {expected:?}"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 3. Strict Zero-Allocation Verification (Audio Thread + All Worker Threads)
// ---------------------------------------------------------------------------

#[test]
fn parallel_host_graph_process_block_performs_zero_heap_allocations() {
    // Hold exclusive gate so no concurrent test allocates while we inspect GLOBAL_ALLOC_COUNT.
    let _exclusive = EXCLUSIVE_GATE.write().unwrap_or_else(|e| e.into_inner());

    let block_size = 128usize;
    let (in_l, in_r) = make_stereo_signal(block_size);
    let mut out_l = vec![0.0f32; block_size];
    let mut out_r = vec![0.0f32; block_size];

    for policy in [ParallelPolicy::SingleCcd0, ParallelPolicy::StrictCcd] {
        // Use 16 parallel nodes (> 6 cores/CCD) so both static slots AND dynamic intra-CCD
        // overflow claiming are exercised inside the zero-allocation window!
        let mut graph = HostGraph::new(48_000.0, block_size);
        let mut branches = Vec::with_capacity(16);
        for i in 0..16 {
            let b = graph.add_node(Box::new(StatefulDspBranch::new(i, false)));
            graph.set_graph_input(b, 0).unwrap();
            branches.push(b);
        }
        let master = graph.add_node(Box::new(SummingMasterBus::new(0.1)));
        for &b in &branches {
            graph.connect(b, 0, master, 0).unwrap();
        }
        graph.set_graph_output(master, 0).unwrap();

        graph.enable_parallel(ParallelConfig {
            policy,
            max_threads: None,
            spin_iters: 131_072,
        });
        graph.prepare(48_000.0, block_size);

        // Warm up one block to ensure all workers are spun up and active.
        graph
            .process_block(
                &[&in_l, &in_r],
                &mut [&mut out_l, &mut out_r],
                block_size,
            )
            .unwrap();

        let scope = AllocScope::enter();
        for _ in 0..32 {
            graph
                .process_block(
                    &[&in_l, &in_r],
                    &mut [&mut out_l, &mut out_r],
                    block_size,
                )
                .unwrap();
        }
        let (audio_thread_allocs, total_global_allocs) = scope.finish();

        assert_eq!(
            audio_thread_allocs, 0,
            "{policy:?}: HostGraph::process_block allocated on the audio thread"
        );
        assert_eq!(
            total_global_allocs, 0,
            "{policy:?}: HostGraph::process_block allocated across worker threads"
        );
    }
}

// ---------------------------------------------------------------------------
// 4. Real Multi-Core Scaling Benchmark (8 Heavy Parallel DSP Nodes)
// ---------------------------------------------------------------------------

#[test]
fn parallel_host_graph_multicore_scaling_benchmark() {
    let _exclusive = EXCLUSIVE_GATE.write().unwrap_or_else(|e| e.into_inner());

    let topo = CpuTopology::detect();
    let num_branches = 8usize;
    let voices_per_branch = if cfg!(debug_assertions) { 8 } else { 32 };
    let warmup_blocks = if cfg!(debug_assertions) { 4 } else { 16 };
    let bench_blocks = if cfg!(debug_assertions) { 16 } else { 128 };

    println!(
        "\n=== HostGraph Multi-Core Scaling ({} branches x {} stereo voices, {} blocks, profile={}) ===",
        num_branches,
        voices_per_branch,
        bench_blocks,
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
    );

    for block_size in [512usize, 1024usize] {
        let (in_l, in_r) = make_stereo_signal(block_size);

        let configs = [
            ("1T Sequential", ParallelConfig::sequential()),
            (
                "6T SingleCcd0",
                ParallelConfig::single_ccd0().with_spin_iters(262_144),
            ),
            (
                "12T StrictCcd",
                ParallelConfig::strict_ccd().with_spin_iters(262_144),
            ),
        ];

        let mut ref_out_l: Option<Vec<f32>> = None;
        let mut ref_out_r: Option<Vec<f32>> = None;
        let mut seq_us_per_blk = 0.0f64;
        let mut strict_us_per_blk = 0.0f64;

        println!("\n--- block_size = {block_size} ---");
        for (label, cfg) in configs {
            let mut graph = HostGraph::new(48_000.0, block_size);
            let mut branches = Vec::with_capacity(num_branches);
            for i in 0..num_branches {
                let n = graph.add_node(Box::new(HeavySynthBankNode::new(i, voices_per_branch)));
                graph.set_graph_input(n, 0).unwrap();
                branches.push(n);
            }
            let master = graph.add_node(Box::new(SummingMasterBus::new(0.25)));
            for &b in &branches {
                graph.connect(b, 0, master, 0).unwrap();
            }
            graph.set_graph_output(master, 0).unwrap();

            if cfg.policy != ParallelPolicy::Sequential {
                graph.enable_parallel(cfg);
            }
            graph.prepare(48_000.0, block_size);

            let active_threads = graph
                .parallel_pool()
                .map(|p| p.worker_count())
                .unwrap_or(1);

            let mut out_l = vec![0.0f32; block_size];
            let mut out_r = vec![0.0f32; block_size];

            for _ in 0..warmup_blocks {
                graph
                    .process_block(
                        &[&in_l, &in_r],
                        &mut [&mut out_l, &mut out_r],
                        block_size,
                    )
                    .unwrap();
            }

            let t0 = Instant::now();
            for _ in 0..bench_blocks {
                graph
                    .process_block(
                        &[&in_l, &in_r],
                        &mut [&mut out_l, &mut out_r],
                        block_size,
                    )
                    .unwrap();
            }
            let elapsed = t0.elapsed();
            let us_per_blk = (elapsed.as_secs_f64() * 1e6) / (bench_blocks as f64);
            assert!(
                out_l.iter().chain(out_r.iter()).all(|x| x.is_finite()),
                "bench bs={block_size} {label}: non-finite output detected"
            );

            if cfg.policy == ParallelPolicy::Sequential {
                seq_us_per_blk = us_per_blk;
                ref_out_l = Some(out_l.clone());
                ref_out_r = Some(out_r.clone());
            } else {
                assert_zero_ulp(
                    &format!("bench bs={block_size} {label} L"),
                    ref_out_l.as_ref().unwrap(),
                    &out_l,
                );
                assert_zero_ulp(
                    &format!("bench bs={block_size} {label} R"),
                    ref_out_r.as_ref().unwrap(),
                    &out_r,
                );
                if cfg.policy == ParallelPolicy::StrictCcd {
                    strict_us_per_blk = us_per_blk;
                }
            }

            let speedup = if seq_us_per_blk > 0.0 {
                seq_us_per_blk / us_per_blk
            } else {
                1.0
            };
            let rt_budget_us = (block_size as f64 / 48_000.0) * 1e6;
            let x_realtime = rt_budget_us / us_per_blk;

            println!(
                "  {label:<15} (threads={active_threads:>2}): {us_per_blk:>8.2} us/blk | speedup = {speedup:>5.2}x | {x_realtime:>7.1}x RT | 0-ULP OK"
            );
        }

        // In release builds on multi-core hosts, optionally enforce a strict speedup floor when
        // running on an idle machine (`GEDK_STRICT_BENCH_ASSERT=1`) without flaking under noisy-neighbor load.
        if !cfg!(debug_assertions) && topo.physical_core_count() >= 4 {
            let speedup = seq_us_per_blk / strict_us_per_blk;
            if std::env::var_os("GEDK_STRICT_BENCH_ASSERT").is_some() {
                assert!(
                    speedup >= 2.0,
                    "expected StrictCcd speedup >= 2.0x at bs={block_size}, got {speedup:.2}x"
                );
            } else if speedup < 2.0 {
                eprintln!(
                    "  [note] StrictCcd speedup at bs={block_size} was {speedup:.2}x (host CPU contention; set GEDK_STRICT_BENCH_ASSERT=1 to enforce >= 2.0x)"
                );
            }
        }
    }

    // Measure raw spin-wait barrier floor (6T SingleCcd0 & 12T StrictCcd) on minimal dispatches.
    let barrier_iters = if cfg!(debug_assertions) { 500 } else { 10_000 };
    for (label, cfg, buckets) in [
        (
            "6T SingleCcd0 spin-barrier",
            ParallelConfig::single_ccd0().with_spin_iters(usize::MAX),
            vec![vec![0usize, 1, 2, 3, 4, 5]],
        ),
        (
            "12T StrictCcd spin-barrier",
            ParallelConfig::strict_ccd().with_spin_iters(usize::MAX),
            vec![vec![0usize, 1, 2, 3, 4, 5], vec![6, 7, 8, 9, 10, 11]],
        ),
    ] {
        let mut pool = AudioDagPool::new(cfg);
        let active_ccds = pool.active_ccd_count();
        let trimmed: Vec<Vec<usize>> = buckets.into_iter().take(active_ccds).collect();
        for _ in 0..64 {
            pool.dispatch_ccd_buckets(&trimmed, |t| {
                std::hint::black_box(t);
            });
        }
        let t0 = Instant::now();
        for _ in 0..barrier_iters {
            pool.dispatch_ccd_buckets(&trimmed, |t| {
                std::hint::black_box(t);
            });
        }
        let ns_per_dispatch = (t0.elapsed().as_secs_f64() * 1e9) / (barrier_iters as f64);
        println!(
            "  {label:<28} (threads={:>2}): {ns_per_dispatch:>7.1} ns/dispatch",
            pool.worker_count()
        );
    }
}
