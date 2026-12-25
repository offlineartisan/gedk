//! cargo run --release --offline -p gedk-workbench --example wavetable_lab [-- target/wavetable]
//! The wavetable and impulse response pickers. Without a folder it opens a window with both and
//! the arrows to go through the design systems. With one it writes PNGs of every design system.
//! Further arguments are sound files to load. Run `scripts/install-sound-packs` first to have
//! more than the computed sounds.

use gedk::platform::{Modifiers, PlatformEvent, WindowId};
use gedk::prelude::*;
use gedk::software::SoftwareRunner;
use gedk_workbench::workbench::png::encode_rgba;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

const SHEET: (u32, u32) = (1680, 1180);
const DESIGNS: [&str; 30] = WavetableStyle::DESIGNS;

#[derive(Clone)]
struct Sounds {
    tables: Rc<[Wavetable]>,
    spaces: Rc<[ImpulseResponse]>,
}

#[derive(Clone, Copy)]
struct Voice {
    design: usize,
    /// Shows an impulse response instead of a wavetable.
    space: bool,
    sound: usize,
    at: f32,
}

struct Lab {
    sounds: Sounds,
    voices: Vec<Voice>,
    columns: usize,
    cell: (f32, f32),
    /// Shows the arrows that change the design system.
    window: bool,
}

fn title(design: usize) -> &'static str {
    DESIGNS[design].trim_end_matches("-v1")
}

impl Lab {
    fn picker(&self, i: usize, cx: &mut Context<Self>) -> gedk::AnyElement {
        let voice = self.voices[i];
        let look = WavetableStyle::for_design(DESIGNS[voice.design]).expect("known design");
        let select = cx.value_listener(move |lab: &mut Self, sound, _, cx| {
            lab.voices[i].sound = sound;
            cx.notify();
        });
        let set = cx.value_listener(move |lab: &mut Self, at, _, cx| {
            lab.voices[i].at = at;
            cx.notify();
        });
        let (w, h) = (px(self.cell.0), px(self.cell.1));
        let label = title(voice.design);
        if voice.space {
            impulse_response(("view", i), &self.sounds.spaces, voice.sound)
                .label(label)
                .length(voice.at)
                .look(look)
                .on_select(select)
                .on_length(set)
                .w(w)
                .h(h)
                .into_any_element()
        } else {
            wavetable(("view", i), &self.sounds.tables, voice.sound)
                .label(label)
                .position(voice.at)
                .look(look)
                .on_select(select)
                .on_position(set)
                .w(w)
                .h(h)
                .into_any_element()
        }
    }
}

impl Render for Lab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut page = div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(16.))
            .font_family("Inter")
            .bg(rgb(0x55585c))
            .text_color(white());
        if self.window {
            let step = |id, label, by: usize| {
                button(id, label).secondary().on_click(cx.listener(
                    move |lab: &mut Self, _, _, cx| {
                        for voice in &mut lab.voices {
                            voice.design = (voice.design + by) % DESIGNS.len();
                        }
                        cx.notify();
                    },
                ))
            };
            page = page.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(step("back", "Previous design", DESIGNS.len() - 1))
                    .child(step("next", "Next design", 1))
                    .child(title(self.voices[0].design)),
            );
        }
        for row in (0..self.voices.len()).step_by(self.columns) {
            let mut line = div().flex().gap(px(12.));
            for i in row..(row + self.columns).min(self.voices.len()) {
                let mut cell = div().flex().flex_col().gap(px(4.)).text_size(px(10.));
                if !self.window {
                    cell = cell.child(title(self.voices[i].design));
                }
                line = line.child(cell.child(self.picker(i, cx)));
            }
            page = page.child(line);
        }
        page
    }
}

type Runner = SoftwareRunner<Lab>;

fn runner(size: (u32, u32), scale: f32, lab: Lab) -> Runner {
    let mut runner = SoftwareRunner::new(size, scale, |app| app.new_entity(|_| lab)).unwrap();
    runner.load_bundled_fonts().unwrap();
    runner.frame([0.; 4]).unwrap();
    runner
}

fn advance(runner: &mut Runner, time: Duration) {
    runner.window.advance_animation_clock(time);
    runner.window.mark_dirty();
    runner.frame([0.; 4]).unwrap();
}

fn write(runner: &Runner, path: &Path) {
    let mut rgba = runner.pixels().to_vec();
    rgba.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
    let (w, h) = runner.size();
    std::fs::write(path, encode_rgba(w, h, &rgba)).unwrap();
    println!("{}", path.display());
}

fn open_list(runner: &mut Runner, name: &str) {
    let specs = runner.window.accessibility_specs();
    let node = specs
        .iter()
        .find(|s| s.role == AccessibilityRole::ComboBox && s.name.as_deref() == Some(name))
        .expect("the picker");
    let b = node.bounds;
    let x = b.left().0 + b.size.width.0 / 2.;
    let y = b.top().0 + b.size.height.0 / 2.;
    for pressed in [true, false] {
        runner.event(&PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: 1,
            pressed,
            x,
            y,
            modifiers: Modifiers::empty(),
        });
    }
}

