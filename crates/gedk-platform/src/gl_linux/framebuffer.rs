use super::context::NativeContext;
use super::{Context, Error, Result};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Origin {
    TopLeft,
    BottomLeft,
}

/// One DMA-BUF plane. FD ownership moves with the descriptor; dropping it closes
/// the FD. Stride and offset are byte units, as used by linux-dmabuf and DRI3.
#[derive(Debug)]
pub struct DmaBufPlane {
    pub fd: OwnedFd,
    pub stride: u32,
    pub offset: u32,
}
/// Native handoff metadata. Apply `zwp_linux_buffer_params_v1` Y_INVERT when
/// origin is BottomLeft. DRI3 consumers must account for the origin themselves,
/// or request the top-down SHM fallback. Wait for compositor/Present release
/// before rendering into the source framebuffer again. Export synchronizes GL
/// completion; this descriptor does not require explicit fence support.
#[derive(Debug)]
pub struct DmaBuf {
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: Vec<DmaBufPlane>,
    pub origin: Origin,
}
/// Top-down, premultiplied BGRA bytes in a CLOEXEC memfd. On little-endian Linux
/// this is DRM_FORMAT_ARGB8888, wl_shm ARGB8888 (wire enum 0), and X11 depth-32
/// ZPixmap data. `len` bounds the pool and stride bounds each row.
#[derive(Debug)]
pub struct Shm {
    pub fd: OwnedFd,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub len: usize,
    pub fourcc: u32,
    pub origin: Origin,
}
#[derive(Debug)]
pub enum Export {
    DmaBuf(DmaBuf),
    Shm(Shm),
}

unsafe extern "C" {
    fn memfd_create(name: *const c_char, flags: u32) -> c_int;
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
}

pub(super) struct Gl {
    gen_textures: unsafe extern "C" fn(i32, *mut u32),
    delete_textures: unsafe extern "C" fn(i32, *const u32),
    bind_texture: unsafe extern "C" fn(u32, u32),
    tex_parameter: unsafe extern "C" fn(u32, u32, i32),
    tex_image: unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void),
    gen_framebuffers: unsafe extern "C" fn(i32, *mut u32),
    delete_framebuffers: unsafe extern "C" fn(i32, *const u32),
    bind_framebuffer: unsafe extern "C" fn(u32, u32),
    framebuffer_texture: unsafe extern "C" fn(u32, u32, u32, u32, i32),
    check_framebuffer: unsafe extern "C" fn(u32) -> u32,
    viewport: unsafe extern "C" fn(i32, i32, i32, i32),
    clear_color: unsafe extern "C" fn(f32, f32, f32, f32),
    clear: unsafe extern "C" fn(u32),
    pixel_store: unsafe extern "C" fn(u32, i32),
    bind_buffer: unsafe extern "C" fn(u32, u32),
    read_buffer: unsafe extern "C" fn(u32),
    read_pixels: unsafe extern "C" fn(i32, i32, i32, i32, u32, u32, *mut c_void),
    #[cfg(any(feature = "x11", feature = "wayland"))]
    blit_framebuffer: unsafe extern "C" fn(i32, i32, i32, i32, i32, i32, i32, i32, u32, u32),
    #[cfg(any(feature = "x11", feature = "wayland"))]
    is_enabled: unsafe extern "C" fn(u32) -> u8,
    #[cfg(any(feature = "x11", feature = "wayland"))]
    enable: unsafe extern "C" fn(u32),
    #[cfg(any(feature = "x11", feature = "wayland"))]
    disable: unsafe extern "C" fn(u32),
    finish: unsafe extern "C" fn(),
    get_error: unsafe extern "C" fn() -> u32,
    get_integer: unsafe extern "C" fn(u32, *mut i32),
}

