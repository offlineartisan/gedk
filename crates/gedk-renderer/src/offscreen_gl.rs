//! Self-contained headless OpenGL 3.3 Core offscreen FBO renderer using `SceneGlState`.
//!
//! Creates a standalone CGL context on macOS, WGL on Windows, or surfaceless/pbuffer EGL on Linux (independent of `PlatformApp`'s
//! process-global `Once` lifecycle) so headless tests and benchmarks execute the exact
//! same GPU shaders, single-VBO `glBufferSubData`, `BaseInstance`, and dirty-rect atlas upload
//! pipeline as live windows.

use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_void};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gedk_platform::error::{PlatformError, Result};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use gedk_platform::offscreen_context::HostGlContextGuard as HostContext;
use gedk_platform::offscreen_context::OffscreenGlContext as OffscreenContext;
pub use gedk_platform::render::{CompletedGpuFrameStats, PixelOrigin};
use gedk_platform::render::{FrameRenderStats, ImageStore, RenderBackendKind, SceneRenderer};
use gedk_platform::scene::{
    ImageId, MonochromeSource, MonochromeSprite, PolychromeSource, PolychromeSprite, Scene,
};
use gedk_platform::text::{FontId, GlyphFormat, TextEngine};

use crate::glyph_atlas::{AllocationOutcome, AtlasEntry, AtlasKey, GlyphAtlas};
use crate::scene_gl::{
    ResolvedMonochromeSprite, ResolvedPolychromeSprite, RetainedSceneKey, RgbaImageRegistry,
    SceneBatchEncoder, SceneGlState, SceneSpriteResolver, SceneStream, encode_scene_batches,
    has_gl_extension_with, is_gles_context, resolve_monochrome_glyph, resolve_polychrome_glyph,
};
use crate::windowed::{
    GL_BLEND, GL_COLOR_BUFFER_BIT, GL_FRAMEBUFFER, GL_ONE, GL_ONE_MINUS_SRC_ALPHA,
    GL_PACK_ALIGNMENT, GL_RGBA, GL_SRC_ALPHA, GL_UNSIGNED_BYTE, GL_VERSION, GLenum, GLint, GLsizei,
    GLuint, GlFns,
};

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
use gedk_platform::gl_linux::Framebuffer as OffscreenFramebuffer;
#[cfg(any(target_os = "windows", target_os = "macos"))]
struct OffscreenFramebuffer {
    fbo: GLuint,
    color_tex: GLuint,
    size: (u32, u32),
}
#[cfg(any(target_os = "windows", target_os = "macos"))]
impl OffscreenFramebuffer {
    fn new(gl: &GlFns, width: u32, height: u32) -> Result<Self> {
        const GL_TEXTURE_2D: GLenum = 0x0DE1;
        const GL_RGBA8: GLint = 0x8058;
        const GL_TEXTURE_MIN_FILTER: GLenum = 0x2801;
        const GL_TEXTURE_MAG_FILTER: GLenum = 0x2800;
        const GL_LINEAR: GLint = 0x2601;
        const GL_COLOR_ATTACHMENT0: GLenum = 0x8CE0;
        const GL_FRAMEBUFFER_COMPLETE: GLenum = 0x8CD5;
        let mut fbo = 0;
        let mut color_tex = 0;
        unsafe {
            (gl.glGenFramebuffers)(1, &mut fbo);
            (gl.glBindFramebuffer)(GL_FRAMEBUFFER, fbo);
            (gl.glGenTextures)(1, &mut color_tex);
            (gl.glBindTexture)(GL_TEXTURE_2D, color_tex);
            (gl.glTexImage2D)(
                GL_TEXTURE_2D,
                0,
                GL_RGBA8,
                width as GLsizei,
                height as GLsizei,
                0,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                std::ptr::null(),
            );
            (gl.glTexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            (gl.glTexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            (gl.glFramebufferTexture2D)(
                GL_FRAMEBUFFER,
                GL_COLOR_ATTACHMENT0,
                GL_TEXTURE_2D,
                color_tex,
                0,
            );
            let status = (gl.glCheckFramebufferStatus)(GL_FRAMEBUFFER);
            if status != GL_FRAMEBUFFER_COMPLETE {
                (gl.glBindFramebuffer)(GL_FRAMEBUFFER, 0);
                (gl.glDeleteTextures)(1, &color_tex);
                (gl.glDeleteFramebuffers)(1, &fbo);
                return Err(PlatformError::EglError(-(status as i32)));
            }
        }
        Ok(Self {
            fbo,
            color_tex,
            size: (width, height),
        })
    }
    fn id(&self) -> GLuint {
        self.fbo
    }
    fn size(&self) -> (u32, u32) {
        self.size
    }
    fn bind(&self, gl: &GlFns) -> Result<()> {
        unsafe { (gl.glBindFramebuffer)(GL_FRAMEBUFFER, self.fbo) };
        Ok(())
    }
    fn destroy(self, gl: &GlFns) {
        unsafe {
            (gl.glBindFramebuffer)(GL_FRAMEBUFFER, 0);
            (gl.glDeleteTextures)(1, &self.color_tex);
            (gl.glDeleteFramebuffers)(1, &self.fbo);
        }
    }
}
/// Square size of the offscreen renderer's glyph atlas image, created on the first text scene.
#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows",
    target_os = "macos"
))]
const OFFSCREEN_GLYPH_ATLAS_SIZE: u32 = 1024;

const GL_BGRA: GLenum = 0x80E1;

#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows",
    target_os = "macos"
))]
const GL_TIME_ELAPSED_EXT: GLenum = 0x88BF;
#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows",
    target_os = "macos"
))]
const GL_GPU_DISJOINT_EXT: GLenum = 0x8FBB;
#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows",
    target_os = "macos"
))]
const GL_QUERY_RESULT: GLenum = 0x8866;
#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows",
    target_os = "macos"
))]
const MAX_PENDING_GPU_STATS: usize = 4096;

#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows",
    target_os = "macos"
))]
#[allow(non_snake_case)]
struct TimerQueryFns {
    glGenQueries: unsafe extern "C" fn(GLsizei, *mut GLuint),
    glDeleteQueries: unsafe extern "C" fn(GLsizei, *const GLuint),
    glBeginQuery: unsafe extern "C" fn(GLenum, GLuint),
    glEndQuery: unsafe extern "C" fn(GLenum),
    glGetQueryObjectui64v: unsafe extern "C" fn(GLuint, GLenum, *mut u64),
    glGetIntegerv: Option<unsafe extern "C" fn(GLenum, *mut GLint)>,
    check_disjoint: bool,
}

#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows",
    target_os = "macos"
))]
impl TimerQueryFns {
    #[allow(clippy::missing_transmute_annotations)]
    fn try_load(mut get_proc: impl FnMut(&str) -> *const c_void, use_gles: bool) -> Option<Self> {
        if use_gles && !has_gl_extension_with(&mut get_proc, "GL_EXT_disjoint_timer_query") {
            return None;
        }
        let mut load_any = |names: &[&str]| -> *const c_void {
            for name in names {
                let p = get_proc(name);
                if !p.is_null() {
                    return p;
                }
            }
            std::ptr::null()
        };
        let gen_q = load_any(&["glGenQueries", "glGenQueriesEXT"]);
        let del = load_any(&["glDeleteQueries", "glDeleteQueriesEXT"]);
        let begin = load_any(&["glBeginQuery", "glBeginQueryEXT"]);
        let end = load_any(&["glEndQuery", "glEndQueryEXT"]);
        let get64 = load_any(&["glGetQueryObjectui64vEXT", "glGetQueryObjectui64v"]);
        let get_iv = get_proc("glGetIntegerv");
        if gen_q.is_null() || del.is_null() || begin.is_null() || end.is_null() || get64.is_null() {
            return None;
        }
        unsafe {
            Some(Self {
                glGenQueries: std::mem::transmute(gen_q),
                glDeleteQueries: std::mem::transmute(del),
                glBeginQuery: std::mem::transmute(begin),
                glEndQuery: std::mem::transmute(end),
                glGetQueryObjectui64v: std::mem::transmute(get64),
                glGetIntegerv: (!get_iv.is_null()).then(|| std::mem::transmute(get_iv)),
                check_disjoint: use_gles,
            })
        }
    }

    fn take_disjoint_flag(&self) -> bool {
        if !self.check_disjoint {
            return false;
        }
        let Some(get_iv) = self.glGetIntegerv else {
            return false;
        };
        let mut disjoint: GLint = 0;
        unsafe { get_iv(GL_GPU_DISJOINT_EXT, &mut disjoint) };
        disjoint != 0
    }
}

#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows",
    target_os = "macos"
))]
struct PendingGpuFrame {
    query: Option<GLuint>,
    cpu_completion_time: Option<Duration>,
    render: FrameRenderStats,
}

#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows",
    target_os = "macos"
))]
struct TargetPassViewport {
    logical: (f32, f32),
    physical: (f32, f32),
    scale_factor: f32,
}

