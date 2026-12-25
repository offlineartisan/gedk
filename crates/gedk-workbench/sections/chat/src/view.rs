//! Chat dock presentation, shared by the supervised worker and native fallback.
use super::{
    css::{self, Ty},
    protocol::{
        click, Action, ChatModel, ChatQuestion, ChatRelease, ChatRole, ChatScope, ChatStep,
        ChatView, DesktopPlatform, Emit, ViewState,
    },
    theme::DeskPalette,
};
use gedk::prelude::*;

#[allow(dead_code)]
pub const WIDTH: f32 = 352.;
const BODY: Ty = Ty::sans_ui(14., 1.45);
const CAPTION: Ty = Ty::sans_ui(12., 1.4);
const TITLE: Ty = Ty::sans_ui(18., 1.35);
const LABEL: Ty = Ty::mono_ui(12., 1.5);

#[allow(dead_code)]
pub struct DesignSpec {
    pub slug: &'static str,
    pub id: &'static str,
    pub name: &'static str,
    /// The company whose visual language a desktop system varies; empty for instruments.
    pub after: &'static str,
    pub guide: &'static str,
    pub colors: [u32; 3],
}

// The worker needs the same choices as the host, without embedding the PNGs twice.
// Keep the original general-purpose options first. Saved frames use versioned IDs.
// Audio plugins choose from the instruments; desktop apps from the desktop systems,
// whose palettes come from OKLCH in musicians/panels/gen/desktop.py.
macro_rules! with_designs {
    ($emit:ident) => {
        $emit! {
            audio: [
            ("moog", "studio-heritage-v1", "Studio Heritage",
             "Black anodised panel in walnut cheeks: skirted knobs with machined inserts, white rocker caps, amber jewel lamps, a cream VU.",
             [0x141311, 0xefe9dc, 0xe6a13c]),
            ("roland", "japanese-industrial-v1", "Japanese Industrial",
             "Flat graphite software panel: a red seven-segment readout, arc knobs, one row of buttons grouped by colour stripes.",
             [0x1d1f23, 0xeeeadd, 0xff5a22]),
            ("yamaha", "studio-digital-v1", "Studio Digital",
             "Flat dark steel software panel: a yellow-green LCD readout, teal arc knobs, flat buttons that fill teal when engaged.",
             [0x202021, 0xc3cf6b, 0x389b8d]),
            ("te", "scandinavian-portable-v1", "Scandinavian Portable",
             "Flat light-grey software panel on a strict grid: a black OLED, four colour-coded arc knobs, flat keys, lowercase mono print.",
             [0xd8d8d2, 0x2f6fd6, 0xf05626]),
            ("buchla", "west-coast-modular-v1", "West Coast Modular",
             "Cream modules in a dark case, each headed by a colour band for its job: slide pots, black knobs, banana jacks, a teal VFD.",
             [0xeae1cc, 0x2c9c97, 0xe6822a]),
            ("broadcast-desk", "broadcast-desk-v1", "Broadcast Desk",
             "Olive-slate console: cream VUs over channel strips with long faders, square caps with a lit slit, grey dot-scaled knobs.",
             [0x4e5949, 0xf0ece0, 0xe69d38]),
            ("rational-hifi", "rational-hifi-v1", "Rational Hi-Fi",
             "Flat warm-white software panel: a black slot display, mint arc knobs, one row of flat function buttons.",
             [0xeceae3, 0x262626, 0x2a9b74]),
            ("split-flap", "split-flap-v1", "Split-Flap",
             "Flat station-white software panel led by a split-flap board, red arc knobs, black fills for engaged buttons.",
             [0xf1f0eb, 0x18191a, 0xd4271e]),
            ("mastering-rack", "mastering-rack-v1", "Mastering Rack",
             "Black-anodised 19-inch rack unit with ears: machined silver knobs with numerals, blue glass keys, LED ladders in fixed zones.",
             [0x181a1e, 0xd8dce2, 0x3b88f5]),
            ("deco-cabinet", "deco-cabinet-v1", "Deco Cabinet",
             "Flat walnut-brown software panel: a dark tuning dial with a brass value arc, brass arc knobs, brass fills when engaged.",
             [0x342014, 0xf2e4c4, 0xc59c56]),
            ("arcade-phosphor", "arcade-phosphor-v1", "Arcade Phosphor",
             "Flat obsidian software panel: a green phosphor scope, green arc knobs, flat buttons that fill green when engaged.",
             [0x131518, 0xdce4de, 0x4ee88d]),
            ("bench-instrument", "bench-instrument-v1", "Bench Instrument",
             "Flat putty software panel: a green-trace scope at left, sections in light panels, green arc knobs.",
             [0xd7d0be, 0x252622, 0x2ca657]),
            ("playroom", "playroom-v1", "Playroom",
             "Flat cream software panel: a navy screen, warm arc knobs in four colours, one row of flat buttons grouped by job.",
             [0xf3eee2, 0x1c263d, 0xe34b33]),
            ("darkroom", "darkroom-v1", "Darkroom",
             "Flat charcoal software panel under a safelight: a ruby seven-segment readout, red arc knobs, amber fills.",
             [0x151010, 0xf08578, 0xe83b30]),
            ("kiln-ceramic", "kiln-ceramic-v1", "Kiln Ceramic",
             "Flat limestone software panel: a vellum readout, terracotta arc knobs and fills, lowercase print.",
             [0xd8d1c5, 0x352d25, 0xb3542e]),
            ("nixie-lab", "nixie-lab-v1", "Nixie Lab",
             "Flat slate-blue software panel: numbers in Nixie tubes, orange arc knobs, flat buttons that fill orange.",
             [0x3b4854, 0xe8ecef, 0xff7a2e]),
            ("field-radio", "field-radio-v1", "Field Radio",
             "Flat olive software panel: an amber counter, red arc knobs, amber fills, red only for stop.",
             [0x484b32, 0xe8deb9, 0xcc3828]),
            ("cyanotype", "cyanotype-v1", "Cyanotype",
             "Flat Prussian-blue software panel: a white-on-blue readout, amber arc knobs, flat buttons that fill amber.",
             [0x153d6b, 0xf0f5fb, 0xf5c85c]),
            ("factory-control", "factory-control-v1", "Factory Control",
             "Flat ochre software panel: a green VFD, red arc knobs, flat buttons that fill green when engaged.",
             [0xdfb430, 0x191a1c, 0xcf3028]),
            ("flight-deck", "flight-deck-v1", "Flight Deck",
             "Flat cockpit-charcoal software panel: arc gauges, flat annunciators tinted only when true, green arc knobs and fills.",
             [0x1b1e22, 0xf0f1ec, 0x4be08a]),
            ]
            desktop: [
            ("plex-mainframe", "plex-mainframe-v1", "Plex Mainframe", "IBM",
             "Square white and cool-grey panels under a near-black shell header, IBM Plex type, 2 px blue rules on the selected row and panel, mono readouts, zero radius.",
             [0x17181a, 0xffffff, 0x1a5bee]),
            ("graphite-pro", "graphite-pro-v1", "Graphite Pro", "Apple pro apps",
             "Graphite dark window with a blue-tinted sidebar, pill segmented controls and inset wells, 8 px radii, round white thumbs and one system-blue accent.",
             [0x1d1e20, 0xeaebed, 0x2d8afc]),
            ("metro-tile", "metro-tile-v1", "Metro Tile", "Microsoft Metro",
             "Black canvas with edge-to-edge flat colour tiles, light lowercase type, square corners, large light numerals and white focus frames.",
             [0x0b0b0b, 0xf2f2f2, 0x2366e9]),
            ("tonal-garden", "tonal-garden-v1", "Tonal Garden", "Google Material You",
             "Tonal surfaces from one green seed: tinted containers, pill buttons and a selected pill in the nav, 16 px cards, a round floating play action.",
             [0xf6fcf7, 0x1b241d, 0x21763c]),
            ("aubergine-shell", "aubergine-shell-v1", "Aubergine Shell", "Canonical Ubuntu",
             "Warm-white content beside an aubergine header and launcher strip with orange running pips, Figtree type, 6 px radii and one orange accent.",
             [0x370b2a, 0xf8f6f5, 0xe75623]),
            ("terminal-amber", "terminal-amber-v1", "Terminal Amber", "the Bloomberg Terminal",
             "Black terminal grid in amber monospace, inverse amber header rows and a strip of colour-coded function keys, zero radius and dense tabular values.",
             [0x070707, 0xffb346, 0x45ba50]),
            ("flat-pack", "flat-pack-v1", "Flat Pack", "IKEA",
             "Bold blue header over white, heavy Noto Sans numerals in yellow tags, numbered step circles, pill buttons and thick rounded sliders.",
             [0xffffff, 0x141b24, 0x015ba6]),
            ("ledger-indigo", "ledger-indigo-v1", "Ledger Indigo", "Stripe",
             "Near-white canvas in deep navy type with one indigo accent, a skewed band of OKLCH stripes from indigo to amber, Manrope numerals and 8 px radii.",
             [0xfbfcfe, 0x132946, 0x6556ef]),
            ("night-shuffle", "night-shuffle-v1", "Night Shuffle", "Spotify",
             "Near-black layers with a cover-tinted header block, Figtree in heavy weights, pill chips, a large round green play button and thin white progress bars.",
             [0x121212, 0xf5f5f5, 0x31d96d]),
            ("paper-block", "paper-block-v1", "Paper Block", "Notion",
             "Warm paper with soft ink, serif headings, drag handles on every row, pastel callout blocks at one OKLCH lightness and hairline 4 px radii.",
             [0xfefdfc, 0x302d29, 0x2784d5]),
            ]
        }
    };
}
#[allow(unused_imports)] // Only the host expands the second consumer.
pub(crate) use with_designs;

