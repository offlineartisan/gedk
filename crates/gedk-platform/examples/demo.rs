use std::collections::HashSet;
use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use gedk_platform::testing::{NotoFont, find_noto_font, require_noto_font};
use gedk_platform::{
    AccessibilityActionData, AccessibilityActionKind, AccessibilityElementId, AccessibilityMode,
    AccessibilityRole, Backend, Event, FontId, POINTER_BUTTON_LEFT, PlatformApp, PlatformConfig,
    PlatformError, Rect, Result, ShapedText, TextDirection, TextEngine, WindowConfig,
    WindowFlags, WindowId,
};
use gedk_renderer::Renderer2D;

const GL_RENDERER: u32 = 0x1F01;
const GL_VERSION: u32 = 0x1F02;

struct CliArgs {
    backend: Backend,
    accessibility: AccessibilityMode,
    smoke_frames: Option<u32>,
    dump_frame: Option<PathBuf>,
    dump_popup_frame: Option<PathBuf>,
    state_file: Option<PathBuf>,
}

fn parse_args() -> std::result::Result<CliArgs, String> {
    let mut args = env::args().skip(1);
    let mut backend = Backend::Auto;
    let mut accessibility = AccessibilityMode::Auto;
    let mut smoke_frames = None;
    let mut dump_frame = None;
    let mut dump_popup_frame = None;
    let mut state_file = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--backend" => {
                let val = args.next().ok_or("missing value for --backend")?;
                backend = match val.as_str() {
                    "auto" => Backend::Auto,
                    "wayland" => Backend::Wayland,
                    "x11" => Backend::X11,
                    "freebsd" | "framebuffer" | "fb" => Backend::FreeBsd,
                    "macos" => Backend::MacOS,
                    "windows" => Backend::Windows,
                    "headless" => Backend::Headless,
                    other => return Err(format!("unknown --backend value: {other}")),
                };
            }
            "--accessibility" => {
                let val = args.next().ok_or("missing value for --accessibility")?;
                accessibility = match val.as_str() {
                    "auto" => AccessibilityMode::Auto,
                    "always" => AccessibilityMode::Always,
                    "disabled" => AccessibilityMode::Disabled,
                    other => return Err(format!("unknown --accessibility value: {other}")),
                };
            }
            "--smoke-frames" => {
                let val = args.next().ok_or("missing value for --smoke-frames")?;
                smoke_frames = Some(
                    val.parse::<u32>()
                        .map_err(|_| format!("invalid --smoke-frames value: {val}"))?,
                );
            }
            "--dump-frame" => {
                let val = args.next().ok_or("missing value for --dump-frame")?;
                dump_frame = Some(PathBuf::from(val));
            }
            "--dump-popup-frame" => {
                let val = args.next().ok_or("missing value for --dump-popup-frame")?;
                dump_popup_frame = Some(PathBuf::from(val));
            }
            "--state-file" => {
                let val = args.next().ok_or("missing value for --state-file")?;
                state_file = Some(PathBuf::from(val));
            }
            other => return Err(format!("unknown flag: {other}")),
        }
    }

    Ok(CliArgs {
        backend,
        accessibility,
        smoke_frames,
        dump_frame,
        dump_popup_frame,
        state_file,
    })
}

struct DemoFonts {
    latin: FontId,
    arabic: Option<FontId>,
    hebrew: Option<FontId>,
}

impl DemoFonts {
    fn load(text: &mut TextEngine) -> Result<Self> {
        let latin_path = require_noto_font(NotoFont::Latin)?;
        let latin = text.load_font_file(&latin_path)?;
        let arabic = match find_noto_font(NotoFont::Arabic)? {
            Some(path) => Some(text.load_font_file(&path)?),
            None => None,
        };
        let hebrew = match find_noto_font(NotoFont::Hebrew)? {
            Some(path) => Some(text.load_font_file(&path)?),
            None => None,
        };
        Ok(Self {
            latin,
            arabic,
            hebrew,
        })
    }

