//! Rust headless window storage and deterministic event production.
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::testing::*;
use crate::*;

#[derive(Debug, Default)]
pub(crate) struct WakeChannel {
    state: Mutex<(bool, bool)>,
    ready: Condvar,
}
impl WakeChannel {
    pub fn wake(&self) {
        let mut state = self.state.lock().unwrap();
        if !state.1 {
            state.0 = true;
            self.ready.notify_all();
        }
    }
    pub fn wait(&self, timeout: Option<Duration>) {
        let state = self.state.lock().unwrap();
        let mut state = if let Some(timeout) = timeout {
            self.ready
                .wait_timeout_while(state, timeout, |s| !s.0 && !s.1)
                .unwrap()
                .0
        } else {
            self.ready.wait_while(state, |s| !s.0 && !s.1).unwrap()
        };
        state.0 = false;
    }
    pub fn shutdown(&self) {
        let mut state = self.state.lock().unwrap();
        state.1 = true;
        self.ready.notify_all();
    }
}

pub(crate) struct WindowRecord {
    pub state: HeadlessWindowState,
    pub position: (i32, i32),
    pub min_size: (u32, u32),
    pub max_size: (u32, u32),
    pub mode: WindowMode,
    pub safe_area_insets: WindowInsets,
    pub keyboard_insets: WindowInsets,
    previous: WindowMetrics,
}
impl WindowRecord {
    fn new(config: WindowConfig) -> Self {
        let flags = config.flags;
        let mut ds_flags = 0;
        for (flag, bit) in [
            (WindowFlags::RESIZABLE, WINDOW_FLAG_RESIZE_DISABLED_BIT),
            (WindowFlags::BORDERLESS, WINDOW_FLAG_BORDERLESS_BIT),
            (WindowFlags::ALWAYS_ON_TOP, WINDOW_FLAG_ALWAYS_ON_TOP_BIT),
            (WindowFlags::TRANSPARENT, WINDOW_FLAG_TRANSPARENT_BIT),
            (WindowFlags::NO_FOCUS, WINDOW_FLAG_NO_FOCUS_BIT),
        ] {
            if flags.contains(flag) != (flag == WindowFlags::RESIZABLE) {
                ds_flags |= bit;
            }
        }
        if flags.contains(WindowFlags::POPUP) {
            ds_flags |= WINDOW_FLAG_POPUP_WM_HINT_BIT;
            ds_flags |= if flags.contains(WindowFlags::NO_FOCUS) {
                WINDOW_FLAG_BORDERLESS_BIT
            } else {
                WINDOW_FLAG_POPUP_BIT
            };
        }
        let mut result = Self {
            state: HeadlessWindowState {
                title: config.title,
                width: config.width.max(1),
                height: config.height.max(1),
                scale: 1.,
                ds_flags,
                parent: config.parent,
                foreign_parent: config.foreign_parent,
                anchor: config.anchor,
                focused: !flags.contains(WindowFlags::NO_FOCUS),
                ime_active: false,
                ime_rect: (0, 0, 0, 0),
                vsync_enabled: true,
            },
            position: (0, 0),
            min_size: (0, 0),
            max_size: (0, 0),
            mode: WindowMode::Windowed,
            safe_area_insets: WindowInsets::ZERO,
            keyboard_insets: WindowInsets::ZERO,
            previous: WindowMetrics::new((1, 1), (1, 1), 1.),
        };
        result.previous = result.metrics();
        result
    }
    pub fn metrics(&self) -> WindowMetrics {
        let scale = if self.state.scale.is_finite() && self.state.scale > 0. {
            self.state.scale
        } else {
            1.
        };
        WindowMetrics {
            physical_size: (
                ((self.state.width as f32 * scale).round() as u32).max(1),
                ((self.state.height as f32 * scale).round() as u32).max(1),
            ),
            logical_size: (self.state.width.max(1), self.state.height.max(1)),
            scale_factor: scale,
            safe_area_insets: self.safe_area_insets,
            keyboard_insets: self.keyboard_insets,
        }
    }
    pub fn resize(&mut self, width: u32, height: u32) {
        self.state.width = width.max(1);
        self.state.height = height.max(1);
    }
    pub fn flag(&self, flag: WindowFlags) -> Result<bool> {
        let (bit, invert) = flag_bit(flag)?;
        Ok((self.state.ds_flags & bit != 0) != invert)
    }
    pub fn set_flag(&mut self, flag: WindowFlags, enabled: bool) -> Result<()> {
        let (bit, invert) = flag_bit(flag)?;
        if enabled != invert {
            self.state.ds_flags |= bit;
        } else {
            self.state.ds_flags &= !bit;
        }
        Ok(())
    }
}
fn flag_bit(flag: WindowFlags) -> Result<(u32, bool)> {
    Ok(if flag == WindowFlags::RESIZABLE {
        (WINDOW_FLAG_RESIZE_DISABLED_BIT, true)
    } else if flag == WindowFlags::BORDERLESS {
        (WINDOW_FLAG_BORDERLESS_BIT, false)
    } else if flag == WindowFlags::ALWAYS_ON_TOP {
        (WINDOW_FLAG_ALWAYS_ON_TOP_BIT, false)
    } else if flag == WindowFlags::TRANSPARENT {
        (WINDOW_FLAG_TRANSPARENT_BIT, false)
    } else if flag == WindowFlags::NO_FOCUS {
        (WINDOW_FLAG_NO_FOCUS_BIT, false)
    } else if flag == WindowFlags::POPUP {
        (WINDOW_FLAG_POPUP_BIT, false)
    } else {
        return Err(PlatformError::InvalidArgument(
            "expected a single window flag".into(),
        ));
    })
}

