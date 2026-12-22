//! A small JSFX host for tests. It loads JSFX source text into ysfx, compiles
//! it, and runs audio and slider changes through it.

use std::ffi::{CStr, CString, c_char};
use std::io::Write;
use std::sync::{Mutex, MutexGuard};

mod ffi {
    use std::ffi::{c_char, c_void};

    #[repr(C)]
    pub struct YsfxConfig {
        _private: [u8; 0],
    }
    #[repr(C)]
    pub struct Ysfx {
        _private: [u8; 0],
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct SliderRange {
        pub def: f64,
        pub min: f64,
        pub max: f64,
        pub inc: f64,
    }

    #[repr(C)]
    pub struct StateSlider {
        pub index: u32,
        pub value: f64,
    }

    #[repr(C)]
    pub struct State {
        pub sliders: *mut StateSlider,
        pub slider_count: u32,
        pub data: *mut u8,
        pub data_size: usize,
    }

    pub type LogReporter =
        unsafe extern "C" fn(userdata: isize, level: i32, message: *const c_char);

    unsafe extern "C" {
        pub fn ysfx_config_new() -> *mut YsfxConfig;
        pub fn ysfx_config_free(config: *mut YsfxConfig);
        pub fn ysfx_register_builtin_audio_formats(config: *mut YsfxConfig);
        pub fn ysfx_set_log_reporter(config: *mut YsfxConfig, reporter: LogReporter);
        pub fn ysfx_set_user_data(config: *mut YsfxConfig, userdata: isize);
        pub fn ysfx_new(config: *mut YsfxConfig) -> *mut Ysfx;
        pub fn ysfx_free(fx: *mut Ysfx);
        pub fn ysfx_load_file(fx: *mut Ysfx, filepath: *const c_char, loadopts: u32) -> bool;
        pub fn ysfx_compile(fx: *mut Ysfx, compileopts: u32) -> bool;
        pub fn ysfx_get_name(fx: *mut Ysfx) -> *const c_char;
        pub fn ysfx_get_tags(fx: *mut Ysfx, dest: *mut *const c_char, destsize: u32) -> u32;
        pub fn ysfx_get_num_inputs(fx: *mut Ysfx) -> u32;
        pub fn ysfx_get_num_outputs(fx: *mut Ysfx) -> u32;
        pub fn ysfx_get_input_name(fx: *mut Ysfx, index: u32) -> *const c_char;
        pub fn ysfx_get_output_name(fx: *mut Ysfx, index: u32) -> *const c_char;
        pub fn ysfx_has_section(fx: *mut Ysfx, kind: u32) -> bool;
        pub fn ysfx_slider_exists(fx: *mut Ysfx, index: u32) -> bool;
        pub fn ysfx_slider_get_name(fx: *mut Ysfx, index: u32) -> *const c_char;
        pub fn ysfx_slider_get_range(fx: *mut Ysfx, index: u32, range: *mut SliderRange) -> bool;
        pub fn ysfx_slider_is_enum(fx: *mut Ysfx, index: u32) -> bool;
        pub fn ysfx_slider_get_enum_names(
            fx: *mut Ysfx,
            index: u32,
            dest: *mut *const c_char,
            destsize: u32,
        ) -> u32;
        pub fn ysfx_slider_get_value(fx: *mut Ysfx, index: u32) -> f64;
        pub fn ysfx_slider_set_value(fx: *mut Ysfx, index: u32, value: f64, notify: bool);
        pub fn ysfx_set_block_size(fx: *mut Ysfx, blocksize: u32);
        pub fn ysfx_set_sample_rate(fx: *mut Ysfx, samplerate: f64);
        pub fn ysfx_init(fx: *mut Ysfx);
        pub fn ysfx_process_double(
            fx: *mut Ysfx,
            ins: *const *const f64,
            outs: *const *mut f64,
            num_ins: u32,
            num_outs: u32,
            num_frames: u32,
        );
        pub fn ysfx_save_state(fx: *mut Ysfx) -> *mut State;
        pub fn ysfx_load_state(fx: *mut Ysfx, state: *mut State) -> bool;
        pub fn ysfx_state_free(state: *mut State);
        pub fn ysfx_send_midi(fx: *mut Ysfx, event: *const MidiEvent) -> bool;
        pub fn ysfx_receive_midi(fx: *mut Ysfx, event: *mut MidiEvent) -> bool;
        pub fn ysfx_set_data_root(config: *mut YsfxConfig, root: *const c_char);
        pub fn ysfx_set_import_root(config: *mut YsfxConfig, root: *const c_char);
        pub fn ysfx_slider_get_curve(fx: *mut Ysfx, index: u32, curve: *mut SliderCurve) -> bool;
        pub fn ysfx_slider_is_path(fx: *mut Ysfx, index: u32) -> bool;
        pub fn ysfx_slider_is_initially_visible(fx: *mut Ysfx, index: u32) -> bool;
        pub fn ysfx_fetch_slider_group_index(slider_number: u32) -> u8;
        pub fn ysfx_get_slider_visibility(fx: *mut Ysfx, group: u8) -> u64;
        pub fn ysfx_fetch_slider_automations(fx: *mut Ysfx, group: u8) -> u64;
        pub fn ysfx_fetch_slider_changes(fx: *mut Ysfx, group: u8) -> u64;
        pub fn ysfx_fetch_slider_touches(fx: *mut Ysfx, group: u8) -> u64;
        pub fn ysfx_get_gfx_dim(fx: *mut Ysfx, dim: *mut u32) -> bool;
        pub fn ysfx_gfx_setup(fx: *mut Ysfx, gc: *mut GfxConfig);
        pub fn ysfx_gfx_update_mouse(
            fx: *mut Ysfx,
            mods: u32,
            xpos: i32,
            ypos: i32,
            buttons: u32,
            wheel: f64,
            hwheel: f64,
        );
        pub fn ysfx_gfx_add_key(fx: *mut Ysfx, mods: u32, key: u32, press: bool);
        pub fn ysfx_gfx_set_window_state(
            fx: *mut Ysfx,
            has_focus: bool,
            window_visible: bool,
            mouse_over: bool,
        );
        pub fn ysfx_gfx_run(fx: *mut Ysfx) -> bool;
        pub fn ysfx_read_vmem(fx: *mut Ysfx, addr: u32, dest: *mut f64, count: u32);
        pub fn ysfx_enum_vars(
            fx: *mut Ysfx,
            callback: unsafe extern "C" fn(*const c_char, *mut f64, *mut c_void) -> i32,
            userdata: *mut c_void,
        );
    }