    fn shape_mixed(&self, text: &TextEngine, content: &str, font_size: u32) -> Result<ShapedText> {
        let mut shaped = text.create_shaped_text(TextDirection::Auto)?;
        // Split runs by script so Arabic/Hebrew use their Noto fonts when present.
        let mut cur_start = 0usize;
        let mut cur_script = 0u8; // 0=latin, 1=arabic, 2=hebrew
        let flush = |shaped: &mut ShapedText, slice: &str, script: u8| -> Result<()> {
            if slice.is_empty() {
                return Ok(());
            }
            let (font, lang) = match script {
                1 => (self.arabic.unwrap_or(self.latin), Some("ar")),
                2 => (self.hebrew.unwrap_or(self.latin), Some("he")),
                _ => (self.latin, Some("en")),
            };
            shaped.add_string(slice, font, font_size, lang, Some("liga=1"))
        };

        for (idx, ch) in content.char_indices() {
            let script = match ch as u32 {
                0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF => 1,
                0x0590..=0x05FF => 2,
                _ => 0,
            };
            if idx == 0 {
                cur_script = script;
            } else if script != cur_script {
                flush(&mut shaped, &content[cur_start..idx], cur_script)?;
                cur_start = idx;
                cur_script = script;
            }
        }
        flush(&mut shaped, &content[cur_start..], cur_script)?;
        shaped.shape()?;
        Ok(shaped)
    }
}

struct DemoUiState {
    click_count: u32,
    slider_value: f64,
    text_value: String,
    ime_preedit: String,
    selection_start: i32,
    selection_end: i32,
    button_rect: Rect,
    slider_rect: Rect,
    text_rect: Rect,
    popup_anchor_rect: Rect,
    button_id: Option<AccessibilityElementId>,
    slider_id: Option<AccessibilityElementId>,
    text_id: Option<AccessibilityElementId>,
    text_line_id: Option<AccessibilityElementId>,
    popup_label_id: Option<AccessibilityElementId>,
}

impl DemoUiState {
    fn new() -> Self {
        Self {
            click_count: 0,
            slider_value: 45.0,
            text_value: "Hello fi مرحبا שלום".to_string(),
            ime_preedit: String::new(),
            selection_start: 0,
            selection_end: 5,
            button_rect: Rect::new(32.0, 40.0, 220.0, 48.0),
            slider_rect: Rect::new(32.0, 112.0, 320.0, 36.0),
            text_rect: Rect::new(32.0, 176.0, 460.0, 52.0),
            popup_anchor_rect: Rect::new(32.0, 248.0, 220.0, 36.0),
            button_id: None,
            slider_id: None,
            text_id: None,
            text_line_id: None,
            popup_label_id: None,
        }
    }

    fn write_state_file(&self, path: &Option<PathBuf>) {
        if let Some(p) = path {
            let body = format!(
                "click_count={}\nslider_value={:.1}\ntext_value={}\nselection={},{}\n",
                self.click_count,
                self.slider_value,
                self.text_value,
                self.selection_start,
                self.selection_end
            );
            let _ = std::fs::write(p, body);
        }
    }

