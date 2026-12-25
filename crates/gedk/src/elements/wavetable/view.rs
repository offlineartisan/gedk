//! The element: header, list, display and what the pointer and keys do to them.

use std::cell::{Cell, RefCell};
use std::f32::consts::TAU;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gedk_platform::{AccessibilityRole, CursorShape, Modifiers};

use super::impulse::ImpulseResponse;
use super::scene::{self, Camera, Scene};
use super::style::WavetableStyle;
use super::table::{Cycle, Wavetable, lerp};
use crate::app::App;
use crate::color::{Rgba, transparent_black};
use crate::dispatch::{
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ScrollWheelEvent,
};
use crate::element::{AnyElement, Component, ElementId, IntoElement, RenderOnce};
use crate::elements::{Div, TextElement, canvas, div, uniform_list};
use crate::focus::FocusHandle;
use crate::geometry::{Bounds, Pixels, point, px, relative};
use crate::path::{PathBuilder, PathStyle, StrokeOptions};
use crate::scroll::ScrollHandle;
use crate::style::{StyleRefinement, Styled};
use crate::window::Window;

const HEADER: f32 = 25.0;
const ROW: f32 = 24.0;
const MORPH: f32 = 0.24;
/// How long the sweep waits after the frame was set by hand.
const REST: Duration = Duration::from_millis(1500);
const TYPEAHEAD: Duration = Duration::from_millis(900);

/// What a [`Picker`] shows: rows of points from front to back. Positions are 0 to 1.
pub trait Landscape: Clone + 'static {
    /// Shown when there is nothing to pick from.
    const EMPTY: &'static str;
    /// What dragging changes.
    const CONTROL: &'static str;
    /// The position until one is set.
    const HOME: f32;
    /// The level that the lit row is shaded down or up to.
    const GROUND: f32;
    /// Whether positions are moments in time and the set one is where the sound ends. Then it
    /// starts at the back and comes to the front, what is not used is dimmed, and the light
    /// runs up to the end again and again. Otherwise the light goes through all of it and back.
    const ENDS: bool;

    fn name(&self) -> &str;
    fn group_name(&self) -> &str;
    fn same(&self, other: &Self) -> bool;
    /// Front to back.
    fn rows(&self) -> &[Cycle];
    fn cycle(&self, position: f32) -> Cycle;
    /// How many steps the wheel or the keys take from one end to the other.
    fn steps(&self) -> usize;
    /// The time of one sweep, unless the caller sets one.
    fn sweep(&self) -> Duration;
    fn thumbnail(&self) -> Cycle;
    /// Shown behind the name in the list.
    fn detail(&self) -> Option<String>;
    fn readout(&self, position: f32) -> String;
    /// Value, least, greatest and step, for assistive technology.
    fn numeric(&self, position: f32) -> [f64; 4];
}

type OnSelect = Rc<dyn Fn(usize, &mut Window, &mut App)>;
type OnPosition = Rc<dyn Fn(f32, &mut Window, &mut App)>;
type OnGesture = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// Picks one of `tables` and shows it. The caller owns the selection.
///
/// Drag up or down on the display, or turn the wheel, to move through the frames of the table.
/// The arrows of the header, or the wheel over it, step through the tables, and its name opens
/// a list.
///
/// ```no_run
/// # use gedk::prelude::*;
/// # struct Osc { tables: std::rc::Rc<[Wavetable]>, table: usize, position: f32 }
/// # impl Render for Osc {
/// fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
///     wavetable("osc-a", &self.tables, self.table)
///         .position(self.position)
///         .on_select(cx.value_listener(|osc, table, _, cx| { osc.table = table; cx.notify() }))
///         .on_position(cx.value_listener(|osc, p, _, cx| { osc.position = p; cx.notify() }))
///         .w(px(320.))
///         .h(px(200.))
/// }
/// # }
/// ```
pub fn wavetable(
    id: impl Into<ElementId>,
    tables: &Rc<[Wavetable]>,
    selected: usize,
) -> WavetableView {
    Picker::new(id, tables, selected, "Wavetable")
}

/// Picks one of `responses` and shows how it decays: low to high notes from left to right, and
/// time from the back to the front. The caller owns the selection.
///
/// Pull the end of the response up or down on the display, or turn the wheel, to set how much
/// of it is used.
/// The header and list work as in [`wavetable`].
///
/// ```no_run
/// # use gedk::prelude::*;
/// # struct Reverb { spaces: std::rc::Rc<[ImpulseResponse]>, space: usize, length: f32 }
/// # impl Render for Reverb {
/// fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
///     impulse_response("space", &self.spaces, self.space)
///         .length(self.length)
///         .on_select(cx.value_listener(|v: &mut Self, i, _, cx| { v.space = i; cx.notify() }))
///         .on_length(cx.value_listener(|v: &mut Self, l, _, cx| { v.length = l; cx.notify() }))
///         .w(px(320.))
///         .h(px(200.))
/// }
/// # }
/// ```
pub fn impulse_response(
    id: impl Into<ElementId>,
    responses: &Rc<[ImpulseResponse]>,
    selected: usize,
) -> ImpulseResponseView {
    Picker::new(id, responses, selected, "Impulse response")
}

