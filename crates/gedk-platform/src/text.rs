mod rust;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::error::{PlatformError, Result};
use crate::types::Rect;

pub(crate) const TEXT_BREAK_LINE: i32 = 0;
pub(crate) const TEXT_BREAK_WORD: i32 = 1;
pub(crate) const TEXT_BREAK_GRAPHEME: i32 = 2;

/// Owned handle identifying a font loaded into the pure-Rust text engine.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct FontId(pub(crate) u64);

impl FontId {
    pub const fn raw(self) -> u64 {
        self.0
    }

    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }
}

/// Base text direction for shaping.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum TextDirection {
    #[default]
    Auto,
    Ltr,
    Rtl,
}

/// BiDi-aware caret geometry returned by [`ShapedText::carets`].
///
/// `leading_caret` follows the grapheme before the position and `trailing_caret` precedes the
/// grapheme after it. At the start or end of the text only one is set, at full line height.
/// At every position in between both are set at half height, the trailing one over the top
/// half and the leading one over the bottom half, at the same x unless a bidirectional run
/// boundary splits the caret. `y` is baseline-relative and `width` carries the signed
/// character advance (negative for RTL glyphs).
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct CaretInfo {
    pub leading_caret: Rect,
    pub trailing_caret: Rect,
    pub leading_direction: TextDirection,
    pub trailing_direction: TextDirection,
}

/// Visual horizontal highlight span `[start, end]` returned by [`ShapedText::selection`].
///
/// For bidirectional text, a single logical selection range may produce multiple disjoint spans.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct SelectionSpan {
    pub start: f32,
    pub end: f32,
}

/// A single positioned glyph produced by [`ShapedText`].
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct ShapedGlyph {
    pub start: i32,
    pub end: i32,
    pub glyph_index: i32,
    pub font_id: FontId,
    pub font_size: i32,
    pub x_off: f32,
    pub y_off: f32,
    pub advance: f32,
    pub count: u8,
    pub repeat: u8,
    pub flags: u16,
}

/// Pixel format of a rasterized [`GlyphBitmap`].
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum GlyphFormat {
    /// Tightly packed 1-byte-per-pixel alpha mask.
    A8,
    /// Tightly packed 4-byte-per-pixel RGBA8 color glyph (e.g., color emoji).
    Rgba8,
}

/// Owned cropped glyph bitmap rasterized by the text engine.
#[derive(Debug, Clone)]
pub struct GlyphBitmap {
    pub format: GlyphFormat,
    pub width: u32,
    pub height: u32,
    pub offset_x: f32,
    pub offset_y: f32,
    pub pixels: Vec<u8>,
}

/// Shared lifetime + font reference-counting state between `PlatformApp`, `TextEngine`, and `ShapedText`.
pub(crate) struct TextEngineState {
    pub(crate) alive: bool,
    font_epoch: u64,
    fonts: HashMap<u64, FontEntry>,
    cached_byte_fonts: HashMap<(u64, usize), Vec<FontId>>,
    pub(crate) rust: rust::Engine,
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

struct FontEntry {
    active_shaped_refs: usize,
    caller_freed: bool,
    cache_key: Option<(u64, usize)>,
}

impl TextEngineState {
    pub(crate) fn new() -> Self {
        Self {
            alive: true,
            font_epoch: 1,
            fonts: HashMap::new(),
            cached_byte_fonts: HashMap::new(),
            rust: rust::Engine::new(),
        }
    }

    pub(crate) fn mark_shut_down(&mut self) {
        self.alive = false;
        self.font_epoch = self.font_epoch.wrapping_add(1);
        self.fonts.clear();
        self.cached_byte_fonts.clear();
        self.rust.clear();
    }

    fn evict_cached_font(&mut self, font: FontId) {
        let cache_key = self
            .fonts
            .get_mut(&font.0)
            .and_then(|entry| entry.cache_key.take());
        if let Some(key) = cache_key {
            let remove_bucket = if let Some(bucket) = self.cached_byte_fonts.get_mut(&key) {
                bucket.retain(|id| *id != font);
                bucket.is_empty()
            } else {
                false
            };
            if remove_bucket {
                self.cached_byte_fonts.remove(&key);
            }
        }
    }

