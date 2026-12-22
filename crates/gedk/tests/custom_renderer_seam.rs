//! Verifies `gedk::SceneRunner` works both with a pure-MIT custom `SceneRenderer` (zero
//! `gedk-renderer` imports) and with `gedk_renderer::OffscreenRenderer` (`Auto` / `Software`).

use std::collections::HashMap;
use std::sync::Arc;

#[cfg(any(feature = "renderer-gpu", feature = "renderer-software"))]
use gedk::platform::render::RenderMode;
use gedk::platform::render::{
    FrameRenderStats, ImageStore, PixelOrigin, RenderBackendKind, SceneRenderer,
};
use gedk::platform::{ImageId, Result, Scene, TextEngine};
use gedk::prelude::*;

struct DemoView {
    clicks: u32,
}

impl Render for DemoView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(rgb(0x1e2430))
            .p(px(12.0))
            .child(
                div()
                    .w(px(64.0))
                    .h(px(32.0))
                    .bg(if self.clicks == 0 {
                        rgb(0xd93829)
                    } else {
                        rgb(0x28b85a)
                    })
                    .rounded(px(4.0)),
            )
    }
}

struct PureMitCustomRenderer {
    images: HashMap<ImageId, (u32, u32)>,
    rendered_scenes: usize,
    last_primitive_count: usize,
}

impl ImageStore for PureMitCustomRenderer {
    fn register_rgba_image_arc_with_id(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        _rgba: Arc<[u8]>,
    ) -> Result<()> {
        self.images.insert(id, (width, height));
        Ok(())
    }

    fn update_rgba_image_arc(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        _rgba: Arc<[u8]>,
    ) -> Result<()> {
        self.images.insert(id, (width, height));
        Ok(())
    }

    fn has_rgba_image(&self, id: ImageId) -> bool {
        self.images.contains_key(&id)
    }

    fn unregister_rgba_image(&mut self, id: ImageId) {
        self.images.remove(&id);
    }
}

impl SceneRenderer for PureMitCustomRenderer {
    fn backend_kind(&self) -> RenderBackendKind {
        RenderBackendKind::Custom("mit-byo-renderer")
    }

    fn render_scene_to_bgra(
        &mut self,
        scene: &Scene,
        _text_engine: &TextEngine,
        size: (u32, u32),
        _scale: f32,
        _clear: [f32; 4],
        _origin: PixelOrigin,
        out_bgra: &mut Vec<u8>,
    ) -> Result<FrameRenderStats> {
        self.rendered_scenes += 1;
        self.last_primitive_count = scene.primitive_count();
        out_bgra.clear();
        out_bgra.resize((size.0 * size.1 * 4) as usize, 0xff);
        Ok(FrameRenderStats {
            draw_calls: 1,
            instance_bytes: 0,
            texture_upload_bytes: 0,
            software: None,
        })
    }
}

#[test]
fn scene_runner_drives_pure_mit_custom_renderer() {
    let custom = PureMitCustomRenderer {
        images: HashMap::new(),
        rendered_scenes: 0,
        last_primitive_count: 0,
    };
    let mut runner = SceneRunner::new((128, 96), 1.0, custom, |app, _| {
        app.new_entity(|_| DemoView { clicks: 0 })
    })
    .expect("create SceneRunner with custom MIT renderer");

    assert_eq!(
        runner.backend_kind(),
        RenderBackendKind::Custom("mit-byo-renderer")
    );

    let first = runner.frame([0.0, 0.0, 0.0, 1.0]).expect("first frame");
    assert!(first.redrawn);
    assert_eq!(runner.renderer.rendered_scenes, 1);
    assert!(runner.renderer.last_primitive_count >= 2);
    assert_eq!(runner.pixels().len(), 128 * 96 * 4);

    // Unchanged frame must skip rendering and retain pixels.
    let second = runner.frame([0.0, 0.0, 0.0, 1.0]).expect("second frame");
    assert!(!second.redrawn);
    assert_eq!(runner.renderer.rendered_scenes, 1);

    // Mutating view state triggers redraw through custom renderer.
    runner.app.update_entity(&runner.root, |v, cx| {
        v.clicks = 1;
        cx.notify();
    });
    let third = runner.frame([0.0, 0.0, 0.0, 1.0]).expect("third frame");
    assert!(third.redrawn);
    assert_eq!(runner.renderer.rendered_scenes, 2);
}

#[cfg(any(feature = "renderer-gpu", feature = "renderer-software"))]
#[test]
fn scene_runner_unified_auto_and_software_render_real_pixels() {
    let mut sw_runner = SceneRunner::new_unified((128, 96), 1.0, RenderMode::Software, |app, _| {
        app.new_entity(|_| DemoView { clicks: 0 })
    })
    .expect("create software SceneRunner");
    assert_eq!(sw_runner.backend_kind(), RenderBackendKind::Software);
    let stats = sw_runner.frame([0.0, 0.0, 0.0, 1.0]).expect("software frame");
    assert!(stats.redrawn);
    let sw_rgba = sw_runner.rgba_pixels();
    // Sample inside the red box at (32, 24)
    let idx = (24 * 128 + 32) * 4;
    assert!(
        sw_rgba[idx] > 190 && sw_rgba[idx + 1] < 80 && sw_rgba[idx + 2] < 80,
        "expected red box pixel, got {:?}",
        &sw_rgba[idx..idx + 4]
    );

    let mut auto_runner = SceneRunner::new_auto((128, 96), 1.0, |app, _| {
        app.new_entity(|_| DemoView { clicks: 0 })
    })
    .expect("create auto SceneRunner");
    let auto_stats = auto_runner.frame([0.0, 0.0, 0.0, 1.0]).expect("auto frame");
    assert!(auto_stats.redrawn);
    let auto_rgba = auto_runner.rgba_pixels();
    assert!(
        auto_rgba[idx].abs_diff(sw_rgba[idx]) <= 4
            && auto_rgba[idx + 1].abs_diff(sw_rgba[idx + 1]) <= 4
            && auto_rgba[idx + 2].abs_diff(sw_rgba[idx + 2]) <= 4,
        "expected GPU/Auto and Software pixel parity, auto={:?} sw={:?}",
        &auto_rgba[idx..idx + 4],
        &sw_rgba[idx..idx + 4]
    );
}
