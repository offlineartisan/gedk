//! Pure-Rust XIM protocol client (`xim` + `x11rb`) with `crate::xkb::Compose` fallback and
//! positive XIM commit classification matching `x11_xim_classification`.

use crate::xkb::{Compose, ComposeStatus};
use crate::{PlatformEvent, Rect, WindowId};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use x11rb::protocol::Event as XEvent;
use x11rb::protocol::xproto::{KeyPressEvent, Window};
use x11rb::rust_connection::RustConnection;
use xim::x11rb::X11rbClient;
use xim::{
    AttributeName, Client, ClientError, ClientHandler, Feedback, ForwardEventFlag, InputStyle,
    Point, PreeditDrawStatus,
};

const X_LOOKUP_CHARS: i32 = 2;

/// Pure-Rust XIM positive-commit classifier matching `DisplayServerX11::okit_is_positive_xim_commit`.
///
/// Synthesized XIM commits carry `keycode == 0`; otherwise `XLookupChars` is only classified as
/// `ImeCommit` while a composition is actively open (so a filtered preedit cancellation followed
/// by a normal printable key produces `TextInput`, never a spurious `ImeCommit`).
pub(crate) fn is_positive_xim_commit(
    keycode: u32,
    lookup_status: i32,
    composition_active: bool,
) -> bool {
    if keycode == 0 {
        return true;
    }
    lookup_status == X_LOOKUP_CHARS && composition_active
}

/// Pure-Rust equivalent of `okit_test_x11_xim_classify_sequence`.
pub(crate) fn classify_sequence(
    preedit_start: bool,
    preedit_done: bool,
    keycode: u32,
    lookup_status: i32,
) -> bool {
    let mut composition_active = false;
    if preedit_start {
        composition_active = true;
    }
    if preedit_done {
        composition_active = false;
    }
    is_positive_xim_commit(keycode, lookup_status, composition_active)
}

pub(super) enum XimOutput {
    Event(PlatformEvent),
    ForwardedKey(KeyPressEvent),
}

struct IcState {
    window_id: WindowId,
    ic_id: Option<u16>,
    active: bool,
    focused: bool,
    composition_active: bool,
    preedit: String,
    caret: i32,
    spot: (i16, i16),
}

struct HandlerState {
    im_id: Option<u16>,
    pending_create: VecDeque<Window>,
    ics: HashMap<Window, IcState>,
    ic_to_xwin: HashMap<u16, Window>,
    outputs: Vec<XimOutput>,
    connected: bool,
}

impl HandlerState {
    fn new() -> Self {
        Self {
            im_id: None,
            pending_create: VecDeque::new(),
            ics: HashMap::new(),
            ic_to_xwin: HashMap::new(),
            outputs: Vec::new(),
            connected: false,
        }
    }
}

struct XimHandler {
    state: HandlerState,
    awaiting_ic_reply: VecDeque<Window>,
    locale: String,
}

impl XimHandler {
    fn send_next_create_ic(&mut self, client: &mut X11rbClient<Rc<RustConnection>>) {
        let Some(im_id) = self.state.im_id else {
            return;
        };
        while let Some(xwin) = self.state.pending_create.pop_front() {
            let Some(ic) = self.state.ics.get(&xwin) else {
                continue;
            };
            if ic.ic_id.is_some() {
                continue;
            }
            let style = InputStyle::PREEDIT_CALLBACKS | InputStyle::STATUS_NOTHING;
            let attrs = client
                .build_ic_attributes()
                .push(AttributeName::InputStyle, style)
                .push(AttributeName::ClientWindow, xwin)
                .push(AttributeName::FocusWindow, xwin)
                .nested_list(AttributeName::PreeditAttributes, |b| {
                    b.push(
                        AttributeName::SpotLocation,
                        Point {
                            x: ic.spot.0,
                            y: ic.spot.1,
                        },
                    );
                })
                .build();
            if client.create_ic(im_id, attrs).is_ok() {
                self.awaiting_ic_reply.push_back(xwin);
            }
        }
    }
}

impl ClientHandler<X11rbClient<Rc<RustConnection>>> for XimHandler {
    fn handle_connect(
        &mut self,
        client: &mut X11rbClient<Rc<RustConnection>>,
    ) -> Result<(), ClientError> {
        self.state.connected = true;
        client.open(&self.locale)
    }