    fn validate_font(&self, font: FontId) -> Result<()> {
        if !self.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        match self.fonts.get(&font.0) {
            Some(entry) if !entry.caller_freed => Ok(()),
            _ => Err(PlatformError::InvalidFont(font)),
        }
    }

    /// Validates a font handle for glyph rasterization: allows live caller-owned fonts as well as
    /// engine-owned system fallback handles, while still rejecting freed caller-owned fonts and
    /// `FontId(0)`.
    fn validate_rasterizable_font(&self, font: FontId) -> Result<()> {
        if !self.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        if font.0 == 0 {
            return Err(PlatformError::InvalidFont(font));
        }
        if let Some(entry) = self.fonts.get(&font.0)
            && entry.caller_freed
        {
            return Err(PlatformError::InvalidFont(font));
        }
        Ok(())
    }

    fn inc_font_ref(&mut self, font: FontId) {
        if let Some(entry) = self.fonts.get_mut(&font.0) {
            entry.active_shaped_refs += 1;
        }
    }

    fn dec_font_ref(&mut self, font_rid: u64) {
        let should_free = if let Some(entry) = self.fonts.get_mut(&font_rid) {
            entry.active_shaped_refs = entry.active_shaped_refs.saturating_sub(1);
            entry.caller_freed && entry.active_shaped_refs == 0
        } else {
            false
        };
        if should_free {
            self.fonts.remove(&font_rid);
            self.rust.free_font(FontId(font_rid));
        }
    }
}

/// Decompresses zlib-compressed TrueType/OpenType font bytes (e.g., `.ttf.z` or `.otf.z`).
pub fn decompress_font_bytes(zlib_bytes: &[u8]) -> Result<Vec<u8>> {
    if zlib_bytes.is_empty() {
        return Err(PlatformError::InvalidArgument(
            "compressed font bytes must not be empty".to_string(),
        ));
    }
    zune_inflate::DeflateDecoder::new(zlib_bytes)
        .decode_zlib()
        .map_err(|err| {
            PlatformError::TextError(format!("failed to decompress zlib font bytes: {err:?}"))
        })
}

/// Safe interface to the pure-Rust text shaping, segmentation, font discovery, and rasterization engine.
#[derive(Clone)]
pub struct TextEngine {
    pub(crate) state: Rc<RefCell<TextEngineState>>,
}

impl TextEngine {
    /// Creates a text engine with its own lifetime, independent of `PlatformApp`.
    /// Suitable for host-driven offscreen views and multiple plug-in instances.
    /// Shaped text retains the engine state until its final reference is dropped.
    pub fn independent() -> Self {
        Self::new(Rc::new(RefCell::new(TextEngineState::new())))
    }

    pub(crate) fn new(state: Rc<RefCell<TextEngineState>>) -> Self {
        Self { state }
    }

    pub(crate) fn test_hinting_none(&self, font: FontId) -> Result<()> {
        let mut state = self.state.borrow_mut();
        state.validate_font(font)?;
        state.rust.set_hinting_none(font)?;
        state.evict_cached_font(font);
        Ok(())
    }

    /// Copies TrueType/OpenType font bytes into the engine's owned storage.
    /// Callers may drop `bytes` immediately after this call returns.
    pub fn load_font_bytes(&mut self, bytes: &[u8]) -> Result<FontId> {
        self.load_font_bytes_at_index(bytes, 0)
    }

    /// Copies a specific face `index` from a TrueType/OpenType font or collection (`.ttc`/`.otc`)
    /// into the engine's owned storage.
    pub fn load_font_bytes_at_index(&mut self, bytes: &[u8], index: u32) -> Result<FontId> {
        if bytes.is_empty() {
            return Err(PlatformError::InvalidArgument(
                "font bytes must not be empty".to_string(),
            ));
        }
        let mut st = self.state.borrow_mut();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        let font = st.rust.load_font(bytes, index)?;
        st.fonts.insert(
            font.0,
            FontEntry {
                active_shaped_refs: 0,
                caller_freed: false,
                cache_key: None,
            },
        );
        Ok(font)
    }

