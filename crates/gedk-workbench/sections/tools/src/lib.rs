//! The Workbench Tools dock. Its host owns diagnostics and executes requested actions.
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
    protocol::{self, Tools as Model},
    theme, Panel, SectionExtra,
};

pub struct Extra {
    scroll: [ScrollHandle; 3],
    current_tab: Option<protocol::RailTab>,
}

impl SectionExtra for Extra {
    fn new(_: &Rc<worker::NodeBusClient>, _: &Rc<Cell<u64>>, _: &mut Context<Panel>) -> Self {
        Self {
            scroll: Default::default(),
            current_tab: None,
        }
    }

    fn save(&self) -> Vec<f64> {
        self.scroll.iter().map(|s| s.offset().y.0 as f64).collect()
    }

    fn restore(&mut self, values: &[f64]) -> bool {
        if values.len() != self.scroll.len() {
            return false;
        }
        for (s, y) in self.scroll.iter().zip(values) {
            s.set_offset(point(px(0.), px(*y as f32)));
        }
        true
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::DeskPalette::dark(window.theme(cx.app()).high_contrast);
        let tab = self.model.tab;
        let scroll = self.extra.scroll[tab as usize].clone();
        if self.extra.current_tab.replace(tab) != Some(tab) && tab == protocol::RailTab::Log {
            scroll.scroll_to_bottom();
        }
        view::render(&self.model, palette, &scroll, &self.emit()).on_key_down(cx.listener(
            move |_, ev: &KeyDownEvent, window, cx| {
                if tab != protocol::RailTab::Problems
                    && ev.keystroke.modifiers.is_empty()
                    && view::scroll_key(&scroll, &ev.keystroke.key)
                {
                    window.stop_propagation();
                    cx.notify();
                }
            },
        ))
    }
}

static PANEL: PanelApi = PanelApi::of::<Panel>();
static MODULE: Module = Module::new(c"gedk-section-tools", c"1", Some(&PANEL), None);
#[unsafe(no_mangle)]
pub extern "C" fn gedk_module() -> *const Module {
    &MODULE
}