    fn handle_disconnect(&mut self) {
        self.state.connected = false;
        self.state.im_id = None;
        self.state.ic_to_xwin.clear();
        for ic in self.state.ics.values_mut() {
            ic.ic_id = None;
            if ic.composition_active {
                ic.composition_active = false;
                ic.preedit.clear();
                ic.caret = 0;
                self.state
                    .outputs
                    .push(XimOutput::Event(PlatformEvent::ImePreedit {
                        window_id: ic.window_id,
                        text: String::new(),
                        cursor_start: 0,
                        cursor_end: 0,
                    }));
            }
        }
    }

    fn handle_open(
        &mut self,
        client: &mut X11rbClient<Rc<RustConnection>>,
        input_method_id: u16,
    ) -> Result<(), ClientError> {
        self.state.im_id = Some(input_method_id);
        let _ = client.get_im_values(input_method_id, &[AttributeName::QueryInputStyle]);
        self.send_next_create_ic(client);
        Ok(())
    }

    fn handle_create_ic(
        &mut self,
        client: &mut X11rbClient<Rc<RustConnection>>,
        input_method_id: u16,
        input_context_id: u16,
    ) -> Result<(), ClientError> {
        let Some(xwin) = self.awaiting_ic_reply.pop_front() else {
            return Ok(());
        };
        if let Some(ic) = self.state.ics.get_mut(&xwin) {
            ic.ic_id = Some(input_context_id);
            self.state.ic_to_xwin.insert(input_context_id, xwin);
            if ic.active && ic.focused {
                let _ = client.set_focus(input_method_id, input_context_id);
            }
        } else {
            let _ = client.destroy_ic(input_method_id, input_context_id);
        }
        Ok(())
    }

    fn handle_commit(
        &mut self,
        _client: &mut X11rbClient<Rc<RustConnection>>,
        _input_method_id: u16,
        input_context_id: u16,
        text: &str,
    ) -> Result<(), ClientError> {
        let Some(&xwin) = self.state.ic_to_xwin.get(&input_context_id) else {
            return Ok(());
        };
        let Some(ic) = self.state.ics.get_mut(&xwin) else {
            return Ok(());
        };
        if !text.is_empty() {
            if ic.composition_active {
                ic.composition_active = false;
                ic.preedit.clear();
                ic.caret = 0;
                self.state
                    .outputs
                    .push(XimOutput::Event(PlatformEvent::ImePreedit {
                        window_id: ic.window_id,
                        text: String::new(),
                        cursor_start: 0,
                        cursor_end: 0,
                    }));
            }
            self.state
                .outputs
                .push(XimOutput::Event(PlatformEvent::ImeCommit {
                    window_id: ic.window_id,
                    text: text.to_string(),
                }));
        }
        Ok(())
    }

    fn handle_forward_event(
        &mut self,
        _client: &mut X11rbClient<Rc<RustConnection>>,
        _input_method_id: u16,
        _input_context_id: u16,
        _flag: ForwardEventFlag,
        xev: KeyPressEvent,
    ) -> Result<(), ClientError> {
        self.state.outputs.push(XimOutput::ForwardedKey(xev));
        Ok(())
    }

    fn handle_preedit_start(
        &mut self,
        _client: &mut X11rbClient<Rc<RustConnection>>,
        _input_method_id: u16,
        input_context_id: u16,
    ) -> Result<(), ClientError> {
        let Some(&xwin) = self.state.ic_to_xwin.get(&input_context_id) else {
            return Ok(());
        };
        if let Some(ic) = self.state.ics.get_mut(&xwin) {
            ic.composition_active = true;
            ic.preedit.clear();
            ic.caret = 0;
        }
        Ok(())
    }

    fn handle_preedit_draw(
        &mut self,
        _client: &mut X11rbClient<Rc<RustConnection>>,
        _input_method_id: u16,
        input_context_id: u16,
        caret: i32,
        chg_first: i32,
        chg_len: i32,
        status: PreeditDrawStatus,
        preedit_string: &str,
        _feedbacks: Vec<Feedback>,
    ) -> Result<(), ClientError> {
        let Some(&xwin) = self.state.ic_to_xwin.get(&input_context_id) else {
            return Ok(());
        };
        let Some(ic) = self.state.ics.get_mut(&xwin) else {
            return Ok(());
        };
        ic.composition_active = true;
        if !status.contains(PreeditDrawStatus::NO_STRING) {
            let mut chars: Vec<char> = ic.preedit.chars().collect();
            let start = (chg_first.max(0) as usize).min(chars.len());
            let end = start
                .saturating_add(chg_len.max(0) as usize)
                .min(chars.len());
            chars.splice(start..end, preedit_string.chars());
            ic.preedit = chars.into_iter().collect();
        }
        let total = ic.preedit.chars().count() as i32;
        ic.caret = caret.clamp(0, total);
        self.state
            .outputs
            .push(XimOutput::Event(PlatformEvent::ImePreedit {
                window_id: ic.window_id,
                text: ic.preedit.clone(),
                cursor_start: ic.caret,
                cursor_end: ic.caret,
            }));
        Ok(())
    }

