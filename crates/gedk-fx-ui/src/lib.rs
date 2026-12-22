//! Device panels for gedk, and reusable audio UI building blocks, built on vendored
//! `gedk` (`MIT OR Apache-2.0`).
//!
//! A device's panel is an gedk view written in Rust: a type that implements
//! [`DevicePanel`] and `Render`, kept next to the device's entry as `<entry>.panel.rs`.
//! `gedk-fx plugin build` compiles it into the plug-in, with a `params` module of
//! [`ParamId`], [`MeterId`] and [`DisplayId`] constants for the device's declarations.
//! Panels import everything they need from [`prelude`].

pub use gedk;
pub use gedk_platform;

pub mod controls;
pub mod device;
pub mod panel;
pub mod viewport;
pub mod widgets;

pub use device::{
    Device, DevicePort, DisplayId, Gesture, MeterId, ParamCurve, ParamId, ParamInfo, ParamKind,
    PreviewDevice,
};
pub use panel::{DevicePanel, PANEL_FONT, PanelHost, PanelRoot, PanelSpec};

/// Everything a device panel uses: the gedk prelude, the device types and the
/// parameter controls.
pub mod prelude {
    pub use crate::controls::{
        Choice, Fader, Knob, Meter, Scope, choice, fader, knob, meter, scope, toggle, value_text,
    };
    pub use crate::device::{Device, DisplayId, MeterId, ParamId};
    pub use crate::panel::DevicePanel;
    pub use gedk::prelude::*;
}

pub use viewport::{CanvasTransform, Viewport2D, viewport_container};
pub use widgets::{
    AudioSwitch, Fader, JackLedState, JackSocket, KnobDragState, LevelMeter, Oscilloscope,
    PortDirection, RotaryKnob, begin_knob_capture, end_knob_capture,
};

#[cfg(test)]
mod tests {
    use super::*;
    use gedk::prelude::*;
    use gedk::testing::TestApp;

    #[test]
    fn canvas_transform_round_trips_and_zooms_around_anchor() {
        let mut t = CanvasTransform::default();
        t.pan_by(40.0, -20.0);
        let anchor = point(px(200.0), px(150.0));
        let world_before = t.screen_to_world(anchor);
        t.zoom_at(anchor, 2.0);
        let world_after = t.screen_to_world(anchor);
        assert!((world_before.x.0 - world_after.x.0).abs() < 1e-4);
        assert!((world_before.y.0 - world_after.y.0).abs() < 1e-4);
        let screen_back = t.world_to_screen(world_after);
        assert!((screen_back.x.0 - anchor.x.0).abs() < 1e-4);
        assert!((screen_back.y.0 - anchor.y.0).abs() < 1e-4);
    }

    struct AudioControlsDemo {
        knob_val: f64,
        fader_val: f64,
        switch_on: bool,
        knob_focus: FocusHandle,
        jack_focus: FocusHandle,
    }

    impl Render for AudioControlsDemo {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let vp = Viewport2D::new();
            let scope_wave: Vec<f32> = (0..64)
                .map(|i| ((i as f32 / 64.0) * std::f32::consts::TAU).sin() * 5.0)
                .collect();
            viewport_container("audio-vp", rgb(0x11151d), vp, rgba(0x2a344440)).child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .p(px(12.0))
                    .child(
                        RotaryKnob::new("cutoff", "Cutoff", self.knob_val, 20.0, 20_000.0)
                            .unit("Hz")
                            .build_element(Some(&self.knob_focus)),
                    )
                    .child(
                        JackSocket::new("v-oct", "V/Oct", PortDirection::Input)
                            .kind_hint("1v_oct")
                            .led(JackLedState {
                                green: 0.8,
                                red: 0.0,
                                blue: 0.0,
                                channels: 1,
                            })
                            .build_element(Some(&self.jack_focus)),
                    )
                    .child(Fader::new("level", "Level", self.fader_val, 0.0, 1.0).build_element(None))
                    .child(AudioSwitch::toggle("bypass", "Bypass", self.switch_on).build_element(None))
                    .child(
                        div()
                            .w(px(120.0))
                            .h(px(64.0))
                            .child(Oscilloscope::new("scope", scope_wave).build_element()),
                    )
                    .child(LevelMeter::new("out-meter", "Output", 0.65, 0.82).build_element()),
            )
        }
    }

    #[test]
    fn audio_controls_expose_accesskit_roles_and_paint_scene() {
        let harness = TestApp::open_window(480.0, 240.0, |cx| {
            cx.new_entity(|cx| AudioControlsDemo {
                knob_val: 1000.0,
                fader_val: 0.75,
                switch_on: true,
                knob_focus: cx.focus_handle().tab_index(0),
                jack_focus: cx.focus_handle().tab_index(1),
            })
        });
        let cutoff = harness.find_by_name("Cutoff").expect("Cutoff slider node");
        assert_eq!(cutoff.role, AccessibilityRole::Slider);
        assert_eq!(cutoff.numeric_value, Some((1000.0, 20.0, 20_000.0, 199.8)));

        let jack = harness
            .find_by_name("V/Oct (1v_oct input)")
            .expect("Jack button node");
        assert_eq!(jack.role, AccessibilityRole::Button);

        let fader = harness.find_by_name("Level").expect("Level fader node");
        assert_eq!(fader.role, AccessibilityRole::Slider);

        let sw = harness.find_by_name("Bypass").expect("Bypass switch node");
        assert_eq!(sw.role, AccessibilityRole::CheckButton);
        assert_eq!(sw.checked, Some(true));

        let meter = harness.find_by_name("Output").expect("Output meter node");
        assert_eq!(meter.role, AccessibilityRole::ProgressIndicator);

        assert!(
            harness.find_by_name("Oscilloscope").is_some(),
            "Oscilloscope accessibility node present"
        );
    }
}
