//! CCD-aware, zero-allocation spin-wait multi-core DAG scheduler for [`HostGraph`](crate::HostGraph).
//!
//! Incorporates hardware-verified findings on multi-CCD processors (e.g. AMD Ryzen 9 7900X3D):
//! - Auto-detects physical CPU topology from Linux sysfs (`/sys/devices/system/cpu/cpu*/cache/index3`
//!   and `topology/thread_siblings_list`), strictly selecting **1 thread per physical core**
//!   (never SMT siblings, which collapse spin-barriers under preemption).
//! - Orders CCDs by L3 cache size descending so **CCD0** is always the largest L3 domain
//!   (e.g. 96 MiB 3D V-Cache) and **CCD1** is the secondary L3 domain (e.g. 32 MiB L3).
//! - Uses 64-byte cache-line-aligned per-CCD dispatch slots and per-worker completion epochs
//!   for sub-microsecond spin-barrier wakeups with hybrid idle backoff (zero `Condvar` locks on
//!   hot audio callbacks, zero heap allocations during dispatch).
//! - Enforces **`StrictCcd`** partitioning: tasks assigned to a CCD are executed and dynamically
//!   load-balanced strictly within that CCD's local worker group (**zero cross-CCD stealing**).

use std::any::Any;
use std::cell::Cell;
use std::hint::spin_loop;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

/// Default spin iterations before an idle worker parks on its CCD condvar (~1.5–2 ms on Zen 4).
///
/// Keeps workers hot across back-to-back 64-sample @ 48 kHz (1.33 ms) real-time callbacks with
/// zero `Condvar` overhead while parking cleanly to 0% CPU when audio rendering pauses.
pub const DEFAULT_SPIN_ITERS: usize = 131_072;

/// Default per-instance working-set threshold (1 MiB, exceeding per-core L2) above which
/// [`CcdAffinity::Auto`] pins a node to CCD0 (largest L3 / 3D V-Cache).
pub const DEFAULT_VCACHE_INSTANCE_THRESHOLD: usize = 1024 * 1024;

/// Default aggregate working-set threshold (24 MiB, 75% of a 32 MiB CCD1 L3) above which
/// [`CcdAffinity::Auto`] pins nodes to CCD0 (largest L3 / 3D V-Cache).
pub const DEFAULT_VCACHE_AGGREGATE_THRESHOLD: usize = 24 * 1024 * 1024;

/// Requested CCD affinity class for a [`HostGraph`](crate::HostGraph) node on asymmetric-L3
/// multi-CCD processors (e.g. AMD Ryzen 9 7900X3D with 96 MiB 3D V-Cache on CCD0 and
/// higher-boost 32 MiB L3 on CCD1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CcdAffinity {
    /// Large working-set / cache-sensitive node pinned strictly to CCD0 (3D V-Cache).
    VCacheCcd0,
    /// L2-resident compute-heavy node pinned strictly to CCD1 (higher boost clock).
    ComputeCcd1,
    /// Automatic classification driven by [`WorkingSetProfile`] thresholds.
    #[default]
    Auto,
}

/// Per-instance and aggregate working-set footprint in bytes used by [`CpuTopology::classify_ccd`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WorkingSetProfile {
    pub instance_bytes: usize,
    pub aggregate_bytes: usize,
}

/// Maximum number of independent CCDs tracked on the stack during zero-allocation dispatch.
const MAX_STACK_CCDS: usize = 64;

thread_local! {
    /// Cached physical CPU ID to which the calling audio thread was last pinned (`usize::MAX` = unset).
    static CALLER_PINNED_CPU: Cell<usize> = const { Cell::new(usize::MAX) };
}

#[cfg(target_os = "linux")]
mod platform_affinity {
    const CPU_SETSIZE: usize = 1024;
    const BITS_PER_WORD: usize = usize::BITS as usize;
    const WORDS: usize = CPU_SETSIZE / BITS_PER_WORD;

    #[repr(C)]
    struct CpuSet {
        bits: [usize; WORDS],
    }

    unsafe extern "C" {
        fn sched_setaffinity(pid: i32, cpusetsize: usize, mask: *const CpuSet) -> i32;
        fn sched_getcpu() -> i32;
    }

    /// Pins the calling OS thread strictly to logical CPU `cpu`.
    pub fn pin_current_thread(cpu: usize) -> Result<(), i32> {
        if cpu >= CPU_SETSIZE {
            return Err(-22); // EINVAL
        }
        let mut set = CpuSet { bits: [0; WORDS] };
        set.bits[cpu / BITS_PER_WORD] |= 1usize << (cpu % BITS_PER_WORD);
        // SAFETY: `pid = 0` targets the calling thread; `set` is a properly sized Linux `cpu_set_t`.
        let rc = unsafe { sched_setaffinity(0, core::mem::size_of::<CpuSet>(), &set) };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(-1))
        }
    }

    /// Returns the logical CPU currently executing the calling thread, if available.
    pub fn current_cpu() -> Option<usize> {
        // SAFETY: `sched_getcpu` takes no pointers and returns the CPU index or -1 on error.
        let cpu = unsafe { sched_getcpu() };
        if cpu >= 0 { Some(cpu as usize) } else { None }
    }
}

#[cfg(not(target_os = "linux"))]
mod platform_affinity {
    /// No-op fallback on non-Linux targets.
    pub fn pin_current_thread(_cpu: usize) -> Result<(), i32> {
        Err(0)
    }

    pub fn current_cpu() -> Option<usize> {
        None
    }
}

/// Returns the OS logical CPU ID currently executing the calling thread, if supported.
pub fn current_cpu() -> Option<usize> {
    platform_affinity::current_cpu()
}

/// Hardware description of one L3 cache domain (AMD CCD / Intel LLC cluster).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CcdInfo {
    /// Ordered CCD index (`0` = largest L3 cache, e.g. 96 MiB 3D V-Cache CCD0).
    pub id: usize,
    /// Physical core representative logical CPU IDs in this CCD (1 per physical core, 0 SMT siblings).
    pub physical_cores: Vec<usize>,
    /// Observed L3 cache size in bytes (`0` if unavailable on this platform).
    pub l3_size_bytes: usize,
}

