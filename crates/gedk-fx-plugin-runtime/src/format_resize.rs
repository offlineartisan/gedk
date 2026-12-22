//! Thin CLAP format wrapper intercept adding host-driven editor resizing
//! (`clap.gui` `can_resize` / `get_resize_hints` / `adjust_size` / `set_size`)
//! on top of `nih-plug`'s generated wrapper.
//!
//! Panels with `EffectSpec::UI_SIZES.is_some()` advertise resizable editors with a minimum
//! logical size of `480 x 320` (scaled on physical-pixel platforms) and propagate every
//! host-driven resize directly into `GedkParams` and any live editor window before its next
//! frame. Panels with `EffectSpec::UI_SIZES == None` pass through `nih-plug` untouched and
//! remain non-resizable.
//!
//! AU v2 bundles wrap the CLAP binary via `clap-wrapper`, so CLAP `clap.gui` resize support
//! automatically enables host resizing in AU hosts as well.

#![allow(clippy::missing_safety_doc)]

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::sync::{Arc, Mutex, OnceLock};

use nih_plug::wrapper::clap::{Wrapper as ClapWrapper, clap_host, clap_plugin};

use crate::params::HostResizeTarget;
use crate::plugin::{GedkPlugin, clear_captured_resize_target, take_captured_resize_target};
use crate::spec::EffectSpec;

// ---------------------------------------------------------------------------
// CLAP `clap.gui` resize intercept
// ---------------------------------------------------------------------------

/// Standard CLAP GUI extension identifier (`CLAP_EXT_GUI`).
pub const CLAP_EXT_GUI: &CStr = c"clap.gui";

/// C ABI layout of `clap_gui_resize_hints_t`.
#[repr(C)]
#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
pub struct ClapGuiResizeHints {
    pub can_resize_horizontally: bool,
    pub can_resize_vertically: bool,
    pub preserve_aspect_ratio: bool,
    pub aspect_ratio_width: u32,
    pub aspect_ratio_height: u32,
}

/// C ABI layout of `clap_plugin_gui_t`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct ClapPluginGui {
    pub is_api_supported:
        Option<unsafe extern "C" fn(*const clap_plugin, *const c_char, bool) -> bool>,
    pub get_preferred_api:
        Option<unsafe extern "C" fn(*const clap_plugin, *mut *const c_char, *mut bool) -> bool>,
    pub create: Option<unsafe extern "C" fn(*const clap_plugin, *const c_char, bool) -> bool>,
    pub destroy: Option<unsafe extern "C" fn(*const clap_plugin)>,
    pub set_scale: Option<unsafe extern "C" fn(*const clap_plugin, f64) -> bool>,
    pub get_size: Option<unsafe extern "C" fn(*const clap_plugin, *mut u32, *mut u32) -> bool>,
    pub can_resize: Option<unsafe extern "C" fn(*const clap_plugin) -> bool>,
    pub get_resize_hints:
        Option<unsafe extern "C" fn(*const clap_plugin, *mut ClapGuiResizeHints) -> bool>,
    pub adjust_size: Option<unsafe extern "C" fn(*const clap_plugin, *mut u32, *mut u32) -> bool>,
    pub set_size: Option<unsafe extern "C" fn(*const clap_plugin, u32, u32) -> bool>,
    pub set_parent: Option<unsafe extern "C" fn(*const clap_plugin, *const c_void) -> bool>,
    pub set_transient: Option<unsafe extern "C" fn(*const clap_plugin, *const c_void) -> bool>,
    pub suggest_title: Option<unsafe extern "C" fn(*const clap_plugin, *const c_char)>,
    pub show: Option<unsafe extern "C" fn(*const clap_plugin) -> bool>,
    pub hide: Option<unsafe extern "C" fn(*const clap_plugin) -> bool>,
}

struct ClapInstanceState {
    target: Arc<dyn HostResizeTarget>,
    host: *const clap_host,
    inner_destroy: unsafe extern "C" fn(*const clap_plugin),
    inner_get_extension: unsafe extern "C" fn(*const clap_plugin, *const c_char) -> *const c_void,
    inner_on_main_thread: Option<unsafe extern "C" fn(*const clap_plugin)>,
    inner_gui: *const ClapPluginGui,
    scale: f64,
}

// SAFETY: `inner_gui` points to a `'static` `clap_plugin_gui` table owned by `nih-plug`;
// `host` outlives the plugin instance until `clap_destroy` per the CLAP specification, and
// `clap_host::request_callback` is explicitly thread-safe in CLAP.
unsafe impl Send for ClapInstanceState {}

