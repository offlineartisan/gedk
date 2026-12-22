//! The contract between TouchDesigner state and an gedk view.
//!
//! TouchDesigner parameters hold the state. A view shows the last values the host sent and
//! returns requested edits; it never shows a value that the host did not accept.
use std::collections::VecDeque;

use crate::prelude::*;

/// Named numbers for one cook: parameter values, operator channels and status.
#[derive(Default)]
pub struct HostState {
    names: Vec<String>,
    values: Vec<f32>,
    driven: Vec<String>,
    payload: String,
}
impl HostState {
    /// Replaces the state and returns whether anything changed. Unchanged input allocates nothing.
    pub fn update<'a>(
        &mut self,
        channels: impl ExactSizeIterator<Item = (&'a str, f32)>,
        driven: &str,
    ) -> bool {
        let (driven, payload) = match driven.split_once('\x1f') {
            Some((d, p)) => (d, p),
            None => (driven, ""),
        };
        let mut changed = self.names.len() != channels.len();
        self.names.resize_with(channels.len(), String::new);
        self.values.resize(channels.len(), 0.0);
        for (index, (name, value)) in channels.enumerate() {
            if self.names[index] != name {
                self.names[index].clear();
                self.names[index].push_str(name);
                changed = true;
            }
            if self.values[index].to_bits() != value.to_bits() {
                self.values[index] = value;
                changed = true;
            }
        }
        if !driven.lines().eq(self.driven.iter().map(String::as_str)) {
            self.driven = driven.lines().map(str::to_owned).collect();
            changed = true;
        }
        if self.payload != payload {
            self.payload.clear();
            self.payload.push_str(payload);
            changed = true;
        }
        changed
    }
    /// Copies another state into this one's buffers. Returns whether anything changed.
    pub fn copy_from(&mut self, other: &Self) -> bool {
        let changed = self.names != other.names
            || self.driven != other.driven
            || self.payload != other.payload
            || self
                .values
                .iter()
                .map(|value| value.to_bits())
                .ne(other.values.iter().map(|value| value.to_bits()));
        if changed {
            self.names.clone_from(&other.names);
            self.values.clone_from(&other.values);
            self.driven.clone_from(&other.driven);
            self.payload.clone_from(&other.payload);
        }
        changed
    }
    pub fn get(&self, name: &str) -> f32 {
        self.names
            .iter()
            .position(|candidate| candidate == name)
            .map_or(0.0, |index| self.values[index])
    }
    /// True while an expression or an export supplies this parameter.
    pub fn driven(&self, name: &str) -> bool {
        self.driven.iter().any(|candidate| candidate == name)
    }
    /// Optional in-memory host payload (for example JSON snapshots sent via Payload DAT).
    pub fn payload(&self) -> &str {
        &self.payload
    }
}

/// A parameter change requested by the view. Menus use the item index, and a pulse uses 1.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub serial: u64,
    pub name: String,
    pub value: f64,
}

/// Recent edits. The host applies each serial once, so a missed cook loses nothing.
#[derive(Default)]
pub struct Edits {
    serial: u64,
    recent: VecDeque<Edit>,
    overflowed: bool,
}
impl Edits {
    /// Enqueue a distinct edit (including every pulse). Returns false on bounded-queue overflow.
    pub fn push(&mut self, name: impl Into<String>, value: f64) -> bool {
        if !value.is_finite() {
            return false;
        }
        if self.recent.len() >= super::MAX_EDITS || self.serial == u64::MAX {
            self.overflowed = true;
            return false;
        }
        let name = name.into();
        if name.is_empty() || name.len() >= 64 || name.as_bytes().contains(&0) {
            return false;
        }
        self.serial += 1;
        self.recent.push_back(Edit {
            serial: self.serial,
            name,
            value,
        });
        true
    }
    /// Discard only edits the bridge has actually applied. Serial numbers remain monotonic.
    pub fn acknowledge(&mut self, serial: u64) {
        while self.recent.front().is_some_and(|e| e.serial <= serial) {
            self.recent.pop_front();
        }
    }
    pub fn overflowed(&self) -> bool {
        self.overflowed
    }
    pub fn serial(&self) -> u64 {
        self.serial
    }
    pub fn iter(&self) -> impl Iterator<Item = &Edit> {
        self.recent.iter()
    }
}

pub trait HostView: Render + Sized + 'static {
    fn new(cx: &mut Context<Self>) -> Self;
    /// Optional embedded, licensed font; defaults to the system sans-serif family.
    fn font() -> Option<&'static [u8]> {
        None
    }
    /// How the host's panel rasterizes this view. Small chrome panels can choose
    /// [`RenderMode::Software`](crate::platform::RenderMode::Software) so their process
    /// never opens a GPU context or loads a graphics driver.
    const RENDER_MODE: crate::platform::RenderMode = crate::platform::RenderMode::Auto;
    /// Version of private state saved across replacement by a module with the same name.
    const STATE_SCHEMA: u64 = 0;
    fn save(&self) -> Vec<f64> {
        Vec::new()
    }
    fn restore(&mut self, state: &[f64]) -> bool {
        state.is_empty()
    }
    /// Adapters may need the app to read a nested root entity.
    fn save_with_app(&self, _app: &App) -> Vec<f64> {
        self.save()
    }
    /// Restore child entities before the first replacement frame is drawn.
    fn restore_with_app(&mut self, state: &[f64], _app: &mut App) -> bool {
        self.restore(state)
    }
    fn state(&mut self) -> &mut HostState;
    fn edits(&self) -> &Edits;
    fn edits_mut(&mut self) -> &mut Edits;
    /// Advances time-based drawing. Returns whether the view must draw this frame.
    fn advance(&mut self, _seconds: f64) -> bool {
        false
    }
    /// True while the view needs a cook every frame.
    fn animated(&self) -> bool {
        false
    }
}
