//! The panel of `gain_panel.gedk`: a gain knob, a pan fader and a mute switch over the
//! output's peak meters. `gedk plugin build` compiles it into the plug-in, with the
//! `params` module that names the device's sliders and meters.

use gedk_fx_ui::prelude::*;

use crate::params::{GAIN_DB, HOLD_PEAK, MUTE, PAN, PEAK_L, PEAK_R};

pub struct Panel {
    device: Device,
}

impl DevicePanel for Panel {
    const SIZE: (u32, u32) = (340, 200);

    fn new(device: Device, _cx: &mut Context<Self>) -> Self {
        Self { device }
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = window.theme(cx.app());
        let device = &self.device;
        let readout = if device.is_on(MUTE) {
            "Muted".to_string()
        } else {
            device.text(GAIN_DB)
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(12.0))
            .bg(theme.background)
            .text_color(theme.text)
            .child(
                div()
                    .flex()
                    .justify_between()
                    .child("Gain Panel")
                    .child(div().text_color(theme.text_muted).child(readout)),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .gap(px(16.0))
                    .child(knob(device, GAIN_DB).label("Gain"))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .gap(px(8.0))
                            .child(fader(device, PAN))
                            .child(toggle(device, MUTE)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(peak_meter(device, PEAK_L, "Left"))
                    .child(peak_meter(device, PEAK_R, "Right"))
                    .child(peak_meter(device, HOLD_PEAK, "Peak hold")),
            )
    }
}

fn peak_meter(device: &Device, id: MeterId, label: &str) -> Meter {
    meter(device, id)
        .label(label)
        .horizontal()
        .size(px(316.0), px(6.0))
}