#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows",
    target_os = "macos"
))]
/// Independent offscreen GPU renderer using the same batches and shaders as `Renderer2D`.
pub struct OffscreenGlRenderer {
    ctx: OffscreenContext,
    gl: GlFns,
    use_gles: bool,
    timer_queries: Option<TimerQueryFns>,
    gpu_timing_enabled: bool,
    pending_gpu_frames: VecDeque<PendingGpuFrame>,
    free_queries: Vec<GLuint>,
    scene_gl: SceneGlState,
    // Most recently bound target last, including for DMA-BUF export.
    framebuffers: Vec<OffscreenFramebuffer>,
    bound_fbo: GLuint,
    cached_viewport: Option<(u32, u32)>,
    cached_clear_color: Option<[f32; 4]>,
    blend_enabled: bool,
    scene_encoder: SceneBatchEncoder,
    rgba_images: RgbaImageRegistry,
    glyph_atlas: GlyphAtlas,
    glyph_atlas_image: Option<ImageId>,
}

#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows",
    target_os = "macos"
))]
impl OffscreenGlRenderer {
    /// Exports the most recently rendered framebuffer for a window-system
    /// presenter. DMA-BUF is used only when its format, modifier and origin are
    /// accepted; otherwise a top-down premultiplied BGRA SHM memfd is returned.
    /// Wait for the consumer's buffer release before drawing the next frame
    /// when using DMA-BUF. No framebuffer exists until the first rendered scene.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    pub fn export_frame(
        &self,
        accepts: impl FnOnce(&gedk_platform::gl_linux::DmaBuf) -> bool,
    ) -> Result<gedk_platform::gl_linux::Export> {
        Ok(self
            .framebuffers
            .last()
            .ok_or(PlatformError::EglError(-21))?
            .export(accepts)?)
    }

    /// Initializes an independent offscreen OpenGL Core context and FBO renderer.
    /// On macOS and Windows, rendering and destruction restore the caller's current context.
    pub fn new() -> Result<Self> {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let _host_context = HostContext::save();
        let ctx = OffscreenContext::create()?;
        let gl = GlFns::load_with(|name| ctx.get_proc_address(name))?;

        let gl_version = {
            let p = ctx.get_proc_address("glGetString");
            if p.is_null() {
                None
            } else {
                let gl_get_string: unsafe extern "C" fn(GLenum) -> *const c_char =
                    unsafe { std::mem::transmute(p) };
                let s = unsafe { gl_get_string(GL_VERSION) };
                if s.is_null() {
                    None
                } else {
                    Some(unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned())
                }
            }
        };

        let use_gles = is_gles_context(gl_version.as_deref());
        let timer_queries = TimerQueryFns::try_load(|name| ctx.get_proc_address(name), use_gles);

        let mut scene_gl = SceneGlState::initialize_with_loader(&gl, gl_version.as_deref(), |name| {
            ctx.get_proc_address(name)
        })?;
        scene_gl.set_gl_state_owned(true);

        Ok(Self {
            ctx,
            gl,
            use_gles,
            timer_queries,
            gpu_timing_enabled: false,
            pending_gpu_frames: VecDeque::new(),
            free_queries: Vec::new(),
            scene_gl,
            framebuffers: Vec::new(),
            bound_fbo: 0,
            cached_viewport: None,
            cached_clear_color: None,
            blend_enabled: false,
            scene_encoder: SceneBatchEncoder::default(),
            rgba_images: RgbaImageRegistry::new(),
            glyph_atlas: GlyphAtlas::new(OFFSCREEN_GLYPH_ATLAS_SIZE),
            glyph_atlas_image: None,
        })
    }

    /// Explicitly enables or disables per-frame GPU timer queries and bounded FIFO stats
    /// collection (disabled by default so callers that never drain `take_gpu_stats` pay zero
    /// query allocation overhead).
    pub fn set_gpu_timing_enabled(&mut self, enabled: bool) -> Result<()> {
        if self.gpu_timing_enabled == enabled {
            return Ok(());
        }
        self.gpu_timing_enabled = enabled;
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let _host_context = HostContext::save();
        self.ctx.make_current()?;
        if enabled {
            if let Some(tq) = self.timer_queries.as_ref() {
                let _ = tq.take_disjoint_flag();
            }
        } else {
            self.clear_pending_gpu_frames();
        }
        Ok(())
    }

    fn clear_pending_gpu_frames(&mut self) {
        if let Some(tq) = self.timer_queries.as_ref() {
            for pending in self.pending_gpu_frames.drain(..) {
                if let Some(q) = pending.query {
                    unsafe { (tq.glDeleteQueries)(1, &q) };
                }
            }
            for q in self.free_queries.drain(..) {
                unsafe { (tq.glDeleteQueries)(1, &q) };
            }
        } else {
            self.pending_gpu_frames.clear();
            self.free_queries.clear();
        }
    }

    /// Registers an empty `width x height` GPU RGBA8 texture cleared lazily on first use.
    pub fn register_empty_rgba_image(&mut self, width: u32, height: u32) -> Result<ImageId> {
        self.rgba_images.register_empty_rgba_image(width, height)
    }

    /// Registers a full tightly packed RGBA8 image.
    pub fn register_rgba_image(
        &mut self,
        width: u32,
        height: u32,
        rgba_pixels: &[u8],
    ) -> Result<ImageId> {
        self.rgba_images
            .register_rgba_image(width, height, rgba_pixels)
    }

    /// Registers or replaces a full tightly packed RGBA8 image under an explicit [`ImageId`].
    pub fn register_rgba_image_with_id(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba_pixels: &[u8],
    ) -> Result<()> {
        self.rgba_images
            .register_rgba_image_with_id(id, width, height, rgba_pixels)
    }

    /// Zero-copy variant of [`Self::register_rgba_image_with_id`] sharing an `Arc<[u8]>`.
    pub fn register_rgba_image_arc_with_id(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba_pixels: std::sync::Arc<[u8]>,
    ) -> Result<()> {
        self.rgba_images
            .register_rgba_image_arc_with_id(id, width, height, rgba_pixels)
    }

    /// Zero-copy variant of `update_rgba_image` sharing an `Arc<[u8]>`.
    pub fn update_rgba_image_arc(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba_pixels: std::sync::Arc<[u8]>,
    ) -> Result<()> {
        self.rgba_images
            .update_rgba_image_arc(id, width, height, rgba_pixels)
    }

    /// Returns whether an RGBA8 image is registered under `id`.
    pub fn has_rgba_image(&self, id: ImageId) -> bool {
        self.rgba_images.contains(id)
    }

    /// Unregisters a previously registered RGBA8 image and releases its GL texture if uploaded.
    pub fn unregister_rgba_image(&mut self, id: ImageId) {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let _host_context = HostContext::save();
        if self.ctx.make_current().is_err() {
            return;
        }
        if let Some(mut img) = self.rgba_images.remove(id)
            && let Some(tex) = img.gl_tex.take()
        {
            unsafe { (self.gl.glDeleteTextures)(1, &tex) };
            self.scene_gl.invalidate_gl_state();
        }
    }

    /// Queues a dirty RGBA8 sub-rectangle upload for `id` via `glTexSubImage2D`.
    pub fn update_rgba_image_region(
        &mut self,
        id: ImageId,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        rgba_pixels: &[u8],
    ) -> Result<()> {
        self.rgba_images
            .update_rgba_image_region(id, x, y, width, height, rgba_pixels)
    }

    /// Queues a dirty A8 sub-rectangle upload for `id`, expanding to `[255, 255, 255, alpha]`.
    pub fn update_rgba_image_region_a8(
        &mut self,
        id: ImageId,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        alpha_pixels: &[u8],
    ) -> Result<()> {
        self.rgba_images
            .update_rgba_image_region_a8(id, x, y, width, height, alpha_pixels)
    }

    fn framebuffer_id(&self) -> GLuint {
        self.framebuffers.last().map_or(0, OffscreenFramebuffer::id)
    }

    fn ensure_fbo(&mut self, width: u32, height: u32) -> Result<()> {
        let size = (width.max(1), height.max(1));
        if self.framebuffers.last().map(OffscreenFramebuffer::size) != Some(size) {
            if let Some(i) = self.framebuffers.iter().position(|fb| fb.size() == size) {
                let fb = self.framebuffers.remove(i);
                self.framebuffers.push(fb);
            } else {
                // Keep up to four alternating panel sizes. Bound extra GPU storage
                // during resize, even when a single large target exceeds the budget.
                let pixels = |(w, h): (u32, u32)| u64::from(w) * u64::from(h);
                while !self.framebuffers.is_empty()
                    && (self.framebuffers.len() >= 4
                        || self
                            .framebuffers
                            .iter()
                            .map(|fb| pixels(fb.size()))
                            .sum::<u64>()
                            + pixels(size)
                            > 8 * 1024 * 1024)
                {
                    let old = self.framebuffers.remove(0);
                    if self.bound_fbo == old.id() {
                        self.bound_fbo = 0;
                    }
                    #[cfg(any(target_os = "windows", target_os = "macos"))]
                    old.destroy(&self.gl);
                    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                    drop(old);
                }
                unsafe { (self.gl.glActiveTexture)(crate::windowed::GL_TEXTURE0) };
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                let fb =
                    gedk_platform::gl_linux::Framebuffer::new(self.ctx.as_gl_linux(), size.0, size.1)?;
                #[cfg(any(target_os = "windows", target_os = "macos"))]
                let fb = OffscreenFramebuffer::new(&self.gl, size.0, size.1)?;
                self.bound_fbo = fb.id();
                self.scene_gl.invalidate_gl_state();
                self.framebuffers.push(fb);
            }
        }
        let fb_id = self.framebuffers.last().unwrap().id();
        if self.bound_fbo != fb_id {
            unsafe { (self.gl.glBindFramebuffer)(GL_FRAMEBUFFER, fb_id) };
            self.bound_fbo = fb_id;
        }
        Ok(())
    }

    fn clear_target_pass(
        &mut self,
        w: u32,
        h: u32,
        scale_factor: f32,
        clear_rgba: [f32; 4],
    ) -> TargetPassViewport {
        // Shaders emit straight RGBA `(rgb, a)`. Use premultiplied Porter-Duff Source-Over
        // blending into the FBO (`rgb_dst = rgb_src * a_src + rgb_dst * (1 - a_src)`,
        // `a_dst = a_src + a_dst * (1 - a_src)`) and premultiply the clear color so the FBO holds
        // exact premultiplied RGBA throughout arbitrary translucent stacking.
        let clear_premul = [
            clear_rgba[0] * clear_rgba[3],
            clear_rgba[1] * clear_rgba[3],
            clear_rgba[2] * clear_rgba[3],
            clear_rgba[3],
        ];
        unsafe {
            if self.cached_viewport != Some((w, h)) {
                (self.gl.glViewport)(0, 0, w as GLsizei, h as GLsizei);
                self.cached_viewport = Some((w, h));
            }
            if self.cached_clear_color != Some(clear_premul) {
                (self.gl.glClearColor)(
                    clear_premul[0],
                    clear_premul[1],
                    clear_premul[2],
                    clear_premul[3],
                );
                self.cached_clear_color = Some(clear_premul);
            }
            (self.gl.glClear)(GL_COLOR_BUFFER_BIT);
            if !self.blend_enabled {
                (self.gl.glEnable)(GL_BLEND);
                (self.gl.glBlendFuncSeparate)(
                    GL_SRC_ALPHA,
                    GL_ONE_MINUS_SRC_ALPHA,
                    GL_ONE,
                    GL_ONE_MINUS_SRC_ALPHA,
                );
                self.blend_enabled = true;
            }
        }

        let sf = scale_factor.max(0.25);
        let logical_w = ((w as f32) / sf).max(1.0);
        let logical_h = ((h as f32) / sf).max(1.0);
        TargetPassViewport {
            logical: (logical_w, logical_h),
            physical: (w as f32, h as f32),
            scale_factor: sf,
        }
    }

    fn readback_straight_rgba(&self, w: u32, h: u32) -> Vec<u8> {
        let row_bytes = (w as usize) * 4;
        let mut raw = vec![0u8; row_bytes * (h as usize)];
        unsafe {
            (self.gl.glFinish)();
            (self.gl.glPixelStorei)(GL_PACK_ALIGNMENT, 1);
            (self.gl.glReadPixels)(
                0,
                0,
                w as GLsizei,
                h as GLsizei,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                raw.as_mut_ptr() as *mut c_void,
            );
        }
        // Flip top-down and un-premultiply straight alpha for translucent pixels so transparent
        // readbacks satisfy the exact same straight-alpha Porter-Duff contract as CPU blending.
        let mut out = vec![0u8; raw.len()];
        for y in 0..(h as usize) {
            let src_y = (h as usize) - 1 - y;
            let src_row = &raw[src_y * row_bytes..(src_y + 1) * row_bytes];
            let dst_row = &mut out[y * row_bytes..(y + 1) * row_bytes];
            for (src_px, dst_px) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
            {
                let a = u32::from(src_px[3]);
                if a == 0 {
                    dst_px.copy_from_slice(&[0, 0, 0, 0]);
                } else if a == 255 {
                    dst_px.copy_from_slice(src_px);
                } else {
                    let half = a / 2;
                    dst_px[0] = ((u32::from(src_px[0]) * 255 + half) / a).min(255) as u8;
                    dst_px[1] = ((u32::from(src_px[1]) * 255 + half) / a).min(255) as u8;
                    dst_px[2] = ((u32::from(src_px[2]) * 255 + half) / a).min(255) as u8;
                    dst_px[3] = src_px[3];
                }
            }
        }
        out
    }

    fn begin_gpu_timer(&mut self) -> Option<GLuint> {
        if !self.gpu_timing_enabled {
            return None;
        }
        let tq = self.timer_queries.as_ref()?;
        let q = if let Some(reused) = self.free_queries.pop() {
            reused
        } else {
            let mut created: GLuint = 0;
            unsafe { (tq.glGenQueries)(1, &mut created) };
            created
        };
        if q != 0 {
            unsafe { (tq.glBeginQuery)(GL_TIME_ELAPSED_EXT, q) };
            Some(q)
        } else {
            None
        }
    }

    fn end_gpu_timer(&self, query: Option<GLuint>) {
        if query.is_some()
            && let Some(tq) = self.timer_queries.as_ref()
        {
            unsafe { (tq.glEndQuery)(GL_TIME_ELAPSED_EXT) };
        }
    }

    fn abort_gpu_timer(&mut self, query: Option<GLuint>) {
        if let (Some(q), Some(tq)) = (query, self.timer_queries.as_ref()) {
            unsafe { (tq.glEndQuery)(GL_TIME_ELAPSED_EXT) };
            if self.free_queries.len() < MAX_PENDING_GPU_STATS {
                self.free_queries.push(q);
            } else {
                unsafe { (tq.glDeleteQueries)(1, &q) };
            }
        }
    }

    fn record_pending_gpu_frame(
        &mut self,
        query: Option<GLuint>,
        cpu_completion_time: Option<Duration>,
        render: FrameRenderStats,
    ) {
        if !self.gpu_timing_enabled {
            return;
        }
        if self.pending_gpu_frames.len() >= MAX_PENDING_GPU_STATS
            && let Some(dropped) = self.pending_gpu_frames.pop_front()
            && let (Some(q), Some(tq)) = (dropped.query, self.timer_queries.as_ref())
        {
            unsafe { (tq.glDeleteQueries)(1, &q) };
        }
        self.pending_gpu_frames.push_back(PendingGpuFrame {
            query,
            cpu_completion_time,
            render,
        });
    }

    /// Waits for all frames submitted since the last call to complete on the GPU (`glFinish`) and
    /// drains their hardware GPU frame times (discarding disjoint intervals) and draw/upload
    /// statistics.
    pub fn take_gpu_stats(&mut self) -> Result<Vec<CompletedGpuFrameStats>> {
        if self.pending_gpu_frames.is_empty() {
            return Ok(Vec::new());
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let _host_context = HostContext::save();
        self.ctx.make_current()?;
        unsafe { (self.gl.glFinish)() };
        let disjoint = self
            .timer_queries
            .as_ref()
            .is_some_and(TimerQueryFns::take_disjoint_flag);
        let mut out = Vec::with_capacity(self.pending_gpu_frames.len());
        for pending in self.pending_gpu_frames.drain(..) {
            let gpu_time = if let (Some(q), Some(tq)) = (pending.query, self.timer_queries.as_ref())
            {
                let mut ns: u64 = 0;
                unsafe { (tq.glGetQueryObjectui64v)(q, GL_QUERY_RESULT, &mut ns) };
                if self.free_queries.len() < MAX_PENDING_GPU_STATS {
                    self.free_queries.push(q);
                } else {
                    unsafe { (tq.glDeleteQueries)(1, &q) };
                }
                (!disjoint).then(|| Duration::from_nanos(ns))
            } else {
                None
            };
            out.push(CompletedGpuFrameStats {
                gpu_time,
                cpu_completion_time: pending.cpu_completion_time,
                render: pending.render,
            });
        }
        Ok(out)
    }

    /// Streams ordered primitives directly into the offscreen FBO using the shared [`SceneStream`]
    /// encoder. When `finish_gpu` is `true`, calls `glFinish()` before returning so completed GPU
    /// execution time is accounted for.
    pub fn render_stream(
        &mut self,
        width: u32,
        height: u32,
        scale_factor: f32,
        clear_rgba: [f32; 4],
        finish_gpu: bool,
        f: impl FnOnce(&mut SceneStream<'_>) -> Result<()>,
    ) -> Result<FrameRenderStats> {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let _host_context = HostContext::save();
        self.ctx.make_current()?;
        let w = width.max(1);
        let h = height.max(1);
        self.ensure_fbo(w, h)?;

        let cpu_start = (self.gpu_timing_enabled && finish_gpu).then(Instant::now);
        let timer_query = self.begin_gpu_timer();
        let vp = self.clear_target_pass(w, h, scale_factor, clear_rgba);

        self.scene_encoder.clear();
        self.scene_encoder
            .set_viewport_cull(vp.logical, vp.physical, vp.scale_factor);
        let _ = self.rgba_images.take_uploaded_bytes();
        let mut clear_color_invalidated = false;
        let framebuffer_id = self.framebuffer_id();
        let stream_res = {
            let mut stream = SceneStream::new(
                &mut self.scene_encoder,
                &self.gl,
                &mut self.rgba_images,
                framebuffer_id,
                &mut clear_color_invalidated,
            );
            f(&mut stream)
        };
        if clear_color_invalidated {
            self.cached_clear_color = None;
        }
        if let Err(err) = stream_res {
            self.abort_gpu_timer(timer_query);
            return Err(err);
        }
        if self.rgba_images.take_gl_tex_touched() {
            self.scene_gl.invalidate_gl_state();
        }
        let (draw_calls, instance_bytes, curve_upload_bytes) = self.scene_encoder.flush_to(
            &mut self.scene_gl,
            &self.gl,
            vp.logical,
            vp.physical,
            vp.scale_factor,
            None,
            None,
        );
        self.end_gpu_timer(timer_query);
        self.scene_gl.fence_frame();
        let texture_upload_bytes = self.rgba_images.take_uploaded_bytes() + curve_upload_bytes;
        if finish_gpu {
            unsafe { (self.gl.glFinish)() };
        }
        let cpu_completion_time = cpu_start.map(|t| t.elapsed());
        let stats = FrameRenderStats {
            draw_calls,
            instance_bytes,
            texture_upload_bytes,
            software: None,
        };
        self.record_pending_gpu_frame(timer_query, cpu_completion_time, stats);
        Ok(stats)
    }

    /// Streams ordered primitives into the offscreen FBO and reads back top-down straight-alpha
    /// RGBA8 pixels.
    pub fn render_stream_to_rgba(
        &mut self,
        width: u32,
        height: u32,
        scale_factor: f32,
        clear_rgba: [f32; 4],
        f: impl FnOnce(&mut SceneStream<'_>) -> Result<()>,
    ) -> Result<(Vec<u8>, FrameRenderStats)> {
        let w = width.max(1);
        let h = height.max(1);
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let _host_context = HostContext::save();
        self.ctx.make_current()?;
        let stats = self.render_stream(w, h, scale_factor, clear_rgba, false, f)?;
        let pixels = self.readback_straight_rgba(w, h);
        Ok((pixels, stats))
    }

    /// Encodes and submits a [`Scene`] containing GPU-resolvable primitives (quads, shadows,
    /// underlines, paths, path tiles, `MonochromeSource::Atlas` backed by an `external_texture`
    /// registered in this renderer, and `PolychromeSource::Image` registered in this renderer).
    ///
    /// Returns [`PlatformError::InvalidArgument`] if the scene contains glyph sources (use
    /// [`Self::render_scene_with_text`]) or [`crate::Renderer2D`] sprites rather than silently
    /// skipping them.
    pub fn render_scene(
        &mut self,
        scene: &Scene,
        width: u32,
        height: u32,
        scale_factor: f32,
        clear_rgba: [f32; 4],
    ) -> Result<FrameRenderStats> {
        self.render_scene_impl(scene, None, width, height, scale_factor, None, clear_rgba)
    }

    /// Returns whether the active GL context supports the GL 4.3+ 3-pass compute frustum culler
    /// and `glDrawArraysIndirect` retained scroll fast path.
    pub fn has_gpu_compute_cull(&self) -> bool {
        self.scene_gl.has_gpu_cull()
    }

    /// Returns the primitive-count threshold at or above which [`Self::render_scene_scrolled`]
    /// activates GPU-resident retention and 3-pass compute frustum culling.
    pub fn gpu_cull_threshold(&self) -> usize {
        self.scene_gl.gpu_cull_threshold()
    }

    /// Overrides the primitive-count threshold for [`Self::render_scene_scrolled`].
    pub fn set_gpu_cull_threshold(&mut self, min_prims: usize) {
        self.scene_gl.set_gpu_cull_threshold(min_prims);
    }

    /// Renders `scene` translated by `scroll_offset` (`[dx, dy]` in logical pixels).
    ///
    /// On GL 4.3+ contexts at or above [`Self::gpu_cull_threshold`], uploads the unculled scene
    /// once into GPU-resident SSBOs and replays subsequent scrolled/panned frames with 0 B
    /// per-frame upload via the 3-pass order-preserving compute frustum culler +
    /// `glDrawArraysIndirect`. Falls back automatically to CPU SoA SIMD culling below threshold
    /// or on GL 3.3 / GLES 3.0.
    pub fn render_scene_scrolled(
        &mut self,
        scene: &Scene,
        width: u32,
        height: u32,
        scale_factor: f32,
        scroll_offset: [f32; 2],
        clear_rgba: [f32; 4],
    ) -> Result<FrameRenderStats> {
        self.render_scene_impl(
            scene,
            None,
            width,
            height,
            scale_factor,
            Some(scroll_offset),
            clear_rgba,
        )
    }

    /// Like [`Self::render_scene_scrolled`], but reads back top-down straight-alpha RGBA8 pixels.
    pub fn render_scene_scrolled_to_rgba(
        &mut self,
        scene: &Scene,
        width: u32,
        height: u32,
        scale_factor: f32,
        scroll_offset: [f32; 2],
        clear_rgba: [f32; 4],
    ) -> Result<Vec<u8>> {
        let w = width.max(1);
        let h = height.max(1);
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let _host_context = HostContext::save();
        self.ctx.make_current()?;
        let _ = self.render_scene_current(
            scene,
            None,
            w,
            h,
            scale_factor,
            Some(scroll_offset),
            clear_rgba,
        )?;
        Ok(self.readback_straight_rgba(w, h))
    }

    /// Like [`Self::render_scene_with_text`], translating `scene` by `scroll_offset` and activating
    /// the GPU-resident compute-culled scroll fast path on GL 4.3+ above threshold.
    #[allow(clippy::too_many_arguments)]
    pub fn render_scene_with_text_scrolled(
        &mut self,
        scene: &Scene,
        text: &TextEngine,
        width: u32,
        height: u32,
        scale_factor: f32,
        scroll_offset: [f32; 2],
        clear_rgba: [f32; 4],
    ) -> Result<FrameRenderStats> {
        self.render_scene_impl(
            scene,
            Some(text),
            width,
            height,
            scale_factor,
            Some(scroll_offset),
            clear_rgba,
        )
    }

    /// Like [`Self::render_scene`], but also resolves `MonochromeSource::Glyph` and
    /// `PolychromeSource::Glyph` primitives by rasterizing them through `text` into this
    /// renderer's own glyph atlas, placing them exactly as [`crate::Renderer2D`] does.
    pub fn render_scene_with_text(
        &mut self,
        scene: &Scene,
        text: &TextEngine,
        width: u32,
        height: u32,
        scale_factor: f32,
        clear_rgba: [f32; 4],
    ) -> Result<FrameRenderStats> {
        self.render_scene_impl(
            scene,
            Some(text),
            width,
            height,
            scale_factor,
            None,
            clear_rgba,
        )
    }

    /// Like [`Self::render_scene_with_text_to_rgba`], translating `scene` by `scroll_offset`.
    #[allow(clippy::too_many_arguments)]
    pub fn render_scene_with_text_scrolled_to_rgba(
        &mut self,
        scene: &Scene,
        text: &TextEngine,
        width: u32,
        height: u32,
        scale_factor: f32,
        scroll_offset: [f32; 2],
        clear_rgba: [f32; 4],
    ) -> Result<Vec<u8>> {
        let w = width.max(1);
        let h = height.max(1);
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let _host_context = HostContext::save();
        self.ctx.make_current()?;
        let _ = self.render_scene_current(
            scene,
            Some(text),
            w,
            h,
            scale_factor,
            Some(scroll_offset),
            clear_rgba,
        )?;
        Ok(self.readback_straight_rgba(w, h))
    }

    /// Renders a scene that may contain glyphs (see [`Self::render_scene_with_text`]) and reads
    /// back top-down straight-alpha RGBA8 pixels.
    pub fn render_scene_with_text_to_rgba(
        &mut self,
        scene: &Scene,
        text: &TextEngine,
        width: u32,
        height: u32,
        scale_factor: f32,
        clear_rgba: [f32; 4],
    ) -> Result<Vec<u8>> {
        let w = width.max(1);
        let h = height.max(1);
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let _host_context = HostContext::save();
        self.ctx.make_current()?;
        let _ =
            self.render_scene_current(scene, Some(text), w, h, scale_factor, None, clear_rgba)?;
        Ok(self.readback_straight_rgba(w, h))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_scene_impl(
        &mut self,
        scene: &Scene,
        text: Option<&TextEngine>,
        width: u32,
        height: u32,
        scale_factor: f32,
        scroll_offset: Option<[f32; 2]>,
        clear_rgba: [f32; 4],
    ) -> Result<FrameRenderStats> {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let _host_context = HostContext::save();
        self.ctx.make_current()?;
        self.render_scene_current(
            scene,
            text,
            width,
            height,
            scale_factor,
            scroll_offset,
            clear_rgba,
        )
    }

    /// The caller owns the current-context guard throughout submission and any readback.
    #[allow(clippy::too_many_arguments)]
    fn render_scene_current(
        &mut self,
        scene: &Scene,
        text: Option<&TextEngine>,
        width: u32,
        height: u32,
        scale_factor: f32,
        scroll_offset: Option<[f32; 2]>,
        clear_rgba: [f32; 4],
    ) -> Result<FrameRenderStats> {
        let w = width.max(1);
        let h = height.max(1);
        self.ensure_fbo(w, h)?;

        let timer_query = self.begin_gpu_timer();
        let vp = self.clear_target_pass(w, h, scale_factor, clear_rgba);
        let (scene_id, scene_revision) = scene.cache_key();
        let retained_key = RetainedSceneKey {
            scene_id,
            scene_revision,
            image_epoch: self.rgba_images.mutation_epoch(),
            atlas_epoch: self.glyph_atlas.epoch(),
            sprite_epoch: 0,
            scale_bits: vp.scale_factor.to_bits(),
        };
        let scroll_allows_retained = scroll_offset.is_some_and(|[sx, sy]| {
            !scene.has_glyph_sprites()
                || ((sx * vp.scale_factor).fract() == 0.0 && (sy * vp.scale_factor).fract() == 0.0)
        });
        if let Some(scroll) = scroll_offset {
            if scroll_allows_retained
                && let Some(draw_calls) = self.scene_gl.try_draw_retained_scene_scrolled(
                    &self.gl,
                    retained_key,
                    vp.logical,
                    vp.physical,
                    vp.scale_factor,
                    scroll,
                )
            {
                self.end_gpu_timer(timer_query);
                let stats = FrameRenderStats {
                    draw_calls,
                    instance_bytes: 0,
                    texture_upload_bytes: 0,
                    software: None,
                };
                self.record_pending_gpu_frame(timer_query, None, stats);
                return Ok(stats);
            }
        } else if let Some(draw_calls) = self.scene_gl.try_draw_retained_scene(
            &self.gl,
            retained_key,
            vp.logical,
            vp.physical,
            vp.scale_factor,
        ) {
            self.end_gpu_timer(timer_query);
            let stats = FrameRenderStats {
                draw_calls,
                instance_bytes: 0,
                texture_upload_bytes: 0,
                software: None,
            };
            self.record_pending_gpu_frame(timer_query, None, stats);
            return Ok(stats);
        }

        let want_gpu_retained = scroll_allows_retained
            && self.scene_gl.has_gpu_cull()
            && scene.primitive_count() >= self.scene_gl.gpu_cull_threshold()
            && scene.paths().is_empty()
            && scene.path_tiles().is_empty();

        self.scene_encoder.clear();
        if want_gpu_retained {
            self.scene_encoder.disable_viewport_cull(vp.scale_factor);
        } else if let Some(scroll) = scroll_offset {
            self.scene_encoder.set_viewport_cull_with_scroll(
                vp.logical,
                vp.physical,
                vp.scale_factor,
                scroll,
            );
        } else {
            self.scene_encoder
                .set_viewport_cull(vp.logical, vp.physical, vp.scale_factor);
        }
        let _ = self.rgba_images.take_uploaded_bytes();

        struct OffscreenSpriteResolver<'r> {
            gl: &'r GlFns,
            rgba_images: &'r mut RgbaImageRegistry,
            restore_fbo: GLuint,
            clear_color_invalidated: bool,
            text: Option<&'r TextEngine>,
            glyph_atlas: &'r mut GlyphAtlas,
            glyph_atlas_image: &'r mut Option<ImageId>,
            sgl: &'r mut SceneGlState,
            vp: &'r TargetPassViewport,
            scene_curves: &'r [gedk_platform::scene::PathCurve],
            abort_on_eviction: bool,
            aborted_retained_eviction: bool,
            evicted_mid_scene: bool,
            extra_stats: (usize, usize, usize),
            cached_atlas_tex: Option<GLuint>,
            last_font_subpixel: Option<(FontId, bool)>,
        }

        impl OffscreenSpriteResolver<'_> {
            #[inline]
            fn font_subpixel_positioning(&mut self, font_id: FontId) -> bool {
                if let Some((cached_id, phased)) = self.last_font_subpixel
                    && cached_id == font_id
                {
                    return phased;
                }
                let phased = self
                    .text
                    .is_some_and(|t| t.font_subpixel_positioning(font_id));
                self.last_font_subpixel = Some((font_id, phased));
                phased
            }

            fn refresh_atlas_texture(&mut self) -> Result<GLuint> {
                let image = match *self.glyph_atlas_image {
                    Some(id) => id,
                    None => {
                        let id = self.rgba_images.register_empty_rgba_image(
                            OFFSCREEN_GLYPH_ATLAS_SIZE,
                            OFFSCREEN_GLYPH_ATLAS_SIZE,
                        )?;
                        *self.glyph_atlas_image = Some(id);
                        id
                    }
                };
                let Some((texture, cleared)) =
                    self.rgba_images
                        .ensure_texture(self.gl, image, self.restore_fbo)
                else {
                    return Err(PlatformError::Internal);
                };
                if cleared {
                    self.clear_color_invalidated = true;
                }
                self.cached_atlas_tex = Some(texture);
                Ok(texture)
            }

            #[inline]
            fn atlas_texture(&mut self) -> Result<GLuint> {
                if let Some(tex) = self.cached_atlas_tex {
                    return Ok(tex);
                }
                self.refresh_atlas_texture()
            }

            fn upload_glyph(
                &mut self,
                x: u32,
                y: u32,
                bmp: &gedk_platform::text::GlyphBitmap,
            ) -> Result<()> {
                let image = self.glyph_atlas_image.ok_or(PlatformError::Internal)?;
                match bmp.format {
                    GlyphFormat::A8 => self.rgba_images.update_rgba_image_region_a8(
                        image,
                        x,
                        y,
                        bmp.width,
                        bmp.height,
                        &bmp.pixels,
                    ),
                    GlyphFormat::Rgba8 => self.rgba_images.update_rgba_image_region(
                        image,
                        x,
                        y,
                        bmp.width,
                        bmp.height,
                        &bmp.pixels,
                    ),
                }
            }

            /// Rasterizes (once) and returns the atlas entry and texture for a glyph source.
            fn ensure_glyph(
                &mut self,
                font_id: FontId,
                font_size: u32,
                glyph_index: i32,
                encoder: &mut SceneBatchEncoder,
            ) -> Result<(AtlasEntry, GLuint)> {
                let Some(text) = self.text else {
                    return Err(PlatformError::InvalidArgument(
                        "glyph sources need OffscreenGlRenderer::render_scene_with_text".into(),
                    ));
                };
                let atlas_tex = self.atlas_texture()?;
                let key = AtlasKey {
                    font_rid: font_id.raw(),
                    font_size,
                    glyph_index,
                };
                if let Some(entry) = self.glyph_atlas.get(&key) {
                    return Ok((entry, atlas_tex));
                }
                let Some(bmp) = text.rasterize_glyph(font_id, font_size, glyph_index)? else {
                    return Ok((self.glyph_atlas.insert_empty(key), 0));
                };
                let is_polychrome = bmp.format == GlyphFormat::Rgba8;
                let placement = match self.glyph_atlas.try_allocate(
                    key,
                    bmp.width,
                    bmp.height,
                    bmp.offset_x,
                    bmp.offset_y,
                    is_polychrome,
                )? {
                    AllocationOutcome::Placed(placement) => placement,
                    AllocationOutcome::NeedsEviction => {
                        self.evicted_mid_scene = true;
                        self.cached_atlas_tex = None;
                        if self.abort_on_eviction {
                            self.aborted_retained_eviction = true;
                            encoder.clear();
                            self.glyph_atlas.clear();
                            let image = self.glyph_atlas_image.ok_or(PlatformError::Internal)?;
                            let size = OFFSCREEN_GLYPH_ATLAS_SIZE;
                            self.rgba_images.register_rgba_image_with_id(
                                image,
                                size,
                                size,
                                &vec![0u8; (size as usize) * (size as usize) * 4],
                            )?;
                            return Ok((AtlasEntry::empty(), 0));
                        }
                        // Draw everything queued against the old atlas contents first.
                        if self.rgba_images.take_gl_tex_touched() {
                            self.sgl.invalidate_gl_state();
                        }
                        let (d, i, c) = encoder.flush_to(
                            self.sgl,
                            self.gl,
                            self.vp.logical,
                            self.vp.physical,
                            self.vp.scale_factor,
                            Some(self.scene_curves),
                            None,
                        );
                        self.extra_stats.0 += d;
                        self.extra_stats.1 += i;
                        self.extra_stats.2 += c;
                        let placement = self.glyph_atlas.commit_eviction_and_allocate(
                            key,
                            bmp.width,
                            bmp.height,
                            bmp.offset_x,
                            bmp.offset_y,
                            is_polychrome,
                        )?;
                        let image = self.glyph_atlas_image.ok_or(PlatformError::Internal)?;
                        let size = OFFSCREEN_GLYPH_ATLAS_SIZE;
                        self.rgba_images.register_rgba_image_with_id(
                            image,
                            size,
                            size,
                            &vec![0u8; (size as usize) * (size as usize) * 4],
                        )?;
                        placement
                    }
                };
                if placement.entry.has_bitmap {
                    self.upload_glyph(placement.x, placement.y, &bmp)?;
                    let tex = self.refresh_atlas_texture()?;
                    return Ok((placement.entry, tex));
                }
                Ok((placement.entry, self.atlas_texture()?))
            }
        }

        impl SceneSpriteResolver for OffscreenSpriteResolver<'_> {
            fn aborted(&self) -> bool {
                self.aborted_retained_eviction
            }

            fn encode_glyph_run_fast(
                &mut self,
                run: &gedk_platform::scene::GlyphFastRun,
                soa: &gedk_platform::scene::GlyphSoa,
                encoder: &mut SceneBatchEncoder,
            ) -> Result<bool> {
                if self.text.is_none() {
                    return Ok(false);
                }
                let phased = self.font_subpixel_positioning(run.font_id);
                let mut atlas_tex = self.atlas_texture()?;
                self.glyph_atlas
                    .prepare_lut(run.font_id.raw(), run.font_size);
                let mut cursor = run.start;
                while cursor < run.end {
                    let lut_ptr = self.glyph_atlas.lut_ptr();
                    let res = encoder.pack_glyph_run_step(
                        run,
                        soa,
                        cursor,
                        lut_ptr,
                        atlas_tex,
                        self.vp.scale_factor,
                        phased,
                    );
                    if res.missed == 0 {
                        break;
                    }
                    let (entry, new_tex) = self.ensure_glyph(
                        run.font_id,
                        run.font_size,
                        res.miss_phased_gid,
                        encoder,
                    )?;
                    if self.aborted_retained_eviction {
                        return Ok(true);
                    }
                    if new_tex != 0 {
                        atlas_tex = new_tex;
                    }
                    self.glyph_atlas
                        .prepare_lut(run.font_id.raw(), run.font_size);
                    self.glyph_atlas.set_lut_slot(
                        res.miss_lut_slot as usize,
                        res.miss_phased_gid,
                        entry,
                    );
                    cursor = res.next_index as usize;
                }
                Ok(true)
            }

            fn resolve_monochrome(
                &mut self,
                sp: &MonochromeSprite,
                encoder: &mut SceneBatchEncoder,
            ) -> Result<Option<ResolvedMonochromeSprite>> {
                if let MonochromeSource::Glyph {
                    font_id,
                    font_size,
                    glyph_index,
                    apply_glyph_bearing,
                } = sp.source
                {
                    let phased = self.font_subpixel_positioning(font_id);
                    let (sp, glyph_index) = if phased {
                        crate::scene_gl::phase_glyph(
                            sp,
                            glyph_index,
                            apply_glyph_bearing,
                            self.vp.scale_factor,
                        )
                    } else {
                        (*sp, glyph_index)
                    };
                    let sp = &sp;
                    let (entry, texture) =
                        self.ensure_glyph(font_id, font_size, glyph_index, encoder)?;
                    if !entry.has_bitmap {
                        return Ok(None);
                    }
                    return Ok(Some(resolve_monochrome_glyph(
                        sp,
                        &entry,
                        apply_glyph_bearing,
                        texture,
                        self.vp.scale_factor,
                    )));
                }
                let MonochromeSource::Atlas(tile) = sp.source else {
                    return Err(PlatformError::InvalidArgument(
                        "OffscreenGlRenderer only supports MonochromeSource::Atlas with a registered external_texture".into(),
                    ));
                };
                let Some(img_id) = sp.external_texture else {
                    return Err(PlatformError::InvalidArgument(
                        "OffscreenGlRenderer requires external_texture on MonochromeSource::Atlas"
                            .into(),
                    ));
                };
                let Some((texture, cleared)) =
                    self.rgba_images
                        .ensure_texture(self.gl, img_id, self.restore_fbo)
                else {
                    return Err(PlatformError::InvalidArgument(format!(
                        "unknown external image id {}",
                        img_id.0
                    )));
                };
                if cleared {
                    self.clear_color_invalidated = true;
                }
                Ok(Some(ResolvedMonochromeSprite {
                    texture,
                    bounds: sp.bounds,
                    uvs: [tile.u0, tile.v0, tile.u1, tile.v1],
                    color: sp.color,
                    mode_kind: if sp.subpixel { 2.0 } else { 0.0 },
                }))
            }

            fn resolve_polychrome(
                &mut self,
                sp: &PolychromeSprite,
                encoder: &mut SceneBatchEncoder,
            ) -> Result<Option<ResolvedPolychromeSprite>> {
                if let PolychromeSource::Glyph {
                    font_id,
                    font_size,
                    glyph_index,
                    apply_glyph_bearing,
                } = sp.source
                {
                    let (entry, texture) =
                        self.ensure_glyph(font_id, font_size, glyph_index, encoder)?;
                    if !entry.has_bitmap {
                        return Ok(None);
                    }
                    return Ok(Some(resolve_polychrome_glyph(
                        sp,
                        &entry,
                        apply_glyph_bearing,
                        texture,
                        self.vp.scale_factor,
                    )));
                }
                let PolychromeSource::Image(img_id) = sp.source else {
                    return Err(PlatformError::InvalidArgument(
                        "OffscreenGlRenderer only supports PolychromeSource::Image and Glyph"
                            .into(),
                    ));
                };
                let Some((texture, cleared)) =
                    self.rgba_images
                        .ensure_texture(self.gl, img_id, self.restore_fbo)
                else {
                    return Err(PlatformError::InvalidArgument(format!(
                        "unknown image id {}",
                        img_id.0
                    )));
                };
                if cleared {
                    self.clear_color_invalidated = true;
                }
                let uvs = match sp.uv_bounds {
                    Some(tile) => [tile.u0, tile.v0, tile.u1, tile.v1],
                    None => [0.0, 0.0, 1.0, 1.0],
                };
                Ok(Some(ResolvedPolychromeSprite {
                    texture,
                    bounds: sp.bounds,
                    uvs,
                }))
            }
        }

        let scene_curves = scene.path_curves();
        let framebuffer_id = self.framebuffer_id();
        let (
            encode_res,
            mut clear_color_invalidated,
            mut evicted_mid_scene,
            mut extra_stats,
            aborted_retained,
        ) = {
            let mut resolver = OffscreenSpriteResolver {
                gl: &self.gl,
                rgba_images: &mut self.rgba_images,
                restore_fbo: framebuffer_id,
                clear_color_invalidated: false,
                text,
                glyph_atlas: &mut self.glyph_atlas,
                glyph_atlas_image: &mut self.glyph_atlas_image,
                sgl: &mut self.scene_gl,
                vp: &vp,
                scene_curves,
                abort_on_eviction: want_gpu_retained && scroll_offset.is_some(),
                aborted_retained_eviction: false,
                evicted_mid_scene: false,
                extra_stats: (0, 0, 0),
                cached_atlas_tex: None,
                last_font_subpixel: None,
            };
            let res = encode_scene_batches(scene, &mut self.scene_encoder, &mut resolver);
            (
                res,
                resolver.clear_color_invalidated,
                resolver.evicted_mid_scene,
                resolver.extra_stats,
                resolver.aborted_retained_eviction,
            )
        };
        let encode_res = if aborted_retained && let Some(scroll) = scroll_offset {
            self.scene_encoder.clear();
            self.scene_encoder.set_viewport_cull_with_scroll(
                vp.logical,
                vp.physical,
                vp.scale_factor,
                scroll,
            );
            let mut resolver = OffscreenSpriteResolver {
                gl: &self.gl,
                rgba_images: &mut self.rgba_images,
                restore_fbo: framebuffer_id,
                clear_color_invalidated: false,
                text,
                glyph_atlas: &mut self.glyph_atlas,
                glyph_atlas_image: &mut self.glyph_atlas_image,
                sgl: &mut self.scene_gl,
                vp: &vp,
                scene_curves,
                abort_on_eviction: false,
                aborted_retained_eviction: false,
                evicted_mid_scene: true,
                extra_stats: (0, 0, 0),
                cached_atlas_tex: None,
                last_font_subpixel: None,
            };
            let res = encode_scene_batches(scene, &mut self.scene_encoder, &mut resolver);
            clear_color_invalidated |= resolver.clear_color_invalidated;
            evicted_mid_scene |= resolver.evicted_mid_scene;
            extra_stats.0 += resolver.extra_stats.0;
            extra_stats.1 += resolver.extra_stats.1;
            extra_stats.2 += resolver.extra_stats.2;
            res
        } else {
            encode_res
        };
        if clear_color_invalidated {
            self.cached_clear_color = None;
        }
        let has_path_tiles = match encode_res {
            Ok(v) => v,
            Err(err) => {
                self.abort_gpu_timer(timer_query);
                return Err(err);
            }
        };
        // Glyph rasterization and atlas uploads change the image/atlas epoch, so key the retained
        // command list on the post-encode state.
        let post_key = RetainedSceneKey {
            image_epoch: self.rgba_images.mutation_epoch(),
            atlas_epoch: self.glyph_atlas.epoch(),
            ..retained_key
        };
        if self.rgba_images.take_gl_tex_touched() {
            self.scene_gl.invalidate_gl_state();
        }
        let (draw_calls, instance_bytes, curve_upload_bytes) = if want_gpu_retained
            && !evicted_mid_scene
            && self.scene_encoder.is_uber_only()
            && self.scene_encoder.encoded_prim_count() > 0
            && let Some(scroll) = scroll_offset
        {
            let (d, b) = self.scene_encoder.flush_retained_gpu_scene(
                &mut self.scene_gl,
                vp.logical,
                vp.physical,
                vp.scale_factor,
                scroll,
                post_key,
            );
            (d, b, 0)
        } else {
            let retain_key = (!evicted_mid_scene && scroll_offset.is_none()).then_some(post_key);
            self.scene_encoder.flush_to(
                &mut self.scene_gl,
                &self.gl,
                vp.logical,
                vp.physical,
                vp.scale_factor,
                has_path_tiles.then_some(scene.path_curves()),
                retain_key,
            )
        };
        let draw_calls = draw_calls + extra_stats.0;
        let instance_bytes = instance_bytes + extra_stats.1;
        let curve_upload_bytes = curve_upload_bytes + extra_stats.2;
        self.end_gpu_timer(timer_query);
        self.scene_gl.fence_frame();
        let texture_upload_bytes = self.rgba_images.take_uploaded_bytes() + curve_upload_bytes;
        let stats = FrameRenderStats {
            draw_calls,
            instance_bytes,
            texture_upload_bytes,
            software: None,
        };
        self.record_pending_gpu_frame(timer_query, None, stats);
        Ok(stats)
    }

    /// Renders into reusable premultiplied BGRA8 pixels in the requested row order.
    /// CPU-upload hosts such as TouchDesigner can copy this directly into their output buffer.
    /// Unlike the straight RGBA helpers, this avoids unpremultiplying and re-premultiplying.
    #[allow(clippy::too_many_arguments)]
    pub fn render_scene_with_text_to_bgra(
        &mut self,
        scene: &Scene,
        text: &TextEngine,
        size: (u32, u32),
        scale_factor: f32,
        clear_rgba: [f32; 4],
        pixels: &mut Vec<u8>,
        origin: PixelOrigin,
    ) -> Result<FrameRenderStats> {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let _host_context = HostContext::save();
        self.ctx.make_current()?;
        if size.0 == 0
            || size.1 == 0
            || size.0 > i32::MAX as u32
            || size.1 > i32::MAX as u32
            || !scale_factor.is_finite()
            || scale_factor <= 0.0
            || clear_rgba.iter().any(|v| !v.is_finite())
        {
            return Err(PlatformError::InvalidArgument(
                "invalid offscreen dimensions, scale or clear color".into(),
            ));
        }
        let (w, h) = size;
        let bytes = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| {
                PlatformError::InvalidArgument("offscreen dimensions overflow".into())
            })?;
        let stats =
            self.render_scene_current(scene, Some(text), w, h, scale_factor, None, clear_rgba)?;
        pixels.resize(bytes, 0);
        // SAFETY: the owned FBO is bound, and pixels has enough writable bytes for RGBA8.
        unsafe {
            (self.gl.glPixelStorei)(GL_PACK_ALIGNMENT, 1);
            (self.gl.glReadPixels)(
                0,
                0,
                w as GLsizei,
                h as GLsizei,
                if self.use_gles { GL_RGBA } else { GL_BGRA },
                GL_UNSIGNED_BYTE,
                pixels.as_mut_ptr().cast(),
            );
        }
        let row_bytes = w as usize * 4;
        if origin == PixelOrigin::TopLeft {
            for y in 0..h as usize / 2 {
                let (before, after) = pixels.split_at_mut((h as usize - 1 - y) * row_bytes);
                before[y * row_bytes..(y + 1) * row_bytes].swap_with_slice(&mut after[..row_bytes]);
            }
        }
        if self.use_gles {
            for pixel in pixels.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
        }
        Ok(stats)
    }

    /// Renders `scene` into the offscreen FBO and reads back top-down straight-alpha RGBA8 pixels.
    pub fn render_scene_to_rgba(
        &mut self,
        scene: &Scene,
        width: u32,
        height: u32,
        scale_factor: f32,
        clear_rgba: [f32; 4],
    ) -> Result<Vec<u8>> {
        let w = width.max(1);
        let h = height.max(1);
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let _host_context = HostContext::save();
        self.ctx.make_current()?;
        let _ = self.render_scene_current(scene, None, w, h, scale_factor, None, clear_rgba)?;
        Ok(self.readback_straight_rgba(w, h))
    }
}

