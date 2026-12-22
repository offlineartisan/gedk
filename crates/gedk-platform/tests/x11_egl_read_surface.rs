#![cfg(target_os = "linux")]

use std::ffi::{c_uint, c_void};

use gedk_platform::{
    AccessibilityMode, Backend, PlatformApp, PlatformConfig, WindowConfig, WindowId,
};

#[test]
fn x11_make_current_restores_the_read_surface() {
    if std::env::var_os("DISPLAY").is_none_or(|value| value.is_empty()) {
        eprintln!("skipping X11 EGL test: DISPLAY is not set");
        return;
    }

    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::X11,
        accessibility_mode: AccessibilityMode::Disabled,
        ..Default::default()
    })
    .expect("initialize X11");
    assert_eq!(app.active_backend(), Backend::X11);

    let secondary = app
        .create_window(WindowConfig::default())
        .expect("create a second EGL window");

    type EglHandle = *mut c_void;
    const EGL_DRAW: c_uint = 0x3059;
    const EGL_READ: c_uint = 0x305a;
    let egl = unsafe { libloading::Library::new("libEGL.so.1") }.expect("load EGL");
    unsafe {
        let current_surface = egl
            .get::<unsafe extern "C" fn(c_uint) -> EglHandle>(b"eglGetCurrentSurface")
            .expect("resolve eglGetCurrentSurface");
        let current_display = egl
            .get::<unsafe extern "C" fn() -> EglHandle>(b"eglGetCurrentDisplay")
            .expect("resolve eglGetCurrentDisplay");
        let current_context = egl
            .get::<unsafe extern "C" fn() -> EglHandle>(b"eglGetCurrentContext")
            .expect("resolve eglGetCurrentContext");
        let make_current = egl
            .get::<unsafe extern "C" fn(EglHandle, EglHandle, EglHandle, EglHandle) -> c_uint>(
                b"eglMakeCurrent",
            )
            .expect("resolve eglMakeCurrent");

        app.make_current(secondary).expect("bind secondary window");
        let alternate_read_surface = current_surface(EGL_DRAW);
        app.make_current(WindowId::PRIMARY)
            .expect("bind primary window");
        let draw_surface = current_surface(EGL_DRAW);
        assert_ne!(draw_surface, alternate_read_surface);

        // Change only the live read surface while the wrapper still caches the primary window.
        assert_eq!(
            make_current(
                current_display(),
                draw_surface,
                alternate_read_surface,
                current_context(),
            ),
            1,
            "set a different EGL read surface"
        );
        assert_eq!(current_surface(EGL_READ), alternate_read_surface);

        app.make_current(WindowId::PRIMARY)
            .expect("rebind primary window");
        assert_eq!(current_surface(EGL_DRAW), draw_surface);
        assert_eq!(current_surface(EGL_READ), draw_surface);
    }
}
