//! Native Workbench panel and standalone player.
pub mod app;
mod audio;
mod design;
mod engine;
pub mod node_bus;
mod panel;
use gedk::prelude::*;

pub fn window_options() -> WindowOptions {
    WindowOptions {
        title: format!("{} · {}", design::DEVICE.to_uppercase(), design::NAME),
        width: design::WINDOW_WIDTH,
        height: design::WINDOW_HEIGHT,
        ..Default::default()
    }
}

pub fn create_app(app: &mut App) -> Entity<app::AppView> {
    app.set_theme_family(ThemeFamily::Workbench);
    let _ = app.load_bundled_fonts();
    app.new_entity(app::AppView::new)
}

#[cfg(test)]
mod integration {
    use crate::{create_app, design::*};
    use gedk::testing::TestApp;

    #[test]
    fn panel_edits_reach_audio_and_survive_reflow() {
        let mut ui = TestApp::open_window(WINDOW_WIDTH as f32, WINDOW_HEIGHT as f32, create_app);
        let start = ui.read_root().clip.clone();
        let control = match DEVICE {
            "spool" => "Echo",
            "voicing" => "Spread",
            _ => "Drums",
        };
        assert!(ui.click_by_name(control), "{NAME} missing {control}");
        let edited = ui.read_root().clip.clone();
        assert!(
            start.as_slice() != edited.as_slice(),
            "{NAME} {control} did not change audio"
        );
        assert!(ui.click_by_name("Live height"));
        assert!(ui.find_by_name("Play").is_some());
        assert!(ui.click_by_name("Plugin"));
        assert!(ui.read_root().clip.as_slice() == edited.as_slice());
        ui.press_key("z", Default::default());
        assert!(ui.read_root().clip.as_slice() == start.as_slice());
    }

    #[test]
    fn drag_across_a_dial_or_fader_changes_the_loop() {
        let mut ui = TestApp::open_window(WINDOW_WIDTH as f32, WINDOW_HEIGHT as f32, create_app);
        let Some(cell) = STANDARD.iter().find(|c| {
            matches!(c.0, "knob" | "slide" | "fader") && matches!(c.1, "mix" | "voice1" | "bass")
        }) else {
            // Button-only decks still have keyboard control.
            let before = ui.read_root().clip.clone();
            ui.press_key("2", Default::default());
            assert!(before.as_slice() != ui.read_root().clip.as_slice());
            return;
        };
        let before = ui.read_root().clip.clone();
        let (x, y) = (cell.2 + cell.4 / 2., cell.3 + cell.5 / 2.);
        let (end_x, end_y) = if cell.0 == "slide" {
            (x + 15., y)
        } else {
            (x, y - 16.)
        };
        ui.press_mouse_at(x, y);
        ui.move_mouse(end_x, end_y);
        ui.release_mouse_at(end_x, end_y);
        assert!(
            before.as_slice() != ui.read_root().clip.as_slice(),
            "{NAME} {} drag",
            cell.1
        );
    }
}
