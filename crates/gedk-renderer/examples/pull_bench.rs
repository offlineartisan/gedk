//! Multi-workload hardware GPU (`GL_TIME_ELAPSED`) and CPU benchmark + bit-exact parity probe
//! for `gedk_platform::OffscreenGlRenderer` and the freestanding C11 pull-renderer core.

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
fn main() {
    eprintln!("pull_bench requires OffscreenGlRenderer (Linux/Windows/macOS)");
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
fn main() {
    bench_main();
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
fn bench_main() {
    use gedk_platform::testing::{NotoFont, find_noto_font};
    use gedk_platform::{
        AccessibilityMode, Backend, BorderStyle, Corners, Edges, GradientColorSpace, GradientStop,
        MonochromeSource, PathCurve, PathTile, PathVertex, PlatformApp,
        PlatformConfig, PolychromeSource, QuadBackground, Rect, Scene, TextDirection,
    };
    use gedk_renderer::{OffscreenGlRenderer, SoftwareRasterizer};
    use sha2::{Digest, Sha256};
    use std::sync::Arc;
    use std::time::Instant;

    let mut frames: usize = 80;
    let mut warmup: usize = 10;
    let mut parity_only = false;
    let mut p5_sweep = false;
    let mut software_bench = false;
    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--frames" if i + 1 < args.len() => {
                frames = args[i + 1].parse().unwrap_or(frames);
                i += 2;
            }
            "--warmup" if i + 1 < args.len() => {
                warmup = args[i + 1].parse().unwrap_or(warmup);
                i += 2;
            }
            "--parity-only" => {
                parity_only = true;
                i += 1;
            }
            "--p5-sweep" => {
                p5_sweep = true;
                i += 1;
            }
            "--software" => {
                software_bench = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let mut renderer = OffscreenGlRenderer::new().expect("create OffscreenGlRenderer");
    renderer
        .set_gpu_timing_enabled(true)
        .expect("enable GPU timing");

    let clear = [0.06, 0.07, 0.09, 1.0];

    // Register a 16x16 polychrome checkerboard image for parity scene.
    let mut img_rgba = Vec::with_capacity(16 * 16 * 4);
    for y in 0..16u32 {
        for x in 0..16u32 {
            let checker = ((x / 4) + (y / 4)) % 2 == 0;
            if checker {
                img_rgba.extend_from_slice(&[30, 220, 90, 255]);
            } else {
                img_rgba.extend_from_slice(&[240, 140, 20, 200]);
            }
        }
    }
    let img_id = renderer
        .register_rgba_image(16, 16, &img_rgba)
        .expect("register parity image");

    // 0. Comprehensive multi-primitive parity scene (all primitive kinds & shader branches).
    let parity_scene = {
        let mut s = Scene::new();
        // Solid uniform rounded quad
        s.insert_quad(
            Rect::new(16.0, 16.0, 120.0, 72.0),
            [0.14, 0.32, 0.92, 1.0],
            [0.98, 0.85, 0.15, 1.0],
            Corners::all(14.0),
            Edges::all(4.0),
        );
        // Non-uniform radii + dashed border + Oklab gradient
        s.insert_quad_ex(
            Rect::new(152.0, 16.0, 150.0, 72.0),
            QuadBackground::LinearGradient {
                angle_deg: 35.0,
                color_space: GradientColorSpace::Oklab,
                stops: [
                    GradientStop {
                        color: [0.95, 0.2, 0.45, 1.0],
                        percentage: 0.0,
                    },
                    GradientStop {
                        color: [0.15, 0.85, 0.95, 1.0],
                        percentage: 1.0,
                    },
                ],
            },
            [1.0, 1.0, 1.0, 0.9],
            Corners {
                top_left: 4.0,
                top_right: 18.0,
                bottom_right: 10.0,
                bottom_left: 22.0,
            },
            Edges {
                top: 3.0,
                right: 5.0,
                bottom: 3.0,
                left: 5.0,
            },
            BorderStyle::Dashed,
        );
        // PatternSlash + Checkerboard + masked quad
        s.with_content_mask(Rect::new(320.0, 16.0, 90.0, 72.0), |sc| {
            sc.insert_quad_ex(
                Rect::new(316.0, 16.0, 120.0, 72.0),
                QuadBackground::PatternSlash {
                    color: [0.3, 0.9, 0.6, 0.85],
                    width: 4.0,
                    interval: 6.0,
                },
                [0.0; 4],
                Corners::ZERO,
                Edges::ZERO,
                BorderStyle::Solid,
            );
        });
        s.insert_quad_ex(
            Rect::new(430.0, 16.0, 70.0, 72.0),
            QuadBackground::Checkerboard {
                color: [0.85, 0.75, 0.25, 0.9],
                cell_size: 8.0,
            },
            [0.0; 4],
            Corners::all(6.0),
            Edges::ZERO,
            BorderStyle::Solid,
        );
        // Outer & inset shadows
        s.insert_shadow(
            Rect::new(24.0, 118.0, 110.0, 64.0),
            Corners::all(12.0),
            [1.0, 0.15, 0.1, 0.85],
            10.0,
        );
        s.insert_shadow_ex(
            Rect::new(158.0, 118.0, 110.0, 64.0),
            Corners::all(10.0),
            Rect::new(161.0, 121.0, 104.0, 58.0),
            Corners::all(8.0),
            [0.1, 0.95, 0.8, 0.75],
            8.0,
            true,
        );
        // Solid & wavy underlines
        s.insert_underline(
            Rect::new(24.0, 210.0, 160.0, 4.0),
            [0.2, 0.95, 0.95, 1.0],
            2.5,
            false,
        );
        s.insert_underline(
            Rect::new(204.0, 206.0, 160.0, 10.0),
            [0.98, 0.55, 0.1, 1.0],
            2.0,
            true,
        );
        // Polychrome image sprite (rounded + grayscale)
        s.insert_polychrome_sprite(
            Rect::new(300.0, 112.0, 64.0, 64.0),
            PolychromeSource::Image(img_id),
            Corners::all(12.0),
            0.95,
            false,
        );
        s.insert_polychrome_sprite(
            Rect::new(380.0, 112.0, 64.0, 64.0),
            PolychromeSource::Image(img_id),
            Corners::ZERO,
            0.9,
            true,
        );
        // PathTile (quadratic curve triangle)
        let curves = [
            PathCurve {
                p0: [40.0, 240.0],
                p1: [120.0, 290.0],
                a: [0.0, 0.0],
                b: [80.0, 50.0],
                sign: 1.0,
            },
            PathCurve {
                p0: [120.0, 290.0],
                p1: [40.0, 340.0],
                a: [0.0, 0.0],
                b: [-80.0, 50.0],
                sign: 1.0,
            },
            PathCurve {
                p0: [40.0, 240.0],
                p1: [40.0, 340.0],
                a: [0.0, 0.0],
                b: [0.0, 100.0],
                sign: -1.0,
            },
        ];
        let tile = PathTile {
            top_left: [32.0, 232.0],
            bottom_right: [128.0, 348.0],
            curves_top_left: [40.0, 240.0],
            curves_bottom_right: [120.0, 340.0],
            reference: [32.0, 232.0],
            curve_start: 0,
            curve_count: 3,
            backdrop: 0,
            paint_index: 0,
        };
        s.insert_path_tiles(
            Rect::new(32.0, 232.0, 96.0, 116.0),
            Rect::new(0.0, 0.0, 512.0, 384.0),
            QuadBackground::Solid([0.45, 0.85, 0.98, 1.0]),
            false,
            &curves,
            &[tile],
        );
        // Triangle-mesh path
        s.insert_path_triangles(
            &[
                PathVertex {
                    x: 180.0,
                    y: 240.0,
                    aa_u: 0.0,
                    aa_v: 0.0,
                    aa_half_width: 0.0,
                },
                PathVertex {
                    x: 280.0,
                    y: 250.0,
                    aa_u: 0.0,
                    aa_v: 0.0,
                    aa_half_width: 0.0,
                },
                PathVertex {
                    x: 220.0,
                    y: 330.0,
                    aa_u: 0.0,
                    aa_v: 0.0,
                    aa_half_width: 0.0,
                },
            ],
            [0.95, 0.4, 0.85, 1.0],
        );
        s
    };

    let parity_rgba = renderer
        .render_scene_to_rgba(&parity_scene, 512, 384, 1.0, clear)
        .expect("render parity scene");
    let _ = renderer.take_gpu_stats();
    let hash = Sha256::digest(&parity_rgba);
    let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    println!("PARITY_SHA256 {hex}");
    if parity_only {
        return;
    }

    let w = 800u32;
    let h = 600u32;

    let median_f64 = |vals: &mut [f64]| -> f64 {
        vals.sort_by(|a, b| a.total_cmp(b));
        vals[vals.len() / 2]
    };

    if p5_sweep {
        assert!(
            renderer.has_gpu_compute_cull(),
            "P5 sweep requires GL 4.3+ compute culler"
        );
        let build_overlap = |n: usize, sx: f32, sy: f32| -> Scene {
            let cols = (n as f64).sqrt().max(1.0) as usize;
            let mut s = Scene::new();
            for idx in 0..n {
                let col = (idx % cols) as f32;
                let row = (idx / cols) as f32;
                let bx = col * 40.0 + if (idx & 1) != 0 { 14.0 } else { 0.0 } + sx;
                let by = row * 40.0 + if (idx & 2) != 0 { 12.0 } else { 0.0 } + sy;
                let c = [
                    (40 + (idx * 23) % 200) as f32 / 256.0,
                    (50 + (idx * 37) % 190) as f32 / 256.0,
                    (80 + (idx * 19) % 160) as f32 / 256.0,
                    0.65,
                ];
                s.insert_quad(
                    Rect::new(bx, by, 38.0, 34.0),
                    c,
                    [0.0; 4],
                    Corners::all(4.0),
                    Edges::ZERO,
                );
            }
            s
        };
        let sx = -423.5f32;
        let sy = -317.25f32;
        let overlap_base = build_overlap(10_000, 0.0, 0.0);
        let overlap_shifted = build_overlap(10_000, sx, sy);
        renderer.set_gpu_cull_threshold(0);
        let img_cpu = renderer
            .render_scene_to_rgba(&overlap_shifted, w, h, 1.0, clear)
            .expect("cpu overlap");
        let img_gpu = renderer
            .render_scene_scrolled_to_rgba(&overlap_base, w, h, 1.0, [sx, sy], clear)
            .expect("gpu overlap");
        let diffs_overlap = img_cpu
            .iter()
            .zip(img_gpu.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(
            diffs_overlap, 0,
            "P5 overlap painter's-order parity failed: {diffs_overlap} differing bytes"
        );
        renderer.set_gpu_cull_threshold(usize::MAX);
        let img_fb = renderer
            .render_scene_scrolled_to_rgba(&overlap_base, w, h, 1.0, [sx, sy], clear)
            .expect("cpu fallback overlap");
        let diffs_fb = img_cpu
            .iter()
            .zip(img_fb.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(
            diffs_fb, 0,
            "P5 CPU fallback parity failed: {diffs_fb} differing bytes"
        );
        let build_mixed = |ox: f32, oy: f32| -> Scene {
            let mut s = Scene::new();
            s.with_content_mask(Rect::new(60.0 + ox, 40.0 + oy, 220.0, 160.0), |sc| {
                sc.insert_quad_ex(
                    Rect::new(40.0 + ox, 30.0 + oy, 180.0, 120.0),
                    QuadBackground::LinearGradient {
                        angle_deg: 35.0,
                        color_space: GradientColorSpace::Oklab,
                        stops: [
                            GradientStop {
                                color: [0.95, 0.2, 0.45, 0.85],
                                percentage: 0.0,
                            },
                            GradientStop {
                                color: [0.15, 0.85, 0.95, 0.85],
                                percentage: 1.0,
                            },
                        ],
                    },
                    [1.0, 1.0, 1.0, 0.9],
                    Corners::all(12.0),
                    Edges::all(4.0),
                    BorderStyle::Dashed,
                );
            });
            s.insert_shadow(
                Rect::new(220.0 + ox, 90.0 + oy, 110.0, 64.0),
                Corners::all(12.0),
                [1.0, 0.15, 0.1, 0.85],
                10.0,
            );
            s.insert_underline(
                Rect::new(40.0 + ox, 210.0 + oy, 160.0, 10.0),
                [0.98, 0.55, 0.1, 1.0],
                2.0,
                true,
            );
            s.insert_polychrome_sprite(
                Rect::new(300.0 + ox, 112.0 + oy, 64.0, 64.0),
                PolychromeSource::Image(img_id),
                Corners::all(12.0),
                0.95,
                false,
            );
            s
        };
        let mx = 17.5f32;
        let my = -11.25f32;
        let mixed_base = build_mixed(0.0, 0.0);
        let mixed_shifted = build_mixed(mx, my);
        renderer.set_gpu_cull_threshold(0);
        let img_mixed_cpu = renderer
            .render_scene_to_rgba(&mixed_shifted, w, h, 1.0, clear)
            .expect("mixed cpu");
        let img_mixed_gpu = renderer
            .render_scene_scrolled_to_rgba(&mixed_base, w, h, 1.0, [mx, my], clear)
            .expect("mixed gpu");
        let diffs_mixed = img_mixed_cpu
            .iter()
            .zip(img_mixed_gpu.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(
            diffs_mixed, 0,
            "P5 mixed Uber parity failed: {diffs_mixed} differing bytes"
        );
        println!("P5_PARITY_OK overlap_diffs=0 fallback_diffs=0 mixed_diffs=0");

        let build_dense = |n: usize| -> Scene {
            let cols = (n as f64).sqrt().ceil().max(1.0) as usize;
            let rows = n.div_ceil(cols).max(1);
            let dx = (w as f32 - 20.0) / (cols as f32);
            let dy = (h as f32 - 20.0) / (rows as f32);
            let qw = (dx * 0.8).max(2.0);
            let qh = (dy * 0.8).max(2.0);
            let mut s = Scene::new();
            for idx in 0..n {
                let col = (idx % cols) as f32;
                let row = (idx / cols) as f32;
                s.insert_quad(
                    Rect::new(8.0 + col * dx, 8.0 + row * dy, qw, qh),
                    [
                        0.15 + 0.7 * (col / cols as f32),
                        0.2 + 0.6 * (row / rows as f32),
                        0.75,
                        0.95,
                    ],
                    [0.0; 4],
                    Corners::all(1.5),
                    Edges::ZERO,
                );
            }
            s
        };

        let counts = [4096usize, 10_000, 50_000, 200_000];
        {
            let warm_scene = build_dense(20_000);
            renderer.set_gpu_cull_threshold(0);
            for f in 0..80usize {
                let _ = renderer
                    .render_scene_scrolled(
                        &warm_scene,
                        w,
                        h,
                        1.0,
                        [0.0, ((f % 4) as f32) * 1.25],
                        clear,
                    )
                    .unwrap();
            }
            let _ = renderer.take_gpu_stats().unwrap();
        }
        for &n in &counts {
            let sparse_scene = build_overlap(n, 0.0, 0.0);
            let dense_scene = build_dense(n);
            for (kind, scene, is_sparse) in [
                ("sparse", &sparse_scene, true),
                ("dense", &dense_scene, false),
            ] {
                for (mode, thresh) in [("cpu", usize::MAX), ("gpu", 0usize)] {
                    renderer.set_gpu_cull_threshold(thresh);
                    for f in 0..warmup {
                        let off = if is_sparse {
                            [
                                -120.0 - ((f % 40) as f32) * 3.5,
                                -90.0 - ((f % 30) as f32) * 2.5,
                            ]
                        } else {
                            [0.0, ((f % 4) as f32) * 1.25]
                        };
                        let _ = renderer
                            .render_scene_scrolled(scene, w, h, 1.0, off, clear)
                            .unwrap();
                    }
                    let _ = renderer.take_gpu_stats().unwrap();
                    let mut cpu = Vec::with_capacity(frames);
                    let mut last_bytes = 0usize;
                    for f in 0..frames {
                        let off = if is_sparse {
                            [
                                -120.0 - ((f % 40) as f32) * 3.5,
                                -90.0 - ((f % 30) as f32) * 2.5,
                            ]
                        } else {
                            [0.0, ((f % 4) as f32) * 1.25]
                        };
                        let t0 = Instant::now();
                        let st = renderer
                            .render_scene_scrolled(scene, w, h, 1.0, off, clear)
                            .unwrap();
                        cpu.push(t0.elapsed().as_secs_f64() * 1e6);
                        last_bytes = st.instance_bytes + st.texture_upload_bytes;
                    }
                    let completed = renderer.take_gpu_stats().unwrap();
                    let mut gpu: Vec<f64> = completed
                        .iter()
                        .filter_map(|c| c.gpu_time.map(|d| d.as_secs_f64() * 1e6))
                        .collect();
                    let mc = median_f64(&mut cpu);
                    let mg = if gpu.is_empty() {
                        0.0
                    } else {
                        median_f64(&mut gpu)
                    };
                    println!(
                        "SWEEP kind={kind} n={n} mode={mode} cpu_us={mc:.2} gpu_us={mg:.2} upload_bytes={last_bytes}"
                    );
                    println!("METRIC p5_{kind}_{n}_{mode}_cpu_us {mc:.2}");
                    println!("METRIC p5_{kind}_{n}_{mode}_gpu_us {mg:.2}");
                    println!("METRIC p5_{kind}_{n}_{mode}_upload_bytes {last_bytes}");
                }
            }
        }
        return;
    }

    let report = |name: &str,
                  cpu_us: &mut [f64],
                  gpu_us: &mut [f64],
                  upload_bytes: usize,
                  draw_calls: usize| {
        let med_cpu = median_f64(cpu_us);
        let med_gpu = if gpu_us.is_empty() {
            0.0
        } else {
            median_f64(gpu_us)
        };
        println!(
            "BENCH workload={name} cpu_us={med_cpu:.2} gpu_us={med_gpu:.2} upload_bytes={upload_bytes} draw_calls={draw_calls}"
        );
        println!("METRIC {name}_cpu_us {med_cpu:.2}");
        println!("METRIC {name}_gpu_us {med_gpu:.2}");
        println!("METRIC {name}_upload_bytes {upload_bytes}");
        println!("METRIC {name}_draw_calls {draw_calls}");
    };

    // Helper to build a 10k visible solid rounded quad grid.
    let build_10k_visible = |y_shift: f32, edit_color: [f32; 4]| -> Scene {
        let mut s = Scene::new();
        for idx in 0..10_000usize {
            let col = (idx % 100) as f32;
            let row = (idx / 100) as f32;
            let x = 8.0 + col * 7.8;
            let y = 8.0 + row * 5.8 + y_shift;
            let c = if idx == 5000 {
                edit_color
            } else {
                [
                    0.15 + 0.7 * (col / 100.0),
                    0.2 + 0.6 * (row / 100.0),
                    0.75,
                    0.95,
                ]
            };
            s.insert_quad(
                Rect::new(x, y, 6.5, 4.5),
                c,
                [0.0; 4],
                Corners::all(1.5),
                Edges::ZERO,
            );
        }
        s
    };

    // 1. static_10k (same Scene, retained zero-upload replay)
    {
        let scene = build_10k_visible(0.0, [0.9, 0.2, 0.2, 1.0]);
        for _ in 0..warmup {
            let _ = renderer.render_scene(&scene, w, h, 1.0, clear).unwrap();
        }
        let _ = renderer.take_gpu_stats().unwrap();

        let mut cpu = Vec::with_capacity(frames);
        let mut last_bytes = 0usize;
        let mut last_draws = 0usize;
        for _ in 0..frames {
            let t0 = Instant::now();
            let st = renderer.render_scene(&scene, w, h, 1.0, clear).unwrap();
            cpu.push(t0.elapsed().as_secs_f64() * 1e6);
            last_bytes = st.instance_bytes + st.texture_upload_bytes;
            last_draws = st.draw_calls;
        }
        let completed = renderer.take_gpu_stats().unwrap();
        let mut gpu: Vec<f64> = completed
            .iter()
            .filter_map(|c| c.gpu_time.map(|d| d.as_secs_f64() * 1e6))
            .collect();
        report("static_10k", &mut cpu, &mut gpu, last_bytes, last_draws);
    }

    // 2. single_edit_10k (1 quad mutated per frame on a fresh Scene revision -> exercises diff upload)
    {
        let scene_a = build_10k_visible(0.0, [0.95, 0.1, 0.2, 1.0]);
        let scene_b = build_10k_visible(0.0, [0.1, 0.95, 0.3, 1.0]);
        for f in 0..warmup {
            let s = if f % 2 == 0 { &scene_a } else { &scene_b };
            let _ = renderer.render_scene(s, w, h, 1.0, clear).unwrap();
        }
        let _ = renderer.take_gpu_stats().unwrap();

        let mut cpu = Vec::with_capacity(frames);
        let mut last_bytes = 0usize;
        let mut last_draws = 0usize;
        for f in 0..frames {
            let s = if f % 2 == 0 { &scene_a } else { &scene_b };
            let t0 = Instant::now();
            let st = renderer.render_scene(s, w, h, 1.0, clear).unwrap();
            cpu.push(t0.elapsed().as_secs_f64() * 1e6);
            last_bytes = st.instance_bytes + st.texture_upload_bytes;
            last_draws = st.draw_calls;
        }
        let completed = renderer.take_gpu_stats().unwrap();
        let mut gpu: Vec<f64> = completed
            .iter()
            .filter_map(|c| c.gpu_time.map(|d| d.as_secs_f64() * 1e6))
            .collect();
        report(
            "single_edit_10k",
            &mut cpu,
            &mut gpu,
            last_bytes,
            last_draws,
        );
    }

    // 3. scroll_10k (all 10k quads shifted every frame -> full upload + shader throughput)
    {
        let scenes: Vec<Scene> = (0..4)
            .map(|k| build_10k_visible((k as f32) * 1.25, [0.9, 0.4, 0.2, 1.0]))
            .collect();
        for f in 0..warmup {
            let _ = renderer
                .render_scene(&scenes[f % scenes.len()], w, h, 1.0, clear)
                .unwrap();
        }
        let _ = renderer.take_gpu_stats().unwrap();

        let mut cpu = Vec::with_capacity(frames);
        let mut last_bytes = 0usize;
        let mut last_draws = 0usize;
        for f in 0..frames {
            let t0 = Instant::now();
            let st = renderer
                .render_scene(&scenes[f % scenes.len()], w, h, 1.0, clear)
                .unwrap();
            cpu.push(t0.elapsed().as_secs_f64() * 1e6);
            last_bytes = st.instance_bytes + st.texture_upload_bytes;
            last_draws = st.draw_calls;
        }
        let completed = renderer.take_gpu_stats().unwrap();
        let mut gpu: Vec<f64> = completed
            .iter()
            .filter_map(|c| c.gpu_time.map(|d| d.as_secs_f64() * 1e6))
            .collect();
        report("scroll_10k", &mut cpu, &mut gpu, last_bytes, last_draws);
    }

    // 4. cull_10k (10k quads spanning 4000x4000 virtual canvas, ~600 visible in 800x600 viewport)
    {
        let build_cull = |shift: f32| -> Scene {
            let mut s = Scene::new();
            for idx in 0..10_000usize {
                let col = (idx % 100) as f32;
                let row = (idx / 100) as f32;
                let x = col * 40.0 + shift;
                let y = row * 40.0 + shift;
                s.insert_quad(
                    Rect::new(x, y, 24.0, 20.0),
                    [0.2, 0.65, 0.9, 0.9],
                    [0.0; 4],
                    Corners::all(4.0),
                    Edges::ZERO,
                );
            }
            s
        };
        let scenes: Vec<Scene> = (0..4).map(|k| build_cull((k as f32) * 1.5)).collect();
        for f in 0..warmup {
            let _ = renderer
                .render_scene(&scenes[f % scenes.len()], w, h, 1.0, clear)
                .unwrap();
        }
        let _ = renderer.take_gpu_stats().unwrap();

        let mut cpu = Vec::with_capacity(frames);
        let mut last_bytes = 0usize;
        let mut last_draws = 0usize;
        for f in 0..frames {
            let t0 = Instant::now();
            let st = renderer
                .render_scene(&scenes[f % scenes.len()], w, h, 1.0, clear)
                .unwrap();
            cpu.push(t0.elapsed().as_secs_f64() * 1e6);
            last_bytes = st.instance_bytes + st.texture_upload_bytes;
            last_draws = st.draw_calls;
        }
        let completed = renderer.take_gpu_stats().unwrap();
        let mut gpu: Vec<f64> = completed
            .iter()
            .filter_map(|c| c.gpu_time.map(|d| d.as_secs_f64() * 1e6))
            .collect();
        report("cull_10k", &mut cpu, &mut gpu, last_bytes, last_draws);
    }

    // 5. path_tiles (200 curve-evaluated PathTiles shifted per frame)
    {
        let build_tiles = |shift: f32| -> Scene {
            let mut s = Scene::new();
            for k in 0..200usize {
                let cx = ((k % 20) as f32) * 38.0 + 16.0 + shift;
                let cy = ((k / 20) as f32) * 56.0 + 16.0;
                let curves = [
                    PathCurve {
                        p0: [cx, cy],
                        p1: [cx + 28.0, cy + 16.0],
                        a: [0.0, 0.0],
                        b: [28.0, 16.0],
                        sign: 1.0,
                    },
                    PathCurve {
                        p0: [cx + 28.0, cy + 16.0],
                        p1: [cx, cy + 32.0],
                        a: [0.0, 0.0],
                        b: [-28.0, 16.0],
                        sign: 1.0,
                    },
                    PathCurve {
                        p0: [cx, cy],
                        p1: [cx, cy + 32.0],
                        a: [0.0, 0.0],
                        b: [0.0, 32.0],
                        sign: -1.0,
                    },
                ];
                let tile = PathTile {
                    top_left: [cx - 2.0, cy - 2.0],
                    bottom_right: [cx + 30.0, cy + 34.0],
                    curves_top_left: [cx, cy],
                    curves_bottom_right: [cx + 28.0, cy + 32.0],
                    reference: [cx - 2.0, cy - 2.0],
                    curve_start: 0,
                    curve_count: 3,
                    backdrop: 0,
                    paint_index: 0,
                };
                s.insert_path_tiles(
                    Rect::new(cx - 2.0, cy - 2.0, 32.0, 36.0),
                    Rect::new(0.0, 0.0, w as f32, h as f32),
                    QuadBackground::Solid([0.3, 0.85, 0.7, 0.95]),
                    false,
                    &curves,
                    &[tile],
                );
            }
            s
        };
        let scenes: Vec<Scene> = (0..4).map(|k| build_tiles((k as f32) * 0.5)).collect();
        for f in 0..warmup {
            let _ = renderer
                .render_scene(&scenes[f % scenes.len()], w, h, 1.0, clear)
                .unwrap();
        }
        let _ = renderer.take_gpu_stats().unwrap();

        let mut cpu = Vec::with_capacity(frames);
        let mut last_bytes = 0usize;
        let mut last_draws = 0usize;
        for f in 0..frames {
            let t0 = Instant::now();
            let st = renderer
                .render_scene(&scenes[f % scenes.len()], w, h, 1.0, clear)
                .unwrap();
            cpu.push(t0.elapsed().as_secs_f64() * 1e6);
            last_bytes = st.instance_bytes + st.texture_upload_bytes;
            last_draws = st.draw_calls;
        }
        let completed = renderer.take_gpu_stats().unwrap();
        let mut gpu: Vec<f64> = completed
            .iter()
            .filter_map(|c| c.gpu_time.map(|d| d.as_secs_f64() * 1e6))
            .collect();
        report("path_tiles", &mut cpu, &mut gpu, last_bytes, last_draws);
    }

    // 6. text_heavy (~2,400 shaped glyphs)
    if let Ok(app) = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Disabled,
        ..Default::default()
    }) {
        let mut text = app.text_engine();
        let font_id = find_noto_font(NotoFont::Latin)
            .ok()
            .flatten()
            .and_then(|p| text.load_font_file(p).ok())
            .or_else(|| text.load_system_font("sans-serif", 400, 100, false).ok());
        if let Some(fid) = font_id {
            let line = "The quick brown fox jumps over the lazy dog 0123456789 ABCDEFGHIJKLMNOPQRSTUVWXYZ ";
            if let Ok(shaped) = text.shape_text(line, fid, 13, TextDirection::Ltr, Some("en"), None)
                && let Ok(glyphs) = shaped.glyphs()
            {
                let build_text_scene = |scroll_y: f32| -> Scene {
                    let mut s = Scene::new();
                    for row in 0..32usize {
                        let base_y = 20.0 + (row as f32) * 18.0 + scroll_y;
                        let mut pen_x = 12.0f32;
                        for g in &glyphs {
                            s.insert_monochrome_sprite(
                                Rect::new(pen_x + g.x_off, base_y + g.y_off, 0.0, 0.0),
                                MonochromeSource::Glyph {
                                    font_id: g.font_id,
                                    font_size: 13,
                                    glyph_index: g.glyph_index,
                                    apply_glyph_bearing: true,
                                },
                                [0.92, 0.94, 0.98, 1.0],
                            );
                            pen_x += g.advance;
                        }
                    }
                    s
                };
                let scenes: Vec<Scene> =
                    (0..4).map(|k| build_text_scene((k as f32) * 1.0)).collect();
                for f in 0..warmup {
                    let _ = renderer
                        .render_scene_with_text(&scenes[f % scenes.len()], &text, w, h, 1.0, clear)
                        .unwrap();
                }
                let _ = renderer.take_gpu_stats().unwrap();

                let mut cpu = Vec::with_capacity(frames);
                let mut last_bytes = 0usize;
                let mut last_draws = 0usize;
                for f in 0..frames {
                    let t0 = Instant::now();
                    let st = renderer
                        .render_scene_with_text(&scenes[f % scenes.len()], &text, w, h, 1.0, clear)
                        .unwrap();
                    cpu.push(t0.elapsed().as_secs_f64() * 1e6);
                    last_bytes = st.instance_bytes + st.texture_upload_bytes;
                    last_draws = st.draw_calls;
                }
                let completed = renderer.take_gpu_stats().unwrap();
                let mut gpu: Vec<f64> = completed
                    .iter()
                    .filter_map(|c| c.gpu_time.map(|d| d.as_secs_f64() * 1e6))
                    .collect();
                report("text_heavy", &mut cpu, &mut gpu, last_bytes, last_draws);

                if software_bench {
                    let mut sw = SoftwareRasterizer::new();
                    let _ = sw.register_rgba_image(img_id, 16, 16, Arc::from(img_rgba.as_slice()));
                    let mut out_bgra = Vec::new();
                    let sw_frames = frames.min(40).max(10);
                    let sw_warmup = warmup.min(5).max(2);
                    let mut bench_sw = |name: &str, sc: &Scene| {
                        for _ in 0..sw_warmup {
                            let _ = sw
                                .render_scene_to_bgra(sc, &text, (w, h), 1.0, clear, &mut out_bgra)
                                .unwrap();
                        }
                        let mut times = Vec::with_capacity(sw_frames);
                        for _ in 0..sw_frames {
                            let t0 = Instant::now();
                            let _ = sw
                                .render_scene_to_bgra(sc, &text, (w, h), 1.0, clear, &mut out_bgra)
                                .unwrap();
                            times.push(t0.elapsed().as_secs_f64() * 1e6);
                        }
                        let med = median_f64(&mut times);
                        let digest = Sha256::digest(&out_bgra);
                        let mut hex = String::with_capacity(16);
                        for b in &digest[..8] {
                            hex.push_str(&format!("{b:02x}"));
                        }
                        println!("SW_BENCH workload={name} cpu_us={med:.2} sha64={hex}");
                        println!("METRIC sw_{name}_cpu_us {med:.2}");
                    };
                    bench_sw("parity", &parity_scene);
                    let q10k = build_10k_visible(0.0, [0.9, 0.2, 0.2, 1.0]);
                    bench_sw("quads_10k", &q10k);
                    let cull_scene = {
                        let mut s = Scene::new();
                        for idx in 0..10_000usize {
                            let col = (idx % 100) as f32;
                            let row = (idx / 100) as f32;
                            s.insert_quad(
                                Rect::new(col * 40.0, row * 40.0, 24.0, 20.0),
                                [0.2, 0.65, 0.9, 0.9],
                                [0.0; 4],
                                Corners::all(4.0),
                                Edges::ZERO,
                            );
                        }
                        s
                    };
                    bench_sw("cull_10k", &cull_scene);
                    let pt_scene = {
                        let mut s = Scene::new();
                        for k in 0..200usize {
                            let cx = ((k % 20) as f32) * 38.0 + 16.0;
                            let cy = ((k / 20) as f32) * 56.0 + 16.0;
                            let curves = [
                                PathCurve {
                                    p0: [cx, cy],
                                    p1: [cx + 28.0, cy + 16.0],
                                    a: [0.0, 0.0],
                                    b: [28.0, 16.0],
                                    sign: 1.0,
                                },
                                PathCurve {
                                    p0: [cx + 28.0, cy + 16.0],
                                    p1: [cx, cy + 32.0],
                                    a: [0.0, 0.0],
                                    b: [-28.0, 16.0],
                                    sign: 1.0,
                                },
                                PathCurve {
                                    p0: [cx, cy],
                                    p1: [cx, cy + 32.0],
                                    a: [0.0, 0.0],
                                    b: [0.0, 32.0],
                                    sign: -1.0,
                                },
                            ];
                            let tile = PathTile {
                                top_left: [cx - 2.0, cy - 2.0],
                                bottom_right: [cx + 30.0, cy + 34.0],
                                curves_top_left: [cx, cy],
                                curves_bottom_right: [cx + 28.0, cy + 32.0],
                                reference: [cx - 2.0, cy - 2.0],
                                curve_start: 0,
                                curve_count: 3,
                                backdrop: 0,
                                paint_index: 0,
                            };
                            s.insert_path_tiles(
                                Rect::new(cx - 2.0, cy - 2.0, 32.0, 36.0),
                                Rect::new(0.0, 0.0, w as f32, h as f32),
                                QuadBackground::Solid([0.3, 0.85, 0.7, 0.95]),
                                false,
                                &curves,
                                &[tile],
                            );
                        }
                        s
                    };
                    bench_sw("path_tiles", &pt_scene);
                    bench_sw("text_heavy", &scenes[0]);
                }
            }
        }
    }
}
