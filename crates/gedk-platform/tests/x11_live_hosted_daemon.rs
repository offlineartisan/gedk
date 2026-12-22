#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_ulong, c_void};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::{Command, Stdio};
use std::ptr;
use std::time::{Duration, Instant};

use gedk_platform::testing::{NotoFont, load_noto_font_bytes};
use gedk_platform::{
    AccessibilityMode, Backend, Event, ForeignParent, PlatformApp, PlatformConfig, PlatformError,
    PrimaryWindowMode, Rect, TextDirection, WindowConfig, WindowFlags, WindowId,
};
use gedk_renderer::Renderer2D;

const DAEMON_SOCK_ENV: &str = "OKIT_TEST_X11_DAEMON_SOCK";
const DAEMON_PRIMARY_TITLE: &str = "gp-test-hidden-primary-never-map";

type XDisplay = c_void;
type XWindow = c_ulong;

#[repr(C)]
struct XWindowAttributes {
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    border_width: c_int,
    depth: c_int,
    visual: *mut c_void,
    root: XWindow,
    class: c_int,
    bit_gravity: c_int,
    win_gravity: c_int,
    backing_store: c_int,
    backing_planes: c_ulong,
    backing_pixel: c_ulong,
    save_under: c_int,
    colormap: c_ulong,
    map_installed: c_int,
    map_state: c_int,
    all_event_masks: i64,
    your_event_mask: i64,
    do_not_propagate_mask: i64,
    override_redirect: c_int,
    screen: *mut c_void,
}

const IS_VIEWABLE: c_int = 2;

#[allow(non_snake_case)]
struct X11 {
    _lib: libloading::Library,
    OpenDisplay: unsafe extern "C" fn(*const c_char) -> *mut XDisplay,
    CloseDisplay: unsafe extern "C" fn(*mut XDisplay) -> c_int,
    DefaultScreen: unsafe extern "C" fn(*mut XDisplay) -> c_int,
    RootWindow: unsafe extern "C" fn(*mut XDisplay, c_int) -> XWindow,
    BlackPixel: unsafe extern "C" fn(*mut XDisplay, c_int) -> c_ulong,
    WhitePixel: unsafe extern "C" fn(*mut XDisplay, c_int) -> c_ulong,
    CreateSimpleWindow: unsafe extern "C" fn(
        *mut XDisplay,
        XWindow,
        c_int,
        c_int,
        c_uint,
        c_uint,
        c_uint,
        c_ulong,
        c_ulong,
    ) -> XWindow,
    DestroyWindow: unsafe extern "C" fn(*mut XDisplay, XWindow) -> c_int,
    MapWindow: unsafe extern "C" fn(*mut XDisplay, XWindow) -> c_int,
    StoreName: unsafe extern "C" fn(*mut XDisplay, XWindow, *const c_char) -> c_int,
    FetchName: unsafe extern "C" fn(*mut XDisplay, XWindow, *mut *mut c_char) -> c_int,
    GetWindowAttributes:
        unsafe extern "C" fn(*mut XDisplay, XWindow, *mut XWindowAttributes) -> c_int,
    QueryTree: unsafe extern "C" fn(
        *mut XDisplay,
        XWindow,
        *mut XWindow,
        *mut XWindow,
        *mut *mut XWindow,
        *mut c_uint,
    ) -> c_int,
    Free: unsafe extern "C" fn(*mut c_void) -> c_int,
    Sync: unsafe extern "C" fn(*mut XDisplay, c_int) -> c_int,
}

impl X11 {
    fn load() -> Self {
        let lib = unsafe { libloading::Library::new("libX11.so.6") }
            .or_else(|_| unsafe { libloading::Library::new("libX11.so") })
            .expect("load libX11");
        macro_rules! sym {
            ($name:literal) => {
                unsafe { *lib.get($name).expect("resolve X11 symbol") }
            };
        }
        Self {
            OpenDisplay: sym!(b"XOpenDisplay\0"),
            CloseDisplay: sym!(b"XCloseDisplay\0"),
            DefaultScreen: sym!(b"XDefaultScreen\0"),
            RootWindow: sym!(b"XRootWindow\0"),
            BlackPixel: sym!(b"XBlackPixel\0"),
            WhitePixel: sym!(b"XWhitePixel\0"),
            CreateSimpleWindow: sym!(b"XCreateSimpleWindow\0"),
            DestroyWindow: sym!(b"XDestroyWindow\0"),
            MapWindow: sym!(b"XMapWindow\0"),
            StoreName: sym!(b"XStoreName\0"),
            FetchName: sym!(b"XFetchName\0"),
            GetWindowAttributes: sym!(b"XGetWindowAttributes\0"),
            QueryTree: sym!(b"XQueryTree\0"),
            Free: sym!(b"XFree\0"),
            Sync: sym!(b"XSync\0"),
            _lib: lib,
        }
    }