fn clap_instances() -> &'static Mutex<HashMap<usize, ClapInstanceState>> {
    static MAP: OnceLock<Mutex<HashMap<usize, ClapInstanceState>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Returns `true` while `plugin` is tracked in the CLAP resize-intercept registry.
pub fn is_clap_instance_registered(plugin: *const clap_plugin) -> bool {
    clap_instances()
        .lock()
        .ok()
        .is_some_and(|map| map.contains_key(&(plugin as usize)))
}

fn clap_scale(plugin: *const clap_plugin) -> f64 {
    clap_instances()
        .lock()
        .ok()
        .and_then(|map| map.get(&(plugin as usize)).map(|s| s.scale))
        .unwrap_or(1.0)
}

fn clap_inner_gui(plugin: *const clap_plugin) -> Option<*const ClapPluginGui> {
    clap_instances()
        .lock()
        .ok()
        .and_then(|map| map.get(&(plugin as usize)).map(|s| s.inner_gui))
        .filter(|p| !p.is_null())
}

fn clap_target(plugin: *const clap_plugin) -> Option<Arc<dyn HostResizeTarget>> {
    clap_instances()
        .lock()
        .ok()
        .and_then(|map| map.get(&(plugin as usize)).map(|s| s.target.clone()))
}

fn physical_to_logical(width: u32, height: u32, scale: f64) -> (u32, u32) {
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    (
        (f64::from(width) / s).round().max(1.0) as u32,
        (f64::from(height) / s).round().max(1.0) as u32,
    )
}

fn logical_to_physical(width: u32, height: u32, scale: f64) -> (u32, u32) {
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    (
        (f64::from(width) * s).round().max(1.0) as u32,
        (f64::from(height) * s).round().max(1.0) as u32,
    )
}

unsafe extern "C" fn clap_gui_is_api_supported(
    plugin: *const clap_plugin,
    api: *const c_char,
    is_floating: bool,
) -> bool {
    let Some(gui) = clap_inner_gui(plugin) else {
        return false;
    };
    match unsafe { (*gui).is_api_supported } {
        Some(f) => unsafe { f(plugin, api, is_floating) },
        None => false,
    }
}

unsafe extern "C" fn clap_gui_get_preferred_api(
    plugin: *const clap_plugin,
    api: *mut *const c_char,
    is_floating: *mut bool,
) -> bool {
    let Some(gui) = clap_inner_gui(plugin) else {
        return false;
    };
    match unsafe { (*gui).get_preferred_api } {
        Some(f) => unsafe { f(plugin, api, is_floating) },
        None => false,
    }
}

unsafe extern "C" fn clap_gui_create(
    plugin: *const clap_plugin,
    api: *const c_char,
    is_floating: bool,
) -> bool {
    let Some(gui) = clap_inner_gui(plugin) else {
        return false;
    };
    match unsafe { (*gui).create } {
        Some(f) => unsafe { f(plugin, api, is_floating) },
        None => false,
    }
}

unsafe extern "C" fn clap_gui_destroy(plugin: *const clap_plugin) {
    if let Some(gui) = clap_inner_gui(plugin)
        && let Some(f) = unsafe { (*gui).destroy }
    {
        unsafe { f(plugin) };
    }
}

unsafe extern "C" fn clap_gui_set_scale(plugin: *const clap_plugin, scale: f64) -> bool {
    let Some(gui) = clap_inner_gui(plugin) else {
        return false;
    };
    let ok = match unsafe { (*gui).set_scale } {
        Some(f) => unsafe { f(plugin, scale) },
        None => false,
    };
    if ok
        && !cfg!(target_os = "macos")
        && scale.is_finite()
        && scale > 0.0
        && let Ok(mut map) = clap_instances().lock()
        && let Some(st) = map.get_mut(&(plugin as usize))
    {
        st.scale = scale;
    }
    ok
}

unsafe extern "C" fn clap_gui_get_size(
    plugin: *const clap_plugin,
    width: *mut u32,
    height: *mut u32,
) -> bool {
    if width.is_null() || height.is_null() {
        return false;
    }
    let Some(target) = clap_target(plugin) else {
        return false;
    };
    let (lw, lh) = target.current_size();
    let (pw, ph) = logical_to_physical(lw, lh, clap_scale(plugin));
    unsafe {
        *width = pw;
        *height = ph;
    }
    true
}

unsafe extern "C" fn clap_gui_can_resize(plugin: *const clap_plugin) -> bool {
    clap_target(plugin).is_some_and(|t| t.can_resize())
}