#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows",
    target_os = "macos"
))]
impl Drop for OffscreenGlRenderer {
    fn drop(&mut self) {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let _host_context = HostContext::save();
        if self.ctx.make_current().is_ok() {
            self.clear_pending_gpu_frames();
            self.scene_gl.destroy(&self.gl, &mut self.rgba_images);
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            for fb in self.framebuffers.drain(..) {
                fb.destroy(&self.gl);
            }
            unsafe {
                (self.gl.glBindFramebuffer)(GL_FRAMEBUFFER, 0);
            }
        }
    }
}

#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows",
    target_os = "macos"
))]
impl ImageStore for OffscreenGlRenderer {
    fn register_rgba_image_arc_with_id(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    ) -> Result<()> {
        OffscreenGlRenderer::register_rgba_image_arc_with_id(self, id, width, height, rgba)
    }

    fn update_rgba_image_arc(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    ) -> Result<()> {
        OffscreenGlRenderer::update_rgba_image_arc(self, id, width, height, rgba)
    }

    fn has_rgba_image(&self, id: ImageId) -> bool {
        OffscreenGlRenderer::has_rgba_image(self, id)
    }

    fn unregister_rgba_image(&mut self, id: ImageId) {
        OffscreenGlRenderer::unregister_rgba_image(self, id);
    }
}