    unsafe fn children(&self, dpy: *mut XDisplay, win: XWindow) -> Vec<XWindow> {
        let mut root: XWindow = 0;
        let mut parent: XWindow = 0;
        let mut children: *mut XWindow = ptr::null_mut();
        let mut count: c_uint = 0;
        let ok = unsafe {
            (self.QueryTree)(dpy, win, &mut root, &mut parent, &mut children, &mut count)
        };
        if ok == 0 || children.is_null() {
            return Vec::new();
        }
        let slice = unsafe { std::slice::from_raw_parts(children, count as usize) }.to_vec();
        unsafe { (self.Free)(children as *mut c_void) };
        slice
    }

    unsafe fn window_title(&self, dpy: *mut XDisplay, win: XWindow) -> Option<String> {
        let mut name: *mut c_char = ptr::null_mut();
        let ok = unsafe { (self.FetchName)(dpy, win, &mut name) };
        if ok == 0 || name.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(name) }
            .to_string_lossy()
            .into_owned();
        unsafe { (self.Free)(name as *mut c_void) };
        Some(s)
    }

    unsafe fn is_viewable(&self, dpy: *mut XDisplay, win: XWindow) -> bool {
        let mut attrs: XWindowAttributes = unsafe { std::mem::zeroed() };
        let ok = unsafe { (self.GetWindowAttributes)(dpy, win, &mut attrs) };
        ok != 0 && attrs.map_state == IS_VIEWABLE
    }
}

fn draw_and_verify(
    renderer: &mut Renderer2D,
    app: &mut PlatformApp,
    window_id: WindowId,
    clear: [f32; 4],
    rect_color: [f32; 4],
    shaped: &gedk_platform::ShapedText,
) -> (u32, u32) {
    let mut frame = renderer
        .frame(app, window_id, clear)
        .expect("begin GL frame on embedded X11 window");
    let (pw, ph) = frame.metrics().physical_size;
    assert!(pw > 0 && ph > 0, "expected non-zero physical size");
    frame.draw_rect(Rect::new(12.0, 12.0, 100.0, 48.0), rect_color);
    frame
        .draw_shaped_text(shaped, 18.0, 44.0, [1.0, 1.0, 1.0, 1.0])
        .expect("draw shaped text on embedded window");
    let rgba = frame
        .finish_and_readback()
        .expect("finish_and_readback on embedded X11 window");
    assert_eq!(rgba.len(), pw as usize * ph as usize * 4);
    let first = &rgba[0..4];
    assert!(
        rgba.as_chunks::<4>().0.iter().any(|px| px != first),
        "embedded X11 framebuffer must contain non-uniform drawn pixels"
    );
    (pw, ph)
}

