//! Bare-metal FreeBSD display scanout via FreeBSD VT framebuffer (`VT(efifb)` / `/dev/ttyv0`, `/dev/fb0`).
//!
//! Uses FreeBSD kernel `<sys/fbio.h>` and `<sys/consio.h>` ioctls directly with zero external C libraries.

use std::ffi::{c_int, c_ulong, c_void};
use std::fs::OpenOptions;
use std::mem::size_of;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use crate::error::{PlatformError, Result};
use crate::types::CursorShape;

const O_CLOEXEC: c_int = 0x0010_0000;
const PROT_READ: c_int = 0x01;
const PROT_WRITE: c_int = 0x02;
const MAP_SHARED: c_int = 0x0001;

const IOC_VOID: c_ulong = 0x2000_0000;
const IOC_OUT: c_ulong = 0x4000_0000;
const IOCPARM_MASK: c_ulong = 0x1fff;

pub(super) const fn bsd_ioc(inout: c_ulong, group: u8, num: u8, len: usize) -> c_ulong {
    inout | (((len as c_ulong) & IOCPARM_MASK) << 16) | ((group as c_ulong) << 8) | (num as c_ulong)
}

pub(super) const fn bsd_ior<T>(group: u8, num: u8) -> c_ulong {
    bsd_ioc(IOC_OUT, group, num, size_of::<T>())
}

const fn bsd_iowint(group: u8, num: u8) -> c_ulong {
    bsd_ioc(IOC_VOID, group, num, size_of::<c_int>())
}

// FreeBSD <sys/fbio.h> and <sys/consio.h> ioctls.
const FBIOGTYPE: c_ulong = bsd_ior::<FbType>(b'F', 0);
const FBIO_GETLINEWIDTH: c_ulong = bsd_ior::<u32>(b'F', 111);
const FBIO_GETRGBOFFS: c_ulong = bsd_ior::<FbRgbOffs>(b'F', 116);
const KDGETMODE: c_ulong = bsd_ior::<c_int>(b'K', 9);
const KDSETMODE: c_ulong = bsd_iowint(b'K', 10);
const KD_TEXT: c_int = 0;
const KD_GRAPHICS: c_int = 1;

#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
struct FbType {
    fb_type: c_int,
    fb_height: c_int,
    fb_width: c_int,
    fb_depth: c_int,
    fb_cmsize: c_int,
    fb_size: c_int,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct FbRgbOffs {
    red: c_int,
    green: c_int,
    blue: c_int,
}

impl Default for FbRgbOffs {
    fn default() -> Self {
        // Standard 32-bit little-endian XRGB8888 / BGRA8888 byte order: [B, G, R, X].
        Self {
            red: 16,
            green: 8,
            blue: 0,
        }
    }
}

unsafe extern "C" {
    fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    fn mmap(
        addr: *mut c_void,
        length: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: isize,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, length: usize) -> c_int;
}

const MAP_FAILED: *mut c_void = (-1isize) as *mut c_void;

// 12x16 arrow cursor bitmap: '#' = black border, '@' = white fill, '.' = transparent.
const CURSOR_ARROW: [&[u8]; 16] = [
    b"#...........",
    b"##..........",
    b"#@#.........",
    b"#@@#........",
    b"#@@@#.......",
    b"#@@@@#......",
    b"#@@@@@#.....",
    b"#@@@@@@#....",
    b"#@@@@@@@#...",
    b"#@@@@@@@@#..",
    b"#@@@@@#####.",
    b"#@@#@@#.....",
    b"#@#.#@@#....",
    b"##..#@@#....",
    b"#....#@@#...",
    b".....###....",
];

const CURSOR_IBEAM: [&[u8]; 15] = [
    b"#####", b"#@@@#", b"##@##", b".#@#.", b".#@#.", b".#@#.", b".#@#.", b".#@#.", b".#@#.",
    b".#@#.", b".#@#.", b".#@#.", b"##@##", b"#@@@#", b"#####",
];

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(super) struct CursorOverlay {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) shape: CursorShape,
}

