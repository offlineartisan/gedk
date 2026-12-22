//! Shaped text element backed by [`gedk_platform::TextEngine`] (with fallback metrics for
//! pure unit tests), supporting HarfRust/ICU4X shaping, UAX #14 line wrapping at grapheme-safe
//! cluster boundaries, explicit `\n` breaks, `whitespace_nowrap()`, clipping truncation,
//! solid/wavy underlines, and AccessKit `StaticText`.

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;
use std::ops::Range;
use std::rc::Rc;

use gedk_platform::{
    AccessibilityRole, CaretInfo, FontId, Rect, SelectionSpan, ShapedGlyph, ShapedText,
    TextDirection, TextEngine,
};
use taffy::prelude::AvailableSpace;

use crate::a11y::AccessibilityNodeSpec;
use crate::app::{App, FxHashMap, ShapedTextRun};
use crate::element::{AnyElement, Element, ElementId, GlobalElementId, IntoElement};
use crate::elements::caret_nav::{VisualGrapheme, order_split_carets};
use crate::geometry::{Bounds, Length, Pixels, Size, px};
use crate::layout::LayoutId;
use crate::style::{SharedString, Style, UnderlineStyle, WhiteSpace};
use crate::window::Window;

/// Text leaf element shaped with [`TextEngine`] and rendered into [`gedk_platform::Scene`].
pub struct TextElement {
    text: SharedString,
    emit_a11y: bool,
    truncate: bool,
    break_words: bool,
    white_space_override: Option<WhiteSpace>,
}

impl TextElement {
    /// Constructs an accessible [`TextElement`] that publishes an AccessKit `StaticText` node
    /// by default. Call [`Self::decorative`] to omit decorative text from the accessibility tree.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: SharedString::from(text.into()),
            emit_a11y: true,
            truncate: false,
            break_words: false,
            white_space_override: None,
        }
    }

    /// Constructs a [`TextElement`] directly from a [`SharedString`] without copying static text.
    /// Publishes an AccessKit `StaticText` node by default; call [`Self::decorative`] to opt out.
    pub fn from_shared(text: SharedString) -> Self {
        Self {
            text,
            emit_a11y: true,
            truncate: false,
            break_words: false,
            white_space_override: None,
        }
    }

    /// Marks this text element to publish an AccessKit `StaticText` node (enabled by default).
    pub fn accessible(mut self) -> Self {
        self.emit_a11y = true;
        self
    }

    /// Marks this text element as decorative so it is omitted from the accessibility tree.
    pub fn decorative(mut self) -> Self {
        self.emit_a11y = false;
        self
    }

    /// Allows this text element to shrink below its intrinsic width and clips overflowing glyphs
    /// to its laid-out bounds on a single line.
    pub fn truncate(mut self) -> Self {
        self.truncate = true;
        self
    }

    /// Disables automatic word wrapping for this text element (keeps it on a single line unless
    /// explicit `\n` breaks are present).
    pub fn nowrap(mut self) -> Self {
        self.white_space_override = Some(WhiteSpace::Nowrap);
        self
    }

    /// Explicitly enables automatic word wrapping for this text element, overriding an ancestor's
    /// `.whitespace_nowrap()`.
    pub fn wrap(mut self) -> Self {
        self.white_space_override = Some(WhiteSpace::Normal);
        self
    }

    /// Allows breaking inside a single word that exceeds the container width (CSS
    /// `overflow-wrap: break-word`).
    pub fn break_words(mut self) -> Self {
        self.break_words = true;
        self
    }
}

impl IntoElement for &'static str {
    type Element = TextElement;

    fn into_element(self) -> Self::Element {
        TextElement::from_shared(SharedString::new_static(self))
    }

    fn into_any_element(self) -> AnyElement {
        AnyElement::from_text(self.into_element())
    }
}

impl IntoElement for String {
    type Element = TextElement;

    fn into_element(self) -> Self::Element {
        TextElement::from_shared(SharedString::from(self))
    }

    fn into_any_element(self) -> AnyElement {
        AnyElement::from_text(self.into_element())
    }
}

impl IntoElement for SharedString {
    type Element = TextElement;

    fn into_element(self) -> Self::Element {
        TextElement::from_shared(self)
    }

    fn into_any_element(self) -> AnyElement {
        AnyElement::from_text(self.into_element())
    }
}

// Godot `TextServer::GraphemeFlag` bits carried in `ShapedGlyph::flags` once break analysis ran.
const GRAPHEME_IS_RTL: u16 = 1 << 1;
const GRAPHEME_IS_VIRTUAL: u16 = 1 << 2;
const GRAPHEME_IS_SPACE: u16 = 1 << 3;
const GRAPHEME_IS_BREAK_HARD: u16 = 1 << 4;
const GRAPHEME_IS_BREAK_SOFT: u16 = 1 << 5;

/// Slack for pixel rounding between Taffy's measured width and the final laid-out width.
const WRAP_EPSILON: f32 = 0.5;
/// Number of distinct wrap widths remembered per paragraph (window resizes produce many).
const WRAP_MEMO_CAPACITY: usize = 8;

/// One shaping cluster in logical order: the smallest unit the wrapper keeps together.
#[derive(Clone, Copy, Debug)]
struct Cluster {
    /// UTF-32 codepoint range, the index space the text server reports.
    start: u32,
    end: u32,
    advance: f32,
    /// Whitespace: hangs at a line end and never forces a wrap.
    space: bool,
    /// UAX #14 break opportunity after this cluster.
    soft_break_after: bool,
    /// Mandatory break; the cluster is the newline itself.
    hard_break: bool,
    /// The cluster ends on an extended grapheme cluster boundary.
    grapheme_end: bool,
}

/// One laid-out line: a codepoint range without trailing whitespace or newline, and its width.
struct TextLine {
    start: u32,
    end: u32,
    width: f32,
    glyphs: OnceCell<Option<Vec<ShapedGlyph>>>,
}

impl TextLine {
    fn new(start: u32, end: u32, width: f32) -> Self {
        Self {
            start,
            end,
            width,
            glyphs: OnceCell::new(),
        }
    }
}

/// `(max_width bits or u32::MAX when unbounded, break_words)`.
type WrapKey = (u32, bool);

