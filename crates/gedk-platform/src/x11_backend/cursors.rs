//! Pure-Rust X11 Xcursor loading (`x11rb::cursor::Handle`), Render ARGB custom cursors,
//! and invisible/hidden cursor handling.

use crate::{CursorShape, PlatformError, Result};
use std::collections::HashMap;
use x11rb::connection::Connection;
use x11rb::cursor::Handle as CursorHandle;
use x11rb::protocol::render::{self, ConnectionExt as _, Pictformat, Picture};
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ConnectionExt as _, CreateGCAux, Cursor, ImageFormat, Window,
};
use x11rb::resource_manager;

pub(super) struct Cursors {
    handle: Option<CursorHandle>,
    argb32_format: Option<Pictformat>,
    themed: HashMap<CursorShape, Cursor>,
    custom: HashMap<CursorShape, Cursor>,
    blank: Option<Cursor>,
    pub shape: CursorShape,
}

impl Cursors {
    pub fn new<C: Connection>(conn: &C, screen_num: usize) -> Self {
        let handle = resource_manager::new_from_default(conn)
            .ok()
            .and_then(|db| CursorHandle::new(conn, screen_num, &db).ok()?.reply().ok());

        let argb32_format = conn
            .render_query_pict_formats()
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|formats| {
                formats
                    .formats
                    .iter()
                    .find(|f| {
                        f.type_ == render::PictType::DIRECT
                            && f.depth == 32
                            && f.direct.alpha_shift == 24
                            && f.direct.red_shift == 16
                            && f.direct.green_shift == 8
                            && f.direct.blue_shift == 0
                    })
                    .map(|f| f.id)
            });

        Self {
            handle,
            argb32_format,
            themed: HashMap::new(),
            custom: HashMap::new(),
            blank: None,
            shape: CursorShape::Arrow,
        }
    }

    pub fn resolve<C: Connection>(
        &mut self,
        conn: &C,
        root: Window,
        shape: CursorShape,
        hidden: bool,
    ) -> Cursor {
        if hidden {
            return self.blank_cursor(conn, root);
        }
        if let Some(&cursor) = self.custom.get(&shape) {
            return cursor;
        }
        if let Some(&cursor) = self.themed.get(&shape) {
            return cursor;
        }
        let cursor = self.load_themed(conn, shape);
        if cursor != x11rb::NONE {
            self.themed.insert(shape, cursor);
        }
        cursor
    }

    pub fn apply_to_window<C: Connection>(
        &mut self,
        conn: &C,
        root: Window,
        xwin: Window,
        hidden: bool,
    ) {
        let cursor = self.resolve(conn, root, self.shape, hidden);
        let _ =
            conn.change_window_attributes(xwin, &ChangeWindowAttributesAux::new().cursor(cursor));
    }

    pub fn set_custom<C: Connection>(
        &mut self,
        conn: &C,
        root: Window,
        shape: CursorShape,
        size: (u32, u32),
        rgba8: &[u8],
        hotspot: (f32, f32),
    ) -> Result<()> {
        let (width, height) = size;
        crate::headless::validate_image(width, height, rgba8)?;
        if width > 256
            || height > 256
            || !hotspot.0.is_finite()
            || !hotspot.1.is_finite()
            || hotspot.0 < 0.0
            || hotspot.1 < 0.0
            || hotspot.0 >= width as f32
            || hotspot.1 >= height as f32
        {
            return Err(PlatformError::InvalidArgument(
                "invalid cursor dimensions or hotspot".into(),
            ));
        }
        let Some(format) = self.argb32_format else {
            return Err(PlatformError::BackendUnavailable(
                "X11 Render ARGB32 cursor format unavailable".into(),
            ));
        };
        let cursor = create_argb_cursor(
            conn,
            root,
            format,
            width as u16,
            height as u16,
            rgba8,
            hotspot.0.round() as u16,
            hotspot.1.round() as u16,
        )?;
        if let Some(old) = self.custom.insert(shape, cursor) {
            let _ = conn.free_cursor(old);
        }
        Ok(())
    }

    pub fn clear_custom<C: Connection>(&mut self, conn: &C, shape: CursorShape) {
        if let Some(old) = self.custom.remove(&shape) {
            let _ = conn.free_cursor(old);
        }
    }

    pub fn destroy<C: Connection>(&mut self, conn: &C) {
        for (_, cursor) in self.themed.drain() {
            let _ = conn.free_cursor(cursor);
        }
        for (_, cursor) in self.custom.drain() {
            let _ = conn.free_cursor(cursor);
        }
        if let Some(blank) = self.blank.take() {
            let _ = conn.free_cursor(blank);
        }
    }

    fn load_themed<C: Connection>(&self, conn: &C, shape: CursorShape) -> Cursor {
        let Some(handle) = &self.handle else {
            return x11rb::NONE;
        };
        for name in cursor_names(shape) {
            if let Ok(cursor) = handle.load_cursor(conn, name)
                && cursor != x11rb::NONE
            {
                return cursor;
            }
        }
        x11rb::NONE
    }

    fn blank_cursor<C: Connection>(&mut self, conn: &C, root: Window) -> Cursor {
        if let Some(c) = self.blank {
            return c;
        }
        if let Some(format) = self.argb32_format
            && let Ok(c) = create_argb_cursor(conn, root, format, 1, 1, &[0, 0, 0, 0], 0, 0)
        {
            self.blank = Some(c);
            return c;
        }
        // Fallback: 1x1 1-bit blank core cursor.
        let Ok(pixmap) = conn.generate_id() else {
            return x11rb::NONE;
        };
        let Ok(cursor) = conn.generate_id() else {
            return x11rb::NONE;
        };
        if conn.create_pixmap(1, pixmap, root, 1, 1).is_ok()
            && conn
                .create_cursor(cursor, pixmap, pixmap, 0, 0, 0, 0, 0, 0, 0, 0)
                .is_ok()
        {
            let _ = conn.free_pixmap(pixmap);
            self.blank = Some(cursor);
            return cursor;
        }
        let _ = conn.free_pixmap(pixmap);
        x11rb::NONE
    }
}

