//! The Workbench Canvas HUD worker: Dock, Options/Places panel, Shortcuts help and Minimap.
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
    protocol::{self, Action, CanvasHudModel as Model},
    theme, Panel, SectionExtra,
};

pub struct Extra {
    scroll: ScrollHandle,
    editor_input: Entity<TextInputState>,
    editor_epoch: u64,
}

impl SectionExtra for Extra {
    fn new(
        bus: &Rc<worker::NodeBusClient>,
        action_epoch: &Rc<Cell<u64>>,
        cx: &mut Context<Panel>,
    ) -> Self {
        let bus_change = bus.clone();
        let epoch_change = action_epoch.clone();
        let bus_submit = bus.clone();
        let epoch_submit = action_epoch.clone();
        let editor_input = cx.new_entity(|icx| {
            let mut input = TextInputState::new(icx)
                .a11y_label("Canvas name")
                .on_change(move |text, _, _| {
                    worker::send(
                        &bus_change,
                        epoch_change.get(),
                        Action::CanvasEditorDraft(text.to_owned()),
                    );
                })
                .on_submit(move |text, _, _| {
                    worker::send(
                        &bus_submit,
                        epoch_submit.get(),
                        Action::CanvasSavePlace(text.to_owned()),
                    );
                });
            input.set_max_length(Some(64));
            input
        });
        Self {
            scroll: ScrollHandle::default(),
            editor_input,
            editor_epoch: 0,
        }
    }

    fn save(&self) -> Vec<f64> {
        vec![self.scroll.offset().y.0 as f64]
    }

    fn restore(&mut self, values: &[f64]) -> bool {
        if values.len() != 1 {
            return false;
        }
        self.scroll.set_offset(point(px(0.), px(values[0] as f32)));
        true
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::DeskPalette::dark(window.theme(cx.app()).high_contrast);
        if let Some(edit) = &self.model.editor {
            if self.extra.editor_epoch != edit.epoch {
                self.extra.editor_epoch = edit.epoch;
                let text = edit.text.clone();
                self.extra.editor_input.update(cx, |s, _| {
                    if s.text() != text {
                        s.set_text(text);
                    }
                });
                let focus = self.extra.editor_input.read(cx).focus_handle().clone();
                focus.focus(window, cx.app_mut());
            }
        }
        let state = self.extra.editor_input.read(cx);
        let editor_text = state.text().to_owned();
        let editor_focused = state.focus_handle().is_focused(window);
        view::render(
            &self.model,
            palette,
            &self.extra.scroll,
            Some(&self.extra.editor_input),
            &editor_text,
            editor_focused,
            &self.emit(),
        )
    }
}

static PANEL: PanelApi = PanelApi::of::<Panel>();
static MODULE: Module = Module::new(c"gedk-section-canvas", c"1", Some(&PANEL), None);
#[unsafe(no_mangle)]
pub extern "C" fn gedk_module() -> *const Module {
    &MODULE
}
