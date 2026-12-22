use super::{GlyphBitmap, GlyphFormat};
use skrifa::{
    FontRef, GlyphId, MetadataProvider,
    bitmap::{BitmapData, BitmapGlyph, Origin},
    outline::{
        DrawSettings, Engine, HintingInstance, HintingOptions, OutlineGlyphCollection,
        OutlineGlyphFormat, OutlinePen, SmoothMode,
    },
    prelude::{LocationRef, Size},
    raw::TableProvider,
};
#[path = "analytic.rs"]
mod analytic;
#[derive(Default)]
pub(super) struct Cache {
    analytic: analytic::Scratch,
    grayscale: zeno::Scratch,
    hints: std::collections::HashMap<(super::FontId, u32), HintingInstance>,
}
impl Cache {
    pub fn free_font(&mut self, font: super::FontId) {
        self.hints.retain(|(id, _), _| *id != font);
    }
    pub fn clear(&mut self) {
        self.hints.clear();
    }
}
use analytic::{Command, Point};

fn point(x: f32, y: f32) -> Point {
    [(x * 64.).round() / 64., (y * 64.).round() / 64.]
}
struct Path(Vec<Command>);
// Grayscale outlines retain FreeType-compatible zeno coverage. COLR layers bypass
// this adapter so low fractional coverage rounds exactly like native HarfBuzz.
impl<'a> zeno::PathData for &'a Path {
    type Commands = std::iter::Map<std::slice::Iter<'a, Command>, fn(&Command) -> zeno::Command>;
    fn commands(&self) -> Self::Commands {
        fn command(cmd: &Command) -> zeno::Command {
            match *cmd {
                Command::MoveTo([p]) => zeno::Command::MoveTo(p.into()),
                Command::LineTo([p]) => zeno::Command::LineTo(p.into()),
                Command::QuadTo([a, p]) => zeno::Command::QuadTo(a.into(), p.into()),
                Command::CurveTo([a, b, p]) => zeno::Command::CurveTo(a.into(), b.into(), p.into()),
                Command::Close => zeno::Command::Close,
            }
        }
        self.0.iter().map(command)
    }
}

impl OutlinePen for Path {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.push(Command::MoveTo([point(x, y)]));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.push(Command::LineTo([point(x, y)]));
    }
    fn quad_to(&mut self, x: f32, y: f32, end_x: f32, end_y: f32) {
        self.0
            .push(Command::QuadTo([point(x, y), point(end_x, end_y)]));
    }
    fn curve_to(&mut self, x: f32, y: f32, x2: f32, y2: f32, end_x: f32, end_y: f32) {
        self.0.push(Command::CurveTo([
            point(x, y),
            point(x2, y2),
            point(end_x, end_y),
        ]));
    }
    fn close(&mut self) {
        self.0.push(Command::Close);
    }
}

pub struct Rasterizer<'a, 's> {
    cache: &'s mut Cache,
    font_id: super::FontId,
    hinted: bool,
    font: FontRef<'a>,
    outlines: OutlineGlyphCollection<'a>,
    size: u32,
    /// Pixels per em the outlines are scaled to; `size` unless the font has a size scale.
    ppem: f32,
    /// Phase bits in a glyph index select a quarter-pixel shift at every size.
    quarter_phases: bool,
    /// Crop a hinted glyph to its unhinted ink box, rounded out to whole pixels.
    ink_clip: bool,
    location: LocationRef<'a>,
}

impl<'a, 's> Rasterizer<'a, 's> {
    pub fn new(
        bytes: &'a [u8],
        face_index: u32,
        size: u32,
        cache: &'s mut Cache,
        font_id: super::FontId,
        hinted: bool,
        location: LocationRef<'a>,
    ) -> Option<Self> {
        let font = FontRef::from_index(bytes, face_index).ok()?;
        let outlines = font.outline_glyphs();
        Some(Self {
            cache,
            font_id,
            hinted,
            font,
            outlines,
            size,
            ppem: size as f32,
            quarter_phases: false,
            ink_clip: false,
            location,
        })
    }

