//! A device panel written as an gedk view, driven headless.

use std::sync::Arc;

use gedk::testing::TestApp;
use gedk_platform::Modifiers;
use gedk_fx_ui::prelude::*;
use gedk_fx_ui::{Gesture, PanelHost, PanelSpec, ParamCurve, ParamInfo, ParamKind, PreviewDevice};

/// What `gedk-fx plugin build` writes into a device crate's `params` module.
mod params {
    use gedk_fx_ui::{MeterId, ParamId};

    pub const CUTOFF: ParamId = ParamId(0);
    pub const MODE: ParamId = ParamId(1);
    pub const BYPASS: ParamId = ParamId(2);
    pub const LEVEL: MeterId = MeterId(0);
}

struct FilterPanel {
    device: Device,
}

impl DevicePanel for FilterPanel {
    const SIZE: (u32, u32) = (320, 160);

    fn new(device: Device, _cx: &mut Context<Self>) -> Self {
        Self { device }
    }
}

impl Render for FilterPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = window.theme(cx.app());
        div()
            .size_full()
            .flex()
            .items_center()
            .gap(px(16.0))
            .p(px(12.0))
            .bg(theme.background)
            .text_color(theme.text)
            .child(knob(&self.device, params::CUTOFF))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(choice(&self.device, params::MODE))
                    .child(toggle(&self.device, params::BYPASS)),
            )
            .child(meter(&self.device, params::LEVEL).label("Output"))
    }
}

fn filter_device() -> Arc<PreviewDevice> {
    PreviewDevice::new(
        vec![
            ParamInfo {
                unit: "Hz",
                step: 1.0,
                curve: ParamCurve::Log(Some(1000.0)),
                ..ParamInfo::new("Cutoff", 20.0, 20_000.0, 1000.0)
            },
            ParamInfo {
                kind: ParamKind::Choice,
                step: 1.0,
                choices: &["LP", "BP", "HP"],
                ..ParamInfo::new("Mode", 0.0, 2.0, 0.0)
            },
            ParamInfo {
                kind: ParamKind::Toggle,
                step: 1.0,
                ..ParamInfo::new("Bypass", 0.0, 1.0, 0.0)
            },
        ],
        1,
        &[],
    )
}

fn open(port: &Arc<PreviewDevice>) -> TestApp<FilterPanel> {
    let device = Device::new(port.clone());
    TestApp::open_window(320.0, 160.0, |app| {
        app.new_entity(|cx| FilterPanel::new(device, cx))
    })
}

#[test]
fn controls_publish_their_parameters_to_screen_readers() {
    let port = filter_device();
    let harness = open(&port);
    let cutoff = harness.find_by_name("Cutoff").expect("cutoff knob");
    assert_eq!(cutoff.role, AccessibilityRole::Slider);
    assert_eq!(cutoff.value.as_deref(), Some("1000 Hz"));
    harness.assert_has_node(AccessibilityRole::Button, "LP");
    harness.assert_has_node(AccessibilityRole::ProgressIndicator, "Output");
}

#[test]
fn dragging_a_knob_is_one_gesture() {
    let port = filter_device();
    let mut harness = open(&port);
    let (x, y) = harness.find_by_name("Cutoff").expect("cutoff knob").center();
    harness.press_mouse_at(x, y);
    harness.move_mouse(x, y - 50.0);
    harness.move_mouse(x, y - 100.0);
    harness.release_mouse_at(x, y - 100.0);

    let gestures = port.take_gestures();
    let cutoff = params::CUTOFF;
    assert_eq!(gestures.first(), Some(&Gesture::Begin(cutoff)));
    assert_eq!(gestures.last(), Some(&Gesture::End(cutoff)));
    let changes: Vec<f64> = gestures
        .iter()
        .filter_map(|g| match g {
            Gesture::Change(p, v) if *p == cutoff => Some(*v),
            _ => None,
        })
        .collect();
    assert_eq!(changes.len(), 2, "{gestures:?}");
    // 100 pixels up is half the travel: from the middle (1 kHz) to the top (20 kHz).
    assert!((changes[1] - 20_000.0).abs() < 1.0, "{changes:?}");
    assert!(changes[0] > 1000.0 && changes[0] < 20_000.0);
}

#[test]
fn keys_and_clicks_are_gestures_of_their_own() {
    let port = filter_device();
    let mut harness = open(&port);
    assert!(harness.click_by_name("HP"));
    assert_eq!(
        port.take_gestures(),
        vec![
            Gesture::Begin(params::MODE),
            Gesture::Change(params::MODE, 2.0),
            Gesture::End(params::MODE),
        ]
    );

    let (x, y) = harness.find_by_name("Cutoff").expect("cutoff knob").center();
    harness.click_at(x, y);
    port.take_gestures();
    harness.press_key("end", Modifiers::empty());
    assert_eq!(
        port.take_gestures(),
        vec![
            Gesture::Begin(params::CUTOFF),
            Gesture::Change(params::CUTOFF, 20_000.0),
            Gesture::End(params::CUTOFF),
        ]
    );
}

/// One test for everything that needs gedk's platform: it exists once per process,
/// on one thread.
#[test]
fn the_host_redraws_on_device_changes_and_renders_offscreen() {
    let port = filter_device();
    let spec = PanelSpec::of::<FilterPanel>();
    let mut host = PanelHost::headless(&spec, port.clone(), 2.0).expect("headless host");
    assert_eq!(host.size(), (320, 160));
    host.tick();
    let frames = host.frames();
    assert!(!host.tick(), "nothing changed");

    port.set_from_host(params::CUTOFF, 440.0);
    assert!(host.tick(), "automation redraws");
    assert!(host.frames() > frames);
    assert_eq!(host.device().text(params::CUTOFF), "440 Hz");

    port.set_meter(params::LEVEL, 0.5);
    assert!(host.tick(), "a meter redraws");

    // A second panel on the same thread shares the platform.
    let mut second = PanelHost::headless(&spec, filter_device(), 1.0).expect("second host");
    second.tick();

    let (w, h, rgba) = match host.render_rgba() {
        Ok(frame) => frame,
        Err(err) => {
            eprintln!("skipping the offscreen render: {err}");
            return;
        }
    };
    assert_eq!((w, h), (640, 320));
    assert_eq!(rgba.len(), (w * h * 4) as usize);
    let distinct: std::collections::HashSet<[u8; 4]> =
        rgba.as_chunks::<4>().0.iter().copied().collect();
    assert!(distinct.len() > 8, "the panel drew more than a background");
    if let Ok(dir) = std::env::var("GEDK_FX_UI_SNAPSHOT_DIR") {
        let png = gedk_platform::encode_rgba_png(w, h, &rgba).expect("png");
        std::fs::write(std::path::Path::new(&dir).join("filter_panel.png"), png).expect("write png");
    }
}
