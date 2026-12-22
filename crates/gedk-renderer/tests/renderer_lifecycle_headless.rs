use gedk_platform::{
    AccessibilityMode, Backend, PlatformApp, PlatformConfig, PlatformError, WindowId,
};
use gedk_renderer::Renderer2D;

#[test]
fn renderer_lazy_init_headless_rejection_and_post_app_drop_safety() {
    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "Renderer Headless Lifecycle".to_string(),
        width: 640,
        height: 480,
        resizable: true,
        ..Default::default()
    })
    .expect("Headless PlatformApp init");

    // 1. Renderer2D::new succeeds on Headless with zero GL calls and no prior make_current.
    let mut renderer = Renderer2D::new(&app).expect("Renderer2D::new must succeed on Headless");

    // 2. Opening a Frame on Headless returns HeadlessNoFramebuffer before any GL work.
    let frame_err = renderer
        .frame(&mut app, WindowId::PRIMARY, [0.1, 0.2, 0.3, 1.0])
        .err()
        .expect("Renderer2D::frame must return HeadlessNoFramebuffer on Headless");
    assert!(
        matches!(frame_err, PlatformError::HeadlessNoFramebuffer),
        "expected HeadlessNoFramebuffer, got {frame_err:?}"
    );

    // 3. Dropping PlatformApp BEFORE Renderer2D leaves Renderer2D::drop as a safe no-op.
    drop(app);
    drop(renderer);
}