impl CursorOverlay {
    fn bitmap(self) -> (&'static [&'static [u8]], i32, i32) {
        match self.shape {
            CursorShape::IBeam => (&CURSOR_IBEAM, 2, 7),
            _ => (&CURSOR_ARROW, 0, 0),
        }
    }

    /// Returns the clamped half-open scanline range `[y0, y1)` overlapped by this cursor.
    pub(super) fn row_range(self, fb_h: usize) -> Option<(usize, usize)> {
        let (rows, _, hot_y) = self.bitmap();
        let start = self.y - hot_y;
        let end = start + rows.len() as i32;
        let fb_h_i32 = fb_h.min(i32::MAX as usize) as i32;
        let y0 = start.clamp(0, fb_h_i32) as usize;
        let y1 = end.clamp(0, fb_h_i32) as usize;
        (y0 < y1).then_some((y0, y1))
    }
}

/// Merges up to two optional half-open scanline ranges into at most two sorted, disjoint ranges.
pub(super) fn merge_dirty_ranges(
    a: Option<(usize, usize)>,
    b: Option<(usize, usize)>,
) -> ([(usize, usize); 2], usize) {
    match (a, b) {
        (None, None) => ([(0, 0); 2], 0),
        (Some(r), None) | (None, Some(r)) => ([r, (0, 0)], 1),
        (Some(r0), Some(r1)) => {
            let (lo, hi) = if r0.0 <= r1.0 { (r0, r1) } else { (r1, r0) };
            if hi.0 <= lo.1 {
                ([(lo.0, lo.1.max(hi.1)), (0, 0)], 1)
            } else {
                ([lo, hi], 2)
            }
        }
    }
}

fn stamp_cursor_row(dst_row_bgra: &mut [u8], fb_w: usize, start_x: i32, bitmap_row: &[u8]) {
    for (rx, &ch) in bitmap_row.iter().enumerate() {
        if ch == b'.' {
            continue;
        }
        let px = start_x + rx as i32;
        if px < 0 || px >= fb_w as i32 {
            continue;
        }
        let off = (px as usize) * 4;
        if off + 4 <= dst_row_bgra.len() {
            let color: [u8; 4] = if ch == b'#' {
                [0x10, 0x10, 0x10, 0xff]
            } else {
                [0xff, 0xff, 0xff, 0xff]
            };
            dst_row_bgra[off..off + 4].copy_from_slice(&color);
        }
    }
}

/// Returns `true` if any FreeBSD bare-metal VT framebuffer device path exists.
pub(crate) fn has_display_device() -> bool {
    if let Some(custom) = std::env::var_os("GEDK_FB_DEVICE").filter(|v| !v.is_empty()) {
        return Path::new(&custom).exists();
    }
    Path::new("/dev/ttyv0").exists() || Path::new("/dev/fb0").exists()
}

pub(super) struct Scanout {
    fd: OwnedFd,
    map: *mut u8,
    map_len: usize,
    restore_kd_text: bool,
    width: u32,
    height: u32,
    stride: usize,
    bpp: u32,
    rgb_offs: FbRgbOffs,
    refresh_rate: f32,
}

impl Scanout {
    pub(super) fn open() -> Result<Self> {
        if let Some(custom) = std::env::var_os("GEDK_FB_DEVICE").filter(|v| !v.is_empty()) {
            let path = custom.to_string_lossy();
            return Self::open_vt_fb(&path);
        }

        let mut errors = Vec::new();
        for path in ["/dev/ttyv0", "/dev/fb0"] {
            if Path::new(path).exists() {
                match Self::open_vt_fb(path) {
                    Ok(s) => return Ok(s),
                    Err(e) => errors.push(format!("{path}: {e}")),
                }
            }
        }
        Err(PlatformError::BackendUnavailable(format!(
            "could not open any FreeBSD VT framebuffer device ({})",
            if errors.is_empty() {
                "no /dev/ttyv0 or /dev/fb0 found".to_string()
            } else {
                errors.join("; ")
            }
        )))
    }

