//! Compiled into each disposable UI worker. Each one imports only its own view,
//! the shared design system, and the same packet-4 client as a canvas sandbox.
#![allow(dead_code)]
#[path = "../src/workbench/node_bus_client.rs"]
mod client;
#[path = "../src/ui/css.rs"]
pub mod css;
#[path = "protocol.rs"]
pub mod protocol;
#[path = "../src/ui/theme.rs"]
pub mod theme;

use client::BusEvent;
pub use client::NodeBusClient;
use gedk::host::{Edits, HostState, HostView};
use gedk::prelude::*;
use protocol::{Action, Emit, ACTIONS, HOST};
use std::{cell::Cell, rc::Rc, time::Duration};

pub trait SectionExtra: Sized {
    fn new(bus: &Rc<NodeBusClient>, action_epoch: &Rc<Cell<u64>>, cx: &mut Context<Panel>) -> Self;
    fn save(&self) -> Vec<f64> {
        vec![]
    }
    fn restore(&mut self, _values: &[f64]) -> bool {
        true
    }
}

impl SectionExtra for () {
    fn new(_: &Rc<NodeBusClient>, _: &Rc<Cell<u64>>, _: &mut Context<Panel>) -> Self {}
}

pub struct Panel {
    pub bus: Rc<NodeBusClient>,
    state: HostState,
    edits: Edits,
    pub model: crate::Model,
    publish_seq: u64,
    pub action_epoch: Rc<Cell<u64>>,
    pub extra: crate::Extra,
}

impl Panel {
    fn receive(events: Vec<BusEvent>) -> Option<(u64, u64, crate::Model)> {
        events.into_iter().rev().find_map(|event| match event {
            BusEvent::Deliver {
                from,
                topic,
                payload,
                ..
            } if from == HOST && topic == env!("CARGO_PKG_NAME") => {
                serde_json::from_slice(&payload).ok()
            }
            _ => None,
        })
    }

    pub fn emit(&self) -> Emit {
        let bus = self.bus.clone();
        let epoch = self.action_epoch.clone();
        Rc::new(move |action, _, _| send(&bus, epoch.get(), action))
    }
}

pub fn send(bus: &NodeBusClient, epoch: u64, action: Action) {
    let payload = serde_json::to_vec(&(epoch, action)).unwrap();
    let _ = bus.publish(ACTIONS, &payload, false);
}

impl HostView for Panel {
    fn new(cx: &mut Context<Self>) -> Self {
        let name = env!("CARGO_PKG_NAME");
        let bus = Rc::new(NodeBusClient::connect_from_env(name).expect("Workbench section socket"));
        bus.join(name).expect("subscribe to section state");
        theme::startup(cx.app_mut(), true, false);
        // Never offer a placeholder frame for promotion. A missing or incompatible
        // retained snapshot fails warm-up, leaving the previous worker running.
        let (publish_seq, epoch, model) = (0..8)
            .find_map(|_| Self::receive(bus.drain_wait(Duration::from_millis(50))))
            .expect("missing Workbench section state");
        send(&bus, publish_seq, Action::Received);
        let action_epoch = Rc::new(Cell::new(epoch));
        let extra = <crate::Extra as SectionExtra>::new(&bus, &action_epoch, cx);
        Self {
            bus,
            publish_seq,
            action_epoch,
            model,
            state: HostState::default(),
            edits: Edits::default(),
            extra,
        }
    }

    // Chrome panels are small and change rarely. The CPU rasterizer draws them in
    // a few milliseconds without opening a GPU context in every worker process.
    const RENDER_MODE: gedk::platform::RenderMode = gedk::platform::RenderMode::Software;
    const STATE_SCHEMA: u64 = 1;
    fn save(&self) -> Vec<f64> {
        self.extra.save()
    }
    fn restore(&mut self, values: &[f64]) -> bool {
        self.extra.restore(values)
    }

    fn advance(&mut self, _: f64) -> bool {
        let Some((publish_seq, epoch, model)) = Self::receive(self.bus.drain_events()) else {
            return false;
        };
        let same_publish = publish_seq == self.publish_seq && epoch == self.action_epoch.get();
        self.publish_seq = publish_seq;
        self.action_epoch.set(epoch);
        self.model = model;
        send(&self.bus, publish_seq, Action::Received);
        !same_publish
    }

    fn state(&mut self) -> &mut HostState {
        &mut self.state
    }
    fn edits(&self) -> &Edits {
        &self.edits
    }
    fn edits_mut(&mut self) -> &mut Edits {
        &mut self.edits
    }
}