    /// Draws outlines at `ppem` pixels per em instead of the whole-pixel size.
    pub fn with_ppem(mut self, ppem: f32) -> Self {
        self.ppem = ppem;
        self
    }

    /// Reads the phase bits of a glyph index as quarter-pixel shifts at every size.
    pub fn with_quarter_phases(mut self, enabled: bool) -> Self {
        self.quarter_phases = enabled;
        self
    }

    /// Crops each hinted glyph to its unhinted ink box rounded out to whole pixels.
    pub fn with_ink_clip(mut self, enabled: bool) -> Self {
        self.ink_clip = enabled;
        self
    }

    pub fn rasterize(&mut self, index: u32) -> Option<GlyphBitmap> {
        let glyph_id = GlyphId::new(index & 0xffffff);
        if glyph_id.to_u32() == 0 {
            return None;
        }
        let requested = self.size as f32;
        let strikes = self.font.bitmap_strikes();
        if !strikes.is_empty() {
            // Godot selects/scales fixed strikes by FT_Bitmap_Size.width (average character width).
            let average = self.font.os2().ok()?.x_avg_char_width() as f32;
            let em = self.font.head().ok()?.units_per_em() as f32;
            let width = |ppem: f32| (ppem * average / em).round().max(1.);
            let strike = strikes
                .iter()
                .min_by_key(|s| (requested - width(s.ppem())).abs() as u32)?;
            if let Some(bitmap) = strike.get(glyph_id) {
                return color_bitmap(&bitmap, requested / width(strike.ppem()));
            }
        }
        if self.font.colr().is_ok() {
            // The oracle probes HB paint even for plain glyphs in a COLR font.
            // That shared FT face supplies unhinted outline coordinates on its
            // paint fallback too; keep this paint policy separate from hinting.
            self.color_layers(index)
                .or_else(|| self.outline(index, false, true))
        } else {
            self.outline(index, self.hinted, !self.hinted)
        }
    }

