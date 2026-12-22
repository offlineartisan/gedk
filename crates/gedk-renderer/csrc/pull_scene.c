#include "pull_scene.h"

#if defined(_WIN32) && !defined(_WIN64)
#define OKIT_GLAPI __stdcall
#else
#define OKIT_GLAPI
#endif

/* Minimal OpenGL 3.3 Core / OpenGL ES 3.0 types & constants (zero OS GL headers). */
typedef uint32_t GLenum;
typedef uint32_t GLuint;
typedef int32_t  GLint;
typedef int32_t  GLsizei;
typedef float    GLfloat;
typedef uint8_t  GLboolean;
typedef uint32_t GLbitfield;
typedef intptr_t GLintptr;
typedef intptr_t GLsizeiptr;
typedef uint64_t GLuint64;
typedef void    *GLsync;

#define OKIT_GL_FALSE              0u
#define OKIT_GL_TRIANGLES          0x0004u
#define OKIT_GL_UNSIGNED_BYTE      0x1401u
#define OKIT_GL_FLOAT              0x1406u
#define OKIT_GL_RGBA               0x1908u
#define OKIT_GL_RGBA8              0x8058
#define OKIT_GL_RGBA32F            0x8814
#define OKIT_GL_TEXTURE_2D         0x0DE1u
#define OKIT_GL_TEXTURE0           0x84C0u
#define OKIT_GL_TEXTURE1           0x84C1u
#define OKIT_GL_TEXTURE_MAG_FILTER 0x2800u
#define OKIT_GL_TEXTURE_MIN_FILTER 0x2801u
#define OKIT_GL_TEXTURE_WRAP_S     0x2802u
#define OKIT_GL_TEXTURE_WRAP_T     0x2803u
#define OKIT_GL_NEAREST            0x2600
#define OKIT_GL_LINEAR             0x2601
#define OKIT_GL_CLAMP_TO_EDGE      0x812F
#define OKIT_GL_UNPACK_ALIGNMENT   0x0CF5u
#define OKIT_GL_ARRAY_BUFFER       0x8892u
#define OKIT_GL_STATIC_DRAW        0x88E4u
#define OKIT_GL_DYNAMIC_DRAW       0x88E8u
#define OKIT_GL_FRAGMENT_SHADER    0x8B30u
#define OKIT_GL_VERTEX_SHADER      0x8B31u
#define OKIT_GL_COMPUTE_SHADER     0x91B9u
#define OKIT_GL_COMPILE_STATUS     0x8B81u
#define OKIT_GL_LINK_STATUS        0x8B82u
#define OKIT_GL_MAJOR_VERSION                      0x821Bu
#define OKIT_GL_MINOR_VERSION                      0x821Cu
#define OKIT_GL_SHADER_STORAGE_BUFFER              0x90D2u
#define OKIT_GL_SHADER_STORAGE_BUFFER_OFFSET_ALIGN 0x90DFu
#define OKIT_GL_COPY_READ_BUFFER                   0x8F36u
#define OKIT_GL_COPY_WRITE_BUFFER                  0x8F37u
#define OKIT_GL_DRAW_INDIRECT_BUFFER               0x8F3Fu
#define OKIT_GL_COMMAND_BARRIER_BIT                0x00000040u
#define OKIT_GL_SHADER_STORAGE_BARRIER_BIT         0x00002000u
#define OKIT_GL_MAP_WRITE_BIT                      0x0002u
#define OKIT_GL_MAP_PERSISTENT_BIT                 0x0040u
#define OKIT_GL_MAP_COHERENT_BIT                   0x0080u
#define OKIT_GL_DYNAMIC_STORAGE_BIT                0x0100u
#define OKIT_GL_SYNC_GPU_COMMANDS_COMPLETE         0x9117u
#define OKIT_GL_SYNC_FLUSH_COMMANDS_BIT            0x00000001u
#define OKIT_GL_TIMEOUT_EXPIRED                    0x911Bu

#define OKIT_GL_SUBGROUP_SIZE_KHR                  0x9532u
#define OKIT_GL_SUBGROUP_SUPPORTED_STAGES_KHR      0x9533u
#define OKIT_GL_SUBGROUP_SUPPORTED_FEATURES_KHR    0x9534u
#define OKIT_GL_COMPUTE_SHADER_BIT                 0x00000020u
#define OKIT_GL_SUBGROUP_FEATURE_BASIC_BIT_KHR     0x00000001u
#define OKIT_GL_SUBGROUP_FEATURE_ARITH_BIT_KHR     0x00000004u
#define OKIT_GL_SUBGROUP_FEATURE_BALLOT_BIT_KHR    0x00000008u
#define OKIT_GPU_CULL_SINGLE_WG_MAX                4096u

#define OKIT_INITIAL_PATH_VBO_BYTES (16u * 1024u)
#define OKIT_SSBO_MAX_INFLIGHT      128u
#define OKIT_INITIAL_HOT_BUF_BYTES  (256u * 1024u)
#define OKIT_INITIAL_COLD_BUF_BYTES (128u * 1024u)
#define OKIT_SSBO_DIFF_MAX_PRIMS    32u
#define OKIT_GPU_CULL_MAX_WGS       1024u
#define OKIT_GPU_CULL_MAX_CHUNK     (OKIT_GPU_CULL_MAX_WGS * 256u)
#define OKIT_INITIAL_VIS_IDX_CAP    16384u

/* Word-wide differential upload tuning constants (matched to 1024-texel PoT texture). */
#define OKIT_PRIM_DIFF_BLOCK_TEXELS 8u
#define OKIT_PRIM_SPAN_MERGE_GAP    256u
#define OKIT_PRIM_MAX_DIRTY_SPANS   32u
#define OKIT_PRIM_ROW_EDGE_SNAP     256u

typedef GLuint (OKIT_GLAPI *pfn_glCreateShader)(GLenum);
typedef void   (OKIT_GLAPI *pfn_glShaderSource)(GLuint, GLsizei, const char *const *, const GLint *);
typedef void   (OKIT_GLAPI *pfn_glCompileShader)(GLuint);
typedef void   (OKIT_GLAPI *pfn_glGetShaderiv)(GLuint, GLenum, GLint *);
typedef void   (OKIT_GLAPI *pfn_glDeleteShader)(GLuint);
typedef GLuint (OKIT_GLAPI *pfn_glCreateProgram)(void);
typedef void   (OKIT_GLAPI *pfn_glAttachShader)(GLuint, GLuint);
typedef void   (OKIT_GLAPI *pfn_glLinkProgram)(GLuint);
typedef void   (OKIT_GLAPI *pfn_glGetProgramiv)(GLuint, GLenum, GLint *);
typedef void   (OKIT_GLAPI *pfn_glUseProgram)(GLuint);
typedef void   (OKIT_GLAPI *pfn_glDeleteProgram)(GLuint);
typedef GLint  (OKIT_GLAPI *pfn_glGetUniformLocation)(GLuint, const char *);
typedef void   (OKIT_GLAPI *pfn_glUniform1i)(GLint, GLint);
typedef void   (OKIT_GLAPI *pfn_glUniform1f)(GLint, GLfloat);
typedef void   (OKIT_GLAPI *pfn_glUniform2f)(GLint, GLfloat, GLfloat);
typedef void   (OKIT_GLAPI *pfn_glGenVertexArrays)(GLsizei, GLuint *);
typedef void   (OKIT_GLAPI *pfn_glBindVertexArray)(GLuint);
typedef void   (OKIT_GLAPI *pfn_glDeleteVertexArrays)(GLsizei, const GLuint *);
typedef void   (OKIT_GLAPI *pfn_glGenBuffers)(GLsizei, GLuint *);
typedef void   (OKIT_GLAPI *pfn_glBindBuffer)(GLenum, GLuint);
typedef void   (OKIT_GLAPI *pfn_glBufferData)(GLenum, GLsizeiptr, const void *, GLenum);
typedef void   (OKIT_GLAPI *pfn_glBufferSubData)(GLenum, GLintptr, GLsizeiptr, const void *);
typedef void   (OKIT_GLAPI *pfn_glDeleteBuffers)(GLsizei, const GLuint *);
typedef void   (OKIT_GLAPI *pfn_glEnableVertexAttribArray)(GLuint);
typedef void   (OKIT_GLAPI *pfn_glVertexAttribPointer)(GLuint, GLint, GLenum, GLboolean, GLsizei, const void *);
typedef void   (OKIT_GLAPI *pfn_glDrawArrays)(GLenum, GLint, GLsizei);
typedef void   (OKIT_GLAPI *pfn_glDrawArraysInstanced)(GLenum, GLint, GLsizei, GLsizei);
typedef void   (OKIT_GLAPI *pfn_glGenTextures)(GLsizei, GLuint *);
typedef void   (OKIT_GLAPI *pfn_glBindTexture)(GLenum, GLuint);
typedef void   (OKIT_GLAPI *pfn_glActiveTexture)(GLenum);
typedef void   (OKIT_GLAPI *pfn_glTexParameteri)(GLenum, GLenum, GLint);
typedef void   (OKIT_GLAPI *pfn_glTexImage2D)(GLenum, GLint, GLint, GLsizei, GLsizei, GLint, GLenum, GLenum, const void *);
typedef void   (OKIT_GLAPI *pfn_glTexSubImage2D)(GLenum, GLint, GLint, GLint, GLsizei, GLsizei, GLenum, GLenum, const void *);
typedef void   (OKIT_GLAPI *pfn_glDeleteTextures)(GLsizei, const GLuint *);
typedef void   (OKIT_GLAPI *pfn_glPixelStorei)(GLenum, GLint);
typedef void   (OKIT_GLAPI *pfn_glGetIntegerv)(GLenum, GLint *);
typedef void   (OKIT_GLAPI *pfn_glBindBufferRange)(GLenum, GLuint, GLuint, GLintptr, GLsizeiptr);
typedef void   (OKIT_GLAPI *pfn_glBufferStorage)(GLenum, GLsizeiptr, const void *, GLbitfield);
typedef void  *(OKIT_GLAPI *pfn_glMapBufferRange)(GLenum, GLintptr, GLsizeiptr, GLbitfield);
typedef GLboolean (OKIT_GLAPI *pfn_glUnmapBuffer)(GLenum);
typedef GLsync (OKIT_GLAPI *pfn_glFenceSync)(GLenum, GLbitfield);
typedef GLenum (OKIT_GLAPI *pfn_glClientWaitSync)(GLsync, GLbitfield, GLuint64);
typedef void   (OKIT_GLAPI *pfn_glDeleteSync)(GLsync);
typedef GLenum (OKIT_GLAPI *pfn_glGetError)(void);
typedef void   (OKIT_GLAPI *pfn_glCopyBufferSubData)(GLenum, GLenum, GLintptr, GLintptr, GLsizeiptr);
typedef void   (OKIT_GLAPI *pfn_glUniform1ui)(GLint, GLuint);
typedef void   (OKIT_GLAPI *pfn_glBindBufferBase)(GLenum, GLuint, GLuint);
typedef void   (OKIT_GLAPI *pfn_glDispatchCompute)(GLuint, GLuint, GLuint);
typedef void   (OKIT_GLAPI *pfn_glMemoryBarrier)(GLbitfield);
typedef void   (OKIT_GLAPI *pfn_glDrawArraysIndirect)(GLenum, const void *);

typedef struct okit_gl_fns {
    pfn_glCreateShader            glCreateShader;
    pfn_glShaderSource            glShaderSource;
    pfn_glCompileShader           glCompileShader;
    pfn_glGetShaderiv             glGetShaderiv;
    pfn_glDeleteShader            glDeleteShader;
    pfn_glCreateProgram           glCreateProgram;
    pfn_glAttachShader            glAttachShader;
    pfn_glLinkProgram             glLinkProgram;
    pfn_glGetProgramiv            glGetProgramiv;
    pfn_glUseProgram              glUseProgram;
    pfn_glDeleteProgram           glDeleteProgram;
    pfn_glGetUniformLocation      glGetUniformLocation;
    pfn_glUniform1i               glUniform1i;
    pfn_glUniform1f               glUniform1f;
    pfn_glUniform2f               glUniform2f;
    pfn_glGenVertexArrays         glGenVertexArrays;
    pfn_glBindVertexArray         glBindVertexArray;
    pfn_glDeleteVertexArrays      glDeleteVertexArrays;
    pfn_glGenBuffers              glGenBuffers;
    pfn_glBindBuffer              glBindBuffer;
    pfn_glBufferData              glBufferData;
    pfn_glBufferSubData           glBufferSubData;
    pfn_glDeleteBuffers           glDeleteBuffers;
    pfn_glEnableVertexAttribArray glEnableVertexAttribArray;
    pfn_glVertexAttribPointer     glVertexAttribPointer;
    pfn_glDrawArrays              glDrawArrays;
    pfn_glDrawArraysInstanced     glDrawArraysInstanced;
    pfn_glGenTextures             glGenTextures;
    pfn_glBindTexture             glBindTexture;
    pfn_glActiveTexture           glActiveTexture;
    pfn_glTexParameteri           glTexParameteri;
    pfn_glTexImage2D              glTexImage2D;
    pfn_glTexSubImage2D           glTexSubImage2D;
    pfn_glDeleteTextures          glDeleteTextures;
    pfn_glPixelStorei             glPixelStorei;
    /* Optional GL 4.4 persistent coherent SSBO & sync entry points. */
    pfn_glGetIntegerv             glGetIntegerv;
    pfn_glBindBufferRange         glBindBufferRange;
    pfn_glBufferStorage           glBufferStorage;
    pfn_glMapBufferRange          glMapBufferRange;
    pfn_glUnmapBuffer             glUnmapBuffer;
    pfn_glFenceSync               glFenceSync;
    pfn_glClientWaitSync          glClientWaitSync;
    pfn_glDeleteSync              glDeleteSync;
    pfn_glGetError                glGetError;
    pfn_glCopyBufferSubData       glCopyBufferSubData;
    /* Optional GL 4.3 compute frustum culler + indirect draw entry points. */
    pfn_glUniform1ui              glUniform1ui;
    pfn_glBindBufferBase          glBindBufferBase;
    pfn_glDispatchCompute         glDispatchCompute;
    pfn_glMemoryBarrier           glMemoryBarrier;
    pfn_glDrawArraysIndirect      glDrawArraysIndirect;
} okit_gl_fns;

_Static_assert(sizeof(okit_hot_prim) == 48u, "okit_hot_prim must be 48 bytes");
_Static_assert(_Alignof(okit_hot_prim) == 16u, "okit_hot_prim must be 16-byte aligned");
_Static_assert(sizeof(okit_cold_ext) == 80u, "okit_cold_ext must be 80 bytes");
_Static_assert(_Alignof(okit_cold_ext) == 16u, "okit_cold_ext must be 16-byte aligned");

typedef struct okit_prog_state {
    GLuint program;
    GLint  u_viewport;
    GLint  u_aa_half_pixel;
    GLint  u_base_prim;
    GLint  u_scroll;
    bool   has_cached_vp;
    float  cached_vp_w;
    float  cached_vp_h;
    bool   has_cached_aa;
    float  cached_aa;
    bool   has_cached_base;
    GLint  cached_base;
    bool   has_cached_scroll;
    float  cached_scroll_x;
    float  cached_scroll_y;
} okit_prog_state;

typedef struct okit_ssbo_fence_entry {
    size_t hot_start;
    size_t hot_end;
    size_t cold_start;
    size_t cold_end;
    GLsync fence;
} okit_ssbo_fence_entry;

struct okit_pull_renderer {
    okit_gl_fns gl;
    bool        is_gles;
    bool        shared_gl_context;

    okit_prog_state prog_uber;
    okit_prog_state prog_path_tile;
    okit_prog_state prog_path;

    /* Optional GL 4.4 persistent coherent mapped 48B hot / 80B cold bump-ring SSBO path. */
    bool                  use_ssbo;
    bool                  active_prim_is_ssbo;
    bool                  retained_prim_is_ssbo;
    size_t                ssbo_align;
    okit_prog_state       prog_uber_ssbo;
    okit_prog_state       prog_path_tile_ssbo;
    GLuint                curve_ssbo;
    size_t                curve_ssbo_cap_bytes;
    GLuint                ssbo_hot;
    GLuint                ssbo_cold;
    uint8_t              *map_hot;
    uint8_t              *map_cold;
    size_t                ssbo_hot_buf_bytes;
    size_t                ssbo_cold_buf_bytes;
    size_t                ssbo_hot_write_off;
    size_t                ssbo_cold_write_off;
    size_t                ssbo_active_hot_off;
    size_t                ssbo_active_cold_off;
    size_t                ssbo_active_hot_count;
    size_t                ssbo_active_cold_count;
    bool                  ssbo_active_needs_fence;
    bool                  ssbo_pending_has_hot;
    bool                  ssbo_pending_has_cold;
    size_t                ssbo_pending_hot_start;
    size_t                ssbo_pending_hot_end;
    size_t                ssbo_pending_cold_start;
    size_t                ssbo_pending_cold_end;
    okit_ssbo_fence_entry ssbo_fences[OKIT_SSBO_MAX_INFLIGHT];
    uint32_t              ssbo_fence_head;
    uint32_t              ssbo_fence_count;

    /* Dedicated VRAM (GL_STATIC_DRAW) diff SSBO for 16B sub-data patches without WC sync stalls. */
    bool            ssbo_active_is_diff;
    GLuint          ssbo_diff_hot;
    GLuint          ssbo_diff_cold;
    size_t          ssbo_diff_hot_cap;
    size_t          ssbo_diff_cold_cap;
    okit_hot_prim  *ssbo_shadow_hot;
    size_t          ssbo_shadow_hot_cap;
    size_t          ssbo_shadow_prim_count;
    okit_cold_ext  *ssbo_shadow_cold;
    size_t          ssbo_shadow_cold_cap;
    size_t          ssbo_shadow_cold_count;
    bool            ssbo_shadow_valid;
    uint32_t        ssbo_stream_streak;
    bool            ssbo_has_head_sig;
    size_t          ssbo_head_sig_count;
    okit_hot_prim   ssbo_head_sig[4];

    GLuint empty_vao;
    GLuint path_vao;
    GLuint dummy_tex;

    /* Unified primitive GL_RGBA32F texture (PoT width = OKIT_PRIM_TEX_WIDTH = 1024; GL 3.3/GLES 3.0 fallback). */
    GLuint          prim_tex;
    size_t          prim_tex_height;
    float          *shadow_prims;
    size_t          shadow_prims_cap_floats;
    size_t          uploaded_prim_texels;
    okit_pull_prim *tex_expand_prims;
    size_t          tex_expand_prims_cap;

    /* Path Bezier curve GL_RGBA32F texture (width = OKIT_CURVE_TEX_WIDTH = 1024). */
    GLuint curve_tex;
    size_t curve_tex_height;
    float *shadow_curves;
    size_t shadow_curves_cap_floats;
    size_t uploaded_curve_count;

    /* Path triangle-mesh VBO (13 floats/vertex). */
    GLuint path_vbo;
    size_t path_vbo_cap_bytes;
    float *shadow_path_verts;
    size_t shadow_path_cap_floats;
    size_t uploaded_path_floats;

    /* Retained scene replay state (0-byte upload replay for unchanged frames). */
    bool              has_retained;
    okit_retained_key retained_key;
    float             retained_logical_w;
    float             retained_logical_h;
    float             retained_phys_w;
    float             retained_phys_h;
    okit_draw_op     *retained_ops;
    size_t            retained_op_count;
    size_t            retained_op_cap;

    /* Optional GL 4.3+ GPU-resident retained scene + 3-pass compute frustum culler + indirect draw. */
    bool              has_gpu_cull;
    bool              gpu_cull_ready;
    uint32_t          gpu_cull_threshold;
    GLuint            prog_cull_single;
    GLuint            prog_cull_count;
    GLuint            prog_cull_prefix;
    GLuint            prog_cull_scatter;
    GLint             u_sgl_base;
    GLint             u_sgl_count;
    GLint             u_sgl_vp;
    GLint             u_sgl_scroll;
    GLint             u_sgl_pad;
    bool              has_cached_sgl;
    uint32_t          cached_sgl_base;
    uint32_t          cached_sgl_count;
    float             cached_sgl_vp_w;
    float             cached_sgl_vp_h;
    float             cached_sgl_pad;
    GLint             u_cnt_base;
    GLint             u_cnt_count;
    GLint             u_cnt_vp;
    GLint             u_cnt_scroll;
    GLint             u_cnt_pad;
    GLint             u_pre_wgs;
    GLint             u_sct_base;
    GLint             u_sct_count;
    bool              has_cached_cnt;
    uint32_t          cached_cnt_base;
    uint32_t          cached_cnt_count;
    float             cached_cnt_vp_w;
    float             cached_cnt_vp_h;
    float             cached_cnt_pad;
    bool              has_cached_pre;
    uint32_t          cached_pre_wgs;
    bool              has_cached_sct;
    uint32_t          cached_sct_base;
    uint32_t          cached_sct_count;
    okit_prog_state   prog_uber_ssbo_indirect;
    GLuint            ssbo_cull_masks;
    GLuint            ssbo_cull_counts;
    GLuint            ssbo_cull_offsets;
    GLuint            ssbo_cull_indirect;
    GLuint            ssbo_cull_vis_idx;
    size_t            ssbo_cull_vis_idx_cap;
    GLuint            ssbo_retained_hot;
    GLuint            ssbo_retained_cold;
    size_t            ssbo_retained_hot_cap;
    size_t            ssbo_retained_cold_cap;
    bool              has_gpu_retained;
    okit_retained_key gpu_retained_key;
    okit_draw_op     *gpu_retained_ops;
    size_t            gpu_retained_op_count;
    size_t            gpu_retained_op_cap;
    bool              gpu_cull_cache_valid;
    float             gpu_cull_cached_vp_w;
    float             gpu_cull_cached_vp_h;
    float             gpu_cull_cached_aa;
    float             gpu_cull_cached_sx;
    float             gpu_cull_cached_sy;

    /* Opt-in dedicated-context GL state cache. */
    bool              gl_state_owned;
    GLuint            cached_prog;
    GLuint            cached_vao;
    GLenum            cached_active_tex;
    GLuint            cached_tex0;
    GLuint            cached_tex1;
    GLuint            cached_indirect_buf;
    GLuint            cached_ssbo_buf[7];
    GLintptr          cached_ssbo_off[7];
    GLsizeiptr        cached_ssbo_len[7]; /* 0 = glBindBufferBase (full buffer), >0 = range */
};

/* =========================================================================
 * Freestanding Word-Wide Memory & Bit Utilities (no libc/CRT headers)
 * ========================================================================= */

#if defined(__GNUC__) || defined(__clang__)
typedef uint64_t __attribute__((__may_alias__, __aligned__(1))) okit_u64_ua;
static inline uint64_t okit_load_u64(const uint8_t *p) {
    return *(const okit_u64_ua *)p;
}
static inline void okit_store_u64(uint8_t *p, uint64_t v) {
    *(okit_u64_ua *)p = v;
}
#else
static inline uint64_t okit_load_u64(const uint8_t *p) {
    return ((uint64_t)p[0])
        | ((uint64_t)p[1] << 8u)
        | ((uint64_t)p[2] << 16u)
        | ((uint64_t)p[3] << 24u)
        | ((uint64_t)p[4] << 32u)
        | ((uint64_t)p[5] << 40u)
        | ((uint64_t)p[6] << 48u)
        | ((uint64_t)p[7] << 56u);
}

static inline void okit_store_u64(uint8_t *p, uint64_t v) {
    p[0] = (uint8_t)(v);
    p[1] = (uint8_t)(v >> 8u);
    p[2] = (uint8_t)(v >> 16u);
    p[3] = (uint8_t)(v >> 24u);
    p[4] = (uint8_t)(v >> 32u);
    p[5] = (uint8_t)(v >> 40u);
    p[6] = (uint8_t)(v >> 48u);
    p[7] = (uint8_t)(v >> 56u);
}
#endif

static void okit_zero_bytes(void *dst, size_t len) {
    uint8_t *p = (uint8_t *)dst;
    size_t i = 0;
    while (i + 32u <= len) {
        okit_store_u64(p + i + 0u, 0u);
        okit_store_u64(p + i + 8u, 0u);
        okit_store_u64(p + i + 16u, 0u);
        okit_store_u64(p + i + 24u, 0u);
        i += 32u;
    }
    while (i + 8u <= len) {
        okit_store_u64(p + i, 0u);
        i += 8u;
    }
    while (i < len) {
        p[i++] = 0u;
    }
}

static void okit_copy_bytes(void * restrict dst, const void * restrict src, size_t len) {
    uint8_t * restrict d = (uint8_t *)dst;
    const uint8_t * restrict s = (const uint8_t *)src;
    size_t i = 0;
    while (i + 32u <= len) {
        okit_store_u64(d + i + 0u,  okit_load_u64(s + i + 0u));
        okit_store_u64(d + i + 8u,  okit_load_u64(s + i + 8u));
        okit_store_u64(d + i + 16u, okit_load_u64(s + i + 16u));
        okit_store_u64(d + i + 24u, okit_load_u64(s + i + 24u));
        i += 32u;
    }
    while (i + 8u <= len) {
        okit_store_u64(d + i, okit_load_u64(s + i));
        i += 8u;
    }
    while (i < len) {
        d[i] = s[i];
        ++i;
    }
}

static inline uint32_t okit_f32_bits(float v) {
    union {
        float    f;
        uint32_t u;
    } cvt;
    cvt.f = v;
    return cvt.u;
}

static bool okit_load_proc(void *dst_fn_ptr, okit_gl_get_proc_fn get_proc, void *ud, const char *name) {
    void *raw = get_proc(ud, name);
    if (raw == NULL) {
        return false;
    }
    okit_copy_bytes(dst_fn_ptr, &raw, sizeof(void *));
    return true;
}

static bool okit_keys_equal(const okit_retained_key *a, const okit_retained_key *b) {
    return a->scene_id == b->scene_id
        && a->scene_revision == b->scene_revision
        && a->image_epoch == b->image_epoch
        && a->atlas_epoch == b->atlas_epoch
        && a->sprite_epoch == b->sprite_epoch
        && a->scale_bits == b->scale_bits;
}

/* IEEE-754 float16 -> float32 bits matching GLSL unpackHalf2x16 / F16C, used by the legacy
 * GL 3.3 / GLES 3.0 texture fallback when expanding canonical hot/cold records. */
static inline uint32_t okit_f16_to_f32_bits_sw(uint16_t h) {
    uint32_t sign = ((uint32_t)(h & 0x8000u)) << 16u;
    uint32_t exp  = (h >> 10u) & 0x1Fu;
    uint32_t mant = h & 0x3FFu;
    if (exp == 0u) {
        if (mant == 0u) {
            return sign;
        }
        uint32_t e = 127u - 14u;
        while ((mant & 0x400u) == 0u) {
            mant <<= 1u;
            e -= 1u;
        }
        mant &= 0x3FFu;
        return sign | (e << 23u) | (mant << 13u);
    }
    if (exp == 31u) {
        return sign | 0x7F800000u | (mant << 13u);
    }
    return sign | ((exp + (127u - 15u)) << 23u) | (mant << 13u);
}

#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
typedef struct okit_cpu_caps {
    uint32_t initialized;
    bool     has_avx2;
    bool     has_avx512;
} okit_cpu_caps;

static okit_cpu_caps g_okit_cpu_caps = { 0u, false, false };

static void okit_init_cpu_caps(void) {
    bool avx2 = false;
    bool avx512 = false;
    uint32_t eax = 0u, ebx = 0u, ecx = 0u, edx = 0u;
    __asm__ __volatile__ (
        "cpuid"
        : "=a"(eax), "=b"(ebx), "=c"(ecx), "=d"(edx)
        : "a"(1u), "c"(0u)
    );
    const uint32_t need_ecx = (1u << 27u) | (1u << 28u); /* OSXSAVE | AVX */
    if ((ecx & need_ecx) == need_ecx) {
        uint32_t xcr0_lo = 0u, xcr0_hi = 0u;
        __asm__ __volatile__ (
            "xgetbv"
            : "=a"(xcr0_lo), "=d"(xcr0_hi)
            : "c"(0u)
        );
        if ((xcr0_lo & 6u) == 6u) {
            __asm__ __volatile__ (
                "cpuid"
                : "=a"(eax), "=b"(ebx), "=c"(ecx), "=d"(edx)
                : "a"(7u), "c"(0u)
            );
            avx2 = (ebx & (1u << 5u)) != 0u;
            /* AVX512F (16) | AVX512DQ (17) | AVX512BW (30) | AVX512VL (31) + XCR0 OPMASK/ZMM */
            const uint32_t need_512 = (1u << 16u) | (1u << 17u) | (1u << 30u) | (1u << 31u);
            if (((xcr0_lo & 0xE6u) == 0xE6u) && ((ebx & need_512) == need_512)) {
                avx512 = true;
            }
        }
    }
    g_okit_cpu_caps.has_avx2 = avx2;
    g_okit_cpu_caps.has_avx512 = avx512;
    __atomic_store_n(&g_okit_cpu_caps.initialized, 1u, __ATOMIC_RELEASE);
}

static inline const okit_cpu_caps *okit_get_cpu_caps(void) {
    if (__builtin_expect(__atomic_load_n(&g_okit_cpu_caps.initialized, __ATOMIC_ACQUIRE) == 0u, 0)) {
        okit_init_cpu_caps();
    }
    return &g_okit_cpu_caps;
}

static inline uint32_t okit_ctz32(uint32_t x) {
    return (uint32_t)__builtin_ctz(x);
}

static inline uint32_t okit_clz32(uint32_t x) {
    return (uint32_t)__builtin_clz(x);
}

static inline uint32_t okit_popcnt32(uint32_t x) {
    return (uint32_t)__builtin_popcount(x);
}

__attribute__((__target__("avx512f")))
static void okit_copy_bytes_avx512(uint8_t * restrict d, const uint8_t * restrict s, size_t len) {
    size_t i = 0u;
    while (i + 256u <= len) {
        __asm__ __volatile__ (
            "vmovdqu64 0(%[s]), %%zmm0\n\t"
            "vmovdqu64 64(%[s]), %%zmm1\n\t"
            "vmovdqu64 128(%[s]), %%zmm2\n\t"
            "vmovdqu64 192(%[s]), %%zmm3\n\t"
            "vmovdqu64 %%zmm0, 0(%[d])\n\t"
            "vmovdqu64 %%zmm1, 64(%[d])\n\t"
            "vmovdqu64 %%zmm2, 128(%[d])\n\t"
            "vmovdqu64 %%zmm3, 192(%[d])\n\t"
            :
            : [s] "r" (s + i), [d] "r" (d + i)
            : "zmm0", "zmm1", "zmm2", "zmm3", "memory"
        );
        i += 256u;
    }
    while (i + 64u <= len) {
        __asm__ __volatile__ (
            "vmovdqu64 0(%[s]), %%zmm0\n\t"
            "vmovdqu64 %%zmm0, 0(%[d])\n\t"
            :
            : [s] "r" (s + i), [d] "r" (d + i)
            : "zmm0", "memory"
        );
        i += 64u;
    }
    while (i + 8u <= len) {
        okit_store_u64(d + i, okit_load_u64(s + i));
        i += 8u;
    }
    while (i < len) {
        d[i] = s[i];
        ++i;
    }
}

__attribute__((__target__("avx2")))
static void okit_copy_bytes_avx2(uint8_t * restrict d, const uint8_t * restrict s, size_t len) {
    size_t i = 0u;
    while (i + 128u <= len) {
        __asm__ __volatile__ (
            "vmovdqu 0(%[s]), %%ymm0\n\t"
            "vmovdqu 32(%[s]), %%ymm1\n\t"
            "vmovdqu 64(%[s]), %%ymm2\n\t"
            "vmovdqu 96(%[s]), %%ymm3\n\t"
            "vmovdqu %%ymm0, 0(%[d])\n\t"
            "vmovdqu %%ymm1, 32(%[d])\n\t"
            "vmovdqu %%ymm2, 64(%[d])\n\t"
            "vmovdqu %%ymm3, 96(%[d])\n\t"
            :
            : [s] "r" (s + i), [d] "r" (d + i)
            : "ymm0", "ymm1", "ymm2", "ymm3", "memory"
        );
        i += 128u;
    }
    while (i + 32u <= len) {
        __asm__ __volatile__ (
            "vmovdqu 0(%[s]), %%ymm0\n\t"
            "vmovdqu %%ymm0, 0(%[d])\n\t"
            :
            : [s] "r" (s + i), [d] "r" (d + i)
            : "ymm0", "memory"
        );
        i += 32u;
    }
    while (i + 8u <= len) {
        okit_store_u64(d + i, okit_load_u64(s + i));
        i += 8u;
    }
    while (i < len) {
        d[i] = s[i];
        ++i;
    }
}
#endif

static void okit_copy_bytes_fast(void * restrict dst, const void * restrict src, size_t len) {
#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
    if (len >= 256u) {
        const okit_cpu_caps *caps = okit_get_cpu_caps();
        if (caps->has_avx512) {
            okit_copy_bytes_avx512((uint8_t *)dst, (const uint8_t *)src, len);
            return;
        }
        if (caps->has_avx2) {
            okit_copy_bytes_avx2((uint8_t *)dst, (const uint8_t *)src, len);
            return;
        }
    }
#endif
    okit_copy_bytes(dst, src, len);
}

static inline size_t okit_align_up(size_t value, size_t align) {
    return ((value + align - 1u) / align) * align;
}

/* =========================================================================
 * GLSL Shader Sources (every string literal strictly < 4000 bytes for -Woverlength-strings)
 * ========================================================================= */

static const char *const OKIT_GLSL_HEADER_CORE =
    "#version 330 core\n";

static const char *const OKIT_GLSL_HEADER_430 =
    "#version 430 core\n";

static const char *const OKIT_GLSL_HEADER_GLES =
    "#version 300 es\n"
    "precision highp float;\n"
    "precision highp int;\n"
    "precision highp sampler2D;\n";

static const char *const OKIT_GLSL_SSBO_DECLS =
    "struct OkitHotPrim {\n"
    "    vec4 bounds;\n"
    "    vec4 color0;\n"
    "    uint flags_and_ext;\n"
    "    float aux;\n"
    "    uint aux2;\n"
    "    uint aux3;\n"
    "};\n"
    "struct OkitColdExt {\n"
    "    vec4 c[5];\n"
    "};\n"
    "layout(std430, binding = 0) readonly buffer OkitHotBuf { OkitHotPrim hot_prims[]; };\n"
    "layout(std430, binding = 1) readonly buffer OkitColdBuf { OkitColdExt cold_exts[]; };\n";

/* Branchless quad corner lookup + PoT 1024-texel (128 prims/row x 8 texels) pull helper. */
static const char *const OKIT_GLSL_UNIT_CORNER =
    "vec2 okit_unit_corner(int id) {\n"
    "    return vec2(float((0x16 >> id) & 1), float((0x34 >> id) & 1));\n"
    "}\n";

static const char *const OKIT_GLSL_PULL_HELPER =
    "vec4 okit_pull(sampler2D tex, int pid, int slot) {\n"
    "    return texelFetch(tex, ivec2(((pid & 127) << 3) | slot, pid >> 7), 0);\n"
    "}\n";

static const char *const OKIT_GLSL_SDF_HELPERS =
    "const float OKIT_PI = 3.14159265;\n"
    "float okit_pick_corner(vec2 p, vec4 values) {\n"
    "    return (p.x > 0.0)\n"
    "        ? ((p.y > 0.0) ? values.z : values.y)\n"
    "        : ((p.y > 0.0) ? values.w : values.x);\n"
    "}\n"
    "float okit_sd_rounded_box(vec2 p, vec2 half_size, vec4 radii) {\n"
    "    float r = clamp(okit_pick_corner(p, radii), 0.0, min(half_size.x, half_size.y));\n"
    "    vec2 q = abs(p) - half_size + vec2(r);\n"
    "    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;\n"
    "}\n"
    "float okit_quarter_ellipse_sdf(vec2 point, vec2 radii) {\n"
    "    vec2 safe_r = max(radii, vec2(1e-4));\n"
    "    float unit_circle_sdf = length(point / safe_r) - 1.0;\n"
    "    return unit_circle_sdf * (safe_r.x + safe_r.y) * -0.5;\n"
    "}\n"
    "float okit_coverage(float sdf, float aa) {\n"
    "    return clamp(0.5 - sdf / (2.0 * aa), 0.0, 1.0);\n"
    "}\n"
    "vec4 okit_over(vec4 below, vec4 above) {\n"
    "    float alpha = above.a + below.a * (1.0 - above.a);\n"
    "    vec3 premul = above.rgb * above.a + below.rgb * below.a * (1.0 - above.a);\n"
    "    return vec4(premul / ((alpha > 1e-6) ? alpha : 1.0), alpha);\n"
    "}\n";

static const char *const OKIT_GLSL_BG_PART1 =
    "vec3 okit_srgb_to_linear(vec3 srgb) {\n"
    "    vec3 higher = pow(max((srgb + vec3(0.055)) / vec3(1.055), vec3(0.0)), vec3(2.4));\n"
    "    vec3 lower = srgb / vec3(12.92);\n"
    "    return mix(higher, lower, vec3(lessThan(srgb, vec3(0.04045))));\n"
    "}\n"
    "vec3 okit_linear_to_srgb(vec3 lin) {\n"
    "    vec3 clamped = max(lin, vec3(0.0));\n"
    "    vec3 higher = vec3(1.055) * pow(clamped, vec3(1.0 / 2.4)) - vec3(0.055);\n"
    "    vec3 lower = clamped * vec3(12.92);\n"
    "    return mix(higher, lower, vec3(lessThan(clamped, vec3(0.0031308))));\n"
    "}\n"
    "vec4 okit_linear_srgb_to_oklab(vec4 color) {\n"
    "    float l = 0.4122214708 * color.r + 0.5363325363 * color.g + 0.0514459929 * color.b;\n"
    "    float m = 0.2119034982 * color.r + 0.6806995451 * color.g + 0.1073969566 * color.b;\n"
    "    float s = 0.0883024619 * color.r + 0.2817188376 * color.g + 0.6299787005 * color.b;\n"
    "    float l_ = pow(max(l, 0.0), 1.0 / 3.0);\n"
    "    float m_ = pow(max(m, 0.0), 1.0 / 3.0);\n"
    "    float s_ = pow(max(s, 0.0), 1.0 / 3.0);\n"
    "    return vec4(\n"
    "        0.2104542553 * l_ + 0.7936177850 * m_ - 0.0040720468 * s_,\n"
    "        1.9779984951 * l_ - 2.4285922050 * m_ + 0.4505937099 * s_,\n"
    "        0.0259040371 * l_ + 0.7827717662 * m_ - 0.8086757660 * s_,\n"
    "        color.a\n"
    "    );\n"
    "}\n"
    "vec4 okit_oklab_to_linear_srgb(vec4 color) {\n"
    "    float l_ = color.r + 0.3963377774 * color.g + 0.2158037573 * color.b;\n"
    "    float m_ = color.r - 0.1055613458 * color.g - 0.0638541728 * color.b;\n"
    "    float s_ = color.r - 0.0894841775 * color.g - 1.2914855480 * color.b;\n"
    "    float l = l_ * l_ * l_;\n"
    "    float m = m_ * m_ * m_;\n"
    "    float s = s_ * s_ * s_;\n"
    "    return vec4(\n"
    "        4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,\n"
    "        -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,\n"
    "        -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,\n"
    "        color.a\n"
    "    );\n"
    "}\n"
    "float okit_dither_offset(vec2 pos) {\n"
    "    uvec2 cell = uvec2(floor(max(pos, vec2(0.0)))) & uvec2(3u);\n"
    "    uint z = cell.x ^ cell.y;\n"
    "    uint threshold = ((z & 1u) << 3u)\n"
    "        | ((cell.y & 1u) << 2u)\n"
    "        | (z & 2u)\n"
    "        | ((cell.y & 2u) >> 1u);\n"
    "    return (float(threshold) + 0.5) * (1.0 / 8.0) - 1.0;\n"
    "}\n";

static const char *const OKIT_GLSL_BG_PART2 =
    "vec4 okit_eval_background(\n"
    "    uint bg_tag, bool is_oklab, vec4 bg0, vec4 bg1,\n"
    "    vec4 bounds, vec3 params, vec2 pos\n"
    ") {\n"
    "    if (bg_tag == 0u) return bg0;\n"
    "    if (bg_tag == 1u) {\n"
    "        float angle_mod = mod(params.x, 360.0);\n"
    "        float radians = (angle_mod - 90.0) * 3.14159265 / 180.0;\n"
    "        vec2 direction = vec2(cos(radians), sin(radians));\n"
    "        if (bounds.z > bounds.w && bounds.z > 0.0) {\n"
    "            direction.y *= bounds.w / bounds.z;\n"
    "        } else if (bounds.w > 0.0) {\n"
    "            direction.x *= bounds.z / bounds.w;\n"
    "        }\n"
    "        float extent = (abs(direction.x) > abs(direction.y)) ? bounds.z : bounds.w;\n"
    "        float dir_len = length(direction);\n"
    "        float span = params.z - params.y;\n"
    "        float offset = 0.5 - params.y;\n"
    "        vec3 grad = vec3(0.0);\n"
    "        if (dir_len > 1e-6 && extent > 1e-6) {\n"
    "            if (abs(span) <= 1e-6) {\n"
    "                grad = vec3(direction / (dir_len * extent) * 1e6, offset * 1e6);\n"
    "            } else {\n"
    "                grad = vec3(direction / (dir_len * extent * span), offset / span);\n"
    "            }\n"
    "        }\n"
    "        vec2 center = bounds.xy + bounds.zw * 0.5;\n"
    "        float t = clamp(dot(pos - center, grad.xy) + grad.z, 0.0, 1.0);\n"
    "        vec4 c0 = bg0;\n"
    "        vec4 c1 = bg1;\n"
    "        if (is_oklab) {\n"
    "            c0.rgb = okit_linear_srgb_to_oklab(vec4(okit_srgb_to_linear(bg0.rgb), 1.0)).rgb;\n"
    "            c1.rgb = okit_linear_srgb_to_oklab(vec4(okit_srgb_to_linear(bg1.rgb), 1.0)).rgb;\n"
    "        }\n"
    "        vec4 mixed = mix(vec4(c0.rgb * c0.a, c0.a), vec4(c1.rgb * c1.a, c1.a), t);\n"
    "        vec3 unpremul = (mixed.a > 1e-6) ? mixed.rgb / mixed.a : vec3(0.0);\n"
    "        vec4 col;\n"
    "        if (is_oklab) {\n"
    "            vec4 lin = okit_oklab_to_linear_srgb(vec4(unpremul, mixed.a));\n"
    "            col = vec4(okit_linear_to_srgb(lin.rgb), mixed.a);\n"
    "        } else {\n"
    "            col = vec4(unpremul, mixed.a);\n"
    "        }\n"
    "        float dither = okit_dither_offset(pos);\n"
    "        return vec4(\n"
    "            clamp(col.rgb + dither / 255.0, 0.0, 1.0),\n"
    "            clamp(col.a + dither * 1.5 / 255.0, 0.0, 1.0)\n"
    "        );\n"
    "    }\n"
    "    if (bg_tag == 2u) {\n"
    "        float pat_w = max(params.y, 1.0);\n"
    "        float pat_interval = max(params.z, 1.0);\n"
    "        float pat_height = pat_w + pat_interval;\n"
    "        float stripe_angle = 3.14159265 / 4.0;\n"
    "        vec2 stripe_dir = vec2(cos(stripe_angle), sin(stripe_angle));\n"
    "        float period = pat_height * sin(stripe_angle);\n"
    "        float threshold = period * (pat_w / pat_height) * 0.5;\n"
    "        float pat = mod(dot(pos - bounds.xy, stripe_dir), period);\n"
    "        float dist = min(pat, period - pat) - threshold;\n"
    "        vec4 col = bg0;\n"
    "        col.a *= clamp(0.5 - dist, 0.0, 1.0);\n"
    "        return col;\n"
    "    }\n"
    "    float cell_size = max(params.x, 1.0);\n"
    "    vec2 rel = pos - bounds.xy;\n"
    "    float ix = floor(rel.x / cell_size);\n"
    "    float iy = floor(rel.y / cell_size);\n"
    "    vec4 col = bg0;\n"
    "    col.a *= clamp(mod(ix + iy, 2.0), 0.0, 1.0);\n"
    "    return col;\n"
    "}\n";

/* --- Compact 8-Texel Minimal-Varying Pull Uber-Shader (3 VS fetches for non-sprites) --- */
static const char *const OKIT_UBER_VERT =
    "uniform sampler2D u_prim_data;\n"
    "uniform vec2 u_viewport;\n"
    "uniform float u_aa_half_pixel;\n"
    "uniform int u_base_prim;\n"
    "flat out int v_prim_id;\n"
    "flat out uint v_flags;\n"
    "flat out float v_aux;\n"
    "flat out vec4 v_bounds;\n"
    "flat out vec4 v_color0;\n"
    "out vec4 v_pos_uv;\n"
    "void main() {\n"
    "    int pid = u_base_prim + gl_InstanceID;\n"
    "    vec4 t0 = okit_pull(u_prim_data, pid, 0);\n"
    "    vec4 bounds = okit_pull(u_prim_data, pid, 1);\n"
    "    vec4 color0 = okit_pull(u_prim_data, pid, 2);\n"
    "    uint flags = uint(t0.x + 0.5);\n"
    "    uint kind = flags & 7u;\n"
    "    vec2 corner = okit_unit_corner(gl_VertexID);\n"
    "    vec2 pos;\n"
    "    vec2 uv = vec2(0.0);\n"
    "    if (kind == 3u) {\n"
    "        vec4 uv_rect = okit_pull(u_prim_data, pid, 5);\n"
    "        vec4 xm = okit_pull(u_prim_data, pid, 6);\n"
    "        vec2 raw_pos = bounds.xy + corner * bounds.zw;\n"
    "        pos = vec2(\n"
    "            xm.x * raw_pos.x + xm.y * raw_pos.y + t0.y,\n"
    "            xm.z * raw_pos.x + xm.w * raw_pos.y + t0.z\n"
    "        );\n"
    "        uv = mix(uv_rect.xy, uv_rect.zw, corner);\n"
    "    } else {\n"
    "        vec2 pad = vec2(2.0 * u_aa_half_pixel);\n"
    "        pos = bounds.xy - pad + corner * (bounds.zw + 2.0 * pad);\n"
    "    }\n"
    "    vec2 ndc = (pos / u_viewport) * 2.0 - 1.0;\n"
    "    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);\n"
    "    v_prim_id = pid;\n"
    "    v_flags = flags;\n"
    "    v_aux = t0.y;\n"
    "    v_bounds = bounds;\n"
    "    v_color0 = color0;\n"
    "    v_pos_uv = vec4(pos, uv);\n"
    "}\n";

static const char *const OKIT_UBER_FRAG_IO_TEX =
    "uniform sampler2D u_prim_data;\n"
    "uniform sampler2D u_tex;\n"
    "uniform float u_aa_half_pixel;\n"
    "flat in int v_prim_id;\n"
    "flat in uint v_flags;\n"
    "flat in float v_aux;\n"
    "flat in vec4 v_bounds;\n"
    "flat in vec4 v_color0;\n"
    "in vec4 v_pos_uv;\n"
    "out vec4 frag_color;\n";

static const char *const OKIT_UBER_FRAG_IO_SSBO =
    "uniform sampler2D u_tex;\n"
    "uniform float u_aa_half_pixel;\n"
    "flat in uint v_flags_ext;\n"
    "flat in vec3 v_params;\n"
    "flat in vec4 v_bounds;\n"
    "flat in vec4 v_color0;\n"
    "in vec4 v_pos_uv;\n"
    "out vec4 frag_color;\n";

static const char *const OKIT_UBER_FRAG_MATH =
    "float okit_fmod(float a, float b) { return a - b * trunc(a / b); }\n"
    "float okit_corner_dash_velocity(float dv1, float dv2) {\n"
    "    if (dv1 <= 0.0) return dv2;\n"
    "    if (dv2 <= 0.0) return dv1;\n"
    "    return min(dv1, dv2);\n"
    "}\n"
    "float okit_dash_alpha(float t, float period, float len, float dash_velocity, float aa) {\n"
    "    float half_period = period * 0.5;\n"
    "    float half_len = len * 0.5;\n"
    "    float centered = okit_fmod(t + half_period - half_len, period) - half_period;\n"
    "    float sd = abs(centered) - half_len;\n"
    "    return okit_coverage(sd / max(dash_velocity, 1e-6), aa);\n"
    "}\n"
    "float okit_erf7(float input_val) {\n"
    "    float x = clamp(input_val, -10.0, 10.0) * (2.0 / sqrt(OKIT_PI));\n"
    "    float xx = x * x;\n"
    "    float y = x + (0.24295 + (0.03395 + 0.0104 * xx) * xx) * (x * xx);\n"
    "    return y / sqrt(1.0 + y * y);\n"
    "}\n"
    "float okit_gaussian(float x, float sigma) {\n"
    "    return exp(-(x * x) / (2.0 * sigma * sigma)) / (sqrt(2.0 * OKIT_PI) * sigma);\n"
    "}\n"
    "float okit_blur_along_x(float x, float y, float sigma, float corner, vec2 half_size) {\n"
    "    float delta = min(half_size.y - corner - abs(y), 0.0);\n"
    "    float curved = half_size.x - corner + sqrt(max(0.0, corner * corner - delta * delta));\n"
    "    float k = sqrt(0.5) / sigma;\n"
    "    return 0.5 * (okit_erf7((x + curved) * k) - okit_erf7((x - curved) * k));\n"
    "}\n"
    "float okit_blurred_rounded_rect(vec2 center_to_point, vec2 half_size, vec4 radii, float sigma) {\n"
    "    float corner = min(okit_pick_corner(center_to_point, radii), min(half_size.x, half_size.y));\n"
    "    float low = center_to_point.y - half_size.y;\n"
    "    float high = center_to_point.y + half_size.y;\n"
    "    float start = clamp(-3.0 * sigma, low, high);\n"
    "    float end = clamp(3.0 * sigma, low, high);\n"
    "    float step_v = (end - start) * 0.25;\n"
    "    float y = start + step_v * 0.5;\n"
    "    float alpha = 0.0;\n"
    "    for (int i = 0; i < 4; i++) {\n"
    "        alpha += okit_blur_along_x(center_to_point.x, center_to_point.y - y, sigma, corner, half_size)\n"
    "            * okit_gaussian(y, sigma) * step_v;\n"
    "        y += step_v;\n"
    "    }\n"
    "    return alpha;\n"
    "}\n"
    "vec4 okit_sample_premultiplied(vec2 uv) {\n"
    "    ivec2 size = textureSize(u_tex, 0);\n"
    "    vec2 st = uv * vec2(size) - 0.5;\n"
    "    vec2 base = floor(st);\n"
    "    vec2 f = st - base;\n"
    "    ivec2 lo = clamp(ivec2(base), ivec2(0), size - 1);\n"
    "    ivec2 hi = clamp(ivec2(base) + 1, ivec2(0), size - 1);\n"
    "    vec4 t00 = texelFetch(u_tex, lo, 0);\n"
    "    vec4 t10 = texelFetch(u_tex, ivec2(hi.x, lo.y), 0);\n"
    "    vec4 t01 = texelFetch(u_tex, ivec2(lo.x, hi.y), 0);\n"
    "    vec4 t11 = texelFetch(u_tex, hi, 0);\n"
    "    t00.rgb *= t00.a;\n"
    "    t10.rgb *= t10.a;\n"
    "    t01.rgb *= t01.a;\n"
    "    t11.rgb *= t11.a;\n"
    "    return mix(mix(t00, t10, f.x), mix(t01, t11, f.x), f.y);\n"
    "}\n"
    "float okit_apply_contrast_and_gamma(float sample_a, vec3 color) {\n"
    "    float brightness = dot(color, vec3(0.30, 0.59, 0.11));\n"
    "    float enhanced_contrast = 0.5 * clamp(4.0 * (0.75 - brightness), 0.0, 1.0);\n"
    "    float contrasted = sample_a * (enhanced_contrast + 1.0) / (sample_a * enhanced_contrast + 1.0);\n"
    "    float adj = 0.148 * brightness - 0.295;\n"
    "    float corr = adj * contrasted + 0.148 * brightness;\n"
    "    return clamp(contrasted + contrasted * (1.0 - contrasted) * corr, 0.0, 1.0);\n"
    "}\n";

static const char *const OKIT_UBER_FRAG_QUAD1 =
    "vec4 okit_eval_quad(int pid, uint flags, vec2 v_pos) {\n"
    "    vec2 size = v_bounds.zw;\n"
    "    vec2 half_size = size * 0.5;\n"
    "    vec2 point = v_pos - v_bounds.xy;\n"
    "    vec2 center_to_point = point - half_size;\n"
    "    float aa = u_aa_half_pixel;\n"
    "    float corner_radius = 0.0;\n"
    "    if ((flags & 1024u) != 0u) {\n"
    "        corner_radius = min(v_aux, min(half_size.x, half_size.y));\n"
    "    } else if ((flags & 256u) != 0u) {\n"
    "        corner_radius = clamp(okit_pick_corner(center_to_point, okit_pull(u_prim_data, pid, 3)), 0.0, min(half_size.x, half_size.y));\n"
    "    }\n"
    "    vec2 corner_to_point = abs(center_to_point) - half_size;\n"
    "    vec2 corner_center_to_point = corner_to_point + corner_radius;\n"
    "    float outer_sdf = (corner_radius <= 0.0)\n"
    "        ? max(corner_center_to_point.x, corner_center_to_point.y)\n"
    "        : (length(max(vec2(0.0), corner_center_to_point)) + min(0.0, max(corner_center_to_point.x, corner_center_to_point.y)) - corner_radius);\n"
    "    float outer_alpha = okit_coverage(outer_sdf, aa);\n"
    "    if (outer_alpha <= 0.001) discard;\n"
    "    uint bg_tag = (flags >> 3u) & 3u;\n"
    "    vec4 bg = v_color0;\n"
    "    if (bg_tag != 0u) {\n"
    "        vec4 s0 = okit_pull(u_prim_data, pid, 0);\n"
    "        vec4 bg1 = (bg_tag == 1u) ? okit_pull(u_prim_data, pid, 6) : vec4(0.0);\n"
    "        bg = okit_eval_background(bg_tag, (flags & 32u) != 0u, v_color0, bg1, v_bounds, s0.yzw, v_pos);\n"
    "    }\n"
    "    vec4 color = bg;\n"
    "    if ((flags & 128u) != 0u) {\n"
    "        vec4 borders = okit_pull(u_prim_data, pid, 5);\n"
    "        if (max(max(borders.x, borders.y), max(borders.z, borders.w)) > 0.0) {\n"
    "            vec4 border_color = okit_pull(u_prim_data, pid, 7);\n"
    "            vec4 radii = ((flags & 1024u) != 0u)\n"
    "                ? vec4(v_aux)\n"
    "                : (((flags & 256u) != 0u) ? okit_pull(u_prim_data, pid, 3) : vec4(0.0));\n"
    "            vec2 border = vec2(\n"
    "                (center_to_point.x < 0.0) ? borders.w : borders.y,\n"
    "                (center_to_point.y < 0.0) ? borders.x : borders.z\n"
    "            );\n"
    "            vec2 reduced_border = vec2(\n"
    "                (border.x <= 0.0) ? -aa : border.x,\n"
    "                (border.y <= 0.0) ? -aa : border.y\n"
    "            );\n"
    "            bool is_near_rounded_corner = corner_center_to_point.x >= 0.0 && corner_center_to_point.y >= 0.0;\n"
    "            vec2 straight_inner = corner_to_point + reduced_border;\n"
    "            float inner_sdf;\n"
    "            if (corner_center_to_point.x <= 0.0 || corner_center_to_point.y <= 0.0) {\n"
    "                inner_sdf = -max(straight_inner.x, straight_inner.y);\n"
    "            } else if (straight_inner.x > 0.0 || straight_inner.y > 0.0) {\n"
    "                inner_sdf = -1.0;\n"
    "            } else if (abs(reduced_border.x - reduced_border.y) <= 1e-4) {\n"
    "                inner_sdf = -(outer_sdf + reduced_border.x);\n"
    "            } else {\n"
    "                vec2 ellipse_radii = max(vec2(0.0), vec2(corner_radius) - reduced_border);\n"
    "                inner_sdf = okit_quarter_ellipse_sdf(corner_center_to_point, ellipse_radii);\n"
    "            }\n"
    "            if (max(inner_sdf, outer_sdf) < aa) {\n"
    "                vec4 bcol = border_color;\n"
    "                if ((flags & 64u) != 0u) {\n"
    "                    float dv_num = 1.0 / 3.0;\n"
    "                    bool unrounded = max(max(radii.x, radii.y), max(radii.z, radii.w)) <= 0.0;\n"
    "                    float t = 0.0; float max_t = 0.0; float dash_velocity = 0.0;\n";

static const char *const OKIT_UBER_FRAG_QUAD2 =
    "                    if (unrounded) {\n"
    "                        bool is_horiz = corner_center_to_point.x < corner_center_to_point.y;\n"
    "                        vec2 db = vec2(max(borders.z, borders.x), max(borders.y, borders.w));\n"
    "                        float bw = max(is_horiz ? db.x : db.y, 1e-4);\n"
    "                        dash_velocity = dv_num / bw;\n"
    "                        t = (is_horiz ? point.x : point.y) * dash_velocity;\n"
    "                        max_t = (is_horiz ? size.x : size.y) * dash_velocity;\n"
    "                    } else {\n"
    "                        float r_tl = radii.x; float r_tr = radii.y; float r_br = radii.z; float r_bl = radii.w;\n"
    "                        float w_t = borders.x; float w_r = borders.y; float w_b = borders.z; float w_l = borders.w;\n"
    "                        float dv_t = (w_t > 0.0) ? (dv_num / w_t) : 0.0;\n"
    "                        float dv_r = (w_r > 0.0) ? (dv_num / w_r) : 0.0;\n"
    "                        float dv_b = (w_b > 0.0) ? (dv_num / w_b) : 0.0;\n"
    "                        float dv_l = (w_l > 0.0) ? (dv_num / w_l) : 0.0;\n"
    "                        float s_t = max(size.x - r_tl - r_tr, 0.0) * dv_t;\n"
    "                        float s_r = max(size.y - r_tr - r_br, 0.0) * dv_r;\n"
    "                        float s_b = max(size.x - r_br - r_bl, 0.0) * dv_b;\n"
    "                        float s_l = max(size.y - r_bl - r_tl, 0.0) * dv_l;\n"
    "                        float cdv_tr = okit_corner_dash_velocity(dv_t, dv_r);\n"
    "                        float cdv_br = okit_corner_dash_velocity(dv_b, dv_r);\n"
    "                        float cdv_bl = okit_corner_dash_velocity(dv_b, dv_l);\n"
    "                        float cdv_tl = okit_corner_dash_velocity(dv_t, dv_l);\n"
    "                        float c_tr = r_tr * (OKIT_PI * 0.5) * cdv_tr;\n"
    "                        float c_br = r_br * (OKIT_PI * 0.5) * cdv_br;\n"
    "                        float c_bl = r_bl * (OKIT_PI * 0.5) * cdv_bl;\n"
    "                        float c_tl = r_tl * (OKIT_PI * 0.5) * cdv_tl;\n"
    "                        float upto_tr = s_t;\n"
    "                        float upto_r = upto_tr + c_tr;\n"
    "                        float upto_br = upto_r + s_r;\n"
    "                        float upto_b = upto_br + c_br;\n"
    "                        float upto_bl = upto_b + s_b;\n"
    "                        float upto_l = upto_bl + c_bl;\n"
    "                        float upto_tl = upto_l + s_l;\n"
    "                        max_t = upto_tl + c_tl;\n";

static const char *const OKIT_UBER_FRAG_QUAD3 =
    "                        if (is_near_rounded_corner) {\n"
    "                            float rad = atan(corner_center_to_point.y, corner_center_to_point.x);\n"
    "                            float ct = rad * corner_radius;\n"
    "                            if (center_to_point.x >= 0.0) {\n"
    "                                if (center_to_point.y < 0.0) { dash_velocity = cdv_tr; t = upto_r - ct * dash_velocity; }\n"
    "                                else { dash_velocity = cdv_br; t = upto_br + ct * dash_velocity; }\n"
    "                            } else {\n"
    "                                if (center_to_point.y >= 0.0) { dash_velocity = cdv_bl; t = upto_l - ct * dash_velocity; }\n"
    "                                else { dash_velocity = cdv_tl; t = upto_tl + ct * dash_velocity; }\n"
    "                            }\n"
    "                        } else {\n"
    "                            bool is_horiz = corner_center_to_point.x < corner_center_to_point.y;\n"
    "                            if (is_horiz) {\n"
    "                                if (center_to_point.y < 0.0) { dash_velocity = dv_t; t = (point.x - r_tl) * dash_velocity; }\n"
    "                                else { dash_velocity = dv_b; t = upto_bl - (point.x - r_bl) * dash_velocity; }\n"
    "                            } else {\n"
    "                                if (center_to_point.x < 0.0) { dash_velocity = dv_l; t = upto_tl - (point.y - r_tl) * dash_velocity; }\n"
    "                                else { dash_velocity = dv_r; t = upto_r + (point.y - r_tr) * dash_velocity; }\n"
    "                            }\n"
    "                        }\n"
    "                    }\n"
    "                    float dash_length = 2.0 / 3.0;\n"
    "                    if (unrounded) max_t -= dash_length;\n"
    "                    if (max_t >= 1.0) {\n"
    "                        float dash_count = floor(max_t);\n"
    "                        float dash_period = max_t / dash_count;\n"
    "                        bcol.a *= okit_dash_alpha(t, dash_period, dash_length, dash_velocity, aa);\n"
    "                    } else if (unrounded) {\n"
    "                        float dash_gap = max_t - dash_length;\n"
    "                        if (dash_gap > 0.0) {\n"
    "                            float dash_period = dash_length + dash_gap;\n"
    "                            bcol.a *= okit_dash_alpha(t, dash_period, dash_length, dash_velocity, aa);\n"
    "                        }\n"
    "                    }\n"
    "                }\n"
    "                bcol.a *= okit_coverage(inner_sdf, aa);\n"
    "                color = okit_over(bg, bcol);\n"
    "            }\n"
    "        }\n"
    "    }\n"
    "    float final_alpha = color.a * outer_alpha;\n"
    "    if (final_alpha <= 0.001) discard;\n"
    "    return vec4(color.rgb, final_alpha);\n"
    "}\n";

static const char *const OKIT_UBER_FRAG_MAIN_A =
    "void main() {\n"
    "    int pid = v_prim_id;\n"
    "    uint flags = v_flags;\n"
    "    vec2 v_pos = v_pos_uv.xy;\n"
    "    vec2 v_uv = v_pos_uv.zw;\n"
    "    if ((flags & 512u) != 0u) {\n"
    "        vec4 mask = okit_pull(u_prim_data, pid, 4);\n"
    "        if (v_pos.x < mask.x || v_pos.x > mask.x + mask.z ||\n"
    "            v_pos.y < mask.y || v_pos.y > mask.y + mask.w) {\n"
    "            discard;\n"
    "        }\n"
    "    }\n"
    "    uint kind = flags & 7u;\n"
    "    if (kind == 0u) {\n"
    "        frag_color = okit_eval_quad(pid, flags, v_pos);\n"
    "        return;\n"
    "    }\n"
    "    if (kind == 1u) {\n"
    "        vec4 sb = okit_pull(u_prim_data, pid, 5);\n"
    "        vec4 sr = okit_pull(u_prim_data, pid, 6);\n"
    "        float blur_radius = v_aux;\n"
    "        float alpha;\n"
    "        if (blur_radius <= 0.001) {\n"
    "            vec2 shape_half = sb.zw * 0.5;\n"
    "            vec2 shape_center = sb.xy + shape_half;\n"
    "            float d = okit_sd_rounded_box(v_pos - shape_center, shape_half, sr);\n"
    "            alpha = okit_coverage(d, u_aa_half_pixel);\n"
    "        } else {\n"
    "            vec2 shape_half = max(sb.zw, vec2(0.0)) * 0.5;\n"
    "            vec2 shape_center = sb.xy + shape_half;\n"
    "            alpha = okit_blurred_rounded_rect(\n"
    "                v_pos - shape_center, shape_half, max(sr, vec4(0.0)), blur_radius);\n"
    "        }\n"
    "        if ((flags & 8u) != 0u) {\n"
    "            vec4 radii = ((flags & 256u) != 0u) ? okit_pull(u_prim_data, pid, 3) : vec4(0.0);\n"
    "            alpha = 1.0 - alpha;\n"
    "            vec2 elem_half = v_bounds.zw * 0.5;\n"
    "            vec2 elem_center = v_bounds.xy + elem_half;\n"
    "            float elem_d = okit_sd_rounded_box(v_pos - elem_center, elem_half, radii);\n"
    "            alpha *= okit_coverage(elem_d, u_aa_half_pixel);\n"
    "        }\n"
    "        if (alpha <= 0.002) discard;\n"
    "        frag_color = vec4(v_color0.rgb, v_color0.a * alpha);\n"
    "        return;\n"
    "    }\n";

static const char *const OKIT_UBER_FRAG_MAIN_B =
    "    if (kind == 2u) {\n"
    "        float thickness = max(v_aux, 1.0);\n"
    "        float center_y = v_bounds.y + v_bounds.w * 0.5;\n"
    "        float half_t = thickness * 0.5;\n"
    "        float dist;\n"
    "        if ((flags & 8u) == 0u) {\n"
    "            dist = abs(v_pos.y - center_y) - half_t;\n"
    "        } else {\n"
    "            float amp = max(1.0, (v_bounds.w - thickness) * 0.45);\n"
    "            float wavelength = max(6.0, v_bounds.w * 1.6);\n"
    "            float freq = 6.2831853 / wavelength;\n"
    "            float x_local = v_pos.x - v_bounds.x;\n"
    "            float y_wave = center_y + amp * sin(x_local * freq);\n"
    "            float slope = amp * freq * cos(x_local * freq);\n"
    "            dist = abs(v_pos.y - y_wave) / sqrt(1.0 + slope * slope) - half_t;\n"
    "        }\n"
    "        float dist_x = max(v_bounds.x - v_pos.x, v_pos.x - (v_bounds.x + v_bounds.z));\n"
    "        float aa_width = 2.0 * u_aa_half_pixel;\n"
    "        float alpha = clamp(0.5 - dist / aa_width, 0.0, 1.0) * clamp(0.5 - dist_x / aa_width, 0.0, 1.0);\n"
    "        if (alpha <= 0.002) discard;\n"
    "        frag_color = vec4(v_color0.rgb, v_color0.a * alpha);\n"
    "        return;\n"
    "    }\n"
    "    float clip_alpha = 1.0;\n"
    "    if ((flags & 256u) != 0u) {\n"
    "        vec4 radii = okit_pull(u_prim_data, pid, 3);\n"
    "        vec2 half_size = v_bounds.zw * 0.5;\n"
    "        vec2 center = v_bounds.xy + half_size;\n"
    "        float d = okit_sd_rounded_box(v_pos - center, half_size, radii);\n"
    "        clip_alpha = okit_coverage(d, u_aa_half_pixel);\n"
    "        if (clip_alpha <= 0.001) discard;\n"
    "    }\n"
    "    uint mode = (flags >> 3u) & 3u;\n"
    "    if (mode == 0u) {\n"
    "        float alpha_sample = texture(u_tex, v_uv).a;\n"
    "        if ((flags & 64u) != 0u) alpha_sample = okit_apply_contrast_and_gamma(alpha_sample, v_color0.rgb);\n"
    "        float out_a = v_color0.a * alpha_sample * clip_alpha;\n"
    "        if (out_a <= 0.001) discard;\n"
    "        frag_color = vec4(v_color0.rgb, out_a);\n"
    "    } else if (mode == 1u) {\n"
    "        vec4 premul = okit_sample_premultiplied(v_uv);\n"
    "        vec3 rgb = (premul.a > 1e-6) ? premul.rgb / premul.a : vec3(0.0);\n"
    "        if ((flags & 32u) != 0u) rgb = vec3(dot(rgb, vec3(0.2126, 0.7152, 0.0722)));\n"
    "        float out_a = premul.a * v_color0.a * clip_alpha;\n"
    "        if (out_a <= 0.001) discard;\n"
    "        frag_color = vec4(rgb, out_a);\n"
    "    } else {\n"
    "        vec3 sub = texture(u_tex, v_uv).rgb;\n"
    "        float cov = dot(sub, vec3(0.30, 0.59, 0.11));\n"
    "        if ((flags & 64u) != 0u) cov = okit_apply_contrast_and_gamma(cov, v_color0.rgb);\n"
    "        float out_a = v_color0.a * cov * clip_alpha;\n"
    "        if (out_a <= 0.001) discard;\n"
    "        frag_color = vec4(v_color0.rgb, out_a);\n"
    "    }\n"
    "}\n";

/* --- Vertex-Pulled PathTile Shader (PoT 8-texel layout, phys_viewport + curve_tex) --- */
static const char *const OKIT_PATH_TILE_VERT =
    "uniform sampler2D u_prim_data;\n"
    "uniform vec2 u_viewport;\n"
    "uniform int u_base_prim;\n"
    "out vec2 v_pos;\n"
    "flat out int v_prim_id;\n"
    "flat out uint v_flags;\n"
    "flat out vec4 v_curve_box;\n"
    "flat out vec4 v_ref_meta;\n"
    "flat out vec4 v_bg0;\n"
    "void main() {\n"
    "    int pid = u_base_prim + gl_InstanceID;\n"
    "    vec4 t0 = okit_pull(u_prim_data, pid, 0);\n"
    "    vec4 tile_rect = okit_pull(u_prim_data, pid, 1);\n"
    "    vec4 bg0 = okit_pull(u_prim_data, pid, 2);\n"
    "    vec4 ref_meta = okit_pull(u_prim_data, pid, 3);\n"
    "    vec4 curve_box = okit_pull(u_prim_data, pid, 5);\n"
    "    uint flags = uint(t0.x + 0.5);\n"
    "    vec2 top_left = tile_rect.xy;\n"
    "    vec2 bottom_right = tile_rect.zw;\n"
    "    if ((flags & 512u) != 0u) {\n"
    "        vec4 a_mask = okit_pull(u_prim_data, pid, 4);\n"
    "        vec2 mask_tl = a_mask.xy;\n"
    "        vec2 mask_br = a_mask.xy + a_mask.zw;\n"
    "        top_left = clamp(top_left, mask_tl, mask_br);\n"
    "        bottom_right = clamp(bottom_right, top_left, mask_br);\n"
    "    }\n"
    "    vec2 corner = okit_unit_corner(gl_VertexID);\n"
    "    vec2 pos = mix(top_left, bottom_right, corner);\n"
    "    vec2 ndc = (pos / u_viewport) * 2.0 - 1.0;\n"
    "    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);\n"
    "    v_pos = pos;\n"
    "    v_prim_id = pid;\n"
    "    v_flags = flags;\n"
    "    v_curve_box = curve_box;\n"
    "    v_ref_meta = ref_meta;\n"
    "    v_bg0 = bg0;\n"
    "}\n";

static const char *const OKIT_PATH_TILE_FRAG_IO_TEX =
    "in vec2 v_pos;\n"
    "flat in int v_prim_id;\n"
    "flat in uint v_flags;\n"
    "flat in vec4 v_curve_box;\n"
    "flat in vec4 v_ref_meta;\n"
    "flat in vec4 v_bg0;\n"
    "uniform sampler2D u_prim_data;\n"
    "uniform sampler2D u_curve_tex;\n"
    "out vec4 frag_color;\n";

static const char *const OKIT_PATH_TILE_FRAG_MATH =
    "vec4 okit_fetch_curve_texel(int texel_idx) {\n"
    "    return texelFetch(u_curve_tex, ivec2(texel_idx & 1023, texel_idx >> 10), 0);\n"
    "}\n"
    "float okit_monotone_quadratic_root(float a, float b, float c, float direction) {\n"
    "    float disc = max(b * b - 4.0 * a * c, 0.0);\n"
    "    float denom = b + direction * sqrt(disc);\n"
    "    if (denom == 0.0) return 0.0;\n"
    "    return clamp(-2.0 * c / denom, 0.0, 1.0);\n"
    "}\n"
    "void okit_correct_for_endpoint(vec2 endpoint, float step_v, vec2 reference, vec2 center, inout vec2 winding) {\n"
    "    if (endpoint.x <= reference.x) {\n"
    "        float a = (endpoint.y <= center.y) ? 1.0 : 0.0;\n"
    "        float b = (endpoint.y <= reference.y) ? 1.0 : 0.0;\n"
    "        winding.x -= step_v * (a - b);\n"
    "    }\n"
    "    if (endpoint.y <= reference.y && endpoint.x <= center.x) {\n"
    "        winding.y += step_v;\n"
    "    }\n"
    "}\n";

static const char *const OKIT_PATH_TILE_FRAG_B =
    "void main() {\n"
    "    vec2 center = floor(v_pos) + vec2(0.5);\n"
    "    uint flags = v_flags;\n"
    "    uint bg_tag = (flags >> 3u) & 3u;\n"
    "    if (bg_tag == 0u && (center.x < v_curve_box.x || center.y < v_curve_box.y ||\n"
    "                         center.x > v_curve_box.z || center.y > v_curve_box.w)) {\n"
    "        if (v_bg0.a <= 0.001) discard;\n"
    "        frag_color = v_bg0;\n"
    "        return;\n"
    "    }\n"
    "    float backdrop = float(int((flags >> 10u) & 4095u) - 2048);\n"
    "    vec2 winding = vec2(backdrop);\n"
    "    vec2 weight = vec2(0.0);\n"
    "    int curve_start = int(v_ref_meta.z + 0.5);\n"
    "    int curve_count = int(v_ref_meta.w + 0.5);\n"
    "    vec2 reference = v_ref_meta.xy;\n"
    "    for (int i = 0; i < curve_count; i++) {\n"
    "        int base = (curve_start + i) * 3;\n"
    "        vec4 t0 = okit_fetch_curve_texel(base);\n"
    "        vec2 p0 = t0.xy;\n"
    "        vec2 p1 = t0.zw;\n"
    "        float min_x = min(p0.x, p1.x);\n"
    "        if (min_x >= center.x + 0.5) break;\n"
    "        if (p0.y < center.y + 0.5) {\n"
    "            vec4 t1 = okit_fetch_curve_texel(base + 1);\n"
    "            vec4 t2 = okit_fetch_curve_texel(base + 2);\n"
    "            vec2 a = t1.xy;\n"
    "            vec2 b = t1.zw;\n"
    "            float sign_v = t2.x;\n"
    "            float max_x = max(p0.x, p1.x);\n"
    "            if (p0.y <= center.y && center.y < p1.y) {\n"
    "                if (max_x <= center.x - 0.5) {\n"
    "                    winding.x += sign_v;\n"
    "                } else {\n"
    "                    float root_t = okit_monotone_quadratic_root(a.y, b.y, p0.y - center.y, 1.0);\n"
    "                    float x = (a.x * root_t + b.x) * root_t + p0.x;\n"
    "                    float dist = center.x - x;\n"
    "                    winding.x += sign_v * clamp(dist + 0.5, 0.0, 1.0);\n"
    "                    weight.x = max(weight.x, clamp(1.0 - 2.0 * abs(dist), 0.0, 1.0));\n"
    "                }\n"
    "            }\n"
    "            if (min_x <= center.x && center.x < max_x) {\n"
    "                float dir = (p1.x > p0.x) ? 1.0 : -1.0;\n"
    "                if (p1.y <= center.y - 0.5) {\n"
    "                    winding.y -= sign_v * dir;\n"
    "                } else if (p0.y < center.y + 0.5) {\n"
    "                    float root_t = okit_monotone_quadratic_root(a.x, b.x, p0.x - center.x, dir);\n"
    "                    float y = (a.y * root_t + b.y) * root_t + p0.y;\n"
    "                    float dist = center.y - y;\n"
    "                    winding.y -= sign_v * dir * clamp(dist + 0.5, 0.0, 1.0);\n"
    "                    weight.y = max(weight.y, clamp(1.0 - 2.0 * abs(dist), 0.0, 1.0));\n"
    "                }\n"
    "            }\n"
    "            okit_correct_for_endpoint(p0, sign_v, reference, center, winding);\n"
    "            okit_correct_for_endpoint(p1, -sign_v, reference, center, winding);\n"
    "        }\n"
    "    }\n"
    "    float coverage = max(\n"
    "        abs(dot(winding, weight)) / max(weight.x + weight.y, 1.0 / 65536.0),\n"
    "        min(abs(winding.x), abs(winding.y))\n"
    "    );\n"
    "    if ((flags & 64u) != 0u) coverage = 1.0 - abs(1.0 - fract(coverage * 0.5) * 2.0);\n"
    "    else coverage = clamp(coverage, 0.0, 1.0);\n"
    "    if (coverage <= 0.001) discard;\n"
    "    vec4 color = v_bg0;\n"
    "    if (bg_tag != 0u) {\n"
    "        vec4 s0 = okit_pull(u_prim_data, v_prim_id, 0);\n"
    "        vec4 bg1 = (bg_tag == 1u) ? okit_pull(u_prim_data, v_prim_id, 6) : vec4(0.0);\n"
    "        vec4 paint_bounds = okit_pull(u_prim_data, v_prim_id, 7);\n"
    "        color = okit_eval_background(bg_tag, (flags & 32u) != 0u, v_bg0, bg1, paint_bounds, s0.yzw, v_pos);\n"
    "    }\n"
    "    float out_a = color.a * coverage;\n"
    "    if (out_a <= 0.001) discard;\n"
    "    frag_color = vec4(color.rgb, out_a);\n"
    "}\n";

/* --- Triangle-Mesh Path Shader (13 floats/vertex VBO) --- */
static const char *const OKIT_PATH_VERT =
    "layout(location = 0) in vec2 a_pos;\n"
    "layout(location = 1) in vec4 a_mask;\n"
    "layout(location = 2) in vec4 a_color;\n"
    "layout(location = 3) in vec3 a_aa;\n"
    "uniform vec2 u_viewport;\n"
    "out vec2 v_pos;\n"
    "flat out vec4 v_mask;\n"
    "flat out vec4 v_color;\n"
    "out vec3 v_aa;\n"
    "void main() {\n"
    "    vec2 ndc = (a_pos / u_viewport) * 2.0 - 1.0;\n"
    "    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);\n"
    "    v_pos = a_pos;\n"
    "    v_mask = a_mask;\n"
    "    v_color = a_color;\n"
    "    v_aa = a_aa;\n"
    "}\n";

static const char *const OKIT_PATH_FRAG =
    "in vec2 v_pos;\n"
    "flat in vec4 v_mask;\n"
    "flat in vec4 v_color;\n"
    "in vec3 v_aa;\n"
    "uniform float u_aa_half_pixel;\n"
    "out vec4 frag_color;\n"
    "void main() {\n"
    "    if (v_pos.x < v_mask.x || v_pos.x > v_mask.x + v_mask.z ||\n"
    "        v_pos.y < v_mask.y || v_pos.y > v_mask.y + v_mask.w) {\n"
    "        discard;\n"
    "    }\n"
    "    float cov = 1.0;\n"
    "    if (v_aa.z > 0.0) {\n"
    "        float d = length(v_aa.xy);\n"
    "        float hw = v_aa.z;\n"
    "        float p = max(u_aa_half_pixel, 0.05);\n"
    "        cov = clamp((min(d + p, hw) - max(d - p, -hw)) / (2.0 * p), 0.0, 1.0);\n"
    "    } else if (v_aa.z < -1.5) {\n"
    "        cov = clamp(0.5 - v_aa.x / (2.0 * max(u_aa_half_pixel, 0.05)), 0.0, 1.0);\n"
    "    } else if (v_aa.z < 0.0) {\n"
    "        cov = clamp(v_aa.x, 0.0, 1.0);\n"
    "    }\n"
    "    float alpha = v_color.a * cov;\n"
    "    if (alpha <= 0.001) discard;\n"
    "    frag_color = vec4(v_color.rgb, alpha);\n"
    "}\n";

/* --- GL 4.30 Exact-Parity 48B Hot / 80B Cold Persistent SSBO Shaders --- */
static const char *const OKIT_UBER_VERT_SSBO =
    "uniform vec2 u_viewport;\n"
    "uniform float u_aa_half_pixel;\n"
    "uniform int u_base_prim;\n"
    "flat out uint v_flags_ext;\n"
    "flat out vec3 v_params;\n"
    "flat out vec4 v_bounds;\n"
    "flat out vec4 v_color0;\n"
    "out vec4 v_pos_uv;\n"
    "void main() {\n"
    "    int pid = u_base_prim + gl_InstanceID;\n"
    "    OkitHotPrim hp = hot_prims[pid];\n"
    "    vec4 bounds = hp.bounds;\n"
    "    vec4 color0 = hp.color0;\n"
    "    uint flags = hp.flags_and_ext & 0xFFFu;\n"
    "    uint kind = flags & 7u;\n"
    "    vec2 corner = okit_unit_corner(gl_VertexID);\n"
    "    vec2 pos;\n"
    "    vec2 uv = vec2(0.0);\n"
    "    if (kind == 3u) {\n"
    "        if ((flags & 2048u) != 0u) {\n"
    "            vec4 uv_rect = vec4(unpackHalf2x16(hp.aux2), unpackHalf2x16(hp.aux3));\n"
    "            pos = bounds.xy + corner * bounds.zw;\n"
    "            uv = mix(uv_rect.xy, uv_rect.zw, corner);\n"
    "        } else {\n"
    "            uint ext_idx = hp.flags_and_ext >> 12u;\n"
    "            vec4 uv_rect = cold_exts[ext_idx - 1u].c[2];\n"
    "            vec4 xm = cold_exts[ext_idx - 1u].c[3];\n"
    "            vec2 tr = vec2(hp.aux, uintBitsToFloat(hp.aux2));\n"
    "            vec2 raw_pos = bounds.xy + corner * bounds.zw;\n"
    "            pos = vec2(\n"
    "                xm.x * raw_pos.x + xm.y * raw_pos.y + tr.x,\n"
    "                xm.z * raw_pos.x + xm.w * raw_pos.y + tr.y\n"
    "            );\n"
    "            uv = mix(uv_rect.xy, uv_rect.zw, corner);\n"
    "        }\n"
    "    } else {\n"
    "        vec2 pad = vec2(2.0 * u_aa_half_pixel);\n"
    "        pos = bounds.xy - pad + corner * (bounds.zw + 2.0 * pad);\n"
    "    }\n"
    "    vec2 ndc = (pos / u_viewport) * 2.0 - 1.0;\n"
    "    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);\n"
    "    v_flags_ext = hp.flags_and_ext;\n"
    "    v_params = vec3(hp.aux, uintBitsToFloat(hp.aux2), uintBitsToFloat(hp.aux3));\n"
    "    v_bounds = bounds;\n"
    "    v_color0 = color0;\n"
    "    v_pos_uv = vec4(pos, uv);\n"
    "}\n";

static const char *const OKIT_UBER_FRAG_QUAD1_SSBO =
    "vec4 okit_eval_quad(uint ext_idx, uint flags, vec2 v_pos) {\n"
    "    vec2 size = v_bounds.zw;\n"
    "    vec2 half_size = size * 0.5;\n"
    "    vec2 point = v_pos - v_bounds.xy;\n"
    "    vec2 center_to_point = point - half_size;\n"
    "    float aa = u_aa_half_pixel;\n"
    "    float corner_radius = 0.0;\n"
    "    if ((flags & 1024u) != 0u) {\n"
    "        corner_radius = min(v_params.x, min(half_size.x, half_size.y));\n"
    "    } else if ((flags & 256u) != 0u) {\n"
    "        corner_radius = clamp(okit_pick_corner(center_to_point, cold_exts[ext_idx - 1u].c[0]), 0.0, min(half_size.x, half_size.y));\n"
    "    }\n"
    "    vec2 corner_to_point = abs(center_to_point) - half_size;\n"
    "    vec2 corner_center_to_point = corner_to_point + corner_radius;\n"
    "    float outer_sdf = (corner_radius <= 0.0)\n"
    "        ? max(corner_center_to_point.x, corner_center_to_point.y)\n"
    "        : (length(max(vec2(0.0), corner_center_to_point)) + min(0.0, max(corner_center_to_point.x, corner_center_to_point.y)) - corner_radius);\n"
    "    float outer_alpha = okit_coverage(outer_sdf, aa);\n"
    "    if (outer_alpha <= 0.001) discard;\n"
    "    uint bg_tag = (flags >> 3u) & 3u;\n"
    "    vec4 bg = v_color0;\n"
    "    if (bg_tag != 0u) {\n"
    "        vec4 bg1 = (bg_tag == 1u) ? cold_exts[ext_idx - 1u].c[3] : vec4(0.0);\n"
    "        bg = okit_eval_background(bg_tag, (flags & 32u) != 0u, v_color0, bg1, v_bounds, v_params, v_pos);\n"
    "    }\n"
    "    vec4 color = bg;\n"
    "    if ((flags & 128u) != 0u) {\n"
    "        vec4 borders = cold_exts[ext_idx - 1u].c[2];\n"
    "        if (max(max(borders.x, borders.y), max(borders.z, borders.w)) > 0.0) {\n"
    "            vec4 border_color = cold_exts[ext_idx - 1u].c[4];\n"
    "            vec4 radii = ((flags & 1024u) != 0u)\n"
    "                ? vec4(v_params.x)\n"
    "                : (((flags & 256u) != 0u) ? cold_exts[ext_idx - 1u].c[0] : vec4(0.0));\n"
    "            vec2 border = vec2(\n"
    "                (center_to_point.x < 0.0) ? borders.w : borders.y,\n"
    "                (center_to_point.y < 0.0) ? borders.x : borders.z\n"
    "            );\n"
    "            vec2 reduced_border = vec2(\n"
    "                (border.x <= 0.0) ? -aa : border.x,\n"
    "                (border.y <= 0.0) ? -aa : border.y\n"
    "            );\n"
    "            bool is_near_rounded_corner = corner_center_to_point.x >= 0.0 && corner_center_to_point.y >= 0.0;\n"
    "            vec2 straight_inner = corner_to_point + reduced_border;\n"
    "            float inner_sdf;\n"
    "            if (corner_center_to_point.x <= 0.0 || corner_center_to_point.y <= 0.0) {\n"
    "                inner_sdf = -max(straight_inner.x, straight_inner.y);\n"
    "            } else if (straight_inner.x > 0.0 || straight_inner.y > 0.0) {\n"
    "                inner_sdf = -1.0;\n"
    "            } else if (abs(reduced_border.x - reduced_border.y) <= 1e-4) {\n"
    "                inner_sdf = -(outer_sdf + reduced_border.x);\n"
    "            } else {\n"
    "                vec2 ellipse_radii = max(vec2(0.0), vec2(corner_radius) - reduced_border);\n"
    "                inner_sdf = okit_quarter_ellipse_sdf(corner_center_to_point, ellipse_radii);\n"
    "            }\n"
    "            if (max(inner_sdf, outer_sdf) < aa) {\n"
    "                vec4 bcol = border_color;\n"
    "                if ((flags & 64u) != 0u) {\n"
    "                    float dv_num = 1.0 / 3.0;\n"
    "                    bool unrounded = max(max(radii.x, radii.y), max(radii.z, radii.w)) <= 0.0;\n"
    "                    float t = 0.0; float max_t = 0.0; float dash_velocity = 0.0;\n";

static const char *const OKIT_UBER_FRAG_MAIN_A_SSBO =
    "void main() {\n"
    "    uint flags = v_flags_ext & 0xFFFu;\n"
    "    uint ext_idx = v_flags_ext >> 12u;\n"
    "    vec2 v_pos = v_pos_uv.xy;\n"
    "    vec2 v_uv = v_pos_uv.zw;\n"
    "    if ((flags & 512u) != 0u) {\n"
    "        vec4 mask = cold_exts[ext_idx - 1u].c[1];\n"
    "        if (v_pos.x < mask.x || v_pos.x > mask.x + mask.z ||\n"
    "            v_pos.y < mask.y || v_pos.y > mask.y + mask.w) {\n"
    "            discard;\n"
    "        }\n"
    "    }\n"
    "    uint kind = flags & 7u;\n"
    "    if (kind == 0u) {\n"
    "        frag_color = okit_eval_quad(ext_idx, flags, v_pos);\n"
    "        return;\n"
    "    }\n"
    "    if (kind == 1u) {\n"
    "        vec4 sb = cold_exts[ext_idx - 1u].c[2];\n"
    "        vec4 sr = cold_exts[ext_idx - 1u].c[3];\n"
    "        float blur_radius = v_params.x;\n"
    "        float alpha;\n"
    "        if (blur_radius <= 0.001) {\n"
    "            vec2 shape_half = sb.zw * 0.5;\n"
    "            vec2 shape_center = sb.xy + shape_half;\n"
    "            float d = okit_sd_rounded_box(v_pos - shape_center, shape_half, sr);\n"
    "            alpha = okit_coverage(d, u_aa_half_pixel);\n"
    "        } else {\n"
    "            vec2 shape_half = max(sb.zw, vec2(0.0)) * 0.5;\n"
    "            vec2 shape_center = sb.xy + shape_half;\n"
    "            alpha = okit_blurred_rounded_rect(\n"
    "                v_pos - shape_center, shape_half, max(sr, vec4(0.0)), blur_radius);\n"
    "        }\n"
    "        if ((flags & 8u) != 0u) {\n"
    "            vec4 radii = ((flags & 256u) != 0u) ? cold_exts[ext_idx - 1u].c[0] : vec4(0.0);\n"
    "            alpha = 1.0 - alpha;\n"
    "            vec2 elem_half = v_bounds.zw * 0.5;\n"
    "            vec2 elem_center = v_bounds.xy + elem_half;\n"
    "            float elem_d = okit_sd_rounded_box(v_pos - elem_center, elem_half, radii);\n"
    "            alpha *= okit_coverage(elem_d, u_aa_half_pixel);\n"
    "        }\n"
    "        if (alpha <= 0.002) discard;\n"
    "        frag_color = vec4(v_color0.rgb, v_color0.a * alpha);\n"
    "        return;\n"
    "    }\n";

static const char *const OKIT_UBER_FRAG_MAIN_B_SSBO =
    "    if (kind == 2u) {\n"
    "        float thickness = max(v_params.x, 1.0);\n"
    "        float center_y = v_bounds.y + v_bounds.w * 0.5;\n"
    "        float half_t = thickness * 0.5;\n"
    "        float dist;\n"
    "        if ((flags & 8u) == 0u) {\n"
    "            dist = abs(v_pos.y - center_y) - half_t;\n"
    "        } else {\n"
    "            float amp = max(1.0, (v_bounds.w - thickness) * 0.45);\n"
    "            float wavelength = max(6.0, v_bounds.w * 1.6);\n"
    "            float freq = 6.2831853 / wavelength;\n"
    "            float x_local = v_pos.x - v_bounds.x;\n"
    "            float y_wave = center_y + amp * sin(x_local * freq);\n"
    "            float slope = amp * freq * cos(x_local * freq);\n"
    "            dist = abs(v_pos.y - y_wave) / sqrt(1.0 + slope * slope) - half_t;\n"
    "        }\n"
    "        float dist_x = max(v_bounds.x - v_pos.x, v_pos.x - (v_bounds.x + v_bounds.z));\n"
    "        float aa_width = 2.0 * u_aa_half_pixel;\n"
    "        float alpha = clamp(0.5 - dist / aa_width, 0.0, 1.0) * clamp(0.5 - dist_x / aa_width, 0.0, 1.0);\n"
    "        if (alpha <= 0.002) discard;\n"
    "        frag_color = vec4(v_color0.rgb, v_color0.a * alpha);\n"
    "        return;\n"
    "    }\n"
    "    float clip_alpha = 1.0;\n"
    "    if ((flags & 256u) != 0u) {\n"
    "        vec4 radii = cold_exts[ext_idx - 1u].c[0];\n"
    "        vec2 half_size = v_bounds.zw * 0.5;\n"
    "        vec2 center = v_bounds.xy + half_size;\n"
    "        float d = okit_sd_rounded_box(v_pos - center, half_size, radii);\n"
    "        clip_alpha = okit_coverage(d, u_aa_half_pixel);\n"
    "        if (clip_alpha <= 0.001) discard;\n"
    "    }\n"
    "    uint mode = (flags >> 3u) & 3u;\n"
    "    if (mode == 0u) {\n"
    "        float alpha_sample = texture(u_tex, v_uv).a;\n"
    "        if ((flags & 64u) != 0u) alpha_sample = okit_apply_contrast_and_gamma(alpha_sample, v_color0.rgb);\n"
    "        float out_a = v_color0.a * alpha_sample * clip_alpha;\n"
    "        if (out_a <= 0.001) discard;\n"
    "        frag_color = vec4(v_color0.rgb, out_a);\n"
    "    } else if (mode == 1u) {\n"
    "        vec4 premul = okit_sample_premultiplied(v_uv);\n"
    "        vec3 rgb = (premul.a > 1e-6) ? premul.rgb / premul.a : vec3(0.0);\n"
    "        if ((flags & 32u) != 0u) rgb = vec3(dot(rgb, vec3(0.2126, 0.7152, 0.0722)));\n"
    "        float out_a = premul.a * v_color0.a * clip_alpha;\n"
    "        if (out_a <= 0.001) discard;\n"
    "        frag_color = vec4(rgb, out_a);\n"
    "    } else {\n"
    "        vec3 sub = texture(u_tex, v_uv).rgb;\n"
    "        float cov = dot(sub, vec3(0.30, 0.59, 0.11));\n"
    "        if ((flags & 64u) != 0u) cov = okit_apply_contrast_and_gamma(cov, v_color0.rgb);\n"
    "        float out_a = v_color0.a * cov * clip_alpha;\n"
    "        if (out_a <= 0.001) discard;\n"
    "        frag_color = vec4(v_color0.rgb, out_a);\n"
    "    }\n"
    "}\n";

static const char *const OKIT_PATH_TILE_VERT_SSBO =
    "uniform vec2 u_viewport;\n"
    "uniform int u_base_prim;\n"
    "out vec2 v_pos;\n"
    "flat out uint v_flags_ext;\n"
    "flat out int v_pid;\n"
    "flat out float v_backdrop;\n"
    "flat out vec4 v_curve_box;\n"
    "flat out vec4 v_ref_meta;\n"
    "flat out vec4 v_bg0;\n"
    "void main() {\n"
    "    int pid = u_base_prim + gl_InstanceID;\n"
    "    OkitHotPrim hp = hot_prims[pid];\n"
    "    uint flags = hp.flags_and_ext & 0xFFFu;\n"
    "    uint ext_idx = hp.flags_and_ext >> 12u;\n"
    "    vec4 tile_rect = hp.bounds;\n"
    "    vec4 bg0 = hp.color0;\n"
    "    vec4 ref_meta = cold_exts[ext_idx - 1u].c[0];\n"
    "    vec4 curve_box = cold_exts[ext_idx - 1u].c[2];\n"
    "    vec2 top_left = tile_rect.xy;\n"
    "    vec2 bottom_right = tile_rect.zw;\n"
    "    if ((flags & 512u) != 0u) {\n"
    "        vec4 a_mask = cold_exts[ext_idx - 1u].c[1];\n"
    "        vec2 mask_tl = a_mask.xy;\n"
    "        vec2 mask_br = a_mask.xy + a_mask.zw;\n"
    "        top_left = clamp(top_left, mask_tl, mask_br);\n"
    "        bottom_right = clamp(bottom_right, top_left, mask_br);\n"
    "    }\n"
    "    vec2 corner = okit_unit_corner(gl_VertexID);\n"
    "    vec2 pos = mix(top_left, bottom_right, corner);\n"
    "    vec2 ndc = (pos / u_viewport) * 2.0 - 1.0;\n"
    "    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);\n"
    "    v_pos = pos;\n"
    "    v_flags_ext = hp.flags_and_ext;\n"
    "    v_pid = pid;\n"
    "    v_backdrop = ((flags & 1024u) != 0u) ? cold_exts[ext_idx].c[0].x : hp.aux;\n"
    "    v_curve_box = curve_box;\n"
    "    v_ref_meta = ref_meta;\n"
    "    v_bg0 = bg0;\n"
    "}\n";

static const char *const OKIT_GLSL_CURVE_SSBO_DECL =
    "struct OkitPathCurve {\n"
    "    float p0x, p0y;\n"
    "    float p1x, p1y;\n"
    "    float ax, ay;\n"
    "    float bx, by;\n"
    "    float sign_v;\n"
    "};\n"
    "layout(std430, binding = 2) readonly buffer OkitCurveBuf { OkitPathCurve curves[]; };\n";

static const char *const OKIT_PATH_TILE_FRAG_MATH_CSSBO =
    "float okit_monotone_quadratic_root(float a, float b, float c, float direction) {\n"
    "    float disc = max(b * b - 4.0 * a * c, 0.0);\n"
    "    float denom = b + direction * sqrt(disc);\n"
    "    if (denom == 0.0) return 0.0;\n"
    "    return clamp(-2.0 * c / denom, 0.0, 1.0);\n"
    "}\n"
    "void okit_correct_for_endpoint(vec2 endpoint, float step_v, vec2 reference, vec2 center, inout vec2 winding) {\n"
    "    if (endpoint.x <= reference.x) {\n"
    "        float a = (endpoint.y <= center.y) ? 1.0 : 0.0;\n"
    "        float b = (endpoint.y <= reference.y) ? 1.0 : 0.0;\n"
    "        winding.x -= step_v * (a - b);\n"
    "    }\n"
    "    if (endpoint.y <= reference.y && endpoint.x <= center.x) {\n"
    "        winding.y += step_v;\n"
    "    }\n"
    "}\n";

static const char *const OKIT_PATH_TILE_FRAG_IO_SSBO =
    "in vec2 v_pos;\n"
    "flat in uint v_flags_ext;\n"
    "flat in int v_pid;\n"
    "flat in float v_backdrop;\n"
    "flat in vec4 v_curve_box;\n"
    "flat in vec4 v_ref_meta;\n"
    "flat in vec4 v_bg0;\n"
    "out vec4 frag_color;\n";

static const char *const OKIT_PATH_TILE_FRAG_B_SSBO =
    "void main() {\n"
    "    vec2 center = floor(v_pos) + vec2(0.5);\n"
    "    uint flags = v_flags_ext & 0xFFFu;\n"
    "    uint ext_idx = v_flags_ext >> 12u;\n"
    "    uint bg_tag = (flags >> 3u) & 3u;\n"
    "    if (bg_tag == 0u && (center.x < v_curve_box.x || center.y < v_curve_box.y ||\n"
    "                         center.x > v_curve_box.z || center.y > v_curve_box.w)) {\n"
    "        if (v_bg0.a <= 0.001) discard;\n"
    "        frag_color = v_bg0;\n"
    "        return;\n"
    "    }\n"
    "    vec2 winding = vec2(v_backdrop);\n"
    "    vec2 weight = vec2(0.0);\n"
    "    int curve_start = int(v_ref_meta.z + 0.5);\n"
    "    int curve_count = int(v_ref_meta.w + 0.5);\n"
    "    vec2 reference = v_ref_meta.xy;\n"
    "    for (int i = 0; i < curve_count; i++) {\n"
    "        int ci = curve_start + i;\n"
    "        vec2 p0 = vec2(curves[ci].p0x, curves[ci].p0y);\n"
    "        vec2 p1 = vec2(curves[ci].p1x, curves[ci].p1y);\n"
    "        float min_x = min(p0.x, p1.x);\n"
    "        if (min_x >= center.x + 0.5) break;\n"
    "        if (p0.y < center.y + 0.5) {\n"
    "            vec2 a = vec2(curves[ci].ax, curves[ci].ay);\n"
    "            vec2 b = vec2(curves[ci].bx, curves[ci].by);\n"
    "            float sign_v = curves[ci].sign_v;\n"
    "            float max_x = max(p0.x, p1.x);\n"
    "            if (p0.y <= center.y && center.y < p1.y) {\n"
    "                if (max_x <= center.x - 0.5) {\n"
    "                    winding.x += sign_v;\n"
    "                } else {\n"
    "                    float root_t = okit_monotone_quadratic_root(a.y, b.y, p0.y - center.y, 1.0);\n"
    "                    float x = (a.x * root_t + b.x) * root_t + p0.x;\n"
    "                    float dist = center.x - x;\n"
    "                    winding.x += sign_v * clamp(dist + 0.5, 0.0, 1.0);\n"
    "                    weight.x = max(weight.x, clamp(1.0 - 2.0 * abs(dist), 0.0, 1.0));\n"
    "                }\n"
    "            }\n"
    "            if (min_x <= center.x && center.x < max_x) {\n"
    "                float dir = (p1.x > p0.x) ? 1.0 : -1.0;\n"
    "                if (p1.y <= center.y - 0.5) {\n"
    "                    winding.y -= sign_v * dir;\n"
    "                } else if (p0.y < center.y + 0.5) {\n"
    "                    float root_t = okit_monotone_quadratic_root(a.x, b.x, p0.x - center.x, dir);\n"
    "                    float y = (a.y * root_t + b.y) * root_t + p0.y;\n"
    "                    float dist = center.y - y;\n"
    "                    winding.y -= sign_v * dir * clamp(dist + 0.5, 0.0, 1.0);\n"
    "                    weight.y = max(weight.y, clamp(1.0 - 2.0 * abs(dist), 0.0, 1.0));\n"
    "                }\n"
    "            }\n"
    "            okit_correct_for_endpoint(p0, sign_v, reference, center, winding);\n"
    "            okit_correct_for_endpoint(p1, -sign_v, reference, center, winding);\n"
    "        }\n"
    "    }\n"
    "    float coverage = max(\n"
    "        abs(dot(winding, weight)) / max(weight.x + weight.y, 1.0 / 65536.0),\n"
    "        min(abs(winding.x), abs(winding.y))\n"
    "    );\n"
    "    if ((flags & 64u) != 0u) coverage = 1.0 - abs(1.0 - fract(coverage * 0.5) * 2.0);\n"
    "    else coverage = clamp(coverage, 0.0, 1.0);\n"
    "    if (coverage <= 0.001) discard;\n"
    "    vec4 color = v_bg0;\n"
    "    if (bg_tag != 0u) {\n"
    "        OkitHotPrim hp = hot_prims[v_pid];\n"
    "        vec3 params = vec3(hp.aux, uintBitsToFloat(hp.aux2), uintBitsToFloat(hp.aux3));\n"
    "        vec4 bg1 = (bg_tag == 1u) ? cold_exts[ext_idx - 1u].c[3] : vec4(0.0);\n"
    "        vec4 paint_bounds = cold_exts[ext_idx - 1u].c[4];\n"
    "        color = okit_eval_background(bg_tag, (flags & 32u) != 0u, v_bg0, bg1, paint_bounds, params, v_pos);\n"
    "    }\n"
    "    float out_a = color.a * coverage;\n"
    "    if (out_a <= 0.001) discard;\n"
    "    frag_color = vec4(color.rgb, out_a);\n"
    "}\n";

/* --- GL 4.30 3-Pass Order-Preserving Compute Frustum Culler + Indirect Uber Shaders --- */
static const char *const OKIT_GLSL_CULL_COUNT_COMP =
    "layout(local_size_x = 256) in;\n"
    "layout(std430, binding = 2) writeonly buffer OkitMaskBuf { uint wg_masks[]; };\n"
    "layout(std430, binding = 3) writeonly buffer OkitCountBuf { uint wg_counts[]; };\n"
    "uniform uint u_base_prim;\n"
    "uniform uint u_prim_count;\n"
    "uniform vec2 u_viewport;\n"
    "uniform vec2 u_scroll;\n"
    "uniform float u_aa_pad;\n"
    "shared uint s_words[8];\n"
    "void main() {\n"
    "    uint lid = gl_LocalInvocationID.x;\n"
    "    uint wg  = gl_WorkGroupID.x;\n"
    "    uint gid = wg * 256u + lid;\n"
    "    if (lid < 8u) s_words[lid] = 0u;\n"
    "    barrier();\n"
    "    bool vis = false;\n"
    "    if (gid < u_prim_count) {\n"
    "        OkitHotPrim hp = hot_prims[u_base_prim + gid];\n"
    "        uint flags = hp.flags_and_ext & 0xFFFu;\n"
    "        uint kind = flags & 7u;\n"
    "        vec4 b = hp.bounds;\n"
    "        float px0, py0, px1, py1;\n"
    "        if (kind == 3u) {\n"
    "            if ((flags & 2048u) != 0u) {\n"
    "                px0 = b.x + u_scroll.x;\n"
    "                py0 = b.y + u_scroll.y;\n"
    "                px1 = px0 + b.z;\n"
    "                py1 = py0 + b.w;\n"
    "            } else {\n"
    "                uint ext_idx = hp.flags_and_ext >> 12u;\n"
    "                vec4 xm = cold_exts[ext_idx - 1u].c[3];\n"
    "                vec2 tr = vec2(hp.aux, uintBitsToFloat(hp.aux2));\n"
    "                vec2 p00 = vec2(xm.x * b.x + xm.y * b.y, xm.z * b.x + xm.w * b.y) + tr + u_scroll;\n"
    "                vec2 dx = vec2(xm.x * b.z, xm.z * b.z);\n"
    "                vec2 dy = vec2(xm.y * b.w, xm.w * b.w);\n"
    "                vec2 p10 = p00 + dx;\n"
    "                vec2 p01 = p00 + dy;\n"
    "                vec2 p11 = p10 + dy;\n"
    "                px0 = min(min(p00.x, p10.x), min(p01.x, p11.x));\n"
    "                py0 = min(min(p00.y, p10.y), min(p01.y, p11.y));\n"
    "                px1 = max(max(p00.x, p10.x), max(p01.x, p11.x));\n"
    "                py1 = max(max(p00.y, p10.y), max(p01.y, p11.y));\n"
    "            }\n"
    "        } else {\n"
    "            px0 = b.x + u_scroll.x - u_aa_pad;\n"
    "            py0 = b.y + u_scroll.y - u_aa_pad;\n"
    "            px1 = px0 + b.z + 2.0 * u_aa_pad;\n"
    "            py1 = py0 + b.w + 2.0 * u_aa_pad;\n"
    "        }\n"
    "        vis = (px1 > px0) && (py1 > py0) &&\n"
    "              (px0 < u_viewport.x) && (px1 > 0.0) &&\n"
    "              (py0 < u_viewport.y) && (py1 > 0.0);\n"
    "        if (vis && (flags & 512u) != 0u) {\n"
    "            uint ext_idx = hp.flags_and_ext >> 12u;\n"
    "            vec4 m = cold_exts[ext_idx - 1u].c[1];\n"
    "            float mx0 = m.x + u_scroll.x;\n"
    "            float my0 = m.y + u_scroll.y;\n"
    "            float mx1 = mx0 + m.z;\n"
    "            float my1 = my0 + m.w;\n"
    "            vis = (m.z > 0.0) && (m.w > 0.0) &&\n"
    "                  (mx0 < u_viewport.x) && (mx1 > 0.0) &&\n"
    "                  (my0 < u_viewport.y) && (my1 > 0.0);\n"
    "        }\n"
    "    }\n"
    "    if (vis) atomicOr(s_words[lid >> 5u], 1u << (lid & 31u));\n"
    "    barrier();\n"
    "    if (lid < 8u) wg_masks[wg * 8u + lid] = s_words[lid];\n"
    "    if (lid == 0u) {\n"
    "        uint total = 0u;\n"
    "        for (uint k = 0u; k < 8u; ++k) total += bitCount(s_words[k]);\n"
    "        wg_counts[wg] = total;\n"
    "    }\n"
    "}\n";

static const char *const OKIT_GLSL_CULL_PREFIX_COMP =
    "layout(local_size_x = 256) in;\n"
    "layout(std430, binding = 3) readonly buffer OkitCountBuf { uint wg_counts[]; };\n"
    "layout(std430, binding = 4) writeonly buffer OkitOffsetBuf { uint wg_offsets[]; };\n"
    "layout(std430, binding = 5) writeonly buffer OkitIndirectBuf {\n"
    "    uint cmd_count;\n"
    "    uint cmd_instance_count;\n"
    "    uint cmd_first;\n"
    "    uint cmd_base_instance;\n"
    "};\n"
    "uniform uint u_num_wgs;\n"
    "shared uint s_scan[256];\n"
    "void main() {\n"
    "    uint lid = gl_LocalInvocationID.x;\n"
    "    uint b = lid * 4u;\n"
    "    uint v0 = (b + 0u < u_num_wgs) ? wg_counts[b + 0u] : 0u;\n"
    "    uint v1 = (b + 1u < u_num_wgs) ? wg_counts[b + 1u] : 0u;\n"
    "    uint v2 = (b + 2u < u_num_wgs) ? wg_counts[b + 2u] : 0u;\n"
    "    uint v3 = (b + 3u < u_num_wgs) ? wg_counts[b + 3u] : 0u;\n"
    "    uint sum4 = v0 + v1 + v2 + v3;\n"
    "    s_scan[lid] = sum4;\n"
    "    barrier();\n"
    "    uint active_groups = (u_num_wgs + 3u) >> 2u;\n"
    "    for (uint offset = 1u; offset < active_groups; offset <<= 1u) {\n"
    "        uint add_v = (lid >= offset) ? s_scan[lid - offset] : 0u;\n"
    "        barrier();\n"
    "        s_scan[lid] += add_v;\n"
    "        barrier();\n"
    "    }\n"
    "    uint base_off = s_scan[lid] - sum4;\n"
    "    if (b + 0u < u_num_wgs) wg_offsets[b + 0u] = base_off;\n"
    "    if (b + 1u < u_num_wgs) wg_offsets[b + 1u] = base_off + v0;\n"
    "    if (b + 2u < u_num_wgs) wg_offsets[b + 2u] = base_off + v0 + v1;\n"
    "    if (b + 3u < u_num_wgs) wg_offsets[b + 3u] = base_off + v0 + v1 + v2;\n"
    "    if (lid == 0u) {\n"
    "        uint total = (active_groups > 0u) ? s_scan[active_groups - 1u] : 0u;\n"
    "        cmd_count = 6u;\n"
    "        cmd_instance_count = total;\n"
    "        cmd_first = 0u;\n"
    "        cmd_base_instance = 0u;\n"
    "    }\n"
    "}\n";

static const char *const OKIT_GLSL_CULL_SCATTER_COMP =
    "layout(local_size_x = 256) in;\n"
    "layout(std430, binding = 2) readonly buffer OkitMaskBuf { uint wg_masks[]; };\n"
    "layout(std430, binding = 3) readonly buffer OkitCountBuf { uint wg_counts[]; };\n"
    "layout(std430, binding = 4) readonly buffer OkitOffsetBuf { uint wg_offsets[]; };\n"
    "layout(std430, binding = 6) writeonly buffer OkitVisIdxBuf { uint visible_indices[]; };\n"
    "uniform uint u_base_prim;\n"
    "uniform uint u_prim_count;\n"
    "shared uint s_masks[8];\n"
    "shared uint s_word_offs[8];\n"
    "void main() {\n"
    "    uint wg  = gl_WorkGroupID.x;\n"
    "    if (wg_counts[wg] == 0u) return;\n"
    "    uint lid = gl_LocalInvocationID.x;\n"
    "    uint gid = wg * 256u + lid;\n"
    "    if (lid < 8u) s_masks[lid] = wg_masks[wg * 8u + lid];\n"
    "    barrier();\n"
    "    if (lid == 0u) {\n"
    "        uint acc = wg_offsets[wg];\n"
    "        for (uint k = 0u; k < 8u; ++k) {\n"
    "            s_word_offs[k] = acc;\n"
    "            acc += bitCount(s_masks[k]);\n"
    "        }\n"
    "    }\n"
    "    barrier();\n"
    "    uint word_idx = lid >> 5u;\n"
    "    uint bit_idx  = lid & 31u;\n"
    "    uint mask = s_masks[word_idx];\n"
    "    if (gid < u_prim_count && ((mask >> bit_idx) & 1u) != 0u) {\n"
    "        uint lower_mask = (bit_idx == 0u) ? 0u : ((1u << bit_idx) - 1u);\n"
    "        uint dst = s_word_offs[word_idx] + bitCount(mask & lower_mask);\n"
    "        visible_indices[dst] = u_base_prim + gid;\n"
    "    }\n"
    "}\n";

/* Optional KHR_shader_subgroup (32-wide warp) compute cull shaders:
 * - Zero shared-memory atomics in COUNT (1-cycle subgroupBallot).
 * - 2-barrier subgroup PREFIX (replaces 17-barrier Hillis-Steele).
 * - Empty-WG early-out + 1-barrier subgroup SCATTER.
 * - Single-dispatch 1-WG 1024-thread exact painter's-order culler for <= 16k prims. */
static const char *const OKIT_GLSL_HEADER_430_SG =
    "#version 430 core\n"
    "#extension GL_KHR_shader_subgroup_ballot : require\n"
    "#extension GL_KHR_shader_subgroup_arithmetic : require\n";

static const char *const OKIT_GLSL_CULL_VIS_FN =
    "bool okit_prim_visible(uint pid, vec2 vp, vec2 scroll, float aa_pad) {\n"
    "    OkitHotPrim hp = hot_prims[pid];\n"
    "    uint flags = hp.flags_and_ext & 0xFFFu;\n"
    "    uint kind = flags & 7u;\n"
    "    vec4 b = hp.bounds;\n"
    "    float px0, py0, px1, py1;\n"
    "    if (kind == 3u) {\n"
    "        if ((flags & 2048u) != 0u) {\n"
    "            px0 = b.x + scroll.x;\n"
    "            py0 = b.y + scroll.y;\n"
    "            px1 = px0 + b.z;\n"
    "            py1 = py0 + b.w;\n"
    "        } else {\n"
    "            uint ext_idx = hp.flags_and_ext >> 12u;\n"
    "            vec4 xm = cold_exts[ext_idx - 1u].c[3];\n"
    "            vec2 tr = vec2(hp.aux, uintBitsToFloat(hp.aux2));\n"
    "            vec2 p00 = vec2(xm.x * b.x + xm.y * b.y, xm.z * b.x + xm.w * b.y) + tr + scroll;\n"
    "            vec2 dx = vec2(xm.x * b.z, xm.z * b.z);\n"
    "            vec2 dy = vec2(xm.y * b.w, xm.w * b.w);\n"
    "            vec2 p10 = p00 + dx;\n"
    "            vec2 p01 = p00 + dy;\n"
    "            vec2 p11 = p10 + dy;\n"
    "            px0 = min(min(p00.x, p10.x), min(p01.x, p11.x));\n"
    "            py0 = min(min(p00.y, p10.y), min(p01.y, p11.y));\n"
    "            px1 = max(max(p00.x, p10.x), max(p01.x, p11.x));\n"
    "            py1 = max(max(p00.y, p10.y), max(p01.y, p11.y));\n"
    "        }\n"
    "    } else {\n"
    "        px0 = b.x + scroll.x - aa_pad;\n"
    "        py0 = b.y + scroll.y - aa_pad;\n"
    "        px1 = px0 + b.z + 2.0 * aa_pad;\n"
    "        py1 = py0 + b.w + 2.0 * aa_pad;\n"
    "    }\n"
    "    bool vis = (px1 > px0) && (py1 > py0) &&\n"
    "               (px0 < vp.x) && (px1 > 0.0) &&\n"
    "               (py0 < vp.y) && (py1 > 0.0);\n"
    "    if (vis && (flags & 512u) != 0u) {\n"
    "        uint ext_idx = hp.flags_and_ext >> 12u;\n"
    "        vec4 m = cold_exts[ext_idx - 1u].c[1];\n"
    "        float mx0 = m.x + scroll.x;\n"
    "        float my0 = m.y + scroll.y;\n"
    "        float mx1 = mx0 + m.z;\n"
    "        float my1 = my0 + m.w;\n"
    "        vis = (m.z > 0.0) && (m.w > 0.0) &&\n"
    "              (mx0 < vp.x) && (mx1 > 0.0) &&\n"
    "              (my0 < vp.y) && (my1 > 0.0);\n"
    "    }\n"
    "    return vis;\n"
    "}\n";

static const char *const OKIT_GLSL_CULL_SINGLE_COMP_SG =
    "layout(local_size_x = 1024) in;\n"
    "layout(std430, binding = 5) writeonly buffer OkitIndirectBuf {\n"
    "    uint cmd_count;\n"
    "    uint cmd_instance_count;\n"
    "    uint cmd_first;\n"
    "    uint cmd_base_instance;\n"
    "};\n"
    "layout(std430, binding = 6) writeonly buffer OkitVisIdxBuf { uint visible_indices[]; };\n"
    "uniform uint u_base_prim;\n"
    "uniform uint u_prim_count;\n"
    "uniform vec2 u_viewport;\n"
    "uniform vec2 u_scroll;\n"
    "uniform float u_aa_pad;\n"
    "shared uint s_wcounts[32];\n"
    "shared uint s_woffs[32];\n"
    "shared uint s_tile_total;\n"
    "void main() {\n"
    "    uint lid = gl_LocalInvocationID.x;\n"
    "    uint sg_id = gl_SubgroupID;\n"
    "    uint sg_lane = gl_SubgroupInvocationID;\n"
    "    uint tile_base = 0u;\n"
    "    for (uint tile = 0u; tile < u_prim_count; tile += 1024u) {\n"
    "        uint gid = tile + lid;\n"
    "        bool vis = (gid < u_prim_count) && okit_prim_visible(u_base_prim + gid, u_viewport, u_scroll, u_aa_pad);\n"
    "        uint mask = subgroupBallot(vis).x;\n"
    "        if (sg_lane == 0u) s_wcounts[sg_id] = bitCount(mask);\n"
    "        barrier();\n"
    "        if (sg_id == 0u) {\n"
    "            uint c = s_wcounts[lid];\n"
    "            uint exc = subgroupExclusiveAdd(c);\n"
    "            s_woffs[lid] = exc;\n"
    "            if (lid == 31u) s_tile_total = exc + c;\n"
    "        }\n"
    "        barrier();\n"
    "        if (vis) {\n"
    "            uint dst = tile_base + s_woffs[sg_id] + bitCount(mask & gl_SubgroupLtMask.x);\n"
    "            visible_indices[dst] = u_base_prim + gid;\n"
    "        }\n"
    "        tile_base += s_tile_total;\n"
    "    }\n"
    "    if (lid == 0u) {\n"
    "        cmd_count = 6u;\n"
    "        cmd_instance_count = tile_base;\n"
    "        cmd_first = 0u;\n"
    "        cmd_base_instance = 0u;\n"
    "    }\n"
    "}\n";

static const char *const OKIT_GLSL_CULL_COUNT_COMP_SG =
    "layout(local_size_x = 256) in;\n"
    "layout(std430, binding = 2) writeonly buffer OkitMaskBuf { uint wg_masks[]; };\n"
    "layout(std430, binding = 3) writeonly buffer OkitCountBuf { uint wg_counts[]; };\n"
    "uniform uint u_base_prim;\n"
    "uniform uint u_prim_count;\n"
    "uniform vec2 u_viewport;\n"
    "uniform vec2 u_scroll;\n"
    "uniform float u_aa_pad;\n"
    "shared uint s_wcounts[8];\n"
    "void main() {\n"
    "    uint lid = gl_LocalInvocationID.x;\n"
    "    uint wg  = gl_WorkGroupID.x;\n"
    "    uint gid = wg * 256u + lid;\n"
    "    bool vis = (gid < u_prim_count) && okit_prim_visible(u_base_prim + gid, u_viewport, u_scroll, u_aa_pad);\n"
    "    uint mask = subgroupBallot(vis).x;\n"
    "    if (gl_SubgroupInvocationID == 0u) {\n"
    "        wg_masks[wg * 8u + gl_SubgroupID] = mask;\n"
    "        s_wcounts[gl_SubgroupID] = bitCount(mask);\n"
    "    }\n"
    "    barrier();\n"
    "    if (gl_SubgroupID == 0u) {\n"
    "        uint c = (lid < 8u) ? s_wcounts[lid] : 0u;\n"
    "        uint total = subgroupAdd(c);\n"
    "        if (lid == 0u) wg_counts[wg] = total;\n"
    "    }\n"
    "}\n";

static const char *const OKIT_GLSL_CULL_PREFIX_COMP_SG =
    "layout(local_size_x = 256) in;\n"
    "layout(std430, binding = 3) readonly buffer OkitCountBuf { uint wg_counts[]; };\n"
    "layout(std430, binding = 4) writeonly buffer OkitOffsetBuf { uint wg_offsets[]; };\n"
    "layout(std430, binding = 5) writeonly buffer OkitIndirectBuf {\n"
    "    uint cmd_count;\n"
    "    uint cmd_instance_count;\n"
    "    uint cmd_first;\n"
    "    uint cmd_base_instance;\n"
    "};\n"
    "uniform uint u_num_wgs;\n"
    "shared uint s_warp_sums[8];\n"
    "void main() {\n"
    "    uint lid = gl_LocalInvocationID.x;\n"
    "    uint b = lid * 4u;\n"
    "    uint v0 = (b + 0u < u_num_wgs) ? wg_counts[b + 0u] : 0u;\n"
    "    uint v1 = (b + 1u < u_num_wgs) ? wg_counts[b + 1u] : 0u;\n"
    "    uint v2 = (b + 2u < u_num_wgs) ? wg_counts[b + 2u] : 0u;\n"
    "    uint v3 = (b + 3u < u_num_wgs) ? wg_counts[b + 3u] : 0u;\n"
    "    uint sum4 = v0 + v1 + v2 + v3;\n"
    "    uint sg_inc = subgroupInclusiveAdd(sum4);\n"
    "    if (gl_SubgroupInvocationID == 31u) s_warp_sums[gl_SubgroupID] = sg_inc;\n"
    "    barrier();\n"
    "    if (gl_SubgroupID == 0u) {\n"
    "        uint w = (lid < 8u) ? s_warp_sums[lid] : 0u;\n"
    "        uint w_inc = subgroupInclusiveAdd(w);\n"
    "        if (lid < 8u) s_warp_sums[lid] = w_inc;\n"
    "    }\n"
    "    barrier();\n"
    "    uint warp_base = (gl_SubgroupID > 0u) ? s_warp_sums[gl_SubgroupID - 1u] : 0u;\n"
    "    uint base_off = warp_base + sg_inc - sum4;\n"
    "    if (b + 0u < u_num_wgs) wg_offsets[b + 0u] = base_off;\n"
    "    if (b + 1u < u_num_wgs) wg_offsets[b + 1u] = base_off + v0;\n"
    "    if (b + 2u < u_num_wgs) wg_offsets[b + 2u] = base_off + v0 + v1;\n"
    "    if (b + 3u < u_num_wgs) wg_offsets[b + 3u] = base_off + v0 + v1 + v2;\n"
    "    if (lid == 0u) {\n"
    "        cmd_count = 6u;\n"
    "        cmd_instance_count = s_warp_sums[7u];\n"
    "        cmd_first = 0u;\n"
    "        cmd_base_instance = 0u;\n"
    "    }\n"
    "}\n";

static const char *const OKIT_GLSL_CULL_SCATTER_COMP_SG =
    "layout(local_size_x = 256) in;\n"
    "layout(std430, binding = 2) readonly buffer OkitMaskBuf { uint wg_masks[]; };\n"
    "layout(std430, binding = 3) readonly buffer OkitCountBuf { uint wg_counts[]; };\n"
    "layout(std430, binding = 4) readonly buffer OkitOffsetBuf { uint wg_offsets[]; };\n"
    "layout(std430, binding = 6) writeonly buffer OkitVisIdxBuf { uint visible_indices[]; };\n"
    "uniform uint u_base_prim;\n"
    "uniform uint u_prim_count;\n"
    "shared uint s_masks[8];\n"
    "shared uint s_word_offs[8];\n"
    "void main() {\n"
    "    uint wg = gl_WorkGroupID.x;\n"
    "    if (wg_counts[wg] == 0u) return;\n"
    "    uint lid = gl_LocalInvocationID.x;\n"
    "    uint gid = wg * 256u + lid;\n"
    "    if (gl_SubgroupID == 0u) {\n"
    "        uint m = (lid < 8u) ? wg_masks[wg * 8u + lid] : 0u;\n"
    "        uint exc = subgroupExclusiveAdd(bitCount(m));\n"
    "        if (lid < 8u) {\n"
    "            s_masks[lid] = m;\n"
    "            s_word_offs[lid] = wg_offsets[wg] + exc;\n"
    "        }\n"
    "    }\n"
    "    barrier();\n"
    "    uint sg_id = gl_SubgroupID;\n"
    "    uint mask = s_masks[sg_id];\n"
    "    if (gid < u_prim_count && ((mask >> gl_SubgroupInvocationID) & 1u) != 0u) {\n"
    "        uint dst = s_word_offs[sg_id] + bitCount(mask & gl_SubgroupLtMask.x);\n"
    "        visible_indices[dst] = u_base_prim + gid;\n"
    "    }\n"
    "}\n";

static const char *const OKIT_UBER_VERT_SSBO_INDIRECT =
    "layout(std430, binding = 6) readonly buffer OkitVisIdxBuf { uint visible_indices[]; };\n"
    "uniform vec2 u_viewport;\n"
    "uniform vec2 u_scroll;\n"
    "uniform float u_aa_half_pixel;\n"
    "flat out uint v_flags_ext;\n"
    "flat out vec3 v_params;\n"
    "flat out vec4 v_bounds;\n"
    "flat out vec4 v_color0;\n"
    "out vec4 v_pos_uv;\n"
    "void main() {\n"
    "    uint pid = visible_indices[gl_InstanceID];\n"
    "    OkitHotPrim hp = hot_prims[pid];\n"
    "    vec4 bounds = vec4(hp.bounds.xy + u_scroll, hp.bounds.zw);\n"
    "    vec4 color0 = hp.color0;\n"
    "    uint flags = hp.flags_and_ext & 0xFFFu;\n"
    "    uint kind = flags & 7u;\n"
    "    vec2 corner = okit_unit_corner(gl_VertexID);\n"
    "    vec2 pos;\n"
    "    vec2 uv = vec2(0.0);\n"
    "    if (kind == 3u) {\n"
    "        if ((flags & 2048u) != 0u) {\n"
    "            vec4 uv_rect = vec4(unpackHalf2x16(hp.aux2), unpackHalf2x16(hp.aux3));\n"
    "            pos = bounds.xy + corner * bounds.zw;\n"
    "            uv = mix(uv_rect.xy, uv_rect.zw, corner);\n"
    "        } else {\n"
    "            uint ext_idx = hp.flags_and_ext >> 12u;\n"
    "            vec4 uv_rect = cold_exts[ext_idx - 1u].c[2];\n"
    "            vec4 xm = cold_exts[ext_idx - 1u].c[3];\n"
    "            vec2 tr = vec2(hp.aux, uintBitsToFloat(hp.aux2));\n"
    "            vec2 raw_pos = hp.bounds.xy + corner * hp.bounds.zw;\n"
    "            pos = vec2(\n"
    "                xm.x * raw_pos.x + xm.y * raw_pos.y + tr.x,\n"
    "                xm.z * raw_pos.x + xm.w * raw_pos.y + tr.y\n"
    "            ) + u_scroll;\n"
    "            uv = mix(uv_rect.xy, uv_rect.zw, corner);\n"
    "        }\n"
    "    } else {\n"
    "        vec2 pad = vec2(2.0 * u_aa_half_pixel);\n"
    "        pos = bounds.xy - pad + corner * (bounds.zw + 2.0 * pad);\n"
    "    }\n"
    "    vec2 ndc = (pos / u_viewport) * 2.0 - 1.0;\n"
    "    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);\n"
    "    v_flags_ext = hp.flags_and_ext;\n"
    "    v_params = vec3(hp.aux, uintBitsToFloat(hp.aux2), uintBitsToFloat(hp.aux3));\n"
    "    v_bounds = bounds;\n"
    "    v_color0 = color0;\n"
    "    v_pos_uv = vec4(pos, uv);\n"
    "}\n";

static const char *const OKIT_UBER_FRAG_IO_SSBO_SCROLLED =
    "uniform sampler2D u_tex;\n"
    "uniform float u_aa_half_pixel;\n"
    "uniform vec2 u_scroll;\n"
    "flat in uint v_flags_ext;\n"
    "flat in vec3 v_params;\n"
    "flat in vec4 v_bounds;\n"
    "flat in vec4 v_color0;\n"
    "in vec4 v_pos_uv;\n"
    "out vec4 frag_color;\n";

static const char *const OKIT_UBER_FRAG_MAIN_A_SSBO_SCROLLED =
    "void main() {\n"
    "    uint flags = v_flags_ext & 0xFFFu;\n"
    "    uint ext_idx = v_flags_ext >> 12u;\n"
    "    vec2 v_pos = v_pos_uv.xy;\n"
    "    vec2 v_uv = v_pos_uv.zw;\n"
    "    if ((flags & 512u) != 0u) {\n"
    "        vec4 mask = cold_exts[ext_idx - 1u].c[1];\n"
    "        mask.xy += u_scroll;\n"
    "        if (v_pos.x < mask.x || v_pos.x > mask.x + mask.z ||\n"
    "            v_pos.y < mask.y || v_pos.y > mask.y + mask.w) {\n"
    "            discard;\n"
    "        }\n"
    "    }\n"
    "    uint kind = flags & 7u;\n"
    "    if (kind == 0u) {\n"
    "        frag_color = okit_eval_quad(ext_idx, flags, v_pos);\n"
    "        return;\n"
    "    }\n"
    "    if (kind == 1u) {\n"
    "        vec4 sb = cold_exts[ext_idx - 1u].c[2];\n"
    "        sb.xy += u_scroll;\n"
    "        vec4 sr = cold_exts[ext_idx - 1u].c[3];\n"
    "        float blur_radius = v_params.x;\n"
    "        float alpha;\n"
    "        if (blur_radius <= 0.001) {\n"
    "            vec2 shape_half = sb.zw * 0.5;\n"
    "            vec2 shape_center = sb.xy + shape_half;\n"
    "            float d = okit_sd_rounded_box(v_pos - shape_center, shape_half, sr);\n"
    "            alpha = okit_coverage(d, u_aa_half_pixel);\n"
    "        } else {\n"
    "            vec2 shape_half = max(sb.zw, vec2(0.0)) * 0.5;\n"
    "            vec2 shape_center = sb.xy + shape_half;\n"
    "            alpha = okit_blurred_rounded_rect(\n"
    "                v_pos - shape_center, shape_half, max(sr, vec4(0.0)), blur_radius);\n"
    "        }\n"
    "        if ((flags & 8u) != 0u) {\n"
    "            vec4 radii = ((flags & 256u) != 0u) ? cold_exts[ext_idx - 1u].c[0] : vec4(0.0);\n"
    "            alpha = 1.0 - alpha;\n"
    "            vec2 elem_half = v_bounds.zw * 0.5;\n"
    "            vec2 elem_center = v_bounds.xy + elem_half;\n"
    "            float elem_d = okit_sd_rounded_box(v_pos - elem_center, elem_half, radii);\n"
    "            alpha *= okit_coverage(elem_d, u_aa_half_pixel);\n"
    "        }\n"
    "        if (alpha <= 0.002) discard;\n"
    "        frag_color = vec4(v_color0.rgb, v_color0.a * alpha);\n"
    "        return;\n"
    "    }\n";

/* =========================================================================
 * Shader Compilation & Program Linking
 * ========================================================================= */

static GLuint okit_compile_shader_parts(
    const okit_gl_fns *gl,
    GLenum kind,
    const char *const *parts,
    GLsizei count
) {
    GLuint sh = gl->glCreateShader(kind);
    if (sh == 0) {
        return 0;
    }
    gl->glShaderSource(sh, count, parts, NULL);
    gl->glCompileShader(sh);
    GLint ok = 0;
    gl->glGetShaderiv(sh, OKIT_GL_COMPILE_STATUS, &ok);
    if (ok == 0) {
        gl->glDeleteShader(sh);
        return 0;
    }
    return sh;
}

static GLuint okit_link_program(
    const okit_gl_fns *gl,
    const char *const *vert_parts,
    GLsizei vert_count,
    const char *const *frag_parts,
    GLsizei frag_count
) {
    GLuint vs = okit_compile_shader_parts(gl, OKIT_GL_VERTEX_SHADER, vert_parts, vert_count);
    if (vs == 0) {
        return 0;
    }
    GLuint fs = okit_compile_shader_parts(gl, OKIT_GL_FRAGMENT_SHADER, frag_parts, frag_count);
    if (fs == 0) {
        gl->glDeleteShader(vs);
        return 0;
    }
    GLuint prog = gl->glCreateProgram();
    if (prog == 0) {
        gl->glDeleteShader(vs);
        gl->glDeleteShader(fs);
        return 0;
    }
    gl->glAttachShader(prog, vs);
    gl->glAttachShader(prog, fs);
    gl->glLinkProgram(prog);
    gl->glDeleteShader(vs);
    gl->glDeleteShader(fs);
    GLint linked = 0;
    gl->glGetProgramiv(prog, OKIT_GL_LINK_STATUS, &linked);
    if (linked == 0) {
        gl->glDeleteProgram(prog);
        return 0;
    }
    return prog;
}

static GLuint okit_link_compute_program(
    const okit_gl_fns *gl,
    const char *const *parts,
    GLsizei count
) {
    GLuint cs = okit_compile_shader_parts(gl, OKIT_GL_COMPUTE_SHADER, parts, count);
    if (cs == 0u) {
        return 0u;
    }
    GLuint prog = gl->glCreateProgram();
    if (prog == 0u) {
        gl->glDeleteShader(cs);
        return 0u;
    }
    gl->glAttachShader(prog, cs);
    gl->glLinkProgram(prog);
    gl->glDeleteShader(cs);
    GLint linked = 0;
    gl->glGetProgramiv(prog, OKIT_GL_LINK_STATUS, &linked);
    if (linked == 0) {
        gl->glDeleteProgram(prog);
        return 0u;
    }
    return prog;
}

static void okit_bind_path_vertex_layout(const okit_gl_fns *gl, GLuint vbo) {
    GLsizei stride = (GLsizei)(OKIT_PATH_VERTEX_FLOATS * sizeof(float));
    gl->glBindBuffer(OKIT_GL_ARRAY_BUFFER, vbo);
    gl->glEnableVertexAttribArray(0);
    gl->glVertexAttribPointer(0, 2, OKIT_GL_FLOAT, OKIT_GL_FALSE, stride, (const void *)(uintptr_t)(0u));
    gl->glEnableVertexAttribArray(1);
    gl->glVertexAttribPointer(1, 4, OKIT_GL_FLOAT, OKIT_GL_FALSE, stride, (const void *)(uintptr_t)(2u * sizeof(float)));
    gl->glEnableVertexAttribArray(2);
    gl->glVertexAttribPointer(2, 4, OKIT_GL_FLOAT, OKIT_GL_FALSE, stride, (const void *)(uintptr_t)(6u * sizeof(float)));
    gl->glEnableVertexAttribArray(3);
    gl->glVertexAttribPointer(3, 3, OKIT_GL_FLOAT, OKIT_GL_FALSE, stride, (const void *)(uintptr_t)(10u * sizeof(float)));
}

/* =========================================================================
 * Public ABI
 * ========================================================================= */

void okit_pull_abi_layout(okit_abi_info *out) {
    if (out == NULL) {
        return;
    }
    out->abi_version       = OKIT_PULL_ABI_VERSION;
    out->prim_size         = (uint32_t)sizeof(okit_pull_prim);
    out->prim_align        = (uint32_t)_Alignof(okit_pull_prim);
    out->path_vertex_size  = (uint32_t)sizeof(okit_path_vertex);
    out->path_vertex_align = (uint32_t)_Alignof(okit_path_vertex);
    out->path_curve_size   = (uint32_t)sizeof(okit_path_curve);
    out->path_curve_align  = (uint32_t)_Alignof(okit_path_curve);
    out->draw_op_size      = (uint32_t)sizeof(okit_draw_op);
    out->draw_op_align     = (uint32_t)_Alignof(okit_draw_op);
    out->retained_key_size = (uint32_t)sizeof(okit_retained_key);
    out->viewport_size     = (uint32_t)sizeof(okit_viewport);
    out->submit_stats_size = (uint32_t)sizeof(okit_submit_stats);
}

void okit_pull_hotcold_abi_layout(
    uint32_t *hot_size,
    uint32_t *hot_align,
    uint32_t *cold_size,
    uint32_t *cold_align
) {
    if (hot_size != NULL)   *hot_size   = (uint32_t)sizeof(okit_hot_prim);
    if (hot_align != NULL)  *hot_align  = (uint32_t)_Alignof(okit_hot_prim);
    if (cold_size != NULL)  *cold_size  = (uint32_t)sizeof(okit_cold_ext);
    if (cold_align != NULL) *cold_align = (uint32_t)_Alignof(okit_cold_ext);
}

static void okit_ssbo_reclaim_signaled(okit_pull_renderer *r) {
    if (r->gl.glClientWaitSync == NULL || r->gl.glDeleteSync == NULL) {
        return;
    }
    while (r->ssbo_fence_count > 0u) {
        okit_ssbo_fence_entry *e = &r->ssbo_fences[r->ssbo_fence_head];
        GLenum st = r->gl.glClientWaitSync(e->fence, 0u, 0ull);
        if (st == OKIT_GL_TIMEOUT_EXPIRED) {
            break;
        }
        r->gl.glDeleteSync(e->fence);
        e->fence = NULL;
        r->ssbo_fence_head = (r->ssbo_fence_head + 1u) % OKIT_SSBO_MAX_INFLIGHT;
        r->ssbo_fence_count -= 1u;
    }
}

static void okit_ssbo_flush_pending_fence(okit_pull_renderer *r) {
    if (!r->ssbo_pending_has_hot && !r->ssbo_pending_has_cold) {
        return;
    }
    if (r->gl.glFenceSync == NULL || r->gl.glClientWaitSync == NULL || r->gl.glDeleteSync == NULL) {
        r->ssbo_pending_has_hot = false;
        r->ssbo_pending_has_cold = false;
        return;
    }
    if (r->ssbo_fence_count >= 16u) {
        okit_ssbo_reclaim_signaled(r);
    }
    if (r->ssbo_fence_count >= OKIT_SSBO_MAX_INFLIGHT) {
        okit_ssbo_fence_entry *head = &r->ssbo_fences[r->ssbo_fence_head];
        r->gl.glClientWaitSync(head->fence, OKIT_GL_SYNC_FLUSH_COMMANDS_BIT, 1000000000ull);
        r->gl.glDeleteSync(head->fence);
        head->fence = NULL;
        r->ssbo_fence_head = (r->ssbo_fence_head + 1u) % OKIT_SSBO_MAX_INFLIGHT;
        r->ssbo_fence_count -= 1u;
    }
    uint32_t tail = (r->ssbo_fence_head + r->ssbo_fence_count) % OKIT_SSBO_MAX_INFLIGHT;
    okit_ssbo_fence_entry *e = &r->ssbo_fences[tail];
    e->hot_start  = r->ssbo_pending_has_hot ? r->ssbo_pending_hot_start : 0u;
    e->hot_end    = r->ssbo_pending_has_hot ? r->ssbo_pending_hot_end   : 0u;
    e->cold_start = r->ssbo_pending_has_cold ? r->ssbo_pending_cold_start : 0u;
    e->cold_end   = r->ssbo_pending_has_cold ? r->ssbo_pending_cold_end   : 0u;
    e->fence      = r->gl.glFenceSync(OKIT_GL_SYNC_GPU_COMMANDS_COMPLETE, 0u);
    r->ssbo_fence_count += 1u;
    r->ssbo_pending_has_hot = false;
    r->ssbo_pending_has_cold = false;
}

static void okit_ssbo_wait_all_fences(okit_pull_renderer *r) {
    okit_ssbo_flush_pending_fence(r);
    if (r->gl.glClientWaitSync == NULL || r->gl.glDeleteSync == NULL) {
        r->ssbo_fence_count = 0u;
        r->ssbo_fence_head = 0u;
        return;
    }
    while (r->ssbo_fence_count > 0u) {
        okit_ssbo_fence_entry *e = &r->ssbo_fences[r->ssbo_fence_head];
        if (e->fence != NULL) {
            GLenum st = r->gl.glClientWaitSync(e->fence, 0u, 0ull);
            if (st == OKIT_GL_TIMEOUT_EXPIRED) {
                r->gl.glClientWaitSync(e->fence, OKIT_GL_SYNC_FLUSH_COMMANDS_BIT, 1000000000ull);
            }
            r->gl.glDeleteSync(e->fence);
            e->fence = NULL;
        }
        r->ssbo_fence_head = (r->ssbo_fence_head + 1u) % OKIT_SSBO_MAX_INFLIGHT;
        r->ssbo_fence_count -= 1u;
    }
}

static void okit_ssbo_wait_range(okit_pull_renderer *r, bool is_cold, size_t start, size_t end) {
    if (start >= end) {
        return;
    }
    if (is_cold ? (r->ssbo_pending_has_cold && start < r->ssbo_pending_cold_end && r->ssbo_pending_cold_start < end)
                : (r->ssbo_pending_has_hot  && start < r->ssbo_pending_hot_end  && r->ssbo_pending_hot_start  < end)) {
        okit_ssbo_flush_pending_fence(r);
    }
    if (r->ssbo_fence_count == 0u) {
        return;
    }
    /* Fast check: only poll/reclaim GLsync handles if a live fence actually overlaps [start, end). */
    bool first_check = true;
    while (r->ssbo_fence_count > 0u) {
        bool any_overlap = false;
        for (uint32_t k = 0u; k < r->ssbo_fence_count; ++k) {
            uint32_t idx = (r->ssbo_fence_head + k) % OKIT_SSBO_MAX_INFLIGHT;
            const okit_ssbo_fence_entry *e = &r->ssbo_fences[idx];
            size_t e0 = is_cold ? e->cold_start : e->hot_start;
            size_t e1 = is_cold ? e->cold_end   : e->hot_end;
            if (start < e1 && e0 < end) {
                any_overlap = true;
                break;
            }
        }
        if (!any_overlap) {
            break;
        }
        if (first_check) {
            first_check = false;
            okit_ssbo_reclaim_signaled(r);
            continue;
        }
        okit_ssbo_fence_entry *head = &r->ssbo_fences[r->ssbo_fence_head];
        GLenum st = r->gl.glClientWaitSync(head->fence, 0u, 0ull);
        if (st == OKIT_GL_TIMEOUT_EXPIRED) {
            r->gl.glClientWaitSync(head->fence, OKIT_GL_SYNC_FLUSH_COMMANDS_BIT, 1000000000ull);
        }
        r->gl.glDeleteSync(head->fence);
        head->fence = NULL;
        r->ssbo_fence_head = (r->ssbo_fence_head + 1u) % OKIT_SSBO_MAX_INFLIGHT;
        r->ssbo_fence_count -= 1u;
    }
}

static void okit_ssbo_push_active_fence(okit_pull_renderer *r) {
    if (!r->ssbo_active_needs_fence || r->ssbo_active_is_diff) {
        r->ssbo_active_needs_fence = false;
        return;
    }
    r->ssbo_active_needs_fence = false;
    if (r->gl.glFenceSync == NULL || r->gl.glClientWaitSync == NULL || r->gl.glDeleteSync == NULL) {
        return;
    }
    size_t align = r->ssbo_align < 256u ? 256u : r->ssbo_align;
    size_t h0 = r->ssbo_active_hot_off;
    size_t h1 = h0 + okit_align_up(r->ssbo_active_hot_count * sizeof(okit_hot_prim), align);
    bool has_cold = (r->ssbo_active_cold_count > 0u);
    size_t c0 = r->ssbo_active_cold_off;
    size_t c1 = has_cold
        ? (c0 + okit_align_up(r->ssbo_active_cold_count * sizeof(okit_cold_ext), align))
        : c0;

    /* Flush prior pending range if this draw wrapped back before pending_start. */
    if ((r->ssbo_pending_has_hot && h0 < r->ssbo_pending_hot_end) ||
        (has_cold && r->ssbo_pending_has_cold && c0 < r->ssbo_pending_cold_end)) {
        okit_ssbo_flush_pending_fence(r);
    }

    if (!r->ssbo_pending_has_hot) {
        r->ssbo_pending_has_hot = true;
        r->ssbo_pending_hot_start = h0;
        r->ssbo_pending_hot_end = h1;
    } else {
        if (h0 < r->ssbo_pending_hot_start) r->ssbo_pending_hot_start = h0;
        if (h1 > r->ssbo_pending_hot_end)   r->ssbo_pending_hot_end   = h1;
    }
    if (has_cold) {
        if (!r->ssbo_pending_has_cold) {
            r->ssbo_pending_has_cold = true;
            r->ssbo_pending_cold_start = c0;
            r->ssbo_pending_cold_end = c1;
        } else {
            if (c0 < r->ssbo_pending_cold_start) r->ssbo_pending_cold_start = c0;
            if (c1 > r->ssbo_pending_cold_end)   r->ssbo_pending_cold_end   = c1;
        }
    }

    size_t hot_thresh  = r->ssbo_hot_buf_bytes  >> 3u;
    size_t cold_thresh = r->ssbo_cold_buf_bytes >> 2u;
    bool flush_now = (r->ssbo_pending_has_hot && (r->ssbo_pending_hot_end - r->ssbo_pending_hot_start) >= hot_thresh)
        || (r->ssbo_pending_has_cold && (r->ssbo_pending_cold_end - r->ssbo_pending_cold_start) >= cold_thresh)
        || (r->ssbo_hot_write_off == 0u);
    if (flush_now) {
        okit_ssbo_flush_pending_fence(r);
    }
}

static void okit_invalidate_gl_state_internal(okit_pull_renderer *r) {
    r->cached_prog = 0u;
    r->cached_vao = 0u;
    r->cached_active_tex = 0u;
    r->cached_tex0 = 0u;
    r->cached_tex1 = 0u;
    r->cached_indirect_buf = 0u;
    for (size_t i = 0u; i < 7u; ++i) {
        r->cached_ssbo_buf[i] = 0u;
        r->cached_ssbo_off[i] = 0;
        r->cached_ssbo_len[i] = 0;
    }
}

void okit_pull_set_gl_state_owned(okit_pull_renderer *r, bool owned) {
    if (r == NULL) {
        return;
    }
    r->gl_state_owned = owned && r->shared_gl_context;
    okit_invalidate_gl_state_internal(r);
}

void okit_pull_invalidate_gl_state(okit_pull_renderer *r) {
    if (r == NULL) {
        return;
    }
    okit_invalidate_gl_state_internal(r);
}

static inline void okit_gl_use_program(okit_pull_renderer *r, GLuint prog) {
    if (r->gl_state_owned && r->cached_prog == prog) {
        return;
    }
    r->gl.glUseProgram(prog);
    r->cached_prog = prog;
}

static inline void okit_gl_bind_vao(okit_pull_renderer *r, GLuint vao) {
    if (r->gl_state_owned && r->cached_vao == vao) {
        return;
    }
    r->gl.glBindVertexArray(vao);
    r->cached_vao = vao;
}

static inline void okit_gl_bind_tex(okit_pull_renderer *r, GLenum unit, GLuint tex) {
    GLuint *slot = (unit == OKIT_GL_TEXTURE1) ? &r->cached_tex1 : &r->cached_tex0;
    if (r->gl_state_owned && *slot == tex) {
        return;
    }
    if (!r->gl_state_owned || r->cached_active_tex != unit) {
        r->gl.glActiveTexture(unit);
        r->cached_active_tex = unit;
    }
    r->gl.glBindTexture(OKIT_GL_TEXTURE_2D, tex);
    *slot = tex;
}

static inline void okit_gl_bind_ssbo_range(
    okit_pull_renderer *r,
    GLuint idx,
    GLuint buf,
    GLintptr off,
    GLsizeiptr len
) {
    if (r->gl_state_owned &&
        r->cached_ssbo_buf[idx] == buf &&
        r->cached_ssbo_off[idx] == off &&
        r->cached_ssbo_len[idx] == len) {
        return;
    }
    r->gl.glBindBufferRange(OKIT_GL_SHADER_STORAGE_BUFFER, idx, buf, off, len);
    r->cached_ssbo_buf[idx] = buf;
    r->cached_ssbo_off[idx] = off;
    r->cached_ssbo_len[idx] = len;
}

static inline void okit_gl_bind_ssbo_base(okit_pull_renderer *r, GLuint idx, GLuint buf) {
    if (r->gl_state_owned &&
        r->cached_ssbo_buf[idx] == buf &&
        r->cached_ssbo_off[idx] == 0 &&
        r->cached_ssbo_len[idx] == 0) {
        return;
    }
    r->gl.glBindBufferBase(OKIT_GL_SHADER_STORAGE_BUFFER, idx, buf);
    r->cached_ssbo_buf[idx] = buf;
    r->cached_ssbo_off[idx] = 0;
    r->cached_ssbo_len[idx] = 0;
}

static inline void okit_gl_bind_indirect(okit_pull_renderer *r, GLuint buf) {
    if (r->gl_state_owned && r->cached_indirect_buf == buf) {
        return;
    }
    r->gl.glBindBuffer(OKIT_GL_DRAW_INDIRECT_BUFFER, buf);
    r->cached_indirect_buf = buf;
}

static void okit_ssbo_release_buf(okit_pull_renderer *r, GLuint *buf, uint8_t **map) {
    if (*buf != 0u) {
        if (*map != NULL && r->gl.glUnmapBuffer != NULL) {
            r->gl.glBindBuffer(OKIT_GL_SHADER_STORAGE_BUFFER, *buf);
            r->gl.glUnmapBuffer(OKIT_GL_SHADER_STORAGE_BUFFER);
            r->gl.glBindBuffer(OKIT_GL_SHADER_STORAGE_BUFFER, 0u);
        }
        r->gl.glDeleteBuffers(1, buf);
        *buf = 0u;
        *map = NULL;
        okit_invalidate_gl_state_internal(r);
    }
}

static void okit_ssbo_destroy_buffers(okit_pull_renderer *r) {
    okit_ssbo_wait_all_fences(r);
    okit_ssbo_release_buf(r, &r->ssbo_hot, &r->map_hot);
    okit_ssbo_release_buf(r, &r->ssbo_cold, &r->map_cold);
    if (r->ssbo_diff_hot != 0u) {
        r->gl.glDeleteBuffers(1, &r->ssbo_diff_hot);
        r->ssbo_diff_hot = 0u;
    }
    if (r->ssbo_diff_cold != 0u) {
        r->gl.glDeleteBuffers(1, &r->ssbo_diff_cold);
        r->ssbo_diff_cold = 0u;
    }
    if (r->curve_ssbo != 0u) {
        r->gl.glDeleteBuffers(1, &r->curve_ssbo);
        r->curve_ssbo = 0u;
    }
    r->curve_ssbo_cap_bytes = 0u;
    r->uploaded_curve_count = 0u;
    r->ssbo_diff_hot_cap = 0u;
    r->ssbo_diff_cold_cap = 0u;
    r->ssbo_active_is_diff = false;
}

static bool okit_ssbo_alloc_buf(
    okit_pull_renderer *r,
    GLuint *buf_out,
    uint8_t **map_out,
    size_t total_bytes,
    size_t *out_bytes
) {
    size_t align = r->ssbo_align < 256u ? 256u : r->ssbo_align;
    total_bytes = okit_align_up(total_bytes, align);
    GLbitfield pflags = OKIT_GL_MAP_WRITE_BIT | OKIT_GL_MAP_PERSISTENT_BIT | OKIT_GL_MAP_COHERENT_BIT;

    GLuint buf = 0u;
    r->gl.glGenBuffers(1, &buf);
    if (buf == 0u) {
        return false;
    }
    r->gl.glBindBuffer(OKIT_GL_SHADER_STORAGE_BUFFER, buf);
    r->gl.glBufferStorage(OKIT_GL_SHADER_STORAGE_BUFFER, (GLsizeiptr)total_bytes, NULL, pflags);
    void *mapped = r->gl.glMapBufferRange(OKIT_GL_SHADER_STORAGE_BUFFER, 0, (GLsizeiptr)total_bytes, pflags);
    r->gl.glBindBuffer(OKIT_GL_SHADER_STORAGE_BUFFER, 0u);
    if (mapped == NULL) {
        r->gl.glDeleteBuffers(1, &buf);
        return false;
    }
    *buf_out = buf;
    *map_out = (uint8_t *)mapped;
    *out_bytes = total_bytes;
    return true;
}

static bool okit_ensure_prog_uber(okit_pull_renderer *r) {
    if (r->prog_uber.program != 0u) {
        return true;
    }
    const char *hdr = r->is_gles ? OKIT_GLSL_HEADER_GLES : OKIT_GLSL_HEADER_CORE;
    const char *uber_vs_parts[] = { hdr, OKIT_GLSL_UNIT_CORNER, OKIT_GLSL_PULL_HELPER, OKIT_UBER_VERT };
    const char *uber_fs_parts[] = {
        hdr,
        OKIT_GLSL_PULL_HELPER,
        OKIT_GLSL_SDF_HELPERS,
        OKIT_GLSL_BG_PART1,
        OKIT_GLSL_BG_PART2,
        OKIT_UBER_FRAG_IO_TEX,
        OKIT_UBER_FRAG_MATH,
        OKIT_UBER_FRAG_QUAD1,
        OKIT_UBER_FRAG_QUAD2,
        OKIT_UBER_FRAG_QUAD3,
        OKIT_UBER_FRAG_MAIN_A,
        OKIT_UBER_FRAG_MAIN_B
    };
    r->prog_uber.program = okit_link_program(&r->gl, uber_vs_parts, 4, uber_fs_parts, 12);
    if (r->prog_uber.program == 0u) {
        return false;
    }
    r->prog_uber.u_viewport      = r->gl.glGetUniformLocation(r->prog_uber.program, "u_viewport");
    r->prog_uber.u_aa_half_pixel = r->gl.glGetUniformLocation(r->prog_uber.program, "u_aa_half_pixel");
    r->prog_uber.u_base_prim     = r->gl.glGetUniformLocation(r->prog_uber.program, "u_base_prim");
    r->gl.glUseProgram(r->prog_uber.program);
    {
        GLint u_prim = r->gl.glGetUniformLocation(r->prog_uber.program, "u_prim_data");
        GLint u_tex  = r->gl.glGetUniformLocation(r->prog_uber.program, "u_tex");
        if (u_prim >= 0) r->gl.glUniform1i(u_prim, 0);
        if (u_tex >= 0)  r->gl.glUniform1i(u_tex, 1);
    }
    r->gl.glUseProgram(0u);
    r->cached_prog = 0u;
    return true;
}

static bool okit_ensure_prog_path_tile(okit_pull_renderer *r) {
    if (r->prog_path_tile.program != 0u) {
        return true;
    }
    const char *hdr = r->is_gles ? OKIT_GLSL_HEADER_GLES : OKIT_GLSL_HEADER_CORE;
    const char *pt_vs_parts[] = { hdr, OKIT_GLSL_UNIT_CORNER, OKIT_GLSL_PULL_HELPER, OKIT_PATH_TILE_VERT };
    const char *pt_fs_parts[] = {
        hdr,
        OKIT_GLSL_PULL_HELPER,
        OKIT_GLSL_BG_PART1,
        OKIT_GLSL_BG_PART2,
        OKIT_PATH_TILE_FRAG_IO_TEX,
        OKIT_PATH_TILE_FRAG_MATH,
        OKIT_PATH_TILE_FRAG_B
    };
    r->prog_path_tile.program = okit_link_program(&r->gl, pt_vs_parts, 4, pt_fs_parts, 7);
    if (r->prog_path_tile.program == 0u) {
        return false;
    }
    r->prog_path_tile.u_viewport      = r->gl.glGetUniformLocation(r->prog_path_tile.program, "u_viewport");
    r->prog_path_tile.u_aa_half_pixel = -1;
    r->prog_path_tile.u_base_prim     = r->gl.glGetUniformLocation(r->prog_path_tile.program, "u_base_prim");
    r->gl.glUseProgram(r->prog_path_tile.program);
    {
        GLint u_prim  = r->gl.glGetUniformLocation(r->prog_path_tile.program, "u_prim_data");
        GLint u_curve = r->gl.glGetUniformLocation(r->prog_path_tile.program, "u_curve_tex");
        if (u_prim >= 0)  r->gl.glUniform1i(u_prim, 0);
        if (u_curve >= 0) r->gl.glUniform1i(u_curve, 1);
    }
    r->gl.glUseProgram(0u);
    r->cached_prog = 0u;
    return true;
}

static bool okit_ensure_prog_path_tile_ssbo(okit_pull_renderer *r) {
    if (r->prog_path_tile_ssbo.program != 0u) {
        return true;
    }
    const char *pt_vs_parts[] = {
        OKIT_GLSL_HEADER_430,
        OKIT_GLSL_UNIT_CORNER,
        OKIT_GLSL_SSBO_DECLS,
        OKIT_PATH_TILE_VERT_SSBO
    };
    const char *pt_fs_parts[] = {
        OKIT_GLSL_HEADER_430,
        OKIT_GLSL_SSBO_DECLS,
        OKIT_GLSL_CURVE_SSBO_DECL,
        OKIT_GLSL_BG_PART1,
        OKIT_GLSL_BG_PART2,
        OKIT_PATH_TILE_FRAG_IO_SSBO,
        OKIT_PATH_TILE_FRAG_MATH_CSSBO,
        OKIT_PATH_TILE_FRAG_B_SSBO
    };
    r->prog_path_tile_ssbo.program = okit_link_program(&r->gl, pt_vs_parts, 4, pt_fs_parts, 8);
    if (r->prog_path_tile_ssbo.program == 0u) {
        return false;
    }
    r->prog_path_tile_ssbo.u_viewport      = r->gl.glGetUniformLocation(r->prog_path_tile_ssbo.program, "u_viewport");
    r->prog_path_tile_ssbo.u_aa_half_pixel = -1;
    r->prog_path_tile_ssbo.u_base_prim     = r->gl.glGetUniformLocation(r->prog_path_tile_ssbo.program, "u_base_prim");
    return true;
}

static bool okit_ensure_prog_path(okit_pull_renderer *r) {
    if (r->prog_path.program != 0u) {
        return true;
    }
    const char *hdr = r->is_gles ? OKIT_GLSL_HEADER_GLES : OKIT_GLSL_HEADER_CORE;
    const char *path_vs_parts[] = { hdr, OKIT_PATH_VERT };
    const char *path_fs_parts[] = { hdr, OKIT_PATH_FRAG };
    r->prog_path.program = okit_link_program(&r->gl, path_vs_parts, 2, path_fs_parts, 2);
    if (r->prog_path.program == 0u) {
        return false;
    }
    r->prog_path.u_viewport      = r->gl.glGetUniformLocation(r->prog_path.program, "u_viewport");
    r->prog_path.u_aa_half_pixel = r->gl.glGetUniformLocation(r->prog_path.program, "u_aa_half_pixel");
    r->prog_path.u_base_prim     = -1;
    return true;
}

static void okit_ensure_prim_tex(okit_pull_renderer *r) {
    if (r->prim_tex != 0u) {
        return;
    }
    r->gl.glActiveTexture(OKIT_GL_TEXTURE0);
    r->gl.glGenTextures(1, &r->prim_tex);
    r->gl.glBindTexture(OKIT_GL_TEXTURE_2D, r->prim_tex);
    r->gl.glTexParameteri(OKIT_GL_TEXTURE_2D, OKIT_GL_TEXTURE_MIN_FILTER, OKIT_GL_NEAREST);
    r->gl.glTexParameteri(OKIT_GL_TEXTURE_2D, OKIT_GL_TEXTURE_MAG_FILTER, OKIT_GL_NEAREST);
    r->gl.glTexParameteri(OKIT_GL_TEXTURE_2D, OKIT_GL_TEXTURE_WRAP_S, OKIT_GL_CLAMP_TO_EDGE);
    r->gl.glTexParameteri(OKIT_GL_TEXTURE_2D, OKIT_GL_TEXTURE_WRAP_T, OKIT_GL_CLAMP_TO_EDGE);
    r->gl.glBindTexture(OKIT_GL_TEXTURE_2D, 0u);
    r->cached_active_tex = OKIT_GL_TEXTURE0;
    r->cached_tex0 = 0u;
}

static void okit_ensure_curve_tex(okit_pull_renderer *r) {
    if (r->curve_tex != 0u) {
        return;
    }
    r->gl.glActiveTexture(OKIT_GL_TEXTURE0);
    r->gl.glGenTextures(1, &r->curve_tex);
    r->gl.glBindTexture(OKIT_GL_TEXTURE_2D, r->curve_tex);
    r->gl.glTexParameteri(OKIT_GL_TEXTURE_2D, OKIT_GL_TEXTURE_MIN_FILTER, OKIT_GL_NEAREST);
    r->gl.glTexParameteri(OKIT_GL_TEXTURE_2D, OKIT_GL_TEXTURE_MAG_FILTER, OKIT_GL_NEAREST);
    r->gl.glTexParameteri(OKIT_GL_TEXTURE_2D, OKIT_GL_TEXTURE_WRAP_S, OKIT_GL_CLAMP_TO_EDGE);
    r->gl.glTexParameteri(OKIT_GL_TEXTURE_2D, OKIT_GL_TEXTURE_WRAP_T, OKIT_GL_CLAMP_TO_EDGE);
    r->gl.glBindTexture(OKIT_GL_TEXTURE_2D, 0u);
    r->cached_active_tex = OKIT_GL_TEXTURE0;
    r->cached_tex0 = 0u;
}

static void okit_ensure_path_vbo(okit_pull_renderer *r) {
    if (r->path_vbo != 0u) {
        return;
    }
    r->gl.glGenBuffers(1, &r->path_vbo);
    if (r->shared_gl_context && r->path_vao == 0u && r->path_vbo != 0u) {
        r->gl.glGenVertexArrays(1, &r->path_vao);
        r->gl.glBindVertexArray(r->path_vao);
        okit_bind_path_vertex_layout(&r->gl, r->path_vbo);
        r->gl.glBindVertexArray(0u);
    }
}

static void okit_try_init_ssbo(
    okit_pull_renderer *r,
    okit_gl_get_proc_fn get_proc,
    void *user_data,
    bool is_gles
) {
    if (is_gles) {
        return;
    }
    bool has_procs = true;
    has_procs = has_procs && okit_load_proc(&r->gl.glGetIntegerv,     get_proc, user_data, "glGetIntegerv");
    has_procs = has_procs && okit_load_proc(&r->gl.glBindBufferRange, get_proc, user_data, "glBindBufferRange");
    has_procs = has_procs && okit_load_proc(&r->gl.glBufferStorage,   get_proc, user_data, "glBufferStorage");
    has_procs = has_procs && okit_load_proc(&r->gl.glMapBufferRange,  get_proc, user_data, "glMapBufferRange");
    has_procs = has_procs && okit_load_proc(&r->gl.glUnmapBuffer,     get_proc, user_data, "glUnmapBuffer");
    has_procs = has_procs && okit_load_proc(&r->gl.glFenceSync,       get_proc, user_data, "glFenceSync");
    has_procs = has_procs && okit_load_proc(&r->gl.glClientWaitSync,  get_proc, user_data, "glClientWaitSync");
    has_procs = has_procs && okit_load_proc(&r->gl.glDeleteSync,      get_proc, user_data, "glDeleteSync");
    (void)okit_load_proc(&r->gl.glGetError, get_proc, user_data, "glGetError");
    (void)okit_load_proc(&r->gl.glCopyBufferSubData, get_proc, user_data, "glCopyBufferSubData");
    if (!has_procs) {
        return;
    }

    GLint maj = 0, min = 0;
    r->gl.glGetIntegerv(OKIT_GL_MAJOR_VERSION, &maj);
    r->gl.glGetIntegerv(OKIT_GL_MINOR_VERSION, &min);
    if (maj < 4 || (maj == 4 && min < 4)) {
        return;
    }

    GLint ssbo_align_i = 256;
    r->gl.glGetIntegerv(OKIT_GL_SHADER_STORAGE_BUFFER_OFFSET_ALIGN, &ssbo_align_i);
    r->ssbo_align = (ssbo_align_i > 0) ? (size_t)ssbo_align_i : 256u;

    const char *uber_vs_parts[] = {
        OKIT_GLSL_HEADER_430,
        OKIT_GLSL_UNIT_CORNER,
        OKIT_GLSL_SSBO_DECLS,
        OKIT_UBER_VERT_SSBO
    };
    const char *uber_fs_parts[] = {
        OKIT_GLSL_HEADER_430,
        OKIT_GLSL_SSBO_DECLS,
        OKIT_GLSL_SDF_HELPERS,
        OKIT_GLSL_BG_PART1,
        OKIT_GLSL_BG_PART2,
        OKIT_UBER_FRAG_IO_SSBO,
        OKIT_UBER_FRAG_MATH,
        OKIT_UBER_FRAG_QUAD1_SSBO,
        OKIT_UBER_FRAG_QUAD2,
        OKIT_UBER_FRAG_QUAD3,
        OKIT_UBER_FRAG_MAIN_A_SSBO,
        OKIT_UBER_FRAG_MAIN_B_SSBO
    };
    r->prog_uber_ssbo.program = okit_link_program(&r->gl, uber_vs_parts, 4, uber_fs_parts, 12);
    if (r->prog_uber_ssbo.program == 0u) {
        return;
    }
    r->prog_uber_ssbo.u_viewport      = r->gl.glGetUniformLocation(r->prog_uber_ssbo.program, "u_viewport");
    r->prog_uber_ssbo.u_aa_half_pixel = r->gl.glGetUniformLocation(r->prog_uber_ssbo.program, "u_aa_half_pixel");
    r->prog_uber_ssbo.u_base_prim     = r->gl.glGetUniformLocation(r->prog_uber_ssbo.program, "u_base_prim");
    r->gl.glUseProgram(r->prog_uber_ssbo.program);
    {
        GLint u_tex = r->gl.glGetUniformLocation(r->prog_uber_ssbo.program, "u_tex");
        if (u_tex >= 0) r->gl.glUniform1i(u_tex, 1);
    }
    r->gl.glUseProgram(0);

    if (!okit_ssbo_alloc_buf(r, &r->ssbo_hot, &r->map_hot, OKIT_INITIAL_HOT_BUF_BYTES, &r->ssbo_hot_buf_bytes) ||
        !okit_ssbo_alloc_buf(r, &r->ssbo_cold, &r->map_cold, OKIT_INITIAL_COLD_BUF_BYTES, &r->ssbo_cold_buf_bytes)) {
        okit_ssbo_destroy_buffers(r);
        r->gl.glDeleteProgram(r->prog_uber_ssbo.program);
        r->prog_uber_ssbo.program = 0u;
        return;
    }

    r->ssbo_hot_write_off = 0u;
    r->ssbo_cold_write_off = 0u;
    r->use_ssbo = true;
}

static void okit_destroy_gpu_cull_gl(okit_pull_renderer *r) {
    if (r->prog_cull_single != 0u)                r->gl.glDeleteProgram(r->prog_cull_single);
    if (r->prog_cull_count != 0u)                 r->gl.glDeleteProgram(r->prog_cull_count);
    if (r->prog_cull_prefix != 0u)                r->gl.glDeleteProgram(r->prog_cull_prefix);
    if (r->prog_cull_scatter != 0u)               r->gl.glDeleteProgram(r->prog_cull_scatter);
    if (r->prog_uber_ssbo_indirect.program != 0u) r->gl.glDeleteProgram(r->prog_uber_ssbo_indirect.program);
    if (r->ssbo_cull_masks != 0u)                 r->gl.glDeleteBuffers(1, &r->ssbo_cull_masks);
    if (r->ssbo_cull_counts != 0u)                r->gl.glDeleteBuffers(1, &r->ssbo_cull_counts);
    if (r->ssbo_cull_offsets != 0u)               r->gl.glDeleteBuffers(1, &r->ssbo_cull_offsets);
    if (r->ssbo_cull_indirect != 0u)              r->gl.glDeleteBuffers(1, &r->ssbo_cull_indirect);
    if (r->ssbo_cull_vis_idx != 0u)               r->gl.glDeleteBuffers(1, &r->ssbo_cull_vis_idx);
    if (r->ssbo_retained_hot != 0u)               r->gl.glDeleteBuffers(1, &r->ssbo_retained_hot);
    if (r->ssbo_retained_cold != 0u)              r->gl.glDeleteBuffers(1, &r->ssbo_retained_cold);
    r->prog_cull_single = 0u;
    r->prog_cull_count = 0u;
    r->prog_cull_prefix = 0u;
    r->prog_cull_scatter = 0u;
    r->prog_uber_ssbo_indirect.program = 0u;
    r->ssbo_cull_masks = 0u;
    r->ssbo_cull_counts = 0u;
    r->ssbo_cull_offsets = 0u;
    r->ssbo_cull_indirect = 0u;
    r->ssbo_cull_vis_idx = 0u;
    r->ssbo_retained_hot = 0u;
    r->ssbo_retained_cold = 0u;
    r->has_gpu_cull = false;
    r->gpu_cull_ready = false;
    r->has_gpu_retained = false;
}

static bool okit_ensure_gpu_cull_ready(okit_pull_renderer *r) {
    if (!r->has_gpu_cull) {
        return false;
    }
    if (r->gpu_cull_ready) {
        return true;
    }

    bool use_sg = false;
    if (r->gl.glGetIntegerv != NULL) {
        GLint sg_size = 0, sg_stages = 0, sg_feats = 0;
        r->gl.glGetIntegerv(OKIT_GL_SUBGROUP_SIZE_KHR, &sg_size);
        r->gl.glGetIntegerv(OKIT_GL_SUBGROUP_SUPPORTED_STAGES_KHR, &sg_stages);
        r->gl.glGetIntegerv(OKIT_GL_SUBGROUP_SUPPORTED_FEATURES_KHR, &sg_feats);
        const GLint want_feats = (GLint)(OKIT_GL_SUBGROUP_FEATURE_BASIC_BIT_KHR
            | OKIT_GL_SUBGROUP_FEATURE_ARITH_BIT_KHR
            | OKIT_GL_SUBGROUP_FEATURE_BALLOT_BIT_KHR);
        use_sg = (sg_size == 32)
            && ((sg_stages & (GLint)OKIT_GL_COMPUTE_SHADER_BIT) != 0)
            && ((sg_feats & want_feats) == want_feats);
    }

    if (use_sg) {
        const char *sgl_parts[] = { OKIT_GLSL_HEADER_430_SG, OKIT_GLSL_SSBO_DECLS, OKIT_GLSL_CULL_VIS_FN, OKIT_GLSL_CULL_SINGLE_COMP_SG };
        const char *cnt_parts[] = { OKIT_GLSL_HEADER_430_SG, OKIT_GLSL_SSBO_DECLS, OKIT_GLSL_CULL_VIS_FN, OKIT_GLSL_CULL_COUNT_COMP_SG };
        const char *pre_parts[] = { OKIT_GLSL_HEADER_430_SG, OKIT_GLSL_CULL_PREFIX_COMP_SG };
        const char *sct_parts[] = { OKIT_GLSL_HEADER_430_SG, OKIT_GLSL_CULL_SCATTER_COMP_SG };
        r->prog_cull_single  = okit_link_compute_program(&r->gl, sgl_parts, 4);
        r->prog_cull_count   = okit_link_compute_program(&r->gl, cnt_parts, 4);
        r->prog_cull_prefix  = okit_link_compute_program(&r->gl, pre_parts, 2);
        r->prog_cull_scatter = okit_link_compute_program(&r->gl, sct_parts, 2);
        if (r->prog_cull_count == 0u || r->prog_cull_prefix == 0u || r->prog_cull_scatter == 0u) {
            if (r->prog_cull_single != 0u)  { r->gl.glDeleteProgram(r->prog_cull_single);  r->prog_cull_single = 0u; }
            if (r->prog_cull_count != 0u)   { r->gl.glDeleteProgram(r->prog_cull_count);   r->prog_cull_count = 0u; }
            if (r->prog_cull_prefix != 0u)  { r->gl.glDeleteProgram(r->prog_cull_prefix);  r->prog_cull_prefix = 0u; }
            if (r->prog_cull_scatter != 0u) { r->gl.glDeleteProgram(r->prog_cull_scatter); r->prog_cull_scatter = 0u; }
            use_sg = false;
        }
    }
    if (!use_sg) {
        const char *cnt_parts[] = { OKIT_GLSL_HEADER_430, OKIT_GLSL_SSBO_DECLS, OKIT_GLSL_CULL_COUNT_COMP };
        const char *pre_parts[] = { OKIT_GLSL_HEADER_430, OKIT_GLSL_CULL_PREFIX_COMP };
        const char *sct_parts[] = { OKIT_GLSL_HEADER_430, OKIT_GLSL_CULL_SCATTER_COMP };
        r->prog_cull_count   = okit_link_compute_program(&r->gl, cnt_parts, 3);
        r->prog_cull_prefix  = okit_link_compute_program(&r->gl, pre_parts, 2);
        r->prog_cull_scatter = okit_link_compute_program(&r->gl, sct_parts, 2);
    }

    const char *ind_vs_parts[] = {
        OKIT_GLSL_HEADER_430,
        OKIT_GLSL_UNIT_CORNER,
        OKIT_GLSL_SSBO_DECLS,
        OKIT_UBER_VERT_SSBO_INDIRECT
    };
    const char *ind_fs_parts[] = {
        OKIT_GLSL_HEADER_430,
        OKIT_GLSL_SSBO_DECLS,
        OKIT_GLSL_SDF_HELPERS,
        OKIT_GLSL_BG_PART1,
        OKIT_GLSL_BG_PART2,
        OKIT_UBER_FRAG_IO_SSBO_SCROLLED,
        OKIT_UBER_FRAG_MATH,
        OKIT_UBER_FRAG_QUAD1_SSBO,
        OKIT_UBER_FRAG_QUAD2,
        OKIT_UBER_FRAG_QUAD3,
        OKIT_UBER_FRAG_MAIN_A_SSBO_SCROLLED,
        OKIT_UBER_FRAG_MAIN_B_SSBO
    };
    r->prog_uber_ssbo_indirect.program = okit_link_program(&r->gl, ind_vs_parts, 4, ind_fs_parts, 12);

    if (r->prog_cull_count == 0u || r->prog_cull_prefix == 0u ||
        r->prog_cull_scatter == 0u || r->prog_uber_ssbo_indirect.program == 0u) {
        okit_destroy_gpu_cull_gl(r);
        return false;
    }

    if (r->prog_cull_single != 0u) {
        r->u_sgl_base   = r->gl.glGetUniformLocation(r->prog_cull_single, "u_base_prim");
        r->u_sgl_count  = r->gl.glGetUniformLocation(r->prog_cull_single, "u_prim_count");
        r->u_sgl_vp     = r->gl.glGetUniformLocation(r->prog_cull_single, "u_viewport");
        r->u_sgl_scroll = r->gl.glGetUniformLocation(r->prog_cull_single, "u_scroll");
        r->u_sgl_pad    = r->gl.glGetUniformLocation(r->prog_cull_single, "u_aa_pad");
    }
    r->u_cnt_base   = r->gl.glGetUniformLocation(r->prog_cull_count, "u_base_prim");
    r->u_cnt_count  = r->gl.glGetUniformLocation(r->prog_cull_count, "u_prim_count");
    r->u_cnt_vp     = r->gl.glGetUniformLocation(r->prog_cull_count, "u_viewport");
    r->u_cnt_scroll = r->gl.glGetUniformLocation(r->prog_cull_count, "u_scroll");
    r->u_cnt_pad    = r->gl.glGetUniformLocation(r->prog_cull_count, "u_aa_pad");
    r->u_pre_wgs    = r->gl.glGetUniformLocation(r->prog_cull_prefix, "u_num_wgs");
    r->u_sct_base   = r->gl.glGetUniformLocation(r->prog_cull_scatter, "u_base_prim");
    r->u_sct_count  = r->gl.glGetUniformLocation(r->prog_cull_scatter, "u_prim_count");

    r->prog_uber_ssbo_indirect.u_viewport      = r->gl.glGetUniformLocation(r->prog_uber_ssbo_indirect.program, "u_viewport");
    r->prog_uber_ssbo_indirect.u_aa_half_pixel = r->gl.glGetUniformLocation(r->prog_uber_ssbo_indirect.program, "u_aa_half_pixel");
    r->prog_uber_ssbo_indirect.u_base_prim     = -1;
    r->prog_uber_ssbo_indirect.u_scroll        = r->gl.glGetUniformLocation(r->prog_uber_ssbo_indirect.program, "u_scroll");
    r->gl.glUseProgram(r->prog_uber_ssbo_indirect.program);
    {
        GLint u_tex = r->gl.glGetUniformLocation(r->prog_uber_ssbo_indirect.program, "u_tex");
        if (u_tex >= 0) r->gl.glUniform1i(u_tex, 1);
    }
    r->gl.glUseProgram(0u);

    r->gl.glGenBuffers(1, &r->ssbo_cull_masks);
    r->gl.glGenBuffers(1, &r->ssbo_cull_counts);
    r->gl.glGenBuffers(1, &r->ssbo_cull_offsets);
    r->gl.glGenBuffers(1, &r->ssbo_cull_indirect);
    r->gl.glGenBuffers(1, &r->ssbo_cull_vis_idx);
    if (r->ssbo_cull_masks == 0u || r->ssbo_cull_counts == 0u ||
        r->ssbo_cull_offsets == 0u || r->ssbo_cull_indirect == 0u ||
        r->ssbo_cull_vis_idx == 0u) {
        okit_destroy_gpu_cull_gl(r);
        return false;
    }

    r->gl.glBindBuffer(OKIT_GL_SHADER_STORAGE_BUFFER, r->ssbo_cull_masks);
    r->gl.glBufferData(OKIT_GL_SHADER_STORAGE_BUFFER, (GLsizeiptr)(OKIT_GPU_CULL_MAX_WGS * 8u * sizeof(uint32_t)), NULL, OKIT_GL_DYNAMIC_DRAW);
    r->gl.glBindBuffer(OKIT_GL_SHADER_STORAGE_BUFFER, r->ssbo_cull_counts);
    r->gl.glBufferData(OKIT_GL_SHADER_STORAGE_BUFFER, (GLsizeiptr)(OKIT_GPU_CULL_MAX_WGS * sizeof(uint32_t)), NULL, OKIT_GL_DYNAMIC_DRAW);
    r->gl.glBindBuffer(OKIT_GL_SHADER_STORAGE_BUFFER, r->ssbo_cull_offsets);
    r->gl.glBufferData(OKIT_GL_SHADER_STORAGE_BUFFER, (GLsizeiptr)(OKIT_GPU_CULL_MAX_WGS * sizeof(uint32_t)), NULL, OKIT_GL_DYNAMIC_DRAW);
    r->gl.glBindBuffer(OKIT_GL_SHADER_STORAGE_BUFFER, r->ssbo_cull_vis_idx);
    r->gl.glBufferData(OKIT_GL_SHADER_STORAGE_BUFFER, (GLsizeiptr)(OKIT_INITIAL_VIS_IDX_CAP * sizeof(uint32_t)), NULL, OKIT_GL_DYNAMIC_DRAW);
    r->gl.glBindBuffer(OKIT_GL_SHADER_STORAGE_BUFFER, 0u);
    r->gl.glBindBuffer(OKIT_GL_DRAW_INDIRECT_BUFFER, r->ssbo_cull_indirect);
    r->gl.glBufferData(OKIT_GL_DRAW_INDIRECT_BUFFER, (GLsizeiptr)(4u * sizeof(uint32_t)), NULL, OKIT_GL_DYNAMIC_DRAW);
    r->gl.glBindBuffer(OKIT_GL_DRAW_INDIRECT_BUFFER, 0u);

    r->ssbo_cull_vis_idx_cap = OKIT_INITIAL_VIS_IDX_CAP;
    r->gpu_cull_ready = true;
    okit_invalidate_gl_state_internal(r);
    return true;
}

static void okit_try_init_gpu_cull(
    okit_pull_renderer *r,
    okit_gl_get_proc_fn get_proc,
    void *user_data,
    bool is_gles
) {
    r->gpu_cull_threshold = OKIT_GPU_CULL_MIN_PRIMS;
    if (is_gles) {
        return;
    }
    bool has_procs = true;
    if (r->gl.glGetIntegerv == NULL) {
        has_procs = has_procs && okit_load_proc(&r->gl.glGetIntegerv, get_proc, user_data, "glGetIntegerv");
    }
    has_procs = has_procs && okit_load_proc(&r->gl.glUniform1ui,         get_proc, user_data, "glUniform1ui");
    has_procs = has_procs && okit_load_proc(&r->gl.glBindBufferBase,     get_proc, user_data, "glBindBufferBase");
    has_procs = has_procs && okit_load_proc(&r->gl.glDispatchCompute,    get_proc, user_data, "glDispatchCompute");
    has_procs = has_procs && okit_load_proc(&r->gl.glMemoryBarrier,      get_proc, user_data, "glMemoryBarrier");
    has_procs = has_procs && okit_load_proc(&r->gl.glDrawArraysIndirect, get_proc, user_data, "glDrawArraysIndirect");
    if (!has_procs) {
        return;
    }

    GLint maj = 0, min = 0;
    r->gl.glGetIntegerv(OKIT_GL_MAJOR_VERSION, &maj);
    r->gl.glGetIntegerv(OKIT_GL_MINOR_VERSION, &min);
    if (maj < 4 || (maj == 4 && min < 3)) {
        return;
    }

    r->has_gpu_cull = true;
}

okit_pull_renderer *okit_pull_create(
    okit_gl_get_proc_fn get_proc,
    void *user_data,
    bool is_gles,
    bool shared_gl_context
) {
    if (get_proc == NULL) {
        return NULL;
    }

    okit_pull_renderer *r = (okit_pull_renderer *)okit_c_alloc(sizeof(okit_pull_renderer));
    if (r == NULL) {
        return NULL;
    }
    okit_zero_bytes(r, sizeof(okit_pull_renderer));
    r->is_gles = is_gles;
    r->shared_gl_context = shared_gl_context;

    bool ok = true;
    ok = ok && okit_load_proc(&r->gl.glCreateShader,            get_proc, user_data, "glCreateShader");
    ok = ok && okit_load_proc(&r->gl.glShaderSource,            get_proc, user_data, "glShaderSource");
    ok = ok && okit_load_proc(&r->gl.glCompileShader,           get_proc, user_data, "glCompileShader");
    ok = ok && okit_load_proc(&r->gl.glGetShaderiv,             get_proc, user_data, "glGetShaderiv");
    ok = ok && okit_load_proc(&r->gl.glDeleteShader,            get_proc, user_data, "glDeleteShader");
    ok = ok && okit_load_proc(&r->gl.glCreateProgram,           get_proc, user_data, "glCreateProgram");
    ok = ok && okit_load_proc(&r->gl.glAttachShader,            get_proc, user_data, "glAttachShader");
    ok = ok && okit_load_proc(&r->gl.glLinkProgram,             get_proc, user_data, "glLinkProgram");
    ok = ok && okit_load_proc(&r->gl.glGetProgramiv,            get_proc, user_data, "glGetProgramiv");
    ok = ok && okit_load_proc(&r->gl.glUseProgram,              get_proc, user_data, "glUseProgram");
    ok = ok && okit_load_proc(&r->gl.glDeleteProgram,           get_proc, user_data, "glDeleteProgram");
    ok = ok && okit_load_proc(&r->gl.glGetUniformLocation,      get_proc, user_data, "glGetUniformLocation");
    ok = ok && okit_load_proc(&r->gl.glUniform1i,               get_proc, user_data, "glUniform1i");
    ok = ok && okit_load_proc(&r->gl.glUniform1f,               get_proc, user_data, "glUniform1f");
    ok = ok && okit_load_proc(&r->gl.glUniform2f,               get_proc, user_data, "glUniform2f");
    ok = ok && okit_load_proc(&r->gl.glGenVertexArrays,         get_proc, user_data, "glGenVertexArrays");
    ok = ok && okit_load_proc(&r->gl.glBindVertexArray,         get_proc, user_data, "glBindVertexArray");
    ok = ok && okit_load_proc(&r->gl.glDeleteVertexArrays,      get_proc, user_data, "glDeleteVertexArrays");
    ok = ok && okit_load_proc(&r->gl.glGenBuffers,              get_proc, user_data, "glGenBuffers");
    ok = ok && okit_load_proc(&r->gl.glBindBuffer,              get_proc, user_data, "glBindBuffer");
    ok = ok && okit_load_proc(&r->gl.glBufferData,              get_proc, user_data, "glBufferData");
    ok = ok && okit_load_proc(&r->gl.glBufferSubData,           get_proc, user_data, "glBufferSubData");
    ok = ok && okit_load_proc(&r->gl.glDeleteBuffers,           get_proc, user_data, "glDeleteBuffers");
    ok = ok && okit_load_proc(&r->gl.glEnableVertexAttribArray, get_proc, user_data, "glEnableVertexAttribArray");
    ok = ok && okit_load_proc(&r->gl.glVertexAttribPointer,     get_proc, user_data, "glVertexAttribPointer");
    ok = ok && okit_load_proc(&r->gl.glDrawArrays,              get_proc, user_data, "glDrawArrays");
    ok = ok && okit_load_proc(&r->gl.glDrawArraysInstanced,     get_proc, user_data, "glDrawArraysInstanced");
    ok = ok && okit_load_proc(&r->gl.glGenTextures,             get_proc, user_data, "glGenTextures");
    ok = ok && okit_load_proc(&r->gl.glBindTexture,             get_proc, user_data, "glBindTexture");
    ok = ok && okit_load_proc(&r->gl.glActiveTexture,           get_proc, user_data, "glActiveTexture");
    ok = ok && okit_load_proc(&r->gl.glTexParameteri,           get_proc, user_data, "glTexParameteri");
    ok = ok && okit_load_proc(&r->gl.glTexImage2D,              get_proc, user_data, "glTexImage2D");
    ok = ok && okit_load_proc(&r->gl.glTexSubImage2D,           get_proc, user_data, "glTexSubImage2D");
    ok = ok && okit_load_proc(&r->gl.glDeleteTextures,          get_proc, user_data, "glDeleteTextures");
    ok = ok && okit_load_proc(&r->gl.glPixelStorei,             get_proc, user_data, "glPixelStorei");
    if (!ok) {
        okit_c_free(r);
        return NULL;
    }

    /* Probe GL 4.4+ persistent SSBO first so only the active backend's Uber shader compiles eagerly.
     * PathTile, Path, GL 3.3 fallback, and P5 compute programs compile lazily on first use. */
    okit_try_init_ssbo(r, get_proc, user_data, is_gles);
    if (!r->use_ssbo) {
        if (!okit_ensure_prog_uber(r)) {
            okit_pull_destroy(r);
            return NULL;
        }
    }

    if (shared_gl_context) {
        r->gl.glGenVertexArrays(1, &r->empty_vao);
    }

    /* 1x1 dummy transparent RGBA8 texture for non-textured Uber batches. */
    r->gl.glActiveTexture(OKIT_GL_TEXTURE0);
    r->gl.glGenTextures(1, &r->dummy_tex);
    r->gl.glBindTexture(OKIT_GL_TEXTURE_2D, r->dummy_tex);
    r->gl.glTexParameteri(OKIT_GL_TEXTURE_2D, OKIT_GL_TEXTURE_MIN_FILTER, OKIT_GL_LINEAR);
    r->gl.glTexParameteri(OKIT_GL_TEXTURE_2D, OKIT_GL_TEXTURE_MAG_FILTER, OKIT_GL_LINEAR);
    r->gl.glTexParameteri(OKIT_GL_TEXTURE_2D, OKIT_GL_TEXTURE_WRAP_S, OKIT_GL_CLAMP_TO_EDGE);
    r->gl.glTexParameteri(OKIT_GL_TEXTURE_2D, OKIT_GL_TEXTURE_WRAP_T, OKIT_GL_CLAMP_TO_EDGE);
    {
        const uint8_t zero_px[4] = { 0, 0, 0, 0 };
        r->gl.glPixelStorei(OKIT_GL_UNPACK_ALIGNMENT, 1);
        r->gl.glTexImage2D(
            OKIT_GL_TEXTURE_2D, 0, OKIT_GL_RGBA8, 1, 1, 0,
            OKIT_GL_RGBA, OKIT_GL_UNSIGNED_BYTE, zero_px
        );
    }
    r->gl.glBindTexture(OKIT_GL_TEXTURE_2D, 0);
    r->gl.glActiveTexture(OKIT_GL_TEXTURE0);
    okit_try_init_gpu_cull(r, get_proc, user_data, is_gles);
    return r;
}

static void okit_free_cpu_state(okit_pull_renderer *r) {
    if (r->shadow_prims != NULL)      okit_c_free(r->shadow_prims);
    if (r->tex_expand_prims != NULL)  okit_c_free(r->tex_expand_prims);
    if (r->ssbo_shadow_hot != NULL)   okit_c_free(r->ssbo_shadow_hot);
    if (r->ssbo_shadow_cold != NULL)  okit_c_free(r->ssbo_shadow_cold);
    if (r->shadow_curves != NULL)     okit_c_free(r->shadow_curves);
    if (r->shadow_path_verts != NULL) okit_c_free(r->shadow_path_verts);
    if (r->retained_ops != NULL)      okit_c_free(r->retained_ops);
    if (r->gpu_retained_ops != NULL)  okit_c_free(r->gpu_retained_ops);
    okit_c_free(r);
}

void okit_pull_destroy(okit_pull_renderer *r) {
    if (r == NULL) {
        return;
    }
    okit_destroy_gpu_cull_gl(r);
    okit_ssbo_destroy_buffers(r);
    if (r->prog_uber_ssbo.program != 0)      r->gl.glDeleteProgram(r->prog_uber_ssbo.program);
    if (r->prog_path_tile_ssbo.program != 0) r->gl.glDeleteProgram(r->prog_path_tile_ssbo.program);
    if (r->curve_ssbo != 0)                  r->gl.glDeleteBuffers(1, &r->curve_ssbo);
    if (r->empty_vao != 0)                   r->gl.glDeleteVertexArrays(1, &r->empty_vao);
    if (r->path_vao != 0)                    r->gl.glDeleteVertexArrays(1, &r->path_vao);
    if (r->path_vbo != 0)                    r->gl.glDeleteBuffers(1, &r->path_vbo);
    if (r->prim_tex != 0)                    r->gl.glDeleteTextures(1, &r->prim_tex);
    if (r->curve_tex != 0)                   r->gl.glDeleteTextures(1, &r->curve_tex);
    if (r->dummy_tex != 0)                   r->gl.glDeleteTextures(1, &r->dummy_tex);
    if (r->prog_uber.program != 0)           r->gl.glDeleteProgram(r->prog_uber.program);
    if (r->prog_path_tile.program != 0)      r->gl.glDeleteProgram(r->prog_path_tile.program);
    if (r->prog_path.program != 0)           r->gl.glDeleteProgram(r->prog_path.program);
    okit_free_cpu_state(r);
}

void okit_pull_destroy_context_lost(okit_pull_renderer *r) {
    if (r == NULL) {
        return;
    }
    okit_free_cpu_state(r);
}

/* =========================================================================
 * Word-Wide Differential Uploads (Curves, Primitives, Path Vertices)
 * ========================================================================= */

typedef struct okit_texel_span {
    uint32_t start; /* inclusive texel index */
    uint32_t end;   /* inclusive texel index */
} okit_texel_span;

static inline uint64_t okit_diff_block_16u64(const uint8_t * restrict s, const uint8_t * restrict d) {
    uint64_t acc0 = 0u, acc1 = 0u, acc2 = 0u, acc3 = 0u;
    for (size_t i = 0u; i < 16u; i += 4u) {
        acc0 |= okit_load_u64(s + (i + 0u) * 8u) ^ okit_load_u64(d + (i + 0u) * 8u);
        acc1 |= okit_load_u64(s + (i + 1u) * 8u) ^ okit_load_u64(d + (i + 1u) * 8u);
        acc2 |= okit_load_u64(s + (i + 2u) * 8u) ^ okit_load_u64(d + (i + 2u) * 8u);
        acc3 |= okit_load_u64(s + (i + 3u) * 8u) ^ okit_load_u64(d + (i + 3u) * 8u);
    }
    return (acc0 | acc1) | (acc2 | acc3);
}

static inline bool okit_texel_diff_u64(const uint8_t *s, const uint8_t *d) {
    return ((okit_load_u64(s) ^ okit_load_u64(d)) | (okit_load_u64(s + 8u) ^ okit_load_u64(d + 8u))) != 0u;
}

static inline void okit_push_dirty_range(
    okit_texel_span *spans,
    uint32_t *span_count,
    uint32_t start_t,
    uint32_t end_t
) {
    uint32_t n = *span_count;
    if (n > 0u && start_t <= spans[n - 1u].end + 1u + OKIT_PRIM_SPAN_MERGE_GAP) {
        if (end_t > spans[n - 1u].end) {
            spans[n - 1u].end = end_t;
        }
        return;
    }
    if (n < OKIT_PRIM_MAX_DIRTY_SPANS) {
        spans[n].start = start_t;
        spans[n].end = end_t;
        *span_count = n + 1u;
        return;
    }
    uint32_t best_idx = 0u;
    uint32_t best_gap = UINT32_MAX;
    for (uint32_t i = 0u; i + 1u < n; ++i) {
        uint32_t gap = spans[i + 1u].start - spans[i].end;
        if (gap < best_gap) {
            best_gap = gap;
            best_idx = i;
        }
    }
    uint32_t new_gap = start_t - spans[n - 1u].end;
    if (new_gap <= best_gap) {
        spans[n - 1u].end = end_t;
    } else {
        spans[best_idx].end = spans[best_idx + 1u].end;
        for (uint32_t i = best_idx + 1u; i + 1u < n; ++i) {
            spans[i] = spans[i + 1u];
        }
        spans[n - 1u].start = start_t;
        spans[n - 1u].end = end_t;
    }
}

#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
__attribute__((__target__("avx512f")))
static uint32_t okit_diff_prim_texels_avx512(
    uint8_t * restrict dst_b,
    const uint8_t * restrict src_b,
    uint32_t aligned_texels,
    okit_texel_span spans[OKIT_PRIM_MAX_DIRTY_SPANS]
) {
    uint32_t span_count = 0u;
    for (uint32_t t = 0u; t < aligned_texels; t += OKIT_PRIM_DIFF_BLOCK_TEXELS) {
        const uint8_t *sb = src_b + (size_t)t * 16u;
        uint8_t *db = dst_b + (size_t)t * 16u;
        uint32_t diff_mask = 0u;
        __asm__ __volatile__ (
            "vmovdqu64 0(%[s]), %%zmm0\n\t"
            "vmovdqu64 64(%[s]), %%zmm1\n\t"
            "vpcmpq $4, 0(%[d]), %%zmm0, %%k1\n\t"
            "vpcmpq $4, 64(%[d]), %%zmm1, %%k2\n\t"
            "kmovw %%k1, %[m]\n\t"
            "kmovw %%k2, %%ecx\n\t"
            "shll $8, %%ecx\n\t"
            "orl %%ecx, %[m]\n\t"
            "testl %[m], %[m]\n\t"
            "jz 1f\n\t"
            "vmovdqu64 %%zmm0, 0(%[d])\n\t"
            "vmovdqu64 %%zmm1, 64(%[d])\n\t"
            "1:\n\t"
            : [m] "=&r" (diff_mask)
            : [s] "r" (sb), [d] "r" (db)
            : "zmm0", "zmm1", "k1", "k2", "ecx", "cc", "memory"
        );
        if (diff_mask == 0u) {
            continue;
        }
        bool extending = (span_count > 0u) && (t <= spans[span_count - 1u].end + 1u + OKIT_PRIM_SPAN_MERGE_GAP);
        if (extending && (spans[span_count - 1u].end - spans[span_count - 1u].start) >= 64u) {
            spans[span_count - 1u].end = t + OKIT_PRIM_DIFF_BLOCK_TEXELS - 1u;
            continue;
        }
        uint32_t first_t = extending ? t : (t + (okit_ctz32(diff_mask) >> 1u));
        uint32_t last_t  = t + ((31u - okit_clz32(diff_mask)) >> 1u);
        okit_push_dirty_range(spans, &span_count, first_t, last_t);
    }
    return span_count;
}

__attribute__((__target__("avx2")))
static uint32_t okit_diff_prim_texels_avx2(
    uint8_t * restrict dst_b,
    const uint8_t * restrict src_b,
    uint32_t aligned_texels,
    okit_texel_span spans[OKIT_PRIM_MAX_DIRTY_SPANS]
) {
    uint32_t span_count = 0u;
    for (uint32_t t = 0u; t < aligned_texels; t += OKIT_PRIM_DIFF_BLOCK_TEXELS) {
        const uint8_t *sb = src_b + (size_t)t * 16u;
        uint8_t *db = dst_b + (size_t)t * 16u;
        uint32_t diff_mask = 0u;
        __asm__ __volatile__ (
            "xorl %[m], %[m]\n\t"
            "vmovdqu 0(%[s]), %%ymm0\n\t"
            "vmovdqu 32(%[s]), %%ymm1\n\t"
            "vmovdqu 64(%[s]), %%ymm2\n\t"
            "vmovdqu 96(%[s]), %%ymm3\n\t"
            "vpxor 0(%[d]), %%ymm0, %%ymm4\n\t"
            "vpxor 32(%[d]), %%ymm1, %%ymm5\n\t"
            "vpxor 64(%[d]), %%ymm2, %%ymm6\n\t"
            "vpxor 96(%[d]), %%ymm3, %%ymm7\n\t"
            "vpor %%ymm4, %%ymm5, %%ymm8\n\t"
            "vpor %%ymm6, %%ymm7, %%ymm9\n\t"
            "vpor %%ymm8, %%ymm9, %%ymm8\n\t"
            "vptest %%ymm8, %%ymm8\n\t"
            "jz 1f\n\t"
            "vmovdqu %%ymm0, 0(%[d])\n\t"
            "vmovdqu %%ymm1, 32(%[d])\n\t"
            "vmovdqu %%ymm2, 64(%[d])\n\t"
            "vmovdqu %%ymm3, 96(%[d])\n\t"
            "vpxor %%ymm9, %%ymm9, %%ymm9\n\t"
            "vpcmpeqq %%ymm9, %%ymm4, %%ymm4\n\t"
            "vpcmpeqq %%ymm9, %%ymm5, %%ymm5\n\t"
            "vpcmpeqq %%ymm9, %%ymm6, %%ymm6\n\t"
            "vpcmpeqq %%ymm9, %%ymm7, %%ymm7\n\t"
            "vmovmskpd %%ymm4, %[m]\n\t"
            "vmovmskpd %%ymm5, %%ecx\n\t"
            "shll $4, %%ecx\n\t"
            "orl %%ecx, %[m]\n\t"
            "vmovmskpd %%ymm6, %%ecx\n\t"
            "shll $8, %%ecx\n\t"
            "orl %%ecx, %[m]\n\t"
            "vmovmskpd %%ymm7, %%ecx\n\t"
            "shll $12, %%ecx\n\t"
            "orl %%ecx, %[m]\n\t"
            "xorl $0xFFFF, %[m]\n\t"
            "1:\n\t"
            : [m] "=&r" (diff_mask)
            : [s] "r" (sb), [d] "r" (db)
            : "ymm0", "ymm1", "ymm2", "ymm3", "ymm4", "ymm5", "ymm6", "ymm7", "ymm8", "ymm9", "ecx", "cc", "memory"
        );
        if (diff_mask == 0u) {
            continue;
        }
        bool extending = (span_count > 0u) && (t <= spans[span_count - 1u].end + 1u + OKIT_PRIM_SPAN_MERGE_GAP);
        if (extending && (spans[span_count - 1u].end - spans[span_count - 1u].start) >= 64u) {
            spans[span_count - 1u].end = t + OKIT_PRIM_DIFF_BLOCK_TEXELS - 1u;
            continue;
        }
        uint32_t first_t = extending ? t : (t + (okit_ctz32(diff_mask) >> 1u));
        uint32_t last_t  = t + ((31u - okit_clz32(diff_mask)) >> 1u);
        okit_push_dirty_range(spans, &span_count, first_t, last_t);
    }
    return span_count;
}
#endif

static uint32_t okit_diff_prim_texels_word_wide(
    okit_pull_renderer *r,
    const okit_pull_prim *prims,
    uint32_t total_texels,
    okit_texel_span spans[OKIT_PRIM_MAX_DIRTY_SPANS]
) {
    if (total_texels == 0u) {
        return 0u;
    }
    uint8_t * restrict dst_b = (uint8_t *)r->shadow_prims;
    const uint8_t * restrict src_b = (const uint8_t *)prims;

    uint32_t common_texels = total_texels < (uint32_t)r->uploaded_prim_texels
        ? total_texels
        : (uint32_t)r->uploaded_prim_texels;
    uint32_t aligned_texels = common_texels & ~(OKIT_PRIM_DIFF_BLOCK_TEXELS - 1u);
    uint32_t span_count = 0u;

#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
    const okit_cpu_caps *caps = okit_get_cpu_caps();
    if (caps->has_avx512) {
        span_count = okit_diff_prim_texels_avx512(dst_b, src_b, aligned_texels, spans);
    } else if (caps->has_avx2) {
        span_count = okit_diff_prim_texels_avx2(dst_b, src_b, aligned_texels, spans);
    } else
#endif
    {
        for (uint32_t t = 0u; t < aligned_texels; t += OKIT_PRIM_DIFF_BLOCK_TEXELS) {
            const uint8_t *sb = src_b + (size_t)t * 16u;
            uint8_t *db = dst_b + (size_t)t * 16u;
            if (okit_diff_block_16u64(sb, db) == 0u) {
                continue;
            }
            bool extending = (span_count > 0u) && (t <= spans[span_count - 1u].end + 1u + OKIT_PRIM_SPAN_MERGE_GAP);
            if (extending && (spans[span_count - 1u].end - spans[span_count - 1u].start) >= 64u) {
                okit_copy_bytes(db, sb, (size_t)OKIT_PRIM_DIFF_BLOCK_TEXELS * 16u);
                spans[span_count - 1u].end = t + OKIT_PRIM_DIFF_BLOCK_TEXELS - 1u;
                continue;
            }
            uint32_t first_t = t;
            if (!extending) {
                for (uint32_t k = 0u; k < OKIT_PRIM_DIFF_BLOCK_TEXELS; ++k) {
                    if (okit_texel_diff_u64(sb + (size_t)k * 16u, db + (size_t)k * 16u)) {
                        first_t = t + k;
                        break;
                    }
                }
            }
            uint32_t last_t = t + OKIT_PRIM_DIFF_BLOCK_TEXELS - 1u;
            for (uint32_t k = OKIT_PRIM_DIFF_BLOCK_TEXELS; k > 0u; --k) {
                uint32_t idx = k - 1u;
                if (okit_texel_diff_u64(sb + (size_t)idx * 16u, db + (size_t)idx * 16u)) {
                    last_t = t + idx;
                    break;
                }
            }
            okit_copy_bytes(db, sb, (size_t)OKIT_PRIM_DIFF_BLOCK_TEXELS * 16u);
            okit_push_dirty_range(spans, &span_count, first_t, last_t);
        }
    }

    for (uint32_t t = aligned_texels; t < common_texels; ++t) {
        const uint8_t *sb = src_b + (size_t)t * 16u;
        uint8_t *db = dst_b + (size_t)t * 16u;
        uint64_t s0 = okit_load_u64(sb);
        uint64_t s1 = okit_load_u64(sb + 8u);
        uint64_t d0 = okit_load_u64(db);
        uint64_t d1 = okit_load_u64(db + 8u);
        if ((s0 ^ d0) | (s1 ^ d1)) {
            okit_store_u64(db, s0);
            okit_store_u64(db + 8u, s1);
            okit_push_dirty_range(spans, &span_count, t, t);
        }
    }

    if (total_texels > common_texels) {
        uint32_t tail_texels = total_texels - common_texels;
        okit_copy_bytes_fast(
            dst_b + (size_t)common_texels * 16u,
            src_b + (size_t)common_texels * 16u,
            (size_t)tail_texels * 16u
        );
        okit_push_dirty_range(spans, &span_count, common_texels, total_texels - 1u);
        r->uploaded_prim_texels = total_texels;
    }

    return span_count;
}

static size_t okit_upload_dirty_spans(
    okit_pull_renderer *r,
    const okit_texel_span *spans,
    uint32_t span_count,
    uint32_t total_texels
) {
    size_t uploaded_texels = 0u;
    okit_gl_bind_tex(r, OKIT_GL_TEXTURE0, r->prim_tex);
    r->gl.glPixelStorei(OKIT_GL_UNPACK_ALIGNMENT, 4);

    for (uint32_t i = 0u; i < span_count; ++i) {
        uint32_t s = spans[i].start;
        uint32_t e = spans[i].end;
        uint32_t r0 = s >> OKIT_PRIM_TEX_WIDTH_SHIFT;
        uint32_t x0 = s & (OKIT_PRIM_TEX_WIDTH - 1u);
        uint32_t r1 = e >> OKIT_PRIM_TEX_WIDTH_SHIFT;
        uint32_t x1 = e & (OKIT_PRIM_TEX_WIDTH - 1u);

        if (r0 == r1) {
            uint32_t w = x1 - x0 + 1u;
            r->gl.glTexSubImage2D(
                OKIT_GL_TEXTURE_2D, 0, (GLint)x0, (GLint)r0,
                (GLsizei)w, 1,
                OKIT_GL_RGBA, OKIT_GL_FLOAT, r->shadow_prims + (size_t)s * 4u
            );
            uploaded_texels += w;
            continue;
        }

        uint32_t full_start = r0;
        if (x0 > OKIT_PRIM_ROW_EDGE_SNAP) {
            uint32_t w0 = OKIT_PRIM_TEX_WIDTH - x0;
            r->gl.glTexSubImage2D(
                OKIT_GL_TEXTURE_2D, 0, (GLint)x0, (GLint)r0,
                (GLsizei)w0, 1,
                OKIT_GL_RGBA, OKIT_GL_FLOAT, r->shadow_prims + (size_t)s * 4u
            );
            uploaded_texels += w0;
            full_start = r0 + 1u;
        }

        uint32_t full_end_excl = r1 + 1u;
        bool emit_tail = false;
        uint32_t tail_w = x1 + 1u;
        if (tail_w < OKIT_PRIM_TEX_WIDTH) {
            bool tail_nearly_full = (OKIT_PRIM_TEX_WIDTH - tail_w) <= OKIT_PRIM_ROW_EDGE_SNAP;
            bool full_row_live = ((r1 + 1u) * OKIT_PRIM_TEX_WIDTH) <= total_texels;
            if (!(tail_nearly_full && full_row_live)) {
                full_end_excl = r1;
                emit_tail = true;
            }
        }

        if (full_end_excl > full_start) {
            uint32_t row_count = full_end_excl - full_start;
            r->gl.glTexSubImage2D(
                OKIT_GL_TEXTURE_2D, 0, 0, (GLint)full_start,
                (GLsizei)OKIT_PRIM_TEX_WIDTH, (GLsizei)row_count,
                OKIT_GL_RGBA, OKIT_GL_FLOAT,
                r->shadow_prims + (size_t)full_start * OKIT_PRIM_TEX_WIDTH * 4u
            );
            uploaded_texels += (size_t)row_count * OKIT_PRIM_TEX_WIDTH;
        }

        if (emit_tail) {
            r->gl.glTexSubImage2D(
                OKIT_GL_TEXTURE_2D, 0, 0, (GLint)r1,
                (GLsizei)tail_w, 1,
                OKIT_GL_RGBA, OKIT_GL_FLOAT,
                r->shadow_prims + (size_t)r1 * OKIT_PRIM_TEX_WIDTH * 4u
            );
            uploaded_texels += tail_w;
        }
    }
    return uploaded_texels * 16u;
}

#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
__attribute__((__target__("avx2")))
static bool okit_diff_copy_curves_avx2(
    const okit_path_curve * restrict curves,
    float * restrict shadow_curves,
    size_t common,
    size_t * restrict out_first,
    size_t * restrict out_last
) {
    bool has_dirty = false;
    size_t first_changed = 0u;
    size_t last_changed = 0u;
    for (size_t i = 0u; i < common; ++i) {
        const float *c = (const float *)&curves[i];
        float *s = shadow_curves + i * OKIT_CURVE_FLOATS;
        uint32_t diff8 = 0u;
        uint32_t s8_old = okit_f32_bits(s[8]);
        uint32_t s8_new = okit_f32_bits(c[8]);
        __asm__ __volatile__ (
            "vmovups 0(%[c]), %%ymm0\n\t"
            "vpxor 0(%[s]), %%ymm0, %%ymm1\n\t"
            "vptest %%ymm1, %%ymm1\n\t"
            "setnz %b[d]\n\t"
            "jz 1f\n\t"
            "vmovups %%ymm0, 0(%[s])\n\t"
            "1:\n\t"
            : [d] "=&q" (diff8)
            : [c] "r" (c), [s] "r" (s)
            : "ymm0", "ymm1", "cc", "memory"
        );
        if (diff8 != 0u || s8_old != s8_new) {
            s[8] = c[8];
            if (!has_dirty) {
                has_dirty = true;
                first_changed = i;
            }
            last_changed = i;
        }
    }
    *out_first = first_changed;
    *out_last = last_changed;
    return has_dirty;
}
#endif

#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
__attribute__((__target__("avx2")))
static bool okit_find_dirty_span_avx2(
    const uint8_t * restrict src,
    const uint8_t * restrict dst,
    size_t len,
    size_t * restrict out_first,
    size_t * restrict out_last
) {
    size_t first = len;
    size_t off = 0u;
    while (off + 32u <= len) {
        uint32_t ne = 0u;
        __asm__ __volatile__ (
            "vmovdqu (%[s]), %%ymm0\n\t"
            "vpxor (%[d]), %%ymm0, %%ymm0\n\t"
            "vptest %%ymm0, %%ymm0\n\t"
            "setnz %b[ne]\n\t"
            : [ne] "=&q" (ne)
            : [s] "r" (src + off), [d] "r" (dst + off)
            : "ymm0", "cc"
        );
        if (ne != 0u) {
            first = off;
            break;
        }
        off += 32u;
    }
    if (first == len) {
        while (off < len) {
            if (src[off] != dst[off]) {
                first = off;
                break;
            }
            off += 1u;
        }
        if (first == len) {
            return false;
        }
    }
    while (first < len && src[first] == dst[first]) {
        first += 1u;
    }
    size_t end = len;
    while (end > first && ((end - first) & 31u) != 0u && src[end - 1u] == dst[end - 1u]) {
        end -= 1u;
    }
    while (end >= first + 32u) {
        size_t pos = end - 32u;
        uint32_t ne = 0u;
        __asm__ __volatile__ (
            "vmovdqu (%[s]), %%ymm0\n\t"
            "vpxor (%[d]), %%ymm0, %%ymm0\n\t"
            "vptest %%ymm0, %%ymm0\n\t"
            "setnz %b[ne]\n\t"
            : [ne] "=&q" (ne)
            : [s] "r" (src + pos), [d] "r" (dst + pos)
            : "ymm0", "cc"
        );
        if (ne != 0u) {
            break;
        }
        end = pos;
    }
    while (end > first && src[end - 1u] == dst[end - 1u]) {
        end -= 1u;
    }
    *out_first = first;
    *out_last = end;
    return true;
}
#endif

static size_t okit_upload_curves_ssbo(
    okit_pull_renderer *r,
    const okit_path_curve *curves,
    size_t curve_count
) {
    size_t byte_len = curve_count * sizeof(okit_path_curve);
    if (byte_len > r->curve_ssbo_cap_bytes) {
        size_t new_cap = r->curve_ssbo_cap_bytes == 0u ? 65536u : r->curve_ssbo_cap_bytes;
        while (new_cap < byte_len) {
            new_cap *= 2u;
        }
        size_t cap_floats = (new_cap + sizeof(float) - 1u) / sizeof(float);
        if (r->shadow_curves_cap_floats < cap_floats) {
            float *grown = (float *)okit_c_realloc(r->shadow_curves, cap_floats * sizeof(float));
            if (grown == NULL) {
                return 0u;
            }
            r->shadow_curves = grown;
            r->shadow_curves_cap_floats = cap_floats;
        }
        okit_copy_bytes_fast(r->shadow_curves, curves, byte_len);
        r->uploaded_curve_count = curve_count;
        r->gl.glBindBuffer(OKIT_GL_COPY_WRITE_BUFFER, r->curve_ssbo);
        r->gl.glBufferData(OKIT_GL_COPY_WRITE_BUFFER, (GLsizeiptr)new_cap, NULL, OKIT_GL_STATIC_DRAW);
        r->gl.glBufferSubData(OKIT_GL_COPY_WRITE_BUFFER, 0, (GLsizeiptr)byte_len, r->shadow_curves);
        r->gl.glBindBuffer(OKIT_GL_COPY_WRITE_BUFFER, 0u);
        r->curve_ssbo_cap_bytes = new_cap;
        return byte_len;
    }

    size_t common = curve_count < r->uploaded_curve_count ? curve_count : r->uploaded_curve_count;
    size_t common_bytes = common * sizeof(okit_path_curve);
    const uint8_t *src_b = (const uint8_t *)curves;
    uint8_t *dst_b = (uint8_t *)r->shadow_curves;
    bool has_dirty = false;
    size_t first_dirty = 0u;
    size_t last_dirty = 0u;

    if (common_bytes > 0u) {
#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
        if (okit_get_cpu_caps()->has_avx2) {
            has_dirty = okit_find_dirty_span_avx2(src_b, dst_b, common_bytes, &first_dirty, &last_dirty);
        } else
#endif
        {
            size_t off = 0u;
            while (off + 8u <= common_bytes) {
                if (okit_load_u64(src_b + off) != okit_load_u64(dst_b + off)) {
                    has_dirty = true;
                    first_dirty = off;
                    break;
                }
                off += 8u;
            }
            if (!has_dirty) {
                while (off < common_bytes) {
                    if (src_b[off] != dst_b[off]) {
                        has_dirty = true;
                        first_dirty = off;
                        break;
                    }
                    off += 1u;
                }
            }
            if (has_dirty) {
                while (first_dirty < common_bytes && src_b[first_dirty] == dst_b[first_dirty]) {
                    first_dirty += 1u;
                }
                size_t end = common_bytes;
                while (end > first_dirty && src_b[end - 1u] == dst_b[end - 1u]) {
                    end -= 1u;
                }
                last_dirty = end;
            }
        }
        if (has_dirty) {
            okit_copy_bytes_fast(dst_b + first_dirty, src_b + first_dirty, last_dirty - first_dirty);
        }
    }
    if (byte_len > common_bytes) {
        okit_copy_bytes_fast(dst_b + common_bytes, src_b + common_bytes, byte_len - common_bytes);
        if (!has_dirty) {
            has_dirty = true;
            first_dirty = common_bytes;
        }
        last_dirty = byte_len;
        r->uploaded_curve_count = curve_count;
    }
    if (!has_dirty) {
        return 0u;
    }
    size_t dirty_bytes = last_dirty - first_dirty;
    r->gl.glBindBuffer(OKIT_GL_COPY_WRITE_BUFFER, r->curve_ssbo);
    r->gl.glBufferSubData(
        OKIT_GL_COPY_WRITE_BUFFER,
        (GLintptr)first_dirty,
        (GLsizeiptr)dirty_bytes,
        dst_b + first_dirty
    );
    r->gl.glBindBuffer(OKIT_GL_COPY_WRITE_BUFFER, 0u);
    return dirty_bytes;
}

size_t okit_pull_upload_curves(
    okit_pull_renderer *r,
    const okit_path_curve *curves,
    size_t curve_count
) {
    if (r == NULL || curves == NULL || curve_count == 0) {
        return 0;
    }
    if (r->use_ssbo) {
        if (r->curve_ssbo == 0u) {
            r->gl.glGenBuffers(1, &r->curve_ssbo);
        }
        if (r->curve_ssbo != 0u) {
            return okit_upload_curves_ssbo(r, curves, curve_count);
        }
    }
    okit_ensure_curve_tex(r);
    size_t texels = curve_count * OKIT_CURVE_TEXELS;
    size_t height = (texels + OKIT_CURVE_TEX_WIDTH - 1u) / OKIT_CURVE_TEX_WIDTH;
    if (height == 0) {
        height = 1;
    }
    size_t padded_floats = height * OKIT_CURVE_TEX_WIDTH * 4u;
    if (r->shadow_curves_cap_floats < padded_floats) {
        float *grown = (float *)okit_c_realloc(r->shadow_curves, padded_floats * sizeof(float));
        if (grown == NULL) {
            return 0;
        }
        okit_zero_bytes(
            grown + r->shadow_curves_cap_floats,
            (padded_floats - r->shadow_curves_cap_floats) * sizeof(float)
        );
        r->shadow_curves = grown;
        r->shadow_curves_cap_floats = padded_floats;
    }

    size_t common = curve_count < r->uploaded_curve_count ? curve_count : r->uploaded_curve_count;
    bool has_dirty = false;
    size_t first_changed = 0;
    size_t last_changed = 0;

#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
    if (common > 0u && okit_get_cpu_caps()->has_avx2) {
        has_dirty = okit_diff_copy_curves_avx2(
            curves, r->shadow_curves, common, &first_changed, &last_changed
        );
    } else
#endif
    {
        for (size_t i = 0; i < common; ++i) {
            const okit_path_curve *c = &curves[i];
            float *slot = r->shadow_curves + i * OKIT_CURVE_FLOATS;
            const uint8_t *cb = (const uint8_t *)c;
            uint8_t *sb = (uint8_t *)slot;
            uint64_t diff =
                (okit_load_u64(cb + 0u) ^ okit_load_u64(sb + 0u)) |
                (okit_load_u64(cb + 8u) ^ okit_load_u64(sb + 8u)) |
                (okit_load_u64(cb + 16u) ^ okit_load_u64(sb + 16u)) |
                (okit_load_u64(cb + 24u) ^ okit_load_u64(sb + 24u)) |
                (uint64_t)(okit_f32_bits(slot[8]) ^ okit_f32_bits(c->sign));
            if (diff != 0u) {
                okit_copy_bytes(sb, cb, 9u * sizeof(float));
                if (!has_dirty) {
                    has_dirty = true;
                    first_changed = i;
                }
                last_changed = i;
            }
        }
    }

    if (curve_count > common) {
        for (size_t i = common; i < curve_count; ++i) {
            const okit_path_curve *c = &curves[i];
            float *slot = r->shadow_curves + i * OKIT_CURVE_FLOATS;
            okit_copy_bytes(slot, c, 9u * sizeof(float));
            slot[9] = 0.0f; slot[10] = 0.0f; slot[11] = 0.0f;
        }
        if (!has_dirty) {
            has_dirty = true;
            first_changed = common;
        }
        last_changed = curve_count - 1u;
        r->uploaded_curve_count = curve_count;
    }

    if (height > r->curve_tex_height) {
        okit_gl_bind_tex(r, OKIT_GL_TEXTURE0, r->curve_tex);
        r->gl.glPixelStorei(OKIT_GL_UNPACK_ALIGNMENT, 4);
        r->gl.glTexImage2D(
            OKIT_GL_TEXTURE_2D, 0, OKIT_GL_RGBA32F,
            (GLsizei)OKIT_CURVE_TEX_WIDTH, (GLsizei)height, 0,
            OKIT_GL_RGBA, OKIT_GL_FLOAT, r->shadow_curves
        );
        r->curve_tex_height = height;
        return height * OKIT_CURVE_TEX_WIDTH * 16u;
    }

    if (!has_dirty) {
        return 0;
    }

    size_t first_row = (first_changed * OKIT_CURVE_TEXELS) / OKIT_CURVE_TEX_WIDTH;
    size_t last_row  = (last_changed * OKIT_CURVE_TEXELS + (OKIT_CURVE_TEXELS - 1u)) / OKIT_CURVE_TEX_WIDTH;
    size_t row_count = last_row - first_row + 1u;
    size_t row_float_off = first_row * OKIT_CURVE_TEX_WIDTH * 4u;

    okit_gl_bind_tex(r, OKIT_GL_TEXTURE0, r->curve_tex);
    r->gl.glPixelStorei(OKIT_GL_UNPACK_ALIGNMENT, 4);
    r->gl.glTexSubImage2D(
        OKIT_GL_TEXTURE_2D, 0, 0, (GLint)first_row,
        (GLsizei)OKIT_CURVE_TEX_WIDTH, (GLsizei)row_count,
        OKIT_GL_RGBA, OKIT_GL_FLOAT, r->shadow_curves + row_float_off
    );
    return row_count * OKIT_CURVE_TEX_WIDTH * 16u;
}

static inline uint64_t okit_diff_hot_48b(const uint8_t * restrict s, const uint8_t * restrict d) {
    return (okit_load_u64(s + 0u)  ^ okit_load_u64(d + 0u))
         | (okit_load_u64(s + 8u)  ^ okit_load_u64(d + 8u))
         | (okit_load_u64(s + 16u) ^ okit_load_u64(d + 16u))
         | (okit_load_u64(s + 24u) ^ okit_load_u64(d + 24u))
         | (okit_load_u64(s + 32u) ^ okit_load_u64(d + 32u))
         | (okit_load_u64(s + 40u) ^ okit_load_u64(d + 40u));
}

static inline uint64_t okit_diff_cold_80b(const uint8_t * restrict s, const uint8_t * restrict d) {
    uint64_t acc0 = (okit_load_u64(s + 0u)  ^ okit_load_u64(d + 0u))
                  | (okit_load_u64(s + 8u)  ^ okit_load_u64(d + 8u))
                  | (okit_load_u64(s + 16u) ^ okit_load_u64(d + 16u))
                  | (okit_load_u64(s + 24u) ^ okit_load_u64(d + 24u))
                  | (okit_load_u64(s + 32u) ^ okit_load_u64(d + 32u));
    uint64_t acc1 = (okit_load_u64(s + 40u) ^ okit_load_u64(d + 40u))
                  | (okit_load_u64(s + 48u) ^ okit_load_u64(d + 48u))
                  | (okit_load_u64(s + 56u) ^ okit_load_u64(d + 56u))
                  | (okit_load_u64(s + 64u) ^ okit_load_u64(d + 64u))
                  | (okit_load_u64(s + 72u) ^ okit_load_u64(d + 72u));
    return acc0 | acc1;
}

#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
__attribute__((__target__("avx512f")))
static uint32_t okit_ssbo_diff_scan_hot_avx512(
    const uint8_t * restrict src_b,
    const uint8_t * restrict shadow_b,
    size_t prim_count,
    uint32_t out_dirty[OKIT_SSBO_DIFF_MAX_PRIMS]
) {
    uint32_t dirty_n = 0u;
    size_t i = 0u;
    /* 8 x 48 B = 384 B = 6 x 64 B ZMM loads/XORs + vpternlogq OR-reduce (zero kmovw on clean blocks). */
    while (i + 8u <= prim_count) {
        const uint8_t *s0 = src_b + i * 48u;
        const uint8_t *d0 = shadow_b + i * 48u;
        uint32_t is_dirty = 0u;
        __asm__ __volatile__ (
            "vmovdqu64 0(%[s]), %%zmm0\n\t"
            "vmovdqu64 64(%[s]), %%zmm1\n\t"
            "vmovdqu64 128(%[s]), %%zmm2\n\t"
            "vmovdqu64 192(%[s]), %%zmm3\n\t"
            "vmovdqu64 256(%[s]), %%zmm4\n\t"
            "vmovdqu64 320(%[s]), %%zmm5\n\t"
            "vpxorq 0(%[d]), %%zmm0, %%zmm0\n\t"
            "vpxorq 64(%[d]), %%zmm1, %%zmm1\n\t"
            "vpxorq 128(%[d]), %%zmm2, %%zmm2\n\t"
            "vpxorq 192(%[d]), %%zmm3, %%zmm3\n\t"
            "vpxorq 256(%[d]), %%zmm4, %%zmm4\n\t"
            "vpxorq 320(%[d]), %%zmm5, %%zmm5\n\t"
            "vpternlogq $0xFE, %%zmm1, %%zmm2, %%zmm0\n\t"
            "vpternlogq $0xFE, %%zmm4, %%zmm5, %%zmm3\n\t"
            "vporq %%zmm3, %%zmm0, %%zmm0\n\t"
            "vptestmq %%zmm0, %%zmm0, %%k1\n\t"
            "kortestw %%k1, %%k1\n\t"
            "setnz %b[dirty]\n\t"
            : [dirty] "=&q" (is_dirty)
            : [s] "r" (s0), [d] "r" (d0)
            : "zmm0", "zmm1", "zmm2", "zmm3", "zmm4", "zmm5", "k1", "cc"
        );
        if (is_dirty != 0u) {
            for (size_t k = 0u; k < 8u; ++k) {
                if (okit_diff_hot_48b(s0 + k * 48u, d0 + k * 48u) != 0u) {
                    if (dirty_n >= OKIT_SSBO_DIFF_MAX_PRIMS) return OKIT_SSBO_DIFF_MAX_PRIMS + 1u;
                    out_dirty[dirty_n++] = (uint32_t)(i + k);
                }
            }
        }
        i += 8u;
    }
    while (i < prim_count) {
        if (okit_diff_hot_48b(src_b + i * 48u, shadow_b + i * 48u) != 0u) {
            if (dirty_n >= OKIT_SSBO_DIFF_MAX_PRIMS) return OKIT_SSBO_DIFF_MAX_PRIMS + 1u;
            out_dirty[dirty_n++] = (uint32_t)i;
        }
        ++i;
    }
    return dirty_n;
}

__attribute__((__target__("avx512f")))
static uint32_t okit_ssbo_diff_scan_cold_avx512(
    const uint8_t * restrict src_b,
    const uint8_t * restrict shadow_b,
    size_t cold_count,
    uint32_t out_dirty[OKIT_SSBO_DIFF_MAX_PRIMS]
) {
    uint32_t dirty_n = 0u;
    size_t i = 0u;
    /* 4 x 80 B = 320 B = 5 x 64 B ZMM loads/XORs + vpternlogq OR-reduce. */
    while (i + 4u <= cold_count) {
        const uint8_t *s0 = src_b + i * 80u;
        const uint8_t *d0 = shadow_b + i * 80u;
        uint32_t is_dirty = 0u;
        __asm__ __volatile__ (
            "vmovdqu64 0(%[s]), %%zmm0\n\t"
            "vmovdqu64 64(%[s]), %%zmm1\n\t"
            "vmovdqu64 128(%[s]), %%zmm2\n\t"
            "vmovdqu64 192(%[s]), %%zmm3\n\t"
            "vmovdqu64 256(%[s]), %%zmm4\n\t"
            "vpxorq 0(%[d]), %%zmm0, %%zmm0\n\t"
            "vpxorq 64(%[d]), %%zmm1, %%zmm1\n\t"
            "vpxorq 128(%[d]), %%zmm2, %%zmm2\n\t"
            "vpxorq 192(%[d]), %%zmm3, %%zmm3\n\t"
            "vpxorq 256(%[d]), %%zmm4, %%zmm4\n\t"
            "vpternlogq $0xFE, %%zmm1, %%zmm2, %%zmm0\n\t"
            "vpternlogq $0xFE, %%zmm3, %%zmm4, %%zmm0\n\t"
            "vptestmq %%zmm0, %%zmm0, %%k1\n\t"
            "kortestw %%k1, %%k1\n\t"
            "setnz %b[dirty]\n\t"
            : [dirty] "=&q" (is_dirty)
            : [s] "r" (s0), [d] "r" (d0)
            : "zmm0", "zmm1", "zmm2", "zmm3", "zmm4", "k1", "cc"
        );
        if (is_dirty != 0u) {
            for (size_t k = 0u; k < 4u; ++k) {
                if (okit_diff_cold_80b(s0 + k * 80u, d0 + k * 80u) != 0u) {
                    if (dirty_n >= OKIT_SSBO_DIFF_MAX_PRIMS) return OKIT_SSBO_DIFF_MAX_PRIMS + 1u;
                    out_dirty[dirty_n++] = (uint32_t)(i + k);
                }
            }
        }
        i += 4u;
    }
    while (i < cold_count) {
        if (okit_diff_cold_80b(src_b + i * 80u, shadow_b + i * 80u) != 0u) {
            if (dirty_n >= OKIT_SSBO_DIFF_MAX_PRIMS) return OKIT_SSBO_DIFF_MAX_PRIMS + 1u;
            out_dirty[dirty_n++] = (uint32_t)i;
        }
        ++i;
    }
    return dirty_n;
}

__attribute__((__target__("avx2")))
static uint32_t okit_ssbo_diff_scan_hot_avx2(
    const uint8_t * restrict src_b,
    const uint8_t * restrict shadow_b,
    size_t prim_count,
    uint32_t out_dirty[OKIT_SSBO_DIFF_MAX_PRIMS]
) {
    uint32_t dirty_n = 0u;
    size_t i = 0u;
    /* 2 x 48 B = 96 B = 3 x 32 B YMM loads/XORs per iteration. */
    while (i + 2u <= prim_count) {
        const uint8_t *sb = src_b + i * 48u;
        const uint8_t *db = shadow_b + i * 48u;
        uint32_t is_dirty = 0u;
        __asm__ __volatile__ (
            "vmovdqu 0(%[s]), %%ymm0\n\t"
            "vmovdqu 32(%[s]), %%ymm1\n\t"
            "vmovdqu 64(%[s]), %%ymm2\n\t"
            "vpxor 0(%[d]), %%ymm0, %%ymm0\n\t"
            "vpxor 32(%[d]), %%ymm1, %%ymm1\n\t"
            "vpxor 64(%[d]), %%ymm2, %%ymm2\n\t"
            "vpor %%ymm0, %%ymm1, %%ymm0\n\t"
            "vpor %%ymm0, %%ymm2, %%ymm0\n\t"
            "vptest %%ymm0, %%ymm0\n\t"
            "setnz %b[dirty]\n\t"
            : [dirty] "=&q" (is_dirty)
            : [s] "r" (sb), [d] "r" (db)
            : "ymm0", "ymm1", "ymm2", "cc"
        );
        if (is_dirty != 0u) {
            if (okit_diff_hot_48b(sb, db) != 0u) {
                if (dirty_n >= OKIT_SSBO_DIFF_MAX_PRIMS) return OKIT_SSBO_DIFF_MAX_PRIMS + 1u;
                out_dirty[dirty_n++] = (uint32_t)i;
            }
            if (okit_diff_hot_48b(sb + 48u, db + 48u) != 0u) {
                if (dirty_n >= OKIT_SSBO_DIFF_MAX_PRIMS) return OKIT_SSBO_DIFF_MAX_PRIMS + 1u;
                out_dirty[dirty_n++] = (uint32_t)(i + 1u);
            }
        }
        i += 2u;
    }
    if (i < prim_count) {
        if (okit_diff_hot_48b(src_b + i * 48u, shadow_b + i * 48u) != 0u) {
            if (dirty_n >= OKIT_SSBO_DIFF_MAX_PRIMS) return OKIT_SSBO_DIFF_MAX_PRIMS + 1u;
            out_dirty[dirty_n++] = (uint32_t)i;
        }
    }
    return dirty_n;
}

__attribute__((__target__("avx2")))
static uint32_t okit_ssbo_diff_scan_cold_avx2(
    const uint8_t * restrict src_b,
    const uint8_t * restrict shadow_b,
    size_t cold_count,
    uint32_t out_dirty[OKIT_SSBO_DIFF_MAX_PRIMS]
) {
    uint32_t dirty_n = 0u;
    for (size_t i = 0u; i < cold_count; ++i) {
        const uint8_t *sb = src_b + i * 80u;
        const uint8_t *db = shadow_b + i * 80u;
        uint32_t is_dirty = 0u;
        __asm__ __volatile__ (
            "vmovdqu 0(%[s]), %%ymm0\n\t"
            "vmovdqu 32(%[s]), %%ymm1\n\t"
            "vmovdqu 64(%[s]), %%xmm2\n\t"
            "vpxor 0(%[d]), %%ymm0, %%ymm0\n\t"
            "vpxor 32(%[d]), %%ymm1, %%ymm1\n\t"
            "vpxor 64(%[d]), %%xmm2, %%xmm2\n\t"
            "vpor %%ymm0, %%ymm1, %%ymm0\n\t"
            "vpor %%ymm0, %%ymm2, %%ymm0\n\t"
            "vptest %%ymm0, %%ymm0\n\t"
            "setnz %b[dirty]\n\t"
            : [dirty] "=&q" (is_dirty)
            : [s] "r" (sb), [d] "r" (db)
            : "ymm0", "ymm1", "ymm2", "cc"
        );
        if (is_dirty != 0u) {
            if (dirty_n >= OKIT_SSBO_DIFF_MAX_PRIMS) return OKIT_SSBO_DIFF_MAX_PRIMS + 1u;
            out_dirty[dirty_n++] = (uint32_t)i;
        }
    }
    return dirty_n;
}
#endif

static uint32_t okit_ssbo_diff_scan_hot(
    const okit_hot_prim * restrict src,
    const okit_hot_prim * restrict shadow_hot,
    size_t prim_count,
    uint32_t out_dirty[OKIT_SSBO_DIFF_MAX_PRIMS]
) {
    const uint8_t *src_b = (const uint8_t *)src;
    const uint8_t *shd_b = (const uint8_t *)shadow_hot;
#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
    const okit_cpu_caps *caps = okit_get_cpu_caps();
    if (caps->has_avx512) {
        return okit_ssbo_diff_scan_hot_avx512(src_b, shd_b, prim_count, out_dirty);
    }
    if (caps->has_avx2) {
        return okit_ssbo_diff_scan_hot_avx2(src_b, shd_b, prim_count, out_dirty);
    }
#endif
    uint32_t dirty_n = 0u;
    for (size_t i = 0u; i < prim_count; ++i) {
        if (okit_diff_hot_48b(src_b + i * 48u, shd_b + i * 48u) != 0u) {
            if (dirty_n >= OKIT_SSBO_DIFF_MAX_PRIMS) {
                return OKIT_SSBO_DIFF_MAX_PRIMS + 1u;
            }
            out_dirty[dirty_n++] = (uint32_t)i;
        }
    }
    return dirty_n;
}

static uint32_t okit_ssbo_diff_scan_cold(
    const okit_cold_ext * restrict src,
    const okit_cold_ext * restrict shadow_cold,
    size_t cold_count,
    uint32_t out_dirty[OKIT_SSBO_DIFF_MAX_PRIMS]
) {
    const uint8_t *src_b = (const uint8_t *)src;
    const uint8_t *shd_b = (const uint8_t *)shadow_cold;
#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
    const okit_cpu_caps *caps = okit_get_cpu_caps();
    if (caps->has_avx512) {
        return okit_ssbo_diff_scan_cold_avx512(src_b, shd_b, cold_count, out_dirty);
    }
    if (caps->has_avx2) {
        return okit_ssbo_diff_scan_cold_avx2(src_b, shd_b, cold_count, out_dirty);
    }
#endif
    uint32_t dirty_n = 0u;
    for (size_t i = 0u; i < cold_count; ++i) {
        if (okit_diff_cold_80b(src_b + i * 80u, shd_b + i * 80u) != 0u) {
            if (dirty_n >= OKIT_SSBO_DIFF_MAX_PRIMS) {
                return OKIT_SSBO_DIFF_MAX_PRIMS + 1u;
            }
            out_dirty[dirty_n++] = (uint32_t)i;
        }
    }
    return dirty_n;
}

static inline float okit_bits_to_f32_early(uint32_t u) {
    union {
        uint32_t u;
        float    f;
    } cvt;
    cvt.u = u;
    return cvt.f;
}

/* Expands canonical 48B hot + 80B cold records into 128B okit_pull_prim for legacy GL 3.3 / GLES 3.0. */
static void okit_expand_hotcold_to_pull(
    const okit_hot_prim * restrict hot_prims,
    size_t prim_count,
    const okit_cold_ext * restrict cold_exts,
    size_t cold_count,
    okit_pull_prim * restrict out_prims
) {
    for (size_t i = 0u; i < prim_count; ++i) {
        const okit_hot_prim *h = &hot_prims[i];
        float *f = out_prims[i].f;
        uint32_t fe = h->flags_and_ext;
        uint32_t flags_low = fe & 0xFFFu;
        uint32_t ext_idx = fe >> 12u;
        uint32_t kind = flags_low & OKIT_FLAG_KIND_MASK;

        f[4]  = h->bx;
        f[5]  = h->by;
        f[6]  = h->bw;
        f[7]  = h->bh;
        f[8]  = h->r;
        f[9]  = h->g;
        f[10] = h->b;
        f[11] = h->a;

        if (kind == OKIT_PRIM_PATH_TILE) {
            uint32_t bg_tag = (flags_low >> 3u) & 3u;
            int32_t pt_backdrop = 0;
            if ((flags_low & OKIT_FLAG_PATHTILE_EXTRA_BACKDROP) != 0u &&
                ext_idx != 0u && ext_idx < cold_count && cold_exts != NULL) {
                pt_backdrop = (int32_t)cold_exts[ext_idx].c[0];
            } else {
                pt_backdrop = (int32_t)h->aux;
            }
            uint32_t orig_flags = (flags_low & 0x3FFu)
                | (((uint32_t)(pt_backdrop + OKIT_PATHTILE_BACKDROP_BIAS) & 4095u)
                   << OKIT_PATHTILE_BACKDROP_SHIFT);
            f[0] = (float)orig_flags;
            if (bg_tag == 0u) {
                f[1] = 0.0f;
                f[2] = 0.0f;
                f[3] = 0.0f;
            } else {
                f[1] = h->aux;
                f[2] = okit_bits_to_f32_early(h->aux2);
                f[3] = okit_bits_to_f32_early(h->aux3);
            }
            if (ext_idx != 0u && (size_t)(ext_idx - 1u) < cold_count && cold_exts != NULL) {
                okit_copy_bytes(&f[12], &cold_exts[ext_idx - 1u].c[0], 20u * sizeof(float));
            } else {
                okit_zero_bytes(&f[12], 20u * sizeof(float));
            }
        } else if (kind == OKIT_PRIM_SPRITE && (flags_low & OKIT_FLAG_HOT_UV) != 0u) {
            f[0] = (float)(flags_low & ~OKIT_FLAG_HOT_UV);
            f[1] = 0.0f;
            f[2] = 0.0f;
            f[3] = 0.0f;
            okit_zero_bytes(&f[12], 8u * sizeof(float));
            f[20] = okit_bits_to_f32_early(okit_f16_to_f32_bits_sw((uint16_t)(h->aux2 & 0xFFFFu)));
            f[21] = okit_bits_to_f32_early(okit_f16_to_f32_bits_sw((uint16_t)(h->aux2 >> 16u)));
            f[22] = okit_bits_to_f32_early(okit_f16_to_f32_bits_sw((uint16_t)(h->aux3 & 0xFFFFu)));
            f[23] = okit_bits_to_f32_early(okit_f16_to_f32_bits_sw((uint16_t)(h->aux3 >> 16u)));
            f[24] = 1.0f;
            f[25] = 0.0f;
            f[26] = 0.0f;
            f[27] = 1.0f;
            f[28] = 0.0f;
            f[29] = 0.0f;
            f[30] = 0.0f;
            f[31] = 0.0f;
        } else {
            f[0] = (float)flags_low;
            f[1] = h->aux;
            f[2] = okit_bits_to_f32_early(h->aux2);
            f[3] = okit_bits_to_f32_early(h->aux3);
            if (ext_idx != 0u && (size_t)(ext_idx - 1u) < cold_count && cold_exts != NULL) {
                okit_copy_bytes(&f[12], &cold_exts[ext_idx - 1u].c[0], 20u * sizeof(float));
            } else if (kind == OKIT_PRIM_QUAD && (flags_low & OKIT_FLAG_UNIFORM_RADII) != 0u) {
                f[12] = h->aux;
                f[13] = h->aux;
                f[14] = h->aux;
                f[15] = h->aux;
                okit_zero_bytes(&f[16], 16u * sizeof(float));
            } else {
                okit_zero_bytes(&f[12], 20u * sizeof(float));
            }
        }
    }
}

static bool okit_ensure_ssbo_shadow_cap(okit_pull_renderer *r, size_t prim_count, size_t cold_count) {
    if (r->ssbo_shadow_hot_cap < prim_count) {
        size_t alloc_hot = r->ssbo_shadow_hot_cap == 0u ? 4096u : r->ssbo_shadow_hot_cap;
        while (alloc_hot < prim_count) {
            alloc_hot *= 2u;
        }
        okit_hot_prim *grown = (okit_hot_prim *)okit_c_realloc(
            r->ssbo_shadow_hot, alloc_hot * sizeof(okit_hot_prim)
        );
        if (grown == NULL) {
            return false;
        }
        r->ssbo_shadow_hot = grown;
        r->ssbo_shadow_hot_cap = alloc_hot;
    }
    if (cold_count > r->ssbo_shadow_cold_cap) {
        size_t alloc_cold = r->ssbo_shadow_cold_cap == 0u ? 256u : r->ssbo_shadow_cold_cap;
        while (alloc_cold < cold_count) {
            alloc_cold *= 2u;
        }
        okit_cold_ext *grown = (okit_cold_ext *)okit_c_realloc(
            r->ssbo_shadow_cold, alloc_cold * sizeof(okit_cold_ext)
        );
        if (grown == NULL) {
            return false;
        }
        r->ssbo_shadow_cold = grown;
        r->ssbo_shadow_cold_cap = alloc_cold;
    }
    return true;
}

static bool okit_head_sig_matches(const okit_pull_renderer *r, const okit_hot_prim *hot_prims, size_t prim_count) {
    if (!r->ssbo_has_head_sig || r->ssbo_head_sig_count != prim_count) {
        return false;
    }
    size_t check_n = prim_count < 4u ? prim_count : 4u;
    const uint8_t *sb = (const uint8_t *)hot_prims;
    const uint8_t *db = (const uint8_t *)r->ssbo_head_sig;
    for (size_t i = 0u; i < check_n; ++i) {
        if (okit_diff_hot_48b(sb + i * 48u, db + i * 48u) != 0u) {
            return false;
        }
    }
    return true;
}

static void okit_save_head_sig(okit_pull_renderer *r, const okit_hot_prim *hot_prims, size_t prim_count) {
    size_t check_n = prim_count < 4u ? prim_count : 4u;
    okit_copy_bytes(r->ssbo_head_sig, hot_prims, check_n * sizeof(okit_hot_prim));
    r->ssbo_head_sig_count = prim_count;
    r->ssbo_has_head_sig = true;
}

static bool okit_ensure_diff_ssbo_buffers(okit_pull_renderer *r, size_t hot_n, size_t cold_n, bool *hot_resized, bool *cold_resized) {
    if (hot_resized != NULL) *hot_resized = false;
    if (cold_resized != NULL) *cold_resized = false;
    if (r->ssbo_diff_hot == 0u) {
        r->gl.glGenBuffers(1, &r->ssbo_diff_hot);
    }
    if (r->ssbo_diff_cold == 0u) {
        r->gl.glGenBuffers(1, &r->ssbo_diff_cold);
    }
    if (r->ssbo_diff_hot == 0u || r->ssbo_diff_cold == 0u) {
        return false;
    }
    if (hot_n > r->ssbo_diff_hot_cap) {
        size_t alloc_cap = r->ssbo_diff_hot_cap == 0u ? 4096u : r->ssbo_diff_hot_cap;
        while (alloc_cap < hot_n) {
            alloc_cap *= 2u;
        }
        r->gl.glBindBuffer(OKIT_GL_COPY_WRITE_BUFFER, r->ssbo_diff_hot);
        r->gl.glBufferData(
            OKIT_GL_COPY_WRITE_BUFFER,
            (GLsizeiptr)(alloc_cap * sizeof(okit_hot_prim)),
            NULL,
            OKIT_GL_STATIC_DRAW
        );
        r->ssbo_diff_hot_cap = alloc_cap;
        if (hot_resized != NULL) *hot_resized = true;
    }
    size_t cold_alloc_need = cold_n > 0u ? cold_n : 1u;
    if (cold_alloc_need > r->ssbo_diff_cold_cap) {
        size_t alloc_cap = r->ssbo_diff_cold_cap == 0u ? 256u : r->ssbo_diff_cold_cap;
        while (alloc_cap < cold_alloc_need) {
            alloc_cap *= 2u;
        }
        r->gl.glBindBuffer(OKIT_GL_COPY_WRITE_BUFFER, r->ssbo_diff_cold);
        r->gl.glBufferData(
            OKIT_GL_COPY_WRITE_BUFFER,
            (GLsizeiptr)(alloc_cap * sizeof(okit_cold_ext)),
            NULL,
            OKIT_GL_STATIC_DRAW
        );
        r->ssbo_diff_cold_cap = alloc_cap;
        if (cold_resized != NULL) *cold_resized = true;
    }
    return true;
}

static bool okit_promote_active_slot_to_diff_ssbo(okit_pull_renderer *r) {
    if (r->ssbo_active_is_diff) {
        return true;
    }
    if (r->gl.glCopyBufferSubData == NULL) {
        return false;
    }
    size_t hot_n = r->ssbo_active_hot_count;
    size_t cold_n = r->ssbo_active_cold_count;
    if (!okit_ensure_diff_ssbo_buffers(r, hot_n, cold_n, NULL, NULL)) {
        return false;
    }

    r->gl.glBindBuffer(OKIT_GL_COPY_READ_BUFFER, r->ssbo_hot);
    r->gl.glBindBuffer(OKIT_GL_COPY_WRITE_BUFFER, r->ssbo_diff_hot);
    r->gl.glCopyBufferSubData(
        OKIT_GL_COPY_READ_BUFFER,
        OKIT_GL_COPY_WRITE_BUFFER,
        (GLintptr)r->ssbo_active_hot_off,
        0,
        (GLsizeiptr)(hot_n * sizeof(okit_hot_prim))
    );
    if (cold_n > 0u) {
        r->gl.glBindBuffer(OKIT_GL_COPY_READ_BUFFER, r->ssbo_cold);
        r->gl.glBindBuffer(OKIT_GL_COPY_WRITE_BUFFER, r->ssbo_diff_cold);
        r->gl.glCopyBufferSubData(
            OKIT_GL_COPY_READ_BUFFER,
            OKIT_GL_COPY_WRITE_BUFFER,
            (GLintptr)r->ssbo_active_cold_off,
            0,
            (GLsizeiptr)(cold_n * sizeof(okit_cold_ext))
        );
    }
    r->gl.glBindBuffer(OKIT_GL_COPY_READ_BUFFER, 0u);
    r->gl.glBindBuffer(OKIT_GL_COPY_WRITE_BUFFER, 0u);
    /* Fence both any prior streaming draw and this GPU-side glCopyBufferSubData read from
     * the persistent coherent ring before switching active state to VRAM diff buffers. */
    r->ssbo_active_needs_fence = true;
    okit_ssbo_push_active_fence(r);
    okit_ssbo_flush_pending_fence(r);
    r->ssbo_active_is_diff = true;
    return true;
}

static size_t okit_upload_vram_span_diff(
    okit_pull_renderer *r,
    GLuint buf,
    const uint8_t *src_b,
    uint8_t *dst_b,
    size_t byte_len,
    size_t prev_bytes,
    bool force_full
) {
    if (byte_len == 0u) {
        return 0u;
    }
    if (force_full) {
        okit_copy_bytes_fast(dst_b, src_b, byte_len);
        r->gl.glBindBuffer(OKIT_GL_COPY_WRITE_BUFFER, buf);
        r->gl.glBufferSubData(OKIT_GL_COPY_WRITE_BUFFER, 0, (GLsizeiptr)byte_len, dst_b);
        r->gl.glBindBuffer(OKIT_GL_COPY_WRITE_BUFFER, 0u);
        return byte_len;
    }
    size_t common_bytes = byte_len < prev_bytes ? byte_len : prev_bytes;
    bool has_dirty = false;
    size_t first_dirty = 0u;
    size_t last_dirty = 0u;
    if (common_bytes > 0u) {
#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
        if (okit_get_cpu_caps()->has_avx2) {
            has_dirty = okit_find_dirty_span_avx2(src_b, dst_b, common_bytes, &first_dirty, &last_dirty);
        } else
#endif
        {
            size_t off = 0u;
            while (off + 8u <= common_bytes) {
                if (okit_load_u64(src_b + off) != okit_load_u64(dst_b + off)) {
                    has_dirty = true;
                    first_dirty = off;
                    break;
                }
                off += 8u;
            }
            if (has_dirty) {
                size_t end = common_bytes;
                while (end >= first_dirty + 8u && okit_load_u64(src_b + end - 8u) == okit_load_u64(dst_b + end - 8u)) {
                    end -= 8u;
                }
                last_dirty = end;
            }
        }
        if (has_dirty) {
            okit_copy_bytes_fast(dst_b + first_dirty, src_b + first_dirty, last_dirty - first_dirty);
        }
    }
    if (byte_len > common_bytes) {
        okit_copy_bytes_fast(dst_b + common_bytes, src_b + common_bytes, byte_len - common_bytes);
        if (!has_dirty) {
            has_dirty = true;
            first_dirty = common_bytes;
        }
        last_dirty = byte_len;
    }
    if (!has_dirty) {
        return 0u;
    }
    size_t dirty_bytes = last_dirty - first_dirty;
    r->gl.glBindBuffer(OKIT_GL_COPY_WRITE_BUFFER, buf);
    r->gl.glBufferSubData(
        OKIT_GL_COPY_WRITE_BUFFER,
        (GLintptr)first_dirty,
        (GLsizeiptr)dirty_bytes,
        dst_b + first_dirty
    );
    r->gl.glBindBuffer(OKIT_GL_COPY_WRITE_BUFFER, 0u);
    return dirty_bytes;
}

static size_t okit_upload_prims_vram_diff_ssbo(
    okit_pull_renderer *r,
    const okit_hot_prim *hot_prims,
    size_t prim_count,
    const okit_cold_ext *cold_exts,
    size_t cold_count
) {
    bool hot_resized = false, cold_resized = false;
    if (!okit_ensure_diff_ssbo_buffers(r, prim_count, cold_count, &hot_resized, &cold_resized) ||
        !okit_ensure_ssbo_shadow_cap(r, prim_count, cold_count)) {
        return 0u;
    }
    if (r->ssbo_active_needs_fence) {
        okit_ssbo_push_active_fence(r);
    }
    bool prev_valid = r->ssbo_active_is_diff && r->ssbo_shadow_valid;
    size_t bytes = 0u;
    bytes += okit_upload_vram_span_diff(
        r,
        r->ssbo_diff_hot,
        (const uint8_t *)hot_prims,
        (uint8_t *)r->ssbo_shadow_hot,
        prim_count * sizeof(okit_hot_prim),
        prev_valid ? r->ssbo_shadow_prim_count * sizeof(okit_hot_prim) : 0u,
        !prev_valid || hot_resized
    );
    if (cold_count > 0u && cold_exts != NULL) {
        bytes += okit_upload_vram_span_diff(
            r,
            r->ssbo_diff_cold,
            (const uint8_t *)cold_exts,
            (uint8_t *)r->ssbo_shadow_cold,
            cold_count * sizeof(okit_cold_ext),
            prev_valid ? r->ssbo_shadow_cold_count * sizeof(okit_cold_ext) : 0u,
            !prev_valid || cold_resized
        );
    }
    r->ssbo_active_is_diff = true;
    r->ssbo_active_hot_count = prim_count;
    r->ssbo_active_cold_count = cold_count;
    r->ssbo_shadow_prim_count = prim_count;
    r->ssbo_shadow_cold_count = cold_count;
    r->ssbo_shadow_valid = true;
    r->ssbo_stream_streak = 0u;
    r->uploaded_prim_texels = 0u;
    okit_save_head_sig(r, hot_prims, prim_count);
    return bytes;
}

static size_t okit_upload_prims_ssbo(
    okit_pull_renderer *r,
    const okit_hot_prim *hot_prims,
    size_t prim_count,
    const okit_cold_ext *cold_exts,
    size_t cold_count,
    bool prefer_vram_diff
) {
    if (prim_count == 0u || hot_prims == NULL) {
        return 0u;
    }
    if (prefer_vram_diff) {
        return okit_upload_prims_vram_diff_ssbo(r, hot_prims, prim_count, cold_exts, cold_count);
    }

    /* Reset streaming streak when prim_count changes or head primitives stop moving. */
    if (r->ssbo_stream_streak >= 2u && okit_head_sig_matches(r, hot_prims, prim_count)) {
        r->ssbo_stream_streak = 0u;
    }
    if (prim_count != r->ssbo_shadow_prim_count || cold_count != r->ssbo_shadow_cold_count) {
        r->ssbo_shadow_valid = false;
        r->ssbo_stream_streak = 0u;
    }

    /* Fast differential path: scan single 48B hot (+ 80B cold when present) shadow directly. */
    if (r->ssbo_shadow_valid &&
        prim_count == r->ssbo_shadow_prim_count &&
        cold_count == r->ssbo_shadow_cold_count &&
        r->ssbo_active_hot_count == prim_count &&
        r->ssbo_active_cold_count == cold_count &&
        r->ssbo_shadow_hot != NULL &&
        (cold_count == 0u || (cold_exts != NULL && r->ssbo_shadow_cold != NULL))) {
        uint32_t hot_dirty_idx[OKIT_SSBO_DIFF_MAX_PRIMS];
        uint32_t hot_dirty_n = okit_ssbo_diff_scan_hot(hot_prims, r->ssbo_shadow_hot, prim_count, hot_dirty_idx);
        uint32_t cold_dirty_idx[OKIT_SSBO_DIFF_MAX_PRIMS];
        uint32_t cold_dirty_n = 0u;
        if (hot_dirty_n <= OKIT_SSBO_DIFF_MAX_PRIMS && cold_count > 0u) {
            cold_dirty_n = okit_ssbo_diff_scan_cold(cold_exts, r->ssbo_shadow_cold, cold_count, cold_dirty_idx);
        }
        if (hot_dirty_n == 0u && cold_dirty_n == 0u) {
            r->ssbo_stream_streak = 0u;
            return 0u;
        }
        if (hot_dirty_n <= OKIT_SSBO_DIFF_MAX_PRIMS &&
            cold_dirty_n <= OKIT_SSBO_DIFF_MAX_PRIMS &&
            r->gl.glCopyBufferSubData != NULL &&
            okit_promote_active_slot_to_diff_ssbo(r)) {
            size_t patched_bytes = 0u;
            if (hot_dirty_n > 0u) {
                r->gl.glBindBuffer(OKIT_GL_COPY_WRITE_BUFFER, r->ssbo_diff_hot);
                for (uint32_t k = 0u; k < hot_dirty_n; ++k) {
                    uint32_t idx = hot_dirty_idx[k];
                    const uint8_t *nh = (const uint8_t *)&hot_prims[idx];
                    const uint8_t *oh = (const uint8_t *)&r->ssbo_shadow_hot[idx];
                    bool d0 = okit_texel_diff_u64(nh + 0u,  oh + 0u);
                    bool d1 = okit_texel_diff_u64(nh + 16u, oh + 16u);
                    bool d2 = okit_texel_diff_u64(nh + 32u, oh + 32u);
                    if (d0 || d1 || d2) {
                        uint32_t sub_start = d0 ? 0u : (d1 ? 16u : 32u);
                        uint32_t sub_end   = d2 ? 48u : (d1 ? 32u : 16u);
                        uint32_t sub_len   = sub_end - sub_start;
                        r->gl.glBufferSubData(
                            OKIT_GL_COPY_WRITE_BUFFER,
                            (GLintptr)((size_t)idx * sizeof(okit_hot_prim) + sub_start),
                            (GLsizeiptr)sub_len,
                            nh + sub_start
                        );
                        patched_bytes += sub_len;
                    }
                    r->ssbo_shadow_hot[idx] = hot_prims[idx];
                }
            }
            if (cold_dirty_n > 0u) {
                r->gl.glBindBuffer(OKIT_GL_COPY_WRITE_BUFFER, r->ssbo_diff_cold);
                for (uint32_t k = 0u; k < cold_dirty_n; ++k) {
                    uint32_t idx = cold_dirty_idx[k];
                    const uint8_t *nc = (const uint8_t *)&cold_exts[idx];
                    const uint8_t *oc = (const uint8_t *)&r->ssbo_shadow_cold[idx];
                    uint32_t first = 80u, last = 0u;
                    for (uint32_t off = 0u; off < 80u; off += 16u) {
                        if (okit_texel_diff_u64(nc + off, oc + off)) {
                            if (first == 80u) first = off;
                            last = off + 16u;
                        }
                    }
                    if (first < last) {
                        uint32_t sub_len = last - first;
                        r->gl.glBufferSubData(
                            OKIT_GL_COPY_WRITE_BUFFER,
                            (GLintptr)((size_t)idx * sizeof(okit_cold_ext) + first),
                            (GLsizeiptr)sub_len,
                            nc + first
                        );
                        patched_bytes += sub_len;
                    }
                    r->ssbo_shadow_cold[idx] = cold_exts[idx];
                }
            }
            r->gl.glBindBuffer(OKIT_GL_COPY_WRITE_BUFFER, 0u);
            r->uploaded_prim_texels = 0u;
            okit_save_head_sig(r, hot_prims, prim_count);
            r->ssbo_stream_streak = 0u;
            return patched_bytes;
        }
        if (hot_dirty_n > OKIT_SSBO_DIFF_MAX_PRIMS || cold_dirty_n > OKIT_SSBO_DIFF_MAX_PRIMS) {
            r->ssbo_stream_streak += 1u;
        }
    }

    /* Full streaming bump-ring upload: direct copy to WC persistent SSBOs (zero repack). */
    if (r->ssbo_active_needs_fence) {
        okit_ssbo_push_active_fence(r);
    }
    size_t align = r->ssbo_align < 256u ? 256u : r->ssbo_align;
    size_t hot_bytes = prim_count * sizeof(okit_hot_prim);
    size_t hot_need = okit_align_up(hot_bytes, align);
    size_t ring_mult = (hot_need <= 512u * 1024u) ? 16u : 8u;
    if (hot_need * ring_mult > r->ssbo_hot_buf_bytes) {
        size_t new_bytes = r->ssbo_hot_buf_bytes == 0u ? OKIT_INITIAL_HOT_BUF_BYTES : r->ssbo_hot_buf_bytes;
        while (new_bytes < hot_need * ring_mult) {
            new_bytes *= 2u;
        }
        okit_ssbo_wait_all_fences(r);
        okit_ssbo_release_buf(r, &r->ssbo_hot, &r->map_hot);
        if (!okit_ssbo_alloc_buf(r, &r->ssbo_hot, &r->map_hot, new_bytes, &r->ssbo_hot_buf_bytes)) {
            okit_ssbo_destroy_buffers(r);
            r->use_ssbo = false;
            return 0u;
        }
        r->ssbo_hot_write_off = 0u;
    }

    size_t hot_off = r->ssbo_hot_write_off;
    if (hot_off + hot_need > r->ssbo_hot_buf_bytes) {
        hot_off = 0u;
    }
    okit_ssbo_wait_range(r, false, hot_off, hot_off + hot_need);
    okit_copy_bytes_fast(r->map_hot + hot_off, hot_prims, hot_bytes);

    size_t cold_off = r->ssbo_cold_write_off;
    size_t cold_bytes = cold_count * sizeof(okit_cold_ext);
    if (cold_count > 0u && cold_exts != NULL) {
        size_t cold_need = okit_align_up(cold_bytes, align);
        if (cold_need * 2u > r->ssbo_cold_buf_bytes) {
            size_t new_cold_bytes = r->ssbo_cold_buf_bytes == 0u ? OKIT_INITIAL_COLD_BUF_BYTES : r->ssbo_cold_buf_bytes;
            while (new_cold_bytes < cold_need * 2u) {
                new_cold_bytes *= 2u;
            }
            okit_ssbo_wait_all_fences(r);
            okit_ssbo_release_buf(r, &r->ssbo_cold, &r->map_cold);
            if (!okit_ssbo_alloc_buf(r, &r->ssbo_cold, &r->map_cold, new_cold_bytes, &r->ssbo_cold_buf_bytes)) {
                okit_ssbo_destroy_buffers(r);
                r->use_ssbo = false;
                return 0u;
            }
            r->ssbo_cold_write_off = 0u;
        }
        cold_off = r->ssbo_cold_write_off;
        if (cold_off + cold_need > r->ssbo_cold_buf_bytes) {
            cold_off = 0u;
        }
        okit_ssbo_wait_range(r, true, cold_off, cold_off + cold_need);
        okit_copy_bytes_fast(r->map_cold + cold_off, cold_exts, cold_bytes);
        r->ssbo_cold_write_off = cold_off + cold_need;
        if (r->ssbo_cold_write_off >= r->ssbo_cold_buf_bytes) {
            r->ssbo_cold_write_off = 0u;
        }
    }

    bool want_shadow = (r->ssbo_stream_streak < 2u);
    if (want_shadow && okit_ensure_ssbo_shadow_cap(r, prim_count, cold_count)) {
        okit_copy_bytes_fast(r->ssbo_shadow_hot, hot_prims, hot_bytes);
        if (cold_count > 0u && cold_exts != NULL) {
            okit_copy_bytes_fast(r->ssbo_shadow_cold, cold_exts, cold_bytes);
        }
        r->ssbo_shadow_prim_count = prim_count;
        r->ssbo_shadow_cold_count = cold_count;
        r->ssbo_shadow_valid = true;
        r->uploaded_prim_texels = 0u;
    } else {
        r->ssbo_shadow_valid = false;
    }
    okit_save_head_sig(r, hot_prims, prim_count);

    r->ssbo_active_is_diff = false;
    r->ssbo_active_hot_off = hot_off;
    r->ssbo_active_cold_off = cold_off;
    r->ssbo_active_hot_count = prim_count;
    r->ssbo_active_cold_count = cold_count;
    r->ssbo_hot_write_off = hot_off + hot_need;
    if (r->ssbo_hot_write_off >= r->ssbo_hot_buf_bytes) {
        r->ssbo_hot_write_off = 0u;
    }
    return hot_bytes + cold_bytes;
}

static size_t okit_upload_prims(
    okit_pull_renderer *r,
    const okit_hot_prim *hot_prims,
    size_t prim_count,
    const okit_cold_ext *cold_exts,
    size_t cold_count,
    bool prefer_vram_diff
) {
    if (prim_count == 0 || hot_prims == NULL) {
        return 0;
    }
    if (r->use_ssbo) {
        size_t bytes = okit_upload_prims_ssbo(r, hot_prims, prim_count, cold_exts, cold_count, prefer_vram_diff);
        if (r->use_ssbo) {
            r->active_prim_is_ssbo = true;
            return bytes;
        }
    }
    r->active_prim_is_ssbo = false;
    r->ssbo_shadow_valid = false;
    r->ssbo_stream_streak = 0u;
    okit_ensure_prim_tex(r);

    if (prim_count > r->tex_expand_prims_cap) {
        size_t alloc_cap = r->tex_expand_prims_cap == 0u ? 1024u : r->tex_expand_prims_cap;
        while (alloc_cap < prim_count) {
            alloc_cap *= 2u;
        }
        okit_pull_prim *grown = (okit_pull_prim *)okit_c_realloc(
            r->tex_expand_prims, alloc_cap * sizeof(okit_pull_prim)
        );
        if (grown == NULL) {
            return 0u;
        }
        r->tex_expand_prims = grown;
        r->tex_expand_prims_cap = alloc_cap;
    }
    okit_expand_hotcold_to_pull(hot_prims, prim_count, cold_exts, cold_count, r->tex_expand_prims);
    const okit_pull_prim *prims = r->tex_expand_prims;

    size_t total_texels = prim_count * OKIT_PRIM_TEXELS;
    size_t needed_rows = (total_texels + OKIT_PRIM_TEX_WIDTH - 1u) >> OKIT_PRIM_TEX_WIDTH_SHIFT;

    if (needed_rows > r->prim_tex_height) {
        size_t alloc_rows = r->prim_tex_height == 0 ? needed_rows : r->prim_tex_height;
        while (alloc_rows < needed_rows) {
            alloc_rows *= 2u;
        }
        size_t alloc_floats = alloc_rows * OKIT_PRIM_TEX_WIDTH * 4u;
        if (r->shadow_prims_cap_floats < alloc_floats) {
            float *grown = (float *)okit_c_realloc(r->shadow_prims, alloc_floats * sizeof(float));
            if (grown == NULL) {
                return 0;
            }
            okit_zero_bytes(
                grown + r->shadow_prims_cap_floats,
                (alloc_floats - r->shadow_prims_cap_floats) * sizeof(float)
            );
            r->shadow_prims = grown;
            r->shadow_prims_cap_floats = alloc_floats;
        }
        okit_copy_bytes_fast(r->shadow_prims, prims, prim_count * sizeof(okit_pull_prim));
        r->uploaded_prim_texels = total_texels;

        okit_gl_bind_tex(r, OKIT_GL_TEXTURE0, r->prim_tex);
        r->gl.glPixelStorei(OKIT_GL_UNPACK_ALIGNMENT, 4);
        /* Allocate storage with NULL, then upload ONLY active primitives (no trailing padding). */
        r->gl.glTexImage2D(
            OKIT_GL_TEXTURE_2D, 0, OKIT_GL_RGBA32F,
            (GLsizei)OKIT_PRIM_TEX_WIDTH, (GLsizei)alloc_rows, 0,
            OKIT_GL_RGBA, OKIT_GL_FLOAT, NULL
        );
        r->prim_tex_height = alloc_rows;

        size_t full_rows = total_texels >> OKIT_PRIM_TEX_WIDTH_SHIFT;
        size_t tail_texels = total_texels & (OKIT_PRIM_TEX_WIDTH - 1u);
        if (full_rows > 0) {
            r->gl.glTexSubImage2D(
                OKIT_GL_TEXTURE_2D, 0, 0, 0,
                (GLsizei)OKIT_PRIM_TEX_WIDTH, (GLsizei)full_rows,
                OKIT_GL_RGBA, OKIT_GL_FLOAT, r->shadow_prims
            );
        }
        if (tail_texels > 0) {
            size_t row_off = full_rows * OKIT_PRIM_TEX_WIDTH * 4u;
            r->gl.glTexSubImage2D(
                OKIT_GL_TEXTURE_2D, 0, 0, (GLint)full_rows,
                (GLsizei)tail_texels, 1,
                OKIT_GL_RGBA, OKIT_GL_FLOAT, r->shadow_prims + row_off
            );
        }
        return prim_count * sizeof(okit_pull_prim);
    }

    okit_texel_span spans[OKIT_PRIM_MAX_DIRTY_SPANS];
    uint32_t span_count = okit_diff_prim_texels_word_wide(r, prims, (uint32_t)total_texels, spans);
    if (span_count == 0u) {
        return 0;
    }
    return okit_upload_dirty_spans(r, spans, span_count, (uint32_t)total_texels);
}

static size_t okit_upload_path_verts(
    okit_pull_renderer *r,
    const okit_path_vertex *verts,
    size_t vert_count
) {
    if (vert_count == 0 || verts == NULL) {
        return 0;
    }
    okit_ensure_path_vbo(r);
    size_t float_count = vert_count * OKIT_PATH_VERTEX_FLOATS;
    size_t byte_len = float_count * sizeof(float);
    const float *src = (const float *)verts;

    if (byte_len > r->path_vbo_cap_bytes) {
        size_t new_cap = r->path_vbo_cap_bytes == 0 ? OKIT_INITIAL_PATH_VBO_BYTES : r->path_vbo_cap_bytes;
        while (new_cap < byte_len) {
            new_cap *= 2u;
        }
        size_t cap_floats = new_cap / sizeof(float);
        if (r->shadow_path_cap_floats < cap_floats) {
            float *grown = (float *)okit_c_realloc(r->shadow_path_verts, new_cap);
            if (grown == NULL) {
                return 0;
            }
            r->shadow_path_verts = grown;
            r->shadow_path_cap_floats = cap_floats;
        }
        okit_copy_bytes(r->shadow_path_verts, src, byte_len);
        r->uploaded_path_floats = float_count;

        r->gl.glBindBuffer(OKIT_GL_ARRAY_BUFFER, r->path_vbo);
        r->gl.glBufferData(OKIT_GL_ARRAY_BUFFER, (GLsizeiptr)new_cap, NULL, OKIT_GL_DYNAMIC_DRAW);
        r->gl.glBufferSubData(OKIT_GL_ARRAY_BUFFER, 0, (GLsizeiptr)byte_len, r->shadow_path_verts);
        r->path_vbo_cap_bytes = new_cap;
        return byte_len;
    }

    size_t common = float_count < r->uploaded_path_floats ? float_count : r->uploaded_path_floats;
    bool has_dirty = false;
    size_t first_dirty = 0;
    size_t last_dirty = 0;

    size_t common_pairs = common & ~(size_t)1u;
    const uint8_t *src_b = (const uint8_t *)src;
    uint8_t *dst_b = (uint8_t *)r->shadow_path_verts;
    for (size_t i = 0; i < common_pairs; i += 2u) {
        uint64_t s = okit_load_u64(src_b + i * 4u);
        uint64_t d = okit_load_u64(dst_b + i * 4u);
        if (s != d) {
            okit_store_u64(dst_b + i * 4u, s);
            if (!has_dirty) {
                has_dirty = true;
                first_dirty = i;
            }
            last_dirty = i + 1u;
        }
    }
    if (common > common_pairs) {
        size_t i = common_pairs;
        if (okit_f32_bits(r->shadow_path_verts[i]) != okit_f32_bits(src[i])) {
            r->shadow_path_verts[i] = src[i];
            if (!has_dirty) {
                has_dirty = true;
                first_dirty = i;
            }
            last_dirty = i;
        }
    }
    if (float_count > common) {
        okit_copy_bytes(
            r->shadow_path_verts + common,
            src + common,
            (float_count - common) * sizeof(float)
        );
        if (!has_dirty) {
            has_dirty = true;
            first_dirty = common;
        }
        last_dirty = float_count - 1u;
        r->uploaded_path_floats = float_count;
    }

    if (!has_dirty) {
        return 0;
    }
    size_t dirty_floats = last_dirty - first_dirty + 1u;
    size_t dirty_bytes = dirty_floats * sizeof(float);
    r->gl.glBindBuffer(OKIT_GL_ARRAY_BUFFER, r->path_vbo);
    r->gl.glBufferSubData(
        OKIT_GL_ARRAY_BUFFER,
        (GLintptr)(first_dirty * sizeof(float)),
        (GLsizeiptr)dirty_bytes,
        r->shadow_path_verts + first_dirty
    );
    return dirty_bytes;
}

/* =========================================================================
 * Draw Execution (Unified Pull Uber + Pull PathTile + Path VBO)
 * ========================================================================= */

static void okit_set_program_uniforms(
    const okit_gl_fns *gl,
    okit_prog_state *ps,
    float vp_w,
    float vp_h,
    bool has_aa,
    float aa_half_pixel,
    bool has_base,
    GLint base_prim
) {
    if (!ps->has_cached_vp ||
        okit_f32_bits(ps->cached_vp_w) != okit_f32_bits(vp_w) ||
        okit_f32_bits(ps->cached_vp_h) != okit_f32_bits(vp_h)) {
        gl->glUniform2f(ps->u_viewport, vp_w, vp_h);
        ps->has_cached_vp = true;
        ps->cached_vp_w = vp_w;
        ps->cached_vp_h = vp_h;
    }
    if (has_aa && ps->u_aa_half_pixel >= 0) {
        if (!ps->has_cached_aa || okit_f32_bits(ps->cached_aa) != okit_f32_bits(aa_half_pixel)) {
            gl->glUniform1f(ps->u_aa_half_pixel, aa_half_pixel);
            ps->has_cached_aa = true;
            ps->cached_aa = aa_half_pixel;
        }
    }
    if (has_base && ps->u_base_prim >= 0) {
        if (!ps->has_cached_base || ps->cached_base != base_prim) {
            gl->glUniform1i(ps->u_base_prim, base_prim);
            ps->has_cached_base = true;
            ps->cached_base = base_prim;
        }
    }
}

static void okit_bind_prim_source(okit_pull_renderer *r) {
    if (r->active_prim_is_ssbo) {
        size_t hot_len = (r->ssbo_active_hot_count > 0u ? r->ssbo_active_hot_count : 1u) * sizeof(okit_hot_prim);
        if (r->ssbo_active_is_diff) {
            okit_gl_bind_ssbo_range(r, 0u, r->ssbo_diff_hot, 0, (GLsizeiptr)hot_len);
            if (r->ssbo_active_cold_count > 0u) {
                size_t cold_len = r->ssbo_active_cold_count * sizeof(okit_cold_ext);
                okit_gl_bind_ssbo_range(r, 1u, r->ssbo_diff_cold, 0, (GLsizeiptr)cold_len);
            }
        } else {
            okit_gl_bind_ssbo_range(r, 0u, r->ssbo_hot, (GLintptr)r->ssbo_active_hot_off, (GLsizeiptr)hot_len);
            if (r->ssbo_active_cold_count > 0u) {
                size_t cold_len = r->ssbo_active_cold_count * sizeof(okit_cold_ext);
                okit_gl_bind_ssbo_range(r, 1u, r->ssbo_cold, (GLintptr)r->ssbo_active_cold_off, (GLsizeiptr)cold_len);
            }
        }
    } else {
        okit_gl_bind_tex(r, OKIT_GL_TEXTURE0, r->prim_tex);
    }
}

static size_t okit_draw_ops(
    okit_pull_renderer *r,
    const okit_viewport *vp,
    const okit_draw_op *ops,
    size_t op_count
) {
    if (op_count == 0 || ops == NULL) {
        return 0;
    }

    float scale = vp->scale_factor < 0.5f ? 0.5f : vp->scale_factor;
    float aa_half_pixel = 0.5f / scale;

    if (!r->gl_state_owned) {
        okit_invalidate_gl_state_internal(r);
    }
    bool   prim_bound       = false;
    bool   curve_ssbo_bound = false;

    GLuint transient_empty_vao = 0;
    GLuint transient_path_vao  = 0;
    size_t draw_calls = 0;

    for (size_t i = 0; i < op_count; ++i) {
        const okit_draw_op *op = &ops[i];
        if (op->count == 0) {
            continue;
        }

        if (op->kind == OKIT_DRAW_UBER) {
            if (!prim_bound) {
                okit_bind_prim_source(r);
                prim_bound = true;
            }
            GLuint tex1 = op->texture != 0 ? op->texture : r->dummy_tex;
            okit_gl_bind_tex(r, OKIT_GL_TEXTURE1, tex1);
            okit_prog_state *uber_ps;
            if (r->active_prim_is_ssbo) {
                uber_ps = &r->prog_uber_ssbo;
            } else {
                if (!okit_ensure_prog_uber(r)) {
                    continue;
                }
                uber_ps = &r->prog_uber;
            }
            okit_gl_use_program(r, uber_ps->program);
            okit_set_program_uniforms(
                &r->gl, uber_ps,
                vp->logical_w, vp->logical_h,
                true, aa_half_pixel,
                true, (GLint)op->start
            );
            GLuint vao = r->shared_gl_context ? r->empty_vao : transient_empty_vao;
            if (vao == 0) {
                r->gl.glGenVertexArrays(1, &transient_empty_vao);
                vao = transient_empty_vao;
            }
            okit_gl_bind_vao(r, vao);
            r->gl.glDrawArraysInstanced(OKIT_GL_TRIANGLES, 0, 6, (GLsizei)op->count);
            draw_calls += 1u;
        } else if (op->kind == OKIT_DRAW_PATH_TILE) {
            if (!prim_bound) {
                okit_bind_prim_source(r);
                prim_bound = true;
            }
            okit_prog_state *pt_ps;
            if (r->active_prim_is_ssbo) {
                if (!okit_ensure_prog_path_tile_ssbo(r)) {
                    continue;
                }
                if (r->curve_ssbo == 0u) {
                    okit_path_curve dummy_curve;
                    okit_zero_bytes(&dummy_curve, sizeof(dummy_curve));
                    r->gl.glGenBuffers(1, &r->curve_ssbo);
                    if (r->curve_ssbo == 0u) {
                        continue;
                    }
                    r->gl.glBindBuffer(OKIT_GL_SHADER_STORAGE_BUFFER, r->curve_ssbo);
                    r->gl.glBufferData(
                        OKIT_GL_SHADER_STORAGE_BUFFER,
                        (GLsizeiptr)sizeof(okit_path_curve),
                        &dummy_curve,
                        OKIT_GL_DYNAMIC_DRAW
                    );
                    r->gl.glBindBuffer(OKIT_GL_SHADER_STORAGE_BUFFER, 0u);
                    r->curve_ssbo_cap_bytes = sizeof(okit_path_curve);
                    r->cached_ssbo_buf[2] = 0u;
                }
                if (!curve_ssbo_bound) {
                    size_t cbytes = (r->uploaded_curve_count > 0u ? r->uploaded_curve_count : 1u) * sizeof(okit_path_curve);
                    if (cbytes > r->curve_ssbo_cap_bytes) {
                        cbytes = r->curve_ssbo_cap_bytes;
                    }
                    okit_gl_bind_ssbo_range(r, 2u, r->curve_ssbo, 0, (GLsizeiptr)cbytes);
                    curve_ssbo_bound = true;
                }
                pt_ps = &r->prog_path_tile_ssbo;
            } else {
                if (!okit_ensure_prog_path_tile(r)) {
                    continue;
                }
                okit_gl_bind_tex(r, OKIT_GL_TEXTURE1, r->curve_tex);
                pt_ps = &r->prog_path_tile;
            }
            okit_gl_use_program(r, pt_ps->program);
            okit_set_program_uniforms(
                &r->gl, pt_ps,
                vp->phys_w, vp->phys_h,
                false, 0.0f,
                true, (GLint)op->start
            );
            GLuint vao = r->shared_gl_context ? r->empty_vao : transient_empty_vao;
            if (vao == 0) {
                r->gl.glGenVertexArrays(1, &transient_empty_vao);
                vao = transient_empty_vao;
            }
            okit_gl_bind_vao(r, vao);
            r->gl.glDrawArraysInstanced(OKIT_GL_TRIANGLES, 0, 6, (GLsizei)op->count);
            draw_calls += 1u;
        } else if (op->kind == OKIT_DRAW_PATH) {
            if (!okit_ensure_prog_path(r)) {
                continue;
            }
            okit_gl_use_program(r, r->prog_path.program);
            okit_set_program_uniforms(
                &r->gl, &r->prog_path,
                vp->logical_w, vp->logical_h,
                true, aa_half_pixel,
                false, 0
            );
            GLuint vao = r->shared_gl_context ? r->path_vao : transient_path_vao;
            if (vao == 0) {
                r->gl.glGenVertexArrays(1, &transient_path_vao);
                r->gl.glBindVertexArray(transient_path_vao);
                okit_bind_path_vertex_layout(&r->gl, r->path_vbo);
                vao = transient_path_vao;
                r->cached_vao = vao;
            } else {
                okit_gl_bind_vao(r, vao);
            }
            r->gl.glDrawArrays(OKIT_GL_TRIANGLES, (GLint)op->start, (GLsizei)op->count);
            draw_calls += 1u;
        }
    }

    if (r->active_prim_is_ssbo && prim_bound && !r->ssbo_active_is_diff) {
        r->ssbo_active_needs_fence = true;
    }
    if (!r->gl_state_owned) {
        if (r->cached_vao != 0u) {
            r->gl.glBindVertexArray(0u);
        }
        if (transient_empty_vao != 0u) {
            r->gl.glDeleteVertexArrays(1, &transient_empty_vao);
        }
        if (transient_path_vao != 0u) {
            r->gl.glDeleteVertexArrays(1, &transient_path_vao);
        }
        if (r->cached_prog != 0u) {
            r->gl.glUseProgram(0u);
        }
        /* Restore GL_TEXTURE0 so legacy callers calling glBindTexture without glActiveTexture stay safe. */
        r->gl.glActiveTexture(OKIT_GL_TEXTURE0);
        okit_invalidate_gl_state_internal(r);
    }
    return draw_calls;
}

static void okit_save_retained_ops(
    okit_pull_renderer *r,
    const okit_retained_key *key,
    const okit_draw_op *ops,
    size_t op_count
) {
    if (op_count > r->retained_op_cap) {
        okit_draw_op *grown = (okit_draw_op *)okit_c_realloc(
            r->retained_ops, op_count * sizeof(okit_draw_op)
        );
        if (grown == NULL) {
            r->has_retained = false;
            return;
        }
        r->retained_ops = grown;
        r->retained_op_cap = op_count;
    }
    if (op_count > 0 && ops != NULL) {
        okit_copy_bytes(r->retained_ops, ops, op_count * sizeof(okit_draw_op));
    }
    r->retained_key = *key;
    r->retained_op_count = op_count;
    r->has_retained = true;
}

okit_submit_stats okit_pull_submit_batch(
    okit_pull_renderer *r,
    const okit_viewport *vp,
    const okit_hot_prim *hot_prims,
    size_t prim_count,
    const okit_cold_ext *cold_exts,
    size_t cold_count,
    const okit_path_vertex *path_verts,
    size_t path_vert_count,
    const okit_draw_op *ops,
    size_t op_count,
    const okit_retained_key *retain_key
) {
    okit_submit_stats stats;
    stats.draw_calls = 0;
    stats.instance_bytes = 0;

    if (r == NULL || vp == NULL) {
        return stats;
    }
    r->has_retained = false;

    bool has_uber = false;
    bool has_path_tile = false;
    for (size_t i = 0; i < op_count; ++i) {
        if (ops != NULL && ops[i].count > 0u) {
            if (ops[i].kind == OKIT_DRAW_UBER) {
                has_uber = true;
            } else if (ops[i].kind == OKIT_DRAW_PATH_TILE) {
                has_path_tile = true;
            }
        }
    }
    /* Route PathTile-only batches directly into VRAM-resident GL_STATIC_DRAW diff SSBOs via
     * span-diff glBufferSubData so prog_path_tile_ssbo reads from VRAM with zero WC mapping or fencing. */
    bool prefer_vram_diff = (has_path_tile && !has_uber);

    stats.instance_bytes += okit_upload_prims(r, hot_prims, prim_count, cold_exts, cold_count, prefer_vram_diff);
    stats.instance_bytes += okit_upload_path_verts(r, path_verts, path_vert_count);
    stats.draw_calls = okit_draw_ops(r, vp, ops, op_count);

    if (retain_key != NULL) {
        okit_save_retained_ops(r, retain_key, ops, op_count);
        r->retained_prim_is_ssbo = r->active_prim_is_ssbo;
        r->retained_logical_w = vp->logical_w;
        r->retained_logical_h = vp->logical_h;
        r->retained_phys_w = vp->phys_w;
        r->retained_phys_h = vp->phys_h;
    }
    return stats;
}

bool okit_pull_replay_retained(
    okit_pull_renderer *r,
    const okit_retained_key *key,
    const okit_viewport *vp,
    size_t *out_draw_calls
) {
    if (r == NULL || key == NULL || vp == NULL || !r->has_retained) {
        return false;
    }
    if (!okit_keys_equal(&r->retained_key, key)) {
        return false;
    }
    if (okit_f32_bits(r->retained_logical_w) != okit_f32_bits(vp->logical_w) ||
        okit_f32_bits(r->retained_logical_h) != okit_f32_bits(vp->logical_h) ||
        okit_f32_bits(r->retained_phys_w) != okit_f32_bits(vp->phys_w) ||
        okit_f32_bits(r->retained_phys_h) != okit_f32_bits(vp->phys_h)) {
        return false;
    }
    r->active_prim_is_ssbo = r->retained_prim_is_ssbo;
    size_t calls = okit_draw_ops(r, vp, r->retained_ops, r->retained_op_count);
    r->ssbo_stream_streak = 0u;
    if (out_draw_calls != NULL) {
        *out_draw_calls = calls;
    }
    return true;
}

void okit_pull_save_empty_retained(
    okit_pull_renderer *r,
    const okit_retained_key *key,
    const okit_viewport *vp
) {
    if (r == NULL || key == NULL || vp == NULL) {
        return;
    }
    okit_save_retained_ops(r, key, NULL, 0);
    r->retained_logical_w = vp->logical_w;
    r->retained_logical_h = vp->logical_h;
    r->retained_phys_w = vp->phys_w;
    r->retained_phys_h = vp->phys_h;
}

void okit_pull_fence_frame(okit_pull_renderer *r) {
    if (r == NULL || !r->use_ssbo || !r->ssbo_active_needs_fence) {
        return;
    }
    okit_ssbo_push_active_fence(r);
}

/* =========================================================================
 * P5: GPU-Resident Retained Scene + 3-Pass Order-Preserving Compute Culler
 * ========================================================================= */

bool okit_pull_has_gpu_cull(const okit_pull_renderer *r) {
    return (r != NULL) && r->has_gpu_cull;
}

uint32_t okit_pull_gpu_cull_threshold(const okit_pull_renderer *r) {
    return (r != NULL) ? r->gpu_cull_threshold : OKIT_GPU_CULL_MIN_PRIMS;
}

void okit_pull_set_gpu_cull_threshold(okit_pull_renderer *r, uint32_t min_prims) {
    if (r != NULL) {
        r->gpu_cull_threshold = min_prims;
    }
}

static size_t okit_draw_gpu_retained_ops(
    okit_pull_renderer *r,
    const okit_viewport *vp,
    float scroll_x,
    float scroll_y
) {
    if (!r->has_gpu_cull || !r->has_gpu_retained || r->gpu_retained_op_count == 0u) {
        return 0u;
    }
    float scale = vp->scale_factor < 0.5f ? 0.5f : vp->scale_factor;
    float aa_half_pixel = 0.5f / scale;
    float aa_pad = 1.0f / scale;

    if (!r->gl_state_owned) {
        okit_invalidate_gl_state_internal(r);
    }

    okit_gl_bind_ssbo_base(r, 0u, r->ssbo_retained_hot);
    okit_gl_bind_ssbo_base(r, 1u, r->ssbo_retained_cold);
    okit_gl_bind_ssbo_base(r, 2u, r->ssbo_cull_masks);
    okit_gl_bind_ssbo_base(r, 3u, r->ssbo_cull_counts);
    okit_gl_bind_ssbo_base(r, 4u, r->ssbo_cull_offsets);
    okit_gl_bind_ssbo_base(r, 5u, r->ssbo_cull_indirect);
    okit_gl_bind_ssbo_base(r, 6u, r->ssbo_cull_vis_idx);

    bool can_skip_cull = r->gpu_cull_cache_valid
        && r->gpu_retained_op_count == 1u
        && r->gpu_retained_ops[0].count <= OKIT_GPU_CULL_MAX_CHUNK
        && okit_f32_bits(r->gpu_cull_cached_vp_w) == okit_f32_bits(vp->logical_w)
        && okit_f32_bits(r->gpu_cull_cached_vp_h) == okit_f32_bits(vp->logical_h)
        && okit_f32_bits(r->gpu_cull_cached_aa) == okit_f32_bits(aa_pad)
        && okit_f32_bits(r->gpu_cull_cached_sx) == okit_f32_bits(scroll_x)
        && okit_f32_bits(r->gpu_cull_cached_sy) == okit_f32_bits(scroll_y);

    GLuint transient_empty_vao = 0u;
    GLuint vao = r->shared_gl_context ? r->empty_vao : 0u;
    if (vao == 0u) {
        r->gl.glGenVertexArrays(1, &transient_empty_vao);
        vao = transient_empty_vao;
    }
    okit_gl_bind_vao(r, vao);
    okit_gl_bind_indirect(r, r->ssbo_cull_indirect);

    size_t draw_calls = 0u;
    bool cache_now_valid = (r->gpu_retained_op_count == 1u);

    for (size_t i = 0u; i < r->gpu_retained_op_count; ++i) {
        const okit_draw_op *op = &r->gpu_retained_ops[i];
        if (op->count == 0u || op->kind != OKIT_DRAW_UBER) {
            continue;
        }
        GLuint tex1 = op->texture != 0u ? op->texture : r->dummy_tex;
        uint32_t remaining = op->count;
        uint32_t offset = op->start;
        if (remaining > OKIT_GPU_CULL_MAX_CHUNK) {
            cache_now_valid = false;
        }

        while (remaining > 0u) {
            uint32_t chunk = remaining > OKIT_GPU_CULL_MAX_CHUNK
                ? OKIT_GPU_CULL_MAX_CHUNK
                : remaining;
            if (!can_skip_cull) {
                if (r->prog_cull_single != 0u && chunk <= OKIT_GPU_CULL_SINGLE_WG_MAX) {
                    okit_gl_use_program(r, r->prog_cull_single);
                    if (!r->has_cached_sgl || r->cached_sgl_base != offset) {
                        r->gl.glUniform1ui(r->u_sgl_base, offset);
                        r->cached_sgl_base = offset;
                    }
                    if (!r->has_cached_sgl || r->cached_sgl_count != chunk) {
                        r->gl.glUniform1ui(r->u_sgl_count, chunk);
                        r->cached_sgl_count = chunk;
                    }
                    if (!r->has_cached_sgl ||
                        okit_f32_bits(r->cached_sgl_vp_w) != okit_f32_bits(vp->logical_w) ||
                        okit_f32_bits(r->cached_sgl_vp_h) != okit_f32_bits(vp->logical_h)) {
                        r->gl.glUniform2f(r->u_sgl_vp, vp->logical_w, vp->logical_h);
                        r->cached_sgl_vp_w = vp->logical_w;
                        r->cached_sgl_vp_h = vp->logical_h;
                    }
                    if (!r->has_cached_sgl || okit_f32_bits(r->cached_sgl_pad) != okit_f32_bits(aa_pad)) {
                        r->gl.glUniform1f(r->u_sgl_pad, aa_pad);
                        r->cached_sgl_pad = aa_pad;
                    }
                    r->has_cached_sgl = true;
                    r->gl.glUniform2f(r->u_sgl_scroll, scroll_x, scroll_y);
                    r->gl.glDispatchCompute(1u, 1u, 1u);
                    r->gl.glMemoryBarrier(OKIT_GL_SHADER_STORAGE_BARRIER_BIT | OKIT_GL_COMMAND_BARRIER_BIT);
                } else {
                    uint32_t num_wgs = (chunk + 255u) >> 8u;

                    okit_gl_use_program(r, r->prog_cull_count);
                    if (!r->has_cached_cnt || r->cached_cnt_base != offset) {
                        r->gl.glUniform1ui(r->u_cnt_base, offset);
                        r->cached_cnt_base = offset;
                    }
                    if (!r->has_cached_cnt || r->cached_cnt_count != chunk) {
                        r->gl.glUniform1ui(r->u_cnt_count, chunk);
                        r->cached_cnt_count = chunk;
                    }
                    if (!r->has_cached_cnt ||
                        okit_f32_bits(r->cached_cnt_vp_w) != okit_f32_bits(vp->logical_w) ||
                        okit_f32_bits(r->cached_cnt_vp_h) != okit_f32_bits(vp->logical_h)) {
                        r->gl.glUniform2f(r->u_cnt_vp, vp->logical_w, vp->logical_h);
                        r->cached_cnt_vp_w = vp->logical_w;
                        r->cached_cnt_vp_h = vp->logical_h;
                    }
                    if (!r->has_cached_cnt || okit_f32_bits(r->cached_cnt_pad) != okit_f32_bits(aa_pad)) {
                        r->gl.glUniform1f(r->u_cnt_pad, aa_pad);
                        r->cached_cnt_pad = aa_pad;
                    }
                    r->has_cached_cnt = true;
                    r->gl.glUniform2f(r->u_cnt_scroll, scroll_x, scroll_y);
                    r->gl.glDispatchCompute(num_wgs, 1u, 1u);
                    r->gl.glMemoryBarrier(OKIT_GL_SHADER_STORAGE_BARRIER_BIT);

                    okit_gl_use_program(r, r->prog_cull_prefix);
                    if (!r->has_cached_pre || r->cached_pre_wgs != num_wgs) {
                        r->gl.glUniform1ui(r->u_pre_wgs, num_wgs);
                        r->cached_pre_wgs = num_wgs;
                        r->has_cached_pre = true;
                    }
                    r->gl.glDispatchCompute(1u, 1u, 1u);
                    r->gl.glMemoryBarrier(OKIT_GL_SHADER_STORAGE_BARRIER_BIT | OKIT_GL_COMMAND_BARRIER_BIT);

                    okit_gl_use_program(r, r->prog_cull_scatter);
                    if (!r->has_cached_sct || r->cached_sct_base != offset) {
                        r->gl.glUniform1ui(r->u_sct_base, offset);
                        r->cached_sct_base = offset;
                    }
                    if (!r->has_cached_sct || r->cached_sct_count != chunk) {
                        r->gl.glUniform1ui(r->u_sct_count, chunk);
                        r->cached_sct_count = chunk;
                    }
                    r->has_cached_sct = true;
                    r->gl.glDispatchCompute(num_wgs, 1u, 1u);
                    r->gl.glMemoryBarrier(OKIT_GL_SHADER_STORAGE_BARRIER_BIT);
                }
            }

            okit_gl_bind_tex(r, OKIT_GL_TEXTURE1, tex1);
            okit_gl_use_program(r, r->prog_uber_ssbo_indirect.program);
            okit_set_program_uniforms(
                &r->gl, &r->prog_uber_ssbo_indirect,
                vp->logical_w, vp->logical_h,
                true, aa_half_pixel,
                false, 0
            );
            if (!r->prog_uber_ssbo_indirect.has_cached_scroll ||
                okit_f32_bits(r->prog_uber_ssbo_indirect.cached_scroll_x) != okit_f32_bits(scroll_x) ||
                okit_f32_bits(r->prog_uber_ssbo_indirect.cached_scroll_y) != okit_f32_bits(scroll_y)) {
                r->gl.glUniform2f(r->prog_uber_ssbo_indirect.u_scroll, scroll_x, scroll_y);
                r->prog_uber_ssbo_indirect.has_cached_scroll = true;
                r->prog_uber_ssbo_indirect.cached_scroll_x = scroll_x;
                r->prog_uber_ssbo_indirect.cached_scroll_y = scroll_y;
            }
            r->gl.glDrawArraysIndirect(OKIT_GL_TRIANGLES, NULL);
            draw_calls += 1u;

            offset += chunk;
            remaining -= chunk;
        }
    }

    r->gpu_cull_cache_valid = cache_now_valid;
    if (cache_now_valid) {
        r->gpu_cull_cached_vp_w = vp->logical_w;
        r->gpu_cull_cached_vp_h = vp->logical_h;
        r->gpu_cull_cached_aa = aa_pad;
        r->gpu_cull_cached_sx = scroll_x;
        r->gpu_cull_cached_sy = scroll_y;
    }

    if (!r->gl_state_owned) {
        r->gl.glBindBuffer(OKIT_GL_DRAW_INDIRECT_BUFFER, 0u);
        r->gl.glBindVertexArray(0u);
        if (transient_empty_vao != 0u) {
            r->gl.glDeleteVertexArrays(1, &transient_empty_vao);
        }
        if (r->cached_prog != 0u) {
            r->gl.glUseProgram(0u);
        }
        r->gl.glActiveTexture(OKIT_GL_TEXTURE0);
        okit_invalidate_gl_state_internal(r);
    }
    return draw_calls;
}

okit_submit_stats okit_pull_submit_retained_gpu_scene(
    okit_pull_renderer *r,
    const okit_viewport *vp,
    float scroll_x,
    float scroll_y,
    const okit_hot_prim *hot_prims,
    size_t prim_count,
    const okit_cold_ext *cold_exts,
    size_t cold_count,
    const okit_draw_op *ops,
    size_t op_count,
    const okit_retained_key *retain_key
) {
    okit_submit_stats stats;
    stats.draw_calls = 0u;
    stats.instance_bytes = 0u;
    if (r == NULL || vp == NULL || !okit_ensure_gpu_cull_ready(r) || hot_prims == NULL || prim_count == 0u ||
        ops == NULL || op_count == 0u || retain_key == NULL) {
        return stats;
    }

    r->has_gpu_retained = false;
    r->gpu_cull_cache_valid = false;

    if (r->ssbo_retained_hot == 0u) {
        r->gl.glGenBuffers(1, &r->ssbo_retained_hot);
    }
    if (r->ssbo_retained_cold == 0u) {
        r->gl.glGenBuffers(1, &r->ssbo_retained_cold);
    }
    if (r->ssbo_retained_hot == 0u || r->ssbo_retained_cold == 0u) {
        return stats;
    }

    size_t hot_bytes = prim_count * sizeof(okit_hot_prim);
    r->gl.glBindBuffer(OKIT_GL_SHADER_STORAGE_BUFFER, r->ssbo_retained_hot);
    if (prim_count > r->ssbo_retained_hot_cap) {
        size_t alloc_cap = r->ssbo_retained_hot_cap == 0u ? 4096u : r->ssbo_retained_hot_cap;
        while (alloc_cap < prim_count) {
            alloc_cap *= 2u;
        }
        r->gl.glBufferData(
            OKIT_GL_SHADER_STORAGE_BUFFER,
            (GLsizeiptr)(alloc_cap * sizeof(okit_hot_prim)),
            NULL,
            OKIT_GL_STATIC_DRAW
        );
        r->ssbo_retained_hot_cap = alloc_cap;
    }
    r->gl.glBufferSubData(OKIT_GL_SHADER_STORAGE_BUFFER, 0, (GLsizeiptr)hot_bytes, hot_prims);

    size_t cold_n = (cold_exts != NULL) ? cold_count : 0u;
    size_t cold_upload_n = cold_n > 0u ? cold_n : 1u;
    size_t cold_bytes = cold_n * sizeof(okit_cold_ext);
    r->gl.glBindBuffer(OKIT_GL_SHADER_STORAGE_BUFFER, r->ssbo_retained_cold);
    if (cold_upload_n > r->ssbo_retained_cold_cap) {
        size_t alloc_cap = r->ssbo_retained_cold_cap == 0u ? 16u : r->ssbo_retained_cold_cap;
        while (alloc_cap < cold_upload_n) {
            alloc_cap *= 2u;
        }
        r->gl.glBufferData(
            OKIT_GL_SHADER_STORAGE_BUFFER,
            (GLsizeiptr)(alloc_cap * sizeof(okit_cold_ext)),
            NULL,
            OKIT_GL_STATIC_DRAW
        );
        r->ssbo_retained_cold_cap = alloc_cap;
    }
    if (cold_n > 0u) {
        r->gl.glBufferSubData(OKIT_GL_SHADER_STORAGE_BUFFER, 0, (GLsizeiptr)cold_bytes, cold_exts);
    }

    size_t max_chunk = 0u;
    for (size_t i = 0u; i < op_count; ++i) {
        size_t c = ops[i].count;
        if (c > OKIT_GPU_CULL_MAX_CHUNK) {
            c = OKIT_GPU_CULL_MAX_CHUNK;
        }
        if (c > max_chunk) {
            max_chunk = c;
        }
    }
    if (max_chunk > r->ssbo_cull_vis_idx_cap) {
        size_t new_cap = r->ssbo_cull_vis_idx_cap == 0u ? OKIT_INITIAL_VIS_IDX_CAP : r->ssbo_cull_vis_idx_cap;
        while (new_cap < max_chunk) {
            new_cap *= 2u;
        }
        if (new_cap > OKIT_GPU_CULL_MAX_CHUNK) {
            new_cap = OKIT_GPU_CULL_MAX_CHUNK;
        }
        r->gl.glBindBuffer(OKIT_GL_SHADER_STORAGE_BUFFER, r->ssbo_cull_vis_idx);
        r->gl.glBufferData(
            OKIT_GL_SHADER_STORAGE_BUFFER,
            (GLsizeiptr)(new_cap * sizeof(uint32_t)),
            NULL,
            OKIT_GL_DYNAMIC_DRAW
        );
        r->ssbo_cull_vis_idx_cap = new_cap;
    }
    r->gl.glBindBuffer(OKIT_GL_SHADER_STORAGE_BUFFER, 0u);

    if (op_count > r->gpu_retained_op_cap) {
        okit_draw_op *grown = (okit_draw_op *)okit_c_realloc(
            r->gpu_retained_ops, op_count * sizeof(okit_draw_op)
        );
        if (grown == NULL) {
            return stats;
        }
        r->gpu_retained_ops = grown;
        r->gpu_retained_op_cap = op_count;
    }
    okit_copy_bytes(r->gpu_retained_ops, ops, op_count * sizeof(okit_draw_op));
    r->gpu_retained_key = *retain_key;
    r->gpu_retained_op_count = op_count;
    r->has_gpu_retained = true;

    stats.instance_bytes = hot_bytes + cold_bytes;
    stats.draw_calls = okit_draw_gpu_retained_ops(r, vp, scroll_x, scroll_y);
    return stats;
}

bool okit_pull_replay_retained_scrolled(
    okit_pull_renderer *r,
    const okit_retained_key *key,
    const okit_viewport *vp,
    float scroll_x,
    float scroll_y,
    size_t *out_draw_calls
) {
    if (r == NULL || key == NULL || vp == NULL || !r->has_gpu_cull || !r->has_gpu_retained) {
        return false;
    }
    if (!okit_keys_equal(&r->gpu_retained_key, key)) {
        return false;
    }
    size_t calls = okit_draw_gpu_retained_ops(r, vp, scroll_x, scroll_y);
    if (out_draw_calls != NULL) {
        *out_draw_calls = calls;
    }
    return true;
}

/* =========================================================================
 * P2 / P3 Freestanding Target-Multiversioned SIMD Kernels
 * ========================================================================= */

_Static_assert(sizeof(okit_quad_fast_payload) == 20u, "okit_quad_fast_payload must be 20 bytes");
_Static_assert(sizeof(okit_glyph_lut_entry) == 48u, "okit_glyph_lut_entry must be 48 bytes");

static inline float okit_bits_to_f32(uint32_t u) {
    union {
        uint32_t u;
        float    f;
    } cvt;
    cvt.u = u;
    return cvt.f;
}

static inline float okit_fabsf(float x) {
    return okit_bits_to_f32(okit_f32_bits(x) & 0x7FFFFFFFu);
}

static inline float okit_floor_f32(float x) {
    if (okit_fabsf(x) >= 8388608.0f || x != x) {
        return x;
    }
    int32_t t = (int32_t)x;
    if ((float)t > x) {
        t -= 1;
    }
    return (float)t;
}

static inline float okit_round_half_away_f32(float x) {
    if (okit_fabsf(x) >= 8388608.0f || x != x) {
        return x;
    }
    int32_t t = (int32_t)x;
    float frac = x - (float)t;
    if (frac >= 0.5f) {
        t += 1;
    } else if (frac <= -0.5f) {
        t -= 1;
    }
    return (float)t;
}

#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
__extension__ typedef float    okit_v4f    __attribute__((__vector_size__(16)));
__extension__ typedef uint32_t okit_v4u    __attribute__((__vector_size__(16)));
__extension__ typedef float    okit_v4f_u  __attribute__((__vector_size__(16), __aligned__(4)));
__extension__ typedef uint32_t okit_v4u_u  __attribute__((__vector_size__(16), __aligned__(4)));
__extension__ typedef float    okit_v8f    __attribute__((__vector_size__(32)));
__extension__ typedef int32_t  okit_v8i    __attribute__((__vector_size__(32)));
__extension__ typedef uint32_t okit_v8u    __attribute__((__vector_size__(32)));
__extension__ typedef float    okit_v8f_u  __attribute__((__vector_size__(32), __aligned__(4)));
__extension__ typedef int32_t  okit_v8i_u  __attribute__((__vector_size__(32), __aligned__(4)));
__extension__ typedef float    okit_v16f   __attribute__((__vector_size__(64)));
__extension__ typedef int32_t  okit_v16i   __attribute__((__vector_size__(64)));
__extension__ typedef uint32_t okit_v16u   __attribute__((__vector_size__(64)));
__extension__ typedef float    okit_v16f_u __attribute__((__vector_size__(64), __aligned__(4)));
__extension__ typedef int32_t  okit_v16i_u __attribute__((__vector_size__(64), __aligned__(4)));

typedef union okit_v8_pun {
    okit_v8i i;
    okit_v8u u;
    okit_v8f f;
    int32_t  si[8];
    uint32_t su[8];
    float    sf[8];
} okit_v8_pun;

typedef union okit_v16_pun {
    okit_v16i i;
    okit_v16u u;
    okit_v16f f;
    int32_t   si[16];
    uint32_t  su[16];
    float     sf[16];
} okit_v16_pun;
#endif

/* -------------------------------------------------------------------------
 * Kernel P2A: SoA Solid/Rounded Quad Frustum Culling + Direct 48B/80B Packing
 * ------------------------------------------------------------------------- */

static inline void okit_pack_one_solid_quad_hotcold(
    const okit_quad_soa * restrict soa,
    uint32_t idx,
    bool has_mask,
    float scroll_x,
    float scroll_y,
    okit_hot_prim * restrict dst,
    okit_cold_ext * restrict out_cold,
    uint32_t cold_base,
    uint32_t * restrict cold_n_io
) {
    const okit_quad_fast_payload *pl = &soa->payload[idx];
    float rad = pl->radius;
    uint32_t flags = OKIT_FLAG_UNIFORM_RADII;
    if (okit_f32_bits(rad) != 0u) {
        flags |= OKIT_FLAG_HAS_RADII;
    }
    uint32_t ext_idx = 0u;
    if (has_mask) {
        flags |= OKIT_FLAG_HAS_MASK;
        uint32_t ci = (*cold_n_io)++;
        ext_idx = cold_base + ci + 1u;
        float *c = out_cold[ci].c;
        c[0] = rad;
        c[1] = rad;
        c[2] = rad;
        c[3] = rad;
        c[4] = soa->mx[idx] + scroll_x;
        c[5] = soa->my[idx] + scroll_y;
        c[6] = soa->mw[idx];
        c[7] = soa->mh[idx];
        okit_zero_bytes(&c[8], 12u * sizeof(float));
    }
    dst->bx = soa->bx[idx] + scroll_x;
    dst->by = soa->by[idx] + scroll_y;
    dst->bw = soa->bw[idx];
    dst->bh = soa->bh[idx];
    dst->r  = pl->r;
    dst->g  = pl->g;
    dst->b  = pl->b;
    dst->a  = pl->a;
    dst->flags_and_ext = flags | (ext_idx << 12u);
    dst->aux  = rad;
    dst->aux2 = 0u;
    dst->aux3 = 0u;
}

static okit_cull_result okit_cull_pack_quads_soa_tail(
    const okit_quad_soa * restrict soa,
    uint32_t start,
    float vw,
    float vh,
    float aa_pad,
    bool cull_enabled,
    float scroll_x,
    float scroll_y,
    okit_hot_prim * restrict out_hot,
    okit_cold_ext * restrict out_cold,
    uint32_t cold_base,
    uint32_t packed,
    uint32_t culled,
    uint32_t cold_n
) {
    const float two_pad = 2.0f * aa_pad;
    const bool has_mask_cols = (soa->mx != NULL);
    for (uint32_t i = start; i < soa->count; ++i) {
        float bx = soa->bx[i] + scroll_x;
        float by = soa->by[i] + scroll_y;
        float bw = soa->bw[i];
        float bh = soa->bh[i];
        float pw = bw + two_pad;
        float ph = bh + two_pad;
        if (!(pw > 0.0f && ph > 0.0f)) {
            culled += 1u;
            continue;
        }
        float px0 = bx - aa_pad;
        float py0 = by - aa_pad;
        float px1 = px0 + pw;
        float py1 = py0 + ph;
        if (cull_enabled) {
            if (!(px0 < vw && px1 > 0.0f && py0 < vh && py1 > 0.0f)) {
                culled += 1u;
                continue;
            }
        }
        bool has_mask = false;
        if (has_mask_cols) {
            float mx0 = soa->mx[i] + scroll_x;
            float my0 = soa->my[i] + scroll_y;
            float mw  = soa->mw[i];
            float mh  = soa->mh[i];
            if (!(mw > 0.0f && mh > 0.0f)) {
                culled += 1u;
                continue;
            }
            float mx1 = mx0 + mw;
            float my1 = my0 + mh;
            if (!(px0 < mx1 && px1 > mx0 && py0 < my1 && py1 > my0)) {
                culled += 1u;
                continue;
            }
            if (cull_enabled) {
                if (!(mx0 < vw && mx1 > 0.0f && my0 < vh && my1 > 0.0f)) {
                    culled += 1u;
                    continue;
                }
            }
            has_mask = (mx0 > px0 - 1e-3f) || (my0 > py0 - 1e-3f) ||
                       (mx1 < px1 + 1e-3f) || (my1 < py1 + 1e-3f);
        }
        okit_pack_one_solid_quad_hotcold(
            soa, i, has_mask, scroll_x, scroll_y,
            &out_hot[packed++], out_cold, cold_base, &cold_n
        );
    }
    okit_cull_result res;
    res.packed_count = packed;
    res.culled_count = culled;
    res.cold_count   = cold_n;
    return res;
}

#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
__attribute__((__target__("avx512f,avx512dq,avx512bw,avx512vl")))
static okit_cull_result okit_cull_pack_quads_soa_avx512(
    const okit_quad_soa * restrict soa,
    float vw,
    float vh,
    float aa_pad,
    bool cull_enabled,
    float scroll_x,
    float scroll_y,
    okit_hot_prim * restrict out_hot,
    okit_cold_ext * restrict out_cold,
    uint32_t cold_base
) {
    const float two_pad = 2.0f * aa_pad;
    const okit_v16f v_zero = { 0,0,0,0, 0,0,0,0, 0,0,0,0, 0,0,0,0 };
    const okit_v16f v_pad  = { aa_pad,aa_pad,aa_pad,aa_pad, aa_pad,aa_pad,aa_pad,aa_pad,
                               aa_pad,aa_pad,aa_pad,aa_pad, aa_pad,aa_pad,aa_pad,aa_pad };
    const okit_v16f v_2pad = { two_pad,two_pad,two_pad,two_pad, two_pad,two_pad,two_pad,two_pad,
                               two_pad,two_pad,two_pad,two_pad, two_pad,two_pad,two_pad,two_pad };
    const okit_v16f v_vw   = { vw,vw,vw,vw, vw,vw,vw,vw, vw,vw,vw,vw, vw,vw,vw,vw };
    const okit_v16f v_vh   = { vh,vh,vh,vh, vh,vh,vh,vh, vh,vh,vh,vh, vh,vh,vh,vh };
    const okit_v16f v_sx   = { scroll_x,scroll_x,scroll_x,scroll_x, scroll_x,scroll_x,scroll_x,scroll_x,
                               scroll_x,scroll_x,scroll_x,scroll_x, scroll_x,scroll_x,scroll_x,scroll_x };
    const okit_v16f v_sy   = { scroll_y,scroll_y,scroll_y,scroll_y, scroll_y,scroll_y,scroll_y,scroll_y,
                               scroll_y,scroll_y,scroll_y,scroll_y, scroll_y,scroll_y,scroll_y,scroll_y };
    const okit_v16f v_eps  = { 1e-3f,1e-3f,1e-3f,1e-3f, 1e-3f,1e-3f,1e-3f,1e-3f,
                               1e-3f,1e-3f,1e-3f,1e-3f, 1e-3f,1e-3f,1e-3f,1e-3f };

    uint32_t i = 0u;
    uint32_t packed = 0u;
    uint32_t culled = 0u;
    uint32_t cold_n = 0u;
    const uint32_t n = soa->count;
    const bool has_mask_cols = (soa->mx != NULL);

    while (i + 16u <= n) {
        okit_v16f bx = *(const okit_v16f_u *)(soa->bx + i) + v_sx;
        okit_v16f by = *(const okit_v16f_u *)(soa->by + i) + v_sy;
        okit_v16f bw = *(const okit_v16f_u *)(soa->bw + i);
        okit_v16f bh = *(const okit_v16f_u *)(soa->bh + i);

        okit_v16f pw = bw + v_2pad;
        okit_v16f ph = bh + v_2pad;
        okit_v16f px0 = bx - v_pad;
        okit_v16f py0 = by - v_pad;
        okit_v16f px1 = px0 + pw;
        okit_v16f py1 = py0 + ph;

        okit_v16i in_vp = (pw > v_zero) & (ph > v_zero);
        if (cull_enabled) {
            in_vp = in_vp & (px0 < v_vw) & (px1 > v_zero) & (py0 < v_vh) & (py1 > v_zero);
        }
        uint32_t vp_bits;
        __asm__ ("vpmovd2m %1, %%k1\n\tkmovw %%k1, %0" : "=r"(vp_bits) : "v"(in_vp) : "k1");
        vp_bits &= 0xFFFFu;
        if (vp_bits == 0u) {
            culled += 16u;
            i += 16u;
            continue;
        }

        uint32_t vis_bits = vp_bits;
        uint32_t hm_bits = 0u;
        if (has_mask_cols) {
            okit_v16f mx0 = *(const okit_v16f_u *)(soa->mx + i) + v_sx;
            okit_v16f my0 = *(const okit_v16f_u *)(soa->my + i) + v_sy;
            okit_v16f mw  = *(const okit_v16f_u *)(soa->mw + i);
            okit_v16f mh  = *(const okit_v16f_u *)(soa->mh + i);
            okit_v16f mx1 = mx0 + mw;
            okit_v16f my1 = my0 + mh;

            okit_v16i vis = in_vp
                & (mw > v_zero) & (mh > v_zero)
                & (px0 < mx1) & (px1 > mx0)
                & (py0 < my1) & (py1 > my0);
            if (cull_enabled) {
                vis = vis & (mx0 < v_vw) & (mx1 > v_zero) & (my0 < v_vh) & (my1 > v_zero);
            }
            __asm__ ("vpmovd2m %1, %%k1\n\tkmovw %%k1, %0" : "=r"(vis_bits) : "v"(vis) : "k1");
            vis_bits &= 0xFFFFu;
            if (vis_bits == 0u) {
                culled += 16u;
                i += 16u;
                continue;
            }
            okit_v16i hm = (mx0 > (px0 - v_eps)) | (my0 > (py0 - v_eps))
                         | (mx1 < (px1 + v_eps)) | (my1 < (py1 + v_eps));
            __asm__ ("vpmovd2m %1, %%k1\n\tkmovw %%k1, %0" : "=r"(hm_bits) : "v"(hm) : "k1");
            hm_bits &= 0xFFFFu;
        }

        if (vis_bits == 0xFFFFu && hm_bits == 0u) {
            okit_hot_prim * restrict dst = &out_hot[packed];
            /* Transpose 16 quads' bounds (bx, by, bw, bh) in-register and scatter directly to dst[0..15]. */
            __asm__ __volatile__ (
                "vunpcklps %[by], %[bx], %%zmm4\n\t"
                "vunpckhps %[by], %[bx], %%zmm5\n\t"
                "vunpcklps %[bh], %[bw], %%zmm6\n\t"
                "vunpckhps %[bh], %[bw], %%zmm7\n\t"
                "vshufps $0x44, %%zmm6, %%zmm4, %%zmm0\n\t"
                "vshufps $0xEE, %%zmm6, %%zmm4, %%zmm1\n\t"
                "vshufps $0x44, %%zmm7, %%zmm5, %%zmm2\n\t"
                "vshufps $0xEE, %%zmm7, %%zmm5, %%zmm3\n\t"
                "vmovups %%xmm0, 0(%[dst])\n\t"
                "vmovups %%xmm1, 48(%[dst])\n\t"
                "vmovups %%xmm2, 96(%[dst])\n\t"
                "vmovups %%xmm3, 144(%[dst])\n\t"
                "vextractf32x4 $1, %%zmm0, 192(%[dst])\n\t"
                "vextractf32x4 $1, %%zmm1, 240(%[dst])\n\t"
                "vextractf32x4 $1, %%zmm2, 288(%[dst])\n\t"
                "vextractf32x4 $1, %%zmm3, 336(%[dst])\n\t"
                "vextractf32x4 $2, %%zmm0, 384(%[dst])\n\t"
                "vextractf32x4 $2, %%zmm1, 432(%[dst])\n\t"
                "vextractf32x4 $2, %%zmm2, 480(%[dst])\n\t"
                "vextractf32x4 $2, %%zmm3, 528(%[dst])\n\t"
                "vextractf32x4 $3, %%zmm0, 576(%[dst])\n\t"
                "vextractf32x4 $3, %%zmm1, 624(%[dst])\n\t"
                "vextractf32x4 $3, %%zmm2, 672(%[dst])\n\t"
                "vextractf32x4 $3, %%zmm3, 720(%[dst])\n\t"
                :
                : [bx] "v" (bx), [by] "v" (by), [bw] "v" (bw), [bh] "v" (bh), [dst] "r" (dst)
                : "zmm0", "zmm1", "zmm2", "zmm3", "zmm4", "zmm5", "zmm6", "zmm7", "memory"
            );
            const okit_quad_fast_payload * restrict pl = &soa->payload[i];
            for (uint32_t lane = 0u; lane < 16u; ++lane) {
                *(okit_v4f_u *)&dst[lane].r = *(const okit_v4f_u *)&pl[lane].r;
                uint32_t rad_bits = okit_f32_bits(pl[lane].radius);
                uint32_t flags = OKIT_FLAG_UNIFORM_RADII | (rad_bits != 0u ? OKIT_FLAG_HAS_RADII : 0u);
                okit_v4u tail = { flags, rad_bits, 0u, 0u };
                *(okit_v4u_u *)&dst[lane].flags_and_ext = tail;
            }
            packed += 16u;
        } else {
            culled += 16u - okit_popcnt32(vis_bits);
            while (vis_bits != 0u) {
                uint32_t lane = okit_ctz32(vis_bits);
                vis_bits &= vis_bits - 1u;
                bool has_m = ((hm_bits >> lane) & 1u) != 0u;
                okit_pack_one_solid_quad_hotcold(
                    soa, i + lane, has_m, scroll_x, scroll_y,
                    &out_hot[packed++], out_cold, cold_base, &cold_n
                );
            }
        }
        i += 16u;
    }

    return okit_cull_pack_quads_soa_tail(
        soa, i, vw, vh, aa_pad, cull_enabled, scroll_x, scroll_y,
        out_hot, out_cold, cold_base, packed, culled, cold_n
    );
}

__attribute__((__target__("avx2")))
static okit_cull_result okit_cull_pack_quads_soa_avx2(
    const okit_quad_soa * restrict soa,
    float vw,
    float vh,
    float aa_pad,
    bool cull_enabled,
    float scroll_x,
    float scroll_y,
    okit_hot_prim * restrict out_hot,
    okit_cold_ext * restrict out_cold,
    uint32_t cold_base
) {
    const float two_pad = 2.0f * aa_pad;
    const okit_v8f v_zero = { 0,0,0,0, 0,0,0,0 };
    const okit_v8f v_pad  = { aa_pad,aa_pad,aa_pad,aa_pad, aa_pad,aa_pad,aa_pad,aa_pad };
    const okit_v8f v_2pad = { two_pad,two_pad,two_pad,two_pad, two_pad,two_pad,two_pad,two_pad };
    const okit_v8f v_vw   = { vw,vw,vw,vw, vw,vw,vw,vw };
    const okit_v8f v_vh   = { vh,vh,vh,vh, vh,vh,vh,vh };
    const okit_v8f v_sx   = { scroll_x,scroll_x,scroll_x,scroll_x, scroll_x,scroll_x,scroll_x,scroll_x };
    const okit_v8f v_sy   = { scroll_y,scroll_y,scroll_y,scroll_y, scroll_y,scroll_y,scroll_y,scroll_y };
    const okit_v8f v_eps  = { 1e-3f,1e-3f,1e-3f,1e-3f, 1e-3f,1e-3f,1e-3f,1e-3f };

    uint32_t i = 0u;
    uint32_t packed = 0u;
    uint32_t culled = 0u;
    uint32_t cold_n = 0u;
    const uint32_t n = soa->count;
    const bool has_mask_cols = (soa->mx != NULL);

    while (i + 8u <= n) {
        okit_v8f bx = *(const okit_v8f_u *)(soa->bx + i) + v_sx;
        okit_v8f by = *(const okit_v8f_u *)(soa->by + i) + v_sy;
        okit_v8f bw = *(const okit_v8f_u *)(soa->bw + i);
        okit_v8f bh = *(const okit_v8f_u *)(soa->bh + i);

        okit_v8f pw = bw + v_2pad;
        okit_v8f ph = bh + v_2pad;
        okit_v8f px0 = bx - v_pad;
        okit_v8f py0 = by - v_pad;
        okit_v8f px1 = px0 + pw;
        okit_v8f py1 = py0 + ph;

        okit_v8i in_vp = (pw > v_zero) & (ph > v_zero);
        if (cull_enabled) {
            in_vp = in_vp & (px0 < v_vw) & (px1 > v_zero) & (py0 < v_vh) & (py1 > v_zero);
        }
        uint32_t vp_bits = (uint32_t)__builtin_ia32_movmskps256((okit_v8f)in_vp);
        if (vp_bits == 0u) {
            culled += 8u;
            i += 8u;
            continue;
        }

        uint32_t vis_bits = vp_bits;
        uint32_t hm_bits = 0u;
        if (has_mask_cols) {
            okit_v8f mx0 = *(const okit_v8f_u *)(soa->mx + i) + v_sx;
            okit_v8f my0 = *(const okit_v8f_u *)(soa->my + i) + v_sy;
            okit_v8f mw  = *(const okit_v8f_u *)(soa->mw + i);
            okit_v8f mh  = *(const okit_v8f_u *)(soa->mh + i);
            okit_v8f mx1 = mx0 + mw;
            okit_v8f my1 = my0 + mh;

            okit_v8i vis = in_vp
                & (mw > v_zero) & (mh > v_zero)
                & (px0 < mx1) & (px1 > mx0)
                & (py0 < my1) & (py1 > my0);
            if (cull_enabled) {
                vis = vis & (mx0 < v_vw) & (mx1 > v_zero) & (my0 < v_vh) & (my1 > v_zero);
            }
            vis_bits = (uint32_t)__builtin_ia32_movmskps256((okit_v8f)vis);
            if (vis_bits == 0u) {
                culled += 8u;
                i += 8u;
                continue;
            }
            okit_v8i hm = (mx0 > (px0 - v_eps)) | (my0 > (py0 - v_eps))
                        | (mx1 < (px1 + v_eps)) | (my1 < (py1 + v_eps));
            hm_bits = (uint32_t)__builtin_ia32_movmskps256((okit_v8f)hm);
        }

        if (vis_bits == 0xFFu && hm_bits == 0u) {
            okit_hot_prim * restrict dst = &out_hot[packed];
            __asm__ __volatile__ (
                "vunpcklps %[by], %[bx], %%ymm4\n\t"
                "vunpckhps %[by], %[bx], %%ymm5\n\t"
                "vunpcklps %[bh], %[bw], %%ymm6\n\t"
                "vunpckhps %[bh], %[bw], %%ymm7\n\t"
                "vshufps $0x44, %%ymm6, %%ymm4, %%ymm0\n\t"
                "vshufps $0xEE, %%ymm6, %%ymm4, %%ymm1\n\t"
                "vshufps $0x44, %%ymm7, %%ymm5, %%ymm2\n\t"
                "vshufps $0xEE, %%ymm7, %%ymm5, %%ymm3\n\t"
                "vmovups %%xmm0, 0(%[dst])\n\t"
                "vmovups %%xmm1, 48(%[dst])\n\t"
                "vmovups %%xmm2, 96(%[dst])\n\t"
                "vmovups %%xmm3, 144(%[dst])\n\t"
                "vextractf128 $1, %%ymm0, 192(%[dst])\n\t"
                "vextractf128 $1, %%ymm1, 240(%[dst])\n\t"
                "vextractf128 $1, %%ymm2, 288(%[dst])\n\t"
                "vextractf128 $1, %%ymm3, 336(%[dst])\n\t"
                :
                : [bx] "x" (bx), [by] "x" (by), [bw] "x" (bw), [bh] "x" (bh), [dst] "r" (dst)
                : "ymm0", "ymm1", "ymm2", "ymm3", "ymm4", "ymm5", "ymm6", "ymm7", "memory"
            );
            const okit_quad_fast_payload * restrict pl = &soa->payload[i];
            for (uint32_t lane = 0u; lane < 8u; ++lane) {
                *(okit_v4f_u *)&dst[lane].r = *(const okit_v4f_u *)&pl[lane].r;
                uint32_t rad_bits = okit_f32_bits(pl[lane].radius);
                uint32_t flags = OKIT_FLAG_UNIFORM_RADII | (rad_bits != 0u ? OKIT_FLAG_HAS_RADII : 0u);
                okit_v4u tail = { flags, rad_bits, 0u, 0u };
                *(okit_v4u_u *)&dst[lane].flags_and_ext = tail;
            }
            packed += 8u;
        } else {
            culled += 8u - okit_popcnt32(vis_bits);
            while (vis_bits != 0u) {
                uint32_t lane = okit_ctz32(vis_bits);
                vis_bits &= vis_bits - 1u;
                bool has_m = ((hm_bits >> lane) & 1u) != 0u;
                okit_pack_one_solid_quad_hotcold(
                    soa, i + lane, has_m, scroll_x, scroll_y,
                    &out_hot[packed++], out_cold, cold_base, &cold_n
                );
            }
        }
        i += 8u;
    }

    return okit_cull_pack_quads_soa_tail(
        soa, i, vw, vh, aa_pad, cull_enabled, scroll_x, scroll_y,
        out_hot, out_cold, cold_base, packed, culled, cold_n
    );
}
#endif

okit_cull_result okit_cull_pack_quads_soa(
    const okit_quad_soa *soa,
    float vw,
    float vh,
    float aa_pad,
    bool cull_enabled,
    float scroll_x,
    float scroll_y,
    okit_hot_prim *out_hot,
    okit_cold_ext *out_cold,
    uint32_t cold_base
) {
    if (soa == NULL || out_hot == NULL || soa->count == 0u) {
        okit_cull_result empty = { 0u, 0u, 0u };
        return empty;
    }
#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
    const okit_cpu_caps *caps = okit_get_cpu_caps();
    if (caps->has_avx512) {
        return okit_cull_pack_quads_soa_avx512(
            soa, vw, vh, aa_pad, cull_enabled, scroll_x, scroll_y, out_hot, out_cold, cold_base
        );
    }
    if (caps->has_avx2) {
        return okit_cull_pack_quads_soa_avx2(
            soa, vw, vh, aa_pad, cull_enabled, scroll_x, scroll_y, out_hot, out_cold, cold_base
        );
    }
#endif
    return okit_cull_pack_quads_soa_tail(
        soa, 0u, vw, vh, aa_pad, cull_enabled, scroll_x, scroll_y,
        out_hot, out_cold, cold_base, 0u, 0u, 0u
    );
}

/* -------------------------------------------------------------------------
 * Kernel P3: Direct-LUT + SIMD Glyph-Run Batch Packer (Direct 48B/80B Output)
 * ------------------------------------------------------------------------- */

static inline bool okit_glyph_should_phase(
    bool subpixel_phase,
    float glyph_scale,
    float dev_s
) {
    if (!subpixel_phase) {
        return false;
    }
    if (okit_fabsf(glyph_scale - dev_s) <= 1e-3f) {
        return true;
    }
    return (okit_fabsf(glyph_scale - 1.0f) < 1e-3f && okit_fabsf(dev_s - 1.0f) < 1e-3f);
}

/* Returns false iff a cold slot is required and *cold_n_io >= cold_cap (caller grows out_cold and retries). */
static inline bool okit_emit_glyph_hotcold(
    const okit_glyph_run_desc * restrict desc,
    const okit_glyph_lut_entry * restrict entry,
    float moved_x,
    float gy,
    float dev_s,
    float inv_gs,
    float mx0,
    float my0,
    float mw,
    float mh,
    float mx1,
    float my1,
    uint32_t base_flags,
    okit_hot_prim * restrict out_hot,
    okit_cold_ext * restrict out_cold,
    uint32_t cold_base,
    uint32_t cold_cap,
    uint32_t * restrict packed_io,
    uint32_t * restrict culled_io,
    uint32_t * restrict cold_n_io
) {
    if ((entry->flags & 1u) == 0u) {
        return true;
    }
    float bx_raw = moved_x + entry->offset_x * inv_gs;
    float by_raw = gy + entry->offset_y * inv_gs;
    float bx, by;
    if (dev_s == 1.0f) {
        bx = okit_round_half_away_f32(bx_raw);
        by = okit_round_half_away_f32(by_raw);
    } else {
        bx = okit_round_half_away_f32(bx_raw * dev_s) / dev_s;
        by = okit_round_half_away_f32(by_raw * dev_s) / dev_s;
    }
    float bw = entry->width * inv_gs;
    float bh = entry->height * inv_gs;
    if (!(bw > 0.0f && bh > 0.0f)) {
        *culled_io += 1u;
        return true;
    }
    float px1 = bx + bw;
    float py1 = by + bh;
    if (!(bx < mx1 && px1 > mx0 && by < my1 && py1 > my0)) {
        *culled_io += 1u;
        return true;
    }
    if (desc->cull_enabled) {
        if (!(bx < desc->vw && px1 > 0.0f && by < desc->vh && py1 > 0.0f)) {
            *culled_io += 1u;
            return true;
        }
    }
    bool has_mask = (mx0 > bx - 1e-3f) || (my0 > by - 1e-3f)
                 || (mx1 < px1 + 1e-3f) || (my1 < py1 + 1e-3f);
    bool is_poly = (entry->flags & 2u) != 0u;
    uint32_t flags = base_flags | (is_poly ? 8u : 0u) | (has_mask ? OKIT_FLAG_HAS_MASK : 0u);

    if (!has_mask && (entry->flags & OKIT_GLYPH_LUT_FLAG_HOT_UV) != 0u) {
        okit_hot_prim *h = &out_hot[(*packed_io)++];
        h->bx = bx;
        h->by = by;
        h->bw = bw;
        h->bh = bh;
        if (is_poly) {
            h->r = 1.0f; h->g = 1.0f; h->b = 1.0f; h->a = desc->color[3];
        } else {
            h->r = desc->color[0]; h->g = desc->color[1]; h->b = desc->color[2]; h->a = desc->color[3];
        }
        h->flags_and_ext = flags | OKIT_FLAG_HOT_UV;
        h->aux  = 0.0f;
        h->aux2 = entry->uv01;
        h->aux3 = entry->uv23;
        return true;
    }

    if (*cold_n_io >= cold_cap || out_cold == NULL) {
        return false;
    }
    uint32_t ci = (*cold_n_io)++;
    uint32_t ext_idx = cold_base + ci + 1u;
    float *c = out_cold[ci].c;
    c[0] = 0.0f; c[1] = 0.0f; c[2] = 0.0f; c[3] = 0.0f;
    if (has_mask) {
        c[4] = mx0; c[5] = my0; c[6] = mw; c[7] = mh;
    } else {
        c[4] = 0.0f; c[5] = 0.0f; c[6] = 0.0f; c[7] = 0.0f;
    }
    c[8]  = entry->u0; c[9]  = entry->v0; c[10] = entry->u1; c[11] = entry->v1;
    c[12] = 1.0f;      c[13] = 0.0f;      c[14] = 0.0f;      c[15] = 1.0f;
    c[16] = 0.0f;      c[17] = 0.0f;      c[18] = 0.0f;      c[19] = 0.0f;

    okit_hot_prim *h = &out_hot[(*packed_io)++];
    h->bx = bx;
    h->by = by;
    h->bw = bw;
    h->bh = bh;
    if (is_poly) {
        h->r = 1.0f; h->g = 1.0f; h->b = 1.0f; h->a = desc->color[3];
    } else {
        h->r = desc->color[0]; h->g = desc->color[1]; h->b = desc->color[2]; h->a = desc->color[3];
    }
    h->flags_and_ext = flags | (ext_idx << 12u);
    h->aux  = 0.0f;
    h->aux2 = 0u;
    h->aux3 = 0u;
    return true;
}

static okit_glyph_pack_result okit_pack_glyph_run_soa_tail(
    const okit_glyph_run_desc * restrict desc,
    const okit_glyph_lut_entry * restrict lut,
    okit_hot_prim * restrict out_hot,
    okit_cold_ext * restrict out_cold,
    uint32_t cold_base,
    uint32_t cold_cap,
    uint32_t i,
    float dev_s,
    float inv_gs,
    bool do_phase,
    uint32_t base_flags,
    uint32_t packed,
    uint32_t culled,
    uint32_t cold_n
) {
    const float sx  = desc->scroll_x;
    const float sy  = desc->scroll_y;
    const float mx0 = desc->mask[0] + sx;
    const float my0 = desc->mask[1] + sy;
    const float mw  = desc->mask[2];
    const float mh  = desc->mask[3];
    const float mx1 = mx0 + mw;
    const float my1 = my0 + mh;
    const uint32_t end = desc->count;

    for (; i < end; ++i) {
        float gx = desc->x[i] + sx;
        float gy = desc->y[i] + sy;
        int32_t gid = desc->glyph_index[i];
        float moved_x = gx;
        int32_t phased_gid = gid;
        uint32_t slot_idx;
        if (do_phase) {
            float xs = gx * dev_s;
            float base = okit_floor_f32(xs);
            int32_t phase = (int32_t)okit_round_half_away_f32((xs - base) * 4.0f);
            if (phase >= 4) {
                base += 1.0f;
                phase = 0;
            }
            moved_x = (dev_s == 1.0f) ? base : (base / dev_s);
            phased_gid = (gid & 0x00FFFFFF) | (phase << 27);
            slot_idx = (uint32_t)(((gid & 511) << 2) | (phase & 3));
        } else {
            slot_idx = (uint32_t)(gid & (int32_t)(OKIT_GLYPH_LUT_SIZE - 1u));
        }
        const okit_glyph_lut_entry *entry = &lut[slot_idx];
        if (entry->tag != phased_gid) {
            okit_glyph_pack_result miss;
            miss.packed_count = packed;
            miss.culled_count = culled;
            miss.cold_count   = cold_n;
            miss.next_index   = i;
            miss.miss_phased_gid = phased_gid;
            miss.miss_lut_slot   = slot_idx;
            miss.missed          = 1u;
            return miss;
        }
        if (!okit_emit_glyph_hotcold(
                desc, entry, moved_x, gy, dev_s, inv_gs,
                mx0, my0, mw, mh, mx1, my1, base_flags,
                out_hot, out_cold, cold_base, cold_cap,
                &packed, &culled, &cold_n
            )) {
            okit_glyph_pack_result grow;
            grow.packed_count = packed;
            grow.culled_count = culled;
            grow.cold_count   = cold_n;
            grow.next_index   = i;
            grow.miss_phased_gid = 0;
            grow.miss_lut_slot   = 0u;
            grow.missed          = 2u;
            return grow;
        }
    }

    okit_glyph_pack_result done;
    done.packed_count = packed;
    done.culled_count = culled;
    done.cold_count   = cold_n;
    done.next_index   = end;
    done.miss_phased_gid = 0;
    done.miss_lut_slot   = 0u;
    done.missed          = 0u;
    return done;
}

#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
__attribute__((__target__("avx2")))
static inline float okit_round_half_away_avx(float x) {
    /* trunc(x + copysignf(0.49999997f, x)) is provably bit-exact with round-half-away for all finite f32. */
    const okit_v4u v_sm = { 0x80000000u, 0u, 0u, 0u };
    const okit_v4u v_hb = { 0x3EFFFFFFu, 0u, 0u, 0u };
    float tr;
    __asm__ (
        "vandps %[sm], %[x], %%xmm2\n\t"
        "vorps %[hb], %%xmm2, %%xmm2\n\t"
        "vaddss %%xmm2, %[x], %%xmm2\n\t"
        "vroundss $3, %%xmm2, %%xmm2, %[out]\n\t"
        : [out] "=x" (tr)
        : [x] "x" (x), [sm] "x" (v_sm), [hb] "x" (v_hb)
        : "xmm2"
    );
    return tr;
}

__attribute__((__target__("avx2"), __noinline__))
static bool okit_emit_glyph_hotcold_avx(
    const okit_glyph_run_desc * restrict desc,
    const okit_glyph_lut_entry * restrict entry,
    float moved_x,
    float gy,
    float dev_s,
    float inv_gs,
    float mx0,
    float my0,
    float mw,
    float mh,
    float mx1,
    float my1,
    uint32_t base_flags,
    okit_v4f v_color,
    okit_v8f v_zero8,
    okit_v8f v_xform_tail,
    okit_hot_prim * restrict out_hot,
    okit_cold_ext * restrict out_cold,
    uint32_t cold_base,
    uint32_t cold_cap,
    uint32_t * restrict packed_io,
    uint32_t * restrict culled_io,
    uint32_t * restrict cold_n_io
) {
    if ((entry->flags & 1u) == 0u) {
        return true;
    }
    float bx_raw = moved_x + entry->offset_x * inv_gs;
    float by_raw = gy + entry->offset_y * inv_gs;
    float bx, by;
    if (dev_s == 1.0f) {
        bx = okit_round_half_away_avx(bx_raw);
        by = okit_round_half_away_avx(by_raw);
    } else {
        bx = okit_round_half_away_avx(bx_raw * dev_s) / dev_s;
        by = okit_round_half_away_avx(by_raw * dev_s) / dev_s;
    }
    float bw = entry->width * inv_gs;
    float bh = entry->height * inv_gs;
    if (!(bw > 0.0f && bh > 0.0f)) {
        *culled_io += 1u;
        return true;
    }
    float px1 = bx + bw;
    float py1 = by + bh;
    if (!(bx < mx1 && px1 > mx0 && by < my1 && py1 > my0)) {
        *culled_io += 1u;
        return true;
    }
    if (desc->cull_enabled) {
        if (!(bx < desc->vw && px1 > 0.0f && by < desc->vh && py1 > 0.0f)) {
            *culled_io += 1u;
            return true;
        }
    }
    bool has_mask = (mx0 > bx - 1e-3f) || (my0 > by - 1e-3f)
                 || (mx1 < px1 + 1e-3f) || (my1 < py1 + 1e-3f);
    bool is_poly = (entry->flags & 2u) != 0u;
    uint32_t flags = base_flags | (is_poly ? 8u : 0u) | (has_mask ? OKIT_FLAG_HAS_MASK : 0u);

    if (!has_mask && (entry->flags & OKIT_GLYPH_LUT_FLAG_HOT_UV) != 0u) {
        okit_hot_prim *h = &out_hot[(*packed_io)++];
        h->bx = bx; h->by = by; h->bw = bw; h->bh = bh;
        if (is_poly) {
            h->r = 1.0f; h->g = 1.0f; h->b = 1.0f; h->a = desc->color[3];
        } else {
            *(okit_v4f_u *)&h->r = v_color;
        }
        h->flags_and_ext = flags | OKIT_FLAG_HOT_UV;
        h->aux  = 0.0f;
        h->aux2 = entry->uv01;
        h->aux3 = entry->uv23;
        return true;
    }

    if (*cold_n_io >= cold_cap || out_cold == NULL) {
        return false;
    }
    uint32_t ci = (*cold_n_io)++;
    uint32_t ext_idx = cold_base + ci + 1u;
    float *c = out_cold[ci].c;
    *(okit_v8f_u *)&c[0] = v_zero8;
    if (has_mask) {
        c[4] = mx0; c[5] = my0; c[6] = mw; c[7] = mh;
    }
    *(okit_v4f_u *)&c[8] = *(const okit_v4f_u *)&entry->u0;
    *(okit_v8f_u *)&c[12] = v_xform_tail;

    okit_hot_prim *h = &out_hot[(*packed_io)++];
    h->bx = bx; h->by = by; h->bw = bw; h->bh = bh;
    if (is_poly) {
        h->r = 1.0f; h->g = 1.0f; h->b = 1.0f; h->a = desc->color[3];
    } else {
        *(okit_v4f_u *)&h->r = v_color;
    }
    h->flags_and_ext = flags | (ext_idx << 12u);
    h->aux  = 0.0f;
    h->aux2 = 0u;
    h->aux3 = 0u;
    return true;
}

__attribute__((__target__("avx512f,avx512dq,avx512bw,avx512vl")))
static okit_glyph_pack_result okit_pack_glyph_run_soa_avx512(
    const okit_glyph_run_desc * restrict desc,
    const okit_glyph_lut_entry * restrict lut,
    okit_hot_prim * restrict out_hot,
    okit_cold_ext * restrict out_cold,
    uint32_t cold_base,
    uint32_t cold_cap,
    float dev_s,
    float inv_gs,
    bool do_phase,
    uint32_t base_flags
) {
    const float sx  = desc->scroll_x;
    const float sy  = desc->scroll_y;
    const float mx0 = desc->mask[0] + sx;
    const float my0 = desc->mask[1] + sy;
    const float mw  = desc->mask[2];
    const float mh  = desc->mask[3];
    const float mx1 = mx0 + mw;
    const float my1 = my0 + mh;
    const float margin = desc->coarse_margin > 64.0f ? desc->coarse_margin : 64.0f;
    const float lo_x = -margin;
    const float hi_x = desc->vw + margin;
    const float lo_y = -margin;
    const float hi_y = desc->vh + margin;

    const okit_v4f v_color = *(const okit_v4f_u *)desc->color;
    const okit_v8f v_zero8 = { 0,0,0,0, 0,0,0,0 };
    const okit_v8f v_xform_tail = { 1.0f,0.0f,0.0f,1.0f, 0.0f,0.0f,0.0f,0.0f };
    const okit_v16f v_sx   = { sx,sx,sx,sx, sx,sx,sx,sx, sx,sx,sx,sx, sx,sx,sx,sx };
    const okit_v16f v_sy   = { sy,sy,sy,sy, sy,sy,sy,sy, sy,sy,sy,sy, sy,sy,sy,sy };
    const okit_v16f v_s    = { dev_s,dev_s,dev_s,dev_s, dev_s,dev_s,dev_s,dev_s,
                               dev_s,dev_s,dev_s,dev_s, dev_s,dev_s,dev_s,dev_s };
    const okit_v16f v_4    = { 4,4,4,4, 4,4,4,4, 4,4,4,4, 4,4,4,4 };
    const okit_v16f v_half = { 0.5f,0.5f,0.5f,0.5f, 0.5f,0.5f,0.5f,0.5f,
                               0.5f,0.5f,0.5f,0.5f, 0.5f,0.5f,0.5f,0.5f };
    const okit_v16f v_one  = { 1,1,1,1, 1,1,1,1, 1,1,1,1, 1,1,1,1 };
    const okit_v16f v_lo_x = { lo_x,lo_x,lo_x,lo_x, lo_x,lo_x,lo_x,lo_x,
                               lo_x,lo_x,lo_x,lo_x, lo_x,lo_x,lo_x,lo_x };
    const okit_v16f v_hi_x = { hi_x,hi_x,hi_x,hi_x, hi_x,hi_x,hi_x,hi_x,
                               hi_x,hi_x,hi_x,hi_x, hi_x,hi_x,hi_x,hi_x };
    const okit_v16f v_lo_y = { lo_y,lo_y,lo_y,lo_y, lo_y,lo_y,lo_y,lo_y,
                               lo_y,lo_y,lo_y,lo_y, lo_y,lo_y,lo_y,lo_y };
    const okit_v16f v_hi_y = { hi_y,hi_y,hi_y,hi_y, hi_y,hi_y,hi_y,hi_y,
                               hi_y,hi_y,hi_y,hi_y, hi_y,hi_y,hi_y,hi_y };
    const okit_v16i v_4i   = { 4,4,4,4, 4,4,4,4, 4,4,4,4, 4,4,4,4 };
    const okit_v16i v_gid_mask  = { 0x00FFFFFF,0x00FFFFFF,0x00FFFFFF,0x00FFFFFF,
                                    0x00FFFFFF,0x00FFFFFF,0x00FFFFFF,0x00FFFFFF,
                                    0x00FFFFFF,0x00FFFFFF,0x00FFFFFF,0x00FFFFFF,
                                    0x00FFFFFF,0x00FFFFFF,0x00FFFFFF,0x00FFFFFF };
    const okit_v16i v_511       = { 511,511,511,511, 511,511,511,511,
                                    511,511,511,511, 511,511,511,511 };
    const okit_v16i v_lut_mask  = { (int32_t)(OKIT_GLYPH_LUT_SIZE - 1u),(int32_t)(OKIT_GLYPH_LUT_SIZE - 1u),
                                    (int32_t)(OKIT_GLYPH_LUT_SIZE - 1u),(int32_t)(OKIT_GLYPH_LUT_SIZE - 1u),
                                    (int32_t)(OKIT_GLYPH_LUT_SIZE - 1u),(int32_t)(OKIT_GLYPH_LUT_SIZE - 1u),
                                    (int32_t)(OKIT_GLYPH_LUT_SIZE - 1u),(int32_t)(OKIT_GLYPH_LUT_SIZE - 1u),
                                    (int32_t)(OKIT_GLYPH_LUT_SIZE - 1u),(int32_t)(OKIT_GLYPH_LUT_SIZE - 1u),
                                    (int32_t)(OKIT_GLYPH_LUT_SIZE - 1u),(int32_t)(OKIT_GLYPH_LUT_SIZE - 1u),
                                    (int32_t)(OKIT_GLYPH_LUT_SIZE - 1u),(int32_t)(OKIT_GLYPH_LUT_SIZE - 1u),
                                    (int32_t)(OKIT_GLYPH_LUT_SIZE - 1u),(int32_t)(OKIT_GLYPH_LUT_SIZE - 1u) };

    const bool unbounded_mask = (mx0 <= -1e5f && my0 <= -1e5f && mx1 >= desc->vw + 1e5f && my1 >= desc->vh + 1e5f);
    const bool unit_scale = (dev_s == 1.0f && inv_gs == 1.0f);
    const bool cull_enabled = desc->cull_enabled;
    const float vw = desc->vw;
    const float vh = desc->vh;
    const uint32_t fast_hot_flags = base_flags | OKIT_FLAG_HOT_UV;
    const uint32_t fast_entry_flags = 1u | OKIT_GLYPH_LUT_FLAG_HOT_UV;

    uint32_t i = desc->start;
    const uint32_t end = desc->count;
    uint32_t packed = 0u;
    uint32_t culled = 0u;
    uint32_t cold_n = 0u;

    while (i + 16u <= end) {
        okit_v16f gx_v = *(const okit_v16f_u *)(desc->x + i) + v_sx;
        okit_v16f gy_v = *(const okit_v16f_u *)(desc->y + i) + v_sy;

        uint32_t bits = 0xFFFFu;
        if (cull_enabled) {
            okit_v16i coarse = (gx_v > v_lo_x) & (gx_v < v_hi_x)
                             & (gy_v > v_lo_y) & (gy_v < v_hi_y);
            __asm__ ("vpmovd2m %1, %%k1\n\tkmovw %%k1, %0" : "=r"(bits) : "v"(coarse) : "k1");
            bits &= 0xFFFFu;
            if (bits == 0u) {
                culled += 16u;
                i += 16u;
                continue;
            }
        }
        const uint32_t orig_bits = bits;

        okit_v16_pun moved_p, gy_p, pgid_p, slot_p;
        gy_p.f = gy_v;
        okit_v16i gid_v = *(const okit_v16i_u *)(desc->glyph_index + i);
        if (do_phase) {
            okit_v16f xs_v = (dev_s == 1.0f) ? gx_v : (gx_v * v_s);
            okit_v16f base_v;
            __asm__ ("vrndscaleps $1, %1, %0" : "=v"(base_v) : "v"(xs_v));
            okit_v16f u_v = (xs_v - base_v) * v_4;
            okit_v16f tr_v;
            __asm__ ("vrndscaleps $3, %1, %0" : "=v"(tr_v) : "v"(u_v));
            okit_v16i round_up = ((u_v - tr_v) >= v_half);
            okit_v16_pun ru_p, one_p, add_p;
            ru_p.i = round_up;
            one_p.f = v_one;
            add_p.i = ru_p.i & one_p.i;
            okit_v16f pf_v = tr_v + add_p.f;
            okit_v16i phase_i;
            __asm__ ("vcvttps2dq %1, %0" : "=v"(phase_i) : "v"(pf_v));
            okit_v16i carry = (phase_i >= v_4i);
            okit_v16_pun carry_p;
            carry_p.i = carry & one_p.i;
            base_v = base_v + carry_p.f;
            phase_i = phase_i & ~carry;
            moved_p.f = (dev_s == 1.0f) ? base_v : (base_v / v_s);
            pgid_p.i  = (gid_v & v_gid_mask) | (phase_i << 27);
            slot_p.i  = ((gid_v & v_511) << 2) | (phase_i & 3);
        } else {
            moved_p.f = gx_v;
            pgid_p.i  = gid_v;
            slot_p.i  = gid_v & v_lut_mask;
        }

        if (unbounded_mask && unit_scale && orig_bits == 0xFFFFu) {
            for (uint32_t lane = 0u; lane < 16u; ++lane) {
                uint32_t slot_idx = slot_p.su[lane];
                int32_t phased_gid = pgid_p.si[lane];
                const okit_glyph_lut_entry *entry = &lut[slot_idx];
                if (entry->tag != phased_gid) {
                    okit_glyph_pack_result miss;
                    miss.packed_count = packed;
                    miss.culled_count = culled;
                    miss.cold_count   = cold_n;
                    miss.next_index   = i + lane;
                    miss.miss_phased_gid = phased_gid;
                    miss.miss_lut_slot   = slot_idx;
                    miss.missed          = 1u;
                    return miss;
                }
                uint32_t eflags = entry->flags;
                if ((eflags & 1u) == 0u) {
                    continue;
                }
                if (eflags == fast_entry_flags) {
                    float bx = okit_round_half_away_avx(moved_p.sf[lane] + entry->offset_x);
                    float by = okit_round_half_away_avx(gy_p.sf[lane] + entry->offset_y);
                    float bw = entry->width;
                    float bh = entry->height;
                    if (!(bw > 0.0f && bh > 0.0f)) {
                        culled += 1u;
                        continue;
                    }
                    if (cull_enabled && !(bx < vw && (bx + bw) > 0.0f && by < vh && (by + bh) > 0.0f)) {
                        culled += 1u;
                        continue;
                    }
                    okit_hot_prim *h = &out_hot[packed++];
                    okit_v4f v_bounds = { bx, by, bw, bh };
                    okit_v4u v_tail = { fast_hot_flags, 0u, entry->uv01, entry->uv23 };
                    *(okit_v4f_u *)&h->bx = v_bounds;
                    *(okit_v4f_u *)&h->r  = v_color;
                    *(okit_v4u_u *)&h->flags_and_ext = v_tail;
                } else if (!okit_emit_glyph_hotcold_avx(
                        desc, entry, moved_p.sf[lane], gy_p.sf[lane], dev_s, inv_gs,
                        mx0, my0, mw, mh, mx1, my1, base_flags,
                        v_color, v_zero8, v_xform_tail,
                        out_hot, out_cold, cold_base, cold_cap,
                        &packed, &culled, &cold_n
                    )) {
                    okit_glyph_pack_result grow;
                    grow.packed_count = packed;
                    grow.culled_count = culled;
                    grow.cold_count   = cold_n;
                    grow.next_index   = i + lane;
                    grow.miss_phased_gid = 0;
                    grow.miss_lut_slot   = 0u;
                    grow.missed          = 2u;
                    return grow;
                }
            }
            i += 16u;
            continue;
        }

        while (bits != 0u) {
            uint32_t lane = okit_ctz32(bits);
            bits &= bits - 1u;
            uint32_t idx = i + lane;
            int32_t phased_gid = pgid_p.si[lane];
            uint32_t slot_idx = slot_p.su[lane];
            const okit_glyph_lut_entry *entry = &lut[slot_idx];
            if (entry->tag != phased_gid) {
                uint32_t prior_mask = (1u << lane) - 1u;
                culled += lane - okit_popcnt32(orig_bits & prior_mask);
                okit_glyph_pack_result miss;
                miss.packed_count = packed;
                miss.culled_count = culled;
                miss.cold_count   = cold_n;
                miss.next_index   = idx;
                miss.miss_phased_gid = phased_gid;
                miss.miss_lut_slot   = slot_idx;
                miss.missed          = 1u;
                return miss;
            }
            if (!okit_emit_glyph_hotcold_avx(
                    desc, entry, moved_p.sf[lane], gy_p.sf[lane], dev_s, inv_gs,
                    mx0, my0, mw, mh, mx1, my1, base_flags,
                    v_color, v_zero8, v_xform_tail,
                    out_hot, out_cold, cold_base, cold_cap,
                    &packed, &culled, &cold_n
                )) {
                uint32_t prior_mask = (1u << lane) - 1u;
                culled += lane - okit_popcnt32(orig_bits & prior_mask);
                okit_glyph_pack_result grow;
                grow.packed_count = packed;
                grow.culled_count = culled;
                grow.cold_count   = cold_n;
                grow.next_index   = idx;
                grow.miss_phased_gid = 0;
                grow.miss_lut_slot   = 0u;
                grow.missed          = 2u;
                return grow;
            }
        }
        culled += 16u - okit_popcnt32(orig_bits);
        i += 16u;
    }

    return okit_pack_glyph_run_soa_tail(
        desc, lut, out_hot, out_cold, cold_base, cold_cap,
        i, dev_s, inv_gs, do_phase, base_flags, packed, culled, cold_n
    );
}

__attribute__((__target__("avx2")))
static okit_glyph_pack_result okit_pack_glyph_run_soa_avx2(
    const okit_glyph_run_desc * restrict desc,
    const okit_glyph_lut_entry * restrict lut,
    okit_hot_prim * restrict out_hot,
    okit_cold_ext * restrict out_cold,
    uint32_t cold_base,
    uint32_t cold_cap,
    float dev_s,
    float inv_gs,
    bool do_phase,
    uint32_t base_flags
) {
    const float sx  = desc->scroll_x;
    const float sy  = desc->scroll_y;
    const float mx0 = desc->mask[0] + sx;
    const float my0 = desc->mask[1] + sy;
    const float mw  = desc->mask[2];
    const float mh  = desc->mask[3];
    const float mx1 = mx0 + mw;
    const float my1 = my0 + mh;
    const float margin = desc->coarse_margin > 64.0f ? desc->coarse_margin : 64.0f;
    const float lo_x = -margin;
    const float hi_x = desc->vw + margin;
    const float lo_y = -margin;
    const float hi_y = desc->vh + margin;

    const okit_v4f v_color = *(const okit_v4f_u *)desc->color;
    const okit_v8f v_zero8 = { 0,0,0,0, 0,0,0,0 };
    const okit_v8f v_xform_tail = { 1.0f,0.0f,0.0f,1.0f, 0.0f,0.0f,0.0f,0.0f };
    const okit_v8f v_sx   = { sx,sx,sx,sx, sx,sx,sx,sx };
    const okit_v8f v_sy   = { sy,sy,sy,sy, sy,sy,sy,sy };
    const okit_v8f v_s    = { dev_s,dev_s,dev_s,dev_s, dev_s,dev_s,dev_s,dev_s };
    const okit_v8f v_4    = { 4,4,4,4, 4,4,4,4 };
    const okit_v8f v_half = { 0.5f,0.5f,0.5f,0.5f, 0.5f,0.5f,0.5f,0.5f };
    const okit_v8f v_one  = { 1,1,1,1, 1,1,1,1 };
    const okit_v8f v_lo_x = { lo_x,lo_x,lo_x,lo_x, lo_x,lo_x,lo_x,lo_x };
    const okit_v8f v_hi_x = { hi_x,hi_x,hi_x,hi_x, hi_x,hi_x,hi_x,hi_x };
    const okit_v8f v_lo_y = { lo_y,lo_y,lo_y,lo_y, lo_y,lo_y,lo_y,lo_y };
    const okit_v8f v_hi_y = { hi_y,hi_y,hi_y,hi_y, hi_y,hi_y,hi_y,hi_y };

    uint32_t i = desc->start;
    const uint32_t end = desc->count;
    uint32_t packed = 0u;
    uint32_t culled = 0u;
    uint32_t cold_n = 0u;

    while (i + 8u <= end) {
        okit_v8f gx_v = *(const okit_v8f_u *)(desc->x + i) + v_sx;
        okit_v8f gy_v = *(const okit_v8f_u *)(desc->y + i) + v_sy;

        uint32_t bits = 0xFFu;
        if (desc->cull_enabled) {
            okit_v8i coarse = (gx_v > v_lo_x) & (gx_v < v_hi_x)
                            & (gy_v > v_lo_y) & (gy_v < v_hi_y);
            bits = (uint32_t)__builtin_ia32_movmskps256((okit_v8f)coarse);
            if (bits == 0u) {
                culled += 8u;
                i += 8u;
                continue;
            }
        }
        const uint32_t orig_bits = bits;

        okit_v8_pun gx_p, gy_p, base_p, phase_p;
        gx_p.f = gx_v;
        gy_p.f = gy_v;
        if (do_phase) {
            okit_v8f xs_v = gx_v * v_s;
            okit_v8f base_v = __builtin_ia32_roundps256(xs_v, 1);
            okit_v8f u_v = (xs_v - base_v) * v_4;
            okit_v8f tr_v = __builtin_ia32_roundps256(u_v, 3);
            okit_v8i round_up = ((u_v - tr_v) >= v_half);
            okit_v8_pun ru_p, one_p, add_p;
            ru_p.i = round_up;
            one_p.f = v_one;
            add_p.i = ru_p.i & one_p.i;
            base_p.f = base_v;
            phase_p.f = tr_v + add_p.f;
        }

        while (bits != 0u) {
            uint32_t lane = okit_ctz32(bits);
            bits &= bits - 1u;
            uint32_t idx = i + lane;
            int32_t gid = desc->glyph_index[idx];
            float moved_x;
            int32_t phased_gid;
            uint32_t slot_idx;
            if (do_phase) {
                float base = base_p.sf[lane];
                int32_t phase = (int32_t)phase_p.sf[lane];
                if (phase >= 4) {
                    base += 1.0f;
                    phase = 0;
                }
                moved_x = (dev_s == 1.0f) ? base : (base / dev_s);
                phased_gid = (gid & 0x00FFFFFF) | (phase << 27);
                slot_idx = (uint32_t)(((gid & 511) << 2) | (phase & 3));
            } else {
                moved_x = gx_p.sf[lane];
                phased_gid = gid;
                slot_idx = (uint32_t)(gid & (int32_t)(OKIT_GLYPH_LUT_SIZE - 1u));
            }
            const okit_glyph_lut_entry *entry = &lut[slot_idx];
            if (entry->tag != phased_gid) {
                uint32_t prior_mask = (1u << lane) - 1u;
                culled += lane - okit_popcnt32(orig_bits & prior_mask);
                okit_glyph_pack_result miss;
                miss.packed_count = packed;
                miss.culled_count = culled;
                miss.cold_count   = cold_n;
                miss.next_index   = idx;
                miss.miss_phased_gid = phased_gid;
                miss.miss_lut_slot   = slot_idx;
                miss.missed          = 1u;
                return miss;
            }
            if (!okit_emit_glyph_hotcold_avx(
                    desc, entry, moved_x, gy_p.sf[lane], dev_s, inv_gs,
                    mx0, my0, mw, mh, mx1, my1, base_flags,
                    v_color, v_zero8, v_xform_tail,
                    out_hot, out_cold, cold_base, cold_cap,
                    &packed, &culled, &cold_n
                )) {
                uint32_t prior_mask = (1u << lane) - 1u;
                culled += lane - okit_popcnt32(orig_bits & prior_mask);
                okit_glyph_pack_result grow;
                grow.packed_count = packed;
                grow.culled_count = culled;
                grow.cold_count   = cold_n;
                grow.next_index   = idx;
                grow.miss_phased_gid = 0;
                grow.miss_lut_slot   = 0u;
                grow.missed          = 2u;
                return grow;
            }
        }
        culled += 8u - okit_popcnt32(orig_bits);
        i += 8u;
    }

    return okit_pack_glyph_run_soa_tail(
        desc, lut, out_hot, out_cold, cold_base, cold_cap,
        i, dev_s, inv_gs, do_phase, base_flags, packed, culled, cold_n
    );
}
#endif

okit_glyph_pack_result okit_pack_glyph_run_soa(
    const okit_glyph_run_desc *desc,
    const okit_glyph_lut_entry *lut,
    okit_hot_prim *out_hot,
    okit_cold_ext *out_cold,
    uint32_t cold_base,
    uint32_t cold_cap
) {
    okit_glyph_pack_result empty;
    empty.packed_count = 0u;
    empty.culled_count = 0u;
    empty.cold_count   = 0u;
    empty.next_index   = desc != NULL ? desc->count : 0u;
    empty.miss_phased_gid = 0;
    empty.miss_lut_slot   = 0u;
    empty.missed          = 0u;

    if (desc == NULL || lut == NULL || out_hot == NULL || desc->start >= desc->count) {
        return empty;
    }

    const float mx0 = desc->mask[0] + desc->scroll_x;
    const float my0 = desc->mask[1] + desc->scroll_y;
    const float mw  = desc->mask[2];
    const float mh  = desc->mask[3];
    if (!(mw > 0.0f && mh > 0.0f)) {
        empty.culled_count = desc->count - desc->start;
        return empty;
    }
    if (desc->cull_enabled) {
        if (!(mx0 < desc->vw && (mx0 + mw) > 0.0f && my0 < desc->vh && (my0 + mh) > 0.0f)) {
            empty.culled_count = desc->count - desc->start;
            return empty;
        }
    }

    float dev_s = desc->device_scale > 0.25f ? desc->device_scale : 0.25f;
    float gs    = desc->glyph_scale > 0.5f ? desc->glyph_scale : 0.5f;
    float inv_gs = 1.0f / gs;
    bool do_phase = okit_glyph_should_phase(desc->subpixel_phase, desc->glyph_scale, dev_s);
    uint32_t base_flags = 3u | (desc->contrast_gamma ? 64u : 0u);

#if defined(__x86_64__) && (defined(__GNUC__) || defined(__clang__))
    const okit_cpu_caps *caps = okit_get_cpu_caps();
    if (caps->has_avx512) {
        return okit_pack_glyph_run_soa_avx512(
            desc, lut, out_hot, out_cold, cold_base, cold_cap, dev_s, inv_gs, do_phase, base_flags
        );
    }
    if (caps->has_avx2) {
        return okit_pack_glyph_run_soa_avx2(
            desc, lut, out_hot, out_cold, cold_base, cold_cap, dev_s, inv_gs, do_phase, base_flags
        );
    }
#endif
    return okit_pack_glyph_run_soa_tail(
        desc, lut, out_hot, out_cold, cold_base, cold_cap,
        desc->start, dev_s, inv_gs, do_phase, base_flags, 0u, 0u, 0u
    );
}
