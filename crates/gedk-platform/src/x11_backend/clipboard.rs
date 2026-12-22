//! Pure-Rust X11 ICCCM clipboard (`CLIPBOARD` and `PRIMARY`) with `TARGETS`, `UTF8_STRING`,
//! `STRING`, and `INCR` support.

use super::Atoms;
use crate::{PlatformError, Result};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, PropMode, Property,
    SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, SelectionRequestEvent, Window,
};
use x11rb::wrapper::ConnectionExt as _;

const INCR_CHUNK_SIZE: usize = 65_536;

struct OutgoingIncr {
    requestor: Window,
    property: Atom,
    target: Atom,
    data: Vec<u8>,
    offset: usize,
}

pub(super) struct Clipboard {
    owner_window: Window,
    clipboard_text: Option<String>,
    primary_text: Option<String>,
    outgoing_incr: HashMap<(Window, Atom), OutgoingIncr>,
}

impl Clipboard {
    pub fn new(owner_window: Window) -> Self {
        Self {
            owner_window,
            clipboard_text: None,
            primary_text: None,
            outgoing_incr: HashMap::new(),
        }
    }

    pub fn set<C: Connection>(
        &mut self,
        conn: &C,
        atoms: &Atoms,
        primary: bool,
        text: &str,
    ) -> Result<()> {
        let selection = if primary {
            self.primary_text = Some(text.to_string());
            atoms.PRIMARY
        } else {
            self.clipboard_text = Some(text.to_string());
            atoms.CLIPBOARD
        };
        conn.set_selection_owner(self.owner_window, selection, x11rb::CURRENT_TIME)
            .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?;
        let _ = conn.flush();
        Ok(())
    }