macro_rules! specifications {
    (
        audio: [$(($slug:literal, $id:literal, $name:literal, $guide:literal, $colors:expr),)*]
        desktop: [$(($dslug:literal, $did:literal, $dname:literal, $dafter:literal, $dguide:literal, $dcolors:expr),)*]
    ) => {
        pub const DESIGNS: &[DesignSpec] = &[
            $(DesignSpec { slug: $slug, id: $id, name: $name, after: "", guide: $guide, colors: $colors },)*
            $(DesignSpec { slug: $dslug, id: $did, name: $dname, after: $dafter, guide: $dguide, colors: $dcolors },)*
        ];
        /// Instruments come first in [`DESIGNS`]; desktop systems follow.
        pub const AUDIO_DESIGNS: usize = [$($id),*].len();
    };
}
with_designs!(specifications);

pub const SAMPLES: [&str; 3] = ["Spool", "Voicing", "Calltime"];

/// Indices into [`DESIGNS`] offered for a release. Design indices stay global.
pub fn design_range(release: Option<ChatRelease>) -> std::ops::Range<usize> {
    match release {
        Some(ChatRelease::DesktopApp { .. }) => AUDIO_DESIGNS..DESIGNS.len(),
        _ => 0..AUDIO_DESIGNS,
    }
}

