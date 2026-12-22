//! The panel of `mode_panel.gedk`: one row of buttons per choice slider.

use gedk_fx_ui::prelude::*;

use crate::params::{CABINET, MODE};

pub struct Panel {
    device: Device,
}

impl DevicePanel for Panel {
    const SIZE: (u32, u32) = (340, 130);

    fn new(device: Device, _cx: &mut Context<Self>) -> Self {
        Self { device }
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = window.theme(cx.app());
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(12.0))
            .bg(theme.background)
            .text_color(theme.text)
            .child("Mode Panel")
            .child(choice(&self.device, MODE))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(div().w(px(70.0)).text_color(theme.text_muted).child("Cabinet"))
                    .child(choice(&self.device, CABINET)),
            )
    }
}
