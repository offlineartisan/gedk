//! Pure dynamic glyph-atlas rectangle packer and cache (no GL dependencies).

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use gedk_platform::error::{PlatformError, Result};

/// Fast non-cryptographic FxHash for internal glyph atlas key lookups.
#[derive(Default)]
struct FxHasher(u64);

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut hash = self.0;
        let (chunks, remainder) = bytes.as_chunks::<8>();
        for &chunk in chunks {
            let word = u64::from_ne_bytes(chunk);
            hash = (hash.rotate_left(5) ^ word).wrapping_mul(K);
        }
        for &b in remainder {
            hash = (hash.rotate_left(5) ^ u64::from(b)).wrapping_mul(K);
        }
        self.0 = hash;
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(K);
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.write_u64(u64::from(i));
    }

    #[inline]
    fn write_i32(&mut self, i: i32) {
        self.write_u64(i as u32 as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

/// Default square dimension (in pixels) of the shared glyph atlas texture.
pub(crate) const DEFAULT_ATLAS_SIZE: u32 = 2048;

/// Cache key for a rasterized glyph bitmap in [`GlyphAtlas`].
///
/// `font_size` is the physical pixel size `(logical_size * scale).round()` passed to
/// `TextEngine::rasterize_glyph`. Because entries store raw physical-pixel bitmaps and bearings
/// (scaled back to logical coordinates per sprite via `MonochromeSprite::glyph_scale`), 1x and
/// HiDPI windows sharing a renderer keep separate entries for different physical sizes and safely
/// share identical physical bitmaps (e.g., 28 px at 1x and 14 px at 2x).
#[derive(Copy, Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) struct AtlasKey {
    pub font_rid: u64,
    pub font_size: u32,
    pub glyph_index: i32,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) struct AtlasEntry {
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
    pub width: f32,
    pub height: f32,
    pub offset_x: f32,
    pub offset_y: f32,
    pub has_bitmap: bool,
    pub is_polychrome: bool,
}

impl AtlasEntry {
    pub(crate) const fn empty() -> Self {
        Self {
            u0: 0.0,
            v0: 0.0,
            u1: 0.0,
            v1: 0.0,
            width: 0.0,
            height: 0.0,
            offset_x: 0.0,
            offset_y: 0.0,
            has_bitmap: false,
            is_polychrome: false,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) struct AtlasPlacement {
    pub x: u32,
    pub y: u32,
    pub entry: AtlasEntry,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub(crate) enum AllocationOutcome {
    Placed(AtlasPlacement),
    NeedsEviction,
}

/// Power-of-two direct-mapped glyph atlas LUT size matching `OKIT_GLYPH_LUT_SIZE` in `pull_scene.h`.
pub(crate) const GLYPH_LUT_SIZE: usize = 2048;

/// Bit flag in `OkitGlyphLutEntry::flags` indicating `uv01`/`uv23` hold exact IEEE-754 f16x4 UVs.
pub(crate) const GLYPH_LUT_FLAG_HOT_UV: u32 = 4;

/// IEEE-754 float32 -> float16 (round-to-nearest-even), matching GLSL `packHalf2x16` / F16C.
#[inline]
fn f32_to_f16_bits(f: f32) -> u16 {
    let x = f.to_bits();
    let sign = (x >> 16) & 0x8000;
    let raw_exp = (x >> 23) & 0xFF;
    let mut exp = raw_exp as i32 - 127 + 15;
    let mut mant = x & 0x007F_FFFF;
    if exp <= 0 {
        if exp < -10 {
            return sign as u16;
        }
        mant |= 0x0080_0000;
        let shift = (14 - exp) as u32;
        let round_bit = 1u32 << (shift - 1);
        let mut res = mant >> shift;
        if (mant & round_bit) != 0 && ((mant & (round_bit - 1)) != 0 || (res & 1) != 0) {
            res += 1;
        }
        return (sign | res) as u16;
    }
    if exp >= 31 {
        if raw_exp == 0xFF && mant != 0 {
            return (sign | 0x7E00 | (mant >> 13)) as u16;
        }
        return (sign | 0x7C00) as u16;
    }
    let round_half = mant & 0x1FFF;
    let mut m10 = mant >> 13;
    if round_half > 0x1000 || (round_half == 0x1000 && (m10 & 1) != 0) {
        m10 += 1;
        if m10 == 0x400 {
            m10 = 0;
            exp += 1;
            if exp >= 31 {
                return (sign | 0x7C00) as u16;
            }
        }
    }
    (sign | ((exp as u32) << 10) | m10) as u16
}

#[inline]
fn f16_bits_to_f32_bits(h: u16) -> u32 {
    let sign = u32::from(h & 0x8000) << 16;
    let exp = u32::from((h >> 10) & 0x1F);
    let mut mant = u32::from(h & 0x03FF);
    if exp == 0 {
        if mant == 0 {
            return sign;
        }
        let mut e = 127u32 - 14;
        while (mant & 0x400) == 0 {
            mant <<= 1;
            e -= 1;
        }
        mant &= 0x3FF;
        return sign | (e << 23) | (mant << 13);
    }
    if exp == 31 {
        return sign | 0x7F80_0000 | (mant << 13);
    }
    sign | ((exp + (127 - 15)) << 23) | (mant << 13)
}

/// Attempts bit-exact IEEE-754 f16x4 packing of four normalized UV coordinates.
#[inline]
pub(crate) fn try_pack_uv_f16(uv: [f32; 4]) -> Option<(u32, u32)> {
    let h0 = f32_to_f16_bits(uv[0]);
    let h1 = f32_to_f16_bits(uv[1]);
    let h2 = f32_to_f16_bits(uv[2]);
    let h3 = f32_to_f16_bits(uv[3]);
    if f16_bits_to_f32_bits(h0) != uv[0].to_bits()
        || f16_bits_to_f32_bits(h1) != uv[1].to_bits()
        || f16_bits_to_f32_bits(h2) != uv[2].to_bits()
        || f16_bits_to_f32_bits(h3) != uv[3].to_bits()
    {
        return None;
    }
    Some((
        u32::from(h0) | (u32::from(h1) << 16),
        u32::from(h2) | (u32::from(h3) << 16),
    ))
}

/// C11-ABI direct-mapped glyph LUT slot matching `struct okit_glyph_lut_entry` in `pull_scene.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct OkitGlyphLutEntry {
    pub tag: i32,
    pub flags: u32,
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
    pub width: f32,
    pub height: f32,
    pub offset_x: f32,
    pub offset_y: f32,
    pub uv01: u32,
    pub uv23: u32,
}

const _: () = assert!(std::mem::size_of::<OkitGlyphLutEntry>() == 48);

impl OkitGlyphLutEntry {
    const EMPTY: Self = Self {
        tag: -1,
        flags: 0,
        u0: 0.0,
        v0: 0.0,
        u1: 0.0,
        v1: 0.0,
        width: 0.0,
        height: 0.0,
        offset_x: 0.0,
        offset_y: 0.0,
        uv01: 0,
        uv23: 0,
    };

    #[inline]
    fn from_atlas(tag: i32, entry: AtlasEntry) -> Self {
        let mut flags = 0u32;
        if entry.has_bitmap {
            flags |= 1;
        }
        if entry.is_polychrome {
            flags |= 2;
        }
        let (uv01, uv23) = if entry.has_bitmap
            && let Some(packed) = try_pack_uv_f16([entry.u0, entry.v0, entry.u1, entry.v1])
        {
            flags |= GLYPH_LUT_FLAG_HOT_UV;
            packed
        } else {
            (0, 0)
        };
        Self {
            tag,
            flags,
            u0: entry.u0,
            v0: entry.v0,
            u1: entry.u1,
            v1: entry.v1,
            width: entry.width,
            height: entry.height,
            offset_x: entry.offset_x,
            offset_y: entry.offset_y,
            uv01,
            uv23,
        }
    }
}

/// Pure shelf-packing glyph atlas with a 1-pixel transparent border around every glyph
/// and two-phase overflow eviction so GPU callers can flush queued quads before clearing.
pub(crate) struct GlyphAtlas {
    size: u32,
    cursor_x: u32,
    cursor_y: u32,
    row_height: u32,
    cache: FxHashMap<AtlasKey, AtlasEntry>,
    epoch: u64,
    lut: Option<Box<[OkitGlyphLutEntry; GLYPH_LUT_SIZE]>>,
    lut_font_rid: u64,
    lut_font_size: u32,
    lut_epoch: u64,
}

impl GlyphAtlas {
    pub(crate) fn new(size: u32) -> Self {
        Self {
            size,
            cursor_x: 1,
            cursor_y: 1,
            row_height: 0,
            cache: FxHashMap::default(),
            epoch: 0,
            lut: None,
            lut_font_rid: 0,
            lut_font_size: 0,
            lut_epoch: u64::MAX,
        }
    }

    /// Prepares the 2048-slot direct-mapped LUT for `(font_rid, font_size)` at the current epoch.
    pub(crate) fn prepare_lut(&mut self, font_rid: u64, font_size: u32) {
        let needs_reset = self.lut.is_none()
            || self.lut_font_rid != font_rid
            || self.lut_font_size != font_size
            || self.lut_epoch != self.epoch;
        if !needs_reset {
            return;
        }
        let lut = self
            .lut
            .get_or_insert_with(|| Box::new([OkitGlyphLutEntry::EMPTY; GLYPH_LUT_SIZE]));
        for slot in lut.iter_mut() {
            slot.tag = -1;
        }
        self.lut_font_rid = font_rid;
        self.lut_font_size = font_size;
        self.lut_epoch = self.epoch;
    }

    #[inline]
    pub(crate) fn lut_ptr(&self) -> *const OkitGlyphLutEntry {
        self.lut.as_ref().map_or(std::ptr::null(), |b| b.as_ptr())
    }

    #[inline]
    pub(crate) fn set_lut_slot(&mut self, slot_idx: usize, tag: i32, entry: AtlasEntry) {
        if let Some(lut) = self.lut.as_mut()
            && slot_idx < GLYPH_LUT_SIZE
        {
            lut[slot_idx] = OkitGlyphLutEntry::from_atlas(tag, entry);
        }
    }

    pub(crate) const fn size(&self) -> u32 {
        self.size
    }

    pub(crate) const fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn get(&self, key: &AtlasKey) -> Option<AtlasEntry> {
        self.cache.get(key).copied()
    }

    pub(crate) fn remove(&mut self, key: &AtlasKey) -> Option<AtlasEntry> {
        let removed = self.cache.remove(key);
        if removed.is_some() {
            self.epoch = self.epoch.wrapping_add(1);
        }
        removed
    }

    /// Clears all cached glyph placements and resets the shelf cursor to `(1, 1, 0)` without
    /// allocating a replacement glyph. Used when recreating GPU resources after context loss.
    pub(crate) fn clear(&mut self) {
        self.cache.clear();
        self.cursor_x = 1;
        self.cursor_y = 1;
        self.row_height = 0;
        self.epoch = self.epoch.wrapping_add(1);
    }

    pub(crate) fn insert_empty(&mut self, key: AtlasKey) -> AtlasEntry {
        let entry = AtlasEntry::empty();
        self.cache.insert(key, entry);
        entry
    }

    fn check_capacity(&self, width: u32, height: u32) -> Result<()> {
        if width.saturating_add(2) > self.size || height.saturating_add(2) > self.size {
            return Err(PlatformError::TextError(format!(
                "glyph bitmap {width}x{height} exceeds atlas capacity {}x{}",
                self.size, self.size
            )));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn make_entry(
        &self,
        px: u32,
        py: u32,
        width: u32,
        height: u32,
        offset_x: f32,
        offset_y: f32,
        is_polychrome: bool,
    ) -> AtlasEntry {
        let inv = 1.0 / (self.size as f32);
        AtlasEntry {
            u0: px as f32 * inv,
            v0: py as f32 * inv,
            u1: (px + width) as f32 * inv,
            v1: (py + height) as f32 * inv,
            width: width as f32,
            height: height as f32,
            offset_x,
            offset_y,
            has_bitmap: true,
            is_polychrome,
        }
    }

    /// Attempts to allocate space for a glyph bitmap in the atlas.
    ///
    /// - Zero-dimension glyphs cache as no-bitmap without consuming space.
    /// - Oversized glyphs (`width + 2 > size || height + 2 > size`) return `Err(TextError)`
    ///   without mutating cursor or cache state.
    /// - When the next row would exceed `size`, returns `Ok(AllocationOutcome::NeedsEviction)`
    ///   without mutating cursor or cache state.
    pub(crate) fn try_allocate(
        &mut self,
        key: AtlasKey,
        width: u32,
        height: u32,
        offset_x: f32,
        offset_y: f32,
        is_polychrome: bool,
    ) -> Result<AllocationOutcome> {
        if width == 0 || height == 0 {
            let entry = self.insert_empty(key);
            return Ok(AllocationOutcome::Placed(AtlasPlacement {
                x: 0,
                y: 0,
                entry,
            }));
        }

        self.check_capacity(width, height)?;

        let mut x = self.cursor_x;
        let mut y = self.cursor_y;
        let mut row_h = self.row_height;

        if x + width + 1 > self.size {
            x = 1;
            y += row_h + 1;
            row_h = 0;
        }
        if y + height + 1 > self.size {
            return Ok(AllocationOutcome::NeedsEviction);
        }

        self.cursor_x = x + width + 1;
        self.cursor_y = y;
        self.row_height = row_h.max(height);

        let entry = self.make_entry(x, y, width, height, offset_x, offset_y, is_polychrome);
        self.cache.insert(key, entry);
        Ok(AllocationOutcome::Placed(AtlasPlacement { x, y, entry }))
    }

    /// Clears the entire glyph cache, resets the packing cursor to `(1, 1, 0)`, and allocates
    /// the triggering glyph at `(1, 1)`.
    pub(crate) fn commit_eviction_and_allocate(
        &mut self,
        key: AtlasKey,
        width: u32,
        height: u32,
        offset_x: f32,
        offset_y: f32,
        is_polychrome: bool,
    ) -> Result<AtlasPlacement> {
        if width == 0 || height == 0 {
            self.cache.clear();
            self.cursor_x = 1;
            self.cursor_y = 1;
            self.row_height = 0;
            self.epoch = self.epoch.wrapping_add(1);
            let entry = self.insert_empty(key);
            return Ok(AtlasPlacement { x: 0, y: 0, entry });
        }

        self.check_capacity(width, height)?;

        self.cache.clear();
        self.cursor_x = 1;
        self.cursor_y = 1;
        self.row_height = 0;
        self.epoch = self.epoch.wrapping_add(1);

        let px = self.cursor_x;
        let py = self.cursor_y;
        self.cursor_x = px + width + 1;
        self.row_height = height;

        let entry = self.make_entry(px, py, width, height, offset_x, offset_y, is_polychrome);
        self.cache.insert(key, entry);
        Ok(AtlasPlacement {
            x: px,
            y: py,
            entry,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(idx: i32) -> AtlasKey {
        AtlasKey {
            font_rid: 1,
            font_size: 16,
            glyph_index: idx,
        }
    }

    #[test]
    fn cache_hit_stability_and_non_overlapping_row_wrapping() {
        let mut atlas = GlyphAtlas::new(32);

        // Place two 12x10 glyphs on row 1: x=1..13, x=14..26 (cursor_x becomes 27).
        let p1 = match atlas
            .try_allocate(key(1), 12, 10, 1.0, -8.0, false)
            .unwrap()
        {
            AllocationOutcome::Placed(p) => p,
            AllocationOutcome::NeedsEviction => panic!("expected placement for glyph 1"),
        };
        assert_eq!((p1.x, p1.y), (1, 1));
        assert!(!p1.entry.is_polychrome);
        assert_eq!(atlas.get(&key(1)), Some(p1.entry));

        let p2 = match atlas.try_allocate(key(2), 12, 8, 0.5, -7.0, true).unwrap() {
            AllocationOutcome::Placed(p) => p,
            AllocationOutcome::NeedsEviction => panic!("expected placement for glyph 2"),
        };
        assert_eq!((p2.x, p2.y), (14, 1));
        assert!(p2.entry.is_polychrome);
        assert_eq!(atlas.get(&key(2)), Some(p2.entry));

        // Third 12x10 glyph cannot fit at x=27 (27+12+1 = 40 > 32) -> wraps to row 2 (y = 1 + 10 + 1 = 12).
        let p3 = match atlas
            .try_allocate(key(3), 12, 10, 0.0, -9.0, false)
            .unwrap()
        {
            AllocationOutcome::Placed(p) => p,
            AllocationOutcome::NeedsEviction => panic!("expected wrapped placement for glyph 3"),
        };
        assert_eq!((p3.x, p3.y), (1, 12));

        // Verify all three placed rects are strictly non-overlapping with >= 1px separation.
        let rects = [
            (p1.x, p1.y, 12, 10),
            (p2.x, p2.y, 12, 8),
            (p3.x, p3.y, 12, 10),
        ];
        for i in 0..rects.len() {
            let (ax, ay, aw, ah) = rects[i];
            assert!(ax >= 1 && ay >= 1 && ax + aw < 32 && ay + ah < 32);
            for &(bx, by, bw, bh) in &rects[(i + 1)..] {
                let separated = ax + aw < bx || bx + bw < ax || ay + ah < by || by + bh < ay;
                assert!(
                    separated,
                    "rects {:?} and {:?} overlap or lack 1px border",
                    rects[i],
                    (bx, by, bw, bh)
                );
            }
        }

        // Cache hit stability: repeated lookup returns exact entry without changing cursor.
        let cursor_snapshot = (atlas.cursor_x, atlas.cursor_y, atlas.row_height);
        assert_eq!(atlas.get(&key(1)), Some(p1.entry));
        assert_eq!(atlas.get(&key(2)), Some(p2.entry));
        assert_eq!(atlas.get(&key(3)), Some(p3.entry));
        assert_eq!(
            (atlas.cursor_x, atlas.cursor_y, atlas.row_height),
            cursor_snapshot
        );
    }

    #[test]
    fn overflow_leaves_state_unchanged_until_eviction_commit() {
        let mut atlas = GlyphAtlas::new(32);

        // Fill row 1 (y=1, h=14) and row 2 (y=16, h=14).
        let p1 = match atlas.try_allocate(key(1), 20, 14, 0.0, 0.0, false).unwrap() {
            AllocationOutcome::Placed(p) => p,
            _ => panic!("glyph 1 should fit"),
        };
        let p2 = match atlas.try_allocate(key(2), 20, 14, 0.0, 0.0, false).unwrap() {
            AllocationOutcome::Placed(p) => p,
            _ => panic!("glyph 2 should fit"),
        };
        assert_eq!((p1.x, p1.y), (1, 1));
        assert_eq!((p2.x, p2.y), (1, 16));

        let before_cursor = (atlas.cursor_x, atlas.cursor_y, atlas.row_height);
        let before_len = atlas.cache.len();

        // Third 20x14 glyph overflows atlas height -> NeedsEviction with ZERO state mutation!
        let outcome = atlas
            .try_allocate(key(3), 20, 14, 2.0, -3.0, false)
            .unwrap();
        assert_eq!(outcome, AllocationOutcome::NeedsEviction);
        assert_eq!(
            (atlas.cursor_x, atlas.cursor_y, atlas.row_height),
            before_cursor
        );
        assert_eq!(atlas.cache.len(), before_len);
        assert_eq!(atlas.get(&key(1)), Some(p1.entry));
        assert_eq!(atlas.get(&key(2)), Some(p2.entry));
        assert_eq!(atlas.get(&key(3)), None);

        // Commit eviction clears old cache entries and places triggering glyph at (1, 1).
        let p3 = atlas
            .commit_eviction_and_allocate(key(3), 20, 14, 2.0, -3.0, true)
            .unwrap();
        assert!(p3.entry.is_polychrome);
        assert_eq!((p3.x, p3.y), (1, 1));
        assert_eq!(atlas.get(&key(1)), None);
        assert_eq!(atlas.get(&key(2)), None);
        assert_eq!(atlas.get(&key(3)), Some(p3.entry));
        assert_eq!(
            (atlas.cursor_x, atlas.cursor_y, atlas.row_height),
            (22, 1, 14)
        );
    }

    #[test]
    fn zero_sized_glyph_caches_without_consuming_space() {
        let mut atlas = GlyphAtlas::new(32);

        let before = (atlas.cursor_x, atlas.cursor_y, atlas.row_height);
        for (idx, (w, h)) in [(10, (0, 0)), (11, (0, 8)), (12, (8, 0))] {
            let placed = match atlas.try_allocate(key(idx), w, h, 0.0, 0.0, false).unwrap() {
                AllocationOutcome::Placed(p) => p,
                AllocationOutcome::NeedsEviction => panic!("zero-sized glyph must not evict"),
            };
            assert!(!placed.entry.has_bitmap);
            assert_eq!(atlas.get(&key(idx)), Some(AtlasEntry::empty()));
            assert_eq!((atlas.cursor_x, atlas.cursor_y, atlas.row_height), before);
        }
    }

    #[test]
    fn oversized_glyph_returns_error_without_corrupting_state() {
        let mut atlas = GlyphAtlas::new(32);
        // Max fitting dimension with 1px border on all sides is 30x30.
        let existing = match atlas.try_allocate(key(1), 10, 10, 0.0, 0.0, false).unwrap() {
            AllocationOutcome::Placed(p) => p,
            _ => panic!("10x10 should fit"),
        };
        let before_cursor = (atlas.cursor_x, atlas.cursor_y, atlas.row_height);

        // Width too large, height too large, and both too large.
        for (idx, (w, h)) in [(2, (31, 10)), (3, (10, 31)), (4, (40, 40))] {
            let err = atlas
                .try_allocate(key(idx), w, h, 0.0, 0.0, false)
                .expect_err("oversized glyph must fail");
            assert!(
                matches!(err, PlatformError::TextError(_)),
                "expected TextError, got {err:?}"
            );
            assert_eq!(atlas.get(&key(idx)), None);
            assert_eq!(atlas.get(&key(1)), Some(existing.entry));
            assert_eq!(
                (atlas.cursor_x, atlas.cursor_y, atlas.row_height),
                before_cursor
            );
        }

        // Boundary 30x30 fits after eviction!
        let outcome = atlas.try_allocate(key(5), 30, 30, 0.0, 0.0, false).unwrap();
        assert_eq!(outcome, AllocationOutcome::NeedsEviction);
        let placed = atlas
            .commit_eviction_and_allocate(key(5), 30, 30, 0.0, 0.0, false)
            .unwrap();
        assert_eq!((placed.x, placed.y), (1, 1));
    }
}