/// Text shaped once as a whole, with the text server's UAX #14 line-break and grapheme analysis.
///
/// Measurement and painting wrap the same cluster table, so a line measures exactly what it
/// paints, and every line paints a slice of the one shaping (BiDi runs stay intact).
pub(crate) struct TextParagraph {
    shaped: Option<ShapedText>,
    clusters: Vec<Cluster>,
    codepoints: u32,
    /// `(height, ascent)` of one line in physical pixels.
    metrics: Option<(f32, f32)>,
    min_content_width: f32,
    wraps: RefCell<Vec<(WrapKey, Rc<[TextLine]>)>>,
}

impl TextParagraph {
    #[allow(clippy::too_many_arguments)]
    fn shape(
        engine: &TextEngine,
        text: &str,
        font: FontId,
        font_size: u32,
        direction: TextDirection,
        features: Option<&str>,
        inv_scale: f32,
    ) -> Option<Self> {
        let shaped = engine
            .shape_text(
                text,
                font,
                font_size,
                direction,
                None,
                features.or(Some("liga=1")),
            )
            .ok()?;
        // Break analysis sets the break flags and inserts virtual break glyphs, so it runs
        // before the glyphs are read.
        shaped.line_breaks(0.0).ok()?;
        let glyphs = shaped.glyphs().ok()?;
        let mut grapheme_ends = shaped.grapheme_breaks().ok()?;
        grapheme_ends.sort_unstable();
        let metrics = shaped.metrics().ok().map(|(_, h, asc, _)| (h, asc));

        // Glyphs arrive in visual order; a cluster is every glyph sharing one source range.
        let mut entries: Vec<Cluster> = glyphs
            .iter()
            .map(|g| {
                let real = g.flags & GRAPHEME_IS_VIRTUAL == 0;
                Cluster {
                    start: g.start.max(0) as u32,
                    end: g.end.max(0) as u32,
                    advance: (g.advance * f32::from(g.repeat.max(1)) * inv_scale).max(0.0),
                    // A virtual glyph only marks a break opportunity after its cluster.
                    space: real && g.flags & GRAPHEME_IS_SPACE != 0,
                    soft_break_after: g.flags & GRAPHEME_IS_BREAK_SOFT != 0,
                    hard_break: real && g.flags & GRAPHEME_IS_BREAK_HARD != 0,
                    grapheme_end: false,
                }
            })
            .collect();
        entries.sort_by_key(|c| c.start);
        let mut clusters: Vec<Cluster> = Vec::with_capacity(entries.len());
        for entry in entries {
            match clusters.last_mut() {
                Some(last) if last.start == entry.start && last.end == entry.end => {
                    last.advance += entry.advance;
                    last.space |= entry.space;
                    last.soft_break_after |= entry.soft_break_after;
                    last.hard_break |= entry.hard_break;
                }
                _ => clusters.push(entry),
            }
        }
        for cluster in &mut clusters {
            cluster.grapheme_end = grapheme_ends.binary_search(&(cluster.end as i32)).is_ok();
        }

        Some(Self::from_clusters(
            Some(shaped),
            clusters,
            text.chars().count() as u32,
            metrics,
        ))
    }

    /// Approximate metrics for App instances without a text engine (pure unit tests).
    fn fallback(text: &str, font_size: f32) -> Self {
        let char_w = font_size * 0.58;
        let chars: Vec<char> = text.chars().collect();
        let mut clusters: Vec<Cluster> = Vec::with_capacity(chars.len());
        for (i, &c) in chars.iter().enumerate() {
            let idx = i as u32;
            let joins = i > 0 && (is_fallback_extender(c) || chars[i - 1] == '\u{200d}');
            if joins && let Some(last) = clusters.last_mut() {
                last.end = idx + 1;
                continue;
            }
            let space = c.is_whitespace();
            let hard_break = c == '\n';
            let next_is_space = chars
                .get(i + 1)
                .is_some_and(|&n| n.is_whitespace() && n != '\n');
            clusters.push(Cluster {
                start: idx,
                end: idx + 1,
                advance: if c == '\n' || c == '\r' { 0.0 } else { char_w },
                space,
                soft_break_after: space && !hard_break && !is_no_break_space(c) && !next_is_space,
                hard_break,
                grapheme_end: true,
            });
        }
        Self::from_clusters(None, clusters, chars.len() as u32, None)
    }

    fn from_clusters(
        shaped: Option<ShapedText>,
        clusters: Vec<Cluster>,
        codepoints: u32,
        metrics: Option<(f32, f32)>,
    ) -> Self {
        // Widest unbreakable segment, without the whitespace that hangs at its end.
        let mut min_content_width = 0.0f32;
        let (mut segment, mut trimmed) = (0.0f32, 0.0f32);
        for cluster in &clusters {
            if cluster.hard_break {
                min_content_width = min_content_width.max(trimmed);
                (segment, trimmed) = (0.0, 0.0);
                continue;
            }
            segment += cluster.advance;
            if !cluster.space {
                trimmed = segment;
            }
            if cluster.soft_break_after {
                min_content_width = min_content_width.max(trimmed);
                (segment, trimmed) = (0.0, 0.0);
            }
        }
        min_content_width = min_content_width.max(trimmed);

        Self {
            shaped,
            clusters,
            codepoints,
            metrics,
            min_content_width,
            wraps: RefCell::new(Vec::new()),
        }
    }

    /// Lines for `max_width` (`None` breaks only at mandatory breaks). `break_words` also breaks
    /// between grapheme clusters when a single word does not fit (CSS `overflow-wrap: break-word`).
    fn lines(&self, max_width: Option<f32>, break_words: bool) -> Rc<[TextLine]> {
        let max_width = max_width.map(|w| w.max(1.0));
        let key = (
            max_width.map_or(u32::MAX, f32::to_bits),
            break_words && max_width.is_some(),
        );
        if let Some((_, lines)) = self.wraps.borrow().iter().find(|(k, _)| *k == key) {
            return Rc::clone(lines);
        }
        let lines: Rc<[TextLine]> = self.compute_lines(max_width, key.1).into();
        let mut wraps = self.wraps.borrow_mut();
        if wraps.len() >= WRAP_MEMO_CAPACITY {
            wraps.remove(0);
        }
        wraps.push((key, Rc::clone(&lines)));
        lines
    }