    /// Mirrors `ysfx_gfx_config_t`. `show_menu` answers from the host's menu
    /// state; the other callbacks stay null, because the test host takes no drops.
    #[repr(C)]
    pub struct GfxConfig {
        pub user_data: *mut c_void,
        pub pixel_width: u32,
        pub pixel_height: u32,
        pub pixel_stride: u32,
        pub pixels: *mut u8,
        pub scale_factor: f64,
        pub show_menu: Option<unsafe extern "C" fn(*mut c_void, *const c_char, i32, i32) -> i32>,
        pub set_cursor: Option<unsafe extern "C" fn(*mut c_void, i32)>,
        pub get_drop_file: Option<unsafe extern "C" fn(*mut c_void, i32) -> *const c_char>,
    }

    /// Mirrors `ysfx_slider_curve_t`.
    #[repr(C)]
    #[derive(Default)]
    pub struct SliderCurve {
        pub def: f64,
        pub min: f64,
        pub max: f64,
        pub inc: f64,
        pub shape: u8,
        pub modifier: f64,
    }

    /// Mirrors `ysfx_midi_event_t`.
    #[repr(C)]
    pub struct MidiEvent {
        pub bus: u32,
        pub offset: u32,
        pub size: u32,
        pub data: *const u8,
    }
}

/// The pixels of one drawn frame, as BGRA bytes, row by row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl Frame {
    /// The red, green and blue values of the pixel at (`x`, `y`).
    pub fn color(&self, x: u32, y: u32) -> (u8, u8, u8) {
        let i = ((y * self.width + x) * 4) as usize;
        (self.pixels[i + 2], self.pixels[i + 1], self.pixels[i])
    }
}

/// The graphics buffer that ysfx draws into. Its address must not move, so
/// the effect keeps it in a box.
struct GfxState {
    config: ffi::GfxConfig,
    pixels: Vec<u8>,
}

/// What the test host answers when an effect calls `gfx_showmenu`.
#[derive(Default)]
struct MenuState {
    reply: i32,
    shown: Option<String>,
}

unsafe extern "C" fn show_menu(
    user_data: *mut std::ffi::c_void,
    spec: *const c_char,
    _xpos: i32,
    _ypos: i32,
) -> i32 {
    let menu = unsafe { &mut *(user_data as *mut MenuState) };
    menu.shown = Some(unsafe { string(spec) });
    menu.reply
}

