//! Lock-free, scalable link between the audio thread, host, and panel.
//!
//! Improvements over the legacy link:
//! - Dynamically sized parameter cells with no 256-slider cap.
//! - Versioned host/panel mailboxes per parameter so concurrent `Engine::set_param`
//!   calls never silently overwrite an in-flight panel edit.
//! - Bidirectional meter probe cells (DSP <-> panel).
//! - Live atomic latency and tail counters.
//! - Typed host-to-panel state channel carrying live colourway/theme tokens and
//!   arbitrary structured values.
//! - Non-blocking popup menu request/response channel and dirty signaling.

use std::cell::UnsafeCell;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, RwLock};

/// How popup menus are dispatched for panels attached to a [`PanelLink`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HostMenuMode {
    #[default]
    Blocking,
    HostDeferred,
}

/// Logical rectangle anchoring a popup menu request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MenuRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl MenuRect {
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn bottom(self) -> i32 {
        self.y + self.height as i32
    }
}

/// One entry in a deferred popup menu request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuEntry {
    Item {
        id: i32,
        label: String,
        checked: bool,
        disabled: bool,
    },
    Separator,
    Submenu {
        label: String,
        items: Vec<MenuEntry>,
    },
}

/// Non-blocking popup menu request enqueued from a panel for host display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuRequest {
    pub id: u64,
    pub x: i32,
    pub y: i32,
    pub control_rect: Option<MenuRect>,
    pub items: Vec<MenuEntry>,
}

/// Host response for a previously enqueued [`MenuRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuResponse {
    pub id: u64,
    pub selected_id: i32,
}

/// Capacity of the panel-to-host gesture ring.
pub const GESTURE_CAP: usize = 1024;

/// Kind of a parameter gesture pushed by the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum GestureKind {
    Begin = 0,
    Change = 1,
    End = 2,
}

/// One parameter gesture. `param` is the 0-based parameter index.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GestureEvent {
    pub kind: GestureKind,
    pub param: u32,
    pub value: f64,
}

/// Lightweight atomic spin guard keeping shared `&self` access sound under concurrent callers.
///
/// Uncontended single-producer / single-consumer access succeeds on the first CAS with no syscalls.
struct AtomicGuard<'a> {
    flag: &'a AtomicBool,
}

impl<'a> AtomicGuard<'a> {
    #[inline]
    fn acquire(flag: &'a AtomicBool) -> Self {
        while flag
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            std::hint::spin_loop();
        }
        Self { flag }
    }
}

impl Drop for AtomicGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

/// Bounded ring of parameter gestures between the panel and host.
///
/// Wait-free on the uncontended SPSC fast path and sound under concurrent `&self` calls.
pub struct GestureRing {
    slots: Box<[UnsafeCell<GestureEvent>]>,
    head: AtomicUsize,
    tail: AtomicUsize,
    push_lock: AtomicBool,
    pop_lock: AtomicBool,
}

// SAFETY: `push_lock` serializes producers, `pop_lock` serializes consumers, and
// `head`/`tail` hand each slot to at most one side at a time.
unsafe impl Sync for GestureRing {}
unsafe impl Send for GestureRing {}

impl GestureRing {
    fn new() -> Self {
        let slots = (0..GESTURE_CAP)
            .map(|_| {
                UnsafeCell::new(GestureEvent {
                    kind: GestureKind::Change,
                    param: 0,
                    value: 0.0,
                })
            })
            .collect();
        Self {
            slots,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            push_lock: AtomicBool::new(false),
            pop_lock: AtomicBool::new(false),
        }
    }

    /// Pushes a gesture. Returns `false` when the ring is full.
    pub fn push(&self, event: GestureEvent) -> bool {
        let _guard = AtomicGuard::acquire(&self.push_lock);
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail.wrapping_sub(head) >= GESTURE_CAP {
            return false;
        }
        // SAFETY: `push_lock` guarantees exclusive producer access to slot `tail` until `tail + 1` is published.
        unsafe { *self.slots[tail % GESTURE_CAP].get() = event };
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        true
    }

    /// Pops the oldest gesture.
    pub fn pop(&self) -> Option<GestureEvent> {
        let _guard = AtomicGuard::acquire(&self.pop_lock);
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        // SAFETY: `pop_lock` guarantees exclusive consumer access to slot `head` until `head + 1` is published.
        let event = unsafe { *self.slots[head % GESTURE_CAP].get() };
        self.head.store(head.wrapping_add(1), Ordering::Release);
        Some(event)
    }