unsafe extern "C" fn clap_gui_get_resize_hints(
    plugin: *const clap_plugin,
    hints: *mut ClapGuiResizeHints,
) -> bool {
    if hints.is_null() || !clap_target(plugin).is_some_and(|t| t.can_resize()) {
        return false;
    }
    unsafe {
        *hints = ClapGuiResizeHints {
            can_resize_horizontally: true,
            can_resize_vertically: true,
            preserve_aspect_ratio: false,
            aspect_ratio_width: 0,
            aspect_ratio_height: 0,
        };
    }
    true
}

unsafe extern "C" fn clap_gui_adjust_size(
    plugin: *const clap_plugin,
    width: *mut u32,
    height: *mut u32,
) -> bool {
    if width.is_null() || height.is_null() {
        return false;
    }
    let Some(target) = clap_target(plugin) else {
        return false;
    };
    if !target.can_resize() {
        return false;
    }
    let scale = clap_scale(plugin);
    let (lw, lh) = unsafe { physical_to_logical(*width, *height, scale) };
    let (cw, ch) = target.clamp_size(lw, lh);
    let (pw, ph) = logical_to_physical(cw, ch, scale);
    unsafe {
        *width = pw;
        *height = ph;
    }
    true
}

unsafe extern "C" fn clap_gui_set_size(
    plugin: *const clap_plugin,
    width: u32,
    height: u32,
) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    let Some(target) = clap_target(plugin) else {
        return false;
    };
    if !target.can_resize() {
        return match clap_inner_gui(plugin).and_then(|g| unsafe { (*g).set_size }) {
            Some(f) => unsafe { f(plugin, width, height) },
            None => false,
        };
    }
    let scale = clap_scale(plugin);
    let (lw, lh) = physical_to_logical(width, height, scale);
    let _ = target.apply_host_size(lw, lh);
    true
}

unsafe extern "C" fn clap_gui_set_parent(
    plugin: *const clap_plugin,
    window: *const c_void,
) -> bool {
    let Some(gui) = clap_inner_gui(plugin) else {
        return false;
    };
    match unsafe { (*gui).set_parent } {
        Some(f) => unsafe { f(plugin, window) },
        None => false,
    }
}

unsafe extern "C" fn clap_gui_set_transient(
    plugin: *const clap_plugin,
    window: *const c_void,
) -> bool {
    let Some(gui) = clap_inner_gui(plugin) else {
        return false;
    };
    match unsafe { (*gui).set_transient } {
        Some(f) => unsafe { f(plugin, window) },
        None => false,
    }
}

unsafe extern "C" fn clap_gui_suggest_title(plugin: *const clap_plugin, title: *const c_char) {
    if let Some(gui) = clap_inner_gui(plugin)
        && let Some(f) = unsafe { (*gui).suggest_title }
    {
        unsafe { f(plugin, title) };
    }
}

unsafe extern "C" fn clap_gui_show(plugin: *const clap_plugin) -> bool {
    let Some(gui) = clap_inner_gui(plugin) else {
        return false;
    };
    match unsafe { (*gui).show } {
        Some(f) => unsafe { f(plugin) },
        None => false,
    }
}

unsafe extern "C" fn clap_gui_hide(plugin: *const clap_plugin) -> bool {
    let Some(gui) = clap_inner_gui(plugin) else {
        return false;
    };
    match unsafe { (*gui).hide } {
        Some(f) => unsafe { f(plugin) },
        None => false,
    }
}

static GEDK_FX_CLAP_GUI_EXT: ClapPluginGui = ClapPluginGui {
    is_api_supported: Some(clap_gui_is_api_supported),
    get_preferred_api: Some(clap_gui_get_preferred_api),
    create: Some(clap_gui_create),
    destroy: Some(clap_gui_destroy),
    set_scale: Some(clap_gui_set_scale),
    get_size: Some(clap_gui_get_size),
    can_resize: Some(clap_gui_can_resize),
    get_resize_hints: Some(clap_gui_get_resize_hints),
    adjust_size: Some(clap_gui_adjust_size),
    set_size: Some(clap_gui_set_size),
    set_parent: Some(clap_gui_set_parent),
    set_transient: Some(clap_gui_set_transient),
    suggest_title: Some(clap_gui_suggest_title),
    show: Some(clap_gui_show),
    hide: Some(clap_gui_hide),
};

unsafe extern "C" fn clap_get_extension(
    plugin: *const clap_plugin,
    id: *const c_char,
) -> *const c_void {
    if plugin.is_null() || id.is_null() {
        return std::ptr::null();
    }
    let inner_get_ext = clap_instances()
        .lock()
        .ok()
        .and_then(|map| map.get(&(plugin as usize)).map(|s| s.inner_get_extension));
    let Some(inner_get_ext) = inner_get_ext else {
        return std::ptr::null();
    };
    let raw = unsafe { inner_get_ext(plugin, id) };
    if raw.is_null() {
        return std::ptr::null();
    }
    if unsafe { CStr::from_ptr(id) } == CLAP_EXT_GUI {
        if let Ok(mut map) = clap_instances().lock()
            && let Some(st) = map.get_mut(&(plugin as usize))
        {
            st.inner_gui = raw as *const ClapPluginGui;
        }
        return &GEDK_FX_CLAP_GUI_EXT as *const ClapPluginGui as *const c_void;
    }
    raw
}

