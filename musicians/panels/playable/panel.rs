//! A native control tree built from the two layout tables. All readouts,
//! meters and control positions are driven by the same loop as the transport.
use crate::{app::AppView, design::*};
use gedk::{Corners, prelude::*};

pub struct Cell(
    pub &'static str,
    pub &'static str,
    pub f32,
    pub f32,
    pub f32,
    pub f32,
);
const FACE: u32 = COLORS[0];
const INK: u32 = COLORS[1];
const HOT: u32 = COLORS[2];
const GLASS: u32 = COLORS[3];
const PHOS: u32 = COLORS[4];
const CAP: u32 = COLORS[5];
const PRINT: u32 = COLORS[6];
const BODY: u32 = COLORS[7];
fn mix(a: u32, b: u32, weight: f32) -> u32 {
    [0, 8, 16]
        .into_iter()
        .map(|s| {
            let c = |v: u32| ((v >> s) & 255u32) as f32;
            ((c(a) * (1. - weight) + c(b) * weight).round() as u32) << s
        })
        .sum()
}
fn contrast(c: u32) -> u32 {
    if (c >> 16) * 3 + (c >> 8 & 255) * 6 + (c & 255) > 1400 {
        0x101318
    } else {
        0xfffcf5
    }
}
fn rect(x: f32, y: f32, w: f32, h: f32) -> Div {
    div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(w))
        .h(px(h))
        .overflow_hidden()
}
fn label(x: f32, y: f32, w: f32, h: f32, s: impl Into<String>, size: f32, color: u32) -> Div {
    let s = s.into();
    let n = s
        .chars()
        .map(|c| {
            if " .:·ilI".contains(c) {
                0.36
            } else if c.is_ascii_lowercase() {
                0.61
            } else {
                0.74
            }
        })
        .sum::<f32>()
        .max(1.);
    let fs = size.min(h * 0.76).min((w - 3.) / n).max(7.);
    rect(x, y, w, h)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(fs))
        .line_height(px(fs * 1.1))
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(color))
        .whitespace_nowrap()
        .child(s)
}
fn plot(win: &mut Window, x: f32, y: f32, w: f32, h: f32, r: f32, c: u32) {
    win.paint_quad(PaintQuad {
        corner_radii: Corners::all(px(r)),
        ..fill(Bounds::new(point(px(x), px(y)), size(px(w), px(h))), rgb(c))
    })
}
fn dial(v: f32, kind: &str, active: bool) -> impl IntoElement {
    let slide = kind == "slide";
    let fader = kind == "fader";
    canvas(move |b, win, _| {
        let (w, h) = (b.size.width.0, b.size.height.0);
        let (x, y) = (b.origin.x.0 + w / 2., b.origin.y.0 + h / 2.);
        let ink = if active { HOT } else { mix(FACE, INK, 0.6) };
        if slide || fader {
            let len = ((if slide { w } else { h }) - 10.).max(4.);
            let cross = if slide { h } else { w };
            let cap = (cross * 0.72).clamp(12., 26.);
            let mut draw = |p: f32, q: f32, a: f32, d: f32, color| {
                if slide {
                    plot(win, x + p - a / 2., y + q - d / 2., a, d, 2., color)
                } else {
                    plot(win, x + q - d / 2., y - p - a / 2., d, a, 2., color)
                }
            };
            for i in 0..=10 {
                draw(
                    (i as f32 / 10. - 0.5) * len,
                    0.,
                    1.,
                    if i % 5 == 0 { cap * 0.88 } else { cap * 0.58 },
                    mix(FACE, INK, 0.55),
                );
            }
            draw(0., 0., len + 4., 4., 0x15171a);
            draw((v - 1.) * len / 2., 0., len * v, 2., ink);
            let p = (v - 0.5) * len;
            let tw = if cross < 22. { 9. } else { 11. };
            draw(p, 0., tw + 2., cap + 2., 0x101010);
            draw(p, 0., tw, cap, BODY);
            draw(p, 0., 2., (cap - 2.).max(4.), contrast(BODY));
            return;
        }
        let r = w.min(h) * 0.48;
        let dot = |win: &mut Window, t: f32, d: f32, sz: f32, c| {
            let a = (t - 0.5) * 4.712389;
            plot(
                win,
                x + d * a.sin() - sz / 2.,
                y - d * a.cos() - sz / 2.,
                sz,
                sz,
                sz / 2.,
                c,
            );
        };
        let round = |win: &mut Window, p: f32, dy: f32, c| {
            plot(
                win,
                x - p * r,
                y - p * r + dy,
                2. * p * r,
                2. * p * r,
                p * r,
                c,
            )
        };
        for i in 0..=24 {
            let t = i as f32 / 24.;
            let c = if t <= v { ink } else { mix(FACE, INK, 0.38) };
            let sz = if i % 6 == 0 {
                (r * 0.14).clamp(1.8, 3.2)
            } else {
                (r * 0.08).clamp(1.2, 1.7)
            };
            dot(win, t, r * 0.94, sz, c);
        }
        round(win, 0.79, 2., mix(FACE, 0, 0.8));
        round(win, 0.78, 0., mix(BODY, INK, 0.5));
        round(win, 0.73, 0., BODY);
        if matches!(
            STYLE,
            "broadcast-desk" | "mastering-rack" | "deco-cabinet" | "nixie-lab"
        ) {
            for j in 0..42 {
                dot(
                    win,
                    j as f32 / 31.5,
                    0.68 * r,
                    1.5,
                    mix(BODY, contrast(BODY), 0.33),
                );
            }
        }
        round(win, 0.58, -1., mix(BODY, 0xffffff, 0.08));
        if matches!(STYLE, "field-radio" | "factory-control") {
            for j in -14..=17 {
                dot(win, v, r * j as f32 / 22., r * 0.32, 0x151617);
            }
        }
        if STYLE == "rational-hifi" {
            dot(win, v, r * 0.51, (r * 0.25).clamp(2.5, 5.), 0x141414);
        } else {
            for j in 3..=15 {
                dot(
                    win,
                    v,
                    j as f32 * r / 21.,
                    (r * 0.09).max(1.8),
                    contrast(BODY),
                );
            }
        }
    })
    .size_full()
}

