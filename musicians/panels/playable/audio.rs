//! Sample-clocked transport. Build loops outside the writer, then crossfade at
//! the same musical position. The writer owns stdin, the view owns the child.
use crate::{design::DEVICE, engine::BARS};
use std::{
    fs::File,
    io::{self, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub type Clip = Arc<Vec<f32>>;
const RATE: usize = 24000;
const BLOCK: usize = 240;

fn pcm(x: f32) -> [u8; 2] {
    ((x.clamp(-1., 1.) * 32767.) as i16).to_le_bytes()
}

pub fn export(data: &[f32]) -> io::Result<PathBuf> {
    let out = std::env::var_os(format!("{}_OUT", DEVICE.to_uppercase()))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let path = out.join(format!("{}-{now}.wav", env!("CARGO_PKG_NAME")));
    let mut wav = io::BufWriter::new(File::create_new(&path)?);
    let n = data.len() as u32 * 2;
    wav.write_all(b"RIFF")?;
    wav.write_all(&(36 + n).to_le_bytes())?;
    wav.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x01\0")?;
    wav.write_all(&(RATE as u32).to_le_bytes())?;
    wav.write_all(&(RATE as u32 * 2).to_le_bytes())?;
    wav.write_all(b"\x02\0\x10\0data")?;
    wav.write_all(&n.to_le_bytes())?;
    for &v in data {
        wav.write_all(&pcm(v))?;
    }
    wav.flush()?;
    Ok(path)
}

pub fn note(midi: u8) -> Clip {
    let hz = 440. * 2f32.powf((midi as f32 - 69.) / 12.);
    Arc::new(
        (0..RATE / 2)
            .map(|i| {
                let t = i as f32 / RATE as f32;
                (std::f32::consts::TAU * hz * t).sin()
                    * 0.22
                    * (1. - t * 2.).powi(3)
                    * (t * 250.).min(1.)
            })
            .collect(),
    )
}

enum Edit {
    Replace(Clip, bool),
    Audition(Clip),
}
pub struct Player {
    child: Child,
    writer: Option<JoinHandle<io::Result<()>>>,
    commands: mpsc::Sender<Edit>,
    cursor: Arc<AtomicUsize>,
    pub one_shot: bool,
}

impl Player {
    pub fn start(mut clip: Clip, count: bool, one_shot: bool) -> io::Result<Self> {
        let mut child = Command::new("aplay")
            .args([
                "-q",
                "-t",
                "raw",
                "-f",
                "S16_LE",
                "-r",
                "24000",
                "-c",
                "1",
                "--buffer-time=60000",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let mut sink = child.stdin.take().unwrap();
        let cursor = Arc::new(AtomicUsize::new(0));
        let pos = cursor.clone();
        let (commands, rx) = mpsc::channel();
        let writer = thread::spawn(move || {
            let mut i = 0;
            let mut intro = if count { clip.len() / BARS } else { 0 };
            let beat = (clip.len() / BARS / 4).max(1);
            let mut audition: Option<(Clip, usize)> = None;
            let mut next = Instant::now();
            loop {
                let mut fade = None;
                while let Ok(edit) = rx.try_recv() {
                    match edit {
                        Edit::Audition(n) => audition = Some((n, 0)),
                        Edit::Replace(new, rewind) => {
                            let at = if rewind {
                                0
                            } else {
                                (i as u64 * new.len() as u64 / clip.len() as u64) as usize
                            };
                            if fade.is_none() {
                                fade = Some((clip.clone(), i));
                            }
                            clip = new;
                            i = at;
                        }
                    }
                }
                let mut bytes = [0; BLOCK * 2];
                for j in 0..BLOCK {
                    let mut v = if intro > 0 {
                        let t = ((beat - intro % beat) % beat) as f32 / RATE as f32;
                        intro -= 1;
                        (t * 7800.).sin() * (-90. * t).exp() * 0.36
                    } else {
                        let mut v = clip[i];
                        if let Some((prev, start)) = &fade {
                            let a = j as f32 / BLOCK as f32;
                            v = v * a + prev[(start + j) % prev.len()] * (1. - a);
                        }
                        i += 1;
                        if i == clip.len() {
                            if one_shot {
                                bytes[j * 2..j * 2 + 2].copy_from_slice(&pcm(v));
                                return sink.write_all(&bytes[..j * 2 + 2]);
                            }
                            i = 0;
                        }
                        v
                    };
                    if let Some((n, k)) = &mut audition {
                        v += n[*k];
                        *k += 1;
                        if *k == n.len() {
                            audition = None;
                        }
                    }
                    bytes[j * 2..j * 2 + 2].copy_from_slice(&pcm(v));
                }
                sink.write_all(&bytes)?;
                pos.store(
                    if intro > 0 {
                        usize::MAX
                    } else {
                        ((i as u64 * 1_000_000) / clip.len() as u64) as usize
                    },
                    Ordering::Relaxed,
                );
                // Also pace non-blocking ALSA file and null sinks.
                next += Duration::from_millis(10);
                thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        });
        Ok(Self {
            child,
            writer: Some(writer),
            commands,
            cursor,
            one_shot,
        })
    }
    // Position is a fraction so a tempo edit can never index a shorter
    // replacement clip using the previous block's absolute sample index.
    pub fn position(&self, frames: usize) -> usize {
        match self.cursor.load(Ordering::Relaxed) {
            usize::MAX => usize::MAX,
            fraction => ((fraction as u64 * frames as u64 + 500_000) / 1_000_000) as usize % frames,
        }
    }
    pub fn replace(&self, c: Clip, reset: bool) {
        let _ = self.commands.send(Edit::Replace(c, reset));
    }
    pub fn audition(&self, c: Clip) {
        let _ = self.commands.send(Edit::Audition(c));
    }
    pub fn ended(&mut self) -> Option<bool> {
        self.child
            .try_wait()
            .ok()
            .flatten()
            .map(|status| status.success() && self.one_shot)
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(h) = self.writer.take() {
            let _ = h.join();
        }
    }
}