    /// Loads TrueType/OpenType font bytes into the engine, reusing an existing live unmodified
    /// [`FontId`] when identical bytes are already loaded through this method.
    ///
    /// Callers that plan to customize per-handle shaping options (such as [`Self::set_font_variations`]
    /// or [`Self::set_font_size_scale`]) should load a dedicated handle via [`Self::load_font_bytes`].
    pub fn load_font_bytes_cached(&mut self, bytes: &[u8]) -> Result<FontId> {
        if bytes.is_empty() {
            return Err(PlatformError::InvalidArgument(
                "font bytes must not be empty".to_string(),
            ));
        }
        let mut st = self.state.borrow_mut();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        let key = (fnv1a_64(bytes), bytes.len());
        if let Some(bucket) = st.cached_byte_fonts.get(&key) {
            for &font_id in bucket {
                if st.validate_font(font_id).is_ok() && st.rust.font_bytes_eq(font_id, bytes) {
                    return Ok(font_id);
                }
            }
        }
        let font = st.rust.load_font(bytes, 0)?;
        st.fonts.insert(
            font.0,
            FontEntry {
                active_shaped_refs: 0,
                caller_freed: false,
                cache_key: Some(key),
            },
        );
        st.cached_byte_fonts.entry(key).or_default().push(font);
        Ok(font)
    }

    /// Reads a font file from disk and loads it via [`Self::load_font_bytes`].
    pub fn load_font_file(&mut self, path: impl AsRef<Path>) -> Result<FontId> {
        let bytes = std::fs::read(path.as_ref())?;
        self.load_font_bytes(&bytes)
    }

    /// Decompresses zlib-compressed (`.ttf.z`/`.otf.z`) font bytes and loads them into the engine.
    pub fn load_compressed_font_bytes(&mut self, zlib_bytes: &[u8]) -> Result<FontId> {
        let raw = decompress_font_bytes(zlib_bytes)?;
        self.load_font_bytes(&raw)
    }

    /// Decompresses zlib-compressed (`.ttf.z`/`.otf.z`) font bytes and loads them with deduplication
    /// via [`Self::load_font_bytes_cached`].
    pub fn load_compressed_font_bytes_cached(&mut self, zlib_bytes: &[u8]) -> Result<FontId> {
        let raw = decompress_font_bytes(zlib_bytes)?;
        self.load_font_bytes_cached(&raw)
    }

    /// Lists available system font family names discovered on this host.
    pub fn system_fonts(&self) -> Result<Vec<String>> {
        let st = self.state.borrow();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        st.rust.system_fonts()
    }

    /// Resolves the best matching system font file path for `family`, CSS `weight` (100..=900),
    /// `stretch` (percentage, default 100), and `italic`.
    pub fn system_font_path(
        &self,
        family: &str,
        weight: i32,
        stretch: i32,
        italic: bool,
    ) -> Result<Option<PathBuf>> {
        let st = self.state.borrow();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        st.rust.system_font_path(family, weight, stretch, italic)
    }

    /// Resolves ordered system fallback font file paths covering `text` for the preferred `family`
    /// and optional BCP-47 `locale`.
    pub fn system_font_paths_for_text(
        &self,
        family: &str,
        text: &str,
        locale: Option<&str>,
        weight: i32,
        stretch: i32,
        italic: bool,
    ) -> Result<Vec<PathBuf>> {
        let st = self.state.borrow();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        st.rust
            .system_font_paths_for_text(family, text, locale, weight, stretch, italic)
    }

    /// Discovers the best matching system font face (including `.ttc`/`.otc` face index) and
    /// loads it into the text engine.
    pub fn load_system_font(
        &mut self,
        family: &str,
        weight: i32,
        stretch: i32,
        italic: bool,
    ) -> Result<FontId> {
        let (path, index) = {
            let st = self.state.borrow();
            if !st.alive {
                return Err(PlatformError::AlreadyShutDown);
            }
            st.rust
                .system_font_face(family, weight, stretch, italic)?
                .ok_or_else(|| {
                    PlatformError::TextError(format!("no system font found for family {family:?}"))
                })?
        };
        let bytes = std::fs::read(&path)?;
        self.load_font_bytes_at_index(&bytes, index)
    }

