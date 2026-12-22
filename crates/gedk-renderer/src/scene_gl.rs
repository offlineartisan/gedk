//! Dual GLES 3.0 / OpenGL 3.3 Core pull-based 2D GPU backend for [`crate::scene::Scene`],
//! powered by the freestanding C11 pull-renderer core (`csrc/pull_scene.c`) via zero-copy FFI.
//!
//! Architecture:
//! - Unified 10-texel (`40`-float, `160`-byte) `GL_RGBA32F` primitive data texture pulled in the
//!   vertex shader and passed to the fragment shader in flat varyings (zero per-fragment table
//!   fetches and zero `glVertexAttribPointer` / `glVertexAttribDivisor` churn).
//! - Interleaved quads, Gaussian shadows, solid/wavy underlines, and sprites sharing a texture
//!   coalesce into a single `glDrawArraysInstanced` call.
//! - GPU Slug quadratic Bézier curve-tile path rendering pulls tiles from the same primitive
//!   texture and evaluates curves from a differentially uploaded `GL_RGBA32F` curve texture.
//! - Analytically anti-aliased triangle-mesh paths stream through a differentially uploaded VBO.
//!
//! Initialized lazily on the first [`crate::Frame::draw_scene`] call so callers using only
//! legacy `Renderer2D` methods pay zero startup shader compilation or buffer allocation cost.

use std::alloc::{Layout, alloc, dealloc, realloc};
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::ptr::NonNull;

use gedk_platform::app::PlatformApp;
use gedk_platform::error::{PlatformError, Result};
pub use gedk_platform::render::PendingRegionPixels;
use crate::glyph_atlas::{AtlasEntry, OkitGlyphLutEntry, try_pack_uv_f16};
use crate::windowed::{
    GL_CLAMP_TO_EDGE, GL_COLOR_ATTACHMENT0, GL_COLOR_BUFFER_BIT, GL_FRAMEBUFFER,
    GL_FRAMEBUFFER_COMPLETE, GL_LINEAR, GL_RGBA, GL_TEXTURE0, GL_TEXTURE_2D,
    GL_TEXTURE_MAG_FILTER, GL_TEXTURE_MIN_FILTER, GL_TEXTURE_WRAP_S, GL_TEXTURE_WRAP_T,
    GL_UNPACK_ALIGNMENT, GL_UNSIGNED_BYTE, GL_VERSION, GLenum, GLint, GLsizei, GLuint, GlFns,
    SINGLE_SHARED_GL_CONTEXT,
};
use gedk_platform::scene::{
    AtlasTile, BorderStyle, Corners, Edges, GradientColorSpace, ImageId, MonochromeSprite,
    PathCurve, PathPaint, PathTile, PathVertex, PolychromeSprite, PrimitiveBatch, QuadBackground,
    Scene, TransformationMatrix,
};
use gedk_platform::types::Rect;

#[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
const GL_EXTENSIONS: GLenum = 0x1F03;
#[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
const GL_NUM_EXTENSIONS: GLenum = 0x821D;

pub(crate) const OKIT_PULL_ABI_VERSION: u32 = 2;
pub(crate) const OKIT_PRIM_FLOATS: usize = 32;
#[cfg(test)]
pub(crate) const OKIT_PRIM_STRIDE_BYTES: usize = OKIT_PRIM_FLOATS * std::mem::size_of::<f32>();

pub(crate) const OKIT_DRAW_UBER: u32 = 0;
pub(crate) const OKIT_DRAW_PATH_TILE: u32 = 1;
pub(crate) const OKIT_DRAW_PATH: u32 = 2;

const OKIT_FLAG_HAS_BORDER: u32 = 128;
const OKIT_FLAG_HAS_RADII: u32 = 256;
const OKIT_FLAG_HAS_MASK: u32 = 512;
const OKIT_FLAG_UNIFORM_RADII: u32 = 1024;
const OKIT_FLAG_HOT_UV: u32 = 2048;
const OKIT_FLAG_PATHTILE_EXTRA_BACKDROP: u32 = 1024;
const OKIT_PATHTILE_BACKDROP_BIAS: i32 = 2048;

const ALLOC_HEADER_BYTES: usize = 16;
const ALLOC_ALIGN: usize = 16;

// =========================================================================
// Freestanding C11 Allocator Hooks (backed by Rust's global allocator)
// =========================================================================

