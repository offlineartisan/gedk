//! Pure Rust text backend. No text operation crosses the C++ bridge.
#[path = "font_source.rs"]
mod font_source;
#[path = "metrics.rs"]
mod metrics;
#[path = "raster.rs"]
mod raster;

use super::{
    CaretInfo, FontId, GlyphBitmap, GlyphFormat, SelectionSpan, ShapedGlyph, TextDirection,
};
use crate::{PlatformError, Rect, Result};
use harfrust::{BufferFlags, Direction, Feature, ShapeOptions, ShaperData, UnicodeBuffer};
use icu_segmenter::{GraphemeClusterSegmenter, LineSegmenter, WordSegmenter};
use skrifa::{
    FontRef, MetadataProvider,
    prelude::{LocationRef, Size},
    raw::TableProvider,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use unicode_bidi::{BidiInfo, Level};
use unicode_script::{Script, UnicodeScript};

const VALID: u16 = 1;
const RTL: u16 = 2;
const VIRTUAL: u16 = 4;
const SPACE: u16 = 8;
const HARD: u16 = 16;
const SOFT: u16 = 32;
const PUNCT: u16 = 256;

struct Font {
    bytes: Vec<u8>,
    index: u32,
    shaper: ShaperData,
    mapping: skrifa::charmap::MappingIndex,
    family: String,
    attributes: skrifa::attribute::Attributes,
    fallback_choices: RefCell<HashMap<String, HashMap<char, Option<FontId>>>>,
    hinting_none: Cell<bool>,
    /// Position in the design space of a variable font; empty selects the default instance.
    location: RefCell<skrifa::instance::Location>,
    instance: RefCell<Option<harfrust::ShaperInstance>>,
    /// Shape with the font's own advances at 1/1024 px, at every size.
    linear_metrics: Cell<bool>,
    /// Multiplies every requested size: 1.0 unless the font stands for a fractional size.
    size_scale: Cell<f32>,
    /// Draw glyphs at the quarter-pixel phase of their pen position, at every size.
    subpixel_positioning: Cell<bool>,
    ink_clip: Cell<bool>,
}
impl Font {
    fn face(&self) -> FontRef<'_> {
        FontRef::from_index(&self.bytes, self.index).expect("validated font")
    }
    fn family(&self) -> &str {
        &self.family
    }
    fn bitmap_size(&self, size: u32) -> Option<(f32, f32)> {
        let font = self.face();
        let average = font.os2().ok()?.x_avg_char_width() as f32;
        let em = font.head().ok()?.units_per_em() as f32;
        let ppem = font
            .bitmap_strikes()
            .iter()
            .min_by_key(|s| (size as f32 - (s.ppem() * average / em).round().max(1.)).abs() as u32)?
            .ppem();
        Some((ppem, size as f32 / (ppem * average / em).round().max(1.)))
    }
    fn metrics(&self, size: u32) -> (f32, f32) {
        let font = self.face();
        if let Some((ppem, scale)) = self.bitmap_size(size)
            && let Ok(cblc) = font.cblc()
            && let Some(strike) = cblc
                .bitmap_sizes()
                .iter()
                .find(|s| s.ppem_y() as f32 == ppem)
        {
            return (
                strike.hori().ascender() as f32 * scale,
                -strike.hori().descender() as f32 * scale,
            );
        }
        let scale = size as f32 / font.head().map(|h| h.units_per_em()).unwrap_or(1000) as f32;
        if let Ok(hhea) = font.hhea() {
            (
                (hhea.ascender().to_i16() as f32 * scale).ceil(),
                (-hhea.descender().to_i16() as f32 * scale).ceil(),
            )
        } else {
            let m = font.metrics(Size::new(size as f32), LocationRef::default());
            (m.ascent.ceil(), -m.descent.floor())
        }
    }
}