/// A MIDI message: its frame within the block, and its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Midi {
    pub offset: u32,
    pub bytes: Vec<u8>,
}

/// The JSFX sections a compiled effect can contain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Init = 1,
    Slider = 2,
    Block = 3,
    Sample = 4,
    Gfx = 5,
    Serialize = 6,
}

/// A slider's range as the host reads it from the JSFX header.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SliderRange {
    pub default: f64,
    pub min: f64,
    pub max: f64,
    pub step: f64,
}

/// A slider's curve. `shape` is 0 for linear, 1 for log and 2 for sqr. The
/// `modifier` is the log center or the sqr exponent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SliderCurve {
    pub shape: u8,
    pub modifier: f64,
}

/// A saved effect state: slider values and the bytes the serialize section wrote.
pub struct State {
    raw: *mut ffi::State,
}

impl State {
    /// The bytes that the `@serialize` section wrote.
    pub fn data(&self) -> Vec<u8> {
        let raw = unsafe { &*self.raw };
        if raw.data.is_null() {
            return Vec::new();
        }
        unsafe { std::slice::from_raw_parts(raw.data, raw.data_size) }.to_vec()
    }

    /// The saved slider values, as slider numbers from 1 and values.
    pub fn sliders(&self) -> Vec<(u32, f64)> {
        let raw = unsafe { &*self.raw };
        if raw.sliders.is_null() {
            return Vec::new();
        }
        unsafe { std::slice::from_raw_parts(raw.sliders, raw.slider_count as usize) }
            .iter()
            .map(|s| (s.index + 1, s.value))
            .collect()
    }
}

impl Drop for State {
    fn drop(&mut self) {
        let _guard = lock();
        unsafe { ffi::ysfx_state_free(self.raw) };
    }
}

/// ysfx and EEL2 keep global state that is not safe to use from two threads at
/// once, and the test runner runs tests on parallel threads. Every call into
/// ysfx holds this lock.
static YSFX: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    YSFX.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct Log {
    messages: Mutex<Vec<String>>,
}

unsafe extern "C" fn log_reporter(userdata: isize, _level: i32, message: *const c_char) {
    let log = unsafe { &*(userdata as *const Log) };
    let text = unsafe { CStr::from_ptr(message) }
        .to_string_lossy()
        .into_owned();
    log.messages.lock().unwrap().push(text);
}

/// A loaded, compiled JSFX effect.
pub struct Effect {
    fx: *mut ffi::Ysfx,
    config: *mut ffi::YsfxConfig,
    log: Box<Log>,
    _file: Option<tempfile::TempPath>,
    block_size: u32,
    gfx: Option<Box<GfxState>>,
    /// The graphics window's logical size, which `gfx_w` and `gfx_h` divide by `gfx_scale`.
    gfx_logical: (u32, u32),
    /// The HiDPI factor the host reports to an effect that opted in with `gfx_ext_retina`.
    gfx_scale: f64,
    menu: Box<MenuState>,
}

/// Modifier key flags matching `ysfx.h`.
pub const MOD_SHIFT: u32 = 1 << 0;
pub const MOD_CTRL: u32 = 1 << 1;
pub const MOD_ALT: u32 = 1 << 2;
pub const MOD_SUPER: u32 = 1 << 3;

/// Mouse button flags matching `ysfx.h`.
pub const BUTTON_LEFT: u32 = 1 << 0;
pub const BUTTON_MIDDLE: u32 = 1 << 1;
pub const BUTTON_RIGHT: u32 = 1 << 2;

/// Default sample rate the host uses, in Hz.
pub const DEFAULT_SAMPLE_RATE: f64 = 48_000.0;

impl Effect {
    /// Loads and compiles JSFX source text. On failure the error holds the
    /// messages ysfx logged.
    pub fn load(jsfx: &str) -> Result<Effect, String> {
        Self::load_in(jsfx, None)
    }

    /// Loads an effect whose files, such as the folders of file sliders, live
    /// under `data_root`.
    pub fn load_with_data_root(jsfx: &str, data_root: &std::path::Path) -> Result<Effect, String> {
        Self::load_in(jsfx, Some(data_root))
    }

