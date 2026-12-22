//! Calltime’s four-bar “Low Tide” arrangement in D minor, adapted from
//! musicians/calltime/src/song.rs. Transport supplies count-in before the loop.
use std::{
    f32::consts::TAU,
    sync::{Arc, OnceLock},
};

pub const BARS: usize = 4;
const RATE: usize = 24_000;
const PARTS: [&str; 4] = ["drums", "bass", "keys", "guitar"];
const SECTIONS: [&str; BARS + 1] = ["Verse", "Chorus", "Bridge", "Outro", "Full song"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mix {
    gains: [u8; 4],
    muted: [bool; 4],
    tempo: u16,
    section: usize,
    click: bool,
    count: bool,
}

type Stems = Vec<[f32; 5]>;

#[derive(Clone, Default)]
struct Score(Arc<OnceLock<Stems>>);

// A transport snapshot should describe the controls without dumping the audio buffer.
impl std::fmt::Debug for Score {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Low Tide")
    }
}

#[derive(Clone, Debug)]
pub struct Engine {
    mix: Mix,
    history: Vec<Mix>,
    score: Score,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            mix: Mix {
                gains: [82, 70, 70, 64],
                muted: [false, false, true, false],
                tempo: 120,
                section: BARS,
                click: false,
                count: false,
            },
            history: Vec::new(),
            score: Score::default(),
        }
    }
}

fn part(id: &str) -> Option<usize> {
    PARTS.iter().position(|&name| name == id)
}

fn selection(id: &str) -> Option<usize> {
    match id {
        "0" => Some(BARS),
        "1" => Some(0),
        "2" => Some(1),
        "3" => Some(2),
        "4" => Some(3),
        _ => None,
    }
}

impl Engine {
    pub fn act(&mut self, id: &str, delta: i32) {
        let before = self.mix;
        let m = &mut self.mix;
        if let Some(i) = part(id) {
            if delta == 0 {
                m.muted[i] = !m.muted[i];
            } else {
                // Turning a muted strip up brings it back from zero. Muting
                // with a click instead retains its level for the next click.
                let level = if m.muted[i] { 0 } else { i32::from(m.gains[i]) };
                let next = level.saturating_add(delta).clamp(0, 100);
                m.muted[i] = next == 0;
                if next > 0 {
                    m.gains[i] = next as u8;
                }
            }
        } else if let Some(i) = selection(id) {
            m.section = if m.section == i { BARS } else { i };
        } else {
            match id {
                "click" => m.click = !m.click,
                "count" => m.count = !m.count,
                "tempo" => {
                    let step = if delta == 0 { 1 } else { delta };
                    m.tempo = i32::from(m.tempo).saturating_add(step).clamp(60, 190) as u16;
                }
                "section" => {
                    let step = if delta == 0 { 1 } else { delta };
                    m.section = (m.section as i64 + i64::from(step))
                        .rem_euclid(SECTIONS.len() as i64) as usize;
                }
                "undo" => {
                    if let Some(previous) = self.history.pop() {
                        *m = previous;
                    }
                }
                _ => return,
            }
        }
        if m.tempo != before.tempo {
            self.score = Score::default();
        }
        if *m != before && id != "undo" {
            if self.history.len() == 64 {
                self.history.remove(0);
            }
            self.history.push(before);
        }
    }

    pub fn active(&self, id: &str) -> bool {
        if let Some(i) = part(id) {
            return !self.mix.muted[i];
        }
        match id {
            "click" => self.mix.click,
            "count" => self.mix.count,
            "undo" => !self.history.is_empty(),
            _ => selection(id) == Some(self.mix.section),
        }
    }

    pub fn norm(&self, id: &str) -> f32 {
        match id {
            "tempo" => (self.mix.tempo - 60) as f32 / 130.,
            "section" => self.mix.section as f32 / BARS as f32,
            _ if !self.active(id) => 0.,
            _ => part(id).map_or(1., |i| self.mix.gains[i] as f32 / 100.),
        }
    }

    pub fn value(&self, id: &str) -> String {
        match id {
            "tempo" => self.mix.tempo.to_string(),
            "section" => SECTIONS[self.mix.section].into(),
            "key" => "Dm".into(),
            _ if !self.active(id) => "off".into(),
            _ => part(id).map_or_else(|| "on".into(), |i| format!("{}%", self.mix.gains[i])),
        }
    }