    fn handle_preedit_done(
        &mut self,
        _client: &mut X11rbClient<Rc<RustConnection>>,
        _input_method_id: u16,
        input_context_id: u16,
    ) -> Result<(), ClientError> {
        let Some(&xwin) = self.state.ic_to_xwin.get(&input_context_id) else {
            return Ok(());
        };
        if let Some(ic) = self.state.ics.get_mut(&xwin)
            && (ic.composition_active || !ic.preedit.is_empty())
        {
            ic.composition_active = false;
            ic.preedit.clear();
            ic.caret = 0;
            self.state
                .outputs
                .push(XimOutput::Event(PlatformEvent::ImePreedit {
                    window_id: ic.window_id,
                    text: String::new(),
                    cursor_start: 0,
                    cursor_end: 0,
                }));
        }
        Ok(())
    }
}

pub(super) struct XimEngine {
    client: Option<X11rbClient<Rc<RustConnection>>>,
    handler: XimHandler,
    compose: Option<Compose>,
}

impl XimEngine {
    pub fn new(conn: Rc<RustConnection>, screen_num: usize) -> Self {
        let locale = Compose::locale_from_env();
        let compose = Compose::new(&locale)
            .or_else(|_| Compose::new("en_US.UTF-8"))
            .or_else(|_| Compose::new("C"))
            .ok();
        let xmodifiers = std::env::var("XMODIFIERS").ok();
        let skip_xim = xmodifiers
            .as_deref()
            .is_some_and(|v| v == "@im=none" || v == "@im=local");
        let client = if skip_xim {
            None
        } else {
            X11rbClient::init(conn, screen_num, None).ok()
        };
        Self {
            client,
            handler: XimHandler {
                state: HandlerState::new(),
                awaiting_ic_reply: VecDeque::new(),
                locale,
            },
            compose,
        }
    }

    pub fn register_window(&mut self, window_id: WindowId, xwin: Window) {
        self.handler.state.ics.insert(
            xwin,
            IcState {
                window_id,
                ic_id: None,
                active: false,
                focused: false,
                composition_active: false,
                preedit: String::new(),
                caret: 0,
                spot: (0, 0),
            },
        );
        self.handler.state.pending_create.push_back(xwin);
        if let Some(client) = &mut self.client {
            self.handler.send_next_create_ic(client);
        }
    }

    pub fn unregister_window(&mut self, xwin: Window) {
        self.handler.state.pending_create.retain(|&w| w != xwin);
        if let Some(ic) = self.handler.state.ics.remove(&xwin)
            && let Some(ic_id) = ic.ic_id
        {
            self.handler.state.ic_to_xwin.remove(&ic_id);
            if let (Some(client), Some(im_id)) = (&mut self.client, self.handler.state.im_id) {
                let _ = client.destroy_ic(im_id, ic_id);
            }
        }
    }

    pub fn set_active(&mut self, xwin: Window, active: bool) {
        let Some(ic) = self.handler.state.ics.get_mut(&xwin) else {
            return;
        };
        let was_active = ic.active;
        ic.active = active;
        if !active && (ic.composition_active || !ic.preedit.is_empty()) {
            ic.composition_active = false;
            ic.preedit.clear();
            ic.caret = 0;
            self.handler
                .state
                .outputs
                .push(XimOutput::Event(PlatformEvent::ImePreedit {
                    window_id: ic.window_id,
                    text: String::new(),
                    cursor_start: 0,
                    cursor_end: 0,
                }));
        }
        if !active && let Some(compose) = &mut self.compose {
            compose.reset();
        }
        if was_active != active
            && let (Some(client), Some(im_id), Some(ic_id)) =
                (&mut self.client, self.handler.state.im_id, ic.ic_id)
        {
            if active && ic.focused {
                let _ = client.set_focus(im_id, ic_id);
            } else if !active {
                let _ = client.unset_focus(im_id, ic_id);
            }
        }
    }

