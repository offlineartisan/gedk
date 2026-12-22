//! Four-bar Spool engine. The keys, guitar and filtered feedback path follow
//! musicians/spool/src/signal.rs. Only tempo or input edits resynthesize the phrase.
use std::{
    f32::consts::TAU,
    sync::{Arc, OnceLock},
    time::Instant,
};

pub const BARS: usize = 4;
const RATE: usize = 24_000;
const DIVISIONS: [&str; 3] = ["1/8", "1/8·", "1/4"];

#[derive(Clone, Copy, Debug, PartialEq)]
struct Patch {
    tempo: i32,
    division: usize,
    repeats: i32,
    mix: i32,
    guitar: bool,
    echo: bool,
}

impl Patch {
    fn milliseconds(self) -> f32 {
        [30_000., 45_000., 60_000.][self.division] / self.tempo as f32
    }

    fn frames(self) -> usize {
        (RATE * 240 * BARS + self.tempo as usize / 2) / self.tempo as usize
    }

    fn phrase(self) -> Vec<f32> {
        let mut out = vec![0.; self.frames()];
        let beat = 60. / self.tempo as f32;
        let mut note = |pitch: i32, start: f32, length: f32, volume: f32, bright: bool| {
            let first = (start * beat * RATE as f32).round() as usize;
            let n = ((length * beat * RATE as f32).round() as usize).min(out.len() - first);
            let freq = 440. * 2.0f32.powf((pitch - 69) as f32 / 12.);
            let step = TAU * freq / RATE as f32;
            let decay = if bright { 6.2 } else { 3.4 };
            for (i, sample) in out[first..first + n].iter_mut().enumerate() {
                let t = i as f32 / RATE as f32;
                let phase = step * i as f32;
                let partial = if bright {
                    (2.01 * phase).sin() * 0.46
                        + (3.002 * phase).sin() * 0.29
                        + (5.02 * phase).sin() * 0.18
                } else {
                    (2.007 * phase).sin() * 0.22 + (3.01 * phase).sin() * 0.095
                };
                let onset = (t * 225.).min(1.);
                let fall = ((n - i) as f32 / 520.).min(1.);
                let env = onset * fall * (-t * decay).exp();
                *sample += volume * env * (phase.sin() + partial * env);
            }
        };
        // Dm9 / G13 / Cmaj9 / Am9. Leave the backbeat open for repeats.
        for (i, [root, a, b, c, d]) in [
            [38, 53, 60, 64, 69],
            [31, 53, 59, 64, 69],
            [36, 52, 59, 62, 67],
            [33, 55, 59, 64, 72],
        ]
        .into_iter()
        .enumerate()
        {
            let t = 4. * i as f32;
            note(root, t, 3.6, 0.156, false);
            note(root + 12, t + 2.5, 1.5, 0.084, false);
            for (k, p) in [a, b, c].into_iter().enumerate() {
                note(p, t + 0.02 * k as f32, 2.6, 0.076, self.guitar);
            }
            let melody = if i % 2 == 0 {
                [d, c, b, c + 12]
            } else {
                [c + 12, d, c, b]
            };
            for (j, p) in melody.into_iter().enumerate() {
                note(
                    p,
                    t + [0.48, 1.45, 2., 3.25][j],
                    0.74,
                    if j == 2 { 0.22 } else { 0.162 },
                    self.guitar,
                );
            }
        }
        out
    }

    fn process(self, input: &[f32]) -> Vec<f32> {
        if !self.echo || self.mix == 0 {
            return input.to_vec();
        }
        let period = (self.milliseconds() * RATE as f32 * 0.001).round() as usize;
        let mut tape = vec![0.; period];
        let mut high_cut = 0.0;
        let mut cursor = 0;
        let feedback = self.repeats as f32 * 0.009;
        let wet = self.mix as f32 * 0.01;
        let mut tick = |dry: f32| {
            high_cut += 0.46 * (tape[cursor] - high_cut);
            let sum: f32 = dry + high_cut * feedback;
            tape[cursor] = sum / (1. + 0.28 * sum.abs());
            cursor += 1;
            if cursor == period {
                cursor = 0;
            }
            (dry * (1. - 0.40 * wet) + high_cut * wet).clamp(-0.99, 0.99)
        };
        // Prime the reels so the first beat contains the previous bar's tail.
        for &x in input {
            tick(x);
        }
        input.iter().copied().map(tick).collect()
    }
}

#[derive(Clone, Debug)]
pub struct Engine {
    patch: Patch,
    history: Vec<Patch>,
    last_tap: Option<Instant>,
    input: Arc<OnceLock<Vec<f32>>>,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            patch: Patch {
                tempo: 120,
                division: 2,
                repeats: 44,
                mix: 64,
                guitar: false,
                echo: true,
            },
            history: Vec::new(),
            last_tap: None,
            input: Arc::default(),
        }
    }
}

impl Engine {
    pub fn act(&mut self, id: &str, delta: i32) {
        self.act_at(id, delta, Instant::now());
    }