#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows",
    target_os = "macos"
))]
impl SceneRenderer for OffscreenGlRenderer {
    fn backend_kind(&self) -> RenderBackendKind {
        RenderBackendKind::OpenGl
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
        self.render_scene_with_text_to_bgra(scene, text_engine, size, scale, clear, out_bgra, origin)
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
        let stats = self.render_scene_with_text_to_bgra(
            scene,
            text_engine,
            size,
            scale,
            clear,
            &mut bgra,
            origin,
        )?;
        *out_rgba = gedk_platform::render::bgra_premul_to_rgba_straight(&bgra);
        Ok(stats)
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "freebsd")))]
mod tests {
    use super::*;
    use gedk_platform::scene::{Corners, Edges};
    use gedk_platform::types::Rect;

    #[test]
    fn bgra_readback_preserves_origin_and_premultiplied_alpha() {
        let mut renderer = OffscreenGlRenderer::new().expect("offscreen GL context");
        let text = TextEngine::independent();
        let mut scene = Scene::new();
        scene.insert_quad(
            Rect::new(0.0, 0.0, 8.0, 4.0),
            [1.0, 0.0, 0.0, 0.5],
            [0.0; 4],
            Corners::ZERO,
            Edges::ZERO,
        );
        scene.insert_quad(
            Rect::new(0.0, 4.0, 8.0, 4.0),
            [0.0, 0.0, 1.0, 1.0],
            [0.0; 4],
            Corners::ZERO,
            Edges::ZERO,
        );
        scene.finish();
        let mut pixels = Vec::new();
        renderer
            .render_scene_with_text_to_bgra(
                &scene,
                &text,
                (8, 8),
                1.0,
                [0.0; 4],
                &mut pixels,
                PixelOrigin::TopLeft,
            )
            .unwrap();
        let top = &pixels[(8 + 4) * 4..(8 + 4) * 4 + 4];
        assert!(top[0] == 0 && top[1] == 0 && (127..=128).contains(&top[2]) && top[2] == top[3]);
        let bottom = &pixels[(6 * 8 + 4) * 4..(6 * 8 + 4) * 4 + 4];
        assert_eq!(bottom, &[255, 0, 0, 255]);
        let allocation = pixels.as_ptr();
        renderer
            .render_scene_with_text_to_bgra(
                &scene,
                &text,
                (8, 8),
                1.0,
                [0.0; 4],
                &mut pixels,
                PixelOrigin::TopLeft,
            )
            .unwrap();
        assert_eq!(pixels.as_ptr(), allocation, "reuse readback allocation");
        let top_down = pixels.clone();
        renderer
            .render_scene_with_text_to_bgra(
                &scene,
                &text,
                (8, 8),
                1.0,
                [0.0; 4],
                &mut pixels,
                PixelOrigin::BottomLeft,
            )
            .unwrap();
        for y in 0..8 {
            assert_eq!(
                &pixels[y * 32..(y + 1) * 32],
                &top_down[(7 - y) * 32..(8 - y) * 32]
            );
        }
        println!(
            "METRIC desktop_bgra_readback_checked {}",
            u8::from(!renderer.use_gles)
        );
        println!("METRIC pixel_origins_checked 2");
    }