    fn open_vt_fb(path: &str) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(O_CLOEXEC)
            .open(path)
            .map_err(|e| {
                PlatformError::BackendUnavailable(format!("failed to open {path}: {e}"))
            })?;
        let fd: OwnedFd = file.into();

        let mut fbt = FbType::default();
        if unsafe { ioctl(fd.as_raw_fd(), FBIOGTYPE, &mut fbt as *mut FbType) } < 0 {
            return Err(PlatformError::BackendUnavailable(format!(
                "FBIOGTYPE failed on {path}: {}",
                std::io::Error::last_os_error()
            )));
        }
        if fbt.fb_width <= 0 || fbt.fb_height <= 0 || fbt.fb_size <= 0 {
            return Err(PlatformError::BackendUnavailable(format!(
                "invalid framebuffer geometry on {path}: {}x{} depth={} size={}",
                fbt.fb_width, fbt.fb_height, fbt.fb_depth, fbt.fb_size
            )));
        }
        let width = fbt.fb_width as u32;
        let height = fbt.fb_height as u32;
        let bpp = if fbt.fb_depth > 0 {
            fbt.fb_depth as u32
        } else {
            32
        };

        let mut linewidth: u32 = 0;
        let stride = if unsafe { ioctl(fd.as_raw_fd(), FBIO_GETLINEWIDTH, &mut linewidth) } == 0
            && linewidth >= width.saturating_mul((bpp / 8).max(1))
        {
            linewidth as usize
        } else {
            (fbt.fb_size as usize) / (height as usize)
        };

        let mut rgb_offs = FbRgbOffs::default();
        let _ = unsafe { ioctl(fd.as_raw_fd(), FBIO_GETRGBOFFS, &mut rgb_offs) };
        // Guard against drivers returning all-zero offsets.
        if rgb_offs.red == rgb_offs.green && rgb_offs.green == rgb_offs.blue {
            rgb_offs = FbRgbOffs::default();
        }

