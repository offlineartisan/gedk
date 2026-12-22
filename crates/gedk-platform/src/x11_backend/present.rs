//! Pure-Rust X11 OpenGL 3.3 Core presentation backed by `crate::gl_linux`.
//!
//! Uses a shared surfaceless/device `gl_linux::Context`, per-window 1x1 EGL pbuffer surfaces
//! (so `EGL_DRAW` / `EGL_READ` surface identity and restore semantics remain exact), offscreen
//! `gl_linux::Framebuffer` targets, and tiered presentation:
//! 1. DRI3 (`pixmap_from_buffers`) + Present (`present_pixmap`) with GPU Y-flip blit when supported.
//! 2. MIT-SHM v1.2 (`shm_attach_fd` + `shm_put_image`) via CLOEXEC memfd when supported.
//! 3. Core X11 `put_image` (ZPixmap 32bpp BGRA, chunked to `maximum_request_bytes`) everywhere else.

use crate::gl_linux::{Context, Framebuffer, PbufferSurface};
use crate::{PlatformError, Result};
use std::collections::HashMap;
use std::ffi::c_void;
use x11rb::connection::Connection;
use x11rb::protocol::dri3::ConnectionExt as _;
use x11rb::protocol::present::{self, ConnectionExt as _};
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xproto::{
    ConnectionExt as _, CreateGCAux, Gcontext, ImageFormat, Pixmap, Window,
};
use x11rb::utils::RawFdContainer;

pub(super) struct Presenter {
    gl: std::result::Result<Context, i32>,
    dri3_usable: bool,
    dri3_probed: bool,
    shm_fd_usable: bool,
    shm_probed: bool,
    bpp_by_depth: HashMap<u8, u8>,
}

pub(super) struct WindowSurface {
    pbuffer: Option<PbufferSurface>,
    fb: Framebuffer,
    present_fb: Option<Framebuffer>,
    gc: Gcontext,
    serial: u32,
    pending_pixmaps: Vec<Pixmap>,
}

