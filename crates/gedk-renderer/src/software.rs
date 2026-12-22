//! Pure-Rust CPU software rasterizer for [`Scene`] and Linux `fbdev` presentation.
//!
//! Designed for minimal embedded Linux targets (such as Nerves) that have no Wayland, X11,
//! D-Bus, `libEGL.so.1`, or `libGL.so.1`. All primitives are rasterized directly into a
//! premultiplied BGRA8 buffer using [`TextEngine`] for CPU glyph rasterization.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

use gedk_platform::error::{PlatformError, Result};
use gedk_platform::render::{
    FbInfo, FbPixelFormat, FrameRenderStats, ImageStore, PixelOrigin, RenderBackendKind,
    SceneRenderer, SoftwareRenderStats,
};
use gedk_platform::scene::{
    BorderStyle, Corners, Edges, GradientColorSpace, ImageId, MonochromeSource, MonochromeSprite,
    PathCurve, PathMesh, PathPaint, PathTile, PathVertex, PolychromeSource, PolychromeSprite,
    PrimitiveBatch, Quad, QuadBackground, Scene, Shadow, Underline,
};
use gedk_platform::text::{FontId, GlyphBitmap, GlyphFormat, TextEngine};
use gedk_platform::types::Rect;

/// Fast non-cryptographic hasher for integer glyph/image cache keys.
#[derive(Default)]
struct FastKeyHasher(u64);

impl Hasher for FastKeyHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ b as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ i as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_i32(&mut self, i: i32) {
        self.write_u32(i as u32);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FastKeyHasher>>;

/// Exact integer division by 255 with round-to-nearest for all `x in 0..=65025` (`u8 * u8`).
#[inline(always)]
fn div255_round(x: u32) -> u32 {
    let t = x + 128;
    (t + (t >> 8)) >> 8
}

/// Packs 4 `u8` channels into 4 × 16-bit lanes in a `u64` (`00_c3_00_c2_00_c1_00_c0`).
#[inline(always)]
fn pack_rgba_u64(px: [u8; 4]) -> u64 {
    (px[0] as u64)
        | ((px[1] as u64) << 16)
        | ((px[2] as u64) << 32)
        | ((px[3] as u64) << 48)
}

#[inline(always)]
fn unpack_rgba_u64(v: u64) -> [u8; 4] {
    [v as u8, (v >> 16) as u8, (v >> 32) as u8, (v >> 48) as u8]
}

/// Exact bit-for-bit `div255_round(c * m)` on all 4 packed 16-bit channels simultaneously.
#[inline(always)]
fn div255_round_u64(packed: u64, m: u32) -> u64 {
    const HALF: u64 = 0x0080_0080_0080_0080;
    const MASK: u64 = 0x00FF_00FF_00FF_00FF;
    let t = packed * (m as u64) + HALF;
    ((t + ((t >> 8) & MASK)) >> 8) & MASK
}

/// Branchless saturating `src_packed + div255_round(dst * inv)` across all 4 channels.
#[inline(always)]
fn blend_premul_packed(dst: &mut [u8; 4], src_packed: u64, inv: u32) {
    let sum = src_packed + div255_round_u64(pack_rgba_u64(*dst), inv);
    let ovf = (sum >> 8) & 0x0001_0001_0001_0001u64;
    *dst = unpack_rgba_u64(sum | (ovf * 0xFFu64));
}

/// 23-bit fixed-point reciprocal table for exact unpremultiplication without per-pixel division.
const fn build_recip23_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut a = 1u32;
    while a < 256 {
        table[a as usize] = (255u64 * (1u64 << 23)).div_ceil(a as u64) as u32;
        a += 1;
    }
    table
}

static RECIP23: [u32; 256] = build_recip23_table();

#[derive(Clone)]
struct RegisteredImage {
    width: u32,
    height: u32,
    rgba: Arc<[u8]>,
}

/// Direct-mapped glyph lookup cache size (power of two).
const SW_GLYPH_LUT_SIZE: usize = 2048;

#[derive(Clone, Copy)]
struct GlyphLutEntry {
    key: (u64, u32, i32),
    arena_idx: u32,
}

impl GlyphLutEntry {
    const EMPTY: Self = Self {
        key: (u64::MAX, u32::MAX, i32::MIN),
        arena_idx: u32::MAX,
    };
}

/// CPU rasterizer producing tightly packed premultiplied BGRA8 frames (top-left origin).
pub struct SoftwareRasterizer {
    glyph_cache: FastMap<(u64, u32, i32), u32>,
    glyph_arena: Vec<Option<GlyphBitmap>>,
    glyph_lut: Vec<GlyphLutEntry>,
    images: FastMap<ImageId, RegisteredImage>,
}

impl Default for SoftwareRasterizer {
    fn default() -> Self {
        Self::new()
    }
}

impl SoftwareRasterizer {
    pub fn new() -> Self {
        Self {
            glyph_cache: FastMap::default(),
            glyph_arena: Vec::new(),
            glyph_lut: vec![GlyphLutEntry::EMPTY; SW_GLYPH_LUT_SIZE],
            images: FastMap::default(),
        }
    }

