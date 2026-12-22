//! Four-voice edition of musicians/voicing. One bar per chord, I–vi–ii–V.
//! The panel, transport and WAV export all use the same pitches and timing.
use std::f64::consts::TAU;

pub const BARS: usize = 4;
const RATE: usize = 24_000;
const DEGREES: [&str; BARS] = ["I", "vi", "ii", "V"];
const VOICES: [&str; 4] = ["voice1", "voice2", "voice3", "voice4"];
const MIDI: [&str; 4] = ["midi1", "midi2", "midi3", "midi4"];
const BUTTONS: [&str; BARS] = ["1", "2", "3", "4"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Study {
    tempo: i32,
    key: i32,
    first: usize,
    inversion: usize,
    spread: bool,
    arp: bool,
    // Semitone trims belong to the individual chord, independent of play order.
    trims: [[i32; 4]; BARS],
}

impl Default for Study {
    fn default() -> Self {
        Self {
            tempo: 120,
            key: 1,
            first: 0,
            inversion: 1,
            spread: true,
            arp: true,
            trims: [[0; 4]; BARS],
        }
    }
}

impl Study {
    fn name(self, note: i32) -> &'static str {
        let pc = (note % 12) as usize;
        if self.key == 6 && pc == 11 {
            "Cb"
        } else if matches!(self.key, 2 | 4 | 7 | 9 | 11) {
            [
                "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
            ][pc]
        } else {
            [
                "C", "Db", "D", "Eb", "E", "F", "Gb", "G", "Ab", "A", "Bb", "B",
            ][pc]
        }
    }

    fn root(self, chord: usize) -> i32 {
        (self.key + [0, 9, 2, 7][chord]) % 12
    }

    fn voicing(self, chord: usize) -> [i32; 4] {
        let steps = [[0, 4, 7, 11], [0, 3, 7, 10], [0, 3, 7, 10], [0, 4, 7, 10]][chord];
        let root = self.root(chord);
        let base = if root < 5 { 60 + root } else { 48 + root };
        let mut notes = std::array::from_fn(|v| {
            let i = v + self.inversion;
            base + steps[i % 4] + 12 * (i / 4) as i32
        });
        if self.spread {
            // Lift the inner part by an octave, keeping the bass intact.
            notes[1] += 12;
            notes.sort_unstable();
        }
        if notes[3] > 84 {
            notes = notes.map(|n| n - 12);
        }
        notes
    }

    fn notes(self, chord: usize) -> [i32; 4] {
        let base = self.voicing(chord);
        std::array::from_fn(|v| (base[v] + self.trims[chord][v]).clamp(48, 84))
    }

    fn symbol(self, chord: usize) -> String {
        let notes = self.notes(chord);
        let root = self.root(chord);
        let quality = ["maj7", "m7", "m7", "7"][chord];
        let mut name = format!("{}{quality}", self.name(root));
        // Mark an edited harmony while retaining its original button name.
        let tones = self.voicing(chord).map(|n| n % 12);
        if tones
            .iter()
            .any(|tone| !notes.iter().any(|n| n % 12 == *tone))
        {
            name.push('*');
        }
        let bass = *notes.iter().min().unwrap();
        if bass % 12 != root {
            name.push('/');
            name.push_str(self.name(bass));
        }
        name
    }

    fn frame(self, bar: usize) -> usize {
        // Round absolute positions so fractional bar lengths never accumulate drift.
        let bpm = self.tempo as usize;
        (bar * RATE * 240 + bpm / 2) / bpm
    }
}

#[derive(Clone, Debug, Default)]
pub struct Engine {
    study: Study,
    undo: Vec<Study>,
}

impl Engine {
    pub fn act(&mut self, id: &str, delta: i32) {
        let s = &mut self.study;
        let old = *s;
        let step = if delta == 0 { 1 } else { delta };
        let cycle = |v: usize| (v as i32 + step % 4).rem_euclid(4) as usize;
        match id {
            "undo" => {
                if let Some(prev) = self.undo.pop() {
                    *s = prev;
                }
                return;
            }
            "root" => s.inversion = 0,
            "invert" => s.inversion = cycle(s.inversion),
            "spread" => s.spread = !s.spread,
            "arp" => s.arp = !s.arp,
            "chord" => s.first = cycle(s.first),
            "tempo" => s.tempo = s.tempo.saturating_add(step).clamp(40, 240),
            "key" => s.key = (s.key + step % 12).rem_euclid(12),
            _ => {
                if let Some(i) = BUTTONS.iter().position(|&key| key == id) {
                    s.first = i;
                } else if let Some(v) = VOICES.iter().position(|&key| key == id) {
                    let note = s.notes(s.first)[v];
                    let target = note.saturating_add(step).clamp(48, 84);
                    s.trims[s.first][v] = target - s.voicing(s.first)[v];
                }
            }
        }
        if old != *s {
            if self.undo.len() == 64 {
                self.undo.remove(0);
            }
            self.undo.push(old);
        }
    }

