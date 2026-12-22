//! Built-in default fonts bundled behind the `bundled-fonts` feature (enabled by default).
//!
//! Ships unmodified SIL OFL 1.1 variable fonts, zlib-compressed at rest and inflated in pure Rust
//! via `zune-inflate`:
//! - **Inter** (v4.1, `wght` 100..=900, `opsz` 14..=32) for `sans-serif`, `system-ui`, and `Inter`
//! - **JetBrains Mono** (v2.304, `wght` 100..=800) for `monospace` and `JetBrains Mono`

use gedk_platform::{FontId, Result, TextEngine, decompress_font_bytes};

use crate::App;

/// Zlib-compressed `InterVariable.ttf` (v4.1, SIL OFL 1.1).
pub const INTER_VARIABLE_ZLIB: &[u8] = include_bytes!("../assets/fonts/InterVariable.ttf.z");

/// Zlib-compressed `JetBrainsMono[wght].ttf` (v2.304, SIL OFL 1.1).
pub const JETBRAINS_MONO_VARIABLE_ZLIB: &[u8] =
    include_bytes!("../assets/fonts/JetBrainsMono-Variable.ttf.z");

/// Handles returned after loading the bundled Inter + JetBrains Mono faces into a [`TextEngine`].
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct BundledFontIds {
    pub sans: FontId,
    pub sans_bold: FontId,
    pub mono: FontId,
    pub mono_bold: FontId,
}

/// Decompresses the bundled Inter variable font into raw TrueType bytes.
pub fn inter_variable_bytes() -> Result<Vec<u8>> {
    decompress_font_bytes(INTER_VARIABLE_ZLIB)
}

/// Decompresses the bundled JetBrains Mono variable font into raw TrueType bytes.
pub fn jetbrains_mono_variable_bytes() -> Result<Vec<u8>> {
    decompress_font_bytes(JETBRAINS_MONO_VARIABLE_ZLIB)
}

/// Loads the bundled Inter (Regular + Bold) and JetBrains Mono (Regular + Bold) faces into
/// `engine`.
pub fn load_into_engine(engine: &mut TextEngine) -> Result<BundledFontIds> {
    let inter = inter_variable_bytes()?;
    let sans = engine.load_font_bytes(&inter)?;
    let sans_bold = engine.load_font_bytes(&inter)?;
    engine.set_font_variations(sans_bold, &[("wght", 700.0)])?;

    let jb = jetbrains_mono_variable_bytes()?;
    let mono = engine.load_font_bytes(&jb)?;
    let mono_bold = engine.load_font_bytes(&jb)?;
    engine.set_font_variations(mono_bold, &[("wght", 700.0)])?;

    Ok(BundledFontIds {
        sans,
        sans_bold,
        mono,
        mono_bold,
    })
}

/// Registers `ids` on `app` under standard generic and family names and sets `ids.sans` as the
/// default font.
pub fn register_on_app(app: &mut App, ids: BundledFontIds) {
    app.set_default_font(ids.sans);
    for fam in ["sans-serif", "system-ui", "Inter"] {
        app.register_font_family(fam, ids.sans);
    }
    for fam in ["sans-serif Bold", "system-ui Bold", "Inter Bold"] {
        app.register_font_family(fam, ids.sans_bold);
    }
    for fam in ["monospace", "JetBrains Mono"] {
        app.register_font_family(fam, ids.mono);
    }
    for fam in ["monospace Bold", "JetBrains Mono Bold"] {
        app.register_font_family(fam, ids.mono_bold);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gedk_platform::TextDirection;

    #[test]
    fn bundled_fonts_decompress_load_and_shape_ascii_and_bold() {
        let mut engine = TextEngine::independent();
        let ids = load_into_engine(&mut engine).expect("load bundled fonts");

        for (label, font_id) in [
            ("sans", ids.sans),
            ("sans_bold", ids.sans_bold),
            ("mono", ids.mono),
            ("mono_bold", ids.mono_bold),
        ] {
            let shaped = engine
                .shape_text(
                    "37m ago — Hello, gedk!",
                    font_id,
                    14,
                    TextDirection::Ltr,
                    Some("en"),
                    None,
                )
                .unwrap_or_else(|e| panic!("shape {label}: {e}"));
            let glyphs = shaped.glyphs().expect("glyphs");
            assert!(!glyphs.is_empty(), "{label} produced no glyphs");
            // Every ASCII digit & letter should stay in the bundled font without fallback.
            assert!(
                glyphs
                    .iter()
                    .all(|g| g.font_id == font_id && g.glyph_index != 0),
                "{label} unexpectedly fell back or hit .notdef: {glyphs:?}"
            );
        }

        let mut app = App::new();
        app.attach_text_engine(engine, None);
        let registered = app.load_bundled_fonts().expect("register bundled fonts");
        assert_eq!(app.default_font(), Some(registered.sans));
        assert_eq!(app.resolve_font(Some("sans-serif")), Some(registered.sans));
        assert_eq!(app.resolve_font(Some("Inter")), Some(registered.sans));
        assert_eq!(
            app.resolve_font(Some("Inter Bold")),
            Some(registered.sans_bold)
        );
        assert_eq!(app.resolve_font(Some("monospace")), Some(registered.mono));
        assert_eq!(
            app.resolve_font(Some("JetBrains Mono")),
            Some(registered.mono)
        );
        assert_eq!(
            app.resolve_font(Some("monospace Bold")),
            Some(registered.mono_bold)
        );
    }
}