    fn load_in(jsfx: &str, data_root: Option<&std::path::Path>) -> Result<Effect, String> {
        let mut file = tempfile::Builder::new()
            .prefix("gedk-test-")
            .suffix(".jsfx")
            .tempfile()
            .map_err(|e| e.to_string())?;
        file.write_all(jsfx.as_bytes()).map_err(|e| e.to_string())?;
        let path = file.into_temp_path();
        let c_path = CString::new(path.to_string_lossy().as_bytes()).unwrap();
        Self::load_c_path(&c_path, Some(path), data_root, None)
    }

    /// Loads the JSFX file at `path`, so that its `import` lines resolve
    /// against its own folder, and then against `import_root` as REAPER's
    /// Effects folder.
    pub fn load_file(
        path: &std::path::Path,
        data_root: Option<&std::path::Path>,
        import_root: Option<&std::path::Path>,
    ) -> Result<Effect, String> {
        let c_path = CString::new(path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        Self::load_c_path(&c_path, None, data_root, import_root)
    }

    fn load_c_path(
        c_path: &CString,
        path: Option<tempfile::TempPath>,
        data_root: Option<&std::path::Path>,
        import_root: Option<&std::path::Path>,
    ) -> Result<Effect, String> {
        let log = Box::new(Log {
            messages: Mutex::new(Vec::new()),
        });
        let _guard = lock();
        unsafe {
            let config = ffi::ysfx_config_new();
            ffi::ysfx_register_builtin_audio_formats(config);
            ffi::ysfx_set_log_reporter(config, log_reporter);
            ffi::ysfx_set_user_data(config, &*log as *const Log as isize);
            if let Some(root) = data_root {
                let c_root = CString::new(root.to_string_lossy().as_bytes()).unwrap();
                ffi::ysfx_set_data_root(config, c_root.as_ptr());
            }
            if let Some(root) = import_root {
                let c_root = CString::new(root.to_string_lossy().as_bytes()).unwrap();
                ffi::ysfx_set_import_root(config, c_root.as_ptr());
            }
            let fx = ffi::ysfx_new(config);
            let effect = Effect {
                fx,
                config,
                log,
                _file: path,
                block_size: 64,
                gfx: None,
                gfx_logical: (0, 0),
                gfx_scale: 1.0,
                menu: Box::default(),
            };
            // `Effect::drop` takes the lock, so a failed effect drops after the guard.
            if !ffi::ysfx_load_file(fx, c_path.as_ptr(), 0) {
                let message = format!("load failed: {}", effect.log_text());
                drop(_guard);
                return Err(message);
            }
            if !ffi::ysfx_compile(fx, 0) {
                let message = format!("compile failed: {}", effect.log_text());
                drop(_guard);
                return Err(message);
            }
            ffi::ysfx_set_sample_rate(fx, DEFAULT_SAMPLE_RATE);
            ffi::ysfx_set_block_size(fx, effect.block_size);
            ffi::ysfx_init(fx);
            Ok(effect)
        }
    }

    fn log_text(&self) -> String {
        self.log.messages.lock().unwrap().join("\n")
    }

    /// Messages ysfx logged since the effect loaded.
    pub fn log(&self) -> Vec<String> {
        self.log.messages.lock().unwrap().clone()
    }

    /// Sets the number of frames in each block that `process` runs.
    pub fn set_block_size(&mut self, frames: u32) {
        let _guard = lock();
        self.block_size = frames.max(1);
        unsafe { ffi::ysfx_set_block_size(self.fx, self.block_size) };
    }

    /// The number of input channels the effect declares.
    pub fn num_inputs(&self) -> usize {
        let _guard = lock();
        unsafe { ffi::ysfx_get_num_inputs(self.fx) as usize }
    }

    /// The number of output channels the effect declares.
    pub fn num_outputs(&self) -> usize {
        let _guard = lock();
        unsafe { ffi::ysfx_get_num_outputs(self.fx) as usize }
    }

    /// Sets the sample rate. Call `init` afterwards to rerun `@init`.
    pub fn set_sample_rate(&mut self, rate: f64) {
        let _guard = lock();
        unsafe { ffi::ysfx_set_sample_rate(self.fx, rate) };
    }

    /// Runs `@init` again, as a host does when playback starts.
    pub fn init(&mut self) {
        let _guard = lock();
        unsafe { ffi::ysfx_init(self.fx) };
    }

    pub fn name(&self) -> String {
        let _guard = lock();
        unsafe { string(ffi::ysfx_get_name(self.fx)) }
    }

    pub fn tags(&self) -> Vec<String> {
        let _guard = lock();
        unsafe {
            let count = ffi::ysfx_get_tags(self.fx, std::ptr::null_mut(), 0);
            let mut out = vec![std::ptr::null(); count as usize];
            ffi::ysfx_get_tags(self.fx, out.as_mut_ptr(), count);
            out.into_iter().map(|p| string(p)).collect()
        }
    }

    pub fn input_names(&self) -> Vec<String> {
        let _guard = lock();
        unsafe {
            (0..ffi::ysfx_get_num_inputs(self.fx))
                .map(|i| string(ffi::ysfx_get_input_name(self.fx, i)))
                .collect()
        }
    }

    pub fn output_names(&self) -> Vec<String> {
        let _guard = lock();
        unsafe {
            (0..ffi::ysfx_get_num_outputs(self.fx))
                .map(|i| string(ffi::ysfx_get_output_name(self.fx, i)))
                .collect()
        }
    }

    pub fn has_section(&self, section: Section) -> bool {
        let _guard = lock();
        unsafe { ffi::ysfx_has_section(self.fx, section as u32) }
    }

    /// Slider numbers start at 1, as in the JSFX file.
    pub fn slider_exists(&self, number: u32) -> bool {
        let _guard = lock();
        unsafe { ffi::ysfx_slider_exists(self.fx, number - 1) }
    }

    pub fn slider_name(&self, number: u32) -> String {
        let _guard = lock();
        unsafe { string(ffi::ysfx_slider_get_name(self.fx, number - 1)) }
    }

    pub fn slider_range(&self, number: u32) -> SliderRange {
        let _guard = lock();
        let mut r = ffi::SliderRange::default();
        unsafe { ffi::ysfx_slider_get_range(self.fx, number - 1, &mut r) };
        SliderRange {
            default: r.def,
            min: r.min,
            max: r.max,
            step: r.inc,
        }
    }

    /// The curve of a slider, as the header declared it.
    pub fn slider_curve(&self, number: u32) -> SliderCurve {
        let _guard = lock();
        let mut c = ffi::SliderCurve::default();
        unsafe { ffi::ysfx_slider_get_curve(self.fx, number - 1, &mut c) };
        SliderCurve {
            shape: c.shape,
            modifier: c.modifier,
        }
    }

    /// True when the slider is a file slider that lists a folder.
    pub fn slider_is_file(&self, number: u32) -> bool {
        let _guard = lock();
        unsafe { ffi::ysfx_slider_is_path(self.fx, number - 1) }
    }

    /// True when the header leaves the slider visible at load.
    pub fn slider_starts_visible(&self, number: u32) -> bool {
        let _guard = lock();
        unsafe { ffi::ysfx_slider_is_initially_visible(self.fx, number - 1) }
    }

    /// True when `@slider`'s `slider_show` left the slider visible now.
    pub fn slider_visible(&self, number: u32) -> bool {
        let _guard = lock();
        let index = number - 1;
        let group = unsafe { ffi::ysfx_fetch_slider_group_index(index) };
        let mask = unsafe { ffi::ysfx_get_slider_visibility(self.fx, group) };
        mask & (1u64 << (index % 64)) != 0
    }

    /// True when the effect asked the host to automate the slider since the
    /// last call.
    pub fn slider_automation_requested(&mut self, number: u32) -> bool {
        let _guard = lock();
        let index = number - 1;
        let group = unsafe { ffi::ysfx_fetch_slider_group_index(index) };
        let mask = unsafe { ffi::ysfx_fetch_slider_automations(self.fx, group) };
        mask & (1u64 << (index % 64)) != 0
    }

    /// True when the effect told the host that the slider changed since the
    /// last call.
    pub fn slider_change_requested(&mut self, number: u32) -> bool {
        let _guard = lock();
        let index = number - 1;
        let group = unsafe { ffi::ysfx_fetch_slider_group_index(index) };
        let mask = unsafe { ffi::ysfx_fetch_slider_changes(self.fx, group) };
        mask & (1u64 << (index % 64)) != 0
    }

    /// True when the slider is currently marked as touched for automation.
    pub fn slider_touched(&mut self, number: u32) -> bool {
        let _guard = lock();
        let index = number - 1;
        let group = unsafe { ffi::ysfx_fetch_slider_group_index(index) };
        let mask = unsafe { ffi::ysfx_fetch_slider_touches(self.fx, group) };
        mask & (1u64 << (index % 64)) != 0
    }

    /// The choice names of an enum slider, or an empty list for a plain slider.
    pub fn slider_choices(&self, number: u32) -> Vec<String> {
        let _guard = lock();
        unsafe {
            if !ffi::ysfx_slider_is_enum(self.fx, number - 1) {
                return Vec::new();
            }
            let count =
                ffi::ysfx_slider_get_enum_names(self.fx, number - 1, std::ptr::null_mut(), 0);
            let mut out = vec![std::ptr::null(); count as usize];
            ffi::ysfx_slider_get_enum_names(self.fx, number - 1, out.as_mut_ptr(), count);
            out.into_iter().map(|p| string(p)).collect()
        }
    }

    pub fn slider(&self, number: u32) -> f64 {
        let _guard = lock();
        unsafe { ffi::ysfx_slider_get_value(self.fx, number - 1) }
    }

    /// Sets a slider as a user would, so `@slider` runs before the next block.
    pub fn set_slider(&mut self, number: u32, value: f64) {
        let _guard = lock();
        unsafe { ffi::ysfx_slider_set_value(self.fx, number - 1, value, true) };
    }

    /// Processes audio. `inputs` holds one buffer per input channel, all the
    /// same length. Returns one buffer per output channel.
    pub fn process(&mut self, inputs: &[Vec<f64>], num_outputs: usize) -> Vec<Vec<f64>> {
        let frames = inputs.first().map_or(0, Vec::len);
        self.process_frames(inputs, num_outputs, frames)
    }

    /// Processes `frames` frames with silent input on `num_inputs` channels.
    pub fn process_silence(
        &mut self,
        num_inputs: usize,
        num_outputs: usize,
        frames: usize,
    ) -> Vec<Vec<f64>> {
        let inputs = vec![vec![0.0; frames]; num_inputs];
        self.process_frames(&inputs, num_outputs, frames)
    }

    fn process_frames(
        &mut self,
        inputs: &[Vec<f64>],
        num_outputs: usize,
        frames: usize,
    ) -> Vec<Vec<f64>> {
        let _guard = lock();
        let mut outputs = vec![vec![0.0; frames]; num_outputs];
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(self.block_size as usize);
            let in_ptrs: Vec<*const f64> = inputs.iter().map(|b| b[done..].as_ptr()).collect();
            let out_ptrs: Vec<*mut f64> =
                outputs.iter_mut().map(|b| b[done..].as_mut_ptr()).collect();
            unsafe {
                ffi::ysfx_process_double(
                    self.fx,
                    in_ptrs.as_ptr(),
                    out_ptrs.as_ptr(),
                    inputs.len() as u32,
                    num_outputs as u32,
                    n as u32,
                );
            }
            done += n;
        }
        outputs
    }

