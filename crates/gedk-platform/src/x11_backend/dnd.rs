//! Pure-Rust X11 Xdnd v5 drag-and-drop receiver (`text/uri-list` -> `PlatformEvent::FilesDropped`).

use super::Atoms;
use crate::{PlatformEvent, WindowId};
use std::path::PathBuf;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, CLIENT_MESSAGE_EVENT, ClientMessageEvent, ConnectionExt as _, EventMask, PropMode,
    SelectionNotifyEvent, Window,
};
use x11rb::wrapper::ConnectionExt as _;

pub(super) struct DndState {
    source: Window,
    target_xwin: Window,
    target_id: WindowId,
    has_uri_list: bool,
    position: Option<(f32, f32)>,
}

impl Default for DndState {
    fn default() -> Self {
        Self {
            source: x11rb::NONE,
            target_xwin: x11rb::NONE,
            target_id: WindowId::PRIMARY,
            has_uri_list: false,
            position: None,
        }
    }
}

impl DndState {
    pub fn advertise<C: Connection>(conn: &C, atoms: &Atoms, xwin: Window) {
        let _ = conn.change_property32(
            PropMode::REPLACE,
            xwin,
            atoms.XdndAware,
            AtomEnum::ATOM,
            &[5],
        );
    }

    pub fn handle_client_message<C: Connection>(
        &mut self,
        conn: &C,
        atoms: &Atoms,
        msg: &ClientMessageEvent,
        window_id: WindowId,
        root: Window,
        scale: f32,
    ) -> bool {
        let data = msg.data.as_data32();
        if msg.type_ == atoms.XdndEnter {
            self.source = data[0];
            self.target_xwin = msg.window;
            self.target_id = window_id;
            self.position = None;
            let more_than_three = (data[1] & 1) != 0;
            let mut types = vec![data[2], data[3], data[4]];
            if more_than_three
                && let Ok(cookie) = conn.get_property(
                    false,
                    self.source,
                    atoms.XdndTypeList,
                    AtomEnum::ATOM,
                    0,
                    256,
                )
                && let Ok(reply) = cookie.reply()
                && let Some(iter) = reply.value32()
            {
                types.extend(iter);
            }
            self.has_uri_list = types.contains(&atoms.TEXT_URI_LIST);
            return true;
        }
        if msg.type_ == atoms.XdndPosition {
            let source = data[0];
            let root_x = ((data[2] >> 16) & 0xFFFF) as i16;
            let root_y = (data[2] & 0xFFFF) as i16;
            if let Ok(cookie) = conn.translate_coordinates(root, msg.window, root_x, root_y)
                && let Ok(reply) = cookie.reply()
            {
                self.position = Some((
                    f32::from(reply.dst_x) / scale,
                    f32::from(reply.dst_y) / scale,
                ));
            }
            let (flags, action) = if self.has_uri_list {
                (1u32, atoms.XdndActionCopy)
            } else {
                (0u32, x11rb::NONE)
            };
            let status = ClientMessageEvent {
                response_type: CLIENT_MESSAGE_EVENT,
                format: 32,
                sequence: 0,
                window: source,
                type_: atoms.XdndStatus,
                data: [msg.window, flags, 0, 0, action].into(),
            };
            let _ = conn.send_event(false, source, EventMask::NO_EVENT, status);
            let _ = conn.flush();
            return true;
        }
        if msg.type_ == atoms.XdndLeave {
            *self = Self::default();
            return true;
        }
        if msg.type_ == atoms.XdndDrop {
            let source = data[0];
            let timestamp = data[2];
            if self.has_uri_list {
                let _ = conn.convert_selection(
                    msg.window,
                    atoms.XdndSelection,
                    atoms.TEXT_URI_LIST,
                    atoms.XdndSelection,
                    timestamp,
                );
                let _ = conn.flush();
            } else {
                self.send_finished(conn, atoms, source, msg.window, false);
                *self = Self::default();
            }
            return true;
        }
        false
    }

    pub fn handle_selection_notify<C: Connection>(
        &mut self,
        conn: &C,
        atoms: &Atoms,
        sn: &SelectionNotifyEvent,
    ) -> Option<PlatformEvent> {
        if sn.selection != atoms.XdndSelection {
            return None;
        }
        let source = self.source;
        let xwin = sn.requestor;
        let window_id = self.target_id;
        let position = self.position;

        let mut paths = Vec::new();
        if sn.property != x11rb::NONE
            && let Ok(cookie) =
                conn.get_property(true, xwin, sn.property, AtomEnum::ANY, 0, u32::MAX / 4)
            && let Ok(reply) = cookie.reply()
        {
            let text = String::from_utf8_lossy(&reply.value);
            paths = parse_uri_list(&text);
        }
        let accepted = !paths.is_empty();
        self.send_finished(conn, atoms, source, xwin, accepted);
        *self = Self::default();

        accepted.then_some(PlatformEvent::FilesDropped {
            window_id,
            paths,
            position,
        })
    }

    fn send_finished<C: Connection>(
        &self,
        conn: &C,
        atoms: &Atoms,
        source: Window,
        target: Window,
        accepted: bool,
    ) {
        if source == x11rb::NONE {
            return;
        }
        let msg = ClientMessageEvent {
            response_type: CLIENT_MESSAGE_EVENT,
            format: 32,
            sequence: 0,
            window: source,
            type_: atoms.XdndFinished,
            data: [
                target,
                u32::from(accepted),
                if accepted {
                    atoms.XdndActionCopy
                } else {
                    x11rb::NONE
                },
                0,
                0,
            ]
            .into(),
        };
        let _ = conn.send_event(false, source, EventMask::NO_EVENT, msg);
        let _ = conn.flush();
    }
}

fn parse_uri_list(text: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let rest = line
            .strip_prefix("file://localhost")
            .or_else(|| line.strip_prefix("file://"));
        let Some(encoded) = rest else {
            continue;
        };
        if let Some(decoded) = percent_decode(encoded) {
            out.push(PathBuf::from(decoded));
        }
    }
    out
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
