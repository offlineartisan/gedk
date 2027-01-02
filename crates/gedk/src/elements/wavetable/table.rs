//! Wavetable data: loading, frame lookup and the reduced copy that the view draws.

use std::f32::consts::{PI, TAU};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use super::decode::decode;
use super::folder;
use super::view::Landscape;

/// Points drawn along one cycle. The last repeats the first, because a cycle closes.
pub(super) const POINTS: usize = 129;
/// Frames drawn at most. More lines than this merge at any size a panel gives them.
const ROWS: usize = 33;
const MAX_SAMPLES: usize = 1 << 24;

pub(super) type Cycle = [f32; POINTS];

/// Single-cycle frames of equal length. Clones share the samples.
#[derive(Clone)]
pub struct Wavetable {
    inner: Arc<Inner>,
    name: Arc<str>,
    group: Arc<str>,
    /// Of a table made from named cycles, one per frame.
    frame_names: Arc<[Arc<str>]>,
}

struct Inner {
    samples: Vec<f32>,
    frame_len: usize,
    /// Brings the loudest sample of the table to 1.
    gain: f32,
    rows: OnceLock<Vec<Cycle>>,
}

impl Wavetable {
    /// Splits `samples` into frames of `frame_len`. A last partial frame is dropped.
    pub fn new(
        name: impl Into<Arc<str>>,
        mut samples: Vec<f32>,
        frame_len: usize,
    ) -> Result<Self, String> {
        if frame_len < 2 || samples.len() < frame_len {
            return Err("A wavetable needs one whole frame of at least two samples.".into());
        }
        if samples.len() > MAX_SAMPLES {
            return Err("This wavetable is too long.".into());
        }
        samples.truncate(samples.len() / frame_len * frame_len);
        let mut peak = 0.0_f32;
        for x in &mut samples {
            if !x.is_finite() {
                *x = 0.0;
            }
            peak = peak.max(x.abs());
        }
        Ok(Self {
            inner: Arc::new(Inner {
                samples,
                frame_len,
                gain: if peak > 1e-6 { 1.0 / peak } else { 1.0 },
                rows: OnceLock::new(),
            }),
            name: name.into(),
            group: "".into(),
            frame_names: Arc::new([]),
        })
    }

    /// Evaluates `f(phase, position)`, both 0 to 1, into `frames` frames of 2048 samples.
    pub fn generate(name: impl Into<Arc<str>>, frames: usize, f: impl Fn(f32, f32) -> f32) -> Self {
        const LEN: usize = 2048;
        let frames = frames.clamp(1, 256);
        let samples = (0..frames * LEN)
            .map(|i| {
                let position = (i / LEN) as f32 / (frames - 1).max(1) as f32;
                f((i % LEN) as f32 / LEN as f32, position)
            })
            .collect();
        Self::new(name, samples, LEN).expect("whole frames")
    }

    /// Reads a `.wav` or `.aiff` with frames laid end to end, or a Surge `.wt`. A `.wav` states
    /// its frame length in a `clm `, `uhWT`, `srge` or `smpl` chunk. Without one, 2048 is
    /// assumed. Of a stereo file, the first channel is read.
    pub fn decode(name: impl Into<Arc<str>>, bytes: &[u8]) -> Result<Self, String> {
        let audio = decode(bytes)?;
        let samples = if audio.channels == 1 {
            audio.samples
        } else {
            audio.samples.into_iter().step_by(audio.channels).collect()
        };
        let frame_len = audio.frame.unwrap_or_else(|| samples.len().clamp(2, 2048));
        Self::new(name, samples, frame_len)
    }

    /// Lines single cycles up as the frames of one table, which keep their names. Cycles that
    /// are not as long as the first are stretched. `None` without cycles.
    pub fn from_cycles(name: impl Into<Arc<str>>, cycles: &[Self]) -> Option<Self> {
        let len = cycles.first()?.frame_len();
        let mut samples = Vec::with_capacity(len * cycles.len());
        for cycle in cycles {
            let wave = cycle.frame(0);
            // Recorded at different levels. One quiet cycle would be a flat line among others.
            let gain = cycle.inner.gain;
            samples.extend((0..len).map(|i| {
                let at = i as f32 * wave.len() as f32 / len as f32;
                let (a, t) = (at as usize, at.fract());
                (wave[a] + (wave[(a + 1) % wave.len()] - wave[a]) * t) * gain
            }));
        }
        let mut table = Self::new(name, samples, len).ok()?;
        table.frame_names = cycles.iter().map(|cycle| Arc::clone(&cycle.name)).collect();
        Some(table)
    }