    fn frames(&self) -> usize {
        let bpm = self.mix.tempo as usize;
        (RATE * 240 * BARS + bpm / 2) / bpm
    }

    // Round the start and end independently, matching the eighth-note grid
    // even when one bar isn't an integral number of samples.
    fn span(&self) -> std::ops::Range<usize> {
        let n = self.frames();
        let edge = |i| (n * i + BARS / 2) / BARS;
        match self.mix.section {
            BARS => 0..n,
            i => edge(i)..edge(i + 1),
        }
    }

    pub fn status(&self, frame: usize) -> String {
        let span = self.span();
        let n = self.frames();
        let pos = span.start + frame % n % span.len();
        let beats = BARS * 4;
        let beat = ((pos + 1) * beats - 1 - beats / 2) / n;
        let bar = beat / 4;
        let mode = if self.mix.section == BARS {
            ""
        } else {
            "Loop "
        };
        format!(
            "{mode}{}  {:02}.{}  Dm  {} bpm",
            SECTIONS[bar],
            bar + 1,
            beat % 4 + 1,
            self.mix.tempo
        )
    }

    pub fn sounding(&self, _: usize) -> [u8; 4] {
        [48; 4]
    }
    pub fn note_name(&self, _: u8) -> String {
        String::new()
    }
    pub fn peak(&self, _: &str, frame: usize, output: &[f32]) -> f32 {
        output[frame % output.len()..]
            .iter()
            .take(480)
            .fold(0f32, |m, v| m.max(v.abs()))
    }
    pub fn samples(&self) -> Vec<f32> {
        let score = self.score.0.get_or_init(|| arrange(self.frames()));
        let [d, b, k, g] = PARTS.map(|name| self.norm(name));
        let click = self.norm("click");
        score[self.span()]
            .iter()
            .cycle()
            .take(score.len())
            .map(|&[drums, bass, keys, guitar, tick]| {
                (drums * d + bass * b + keys * k + guitar * g + tick * click).clamp(-0.96, 0.96)
            })
            .collect()
    }
}