// All instantiations are native function pointers, resolved by their EGL names.
unsafe fn function<T: Copy>(ctx: &NativeContext, name: &str) -> Result<T> {
    let pointer = ctx.get_proc_address(name);
    if pointer.is_null() {
        Err(Error(-20))
    } else {
        Ok(unsafe { std::mem::transmute_copy(&pointer) })
    }
}
impl Gl {
    pub(super) fn load(ctx: &NativeContext) -> Result<Self> {
        unsafe {
            Ok(Self {
                gen_textures: function(ctx, "glGenTextures")?,
                delete_textures: function(ctx, "glDeleteTextures")?,
                bind_texture: function(ctx, "glBindTexture")?,
                tex_parameter: function(ctx, "glTexParameteri")?,
                tex_image: function(ctx, "glTexImage2D")?,
                gen_framebuffers: function(ctx, "glGenFramebuffers")?,
                delete_framebuffers: function(ctx, "glDeleteFramebuffers")?,
                bind_framebuffer: function(ctx, "glBindFramebuffer")?,
                framebuffer_texture: function(ctx, "glFramebufferTexture2D")?,
                check_framebuffer: function(ctx, "glCheckFramebufferStatus")?,
                viewport: function(ctx, "glViewport")?,
                clear_color: function(ctx, "glClearColor")?,
                clear: function(ctx, "glClear")?,
                pixel_store: function(ctx, "glPixelStorei")?,
                bind_buffer: function(ctx, "glBindBuffer")?,
                read_buffer: function(ctx, "glReadBuffer")?,
                read_pixels: function(ctx, "glReadPixels")?,
                #[cfg(any(feature = "x11", feature = "wayland"))]
                blit_framebuffer: function(ctx, "glBlitFramebuffer")?,
                #[cfg(any(feature = "x11", feature = "wayland"))]
                is_enabled: function(ctx, "glIsEnabled")?,
                #[cfg(any(feature = "x11", feature = "wayland"))]
                enable: function(ctx, "glEnable")?,
                #[cfg(any(feature = "x11", feature = "wayland"))]
                disable: function(ctx, "glDisable")?,
                finish: function(ctx, "glFinish")?,
                get_error: function(ctx, "glGetError")?,
                get_integer: function(ctx, "glGetIntegerv")?,
            })
        }
    }
}

type Image = *mut c_void;
pub(super) struct DmaBufFns {
    create: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void, *const i32) -> Image,
    destroy: unsafe extern "C" fn(*mut c_void, Image) -> u32,
    query: unsafe extern "C" fn(*mut c_void, Image, *mut i32, *mut i32, *mut u64) -> u32,
    export: unsafe extern "C" fn(*mut c_void, Image, *mut i32, *mut i32, *mut i32) -> u32,
}
impl DmaBufFns {
    pub(super) fn load(ctx: &NativeContext) -> Option<Self> {
        unsafe {
            let query_string: unsafe extern "C" fn(*mut c_void, i32) -> *const c_char =
                function(ctx, "eglQueryString").ok()?;
            let extensions = query_string(ctx.display, 0x3055);
            if extensions.is_null()
                || !CStr::from_ptr(extensions)
                    .to_bytes()
                    .split(|b| *b == b' ')
                    .any(|s| s == b"EGL_MESA_image_dma_buf_export")
            {
                return None;
            }
            Some(Self {
                create: function(ctx, "eglCreateImageKHR").ok()?,
                destroy: function(ctx, "eglDestroyImageKHR").ok()?,
                query: function(ctx, "eglExportDMABUFImageQueryMESA").ok()?,
                export: function(ctx, "eglExportDMABUFImageMESA").ok()?,
            })
        }
    }
}