    /// Places a variable font at a position in its design space, for shaping and rasterization.
    /// Each entry is an axis tag and a value in user units, such as `("wght", 700.0)`; an axis
    /// left out keeps its default and an empty slice restores the default instance. Load the
    /// file once per instance to use several weights of one variable font.
    pub fn set_font_variations(&mut self, font: FontId, variations: &[(&str, f32)]) -> Result<()> {
        let mut state = self.state.borrow_mut();
        state.validate_font(font)?;
        state.rust.set_variations(font, variations)?;
        state.evict_cached_font(font);
        Ok(())
    }

    /// Shapes this font with its own unrounded advances, to 1/1024 px at every size, instead of
    /// the default path that reproduces a hinting rasterizer's 26.6 advances and places text
    /// above 20 px on whole pixels. Lines then measure what a linear-metrics layout engine
    /// measures. Applies to text shaped after the call.
    pub fn set_font_linear_metrics(&mut self, font: FontId, enabled: bool) -> Result<()> {
        let mut state = self.state.borrow_mut();
        state.validate_font(font)?;
        state.rust.set_linear_metrics(font, enabled)?;
        state.evict_cached_font(font);
        Ok(())
    }

    /// Makes this font shape and rasterize at `scale` times every requested size. Sizes are
    /// whole pixels; a face needed at 19.04 px is loaded once more, given the scale
    /// `19.04 / 19.0` and asked for at 19. Outline fonts only. Applies to text shaped after
    /// the call.
    pub fn set_font_size_scale(&mut self, font: FontId, scale: f32) -> Result<()> {
        let mut state = self.state.borrow_mut();
        state.validate_font(font)?;
        state.rust.set_size_scale(font, scale)?;
        state.evict_cached_font(font);
        Ok(())
    }

    /// Draws this font's glyphs at the quarter-pixel phase of their pen position, as FreeType
    /// clients with subpixel positioning do (GTK 4, Skia), instead of snapping each glyph to a
    /// whole device pixel. Each glyph then has up to four cached rasterizations. Applies to
    /// frames drawn after the call.
    pub fn set_font_subpixel_positioning(&mut self, font: FontId, enabled: bool) -> Result<()> {
        let mut state = self.state.borrow_mut();
        state.validate_font(font)?;
        state.rust.set_subpixel_positioning(font, enabled)?;
        state.evict_cached_font(font);
        Ok(())
    }

    /// Crops each hinted glyph to its unhinted ink box rounded out to whole pixels, as GTK 4's
    /// glyph cache does: it sizes a glyph's atlas cell from the unhinted extents and draws the
    /// hinted outline into it, so ink the hinter moves past the box (a bracket's top bar
    /// lifted a pixel) is lost. Applies to frames drawn after the call.
    pub fn set_font_ink_clip(&mut self, font: FontId, enabled: bool) -> Result<()> {
        let mut state = self.state.borrow_mut();
        state.validate_font(font)?;
        state.rust.set_ink_clip(font, enabled)?;
        state.evict_cached_font(font);
        Ok(())
    }

    /// Whether [`Self::set_font_subpixel_positioning`] is on for this font.
    pub fn font_subpixel_positioning(&self, font: FontId) -> bool {
        self.state.borrow().rust.subpixel_positioning(font)
    }

    /// Returns whether this font is loaded in the current text engine.
    pub fn is_font_valid(&self, font: FontId) -> bool {
        self.state.borrow().validate_font(font).is_ok()
    }

    /// Monotonic counter incremented whenever a font is freed or the engine shuts down.
    /// Callers caching shaped results for previously validated fonts can skip per-lookup
    /// `is_font_valid` checks while `font_epoch()` is unchanged.
    #[inline]
    pub fn font_epoch(&self) -> u64 {
        self.state.borrow().font_epoch
    }