    #[test]
    fn unchanged_retained_scene_uploads_zero_instance_and_texture_bytes() {
        let Ok(mut renderer) = OffscreenGlRenderer::new() else {
            return;
        };
        let img = renderer
            .register_rgba_image(
                2,
                2,
                &[
                    255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
                ],
            )
            .expect("register image");
        let mut scene = Scene::new();
        scene.set_batch_coalescing(true);
        scene.insert_quad(
            Rect::new(8.0, 8.0, 32.0, 32.0),
            [0.2, 0.4, 0.8, 1.0],
            [0.9, 0.9, 0.9, 1.0],
            Corners::all(4.0),
            Edges::all(1.0),
        );
        scene.insert_polychrome_sprite(
            Rect::new(48.0, 8.0, 16.0, 16.0),
            PolychromeSource::Image(img),
            Corners::ZERO,
            1.0,
            false,
        );
        scene.finish();

        let clear = [0.05, 0.08, 0.12, 1.0];
        let reference = renderer
            .render_scene_to_rgba(&scene, 96, 64, 1.0, clear)
            .expect("initial render");
        for _ in 0..10 {
            let stats = renderer
                .render_scene(&scene, 96, 64, 1.0, clear)
                .expect("retained render");
            assert_eq!(stats.draw_calls, 1);
            assert_eq!(stats.instance_bytes, 0);
            assert_eq!(stats.texture_upload_bytes, 0);
        }
        let repeated = renderer
            .render_scene_to_rgba(&scene, 96, 64, 1.0, clear)
            .expect("repeated readback");
        assert_eq!(reference, repeated);

        // Updating only the image region invalidates the retained scene key so the dirty texture
        // region uploads, while the unchanged primitive buffer still uploads 0 instance bytes.
        renderer
            .update_rgba_image_region(img, 0, 0, 1, 1, &[0, 255, 255, 255])
            .expect("update image region");
        let stats = renderer
            .render_scene(&scene, 96, 64, 1.0, clear)
            .expect("image-dirty render");
        assert_eq!(stats.draw_calls, 1);
        assert_eq!(stats.instance_bytes, 0);
        assert_eq!(stats.texture_upload_bytes, 4);
        let after_img = renderer
            .render_scene_to_rgba(&scene, 96, 64, 1.0, clear)
            .expect("after image update");
        assert_ne!(reference, after_img);

        // Mutating the scene updates pixels and uploads only the changed VBO slice.
        scene.insert_quad(
            Rect::new(8.0, 44.0, 20.0, 12.0),
            [0.9, 0.2, 0.1, 1.0],
            [0.0; 4],
            Corners::ZERO,
            Edges::ZERO,
        );
        scene.finish();
        let stats = renderer
            .render_scene(&scene, 96, 64, 1.0, clear)
            .expect("mutated scene render");
        assert!(stats.instance_bytes > 0);
        let after_mut = renderer
            .render_scene_to_rgba(&scene, 96, 64, 1.0, clear)
            .expect("after mutation");
        assert_ne!(after_img, after_mut);
    }