/// See [`wavetable`].
pub type WavetableView = Picker<Wavetable>;
/// See [`impulse_response`].
pub type ImpulseResponseView = Picker<ImpulseResponse>;

#[derive(Clone, Copy)]
enum Sweep {
    Natural,
    Every(Duration),
    Off,
}

/// The element behind [`wavetable`] and [`impulse_response`]. It fills its parent unless it is
/// given a size.
pub struct Picker<T: Landscape> {
    id: ElementId,
    tables: Rc<[T]>,
    selected: usize,
    position: f32,
    reset: f32,
    live: Option<f32>,
    sweep: Sweep,
    look: Option<WavetableStyle>,
    camera: Camera,
    label: String,
    on_select: Option<OnSelect>,
    on_position: Option<OnPosition>,
    on_gesture: Option<OnGesture>,
    layout: StyleRefinement,
}

impl Picker<Wavetable> {
    /// The frame the control is set to: 0 is the first of the table, 1 the last.
    pub fn position(mut self, position: f32) -> Self {
        self.position = unit(position);
        self
    }

    /// Where a double click puts the position. Zero unless set.
    pub fn reset_position(mut self, position: f32) -> Self {
        self.reset = unit(position);
        self
    }

    /// Called with the new position. Without it, the position cannot be changed.
    pub fn on_position(mut self, f: impl Fn(f32, &mut Window, &mut App) + 'static) -> Self {
        self.on_position = Some(Rc::new(f));
        self
    }
}

impl Picker<ImpulseResponse> {
    /// How much of the response is used, from its start: 1, unless set, is all of it. The view
    /// dims the rest. Cutting the samples is up to the caller.
    pub fn length(mut self, length: f32) -> Self {
        self.position = unit(length);
        self
    }

    /// Called with the new length. Without it, the length cannot be changed.
    pub fn on_length(mut self, f: impl Fn(f32, &mut Window, &mut App) + 'static) -> Self {
        self.on_position = Some(Rc::new(f));
        self
    }
}

impl<T: Landscape> Picker<T> {
    fn new(id: impl Into<ElementId>, tables: &Rc<[T]>, selected: usize, label: &str) -> Self {
        Self {
            id: id.into(),
            tables: Rc::clone(tables),
            selected,
            position: T::HOME,
            reset: T::HOME,
            live: None,
            sweep: Sweep::Natural,
            look: None,
            camera: Camera {
                yaw: 28_f32.to_radians(),
                pitch: 32_f32.to_radians(),
            },
            label: label.into(),
            on_select: None,
            on_position: None,
            on_gesture: None,
            layout: StyleRefinement::default(),
        }
    }

    /// What sounds now: the position after modulation, or how far into the response a sound is.
    /// The light follows it instead of sweeping. `None`, when nothing plays, sweeps again.
    pub fn live(mut self, position: Option<f32>) -> Self {
        self.live = position.map(unit);
        self
    }

    /// The time of one sweep. Unless set, eight seconds through a wavetable and back, and as
    /// long as a response sounds.
    pub fn sweep(mut self, period: Duration) -> Self {
        self.sweep = Sweep::Every(period.max(Duration::from_secs(1)));
        self
    }

    /// Lights the set position without sweeping.
    pub fn still(mut self) -> Self {
        self.sweep = Sweep::Off;
        self
    }

    /// The look of a design system. Without one the view takes its colours from the theme.
    pub fn look(mut self, look: WavetableStyle) -> Self {
        self.look = Some(look);
        self
    }

    /// Angles in degrees: `yaw` turns the table to the side, `pitch` looks down on it.
    pub fn camera(mut self, yaw: f32, pitch: f32) -> Self {
        self.camera = Camera {
            yaw: yaw.to_radians(),
            pitch: pitch.to_radians(),
        };
        self
    }

    /// Names the control for assistive technology, such as "Oscillator A wavetable".
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    /// Called with the index of the table to show. Without it, tables cannot be changed.
    pub fn on_select(mut self, f: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(f));
        self
    }

    /// Called with `true` before the display changes its value and `false` after it. Plugin
    /// hosts need both to record automation.
    pub fn on_gesture(mut self, f: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_gesture = Some(Rc::new(f));
        self
    }
}