pub fn designs(release: Option<ChatRelease>) -> &'static [DesignSpec] {
    &DESIGNS[design_range(release)]
}

const ROW_HEIGHT: f32 = 39.;
const ROW_GAP: f32 = 5.;

/// `index` is the position in the visible list, not the global design index.
pub fn design_scroll(index: usize) -> ScrollHandle {
    let scroll = ScrollHandle::new();
    scroll.set_offset(point(px(0.), px(index.saturating_sub(2) as f32 * (ROW_HEIGHT + ROW_GAP))));
    scroll
}

pub fn reveal_design(scroll: &ScrollHandle, index: usize) {
    scroll.scroll_to_item(index, px(ROW_HEIGHT + ROW_GAP));
}

pub(crate) fn action(
    id: impl Into<String>,
    label: impl Into<String>,
    primary: bool,
    enabled: bool,
    p: DeskPalette,
    handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let label = label.into();
    let (bg, fg) = match (enabled, primary) {
        (false, _) => (p.surface, p.ink_muted),
        (true, true) => (p.accent, p.on_accent),
        _ => (p.surface, p.ink),
    };
    css::press_enabled(id, label.clone(), enabled, handler)
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .h(px(34.))
        .px(px(12.))
        .rounded(px(6.))
        .bg(bg)
        .border_1()
        .border_color(if enabled && !primary { p.border_strong } else { bg })
        .when(enabled, |d| {
            d.hover(move |s| s.border_color(p.ink))
                .focus(move |s| s.border_color(p.ink))
        })
        .child(css::line(Ty::sans_ui(13., 1.35).bold(), fg, label))
}

fn message(p: DeskPalette, speaker: &str, text: &str, mine: bool) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(5.))
        .when(mine, |d| d.bg(p.surface).rounded(px(8.)).p(px(12.)))
        .child(css::line(
            CAPTION.bold(),
            if mine { p.ink_dim } else { p.accent },
            speaker,
        ))
        .child(css::text(BODY, p.ink, text))
}

/// Draws where the views sit on their canvas, with the lit ones in `lit`.
fn mini_map(cells: &[(usize, usize, bool)], lit: Rgba, unlit: Rgba) -> Div {
    const CELL: (f32, f32) = (9., 6.);
    const GAP: f32 = 2.;
    let side = |n: usize, cell: f32| (n + 1) as f32 * (cell + GAP) - GAP;
    let cols = cells.iter().map(|c| c.0).max().unwrap_or(0);
    let rows = cells.iter().map(|c| c.1).max().unwrap_or(0);
    div()
        .relative()
        .flex_shrink_0()
        .w(px(side(cols, CELL.0)))
        .h(px(side(rows, CELL.1)))
        .children(cells.iter().map(|&(col, row, on)| {
            div()
                .absolute()
                .left(px(col as f32 * (CELL.0 + GAP)))
                .top(px(row as f32 * (CELL.1 + GAP)))
                .w(px(CELL.0))
                .h(px(CELL.1))
                .rounded(px(1.))
                .bg(if on { lit } else { unlit })
        }))
}