    #[test]
    fn dirty_range_stream_upload_matches_fresh_full_upload_pixels() {
        let Ok(mut persistent) = OffscreenGlRenderer::new() else {
            return;
        };
        let Ok(mut fresh) = OffscreenGlRenderer::new() else {
            return;
        };
        let clear = [0.04, 0.06, 0.09, 1.0];

        let emit_frame = |stream: &mut SceneStream<'_>, shift: f32, first_only_shift: f32| {
            for i in 0..64usize {
                let col = (i % 8) as f32;
                let row = (i / 8) as f32;
                let dx = if i == 0 { first_only_shift } else { shift };
                let x = 4.0 + col * 14.0 + dx;
                let y = 4.0 + row * 10.0 + shift;
                let rect = Rect::new(x, y, 10.0, 6.0);
                let mask = Rect::new(0.0, 0.0, 128.0, 96.0);
                let color = [(i as f32) / 64.0, 0.35, 1.0 - (i as f32) / 64.0, 1.0];
                stream.push_quad(
                    rect,
                    mask,
                    gedk_platform::scene::QuadBackground::Solid(color),
                    [0.0; 4],
                    Corners::all(1.5),
                    Edges::ZERO,
                    gedk_platform::scene::BorderStyle::Solid,
                );
            }
            Ok(())
        };

