use gedk_platform::testing::{NotoFont, load_noto_font_bytes};
use gedk_platform::{
    AccessibilityMode, Backend, GlyphFormat, PlatformApp, PlatformConfig, TextDirection,
};

#[test]
fn text_shaping_bidi_ligatures_and_rasterization() {
    let app = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "text_shaping_test".to_string(),
        width: 400,
        height: 200,
        resizable: false,
        ..Default::default()
    })
    .expect("headless PlatformApp init");

    let mut text = app.text_engine();

    // Load font bytes and immediately drop the Rust Vec<u8> buffers before shaping.
    let latin_font = {
        let bytes = load_noto_font_bytes(NotoFont::Latin).expect("read latin font");
        let id = text.load_font_bytes(&bytes).expect("load latin font");
        drop(bytes);
        id
    };
    let arabic_font = {
        let bytes = load_noto_font_bytes(NotoFont::Arabic).expect("read arabic font");
        let id = text.load_font_bytes(&bytes).expect("load arabic font");
        drop(bytes);
        id
    };
    let hebrew_font = {
        let bytes = load_noto_font_bytes(NotoFont::Hebrew).expect("read hebrew font");
        let id = text.load_font_bytes(&bytes).expect("load hebrew font");
        drop(bytes);
        id
    };

    // 1. Latin + fi ligature
    // On macOS without Noto Sans installed, the Arial.ttf fallback lacks a Latin `liga` table;
    // exercise ligature shaping with Helvetica.ttc (which ships on every macOS system with fi/fl
    // ligatures) when Arial.ttf is selected.
    #[cfg(target_os = "macos")]
    let ligature_font = {
        let mut font = latin_font;
        let probe = text
            .shape_text(
                "fi fl office",
                latin_font,
                24,
                TextDirection::Ltr,
                Some("en"),
                Some("liga=1"),
            )
            .expect("probe ligatures");
        let has_lig = probe
            .glyphs()
            .expect("probe glyphs")
            .iter()
            .any(|g| g.glyph_index != 0 && (g.end - g.start) >= 2);
        if !has_lig && let Ok(bytes) = std::fs::read("/System/Library/Fonts/Helvetica.ttc") {
            font = text
                .load_font_bytes(&bytes)
                .expect("load Helvetica.ttc for macOS ligature check");
        }
        font
    };
    #[cfg(not(target_os = "macos"))]
    let ligature_font = latin_font;
    let lig = text
        .shape_text(
            "fi fl office",
            ligature_font,
            24,
            TextDirection::Ltr,
            Some("en"),
            Some("liga=1"),
        )
        .expect("shape ligatures");
    let lig_glyphs = lig.glyphs().expect("lig glyphs");
    println!(
        "lig_glyphs ({}): {:?}",
        lig_glyphs.len(),
        &lig_glyphs[..lig_glyphs.len().min(6)]
    );
    assert!(
        lig_glyphs
            .iter()
            .any(|g| g.glyph_index != 0 && (g.end - g.start) >= 2),
        "expected fi/fl ligature cluster spanning >= 2 chars, got {:?}",
        lig_glyphs
    );
    let (lig_w, lig_h, lig_asc, lig_desc) = lig.metrics().expect("lig metrics");
    assert!(lig_w > 0.0 && lig_h > 0.0 && lig_asc > 0.0 && lig_desc >= 0.0);

    // 2. Combining marks: e + U+0301
    let combining = text
        .shape_text(
            "Cafe\u{0301}",
            latin_font,
            24,
            TextDirection::Ltr,
            Some("en"),
            None,
        )
        .expect("shape combining");
    let comb_glyphs = combining.glyphs().expect("combining glyphs");
    assert!(comb_glyphs.iter().any(|g| g.glyph_index != 0));
    let grapheme_breaks = combining.grapheme_breaks().expect("grapheme breaks");
    println!("combining grapheme_breaks={:?}", grapheme_breaks);
    // "Cafe\u{0301}" has 4 grapheme clusters (C, a, f, e+acute)
    assert!(grapheme_breaks.contains(&5));

    // 3. Arabic RTL shaping
    let ar = text
        .shape_text(
            "مرحبا",
            arabic_font,
            24,
            TextDirection::Auto,
            Some("ar"),
            None,
        )
        .expect("shape arabic");
    let ar_glyphs = ar.glyphs().expect("arabic glyphs");
    println!("arabic glyphs ({}): {:?}", ar_glyphs.len(), ar_glyphs);
    assert!(!ar_glyphs.is_empty());
    assert!(ar_glyphs.iter().all(|g| g.glyph_index != 0));

    // 4. Hebrew RTL shaping
    let he = text
        .shape_text(
            "שלום",
            hebrew_font,
            24,
            TextDirection::Auto,
            Some("he"),
            None,
        )
        .expect("shape hebrew");
    let he_glyphs = he.glyphs().expect("hebrew glyphs");
    println!("hebrew glyphs ({}): {:?}", he_glyphs.len(), he_glyphs);
    assert!(!he_glyphs.is_empty());
    assert!(he_glyphs.iter().all(|g| g.glyph_index != 0));

    // 5. Mixed LTR + RTL BiDi paragraph
    let mut mixed = text
        .create_shaped_text(TextDirection::Auto)
        .expect("create mixed");
    mixed
        .add_string("Hello ", latin_font, 24, Some("en"), Some("liga=1"))
        .expect("add latin");
    mixed
        .add_string("مرحبا", arabic_font, 24, Some("ar"), None)
        .expect("add arabic");
    mixed
        .add_string(" world", latin_font, 24, Some("en"), None)
        .expect("add trailing latin");
    mixed.shape().expect("shape mixed");
    let mixed_glyphs = mixed.glyphs().expect("mixed glyphs");
    println!("mixed glyphs count={}", mixed_glyphs.len());
    assert!(mixed_glyphs.iter().filter(|g| g.glyph_index != 0).count() >= 10);

    // 6. Hard breaks & soft-wrapped multi-line shaping + word breaks
    let multi = text
        .shape_text(
            "First line here\nSecond longer line with multiple words to wrap",
            latin_font,
            20,
            TextDirection::Ltr,
            Some("en"),
            None,
        )
        .expect("shape multiline");
    let words = multi.word_breaks().expect("word breaks");
    println!("word breaks: {:?}", words);
    assert!(words.len() >= 4);
    let wrapped = multi.wrap_lines(140.0).expect("wrap lines");
    println!("wrapped lines count={}", wrapped.len());
    assert!(
        wrapped.len() >= 3,
        "expected >=3 wrapped lines, got {}",
        wrapped.len()
    );

    // 7. Glyph rasterization (visible Latin/Arabic/Hebrew vs space)
    let space_glyph = lig_glyphs
        .iter()
        .find(|g| g.start == 2 && g.font_id.raw() != 0)
        .expect("space glyph");
    let space_bmp = text
        .rasterize_glyph(
            space_glyph.font_id,
            space_glyph.font_size as u32,
            space_glyph.glyph_index,
        )
        .expect("rasterize space");
    assert!(space_bmp.is_none(), "space glyph should return Ok(None)");

    for (label, glyph) in [
        (
            "latin",
            lig_glyphs
                .iter()
                .find(|g| g.glyph_index != 0 && g.start == 0)
                .unwrap(),
        ),
        (
            "arabic",
            ar_glyphs.iter().find(|g| g.glyph_index != 0).unwrap(),
        ),
        (
            "hebrew",
            he_glyphs.iter().find(|g| g.glyph_index != 0).unwrap(),
        ),
    ] {
        let bmp = text
            .rasterize_glyph(glyph.font_id, glyph.font_size as u32, glyph.glyph_index)
            .unwrap_or_else(|e| panic!("rasterize {label} failed: {e}"))
            .unwrap_or_else(|| panic!("expected Some(GlyphBitmap) for {label} glyph {:?}", glyph));
        println!(
            "{label} bitmap: {}x{} offset=({},{}) fmt={:?} nonzero={}",
            bmp.width,
            bmp.height,
            bmp.offset_x,
            bmp.offset_y,
            bmp.format,
            bmp.pixels.iter().filter(|&&b| b > 0).count()
        );
        assert_eq!(bmp.format, GlyphFormat::A8);
        assert!(bmp.width > 0 && bmp.height > 0);
        assert_eq!(bmp.pixels.len(), (bmp.width * bmp.height) as usize);
        assert!(
            bmp.pixels.iter().any(|&b| b > 0),
            "{label} bitmap was all zero"
        );
    }

    // 8. Font lifetime refcounting: free_font while ShapedText still exists
    let temp_font = {
        let bytes = load_noto_font_bytes(NotoFont::Latin).expect("read latin font");
        text.load_font_bytes(&bytes).expect("load temp font")
    };
    let held = text
        .shape_text(
            "Held across free",
            temp_font,
            18,
            TextDirection::Ltr,
            Some("en"),
            None,
        )
        .expect("shape held");
    text.free_font(temp_font)
        .expect("free temp font while shaped alive");
    // ShapedText remains valid until dropped.
    assert!(!held.glyphs().expect("glyphs after free_font").is_empty());
    drop(held);

    // 9. glyphs() reads the TextServer's current glyphs: break analysis marks the space glyphs
    // of an already-shaped text, and a later glyphs() call must return those flags.
    let wrapped = text
        .shape_text(
            "break analysis marks spaces",
            latin_font,
            18,
            TextDirection::Ltr,
            Some("en"),
            None,
        )
        .expect("shape wrapped");
    let flags = |shaped: &gedk_platform::ShapedText| -> Vec<u16> {
        let glyphs = shaped.glyphs().expect("wrapped glyphs");
        glyphs.iter().map(|g| g.flags).collect()
    };
    let flags_after_shaping = flags(&wrapped);
    let lines = wrapped.line_breaks(60.0).expect("line breaks");
    assert!(lines.len() > 1, "expected several lines, got {lines:?}");
    let flags_after_breaks = flags(&wrapped);
    assert_eq!(flags_after_shaping.len(), flags_after_breaks.len());
    assert_ne!(
        flags_after_shaping, flags_after_breaks,
        "glyphs() returned the flags from before break analysis"
    );
}
