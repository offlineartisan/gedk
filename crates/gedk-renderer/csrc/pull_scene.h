#ifndef OKIT_PULL_SCENE_H
#define OKIT_PULL_SCENE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#if defined(_MSC_VER) && !defined(__clang__)
#define OKIT_ALIGN16 __declspec(align(16))
#else
#define OKIT_ALIGN16 _Alignas(16)
#endif

#define OKIT_PULL_ABI_VERSION     2u

/* Power-of-two 8-texel (32-float, 128-byte) lossless primitive record.
 * 128 primitives per 1024-texel row -> zero integer division, zero row straddling,
 * and 1:1 alignment with 8-texel (128-byte) word-wide diff blocks and Metal float4[8] buffers. */
#define OKIT_PRIM_TEXELS          8u
#define OKIT_PRIM_FLOATS          32u
#define OKIT_PRIMS_PER_ROW        128u
#define OKIT_PRIM_TEX_WIDTH       1024u
#define OKIT_PRIM_TEX_WIDTH_SHIFT 10u

#define OKIT_CURVE_TEXELS         3u
#define OKIT_CURVE_FLOATS         12u
#define OKIT_CURVE_TEX_WIDTH      1024u

#define OKIT_PATH_VERTEX_FLOATS   13u

/* Shared bit-packed primitive presence / fast-path flags stored in slot0.x (exact integer < 2^23). */
#define OKIT_FLAG_KIND_MASK       7u
#define OKIT_FLAG_HAS_BORDER      128u
#define OKIT_FLAG_HAS_RADII       256u
#define OKIT_FLAG_HAS_MASK        512u
#define OKIT_FLAG_UNIFORM_RADII   1024u
#define OKIT_FLAG_HOT_UV          2048u
#define OKIT_FLAG_PATHTILE_EXTRA_BACKDROP 1024u

/* PathTile signed 12-bit backdrop bias stored in flags bits 10..21 ([-2048, 2047]). */
#define OKIT_PATHTILE_BACKDROP_SHIFT 10u
#define OKIT_PATHTILE_BACKDROP_BIAS  2048

typedef enum okit_prim_kind {
    OKIT_PRIM_QUAD      = 0,
    OKIT_PRIM_SHADOW    = 1,
    OKIT_PRIM_UNDERLINE = 2,
    OKIT_PRIM_SPRITE    = 3,
    OKIT_PRIM_PATH_TILE = 4
} okit_prim_kind;

/* Exact 8-texel (32-float, 128-byte, 16-byte aligned) GPU-ready primitive record.
 * Matches both the GL_RGBA32F primitive data texture and Metal MTLBuffer float4[8] layout 1:1.
 *
 * Texel layout (4 floats per texel):
 *   t0 [0..3]  : (float flags, aux/param0, param1, param2)
 *   t1 [4..7]  : bounds (Quad/Shadow/Underline/Sprite) | tile_rect (PathTile)
 *   t2 [8..11] : bg0 / color
 *   t3 [12..15]: radii (Quad/Shadow/Sprite) | ref_meta (PathTile)
 *   t4 [16..19]: mask (x, y, w, h) — zeroed when !(flags & OKIT_FLAG_HAS_MASK)
 *   t5 [20..23]: borders (Quad) | shape_bounds (Shadow) | uv (Sprite) | curve_box (PathTile)
 *   t6 [24..27]: bg1 (Quad/PathTile) | shape_radii (Shadow) | xform_rs (Sprite)
 *   t7 [28..31]: border_color (Quad) | paint_bounds (PathTile)
 */
typedef struct okit_pull_prim {
    OKIT_ALIGN16 float f[OKIT_PRIM_FLOATS];
} okit_pull_prim;

/* Exact-parity 48-byte hot primitive record (exact f32 bounds & color0 + flags/ext + aux/hot-UV).
 * Matches both GLSL std430 OkitHotPrim and Metal MSL OkitHotPrim (float4 alignment = 16 B). */
typedef struct okit_hot_prim {
    OKIT_ALIGN16 float bx;
    float    by, bw, bh;
    float    r, g, b, a;
    uint32_t flags_and_ext;
    float    aux;
    uint32_t aux2;
    uint32_t aux3;
} okit_hot_prim;