    /// Every table in `folder` and the folders in it. A folder is a group, and the single
    /// cycles directly in a folder together are one table with the name of that folder.
    /// Files that cannot be read are left out.
    pub fn load_folder(folder: &Path) -> Vec<Self> {
        let files: Vec<_> = folder::files(folder, &["wav", "aif", "aiff", "wt"]).collect();
        let mut out = Vec::new();
        for files in files.chunk_by(|a, b| a.path.parent() == b.path.parent()) {
            let tables = files
                .iter()
                .filter_map(|file| Self::decode(file.name.as_str(), &file.read()?).ok());
            let (cycles, tables): (Vec<_>, Vec<_>) = tables.partition(|t| t.frames() == 1);
            let inside = files[0].path.parent().filter(|parent| *parent != folder);
            let above = inside
                .and_then(Path::parent)
                .filter(|above| *above != folder);
            let name = |path: &Path| -> Arc<str> {
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into()
            };
            let title = name(inside.unwrap_or(folder));
            if cycles.len() > 1 {
                let table = Self::from_cycles(title, &cycles).expect("cycles");
                out.push(table.group(above.map_or_else(|| "".into(), name)));
            } else {
                out.extend(cycles.into_iter().map(|t| t.group(files[0].group.as_str())));
            }
            out.extend(tables.into_iter().map(|t| t.group(files[0].group.as_str())));
        }
        out
    }

    /// What `scripts/install-sound-packs` put in this user's data folder, after the factory set.
    /// It reads files, so call it once and not while drawing.
    pub fn installed() -> Vec<Self> {
        let mut all = Self::factory();
        if let Some(folder) = folder::installed("wavetables") {
            all.extend(Self::load_folder(&folder));
        }
        all
    }

    /// The heading this table is listed under. Keep tables of one group next to each other.
    pub fn group(mut self, group: impl Into<Arc<str>>) -> Self {
        self.group = group.into();
        self
    }