    fn compute_lines(&self, max_width: Option<f32>, break_words: bool) -> Vec<TextLine> {
        let mut out = Vec::new();
        let n = self.clusters.len();
        let mut start = 0;
        loop {
            let mut end = start;
            while end < n && !self.clusters[end].hard_break {
                end += 1;
            }
            self.wrap_paragraph(start, end, max_width, break_words, &mut out);
            if end >= n {
                break;
            }
            start = end + 1;
            if start >= n {
                // A trailing mandatory break opens one more, empty line.
                out.push(TextLine::new(self.codepoints, self.codepoints, 0.0));
                break;
            }
        }
        out
    }

    /// Greedy fill of clusters `start..end` (one hard paragraph) into lines.
    fn wrap_paragraph(
        &self,
        start: usize,
        end: usize,
        max_width: Option<f32>,
        break_words: bool,
        out: &mut Vec<TextLine>,
    ) {
        if start == end {
            let pos = self
                .clusters
                .get(start)
                .map_or(self.codepoints, |c| c.start);
            out.push(TextLine::new(pos, pos, 0.0));
            return;
        }
        let mut line_start = start;
        let mut width = 0.0f32;
        let mut last_break: Option<usize> = None;
        let mut i = start;
        while i < end {
            let cluster = self.clusters[i];
            if let Some(limit) = max_width
                && !cluster.space
                && i > line_start
                && width + cluster.advance > limit + WRAP_EPSILON
            {
                if let Some(brk) = last_break {
                    self.push_line(line_start, brk + 1, out);
                    line_start = brk + 1;
                    i = line_start;
                    width = 0.0;
                    last_break = None;
                    continue;
                }
                if break_words && self.clusters[i - 1].grapheme_end {
                    self.push_line(line_start, i, out);
                    line_start = i;
                    width = 0.0;
                    continue;
                }
            }
            width += cluster.advance;
            if cluster.soft_break_after {
                last_break = Some(i);
            }
            i += 1;
        }
        self.push_line(line_start, end, out);
    }

    fn push_line(&self, start: usize, mut end: usize, out: &mut Vec<TextLine>) {
        while end > start && self.clusters[end - 1].space {
            end -= 1;
        }
        let first = self.clusters[start].start;
        let last = if end > start {
            self.clusters[end - 1].end
        } else {
            first
        };
        let width = self.clusters[start..end].iter().map(|c| c.advance).sum();
        out.push(TextLine::new(first, last, width));
    }

    /// Editable lines for `max_width`: the same break points as [`Self::lines`] with
    /// `break_words`, but each line keeps its trailing whitespace, so every codepoint offset
    /// belongs to a line. Returns `(start, end, width, ends_paragraph)` per line, where `end`
    /// excludes the mandatory break.
    fn editable_lines(&self, max_width: Option<f32>) -> Vec<(u32, u32, f32, bool)> {
        let max_width = max_width.map(|w| w.max(1.0));
        let mut out = Vec::new();
        let mut para = Vec::new();
        let n = self.clusters.len();
        let mut start = 0;
        loop {
            let mut end = start;
            while end < n && !self.clusters[end].hard_break {
                end += 1;
            }
            para.clear();
            self.wrap_paragraph(start, end, max_width, max_width.is_some(), &mut para);
            let para_end = self.clusters.get(end).map_or(self.codepoints, |c| c.start);
            // Clusters `start..end` in order, to extend each trimmed line over its whitespace.
            let mut cluster = start;
            for (i, line) in para.iter().enumerate() {
                let line_end = para.get(i + 1).map_or(para_end, |next| next.start);
                let mut width = 0.0f32;
                while cluster < end && self.clusters[cluster].start < line_end {
                    width += self.clusters[cluster].advance;
                    cluster += 1;
                }
                out.push((line.start, line_end, width, i + 1 == para.len()));
            }
            if end >= n {
                break;
            }
            start = end + 1;
            if start >= n {
                out.push((self.codepoints, self.codepoints, 0.0, true));
                break;
            }
        }
        out
    }

    /// Glyphs for `line`, sliced from the paragraph shaping and kept with the line.
    fn line_glyphs<'a>(&self, line: &'a TextLine) -> Option<&'a [ShapedGlyph]> {
        line.glyphs
            .get_or_init(|| {
                let shaped = self.shaped.as_ref()?;
                if line.start >= line.end {
                    return None;
                }
                if line.start == 0 && line.end == self.codepoints {
                    return shaped.glyphs().ok();
                }
                shaped
                    .substr(line.start as i32, (line.end - line.start) as i32)
                    .and_then(|sub| sub.glyphs())
                    .ok()
            })
            .as_deref()
    }
}

/// Marks that join the previous character in the engine-less fallback.
fn is_fallback_extender(c: char) -> bool {
    matches!(c, '\u{0300}'..='\u{036f}' | '\u{200d}' | '\u{fe00}'..='\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}')
}

/// Whitespace that UAX #14 never breaks after.
fn is_no_break_space(c: char) -> bool {
    matches!(
        c,
        '\u{00a0}' | '\u{2007}' | '\u{202f}' | '\u{2060}' | '\u{feff}'
    )
}

/// Characters the text server treats as mandatory line breaks.
fn has_mandatory_break(text: &str) -> bool {
    text.contains([
        '\n', '\r', '\u{0b}', '\u{0c}', '\u{85}', '\u{2028}', '\u{2029}',
    ])
}

struct CachedParagraph {
    font_key: (u64, u32, u32),
    features: Box<str>,
    text: Box<str>,
    paragraph: Rc<TextParagraph>,
    last_used_frame: u64,
}

/// Per-window paragraphs kept through the frame after their last use. Hash buckets let the
/// lookup borrow both strings; exact comparisons keep hash collisions semantically harmless.
#[derive(Default)]
pub(crate) struct TextParagraphCache {
    entries: FxHashMap<u64, Vec<CachedParagraph>>,
    valid_fonts: Vec<(FontId, bool)>,
    frame: u64,
}