unsafe extern "C" fn clap_on_main_thread(plugin: *const clap_plugin) {
    if plugin.is_null() {
        return;
    }
    let entry = clap_instances().lock().ok().and_then(|map| {
        map.get(&(plugin as usize))
            .map(|st| (st.target.clone(), st.inner_on_main_thread))
    });
    if let Some((target, inner_on_main_thread)) = entry {
        target.drain_pending_gui_resize();
        if let Some(f) = inner_on_main_thread {
            unsafe { f(plugin) };
        }
    }
}

unsafe extern "C" fn clap_destroy(plugin: *const clap_plugin) {
    if plugin.is_null() {
        return;
    }
    let removed = clap_instances()
        .lock()
        .ok()
        .and_then(|mut map| map.remove(&(plugin as usize)));
    if let Some(state) = removed {
        state.target.set_gui_callback_trigger(None);
        let inner_destroy = state.inner_destroy;
        // Drop `state.target` before destroying the inner wrapper so refcounts are clean.
        drop(state);
        unsafe { inner_destroy(plugin) };
        drop(unsafe { Box::from_raw(plugin as *mut clap_plugin) });
    }
}

/// Instantiates a CLAP plug-in for `S`, intercepting `clap.gui` and `on_main_thread` when
/// `S::UI_SIZES.is_some()` so hosts can resize the editor directly and off-GUI-thread
/// resizes/restores marshal onto the host's main thread via `host->request_callback`.
pub unsafe fn clap_create_plugin<S: EffectSpec>(host: *const clap_host) -> *const clap_plugin {
    clear_captured_resize_target();
    let wrapper = unsafe { ClapWrapper::<GedkPlugin<S>>::new(host) };
    let target = take_captured_resize_target();
    let inner_ptr = unsafe { (*Arc::into_raw(wrapper)).clap_plugin.as_ptr() };

    let Some(target) = target else {
        return inner_ptr;
    };
    if !target.can_resize() {
        return inner_ptr;
    }

    let inner = unsafe { *inner_ptr };
    let (Some(inner_destroy), Some(inner_get_extension)) = (inner.destroy, inner.get_extension)
    else {
        return inner_ptr;
    };
    let inner_on_main_thread = inner.on_main_thread;

    let outer = Box::into_raw(Box::new(clap_plugin {
        destroy: Some(clap_destroy),
        get_extension: Some(clap_get_extension),
        on_main_thread: Some(clap_on_main_thread),
        ..inner
    })) as *const clap_plugin;

    let outer_key = outer as usize;
    target.set_gui_callback_trigger(Some(Arc::new(move || {
        let cb = clap_instances().lock().ok().and_then(|map| {
            map.get(&outer_key).and_then(|st| {
                if st.host.is_null() {
                    None
                } else {
                    unsafe { (*st.host).request_callback }.map(|f| (st.host, f))
                }
            })
        });
        if let Some((h, request_callback)) = cb {
            unsafe { request_callback(h) };
        }
    })));

    if let Ok(mut map) = clap_instances().lock() {
        map.insert(
            outer_key,
            ClapInstanceState {
                target,
                host,
                inner_destroy,
                inner_get_extension,
                inner_on_main_thread,
                inner_gui: std::ptr::null(),
                scale: 1.0,
            },
        );
    }
    outer
}