    /// Queues a MIDI message for the next processed block. `offset` is the
    /// frame within that block. Returns false when ysfx rejects the message.
    pub fn send_midi(&mut self, offset: u32, bytes: &[u8]) -> bool {
        let _guard = lock();
        let event = ffi::MidiEvent {
            bus: 0,
            offset,
            size: bytes.len() as u32,
            data: bytes.as_ptr(),
        };
        unsafe { ffi::ysfx_send_midi(self.fx, &event) }
    }

    /// Takes the MIDI messages that the effect output in the last block.
    /// Messages the effect did not read pass through here.
    pub fn receive_midi(&mut self) -> Vec<Midi> {
        let _guard = lock();
        let mut out = Vec::new();
        loop {
            let mut event = ffi::MidiEvent {
                bus: 0,
                offset: 0,
                size: 0,
                data: std::ptr::null(),
            };
            if !unsafe { ffi::ysfx_receive_midi(self.fx, &mut event) } {
                break;
            }
            // The bytes belong to ysfx and change on the next call, so copy them now.
            let bytes = unsafe { std::slice::from_raw_parts(event.data, event.size as usize) };
            out.push(Midi {
                offset: event.offset,
                bytes: bytes.to_vec(),
            });
        }
        out
    }

    fn setup_gfx_locked(&mut self, width: u32, height: u32) {
        let width = width.max(1);
        let height = height.max(1);
        self.gfx_logical = (width, height);
        // The buffer holds physical pixels: the logical size times the scale factor.
        let pixel_width = ((width as f64 * self.gfx_scale).round() as u32).max(1);
        let pixel_height = ((height as f64 * self.gfx_scale).round() as u32).max(1);
        let mut pixels = vec![0u8; (pixel_width * pixel_height * 4) as usize];
        let config = ffi::GfxConfig {
            user_data: (self.menu.as_mut() as *mut MenuState).cast(),
            pixel_width,
            pixel_height,
            pixel_stride: pixel_width * 4,
            pixels: pixels.as_mut_ptr(),
            scale_factor: self.gfx_scale,
            show_menu: Some(show_menu),
            set_cursor: None,
            get_drop_file: None,
        };
        let mut state = Box::new(GfxState { config, pixels });
        unsafe { ffi::ysfx_gfx_setup(self.fx, &mut state.config) };
        self.gfx = Some(state);
    }