impl TextParagraphCache {
    pub(crate) fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
        self.valid_fonts.clear();
        self.entries.retain(|_, bucket| {
            bucket.retain(|entry| self.frame.wrapping_sub(entry.last_used_frame) <= 1);
            !bucket.is_empty()
        });
    }

    #[inline]
    fn is_font_valid_cached(&mut self, engine: &TextEngine, font: FontId) -> bool {
        for &(id, valid) in &self.valid_fonts {
            if id == font {
                return valid;
            }
        }
        let valid = engine.is_font_valid(font);
        self.valid_fonts.push((font, valid));
        valid
    }

    fn get_or_shape(
        &mut self,
        engine: &TextEngine,
        font: FontId,
        font_size: u32,
        features: Option<&str>,
        text: &str,
        inv_scale: f32,
    ) -> Option<Rc<TextParagraph>> {
        if !self.is_font_valid_cached(engine, font) {
            return None;
        }
        let font_key = (font.raw(), font_size, inv_scale.to_bits());
        let feat = features.unwrap_or("");
        let hash = self.entries.hasher().hash_one((font_key, feat, text));
        let bucket = self.entries.entry(hash).or_default();
        if let Some(entry) = bucket.iter_mut().find(|entry| {
            entry.font_key == font_key && &*entry.features == feat && &*entry.text == text
        }) {
            entry.last_used_frame = self.frame;
            return Some(Rc::clone(&entry.paragraph));
        }
        let paragraph = Rc::new(TextParagraph::shape(
            engine,
            text,
            font,
            font_size,
            TextDirection::Auto,
            features,
            inv_scale,
        )?);
        bucket.push(CachedParagraph {
            font_key,
            features: feat.into(),
            text: text.into(),
            paragraph: Rc::clone(&paragraph),
            last_used_frame: self.frame,
        });
        Some(paragraph)
    }

    fn get_or_fallback(&mut self, text: &str, font_size: f32) -> Rc<TextParagraph> {
        // Distinct sentinel font_id=0 with font_size bits keeps fallback entries disjoint from real fonts.
        let font_key = (0u64, font_size.to_bits(), 0u32);
        let hash = self.entries.hasher().hash_one((font_key, "", text));
        let bucket = self.entries.entry(hash).or_default();
        if let Some(entry) = bucket
            .iter_mut()
            .find(|entry| entry.font_key == font_key && entry.features.is_empty() && &*entry.text == text)
        {
            entry.last_used_frame = self.frame;
            return Rc::clone(&entry.paragraph);
        }
        let paragraph = Rc::new(TextParagraph::fallback(text, font_size));
        bucket.push(CachedParagraph {
            font_key,
            features: "".into(),
            text: text.into(),
            paragraph: Rc::clone(&paragraph),
            last_used_frame: self.frame,
        });
        paragraph
    }
}

/// One wrapped line of editable text.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct VisualLine {
    /// UTF-8 byte range in the source text, with trailing whitespace but without the newline.
    pub byte_range: Range<usize>,
    /// The line ends at a newline or at the end of the text rather than at a soft wrap.
    pub hard_break: bool,
    /// Logical advance width of the line, trailing whitespace included.
    pub width: f32,
    /// Codepoint range matching `byte_range`, the index space of the paragraph shaping.
    chars: Range<u32>,
}

/// Immutable line handle and snapshots. Queries retain only their latest offset/range, so
/// moving a caret through a large document cannot accumulate a geometry entry per position.
/// The owned handle keeps fonts alive and guards destruction after platform shutdown.
pub(crate) struct EditableLineGeometry {
    shaped: ShapedText,
    pub(crate) glyphs: Option<Rc<[ShapedGlyph]>>,
    pub(crate) metrics: Option<(f32, f32, f32, f32)>,
    carets: RefCell<Option<(i32, CaretInfo)>>,
    selection: RefCell<Option<(i32, i32, Rc<[SelectionSpan]>)>>,
}

impl EditableLineGeometry {
    pub(crate) fn new(shaped: ShapedText) -> Self {
        let glyphs = shaped.glyphs().ok().map(Rc::from);
        let metrics = shaped.metrics().ok();
        Self {
            shaped,
            glyphs,
            metrics,
            carets: RefCell::new(None),
            selection: RefCell::new(None),
        }
    }

    /// The shaping behind this line, for publishing it as accessible text runs.
    pub(crate) fn shaped(&self) -> &ShapedText {
        &self.shaped
    }

    pub(crate) fn carets(&self, offset: i32) -> Option<CaretInfo> {
        if let Some((key, value)) = *self.carets.borrow()
            && key == offset
        {
            return Some(value);
        }
        let value = self.shaped.carets(offset).ok()?;
        *self.carets.borrow_mut() = Some((offset, value));
        Some(value)
    }

    pub(crate) fn selection(&self, start: i32, end: i32) -> Option<Rc<[SelectionSpan]>> {
        if let Some((s, e, spans)) = &*self.selection.borrow()
            && (*s, *e) == (start, end)
        {
            return Some(Rc::clone(spans));
        }
        let spans: Rc<[SelectionSpan]> = self.shaped.selection(start, end).ok()?.into();
        *self.selection.borrow_mut() = Some((start, end, Rc::clone(&spans)));
        Some(spans)
    }
}

/// Editable text (a text area) wrapped exactly like [`TextElement`]: one [`TextParagraph`]
/// shaping with the text server's UAX #14 breaks and grapheme clusters. Lines paint, place
/// carets and hit-test on slices of that shaping, so a line measures what it paints.
pub(crate) struct EditableText {
    text: String,
    font: Option<FontId>,
    font_size: u32,
    direction: TextDirection,
    paragraph: TextParagraph,
    engine_generation: u64,
    wraps: RefCell<Vec<(Option<u32>, Rc<[VisualLine]>)>>,
    lines: RefCell<HashMap<Range<u32>, Rc<EditableLineGeometry>>>,
    /// UTF-8 offset of every codepoint, plus the text length.
    char_bytes: Vec<usize>,
    /// Extended grapheme boundaries, segmented once for the immutable paragraph.
    grapheme_bytes: Vec<usize>,
    inv_scale: f32,
    /// Fallback advance per codepoint when no text engine shaped the paragraph.
    approx_char_width: f32,
}

impl EditableText {
    pub(crate) fn new(
        app: &App,
        text: &str,
        font: Option<FontId>,
        font_size: f32,
        raster_scale: f32,
        direction: TextDirection,
    ) -> Self {
        let font_size = font_size.max(1.0);
        let raster_scale = raster_scale.max(1.0);
        let inv_scale = 1.0 / raster_scale;
        let phys_font_size = (font_size * raster_scale).round().max(1.0) as u32;
        let paragraph = match (font, app.text_engine()) {
            (Some(font), Some(engine)) if engine.is_font_valid(font) => TextParagraph::shape(
                engine,
                text,
                font,
                phys_font_size,
                direction,
                None,
                inv_scale,
            ),
            _ => None,
        }
        .unwrap_or_else(|| TextParagraph::fallback(text, font_size));
        let mut char_bytes: Vec<usize> = text.char_indices().map(|(b, _)| b).collect();
        char_bytes.push(text.len());
        Self {
            text: text.to_owned(),
            font,
            font_size: phys_font_size,
            direction,
            paragraph,
            engine_generation: app.text_engine_generation,
            wraps: RefCell::new(Vec::new()),
            lines: RefCell::new(HashMap::new()),
            char_bytes,
            grapheme_bytes: gedk_platform::text::grapheme_boundaries(text).collect(),
            inv_scale,
            approx_char_width: font_size * 0.58,
        }
    }