        let map_len = (fbt.fb_size as usize).max(stride.saturating_mul(height as usize));
        let ptr = unsafe {
            mmap(
                std::ptr::null_mut(),
                map_len,
                PROT_READ | PROT_WRITE,
                MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == MAP_FAILED || ptr.is_null() {
            return Err(PlatformError::BackendUnavailable(format!(
                "mmap({map_len}) failed on {path}: {}",
                std::io::Error::last_os_error()
            )));
        }

        // Switch VT console into graphics mode to suppress kernel text cursor redraws,
        // restoring KD_TEXT on drop. Ignore errors on non-VT framebuffer nodes (/dev/fb0).
        let mut restore_kd_text = false;
        let mut cur_mode: c_int = -1;
        if unsafe { ioctl(fd.as_raw_fd(), KDGETMODE, &mut cur_mode) } == 0
            && cur_mode == KD_TEXT
            && unsafe { ioctl(fd.as_raw_fd(), KDSETMODE, KD_GRAPHICS) } == 0
        {
            restore_kd_text = true;
        }

        Ok(Self {
            fd,
            map: ptr.cast::<u8>(),
            map_len,
            restore_kd_text,
            width,
            height,
            stride,
            bpp,
            rgb_offs,
            refresh_rate: 60.0,
        })
    }

    pub(super) fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub(super) fn refresh_rate(&self) -> f32 {
        self.refresh_rate
    }

    fn mmap_slice_mut(&mut self) -> &mut [u8] {
        // SAFETY: `map` is a valid PROT_READ|PROT_WRITE mapping of `map_len` bytes owned exclusively
        // by `self` until `Drop` calls `munmap`.
        unsafe { std::slice::from_raw_parts_mut(self.map, self.map_len) }
    }

    /// Presents tightly-packed BGRA8 scanlines (either bottom-up or top-down) to scanout,
    /// stamping `cursor` via `row_scratch` without mutating `pixels`.
    ///
    /// When `dirty_ranges` is `None`, all `0..copy_h` scanlines are written. When `Some(ranges)`,
    /// only the clamped scanlines in `ranges` are written, limiting cursor-only updates to the
    /// `<= 32` scanlines overlapped by the previous and new cursor bitmaps.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn present_bgra_rows(
        &mut self,
        src_width: u32,
        src_height: u32,
        pixels: &[u8],
        bottom_up: bool,
        cursor: Option<CursorOverlay>,
        row_scratch: &mut Vec<u8>,
        dirty_ranges: Option<&[(usize, usize)]>,
    ) {
        let copy_w = self.width.min(src_width) as usize;
        let copy_h = self.height.min(src_height) as usize;
        let src_stride = (src_width as usize).saturating_mul(4);
        if copy_w == 0 || copy_h == 0 || pixels.len() < (src_height as usize) * src_stride {
            return;
        }
        let dst_stride = self.stride;
        let fb_width = self.width as usize;
        let bpp = self.bpp;
        let offs = self.rgb_offs;
        let row_bytes = copy_w * 4;

        if dirty_ranges.is_none()
            && !bottom_up
            && cursor.is_none()
            && bpp == 32
            && offs.red == 16
            && offs.green == 8
            && offs.blue == 0
            && src_stride == dst_stride
            && copy_w == fb_width
        {
            let total = copy_h * row_bytes;
            let dst = self.mmap_slice_mut();
            if total <= dst.len() {
                dst[..total].copy_from_slice(&pixels[..total]);
                return;
            }
        }

        let cursor_rows = cursor.map(|c| {
            let (rows, hot_x, hot_y) = c.bitmap();
            (rows, c.x - hot_x, c.y - hot_y)
        });
        if cursor_rows.is_some() && row_scratch.len() < row_bytes {
            row_scratch.resize(row_bytes, 0);
        }

        let native_bgra32 = bpp == 32 && offs.red == 16 && offs.green == 8 && offs.blue == 0;
        let dst = self.mmap_slice_mut();
        let max_dst_rows = if dst_stride > 0 && dst.len() >= row_bytes {
            ((dst.len() - row_bytes) / dst_stride + 1).min(copy_h)
        } else {
            0
        };
        let mut present_range = |r0: usize, r1: usize| {
            let r0 = r0.min(copy_h);
            let r1 = r1.min(copy_h);
            if r0 >= r1 {
                return;
            }
            // Fast path for the common 32-bit BGRA8 framebuffer layout: hoist format checks out
            // of the scanline loop and skip per-row cursor branching outside the cursor band.
            if native_bgra32 {
                let r1_safe = r1.min(max_dst_rows);
                if r0 >= r1_safe {
                    return;
                }
                let (cy0, cy1) = if let Some((rows, _, start_y)) = cursor_rows {
                    let lo = start_y.clamp(r0 as i32, r1_safe as i32) as usize;
                    let hi =
                        (start_y + rows.len() as i32).clamp(lo as i32, r1_safe as i32) as usize;
                    (lo, hi)
                } else {
                    (r1_safe, r1_safe)
                };
                for y in r0..cy0 {
                    let src_y = if bottom_up {
                        src_height as usize - 1 - y
                    } else {
                        y
                    };
                    let src_off = src_y * src_stride;
                    let dst_off = y * dst_stride;
                    dst[dst_off..dst_off + row_bytes]
                        .copy_from_slice(&pixels[src_off..src_off + row_bytes]);
                }
                if let Some((rows, start_x, start_y)) = cursor_rows {
                    for y in cy0..cy1 {
                        let src_y = if bottom_up {
                            src_height as usize - 1 - y
                        } else {
                            y
                        };
                        let src_off = src_y * src_stride;
                        let dst_off = y * dst_stride;
                        row_scratch[..row_bytes]
                            .copy_from_slice(&pixels[src_off..src_off + row_bytes]);
                        let ry = (y as i32 - start_y) as usize;
                        stamp_cursor_row(&mut row_scratch[..row_bytes], copy_w, start_x, rows[ry]);
                        dst[dst_off..dst_off + row_bytes]
                            .copy_from_slice(&row_scratch[..row_bytes]);
                    }
                }
                for y in cy1..r1_safe {
                    let src_y = if bottom_up {
                        src_height as usize - 1 - y
                    } else {
                        y
                    };
                    let src_off = src_y * src_stride;
                    let dst_off = y * dst_stride;
                    dst[dst_off..dst_off + row_bytes]
                        .copy_from_slice(&pixels[src_off..src_off + row_bytes]);
                }
                return;
            }

            for y in r0..r1 {
                let src_y = if bottom_up {
                    src_height as usize - 1 - y
                } else {
                    y
                };
                let src_off = src_y * src_stride;
                let src_row = &pixels[src_off..src_off + row_bytes];
                let effective_row = if let Some((rows, start_x, start_y)) = cursor_rows
                    && (y as i32) >= start_y
                    && (y as i32) < start_y + (rows.len() as i32)
                {
                    let ry = (y as i32 - start_y) as usize;
                    row_scratch[..row_bytes].copy_from_slice(src_row);
                    stamp_cursor_row(&mut row_scratch[..row_bytes], copy_w, start_x, rows[ry]);
                    &row_scratch[..row_bytes]
                } else {
                    src_row
                };
                write_bgra_row(dst, dst_stride, bpp, offs, y, copy_w, effective_row);
            }
        };

        if let Some(ranges) = dirty_ranges {
            for &(r0, r1) in ranges {
                present_range(r0, r1);
            }
        } else {
            present_range(0, copy_h);
        }
    }
}