    /// Releases a font handle. If any live [`ShapedText`] still references this font,
    /// underlying font disposal is deferred until those [`ShapedText`] handles drop.
    pub fn free_font(&mut self, font: FontId) -> Result<()> {
        let mut st = self.state.borrow_mut();
        st.validate_font(font)?;
        st.font_epoch = st.font_epoch.wrapping_add(1);
        st.evict_cached_font(font);
        let can_free_now = if let Some(entry) = st.fonts.get_mut(&font.0) {
            entry.caller_freed = true;
            entry.active_shaped_refs == 0
        } else {
            false
        };
        if can_free_now {
            st.fonts.remove(&font.0);
            st.rust.free_font(font);
        }
        Ok(())
    }

    /// Shapes a single-span UTF-8 string using the pure-Rust text engine.
    pub fn shape_text(
        &self,
        text: &str,
        font: FontId,
        font_size: u32,
        direction: TextDirection,
        language: Option<&str>,
        features: Option<&str>,
    ) -> Result<ShapedText> {
        let mut shaped = self.create_shaped_text(direction)?;
        shaped.add_string(text, font, font_size, language, features)?;
        shaped.shape()?;
        Ok(shaped)
    }

    /// Creates an empty [`ShapedText`] buffer so multiple font/script spans can be added.
    pub fn create_shaped_text(&self, direction: TextDirection) -> Result<ShapedText> {
        let st = self.state.borrow();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        Ok(ShapedText {
            state: Rc::clone(&self.state),
            rid: st.rust.next_id(),
            referenced_fonts: Vec::new(),
            buffer: RefCell::new(rust::Buffer::new(direction)),
        })
    }

    /// Rasterizes a glyph and returns an owned cropped [`GlyphBitmap`],
    /// or `Ok(None)` for invisible glyphs (such as spaces or zero-width marks).
    pub fn rasterize_glyph(
        &self,
        font: FontId,
        font_size: u32,
        glyph_index: i32,
    ) -> Result<Option<GlyphBitmap>> {
        let st = self.state.borrow();
        st.validate_rasterizable_font(font)?;
        st.rust.rasterize(font, font_size, glyph_index)
    }
}

/// Owned shaped text buffer.
///
/// Releases referenced fonts on `Drop` and guards against use after `PlatformApp` shutdown.
pub struct ShapedText {
    state: Rc<RefCell<TextEngineState>>,
    pub(crate) rid: u64,
    referenced_fonts: Vec<u64>,
    buffer: RefCell<rust::Buffer>,
}

#[cfg(feature = "accessibility")]
pub(crate) struct TextRun {
    pub start: i32,
    pub end: i32,
    pub glyph_start: i32,
    pub glyph_end: i32,
    pub rtl: bool,
    pub italic: bool,
    pub font_size: f32,
    pub font_weight: f32,
    pub text: String,
    pub family: String,
    pub language: String,
    pub breaks: Vec<i32>,
}

#[cfg(feature = "accessibility")]
pub(crate) struct TextRuns {
    pub runs: Vec<TextRun>,
    pub words: Vec<i32>,
    pub range_end: i32,
    pub sliced: bool,
}

impl ShapedText {
    /// Read the text seam's owned layout snapshot, without involving accessibility servers.
    #[cfg(feature = "accessibility")]
    pub(crate) fn text_runs(&self) -> Result<TextRuns> {
        let st = self.state.borrow();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        st.rust.text_runs(&mut self.buffer.borrow_mut())
    }

    pub fn raw_rid(&self) -> u64 {
        self.rid
    }

    /// Appends a UTF-8 text span with the given font, size, optional BCP-47 language tag,
    /// and optional comma-separated OpenType features (e.g. `"liga=1,kern=1"`).
    pub fn add_string(
        &mut self,
        text: &str,
        font: FontId,
        font_size: u32,
        language: Option<&str>,
        features_csv: Option<&str>,
    ) -> Result<()> {
        let mut st = self.state.borrow_mut();
        st.validate_font(font)?;
        self.buffer
            .borrow_mut()
            .add(text, font, font_size, language, features_csv)?;
        if !self.referenced_fonts.contains(&font.0) {
            st.inc_font_ref(font);
            self.referenced_fonts.push(font.0);
        }
        Ok(())
    }