/// Names the part of the app a sent message was about, beside where it sits on the canvas.
fn scope_tag(scope: &ChatScope, p: DeskPalette) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(7.))
        .child(mini_map(&scope.map, p.accent, p.border_strong))
        .child(css::line(CAPTION.bold(), p.ink_dim, scope.label.clone()))
}

/// The bar on top of the composer that says what the next message changes. It is filled with the
/// accent while that is not the whole app, so the two cannot be mistaken for each other.
fn scope_bar(scope: &ChatScope, p: DeskPalette, emit: &Emit) -> Div {
    let part = !scope.views.is_empty();
    let (bg, ink, lit, unlit) = if part {
        let dim = p.on_accent.opacity(0.35);
        (p.accent, p.on_accent, p.on_accent, dim)
    } else {
        (p.surface, p.ink, p.accent, p.border_strong)
    };
    let name = if part {
        scope.label.clone()
    } else {
        "the whole app".to_owned()
    };
    div()
        .id("chat-scope")
        .a11y_role(AccessibilityRole::Region)
        .a11y_name(format!("Editing {name}"))
        .a11y_live(true)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(9.))
        .h(px(34.))
        .pl(px(11.))
        .pr(px(4.))
        .rounded_tl(px(7.))
        .rounded_tr(px(7.))
        .bg(bg)
        .child(mini_map(&scope.map, lit, unlit))
        .child(css::line(BODY, ink, "Editing"))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .child(css::ellipsized(BODY.bold(), ink, name)),
        )
        .when(part, |d| {
            let tip = "Edit the whole app instead";
            d.child(
                css::press("chat-scope-clear", tip, click(emit, Action::ChatEditApp))
                    .a11y_tooltip(tip)
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .w(px(26.))
                    .h(px(26.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(bg)
                    .hover(move |s| s.border_color(ink))
                    .focus(move |s| s.border_color(ink))
                    .child(css::icon16(css::ICON_WINDOW_CLOSE, ink)),
            )
        })
}

pub fn state_color(state: ViewState, p: DeskPalette) -> Rgba {
    match state {
        ViewState::Building | ViewState::Updating => p.accent,
        ViewState::Failed => p.error,
        ViewState::AlsoChanged | ViewState::Affected => p.warn,
        ViewState::Ready => p.ok,
        ViewState::Queued | ViewState::Unchanged => p.ink_muted,
    }
}

/// The app's views, how each one stands, and a way to pick one.
fn view_list(views: &[ChatView], p: DeskPalette, emit: &Emit) -> Div {
    let mut list = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(2.))
        .child(css::line(CAPTION.bold(), p.ink_dim, "Views").pb(px(4.)));
    for view in views {
        let color = state_color(view.state, p);
        list = list.child(
            css::press(
                format!("chat-view-{}", view.id),
                format!("Edit {}", view.title),
                click(emit, Action::ChatEditView(view.id.clone())),
            )
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.))
            .px(px(9.))
            .py(px(7.))
            .rounded(px(6.))
            .border_1()
            .border_color(p.rail)
            .hover(move |s| s.bg(p.surface_hover))
            .focus(move |s| s.border_color(p.accent))
            .child(mini_map(&view.map, p.accent, p.border_strong))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.))
                    .child(css::ellipsized(BODY.bold(), p.ink, view.title.clone()))
                    .when(!view.purpose.is_empty(), |d| {
                        d.child(css::text(CAPTION, p.ink_dim, view.purpose.clone()))
                    }),
            )
            .child(css::line(CAPTION, color, view.state.label()).flex_shrink_0()),
        );
    }
    list
}

