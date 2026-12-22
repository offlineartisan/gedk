use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::path::Path;
use std::sync::Arc;

use gedk_platform::app::PlatformApp;
use gedk_platform::error::{PlatformError, Result};
use gedk_platform::render::{
    FrameRenderStats, ImageStore, PlatformLifecycleGuard, RenderBackendKind, RenderMode,
    WindowRenderer,
};
use gedk_platform::scene::{
    ImageId, MonochromeSource, MonochromeSprite, PolychromeSource, PolychromeSprite, Scene,
    SpriteId,
};
use gedk_platform::text::{FontId, GlyphBitmap, GlyphFormat, ShapedGlyph, ShapedText, TextEngine};
use gedk_platform::types::{Backend, Rect, WindowId, WindowMetrics};

use crate::glyph_atlas::{AllocationOutcome, AtlasEntry, AtlasKey, DEFAULT_ATLAS_SIZE, GlyphAtlas};
use crate::scene_gl::{
    RegisteredMonochromeSprite, ResolvedMonochromeSprite, ResolvedPolychromeSprite,
    RetainedSceneKey, RgbaImageRegistry, SceneBatchEncoder, SceneGlState, SceneSpriteResolver,
    SceneStream, encode_scene_batches, resolve_monochrome_glyph, resolve_polychrome_glyph,
};

pub(crate) type GLenum = u32;
pub(crate) type GLuint = u32;
pub(crate) type GLint = i32;
pub(crate) type GLsizei = i32;
pub(crate) type GLfloat = f32;
pub(crate) type GLbitfield = u32;
pub(crate) type GLboolean = u8;
pub(crate) type GLsizeiptr = isize;

pub(crate) const GL_COLOR_BUFFER_BIT: GLbitfield = 0x0000_4000;
pub(crate) const GL_TRIANGLES: GLenum = 0x0004;
pub(crate) const GL_FLOAT: GLenum = 0x1406;
pub(crate) const GL_UNSIGNED_BYTE: GLenum = 0x1401;
pub(crate) const GL_RGBA: GLenum = 0x1908;
pub(crate) const GL_BLEND: GLenum = 0x0BE2;
#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows",
    target_os = "macos"
))]
pub(crate) const GL_ONE: GLenum = 1;
pub(crate) const GL_SRC_ALPHA: GLenum = 0x0302;
pub(crate) const GL_ONE_MINUS_SRC_ALPHA: GLenum = 0x0303;
pub(crate) const GL_ARRAY_BUFFER: GLenum = 0x8892;
pub(crate) const GL_DYNAMIC_DRAW: GLenum = 0x88E8;
pub(crate) const GL_VERTEX_SHADER: GLenum = 0x8B31;
pub(crate) const GL_FRAGMENT_SHADER: GLenum = 0x8B30;
pub(crate) const GL_COMPILE_STATUS: GLenum = 0x8B81;
pub(crate) const GL_LINK_STATUS: GLenum = 0x8B82;
pub(crate) const GL_TEXTURE_2D: GLenum = 0x0DE1;
pub(crate) const GL_TEXTURE0: GLenum = 0x84C0;
pub(crate) const GL_TEXTURE_MIN_FILTER: GLenum = 0x2801;
pub(crate) const GL_TEXTURE_MAG_FILTER: GLenum = 0x2800;
pub(crate) const GL_TEXTURE_WRAP_S: GLenum = 0x2802;
pub(crate) const GL_TEXTURE_WRAP_T: GLenum = 0x2803;
pub(crate) const GL_LINEAR: GLint = 0x2601;
pub(crate) const GL_CLAMP_TO_EDGE: GLint = 0x812F;
pub(crate) const GL_UNPACK_ALIGNMENT: GLenum = 0x0CF5;
pub(crate) const GL_PACK_ALIGNMENT: GLenum = 0x0D05;
pub(crate) const GL_VERSION: GLenum = 0x1F02;
pub(crate) const GL_FALSE: GLboolean = 0;
pub(crate) const GL_FRAMEBUFFER: GLenum = 0x8D40;
pub(crate) const GL_COLOR_ATTACHMENT0: GLenum = 0x8CE0;
pub(crate) const GL_FRAMEBUFFER_COMPLETE: GLenum = 0x8CD5;

#[allow(non_snake_case)]
pub(crate) struct GlFns {
    pub glViewport: unsafe extern "C" fn(GLint, GLint, GLsizei, GLsizei),
    pub glClearColor: unsafe extern "C" fn(GLfloat, GLfloat, GLfloat, GLfloat),
    pub glClear: unsafe extern "C" fn(GLbitfield),
    pub glEnable: unsafe extern "C" fn(GLenum),
    pub glBlendFunc: unsafe extern "C" fn(GLenum, GLenum),
    #[cfg_attr(not(any(target_os = "linux", target_os = "freebsd")), allow(dead_code))]
    pub glBlendFuncSeparate: unsafe extern "C" fn(GLenum, GLenum, GLenum, GLenum),
    pub glCreateShader: unsafe extern "C" fn(GLenum) -> GLuint,
    pub glShaderSource: unsafe extern "C" fn(GLuint, GLsizei, *const *const c_char, *const GLint),
    pub glCompileShader: unsafe extern "C" fn(GLuint),
    pub glGetShaderiv: unsafe extern "C" fn(GLuint, GLenum, *mut GLint),
    pub glDeleteShader: unsafe extern "C" fn(GLuint),
    pub glCreateProgram: unsafe extern "C" fn() -> GLuint,
    pub glAttachShader: unsafe extern "C" fn(GLuint, GLuint),
    pub glLinkProgram: unsafe extern "C" fn(GLuint),
    pub glGetProgramiv: unsafe extern "C" fn(GLuint, GLenum, *mut GLint),
    pub glUseProgram: unsafe extern "C" fn(GLuint),
    pub glDeleteProgram: unsafe extern "C" fn(GLuint),
    pub glGetUniformLocation: unsafe extern "C" fn(GLuint, *const c_char) -> GLint,
    pub glUniform2f: unsafe extern "C" fn(GLint, GLfloat, GLfloat),
    pub glUniform1i: unsafe extern "C" fn(GLint, GLint),
    pub glGenVertexArrays: unsafe extern "C" fn(GLsizei, *mut GLuint),
    pub glBindVertexArray: unsafe extern "C" fn(GLuint),
    pub glDeleteVertexArrays: unsafe extern "C" fn(GLsizei, *const GLuint),
    pub glGenBuffers: unsafe extern "C" fn(GLsizei, *mut GLuint),
    pub glBindBuffer: unsafe extern "C" fn(GLenum, GLuint),
    pub glBufferData: unsafe extern "C" fn(GLenum, GLsizeiptr, *const c_void, GLenum),
    pub glDeleteBuffers: unsafe extern "C" fn(GLsizei, *const GLuint),
    pub glEnableVertexAttribArray: unsafe extern "C" fn(GLuint),
    pub glVertexAttribPointer:
        unsafe extern "C" fn(GLuint, GLint, GLenum, GLboolean, GLsizei, *const c_void),
    pub glDrawArrays: unsafe extern "C" fn(GLenum, GLint, GLsizei),
    pub glGenTextures: unsafe extern "C" fn(GLsizei, *mut GLuint),
    pub glBindTexture: unsafe extern "C" fn(GLenum, GLuint),
    pub glActiveTexture: unsafe extern "C" fn(GLenum),
    pub glTexParameteri: unsafe extern "C" fn(GLenum, GLenum, GLint),
    pub glTexImage2D: unsafe extern "C" fn(
        GLenum,
        GLint,
        GLint,
        GLsizei,
        GLsizei,
        GLint,
        GLenum,
        GLenum,
        *const c_void,
    ),
    pub glTexSubImage2D: unsafe extern "C" fn(
        GLenum,
        GLint,
        GLint,
        GLint,
        GLsizei,
        GLsizei,
        GLenum,
        GLenum,
        *const c_void,
    ),
    pub glDeleteTextures: unsafe extern "C" fn(GLsizei, *const GLuint),
    pub glPixelStorei: unsafe extern "C" fn(GLenum, GLint),
    pub glFinish: unsafe extern "C" fn(),
    pub glReadPixels:
        unsafe extern "C" fn(GLint, GLint, GLsizei, GLsizei, GLenum, GLenum, *mut c_void),
    pub glGenFramebuffers: unsafe extern "C" fn(GLsizei, *mut GLuint),
    pub glBindFramebuffer: unsafe extern "C" fn(GLenum, GLuint),
    pub glFramebufferTexture2D: unsafe extern "C" fn(GLenum, GLenum, GLenum, GLuint, GLint),
    pub glDeleteFramebuffers: unsafe extern "C" fn(GLsizei, *const GLuint),
    pub glCheckFramebufferStatus: unsafe extern "C" fn(GLenum) -> GLenum,
}

impl GlFns {
    fn load(app: &PlatformApp) -> Result<Self> {
        Self::load_with(|name| app.gl_proc_address(name))
    }

    #[allow(clippy::missing_transmute_annotations)]
    pub(crate) fn load_with(mut get_proc: impl FnMut(&str) -> *const c_void) -> Result<Self> {
        macro_rules! load_fn {
            ($name:literal) => {{
                let ptr = get_proc($name);
                if ptr.is_null() {
                    return Err(PlatformError::EglError(0));
                }
                unsafe { std::mem::transmute(ptr) }
            }};
        }

        Ok(Self {
            glViewport: load_fn!("glViewport"),
            glClearColor: load_fn!("glClearColor"),
            glClear: load_fn!("glClear"),
            glEnable: load_fn!("glEnable"),
            glBlendFunc: load_fn!("glBlendFunc"),
            glBlendFuncSeparate: load_fn!("glBlendFuncSeparate"),
            glCreateShader: load_fn!("glCreateShader"),
            glShaderSource: load_fn!("glShaderSource"),
            glCompileShader: load_fn!("glCompileShader"),
            glGetShaderiv: load_fn!("glGetShaderiv"),
            glDeleteShader: load_fn!("glDeleteShader"),
            glCreateProgram: load_fn!("glCreateProgram"),
            glAttachShader: load_fn!("glAttachShader"),
            glLinkProgram: load_fn!("glLinkProgram"),
            glGetProgramiv: load_fn!("glGetProgramiv"),
            glUseProgram: load_fn!("glUseProgram"),
            glDeleteProgram: load_fn!("glDeleteProgram"),
            glGetUniformLocation: load_fn!("glGetUniformLocation"),
            glUniform2f: load_fn!("glUniform2f"),
            glUniform1i: load_fn!("glUniform1i"),
            glGenVertexArrays: load_fn!("glGenVertexArrays"),
            glBindVertexArray: load_fn!("glBindVertexArray"),
            glDeleteVertexArrays: load_fn!("glDeleteVertexArrays"),
            glGenBuffers: load_fn!("glGenBuffers"),
            glBindBuffer: load_fn!("glBindBuffer"),
            glBufferData: load_fn!("glBufferData"),
            glDeleteBuffers: load_fn!("glDeleteBuffers"),
            glEnableVertexAttribArray: load_fn!("glEnableVertexAttribArray"),
            glVertexAttribPointer: load_fn!("glVertexAttribPointer"),
            glDrawArrays: load_fn!("glDrawArrays"),
            glGenTextures: load_fn!("glGenTextures"),
            glBindTexture: load_fn!("glBindTexture"),
            glActiveTexture: load_fn!("glActiveTexture"),
            glTexParameteri: load_fn!("glTexParameteri"),
            glTexImage2D: load_fn!("glTexImage2D"),
            glTexSubImage2D: load_fn!("glTexSubImage2D"),
            glDeleteTextures: load_fn!("glDeleteTextures"),
            glPixelStorei: load_fn!("glPixelStorei"),
            glFinish: load_fn!("glFinish"),
            glReadPixels: load_fn!("glReadPixels"),
            glGenFramebuffers: load_fn!("glGenFramebuffers"),
            glBindFramebuffer: load_fn!("glBindFramebuffer"),
            glFramebufferTexture2D: load_fn!("glFramebufferTexture2D"),
            glDeleteFramebuffers: load_fn!("glDeleteFramebuffers"),
            glCheckFramebufferStatus: load_fn!("glCheckFramebufferStatus"),
        })
    }
}

/// Linux (EGL) and Windows (WGL) bind one shared GL context to every window in a `PlatformApp`,
/// so one persistent vertex array object serves every flush:
/// - Linux (`gl_linux`) shares one `EGLContext` per display across windows.
/// - Windows (`windows_backend::wgl::Wgl`) binds one `HGLRC` to every window's `HDC`.
///
/// macOS gives each window its own `NSOpenGLContext` (OpenGL 3.2 Core does not share VAOs across
/// contexts), and Android GLES 3.0 drivers/translators (notably Android Emulator's GLES translator
/// over Metal) can corrupt persistent VAO attribute bindings across `glBufferSubData` and
/// non-zero-`first` `glDrawArrays` calls, so both build a transient VAO per flush.
pub(crate) const SINGLE_SHARED_GL_CONTEXT: bool = cfg!(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "windows"
));