    fn init_accessibility(
        &mut self,
        app: &mut PlatformApp,
        popup_id: WindowId,
        shaped_text: &ShapedText,
    ) -> Result<()> {
        if !app.is_accessibility_supported() {
            return Ok(());
        }

        // Primary window tree
        {
            let mut tree = app.accessibility_tree(WindowId::PRIMARY);
            let root = tree.root()?;
            tree.set_name(root, "gedk-platform Demo")?;
            tree.set_bounds(root, Rect::new(0.0, 0.0, 640.0, 420.0))?;

            let btn = tree.create_sub_element(root, AccessibilityRole::Button, None)?;
            tree.set_name(btn, &format!("Increment Counter ({})", self.click_count))?;
            tree.set_description(btn, "Interactive GPU-rendered demo button")?;
            tree.set_bounds(btn, self.button_rect)?;
            tree.add_action(btn, AccessibilityActionKind::Click)?;
            tree.add_action(btn, AccessibilityActionKind::Focus)?;

            let slider = tree.create_sub_element(root, AccessibilityRole::Slider, None)?;
            tree.set_name(slider, "Gain Slider")?;
            tree.set_bounds(slider, self.slider_rect)?;
            tree.set_numeric_range(slider, 0.0, 100.0)?;
            tree.set_numeric_step(slider, 5.0)?;
            tree.set_numeric_value(slider, self.slider_value)?;
            tree.add_action(slider, AccessibilityActionKind::Increment)?;
            tree.add_action(slider, AccessibilityActionKind::Decrement)?;
            tree.add_action(slider, AccessibilityActionKind::SetValue)?;
            tree.add_action(slider, AccessibilityActionKind::Focus)?;

            let text_field = tree.create_sub_element(root, AccessibilityRole::TextField, None)?;
            tree.set_name(text_field, "Unicode BiDi Input")?;
            tree.set_bounds(text_field, self.text_rect)?;
            tree.add_action(text_field, AccessibilityActionKind::Focus)?;
            tree.add_action(text_field, AccessibilityActionKind::SetTextSelection)?;
            tree.add_action(text_field, AccessibilityActionKind::SetValue)?;

            let te = tree.create_text_edit_elements(text_field, shaped_text, 28.0, None, true)?;
            tree.set_text_selection(
                text_field,
                te.line_id,
                self.selection_start,
                te.line_id,
                self.selection_end,
            )?;
            tree.set_focus(btn)?;
            tree.commit()?;

            self.button_id = Some(btn);
            self.slider_id = Some(slider);
            self.text_id = Some(text_field);
            self.text_line_id = Some(te.line_id);
        }

        // Breakout popup window tree
        {
            let mut ptree = app.accessibility_tree(popup_id);
            let proot = ptree.root()?;
            ptree.set_name(proot, "Breakout Popup Overlay")?;
            ptree.set_bounds(proot, Rect::new(0.0, 0.0, 260.0, 120.0))?;
            let lbl = ptree.create_sub_element(proot, AccessibilityRole::StaticText, None)?;
            ptree.set_name(lbl, "Anchored Non-Focus Popup")?;
            ptree.set_bounds(lbl, Rect::new(12.0, 16.0, 236.0, 32.0))?;
            ptree.commit()?;
            self.popup_label_id = Some(lbl);
        }

        Ok(())
    }

    fn sync_accessibility(
        &mut self,
        app: &mut PlatformApp,
        shaped_text: &ShapedText,
    ) -> Result<()> {
        if !app.is_accessibility_supported() {
            return Ok(());
        }
        let mut tree = app.accessibility_tree(WindowId::PRIMARY);
        if let Some(btn) = self.button_id {
            tree.set_name(btn, &format!("Increment Counter ({})", self.click_count))?;
        }
        if let Some(slider) = self.slider_id {
            tree.set_numeric_value(slider, self.slider_value)?;
        }
        if let Some(tf) = self.text_id {
            if let Some(old_line) = self.text_line_id.take() {
                tree.free_element(old_line)?;
            }
            let te = tree.create_text_edit_elements(tf, shaped_text, 28.0, None, true)?;
            let char_len = self.text_value.chars().count() as i32;
            let s0 = self.selection_start.clamp(0, char_len);
            let s1 = self.selection_end.clamp(0, char_len);
            tree.set_text_selection(tf, te.line_id, s0, te.line_id, s1)?;
            self.text_line_id = Some(te.line_id);
        }
        tree.commit()?;
        Ok(())
    }
}

fn verify_non_blank_and_distinct(label: &str, rgba: &[u8]) -> Result<()> {
    let mut distinct_colors: HashSet<[u8; 3]> = HashSet::new();
    let mut previous = None;
    for px in rgba.as_chunks::<4>().0.iter() {
        let rgb = [px[0], px[1], px[2]];
        // Long runs of one colour are the common case: hash only where the colour changes.
        if previous == Some(rgb) {
            continue;
        }
        previous = Some(rgb);
        distinct_colors.insert(rgb);
        if distinct_colors.len() >= 8 {
            break;
        }
    }
    if distinct_colors.len() < 4 {
        return Err(PlatformError::Internal);
    }
    println!(
        "[demo] verified {label} framebuffer: {} bytes, >= {} distinct RGB colors",
        rgba.len(),
        distinct_colors.len()
    );
    Ok(())
}