/* Cold 80-byte extension record (5 x vec4 = exact p->f[12..31]). 48 + 80 == 128 B. */
typedef struct okit_cold_ext {
    OKIT_ALIGN16 float c[20];
} okit_cold_ext;

/* Exact 13-float path triangle vertex matching GL_ARRAY_BUFFER and Metal MTLBuffer layout 1:1. */
typedef struct okit_path_vertex {
    float pos[2];
    float mask[4];
    float color[4];
    float aa[3];
} okit_path_vertex;

/* Exact quadratic Bezier curve record (matches gedk_platform::scene::PathCurve). */
typedef struct okit_path_curve {
    float p0[2];
    float p1[2];
    float a[2];
    float b[2];
    float sign;
} okit_path_curve;

typedef enum okit_draw_op_kind {
    OKIT_DRAW_UBER      = 0, /* Coalesced Quad / Shadow / Underline / Sprite */
    OKIT_DRAW_PATH_TILE = 1, /* PathTiles (phys_viewport + curve_tex/curve_buf) */
    OKIT_DRAW_PATH      = 2  /* Triangle-mesh Paths (path_vbo/path_buf) */
} okit_draw_op_kind;

typedef struct okit_draw_op {
    uint32_t kind;    /* okit_draw_op_kind */
    uint32_t start;   /* prim index (UBER/PATH_TILE) or vertex index (PATH) */
    uint32_t count;   /* prim count or vertex count */
    uint32_t texture; /* GLuint or Metal texture slot id (0 if none) */
} okit_draw_op;

typedef struct okit_retained_key {
    uint64_t scene_id;
    uint64_t scene_revision;
    uint64_t image_epoch;
    uint64_t atlas_epoch;
    uint64_t sprite_epoch;
    uint32_t scale_bits;
    uint32_t _pad;
} okit_retained_key;

typedef struct okit_viewport {
    float logical_w;
    float logical_h;
    float phys_w;
    float phys_h;
    float scale_factor;
} okit_viewport;

typedef struct okit_submit_stats {
    size_t draw_calls;
    size_t instance_bytes;
} okit_submit_stats;

typedef struct okit_abi_info {
    uint32_t abi_version;
    uint32_t prim_size;
    uint32_t prim_align;
    uint32_t path_vertex_size;
    uint32_t path_vertex_align;
    uint32_t path_curve_size;
    uint32_t path_curve_align;
    uint32_t draw_op_size;
    uint32_t draw_op_align;
    uint32_t retained_key_size;
    uint32_t viewport_size;
    uint32_t submit_stats_size;
} okit_abi_info;

typedef void *(*okit_gl_get_proc_fn)(void *user_data, const char *name);

typedef struct okit_pull_renderer okit_pull_renderer;

/* Allocator hooks provided by Rust so the C11 core builds freestanding without libc/CRT headers. */
extern void *okit_c_alloc(size_t size);
extern void *okit_c_realloc(void *ptr, size_t new_size);
extern void  okit_c_free(void *ptr);

void okit_pull_abi_layout(okit_abi_info *out);

void okit_pull_hotcold_abi_layout(
    uint32_t *hot_size,
    uint32_t *hot_align,
    uint32_t *cold_size,
    uint32_t *cold_align
);

okit_pull_renderer *okit_pull_create(
    okit_gl_get_proc_fn get_proc,
    void *user_data,
    bool is_gles,
    bool shared_gl_context
);

void okit_pull_destroy(okit_pull_renderer *r);

/* Releases CPU-side shadow buffers and renderer struct without issuing GL delete calls.
 * Use after EGL_CONTEXT_LOST / mobile surface teardown when the GL context is already gone. */
void okit_pull_destroy_context_lost(okit_pull_renderer *r);

size_t okit_pull_upload_curves(
    okit_pull_renderer *r,
    const okit_path_curve *curves,
    size_t curve_count
);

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
);

bool okit_pull_replay_retained(
    okit_pull_renderer *r,
    const okit_retained_key *key,
    const okit_viewport *vp,
    size_t *out_draw_calls
);

void okit_pull_save_empty_retained(
    okit_pull_renderer *r,
    const okit_retained_key *key,
    const okit_viewport *vp
);

/* Inserts the deferred persistent-SSBO ring fence after GPU timer queries complete. */
void okit_pull_fence_frame(okit_pull_renderer *r);