fn caption(id: &str) -> &str {
    match (DEVICE, id) {
        ("spool", "1") => "1/8",
        ("spool", "2") => "1/8 ·",
        ("spool", "3") => "1/4",
        ("voicing", "1") => "I",
        ("voicing", "2") => "vi",
        ("voicing", "3") => "ii",
        ("voicing", "4") => "V",
        ("calltime", "1") => "Verse",
        ("calltime", "2") => "Chorus",
        ("calltime", "3") => "Bridge",
        ("calltime", "4") => "Outro",
        ("calltime", "0") => "Full",
        (_, "play") => "Play",
        (_, "tap") => "Tap",
        (_, "wav") => "WAV",
        (_, "echo") => "Echo",
        (_, "keys") => "Keys",
        (_, "guitar") => "Guitar",
        (_, "repeats-") => "Rep −",
        (_, "repeats+") => "Rep +",
        (_, "mix-") => "Mix −",
        (_, "mix+") => "Mix +",
        (_, "invert-") => "Inv ←",
        (_, "invert+") => "Inv →",
        (_, "key-") => "Key −",
        (_, "key+") => "Key +",
        (_, "tempo-") => "BPM −",
        (_, "tempo+") => "BPM +",
        (_, "count") => "Count",
        (_, "click") => "Click",
        (_, "undo") => "Undo",
        (_, "arp") => "Arp",
        (_, "spread") => "Spread",
        (_, "root") => "Root",
        (_, "bass") => "Bass",
        (_, "drums") => "Drums",
        (_, "tempo") => "Tempo",
        (_, "repeats") => "Repeats",
        (_, "mix") => "Mix",
        (_, "delay") => "Delay",
        (_, "voice1") => "Voice 1",
        (_, "voice2") => "Voice 2",
        (_, "voice3") => "Voice 3",
        (_, "voice4") => "Voice 4",
        (_, "section") => "Section",
        (_, "chord") => "Chord",
        _ => id,
    }
}
fn pad(w: f32, h: f32, title: &str, sub: &str, on: bool, primary: bool, idx: usize) -> Div {
    let round = STYLE == "arcade-phosphor" || STYLE == "playroom";
    let radius = if round {
        45.
    } else if STYLE == "kiln-ceramic" {
        17.
    } else if STYLE == "flight-deck" {
        6.
    } else {
        3.
    };
    let has_sub = !sub.is_empty() && h >= 54.;
    let pad_v = if has_sub {
        18.
    } else if h < 28. {
        3.
    } else {
        5.
    };
    let height = (h - pad_v).min(if round { 44. } else { 34. }).max(12.);
    let width = (w - if w < 36. { 2. } else { 4. })
        .min(if round { height.max(32.) } else { 112. })
        .max(12.);
    let x = (w - width) / 2.;
    let y = (h - height - if has_sub { 14. } else { 1. }) / 2.;
    let mut bg = if primary || on { HOT } else { CAP };
    if STYLE == "arcade-phosphor" && !primary && !on {
        bg = 0x303344;
    }
    if STYLE == "playroom" && !primary && !on {
        bg = mix(CAP, COLORS[8 + idx % 4], 0.14);
    }
    let ink = if bg == CAP { PRINT } else { contrast(bg) };
    let text = if STYLE == "playroom" {
        title.to_lowercase()
    } else {
        title.to_owned()
    };
    let casing = mix(FACE, 0, 0.58);
    let mut out = div()
        .size_full()
        .relative()
        .child(
            rect(x - 1., y - 1., width + 2., height + if h < 28. { 2. } else { 4. })
                .rounded(px(radius))
                .bg(rgb(casing)),
        )
        .child(
            rect(x, y, width, height + if h < 28. { 1. } else { 2. })
                .rounded(px(radius))
                .bg(rgb(mix(bg, 0, 0.36))),
        )
        .child(
            rect(x, y, width, height)
                .rounded(px(radius))
                .bg(rgb(bg))
                .border_1()
                .border_color(rgb(mix(bg, INK, 0.22)))
                .child(label(
                    0.,
                    0.,
                    width - 2.,
                    height - 2.,
                    text,
                    if primary { 12. } else { 10.5 },
                    ink,
                )),
        );
    if on && !primary {
        let led_w = (width * 0.4).clamp(6., 12.);
        out = out.child(rect((w - led_w) / 2., y + height - 4., led_w, 2.).bg(rgb(ink)));
    }
    if has_sub {
        out = out.child(label(0., y + height + 2., w, 13., sub, 9., INK));
    }
    out
}