impl CcdInfo {
    /// Returns the L3 cache size in whole MiB.
    pub fn l3_size_mib(&self) -> usize {
        self.l3_size_bytes / (1024 * 1024)
    }
}

/// Detected physical CPU topology grouped by L3 cache domain (CCD).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuTopology {
    /// CCDs ordered by `l3_size_bytes` descending, then lowest physical core ID ascending.
    pub ccds: Vec<CcdInfo>,
    /// Total online logical CPUs observed (including SMT siblings).
    pub logical_cpus: usize,
}

impl CpuTopology {
    /// Auto-detects the host machine's physical core and L3/CCD topology.
    ///
    /// On Linux, parses `/sys/devices/system/cpu/cpu*/cache/index3/{shared_cpu_list,size}`
    /// (falling back to scanning `cache/index*` for `level == 3`) and
    /// `topology/thread_siblings_list` to exclude SMT siblings and sort CCDs by L3 size descending.
    /// On non-Linux systems (or when sysfs is unavailable), falls back to a single CCD using
    /// `std::thread::available_parallelism()`.
    pub fn detect() -> Self {
        #[cfg(target_os = "linux")]
        if let Some(topo) = detect_linux_topology() {
            return topo;
        }

        let count = thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
            .max(1);
        Self {
            ccds: vec![CcdInfo {
                id: 0,
                physical_cores: (0..count).collect(),
                l3_size_bytes: 0,
            }],
            logical_cpus: count,
        }
    }

    /// Builds a normalized [`CpuTopology`] from caller-supplied CCD descriptors (useful for testing).
    pub fn from_ccds(mut ccds: Vec<CcdInfo>, logical_cpus: usize) -> Self {
        for ccd in &mut ccds {
            ccd.physical_cores.sort_unstable();
            ccd.physical_cores.dedup();
        }
        ccds.retain(|c| !c.physical_cores.is_empty());
        ccds.sort_by(|a, b| {
            b.l3_size_bytes
                .cmp(&a.l3_size_bytes)
                .then_with(|| a.physical_cores.first().cmp(&b.physical_cores.first()))
        });
        for (idx, ccd) in ccds.iter_mut().enumerate() {
            ccd.id = idx;
        }
        if ccds.is_empty() {
            ccds.push(CcdInfo {
                id: 0,
                physical_cores: vec![0],
                l3_size_bytes: 0,
            });
        }
        let phys_total: usize = ccds.iter().map(|c| c.physical_cores.len()).sum();
        Self {
            ccds,
            logical_cpus: logical_cpus.max(phys_total),
        }
    }

    /// Total physical cores across all detected CCDs (strictly excluding SMT siblings).
    pub fn physical_core_count(&self) -> usize {
        self.ccds.iter().map(|c| c.physical_cores.len()).sum()
    }

    /// Number of detected CCD / L3 cache domains.
    pub fn ccd_count(&self) -> usize {
        self.ccds.len()
    }

    /// Returns the CCD descriptor at `index`, if present.
    pub fn ccd(&self, index: usize) -> Option<&CcdInfo> {
        self.ccds.get(index)
    }

    /// Returns all physical core IDs across all CCDs in CCD-priority order.
    pub fn all_physical_cores(&self) -> Vec<usize> {
        self.ccds
            .iter()
            .flat_map(|c| c.physical_cores.iter().copied())
            .collect()
    }

    /// Returns `true` when at least two CCDs are present and CCD0 has a strictly larger L3 cache
    /// than CCD1 (e.g. 96 MiB 3D V-Cache CCD0 vs 32 MiB L3 CCD1 on AMD Ryzen 9 7900X3D).
    pub fn is_asymmetric_l3(&self) -> bool {
        self.ccds.len() >= 2 && self.ccds[0].l3_size_bytes > self.ccds[1].l3_size_bytes
    }

    /// Classifies a node's preferred CCD index (`Some(0)` = V-Cache CCD0, `Some(1)` = compute CCD1,
    /// or `None` = let balanced quota fill).
    ///
    /// On symmetric or single-CCD CPUs, always returns `None` so callers gracefully fall back to
    /// balanced [`ParallelPolicy::StrictCcd`] placement.
    pub fn classify_ccd(
        &self,
        ws: WorkingSetProfile,
        hint: CcdAffinity,
        has_vcache_peers: bool,
    ) -> Option<usize> {
        if !self.is_asymmetric_l3() {
            return None;
        }
        match hint {
            CcdAffinity::VCacheCcd0 => Some(0),
            CcdAffinity::ComputeCcd1 => Some(1),
            CcdAffinity::Auto => {
                let agg_threshold = if self.ccds[1].l3_size_bytes > 0 {
                    (self.ccds[1].l3_size_bytes.saturating_mul(3) / 4).max(1)
                } else {
                    DEFAULT_VCACHE_AGGREGATE_THRESHOLD
                };
                if ws.instance_bytes >= DEFAULT_VCACHE_INSTANCE_THRESHOLD
                    || ws.aggregate_bytes >= agg_threshold
                {
                    Some(0)
                } else if has_vcache_peers {
                    Some(1)
                } else {
                    None
                }
            }
        }
    }
}

/// Multi-core placement and CCD-isolation policy for [`HostGraph`](crate::HostGraph).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ParallelPolicy {
    /// Partition DAG nodes across all detected CCDs with strict per-CCD isolation
    /// (work-stealing / dynamic claiming occurs strictly within each CCD, zero cross-CCD stealing).
    #[default]
    StrictCcd,
    /// Heterogeneous asymmetric-L3 CCD placement (backported from Rattle Track 4):
    /// pins V-Cache / large-working-set nodes strictly to CCD0 and compute-bound nodes strictly
    /// to CCD1 with zero cross-CCD stealing. Gracefully falls back to [`StrictCcd`](Self::StrictCcd)
    /// on symmetric or single-CCD CPUs.
    HeterogeneousCcd,
    /// Pin all worker threads to CCD0 (largest L3 cache, e.g. 96 MiB 3D V-Cache).
    SingleCcd0,
    /// Pin all worker threads to CCD1 (falls back to CCD0 on single-CCD CPUs).
    SingleCcd1,
    /// Disable parallel worker dispatch and run sequentially on the calling audio thread.
    Sequential,
}