/// Owns an RGBA8 texture, framebuffer, and a clone of its native context.
/// Operations bind this framebuffer and leave it current for a scene renderer.
pub struct Framebuffer {
    ctx: Context,
    texture: u32,
    framebuffer: u32,
    width: u32,
    height: u32,
}
impl Framebuffer {
    pub fn new(ctx: &Context, width: u32, height: u32) -> Result<Self> {
        if width == 0
            || height == 0
            || width > i32::MAX as u32
            || height > i32::MAX as u32
            || width.checked_mul(4).is_none()
            || (width as usize)
                .checked_mul(height as usize)
                .and_then(|s| s.checked_mul(4))
                .is_none_or(|s| s > isize::MAX as usize)
        {
            return Err(Error(-21));
        }
        ctx.make_current()?;
        let gl = ctx.gl();
        let mut max_size = 0;
        unsafe {
            (gl.get_integer)(0x0D33, &mut max_size);
        }
        if width > max_size as u32 || height > max_size as u32 {
            return Err(Error(-21));
        }
        let mut frame = Self {
            ctx: ctx.clone(),
            width,
            height,
            texture: 0,
            framebuffer: 0,
        };
        unsafe {
            (frame.ctx.gl().gen_textures)(1, &mut frame.texture);
            (frame.ctx.gl().bind_texture)(0x0DE1, frame.texture);
            (frame.ctx.gl().tex_parameter)(0x0DE1, 0x2801, 0x2600);
            (frame.ctx.gl().tex_parameter)(0x0DE1, 0x2800, 0x2600);
            (frame.ctx.gl().bind_buffer)(0x88EC, 0); // No pixel-unpack buffer.
            (frame.ctx.gl().tex_image)(
                0x0DE1,
                0,
                0x8058,
                width as i32,
                height as i32,
                0,
                0x1908,
                0x1401,
                std::ptr::null(),
            );
            (frame.ctx.gl().gen_framebuffers)(1, &mut frame.framebuffer);
            (frame.ctx.gl().bind_framebuffer)(0x8D40, frame.framebuffer);
            (frame.ctx.gl().framebuffer_texture)(0x8D40, 0x8CE0, 0x0DE1, frame.texture, 0);
            if frame.texture == 0
                || frame.framebuffer == 0
                || (frame.ctx.gl().check_framebuffer)(0x8D40) != 0x8CD5
                || (frame.ctx.gl().get_error)() != 0
            {
                return Err(Error(-22));
            }
        }
        Ok(frame)
    }
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    /// Returns the OpenGL framebuffer object ID.
    pub fn id(&self) -> u32 {
        self.framebuffer
    }
    pub fn bind(&self) -> Result<()> {
        self.ctx.make_current()?;
        self.bind_on_current()
    }
    pub(crate) fn bind_on_current(&self) -> Result<()> {
        unsafe {
            (self.ctx.gl().bind_framebuffer)(0x8D40, self.framebuffer);
            (self.ctx.gl().viewport)(0, 0, self.width as i32, self.height as i32);
        }
        Ok(())
    }
    /// Blits this framebuffer into `dst` with a vertical Y-flip on the GPU so
    /// top-left consumers (X11 DRI3/Present, or Wayland compositors that reject
    /// `zwp_linux_buffer_params_v1::Flags::YInvert`) receive upright pixels.
    #[cfg(any(feature = "x11", feature = "wayland"))]
    pub(crate) fn blit_flip_y_to(&self, dst: &Framebuffer) -> Result<()> {
        if self.width != dst.width || self.height != dst.height {
            return Err(Error(-21));
        }
        self.ctx.make_current()?;
        unsafe {
            let gl = self.ctx.gl();
            let scissor_was_enabled = (gl.is_enabled)(0x0C11) != 0; // GL_SCISSOR_TEST
            if scissor_was_enabled {
                (gl.disable)(0x0C11);
            }
            (gl.bind_framebuffer)(0x8CA8, self.framebuffer); // GL_READ_FRAMEBUFFER
            (gl.bind_framebuffer)(0x8CA9, dst.framebuffer); // GL_DRAW_FRAMEBUFFER
            (gl.blit_framebuffer)(
                0,
                0,
                self.width as i32,
                self.height as i32,
                0,
                self.height as i32,
                self.width as i32,
                0,
                0x4000, // GL_COLOR_BUFFER_BIT
                0x2600, // GL_NEAREST
            );
            (gl.bind_framebuffer)(0x8D40, self.framebuffer);
            if scissor_was_enabled {
                (gl.enable)(0x0C11);
            }
            if (gl.get_error)() != 0 {
                return Err(Error(-23));
            }
        }
        Ok(())
    }
    /// Ensures all queued GL rendering into this context has completed before a
    /// cached DMA-BUF `wl_buffer` is re-attached and committed to a Wayland compositor.
    #[cfg(feature = "wayland")]
    pub(crate) fn finish(&self) -> Result<()> {
        self.ctx.make_current()?;
        unsafe {
            (self.ctx.gl().finish)();
        }
        Ok(())
    }
    /// Clears in premultiplied RGBA, matching the scene renderer's convention.
    pub fn clear(&self, color: [f32; 4]) -> Result<()> {
        self.bind()?;
        unsafe {
            (self.ctx.gl().clear_color)(color[0], color[1], color[2], color[3]);
            (self.ctx.gl().clear)(0x4000);
        }
        Ok(())
    }
    // Native bottom-up readback; callers choose row order and channel format.
    fn read_pixels(&self, format: u32) -> Result<Vec<u8>> {
        self.bind()?;
        let stride = self.width as usize * 4;
        let mut pixels = vec![0; stride * self.height as usize];
        unsafe {
            (self.ctx.gl().finish)();
            (self.ctx.gl().bind_buffer)(0x88EB, 0); // Pixel-pack buffer must not reinterpret our pointer.
            for (key, value) in [(0x0D05, 1), (0x0D02, 0), (0x0D03, 0), (0x0D04, 0)] {
                (self.ctx.gl().pixel_store)(key, value);
            }
            (self.ctx.gl().read_buffer)(0x8CE0);
            (self.ctx.gl().read_pixels)(
                0,
                0,
                self.width as i32,
                self.height as i32,
                format,
                0x1401,
                pixels.as_mut_ptr().cast(),
            );
            if (self.ctx.gl().get_error)() != 0 {
                return Err(Error(-23));
            }
        }
        Ok(pixels)
    }
    /// Tightly packed, top-down premultiplied BGRA8 for X11 ZPixmap / MIT-SHM presentation.
    #[cfg(feature = "x11")]
    pub(crate) fn read_bgra_top_down(&self) -> Result<Vec<u8>> {
        let mut pixels = self.read_pixels_on_current(0x80E1)?;
        let stride = self.width as usize * 4;
        for y in 0..self.height as usize / 2 {
            let (head, tail) = pixels.split_at_mut((self.height as usize - 1 - y) * stride);
            head[y * stride..(y + 1) * stride].swap_with_slice(&mut tail[..stride]);
        }
        Ok(pixels)
    }
    /// Tightly packed, bottom-up premultiplied BGRA8 read into a reusable buffer without reallocation.
    #[cfg(target_os = "freebsd")]
    pub(crate) fn read_bgra_bottom_up_into(&self, dst: &mut Vec<u8>) -> Result<()> {
        self.bind()?;
        let byte_len = self.width as usize * self.height as usize * 4;
        if dst.len() != byte_len {
            dst.resize(byte_len, 0);
        }
        unsafe {
            (self.ctx.gl().bind_buffer)(0x88EB, 0);
            for (key, value) in [(0x0D05, 4), (0x0D02, 0), (0x0D03, 0), (0x0D04, 0)] {
                (self.ctx.gl().pixel_store)(key, value);
            }
            (self.ctx.gl().read_buffer)(0x8CE0);
            (self.ctx.gl().read_pixels)(
                0,
                0,
                self.width as i32,
                self.height as i32,
                0x80E1,
                0x1401,
                dst.as_mut_ptr().cast(),
            );
            if (self.ctx.gl().get_error)() != 0 {
                return Err(Error(-23));
            }
        }
        Ok(())
    }
    #[cfg(feature = "x11")]
    fn read_pixels_on_current(&self, format: u32) -> Result<Vec<u8>> {
        self.bind_on_current()?;
        let stride = self.width as usize * 4;
        let mut pixels = vec![0; stride * self.height as usize];
        unsafe {
            (self.ctx.gl().finish)();
            (self.ctx.gl().bind_buffer)(0x88EB, 0);
            for (key, value) in [(0x0D05, 1), (0x0D02, 0), (0x0D03, 0), (0x0D04, 0)] {
                (self.ctx.gl().pixel_store)(key, value);
            }
            (self.ctx.gl().read_buffer)(0x8CE0);
            (self.ctx.gl().read_pixels)(
                0,
                0,
                self.width as i32,
                self.height as i32,
                format,
                0x1401,
                pixels.as_mut_ptr().cast(),
            );
            if (self.ctx.gl().get_error)() != 0 {
                return Err(Error(-23));
            }
        }
        Ok(pixels)
    }
    /// Tightly packed, top-down premultiplied RGBA8, independent of DMA-BUF support.
    pub fn read_rgba(&self) -> Result<Vec<u8>> {
        let mut pixels = self.read_pixels(0x1908)?;
        let stride = self.width as usize * 4;
        for y in 0..self.height as usize / 2 {
            let (head, tail) = pixels.split_at_mut((self.height as usize - 1 - y) * stride);
            head[y * stride..(y + 1) * stride].swap_with_slice(&mut tail[..stride]);
        }
        Ok(pixels)
    }
    pub fn export_shm(&self) -> Result<Shm> {
        // Desktop Core GL reads BGRA directly. Reverse row order while writing
        // the SHM stream, without swapping channels or rearranging the pixels.
        let pixels = self.read_pixels(0x80E1)?;
        let fd = unsafe { memfd_create(c"gedk-frame".as_ptr(), 1) };
        if fd < 0 {
            return Err(Error(-24));
        }
        let file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        let mut output = std::io::BufWriter::new(file);
        for row in pixels.chunks_exact(self.width as usize * 4).rev() {
            output.write_all(row).map_err(|_| Error(-25))?;
        }
        let file = output.into_inner().map_err(|_| Error(-25))?;
        Ok(Shm {
            fd: file.into(),
            width: self.width,
            height: self.height,
            stride: self.width * 4,
            len: pixels.len(),
            fourcc: 0x34325241,
            origin: Origin::TopLeft,
        })
    }
    /// The caller's advertised format/modifier set decides whether native
    /// export is usable. Rejection, missing extensions, and driver failures all
    /// take the same readback path; origin must also suit the presentation API.
    pub fn export(&self, accepts: impl FnOnce(&DmaBuf) -> bool) -> Result<Export> {
        if let Ok(buffer) = self.export_dmabuf()
            && accepts(&buffer)
        {
            return Ok(Export::DmaBuf(buffer));
        }
        self.export_shm().map(Export::Shm)
    }
    pub fn export_dmabuf(&self) -> Result<DmaBuf> {
        self.bind()?;
        let dma = self.ctx.dma_buf().ok_or(Error(-26))?;
        unsafe {
            let create = dma.create;
            let destroy = dma.destroy;
            let query = dma.query;
            let export = dma.export;
            (self.ctx.gl().finish)();
            let image = create(
                self.ctx.display(),
                self.ctx.native_context(),
                0x30B1,
                self.texture as usize as *mut c_void,
                [0x30D2, 1, 0x3038].as_ptr(),
            );
            if image.is_null() {
                return Err(Error(-27));
            }
            let mut fourcc = 0;
            let mut count = 0;
            // The MESA query writes one modifier per plane, even though all
            // modifiers must be equal (EGL_MESA_image_dma_buf_export v4).
            // https://registry.khronos.org/EGL/extensions/MESA/EGL_MESA_image_dma_buf_export.txt
            let mut modifiers = [0x00ff_ffff_ffff_ffff_u64; 4];
            if query(
                self.ctx.display(),
                image,
                &mut fourcc,
                &mut count,
                modifiers.as_mut_ptr(),
            ) == 0
                || !(1..=4).contains(&count)
            {
                destroy(self.ctx.display(), image);
                return Err(Error(-28));
            }
            let mut fds = [-1; 4];
            let mut strides = [0; 4];
            let mut offsets = [0; 4];
            let ok = export(
                self.ctx.display(),
                image,
                fds.as_mut_ptr(),
                strides.as_mut_ptr(),
                offsets.as_mut_ptr(),
            );
            destroy(self.ctx.display(), image);
            // Own every returned FD before validating any plane, even on error.
            let owned: Vec<_> = fds
                .into_iter()
                .map(|fd| {
                    if fd < 0 {
                        None
                    } else {
                        Some(OwnedFd::from_raw_fd(fd))
                    }
                })
                .collect();
            if ok == 0 {
                return Err(Error(-29));
            }
            let mut planes: Vec<DmaBufPlane> = Vec::new();
            for (i, fd) in owned.into_iter().take(count as usize).enumerate() {
                // A -1 secondary slot shares the first plane's allocation.
                // Give each protocol plane its own owned, CLOEXEC duplicate.
                let fd = match fd {
                    Some(fd) => fd,
                    None => planes
                        .first()
                        .ok_or(Error(-30))?
                        .fd
                        .try_clone()
                        .map_err(|_| Error(-30))?,
                };
                if strides[i] <= 0 || offsets[i] < 0 || fcntl(fd.as_raw_fd(), 2, 1) < 0 {
                    return Err(Error(-31));
                }
                planes.push(DmaBufPlane {
                    fd,
                    stride: strides[i] as u32,
                    offset: offsets[i] as u32,
                });
            }
            Ok(DmaBuf {
                width: self.width,
                height: self.height,
                fourcc: fourcc as u32,
                modifier: modifiers[0],
                planes,
                origin: Origin::BottomLeft,
            })
        }
    }
}
impl Drop for Framebuffer {
    fn drop(&mut self) {
        if self.ctx.make_current().is_ok() {
            unsafe {
                (self.ctx.gl().delete_framebuffers)(1, &self.framebuffer);
                (self.ctx.gl().delete_textures)(1, &self.texture);
            }
        }
    }
}