/// The ways to go on that the agent offers.
fn question_card(questions: &[ChatQuestion], p: DeskPalette, emit: &Emit) -> Div {
    let mut card = div().flex().flex_col().flex_shrink_0().gap(px(8.));
    for (q, question) in questions.iter().enumerate() {
        if !question.text.is_empty() {
            card = card.child(css::text(BODY.bold(), p.ink, question.text.clone()));
        }
        for (i, choice) in question.choices.iter().enumerate() {
            let picked = choice.picked;
            card = card.child(
                css::press(
                    format!("chat-choice-{q}-{i}"),
                    choice.label.clone(),
                    click(emit, Action::ChatChoose(q, i)),
                )
                .a11y_selected(picked)
                .flex()
                .flex_col()
                .gap(px(2.))
                .flex_shrink_0()
                .px(px(11.))
                .py(px(9.))
                .rounded(px(6.))
                .bg(if picked { p.surface_selected } else { p.surface })
                .border_1()
                .border_color(if picked { p.accent } else { p.border_strong })
                .hover(move |s| s.border_color(p.ink))
                .focus(move |s| s.border_color(p.accent))
                .child(css::text(BODY.bold(), p.ink, choice.label.clone()))
                .when(!choice.detail.is_empty(), |d| {
                    d.child(css::text(CAPTION, p.ink_dim, choice.detail.clone()))
                }),
            );
        }
        if question.submit {
            let answer = click(emit, Action::ChatAnswer(q));
            card = card.child(action(format!("chat-answer-{q}"), "Answer", true, true, p, answer));
        }
    }
    card
}

fn composer(input: &Entity<TextInputState>, p: DeskPalette) -> TextArea {
    text_area(input)
        .rows(4)
        .font_family(css::SANS_UI)
        .wrap(true)
        .w_full()
        .text_size(px(14.))
        .p(px(10.))
        .text_color(p.ink)
        .placeholder_color(p.ink_muted)
        .caret_color(p.accent)
        .bg(p.ground)
        .rounded(px(7.))
        .border_1()
        .border_color(p.border_strong)
        .focus_border_color(p.accent)
}

fn row() -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .flex_shrink_0()
}

fn setup_summary(model: &ChatModel, p: DeskPalette) -> Div {
    let summary = model.release.map(ChatRelease::summary).unwrap_or("");
    let design = DESIGNS
        .get(model.design)
        .map(|d| d.name)
        .unwrap_or(DESIGNS[0].name);
    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(5.))
        .child(css::line(CAPTION.bold(), p.accent, "Panel layout"))
        .child(css::text(BODY, p.ink, summary))
        .child(css::line(CAPTION.bold(), p.accent, "Design system"))
        .child(css::line(BODY, p.ink, design))
}

fn design_choices(model: &ChatModel, p: DeskPalette, emit: &Emit) -> Div {
    let range = design_range(model.release);
    let (first, count) = (range.start, range.len());
    let mut list = div().flex().flex_col().gap(px(ROW_GAP)).flex_shrink_0();
    for (idx, style) in DESIGNS.iter().enumerate().skip(first).take(count) {
        let selected = idx == model.design;
        let mut colors = div()
            .flex()
            .flex_row()
            .rounded(px(3.))
            .overflow_hidden()
            .flex_shrink_0();
        for color in style.colors {
            colors = colors.child(div().w(px(12.)).h(px(20.)).bg(rgb(color)));
        }
        let emit_key = emit.clone();
        list = list.child(
            css::press(
                format!("chat-design-{idx}"),
                style.name,
                click(emit, Action::ChatDesign(idx)),
            )
            .a11y_selected(selected)
            .on_key_down(move |ev: &KeyDownEvent, win, app| {
                if !ev.keystroke.modifiers.is_empty() {
                    return;
                }
                let next = first
                    + match ev.keystroke.key.as_str() {
                        "up" => (idx - first + count - 1) % count,
                        "down" => (idx - first + 1) % count,
                        _ => return,
                    };
                emit_key(Action::ChatDesign(next), win, app);
                css::focus_for(&format!("chat-design-{next}")).focus(win, app);
                win.stop_propagation();
            })
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.))
            .h(px(ROW_HEIGHT))
            .px(px(9.))
            .rounded(px(6.))
            .border_1()
            .border_color(if selected { p.accent } else { p.border })
            .when(selected, |d| d.bg(p.surface_selected))
            .hover(move |s| s.bg(p.surface_hover))
            .focus(move |s| s.border_color(p.ink))
            .child(colors)
            .child(css::line(BODY, p.ink, style.name))
            .when(selected, |d| {
                d.child(div().flex_1())
                    .child(css::line(BODY.bold(), p.accent, "✓"))
            }),
        );
    }
    list
}

/// Linux, macOS or Windows window conventions for a desktop app.
fn platform_picker(current: DesktopPlatform, p: DeskPalette, emit: &Emit) -> Div {
    let mut choices = row().justify_start().a11y_role(AccessibilityRole::RadioGroup).a11y_name("Window style");
    for platform in DesktopPlatform::ALL {
        let on = platform == current;
        choices = choices.child(
            action(
                match platform {
                    DesktopPlatform::Linux => "chat-platform-linux",
                    DesktopPlatform::MacOs => "chat-platform-macos",
                    DesktopPlatform::Windows => "chat-platform-windows",
                },
                platform.label(),
                on,
                true,
                p,
                click(emit, Action::ChatRelease(ChatRelease::DesktopApp { platform })),
            )
            .a11y_selected(on),
        );
    }
    choices
}