    pub fn has_clipboard<C: Connection>(&self, conn: &C, atoms: &Atoms) -> bool {
        if let Some(text) = &self.clipboard_text {
            return !text.is_empty();
        }
        conn.get_selection_owner(atoms.CLIPBOARD)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.owner != x11rb::NONE)
    }

    pub fn get<C: Connection>(
        &mut self,
        conn: &C,
        atoms: &Atoms,
        primary: bool,
        deferred_events: &mut VecDeque<XEvent>,
    ) -> Result<String> {
        if primary {
            if let Some(text) = &self.primary_text {
                return Ok(text.clone());
            }
        } else if let Some(text) = &self.clipboard_text {
            return Ok(text.clone());
        }

        let selection = if primary {
            atoms.PRIMARY
        } else {
            atoms.CLIPBOARD
        };
        let owner = conn
            .get_selection_owner(selection)
            .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?
            .reply()
            .map_err(|e| PlatformError::BackendUnavailable(e.to_string()))?
            .owner;
        if owner == x11rb::NONE {
            return Ok(String::new());
        }

        // Try UTF8_STRING first, then fall back to STRING (ISO-8859-1).
        for target in [atoms.UTF8_STRING, u32::from(AtomEnum::STRING)] {
            if let Some(bytes) =
                self.request_selection(conn, atoms, selection, target, deferred_events)
            {
                return Ok(if target == atoms.UTF8_STRING {
                    String::from_utf8_lossy(&bytes).into_owned()
                } else {
                    bytes.into_iter().map(char::from).collect()
                });
            }
        }
        Ok(String::new())
    }

    fn request_selection<C: Connection>(
        &mut self,
        conn: &C,
        atoms: &Atoms,
        selection: Atom,
        target: Atom,
        deferred_events: &mut VecDeque<XEvent>,
    ) -> Option<Vec<u8>> {
        let prop = atoms.OKIT_SELECTION_DATA;
        let _ = conn.delete_property(self.owner_window, prop);
        conn.convert_selection(
            self.owner_window,
            selection,
            target,
            prop,
            x11rb::CURRENT_TIME,
        )
        .ok()?;
        let _ = conn.flush();

        let deadline = Instant::now() + Duration::from_secs(1);
        let mut incr_mode = false;
        let mut incr_buf = Vec::new();

        while Instant::now() < deadline {
            let ev = match conn.poll_for_event().ok()? {
                Some(ev) => ev,
                None => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
            };
            match ev {
                XEvent::SelectionNotify(sn)
                    if sn.requestor == self.owner_window && sn.selection == selection =>
                {
                    if sn.property == x11rb::NONE {
                        return None;
                    }
                    let reply = conn
                        .get_property(
                            true,
                            self.owner_window,
                            sn.property,
                            AtomEnum::ANY,
                            0,
                            u32::MAX / 4,
                        )
                        .ok()?
                        .reply()
                        .ok()?;
                    if reply.type_ == atoms.INCR {
                        incr_mode = true;
                        continue;
                    }
                    return Some(reply.value);
                }
                XEvent::PropertyNotify(pn)
                    if incr_mode
                        && pn.window == self.owner_window
                        && pn.atom == prop
                        && pn.state == Property::NEW_VALUE =>
                {
                    let reply = conn
                        .get_property(
                            true,
                            self.owner_window,
                            prop,
                            AtomEnum::ANY,
                            0,
                            u32::MAX / 4,
                        )
                        .ok()?
                        .reply()
                        .ok()?;
                    if reply.value.is_empty() {
                        return Some(incr_buf);
                    }
                    incr_buf.extend_from_slice(&reply.value);
                }
                XEvent::SelectionRequest(req) => {
                    self.handle_selection_request(conn, atoms, &req);
                }
                other => deferred_events.push_back(other),
            }
        }
        None
    }

    pub fn handle_selection_clear(&mut self, atoms: &Atoms, selection: Atom) {
        if selection == atoms.CLIPBOARD {
            self.clipboard_text = None;
        } else if selection == atoms.PRIMARY {
            self.primary_text = None;
        }
    }

    pub fn handle_selection_request<C: Connection>(
        &mut self,
        conn: &C,
        atoms: &Atoms,
        req: &SelectionRequestEvent,
    ) {
        let property = if req.property == x11rb::NONE {
            req.target
        } else {
            req.property
        };
        let owned = if req.selection == atoms.CLIPBOARD {
            self.clipboard_text.as_deref()
        } else if req.selection == atoms.PRIMARY {
            self.primary_text.as_deref()
        } else {
            None
        };

        let mut reply_property = x11rb::NONE;
        if let Some(text) = owned {
            if req.target == atoms.TARGETS {
                let targets = [
                    atoms.TARGETS,
                    atoms.UTF8_STRING,
                    atoms.TEXT,
                    u32::from(AtomEnum::STRING),
                ];
                if conn
                    .change_property32(
                        PropMode::REPLACE,
                        req.requestor,
                        property,
                        AtomEnum::ATOM,
                        &targets,
                    )
                    .is_ok()
                {
                    reply_property = property;
                }
            } else if req.target == atoms.UTF8_STRING
                || req.target == atoms.TEXT
                || req.target == u32::from(AtomEnum::STRING)
            {
                let data: Vec<u8> = if req.target == u32::from(AtomEnum::STRING) {
                    text.chars()
                        .map(|c| if (c as u32) <= 0xFF { c as u8 } else { b'?' })
                        .collect()
                } else {
                    text.as_bytes().to_vec()
                };
                if data.len() > INCR_CHUNK_SIZE {
                    let _ = conn.change_window_attributes(
                        req.requestor,
                        &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
                    );
                    if conn
                        .change_property32(
                            PropMode::REPLACE,
                            req.requestor,
                            property,
                            atoms.INCR,
                            &[data.len() as u32],
                        )
                        .is_ok()
                    {
                        self.outgoing_incr.insert(
                            (req.requestor, property),
                            OutgoingIncr {
                                requestor: req.requestor,
                                property,
                                target: req.target,
                                data,
                                offset: 0,
                            },
                        );
                        reply_property = property;
                    }
                } else if conn
                    .change_property8(
                        PropMode::REPLACE,
                        req.requestor,
                        property,
                        req.target,
                        &data,
                    )
                    .is_ok()
                {
                    reply_property = property;
                }
            }
        }

        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: req.time,
            requestor: req.requestor,
            selection: req.selection,
            target: req.target,
            property: reply_property,
        };
        let _ = conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify);
        let _ = conn.flush();
    }

    pub fn handle_property_deleted<C: Connection>(&mut self, conn: &C, window: Window, atom: Atom) {
        let key = (window, atom);
        let Some(incr) = self.outgoing_incr.get_mut(&key) else {
            return;
        };
        if incr.offset >= incr.data.len() {
            let _ = conn.change_property8(
                PropMode::REPLACE,
                incr.requestor,
                incr.property,
                incr.target,
                &[],
            );
            let _ = conn.flush();
            self.outgoing_incr.remove(&key);
            return;
        }
        let end = (incr.offset + INCR_CHUNK_SIZE).min(incr.data.len());
        let chunk = &incr.data[incr.offset..end];
        let _ = conn.change_property8(
            PropMode::REPLACE,
            incr.requestor,
            incr.property,
            incr.target,
            chunk,
        );
        let _ = conn.flush();
        incr.offset = end;
    }
}
