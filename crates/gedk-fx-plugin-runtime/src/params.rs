//! nih-plug parameters built from [`ParamSpec`]s at run time.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use nih_plug::prelude::*;

use crate::engine::{Engine, hex_decode, hex_encode};
use crate::spec::{
    EffectSpec, MIN_EDITOR_SIZE, ParamKind, ParamSpec, clamp_editor_size, decimals_for_step,
    default_editor_size, pack_editor_size, parse_editor_size, unpack_editor_size,
};

/// Key under which the JSFX `serialize` state is stored.
pub const SERIALIZE_KEY: &str = "gedk-fx-serialize";

/// Key under which a resizable editor's logical `(width, height)` is persisted.
pub const EDITOR_SIZE_KEY: &str = "gedk-fx-editor-size";

/// Callback invoked by plug-in-initiated resize paths (e.g. VST3 `IPlugFrame::resizeView`)
/// to ask the host to resize the outer view to logical `(width, height)`. Returns `true`
/// only when the host explicitly accepts the resize (`kResultOk`).
pub type HostResizeRequester = Arc<dyn Fn(u32, u32) -> bool + Send + Sync>;

/// Lightweight thread-safe trigger that wakes a host GUI-thread callback (e.g. CLAP
/// `host->request_callback(host)`) when an off-GUI-thread tick queues a resize or restore.
pub type GuiCallbackTrigger = Arc<dyn Fn() + Send + Sync>;

/// Type-erased hook used by thin CLAP and VST3 format wrappers to query constraints and apply
/// host-driven editor resizes to the corresponding [`GedkParams`] and open editor window.
pub trait HostResizeTarget: Send + Sync {
    /// Returns `true` when the panel supports resizing (`EffectSpec::UI_SIZES.is_some()`).
    fn can_resize(&self) -> bool;
    /// Minimum logical `(width, height)` when resizable, or fixed `UI_SIZE` otherwise.
    fn min_size(&self) -> (u32, u32);
    /// Current persisted logical `(width, height)`.
    fn current_size(&self) -> (u32, u32);
    /// Clamps logical `(width, height)` to valid bounds for this plug-in.
    fn clamp_size(&self, width: u32, height: u32) -> (u32, u32);
    /// Applies a host-requested logical `(width, height)`, persisting it and resizing any
    /// currently open editor window before its next frame.
    fn apply_host_size(&self, width: u32, height: u32) -> (u32, u32);
    /// Registers a host-specific resize requester owned by `owner` (used by VST3
    /// `GedkVst3View` to call `IPlugFrame::resizeView` with the outer `IPlugView` pointer).
    fn set_host_resize_requester(&self, owner: u64, requester: HostResizeRequester);
    /// Clears the host-specific resize requester only when still owned by `owner`.
    fn clear_host_resize_requester(&self, owner: u64);
    /// When `true`, `NihBackend` must never fall back to `nih-plug`'s `GuiContext::request_resize()`
    /// if no outer format requester is active (prevents VST3 from passing the inner `WrapperView`
    /// pointer to `IPlugFrame::resizeView`).
    fn set_disallow_nih_resize_fallback(&self, disallow: bool);
    /// Installs or clears the thread-safe host GUI-thread wakeup trigger (e.g. CLAP
    /// `host->request_callback`).
    fn set_gui_callback_trigger(&self, trigger: Option<GuiCallbackTrigger>);
    /// Drains any pending off-thread corner-drag resize or live state restore on the host
    /// GUI thread.
    fn drain_pending_gui_resize(&self);
    /// Registers a cleanup callback run when the owning [`GedkParams`] drops.
    fn register_cleanup(&self, cleanup: Box<dyn FnOnce() + Send>);
    #[cfg(test)]
    fn test_queue_off_thread_resize(&self, width: u32, height: u32);
    #[cfg(test)]
    fn test_queue_off_thread_restore(&self);
    #[cfg(test)]
    fn test_deserialize_editor_size(&self, width: u32, height: u32);
}