/// Configuration for [`AudioDagPool`] and parallel [`HostGraph`](crate::HostGraph) execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParallelConfig {
    /// Core placement and CCD-isolation policy.
    pub policy: ParallelPolicy,
    /// Optional cap on total threads (including the calling audio thread).
    /// `None` uses all physical cores selected by `policy` (never SMT siblings).
    pub max_threads: Option<usize>,
    /// Spin-wait iterations before an idle worker parks on its CCD condvar.
    /// Set to `usize::MAX` for pure spin-wait (never parks) or `0` for immediate parking.
    pub spin_iters: usize,
}

impl Default for ParallelConfig {
    fn default() -> Self {
        Self {
            policy: ParallelPolicy::StrictCcd,
            max_threads: None,
            spin_iters: DEFAULT_SPIN_ITERS,
        }
    }
}

impl ParallelConfig {
    /// Preset for strict dual/multi-CCD execution across all physical cores.
    pub fn strict_ccd() -> Self {
        Self {
            policy: ParallelPolicy::StrictCcd,
            ..Self::default()
        }
    }

    /// Preset for heterogeneous asymmetric-L3 dual/multi-CCD execution across all physical cores.
    pub fn heterogeneous_ccd() -> Self {
        Self {
            policy: ParallelPolicy::HeterogeneousCcd,
            ..Self::default()
        }
    }

    /// Preset for single-CCD execution pinned to CCD0 (largest L3 / 3D V-Cache).
    pub fn single_ccd0() -> Self {
        Self {
            policy: ParallelPolicy::SingleCcd0,
            ..Self::default()
        }
    }

    /// Preset for single-CCD execution pinned to CCD1.
    pub fn single_ccd1() -> Self {
        Self {
            policy: ParallelPolicy::SingleCcd1,
            ..Self::default()
        }
    }

    /// Preset for strictly sequential execution on the calling thread.
    pub fn sequential() -> Self {
        Self {
            policy: ParallelPolicy::Sequential,
            max_threads: Some(1),
            spin_iters: 0,
        }
    }

    /// Limits the maximum thread count (capped at available physical cores for the policy).
    pub fn with_max_threads(mut self, max_threads: usize) -> Self {
        self.max_threads = Some(max_threads);
        self
    }

    /// Sets the hybrid spin-wait iteration count before idle worker parking.
    pub fn with_spin_iters(mut self, spin_iters: usize) -> Self {
        self.spin_iters = spin_iters;
        self
    }
}

/// Cache-line-aligned atomic counter preventing false sharing between worker threads.
#[repr(align(64))]
struct PaddedAtomicUsize(AtomicUsize);

impl PaddedAtomicUsize {
    fn new(v: usize) -> Self {
        Self(AtomicUsize::new(v))
    }
}

/// Type-erased task callback invoked by workers for each task ID in a CCD bucket.
type DispatchFn = unsafe fn(*const (), usize);

/// Single 64-byte cache line published read-only by the master to all workers in one CCD.
#[repr(align(64))]
struct CcdJobLine {
    epoch: AtomicUsize,
    tasks_ptr: AtomicPtr<usize>,
    tasks_len: AtomicUsize,
    job_fn: AtomicPtr<()>,
    job_ctx: AtomicPtr<()>,
}

/// Dedicated cache line for dynamic intra-CCD overflow claiming (`tasks_len > total_workers`).
#[repr(align(64))]
struct CcdWorkCursor {
    next_idx: AtomicUsize,
}

/// Dedicated cache line for idle worker parking and clean pool shutdown.
#[repr(align(64))]
struct CcdParkState {
    shutdown: AtomicBool,
    sleeping_workers: AtomicUsize,
    wake_lock: Mutex<()>,
    wake_cv: Condvar,
}

/// Per-CCD worker domain: strictly isolated so no worker ever steals across CCD boundaries.
struct CcdSlot {
    job: CcdJobLine,
    cursor: CcdWorkCursor,
    park: CcdParkState,
    /// Background worker indices into `PoolShared::worker_done_epoch`.
    bg_workers: Vec<usize>,
    /// Total workers in this CCD (including caller for CCD 0).
    total_workers: usize,
}

struct PoolShared {
    ccd_slots: Vec<CcdSlot>,
    worker_done_epoch: Vec<PaddedAtomicUsize>,
    spin_iters: usize,
    started_workers: AtomicUsize,
    bg_pin_verified: AtomicUsize,
    panicked: AtomicBool,
    panic_payload: Mutex<Option<Box<dyn Any + Send>>>,
}

// Compile-time guarantees that hot atomic lines are isolated to separate 64-byte cache lines.
const _: () = {
    assert!(core::mem::align_of::<PaddedAtomicUsize>() == 64);
    assert!(core::mem::size_of::<PaddedAtomicUsize>() == 64);
    assert!(core::mem::align_of::<CcdJobLine>() == 64);
    assert!(core::mem::size_of::<CcdJobLine>() == 64);
    assert!(core::mem::align_of::<CcdWorkCursor>() == 64);
    assert!(core::mem::size_of::<CcdWorkCursor>() == 64);
    assert!(core::mem::align_of::<CcdParkState>() == 64);
};

/// Persistent, zero-allocation, CCD-pinned spin-wait worker pool for audio DAG execution.
pub struct AudioDagPool {
    topology: CpuTopology,
    config: ParallelConfig,
    caller_cpu: usize,
    caller_pin_verified: AtomicBool,
    worker_cpus: Vec<usize>,
    ccd_worker_counts: Vec<usize>,
    total_workers: usize,
    shared: Arc<PoolShared>,
    handles: Vec<JoinHandle<()>>,
}

impl AudioDagPool {
    /// Creates a new worker pool using auto-detected host [`CpuTopology`].
    pub fn new(config: ParallelConfig) -> Self {
        Self::with_topology(config, CpuTopology::detect())
    }