    pub fn active(&self, id: &str) -> bool {
        let s = self.study;
        match id {
            "undo" => !self.undo.is_empty(),
            "root" => s.inversion == 0,
            "spread" => s.spread,
            "arp" => s.arp,
            _ => id == BUTTONS[s.first],
        }
    }

    pub fn norm(&self, id: &str) -> f32 {
        let s = self.study;
        match id {
            "tempo" => (s.tempo - 40) as f32 / 200.,
            "key" => s.key as f32 / 11.,
            "chord" => s.first as f32 / 3.,
            "invert" => s.inversion as f32 / 3.,
            _ => match VOICES.iter().position(|&key| key == id) {
                Some(v) => (s.notes(s.first)[v] - 48) as f32 / 36.,
                None => self.active(id) as u8 as f32,
            },
        }
    }

    pub fn value(&self, id: &str) -> String {
        let s = self.study;
        match id {
            "chord" => s.symbol(s.first),
            "key" => s.name(s.key).into(),
            "tempo" => s.tempo.to_string(),
            "invert" => s.inversion.to_string(),
            "arp" | "spread" => if self.active(id) { "on" } else { "off" }.into(),
            _ => {
                if let Some(v) = VOICES.iter().position(|&key| key == id) {
                    let note = s.notes(s.first)[v];
                    let name = s.name(note);
                    format!("{name}{}", note / 12 - 1 + i32::from(name == "Cb"))
                } else if let Some(v) = MIDI.iter().position(|&key| key == id) {
                    s.notes(s.first)[v].to_string()
                } else if let Some(i) = BUTTONS.iter().position(|&key| key == id) {
                    s.symbol(i)
                } else {
                    String::new()
                }
            }
        }
    }

    pub fn status(&self, frame: usize) -> String {
        let s = self.study;
        let cursor = frame % s.frame(BARS);
        let bar = (1..BARS).take_while(|&i| cursor >= s.frame(i)).count();
        let chord = (s.first + bar) % BARS;
        let beat = (cursor - s.frame(bar)) * 4 / (s.frame(bar + 1) - s.frame(bar));
        format!(
            "{}.{}  {}  {}  {} BPM",
            bar + 1,
            beat + 1,
            DEGREES[chord],
            s.symbol(chord),
            s.tempo
        )
    }

    pub fn sounding(&self, frame: usize) -> [u8; 4] {
        let s = self.study;
        let cursor = frame % s.frame(BARS);
        let bar = (1..BARS).take_while(|&i| cursor >= s.frame(i)).count();
        s.notes((s.first + bar) % BARS).map(|n| n as u8)
    }
    pub fn note_name(&self, midi: u8) -> String {
        let name = self.study.name(midi as i32);
        format!("{name}{}", midi / 12 - 1 + u8::from(name == "Cb"))
    }
    pub fn peak(&self, _: &str, frame: usize, output: &[f32]) -> f32 {
        output[frame % output.len()..]
            .iter()
            .take(480)
            .fold(0f32, |m, v| m.max(v.abs()))
    }
    pub fn samples(&self) -> Vec<f32> {
        let s = self.study;
        let mut pcm = vec![0.; s.frame(BARS)];
        for bar in 0..BARS {
            let notes = s.notes((s.first + bar) % BARS);
            let audio = &mut pcm[s.frame(bar)..s.frame(bar + 1)];
            let len = audio.len();
            let step = if s.arp { len / 8 } else { 216 }; // 9 ms strum
            for (v, note) in notes.into_iter().enumerate() {
                strike(&mut audio[v * step..], note, 1.);
            }
            // The high voice and inner voice answer the initial chord.
            strike(&mut audio[len * 6 / 8..], notes[3], 0.51);
            strike(&mut audio[len * 7 / 8..], notes[1], 0.51);
            for (i, x) in audio.iter_mut().rev().enumerate() {
                let release = (i as f32 * 24. / RATE as f32).min(1.);
                *x = (*x * 0.185 * release).clamp(-1., 1.);
            }
        }
        pcm
    }
}

