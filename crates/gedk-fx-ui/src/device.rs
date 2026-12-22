//! The device a panel controls: its parameters, meters and display buffers.
//!
//! A panel never talks to the plug-in host itself. It holds a [`Device`] and reads and edits
//! the device through it. The plug-in runtime implements [`DevicePort`] over its panel link;
//! [`PreviewDevice`] implements it in memory for tests and previews.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// A parameter of the device: its 0-based declaration index.
///
/// `gedk-fx plugin build` writes one constant per `defineSlider` into the device crate's
/// `params` module, such as `params::GAIN_DB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ParamId(pub usize);

/// A meter probe of the device (`defineMeter`), by 0-based declaration index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MeterId(pub usize);

/// A display buffer of the device (`defineDisplayBuffer`), by 0-based declaration index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DisplayId(pub usize);

/// How a parameter takes values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamKind {
    /// Any value from `min` to `max`, in steps of `step`.
    Continuous,
    /// Off (`min`) or on (`max`).
    Toggle,
    /// One of `choices`, by index from `min`.
    Choice,
}

/// The curve that maps a parameter's range to the travel of a control.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParamCurve {
    Linear,
    /// Logarithmic, with the value at mid travel when given.
    Log(Option<f64>),
    /// Power curve, with the exponent when given (2 when not).
    Sqr(Option<f64>),
}

/// Static description of one parameter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParamInfo {
    pub name: &'static str,
    /// Unit shown after values, such as `"dB"`. Empty for none.
    pub unit: &'static str,
    pub kind: ParamKind,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub default: f64,
    pub curve: ParamCurve,
    /// Labels of a [`ParamKind::Choice`] parameter, in value order.
    pub choices: &'static [&'static str],
}

impl ParamInfo {
    /// A continuous linear parameter.
    pub const fn new(name: &'static str, min: f64, max: f64, default: f64) -> Self {
        Self {
            name,
            unit: "",
            kind: ParamKind::Continuous,
            min,
            max,
            step: 0.0,
            default,
            curve: ParamCurve::Linear,
            choices: &[],
        }
    }

    /// Clamps `value` to the range and rounds it to `step` from `min`.
    pub fn snap(&self, value: f64) -> f64 {
        let (lo, hi) = if self.min <= self.max {
            (self.min, self.max)
        } else {
            (self.max, self.min)
        };
        let v = if value.is_finite() { value } else { self.default };
        let v = v.clamp(lo, hi);
        if self.step > 0.0 {
            (self.min + ((v - self.min) / self.step).round() * self.step).clamp(lo, hi)
        } else {
            v
        }
    }

    /// The travel of `value`, from 0 at `min` to 1 at `max`, along the curve.
    pub fn normalize(&self, value: f64) -> f64 {
        let span = self.max - self.min;
        if span.abs() <= f64::EPSILON {
            return 0.0;
        }
        let t = ((value - self.min) / span).clamp(0.0, 1.0);
        match self.curve {
            ParamCurve::Linear => t,
            ParamCurve::Sqr(exp) => t.powf(1.0 / exp.unwrap_or(2.0).max(1e-6)),
            ParamCurve::Log(center) => match log_bounds(self.min, self.max, center) {
                Some((a, b, skew)) => {
                    let v = value.clamp(self.min.min(self.max), self.min.max(self.max));
                    let n = ((v.ln() - a) / (b - a)).clamp(0.0, 1.0);
                    n.powf(1.0 / skew)
                }
                None => t,
            },
        }
    }

    /// The value at travel `t` (0 to 1) along the curve, before snapping.
    pub fn denormalize(&self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        let span = self.max - self.min;
        match self.curve {
            ParamCurve::Linear => self.min + t * span,
            ParamCurve::Sqr(exp) => self.min + t.powf(exp.unwrap_or(2.0).max(1e-6)) * span,
            ParamCurve::Log(center) => match log_bounds(self.min, self.max, center) {
                Some((a, b, skew)) => (a + t.powf(skew) * (b - a)).exp(),
                None => self.min + t * span,
            },
        }
    }

    /// Formats `value` with the unit, the choice label, or on/off.
    pub fn format(&self, value: f64) -> String {
        match self.kind {
            ParamKind::Toggle => {
                if value > (self.min + self.max) * 0.5 {
                    "On".to_string()
                } else {
                    "Off".to_string()
                }
            }
            ParamKind::Choice => {
                let i = (value - self.min).round().max(0.0) as usize;
                self.choices
                    .get(i)
                    .map(|s| (*s).to_string())
                    .unwrap_or_else(|| format!("{i}"))
            }
            ParamKind::Continuous => {
                let decimals = decimals_for_step(self.step, self.max - self.min);
                if self.unit.is_empty() {
                    format!("{value:.decimals$}")
                } else {
                    format!("{value:.decimals$} {}", self.unit)
                }
            }
        }
    }
}

