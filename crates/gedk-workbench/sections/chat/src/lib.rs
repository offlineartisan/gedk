//! The Workbench Chat dock. Its host owns agent threads, gallery previews and app scaffolding.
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
    protocol::{self, Action, ChatModel as Model, ChatStep},
    theme, Panel, SectionExtra,
};

pub struct Extra {
    scroll: ScrollHandle,
    brief: Entity<TextInputState>,
    reply: Entity<TextInputState>,
    draft_epoch: u64,
    last_step: Option<ChatStep>,
    last_design: usize,
    thread_failed: bool,
    details_open: bool,
    placeholder: String,
}

impl SectionExtra for Extra {
    fn new(
        bus: &Rc<worker::NodeBusClient>,
        action_epoch: &Rc<Cell<u64>>,
        cx: &mut Context<Panel>,
    ) -> Self {
        let mut input = |label, placeholder, submit: fn(String) -> Action| {
            let bus_change = bus.clone();
            let epoch_change = action_epoch.clone();
            let bus_submit = bus.clone();
            let epoch_submit = action_epoch.clone();
            cx.new_entity(|icx| {
                TextInputState::new_multiline(icx)
                    .submit_on_ctrl_enter(true)
                    .a11y_label(label)
                    .placeholder(placeholder)
                    .on_change(move |text, _, _| {
                        worker::send(
                            &bus_change,
                            epoch_change.get(),
                            Action::ChatDraft(text.to_owned()),
                        );
                    })
                    .on_submit(move |text, _, _| {
                        worker::send(&bus_submit, epoch_submit.get(), submit(text.to_owned()));
                    })
            })
        };
        Self {
            scroll: ScrollHandle::default(),
            brief: input("App brief", "Describe your app…", Action::ChatReview),
            reply: input("Message to agent", "Message T3 Code…", Action::ChatSend),
            draft_epoch: 0,
            last_step: None,
            last_design: 0,
            thread_failed: false,
            details_open: false,
            placeholder: String::new(),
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
        let step = self.model.step;
        let draft = if step == ChatStep::Thread {
            &self.extra.reply
        } else {
            &self.extra.brief
        };
        // The placeholder names the view a message would change.
        if step == ChatStep::Thread && self.extra.placeholder != self.model.placeholder {
            self.extra.placeholder.clone_from(&self.model.placeholder);
            let hint = match self.model.placeholder.as_str() {
                "" => "Message T3 Code…".to_owned(),
                hint => hint.to_owned(),
            };
            self.extra.reply.update(cx, |input, _| {
                input.set_a11y_label(hint.trim_end_matches('…'));
                input.set_placeholder(hint);
            });
        }
        // A failed send returns its text asynchronously. Details also edits the same
        // composer. Sync once on those transitions so ordinary echoes never reset typing.
        let failed = self.model.thread_failed && !self.extra.thread_failed;
        let from_details = self.extra.details_open && !self.model.details_open;
        self.extra.thread_failed = self.model.thread_failed;
        self.extra.details_open = self.model.details_open;
        if self.extra.draft_epoch != self.model.draft_epoch || failed || from_details {
            self.extra.draft_epoch = self.model.draft_epoch;
            let text = self.model.draft.clone();
            draft.update(cx, |state, _| {
                if state.text() != text {
                    state.set_text(text);
                }
            });
        }
        if step == ChatStep::Design && self.extra.last_design != self.model.design {
            view::reveal_design(&self.extra.scroll, self.model.design);
        }
        self.extra.last_design = self.model.design;
        if self.extra.last_step != Some(step) || from_details {
            self.extra.last_step = Some(step);
            if step == ChatStep::Thread {
                self.extra.scroll.scroll_to_bottom();
            } else {
                self.extra.scroll.scroll_to_top();
            }
            match step {
                ChatStep::Brief | ChatStep::Thread if !self.model.details_open => {
                    let focus = draft.read(cx).focus_handle().clone();
                    focus.focus(window, cx.app_mut());
                }
                ChatStep::Design => {
                    self.extra.scroll = view::design_scroll(self.model.design);
                    css::focus_for(&format!("chat-design-{}", self.model.design))
                        .focus(window, cx.app_mut());
                }
                ChatStep::Review => css::focus_for("chat-build").focus(window, cx.app_mut()),
                ChatStep::Target => css::focus_for("chat-target").focus(window, cx.app_mut()),
                _ => {}
            }
        } else if step == ChatStep::Thread {
            // Streamed replies grow in place, even at the transcript's message cap.
            if self.extra.scroll.offset().y.0 >= self.extra.scroll.max_offset().y.0 - 2. {
                self.extra.scroll.scroll_to_bottom();
            }
        }

        let draft_text = draft.read(cx).text().to_owned();
        let composer = matches!(step, ChatStep::Brief | ChatStep::Thread).then_some(draft);
        view::render(
            &self.model,
            palette,
            &self.extra.scroll,
            composer,
            &draft_text,
            &self.emit(),
        )
    }
}

static PANEL: PanelApi = PanelApi::of::<Panel>();
static MODULE: Module = Module::new(c"gedk-section-chat", c"1", Some(&PANEL), None);
#[unsafe(no_mangle)]
pub extern "C" fn gedk_module() -> *const Module {
    &MODULE
}