    /// A small set to start from, computed here. The first table goes from sine to square.
    pub fn factory() -> Vec<Self> {
        // Band-limited enough for a display and an oscillator without mip levels.
        let harmonics = |phase: f32, level: &dyn Fn(f32) -> f32| {
            (1..=48)
                .map(|k| level(k as f32) * (TAU * k as f32 * phase).sin())
                .sum::<f32>()
        };
        let sine = |phase: f32| (TAU * phase).sin();
        let shapes = move |phase: f32, position: f32| {
            let odd = |k: f32| k as u32 % 2 == 1;
            let shape = |n: usize| match n {
                0 => sine(phase),
                1 => {
                    let sign = |k: f32| {
                        if (k as u32 / 2).is_multiple_of(2) {
                            1.0
                        } else {
                            -1.0
                        }
                    };
                    let level = |k: f32| {
                        if odd(k) {
                            0.81 * sign(k) / (k * k)
                        } else {
                            0.0
                        }
                    };
                    harmonics(phase, &level)
                }
                2 => harmonics(phase, &|k| 0.6 / k),
                _ => harmonics(phase, &|k| if odd(k) { 1.1 / k } else { 0.0 }),
            };
            let at = position * 3.0;
            let (n, t) = (at as usize, at.fract());
            shape(n) * (1.0 - t) + if t > 0.0 { shape(n + 1) * t } else { 0.0 }
        };
        let pulse = move |phase: f32, position: f32| {
            let width = 0.5 - 0.45 * position;
            harmonics(phase, &|k| (PI * k * width).sin() * 1.2 / k)
        };
        let sweep = move |phase: f32, position: f32| {
            let top = 1.0 + position * 40.0;
            harmonics(phase, &|k| (top + 1.0 - k).clamp(0.0, 1.0) * 0.6 / k)
        };
        let comb = move |phase: f32, position: f32| {
            harmonics(phase, &|k| {
                let notch = (PI * k * (0.04 + 0.3 * position)).cos();
                0.7 * notch.abs() / k
            })
        };
        let vowel = move |phase: f32, position: f32| {
            // Two resonances on a 110 Hz voice, moving from "oo" to "ee".
            let (low, high) = (3.0 - 0.6 * position, 7.0 + 14.0 * position);
            let hump = |k: f32, at: f32, width: f32| (-((k - at) / width).powi(2)).exp();
            harmonics(phase, &|k| {
                0.12 / k + 0.5 * hump(k, low, 1.4) + 0.3 * hump(k, high, 2.0)
            })
        };
        let modulated = |phase: f32, position: f32| {
            (TAU * phase + 7.0 * position * (TAU * 2.0 * phase).sin()).sin()
        };
        let sync = |phase: f32, position: f32| {
            let slave = phase * (1.0 + 6.0 * position);
            (TAU * slave).sin() * (1.0 - phase.powi(4))
        };
        let fold =
            move |phase: f32, position: f32| (sine(phase) * PI * (0.5 + 3.0 * position)).sin();

        let table = |name: &str, group: &str, f: &dyn Fn(f32, f32) -> f32| {
            Self::generate(name, 64, f).group(group)
        };
        vec![
            table("Basic Shapes", "Analog", &shapes),
            table("Pulse Width", "Analog", &pulse),
            table("Hard Sync", "Analog", &sync),
            table("Harmonic Sweep", "Spectral", &sweep),
            table("Comb", "Spectral", &comb),
            table("Vowel", "Spectral", &vowel),
            table("Two Operator", "Digital", &modulated),
            table("Sine Fold", "Digital", &fold),
        ]
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn group_name(&self) -> &str {
        &self.group
    }

    pub fn frame_len(&self) -> usize {
        self.inner.frame_len
    }

    pub fn frames(&self) -> usize {
        self.inner.samples.len() / self.inner.frame_len
    }

    /// The samples of one frame, as an oscillator reads them.
    pub fn frame(&self, index: usize) -> &[f32] {
        let from = index.min(self.frames() - 1) * self.inner.frame_len;
        &self.inner.samples[from..from + self.inner.frame_len]
    }

    /// The name of one frame, if the table was made from named cycles.
    pub fn frame_name(&self, index: usize) -> Option<&str> {
        self.frame_names.get(index).map(|name| &**name)
    }

    fn nearest(&self, position: f32) -> usize {
        (position * (self.frames() - 1) as f32).round() as usize
    }
}

impl Landscape for Wavetable {
    const EMPTY: &'static str = "No wavetables";
    const CONTROL: &'static str = "frame";
    const HOME: f32 = 0.0;
    const GROUND: f32 = 0.0;
    const ENDS: bool = false;

    fn name(&self) -> &str {
        &self.name
    }

    fn group_name(&self) -> &str {
        &self.group
    }

    fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// The cycle at `position`, 0 to 1, between its two nearest frames.
    fn cycle(&self, position: f32) -> Cycle {
        let at = position.clamp(0.0, 1.0) * (self.frames() - 1) as f32;
        let (from, t) = (at as usize, at.fract());
        let a = reduce(self.frame(from), self.inner.gain);
        if t < 1e-4 {
            return a;
        }
        lerp(&a, &reduce(self.frame(from + 1), self.inner.gain), t)
    }

    /// Evenly spaced cycles from first to last. Every frame of a short table is one of them.
    fn rows(&self) -> &[Cycle] {
        self.inner.rows.get_or_init(|| {
            let gaps = self.frames() - 1;
            let gaps = match gaps {
                0 => 0,
                1..ROWS => gaps * ((ROWS - 1) / gaps).max(1),
                _ => ROWS - 1,
            };
            (0..=gaps)
                .map(|i| self.cycle(i as f32 / gaps.max(1) as f32))
                .collect()
        })
    }

    fn steps(&self) -> usize {
        self.frames() - 1
    }

    fn sweep(&self) -> Duration {
        Duration::from_secs(8)
    }

    fn thumbnail(&self) -> Cycle {
        self.cycle(0.5)
    }

    fn detail(&self) -> Option<String> {
        None
    }

    fn readout(&self, position: f32) -> String {
        let frame = self.nearest(position);
        let count = format!("{}/{}", frame + 1, self.frames());
        match self.frame_name(frame) {
            Some(name) => format!("{count}  {name}"),
            None => count,
        }
    }