impl<T: Landscape> Styled for Picker<T> {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.layout
    }
}

impl<T: Landscape> IntoElement for Picker<T> {
    type Element = Component<Self>;
    fn into_element(self) -> Self::Element {
        Component::new(self)
    }
}

fn unit(x: f32) -> f32 {
    if x.is_finite() {
        x.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// What the view remembers between frames.
struct State<T> {
    /// The latest values, which events use that arrive before the next redraw.
    selected: Cell<usize>,
    position: Cell<f32>,
    /// Height of the pointer when it last moved the frame.
    drag: Cell<Option<f32>>,
    wheel: Cell<[f32; 2]>,
    /// The table to go back to on Escape, while the list is open.
    open: Cell<Option<usize>>,
    scroll: ScrollHandle,
    typed: RefCell<(String, Option<Instant>)>,
    motion: RefCell<Motion<T>>,
}

struct Motion<T> {
    table: Option<T>,
    rows: Vec<Cycle>,
    /// What was on screen when the table changed, and when that was.
    from: Option<(Vec<Cycle>, Instant)>,
    /// The sweep starts at this time and phase.
    sweep: Option<(Instant, f32)>,
    at: f32,
    painted: Option<Instant>,
}

impl<T> Default for State<T> {
    fn default() -> Self {
        Self {
            selected: Cell::default(),
            position: Cell::default(),
            drag: Cell::default(),
            wheel: Cell::default(),
            open: Cell::default(),
            scroll: ScrollHandle::default(),
            typed: RefCell::default(),
            motion: RefCell::new(Motion {
                table: None,
                rows: Vec::new(),
                from: None,
                sweep: None,
                at: 0.0,
                painted: None,
            }),
        }
    }
}

impl<T: Landscape> State<T> {
    /// Lets the display rest at the set position before it sweeps on from there.
    fn rest(&self, now: Instant) {
        self.motion.borrow_mut().sweep = Some((now + REST, Self::phase(self.position.get())));
    }

    /// Where the sweep is at the set position.
    fn phase(set: f32) -> f32 {
        if T::ENDS {
            0.0
        } else {
            (1.0 - 2.0 * set).clamp(-1.0, 1.0).acos() / TAU
        }
    }
}

/// `rows` sampled at `at`, 0 to 1.
fn sample(rows: &[Cycle], at: f32) -> Cycle {
    let at = at * (rows.len() - 1) as f32;
    let i = at as usize;
    if i + 1 < rows.len() {
        lerp(&rows[i], &rows[i + 1], at.fract())
    } else {
        rows[i]
    }
}

struct Show<T> {
    table: T,
    live: Option<f32>,
    sweep: Sweep,
    camera: Camera,
    look: WavetableStyle,
}

impl<T: Landscape> Show<T> {
    fn paint(&self, state: &State<T>, bounds: Bounds<Pixels>, window: &mut Window) {
        let mask = Bounds::from_rect(window.scene().current_content_mask().bounds);
        if bounds.intersect(mask).is_empty() {
            return;
        }
        let now = window.animation_time();
        let calm = window.prefers_reduced_motion();
        let set = state.position.get();
        let mut motion = state.motion.borrow_mut();
        let motion = &mut *motion;

        if !motion.table.as_ref().is_some_and(|t| t.same(&self.table)) {
            let shown = std::mem::replace(&mut motion.rows, self.table.rows().to_vec());
            motion.from = (!calm && !shown.is_empty()).then_some((shown, now));
            motion.table = Some(self.table.clone());
        }
        let progress = |since: Instant| now.saturating_duration_since(since).as_secs_f32() / MORPH;
        motion
            .from
            .take_if(|(_, since)| calm || progress(*since) >= 1.0);
        let morph = motion
            .from
            .as_ref()
            .map(|(from, since)| (from, 1.0 - (1.0 - progress(*since)).powi(3)));
        let mut moving = morph.is_some();

        let several = self.table.steps() > 0;
        let period = match self.sweep {
            Sweep::Natural => Some(self.table.sweep()),
            Sweep::Every(period) => Some(period),
            Sweep::Off => None,
        };
        let sweeps = !calm && state.drag.get().is_none() && several;
        let target = match (self.live, period.filter(|_| sweeps)) {
            (Some(live), _) => live,
            (None, Some(period)) => {
                moving = true;
                let start = || (now, State::<T>::phase(set));
                let (since, phase) = *motion.sweep.get_or_insert_with(start);
                let time = now.saturating_duration_since(since);
                let turn = (time.as_secs_f64() / period.as_secs_f64()).fract() as f32;
                if now < since {
                    set
                } else if T::ENDS {
                    // Stays at the end for a moment, as a sound does before it is played again.
                    (turn * 1.15).min(1.0) * set
                } else {
                    0.5 - 0.5 * (TAU * (phase + turn)).cos()
                }
            }
            (None, None) => set,
        };
        // A step of the wheel or a block of modulation glides instead of jumping.
        let pace = motion.painted.map_or(1.0, |last| {
            1.0 - (-now.saturating_duration_since(last).as_secs_f32() / 0.035).exp()
        });
        motion.at += (target - motion.at) * if calm { 1.0 } else { pace };
        if (target - motion.at).abs() < 1e-3 {
            motion.at = target;
        } else {
            moving = true;
        }
        motion.painted = Some(now);

        let blended: Option<Vec<Cycle>> = morph.map(|(from, t)| {
            let last = (motion.rows.len() - 1).max(1) as f32;
            let rows = motion.rows.iter().enumerate();
            rows.map(|(i, row)| lerp(&sample(from, i as f32 / last), row, t))
                .collect()
        });
        let depth = |at: f32| match (several, T::ENDS) {
            (false, _) => 0.0,
            (true, false) => at,
            (true, true) => 1.0 - at,
        };
        let cycle = |at: f32| {
            let cycle = self.table.cycle(at);
            match morph {
                Some((from, t)) => lerp(&sample(from, depth(at)), &cycle, t),
                None => cycle,
            }
        };
        let (hot, set_cycle) = (cycle(motion.at), cycle(set));
        let scene = Scene {
            rows: blended.as_deref().unwrap_or(&motion.rows),
            hot: &hot,
            hot_at: depth(motion.at),
            set: ((motion.at - set).abs() > 0.02 && several).then_some((&set_cycle, depth(set))),
            ground: T::GROUND,
            used: if T::ENDS { depth(set) } else { 0.0 },
        };
        scene::paint(window, bounds, self.camera, &self.look, &scene);
        if moving {
            window.request_animation_frame();
        }
    }
}

/// A small filled triangle. The arrows of a font differ too much between systems.
fn triangle(color: Rgba, corners: [[f32; 2]; 3]) -> Div {
    div().w(px(8.0)).h(px(8.0)).child(
        canvas(move |b, window, _| {
            let mut path = PathBuilder::fill();
            for (i, [x, y]) in corners.into_iter().enumerate() {
                let p = point(b.origin.x + px(x), b.origin.y + px(y));
                if i == 0 {
                    path.move_to(p);
                } else {
                    path.line_to(p);
                }
            }
            path.close();
            window.paint_path_builder(&mut path, color);
        })
        .size_full(),
    )
}

enum Entry {
    Group(String),
    Table(usize),
}

fn entries<T: Landscape>(tables: &[T]) -> Vec<Entry> {
    let mut out = Vec::with_capacity(tables.len());
    let mut group = "";
    for (i, table) in tables.iter().enumerate() {
        if table.group_name() != group {
            group = table.group_name();
            if !group.is_empty() {
                out.push(Entry::Group(group.into()));
            }
        }
        out.push(Entry::Table(i));
    }
    out
}

/// Puts the row of `table` in view. A heading right above it comes along.
fn reveal<T: Landscape>(state: &State<T>, tables: &[T], table: usize) {
    let list = entries(tables);
    let Some(row) = list
        .iter()
        .position(|e| matches!(e, Entry::Table(i) if *i == table))
    else {
        return;
    };
    if state.scroll.viewport_size().height.0 <= 0.0 {
        // The list has no height before it first opens. Leave some of what is above in view.
        let above = row.saturating_sub(2) as f32 * ROW;
        return state.scroll.set_offset(point(px(0.0), px(above)));
    }
    if row > 0 && matches!(list[row - 1], Entry::Group(_)) {
        state.scroll.scroll_to_item(row - 1, px(ROW));
    }
    state.scroll.scroll_to_item(row, px(ROW));
}

fn row_key(id: &ElementId, table: usize) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    ("wavetable-row", id, table).hash(&mut hash);
    hash.finish()
}

impl<T: Landscape> RenderOnce for Picker<T> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = window.theme(cx);
        let look = self
            .look
            .unwrap_or_else(|| WavetableStyle::from_theme(&theme));
        let state = window
            .keyed_state(&[&self.id], || Rc::new(State::<T>::default()))
            .clone();
        let mut focus = |part: &'static str| {
            let path = [&self.id, &ElementId::from(part)];
            window.keyed_state(&path, FocusHandle::new).clone()
        };
        let (name_focus, view_focus) = (focus("name"), focus("view"));

        let mut root = div();
        *root.style() = self.layout.clone();
        if self.layout.size.width.is_none() {
            root = root.w_full();
        }
        if self.layout.size.height.is_none() {
            root = root.h_full();
        }
        let root = root
            .id(self.id.clone())
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(look.radius))
            .bg(look.well)
            .text_color(look.ink)
            .text_size(px(11.0));
        let Some(table) = self
            .tables
            .get(self.selected.min(self.tables.len().saturating_sub(1)))
            .cloned()
        else {
            return root.items_center().justify_center().child(T::EMPTY);
        };
        let selected = self.selected.min(self.tables.len() - 1);
        state.selected.set(selected);
        if (state.position.get() - self.position).abs() > 1e-6 {
            state.position.set(self.position);
            state.rest(window.animation_time());
        }
        let open = state.open.get().is_some() && self.on_select.is_some();

        // Every way to change the table or the position ends in one of these two.
        let select: Option<OnSelect> = self.on_select.clone().map(|f| {
            let (state, tables) = (Rc::clone(&state), Rc::clone(&self.tables));
            Rc::new(move |i: usize, win: &mut Window, app: &mut App| {
                if i != state.selected.get() && i < tables.len() {
                    state.selected.set(i);
                    if state.open.get().is_some() {
                        reveal(&state, &tables, i);
                    }
                    f(i, win, app);
                    win.mark_dirty();
                }
            }) as OnSelect
        });
        let set: Option<OnPosition> = self.on_position.clone().map(|f| {
            let state = Rc::clone(&state);
            Rc::new(move |p: f32, win: &mut Window, app: &mut App| {
                let p = unit(p);
                if p != state.position.get() {
                    state.position.set(p);
                    state.rest(win.animation_time());
                    f(p, win, app);
                    win.mark_dirty();
                }
            }) as OnPosition
        });

        let gesture = self
            .on_gesture
            .clone()
            .unwrap_or_else(|| Rc::new(|_, _, _| {}));
        let header = header(
            &self,
            &table,
            &look,
            &state,
            select.clone(),
            &name_focus,
            open,
        );
        let display = display(&self, &table, &look, &state, set, gesture, &view_focus);
        let mut stage = div()
            .relative()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .child(display);
        if let (true, Some(select)) = (open, select) {
            stage = stage.child(list(&self, &look, &state, select, &name_focus));
        }
        root.child(header).child(stage)
    }
}

