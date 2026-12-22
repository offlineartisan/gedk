//! Pure-Rust client-side decorations (CSD) via `wl_subsurface` + `wl_shm`.
//!
//! Used only when the compositor does not advertise `zxdg_decoration_manager_v1` or
//! selects `Mode::ClientSide` during initial configure. Zero `libdecor` dependency.
use std::ffi::{c_char, c_int};
use std::io::Write;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use wayland_client::QueueHandle;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_shm, wl_subcompositor, wl_subsurface, wl_surface,
};
use wayland_protocols::xdg::shell::client::xdg_toplevel;

use super::{AppState, SurfaceRole};
use crate::WindowId;

pub(super) const TITLEBAR_HEIGHT: i32 = 28;
pub(super) const BORDER_THICKNESS: i32 = 4;
const BUTTON_WIDTH: i32 = 28;

unsafe extern "C" {
    fn memfd_create(name: *const c_char, flags: u32) -> c_int;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CsdPart {
    Titlebar,
    Left,
    Right,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CsdAction {
    Move,
    Resize(xdg_toplevel::ResizeEdge),
    Close,
    ToggleMaximize,
    Minimize,
}

struct PartSurface {
    surface: wl_surface::WlSurface,
    subsurface: wl_subsurface::WlSubsurface,
    buffer: Option<wl_buffer::WlBuffer>,
    size: (i32, i32),
}

impl PartSurface {
    fn destroy(self) {
        if let Some(buf) = self.buffer {
            buf.destroy();
        }
        self.subsurface.destroy();
        self.surface.destroy();
    }
}

pub(super) struct CsdFrame {
    titlebar: PartSurface,
    left: PartSurface,
    right: PartSurface,
    bottom: PartSurface,
    width: i32,
    height: i32,
    focused: bool,
}

impl CsdFrame {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn create(
        window_id: WindowId,
        parent: &wl_surface::WlSurface,
        compositor: &wl_compositor::WlCompositor,
        subcompositor: &wl_subcompositor::WlSubcompositor,
        shm: &wl_shm::WlShm,
        qh: &QueueHandle<AppState>,
        width: i32,
        height: i32,
        focused: bool,
    ) -> Self {
        let make = |part: CsdPart| {
            let surface = compositor.create_surface(qh, SurfaceRole::Csd(window_id, part));
            let subsurface = subcompositor.get_subsurface(&surface, parent, qh, ());
            subsurface.set_desync();
            PartSurface {
                surface,
                subsurface,
                buffer: None,
                size: (0, 0),
            }
        };
        let mut frame = Self {
            titlebar: make(CsdPart::Titlebar),
            left: make(CsdPart::Left),
            right: make(CsdPart::Right),
            bottom: make(CsdPart::Bottom),
            width: 0,
            height: 0,
            focused,
        };
        frame.update(shm, qh, width, height, focused);
        frame
    }

    pub(super) fn update(
        &mut self,
        shm: &wl_shm::WlShm,
        qh: &QueueHandle<AppState>,
        width: i32,
        height: i32,
        focused: bool,
    ) {
        let width = width.max(1);
        let height = height.max(1);
        if self.width == width && self.height == height && self.focused == focused {
            return;
        }
        self.width = width;
        self.height = height;
        self.focused = focused;

        let total_w = width + BORDER_THICKNESS * 2;
        let bg = if focused {
            [0x36u8, 0x32, 0x2e, 0xff] // BGRA dark slate
        } else {
            [0x28u8, 0x26, 0x24, 0xff]
        };
        let border_col = if focused {
            [0x56u8, 0x52, 0x4e, 0xff]
        } else {
            [0x3au8, 0x38, 0x36, 0xff]
        };

        // Titlebar positioned above content surface.
        self.titlebar
            .subsurface
            .set_position(-BORDER_THICKNESS, -TITLEBAR_HEIGHT);
        draw_titlebar(
            &mut self.titlebar,
            shm,
            qh,
            total_w,
            TITLEBAR_HEIGHT,
            bg,
            border_col,
        );

        // Left border.
        self.left.subsurface.set_position(-BORDER_THICKNESS, 0);
        draw_solid(
            &mut self.left,
            shm,
            qh,
            BORDER_THICKNESS,
            height,
            border_col,
        );

        // Right border.
        self.right.subsurface.set_position(width, 0);
        draw_solid(
            &mut self.right,
            shm,
            qh,
            BORDER_THICKNESS,
            height,
            border_col,
        );

        // Bottom border.
        self.bottom
            .subsurface
            .set_position(-BORDER_THICKNESS, height);
        draw_solid(
            &mut self.bottom,
            shm,
            qh,
            total_w,
            BORDER_THICKNESS,
            border_col,
        );
    }

    pub(super) fn hit_test(&self, part: CsdPart, x: f32, y: f32) -> CsdAction {
        let total_w = (self.width + BORDER_THICKNESS * 2) as f32;
        match part {
            CsdPart::Titlebar => {
                if y < BORDER_THICKNESS as f32 {
                    if x < 16.0 {
                        return CsdAction::Resize(xdg_toplevel::ResizeEdge::TopLeft);
                    }
                    if x > total_w - 16.0 {
                        return CsdAction::Resize(xdg_toplevel::ResizeEdge::TopRight);
                    }
                    return CsdAction::Resize(xdg_toplevel::ResizeEdge::Top);
                }
                if x >= total_w - BUTTON_WIDTH as f32 {
                    return CsdAction::Close;
                }
                if x >= total_w - (BUTTON_WIDTH * 2) as f32 {
                    return CsdAction::ToggleMaximize;
                }
                if x >= total_w - (BUTTON_WIDTH * 3) as f32 {
                    return CsdAction::Minimize;
                }
                CsdAction::Move
            }
            CsdPart::Left => {
                if y > (self.height - 12).max(0) as f32 {
                    CsdAction::Resize(xdg_toplevel::ResizeEdge::BottomLeft)
                } else {
                    CsdAction::Resize(xdg_toplevel::ResizeEdge::Left)
                }
            }
            CsdPart::Right => {
                if y > (self.height - 12).max(0) as f32 {
                    CsdAction::Resize(xdg_toplevel::ResizeEdge::BottomRight)
                } else {
                    CsdAction::Resize(xdg_toplevel::ResizeEdge::Right)
                }
            }
            CsdPart::Bottom => {
                if x < 16.0 {
                    CsdAction::Resize(xdg_toplevel::ResizeEdge::BottomLeft)
                } else if x > total_w - 16.0 {
                    CsdAction::Resize(xdg_toplevel::ResizeEdge::BottomRight)
                } else {
                    CsdAction::Resize(xdg_toplevel::ResizeEdge::Bottom)
                }
            }
        }
    }

    pub(super) fn window_geometry(&self, width: i32, height: i32) -> (i32, i32, i32, i32) {
        (
            -BORDER_THICKNESS,
            -TITLEBAR_HEIGHT,
            width + BORDER_THICKNESS * 2,
            height + TITLEBAR_HEIGHT + BORDER_THICKNESS,
        )
    }

    pub(super) fn destroy(self) {
        self.titlebar.destroy();
        self.left.destroy();
        self.right.destroy();
        self.bottom.destroy();
    }
}

fn create_shm_buffer(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<AppState>,
    width: i32,
    height: i32,
    pixels: &[u8],
) -> Option<wl_buffer::WlBuffer> {
    let fd = unsafe { memfd_create(c"gedk-csd".as_ptr(), 1) };
    if fd < 0 {
        return None;
    }
    let mut file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    if file.write_all(pixels).is_err() {
        return None;
    }
    let pool = shm.create_pool(file.as_fd(), pixels.len() as i32, qh, ());
    let buffer = pool.create_buffer(
        0,
        width,
        height,
        width * 4,
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    pool.destroy();
    Some(buffer)
}

fn draw_solid(
    part: &mut PartSurface,
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<AppState>,
    width: i32,
    height: i32,
    color: [u8; 4],
) {
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    for px in pixels.as_chunks_mut::<4>().0 {
        px.copy_from_slice(&color);
    }
    if let Some(buf) = create_shm_buffer(shm, qh, width, height, &pixels) {
        if let Some(old) = part.buffer.replace(buf) {
            old.destroy();
        }
        part.size = (width, height);
        part.surface.attach(part.buffer.as_ref(), 0, 0);
        part.surface.damage_buffer(0, 0, width, height);
        part.surface.commit();
    }
}

fn draw_titlebar(
    part: &mut PartSurface,
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<AppState>,
    width: i32,
    height: i32,
    bg: [u8; 4],
    border: [u8; 4],
) {
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    let set = |buf: &mut [u8], x: i32, y: i32, c: [u8; 4]| {
        if x >= 0 && x < width && y >= 0 && y < height {
            let idx = ((y * width + x) * 4) as usize;
            buf[idx..idx + 4].copy_from_slice(&c);
        }
    };
    for y in 0..height {
        for x in 0..width {
            let c = if y == 0 || x < BORDER_THICKNESS || x >= width - BORDER_THICKNESS {
                border
            } else {
                bg
            };
            set(&mut pixels, x, y, c);
        }
    }
    let fg = [0xe0u8, 0xe0, 0xe0, 0xff];
    let close_fg = [0x60u8, 0x60, 0xe8, 0xff];
    // Close button 'X' in rightmost slot.
    let cx = width - BUTTON_WIDTH / 2;
    let cy = height / 2;
    for d in -4..=4 {
        set(&mut pixels, cx + d, cy + d, close_fg);
        set(&mut pixels, cx + d, cy - d, close_fg);
    }
    // Maximize button square in second-rightmost slot.
    let mx = width - BUTTON_WIDTH - BUTTON_WIDTH / 2;
    for d in -4..=4 {
        set(&mut pixels, mx + d, cy - 4, fg);
        set(&mut pixels, mx + d, cy + 4, fg);
        set(&mut pixels, mx - 4, cy + d, fg);
        set(&mut pixels, mx + 4, cy + d, fg);
    }
    // Minimize button dash in third-rightmost slot.
    let nx = width - BUTTON_WIDTH * 2 - BUTTON_WIDTH / 2;
    for d in -4..=4 {
        set(&mut pixels, nx + d, cy + 3, fg);
    }
    if let Some(buf) = create_shm_buffer(shm, qh, width, height, &pixels) {
        if let Some(old) = part.buffer.replace(buf) {
            old.destroy();
        }
        part.size = (width, height);
        part.surface.attach(part.buffer.as_ref(), 0, 0);
        part.surface.damage_buffer(0, 0, width, height);
        part.surface.commit();
    }
}