struct GlState {
    gl: GlFns,
    program: GLuint,
    vbo: GLuint,
    /// Holds the vertex layout when [`SINGLE_SHARED_GL_CONTEXT`].
    shared_vao: Option<GLuint>,
    u_viewport: GLint,
    u_atlas: GLint,
    atlas_tex: GLuint,
    atlas_allocated_size: u32,
    upload_scratch: Vec<u8>,
}

impl GlState {
    fn initialize(app: &PlatformApp, atlas_size: u32, restore_fbo: GLuint) -> Result<Self> {
        let gl = GlFns::load(app)?;
        let gl_version = app.gl_get_string(GL_VERSION);
        let (vert_src, frag_src) = select_shader_sources(gl_version.as_deref());

        let vs = compile_shader(&gl, GL_VERTEX_SHADER, vert_src)?;
        let fs = compile_shader(&gl, GL_FRAGMENT_SHADER, frag_src)?;
        let program = unsafe { (gl.glCreateProgram)() };
        unsafe {
            (gl.glAttachShader)(program, vs);
            (gl.glAttachShader)(program, fs);
            (gl.glLinkProgram)(program);
            (gl.glDeleteShader)(vs);
            (gl.glDeleteShader)(fs);
        }
        let mut linked: GLint = 0;
        unsafe { (gl.glGetProgramiv)(program, GL_LINK_STATUS, &mut linked) };
        if linked == 0 {
            unsafe { (gl.glDeleteProgram)(program) };
            return Err(PlatformError::Internal);
        }

        let u_viewport = unsafe { (gl.glGetUniformLocation)(program, c"u_viewport".as_ptr()) };
        let u_atlas = unsafe { (gl.glGetUniformLocation)(program, c"u_atlas".as_ptr()) };

        let mut vbo: GLuint = 0;
        unsafe {
            (gl.glGenBuffers)(1, &mut vbo);
        }
        let shared_vao = SINGLE_SHARED_GL_CONTEXT.then(|| {
            let mut vao: GLuint = 0;
            unsafe {
                (gl.glGenVertexArrays)(1, &mut vao);
                (gl.glBindVertexArray)(vao);
                bind_vertex_layout(&gl, vbo);
                (gl.glBindVertexArray)(0);
            }
            vao
        });

        let mut atlas_tex: GLuint = 0;
        unsafe {
            (gl.glGenTextures)(1, &mut atlas_tex);
            (gl.glBindTexture)(GL_TEXTURE_2D, atlas_tex);
            (gl.glTexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            (gl.glTexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            (gl.glTexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            (gl.glTexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
        }
        let mut state = Self {
            gl,
            program,
            vbo,
            shared_vao,
            u_viewport,
            u_atlas,
            atlas_tex,
            atlas_allocated_size: 0,
            upload_scratch: Vec::new(),
        };
        state.clear_atlas_texture(atlas_size, restore_fbo);
        Ok(state)
    }

    fn clear_atlas_texture(&mut self, atlas_size: u32, restore_fbo: GLuint) {
        unsafe {
            (self.gl.glBindTexture)(GL_TEXTURE_2D, self.atlas_tex);
            (self.gl.glPixelStorei)(GL_UNPACK_ALIGNMENT, 1);
            if self.atlas_allocated_size != atlas_size {
                (self.gl.glTexImage2D)(
                    GL_TEXTURE_2D,
                    0,
                    GL_RGBA as GLint,
                    atlas_size as GLsizei,
                    atlas_size as GLsizei,
                    0,
                    GL_RGBA,
                    GL_UNSIGNED_BYTE,
                    std::ptr::null(),
                );
                self.atlas_allocated_size = atlas_size;
            }
        }
        SceneGlState::clear_rgba_texture_gpu(
            &self.gl,
            self.atlas_tex,
            atlas_size,
            atlas_size,
            restore_fbo,
        );
    }

    fn upload_alpha_region(&mut self, px: u32, py: u32, w: u32, h: u32, alpha_pixels: &[u8]) {
        let byte_len = (w as usize) * (h as usize) * 4;
        self.upload_scratch.clear();
        self.upload_scratch.reserve(byte_len);
        for &a in alpha_pixels {
            self.upload_scratch.extend_from_slice(&[255, 255, 255, a]);
        }
        unsafe {
            (self.gl.glBindTexture)(GL_TEXTURE_2D, self.atlas_tex);
            (self.gl.glPixelStorei)(GL_UNPACK_ALIGNMENT, 1);
            (self.gl.glTexSubImage2D)(
                GL_TEXTURE_2D,
                0,
                px as GLint,
                py as GLint,
                w as GLsizei,
                h as GLsizei,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                self.upload_scratch.as_ptr() as *const c_void,
            );
        }
    }

    fn upload_glyph_region(&mut self, px: u32, py: u32, bmp: &GlyphBitmap) {
        let w = bmp.width;
        let h = bmp.height;
        match bmp.format {
            GlyphFormat::A8 => {
                self.upload_alpha_region(px, py, w, h, &bmp.pixels);
            }
            GlyphFormat::Rgba8 => unsafe {
                (self.gl.glBindTexture)(GL_TEXTURE_2D, self.atlas_tex);
                (self.gl.glPixelStorei)(GL_UNPACK_ALIGNMENT, 1);
                (self.gl.glTexSubImage2D)(
                    GL_TEXTURE_2D,
                    0,
                    px as GLint,
                    py as GLint,
                    w as GLsizei,
                    h as GLsizei,
                    GL_RGBA,
                    GL_UNSIGNED_BYTE,
                    bmp.pixels.as_ptr() as *const c_void,
                );
            },
        }
    }
}

/// Self-contained OpenGL ES 3 / OpenGL 3.3 Core 2D quad + dynamic glyph-atlas renderer.
///
/// Works seamlessly across all windows sharing [`PlatformApp`]'s active GL context
/// (EGL/GLES 3.0 on Linux, NSOpenGL 3.3 Core on macOS, WGL 3.3 Core on Windows).
/// GL resources are initialized lazily on the first [`Self::frame`] call, and dropping a
/// `Renderer2D` after [`PlatformApp`] has already been dropped is a safe no-op.
pub struct Renderer2D {
    lifecycle: PlatformLifecycleGuard,
    mode: RenderMode,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    cleanup_binding: Option<gedk_platform::gl_linux::Binding>,
    text_engine: TextEngine,
    gl: Option<GlState>,
    scene_gl: Option<SceneGlState>,
    #[cfg(feature = "software")]
    software: Option<crate::software::SoftwareRasterizer>,
    #[cfg(feature = "software")]
    software_tex: Option<GLuint>,
    #[cfg(feature = "software")]
    software_bgra: Vec<u8>,
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    metal: Option<crate::scene_gl::metal_pull::MetalPullRenderer>,
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    upload_scratch: Vec<u8>,
    atlas: GlyphAtlas,
    vertices: Vec<f32>,
    scene_encoder: SceneBatchEncoder,
    next_sprite_id: u64,
    sprite_epoch: u64,
    monochrome_sprites: HashMap<u64, RegisteredMonochromeSprite>,
    rgba_images: RgbaImageRegistry,
    logical_width: f32,
    logical_height: f32,
    context_lost: bool,
}

/// Exclusive owner of a single in-progress frame on one window.
///
/// Created via [`Renderer2D::frame`]. Borrows both [`Renderer2D`] and [`PlatformApp`] exclusively
/// for its lifetime so no other `PlatformApp` operation or second frame can interleave before
/// [`Frame::finish`] or [`Frame::finish_and_readback`]. Dropping an unfinished `Frame` clears
/// queued vertices without flushing or swapping buffers.
pub struct Frame<'a> {
    renderer: &'a mut Renderer2D,
    app: &'a mut PlatformApp,
    window_id: WindowId,
    metrics: WindowMetrics,
    target_fbo: GLuint,
    clear_rgba: [f32; 4],
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    use_metal: bool,
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    metal_curves: Vec<gedk_platform::scene::PathCurve>,
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    metal_retained_scroll: Option<(usize, [f32; 2])>,
}

const VERT_SRC_ES3: &str = r#"#version 300 es
precision mediump float;
layout(location = 0) in vec2 a_pos;
layout(location = 1) in vec2 a_uv;
layout(location = 2) in vec4 a_color;
layout(location = 3) in float a_mode;
uniform vec2 u_viewport;
out vec2 v_uv;
out vec4 v_color;
out float v_mode;
void main() {
    vec2 ndc = (a_pos / u_viewport) * 2.0 - 1.0;
    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);
    v_uv = a_uv;
    v_color = a_color;
    v_mode = a_mode;
}
"#;

const FRAG_SRC_ES3: &str = r#"#version 300 es
precision mediump float;
in vec2 v_uv;
in vec4 v_color;
in float v_mode;
uniform sampler2D u_atlas;
out vec4 frag_color;
void main() {
    if (v_mode > 0.5) {
        vec4 tex = texture(u_atlas, v_uv);
        frag_color = vec4(v_color.rgb * tex.rgb, v_color.a * tex.a);
    } else {
        frag_color = v_color;
    }
}
"#;

const VERT_SRC_GL330: &str = r#"#version 330 core
layout(location = 0) in vec2 a_pos;
layout(location = 1) in vec2 a_uv;
layout(location = 2) in vec4 a_color;
layout(location = 3) in float a_mode;
uniform vec2 u_viewport;
out vec2 v_uv;
out vec4 v_color;
out float v_mode;
void main() {
    vec2 ndc = (a_pos / u_viewport) * 2.0 - 1.0;
    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);
    v_uv = a_uv;
    v_color = a_color;
    v_mode = a_mode;
}
"#;

const FRAG_SRC_GL330: &str = r#"#version 330 core
in vec2 v_uv;
in vec4 v_color;
in float v_mode;
uniform sampler2D u_atlas;
out vec4 frag_color;
void main() {
    if (v_mode > 0.5) {
        vec4 tex = texture(u_atlas, v_uv);
        frag_color = vec4(v_color.rgb * tex.rgb, v_color.a * tex.a);
    } else {
        frag_color = v_color;
    }
}
"#;

/// Floats per vertex: position (2), atlas UV (2), colour (4), mode (1).
const FLOATS_PER_VERTEX: usize = 9;

/// Binds `vbo` and records the vertex layout in the bound vertex array object.
///
/// # Safety
/// A GL context must be current, with a vertex array object bound.
unsafe fn bind_vertex_layout(gl: &GlFns, vbo: GLuint) {
    let stride = (FLOATS_PER_VERTEX * std::mem::size_of::<f32>()) as GLsizei;
    let float_offset = |floats: usize| (floats * std::mem::size_of::<f32>()) as *const c_void;
    unsafe {
        (gl.glBindBuffer)(GL_ARRAY_BUFFER, vbo);
        for (location, size, offset) in [(0, 2, 0), (1, 2, 2), (2, 4, 4), (3, 1, 8)] {
            (gl.glEnableVertexAttribArray)(location);
            (gl.glVertexAttribPointer)(
                location,
                size,
                GL_FLOAT,
                GL_FALSE,
                stride,
                float_offset(offset),
            );
        }
    }
}

fn select_shader_sources(gl_version: Option<&str>) -> (&'static str, &'static str) {
    let use_gles = match gl_version {
        Some(ver) => ver.starts_with("OpenGL ES"),
        None => cfg!(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "android"
        )),
    };
    if use_gles {
        (VERT_SRC_ES3, FRAG_SRC_ES3)
    } else {
        (VERT_SRC_GL330, FRAG_SRC_GL330)
    }
}