    pub fn register_rgba_image(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    ) -> Result<()> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| PlatformError::InvalidArgument("image dimensions overflow".into()))?;
        if width == 0 || height == 0 || rgba.len() != expected {
            return Err(PlatformError::InvalidArgument(format!(
                "invalid RGBA image size {width}x{height} ({} bytes, expected {expected})",
                rgba.len()
            )));
        }
        self.images.insert(
            id,
            RegisteredImage {
                width,
                height,
                rgba,
            },
        );
        Ok(())
    }

    pub fn unregister_rgba_image(&mut self, id: ImageId) {
        self.images.remove(&id);
    }

    pub fn clear_glyph_cache(&mut self) {
        self.glyph_cache.clear();
        self.glyph_arena.clear();
        self.glyph_lut.fill(GlyphLutEntry::EMPTY);
    }

    pub fn glyph_cache_len(&self) -> usize {
        self.glyph_cache.len()
    }

    /// Rasterizes `scene` at physical `size = (width, height)` and `scale` into `out_bgra`.
    ///
    /// `clear` is straight RGBA in `0.0..=1.0`. Output is premultiplied BGRA8 with top-left
    /// origin (`size.0 * size.1 * 4` bytes).
    pub fn render_scene_to_bgra(
        &mut self,
        scene: &Scene,
        text_engine: &TextEngine,
        size: (u32, u32),
        scale: f32,
        clear: [f32; 4],
        out_bgra: &mut Vec<u8>,
    ) -> Result<SoftwareRenderStats> {
        let (width, height) = size;
        if width == 0 || height == 0 || !scale.is_finite() || scale < 0.25 {
            return Err(PlatformError::InvalidArgument(
                "invalid software render size or scale".into(),
            ));
        }
        let byte_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| PlatformError::InvalidArgument("framebuffer size overflow".into()))?;

        out_bgra.resize(byte_len, 0);
        let clear_px = premul_bgra8(clear);
        #[cfg(target_arch = "x86_64")]
        let avx2 = has_avx2();
        #[cfg(target_arch = "x86_64")]
        if avx2 {
            // SAFETY: `avx2` verified AVX2 support at runtime.
            unsafe { fill_bgra_avx2(out_bgra, clear_px) };
        } else {
            out_bgra.as_chunks_mut::<4>().0.fill(clear_px);
        }
        #[cfg(not(target_arch = "x86_64"))]
        out_bgra.as_chunks_mut::<4>().0.fill(clear_px);

        let mut stats = SoftwareRenderStats::default();
        let mut target = Surface {
            buf: out_bgra,
            width,
            height,
            scale,
            pixels_written: 0,
            #[cfg(target_arch = "x86_64")]
            avx2,
        };
        let inv_scale = 1.0 / scale;
        let vp_log_w = width as f32 * inv_scale;
        let vp_log_h = height as f32 * inv_scale;
        let mut last_subpixel_font: Option<(FontId, bool)> = None;

        for batch in scene.iter_batches() {
            match batch {
                PrimitiveBatch::Shadows(shadows) => {
                    for s in shadows {
                        if s.bounds.x < vp_log_w
                            && s.bounds.y < vp_log_h
                            && s.bounds.x + s.bounds.width > 0.0
                            && s.bounds.y + s.bounds.height > 0.0
                        {
                            draw_shadow(&mut target, s);
                        }
                        stats.shadows += 1;
                    }
                }
                PrimitiveBatch::Quads(quads) => {
                    #[cfg(target_arch = "x86_64")]
                    if target.avx2 {
                        // SAFETY: `target.avx2` verified AVX2 support at runtime.
                        unsafe { draw_quads_batch_avx2(&mut target, quads, vp_log_w, vp_log_h) };
                        stats.quads += quads.len() as u32;
                        continue;
                    }
                    for q in quads {
                        if q.bounds.x < vp_log_w
                            && q.bounds.y < vp_log_h
                            && q.bounds.x + q.bounds.width > 0.0
                            && q.bounds.y + q.bounds.height > 0.0
                        {
                            draw_quad(&mut target, q);
                        }
                        stats.quads += 1;
                    }
                }
                PrimitiveBatch::Underlines(underlines) => {
                    for u in underlines {
                        if u.bounds.x < vp_log_w
                            && u.bounds.y < vp_log_h
                            && u.bounds.x + u.bounds.width > 0.0
                            && u.bounds.y + u.bounds.height > 0.0
                        {
                            draw_underline(&mut target, u);
                        }
                        stats.underlines += 1;
                    }
                }
                PrimitiveBatch::MonochromeSprites(sprites) => {
                    for sp in sprites {
                        self.draw_monochrome(
                            &mut target,
                            text_engine,
                            sp,
                            &mut stats,
                            &mut last_subpixel_font,
                        );
                    }
                }
                PrimitiveBatch::PolychromeSprites(sprites) => {
                    for sp in sprites {
                        self.draw_polychrome(&mut target, text_engine, sp, &mut stats);
                    }
                }
                PrimitiveBatch::Paths { meshes, vertices } => {
                    for mesh in meshes {
                        draw_path_mesh(&mut target, mesh, vertices);
                        stats.paths += 1;
                    }
                }
                PrimitiveBatch::PathTiles {
                    tiles,
                    curves,
                    paints,
                } => {
                    for tile in tiles {
                        if let Some(paint) = paints.get(tile.paint_index) {
                            draw_path_tile(&mut target, tile, curves, paint);
                            stats.path_tiles += 1;
                        } else {
                            stats.skipped_primitives += 1;
                        }
                    }
                }
            }
        }

        stats.pixels_written = target.pixels_written;
        Ok(stats)
    }

    #[inline(always)]
    fn fetch_glyph(
        &mut self,
        text_engine: &TextEngine,
        font_id: FontId,
        font_size: u32,
        glyph_index: i32,
        stats: &mut SoftwareRenderStats,
    ) -> Option<&GlyphBitmap> {
        let key = (font_id.raw(), font_size, glyph_index);
        let slot = (((glyph_index & 511) << 2) | ((glyph_index >> 27) & 3)) as usize
            & (SW_GLYPH_LUT_SIZE - 1);
        let lut_entry = self.glyph_lut[slot];
        if lut_entry.key == key {
            stats.glyph_cache_hits += 1;
            return self.glyph_arena[lut_entry.arena_idx as usize].as_ref();
        }
        self.fetch_glyph_slow(text_engine, font_id, font_size, glyph_index, key, slot, stats)
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn fetch_glyph_slow(
        &mut self,
        text_engine: &TextEngine,
        font_id: FontId,
        font_size: u32,
        glyph_index: i32,
        key: (u64, u32, i32),
        slot: usize,
        stats: &mut SoftwareRenderStats,
    ) -> Option<&GlyphBitmap> {
        if let Some(&arena_idx) = self.glyph_cache.get(&key) {
            stats.glyph_cache_hits += 1;
            self.glyph_lut[slot] = GlyphLutEntry { key, arena_idx };
            return self.glyph_arena[arena_idx as usize].as_ref();
        }
        stats.glyph_cache_misses += 1;
        let raster = text_engine
            .rasterize_glyph(font_id, font_size, glyph_index)
            .ok()
            .flatten();
        let arena_idx = self.glyph_arena.len() as u32;
        self.glyph_arena.push(raster);
        self.glyph_cache.insert(key, arena_idx);
        self.glyph_lut[slot] = GlyphLutEntry { key, arena_idx };
        self.glyph_arena[arena_idx as usize].as_ref()
    }

    fn draw_monochrome(
        &mut self,
        target: &mut Surface<'_>,
        text_engine: &TextEngine,
        sp: &MonochromeSprite,
        stats: &mut SoftwareRenderStats,
        last_subpixel_font: &mut Option<(FontId, bool)>,
    ) {
        let MonochromeSource::Glyph {
            font_id,
            font_size,
            glyph_index,
            apply_glyph_bearing,
        } = sp.source
        else {
            stats.skipped_primitives += 1;
            return;
        };

        let s = target.scale.max(0.25);
        let subpixel_pos = match *last_subpixel_font {
            Some((id, cached)) if id == font_id => cached,
            _ => {
                let v = text_engine.font_subpixel_positioning(font_id);
                *last_subpixel_font = Some((font_id, v));
                v
            }
        };
        let is_identity =
            sp.transformation == gedk_platform::scene::TransformationMatrix::IDENTITY;
        let (moved_x, keyed_idx) = if subpixel_pos {
            phase_glyph_soft_coords(sp, is_identity, glyph_index, apply_glyph_bearing, s)
        } else {
            (sp.bounds.x, glyph_index)
        };

        let Some(bitmap) = self.fetch_glyph(text_engine, font_id, font_size, keyed_idx, stats)
        else {
            return;
        };
        if bitmap.width == 0 || bitmap.height == 0 {
            return;
        }
        stats.glyphs += 1;

        let inv_s = 1.0 / sp.glyph_scale.max(0.5);
        let logical_bounds = if apply_glyph_bearing {
            Rect::new(
                moved_x + bitmap.offset_x * inv_s,
                sp.bounds.y + bitmap.offset_y * inv_s,
                bitmap.width as f32 * inv_s,
                bitmap.height as f32 * inv_s,
            )
        } else {
            Rect::new(moved_x, sp.bounds.y, sp.bounds.width, sp.bounds.height)
        };

        let clip = clip_rect_px(sp.content_mask.bounds, target);
        if clip.is_empty() {
            return;
        }

        if is_identity {
            let x0 = (logical_bounds.x * s).round() as i32;
            let y0 = (logical_bounds.y * s).round() as i32;
            let scale_match = (sp.glyph_scale - s).abs() <= 1e-2
                || ((sp.glyph_scale - 1.0).abs() <= 1e-2 && (s - 1.0).abs() <= 1e-2);
            if scale_match {
                blit_glyph_exact(target, bitmap, x0, y0, sp.color, clip);
            } else {
                let dst_x0 = logical_bounds.x * s;
                let dst_y0 = logical_bounds.y * s;
                let dst_w = (logical_bounds.width * s).max(1.0);
                let dst_h = (logical_bounds.height * s).max(1.0);
                blit_glyph_scaled(
                    target,
                    bitmap,
                    dst_x0,
                    dst_y0,
                    dst_w,
                    dst_h,
                    sp.color,
                    clip,
                );
            }
        } else {
            // General affine transform (inverse-mapped nearest/bilinear).
            let m = sp.transformation.rotation_scale;
            let t = sp.transformation.translation;
            let det = m[0][0] * m[1][1] - m[0][1] * m[1][0];
            if det.abs() < 1e-6 {
                return;
            }
            let inv = [
                [m[1][1] / det, -m[0][1] / det],
                [-m[1][0] / det, m[0][0] / det],
            ];
            let corners = [
                (logical_bounds.x, logical_bounds.y),
                (logical_bounds.x + logical_bounds.width, logical_bounds.y),
                (
                    logical_bounds.x + logical_bounds.width,
                    logical_bounds.y + logical_bounds.height,
                ),
                (logical_bounds.x, logical_bounds.y + logical_bounds.height),
            ];
            let (mut min_x, mut min_y, mut max_x, mut max_y) =
                (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            for (cx, cy) in corners {
                let tx = m[0][0] * cx + m[0][1] * cy + t[0];
                let ty = m[1][0] * cx + m[1][1] * cy + t[1];
                min_x = min_x.min(tx * s);
                min_y = min_y.min(ty * s);
                max_x = max_x.max(tx * s);
                max_y = max_y.max(ty * s);
            }
            let bx0 = (min_x.floor() as i32).max(clip.x0);
            let by0 = (min_y.floor() as i32).max(clip.y0);
            let bx1 = (max_x.ceil() as i32).min(clip.x1);
            let by1 = (max_y.ceil() as i32).min(clip.y1);
            for py in by0..by1 {
                for px in bx0..bx1 {
                    let lx = (px as f32 + 0.5) / s - t[0];
                    let ly = (py as f32 + 0.5) / s - t[1];
                    let ox = inv[0][0] * lx + inv[0][1] * ly;
                    let oy = inv[1][0] * lx + inv[1][1] * ly;
                    let u = (ox - logical_bounds.x) / logical_bounds.width.max(1e-4);
                    let v = (oy - logical_bounds.y) / logical_bounds.height.max(1e-4);
                    if (0.0..1.0).contains(&u) && (0.0..1.0).contains(&v) {
                        let gx = (u * bitmap.width as f32) as u32;
                        let gy = (v * bitmap.height as f32) as u32;
                        blend_glyph_texel(target, px, py, bitmap, gx, gy, sp.color);
                    }
                }
            }
        }
    }

    fn draw_polychrome(
        &mut self,
        target: &mut Surface<'_>,
        text_engine: &TextEngine,
        sp: &PolychromeSprite,
        stats: &mut SoftwareRenderStats,
    ) {
        let clip = clip_rect_px(sp.content_mask.bounds, target);
        if clip.is_empty() || sp.opacity <= 0.0 {
            return;
        }
        match sp.source {
            PolychromeSource::Image(id) => {
                let Some(img) = self.images.get(&id) else {
                    stats.skipped_primitives += 1;
                    return;
                };
                stats.images += 1;
                draw_rgba_image(target, sp, img, clip);
            }
            PolychromeSource::Glyph {
                font_id,
                font_size,
                glyph_index,
                apply_glyph_bearing,
            } => {
                let Some(bitmap) =
                    self.fetch_glyph(text_engine, font_id, font_size, glyph_index, stats)
                else {
                    return;
                };
                if bitmap.width == 0 || bitmap.height == 0 {
                    return;
                }
                stats.glyphs += 1;
                let s = target.scale.max(0.25);
                let bounds = if apply_glyph_bearing {
                    Rect::new(
                        sp.bounds.x + bitmap.offset_x,
                        sp.bounds.y + bitmap.offset_y,
                        bitmap.width as f32,
                        bitmap.height as f32,
                    )
                } else {
                    sp.bounds
                };
                let dst_x0 = (bounds.x * s).round();
                let dst_y0 = (bounds.y * s).round();
                let dst_w = (bounds.width * s).max(1.0);
                let dst_h = (bounds.height * s).max(1.0);
                blit_glyph_scaled(
                    target,
                    bitmap,
                    dst_x0,
                    dst_y0,
                    dst_w,
                    dst_h,
                    [1.0, 1.0, 1.0, sp.opacity],
                    clip,
                );
            }
            PolychromeSource::Atlas(_) => {
                stats.skipped_primitives += 1;
            }
        }
    }
}

struct Surface<'a> {
    buf: &'a mut [u8],
    width: u32,
    height: u32,
    scale: f32,
    pixels_written: u64,
    #[cfg(target_arch = "x86_64")]
    avx2: bool,
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn has_avx2() -> bool {
    static HAS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HAS.get_or_init(|| std::arch::is_x86_feature_detected!("avx2"))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn fill_bgra_avx2(buf: &mut [u8], px: [u8; 4]) {
    use std::arch::x86_64::*;
    let word = i32::from_ne_bytes(px);
    let v = _mm256_set1_epi32(word);
    let mut ptr = buf.as_mut_ptr();
    let mut rem = buf.len();
    while rem >= 128 {
        unsafe {
            _mm256_storeu_si256(ptr.cast::<__m256i>(), v);
            _mm256_storeu_si256(ptr.add(32).cast::<__m256i>(), v);
            _mm256_storeu_si256(ptr.add(64).cast::<__m256i>(), v);
            _mm256_storeu_si256(ptr.add(96).cast::<__m256i>(), v);
            ptr = ptr.add(128);
        }
        rem -= 128;
    }
    while rem >= 32 {
        unsafe {
            _mm256_storeu_si256(ptr.cast::<__m256i>(), v);
            ptr = ptr.add(32);
        }
        rem -= 32;
    }
    if rem > 0 {
        let start = buf.len() - rem;
        buf[start..].as_chunks_mut::<4>().0.fill(px);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn blend_row_premul_avx2(row: &mut [[u8; 4]], src: [u8; 4]) {
    use std::arch::x86_64::*;
    let sa = src[3] as i16;
    let inv = 255i16 - sa;
    let v_inv = _mm256_set1_epi16(inv);
    let v_128 = _mm256_set1_epi16(128);
    let v_src16 = _mm256_setr_epi16(
        src[0] as i16, src[1] as i16, src[2] as i16, sa,
        src[0] as i16, src[1] as i16, src[2] as i16, sa,
        src[0] as i16, src[1] as i16, src[2] as i16, sa,
        src[0] as i16, src[1] as i16, src[2] as i16, sa,
    );
    let mut ptr = row.as_mut_ptr().cast::<u8>();
    let mut rem = row.len();
    while rem >= 4 {
        let d8 = unsafe { _mm_loadu_si128(ptr.cast::<__m128i>()) };
        let d16 = _mm256_cvtepu8_epi16(d8);
        let t = _mm256_add_epi16(_mm256_mullo_epi16(d16, v_inv), v_128);
        let q = _mm256_srli_epi16(_mm256_add_epi16(t, _mm256_srli_epi16(t, 8)), 8);
        let out16 = _mm256_add_epi16(q, v_src16);
        let lo = _mm256_castsi256_si128(out16);
        let hi = _mm256_extracti128_si256::<1>(out16);
        let out8 = _mm_packus_epi16(lo, hi);
        unsafe { _mm_storeu_si128(ptr.cast::<__m128i>(), out8) };
        ptr = unsafe { ptr.add(16) };
        rem -= 4;
    }
    if rem > 0 {
        let start = row.len() - rem;
        let tail = &mut row[start..];
        let inv_u = inv as u32;
        let src_packed = pack_rgba_u64(src);
        for dst in tail {
            blend_premul_packed(dst, src_packed, inv_u);
        }
    }
}

/// Batch-level AVX2 quad rasterizer: enters `target_feature(avx2)` ONCE per quad batch,
/// hoists all invariant SIMD constants across all quads in the batch, and uses an in-bounds
/// overlapping-tail `[len-4..len]` shift trick (zero stack `tmp` / `memcpy`) for `len >= 4`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn draw_quads_batch_avx2(
    target: &mut Surface<'_>,
    quads: &[Quad],
    vp_log_w: f32,
    vp_log_h: f32,
) {
    use std::arch::x86_64::*;

    let v_step8 = _mm256_set1_ps(8.0);
    let v_ramp8 = _mm256_setr_ps(0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0);
    let v_abs_mask8 = _mm256_castsi256_ps(_mm256_set1_epi32(0x7FFF_FFFF));
    let v_zero8 = _mm256_setzero_ps();
    let v_half8 = _mm256_set1_ps(0.5);
    let v_one8 = _mm256_set1_ps(1.0);
    let v_255f8 = _mm256_set1_ps(255.0);
    let v_zero_i = _mm_setzero_si128();
    let v_128 = _mm256_set1_epi16(128);
    let v_255 = _mm256_set1_epi16(255);
    let v_cov_shuf = _mm256_setr_epi8(
        0, 1, 0, 1, 0, 1, 0, 1,
        4, 5, 4, 5, 4, 5, 4, 5,
        8, 9, 8, 9, 8, 9, 8, 9,
        12, 13, 12, 13, 12, 13, 12, 13,
    );
    let tail_masks: [__m128i; 4] = [
        _mm_setzero_si128(),
        _mm_setr_epi32(-1, 0, 0, 0),
        _mm_setr_epi32(-1, -1, 0, 0),
        _mm_setr_epi32(-1, -1, -1, 0),
    ];

    let s = target.scale;
    let width = target.width as usize;
    let stride = width * 4;
    let mut total_written = 0u64;

    for q in quads {
        if !(q.bounds.x < vp_log_w
            && q.bounds.y < vp_log_h
            && q.bounds.x + q.bounds.width > 0.0
            && q.bounds.y + q.bounds.height > 0.0)
        {
            continue;
        }
        let clip = clip_rect_px(q.content_mask.bounds, target);
        let draw = bounds_rect_px(q.bounds, s).intersect(clip);
        if draw.is_empty() {
            continue;
        }
        let b = Rect::new(
            q.bounds.x * s,
            q.bounds.y * s,
            q.bounds.width * s,
            q.bounds.height * s,
        );
        let radii = clamp_radii(
            Corners {
                top_left: q.corner_radii.top_left * s,
                top_right: q.corner_radii.top_right * s,
                bottom_right: q.corner_radii.bottom_right * s,
                bottom_left: q.corner_radii.bottom_left * s,
            },
            b.width,
            b.height,
        );
        let bw = Edges {
            top: (q.border_widths.top * s).max(0.0),
            right: (q.border_widths.right * s).max(0.0),
            bottom: (q.border_widths.bottom * s).max(0.0),
            left: (q.border_widths.left * s).max(0.0),
        };
        let has_border = q.border_color[3] > 1e-4
            && (bw.top > 0.0 || bw.right > 0.0 || bw.bottom > 0.0 || bw.left > 0.0);

        if has_border {
            target.pixels_written += total_written;
            total_written = 0;
            draw_quad_general(target, q, b, radii, bw, true, draw);
            continue;
        }
        let QuadBackground::Solid(c) = q.background_fill else {
            target.pixels_written += total_written;
            total_written = 0;
            draw_quad_general(target, q, b, radii, bw, false, draw);
            continue;
        };
        let bg_px = premul_bgra8(c);
        if bg_px[3] == 0 {
            continue;
        }
        let uniform_r = radii[0] == radii[1] && radii[1] == radii[2] && radii[2] == radii[3];
        if !uniform_r {
            target.pixels_written += total_written;
            total_written = 0;
            draw_quad_solid_unbordered(target, b, radii, draw, bg_px);
            continue;
        }
        let ur = radii[0];
        if ur == 0.0
            && bg_px[3] == 255
            && (b.x - b.x.round()).abs() < 1e-2
            && (b.y - b.y.round()).abs() < 1e-2
            && (b.width - b.width.round()).abs() < 1e-2
            && (b.height - b.height.round()).abs() < 1e-2
        {
            let x0 = (b.x.round() as i32).max(clip.x0);
            let y0 = (b.y.round() as i32).max(clip.y0);
            let x1 = ((b.x + b.width).round() as i32).min(clip.x1);
            let y1 = ((b.y + b.height).round() as i32).min(clip.y1);
            if x0 < x1 && y0 < y1 {
                let row_len = (x1 - x0) as usize;
                let mut row_off = (y0 as usize * width + x0 as usize) * 4;
                for _ in y0..y1 {
                    unsafe { fill_bgra_avx2(&mut target.buf[row_off..row_off + row_len * 4], bg_px) };
                    row_off += stride;
                }
                total_written += (row_len as u64) * ((y1 - y0) as u64);
            }
            continue;
        }

        let hw = b.width * 0.5;
        let hh = b.height * 0.5;
        let cx = b.x + hw;
        let cy = b.y + hh;
        let hw_ur = hw - ur;
        let hh_ur = hh - ur;
        let sa_full = bg_px[3];
        let base_x = draw.x0;
        let row_len = (draw.x1 - draw.x0) as usize;
        let try_mid_split = row_len >= 12;
        let core_x0_straight = (b.x + 0.5).ceil() as i32;
        let core_x1_straight = (b.x + b.width - 0.5).floor() as i32;
        let core_x0_corner = (b.x + ur + 0.5).ceil() as i32;
        let core_x1_corner = (b.x + b.width - ur - 0.5).floor() as i32;

        let v_cx8 = _mm256_set1_ps(cx);
        let v_hw_ur8 = _mm256_set1_ps(hw_ur);
        let v_half_plus_ur8 = _mm256_set1_ps(0.5 + ur);
        let v_bg16 = _mm256_cvtepu8_epi16(_mm_set1_epi32(i32::from_ne_bytes(bg_px)));

        let full_row_len = width - draw.x0 as usize;
        let mut row_byte_off = (draw.y0 as usize * width + draw.x0 as usize) * 4;

        for py in draw.y0..draw.y1 {
            let fy = py as f32 + 0.5;
            let qy = (fy - cy).abs() - hh_ur;
            let oy = qy.max(0.0);
            let oy_sq = oy * oy;
            let straight_row = oy <= 0.0;
            let v_qy8 = _mm256_set1_ps(qy);
            let v_oy_sq8 = _mm256_set1_ps(oy_sq);

            let full_row = target.buf[row_byte_off..row_byte_off + full_row_len * 4]
                .as_chunks_mut::<4>()
                .0;
            row_byte_off += stride;

            let blend_4 = |ptr: *mut u8, cov_i32: __m128i, written: &mut u64| {
                let mask_nz = _mm_movemask_ps(_mm_castsi128_ps(_mm_cmpgt_epi32(cov_i32, v_zero_i)));
                if mask_nz != 0 {
                    let cov_dup = _mm256_broadcastsi128_si256(cov_i32);
                    let cov16 = _mm256_shuffle_epi8(cov_dup, v_cov_shuf);
                    let st = _mm256_add_epi16(_mm256_mullo_epi16(v_bg16, cov16), v_128);
                    let scaled = _mm256_srli_epi16(_mm256_add_epi16(st, _mm256_srli_epi16(st, 8)), 8);
                    let sa_lo = _mm256_shufflelo_epi16::<0xFF>(scaled);
                    let sa_all = _mm256_shufflehi_epi16::<0xFF>(sa_lo);
                    let inv = _mm256_sub_epi16(v_255, sa_all);

                    let d8 = unsafe { _mm_loadu_si128(ptr.cast::<__m128i>()) };
                    let d16 = _mm256_cvtepu8_epi16(d8);
                    let dt = _mm256_add_epi16(_mm256_mullo_epi16(d16, inv), v_128);
                    let dq = _mm256_srli_epi16(_mm256_add_epi16(dt, _mm256_srli_epi16(dt, 8)), 8);
                    let out16 = _mm256_add_epi16(scaled, dq);
                    let lo = _mm256_castsi256_si128(out16);
                    let hi = _mm256_extracti128_si256::<1>(out16);
                    let out8 = _mm_packus_epi16(lo, hi);
                    unsafe { _mm_storeu_si128(ptr.cast::<__m128i>(), out8) };
                    *written += (mask_nz as u32).count_ones() as u64;
                }
            };

            let shade_span = |avail: &mut [[u8; 4]], len: usize, x_start: i32, written: &mut u64| {
                if len == 0 {
                    return;
                }
                let fx0 = x_start as f32 + 0.5;
                let mut v_fx8 = _mm256_add_ps(_mm256_set1_ps(fx0), v_ramp8);
                let mut ptr = avail.as_mut_ptr().cast::<u8>();
                let n8 = len & !7usize;
                let mut i = 0usize;
                while i < n8 {
                    let dx = _mm256_and_ps(_mm256_sub_ps(v_fx8, v_cx8), v_abs_mask8);
                    let qx = _mm256_sub_ps(dx, v_hw_ur8);
                    let dist = if straight_row {
                        _mm256_max_ps(qx, v_qy8)
                    } else {
                        let ox = _mm256_max_ps(qx, v_zero8);
                        _mm256_sqrt_ps(_mm256_add_ps(_mm256_mul_ps(ox, ox), v_oy_sq8))
                    };
                    let cov = _mm256_min_ps(
                        _mm256_max_ps(_mm256_sub_ps(v_half_plus_ur8, dist), v_zero8),
                        v_one8,
                    );
                    let cov8 = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(cov, v_255f8), v_half8));
                    blend_4(ptr, _mm256_castsi256_si128(cov8), written);
                    blend_4(unsafe { ptr.add(16) }, _mm256_extracti128_si256::<1>(cov8), written);
                    ptr = unsafe { ptr.add(32) };
                    v_fx8 = _mm256_add_ps(v_fx8, v_step8);
                    i += 8;
                }
                let rem = len - n8;
                if rem > 0 {
                    let dx = _mm256_and_ps(_mm256_sub_ps(v_fx8, v_cx8), v_abs_mask8);
                    let qx = _mm256_sub_ps(dx, v_hw_ur8);
                    let dist = if straight_row {
                        _mm256_max_ps(qx, v_qy8)
                    } else {
                        let ox = _mm256_max_ps(qx, v_zero8);
                        _mm256_sqrt_ps(_mm256_add_ps(_mm256_mul_ps(ox, ox), v_oy_sq8))
                    };
                    let cov = _mm256_min_ps(
                        _mm256_max_ps(_mm256_sub_ps(v_half_plus_ur8, dist), v_zero8),
                        v_one8,
                    );
                    let cov8 = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(cov, v_255f8), v_half8));
                    let cov_lo = _mm256_castsi256_si128(cov8);
                    if rem >= 4 {
                        blend_4(ptr, cov_lo, written);
                        let tail = rem - 4;
                        if tail > 0 {
                            let cov_hi = _mm_and_si128(
                                _mm256_extracti128_si256::<1>(cov8),
                                tail_masks[tail],
                            );
                            if n8 + 8 <= avail.len() {
                                blend_4(unsafe { ptr.add(16) }, cov_hi, written);
                            } else {
                                let mut tmp = [[0u8; 4]; 4];
                                tmp[..tail].copy_from_slice(&avail[n8 + 4..len]);
                                blend_4(tmp.as_mut_ptr().cast::<u8>(), cov_hi, written);
                                avail[n8 + 4..len].copy_from_slice(&tmp[..tail]);
                            }
                        }
                    } else {
                        let cov_masked = _mm_and_si128(cov_lo, tail_masks[rem]);
                        if n8 + 4 <= avail.len() {
                            blend_4(ptr, cov_masked, written);
                        } else {
                            let mut tmp = [[0u8; 4]; 4];
                            tmp[..rem].copy_from_slice(&avail[n8..len]);
                            blend_4(tmp.as_mut_ptr().cast::<u8>(), cov_masked, written);
                            avail[n8..len].copy_from_slice(&tmp[..rem]);
                        }
                    }
                }
            };

            if try_mid_split && fy >= b.y + 0.5 && fy <= b.y + b.height - 0.5 {
                let in_straight_y = fy >= b.y + ur + 0.5 && fy <= b.y + b.height - ur - 0.5;
                let (lx, rx) = if in_straight_y {
                    (core_x0_straight, core_x1_straight)
                } else {
                    (core_x0_corner, core_x1_corner)
                };
                let mid_x0 = lx.max(draw.x0);
                let mid_x1 = rx.min(draw.x1);
                if mid_x1 - mid_x0 >= 8 {
                    let m0 = (mid_x0 - base_x) as usize;
                    let m1 = (mid_x1 - base_x) as usize;
                    if m0 > 0 {
                        shade_span(full_row, m0, draw.x0, &mut total_written);
                    }
                    if sa_full == 255 {
                        full_row[m0..m1].fill(bg_px);
                    } else {
                        unsafe { blend_row_premul_avx2(&mut full_row[m0..m1], bg_px) };
                    }
                    total_written += (m1 - m0) as u64;
                    if m1 < row_len {
                        shade_span(&mut full_row[m1..], row_len - m1, mid_x1, &mut total_written);
                    }
                    continue;
                }
            }
            shade_span(full_row, row_len, draw.x0, &mut total_written);
        }
    }
    target.pixels_written += total_written;
}

