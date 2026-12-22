use crate::{
    audio::{self, Clip, Player},
    design::*,
    engine::Engine,
    node_bus::{BusEvent, NodeBusClient},
};
use gedk::prelude::*;
use std::sync::Arc;

pub struct AppView {
    pub(crate) engine: Engine,
    pub(crate) clip: Clip,
    pub(crate) player: Option<Player>,
    pub(crate) focus: Vec<FocusHandle>,
    pub(crate) compact: bool,
    pub(crate) message: String,
    pub(crate) drag: (f32, bool),
    pub(crate) peaks: Vec<f32>,
    bus: Option<NodeBusClient>,
}

fn peaks(clip: &[f32]) -> Vec<f32> {
    clip.chunks(clip.len().div_ceil(128))
        .map(|chunk| chunk.iter().fold(0f32, |peak, v| peak.max(v.abs())))
        .collect()
}

impl AppView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let bus = NodeBusClient::connect_from_env(env!("CARGO_PKG_NAME"));
        if let Some(b) = &bus {
            let _ = b.join("instruments/transport");
        }
        let engine = Engine::default();
        let clip = Arc::new(engine.samples());
        Self {
            engine,
            peaks: peaks(&clip),
            clip,
            player: None,
            bus,
            focus: (0..96).map(|i| cx.focus_handle().tab_index(i)).collect(),
            compact: false,
            message: String::new(),
            drag: (0., false),
        }
    }
    pub fn playing(&self) -> bool {
        self.player.as_ref().is_some_and(|p| !p.one_shot)
    }
    pub fn frame(&self) -> usize {
        self.player
            .as_ref()
            .filter(|p| !p.one_shot)
            .map_or(0, |p| p.position(self.clip.len()))
    }
    pub fn status(&self) -> String {
        if !self.message.is_empty() {
            return self.message.clone();
        }
        if self.frame() == usize::MAX {
            return "Count-in".into();
        }
        self.engine.status(self.frame())
    }
    fn start(&mut self, clip: Clip, one_shot: bool) {
        self.player = None;
        match Player::start(clip, !one_shot && self.engine.active("count"), one_shot) {
            Ok(p) => self.player = Some(p),
            Err(e) => self.message = format!("Audio unavailable · {e}"),
        }
    }
    pub(crate) fn edit(&mut self, id: &str, delta: i32) {
        self.message.clear();
        match id {
            "play" => {
                if self.playing() {
                    self.player = None;
                } else {
                    self.start(self.clip.clone(), false);
                }
            }
            "wav" => {
                self.message = match audio::export(&self.clip) {
                    Ok(path) => format!("Saved {}", path.display()),
                    Err(e) => format!("WAV error · {e}"),
                }
            }
            "layout" => self.compact = !self.compact,
            _ => {
                let (key, step) = if let Some(k) = id.strip_suffix('+') {
                    (k, 1)
                } else if let Some(k) = id.strip_suffix('-') {
                    (k, -1)
                } else {
                    (id, delta)
                };
                self.engine.act(key, step);
                let rewind = DEVICE == "voicing" && matches!(key, "chord" | "1" | "2" | "3" | "4");
                self.clip = Arc::new(self.engine.samples());
                self.peaks = peaks(&self.clip);
                if let Some(p) = self.player.as_ref().filter(|p| !p.one_shot) {
                    p.replace(self.clip.clone(), rewind);
                }
            }
        }
        if let Some(bus) = &self.bus {
            let _ = bus.publish("instruments/state", self.status().as_bytes(), false);
        }
    }
    pub(crate) fn audition(&mut self, n: u8) {
        let clip = audio::note(n);
        self.message.clear();
        if let Some(p) = self.player.as_ref().filter(|p| !p.one_shot) {
            p.audition(clip);
        } else {
            self.start(clip, true);
        }
    }
    fn poll_bus(&mut self) {
        let events = self
            .bus
            .as_ref()
            .map_or_else(Vec::new, NodeBusClient::drain_events);
        for event in events {
            match event {
                BusEvent::Deliver { payload, .. } => match payload.as_slice() {
                    b"play" if !self.playing() => self.edit("play", 0),
                    b"stop" => self.player = None,
                    _ => {}
                },
                #[cfg(unix)]
                BusEvent::RpcCall {
                    from,
                    req_id,
                    method,
                    ..
                } => {
                    if let Some(b) = &self.bus {
                        let _ = b.rpc_reply(
                            req_id,
                            &from,
                            method == "status",
                            self.status().as_bytes(),
                        );
                    }
                }
                _ => {}
            }
        }
    }
    fn shortcut(&mut self, key: &str) -> bool {
        if DEVICE == "voicing" {
            let notes = [
                "c", "f", "v", "g", "b", "n", "j", "m", "k", ",", "l", ".", "/",
            ];
            if let Some(n) = notes.iter().position(|k| *k == key) {
                self.audition(60 + n as u8);
                return true;
            }
        }
        let id = match (DEVICE, key) {
            (_, "space" | " ") => "play",
            (_, "z") => "undo",
            (_, "w") => "wav",
            (_, "h") => "layout",
            (_, "1" | "2" | "3") | ("voicing" | "calltime", "4") | ("calltime", "0") => key,
            ("spool", "b") => "echo",
            ("spool", "t") => "tap",
            ("spool", "g") => "source",
            ("spool", "left") => "mix-",
            ("spool", "right") => "mix+",
            ("spool", "up") => "repeats+",
            ("spool", "down") => "repeats-",
            ("voicing", "r") => "root",
            ("voicing", "a") => "arp",
            ("voicing", "o") => "spread",
            ("voicing", "left") => "invert-",
            ("voicing", "right") => "invert+",
            ("voicing", "up") => "key+",
            ("voicing", "down") => "key-",
            ("calltime", "d") => "drums",
            ("calltime", "b") => "bass",
            ("calltime", "k") => "keys",
            ("calltime", "g") => "guitar",
            ("calltime", "m") => "click",
            ("calltime", "c") => "count",
            (_, "=" | "+") => "tempo+",
            (_, "-") => "tempo-",
            _ => return false,
        };
        self.edit(id, 0);
        true
    }
}

impl Render for AppView {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.poll_bus();
        if let Some(ok) = self.player.as_mut().and_then(Player::ended) {
            self.player = None;
            if !ok {
                self.message = "Audio unavailable · Check ALSA output".into();
            }
        }
        if self.player.is_some() || self.bus.is_some() || self.engine.active("tap") {
            w.request_animation_frame();
        }
        if w.focused_id().is_none() {
            w.focus(&self.focus[0], cx.app_mut());
        }
        self.surface(w, cx)
            .track_focus(&self.focus[0])
            .on_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                if !e.is_held && e.keystroke.modifiers.is_empty() && s.shortcut(&e.keystroke.key) {
                    w.stop_propagation();
                    cx.notify();
                }
            }))
    }
}