fn header<T: Landscape>(
    view: &Picker<T>,
    table: &T,
    look: &WavetableStyle,
    state: &Rc<State<T>>,
    select: Option<OnSelect>,
    focus: &FocusHandle,
    open: bool,
) -> Div {
    let look = *look;
    let count = view.tables.len();
    let name = TextElement::new(look.print(table.name()))
        .nowrap()
        .truncate()
        .decorative();
    let mut title = div()
        .id("wavetable-name")
        .flex()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .px(px(6.0))
        .border_1()
        .border_color(transparent_black())
        .rounded(px(look.radius.min(4.0)))
        .a11y_name(view.label.clone())
        .a11y_value(table.name().to_owned())
        .child(div().min_w(px(0.0)).child(name));
    let bar = div()
        .id("wavetable-header")
        .flex()
        .flex_shrink_0()
        .items_center()
        .w_full()
        .h(px(HEADER))
        .border_b_1()
        .border_color(look.dim.opacity(0.5));
    let Some(select) = select else {
        return bar.child(title.a11y_role(AccessibilityRole::StaticText));
    };

    let toggle = {
        let (state, tables) = (Rc::clone(state), Rc::clone(&view.tables));
        Rc::new(move |win: &mut Window| {
            let next = state.open.get().is_none().then(|| state.selected.get());
            state.open.set(next);
            if let Some(i) = next {
                reveal(&state, &tables, i);
            }
            win.mark_dirty();
        })
    };
    let click = Rc::clone(&toggle);
    let keys = {
        let (state, tables, select) = (
            Rc::clone(state),
            Rc::clone(&view.tables),
            Rc::clone(&select),
        );
        move |ev: &KeyDownEvent, win: &mut Window, app: &mut App| {
            let (at, last) = (state.selected.get(), tables.len() - 1);
            let open = state.open.get();
            let modifiers = ev.keystroke.modifiers;
            if modifiers.intersects(Modifiers::CTRL | Modifiers::ALT | Modifiers::META) {
                return;
            }
            let typing = state.typed.borrow().1.is_some_and(|since| {
                win.animation_time().saturating_duration_since(since) < TYPEAHEAD
            });
            match ev.keystroke.key.as_str() {
                "down" => select((at + 1).min(last), win, app),
                "up" => select(at.saturating_sub(1), win, app),
                "pagedown" => select((at + 8).min(last), win, app),
                "pageup" => select(at.saturating_sub(8), win, app),
                "home" => select(0, win, app),
                "end" => select(last, win, app),
                "escape" => {
                    let Some(before) = open else { return };
                    select(before, win, app);
                    state.open.set(None);
                    win.mark_dirty();
                }
                "enter" => toggle(win),
                "space" | " " if !typing => toggle(win),
                key => {
                    let text = ev.keystroke.key_char.as_deref().unwrap_or(match key {
                        "space" => " ",
                        key => key,
                    });
                    if text.chars().count() != 1 || text.chars().any(char::is_control) {
                        return;
                    }
                    let mut typed = state.typed.borrow_mut();
                    if !typing {
                        typed.0.clear();
                    }
                    typed.0.push_str(&text.to_lowercase());
                    typed.1 = Some(win.animation_time());
                    let wanted = typed.0.clone();
                    drop(typed);
                    // The first letter moves on to the next match, further ones narrow it down.
                    let skip = usize::from(wanted.chars().count() == 1);
                    let found = (0..tables.len())
                        .map(|i| (at + skip + i) % tables.len())
                        .find(|i| tables[*i].name().to_lowercase().starts_with(&wanted));
                    if let Some(i) = found {
                        select(i, win, app);
                    }
                }
            }
            win.stop_propagation();
        }
    };
    let blurred = Rc::clone(state);
    title = title
        .cursor_pointer()
        .track_focus(focus)
        .hover(move |s| s.bg(look.ink.opacity(0.08)))
        .focus(move |s| s.border_color(look.hot))
        .a11y_role(AccessibilityRole::ComboBox)
        .a11y_expanded(open)
        .on_click(move |_, win, _| click(win))
        .on_key_down(keys)
        .on_blur(move |win, _| {
            if blurred.open.take().is_some() {
                win.mark_dirty();
            }
        })
        .child(triangle(
            look.caption(),
            [[0.5, 2.0], [7.5, 2.0], [4.0, 6.0]],
        ));
    if open {
        title = title.a11y_active_descendant(row_key(&view.id, state.selected.get()));
    }

    let step = |id: &'static str, label: &str, by: usize, corners| {
        let (state, select) = (Rc::clone(state), Rc::clone(&select));
        div()
            .id(id)
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .w(px(HEADER))
            .h_full()
            .cursor_pointer()
            .hover(move |s| s.bg(look.ink.opacity(0.08)))
            .active(move |s| s.bg(look.ink.opacity(0.16)))
            .a11y_role(AccessibilityRole::Button)
            .a11y_name(format!("{label}, {}", view.label))
            .on_click(move |_, win, app| select((state.selected.get() + by) % count, win, app))
            .child(triangle(look.ink, corners))
    };
    let (state, tables) = (Rc::clone(state), Rc::clone(&view.tables));
    let wheel_select = Rc::clone(&select);
    bar.pointer_focus(focus)
        .on_scroll_wheel(move |ev, win, app| {
            let steps = wheel_steps(&state, 0, ev);
            if steps != 0 {
                let at = state.selected.get() as i32 - steps;
                wheel_select(at.clamp(0, tables.len() as i32 - 1) as usize, win, app);
            }
            win.stop_propagation();
        })
        .child(step(
            "wavetable-previous",
            "Previous",
            count - 1,
            [[6.5, 0.0], [6.5, 8.0], [1.0, 4.0]],
        ))
        .child(title)
        .child(step(
            "wavetable-next",
            "Next",
            1,
            [[1.5, 0.0], [1.5, 8.0], [7.0, 4.0]],
        ))
}