/// 4-wide AVX2 A8 glyph blitter for opaque glyph colors (`sa_base == 255`).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn blit_glyph_exact_a8_opaque_avx2(
    target: &mut Surface<'_>,
    bitmap: &GlyphBitmap,
    x0: i32,
    y0: i32,
    bx0: i32,
    by0: i32,
    bx1: i32,
    by1: i32,
    sb: u32,
    sg: u32,
    sr: u32,
) {
    use std::arch::x86_64::*;
    let bw = bitmap.width as usize;
    let gx0 = (bx0 - x0) as usize;
    let span = (bx1 - bx0) as usize;
    let n4 = span & !3usize;
    let opaque_px = [sb as u8, sg as u8, sr as u8, 255];

    let v_128 = _mm256_set1_epi16(128);
    let v_255 = _mm256_set1_epi16(255);
    let v_src16 = _mm256_setr_epi16(
        sb as i16, sg as i16, sr as i16, 255,
        sb as i16, sg as i16, sr as i16, 255,
        sb as i16, sg as i16, sr as i16, 255,
        sb as i16, sg as i16, sr as i16, 255,
    );
    let v_cov_shuf = _mm256_setr_epi8(
        0, -1, 0, -1, 0, -1, 0, -1,
        1, -1, 1, -1, 1, -1, 1, -1,
        2, -1, 2, -1, 2, -1, 2, -1,
        3, -1, 3, -1, 3, -1, 3, -1,
    );

    let width = target.width as usize;
    let stride = width * 4;
    let mut row_byte_off = (by0 as usize * width + bx0 as usize) * 4;
    let mut src_off = (by0 - y0) as usize * bw + gx0;
    let mut written = 0u64;

    for _py in by0..by1 {
        let src_row = &bitmap.pixels[src_off..src_off + span];
        let dst_row = target.buf[row_byte_off..row_byte_off + span * 4]
            .as_chunks_mut::<4>()
            .0;
        src_off += bw;
        row_byte_off += stride;

        let mut i = 0usize;
        let mut dst_ptr = dst_row.as_mut_ptr().cast::<u8>();
        while i < n4 {
            let cov4 = u32::from_ne_bytes([
                src_row[i],
                src_row[i + 1],
                src_row[i + 2],
                src_row[i + 3],
            ]);
            if cov4 != 0 {
                let cov_v = _mm256_set1_epi32(cov4 as i32);
                let cov16 = _mm256_shuffle_epi8(cov_v, v_cov_shuf);
                let st = _mm256_add_epi16(_mm256_mullo_epi16(v_src16, cov16), v_128);
                let premul = _mm256_srli_epi16(_mm256_add_epi16(st, _mm256_srli_epi16(st, 8)), 8);
                let inv = _mm256_sub_epi16(v_255, cov16);
                let d8 = unsafe { _mm_loadu_si128(dst_ptr.cast::<__m128i>()) };
                let d16 = _mm256_cvtepu8_epi16(d8);
                let dt = _mm256_add_epi16(_mm256_mullo_epi16(d16, inv), v_128);
                let dq = _mm256_srli_epi16(_mm256_add_epi16(dt, _mm256_srli_epi16(dt, 8)), 8);
                let out16 = _mm256_add_epi16(premul, dq);
                let lo = _mm256_castsi256_si128(out16);
                let hi = _mm256_extracti128_si256::<1>(out16);
                let out8 = _mm_packus_epi16(lo, hi);
                unsafe { _mm_storeu_si128(dst_ptr.cast::<__m128i>(), out8) };
                written += (src_row[i] != 0) as u64
                    + (src_row[i + 1] != 0) as u64
                    + (src_row[i + 2] != 0) as u64
                    + (src_row[i + 3] != 0) as u64;
            }
            dst_ptr = unsafe { dst_ptr.add(16) };
            i += 4;
        }
        for (dst, &cov) in dst_row[n4..].iter_mut().zip(&src_row[n4..]) {
            if cov == 0 {
                continue;
            }
            if cov == 255 {
                *dst = opaque_px;
            } else {
                let cov_u = cov as u32;
                let inv = 255 - cov_u;
                let pb = div255_round(sb * cov_u);
                let pg = div255_round(sg * cov_u);
                let pr = div255_round(sr * cov_u);
                dst[0] = (pb + div255_round(dst[0] as u32 * inv)).min(255) as u8;
                dst[1] = (pg + div255_round(dst[1] as u32 * inv)).min(255) as u8;
                dst[2] = (pr + div255_round(dst[2] as u32 * inv)).min(255) as u8;
                dst[3] = (cov_u + div255_round(dst[3] as u32 * inv)).min(255) as u8;
            }
            written += 1;
        }
    }
    target.pixels_written += written;
}

#[inline(always)]
fn blend_premul_pixel_u8(dst: &mut [u8; 4], src: [u8; 4]) {
    let sa = src[3] as u32;
    if sa == 255 {
        *dst = src;
    } else if sa > 0 {
        blend_premul_packed(dst, pack_rgba_u64(src), 255 - sa);
    }
}

#[inline(always)]
fn blend_straight_u8(dst: &mut [u8; 4], sb: u32, sg: u32, sr: u32, sa: u32) {
    if sa == 255 {
        *dst = [sb as u8, sg as u8, sr as u8, 255];
    } else if sa > 0 {
        let inv = 255 - sa;
        let pb = div255_round(sb * sa);
        let pg = div255_round(sg * sa);
        let pr = div255_round(sr * sa);
        dst[0] = (pb + div255_round(dst[0] as u32 * inv)).min(255) as u8;
        dst[1] = (pg + div255_round(dst[1] as u32 * inv)).min(255) as u8;
        dst[2] = (pr + div255_round(dst[2] as u32 * inv)).min(255) as u8;
        dst[3] = (sa + div255_round(dst[3] as u32 * inv)).min(255) as u8;
    }
}

impl Surface<'_> {
    #[inline(always)]
    fn row_chunks_mut(&mut self, py: i32, x0: i32, x1: i32) -> &mut [[u8; 4]] {
        debug_assert!(py >= 0 && (py as u32) < self.height);
        debug_assert!(x0 >= 0 && x1 >= x0 && (x1 as u32) <= self.width);
        let start = ((py as u32 * self.width + x0 as u32) * 4) as usize;
        let end = start + ((x1 - x0) as usize) * 4;
        self.buf[start..end].as_chunks_mut::<4>().0
    }

    /// Fills or source-over blends a uniform premultiplied BGRA8 pixel across `[x0..x1)` on row `py`.
    #[inline]
    fn blend_row_premul(&mut self, py: i32, x0: i32, x1: i32, src: [u8; 4]) {
        if x0 >= x1 || src[3] == 0 {
            return;
        }
        let count = (x1 - x0) as u64;
        #[cfg(target_arch = "x86_64")]
        let avx2 = self.avx2;
        let row = self.row_chunks_mut(py, x0, x1);
        let sa = src[3] as u32;
        if sa == 255 {
            row.fill(src);
        } else {
            #[cfg(target_arch = "x86_64")]
            if row.len() >= 4 && avx2 {
                // SAFETY: `avx2` verified AVX2 support at runtime.
                unsafe { blend_row_premul_avx2(row, src) };
                self.pixels_written += count;
                return;
            }
            let inv = 255 - sa;
            let sb = src[0];
            let sg = src[1];
            let sr = src[2];
            let sa_u8 = src[3];
            for dst in row {
                dst[0] = sb.saturating_add(div255_round(dst[0] as u32 * inv) as u8);
                dst[1] = sg.saturating_add(div255_round(dst[1] as u32 * inv) as u8);
                dst[2] = sr.saturating_add(div255_round(dst[2] as u32 * inv) as u8);
                dst[3] = sa_u8.saturating_add(div255_round(dst[3] as u32 * inv) as u8);
            }
        }
        self.pixels_written += count;
    }

    #[inline(always)]
    fn blend_premul_unchecked(&mut self, x: i32, y: i32, src: [u8; 4]) {
        if src[3] == 0 {
            return;
        }
        let idx = ((y as u32 * self.width + x as u32) * 4) as usize;
        let dst: &mut [u8; 4] = (&mut self.buf[idx..idx + 4]).try_into().unwrap();
        blend_premul_pixel_u8(dst, src);
        self.pixels_written += 1;
    }

    #[inline]
    fn blend_straight(&mut self, x: i32, y: i32, src: [f32; 4]) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let sa = src[3].clamp(0.0, 1.0);
        if sa <= 1e-4 {
            return;
        }
        let px = premul_bgra8([src[0], src[1], src[2], sa]);
        self.blend_premul_unchecked(x, y, px);
    }
}

#[derive(Clone, Copy)]
struct IRect {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

impl IRect {
    #[inline(always)]
    fn is_empty(self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }

    #[inline(always)]
    fn intersect(self, other: Self) -> Self {
        Self {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        }
    }
}

#[inline(always)]
fn clip_rect_px(logical: Rect, target: &Surface<'_>) -> IRect {
    let w = target.width as i32;
    let h = target.height as i32;
    let s = target.scale;
    // Fast path for unbounded / full-viewport content masks (skips 4 floor/ceil ops).
    if logical.x <= 0.0
        && logical.y <= 0.0
        && (logical.x + logical.width) * s >= w as f32
        && (logical.y + logical.height) * s >= h as f32
    {
        return IRect {
            x0: 0,
            y0: 0,
            x1: w,
            y1: h,
        };
    }
    IRect {
        x0: (logical.x * s).floor() as i32,
        y0: (logical.y * s).floor() as i32,
        x1: ((logical.x + logical.width) * s).ceil() as i32,
        y1: ((logical.y + logical.height) * s).ceil() as i32,
    }
    .intersect(IRect {
        x0: 0,
        y0: 0,
        x1: w,
        y1: h,
    })
}

#[inline]
fn bounds_rect_px(logical: Rect, s: f32) -> IRect {
    IRect {
        x0: (logical.x * s).floor() as i32,
        y0: (logical.y * s).floor() as i32,
        x1: ((logical.x + logical.width) * s).ceil() as i32,
        y1: ((logical.y + logical.height) * s).ceil() as i32,
    }
}

#[inline(always)]
fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

#[inline(always)]
fn premul_bgra8(c: [f32; 4]) -> [u8; 4] {
    let a = c[3].clamp(0.0, 1.0);
    [to_u8(c[2] * a), to_u8(c[1] * a), to_u8(c[0] * a), to_u8(a)]
}

#[inline(always)]
fn premul_bgra8_scaled(px: [u8; 4], cov_u8: u32) -> [u8; 4] {
    if cov_u8 == 255 {
        px
    } else if cov_u8 == 0 {
        [0; 4]
    } else {
        unpack_rgba_u64(div255_round_u64(pack_rgba_u64(px), cov_u8))
    }
}

#[inline(always)]
fn clamp_radii(r: Corners, w: f32, h: f32) -> [f32; 4] {
    let mut tl = r.top_left.max(0.0);
    let mut tr = r.top_right.max(0.0);
    let mut br = r.bottom_right.max(0.0);
    let mut bl = r.bottom_left.max(0.0);
    // Common case: radii already fit within width/height (zero float divisions).
    if tl + tr <= w && bl + br <= w && tl + bl <= h && tr + br <= h {
        return [tl, tr, br, bl];
    }
    let k = [
        w / (tl + tr).max(1e-5),
        w / (bl + br).max(1e-5),
        h / (tl + bl).max(1e-5),
        h / (tr + br).max(1e-5),
    ]
    .into_iter()
    .fold(1.0_f32, f32::min);
    if k < 1.0 {
        tl *= k;
        tr *= k;
        br *= k;
        bl *= k;
    }
    [tl, tr, br, bl]
}

/// Precomputed rounded rectangle geometry for branch-lean, `sqrt`-only SDF evaluation.
#[derive(Clone, Copy)]
struct RoundedBox {
    hw: f32,
    hh: f32,
    cx: f32,
    cy: f32,
    radii: [f32; 4],
}

impl RoundedBox {
    #[inline(always)]
    fn new(bounds: Rect, radii: [f32; 4]) -> Self {
        let hw = bounds.width * 0.5;
        let hh = bounds.height * 0.5;
        Self {
            hw,
            hh,
            cx: bounds.x + hw,
            cy: bounds.y + hh,
            radii,
        }
    }

    #[inline(always)]
    fn sdf(&self, px: f32, py: f32) -> f32 {
        let dx = px - self.cx;
        let dy = py - self.cy;
        let r = if dy < 0.0 {
            if dx < 0.0 {
                self.radii[0]
            } else {
                self.radii[1]
            }
        } else if dx < 0.0 {
            self.radii[3]
        } else {
            self.radii[2]
        };
        let qx = dx.abs() - self.hw + r;
        let qy = dy.abs() - self.hh + r;
        let ox = qx.max(0.0);
        let oy = qy.max(0.0);
        let out = if ox > 0.0 && oy > 0.0 {
            (ox * ox + oy * oy).sqrt()
        } else {
            ox + oy
        };
        let inside = qx.max(qy).min(0.0);
        out + inside - r
    }
}

/// Precomputed `0.5 * (1 - erf(u))` mapped to `u8` (`0..=255`) over `u ∈ [-3.0, 3.0]`.
/// Eliminates per-pixel `expf()` and 5th-degree rational polynomials in `draw_shadow` while
/// matching analytical `erf_approx` within <= 1 LSB.
const ERF_LUT_LEN: usize = 1024;
const ERF_LUT_MIN: f32 = -3.0;
const ERF_LUT_MAX: f32 = 3.0;
const ERF_LUT_SCALE: f32 = (ERF_LUT_LEN - 1) as f32 / (ERF_LUT_MAX - ERF_LUT_MIN);

fn erf_falloff_lut() -> &'static [u8; ERF_LUT_LEN] {
    static LUT: std::sync::OnceLock<[u8; ERF_LUT_LEN]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = [0u8; ERF_LUT_LEN];
        for (i, slot) in table.iter_mut().enumerate() {
            let u = ERF_LUT_MIN + (i as f32) / ERF_LUT_SCALE;
            let cov = 0.5 * (1.0 - erf_approx(u));
            *slot = to_u8(cov);
        }
        table
    })
}

