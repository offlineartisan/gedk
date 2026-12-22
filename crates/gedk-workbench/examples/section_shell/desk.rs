use crate::node_bus::{BusEvent, NodeBusClient};
use gedk::prelude::*;
use std::time::Duration;

pub struct AppView {
    bus: NodeBusClient,
    selected: String,
}

impl AppView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let bus = NodeBusClient::connect_from_env("scene-desk").expect("section bus");
        bus.join("scene/selected").unwrap();
        // Only the disposable worker waits briefly for retained state on startup.
        let mut view = Self {
            bus,
            selected: String::new(),
        };
        view.receive(view.bus.drain_wait(Duration::from_millis(40)));
        cx.every(Duration::from_millis(32), |this, cx| {
            if this.receive(this.bus.drain_events()) {
                cx.notify();
            }
        })
        .detach();
        view
    }

    fn receive(&mut self, events: Vec<BusEvent>) -> bool {
        let mut changed = false;
        for event in events {
            let BusEvent::Deliver { topic, payload, .. } = event else {
                continue;
            };
            let Ok(scene) = String::from_utf8(payload) else {
                continue;
            };
            match topic.as_str() {
                "scene/selected" => self.selected = scene,
                _ => continue,
            }
            changed = true;
        }
        changed
    }
}

impl Render for AppView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x22282f))
            .text_color(rgb(0xf1f3f5))
            .font_family("Inter")
            .p(px(24.))
            .gap(px(12.))
            .child(div().text_size(px(22.)).child("Stage"))
            .child(div().text_size(px(28.)).text_color(rgb(0x80e6be)).child(
                if self.selected.is_empty() {
                    "Choose a scene".to_owned()
                } else {
                    self.selected.clone()
                },
            ))
            .child(
                div().flex().child(
                    button("take", "Take live")
                        .primary()
                        .disabled(self.selected.is_empty())
                        .on_click(cx.listener(|this, _: &ClickEvent, _, _| {
                            let _ = this
                                .bus
                                .publish("scene/live", this.selected.as_bytes(), true);
                        })),
                ),
            )
    }
}