    /// Creates a new worker pool using an explicit [`CpuTopology`].
    pub fn with_topology(config: ParallelConfig, topology: CpuTopology) -> Self {
        let per_ccd_cpus = select_ccd_cpus(&topology, config);
        let active_ccds = per_ccd_cpus.len().min(MAX_STACK_CCDS);
        let per_ccd_cpus = &per_ccd_cpus[..active_ccds];

        let caller_cpu = per_ccd_cpus
            .first()
            .and_then(|c| c.first().copied())
            .unwrap_or(0);

        let mut worker_cpus = Vec::new();
        let mut ccd_worker_counts = Vec::with_capacity(active_ccds);
        let mut bg_specs: Vec<(usize, usize, usize, usize)> = Vec::new(); // (worker_idx, ccd_idx, local_rank, cpu)
        let mut ccd_slots = Vec::with_capacity(active_ccds);

        // Worker 0 is the calling audio thread on CCD 0 (local_rank = 0).
        worker_cpus.push(caller_cpu);

        for (ccd_idx, cpus) in per_ccd_cpus.iter().enumerate() {
            ccd_worker_counts.push(cpus.len());
            let mut bg_workers = Vec::new();
            let start = if ccd_idx == 0 { 1 } else { 0 };
            for (local_rank, &cpu) in cpus.iter().enumerate().skip(start) {
                let worker_idx = worker_cpus.len();
                worker_cpus.push(cpu);
                bg_workers.push(worker_idx);
                bg_specs.push((worker_idx, ccd_idx, local_rank, cpu));
            }
            ccd_slots.push(CcdSlot {
                job: CcdJobLine {
                    epoch: AtomicUsize::new(0),
                    tasks_ptr: AtomicPtr::new(ptr::null_mut()),
                    tasks_len: AtomicUsize::new(0),
                    job_fn: AtomicPtr::new(ptr::null_mut()),
                    job_ctx: AtomicPtr::new(ptr::null_mut()),
                },
                cursor: CcdWorkCursor {
                    next_idx: AtomicUsize::new(0),
                },
                park: CcdParkState {
                    shutdown: AtomicBool::new(false),
                    sleeping_workers: AtomicUsize::new(0),
                    wake_lock: Mutex::new(()),
                    wake_cv: Condvar::new(),
                },
                bg_workers,
                total_workers: cpus.len(),
            });
        }

        let total_workers = worker_cpus.len();
        let bg_count = bg_specs.len();
        let mut worker_done_epoch = Vec::with_capacity(total_workers);
        for _ in 0..total_workers {
            worker_done_epoch.push(PaddedAtomicUsize::new(0));
        }

        let shared = Arc::new(PoolShared {
            ccd_slots,
            worker_done_epoch,
            spin_iters: config.spin_iters,
            started_workers: AtomicUsize::new(0),
            bg_pin_verified: AtomicUsize::new(0),
            panicked: AtomicBool::new(false),
            panic_payload: Mutex::new(None),
        });

        let mut handles = Vec::with_capacity(bg_count);
        for (worker_idx, ccd_idx, local_rank, cpu) in bg_specs {
            let sh = Arc::clone(&shared);
            let builder = thread::Builder::new().name(format!("gedk-ccd{ccd_idx}-w{worker_idx}"));
            let handle = builder
                .spawn(move || worker_main(worker_idx, ccd_idx, local_rank, cpu, sh))
                .expect("failed to spawn AudioDagPool worker thread");
            handles.push(handle);
        }

        // Wait until all background workers have attempted pinning and entered their wait loop.
        while shared.started_workers.load(Ordering::Acquire) < bg_count {
            spin_loop();
        }

        let pool = Self {
            topology,
            config,
            caller_cpu,
            caller_pin_verified: AtomicBool::new(false),
            worker_cpus,
            ccd_worker_counts,
            total_workers,
            shared,
            handles,
        };

        if config.policy != ParallelPolicy::Sequential && total_workers > 1 {
            pool.ensure_caller_pinned();
        }

        pool
    }

    /// Returns the detected or supplied CPU topology.
    pub fn topology(&self) -> &CpuTopology {
        &self.topology
    }

    /// Returns the configuration used to create this pool.
    pub fn config(&self) -> ParallelConfig {
        self.config
    }

    /// Total worker count including the calling audio thread (`>= 1`).
    pub fn worker_count(&self) -> usize {
        self.total_workers
    }

    /// Number of active CCD worker domains in this pool (`>= 1`).
    pub fn active_ccd_count(&self) -> usize {
        self.shared.ccd_slots.len()
    }

    /// Returns `true` when [`ParallelPolicy::HeterogeneousCcd`] is active on an asymmetric-L3
    /// multi-CCD CPU with at least two active CCD worker domains.
    pub fn is_heterogeneous_active(&self) -> bool {
        self.config.policy == ParallelPolicy::HeterogeneousCcd
            && self.topology.is_asymmetric_l3()
            && self.active_ccd_count() >= 2
    }

    /// Number of workers assigned to each active CCD domain.
    pub fn ccd_worker_counts(&self) -> &[usize] {
        &self.ccd_worker_counts
    }

    /// Physical CPU core ID assigned to each worker (`worker_cpus()[0]` is the calling audio thread).
    pub fn worker_cpus(&self) -> &[usize] {
        &self.worker_cpus
    }

    /// Number of workers (including caller) whose CPU pinning was verified via `sched_getcpu`.
    pub fn pinned_worker_count(&self) -> usize {
        self.shared.bg_pin_verified.load(Ordering::Acquire)
            + usize::from(self.caller_pin_verified.load(Ordering::Acquire))
    }

    /// Pins the calling audio thread to its assigned CCD0/primary core once (zero heap allocations).
    #[inline]
    pub fn ensure_caller_pinned(&self) {
        let target = self.caller_cpu;
        let already = CALLER_PINNED_CPU.with(|cell| cell.get());
        if already != target {
            if platform_affinity::pin_current_thread(target).is_ok() {
                CALLER_PINNED_CPU.with(|cell| cell.set(target));
                if platform_affinity::current_cpu() == Some(target) {
                    self.caller_pin_verified.store(true, Ordering::Release);
                }
            }
        } else if !self.caller_pin_verified.load(Ordering::Relaxed)
            && platform_affinity::current_cpu() == Some(target)
        {
            self.caller_pin_verified.store(true, Ordering::Release);
        }
    }