    fn numeric(&self, position: f32) -> [f64; 4] {
        [
            (self.nearest(position) + 1) as f64,
            1.0,
            self.frames() as f64,
            1.0,
        ]
    }
}

pub(super) fn lerp(a: &Cycle, b: &Cycle, t: f32) -> Cycle {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

/// One point per column. A column holding a spike shows it, as averaging would hide it.
fn reduce(frame: &[f32], gain: f32) -> Cycle {
    let n = frame.len();
    let step = n as f32 / (POINTS - 1) as f32;
    let mut out = [0.0; POINTS];
    for (i, y) in out[..POINTS - 1].iter_mut().enumerate() {
        let at = i as f32 * step;
        *y = if step <= 1.0 {
            let (a, t) = (at as usize % n, at.fract());
            frame[a] + (frame[(a + 1) % n] - frame[a]) * t
        } else {
            let here = frame[at as usize % n];
            let column = &frame[at as usize..((at + step) as usize).min(n)];
            let far = column.iter().copied().fold(here, |m, x| {
                if (x - here).abs() > (m - here).abs() {
                    x
                } else {
                    m
                }
            });
            // A slope also differs across its column. Only a jump away from both sides is a spike.
            let next = frame[((at + step) as usize) % n];
            let (low, high) = (here.min(next), here.max(next));
            let margin = 0.1 / gain;
            if far < low - margin || far > high + margin {
                far
            } else {
                here
            }
        } * gain;
    }
    out[POINTS - 1] = out[0];
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend((body.len() as u32).to_le_bytes());
        out.extend(body);
        out.resize(out.len() + (body.len() & 1), 0);
        out
    }

    fn wav(tag: u16, bits: u16, extra: &[u8], data: &[u8]) -> Vec<u8> {
        let mut format = vec![];
        for x in [tag, 1, 0xbb80, 0, 0, 0, bits / 8, bits] {
            format.extend(x.to_le_bytes());
        }
        let mut out = b"RIFF\0\0\0\0WAVE".to_vec();
        out.extend(chunk(b"fmt ", &format));
        out.extend(extra);
        out.extend(chunk(b"data", data));
        out
    }

    #[test]
    fn every_stated_frame_length_is_honoured() {
        let data: Vec<u8> = (0..1024_i16).flat_map(|x| (x * 20).to_le_bytes()).collect();
        let mut sampler = vec![0_u8; 60];
        sampler[28] = 1;
        sampler[48..52].copy_from_slice(&127_u32.to_le_bytes());
        let srge = [1_u32, 64].map(u32::to_le_bytes).concat();
        for (extra, len) in [
            (chunk(b"clm ", b"<!>256 10000000 table"), 256),
            (chunk(b"srge", &srge), 64),
            (chunk(b"smpl", &sampler), 128),
            (vec![], 1024),
            // A stated length longer than the file cannot be right.
            (chunk(b"clm ", b"<!>9999"), 1024),
        ] {
            let table = Wavetable::decode("t", &wav(1, 16, &extra, &data)).unwrap();
            assert_eq!((table.frame_len(), table.frames()), (len, 1024 / len));
        }
    }

    #[test]
    fn every_sample_format_reads_the_same_wave() {
        let wave = [0.0_f32, 0.5, -0.5, 0.25];
        let int = |x: f32, bytes: usize| {
            let x = (f64::from(x) * 2_147_483_648.0) as i32;
            x.to_le_bytes()[4 - bytes..].to_vec()
        };
        let files = [
            wav(1, 16, &[], &wave.map(|x| int(x, 2)).concat()),
            wav(1, 24, &[], &wave.map(|x| int(x, 3)).concat()),
            wav(1, 32, &[], &wave.map(|x| int(x, 4)).concat()),
            wav(3, 32, &[], &wave.map(f32::to_le_bytes).concat()),
            [
                &b"vawt\x02\0\0\0\x02\0\0\0"[..],
                &wave.map(f32::to_le_bytes).concat(),
            ]
            .concat(),
            [
                &b"vawt\x02\0\0\0\x02\0\x04\0"[..],
                &wave.map(|x| int(x, 2)).concat(),
            ]
            .concat(),
        ];
        for file in &files {
            let table = Wavetable::decode("t", file).unwrap();
            assert_eq!(table.inner.samples, wave);
        }
        // Nothing may panic, however a file is damaged.
        for file in &files {
            for cut in 0..file.len() {
                let _ = Wavetable::decode("t", &file[..cut]);
                let mut bad = file.clone();
                bad[cut] ^= 0xff;
                let _ = Wavetable::decode("t", &bad);
            }
        }
    }

    #[test]
    fn real_frames_are_drawn_and_spikes_survive() {
        // Three frames, so the middle one must be the middle row.
        let samples = [vec![0.0; 512], vec![1.0; 512], vec![-1.0; 512]].concat();
        let table = Wavetable::new("t", samples, 512).unwrap();
        let rows = table.rows();
        assert_eq!(rows.len(), 33);
        assert_eq!((rows[16][7], rows[32][7], rows[8][7]), (1.0, -1.0, 0.5));

        let mut spike = vec![0.0; 2048];
        spike[1003] = -0.5;
        let table = Wavetable::new("t", spike, 2048).unwrap();
        assert_eq!(table.rows().len(), 1);
        assert_eq!(table.rows()[0].iter().copied().fold(0.0, f32::min), -1.0);
    }

    #[test]
    fn a_folder_of_cycles_is_one_table_and_other_files_are_their_own() {
        let top = std::env::temp_dir().join(format!("gedk-wavetables-{}", std::process::id()));
        let folder = top.join("Strings/Cello");
        std::fs::create_dir_all(&folder).unwrap();
        let file = |samples: usize| {
            let data: Vec<u8> = (0..samples)
                .flat_map(|i| (((i % 600) as i16) * 20).to_le_bytes())
                .collect();
            wav(1, 16, &[], &data)
        };
        for (path, samples) in [
            ("Strings/Cello/b.wav", 600),
            ("Strings/Cello/a.wav", 300),
            ("Strings/Long.wav", 8192),
            ("Alone.WAV", 600),
        ] {
            std::fs::write(top.join(path), file(samples)).unwrap();
        }
        std::fs::write(top.join("Strings/broken.wav"), b"RIFF").unwrap();
        std::fs::write(top.join("notes.txt"), b"hello").unwrap();
        let all = Wavetable::load_folder(&top);
        std::fs::remove_dir_all(&top).unwrap();
        let found: Vec<_> = all
            .iter()
            .map(|t| (t.group_name(), t.name(), t.frames(), t.frame_len()))
            .collect();
        assert_eq!(
            found,
            [
                ("", "Alone", 1, 600),
                ("Strings", "Long", 4, 2048),
                ("Strings", "Cello", 2, 300),
            ]
        );
        assert_eq!(all[2].frame_name(1), Some("b"));
        assert_eq!(all[2].readout(0.0), "1/2  a");
        assert!(Wavetable::load_folder(&top).is_empty());
    }

    #[test]
    fn factory_tables_are_named_grouped_and_move() {
        let all = Wavetable::factory();
        for table in &all {
            assert!(!table.name().is_empty() && !table.group_name().is_empty());
            let (first, last) = (table.cycle(0.0), table.cycle(1.0));
            let moved = first.iter().zip(&last).any(|(a, b)| (a - b).abs() > 0.2);
            assert!(moved, "{} does not change", table.name());
        }
    }

    #[test]
    fn damaged_samples_do_not_reach_the_display() {
        let table = Wavetable::new("t", vec![f32::NAN, f32::INFINITY, 0.5, 0.0], 2).unwrap();
        assert!(table.rows().iter().flatten().all(|x| x.abs() <= 1.0));
        assert!(Wavetable::new("t", vec![0.0; 3], 4).is_err());
    }
    #[test]
    fn decode_mono_and_stereo_extract_first_channel_exact() {
        let mono_data: Vec<u8> = [0_i16, 16_384, -16_384, -32_768]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        let mono = Wavetable::decode("mono", &wav(1, 16, &[], &mono_data)).unwrap();
        assert_eq!(mono.frame(0), &[0.0, 0.5, -0.5, -1.0]);

        let stereo_data: Vec<u8> = [0_i16, 999, 16_384, -999, -16_384, 555, -32_768, -555]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        let mut fmt = Vec::new();
        for x in [1_u16, 2, 0xbb80, 0, 0, 0, 4, 16] {
            fmt.extend(x.to_le_bytes());
        }
        let mut stereo_wav = b"RIFF\0\0\0\0WAVE".to_vec();
        stereo_wav.extend(chunk(b"fmt ", &fmt));
        stereo_wav.extend(chunk(b"data", &stereo_data));
        let stereo = Wavetable::decode("stereo", &stereo_wav).unwrap();
        assert_eq!(stereo.frame(0), &[0.0, 0.5, -0.5, -1.0]);
    }
}