#[unsafe(no_mangle)]
pub extern "C" fn okit_c_alloc(size: usize) -> *mut c_void {
    let payload = size.max(1);
    let Some(total) = ALLOC_HEADER_BYTES.checked_add(payload) else {
        return std::ptr::null_mut();
    };
    let Ok(layout) = Layout::from_size_align(total, ALLOC_ALIGN) else {
        return std::ptr::null_mut();
    };
    // SAFETY: `total >= 16` and `ALLOC_ALIGN` is a non-zero power of two.
    let base = unsafe { alloc(layout) };
    if base.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: `base` is 16-byte aligned with at least 16 header bytes.
    unsafe {
        base.cast::<usize>().write(payload);
        base.add(ALLOC_HEADER_BYTES).cast::<c_void>()
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn okit_c_free(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    // SAFETY: `ptr` was returned by `okit_c_alloc` or `okit_c_realloc` with a 16-byte size header.
    unsafe {
        let base = ptr.cast::<u8>().sub(ALLOC_HEADER_BYTES);
        let payload = base.cast::<usize>().read();
        let total = ALLOC_HEADER_BYTES + payload;
        let layout = Layout::from_size_align_unchecked(total, ALLOC_ALIGN);
        dealloc(base, layout);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn okit_c_realloc(ptr: *mut c_void, new_size: usize) -> *mut c_void {
    if ptr.is_null() {
        return okit_c_alloc(new_size);
    }
    if new_size == 0 {
        okit_c_free(ptr);
        return std::ptr::null_mut();
    }
    let Some(new_total) = ALLOC_HEADER_BYTES.checked_add(new_size) else {
        return std::ptr::null_mut();
    };
    if Layout::from_size_align(new_total, ALLOC_ALIGN).is_err() {
        return std::ptr::null_mut();
    }
    // SAFETY: `ptr` was allocated with `ALLOC_HEADER_BYTES` prefix at alignment `ALLOC_ALIGN`.
    unsafe {
        let base = ptr.cast::<u8>().sub(ALLOC_HEADER_BYTES);
        let old_payload = base.cast::<usize>().read();
        let old_layout =
            Layout::from_size_align_unchecked(ALLOC_HEADER_BYTES + old_payload, ALLOC_ALIGN);
        let new_base = realloc(base, old_layout, new_total);
        if new_base.is_null() {
            return std::ptr::null_mut();
        }
        new_base.cast::<usize>().write(new_size);
        new_base.add(ALLOC_HEADER_BYTES).cast::<c_void>()
    }
}

// =========================================================================
// C11 Pull-Renderer FFI Declarations (matches csrc/pull_scene.h 1:1)
// =========================================================================

#[repr(C, align(16))]
#[derive(Copy, Clone)]
pub(crate) struct OkitPullPrim {
    pub f: [f32; OKIT_PRIM_FLOATS],
}

#[repr(C, align(16))]
#[derive(Copy, Clone, Default)]
pub(crate) struct OkitHotPrim {
    pub bx: f32,
    pub by: f32,
    pub bw: f32,
    pub bh: f32,
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
    pub flags_and_ext: u32,
    pub aux: f32,
    pub aux2: u32,
    pub aux3: u32,
}

#[repr(C, align(16))]
#[derive(Copy, Clone)]
pub(crate) struct OkitColdExt {
    pub c: [f32; 20],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct OkitPathVertex {
    pub pos: [f32; 2],
    pub mask: [f32; 4],
    pub color: [f32; 4],
    pub aa: [f32; 3],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct OkitDrawOp {
    pub kind: u32,
    pub start: u32,
    pub count: u32,
    pub texture: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct OkitRetainedKey {
    pub scene_id: u64,
    pub scene_revision: u64,
    pub image_epoch: u64,
    pub atlas_epoch: u64,
    pub sprite_epoch: u64,
    pub scale_bits: u32,
    pub _pad: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct OkitViewport {
    pub logical_w: f32,
    pub logical_h: f32,
    pub phys_w: f32,
    pub phys_h: f32,
    pub scale_factor: f32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct OkitSubmitStats {
    pub draw_calls: usize,
    pub instance_bytes: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct OkitAbiInfo {
    pub abi_version: u32,
    pub prim_size: u32,
    pub prim_align: u32,
    pub path_vertex_size: u32,
    pub path_vertex_align: u32,
    pub path_curve_size: u32,
    pub path_curve_align: u32,
    pub draw_op_size: u32,
    pub draw_op_align: u32,
    pub retained_key_size: u32,
    pub viewport_size: u32,
    pub submit_stats_size: u32,
}

#[repr(C)]
struct OkitPullRenderer {
    _private: [u8; 0],
}

type OkitGlGetProcFn =
    unsafe extern "C" fn(user_data: *mut c_void, name: *const c_char) -> *mut c_void;

#[repr(C)]
#[derive(Copy, Clone)]
struct OkitQuadSoa {
    bx: *const f32,
    by: *const f32,
    bw: *const f32,
    bh: *const f32,
    mx: *const f32,
    my: *const f32,
    mw: *const f32,
    mh: *const f32,
    payload: *const gedk_platform::scene::QuadFastPayload,
    count: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
struct OkitCullResult {
    packed_count: u32,
    culled_count: u32,
    cold_count: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct OkitGlyphRunDesc {
    x: *const f32,
    y: *const f32,
    glyph_index: *const i32,
    start: u32,
    count: u32,
    color: [f32; 4],
    mask: [f32; 4],
    vw: f32,
    vh: f32,
    scroll_x: f32,
    scroll_y: f32,
    device_scale: f32,
    glyph_scale: f32,
    coarse_margin: f32,
    cull_enabled: bool,
    subpixel_phase: bool,
    contrast_gamma: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct OkitGlyphPackResult {
    pub packed_count: u32,
    pub culled_count: u32,
    pub cold_count: u32,
    pub next_index: u32,
    pub miss_phased_gid: i32,
    pub miss_lut_slot: u32,
    pub missed: u32,
}

unsafe extern "C" {
    pub(crate) fn okit_pull_abi_layout(out: *mut OkitAbiInfo);
    pub(crate) fn okit_pull_hotcold_abi_layout(
        hot_size: *mut u32,
        hot_align: *mut u32,
        cold_size: *mut u32,
        cold_align: *mut u32,
    );
    fn okit_pull_create(
        get_proc: OkitGlGetProcFn,
        user_data: *mut c_void,
        is_gles: bool,
        shared_gl_context: bool,
    ) -> *mut OkitPullRenderer;
    fn okit_pull_destroy(r: *mut OkitPullRenderer);
    fn okit_pull_destroy_context_lost(r: *mut OkitPullRenderer);
    fn okit_pull_upload_curves(
        r: *mut OkitPullRenderer,
        curves: *const PathCurve,
        curve_count: usize,
    ) -> usize;
    fn okit_pull_submit_batch(
        r: *mut OkitPullRenderer,
        vp: *const OkitViewport,
        hot_prims: *const OkitHotPrim,
        prim_count: usize,
        cold_exts: *const OkitColdExt,
        cold_count: usize,
        path_verts: *const OkitPathVertex,
        path_vert_count: usize,
        ops: *const OkitDrawOp,
        op_count: usize,
        retain_key: *const OkitRetainedKey,
    ) -> OkitSubmitStats;
    fn okit_pull_replay_retained(
        r: *mut OkitPullRenderer,
        key: *const OkitRetainedKey,
        vp: *const OkitViewport,
        out_draw_calls: *mut usize,
    ) -> bool;
    fn okit_pull_save_empty_retained(
        r: *mut OkitPullRenderer,
        key: *const OkitRetainedKey,
        vp: *const OkitViewport,
    );
    fn okit_pull_fence_frame(r: *mut OkitPullRenderer);
    fn okit_pull_set_gl_state_owned(r: *mut OkitPullRenderer, owned: bool);
    fn okit_pull_invalidate_gl_state(r: *mut OkitPullRenderer);
    fn okit_pull_has_gpu_cull(r: *const OkitPullRenderer) -> bool;
    fn okit_pull_gpu_cull_threshold(r: *const OkitPullRenderer) -> u32;
    fn okit_pull_set_gpu_cull_threshold(r: *mut OkitPullRenderer, min_prims: u32);
    fn okit_pull_submit_retained_gpu_scene(
        r: *mut OkitPullRenderer,
        vp: *const OkitViewport,
        scroll_x: f32,
        scroll_y: f32,
        hot_prims: *const OkitHotPrim,
        prim_count: usize,
        cold_exts: *const OkitColdExt,
        cold_count: usize,
        ops: *const OkitDrawOp,
        op_count: usize,
        retain_key: *const OkitRetainedKey,
    ) -> OkitSubmitStats;
    fn okit_pull_replay_retained_scrolled(
        r: *mut OkitPullRenderer,
        key: *const OkitRetainedKey,
        vp: *const OkitViewport,
        scroll_x: f32,
        scroll_y: f32,
        out_draw_calls: *mut usize,
    ) -> bool;
    fn okit_cull_pack_quads_soa(
        soa: *const OkitQuadSoa,
        vw: f32,
        vh: f32,
        aa_pad: f32,
        cull_enabled: bool,
        scroll_x: f32,
        scroll_y: f32,
        out_hot: *mut OkitHotPrim,
        out_cold: *mut OkitColdExt,
        cold_base: u32,
    ) -> OkitCullResult;
    fn okit_pack_glyph_run_soa(
        desc: *const OkitGlyphRunDesc,
        lut: *const OkitGlyphLutEntry,
        out_hot: *mut OkitHotPrim,
        out_cold: *mut OkitColdExt,
        cold_base: u32,
        cold_cap: u32,
    ) -> OkitGlyphPackResult;
}

fn verify_c11_abi_layout() {
    let mut info = OkitAbiInfo::default();
    unsafe { okit_pull_abi_layout(&mut info) };
    debug_assert_eq!(info.abi_version, OKIT_PULL_ABI_VERSION);
    debug_assert_eq!(info.prim_size as usize, std::mem::size_of::<OkitPullPrim>());
    debug_assert_eq!(
        info.prim_align as usize,
        std::mem::align_of::<OkitPullPrim>()
    );
    debug_assert_eq!(
        info.path_vertex_size as usize,
        std::mem::size_of::<OkitPathVertex>()
    );
    debug_assert_eq!(
        info.path_vertex_align as usize,
        std::mem::align_of::<OkitPathVertex>()
    );
    debug_assert_eq!(
        info.path_curve_size as usize,
        std::mem::size_of::<PathCurve>()
    );
    debug_assert_eq!(
        info.path_curve_align as usize,
        std::mem::align_of::<PathCurve>()
    );
    debug_assert_eq!(
        info.draw_op_size as usize,
        std::mem::size_of::<OkitDrawOp>()
    );
    debug_assert_eq!(
        info.draw_op_align as usize,
        std::mem::align_of::<OkitDrawOp>()
    );
    debug_assert_eq!(
        info.retained_key_size as usize,
        std::mem::size_of::<OkitRetainedKey>()
    );
    debug_assert_eq!(
        info.viewport_size as usize,
        std::mem::size_of::<OkitViewport>()
    );
    debug_assert_eq!(
        info.submit_stats_size as usize,
        std::mem::size_of::<OkitSubmitStats>()
    );
}

unsafe extern "C" fn gl_loader_trampoline<F: FnMut(&str) -> *const c_void>(
    user_data: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    if user_data.is_null() || name.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: `user_data` points to the live closure on the caller's stack for the duration of
    // `okit_pull_create`, and `name` is a static NUL-terminated ASCII GL proc name.
    let loader = unsafe { &mut *(user_data as *mut F) };
    let Ok(name_str) = (unsafe { CStr::from_ptr(name) }).to_str() else {
        return std::ptr::null_mut();
    };
    loader(name_str) as *mut c_void
}

// =========================================================================
// Public Telemetry & Image Types
// =========================================================================

#[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
pub(crate) fn has_gl_extension_with(
    get_proc: &mut impl FnMut(&str) -> *const c_void,
    target: &str,
) -> bool {
    let get_iv_ptr = get_proc("glGetIntegerv");
    let get_si_ptr = get_proc("glGetStringi");
    if get_iv_ptr.is_null() || get_si_ptr.is_null() {
        return false;
    }
    let gl_get_integerv: unsafe extern "C" fn(GLenum, *mut GLint) =
        unsafe { std::mem::transmute(get_iv_ptr) };
    let gl_get_stringi: unsafe extern "C" fn(GLenum, GLuint) -> *const c_char =
        unsafe { std::mem::transmute(get_si_ptr) };
    let mut count: GLint = 0;
    unsafe { gl_get_integerv(GL_NUM_EXTENSIONS, &mut count) };
    if count <= 0 {
        return false;
    }
    for i in 0..(count as GLuint) {
        let ptr = unsafe { gl_get_stringi(GL_EXTENSIONS, i) };
        if !ptr.is_null() && unsafe { CStr::from_ptr(ptr) }.to_bytes() == target.as_bytes() {
            return true;
        }
    }
    false
}

pub(crate) fn is_gles_context(gl_version: Option<&str>) -> bool {
    match gl_version {
        Some(ver) => ver.starts_with("OpenGL ES"),
        None => cfg!(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "android"
        )),
    }
}

pub(crate) struct RegisteredMonochromeSprite {
    pub width: u32,
    pub height: u32,
    pub alpha_pixels: Vec<u8>,
}

pub(crate) struct PendingImageRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub pixels: PendingRegionPixels,
}

pub(crate) enum RgbaPixelStorage {
    Owned(Vec<u8>),
    Shared(std::sync::Arc<[u8]>),
}

impl RgbaPixelStorage {
    #[inline]
    pub(crate) fn as_slice(&self) -> &[u8] {
        match self {
            Self::Owned(v) => v.as_slice(),
            Self::Shared(a) => a,
        }
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    #[inline]
    fn len(&self) -> usize {
        self.as_slice().len()
    }

    #[inline]
    fn as_ptr(&self) -> *const u8 {
        self.as_slice().as_ptr()
    }

    /// Overwrites storage with `bytes`, reusing any existing owned `Vec` allocation to avoid
    /// multi-megabyte `mmap`/`munmap` churn on repeated full-frame updates.
    fn copy_from_slice(&mut self, bytes: &[u8]) {
        match self {
            Self::Owned(v) => {
                v.clear();
                v.extend_from_slice(bytes);
            }
            Self::Shared(_) => {
                *self = Self::Owned(bytes.to_vec());
            }
        }
    }
}

pub(crate) struct RegisteredRgbaImage {
    pub width: u32,
    pub height: u32,
    pub rgba_pixels: RgbaPixelStorage,
    pub gl_tex: Option<GLuint>,
    pub uploaded_size: (u32, u32),
    pub dirty: bool,
    pub pending_regions: Vec<PendingImageRegion>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) struct RetainedSceneKey {
    pub scene_id: u64,
    pub scene_revision: u64,
    pub image_epoch: u64,
    pub atlas_epoch: u64,
    pub sprite_epoch: u64,
    /// Device scale factor bits used when snapping glyph origins into the primitive buffer.
    pub scale_bits: u32,
}

impl RetainedSceneKey {
    #[inline]
    fn to_ffi(self) -> OkitRetainedKey {
        OkitRetainedKey {
            scene_id: self.scene_id,
            scene_revision: self.scene_revision,
            image_epoch: self.image_epoch,
            atlas_epoch: self.atlas_epoch,
            sprite_epoch: self.sprite_epoch,
            scale_bits: self.scale_bits,
            _pad: 0,
        }
    }
}

// =========================================================================
// SceneGlState (Owned Handle to C11 Pull-Based Renderer Core)
// =========================================================================

pub(crate) struct SceneGlState {
    core: Option<NonNull<OkitPullRenderer>>,
}

impl SceneGlState {
    pub(crate) fn initialize(app: &PlatformApp, gl: &GlFns) -> Result<Self> {
        let gl_version = app.gl_get_string(GL_VERSION);
        Self::initialize_with_loader(gl, gl_version.as_deref(), |name| app.gl_proc_address(name))
    }

    pub(crate) fn initialize_with_loader<F: FnMut(&str) -> *const c_void>(
        _gl: &GlFns,
        gl_version: Option<&str>,
        mut get_proc: F,
    ) -> Result<Self> {
        verify_c11_abi_layout();
        let use_gles = is_gles_context(gl_version);
        let raw = unsafe {
            okit_pull_create(
                gl_loader_trampoline::<F>,
                (&mut get_proc as *mut F) as *mut c_void,
                use_gles,
                SINGLE_SHARED_GL_CONTEXT,
            )
        };
        let core = NonNull::new(raw).ok_or(PlatformError::Internal)?;
        Ok(Self { core: Some(core) })
    }

    pub(crate) fn try_draw_retained_scene(
        &mut self,
        _gl: &GlFns,
        key: RetainedSceneKey,
        viewport: (f32, f32),
        phys_viewport: (f32, f32),
        scale_factor: f32,
    ) -> Option<usize> {
        let core = self.core?;
        let ffi_key = key.to_ffi();
        let vp = OkitViewport {
            logical_w: viewport.0,
            logical_h: viewport.1,
            phys_w: phys_viewport.0,
            phys_h: phys_viewport.1,
            scale_factor,
        };
        let mut draw_calls = 0usize;
        let hit =
            unsafe { okit_pull_replay_retained(core.as_ptr(), &ffi_key, &vp, &mut draw_calls) };
        hit.then_some(draw_calls)
    }

    pub(crate) fn fence_frame(&mut self) {
        if let Some(core) = self.core {
            unsafe { okit_pull_fence_frame(core.as_ptr()) };
        }
    }

    pub(crate) fn set_gl_state_owned(&mut self, owned: bool) {
        if let Some(core) = self.core {
            unsafe { okit_pull_set_gl_state_owned(core.as_ptr(), owned) };
        }
    }

    pub(crate) fn invalidate_gl_state(&mut self) {
        if let Some(core) = self.core {
            unsafe { okit_pull_invalidate_gl_state(core.as_ptr()) };
        }
    }

    pub(crate) fn has_gpu_cull(&self) -> bool {
        self.core
            .is_some_and(|core| unsafe { okit_pull_has_gpu_cull(core.as_ptr()) })
    }

    pub(crate) fn gpu_cull_threshold(&self) -> usize {
        self.core.map_or(
            4096,
            |core| unsafe { okit_pull_gpu_cull_threshold(core.as_ptr()) } as usize,
        )
    }

    pub(crate) fn set_gpu_cull_threshold(&mut self, min_prims: usize) {
        if let Some(core) = self.core {
            let clamped = min_prims.min(u32::MAX as usize) as u32;
            unsafe { okit_pull_set_gpu_cull_threshold(core.as_ptr(), clamped) };
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_draw_retained_scene_scrolled(
        &mut self,
        _gl: &GlFns,
        key: RetainedSceneKey,
        viewport: (f32, f32),
        phys_viewport: (f32, f32),
        scale_factor: f32,
        scroll_offset: [f32; 2],
    ) -> Option<usize> {
        let core = self.core?;
        let ffi_key = key.to_ffi();
        let vp = OkitViewport {
            logical_w: viewport.0,
            logical_h: viewport.1,
            phys_w: phys_viewport.0,
            phys_h: phys_viewport.1,
            scale_factor,
        };
        let mut draw_calls = 0usize;
        let hit = unsafe {
            okit_pull_replay_retained_scrolled(
                core.as_ptr(),
                &ffi_key,
                &vp,
                scroll_offset[0],
                scroll_offset[1],
                &mut draw_calls,
            )
        };
        hit.then_some(draw_calls)
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_retained_gpu_scene(
        &mut self,
        viewport: (f32, f32),
        phys_viewport: (f32, f32),
        scale_factor: f32,
        scroll_offset: [f32; 2],
        hot_prims: &[OkitHotPrim],
        cold_exts: &[OkitColdExt],
        ops: &[OkitDrawOp],
        retain_as: RetainedSceneKey,
    ) -> (usize, usize) {
        let Some(core) = self.core else {
            return (0, 0);
        };
        let vp = OkitViewport {
            logical_w: viewport.0,
            logical_h: viewport.1,
            phys_w: phys_viewport.0,
            phys_h: phys_viewport.1,
            scale_factor,
        };
        let retain_ffi = retain_as.to_ffi();
        let cold_ptr = if cold_exts.is_empty() {
            std::ptr::null()
        } else {
            cold_exts.as_ptr()
        };
        let stats = unsafe {
            okit_pull_submit_retained_gpu_scene(
                core.as_ptr(),
                &vp,
                scroll_offset[0],
                scroll_offset[1],
                hot_prims.as_ptr(),
                hot_prims.len(),
                cold_ptr,
                cold_exts.len(),
                ops.as_ptr(),
                ops.len(),
                &retain_ffi,
            )
        };
        (stats.draw_calls, stats.instance_bytes)
    }

    fn save_empty_retained_scene(
        &mut self,
        key: RetainedSceneKey,
        viewport: (f32, f32),
        phys_viewport: (f32, f32),
        scale_factor: f32,
    ) {
        if let Some(core) = self.core {
            let ffi_key = key.to_ffi();
            let vp = OkitViewport {
                logical_w: viewport.0,
                logical_h: viewport.1,
                phys_w: phys_viewport.0,
                phys_h: phys_viewport.1,
                scale_factor,
            };
            unsafe { okit_pull_save_empty_retained(core.as_ptr(), &ffi_key, &vp) };
        }
    }

    fn upload_path_curves(&mut self, curves: &[PathCurve]) -> usize {
        let Some(core) = self.core else {
            return 0;
        };
        if curves.is_empty() {
            return 0;
        }
        unsafe { okit_pull_upload_curves(core.as_ptr(), curves.as_ptr(), curves.len()) }
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_pull_batch(
        &mut self,
        viewport: (f32, f32),
        phys_viewport: (f32, f32),
        scale_factor: f32,
        hot_prims: &[OkitHotPrim],
        cold_exts: &[OkitColdExt],
        path_verts: &[OkitPathVertex],
        ops: &[OkitDrawOp],
        retain_as: Option<RetainedSceneKey>,
    ) -> (usize, usize) {
        let Some(core) = self.core else {
            return (0, 0);
        };
        let vp = OkitViewport {
            logical_w: viewport.0,
            logical_h: viewport.1,
            phys_w: phys_viewport.0,
            phys_h: phys_viewport.1,
            scale_factor,
        };
        let retain_ffi = retain_as.map(RetainedSceneKey::to_ffi);
        let retain_ptr = retain_ffi
            .as_ref()
            .map_or(std::ptr::null(), |k| k as *const OkitRetainedKey);
        let cold_ptr = if cold_exts.is_empty() {
            std::ptr::null()
        } else {
            cold_exts.as_ptr()
        };
        let stats = unsafe {
            okit_pull_submit_batch(
                core.as_ptr(),
                &vp,
                hot_prims.as_ptr(),
                hot_prims.len(),
                cold_ptr,
                cold_exts.len(),
                path_verts.as_ptr(),
                path_verts.len(),
                ops.as_ptr(),
                ops.len(),
                retain_ptr,
            )
        };
        (stats.draw_calls, stats.instance_bytes)
    }

    /// Clears an RGBA8 texture to transparent black directly on the GPU via a temporary FBO
    /// (zero CPU allocation / upload), falling back to a single `glTexSubImage2D` if the
    /// driver rejects FBO attachment. Restores `restore_fbo` before returning.
    pub(crate) fn clear_rgba_texture_gpu(
        gl: &GlFns,
        tex: GLuint,
        width: u32,
        height: u32,
        restore_fbo: GLuint,
    ) {
        let mut fbo: GLuint = 0;
        let mut cleared = false;
        unsafe {
            (gl.glGenFramebuffers)(1, &mut fbo);
            if fbo != 0 {
                (gl.glBindFramebuffer)(GL_FRAMEBUFFER, fbo);
                (gl.glFramebufferTexture2D)(
                    GL_FRAMEBUFFER,
                    GL_COLOR_ATTACHMENT0,
                    GL_TEXTURE_2D,
                    tex,
                    0,
                );
                if (gl.glCheckFramebufferStatus)(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE {
                    (gl.glClearColor)(0.0, 0.0, 0.0, 0.0);
                    (gl.glClear)(GL_COLOR_BUFFER_BIT);
                    cleared = true;
                }
                (gl.glBindFramebuffer)(GL_FRAMEBUFFER, restore_fbo);
                (gl.glDeleteFramebuffers)(1, &fbo);
            }
        }
        if !cleared {
            let empty = vec![0u8; (width as usize) * (height as usize) * 4];
            unsafe {
                (gl.glActiveTexture)(GL_TEXTURE0);
                (gl.glBindTexture)(GL_TEXTURE_2D, tex);
                (gl.glPixelStorei)(GL_UNPACK_ALIGNMENT, 1);
                (gl.glTexSubImage2D)(
                    GL_TEXTURE_2D,
                    0,
                    0,
                    0,
                    width as GLsizei,
                    height as GLsizei,
                    GL_RGBA,
                    GL_UNSIGNED_BYTE,
                    empty.as_ptr() as *const c_void,
                );
            }
        }
    }

    pub(crate) fn ensure_image_texture(
        gl: &GlFns,
        img: &mut RegisteredRgbaImage,
        restore_fbo: GLuint,
        a8_expand_scratch: &mut Vec<u8>,
    ) -> (GLuint, bool, usize, bool) {
        let mut cleared_via_fbo = false;
        let mut uploaded_bytes = 0usize;
        let mut gl_tex_touched = false;
        let tex = if let Some(tex) = img.gl_tex {
            if img.dirty {
                gl_tex_touched = true;
                unsafe {
                    (gl.glActiveTexture)(GL_TEXTURE0);
                    (gl.glBindTexture)(GL_TEXTURE_2D, tex);
                    (gl.glPixelStorei)(GL_UNPACK_ALIGNMENT, 1);
                    if img.uploaded_size == (img.width, img.height) && !img.rgba_pixels.is_empty() {
                        (gl.glTexSubImage2D)(
                            GL_TEXTURE_2D,
                            0,
                            0,
                            0,
                            img.width as GLsizei,
                            img.height as GLsizei,
                            GL_RGBA,
                            GL_UNSIGNED_BYTE,
                            img.rgba_pixels.as_ptr() as *const c_void,
                        );
                        uploaded_bytes += img.rgba_pixels.len();
                    } else {
                        let ptr = if img.rgba_pixels.is_empty() {
                            std::ptr::null()
                        } else {
                            img.rgba_pixels.as_ptr() as *const c_void
                        };
                        (gl.glTexImage2D)(
                            GL_TEXTURE_2D,
                            0,
                            GL_RGBA as GLint,
                            img.width as GLsizei,
                            img.height as GLsizei,
                            0,
                            GL_RGBA,
                            GL_UNSIGNED_BYTE,
                            ptr,
                        );
                        uploaded_bytes += img.rgba_pixels.len();
                        img.uploaded_size = (img.width, img.height);
                        if img.rgba_pixels.is_empty() {
                            Self::clear_rgba_texture_gpu(
                                gl,
                                tex,
                                img.width,
                                img.height,
                                restore_fbo,
                            );
                            cleared_via_fbo = true;
                        }
                    }
                }
                img.dirty = false;
            }
            tex
        } else {
            gl_tex_touched = true;
            let mut tex: GLuint = 0;
            unsafe {
                (gl.glGenTextures)(1, &mut tex);
                (gl.glActiveTexture)(GL_TEXTURE0);
                (gl.glBindTexture)(GL_TEXTURE_2D, tex);
                (gl.glTexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
                (gl.glTexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
                (gl.glTexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
                (gl.glTexParameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
                (gl.glPixelStorei)(GL_UNPACK_ALIGNMENT, 1);
                let ptr = if img.rgba_pixels.is_empty() {
                    std::ptr::null()
                } else {
                    img.rgba_pixels.as_ptr() as *const c_void
                };
                (gl.glTexImage2D)(
                    GL_TEXTURE_2D,
                    0,
                    GL_RGBA as GLint,
                    img.width as GLsizei,
                    img.height as GLsizei,
                    0,
                    GL_RGBA,
                    GL_UNSIGNED_BYTE,
                    ptr,
                );
                uploaded_bytes += img.rgba_pixels.len();
                if img.rgba_pixels.is_empty() {
                    Self::clear_rgba_texture_gpu(gl, tex, img.width, img.height, restore_fbo);
                    cleared_via_fbo = true;
                }
            }
            img.gl_tex = Some(tex);
            img.uploaded_size = (img.width, img.height);
            img.dirty = false;
            tex
        };

        if !img.pending_regions.is_empty() {
            gl_tex_touched = true;
            unsafe {
                (gl.glActiveTexture)(GL_TEXTURE0);
                (gl.glBindTexture)(GL_TEXTURE_2D, tex);
                (gl.glPixelStorei)(GL_UNPACK_ALIGNMENT, 1);
                for region in img.pending_regions.drain(..) {
                    if region.width == 0 || region.height == 0 {
                        continue;
                    }
                    let upload_slice: &[u8] = match &region.pixels {
                        PendingRegionPixels::Rgba8(rgba) => rgba.as_slice(),
                        PendingRegionPixels::Alpha8(alpha) => {
                            a8_expand_scratch.clear();
                            a8_expand_scratch.reserve(alpha.len() * 4);
                            for &a in alpha {
                                a8_expand_scratch.extend_from_slice(&[255, 255, 255, a]);
                            }
                            a8_expand_scratch.as_slice()
                        }
                    };
                    (gl.glTexSubImage2D)(
                        GL_TEXTURE_2D,
                        0,
                        region.x as GLint,
                        region.y as GLint,
                        region.width as GLsizei,
                        region.height as GLsizei,
                        GL_RGBA,
                        GL_UNSIGNED_BYTE,
                        upload_slice.as_ptr() as *const c_void,
                    );
                    uploaded_bytes += upload_slice.len();
                }
            }
        }
        (tex, cleared_via_fbo, uploaded_bytes, gl_tex_touched)
    }

    pub(crate) fn destroy(&mut self, gl: &GlFns, images: &mut RgbaImageRegistry) {
        images.destroy_textures(gl);
        if let Some(core) = self.core.take() {
            unsafe { okit_pull_destroy(core.as_ptr()) };
        }
    }

    /// Drops all GPU handle references after an OS context loss (e.g. Android `EGL_CONTEXT_LOST`
    /// or surface teardown) without invoking `glDelete*` against dead handles. CPU-side image
    /// backing buffers are retained and marked dirty so they re-upload automatically once a new
    /// context is initialized.
    pub(crate) fn handle_context_lost(&mut self, images: &mut RgbaImageRegistry) {
        images.invalidate_gpu_textures();
        if let Some(core) = self.core.take() {
            unsafe { okit_pull_destroy_context_lost(core.as_ptr()) };
        }
    }
}

// =========================================================================
// Shared GPU RGBA8 Image Registry
// =========================================================================

/// Shared GPU RGBA8 image registry used by both windowed [`crate::Renderer2D`] and offscreen
/// [`crate::OffscreenGlRenderer`].
pub(crate) struct RgbaImageRegistry {
    next_id: u64,
    images: HashMap<u64, RegisteredRgbaImage>,
    uploaded_bytes: usize,
    a8_expand_scratch: Vec<u8>,
    mutation_epoch: u64,
    gl_tex_touched: bool,
}

impl RgbaImageRegistry {
    pub(crate) fn new() -> Self {
        Self {
            next_id: 1,
            images: HashMap::new(),
            uploaded_bytes: 0,
            a8_expand_scratch: Vec::new(),
            mutation_epoch: 0,
            gl_tex_touched: false,
        }
    }

    pub(crate) const fn mutation_epoch(&self) -> u64 {
        self.mutation_epoch
    }

    #[inline]
    fn bump_mutation_epoch(&mut self) {
        self.mutation_epoch = self.mutation_epoch.wrapping_add(1);
    }

    pub(crate) fn register_rgba_image(
        &mut self,
        width: u32,
        height: u32,
        rgba_pixels: &[u8],
    ) -> Result<ImageId> {
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if width == 0 || height == 0 || rgba_pixels.len() != expected {
            return Err(PlatformError::InvalidArgument(format!(
                "invalid RGBA image dimensions {width}x{height} for {} bytes",
                rgba_pixels.len()
            )));
        }
        let id = self.next_id;
        self.next_id += 1;
        self.images.insert(
            id,
            RegisteredRgbaImage {
                width,
                height,
                rgba_pixels: RgbaPixelStorage::Owned(rgba_pixels.to_vec()),
                gl_tex: None,
                uploaded_size: (0, 0),
                dirty: true,
                pending_regions: Vec::new(),
            },
        );
        self.bump_mutation_epoch();
        Ok(ImageId(id))
    }

    pub(crate) fn register_rgba_image_with_id(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba_pixels: &[u8],
    ) -> Result<()> {
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if width == 0 || height == 0 || rgba_pixels.len() != expected {
            return Err(PlatformError::InvalidArgument(format!(
                "invalid RGBA image dimensions {width}x{height} for {} bytes",
                rgba_pixels.len()
            )));
        }
        if let Some(existing) = self.images.get_mut(&id.0) {
            existing.width = width;
            existing.height = height;
            existing.rgba_pixels.copy_from_slice(rgba_pixels);
            existing.dirty = true;
            existing.pending_regions.clear();
        } else {
            self.images.insert(
                id.0,
                RegisteredRgbaImage {
                    width,
                    height,
                    rgba_pixels: RgbaPixelStorage::Owned(rgba_pixels.to_vec()),
                    gl_tex: None,
                    uploaded_size: (0, 0),
                    dirty: true,
                    pending_regions: Vec::new(),
                },
            );
        }
        self.bump_mutation_epoch();
        Ok(())
    }

    pub(crate) fn register_rgba_image_arc_with_id(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba_pixels: std::sync::Arc<[u8]>,
    ) -> Result<()> {
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if width == 0 || height == 0 || rgba_pixels.len() != expected {
            return Err(PlatformError::InvalidArgument(format!(
                "invalid RGBA image dimensions {width}x{height} for {} bytes",
                rgba_pixels.len()
            )));
        }
        if let Some(existing) = self.images.get_mut(&id.0) {
            existing.width = width;
            existing.height = height;
            existing.rgba_pixels = RgbaPixelStorage::Shared(rgba_pixels);
            existing.dirty = true;
            existing.pending_regions.clear();
        } else {
            self.images.insert(
                id.0,
                RegisteredRgbaImage {
                    width,
                    height,
                    rgba_pixels: RgbaPixelStorage::Shared(rgba_pixels),
                    gl_tex: None,
                    uploaded_size: (0, 0),
                    dirty: true,
                    pending_regions: Vec::new(),
                },
            );
        }
        self.bump_mutation_epoch();
        Ok(())
    }

    pub(crate) fn register_empty_rgba_image(&mut self, width: u32, height: u32) -> Result<ImageId> {
        if width == 0 || height == 0 {
            return Err(PlatformError::InvalidArgument(format!(
                "invalid empty RGBA image dimensions {width}x{height}"
            )));
        }
        let id = self.next_id;
        self.next_id += 1;
        self.images.insert(
            id,
            RegisteredRgbaImage {
                width,
                height,
                rgba_pixels: RgbaPixelStorage::Owned(Vec::new()),
                gl_tex: None,
                uploaded_size: (0, 0),
                dirty: true,
                pending_regions: Vec::new(),
            },
        );
        self.bump_mutation_epoch();
        Ok(ImageId(id))
    }

    pub(crate) fn update_rgba_image(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba_pixels: &[u8],
    ) -> Result<()> {
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if width == 0 || height == 0 || rgba_pixels.len() != expected {
            return Err(PlatformError::InvalidArgument(format!(
                "invalid RGBA image dimensions {width}x{height} for {} bytes",
                rgba_pixels.len()
            )));
        }
        let img = self
            .images
            .get_mut(&id.0)
            .ok_or_else(|| PlatformError::InvalidArgument(format!("unknown image id {}", id.0)))?;
        img.width = width;
        img.height = height;
        img.rgba_pixels.copy_from_slice(rgba_pixels);
        img.pending_regions.clear();
        img.dirty = true;
        self.bump_mutation_epoch();
        Ok(())
    }

    pub(crate) fn update_rgba_image_arc(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba_pixels: std::sync::Arc<[u8]>,
    ) -> Result<()> {
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if width == 0 || height == 0 || rgba_pixels.len() != expected {
            return Err(PlatformError::InvalidArgument(format!(
                "invalid RGBA image dimensions {width}x{height} for {} bytes",
                rgba_pixels.len()
            )));
        }
        let img = self
            .images
            .get_mut(&id.0)
            .ok_or_else(|| PlatformError::InvalidArgument(format!("unknown image id {}", id.0)))?;
        img.width = width;
        img.height = height;
        img.rgba_pixels = RgbaPixelStorage::Shared(rgba_pixels);
        img.pending_regions.clear();
        img.dirty = true;
        self.bump_mutation_epoch();
        Ok(())
    }

    pub(crate) fn update_rgba_image_region_owned(
        &mut self,
        id: ImageId,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        pixels: PendingRegionPixels,
    ) -> std::result::Result<(), (PlatformError, PendingRegionPixels)> {
        let (expected, label, actual_len) = match &pixels {
            PendingRegionPixels::Rgba8(b) => (
                (width as usize)
                    .saturating_mul(height as usize)
                    .saturating_mul(4),
                "RGBA",
                b.len(),
            ),
            PendingRegionPixels::Alpha8(b) => (
                (width as usize).saturating_mul(height as usize),
                "A8",
                b.len(),
            ),
        };
        if width == 0 || height == 0 || actual_len != expected {
            return Err((
                PlatformError::InvalidArgument(format!(
                    "invalid {label} region {width}x{height} for {actual_len} bytes"
                )),
                pixels,
            ));
        }
        let Some(img) = self.images.get_mut(&id.0) else {
            return Err((
                PlatformError::InvalidArgument(format!("unknown image id {}", id.0)),
                pixels,
            ));
        };
        if x.saturating_add(width) > img.width || y.saturating_add(height) > img.height {
            return Err((
                PlatformError::InvalidArgument(format!(
                    "{label} region ({x},{y})+{width}x{height} exceeds image {}x{}",
                    img.width, img.height
                )),
                pixels,
            ));
        }
        img.pending_regions.push(PendingImageRegion {
            x,
            y,
            width,
            height,
            pixels,
        });
        self.bump_mutation_epoch();
        Ok(())
    }

    pub(crate) fn update_rgba_image_region(
        &mut self,
        id: ImageId,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        rgba_pixels: &[u8],
    ) -> Result<()> {
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if width == 0 || height == 0 || rgba_pixels.len() != expected {
            return Err(PlatformError::InvalidArgument(format!(
                "invalid RGBA region {width}x{height} for {} bytes",
                rgba_pixels.len()
            )));
        }
        let img = self
            .images
            .get_mut(&id.0)
            .ok_or_else(|| PlatformError::InvalidArgument(format!("unknown image id {}", id.0)))?;
        if x.saturating_add(width) > img.width || y.saturating_add(height) > img.height {
            return Err(PlatformError::InvalidArgument(format!(
                "RGBA region ({x},{y})+{width}x{height} exceeds image {}x{}",
                img.width, img.height
            )));
        }
        img.pending_regions.push(PendingImageRegion {
            x,
            y,
            width,
            height,
            pixels: PendingRegionPixels::Rgba8(rgba_pixels.to_vec()),
        });
        self.bump_mutation_epoch();
        Ok(())
    }

    pub(crate) fn update_rgba_image_region_a8(
        &mut self,
        id: ImageId,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        alpha_pixels: &[u8],
    ) -> Result<()> {
        let expected = (width as usize).saturating_mul(height as usize);
        if width == 0 || height == 0 || alpha_pixels.len() != expected {
            return Err(PlatformError::InvalidArgument(format!(
                "invalid A8 region {width}x{height} for {} bytes",
                alpha_pixels.len()
            )));
        }
        let img = self
            .images
            .get_mut(&id.0)
            .ok_or_else(|| PlatformError::InvalidArgument(format!("unknown image id {}", id.0)))?;
        if x.saturating_add(width) > img.width || y.saturating_add(height) > img.height {
            return Err(PlatformError::InvalidArgument(format!(
                "A8 region ({x},{y})+{width}x{height} exceeds image {}x{}",
                img.width, img.height
            )));
        }
        img.pending_regions.push(PendingImageRegion {
            x,
            y,
            width,
            height,
            pixels: PendingRegionPixels::Alpha8(alpha_pixels.to_vec()),
        });
        self.bump_mutation_epoch();
        Ok(())
    }

    pub(crate) fn contains(&self, id: ImageId) -> bool {
        self.images.contains_key(&id.0)
    }

    pub(crate) fn remove(&mut self, id: ImageId) -> Option<RegisteredRgbaImage> {
        let removed = self.images.remove(&id.0);
        if removed.is_some() {
            self.bump_mutation_epoch();
        }
        removed
    }

    pub(crate) fn ensure_texture(
        &mut self,
        gl: &GlFns,
        id: ImageId,
        restore_fbo: GLuint,
    ) -> Option<(GLuint, bool)> {
        let img = self.images.get_mut(&id.0)?;
        let (tex, cleared, bytes, touched) =
            SceneGlState::ensure_image_texture(gl, img, restore_fbo, &mut self.a8_expand_scratch);
        self.uploaded_bytes += bytes;
        if touched {
            self.gl_tex_touched = true;
        }
        Some((tex, cleared))
    }

    pub(crate) fn take_gl_tex_touched(&mut self) -> bool {
        std::mem::take(&mut self.gl_tex_touched)
    }

    pub(crate) fn take_uploaded_bytes(&mut self) -> usize {
        std::mem::take(&mut self.uploaded_bytes)
    }

    pub(crate) fn destroy_textures(&mut self, gl: &GlFns) {
        for img in self.images.values_mut() {
            if let Some(tex) = img.gl_tex.take() {
                unsafe { (gl.glDeleteTextures)(1, &tex) };
            }
        }
    }

    /// Clears stale GL texture handles after a GPU context loss without invoking `glDeleteTextures`,
    /// preserving all CPU-backed pixels and marking every entry dirty for automatic re-upload.
    pub(crate) fn invalidate_gpu_textures(&mut self) {
        let mut invalidated = false;
        for img in self.images.values_mut() {
            if img.gl_tex.take().is_some() {
                invalidated = true;
            }
            img.uploaded_size = (0, 0);
            img.dirty = true;
        }
        if invalidated || !self.images.is_empty() {
            self.bump_mutation_epoch();
        }
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub(crate) fn get_mut_raw(&mut self, id: ImageId) -> Option<&mut RegisteredRgbaImage> {
        self.images.get_mut(&id.0)
    }
}

// =========================================================================
// Zero-Copy Pull-Based Batch Encoder
// =========================================================================

#[inline]
fn encode_background_compact(bg: QuadBackground) -> ([f32; 4], [f32; 4], u32, bool, [f32; 3]) {
    match bg {
        QuadBackground::Solid(c) => (c, [0.0; 4], 0, false, [0.0; 3]),
        QuadBackground::LinearGradient {
            angle_deg,
            color_space,
            stops,
        } => (
            stops[0].color,
            stops[1].color,
            1,
            matches!(color_space, GradientColorSpace::Oklab),
            [angle_deg, stops[0].percentage, stops[1].percentage],
        ),
        QuadBackground::PatternSlash {
            color,
            width,
            interval,
        } => (color, [0.0; 4], 2, false, [0.0, width, interval]),
        QuadBackground::Checkerboard { color, cell_size } => {
            (color, [0.0; 4], 3, false, [cell_size.max(1.0), 0.0, 0.0])
        }
    }
}

#[inline]
fn f32x4_any_nonzero(v: [f32; 4]) -> bool {
    (v[0].to_bits() | v[1].to_bits() | v[2].to_bits() | v[3].to_bits()) != 0
}

#[inline]
fn sprite_transformed_aabb(b: Rect, rs: [[f32; 2]; 2], t: [f32; 2]) -> Rect {
    if rs == [[1.0, 0.0], [0.0, 1.0]] && t == [0.0, 0.0] {
        return b;
    }
    let x0 = b.x;
    let x1 = b.x + b.width;
    let y0 = b.y;
    let y1 = b.y + b.height;
    let p0x = rs[0][0] * x0 + rs[0][1] * y0 + t[0];
    let p0y = rs[1][0] * x0 + rs[1][1] * y0 + t[1];
    let p1x = rs[0][0] * x1 + rs[0][1] * y0 + t[0];
    let p1y = rs[1][0] * x1 + rs[1][1] * y0 + t[1];
    let p2x = rs[0][0] * x1 + rs[0][1] * y1 + t[0];
    let p2y = rs[1][0] * x1 + rs[1][1] * y1 + t[1];
    let p3x = rs[0][0] * x0 + rs[0][1] * y1 + t[0];
    let p3y = rs[1][0] * x0 + rs[1][1] * y1 + t[1];
    let min_x = p0x.min(p1x).min(p2x).min(p3x);
    let max_x = p0x.max(p1x).max(p2x).max(p3x);
    let min_y = p0y.min(p1y).min(p2y).min(p3y);
    let max_y = p0y.max(p1y).max(p2y).max(p3y);
    Rect::new(min_x, min_y, max_x - min_x, max_y - min_y)
}

/// Fused viewport + content-mask visibility test returning `Some(has_mask)` if visible or `None` if culled.
#[inline]
fn rect_visible_with_mask(
    bounds: Rect,
    mask: Rect,
    aa_pad: f32,
    viewport: Option<(f32, f32)>,
) -> Option<bool> {
    let pw = bounds.width + 2.0 * aa_pad;
    let ph = bounds.height + 2.0 * aa_pad;
    if pw <= 0.0 || ph <= 0.0 || mask.width <= 0.0 || mask.height <= 0.0 {
        return None;
    }
    let px0 = bounds.x - aa_pad;
    let py0 = bounds.y - aa_pad;
    let px1 = px0 + pw;
    let py1 = py0 + ph;
    let mx0 = mask.x;
    let my0 = mask.y;
    let mx1 = mx0 + mask.width;
    let my1 = my0 + mask.height;
    if px0 >= mx1 || px1 <= mx0 || py0 >= my1 || py1 <= my0 {
        return None;
    }
    if let Some((vw, vh)) = viewport {
        if px0 >= vw || px1 <= 0.0 || py0 >= vh || py1 <= 0.0 {
            return None;
        }
        if mx0 >= vw || mx1 <= 0.0 || my0 >= vh || my1 <= 0.0 {
            return None;
        }
    }
    let has_mask =
        (mx0 > px0 - 1e-3) || (my0 > py0 - 1e-3) || (mx1 < px1 + 1e-3) || (my1 < py1 + 1e-3);
    Some(has_mask)
}

#[derive(Copy, Clone)]
struct CullViewport {
    enabled: bool,
    logical_w: f32,
    logical_h: f32,
    phys_w: f32,
    phys_h: f32,
    scale_factor: f32,
    aa_pad: f32,
}

impl Default for CullViewport {
    fn default() -> Self {
        Self {
            enabled: false,
            logical_w: 0.0,
            logical_h: 0.0,
            phys_w: 0.0,
            phys_h: 0.0,
            scale_factor: 1.0,
            aa_pad: 0.0,
        }
    }
}

/// Single canonical ordered batch encoder shared by windowed [`crate::Renderer2D`], offscreen
/// [`crate::OffscreenGlRenderer`], Metal pull renderer, and direct streaming adapters via
/// [`SceneStream`].
///
/// Encodes primitives directly into compact 48-byte `OkitHotPrim` + 80-byte `OkitColdExt`
/// C11-ABI records with fused CPU viewport/mask demand-pull culling so the entire frame submits
/// across FFI/Metal with zero intermediate 128-byte staging or repack passes and coalesces
/// interleaved quads, shadows, underlines, and same-texture sprites into a single instanced draw call.
#[derive(Default)]
pub(crate) struct SceneBatchEncoder {
    hot_prims: Vec<OkitHotPrim>,
    cold_exts: Vec<OkitColdExt>,
    path_verts: Vec<OkitPathVertex>,
    ops: Vec<OkitDrawOp>,
    curves: Vec<PathCurve>,
    cull: CullViewport,
    scroll_offset: [f32; 2],
    culled_count: usize,
    scene_curve_offset: usize,
    coalesce_barrier: bool,
}

impl SceneBatchEncoder {
    fn clear_buffers(&mut self) {
        self.hot_prims.clear();
        self.cold_exts.clear();
        self.path_verts.clear();
        self.ops.clear();
        self.curves.clear();
        self.scene_curve_offset = 0;
        self.coalesce_barrier = false;
    }

    #[cfg(any(target_os = "macos", target_os = "ios", test))]
    pub(crate) fn break_uber_coalesce(&mut self) {
        self.coalesce_barrier = true;
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub(crate) fn set_scene_curve_offset(&mut self, offset: usize) {
        self.scene_curve_offset = offset;
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub(crate) fn curves(&self) -> &[PathCurve] {
        &self.curves
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub(crate) fn clear_curves(&mut self) {
        self.curves.clear();
    }

    pub(crate) fn clear(&mut self) {
        self.clear_buffers();
        self.cull = CullViewport::default();
        self.scroll_offset = [0.0, 0.0];
        self.culled_count = 0;
    }

    pub(crate) fn set_viewport_cull(
        &mut self,
        logical_viewport: (f32, f32),
        phys_viewport: (f32, f32),
        scale_factor: f32,
    ) {
        self.set_viewport_cull_with_scroll(
            logical_viewport,
            phys_viewport,
            scale_factor,
            [0.0, 0.0],
        );
    }

    pub(crate) fn set_viewport_cull_with_scroll(
        &mut self,
        logical_viewport: (f32, f32),
        phys_viewport: (f32, f32),
        scale_factor: f32,
        scroll_offset: [f32; 2],
    ) {
        let scale = scale_factor.max(0.5);
        self.cull = CullViewport {
            enabled: true,
            logical_w: logical_viewport.0,
            logical_h: logical_viewport.1,
            phys_w: phys_viewport.0,
            phys_h: phys_viewport.1,
            scale_factor: scale,
            aa_pad: 1.0 / scale,
        };
        self.scroll_offset = scroll_offset;
    }

    pub(crate) fn disable_viewport_cull(&mut self, scale_factor: f32) {
        let scale = scale_factor.max(0.5);
        self.cull = CullViewport {
            enabled: false,
            logical_w: 0.0,
            logical_h: 0.0,
            phys_w: 0.0,
            phys_h: 0.0,
            scale_factor: scale,
            aa_pad: 1.0 / scale,
        };
        self.scroll_offset = [0.0, 0.0];
    }

    #[inline]
    fn scroll_offset(&self) -> [f32; 2] {
        self.scroll_offset
    }

    #[inline]
    fn shift_rect(&self, r: Rect) -> Rect {
        Rect::new(
            r.x + self.scroll_offset[0],
            r.y + self.scroll_offset[1],
            r.width,
            r.height,
        )
    }

    #[inline]
    pub(crate) fn is_uber_only(&self) -> bool {
        self.path_verts.is_empty()
            && !self.ops.is_empty()
            && self.ops.iter().all(|op| op.kind == OKIT_DRAW_UBER)
    }

    #[inline]
    pub(crate) fn encoded_prim_count(&self) -> usize {
        self.hot_prims.len()
    }

    #[inline]
    fn logical_cull_vp(&self) -> Option<(f32, f32)> {
        self.cull
            .enabled
            .then_some((self.cull.logical_w, self.cull.logical_h))
    }

    #[inline]
    fn aa_pad(&self) -> f32 {
        if self.cull.enabled {
            self.cull.aa_pad
        } else {
            1.0
        }
    }

    #[cfg(any(target_os = "macos", target_os = "ios", test))]
    pub(crate) fn hot_prims(&self) -> &[OkitHotPrim] {
        &self.hot_prims
    }

    #[cfg(any(target_os = "macos", target_os = "ios", test))]
    pub(crate) fn cold_exts(&self) -> &[OkitColdExt] {
        &self.cold_exts
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub(crate) fn path_verts(&self) -> &[OkitPathVertex] {
        &self.path_verts
    }

    #[cfg(any(target_os = "macos", target_os = "ios", test))]
    pub(crate) fn ops(&self) -> &[OkitDrawOp] {
        &self.ops
    }

    #[cfg(test)]
    pub(crate) fn culled_count(&self) -> usize {
        self.culled_count
    }

    pub(crate) fn reserve_floats(&mut self, floats: usize) {
        let est_prims = floats / OKIT_PRIM_FLOATS;
        if self.hot_prims.capacity() < est_prims {
            self.hot_prims.reserve(est_prims - self.hot_prims.len());
        }
    }

    #[inline]
    fn push_cold(&mut self, ext: OkitColdExt) -> u32 {
        let idx = (self.cold_exts.len() + 1) as u32;
        self.cold_exts.push(ext);
        idx
    }

    #[inline]
    fn record_uber_run(&mut self, texture: GLuint, start: u32, count: u32) {
        if count == 0 {
            return;
        }
        let barrier = self.coalesce_barrier;
        self.coalesce_barrier = false;
        if !barrier
            && let Some(last) = self.ops.last_mut()
            && last.kind == OKIT_DRAW_UBER
            && last.start + last.count == start
        {
            if texture == 0 || last.texture == texture {
                last.count += count;
                return;
            }
            if last.texture == 0 {
                last.texture = texture;
                last.count += count;
                return;
            }
        }
        self.ops.push(OkitDrawOp {
            kind: OKIT_DRAW_UBER,
            start,
            count,
            texture,
        });
    }

    #[inline(always)]
    fn push_uber_hot(&mut self, texture: GLuint, prim: OkitHotPrim) {
        let prim_idx = self.hot_prims.len() as u32;
        self.hot_prims.push(prim);
        self.record_uber_run(texture, prim_idx, 1);
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn encode_quad_unchecked(
        &mut self,
        bounds: Rect,
        mask: Rect,
        background: QuadBackground,
        border_color: [f32; 4],
        corner_radii: Corners,
        border_widths: Edges,
        border_style: BorderStyle,
        aa_pad: f32,
        cull_vp: Option<(f32, f32)>,
    ) {
        let Some(has_mask) = rect_visible_with_mask(bounds, mask, aa_pad, cull_vp) else {
            self.culled_count += 1;
            return;
        };
        let r = corner_radii.to_array();
        let b = border_widths.to_array();
        let has_border = f32x4_any_nonzero(b);
        let has_radii = f32x4_any_nonzero(r);
        let (bg0, bg1, bg_tag, is_oklab, params) = encode_background_compact(background);
        let uniform_radii = bg_tag == 0
            && r[0].to_bits() == r[1].to_bits()
            && r[0].to_bits() == r[2].to_bits()
            && r[0].to_bits() == r[3].to_bits()
            && r[0] >= 0.0;
        let bstyle_bit = match border_style {
            BorderStyle::Solid => 0u32,
            BorderStyle::Dashed => 64u32,
        };
        let flags_low = (bg_tag << 3)
            | if is_oklab { 32 } else { 0 }
            | bstyle_bit
            | if has_border { OKIT_FLAG_HAS_BORDER } else { 0 }
            | if has_radii { OKIT_FLAG_HAS_RADII } else { 0 }
            | if has_mask { OKIT_FLAG_HAS_MASK } else { 0 }
            | if uniform_radii {
                OKIT_FLAG_UNIFORM_RADII
            } else {
                0
            };

        let (p0, p1, p2) = if bg_tag == 0 {
            (if uniform_radii { r[0] } else { 0.0 }, 0.0, 0.0)
        } else {
            (params[0], params[1], params[2])
        };

        let needs_cold = bg_tag == 1 || has_border || has_mask || (has_radii && !uniform_radii);
        let ext_idx = if needs_cold {
            let m = if has_mask {
                [mask.x, mask.y, mask.width, mask.height]
            } else {
                [0.0; 4]
            };
            let (borders_out, bcol_out) = if has_border {
                (b, border_color)
            } else {
                ([0.0; 4], [0.0; 4])
            };
            let bg1_out = if bg_tag == 1 { bg1 } else { [0.0; 4] };
            self.push_cold(OkitColdExt {
                c: [
                    r[0],
                    r[1],
                    r[2],
                    r[3],
                    m[0],
                    m[1],
                    m[2],
                    m[3],
                    borders_out[0],
                    borders_out[1],
                    borders_out[2],
                    borders_out[3],
                    bg1_out[0],
                    bg1_out[1],
                    bg1_out[2],
                    bg1_out[3],
                    bcol_out[0],
                    bcol_out[1],
                    bcol_out[2],
                    bcol_out[3],
                ],
            })
        } else {
            0
        };

        self.hot_prims.push(OkitHotPrim {
            bx: bounds.x,
            by: bounds.y,
            bw: bounds.width,
            bh: bounds.height,
            r: bg0[0],
            g: bg0[1],
            b: bg0[2],
            a: bg0[3],
            flags_and_ext: (flags_low & 0x7FF) | (ext_idx << 12),
            aux: p0,
            aux2: p1.to_bits(),
            aux3: p2.to_bits(),
        });
    }

    pub(crate) fn push_quad_slice(&mut self, quads: &[gedk_platform::scene::Quad]) {
        if quads.is_empty() {
            return;
        }
        let start = self.hot_prims.len() as u32;
        let aa_pad = self.aa_pad();
        let cull_vp = self.logical_cull_vp();
        let [sx, sy] = self.scroll_offset;
        for q in quads {
            let bounds = Rect::new(
                q.bounds.x + sx,
                q.bounds.y + sy,
                q.bounds.width,
                q.bounds.height,
            );
            let mask = Rect::new(
                q.content_mask.bounds.x + sx,
                q.content_mask.bounds.y + sy,
                q.content_mask.bounds.width,
                q.content_mask.bounds.height,
            );
            self.encode_quad_unchecked(
                bounds,
                mask,
                q.background_fill,
                q.border_color,
                q.corner_radii,
                q.border_widths,
                q.border_style,
                aa_pad,
                cull_vp,
            );
        }
        let count = self.hot_prims.len() as u32 - start;
        self.record_uber_run(0, start, count);
    }

    pub(crate) fn push_quad_soa(
        &mut self,
        soa: &gedk_platform::scene::QuadSoa,
        soa_range: std::ops::Range<usize>,
    ) {
        let count = soa_range.end.saturating_sub(soa_range.start);
        if count == 0 {
            return;
        }
        let base_prim = self.hot_prims.len();
        self.hot_prims.reserve(count);
        let base_cold = self.cold_exts.len();
        let has_mask_cols = soa.has_custom_mask && soa.mx.len() >= soa_range.end;
        if has_mask_cols {
            self.cold_exts.reserve(count);
        }
        let off = soa_range.start;
        // SAFETY: `soa_range` is validated against `soa` lengths, `self.hot_prims` has reserved
        // `count` spare slots, and `self.cold_exts` has reserved `count` slots whenever `mx != null`.
        let res = unsafe {
            let desc = OkitQuadSoa {
                bx: soa.bx.as_ptr().add(off),
                by: soa.by.as_ptr().add(off),
                bw: soa.bw.as_ptr().add(off),
                bh: soa.bh.as_ptr().add(off),
                mx: if has_mask_cols {
                    soa.mx.as_ptr().add(off)
                } else {
                    std::ptr::null()
                },
                my: if has_mask_cols {
                    soa.my.as_ptr().add(off)
                } else {
                    std::ptr::null()
                },
                mw: if has_mask_cols {
                    soa.mw.as_ptr().add(off)
                } else {
                    std::ptr::null()
                },
                mh: if has_mask_cols {
                    soa.mh.as_ptr().add(off)
                } else {
                    std::ptr::null()
                },
                payload: soa.payload.as_ptr().add(off),
                count: count as u32,
            };
            let dst_hot = self.hot_prims.as_mut_ptr().add(base_prim);
            let dst_cold = if has_mask_cols {
                self.cold_exts.as_mut_ptr().add(base_cold)
            } else {
                std::ptr::null_mut()
            };
            let res = okit_cull_pack_quads_soa(
                &desc,
                self.cull.logical_w,
                self.cull.logical_h,
                self.aa_pad(),
                self.cull.enabled,
                self.scroll_offset[0],
                self.scroll_offset[1],
                dst_hot,
                dst_cold,
                base_cold as u32,
            );
            self.hot_prims
                .set_len(base_prim + res.packed_count as usize);
            self.cold_exts.set_len(base_cold + res.cold_count as usize);
            res
        };
        self.culled_count += res.culled_count as usize;
        self.record_uber_run(0, base_prim as u32, res.packed_count);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn pack_glyph_run_step(
        &mut self,
        run: &gedk_platform::scene::GlyphFastRun,
        soa: &gedk_platform::scene::GlyphSoa,
        start_idx: usize,
        lut_ptr: *const OkitGlyphLutEntry,
        atlas_tex: GLuint,
        device_scale: f32,
        subpixel_phase: bool,
    ) -> OkitGlyphPackResult {
        if start_idx >= run.end || lut_ptr.is_null() {
            return OkitGlyphPackResult {
                next_index: run.end as u32,
                ..Default::default()
            };
        }
        let coarse_margin = ((run.font_size as f32) * 4.0).max(64.0);
        let mut cur = start_idx;
        loop {
            let remaining = run.end - cur;
            let base_prim = self.hot_prims.len();
            let base_cold = self.cold_exts.len();
            self.hot_prims.reserve(remaining);
            let cold_cap = self.cold_exts.capacity() - base_cold;
            let desc = OkitGlyphRunDesc {
                x: soa.x.as_ptr(),
                y: soa.y.as_ptr(),
                glyph_index: soa.glyph_index.as_ptr(),
                start: cur as u32,
                count: run.end as u32,
                color: run.color,
                mask: [run.mask.x, run.mask.y, run.mask.width, run.mask.height],
                vw: self.cull.logical_w,
                vh: self.cull.logical_h,
                scroll_x: self.scroll_offset[0],
                scroll_y: self.scroll_offset[1],
                device_scale,
                glyph_scale: run.glyph_scale,
                coarse_margin,
                cull_enabled: self.cull.enabled,
                subpixel_phase,
                contrast_gamma: run.contrast_gamma,
            };
            // SAFETY: `run.end <= soa.{x,y,glyph_index}.len()`, `lut_ptr` points to a valid
            // `GLYPH_LUT_SIZE` array, `self.hot_prims` has reserved `remaining` slots, and
            // `self.cold_exts` has `cold_cap` spare slots guarded by `cold_cap`.
            let res = unsafe {
                let dst_hot = self.hot_prims.as_mut_ptr().add(base_prim);
                let dst_cold = if cold_cap == 0 {
                    std::ptr::null_mut()
                } else {
                    self.cold_exts.as_mut_ptr().add(base_cold)
                };
                let res = okit_pack_glyph_run_soa(
                    &desc,
                    lut_ptr,
                    dst_hot,
                    dst_cold,
                    base_cold as u32,
                    cold_cap as u32,
                );
                self.hot_prims
                    .set_len(base_prim + res.packed_count as usize);
                self.cold_exts.set_len(base_cold + res.cold_count as usize);
                res
            };
            self.culled_count += res.culled_count as usize;
            self.record_uber_run(atlas_tex, base_prim as u32, res.packed_count);
            if res.missed == 2 {
                let grow = (run.end - res.next_index as usize).clamp(16, 256);
                self.cold_exts.reserve(grow);
                cur = res.next_index as usize;
                continue;
            }
            return res;
        }
    }

    #[inline]
    fn push_path_tile_hot(&mut self, prim: OkitHotPrim) {
        let prim_idx = self.hot_prims.len() as u32;
        self.hot_prims.push(prim);
        let barrier = self.coalesce_barrier;
        self.coalesce_barrier = false;
        if !barrier
            && let Some(last) = self.ops.last_mut()
            && last.kind == OKIT_DRAW_PATH_TILE
            && last.start + last.count == prim_idx
        {
            last.count += 1;
            return;
        }
        self.ops.push(OkitDrawOp {
            kind: OKIT_DRAW_PATH_TILE,
            start: prim_idx,
            count: 1,
            texture: 0,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_quad(
        &mut self,
        bounds: Rect,
        mask: Rect,
        background: QuadBackground,
        border_color: [f32; 4],
        corner_radii: Corners,
        border_widths: Edges,
        border_style: BorderStyle,
    ) {
        let start = self.hot_prims.len() as u32;
        self.encode_quad_unchecked(
            bounds,
            mask,
            background,
            border_color,
            corner_radii,
            border_widths,
            border_style,
            self.aa_pad(),
            self.logical_cull_vp(),
        );
        let count = self.hot_prims.len() as u32 - start;
        self.record_uber_run(0, start, count);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_shadow(
        &mut self,
        bounds: Rect,
        mask: Rect,
        color: [f32; 4],
        corner_radii: Corners,
        shape_bounds: Rect,
        shape_corner_radii: Corners,
        blur_radius: f32,
        inset: bool,
    ) {
        let bounds = self.shift_rect(bounds);
        let mask = self.shift_rect(mask);
        let shape_bounds = self.shift_rect(shape_bounds);
        let Some(has_mask) =
            rect_visible_with_mask(bounds, mask, self.aa_pad(), self.logical_cull_vp())
        else {
            self.culled_count += 1;
            return;
        };
        let r = corner_radii.to_array();
        let sr = shape_corner_radii.to_array();
        let has_radii = f32x4_any_nonzero(r);
        let flags_low = 1u32
            | if inset { 8 } else { 0 }
            | if has_radii { OKIT_FLAG_HAS_RADII } else { 0 }
            | if has_mask { OKIT_FLAG_HAS_MASK } else { 0 };
        let m = if has_mask {
            [mask.x, mask.y, mask.width, mask.height]
        } else {
            [0.0; 4]
        };
        let ext_idx = self.push_cold(OkitColdExt {
            c: [
                r[0],
                r[1],
                r[2],
                r[3],
                m[0],
                m[1],
                m[2],
                m[3],
                shape_bounds.x,
                shape_bounds.y,
                shape_bounds.width,
                shape_bounds.height,
                sr[0],
                sr[1],
                sr[2],
                sr[3],
                0.0,
                0.0,
                0.0,
                0.0,
            ],
        });
        self.push_uber_hot(
            0,
            OkitHotPrim {
                bx: bounds.x,
                by: bounds.y,
                bw: bounds.width,
                bh: bounds.height,
                r: color[0],
                g: color[1],
                b: color[2],
                a: color[3],
                flags_and_ext: (flags_low & 0x7FF) | (ext_idx << 12),
                aux: blur_radius,
                aux2: 0,
                aux3: 0,
            },
        );
    }

    pub(crate) fn push_underline(
        &mut self,
        bounds: Rect,
        mask: Rect,
        color: [f32; 4],
        thickness: f32,
        wavy: bool,
    ) {
        let bounds = self.shift_rect(bounds);
        let mask = self.shift_rect(mask);
        let Some(has_mask) =
            rect_visible_with_mask(bounds, mask, self.aa_pad(), self.logical_cull_vp())
        else {
            self.culled_count += 1;
            return;
        };
        let flags_low =
            2u32 | if wavy { 8 } else { 0 } | if has_mask { OKIT_FLAG_HAS_MASK } else { 0 };
        let ext_idx = if has_mask {
            self.push_cold(OkitColdExt {
                c: [
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    mask.x,
                    mask.y,
                    mask.width,
                    mask.height,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                ],
            })
        } else {
            0
        };
        self.push_uber_hot(
            0,
            OkitHotPrim {
                bx: bounds.x,
                by: bounds.y,
                bw: bounds.width,
                bh: bounds.height,
                r: color[0],
                g: color[1],
                b: color[2],
                a: color[3],
                flags_and_ext: (flags_low & 0x7FF) | (ext_idx << 12),
                aux: thickness,
                aux2: 0,
                aux3: 0,
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_sprite(
        &mut self,
        texture: GLuint,
        bounds: Rect,
        mask: Rect,
        uvs: [f32; 4],
        color: [f32; 4],
        radii: [f32; 4],
        mode_kind: f32,
        grayscale: bool,
        contrast_gamma: bool,
        rotation_scale: [[f32; 2]; 2],
        translation: [f32; 2],
    ) {
        self.push_sprite_inner(
            texture,
            bounds,
            mask,
            uvs,
            color,
            radii,
            mode_kind,
            grayscale,
            contrast_gamma,
            rotation_scale,
            translation,
            true,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn push_sprite_inner(
        &mut self,
        texture: GLuint,
        bounds: Rect,
        mask: Rect,
        uvs: [f32; 4],
        color: [f32; 4],
        radii: [f32; 4],
        mode_kind: f32,
        grayscale: bool,
        contrast_gamma: bool,
        rotation_scale: [[f32; 2]; 2],
        translation: [f32; 2],
        apply_scroll: bool,
    ) {
        let [sx, sy] = if apply_scroll {
            self.scroll_offset
        } else {
            [0.0, 0.0]
        };
        let mask = Rect::new(mask.x + sx, mask.y + sy, mask.width, mask.height);
        let is_identity_rs = rotation_scale[0][0].to_bits() == 0x3F80_0000
            && (rotation_scale[0][1].to_bits() & 0x7FFF_FFFF) == 0
            && (rotation_scale[1][0].to_bits() & 0x7FFF_FFFF) == 0
            && rotation_scale[1][1].to_bits() == 0x3F80_0000;
        let (bounds, translation) = if is_identity_rs {
            (
                Rect::new(bounds.x + sx, bounds.y + sy, bounds.width, bounds.height),
                translation,
            )
        } else {
            (bounds, [translation[0] + sx, translation[1] + sy])
        };
        let aabb = sprite_transformed_aabb(bounds, rotation_scale, translation);
        let Some(has_mask) = rect_visible_with_mask(aabb, mask, 0.0, self.logical_cull_vp()) else {
            self.culled_count += 1;
            return;
        };
        let has_radii = f32x4_any_nonzero(radii);
        let mode_bits = if mode_kind < 0.5 {
            0u32
        } else if mode_kind < 1.5 {
            1u32
        } else {
            2u32
        };
        let mut flags_low = 3u32
            | (mode_bits << 3)
            | if grayscale { 32 } else { 0 }
            | if contrast_gamma { 64 } else { 0 }
            | if has_radii { OKIT_FLAG_HAS_RADII } else { 0 }
            | if has_mask { OKIT_FLAG_HAS_MASK } else { 0 };

        let zero_translation = (translation[0].to_bits() & 0x7FFF_FFFF) == 0
            && (translation[1].to_bits() & 0x7FFF_FFFF) == 0;
        let simple_sprite = !has_radii && !has_mask && is_identity_rs && zero_translation;
        if simple_sprite && let Some((uv01, uv23)) = try_pack_uv_f16(uvs) {
            flags_low |= OKIT_FLAG_HOT_UV;
            self.push_uber_hot(
                texture,
                OkitHotPrim {
                    bx: bounds.x,
                    by: bounds.y,
                    bw: bounds.width,
                    bh: bounds.height,
                    r: color[0],
                    g: color[1],
                    b: color[2],
                    a: color[3],
                    flags_and_ext: flags_low & 0xFFF,
                    aux: 0.0,
                    aux2: uv01,
                    aux3: uv23,
                },
            );
            return;
        }

        let m = if has_mask {
            [mask.x, mask.y, mask.width, mask.height]
        } else {
            [0.0; 4]
        };
        let ext_idx = self.push_cold(OkitColdExt {
            c: [
                radii[0],
                radii[1],
                radii[2],
                radii[3],
                m[0],
                m[1],
                m[2],
                m[3],
                uvs[0],
                uvs[1],
                uvs[2],
                uvs[3],
                rotation_scale[0][0],
                rotation_scale[0][1],
                rotation_scale[1][0],
                rotation_scale[1][1],
                0.0,
                0.0,
                0.0,
                0.0,
            ],
        });
        self.push_uber_hot(
            texture,
            OkitHotPrim {
                bx: bounds.x,
                by: bounds.y,
                bw: bounds.width,
                bh: bounds.height,
                r: color[0],
                g: color[1],
                b: color[2],
                a: color[3],
                flags_and_ext: (flags_low & 0x7FF) | (ext_idx << 12),
                aux: translation[0],
                aux2: translation[1].to_bits(),
                aux3: 0,
            },
        );
    }

    pub(crate) fn push_path_vertices(&mut self, mask: Rect, color: [f32; 4], verts: &[PathVertex]) {
        if verts.is_empty() {
            return;
        }
        let [sx, sy] = self.scroll_offset;
        let mask = self.shift_rect(mask);
        if self.cull.enabled
            && (mask.width <= 0.0
                || mask.height <= 0.0
                || mask.x >= self.cull.logical_w
                || mask.x + mask.width <= 0.0
                || mask.y >= self.cull.logical_h
                || mask.y + mask.height <= 0.0)
        {
            self.culled_count += 1;
            return;
        }
        let start = self.path_verts.len() as u32;
        let add_count = verts.len() as u32;
        self.path_verts.reserve(verts.len());
        for v in verts {
            self.path_verts.push(OkitPathVertex {
                pos: [v.x + sx, v.y + sy],
                mask: [mask.x, mask.y, mask.width, mask.height],
                color,
                aa: [v.aa_u, v.aa_v, v.aa_half_width],
            });
        }
        let barrier = self.coalesce_barrier;
        self.coalesce_barrier = false;
        if !barrier
            && let Some(last) = self.ops.last_mut()
            && last.kind == OKIT_DRAW_PATH
            && last.start + last.count == start
        {
            last.count += add_count;
            return;
        }
        self.ops.push(OkitDrawOp {
            kind: OKIT_DRAW_PATH,
            start,
            count: add_count,
            texture: 0,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn push_path_tile_encoded(
        &mut self,
        tile: &PathTile,
        curve_offset: usize,
        paint_bounds: Rect,
        paint_mask: Rect,
        even_odd: bool,
        bg0: [f32; 4],
        bg1: [f32; 4],
        bg_tag: u32,
        is_oklab: bool,
        params: [f32; 3],
    ) {
        let tile_rect = Rect::new(
            tile.top_left[0],
            tile.top_left[1],
            tile.bottom_right[0] - tile.top_left[0],
            tile.bottom_right[1] - tile.top_left[1],
        );
        let phys_vp = self
            .cull
            .enabled
            .then_some((self.cull.phys_w, self.cull.phys_h));
        let Some(has_mask) = rect_visible_with_mask(tile_rect, paint_mask, 0.0, phys_vp) else {
            self.culled_count += 1;
            return;
        };
        let pt_backdrop = tile.backdrop.clamp(
            -OKIT_PATHTILE_BACKDROP_BIAS,
            OKIT_PATHTILE_BACKDROP_BIAS - 1,
        );
        let mut flags_low = 4u32
            | (bg_tag << 3)
            | if is_oklab { 32 } else { 0 }
            | if even_odd { 64 } else { 0 }
            | if has_mask { OKIT_FLAG_HAS_MASK } else { 0 };
        let m = if has_mask {
            [
                paint_mask.x,
                paint_mask.y,
                paint_mask.width,
                paint_mask.height,
            ]
        } else {
            [0.0; 4]
        };
        let bg1_out = if bg_tag == 1 { bg1 } else { [0.0; 4] };
        let ext_idx = self.push_cold(OkitColdExt {
            c: [
                tile.reference[0],
                tile.reference[1],
                (tile.curve_start + curve_offset) as f32,
                tile.curve_count as f32,
                m[0],
                m[1],
                m[2],
                m[3],
                tile.curves_top_left[0],
                tile.curves_top_left[1],
                tile.curves_bottom_right[0],
                tile.curves_bottom_right[1],
                bg1_out[0],
                bg1_out[1],
                bg1_out[2],
                bg1_out[3],
                paint_bounds.x,
                paint_bounds.y,
                paint_bounds.width,
                paint_bounds.height,
            ],
        });
        let (aux, aux2, aux3) = if bg_tag == 0 {
            (pt_backdrop as f32, 0u32, 0u32)
        } else {
            flags_low |= OKIT_FLAG_PATHTILE_EXTRA_BACKDROP;
            let mut c2 = [0.0f32; 20];
            c2[0] = pt_backdrop as f32;
            self.cold_exts.push(OkitColdExt { c: c2 });
            (params[0], params[1].to_bits(), params[2].to_bits())
        };
        self.push_path_tile_hot(OkitHotPrim {
            bx: tile.top_left[0],
            by: tile.top_left[1],
            bw: tile.bottom_right[0],
            bh: tile.bottom_right[1],
            r: bg0[0],
            g: bg0[1],
            b: bg0[2],
            a: bg0[3],
            flags_and_ext: (flags_low & 0x7FF) | (ext_idx << 12),
            aux,
            aux2,
            aux3,
        });
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub(crate) fn push_path_tiles_with_offset(
        &mut self,
        bounds: Rect,
        mask: Rect,
        background: QuadBackground,
        even_odd: bool,
        curve_offset: usize,
        tiles: impl IntoIterator<Item = PathTile>,
    ) {
        let (bg0, bg1, bg_tag, is_oklab, params) = encode_background_compact(background);
        for tile in tiles {
            self.push_path_tile_encoded(
                &tile,
                curve_offset,
                bounds,
                mask,
                even_odd,
                bg0,
                bg1,
                bg_tag,
                is_oklab,
                params,
            );
        }
    }

    pub(crate) fn push_path_tiles_streamed(
        &mut self,
        bounds: Rect,
        mask: Rect,
        background: QuadBackground,
        even_odd: bool,
        curves: impl IntoIterator<Item = PathCurve>,
        tiles: impl IntoIterator<Item = PathTile>,
    ) {
        let curve_offset = self.curves.len();
        self.curves.extend(curves);
        let (bg0, bg1, bg_tag, is_oklab, params) = encode_background_compact(background);
        for tile in tiles {
            self.push_path_tile_encoded(
                &tile,
                curve_offset,
                bounds,
                mask,
                even_odd,
                bg0,
                bg1,
                bg_tag,
                is_oklab,
                params,
            );
        }
    }

    pub(crate) fn push_scene_path_tiles(
        &mut self,
        tiles: &[PathTile],
        paints: &[PathPaint],
        curves: &[PathCurve],
    ) {
        if tiles.is_empty() {
            return;
        }
        self.hot_prims.reserve(tiles.len());
        self.cold_exts.reserve(tiles.len());
        let base_prim = self.hot_prims.len() as u32;
        let phys_vp = self
            .cull
            .enabled
            .then_some((self.cull.phys_w, self.cull.phys_h));
        let [sx, sy] = self.scroll_offset;
        let has_scroll = sx != 0.0 || sy != 0.0;
        let psx = sx * self.cull.scale_factor;
        let psy = sy * self.cull.scale_factor;
        let curve_offset = self.scene_curve_offset;
        let mut last_paint_idx = usize::MAX;
        let mut cached_bg = ([0.0f32; 4], [0.0f32; 4], 0u32, false, [0.0f32; 3]);
        for tile in tiles {
            let Some(paint) = paints.get(tile.paint_index) else {
                continue;
            };
            if tile.paint_index != last_paint_idx {
                cached_bg = encode_background_compact(paint.background);
                last_paint_idx = tile.paint_index;
            }
            let (bg0, bg1, bg_tag, is_oklab, params) = cached_bg;
            let tl0 = tile.top_left[0] + psx;
            let tl1 = tile.top_left[1] + psy;
            let br0 = tile.bottom_right[0] + psx;
            let br1 = tile.bottom_right[1] + psy;
            let tile_rect = Rect::new(tl0, tl1, br0 - tl0, br1 - tl1);
            let paint_mask = Rect::new(
                paint.content_mask.x + psx,
                paint.content_mask.y + psy,
                paint.content_mask.width,
                paint.content_mask.height,
            );
            let Some(has_mask) = rect_visible_with_mask(tile_rect, paint_mask, 0.0, phys_vp) else {
                self.culled_count += 1;
                continue;
            };
            let tile_curve_start = if has_scroll {
                let dst_start = self.curves.len();
                let src_end = tile
                    .curve_start
                    .saturating_add(tile.curve_count)
                    .min(curves.len());
                if tile.curve_start < src_end {
                    self.curves.reserve(src_end - tile.curve_start);
                    for c in &curves[tile.curve_start..src_end] {
                        self.curves.push(PathCurve {
                            p0: [c.p0[0] + psx, c.p0[1] + psy],
                            p1: [c.p1[0] + psx, c.p1[1] + psy],
                            a: c.a,
                            b: c.b,
                            sign: c.sign,
                        });
                    }
                }
                dst_start + curve_offset
            } else {
                tile.curve_start + curve_offset
            };
            let pt_backdrop = tile.backdrop.clamp(
                -OKIT_PATHTILE_BACKDROP_BIAS,
                OKIT_PATHTILE_BACKDROP_BIAS - 1,
            );
            let mut flags_low = 4u32
                | (bg_tag << 3)
                | if is_oklab { 32 } else { 0 }
                | if paint.even_odd { 64 } else { 0 }
                | if has_mask { OKIT_FLAG_HAS_MASK } else { 0 };
            let m = if has_mask {
                [
                    paint_mask.x,
                    paint_mask.y,
                    paint_mask.width,
                    paint_mask.height,
                ]
            } else {
                [0.0; 4]
            };
            let bg1_out = if bg_tag == 1 { bg1 } else { [0.0; 4] };
            let ext_idx = self.push_cold(OkitColdExt {
                c: [
                    tile.reference[0] + psx,
                    tile.reference[1] + psy,
                    tile_curve_start as f32,
                    tile.curve_count as f32,
                    m[0],
                    m[1],
                    m[2],
                    m[3],
                    tile.curves_top_left[0] + psx,
                    tile.curves_top_left[1] + psy,
                    tile.curves_bottom_right[0] + psx,
                    tile.curves_bottom_right[1] + psy,
                    bg1_out[0],
                    bg1_out[1],
                    bg1_out[2],
                    bg1_out[3],
                    paint.bounds.x + psx,
                    paint.bounds.y + psy,
                    paint.bounds.width,
                    paint.bounds.height,
                ],
            });
            let (aux, aux2, aux3) = if bg_tag == 0 {
                (pt_backdrop as f32, 0u32, 0u32)
            } else {
                flags_low |= OKIT_FLAG_PATHTILE_EXTRA_BACKDROP;
                let mut c2 = [0.0f32; 20];
                c2[0] = pt_backdrop as f32;
                self.cold_exts.push(OkitColdExt { c: c2 });
                (params[0], params[1].to_bits(), params[2].to_bits())
            };
            self.hot_prims.push(OkitHotPrim {
                bx: tl0,
                by: tl1,
                bw: br0,
                bh: br1,
                r: bg0[0],
                g: bg0[1],
                b: bg0[2],
                a: bg0[3],
                flags_and_ext: (flags_low & 0x7FF) | (ext_idx << 12),
                aux,
                aux2,
                aux3,
            });
        }
        let pushed = (self.hot_prims.len() as u32).saturating_sub(base_prim);
        if pushed > 0 {
            let barrier = self.coalesce_barrier;
            self.coalesce_barrier = false;
            if !barrier
                && let Some(last) = self.ops.last_mut()
                && last.kind == OKIT_DRAW_PATH_TILE
                && last.start + last.count == base_prim
            {
                last.count += pushed;
            } else {
                self.ops.push(OkitDrawOp {
                    kind: OKIT_DRAW_PATH_TILE,
                    texture: 0,
                    start: base_prim,
                    count: pushed,
                });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn flush_to(
        &mut self,
        sgl: &mut SceneGlState,
        _gl: &GlFns,
        viewport: (f32, f32),
        phys_viewport: (f32, f32),
        scale_factor: f32,
        external_curves: Option<&[PathCurve]>,
        retain_as: Option<RetainedSceneKey>,
    ) -> (usize, usize, usize) {
        if self.ops.is_empty() || (self.hot_prims.is_empty() && self.path_verts.is_empty()) {
            if let Some(key) = retain_as {
                sgl.save_empty_retained_scene(key, viewport, phys_viewport, scale_factor);
            }
            self.clear_buffers();
            return (0, 0, 0);
        }
        let mut curve_upload_bytes = 0usize;
        if !self.curves.is_empty() {
            curve_upload_bytes = sgl.upload_path_curves(&self.curves);
        } else if let Some(curves) = external_curves
            && !curves.is_empty()
        {
            curve_upload_bytes = sgl.upload_path_curves(curves);
        }
        let (draw_calls, instance_bytes) = sgl.submit_pull_batch(
            viewport,
            phys_viewport,
            scale_factor,
            &self.hot_prims,
            &self.cold_exts,
            &self.path_verts,
            &self.ops,
            retain_as,
        );
        self.clear_buffers();
        (draw_calls, instance_bytes, curve_upload_bytes)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn flush_retained_gpu_scene(
        &mut self,
        sgl: &mut SceneGlState,
        viewport: (f32, f32),
        phys_viewport: (f32, f32),
        scale_factor: f32,
        scroll_offset: [f32; 2],
        retain_as: RetainedSceneKey,
    ) -> (usize, usize) {
        if self.ops.is_empty() || self.hot_prims.is_empty() {
            self.clear_buffers();
            return (0, 0);
        }
        let res = sgl.submit_retained_gpu_scene(
            viewport,
            phys_viewport,
            scale_factor,
            scroll_offset,
            &self.hot_prims,
            &self.cold_exts,
            &self.ops,
            retain_as,
        );
        self.clear_buffers();
        res
    }
}

// =========================================================================
// Sprite Resolution & Streaming Adapters
// =========================================================================

pub(crate) struct ResolvedMonochromeSprite {
    pub texture: GLuint,
    pub bounds: Rect,
    pub uvs: [f32; 4],
    pub color: [f32; 4],
    pub mode_kind: f32,
}

pub(crate) struct ResolvedPolychromeSprite {
    pub texture: GLuint,
    pub bounds: Rect,
    pub uvs: [f32; 4],
}

fn snap_glyph_origin(bounds: Rect, device_scale: f32) -> Rect {
    let s = device_scale.max(0.25);
    Rect::new(
        (bounds.x * s).round() / s,
        (bounds.y * s).round() / s,
        bounds.width,
        bounds.height,
    )
}

/// The quarter-pixel phase a glyph source of `sp` is drawn at on a `device_scale` target, when
/// its font asks for subpixel positioning: the glyph index carrying the phase in bits 27-28, and
/// the sprite with its pen moved left to the whole device pixel the phase counts from. Sprites
/// that are transformed, have no bearing applied or are not rasterized at the device scale keep
/// their index and snap as before.
pub(crate) fn phase_glyph(
    sp: &MonochromeSprite,
    glyph_index: i32,
    apply_glyph_bearing: bool,
    device_scale: f32,
) -> (MonochromeSprite, i32) {
    let s = device_scale.max(0.25);
    if !apply_glyph_bearing
        || sp.transformation != TransformationMatrix::IDENTITY
        || (sp.glyph_scale - s).abs() > 1e-3
            && !((sp.glyph_scale - 1.0).abs() < 1e-3 && (s - 1.0).abs() < 1e-3)
    {
        return (*sp, glyph_index);
    }
    let x = sp.bounds.x * s;
    let mut base = x.floor();
    let mut phase = ((x - base) * 4.0).round() as i32;
    if phase >= 4 {
        base += 1.0;
        phase = 0;
    }
    let mut moved = *sp;
    moved.bounds.x = base / s;
    (moved, (glyph_index & 0x00ff_ffff) | (phase << 27))
}

/// Places a rasterized glyph atlas `entry` for a [`MonochromeSprite`] glyph source on a target with
/// `device_scale` physical pixels per logical pixel. Shared by the window and offscreen resolvers
/// so both targets position text identically.
pub(crate) fn resolve_monochrome_glyph(
    sp: &MonochromeSprite,
    entry: &AtlasEntry,
    apply_glyph_bearing: bool,
    texture: GLuint,
    device_scale: f32,
) -> ResolvedMonochromeSprite {
    let inv_s = 1.0 / sp.glyph_scale.max(0.5);
    let bounds = if apply_glyph_bearing {
        Rect::new(
            sp.bounds.x + entry.offset_x * inv_s,
            sp.bounds.y + entry.offset_y * inv_s,
            entry.width * inv_s,
            entry.height * inv_s,
        )
    } else {
        sp.bounds
    };
    let bounds = if sp.transformation == TransformationMatrix::IDENTITY {
        snap_glyph_origin(bounds, device_scale)
    } else {
        bounds
    };
    let (color, mode_kind) = if entry.is_polychrome {
        ([1.0, 1.0, 1.0, sp.color[3]], 1.0)
    } else if sp.subpixel {
        (sp.color, 2.0)
    } else {
        (sp.color, 0.0)
    };
    ResolvedMonochromeSprite {
        texture,
        bounds,
        uvs: [entry.u0, entry.v0, entry.u1, entry.v1],
        color,
        mode_kind,
    }
}

/// Places a rasterized color glyph atlas `entry` for a [`PolychromeSprite`] glyph source on a
/// target with `device_scale` physical pixels per logical pixel.
pub(crate) fn resolve_polychrome_glyph(
    sp: &PolychromeSprite,
    entry: &AtlasEntry,
    apply_glyph_bearing: bool,
    texture: GLuint,
    device_scale: f32,
) -> ResolvedPolychromeSprite {
    let bounds = if apply_glyph_bearing {
        Rect::new(
            sp.bounds.x + entry.offset_x,
            sp.bounds.y + entry.offset_y,
            entry.width,
            entry.height,
        )
    } else {
        sp.bounds
    };
    ResolvedPolychromeSprite {
        texture,
        bounds: snap_glyph_origin(bounds, device_scale),
        uvs: [entry.u0, entry.v0, entry.u1, entry.v1],
    }
}

/// Target-specific sprite texture resolver for [`encode_scene_batches`].
pub(crate) trait SceneSpriteResolver {
    fn resolve_monochrome(
        &mut self,
        sp: &MonochromeSprite,
        encoder: &mut SceneBatchEncoder,
    ) -> Result<Option<ResolvedMonochromeSprite>>;

    fn resolve_polychrome(
        &mut self,
        sp: &PolychromeSprite,
        encoder: &mut SceneBatchEncoder,
    ) -> Result<Option<ResolvedPolychromeSprite>>;

    fn encode_glyph_run_fast(
        &mut self,
        _run: &gedk_platform::scene::GlyphFastRun,
        _soa: &gedk_platform::scene::GlyphSoa,
        _encoder: &mut SceneBatchEncoder,
    ) -> Result<bool> {
        Ok(false)
    }

    fn aborted(&self) -> bool {
        false
    }
}

fn encode_monochrome_slice_scalar(
    sprites: &[MonochromeSprite],
    encoder: &mut SceneBatchEncoder,
    resolver: &mut impl SceneSpriteResolver,
) -> Result<()> {
    let cull_vp = encoder.logical_cull_vp();
    let [sx, sy] = encoder.scroll_offset();
    let has_scroll = sx != 0.0 || sy != 0.0;
    for sp in sprites {
        let shifted_mask = Rect::new(
            sp.content_mask.bounds.x + sx,
            sp.content_mask.bounds.y + sy,
            sp.content_mask.bounds.width,
            sp.content_mask.bounds.height,
        );
        if let Some((vw, vh)) = cull_vp {
            if shifted_mask.width <= 0.0
                || shifted_mask.height <= 0.0
                || shifted_mask.x >= vw
                || shifted_mask.x + shifted_mask.width <= 0.0
                || shifted_mask.y >= vh
                || shifted_mask.y + shifted_mask.height <= 0.0
            {
                encoder.culled_count += 1;
                continue;
            }
            if sp.bounds.width > 0.0 && sp.bounds.height > 0.0 {
                let mut aabb = sprite_transformed_aabb(
                    sp.bounds,
                    sp.transformation.rotation_scale,
                    sp.transformation.translation,
                );
                aabb.x += sx;
                aabb.y += sy;
                if rect_visible_with_mask(aabb, shifted_mask, 0.0, Some((vw, vh))).is_none() {
                    encoder.culled_count += 1;
                    continue;
                }
            }
        }
        // Shift identity-transformed glyphs BEFORE subpixel quarter-pixel phasing & snapping so
        // fractional scrolls pick the exact subpixel phase bitmap matching shifted scene geometry.
        let pre_shifted = has_scroll && sp.transformation == TransformationMatrix::IDENTITY;
        let resolved = if pre_shifted {
            let mut shifted = *sp;
            shifted.bounds.x += sx;
            shifted.bounds.y += sy;
            resolver.resolve_monochrome(&shifted, encoder)?
        } else {
            resolver.resolve_monochrome(sp, encoder)?
        };
        if resolver.aborted() {
            return Ok(());
        }
        let Some(resolved) = resolved else {
            continue;
        };
        encoder.push_sprite_inner(
            resolved.texture,
            resolved.bounds,
            if pre_shifted {
                shifted_mask
            } else {
                sp.content_mask.bounds
            },
            resolved.uvs,
            resolved.color,
            [0.0; 4],
            resolved.mode_kind,
            false,
            sp.contrast_gamma,
            sp.transformation.rotation_scale,
            sp.transformation.translation,
            !pre_shifted,
        );
    }
    Ok(())
}

/// Encodes every batch of `scene` into `encoder` using the single canonical layout shared by
/// windowed and offscreen GL targets.
pub(crate) fn encode_scene_batches(
    scene: &Scene,
    encoder: &mut SceneBatchEncoder,
    resolver: &mut impl SceneSpriteResolver,
) -> Result<bool> {
    let estimated_prims = scene.quads().len()
        + scene.shadows().len()
        + scene.underlines().len()
        + scene.monochrome_sprites().len()
        + scene.polychrome_sprites().len()
        + scene.path_tiles().len();
    encoder.reserve_floats(estimated_prims * OKIT_PRIM_FLOATS);

    let mut has_path_tiles = false;
    for batch in scene.iter_batches() {
        match batch {
            PrimitiveBatch::Quads(quads) => {
                if let Some(slice_range) = scene.quad_slice_range(quads) {
                    let quad_soa = scene.quad_soa();
                    let runs = &quad_soa.runs;
                    let first_run = runs.partition_point(|r| r.end <= slice_range.start);
                    let mut cursor = slice_range.start;
                    for run in &runs[first_run..] {
                        if run.start >= slice_range.end {
                            break;
                        }
                        let sub_start = run.start.max(slice_range.start);
                        let sub_end = run.end.min(slice_range.end);
                        if cursor < sub_start {
                            encoder.push_quad_slice(
                                &quads[cursor - slice_range.start..sub_start - slice_range.start],
                            );
                        }
                        let soa_start = run.soa_start + (sub_start - run.start);
                        let soa_end = soa_start + (sub_end - sub_start);
                        encoder.push_quad_soa(quad_soa, soa_start..soa_end);
                        cursor = sub_end;
                    }
                    if cursor < slice_range.end {
                        encoder.push_quad_slice(&quads[cursor - slice_range.start..]);
                    }
                } else {
                    encoder.push_quad_slice(quads);
                }
            }
            PrimitiveBatch::Shadows(shadows) => {
                for s in shadows {
                    encoder.push_shadow(
                        s.bounds,
                        s.content_mask.bounds,
                        s.color,
                        s.corner_radii,
                        s.shape_bounds,
                        s.shape_corner_radii,
                        s.blur_radius,
                        s.inset,
                    );
                }
            }
            PrimitiveBatch::Underlines(underlines) => {
                for u in underlines {
                    encoder.push_underline(
                        u.bounds,
                        u.content_mask.bounds,
                        u.color,
                        u.thickness,
                        u.wavy,
                    );
                }
            }
            PrimitiveBatch::MonochromeSprites(sprites) => {
                if let Some(slice_range) = scene.monochrome_slice_range(sprites) {
                    let glyph_soa = scene.glyph_soa();
                    let runs = &glyph_soa.runs;
                    let first_run = runs.partition_point(|r| r.end <= slice_range.start);
                    let mut cursor = slice_range.start;
                    for run in &runs[first_run..] {
                        if run.start >= slice_range.end {
                            break;
                        }
                        let sub_start = run.start.max(slice_range.start);
                        let sub_end = run.end.min(slice_range.end);
                        if cursor < sub_start {
                            encode_monochrome_slice_scalar(
                                &sprites[cursor - slice_range.start..sub_start - slice_range.start],
                                encoder,
                                resolver,
                            )?;
                            if resolver.aborted() {
                                return Ok(false);
                            }
                        }
                        let clamped_run = gedk_platform::scene::GlyphFastRun {
                            start: sub_start,
                            end: sub_end,
                            ..*run
                        };
                        let handled =
                            resolver.encode_glyph_run_fast(&clamped_run, glyph_soa, encoder)?;
                        if resolver.aborted() {
                            return Ok(false);
                        }
                        if !handled {
                            encode_monochrome_slice_scalar(
                                &sprites
                                    [sub_start - slice_range.start..sub_end - slice_range.start],
                                encoder,
                                resolver,
                            )?;
                            if resolver.aborted() {
                                return Ok(false);
                            }
                        }
                        cursor = sub_end;
                    }
                    if cursor < slice_range.end {
                        encode_monochrome_slice_scalar(
                            &sprites[cursor - slice_range.start..],
                            encoder,
                            resolver,
                        )?;
                        if resolver.aborted() {
                            return Ok(false);
                        }
                    }
                } else {
                    encode_monochrome_slice_scalar(sprites, encoder, resolver)?;
                    if resolver.aborted() {
                        return Ok(false);
                    }
                }
            }
            PrimitiveBatch::PolychromeSprites(sprites) => {
                let cull_vp = encoder.logical_cull_vp();
                let [sx, sy] = encoder.scroll_offset();
                let has_scroll = sx != 0.0 || sy != 0.0;
                for sp in sprites {
                    let shifted_mask = Rect::new(
                        sp.content_mask.bounds.x + sx,
                        sp.content_mask.bounds.y + sy,
                        sp.content_mask.bounds.width,
                        sp.content_mask.bounds.height,
                    );
                    if let Some((vw, vh)) = cull_vp {
                        if shifted_mask.width <= 0.0
                            || shifted_mask.height <= 0.0
                            || shifted_mask.x >= vw
                            || shifted_mask.x + shifted_mask.width <= 0.0
                            || shifted_mask.y >= vh
                            || shifted_mask.y + shifted_mask.height <= 0.0
                        {
                            encoder.culled_count += 1;
                            continue;
                        }
                        if sp.bounds.width > 0.0 && sp.bounds.height > 0.0 {
                            let shifted = Rect::new(
                                sp.bounds.x + sx,
                                sp.bounds.y + sy,
                                sp.bounds.width,
                                sp.bounds.height,
                            );
                            if rect_visible_with_mask(shifted, shifted_mask, 0.0, Some((vw, vh)))
                                .is_none()
                            {
                                encoder.culled_count += 1;
                                continue;
                            }
                        }
                    }
                    let pre_shifted = has_scroll
                        && matches!(
                            sp.source,
                            gedk_platform::scene::PolychromeSource::Glyph { .. }
                        );
                    let resolved = if pre_shifted {
                        let mut shifted = *sp;
                        shifted.bounds.x += sx;
                        shifted.bounds.y += sy;
                        resolver.resolve_polychrome(&shifted, encoder)?
                    } else {
                        resolver.resolve_polychrome(sp, encoder)?
                    };
                    if resolver.aborted() {
                        return Ok(false);
                    }
                    let Some(resolved) = resolved else {
                        continue;
                    };
                    encoder.push_sprite_inner(
                        resolved.texture,
                        resolved.bounds,
                        if pre_shifted {
                            shifted_mask
                        } else {
                            sp.content_mask.bounds
                        },
                        resolved.uvs,
                        [1.0, 1.0, 1.0, sp.opacity],
                        sp.corner_radii.to_array(),
                        1.0,
                        sp.grayscale,
                        false,
                        [[1.0, 0.0], [0.0, 1.0]],
                        [0.0, 0.0],
                        !pre_shifted,
                    );
                }
            }
            PrimitiveBatch::Paths { meshes, vertices } => {
                for mesh in meshes {
                    if let Some(verts) = vertices.get(mesh.vertex_start..mesh.vertex_end) {
                        encoder.push_path_vertices(mesh.content_mask.bounds, mesh.color, verts);
                    }
                }
            }
            PrimitiveBatch::PathTiles {
                tiles,
                paints,
                curves,
            } => {
                if !tiles.is_empty() {
                    has_path_tiles = true;
                    encoder.push_scene_path_tiles(tiles, paints, curves);
                }
            }
        }
    }
    Ok(has_path_tiles)
}

enum StreamTarget<'a> {
    Gl {
        gl: &'a GlFns,
        restore_fbo: GLuint,
        clear_color_invalidated: &'a mut bool,
    },
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    Metal {
        metal: &'a mut metal_pull::MetalPullRenderer,
        upload_scratch: &'a mut Vec<u8>,
        curves: &'a mut Vec<PathCurve>,
    },
}

/// Direct ordered batch encoder exposed to external scene adapters,
/// letting pre-ordered scenes stream straight into the single-frame pull-based GPU primitive
/// texture and image registry without materializing an intermediate [`Scene`].
pub struct SceneStream<'a> {
    encoder: &'a mut SceneBatchEncoder,
    images: &'a mut RgbaImageRegistry,
    target: StreamTarget<'a>,
}

impl<'a> SceneStream<'a> {
    pub(crate) fn new(
        encoder: &'a mut SceneBatchEncoder,
        gl: &'a GlFns,
        images: &'a mut RgbaImageRegistry,
        restore_fbo: GLuint,
        clear_color_invalidated: &'a mut bool,
    ) -> Self {
        Self {
            encoder,
            images,
            target: StreamTarget::Gl {
                gl,
                restore_fbo,
                clear_color_invalidated,
            },
        }
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub(crate) fn new_metal(
        encoder: &'a mut SceneBatchEncoder,
        metal: &'a mut metal_pull::MetalPullRenderer,
        images: &'a mut RgbaImageRegistry,
        upload_scratch: &'a mut Vec<u8>,
        curves: &'a mut Vec<PathCurve>,
    ) -> Self {
        Self {
            encoder,
            images,
            target: StreamTarget::Metal {
                metal,
                upload_scratch,
                curves,
            },
        }
    }

    fn ensure_image_texture(&mut self, image_id: ImageId) -> Result<u32> {
        match &mut self.target {
            StreamTarget::Gl {
                gl,
                restore_fbo,
                clear_color_invalidated,
            } => {
                let (tex, cleared) = self
                    .images
                    .ensure_texture(gl, image_id, *restore_fbo)
                    .ok_or_else(|| {
                        PlatformError::InvalidArgument(format!("unknown image id {}", image_id.0))
                    })?;
                if cleared {
                    **clear_color_invalidated = true;
                }
                Ok(tex)
            }
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            StreamTarget::Metal {
                metal,
                upload_scratch,
                ..
            } => metal
                .ensure_rgba_image(self.images, image_id, upload_scratch)?
                .ok_or_else(|| {
                    PlatformError::InvalidArgument(format!("unknown image id {}", image_id.0))
                }),
        }
    }

    pub fn reserve_floats(&mut self, floats: usize) {
        self.encoder.reserve_floats(floats);
    }

    pub fn register_empty_rgba_image(&mut self, width: u32, height: u32) -> Result<ImageId> {
        self.images.register_empty_rgba_image(width, height)
    }

    pub fn register_rgba_image(
        &mut self,
        width: u32,
        height: u32,
        rgba_pixels: &[u8],
    ) -> Result<ImageId> {
        self.images.register_rgba_image(width, height, rgba_pixels)
    }

    /// Moves an owned, format-tagged dirty tile into the pending upload queue for `id` with zero
    /// intermediate copy; returns `(err, pixels)` untouched on validation failure so callers can
    /// retain the tile for retry.
    pub fn update_rgba_image_region_owned(
        &mut self,
        id: ImageId,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        pixels: PendingRegionPixels,
    ) -> std::result::Result<(), (PlatformError, PendingRegionPixels)> {
        self.images
            .update_rgba_image_region_owned(id, x, y, width, height, pixels)
    }

    pub fn update_rgba_image_region(
        &mut self,
        id: ImageId,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        rgba_pixels: &[u8],
    ) -> Result<()> {
        self.images
            .update_rgba_image_region(id, x, y, width, height, rgba_pixels)
    }

    pub fn update_rgba_image_region_a8(
        &mut self,
        id: ImageId,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        alpha_pixels: &[u8],
    ) -> Result<()> {
        self.images
            .update_rgba_image_region_a8(id, x, y, width, height, alpha_pixels)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_quad(
        &mut self,
        bounds: Rect,
        mask: Rect,
        background: QuadBackground,
        border_color: [f32; 4],
        corner_radii: Corners,
        border_widths: Edges,
        border_style: BorderStyle,
    ) {
        self.encoder.push_quad(
            bounds,
            mask,
            background,
            border_color,
            corner_radii,
            border_widths,
            border_style,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_shadow(
        &mut self,
        bounds: Rect,
        mask: Rect,
        color: [f32; 4],
        corner_radii: Corners,
        shape_bounds: Rect,
        shape_corner_radii: Corners,
        blur_radius: f32,
        inset: bool,
    ) {
        self.encoder.push_shadow(
            bounds,
            mask,
            color,
            corner_radii,
            shape_bounds,
            shape_corner_radii,
            blur_radius,
            inset,
        );
    }

    pub fn push_underline(
        &mut self,
        bounds: Rect,
        mask: Rect,
        color: [f32; 4],
        thickness: f32,
        wavy: bool,
    ) {
        self.encoder
            .push_underline(bounds, mask, color, thickness, wavy);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_monochrome_atlas_sprite(
        &mut self,
        image_id: ImageId,
        bounds: Rect,
        mask: Rect,
        tile: AtlasTile,
        color: [f32; 4],
        transformation: TransformationMatrix,
        contrast_gamma: bool,
        subpixel: bool,
    ) -> Result<()> {
        let tex = self.ensure_image_texture(image_id)?;
        self.encoder.push_sprite(
            tex,
            bounds,
            mask,
            [tile.u0, tile.v0, tile.u1, tile.v1],
            color,
            [0.0; 4],
            if subpixel { 2.0 } else { 0.0 },
            false,
            contrast_gamma,
            transformation.rotation_scale,
            transformation.translation,
        );
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_polychrome_image_sprite(
        &mut self,
        image_id: ImageId,
        bounds: Rect,
        mask: Rect,
        uv_bounds: Option<AtlasTile>,
        corner_radii: Corners,
        opacity: f32,
        grayscale: bool,
    ) -> Result<()> {
        let tex = self.ensure_image_texture(image_id)?;
        let uvs = match uv_bounds {
            Some(t) => [t.u0, t.v0, t.u1, t.v1],
            None => [0.0, 0.0, 1.0, 1.0],
        };
        self.encoder.push_sprite(
            tex,
            bounds,
            mask,
            uvs,
            [1.0, 1.0, 1.0, opacity],
            corner_radii.to_array(),
            1.0,
            grayscale,
            false,
            [[1.0, 0.0], [0.0, 1.0]],
            [0.0, 0.0],
        );
        Ok(())
    }

    pub fn push_path_tiles(
        &mut self,
        bounds: Rect,
        mask: Rect,
        background: QuadBackground,
        even_odd: bool,
        curves: impl IntoIterator<Item = PathCurve>,
        tiles: impl IntoIterator<Item = PathTile>,
    ) {
        match &mut self.target {
            StreamTarget::Gl { .. } => {
                self.encoder
                    .push_path_tiles_streamed(bounds, mask, background, even_odd, curves, tiles);
            }
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            StreamTarget::Metal {
                curves: metal_curves,
                ..
            } => {
                let curve_offset = metal_curves.len();
                metal_curves.extend(curves);
                self.encoder.push_path_tiles_with_offset(
                    bounds,
                    mask,
                    background,
                    even_odd,
                    curve_offset,
                    tiles,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c11_pull_renderer_abi_matches_rust_repr_c_layouts() {
        let mut info = OkitAbiInfo::default();
        unsafe { okit_pull_abi_layout(&mut info) };
        assert_eq!(info.abi_version, OKIT_PULL_ABI_VERSION);
        assert_eq!(info.prim_size as usize, OKIT_PRIM_STRIDE_BYTES);
        assert_eq!(info.prim_size as usize, std::mem::size_of::<OkitPullPrim>());
        assert_eq!(
            info.prim_align as usize,
            std::mem::align_of::<OkitPullPrim>()
        );
        assert_eq!(
            info.path_vertex_size as usize,
            std::mem::size_of::<OkitPathVertex>()
        );
        assert_eq!(
            info.path_vertex_align as usize,
            std::mem::align_of::<OkitPathVertex>()
        );
        assert_eq!(
            info.path_curve_size as usize,
            std::mem::size_of::<PathCurve>()
        );
        assert_eq!(
            info.path_curve_align as usize,
            std::mem::align_of::<PathCurve>()
        );
        assert_eq!(
            info.draw_op_size as usize,
            std::mem::size_of::<OkitDrawOp>()
        );
        assert_eq!(
            info.draw_op_align as usize,
            std::mem::align_of::<OkitDrawOp>()
        );
        assert_eq!(
            info.retained_key_size as usize,
            std::mem::size_of::<OkitRetainedKey>()
        );
        assert_eq!(
            info.viewport_size as usize,
            std::mem::size_of::<OkitViewport>()
        );
        assert_eq!(
            info.submit_stats_size as usize,
            std::mem::size_of::<OkitSubmitStats>()
        );
    }

    #[test]
    fn encoder_coalesces_interleaved_uber_primitives_and_single_texture() {
        let mut enc = SceneBatchEncoder::default();
        let r = Rect::new(0.0, 0.0, 10.0, 10.0);
        enc.push_quad(
            r,
            r,
            QuadBackground::Solid([1.0; 4]),
            [0.0; 4],
            Corners::ZERO,
            Edges::ZERO,
            BorderStyle::Solid,
        );
        enc.push_shadow(
            r,
            r,
            [0.0, 0.0, 0.0, 0.5],
            Corners::ZERO,
            r,
            Corners::ZERO,
            4.0,
            false,
        );
        enc.push_sprite(
            7,
            r,
            r,
            [0.0, 0.0, 1.0, 1.0],
            [1.0; 4],
            [0.0; 4],
            0.0,
            false,
            false,
            [[1.0, 0.0], [0.0, 1.0]],
            [0.0, 0.0],
        );
        enc.push_underline(r, r, [1.0; 4], 1.0, false);
        enc.push_sprite(
            7,
            r,
            r,
            [0.0, 0.0, 1.0, 1.0],
            [1.0; 4],
            [0.0; 4],
            1.0,
            false,
            false,
            [[1.0, 0.0], [0.0, 1.0]],
            [0.0, 0.0],
        );
        // All 5 interleaved primitives coalesce into 1 uber draw op bound to texture 7!
        assert_eq!(enc.ops.len(), 1);
        assert_eq!(enc.ops[0].kind, OKIT_DRAW_UBER);
        assert_eq!(enc.ops[0].count, 5);
        assert_eq!(enc.ops[0].texture, 7);

        // Switching to a second texture starts a second draw op.
        enc.push_sprite(
            9,
            r,
            r,
            [0.0, 0.0, 1.0, 1.0],
            [1.0; 4],
            [0.0; 4],
            1.0,
            false,
            false,
            [[1.0, 0.0], [0.0, 1.0]],
            [0.0, 0.0],
        );
        assert_eq!(enc.ops.len(), 2);
        assert_eq!(enc.ops[1].start, 5);
        assert_eq!(enc.ops[1].count, 1);
        assert_eq!(enc.ops[1].texture, 9);
    }

    fn glyph_at(x: f32, glyph_scale: f32) -> MonochromeSprite {
        MonochromeSprite {
            order: 0,
            bounds: Rect::new(x, 10.0, 0.0, 0.0),
            content_mask: gedk_platform::scene::ContentMask::unbounded(),
            source: gedk_platform::scene::MonochromeSource::Glyph {
                font_id: gedk_platform::text::FontId::from_raw(1),
                font_size: 16,
                glyph_index: 7,
                apply_glyph_bearing: true,
            },
            color: [1.0; 4],
            glyph_scale,
            transformation: TransformationMatrix::IDENTITY,
            contrast_gamma: true,
            subpixel: false,
            external_texture: None,
        }
    }

    #[test]
    fn phase_glyph_snaps_to_a_quarter_pixel_and_keeps_the_rest_in_the_index() {
        let at = |x: f32, scale: f32| {
            let (sp, index) = phase_glyph(&glyph_at(x, scale), 7, true, scale);
            (sp.bounds.x, index >> 27, index & 0x00ff_ffff)
        };
        assert_eq!(at(10.0, 1.0), (10.0, 0, 7));
        assert_eq!(at(10.3, 1.0), (10.0, 1, 7));
        assert_eq!(at(10.5, 1.0), (10.0, 2, 7));
        assert_eq!(at(10.7, 1.0), (10.0, 3, 7));
        assert_eq!(at(10.9, 1.0), (11.0, 0, 7));
        assert_eq!(at(10.25, 2.0), (10.0, 2, 7));

        let mut turned = glyph_at(10.5, 1.0);
        turned.transformation = TransformationMatrix::scale(2.0, 2.0);
        assert_eq!(phase_glyph(&turned, 7, true, 1.0).1, 7);
        assert_eq!(phase_glyph(&glyph_at(10.5, 1.0), 7, false, 1.0).1, 7);
    }

    #[test]
    fn encoder_viewport_and_mask_culling_drops_offscreen_primitives() {
        let mut enc = SceneBatchEncoder::default();
        enc.set_viewport_cull((200.0, 100.0), (200.0, 100.0), 1.0);
        let mut scene = Scene::default();
        scene.insert_quad_ex(
            Rect::new(10.0, 10.0, 40.0, 30.0),
            QuadBackground::Solid([1.0, 0.0, 0.0, 1.0]),
            [0.0; 4],
            Corners::ZERO,
            Edges::ZERO,
            BorderStyle::Solid,
        );
        scene.insert_quad_ex(
            Rect::new(500.0, 10.0, 40.0, 30.0),
            QuadBackground::Solid([0.0, 1.0, 0.0, 1.0]),
            [0.0; 4],
            Corners::ZERO,
            Edges::ZERO,
            BorderStyle::Solid,
        );
        scene.insert_quad_ex(
            Rect::new(-100.0, 10.0, 40.0, 30.0),
            QuadBackground::Solid([0.0, 1.0, 1.0, 1.0]),
            [0.0; 4],
            Corners::ZERO,
            Edges::ZERO,
            BorderStyle::Solid,
        );
        scene.push_content_mask(Rect::new(100.0, 100.0, 50.0, 50.0));
        scene.insert_quad_ex(
            Rect::new(10.0, 10.0, 40.0, 30.0),
            QuadBackground::Solid([0.0, 0.0, 1.0, 1.0]),
            [0.0; 4],
            Corners::ZERO,
            Edges::ZERO,
            BorderStyle::Solid,
        );
        scene.pop_content_mask();
        scene.finish();

        struct NoopResolver;
        impl SceneSpriteResolver for NoopResolver {
            fn resolve_monochrome(
                &mut self,
                _: &MonochromeSprite,
                _: &mut SceneBatchEncoder,
            ) -> Result<Option<ResolvedMonochromeSprite>> {
                Ok(None)
            }

            fn resolve_polychrome(
                &mut self,
                _: &PolychromeSprite,
                _: &mut SceneBatchEncoder,
            ) -> Result<Option<ResolvedPolychromeSprite>> {
                Ok(None)
            }
        }

        encode_scene_batches(&scene, &mut enc, &mut NoopResolver).unwrap();
        assert_eq!(enc.hot_prims().len(), 1);
        assert_eq!(enc.ops().len(), 1);
        assert_eq!(enc.culled_count(), 2);
    }
}

/// Metal pull-based 2D GPU renderer backend behind the exact same `csrc/pull_scene.h` C11 ABI
/// (`OkitPullPrim`, `OkitPathCurve`, `OkitPathVertex`, `OkitDrawOp`, `OkitViewport`), serving
/// both iOS and macOS over `CAMetalLayer` + direct `MTLBuffer` vertex pulling with zero 2D
/// `GL_RGBA32F` texture packing.
pub mod metal_pull {
    use crate::scene_gl::{OKIT_PRIM_FLOATS, OKIT_PULL_ABI_VERSION};

    /// Expected byte sizes of the shared C11 ABI records pulled directly from Metal `MTLBuffer`s.
    pub(crate) const METAL_PRIM_BYTES: usize = OKIT_PRIM_FLOATS * std::mem::size_of::<f32>(); // 128 B
    pub(crate) const METAL_HOT_PRIM_BYTES: usize =
        std::mem::size_of::<crate::scene_gl::OkitHotPrim>(); // 48 B
    pub(crate) const METAL_COLD_EXT_BYTES: usize =
        std::mem::size_of::<crate::scene_gl::OkitColdExt>(); // 80 B
    pub(crate) const METAL_CURVE_BYTES: usize = 9 * std::mem::size_of::<f32>(); // 36 B
    pub(crate) const METAL_PATH_VERTEX_BYTES: usize = 13 * std::mem::size_of::<f32>(); // 52 B

    /// Complete Metal Shading Language (MSL 2.1+) pull-based 2D uber-shader, PathTile curve shader,
    /// triangle-mesh path shader, and 3-pass order-preserving compute frustum culler + indirect draw.
    ///
    /// Struct layouts match `crates/gedk-platform/csrc/pull_scene.h` byte-for-byte:
    /// - `OkitHotPrim`: 48 bytes (16-byte aligned), pulled directly from `buffer(0)`
    /// - `OkitColdExt`: `float4 c[5]` = 80 bytes (16-byte aligned), pulled from `buffer(2)`
    /// - `OkitPullPrim`: `float4 t[8]` = 128 bytes canonical ABI record
    /// - `OkitPathCurve`: 9 tightly packed `float`s = 36 bytes, pulled directly from `buffer(1)`
    /// - `OkitPathVertex`: 13 tightly packed `float`s = 52 bytes, pulled directly from `buffer(0)`
    pub const OKIT_METAL_SHADER_SOURCE: &str = r#"#include <metal_stdlib>
    using namespace metal;

    constant float OKIT_PI = 3.14159265f;

    struct OkitPullPrim {
        float4 t0;
        float4 t1;
        float4 t2;
        float4 t3;
        float4 t4;
        float4 t5;
        float4 t6;
        float4 t7;
    };

    struct OkitHotPrim {
        float4 bounds;
        float4 color0;
        uint flags_and_ext;
        float aux;
        uint aux2;
        uint aux3;
    };

    struct OkitColdExt {
        float4 c[5];
    };

    struct OkitPathCurve {
        float p0x, p0y;
        float p1x, p1y;
        float ax, ay;
        float bx, by;
        float sign;
    };

    struct OkitPathVertex {
        float px, py;
        float mx, my, mw, mh;
        float cr, cg, cb, ca;
        float aax, aay, aaz;
    };

    struct OkitUniforms {
        float2 viewport;
        float aa_half_pixel;
        uint base_prim;
        float2 scroll;
        float2 _pad;
    };

    struct OkitCullParams {
        uint base_prim;
        uint prim_count;
        uint num_wgs;
        uint op_idx;
        float2 viewport;
        float2 scroll;
        float aa_pad;
        uint _pad0;
    };

    struct OkitDrawIndirectArgs {
        uint vertex_count;
        uint instance_count;
        uint vertex_start;
        uint base_instance;
    };

    static inline float2 okit_unpack_half2x16(uint bits) {
        return float2(as_type<half2>(bits));
    }

    static inline float2 okit_unit_corner(uint id) {
        return float2(float((0x16u >> id) & 1u), float((0x34u >> id) & 1u));
    }

    static inline float okit_pick_corner(float2 p, float4 values) {
        return (p.x > 0.0f)
            ? ((p.y > 0.0f) ? values.z : values.y)
            : ((p.y > 0.0f) ? values.w : values.x);
    }

    static inline float okit_sd_rounded_box(float2 p, float2 half_size, float4 radii) {
        float r = clamp(okit_pick_corner(p, radii), 0.0f, min(half_size.x, half_size.y));
        float2 q = abs(p) - half_size + float2(r);
        return min(max(q.x, q.y), 0.0f) + length(max(q, 0.0f)) - r;
    }

    static inline float okit_quarter_ellipse_sdf(float2 point, float2 radii) {
        float2 safe_r = max(radii, float2(1e-4f));
        float unit_circle_sdf = length(point / safe_r) - 1.0f;
        return unit_circle_sdf * (safe_r.x + safe_r.y) * -0.5f;
    }

    static inline float okit_coverage(float sdf, float aa) {
        return clamp(0.5f - sdf / (2.0f * aa), 0.0f, 1.0f);
    }

    static inline float4 okit_over(float4 below, float4 above) {
        float alpha = above.a + below.a * (1.0f - above.a);
        float3 premul = above.rgb * above.a + below.rgb * below.a * (1.0f - above.a);
        return float4(premul / ((alpha > 1e-6f) ? alpha : 1.0f), alpha);
    }

    static inline float3 okit_srgb_to_linear(float3 srgb) {
        float3 higher = pow(max((srgb + float3(0.055f)) / float3(1.055f), float3(0.0f)), float3(2.4f));
        float3 lower = srgb / float3(12.92f);
        return select(higher, lower, srgb < float3(0.04045f));
    }

    static inline float3 okit_linear_to_srgb(float3 lin) {
        float3 clamped = max(lin, float3(0.0f));
        float3 higher = float3(1.055f) * pow(clamped, float3(1.0f / 2.4f)) - float3(0.055f);
        float3 lower = clamped * float3(12.92f);
        return select(higher, lower, clamped < float3(0.0031308f));
    }

    static inline float4 okit_linear_srgb_to_oklab(float4 color) {
        float l = 0.4122214708f * color.r + 0.5363325363f * color.g + 0.0514459929f * color.b;
        float m = 0.2119034982f * color.r + 0.6806995451f * color.g + 0.1073969566f * color.b;
        float s = 0.0883024619f * color.r + 0.2817188376f * color.g + 0.6299787005f * color.b;
        float l_ = pow(max(l, 0.0f), 1.0f / 3.0f);
        float m_ = pow(max(m, 0.0f), 1.0f / 3.0f);
        float s_ = pow(max(s, 0.0f), 1.0f / 3.0f);
        return float4(
            0.2104542553f * l_ + 0.7936177850f * m_ - 0.0040720468f * s_,
            1.9779984951f * l_ - 2.4285922050f * m_ + 0.4505937099f * s_,
            0.0259040371f * l_ + 0.7827717662f * m_ - 0.8086757660f * s_,
            color.a
        );
    }

    static inline float4 okit_oklab_to_linear_srgb(float4 color) {
        float l_ = color.r + 0.3963377774f * color.g + 0.2158037573f * color.b;
        float m_ = color.r - 0.1055613458f * color.g - 0.0638541728f * color.b;
        float s_ = color.r - 0.0894841775f * color.g - 1.2914855480f * color.b;
        float l = l_ * l_ * l_;
        float m = m_ * m_ * m_;
        float s = s_ * s_ * s_;
        return float4(
            4.0767416621f * l - 3.3077115913f * m + 0.2309699292f * s,
            -1.2684380046f * l + 2.6097574011f * m - 0.3413193965f * s,
            -0.0041960863f * l - 0.7034186147f * m + 1.7076147010f * s,
            color.a
        );
    }

    static inline float okit_dither_offset(float2 pos) {
        uint2 cell = uint2(floor(max(pos, float2(0.0f)))) & uint2(3u);
        uint z = cell.x ^ cell.y;
        uint threshold = ((z & 1u) << 3u) | ((cell.y & 1u) << 2u) | (z & 2u) | ((cell.y & 2u) >> 1u);
        return (float(threshold) + 0.5f) * (1.0f / 8.0f) - 1.0f;
    }

    static inline float okit_glsl_mod(float x, float y) {
        return x - y * floor(x / y);
    }

    static inline float4 okit_eval_background(
        uint bg_tag, bool is_oklab, float4 bg0, float4 bg1,
        float4 bounds, float3 params, float2 pos
    ) {
        if (bg_tag == 0u) return bg0;
        if (bg_tag == 1u) {
            float angle_mod = okit_glsl_mod(params.x, 360.0f);
            float radians = (angle_mod - 90.0f) * OKIT_PI / 180.0f;
            float2 direction = float2(cos(radians), sin(radians));
            if (bounds.z > bounds.w && bounds.z > 0.0f) {
                direction.y *= bounds.w / bounds.z;
            } else if (bounds.w > 0.0f) {
                direction.x *= bounds.z / bounds.w;
            }
            float extent = (abs(direction.x) > abs(direction.y)) ? bounds.z : bounds.w;
            float dir_len = length(direction);
            float span = params.z - params.y;
            float offset = 0.5f - params.y;
            float3 grad = float3(0.0f);
            if (dir_len > 1e-6f && extent > 1e-6f) {
                if (abs(span) <= 1e-6f) {
                    grad = float3(direction / (dir_len * extent) * 1e6f, offset * 1e6f);
                } else {
                    grad = float3(direction / (dir_len * extent * span), offset / span);
                }
            }
            float2 center = bounds.xy + bounds.zw * 0.5f;
            float t = clamp(dot(pos - center, grad.xy) + grad.z, 0.0f, 1.0f);
            float4 c0 = bg0;
            float4 c1 = bg1;
            if (is_oklab) {
                c0.rgb = okit_linear_srgb_to_oklab(float4(okit_srgb_to_linear(bg0.rgb), 1.0f)).rgb;
                c1.rgb = okit_linear_srgb_to_oklab(float4(okit_srgb_to_linear(bg1.rgb), 1.0f)).rgb;
            }
            float4 mixed = mix(float4(c0.rgb * c0.a, c0.a), float4(c1.rgb * c1.a, c1.a), t);
            float3 unpremul = (mixed.a > 1e-6f) ? mixed.rgb / mixed.a : float3(0.0f);
            float4 col;
            if (is_oklab) {
                float4 lin = okit_oklab_to_linear_srgb(float4(unpremul, mixed.a));
                col = float4(okit_linear_to_srgb(lin.rgb), mixed.a);
            } else {
                col = float4(unpremul, mixed.a);
            }
            float dither = okit_dither_offset(pos);
            return float4(
                clamp(col.rgb + dither / 255.0f, 0.0f, 1.0f),
                clamp(col.a + dither * 1.5f / 255.0f, 0.0f, 1.0f)
            );
        }
        if (bg_tag == 2u) {
            float pat_w = max(params.y, 1.0f);
            float pat_interval = max(params.z, 1.0f);
            float pat_height = pat_w + pat_interval;
            float stripe_angle = OKIT_PI * 0.25f;
            float2 stripe_dir = float2(cos(stripe_angle), sin(stripe_angle));
            float period = pat_height * sin(stripe_angle);
            float threshold = period * (pat_w / pat_height) * 0.5f;
            float pat = okit_glsl_mod(dot(pos - bounds.xy, stripe_dir), period);
            float dist = min(pat, period - pat) - threshold;
            float4 col = bg0;
            col.a *= clamp(0.5f - dist, 0.0f, 1.0f);
            return col;
        }
        float cell_size = max(params.x, 1.0f);
        float2 rel = pos - bounds.xy;
        float ix = floor(rel.x / cell_size);
        float iy = floor(rel.y / cell_size);
        float4 col = bg0;
        col.a *= clamp(okit_glsl_mod(ix + iy, 2.0f), 0.0f, 1.0f);
        return col;
    }

    static inline float okit_fmod(float a, float b) { return a - b * trunc(a / b); }

    static inline float okit_corner_dash_velocity(float dv1, float dv2) {
        if (dv1 <= 0.0f) return dv2;
        if (dv2 <= 0.0f) return dv1;
        return min(dv1, dv2);
    }

    static inline float okit_dash_alpha(float t, float period, float len, float dash_velocity, float aa) {
        float half_period = period * 0.5f;
        float half_len = len * 0.5f;
        float centered = okit_fmod(t + half_period - half_len, period) - half_period;
        float sd = abs(centered) - half_len;
        return okit_coverage(sd / max(dash_velocity, 1e-6f), aa);
    }

    static inline float okit_erf7(float input_val) {
        float x = clamp(input_val, -10.0f, 10.0f) * (2.0f / sqrt(OKIT_PI));
        float xx = x * x;
        float y = x + (0.24295f + (0.03395f + 0.0104f * xx) * xx) * (x * xx);
        return y / sqrt(1.0f + y * y);
    }

    static inline float okit_gaussian(float x, float sigma) {
        return exp(-(x * x) / (2.0f * sigma * sigma)) / (sqrt(2.0f * OKIT_PI) * sigma);
    }

    static inline float okit_blur_along_x(float x, float y, float sigma, float corner, float2 half_size) {
        float delta = min(half_size.y - corner - abs(y), 0.0f);
        float curved = half_size.x - corner + sqrt(max(0.0f, corner * corner - delta * delta));
        float k = sqrt(0.5f) / sigma;
        return 0.5f * (okit_erf7((x + curved) * k) - okit_erf7((x - curved) * k));
    }

    static inline float okit_blurred_rounded_rect(float2 ctp, float2 half_size, float4 radii, float sigma) {
        float corner = min(okit_pick_corner(ctp, radii), min(half_size.x, half_size.y));
        float low = ctp.y - half_size.y;
        float high = ctp.y + half_size.y;
        float start = clamp(-3.0f * sigma, low, high);
        float end = clamp(3.0f * sigma, low, high);
        float step_v = (end - start) * 0.25f;
        float y = start + step_v * 0.5f;
        float alpha = 0.0f;
        for (int i = 0; i < 4; ++i) {
            alpha += okit_blur_along_x(ctp.x, ctp.y - y, sigma, corner, half_size) * okit_gaussian(y, sigma) * step_v;
            y += step_v;
        }
        return alpha;
    }

    static inline float okit_apply_contrast_and_gamma(float sample_a, float3 color) {
        float brightness = dot(color, float3(0.30f, 0.59f, 0.11f));
        float enhanced_contrast = 0.5f * clamp(4.0f * (0.75f - brightness), 0.0f, 1.0f);
        float contrasted = sample_a * (enhanced_contrast + 1.0f) / (sample_a * enhanced_contrast + 1.0f);
        float adj = 0.148f * brightness - 0.295f;
        float corr = adj * contrasted + 0.148f * brightness;
        return clamp(contrasted + contrasted * (1.0f - contrasted) * corr, 0.0f, 1.0f);
    }

    static inline float4 okit_sample_premultiplied(texture2d<float> tex, float2 uv) {
        int2 sz = int2(tex.get_width(), tex.get_height());
        float2 st = uv * float2(sz) - 0.5f;
        float2 base = floor(st);
        float2 f = st - base;
        uint2 lo = uint2(clamp(int2(base), int2(0), sz - 1));
        uint2 hi = uint2(clamp(int2(base) + 1, int2(0), sz - 1));
        float4 t00 = tex.read(lo);
        float4 t10 = tex.read(uint2(hi.x, lo.y));
        float4 t01 = tex.read(uint2(lo.x, hi.y));
        float4 t11 = tex.read(hi);
        t00.rgb *= t00.a;
        t10.rgb *= t10.a;
        t01.rgb *= t01.a;
        t11.rgb *= t11.a;
        return mix(mix(t00, t10, f.x), mix(t01, t11, f.x), f.y);
    }

    /* =========================================================================
     * 1. Unified Compact 48B Hot / 80B Cold Pull Uber-Shader (Quad / Shadow / Underline / Sprite)
     * ========================================================================= */

    struct UberOut {
        float4 position [[position]];
        uint flags_ext [[flat]];
        float3 params [[flat]];
        float4 bounds [[flat]];
        float4 color0 [[flat]];
        float4 pos_uv;
    };

    static inline UberOut okit_uber_vert_common(
        uint vid,
        uint pid,
        float2 scroll,
        device const OkitHotPrim *hot_prims,
        constant OkitUniforms &u,
        device const OkitColdExt *cold_exts
    ) {
        device const OkitHotPrim &hp = hot_prims[pid];
        float4 bounds = hp.bounds;
        bounds.xy += scroll;
        float4 color0 = hp.color0;
        uint flags = hp.flags_and_ext & 0xFFFu;
        uint kind = flags & 7u;
        float2 corner = okit_unit_corner(vid);
        float2 pos;
        float2 uv = float2(0.0f);
        if (kind == 3u) {
            if ((flags & 2048u) != 0u) {
                float4 uv_rect = float4(okit_unpack_half2x16(hp.aux2), okit_unpack_half2x16(hp.aux3));
                pos = bounds.xy + corner * bounds.zw;
                uv = mix(uv_rect.xy, uv_rect.zw, corner);
            } else {
                uint ext_idx = hp.flags_and_ext >> 12u;
                float4 uv_rect = cold_exts[ext_idx - 1u].c[2];
                float4 xm = cold_exts[ext_idx - 1u].c[3];
                float2 tr = float2(hp.aux, as_type<float>(hp.aux2));
                float2 raw_pos = hp.bounds.xy + corner * hp.bounds.zw;
                pos = float2(
                    xm.x * raw_pos.x + xm.y * raw_pos.y + tr.x,
                    xm.z * raw_pos.x + xm.w * raw_pos.y + tr.y
                ) + scroll;
                uv = mix(uv_rect.xy, uv_rect.zw, corner);
            }
        } else {
            float2 pad = float2(2.0f * u.aa_half_pixel);
            pos = bounds.xy - pad + corner * (bounds.zw + 2.0f * pad);
        }
        float2 ndc = (pos / u.viewport) * 2.0f - 1.0f;
        UberOut out;
        out.position = float4(ndc.x, -ndc.y, 0.0f, 1.0f);
        out.flags_ext = hp.flags_and_ext;
        out.params = float3(hp.aux, as_type<float>(hp.aux2), as_type<float>(hp.aux3));
        out.bounds = bounds;
        out.color0 = color0;
        out.pos_uv = float4(pos, uv);
        return out;
    }

    vertex UberOut okit_uber_vert(
        uint vid [[vertex_id]],
        uint iid [[instance_id]],
        device const OkitHotPrim *hot_prims [[buffer(0)]],
        constant OkitUniforms &u [[buffer(1)]],
        device const OkitColdExt *cold_exts [[buffer(2)]]
    ) {
        return okit_uber_vert_common(vid, u.base_prim + iid, float2(0.0f), hot_prims, u, cold_exts);
    }

    vertex UberOut okit_uber_vert_indirect(
        uint vid [[vertex_id]],
        uint iid [[instance_id]],
        device const OkitHotPrim *hot_prims [[buffer(0)]],
        constant OkitUniforms &u [[buffer(1)]],
        device const OkitColdExt *cold_exts [[buffer(2)]],
        device const uint *vis_idx [[buffer(3)]]
    ) {
        uint pid = vis_idx[u.base_prim + iid];
        return okit_uber_vert_common(vid, pid, u.scroll, hot_prims, u, cold_exts);
    }

    static inline float4 okit_uber_frag_common(
        UberOut in,
        float2 scroll,
        constant OkitUniforms &u,
        device const OkitColdExt *cold_exts,
        texture2d<float> sprite_tex,
        sampler sprite_sampler
    ) {
        uint flags = in.flags_ext & 0xFFFu;
        uint ext_idx = in.flags_ext >> 12u;
        float2 v_pos = in.pos_uv.xy;
        float2 v_uv = in.pos_uv.zw;
        if ((flags & 512u) != 0u) {
            float4 mask = cold_exts[ext_idx - 1u].c[1];
            mask.xy += scroll;
            if (v_pos.x < mask.x || v_pos.x > mask.x + mask.z ||
                v_pos.y < mask.y || v_pos.y > mask.y + mask.w) {
                discard_fragment();
            }
        }
        uint kind = flags & 7u;
        float aa = u.aa_half_pixel;

        if (kind == 0u) {
            float2 size = in.bounds.zw;
            float2 half_size = size * 0.5f;
            float2 point = v_pos - in.bounds.xy;
            float2 ctp = point - half_size;
            float cr = 0.0f;
            if ((flags & 1024u) != 0u) {
                cr = min(in.params.x, min(half_size.x, half_size.y));
            } else if ((flags & 256u) != 0u) {
                cr = clamp(okit_pick_corner(ctp, cold_exts[ext_idx - 1u].c[0]), 0.0f, min(half_size.x, half_size.y));
            }
            float2 corner_to_pt = abs(ctp) - half_size;
            float2 cc_to_pt = corner_to_pt + cr;
            float outer_sdf = (cr <= 0.0f)
                ? max(cc_to_pt.x, cc_to_pt.y)
                : (length(max(float2(0.0f), cc_to_pt)) + min(0.0f, max(cc_to_pt.x, cc_to_pt.y)) - cr);
            float outer_alpha = okit_coverage(outer_sdf, aa);
            if (outer_alpha <= 0.001f) discard_fragment();
            uint bg_tag = (flags >> 3u) & 3u;
            float4 bg = in.color0;
            if (bg_tag != 0u) {
                float4 bg1 = (bg_tag == 1u) ? cold_exts[ext_idx - 1u].c[3] : float4(0.0f);
                bg = okit_eval_background(bg_tag, (flags & 32u) != 0u, in.color0, bg1, in.bounds, in.params, v_pos);
            }
            float4 color = bg;
            if ((flags & 128u) != 0u) {
                float4 borders = cold_exts[ext_idx - 1u].c[2];
                if (max(max(borders.x, borders.y), max(borders.z, borders.w)) > 0.0f) {
                    float4 border_color = cold_exts[ext_idx - 1u].c[4];
                    float4 radii = ((flags & 1024u) != 0u)
                        ? float4(in.params.x)
                        : (((flags & 256u) != 0u) ? cold_exts[ext_idx - 1u].c[0] : float4(0.0f));
                    float2 border = float2(
                        (ctp.x < 0.0f) ? borders.w : borders.y,
                        (ctp.y < 0.0f) ? borders.x : borders.z
                    );
                    float2 rb = float2(
                        (border.x <= 0.0f) ? -aa : border.x,
                        (border.y <= 0.0f) ? -aa : border.y
                    );
                    bool near_rc = cc_to_pt.x >= 0.0f && cc_to_pt.y >= 0.0f;
                    float2 si = corner_to_pt + rb;
                    float inner_sdf;
                    if (cc_to_pt.x <= 0.0f || cc_to_pt.y <= 0.0f) inner_sdf = -max(si.x, si.y);
                    else if (si.x > 0.0f || si.y > 0.0f) inner_sdf = -1.0f;
                    else if (abs(rb.x - rb.y) <= 1e-4f) inner_sdf = -(outer_sdf + rb.x);
                    else inner_sdf = okit_quarter_ellipse_sdf(cc_to_pt, max(float2(0.0f), float2(cr) - rb));
                    if (max(inner_sdf, outer_sdf) < aa) {
                        float4 bcol = border_color;
                        if ((flags & 64u) != 0u) {
                            float dv_num = 1.0f / 3.0f;
                            bool unrounded = max(max(radii.x, radii.y), max(radii.z, radii.w)) <= 0.0f;
                            float t = 0.0f, max_t = 0.0f, dv = 0.0f;
                            if (unrounded) {
                                bool is_h = cc_to_pt.x < cc_to_pt.y;
                                float bw = max(is_h ? max(borders.z, borders.x) : max(borders.y, borders.w), 1e-4f);
                                dv = dv_num / bw;
                                t = (is_h ? point.x : point.y) * dv;
                                max_t = (is_h ? size.x : size.y) * dv;
                            } else {
                                float dv_t = (borders.x > 0.0f) ? (dv_num / borders.x) : 0.0f;
                                float dv_r = (borders.y > 0.0f) ? (dv_num / borders.y) : 0.0f;
                                float dv_b = (borders.z > 0.0f) ? (dv_num / borders.z) : 0.0f;
                                float dv_l = (borders.w > 0.0f) ? (dv_num / borders.w) : 0.0f;
                                float s_t = max(size.x - radii.x - radii.y, 0.0f) * dv_t;
                                float s_r = max(size.y - radii.y - radii.z, 0.0f) * dv_r;
                                float s_b = max(size.x - radii.z - radii.w, 0.0f) * dv_b;
                                float s_l = max(size.y - radii.w - radii.x, 0.0f) * dv_l;
                                float cdv_tr = okit_corner_dash_velocity(dv_t, dv_r);
                                float cdv_br = okit_corner_dash_velocity(dv_b, dv_r);
                                float cdv_bl = okit_corner_dash_velocity(dv_b, dv_l);
                                float cdv_tl = okit_corner_dash_velocity(dv_t, dv_l);
                                float upto_tr = s_t;
                                float upto_r = upto_tr + radii.y * (OKIT_PI * 0.5f) * cdv_tr;
                                float upto_br = upto_r + s_r;
                                float upto_b = upto_br + radii.z * (OKIT_PI * 0.5f) * cdv_br;
                                float upto_bl = upto_b + s_b;
                                float upto_l = upto_bl + radii.w * (OKIT_PI * 0.5f) * cdv_bl;
                                float upto_tl = upto_l + s_l;
                                max_t = upto_tl + radii.x * (OKIT_PI * 0.5f) * cdv_tl;
                                if (near_rc) {
                                    float ct = atan2(cc_to_pt.y, cc_to_pt.x) * cr;
                                    if (ctp.x >= 0.0f) {
                                        if (ctp.y < 0.0f) { dv = cdv_tr; t = upto_r - ct * dv; }
                                        else { dv = cdv_br; t = upto_br + ct * dv; }
                                    } else {
                                        if (ctp.y >= 0.0f) { dv = cdv_bl; t = upto_l - ct * dv; }
                                        else { dv = cdv_tl; t = upto_tl + ct * dv; }
                                    }
                                } else if (cc_to_pt.x < cc_to_pt.y) {
                                    if (ctp.y < 0.0f) { dv = dv_t; t = (point.x - radii.x) * dv; }
                                    else { dv = dv_b; t = upto_bl - (point.x - radii.w) * dv; }
                                } else {
                                    if (ctp.x < 0.0f) { dv = dv_l; t = upto_tl - (point.y - radii.x) * dv; }
                                    else { dv = dv_r; t = upto_r + (point.y - radii.y) * dv; }
                                }
                            }
                            float dash_len = 2.0f / 3.0f;
                            if (unrounded) max_t -= dash_len;
                            if (max_t >= 1.0f) {
                                bcol.a *= okit_dash_alpha(t, max_t / floor(max_t), dash_len, dv, aa);
                            } else if (unrounded && max_t > dash_len) {
                                bcol.a *= okit_dash_alpha(t, max_t, dash_len, dv, aa);
                            }
                        }
                        bcol.a *= okit_coverage(inner_sdf, aa);
                        color = okit_over(bg, bcol);
                    }
                }
            }
            float fa = color.a * outer_alpha;
            if (fa <= 0.001f) discard_fragment();
            return float4(color.rgb, fa);
        }

        if (kind == 1u) {
            float4 sb = cold_exts[ext_idx - 1u].c[2];
            sb.xy += scroll;
            float4 sr = cold_exts[ext_idx - 1u].c[3];
            float blur = in.params.x;
            float alpha;
            float2 sh = max(sb.zw, float2(0.0f)) * 0.5f;
            float2 sc = sb.xy + sh;
            if (blur <= 0.001f) alpha = okit_coverage(okit_sd_rounded_box(v_pos - sc, sh, sr), aa);
            else alpha = okit_blurred_rounded_rect(v_pos - sc, sh, max(sr, float4(0.0f)), blur);
            if ((flags & 8u) != 0u) {
                float4 radii = ((flags & 256u) != 0u) ? cold_exts[ext_idx - 1u].c[0] : float4(0.0f);
                alpha = 1.0f - alpha;
                float2 eh = in.bounds.zw * 0.5f;
                alpha *= okit_coverage(okit_sd_rounded_box(v_pos - (in.bounds.xy + eh), eh, radii), aa);
            }
            if (alpha <= 0.002f) discard_fragment();
            return float4(in.color0.rgb, in.color0.a * alpha);
        }

        if (kind == 2u) {
            float thickness = max(in.params.x, 1.0f);
            float cy = in.bounds.y + in.bounds.w * 0.5f;
            float ht = thickness * 0.5f;
            float dist;
            if ((flags & 8u) == 0u) {
                dist = abs(v_pos.y - cy) - ht;
            } else {
                float amp = max(1.0f, (in.bounds.w - thickness) * 0.45f);
                float wl = max(6.0f, in.bounds.w * 1.6f);
                float freq = 6.2831853f / wl;
                float xl = v_pos.x - in.bounds.x;
                float yw = cy + amp * sin(xl * freq);
                float slope = amp * freq * cos(xl * freq);
                dist = abs(v_pos.y - yw) / sqrt(1.0f + slope * slope) - ht;
            }
            float dx = max(in.bounds.x - v_pos.x, v_pos.x - (in.bounds.x + in.bounds.z));
            float aaw = 2.0f * aa;
            float alpha = clamp(0.5f - dist / aaw, 0.0f, 1.0f) * clamp(0.5f - dx / aaw, 0.0f, 1.0f);
            if (alpha <= 0.002f) discard_fragment();
            return float4(in.color0.rgb, in.color0.a * alpha);
        }

        float clip_alpha = 1.0f;
        if ((flags & 256u) != 0u) {
            float4 radii = cold_exts[ext_idx - 1u].c[0];
            float2 hs = in.bounds.zw * 0.5f;
            clip_alpha = okit_coverage(okit_sd_rounded_box(v_pos - (in.bounds.xy + hs), hs, radii), aa);
            if (clip_alpha <= 0.001f) discard_fragment();
        }
        uint mode = (flags >> 3u) & 3u;
        if (mode == 0u) {
            float sa = sprite_tex.sample(sprite_sampler, v_uv).a;
            if ((flags & 64u) != 0u) sa = okit_apply_contrast_and_gamma(sa, in.color0.rgb);
            float oa = in.color0.a * sa * clip_alpha;
            if (oa <= 0.001f) discard_fragment();
            return float4(in.color0.rgb, oa);
        } else if (mode == 1u) {
            float4 premul = okit_sample_premultiplied(sprite_tex, v_uv);
            float3 rgb = (premul.a > 1e-6f) ? premul.rgb / premul.a : float3(0.0f);
            if ((flags & 32u) != 0u) rgb = float3(dot(rgb, float3(0.2126f, 0.7152f, 0.0722f)));
            float oa = premul.a * in.color0.a * clip_alpha;
            if (oa <= 0.001f) discard_fragment();
            return float4(rgb, oa);
        } else {
            float3 sub = sprite_tex.sample(sprite_sampler, v_uv).rgb;
            float cov = dot(sub, float3(0.30f, 0.59f, 0.11f));
            if ((flags & 64u) != 0u) cov = okit_apply_contrast_and_gamma(cov, in.color0.rgb);
            float oa = in.color0.a * cov * clip_alpha;
            if (oa <= 0.001f) discard_fragment();
            return float4(in.color0.rgb, oa);
        }
    }

    fragment float4 okit_uber_frag(
        UberOut in [[stage_in]],
        constant OkitUniforms &u [[buffer(1)]],
        device const OkitColdExt *cold_exts [[buffer(2)]],
        texture2d<float> sprite_tex [[texture(0)]],
        sampler sprite_sampler [[sampler(0)]]
    ) {
        return okit_uber_frag_common(in, float2(0.0f), u, cold_exts, sprite_tex, sprite_sampler);
    }

    fragment float4 okit_uber_frag_scrolled(
        UberOut in [[stage_in]],
        constant OkitUniforms &u [[buffer(1)]],
        device const OkitColdExt *cold_exts [[buffer(2)]],
        texture2d<float> sprite_tex [[texture(0)]],
        sampler sprite_sampler [[sampler(0)]]
    ) {
        return okit_uber_frag_common(in, u.scroll, u, cold_exts, sprite_tex, sprite_sampler);
    }

    /* =========================================================================
     * 2. Compact 48B/80B PathTile Curve-Evaluation Shader
     * ========================================================================= */

    struct PathTileOut {
        float4 position [[position]];
        float2 v_pos;
        uint prim_id [[flat]];
        uint flags_ext [[flat]];
        float backdrop [[flat]];
        float4 curve_box [[flat]];
        float4 ref_meta [[flat]];
        float4 bg0 [[flat]];
    };

    static inline float okit_monotone_quadratic_root(float a, float b, float c, float dir) {
        float disc = max(b * b - 4.0f * a * c, 0.0f);
        float denom = b + dir * sqrt(disc);
        if (denom == 0.0f) return 0.0f;
        return clamp(-2.0f * c / denom, 0.0f, 1.0f);
    }

    static inline void okit_correct_endpoint(float2 ep, float step_v, float2 ref_p, float2 center, thread float2 &winding) {
        if (ep.x <= ref_p.x) {
            float a = (ep.y <= center.y) ? 1.0f : 0.0f;
            float b = (ep.y <= ref_p.y) ? 1.0f : 0.0f;
            winding.x -= step_v * (a - b);
        }
        if (ep.y <= ref_p.y && ep.x <= center.x) {
            winding.y += step_v;
        }
    }

    vertex PathTileOut okit_path_tile_vert(
        uint vid [[vertex_id]],
        uint iid [[instance_id]],
        device const OkitHotPrim *hot_prims [[buffer(0)]],
        constant OkitUniforms &u [[buffer(1)]],
        device const OkitColdExt *cold_exts [[buffer(2)]]
    ) {
        uint pid = u.base_prim + iid;
        device const OkitHotPrim &hp = hot_prims[pid];
        uint flags = hp.flags_and_ext & 0xFFFu;
        uint ext_idx = hp.flags_and_ext >> 12u;
        float2 top_left = hp.bounds.xy;
        float2 bottom_right = hp.bounds.zw;
        if ((flags & 512u) != 0u) {
            float4 mask = cold_exts[ext_idx - 1u].c[1];
            float2 mask_tl = mask.xy;
            float2 mask_br = mask.xy + mask.zw;
            top_left = clamp(top_left, mask_tl, mask_br);
            bottom_right = clamp(bottom_right, top_left, mask_br);
        }
        float2 corner = okit_unit_corner(vid);
        float2 pos = mix(top_left, bottom_right, corner);
        float2 ndc = (pos / u.viewport) * 2.0f - 1.0f;
        PathTileOut out;
        out.position = float4(ndc.x, -ndc.y, 0.0f, 1.0f);
        out.v_pos = pos;
        out.prim_id = pid;
        out.flags_ext = hp.flags_and_ext;
        out.backdrop = ((flags & 1024u) != 0u) ? cold_exts[ext_idx].c[0].x : hp.aux;
        out.curve_box = cold_exts[ext_idx - 1u].c[2];
        out.ref_meta = cold_exts[ext_idx - 1u].c[0];
        out.bg0 = hp.color0;
        return out;
    }

    fragment float4 okit_path_tile_frag(
        PathTileOut in [[stage_in]],
        device const OkitHotPrim *hot_prims [[buffer(0)]],
        device const OkitPathCurve *curves [[buffer(1)]],
        device const OkitColdExt *cold_exts [[buffer(2)]]
    ) {
        float2 center = floor(in.v_pos) + float2(0.5f);
        uint flags = in.flags_ext & 0xFFFu;
        uint ext_idx = in.flags_ext >> 12u;
        uint bg_tag = (flags >> 3u) & 3u;
        if (bg_tag == 0u && (center.x < in.curve_box.x || center.y < in.curve_box.y ||
                             center.x > in.curve_box.z || center.y > in.curve_box.w)) {
            if (in.bg0.a <= 0.001f) discard_fragment();
            return in.bg0;
        }
        float2 winding = float2(in.backdrop);
        float2 weight = float2(0.0f);
        uint curve_start = uint(in.ref_meta.z + 0.5f);
        uint curve_count = uint(in.ref_meta.w + 0.5f);
        float2 reference = in.ref_meta.xy;
        for (uint i = 0u; i < curve_count; ++i) {
            device const OkitPathCurve &c = curves[curve_start + i];
            float2 p0 = float2(c.p0x, c.p0y);
            float2 p1 = float2(c.p1x, c.p1y);
            float min_x = min(p0.x, p1.x);
            if (min_x >= center.x + 0.5f) break;
            if (p0.y < center.y + 0.5f) {
                float2 a = float2(c.ax, c.ay);
                float2 b = float2(c.bx, c.by);
                float sign_v = c.sign;
                float max_x = max(p0.x, p1.x);
                if (p0.y <= center.y && center.y < p1.y) {
                    if (max_x <= center.x - 0.5f) {
                        winding.x += sign_v;
                    } else {
                        float rt = okit_monotone_quadratic_root(a.y, b.y, p0.y - center.y, 1.0f);
                        float x = (a.x * rt + b.x) * rt + p0.x;
                        float dist = center.x - x;
                        winding.x += sign_v * clamp(dist + 0.5f, 0.0f, 1.0f);
                        weight.x = max(weight.x, clamp(1.0f - 2.0f * abs(dist), 0.0f, 1.0f));
                    }
                }
                if (min_x <= center.x && center.x < max_x) {
                    float dir = (p1.x > p0.x) ? 1.0f : -1.0f;
                    if (p1.y <= center.y - 0.5f) {
                        winding.y -= sign_v * dir;
                    } else if (p0.y < center.y + 0.5f) {
                        float rt = okit_monotone_quadratic_root(a.x, b.x, p0.x - center.x, dir);
                        float y = (a.y * rt + b.y) * rt + p0.y;
                        float dist = center.y - y;
                        winding.y -= sign_v * dir * clamp(dist + 0.5f, 0.0f, 1.0f);
                        weight.y = max(weight.y, clamp(1.0f - 2.0f * abs(dist), 0.0f, 1.0f));
                    }
                }
                okit_correct_endpoint(p0, sign_v, reference, center, winding);
                okit_correct_endpoint(p1, -sign_v, reference, center, winding);
            }
        }
        float coverage = max(
            abs(dot(winding, weight)) / max(weight.x + weight.y, 1.0f / 65536.0f),
            min(abs(winding.x), abs(winding.y))
        );
        if ((flags & 64u) != 0u) coverage = 1.0f - abs(1.0f - fract(coverage * 0.5f) * 2.0f);
        else coverage = clamp(coverage, 0.0f, 1.0f);
        if (coverage <= 0.001f) discard_fragment();
        float4 color = in.bg0;
        if (bg_tag != 0u) {
            device const OkitHotPrim &hp = hot_prims[in.prim_id];
            float3 params = float3(hp.aux, as_type<float>(hp.aux2), as_type<float>(hp.aux3));
            float4 bg1 = (bg_tag == 1u) ? cold_exts[ext_idx - 1u].c[3] : float4(0.0f);
            float4 paint_bounds = cold_exts[ext_idx - 1u].c[4];
            color = okit_eval_background(bg_tag, (flags & 32u) != 0u, in.bg0, bg1, paint_bounds, params, in.v_pos);
        }
        float out_a = color.a * coverage;
        if (out_a <= 0.001f) discard_fragment();
        return float4(color.rgb, out_a);
    }

    /* =========================================================================
     * 3. Direct-MTLBuffer Triangle-Mesh Path Shader
     * ========================================================================= */

    struct PathOut {
        float4 position [[position]];
        float2 v_pos;
        float4 v_mask [[flat]];
        float4 v_color [[flat]];
        float3 v_aa;
    };

    vertex PathOut okit_path_vert(
        uint vid [[vertex_id]],
        device const OkitPathVertex *verts [[buffer(0)]],
        constant OkitUniforms &u [[buffer(1)]]
    ) {
        device const OkitPathVertex &v = verts[vid];
        float2 pos = float2(v.px, v.py);
        float2 ndc = (pos / u.viewport) * 2.0f - 1.0f;
        PathOut out;
        out.position = float4(ndc.x, -ndc.y, 0.0f, 1.0f);
        out.v_pos = pos;
        out.v_mask = float4(v.mx, v.my, v.mw, v.mh);
        out.v_color = float4(v.cr, v.cg, v.cb, v.ca);
        out.v_aa = float3(v.aax, v.aay, v.aaz);
        return out;
    }

    fragment float4 okit_path_frag(
        PathOut in [[stage_in]],
        constant OkitUniforms &u [[buffer(1)]]
    ) {
        if (in.v_pos.x < in.v_mask.x || in.v_pos.x > in.v_mask.x + in.v_mask.z ||
            in.v_pos.y < in.v_mask.y || in.v_pos.y > in.v_mask.y + in.v_mask.w) {
            discard_fragment();
        }
        float cov = 1.0f;
        if (in.v_aa.z > 0.0f) {
            float d = length(in.v_aa.xy);
            float hw = in.v_aa.z;
            float p = max(u.aa_half_pixel, 0.05f);
            cov = clamp((min(d + p, hw) - max(d - p, -hw)) / (2.0f * p), 0.0f, 1.0f);
        } else if (in.v_aa.z < -1.5f) {
            cov = clamp(0.5f - in.v_aa.x / (2.0f * max(u.aa_half_pixel, 0.05f)), 0.0f, 1.0f);
        } else if (in.v_aa.z < 0.0f) {
            cov = clamp(in.v_aa.x, 0.0f, 1.0f);
        }
        float alpha = in.v_color.a * cov;
        if (alpha <= 0.001f) discard_fragment();
        return float4(in.v_color.rgb, alpha);
    }

    /* =========================================================================
     * 4. P5 3-Pass Order-Preserving Compute Frustum Culler + Indirect Draw
     * ========================================================================= */

    kernel void okit_cull_count(
        device const OkitHotPrim *hot_prims [[buffer(0)]],
        device const OkitColdExt *cold_exts [[buffer(1)]],
        device uint *wg_masks [[buffer(2)]],
        device uint *wg_counts [[buffer(3)]],
        constant OkitCullParams &p [[buffer(4)]],
        uint lid [[thread_position_in_threadgroup]],
        uint wg [[threadgroup_position_in_grid]]
    ) {
        threadgroup atomic_uint s_words[8];
        if (lid < 8u) {
            atomic_store_explicit(&s_words[lid], 0u, memory_order_relaxed);
        }
        threadgroup_barrier(mem_flags::mem_threadgroup);

        uint gid = wg * 256u + lid;
        bool vis = false;
        if (gid < p.prim_count) {
            device const OkitHotPrim &hp = hot_prims[p.base_prim + gid];
            uint flags = hp.flags_and_ext & 0xFFFu;
            uint kind = flags & 7u;
            float4 b = hp.bounds;
            float2 bmin, bmax;
            if (kind == 3u) {
                if ((flags & 2048u) != 0u) {
                    bmin = b.xy + p.scroll;
                    bmax = bmin + b.zw;
                } else {
                    uint ext_idx = hp.flags_and_ext >> 12u;
                    float4 xm = cold_exts[ext_idx - 1u].c[3];
                    float2 tr = float2(hp.aux, as_type<float>(hp.aux2));
                    float2 c0 = b.xy;
                    float2 c1 = b.xy + float2(b.z, 0.0f);
                    float2 c2 = b.xy + float2(0.0f, b.w);
                    float2 c3 = b.xy + b.zw;
                    float2 p0 = float2(xm.x * c0.x + xm.y * c0.y, xm.z * c0.x + xm.w * c0.y) + tr + p.scroll;
                    float2 p1 = float2(xm.x * c1.x + xm.y * c1.y, xm.z * c1.x + xm.w * c1.y) + tr + p.scroll;
                    float2 p2 = float2(xm.x * c2.x + xm.y * c2.y, xm.z * c2.x + xm.w * c2.y) + tr + p.scroll;
                    float2 p3 = float2(xm.x * c3.x + xm.y * c3.y, xm.z * c3.x + xm.w * c3.y) + tr + p.scroll;
                    bmin = min(min(p0, p1), min(p2, p3));
                    bmax = max(max(p0, p1), max(p2, p3));
                }
            } else {
                float2 pad = float2(p.aa_pad);
                bmin = b.xy + p.scroll - pad;
                bmax = b.xy + p.scroll + b.zw + pad;
            }
            if ((flags & 512u) != 0u) {
                uint ext_idx = hp.flags_and_ext >> 12u;
                float4 m = cold_exts[ext_idx - 1u].c[1];
                float2 mmin = m.xy + p.scroll;
                float2 mmax = mmin + m.zw;
                bmin = max(bmin, mmin);
                bmax = min(bmax, mmax);
            }
            vis = (bmax.x > bmin.x) && (bmax.y > bmin.y)
               && (bmax.x > 0.0f) && (bmin.x < p.viewport.x)
               && (bmax.y > 0.0f) && (bmin.y < p.viewport.y);
        }
        if (vis) {
            atomic_fetch_or_explicit(&s_words[lid >> 5u], 1u << (lid & 31u), memory_order_relaxed);
        }
        threadgroup_barrier(mem_flags::mem_threadgroup);

        if (lid < 8u) {
            wg_masks[wg * 8u + lid] = atomic_load_explicit(&s_words[lid], memory_order_relaxed);
        }
        if (lid == 0u) {
            uint total = 0u;
            for (uint w = 0u; w < 8u; ++w) {
                total += popcount(atomic_load_explicit(&s_words[w], memory_order_relaxed));
            }
            wg_counts[wg] = total;
        }
    }

    kernel void okit_cull_prefix(
        device const uint *wg_counts [[buffer(0)]],
        device uint *wg_offsets [[buffer(1)]],
        device OkitDrawIndirectArgs *indirect_args [[buffer(2)]],
        constant OkitCullParams &p [[buffer(3)]],
        uint lid [[thread_position_in_threadgroup]]
    ) {
        threadgroup uint s_data[256];
        uint running = 0u;
        uint n = p.num_wgs;
        for (uint base = 0u; base < n; base += 256u) {
            uint idx = base + lid;
            uint v = (idx < n) ? wg_counts[idx] : 0u;
            s_data[lid] = v;
            threadgroup_barrier(mem_flags::mem_threadgroup);
            for (uint off = 1u; off < 256u; off <<= 1u) {
                uint add = (lid >= off) ? s_data[lid - off] : 0u;
                threadgroup_barrier(mem_flags::mem_threadgroup);
                s_data[lid] += add;
                threadgroup_barrier(mem_flags::mem_threadgroup);
            }
            if (idx < n) {
                wg_offsets[idx] = running + s_data[lid] - v;
            }
            running += s_data[255];
            threadgroup_barrier(mem_flags::mem_threadgroup);
        }
        if (lid == 0u) {
            indirect_args[p.op_idx].vertex_count = 6u;
            indirect_args[p.op_idx].instance_count = running;
            indirect_args[p.op_idx].vertex_start = 0u;
            indirect_args[p.op_idx].base_instance = 0u;
        }
    }

    kernel void okit_cull_scatter(
        device const uint *wg_masks [[buffer(0)]],
        device const uint *wg_offsets [[buffer(1)]],
        device uint *vis_idx [[buffer(2)]],
        constant OkitCullParams &p [[buffer(3)]],
        uint lid [[thread_position_in_threadgroup]],
        uint wg [[threadgroup_position_in_grid]]
    ) {
        uint gid = wg * 256u + lid;
        if (gid >= p.prim_count) return;
        uint word_idx = lid >> 5u;
        uint bit_idx = lid & 31u;
        uint mask_base = wg * 8u;
        uint my_word = wg_masks[mask_base + word_idx];
        if ((my_word & (1u << bit_idx)) == 0u) return;
        uint local_rank = 0u;
        for (uint w = 0u; w < word_idx; ++w) {
            local_rank += popcount(wg_masks[mask_base + w]);
        }
        uint lower_mask = (1u << bit_idx) - 1u;
        local_rank += popcount(my_word & lower_mask);
        uint out_slot = wg_offsets[wg] + local_rank;
        vis_idx[p.base_prim + out_slot] = p.base_prim + gid;
    }
    "#;

    /// Validates that the Rust/C11 ABI records (both 128 B canonical and 48 B / 80 B compact hot/cold)
    /// match the Metal MSL buffer structs byte-for-byte.
    pub fn verify_metal_abi_layout() -> bool {
        let mut info = crate::scene_gl::OkitAbiInfo::default();
        let (mut hot_sz, mut hot_al, mut cold_sz, mut cold_al) = (0u32, 0u32, 0u32, 0u32);
        unsafe {
            crate::scene_gl::okit_pull_abi_layout(&mut info);
            crate::scene_gl::okit_pull_hotcold_abi_layout(
                &mut hot_sz,
                &mut hot_al,
                &mut cold_sz,
                &mut cold_al,
            );
        }
        info.abi_version == OKIT_PULL_ABI_VERSION
            && info.prim_size as usize == METAL_PRIM_BYTES
            && info.prim_align == 16
            && hot_sz as usize == METAL_HOT_PRIM_BYTES
            && hot_al == 16
            && cold_sz as usize == METAL_COLD_EXT_BYTES
            && cold_al == 16
            && info.path_curve_size as usize == METAL_CURVE_BYTES
            && info.path_vertex_size as usize == METAL_PATH_VERTEX_BYTES
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    mod runtime {
        use super::OKIT_METAL_SHADER_SOURCE;
        use gedk_platform::error::{PlatformError, Result};
        use gedk_platform::scene::PathCurve;
        use crate::scene_gl::{
            OKIT_DRAW_PATH, OKIT_DRAW_PATH_TILE, OKIT_DRAW_UBER, OkitColdExt, OkitDrawOp,
            OkitHotPrim, OkitPathVertex, OkitViewport, RetainedSceneKey,
        };
        use block2::RcBlock;
        use objc2::rc::Retained;
        use objc2::runtime::ProtocolObject;
        use objc2_core_foundation::CGSize;
        use objc2_foundation::NSString;
        use objc2_metal::{
            MTLBlendFactor, MTLBlendOperation, MTLBlitCommandEncoder, MTLBuffer, MTLClearColor,
            MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLComputeCommandEncoder,
            MTLComputePipelineState, MTLCreateSystemDefaultDevice, MTLDevice, MTLDrawable,
            MTLLibrary, MTLLoadAction, MTLOrigin, MTLPixelFormat, MTLPrimitiveType,
            MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineDescriptor,
            MTLRenderPipelineState, MTLResourceOptions, MTLSamplerAddressMode,
            MTLSamplerDescriptor, MTLSamplerMinMagFilter, MTLSamplerState, MTLSize, MTLStorageMode,
            MTLStoreAction, MTLTexture, MTLTextureDescriptor, MTLTextureUsage, MTLViewport,
        };
        use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};
        use std::collections::HashMap;
        use std::ptr::NonNull;
        use std::sync::{Arc, Condvar, Mutex};

        const RING_SLOTS: usize = 3;
        const ATLAS_TEX_ID_BASE: u32 = 0x8000_0000;
        const METAL_GPU_CULL_MIN_PRIMS: usize = 4096;

        struct InFlightGuard {
            state: Arc<(Mutex<usize>, Condvar)>,
            armed: bool,
        }

        impl InFlightGuard {
            fn acquire(state: &Arc<(Mutex<usize>, Condvar)>) -> Self {
                let (lock, cvar) = &**state;
                let mut count = lock.lock().unwrap();
                while *count >= RING_SLOTS {
                    count = cvar.wait(count).unwrap();
                }
                *count += 1;
                Self {
                    state: Arc::clone(state),
                    armed: true,
                }
            }

            fn disarm(&mut self) {
                self.armed = false;
            }
        }

        impl Drop for InFlightGuard {
            fn drop(&mut self) {
                if self.armed {
                    let (lock, cvar) = &*self.state;
                    let mut count = lock.lock().unwrap();
                    *count = count.saturating_sub(1);
                    cvar.notify_one();
                }
            }
        }

        #[repr(C)]
        #[derive(Copy, Clone)]
        struct MetalUniforms {
            viewport: [f32; 2],
            aa_half_pixel: f32,
            base_prim: u32,
            scroll: [f32; 2],
            _pad: [f32; 2],
        }

        #[repr(C)]
        #[derive(Copy, Clone)]
        struct MetalCullParams {
            base_prim: u32,
            prim_count: u32,
            num_wgs: u32,
            op_idx: u32,
            viewport: [f32; 2],
            scroll: [f32; 2],
            aa_pad: f32,
            _pad0: u32,
        }

        struct RingBuffer {
            buffers: [Option<Retained<ProtocolObject<dyn MTLBuffer>>>; RING_SLOTS],
            caps: [usize; RING_SLOTS],
        }

        impl RingBuffer {
            fn new() -> Self {
                Self {
                    buffers: [None, None, None],
                    caps: [0; RING_SLOTS],
                }
            }

            fn ensure_slot(
                &mut self,
                device: &ProtocolObject<dyn MTLDevice>,
                slot: usize,
                min_bytes: usize,
            ) -> Result<&ProtocolObject<dyn MTLBuffer>> {
                let need = min_bytes.max(80);
                if self.caps[slot] < need || self.buffers[slot].is_none() {
                    let new_cap = need.next_power_of_two().max(4096);
                    let buf = device
                        .newBufferWithLength_options(new_cap, MTLResourceOptions::StorageModeShared)
                        .ok_or(PlatformError::Internal)?;
                    self.buffers[slot] = Some(buf);
                    self.caps[slot] = new_cap;
                }
                Ok(self.buffers[slot].as_ref().unwrap().as_ref())
            }

            fn upload_slice<T: Copy>(
                &mut self,
                device: &ProtocolObject<dyn MTLDevice>,
                slot: usize,
                data: &[T],
            ) -> Result<Option<&ProtocolObject<dyn MTLBuffer>>> {
                let bytes = std::mem::size_of_val(data);
                if bytes == 0 {
                    return Ok(self.buffers[slot].as_deref());
                }
                let buf = self.ensure_slot(device, slot, bytes)?;
                let dst = buf.contents().as_ptr().cast::<u8>();
                // SAFETY: `buf` is StorageModeShared with capacity >= `bytes` and `slot` is triple-buffered.
                unsafe {
                    std::ptr::copy_nonoverlapping(data.as_ptr().cast::<u8>(), dst, bytes);
                }
                Ok(Some(buf))
            }
        }

        struct PendingTexUpload {
            tex_id: u32,
            x: u32,
            y: u32,
            width: u32,
            height: u32,
            data_offset: usize,
            bytes_per_row: usize,
        }

        /// Direct-`MTLBuffer` compact 48B/80B pull-based 2D GPU renderer shared by macOS and iOS,
        /// with lazy PathTile / Path / P5 compute pipeline compilation and a 3-pass MSL compute
        /// frustum culler + indirect draw path for GPU-resident scenes.
        pub(crate) struct MetalPullRenderer {
            device: Retained<ProtocolObject<dyn MTLDevice>>,
            queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
            library: Retained<ProtocolObject<dyn MTLLibrary>>,
            uber_pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
            uber_indirect_pipeline: Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>>,
            path_tile_pipeline: Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>>,
            path_pipeline: Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>>,
            cull_count_pipeline: Option<Retained<ProtocolObject<dyn MTLComputePipelineState>>>,
            cull_prefix_pipeline: Option<Retained<ProtocolObject<dyn MTLComputePipelineState>>>,
            cull_scatter_pipeline: Option<Retained<ProtocolObject<dyn MTLComputePipelineState>>>,
            sampler: Retained<ProtocolObject<dyn MTLSamplerState>>,
            dummy_tex: Retained<ProtocolObject<dyn MTLTexture>>,
            current_atlas_id: Option<u32>,
            next_atlas_id: u32,
            atlas_size: u32,
            image_slots: HashMap<u64, u32>,
            next_image_slot: u32,
            hot_ring: RingBuffer,
            cold_ring: RingBuffer,
            curve_ring: RingBuffer,
            path_vert_ring: RingBuffer,
            upload_ring: RingBuffer,
            upload_bytes: Vec<u8>,
            pending_uploads: Vec<PendingTexUpload>,
            textures: HashMap<u32, Retained<ProtocolObject<dyn MTLTexture>>>,
            pending_retired: Vec<u32>,
            retired_by_slot: [Vec<u32>; RING_SLOTS],
            in_flight: Arc<(Mutex<usize>, Condvar)>,
            next_slot: usize,
            // P5 GPU-resident retained scrolled scene + compute-cull buffers.
            gpu_cull_threshold: usize,
            retained_key: Option<RetainedSceneKey>,
            retained_hot_buf: Option<Retained<ProtocolObject<dyn MTLBuffer>>>,
            retained_cold_buf: Option<Retained<ProtocolObject<dyn MTLBuffer>>>,
            retained_hot_cap: usize,
            retained_cold_cap: usize,
            retained_prim_count: usize,
            retained_ops: Vec<OkitDrawOp>,
            cull_masks_buf: Option<Retained<ProtocolObject<dyn MTLBuffer>>>,
            cull_masks_cap: usize,
            cull_counts_buf: Option<Retained<ProtocolObject<dyn MTLBuffer>>>,
            cull_counts_cap: usize,
            cull_offsets_buf: Option<Retained<ProtocolObject<dyn MTLBuffer>>>,
            cull_offsets_cap: usize,
            cull_indirect_buf: Option<Retained<ProtocolObject<dyn MTLBuffer>>>,
            cull_indirect_cap: usize,
            cull_vis_idx_buf: Option<Retained<ProtocolObject<dyn MTLBuffer>>>,
            cull_vis_idx_cap: usize,
        }

        impl MetalPullRenderer {
            /// Returns the system default `MTLDevice` without compiling MSL shaders or creating
            /// pipelines, allowing platform backends to configure `CAMetalLayer`s eagerly while
            /// each `Renderer2D` compiles its own pipelines lazily on its first frame.
            pub fn default_device() -> Option<Retained<ProtocolObject<dyn MTLDevice>>> {
                MTLCreateSystemDefaultDevice()
            }

            /// Configures a `CAMetalLayer` to present frames from `device`.
            pub fn configure_layer_for_device(
                device: &ProtocolObject<dyn MTLDevice>,
                layer: &CAMetalLayer,
                phys_w: u32,
                phys_h: u32,
                scale: f32,
                vsync: bool,
            ) {
                layer.setDevice(Some(device));
                layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
                layer.setFramebufferOnly(false);
                layer.setContentsScale(f64::from(scale.max(1.0)));
                layer.setDrawableSize(CGSize::new(
                    f64::from(phys_w.max(1)),
                    f64::from(phys_h.max(1)),
                ));
                #[cfg(target_os = "macos")]
                layer.setDisplaySyncEnabled(vsync);
                #[cfg(not(target_os = "macos"))]
                let _ = vsync;
            }

            pub fn new_with_device(
                device: Retained<ProtocolObject<dyn MTLDevice>>,
            ) -> Result<Self> {
                let queue = device.newCommandQueue().ok_or(PlatformError::Internal)?;

                let source = NSString::from_str(OKIT_METAL_SHADER_SOURCE);
                let library = device
                    .newLibraryWithSource_options_error(&source, None)
                    .map_err(|_| PlatformError::Internal)?;

                // Only compile the Uber render pipeline eagerly; PathTile, Path, and P5 compute +
                // indirect pipelines compile lazily on first use.
                let uber_pipeline =
                    Self::build_pipeline(&device, &library, "okit_uber_vert", "okit_uber_frag")?;

                let samp_desc = MTLSamplerDescriptor::new();
                samp_desc.setMinFilter(MTLSamplerMinMagFilter::Linear);
                samp_desc.setMagFilter(MTLSamplerMinMagFilter::Linear);
                samp_desc.setSAddressMode(MTLSamplerAddressMode::ClampToEdge);
                samp_desc.setTAddressMode(MTLSamplerAddressMode::ClampToEdge);
                let sampler = device
                    .newSamplerStateWithDescriptor(&samp_desc)
                    .ok_or(PlatformError::Internal)?;

                let dummy_tex = Self::create_private_rgba8_texture(&device, 1, 1)?;

                let mut renderer = Self {
                    device,
                    queue,
                    library,
                    uber_pipeline,
                    uber_indirect_pipeline: None,
                    path_tile_pipeline: None,
                    path_pipeline: None,
                    cull_count_pipeline: None,
                    cull_prefix_pipeline: None,
                    cull_scatter_pipeline: None,
                    sampler,
                    dummy_tex,
                    current_atlas_id: None,
                    next_atlas_id: ATLAS_TEX_ID_BASE,
                    atlas_size: 0,
                    image_slots: HashMap::new(),
                    next_image_slot: 1,
                    hot_ring: RingBuffer::new(),
                    cold_ring: RingBuffer::new(),
                    curve_ring: RingBuffer::new(),
                    path_vert_ring: RingBuffer::new(),
                    upload_ring: RingBuffer::new(),
                    upload_bytes: Vec::new(),
                    pending_uploads: Vec::new(),
                    textures: HashMap::new(),
                    pending_retired: Vec::new(),
                    retired_by_slot: [Vec::new(), Vec::new(), Vec::new()],
                    in_flight: Arc::new((Mutex::new(0), Condvar::new())),
                    next_slot: 0,
                    gpu_cull_threshold: METAL_GPU_CULL_MIN_PRIMS,
                    retained_key: None,
                    retained_hot_buf: None,
                    retained_cold_buf: None,
                    retained_hot_cap: 0,
                    retained_cold_cap: 0,
                    retained_prim_count: 0,
                    retained_ops: Vec::new(),
                    cull_masks_buf: None,
                    cull_masks_cap: 0,
                    cull_counts_buf: None,
                    cull_counts_cap: 0,
                    cull_offsets_buf: None,
                    cull_offsets_cap: 0,
                    cull_indirect_buf: None,
                    cull_indirect_cap: 0,
                    cull_vis_idx_buf: None,
                    cull_vis_idx_cap: 0,
                };
                // Stage initial zero texel for `dummy_tex` (`tex_id == 0`) on the GPU timeline.
                renderer.stage_texture_zero(0, 1, 1);
                Ok(renderer)
            }

            fn ensure_path_tile_pipeline(&mut self) -> Result<()> {
                if self.path_tile_pipeline.is_none() {
                    self.path_tile_pipeline = Some(Self::build_pipeline(
                        &self.device,
                        &self.library,
                        "okit_path_tile_vert",
                        "okit_path_tile_frag",
                    )?);
                }
                Ok(())
            }

            fn ensure_path_pipeline(&mut self) -> Result<()> {
                if self.path_pipeline.is_none() {
                    self.path_pipeline = Some(Self::build_pipeline(
                        &self.device,
                        &self.library,
                        "okit_path_vert",
                        "okit_path_frag",
                    )?);
                }
                Ok(())
            }

            fn ensure_gpu_cull_pipelines(&mut self) -> Result<()> {
                if self.uber_indirect_pipeline.is_none() {
                    self.uber_indirect_pipeline = Some(Self::build_pipeline(
                        &self.device,
                        &self.library,
                        "okit_uber_vert_indirect",
                        "okit_uber_frag_scrolled",
                    )?);
                }
                if self.cull_count_pipeline.is_none() {
                    self.cull_count_pipeline = Some(Self::build_compute_pipeline(
                        &self.device,
                        &self.library,
                        "okit_cull_count",
                    )?);
                }
                if self.cull_prefix_pipeline.is_none() {
                    self.cull_prefix_pipeline = Some(Self::build_compute_pipeline(
                        &self.device,
                        &self.library,
                        "okit_cull_prefix",
                    )?);
                }
                if self.cull_scatter_pipeline.is_none() {
                    self.cull_scatter_pipeline = Some(Self::build_compute_pipeline(
                        &self.device,
                        &self.library,
                        "okit_cull_scatter",
                    )?);
                }
                Ok(())
            }

            pub fn gpu_cull_threshold(&self) -> usize {
                self.gpu_cull_threshold
            }

            pub fn has_retained_gpu_scene(&self, key: RetainedSceneKey) -> bool {
                self.retained_key == Some(key)
                    && self.retained_hot_buf.is_some()
                    && self.retained_cold_buf.is_some()
            }

            fn build_compute_pipeline(
                device: &ProtocolObject<dyn MTLDevice>,
                library: &ProtocolObject<dyn MTLLibrary>,
                fn_name: &str,
            ) -> Result<Retained<ProtocolObject<dyn MTLComputePipelineState>>> {
                let func = library
                    .newFunctionWithName(&NSString::from_str(fn_name))
                    .ok_or(PlatformError::Internal)?;
                device
                    .newComputePipelineStateWithFunction_error(&func)
                    .map_err(|_| PlatformError::Internal)
            }

            fn wait_all_in_flight(&self) {
                let (lock, cvar) = &*self.in_flight;
                let mut count = lock.lock().unwrap();
                while *count > 0 {
                    count = cvar.wait(count).unwrap();
                }
            }

            /// Uploads an unculled scene's canonical 48B hot / 80B cold arrays once into
            /// GPU-resident `MTLBuffer`s for subsequent 0-byte-upload compute-culled scrolled replays.
            pub fn upload_retained_gpu_scene(
                &mut self,
                key: RetainedSceneKey,
                hot_prims: &[OkitHotPrim],
                cold_exts: &[OkitColdExt],
                ops: &[OkitDrawOp],
            ) -> Result<usize> {
                self.wait_all_in_flight();
                let prim_count = hot_prims.len();
                let hot_bytes = std::mem::size_of_val(hot_prims);
                let cold_bytes = std::mem::size_of_val(cold_exts);
                let hot_alloc = hot_bytes.max(48);
                let cold_alloc = cold_bytes.max(80);
                if self.retained_hot_cap < hot_alloc || self.retained_hot_buf.is_none() {
                    let cap = hot_alloc.next_power_of_two().max(4096);
                    let buf = self
                        .device
                        .newBufferWithLength_options(cap, MTLResourceOptions::StorageModeShared)
                        .ok_or(PlatformError::Internal)?;
                    self.retained_hot_buf = Some(buf);
                    self.retained_hot_cap = cap;
                }
                if self.retained_cold_cap < cold_alloc || self.retained_cold_buf.is_none() {
                    let cap = cold_alloc.next_power_of_two().max(4096);
                    let buf = self
                        .device
                        .newBufferWithLength_options(cap, MTLResourceOptions::StorageModeShared)
                        .ok_or(PlatformError::Internal)?;
                    self.retained_cold_buf = Some(buf);
                    self.retained_cold_cap = cap;
                }
                let hot_buf = self.retained_hot_buf.as_ref().unwrap();
                let cold_buf = self.retained_cold_buf.as_ref().unwrap();
                if hot_bytes > 0 {
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            hot_prims.as_ptr().cast::<u8>(),
                            hot_buf.contents().as_ptr().cast::<u8>(),
                            hot_bytes,
                        );
                    }
                }
                if cold_bytes > 0 {
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            cold_exts.as_ptr().cast::<u8>(),
                            cold_buf.contents().as_ptr().cast::<u8>(),
                            cold_bytes,
                        );
                    }
                }
                self.retained_key = Some(key);
                self.retained_prim_count = prim_count;
                self.retained_ops.clear();
                self.retained_ops.extend_from_slice(ops);
                Ok(hot_bytes + cold_bytes)
            }

            fn ensure_cull_buffers(
                &mut self,
                prim_count: usize,
                max_wgs: usize,
                op_count: usize,
            ) -> Result<()> {
                let masks_bytes = (max_wgs.max(1) * 8 * std::mem::size_of::<u32>()).max(256);
                let counts_bytes = (max_wgs.max(1) * std::mem::size_of::<u32>()).max(256);
                let indirect_bytes = (op_count.max(1) * 16).max(64);
                let vis_bytes = (prim_count.max(1) * std::mem::size_of::<u32>()).max(256);
                if self.cull_masks_cap < masks_bytes || self.cull_masks_buf.is_none() {
                    let cap = masks_bytes.next_power_of_two().max(4096);
                    self.cull_masks_buf = Some(
                        self.device
                            .newBufferWithLength_options(
                                cap,
                                MTLResourceOptions::StorageModePrivate,
                            )
                            .ok_or(PlatformError::Internal)?,
                    );
                    self.cull_masks_cap = cap;
                }
                if self.cull_counts_cap < counts_bytes || self.cull_counts_buf.is_none() {
                    let cap = counts_bytes.next_power_of_two().max(4096);
                    self.cull_counts_buf = Some(
                        self.device
                            .newBufferWithLength_options(
                                cap,
                                MTLResourceOptions::StorageModePrivate,
                            )
                            .ok_or(PlatformError::Internal)?,
                    );
                    self.cull_counts_cap = cap;
                }
                if self.cull_offsets_cap < counts_bytes || self.cull_offsets_buf.is_none() {
                    let cap = counts_bytes.next_power_of_two().max(4096);
                    self.cull_offsets_buf = Some(
                        self.device
                            .newBufferWithLength_options(
                                cap,
                                MTLResourceOptions::StorageModePrivate,
                            )
                            .ok_or(PlatformError::Internal)?,
                    );
                    self.cull_offsets_cap = cap;
                }
                if self.cull_indirect_cap < indirect_bytes || self.cull_indirect_buf.is_none() {
                    let cap = indirect_bytes.next_power_of_two().max(256);
                    self.cull_indirect_buf = Some(
                        self.device
                            .newBufferWithLength_options(
                                cap,
                                MTLResourceOptions::StorageModePrivate,
                            )
                            .ok_or(PlatformError::Internal)?,
                    );
                    self.cull_indirect_cap = cap;
                }
                if self.cull_vis_idx_cap < vis_bytes || self.cull_vis_idx_buf.is_none() {
                    let cap = vis_bytes.next_power_of_two().max(4096);
                    self.cull_vis_idx_buf = Some(
                        self.device
                            .newBufferWithLength_options(
                                cap,
                                MTLResourceOptions::StorageModePrivate,
                            )
                            .ok_or(PlatformError::Internal)?,
                    );
                    self.cull_vis_idx_cap = cap;
                }
                Ok(())
            }

            pub fn staged_upload_bytes(&self) -> usize {
                self.upload_bytes.len()
            }

            /// Synchronizes a registered RGBA image (initial full/empty upload + incremental dirty
            /// regions) into this renderer's staged GPU upload queue and returns its Metal texture ID.
            pub fn ensure_rgba_image(
                &mut self,
                images: &mut crate::scene_gl::RgbaImageRegistry,
                id: gedk_platform::scene::ImageId,
                upload_scratch: &mut Vec<u8>,
            ) -> Result<Option<u32>> {
                let Some(entry) = images.get_mut_raw(id) else {
                    return Ok(None);
                };
                let mut tex_id = if entry.dirty {
                    let slot = if entry.rgba_pixels.is_empty() {
                        self.ensure_empty_rgba_texture(id.0, entry.width, entry.height)?
                    } else {
                        self.upload_rgba_texture(
                            id.0,
                            entry.width,
                            entry.height,
                            entry.rgba_pixels.as_slice(),
                        )?
                    };
                    entry.dirty = false;
                    slot
                } else {
                    self.upload_rgba_region(id.0, 0, 0, 0, 0, &[])?
                };
                if !entry.pending_regions.is_empty() {
                    for region in entry.pending_regions.drain(..) {
                        if region.width == 0 || region.height == 0 {
                            continue;
                        }
                        match &region.pixels {
                            crate::scene_gl::PendingRegionPixels::Rgba8(rgba) => {
                                tex_id = self.upload_rgba_region(
                                    id.0,
                                    region.x,
                                    region.y,
                                    region.width,
                                    region.height,
                                    rgba,
                                )?;
                            }
                            crate::scene_gl::PendingRegionPixels::Alpha8(alpha) => {
                                upload_scratch.clear();
                                upload_scratch.reserve(alpha.len() * 4);
                                for &a in alpha {
                                    upload_scratch.extend_from_slice(&[255, 255, 255, a]);
                                }
                                tex_id = self.upload_rgba_region(
                                    id.0,
                                    region.x,
                                    region.y,
                                    region.width,
                                    region.height,
                                    upload_scratch,
                                )?;
                            }
                        }
                    }
                }
                Ok(Some(tex_id))
            }

            fn build_pipeline(
                device: &ProtocolObject<dyn MTLDevice>,
                library: &ProtocolObject<dyn MTLLibrary>,
                vert_name: &str,
                frag_name: &str,
            ) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>> {
                let vf = library
                    .newFunctionWithName(&NSString::from_str(vert_name))
                    .ok_or(PlatformError::Internal)?;
                let ff = library
                    .newFunctionWithName(&NSString::from_str(frag_name))
                    .ok_or(PlatformError::Internal)?;
                let desc = MTLRenderPipelineDescriptor::new();
                desc.setVertexFunction(Some(&vf));
                desc.setFragmentFunction(Some(&ff));
                let att = unsafe { desc.colorAttachments().objectAtIndexedSubscript(0) };
                att.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
                att.setBlendingEnabled(true);
                att.setRgbBlendOperation(MTLBlendOperation::Add);
                att.setAlphaBlendOperation(MTLBlendOperation::Add);
                att.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
                att.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                att.setSourceAlphaBlendFactor(MTLBlendFactor::One);
                att.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                device
                    .newRenderPipelineStateWithDescriptor_error(&desc)
                    .map_err(|_| PlatformError::Internal)
            }

            fn create_private_rgba8_texture(
                device: &ProtocolObject<dyn MTLDevice>,
                width: u32,
                height: u32,
            ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>> {
                let desc = unsafe {
                    MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                        MTLPixelFormat::RGBA8Unorm,
                        width.max(1) as usize,
                        height.max(1) as usize,
                        false,
                    )
                };
                desc.setStorageMode(MTLStorageMode::Private);
                desc.setUsage(MTLTextureUsage::ShaderRead);
                device
                    .newTextureWithDescriptor(&desc)
                    .ok_or(PlatformError::Internal)
            }

            fn stage_texture_upload(
                &mut self,
                tex_id: u32,
                x: u32,
                y: u32,
                width: u32,
                height: u32,
                rgba: &[u8],
            ) {
                if width == 0 || height == 0 || rgba.is_empty() {
                    return;
                }
                let aligned = (self.upload_bytes.len() + 15) & !15;
                self.upload_bytes.resize(aligned, 0);
                let data_offset = self.upload_bytes.len();
                self.upload_bytes.extend_from_slice(rgba);
                self.pending_uploads.push(PendingTexUpload {
                    tex_id,
                    x,
                    y,
                    width,
                    height,
                    data_offset,
                    bytes_per_row: (width as usize) * 4,
                });
            }

            fn stage_texture_zero(&mut self, tex_id: u32, width: u32, height: u32) {
                let byte_len = (width as usize) * (height as usize) * 4;
                if byte_len == 0 {
                    return;
                }
                let aligned = (self.upload_bytes.len() + 15) & !15;
                self.upload_bytes.resize(aligned + byte_len, 0);
                self.pending_uploads.push(PendingTexUpload {
                    tex_id,
                    x: 0,
                    y: 0,
                    width,
                    height,
                    data_offset: aligned,
                    bytes_per_row: (width as usize) * 4,
                });
            }

            pub fn ensure_atlas_texture(&mut self, size: u32) -> Result<u32> {
                let sz = size.max(1);
                if let Some(id) = self.current_atlas_id
                    && self.atlas_size == sz
                    && self.textures.contains_key(&id)
                {
                    return Ok(id);
                }
                self.rotate_atlas_texture(sz)
            }

            /// Allocates a fresh private Metal atlas texture generation while keeping the previous
            /// generation alive until its in-flight GPU command buffer completes, preventing
            /// mid-frame atlas eviction from corrupting earlier sprites queued in the same pass.
            pub fn rotate_atlas_texture(&mut self, size: u32) -> Result<u32> {
                let sz = size.max(1);
                if let Some(old_id) = self.current_atlas_id.take() {
                    self.pending_retired.push(old_id);
                }
                let id = self.next_atlas_id;
                self.next_atlas_id = if self.next_atlas_id == u32::MAX {
                    ATLAS_TEX_ID_BASE
                } else {
                    self.next_atlas_id + 1
                };
                let tex = Self::create_private_rgba8_texture(&self.device, sz, sz)?;
                self.textures.insert(id, tex);
                self.stage_texture_zero(id, sz, sz);
                self.current_atlas_id = Some(id);
                self.atlas_size = sz;
                Ok(id)
            }

            pub fn upload_atlas_region(
                &mut self,
                atlas_size: u32,
                x: u32,
                y: u32,
                width: u32,
                height: u32,
                rgba: &[u8],
            ) -> Result<u32> {
                let id = self.ensure_atlas_texture(atlas_size)?;
                self.stage_texture_upload(id, x, y, width, height, rgba);
                Ok(id)
            }

            fn slot_for_image(&mut self, image_id: u64) -> u32 {
                if let Some(&slot) = self.image_slots.get(&image_id) {
                    return slot;
                }
                let mut slot = self.next_image_slot;
                while slot == 0 || slot >= ATLAS_TEX_ID_BASE || self.textures.contains_key(&slot) {
                    slot = slot.wrapping_add(1);
                    if slot == 0 || slot >= ATLAS_TEX_ID_BASE {
                        slot = 1;
                    }
                }
                self.next_image_slot = if slot + 1 >= ATLAS_TEX_ID_BASE {
                    1
                } else {
                    slot + 1
                };
                self.image_slots.insert(image_id, slot);
                slot
            }

            pub fn ensure_empty_rgba_texture(
                &mut self,
                image_id: u64,
                width: u32,
                height: u32,
            ) -> Result<u32> {
                let slot = self.slot_for_image(image_id);
                let w = width.max(1);
                let h = height.max(1);
                let same_size = self
                    .textures
                    .get(&slot)
                    .is_some_and(|t| t.width() == w as usize && t.height() == h as usize);
                if !same_size {
                    self.pending_uploads.retain(|u| u.tex_id != slot);
                    let tex = Self::create_private_rgba8_texture(&self.device, w, h)?;
                    self.textures.insert(slot, tex);
                }
                self.stage_texture_zero(slot, w, h);
                Ok(slot)
            }

            pub fn upload_rgba_texture(
                &mut self,
                image_id: u64,
                width: u32,
                height: u32,
                rgba: &[u8],
            ) -> Result<u32> {
                let slot = self.slot_for_image(image_id);
                let w = width.max(1);
                let h = height.max(1);
                let same_size = self
                    .textures
                    .get(&slot)
                    .is_some_and(|t| t.width() == w as usize && t.height() == h as usize);
                if !same_size {
                    self.pending_uploads.retain(|u| u.tex_id != slot);
                    let tex = Self::create_private_rgba8_texture(&self.device, w, h)?;
                    self.textures.insert(slot, tex);
                }
                self.stage_texture_upload(slot, 0, 0, w, h, rgba);
                Ok(slot)
            }

            pub fn upload_rgba_region(
                &mut self,
                image_id: u64,
                x: u32,
                y: u32,
                width: u32,
                height: u32,
                rgba: &[u8],
            ) -> Result<u32> {
                let slot = self.slot_for_image(image_id);
                if width == 0
                    || height == 0
                    || rgba.is_empty()
                    || !self.textures.contains_key(&slot)
                {
                    return Ok(slot);
                }
                self.stage_texture_upload(slot, x, y, width, height, rgba);
                Ok(slot)
            }

            pub fn remove_image(&mut self, image_id: u64) {
                if let Some(slot) = self.image_slots.remove(&image_id) {
                    self.pending_retired.push(slot);
                }
            }

            /// Encodes and presents direct ops and/or a GPU-resident compute-culled retained
            /// scrolled scene onto a `CAMetalLayer` drawable in strict painter's order inside
            /// a single `MTLCommandBuffer` and `MTLRenderCommandEncoder`.
            #[allow(clippy::too_many_arguments)]
            pub fn submit_to_layer(
                &mut self,
                layer: &CAMetalLayer,
                clear_rgba: [f32; 4],
                vp: OkitViewport,
                hot_prims: &[OkitHotPrim],
                cold_exts: &[OkitColdExt],
                path_verts: &[OkitPathVertex],
                curves: &[PathCurve],
                ops: &[OkitDrawOp],
                retained_scroll: Option<(usize, [f32; 2])>,
                readback_rgba: Option<&mut Vec<u8>>,
            ) -> Result<(usize, usize)> {
                let has_path_tile_op = ops
                    .iter()
                    .any(|op| op.kind == OKIT_DRAW_PATH_TILE && op.count > 0);
                // Lazily compile PathTile, Path, and P5 compute pipelines only when used.
                if has_path_tile_op {
                    self.ensure_path_tile_pipeline()?;
                }
                if ops
                    .iter()
                    .any(|op| op.kind == OKIT_DRAW_PATH && op.count > 0)
                {
                    self.ensure_path_pipeline()?;
                }
                if retained_scroll.is_some() {
                    self.ensure_gpu_cull_pipelines()?;
                }

                // Acquire one of the 3 ring-buffer slots only after the GPU finishes the frame
                // that previously owned this slot.
                let mut permit = InFlightGuard::acquire(&self.in_flight);
                let slot = self.next_slot;
                // Safe to release textures retired when this ring slot was last used.
                for old_id in self.retired_by_slot[slot].drain(..) {
                    self.textures.remove(&old_id);
                }

                let Some(drawable) = layer.nextDrawable() else {
                    return Ok((0, 0));
                };

                let target_tex = drawable.texture();
                let (hot_buf, cold_buf) = if !hot_prims.is_empty() {
                    let hb = self
                        .hot_ring
                        .upload_slice(&self.device, slot, hot_prims)?
                        .map(|b| b as *const ProtocolObject<dyn MTLBuffer>);
                    let cb = if cold_exts.is_empty() {
                        Some(self.cold_ring.ensure_slot(&self.device, slot, 80)?
                            as *const ProtocolObject<dyn MTLBuffer>)
                    } else {
                        self.cold_ring
                            .upload_slice(&self.device, slot, cold_exts)?
                            .map(|b| b as *const ProtocolObject<dyn MTLBuffer>)
                    };
                    (hb, cb)
                } else {
                    (None, None)
                };
                let curve_buf = if curves.is_empty() {
                    if has_path_tile_op {
                        Some(self.curve_ring.ensure_slot(
                            &self.device,
                            slot,
                            super::METAL_CURVE_BYTES,
                        )? as *const ProtocolObject<dyn MTLBuffer>)
                    } else {
                        None
                    }
                } else {
                    self.curve_ring
                        .upload_slice(&self.device, slot, curves)?
                        .map(|b| b as *const ProtocolObject<dyn MTLBuffer>)
                };
                let path_buf = self
                    .path_vert_ring
                    .upload_slice(&self.device, slot, path_verts)?
                    .map(|b| b as *const ProtocolObject<dyn MTLBuffer>);
                let upload_buf = if self.pending_uploads.is_empty() {
                    None
                } else {
                    self.upload_ring
                        .upload_slice(&self.device, slot, &self.upload_bytes)?
                        .map(|b| b as *const ProtocolObject<dyn MTLBuffer>)
                };

                if retained_scroll.is_some() {
                    let max_op_prims = self
                        .retained_ops
                        .iter()
                        .filter(|op| op.kind == OKIT_DRAW_UBER)
                        .map(|op| op.count as usize)
                        .max()
                        .unwrap_or(0);
                    let max_wgs = max_op_prims.div_ceil(256);
                    let op_count = self.retained_ops.len();
                    let prim_count = self.retained_prim_count;
                    self.ensure_cull_buffers(prim_count, max_wgs, op_count)?;
                }

                let cmd_buf = self.queue.commandBuffer().ok_or(PlatformError::Internal)?;

                if let Some(ub) = upload_buf {
                    let blit = cmd_buf
                        .blitCommandEncoder()
                        .ok_or(PlatformError::Internal)?;
                    for u in &self.pending_uploads {
                        let tex = if u.tex_id == 0 {
                            self.dummy_tex.as_ref()
                        } else if let Some(t) = self.textures.get(&u.tex_id) {
                            t.as_ref()
                        } else {
                            continue;
                        };
                        unsafe {
                            blit.copyFromBuffer_sourceOffset_sourceBytesPerRow_sourceBytesPerImage_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                                &*ub,
                                u.data_offset,
                                u.bytes_per_row,
                                u.bytes_per_row * (u.height as usize),
                                MTLSize {
                                    width: u.width as usize,
                                    height: u.height as usize,
                                    depth: 1,
                                },
                                tex,
                                0,
                                0,
                                MTLOrigin {
                                    x: u.x as usize,
                                    y: u.y as usize,
                                    z: 0,
                                },
                            );
                        }
                    }
                    blit.endEncoding();
                }

                let scale = vp.scale_factor.max(0.5);
                let aa_half_pixel = 0.5 / scale;
                let aa_pad = 1.0 / scale;

                // Optional P5 3-pass order-preserving compute frustum cull before the render pass.
                if let Some((_, scroll_offset)) = retained_scroll {
                    let (Some(ret_hot), Some(ret_cold)) = (
                        self.retained_hot_buf.as_deref(),
                        self.retained_cold_buf.as_deref(),
                    ) else {
                        return Err(PlatformError::Internal);
                    };
                    let masks_buf = self.cull_masks_buf.as_deref().unwrap();
                    let counts_buf = self.cull_counts_buf.as_deref().unwrap();
                    let offsets_buf = self.cull_offsets_buf.as_deref().unwrap();
                    let indirect_buf = self.cull_indirect_buf.as_deref().unwrap();
                    let vis_idx_buf = self.cull_vis_idx_buf.as_deref().unwrap();
                    let p_count = self.cull_count_pipeline.as_ref().unwrap();
                    let p_prefix = self.cull_prefix_pipeline.as_ref().unwrap();
                    let p_scatter = self.cull_scatter_pipeline.as_ref().unwrap();

                    let compute = cmd_buf
                        .computeCommandEncoder()
                        .ok_or(PlatformError::Internal)?;
                    let tg_size = MTLSize {
                        width: 256,
                        height: 1,
                        depth: 1,
                    };
                    for (op_idx, op) in self.retained_ops.iter().enumerate() {
                        if op.kind != OKIT_DRAW_UBER || op.count == 0 {
                            continue;
                        }
                        let num_wgs = (op.count as usize).div_ceil(256);
                        let params = MetalCullParams {
                            base_prim: op.start,
                            prim_count: op.count,
                            num_wgs: num_wgs as u32,
                            op_idx: op_idx as u32,
                            viewport: [vp.logical_w, vp.logical_h],
                            scroll: scroll_offset,
                            aa_pad,
                            _pad0: 0,
                        };
                        let grid_wgs = MTLSize {
                            width: num_wgs,
                            height: 1,
                            depth: 1,
                        };
                        let grid_one = MTLSize {
                            width: 1,
                            height: 1,
                            depth: 1,
                        };
                        compute.setComputePipelineState(p_count);
                        unsafe {
                            compute.setBuffer_offset_atIndex(Some(ret_hot), 0, 0);
                            compute.setBuffer_offset_atIndex(Some(ret_cold), 0, 1);
                            compute.setBuffer_offset_atIndex(Some(masks_buf), 0, 2);
                            compute.setBuffer_offset_atIndex(Some(counts_buf), 0, 3);
                            compute.setBytes_length_atIndex(
                                NonNull::from(&params).cast(),
                                std::mem::size_of::<MetalCullParams>(),
                                4,
                            );
                        }
                        compute.dispatchThreadgroups_threadsPerThreadgroup(grid_wgs, tg_size);

                        compute.setComputePipelineState(p_prefix);
                        unsafe {
                            compute.setBuffer_offset_atIndex(Some(counts_buf), 0, 0);
                            compute.setBuffer_offset_atIndex(Some(offsets_buf), 0, 1);
                            compute.setBuffer_offset_atIndex(Some(indirect_buf), 0, 2);
                            compute.setBytes_length_atIndex(
                                NonNull::from(&params).cast(),
                                std::mem::size_of::<MetalCullParams>(),
                                3,
                            );
                        }
                        compute.dispatchThreadgroups_threadsPerThreadgroup(grid_one, tg_size);

                        compute.setComputePipelineState(p_scatter);
                        unsafe {
                            compute.setBuffer_offset_atIndex(Some(masks_buf), 0, 0);
                            compute.setBuffer_offset_atIndex(Some(offsets_buf), 0, 1);
                            compute.setBuffer_offset_atIndex(Some(vis_idx_buf), 0, 2);
                            compute.setBytes_length_atIndex(
                                NonNull::from(&params).cast(),
                                std::mem::size_of::<MetalCullParams>(),
                                3,
                            );
                        }
                        compute.dispatchThreadgroups_threadsPerThreadgroup(grid_wgs, tg_size);
                    }
                    compute.endEncoding();
                }

                let pass = MTLRenderPassDescriptor::new();
                let att = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
                att.setTexture(Some(&target_tex));
                att.setLoadAction(MTLLoadAction::Clear);
                att.setStoreAction(MTLStoreAction::Store);
                // Match OpenGL `glClearColor(r, g, b, a)` directly (straight RGBA clear).
                att.setClearColor(MTLClearColor {
                    red: f64::from(clear_rgba[0]),
                    green: f64::from(clear_rgba[1]),
                    blue: f64::from(clear_rgba[2]),
                    alpha: f64::from(clear_rgba[3]),
                });

                let encoder = cmd_buf
                    .renderCommandEncoderWithDescriptor(&pass)
                    .ok_or(PlatformError::Internal)?;
                let target_w = (target_tex.width().max(1)) as f64;
                let target_h = (target_tex.height().max(1)) as f64;
                encoder.setViewport(MTLViewport {
                    originX: 0.0,
                    originY: 0.0,
                    width: f64::from(vp.phys_w.max(1.0)).min(target_w),
                    height: f64::from(vp.phys_h.max(1.0)).min(target_h),
                    znear: 0.0,
                    zfar: 1.0,
                });
                unsafe {
                    encoder.setFragmentSamplerState_atIndex(Some(&self.sampler), 0);
                }

                let mut draw_calls = 0usize;
                let encode_direct_slice = |slice: &[OkitDrawOp], draw_calls: &mut usize| {
                    for op in slice {
                        if op.count == 0 {
                            continue;
                        }
                        match op.kind {
                            OKIT_DRAW_UBER => {
                                let (Some(hb), Some(cb)) = (hot_buf, cold_buf) else {
                                    continue;
                                };
                                encoder.setRenderPipelineState(&self.uber_pipeline);
                                let uniforms = MetalUniforms {
                                    viewport: [vp.logical_w, vp.logical_h],
                                    aa_half_pixel,
                                    base_prim: op.start,
                                    scroll: [0.0, 0.0],
                                    _pad: [0.0, 0.0],
                                };
                                let tex = self
                                    .textures
                                    .get(&op.texture)
                                    .map_or(self.dummy_tex.as_ref(), |t| t.as_ref());
                                unsafe {
                                    encoder.setVertexBuffer_offset_atIndex(Some(&*hb), 0, 0);
                                    encoder.setVertexBuffer_offset_atIndex(Some(&*cb), 0, 2);
                                    encoder.setFragmentBuffer_offset_atIndex(Some(&*cb), 0, 2);
                                    encoder.setVertexBytes_length_atIndex(
                                        NonNull::from(&uniforms).cast(),
                                        std::mem::size_of::<MetalUniforms>(),
                                        1,
                                    );
                                    encoder.setFragmentBytes_length_atIndex(
                                        NonNull::from(&uniforms).cast(),
                                        std::mem::size_of::<MetalUniforms>(),
                                        1,
                                    );
                                    encoder.setFragmentTexture_atIndex(Some(tex), 0);
                                    encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                                        MTLPrimitiveType::Triangle,
                                        0,
                                        6,
                                        op.count as usize,
                                    );
                                }
                                *draw_calls += 1;
                            }
                            OKIT_DRAW_PATH_TILE => {
                                let (Some(hb), Some(coldb), Some(curvb), Some(pt_pipe)) = (
                                    hot_buf,
                                    cold_buf,
                                    curve_buf,
                                    self.path_tile_pipeline.as_ref(),
                                ) else {
                                    continue;
                                };
                                encoder.setRenderPipelineState(pt_pipe);
                                let uniforms = MetalUniforms {
                                    viewport: [vp.phys_w, vp.phys_h],
                                    aa_half_pixel: 0.0,
                                    base_prim: op.start,
                                    scroll: [0.0, 0.0],
                                    _pad: [0.0, 0.0],
                                };
                                unsafe {
                                    encoder.setVertexBuffer_offset_atIndex(Some(&*hb), 0, 0);
                                    encoder.setVertexBuffer_offset_atIndex(Some(&*coldb), 0, 2);
                                    encoder.setFragmentBuffer_offset_atIndex(Some(&*hb), 0, 0);
                                    encoder.setFragmentBuffer_offset_atIndex(Some(&*curvb), 0, 1);
                                    encoder.setFragmentBuffer_offset_atIndex(Some(&*coldb), 0, 2);
                                    encoder.setVertexBytes_length_atIndex(
                                        NonNull::from(&uniforms).cast(),
                                        std::mem::size_of::<MetalUniforms>(),
                                        1,
                                    );
                                    encoder.drawPrimitives_vertexStart_vertexCount_instanceCount(
                                        MTLPrimitiveType::Triangle,
                                        0,
                                        6,
                                        op.count as usize,
                                    );
                                }
                                *draw_calls += 1;
                            }
                            OKIT_DRAW_PATH => {
                                let (Some(vb), Some(path_pipe)) =
                                    (path_buf, self.path_pipeline.as_ref())
                                else {
                                    continue;
                                };
                                encoder.setRenderPipelineState(path_pipe);
                                let uniforms = MetalUniforms {
                                    viewport: [vp.logical_w, vp.logical_h],
                                    aa_half_pixel,
                                    base_prim: 0,
                                    scroll: [0.0, 0.0],
                                    _pad: [0.0, 0.0],
                                };
                                unsafe {
                                    encoder.setVertexBuffer_offset_atIndex(Some(&*vb), 0, 0);
                                    encoder.setVertexBytes_length_atIndex(
                                        NonNull::from(&uniforms).cast(),
                                        std::mem::size_of::<MetalUniforms>(),
                                        1,
                                    );
                                    encoder.setFragmentBytes_length_atIndex(
                                        NonNull::from(&uniforms).cast(),
                                        std::mem::size_of::<MetalUniforms>(),
                                        1,
                                    );
                                    encoder.drawPrimitives_vertexStart_vertexCount(
                                        MTLPrimitiveType::Triangle,
                                        op.start as usize,
                                        op.count as usize,
                                    );
                                }
                                *draw_calls += 1;
                            }
                            _ => {}
                        }
                    }
                };

                if let Some((insert_idx, scroll_offset)) = retained_scroll {
                    let split = insert_idx.min(ops.len());
                    encode_direct_slice(&ops[..split], &mut draw_calls);

                    let ret_hot = self.retained_hot_buf.as_deref().unwrap();
                    let ret_cold = self.retained_cold_buf.as_deref().unwrap();
                    let vis_idx_buf = self.cull_vis_idx_buf.as_deref().unwrap();
                    let indirect_buf = self.cull_indirect_buf.as_deref().unwrap();
                    let ind_pipe = self.uber_indirect_pipeline.as_ref().unwrap();
                    encoder.setRenderPipelineState(ind_pipe);
                    unsafe {
                        encoder.setVertexBuffer_offset_atIndex(Some(ret_hot), 0, 0);
                        encoder.setVertexBuffer_offset_atIndex(Some(ret_cold), 0, 2);
                        encoder.setVertexBuffer_offset_atIndex(Some(vis_idx_buf), 0, 3);
                        encoder.setFragmentBuffer_offset_atIndex(Some(ret_cold), 0, 2);
                    }
                    for (op_idx, op) in self.retained_ops.iter().enumerate() {
                        if op.kind != OKIT_DRAW_UBER || op.count == 0 {
                            continue;
                        }
                        let uniforms = MetalUniforms {
                            viewport: [vp.logical_w, vp.logical_h],
                            aa_half_pixel,
                            base_prim: op.start,
                            scroll: scroll_offset,
                            _pad: [0.0, 0.0],
                        };
                        let tex = self
                            .textures
                            .get(&op.texture)
                            .map_or(self.dummy_tex.as_ref(), |t| t.as_ref());
                        unsafe {
                            encoder.setVertexBytes_length_atIndex(
                                NonNull::from(&uniforms).cast(),
                                std::mem::size_of::<MetalUniforms>(),
                                1,
                            );
                            encoder.setFragmentBytes_length_atIndex(
                                NonNull::from(&uniforms).cast(),
                                std::mem::size_of::<MetalUniforms>(),
                                1,
                            );
                            encoder.setFragmentTexture_atIndex(Some(tex), 0);
                            encoder.drawPrimitives_indirectBuffer_indirectBufferOffset(
                                MTLPrimitiveType::Triangle,
                                indirect_buf,
                                op_idx * 16,
                            );
                        }
                        draw_calls += 1;
                    }

                    encode_direct_slice(&ops[split..], &mut draw_calls);
                } else {
                    encode_direct_slice(ops, &mut draw_calls);
                }

                encoder.endEncoding();

                // Blit into a StorageModeShared staging buffer BEFORE presentDrawable so readback
                // works reliably on both Managed/Private macOS drawables and Private iOS drawables.
                let readback_staging = if let Some(out) = readback_rgba {
                    let w = target_tex.width();
                    let h = target_tex.height();
                    let row_bytes = w * 4;
                    let total_bytes = row_bytes * h;
                    if total_bytes > 0 {
                        let staging_buf = self
                            .device
                            .newBufferWithLength_options(
                                total_bytes,
                                MTLResourceOptions::StorageModeShared,
                            )
                            .ok_or(PlatformError::Internal)?;
                        let blit = cmd_buf
                            .blitCommandEncoder()
                            .ok_or(PlatformError::Internal)?;
                        unsafe {
                            blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toBuffer_destinationOffset_destinationBytesPerRow_destinationBytesPerImage(
                                &target_tex,
                                0,
                                0,
                                MTLOrigin { x: 0, y: 0, z: 0 },
                                MTLSize {
                                    width: w,
                                    height: h,
                                    depth: 1,
                                },
                                &staging_buf,
                                0,
                                row_bytes,
                                total_bytes,
                            );
                        }
                        blit.endEncoding();
                        Some((out, staging_buf, total_bytes))
                    } else {
                        out.clear();
                        None
                    }
                } else {
                    None
                };

                let mtl_drawable: &ProtocolObject<dyn MTLDrawable> =
                    ProtocolObject::from_ref(&*drawable);
                cmd_buf.presentDrawable(mtl_drawable);

                let in_flight_done = Arc::clone(&self.in_flight);
                let block =
                    RcBlock::new(move |_cmd: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                        let (lock, cvar) = &*in_flight_done;
                        let mut count = lock.lock().unwrap();
                        *count = count.saturating_sub(1);
                        cvar.notify_one();
                    });
                unsafe {
                    cmd_buf.addCompletedHandler(&*block as *const _ as *mut _);
                }
                permit.disarm();
                cmd_buf.commit();
                // Commit succeeded: advance ring slot, bind retired textures to this slot, and
                // clear staged upload buffers only after the command buffer owns them.
                self.pending_uploads.clear();
                self.upload_bytes.clear();
                if !self.pending_retired.is_empty() {
                    self.retired_by_slot[slot].append(&mut self.pending_retired);
                }
                self.next_slot = (slot + 1) % RING_SLOTS;

                if let Some((out, staging_buf, total_bytes)) = readback_staging {
                    cmd_buf.waitUntilCompleted();
                    out.resize(total_bytes, 0);
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            staging_buf.contents().as_ptr().cast::<u8>(),
                            out.as_mut_ptr(),
                            total_bytes,
                        );
                    }
                    // Swizzle BGRA8Unorm -> RGBA8.
                    for px in out.as_chunks_mut::<4>().0 {
                        px.swap(0, 2);
                    }
                }

                let uploaded_bytes = std::mem::size_of_val(hot_prims)
                    + std::mem::size_of_val(cold_exts)
                    + std::mem::size_of_val(curves)
                    + std::mem::size_of_val(path_verts);
                Ok((draw_calls, uploaded_bytes))
            }
        }
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub(crate) use runtime::MetalPullRenderer;

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn metal_pull_abi_and_msl_shaders_match_c11_pull_scene() {
            assert!(verify_metal_abi_layout());
            assert_eq!(METAL_PRIM_BYTES, 128);
            assert_eq!(METAL_HOT_PRIM_BYTES, 48);
            assert_eq!(METAL_COLD_EXT_BYTES, 80);
            assert_eq!(METAL_CURVE_BYTES, 36);
            assert_eq!(METAL_PATH_VERTEX_BYTES, 52);

            for entry in [
                "struct OkitPullPrim",
                "struct OkitHotPrim",
                "struct OkitColdExt",
                "struct OkitDrawIndirectArgs",
                "struct OkitPathCurve",
                "struct OkitPathVertex",
                "vertex UberOut okit_uber_vert",
                "vertex UberOut okit_uber_vert_indirect",
                "fragment float4 okit_uber_frag",
                "fragment float4 okit_uber_frag_scrolled",
                "vertex PathTileOut okit_path_tile_vert",
                "fragment float4 okit_path_tile_frag",
                "vertex PathOut okit_path_vert",
                "fragment float4 okit_path_frag",
                "kernel void okit_cull_count",
                "kernel void okit_cull_prefix",
                "kernel void okit_cull_scatter",
                "okit_linear_srgb_to_oklab",
                "okit_blurred_rounded_rect",
                "okit_monotone_quadratic_root",
            ] {
                assert!(
                    OKIT_METAL_SHADER_SOURCE.contains(entry),
                    "missing expected MSL symbol/entry `{entry}`"
                );
            }

            // Exercise the shared freestanding C11 hot/cold packer on a hot-only quad,
            // a hot-only dyadic-UV glyph sprite, and a cold bordered quad.
            let mut enc = crate::scene_gl::SceneBatchEncoder::default();
            let r = gedk_platform::Rect::new(10.0, 20.0, 30.0, 40.0);
            let mask = gedk_platform::Rect::new(0.0, 0.0, 100.0, 100.0);
            enc.push_quad(
                r,
                mask,
                gedk_platform::scene::QuadBackground::Solid([0.2, 0.4, 0.6, 1.0]),
                [0.0; 4],
                gedk_platform::scene::Corners::all(4.0),
                gedk_platform::scene::Edges::ZERO,
                gedk_platform::scene::BorderStyle::Solid,
            );
            enc.push_sprite(
                1,
                r,
                mask,
                [1.0 / 2048.0, 2.0 / 2048.0, 17.0 / 2048.0, 18.0 / 2048.0],
                [1.0, 1.0, 1.0, 1.0],
                [0.0; 4],
                0.0,
                false,
                false,
                [[1.0, 0.0], [0.0, 1.0]],
                [0.0, 0.0],
            );
            enc.push_quad(
                r,
                mask,
                gedk_platform::scene::QuadBackground::Solid([0.8, 0.1, 0.2, 1.0]),
                [1.0; 4],
                gedk_platform::scene::Corners::all(4.0),
                gedk_platform::scene::Edges::all(2.0),
                gedk_platform::scene::BorderStyle::Solid,
            );
            let hot = enc.hot_prims();
            let cold = enc.cold_exts();
            assert_eq!(hot.len(), 3);
            assert_eq!(cold.len(), 1, "only bordered quad should spill to cold");
            assert_eq!(hot[0].flags_and_ext >> 12, 0);
            assert_eq!(hot[1].flags_and_ext >> 12, 0);
            assert_ne!(
                hot[1].flags_and_ext & 2048,
                0,
                "dyadic glyph UV must pack hot-only"
            );
            assert_eq!(hot[2].flags_and_ext >> 12, 1);
        }

        #[test]
        fn break_uber_coalesce_preserves_metal_retained_scroll_painters_order() {
            let mut enc = crate::scene_gl::SceneBatchEncoder::default();
            let r = gedk_platform::Rect::new(10.0, 20.0, 30.0, 40.0);
            let mask = gedk_platform::Rect::new(0.0, 0.0, 100.0, 100.0);
            enc.push_quad(
                r,
                mask,
                gedk_platform::scene::QuadBackground::Solid([0.1, 0.2, 0.3, 1.0]),
                [0.0; 4],
                gedk_platform::scene::Corners::ZERO,
                gedk_platform::scene::Edges::ZERO,
                gedk_platform::scene::BorderStyle::Solid,
            );
            let insert_idx = enc.ops().len();
            assert_eq!(insert_idx, 1);
            enc.break_uber_coalesce();
            enc.push_quad(
                r,
                mask,
                gedk_platform::scene::QuadBackground::Solid([0.9, 0.8, 0.7, 1.0]),
                [0.0; 4],
                gedk_platform::scene::Corners::ZERO,
                gedk_platform::scene::Edges::ZERO,
                gedk_platform::scene::BorderStyle::Solid,
            );
            assert_eq!(enc.ops().len(), 2);
            assert_eq!(enc.ops()[0].start, 0);
            assert_eq!(enc.ops()[0].count, 1);
            assert_eq!(enc.ops()[1].start, 1);
            assert_eq!(enc.ops()[1].count, 1);
            // Subsequent post-scroll quads continue coalescing into ops[insert_idx].
            enc.push_quad(
                r,
                mask,
                gedk_platform::scene::QuadBackground::Solid([0.4, 0.5, 0.6, 1.0]),
                [0.0; 4],
                gedk_platform::scene::Corners::ZERO,
                gedk_platform::scene::Edges::ZERO,
                gedk_platform::scene::BorderStyle::Solid,
            );
            assert_eq!(enc.ops().len(), 2);
            assert_eq!(enc.ops()[1].count, 2);
        }
    }
}