    /// Runs HarfRust text shaping on the buffered spans.
    ///
    /// Break analysis runs lazily in `update_breaks()` when [`Self::line_breaks`],
    /// [`Self::word_breaks`], or [`Self::wrap_lines`] is called.
    pub fn shape(&mut self) -> Result<()> {
        let st = self.state.borrow();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        st.rust.ensure(&mut self.buffer.borrow_mut())
    }

    /// Returns `(width, height)` bounding size of the shaped text.
    pub fn size(&self) -> Result<(f32, f32)> {
        let (w, h, _, _) = self.metrics()?;
        Ok((w, h))
    }

    /// Returns `(width, height, ascent, descent)`.
    pub fn metrics(&self) -> Result<(f32, f32, f32, f32)> {
        let st = self.state.borrow();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        st.rust.metrics(&mut self.buffer.borrow_mut())
    }

    /// Returns the ordered visual glyphs as the engine holds them now.
    ///
    /// Every call observes the current buffer. Break analysis ([`Self::line_breaks`],
    /// [`Self::word_breaks`], accessibility text-edit elements) updates glyph flags and can insert
    /// virtual glyphs, so a later call can return a different list. To draw the same text every
    /// frame, keep the returned `Vec` and pass it to `Frame::draw_glyphs`.
    pub fn glyphs(&self) -> Result<Vec<ShapedGlyph>> {
        let st = self.state.borrow();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        st.rust.glyphs(&mut self.buffer.borrow_mut())
    }

    /// Returns line-break `(start, end)` UTF-32 codepoint ranges for the given `wrap_width` (`0.0` = mandatory breaks only).
    pub fn line_breaks(&self, wrap_width: f32) -> Result<Vec<(i32, i32)>> {
        let raw = self.get_breaks_raw(TEXT_BREAK_LINE, wrap_width)?;
        Ok(raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| (c[0], c[1]))
            .collect())
    }