#[inline(always)]
fn erf_falloff_u8(lut: &[u8; ERF_LUT_LEN], u: f32) -> u32 {
    if u >= ERF_LUT_MAX {
        0
    } else if u <= ERF_LUT_MIN {
        255
    } else {
        let idx = ((u - ERF_LUT_MIN) * ERF_LUT_SCALE + 0.5) as usize;
        lut[idx.min(ERF_LUT_LEN - 1)] as u32
    }
}

/// 4096-entry linear-to-sRGB LUT (4 KB) eliminating per-stop `powf(1/2.4)` in Oklab gradients.
const LINEAR_SRGB_LUT_LEN: usize = 4096;

fn linear_to_srgb_lut() -> &'static [u8; LINEAR_SRGB_LUT_LEN] {
    static LUT: std::sync::OnceLock<[u8; LINEAR_SRGB_LUT_LEN]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = [0u8; LINEAR_SRGB_LUT_LEN];
        for (i, slot) in table.iter_mut().enumerate() {
            let c = i as f32 / (LINEAR_SRGB_LUT_LEN - 1) as f32;
            *slot = to_u8(linear_to_srgb(c));
        }
        table
    })
}

/// 256-entry gradient LUT size (1 KB stack-resident, zero heap alloc, <= 0.5 LSB in BGRA8).
const GRADIENT_LUT_LEN: usize = 256;

/// Hoisted per-primitive background evaluator so trig, Oklab `powf`/`cbrt`, and stop math
/// execute once per primitive rather than once per pixel.
enum PreparedBackground {
    Solid {
        premul: [u8; 4],
    },
    LinearGradient {
        cx: f32,
        cy: f32,
        step_x: f32,
        step_y: f32,
        bias: f32,
        lut: [[u8; 4]; GRADIENT_LUT_LEN],
        opaque: bool,
    },
    PatternSlash {
        origin_x: f32,
        origin_y: f32,
        width: f32,
        period: f32,
        premul: [u8; 4],
    },
    Checkerboard {
        origin_x: f32,
        origin_y: f32,
        inv_cell: f32,
        premul: [u8; 4],
    },
}

impl PreparedBackground {
    fn new(bg: QuadBackground, bounds: Rect) -> Self {
        match bg {
            QuadBackground::Solid(c) => Self::Solid {
                premul: premul_bgra8(c),
            },
            QuadBackground::LinearGradient {
                angle_deg,
                color_space,
                stops,
            } => {
                let rad = angle_deg.to_radians();
                let dir_x = rad.sin();
                let dir_y = -rad.cos();
                let hw = bounds.width * 0.5;
                let hh = bounds.height * 0.5;
                let cx = bounds.x + hw;
                let cy = bounds.y + hh;
                let extent = (hw * dir_x.abs() + hh * dir_y.abs()).max(1e-5);
                let inv_2extent = 0.5 / extent;
                let p0 = stops[0].percentage;
                let p1 = stops[1].percentage;
                let dp = p1 - p0;
                let (step_x, step_y, bias) = if dp.abs() < 1e-5 {
                    (dir_x * inv_2extent, dir_y * inv_2extent, 0.5 - p0)
                } else {
                    let inv_dp = 1.0 / dp;
                    (
                        dir_x * inv_2extent * inv_dp,
                        dir_y * inv_2extent * inv_dp,
                        (0.5 - p0) * inv_dp,
                    )
                };

                let mut lut = [[0u8; 4]; GRADIENT_LUT_LEN];
                let mut all_opaque = true;
                match color_space {
                    GradientColorSpace::Srgb => {
                        let a = stops[0].color;
                        let b = stops[1].color;
                        for (i, slot) in lut.iter_mut().enumerate() {
                            let t = i as f32 / (GRADIENT_LUT_LEN - 1) as f32;
                            let px = premul_bgra8(lerp_rgba(a, b, t));
                            all_opaque &= px[3] == 255;
                            *slot = px;
                        }
                    }
                    GradientColorSpace::Oklab => {
                        let a = stops[0].color;
                        let b = stops[1].color;
                        let oa = linear_to_oklab(
                            srgb_to_linear(a[0]),
                            srgb_to_linear(a[1]),
                            srgb_to_linear(a[2]),
                        );
                        let ob = linear_to_oklab(
                            srgb_to_linear(b[0]),
                            srgb_to_linear(b[1]),
                            srgb_to_linear(b[2]),
                        );
                        let srgb_lut = linear_to_srgb_lut();
                        let srgb_scale = (LINEAR_SRGB_LUT_LEN - 1) as f32;
                        let opaque_stops = a[3] >= 1.0 - 1e-4 && b[3] >= 1.0 - 1e-4;
                        for (i, slot) in lut.iter_mut().enumerate() {
                            let t = i as f32 / (GRADIENT_LUT_LEN - 1) as f32;
                            let ok = [
                                oa[0] + (ob[0] - oa[0]) * t,
                                oa[1] + (ob[1] - oa[1]) * t,
                                oa[2] + (ob[2] - oa[2]) * t,
                            ];
                            let lin = oklab_to_linear(ok);
                            let r = srgb_lut[(lin[0].clamp(0.0, 1.0) * srgb_scale + 0.5) as usize];
                            let g = srgb_lut[(lin[1].clamp(0.0, 1.0) * srgb_scale + 0.5) as usize];
                            let bl = srgb_lut[(lin[2].clamp(0.0, 1.0) * srgb_scale + 0.5) as usize];
                            if opaque_stops {
                                *slot = [bl, g, r, 255];
                            } else {
                                let au = to_u8(a[3] + (b[3] - a[3]) * t) as u32;
                                all_opaque &= au == 255;
                                *slot = [
                                    div255_round(bl as u32 * au) as u8,
                                    div255_round(g as u32 * au) as u8,
                                    div255_round(r as u32 * au) as u8,
                                    au as u8,
                                ];
                            }
                        }
                    }
                }
                if dp.abs() < 1e-5 {
                    let c0 = premul_bgra8(stops[0].color);
                    let c1 = premul_bgra8(stops[1].color);
                    all_opaque = c0[3] == 255 && c1[3] == 255;
                    for (i, slot) in lut.iter_mut().enumerate() {
                        *slot = if i < GRADIENT_LUT_LEN / 2 { c0 } else { c1 };
                    }
                    return Self::LinearGradient {
                        cx,
                        cy,
                        step_x: step_x * 1e4,
                        step_y: step_y * 1e4,
                        bias: bias * 1e4 + 0.5,
                        lut,
                        opaque: all_opaque,
                    };
                }
                Self::LinearGradient {
                    cx,
                    cy,
                    step_x,
                    step_y,
                    bias,
                    lut,
                    opaque: all_opaque,
                }
            }
            QuadBackground::PatternSlash {
                color,
                width,
                interval,
            } => Self::PatternSlash {
                origin_x: bounds.x,
                origin_y: bounds.y,
                width,
                period: (width + interval).max(1.0),
                premul: premul_bgra8(color),
            },
            QuadBackground::Checkerboard { color, cell_size } => Self::Checkerboard {
                origin_x: bounds.x,
                origin_y: bounds.y,
                inv_cell: 1.0 / cell_size.max(1.0),
                premul: premul_bgra8(color),
            },
        }
    }

    #[inline(always)]
    fn sample_premul(&self, fx: f32, fy: f32) -> [u8; 4] {
        match self {
            Self::Solid { premul, .. } => *premul,
            Self::LinearGradient {
                cx,
                cy,
                step_x,
                step_y,
                bias,
                lut,
                ..
            } => {
                let t = ((fx - *cx) * *step_x + (fy - *cy) * *step_y + *bias).clamp(0.0, 1.0);
                let idx = (t * (GRADIENT_LUT_LEN - 1) as f32 + 0.5) as usize;
                lut[idx]
            }
            Self::PatternSlash {
                origin_x,
                origin_y,
                width,
                period,
                premul,
            } => {
                let pos = ((fx - *origin_x) + (fy - *origin_y)).rem_euclid(*period);
                if pos < *width { *premul } else { [0; 4] }
            }
            Self::Checkerboard {
                origin_x,
                origin_y,
                inv_cell,
                premul,
            } => {
                let ix = ((fx - *origin_x) * *inv_cell).floor() as i32;
                let iy = ((fy - *origin_y) * *inv_cell).floor() as i32;
                if (ix + iy) & 1 == 0 { *premul } else { [0; 4] }
            }
        }
    }

    /// Renders an unmasked full-coverage span `[x0..x1)` on row `py` directly without SDF work.
    #[inline]
    fn fill_span(&self, target: &mut Surface<'_>, py: i32, x0: i32, x1: i32) {
        if x0 >= x1 {
            return;
        }
        match self {
            Self::Solid { premul, .. } => {
                target.blend_row_premul(py, x0, x1, *premul);
            }
            Self::LinearGradient {
                cx,
                cy,
                step_x,
                step_y,
                bias,
                lut,
                opaque,
            } => {
                let fy = py as f32 + 0.5;
                let mut t = ((x0 as f32 + 0.5) - *cx) * *step_x + (fy - *cy) * *step_y + *bias;
                let dx = *step_x;
                let scale = (GRADIENT_LUT_LEN - 1) as f32;
                let count = (x1 - x0) as u64;
                let row = target.row_chunks_mut(py, x0, x1);
                if *opaque {
                    for dst in row {
                        let idx = (t.clamp(0.0, 1.0) * scale + 0.5) as usize;
                        *dst = lut[idx];
                        t += dx;
                    }
                } else {
                    for dst in row {
                        let idx = (t.clamp(0.0, 1.0) * scale + 0.5) as usize;
                        blend_premul_pixel_u8(dst, lut[idx]);
                        t += dx;
                    }
                }
                target.pixels_written += count;
            }
            Self::PatternSlash {
                origin_x,
                origin_y,
                width,
                period,
                premul,
            } => {
                if premul[3] == 0 {
                    return;
                }
                let fy = py as f32 + 0.5;
                let row = target.row_chunks_mut(py, x0, x1);
                let mut written = 0u64;
                let mut pos = ((x0 as f32 + 0.5 - *origin_x) + (fy - *origin_y)).rem_euclid(*period);
                let w = *width;
                let p = *period;
                let px = *premul;
                for dst in row {
                    if pos < w {
                        blend_premul_pixel_u8(dst, px);
                        written += 1;
                    }
                    pos += 1.0;
                    if pos >= p {
                        pos -= p;
                    }
                }
                target.pixels_written += written;
            }
            Self::Checkerboard {
                origin_x,
                origin_y,
                inv_cell,
                premul,
            } => {
                if premul[3] == 0 {
                    return;
                }
                let fy = py as f32 + 0.5;
                let iy = ((fy - *origin_y) * *inv_cell).floor() as i32;
                let row = target.row_chunks_mut(py, x0, x1);
                let mut written = 0u64;
                let px = *premul;
                let ox = *origin_x;
                let ic = *inv_cell;
                for (i, dst) in row.iter_mut().enumerate() {
                    let ix = (((x0 + i as i32) as f32 + 0.5 - ox) * ic).floor() as i32;
                    if (ix + iy) & 1 == 0 {
                        blend_premul_pixel_u8(dst, px);
                        written += 1;
                    }
                }
                target.pixels_written += written;
            }
        }
    }
}

#[inline(always)]
fn lerp_rgba(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3] + (b[3] - a[3]) * t,
    ]
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    let c = c.max(0.0);
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn linear_to_oklab(r: f32, g: f32, b: f32) -> [f32; 3] {
    let l = (0.41222146 * r + 0.53633255 * g + 0.051445995 * b).cbrt();
    let m = (0.2119035 * r + 0.6806995 * g + 0.10739696 * b).cbrt();
    let s = (0.08830246 * r + 0.28171885 * g + 0.6299787 * b).cbrt();
    [
        0.21045426 * l + 0.7936178 * m - 0.004072047 * s,
        1.9779985 * l - 2.4285922 * m + 0.4505937 * s,
        0.025904037 * l + 0.78277177 * m - 0.80867577 * s,
    ]
}

fn oklab_to_linear(ok: [f32; 3]) -> [f32; 3] {
    let l_ = ok[0] + 0.39633778 * ok[1] + 0.21580376 * ok[2];
    let m_ = ok[0] - 0.105561346 * ok[1] - 0.06385417 * ok[2];
    let s_ = ok[0] - 0.08948418 * ok[1] - 1.2914855 * ok[2];
    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;
    [
        4.0767417 * l - 3.3077116 * m + 0.23096994 * s,
        -1.268438 * l + 2.6097574 * m - 0.34131938 * s,
        -0.0041960863 * l - 0.7034186 * m + 1.7076147 * s,
    ]
}

fn draw_quad(target: &mut Surface<'_>, q: &Quad) {
    let s = target.scale;
    let clip = clip_rect_px(q.content_mask.bounds, target);
    let draw = bounds_rect_px(q.bounds, s).intersect(clip);
    if draw.is_empty() {
        return;
    }

    let b = Rect::new(
        q.bounds.x * s,
        q.bounds.y * s,
        q.bounds.width * s,
        q.bounds.height * s,
    );
    let radii = clamp_radii(
        Corners {
            top_left: q.corner_radii.top_left * s,
            top_right: q.corner_radii.top_right * s,
            bottom_right: q.corner_radii.bottom_right * s,
            bottom_left: q.corner_radii.bottom_left * s,
        },
        b.width,
        b.height,
    );

    let bw = Edges {
        top: (q.border_widths.top * s).max(0.0),
        right: (q.border_widths.right * s).max(0.0),
        bottom: (q.border_widths.bottom * s).max(0.0),
        left: (q.border_widths.left * s).max(0.0),
    };
    let has_border = q.border_color[3] > 1e-4
        && (bw.top > 0.0 || bw.right > 0.0 || bw.bottom > 0.0 || bw.left > 0.0);

    // Fast path for solid unbordered quads (zero inner_box / border / PreparedBackground overhead).
    if !has_border
        && let QuadBackground::Solid(c) = q.background_fill
    {
        let bg_px = premul_bgra8(c);
        if bg_px[3] == 0 {
            return;
        }
        if radii == [0.0; 4]
            && bg_px[3] == 255
            && (b.x - b.x.round()).abs() < 1e-2
            && (b.y - b.y.round()).abs() < 1e-2
            && (b.width - b.width.round()).abs() < 1e-2
            && (b.height - b.height.round()).abs() < 1e-2
        {
            let x0 = (b.x.round() as i32).max(clip.x0);
            let y0 = (b.y.round() as i32).max(clip.y0);
            let x1 = ((b.x + b.width).round() as i32).min(clip.x1);
            let y1 = ((b.y + b.height).round() as i32).min(clip.y1);
            if x0 < x1 && y0 < y1 {
                for py in y0..y1 {
                    target.blend_row_premul(py, x0, x1, bg_px);
                }
            }
            return;
        }
        draw_quad_solid_unbordered(target, b, radii, draw, bg_px);
        return;
    }

    draw_quad_general(target, q, b, radii, bw, has_border, draw);
}