    pub fn set_focus(&mut self, xwin: Window, focused: bool) {
        let Some(ic) = self.handler.state.ics.get_mut(&xwin) else {
            return;
        };
        ic.focused = focused;
        if !focused {
            if ic.composition_active || !ic.preedit.is_empty() {
                ic.composition_active = false;
                ic.preedit.clear();
                ic.caret = 0;
                self.handler
                    .state
                    .outputs
                    .push(XimOutput::Event(PlatformEvent::ImePreedit {
                        window_id: ic.window_id,
                        text: String::new(),
                        cursor_start: 0,
                        cursor_end: 0,
                    }));
            }
            if let Some(compose) = &mut self.compose {
                compose.reset();
            }
        }
        if let (Some(client), Some(im_id), Some(ic_id)) =
            (&mut self.client, self.handler.state.im_id, ic.ic_id)
        {
            if focused && ic.active {
                let _ = client.set_focus(im_id, ic_id);
            } else if !focused {
                let _ = client.unset_focus(im_id, ic_id);
            }
        }
    }

    pub fn set_spot_rect(&mut self, xwin: Window, rect: Rect, scale: f32) {
        let Some(ic) = self.handler.state.ics.get_mut(&xwin) else {
            return;
        };
        let sx = (rect.x * scale)
            .round()
            .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        let sy = ((rect.y + rect.height) * scale)
            .round()
            .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        ic.spot = (sx, sy);
        if let (Some(client), Some(im_id), Some(ic_id)) =
            (&mut self.client, self.handler.state.im_id, ic.ic_id)
        {
            let attrs = client
                .build_ic_attributes()
                .nested_list(AttributeName::PreeditAttributes, |b| {
                    b.push(AttributeName::SpotLocation, Point { x: sx, y: sy });
                })
                .build();
            let _ = client.set_ic_values(im_id, ic_id, attrs);
        }
    }

    /// Filter X11 protocol events owned by the XIM transport. Returns `true` when consumed.
    pub fn filter_x11_event(&mut self, event: &XEvent) -> bool {
        let Some(client) = &mut self.client else {
            return false;
        };
        match client.filter_event(event, &mut self.handler) {
            Ok(consumed) => consumed,
            Err(_) => {
                // XIM server disconnected or returned a protocol error; degrade cleanly to Compose.
                self.client = None;
                self.handler.handle_disconnect();
                false
            }
        }
    }

    /// Try to forward a raw X11 KeyPress/KeyRelease to XIM when active for this window.
    /// Returns `true` if XIM accepted the event for async processing.
    pub fn try_forward_key(&mut self, xev: &KeyPressEvent) -> bool {
        let Some(ic) = self.handler.state.ics.get(&xev.event) else {
            return false;
        };
        if !ic.active {
            return false;
        }
        let (Some(client), Some(im_id), Some(ic_id)) =
            (&mut self.client, self.handler.state.im_id, ic.ic_id)
        else {
            return false;
        };
        client
            .forward_event(im_id, ic_id, ForwardEventFlag::empty(), xev)
            .is_ok()
    }

    /// Feeds a keysym into the pure-Rust XKB Compose engine when XIM is not active.
    pub fn feed_compose(&mut self, keysym: u32) -> ComposeOutcome {
        let Some(compose) = &mut self.compose else {
            return ComposeOutcome::PassThrough;
        };
        compose.feed(keysym);
        match compose.status() {
            ComposeStatus::Nothing => ComposeOutcome::PassThrough,
            ComposeStatus::Composing => ComposeOutcome::Consumed,
            ComposeStatus::Cancelled => ComposeOutcome::Consumed,
            ComposeStatus::Composed => {
                let text = compose.text().to_string();
                compose.reset();
                if text.is_empty() {
                    ComposeOutcome::PassThrough
                } else {
                    ComposeOutcome::Composed(text)
                }
            }
        }
    }

    pub fn take_outputs(&mut self) -> Vec<XimOutput> {
        std::mem::take(&mut self.handler.state.outputs)
    }

    pub fn shutdown(&mut self) {
        if let Some(mut client) = self.client.take() {
            if let Some(im_id) = self.handler.state.im_id.take() {
                for ic_id in self.handler.state.ic_to_xwin.keys().copied() {
                    let _ = client.destroy_ic(im_id, ic_id);
                }
                let _ = client.close(im_id);
            }
            let _ = client.disconnect();
        }
    }
}

pub(super) enum ComposeOutcome {
    PassThrough,
    Consumed,
    Composed(String),
}