#[allow(clippy::too_many_arguments)]
fn create_argb_cursor<C: Connection>(
    conn: &C,
    root: Window,
    format: Pictformat,
    width: u16,
    height: u16,
    rgba8: &[u8],
    hot_x: u16,
    hot_y: u16,
) -> Result<Cursor> {
    let pixmap = conn
        .generate_id()
        .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?;
    let gc = conn
        .generate_id()
        .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?;
    let picture: Picture = conn
        .generate_id()
        .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?;
    let cursor = conn
        .generate_id()
        .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?;

    // Premultiply RGBA8 into little-endian BGRA (Render ARGB32).
    let mut bgra = Vec::with_capacity(rgba8.len());
    for px in rgba8.as_chunks::<4>().0 {
        let a = u16::from(px[3]);
        bgra.push(((u16::from(px[2]) * a + 127) / 255) as u8);
        bgra.push(((u16::from(px[1]) * a + 127) / 255) as u8);
        bgra.push(((u16::from(px[0]) * a + 127) / 255) as u8);
        bgra.push(px[3]);
    }

    conn.create_pixmap(32, pixmap, root, width, height)
        .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?;
    conn.create_gc(gc, pixmap, &CreateGCAux::new())
        .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?;
    conn.put_image(
        ImageFormat::Z_PIXMAP,
        pixmap,
        gc,
        width,
        height,
        0,
        0,
        0,
        32,
        &bgra,
    )
    .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?;
    conn.render_create_picture(picture, pixmap, format, &Default::default())
        .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?;
    conn.render_create_cursor(cursor, picture, hot_x, hot_y)
        .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?;
    let _ = conn.render_free_picture(picture);
    let _ = conn.free_gc(gc);
    let _ = conn.free_pixmap(pixmap);
    Ok(cursor)
}

fn cursor_names(shape: CursorShape) -> &'static [&'static str] {
    match shape {
        CursorShape::Arrow => &["default", "left_ptr"],
        CursorShape::IBeam => &["text", "xterm"],
        CursorShape::PointingHand => &["pointer", "hand2"],
        CursorShape::Cross => &["crosshair", "cross"],
        CursorShape::Wait => &["wait", "watch"],
        CursorShape::Busy => &["progress", "left_ptr_watch"],
        CursorShape::Drag => &["grabbing", "dnd-move", "fleur"],
        CursorShape::CanDrop => &["copy", "dnd-copy", "left_ptr"],
        CursorShape::Forbidden => &["not-allowed", "no-drop", "crossed_circle"],
        CursorShape::VSize => &["ns-resize", "sb_v_double_arrow"],
        CursorShape::HSize => &["ew-resize", "sb_h_double_arrow"],
        CursorShape::BDiagSize => &["nesw-resize", "fd_double_arrow"],
        CursorShape::FDiagSize => &["nwse-resize", "bd_double_arrow"],
        CursorShape::Move => &["move", "fleur"],
        CursorShape::VSplit => &["row-resize", "sb_v_double_arrow"],
        CursorShape::HSplit => &["col-resize", "sb_h_double_arrow"],
        CursorShape::Help => &["help", "question_arrow"],
    }
}