    pub fn len(&self) -> usize {
        self.tail
            .load(Ordering::Acquire)
            .wrapping_sub(self.head.load(Ordering::Acquire))
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

const DIRTY: u8 = 0b100;
const INDEX: u8 = 0b011;

/// Triple-buffered snapshot of one display buffer.
///
/// The writer never touches the buffer the reader holds. Atomic side guards keep
/// concurrent `&self` calls sound while staying lock-free on the SPSC fast path.
pub struct TripleBuffer {
    bufs: [UnsafeCell<Box<[f64]>>; 3],
    /// Index of the shared middle buffer, plus [`DIRTY`] when it holds new data.
    middle: AtomicU8,
    write: UnsafeCell<u8>,
    /// Index of the buffer with the snapshot that the writer published last. Before the
    /// first snapshot it names the front buffer, which holds the zeros that a reader sees.
    last: UnsafeCell<u8>,
    read: UnsafeCell<u8>,
    write_lock: AtomicBool,
    read_lock: AtomicBool,
    change_version: AtomicU64,
}

// SAFETY: `write_lock` serializes writers, `read_lock` serializes readers, and
// `middle` hands disjoint buffer slots between the writer and reader sides.
unsafe impl Sync for TripleBuffer {}
unsafe impl Send for TripleBuffer {}

impl TripleBuffer {
    pub fn new(len: usize) -> Self {
        let make = || UnsafeCell::new(vec![0.0; len].into_boxed_slice());
        Self {
            bufs: [make(), make(), make()],
            middle: AtomicU8::new(1),
            write: UnsafeCell::new(0),
            last: UnsafeCell::new(2),
            read: UnsafeCell::new(2),
            write_lock: AtomicBool::new(false),
            read_lock: AtomicBool::new(false),
            change_version: AtomicU64::new(0),
        }
    }

    pub fn len(&self) -> usize {
        // SAFETY: lengths never change after construction.
        unsafe { (&*self.bufs[0].get()).len() }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the monotonic change version of this display buffer.
    pub fn version(&self) -> u64 {
        self.change_version.load(Ordering::Acquire)
    }

    /// Copies `values` into the back buffer and publishes it. It returns `false` and
    /// publishes nothing when `values` equals the snapshot that it published last.
    pub fn publish(&self, values: &[f64]) -> bool {
        let _guard = AtomicGuard::acquire(&self.write_lock);
        // SAFETY: `write_lock` guarantees exclusive access to `write`, `last` and the back
        // buffer that `write` names. The buffer that `last` names is the middle buffer or
        // the front buffer. The reader only reads those two, and only this writer writes
        // a buffer, after it took the buffer back as its back buffer.
        unsafe {
            let last = &*self.bufs[*self.last.get() as usize].get();
            let n = values.len().min(last.len());
            let same = |a: &f64, b: &f64| a.to_bits() == b.to_bits();
            if last[..n].iter().zip(&values[..n]).all(|(a, b)| same(a, b))
                && last[n..].iter().all(|rest| same(rest, &0.0))
            {
                return false;
            }
            let w = *self.write.get();
            let buf = &mut *self.bufs[w as usize].get();
            buf[..n].copy_from_slice(&values[..n]);
            buf[n..].fill(0.0);
            let old = self.middle.swap(w | DIRTY, Ordering::AcqRel);
            *self.write.get() = old & INDEX;
            *self.last.get() = w;
        }
        self.change_version.fetch_add(1, Ordering::Release);
        true
    }

    /// Copies the newest published snapshot into `dst`.
    /// Returns the number of samples copied.
    pub fn read_into(&self, dst: &mut [f64]) -> usize {
        let _guard = AtomicGuard::acquire(&self.read_lock);
        // SAFETY: `read_lock` guarantees exclusive access to `read` and the front buffer it names.
        unsafe {
            if self.middle.load(Ordering::Acquire) & DIRTY != 0 {
                let r = *self.read.get();
                let old = self.middle.swap(r, Ordering::AcqRel);
                *self.read.get() = old & INDEX;
            }
            let buf = &*self.bufs[*self.read.get() as usize].get();
            let n = dst.len().min(buf.len());
            dst[..n].copy_from_slice(&buf[..n]);
            n
        }
    }
}

/// Versioned dual-mailbox parameter cell preventing concurrent host writes from
/// clobbering unacknowledged panel edits.
pub struct VersionedParamCell {
    host_value: AtomicU64,
    host_seq: AtomicU64,
    panel_value: AtomicU64,
    panel_seq: AtomicU64,
    panel_acked_seq: AtomicU64,
    change_version: AtomicU64,
}

impl VersionedParamCell {
    fn new(default: f64) -> Self {
        let bits = default.to_bits();
        Self {
            host_value: AtomicU64::new(bits),
            host_seq: AtomicU64::new(0),
            panel_value: AtomicU64::new(bits),
            panel_seq: AtomicU64::new(0),
            panel_acked_seq: AtomicU64::new(0),
            change_version: AtomicU64::new(0),
        }
    }

    /// Returns the monotonic change version of this parameter cell.
    pub fn change_version(&self) -> u64 {
        self.change_version.load(Ordering::Acquire)
    }

    /// Reads the effective parameter value, preferring any unacknowledged panel edit.
    pub fn read(&self) -> f64 {
        let panel_seq = self.panel_seq.load(Ordering::Acquire);
        let acked = self.panel_acked_seq.load(Ordering::Acquire);
        if panel_seq > acked {
            f64::from_bits(self.panel_value.load(Ordering::Acquire))
        } else {
            f64::from_bits(self.host_value.load(Ordering::Acquire))
        }
    }

    /// Reads the host-side value directly regardless of pending panel edits.
    pub fn read_host(&self) -> f64 {
        f64::from_bits(self.host_value.load(Ordering::Acquire))
    }

    /// Writes a new host/engine value without discarding an in-flight panel edit.
    /// Returns `true` when the host value changed.
    pub fn write_from_host(&self, value: f64) -> bool {
        let bits = value.to_bits();
        let prev = self.host_value.swap(bits, Ordering::AcqRel);
        if prev != bits {
            self.host_seq.fetch_add(1, Ordering::Release);
            self.change_version.fetch_add(1, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// Writes a new panel edit and bumps the panel sequence counter.
    pub fn write_from_panel(&self, value: f64) -> u64 {
        self.panel_value.store(value.to_bits(), Ordering::Release);
        let next = self.panel_seq.fetch_add(1, Ordering::AcqRel) + 1;
        self.change_version.fetch_add(1, Ordering::Release);
        next
    }

    /// Returns `true` when a panel edit has not yet been acknowledged by the engine/host.
    pub fn has_pending_panel_edit(&self) -> bool {
        self.panel_seq.load(Ordering::Acquire) > self.panel_acked_seq.load(Ordering::Acquire)
    }

    /// Consumes a pending panel edit, mirroring it into the host slot and acknowledging
    /// the observed sequence number. If another panel edit lands concurrently, its higher
    /// sequence number remains pending for the next poll.
    pub fn take_panel_edit(&self) -> Option<f64> {
        self.take_panel_edit_with_hook(|| {})
    }

    /// Consumes a pending panel edit and unconditionally advances `change_version` after
    /// storing `panel_acked_seq`.
    ///
    /// Advancing `change_version` on every cleared pending edit eliminates weak-ordering
    /// races where a frame records a concurrent host write's version while still reading
    /// the pending panel value, without adding any work on idle frames (which have no
    /// pending edits to acknowledge).
    fn take_panel_edit_with_hook(&self, before_ack: impl FnOnce()) -> Option<f64> {
        let seq = self.panel_seq.load(Ordering::Acquire);
        let acked = self.panel_acked_seq.load(Ordering::Acquire);
        if seq <= acked {
            return None;
        }
        let val_bits = self.panel_value.load(Ordering::Acquire);
        // Re-check sequence: if the panel wrote again while we read, capture the latest value
        // and only acknowledge what we actually observed.
        let latest_seq = self.panel_seq.load(Ordering::Acquire);
        let (final_bits, ack_target) = if latest_seq == seq {
            (val_bits, seq)
        } else {
            (self.panel_value.load(Ordering::Acquire), latest_seq)
        };
        self.host_value.store(final_bits, Ordering::Release);
        self.host_seq.fetch_add(1, Ordering::Release);
        before_ack();
        self.panel_acked_seq.store(ack_target, Ordering::Release);
        self.change_version.fetch_add(1, Ordering::Release);
        Some(f64::from_bits(final_bits))
    }

    /// Acknowledges panel edits up to `seq` without overwriting `host_value`.
    /// Returns `true` when at least one pending panel edit was cleared.
    pub fn ack_panel_edits(&self) -> bool {
        let seq = self.panel_seq.load(Ordering::Acquire);
        let prev = self.panel_acked_seq.swap(seq, Ordering::AcqRel);
        if prev < seq {
            self.change_version.fetch_add(1, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// Returns `(host_seq, panel_seq, panel_acked_seq)`.
    pub fn versions(&self) -> (u64, u64, u64) {
        (
            self.host_seq.load(Ordering::Acquire),
            self.panel_seq.load(Ordering::Acquire),
            self.panel_acked_seq.load(Ordering::Acquire),
        )
    }
}

/// Bidirectional atomic meter probe cell (DSP <-> panel).
pub struct MeterCell {
    dsp_value: AtomicU64,
    panel_value: AtomicU64,
    panel_seq: AtomicU64,
    panel_acked_seq: AtomicU64,
    change_version: AtomicU64,
}

impl MeterCell {
    fn new() -> Self {
        Self {
            dsp_value: AtomicU64::new(0.0f64.to_bits()),
            panel_value: AtomicU64::new(0.0f64.to_bits()),
            panel_seq: AtomicU64::new(0),
            panel_acked_seq: AtomicU64::new(0),
            change_version: AtomicU64::new(0),
        }
    }

    /// Returns the monotonic change version of this meter probe.
    pub fn change_version(&self) -> u64 {
        self.change_version.load(Ordering::Acquire)
    }

    /// Reads the current meter value (showing any unconsumed panel write first).
    pub fn read(&self) -> f64 {
        let seq = self.panel_seq.load(Ordering::Acquire);
        let acked = self.panel_acked_seq.load(Ordering::Acquire);
        if seq > acked {
            f64::from_bits(self.panel_value.load(Ordering::Acquire))
        } else {
            f64::from_bits(self.dsp_value.load(Ordering::Acquire))
        }
    }

    /// Publishes a value from the DSP audio thread. Returns `true` if the value changed.
    pub fn write_from_dsp(&self, value: f64) -> bool {
        let bits = value.to_bits();
        if self.dsp_value.swap(bits, Ordering::AcqRel) != bits {
            self.change_version.fetch_add(1, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// Writes a panel-side mutation (for example resetting a peak-hold meter) to sync back to DSP.
    pub fn write_from_panel(&self, value: f64) {
        self.panel_value.store(value.to_bits(), Ordering::Release);
        self.panel_seq.fetch_add(1, Ordering::AcqRel);
        self.change_version.fetch_add(1, Ordering::Release);
    }

    /// Consumes a pending panel-side write on the audio thread before running DSP.
    pub fn take_panel_write(&self) -> Option<f64> {
        let seq = self.panel_seq.load(Ordering::Acquire);
        let acked = self.panel_acked_seq.load(Ordering::Acquire);
        if seq <= acked {
            return None;
        }
        let bits = self.panel_value.load(Ordering::Acquire);
        self.dsp_value.store(bits, Ordering::Release);
        self.panel_acked_seq.store(seq, Ordering::Release);
        self.change_version.fetch_add(1, Ordering::Release);
        Some(f64::from_bits(bits))
    }
}

/// Typed host-to-panel state entry (live theme tokens, strings, numbers, bytes, JSON).
#[derive(Debug, Clone, PartialEq)]
pub enum HostStateValue {
    Bool(bool),
    Number(f64),
    String(String),
    Color { r: u8, g: u8, b: u8, a: u8 },
    Bytes(Vec<u8>),
    Json(String),
}

/// Live colourway, theme token overrides, and arbitrary typed host state passed to panels.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostPanelState {
    /// Active colourway identifier (for example `"black"`, `"warm-grey"`, `"light"`).
    pub colourway: Option<String>,
    /// Live theme token overrides keyed by token path.
    pub theme_tokens: BTreeMap<String, HostStateValue>,
    /// Arbitrary typed host-to-panel entries.
    pub entries: BTreeMap<String, HostStateValue>,
    /// Monotonic revision bumped on every mutation.
    pub revision: u64,
}

/// Shared state between one plug-in/device instance, host, and panel.
pub struct PanelLink {
    params: Vec<VersionedParamCell>,
    meters: Vec<MeterCell>,
    displays: Box<[TripleBuffer]>,
    /// Panel-to-host parameter gestures.
    pub gestures: GestureRing,
    latency: AtomicU32,
    tail: AtomicU32,
    panel_dirty: AtomicBool,
    /// The count of the changes that a panel shows. Each driver of the link compares it
    /// with the count at its last frame.
    panel_changes: AtomicU64,
    /// Monotonic counter bumped for link-wide changes (host state, theme, menus, or
    /// explicit [`Self::mark_panel_dirty`] calls) that affect every attached panel.
    global_changes: AtomicU64,
    host_state: RwLock<HostPanelState>,
    menu_mode: AtomicU8,
    menu_requests: Mutex<VecDeque<MenuRequest>>,
    menu_responses: Mutex<VecDeque<MenuResponse>>,
    next_menu_id: AtomicU64,
}

impl PanelLink {
    pub fn new(
        param_defaults: &[f64],
        meter_count: usize,
        display_lens: &[usize],
        latency: u32,
        tail: u32,
    ) -> Self {
        Self {
            params: param_defaults
                .iter()
                .map(|&v| VersionedParamCell::new(v))
                .collect(),
            meters: (0..meter_count).map(|_| MeterCell::new()).collect(),
            displays: display_lens.iter().map(|&n| TripleBuffer::new(n)).collect(),
            gestures: GestureRing::new(),
            latency: AtomicU32::new(latency),
            tail: AtomicU32::new(tail),
            panel_dirty: AtomicBool::new(true),
            panel_changes: AtomicU64::new(0),
            global_changes: AtomicU64::new(0),
            host_state: RwLock::new(HostPanelState::default()),
            menu_mode: AtomicU8::new(0),
            menu_requests: Mutex::new(VecDeque::new()),
            menu_responses: Mutex::new(VecDeque::new()),
            next_menu_id: AtomicU64::new(1),
        }
    }

    pub fn param_count(&self) -> usize {
        self.params.len()
    }

    /// Reads the current effective parameter value (preferring any unacknowledged panel edit).
    pub fn param(&self, index: usize) -> Option<f64> {
        self.params.get(index).map(VersionedParamCell::read)
    }

    /// Returns the monotonic change version of parameter `index`.
    pub fn param_version(&self, index: usize) -> Option<u64> {
        self.params
            .get(index)
            .map(VersionedParamCell::change_version)
    }

    /// Reads parameter `index` together with its version loaded before the value.
    pub fn param_versioned(&self, index: usize) -> Option<(f64, u64)> {
        let cell = self.params.get(index)?;
        let version = cell.change_version();
        Some((cell.read(), version))
    }

    /// Reads the host-side parameter mirror directly.
    pub fn host_param(&self, index: usize) -> Option<f64> {
        self.params.get(index).map(VersionedParamCell::read_host)
    }

    /// Writes a parameter value from the host/engine side without clobbering pending panel edits.
    pub fn set_param_from_host(&self, index: usize, value: f64) -> bool {
        match self.params.get(index) {
            Some(cell) => {
                if cell.write_from_host(value) {
                    self.mark_resource_dirty();
                }
                true
            }
            None => false,
        }
    }

    /// Alias for [`Self::set_param_from_host`].
    pub fn set_param(&self, index: usize, value: f64) -> bool {
        self.set_param_from_host(index, value)
    }

    /// Writes a parameter edit from the panel side with a monotonic sequence number.
    pub fn set_param_from_panel(&self, index: usize, value: f64) -> bool {
        match self.params.get(index) {
            Some(cell) => {
                cell.write_from_panel(value);
                self.mark_resource_dirty();
                true
            }
            None => false,
        }
    }

    /// Returns `true` when parameter `index` has a pending panel edit not yet acknowledged.
    pub fn has_pending_panel_edit(&self, index: usize) -> bool {
        self.params
            .get(index)
            .is_some_and(VersionedParamCell::has_pending_panel_edit)
    }

    /// Consumes and acknowledges any pending panel edit for parameter `index`.
    pub fn take_panel_edit(&self, index: usize) -> Option<f64> {
        let val = self.params.get(index)?.take_panel_edit()?;
        self.mark_resource_dirty();
        Some(val)
    }

    #[cfg(test)]
    fn take_panel_edit_with_hook(&self, index: usize, before_ack: impl FnOnce()) -> Option<f64> {
        let val = self
            .params
            .get(index)?
            .take_panel_edit_with_hook(before_ack)?;
        self.mark_resource_dirty();
        Some(val)
    }

    /// Acknowledges pending panel edits for parameter `index` without overwriting the host mirror.
    pub fn ack_panel_edits(&self, index: usize) {
        if let Some(cell) = self.params.get(index)
            && cell.ack_panel_edits()
        {
            self.mark_resource_dirty();
        }
    }

    /// Returns `(host_seq, panel_seq, panel_acked_seq)` for parameter `index`.
    pub fn param_versions(&self, index: usize) -> Option<(u64, u64, u64)> {
        self.params.get(index).map(VersionedParamCell::versions)
    }

    pub fn meter_count(&self) -> usize {
        self.meters.len()
    }

    pub fn meter(&self, index: usize) -> Option<f64> {
        self.meters.get(index).map(MeterCell::read)
    }

    /// Returns the monotonic change version of meter probe `index`.
    pub fn meter_version(&self, index: usize) -> Option<u64> {
        self.meters.get(index).map(MeterCell::change_version)
    }

    /// Reads meter probe `index` together with its version loaded before the value.
    pub fn meter_versioned(&self, index: usize) -> Option<(f64, u64)> {
        let cell = self.meters.get(index)?;
        let version = cell.change_version();
        Some((cell.read(), version))
    }

    /// Publishes a meter value from the DSP audio thread.
    pub fn set_meter_from_dsp(&self, index: usize, value: f64) -> bool {
        match self.meters.get(index) {
            Some(cell) => {
                if cell.write_from_dsp(value) {
                    self.mark_resource_dirty();
                }
                true
            }
            None => false,
        }
    }

    /// Alias for [`Self::set_meter_from_dsp`].
    pub fn set_meter(&self, index: usize, value: f64) -> bool {
        self.set_meter_from_dsp(index, value)
    }

    /// Writes a meter value from the panel to be synced back into the DSP before the next block.
    pub fn set_meter_from_panel(&self, index: usize, value: f64) -> bool {
        match self.meters.get(index) {
            Some(cell) => {
                cell.write_from_panel(value);
                self.mark_resource_dirty();
                true
            }
            None => false,
        }
    }

    /// Consumes a pending panel-written meter value on the audio thread.
    pub fn take_panel_meter_write(&self, index: usize) -> Option<f64> {
        let val = self.meters.get(index)?.take_panel_write()?;
        self.mark_resource_dirty();
        Some(val)
    }

    pub fn display_count(&self) -> usize {
        self.displays.len()
    }

    pub fn display_len(&self, index: usize) -> usize {
        self.displays.get(index).map_or(0, TripleBuffer::len)
    }

    /// Returns the monotonic change version of display buffer `index`.
    pub fn display_version(&self, index: usize) -> Option<u64> {
        self.displays.get(index).map(TripleBuffer::version)
    }

    /// Publishes display buffer `index`. Audio thread only.
    ///
    /// It marks the panel dirty only when `values` differs from the last snapshot, so a
    /// display that holds still asks for no frame. It returns `false` only for an
    /// `index` past the display buffers.
    pub fn publish_display(&self, index: usize, values: &[f64]) -> bool {
        match self.displays.get(index) {
            Some(d) => {
                if d.publish(values) {
                    self.mark_resource_dirty();
                }
                true
            }
            None => false,
        }
    }

    /// Reads display buffer `index` into `dst`. Panel thread only.
    pub fn read_display(&self, index: usize, dst: &mut [f64]) -> usize {
        self.displays.get(index).map_or(0, |d| d.read_into(dst))
    }

    /// Reads display buffer `index` into `dst` together with its version loaded before the read.
    pub fn read_display_versioned(&self, index: usize, dst: &mut [f64]) -> Option<(usize, u64)> {
        let display = self.displays.get(index)?;
        let version = display.version();
        Some((display.read_into(dst), version))
    }

    pub fn latency_samples(&self) -> u32 {
        self.latency.load(Ordering::Acquire)
    }

    pub fn set_latency_samples(&self, samples: u32) {
        self.latency.store(samples, Ordering::Release);
    }

    /// Tail length in samples; `u32::MAX` means infinite.
    pub fn tail_samples(&self) -> u32 {
        self.tail.load(Ordering::Acquire)
    }

    pub fn set_tail_samples(&self, samples: u32) {
        self.tail.store(samples, Ordering::Release);
    }

    /// Returns `true` when linked parameters, meters, displays, host state, or menus changed.
    pub fn is_panel_dirty(&self) -> bool {
        self.panel_dirty.load(Ordering::Acquire)
    }

    fn mark_resource_dirty(&self) {
        self.panel_changes.fetch_add(1, Ordering::AcqRel);
        self.panel_dirty.store(true, Ordering::Release);
    }

    /// Marks the panel as needing a repaint.
    pub fn mark_panel_dirty(&self) {
        self.global_changes.fetch_add(1, Ordering::AcqRel);
        self.mark_resource_dirty();
    }

    /// Returns the count of the changes that a panel shows. Each link mutation adds one.
    ///
    /// The dirty flag serves one reader, because [`PanelLink::take_panel_dirty`] clears it
    /// for every reader. The count serves any number of readers: each one keeps the count
    /// of its last frame, and it draws again when the count has moved on.
    pub fn panel_change_count(&self) -> u64 {
        self.panel_changes.load(Ordering::Acquire)
    }

    /// Returns the monotonic count of link-wide changes (host state, theme, menus, or
    /// explicit [`Self::mark_panel_dirty`] calls).
    pub fn global_change_count(&self) -> u64 {
        self.global_changes.load(Ordering::Acquire)
    }

    /// Clears and returns the previous dirty state.
    pub fn take_panel_dirty(&self) -> bool {
        self.panel_dirty.swap(false, Ordering::AcqRel)
    }

    /// Updates the active colourway name and marks the panel dirty.
    pub fn set_colourway(&self, colourway: impl Into<String>) {
        if let Ok(mut state) = self.host_state.write() {
            state.colourway = Some(colourway.into());
            state.revision += 1;
            self.mark_panel_dirty();
        }
    }

    /// Sets a live theme token override and marks the panel dirty.
    pub fn set_theme_token(&self, token: impl Into<String>, value: HostStateValue) {
        if let Ok(mut state) = self.host_state.write() {
            state.theme_tokens.insert(token.into(), value);
            state.revision += 1;
            self.mark_panel_dirty();
        }
    }

    /// Convenience helper for setting an RGBA theme color token override.
    pub fn set_theme_color(&self, token: impl Into<String>, r: u8, g: u8, b: u8, a: u8) {
        self.set_theme_token(token, HostStateValue::Color { r, g, b, a });
    }

    /// Removes a live theme token override and marks the panel dirty when present.
    pub fn remove_theme_token(&self, token: &str) -> Option<HostStateValue> {
        let mut state = self.host_state.write().ok()?;
        let removed = state.theme_tokens.remove(token);
        if removed.is_some() {
            state.revision += 1;
            self.mark_panel_dirty();
        }
        removed
    }

    /// Clears all live theme token overrides and marks the panel dirty when non-empty.
    pub fn clear_theme_tokens(&self) {
        if let Ok(mut state) = self.host_state.write()
            && !state.theme_tokens.is_empty()
        {
            state.theme_tokens.clear();
            state.revision += 1;
            self.mark_panel_dirty();
        }
    }

    /// Replaces the colourway (when `Some`) and all theme token overrides atomically.
    pub fn replace_theme_state(
        &self,
        colourway: Option<String>,
        theme_tokens: BTreeMap<String, HostStateValue>,
    ) {
        if let Ok(mut state) = self.host_state.write() {
            if let Some(name) = colourway {
                state.colourway = Some(name);
            }
            state.theme_tokens = theme_tokens;
            state.revision += 1;
            self.mark_panel_dirty();
        }
    }

    /// Sets an arbitrary typed host-to-panel state entry and marks the panel dirty.
    pub fn set_host_state(&self, key: impl Into<String>, value: HostStateValue) {
        if let Ok(mut state) = self.host_state.write() {
            state.entries.insert(key.into(), value);
            state.revision += 1;
            self.mark_panel_dirty();
        }
    }

    /// Removes a host-to-panel state entry.
    pub fn remove_host_state(&self, key: &str) -> Option<HostStateValue> {
        let mut state = self.host_state.write().ok()?;
        let removed = state.entries.remove(key);
        if removed.is_some() {
            state.revision += 1;
            self.mark_panel_dirty();
        }
        removed
    }

    /// Clones a snapshot of the current [`HostPanelState`].
    pub fn host_state(&self) -> HostPanelState {
        self.host_state
            .read()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    /// Reads the current [`HostPanelState`] without cloning.
    pub fn with_host_state<R>(&self, f: impl FnOnce(&HostPanelState) -> R) -> R {
        match self.host_state.read() {
            Ok(guard) => f(&guard),
            Err(poisoned) => f(&poisoned.into_inner()),
        }
    }

    /// Returns the monotonic revision of [`HostPanelState`].
    pub fn host_state_revision(&self) -> u64 {
        self.with_host_state(|s| s.revision)
    }

    /// Sets how popup menus are dispatched for panels attached to this link.
    pub fn set_menu_mode(&self, mode: HostMenuMode) {
        let raw = match mode {
            HostMenuMode::Blocking => 0,
            HostMenuMode::HostDeferred => 1,
        };
        self.menu_mode.store(raw, Ordering::Release);
    }

    pub fn menu_mode(&self) -> HostMenuMode {
        match self.menu_mode.load(Ordering::Acquire) {
            1 => HostMenuMode::HostDeferred,
            _ => HostMenuMode::Blocking,
        }
    }

    /// Allocates a unique monotonic menu request identifier.
    pub fn next_menu_request_id(&self) -> u64 {
        self.next_menu_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Enqueues a non-blocking menu request from the panel for the host to display.
    pub fn push_menu_request(&self, request: MenuRequest) {
        if let Ok(mut q) = self.menu_requests.lock() {
            q.push_back(request);
        }
    }

    /// Pops the oldest pending menu request for host display.
    pub fn pop_menu_request(&self) -> Option<MenuRequest> {
        self.menu_requests.lock().ok()?.pop_front()
    }

    /// Delivers a host-side menu selection response back to the panel.
    pub fn push_menu_response(&self, response: MenuResponse) {
        if let Ok(mut q) = self.menu_responses.lock() {
            q.push_back(response);
            self.mark_panel_dirty();
        }
    }

    /// Polls for a completed deferred menu response on the panel side.
    pub fn pop_menu_response(&self) -> Option<MenuResponse> {
        self.menu_responses.lock().ok()?.pop_front()
    }
}

/// Versions of the link resources read during one rendered panel frame.
///
/// Drivers reset this at frame start, record each slider, meter probe, and display
/// buffer read during the frame, and query [`Self::has_changes`] before repainting.
#[derive(Debug, Default, Clone)]
pub struct FrameReads {
    global_changes: u64,
    params: Vec<(usize, u64)>,
    meters: Vec<(usize, u64)>,
    displays: Vec<(usize, u64)>,
}

impl FrameReads {
    /// Resets the read set for a new frame and snapshots the link-wide change count.
    pub fn begin(&mut self, link: &PanelLink) {
        self.global_changes = link.global_change_count();
        self.params.clear();
        self.meters.clear();
        self.displays.clear();
    }

    /// Records a parameter read, preserving the earliest version seen in the frame.
    pub fn record_param(&mut self, index: usize, version: u64) {
        if !self.params.iter().any(|&(i, _)| i == index) {
            self.params.push((index, version));
        }
    }

    /// Records a meter probe read, preserving the earliest version seen in the frame.
    pub fn record_meter(&mut self, index: usize, version: u64) {
        if !self.meters.iter().any(|&(i, _)| i == index) {
            self.meters.push((index, version));
        }
    }

    /// Records a display buffer read, preserving the earliest version seen in the frame.
    pub fn record_display(&mut self, index: usize, version: u64) {
        if !self.displays.iter().any(|&(i, _)| i == index) {
            self.displays.push((index, version));
        }
    }

    /// Returns `true` when link-wide state or any resource read in the last frame changed.
    pub fn has_changes(&self, link: &PanelLink) -> bool {
        if link.global_change_count() != self.global_changes {
            return true;
        }
        if self
            .params
            .iter()
            .any(|&(i, v)| link.param_version(i).is_some_and(|cur| cur != v))
        {
            return true;
        }
        if self
            .meters
            .iter()
            .any(|&(i, v)| link.meter_version(i).is_some_and(|cur| cur != v))
        {
            return true;
        }
        self.displays
            .iter()
            .any(|&(i, v)| link.display_version(i).is_some_and(|cur| cur != v))
    }
}

/// Converts `pdc_delay` into a latency in whole samples.
pub fn latency_from_pdc(pdc_delay: Option<f64>) -> u32 {
    pdc_delay
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v.round() as u32)
        .unwrap_or(0)
}

/// Converts `ext_tail_size` into a tail in samples; `-1` means infinite.
pub fn tail_from_ext(ext_tail_size: Option<f64>) -> u32 {
    match ext_tail_size {
        Some(-1.0) => u32::MAX,
        Some(v) if v.is_finite() && v > 0.0 => v.round() as u32,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn gesture_ring_is_fifo_and_bounded() {
        let ring = GestureRing::new();
        for i in 0..GESTURE_CAP {
            assert!(ring.push(GestureEvent {
                kind: GestureKind::Change,
                param: i as u32,
                value: i as f64,
            }));
        }
        assert!(!ring.push(GestureEvent {
            kind: GestureKind::End,
            param: 0,
            value: 0.0,
        }));
        for i in 0..GESTURE_CAP {
            assert_eq!(ring.pop().map(|e| e.param), Some(i as u32));
        }
        assert!(ring.pop().is_none());
    }

    #[test]
    fn triple_buffer_reader_sees_latest_snapshot() {
        let tb = TripleBuffer::new(4);
        let mut dst = [9.0; 4];
        assert_eq!(tb.read_into(&mut dst), 4);
        assert_eq!(dst, [0.0; 4]);
        tb.publish(&[1.0, 2.0, 3.0, 4.0]);
        tb.publish(&[5.0, 6.0]);
        tb.read_into(&mut dst);
        assert_eq!(dst, [5.0, 6.0, 0.0, 0.0]);
        tb.read_into(&mut dst);
        assert_eq!(dst, [5.0, 6.0, 0.0, 0.0]);
    }

    fn run_single_writer_triple_buffer_check(
        tb: &Arc<TripleBuffer>,
        publish: fn(&TripleBuffer, &[f64]),
        deadline: std::time::Duration,
    ) -> Result<(), String> {
        use std::sync::Barrier;
        use std::time::Instant;

        const ITERATIONS: usize = 20_000;
        let start = Arc::new(Barrier::new(2));
        let writers_done = Arc::new(AtomicBool::new(false));

        let writer = {
            let tb = tb.clone();
            let start = start.clone();
            let writers_done = writers_done.clone();
            std::thread::spawn(move || {
                let mut frame = [0.0; 64];
                start.wait();
                for n in 1..=ITERATIONS {
                    frame.fill(n as f64);
                    publish(&tb, &frame);
                }
                writers_done.store(true, Ordering::Release);
            })
        };

        let mut dst = [0.0; 64];
        let mut last = 0.0;
        let mut observed_published = 0usize;
        start.wait();
        let deadline_at = Instant::now() + deadline;

        let check_read =
            |dst: &[f64; 64], last: &mut f64, observed: &mut usize| -> Result<(), String> {
                if !dst.iter().all(|&v| v == dst[0]) {
                    return Err(format!("torn snapshot: {dst:?}"));
                }
                if dst[0] < *last {
                    return Err(format!("snapshot went backwards: {} < {}", dst[0], *last));
                }
                if dst[0] > 0.0 {
                    *observed += 1;
                }
                *last = dst[0];
                Ok(())
            };

        let mut result = Ok(());
        while !writers_done.load(Ordering::Acquire) {
            if Instant::now() >= deadline_at {
                result = Err("writer did not finish before deadline".to_string());
                break;
            }
            tb.read_into(&mut dst);
            if let Err(err) = check_read(&dst, &mut last, &mut observed_published) {
                result = Err(err);
                break;
            }
        }
        writer.join().unwrap();

        if result.is_ok() {
            tb.read_into(&mut dst);
            result = check_read(&dst, &mut last, &mut observed_published);
        }
        if result.is_ok() && observed_published == 0 {
            return Err("reader never observed a published frame".to_string());
        }
        if result.is_ok() && dst[0] != ITERATIONS as f64 {
            return Err(format!(
                "final snapshot was {} instead of {}",
                dst[0], ITERATIONS
            ));
        }
        result
    }

    #[test]
    fn triple_buffer_never_tears_across_threads() {
        let tb = Arc::new(TripleBuffer::new(64));
        run_single_writer_triple_buffer_check(
            &tb,
            |tb, frame| {
                tb.publish(frame);
            },
            std::time::Duration::from_secs(5),
        )
        .unwrap();
    }

    #[test]
    fn triple_buffer_single_writer_check_fails_when_publication_is_disabled() {
        fn noop_publish(_tb: &TripleBuffer, _frame: &[f64]) {}
        let tb = Arc::new(TripleBuffer::new(64));
        let err = run_single_writer_triple_buffer_check(
            &tb,
            noop_publish,
            std::time::Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(
            err.contains("never observed"),
            "unexpected failure message: {err}"
        );
    }

    #[test]
    fn supports_more_than_256_parameters_and_preserves_concurrent_panel_edits() {
        let defaults: Vec<f64> = (0..320).map(|i| i as f64 * 0.5).collect();
        let link = PanelLink::new(&defaults, 2, &[4], 128, u32::MAX);
        assert_eq!(link.param_count(), 320);
        assert_eq!(link.param(319), Some(159.5));

        // Panel writes parameter 300; a concurrent host write with a stale value must not clobber it.
        assert!(link.set_param_from_panel(300, 42.0));
        assert!(link.has_pending_panel_edit(300));
        assert!(link.set_param_from_host(300, 1.0));
        assert_eq!(link.param(300), Some(42.0));
        assert_eq!(link.host_param(300), Some(1.0));

        // Engine consumes the pending panel edit.
        assert_eq!(link.take_panel_edit(300), Some(42.0));
        assert!(!link.has_pending_panel_edit(300));
        assert_eq!(link.param(300), Some(42.0));
        assert_eq!(link.host_param(300), Some(42.0));

        // Subsequent host write now takes effect cleanly.
        assert!(link.set_param_from_host(300, 99.0));
        assert_eq!(link.param(300), Some(99.0));
    }

    #[test]
    fn bidirectional_meter_and_dirty_signaling() {
        let link = PanelLink::new(&[0.0], 2, &[2], 0, 0);
        assert!(link.take_panel_dirty());
        assert!(!link.is_panel_dirty());

        assert!(link.set_meter_from_dsp(0, 0.85));
        assert!(link.is_panel_dirty());
        assert!(link.take_panel_dirty());
        assert_eq!(link.meter(0), Some(0.85));

        // Panel resets peak-hold meter to 0.0; audio thread picks it up cleanly.
        assert!(link.set_meter_from_panel(0, 0.0));
        assert!(link.is_panel_dirty());
        assert_eq!(link.meter(0), Some(0.0));
        assert_eq!(link.take_panel_meter_write(0), Some(0.0));
        assert_eq!(link.take_panel_meter_write(0), None);
    }

    #[test]
    fn a_display_marks_the_panel_dirty_only_when_its_content_changes() {
        let link = PanelLink::new(&[0.0], 0, &[3], 0, 0);
        link.take_panel_dirty();

        // The first snapshot equals the zeros that a reader sees before it.
        assert!(link.publish_display(0, &[0.0, 0.0, 0.0]));
        assert!(!link.is_panel_dirty());

        assert!(link.publish_display(0, &[1.0, 2.0, 3.0]));
        assert!(link.take_panel_dirty());
        assert!(link.publish_display(0, &[1.0, 2.0, 3.0]));
        assert!(!link.is_panel_dirty());

        // An old snapshot comes back. The reader holds the newer one, so it is a change.
        assert!(link.publish_display(0, &[0.0, 0.0, 0.0]));
        assert!(link.take_panel_dirty());
        assert!(link.publish_display(0, &[1.0, 2.0, 3.0]));
        assert!(link.take_panel_dirty());
        let mut seen = [9.0; 3];
        assert_eq!(link.read_display(0, &mut seen), 3);
        assert_eq!(seen, [1.0, 2.0, 3.0]);

        // A short snapshot fills the rest with zeros, and that counts.
        assert!(link.publish_display(0, &[1.0, 2.0]));
        assert!(link.take_panel_dirty());
        assert!(link.publish_display(0, &[1.0, 2.0]));
        assert!(!link.is_panel_dirty());
        assert_eq!(link.read_display(0, &mut seen), 3);
        assert_eq!(seen, [1.0, 2.0, 0.0]);
    }

    #[test]
    fn host_panel_state_and_non_blocking_menu_channel() {
        let link = PanelLink::new(&[0.0], 0, &[], 0, 0);
        link.take_panel_dirty();

        link.set_colourway("light");
        link.set_theme_color("surface.bg", 240, 240, 242, 255);
        link.set_host_state("preset_name", HostStateValue::String("Init".to_string()));
        link.set_host_state("bpm", HostStateValue::Number(128.0));
        link.set_host_state("payload", HostStateValue::Json("{\"ok\":true}".to_string()));
        assert!(link.is_panel_dirty());

        let state = link.host_state();
        assert_eq!(state.colourway.as_deref(), Some("light"));
        assert_eq!(
            state.theme_tokens.get("surface.bg"),
            Some(&HostStateValue::Color {
                r: 240,
                g: 240,
                b: 242,
                a: 255
            })
        );
        assert_eq!(
            state.entries.get("preset_name"),
            Some(&HostStateValue::String("Init".to_string()))
        );
        assert!(state.revision >= 5);

        link.set_menu_mode(HostMenuMode::HostDeferred);
        assert_eq!(link.menu_mode(), HostMenuMode::HostDeferred);
        let id = link.next_menu_request_id();
        let rect = MenuRect::new(10, 4, 80, 16);
        link.push_menu_request(MenuRequest {
            id,
            x: rect.x,
            y: rect.bottom(),
            control_rect: Some(rect),
            items: vec![MenuEntry::Item {
                id: 1,
                label: "Option A".to_string(),
                checked: false,
                disabled: false,
            }],
        });
        let req = link.pop_menu_request().expect("queued menu request");
        assert_eq!(req.id, id);
        assert_eq!((req.x, req.y), (10, 20));
        assert_eq!(req.control_rect, Some(rect));

        link.take_panel_dirty();
        link.push_menu_response(MenuResponse { id, selected_id: 1 });
        assert!(link.is_panel_dirty());
        assert_eq!(
            link.pop_menu_response(),
            Some(MenuResponse { id, selected_id: 1 })
        );
    }

    #[test]
    fn link_round_trips_params_meters_displays_and_dynamic_latency() {
        let link = PanelLink::new(&[0.5, 1.0], 1, &[2], 128, u32::MAX);
        assert_eq!(link.param(1), Some(1.0));
        assert!(link.set_param(0, 0.25));
        assert_eq!(link.param(0), Some(0.25));
        assert!(!link.set_param(5, 0.0));
        assert!(link.set_meter(0, 0.9));
        assert_eq!(link.meter(0), Some(0.9));
        assert!(link.publish_display(0, &[3.0, 4.0]));
        let mut dst = [0.0; 2];
        assert_eq!(link.read_display(0, &mut dst), 2);
        assert_eq!(dst, [3.0, 4.0]);
        assert_eq!(link.latency_samples(), 128);
        link.set_latency_samples(64);
        assert_eq!(link.latency_samples(), 64);
        assert_eq!(link.tail_samples(), u32::MAX);
        link.set_tail_samples(512);
        assert_eq!(link.tail_samples(), 512);
        assert_eq!(latency_from_pdc(Some(127.6)), 128);
        assert_eq!(tail_from_ext(Some(-1.0)), u32::MAX);
        assert_eq!(tail_from_ext(None), 0);
    }

    fn run_gesture_ring_contention_check(
        drop_param: Option<u32>,
        deadline: std::time::Duration,
    ) -> Result<(), String> {
        use std::sync::Barrier;
        use std::time::Instant;

        const PRODUCERS: u32 = 4;
        const PER_PRODUCER: u32 = 500;
        const CONSUMERS: usize = 2;
        const TOTAL_EXPECTED: usize = (PRODUCERS * PER_PRODUCER) as usize;

        let ring = Arc::new(GestureRing::new());
        let start = Arc::new(Barrier::new(PRODUCERS as usize + CONSUMERS));
        let deadline_at = Instant::now() + deadline;
        let producers_done = Arc::new(AtomicUsize::new(0));
        let timed_out = Arc::new(AtomicBool::new(false));

        let producers: Vec<_> = (0..PRODUCERS)
            .map(|tid| {
                let r = ring.clone();
                let start = start.clone();
                let producers_done = producers_done.clone();
                let timed_out = timed_out.clone();
                std::thread::spawn(move || {
                    start.wait();
                    for i in 0..PER_PRODUCER {
                        let id = tid * 1000 + i;
                        if drop_param == Some(id) {
                            continue;
                        }
                        let ev = GestureEvent {
                            kind: GestureKind::Change,
                            param: id,
                            value: f64::from(id),
                        };
                        while !r.push(ev) {
                            if Instant::now() >= deadline_at {
                                timed_out.store(true, Ordering::Release);
                                producers_done.fetch_add(1, Ordering::AcqRel);
                                return;
                            }
                            std::thread::yield_now();
                        }
                    }
                    producers_done.fetch_add(1, Ordering::AcqRel);
                })
            })
            .collect();

        let popped = Arc::new(std::sync::Mutex::new(Vec::with_capacity(TOTAL_EXPECTED)));
        let mismatch = Arc::new(std::sync::Mutex::new(None::<String>));
        let consumers: Vec<_> = (0..CONSUMERS)
            .map(|_| {
                let r = ring.clone();
                let out = popped.clone();
                let start = start.clone();
                let producers_done = producers_done.clone();
                let mismatch = mismatch.clone();
                std::thread::spawn(move || {
                    start.wait();
                    loop {
                        if let Some(ev) = r.pop() {
                            if ev.value != f64::from(ev.param) {
                                *mismatch.lock().unwrap() = Some(format!(
                                    "corrupted gesture payload: param={} value={}",
                                    ev.param, ev.value
                                ));
                                break;
                            }
                            let mut g = out.lock().unwrap();
                            g.push(ev.param);
                            if g.len() >= TOTAL_EXPECTED {
                                break;
                            }
                        } else if out.lock().unwrap().len() >= TOTAL_EXPECTED
                            || Instant::now() >= deadline_at
                            || (producers_done.load(Ordering::Acquire) == PRODUCERS as usize
                                && r.is_empty())
                        {
                            break;
                        } else {
                            std::thread::yield_now();
                        }
                    }
                })
            })
            .collect();

        for p in producers {
            p.join().unwrap();
        }
        for c in consumers {
            c.join().unwrap();
        }

        if let Some(err) = mismatch.lock().unwrap().take() {
            return Err(err);
        }
        if timed_out.load(Ordering::Acquire) {
            return Err("producer timed out waiting for ring space".to_string());
        }

        let mut received = popped.lock().unwrap().clone();
        received.sort_unstable();
        let expected: Vec<u32> = (0..PRODUCERS)
            .flat_map(|tid| (0..PER_PRODUCER).map(move |i| tid * 1000 + i))
            .collect();
        if received != expected {
            return Err(format!(
                "received {} gestures; expected {} exact IDs",
                received.len(),
                expected.len()
            ));
        }
        Ok(())
    }

    #[test]
    fn gesture_ring_is_sound_under_concurrent_multi_producer_and_multi_consumer() {
        run_gesture_ring_contention_check(None, std::time::Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn gesture_ring_check_fails_within_deadline_when_a_gesture_is_dropped() {
        let start = std::time::Instant::now();
        let err =
            run_gesture_ring_contention_check(Some(1042), std::time::Duration::from_millis(150))
                .unwrap_err();
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "dropped gesture check exceeded deadline bound"
        );
        assert!(
            err.contains("received 1999 gestures"),
            "unexpected error for dropped gesture: {err}"
        );
    }

    fn run_multi_writer_triple_buffer_check(
        tb: &Arc<TripleBuffer>,
        publish: fn(&TripleBuffer, &[f64]),
        deadline: std::time::Duration,
    ) -> Result<(), String> {
        use std::sync::Barrier;
        use std::time::Instant;

        const WRITERS: usize = 3;
        const READERS: usize = 3;
        const ITERATIONS: usize = 2_000;

        let start = Arc::new(Barrier::new(WRITERS + READERS));
        let done = Arc::new(AtomicBool::new(false));
        let deadline_at = Instant::now() + deadline;

        let writers: Vec<_> = (1..=WRITERS)
            .map(|tid| {
                let tb = tb.clone();
                let start = start.clone();
                std::thread::spawn(move || {
                    let mut buf = [0.0; 32];
                    start.wait();
                    for n in 1..=ITERATIONS {
                        buf.fill((tid * 100_000 + n) as f64);
                        publish(&tb, &buf);
                    }
                })
            })
            .collect();

        let readers: Vec<_> = (0..READERS)
            .map(|reader_idx| {
                let tb = tb.clone();
                let done = done.clone();
                let start = start.clone();
                std::thread::spawn(move || -> Result<(), String> {
                    let mut dst = [0.0; 32];
                    let mut observed = 0usize;
                    let check = |n: usize,
                                 dst: &[f64; 32],
                                 observed: &mut usize|
                     -> Result<(), String> {
                        if n != 32 {
                            return Err(format!(
                                "reader {reader_idx} read {n} samples instead of 32"
                            ));
                        }
                        if !dst.iter().all(|&v| v == dst[0]) {
                            return Err(format!("reader {reader_idx} saw torn snapshot: {dst:?}"));
                        }
                        if dst[0] > 0.0 {
                            let val = dst[0] as usize;
                            let tid = val / 100_000;
                            let seq = val % 100_000;
                            if !(1..=WRITERS).contains(&tid) || !(1..=ITERATIONS).contains(&seq) {
                                return Err(format!(
                                    "reader {reader_idx} saw invalid frame value {}",
                                    dst[0]
                                ));
                            }
                            *observed += 1;
                        }
                        Ok(())
                    };

                    start.wait();
                    while !done.load(Ordering::Acquire) {
                        if Instant::now() >= deadline_at {
                            return Err(format!("reader {reader_idx} timed out"));
                        }
                        let n = tb.read_into(&mut dst);
                        check(n, &dst, &mut observed)?;
                    }
                    let n = tb.read_into(&mut dst);
                    check(n, &dst, &mut observed)?;
                    if observed == 0 {
                        return Err(format!(
                            "reader {reader_idx} never observed published producer data"
                        ));
                    }
                    Ok(())
                })
            })
            .collect();

        for w in writers {
            w.join().unwrap();
        }
        done.store(true, Ordering::Release);
        for r in readers {
            r.join().unwrap()?;
        }
        Ok(())
    }

    #[test]
    fn triple_buffer_is_sound_under_concurrent_multi_writer_and_multi_reader() {
        let tb = Arc::new(TripleBuffer::new(32));
        run_multi_writer_triple_buffer_check(
            &tb,
            |tb, frame| {
                tb.publish(frame);
            },
            std::time::Duration::from_secs(5),
        )
        .unwrap();
    }

    #[test]
    fn triple_buffer_multi_writer_check_fails_when_publication_is_disabled() {
        fn noop_publish(_tb: &TripleBuffer, _frame: &[f64]) {}
        let tb = Arc::new(TripleBuffer::new(32));
        let err = run_multi_writer_triple_buffer_check(
            &tb,
            noop_publish,
            std::time::Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(
            err.contains("never observed published producer data"),
            "unexpected failure message: {err}"
        );
    }

    #[test]
    fn take_panel_edit_advances_version_when_intervening_host_write_is_exposed_by_ack() {
        let link = PanelLink::new(&[0.5], 0, &[], 0, 0);
        assert!(link.set_param_from_panel(0, 0.8));

        let mut reads = FrameReads::default();
        let taken = link.take_panel_edit_with_hook(0, || {
            // Interleaving: host automation updates the slider after `take_panel_edit`
            // mirrored `0.8` into `host_value`, before `panel_acked_seq` is stored.
            assert!(link.set_param_from_host(0, 0.2));

            // A frame running in this window records the host write's version while
            // still reading the unacknowledged panel value (`0.8`).
            reads.begin(&link);
            let (val, ver) = link.param_versioned(0).expect("param 0");
            assert_eq!(val, 0.8);
            reads.record_param(0, ver);
        });
        assert_eq!(taken, Some(0.8));

        // Once the ack lands, `param(0)` exposes the host value `0.2` and `FrameReads`
        // must detect the change so the panel repaints instead of staying stale at `0.8`.
        assert_eq!(link.param(0), Some(0.2));
        assert!(
            reads.has_changes(&link),
            "FrameReads must detect host value exposed by take_panel_edit ack"
        );

        // Clearing any pending edit unconditionally advances `change_version` to avoid
        // weak-ordering races; subsequent no-op polls when idle leave `FrameReads` clean.
        assert!(link.set_param_from_panel(0, 0.6));
        reads.begin(&link);
        let (val, ver) = link.param_versioned(0).expect("param 0");
        assert_eq!(val, 0.6);
        reads.record_param(0, ver);
        assert_eq!(link.take_panel_edit(0), Some(0.6));
        assert_eq!(link.param(0), Some(0.6));
        assert!(
            reads.has_changes(&link),
            "clearing a pending panel edit must advance param version unconditionally"
        );

        // Once settled with no pending edits, idle `take_panel_edit` / `ack_panel_edits`
        // must not advance version or dirty the panel.
        reads.begin(&link);
        let (val, ver) = link.param_versioned(0).expect("param 0");
        assert_eq!(val, 0.6);
        reads.record_param(0, ver);
        assert_eq!(link.take_panel_edit(0), None);
        link.ack_panel_edits(0);
        assert!(
            !reads.has_changes(&link),
            "idle take_panel_edit/ack_panel_edits with no pending edit must leave panel clean"
        );

        // `ack_panel_edits` clearing a pending edit must advance version and mark reads dirty.
        assert!(link.set_param_from_panel(0, 0.9));
        reads.begin(&link);
        let (val, ver) = link.param_versioned(0).expect("param 0");
        assert_eq!(val, 0.9);
        reads.record_param(0, ver);
        link.ack_panel_edits(0);
        assert_eq!(link.param(0), Some(0.6));
        assert!(
            reads.has_changes(&link),
            "ack_panel_edits clearing a pending edit must mark reads dirty"
        );

        // `take_panel_meter_write` clearing a pending meter write must also advance meter
        // version, while an idle call with no pending write leaves reads clean.
        let meter_link = PanelLink::new(&[], 1, &[], 0, 0);
        assert!(meter_link.set_meter_from_panel(0, 0.4));
        reads.begin(&meter_link);
        let (mval, mver) = meter_link.meter_versioned(0).expect("meter 0");
        assert_eq!(mval, 0.4);
        reads.record_meter(0, mver);
        assert_eq!(meter_link.take_panel_meter_write(0), Some(0.4));
        assert!(
            reads.has_changes(&meter_link),
            "clearing a pending meter write must advance meter version unconditionally"
        );
        reads.begin(&meter_link);
        let (_, mver2) = meter_link.meter_versioned(0).expect("meter 0");
        reads.record_meter(0, mver2);
        assert_eq!(meter_link.take_panel_meter_write(0), None);
        assert!(
            !reads.has_changes(&meter_link),
            "idle take_panel_meter_write must leave panel clean"
        );
    }
}
