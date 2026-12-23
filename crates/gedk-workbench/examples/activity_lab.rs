//! cargo run --offline -p gedk-workbench --example activity_lab -- target/activity [--frames]
//! One window per configuration, one shared clock, all patterns per draw.

use gedk::platform::{AccessibilityPreferences, AccessibilityRole, Appearance};
use gedk::prelude::*;
use gedk::software::SoftwareRunner;
use gedk_workbench::workbench::png::encode_rgba;
use std::path::PathBuf;
use std::time::Duration;

const SIZE: (u32, u32) = (960, 830);
const PATTERNS: [ActivityPattern; 36] = {
    use ActivityPattern::*;
    [
        Ring, Sweep, Dual, Orbit, Rays, Dial, Dots, Bounce, Pulse, Ripple, Echo, Chase, Bars, Wave,
        Levels, Helix, Stream, Cradle, Grid, Tiles, Fold, Shuffle, Triangle, Jelly, Infinity,
        Spiral, Signal, Heart, Trace, Pendulum, Slide, Fusion, Flip, Pinwheel, Hourglass, Eclipse,
    ]
};

struct Sheet {
    side: f32,
}

impl Render for Sheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = window.theme(cx.app());
        let mode = if window.prefers_reduced_motion() {
            "Reduced motion"
        } else {
            "Loop"
        };
        let mut page = div()
            .size_full()
            .flex()
            .flex_col()
            .font_family("Inter")
            .text_size(px(13.))
            .bg(theme.background)
            .text_color(theme.text)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(30.))
                    .h(px(68.))
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Activity indicators"),
                    )
                    .child(
                        div()
                            .text_color(theme.text_muted)
                            .child(format!("GEDK   /   {mode}   /   {} px", self.side)),
                    ),
            );
        for row in PATTERNS.chunks(6) {
            let mut line = div()
                .flex()
                .w_full()
                .h(px(110.))
                .bg(theme.surface)
                .border_t_1()
                .border_color(theme.border);
            for &pattern in row {
                let name = format!("{pattern:?}");
                line = line.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .w(px(160.))
                        .gap(px(8.))
                        .child(
                            div().h(px(48.)).flex().items_center().child(
                                activity_indicator(name.clone(), name.clone())
                                    .pattern(pattern)
                                    .size(px(self.side)),
                            ),
                        )
                        .child(div().text_color(theme.text_muted).child(name)),
                );
            }
            page = page.child(line);
        }
        page.child(
            div()
                .flex()
                .flex_1()
                .items_center()
                .px(px(32.))
                .justify_between()
                .border_t_1()
                .border_color(theme.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            activity_indicator("agent", "Reviewing changes")
                                .pattern(ActivityPattern::Rays),
                        )
                        .child("Reviewing changes"),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child("Exporting stems    6 / 8")
                        .child(
                            progress_indicator("export")
                                .label("Stems")
                                .value(0.75)
                                .width(px(210.))
                                .height(px(6.)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .a11y_role(AccessibilityRole::Container)
                        .a11y_name("Loading preview")
                        .a11y_busy(true)
                        .child(skeleton(px(38.), px(38.)))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .child(skeleton(px(180.), px(9.)))
                                .child(skeleton(px(118.), px(9.))),
                        ),
                ),
        )
    }
}

fn samples(runner: &SoftwareRunner<Sheet>, side: f32) -> Vec<Vec<u8>> {
    let mut result = Vec::new();
    for pattern in PATTERNS {
        let name = format!("{pattern:?}");
        let node = runner
            .window
            .accessibility_specs()
            .iter()
            .find(|s| {
                s.role == AccessibilityRole::ProgressIndicator && s.name.as_ref() == Some(&name)
            })
            .unwrap();
        assert!(node.busy && node.numeric_value.is_none());
        let b = node.bounds;
        assert_eq!(b.size, size(px(side), px(side)));
        let mut pixels = Vec::new();
        for y in b.top().0 as usize..b.bottom().0 as usize {
            let start = (SIZE.0 as usize * y + b.left().0 as usize) * 4;
            pixels.extend_from_slice(&runner.pixels()[start..start + side as usize * 4]);
        }
        assert!(
            pixels.chunks_exact(4).any(|p| p != &pixels[..4]),
            "blank {name}"
        );
        result.push(pixels);
    }
    result
}

fn main() {
    let out = PathBuf::from(std::env::args().nth(1).expect("output directory"));
    std::fs::create_dir_all(&out).unwrap();
    let frames = std::env::args().any(|arg| arg == "--frames");
    for (appearance, palette) in [(Appearance::Dark, "dark"), (Appearance::Light, "light")] {
        for side in [14., 24., 40.] {
            let mut runner = SoftwareRunner::new(SIZE, 1., |app| {
                app.set_theme_family(ThemeFamily::Workbench);
                app.new_entity(|_| Sheet { side })
            })
            .unwrap();
            runner.load_bundled_fonts().unwrap();
            // Stay ahead of the wall clock even while writing frame sequences to disk.
            runner
                .window
                .advance_animation_clock(Duration::from_secs(3600));
            for reduced in [false, true] {
                runner.window.set_os_preferences(
                    appearance,
                    AccessibilityPreferences {
                        reduce_motion: Some(reduced),
                        ..Default::default()
                    },
                );
                runner.window.mark_dirty();
                runner.frame([0.; 4]).unwrap();
                let movie = frames && !reduced && side == 40. && palette == "dark";
                let count = if movie { 108 } else { 36 };
                let mut first = Vec::new();
                let mut baseline = Vec::new();
                let mut changed = [false; PATTERNS.len()];
                for frame in 0..=count {
                    if frame > 0 {
                        runner.window.advance_animation_clock(Duration::from_nanos(
                            3_600_000_000 * frame / count - 3_600_000_000 * (frame - 1) / count,
                        ));
                    }
                    runner.window.mark_dirty();
                    runner.frame([0.; 4]).unwrap();
                    assert_eq!(runner.window.has_pending_animation_frame(), !reduced);
                    let now = samples(&runner, side);
                    if frame == 0 {
                        first = now;
                        baseline = runner.pixels().to_vec();
                    } else {
                        if reduced || frame == count {
                            assert!(baseline == runner.pixels(), "sheet drift at {frame}");
                        }
                        for (i, (a, b)) in first.iter().zip(&now).enumerate() {
                            if reduced || frame == count {
                                assert!(a == b, "{:?} drift at {frame}", PATTERNS[i]);
                            }
                            changed[i] |= a != b;
                        }
                    }
                    if frame == count * 2 / 9 || (movie && frame < count) {
                        let mut rgba = runner.pixels().to_vec();
                        for p in rgba.chunks_exact_mut(4) {
                            p.swap(0, 2);
                        }
                        let png = encode_rgba(SIZE.0, SIZE.1, &rgba);
                        if movie && frame < count {
                            std::fs::write(out.join(format!("frame-{frame:03}.png")), &png)
                                .unwrap();
                        }
                        if frame == count * 2 / 9 {
                            let mode = if reduced { "still" } else { "loop" };
                            std::fs::write(out.join(format!("{palette}-{side}-{mode}.png")), png)
                                .unwrap();
                        }
                    }
                }
                for (i, moved) in changed.iter().enumerate() {
                    assert_eq!(*moved, !reduced, "{:?} motion", PATTERNS[i]);
                }
                println!(
                    "{palette} {side}px reduced={reduced}: 36 patterns × {} frames",
                    count + 1
                );
            }
        }
    }
}