#[cfg(all(test, any(feature = "x11", feature = "wayland")))]
mod tests {
    use super::*;

    #[test]
    fn blit_flip_y_to_flips_full_framebuffer_even_when_scissor_enabled() {
        let Ok(ctx) = Context::create() else {
            return;
        };
        let src = Framebuffer::new(&ctx, 8, 8).expect("src framebuffer");
        let dst = Framebuffer::new(&ctx, 8, 8).expect("dst framebuffer");

        // Paint bottom half red (OpenGL y = 0..4) and top half blue (OpenGL y = 4..8).
        src.clear([0.0, 0.0, 1.0, 1.0]).expect("clear blue");
        unsafe {
            let scissor: unsafe extern "C" fn(i32, i32, i32, i32) =
                std::mem::transmute_copy(&ctx.get_proc_address("glScissor"));
            (ctx.gl().enable)(0x0C11); // GL_SCISSOR_TEST
            scissor(0, 0, 8, 4);
            (ctx.gl().clear_color)(1.0, 0.0, 0.0, 1.0);
            (ctx.gl().clear)(0x4000);
            // Shrink scissor to 1x1 before blitting; blit_flip_y_to must ignore and restore it.
            scissor(0, 0, 1, 1);
        }

        src.blit_flip_y_to(&dst).expect("blit flip y");
        assert_ne!(
            unsafe { (ctx.gl().is_enabled)(0x0C11) },
            0,
            "GL_SCISSOR_TEST must be restored after blit_flip_y_to"
        );
        unsafe {
            (ctx.gl().disable)(0x0C11);
        }

        // In raw bottom-up memory of `dst`, OpenGL row 0 now holds what was top-most in `src` (blue),
        // and OpenGL row 7 holds what was bottom-most in `src` (red).
        let raw_dst = dst.read_pixels(0x1908).expect("read raw dst");
        let stride = 8 * 4;
        assert_eq!(&raw_dst[0..4], &[0, 0, 255, 255], "row 0 should be blue");
        assert_eq!(
            &raw_dst[7 * stride..7 * stride + 4],
            &[255, 0, 0, 255],
            "row 7 should be red"
        );
    }
}