    fn act_at(&mut self, id: &str, delta: i32, now: Instant) {
        let old = self.patch;
        let p = &mut self.patch;
        match id {
            "1" => p.division = 0,
            "2" => p.division = 1,
            "3" => p.division = 2,
            "delay" if delta == 0 => p.division = (p.division + 1) % 3,
            "delay" => p.division = p.division.saturating_add_signed(delta as isize).min(2),
            "repeats" => p.repeats = p.repeats.saturating_add(delta).clamp(0, 100),
            "mix" => p.mix = p.mix.saturating_add(delta).clamp(0, 100),
            "tempo" => p.tempo = p.tempo.saturating_add(delta).clamp(60, 190),
            "echo" => p.echo = !p.echo,
            "keys" => p.guitar = false,
            "guitar" => p.guitar = true,
            "source" => p.guitar = !p.guitar,
            "tap" => {
                if let Some(last) = self.last_tap.replace(now) {
                    let ms = now.duration_since(last).as_millis();
                    if (316..=1000).contains(&ms) {
                        p.tempo = (60_000. / ms as f32).round() as i32;
                    }
                }
            }
            "undo" => *p = self.history.pop().unwrap_or(old),
            _ => return,
        }
        if id != "undo" && *p != old {
            if self.history.len() == 64 {
                self.history.remove(0);
            }
            self.history.push(old);
        }
        if p.guitar != old.guitar || p.tempo != old.tempo {
            self.input = Arc::default();
        }
    }

    pub fn active(&self, id: &str) -> bool {
        let p = self.patch;
        match id {
            "1" => p.division == 0,
            "2" => p.division == 1,
            "3" => p.division == 2,
            "keys" => !p.guitar,
            "guitar" | "source" => p.guitar,
            "echo" => p.echo,
            "tap" => self
                .last_tap
                .is_some_and(|when| when.elapsed().as_millis() < 160),
            _ => false,
        }
    }

    pub fn norm(&self, id: &str) -> f32 {
        let p = self.patch;
        match id {
            "delay" => p.division as f32 / 2.,
            "tempo" => (p.tempo - 60) as f32 / 130.,
            "repeats" => p.repeats as f32 / 100.,
            "mix" => p.mix as f32 / 100.,
            _ => self.active(id) as u8 as f32,
        }
    }

    pub fn value(&self, id: &str) -> String {
        let p = self.patch;
        match id {
            "delay" => DIVISIONS[p.division].into(),
            "ms" => format!("{:.0}", p.milliseconds()),
            "tempo" | "tap" => p.tempo.to_string(),
            "repeats" => format!("{}%", p.repeats),
            "mix" => format!("{}%", p.mix),
            "source" => if p.guitar { "Guitar" } else { "Keys" }.into(),
            "echo" => if p.echo { "Echo" } else { "Bypass" }.into(),
            _ => String::new(),
        }
    }

    pub fn status(&self, frame: usize) -> String {
        let p = self.patch;
        let bar = (frame % p.frames()) * BARS / p.frames() + 1;
        format!(
            "{bar}/{BARS} · {} · {} · {} ms · {} BPM",
            self.value("source"),
            self.value("echo"),
            self.value("ms"),
            p.tempo
        )
    }

    pub fn sounding(&self, _: usize) -> [u8; 4] {
        [48; 4]
    }
    pub fn note_name(&self, _: u8) -> String {
        String::new()
    }
    pub fn peak(&self, id: &str, frame: usize, output: &[f32]) -> f32 {
        let dry = self.input.get_or_init(|| self.patch.phrase());
        let wet = if self.patch.echo {
            self.patch.mix as f32 / 100.
        } else {
            0.
        };
        let start = frame % output.len();
        (start..(start + 480).min(output.len()))
            .map(|i| match id {
                "input" => dry[i],
                "echo" => output[i] - dry[i] * (1. - 0.4 * wet),
                _ => output[i],
            })
            .fold(0f32, |m, s| m.max(s.abs()))
    }
    pub fn samples(&self) -> Vec<f32> {
        self.patch
            .process(self.input.get_or_init(|| self.patch.phrase()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn division_and_tempo_set_the_first_echo() {
        let mut e = Engine::default();
        let mut impulse = vec![0.; RATE * 2];
        impulse[0] = 1.;
        e.act("repeats", -100);
        for (id, ms) in [("1", 250), ("2", 375), ("3", 500)] {
            e.act(id, 0);
            assert!(e.active(id));
            assert_eq!(e.value("ms"), ms.to_string());
            let y = e.patch.process(&impulse);
            let arrival = ms * RATE / 1000;
            assert!(y[1..arrival].iter().all(|x| x.abs() < 1e-5));
            assert!(y[arrival] > 0.1);
        }
        let start = Instant::now();
        e.act_at("tap", 0, start);
        e.act_at("tap", 0, start + std::time::Duration::from_millis(750));
        assert_eq!(e.value("tempo"), "80");
        assert_eq!(e.samples().len(), RATE * 12);
        assert_eq!(e.status(3 * RATE), "2/4 · Keys · Echo · 750 ms · 80 BPM");
    }

    #[test]
    fn every_signal_edit_is_audible_and_reversible() {
        let mut e = Engine::default();
        let original = e.samples();
        assert_eq!(original.len(), RATE * 8);
        assert!(original.iter().any(|x| x.abs() > 0.2));
        for (id, step) in [
            ("mix", 1),
            ("repeats", -1),
            ("delay", 0),
            ("guitar", 0),
            ("echo", 0),
            ("tempo", 3),
        ] {
            e.act(id, step);
            assert_ne!(e.samples(), original);
            e.act("undo", 0);
            assert_eq!(e.samples(), original);
        }
        e.act("mix", -100);
        let dry = e.samples();
        e.act("mix", 100);
        e.act("echo", 0);
        assert_eq!(e.samples(), dry);
        e.act("source", 0);
        assert_ne!(e.samples(), dry);
    }

    #[test]
    fn full_feedback_at_limit_tempos_stays_bounded() {
        let mut e = Engine::default();
        e.act("mix", 100);
        e.act("repeats", 100);
        for step in [i32::MAX, i32::MIN] {
            e.act("tempo", step);
            assert!(e.samples().iter().all(|x| x.abs() < 1.));
            assert!((0.0..=1.0).contains(&e.norm("tempo")));
            assert!(e.status(usize::MAX).chars().count() <= 42);
        }
    }
}