/// Exports CLAP entry points for an [`EffectSpec`] with host-driven resize support when
/// `UI_SIZES.is_some()`.
#[macro_export]
macro_rules! export_clap {
    ($spec:ty) => {
        #[doc(hidden)]
        mod __gedk_fx_clap {
            use super::*;
            use ::std::ffi::{CStr, c_char, c_void};
            use ::std::sync::OnceLock;
            use $crate::nih_plug::wrapper::clap::{
                CLAP_PLUGIN_FACTORY_ID, PluginDescriptor, clap_host, clap_plugin,
                clap_plugin_descriptor, clap_plugin_factory,
            };
            use $crate::nih_plug::wrapper::setup_logger;

            const CLAP_PLUGIN_FACTORY: clap_plugin_factory = clap_plugin_factory {
                get_plugin_count: Some(get_plugin_count),
                get_plugin_descriptor: Some(get_plugin_descriptor),
                create_plugin: Some(create_plugin),
            };

            static DESCRIPTOR: OnceLock<PluginDescriptor> = OnceLock::new();

            fn descriptor() -> &'static PluginDescriptor {
                DESCRIPTOR
                    .get_or_init(|| PluginDescriptor::for_plugin::<$crate::GedkPlugin<$spec>>())
            }

            unsafe extern "C" fn get_plugin_count(_factory: *const clap_plugin_factory) -> u32 {
                1
            }

            unsafe extern "C" fn get_plugin_descriptor(
                _factory: *const clap_plugin_factory,
                index: u32,
            ) -> *const clap_plugin_descriptor {
                if index == 0 {
                    descriptor().clap_plugin_descriptor()
                } else {
                    ::std::ptr::null()
                }
            }

            unsafe extern "C" fn create_plugin(
                _factory: *const clap_plugin_factory,
                host: *const clap_host,
                plugin_id: *const c_char,
            ) -> *const clap_plugin {
                if plugin_id.is_null() {
                    return ::std::ptr::null();
                }
                if unsafe { CStr::from_ptr(plugin_id) } == descriptor().clap_id() {
                    return unsafe { $crate::format_resize::clap_create_plugin::<$spec>(host) };
                }
                ::std::ptr::null()
            }

            pub extern "C" fn init(_plugin_path: *const c_char) -> bool {
                setup_logger();
                true
            }

            pub extern "C" fn deinit() {}

            pub extern "C" fn get_factory(factory_id: *const c_char) -> *const c_void {
                if !factory_id.is_null()
                    && unsafe { CStr::from_ptr(factory_id) } == CLAP_PLUGIN_FACTORY_ID
                {
                    &CLAP_PLUGIN_FACTORY as *const _ as *const c_void
                } else {
                    ::std::ptr::null()
                }
            }
        }

        #[unsafe(no_mangle)]
        #[used]
        pub static clap_entry: $crate::nih_plug::wrapper::clap::clap_plugin_entry =
            $crate::nih_plug::wrapper::clap::clap_plugin_entry {
                clap_version: $crate::nih_plug::wrapper::clap::CLAP_VERSION,
                init: Some(self::__gedk_fx_clap::init),
                deinit: Some(self::__gedk_fx_clap::deinit),
                get_factory: Some(self::__gedk_fx_clap::get_factory),
            };
    };
}

#[cfg(all(test, windows))]
mod tests {
    use std::ffi::{CStr, c_char, c_void};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::ThreadId;

    use nih_plug::wrapper::clap::{CLAP_VERSION, clap_host};
    use gedk_fx_spec::PanelSizes;

    use super::{CLAP_EXT_GUI, ClapPluginGui, clap_create_plugin, clap_target};
    use crate::spec::{BusLayoutSpec, EffectSpec, ParamSpec};