    /// Whether this shaping is still valid for the given text and font settings.
    pub(crate) fn matches(
        &self,
        text: &str,
        font: Option<FontId>,
        font_size: f32,
        raster_scale: f32,
        direction: TextDirection,
    ) -> bool {
        let phys = (font_size.max(1.0) * raster_scale.max(1.0))
            .round()
            .max(1.0) as u32;
        self.font == font
            && self.font_size == phys
            && self.direction == direction
            && self.inv_scale == 1.0 / raster_scale.max(1.0)
            && self.text == text
    }

    pub(crate) fn engine_matches(&self, app: &App) -> bool {
        self.engine_generation == app.text_engine_generation
            && self.font.is_none_or(|font| {
                app.text_engine()
                    .is_some_and(|engine| engine.is_font_valid(font))
            })
    }

    pub(crate) fn byte_of(&self, char_idx: u32) -> usize {
        self.char_bytes[(char_idx as usize).min(self.char_bytes.len() - 1)]
    }

    /// Codepoint index of the UTF-8 offset `byte`, the index space of the paragraph shaping.
    pub(crate) fn char_of(&self, byte: usize) -> u32 {
        self.char_bytes.partition_point(|&b| b < byte) as u32
    }

    /// The slice of the paragraph shaping that `line` holds, for accessible text runs. Unlike
    /// the painted line it keeps the newline that ends a hard-broken line (`ends_at_newline`),
    /// so the lines read back as the whole text. `None` without a shaping.
    pub(crate) fn a11y_line(&self, line: &VisualLine, ends_at_newline: bool) -> Option<ShapedText> {
        let length = line.chars.len() as i32 + i32::from(ends_at_newline);
        self.paragraph
            .shaped
            .as_ref()?
            .substr(line.chars.start as i32, length)
            .ok()
    }

    /// Visual lines for `max_width` (`None` breaks only at newlines). Always at least one line.
    pub(crate) fn visual_lines(&self, max_width: Option<f32>) -> Rc<[VisualLine]> {
        let max_width = max_width.map(|w| w.max(1.0));
        let key = max_width.map(f32::to_bits);
        if let Some((_, lines)) = self.wraps.borrow().iter().find(|(k, _)| *k == key) {
            return Rc::clone(lines);
        }
        let lines: Rc<[VisualLine]> = self
            .paragraph
            .editable_lines(max_width)
            .into_iter()
            .map(|(start, end, width, hard_break)| VisualLine {
                byte_range: self.byte_of(start)..self.byte_of(end),
                hard_break,
                width,
                chars: start..end,
            })
            .collect();
        let mut wraps = self.wraps.borrow_mut();
        let evicted = wraps.len() >= WRAP_MEMO_CAPACITY;
        if evicted {
            wraps.remove(0);
        }
        wraps.push((key, Rc::clone(&lines)));
        if evicted {
            // Bound storage by the retained wraps, without evicting early lines in large
            // documents or scanning the whole line cache for every geometry query.
            let ranges: HashSet<_> = wraps
                .iter()
                .flat_map(|(_, lines)| lines.iter().map(|line| line.chars.clone()))
                .collect();
            self.lines
                .borrow_mut()
                .retain(|range, _| ranges.contains(range));
        }
        lines
    }

    /// Retain each substring handle with its glyph snapshot. A range uniquely identifies
    /// geometry within this immutable paragraph, including across wrap widths.
    fn line_geometry(&self, line: &VisualLine) -> Option<Rc<EditableLineGeometry>> {
        if line.chars.is_empty() {
            return None;
        }
        if let Some(geometry) = self.lines.borrow().get(&line.chars) {
            return Some(Rc::clone(geometry));
        }
        let shaped = self
            .paragraph
            .shaped
            .as_ref()?
            .substr(line.chars.start as i32, line.chars.len() as i32)
            .ok()?;
        let geometry = Rc::new(EditableLineGeometry::new(shaped));
        self.lines
            .borrow_mut()
            .insert(line.chars.clone(), Rc::clone(&geometry));
        Some(geometry)
    }

    /// Glyphs of `line`, positioned from the line start, in physical pixels.
    pub(crate) fn line_glyphs(&self, line: &VisualLine) -> Option<Rc<[ShapedGlyph]>> {
        self.line_geometry(line)?.glyphs.clone()
    }

    /// Actual paragraph grapheme boundaries within this visual line. A soft wrap or shaping
    /// cluster edge is not automatically a Unicode grapheme boundary.
    pub(crate) fn line_grapheme_boundaries(&self, line: &VisualLine) -> &[usize] {
        let start = self
            .grapheme_bytes
            .partition_point(|&b| b < line.byte_range.start);
        let end = self
            .grapheme_bytes
            .partition_point(|&b| b <= line.byte_range.end);
        &self.grapheme_bytes[start..end]
    }

    /// The graphemes of `line` in visual order, or `None` without a shaping. Shaping clusters
    /// that hold several graphemes, such as ligatures, are split at the grapheme boundaries.
    pub(crate) fn visual_graphemes(&self, line: &VisualLine) -> Option<Vec<VisualGrapheme>> {
        let glyphs = self.line_glyphs(line)?;
        let mut out = Vec::new();
        for g in glyphs.iter().filter(|g| g.count > 0) {
            if g.flags & GRAPHEME_IS_VIRTUAL != 0 {
                continue;
            }
            let clamp = |c: i32| (c.max(0) as u32).clamp(line.chars.start, line.chars.end);
            let (start, end) = (clamp(g.start), clamp(g.end));
            if start >= end {
                continue;
            }
            let rtl = g.flags & GRAPHEME_IS_RTL != 0;
            let (mut byte, end) = (self.byte_of(start), self.byte_of(end));
            let first = out.len();
            let next_index = self.grapheme_bytes.partition_point(|&b| b <= byte);
            for &boundary in &self.grapheme_bytes[next_index..] {
                let next = boundary.min(end);
                out.push(VisualGrapheme {
                    bytes: byte..next,
                    rtl,
                });
                byte = next;
                if byte == end {
                    break;
                }
            }
            if rtl {
                out[first..].reverse();
            }
        }
        Some(out)
    }