    fn outline(&mut self, index: u32, hinted: bool, analytic: bool) -> Option<GlyphBitmap> {
        let glyph_id = GlyphId::new(index & 0xffffff);
        let mut path = Path(Vec::new());
        let settings = if hinted {
            use std::collections::hash_map::Entry;
            let hinting = match self.cache.hints.entry((self.font_id, self.size)) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    let engine = if self.outlines.format()? == OutlineGlyphFormat::Glyf {
                        Engine::Auto(None)
                    } else {
                        Engine::Interpreter
                    };
                    entry.insert(
                        HintingInstance::new(
                            &self.outlines,
                            Size::new(self.ppem),
                            self.location,
                            HintingOptions {
                                engine,
                                target: SmoothMode::Light.into(),
                            },
                        )
                        .ok()?,
                    )
                }
            };
            DrawSettings::hinted(hinting, false)
        } else {
            DrawSettings::unhinted(Size::new(self.ppem), self.location)
        };
        self.outlines
            .get(glyph_id)?
            .draw(settings, &mut path)
            .ok()?;
        if path.0.is_empty() {
            return None;
        }
        let shift = match self.size {
            _ if self.quarter_phases => ((index >> 27) & 3) as f32 * 0.25,
            0..=16 => ((index >> 27) & 3) as f32 * 0.25,
            17..=20 => ((index >> 27) & 3) as f32 * 0.5,
            _ => 0.,
        };
        let mut min = [f32::INFINITY; 2];
        let mut max = [f32::NEG_INFINITY; 2];
        for command in &mut path.0 {
            for point in command.points_mut() {
                point[0] += shift;
                for axis in 0..2 {
                    // Keep fixed-point endpoints and row origins inside their representable range.
                    if !point[axis].is_finite() || point[axis].abs() > 8_000_000. {
                        return None;
                    }
                    min[axis] = min[axis].min(point[axis]);
                    max[axis] = max[axis].max(point[axis]);
                }
            }
        }
        // The unhinted ink box, at the same phase, rounded out: the cell a glyph cache that
        // sizes cells from unhinted extents gives the hinted outline.
        let ink = if hinted && self.ink_clip {
            let mut plain = Path(Vec::new());
            self.outlines
                .get(glyph_id)?
                .draw(
                    DrawSettings::unhinted(Size::new(self.ppem), self.location),
                    &mut plain,
                )
                .ok()?;
            let mut lo = [f32::INFINITY; 2];
            let mut hi = [f32::NEG_INFINITY; 2];
            for command in &mut plain.0 {
                for point in command.points_mut() {
                    point[0] += shift;
                    for axis in 0..2 {
                        lo[axis] = lo[axis].min(point[axis]);
                        hi[axis] = hi[axis].max(point[axis]);
                    }
                }
            }
            lo[0]
                .is_finite()
                .then(|| [lo[0].floor(), lo[1].floor(), hi[0].ceil(), hi[1].ceil()])
        } else {
            None
        };
        let left = min[0].floor();
        let top = max[1].ceil();
        let w = (max[0].ceil() - left) as u32;
        let h = (top - min[1].floor()) as u32;
        if w == 0 || h == 0 || w > 16384 || h > 16384 {
            return None;
        }
        // The oracle exposes one transparent atlas texel on each edge of the control box.
        let pixels = if analytic {
            self.cache
                .analytic
                .render(&path.0, [left as i32 - 1, -top as i32 - 1], w + 2, h + 2)
        } else {
            zeno::Mask::with_scratch(&path, &mut self.cache.grayscale)
                .origin(zeno::Origin::BottomLeft)
                .size(w + 2, h + 2)
                .offset([1. - left, 1. - min[1].floor()])
                .render()
                .0
        };
        let mut pixels = pixels;
        if let Some([x0, y0, x1, y1]) = ink {
            // Cell (c, r) of the mask covers x from left - 1 + c and y (upward) from top - r.
            let stride = (w + 2) as usize;
            for (r, row) in pixels.chunks_mut(stride).enumerate() {
                let y = top - r as f32;
                let row_in = y >= y0 && y + 1. <= y1;
                for (c, p) in row.iter_mut().enumerate() {
                    let x = left - 1. + c as f32;
                    if !(row_in && x >= x0 && x + 1. <= x1) {
                        *p = 0;
                    }
                }
            }
        }
        Some(GlyphBitmap {
            format: GlyphFormat::A8,
            width: w + 2,
            height: h + 2,
            offset_x: left - 1.,
            offset_y: -top - 1.,
            pixels,
        })
    }
    fn color_layers(&mut self, index: u32) -> Option<GlyphBitmap> {
        let colr = self.font.colr().ok()?;
        let base = colr
            .base_glyph_records()?
            .ok()?
            .iter()
            .find(|b| b.glyph_id().to_u16() as u32 == index & 0xffffff)?;
        let layers = colr.layer_records()?.ok()?;
        let palette = self.font.cpal().ok()?;
        let palette_start = palette.color_record_indices().first()?.get() as usize;
        let colors = palette.color_records_array()?.ok()?;
        let mut images = Vec::new();
        for layer in layers.get(
            base.first_layer_index() as usize
                ..base.first_layer_index() as usize + base.num_layers() as usize,
        )? {
            let Some(mask) = self.outline(layer.glyph_id().to_u16() as u32, false, true) else {
                continue;
            };
            let color = if layer.palette_index() == 0xffff {
                [255, 255, 255, 255]
            } else {
                let c = colors.get(palette_start + layer.palette_index() as usize)?;
                [c.red(), c.green(), c.blue(), c.alpha()]
            };
            images.push((mask, color));
        }
        let left = images.iter().map(|(b, _)| b.offset_x as i32).min()?;
        let top = images.iter().map(|(b, _)| b.offset_y as i32).min()?;
        let right = images
            .iter()
            .map(|(b, _)| b.offset_x as i32 + b.width as i32)
            .max()?;
        let bottom = images
            .iter()
            .map(|(b, _)| b.offset_y as i32 + b.height as i32)
            .max()?;
        let width = (right - left) as u32;
        let height = (bottom - top) as u32;
        if width > 16384 || height > 16384 {
            return None;
        }
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        for (mask, color) in images {
            for y in 0..mask.height {
                for x in 0..mask.width {
                    let alpha =
                        (mask.pixels[(y * mask.width + x) as usize] as u32 * color[3] as u32 + 127)
                            / 255;
                    let px = (mask.offset_x as i32 - left + x as i32) as u32;
                    let py = (mask.offset_y as i32 - top + y as i32) as u32;
                    let p = &mut pixels[((py * width + px) * 4) as usize..][..4];
                    for c in 0..3 {
                        p[c] = ((color[c] as u32 * alpha + p[c] as u32 * (255 - alpha) + 127) / 255)
                            as u8;
                    }
                    p[3] = (alpha + (p[3] as u32 * (255 - alpha) + 127) / 255).min(255) as u8;
                }
            }
        }
        for p in pixels.as_chunks_mut::<4>().0 {
            let a = p[3] as u32;
            for c in &mut p[..3] {
                *c = (*c as u32 * 255 + a / 2)
                    .checked_div(a)
                    .unwrap_or(0)
                    .min(255) as u8;
            }
        }
        Some(GlyphBitmap {
            format: GlyphFormat::Rgba8,
            width,
            height,
            offset_x: left as f32,
            offset_y: top as f32,
            pixels,
        })
    }
}