    /// Returns word-break `(start, end)` UTF-32 codepoint ranges.
    pub fn word_breaks(&self) -> Result<Vec<(i32, i32)>> {
        let raw = self.get_breaks_raw(TEXT_BREAK_WORD, 0.0)?;
        Ok(raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| (c[0], c[1]))
            .collect())
    }

    /// Returns extended grapheme cluster end positions (UTF-32 codepoint offsets).
    pub fn grapheme_breaks(&self) -> Result<Vec<i32>> {
        self.get_breaks_raw(TEXT_BREAK_GRAPHEME, 0.0)
    }

    fn get_breaks_raw(&self, kind: i32, wrap_width: f32) -> Result<Vec<i32>> {
        let st = self.state.borrow();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        st.rust
            .breaks(&mut self.buffer.borrow_mut(), kind, wrap_width)
    }

    /// Creates a shaped line slice `[start, start + length)` preserving its parent paragraph link
    /// so `AccessibilityTree::create_text_edit_elements` computes word starts on the unwrapped paragraph.
    pub fn substr(&self, start: i32, length: i32) -> Result<ShapedText> {
        let mut st = self.state.borrow_mut();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        let sub = st
            .rust
            .substr(&mut self.buffer.borrow_mut(), start, length)?;
        let rid = st.rust.next_id();
        let fonts = self.referenced_fonts.clone();
        for &font in &fonts {
            st.inc_font_ref(FontId(font));
        }
        Ok(ShapedText {
            state: Rc::clone(&self.state),
            rid,
            referenced_fonts: fonts,
            buffer: RefCell::new(sub),
        })
    }

    /// Splits this shaped text into wrapped [`ShapedText`] lines for the given `wrap_width`.
    pub fn wrap_lines(&self, wrap_width: f32) -> Result<Vec<ShapedText>> {
        let breaks = self.line_breaks(wrap_width)?;
        let mut lines = Vec::with_capacity(breaks.len());
        for (start, end) in breaks {
            lines.push(self.substr(start, end - start)?);
        }
        Ok(lines)
    }

    /// Returns BiDi-aware caret rectangles and run directions for the UTF-32 codepoint `position`.
    pub fn carets(&self, position: i32) -> Result<CaretInfo> {
        let st = self.state.borrow();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        st.rust.carets(&mut self.buffer.borrow_mut(), position)
    }

    /// Returns visual selection highlight spans for the UTF-32 codepoint range `[start, end)`.
    ///
    /// For mixed LTR/RTL text, a single logical range can yield multiple disjoint spans.
    pub fn selection(&self, start: i32, end: i32) -> Result<Vec<SelectionSpan>> {
        let st = self.state.borrow();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        st.rust.selection(&mut self.buffer.borrow_mut(), start, end)
    }

    /// Maps a visual horizontal coordinate `coord` (pixels from the line origin) to the nearest
    /// UTF-32 caret/selection codepoint index, respecting BiDi reordering.
    pub fn hit_test_position(&self, coord: f32) -> Result<i32> {
        let st = self.state.borrow();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        st.rust.hit_test(&mut self.buffer.borrow_mut(), coord)
    }

    /// Returns the next extended grapheme cluster boundary after UTF-32 codepoint `position`.
    pub fn next_grapheme_pos(&self, position: i32) -> Result<i32> {
        let st = self.state.borrow();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        st.rust.step(&mut self.buffer.borrow_mut(), position, true)
    }

    /// Returns the previous extended grapheme cluster boundary before UTF-32 codepoint `position`.
    pub fn prev_grapheme_pos(&self, position: i32) -> Result<i32> {
        let st = self.state.borrow();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        st.rust.step(&mut self.buffer.borrow_mut(), position, false)
    }

    /// Returns the dominant text direction (`Ltr`, `Rtl`, or `Auto`) in the UTF-32 range `[start, end)`.
    pub fn dominant_direction(&self, start: i32, end: i32) -> Result<TextDirection> {
        let st = self.state.borrow();
        if !st.alive {
            return Err(PlatformError::AlreadyShutDown);
        }
        st.rust.dominant(&mut self.buffer.borrow_mut(), start, end)
    }
}

impl Drop for ShapedText {
    fn drop(&mut self) {
        let mut st = self.state.borrow_mut();
        for font_rid in self.referenced_fonts.drain(..) {
            st.dec_font_ref(font_rid);
        }
    }
}

/// Extended grapheme boundaries as UTF-8 byte offsets, including the start and end.
/// Uses the same ICU segmentation data as the platform text engine.
pub fn grapheme_boundaries(text: &str) -> impl Iterator<Item = usize> + '_ {
    // ICU's borrowed segmenter is backed by static compiled data.
    icu_segmenter::GraphemeClusterSegmenter::new().segment_str(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_font_valid_tracks_live_freed_unknown_and_shut_down_fonts() {
        let state = Rc::new(RefCell::new(TextEngineState::new()));
        state.borrow_mut().fonts.insert(
            7,
            FontEntry {
                active_shaped_refs: 1,
                caller_freed: false,
                cache_key: None,
            },
        );
        let engine = TextEngine::new(Rc::clone(&state));
        assert!(engine.is_font_valid(FontId(7)));
        assert!(!engine.is_font_valid(FontId(0)));
        assert!(!engine.is_font_valid(FontId(999)));

        // Deferred disposal (caller_freed with active shaped refs) must immediately report invalid.
        state.borrow_mut().fonts.get_mut(&7).unwrap().caller_freed = true;
        assert!(!engine.is_font_valid(FontId(7)));

        // Re-mark live and shut down cleanly.
        {
            let mut st = state.borrow_mut();
            st.fonts.get_mut(&7).unwrap().caller_freed = false;
            st.alive = false;
            st.fonts.clear();
        }
        assert!(!engine.is_font_valid(FontId(7)));
    }
}