    fn ensure_gfx_locked(&mut self) {
        if self.gfx.is_none() {
            let mut dim = [0u32; 2];
            unsafe { ffi::ysfx_get_gfx_dim(self.fx, dim.as_mut_ptr()) };
            let width = if dim[0] == 0 { 640 } else { dim[0] };
            let height = if dim[1] == 0 { 480 } else { dim[1] };
            self.setup_gfx_locked(width, height);
        }
    }

    /// Sets the item number that the next `gfx_showmenu` call returns. Zero
    /// means the menu was dismissed, and it is the default.
    pub fn set_menu_reply(&mut self, reply: i32) {
        self.menu.reply = reply;
    }

    /// The menu string that the effect last passed to `gfx_showmenu`.
    pub fn last_menu(&self) -> Option<String> {
        self.menu.shown.clone()
    }

    /// Resizes the graphics framebuffer so subsequent frames see the new `gfx_w` and `gfx_h`.
    pub fn resize_gfx(&mut self, width: u32, height: u32) {
        let _guard = lock();
        self.setup_gfx_locked(width, height);
    }

    /// Sets the HiDPI scale factor, as a macOS retina display reports it. The
    /// framebuffer grows to the logical size times `scale`, and an effect that
    /// wrote `gfx_ext_retina = 1` in `@init` sees `gfx_ext_retina` set to `scale`.
    /// Mouse positions passed to `update_mouse` are in framebuffer pixels.
    pub fn set_gfx_scale(&mut self, scale: f64) {
        let _guard = lock();
        self.gfx_scale = scale;
        if self.gfx.is_some() {
            let (width, height) = self.gfx_logical;
            self.setup_gfx_locked(width, height);
        }
    }