fn color_bitmap(bitmap: &BitmapGlyph<'_>, scale: f32) -> Option<GlyphBitmap> {
    if bitmap.width == 0 || bitmap.height == 0 || bitmap.width > 16384 || bitmap.height > 16384 {
        return None;
    }
    let source = match &bitmap.data {
        BitmapData::Png(data) => {
            let (width, height, mut rgba) = crate::png_codec::decode_png_rgba(data).ok()?;
            if (width, height) != (bitmap.width, bitmap.height) {
                return None;
            }
            for px in rgba.as_chunks_mut::<4>().0 {
                let a = px[3] as u32;
                px[0] = ((px[0] as u32 * a + 127) / 255) as u8;
                px[1] = ((px[1] as u32 * a + 127) / 255) as u8;
                px[2] = ((px[2] as u32 * a + 127) / 255) as u8;
            }
            rgba
        }
        BitmapData::Bgra(data) => data
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[2], p[1], p[0], p[3]])
            .collect(),
        BitmapData::Mask(mask) => mask
            .decode(bitmap.width, bitmap.height)
            .ok()?
            .into_iter()
            .flat_map(|a| [255, 255, 255, a])
            .collect(),
    };
    let w = bitmap.width as usize + 2;
    let h = bitmap.height as usize + 2;
    let mut padded = vec![0u8; w * h * 4];
    // Color atlas gutters carry white RGB at zero alpha before Godot filters the strike.
    for pixel in padded.as_chunks_mut::<4>().0 {
        pixel[..3].fill(255);
    }
    for (y, row) in source.chunks_exact((w - 2) * 4).enumerate() {
        let start = ((y + 1) * w + 1) * 4;
        padded[start..start + row.len()].copy_from_slice(row);
    }
    let xs = taps(w, w as f32 * scale);
    let ys = taps(h, h as f32 * scale);
    let mut rows = vec![[0f32; 4]; xs.len() * h];
    for (y, row) in rows.chunks_exact_mut(xs.len()).enumerate() {
        for (pixel, taps) in row.iter_mut().zip(&xs) {
            for &(src, weight) in taps {
                let off = (y * w + src) * 4;
                for c in 0..4 {
                    pixel[c] += padded[off + c] as f32 * weight;
                }
            }
        }
    }
    let mut pixels = Vec::with_capacity(xs.len() * ys.len() * 4);
    for taps in &ys {
        for x in 0..xs.len() {
            let mut color = [0f32; 4];
            for &(src, weight) in taps {
                for (c, v) in color.iter_mut().enumerate() {
                    *v += rows[src * xs.len() + x][c] * weight;
                }
            }
            let mut rgba = color.map(|v| v.round() as u8);
            let a = rgba[3] as u32;
            for v in &mut rgba[..3] {
                *v = (*v as u32 * 255 + a / 2)
                    .checked_div(a)
                    .unwrap_or(0)
                    .min(255) as u8;
            }
            pixels.extend_from_slice(&rgba);
        }
    }
    Some(GlyphBitmap {
        format: GlyphFormat::Rgba8,
        width: xs.len() as u32,
        height: ys.len() as u32,
        offset_x: (bitmap.bearing_x + bitmap.inner_bearing_x - 1.) * scale,
        offset_y: if bitmap.placement_origin == Origin::TopLeft {
            (-bitmap.bearing_y - bitmap.inner_bearing_y - 1.) * scale
        } else {
            (-bitmap.bearing_y - bitmap.height as f32 - bitmap.inner_bearing_y - 1.) * scale
        },
        pixels,
    })
}