fn write_bgra_row(
    dst: &mut [u8],
    dst_stride: usize,
    bpp: u32,
    offs: FbRgbOffs,
    y: usize,
    copy_w: usize,
    src_row: &[u8],
) {
    let dst_off = y * dst_stride;
    if bpp == 32 && offs.red == 16 && offs.green == 8 && offs.blue == 0 {
        let row_bytes = copy_w * 4;
        if dst_off + row_bytes <= dst.len() {
            dst[dst_off..dst_off + row_bytes].copy_from_slice(&src_row[..row_bytes]);
        }
    } else if bpp == 32 {
        let row_bytes = copy_w * 4;
        if dst_off + row_bytes > dst.len() {
            return;
        }
        let r_shift = offs.red.clamp(0, 24) as u32;
        let g_shift = offs.green.clamp(0, 24) as u32;
        let b_shift = offs.blue.clamp(0, 24) as u32;
        let dst_row = &mut dst[dst_off..dst_off + row_bytes];
        for x in 0..copy_w {
            let s = x * 4;
            let b = u32::from(src_row[s]);
            let g = u32::from(src_row[s + 1]);
            let r = u32::from(src_row[s + 2]);
            let px = (r << r_shift) | (g << g_shift) | (b << b_shift);
            dst_row[s..s + 4].copy_from_slice(&px.to_le_bytes());
        }
    } else if bpp == 24 {
        let row_bytes = copy_w * 3;
        if dst_off + row_bytes > dst.len() {
            return;
        }
        let dst_row = &mut dst[dst_off..dst_off + row_bytes];
        for x in 0..copy_w {
            let s = x * 4;
            let d = x * 3;
            if offs.red == 0 {
                dst_row[d] = src_row[s + 2];
                dst_row[d + 1] = src_row[s + 1];
                dst_row[d + 2] = src_row[s];
            } else {
                dst_row[d] = src_row[s];
                dst_row[d + 1] = src_row[s + 1];
                dst_row[d + 2] = src_row[s + 2];
            }
        }
    }
}

impl Drop for Scanout {
    fn drop(&mut self) {
        unsafe {
            munmap(self.map.cast::<c_void>(), self.map_len);
            if self.restore_kd_text {
                let _ = ioctl(self.fd.as_raw_fd(), KDSETMODE, KD_TEXT);
            }
        }
    }
}
