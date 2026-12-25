//! Pickers for wavetables and impulse responses, with an animated view in orthographic 3D.
//!
//! [`wavetable`] draws the frames of one [`Wavetable`] as a landscape, front to back, and marks
//! the frame that sounds. [`impulse_response`] draws the decay of an [`ImpulseResponse`] the same
//! way. The header steps through all of them or opens a list.

mod decode;
mod folder;
mod impulse;
mod scene;
mod style;
mod table;
mod view;

pub use impulse::ImpulseResponse;
pub use style::{WavetableCase, WavetableStyle, WavetableTrace};
pub use table::Wavetable;
pub use view::{ImpulseResponseView, Picker, WavetableView, impulse_response, wavetable};
