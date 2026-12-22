//! Per-font shaping options: a position in a variable font's design space, and linear metrics.

use gedk_platform::testing::{NotoFont, load_noto_font_bytes};
use gedk_platform::{
    AccessibilityMode, Backend, FontId, PlatformApp, PlatformConfig, TextDirection, TextEngine,
};

fn headless() -> PlatformApp {
    PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "font_instances_test".to_string(),
        width: 200,
        height: 100,
        resizable: false,
        ..Default::default()
    })
    .expect("headless PlatformApp init")
}

fn advances(text: &TextEngine, font: FontId, size: u32, sample: &str) -> Vec<f32> {
    let shaped = text
        .shape_text(sample, font, size, TextDirection::Ltr, Some("en"), None)
        .expect("shape");
    shaped
        .glyphs()
        .expect("glyphs")
        .iter()
        .map(|g| g.advance)
        .collect()
}

/// Big-endian `u16` at `offset` of the named sfnt table.
fn table_u16(bytes: &[u8], tag: &[u8; 4], offset: usize) -> Option<u16> {
    let tables = u16::from_be_bytes([bytes[4], bytes[5]]) as usize;
    (0..tables).find_map(|i| {
        let rec = 12 + i * 16;
        (&bytes[rec..rec + 4] == tag).then(|| {
            let at =
                u32::from_be_bytes(bytes[rec + 8..rec + 12].try_into().unwrap()) as usize + offset;
            u16::from_be_bytes([bytes[at], bytes[at + 1]])
        })
    })
}

// One test: a process holds a single `PlatformApp`.
#[test]
fn per_font_shaping_options() {
    let app = headless();
    let mut text = app.text_engine();
    let bytes = load_noto_font_bytes(NotoFont::Latin).expect("read latin font");
    linear_metrics_keep_fractional_advances_at_every_size(&mut text, &bytes);
    variations_move_a_variable_font_along_its_axes(&mut text, &bytes);
    a_size_scale_stands_for_a_fractional_size(&mut text, &bytes);
    subpixel_positioning_draws_each_quarter_pixel_phase(&mut text, &bytes);
    cached_font_bytes_deduplicate_and_evict_on_free_or_mutation(&mut text, &bytes);
}

fn subpixel_positioning_draws_each_quarter_pixel_phase(text: &mut TextEngine, bytes: &[u8]) {
    let font = text.load_font_bytes(bytes).expect("load font");
    let glyph = glyph_of(text, font);
    let phase = |text: &TextEngine, quarter: i32| {
        let image = text
            .rasterize_glyph(font, 32, glyph | (quarter << 27))
            .expect("rasterize")
            .expect("bitmap");
        (image.offset_x, image.pixels)
    };

    // Off, the default: above Godot's 20 px limit the phase bits are ignored.
    assert!(!text.font_subpixel_positioning(font));
    assert_eq!(phase(text, 0), phase(text, 2));

    // On: every quarter pixel draws differently, at every size.
    text.set_font_subpixel_positioning(font, true)
        .expect("set subpixel positioning");
    assert!(text.font_subpixel_positioning(font));
    let drawn: Vec<_> = (0..4).map(|q| phase(text, q)).collect();
    for (i, a) in drawn.iter().enumerate() {
        for b in &drawn[i + 1..] {
            assert_ne!(a, b);
        }
    }
}

fn a_size_scale_stands_for_a_fractional_size(text: &mut TextEngine, bytes: &[u8]) {
    let whole = text.load_font_bytes(bytes).expect("load font");
    let scaled = text.load_font_bytes(bytes).expect("load font again");
    for font in [whole, scaled] {
        text.set_font_linear_metrics(font, true)
            .expect("set linear metrics");
    }
    text.set_font_size_scale(scaled, 19.5 / 19.0)
        .expect("set size scale");

    // Advances grow by the scale, to the 1/1024 px the linear path resolves.
    let base: f32 = advances(text, whole, 19, "minimum").iter().sum();
    let grown: f32 = advances(text, scaled, 19, "minimum").iter().sum();
    let expected = base * 19.5 / 19.0;
    assert!((grown - expected).abs() < 0.02, "{grown} vs {expected}");

    // Outlines are drawn at the scaled size too: 38 px at a scale of two is 76 px.
    text.set_font_size_scale(scaled, 2.0)
        .expect("set size scale");
    let doubled = text
        .rasterize_glyph(scaled, 38, glyph_of(text, scaled))
        .expect("rasterize")
        .expect("bitmap");
    let direct = text
        .rasterize_glyph(whole, 76, glyph_of(text, whole))
        .expect("rasterize")
        .expect("bitmap");
    assert_eq!(
        (doubled.width, doubled.height),
        (direct.width, direct.height)
    );

    assert!(text.set_font_size_scale(scaled, 0.0).is_err());
    assert!(text.set_font_size_scale(scaled, f32::NAN).is_err());
}