impl Presenter {
    pub fn new<C: Connection>(conn: &C) -> Self {
        let gl = Context::create().map_err(|e| e.0);

        let dri3_ok = conn
            .dri3_query_version(1, 2)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|v| v.major_version > 1 || (v.major_version == 1 && v.minor_version >= 2));
        let present_ok = conn
            .present_query_version(1, 0)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|v| v.major_version >= 1);
        let shm_fd_ok = conn
            .shm_query_version()
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|v| v.major_version > 1 || (v.major_version == 1 && v.minor_version >= 2));

        let mut bpp_by_depth = HashMap::new();
        for fmt in &conn.setup().pixmap_formats {
            bpp_by_depth.insert(fmt.depth, fmt.bits_per_pixel);
        }

        Self {
            gl,
            dri3_usable: dri3_ok && present_ok,
            dri3_probed: false,
            shm_fd_usable: shm_fd_ok,
            shm_probed: false,
            bpp_by_depth,
        }
    }

    pub fn context(&self) -> Result<&Context> {
        self.gl
            .as_ref()
            .map_err(|&code| PlatformError::EglError(code))
    }

    pub fn get_proc_address(&self, name: &str) -> *const c_void {
        match &self.gl {
            Ok(ctx) => ctx.get_proc_address(name),
            Err(_) => std::ptr::null(),
        }
    }

    pub fn create_surface<C: Connection>(
        &self,
        conn: &C,
        xwin: Window,
        width: u32,
        height: u32,
    ) -> Result<WindowSurface> {
        let ctx = self.context()?;
        let w = width.max(1);
        let h = height.max(1);
        let pbuffer = ctx
            .create_pbuffer_surface()
            .map_err(|e| PlatformError::EglError(e.0))?;
        let fb = Framebuffer::new(ctx, w, h).map_err(|e| PlatformError::EglError(e.0))?;
        let gc = conn
            .generate_id()
            .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?;
        conn.create_gc(gc, xwin, &CreateGCAux::new().graphics_exposures(0))
            .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?;
        Ok(WindowSurface {
            pbuffer,
            fb,
            present_fb: None,
            gc,
            serial: 0,
            pending_pixmaps: Vec::new(),
        })
    }

    pub fn destroy_surface<C: Connection>(&self, conn: &C, surface: &mut WindowSurface) {
        for pixmap in surface.pending_pixmaps.drain(..) {
            let _ = conn.free_pixmap(pixmap);
        }
        let _ = conn.free_gc(surface.gc);
    }

    pub fn make_current(&self, surface: &mut WindowSurface, width: u32, height: u32) -> Result<()> {
        let ctx = self.context()?;
        let target = (width.max(1), height.max(1));
        if surface.fb.size() != target {
            surface.fb = Framebuffer::new(ctx, target.0, target.1)
                .map_err(|e| PlatformError::EglError(e.0))?;
            surface.present_fb = None;
        }
        let raw_surface = surface
            .pbuffer
            .as_ref()
            .map_or(std::ptr::null_mut(), PbufferSurface::raw);
        ctx.make_current_with_surface(raw_surface)
            .map_err(|e| PlatformError::EglError(e.0))?;
        surface
            .fb
            .bind_on_current()
            .map_err(|e| PlatformError::EglError(e.0))
    }

    pub fn framebuffer_id(surface: &WindowSurface) -> u32 {
        surface.fb.id()
    }

    pub fn present<C: Connection>(
        &mut self,
        conn: &C,
        xwin: Window,
        depth: u8,
        surface: &mut WindowSurface,
        vsync: bool,
    ) -> Result<()> {
        let ctx = self.context()?.clone();
        let (w, h) = surface.fb.size();
        if w == 0 || h == 0 {
            return Ok(());
        }
        let bpp = self.bpp_by_depth.get(&depth).copied().unwrap_or(32);

        // Bind window surface/FBO first so readback/blit targets the right FBO.
        let raw_surface = surface
            .pbuffer
            .as_ref()
            .map_or(std::ptr::null_mut(), PbufferSurface::raw);
        ctx.make_current_with_surface(raw_surface)
            .map_err(|e| PlatformError::EglError(e.0))?;
        surface
            .fb
            .bind_on_current()
            .map_err(|e| PlatformError::EglError(e.0))?;

        let mut presented = false;

        // Tier 1: DRI3 DMA-BUF + Present (zero CPU pixel readback).
        if self.dri3_usable
            && matches!(depth, 24 | 32)
            && bpp == 32
            && w <= u16::MAX as u32
            && h <= u16::MAX as u32
        {
            if self.try_present_dri3(conn, &ctx, xwin, depth, surface, vsync) {
                presented = true;
            }
            // Restore window pbuffer + FBO binding after DMA-BUF export.
            let _ = ctx.make_current_with_surface(raw_surface);
            let _ = surface.fb.bind_on_current();
        }

        // Tier 2: MIT-SHM v1.2 memfd (`shm_attach_fd` + `shm_put_image`).
        if !presented
            && self.shm_fd_usable
            && bpp == 32
            && w <= u16::MAX as u32
            && h <= u16::MAX as u32
        {
            if self.try_present_shm(conn, xwin, depth, surface) {
                presented = true;
            }
            let _ = ctx.make_current_with_surface(raw_surface);
            let _ = surface.fb.bind_on_current();
        }

        // Tier 3: Core X11 `put_image` (works universally on Xorg, Xwayland, Xvfb, TCP).
        if !presented {
            self.present_put_image(conn, xwin, depth, bpp, surface)?;
        }

        let _ = conn.flush();
        Ok(())
    }

    fn try_present_dri3<C: Connection>(
        &mut self,
        conn: &C,
        ctx: &Context,
        xwin: Window,
        depth: u8,
        surface: &mut WindowSurface,
        vsync: bool,
    ) -> bool {
        let (w, h) = surface.fb.size();
        if surface.present_fb.as_ref().map(Framebuffer::size) != Some((w, h)) {
            let Ok(pfb) = Framebuffer::new(ctx, w, h) else {
                return false;
            };
            surface.present_fb = Some(pfb);
        }
        let Some(pfb) = surface.present_fb.as_ref() else {
            return false;
        };
        if surface.fb.blit_flip_y_to(pfb).is_err() {
            return false;
        }
        let Ok(dmabuf) = pfb.export_dmabuf() else {
            self.dri3_usable = false;
            return false;
        };
        if dmabuf.planes.is_empty() || dmabuf.planes.len() > 4 {
            self.dri3_usable = false;
            return false;
        }
        let Ok(pixmap) = conn.generate_id() else {
            return false;
        };
        let mut strides = [0u32; 4];
        let mut offsets = [0u32; 4];
        let mut fds: Vec<RawFdContainer> = Vec::with_capacity(dmabuf.planes.len());
        for (i, plane) in dmabuf.planes.into_iter().enumerate() {
            strides[i] = plane.stride;
            offsets[i] = plane.offset;
            fds.push(plane.fd);
        }
        let cookie = match conn.dri3_pixmap_from_buffers(
            pixmap,
            xwin,
            w as u16,
            h as u16,
            strides[0],
            offsets[0],
            strides[1],
            offsets[1],
            strides[2],
            offsets[2],
            strides[3],
            offsets[3],
            depth,
            32,
            dmabuf.modifier,
            fds,
        ) {
            Ok(c) => c,
            Err(_) => {
                self.dri3_usable = false;
                return false;
            }
        };
        // On first DRI3 attempt, verify synchronously that the server accepted the modifier.
        if !self.dri3_probed {
            self.dri3_probed = true;
            if cookie.check().is_err() {
                let _ = conn.free_pixmap(pixmap);
                self.dri3_usable = false;
                return false;
            }
        }
        surface.serial = surface.serial.wrapping_add(1);
        let options = if vsync {
            u32::from(present::Option::NONE)
        } else {
            u32::from(present::Option::ASYNC)
        };
        let pres = conn.present_pixmap(
            xwin,
            pixmap,
            surface.serial,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            options,
            0,
            0,
            0,
            &[],
        );
        if pres.is_err() {
            let _ = conn.free_pixmap(pixmap);
            self.dri3_usable = false;
            return false;
        }
        // Keep the most recent pixmap alive until the next frame so the compositor has read it.
        while surface.pending_pixmaps.len() >= 2 {
            let old = surface.pending_pixmaps.remove(0);
            let _ = conn.free_pixmap(old);
        }
        surface.pending_pixmaps.push(pixmap);
        true
    }

    fn try_present_shm<C: Connection>(
        &mut self,
        conn: &C,
        xwin: Window,
        depth: u8,
        surface: &mut WindowSurface,
    ) -> bool {
        let Ok(shm) = surface.fb.export_shm() else {
            return false;
        };
        let Ok(seg) = conn.generate_id() else {
            return false;
        };
        let attach = match conn.shm_attach_fd(seg, shm.fd, true) {
            Ok(c) => c,
            Err(_) => {
                self.shm_fd_usable = false;
                return false;
            }
        };
        if !self.shm_probed {
            self.shm_probed = true;
            if attach.check().is_err() {
                self.shm_fd_usable = false;
                return false;
            }
        }
        let w = shm.width as u16;
        let h = shm.height as u16;
        let put = conn.shm_put_image(
            xwin,
            surface.gc,
            w,
            h,
            0,
            0,
            w,
            h,
            0,
            0,
            depth,
            ImageFormat::Z_PIXMAP.into(),
            false,
            seg,
            0,
        );
        let _ = conn.shm_detach(seg);
        if put.is_err() {
            self.shm_fd_usable = false;
            return false;
        }
        true
    }

    fn present_put_image<C: Connection>(
        &self,
        conn: &C,
        xwin: Window,
        depth: u8,
        bpp: u8,
        surface: &WindowSurface,
    ) -> Result<()> {
        let (w, h) = surface.fb.size();
        let bgra = surface
            .fb
            .read_bgra_top_down()
            .map_err(|e| PlatformError::EglError(e.0))?;
        let (bytes_per_pixel, pixel_data): (usize, Vec<u8>) = if bpp == 24 {
            let mut rgb = Vec::with_capacity((w * h * 3) as usize);
            for px in bgra.as_chunks::<4>().0 {
                rgb.extend_from_slice(&px[0..3]);
            }
            (3, rgb)
        } else {
            (4, bgra)
        };
        let row_bytes = w as usize * bytes_per_pixel;
        if row_bytes == 0 {
            return Ok(());
        }
        // Leave generous headroom for the PutImage request header (24 bytes).
        let max_bytes = conn
            .maximum_request_bytes()
            .saturating_sub(64)
            .max(row_bytes);
        let max_rows = (max_bytes / row_bytes).max(1).min(h as usize);
        let mut y = 0usize;
        while y < h as usize {
            let rows = (h as usize - y).min(max_rows);
            let start = y * row_bytes;
            let end = (y + rows) * row_bytes;
            let _ = conn.put_image(
                ImageFormat::Z_PIXMAP,
                xwin,
                surface.gc,
                w.min(u16::MAX as u32) as u16,
                rows as u16,
                0,
                y.min(i16::MAX as usize) as i16,
                0,
                depth,
                &pixel_data[start..end],
            );
            y += rows;
        }
        Ok(())
    }
}