    /// Logical x of the shaped caret before byte `byte` (clamped to `line`), from the line start,
    /// or `None` when no text-server shaping is available. Where a run boundary splits the caret,
    /// `upstream` picks the half that follows the previous grapheme.
    pub(crate) fn shaped_caret_x(
        &self,
        line: &VisualLine,
        byte: usize,
        upstream: bool,
    ) -> Option<f32> {
        let ci = order_split_carets(self.carets(line, byte)?, upstream);
        if ci.leading_caret.height > 0.0 {
            Some(ci.leading_caret.x.max(0.0))
        } else if ci.trailing_caret.height > 0.0 {
            Some(ci.trailing_caret.x.max(0.0))
        } else {
            None
        }
    }

    /// Logical x of the caret before byte `byte` (clamped to `line`), from the line start.
    /// Where a run boundary splits the caret, `upstream` picks the half that follows the
    /// previous grapheme.
    pub(crate) fn caret_x(&self, line: &VisualLine, byte: usize, upstream: bool) -> f32 {
        let byte = byte.clamp(line.byte_range.start, line.byte_range.end);
        let ch = self.char_of(byte);
        self.shaped_caret_x(line, byte, upstream)
            .unwrap_or_else(|| ((ch - line.chars.start) as f32 * self.approx_char_width).max(0.0))
    }

    /// Caret rectangles before byte `byte` on `line`, in logical pixels from the line start.
    pub(crate) fn carets(&self, line: &VisualLine, byte: usize) -> Option<CaretInfo> {
        let ch = self.char_of(byte.clamp(line.byte_range.start, line.byte_range.end));
        let mut ci = self.line_geometry(line)?.carets(ch as i32)?;
        for rect in [&mut ci.leading_caret, &mut ci.trailing_caret] {
            rect.x *= self.inv_scale;
            rect.y *= self.inv_scale;
            rect.width *= self.inv_scale;
            rect.height *= self.inv_scale;
        }
        Some(ci)
    }

    /// Highlight spans `(start_x, end_x)` for the bytes `range` on `line`, in logical pixels.
    pub(crate) fn selection(&self, line: &VisualLine, range: Range<usize>) -> Vec<(f32, f32)> {
        let start = range
            .start
            .clamp(line.byte_range.start, line.byte_range.end);
        let end = range.end.clamp(line.byte_range.start, line.byte_range.end);
        let (s, e) = (self.char_of(start), self.char_of(end));
        if s >= e {
            return Vec::new();
        }
        if let Some(spans) = self
            .line_geometry(line)
            .and_then(|sh| sh.selection(s as i32, e as i32))
        {
            return spans
                .iter()
                .map(|sp| (sp.start * self.inv_scale, sp.end * self.inv_scale))
                .collect();
        }
        let base = line.chars.start;
        vec![(
            (s - base) as f32 * self.approx_char_width,
            (e - base) as f32 * self.approx_char_width,
        )]
    }

    /// Byte offset on `line` nearest the logical x `x` (from the line start).
    pub(crate) fn hit_test(&self, line: &VisualLine, x: f32) -> usize {
        if line.chars.is_empty() || x <= 0.0 {
            return line.byte_range.start;
        }
        let ch = self
            .line_geometry(line)
            .and_then(|sh| sh.shaped.hit_test_position(x / self.inv_scale).ok())
            .map(|c| (c.max(0) as u32).clamp(line.chars.start, line.chars.end))
            .unwrap_or_else(|| {
                let n = (x / self.approx_char_width.max(1.0)).round() as u32;
                (line.chars.start + n).min(line.chars.end)
            });
        self.byte_of(ch)
    }
}

/// What Taffy's measure callback needs to wrap a paragraph without `&mut App`.
pub(crate) struct TextMeasure {
    paragraph: Rc<TextParagraph>,
    line_height: f32,
    nowrap: bool,
    break_words: bool,
}

impl TextMeasure {
    pub(crate) fn matches(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.paragraph, &other.paragraph)
            && self.line_height == other.line_height
            && self.nowrap == other.nowrap
            && self.break_words == other.break_words
    }

    pub(crate) fn measure(
        &self,
        known: Size<Option<Pixels>>,
        available: Size<AvailableSpace>,
    ) -> Size<Pixels> {
        let max_w = match (known.width, available.width) {
            (Some(kw), _) => Some(kw.0),
            (None, AvailableSpace::Definite(aw)) => Some(aw),
            (None, AvailableSpace::MinContent) => Some(self.paragraph.min_content_width.max(1.0)),
            (None, AvailableSpace::MaxContent) => None,
        };
        let lines = self
            .paragraph
            .lines(max_w.filter(|_| !self.nowrap), self.break_words);
        let content_w = lines.iter().map(|l| l.width).fold(0.0f32, f32::max);
        let width = match (known.width, available.width) {
            (Some(kw), _) => kw.0,
            (None, AvailableSpace::Definite(aw)) if self.break_words => content_w.min(aw),
            (None, _) => content_w,
        };
        let height = known
            .height
            .map(|kh| kh.0)
            .unwrap_or_else(|| (lines.len().max(1) as f32) * self.line_height);
        Size::new(px(width.ceil().max(0.0)), px(height.max(self.line_height)))
    }
}

/// Wrapping state from layout: the shared paragraph, its options, and the lines picked in
/// prepaint for the final width.
struct TextWrapState {
    paragraph: Rc<TextParagraph>,
    nowrap: bool,
    break_words: bool,
    lines: Option<Rc<[TextLine]>>,
}

pub struct TextLayoutState {
    underline: Option<UnderlineStyle>,
    shaped: Option<Rc<ShapedTextRun>>,
    ellipsis: Option<Rc<ShapedTextRun>>,
    glyph_scale: f32,
    ascent: f32,
    line_height: f32,
    width: f32,
    wrap: Option<TextWrapState>,
}

impl Element for TextElement {
    type RequestLayoutState = TextLayoutState;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let (font_size, underline, font_id, white_space, line_height_override) = {
            let text_style = window.text_style_ref();
            let font_weight = window.font_weight();
            let font_id = cx
                .resolve_font_with_weight(text_style.font_family.as_deref(), font_weight.is_bold());
            (
                text_style.font_size.0.max(1.0),
                text_style.underline,
                font_id,
                self.white_space_override.unwrap_or(text_style.white_space),
                text_style.line_height,
            )
        };