/// Whole notches of the wheel, up positive. A trackpad adds up to one every 24 pixels.
fn wheel_steps<T>(state: &State<T>, axis: usize, ev: &ScrollWheelEvent) -> i32 {
    let mut left = state.wheel.get();
    // Scroll offsets grow downwards.
    left[axis] -= ev.delta.pixel_delta(px(24.0)).y.0 / 24.0;
    let steps = left[axis].trunc();
    left[axis] -= steps;
    state.wheel.set(left);
    steps as i32
}

fn list<T: Landscape>(
    view: &Picker<T>,
    look: &WavetableStyle,
    state: &Rc<State<T>>,
    select: OnSelect,
    focus: &FocusHandle,
) -> Div {
    let look = *look;
    let (tables, id, scroll) = (
        Rc::clone(&view.tables),
        view.id.clone(),
        state.scroll.clone(),
    );
    let state = Rc::clone(state);
    let rows = entries(&tables);
    let count = rows.len();
    let current = state.selected.get();
    let items = move |range: std::ops::Range<usize>, _: &mut Window, _: &mut App| {
        range
            .map(|row| -> AnyElement {
                let line = div()
                    .flex()
                    .items_center()
                    .w_full()
                    .h(px(ROW))
                    .gap(px(8.0))
                    .pl(px(8.0))
                    // Clear of the scrollbar.
                    .pr(px(16.0));
                let i = match &rows[row] {
                    Entry::Group(name) => {
                        let name = TextElement::new(look.print(name)).nowrap().truncate();
                        return line
                            .text_size(px(10.0))
                            .text_color(look.caption())
                            .child(div().min_w(px(0.0)).child(name))
                            .into_any_element();
                    }
                    Entry::Table(i) => *i,
                };
                let chosen = i == current;
                let (select, state) = (Rc::clone(&select), Rc::clone(&state));
                let wave = tables[i].clone();
                let name = TextElement::new(look.print(tables[i].name()))
                    .nowrap()
                    .truncate()
                    .decorative();
                let ink = if chosen {
                    look.hot
                } else {
                    look.ink.opacity(0.7)
                };
                line.id(("wavetable-row", i))
                    .cursor_pointer()
                    .bg(look.ink.opacity(if chosen { 0.14 } else { 0.0 }))
                    .hover(move |s| s.bg(look.ink.opacity(0.09)))
                    .a11y_role(AccessibilityRole::ListBoxOption)
                    .a11y_key(row_key(&id, i))
                    .a11y_name(tables[i].name().to_owned())
                    .a11y_selected(chosen)
                    .on_click(move |ev, win, app| {
                        select(i, win, app);
                        if ev.click_count >= 2 {
                            state.open.set(None);
                            win.mark_dirty();
                        }
                    })
                    .child(
                        canvas(move |b, window, _| thumbnail(&wave, ink, b, window))
                            .w(px(28.0))
                            .h(px(12.0))
                            .flex_shrink_0(),
                    )
                    .child(div().flex_1().min_w(px(0.0)).child(name))
                    .children(tables[i].detail().map(|detail| {
                        div()
                            .flex_shrink_0()
                            .text_size(px(10.0))
                            .text_color(look.caption())
                            .child(TextElement::new(detail).nowrap().decorative())
                    }))
                    .into_any_element()
            })
            .collect()
    };
    div()
        .id("wavetable-list")
        .absolute()
        .left(px(0.0))
        .top(px(0.0))
        .h_full()
        .w(relative(0.5))
        .min_w(px(168.0))
        .max_w(px(260.0))
        .bg(look.well)
        .border_r_1()
        .border_color(look.dim.opacity(0.5))
        .a11y_role(AccessibilityRole::ListBox)
        .a11y_name(view.label.clone())
        // Keeps the keys on the name. Losing the focus would close the list.
        .pointer_focus(focus)
        .on_mouse_down(MouseButton::Left, |_, win, _| win.stop_propagation())
        // At the end of the list the wheel must not reach the display behind it.
        .on_scroll_wheel(|_, win, _| win.stop_propagation())
        .child(
            uniform_list("wavetable-rows", count, items)
                .item_height(px(ROW))
                .track_scroll(&scroll)
                .scrollbar_colors(look.ink.opacity(0.08), look.ink.opacity(0.45))
                .size_full(),
        )
}

