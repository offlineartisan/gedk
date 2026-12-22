use super::*;
use crate::prelude::*;
use std::ptr;

struct View {
    state: HostState,
    edits: Edits,
    focus: FocusHandle,
}
impl HostView for View {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            state: HostState::default(),
            edits: Edits::default(),
            focus: cx.focus_handle().tab_index(0),
        }
    }
    fn state(&mut self) -> &mut HostState {
        &mut self.state
    }
    fn edits_mut(&mut self) -> &mut Edits {
        &mut self.edits
    }
    fn edits(&self) -> &Edits {
        &self.edits
    }
}
impl Render for View {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(rgb(0x123456))
            .text_color(white())
            .child(
                div()
                    .id("control")
                    .flex_shrink_0()
                    .a11y_role(AccessibilityRole::Button)
                    .a11y_name("Counter")
                    .w(px(64.0))
                    .h(px(48.0))
                    .track_focus(&self.focus)
                    .on_click(cx.listener(|this, _, _, _| {
                        if !this.state.driven("Value") {
                            this.edits
                                .push("Value", f64::from(this.state.get("Value")) + 1.0);
                        }
                    })),
            )
            .child("System font")
    }
}
fn request() -> CookRequest {
    CookRequest {
        size: size_of::<CookRequest>() as u32,
        width: 128,
        height: 96,
        scale: 1.0,
        seconds: 0.0,
        names: ptr::null(),
        values: ptr::null(),
        channels: 0,
        driven: ptr::null(),
        events: ptr::null(),
        event_count: 0,
        edit_ack: 0,
    }
}
fn event(kind: u32, code: u32, pressed: u32) -> InputEvent {
    InputEvent {
        kind,
        code,
        pressed,
        x: 16.0,
        y: 16.0,
        ..Default::default()
    }
}
#[test]
fn abi_layout_matches_native_header() {
    assert_eq!(size_of::<InputEvent>(), 56);
    assert_eq!(size_of::<CookStats>(), 40);
    assert_eq!(size_of::<CookRequest>(), 80);
    assert_eq!(size_of::<Module>(), 40);
    assert_eq!(size_of::<PanelApi>(), 80);
    assert_eq!(size_of::<EngineApi>(), 64);
    assert_eq!(std::mem::offset_of!(CookRequest, names), 24);
    assert_eq!(std::mem::offset_of!(PanelApi, create), 16);
}
#[test]
fn panel_abi_caches_dispatches_focus_dpi_and_instances() {
    let api = PanelApi::of::<View>();
    let a = api.create.unwrap()();
    let b = api.create.unwrap()();
    assert!(!a.is_null() && !b.is_null());
    let mut r = request();
    let mut stats = CookStats::default();
    // SAFETY: these fixtures own every instance and the complete buffers through each callback.
    unsafe {
        assert_eq!(api.cook.unwrap()(a, &r, &mut stats), 1);
        assert_eq!(stats.redrawn, 1);
        let mut pixels = vec![0; 128 * 96 * 4];
        assert_eq!(api.copy.unwrap()(a, pixels.as_mut_ptr(), pixels.len()), 1);
        assert_eq!(&pixels[..4], &[0x56, 0x34, 0x12, 255]);
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| *p != [0x56, 0x34, 0x12, 255]),
            "system font paints text"
        );
        assert_eq!(api.cook.unwrap()(a, &r, &mut stats), 1);
        assert_eq!((stats.redrawn, stats.wants_cook), (0, 0));
        let events = [event(3, 0, 1), event(1, 1, 1), event(1, 1, 0)];
        r.events = events.as_ptr();
        r.event_count = events.len();
        assert_eq!(api.cook.unwrap()(a, &r, &mut stats), 1);
        assert_eq!(stats.edit_serial, 1);
        let (mut serial, mut value, mut name) = (0, 0.0, [0; 64]);
        assert_eq!(
            api.edit.unwrap()(a, 0, &mut serial, &mut value, name.as_mut_ptr(), name.len()),
            1
        );
        assert_eq!((serial, value), (1, 1.0));
        assert_eq!(text(name.as_ptr()), "Value");
        let mut space = event(2, 0, 1);
        space.key[..5].copy_from_slice(b"Space");
        let mut release = space;
        release.pressed = 0;
        let keys = [space, release];
        r.events = keys.as_ptr();
        r.event_count = keys.len();
        assert_eq!(api.cook.unwrap()(a, &r, &mut stats), 1);
        assert_eq!(stats.edit_serial, 2);
        // The host moved focus to another pane: the control lets go of the keyboard.
        let away = [event(3, 0, 0), space, release];
        r.events = away.as_ptr();
        r.event_count = away.len();
        assert_eq!(api.cook.unwrap()(a, &r, &mut stats), 1);
        assert_eq!(stats.edit_serial, 2);
        // Focus came back without a click: the same control takes the keyboard again.
        let back = [event(3, 0, 1), space, release];
        r.events = back.as_ptr();
        r.event_count = back.len();
        assert_eq!(api.cook.unwrap()(a, &r, &mut stats), 1);
        assert_eq!(stats.edit_serial, 3);
        r.driven = c"Value".as_ptr();
        assert_eq!(api.cook.unwrap()(a, &r, &mut stats), 1);
        assert_eq!(stats.edit_serial, 3);
        r = request();
        r.width = 256;
        r.height = 192;
        r.scale = 2.0;
        assert_eq!(api.cook.unwrap()(a, &r, &mut stats), 1);
        assert_eq!(stats.redrawn, 1);
        assert_eq!(api.copy.unwrap()(a, pixels.as_mut_ptr(), pixels.len()), 0);
        let mut buf = [0u8; 8192];
        let inspect = super::panel::gedk_panel_inspect_v1;
        let n = inspect(a, 16., 16., buf.as_mut_ptr(), buf.len());
        let json = std::str::from_utf8(&buf[..n]).unwrap();
        assert!(json.contains(r#""role":"Button""#), "{json}");
        assert!(json.contains(r#""name":"Counter""#));
        assert!(json.contains(r#""bounds":[0,0,64,48]"#), "{json}");
        assert_eq!(inspect(a, 16., 16., buf.as_mut_ptr(), 4), 0);
        let tree = super::panel::gedk_panel_a11y_v1;
        let n = tree(a, buf.as_mut_ptr(), buf.len());
        let json = std::str::from_utf8(&buf[..n]).unwrap();
        assert!(json.starts_with('[') && json.ends_with(']'), "{json}");
        assert!(json.contains(r#""role":"Button""#), "{json}");
        assert!(json.contains(r#""name":"Counter""#), "{json}");
        assert!(json.contains(r#""clickable":true"#), "{json}");
        assert!(json.contains(r#""focused":true"#), "focus follows the click: {json}");
        assert_eq!(tree(a, buf.as_mut_ptr(), 8), 0, "a short buffer gets nothing");
        assert_eq!(tree(ptr::null(), buf.as_mut_ptr(), buf.len()), 0);
        assert_eq!(inspect(b, 16., 16., buf.as_mut_ptr(), buf.len()), 0);
        assert_eq!(api.cook.unwrap()(b, &request(), &mut stats), 1);
        assert_eq!(stats.edit_serial, 0);
        r.scale = f32::NAN;
        assert_eq!(api.cook.unwrap()(a, &r, &mut stats), 0);
        r = request();
        r.size = 0;
        assert_eq!(api.cook.unwrap()(a, &r, &mut stats), 0);
        r = request();
        r.channels = 1;
        assert_eq!(api.cook.unwrap()(a, &r, &mut stats), 0);
        r = request();
        r.event_count = MAX_EVENTS + 1;
        assert_eq!(api.cook.unwrap()(a, &r, &mut stats), 0);
        api.free.unwrap()(a);
        api.free.unwrap()(b);
        let c = api.create.unwrap()();
        assert!(!c.is_null());
        api.free.unwrap()(c);
    }
}
#[derive(Default)]
struct Panics;
impl Engine for Panics {
    fn cook(&mut self, _: &HostState, _: f32, _: f64) -> Result<Vec<EngineChannel>, String> {
        panic!("fixture");
    }
}
#[test]
fn engine_panics_are_contained_and_nulls_rejected() {
    let api = EngineApi::of::<Panics>();
    let p = api.create.unwrap()();
    let mut channels = [Channel::default(); 1];
    let mut count = 0;
    // SAFETY: complete owned fixture buffers and exclusive instance for each callback.
    unsafe {
        assert_eq!(
            api.cook.unwrap()(p, &request(), 0.0, channels.as_mut_ptr(), 1, &mut count),
            0
        );
        let mut message = [0; 64];
        assert_eq!(
            api.error.unwrap()(p, message.as_mut_ptr(), message.len()),
            1
        );
        assert_eq!(text(message.as_ptr()), "engine panicked");
        assert_eq!(api.restore.unwrap()(p, ptr::null(), 1), 0);
        assert_eq!(
            api.cook.unwrap()(
                ptr::null_mut(),
                &request(),
                0.0,
                channels.as_mut_ptr(),
                1,
                &mut count
            ),
            0
        );
        api.free.unwrap()(p);
    }
}
#[test]
fn state_and_edits_preserve_host_authority() {
    let mut state = HostState::default();
    assert!(state.update([("Gain", 0.5)].into_iter(), "Gain"));
    assert!(!state.update([("Gain", 0.5)].into_iter(), "Gain"));
    assert!(state.driven("Gain"));
    assert_eq!(state.get("Gain"), 0.5);
    let mut edits = Edits::default();
    edits.push("Gain", 0.7);
    edits.push("Gain", 0.8);
    assert_eq!(edits.iter().count(), 2);
    edits.acknowledge(1);
    assert_eq!(edits.iter().count(), 1);
    assert_eq!(edits.serial(), 2);
    edits.push("Gain", f64::NAN);
    assert_eq!(edits.serial(), 2);
    assert!(
        InputEvent {
            kind: 99,
            ..Default::default()
        }
        .platform()
        .is_none()
    );
}

#[derive(Default)]
struct BadOutput;
impl Engine for BadOutput {
    fn cook(&mut self, _: &HostState, _: f32, _: f64) -> Result<Vec<EngineChannel>, String> {
        Ok(vec![EngineChannel {
            name: "bad\0name".into(),
            value: f32::NAN,
        }])
    }
}
#[test]
fn invalid_engine_output_has_a_diagnostic() {
    let api = EngineApi::of::<BadOutput>();
    let p = api.create.unwrap()();
    let mut channels = [Channel::default(); 1];
    let mut count = 0;
    let mut message = [0; 128];
    // SAFETY: owned instance and complete exclusive fixture buffers throughout each callback.
    unsafe {
        assert_eq!(
            api.cook.unwrap()(p, &request(), 0.0, channels.as_mut_ptr(), 1, &mut count),
            0
        );
        assert_eq!(
            api.error.unwrap()(p, message.as_mut_ptr(), message.len()),
            1
        );
        assert_eq!(
            text(message.as_ptr()),
            "invalid engine channel name or non-finite value"
        );
        api.free.unwrap()(p);
    }
}

/// Focuses its control on the first render, as a step-based form does.
struct EagerView {
    inner: View,
    focused_once: bool,
}
impl HostView for EagerView {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            inner: View {
                state: HostState::default(),
                edits: Edits::default(),
                focus: cx.focus_handle().tab_index(0),
            },
            focused_once: false,
        }
    }
    fn state(&mut self) -> &mut HostState {
        &mut self.inner.state
    }
    fn edits_mut(&mut self) -> &mut Edits {
        &mut self.inner.edits
    }
    fn edits(&self) -> &Edits {
        &self.inner.edits
    }
}
impl Render for EagerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !std::mem::replace(&mut self.focused_once, true) {
            self.inner.focus.focus(window, cx.app_mut());
        }
        let focus = self.inner.focus.clone();
        div().size_full().child(
            div()
                .id("control")
                .w(px(64.0))
                .h(px(48.0))
                .track_focus(&focus)
                .on_click(cx.listener(|this, _, _, _| {
                    let next = f64::from(this.inner.state.get("Value")) + 1.0;
                    this.inner.edits.push("Value", next);
                })),
        )
    }
}

#[test]
fn panel_holds_focus_a_view_takes_while_another_pane_has_it() {
    let api = PanelApi::of::<EagerView>();
    let p = api.create.unwrap()();
    let mut r = request();
    let mut stats = CookStats::default();
    let mut space = event(2, 0, 1);
    space.key[..5].copy_from_slice(b"Space");
    let mut release = space;
    release.pressed = 0;
    // SAFETY: this fixture owns the instance and every buffer through each callback.
    unsafe {
        let away = [event(3, 0, 0), space, release];
        r.events = away.as_ptr();
        r.event_count = away.len();
        assert_eq!(api.cook.unwrap()(p, &r, &mut stats), 1);
        r.events = away[1..].as_ptr();
        r.event_count = 2;
        assert_eq!(api.cook.unwrap()(p, &r, &mut stats), 1);
        assert_eq!(stats.edit_serial, 0, "an unfocused pane ignores the keyboard");
        let back = [event(3, 0, 1), space, release];
        r.events = back.as_ptr();
        r.event_count = back.len();
        assert_eq!(api.cook.unwrap()(p, &r, &mut stats), 1);
        assert_eq!(stats.edit_serial, 1, "the control the view chose takes the keyboard");
        api.free.unwrap()(p);
    }
}