fn run() -> Result<()> {
    let args = parse_args().map_err(PlatformError::InvalidArgument)?;

    if args.backend == Backend::Headless
        && (args.dump_frame.is_some() || args.dump_popup_frame.is_some())
    {
        return Err(PlatformError::HeadlessNoFramebuffer);
    }

    let mut app = PlatformApp::new(PlatformConfig {
        backend: args.backend,
        accessibility_mode: args.accessibility,
        title: "gedk-platform Demo".to_string(),
        width: 640,
        height: 420,
        resizable: true,
        ..Default::default()
    })?;

    println!(
        "[demo] initialized backend={:?} accessibility={:?} a11y_supported={}",
        app.active_backend(),
        app.accessibility_mode(),
        app.is_accessibility_supported()
    );

    let mut text_engine = app.text_engine();
    let fonts = DemoFonts::load(&mut text_engine)?;
    let mut ui = DemoUiState::new();

    let is_headless = app.active_backend() == Backend::Headless;
    let mut renderer = if is_headless {
        None
    } else {
        if app.has_metal_renderer() {
            println!("[demo] renderer=Metal (pull-based CAMetalLayer)");
        } else {
            app.make_current(WindowId::PRIMARY)?;
            let gl_renderer = app
                .gl_get_string(GL_RENDERER)
                .unwrap_or_else(|| "<unknown>".to_string());
            let gl_version = app
                .gl_get_string(GL_VERSION)
                .unwrap_or_else(|| "<unknown>".to_string());
            println!("[demo] GL_RENDERER={gl_renderer} GL_VERSION={gl_version}");
        }
        Some(Renderer2D::new(&app)?)
    };

    // Open anchored breakout popup window (Popup | NoFocus)
    let popup_id = app.create_window(WindowConfig {
        title: "Breakout Popup".to_string(),
        width: 260,
        height: 120,
        flags: WindowFlags::POPUP | WindowFlags::NO_FOCUS,
        parent: Some(WindowId::PRIMARY),
        anchor: Some(ui.popup_anchor_rect),
        ..Default::default()
    })?;

    // Activate inline IME and report live caret rectangle on the primary window.
    app.set_ime_active(WindowId::PRIMARY, true)?;
    app.set_ime_rect(
        WindowId::PRIMARY,
        Rect::new(ui.text_rect.x + 12.0, ui.text_rect.y + 10.0, 2.0, 24.0),
    )?;

    let mut shaped_input = fonts.shape_mixed(&text_engine, &ui.text_value, 22)?;
    // The frame loop draws glyph snapshots, read once per text change, so a steady frame shapes
    // nothing and copies no glyphs out of the TextServer.
    let popup_glyphs = fonts
        .shape_mixed(&text_engine, "Breakout Popup (NoFocus)", 18)?
        .glyphs()?;
    let button_label_glyphs = |clicks: u32| {
        fonts
            .shape_mixed(&text_engine, &format!("Clicks: {clicks}"), 20)?
            .glyphs()
    };
    let mut button_label = (ui.click_count, button_label_glyphs(ui.click_count)?);

    ui.init_accessibility(&mut app, popup_id, &shaped_input)?;
    // Read after the accessibility text-edit elements exist: building them runs break analysis
    // on the shaped text, which can change its glyphs.
    let mut input_glyphs = shaped_input.glyphs()?;
    ui.write_state_file(&args.state_file);

    let mut frame_index: u32 = 0;
    let mut running = true;

    while running {
        let mut ui_dirty = false;
        for ev in app.poll_events()? {
            match ev {
                Event::WindowCloseRequested { window_id } if window_id == WindowId::PRIMARY => {
                    running = false;
                }
                Event::PointerButton {
                    window_id,
                    button: POINTER_BUTTON_LEFT,
                    pressed: true,
                    x,
                    y,
                    ..
                } if window_id == WindowId::PRIMARY => {
                    if ui.button_rect.contains(x, y) {
                        ui.click_count += 1;
                        ui_dirty = true;
                    } else if ui.slider_rect.contains(x, y) {
                        let frac = ((x - ui.slider_rect.x) / ui.slider_rect.width).clamp(0.0, 1.0);
                        ui.slider_value = (frac as f64) * 100.0;
                        ui_dirty = true;
                    }
                }
                Event::TextInput { window_id, text } if window_id == WindowId::PRIMARY => {
                    ui.text_value.push_str(&text);
                    ui_dirty = true;
                }
                Event::ImePreedit {
                    window_id, text, ..
                } if window_id == WindowId::PRIMARY => {
                    ui.ime_preedit = text;
                }
                Event::ImeCommit { window_id, text } if window_id == WindowId::PRIMARY => {
                    ui.ime_preedit.clear();
                    ui.text_value.push_str(&text);
                    ui_dirty = true;
                }
                Event::AccessibilityAction {
                    target,
                    action,
                    data,
                    ..
                } => {
                    if Some(target) == ui.button_id && action == AccessibilityActionKind::Click {
                        ui.click_count += 1;
                        ui_dirty = true;
                    } else if Some(target) == ui.slider_id {
                        match action {
                            AccessibilityActionKind::Increment => {
                                ui.slider_value = (ui.slider_value + 5.0).min(100.0);
                                ui_dirty = true;
                            }
                            AccessibilityActionKind::Decrement => {
                                ui.slider_value = (ui.slider_value - 5.0).max(0.0);
                                ui_dirty = true;
                            }
                            AccessibilityActionKind::SetValue => {
                                if let Some(AccessibilityActionData::NumericValue(v)) = data {
                                    ui.slider_value = v.clamp(0.0, 100.0);
                                    ui_dirty = true;
                                }
                            }
                            _ => {}
                        }
                    } else if Some(target) == ui.text_id {
                        match action {
                            AccessibilityActionKind::SetValue => {
                                if let Some(AccessibilityActionData::Value(v)) = data {
                                    ui.text_value = v;
                                    ui_dirty = true;
                                }
                            }
                            AccessibilityActionKind::SetTextSelection => {
                                if let Some(AccessibilityActionData::SetTextSelection {
                                    anchor_offset,
                                    focus_offset,
                                    ..
                                }) = data
                                {
                                    ui.selection_start = anchor_offset;
                                    ui.selection_end = focus_offset;
                                    ui_dirty = true;
                                }
                            }
                            _ => {}
                        }
                    } else if action == AccessibilityActionKind::Focus
                        && app.is_accessibility_supported()
                    {
                        let mut tree = app.accessibility_tree(WindowId::PRIMARY);
                        let _ = tree.set_focus(target);
                        let _ = tree.commit();
                    }
                }
                _ => {}
            }
        }

        if ui_dirty {
            shaped_input = fonts.shape_mixed(&text_engine, &ui.text_value, 22)?;
            ui.sync_accessibility(&mut app, &shaped_input)?;
            input_glyphs = shaped_input.glyphs()?;
            ui.write_state_file(&args.state_file);
        }

        if let Some(ref mut r) = renderer {
            let is_final_smoke_frame = args.smoke_frames.is_some_and(|s| frame_index + 1 == s);

            // Render primary window, reshaping the button label only when its count changed.
            if button_label.0 != ui.click_count {
                button_label = (ui.click_count, button_label_glyphs(ui.click_count)?);
            }
            let mut primary_frame =
                r.frame(&mut app, WindowId::PRIMARY, [0.10, 0.12, 0.16, 1.0])?;
            let phys = primary_frame.metrics().physical_size;

            // Button
            primary_frame.draw_rect(ui.button_rect, [0.22, 0.48, 0.86, 1.0]);
            primary_frame.draw_rect_outline(ui.button_rect, 2.0, [0.75, 0.88, 1.0, 1.0]);
            primary_frame.draw_glyphs(
                &button_label.1,
                ui.button_rect.x + 16.0,
                ui.button_rect.y + 31.0,
                [1.0, 1.0, 1.0, 1.0],
            )?;

            // Slider
            primary_frame.draw_rect(ui.slider_rect, [0.18, 0.21, 0.27, 1.0]);
            let fill_w = (ui.slider_value as f32 / 100.0) * ui.slider_rect.width;
            primary_frame.draw_rect(
                Rect::new(
                    ui.slider_rect.x,
                    ui.slider_rect.y,
                    fill_w,
                    ui.slider_rect.height,
                ),
                [0.24, 0.72, 0.48, 1.0],
            );
            primary_frame.draw_rect_outline(ui.slider_rect, 2.0, [0.65, 0.75, 0.82, 1.0]);

            // Text field
            primary_frame.draw_rect(ui.text_rect, [0.15, 0.17, 0.22, 1.0]);
            primary_frame.draw_rect_outline(ui.text_rect, 2.0, [0.88, 0.70, 0.30, 1.0]);
            primary_frame.draw_glyphs(
                &input_glyphs,
                ui.text_rect.x + 12.0,
                ui.text_rect.y + 33.0,
                [0.96, 0.96, 0.98, 1.0],
            )?;

            // Anchor visual indicator for popup
            primary_frame.draw_rect(ui.popup_anchor_rect, [0.30, 0.22, 0.45, 1.0]);

            if is_final_smoke_frame {
                let rgba = primary_frame.finish_and_readback()?;
                verify_non_blank_and_distinct("primary", &rgba)?;
                if let Some(ref path) = args.dump_frame {
                    Renderer2D::save_rgba_png(path, phys.0, phys.1, &rgba)?;
                    println!("[demo] saved primary frame to {}", path.display());
                }
            } else {
                primary_frame.finish()?;
            }

            // Render secondary breakout popup window on shared GLES3 context
            let mut popup_frame = r.frame(&mut app, popup_id, [0.16, 0.14, 0.24, 1.0])?;
            let p_metrics = popup_frame.metrics();
            let p_phys = p_metrics.physical_size;
            let p_log = p_metrics.logical_size;
            popup_frame.draw_rect(
                Rect::new(8.0, 8.0, p_log.0 as f32 - 16.0, p_log.1 as f32 - 16.0),
                [0.25, 0.20, 0.38, 1.0],
            );
            popup_frame.draw_rect_outline(
                Rect::new(4.0, 4.0, p_log.0 as f32 - 8.0, p_log.1 as f32 - 8.0),
                2.0,
                [0.92, 0.78, 0.35, 1.0],
            );
            popup_frame.draw_glyphs(&popup_glyphs, 16.0, 56.0, [1.0, 0.96, 0.88, 1.0])?;

            if is_final_smoke_frame {
                let rgba = popup_frame.finish_and_readback()?;
                verify_non_blank_and_distinct("popup", &rgba)?;
                if let Some(ref path) = args.dump_popup_frame {
                    Renderer2D::save_rgba_png(path, p_phys.0, p_phys.1, &rgba)?;
                    println!("[demo] saved popup frame to {}", path.display());
                }
            } else {
                popup_frame.finish()?;
            }
        } else {
            // Headless smoke mode: exercise text rasterization + accessibility commits with zero GL calls.
            for g in input_glyphs
                .iter()
                .filter(|g| g.font_id.raw() != 0 && g.glyph_index != 0)
                .take(4)
            {
                let _ =
                    text_engine.rasterize_glyph(g.font_id, g.font_size as u32, g.glyph_index)?;
            }
            if app.is_accessibility_supported() {
                app.accessibility_tree(WindowId::PRIMARY).commit()?;
                app.accessibility_tree(popup_id).commit()?;
            }
        }

        frame_index += 1;
        if let Some(limit) = args.smoke_frames
            && frame_index >= limit
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(16));
    }

    drop(renderer);
    app.destroy_window(popup_id)?;
    println!("[demo] completed {frame_index} frames cleanly");
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("[demo] error: {err}");
            ExitCode::FAILURE
        }
    }
}