    /// Executes pre-partitioned per-CCD task buckets in parallel with strict CCD isolation
    /// (zero cross-CCD stealing and zero heap allocations).
    ///
    /// Each `ccd_buckets[c]` is executed exclusively by workers pinned to CCD `c`.
    /// All workers complete before this function returns.
    pub fn dispatch_ccd_buckets<F>(&mut self, ccd_buckets: &[Vec<usize>], work: F)
    where
        F: Fn(usize) + Sync,
    {
        let total_tasks: usize = ccd_buckets.iter().map(Vec::len).sum();
        if total_tasks == 0 {
            return;
        }

        // Fast inline path: sequential pool or single task -> 0 ns dispatch overhead.
        if self.total_workers <= 1 || total_tasks == 1 {
            for bucket in ccd_buckets {
                for &task in bucket {
                    work(task);
                }
            }
            return;
        }

        self.ensure_caller_pinned();

        unsafe fn trampoline<F: Fn(usize) + Sync>(ctx: *const (), task: usize) {
            // SAFETY: `ctx` points to `work` on the caller's stack; `WaitBarrierGuard` ensures
            // all workers finish before `dispatch_ccd_buckets` returns or unwinds.
            let f = unsafe { &*(ctx as *const F) };
            f(task);
        }

        let active_ccds = self.shared.ccd_slots.len();
        let job_fn_ptr = (trampoline::<F> as DispatchFn) as *mut ();
        let job_ctx_ptr = (&work as *const F) as *mut ();

        let mut expected_epochs = [0usize; MAX_STACK_CCDS];
        let mut active_flags = [false; MAX_STACK_CCDS];

        // 1. Publish and wake remote CCDs first (c >= 1) to hide cross-CCD signal latency
        //    underneath local CCD0 wakeup and caller work.
        for c in 1..active_ccds {
            let Some(bucket) = ccd_buckets.get(c) else {
                continue;
            };
            if bucket.is_empty() {
                continue;
            }
            let slot = &self.shared.ccd_slots[c];
            if slot.bg_workers.is_empty() {
                continue;
            }
            let next_ep = publish_ccd_slot(slot, bucket, job_fn_ptr, job_ctx_ptr);
            expected_epochs[c] = next_ep;
            active_flags[c] = true;
        }

        // 2. Publish and wake CCD 0 background workers only when CCD 0 has >= 2 tasks
        //    (if CCD 0 has 1 task, the caller thread executes it directly with 0 wakeup cost).
        let ccd0_bucket: &[usize] = ccd_buckets.first().map(Vec::as_slice).unwrap_or(&[]);
        if ccd0_bucket.len() >= 2 && !self.shared.ccd_slots[0].bg_workers.is_empty() {
            let slot0 = &self.shared.ccd_slots[0];
            let next_ep = publish_ccd_slot(slot0, ccd0_bucket, job_fn_ptr, job_ctx_ptr);
            expected_epochs[0] = next_ep;
            active_flags[0] = true;
        }

        // 3. Guard guarantees every woken background worker finishes and acknowledges its
        //    completion epoch before `work` or `ccd_buckets` can go out of scope (even on panic).
        let guard = WaitBarrierGuard {
            shared: &self.shared,
            expected_epochs,
            active_flags,
            active_ccds,
        };

        // 4. Caller thread executes its CCD 0 share (and any defensive overflow buckets).
        if !ccd0_bucket.is_empty() {
            if !active_flags[0] {
                for &task in ccd0_bucket {
                    work(task);
                }
            } else {
                let slot0 = &self.shared.ccd_slots[0];
                let len = ccd0_bucket.len();
                work(ccd0_bucket[0]);
                if len > slot0.total_workers {
                    loop {
                        let idx = slot0.cursor.next_idx.fetch_add(1, Ordering::Relaxed);
                        if idx >= len {
                            break;
                        }
                        work(ccd0_bucket[idx]);
                    }
                }
            }
        }

        // Defensive: execute any buckets beyond `active_ccds` inline on caller.
        for bucket in ccd_buckets.iter().skip(active_ccds) {
            for &task in bucket {
                work(task);
            }
        }

        // 5. Wait for all active background workers to finish before exiting scope.
        drop(guard);

        // 6. Propagate any panic captured inside a background worker.
        if self.shared.panicked.swap(false, Ordering::AcqRel) {
            let payload = self
                .shared
                .panic_payload
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(payload) = payload {
                resume_unwind(payload);
            }
        }
    }
}

impl Drop for AudioDagPool {
    fn drop(&mut self) {
        for slot in &self.shared.ccd_slots {
            slot.park.shutdown.store(true, Ordering::SeqCst);
            let _guard = slot.park.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
            slot.park.wake_cv.notify_all();
        }
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

/// RAII wait barrier ensuring all active workers finish before stack-borrowed job data drops.
struct WaitBarrierGuard<'a> {
    shared: &'a PoolShared,
    expected_epochs: [usize; MAX_STACK_CCDS],
    active_flags: [bool; MAX_STACK_CCDS],
    active_ccds: usize,
}

impl Drop for WaitBarrierGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        for c in 0..self.active_ccds {
            if !self.active_flags[c] {
                continue;
            }
            let target_epoch = self.expected_epochs[c];
            let slot = &self.shared.ccd_slots[c];
            for &w in &slot.bg_workers {
                while self.shared.worker_done_epoch[w].0.load(Ordering::Acquire) != target_epoch {
                    spin_loop();
                }
            }
        }
    }
}