// Evaluate sin(n * angle) by recurrence. Initializing once per partial
// keeps the full-loop rerender inexpensive during continuous knob moves.
fn partial(angle: f64) -> impl FnMut() -> f64 {
    let twice_cos = 2. * angle.cos();
    let mut previous = -angle.sin();
    let mut current = 0.;
    move || {
        (previous, current) = (current, twice_cos * current - previous);
        previous
    }
}

// The same slightly inharmonic bell partials and envelopes as the original study.
fn strike(output: &mut [f32], midi: i32, gain: f32) {
    let hz = 440. * 2f64.powf((midi as f64 - 69.) / 12.);
    let step = TAU * hz / RATE as f64;
    let mut fundamental = partial(step);
    let mut second = partial(step * 2.005);
    let mut third = partial(step * 3.01);
    let mut hammer = partial(step * 4.08);
    let [attack, sustain, transient] = [390., 2.15, 9.].map(|r| (-r / RATE as f64).exp());
    let (mut rise, mut body, mut strike) = (1., 1., 1.);
    for sample in output {
        let tone = fundamental() + 0.13 * second() + 0.052 * third() + 0.19 * hammer() * strike;
        *sample += gain * ((1. - rise) * body * tone) as f32;
        // The attack has settled far below the noise floor by 100 ms.
        if rise > 1e-17 {
            rise *= attack;
        }
        body *= sustain;
        strike *= transient;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_panel_and_chord_order_match_the_music() {
        let mut e = Engine::default();
        assert_eq!(VOICES.map(|key| e.value(key)), ["F4", "C5", "Db5", "Ab5"]);
        assert_eq!(
            BUTTONS.map(|key| e.value(key)),
            ["Dbmaj7/F", "Bbm7/Db", "Ebm7/Gb", "Ab7/C"]
        );
        assert!(e.status(48_000).contains("Bbm7/Db"));
        assert_eq!(e.status(0), e.status(192_000));
        e.act("4", 0);
        assert_eq!(e.value("chord"), "Ab7/C");
        assert!(e.active("4"));
        assert!(e.status(48_000).contains("Dbmaj7/F"));
    }

    #[test]
    fn piano_bounds_and_labels_follow_inversions() {
        let mut e = Engine::default();
        for _ in 0..12 {
            for _ in 0..4 {
                for _ in 0..2 {
                    for chord in 0..BARS {
                        let notes = e.study.notes(chord);
                        assert!(notes[0] >= 48 && notes[3] <= 84);
                        assert!(notes.windows(2).all(|n| n[0] < n[1]));
                    }
                    e.act("spread", 0);
                }
                e.act("invert", -1);
            }
            e.act("key", -1);
        }
        e.act("root", 0);
        assert_eq!(e.value("chord"), "Dbmaj7");
        e.act("voice1", -1);
        assert_eq!(e.value("voice1"), "C4");
        assert_eq!(e.value("chord"), "Dbmaj7*/C");
        e.act("undo", 0);
        assert_eq!(e.value("chord"), "Dbmaj7");
    }

    #[test]
    fn edits_change_the_render_and_undo_restores_the_loop() {
        let mut e = Engine::default();
        let initial = e.samples();
        assert_eq!(initial.len(), 192_000);
        assert!(initial.iter().all(|x| x.is_finite() && x.abs() <= 1.));
        assert!(initial.iter().any(|x| x.abs() > 0.15));
        assert_eq!(initial[0], 0.);
        assert_eq!(initial.last(), Some(&0.));
        for id in ["arp", "spread", "chord", "invert", "key", "voice2", "tempo"] {
            e.act(id, 1);
            let changed = e.samples();
            assert!(changed != initial, "{id}");
            if id == "tempo" {
                assert_eq!(
                    changed.len(),
                    (240.0f64 * 4. * 24_000. / 121.).round() as usize
                );
            }
            e.act("undo", 0);
            assert_eq!(e.study, Study::default());
        }
        assert_eq!(initial, e.samples());
    }
}
