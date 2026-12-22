//! Embedded `gedk-fx-spec` catalogs, ambient declarations, limits, and `gedk/std` modules.

pub mod diagnostics;
pub mod dsp;
pub mod intrinsics;
pub mod limits;
pub mod math;
pub mod slots;
pub mod stdlib;

pub use dsp::{CompiledDsp, PortKind, PortMeta, SignalPolarity};
pub use slots::{
    DEFAULT_STABLE_SLOTS, ParamSlotDescriptor, PluginCategory, ReloadResult, SlotBinding,
    SlotReconcileReport, StableSlotTable, classify_name_hint, classify_plugin_category,
    preserve_param_values,
};

/// The sizes of a panel that picks its layout from its box, in logical pixels, each as
/// `(width, height)`. `sm` is the body of the device strip, which has this one box. `md` and
/// `lg` are the boxes that a window of that size opens at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelSizes {
    pub sm: (u32, u32),
    pub md: (u32, u32),
    pub lg: (u32, u32),
}

/// Canonical file name for the ambient declarations file (`"gedk.d.ts"`).
pub const DECLARATIONS_FILE_NAME: &str = "gedk.d.ts";

/// Canonical TypeScript ambient declarations from `declarations/gedk.d.ts`.
pub const DECLARATIONS: &str = include_str!("../../../declarations/gedk.d.ts");