fn run_daemon(sock_path: &str) {
    let mut stream = UnixStream::connect(sock_path).expect("daemon connect to fake DAW socket");
    let mut reader = BufReader::new(stream.try_clone().expect("clone unix stream"));

    let a11y_mode = if cfg!(feature = "accessibility") {
        AccessibilityMode::Auto
    } else {
        AccessibilityMode::Disabled
    };

    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::X11,
        accessibility_mode: a11y_mode,
        app_id: None,
        title: DAEMON_PRIMARY_TITLE.to_string(),
        width: 320,
        height: 240,
        resizable: true,
        primary_window_mode: PrimaryWindowMode::Hidden,
        host_pumped: false,
    })
    .expect("daemon PlatformApp::new(Backend::X11, PrimaryWindowMode::Hidden)");

    assert_eq!(app.active_backend(), Backend::X11);
    assert_eq!(app.primary_window_mode(), PrimaryWindowMode::Hidden);
    assert!(matches!(
        app.make_current(WindowId::PRIMARY),
        Err(PlatformError::InvalidWindow(0))
    ));

    let mut text_engine = app.text_engine();
    let latin_bytes = load_noto_font_bytes(NotoFont::Latin).expect("load Noto Latin font");
    let font = text_engine
        .load_font_bytes(&latin_bytes)
        .expect("load font bytes");
    let shaped = text_engine
        .shape_text(
            "Embedded X11 OK",
            font,
            18,
            TextDirection::Ltr,
            Some("en"),
            None,
        )
        .expect("shape text");

    let mut renderer: Option<Renderer2D> = None;
    let mut windows: HashMap<i32, WindowId> = HashMap::new();

    writeln!(stream, "READY").unwrap();
    stream.flush().unwrap();

    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).expect("read command from DAW");
        if n == 0 {
            break;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.is_empty() {
            continue;
        }
        let reply = match parts[0] {
            "OPEN_BAD" => {
                let bogus_xid: u64 = parts[1].parse().unwrap();
                let res = app.create_window(WindowConfig {
                    title: "bogus".to_string(),
                    width: 240,
                    height: 160,
                    foreign_parent: Some(ForeignParent::X11(bogus_xid)),
                    ..Default::default()
                });
                match res {
                    Err(PlatformError::InvalidWindowConfig(_)) => "OK_REJECTED".to_string(),
                    other => format!("ERR expected InvalidWindowConfig, got {other:?}"),
                }
            }
            "OPEN" => {
                let xid: u64 = parts[1].parse().unwrap();
                let w: u32 = parts[2].parse().unwrap();
                let h: u32 = parts[3].parse().unwrap();
                let win_id = app
                    .create_window(WindowConfig {
                        title: format!("embedded-{xid}"),
                        width: w,
                        height: h,
                        foreign_parent: Some(ForeignParent::X11(xid)),
                        ..Default::default()
                    })
                    .expect("create foreign-parented X11 child window");
                windows.insert(win_id.raw(), win_id);

                if renderer.is_none() {
                    renderer = Some(Renderer2D::new(&app).expect("Renderer2D::new on X11"));
                }

                #[cfg(feature = "accessibility")]
                {
                    let mut tree = app.accessibility_tree(win_id);
                    let root = tree.root().expect("embedded window a11y root");
                    tree.set_name(root, "Embedded X11 Editor").unwrap();
                    tree.set_bounds(root, Rect::new(0.0, 0.0, w as f32, h as f32))
                        .unwrap();
                    tree.commit().expect("commit embedded a11y tree");
                }

                let (pw, ph) = draw_and_verify(
                    renderer.as_mut().unwrap(),
                    &mut app,
                    win_id,
                    [0.10, 0.14, 0.22, 1.0],
                    [0.85, 0.30, 0.20, 1.0],
                    &shaped,
                );
                let _ = app.poll_events().expect("poll_events after OPEN");
                format!("OK {} {} {}", win_id.raw(), pw, ph)
            }
            "RESIZE" => {
                let raw_id: i32 = parts[1].parse().unwrap();
                let w: u32 = parts[2].parse().unwrap();
                let h: u32 = parts[3].parse().unwrap();
                let win_id = windows[&raw_id];
                app.set_window_size(win_id, w, h)
                    .expect("set_window_size on embedded X11 child");
                let metrics = app
                    .window_metrics(win_id)
                    .expect("window_metrics after set_window_size");
                let _ = app.poll_events().expect("poll_events after RESIZE");
                let (pw, ph) = draw_and_verify(
                    renderer.as_mut().unwrap(),
                    &mut app,
                    win_id,
                    [0.12, 0.22, 0.14, 1.0],
                    [0.95, 0.78, 0.20, 1.0],
                    &shaped,
                );
                format!(
                    "OK {} {} {} {}",
                    metrics.logical_size.0, metrics.logical_size.1, pw, ph
                )
            }
            "POPUP" => {
                let raw_id: i32 = parts[1].parse().unwrap();
                let parent_id = windows[&raw_id];
                let popup_id = app
                    .create_window(WindowConfig {
                        title: "embedded-breakout-popup".to_string(),
                        width: 160,
                        height: 90,
                        flags: WindowFlags::POPUP | WindowFlags::NO_FOCUS,
                        parent: Some(parent_id),
                        anchor: Some(Rect::new(20.0, 20.0, 96.0, 24.0)),
                        ..Default::default()
                    })
                    .expect("create breakout popup anchored to embedded X11 editor");
                let _ = draw_and_verify(
                    renderer.as_mut().unwrap(),
                    &mut app,
                    popup_id,
                    [0.20, 0.14, 0.26, 1.0],
                    [0.30, 0.85, 0.50, 1.0],
                    &shaped,
                );
                let _ = app.poll_events().expect("poll_events with popup");
                app.destroy_window(popup_id)
                    .expect("destroy breakout popup");
                "OK".to_string()
            }
            "CLOSE" => {
                let raw_id: i32 = parts[1].parse().unwrap();
                let win_id = windows.remove(&raw_id).unwrap();
                app.destroy_window(win_id)
                    .expect("destroy embedded X11 window");
                let _ = app.poll_events().expect("poll_events after CLOSE");
                "OK".to_string()
            }
            "WAIT_DESTROYED" => {
                let dead_raw: i32 = parts[1].parse().unwrap();
                let alive_raw: i32 = parts[2].parse().unwrap();
                let dead_id = windows[&dead_raw];
                let alive_id = windows[&alive_raw];

                let deadline = Instant::now() + Duration::from_secs(3);
                let mut saw_destroyed = false;
                while Instant::now() < deadline {
                    let events = app
                        .poll_events()
                        .expect("poll_events after abrupt parent destruction");
                    if events.iter().any(|ev| {
                        matches!(ev, Event::WindowDestroyed { window_id } if *window_id == dead_id)
                    }) {
                        saw_destroyed = true;
                        break;
                    }
                    // Also verify rendering sibling stays healthy while waiting.
                    let _ = draw_and_verify(
                        renderer.as_mut().unwrap(),
                        &mut app,
                        alive_id,
                        [0.14, 0.18, 0.28, 1.0],
                        [0.35, 0.80, 0.90, 1.0],
                        &shaped,
                    );
                    std::thread::sleep(Duration::from_millis(15));
                }

                if !saw_destroyed {
                    let mc = app.make_current(dead_id);
                    let sb = app.swap_buffers(dead_id);
                    let wm = app.window_metrics(dead_id);
                    format!(
                        "ERR did not observe Event::WindowDestroyed (mc={mc:?}, sb={sb:?}, wm={wm:?})"
                    )
                } else {
                    // Dead handle must reject operations and accept one idempotent destroy_window.
                    let metrics_err = app.window_metrics(dead_id);
                    let idempotent_destroy = app.destroy_window(dead_id);
                    let second_destroy = app.destroy_window(dead_id);
                    windows.remove(&dead_raw);

                    // Sibling must still render cleanly!
                    let (pw, ph) = draw_and_verify(
                        renderer.as_mut().unwrap(),
                        &mut app,
                        alive_id,
                        [0.14, 0.18, 0.28, 1.0],
                        [0.90, 0.45, 0.20, 1.0],
                        &shaped,
                    );

                    if !matches!(metrics_err, Err(PlatformError::InvalidWindow(id)) if id == dead_raw)
                    {
                        format!("ERR expected InvalidWindow for dead metrics, got {metrics_err:?}")
                    } else if idempotent_destroy.is_err() {
                        format!(
                            "ERR expected idempotent Ok(()) on first destroy_window, got {idempotent_destroy:?}"
                        )
                    } else if !matches!(second_destroy, Err(PlatformError::InvalidWindow(id)) if id == dead_raw)
                    {
                        format!(
                            "ERR expected InvalidWindow on second destroy_window, got {second_destroy:?}"
                        )
                    } else {
                        format!("OK {pw} {ph}")
                    }
                }
            }
            "QUIT" => {
                for (_, wid) in windows.drain() {
                    let _ = app.destroy_window(wid);
                }
                // Drop Renderer2D while ZERO editors are open in PrimaryWindowMode::Hidden!
                drop(renderer);
                writeln!(stream, "BYE").unwrap();
                stream.flush().unwrap();
                break;
            }
            other => format!("ERR unknown cmd {other}"),
        };
        writeln!(stream, "{reply}").unwrap();
        stream.flush().unwrap();
    }
}