    /// Updates mouse position, modifier flags, button flags and wheel deltas for `@gfx`.
    pub fn update_mouse(
        &mut self,
        mods: u32,
        x: i32,
        y: i32,
        buttons: u32,
        wheel: f64,
        hwheel: f64,
    ) {
        let _guard = lock();
        self.ensure_gfx_locked();
        unsafe { ffi::ysfx_gfx_update_mouse(self.fx, mods, x, y, buttons, wheel, hwheel) };
    }

    /// Queues a keyboard press or release event for `gfx_getchar`.
    pub fn add_key(&mut self, mods: u32, key: u32, press: bool) {
        let _guard = lock();
        self.ensure_gfx_locked();
        unsafe { ffi::ysfx_gfx_add_key(self.fx, mods, key, press) };
    }

    /// Sets window focus, visibility and pointer-hover flags for `gfx_getchar(65536)`.
    pub fn set_window_state(&mut self, has_focus: bool, window_visible: bool, mouse_over: bool) {
        let _guard = lock();
        self.ensure_gfx_locked();
        unsafe { ffi::ysfx_gfx_set_window_state(self.fx, has_focus, window_visible, mouse_over) };
    }

    /// Runs the `@gfx` section once and returns the frame it drew. The first
    /// call sizes the buffer from the header's `@gfx` size, or 640 by 480 when
    /// the header gives none.
    pub fn render_frame(&mut self) -> Frame {
        let _guard = lock();
        self.ensure_gfx_locked();
        let state = self.gfx.as_mut().expect("the buffer exists");
        unsafe { ffi::ysfx_gfx_run(self.fx) };
        Frame {
            width: state.config.pixel_width,
            height: state.config.pixel_height,
            pixels: state.pixels.clone(),
        }
    }

    /// Reads `count` slots of the effect's memory from slot `addr`.
    pub fn memory(&self, addr: u32, count: u32) -> Vec<f64> {
        let _guard = lock();
        let mut out = vec![0.0; count as usize];
        unsafe { ffi::ysfx_read_vmem(self.fx, addr, out.as_mut_ptr(), count) };
        out
    }