fn taps(len: usize, extent: f32) -> Vec<Vec<(usize, f32)>> {
    let count = (extent - 0.01).ceil().max(1.) as usize;
    let step = len as f32 / extent;
    (0..count)
        .map(|j| {
            if step >= 1. {
                let lo = j as f32 * step;
                let hi = lo + step;
                (lo.floor() as usize..(hi.ceil() as usize).min(len))
                    .map(|i| (i, (hi.min((i + 1) as f32) - lo.max(i as f32)) / step))
                    .collect()
            } else {
                let center = (j as f32 + 0.5) * step - 0.5;
                let left = center.floor() as isize;
                let frac = center - left as f32;
                [(left, 1. - frac), (left + 1, frac)]
                    .into_iter()
                    .filter(|&(i, _)| i >= 0 && i < len as isize)
                    .map(|(i, w)| (i as usize, w))
                    .collect()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn light_hinter_is_reused_per_font_size_and_released_with_its_font() {
        use crate::testing::{NotoFont, load_noto_font_bytes};
        let bytes = load_noto_font_bytes(NotoFont::Latin).unwrap();
        let face = FontRef::new(&bytes).unwrap();
        let glyph = face.charmap().map('V').unwrap().to_u32();
        let font = super::super::FontId(42);
        let other = super::super::FontId(43);
        let mut cache = Cache::default();
        let first = Rasterizer::new(
            &bytes,
            0,
            24,
            &mut cache,
            font,
            true,
            LocationRef::default(),
        )
        .unwrap()
        .rasterize(glyph)
        .unwrap();
        let hint = &cache.hints[&(font, 24)] as *const HintingInstance;
        let next = Rasterizer::new(
            &bytes,
            0,
            24,
            &mut cache,
            font,
            true,
            LocationRef::default(),
        )
        .unwrap()
        .rasterize(glyph)
        .unwrap();
        assert_eq!(first.pixels, next.pixels);
        assert_eq!(hint, &cache.hints[&(font, 24)] as *const HintingInstance);
        Rasterizer::new(
            &bytes,
            0,
            48,
            &mut cache,
            font,
            true,
            LocationRef::default(),
        )
        .unwrap()
        .rasterize(glyph)
        .unwrap();
        Rasterizer::new(
            &bytes,
            0,
            24,
            &mut cache,
            other,
            true,
            LocationRef::default(),
        )
        .unwrap()
        .rasterize(glyph)
        .unwrap();
        cache.free_font(font);
        assert_eq!(cache.hints.len(), 1);
        assert!(cache.hints.contains_key(&(other, 24)));
        cache.clear();
        Rasterizer::new(
            &bytes,
            0,
            24,
            &mut cache,
            font,
            false,
            LocationRef::default(),
        )
        .unwrap()
        .rasterize(glyph)
        .unwrap();
        assert!(
            cache.hints.is_empty(),
            "unhinted paths must not initialize a hinter"
        );
    }
}