#[inline]
fn publish_ccd_slot(
    slot: &CcdSlot,
    bucket: &[usize],
    job_fn_ptr: *mut (),
    job_ctx_ptr: *mut (),
) -> usize {
    let len = bucket.len();
    slot.job
        .tasks_ptr
        .store(bucket.as_ptr() as *mut usize, Ordering::Relaxed);
    slot.job.tasks_len.store(len, Ordering::Relaxed);
    slot.job.job_fn.store(job_fn_ptr, Ordering::Relaxed);
    slot.job.job_ctx.store(job_ctx_ptr, Ordering::Relaxed);
    if len > slot.total_workers {
        slot.cursor
            .next_idx
            .store(slot.total_workers, Ordering::Relaxed);
    }

    // Publish all relaxed stores above and establish SeqCst total order with sleeping workers.
    let next_epoch = slot
        .job
        .epoch
        .fetch_add(1, Ordering::SeqCst)
        .wrapping_add(1);

    // Hot path: sleeping_workers == 0 -> zero mutex locks, zero condvar wakeups!
    if slot.park.sleeping_workers.load(Ordering::SeqCst) > 0 {
        let _guard = slot.park.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        slot.park.wake_cv.notify_all();
    }

    next_epoch
}

fn worker_main(
    worker_idx: usize,
    ccd_idx: usize,
    local_rank: usize,
    target_cpu: usize,
    shared: Arc<PoolShared>,
) {
    if platform_affinity::pin_current_thread(target_cpu).is_ok()
        && platform_affinity::current_cpu() == Some(target_cpu)
    {
        shared.bg_pin_verified.fetch_add(1, Ordering::Release);
    }
    shared.started_workers.fetch_add(1, Ordering::Release);

    let slot = &shared.ccd_slots[ccd_idx];
    let total_workers = slot.total_workers;
    let spin_limit = shared.spin_iters;
    let mut seen_epoch: usize = 0;

    loop {
        let mut spins: usize = 0;
        let mut cur_epoch = slot.job.epoch.load(Ordering::Acquire);
        while cur_epoch == seen_epoch && !slot.park.shutdown.load(Ordering::Acquire) {
            if spin_limit == usize::MAX || spins < spin_limit {
                spin_loop();
                spins = spins.saturating_add(1);
                cur_epoch = slot.job.epoch.load(Ordering::Acquire);
            } else {
                // Hybrid backoff: transition cleanly to condvar sleep when audio is idle.
                slot.park.sleeping_workers.fetch_add(1, Ordering::SeqCst);
                let mut guard = slot.park.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
                while slot.job.epoch.load(Ordering::SeqCst) == seen_epoch
                    && !slot.park.shutdown.load(Ordering::SeqCst)
                {
                    guard = slot
                        .park
                        .wake_cv
                        .wait(guard)
                        .unwrap_or_else(|e| e.into_inner());
                }
                drop(guard);
                slot.park.sleeping_workers.fetch_sub(1, Ordering::SeqCst);
                cur_epoch = slot.job.epoch.load(Ordering::Acquire);
                spins = 0;
            }
        }

        if slot.park.shutdown.load(Ordering::Acquire) {
            break;
        }
        seen_epoch = cur_epoch;

        let tasks_len = slot.job.tasks_len.load(Ordering::Relaxed);
        if local_rank < tasks_len {
            let tasks_ptr = slot.job.tasks_ptr.load(Ordering::Relaxed) as *const usize;
            let job_fn_raw = slot.job.job_fn.load(Ordering::Relaxed);
            let job_ctx = slot.job.job_ctx.load(Ordering::Relaxed) as *const ();

            // SAFETY: `publish_ccd_slot` stored a valid `DispatchFn` and stack pointers that remain
            // valid until we store `cur_epoch` into `worker_done_epoch[worker_idx]`.
            let job_fn: DispatchFn = unsafe { core::mem::transmute(job_fn_raw) };

            let outcome = catch_unwind(AssertUnwindSafe(|| {
                // 1. Static L1/L2-sticky primary task (zero atomic RMW contention).
                let first_task = unsafe { *tasks_ptr.add(local_rank) };
                unsafe { job_fn(job_ctx, first_task) };

                // 2. Dynamic intra-CCD overflow claiming when tasks_len > total_workers.
                if tasks_len > total_workers {
                    loop {
                        let idx = slot.cursor.next_idx.fetch_add(1, Ordering::Relaxed);
                        if idx >= tasks_len {
                            break;
                        }
                        let task = unsafe { *tasks_ptr.add(idx) };
                        unsafe { job_fn(job_ctx, task) };
                    }
                }
            }));

            if let Err(payload) = outcome {
                let mut guard = shared
                    .panic_payload
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if guard.is_none() {
                    *guard = Some(payload);
                }
                shared.panicked.store(true, Ordering::Release);
            }
        }

        shared.worker_done_epoch[worker_idx]
            .0
            .store(cur_epoch, Ordering::Release);
    }
}

/// Selects physical CPU IDs per active CCD according to `config.policy` and `config.max_threads`.
/// Strictly excludes SMT siblings and never exceeds available physical cores.
fn select_ccd_cpus(topology: &CpuTopology, config: ParallelConfig) -> Vec<Vec<usize>> {
    let fallback_cpu = topology
        .ccds
        .first()
        .and_then(|c| c.physical_cores.first().copied())
        .unwrap_or(0);

    match config.policy {
        ParallelPolicy::Sequential => vec![vec![fallback_cpu]],
        ParallelPolicy::SingleCcd0 => {
            let cores = topology
                .ccds
                .first()
                .map(|c| c.physical_cores.as_slice())
                .unwrap_or(&[]);
            if cores.is_empty() {
                return vec![vec![fallback_cpu]];
            }
            let limit = config
                .max_threads
                .map(|m| m.clamp(1, cores.len()))
                .unwrap_or(cores.len());
            vec![cores[..limit].to_vec()]
        }
        ParallelPolicy::SingleCcd1 => {
            let cores = topology
                .ccds
                .get(1)
                .or_else(|| topology.ccds.first())
                .map(|c| c.physical_cores.as_slice())
                .unwrap_or(&[]);
            if cores.is_empty() {
                return vec![vec![fallback_cpu]];
            }
            let limit = config
                .max_threads
                .map(|m| m.clamp(1, cores.len()))
                .unwrap_or(cores.len());
            vec![cores[..limit].to_vec()]
        }
        ParallelPolicy::StrictCcd | ParallelPolicy::HeterogeneousCcd => {
            let total_phys = topology.physical_core_count();
            if total_phys == 0 {
                return vec![vec![fallback_cpu]];
            }
            let target = config
                .max_threads
                .map(|m| m.clamp(1, total_phys))
                .unwrap_or(total_phys);

            let mut per_ccd: Vec<Vec<usize>> = vec![Vec::new(); topology.ccds.len()];
            let mut assigned = 0usize;
            let mut round = 0usize;
            while assigned < target {
                let mut progressed = false;
                for (ci, ccd) in topology.ccds.iter().enumerate() {
                    if assigned >= target {
                        break;
                    }
                    if round < ccd.physical_cores.len() {
                        per_ccd[ci].push(ccd.physical_cores[round]);
                        assigned += 1;
                        progressed = true;
                    }
                }
                if !progressed {
                    break;
                }
                round += 1;
            }
            per_ccd.retain(|cores| !cores.is_empty());
            if per_ccd.is_empty() {
                vec![vec![fallback_cpu]]
            } else {
                per_ccd
            }
        }
    }
}