    /// Every EEL2 variable of the effect, with its value.
    pub fn variables(&self) -> Vec<(String, f64)> {
        unsafe extern "C" fn collect(name: *const c_char, var: *mut f64, out: *mut std::ffi::c_void) -> i32 {
            let out = unsafe { &mut *(out as *mut Vec<(String, f64)>) };
            out.push((unsafe { string(name) }, unsafe { *var }));
            1
        }
        let _guard = lock();
        let mut out: Vec<(String, f64)> = Vec::new();
        unsafe { ffi::ysfx_enum_vars(self.fx, collect, &mut out as *mut _ as *mut std::ffi::c_void) };
        out
    }

    /// Saves slider values and serialized data.
    pub fn save_state(&self) -> State {
        let _guard = lock();
        State {
            raw: unsafe { ffi::ysfx_save_state(self.fx) },
        }
    }

    /// Restores a state saved from this or another instance of the effect.
    pub fn load_state(&mut self, state: &State) -> bool {
        let _guard = lock();
        unsafe { ffi::ysfx_load_state(self.fx, state.raw) }
    }

    /// Restores arbitrary raw `@serialize` payload bytes (with default slider values).
    pub fn load_state_bytes(&mut self, data: &[u8]) -> bool {
        let _guard = lock();
        let mut copy = data.to_vec();
        let mut raw = ffi::State {
            sliders: std::ptr::null_mut(),
            slider_count: 0,
            data: copy.as_mut_ptr(),
            data_size: copy.len(),
        };
        unsafe { ffi::ysfx_load_state(self.fx, &mut raw) }
    }
}

impl Drop for Effect {
    fn drop(&mut self) {
        let _guard = lock();
        unsafe {
            ffi::ysfx_free(self.fx);
            ffi::ysfx_config_free(self.config);
        }
    }
}

/// The `struct timeval` of the C library.
#[repr(C)]
pub struct Timeval {
    pub tv_sec: i64,
    #[cfg(target_os = "macos")]
    pub tv_usec: i32,
    #[cfg(not(target_os = "macos"))]
    pub tv_usec: i64,
}

#[cfg(not(windows))]
unsafe extern "C" {
    fn gettimeofday(tv: *mut Timeval, tz: *mut std::ffi::c_void) -> i32;
}

/// The environment variable that freezes the clock that effects read with
/// `time_precise`, for renders that must repeat exactly.
pub const FROZEN_CLOCK: &str = "YSFX_HOST_FROZEN_CLOCK";

/// Stands in for `gettimeofday` inside ysfx. It returns the real time unless
/// `YSFX_HOST_FROZEN_CLOCK` is set, and then a fixed time.
///
/// # Safety
/// `tv` must be null or point to a `struct timeval`.
#[cfg(not(windows))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ysfx_host_gettimeofday(tv: *mut Timeval, tz: *mut std::ffi::c_void) -> i32 {
    if std::env::var_os(FROZEN_CLOCK).is_some() && !tv.is_null() {
        unsafe {
            (*tv).tv_sec = 1_000_000;
            (*tv).tv_usec = 0;
        }
        return 0;
    }
    unsafe { gettimeofday(tv, tz) }
}

unsafe fn string(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    reaper_text(unsafe { CStr::from_ptr(p) }.to_bytes())
}

/// Decodes text as REAPER shows it. REAPER reads UTF-8, and its WDL decoder
/// reads a byte that is not valid UTF-8 as the character with that number,
/// as Latin-1 does.
pub fn reaper_text(mut bytes: &[u8]) -> String {
    let mut out = String::new();
    while !bytes.is_empty() {
        match std::str::from_utf8(bytes) {
            Ok(text) => {
                out.push_str(text);
                break;
            }
            Err(e) => {
                let (valid, rest) = bytes.split_at(e.valid_up_to());
                out.push_str(std::str::from_utf8(valid).unwrap_or_default());
                out.push(char::from(rest[0]));
                bytes = &rest[1..];
            }
        }
    }
    out
}

#[cfg(test)]
mod build_probe;

#[cfg(test)]
mod tests {
    use super::reaper_text;

    #[test]
    fn invalid_utf8_reads_as_latin1_as_in_reaper() {
        assert_eq!(reaper_text(b"Attack (\xe9s)"), "Attack (\u{e9}s)");
        assert_eq!(reaper_text("Rotate (\u{b0})".as_bytes()), "Rotate (\u{b0})");
    }
}