/// The log-space bounds `(ln lo, ln hi, skew)` of a positive range. `skew` puts `center`
/// at mid travel.
fn log_bounds(min: f64, max: f64, center: Option<f64>) -> Option<(f64, f64, f64)> {
    if min <= 0.0 || max <= 0.0 {
        return None;
    }
    let (a, b) = (min.ln(), max.ln());
    let skew = match center {
        Some(c) if c > min.min(max) && c < min.max(max) => {
            let n = (c.ln() - a) / (b - a);
            // n^(1/skew) = 0.5 at the center.
            (n.ln() / 0.5f64.ln()).max(1e-6)
        }
        _ => 1.0,
    };
    Some((a, b, skew))
}

fn decimals_for_step(step: f64, span: f64) -> usize {
    let unit = if step > 0.0 { step } else { span.abs() / 100.0 };
    if unit >= 1.0 || unit <= 0.0 {
        if step >= 1.0 { 0 } else { 2 }
    } else {
        ((-unit.log10()).ceil() as usize).min(4)
    }
}

/// The device side of a panel: values, edits and probes.
///
/// Implementations are shared with the audio and host threads, so every method takes
/// `&self`. Edits made inside [`Self::begin_edit`] and [`Self::end_edit`] reach the host
/// as one automation gesture; [`Self::set_value`] outside a gesture reaches it as a
/// gesture of its own.
pub trait DevicePort: Send + Sync + 'static {
    /// The number of parameters.
    fn param_count(&self) -> usize;
    /// The description of parameter `id`.
    fn param_info(&self, id: ParamId) -> Option<ParamInfo>;
    /// The current value of parameter `id`.
    fn value(&self, id: ParamId) -> f64;
    /// Starts an automation gesture on parameter `id`.
    fn begin_edit(&self, id: ParamId);
    /// Sets parameter `id`. The value is already snapped to the parameter's range.
    fn set_value(&self, id: ParamId, value: f64);
    /// Ends the automation gesture on parameter `id`.
    fn end_edit(&self, id: ParamId);
    /// The latest value of meter `id`, or 0 before the device writes one.
    fn meter(&self, id: MeterId) -> f64;
    /// Copies display buffer `id` into `dst`, returning how many values it copied.
    fn read_display(&self, id: DisplayId, dst: &mut [f64]) -> usize;
    /// The length of display buffer `id`.
    fn display_len(&self, id: DisplayId) -> usize;
    /// A number that changes whenever a value that the panel can read changes. The panel
    /// host redraws when it changes.
    fn revision(&self) -> u64;
}

/// Drag state of one control, kept on the panel thread.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Drag {
    pub last_y: f32,
    pub last_x: f32,
    pub travel: f64,
}

/// Panel-thread state that controls share through the [`Device`].
#[derive(Default)]
pub(crate) struct ControlState {
    pub drags: HashMap<ParamId, Drag>,
    /// Focus handles of controls without one from the caller, by element id.
    pub focus: HashMap<String, gedk::FocusHandle>,
}

impl ControlState {
    /// The focus handle kept for the control with element id `id`.
    pub fn focus_for(&mut self, id: &str) -> gedk::FocusHandle {
        self.focus
            .entry(id.to_string())
            .or_insert_with(|| gedk::FocusHandle::new().tab_index(0))
            .clone()
    }
}

/// A handle on the device a panel controls. Cheap to clone; it lives on the panel thread.
#[derive(Clone)]
pub struct Device {
    port: Arc<dyn DevicePort>,
    controls: Rc<RefCell<ControlState>>,
}

impl Device {
    /// Wraps a port. The plug-in runtime and [`PreviewDevice`] call this.
    pub fn new(port: Arc<dyn DevicePort>) -> Self {
        Self {
            port,
            controls: Rc::new(RefCell::new(ControlState::default())),
        }
    }

    /// The port this device reads and edits through.
    pub fn port(&self) -> &Arc<dyn DevicePort> {
        &self.port
    }

    pub(crate) fn controls(&self) -> &Rc<RefCell<ControlState>> {
        &self.controls
    }

    /// The number of parameters.
    pub fn param_count(&self) -> usize {
        self.port.param_count()
    }

    /// The description of `param`.
    ///
    /// # Panics
    ///
    /// When the device has no such parameter. The ids in the generated `params` module
    /// always exist.
    pub fn info(&self, param: ParamId) -> ParamInfo {
        self.port
            .param_info(param)
            .unwrap_or_else(|| panic!("the device has no parameter {}", param.0))
    }