pub(crate) struct Engine {
    serial: Cell<u64>,
    raster_cache: RefCell<raster::Cache>,
    fonts: RefCell<HashMap<FontId, Rc<Font>>>,
    fallback: RefCell<HashMap<(PathBuf, u32), FontId>>,
    source: RefCell<Option<font_source::FontSource>>,
}
impl Engine {
    pub fn new() -> Self {
        Self {
            serial: Cell::new(1 << 63),
            raster_cache: RefCell::new(raster::Cache::default()),
            fonts: RefCell::new(HashMap::new()),
            fallback: RefCell::new(HashMap::new()),
            source: RefCell::new(None),
        }
    }
    pub fn next_id(&self) -> u64 {
        let id = self.serial.get();
        self.serial.set(id + 1);
        id
    }
    pub fn clear(&self) {
        self.raster_cache.borrow_mut().clear();
        self.fonts.borrow_mut().clear();
        self.fallback.borrow_mut().clear();
    }
    pub fn load_font(&self, bytes: &[u8], index: u32) -> Result<FontId> {
        let face = FontRef::from_index(bytes, index)
            .map_err(|e| PlatformError::TextError(format!("invalid font: {e}")))?;
        let shaper = ShaperData::new(&face);
        let mapping = skrifa::charmap::MappingIndex::new(&face);
        let attributes = face.attributes();
        let family = face
            .localized_strings(skrifa::raw::types::NameId::FAMILY_NAME)
            .next()
            .map(|s| s.to_string())
            .unwrap_or_default();
        let id = FontId(self.next_id());
        self.fonts.borrow_mut().insert(
            id,
            Rc::new(Font {
                bytes: bytes.to_vec(),
                index,
                shaper,
                mapping,
                family,
                attributes,
                fallback_choices: RefCell::new(HashMap::new()),
                hinting_none: Cell::new(false),
                location: RefCell::new(skrifa::instance::Location::default()),
                instance: RefCell::new(None),
                linear_metrics: Cell::new(false),
                size_scale: Cell::new(1.0),
                subpixel_positioning: Cell::new(false),
                ink_clip: Cell::new(false),
            }),
        );
        Ok(id)
    }
    pub fn free_font(&self, font: FontId) {
        self.raster_cache.borrow_mut().free_font(font);
        self.fonts.borrow_mut().remove(&font);
    }
    pub fn font_bytes_eq(&self, id: FontId, bytes: &[u8]) -> bool {
        self.fonts
            .borrow()
            .get(&id)
            .is_some_and(|font| font.bytes.as_slice() == bytes)
    }
    fn font(&self, id: FontId) -> Result<Rc<Font>> {
        self.fonts
            .borrow()
            .get(&id)
            .cloned()
            .ok_or(PlatformError::InvalidFont(id))
    }
    fn source<R>(&self, f: impl FnOnce(&font_source::FontSource) -> R) -> R {
        let mut source = self.source.borrow_mut();
        f(source.get_or_insert_with(font_source::FontSource::new))
    }
    pub fn system_fonts(&self) -> Result<Vec<String>> {
        Ok(self.source(|s| s.families()))
    }
    pub fn system_font_face(
        &self,
        family: &str,
        weight: i32,
        stretch: i32,
        italic: bool,
    ) -> Result<Option<(PathBuf, u32)>> {
        Ok(self.source(|s| {
            s.best_match(family, "", None, weight, stretch, italic)
                .map(|f| (f.path.clone(), f.index))
        }))
    }
    pub fn system_font_path(
        &self,
        family: &str,
        weight: i32,
        stretch: i32,
        italic: bool,
    ) -> Result<Option<PathBuf>> {
        Ok(self
            .system_font_face(family, weight, stretch, italic)?
            .map(|(path, _)| path))
    }
    pub fn system_font_paths_for_text(
        &self,
        family: &str,
        text: &str,
        locale: Option<&str>,
        weight: i32,
        stretch: i32,
        italic: bool,
    ) -> Result<Vec<PathBuf>> {
        Ok(self.source(|s| {
            s.fallback(family, text, locale, weight, stretch, italic)
                .into_iter()
                .map(|f| f.path.clone())
                .collect()
        }))
    }
    fn fallback_font(&self, base: &Font, c: char, language: &str) -> Result<Option<FontId>> {
        if let Some(hit) = base
            .fallback_choices
            .borrow()
            .get(language)
            .and_then(|m| m.get(&c))
            .copied()
        {
            return Ok(hit);
        }
        let attrs = &base.attributes;
        let mut utf8 = [0; 4];
        let face = self.source(|s| {
            s.best_match(
                base.family(),
                c.encode_utf8(&mut utf8),
                Some(language),
                attrs.weight.value() as i32,
                attrs.stretch.percentage() as i32,
                attrs.style != skrifa::attribute::Style::Normal,
            )
            .map(|f| (f.path.clone(), f.index))
        });
        let id = if let Some(key) = face {
            let loaded = self.fallback.borrow().get(&key).copied();
            Some(if let Some(id) = loaded {
                id
            } else {
                let id = self.load_font(&std::fs::read(&key.0)?, key.1)?;
                self.fallback.borrow_mut().insert(key, id);
                id
            })
        } else {
            None
        };
        let mut choices = base.fallback_choices.borrow_mut();
        if let Some(cache) = choices.get_mut(language) {
            cache.insert(c, id);
        } else {
            choices.insert(language.to_owned(), HashMap::from([(c, id)]));
        }
        Ok(id)
    }
    pub fn set_hinting_none(&self, id: FontId) -> Result<()> {
        self.font(id)?.hinting_none.set(true);
        self.raster_cache.borrow_mut().free_font(id);
        Ok(())
    }
    pub fn set_variations(&self, id: FontId, variations: &[(&str, f32)]) -> Result<()> {
        let font = self.font(id)?;
        let face = font.face();
        let location = face.axes().location(variations.iter().copied());
        *font.instance.borrow_mut() = if variations.is_empty() {
            None
        } else {
            Some(harfrust::ShaperInstance::from_variations(
                &face,
                variations.iter().copied(),
            ))
        };
        *font.location.borrow_mut() = location;
        self.raster_cache.borrow_mut().free_font(id);
        Ok(())
    }
    pub fn set_linear_metrics(&self, id: FontId, enabled: bool) -> Result<()> {
        self.font(id)?.linear_metrics.set(enabled);
        Ok(())
    }
    pub fn set_size_scale(&self, id: FontId, scale: f32) -> Result<()> {
        if !(scale.is_finite() && scale > 0.0) {
            return Err(PlatformError::InvalidArgument(
                "font size scale must be positive".into(),
            ));
        }
        self.font(id)?.size_scale.set(scale);
        self.raster_cache.borrow_mut().free_font(id);
        Ok(())
    }
    pub fn set_subpixel_positioning(&self, id: FontId, enabled: bool) -> Result<()> {
        self.font(id)?.subpixel_positioning.set(enabled);
        self.raster_cache.borrow_mut().free_font(id);
        Ok(())
    }
    pub fn set_ink_clip(&self, id: FontId, enabled: bool) -> Result<()> {
        self.font(id)?.ink_clip.set(enabled);
        self.raster_cache.borrow_mut().free_font(id);
        Ok(())
    }
    pub fn subpixel_positioning(&self, id: FontId) -> bool {
        self.fonts
            .borrow()
            .get(&id)
            .is_some_and(|f| f.subpixel_positioning.get())
    }
    pub fn rasterize(&self, id: FontId, size: u32, glyph: i32) -> Result<Option<GlyphBitmap>> {
        let font = self.font(id)?;
        let location = font.location.borrow();
        if size == 0 || size > 16384 || glyph < 0 {
            return Err(PlatformError::InvalidArgument(
                "invalid glyph size or index".into(),
            ));
        }
        Ok(raster::Rasterizer::new(
            &font.bytes,
            font.index,
            size,
            &mut self.raster_cache.borrow_mut(),
            id,
            !font.hinting_none.get(),
            LocationRef::from(&*location),
        )
        .map(|r| {
            r.with_ppem(size as f32 * font.size_scale.get())
                .with_quarter_phases(font.subpixel_positioning.get())
                .with_ink_clip(font.ink_clip.get())
        })
        .and_then(|mut r| r.rasterize(glyph as u32)))
    }
    pub fn ensure(&self, buffer: &mut Buffer) -> Result<()> {
        if buffer.shaped {
            return Ok(());
        }
        let chars: Vec<char> = buffer.text.chars().collect();
        let bytes: Vec<usize> = buffer
            .text
            .char_indices()
            .map(|(i, _)| i)
            .chain([buffer.text.len()])
            .collect();
        let level = match buffer.direction {
            TextDirection::Auto => None,
            TextDirection::Ltr => Some(Level::ltr()),
            TextDirection::Rtl => Some(Level::rtl()),
        };
        let bidi = BidiInfo::new(&buffer.text, level);
        let span_fonts: Vec<_> = buffer
            .spans
            .iter()
            .map(|span| self.font(span.font))
            .collect::<Result<_>>()?;
        let span_faces: Vec<_> = span_fonts.iter().map(|font| font.face()).collect();
        let charmaps: Vec<_> = span_fonts
            .iter()
            .zip(&span_faces)
            .map(|(font, face)| font.mapping.charmap(face))
            .collect();
        let mut resolved = Vec::<(FontId, usize, Script)>::new();
        let mut span_no = 0;
        for (i, &c) in chars.iter().enumerate() {
            while span_no + 1 < buffer.spans.len() && i as i32 >= buffer.spans[span_no].end {
                span_no += 1;
            }
            let span = &buffer.spans[span_no];
            let font = &span_fonts[span_no];
            let id = if charmaps[span_no].map(c).is_some()
                || c.is_control()
                || matches!(c, '\u{200b}'..='\u{200f}' | '\u{fe00}'..='\u{fe0f}')
            {
                span.font
            } else {
                self.fallback_font(font, c, &span.language)?
                    .unwrap_or(span.font)
            };
            resolved.push((id, span_no, c.script()));
        }
        // Common and inherited script characters join the nearest script in their bidi run.
        for i in 0..resolved.len() {
            if matches!(
                resolved[i].2,
                Script::Common | Script::Inherited | Script::Unknown
            ) {
                let previous = (0..i).rev().find(|&j| {
                    !matches!(
                        resolved[j].2,
                        Script::Common | Script::Inherited | Script::Unknown
                    )
                });
                let next = (i + 1..resolved.len()).find(|&j| {
                    !matches!(
                        resolved[j].2,
                        Script::Common | Script::Inherited | Script::Unknown
                    )
                });
                if let Some(j) = previous.or(next) {
                    resolved[i].2 = resolved[j].2;
                } else {
                    resolved[i].2 = Script::Common;
                }
            }
        }
        buffer.glyphs.clear();
        buffer.ascent = 0.;
        buffer.descent = 0.;
        // Preserve primary-font metric contributions for every non-empty span even
        // when all characters in the span resolve to fallback fonts.
        let mut span_start = buffer.start;
        for (span, font) in buffer.spans.iter().zip(&span_fonts) {
            if span.end > span_start {
                let (asc, desc) = font.metrics(span.size);
                buffer.ascent = buffer.ascent.max(asc);
                buffer.descent = buffer.descent.max(desc);
            }
            span_start = span.end;
        }
        for paragraph in &bidi.paragraphs {
            let (mut levels, _) = bidi.visual_runs(paragraph, paragraph.range.clone());
            // Match ICU's ubidi visual-run level placement for explicit bidi
            // embeddings/overrides (LRE/RLE/LRO/RLO/PDF): an opening control joins
            // the level of the embedding it opens and PDF joins the level it closes.
            let p_start = bytes.partition_point(|b| *b < paragraph.range.start);
            let p_end = bytes.partition_point(|b| *b < paragraph.range.end);
            for ci in p_start..p_end {
                let c = chars[ci];
                let target_level = match c {
                    '\u{202a}' | '\u{202d}' | '\u{202b}' | '\u{202e}' => {
                        let wants_rtl = matches!(c, '\u{202b}' | '\u{202e}');
                        (ci + 1..p_end)
                            .find(|&j| {
                                !matches!(
                                    chars[j],
                                    '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                                )
                            })
                            .map(|j| levels[bytes[j]])
                            .filter(|lvl| lvl.is_rtl() == wants_rtl)
                    }
                    '\u{202c}' => (p_start..ci)
                        .rev()
                        .find(|&j| {
                            !matches!(
                                chars[j],
                                '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                            )
                        })
                        .map(|j| levels[bytes[j]]),
                    _ => None,
                };
                if let Some(lvl) = target_level {
                    for slot in &mut levels[bytes[ci]..bytes[ci + 1]] {
                        *slot = lvl;
                    }
                }
            }
            let mut run_ranges = Vec::new();
            let mut run_levels = Vec::new();
            let mut cursor = paragraph.range.start;
            while cursor < paragraph.range.end {
                let lvl = levels[cursor];
                let mut next = cursor + 1;
                while next < paragraph.range.end && levels[next] == lvl {
                    next += 1;
                }
                run_ranges.push(cursor..next);
                run_levels.push(lvl);
                cursor = next;
            }
            let visual_order = unicode_bidi::BidiInfo::reorder_visual(&run_levels);
            let runs: Vec<_> = visual_order
                .into_iter()
                .map(|idx| run_ranges[idx].clone())
                .collect();
            for run in runs {
                let start = bytes.partition_point(|b| *b < run.start);
                let end = bytes.partition_point(|b| *b < run.end);
                let rtl = levels[run.start].is_rtl();
                let mut pieces = Vec::new();
                let mut a = start;
                while a < end {
                    let mut b = a + 1;
                    while b < end && resolved[a] == resolved[b] {
                        b += 1;
                    }
                    pieces.push((a, b));
                    a = b;
                }
                if rtl {
                    pieces.reverse();
                }
                for (a, b) in pieces {
                    let (font_id, span_no, script) = resolved[a];
                    let span = &buffer.spans[span_no];
                    let font = self.font(font_id)?;
                    let face = font.face();
                    let mut input = UnicodeBuffer::new();
                    input.set_direction(if rtl {
                        Direction::RightToLeft
                    } else {
                        Direction::LeftToRight
                    });
                    if let Ok(script) = harfrust::Script::from_iso15924_tag(harfrust::Tag::new(
                        &script.as_iso15924_tag().to_be_bytes(),
                    ))
                    .ok_or(())
                    {
                        input.set_script(script);
                    }
                    if let Ok(language) = span.language.parse() {
                        input.set_language(language);
                    }
                    let mut flags = BufferFlags::PRODUCE_SAFE_TO_INSERT_TATWEEL;
                    if a == 0 {
                        flags |= BufferFlags::BEGINNING_OF_TEXT;
                    }
                    if b == chars.len() {
                        flags |= BufferFlags::END_OF_TEXT;
                    }
                    input.set_flags(flags);
                    input.set_pre_context(&buffer.text[..bytes[a]]);
                    input.set_post_context(&buffer.text[bytes[b]..]);
                    for (cp, &c) in chars.iter().enumerate().take(b).skip(a) {
                        input.add(c, cp as u32);
                    }
                    let features: Vec<Feature> = span
                        .features
                        .split(',')
                        .filter_map(|s| {
                            let s = s.trim();
                            if s.is_empty() {
                                return None;
                            }
                            s.parse().ok()
                        })
                        .collect();
                    let bitmap_size = font.bitmap_size(span.size);
                    let (shape_ppem, output_scale) =
                        bitmap_size.unwrap_or((span.size as f32 * font.size_scale.get(), 1.));
                    let instance = font.instance.borrow();
                    let shaper = font
                        .shaper
                        .shaper(&face)
                        .instance(instance.as_ref())
                        .build();
                    // Positions come back in 1/`unit` px. Linear metrics take the font's own
                    // advances at a finer grain than the 26.6 grid of the hinting-era path.
                    let linear = bitmap_size.is_none() && font.linear_metrics.get();
                    let unit = if linear { 1024. } else { 64. };
                    let mut metrics = metrics::Metrics::new(
                        (shape_ppem * 64.) as i32,
                        face.head().map(|h| h.units_per_em()).unwrap_or(1000),
                    );
                    let mut options = ShapeOptions::new()
                        .scale(Some((shape_ppem * unit) as i32))
                        .features(&features);
                    if bitmap_size.is_none() && !linear {
                        options = options.font_funcs(Some(&mut metrics));
                    }
                    let output = shaper.shape(input, options);
                    let info = output.glyph_infos();
                    let pos = output.glyph_positions();
                    let mut cluster_ends: Vec<_> = info
                        .iter()
                        .map(|i| i.cluster as i32)
                        .chain([b as i32])
                        .collect();
                    cluster_ends.sort_unstable();
                    cluster_ends.dedup();
                    let mut remainder = 0f32;
                    let mut g = 0;
                    while g < info.len() {
                        let mut stop = g + 1;
                        while stop < info.len() && info[stop].cluster == info[g].cluster {
                            stop += 1;
                        }
                        let cp = info[g].cluster as i32;
                        let end_cp = cluster_ends[cluster_ends.partition_point(|v| *v <= cp)];
                        for k in g..stop {
                            let c = chars[info[k].cluster as usize];
                            let zero = c.is_control()
                                || matches!(c, '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}');
                            let mut flags = 0;
                            if k == g {
                                flags |= VALID | if rtl { RTL } else { 0 };
                            }
                            let hb_flags = info[k].flags();
                            if hb_flags.contains(harfrust::GlyphFlags::UNSAFE_TO_BREAK) {
                                flags |= 1024;
                            }
                            if hb_flags.contains(harfrust::GlyphFlags::SAFE_TO_INSERT_TATWEEL) {
                                flags |= 3072;
                            }
                            if c.is_whitespace() {
                                remainder = 0.;
                            }
                            let raw_advance = if zero {
                                0.
                            } else {
                                pos[k].x_advance as f32 / unit * output_scale
                            };
                            let subpixel = linear || span.size <= 20 || output_scale != 1.;
                            let x_off = if subpixel {
                                pos[k].x_offset as f32 / unit * output_scale
                            } else {
                                (remainder + pos[k].x_offset as f32 / unit * output_scale).round()
                            };
                            let advance = if subpixel {
                                raw_advance
                            } else {
                                let full = remainder + raw_advance;
                                let rounded = full.round();
                                remainder = full - rounded;
                                rounded
                            };
                            buffer.glyphs.push(ShapedGlyph {
                                start: cp,
                                end: end_cp,
                                glyph_index: if zero { 0 } else { info[k].glyph_id as i32 },
                                font_id,
                                font_size: span.size as i32,
                                x_off: if zero { 0. } else { x_off },
                                y_off: if zero {
                                    0.
                                } else {
                                    -(pos[k].y_offset as f32 / unit * output_scale).round()
                                },
                                advance,
                                count: if k == g { (stop - g).min(255) as u8 } else { 0 },
                                repeat: 1,
                                flags,
                            });
                        }
                        g = stop;
                    }
                    let (asc, desc) = font.metrics(span.size);
                    buffer.ascent = buffer.ascent.max(asc);
                    buffer.descent = buffer.descent.max(desc);
                }
            }
        }
        buffer.shaped = true;
        Ok(())
    }
    pub fn metrics(&self, b: &mut Buffer) -> Result<(f32, f32, f32, f32)> {
        self.ensure(b)?;
        Ok((
            b.width().ceil(),
            (b.ascent + b.descent).ceil(),
            b.ascent,
            b.descent,
        ))
    }
    pub fn glyphs(&self, b: &mut Buffer) -> Result<Vec<ShapedGlyph>> {
        self.ensure(b)?;
        Ok(b.glyphs.clone())
    }
    fn update_breaks(&self, b: &mut Buffer) -> Result<()> {
        self.ensure(b)?;
        if b.breaks_valid {
            return Ok(());
        }
        let to_cp = |byte: usize| b.text[..byte].chars().count() as i32;
        let breaks: Vec<_> = LineSegmenter::new_auto(Default::default())
            .segment_str(&b.text)
            .map(to_cp)
            .collect();
        let chars: Vec<_> = b.text.chars().collect();
        let mut updated = Vec::new();
        let mut i = 0;
        while i < b.glyphs.len() {
            let mut g = b.glyphs[i];
            if g.count == 0 {
                updated.push(g);
                i += 1;
                continue;
            }
            let c = chars[(g.start - b.start) as usize];
            let is_space = c.is_whitespace() || c == '\u{200b}';
            if is_space {
                g.flags |= SPACE;
            }
            if matches!(c, '\t' | '\u{b}') {
                g.flags |= 64;
            }
            if c == '\u{ad}' {
                g.flags |= 8192;
            }
            if punctuation(c) && c != '_' {
                g.flags |= PUNCT;
            }
            if c == '_' {
                g.flags |= 512;
            }
            let at_break = breaks.contains(&(g.end - b.start));
            if at_break && hard_break(c) {
                g.flags |= HARD;
            } else if at_break && (is_space || c == '\u{ad}') {
                g.flags |= SOFT;
            }
            let virtual_break = at_break && !is_space && g.end != b.end() && c != '\u{ad}';
            let mut marker = g;
            marker.glyph_index = 0;
            marker.x_off = 0.;
            marker.y_off = 0.;
            marker.advance = 0.;
            marker.count = 1;
            marker.flags = VIRTUAL | SPACE | SOFT | (g.flags & (RTL | PUNCT));
            if virtual_break && g.flags & RTL != 0 {
                updated.push(marker);
            }
            updated.push(g);
            for j in 1..g.count as usize {
                updated.push(b.glyphs[i + j]);
            }
            if virtual_break && g.flags & RTL == 0 {
                updated.push(marker);
            }
            i += g.count as usize;
        }
        b.glyphs = updated;
        b.breaks_valid = true;
        Ok(())
    }
    pub fn breaks(&self, b: &mut Buffer, kind: i32, width: f32) -> Result<Vec<i32>> {
        self.ensure(b)?;
        if kind == super::TEXT_BREAK_GRAPHEME {
            return Ok(GraphemeClusterSegmenter::new()
                .segment_str(&b.text)
                .skip(1)
                .map(|i| b.start + b.text[..i].chars().count() as i32)
                .collect());
        }
        self.update_breaks(b)?;
        if kind == super::TEXT_BREAK_WORD {
            self.update_justification(b)?;
        }
        let mut logical = b.glyphs.clone();
        logical.sort_by_key(|g| (g.start, g.end));
        if kind == super::TEXT_BREAK_WORD {
            let mut words = Vec::new();
            let mut start = b.start;
            let mut prev_end = b.start;
            for g in &logical {
                if g.count > 0 && g.flags & (SPACE | PUNCT) != 0 && g.flags & VIRTUAL == 0 {
                    if start < prev_end {
                        words.extend([start, prev_end]);
                    }
                    start = g.end;
                }
                prev_end = g.end;
            }
            if !logical.is_empty() && start != b.end() {
                words.extend([start, b.end()]);
            }
            return Ok(words);
        }
        let mut lines = Vec::new();
        let mut start = b.start;
        let mut used = 0.;
        let mut previous: Option<usize> = None;
        let mut i = 0;
        while i < logical.len() {
            let g = logical[i];
            if g.count > 0 {
                let adv: f32 = logical[i..]
                    .iter()
                    .take_while(|x| x.start == g.start && x.end == g.end)
                    .map(|x| x.advance * x.repeat as f32)
                    .sum();
                if width > 0.
                    && used + adv > width
                    && let Some(last) = previous
                {
                    let end = logical[last].end;
                    lines.extend([start, end]);
                    start = end;
                    used = 0.;
                    previous = None;
                    i = last + 1;
                    continue;
                }
                if g.flags & HARD != 0 {
                    lines.extend([start, g.end]);
                    start = g.end;
                    used = 0.;
                    previous = None;
                    i += 1;
                    continue;
                }
                previous = Some(i);
            }
            used += g.advance * g.repeat as f32;
            i += 1;
        }
        if start < b.end() || lines.is_empty() {
            lines.extend([start, b.end()]);
        }
        Ok(lines)
    }
    fn update_justification(&self, b: &mut Buffer) -> Result<()> {
        if b.justification_valid {
            return Ok(());
        }
        let chars: Vec<_> = b.text.chars().collect();
        let boundaries: Vec<_> = WordSegmenter::new_auto(Default::default())
            .segment_str(&b.text)
            .map(|i| b.text[..i].chars().count())
            .collect();
        let mut positions = Vec::new();
        for w in boundaries.windows(2) {
            if let Some(p) = kashida(&chars[w[0]..w[1]]) {
                positions.push((w[0] + p) as i32 + b.start);
            }
        }
        let mut i = 0;
        while i < b.glyphs.len() {
            let g = b.glyphs[i];
            if g.count > 0
                && positions.contains(&g.start)
                && g.flags & VALID != 0
                && (i == 0 || b.glyphs[i - 1].flags & 2048 != 0)
            {
                let font = self.font(g.font_id)?;
                let face = font.face();
                if let Some(id) = face.charmap().map('\u{640}') {
                    let mut marker = g;
                    marker.glyph_index = id.to_u32() as i32;
                    marker.count = 1;
                    marker.repeat = 0;
                    marker.flags = VALID | RTL | VIRTUAL | 128;
                    marker.x_off = 0.;
                    marker.advance = face
                        .glyph_metrics(Size::new(g.font_size as f32), LocationRef::default())
                        .advance_width(id)
                        .map(|v| {
                            if g.font_size <= 20 {
                                (v * 64.).round() / 64.
                            } else {
                                v.round()
                            }
                        })
                        .unwrap_or(0.);
                    b.glyphs.insert(i, marker);
                    i += 1;
                }
            }
            i += g.count.max(1) as usize;
        }
        b.justification_valid = true;
        Ok(())
    }
    pub fn substr(&self, b: &mut Buffer, start: i32, length: i32) -> Result<Buffer> {
        self.ensure(b)?;
        let end = start
            .checked_add(length)
            .ok_or_else(|| PlatformError::TextError("substring overflow".into()))?;
        if start < b.start || length < 0 || end > b.end() {
            return Err(PlatformError::TextError(
                "substring outside shaped range".into(),
            ));
        }
        let text: String = b
            .text
            .chars()
            .skip((start - b.start) as usize)
            .take(length as usize)
            .collect();
        let mut sub = Buffer::new(b.direction);
        sub.text = text;
        sub.start = start;
        sub.spans = b.spans.clone();
        sub.glyphs = b
            .glyphs
            .iter()
            .filter(|g| g.start >= start && g.end <= end)
            .copied()
            .collect();
        // Activate a terminal discretionary soft hyphen (`U+00AD`) at a line-slice boundary.
        for g in &mut sub.glyphs {
            if g.end == end && (g.flags & 8192) != 0 && (g.flags & VIRTUAL) == 0 {
                let mut font_id = g.font_id;
                let mut font = self.font(font_id)?;
                let mut gid = font.mapping.charmap(&font.face()).map('\u{00ad}');
                if gid.is_none()
                    && let Some(fb_id) = self.fallback_font(&font, '\u{00ad}', "")?
                {
                    let fb_font = self.font(fb_id)?;
                    if let Some(fb_gid) = fb_font.mapping.charmap(&fb_font.face()).map('\u{00ad}') {
                        font_id = fb_id;
                        font = fb_font;
                        gid = Some(fb_gid);
                    }
                }
                if let Some(gid) = gid {
                    let face = font.face();
                    let bitmap_size = font.bitmap_size(g.font_size as u32);
                    let (shape_ppem, output_scale) =
                        bitmap_size.unwrap_or((g.font_size as f32, 1.));
                    let adv = face
                        .glyph_metrics(
                            Size::new(shape_ppem),
                            LocationRef::from(&*font.location.borrow()),
                        )
                        .advance_width(gid)
                        .unwrap_or(0.)
                        * output_scale;
                    g.font_id = font_id;
                    g.glyph_index = gid.to_u32() as i32;
                    g.advance = if g.font_size <= 20 || output_scale != 1. {
                        (adv * 64.).round() / 64.
                    } else {
                        adv.round()
                    };
                }
            }
        }
        if let Some(first) = sub.glyphs.first_mut()
            && first.x_off < 0.
        {
            sub.width_correction = -first.x_off;
            first.advance -= first.x_off;
            first.x_off = 0.;
        }
        sub.shaped = true;
        sub.breaks_valid = b.breaks_valid;
        sub.paragraph = Some(
            b.paragraph
                .clone()
                .unwrap_or_else(|| Rc::new((b.text.clone(), b.start))),
        );
        if !sub.glyphs.is_empty() {
            let mut span_start = b.start;
            for span in &sub.spans {
                if span.end > start && span_start < end {
                    let (asc, desc) = self.font(span.font)?.metrics(span.size);
                    sub.ascent = sub.ascent.max(asc);
                    sub.descent = sub.descent.max(desc);
                }
                span_start = span.end;
            }
        }
        for g in &sub.glyphs {
            let (asc, desc) = self.font(g.font_id)?.metrics(g.font_size as u32);
            sub.ascent = sub.ascent.max(asc);
            sub.descent = sub.descent.max(desc);
        }
        Ok(sub)
    }
    pub fn carets(&self, b: &mut Buffer, position: i32) -> Result<CaretInfo> {
        self.ensure(b)?;
        let mut result = CaretInfo {
            leading_caret: Rect::new(0., 0., 0., 0.),
            trailing_caret: Rect::new(0., 0., 0., 0.),
            leading_direction: TextDirection::Auto,
            trailing_direction: TextDirection::Auto,
        };
        let half = (b.ascent + b.descent) / 2.;
        let mut off = 0.;
        for (i, g) in b.glyphs.iter().enumerate() {
            if g.count > 0 && g.flags & VIRTUAL == 0 && g.end > g.start {
                let adv = cluster_advance(&b.glyphs, i);
                let char_adv = adv / (g.end - g.start) as f32;
                let rtl = g.flags & RTL != 0;
                let dir = if rtl {
                    TextDirection::Rtl
                } else {
                    TextDirection::Ltr
                };
                if position == g.start {
                    result.trailing_caret = Rect::new(
                        off + if rtl { adv } else { 0. },
                        -b.ascent,
                        if rtl { -char_adv } else { char_adv },
                        if g.start == b.start { half * 2. } else { half },
                    );
                    result.trailing_direction = dir;
                }
                if position == g.end {
                    result.leading_caret = Rect::new(
                        off + if rtl { 0. } else { adv },
                        if g.end == b.end() {
                            -b.ascent
                        } else {
                            -b.ascent + half
                        },
                        if rtl { char_adv } else { -char_adv },
                        if g.end == b.end() { half * 2. } else { half },
                    );
                    result.leading_direction = dir;
                }
                if position > g.start && position < g.end {
                    let cr = Rect::new(
                        off + char_adv
                            * if rtl {
                                (g.end - position) as f32
                            } else {
                                (position - g.start) as f32
                            },
                        -b.ascent,
                        if rtl { -char_adv } else { char_adv },
                        half * 2.,
                    );
                    result.leading_caret = cr;
                    result.trailing_caret = cr;
                }
            }
            off += g.advance * g.repeat as f32;
        }
        Ok(result)
    }
    pub fn selection(&self, b: &mut Buffer, a: i32, z: i32) -> Result<Vec<SelectionSpan>> {
        self.ensure(b)?;
        if a == z {
            return Ok(Vec::new());
        }
        let (start, end) = (a.min(z), a.max(z));
        let mut off = 0.;
        let mut out: Vec<SelectionSpan> = Vec::new();
        for (i, g) in b.glyphs.iter().enumerate() {
            if g.count > 0
                && (g.glyph_index != 0 || g.flags & SPACE != 0)
                && g.start < end
                && g.end > start
            {
                let adv = cluster_advance(&b.glyphs, i);
                let unit = adv / (g.end - g.start) as f32;
                let lo = start.max(g.start);
                let hi = end.min(g.end);
                let (left, right) = if g.flags & RTL != 0 {
                    (
                        off + unit * (g.end - hi) as f32,
                        off + unit * (g.end - lo) as f32,
                    )
                } else {
                    (
                        off + unit * (lo - g.start) as f32,
                        off + unit * (hi - g.start) as f32,
                    )
                };
                if let Some(last) = out.last_mut().filter(|l| (l.end - left).abs() < 0.00001) {
                    last.end = right
                } else {
                    out.push(SelectionSpan {
                        start: left,
                        end: right,
                    });
                }
            }
            off += g.advance * g.repeat as f32;
        }
        Ok(out)
    }
    pub fn hit_test(&self, b: &mut Buffer, coord: f32) -> Result<i32> {
        self.ensure(b)?;
        let Some(first) = b.glyphs.first() else {
            return Ok(0);
        };
        if coord.floor() <= 0. {
            return Ok(if first.flags & RTL != 0 {
                first.end
            } else {
                first.start
            });
        }
        if coord.ceil() >= b.width().ceil() {
            let last = b.glyphs.last().unwrap();
            return Ok(if last.flags & RTL != 0 {
                last.start
            } else {
                last.end
            });
        }
        let mut off = 0.;
        for (i, g) in b.glyphs.iter().enumerate() {
            if g.count > 0 {
                let adv = cluster_advance(&b.glyphs, i);
                if coord >= off && coord < off + adv {
                    if g.flags & VIRTUAL != 0 {
                        return Ok(if g.flags & RTL != 0 { g.end } else { g.start });
                    }
                    let step =
                        (((coord - off) / adv) * (g.end - g.start) as f32 + 0.5).floor() as i32;
                    return Ok(if g.flags & RTL != 0 {
                        g.end - step
                    } else {
                        g.start + step
                    });
                }
            }
            off += g.advance * g.repeat as f32;
        }
        Ok(-1)
    }
    pub fn step(&self, b: &mut Buffer, position: i32, next: bool) -> Result<i32> {
        self.ensure(b)?;
        Ok(b.glyphs
            .iter()
            .find(|g| {
                if next {
                    position >= g.start && position < g.end
                } else {
                    position > g.start && position <= g.end
                }
            })
            .map(|g| if next { g.end } else { g.start })
            .unwrap_or(position))
    }
    pub fn dominant(&self, b: &mut Buffer, a: i32, z: i32) -> Result<TextDirection> {
        self.ensure(b)?;
        let mut score = 0;
        for g in &b.glyphs {
            if g.count > 0 && g.end > a.min(z) && g.start < a.max(z) {
                score += if g.flags & RTL != 0 { -1 } else { 1 };
            }
        }
        Ok(if a == z || score == 0 {
            TextDirection::Auto
        } else if score > 0 {
            TextDirection::Ltr
        } else {
            TextDirection::Rtl
        })
    }
}

#[derive(Clone)]
struct Span {
    font: FontId,
    size: u32,
    end: i32,
    language: String,
    features: String,
}
pub(crate) struct Buffer {
    pub text: String,
    pub start: i32,
    direction: TextDirection,
    spans: Vec<Span>,
    pub glyphs: Vec<ShapedGlyph>,
    shaped: bool,
    breaks_valid: bool,
    justification_valid: bool,
    width_correction: f32,
    ascent: f32,
    descent: f32,
    pub paragraph: Option<Rc<(String, i32)>>,
}
impl Buffer {
    pub fn new(direction: TextDirection) -> Self {
        Self {
            text: String::new(),
            start: 0,
            direction,
            spans: Vec::new(),
            glyphs: Vec::new(),
            shaped: false,
            breaks_valid: false,
            justification_valid: false,
            width_correction: 0.,
            ascent: 0.,
            descent: 0.,
            paragraph: None,
        }
    }
    pub fn add(
        &mut self,
        text: &str,
        font: FontId,
        size: u32,
        language: Option<&str>,
        features: Option<&str>,
    ) -> Result<()> {
        if size == 0 || size > 16384 {
            return Err(PlatformError::TextError(
                "font size outside supported range".into(),
            ));
        }
        if self.paragraph.is_some() {
            return Err(PlatformError::TextError(
                "cannot append to a paragraph slice".into(),
            ));
        }
        self.text.push_str(text);
        if !text.is_empty() {
            self.spans.push(Span {
                font,
                size,
                end: self.end(),
                language: language.unwrap_or("").into(),
                features: features.unwrap_or("").into(),
            });
        }
        self.shaped = false;
        self.breaks_valid = false;
        self.justification_valid = false;
        Ok(())
    }
    pub fn end(&self) -> i32 {
        self.start + self.text.chars().count() as i32
    }
    fn width(&self) -> f32 {
        self.glyphs
            .iter()
            .map(|g| g.advance * g.repeat as f32)
            .sum::<f32>()
            - self.width_correction
    }
}
fn cluster_advance(glyphs: &[ShapedGlyph], i: usize) -> f32 {
    glyphs[i..]
        .iter()
        .take(glyphs[i].count as usize)
        .map(|g| g.advance * g.repeat as f32)
        .sum()
}
fn hard_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}
fn punctuation(c: char) -> bool {
    use unicode_general_category::{GeneralCategory::*, get_general_category};
    matches!(
        get_general_category(c),
        ConnectorPunctuation
            | DashPunctuation
            | OpenPunctuation
            | ClosePunctuation
            | InitialPunctuation
            | FinalPunctuation
            | OtherPunctuation
    )
}

// Prefer a connection before alef, then before reh; explicit tatweel wins.
// Transparent combining marks do not terminate the joining context.
fn kashida(word: &[char]) -> Option<usize> {
    let mut best = None;
    let mut priority = 100;
    for (i, &c) in word.iter().enumerate() {
        let rank = match c {
            '\u{640}' => 0,
            '\u{633}' | '\u{634}' | '\u{635}' | '\u{636}' if i + 1 < word.len() => 1,
            '\u{629}' | '\u{62f}' | '\u{630}' => 2,
            '\u{627}' | '\u{622}' | '\u{623}' | '\u{625}' => 3,
            '\u{648}' => 5,
            '\u{631}' | '\u{632}' => 6,
            _ => continue,
        };
        if rank <= priority
            && (rank <= 1
                || i > 0
                    && !matches!(
                        word[i - 1],
                        '\u{627}' | '\u{62f}' | '\u{630}' | '\u{631}' | '\u{632}' | '\u{648}' | ' '
                    ))
        {
            best = Some(if rank <= 1 { i } else { i - 1 });
            priority = rank;
        }
    }
    best
}

#[cfg(feature = "accessibility")]
impl Engine {
    pub fn text_runs(&self, b: &mut Buffer) -> Result<super::TextRuns> {
        self.update_breaks(b)?;
        let words = if let Some(paragraph) = &b.paragraph {
            // Compute word boundaries against the unwrapped parent paragraph so
            // mid-word soft-wrap continuation lines do not gain a false word start.
            let mut result = Vec::new();
            let mut word_start: Option<i32> = None;
            let mut last_idx = paragraph.1;
            for (i, c) in paragraph.0.chars().enumerate() {
                let idx = paragraph.1 + i as i32;
                let is_sep = c.is_whitespace() || c == '\u{200b}' || (punctuation(c) && c != '_');
                if is_sep {
                    if let Some(ws) = word_start.take() {
                        result.extend([ws, idx]);
                    }
                } else if word_start.is_none() {
                    word_start = Some(idx);
                }
                last_idx = idx + 1;
            }
            if let Some(ws) = word_start {
                result.extend([ws, last_idx]);
            }
            result
        } else {
            self.breaks(b, super::TEXT_BREAK_WORD, 0.)?
        };
        let chars: Vec<_> = b.text.chars().collect();
        let mut groups: Vec<(i32, i32, i32, i32, FontId, i32, bool)> = Vec::new();
        for (i, g) in b.glyphs.iter().enumerate() {
            if g.count == 0 || g.flags & VIRTUAL != 0 {
                continue;
            }
            let rtl = g.flags & RTL != 0;
            let glyph_end = (i + g.count as usize) as i32;
            let join = groups.last_mut().filter(|r| {
                r.4 == g.font_id
                    && r.5 == g.font_size
                    && r.6 == rtl
                    && if rtl { g.end == r.0 } else { g.start == r.1 }
            });
            if let Some(r) = join {
                r.0 = r.0.min(g.start);
                r.1 = r.1.max(g.end);
                r.3 = glyph_end;
            } else {
                groups.push((
                    g.start,
                    g.end,
                    i as i32,
                    glyph_end,
                    g.font_id,
                    g.font_size,
                    rtl,
                ));
            }
        }
        let mut runs = Vec::with_capacity(groups.len());
        for (start, end, glyph_start, glyph_end, font_id, font_size, rtl) in groups {
            let text: String = chars[(start - b.start) as usize..(end - b.start) as usize]
                .iter()
                .collect();
            let breaks: Vec<i32> = GraphemeClusterSegmenter::new()
                .segment_str(&text)
                .skip(1)
                .map(|byte| text[..byte].chars().count() as i32)
                .collect();
            let font = self.font(font_id)?;
            let attrs = font.face().attributes();
            let language = b
                .spans
                .iter()
                .find(|s| start < s.end)
                .map(|s| s.language.clone())
                .unwrap_or_default();
            runs.push(super::TextRun {
                start,
                end,
                glyph_start,
                glyph_end,
                rtl,
                italic: attrs.style != skrifa::attribute::Style::Normal,
                font_size: font_size as f32,
                font_weight: attrs.weight.value(),
                text,
                family: font.family().to_string(),
                language,
                breaks,
            });
        }
        Ok(super::TextRuns {
            runs,
            words,
            range_end: b.end(),
            sliced: b.paragraph.is_some(),
        })
    }
}