fn sheets(folder: &Path, sounds: &Sounds) {
    std::fs::create_dir_all(folder).unwrap();
    let lab = |space: bool, designs: &[usize], columns, cell| {
        let count = if space {
            sounds.spaces.len()
        } else {
            sounds.tables.len()
        };
        let voices = designs.iter().enumerate().map(|(i, design)| Voice {
            design: *design,
            space,
            // Spread over all of them, so that a sheet shows the variety.
            sound: i * count / designs.len() + i % 2,
            at: if space { 0.8 } else { 0.35 },
        });
        Lab {
            sounds: sounds.clone(),
            voices: voices
                .map(|v| Voice {
                    sound: v.sound.min(count - 1),
                    ..v
                })
                .collect(),
            columns,
            cell,
            window: false,
        }
    };
    let all: Vec<usize> = (0..DESIGNS.len()).collect();
    let design = |id: &str| DESIGNS.iter().position(|d| *d == id).expect("known design");
    let four = [
        "studio-heritage-v1",
        "west-coast-modular-v1",
        "field-radio-v1",
        "graphite-pro-v1",
    ]
    .map(design);
    for (space, kind) in [(false, "waves"), (true, "spaces")] {
        let mut sheet = runner(SHEET, 1., lab(space, &all, 6, (264., 206.)));
        advance(&mut sheet, Duration::from_millis(1700));
        write(&sheet, &folder.join(format!("{kind}.png")));
        if std::env::var_os("FRAMES").is_some() {
            for i in 0..240 {
                advance(&mut sheet, Duration::from_micros(33_333));
                write(&sheet, &folder.join(format!("{kind}-{i:03}.png")));
            }
        }
        for (name, cell, columns, scale) in [
            ("small", (150., 96.), 4, 2.),
            ("wide", (620., 130.), 1, 2.),
            ("large", (560., 380.), 2, 1.),
        ] {
            let size = (
                ((cell.0 + 12.) * columns as f32 + 20.) * scale,
                ((cell.1 + 30.) * (4 / columns) as f32 + 30.) * scale,
            );
            let size = (size.0 as u32, size.1 as u32);
            let mut sheet = runner(size, scale, lab(space, &four, columns, cell));
            advance(&mut sheet, Duration::from_millis(1700));
            write(&sheet, &folder.join(format!("{kind}-{name}.png")));
            if name == "large" {
                open_list(&mut sheet, title(four[0]));
                sheet.frame([0.; 4]).unwrap();
                write(&sheet, &folder.join(format!("{kind}-list.png")));
            }
        }
        // What one view costs per frame, layout and rasterizing on the CPU apart.
        for id in ["graphite-pro-v1", "broadcast-desk-v1"] {
            let mut one = runner((640, 440), 1., lab(space, &[design(id)], 1, (320., 200.)));
            let (mut build, mut raster) = (Duration::ZERO, Duration::ZERO);
            for _ in 0..300 {
                one.window
                    .advance_animation_clock(Duration::from_millis(16));
                let stats = one.frame([0.; 4]).unwrap();
                build += stats.preparation;
                raster += stats.raster;
            }
            println!(
                "{kind} {id}: build {:?}, raster {:?}",
                build / 300,
                raster / 300
            );
        }
    }
}

fn main() -> gedk::platform::Result<()> {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let (files, folders): (Vec<_>, Vec<_>) = args.into_iter().partition(|p| p.is_file());
    let start = Instant::now();
    let mut tables = Wavetable::installed();
    let spaces = ImpulseResponse::installed();
    let waves: usize = tables.iter().map(Wavetable::frames).sum();
    println!(
        "{} wavetables with {waves} waves, {} impulse responses, in {:?}",
        tables.len(),
        spaces.len(),
        start.elapsed()
    );
    for file in files {
        let name = file
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let bytes = std::fs::read(&file).expect("readable file");
        match Wavetable::decode(name, &bytes) {
            Ok(table) => tables.push(table.group("Files")),
            Err(error) => eprintln!("{}: {error}", file.display()),
        }
    }
    let sounds = Sounds {
        tables: tables.into(),
        spaces: spaces.into(),
    };
    if let Some(folder) = folders.first() {
        sheets(folder, &sounds);
        return Ok(());
    }
    let options = WindowOptions {
        title: "Wavetables and impulse responses".into(),
        width: 1204,
        height: 520,
        ..Default::default()
    };
    gedk::run(options, move |cx| {
        let voice = |space, at| Voice {
            design: 0,
            space,
            sound: 0,
            at,
        };
        cx.app.new_entity(|_| Lab {
            sounds,
            voices: vec![voice(false, 0.), voice(true, 1.)],
            columns: 2,
            cell: (580., 420.),
            window: true,
        })
    })
}