    struct S8GridSpec;
    impl EffectSpec for S8GridSpec {
        type Dsp = crate::testing::FakeNativeDsp;
        const NAME: &'static str = "S8 Grid";
        const VENDOR: &'static str = "gedk";
        const VERSION: &'static str = "0.1.0";
        const DESCRIPTION: &'static str = "S8 off-thread GUI drain test";
        const CLAP_ID: &'static str = "test.s8.grid";
        const LV2_URI: &'static str = "urn:test:s8-grid";
        const VST3_CLASS_ID: [u8; 16] = *b"S8GridTestVst301";
        const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec::mono()];
        const PARAMS: &'static [ParamSpec] = crate::testing::SPEC_PARAMS;
        const UI_SIZE: Option<(u32, u32)> = Some((640, 420));
        const UI_SIZES: Option<PanelSizes> = Some(PanelSizes {
            sm: (240, 168),
            md: (640, 420),
            lg: (920, 560),
        });
    }

    mod win32_test_host {
        use std::ffi::c_void;

        #[repr(C)]
        #[derive(Default)]
        pub struct Rect {
            pub left: i32,
            pub top: i32,
            pub right: i32,
            pub bottom: i32,
        }

        #[repr(C)]
        struct WndClassW {
            style: u32,
            lpfn_wnd_proc:
                Option<unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize>,
            cb_cls_extra: i32,
            cb_wnd_extra: i32,
            h_instance: *mut c_void,
            h_icon: *mut c_void,
            h_cursor: *mut c_void,
            hbr_background: *mut c_void,
            lpsz_menu_name: *const u16,
            lpsz_class_name: *const u16,
        }

        #[link(name = "user32")]
        unsafe extern "system" {
            fn RegisterClassW(wc: *const WndClassW) -> u16;
            fn CreateWindowExW(
                ex_style: u32,
                class_name: *const u16,
                window_name: *const u16,
                style: u32,
                x: i32,
                y: i32,
                w: i32,
                h: i32,
                parent: *mut c_void,
                menu: *mut c_void,
                instance: *mut c_void,
                param: *mut c_void,
            ) -> *mut c_void;
            fn DefWindowProcW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
            fn DestroyWindow(hwnd: *mut c_void) -> i32;
            fn GetWindow(hwnd: *mut c_void, cmd: u32) -> *mut c_void;
            fn GetClientRect(hwnd: *mut c_void, rect: *mut Rect) -> i32;
        }

        const GW_CHILD: u32 = 5;
        const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;

        pub fn create_host_hwnd(w: i32, h: i32) -> *mut c_void {
            let class_name: Vec<u16> = "GedkS8FormatHost\0".encode_utf16().collect();
            let wc = WndClassW {
                style: 0,
                lpfn_wnd_proc: Some(DefWindowProcW),
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance: std::ptr::null_mut(),
                h_icon: std::ptr::null_mut(),
                h_cursor: std::ptr::null_mut(),
                hbr_background: std::ptr::null_mut(),
                lpsz_menu_name: std::ptr::null(),
                lpsz_class_name: class_name.as_ptr(),
            };
            unsafe {
                RegisterClassW(&wc);
                CreateWindowExW(
                    0,
                    class_name.as_ptr(),
                    class_name.as_ptr(),
                    WS_OVERLAPPEDWINDOW,
                    0,
                    0,
                    w,
                    h,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            }
        }

        pub fn child_client_size(parent: *mut c_void) -> (i32, i32) {
            unsafe {
                let child = GetWindow(parent, GW_CHILD);
                assert!(!child.is_null(), "expected attached child HWND");
                let mut rc = Rect::default();
                assert_ne!(GetClientRect(child, &mut rc), 0);
                (rc.right - rc.left, rc.bottom - rc.top)
            }
        }

        pub fn destroy(hwnd: *mut c_void) {
            if !hwnd.is_null() {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
    }

    #[test]
    fn clap_on_main_thread_drains_queued_off_thread_drag_and_restore_on_gui_thread() {
        #[repr(C)]
        struct ClapHostGui {
            resize_hints_changed: Option<unsafe extern "C" fn(*const clap_host)>,
            request_resize: Option<unsafe extern "C" fn(*const clap_host, u32, u32) -> bool>,
            request_show: Option<unsafe extern "C" fn(*const clap_host) -> bool>,
            request_hide: Option<unsafe extern "C" fn(*const clap_host) -> bool>,
            closed: Option<unsafe extern "C" fn(*const clap_host, bool)>,
        }

        #[repr(C)]
        struct ClapWindow {
            api: *const c_char,
            win32: *mut c_void,
        }

        struct HostState {
            callback_requests: AtomicU32,
            resize_calls: Mutex<Vec<(ThreadId, u32, u32)>>,
            host_gui: ClapHostGui,
        }

        unsafe extern "C" fn host_resize_hints_changed(_host: *const clap_host) {}
        unsafe extern "C" fn host_request_resize(
            host: *const clap_host,
            width: u32,
            height: u32,
        ) -> bool {
            let st = unsafe { &*((*host).host_data as *const HostState) };
            st.resize_calls
                .lock()
                .unwrap()
                .push((std::thread::current().id(), width, height));
            true
        }
        unsafe extern "C" fn host_request_show(_host: *const clap_host) -> bool {
            true
        }
        unsafe extern "C" fn host_request_hide(_host: *const clap_host) -> bool {
            true
        }
        unsafe extern "C" fn host_closed(_host: *const clap_host, _was_destroyed: bool) {}
        unsafe extern "C" fn host_get_ext(
            host: *const clap_host,
            id: *const c_char,
        ) -> *const c_void {
            if !id.is_null() && unsafe { CStr::from_ptr(id) } == CLAP_EXT_GUI {
                let st = unsafe { &*((*host).host_data as *const HostState) };
                &st.host_gui as *const ClapHostGui as *const c_void
            } else {
                std::ptr::null()
            }
        }
        unsafe extern "C" fn host_noop(_host: *const clap_host) {}
        unsafe extern "C" fn host_request_callback(host: *const clap_host) {
            let st = unsafe { &*((*host).host_data as *const HostState) };
            st.callback_requests.fetch_add(1, Ordering::AcqRel);
        }

        let gui_tid = std::thread::current().id();
        let host_state = Box::new(HostState {
            callback_requests: AtomicU32::new(0),
            resize_calls: Mutex::new(Vec::new()),
            host_gui: ClapHostGui {
                resize_hints_changed: Some(host_resize_hints_changed),
                request_resize: Some(host_request_resize),
                request_show: Some(host_request_show),
                request_hide: Some(host_request_hide),
                closed: Some(host_closed),
            },
        });
        let host = clap_host {
            clap_version: CLAP_VERSION,
            host_data: (&*host_state as *const HostState) as *mut c_void,
            name: c"gedk-fx-s8-host".as_ptr(),
            vendor: c"gedk".as_ptr(),
            url: c"https://gedk.dev".as_ptr(),
            version: c"0.1.0".as_ptr(),
            get_extension: Some(host_get_ext),
            request_restart: Some(host_noop),
            request_process: Some(host_noop),
            request_callback: Some(host_request_callback),
        };

        let host_hwnd = win32_test_host::create_host_hwnd(960, 620);
        assert!(!host_hwnd.is_null());

        let plugin = unsafe { clap_create_plugin::<S8GridSpec>(&host) };
        assert!(!plugin.is_null());
        assert!(unsafe { ((*plugin).init.unwrap())(plugin) });
        let gui = unsafe {
            &*(((*plugin).get_extension.unwrap())(plugin, CLAP_EXT_GUI.as_ptr())
                as *const ClapPluginGui)
        };
        assert!(unsafe { (gui.create.unwrap())(plugin, c"win32".as_ptr(), false) });
        let win = ClapWindow {
            api: c"win32".as_ptr(),
            win32: host_hwnd,
        };
        assert!(unsafe {
            (gui.set_parent.unwrap())(plugin, &win as *const ClapWindow as *const c_void)
        });
        assert_eq!(win32_test_host::child_client_size(host_hwnd), (640, 420));

        let target = clap_target(plugin).expect("CLAP resize target");

        // 1. Worker thread queues a drag resize (880x520): wakes `host->request_callback`
        //    without calling `clap_host_gui::request_resize` on the worker thread.
        let target_w = target.clone();
        std::thread::spawn(move || {
            target_w.test_queue_off_thread_resize(880, 520);
        })
        .join()
        .unwrap();
        assert_eq!(host_state.callback_requests.load(Ordering::Acquire), 1);
        assert!(host_state.resize_calls.lock().unwrap().is_empty());

        // Even if `on_main_thread` were called off-thread, the `gui_thread_id` guard keeps the
        // request queued and never invokes `clap_host_gui::request_resize` off-thread.
        let plugin_addr = plugin as usize;
        std::thread::spawn(move || unsafe {
            let p = plugin_addr as *const nih_plug::wrapper::clap::clap_plugin;
            ((*p).on_main_thread.unwrap())(p);
        })
        .join()
        .unwrap();
        assert!(host_state.resize_calls.lock().unwrap().is_empty());

        // Host calls `on_main_thread` on the GUI thread -> drains drag resize on `gui_tid`!
        unsafe { ((*plugin).on_main_thread.unwrap())(plugin) };
        assert_eq!(
            host_state.resize_calls.lock().unwrap().as_slice(),
            &[(gui_tid, 880, 520)]
        );
        assert_eq!(win32_test_host::child_client_size(host_hwnd), (880, 520));

        // 2. Worker thread queues a live state restore (920x560) -> wakes `host->request_callback`
        //    without touching host GUI APIs on the worker thread; GUI `on_main_thread` drains it.
        target.test_deserialize_editor_size(920, 560);
        let target_w = target.clone();
        std::thread::spawn(move || {
            target_w.test_queue_off_thread_restore();
        })
        .join()
        .unwrap();
        assert_eq!(host_state.callback_requests.load(Ordering::Acquire), 2);
        assert_eq!(host_state.resize_calls.lock().unwrap().len(), 1);

        unsafe { ((*plugin).on_main_thread.unwrap())(plugin) };
        assert_eq!(
            host_state.resize_calls.lock().unwrap().as_slice(),
            &[(gui_tid, 880, 520), (gui_tid, 920, 560)]
        );
        assert_eq!(win32_test_host::child_client_size(host_hwnd), (920, 560));

        drop(target);
        unsafe {
            (gui.destroy.unwrap())(plugin);
            ((*plugin).destroy.unwrap())(plugin);
        }
        win32_test_host::destroy(host_hwnd);
    }

    #[test]
    fn closing_editor_clears_stale_pending_gui_resize_before_reopen() {
        #[repr(C)]
        struct ClapHostGui {
            resize_hints_changed: Option<unsafe extern "C" fn(*const clap_host)>,
            request_resize: Option<unsafe extern "C" fn(*const clap_host, u32, u32) -> bool>,
            request_show: Option<unsafe extern "C" fn(*const clap_host) -> bool>,
            request_hide: Option<unsafe extern "C" fn(*const clap_host) -> bool>,
            closed: Option<unsafe extern "C" fn(*const clap_host, bool)>,
        }

        #[repr(C)]
        struct ClapWindow {
            api: *const c_char,
            win32: *mut c_void,
        }

        struct HostState {
            resize_calls: AtomicU32,
            host_gui: ClapHostGui,
        }

        unsafe extern "C" fn host_noop_gui(_host: *const clap_host) {}
        unsafe extern "C" fn host_request_resize(
            host: *const clap_host,
            _width: u32,
            _height: u32,
        ) -> bool {
            let st = unsafe { &*((*host).host_data as *const HostState) };
            st.resize_calls.fetch_add(1, Ordering::AcqRel);
            true
        }
        unsafe extern "C" fn host_bool(_host: *const clap_host) -> bool {
            true
        }
        unsafe extern "C" fn host_closed(_host: *const clap_host, _was_destroyed: bool) {}
        unsafe extern "C" fn host_get_ext(
            host: *const clap_host,
            id: *const c_char,
        ) -> *const c_void {
            if !id.is_null() && unsafe { CStr::from_ptr(id) } == CLAP_EXT_GUI {
                let st = unsafe { &*((*host).host_data as *const HostState) };
                &st.host_gui as *const ClapHostGui as *const c_void
            } else {
                std::ptr::null()
            }
        }
        unsafe extern "C" fn host_noop(_host: *const clap_host) {}

        let host_state = Box::new(HostState {
            resize_calls: AtomicU32::new(0),
            host_gui: ClapHostGui {
                resize_hints_changed: Some(host_noop_gui),
                request_resize: Some(host_request_resize),
                request_show: Some(host_bool),
                request_hide: Some(host_bool),
                closed: Some(host_closed),
            },
        });
        let host = clap_host {
            clap_version: CLAP_VERSION,
            host_data: (&*host_state as *const HostState) as *mut c_void,
            name: c"gedk-fx-s12-host".as_ptr(),
            vendor: c"gedk".as_ptr(),
            url: c"https://gedk.dev".as_ptr(),
            version: c"0.1.0".as_ptr(),
            get_extension: Some(host_get_ext),
            request_restart: Some(host_noop),
            request_process: Some(host_noop),
            request_callback: Some(host_noop),
        };

        let host_hwnd = win32_test_host::create_host_hwnd(960, 620);
        let plugin = unsafe { clap_create_plugin::<S8GridSpec>(&host) };
        assert!(!plugin.is_null());
        assert!(unsafe { ((*plugin).init.unwrap())(plugin) });
        let gui = unsafe {
            &*(((*plugin).get_extension.unwrap())(plugin, CLAP_EXT_GUI.as_ptr())
                as *const ClapPluginGui)
        };
        let win = ClapWindow {
            api: c"win32".as_ptr(),
            win32: host_hwnd,
        };

        // 1. Open editor #1 at 640x420 and queue a drag resize (900x540) without draining it.
        assert!(unsafe { (gui.create.unwrap())(plugin, c"win32".as_ptr(), false) });
        assert!(unsafe {
            (gui.set_parent.unwrap())(plugin, &win as *const ClapWindow as *const c_void)
        });
        let target = clap_target(plugin).expect("CLAP resize target");
        let target_w = target.clone();
        std::thread::spawn(move || {
            target_w.test_queue_off_thread_resize(900, 540);
        })
        .join()
        .unwrap();

        // 2. Close editor #1 (`LiveEditorGuard::drop` clears pending queued drag/restore work).
        unsafe { (gui.destroy.unwrap())(plugin) };

        // 3. Reopen editor #2 and drain `on_main_thread`: stale 900x540 must NOT be applied.
        assert!(unsafe { (gui.create.unwrap())(plugin, c"win32".as_ptr(), false) });
        assert!(unsafe {
            (gui.set_parent.unwrap())(plugin, &win as *const ClapWindow as *const c_void)
        });
        unsafe { ((*plugin).on_main_thread.unwrap())(plugin) };

        assert_eq!(host_state.resize_calls.load(Ordering::Acquire), 0);
        assert_eq!(win32_test_host::child_client_size(host_hwnd), (640, 420));
        let (mut w, mut h) = (0u32, 0u32);
        assert!(unsafe { (gui.get_size.unwrap())(plugin, &mut w, &mut h) });
        assert_eq!((w, h), (640, 420));

        drop(target);
        unsafe {
            (gui.destroy.unwrap())(plugin);
            ((*plugin).destroy.unwrap())(plugin);
        }
        win32_test_host::destroy(host_hwnd);
    }
}
