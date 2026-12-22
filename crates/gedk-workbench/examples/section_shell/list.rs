use crate::node_bus::{BusEvent, NodeBusClient};
use gedk::prelude::*;
use std::time::Duration;

pub struct AppView {
    bus: NodeBusClient,
    selected: String,
    live: String,
}

impl AppView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let bus = NodeBusClient::connect_from_env("scene-list").expect("section bus");
        bus.join("scene/selected").unwrap();
        bus.join("scene/live").unwrap();
        // Only the disposable worker waits briefly for retained state on startup.
        let mut view = Self {
            bus,
            selected: String::new(),
            live: String::new(),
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
                "scene/live" => self.live = scene,
                _ => continue,
            }
            changed = true;
        }
        changed
    }
}

impl Render for AppView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0x191d22))
            .text_color(rgb(0xf1f3f5))
            .font_family("Inter")
            .p(px(24.))
            .gap(px(12.))
            .child(div().text_size(px(22.)).child("Scenes"));
        for name in ["Soundcheck", "Opening", "Encore"] {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(button(name, name).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            if this
                                .bus
                                .publish("scene/selected", name.as_bytes(), true)
                                .is_ok()
                            {
                                this.selected = name.into();
                                cx.notify();
                            }
                        },
                    )))
                    .when(self.selected == name, |d| d.child("Cued"))
                    .when(self.live == name, |d| {
                        d.child(div().text_color(rgb(0x80e6be)).child("Live"))
                    }),
            );
        }
        list
    }
}