impl AppView {
    fn control(&self, idx: usize, cell: &Cell, w: f32, h: f32, cx: &mut Context<Self>) -> Div {
        let Cell(kind, id, ..) = *cell;
        let slider = kind != "button";
        let f = self.focus[idx].clone();
        let title = match id {
            "play" if self.playing() => "Stop",
            "layout" if self.compact => "Plugin",
            "layout" => "Live height",
            _ => caption(id),
        };
        let on = if id == "play" {
            self.playing()
        } else {
            self.engine.active(id)
        };
        let value = self.engine.value(id);
        let pos = self.engine.norm(id);
        let mut el = div()
            .relative()
            .w(px(w))
            .h(px(h))
            .id(format!("control-{idx}"))
            .cursor_pointer()
            .a11y_name(title.to_owned())
            .track_focus(&f)
            .focus(|s| s.bg(rgb(mix(FACE, INK, 0.14))))
            .hover(|s| s.bg(rgb(mix(FACE, INK, 0.09))));
        if !slider {
            let sub = match (DEVICE, id) {
                ("voicing", "1" | "2" | "3" | "4") => value,
                ("calltime", "drums" | "bass" | "keys" | "guitar") => value,
                (_, "play") => "SPACE".into(),
                (_, "wav") => "EXPORT".into(),
                (_, "tap") => format!("{value} BPM"),
                ("spool", "1") => "EIGHTH".into(),
                ("spool", "2") => "DOTTED".into(),
                ("spool", "3") => "QUARTER".into(),
                ("calltime", "1" | "2" | "3" | "4") => format!("LOOP {id}"),
                _ => String::new(),
            };
            return el
                .a11y_role(AccessibilityRole::Button)
                .a11y_selected(on)
                .child(pad(w, h, title, &sub, on, id == "play", idx))
                .on_click(cx.listener(move |s, _: &ClickEvent, win, cx| {
                    win.focus(&f, cx);
                    s.edit(id, 0);
                    cx.notify();
                }))
                .on_key_down(cx.listener(move |s, e: &KeyDownEvent, win, cx| {
                    if e.keystroke.key == "enter" {
                        s.edit(id, 0);
                        win.stop_propagation();
                        cx.notify();
                    }
                }));
        }
        let horizontal = kind == "slide";
        let edge = (w * 0.24).clamp(24., 54.).min(w * 0.32);
        let head = if h < 48. { 0. } else { 12. };
        let foot = if h < 34. { 11. } else { 13. };
        let area = (h - head - foot)
            .max(1.)
            .min(if kind == "knob" { 96. } else { 180. });
        let steps = if id == "tempo" {
            130.
        } else if id.starts_with("voice") {
            36.
        } else {
            100.
        };
        let range = match id {
            _ if horizontal => (w - 2. * edge - 10.).max(1.) / steps,
            _ if kind == "fader" => (area - 10.).max(1.) / steps,
            "chord" | "delay" | "section" => 20.,
            "tempo" => 1.,
            _ if id.starts_with("voice") => 4.,
            _ => 1.5,
        };
        let graphic = dial(pos, kind, on || DEVICE != "calltime");
        el = el
            .a11y_role(AccessibilityRole::Slider)
            .a11y_value(value.clone())
            .a11y_numeric(pos as f64, 0., 1., 0.01);
        if horizontal {
            el = el
                .child(label(0., 0., edge, h, title, 9.5, INK))
                .child(rect(edge, 0., w - 2. * edge, h).child(graphic))
                .child(label(w - edge, 0., edge, h, value, 10., INK));
        } else {
            let top = (h - head - area - foot) / 2.;
            if head > 0. {
                el = el.child(label(0., top, w, head, title.to_uppercase(), 9., INK));
            }
            let value = if head == 0. {
                format!("{title} {value}")
            } else {
                value
            };
            el = el
                .child(rect(0., top + head, w, area).child(graphic))
                .child(label(0., top + head + area, w, foot, value, 10., INK));
        }
        el.on_mouse_down(
            MouseButton::Left,
            cx.listener(move |s, e: &MouseDownEvent, win, cx| {
                win.focus(&f, cx);
                win.capture_pointer_with_on_cancel(|_, _| {});
                s.drag = (
                    if horizontal {
                        e.position.x.0
                    } else {
                        -e.position.y.0
                    },
                    false,
                );
            }),
        )
        .on_mouse_move(cx.listener(move |s, e: &MouseMoveEvent, win, cx| {
            if e.pressed_button == Some(MouseButton::Left)
                && win.dispatching_element_has_pointer_capture()
            {
                let at = if horizontal {
                    e.position.x.0
                } else {
                    -e.position.y.0
                };
                let delta = ((at - s.drag.0) / range) as i32;
                if delta != 0 {
                    s.drag = (s.drag.0 + delta as f32 * range, true);
                    s.edit(id, delta);
                    cx.notify();
                }
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |s, _: &MouseUpEvent, _, cx| {
                if !s.drag.1 && (DEVICE == "calltime" || matches!(id, "delay" | "chord")) {
                    s.edit(id, 0);
                    cx.notify();
                }
            }),
        )
        .on_key_down(cx.listener(move |s, e: &KeyDownEvent, win, cx| {
            let delta = match e.keystroke.key.as_str() {
                "right" | "up" => 1,
                "left" | "down" => -1,
                "enter" => 0,
                _ => return,
            };
            s.edit(id, delta);
            win.stop_propagation();
            cx.notify();
        }))
        .on_a11y_increment(cx.handler(move |s, _, cx| {
            s.edit(id, 1);
            cx.notify();
        }))
        .on_a11y_decrement(cx.handler(move |s, _, cx| {
            s.edit(id, -1);
            cx.notify();
        }))
    }
    fn piano(&self, w: f32, h: f32, cx: &mut Context<Self>) -> Div {
        let mut kb = div().relative().size_full().bg(rgb(0x191b1d));
        let step = w / 22.;
        let held = self.engine.sounding(self.frame());
        for black in [false, true] {
            let mut i = 0;
            for n in 48u8..=84 {
                let dark = matches!(n % 12, 1 | 3 | 6 | 8 | 10);
                let left = i as f32 * step;
                if !dark {
                    i += 1;
                }
                if dark != black {
                    continue;
                }
                let active = held.iter().position(|&v| v == n);
                let bg = active.map_or(if black { 0x13171b } else { 0xf7f2df }, |k| COLORS[8 + k]);
                let width = if dark { step * 0.64 } else { step - 1. };
                let height = if dark { h * 0.62 } else { h - 2. };
                let name = format!(
                    "{}{}",
                    [
                        "C", "Db", "D", "Eb", "E", "F", "Gb", "G", "Ab", "A", "Bb", "B"
                    ][n as usize % 12],
                    n / 12 - 1
                );
                let mut key = rect(
                    if black { left - width / 2. } else { left },
                    0.,
                    width,
                    height,
                )
                .id(format!("note-{n}"))
                .bg(rgb(bg))
                .rounded(px(2.))
                .cursor_pointer()
                .a11y_role(AccessibilityRole::Button)
                .a11y_name(name.clone())
                .track_focus(&self.focus[n as usize])
                .hover(|s| s.bg(rgb(HOT)))
                .focus(|s| s.border_2().border_color(rgb(HOT)))
                .on_click(cx.listener(move |s, _: &ClickEvent, _, cx| {
                    s.audition(n);
                    cx.notify();
                }))
                .on_key_down(cx.listener(move |s, e: &KeyDownEvent, win, cx| {
                    if e.keystroke.key == "enter" {
                        s.audition(n);
                        win.stop_propagation();
                        cx.notify();
                    }
                }));
                if active.is_some() || n % 12 == 0 {
                    let lh = (height * 0.3).clamp(10., 14.);
                    key = key.child(label(0., height - lh - 1., width, lh, name, 8.5, contrast(bg)));
                }
                kb = kb.child(key);
            }
        }
        kb
    }
    fn display(&self, kind: &'static str, id: &str, w: f32, h: f32, idx: usize) -> Div {
        let frame = self.frame();
        let phase = if frame == usize::MAX {
            0.
        } else {
            (frame % self.clip.len()) as f32 / self.clip.len() as f32
        };
        let beat = (phase * 16.) as usize;
        let peak = if self.playing() && frame != usize::MAX {
            self.engine.peak(id, frame, &self.clip)
        } else {
            0.
        };
        let sounding = self.engine.sounding(frame);
        let gauge =
            kind == "vu" || matches!(STYLE, "darkroom" | "deco-cabinet") && w > 80. && h > 64.;
        let bg = if kind == "vu" { 0xeee4c8 } else { GLASS };
        let fg = if kind == "vu" { 0x211e19 } else { PHOS };
        let (big, detail) = match DEVICE {
            "spool" => (
                format!("{} ms", self.engine.value("ms")),
                format!(
                    "{}   /   {} REP   /   {} MIX",
                    self.engine.value("delay"),
                    self.engine.value("repeats"),
                    self.engine.value("mix")
                ),
            ),
            "voicing" => {
                let first = (1..=4)
                    .find(|n| self.engine.active(&n.to_string()))
                    .unwrap_or(1);
                (
                    self.engine
                        .value(&(((first - 1 + beat / 4) % 4) + 1).to_string()),
                    sounding
                        .into_iter()
                        .map(|n| self.engine.note_name(n))
                        .collect::<Vec<_>>()
                        .join("   "),
                )
            }
            _ => {
                let section = self.engine.value("section");
                let now = if self.engine.active("0") {
                    beat / 4
                } else {
                    (1..=4)
                        .find(|i| self.engine.active(&i.to_string()))
                        .unwrap_or(1)
                        - 1
                };
                (
                    format!(
                        "{}  {:02}.{}",
                        ["Verse", "Chorus", "Bridge", "Outro"][now],
                        now + 1,
                        beat % 4 + 1
                    ),
                    format!(
                        "{}   /   {} BPM   /   Dm",
                        section,
                        self.engine.value("tempo")
                    ),
                )
            }
        };
        let mut pane = div()
            .relative()
            .size_full()
            .rounded(px(if STYLE == "kiln-ceramic" { 18. } else { 5. }))
            .overflow_hidden();
        if kind == "beats" || kind == "ports" || kind == "grille" {
            if kind == "grille" {
                return pane.child(
                    canvas(move |b, win, _| {
                        for i in 0..9 {
                            let r = 1. - ((i as f32 - 4.) / 6.).powi(2);
                            plot(
                                win,
                                b.origin.x.0 + w * (0.12 + i as f32 * 0.09),
                                b.origin.y.0 + h * (0.5 - 0.42 * r),
                                3.,
                                h * 0.84 * r,
                                1.5,
                                mix(FACE, INK, 0.56),
                            );
                        }
                    })
                    .size_full(),
                );
            }
            if kind == "ports" {
                // Input and output activity rather than simulated cable sockets.
                return pane
                    .child(label(0., 0., w, h * 0.55, "OUTPUT", 11., INK))
                    .child(
                        rect(5., h * 0.6, w - 10., 6.)
                            .bg(rgb(mix(FACE, INK, 0.24)))
                            .child(rect(0., 0., (w - 10.) * peak.min(1.), 6.).bg(rgb(HOT))),
                    );
            }
            for i in 0..4 {
                let d = (w / 7.).min(16.);
                pane = pane.child(
                    rect(w * (i as f32 + 0.5) / 4. - d / 2., h / 2. - d / 2., d, d)
                        .rounded(px(d / 2.))
                        .bg(rgb(if i == beat % 4 && self.playing() {
                            HOT
                        } else {
                            mix(FACE, INK, 0.32)
                        })),
                );
            }
            return pane;
        }
        pane = pane
            .bg(rgb(bg))
            .border_1()
            .border_color(rgb(mix(bg, fg, 0.32)));
        if idx > 0 && kind == "screen" {
            // Secondary readouts show the actual patch and transport state.
            if idx == 2 {
                let text = format!("{} BPM    /    4·4", self.engine.value("tempo"));
                return pane
                    .child(label(0., h * 0.15, w, h * 0.28, "TRANSPORT", 9., fg))
                    .child(label(0., h * 0.44, w, h * 0.35, text, 14., fg));
            }
            let values = match DEVICE {
                "spool" => [
                    ("DELAY", self.engine.value("delay")),
                    ("SOURCE", self.engine.value("source")),
                    ("REPEATS", self.engine.value("repeats")),
                    ("MIX", self.engine.value("mix")),
                ],
                "voicing" => [
                    ("BASS", self.engine.note_name(sounding[0])),
                    ("TENOR", self.engine.note_name(sounding[1])),
                    ("ALTO", self.engine.note_name(sounding[2])),
                    ("HIGH", self.engine.note_name(sounding[3])),
                ],
                _ => ["drums", "bass", "keys", "guitar"].map(|id| (id, self.engine.value(id))),
            };
            let rows = if w > 220. && h < 80. {
                1
            } else if h < 80. || w > 160. {
                2
            } else {
                4
            };
            let cols = 4 / rows;
            let (cw, ch) = ((w - 8.) / cols as f32, (h - 8.) / rows as f32);
            for (j, (title, value)) in values.into_iter().enumerate() {
                let (x, y) = (4. + cw * (j % cols) as f32, 4. + ch * (j / cols) as f32);
                let mut tile = rect(x, y, cw - 3., ch - 3.)
                    .bg(rgb(mix(bg, fg, 0.09)))
                    .rounded(px(3.));
                if ch < 32. {
                    tile = tile
                        .child(label(
                            0.,
                            0.,
                            cw * 0.53,
                            ch - 3.,
                            title.to_uppercase(),
                            9.,
                            fg,
                        ))
                        .child(label(cw * 0.53, 0., cw * 0.44, ch - 3., value, 11., fg));
                } else {
                    tile = tile
                        .child(label(
                            0.,
                            ch * 0.06,
                            cw - 4.,
                            ch * 0.35,
                            title.to_uppercase(),
                            9.,
                            fg,
                        ))
                        .child(label(0., ch * 0.4, cw - 4., ch * 0.48, value, 14., fg));
                }
                pane = pane.child(tile);
            }
            return pane;
        }
        if gauge {
            let progress = if kind == "vu" {
                (peak * 1.7).sqrt().min(1.)
            } else {
                phase
            };
            pane = pane.child(
                canvas(move |b, win, _| {
                    let x = b.origin.x.0 + w * 0.5;
                    let y = b.origin.y.0 + h * 0.79;
                    let r = (w * 0.5).min(h * 0.73);
                    for i in 0..=40 {
                        let a = (i as f32 / 40. - 0.5) * 2.45;
                        for j in 0..if i % 5 == 0 { 9 } else { 3 } {
                            let p = r - j as f32;
                            plot(
                                win,
                                x + a.sin() * p,
                                y - a.cos() * p,
                                1.6,
                                1.6,
                                0.,
                                if i >= 34 { 0xe55333 } else { fg },
                            );
                        }
                    }
                    let a = (progress - 0.5) * 2.45;
                    for i in 0..(r - 4.) as i32 {
                        plot(
                            win,
                            x + a.sin() * i as f32,
                            y - a.cos() * i as f32,
                            2.,
                            2.,
                            1.,
                            if kind == "vu" { 0xa6371c } else { fg },
                        );
                    }
                    plot(win, x - 4., y - 4., 8., 8., 4., fg);
                })
                .size_full(),
            );
            let text = if kind == "vu" {
                format!("VU   /   {}", id.to_uppercase())
            } else {
                big
            };
            return pane.child(label(0., h * 0.82, w, h * 0.17, text, 21., fg));
        }
        if h < 44. {
            return pane.child(label(
                2.,
                0.,
                w - 4.,
                h,
                if w > 180. { self.status() } else { big },
                13.,
                fg,
            ));
        }
        let tall = h > 72.;
        let head = if tall { h * 0.34 } else { h * 0.48 };
        let peaks = self.peaks.clone();
        let alt = STYLE == "cyanotype" && DEVICE == "voicing";
        let readings = if alt && w > 175. {
            detail.clone()
        } else {
            big.clone()
        };
        let digit = matches!(STYLE, "split-flap" | "nixie-lab" | "field-radio");
        if digit {
            let count = readings.chars().count() as f32;
            let step = ((w - 18.) / count).min(head * 0.7);
            for (j, c) in readings.chars().enumerate() {
                let x = w / 2. - count * step / 2. + j as f32 * step;
                pane = pane
                    .child(
                        rect(x, 5., step - 2., head - 5.)
                            .bg(rgb(mix(bg, fg, 0.12)))
                            .rounded(px(if STYLE == "nixie-lab" { 11. } else { 2. })),
                    )
                    .child(label(x, 3., step - 2., head, c.to_string(), step * 1.2, fg));
                if STYLE == "split-flap" {
                    pane = pane.child(rect(x, head / 2. + 3., step, 1.).bg(rgb(bg)));
                }
            }
        } else {
            pane = pane.child(label(
                3.,
                1.,
                w - 6.,
                head,
                readings,
                if alt { 15. } else { 22. },
                fg,
            ));
        }
        let bottom = if tall { 16. } else { 3. };
        let y = head + 2.;
        let height = h - y - bottom - 3.;
        let primary = if STYLE == "cyanotype" { 0xffd166 } else { fg };
        let activity = if self.playing() { peak } else { 0. };
        let marks = sounding.map(|n| (n as f32 - 48.) / 36.);
        let gain = ["drums", "bass", "keys", "guitar"].map(|id| self.engine.norm(id));
        pane = pane.child(
            canvas(move |b, win, _| {
                let x = b.origin.x.0 + 9.;
                let y = b.origin.y.0 + y;
                let width = w - 20.;
                let dim = mix(bg, fg, 0.23);
                let wave = |i: usize, n: usize| peaks[i * peaks.len() / n];
                let marker = |win: &mut Window| {
                    plot(
                        win,
                        x + phase * width,
                        y,
                        2.,
                        height,
                        0.,
                        if STYLE == "factory-control" {
                            0xffde52
                        } else {
                            primary
                        },
                    )
                };
                match STYLE {
                    "playroom" | "kiln-ceramic" => {
                        let n = if width < 200. { 8 } else { 16 };
                        let dx = width / n as f32;
                        for i in 0..n {
                            let d = (dx * 0.7).min(height * 0.65);
                            let level = wave(i, n).min(1.);
                            let color = if i == beat * n / 16 {
                                primary
                            } else {
                                COLORS[8 + i % 4]
                            };
                            let cy = 0.5 + (level - 0.45) * 0.6;
                            plot(
                                win,
                                x + (i as f32 + 0.5) * dx - d / 2.,
                                y + (height - d) * cy,
                                d,
                                d,
                                d * 0.5,
                                color,
                            );
                        }
                    }
                    "factory-control" | "flight-deck" => {
                        for i in 0..4 {
                            let left = x + i as f32 * width / 4.;
                            let active = i == beat / 4;
                            let col = if active { primary } else { dim };
                            let hh = height.min(28.);
                            let dy = y + (height - hh) / 2.;
                            let bar_pad = if hh < 14. { 2. } else { 4. };
                            plot(win, left, dy, width / 4. - 4., hh, 3., col);
                            plot(
                                win,
                                left + 2.,
                                dy + 2.,
                                (width / 4. - 8.).max(1.),
                                (hh - 4.).max(1.),
                                2.,
                                bg,
                            );
                            let level = match DEVICE {
                                "voicing" => marks[i],
                                "calltime" => gain[i],
                                _ => wave(i, 4).min(1.),
                            };
                            plot(
                                win,
                                left + bar_pad,
                                dy + bar_pad,
                                (width / 4. - 4. - bar_pad * 2.).max(1.) * level,
                                (hh - bar_pad * 2.).max(1.),
                                2.,
                                col,
                            );
                        }
                    }
                    "mastering-rack" | "arcade-phosphor" => {
                        for i in 0..24 {
                            let n = (wave(i, 24) * 12. + activity * 3.).min(10.) as usize;
                            for j in 0..10 {
                                let c = if j > n {
                                    mix(bg, fg, 0.09)
                                } else if j >= 8 {
                                    HOT
                                } else {
                                    primary
                                };
                                plot(
                                    win,
                                    x + i as f32 * width / 24.,
                                    y + (9 - j) as f32 * height / 10.,
                                    (width / 24. - 2.).max(1.),
                                    (height / 10. - 1.).max(1.),
                                    0.,
                                    c,
                                );
                            }
                        }
                        marker(win);
                    }
                    _ => {
                        for i in 0..=8 {
                            plot(win, x + width * i as f32 / 8., y, 1., height, 0., dim);
                        }
                        for i in 0..=4 {
                            plot(win, x, y + height * i as f32 / 4., width, 1., 0., dim);
                        }
                        if STYLE == "cyanotype" && DEVICE == "voicing" {
                            for i in 0..4 {
                                let yy = y + height * (1. - marks[i]);
                                plot(
                                    win,
                                    x + i as f32 * width / 4.,
                                    yy,
                                    width / 4. - 4.,
                                    2.,
                                    0.,
                                    fg,
                                );
                                plot(win, x + i as f32 * width / 4., yy - 3., 9., 7., 3., fg);
                            }
                        } else {
                            let n = (width / 3.).clamp(12., 128.) as usize;
                            for i in 0..n {
                                let v = (wave(i, n) * 1.3).min(1.);
                                let hh = (height * v).max(1.);
                                plot(
                                    win,
                                    x + width * i as f32 / n as f32,
                                    y + (height - hh) / 2.,
                                    (width / n as f32 - 1.).max(1.),
                                    hh,
                                    0.5,
                                    if i as f32 / n as f32 <= phase {
                                        primary
                                    } else {
                                        mix(bg, fg, 0.65)
                                    },
                                );
                            }
                        }
                        marker(win);
                    }
                }
            })
            .size_full(),
        );
        if tall {
            pane = pane.child(label(
                3.,
                h - 17.,
                w - 6.,
                15.,
                if alt && w > 175. { big } else { detail },
                9.5,
                fg,
            ));
        }
        pane
    }
    fn bay(&self, title: &str, w: f32, h: f32) -> Div {
        let mut base = div().size_full().relative();
        if STYLE == "broadcast-desk" {
            return base.border_color(rgb(mix(FACE, 0, 0.5))).border_1().child(
                label(3., h - 14., w - 6., 13., title.to_uppercase(), 8.5, PRINT).bg(rgb(CAP)),
            );
        }
        let (x, y, ww, hh) = if STYLE == "mastering-rack" {
            (1., 0., 42., h)
        } else {
            (0., 1., w - 2., 13.)
        };
        let color = if STYLE == "factory-control" {
            0x1b1c1c
        } else {
            INK
        };
        let mut tag = label(x, y, ww, hh, title.to_uppercase(), 8.5, color);
        if STYLE == "factory-control" {
            tag = tag.bg(rgb(0xd0cec7));
        }
        if STYLE == "field-radio" {
            base = base.bg(rgb(0x394026));
        } else {
            base = base.bg(rgb(mix(FACE, INK, 0.045)));
        }
        base.rounded(px(5.))
            .border_1()
            .border_color(rgb(mix(FACE, INK, 0.42)))
            .child(tag)
    }

    pub(crate) fn surface(&self, win: &Window, cx: &mut Context<Self>) -> Div {
        let size = win.viewport_size();
        let (vw, vh) = (size.width.0, size.height.0);
        // A host strip shorter than the plugin window is a Live device. Shrink-wrapped
        // windows can be shorter than 200 px, so compare with the window itself.
        let short = vh < (WINDOW_HEIGHT as f32).min(200.) - 0.5;
        let compact = short || self.compact;
        let cells = if compact { LIVE } else { STANDARD };
        let (width, height) = if compact {
            (LIVE_WIDTH as f32, 169.)
        } else {
            (WINDOW_WIDTH as f32, WINDOW_HEIGHT as f32)
        };
        let scale = (vw / width)
            .min(vh / height)
            .min(if compact { 1. } else { 1.6 });
        let left = (vw - width * scale) / 2.;
        let top = if vh >= height + 64. && !compact {
            ((vh - height * scale) / 2. - 20.).max(0.)
        } else {
            (vh - height * scale) / 2.
        };
        let mut root = div()
            .size_full()
            .relative()
            .overflow_hidden()
            .font_family("Inter")
            .bg(rgb(mix(FACE, 0, 0.42)))
            .text_color(rgb(INK));
        let mut panel = rect(left, top, width * scale, height * scale).bg(rgb(FACE));
        if !compact {
            let name = if STYLE == "playroom" {
                DEVICE.to_string()
            } else {
                DEVICE.to_uppercase()
            };
            let pad_x = 8. * scale;
            let hdr_y = 2. * scale;
            let hdr_h = 18. * scale;
            let gap = 4. * scale;
            let dev_w = (width * 0.16).clamp(58., 84.) * scale;
            let name_w = (width * 0.22).clamp(78., 110.) * scale;
            let btn_w = 68. * scale;
            let status_x = pad_x + dev_w + gap + name_w + gap;
            let btn_x = (width - 8.) * scale - btn_w;
            let status_w = (btn_x - gap - status_x).max(40. * scale);
            panel = panel.child(label(
                pad_x,
                hdr_y,
                dev_w,
                hdr_h,
                name,
                12. * scale,
                INK,
            ));
            panel = panel.child(label(
                pad_x + dev_w + gap,
                hdr_y,
                name_w,
                hdr_h,
                NAME,
                9.5 * scale,
                INK,
            ));
            panel = panel.child(
                label(
                    status_x,
                    hdr_y + 1. * scale,
                    status_w,
                    hdr_h - 2. * scale,
                    self.status(),
                    9. * scale,
                    PHOS,
                )
                .bg(rgb(GLASS))
                .rounded(px(2.))
                .a11y_name(self.status()),
            );
            panel = panel.child(
                rect(btn_x, hdr_y, btn_w, hdr_h).child(self.control(
                    90,
                    &Cell("button", "layout", 0., 0., 0., 0.),
                    btn_w,
                    hdr_h,
                    cx,
                )),
            );
            if STYLE == "factory-control" {
                let count = (width / 16.) as i32;
                for i in 0..count {
                    panel = panel.child(
                        rect(
                            i as f32 * 16. * scale,
                            (height - 5.) * scale,
                            9. * scale,
                            5. * scale,
                        )
                        .bg(rgb(INK)),
                    );
                }
            }
            if matches!(
                STYLE,
                "broadcast-desk" | "mastering-rack" | "field-radio" | "nixie-lab" | "flight-deck"
            ) {
                for x in [3., width - 9.] {
                    for y in [3., height - 9.] {
                        panel = panel.child(
                            rect(x * scale, y * scale, 6., 6.)
                                .rounded(px(3.))
                                .bg(rgb(mix(INK, FACE, 0.6)))
                                .child(rect(1., 2.5, 4., 1.).bg(rgb(0x181a1b))),
                        );
                    }
                }
            }
        }
        for (i, cell) in cells.iter().enumerate() {
            let Cell(kind, id, x, y, w, h) = *cell;
            let (w, h) = (w * scale, h * scale);
            let inner = match kind {
                "box" => self.bay(id, w, h),
                "button" | "knob" | "fader" | "slide" => self.control(i + 1, cell, w, h, cx),
                "piano" => self.piano(w, h, cx),
                _ => self.display(
                    kind,
                    id,
                    w,
                    h,
                    cells[..i].iter().filter(|c| c.0 == "screen").count(),
                ),
            };
            panel = panel.child(rect(x * scale, y * scale, w, h).child(inner));
        }
        root = root.child(panel);
        if compact && !short {
            let avail_bot = vh - top - height * scale;
            if top >= 18. {
                root = root.child(label(
                    0.,
                    (top - top.min(26.)).max(0.),
                    vw,
                    top.min(24.),
                    format!("{}  ·  {}  ·  Live height", DEVICE.to_uppercase(), NAME),
                    11.,
                    INK,
                ));
            }
            if avail_bot >= 24. {
                let by = top + height * scale + 3.;
                let bh = (avail_bot - 6.).min(24.);
                let btn_w = 78.;
                root = root
                    .child(label(
                        8.,
                        by,
                        (vw - btn_w - 20.).max(60.),
                        bh,
                        self.status(),
                        10.,
                        INK,
                    ))
                    .child(
                        rect(vw - btn_w - 8., by, btn_w, bh).child(self.control(
                            90,
                            &Cell("button", "layout", 0., 0., 0., 0.),
                            btn_w,
                            bh,
                            cx,
                        )),
                    );
            } else {
                let btn_w = 64.;
                let btn_h = 18.;
                root = root.child(
                    rect(vw - btn_w - 4., 2., btn_w, btn_h).child(self.control(
                        90,
                        &Cell("button", "layout", 0., 0., 0., 0.),
                        btn_w,
                        btn_h,
                        cx,
                    )),
                );
            }
        }
        if vh - top - height * scale >= 40. && !compact {
            let tip = match DEVICE {
                "spool" => {
                    "1–3  Division      T  Tap      G  Source      B  Bypass      ↑ ↓  Repeats      ← →  Mix"
                }
                "voicing" => {
                    "1–4  Chord      ← →  Invert      ↑ ↓  Key      O  Spread      A  Arp      Z  Undo"
                }
                _ => {
                    "1–4  Loop      0  Full      D B K G  Parts      M  Click      C  Count-in      Z  Undo"
                }
            };
            root = root
                .child(label(
                    0.,
                    top + height * scale + 4.,
                    vw,
                    18.,
                    format!("Space  Play / Stop      {tip}"),
                    10.,
                    INK,
                ))
                .child(label(
                    0.,
                    top + height * scale + 22.,
                    vw,
                    16.,
                    "Drag to adjust   ·   + / −  Tempo   ·   H  Layout   ·   W  Save WAV",
                    9.5,
                    INK,
                ));
        }
        if short && !self.message.is_empty() {
            root =
                root.child(label(0., 0., vw, 16., self.message.clone(), 10., PHOS).bg(rgb(GLASS)));
        }
        root
    }
}
