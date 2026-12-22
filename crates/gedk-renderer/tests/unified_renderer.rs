//! Unified renderer integration tests:
//! - `OffscreenRenderer` across `RenderMode::Auto`, `RenderMode::Gpu`, and `RenderMode::Software`
//! - Pixel parity between GPU pull renderer and CPU software rasterizer (TopLeft & BottomLeft)
//! - Polymorphic `ImageStore` / `SceneRenderer` trait execution including a custom third-party renderer
//! - `Renderer2D::new_with_mode` mode/backend reporting on headless PlatformApp

use std::collections::HashMap;
use std::sync::Arc;

use gedk_platform::render::{
    FrameRenderStats, ImageStore, PixelOrigin, RenderBackendKind, RenderMode, SceneRenderer,
};
use gedk_platform::{
    AccessibilityMode, Backend, Corners, Edges, ImageId, PlatformApp, PlatformConfig,
    PolychromeSource, Rect, Result, Scene, TextEngine,
};
use gedk_renderer::{OffscreenRenderer, Renderer2D, SoftwareRasterizer};

fn sample_scene(image_id: ImageId) -> Scene {
    let mut scene = Scene::new();
    scene.insert_quad(
        Rect::new(8.0, 8.0, 48.0, 32.0),
        [0.85, 0.2, 0.15, 1.0],
        [1.0, 1.0, 1.0, 1.0],
        Corners::all(4.0),
        Edges::all(2.0),
    );
    scene.insert_polychrome_sprite(
        Rect::new(64.0, 12.0, 24.0, 24.0),
        PolychromeSource::Image(image_id),
        Corners::ZERO,
        1.0,
        false,
    );
    scene.finish();
    scene
}

fn render_via_trait(
    renderer: &mut impl SceneRenderer,
    scene: &Scene,
    text: &TextEngine,
    image_id: ImageId,
    origin: PixelOrigin,
) -> (Vec<u8>, FrameRenderStats) {
    let green_rgba: Arc<[u8]> = Arc::from([40u8, 220, 60, 255].repeat(4));
    renderer
        .register_rgba_image_arc_with_id(image_id, 2, 2, green_rgba)
        .expect("register image");
    assert!(renderer.has_rgba_image(image_id));

    let mut rgba = Vec::new();
    let stats = renderer
        .render_scene_to_rgba(
            scene,
            text,
            (96, 64),
            1.0,
            [0.1, 0.12, 0.16, 1.0],
            origin,
            &mut rgba,
        )
        .expect("render via SceneRenderer trait");
    assert_eq!(rgba.len(), 96 * 64 * 4);
    (rgba, stats)
}