/// Parses a Linux sysfs CPU list such as `"0-5,12-17"` or `"0,12"` into sorted unique CPU IDs.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_cpu_list(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for part in text.trim().split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((lo_s, hi_s)) = part.split_once('-') {
            if let (Ok(lo), Ok(hi)) = (lo_s.trim().parse::<usize>(), hi_s.trim().parse::<usize>())
                && lo <= hi
            {
                out.extend(lo..=hi);
            }
        } else if let Ok(cpu) = part.parse::<usize>() {
            out.push(cpu);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Parses a Linux sysfs cache size string such as `"98304K"`, `"32M"`, or `"33554432"` into bytes.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_cache_size_bytes(text: &str) -> Option<usize> {
    let s = text.trim();
    if s.is_empty() {
        return None;
    }
    let (num_str, mult) = match s.as_bytes().last().copied() {
        Some(b'K' | b'k') => (&s[..s.len() - 1], 1024usize),
        Some(b'M' | b'm') => (&s[..s.len() - 1], 1024usize * 1024),
        Some(b'G' | b'g') => (&s[..s.len() - 1], 1024usize * 1024 * 1024),
        _ => (s, 1usize),
    };
    num_str.trim().parse::<usize>().ok()?.checked_mul(mult)
}

#[cfg(target_os = "linux")]
fn detect_linux_topology() -> Option<CpuTopology> {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::path::{Path, PathBuf};

    let cpu_root = Path::new("/sys/devices/system/cpu");
    let online_cpus = match fs::read_to_string(cpu_root.join("online")) {
        Ok(text) => parse_cpu_list(&text),
        Err(_) => {
            let mut found = Vec::new();
            let entries = fs::read_dir(cpu_root).ok()?;
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(s) = name.to_str() else { continue };
                let Some(rest) = s.strip_prefix("cpu") else {
                    continue;
                };
                if let Ok(id) = rest.parse::<usize>() {
                    let online_path = entry.path().join("online");
                    let is_online = fs::read_to_string(&online_path)
                        .map(|v| v.trim() != "0")
                        .unwrap_or(true);
                    if is_online {
                        found.push(id);
                    }
                }
            }
            found.sort_unstable();
            found.dedup();
            found
        }
    };

    if online_cpus.is_empty() {
        return None;
    }

    let online_set: BTreeSet<usize> = online_cpus.iter().copied().collect();
    let logical_cpus = online_cpus.len();

    // Deduplicate SMT siblings: pick strictly the lowest online logical CPU per physical core.
    let mut physical_cores = BTreeSet::new();
    for &cpu in &online_cpus {
        let topo_dir = cpu_root.join(format!("cpu{cpu}/topology"));
        let siblings_text = fs::read_to_string(topo_dir.join("thread_siblings_list"))
            .or_else(|_| fs::read_to_string(topo_dir.join("core_cpus_list")));
        let canonical = match siblings_text {
            Ok(text) => parse_cpu_list(&text)
                .into_iter()
                .find(|s| online_set.contains(s))
                .unwrap_or(cpu),
            Err(_) => cpu,
        };
        physical_cores.insert(canonical);
    }

    if physical_cores.is_empty() {
        return None;
    }

    // Group physical cores by their L3 cache domain (`cache/index3` or matching `level == 3`).
    let mut domains: BTreeMap<Vec<usize>, (usize, Vec<usize>)> = BTreeMap::new();
    for &core_cpu in &physical_cores {
        let cache_dir = cpu_root.join(format!("cpu{core_cpu}/cache"));
        let l3_dir = find_l3_cache_dir(&cache_dir);
        let (domain_key, l3_bytes) = if let Some(dir) = l3_dir {
            let shared = fs::read_to_string(dir.join("shared_cpu_list"))
                .map(|t| parse_cpu_list(&t))
                .unwrap_or_default();
            let size = fs::read_to_string(dir.join("size"))
                .ok()
                .and_then(|t| parse_cache_size_bytes(&t))
                .unwrap_or(0);
            if shared.is_empty() {
                (Vec::new(), size)
            } else {
                (shared, size)
            }
        } else {
            (Vec::new(), 0)
        };

        let entry = domains.entry(domain_key).or_insert_with(|| (l3_bytes, Vec::new()));
        if l3_bytes > entry.0 {
            entry.0 = l3_bytes;
        }
        entry.1.push(core_cpu);
    }

    let ccds: Vec<CcdInfo> = domains
        .into_values()
        .map(|(l3_size_bytes, cores)| CcdInfo {
            id: 0,
            physical_cores: cores,
            l3_size_bytes,
        })
        .collect();

    return Some(CpuTopology::from_ccds(ccds, logical_cpus));

    fn find_l3_cache_dir(cache_dir: &Path) -> Option<PathBuf> {
        let index3 = cache_dir.join("index3");
        if is_l3_dir(&index3) {
            return Some(index3);
        }
        let entries = fs::read_dir(cache_dir).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if is_l3_dir(&path) {
                return Some(path);
            }
        }
        None
    }

    fn is_l3_dir(dir: &Path) -> bool {
        if !dir.is_dir() {
            return false;
        }
        let Ok(level) = fs::read_to_string(dir.join("level")) else {
            return false;
        };
        level.trim() == "3"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sysfs_cpu_lists_and_cache_sizes() {
        assert_eq!(
            parse_cpu_list("0-5,12-17\n"),
            vec![0, 1, 2, 3, 4, 5, 12, 13, 14, 15, 16, 17]
        );
        assert_eq!(parse_cpu_list("0,12"), vec![0, 12]);
        assert_eq!(parse_cpu_list("7"), vec![7]);
        assert_eq!(parse_cpu_list(""), Vec::<usize>::new());

        assert_eq!(parse_cache_size_bytes("98304K\n"), Some(96 * 1024 * 1024));
        assert_eq!(parse_cache_size_bytes("32768K"), Some(32 * 1024 * 1024));
        assert_eq!(parse_cache_size_bytes("32M"), Some(32 * 1024 * 1024));
        assert_eq!(parse_cache_size_bytes("1024"), Some(1024));
    }

    #[test]
    fn topology_orders_largest_l3_first_and_selects_physical_cores_only() {
        let topo = CpuTopology::from_ccds(
            vec![
                CcdInfo {
                    id: 99,
                    physical_cores: vec![6, 7, 8, 9, 10, 11],
                    l3_size_bytes: 32 * 1024 * 1024,
                },
                CcdInfo {
                    id: 42,
                    physical_cores: vec![5, 4, 3, 2, 1, 0],
                    l3_size_bytes: 96 * 1024 * 1024,
                },
            ],
            24,
        );
        assert_eq!(topo.ccd_count(), 2);
        assert_eq!(topo.ccds[0].id, 0);
        assert_eq!(topo.ccds[0].l3_size_mib(), 96);
        assert_eq!(topo.ccds[0].physical_cores, vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(topo.ccds[1].id, 1);
        assert_eq!(topo.ccds[1].l3_size_mib(), 32);
        assert_eq!(topo.ccds[1].physical_cores, vec![6, 7, 8, 9, 10, 11]);

        // StrictCcd capped at 24 must never exceed 12 physical cores.
        let strict_all = select_ccd_cpus(&topo, ParallelConfig::strict_ccd().with_max_threads(24));
        assert_eq!(strict_all, vec![vec![0, 1, 2, 3, 4, 5], vec![6, 7, 8, 9, 10, 11]]);

        // Balanced dual-CCD split for 7 threads: 4 on CCD0 (96 MiB), 3 on CCD1.
        let strict_7 = select_ccd_cpus(&topo, ParallelConfig::strict_ccd().with_max_threads(7));
        assert_eq!(strict_7, vec![vec![0, 1, 2, 3], vec![6, 7, 8]]);

        // SingleCcd0 / SingleCcd1
        assert_eq!(
            select_ccd_cpus(&topo, ParallelConfig::single_ccd0()),
            vec![vec![0, 1, 2, 3, 4, 5]]
        );
        assert_eq!(
            select_ccd_cpus(&topo, ParallelConfig::single_ccd1()),
            vec![vec![6, 7, 8, 9, 10, 11]]
        );
        assert_eq!(
            select_ccd_cpus(&topo, ParallelConfig::sequential()),
            vec![vec![0]]
        );
    }

    #[test]
    fn single_ccd_fallback_for_single_ccd1_policy() {
        let single = CpuTopology::from_ccds(
            vec![CcdInfo {
                id: 0,
                physical_cores: vec![0, 1, 2, 3],
                l3_size_bytes: 16 * 1024 * 1024,
            }],
            8,
        );
        assert_eq!(
            select_ccd_cpus(&single, ParallelConfig::single_ccd1()),
            vec![vec![0, 1, 2, 3]]
        );
    }

    #[test]
    fn classify_ccd_handles_asymmetric_symmetric_and_single_ccd_topologies() {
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
        assert!(asym.is_asymmetric_l3());
        assert_eq!(
            select_ccd_cpus(&asym, ParallelConfig::heterogeneous_ccd()),
            vec![vec![0, 1, 2, 3, 4, 5], vec![6, 7, 8, 9, 10, 11]]
        );

        let small = WorkingSetProfile {
            instance_bytes: 32 * 1024,
            aggregate_bytes: 256 * 1024,
        };
        let large_inst = WorkingSetProfile {
            instance_bytes: DEFAULT_VCACHE_INSTANCE_THRESHOLD,
            aggregate_bytes: DEFAULT_VCACHE_INSTANCE_THRESHOLD,
        };
        let large_agg = WorkingSetProfile {
            instance_bytes: 512 * 1024,
            aggregate_bytes: DEFAULT_VCACHE_AGGREGATE_THRESHOLD,
        };

        assert_eq!(asym.classify_ccd(small, CcdAffinity::VCacheCcd0, false), Some(0));
        assert_eq!(asym.classify_ccd(large_inst, CcdAffinity::ComputeCcd1, true), Some(1));
        assert_eq!(asym.classify_ccd(large_inst, CcdAffinity::Auto, false), Some(0));
        assert_eq!(asym.classify_ccd(large_agg, CcdAffinity::Auto, false), Some(0));
        assert_eq!(asym.classify_ccd(small, CcdAffinity::Auto, true), Some(1));
        assert_eq!(asym.classify_ccd(small, CcdAffinity::Auto, false), None);

        // Symmetric dual-CCD (32 MiB / 32 MiB) falls back to balanced StrictCcd (None).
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
        assert_eq!(sym.classify_ccd(large_inst, CcdAffinity::VCacheCcd0, true), None);
        assert_eq!(sym.classify_ccd(small, CcdAffinity::ComputeCcd1, true), None);
        assert_eq!(sym.classify_ccd(large_inst, CcdAffinity::Auto, true), None);

        // Single-CCD falls back to balanced placement (None).
        let single = CpuTopology::from_ccds(
            vec![CcdInfo {
                id: 0,
                physical_cores: vec![0, 1, 2, 3, 4, 5],
                l3_size_bytes: 96 * 1024 * 1024,
            }],
            12,
        );
        assert!(!single.is_asymmetric_l3());
        assert_eq!(single.classify_ccd(large_inst, CcdAffinity::VCacheCcd0, true), None);
    }
}
