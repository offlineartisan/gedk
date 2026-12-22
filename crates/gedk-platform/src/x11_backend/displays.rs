//! Pure-Rust X11 multi-monitor discovery via RandR, `_NET_WORKAREA`, `Xft.dpi`, and `GDK_SCALE`.

use crate::{DisplayId, DisplayInfo, Rect, Result};
use x11rb::connection::Connection;
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _, Window};
use x11rb::resource_manager;

pub(super) fn detect_scale_and_dpi<C: Connection>(conn: &C, screen_num: usize) -> (f32, i32) {
    // 1. Check `Xft.dpi` from X11 RESOURCE_MANAGER (standard Linux desktop DPI setting).
    let xft_dpi = resource_manager::new_from_default(conn)
        .ok()
        .and_then(|db| db.get_value::<f32>("Xft.dpi", "Xft.dpi").ok().flatten())
        .filter(|dpi| dpi.is_finite() && *dpi >= 48.0 && *dpi <= 960.0);

    // 2. Check `GDK_SCALE` environment override if present.
    let gdk_scale = std::env::var("GDK_SCALE")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|s| s.is_finite() && *s >= 1.0 && *s <= 8.0);

    let dpi = xft_dpi.map(|d| d.round() as i32).unwrap_or_else(|| {
        let screen = &conn.setup().roots[screen_num];
        if screen.width_in_millimeters > 0 {
            ((f64::from(screen.width_in_pixels) * 25.4) / f64::from(screen.width_in_millimeters))
                .round() as i32
        } else {
            96
        }
    });
    let dpi = dpi.clamp(48, 960);

    let scale = if let Some(s) = gdk_scale {
        s
    } else if let Some(d) = xft_dpi {
        (d / 96.0).max(1.0)
    } else {
        1.0
    };
    (scale, dpi)
}

pub(super) fn query_displays<C: Connection>(
    conn: &C,
    screen_num: usize,
    net_workarea: Atom,
) -> Result<Vec<DisplayInfo>> {
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let (global_scale, global_dpi) = detect_scale_and_dpi(conn, screen_num);
    let workarea = query_workarea(conn, root, net_workarea);

    let mut out = Vec::new();
    if let Ok(res_cookie) = conn.randr_get_screen_resources_current(root)
        && let Ok(res) = res_cookie.reply()
    {
        let primary_output = conn
            .randr_get_output_primary(root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.output)
            .unwrap_or(0);

        for output in &res.outputs {
            let Ok(info_cookie) = conn.randr_get_output_info(*output, res.config_timestamp) else {
                continue;
            };
            let Ok(info) = info_cookie.reply() else {
                continue;
            };
            if info.connection != randr::Connection::CONNECTED || info.crtc == 0 {
                continue;
            }
            let Ok(crtc_cookie) = conn.randr_get_crtc_info(info.crtc, res.config_timestamp) else {
                continue;
            };
            let Ok(crtc) = crtc_cookie.reply() else {
                continue;
            };
            if crtc.width == 0 || crtc.height == 0 {
                continue;
            }

            let refresh_rate = res
                .modes
                .iter()
                .find(|m| m.id == crtc.mode)
                .map(|m| {
                    let denom = f64::from(m.htotal) * f64::from(m.vtotal);
                    if denom > 0.0 {
                        (f64::from(m.dot_clock) / denom) as f32
                    } else {
                        60.0
                    }
                })
                .unwrap_or(60.0);

            let phys_dpi = if info.mm_width > 0 {
                ((f64::from(crtc.width) * 25.4) / f64::from(info.mm_width)).round() as i32
            } else {
                global_dpi
            };
            let dpi = if global_scale > 1.01 {
                global_dpi
            } else {
                phys_dpi.clamp(48, 960)
            };

            let bounds = Rect::new(
                f32::from(crtc.x),
                f32::from(crtc.y),
                f32::from(crtc.width),
                f32::from(crtc.height),
            );
            let usable_bounds = workarea
                .and_then(|wa| intersect_rects(bounds, wa))
                .unwrap_or(bounds);

            let index = out.len() as i32;
            out.push(DisplayInfo {
                id: DisplayId(index),
                is_primary: *output == primary_output,
                bounds,
                usable_bounds,
                dpi,
                scale: global_scale,
                refresh_rate,
            });
        }
    }

    if out.is_empty() {
        let bounds = Rect::new(
            0.0,
            0.0,
            f32::from(screen.width_in_pixels.max(1)),
            f32::from(screen.height_in_pixels.max(1)),
        );
        let usable_bounds = workarea
            .and_then(|wa| intersect_rects(bounds, wa))
            .unwrap_or(bounds);
        out.push(DisplayInfo {
            id: DisplayId(0),
            is_primary: true,
            bounds,
            usable_bounds,
            dpi: global_dpi,
            scale: global_scale,
            refresh_rate: 60.0,
        });
    } else if !out.iter().any(|d| d.is_primary) {
        out[0].is_primary = true;
    }

    Ok(out)
}

pub(super) fn display_for_point(displays: &[DisplayInfo], x: f32, y: f32) -> DisplayId {
    if let Some(d) = displays.iter().find(|d| d.bounds.contains(x, y)) {
        return d.id;
    }
    displays
        .iter()
        .min_by(|a, b| {
            let dist = |r: Rect| {
                let cx = r.x + r.width * 0.5;
                let cy = r.y + r.height * 0.5;
                (cx - x).hypot(cy - y)
            };
            dist(a.bounds).total_cmp(&dist(b.bounds))
        })
        .map(|d| d.id)
        .unwrap_or(DisplayId(0))
}

fn query_workarea<C: Connection>(conn: &C, root: Window, net_workarea: Atom) -> Option<Rect> {
    let reply = conn
        .get_property(false, root, net_workarea, AtomEnum::CARDINAL, 0, 4)
        .ok()?
        .reply()
        .ok()?;
    let mut vals = reply.value32()?;
    let x = vals.next()? as i32;
    let y = vals.next()? as i32;
    let w = vals.next()?;
    let h = vals.next()?;
    if w == 0 || h == 0 {
        return None;
    }
    Some(Rect::new(x as f32, y as f32, w as f32, h as f32))
}

fn intersect_rects(a: Rect, b: Rect) -> Option<Rect> {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    if x1 > x0 && y1 > y0 {
        Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
    } else {
        None
    }
}
