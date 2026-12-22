//! Live GPU integration test verifying Layer 2 batched GPUI 2D Scene rendering over
//! OpenGL ES 3.0 / OpenGL 3.3 Core:
//! - Rounded quad with per-corner radii and border ring
//! - Soft Gaussian drop shadow halo
//! - ContentMask clipping
//! - Solid & wavy underlines
//! - Monochrome atlas sprite (tinted icon)
//! - Polychrome RGBA image sprite (rounded)
//! - Shaped glyph rendering via TextServerAdvanced

use gedk_platform::testing::{NotoFont, find_noto_font};
use gedk_platform::{
    AccessibilityMode, Backend, BorderStyle, Corners, Edges, GradientColorSpace, GradientStop,
    MonochromeSource, PathCurve, PathTile, PathVertex, PlatformApp, PlatformConfig, PlatformError,
    PolychromeSource, QuadBackground, Rect, Scene, TextDirection, TransformationMatrix,
    WindowId,
};
use gedk_renderer::Renderer2D;

fn pixel_at(rgba: &[u8], w: u32, h: u32, lx: f32, ly: f32, scale: f32) -> [u8; 4] {
    let px = ((lx * scale).round() as i32).clamp(0, w as i32 - 1) as u32;
    let py = ((ly * scale).round() as i32).clamp(0, h as i32 - 1) as u32;
    let idx = ((py * w + px) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

fn main() {
    scene_gpu_primitives_render_accurately();
}

fn scene_gpu_primitives_render_accurately() {
    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Auto,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "scene-gpu-live".to_string(),
        width: 480,
        height: 360,
        resizable: false,
        ..Default::default()
    })
    .expect("init native display backend");

    let mut renderer = Renderer2D::new(&app).expect("create renderer");

    // Register a solid 24x24 monochrome icon mask (alpha=255 everywhere).
    let icon_id = renderer
        .register_monochrome_sprite(24, 24, &vec![255u8; 24 * 24])
        .expect("register monochrome sprite");

    // Register a bright green 32x32 polychrome RGBA image.
    let mut green_rgba = Vec::with_capacity(32 * 32 * 4);
    for _ in 0..(32 * 32) {
        green_rgba.extend_from_slice(&[20, 235, 60, 255]);
    }
    let img_id = renderer
        .register_rgba_image(32, 32, &green_rgba)
        .expect("register rgba image");

    // Load a Latin-only font if present and shape both Latin text and Japanese text (exercising
    // automatic system font fallback through TextServerAdvanced -> Scene -> Renderer2D readback).
    let mut text = app.text_engine();
    let latin_font = find_noto_font(NotoFont::Latin)
        .ok()
        .flatten()
        .and_then(|p| text.load_font_file(p).ok());
    let shaped_glyphs = latin_font
        .and_then(|fid| {
            text.shape_text("GPUI Scene", fid, 22, TextDirection::Ltr, Some("en"), None)
                .ok()
        })
        .and_then(|s| s.glyphs().ok());
    let has_cjk_system_font = !text
        .system_font_paths_for_text("Noto Sans", "日本語", Some("ja"), 400, 100, false)
        .unwrap_or_default()
        .is_empty();
    let fallback_cjk_glyphs = if has_cjk_system_font {
        latin_font
            .and_then(|fid| {
                text.shape_text("日本語", fid, 24, TextDirection::Ltr, Some("ja"), None)
                    .ok()
            })
            .and_then(|s| s.glyphs().ok())
    } else {
        None
    };

    let mut scene = Scene::new();

    // 1. Soft red shadow behind a card at (40, 40, 120, 80)
    scene.insert_shadow(
        Rect::new(40.0, 40.0, 120.0, 80.0),
        Corners::all(18.0),
        [1.0, 0.0, 0.0, 0.9],
        12.0,
    );

    // 2. Rounded blue card with 6px yellow border at (40, 40, 120, 80), radius 18px
    scene.insert_quad(
        Rect::new(40.0, 40.0, 120.0, 80.0),
        [0.1, 0.25, 0.95, 1.0],
        [0.98, 0.92, 0.1, 1.0],
        Corners::all(18.0),
        Edges::all(6.0),
    );

    // 3. Clipped magenta quad: quad spans x=[200..300], mask clips to x=[200..250]
    scene.with_content_mask(Rect::new(200.0, 40.0, 50.0, 80.0), |s| {
        s.insert_quad(
            Rect::new(200.0, 40.0, 100.0, 80.0),
            [0.95, 0.1, 0.85, 1.0],
            [0.0; 4],
            Corners::ZERO,
            Edges::ZERO,
        );
    });

    // 4. Solid cyan underline + wavy orange underline
    scene.insert_underline(
        Rect::new(40.0, 160.0, 140.0, 4.0),
        [0.0, 0.95, 0.95, 1.0],
        3.0,
        false,
    );
    scene.insert_underline(
        Rect::new(40.0, 184.0, 140.0, 10.0),
        [1.0, 0.5, 0.0, 1.0],
        2.5,
        true,
    );

    // 5. Monochrome icon sprite tinted bright purple at (210, 155, 24, 24)
    scene.insert_monochrome_sprite(
        Rect::new(210.0, 155.0, 24.0, 24.0),
        MonochromeSource::Sprite(icon_id),
        [0.7, 0.2, 0.98, 1.0],
    );

    // 6. Polychrome green RGBA image at (260, 150, 32, 32)
    scene.insert_polychrome_sprite(
        Rect::new(260.0, 150.0, 32.0, 32.0),
        PolychromeSource::Image(img_id),
        Corners::all(4.0),
        1.0,
        false,
    );

    // 7. Shaped text at (40, 250) and automatic CJK fallback text at (40, 315)
    if let Some(glyphs) = &shaped_glyphs {
        scene.insert_shaped_glyphs(glyphs, 40.0, 250.0, [1.0, 1.0, 1.0, 1.0]);
    }
    if let Some(cjk_glyphs) = &fallback_cjk_glyphs {
        assert!(
            !cjk_glyphs.is_empty() && cjk_glyphs.iter().all(|g| g.font_id.raw() != 0),
            "automatic CJK fallback shaping must produce valid non-zero fallback FontIds"
        );
        scene.insert_shaped_glyphs(cjk_glyphs, 40.0, 315.0, [1.0, 1.0, 0.2, 1.0]);
    }
    scene.finish();

    let frame = renderer
        .frame(&mut app, WindowId::PRIMARY, [0.02, 0.02, 0.04, 1.0])
        .expect("begin frame");
    let metrics = frame.metrics();
    let mut frame = frame;
    frame.draw_scene(&scene).expect("draw scene");
    let pixels = frame.finish_and_readback().expect("readback");

    let (pw, ph) = metrics.physical_size;
    let scale = metrics.scale_factor;

    // Verify rounded quad interior (blue)
    let interior = pixel_at(&pixels, pw, ph, 100.0, 80.0, scale);
    assert!(
        interior[2] > 200 && interior[0] < 60,
        "expected blue interior, got {interior:?}"
    );

    // Verify yellow border ring along top edge (y=43)
    let border_px = pixel_at(&pixels, pw, ph, 100.0, 43.0, scale);
    assert!(
        border_px[0] > 200 && border_px[1] > 180 && border_px[2] < 80,
        "expected yellow border, got {border_px:?}"
    );

    // Verify rounded corner outside radius (41, 41) is NOT blue/yellow (shows red shadow / dark bg)
    let corner_out = pixel_at(&pixels, pw, ph, 41.0, 41.0, scale);
    assert!(
        corner_out[2] < 80 && corner_out[1] < 80,
        "expected rounded corner outside card, got {corner_out:?}"
    );

    // Verify red drop shadow halo just outside card right edge (x=164, y=80)
    let halo = pixel_at(&pixels, pw, ph, 164.0, 80.0, scale);
    assert!(
        halo[0] > 40 && halo[0] > halo[2] + 20,
        "expected red shadow halo outside card, got {halo:?}"
    );

    // Verify ContentMask clipping: inside mask (225, 80) is magenta; outside mask (275, 80) is clear bg!
    let clip_in = pixel_at(&pixels, pw, ph, 225.0, 80.0, scale);
    let clip_out = pixel_at(&pixels, pw, ph, 275.0, 80.0, scale);
    assert!(
        clip_in[0] > 200 && clip_in[2] > 180,
        "expected magenta inside clip mask, got {clip_in:?}"
    );
    assert!(
        clip_out[0] < 20 && clip_out[1] < 20 && clip_out[2] < 25,
        "expected clear background outside clip mask, got {clip_out:?}"
    );

    // Verify solid cyan underline at (100, 162)
    let ul_solid = pixel_at(&pixels, pw, ph, 100.0, 162.0, scale);
    assert!(
        ul_solid[1] > 180 && ul_solid[2] > 180 && ul_solid[0] < 40,
        "expected cyan solid underline, got {ul_solid:?}"
    );

    // Verify wavy orange underline has lit orange pixels inside its rect [40..180, 184..194]
    let mut orange_hits = 0usize;
    for lx in (42..178).step_by(2) {
        for ly in 184..195 {
            let p = pixel_at(&pixels, pw, ph, lx as f32, ly as f32, scale);
            if p[0] > 150 && p[1] > 60 && p[2] < 40 {
                orange_hits += 1;
            }
        }
    }
    assert!(
        orange_hits > 20,
        "expected lit orange pixels for wavy underline, got {orange_hits}"
    );

    // Verify monochrome icon sprite tinted purple at (222, 167)
    let mono = pixel_at(&pixels, pw, ph, 222.0, 167.0, scale);
    assert!(
        mono[0] > 140 && mono[2] > 200 && mono[1] < 80,
        "expected purple monochrome sprite, got {mono:?}"
    );

    // Verify polychrome green RGBA image at (276, 166)
    let poly = pixel_at(&pixels, pw, ph, 276.0, 166.0, scale);
    assert!(
        poly[1] > 200 && poly[0] < 50,
        "expected green polychrome image, got {poly:?}"
    );

    // Verify automatic CJK fallback glyphs actually drew visible yellow pixels on GPU readback!
    if fallback_cjk_glyphs.is_some() {
        let mut cjk_hits = 0usize;
        for lx in 36..200 {
            for ly in 288..332 {
                let p = pixel_at(&pixels, pw, ph, lx as f32, ly as f32, scale);
                if p[0] > 120 && p[1] > 120 && p[2] < 80 {
                    cjk_hits += 1;
                }
            }
        }
        assert!(
            cjk_hits > 15,
            "expected lit yellow pixels from automatic Japanese fallback glyphs, got {cjk_hits}"
        );
    }

    // Verify unregister_monochrome_sprite invalidates its cached atlas tile so subsequent
    // draws referencing the unregistered SpriteId do not render stale atlas pixels.
    let unreg_sprite = renderer
        .register_monochrome_sprite(24, 24, &vec![255u8; 24 * 24])
        .expect("register removable monochrome sprite");
    let mut unreg_scene = Scene::new();
    unreg_scene.insert_monochrome_sprite(
        Rect::new(40.0, 40.0, 48.0, 48.0),
        MonochromeSource::Sprite(unreg_sprite),
        [1.0, 0.0, 0.0, 1.0],
    );
    unreg_scene.finish();

    let mut frame_before = renderer
        .frame(&mut app, WindowId::PRIMARY, [0.05, 0.05, 0.08, 1.0])
        .expect("begin frame before unregister_monochrome_sprite");
    let unreg_metrics = frame_before.metrics();
    frame_before
        .draw_scene(&unreg_scene)
        .expect("draw monochrome sprite before unregister");
    let rgba_before = frame_before
        .finish_and_readback()
        .expect("readback before unregister");
    let px_before = pixel_at(
        &rgba_before,
        unreg_metrics.physical_size.0,
        unreg_metrics.physical_size.1,
        64.0,
        64.0,
        unreg_metrics.scale_factor,
    );
    assert!(
        px_before[0] >= 240 && px_before[1] <= 20,
        "expected bright red sprite pixel before unregister, got {px_before:?}"
    );

    renderer.unregister_monochrome_sprite(unreg_sprite);
    let mut frame_after = renderer
        .frame(&mut app, WindowId::PRIMARY, [0.05, 0.05, 0.08, 1.0])
        .expect("begin frame after unregister_monochrome_sprite");
    frame_after
        .draw_scene(&unreg_scene)
        .expect("draw scene after unregister_monochrome_sprite");
    let rgba_after = frame_after
        .finish_and_readback()
        .expect("readback after unregister");
    let px_after = pixel_at(
        &rgba_after,
        unreg_metrics.physical_size.0,
        unreg_metrics.physical_size.1,
        64.0,
        64.0,
        unreg_metrics.scale_factor,
    );
    assert!(
        px_after[0] <= 25 && px_after[1] <= 25 && px_after[2] <= 35,
        "unregistered monochrome sprite must not continue drawing from stale atlas cache, got {px_after:?}"
    );

    // Verify upgraded GPUI rendering primitives on live GPU:
    // 1. Linear gradient quad (red -> blue horizontally) with dashed green border
    // 2. Inset 2D Gaussian/SDF shadow clipped to a rounded box
    // 3. Analytically anti-aliased thin diagonal stroke (1px width with partial-alpha AA edge)
    // 4. GPU Slug quadratic curve tile (curved filled region via GL_RGBA32F curve texture)
    // 5. Rotated monochrome sprite via TransformationMatrix
    let mut adv_scene = Scene::new();
    adv_scene.insert_quad_ex(
        Rect::new(20.0, 20.0, 120.0, 60.0),
        QuadBackground::LinearGradient {
            angle_deg: 90.0,
            color_space: GradientColorSpace::Srgb,
            stops: [
                GradientStop {
                    color: [1.0, 0.0, 0.0, 1.0],
                    percentage: 0.0,
                },
                GradientStop {
                    color: [0.0, 0.0, 1.0, 1.0],
                    percentage: 1.0,
                },
            ],
        },
        [0.0, 1.0, 0.0, 1.0],
        Corners::all(8.0),
        Edges::all(4.0),
        BorderStyle::Dashed,
    );
    adv_scene.insert_quad(
        Rect::new(160.0, 20.0, 100.0, 60.0),
        [0.95, 0.95, 0.95, 1.0],
        [0.0; 4],
        Corners::all(10.0),
        Edges::ZERO,
    );
    adv_scene.insert_shadow_ex(
        Rect::new(160.0, 20.0, 100.0, 60.0),
        Corners::all(10.0),
        Rect::new(164.0, 24.0, 92.0, 52.0),
        Corners::all(6.0),
        [0.0, 0.0, 0.0, 0.85],
        8.0,
        true,
    );
    // Analytical AA thin 1.0px diagonal stroke from (20, 110) to (120, 170)
    let dx = 100.0_f32;
    let dy = 60.0_f32;
    let len = dx.hypot(dy);
    let nx = -dy / len;
    let ny = dx / len;
    let hw = 0.5_f32;
    let outer = hw + 0.75;
    let v0 = PathVertex::aa_stroke(20.0 - nx * outer, 110.0 - ny * outer, -outer, hw);
    let v1 = PathVertex::aa_stroke(20.0 + nx * outer, 110.0 + ny * outer, outer, hw);
    let v2 = PathVertex::aa_stroke(120.0 + nx * outer, 170.0 + ny * outer, outer, hw);
    let v3 = PathVertex::aa_stroke(120.0 - nx * outer, 170.0 - ny * outer, -outer, hw);
    adv_scene.insert_path_triangles(&[v0, v1, v2, v0, v2, v3], [1.0, 1.0, 1.0, 1.0]);

    // GPU Slug PathTile: closed square [200..260, 110..170] in physical pixels (sorted by min_x)
    let sc = metrics.scale_factor;
    let (tx0, ty0, tx1, ty1) = (200.0 * sc, 110.0 * sc, 260.0 * sc, 170.0 * sc);
    let slug_curves = [
        // Left edge: (tx0, ty0) -> (tx0, ty1), sign = +1
        PathCurve {
            p0: [tx0, ty0],
            p1: [tx0, ty1],
            a: [0.0, 0.0],
            b: [0.0, ty1 - ty0],
            sign: 1.0,
        },
        // Top edge: (tx0, ty0) -> (tx1, ty0), sign = -1
        PathCurve {
            p0: [tx0, ty0],
            p1: [tx1, ty0],
            a: [0.0, 0.0],
            b: [tx1 - tx0, 0.0],
            sign: -1.0,
        },
        // Bottom edge: (tx0, ty1) -> (tx1, ty1), sign = +1
        PathCurve {
            p0: [tx0, ty1],
            p1: [tx1, ty1],
            a: [0.0, 0.0],
            b: [tx1 - tx0, 0.0],
            sign: 1.0,
        },
        // Right edge: (tx1, ty0) -> (tx1, ty1), sign = -1
        PathCurve {
            p0: [tx1, ty0],
            p1: [tx1, ty1],
            a: [0.0, 0.0],
            b: [0.0, ty1 - ty0],
            sign: -1.0,
        },
    ];
    let slug_tiles = [PathTile {
        paint_index: 0,
        curve_start: 0,
        curve_count: 4,
        backdrop: 0,
        top_left: [tx0 - 1.0, ty0 - 1.0],
        bottom_right: [tx1 + 1.0, ty1 + 1.0],
        reference: [tx0 - 1.0, ty0 - 1.0],
        curves_top_left: [tx0 - 1.0, ty0 - 1.0],
        curves_bottom_right: [tx1 + 1.0, ty1 + 1.0],
    }];
    adv_scene.insert_path_tiles(
        Rect::new(tx0, ty0, tx1 - tx0, ty1 - ty0),
        Rect::new(0.0, 0.0, pw as f32, ph as f32),
        QuadBackground::Solid([0.1, 0.9, 0.35, 1.0]),
        false,
        &slug_curves,
        &slug_tiles,
    );

    // Rotated monochrome sprite via TransformationMatrix
    adv_scene.insert_monochrome_sprite_ex(
        Rect::new(300.0, 110.0, 24.0, 24.0),
        MonochromeSource::Sprite(icon_id),
        [0.95, 0.75, 0.1, 1.0],
        1.0,
        TransformationMatrix::rotate_around(312.0, 122.0, std::f32::consts::FRAC_PI_4),
        false,
        false,
        None,
    );
    adv_scene.finish();

    let mut adv_frame = renderer
        .frame(&mut app, WindowId::PRIMARY, [0.0, 0.0, 0.0, 1.0])
        .expect("begin advanced frame");
    let adv_metrics = adv_frame.metrics();
    adv_frame
        .draw_scene(&adv_scene)
        .expect("draw advanced scene");
    let adv_pixels = adv_frame.finish_and_readback().expect("readback advanced");
    let (apw, aph) = adv_metrics.physical_size;
    let ascale = adv_metrics.scale_factor;

    // Gradient: left side red-dominant, right side blue-dominant
    let grad_left = pixel_at(&adv_pixels, apw, aph, 32.0, 50.0, ascale);
    let grad_right = pixel_at(&adv_pixels, apw, aph, 128.0, 50.0, ascale);
    assert!(
        grad_left[0] > grad_left[2] + 80 && grad_right[2] > grad_right[0] + 80,
        "expected red->blue gradient, got left={grad_left:?} right={grad_right:?}"
    );

    // Inset shadow: inner rim near edge is darker than card center, and outside card is black
    let inset_rim = pixel_at(&adv_pixels, apw, aph, 162.0, 50.0, ascale);
    let inset_center = pixel_at(&adv_pixels, apw, aph, 210.0, 50.0, ascale);
    let inset_outside = pixel_at(&adv_pixels, apw, aph, 154.0, 50.0, ascale);
    assert!(
        inset_rim[0] < inset_center[0].saturating_sub(20),
        "expected inset shadow rim darker than center: rim={inset_rim:?} center={inset_center:?}"
    );
    assert!(
        inset_outside[0] < 10 && inset_outside[1] < 10 && inset_outside[2] < 10,
        "inset shadow must stay clipped inside element bounds, got outside={inset_outside:?}"
    );

    // AA diagonal thin stroke: must contain both bright stroke pixels and intermediate AA fringe pixels
    let mut aa_mid_count = 0usize;
    let mut aa_bright_count = 0usize;
    for y in 105..175 {
        for x in 15..125 {
            let p = pixel_at(&adv_pixels, apw, aph, x as f32, y as f32, ascale);
            if p[0] > 180 {
                aa_bright_count += 1;
            } else if p[0] > 20 && p[0] < 180 {
                aa_mid_count += 1;
            }
        }
    }
    assert!(
        aa_bright_count > 30 && aa_mid_count > 30,
        "expected smooth AA thin stroke with bright ({aa_bright_count}) and partial-alpha ({aa_mid_count}) pixels"
    );

    // GPU Slug PathTile interior should be green and exterior black
    let slug_inside = pixel_at(&adv_pixels, apw, aph, 230.0, 140.0, ascale);
    let slug_outside = pixel_at(&adv_pixels, apw, aph, 190.0, 140.0, ascale);
    assert!(
        slug_inside[1] > 180 && slug_inside[0] < 60,
        "expected green GPU Slug PathTile interior, got {slug_inside:?}"
    );
    assert!(
        slug_outside[1] < 15,
        "expected black exterior around Slug PathTile, got {slug_outside:?}"
    );

    // Rotated monochrome sprite center should be gold
    let rot_center = pixel_at(&adv_pixels, apw, aph, 312.0, 122.0, ascale);
    assert!(
        rot_center[0] > 180 && rot_center[1] > 140 && rot_center[2] < 60,
        "expected gold rotated monochrome sprite, got {rot_center:?}"
    );

    // Verify Linux open_url spawns xdg-open without leaving an unreaped zombie while app stays alive.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        let tmp_dir = std::env::temp_dir().join(format!("gp-open-url-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).expect("create tmp dir");
        let marker = tmp_dir.join("invoked.txt");
        let script = tmp_dir.join("xdg-open");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s %s\\n' \"$$\" \"$1\" > \"{}\"\n",
                marker.display()
            ),
        )
        .expect("write fake xdg-open");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake xdg-open");

        let orig_path = std::env::var_os("PATH");
        let mut new_path = std::ffi::OsString::from(&tmp_dir);
        if let Some(ref p) = orig_path {
            new_path.push(":");
            new_path.push(p);
        }
        // SAFETY: single-threaded integration test restores PATH before returning.
        unsafe { std::env::set_var("PATH", &new_path) };
        let open_res = app.open_url("https://example.invalid/gp-reap-check");
        match orig_path {
            Some(p) => unsafe { std::env::set_var("PATH", p) },
            None => unsafe { std::env::remove_var("PATH") },
        }
        open_res.expect("open_url with controlled launcher");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut child_pid: Option<u32> = None;
        let mut recorded_url = String::new();
        while std::time::Instant::now() < deadline {
            if let Ok(content) = std::fs::read_to_string(&marker)
                && let Some((pid_s, url_s)) = content.trim().split_once(' ')
                && let Ok(pid) = pid_s.parse::<u32>()
            {
                child_pid = Some(pid);
                recorded_url = url_s.to_string();
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let pid = child_pid.expect("controlled xdg-open launcher did not execute");
        assert_eq!(recorded_url, "https://example.invalid/gp-reap-check");

        // Wait briefly for the async reaper thread to reap the exited launcher and verify no zombie.
        let stat_path = format!("/proc/{pid}/stat");
        let reap_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut reaped = false;
        while std::time::Instant::now() < reap_deadline {
            match std::fs::read_to_string(&stat_path) {
                Err(_) => {
                    reaped = true;
                    break;
                }
                Ok(stat) => {
                    let state = stat
                        .rsplit_once(')')
                        .and_then(|(_, rest)| rest.trim_start().chars().next());
                    if state != Some('Z') && state != Some('X') {
                        // Process still running (unlikely) or PID reused.
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    } else {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                }
            }
        }
        let _ = std::fs::remove_dir_all(&tmp_dir);
        assert!(
            reaped,
            "xdg-open child pid {pid} remained unreaped (zombie) while app was alive"
        );
    }

    // 14. Alternating two Renderer2D instances on the same PlatformApp + WindowId::PRIMARY must
    //     never observe stale per-renderer cached glClearColor / glViewport state.
    {
        let mut renderer_b = Renderer2D::new(&app).expect("create second renderer");
        let red = [1.0, 0.0, 0.0, 1.0];
        let blue = [0.0, 0.0, 1.0, 1.0];
        let red_ref = renderer
            .frame(&mut app, WindowId::PRIMARY, red)
            .expect("red ref frame")
            .finish_and_readback()
            .expect("red ref readback");
        let blue_ref = renderer_b
            .frame(&mut app, WindowId::PRIMARY, blue)
            .expect("blue ref frame")
            .finish_and_readback()
            .expect("blue ref readback");
        let red_after = renderer
            .frame(&mut app, WindowId::PRIMARY, red)
            .expect("red after alternating frame")
            .finish_and_readback()
            .expect("red after alternating readback");
        assert!(!red_ref.is_empty());
        assert_eq!(&red_ref[..4], &[255, 0, 0, 255]);
        assert_eq!(&blue_ref[..4], &[0, 0, 255, 255]);
        assert_eq!(
            red_ref, red_after,
            "alternating Renderer2D instances corrupted glClearColor on shared GL context"
        );

        // 15. Frame::draw_stream must invalidate cached clear color even when the callback returns
        //     Err after initializing/clearing an empty RGBA image texture.
        {
            let mut frame = renderer
                .frame(&mut app, WindowId::PRIMARY, red)
                .expect("stream error frame");
            let err = frame.draw_stream(|stream| {
                let empty_img = stream.register_empty_rgba_image(8, 8)?;
                let sprite = Rect::new(0.0, 0.0, 8.0, 8.0);
                stream.push_polychrome_image_sprite(
                    empty_img,
                    sprite,
                    sprite,
                    None,
                    Corners::ZERO,
                    1.0,
                    false,
                )?;
                Err(PlatformError::InvalidArgument(
                    "deliberate stream callback error after texture clear".into(),
                ))
            });
            assert!(matches!(err, Err(PlatformError::InvalidArgument(_))));
        }
        let recovered = renderer
            .frame(&mut app, WindowId::PRIMARY, red)
            .expect("recovered red frame")
            .finish_and_readback()
            .expect("recovered red readback");
        assert_eq!(
            red_ref, recovered,
            "Frame::draw_stream callback error left stale glClearColor cached"
        );

        // 16. External raw GL state mutations via public `PlatformApp::make_current` /
        //     `gl_proc_address` (glClearColor, glViewport, glDisable(GL_BLEND)) must not leak into
        //     the next `Renderer2D::frame`. Only applies when OpenGL is the active renderer.
        if !app.has_metal_renderer() {
            let mut blend_scene = Scene::new();
            blend_scene.insert_quad(
                Rect::new(16.0, 16.0, 32.0, 32.0),
                [0.0, 1.0, 0.0, 0.5],
                [0.0; 4],
                Corners::ZERO,
                Edges::ZERO,
            );
            let blended_ref = {
                let mut frame = renderer
                    .frame(&mut app, WindowId::PRIMARY, red)
                    .expect("blended ref frame");
                frame.draw_scene(&blend_scene).expect("draw blended ref");
                frame.finish_and_readback().expect("blended ref readback")
            };

            app.make_current(WindowId::PRIMARY)
                .expect("make_current for raw GL mutation");
            let gl_clear_color_ptr = app.gl_proc_address("glClearColor");
            let gl_viewport_ptr = app.gl_proc_address("glViewport");
            let gl_disable_ptr = app.gl_proc_address("glDisable");
            assert!(!gl_clear_color_ptr.is_null());
            assert!(!gl_viewport_ptr.is_null());
            assert!(!gl_disable_ptr.is_null());
            unsafe {
                let gl_clear_color: unsafe extern "C" fn(f32, f32, f32, f32) =
                    std::mem::transmute(gl_clear_color_ptr);
                let gl_viewport: unsafe extern "C" fn(i32, i32, i32, i32) =
                    std::mem::transmute(gl_viewport_ptr);
                let gl_disable: unsafe extern "C" fn(u32) = std::mem::transmute(gl_disable_ptr);
                gl_clear_color(0.0, 0.0, 1.0, 1.0);
                gl_viewport(0, 0, 1, 1);
                gl_disable(0x0BE2); // GL_BLEND
            }

            let after_raw_red = renderer
                .frame(&mut app, WindowId::PRIMARY, red)
                .expect("red frame after raw GL mutation")
                .finish_and_readback()
                .expect("red readback after raw GL mutation");
            assert_eq!(
                red_ref, after_raw_red,
                "external raw glClearColor/glViewport leaked into next Renderer2D::frame"
            );

            let after_raw_blended = {
                let mut frame = renderer
                    .frame(&mut app, WindowId::PRIMARY, red)
                    .expect("blended frame after raw GL mutation");
                frame
                    .draw_scene(&blend_scene)
                    .expect("draw blended after raw GL mutation");
                frame
                    .finish_and_readback()
                    .expect("blended readback after raw GL mutation")
            };
            assert_eq!(
                blended_ref, after_raw_blended,
                "external raw glDisable(GL_BLEND)/glViewport leaked into next Renderer2D::frame"
            );
        }
    }
    #[cfg(target_os = "linux")]
    {
        // Interleave the default window context with the independent Rust Core
        // context. Texture cleanup must rebind the window context without C++.
        use gedk_platform::gl_linux::Export;
        use gedk_renderer::OffscreenGlRenderer;
        let mut offscreen =
            OffscreenGlRenderer::new().expect("Rust Core context alongside native window");
        let pixels = offscreen
            .render_scene_to_rgba(&Scene::new(), 3, 2, 1.0, [1.0, 0.0, 0.0, 1.0])
            .unwrap();
        assert_eq!(pixels, [255, 0, 0, 255].repeat(6));
        let Export::Shm(shm) = offscreen.export_frame(|_| false).unwrap() else {
            panic!("SHM export");
        };
        let mut bytes = vec![0; shm.len];
        use std::os::unix::fs::FileExt;
        std::fs::File::from(shm.fd)
            .read_exact_at(&mut bytes, 0)
            .unwrap();
        assert_eq!(bytes, [0, 0, 255, 255].repeat(6));
        let mut fresh_renderer = Renderer2D::new(&app).unwrap();
        let window_pixels = fresh_renderer
            .frame(&mut app, WindowId::PRIMARY, [0.0, 1.0, 0.0, 1.0])
            .unwrap()
            .finish_and_readback()
            .unwrap();
        assert_eq!(&window_pixels[..4], &[0, 255, 0, 255]);
        let binding = unsafe { gedk_platform::gl_linux::Binding::capture().unwrap() };
        assert_eq!(
            binding.client_api(),
            0x30A2, // EGL_OPENGL_API (Core 3.3)
            "the pure-Rust Linux window context uses OpenGL 3.3 Core regardless of eglQueryAPI"
        );
        let egl = unsafe { libloading::Library::new("libEGL.so.1").unwrap() };
        let current_surface = unsafe {
            egl.get::<unsafe extern "C" fn(u32) -> *mut std::ffi::c_void>(b"eglGetCurrentSurface")
                .unwrap()
        };
        let window_surface = unsafe { current_surface(0x3059) };
        renderer.unregister_rgba_image(img_id);
        assert_eq!(
            unsafe { current_surface(0x3059) },
            window_surface,
            "texture cleanup must keep a live window surface current"
        );

        offscreen
            .render_scene(&Scene::new(), 3, 2, 1.0, [0.0, 0.0, 1.0, 1.0])
            .unwrap();
        drop(fresh_renderer); // Rebind the default context while Core is current.
        assert_eq!(
            offscreen
                .render_scene_to_rgba(&Scene::new(), 3, 2, 1.0, [1.0, 0.0, 0.0, 1.0])
                .unwrap(),
            pixels
        );

        // Verify P5 GPU-resident compute-culled scrolled replay preserves exact 0-byte RGBA8
        // painter's order across overlapping semi-transparent quads and matches CPU fallback.
        let build_scrolled_scene = |ox: f32, oy: f32| -> Scene {
            let mut s = Scene::new();
            for idx in 0..512usize {
                let col = (idx % 32) as f32;
                let row = (idx / 32) as f32;
                let bx = col * 18.0 + if (idx & 1) != 0 { 6.0 } else { 0.0 } + ox;
                let by = row * 16.0 + if (idx & 2) != 0 { 5.0 } else { 0.0 } + oy;
                s.insert_quad(
                    Rect::new(bx, by, 16.0, 14.0),
                    [
                        (40 + (idx * 23) % 200) as f32 / 256.0,
                        (50 + (idx * 37) % 190) as f32 / 256.0,
                        (80 + (idx * 19) % 160) as f32 / 256.0,
                        0.65,
                    ],
                    [0.0; 4],
                    Corners::all(3.0),
                    Edges::ZERO,
                );
            }
            s
        };
        let scroll_off = [-43.5f32, -27.25f32];
        let base_scroll = build_scrolled_scene(0.0, 0.0);
        let shifted_scroll = build_scrolled_scene(scroll_off[0], scroll_off[1]);
        let clear_scroll = [0.05, 0.06, 0.08, 1.0];
        let ref_rgba = offscreen
            .render_scene_to_rgba(&shifted_scroll, 256, 192, 1.0, clear_scroll)
            .expect("reference shifted render");
        offscreen.set_gpu_cull_threshold(usize::MAX);
        let cpu_scrolled = offscreen
            .render_scene_scrolled_to_rgba(&base_scroll, 256, 192, 1.0, scroll_off, clear_scroll)
            .expect("cpu scrolled fallback");
        assert_eq!(ref_rgba, cpu_scrolled, "CPU scrolled fallback parity");
        if offscreen.has_gpu_compute_cull() {
            offscreen.set_gpu_cull_threshold(0);
            let gpu_scrolled = offscreen
                .render_scene_scrolled_to_rgba(
                    &base_scroll,
                    256,
                    192,
                    1.0,
                    scroll_off,
                    clear_scroll,
                )
                .expect("GPU compute scrolled render");
            assert_eq!(
                ref_rgba, gpu_scrolled,
                "P5 GPU compute frustum cull painter's-order parity"
            );
            let replay_stats = offscreen
                .render_scene_scrolled(
                    &base_scroll,
                    256,
                    192,
                    1.0,
                    [scroll_off[0] - 4.0, scroll_off[1] - 2.0],
                    clear_scroll,
                )
                .expect("GPU compute scrolled replay");
            assert_eq!(
                replay_stats.instance_bytes, 0,
                "P5 GPU compute replay must upload 0 instance bytes"
            );

            // S5(1): fractional scroll on a text scene must NOT hit the GPU retained cache
            // populated at [0.0, 0.0], and must match shifting the glyphs by +0.5 px bit-for-bit.
            let mut text_engine = app.text_engine();
            if let Ok(Some(font_path)) = gedk_platform::testing::find_noto_font(
                gedk_platform::testing::NotoFont::Latin,
            ) && let Ok(font_id) = text_engine.load_font_file(&font_path)
                && let Ok(shaped) = text_engine.shape_text(
                    "Abcdefg0123456789",
                    font_id,
                    16,
                    gedk_platform::TextDirection::Ltr,
                    Some("en"),
                    None,
                )
                && let Ok(glyphs) = shaped.glyphs()
            {
                let build_text_scene = |dx: f32| {
                    let mut s = Scene::new();
                    for row in 0..8 {
                        let y = 24.0 + row as f32 * 20.0;
                        let mut x = 10.0 + dx;
                        for g in &glyphs {
                            if g.glyph_index != 0 {
                                s.insert_monochrome_sprite(
                                    Rect::new(x + g.x_off, y + g.y_off, 0.0, 0.0),
                                    gedk_platform::MonochromeSource::Glyph {
                                        font_id: g.font_id,
                                        font_size: 16,
                                        glyph_index: g.glyph_index,
                                        apply_glyph_bearing: true,
                                    },
                                    [0.92, 0.94, 0.98, 1.0],
                                );
                            }
                            x += g.advance;
                        }
                    }
                    s.finish();
                    s
                };
                let base_text = build_text_scene(0.0);
                let shifted_text = build_text_scene(0.5);
                let clear_t = [0.08, 0.09, 0.11, 1.0];
                // Populate GPU retained cache at [0.0, 0.0] (threshold = 0).
                offscreen.set_gpu_cull_threshold(0);
                offscreen
                    .render_scene_with_text_scrolled(
                        &base_text,
                        &text_engine,
                        256,
                        192,
                        1.0,
                        [0.0, 0.0],
                        clear_t,
                    )
                    .expect("populate retained text cache at [0, 0]");
                // Now render at fractional scroll [0.5, 0.0] and compare against +0.5px shifted scene.
                let frac_rgba = offscreen
                    .render_scene_with_text_scrolled_to_rgba(
                        &base_text,
                        &text_engine,
                        256,
                        192,
                        1.0,
                        [0.5, 0.0],
                        clear_t,
                    )
                    .expect("render fractional-scrolled text");
                let ref_rgba = offscreen
                    .render_scene_with_text_to_rgba(
                        &shifted_text,
                        &text_engine,
                        256,
                        192,
                        1.0,
                        clear_t,
                    )
                    .expect("reference +0.5px shifted text");
                assert_eq!(
                    frac_rgba, ref_rgba,
                    "fractional-scrolled text must bypass retained GPU cache and match +0.5px subpixel phase bit-for-bit"
                );

                // S3(b): at fractional HiDPI scale 1.25x, logical scroll [1.0, 0.0] is 1.25
                // physical pixels and must bypass the retained GPU cache so subpixel glyph
                // phasing matches shifting the glyphs by +1.0 logical px bit-for-bit.
                let shifted_1px_text = build_text_scene(1.0);
                offscreen.set_gpu_cull_threshold(0);
                offscreen
                    .render_scene_with_text_scrolled(
                        &base_text,
                        &text_engine,
                        256,
                        192,
                        1.25,
                        [0.0, 0.0],
                        clear_t,
                    )
                    .expect("populate 1.25x retained text cache at [0, 0]");
                let hidpi_scroll_rgba = offscreen
                    .render_scene_with_text_scrolled_to_rgba(
                        &base_text,
                        &text_engine,
                        256,
                        192,
                        1.25,
                        [1.0, 0.0],
                        clear_t,
                    )
                    .expect("render 1.25x [1.0, 0.0] scrolled text");
                let hidpi_ref_rgba = offscreen
                    .render_scene_with_text_to_rgba(
                        &shifted_1px_text,
                        &text_engine,
                        256,
                        192,
                        1.25,
                        clear_t,
                    )
                    .expect("reference 1.25x +1.0px shifted text");
                assert_eq!(
                    hidpi_scroll_rgba, hidpi_ref_rgba,
                    "1.25x [1.0, 0.0] scrolled text must check physical pixel alignment and match +1.0px shifted text bit-for-bit"
                );

                // S3(a): mid-scene glyph atlas eviction while want_gpu_retained is active must
                // abort the unculled retained encode and re-encode with scroll_offset preserved.
                let build_evicting_text_scene = |dy: f32| {
                    let mut s = Scene::new();
                    let mut row = 0usize;
                    for size in (72u32..=196).step_by(4) {
                        for g in &glyphs {
                            if g.glyph_index != 0 {
                                let y = 240.0 + (row % 3) as f32 * 40.0 + dy;
                                let x = 8.0 + ((row / 3) % 4) as f32 * 56.0;
                                // First batch sits at y = 240..320 (visible after scroll [0, -200]),
                                // later huge-font glyphs overflow the 1024x1024 offscreen atlas.
                                let gy = if row < 8 {
                                    y
                                } else {
                                    800.0 + row as f32 * 2.0 + dy
                                };
                                s.insert_monochrome_sprite(
                                    Rect::new(x, gy, 0.0, 0.0),
                                    gedk_platform::MonochromeSource::Glyph {
                                        font_id: g.font_id,
                                        font_size: size,
                                        glyph_index: g.glyph_index,
                                        apply_glyph_bearing: true,
                                    },
                                    [0.9, 0.85, 0.7, 1.0],
                                );
                                row += 1;
                            }
                        }
                    }
                    s.finish();
                    s
                };
                let mut evict_offscreen =
                    OffscreenGlRenderer::new().expect("fresh offscreen for eviction scroll test");
                evict_offscreen.set_gpu_cull_threshold(0);
                let evict_base = build_evicting_text_scene(0.0);
                let evict_shifted = build_evicting_text_scene(-200.0);
                let evict_scrolled_rgba = evict_offscreen
                    .render_scene_with_text_scrolled_to_rgba(
                        &evict_base,
                        &text_engine,
                        256,
                        192,
                        1.0,
                        [0.0, -200.0],
                        clear_t,
                    )
                    .expect("evicting scrolled text render");
                let evict_ref_rgba = evict_offscreen
                    .render_scene_with_text_to_rgba(
                        &evict_shifted,
                        &text_engine,
                        256,
                        192,
                        1.0,
                        clear_t,
                    )
                    .expect("evicting shifted text reference");
                assert_eq!(
                    evict_scrolled_rgba, evict_ref_rgba,
                    "mid-scene glyph eviction during retained scroll must preserve scroll_offset bit-for-bit"
                );
                assert!(
                    evict_scrolled_rgba
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|px| px[0] > 40 || px[1] > 40 || px[2] > 40),
                    "evicting scrolled text render must draw visible glyphs at y - 200"
                );
            }
        }

        // S1: 0-curve solid interior PathTile on a fresh OffscreenGlRenderer (curve_ssbo == 0)
        // must render green rather than blank.
        {
            let mut pt_offscreen =
                OffscreenGlRenderer::new().expect("fresh offscreen for 0-curve PathTile test");
            let mut s = Scene::new();
            let tile = gedk_platform::PathTile {
                top_left: [16.0, 16.0],
                bottom_right: [48.0, 48.0],
                reference: [16.0, 16.0],
                curves_top_left: [16.0, 16.0],
                curves_bottom_right: [48.0, 48.0],
                curve_start: 0,
                curve_count: 0,
                backdrop: 1,
                paint_index: 0,
            };
            s.insert_path_tiles(
                Rect::new(16.0, 16.0, 32.0, 32.0),
                Rect::new(0.0, 0.0, 64.0, 64.0),
                gedk_platform::QuadBackground::Solid([0.0, 1.0, 0.0, 1.0]),
                false,
                &[],
                &[tile],
            );
            let rgba = pt_offscreen
                .render_scene_to_rgba(&s, 64, 64, 1.0, [0.0, 0.0, 0.0, 1.0])
                .expect("0-curve PathTile render");
            let center = (32 * 64 + 32) * 4;
            assert_eq!(
                &rgba[center..center + 4],
                &[0, 255, 0, 255],
                "0-curve solid interior PathTile must fill center pixel green on GL 4.4+"
            );
        }

        // S3(c): render_scene_scrolled_to_rgba must translate PathTiles and their PathCurves
        // alongside quads.
        {
            let build_pt_scene = |dx: f32, dy: f32| {
                let mut s = Scene::new();
                s.insert_quad(
                    Rect::new(8.0 + dx, 8.0 + dy, 24.0, 24.0),
                    [0.9, 0.2, 0.3, 1.0],
                    [0.0; 4],
                    Corners::ZERO,
                    Edges::ZERO,
                );
                // Right-triangle diagonal curve from (20, 20) to (60, 60) with backdrop = 1.
                let p0 = [20.0 + dx, 20.0 + dy];
                let p1 = [60.0 + dx, 60.0 + dy];
                let curve = gedk_platform::PathCurve {
                    p0,
                    p1,
                    a: [0.0, 0.0],
                    b: [40.0, 40.0],
                    sign: 1.0,
                };
                let tile = gedk_platform::PathTile {
                    top_left: [20.0 + dx, 20.0 + dy],
                    bottom_right: [60.0 + dx, 60.0 + dy],
                    reference: [20.0 + dx, 20.0 + dy],
                    curves_top_left: [20.0 + dx, 20.0 + dy],
                    curves_bottom_right: [60.0 + dx, 60.0 + dy],
                    curve_start: 0,
                    curve_count: 1,
                    backdrop: 1,
                    paint_index: 0,
                };
                s.insert_path_tiles(
                    Rect::new(20.0 + dx, 20.0 + dy, 40.0, 40.0),
                    Rect::new(0.0, 0.0, 128.0, 128.0),
                    gedk_platform::QuadBackground::Solid([0.1, 0.8, 0.4, 1.0]),
                    false,
                    &[curve],
                    &[tile],
                );
                s
            };
            let base_pt = build_pt_scene(0.0, 0.0);
            let shifted_pt = build_pt_scene(20.0, 10.0);
            let clear_pt = [0.05, 0.05, 0.07, 1.0];
            let scrolled_pt_rgba = offscreen
                .render_scene_scrolled_to_rgba(&base_pt, 128, 128, 1.0, [20.0, 10.0], clear_pt)
                .expect("scrolled PathTile render");
            let ref_pt_rgba = offscreen
                .render_scene_to_rgba(&shifted_pt, 128, 128, 1.0, clear_pt)
                .expect("reference shifted PathTile render");
            assert_eq!(
                scrolled_pt_rgba, ref_pt_rgba,
                "scrolled PathTile + curves must match shifted scene bit-for-bit"
            );
            // Sample inside the shifted PathTile [40..80, 30..70] (below diagonal) to confirm green fill.
            let sample = (55 * 128 + 45) * 4;
            assert!(
                scrolled_pt_rgba[sample + 1] > 180,
                "scrolled PathTile must actually paint green inside shifted tile bounds"
            );
        }
    }
}