    /// The current value of `param`.
    pub fn value(&self, param: ParamId) -> f64 {
        self.port.value(param)
    }

    /// The current travel of `param`, from 0 to 1 along its curve.
    pub fn normalized(&self, param: ParamId) -> f64 {
        self.info(param).normalize(self.value(param))
    }

    /// The current value of `param` as text, with its unit or choice label.
    pub fn text(&self, param: ParamId) -> String {
        self.info(param).format(self.value(param))
    }

    /// Whether `param` is on: above the middle of its range.
    pub fn is_on(&self, param: ParamId) -> bool {
        let info = self.info(param);
        self.value(param) > (info.min + info.max) * 0.5
    }

    /// Starts an automation gesture, such as on mouse down.
    pub fn begin_edit(&self, param: ParamId) {
        self.port.begin_edit(param);
    }

    /// Sets `param` to `value`, snapped to its range and step. Inside a gesture it is a
    /// change of that gesture; outside one it is a gesture of its own.
    pub fn set(&self, param: ParamId, value: f64) {
        let value = self.info(param).snap(value);
        self.port.set_value(param, value);
    }

    /// Sets `param` to travel `t` (0 to 1) along its curve.
    pub fn set_normalized(&self, param: ParamId, t: f64) {
        let info = self.info(param);
        self.port.set_value(param, info.snap(info.denormalize(t)));
    }

    /// Ends the automation gesture, such as on mouse up.
    pub fn end_edit(&self, param: ParamId) {
        self.port.end_edit(param);
    }

    /// Sets `param` back to its default as one gesture.
    pub fn reset(&self, param: ParamId) {
        let default = self.info(param).default;
        self.begin_edit(param);
        self.set(param, default);
        self.end_edit(param);
    }

    /// The latest value of `meter`.
    pub fn meter(&self, meter: MeterId) -> f64 {
        self.port.meter(meter)
    }

    /// Reads display buffer `display` into a new vector.
    pub fn display(&self, display: DisplayId) -> Vec<f64> {
        let mut values = vec![0.0; self.port.display_len(display)];
        let n = self.port.read_display(display, &mut values);
        values.truncate(n);
        values
    }

    /// The revision of the values the panel can read. See [`DevicePort::revision`].
    pub fn revision(&self) -> u64 {
        self.port.revision()
    }
}

/// One automation gesture event recorded by a [`PreviewDevice`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Gesture {
    Begin(ParamId),
    Change(ParamId, f64),
    End(ParamId),
}

/// An in-memory device for tests and previews: it stores values and records gestures.
pub struct PreviewDevice {
    params: Vec<ParamInfo>,
    values: Mutex<Vec<f64>>,
    meters: Mutex<Vec<f64>>,
    displays: Mutex<Vec<Vec<f64>>>,
    gestures: Mutex<Vec<Gesture>>,
    open: Mutex<Vec<bool>>,
    revision: AtomicU64,
}

impl PreviewDevice {
    /// A device with `params` at their defaults, `meters` meters at 0 and one display
    /// buffer per length in `displays`.
    pub fn new(params: Vec<ParamInfo>, meters: usize, displays: &[usize]) -> Arc<Self> {
        let values = params.iter().map(|p| p.default).collect();
        let open = vec![false; params.len()];
        Arc::new(Self {
            params,
            values: Mutex::new(values),
            meters: Mutex::new(vec![0.0; meters]),
            displays: Mutex::new(displays.iter().map(|&n| vec![0.0; n]).collect()),
            gestures: Mutex::new(Vec::new()),
            open: Mutex::new(open),
            revision: AtomicU64::new(1),
        })
    }

    /// Sets a value as the host would, such as from automation.
    pub fn set_from_host(&self, param: ParamId, value: f64) {
        if let Some(v) = lock(&self.values).get_mut(param.0) {
            *v = value;
            self.bump();
        }
    }

    /// Sets a meter as the DSP would.
    pub fn set_meter(&self, meter: MeterId, value: f64) {
        if let Some(v) = lock(&self.meters).get_mut(meter.0) {
            *v = value;
            self.bump();
        }
    }

    /// Fills a display buffer as the DSP would.
    pub fn set_display(&self, display: DisplayId, values: &[f64]) {
        if let Some(buf) = lock(&self.displays).get_mut(display.0) {
            let n = buf.len().min(values.len());
            buf[..n].copy_from_slice(&values[..n]);
            self.bump();
        }
    }

    /// Takes the gestures recorded so far.
    pub fn take_gestures(&self) -> Vec<Gesture> {
        std::mem::take(&mut *lock(&self.gestures))
    }