fn arrange(n: usize) -> Stems {
    let mut score = vec![[0.; 5]; n];
    let mut noise = 147397549u32;
    let slots = BARS * 8;
    let edge = |i| (i * n + slots / 2) / slots;
    for slot in 0..slots {
        let section = slot / 8;
        let step = slot % 8;
        let chord = [[0, 3, 7, 10], [3, 7, 10, 14], [-4, 0, 3, 7], [-2, 2, 5, 9]][section];
        let hz = |i: i32| 440. * 2f32.powf((38 + i - 69) as f32 / 12.);
        let f = hz(chord[0] + if step == 7 { 12 } else { 0 });
        let triad = [hz(chord[1] + 12), hz(chord[2] + 12), hz(chord[3] + 12)];
        let lead = triad[[0, 1, 2, 1, 0, 2, 0, 1][(step + section) % 8]];
        let drums = match step {
            0 | 4 => 0.40,
            3 if section != 0 => 0.24,
            7 if section == 2 => 0.28,
            _ => 0.,
        };
        let hats = if step % 2 == 1 { 0.058 } else { 0.021 };
        let bass = match step {
            0 | 4 => 0.27,
            1 | 5 => 0.,
            3 => 0.16,
            6 => 0.21,
            _ => 0.10,
        };
        let keys = match step {
            0 | 3 | 6 => 0.086,
            2 | 5 if section == 1 => 0.065,
            _ => 0.,
        };
        let pitch = if step == 0 { 1770. } else { 1170. };
        let start = edge(slot);
        let end = edge(slot + 1);
        for (i, sample) in score[start..end].iter_mut().enumerate() {
            let t = i as f32 / RATE as f32;
            let gate = (t * 325.).min(1.) * ((end - start - i - 1) as f32 / 128.).min(1.);
            let sine = |hz: f32| (TAU * t * hz).sin();
            noise = noise.wrapping_mul(1664525).wrapping_add(1013904223);
            let rand = noise as f32 / u32::MAX as f32 * 2. - 1.;
            let kick = (TAU * (51. * t + 1.27 * (1. - (-38. * t).exp()))).sin() * (-21. * t).exp();
            let snare = if step == 2 || step == 6 {
                (rand + 0.5 * sine(190.)) * (-25. * t).exp() * 0.24
            } else {
                0.
            };
            sample[0] = gate * (kick * drums + snare + rand * hats * (-56. * t).exp());
            sample[1] = gate * bass * (sine(f) + 0.20 * sine(2. * f)) * (-4.4 * t).exp();
            if keys > 0. {
                sample[2] = gate
                    * keys
                    * (sine(triad[0]) + sine(triad[1]) + sine(triad[2]))
                    * (-5. * t).exp();
            }
            if step % 2 == 1 || step == 4 {
                sample[3] =
                    gate * 0.116 * (sine(2. * lead) + 0.31 * sine(4.005 * lead)) * (-10. * t).exp();
            }
            if step % 2 == 0 {
                sample[4] = gate * 0.36 * sine(pitch) * (-75. * t).exp();
            }
        }
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems_change_the_sound_and_undo_restores_the_mix() {
        let mut e = Engine::default();
        let full = e.samples();
        assert_eq!(full.len(), RATE * 8);
        assert!(e.active("0"));
        assert!(!e.active("keys"));
        assert_eq!(e.value("tempo"), "120");
        assert!(full.iter().all(|x| x.abs() <= 0.96));
        for name in PARTS {
            e.act(name, 0);
            let changed = e.samples();
            assert!(changed.iter().zip(&full).any(|(a, b)| (a - b).abs() > 0.01));
            e.act("undo", 0);
            assert_eq!(e.samples(), full);
        }
        e.act("keys", 28);
        assert!(e.active("keys"));
        assert_eq!(e.value("keys"), "28%");
        e.act("keys", 0);
        assert_eq!(e.norm("keys"), 0.);
        e.act("keys", 0);
        assert_eq!(e.norm("keys"), 0.28);
        e.act("keys", 100);
        assert_eq!(e.norm("keys"), 1.);
        e.act("keys", -100);
        assert!(!e.active("keys"));
        assert_eq!(e.samples(), full);
    }

    #[test]
    fn silent_stems_leave_click_independent_of_count_in() {
        let mut e = Engine::default();
        for part in ["drums", "bass", "guitar"] {
            e.act(part, 0);
        }
        e.act("count", 0);
        assert!(e.active("count"));
        assert!(e.samples().iter().all(|v| *v == 0.));
        e.act("click", 0);
        for beat in e.samples().chunks(RATE / 2) {
            assert!(beat[..1024].iter().any(|v| v.abs() > 0.10));
            assert!(beat[2400..].iter().all(|v| v.abs() < 0.001));
        }
    }

    #[test]
    fn loop_audio_and_cues_stay_in_sync_at_fractional_bar_boundaries() {
        let mut e = Engine::default();
        let original = e.samples();
        e.act("tempo", -7);
        assert_eq!(e.value("tempo"), "113");
        let full = e.samples();
        assert_ne!(original.len(), full.len());
        for i in 0..16 {
            let p = (i * full.len() + 8) / 16;
            let cue = format!("{}  {:02}.{}", SECTIONS[i / 4], i / 4 + 1, i % 4 + 1);
            assert!(e.status(p).starts_with(&cue));
            assert!(
                !e.status((p + full.len() - 1) % full.len())
                    .starts_with(&cue)
            );
        }
        for i in 0..BARS {
            let id = (i + 1).to_string();
            e.act(&id, 0);
            let a = (i * full.len() + 2) / BARS;
            let b = ((i + 1) * full.len() + 2) / BARS;
            let repeated = e.samples();
            assert_eq!(repeated.len(), full.len());
            assert_eq!(&repeated[..b - a], &full[a..b]);
            assert_eq!(&repeated[b - a..2 * (b - a)], &full[a..b]);
            assert_eq!(e.status(0), e.status(b - a));
            assert!(e.status(0).contains(&e.value("section")));
            e.act(&id, 0);
            assert!(e.active("0"));
        }
        e.act("section", -1);
        assert!(e.active("4"));
        e.act("0", 0);
        assert_eq!(e.samples(), full);
        e.act("tempo", 200);
        assert_eq!(e.norm("tempo"), 1.);
        e.act("tempo", -200);
        assert_eq!(e.norm("tempo"), 0.);
    }
}