pub(crate) type LiveResizeHook = Arc<dyn Fn(u32, u32) -> (u32, u32) + Send + Sync>;
pub(crate) type GuiResizeDrainHook = Arc<dyn Fn() + Send + Sync>;

/// One host-visible parameter.
pub enum ParamSlot {
    Float(FloatParam),
    Int(IntParam),
    Bool(BoolParam),
}

impl ParamSlot {
    pub fn ptr(&self) -> ParamPtr {
        match self {
            ParamSlot::Float(p) => p.as_ptr(),
            ParamSlot::Int(p) => p.as_ptr(),
            ParamSlot::Bool(p) => p.as_ptr(),
        }
    }

    /// Current plain value, including host modulation.
    pub fn plain(&self) -> f64 {
        match self {
            ParamSlot::Float(p) => f64::from(p.modulated_plain_value()),
            ParamSlot::Int(p) => f64::from(p.modulated_plain_value()),
            ParamSlot::Bool(p) => {
                if p.modulated_plain_value() {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }
}

fn build_slot(p: &ParamSpec) -> ParamSlot {
    match p.kind {
        ParamKind::Toggle => {
            let mut param = BoolParam::new(p.name, p.default >= 0.5);
            if p.hidden {
                param = param.hide();
            }
            ParamSlot::Bool(param)
        }
        ParamKind::Choice => {
            let min = p.min.round() as i32;
            let max = (p.max.round() as i32).max(min);
            let choices = p.choices;
            let mut param = IntParam::new(
                p.name,
                (p.default.round() as i32).clamp(min, max),
                IntRange::Linear { min, max },
            )
            .with_value_to_string(Arc::new(move |v| {
                choices
                    .get((v - min) as usize)
                    .map_or_else(|| v.to_string(), |c| (*c).to_string())
            }))
            .with_string_to_value(Arc::new(move |s| {
                let s = s.trim();
                choices
                    .iter()
                    .position(|c| c.eq_ignore_ascii_case(s))
                    .map(|i| i as i32 + min)
                    .or_else(|| s.parse().ok())
            }));
            if p.hidden {
                param = param.hide();
            }
            ParamSlot::Int(param)
        }
        ParamKind::Continuous => {
            let (min, max) = (p.min as f32, p.max as f32);
            let range = if p.is_log() && min > 0.0 && max > min {
                FloatRange::Skewed {
                    min,
                    max,
                    factor: FloatRange::skew_factor(-2.0),
                }
            } else {
                FloatRange::Linear {
                    min,
                    max: max.max(min),
                }
            };
            let decimals = decimals_for_step(p.step);
            let unit = p.unit;
            let mut param = FloatParam::new(p.name, p.default as f32, range)
                .with_unit(unit)
                .with_value_to_string(Arc::new(move |v| format!("{v:.decimals$}")))
                .with_string_to_value(Arc::new(move |s| {
                    s.trim().trim_end_matches(unit).trim().parse().ok()
                }));
            if p.hidden {
                param = param.hide();
            }
            ParamSlot::Float(param)
        }
    }
}

/// Parameter set for one effect instance.
pub struct GedkParams<S: EffectSpec> {
    slots: Vec<ParamSlot>,
    ids: Vec<String>,
    engine: Arc<Mutex<Engine<S>>>,
    /// Current logical editor `(width, height)` packed with [`pack_editor_size`].
    editor_size: AtomicU64,
    /// Bumped whenever [`Params::deserialize_fields`] updates the saved editor size.
    editor_size_restored_rev: AtomicU64,
    /// Optional resize hook for the currently open editor window (used by host-driven
    /// CLAP `set_size` and VST3 `on_size` callbacks).
    live_editor_resize: Mutex<Option<LiveResizeHook>>,
    /// Optional host-specific resize requester tagged with its owning view token (used by
    /// VST3 `GedkVst3View`).
    host_resize_requester: Mutex<Option<(u64, HostResizeRequester)>>,
    /// Prevents falling back to `nih-plug`'s `GuiContext::request_resize()` on wrapped VST3
    /// instances where `nih-plug` would pass its inner `WrapperView` pointer.
    disallow_nih_resize_fallback: AtomicBool,
    /// Monotonic counter incremented each time [`HostResizeTarget::apply_host_size`] runs.
    host_resize_seq: AtomicU64,
    /// Latest coalesced corner-drag resize queued from an off-GUI-thread tick (`0` = none).
    pending_gui_resize: AtomicU64,
    /// Set when an off-GUI-thread tick notices a restored size awaiting GUI-thread negotiation.
    pending_gui_restore: AtomicBool,
    /// Thread-safe trigger waking a host GUI-thread callback (e.g. CLAP `request_callback`).
    gui_callback_trigger: Mutex<Option<GuiCallbackTrigger>>,
    /// Weak-backed drain hook registered while an editor window is open.
    gui_resize_drain: Mutex<Option<GuiResizeDrainHook>>,
    /// Wrapper-registered cleanup callbacks run when this parameter set drops.
    cleanup_hooks: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
}

impl<S: EffectSpec> Drop for GedkParams<S> {
    fn drop(&mut self) {
        if let Ok(mut hooks) = self.cleanup_hooks.lock() {
            for hook in hooks.drain(..) {
                hook();
            }
        }
    }
}

impl<S: EffectSpec> GedkParams<S> {
    pub fn new(engine: Arc<Mutex<Engine<S>>>) -> Self {
        let (w, h) = default_editor_size::<S>();
        Self {
            slots: S::PARAMS.iter().map(build_slot).collect(),
            ids: S::PARAMS.iter().map(|p| format!("s{}", p.number)).collect(),
            engine,
            editor_size: AtomicU64::new(pack_editor_size(w, h)),
            editor_size_restored_rev: AtomicU64::new(0),
            live_editor_resize: Mutex::new(None),
            host_resize_requester: Mutex::new(None),
            disallow_nih_resize_fallback: AtomicBool::new(false),
            host_resize_seq: AtomicU64::new(0),
            pending_gui_resize: AtomicU64::new(0),
            pending_gui_restore: AtomicBool::new(false),
            gui_callback_trigger: Mutex::new(None),
            gui_resize_drain: Mutex::new(None),
            cleanup_hooks: Mutex::new(Vec::new()),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn set_live_editor_resize(&self, hook: Option<LiveResizeHook>) {
        if let Ok(mut slot) = self.live_editor_resize.lock() {
            *slot = hook;
        }
    }

    #[allow(dead_code)]
    pub(crate) fn set_gui_resize_drain(&self, hook: Option<GuiResizeDrainHook>) {
        if let Ok(mut slot) = self.gui_resize_drain.lock() {
            *slot = hook;
        }
    }

    pub(crate) fn host_resize_requester(&self) -> Option<HostResizeRequester> {
        self.host_resize_requester
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(|(_, req)| req.clone()))
    }

    pub(crate) fn disallow_nih_resize_fallback(&self) -> bool {
        self.disallow_nih_resize_fallback.load(Ordering::Acquire)
    }

    pub(crate) fn host_resize_seq(&self) -> u64 {
        self.host_resize_seq.load(Ordering::Acquire)
    }

    pub(crate) fn gui_callback_trigger(&self) -> Option<GuiCallbackTrigger> {
        self.gui_callback_trigger
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
    }

    #[cfg(test)]
    fn wake_host_gui_callback(&self) {
        if let Some(trigger) = self.gui_callback_trigger() {
            trigger();
        }
    }

    /// Queues a coalesced off-GUI-thread drag resize without firing the host wakeup callback
    /// yet so callers holding a mutex (e.g. `PanelWindowCoordinator::backend`) can invoke
    /// [`Self::gui_callback_trigger`] strictly after releasing their lock.
    pub(crate) fn queue_off_thread_resize_deferred(&self, width: u32, height: u32) {
        if S::UI_SIZES.is_none() {
            return;
        }
        let clamped = clamp_editor_size::<S>(width, height);
        self.pending_gui_resize
            .store(pack_editor_size(clamped.0, clamped.1), Ordering::Release);
    }

    /// Marks an off-GUI-thread restored size as pending without firing the host wakeup callback
    /// yet so callers can invoke [`Self::gui_callback_trigger`] after releasing their lock.
    pub(crate) fn queue_off_thread_restore_deferred(&self) {
        if S::UI_SIZES.is_none() {
            return;
        }
        self.pending_gui_restore.store(true, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn queue_off_thread_resize(&self, width: u32, height: u32) {
        self.queue_off_thread_resize_deferred(width, height);
        self.wake_host_gui_callback();
    }

    #[cfg(test)]
    pub(crate) fn queue_off_thread_restore(&self) {
        self.queue_off_thread_restore_deferred();
        self.wake_host_gui_callback();
    }

    pub(crate) fn take_pending_gui_resize(&self) -> Option<(u32, u32)> {
        let packed = self.pending_gui_resize.swap(0, Ordering::AcqRel);
        if packed == 0 {
            None
        } else {
            Some(unpack_editor_size(packed))
        }
    }

    pub(crate) fn take_pending_gui_restore(&self) -> bool {
        self.pending_gui_restore.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn clear_pending_gui_resizes(&self) {
        self.pending_gui_resize.store(0, Ordering::Release);
        self.pending_gui_restore.store(false, Ordering::Release);
    }

    pub fn slots(&self) -> &[ParamSlot] {
        &self.slots
    }

    /// Stable host-facing string ID of parameter `index` (`s<slider number>`).
    pub fn id(&self, index: usize) -> Option<&str> {
        self.ids.get(index).map(String::as_str)
    }

    /// Returns the active logical editor `(width, height)` for this plug-in instance.
    ///
    /// Resizable panels (`UI_SIZES.is_some()`) return the last saved size clamped to at least
    /// `480 x 320` (defaulting to `UI_SIZE` / `md`). Fixed-size panels always return `UI_SIZE`.
    pub fn editor_size(&self) -> (u32, u32) {
        if S::UI_SIZES.is_none() {
            return default_editor_size::<S>();
        }
        let (w, h) = unpack_editor_size(self.editor_size.load(Ordering::Acquire));
        clamp_editor_size::<S>(w, h)
    }

    /// Updates and persists the logical editor size, clamping to valid bounds for `S`.
    /// Returns the clamped size that was stored.
    pub fn set_editor_size(&self, width: u32, height: u32) -> (u32, u32) {
        let clamped = clamp_editor_size::<S>(width, height);
        if S::UI_SIZES.is_some() {
            self.editor_size
                .store(pack_editor_size(clamped.0, clamped.1), Ordering::Release);
        }
        clamped
    }

    /// Revision counter incremented when host state restoration updates [`Self::editor_size`].
    pub(crate) fn editor_size_restored_rev(&self) -> u64 {
        self.editor_size_restored_rev.load(Ordering::Acquire)
    }
}

impl<S: EffectSpec> HostResizeTarget for GedkParams<S> {
    fn can_resize(&self) -> bool {
        S::UI_SIZES.is_some()
    }

    fn min_size(&self) -> (u32, u32) {
        if S::UI_SIZES.is_some() {
            MIN_EDITOR_SIZE
        } else {
            default_editor_size::<S>()
        }
    }

    fn current_size(&self) -> (u32, u32) {
        self.editor_size()
    }

    fn clamp_size(&self, width: u32, height: u32) -> (u32, u32) {
        clamp_editor_size::<S>(width, height)
    }

    fn apply_host_size(&self, width: u32, height: u32) -> (u32, u32) {
        let clamped = self.set_editor_size(width, height);
        self.host_resize_seq.fetch_add(1, Ordering::AcqRel);
        let hook = self.live_editor_resize.lock().ok().and_then(|g| g.clone());
        if let Some(resize) = hook {
            resize(clamped.0, clamped.1)
        } else {
            clamped
        }
    }

    fn set_host_resize_requester(&self, owner: u64, requester: HostResizeRequester) {
        if let Ok(mut slot) = self.host_resize_requester.lock() {
            *slot = Some((owner, requester));
        }
    }

    fn clear_host_resize_requester(&self, owner: u64) {
        if let Ok(mut slot) = self.host_resize_requester.lock()
            && slot.as_ref().is_some_and(|(id, _)| *id == owner)
        {
            *slot = None;
        }
    }

    fn set_disallow_nih_resize_fallback(&self, disallow: bool) {
        self.disallow_nih_resize_fallback
            .store(disallow, Ordering::Release);
    }

    fn set_gui_callback_trigger(&self, trigger: Option<GuiCallbackTrigger>) {
        if let Ok(mut slot) = self.gui_callback_trigger.lock() {
            *slot = trigger;
        }
    }

    fn drain_pending_gui_resize(&self) {
        let hook = self
            .gui_resize_drain
            .lock()
            .ok()
            .and_then(|slot| slot.clone());
        if let Some(drain) = hook {
            drain();
        }
    }

    fn register_cleanup(&self, cleanup: Box<dyn FnOnce() + Send>) {
        if let Ok(mut hooks) = self.cleanup_hooks.lock() {
            hooks.push(cleanup);
        }
    }

    #[cfg(test)]
    fn test_queue_off_thread_resize(&self, width: u32, height: u32) {
        self.queue_off_thread_resize(width, height);
    }

    #[cfg(test)]
    fn test_queue_off_thread_restore(&self) {
        self.queue_off_thread_restore();
    }

    #[cfg(test)]
    fn test_deserialize_editor_size(&self, width: u32, height: u32) {
        let mut fields = BTreeMap::new();
        fields.insert(EDITOR_SIZE_KEY.to_string(), format!("{width}x{height}"));
        self.deserialize_fields(&fields);
    }
}

unsafe impl<S: EffectSpec> Params for GedkParams<S> {
    fn param_map(&self) -> Vec<(String, ParamPtr, String)> {
        self.slots
            .iter()
            .zip(&self.ids)
            .map(|(slot, id)| (id.clone(), slot.ptr(), String::new()))
            .collect()
    }

    fn serialize_fields(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        if S::HAS_SERIALIZE
            && let Ok(mut engine) = self.engine.lock()
        {
            out.insert(
                SERIALIZE_KEY.to_string(),
                hex_encode(&engine.save_custom_state()),
            );
        }
        if S::UI_SIZES.is_some() {
            let (w, h) = self.editor_size();
            out.insert(EDITOR_SIZE_KEY.to_string(), format!("{w}x{h}"));
        }
        out
    }

    fn deserialize_fields(&self, serialized: &BTreeMap<String, String>) {
        if let Some(data) = serialized.get(SERIALIZE_KEY).and_then(|s| hex_decode(s))
            && let Ok(mut engine) = self.engine.lock()
        {
            engine.load_custom_state(&data);
        }
        if S::UI_SIZES.is_some() {
            let next = serialized
                .get(EDITOR_SIZE_KEY)
                .and_then(|raw| parse_editor_size(raw))
                .map(|(w, h)| clamp_editor_size::<S>(w, h))
                .unwrap_or_else(default_editor_size::<S>);
            let packed = pack_editor_size(next.0, next.1);
            let prev = self.editor_size.swap(packed, Ordering::AcqRel);
            if prev != packed {
                self.editor_size_restored_rev.fetch_add(1, Ordering::AcqRel);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_decimals() {
        assert_eq!(decimals_for_step(1.0), 0);
        assert_eq!(decimals_for_step(0.1), 1);
        assert_eq!(decimals_for_step(0.01), 2);
        assert_eq!(decimals_for_step(0.0), 2);
    }
}