pub(crate) struct Headless {
    pub windows: BTreeMap<i32, WindowRecord>,
    external: HashSet<i32>,
    next_id: i32,
    pub events: Vec<PlatformEvent>,
    pub extended: bool,
    pub clipboard: String,
    pub primary_clipboard: String,
    pub cursor: CursorShape,
    pub mouse: MouseMode,
    pub keep_on: bool,
    pub appearance: Appearance,
    pub preferences: AccessibilityPreferences,
    pub dialog: (bool, Vec<std::path::PathBuf>),
    pub next_dialog: u64,
    pub last_url: String,
    pub app_id: String,
    pub wake: Arc<WakeChannel>,
}
impl Headless {
    pub fn new(config: &PlatformConfig, app_id: &str) -> Self {
        let mut result = Self {
            windows: BTreeMap::new(),
            external: HashSet::new(),
            next_id: 1,
            events: Vec::new(),
            extended: false,
            clipboard: String::new(),
            primary_clipboard: String::new(),
            cursor: CursorShape::Arrow,
            mouse: MouseMode::Visible,
            keep_on: false,
            appearance: Appearance::Light,
            preferences: AccessibilityPreferences::default(),
            dialog: (false, Vec::new()),
            next_dialog: 1,
            last_url: String::new(),
            app_id: app_id.into(),
            wake: Arc::new(WakeChannel::default()),
        };
        if config.primary_window_mode != PrimaryWindowMode::Hidden {
            result.windows.insert(
                0,
                WindowRecord::new(WindowConfig {
                    title: if config.title.is_empty() {
                        "gedk-platform".into()
                    } else {
                        config.title.clone()
                    },
                    width: if config.width == 0 { 640 } else { config.width },
                    height: if config.height == 0 {
                        480
                    } else {
                        config.height
                    },
                    flags: if config.resizable {
                        WindowFlags::RESIZABLE
                    } else {
                        WindowFlags::empty()
                    },
                    ..Default::default()
                }),
            );
        }
        result
    }
    pub fn window(&self, id: WindowId) -> Result<&WindowRecord> {
        self.windows
            .get(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))
    }
    pub fn window_mut(&mut self, id: WindowId) -> Result<&mut WindowRecord> {
        self.windows
            .get_mut(&id.0)
            .ok_or(PlatformError::InvalidWindow(id.0))
    }
    pub fn create(&mut self, mut config: WindowConfig) -> Result<WindowId> {
        if let Some(parent) = config.parent {
            if config.flags.contains(WindowFlags::POPUP) && self.window(parent).is_err() {
                return Err(PlatformError::InvalidWindowConfig(
                    "invalid popup parent".into(),
                ));
            }
            self.window(parent)?;
        }
        if config.title.is_empty() {
            config.title = "Window".into();
        }
        if config.width == 0 {
            config.width = 320;
        }
        if config.height == 0 {
            config.height = 240;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.windows.insert(id, WindowRecord::new(config));
        Ok(WindowId(id))
    }
    pub fn destroy(&mut self, id: WindowId, external: bool) -> Result<()> {
        if id == WindowId::PRIMARY {
            return Err(if external {
                PlatformError::InvalidArgument("cannot externally destroy primary".into())
            } else {
                PlatformError::CannotDestroyPrimaryWindow
            });
        }
        if !external && self.external.remove(&id.0) {
            return Ok(());
        }
        self.window(id)?;
        self.windows.remove(&id.0);
        if external {
            self.external.insert(id.0);
            self.events
                .push(PlatformEvent::WindowDestroyed { window_id: id });
        }
        Ok(())
    }
    pub fn poll(&mut self) -> Vec<PlatformEvent> {
        for (&id, window) in &mut self.windows {
            let metrics = window.metrics();
            if (metrics.scale_factor - window.previous.scale_factor).abs() > 1e-4 {
                self.events.push(PlatformEvent::WindowScaleChanged {
                    window_id: WindowId(id),
                    physical_size: metrics.physical_size,
                    logical_size: metrics.logical_size,
                    scale_factor: metrics.scale_factor,
                });
            }
            if metrics.physical_size != window.previous.physical_size
                || metrics.logical_size != window.previous.logical_size
            {
                self.events.push(PlatformEvent::WindowResized {
                    window_id: WindowId(id),
                    physical_size: metrics.physical_size,
                    logical_size: metrics.logical_size,
                    scale_factor: metrics.scale_factor,
                });
            }
            window.previous = metrics;
        }
        std::mem::take(&mut self.events)
    }
}

pub(crate) fn validate_image(width: u32, height: u32, bytes: &[u8]) -> Result<()> {
    if width == 0
        || height == 0
        || (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            != Some(bytes.len())
    {
        return Err(PlatformError::InvalidArgument(
            "invalid RGBA8 image dimensions or length".into(),
        ));
    }
    Ok(())
}
