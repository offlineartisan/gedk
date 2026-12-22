//! Canvas run controls. Commands are scoped to the app that supplied this frame.
#[path = "../../worker.rs"]
mod worker;
use gedk::{
    host::{Module, PanelApi},
    prelude::*,
};
use worker::{
    css,
    protocol::{click, Action, Run as Model},
    theme::DeskPalette,
    Panel,
};

pub type Extra = ();

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = DeskPalette::dark(window.theme(cx.app()).high_contrast);
        let emit = self.emit();
        let mut row = div()
            .size_full()
            .bg(p.ground)
            .flex()
            .items_center()
            .gap(px(6.));
        let pause = if self.model.paused { "Resume" } else { "Pause" };
        for (id, label, name, width, action, enabled) in [
            (
                "pause",
                pause,
                format!("{pause} the module (F7)"),
                68.,
                Action::Pause,
                self.model.running,
            ),
            (
                "step",
                "Step",
                if self.model.paused {
                    "Step 1/60 s (Shift+F7)".into()
                } else {
                    "Pause first, then step (Shift+F7)".into()
                },
                52.,
                Action::Step,
                self.model.running && self.model.paused,
            ),
            (
                "rebuild",
                "Rebuild",
                "Rebuild now (F5)".into(),
                76.,
                Action::Rebuild,
                true,
            ),
            (
                "ask",
                "Ask agent",
                "Ask an agent about the preview (Shift+F10)".into(),
                90.,
                Action::AskPreview,
                true,
            ),
        ] {
            row = row.child(
                css::press_enabled(id, name, enabled, click(&emit, action))
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(width))
                    .h(px(28.))
                    .border_1()
                    .border_color(p.border_strong)
                    .hover(move |s| s.bg(p.surface_hover))
                    .focus(move |s| s.border_color(p.accent))
                    .child(css::line(
                        css::Ty::mono_ui(12., 1.5),
                        if enabled { p.accent } else { p.ink_muted },
                        label,
                    )),
            );
        }
        row
    }
}

static PANEL: PanelApi = PanelApi::of::<Panel>();
static MODULE: Module = Module::new(c"gedk-section-run", c"1", Some(&PANEL), None);
#[unsafe(no_mangle)]
pub extern "C" fn gedk_module() -> *const Module {
    &MODULE
}