        let raster_scale = window.text_raster_scale();
        let phys_font_size = (font_size * raster_scale).round().max(1.0) as u32;
        let inv_scale = 1.0 / raster_scale;
        let resolve_line_height = |natural_height: f32| {
            line_height_override
                .map(|lh| lh.0.max(1.0))
                .unwrap_or(natural_height)
        };

        let single_line = self.truncate
            || (white_space == WhiteSpace::Nowrap && !has_mandatory_break(&self.text));
        if single_line {
            let shaped = font_id.and_then(|font| {
                window.font_features_ref().with_harfbuzz_str(|feat| {
                    cx.shape_text_run_for_font(self.text.as_str(), font, phys_font_size, feat)
                })
            });
            let (width, natural_height, ascent) = if let Some(run) = &shaped {
                let (w, h, asc, _) = run.metrics.unwrap_or((
                    0.0,
                    font_size * raster_scale * 1.2,
                    font_size * raster_scale * 0.85,
                    font_size * raster_scale * 0.2,
                ));
                (
                    (w * inv_scale).max(0.0),
                    (h * inv_scale).max(font_size * 1.15),
                    (asc * inv_scale).max(font_size * 0.75),
                )
            } else {
                let approx_w = self.text.chars().count() as f32 * font_size * 0.58;
                (approx_w, font_size * 1.25, font_size * 0.85)
            };
            let line_height = resolve_line_height(natural_height);
            let mut style = Style::default();
            if self.truncate {
                style.min_size.width = Length::Px(0.0);
                style.flex_shrink = 1.0;
            }
            let ellipsis = if self.truncate {
                font_id.and_then(|font| {
                    window.font_features_ref().with_harfbuzz_str(|feat| {
                        cx.shape_text_run_for_font("\u{2026}", font, phys_font_size, feat)
                    })
                })
            } else {
                None
            };
            let layout_id = window.request_fixed_layout(&style, width.ceil(), line_height);
            return (
                layout_id,
                TextLayoutState {
                    underline,
                    shaped,
                    ellipsis,
                    glyph_scale: raster_scale,
                    ascent,
                    line_height,
                    width,
                    wrap: None,
                },
            );
        }

        // Wrapping or multi-line text: shape the whole string once with break analysis and let
        // Taffy's leaf measure callback wrap its clusters.
        let paragraph = match (font_id, cx.text_engine()) {
            (Some(font), Some(engine)) => {
                let features: Option<String> = window
                    .font_features_ref()
                    .with_harfbuzz_str(|feat| feat.map(str::to_owned));
                window.text_paragraphs_mut().get_or_shape(
                    engine,
                    font,
                    phys_font_size,
                    features.as_deref(),
                    self.text.as_str(),
                    inv_scale,
                )
            }
            _ => None,
        }
        .unwrap_or_else(|| {
            window
                .text_paragraphs_mut()
                .get_or_fallback(self.text.as_str(), font_size)
        });

        let (natural_height, ascent) =
            paragraph
                .metrics
                .map_or((font_size * 1.25, font_size * 0.85), |(h, asc)| {
                    (
                        (h * inv_scale).max(font_size * 1.15),
                        (asc * inv_scale).max(font_size * 0.75),
                    )
                });
        let line_height = resolve_line_height(natural_height);
        let nowrap = white_space == WhiteSpace::Nowrap;

        let mut style = Style::default();
        if self.break_words {
            style.min_size.width = Length::Px(0.0);
        }
        style.flex_shrink = 1.0;
        let measure = TextMeasure {
            paragraph: Rc::clone(&paragraph),
            line_height,
            nowrap,
            break_words: self.break_words,
        };
        let layout_id = window.request_text_layout(&style, measure);

        (
            layout_id,
            TextLayoutState {
                underline,
                shaped: None,
                ellipsis: None,
                glyph_scale: raster_scale,
                ascent,
                line_height,
                width: 0.0,
                wrap: Some(TextWrapState {
                    paragraph,
                    nowrap,
                    break_words: self.break_words,
                    lines: None,
                }),
            },
        )
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        if let Some(wrap) = &mut req.wrap {
            let max_w = (!wrap.nowrap && bounds.size.width.0 > 0.5).then_some(bounds.size.width.0);
            wrap.lines = Some(wrap.paragraph.lines(max_w, wrap.break_words));
        }