#[inline]
fn draw_quad_solid_unbordered(
    target: &mut Surface<'_>,
    b: Rect,
    radii: [f32; 4],
    draw: IRect,
    bg_px: [u8; 4],
) {
    let uniform_r = radii[0] == radii[1] && radii[1] == radii[2] && radii[2] == radii[3];

    let hw = b.width * 0.5;
    let hh = b.height * 0.5;
    let cx = b.x + hw;
    let cy = b.y + hh;

    let max_l = radii[0].max(radii[3]);
    let max_r = radii[1].max(radii[2]);
    let max_t = radii[0].max(radii[1]);
    let max_b = radii[2].max(radii[3]);
    let core_x0_straight = (b.x + 0.5).ceil() as i32;
    let core_x1_straight = (b.x + b.width - 0.5).floor() as i32;
    let core_x0_corner = (b.x + max_l + 0.5).ceil() as i32;
    let core_x1_corner = (b.x + b.width - max_r - 0.5).floor() as i32;

    let ur = radii[0];
    let hw_ur = hw - ur;
    let hh_ur = hh - ur;
    let r_box = RoundedBox {
        hw,
        hh,
        cx,
        cy,
        radii,
    };

    let sa_full = bg_px[3];
    let inv_full = 255 - sa_full as u32;
    let bg_packed = pack_rgba_u64(bg_px);
    let base_x = draw.x0;
    let outer_cut = ur + 0.5;
    let outer_cut_sq = outer_cut * outer_cut;
    let inner_cut = (ur - 0.5).max(0.0);
    let inner_cut_sq = inner_cut * inner_cut;
    let has_inner_cut = ur > 0.5;

    for py in draw.y0..draw.y1 {
        let fy = py as f32 + 0.5;
        let dy = fy - cy;
        let ady = dy.abs();

        let (mid_x0, mid_x1) = if fy >= b.y + 0.5 && fy <= b.y + b.height - 0.5 {
            let in_straight_y =
                fy >= b.y + max_t + 0.5 && fy <= b.y + b.height - max_b - 0.5;
            let (lx, rx) = if in_straight_y {
                (core_x0_straight, core_x1_straight)
            } else {
                (core_x0_corner, core_x1_corner)
            };
            let lx = lx.max(draw.x0);
            let rx = rx.min(draw.x1);
            if lx < rx { (lx, rx) } else { (draw.x1, draw.x1) }
        } else {
            (draw.x1, draw.x1)
        };

        let row = target.row_chunks_mut(py, draw.x0, draw.x1);
        let mut written = 0u64;

        if uniform_r {
            let qy = ady - hh_ur;
            let oy = qy.max(0.0);
            let oy_sq = oy * oy;
            let straight_row = oy <= 0.0;

            let shade_span =
                |row: &mut [[u8; 4]], written: &mut u64, x_start: i32, x_end: i32| {
                    let start_off = (x_start - base_x) as usize;
                    let end_off = (x_end - base_x) as usize;
                    let mut fx = x_start as f32 + 0.5;
                    if straight_row {
                        for dst in &mut row[start_off..end_off] {
                            let qx = (fx - cx).abs() - hw_ur;
                            fx += 1.0;
                            let outer_d = if qx > 0.0 {
                                qx - ur
                            } else {
                                qx.max(qy).min(0.0) - ur
                            };
                            if outer_d >= 0.5 - 1e-4 {
                                continue;
                            }
                            if outer_d <= -0.5 {
                                if sa_full == 255 {
                                    *dst = bg_px;
                                } else {
                                    blend_premul_packed(dst, bg_packed, inv_full);
                                }
                                *written += 1;
                                continue;
                            }
                            let cov_u8 = ((0.5 - outer_d) * 255.0 + 0.5) as u32;
                            if cov_u8 == 255 {
                                if sa_full == 255 {
                                    *dst = bg_px;
                                } else {
                                    blend_premul_packed(dst, bg_packed, inv_full);
                                }
                                *written += 1;
                            } else if cov_u8 > 0 {
                                let scaled = div255_round_u64(bg_packed, cov_u8);
                                let sa = (scaled >> 48) as u32;
                                if sa > 0 {
                                    blend_premul_packed(dst, scaled, 255 - sa);
                                    *written += 1;
                                }
                            }
                        }
                    } else {
                        for dst in &mut row[start_off..end_off] {
                            let qx = (fx - cx).abs() - hw_ur;
                            fx += 1.0;
                            let outer_d = if qx > 0.0 {
                                let d_sq = qx * qx + oy_sq;
                                if d_sq >= outer_cut_sq {
                                    continue;
                                }
                                if has_inner_cut && d_sq <= inner_cut_sq {
                                    if sa_full == 255 {
                                        *dst = bg_px;
                                    } else {
                                        blend_premul_packed(dst, bg_packed, inv_full);
                                    }
                                    *written += 1;
                                    continue;
                                }
                                d_sq.sqrt() - ur
                            } else {
                                oy + qx.max(qy).min(0.0) - ur
                            };
                            if outer_d >= 0.5 - 1e-4 {
                                continue;
                            }
                            if outer_d <= -0.5 {
                                if sa_full == 255 {
                                    *dst = bg_px;
                                } else {
                                    blend_premul_packed(dst, bg_packed, inv_full);
                                }
                                *written += 1;
                                continue;
                            }
                            let cov_u8 = ((0.5 - outer_d) * 255.0 + 0.5) as u32;
                            if cov_u8 == 255 {
                                if sa_full == 255 {
                                    *dst = bg_px;
                                } else {
                                    blend_premul_packed(dst, bg_packed, inv_full);
                                }
                                *written += 1;
                            } else if cov_u8 > 0 {
                                let scaled = div255_round_u64(bg_packed, cov_u8);
                                let sa = (scaled >> 48) as u32;
                                if sa > 0 {
                                    blend_premul_packed(dst, scaled, 255 - sa);
                                    *written += 1;
                                }
                            }
                        }
                    }
                };

            if mid_x0 < mid_x1 {
                if draw.x0 < mid_x0 {
                    shade_span(row, &mut written, draw.x0, mid_x0);
                }
                let m0 = (mid_x0 - base_x) as usize;
                let m1 = (mid_x1 - base_x) as usize;
                if sa_full == 255 {
                    row[m0..m1].fill(bg_px);
                } else {
                    for dst in &mut row[m0..m1] {
                        blend_premul_packed(dst, bg_packed, inv_full);
                    }
                }
                written += (mid_x1 - mid_x0) as u64;
                if mid_x1 < draw.x1 {
                    shade_span(row, &mut written, mid_x1, draw.x1);
                }
            } else {
                shade_span(row, &mut written, draw.x0, draw.x1);
            }
        } else {
            let shade_span =
                |row: &mut [[u8; 4]], written: &mut u64, x_start: i32, x_end: i32| {
                    let start_off = (x_start - base_x) as usize;
                    let end_off = (x_end - base_x) as usize;
                    let mut fx = x_start as f32 + 0.5;
                    for dst in &mut row[start_off..end_off] {
                        let outer_d = r_box.sdf(fx, fy);
                        fx += 1.0;
                        let cov = (0.5 - outer_d).clamp(0.0, 1.0);
                        if cov > 1e-4 {
                            let cov_u8 = to_u8(cov) as u32;
                            let scaled = div255_round_u64(bg_packed, cov_u8);
                            let sa = (scaled >> 48) as u32;
                            if sa == 255 {
                                *dst = unpack_rgba_u64(scaled);
                                *written += 1;
                            } else if sa > 0 {
                                blend_premul_packed(dst, scaled, 255 - sa);
                                *written += 1;
                            }
                        }
                    }
                };
            if mid_x0 < mid_x1 {
                if draw.x0 < mid_x0 {
                    shade_span(row, &mut written, draw.x0, mid_x0);
                }
                let m0 = (mid_x0 - base_x) as usize;
                let m1 = (mid_x1 - base_x) as usize;
                if sa_full == 255 {
                    row[m0..m1].fill(bg_px);
                } else {
                    for dst in &mut row[m0..m1] {
                        blend_premul_packed(dst, bg_packed, inv_full);
                    }
                }
                written += (mid_x1 - mid_x0) as u64;
                if mid_x1 < draw.x1 {
                    shade_span(row, &mut written, mid_x1, draw.x1);
                }
            } else {
                shade_span(row, &mut written, draw.x0, draw.x1);
            }
        }
        target.pixels_written += written;
    }
}

#[inline(never)]
fn draw_quad_general(
    target: &mut Surface<'_>,
    q: &Quad,
    b: Rect,
    radii: [f32; 4],
    bw: Edges,
    has_border: bool,
    draw: IRect,
) {
    let s = target.scale;
    let bg = PreparedBackground::new(q.background_fill, b);
    let outer_box = RoundedBox::new(b, radii);
    let border_premul = premul_bgra8(q.border_color);
    let is_dashed = q.border_style == BorderStyle::Dashed;

    let inner_b = Rect::new(
        b.x + bw.left,
        b.y + bw.top,
        (b.width - bw.left - bw.right).max(0.0),
        (b.height - bw.top - bw.bottom).max(0.0),
    );
    let has_inner = inner_b.width > 0.0 && inner_b.height > 0.0;
    let inner_radii = clamp_radii(
        Corners {
            top_left: (radii[0] - bw.top.max(bw.left)).max(0.0),
            top_right: (radii[1] - bw.top.max(bw.right)).max(0.0),
            bottom_right: (radii[2] - bw.bottom.max(bw.right)).max(0.0),
            bottom_left: (radii[3] - bw.bottom.max(bw.left)).max(0.0),
        },
        inner_b.width,
        inner_b.height,
    );
    let inner_box = RoundedBox::new(inner_b, inner_radii);

    // Precompute safe interior span margins where outer_cov == 1.0 and border_cov == 0.0.
    let (core_b, core_r) = if has_border {
        (inner_b, inner_radii)
    } else {
        (b, radii)
    };
    let core_max_l = core_r[0].max(core_r[3]);
    let core_max_r = core_r[1].max(core_r[2]);
    let core_max_t = core_r[0].max(core_r[1]);
    let core_max_b = core_r[2].max(core_r[3]);
    let core_x0_straight = (core_b.x + 0.5).ceil() as i32;
    let core_x1_straight = (core_b.x + core_b.width - 0.5).floor() as i32;
    let core_x0_corner = (core_b.x + core_max_l + 0.5).ceil() as i32;
    let core_x1_corner = (core_b.x + core_b.width - core_max_r - 0.5).floor() as i32;

    // For top/bottom straight border strips (solid borders only), outer_d and inner_d depend only on fy.
    let outer_max_l = radii[0].max(radii[3]);
    let outer_max_r = radii[1].max(radii[2]);
    let flat_border_x0 = (b.x + outer_max_l.max(bw.left + core_max_l) + 0.5)
        .ceil()
        .max(draw.x0 as f32) as i32;
    let flat_border_x1 = (b.x + b.width - outer_max_r.max(bw.right + core_max_r) - 0.5)
        .floor()
        .min(draw.x1 as f32) as i32;

    let dash = 6.0 * s;

    #[inline(always)]
    fn shade_edge_pixel(
        target: &mut Surface<'_>,
        px: i32,
        py: i32,
        fx: f32,
        fy: f32,
        b: Rect,
        outer_box: &RoundedBox,
        inner_box: &RoundedBox,
        has_border: bool,
        has_inner: bool,
        is_dashed: bool,
        dash: f32,
        bg: &PreparedBackground,
        border_premul: [u8; 4],
    ) {
        let outer_d = outer_box.sdf(fx, fy);
        let outer_cov = (0.5 - outer_d).clamp(0.0, 1.0);
        if outer_cov <= 1e-4 {
            return;
        }
        let bg_px = bg.sample_premul(fx, fy);
        if has_border {
            let inner_d = if has_inner {
                inner_box.sdf(fx, fy)
            } else {
                1.0
            };
            let mut border_cov = (inner_d + 0.5).clamp(0.0, 1.0);
            if is_dashed && border_cov > 0.0 {
                let perim = (fx - b.x) + (fy - b.y);
                if perim.rem_euclid(dash * 2.0) >= dash {
                    border_cov = 0.0;
                }
            }
            let fill_cov = outer_cov * (1.0 - border_cov);
            if fill_cov > 1e-4 && bg_px[3] > 0 {
                let cov_u8 = to_u8(fill_cov) as u32;
                target.blend_premul_unchecked(px, py, premul_bgra8_scaled(bg_px, cov_u8));
            }
            let b_cov = outer_cov * border_cov;
            if b_cov > 1e-4 && border_premul[3] > 0 {
                let cov_u8 = to_u8(b_cov) as u32;
                target.blend_premul_unchecked(px, py, premul_bgra8_scaled(border_premul, cov_u8));
            }
        } else if bg_px[3] > 0 {
            let cov_u8 = to_u8(outer_cov) as u32;
            target.blend_premul_unchecked(px, py, premul_bgra8_scaled(bg_px, cov_u8));
        }
    }

    for py in draw.y0..draw.y1 {
        let fy = py as f32 + 0.5;

        // Check if this row has a guaranteed pure-fill interior span (outer_cov == 1, border_cov == 0).
        let (mid_x0, mid_x1) = if (!has_border || has_inner)
            && fy >= core_b.y + 0.5
            && fy <= core_b.y + core_b.height - 0.5
        {
            let in_straight_y =
                fy >= core_b.y + core_max_t + 0.5 && fy <= core_b.y + core_b.height - core_max_b - 0.5;
            let (lx, rx) = if in_straight_y {
                (core_x0_straight, core_x1_straight)
            } else {
                (core_x0_corner, core_x1_corner)
            };
            let lx = lx.max(draw.x0);
            let rx = rx.min(draw.x1);
            if lx < rx { (lx, rx) } else { (draw.x1, draw.x1) }
        } else {
            (draw.x1, draw.x1)
        };

        if mid_x0 < mid_x1 {
            for px in draw.x0..mid_x0 {
                shade_edge_pixel(
                    target,
                    px,
                    py,
                    px as f32 + 0.5,
                    fy,
                    b,
                    &outer_box,
                    &inner_box,
                    has_border,
                    has_inner,
                    is_dashed,
                    dash,
                    &bg,
                    border_premul,
                );
            }
            bg.fill_span(target, py, mid_x0, mid_x1);
            for px in mid_x1..draw.x1 {
                shade_edge_pixel(
                    target,
                    px,
                    py,
                    px as f32 + 0.5,
                    fy,
                    b,
                    &outer_box,
                    &inner_box,
                    has_border,
                    has_inner,
                    is_dashed,
                    dash,
                    &bg,
                    border_premul,
                );
            }
        } else if has_border
            && !is_dashed
            && flat_border_x0 < flat_border_x1
            && matches!(bg, PreparedBackground::Solid { .. })
        {
            // Horizontal top/bottom solid border strip: SDF is constant across [flat_border_x0..flat_border_x1).
            for px in draw.x0..flat_border_x0 {
                shade_edge_pixel(
                    target,
                    px,
                    py,
                    px as f32 + 0.5,
                    fy,
                    b,
                    &outer_box,
                    &inner_box,
                    has_border,
                    has_inner,
                    false,
                    dash,
                    &bg,
                    border_premul,
                );
            }
            let sample_x = flat_border_x0 as f32 + 0.5;
            let outer_cov = (0.5 - outer_box.sdf(sample_x, fy)).clamp(0.0, 1.0);
            if outer_cov > 1e-4 {
                let inner_d = if has_inner {
                    inner_box.sdf(sample_x, fy)
                } else {
                    1.0
                };
                let border_cov = (inner_d + 0.5).clamp(0.0, 1.0);
                let fill_cov = outer_cov * (1.0 - border_cov);
                let bg_px = bg.sample_premul(sample_x, fy);
                if fill_cov > 1e-4 && bg_px[3] > 0 {
                    let cov_u8 = to_u8(fill_cov) as u32;
                    target.blend_row_premul(
                        py,
                        flat_border_x0,
                        flat_border_x1,
                        premul_bgra8_scaled(bg_px, cov_u8),
                    );
                }
                let b_cov = outer_cov * border_cov;
                if b_cov > 1e-4 && border_premul[3] > 0 {
                    let cov_u8 = to_u8(b_cov) as u32;
                    target.blend_row_premul(
                        py,
                        flat_border_x0,
                        flat_border_x1,
                        premul_bgra8_scaled(border_premul, cov_u8),
                    );
                }
            }
            for px in flat_border_x1..draw.x1 {
                shade_edge_pixel(
                    target,
                    px,
                    py,
                    px as f32 + 0.5,
                    fy,
                    b,
                    &outer_box,
                    &inner_box,
                    has_border,
                    has_inner,
                    false,
                    dash,
                    &bg,
                    border_premul,
                );
            }
        } else {
            for px in draw.x0..draw.x1 {
                shade_edge_pixel(
                    target,
                    px,
                    py,
                    px as f32 + 0.5,
                    fy,
                    b,
                    &outer_box,
                    &inner_box,
                    has_border,
                    has_inner,
                    is_dashed,
                    dash,
                    &bg,
                    border_premul,
                );
            }
        }
    }
}

/// Fast rational approximation to `erf(x)` for analytical rounded-rect shadows.
#[inline(always)]
fn erf_approx(x: f32) -> f32 {
    if x >= 3.0 {
        return 1.0;
    }
    if x <= -3.0 {
        return -1.0;
    }
    let s = x.signum();
    let ax = x.abs();
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let y = 1.0
        - (((((1.0614054 * t - 1.453152) * t) + 1.4214137) * t - 0.28449674) * t + 0.2548296)
            * t
            * (-ax * ax).exp();
    s * y
}