impl Renderer2D {
    fn make_cleanup_current(&self) -> bool {
        if !self.lifecycle.is_alive() || self.lifecycle.active_backend() == Backend::Headless {
            return false;
        }
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            self.cleanup_binding
                .as_ref()
                .is_some_and(|b| unsafe { b.make_any_current().is_ok() })
        }
        #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
        {
            self.lifecycle.make_any_current()
        }
    }

    /// Reports the configured [`RenderMode`] for this windowed renderer.
    pub fn mode(&self) -> RenderMode {
        self.mode
    }

    /// Reports the active rendering backend for this windowed renderer.
    pub fn backend_kind(&self) -> RenderBackendKind {
        #[cfg(feature = "software")]
        if self.software.is_some() {
            return RenderBackendKind::Software;
        }
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if self.metal.is_some() {
            return RenderBackendKind::Metal;
        }
        RenderBackendKind::OpenGl
    }
    /// Creates a new 2D renderer using [`RenderMode::Auto`] (Metal pull on macOS/iOS when active,
    /// OpenGL 3.3 Core / GLES 3.0 pull otherwise) without requiring a prior
    /// [`PlatformApp::make_current`] call or issuing GL calls yet. GL function loading, shader
    /// compilation, buffers, and the glyph atlas texture are initialized lazily on the first
    /// [`Self::frame`] call.
    pub fn new(app: &PlatformApp) -> Result<Self> {
        Self::new_with_mode(app, RenderMode::Auto)
    }

    /// Creates a new 2D renderer honoring `mode`:
    /// - [`RenderMode::Auto`] / [`RenderMode::Gpu`]: hardware GPU pull renderer (Metal / OpenGL)
    /// - [`RenderMode::Software`]: pure-Rust CPU [`SoftwareRasterizer`] blitted onto the window
    ///   surface (requires the `software` feature).
    pub fn new_with_mode(app: &PlatformApp, mode: RenderMode) -> Result<Self> {
        #[cfg(not(feature = "software"))]
        if mode == RenderMode::Software {
            return Err(PlatformError::Unsupported(
                "software windowed rendering requires the `software` feature".into(),
            ));
        }
        Ok(Self {
            lifecycle: app.lifecycle_guard(),
            mode,
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            cleanup_binding: None,
            text_engine: app.text_engine(),
            gl: None,
            scene_gl: None,
            #[cfg(feature = "software")]
            software: (mode == RenderMode::Software).then(crate::software::SoftwareRasterizer::new),
            #[cfg(feature = "software")]
            software_tex: None,
            #[cfg(feature = "software")]
            software_bgra: Vec::new(),
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            metal: None,
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            upload_scratch: Vec::new(),
            atlas: GlyphAtlas::new(DEFAULT_ATLAS_SIZE),
            vertices: Vec::with_capacity(4096),
            scene_encoder: SceneBatchEncoder::default(),
            next_sprite_id: 1,
            sprite_epoch: 0,
            monochrome_sprites: HashMap::new(),
            rgba_images: RgbaImageRegistry::new(),
            logical_width: 1.0,
            logical_height: 1.0,
            context_lost: false,
        })
    }

    /// Marks the active graphics context as lost (e.g. after Android `EGL_CONTEXT_LOST` or
    /// mobile surface teardown). Drops all dead GPU handles without issuing `glDelete*` calls,
    /// preserves CPU-backed RGBA images marked dirty for automatic re-upload, and clears the
    /// glyph atlas so all glyphs re-rasterize cleanly once the context is recreated.
    pub fn notify_context_lost(&mut self) {
        self.gl = None;
        #[cfg(feature = "software")]
        {
            self.software_tex = None;
        }
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            self.metal = None;
        }
        if let Some(mut sgl) = self.scene_gl.take() {
            sgl.handle_context_lost(&mut self.rgba_images);
        } else {
            self.rgba_images.invalidate_gpu_textures();
        }
        self.atlas.clear();
        self.vertices.clear();
        self.scene_encoder.clear();
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            self.cleanup_binding = None;
        }
        self.context_lost = true;
    }

    /// Returns `true` if [`Self::notify_context_lost`] has been recorded and GPU resources have
    /// not yet been recreated.
    pub fn is_context_lost(&self) -> bool {
        self.context_lost
    }

    /// Eagerly recreates GPU shaders, buffers, and the glyph atlas texture against `window_id`'s
    /// newly created graphics context after [`Self::notify_context_lost`].
    pub fn recreate_graphics_resources(
        &mut self,
        app: &PlatformApp,
        window_id: WindowId,
    ) -> Result<()> {
        if app.active_backend() == Backend::Headless {
            self.context_lost = false;
            return Ok(());
        }
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if app.has_metal_renderer() || app.active_backend() == Backend::Ios {
            let _ = app.window_metrics(window_id)?;
            let _layer = app.metal_layer(window_id)?;
            let device = app.metal_device().ok_or(PlatformError::ContextLost)?;
            self.atlas.clear();
            self.rgba_images.invalidate_gpu_textures();
            self.metal = Some(crate::scene_gl::metal_pull::MetalPullRenderer::new_with_device(
                device,
            )?);
            self.context_lost = false;
            return Ok(());
        }
        app.make_current(window_id)?;
        let target_fbo = app.current_framebuffer_id(window_id);
        let gl_state = GlState::initialize(app, self.atlas.size(), target_fbo)?;
        let scene_gl = SceneGlState::initialize(app, &gl_state.gl)?;
        self.gl = Some(gl_state);
        self.scene_gl = Some(scene_gl);
        self.context_lost = false;
        Ok(())
    }

    /// Registers a tightly packed `width * height` 8-bit alpha mask sprite (e.g., an icon)
    /// for use with [`crate::scene::MonochromeSource::Sprite`].
    pub fn register_monochrome_sprite(
        &mut self,
        width: u32,
        height: u32,
        alpha_pixels: &[u8],
    ) -> Result<SpriteId> {
        let expected = (width as usize).saturating_mul(height as usize);
        if width == 0 || height == 0 || alpha_pixels.len() != expected {
            return Err(PlatformError::InvalidArgument(format!(
                "invalid monochrome sprite dimensions {width}x{height} for {} bytes",
                alpha_pixels.len()
            )));
        }
        let id = self.next_sprite_id;
        self.next_sprite_id += 1;
        self.monochrome_sprites.insert(
            id,
            RegisteredMonochromeSprite {
                width,
                height,
                alpha_pixels: alpha_pixels.to_vec(),
            },
        );
        self.sprite_epoch = self.sprite_epoch.wrapping_add(1);
        Ok(SpriteId(id))
    }

    fn monochrome_sprite_atlas_key(id: SpriteId) -> AtlasKey {
        AtlasKey {
            font_rid: u64::MAX,
            font_size: (id.0 >> 32) as u32,
            glyph_index: id.0 as i32,
        }
    }

    /// Unregisters a previously registered monochrome sprite and invalidates its cached atlas tile.
    pub fn unregister_monochrome_sprite(&mut self, id: SpriteId) {
        if self.monochrome_sprites.remove(&id.0).is_some() {
            self.sprite_epoch = self.sprite_epoch.wrapping_add(1);
        }
        self.atlas.remove(&Self::monochrome_sprite_atlas_key(id));
    }

    /// Registers a tightly packed `width * height * 4` RGBA8 image for use with
    /// [`crate::scene::PolychromeSource::Image`]. GPU texture upload is deferred until draw.
    pub fn register_rgba_image(
        &mut self,
        width: u32,
        height: u32,
        rgba_pixels: &[u8],
    ) -> Result<ImageId> {
        let id = self
            .rgba_images
            .register_rgba_image(width, height, rgba_pixels)?;
        #[cfg(feature = "software")]
        if let Some(sw) = self.software.as_mut() {
            sw.register_rgba_image(id, width, height, Arc::from(rgba_pixels))?;
        }
        Ok(id)
    }

    /// Registers or replaces a tightly packed `width * height * 4` RGBA8 image under an explicit
    /// caller-chosen [`ImageId`] (used by higher layers for lazy post-startup image uploads).
    pub fn register_rgba_image_with_id(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba_pixels: &[u8],
    ) -> Result<()> {
        self.rgba_images
            .register_rgba_image_with_id(id, width, height, rgba_pixels)?;
        #[cfg(feature = "software")]
        if let Some(sw) = self.software.as_mut() {
            sw.register_rgba_image(id, width, height, Arc::from(rgba_pixels))?;
        }
        Ok(())
    }

    /// Zero-copy variant of [`Self::register_rgba_image_with_id`] sharing an `Arc<[u8]>`.
    pub fn register_rgba_image_arc_with_id(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba_pixels: std::sync::Arc<[u8]>,
    ) -> Result<()> {
        #[cfg(feature = "software")]
        if let Some(sw) = self.software.as_mut() {
            sw.register_rgba_image(id, width, height, Arc::clone(&rgba_pixels))?;
        }
        self.rgba_images
            .register_rgba_image_arc_with_id(id, width, height, rgba_pixels)
    }

    /// Registers an empty `width x height` GPU RGBA8 texture cleared to transparent black on first
    /// use without retaining a full CPU-side pixel mirror. Populate incrementally via
    /// [`Self::update_rgba_image_region`] or [`Self::update_rgba_image_region_a8`].
    pub fn register_empty_rgba_image(&mut self, width: u32, height: u32) -> Result<ImageId> {
        self.rgba_images.register_empty_rgba_image(width, height)
    }

    /// Updates a sub-rectangle `(x, y, width, height)` of an existing registered [`ImageId`] with
    /// tightly packed RGBA8 pixels, uploading only that dirty region via `glTexSubImage2D`.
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

    /// Updates a sub-rectangle `(x, y, width, height)` of an existing registered [`ImageId`] from
    /// tightly packed A8 alpha bytes, expanding to `[255, 255, 255, alpha]` for `glTexSubImage2D`.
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

    /// Updates the RGBA8 pixel buffer of an existing registered [`ImageId`] in place, marking its
    /// GPU texture dirty for re-upload on the next draw call.
    pub fn update_rgba_image(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba_pixels: &[u8],
    ) -> Result<()> {
        self.rgba_images
            .update_rgba_image(id, width, height, rgba_pixels)?;
        #[cfg(feature = "software")]
        if let Some(sw) = self.software.as_mut() {
            sw.register_rgba_image(id, width, height, Arc::from(rgba_pixels))?;
        }
        Ok(())
    }

    /// Zero-copy variant of [`Self::update_rgba_image`] sharing an `Arc<[u8]>`.
    pub fn update_rgba_image_arc(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba_pixels: std::sync::Arc<[u8]>,
    ) -> Result<()> {
        #[cfg(feature = "software")]
        if let Some(sw) = self.software.as_mut() {
            sw.register_rgba_image(id, width, height, Arc::clone(&rgba_pixels))?;
        }
        self.rgba_images
            .update_rgba_image_arc(id, width, height, rgba_pixels)
    }

    /// Returns whether an RGBA8 image is registered under `id`.
    pub fn has_rgba_image(&self, id: ImageId) -> bool {
        self.rgba_images.contains(id)
    }

    /// Unregisters a previously registered RGBA8 image and releases its GPU texture if uploaded.
    pub fn unregister_rgba_image(&mut self, id: ImageId) {
        #[cfg(feature = "software")]
        if let Some(sw) = self.software.as_mut() {
            sw.unregister_rgba_image(id);
        }
        let Some(mut img) = self.rgba_images.remove(id) else {
            return;
        };
        if let Some(tex) = img.gl_tex.take()
            && let Some(gl_state) = self.gl.as_ref()
            && self.make_cleanup_current()
        {
            unsafe { (gl_state.gl.glDeleteTextures)(1, &tex) };
        }
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if let Some(metal) = self.metal.as_mut() {
            metal.remove_image(id.0);
        }
    }

    /// Opens an exclusive [`Frame`] for `window_id`, binding its EGL surface, lazily initializing
    /// GLES3 resources on first use, capturing coherent [`WindowMetrics`], and clearing the
    /// framebuffer with `clear_rgba`.
    ///
    /// On [`Backend::Headless`], returns `Err(PlatformError::HeadlessNoFramebuffer)` before any
    /// GL work.
    pub fn frame<'a>(
        &'a mut self,
        app: &'a mut PlatformApp,
        window_id: WindowId,
        clear_rgba: [f32; 4],
    ) -> Result<Frame<'a>> {
        if app.active_backend() == Backend::Headless {
            return Err(PlatformError::HeadlessNoFramebuffer);
        }

        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if app.has_metal_renderer() || app.active_backend() == Backend::Ios {
            let metrics = app.window_metrics(window_id)?;
            // Fail fast if the CAMetalLayer is detached (e.g. iOS before attach_ios_metal_layer).
            let _layer = app.metal_layer(window_id)?;
            if self.metal.is_none() {
                let device = app.metal_device().ok_or(PlatformError::ContextLost)?;
                self.metal = Some(crate::scene_gl::metal_pull::MetalPullRenderer::new_with_device(
                    device,
                )?);
            }
            self.logical_width = (metrics.logical_size.0.max(1)) as f32;
            self.logical_height = (metrics.logical_size.1.max(1)) as f32;
            self.vertices.clear();
            self.scene_encoder.clear();
            let viewport = (self.logical_width, self.logical_height);
            let phys_viewport = (
                metrics.physical_size.0.max(1) as f32,
                metrics.physical_size.1.max(1) as f32,
            );
            self.scene_encoder.set_viewport_cull(
                viewport,
                phys_viewport,
                metrics.scale_factor.max(0.5),
            );
            self.context_lost = false;
            return Ok(Frame {
                renderer: self,
                app,
                window_id,
                metrics,
                target_fbo: 0,
                use_metal: true,
                clear_rgba,
                metal_curves: Vec::new(),
                metal_retained_scroll: None,
            });
        }

        app.make_current(window_id)?;
        let target_fbo = app.current_framebuffer_id(window_id);
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            if self.cleanup_binding.is_none() {
                self.cleanup_binding =
                    Some(unsafe { gedk_platform::gl_linux::Binding::capture()? });
            }
        }

        if self.gl.is_none() {
            self.gl = Some(GlState::initialize(app, self.atlas.size(), target_fbo)?);
        }
        self.context_lost = false;

        let metrics = app.window_metrics(window_id)?;
        self.logical_width = (metrics.logical_size.0.max(1)) as f32;
        self.logical_height = (metrics.logical_size.1.max(1)) as f32;
        self.vertices.clear();

        let gl_state = self.gl.as_mut().expect("GL initialized");
        let phys_w = metrics.physical_size.0.max(1) as GLsizei;
        let phys_h = metrics.physical_size.1.max(1) as GLsizei;
        // Re-establish global GL context state unconditionally on live frame entry because
        // `PlatformApp` exposes the shared context through public `make_current`/`gl_proc_address`
        // and multiple `Renderer2D` instances or external callers can mutate it between frames.
        unsafe {
            (gl_state.gl.glViewport)(0, 0, phys_w, phys_h);
            (gl_state.gl.glClearColor)(clear_rgba[0], clear_rgba[1], clear_rgba[2], clear_rgba[3]);
            (gl_state.gl.glClear)(GL_COLOR_BUFFER_BIT);
            (gl_state.gl.glEnable)(GL_BLEND);
            (gl_state.gl.glBlendFunc)(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
        }

        Ok(Frame {
            renderer: self,
            app,
            window_id,
            metrics,
            target_fbo,
            clear_rgba,
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            use_metal: false,
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            metal_curves: Vec::new(),
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            metal_retained_scroll: None,
        })
    }

    /// Saves a top-down RGBA8 buffer to a PNG file.
    pub fn save_rgba_png(
        path: impl AsRef<Path>,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<()> {
        let encoded = gedk_platform::encode_rgba_png(width, height, rgba)?;
        std::fs::write(path.as_ref(), encoded)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn push_quad(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        u0: f32,
        v0: f32,
        u1: f32,
        v1: f32,
        c: [f32; 4],
        mode: f32,
    ) {
        let verts = [
            x0, y0, u0, v0, c[0], c[1], c[2], c[3], mode, //
            x1, y0, u1, v0, c[0], c[1], c[2], c[3], mode, //
            x1, y1, u1, v1, c[0], c[1], c[2], c[3], mode, //
            x0, y0, u0, v0, c[0], c[1], c[2], c[3], mode, //
            x1, y1, u1, v1, c[0], c[1], c[2], c[3], mode, //
            x0, y1, u0, v1, c[0], c[1], c[2], c[3], mode, //
        ];
        self.vertices.extend_from_slice(&verts);
    }

    fn flush_internal(&mut self) {
        if self.vertices.is_empty() {
            return;
        }
        let Some(gl_state) = self.gl.as_ref() else {
            self.vertices.clear();
            return;
        };
        let vertex_count = (self.vertices.len() / FLOATS_PER_VERTEX) as GLsizei;
        unsafe {
            (gl_state.gl.glUseProgram)(gl_state.program);
            (gl_state.gl.glUniform2f)(gl_state.u_viewport, self.logical_width, self.logical_height);
            (gl_state.gl.glActiveTexture)(GL_TEXTURE0);
            (gl_state.gl.glBindTexture)(GL_TEXTURE_2D, gl_state.atlas_tex);
            (gl_state.gl.glUniform1i)(gl_state.u_atlas, 0);

            let transient_vao = match gl_state.shared_vao {
                Some(vao) => {
                    (gl_state.gl.glBindVertexArray)(vao);
                    (gl_state.gl.glBindBuffer)(GL_ARRAY_BUFFER, gl_state.vbo);
                    None
                }
                None => {
                    let mut vao: GLuint = 0;
                    (gl_state.gl.glGenVertexArrays)(1, &mut vao);
                    (gl_state.gl.glBindVertexArray)(vao);
                    bind_vertex_layout(&gl_state.gl, gl_state.vbo);
                    Some(vao)
                }
            };
            (gl_state.gl.glBufferData)(
                GL_ARRAY_BUFFER,
                std::mem::size_of_val(self.vertices.as_slice()) as GLsizeiptr,
                self.vertices.as_ptr() as *const c_void,
                GL_DYNAMIC_DRAW,
            );
            (gl_state.gl.glDrawArrays)(GL_TRIANGLES, 0, vertex_count);
            (gl_state.gl.glBindVertexArray)(0);
            if let Some(vao) = transient_vao {
                (gl_state.gl.glDeleteVertexArrays)(1, &vao);
            }
        }
        self.vertices.clear();
    }

    fn read_framebuffer_rgba_internal(&self, physical_size: (u32, u32)) -> Vec<u8> {
        let gl_state = self.gl.as_ref().expect("GL initialized");
        let w = physical_size.0.max(1);
        let h = physical_size.1.max(1);
        let mut flipped = vec![0u8; (w * h * 4) as usize];
        unsafe {
            (gl_state.gl.glFinish)();
            (gl_state.gl.glPixelStorei)(GL_PACK_ALIGNMENT, 1);
            (gl_state.gl.glReadPixels)(
                0,
                0,
                w as GLsizei,
                h as GLsizei,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                flipped.as_mut_ptr() as *mut c_void,
            );
        }
        // Flip vertically from GL bottom-left origin to top-left PNG row order.
        let row_bytes = (w * 4) as usize;
        let mut top_down = vec![0u8; flipped.len()];
        for y in 0..h as usize {
            let src_y = (h as usize) - 1 - y;
            top_down[y * row_bytes..(y + 1) * row_bytes]
                .copy_from_slice(&flipped[src_y * row_bytes..(src_y + 1) * row_bytes]);
        }
        top_down
    }
}

impl<'a> Frame<'a> {
    /// Returns the coherent [`WindowMetrics`] captured when this frame was opened.
    pub fn metrics(&self) -> WindowMetrics {
        self.metrics
    }

    /// Queues a solid colored rectangle in logical coordinates.
    pub fn draw_rect(&mut self, rect: Rect, rgba: [f32; 4]) {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if self.use_metal {
            self.renderer.scene_encoder.push_quad(
                rect,
                gedk_platform::scene::ContentMask::unbounded().bounds,
                gedk_platform::scene::QuadBackground::Solid(rgba),
                [0.0; 4],
                gedk_platform::scene::Corners::ZERO,
                gedk_platform::scene::Edges::ZERO,
                gedk_platform::scene::BorderStyle::Solid,
            );
            return;
        }
        self.renderer.push_quad(
            rect.x,
            rect.y,
            rect.x + rect.width,
            rect.y + rect.height,
            0.0,
            0.0,
            0.0,
            0.0,
            rgba,
            0.0,
        );
    }

    /// Queues a border around a rectangle in logical coordinates.
    pub fn draw_rect_outline(&mut self, rect: Rect, thickness: f32, rgba: [f32; 4]) {
        self.draw_rect(Rect::new(rect.x, rect.y, rect.width, thickness), rgba);
        self.draw_rect(
            Rect::new(
                rect.x,
                rect.y + rect.height - thickness,
                rect.width,
                thickness,
            ),
            rgba,
        );
        self.draw_rect(Rect::new(rect.x, rect.y, thickness, rect.height), rgba);
        self.draw_rect(
            Rect::new(
                rect.x + rect.width - thickness,
                rect.y,
                thickness,
                rect.height,
            ),
            rgba,
        );
    }

    /// Renders a [`ShapedText`] line at `(origin_x, baseline_y)` in logical coordinates,
    /// dynamically rasterizing and packing glyphs into the shared GLES3 texture atlas.
    ///
    /// Reads the glyphs from the `TextServer` on every call. For text drawn every frame, read
    /// them once with [`ShapedText::glyphs`] and call [`Self::draw_glyphs`].
    pub fn draw_shaped_text(
        &mut self,
        shaped: &ShapedText,
        origin_x: f32,
        baseline_y: f32,
        rgba: [f32; 4],
    ) -> Result<()> {
        self.draw_glyphs(&shaped.glyphs()?, origin_x, baseline_y, rgba)
    }

    /// Renders glyphs read earlier with [`ShapedText::glyphs`] at `(origin_x, baseline_y)` in
    /// logical coordinates. Once the glyphs are in the atlas it asks the `TextServer` for nothing.
    ///
    /// The glyphs are the caller's snapshot: read them again after the text is reshaped or its
    /// breaks are analysed.
    pub fn draw_glyphs(
        &mut self,
        glyphs: &[ShapedGlyph],
        origin_x: f32,
        baseline_y: f32,
        rgba: [f32; 4],
    ) -> Result<()> {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if self.use_metal {
            let Renderer2D {
                metal,
                upload_scratch,
                atlas,
                text_engine,
                monochrome_sprites,
                rgba_images,
                scene_encoder,
                ..
            } = &mut *self.renderer;
            let metal = metal.as_mut().ok_or(PlatformError::ContextLost)?;
            let scale_factor = self.metrics.scale_factor.max(0.5);
            let mut resolver = MetalSpriteResolver {
                metal,
                atlas,
                text_engine,
                monochrome_sprites,
                rgba_images,
                scale_factor,
                upload_scratch,
                cached_atlas_tex: None,
                evicted_mid_scene: false,
                last_font_subpixel: None,
            };
            let mask = gedk_platform::scene::ContentMask::unbounded().bounds;
            let mut pen_x = origin_x;
            for g in glyphs {
                let repeat = g.repeat.max(1);
                for _ in 0..repeat {
                    if g.glyph_index != 0 && g.font_id.raw() != 0 && g.font_size > 0 {
                        let (entry, atlas_tex) =
                            resolver.ensure_glyph(g.font_id, g.font_size as u32, g.glyph_index)?;
                        if entry.has_bitmap {
                            let gx = pen_x + g.x_off + entry.offset_x;
                            let gy = baseline_y + g.y_off + entry.offset_y;
                            scene_encoder.push_sprite(
                                atlas_tex,
                                Rect::new(gx, gy, entry.width, entry.height),
                                mask,
                                [entry.u0, entry.v0, entry.u1, entry.v1],
                                if entry.is_polychrome { [1.0; 4] } else { rgba },
                                [0.0; 4],
                                if entry.is_polychrome { 1.0 } else { 0.0 },
                                false,
                                false,
                                [[1.0, 0.0], [0.0, 1.0]],
                                [0.0, 0.0],
                            );
                        }
                    }
                    pen_x += g.advance;
                }
            }
            return Ok(());
        }

        let mut pen_x = origin_x;
        for g in glyphs {
            let repeat = g.repeat.max(1);
            for _ in 0..repeat {
                if g.glyph_index != 0 && g.font_id.raw() != 0 && g.font_size > 0 {
                    let entry =
                        self.ensure_glyph_in_atlas(g.font_id, g.font_size as u32, g.glyph_index)?;
                    if entry.has_bitmap {
                        let gx = pen_x + g.x_off + entry.offset_x;
                        let gy = baseline_y + g.y_off + entry.offset_y;
                        self.renderer.push_quad(
                            gx,
                            gy,
                            gx + entry.width,
                            gy + entry.height,
                            entry.u0,
                            entry.v0,
                            entry.u1,
                            entry.v1,
                            rgba,
                            1.0,
                        );
                    }
                }
                pen_x += g.advance;
            }
        }
        Ok(())
    }

    fn ensure_glyph_in_atlas(
        &mut self,
        font_id: FontId,
        font_size: u32,
        glyph_index: i32,
    ) -> Result<AtlasEntry> {
        let key = AtlasKey {
            font_rid: font_id.raw(),
            font_size,
            glyph_index,
        };
        if let Some(entry) = self.renderer.atlas.get(&key) {
            return Ok(entry);
        }

        let bmp = self
            .renderer
            .text_engine
            .rasterize_glyph(font_id, font_size, glyph_index)?;
        let Some(b) = bmp else {
            return Ok(self.renderer.atlas.insert_empty(key));
        };

        let is_polychrome = b.format == GlyphFormat::Rgba8;
        match self.renderer.atlas.try_allocate(
            key,
            b.width,
            b.height,
            b.offset_x,
            b.offset_y,
            is_polychrome,
        )? {
            AllocationOutcome::Placed(placement) => {
                if placement.entry.has_bitmap {
                    let gl_state = self.renderer.gl.as_mut().expect("GL initialized");
                    gl_state.upload_glyph_region(placement.x, placement.y, &b);
                }
                Ok(placement.entry)
            }
            AllocationOutcome::NeedsEviction => {
                // Rebind target window first: if rebind fails, return before any atlas mutation.
                self.app.make_current(self.window_id)?;
                // Flush queued quads referencing the prior atlas contents.
                self.renderer.flush_internal();
                // Commit eviction and place the incoming glyph at (1, 1).
                let placement = self.renderer.atlas.commit_eviction_and_allocate(
                    key,
                    b.width,
                    b.height,
                    b.offset_x,
                    b.offset_y,
                    is_polychrome,
                )?;
                let atlas_size = self.renderer.atlas.size();
                let gl_state = self.renderer.gl.as_mut().expect("GL initialized");
                gl_state.clear_atlas_texture(atlas_size, self.target_fbo);
                if placement.entry.has_bitmap {
                    gl_state.upload_glyph_region(placement.x, placement.y, &b);
                }
                Ok(placement.entry)
            }
        }
    }

    /// Streams ordered GPU primitives directly into the shared single-frame VBO encoder without
    /// materializing an intermediate [`Scene`].
    pub fn draw_stream(
        &mut self,
        f: impl FnOnce(&mut SceneStream<'_>) -> Result<()>,
    ) -> Result<FrameRenderStats> {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if self.use_metal {
            let Renderer2D {
                metal,
                upload_scratch,
                scene_encoder,
                rgba_images,
                ..
            } = &mut *self.renderer;
            let metal = metal.as_mut().ok_or(PlatformError::ContextLost)?;
            let ops_before = scene_encoder.ops().len();
            let prims_before = scene_encoder.hot_prims().len();
            let colds_before = scene_encoder.cold_exts().len();
            let verts_before = scene_encoder.path_verts().len();
            let curves_before = self.metal_curves.len();
            let tex_before = metal.staged_upload_bytes();
            {
                let mut stream = SceneStream::new_metal(
                    scene_encoder,
                    metal,
                    rgba_images,
                    upload_scratch,
                    &mut self.metal_curves,
                );
                f(&mut stream)?;
            }
            let added_prims = scene_encoder.hot_prims().len().saturating_sub(prims_before);
            let added_colds = scene_encoder.cold_exts().len().saturating_sub(colds_before);
            let added_verts = scene_encoder
                .path_verts()
                .len()
                .saturating_sub(verts_before);
            let added_curves = self.metal_curves.len().saturating_sub(curves_before);
            let draw_calls = scene_encoder
                .ops()
                .len()
                .saturating_sub(ops_before)
                .max(usize::from(added_prims > 0 || added_verts > 0));
            let instance_bytes = added_prims * std::mem::size_of::<crate::scene_gl::OkitHotPrim>()
                + added_colds * std::mem::size_of::<crate::scene_gl::OkitColdExt>()
                + added_verts * std::mem::size_of::<crate::scene_gl::OkitPathVertex>();
            let texture_upload_bytes = metal.staged_upload_bytes().saturating_sub(tex_before)
                + added_curves * std::mem::size_of::<gedk_platform::scene::PathCurve>();
            return Ok(FrameRenderStats {
                draw_calls,
                instance_bytes,
                texture_upload_bytes,
                software: None,
            });
        }
        self.renderer.flush_internal();
        if self.renderer.scene_gl.is_none() {
            let gl_state = self.renderer.gl.as_ref().expect("GL initialized");
            self.renderer.scene_gl = Some(SceneGlState::initialize(self.app, &gl_state.gl)?);
        }
        let viewport = (self.renderer.logical_width, self.renderer.logical_height);
        let phys_viewport = (
            self.metrics.physical_size.0.max(1) as f32,
            self.metrics.physical_size.1.max(1) as f32,
        );
        let scale_factor = self.metrics.scale_factor.max(0.5);

        let Renderer2D {
            gl,
            scene_gl,
            scene_encoder,
            rgba_images,
            ..
        } = &mut *self.renderer;
        let gl_state = gl.as_mut().expect("GL initialized");
        let sgl = scene_gl.as_mut().expect("SceneGl initialized");
        scene_encoder.clear();
        scene_encoder.set_viewport_cull(viewport, phys_viewport, scale_factor);
        let _ = rgba_images.take_uploaded_bytes();
        let mut _clear_color_invalidated = false;
        {
            let mut stream = SceneStream::new(
                scene_encoder,
                &gl_state.gl,
                rgba_images,
                self.target_fbo,
                &mut _clear_color_invalidated,
            );
            f(&mut stream)?;
        }
        let (draw_calls, instance_bytes, curve_upload_bytes) = scene_encoder.flush_to(
            sgl,
            &gl_state.gl,
            viewport,
            phys_viewport,
            scale_factor,
            None,
            None,
        );
        let texture_upload_bytes = rgba_images.take_uploaded_bytes() + curve_upload_bytes;
        Ok(FrameRenderStats {
            draw_calls,
            instance_bytes,
            texture_upload_bytes,
            software: None,
        })
    }

    /// Submits a batched [`Scene`] (rounded/bordered quads, soft shadows, solid/wavy
    /// underlines, monochrome atlas sprites/glyphs, and polychrome RGBA sprites/images, all
    /// clipped by their [`crate::scene::ContentMask`]) in strict draw order.
    pub fn draw_scene(&mut self, scene: &Scene) -> Result<()> {
        self.draw_scene_impl(scene, None)
    }

    /// Like [`Self::draw_scene`], translating `scene` by `scroll_offset` (`[dx, dy]` in logical
    /// pixels). On GL 4.3+ at or above the GPU-cull primitive threshold, replays the GPU-resident
    /// retained scene with 0 B upload via the 3-pass compute frustum culler +
    /// `glDrawArraysIndirect`, falling back to CPU culling below threshold or on GL 3.3/GLES 3.0.
    pub fn draw_scene_scrolled(&mut self, scene: &Scene, scroll_offset: [f32; 2]) -> Result<()> {
        self.draw_scene_impl(scene, Some(scroll_offset))
    }

    fn draw_scene_impl(&mut self, scene: &Scene, scroll_offset: Option<[f32; 2]>) -> Result<()> {
        if scene.is_empty() {
            return Ok(());
        }
        #[cfg(feature = "software")]
        if self.renderer.software.is_some() {
            self.renderer.flush_internal();
            let size = (
                self.metrics.physical_size.0.max(1),
                self.metrics.physical_size.1.max(1),
            );
            let scale = self.metrics.scale_factor.max(0.25);
            let clear = self.clear_rgba;
            let logical_w = self.renderer.logical_width;
            let logical_h = self.renderer.logical_height;
            let Renderer2D {
                gl,
                software,
                software_tex,
                software_bgra,
                text_engine,
                ..
            } = &mut *self.renderer;
            let sw = software.as_mut().expect("software rasterizer");
            let _ = sw.render_scene_to_bgra(scene, text_engine, size, scale, clear, software_bgra)?;
            let rgba = crate::software::bgra_premul_to_rgba_straight(software_bgra);
            let gl_state = gl.as_ref().expect("GL initialized");
            let tex = *software_tex.get_or_insert_with(|| {
                let mut t: GLuint = 0;
                unsafe {
                    (gl_state.gl.glGenTextures)(1, &mut t);
                    (gl_state.gl.glBindTexture)(GL_TEXTURE_2D, t);
                    (gl_state.gl.glTexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
                    (gl_state.gl.glTexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
                    (gl_state.gl.glTexParameteri)(
                        GL_TEXTURE_2D,
                        GL_TEXTURE_WRAP_S,
                        GL_CLAMP_TO_EDGE,
                    );
                    (gl_state.gl.glTexParameteri)(
                        GL_TEXTURE_2D,
                        GL_TEXTURE_WRAP_T,
                        GL_CLAMP_TO_EDGE,
                    );
                }
                t
            });
            let verts: [f32; 6 * FLOATS_PER_VERTEX] = [
                0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, //
                logical_w, 0.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, //
                logical_w, logical_h, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, //
                0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, //
                logical_w, logical_h, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, //
                0.0, logical_h, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, //
            ];
            unsafe {
                (gl_state.gl.glActiveTexture)(GL_TEXTURE0);
                (gl_state.gl.glBindTexture)(GL_TEXTURE_2D, tex);
                (gl_state.gl.glPixelStorei)(GL_UNPACK_ALIGNMENT, 1);
                (gl_state.gl.glTexImage2D)(
                    GL_TEXTURE_2D,
                    0,
                    GL_RGBA as GLint,
                    size.0 as GLsizei,
                    size.1 as GLsizei,
                    0,
                    GL_RGBA,
                    GL_UNSIGNED_BYTE,
                    rgba.as_ptr().cast(),
                );
                (gl_state.gl.glUseProgram)(gl_state.program);
                (gl_state.gl.glUniform2f)(gl_state.u_viewport, logical_w, logical_h);
                (gl_state.gl.glUniform1i)(gl_state.u_atlas, 0);
                let transient_vao = match gl_state.shared_vao {
                    Some(vao) => {
                        (gl_state.gl.glBindVertexArray)(vao);
                        (gl_state.gl.glBindBuffer)(GL_ARRAY_BUFFER, gl_state.vbo);
                        None
                    }
                    None => {
                        let mut vao: GLuint = 0;
                        (gl_state.gl.glGenVertexArrays)(1, &mut vao);
                        (gl_state.gl.glBindVertexArray)(vao);
                        bind_vertex_layout(&gl_state.gl, gl_state.vbo);
                        Some(vao)
                    }
                };
                (gl_state.gl.glBufferData)(
                    GL_ARRAY_BUFFER,
                    std::mem::size_of_val(&verts) as GLsizeiptr,
                    verts.as_ptr().cast(),
                    GL_DYNAMIC_DRAW,
                );
                (gl_state.gl.glDrawArrays)(GL_TRIANGLES, 0, 6);
                if let Some(vao) = transient_vao {
                    (gl_state.gl.glBindVertexArray)(0);
                    (gl_state.gl.glDeleteVertexArrays)(1, &vao);
                }
            }
            return Ok(());
        }
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if self.use_metal {
            let scale_factor = self.metrics.scale_factor.max(0.5);
            let viewport = (self.renderer.logical_width, self.renderer.logical_height);
            let phys_viewport = (
                self.metrics.physical_size.0.max(1) as f32,
                self.metrics.physical_size.1.max(1) as f32,
            );
            let Renderer2D {
                metal,
                upload_scratch,
                atlas,
                text_engine,
                sprite_epoch,
                monochrome_sprites,
                scene_encoder,
                rgba_images,
                ..
            } = &mut *self.renderer;
            let metal = metal.as_mut().ok_or(PlatformError::ContextLost)?;
            let (scene_id, scene_revision) = scene.cache_key();
            let retained_key = RetainedSceneKey {
                scene_id,
                scene_revision,
                image_epoch: rgba_images.mutation_epoch(),
                atlas_epoch: atlas.epoch(),
                sprite_epoch: *sprite_epoch,
                scale_bits: scale_factor.to_bits(),
            };
            let scroll_allows_retained = scroll_offset.is_some_and(|[sx, sy]| {
                !scene.has_glyph_sprites()
                    || ((sx * scale_factor).fract() == 0.0 && (sy * scale_factor).fract() == 0.0)
            });
            if let Some(scroll) = scroll_offset
                && scroll_allows_retained
                && self.metal_retained_scroll.is_none()
                && metal.has_retained_gpu_scene(retained_key)
            {
                self.metal_retained_scroll = Some((scene_encoder.ops().len(), scroll));
                scene_encoder.break_uber_coalesce();
                return Ok(());
            }
            let want_gpu_retained = scroll_allows_retained
                && self.metal_retained_scroll.is_none()
                && scene.primitive_count() >= metal.gpu_cull_threshold()
                && scene.paths().is_empty()
                && scene.path_tiles().is_empty();
            if want_gpu_retained && let Some(scroll) = scroll_offset {
                let mut retained_enc = SceneBatchEncoder::default();
                let reuse_main = scene_encoder.ops().is_empty() && self.metal_curves.is_empty();
                let target_enc = if reuse_main {
                    &mut *scene_encoder
                } else {
                    &mut retained_enc
                };
                target_enc.disable_viewport_cull(scale_factor);
                let mut resolver = MetalSpriteResolver {
                    metal,
                    atlas,
                    text_engine,
                    monochrome_sprites,
                    rgba_images,
                    scale_factor,
                    upload_scratch,
                    cached_atlas_tex: None,
                    evicted_mid_scene: false,
                    last_font_subpixel: None,
                };
                let _ = encode_scene_batches(scene, target_enc, &mut resolver)?;
                let post_key = RetainedSceneKey {
                    image_epoch: resolver.rgba_images.mutation_epoch(),
                    atlas_epoch: resolver.atlas.epoch(),
                    ..retained_key
                };
                if !resolver.evicted_mid_scene
                    && target_enc.is_uber_only()
                    && target_enc.encoded_prim_count() > 0
                {
                    let _ = resolver.metal.upload_retained_gpu_scene(
                        post_key,
                        target_enc.hot_prims(),
                        target_enc.cold_exts(),
                        target_enc.ops(),
                    )?;
                    if reuse_main {
                        scene_encoder.clear();
                    }
                    self.metal_retained_scroll = Some((scene_encoder.ops().len(), scroll));
                    scene_encoder.break_uber_coalesce();
                    return Ok(());
                }
                if reuse_main {
                    scene_encoder.clear();
                }
            }
            let curve_offset = self.metal_curves.len();
            if let Some(scroll) = scroll_offset {
                scene_encoder.set_viewport_cull_with_scroll(
                    viewport,
                    phys_viewport,
                    scale_factor,
                    scroll,
                );
            } else {
                scene_encoder.set_viewport_cull(viewport, phys_viewport, scale_factor);
            }
            scene_encoder.set_scene_curve_offset(curve_offset);
            let mut resolver = MetalSpriteResolver {
                metal,
                atlas,
                text_engine,
                monochrome_sprites,
                rgba_images,
                scale_factor,
                upload_scratch,
                cached_atlas_tex: None,
                evicted_mid_scene: false,
                last_font_subpixel: None,
            };
            let encode_res = encode_scene_batches(scene, scene_encoder, &mut resolver);
            scene_encoder.set_scene_curve_offset(0);
            let has_path_tiles = encode_res?;
            if has_path_tiles {
                if !scene_encoder.curves().is_empty() {
                    self.metal_curves.extend_from_slice(scene_encoder.curves());
                    scene_encoder.clear_curves();
                } else if scroll_offset.is_none_or(|s| s == [0.0, 0.0]) {
                    self.metal_curves.extend_from_slice(scene.path_curves());
                }
            }
            return Ok(());
        }
        // Preserve strict z-order if the caller mixed legacy draw_rect/draw_glyphs with draw_scene.
        self.renderer.flush_internal();

        if self.renderer.scene_gl.is_none() {
            let gl_state = self.renderer.gl.as_ref().expect("GL initialized");
            self.renderer.scene_gl = Some(SceneGlState::initialize(self.app, &gl_state.gl)?);
        }

        let viewport = (self.renderer.logical_width, self.renderer.logical_height);
        let phys_viewport = (
            self.metrics.physical_size.0.max(1) as f32,
            self.metrics.physical_size.1.max(1) as f32,
        );
        let scale_factor = self.metrics.scale_factor.max(0.5);

        let Renderer2D {
            gl,
            scene_gl,
            atlas,
            text_engine,
            scene_encoder,
            sprite_epoch,
            monochrome_sprites,
            rgba_images,
            ..
        } = &mut *self.renderer;
        let gl_state = gl.as_mut().expect("GL initialized");
        let sgl = scene_gl.as_mut().expect("SceneGl initialized");
        let (scene_id, scene_revision) = scene.cache_key();
        let retained_key = RetainedSceneKey {
            scene_id,
            scene_revision,
            image_epoch: rgba_images.mutation_epoch(),
            atlas_epoch: atlas.epoch(),
            sprite_epoch: *sprite_epoch,
            scale_bits: scale_factor.to_bits(),
        };
        let scroll_allows_retained = scroll_offset.is_some_and(|[sx, sy]| {
            !scene.has_glyph_sprites()
                || ((sx * scale_factor).fract() == 0.0 && (sy * scale_factor).fract() == 0.0)
        });
        if let Some(scroll) = scroll_offset {
            if scroll_allows_retained
                && sgl
                    .try_draw_retained_scene_scrolled(
                        &gl_state.gl,
                        retained_key,
                        viewport,
                        phys_viewport,
                        scale_factor,
                        scroll,
                    )
                    .is_some()
            {
                return Ok(());
            }
        } else if sgl
            .try_draw_retained_scene(
                &gl_state.gl,
                retained_key,
                viewport,
                phys_viewport,
                scale_factor,
            )
            .is_some()
        {
            return Ok(());
        }
        let want_gpu_retained = scroll_allows_retained
            && sgl.has_gpu_cull()
            && scene.primitive_count() >= sgl.gpu_cull_threshold()
            && scene.paths().is_empty()
            && scene.path_tiles().is_empty();
        scene_encoder.clear();
        if want_gpu_retained {
            scene_encoder.disable_viewport_cull(scale_factor);
        } else if let Some(scroll) = scroll_offset {
            scene_encoder.set_viewport_cull_with_scroll(
                viewport,
                phys_viewport,
                scale_factor,
                scroll,
            );
        } else {
            scene_encoder.set_viewport_cull(viewport, phys_viewport, scale_factor);
        }

        struct WindowSpriteResolver<'r> {
            gl_state: &'r mut GlState,
            sgl: &'r mut SceneGlState,
            atlas: &'r mut GlyphAtlas,
            text_engine: &'r mut TextEngine,
            monochrome_sprites: &'r HashMap<u64, RegisteredMonochromeSprite>,
            rgba_images: &'r mut RgbaImageRegistry,
            viewport: (f32, f32),
            phys_viewport: (f32, f32),
            scale_factor: f32,
            target_fbo: GLuint,
            scene_curves: &'r [gedk_platform::scene::PathCurve],
            abort_on_eviction: bool,
            aborted_retained_eviction: bool,
            evicted_mid_scene: bool,
            last_font_subpixel: Option<(FontId, bool)>,
        }

        impl WindowSpriteResolver<'_> {
            #[inline]
            fn font_subpixel_positioning(&mut self, font_id: FontId) -> bool {
                if let Some((cached_id, phased)) = self.last_font_subpixel
                    && cached_id == font_id
                {
                    return phased;
                }
                let phased = self.text_engine.font_subpixel_positioning(font_id);
                self.last_font_subpixel = Some((font_id, phased));
                phased
            }

            fn ensure_glyph(
                &mut self,
                font_id: FontId,
                font_size: u32,
                glyph_index: i32,
                encoder: &mut SceneBatchEncoder,
            ) -> Result<AtlasEntry> {
                let key = AtlasKey {
                    font_rid: font_id.raw(),
                    font_size,
                    glyph_index,
                };
                if let Some(entry) = self.atlas.get(&key) {
                    return Ok(entry);
                }
                let bmp = self
                    .text_engine
                    .rasterize_glyph(font_id, font_size, glyph_index)?;
                let Some(b) = bmp else {
                    return Ok(self.atlas.insert_empty(key));
                };
                let is_polychrome = b.format == GlyphFormat::Rgba8;
                match self.atlas.try_allocate(
                    key,
                    b.width,
                    b.height,
                    b.offset_x,
                    b.offset_y,
                    is_polychrome,
                )? {
                    AllocationOutcome::Placed(placement) => {
                        if placement.entry.has_bitmap {
                            self.gl_state
                                .upload_glyph_region(placement.x, placement.y, &b);
                        }
                        Ok(placement.entry)
                    }
                    AllocationOutcome::NeedsEviction => {
                        self.evicted_mid_scene = true;
                        if self.abort_on_eviction {
                            self.aborted_retained_eviction = true;
                            encoder.clear();
                            self.atlas.clear();
                            let atlas_size = self.atlas.size();
                            self.gl_state
                                .clear_atlas_texture(atlas_size, self.target_fbo);
                            return Ok(AtlasEntry::empty());
                        }
                        encoder.flush_to(
                            self.sgl,
                            &self.gl_state.gl,
                            self.viewport,
                            self.phys_viewport,
                            self.scale_factor,
                            Some(self.scene_curves),
                            None,
                        );
                        let placement = self.atlas.commit_eviction_and_allocate(
                            key,
                            b.width,
                            b.height,
                            b.offset_x,
                            b.offset_y,
                            is_polychrome,
                        )?;
                        let atlas_size = self.atlas.size();
                        self.gl_state
                            .clear_atlas_texture(atlas_size, self.target_fbo);
                        if placement.entry.has_bitmap {
                            self.gl_state
                                .upload_glyph_region(placement.x, placement.y, &b);
                        }
                        Ok(placement.entry)
                    }
                }
            }

            fn ensure_monochrome_sprite(
                &mut self,
                id: SpriteId,
                encoder: &mut SceneBatchEncoder,
            ) -> Result<AtlasEntry> {
                let Some(sp) = self.monochrome_sprites.get(&id.0) else {
                    return Ok(AtlasEntry::empty());
                };
                let key = Renderer2D::monochrome_sprite_atlas_key(id);
                if let Some(entry) = self.atlas.get(&key) {
                    return Ok(entry);
                }
                let (sp_w, sp_h) = (sp.width, sp.height);
                match self.atlas.try_allocate(key, sp_w, sp_h, 0.0, 0.0, false)? {
                    AllocationOutcome::Placed(placement) => {
                        self.gl_state.upload_alpha_region(
                            placement.x,
                            placement.y,
                            sp_w,
                            sp_h,
                            &sp.alpha_pixels,
                        );
                        Ok(placement.entry)
                    }
                    AllocationOutcome::NeedsEviction => {
                        self.evicted_mid_scene = true;
                        if self.abort_on_eviction {
                            self.aborted_retained_eviction = true;
                            encoder.clear();
                            self.atlas.clear();
                            let atlas_size = self.atlas.size();
                            self.gl_state
                                .clear_atlas_texture(atlas_size, self.target_fbo);
                            return Ok(AtlasEntry::empty());
                        }
                        encoder.flush_to(
                            self.sgl,
                            &self.gl_state.gl,
                            self.viewport,
                            self.phys_viewport,
                            self.scale_factor,
                            Some(self.scene_curves),
                            None,
                        );
                        let placement = self
                            .atlas
                            .commit_eviction_and_allocate(key, sp_w, sp_h, 0.0, 0.0, false)?;
                        let atlas_size = self.atlas.size();
                        self.gl_state
                            .clear_atlas_texture(atlas_size, self.target_fbo);
                        self.gl_state.upload_alpha_region(
                            placement.x,
                            placement.y,
                            sp_w,
                            sp_h,
                            &sp.alpha_pixels,
                        );
                        Ok(placement.entry)
                    }
                }
            }
        }

        impl SceneSpriteResolver for WindowSpriteResolver<'_> {
            fn aborted(&self) -> bool {
                self.aborted_retained_eviction
            }

            fn encode_glyph_run_fast(
                &mut self,
                run: &gedk_platform::scene::GlyphFastRun,
                soa: &gedk_platform::scene::GlyphSoa,
                encoder: &mut SceneBatchEncoder,
            ) -> Result<bool> {
                let phased = self.font_subpixel_positioning(run.font_id);
                let atlas_tex = self.gl_state.atlas_tex;
                self.atlas.prepare_lut(run.font_id.raw(), run.font_size);
                let mut cursor = run.start;
                while cursor < run.end {
                    let lut_ptr = self.atlas.lut_ptr();
                    let res = encoder.pack_glyph_run_step(
                        run,
                        soa,
                        cursor,
                        lut_ptr,
                        atlas_tex,
                        self.scale_factor,
                        phased,
                    );
                    if res.missed == 0 {
                        break;
                    }
                    let entry = self.ensure_glyph(
                        run.font_id,
                        run.font_size,
                        res.miss_phased_gid,
                        encoder,
                    )?;
                    if self.aborted_retained_eviction {
                        return Ok(true);
                    }
                    self.atlas.prepare_lut(run.font_id.raw(), run.font_size);
                    self.atlas
                        .set_lut_slot(res.miss_lut_slot as usize, res.miss_phased_gid, entry);
                    cursor = res.next_index as usize;
                }
                Ok(true)
            }

            fn resolve_monochrome(
                &mut self,
                sp: &MonochromeSprite,
                encoder: &mut SceneBatchEncoder,
            ) -> Result<Option<ResolvedMonochromeSprite>> {
                let atlas_tex = self.gl_state.atlas_tex;
                match sp.source {
                    MonochromeSource::Glyph {
                        font_id,
                        font_size,
                        glyph_index,
                        apply_glyph_bearing,
                    } => {
                        let phased = self.font_subpixel_positioning(font_id);
                        let (sp, glyph_index) = if phased {
                            crate::scene_gl::phase_glyph(
                                sp,
                                glyph_index,
                                apply_glyph_bearing,
                                self.scale_factor,
                            )
                        } else {
                            (*sp, glyph_index)
                        };
                        let sp = &sp;
                        let entry = self.ensure_glyph(font_id, font_size, glyph_index, encoder)?;
                        if !entry.has_bitmap {
                            return Ok(None);
                        }
                        Ok(Some(resolve_monochrome_glyph(
                            sp,
                            &entry,
                            apply_glyph_bearing,
                            atlas_tex,
                            self.scale_factor,
                        )))
                    }
                    MonochromeSource::Sprite(sprite_id) => {
                        let entry = self.ensure_monochrome_sprite(sprite_id, encoder)?;
                        if !entry.has_bitmap {
                            return Ok(None);
                        }
                        Ok(Some(ResolvedMonochromeSprite {
                            texture: atlas_tex,
                            bounds: sp.bounds,
                            uvs: [entry.u0, entry.v0, entry.u1, entry.v1],
                            color: sp.color,
                            mode_kind: if sp.subpixel { 2.0 } else { 0.0 },
                        }))
                    }
                    MonochromeSource::Atlas(tile) => {
                        let texture = if let Some(img_id) = sp.external_texture {
                            let Some((tex, _cleared)) = self.rgba_images.ensure_texture(
                                &self.gl_state.gl,
                                img_id,
                                self.target_fbo,
                            ) else {
                                return Ok(None);
                            };
                            tex
                        } else {
                            atlas_tex
                        };
                        Ok(Some(ResolvedMonochromeSprite {
                            texture,
                            bounds: sp.bounds,
                            uvs: [tile.u0, tile.v0, tile.u1, tile.v1],
                            color: sp.color,
                            mode_kind: if sp.subpixel { 2.0 } else { 0.0 },
                        }))
                    }
                }
            }

            fn resolve_polychrome(
                &mut self,
                sp: &PolychromeSprite,
                encoder: &mut SceneBatchEncoder,
            ) -> Result<Option<ResolvedPolychromeSprite>> {
                let atlas_tex = self.gl_state.atlas_tex;
                match sp.source {
                    PolychromeSource::Image(img_id) => {
                        let Some((texture, _cleared)) = self.rgba_images.ensure_texture(
                            &self.gl_state.gl,
                            img_id,
                            self.target_fbo,
                        ) else {
                            return Ok(None);
                        };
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
                    PolychromeSource::Glyph {
                        font_id,
                        font_size,
                        glyph_index,
                        apply_glyph_bearing,
                    } => {
                        let entry = self.ensure_glyph(font_id, font_size, glyph_index, encoder)?;
                        if !entry.has_bitmap {
                            return Ok(None);
                        }
                        Ok(Some(resolve_polychrome_glyph(
                            sp,
                            &entry,
                            apply_glyph_bearing,
                            atlas_tex,
                            self.scale_factor,
                        )))
                    }
                    PolychromeSource::Atlas(tile) => Ok(Some(ResolvedPolychromeSprite {
                        texture: atlas_tex,
                        bounds: sp.bounds,
                        uvs: [tile.u0, tile.v0, tile.u1, tile.v1],
                    })),
                }
            }
        }

        let scene_curves = scene.path_curves();
        let (mut has_path_tiles, mut evicted_mid_scene, aborted_retained) = {
            let mut resolver = WindowSpriteResolver {
                gl_state,
                sgl,
                atlas,
                text_engine,
                monochrome_sprites,
                rgba_images,
                viewport,
                phys_viewport,
                scale_factor,
                target_fbo: self.target_fbo,
                scene_curves,
                abort_on_eviction: want_gpu_retained && scroll_offset.is_some(),
                aborted_retained_eviction: false,
                evicted_mid_scene: false,
                last_font_subpixel: None,
            };
            let has_pt = encode_scene_batches(scene, scene_encoder, &mut resolver)?;
            (
                has_pt,
                resolver.evicted_mid_scene,
                resolver.aborted_retained_eviction,
            )
        };
        if aborted_retained && let Some(scroll) = scroll_offset {
            scene_encoder.clear();
            scene_encoder.set_viewport_cull_with_scroll(
                viewport,
                phys_viewport,
                scale_factor,
                scroll,
            );
            let mut resolver = WindowSpriteResolver {
                gl_state,
                sgl,
                atlas,
                text_engine,
                monochrome_sprites,
                rgba_images,
                viewport,
                phys_viewport,
                scale_factor,
                target_fbo: self.target_fbo,
                scene_curves,
                abort_on_eviction: false,
                aborted_retained_eviction: false,
                evicted_mid_scene: true,
                last_font_subpixel: None,
            };
            has_path_tiles = encode_scene_batches(scene, scene_encoder, &mut resolver)?;
            evicted_mid_scene |= resolver.evicted_mid_scene;
        }
        let post_key = RetainedSceneKey {
            scene_id,
            scene_revision,
            image_epoch: rgba_images.mutation_epoch(),
            atlas_epoch: atlas.epoch(),
            sprite_epoch: *sprite_epoch,
            scale_bits: scale_factor.to_bits(),
        };
        if want_gpu_retained
            && !evicted_mid_scene
            && scene_encoder.is_uber_only()
            && scene_encoder.encoded_prim_count() > 0
            && let Some(scroll) = scroll_offset
        {
            scene_encoder.flush_retained_gpu_scene(
                sgl,
                viewport,
                phys_viewport,
                scale_factor,
                scroll,
                post_key,
            );
        } else {
            let retain_key = (!evicted_mid_scene && scroll_offset.is_none()).then_some(post_key);
            scene_encoder.flush_to(
                sgl,
                &gl_state.gl,
                viewport,
                phys_viewport,
                scale_factor,
                has_path_tiles.then_some(scene_curves),
                retain_key,
            );
        }
        Ok(())
    }

    /// Flushes all queued quads and swaps the frame's EGL/WGL buffers (or presents the Metal drawable).
    pub fn finish(self) -> Result<()> {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if self.use_metal {
            let layer = self.app.metal_layer(self.window_id)?;
            let vp = crate::scene_gl::OkitViewport {
                logical_w: self.renderer.logical_width,
                logical_h: self.renderer.logical_height,
                phys_w: self.metrics.physical_size.0.max(1) as f32,
                phys_h: self.metrics.physical_size.1.max(1) as f32,
                scale_factor: self.metrics.scale_factor.max(0.5),
            };
            let Renderer2D {
                metal,
                scene_encoder,
                ..
            } = &mut *self.renderer;
            let metal = metal.as_mut().ok_or(PlatformError::ContextLost)?;
            let _ = metal.submit_to_layer(
                &layer,
                self.clear_rgba,
                vp,
                scene_encoder.hot_prims(),
                scene_encoder.cold_exts(),
                scene_encoder.path_verts(),
                &self.metal_curves,
                scene_encoder.ops(),
                self.metal_retained_scroll,
                None,
            )?;
            return Ok(());
        }
        self.renderer.flush_internal();
        if let Some(sgl) = self.renderer.scene_gl.as_mut() {
            sgl.fence_frame();
        }
        self.app.swap_buffers(self.window_id)
    }

    /// Flushes all queued quads, reads back top-down RGBA8 pixels matching
    /// [`Self::metrics`]`.physical_size`, and swaps/presents the frame.
    pub fn finish_and_readback(self) -> Result<Vec<u8>> {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if self.use_metal {
            let layer = self.app.metal_layer(self.window_id)?;
            let vp = crate::scene_gl::OkitViewport {
                logical_w: self.renderer.logical_width,
                logical_h: self.renderer.logical_height,
                phys_w: self.metrics.physical_size.0.max(1) as f32,
                phys_h: self.metrics.physical_size.1.max(1) as f32,
                scale_factor: self.metrics.scale_factor.max(0.5),
            };
            let Renderer2D {
                metal,
                scene_encoder,
                ..
            } = &mut *self.renderer;
            let metal = metal.as_mut().ok_or(PlatformError::ContextLost)?;
            let mut pixels = Vec::new();
            let _ = metal.submit_to_layer(
                &layer,
                self.clear_rgba,
                vp,
                scene_encoder.hot_prims(),
                scene_encoder.cold_exts(),
                scene_encoder.path_verts(),
                &self.metal_curves,
                scene_encoder.ops(),
                self.metal_retained_scroll,
                Some(&mut pixels),
            )?;
            return Ok(pixels);
        }
        self.renderer.flush_internal();
        if let Some(sgl) = self.renderer.scene_gl.as_mut() {
            sgl.fence_frame();
        }
        let pixels = self
            .renderer
            .read_framebuffer_rgba_internal(self.metrics.physical_size);
        self.app.swap_buffers(self.window_id)?;
        Ok(pixels)
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
struct MetalSpriteResolver<'r> {
    metal: &'r mut crate::scene_gl::metal_pull::MetalPullRenderer,
    atlas: &'r mut GlyphAtlas,
    text_engine: &'r mut TextEngine,
    monochrome_sprites: &'r HashMap<u64, RegisteredMonochromeSprite>,
    rgba_images: &'r mut RgbaImageRegistry,
    scale_factor: f32,
    upload_scratch: &'r mut Vec<u8>,
    cached_atlas_tex: Option<u32>,
    evicted_mid_scene: bool,
    last_font_subpixel: Option<(FontId, bool)>,
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
impl MetalSpriteResolver<'_> {
    #[inline]
    fn font_subpixel_positioning(&mut self, font_id: FontId) -> bool {
        if let Some((cached_id, phased)) = self.last_font_subpixel
            && cached_id == font_id
        {
            return phased;
        }
        let phased = self.text_engine.font_subpixel_positioning(font_id);
        self.last_font_subpixel = Some((font_id, phased));
        phased
    }

    #[inline]
    fn atlas_tex(&mut self) -> Result<u32> {
        if let Some(tex) = self.cached_atlas_tex {
            return Ok(tex);
        }
        let tex = self.metal.ensure_atlas_texture(self.atlas.size())?;
        self.cached_atlas_tex = Some(tex);
        Ok(tex)
    }

    fn upload_alpha_to_atlas(
        &mut self,
        px: u32,
        py: u32,
        w: u32,
        h: u32,
        alpha: &[u8],
    ) -> Result<u32> {
        let atlas_size = self.atlas.size();
        self.upload_scratch.clear();
        self.upload_scratch.reserve((w as usize) * (h as usize) * 4);
        for &a in alpha {
            self.upload_scratch.extend_from_slice(&[255, 255, 255, a]);
        }
        let tex = self
            .metal
            .upload_atlas_region(atlas_size, px, py, w, h, self.upload_scratch)?;
        self.cached_atlas_tex = Some(tex);
        Ok(tex)
    }

    fn upload_glyph_to_atlas(&mut self, px: u32, py: u32, bmp: &GlyphBitmap) -> Result<u32> {
        let atlas_size = self.atlas.size();
        match bmp.format {
            GlyphFormat::A8 => {
                self.upload_alpha_to_atlas(px, py, bmp.width, bmp.height, &bmp.pixels)
            }
            GlyphFormat::Rgba8 => {
                let tex = self.metal.upload_atlas_region(
                    atlas_size,
                    px,
                    py,
                    bmp.width,
                    bmp.height,
                    &bmp.pixels,
                )?;
                self.cached_atlas_tex = Some(tex);
                Ok(tex)
            }
        }
    }

    fn ensure_glyph(
        &mut self,
        font_id: FontId,
        font_size: u32,
        glyph_index: i32,
    ) -> Result<(AtlasEntry, u32)> {
        let key = AtlasKey {
            font_rid: font_id.raw(),
            font_size,
            glyph_index,
        };
        if let Some(entry) = self.atlas.get(&key) {
            let tex_id = self.atlas_tex()?;
            return Ok((entry, tex_id));
        }
        let bmp = self
            .text_engine
            .rasterize_glyph(font_id, font_size, glyph_index)?;
        let Some(b) = bmp else {
            let tex_id = self.atlas_tex()?;
            return Ok((self.atlas.insert_empty(key), tex_id));
        };
        let is_polychrome = b.format == GlyphFormat::Rgba8;
        match self.atlas.try_allocate(
            key,
            b.width,
            b.height,
            b.offset_x,
            b.offset_y,
            is_polychrome,
        )? {
            AllocationOutcome::Placed(placement) => {
                let tex_id = if placement.entry.has_bitmap {
                    self.upload_glyph_to_atlas(placement.x, placement.y, &b)?
                } else {
                    self.atlas_tex()?
                };
                Ok((placement.entry, tex_id))
            }
            AllocationOutcome::NeedsEviction => {
                let placement = self.atlas.commit_eviction_and_allocate(
                    key,
                    b.width,
                    b.height,
                    b.offset_x,
                    b.offset_y,
                    is_polychrome,
                )?;
                let atlas_size = self.atlas.size();
                // Rotate to a fresh Metal atlas texture generation so earlier sprites in this
                // frame continue sampling the previous atlas until GPU completion.
                let mut tex_id = self.metal.rotate_atlas_texture(atlas_size)?;
                self.cached_atlas_tex = Some(tex_id);
                self.evicted_mid_scene = true;
                if placement.entry.has_bitmap {
                    tex_id = self.upload_glyph_to_atlas(placement.x, placement.y, &b)?;
                }
                Ok((placement.entry, tex_id))
            }
        }
    }

    fn ensure_monochrome_sprite(&mut self, id: SpriteId) -> Result<(AtlasEntry, u32)> {
        let Some(sp) = self.monochrome_sprites.get(&id.0) else {
            return Ok((AtlasEntry::empty(), 0));
        };
        let key = Renderer2D::monochrome_sprite_atlas_key(id);
        if let Some(entry) = self.atlas.get(&key) {
            let tex_id = self.atlas_tex()?;
            return Ok((entry, tex_id));
        }
        let (sp_w, sp_h) = (sp.width, sp.height);
        match self.atlas.try_allocate(key, sp_w, sp_h, 0.0, 0.0, false)? {
            AllocationOutcome::Placed(placement) => {
                let tex_id = self.upload_alpha_to_atlas(
                    placement.x,
                    placement.y,
                    sp_w,
                    sp_h,
                    &sp.alpha_pixels,
                )?;
                Ok((placement.entry, tex_id))
            }
            AllocationOutcome::NeedsEviction => {
                let placement = self
                    .atlas
                    .commit_eviction_and_allocate(key, sp_w, sp_h, 0.0, 0.0, false)?;
                let atlas_size = self.atlas.size();
                let new_tex = self.metal.rotate_atlas_texture(atlas_size)?;
                self.cached_atlas_tex = Some(new_tex);
                self.evicted_mid_scene = true;
                let tex_id = self.upload_alpha_to_atlas(
                    placement.x,
                    placement.y,
                    sp_w,
                    sp_h,
                    &sp.alpha_pixels,
                )?;
                Ok((placement.entry, tex_id))
            }
        }
    }

    fn ensure_rgba_texture(&mut self, id: ImageId) -> Result<Option<u32>> {
        self.metal
            .ensure_rgba_image(self.rgba_images, id, self.upload_scratch)
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
impl SceneSpriteResolver for MetalSpriteResolver<'_> {
    fn encode_glyph_run_fast(
        &mut self,
        run: &gedk_platform::scene::GlyphFastRun,
        soa: &gedk_platform::scene::GlyphSoa,
        encoder: &mut SceneBatchEncoder,
    ) -> Result<bool> {
        let phased = self.font_subpixel_positioning(run.font_id);
        let mut atlas_tex = self.atlas_tex()?;
        self.atlas.prepare_lut(run.font_id.raw(), run.font_size);
        let mut cursor = run.start;
        while cursor < run.end {
            let lut_ptr = self.atlas.lut_ptr();
            let res = encoder.pack_glyph_run_step(
                run,
                soa,
                cursor,
                lut_ptr,
                atlas_tex,
                self.scale_factor,
                phased,
            );
            if res.missed == 0 {
                break;
            }
            let (entry, new_tex) =
                self.ensure_glyph(run.font_id, run.font_size, res.miss_phased_gid)?;
            if new_tex != 0 {
                atlas_tex = new_tex;
            }
            self.atlas.prepare_lut(run.font_id.raw(), run.font_size);
            self.atlas
                .set_lut_slot(res.miss_lut_slot as usize, res.miss_phased_gid, entry);
            cursor = res.next_index as usize;
        }
        Ok(true)
    }

    fn resolve_monochrome(
        &mut self,
        sp: &MonochromeSprite,
        _encoder: &mut SceneBatchEncoder,
    ) -> Result<Option<ResolvedMonochromeSprite>> {
        match sp.source {
            MonochromeSource::Glyph {
                font_id,
                font_size,
                glyph_index,
                apply_glyph_bearing,
            } => {
                let phased = self.font_subpixel_positioning(font_id);
                let (sp, glyph_index) = if phased {
                    crate::scene_gl::phase_glyph(
                        sp,
                        glyph_index,
                        apply_glyph_bearing,
                        self.scale_factor,
                    )
                } else {
                    (*sp, glyph_index)
                };
                let (entry, atlas_tex) = self.ensure_glyph(font_id, font_size, glyph_index)?;
                if !entry.has_bitmap {
                    return Ok(None);
                }
                Ok(Some(resolve_monochrome_glyph(
                    &sp,
                    &entry,
                    apply_glyph_bearing,
                    atlas_tex,
                    self.scale_factor,
                )))
            }
            MonochromeSource::Sprite(sprite_id) => {
                let (entry, atlas_tex) = self.ensure_monochrome_sprite(sprite_id)?;
                if !entry.has_bitmap {
                    return Ok(None);
                }
                Ok(Some(ResolvedMonochromeSprite {
                    texture: atlas_tex,
                    bounds: sp.bounds,
                    uvs: [entry.u0, entry.v0, entry.u1, entry.v1],
                    color: sp.color,
                    mode_kind: if sp.subpixel { 2.0 } else { 0.0 },
                }))
            }
            MonochromeSource::Atlas(tile) => {
                let texture = if let Some(img_id) = sp.external_texture {
                    let Some(tex) = self.ensure_rgba_texture(img_id)? else {
                        return Ok(None);
                    };
                    tex
                } else {
                    self.atlas_tex()?
                };
                Ok(Some(ResolvedMonochromeSprite {
                    texture,
                    bounds: sp.bounds,
                    uvs: [tile.u0, tile.v0, tile.u1, tile.v1],
                    color: sp.color,
                    mode_kind: if sp.subpixel { 2.0 } else { 0.0 },
                }))
            }
        }
    }

    fn resolve_polychrome(
        &mut self,
        sp: &PolychromeSprite,
        _encoder: &mut SceneBatchEncoder,
    ) -> Result<Option<ResolvedPolychromeSprite>> {
        match sp.source {
            PolychromeSource::Image(img_id) => {
                let Some(texture) = self.ensure_rgba_texture(img_id)? else {
                    return Ok(None);
                };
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
            PolychromeSource::Glyph {
                font_id,
                font_size,
                glyph_index,
                apply_glyph_bearing,
            } => {
                let (entry, atlas_tex) = self.ensure_glyph(font_id, font_size, glyph_index)?;
                if !entry.has_bitmap {
                    return Ok(None);
                }
                Ok(Some(resolve_polychrome_glyph(
                    sp,
                    &entry,
                    apply_glyph_bearing,
                    atlas_tex,
                    self.scale_factor,
                )))
            }
            PolychromeSource::Atlas(tile) => {
                let atlas_tex = self.metal.ensure_atlas_texture(self.atlas.size())?;
                Ok(Some(ResolvedPolychromeSprite {
                    texture: atlas_tex,
                    bounds: sp.bounds,
                    uvs: [tile.u0, tile.v0, tile.u1, tile.v1],
                }))
            }
        }
    }
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        self.renderer.vertices.clear();
        self.renderer.scene_encoder.clear();
    }
}

impl Drop for Renderer2D {
    fn drop(&mut self) {
        if self.context_lost {
            if let Some(mut sgl) = self.scene_gl.take() {
                sgl.handle_context_lost(&mut self.rgba_images);
            }
            self.gl = None;
        #[cfg(feature = "software")]
        {
            self.software_tex = None;
        }
            return;
        }
        if !self.lifecycle.is_alive() || self.lifecycle.active_backend() == Backend::Headless {
            if let Some(mut sgl) = self.scene_gl.take() {
                sgl.handle_context_lost(&mut self.rgba_images);
            }
            return;
        }
        if let Some(gl_state) = self.gl.take()
            && self.make_cleanup_current()
        {
            if let Some(mut sgl) = self.scene_gl.take() {
                sgl.destroy(&gl_state.gl, &mut self.rgba_images);
            }
            unsafe {
                #[cfg(feature = "software")]
                if let Some(tex) = self.software_tex.take() {
                    (gl_state.gl.glDeleteTextures)(1, &tex);
                }
                (gl_state.gl.glDeleteTextures)(1, &gl_state.atlas_tex);
                if let Some(vao) = gl_state.shared_vao {
                    (gl_state.gl.glDeleteVertexArrays)(1, &vao);
                }
                (gl_state.gl.glDeleteBuffers)(1, &gl_state.vbo);
                (gl_state.gl.glDeleteProgram)(gl_state.program);
            }
        } else if let Some(mut sgl) = self.scene_gl.take() {
            sgl.handle_context_lost(&mut self.rgba_images);
        }
    }
}

impl ImageStore for Renderer2D {
    fn register_rgba_image_arc_with_id(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    ) -> Result<()> {
        Renderer2D::register_rgba_image_arc_with_id(self, id, width, height, rgba)
    }

    fn update_rgba_image_arc(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    ) -> Result<()> {
        Renderer2D::update_rgba_image_arc(self, id, width, height, rgba)
    }

    fn has_rgba_image(&self, id: ImageId) -> bool {
        Renderer2D::has_rgba_image(self, id)
    }

    fn unregister_rgba_image(&mut self, id: ImageId) {
        Renderer2D::unregister_rgba_image(self, id);
    }
}

impl WindowRenderer for Renderer2D {
    fn backend_kind(&self) -> RenderBackendKind {
        Renderer2D::backend_kind(self)
    }

    fn notify_context_lost(&mut self) {
        Renderer2D::notify_context_lost(self);
    }

    fn is_context_lost(&self) -> bool {
        Renderer2D::is_context_lost(self)
    }

    fn recreate_graphics_resources(
        &mut self,
        app: &mut PlatformApp,
        window_id: WindowId,
    ) -> Result<()> {
        Renderer2D::recreate_graphics_resources(self, app, window_id)
    }

    fn register_monochrome_sprite(
        &mut self,
        width: u32,
        height: u32,
        alpha: &[u8],
    ) -> Result<SpriteId> {
        Renderer2D::register_monochrome_sprite(self, width, height, alpha)
    }

    fn unregister_monochrome_sprite(&mut self, id: SpriteId) {
        Renderer2D::unregister_monochrome_sprite(self, id);
    }

    fn render_window_scene(
        &mut self,
        app: &mut PlatformApp,
        window_id: WindowId,
        scene: &Scene,
        clear_rgba: [f32; 4],
    ) -> Result<FrameRenderStats> {
        let mut frame = self.frame(app, window_id, clear_rgba)?;
        frame.draw_scene(scene)?;
        frame.finish()?;
        Ok(FrameRenderStats::default())
    }

    fn render_window_scene_and_readback(
        &mut self,
        app: &mut PlatformApp,
        window_id: WindowId,
        scene: &Scene,
        clear_rgba: [f32; 4],
    ) -> Result<Vec<u8>> {
        let mut frame = self.frame(app, window_id, clear_rgba)?;
        frame.draw_scene(scene)?;
        frame.finish_and_readback()
    }
}

fn compile_shader(gl: &GlFns, kind: GLenum, src: &str) -> Result<GLuint> {
    let shader = unsafe { (gl.glCreateShader)(kind) };
    let ptr = src.as_ptr() as *const c_char;
    let len = src.len() as GLint;
    unsafe {
        (gl.glShaderSource)(shader, 1, &ptr, &len);
        (gl.glCompileShader)(shader);
    }
    let mut ok: GLint = 0;
    unsafe { (gl.glGetShaderiv)(shader, GL_COMPILE_STATUS, &mut ok) };
    if ok == 0 {
        unsafe { (gl.glDeleteShader)(shader) };
        return Err(PlatformError::Internal);
    }
    Ok(shader)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shader_selection_chooses_gles300_for_opengl_es_versions() {
        for ver in [
            "OpenGL ES 3.0 Mesa 24.3.1",
            "OpenGL ES 3.2 NVIDIA 550.54",
            "OpenGL ES-CM 3.0",
        ] {
            let (vert, frag) = select_shader_sources(Some(ver));
            assert!(
                vert.starts_with("#version 300 es\n"),
                "expected GLES vertex header for {ver:?}, got: {vert}"
            );
            assert!(
                frag.starts_with("#version 300 es\n"),
                "expected GLES fragment header for {ver:?}, got: {frag}"
            );
            assert!(vert.contains("precision mediump float;"));
            assert!(frag.contains("precision mediump float;"));
            assert!(vert.contains("uniform vec2 u_viewport;"));
            assert!(frag.contains("uniform sampler2D u_atlas;"));
        }
    }

    #[test]
    fn shader_selection_chooses_gl330_core_for_desktop_opengl_versions() {
        for ver in [
            "3.3 ATI-4.8.101",
            "4.1 Metal - 88",
            "3.3.0 NVIDIA 560.70",
            "4.6.0 - Build 31.0.101",
        ] {
            let (vert, frag) = select_shader_sources(Some(ver));
            assert!(
                vert.starts_with("#version 330 core\n"),
                "expected GL 3.3 Core vertex header for {ver:?}, got: {vert}"
            );
            assert!(
                frag.starts_with("#version 330 core\n"),
                "expected GL 3.3 Core fragment header for {ver:?}, got: {frag}"
            );
            assert!(!vert.contains("precision mediump float;"));
            assert!(!frag.contains("precision mediump float;"));
            assert!(vert.contains("uniform vec2 u_viewport;"));
            assert!(frag.contains("uniform sampler2D u_atlas;"));
        }
    }

    #[test]
    fn shader_selection_fallback_when_version_unavailable_matches_os_default() {
        let (vert, frag) = select_shader_sources(None);
        if cfg!(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "android"
        )) {
            assert!(vert.starts_with("#version 300 es\n"));
            assert!(frag.starts_with("#version 300 es\n"));
        } else {
            assert!(vert.starts_with("#version 330 core\n"));
            assert!(frag.starts_with("#version 330 core\n"));
        }
    }
}