fn thumbnail<T: Landscape>(table: &T, ink: Rgba, b: Bounds<Pixels>, window: &mut Window) {
    let cycle = table.thumbnail();
    let mut path = PathBuilder::stroke(px(1.0)).with_style(PathStyle::Stroke(StrokeOptions {
        line_width: 1.0,
        ..Default::default()
    }));
    for (i, y) in cycle.iter().enumerate().step_by(4) {
        let p = point(
            b.origin.x + px(b.size.width.0 * i as f32 / (cycle.len() - 1) as f32),
            b.origin.y + px(b.size.height.0 * (0.5 - 0.45 * y)),
        );
        if i == 0 {
            path.move_to(p);
        } else {
            path.line_to(p);
        }
    }
    window.paint_path_builder(&mut path, ink);
}

fn display<T: Landscape>(
    view: &Picker<T>,
    table: &T,
    look: &WavetableStyle,
    state: &Rc<State<T>>,
    set: Option<OnPosition>,
    gesture: OnGesture,
    focus: &FocusHandle,
) -> Div {
    let look = *look;
    let steps = table.steps();
    let last = steps.max(1) as f32;
    let show = Show {
        table: table.clone(),
        live: view.live,
        sweep: view.sweep,
        camera: view.camera,
        look,
    };
    let painter = Rc::clone(state);
    let position = state.position.get();
    let readout = TextElement::new(table.readout(position))
        .nowrap()
        .decorative();
    let [value, least, most, by] = table.numeric(position);
    let area = div()
        .id("wavetable-view")
        .relative()
        .size_full()
        .p(px(10.0))
        .border_1()
        .border_color(transparent_black())
        .rounded(px(look.radius))
        .child(canvas(move |b, window, _| show.paint(&painter, b, window)).size_full())
        .child(
            div()
                .absolute()
                .left(px(6.0))
                .bottom(px(5.0))
                .px(px(2.0))
                .bg(look.well)
                .font_family("JetBrains Mono")
                .text_size(px(10.0))
                .text_color(look.caption())
                .child(readout),
        )
        .a11y_role(AccessibilityRole::Slider)
        .a11y_name(format!("{} {}", view.label, T::CONTROL))
        .a11y_numeric(value, least, most, by);
    let Some(set) = set.filter(|_| steps > 0) else {
        return area.a11y_disabled(true);
    };

    // One change that does not last, such as a key press.
    let once: OnPosition = {
        let (set, gesture) = (Rc::clone(&set), Rc::clone(&gesture));
        Rc::new(move |p, win, app| {
            gesture(true, win, app);
            set(p, win, app);
            gesture(false, win, app);
        })
    };
    // Moves by whole steps, and first onto one if the position is between two.
    let step: Rc<dyn Fn(i32, &mut Window, &mut App)> = {
        let (state, once) = (Rc::clone(state), Rc::clone(&once));
        Rc::new(move |by, win, app| {
            let at = (state.position.get() * last).round() + by as f32;
            let p = unit(at / last);
            if p != state.position.get() {
                once(p, win, app);
            }
        })
    };
    let end = {
        let (state, gesture) = (Rc::clone(state), Rc::clone(&gesture));
        Rc::new(move |win: &mut Window, app: &mut App| {
            if state.drag.take().is_some() {
                state.rest(win.animation_time());
                gesture(false, win, app);
                win.mark_dirty();
            }
        })
    };

    let down = {
        let (state, set, end) = (Rc::clone(state), Rc::clone(&set), Rc::clone(&end));
        let (focus, reset) = (focus.clone(), view.reset);
        move |ev: &MouseDownEvent, win: &mut Window, app: &mut App| {
            win.focus(&focus, app);
            let end = Rc::clone(&end);
            win.capture_pointer_with_on_cancel(move |win, app| end(win, app));
            if state.drag.replace(Some(ev.position.y.0)).is_none() {
                gesture(true, win, app);
            }
            if ev.click_count == 2 {
                set(reset, win, app);
            }
            win.mark_dirty();
            win.stop_propagation();
        }
    };
    let drag = Rc::clone(state);
    let keys = {
        let (step, once) = (Rc::clone(&step), Rc::clone(&once));
        let page = steps.div_ceil(8) as i32;
        move |ev: &KeyDownEvent, win: &mut Window, app: &mut App| {
            match ev.keystroke.key.as_str() {
                "up" | "right" => step(1, win, app),
                "down" | "left" => step(-1, win, app),
                "pageup" => step(page, win, app),
                "pagedown" => step(-page, win, app),
                "home" => once(0.0, win, app),
                "end" => once(1.0, win, app),
                _ => return,
            }
            win.stop_propagation();
        }
    };
    let wheel = Rc::clone(state);
    let (scroll, more, less) = (Rc::clone(&step), Rc::clone(&step), step);
    area.cursor(CursorShape::VSize)
        .track_focus(focus)
        .focus(move |s| s.border_color(look.hot))
        .on_mouse_down(MouseButton::Left, down)
        .on_mouse_move(move |ev: &MouseMoveEvent, win, app| {
            let Some(from) = drag.drag.get() else { return };
            if !win.dispatching_element_has_pointer_capture() {
                return;
            }
            drag.drag.set(Some(ev.position.y.0));
            let height = win
                .current_dispatch_bounds()
                .map_or(160.0, |b| b.size.height.0);
            let fine = if ev.modifiers.contains(Modifiers::SHIFT) {
                0.15
            } else {
                1.0
            };
            // A tall display does not need its whole height for the table.
            // The row that is set follows the pointer.
            let up = if T::ENDS { -1.0 } else { 1.0 };
            let by = up * (from - ev.position.y.0) / height.clamp(80.0, 240.0) * fine;
            set(drag.position.get() + by, win, app);
        })
        .on_mouse_up(MouseButton::Left, move |_, win, app| end(win, app))
        .on_scroll_wheel(move |ev, win, app| {
            let notches = wheel_steps(&wheel, 1, ev);
            if notches != 0 {
                scroll(notches, win, app);
            }
            win.stop_propagation();
        })
        .on_key_down(keys)
        .on_a11y_set_numeric_value(move |v, win, app| {
            once(((v - least) / (most - least)) as f32, win, app)
        })
        .on_a11y_increment(move |win, app| more(1, win, app))
        .on_a11y_decrement(move |win, app| less(-1, win, app))
}
