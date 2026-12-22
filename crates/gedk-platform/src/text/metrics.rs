//! Font-table metrics in the oracle's two fixed-point coordinate systems.
use harfrust::{
    GlyphExtents, GlyphId,
    font::{BuiltinFontFuncs, FontFuncs},
};

pub(super) struct Metrics {
    table_multiplier: i64,
    advance_multiplier: i64,
    float_multiplier: f32,
}
impl Metrics {
    pub fn new(scale: i32, upem: u16) -> Self {
        let units = i64::from(upem.max(1));
        let numerator = i64::from(scale) << 16;
        Self {
            table_multiplier: numerator / units,
            advance_multiplier: (numerator + units / 2) / units,
            float_multiplier: scale as f32 / units as f32,
        }
    }
    fn table(&self, value: i32) -> i32 {
        ((i64::from(value) * self.table_multiplier + 32768) >> 16) as i32
    }
}
impl FontFuncs for Metrics {
    fn advance_width(&mut self, builtin: &BuiltinFontFuncs, glyph: GlyphId) -> i32 {
        // FT's unhinted advance first scales to 16.16 pixels with a rounded
        // size multiplier. hb-ft then rounds that result to 26.6. OpenType
        // positioning instead uses its truncated font-unit multiplier.
        let linear =
            (i64::from(builtin.advance_width(glyph)).abs() * self.advance_multiplier + 32) / 64;
        ((linear + 512) >> 10) as i32
    }
    fn advance_height(&mut self, builtin: &BuiltinFontFuncs, glyph: GlyphId) -> i32 {
        self.table(builtin.advance_height(glyph))
    }
    fn vertical_origin(&mut self, builtin: &BuiltinFontFuncs, glyph: GlyphId) -> (i32, i32) {
        let (x, y) = builtin.vertical_origin(glyph);
        (self.table(x), self.table(y))
    }
    fn extents(&mut self, builtin: &BuiltinFontFuncs, glyph: GlyphId) -> Option<GlyphExtents> {
        let mut e = builtin.extents(glyph)?;
        let left = (e.x_bearing as f32 * self.float_multiplier).floor() as i32;
        let top = (e.y_bearing as f32 * self.float_multiplier).floor() as i32;
        let right = ((e.x_bearing + e.width) as f32 * self.float_multiplier).ceil() as i32;
        let bottom = ((e.y_bearing + e.height) as f32 * self.float_multiplier).ceil() as i32;
        e.x_bearing = left;
        e.y_bearing = top;
        e.width = right - left;
        e.height = bottom - top;
        Some(e)
    }
}
