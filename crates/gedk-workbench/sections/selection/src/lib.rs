//! The Workbench floating multi-selection toolbar worker.
mod view;
#[path = "../../worker.rs"]
mod worker;
use gedk::{
    host::{Module, PanelApi},
    prelude::*,
};
use worker::{
    css,
    protocol::{self, SelectionModel as Model},
    theme, Panel,
};

pub type Extra = ();

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::DeskPalette::dark(window.theme(cx.app()).high_contrast);
        view::render(&self.model, palette, &self.emit())
    }
}

static PANEL: PanelApi = PanelApi::of::<Panel>();
static MODULE: Module = Module::new(c"gedk-section-selection", c"1", Some(&PANEL), None);
#[unsafe(no_mangle)]
pub extern "C" fn gedk_module() -> *const Module {
    &MODULE
}