fn linear_metrics_keep_fractional_advances_at_every_size(text: &mut TextEngine, bytes: &[u8]) {
    let default = text.load_font_bytes(bytes).expect("load font");
    let linear = text.load_font_bytes(bytes).expect("load font again");
    text.set_font_linear_metrics(linear, true)
        .expect("set linear metrics");

    // Above 20 px the default path places every glyph on a whole pixel.
    let snapped = advances(text, default, 28, "minimum");
    assert!(snapped.iter().all(|a| a.fract() == 0.0), "{snapped:?}");
    let exact = advances(text, linear, 28, "minimum");
    assert!(exact.iter().any(|a| a.fract() != 0.0), "{exact:?}");
    let (a, b): (f32, f32) = (snapped.iter().sum(), exact.iter().sum());
    assert!((a - b).abs() <= 1.0, "line widths diverged: {a} vs {b}");

    // At text sizes the linear advance is the font's own, finer than the 26.6 grid.
    let fine = advances(text, linear, 13, "minimum");
    assert!(
        fine.iter()
            .any(|a| ((a * 64.0).round() / 64.0 - a).abs() > 1e-4),
        "{fine:?}"
    );
    let coarse = advances(text, default, 13, "minimum");
    for (f, c) in fine.iter().zip(&coarse) {
        assert!((f - c).abs() <= 1.0 / 64.0 + 1e-4, "{f} vs {c}");
    }
}

fn variations_move_a_variable_font_along_its_axes(text: &mut TextEngine, bytes: &[u8]) {
    let regular = text.load_font_bytes(bytes).expect("load font");
    let heavy = text.load_font_bytes(bytes).expect("load font again");
    text.set_font_variations(heavy, &[("wght", 900.0)])
        .expect("set variations");

    let base: f32 = advances(text, regular, 16, "minimum").iter().sum();
    let wide: f32 = advances(text, heavy, 16, "minimum").iter().sum();
    let shape_changed = text
        .rasterize_glyph(regular, 32, glyph_of(text, regular))
        .expect("rasterize")
        .map(|b| b.pixels)
        != text
            .rasterize_glyph(heavy, 32, glyph_of(text, heavy))
            .expect("rasterize")
            .map(|b| b.pixels);
    if table_u16(bytes, b"fvar", 0).is_some() {
        assert!(
            wide > base,
            "heavier instance is no wider: {base} vs {wide}"
        );
        assert!(
            shape_changed,
            "heavier instance rasterized like the default"
        );
    } else {
        // A static face has no axes: the call is accepted and changes nothing.
        assert_eq!(base, wide);
        assert!(!shape_changed);
    }

    // An empty list restores the default instance.
    text.set_font_variations(heavy, &[])
        .expect("clear variations");
    let again: f32 = advances(text, heavy, 16, "minimum").iter().sum();
    assert_eq!(base, again);
}

fn cached_font_bytes_deduplicate_and_evict_on_free_or_mutation(
    text: &mut TextEngine,
    bytes: &[u8],
) {
    let cached_a = text.load_font_bytes_cached(bytes).expect("load cached a");
    let cached_b = text.load_font_bytes_cached(bytes).expect("load cached b");
    assert_eq!(cached_a, cached_b);

    // Raw load_font_bytes still returns a distinct handle.
    let uncached = text.load_font_bytes(bytes).expect("load uncached");
    assert_ne!(uncached, cached_a);
    text.free_font(uncached).expect("free uncached");
    assert_eq!(
        text.load_font_bytes_cached(bytes)
            .expect("cached still hit"),
        cached_a
    );

    // Mutating per-handle shaping options evicts the handle from the byte cache so subsequent
    // cached loads receive an unmodified default instance.
    text.set_font_subpixel_positioning(cached_a, true)
        .expect("set subpixel");
    let after_mutation = text
        .load_font_bytes_cached(bytes)
        .expect("load fresh after mutation");
    assert_ne!(after_mutation, cached_a);
    assert!(!text.font_subpixel_positioning(after_mutation));
    text.free_font(cached_a).expect("free mutated font");

    // Deferred disposal (freed while referenced by ShapedText) immediately evicts from the cache.
    let shaped = text
        .shape_text("hello", after_mutation, 16, TextDirection::Ltr, None, None)
        .expect("shape with cached font");
    text.free_font(after_mutation)
        .expect("free cached font with active shaped ref");
    assert!(!text.is_font_valid(after_mutation));
    let after_free = text
        .load_font_bytes_cached(bytes)
        .expect("load fresh after deferred free");
    assert_ne!(after_free, after_mutation);
    assert!(text.is_font_valid(after_free));
    drop(shaped);
    text.free_font(after_free).expect("free replacement font");
}

fn glyph_of(text: &TextEngine, font: FontId) -> i32 {
    text.shape_text("m", font, 32, TextDirection::Ltr, Some("en"), None)
        .expect("shape")
        .glyphs()
        .expect("glyphs")[0]
        .glyph_index
}
