#![cfg(target_os = "linux")]

// The same production module also compiles with rustc --test, without Cargo or
// gedk-sys. This is intentional: the default platform crate links C++.
#[allow(dead_code, unused_imports)]
#[path = "../src/gl_linux/mod.rs"]
mod gl_linux;

use gl_linux::{Binding, Context, Export, Framebuffer, Origin};
use std::ffi::{CStr, c_void};
use std::io::Read;
use std::os::fd::AsRawFd;

unsafe fn proc<T: Copy>(ctx: &Context, name: &str) -> T {
    let pointer = ctx.get_proc_address(name);
    assert!(!pointer.is_null(), "{name}");
    unsafe { std::mem::transmute_copy(&pointer) }
}

#[test]
fn core_render_export_and_rebind() {
    let ctx = Context::create().expect("native Core EGL context (required, no skip)");
    let get: unsafe extern "C" fn(u32, *mut i32) = unsafe { proc(&ctx, "glGetIntegerv") };
    let get_string: unsafe extern "C" fn(u32) -> *const std::ffi::c_char =
        unsafe { proc(&ctx, "glGetString") };
    let mut major = 0;
    let mut minor = 0;
    let mut profile = 0;
    unsafe {
        get(0x821B, &mut major);
        get(0x821C, &mut minor);
        get(0x9126, &mut profile);
    }
    assert!((major, minor) >= (3, 3));
    assert_ne!(profile & 1, 0);
    println!(
        "GL {}",
        unsafe { CStr::from_ptr(get_string(0x1F02)) }.to_string_lossy()
    );
    println!("METRIC pure_rust_core_context 1");

    let cached_loads = ctx.proc_address_loads();
    {
        let owned = Framebuffer::new(&ctx, 1, 1).unwrap();
        owned.clear([1.0, 0.0, 0.0, 1.0]).unwrap();
        owned.export_shm().unwrap();
        let _ = owned.export_dmabuf();
    }
    let export_loads = ctx.proc_address_loads() - cached_loads;
    assert_eq!(
        export_loads, 0,
        "frame creation and export must use cached entry points"
    );
    println!("METRIC pure_rust_export_proc_lookups {export_loads}");

    let first = Framebuffer::new(&ctx, 3, 2).expect("RGBA8 framebuffer");
    first.clear([1.0, 0.0, 0.0, 1.0]).unwrap();
    // A different top row detects origin mistakes and channel swaps in SHM.
    let enable: unsafe extern "C" fn(u32) = unsafe { proc(&ctx, "glEnable") };
    let disable: unsafe extern "C" fn(u32) = unsafe { proc(&ctx, "glDisable") };
    let scissor: unsafe extern "C" fn(i32, i32, i32, i32) = unsafe { proc(&ctx, "glScissor") };
    unsafe {
        enable(0x0C11);
        scissor(0, 1, 3, 1);
    }
    first.clear([0.0, 0.0, 1.0, 1.0]).unwrap();
    unsafe {
        disable(0x0C11);
    }
    let pixels = first.read_rgba().unwrap();
    assert_eq!(&pixels[..12], &[0, 0, 255, 255].repeat(3));
    assert_eq!(&pixels[12..], &[255, 0, 0, 255].repeat(3));
    println!("METRIC pure_rust_readback 1");

    let native = first.export_dmabuf();
    match native {
        Ok(ref native) => {
            assert_eq!((native.width, native.height), (3, 2));
            assert_ne!(native.fourcc, 0);
            assert!((1..=4).contains(&native.planes.len()));
            assert_eq!(native.origin, Origin::BottomLeft);
            for plane in &native.planes {
                assert!(plane.fd.as_raw_fd() >= 0);
                assert!(plane.stride > 0);
            }
            println!(
                "DMA-BUF format {:x} modifier {:x}",
                native.fourcc, native.modifier
            );
            assert!(matches!(first.export(|_| true).unwrap(), Export::DmaBuf(_)));
            println!("METRIC pure_rust_dmabuf_export 1");
        }
        Err(error) => {
            println!("DMA-BUF unavailable: {error}; SHM remains required");
            println!("METRIC pure_rust_dmabuf_export 0");
        }
    }
    // Simulate a compositor rejecting the format/modifier (including nonlinear
    // vendor modifiers). A successful export does not imply import support.
    let Export::Shm(shm) = first.export(|_| false).unwrap() else {
        panic!("forced SHM");
    };
    assert_eq!((shm.width, shm.height, shm.stride, shm.len), (3, 2, 12, 24));
    assert_eq!(shm.fourcc, 0x34325241);
    assert_eq!(shm.origin, Origin::TopLeft);
    let mut file = std::fs::File::from(shm.fd);
    // Exported descriptors are ready for pread/mmap by the receiver.
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(0)).unwrap();
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    assert_eq!(&bytes[..12], &[255, 0, 0, 255].repeat(3));
    assert_eq!(&bytes[12..], &[0, 0, 255, 255].repeat(3));
    println!("METRIC pure_rust_shm_export 1");

    // A second live context shares EGLDisplay lifetime but not GL objects.
    let binding = unsafe { Binding::capture().unwrap() };
    {
        let other = Context::create().unwrap();
        let second = Framebuffer::new(&other, 1, 1).unwrap();
        second.clear([0.0, 1.0, 0.0, 1.0]).unwrap();
        assert_eq!(second.read_rgba().unwrap(), [0, 255, 0, 255]);
    }
    unsafe {
        binding.make_any_current().unwrap();
    }
    assert_eq!(first.read_rgba().unwrap(), pixels);
    println!("METRIC pure_rust_context_rebind 1");

    // Change surface bindings while keeping context identity. A fast path
    // comparing only eglGetCurrentContext would leave this pbuffer current.
    type Handle = *mut c_void;
    let current_display: unsafe extern "C" fn() -> Handle =
        unsafe { proc(&ctx, "eglGetCurrentDisplay") };
    let current_context: unsafe extern "C" fn() -> Handle =
        unsafe { proc(&ctx, "eglGetCurrentContext") };
    let query_context: unsafe extern "C" fn(Handle, Handle, i32, *mut i32) -> u32 =
        unsafe { proc(&ctx, "eglQueryContext") };
    let choose: unsafe extern "C" fn(Handle, *const i32, *mut Handle, i32, *mut i32) -> u32 =
        unsafe { proc(&ctx, "eglChooseConfig") };
    let create_surface: unsafe extern "C" fn(Handle, Handle, *const i32) -> Handle =
        unsafe { proc(&ctx, "eglCreatePbufferSurface") };
    let make_current: unsafe extern "C" fn(Handle, Handle, Handle, Handle) -> u32 =
        unsafe { proc(&ctx, "eglMakeCurrent") };
    let current_surface: unsafe extern "C" fn(u32) -> Handle =
        unsafe { proc(&ctx, "eglGetCurrentSurface") };
    let destroy_surface: unsafe extern "C" fn(Handle, Handle) -> u32 =
        unsafe { proc(&ctx, "eglDestroySurface") };
    unsafe {
        let display = current_display();
        let context = current_context();
        let draw = current_surface(0x3059);
        let read = current_surface(0x305A);
        let mut config_id = 0;
        assert_ne!(query_context(display, context, 0x3028, &mut config_id), 0);
        let mut config = std::ptr::null_mut();
        let mut count = 0;
        assert_ne!(
            choose(
                display,
                [0x3028, config_id, 0x3038].as_ptr(),
                &mut config,
                1,
                &mut count
            ),
            0
        );
        assert_eq!(count, 1);
        let alternate = create_surface(display, config, [0x3057, 1, 0x3056, 1, 0x3038].as_ptr());
        assert!(!alternate.is_null());
        assert_ne!(make_current(display, alternate, alternate, context), 0);
        assert_eq!(current_context(), context);
        // eglBindAPI is thread state, not the existing context's client API.
        let bind_api: unsafe extern "C" fn(u32) -> u32 = proc(&ctx, "eglBindAPI");
        assert_ne!(bind_api(0x30A0), 0);
        let binding = Binding::capture().unwrap();
        assert_eq!(binding.client_api(), 0x30A2);
        binding.make_any_current().unwrap();
        assert_eq!(current_surface(0x3059), alternate);
        assert_eq!(current_surface(0x305A), alternate);
        println!("METRIC pure_rust_binding_surface_preserved 1");
        ctx.make_current().unwrap();
        assert_eq!(current_surface(0x3059), draw);
        assert_eq!(current_surface(0x305A), read);
        assert_ne!(destroy_surface(display, alternate), 0);
    }
    println!("METRIC pure_rust_surface_restore 1");
    // Buffers own their native context, including when the creating handle is
    // gone and several buffers are stored alongside each other in a swapchain.
    let creator = Context::create().unwrap();
    let buffers = vec![
        Framebuffer::new(&creator, 1, 1).unwrap(),
        Framebuffer::new(&creator, 1, 1).unwrap(),
    ];
    drop(creator);
    for buffer in buffers {
        buffer.clear([0.0, 1.0, 0.0, 1.0]).unwrap();
        assert_eq!(buffer.read_rgba().unwrap(), [0, 255, 0, 255]);
    }
    println!("METRIC pure_rust_framebuffer_context_ownership 1");
}

#[test]
fn software_core_render_export() {
    if std::env::var_os("OKIT_SOFTWARE_GL_CHILD").is_some() {
        return;
    }
    let vendor = "/usr/share/glvnd/egl_vendor.d/50_mesa.json";
    assert!(
        std::path::Path::new(vendor).is_file(),
        "Mesa software EGL provider required for Linux gate"
    );
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "core_render_export_and_rebind", "--nocapture"])
        .env("OKIT_SOFTWARE_GL_CHILD", "1")
        .env("__EGL_VENDOR_LIBRARY_FILENAMES", vendor)
        .env("LIBGL_ALWAYS_SOFTWARE", "1")
        .env("GALLIUM_DRIVER", "llvmpipe")
        .output()
        .unwrap();
    print!("{}", String::from_utf8_lossy(&output.stdout));
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success());
    println!("METRIC pure_rust_software_context 1");
}