/* Opt-in dedicated-context GL state cache: when true, the renderer retains its active
 * program, VAO, texture unit, SSBO bindings, and indirect buffer across frames instead
 * of unbinding/rebinding them on every draw call. Call okit_pull_invalidate_gl_state
 * whenever external code modifies those GL bindings. */
void okit_pull_set_gl_state_owned(okit_pull_renderer *r, bool owned);
void okit_pull_invalidate_gl_state(okit_pull_renderer *r);

/* =========================================================================
 * P5: GLSL 4.30 3-Pass Order-Preserving GPU Compute Frustum Culler + Indirect
 * ========================================================================= */

/* Default primitive-count threshold for activating GPU-resident compute culling. */
#define OKIT_GPU_CULL_MIN_PRIMS 4096u

bool okit_pull_has_gpu_cull(const okit_pull_renderer *r);
uint32_t okit_pull_gpu_cull_threshold(const okit_pull_renderer *r);
void okit_pull_set_gpu_cull_threshold(okit_pull_renderer *r, uint32_t min_prims);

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
);

bool okit_pull_replay_retained_scrolled(
    okit_pull_renderer *r,
    const okit_retained_key *key,
    const okit_viewport *vp,
    float scroll_x,
    float scroll_y,
    size_t *out_draw_calls
);

/* =========================================================================
 * P2 / P3 Freestanding Target-Multiversioned SIMD Kernels (C11 ABI)
 * ========================================================================= */

/* P2A: SoA solid/rounded quad frustum culling + direct 48B hot / 80B cold packing. */
typedef struct okit_quad_fast_payload {
    float r;
    float g;
    float b;
    float a;
    float radius;
} okit_quad_fast_payload;

typedef struct okit_quad_soa {
    const float *bx;
    const float *by;
    const float *bw;
    const float *bh;
    const float *mx; /* NULL when all quads in the run are unbounded (fast zero-mask path) */
    const float *my;
    const float *mw;
    const float *mh;
    const okit_quad_fast_payload *payload;
    uint32_t     count;
} okit_quad_soa;

typedef struct okit_cull_result {
    uint32_t packed_count;
    uint32_t culled_count;
    uint32_t cold_count;
} okit_cull_result;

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
);

/* P3: Direct-mapped 2048-slot glyph atlas LUT + SIMD glyph-run batch packer. */
#define OKIT_GLYPH_LUT_SIZE        2048u
#define OKIT_GLYPH_LUT_FLAG_HOT_UV 4u

typedef struct okit_glyph_lut_entry {
    int32_t  tag;
    uint32_t flags; /* bit 0: has_bitmap, bit 1: is_polychrome, bit 2: hot_uv exact f16x4 */
    float    u0;
    float    v0;
    float    u1;
    float    v1;
    float    width;
    float    height;
    float    offset_x;
    float    offset_y;
    uint32_t uv01;
    uint32_t uv23;
} okit_glyph_lut_entry;

typedef struct okit_glyph_run_desc {
    const float   *x;
    const float   *y;
    const int32_t *glyph_index;
    uint32_t       start;
    uint32_t       count;
    float          color[4];
    float          mask[4];
    float          vw;
    float          vh;
    float          scroll_x;
    float          scroll_y;
    float          device_scale;
    float          glyph_scale;
    float          coarse_margin;
    bool           cull_enabled;
    bool           subpixel_phase;
    bool           contrast_gamma;
} okit_glyph_run_desc;

typedef struct okit_glyph_pack_result {
    uint32_t packed_count;
    uint32_t culled_count;
    uint32_t cold_count;
    uint32_t next_index;
    int32_t  miss_phased_gid;
    uint32_t miss_lut_slot;
    uint32_t missed; /* 0: done, 1: LUT miss, 2: out_cold capacity full */
} okit_glyph_pack_result;

okit_glyph_pack_result okit_pack_glyph_run_soa(
    const okit_glyph_run_desc *desc,
    const okit_glyph_lut_entry *lut,
    okit_hot_prim *out_hot,
    okit_cold_ext *out_cold,
    uint32_t cold_base,
    uint32_t cold_cap
);

#ifdef __cplusplus
}
#endif

#endif /* OKIT_PULL_SCENE_H */