        // Frame 0: initial full upload (64 compact 48B hot SSBO records or 64x128B fallback texture).
        let (_, stats0) = persistent
            .render_stream_to_rgba(128, 96, 1.0, clear, |s| emit_frame(s, 0.0, 0.0))
            .expect("frame 0");
        assert!(
            stats0.instance_bytes == 64 * 48
                || stats0.instance_bytes == 64 * crate::scene_gl::OKIT_PRIM_STRIDE_BYTES,
            "unexpected initial stream upload bytes: {}",
            stats0.instance_bytes
        );

        // Frame 1: unchanged -> 0 uploaded bytes, exact pixel match vs fresh renderer.
        let (p1, stats1) = persistent
            .render_stream_to_rgba(128, 96, 1.0, clear, |s| emit_frame(s, 0.0, 0.0))
            .expect("frame 1");
        assert_eq!(stats1.instance_bytes, 0);
        let (f1, _) = fresh
            .render_stream_to_rgba(128, 96, 1.0, clear, |s| emit_frame(s, 0.0, 0.0))
            .expect("fresh 1");
        let diff_static = p1
            .as_chunks::<4>()
            .0
            .iter()
            .zip(f1.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count();

        // Frame 2: single-element edit -> tiny dirty-range upload, exact pixel match vs fresh.
        let (p2, stats2) = persistent
            .render_stream_to_rgba(128, 96, 1.0, clear, |s| emit_frame(s, 0.0, 2.5))
            .expect("frame 2");
        assert!(
            stats2.instance_bytes > 0
                && stats2.instance_bytes <= crate::scene_gl::OKIT_PRIM_STRIDE_BYTES
        );
        let (f2, _) = fresh
            .render_stream_to_rgba(128, 96, 1.0, clear, |s| emit_frame(s, 0.0, 2.5))
            .expect("fresh 2");
        let diff_single = p2
            .as_chunks::<4>()
            .0
            .iter()
            .zip(f2.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count();

        // Frame 3: all-elements edit -> full upload, exact pixel match vs fresh.
        let (p3, stats3) = persistent
            .render_stream_to_rgba(128, 96, 1.0, clear, |s| emit_frame(s, 1.5, 1.5))
            .expect("frame 3");
        assert!(stats3.instance_bytes > crate::scene_gl::OKIT_PRIM_STRIDE_BYTES);
        let (f3, _) = fresh
            .render_stream_to_rgba(128, 96, 1.0, clear, |s| emit_frame(s, 1.5, 1.5))
            .expect("fresh 3");
        let diff_all = p3
            .as_chunks::<4>()
            .0
            .iter()
            .zip(f3.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count();

        println!("METRIC vbo_dirty_static_pixel_differences {diff_static}");
        println!("METRIC vbo_dirty_single_pixel_differences {diff_single}");
        println!("METRIC vbo_dirty_all_pixel_differences {diff_all}");
        assert_eq!(diff_static, 0);
        assert_eq!(diff_single, 0);
        assert_eq!(diff_all, 0);
    }

    #[test]
    fn retained_empty_culled_scene_invalidates_on_viewport_resize() {
        let mut renderer = OffscreenGlRenderer::new().expect("create offscreen renderer");
        let mut scene = Scene::default();
        scene.insert_quad(
            Rect::new(220.0, 20.0, 40.0, 40.0),
            [1.0, 0.0, 0.0, 1.0],
            [0.0; 4],
            gedk_platform::scene::Corners::ZERO,
            gedk_platform::scene::Edges::ZERO,
        );
        scene.finish();

        // Render at 100x80: quad at x=220..260 is completely viewport-culled (0 draw calls),
        // saved into the empty retained cache with viewport (100, 80).
        let clear = [0.0, 0.0, 0.0, 1.0];
        let stats_small = renderer
            .render_scene(&scene, 100, 80, 1.0, clear)
            .expect("small viewport render");
        assert_eq!(stats_small.draw_calls, 0);

        // Resize to 300x80 and render the exact same unchanged Scene (same scene_id & revision).
        // The empty retained cache MUST miss on viewport change and draw the newly visible quad!
        let pixels = renderer
            .render_scene_to_rgba(&scene, 300, 80, 1.0, clear)
            .expect("expanded viewport render");
        let idx = (40 * 300 + 240) * 4;
        assert!(
            pixels[idx] > 240 && pixels[idx + 1] < 10 && pixels[idx + 2] < 10,
            "expected red quad pixel after viewport expansion, got {:?}",
            &pixels[idx..idx + 4]
        );
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "windows")))]
mod host_context_tests {
    use super::*;
    fn current() -> usize {
        #[cfg(target_os = "windows")]
        // SAFETY: querying this thread's binding does not dereference or modify it.
        unsafe {
            windows_sys::Win32::Graphics::OpenGL::wglGetCurrentContext() as usize
        }
        #[cfg(target_os = "macos")]
        {
            unsafe extern "C" {
                fn CGLGetCurrentContext() -> *mut c_void;
            }
            // SAFETY: querying this thread's binding does not dereference or modify it.
            unsafe { CGLGetCurrentContext() as usize }
        }
    }
    #[test]
    fn rendering_and_teardown_preserve_callers_context() {
        let _restore = HostContext::save();
        let host = OffscreenContext::create().unwrap();
        let expected = current();
        assert_ne!(expected, 0);
        let mut renderer = OffscreenGlRenderer::new().unwrap();
        assert_eq!(current(), expected);
        let mut scene = Scene::new();
        scene.finish();
        let text = TextEngine::independent();
        let mut pixels = Vec::new();
        renderer
            .render_scene_with_text_to_bgra(
                &scene,
                &text,
                (8, 8),
                1.0,
                [0.0; 4],
                &mut pixels,
                PixelOrigin::TopLeft,
            )
            .unwrap();
        assert_eq!(current(), expected);
        assert!(
            renderer
                .render_scene_with_text_to_bgra(
                    &scene,
                    &text,
                    (0, 8),
                    1.0,
                    [0.0; 4],
                    &mut pixels,
                    PixelOrigin::TopLeft
                )
                .is_err()
        );
        assert_eq!(current(), expected);
        drop(renderer);
        assert_eq!(current(), expected);
        drop(host);
    }
}