fn pixel(rgba: &[u8], w: usize, x: usize, y: usize) -> [u8; 4] {
    let i = (y * w + x) * 4;
    [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
}

#[test]
fn unified_offscreen_renderer_software_and_gpu_parity() {
    let text = TextEngine::independent();
    let img_id = ImageId(42);
    let scene = sample_scene(img_id);

    // 1. Unified OffscreenRenderer in explicit Software mode.
    let mut sw_unified =
        OffscreenRenderer::with_mode(RenderMode::Software).expect("software OffscreenRenderer");
    assert_eq!(sw_unified.backend_kind(), RenderBackendKind::Software);
    assert!(!sw_unified.is_gpu());
    assert!(sw_unified.as_software().is_some());

    let (sw_rgba_tl, sw_stats) =
        render_via_trait(&mut sw_unified, &scene, &text, img_id, PixelOrigin::TopLeft);
    assert!(sw_stats.software.is_some());
    assert_eq!(sw_stats.software.unwrap().quads, 1);
    assert_eq!(sw_stats.software.unwrap().images, 1);

    // Quad interior (x=32, y=24) should be reddish; image interior (x=76, y=24) greenish;
    // background (x=2, y=2) dark slate.
    let q = pixel(&sw_rgba_tl, 96, 32, 24);
    assert!(q[0] > 190 && q[1] < 80 && q[2] < 80 && q[3] == 255, "quad={q:?}");
    let im = pixel(&sw_rgba_tl, 96, 76, 24);
    assert!(im[1] > 190 && im[0] < 80 && im[3] == 255, "image={im:?}");
    let bg = pixel(&sw_rgba_tl, 96, 2, 2);
    assert!(bg[0] < 45 && bg[1] < 45 && bg[2] < 60 && bg[3] == 255, "bg={bg:?}");

    // BottomLeft flip must mirror top-to-bottom exactly.
    let (sw_rgba_bl, _) =
        render_via_trait(&mut sw_unified, &scene, &text, img_id, PixelOrigin::BottomLeft);
    assert_eq!(pixel(&sw_rgba_tl, 96, 32, 24), pixel(&sw_rgba_bl, 96, 32, 63 - 24));
    assert_eq!(pixel(&sw_rgba_tl, 96, 76, 24), pixel(&sw_rgba_bl, 96, 76, 63 - 24));

    sw_unified.unregister_rgba_image(img_id);
    assert!(!sw_unified.has_rgba_image(img_id));

    // 2. Unified OffscreenRenderer in Auto mode (uses GPU when available, else falls back to Software).
    let mut auto_unified = OffscreenRenderer::new().expect("auto OffscreenRenderer");
    let (auto_rgba_tl, _) =
        render_via_trait(&mut auto_unified, &scene, &text, img_id, PixelOrigin::TopLeft);

    // Check pixel parity between GPU/Auto and Software at interior sample points.
    for &(x, y) in &[(2, 2), (32, 24), (76, 24), (90, 60)] {
        let a = pixel(&auto_rgba_tl, 96, x, y);
        let b = pixel(&sw_rgba_tl, 96, x, y);
        for c in 0..4 {
            assert!(
                a[c].abs_diff(b[c]) <= 4,
                "GPU/Software parity mismatch at ({x},{y}) ch {c}: auto={a:?} sw={b:?}"
            );
        }
    }

    // 3. Direct SoftwareRasterizer also satisfies SceneRenderer identically.
    let mut direct_sw = SoftwareRasterizer::new();
    let (direct_rgba, _) =
        render_via_trait(&mut direct_sw, &scene, &text, img_id, PixelOrigin::TopLeft);
    assert_eq!(direct_rgba, sw_rgba_tl);
}

struct CustomThirdPartyRenderer {
    images: HashMap<ImageId, (u32, u32, Arc<[u8]>)>,
    frames_rendered: usize,
}

impl ImageStore for CustomThirdPartyRenderer {
    fn register_rgba_image_arc_with_id(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    ) -> Result<()> {
        self.images.insert(id, (width, height, rgba));
        Ok(())
    }

    fn update_rgba_image_arc(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        rgba: Arc<[u8]>,
    ) -> Result<()> {
        self.images.insert(id, (width, height, rgba));
        Ok(())
    }

    fn has_rgba_image(&self, id: ImageId) -> bool {
        self.images.contains_key(&id)
    }

    fn unregister_rgba_image(&mut self, id: ImageId) {
        self.images.remove(&id);
    }
}

impl SceneRenderer for CustomThirdPartyRenderer {
    fn backend_kind(&self) -> RenderBackendKind {
        RenderBackendKind::Custom("third-party-test")
    }

    fn render_scene_to_bgra(
        &mut self,
        scene: &Scene,
        _text_engine: &TextEngine,
        size: (u32, u32),
        _scale: f32,
        clear: [f32; 4],
        _origin: PixelOrigin,
        out_bgra: &mut Vec<u8>,
    ) -> Result<FrameRenderStats> {
        self.frames_rendered += 1;
        let b = (clear[2].clamp(0.0, 1.0) * 255.0).round() as u8;
        let g = (clear[1].clamp(0.0, 1.0) * 255.0).round() as u8;
        let r = (clear[0].clamp(0.0, 1.0) * 255.0).round() as u8;
        let a = (clear[3].clamp(0.0, 1.0) * 255.0).round() as u8;
        out_bgra.clear();
        out_bgra.resize((size.0 * size.1 * 4) as usize, 0);
        for px in out_bgra.chunks_exact_mut(4) {
            px.copy_from_slice(&[b, g, r, a]);
        }
        Ok(FrameRenderStats {
            draw_calls: scene.primitive_count(),
            instance_bytes: 0,
            texture_upload_bytes: 0,
            software: None,
        })
    }
}

#[test]
fn custom_third_party_renderer_satisfies_mit_trait_contract() {
    let text = TextEngine::independent();
    let img_id = ImageId(7);
    let scene = sample_scene(img_id);
    let mut custom = CustomThirdPartyRenderer {
        images: HashMap::new(),
        frames_rendered: 0,
    };
    assert_eq!(
        custom.backend_kind(),
        RenderBackendKind::Custom("third-party-test")
    );
    let (_rgba, stats) = render_via_trait(&mut custom, &scene, &text, img_id, PixelOrigin::TopLeft);
    assert_eq!(custom.frames_rendered, 1);
    assert_eq!(stats.draw_calls, scene.primitive_count());
}

#[test]
fn windowed_renderer2d_mode_selection_and_image_store() {
    let app = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "Unified Mode Test".to_string(),
        width: 320,
        height: 240,
        resizable: false,
        ..Default::default()
    })
    .expect("headless PlatformApp");

    let mut sw_win = Renderer2D::new_with_mode(&app, RenderMode::Software)
        .expect("Renderer2D in software mode");
    assert_eq!(sw_win.mode(), RenderMode::Software);
    assert_eq!(sw_win.backend_kind(), RenderBackendKind::Software);

    let id = ImageId(99);
    ImageStore::register_rgba_image_with_id(&mut sw_win, id, 1, 1, &[10, 20, 30, 255])
        .expect("register image via ImageStore");
    assert!(ImageStore::has_rgba_image(&sw_win, id));
    ImageStore::unregister_rgba_image(&mut sw_win, id);
    assert!(!ImageStore::has_rgba_image(&sw_win, id));

    let gpu_win =
        Renderer2D::new_with_mode(&app, RenderMode::Auto).expect("Renderer2D in auto mode");
    assert_eq!(gpu_win.mode(), RenderMode::Auto);
    assert_ne!(gpu_win.backend_kind(), RenderBackendKind::Software);
}