        if self.emit_a11y && !self.text.is_empty() && !window.is_inert() {
            let parent_key = window.current_accessibility_parent();
            let a11y_key = window.next_accessibility_key(
                id.map(GlobalElementId::stable_hash),
                None,
                AccessibilityRole::StaticText,
            );
            window.push_accessibility_node(AccessibilityNodeSpec {
                key: a11y_key,
                parent_key,
                role: AccessibilityRole::StaticText,
                name: Some(self.text.as_str().to_string()),
                description: None,
                value: None,
                tooltip: None,
                bounds,
                focus_id: None,
                disabled: false,
                hidden: false,
                modal: false,
                busy: false,
                live: false,
                read_only: false,
                checked: None,
                selected: None,
                expanded: None,
                numeric_value: None,
                labelled_by: Vec::new(),
                described_by: Vec::new(),
                active_descendant: None,
                text: None,
                on_click: None,
                on_set_value: None,
                on_set_numeric_value: None,
                on_increment: None,
                on_decrement: None,
            });
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        // Fast clip-mask cull: skip emitting glyphs and underlines when the text box (expanded
        // conservatively for italic/bearing overhang) is completely outside the active clip mask.
        let mask = window.scene().current_content_mask().bounds;
        let pad_y = (req.line_height * 0.5).max(8.0);
        let pad_x = 8.0;
        if bounds.origin.x.0 + bounds.size.width.0 + pad_x <= mask.x
            || bounds.origin.x.0 - pad_x >= mask.x + mask.width
            || bounds.origin.y.0 + bounds.size.height.0 + pad_y <= mask.y
            || bounds.origin.y.0 - pad_y >= mask.y + mask.height
        {
            return;
        }

        let (style_color, style_underline) = {
            let s = window.text_style_ref();
            (s.color, s.underline)
        };
        let color = style_color.to_array();
        let active_ul = style_underline.or(req.underline);

        let draw_line =
            |win: &mut Window, glyphs: Option<&[ShapedGlyph]>, line_w: f32, line_top_y: f32| {
                let baseline_y = line_top_y + req.ascent;
                if let Some(glyphs) = glyphs
                    && !glyphs.is_empty()
                {
                    win.scene_mut().insert_shaped_glyphs_scaled(
                        glyphs,
                        bounds.origin.x.0,
                        baseline_y,
                        color,
                        req.glyph_scale,
                    );
                }
                if let Some(ul) = active_ul {
                    let ul_color = ul.color.unwrap_or(style_color).to_array();
                    let ul_h = if ul.wavy {
                        (ul.thickness.0 * 3.2).max(5.0)
                    } else {
                        ul.thickness.0.max(1.0)
                    };
                    let ul_y = (baseline_y + 2.0).min(line_top_y + req.line_height - ul_h);
                    let ul_w = line_w.min(bounds.size.width.0).max(0.0);
                    if ul_w > 0.0 {
                        win.scene_mut().insert_underline(
                            Rect::new(bounds.origin.x.0, ul_y, ul_w, ul_h),
                            ul_color,
                            ul.thickness.0,
                            ul.wavy,
                        );
                    }
                }
            };

        let draw_inner = |win: &mut Window| match &req.wrap {
            Some(TextWrapState {
                paragraph,
                lines: Some(lines),
                ..
            }) => {
                for (i, line) in lines.iter().enumerate() {
                    let top_y = bounds.origin.y.0 + (i as f32) * req.line_height;
                    draw_line(win, paragraph.line_glyphs(line), line.width, top_y);
                }
            }
            Some(_) => {}
            None => {
                let ul_w = req.width.min(bounds.size.width.0).max(bounds.size.width.0);
                let glyphs = req.shaped.as_ref().and_then(|r| r.glyphs.as_deref());
                let avail_w = bounds.size.width.0;
                if self.truncate
                    && req.width > avail_w + 0.5
                    && let Some(glyphs) = glyphs
                    && !glyphs.is_empty()
                {
                    let inv_scale = 1.0 / req.glyph_scale.max(1.0);
                    let ellipsis_glyphs = req
                        .ellipsis
                        .as_ref()
                        .and_then(|r| r.glyphs.as_deref())
                        .filter(|g| !g.is_empty());
                    let ellipsis_w = req
                        .ellipsis
                        .as_ref()
                        .and_then(|r| r.metrics.map(|(w, _, _, _)| w * inv_scale))
                        .unwrap_or(0.0);
                    let limit = (avail_w - ellipsis_w).max(0.0);
                    let mut fit_count = 0usize;
                    let mut prefix_w = 0.0f32;
                    let mut i = 0usize;
                    while i < glyphs.len() {
                        let start = glyphs[i].start;
                        let end = glyphs[i].end;
                        let mut cluster_w = 0.0f32;
                        let mut j = i;
                        while j < glyphs.len()
                            && glyphs[j].start == start
                            && glyphs[j].end == end
                        {
                            cluster_w +=
                                glyphs[j].advance * f32::from(glyphs[j].repeat.max(1)) * inv_scale;
                            j += 1;
                        }
                        if prefix_w + cluster_w > limit + 0.25 {
                            break;
                        }
                        prefix_w += cluster_w;
                        fit_count = j;
                        i = j;
                    }
                    let baseline_y = bounds.origin.y.0 + req.ascent;
                    if fit_count > 0 {
                        win.scene_mut().insert_shaped_glyphs_scaled(
                            &glyphs[..fit_count],
                            bounds.origin.x.0,
                            baseline_y,
                            color,
                            req.glyph_scale,
                        );
                    }
                    if let Some(eg) = ellipsis_glyphs
                        && ellipsis_w <= avail_w + 0.5
                    {
                        win.scene_mut().insert_shaped_glyphs_scaled(
                            eg,
                            bounds.origin.x.0 + prefix_w,
                            baseline_y,
                            color,
                            req.glyph_scale,
                        );
                    }
                } else {
                    draw_line(win, glyphs, ul_w, bounds.origin.y.0);
                }
            }
        };

        if self.truncate {
            window.with_content_mask(bounds, draw_inner);
        } else {
            draw_inner(window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elements::div;
    use crate::style::Styled;
    use gedk_platform::WindowId;

    #[test]
    fn text_wraps_inside_constrained_width_and_honors_nowrap() {
        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, Size::new(px(400.0), px(400.0)), 1.0);

        let wrapped = div()
            .w(px(100.0))
            .child("The quick brown fox jumps over the lazy dog")
            .into_any_element();
        win.draw_element(wrapped, &mut app);
        let wrapped_spec = win
            .accessibility_specs()
            .iter()
            .find(|s| s.role == AccessibilityRole::StaticText)
            .expect("wrapped text a11y node");
        assert!(
            wrapped_spec.bounds.size.width.0 <= 100.5,
            "wrapped width should fit 100px container, got {}",
            wrapped_spec.bounds.size.width.0
        );
        assert!(
            wrapped_spec.bounds.size.height.0 > 30.0,
            "wrapped text should span multiple lines, got height {}",
            wrapped_spec.bounds.size.height.0
        );

        let nowrap = div()
            .w(px(100.0))
            .whitespace_nowrap()
            .child("The quick brown fox jumps over the lazy dog")
            .into_any_element();
        win.draw_element(nowrap, &mut app);
        let nowrap_spec = win
            .accessibility_specs()
            .iter()
            .find(|s| s.role == AccessibilityRole::StaticText)
            .expect("nowrap text a11y node");
        assert!(
            nowrap_spec.bounds.size.height.0 < 25.0,
            "nowrap text should remain single-line, got height {}",
            nowrap_spec.bounds.size.height.0
        );
    }

    #[test]
    fn text_honors_explicit_newlines() {
        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, Size::new(px(400.0), px(400.0)), 1.0);
        let multi = div()
            .child("Line one\nLine two\nLine three")
            .into_any_element();
        win.draw_element(multi, &mut app);
        let spec = win
            .accessibility_specs()
            .iter()
            .find(|s| s.role == AccessibilityRole::StaticText)
            .expect("multi-line text a11y node");
        assert!(
            spec.bounds.size.height.0 >= 45.0,
            "3 explicit lines should have >= 3x line height, got {}",
            spec.bounds.size.height.0
        );
    }
}