fn target_picker(model: &ChatModel, p: DeskPalette, emit: &Emit) -> Div {
    let index = model.release.map(|r| match r {
        ChatRelease::DesktopApp { .. } => 0,
        ChatRelease::AudioPlugin { .. } => 1,
    });
    let current = model.release;
    let emit_sel = emit.clone();
    let mut form = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(12.))
        .child(css::line(TITLE.bold(), p.ink, "Choose a panel layout"))
        .child(
            select("chat-target", index)
                .label("Panel layout")
                .width(px((model.width - 36.).max(180.)))
                .track_focus(&css::focus_for("chat-target"))
                .placeholder("Choose a layout…")
                .options(["Desktop app", "Audio plugin"])
                .on_change(move |idx: usize, win, app| {
                    let next = match (idx, current) {
                        (1, Some(audio @ ChatRelease::AudioPlugin { .. })) => audio,
                        (1, _) => ChatRelease::AudioPlugin { live_height: false },
                        (_, Some(desktop @ ChatRelease::DesktopApp { .. })) => desktop,
                        _ => ChatRelease::DesktopApp { platform: DesktopPlatform::default() },
                    };
                    emit_sel(Action::ChatRelease(next), win, app);
                }),
        );
    match model.release {
        Some(ChatRelease::AudioPlugin { live_height }) => {
            let emit_cb = emit.clone();
            form = form
                .child(css::text(
                    BODY,
                    p.ink_dim,
                    "Fit the panel to its controls. Export as source ZIP or BEAM/Nerves app. Plug-in binaries are unavailable.",
                ))
                .child(
                    checkbox("Live height", "Live height", live_height).on_change(
                        move |on: bool, win, app| {
                            emit_cb(
                                Action::ChatRelease(ChatRelease::AudioPlugin {
                                    live_height: on,
                                }),
                                win,
                                app,
                            );
                        },
                    ),
                )
                .child(css::text(
                    CAPTION,
                    p.ink_dim,
                    "Optional 169 px short height (Ableton Live device body). Leave unchecked for no size constraint.",
                ));
        }
        Some(ChatRelease::DesktopApp { platform }) => {
            form = form
                .child(css::text(
                    BODY,
                    p.ink_dim,
                    "A standalone application with its own window.",
                ))
                .child(css::line(CAPTION.bold(), p.ink_dim, "Window style"))
                .child(platform_picker(platform, p, emit))
                .child(css::text(
                    CAPTION,
                    p.ink_dim,
                    match platform {
                        DesktopPlatform::Linux => "Header bar with actions, a menu button and round window controls at the right.",
                        DesktopPlatform::MacOs => "Traffic lights over a full-height sidebar, with a unified toolbar.",
                        DesktopPlatform::Windows => "Title bar with caption buttons at the right, and a command bar below it.",
                    },
                ));
        }
        None => {}
    }
    form
}

