//! A dependency-free gedk module for the Workbench worker tests.
//!
//! It mirrors the ABI 2 `repr(C)` structs from `gedk::host` with size asserts, so it
//! builds with plain `rustc` in a fraction of a second:
//!
//! ```text
//! rustc --edition 2024 --crate-type cdylib --cfg 'mode="ok"' --cfg 'color="red"' okfake.rs
//! ```
//!
//! It fills the frame with one colour, paints the top row white, counts left-button presses
//! into state (schema 1: `[clicks, focused]`) and pushes one `clicks` edit per press. Every
//! cook writes `okfake: cook N` to stderr so a test can count calls.
//!
//! Modes (`--cfg mode="…"`): `ok`, `panic`, `segv`, `abort`, `hang`, `slowcreate`,
//! `nullcreate`, `badabi`, `noexport`, `nopanel`, `spam`, `stdout`, `nan_state`, `bigstate`,
//! `edits`, `schema2`, `stateless`, `reject_restore`.
//! Colours (`--cfg color="…"`): `red`, `blue` (opaque) and `halfred` (red at alpha 128,
//! premultiplied). Red is the default.

#![allow(clippy::missing_safety_doc)]

use std::ffi::{c_char, c_void};
use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};

// ---- ABI 2 mirror. ----

#[repr(C)]
#[derive(Clone, Copy)]
pub struct InputEvent {
    pub kind: u32,
    pub x: f32,
    pub y: f32,
    pub code: u32,
    pub pressed: u32,
    pub modifiers: u32,
    pub key: [u8; 32],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CookStats {
    pub size: u32,
    pub ready: u32,
    pub preparation_ms: f64,
    pub render_readback_ms: f64,
    pub edit_serial: u64,
    pub redrawn: u32,
    pub wants_cook: u32,
}

#[repr(C)]
pub struct CookRequest {
    pub size: u32,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub seconds: f64,
    pub names: *const *const c_char,
    pub values: *const f32,
    pub channels: usize,
    pub driven: *const c_char,
    pub events: *const InputEvent,
    pub event_count: usize,
    pub edit_ack: u64,
}

#[repr(C)]
pub struct PanelApi {
    pub size: u32,
    pub reserved: u32,
    pub state_schema: u64,
    pub create: Option<extern "C" fn() -> *mut c_void>,
    pub free: Option<unsafe extern "C" fn(*mut c_void)>,
    pub cook: Option<unsafe extern "C" fn(*mut c_void, *const CookRequest, *mut CookStats) -> u32>,
    pub copy: Option<unsafe extern "C" fn(*mut c_void, *mut u8, usize) -> u32>,
    pub edit: Option<
        unsafe extern "C" fn(*const c_void, usize, *mut u64, *mut f64, *mut c_char, usize) -> u32,
    >,
    pub error: Option<unsafe extern "C" fn(*const c_void, *mut c_char, usize) -> u32>,
    pub save: Option<unsafe extern "C" fn(*const c_void, *mut f64, usize) -> usize>,
    pub restore: Option<unsafe extern "C" fn(*mut c_void, *const f64, usize) -> u32>,
}

#[repr(C)]
pub struct Module {
    pub abi: u32,
    pub size: u32,
    pub name: *const c_char,
    pub version: *const c_char,
    pub panel: *const PanelApi,
    pub engine: *const c_void,
}

// SAFETY: the descriptor is immutable static data that points only at other statics.
unsafe impl Sync for Module {}

const _: () = assert!(size_of::<InputEvent>() == 56);
const _: () = assert!(size_of::<CookStats>() == 40);
const _: () = assert!(size_of::<CookRequest>() == 80);
const _: () = assert!(size_of::<PanelApi>() == 80);
const _: () = assert!(size_of::<Module>() == 40);

const MAX_STATE: usize = 256;

// ---- Configuration. ----

const ABI: u32 = if cfg!(mode = "badabi") { 1 } else { 2 };
const SCHEMA: u64 = if cfg!(mode = "schema2") {
    2
} else if cfg!(mode = "stateless") {
    0
} else {
    1
};

/// The fill colour as premultiplied BGRA.
const FILL: [u8; 4] = if cfg!(color = "blue") {
    [255, 0, 0, 255]
} else if cfg!(color = "halfred") {
    [0, 0, 128, 128]
} else {
    [0, 0, 255, 255]
};
/// The top row's colour, so a test can see which way up the frame is.
const TOP: [u8; 4] = [255, 255, 255, 255];
/// A NaN with a payload, so a test can check the exact bits survive.
const ODD_NAN: u64 = 0x7ff8_0000_dead_beef;

unsafe extern "C" {
    fn raise(sig: i32) -> i32;
}

// ---- The instance. ----

struct Panel {
    clicks: f64,
    focused: f64,
    size: (u32, u32),
    dirty: bool,
    pixels: Vec<u8>,
    serial: u64,
    edits: Vec<(u64, f64)>,
    cooks: u64,
    error: String,
    failed: bool,
}

extern "C" fn create() -> *mut c_void {
    if cfg!(mode = "nullcreate") {
        eprintln!("okfake: create refuses on purpose");
        return std::ptr::null_mut();
    }
    if cfg!(mode = "slowcreate") {
        std::thread::sleep(std::time::Duration::from_millis(1500));
    }
    Box::into_raw(Box::new(Panel {
        clicks: 0.0,
        focused: 0.0,
        size: (0, 0),
        dirty: true,
        pixels: Vec::new(),
        serial: 0,
        edits: Vec::new(),
        cooks: 0,
        error: String::new(),
        failed: false,
    }))
    .cast()
}

unsafe extern "C" fn free(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` came from `create` and the host frees it once.
        drop(unsafe { Box::from_raw(p.cast::<Panel>()) });
    }
}

unsafe extern "C" fn cook(p: *mut c_void, r: *const CookRequest, out: *mut CookStats) -> u32 {
    if p.is_null() || r.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: a live instance and a request borrowed for this call, by the ABI contract.
    let (panel, r) = unsafe { (&mut *p.cast::<Panel>(), &*r) };
    panel.cooks += 1;
    eprintln!("okfake: cook {}", panel.cooks);
    if cfg!(mode = "stdout") {
        println!("okfake stdout {}", panel.cooks);
    }
    if cfg!(mode = "spam") {
        for i in 0..1000 {
            eprintln!("okfake: spam line {i} of cook {}", panel.cooks);
        }
    }
    if cfg!(mode = "segv") {
        // SAFETY: raising a signal has no memory effects; the process dies here.
        unsafe { raise(11) };
    }
    if cfg!(mode = "abort") {
        std::process::abort();
    }
    if cfg!(mode = "hang") {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
    if panel.failed {
        panel.error = "invalid request or failed panel".into();
        return 0;
    }
    if r.size as usize != size_of::<CookRequest>() || r.width == 0 || r.height == 0 {
        panel.error = "invalid request or failed panel".into();
        return 0;
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        if cfg!(mode = "panic") {
            panic!("okfake panics on purpose");
        }
        // SAFETY: `event_count` events, borrowed for this call.
        let events: &[InputEvent] = if r.event_count == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(r.events, r.event_count) }
        };
        panel.edits.retain(|(serial, _)| *serial > r.edit_ack);
        for e in events {
            match e.kind {
                1 if e.pressed != 0 && e.code == 1 => {
                    panel.clicks += 1.0;
                    panel.serial += 1;
                    panel.edits.push((panel.serial, panel.clicks));
                    panel.dirty = true;
                }
                3 => {
                    panel.focused = if e.pressed != 0 { 1.0 } else { 0.0 };
                    panel.dirty = true;
                }
                _ => {}
            }
        }
        if cfg!(mode = "edits") {
            panel.serial += 1;
            panel.edits.push((panel.serial, panel.serial as f64));
        }
        if panel.size != (r.width, r.height) {
            panel.size = (r.width, r.height);
            panel.dirty = true;
        }
        let redrawn = panel.dirty;
        if redrawn {
            draw(panel);
            panel.dirty = false;
        }
        redrawn
    }));
    match result {
        Ok(redrawn) => {
            // SAFETY: a writable output by the ABI contract.
            unsafe {
                *out = CookStats {
                    size: size_of::<CookStats>() as u32,
                    ready: 1,
                    preparation_ms: 0.25,
                    render_readback_ms: 0.5,
                    edit_serial: panel.serial,
                    redrawn: redrawn as u32,
                    wants_cook: 0,
                };
            }
            1
        }
        Err(_) => {
            panel.error = "panel panicked".into();
            panel.failed = true;
            0
        }
    }
}

/// Paints the fill colour with a white top row, bottom-up as gedk renders.
fn draw(panel: &mut Panel) {
    let (w, h) = panel.size;
    panel.pixels.clear();
    for y in 0..h {
        // Rows are stored bottom-up, so the last row in memory is the top of the image.
        let px = if y == h - 1 { TOP } else { FILL };
        for _ in 0..w {
            panel.pixels.extend_from_slice(&px);
        }
    }
}

unsafe extern "C" fn copy(p: *mut c_void, out: *mut u8, len: usize) -> u32 {
    if p.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: a live instance.
    let panel = unsafe { &*p.cast::<Panel>() };
    if len == 0 || len != panel.pixels.len() {
        return 0;
    }
    // SAFETY: the host owns `len` writable bytes.
    unsafe { std::ptr::copy_nonoverlapping(panel.pixels.as_ptr(), out, len) };
    1
}

/// Writes `text` and a NUL into `out`, or returns 0 when it does not fit.
unsafe fn write_text(text: &str, out: *mut c_char, len: usize) -> u32 {
    if out.is_null() || text.len() >= len {
        return 0;
    }
    // SAFETY: `len` writable bytes, checked above.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), out.cast(), text.len());
        *out.add(text.len()) = 0;
    }
    1
}

unsafe extern "C" fn edit(
    p: *const c_void,
    index: usize,
    serial: *mut u64,
    value: *mut f64,
    name: *mut c_char,
    len: usize,
) -> u32 {
    if p.is_null() || serial.is_null() || value.is_null() {
        return 0;
    }
    // SAFETY: a live instance and output buffers by the ABI contract.
    unsafe {
        let panel = &*p.cast::<Panel>();
        let Some((s, v)) = panel.edits.get(index) else {
            return 0;
        };
        *serial = *s;
        *value = *v;
        write_text("clicks", name, len)
    }
}

unsafe extern "C" fn error(p: *const c_void, out: *mut c_char, len: usize) -> u32 {
    if p.is_null() {
        return 0;
    }
    // SAFETY: a live instance and an output buffer by the ABI contract.
    unsafe { write_text(&(*p.cast::<Panel>()).error, out, len) }
}

unsafe extern "C" fn save(p: *const c_void, out: *mut f64, cap: usize) -> usize {
    if p.is_null() || out.is_null() || cap > MAX_STATE {
        return 0;
    }
    if cfg!(mode = "bigstate") {
        return cap + 1;
    }
    // SAFETY: a live instance.
    let panel = unsafe { &*p.cast::<Panel>() };
    let state: Vec<f64> = if cfg!(mode = "stateless") {
        Vec::new()
    } else if cfg!(mode = "nan_state") {
        vec![
            panel.clicks,
            panel.focused,
            f64::from_bits(ODD_NAN),
            f64::NEG_INFINITY,
        ]
    } else {
        vec![panel.clicks, panel.focused]
    };
    if state.len() > cap {
        return cap + 1;
    }
    // SAFETY: `cap` writable numbers, and the state fits.
    unsafe { std::ptr::copy_nonoverlapping(state.as_ptr(), out, state.len()) };
    state.len()
}

unsafe extern "C" fn restore(p: *mut c_void, v: *const f64, n: usize) -> u32 {
    if p.is_null() || n > MAX_STATE || (n > 0 && v.is_null()) {
        return 0;
    }
    if cfg!(mode = "reject_restore") || n < 2 {
        return 0;
    }
    // SAFETY: a live instance and `n` readable numbers.
    unsafe {
        let panel = &mut *p.cast::<Panel>();
        let v = std::slice::from_raw_parts(v, n);
        panel.clicks = v[0];
        panel.focused = v[1];
        panel.dirty = true;
    }
    1
}

static PANEL: PanelApi = PanelApi {
    size: size_of::<PanelApi>() as u32,
    reserved: 0,
    state_schema: SCHEMA,
    create: Some(create),
    free: Some(free),
    cook: Some(cook),
    copy: Some(copy),
    edit: Some(edit),
    error: Some(error),
    save: Some(save),
    restore: Some(restore),
};

static MODULE: Module = Module {
    abi: ABI,
    size: size_of::<Module>() as u32,
    name: c"okfake".as_ptr(),
    version: c"0.1.0".as_ptr(),
    panel: if cfg!(mode = "nopanel") {
        std::ptr::null()
    } else {
        &PANEL
    },
    engine: std::ptr::null(),
};

#[cfg(not(mode = "noexport"))]
#[unsafe(no_mangle)]
pub extern "C" fn gedk_module() -> *const Module {
    if cfg!(mode = "stdout") {
        println!("okfake stdout at load");
    }
    &MODULE
}

#[cfg(mode = "noexport")]
#[unsafe(no_mangle)]
pub extern "C" fn not_a_module() -> *const Module {
    &MODULE
}
