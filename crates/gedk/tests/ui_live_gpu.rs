//! Live GPU end-to-end test for `gedk`: renders a full Flexbox + CSS Grid view tree
//! with rounded/bordered/shadowed quads, wavy underline, monochrome icon, polychrome image,
//! and AccessKit sync to the live Wayland/X11 framebuffer and validates GPU pixel readback.

use gedk::prelude::*;
use gedk_platform::{
    AccessibilityMode, AccessibilityRole, Backend, ImageId, PlatformApp, PlatformConfig,
    SpriteId, WindowId,
};
use gedk::renderer::Renderer2D;

struct LiveView {
    icon_id: SpriteId,
    image_id: ImageId,
}

impl Render for LiveView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .p(px(20.0))
            .gap(px(16.0))
            .bg(rgb(0x0B0F1A))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(12.0))
                    .h(px(64.0))
                    .p(px(12.0))
                    .rounded_lg()
                    .bg(rgb(0x1D4ED8))
                    .border_2()
                    .border_color(rgb(0x93C5FD))
                    .shadow_md()
                    .a11y_role(AccessibilityRole::Region)
                    .a11y_name("Header Card")
                    .child(icon(self.icon_id).size(px(24.0)).color(rgb(0xFACC15)))
                    .child(
                        div()
                            .underline_wavy(rgb(0xF87171))
                            .child("UI Live GPU Verification"),
                    ),
            )
            .child(
                div()
                    .grid()
                    .grid_cols(2)
                    .gap(px(16.0))
                    .flex_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_lg()
                            .bg(rgb(0x16A34A))
                            .child(img(self.image_id).w(px(64.0)).h(px(64.0)).rounded_md()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_lg()
                            .bg(rgb(0xDC2626))
                            .border_2()
                            .border_dashed()
                            .border_color(rgb(0xFDE047))
                            .child(
                                svg()
                                    .source(r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M 4 12 A 8 8 0 1 1 20 12"/></svg>"#)
                                    .size(px(36.0))
                                    .color(rgb(0xFFFFFF)),
                            ),
                    ),
            )
    }
}

fn main() {
    ui_live_gpu_renders_layout_cards_and_sprites();
}

fn ui_live_gpu_renders_layout_cards_and_sprites() {
    let mut platform = PlatformApp::new(PlatformConfig {
        backend: Backend::Auto,
        accessibility_mode: AccessibilityMode::Always,
        title: "ui-live-gpu".to_string(),
        width: 480,
        height: 320,
        resizable: false,
        ..Default::default()
    })
    .expect("create native platform");

    let mut renderer = Renderer2D::new(&platform).expect("create renderer");
    let icon_id = renderer
        .register_monochrome_sprite(24, 24, &vec![255u8; 24 * 24])
        .unwrap();
    let mut img_rgba = Vec::with_capacity(64 * 64 * 4);
    for _ in 0..(64 * 64) {
        img_rgba.extend_from_slice(&[245, 180, 30, 255]);
    }
    let image_id = renderer.register_rgba_image(64, 64, &img_rgba).unwrap();

    let mut app = App::new();
    app.attach_text_engine(platform.text_engine(), None);
    let view = app.new_entity(|_| LiveView { icon_id, image_id });

    let metrics = platform.window_metrics(WindowId::PRIMARY).unwrap();
    let mut window = Window::new(
        WindowId::PRIMARY,
        Size::new(
            px(metrics.logical_size.0 as f32),
            px(metrics.logical_size.1 as f32),
        ),
        metrics.scale_factor,
    );
    window.draw(&view, &mut app);
    window.sync_accessibility(&mut platform).unwrap();
    let pixels = window
        .render_and_readback(&mut renderer, &mut platform, [0.04, 0.06, 0.1, 1.0])
        .unwrap();

    // Verify blue header card, green left grid card, and red right grid card all rendered!
    let mut blue_px = 0usize;
    let mut green_px = 0usize;
    let mut red_px = 0usize;
    let mut gold_px = 0usize;
    for chunk in pixels.as_chunks::<4>().0.iter() {
        let (r, g, b) = (chunk[0], chunk[1], chunk[2]);
        if b > 180 && r < 60 && g < 110 {
            blue_px += 1;
        }
        if g > 140 && r < 50 && b < 100 {
            green_px += 1;
        }
        if r > 180 && g < 60 && b < 60 {
            red_px += 1;
        }
        if r > 200 && g > 150 && b < 60 {
            gold_px += 1;
        }
    }
    assert!(blue_px > 500, "expected blue header card, got {blue_px}");
    assert!(
        green_px > 500,
        "expected green left grid cell, got {green_px}"
    );
    assert!(red_px > 500, "expected red right grid cell, got {red_px}");
    assert!(
        gold_px > 200,
        "expected gold sprite/image pixels, got {gold_px}"
    );
}