fn send_cmd(stream: &mut UnixStream, reader: &mut BufReader<UnixStream>, cmd: &str) -> String {
    writeln!(stream, "{cmd}").expect("write command to daemon");
    stream.flush().expect("flush command to daemon");
    let mut line = String::new();
    reader.read_line(&mut line).expect("read reply from daemon");
    line.trim().to_string()
}

#[test]
fn x11_live_hosted_daemon_cross_process_embedding() {
    if let Ok(sock_path) = std::env::var(DAEMON_SOCK_ENV) {
        run_daemon(&sock_path);
        return;
    }

    if std::env::var_os("DISPLAY").is_none_or(|v| v.is_empty()) {
        eprintln!("skipping x11_live_hosted_daemon: DISPLAY is not set");
        return;
    }

    let x11 = X11::load();
    let dpy = unsafe { (x11.OpenDisplay)(ptr::null()) };
    assert!(!dpy.is_null(), "fake DAW failed to open X11 DISPLAY");

    let screen = unsafe { (x11.DefaultScreen)(dpy) };
    let root = unsafe { (x11.RootWindow)(dpy, screen) };
    let black = unsafe { (x11.BlackPixel)(dpy, screen) };
    let white = unsafe { (x11.WhitePixel)(dpy, screen) };

    // Create a fake DAW top-level window with two host slot subwindows.
    let daw_top = unsafe { (x11.CreateSimpleWindow)(dpy, root, 40, 40, 760, 360, 1, white, black) };
    let daw_title = CString::new("Fake DAW Host Window").unwrap();
    unsafe { (x11.StoreName)(dpy, daw_top, daw_title.as_ptr()) };

    let slot_a =
        unsafe { (x11.CreateSimpleWindow)(dpy, daw_top, 10, 10, 320, 240, 1, white, black) };
    let slot_b =
        unsafe { (x11.CreateSimpleWindow)(dpy, daw_top, 350, 10, 320, 240, 1, white, black) };

    // Create and immediately destroy a dummy X11 window to produce a genuinely dead XID.
    let dead_xid = unsafe { (x11.CreateSimpleWindow)(dpy, daw_top, 0, 0, 16, 16, 0, white, black) };
    unsafe {
        (x11.DestroyWindow)(dpy, dead_xid);
        (x11.MapWindow)(dpy, slot_a);
        (x11.MapWindow)(dpy, slot_b);
        (x11.MapWindow)(dpy, daw_top);
        (x11.Sync)(dpy, 0);
    }

    // Bind a unique Unix domain socket (kept short for sockaddr_un::sun_path limit)
    // and spawn this test binary as the daemon child process.
    let sock_dir = {
        let tmp = std::env::temp_dir();
        if tmp.as_os_str().len() <= 60 {
            tmp
        } else {
            std::path::PathBuf::from("/tmp")
        }
    };
    let sock_path = sock_dir.join(format!("gp-x11-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&sock_path);
    let listener = UnixListener::bind(&sock_path).expect("bind fake DAW unix socket");

    let exe = std::env::current_exe().expect("current_exe");
    let mut child = Command::new(exe)
        .arg("--exact")
        .arg("x11_live_hosted_daemon_cross_process_embedding")
        .arg("--nocapture")
        .env(DAEMON_SOCK_ENV, &sock_path)
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn X11 daemon child process");

    let (mut stream, _) = listener.accept().expect("accept daemon connection");
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));

    let mut ready = String::new();
    reader.read_line(&mut ready).expect("read READY");
    assert_eq!(ready.trim(), "READY");

    // 1. Verify zero stray visible primary window mapped by the daemon.
    unsafe {
        (x11.Sync)(dpy, 0);
        for w in x11.children(dpy, root) {
            if x11.is_viewable(dpy, w)
                && x11.window_title(dpy, w).as_deref() == Some(DAEMON_PRIMARY_TITLE)
            {
                panic!(
                    "daemon mapped a visible primary window ({w:#x}) in PrimaryWindowMode::Hidden!"
                );
            }
        }
    }

    // 2. Bogus/dead XID must fail with InvalidWindowConfig without aborting the daemon.
    assert_eq!(
        send_cmd(&mut stream, &mut reader, &format!("OPEN_BAD {dead_xid}")),
        "OK_REJECTED"
    );

    // 3. Cross-process embed into slot_a and slot_b, verify XQueryTree parentage.
    let rep_a = send_cmd(&mut stream, &mut reader, &format!("OPEN {slot_a} 320 240"));
    assert!(rep_a.starts_with("OK "), "OPEN slot_a failed: {rep_a}");
    let id_a: i32 = rep_a.split_whitespace().nth(1).unwrap().parse().unwrap();

    let rep_b = send_cmd(&mut stream, &mut reader, &format!("OPEN {slot_b} 320 240"));
    assert!(rep_b.starts_with("OK "), "OPEN slot_b failed: {rep_b}");
    let id_b: i32 = rep_b.split_whitespace().nth(1).unwrap().parse().unwrap();

    unsafe {
        (x11.Sync)(dpy, 0);
        let children_a = x11.children(dpy, slot_a);
        let children_b = x11.children(dpy, slot_b);
        assert!(
            !children_a.is_empty(),
            "expected embedded daemon child reparented into slot_a"
        );
        assert!(
            !children_b.is_empty(),
            "expected embedded daemon child reparented into slot_b"
        );
    }

    // 4. Programmatic resize updates BOTH window_metrics and EGL backbuffer dimensions.
    let rep_resize = send_cmd(&mut stream, &mut reader, &format!("RESIZE {id_a} 360 260"));
    assert!(rep_resize.starts_with("OK "), "RESIZE failed: {rep_resize}");
    let resize_nums: Vec<u32> = rep_resize
        .split_whitespace()
        .skip(1)
        .map(|s| s.parse().unwrap())
        .collect();
    assert_eq!(
        (resize_nums[0], resize_nums[1]),
        (360, 260),
        "logical metrics must update synchronously"
    );
    assert!(
        resize_nums[2] >= 360 && resize_nums[3] >= 260,
        "EGL backbuffer pixel size must reflect resize: {resize_nums:?}"
    );

    // 5. Breakout popup anchored to embedded slot_a.
    assert_eq!(
        send_cmd(&mut stream, &mut reader, &format!("POPUP {id_a}")),
        "OK"
    );

    // 6. Close both editors down to zero open windows and reopen both cleanly.
    assert_eq!(
        send_cmd(&mut stream, &mut reader, &format!("CLOSE {id_a}")),
        "OK"
    );
    assert_eq!(
        send_cmd(&mut stream, &mut reader, &format!("CLOSE {id_b}")),
        "OK"
    );
    let rep_a2 = send_cmd(&mut stream, &mut reader, &format!("OPEN {slot_a} 300 220"));
    assert!(rep_a2.starts_with("OK "), "reopen slot_a failed: {rep_a2}");
    let id_a2: i32 = rep_a2.split_whitespace().nth(1).unwrap().parse().unwrap();
    let rep_b2 = send_cmd(&mut stream, &mut reader, &format!("OPEN {slot_b} 300 220"));
    assert!(rep_b2.starts_with("OK "), "reopen slot_b failed: {rep_b2}");
    let id_b2: i32 = rep_b2.split_whitespace().nth(1).unwrap().parse().unwrap();

    // 7. Abrupt host parent destruction: destroy slot_a WITHOUT telling daemon first!
    unsafe {
        (x11.DestroyWindow)(dpy, slot_a);
        (x11.Sync)(dpy, 0);
    }
    let rep_dead = send_cmd(
        &mut stream,
        &mut reader,
        &format!("WAIT_DESTROYED {id_a2} {id_b2}"),
    );
    assert!(
        rep_dead.starts_with("OK "),
        "abrupt parent destruction handling failed: {rep_dead}"
    );

    // 8. Clean shutdown of daemon (including Renderer2D drop with zero open editors).
    assert_eq!(send_cmd(&mut stream, &mut reader, "QUIT"), "BYE");

    let status = child.wait().expect("wait for daemon child");
    assert!(status.success(), "daemon exited unsuccessfully: {status}");

    unsafe {
        (x11.DestroyWindow)(dpy, daw_top);
        (x11.CloseDisplay)(dpy);
    }
    let _ = std::fs::remove_file(&sock_path);
}
