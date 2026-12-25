//! Built-in elements (`div`, `canvas`, `TextElement`, `img`, `icon`, `svg`, `anchored`,
//! `deferred`, `uniform_list`).

pub mod activity;
pub mod canvas;
mod caret_nav;
pub mod controls;
pub mod dialog;
pub mod div;
pub mod layout_helpers;
pub mod media;
pub mod menu;
pub mod select;
pub mod svg;
pub mod text;
pub mod text_area;
pub mod text_input;
pub mod tooltip;
pub mod wavetable;

pub use activity::{ActivityIndicator, ActivityPattern, Shimmer, activity_indicator, skeleton};
pub use canvas::{Canvas, CanvasWithPrepaint, canvas, canvas_with_prepaint};
pub use controls::{
    Button, ButtonVariant, Checkbox, ProgressIndicator, Radio, RadioGroup, Slider, Switch, Tabs,
    button, checkbox, progress_indicator, radio, radio_group, slider, switch, tabs,
};
pub use dialog::{Dialog, dialog};
pub use div::{Div, div};
pub use layout_helpers::{
    AnchorCorner, Anchored, Deferred, UniformList, anchored, deferred, uniform_list,
};
pub use media::{IconElement, ImageElement, ImageSource, icon, img};
pub use menu::{
    ContextMenuElement, ContextMenuExt, Menu, MenuButton, MenuItem, MenuItemKind, menu, menu_button,
};
pub use select::{Select, SelectOption, select};
pub use svg::{Svg, paint_svg_xml, parse_svg_path_d, svg};
pub use text::TextElement;
pub use text_area::{TextArea, TextColorSpan, TextHighlight, text_area};
pub use text_input::{TextInput, TextInputState, text_input};
pub use tooltip::{DEFAULT_TOOLTIP_DELAY, TooltipElement, TooltipExt, TooltipPlacement};
pub use wavetable::{
    ImpulseResponse, ImpulseResponseView, Wavetable, WavetableCase, WavetableStyle, WavetableTrace,
    WavetableView, impulse_response, wavetable,
};