    fn bump(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl DevicePort for PreviewDevice {
    fn param_count(&self) -> usize {
        self.params.len()
    }

    fn param_info(&self, id: ParamId) -> Option<ParamInfo> {
        self.params.get(id.0).copied()
    }

    fn value(&self, id: ParamId) -> f64 {
        lock(&self.values).get(id.0).copied().unwrap_or(0.0)
    }

    fn begin_edit(&self, id: ParamId) {
        if let Some(open) = lock(&self.open).get_mut(id.0) {
            *open = true;
        }
        lock(&self.gestures).push(Gesture::Begin(id));
    }

    fn set_value(&self, id: ParamId, value: f64) {
        let in_gesture = lock(&self.open).get(id.0).copied().unwrap_or(false);
        {
            let mut values = lock(&self.values);
            let Some(v) = values.get_mut(id.0) else {
                return;
            };
            if *v == value {
                return;
            }
            *v = value;
        }
        self.bump();
        let mut gestures = lock(&self.gestures);
        if in_gesture {
            gestures.push(Gesture::Change(id, value));
        } else {
            gestures.push(Gesture::Begin(id));
            gestures.push(Gesture::Change(id, value));
            gestures.push(Gesture::End(id));
        }
    }

    fn end_edit(&self, id: ParamId) {
        if let Some(open) = lock(&self.open).get_mut(id.0) {
            *open = false;
        }
        lock(&self.gestures).push(Gesture::End(id));
    }

    fn meter(&self, id: MeterId) -> f64 {
        lock(&self.meters).get(id.0).copied().unwrap_or(0.0)
    }

    fn read_display(&self, id: DisplayId, dst: &mut [f64]) -> usize {
        let displays = lock(&self.displays);
        let Some(buf) = displays.get(id.0) else {
            return 0;
        };
        let n = buf.len().min(dst.len());
        dst[..n].copy_from_slice(&buf[..n]);
        n
    }

    fn display_len(&self, id: DisplayId) -> usize {
        lock(&self.displays).get(id.0).map_or(0, Vec::len)
    }

    fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_curve_puts_the_center_at_mid_travel() {
        let info = ParamInfo {
            curve: ParamCurve::Log(Some(1000.0)),
            ..ParamInfo::new("Cutoff", 20.0, 20_000.0, 1000.0)
        };
        assert!((info.normalize(1000.0) - 0.5).abs() < 1e-9);
        assert!((info.denormalize(0.5) - 1000.0).abs() < 1e-6);
        assert!((info.denormalize(info.normalize(440.0)) - 440.0).abs() < 1e-6);
    }

    #[test]
    fn snap_rounds_to_step_from_min() {
        let info = ParamInfo {
            step: 0.5,
            ..ParamInfo::new("Gain", -24.0, 12.0, 0.0)
        };
        assert_eq!(info.snap(1.26), 1.5);
        assert_eq!(info.snap(99.0), 12.0);
        assert_eq!(info.snap(f64::NAN), 0.0);
    }

    #[test]
    fn format_uses_unit_choices_and_toggles() {
        let gain = ParamInfo {
            unit: "dB",
            step: 0.1,
            ..ParamInfo::new("Gain", -24.0, 12.0, 0.0)
        };
        assert_eq!(gain.format(-3.0), "-3.0 dB");
        let mode = ParamInfo {
            kind: ParamKind::Choice,
            step: 1.0,
            choices: &["LP", "BP", "HP"],
            ..ParamInfo::new("Mode", 0.0, 2.0, 0.0)
        };
        assert_eq!(mode.format(2.0), "HP");
        let mute = ParamInfo {
            kind: ParamKind::Toggle,
            step: 1.0,
            ..ParamInfo::new("Mute", 0.0, 1.0, 0.0)
        };
        assert_eq!(mute.format(1.0), "On");
    }

    #[test]
    fn a_set_outside_a_gesture_is_a_gesture_of_its_own() {
        let port = PreviewDevice::new(vec![ParamInfo::new("Gain", 0.0, 1.0, 0.5)], 0, &[]);
        let device = Device::new(port.clone());
        let gain = ParamId(0);
        device.set(gain, 0.75);
        device.begin_edit(gain);
        device.set(gain, 0.8);
        device.end_edit(gain);
        assert_eq!(
            port.take_gestures(),
            vec![
                Gesture::Begin(gain),
                Gesture::Change(gain, 0.75),
                Gesture::End(gain),
                Gesture::Begin(gain),
                Gesture::Change(gain, 0.8),
                Gesture::End(gain),
            ]
        );
    }
}