pub fn render(
    model: &ChatModel,
    p: DeskPalette,
    scroll: &ScrollHandle,
    composer_input: Option<&Entity<TextInputState>>,
    draft_text: &str,
    emit: &Emit,
) -> Div {
    let title = match model.step {
        ChatStep::Target => "New app",
        ChatStep::Design => "Design system",
        ChatStep::Brief => "Your brief",
        ChatStep::Review => "Review brief",
        ChatStep::Thread if model.title.is_empty() => "App chat",
        ChatStep::Thread => model.title.as_str(),
    };
    let mut header = row()
        .h(px(48.))
        .px(px(15.))
        .border_b_1()
        .border_color(p.border)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.))
                .child(css::ellipsized(BODY.bold(), p.ink, title))
                .when(!model.subtitle.is_empty(), |d| {
                    d.child(css::line(CAPTION, p.ink_muted, model.subtitle.clone()))
                }),
        );
    let mut history = div()
        .id("chat-history")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .track_scroll(scroll)
        .p(px(16.))
        .gap(px(16.));
    let mut bottom = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .p(px(13.))
        .gap(px(10.))
        .border_t_1()
        .border_color(p.border);

    match model.step {
        ChatStep::Target => {
            header = header.child(css::line(LABEL, p.ink_muted, "01 / 04"));
            history = history.child(target_picker(model, p, emit));
            bottom = bottom.child(action(
                "chat-design-next",
                "Choose design",
                true,
                model.release.is_some_and(ChatRelease::valid),
                p,
                click(emit, Action::ChatStep(ChatStep::Design)),
            ));
        }
        ChatStep::Design => {
            header = header.child(css::line(LABEL, p.ink_muted, "02 / 04"));
            let style = DESIGNS.get(model.design).unwrap_or(&DESIGNS[0]);
            let summary = model.release.map(ChatRelease::summary).unwrap_or("");
            // Only the choices scroll. Keep the active guide and instrument switcher in reach.
            history = history.py(px(0.)).child(design_choices(model, p, emit));
            if let Some(ChatRelease::AudioPlugin { live_height }) = model.release {
                let send = emit.clone();
                bottom = bottom.child(row().child(css::line(CAPTION,p.ink_dim,format!("{} designs · scroll to browse", designs(model.release).len())))
                    .child(checkbox("chat-live-preview","Live height",live_height).on_change(move |on,win,app| {
                        send(Action::ChatRelease(ChatRelease::AudioPlugin {live_height:on}),win,app)
                    })));
            }
            if let Some(ChatRelease::DesktopApp { platform }) = model.release {
                bottom = bottom.child(css::line(CAPTION, p.ink_dim, format!("{} designs · scroll to browse", designs(model.release).len())))
                    .child(platform_picker(platform, p, emit));
            }
            let mut examples = row();
            for (idx, sample_name) in SAMPLES.iter().enumerate() {
                examples = examples.child(
                    action(
                        *sample_name,
                        *sample_name,
                        model.sample == idx,
                        true,
                        p,
                        click(emit, Action::ChatSample(idx)),
                    )
                    .a11y_selected(idx == model.sample),
                );
            }
            let mut preview = row().child(css::line(CAPTION.bold(), p.ink_dim, "Preview on"));
            if !model.occupied {
                preview = preview.child(action(
                    "chat-fit",
                    "Show all designs",
                    false,
                    true,
                    p,
                    click(emit, Action::ChatFitAll),
                ));
            }
            bottom = bottom
                .child(css::line(CAPTION.bold(), p.accent, summary))
                .child(css::text(BODY, p.ink_dim, style.guide))
                .child(preview)
                .child(examples);
            bottom = bottom.child(
                row()
                    .child(action(
                        "chat-target-back",
                        "Change layout",
                        false,
                        true,
                        p,
                        click(emit, Action::ChatStep(ChatStep::Target)),
                    ))
                    .child(action(
                        "chat-write",
                        "Write brief",
                        true,
                        true,
                        p,
                        click(emit, Action::ChatStep(ChatStep::Brief)),
                    )),
            );
        }
        ChatStep::Brief => {
            header = header.child(css::line(LABEL, p.ink_muted, "03 / 04"));
            history = history
                .child(setup_summary(model, p))
                .child(css::text(TITLE.bold(), p.ink, "What do you want to build?"))
                .child(css::text(
                    BODY,
                    p.ink_dim,
                    "Tell me who it’s for and what they need to do.",
                ));
            let enabled = !draft_text.trim().is_empty();
            let text_for_review = draft_text.to_owned();
            let emit_review = emit.clone();
            if let Some(input) = composer_input {
                history = history.child(composer(input,p).flex_1().min_h(px(108.)));
                bottom = bottom.child(css::line(CAPTION,p.ink_dim,"Ctrl + Enter to review"));
            }
            bottom = bottom.child(
                row()
                    .child(action(
                        "chat-design-back",
                        "Change design",
                        false,
                        true,
                        p,
                        click(emit, Action::ChatStep(ChatStep::Design)),
                    ))
                    .child(
                        action(
                            "chat-review",
                            "Review",
                            true,
                            enabled,
                            p,
                            move |_, win, app| {
                                emit_review(Action::ChatReview(text_for_review.clone()), win, app);
                            },
                        )
                        .a11y_tooltip("Review your brief (Ctrl+Enter)"),
                    ),
            );
        }
        ChatStep::Review => {
            header = header.child(css::line(LABEL, p.ink_muted, "04 / 04"));
            history = history.child(setup_summary(model, p)).child(message(
                p,
                "You",
                model.draft.trim(),
                true,
            ));
            bottom = bottom
                .child(css::text(
                    CAPTION,
                    p.ink_dim,
                    if model.note.is_empty() {
                        "Build sends your brief, design system and layout to T3 Code."
                    } else {
                        model.note.as_str()
                    },
                ))
                .child(
                    row()
                        .child(action(
                            "chat-edit",
                            "Edit brief",
                            false,
                            true,
                            p,
                            click(emit, Action::ChatStep(ChatStep::Brief)),
                        ))
                        .child(action(
                            "chat-build",
                            "Build app",
                            true,
                            model.supported,
                            p,
                            click(emit, Action::ChatBuild),
                        )),
                );
        }
        ChatStep::Thread => {
            header = header.child(action(
                "chat-details",
                "Details",
                false,
                true,
                p,
                click(emit, Action::ChatDetails),
            ));
            if model.can_new {
                header = header.child(action(
                    "chat-new",
                    "New app",
                    false,
                    true,
                    p,
                    click(emit, Action::ChatNew),
                ));
            }
            for msg in model.messages.iter() {
                let speaker = match msg.role {
                    ChatRole::Agent => "T3 Code",
                    ChatRole::User => "You",
                    ChatRole::System => "Status",
                };
                history = history.child(
                    message(p, speaker, &msg.text, msg.role == ChatRole::User)
                        .when_some(msg.scope.as_ref(), |d, scope| d.child(scope_tag(scope, p))),
                );
            }
            if !model.questions.is_empty() {
                history = history.child(question_card(&model.questions, p, emit));
            }
            if !model.note.is_empty() {
                let note = css::text(CAPTION, p.ink_dim, model.note.clone());
                history = history.child(note.a11y_live(true));
            }
            if !model.views.is_empty() {
                history = history.child(view_list(&model.views, p, emit));
            }
            if model.details_open {
                bottom = bottom.child(css::text(CAPTION, p.ink_dim, "Thread details open"));
            } else {
                if let Some(target) = &model.target {
                    bottom = bottom.child(div().px(px(9.)).py(px(5.)).bg(p.surface_selected).rounded(px(6.))
                        .child(css::ellipsized(CAPTION.bold(),p.ink,target.clone())));
                }
                if let Some(path) = &model.preview {
                    bottom = bottom.child(row()
                        .child(img(path.clone()).w(px(100.)).h(px(56.)))
                        .child(action("chat-remove-preview","Remove preview",false,true,p,click(emit,Action::ChatRemovePreview))));
                }
                let text_for_send = draft_text.to_owned();
                let emit_send = emit.clone();
                bottom = bottom.child(
                    row()
                        // The pending canvas already shows the initial build's sweep.
                        .when(model.thread_busy && !model.discovering, |d| {
                            d.child(ActivityPattern::Dots.decoration(px(16.), p.accent))
                        })
                        .child(div().flex_1().min_w(px(0.)).child(
                            css::ellipsized(
                                CAPTION,
                                if model.thread_failed { p.error } else { p.accent },
                                model.thread_status.clone(),
                            )
                            .a11y_busy(model.thread_busy)
                            .a11y_live(true),
                        ))
                        .when(model.can_stop, |d| {
                            d.child(action(
                                "chat-stop",
                                "Stop",
                                false,
                                true,
                                p,
                                click(emit, Action::ChatStop),
                            ))
                        }),
                );
                if let Some(input) = composer_input {
                    let input = composer(input, p);
                    bottom = bottom.child(match &model.scope {
                        Some(scope) => div()
                            .flex()
                            .flex_col()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(if scope.views.is_empty() {
                                p.border_strong
                            } else {
                                p.accent
                            })
                            .child(scope_bar(scope, p, emit))
                            .child(input.border_color(p.ground)),
                        None => div().child(input),
                    });
                }
                bottom = bottom.child(
                    row()
                        .child(
                            div().flex_1().min_w(px(0.)).child(css::text(
                                CAPTION,
                                p.ink_dim,
                                if model.reach.is_empty() {
                                    "Ctrl + Enter"
                                } else {
                                    model.reach.as_str()
                                },
                            )),
                        )
                        .child(
                            action(
                                "chat-send",
                                if model.send_label.is_empty() {
                                    "Send"
                                } else {
                                    model.send_label.as_str()
                                },
                                true,
                                !draft_text.trim().is_empty(),
                                p,
                                move |_, win, app| {
                                    emit_send(Action::ChatSend(text_for_send.clone()), win, app);
                                },
                            )
                            .a11y_tooltip("Send (Ctrl+Enter)"),
                        ),
                );
            }
        }
    }

    if model.has_apps
        && matches!(
            model.step,
            ChatStep::Design | ChatStep::Brief | ChatStep::Review
        )
    {
        let label = if model.preview_requested {
            "Show apps"
        } else {
            "Show preview"
        };
        header = header.child(action(
            "chat-toggle-preview",
            label,
            false,
            true,
            p,
            click(emit, Action::ChatTogglePreview),
        ));
    }

    div()
        .id("workbench-chat")
        .a11y_role(AccessibilityRole::Region)
        .a11y_name("App conversation")
        .w(px(model.width))
        .flex_shrink_0()
        .h_full()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .bg(p.rail)
        .border_r_1()
        .border_color(p.border)
        .overflow_hidden()
        .child(header)
        .child(history)
        .child(bottom)
}
