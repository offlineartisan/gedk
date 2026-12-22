//! The Workbench Top Strip & Metrics bar. Dropdown overlays and Run controls remain host-anchored.
mod view;
#[path = "../../worker.rs"]
mod worker;
use gedk::{
    host::{Module, PanelApi},
    prelude::*,
};
use std::{cell::Cell, rc::Rc};
use worker::{
    css,
    protocol::{self, StripModel as Model},
    theme, Panel, SectionExtra,
};

pub struct Extra {
    run_slot: Rc<Cell<Option<(f32, f32)>>>,
}

impl SectionExtra for Extra {
    fn new(_: &Rc<worker::NodeBusClient>, _: &Rc<Cell<u64>>, _: &mut Context<Panel>) -> Self {
        Self {
            run_slot: Rc::new(Cell::new(None)),
        }
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::DeskPalette::dark(window.theme(cx.app()).high_contrast);
        if !self.model.has_selected {
            self.extra.run_slot.set(None);
        }
        view::render(
            &self.model,
            palette,
            &self.emit(),
            None,
            Some(self.extra.run_slot.clone()),
        )
    }
}

static PANEL: PanelApi = PanelApi::of::<Panel>();
static MODULE: Module = Module::new(c"gedk-section-strip", c"1", Some(&PANEL), None);
#[unsafe(no_mangle)]
pub extern "C" fn gedk_module() -> *const Module {
    &MODULE
}