fn draw_shadow(target: &mut Surface<'_>, sh: &Shadow) {
    if sh.color[3] <= 1e-4 {
        return;
    }
    let s = target.scale;
    let clip = clip_rect_px(sh.content_mask.bounds, target);
    let draw = bounds_rect_px(sh.bounds, s).intersect(clip);
    if draw.is_empty() {
        return;
    }
    let sb = Rect::new(
        sh.shape_bounds.x * s,
        sh.shape_bounds.y * s,
        sh.shape_bounds.width * s,
        sh.shape_bounds.height * s,
    );
    let sr = clamp_radii(
        Corners {
            top_left: sh.shape_corner_radii.top_left * s,
            top_right: sh.shape_corner_radii.top_right * s,
            bottom_right: sh.shape_corner_radii.bottom_right * s,
            bottom_left: sh.shape_corner_radii.bottom_left * s,
        },
        sb.width,
        sb.height,
    );
    let sb_box = RoundedBox::new(sb, sr);
    let sigma = (sh.blur_radius * s * 0.5).max(0.5);
    let inv = 1.0 / (sigma * std::f32::consts::SQRT_2);
    let base_premul = premul_bgra8(sh.color);
    if base_premul[3] == 0 {
        return;
    }
    let erf_lut = erf_falloff_lut();

    if !sh.inset {
        let max_sr = sr[0].max(sr[1]).max(sr[2]).max(sr[3]);
        let cutoff_d = ERF_LUT_MAX / inv;
        let is_black = base_premul[0] == 0 && base_premul[1] == 0 && base_premul[2] == 0;
        let base_a = base_premul[3] as u32;

        // Precompute shadow BGRA8 table for the 256 possible LUT coverages (1 KB on stack)
        // so inner loops never call `premul_bgra8_scaled` per pixel.
        let mut cov_colors = [[0u8; 4]; 256];
        for (c, slot) in cov_colors.iter_mut().enumerate() {
            *slot = premul_bgra8_scaled(base_premul, c as u32);
        }

        // Precompute the 1D horizontal straight-band alpha profile once per shadow (stack buffer
        // avoids heap allocation for shadows <= 512 px wide).
        let straight_y0 = ((sb_box.cy - (sb_box.hh - max_sr) - 0.5).ceil() as i32).max(draw.y0);
        let straight_y1 = ((sb_box.cy + (sb_box.hh - max_sr) - 0.5).floor() as i32).min(draw.y1);
        let row_w = (draw.x1 - draw.x0) as usize;
        let mut stack_dx = [0.0f32; 512];
        let mut heap_dx: Vec<f32> = Vec::new();
        let straight_d_x: &[f32] = if straight_y0 < straight_y1 {
            if row_w <= stack_dx.len() {
                for (i, slot) in stack_dx[..row_w].iter_mut().enumerate() {
                    *slot = ((draw.x0 + i as i32) as f32 + 0.5 - sb_box.cx).abs() - sb_box.hw;
                }
                &stack_dx[..row_w]
            } else {
                heap_dx.reserve(row_w);
                for px in draw.x0..draw.x1 {
                    heap_dx.push((px as f32 + 0.5 - sb_box.cx).abs() - sb_box.hw);
                }
                &heap_dx
            }
        } else {
            &[]
        };

        // Fast-blend a single shadow pixel into `dst`.
        #[inline(always)]
        fn blend_shadow_px(dst: &mut [u8; 4], c: [u8; 4], is_black: bool) {
            let sa = c[3] as u32;
            if sa == 0 {
                return;
            }
            if is_black {
                let inv_a = 255 - sa;
                dst[0] = div255_round(dst[0] as u32 * inv_a) as u8;
                dst[1] = div255_round(dst[1] as u32 * inv_a) as u8;
                dst[2] = div255_round(dst[2] as u32 * inv_a) as u8;
                dst[3] = (sa + div255_round(dst[3] as u32 * inv_a)).min(255) as u8;
            } else {
                blend_premul_pixel_u8(dst, c);
            }
        }

        for py in draw.y0..draw.y1 {
            let fy = py as f32 + 0.5;
            let dy = fy - sb_box.cy;
            let ady = dy.abs();
            // Entire row is outside blur cutoff.
            if ady - sb_box.hh >= cutoff_d {
                continue;
            }
            // Horizontal flat span where SDF == ady - sb_box.hh identically (independent of x).
            let flat_half = (sb_box.hw - max_sr).min(sb_box.hw + (ady - sb_box.hh));
            let (mid_x0, mid_x1) = if flat_half > 0.5 {
                let lx = ((sb_box.cx - flat_half - 0.5).ceil() as i32).max(draw.x0);
                let rx = ((sb_box.cx + flat_half - 0.5).floor() as i32).min(draw.x1);
                if lx < rx { (lx, rx) } else { (draw.x1, draw.x1) }
            } else {
                (draw.x1, draw.x1)
            };

            let in_straight_y = py >= straight_y0 && py < straight_y1;
            let (r_left, r_right) = if dy < 0.0 {
                (sr[0], sr[1])
            } else {
                (sr[3], sr[2])
            };
            let qy_in = ady - sb_box.hh;
            let qy_l = ady - sb_box.hh + r_left;
            let qy_r = ady - sb_box.hh + r_right;
            let oy_l = qy_l.max(0.0);
            let oy_r = qy_r.max(0.0);
            let oy_l_sq = oy_l * oy_l;
            let oy_r_sq = oy_r * oy_r;
            let cut_l_sq = (cutoff_d + r_left) * (cutoff_d + r_left);
            let cut_r_sq = (cutoff_d + r_right) * (cutoff_d + r_right);

            #[cfg(target_arch = "x86_64")]
            let avx2 = target.avx2;
            let row_slice = target.row_chunks_mut(py, draw.x0, draw.x1);
            let base_x = draw.x0;
            let mut written = 0u64;

            let shade_range =
                |row_slice: &mut [[u8; 4]], written: &mut u64, x_start: i32, x_end: i32| {
                    if x_start >= x_end {
                        return;
                    }
                    if in_straight_y {
                        let start_off = (x_start - base_x) as usize;
                        let end_off = (x_end - base_x) as usize;
                        for (dst, &dx_val) in row_slice[start_off..end_off]
                            .iter_mut()
                            .zip(&straight_d_x[start_off..end_off])
                        {
                            let d = dx_val.max(qy_in);
                            if d >= cutoff_d {
                                continue;
                            }
                            let cov = erf_falloff_u8(erf_lut, d * inv);
                            if cov > 0 {
                                let c = cov_colors[cov as usize];
                                if c[3] > 0 {
                                    blend_shadow_px(dst, c, is_black);
                                    *written += 1;
                                }
                            }
                        }
                    } else {
                        for px in x_start..x_end {
                            let dx = px as f32 + 0.5 - sb_box.cx;
                            let (r, qy, oy, oy_sq, cut_sq) = if dx < 0.0 {
                                (r_left, qy_l, oy_l, oy_l_sq, cut_l_sq)
                            } else {
                                (r_right, qy_r, oy_r, oy_r_sq, cut_r_sq)
                            };
                            let qx = dx.abs() - sb_box.hw + r;
                            let ox = qx.max(0.0);
                            let d = if ox > 0.0 && oy > 0.0 {
                                let dist_sq = ox * ox + oy_sq;
                                if dist_sq >= cut_sq {
                                    continue;
                                }
                                dist_sq.sqrt() - r
                            } else {
                                let d0 = ox + oy + qx.max(qy).min(0.0) - r;
                                if d0 >= cutoff_d {
                                    continue;
                                }
                                d0
                            };
                            let cov = erf_falloff_u8(erf_lut, d * inv);
                            if cov > 0 {
                                let c = cov_colors[cov as usize];
                                if c[3] > 0 {
                                    blend_shadow_px(
                                        &mut row_slice[(px - base_x) as usize],
                                        c,
                                        is_black,
                                    );
                                    *written += 1;
                                }
                            }
                        }
                    }
                };

            if mid_x0 < mid_x1 {
                shade_range(row_slice, &mut written, draw.x0, mid_x0);
                let cov = erf_falloff_u8(erf_lut, qy_in * inv);
                if cov > 0 {
                    let span_color = cov_colors[cov as usize];
                    let sa = span_color[3] as u32;
                    if sa > 0 {
                        let mid_slice =
                            &mut row_slice[(mid_x0 - base_x) as usize..(mid_x1 - base_x) as usize];
                        if sa == 255 {
                            mid_slice.fill(span_color);
                        } else {
                            #[cfg(target_arch = "x86_64")]
                            let used_avx2 = if mid_slice.len() >= 4 && avx2 {
                                // SAFETY: `avx2` verified AVX2 support at runtime.
                                unsafe { blend_row_premul_avx2(mid_slice, span_color) };
                                true
                            } else {
                                false
                            };
                            #[cfg(not(target_arch = "x86_64"))]
                            let used_avx2 = false;
                            if !used_avx2 {
                                if is_black {
                                    let inv_a = 255 - sa;
                                    for dst in mid_slice {
                                        dst[0] = div255_round(dst[0] as u32 * inv_a) as u8;
                                        dst[1] = div255_round(dst[1] as u32 * inv_a) as u8;
                                        dst[2] = div255_round(dst[2] as u32 * inv_a) as u8;
                                        dst[3] = (sa + div255_round(dst[3] as u32 * inv_a)).min(255)
                                            as u8;
                                    }
                                } else {
                                    let inv_a = 255 - sa;
                                    let sb_u = span_color[0] as u32;
                                    let sg_u = span_color[1] as u32;
                                    let sr_u = span_color[2] as u32;
                                    for dst in mid_slice {
                                        dst[0] =
                                            (sb_u + div255_round(dst[0] as u32 * inv_a)).min(255)
                                                as u8;
                                        dst[1] =
                                            (sg_u + div255_round(dst[1] as u32 * inv_a)).min(255)
                                                as u8;
                                        dst[2] =
                                            (sr_u + div255_round(dst[2] as u32 * inv_a)).min(255)
                                                as u8;
                                        dst[3] = (sa + div255_round(dst[3] as u32 * inv_a)).min(255)
                                            as u8;
                                    }
                                }
                            }
                        }
                        written += (mid_x1 - mid_x0) as u64;
                    }
                }
                shade_range(row_slice, &mut written, mid_x1, draw.x1);
            } else {
                shade_range(row_slice, &mut written, draw.x0, draw.x1);
            }
            let _ = base_a;
            target.pixels_written += written;
        }
        return;
    }

    let eb = Rect::new(
        sh.bounds.x * s,
        sh.bounds.y * s,
        sh.bounds.width * s,
        sh.bounds.height * s,
    );
    let er = clamp_radii(
        Corners {
            top_left: sh.corner_radii.top_left * s,
            top_right: sh.corner_radii.top_right * s,
            bottom_right: sh.corner_radii.bottom_right * s,
            bottom_left: sh.corner_radii.bottom_left * s,
        },
        eb.width,
        eb.height,
    );
    let eb_box = RoundedBox::new(eb, er);
    let mut cov_colors = [[0u8; 4]; 256];
    for (c, slot) in cov_colors.iter_mut().enumerate() {
        *slot = premul_bgra8_scaled(base_premul, c as u32);
    }

    for py in draw.y0..draw.y1 {
        let fy = py as f32 + 0.5;
        let row = target.row_chunks_mut(py, draw.x0, draw.x1);
        let mut written = 0u64;
        for (i, dst) in row.iter_mut().enumerate() {
            let fx = (draw.x0 + i as i32) as f32 + 0.5;
            let elem_d = eb_box.sdf(fx, fy);
            let inside = (0.5 - elem_d).clamp(0.0, 1.0);
            if inside <= 1e-4 {
                continue;
            }
            let fall = erf_falloff_u8(erf_lut, -sb_box.sdf(fx, fy) * inv);
            if fall == 0 {
                continue;
            }
            let cov_u8 = div255_round(to_u8(inside) as u32 * fall);
            let px_color = cov_colors[cov_u8 as usize];
            if px_color[3] > 0 {
                blend_premul_pixel_u8(dst, px_color);
                written += 1;
            }
        }
        target.pixels_written += written;
    }
}

fn draw_underline(target: &mut Surface<'_>, u: &Underline) {
    if u.color[3] <= 1e-4 {
        return;
    }
    let s = target.scale;
    let clip = clip_rect_px(u.content_mask.bounds, target);
    let draw = bounds_rect_px(u.bounds, s).intersect(clip);
    if draw.is_empty() {
        return;
    }
    let thick = (u.thickness * s).max(1.0);
    let base_y = (u.bounds.y + u.bounds.height * 0.5) * s;
    let base_premul = premul_bgra8(u.color);

    if !u.wavy {
        for py in draw.y0..draw.y1 {
            let fy = py as f32 + 0.5;
            let cov = (thick * 0.5 + 0.5 - (fy - base_y).abs()).clamp(0.0, 1.0);
            if cov > 1e-4 {
                let px_color = premul_bgra8_scaled(base_premul, to_u8(cov) as u32);
                target.blend_row_premul(py, draw.x0, draw.x1, px_color);
            }
        }
        return;
    }

    let amp = (thick * 0.8).max(1.0);
    let freq = std::f32::consts::TAU / (thick * 4.0).max(4.0);
    let half_t = thick * 0.5 + 0.5;
    let w = (draw.x1 - draw.x0) as usize;
    let mut stack_wave = [0.0f32; 512];
    let mut heap_wave: Vec<f32> = Vec::new();
    let wave_ys: &[f32] = if w <= stack_wave.len() {
        for (i, slot) in stack_wave[..w].iter_mut().enumerate() {
            let fx = (draw.x0 + i as i32) as f32 + 0.5;
            *slot = base_y + (fx * freq).sin() * amp;
        }
        &stack_wave[..w]
    } else {
        heap_wave.reserve(w);
        for px in draw.x0..draw.x1 {
            let fx = px as f32 + 0.5;
            heap_wave.push(base_y + (fx * freq).sin() * amp);
        }
        &heap_wave
    };
    for py in draw.y0..draw.y1 {
        let fy = py as f32 + 0.5;
        let row = target.row_chunks_mut(py, draw.x0, draw.x1);
        let mut written = 0u64;
        for (dst, &wave_y) in row.iter_mut().zip(wave_ys) {
            let cov = (half_t - (fy - wave_y).abs()).clamp(0.0, 1.0);
            if cov > 1e-4 {
                let px_color = premul_bgra8_scaled(base_premul, to_u8(cov) as u32);
                if px_color[3] > 0 {
                    blend_premul_pixel_u8(dst, px_color);
                    written += 1;
                }
            }
        }
        target.pixels_written += written;
    }
}

#[inline(always)]
fn phase_glyph_soft_coords(
    sp: &MonochromeSprite,
    is_identity: bool,
    glyph_index: i32,
    apply_glyph_bearing: bool,
    device_scale: f32,
) -> (f32, i32) {
    let s = device_scale.max(0.25);
    if !apply_glyph_bearing
        || !is_identity
        || (sp.glyph_scale - s).abs() > 1e-3
            && !((sp.glyph_scale - 1.0).abs() < 1e-3 && (s - 1.0).abs() < 1e-3)
    {
        return (sp.bounds.x, glyph_index);
    }
    let x = sp.bounds.x * s;
    let mut base = x.floor();
    let mut phase = ((x - base) * 4.0).round() as i32;
    if phase >= 4 {
        base += 1.0;
        phase = 0;
    }
    (base / s, (glyph_index & 0x00ff_ffff) | (phase << 27))
}

#[inline]
fn blend_glyph_texel(
    target: &mut Surface<'_>,
    px: i32,
    py: i32,
    bitmap: &GlyphBitmap,
    gx: u32,
    gy: u32,
    color: [f32; 4],
) {
    if gx >= bitmap.width || gy >= bitmap.height {
        return;
    }
    match bitmap.format {
        GlyphFormat::A8 => {
            let cov = bitmap.pixels[(gy * bitmap.width + gx) as usize] as f32 / 255.0;
            if cov > 0.0 {
                target.blend_straight(px, py, [color[0], color[1], color[2], color[3] * cov]);
            }
        }
        GlyphFormat::Rgba8 => {
            let o = ((gy * bitmap.width + gx) * 4) as usize;
            let r = bitmap.pixels[o] as f32 / 255.0;
            let g = bitmap.pixels[o + 1] as f32 / 255.0;
            let b = bitmap.pixels[o + 2] as f32 / 255.0;
            let a = (bitmap.pixels[o + 3] as f32 / 255.0) * color[3];
            if a > 0.0 {
                target.blend_straight(px, py, [r, g, b, a]);
            }
        }
    }
}

fn blit_glyph_exact(
    target: &mut Surface<'_>,
    bitmap: &GlyphBitmap,
    x0: i32,
    y0: i32,
    color: [f32; 4],
    clip: IRect,
) {
    let bx0 = x0.max(clip.x0);
    let by0 = y0.max(clip.y0);
    let bx1 = (x0 + bitmap.width as i32).min(clip.x1);
    let by1 = (y0 + bitmap.height as i32).min(clip.y1);
    if bx0 >= bx1 || by0 >= by1 {
        return;
    }

    match bitmap.format {
        GlyphFormat::A8 => {
            let sr = to_u8(color[0]) as u32;
            let sg = to_u8(color[1]) as u32;
            let sb = to_u8(color[2]) as u32;
            let sa_base = to_u8(color[3]) as u32;
            if sa_base == 0 {
                return;
            }
            let bw = bitmap.width as usize;
            let gx0 = (bx0 - x0) as usize;
            let span = (bx1 - bx0) as usize;
            let opaque_px = [sb as u8, sg as u8, sr as u8, 255];
            let mut written = 0u64;
            if sa_base == 255 {
                #[cfg(target_arch = "x86_64")]
                if span >= 4 && target.avx2 {
                    // SAFETY: `target.avx2` verified AVX2 support at runtime.
                    unsafe {
                        blit_glyph_exact_a8_opaque_avx2(
                            target, bitmap, x0, y0, bx0, by0, bx1, by1, sb, sg, sr,
                        )
                    };
                    return;
                }
                for py in by0..by1 {
                    let gy = (py - y0) as usize;
                    let src_row = &bitmap.pixels[gy * bw + gx0..gy * bw + gx0 + span];
                    let dst_row = target.row_chunks_mut(py, bx0, bx1);
                    for (dst, &cov) in dst_row.iter_mut().zip(src_row) {
                        if cov == 0 {
                            continue;
                        }
                        if cov == 255 {
                            *dst = opaque_px;
                        } else {
                            let cov_u = cov as u32;
                            let inv = 255 - cov_u;
                            let pb = div255_round(sb * cov_u);
                            let pg = div255_round(sg * cov_u);
                            let pr = div255_round(sr * cov_u);
                            dst[0] = (pb + div255_round(dst[0] as u32 * inv)).min(255) as u8;
                            dst[1] = (pg + div255_round(dst[1] as u32 * inv)).min(255) as u8;
                            dst[2] = (pr + div255_round(dst[2] as u32 * inv)).min(255) as u8;
                            dst[3] = (cov_u + div255_round(dst[3] as u32 * inv)).min(255) as u8;
                        }
                        written += 1;
                    }
                }
            } else {
                for py in by0..by1 {
                    let gy = (py - y0) as usize;
                    let src_row = &bitmap.pixels[gy * bw + gx0..gy * bw + gx0 + span];
                    let dst_row = target.row_chunks_mut(py, bx0, bx1);
                    for (dst, &cov) in dst_row.iter_mut().zip(src_row) {
                        if cov == 0 {
                            continue;
                        }
                        let a = div255_round(sa_base * cov as u32);
                        if a > 0 {
                            blend_straight_u8(dst, sb, sg, sr, a);
                            written += 1;
                        }
                    }
                }
            }
            target.pixels_written += written;
        }
        GlyphFormat::Rgba8 => {
            let sa_base = to_u8(color[3]) as u32;
            if sa_base == 0 {
                return;
            }
            let bw = bitmap.width as usize;
            let gx0 = (bx0 - x0) as usize;
            let span = (bx1 - bx0) as usize;
            let mut written = 0u64;
            for py in by0..by1 {
                let gy = (py - y0) as usize;
                let src_start = (gy * bw + gx0) * 4;
                let src_row = bitmap.pixels[src_start..src_start + span * 4]
                    .as_chunks::<4>()
                    .0;
                let dst_row = target.row_chunks_mut(py, bx0, bx1);
                for (dst, src) in dst_row.iter_mut().zip(src_row) {
                    let a = div255_round(src[3] as u32 * sa_base);
                    if a > 0 {
                        blend_straight_u8(dst, src[2] as u32, src[1] as u32, src[0] as u32, a);
                        written += 1;
                    }
                }
            }
            target.pixels_written += written;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blit_glyph_scaled(
    target: &mut Surface<'_>,
    bitmap: &GlyphBitmap,
    dst_x0: f32,
    dst_y0: f32,
    dst_w: f32,
    dst_h: f32,
    color: [f32; 4],
    clip: IRect,
) {
    let bx0 = (dst_x0.floor() as i32).max(clip.x0);
    let by0 = (dst_y0.floor() as i32).max(clip.y0);
    let bx1 = ((dst_x0 + dst_w).ceil() as i32).min(clip.x1);
    let by1 = ((dst_y0 + dst_h).ceil() as i32).min(clip.y1);
    for py in by0..by1 {
        let v = ((py as f32 + 0.5 - dst_y0) / dst_h).clamp(0.0, 0.9999);
        let gy = (v * bitmap.height as f32) as u32;
        for px in bx0..bx1 {
            let u = ((px as f32 + 0.5 - dst_x0) / dst_w).clamp(0.0, 0.9999);
            let gx = (u * bitmap.width as f32) as u32;
            blend_glyph_texel(target, px, py, bitmap, gx, gy, color);
        }
    }
}

fn draw_rgba_image(
    target: &mut Surface<'_>,
    sp: &PolychromeSprite,
    img: &RegisteredImage,
    clip: IRect,
) {
    let s = target.scale;
    let b = Rect::new(
        sp.bounds.x * s,
        sp.bounds.y * s,
        sp.bounds.width * s,
        sp.bounds.height * s,
    );
    let draw = IRect {
        x0: b.x.floor() as i32,
        y0: b.y.floor() as i32,
        x1: (b.x + b.width).ceil() as i32,
        y1: (b.y + b.height).ceil() as i32,
    }
    .intersect(clip);
    if draw.is_empty() || b.width <= 0.0 || b.height <= 0.0 {
        return;
    }

    let radii = clamp_radii(
        Corners {
            top_left: sp.corner_radii.top_left * s,
            top_right: sp.corner_radii.top_right * s,
            bottom_right: sp.corner_radii.bottom_right * s,
            bottom_left: sp.corner_radii.bottom_left * s,
        },
        b.width,
        b.height,
    );
    let img_box = RoundedBox::new(b, radii);
    let uv = sp.uv_bounds.unwrap_or(gedk_platform::scene::AtlasTile {
        u0: 0.0,
        v0: 0.0,
        u1: 1.0,
        v1: 1.0,
    });
    let max_sx = (img.width - 1) as f32;
    let max_sy = (img.height - 1) as f32;
    let inv_w = 1.0 / b.width;
    let inv_h = 1.0 / b.height;
    let du = uv.u1 - uv.u0;
    let dv = uv.v1 - uv.v0;
    let opacity = sp.opacity.clamp(0.0, 1.0);

    let has_radii = radii != [0.0; 4];
    for py in draw.y0..draw.y1 {
        let fy = py as f32 + 0.5;
        let tv = ((fy - b.y) * inv_h).clamp(0.0, 1.0);
        let sy = ((uv.v0 + dv * tv).clamp(0.0, 1.0)) * max_sy;
        let row = target.row_chunks_mut(py, draw.x0, draw.x1);
        let mut written = 0u64;
        let inside_y = !has_radii && fy >= b.y + 0.5 && fy <= b.y + b.height - 0.5;
        for (i, dst) in row.iter_mut().enumerate() {
            let fx = (draw.x0 + i as i32) as f32 + 0.5;
            let cov = if inside_y && fx >= b.x + 0.5 && fx <= b.x + b.width - 0.5 {
                1.0
            } else {
                let c = (0.5 - img_box.sdf(fx, fy)).clamp(0.0, 1.0);
                if c <= 1e-4 {
                    continue;
                }
                c
            };
            let tu = ((fx - b.x) * inv_w).clamp(0.0, 1.0);
            let sx = ((uv.u0 + du * tu).clamp(0.0, 1.0)) * max_sx;
            let [mut r, mut g, mut bl, a] = sample_rgba_bilinear(img, sx, sy);
            if sp.grayscale {
                let lum = 0.2126 * r + 0.7152 * g + 0.0722 * bl;
                r = lum;
                g = lum;
                bl = lum;
            }
            let out_a = (a * opacity * cov).clamp(0.0, 1.0);
            if out_a > 1e-4 {
                let px_bgra = premul_bgra8([r, g, bl, out_a]);
                if px_bgra[3] > 0 {
                    blend_premul_pixel_u8(dst, px_bgra);
                    written += 1;
                }
            }
        }
        target.pixels_written += written;
    }
}

#[inline]
fn sample_rgba_bilinear(img: &RegisteredImage, sx: f32, sy: f32) -> [f32; 4] {
    let x0 = sx.floor() as u32;
    let y0 = sy.floor() as u32;
    let x1 = (x0 + 1).min(img.width - 1);
    let y1 = (y0 + 1).min(img.height - 1);
    let fx = sx - x0 as f32;
    let fy = sy - y0 as f32;
    const INV255: f32 = 1.0 / 255.0;

    let read = |x: u32, y: u32| -> [f32; 4] {
        let o = ((y * img.width + x) * 4) as usize;
        [
            img.rgba[o] as f32 * INV255,
            img.rgba[o + 1] as f32 * INV255,
            img.rgba[o + 2] as f32 * INV255,
            img.rgba[o + 3] as f32 * INV255,
        ]
    };
    let c00 = read(x0, y0);
    let c10 = read(x1, y0);
    let c01 = read(x0, y1);
    let c11 = read(x1, y1);
    let top = lerp_rgba(c00, c10, fx);
    let bot = lerp_rgba(c01, c11, fx);
    lerp_rgba(top, bot, fy)
}

#[inline(always)]
fn edge_fn(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    (bx - ax) * (py - ay) - (by - ay) * (px - ax)
}

fn draw_path_mesh(target: &mut Surface<'_>, mesh: &PathMesh, vertices: &[PathVertex]) {
    if mesh.color[3] <= 1e-4 {
        return;
    }
    let Some(tris) = vertices.get(mesh.vertex_start..mesh.vertex_end) else {
        return;
    };
    let s = target.scale;
    let clip = clip_rect_px(mesh.content_mask.bounds, target);
    if clip.is_empty() {
        return;
    }
    let base_premul = premul_bgra8(mesh.color);
    for tri in tris.as_chunks::<3>().0 {
        let (a, b, c) = (tri[0], tri[1], tri[2]);
        let ax = a.x * s;
        let ay = a.y * s;
        let bx = b.x * s;
        let by = b.y * s;
        let cx = c.x * s;
        let cy = c.y * s;
        let area = edge_fn(ax, ay, bx, by, cx, cy);
        if area.abs() < 1e-6 {
            continue;
        }
        let inv_area = 1.0 / area;
        let draw = IRect {
            x0: ax.min(bx).min(cx).floor() as i32,
            y0: ay.min(by).min(cy).floor() as i32,
            x1: ax.max(bx).max(cx).ceil() as i32,
            y1: ay.max(by).max(cy).ceil() as i32,
        }
        .intersect(clip);
        let no_aa = a.aa_half_width == 0.0 && b.aa_half_width == 0.0 && c.aa_half_width == 0.0;
        let dw0_dx = -(cy - by) * inv_area;
        let dw1_dx = -(ay - cy) * inv_area;
        for py in draw.y0..draw.y1 {
            let fy = py as f32 + 0.5;
            let fx0 = draw.x0 as f32 + 0.5;
            let mut w0 = edge_fn(bx, by, cx, cy, fx0, fy) * inv_area;
            let mut w1 = edge_fn(cx, cy, ax, ay, fx0, fy) * inv_area;
            let row = target.row_chunks_mut(py, draw.x0, draw.x1);
            let mut written = 0u64;
            if no_aa {
                for dst in row {
                    let w2 = 1.0 - w0 - w1;
                    if w0 >= -1e-5 && w1 >= -1e-5 && w2 >= -1e-5 {
                        blend_premul_pixel_u8(dst, base_premul);
                        written += 1;
                    }
                    w0 += dw0_dx;
                    w1 += dw1_dx;
                }
            } else {
                for dst in row {
                    let w2 = 1.0 - w0 - w1;
                    if w0 >= -1e-5 && w1 >= -1e-5 && w2 >= -1e-5 {
                        let aa_hw =
                            w0 * a.aa_half_width + w1 * b.aa_half_width + w2 * c.aa_half_width;
                        let aa_u = w0 * a.aa_u + w1 * b.aa_u + w2 * c.aa_u;
                        let aa_v = w0 * a.aa_v + w1 * b.aa_v + w2 * c.aa_v;
                        let cov = if aa_hw > 0.0 {
                            let d = (aa_u * aa_u + aa_v * aa_v).sqrt();
                            ((aa_hw - d) * s + 0.5).clamp(0.0, 1.0)
                        } else if aa_hw <= -1.5 {
                            (0.5 - aa_u * s).clamp(0.0, 1.0)
                        } else if aa_hw < 0.0 {
                            aa_u.clamp(0.0, 1.0)
                        } else {
                            1.0
                        };
                        if cov > 1e-4 {
                            let px_color = premul_bgra8_scaled(base_premul, to_u8(cov) as u32);
                            if px_color[3] > 0 {
                                blend_premul_pixel_u8(dst, px_color);
                                written += 1;
                            }
                        }
                    }
                    w0 += dw0_dx;
                    w1 += dw1_dx;
                }
            }
            target.pixels_written += written;
        }
    }
}

/// Solves the monotone quadratic Bézier `P(t) = a*t^2 + b*t + p0` intersection with horizontal
/// scanline `y = py`, returning `(ix, signed_winding)` if `py` crosses the curve span.
#[inline]
fn quad_bezier_row_crossing(c: &PathCurve, py: f32) -> Option<(f32, i32)> {
    let min_y = c.p0[1].min(c.p1[1]);
    let max_y = c.p0[1].max(c.p1[1]);
    if py < min_y || py >= max_y || (c.p0[1] - c.p1[1]).abs() < 1e-6 {
        return None;
    }
    let ay = c.a[1];
    let by = c.b[1];
    let cy = c.p0[1] - py;
    let t = if ay.abs() < 1e-6 {
        -cy / by
    } else {
        let disc = (by * by - 4.0 * ay * cy).max(0.0).sqrt();
        let inv_2ay = 0.5 / ay;
        let t1 = (-by + disc) * inv_2ay;
        let t2 = (-by - disc) * inv_2ay;
        if (0.0..=1.0).contains(&t1) { t1 } else { t2 }
    };
    if !(0.0..=1.0).contains(&t) {
        return None;
    }
    let ix = c.a[0] * t * t + c.b[0] * t + c.p0[0];
    Some((ix, if c.sign >= 0.0 { 1 } else { -1 }))
}

fn draw_path_tile(
    target: &mut Surface<'_>,
    tile: &PathTile,
    curves: &[PathCurve],
    paint: &PathPaint,
) {
    let Some(tile_curves) = curves.get(tile.curve_start..tile.curve_start + tile.curve_count)
    else {
        return;
    };
    let clip = IRect {
        x0: paint.content_mask.x.floor() as i32,
        y0: paint.content_mask.y.floor() as i32,
        x1: (paint.content_mask.x + paint.content_mask.width).ceil() as i32,
        y1: (paint.content_mask.y + paint.content_mask.height).ceil() as i32,
    }
    .intersect(IRect {
        x0: 0,
        y0: 0,
        x1: target.width as i32,
        y1: target.height as i32,
    });
    let draw = IRect {
        x0: tile.top_left[0].floor() as i32,
        y0: tile.top_left[1].floor() as i32,
        x1: tile.bottom_right[0].ceil() as i32,
        y1: tile.bottom_right[1].ceil() as i32,
    }
    .intersect(clip);
    if draw.is_empty() {
        return;
    }

    let solid_px = match paint.background {
        QuadBackground::Solid(c) => Some(premul_bgra8(c)),
        _ => None,
    };
    let bg = if solid_px.is_some() {
        None
    } else {
        Some(PreparedBackground::new(paint.background, paint.bounds))
    };
    let mut stack_crossings = [(0.0f32, 0i32); 32];
    let mut heap_crossings: Vec<(f32, i32)> = Vec::new();
    let is_inside = |w: i32| if paint.even_odd { (w & 1) != 0 } else { w != 0 };

    // Precompute per-curve min_y/max_y/inv_by for small curve counts (eliminates per-row divisions).
    let mut pre_buf = [(0.0f32, 0.0f32, 0.0f32, false, 0i32); 16];
    let use_pre = tile_curves.len() <= pre_buf.len();
    if use_pre {
        for (i, c) in tile_curves.iter().enumerate() {
            let min_y = c.p0[1].min(c.p1[1]);
            let max_y = c.p0[1].max(c.p1[1]);
            let valid = (c.p0[1] - c.p1[1]).abs() >= 1e-6;
            let linear = valid && c.a[1].abs() < 1e-6;
            let inv_by = if linear { 1.0 / c.b[1] } else { 0.0 };
            let sign = if c.sign >= 0.0 { 1 } else { -1 };
            pre_buf[i] = (
                if valid { min_y } else { f32::INFINITY },
                if valid { max_y } else { f32::NEG_INFINITY },
                inv_by,
                linear,
                sign,
            );
        }
    }

    for py in draw.y0..draw.y1 {
        let fy = py as f32 + 0.5;
        let mut stack_len = 0usize;
        heap_crossings.clear();
        let mut use_heap = false;

        if use_pre {
            for (c, &(min_y, max_y, inv_by, linear, sign)) in
                tile_curves.iter().zip(pre_buf[..tile_curves.len()].iter())
            {
                if fy < min_y || fy >= max_y {
                    continue;
                }
                let cy = c.p0[1] - fy;
                let t = if linear {
                    -cy * inv_by
                } else {
                    let ay = c.a[1];
                    let by = c.b[1];
                    let disc = (by * by - 4.0 * ay * cy).max(0.0).sqrt();
                    let inv_2ay = 0.5 / ay;
                    let t1 = (-by + disc) * inv_2ay;
                    let t2 = (-by - disc) * inv_2ay;
                    if (0.0..=1.0).contains(&t1) { t1 } else { t2 }
                };
                if !(0.0..=1.0).contains(&t) {
                    continue;
                }
                let ix = if linear {
                    c.a[0] * t * t + c.b[0] * t + c.p0[0]
                } else {
                    c.a[0] * t * t + c.b[0] * t + c.p0[0]
                };
                stack_crossings[stack_len] = (ix, sign);
                stack_len += 1;
            }
        } else {
            for c in tile_curves {
                if let Some(cross) = quad_bezier_row_crossing(c, fy) {
                    if !use_heap && stack_len < stack_crossings.len() {
                        stack_crossings[stack_len] = cross;
                        stack_len += 1;
                    } else {
                        if !use_heap {
                            heap_crossings.extend_from_slice(&stack_crossings[..stack_len]);
                            use_heap = true;
                        }
                        heap_crossings.push(cross);
                    }
                }
            }
        }

        let crossings: &mut [(f32, i32)] = if use_heap {
            &mut heap_crossings
        } else {
            &mut stack_crossings[..stack_len]
        };

        // Insertion sort by crossing x (typically 2-6 crossings per tile row).
        for i in 1..crossings.len() {
            let key = crossings[i];
            let mut j = i;
            while j > 0 && crossings[j - 1].0 > key.0 {
                crossings[j] = crossings[j - 1];
                j -= 1;
            }
            crossings[j] = key;
        }

        // `+x` ray winding counts all crossings with `ix > fx = px + 0.5`.
        // Note: `px + 0.5 < ix` iff `px < ix - 0.5`, so the first pixel NOT strictly to the left
        // of `ix` is `(ix - 0.5).ceil() as i32`.
        let mut winding = tile.backdrop;
        for &(_, sign) in crossings.iter() {
            winding += sign;
        }

        let mut cursor = draw.x0;
        for &(ix, sign) in crossings.iter() {
            let boundary = ((ix - 0.5).ceil() as i32).clamp(draw.x0, draw.x1);
            if boundary > cursor {
                if is_inside(winding) {
                    if let Some(px) = solid_px {
                        target.blend_row_premul(py, cursor, boundary, px);
                    } else if let Some(ref bg_eval) = bg {
                        bg_eval.fill_span(target, py, cursor, boundary);
                    }
                }
                cursor = boundary;
            }
            winding -= sign;
        }
        if cursor < draw.x1 && is_inside(winding) {
            if let Some(px) = solid_px {
                target.blend_row_premul(py, cursor, draw.x1, px);
            } else if let Some(ref bg_eval) = bg {
                bg_eval.fill_span(target, py, cursor, draw.x1);
            }
        }
    }
}

/// Converts premultiplied BGRA8 (as produced by [`SoftwareRasterizer`]) to straight RGBA8
/// (suitable for [`gedk_platform::encode_rgba_png`]).
pub fn bgra_premul_to_rgba_straight(bgra: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; bgra.len()];
    for (src, dst) in bgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<4>().0)
    {
        let a = src[3];
        if a == 0 {
            *dst = [0, 0, 0, 0];
        } else if a == 255 {
            *dst = [src[2], src[1], src[0], 255];
        } else {
            let m = RECIP23[a as usize];
            *dst = [
                ((src[2].min(a) as u32 * m + (1 << 22)) >> 23) as u8,
                ((src[1].min(a) as u32 * m + (1 << 22)) >> 23) as u8,
                ((src[0].min(a) as u32 * m + (1 << 22)) >> 23) as u8,
                a,
            ];
        }
    }
    out
}

impl ImageStore for SoftwareRasterizer {
    fn register_rgba_image_arc_with_id(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    ) -> Result<()> {
        self.register_rgba_image(id, width, height, rgba)
    }

    fn update_rgba_image_arc(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    ) -> Result<()> {
        self.register_rgba_image(id, width, height, rgba)
    }

    fn has_rgba_image(&self, id: ImageId) -> bool {
        self.images.contains_key(&id)
    }

    fn unregister_rgba_image(&mut self, id: ImageId) {
        SoftwareRasterizer::unregister_rgba_image(self, id);
    }
}

impl SceneRenderer for SoftwareRasterizer {
    fn backend_kind(&self) -> RenderBackendKind {
        RenderBackendKind::Software
    }

    fn render_scene_to_bgra(
        &mut self,
        scene: &Scene,
        text_engine: &TextEngine,
        size: (u32, u32),
        scale: f32,
        clear: [f32; 4],
        origin: PixelOrigin,
        out_bgra: &mut Vec<u8>,
    ) -> Result<FrameRenderStats> {
        let sw = SoftwareRasterizer::render_scene_to_bgra(
            self,
            scene,
            text_engine,
            size,
            scale,
            clear,
            out_bgra,
        )?;
        if origin == PixelOrigin::BottomLeft && size.1 > 1 {
            let row_bytes = size.0 as usize * 4;
            let height = size.1 as usize;
            for y in 0..(height / 2) {
                let top = y * row_bytes;
                let bot = (height - 1 - y) * row_bytes;
                let (head, tail) = out_bgra.split_at_mut(bot);
                head[top..top + row_bytes].swap_with_slice(&mut tail[..row_bytes]);
            }
        }
        Ok(FrameRenderStats {
            draw_calls: 0,
            instance_bytes: 0,
            texture_upload_bytes: 0,
            software: Some(sw),
        })
    }

    fn render_scene_to_rgba(
        &mut self,
        scene: &Scene,
        text_engine: &TextEngine,
        size: (u32, u32),
        scale: f32,
        clear: [f32; 4],
        origin: PixelOrigin,
        out_rgba: &mut Vec<u8>,
    ) -> Result<FrameRenderStats> {
        let mut bgra = Vec::new();
        let stats = <Self as SceneRenderer>::render_scene_to_bgra(
            self,
            scene,
            text_engine,
            size,
            scale,
            clear,
            origin,
            &mut bgra,
        )?;
        let rgba = bgra_premul_to_rgba_straight(&bgra);
        out_rgba.clear();
        out_rgba.extend_from_slice(&rgba);
        Ok(stats)
    }
}

/// Packs a premultiplied BGRA8 frame into a framebuffer byte slice respecting `info.line_length`.
///
/// Works on every platform so packing and stride handling can be unit-tested without `/dev/fb0`.
pub fn pack_bgra_to_fbdev(
    src_bgra: &[u8],
    src_w: u32,
    src_h: u32,
    info: FbInfo,
    dst: &mut [u8],
) -> usize {
    let copy_w = src_w.min(info.width) as usize;
    let copy_h = src_h.min(info.height) as usize;
    let bpp_bytes = (info.bits_per_pixel / 8) as usize;
    let mut written = 0usize;

    for y in 0..copy_h {
        let dst_row_off = y * info.line_length;
        let row_bytes = copy_w * bpp_bytes;
        if dst_row_off + row_bytes > dst.len() {
            break;
        }
        let src_row_off = y * src_w as usize * 4;
        match info.format {
            FbPixelFormat::Bgra32 => {
                let n = copy_w * 4;
                dst[dst_row_off..dst_row_off + n]
                    .copy_from_slice(&src_bgra[src_row_off..src_row_off + n]);
                written += n;
            }
            FbPixelFormat::Rgba32 => {
                let src_px = src_bgra[src_row_off..src_row_off + copy_w * 4]
                    .as_chunks::<4>()
                    .0;
                let dst_px = dst[dst_row_off..dst_row_off + copy_w * 4]
                    .as_chunks_mut::<4>()
                    .0;
                for (d, s) in dst_px.iter_mut().zip(src_px) {
                    *d = [s[2], s[1], s[0], s[3]];
                }
                written += copy_w * 4;
            }
            FbPixelFormat::Rgb565 => {
                let src_px = src_bgra[src_row_off..src_row_off + copy_w * 4]
                    .as_chunks::<4>()
                    .0;
                let dst_px = dst[dst_row_off..dst_row_off + copy_w * 2]
                    .as_chunks_mut::<2>()
                    .0;
                for (d, s) in dst_px.iter_mut().zip(src_px) {
                    let b = (s[0] >> 3) as u16;
                    let g = (s[1] >> 2) as u16;
                    let r = (s[2] >> 3) as u16;
                    *d = ((r << 11) | (g << 5) | b).to_le_bytes();
                }
                written += copy_w * 2;
            }
        }
    }
    written
}

/// Pure-Rust Linux `/dev/fb*` sink using kernel `ioctl`s with zero external C crates.
#[cfg(target_os = "linux")]
pub struct FbdevSink {
    file: std::fs::File,
    info: FbInfo,
    scratch: Vec<u8>,
}

#[cfg(target_os = "linux")]
mod linux_fb {
    use super::*;
    use std::ffi::{c_int, c_ulong};
    use std::fs::OpenOptions;
    use std::io::{Seek, SeekFrom, Write};
    use std::os::fd::AsRawFd;
    use std::path::Path;

    const FBIOGET_VSCREENINFO: c_ulong = 0x4600;
    const FBIOGET_FSCREENINFO: c_ulong = 0x4602;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FbBitfield {
        offset: u32,
        length: u32,
        msb_right: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct FbVarScreeninfo {
        xres: u32,
        yres: u32,
        xres_virtual: u32,
        yres_virtual: u32,
        xoffset: u32,
        yoffset: u32,
        bits_per_pixel: u32,
        grayscale: u32,
        red: FbBitfield,
        green: FbBitfield,
        blue: FbBitfield,
        transp: FbBitfield,
        _rest: [u32; 20],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct FbFixScreeninfo {
        id: [u8; 16],
        smem_start: usize,
        smem_len: u32,
        fb_type: u32,
        type_aux: u32,
        visual: u32,
        xpanstep: u16,
        ypanstep: u16,
        ywrapstep: u16,
        line_length: u32,
        mmio_start: usize,
        mmio_len: u32,
        accel: u32,
        capabilities: u16,
        reserved: [u16; 2],
    }

    unsafe extern "C" {
        fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    }

    impl FbdevSink {
        /// Opens a Linux framebuffer device (e.g., `/dev/fb0`) and queries its geometry via ioctl.
        pub fn open(path: impl AsRef<Path>) -> Result<Self> {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(path.as_ref())
                .map_err(PlatformError::Io)?;

            let mut var = unsafe { std::mem::zeroed::<FbVarScreeninfo>() };
            let mut fix = unsafe { std::mem::zeroed::<FbFixScreeninfo>() };
            let fd = file.as_raw_fd();
            if unsafe { ioctl(fd, FBIOGET_VSCREENINFO, &mut var) } != 0 {
                return Err(PlatformError::Io(std::io::Error::last_os_error()));
            }
            if unsafe { ioctl(fd, FBIOGET_FSCREENINFO, &mut fix) } != 0 {
                return Err(PlatformError::Io(std::io::Error::last_os_error()));
            }

            let format = match (var.bits_per_pixel, var.red.offset, var.blue.offset) {
                (32, 16, 0) => FbPixelFormat::Bgra32,
                (32, 0, 16) => FbPixelFormat::Rgba32,
                (16, 11, 0) => FbPixelFormat::Rgb565,
                (bpp, r, b) => {
                    return Err(PlatformError::Unsupported(format!(
                        "unsupported fbdev format: {bpp}bpp (red@{r}, blue@{b})"
                    )));
                }
            };

            let line_length = fix.line_length as usize;
            let frame_bytes = line_length.checked_mul(var.yres as usize).ok_or_else(|| {
                PlatformError::InvalidArgument("fbdev frame size overflow".into())
            })?;
            let info = FbInfo {
                width: var.xres,
                height: var.yres,
                line_length,
                bits_per_pixel: var.bits_per_pixel,
                format,
            };
            Ok(Self {
                file,
                info,
                scratch: vec![0u8; frame_bytes],
            })
        }

        pub fn info(&self) -> FbInfo {
            self.info
        }

        /// Packs `src_bgra` into the framebuffer pixel layout and writes it from offset 0.
        pub fn present(&mut self, src_bgra: &[u8], src_w: u32, src_h: u32) -> Result<usize> {
            let written = pack_bgra_to_fbdev(src_bgra, src_w, src_h, self.info, &mut self.scratch);
            self.file
                .seek(SeekFrom::Start(0))
                .and_then(|_| self.file.write_all(&self.scratch))
                .map_err(PlatformError::Io)?;
            Ok(written)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gedk_platform::scene::{ContentMask, Scene};

    #[test]
    fn div255_round_is_exact_for_all_byte_products() {
        for a in 0u32..=255 {
            for b in 0u32..=255 {
                let x = a * b;
                assert_eq!(div255_round(x), (x + 127) / 255, "mismatch at {a}*{b}={x}");
            }
        }
    }

    #[test]
    fn software_renders_solid_and_rounded_quads_and_packs_fbdev() {
        let mut scene = Scene::new();
        scene.push_content_mask(Rect::new(0.0, 0.0, 32.0, 24.0));
        scene.insert_quad(
            Rect::new(4.0, 4.0, 12.0, 10.0),
            [1.0, 0.0, 0.0, 1.0],
            [0.0; 4],
            Corners::ZERO,
            Edges::ZERO,
        );
        scene.pop_content_mask();

        let text = TextEngine::independent();
        let mut raster = SoftwareRasterizer::new();
        let mut bgra = Vec::new();
        let stats = raster
            .render_scene_to_bgra(
                &scene,
                &text,
                (32, 24),
                1.0,
                [0.0, 0.0, 0.0, 1.0],
                &mut bgra,
            )
            .expect("software render");
        assert_eq!(stats.quads, 1);
        assert_eq!(bgra.len(), 32 * 24 * 4);
        // Inside quad: pure red in BGRA8.
        let inside = ((6 * 32 + 6) * 4) as usize;
        assert_eq!(&bgra[inside..inside + 4], &[0, 0, 255, 255]);
        // Outside quad: opaque black.
        let outside = 0;
        assert_eq!(&bgra[outside..outside + 4], &[0, 0, 0, 255]);

        // Test padded RGB565 fbdev packing (stride 80 bytes > 32 * 2 = 64).
        let info = FbInfo {
            width: 32,
            height: 24,
            line_length: 80,
            bits_per_pixel: 16,
            format: FbPixelFormat::Rgb565,
        };
        let mut fb = vec![0xAAu8; 80 * 24];
        let written = pack_bgra_to_fbdev(&bgra, 32, 24, info, &mut fb);
        assert_eq!(written, 32 * 24 * 2);
        let px_off = 6 * 80 + 6 * 2;
        let rgb565 = u16::from_le_bytes([fb[px_off], fb[px_off + 1]]);
        assert_eq!(rgb565, 0xF800); // pure red in RGB565
        // Padding byte untouched.
        assert_eq!(fb[6 * 80 + 70], 0xAA);
    }

    #[test]
    fn software_renders_shadow_underline_and_image_with_clip() {
        let mut scene = Scene::new();
        scene.set_content_mask(ContentMask::new(Rect::new(0.0, 0.0, 32.0, 32.0)));
        scene.insert_shadow(
            Rect::new(4.0, 4.0, 16.0, 16.0),
            Corners::all(4.0),
            [0.0, 0.0, 0.0, 0.6],
            6.0,
        );
        scene.insert_underline(
            Rect::new(2.0, 24.0, 20.0, 4.0),
            [0.0, 1.0, 0.0, 1.0],
            2.0,
            true,
        );
        let img_id = ImageId(42);
        scene.insert_polychrome_sprite(
            Rect::new(20.0, 4.0, 8.0, 8.0),
            gedk_platform::scene::PolychromeSource::Image(img_id),
            Corners::all(2.0),
            1.0,
            false,
        );

        let text = TextEngine::independent();
        let mut raster = SoftwareRasterizer::new();
        let rgba: Arc<[u8]> = vec![255, 128, 0, 255].repeat(4).into();
        raster.register_rgba_image(img_id, 2, 2, rgba).unwrap();

        let mut bgra = Vec::new();
        let stats = raster
            .render_scene_to_bgra(
                &scene,
                &text,
                (32, 32),
                1.0,
                [1.0, 1.0, 1.0, 1.0],
                &mut bgra,
            )
            .expect("render");
        assert_eq!(stats.shadows, 1);
        assert_eq!(stats.underlines, 1);
        assert_eq!(stats.images, 1);
        assert_eq!(stats.skipped_primitives, 0);
        // Shadow center darkened below white.
        let sh = ((12 * 32 + 12) * 4) as usize;
        assert!(bgra[sh] < 200);
        // Image center is orange (B=0, G=128, R=255).
        let im = ((8 * 32 + 24) * 4) as usize;
        assert_eq!(bgra[im], 0);
        assert!((bgra[im + 1] as i32 - 128).abs() <= 2);
        assert_eq!(bgra[im + 2], 255);
    }
}
