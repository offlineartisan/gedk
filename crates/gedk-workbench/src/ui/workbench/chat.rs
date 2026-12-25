//! The left dock owns the draft. Only the final build action starts an agent run.
use super::scope::{self, Choice, Scope};
use super::{
    chat_view, css, palette,
    protocol::{
        self, ChatChoice, ChatMessage, ChatModel, ChatQuestion, ChatRelease, ChatRole, ChatScope,
        ChatStep, ChatView, Emit,
    },
    rail, DeskPalette, Ty, Workbench,
};
use crate::workbench::canvas::{DesktopPlatform, FrameRecord, ReleaseTarget};
use crate::workbench::project::AppPlan;
use gedk::{prelude::*, AnyElement};
use std::rc::Rc;
mod gallery;
pub(super) use gallery::Board;
use gallery::Gallery;

pub(super) const WIDTH: f32 = chat_view::WIDTH;
const BODY: Ty = Ty::sans_ui(14., 1.45);
const CAPTION: Ty = Ty::sans_ui(12., 1.4);

use chat_view::DESIGNS;

/// One instrument drawn in one design system, in each layout its release offers.
enum Study {
    Plugin { window: &'static [u8], live: &'static [u8] },
    Desktop { linux: &'static [u8], macos: &'static [u8], windows: &'static [u8] },
}

impl Study {
    fn picture(&self, release: ReleaseTarget) -> &'static [u8] {
        match (self, release) {
            (Self::Plugin { live, .. }, ReleaseTarget::AudioPlugin { live_height: true }) => live,
            (Self::Plugin { window, .. }, _) => window,
            (Self::Desktop { macos, .. }, ReleaseTarget::DesktopApp { platform: DesktopPlatform::MacOs }) => macos,
            (Self::Desktop { windows, .. }, ReleaseTarget::DesktopApp { platform: DesktopPlatform::Windows }) => windows,
            (Self::Desktop { linux, .. }, _) => linux,
        }
    }
}

macro_rules! preview {
    ($maker:literal, $product:literal, $layout:literal) => {
        include_bytes!(concat!(
            "../../../../../musicians/panels/previews/",
            $maker,
            "-",
            $product,
            "-",
            $layout,
            ".png"
        ))
    };
}

macro_rules! plugin {
    ($maker:literal, $product:literal) => {
        Study::Plugin {
            window: preview!($maker, $product, "window"),
            live: preview!($maker, $product, "live"),
        }
    };
}

macro_rules! desktop {
    ($maker:literal, $product:literal) => {
        Study::Desktop {
            linux: preview!($maker, $product, "linux"),
            macos: preview!($maker, $product, "macos"),
            windows: preview!($maker, $product, "windows"),
        }
    };
}

macro_rules! studies {
    (
        audio: [$(($slug:literal, $id:literal, $name:literal, $guide:literal, $colors:expr),)*]
        desktop: [$(($dslug:literal, $did:literal, $dname:literal, $dafter:literal, $dguide:literal, $dcolors:expr),)*]
    ) => {
        const STUDIES: &[[Study; 3]] = &[
            $([plugin!($slug, "spool"), plugin!($slug, "voicing"), plugin!($slug, "calltime")],)*
            $([desktop!($dslug, "spool"), desktop!($dslug, "voicing"), desktop!($dslug, "calltime")],)*
        ];
    };
}
chat_view::with_designs!(studies);

pub(super) fn to_chat_release(r: ReleaseTarget) -> ChatRelease {
    match r {
        ReleaseTarget::DesktopApp { platform } => ChatRelease::DesktopApp {
            platform: match platform {
                DesktopPlatform::Linux => protocol::DesktopPlatform::Linux,
                DesktopPlatform::MacOs => protocol::DesktopPlatform::MacOs,
                DesktopPlatform::Windows => protocol::DesktopPlatform::Windows,
            },
        },
        ReleaseTarget::AudioPlugin { live_height } => ChatRelease::AudioPlugin { live_height },
    }
}

pub(super) fn from_chat_release(r: ChatRelease) -> ReleaseTarget {
    match r {
        ChatRelease::DesktopApp { platform } => ReleaseTarget::DesktopApp {
            platform: match platform {
                protocol::DesktopPlatform::Linux => DesktopPlatform::Linux,
                protocol::DesktopPlatform::MacOs => DesktopPlatform::MacOs,
                protocol::DesktopPlatform::Windows => DesktopPlatform::Windows,
            },
        },
        ChatRelease::AudioPlugin { live_height } => ReleaseTarget::AudioPlugin { live_height },
    }
}

impl ReleaseTarget {
    pub(super) fn valid(self) -> bool {
        true
    }

    pub(super) fn summary(self) -> &'static str {
        to_chat_release(self).summary()
    }

    fn guidance(self) -> String {
        match self {
            Self::DesktopApp { platform } => {
                let chrome = match platform {
                    DesktopPlatform::Linux => "Follow GNOME and KDE conventions: a 38 px client-side header bar carries the main actions at its left, then a menu button and round minimize, maximize and close buttons at its right. No in-window menu bar.",
                    DesktopPlatform::MacOs => "Follow macOS conventions: close, minimize and zoom traffic lights at the top left of a full-height sidebar, and a 38 px toolbar unified with the title bar, actions at its left and readouts at its right. The menu bar belongs to the system, so draw none; show Cmd shortcuts in tooltips.",
                    DesktopPlatform::Windows => "Follow Windows 11 conventions: a 32 px title bar with a small app glyph at the left and 40 to 46 px wide minimize, maximize and close caption buttons at the right, then a 36 px command bar of actions under it. Show Ctrl shortcuts in tooltips.",
                };
                format!(
                    "{}. A standalone desktop window, not a plugin: ignore preset bars and knob sizes. Open at about 520×320 to 560×340 logical px and stay usable when resized. {chrome} Put navigation in a 130 to 140 px sidebar and content in flat panels: buttons, segmented controls, sliders, switches, lists and readouts at 11 to 12 px text. No window title text, logo or banner.",
                    self.summary()
                )
            }
            Self::AudioPlugin { live_height: false } => {
                "Audio plugin. No fixed window dimensions: a software instrument at plugin scale (Vital, Surge XT), about 440×220 to 610×300, with a preset bar, the display across the top and its sections in one row under it. Flat panels; arc knobs (hero 36 px, main 28 px, trim 22 px) with name and value under each; flat 28×18 px buttons that fill with the accent when engaged, pads 40×26 px; 8.5 px legends; 6 px between sections, 10 px edges. Hardware materials only when the brief names hardware; no web headers, cards or filler chrome.".to_owned()
            }
            Self::AudioPlugin { live_height: true } => {
                "Audio plugin · Live height. The device body is exactly 169 logical pixels high, below the host title bar (never draw one). Fit the width to a left-to-right signal flow and stack controls two or three deep to fill the height: hero knob 32 px, main 26 px, trim 21 px, flat buttons 24×16 px, pads 34×22 px, 8 px legends, 4 px between sections, 6 px edges. No web headers or filler chrome.".to_owned()
            }
        }
    }
}

pub(super) enum Step {
    Target,
    Design,
    Brief,
    Review,
    Thread(Entity<FixHereController>),
}

pub(super) struct Chat {
    pub bound: Option<crate::workbench::canvas::AppKey>,
    pub open: bool,
    pub focus: FocusHandle,
    pub(super) step: Step,
    pub(super) draft: Entity<TextInputState>,
    pub(super) draft_epoch: u64,
    pub release: Option<ReleaseTarget>,
    pub(super) preview_requested: bool,
    pub(super) design: usize,
    pub(super) sample: usize,
    pub gallery: Gallery,
    scroll: ScrollHandle,
    thread_updates: Option<gedk::Subscription>,
    /// The app canvas this chat belongs to, or `None` for the shared canvas.
    pub canvas: Option<String>,
    /// The conversation being followed because this panel shows it.
    pub followed: Option<Entity<FixHereController>>,
    /// The scope line and placeholder last given to the composer, and whether messages steer.
    pub hint: Option<(Option<String>, String, bool)>,
    /// The unfinished new-app setup an app's conversation is covering.
    paused: Option<Step>,
}

impl Chat {
    pub fn new(cx: &mut Context<Workbench>) -> Self {
        let weak = cx.weak_entity();
        let draft = cx.new_entity(|icx| {
            TextInputState::new_multiline(icx)
                .submit_on_ctrl_enter(true)
                .a11y_label("App brief")
                .placeholder("Describe your app…")
                .on_submit(move |text, win, app| {
                    if let Some(wb) = weak.upgrade() {
                        app.update_entity(&wb, |wb, cx| {
                            wb.chat.review(text, win, cx);
                        });
                    }
                })
        });
        Self {
            bound: None,
            open: true,
            focus: cx.focus_handle(),
            step: Step::Target,
            draft,
            draft_epoch: 1,
            release: None,
            preview_requested: false,
            design: 0,
            sample: 0,
            gallery: Gallery::default(),
            scroll: ScrollHandle::default(),
            thread_updates: None,
            canvas: None,
            followed: None,
            hint: None,
            paused: None,
        }
    }

    /// Returns to the new-app setup, where it was left if it was not finished. `showing` draws
    /// its designs at once; otherwise they wait behind the apps of the canvas.
    pub fn start_over(&mut self, showing: bool, cx: &mut Context<Workbench>) {
        if !matches!(self.step, Step::Thread(_)) {
            return;
        }
        let epoch = self.draft_epoch.wrapping_add(1).max(1);
        match self.paused.take() {
            Some(step) => {
                self.step = step;
                self.hint = None;
                self.thread_updates = None;
                if let Some(release) = self.release {
                    if !matches!(self.step, Step::Target) {
                        self.gallery = Gallery::new(release, self.design, self.sample);
                        self.preview_requested = showing;
                    }
                }
            }
            None => {
                *self = Self {
                    open: self.open,
                    focus: self.focus.clone(),
                    followed: self.followed.take(),
                    ..Self::new(cx)
                }
            }
        }
        self.draft_epoch = epoch;
        self.scroll.scroll_to_top();
    }

    /// Returns the conversation being shown, if it is past the setup.
    pub fn controller(&self) -> Option<Entity<FixHereController>> {
        match &self.step {
            Step::Thread(controller) => Some(controller.clone()),
            _ => None,
        }
    }

    pub(super) fn step_kind(&self) -> ChatStep {
        match self.step {
            Step::Target => ChatStep::Target,
            Step::Design => ChatStep::Design,
            Step::Brief => ChatStep::Brief,
            Step::Review => ChatStep::Review,
            Step::Thread(_) => ChatStep::Thread,
        }
    }

    pub(super) fn go(&mut self, step: Step, win: &mut Window, cx: &mut Context<Workbench>) {
        if matches!(step, Step::Design | Step::Brief | Step::Review) {
            let Some(release) = self.release.filter(|r| r.valid()) else {
                return;
            };
            if matches!(step, Step::Design) {
                self.preview_requested = true;
                self.gallery = Gallery::new(release, self.design, self.sample);
            }
        }
        self.step = step;
        if matches!(self.step, Step::Design) {
            self.scroll = chat_view::design_scroll(self.design_position());
        } else {
            self.scroll.scroll_to_top();
        }
        if !self.focus.is_focused(win) {
            self.composer_focus(cx).focus(win, cx.app_mut());
        }
        cx.notify();
    }

    pub(super) fn review(&mut self, text: &str, win: &mut Window, cx: &mut Context<Workbench>) {
        if matches!(self.step, Step::Brief) && !text.trim().is_empty() {
            if self.draft.read(cx).text() != text {
                let owned = text.to_owned();
                self.draft.update(cx, |s, _| s.set_text(owned));
            }
            self.go(Step::Review, win, cx);
        }
    }

    /// The design's position in the list this release offers.
    fn design_position(&self) -> usize {
        let range = chat_view::design_range(self.release.map(to_chat_release));
        self.design.saturating_sub(range.start)
    }

    pub fn choose(&mut self, design: usize, sample: usize) {
        if !chat_view::design_range(self.release.map(to_chat_release)).contains(&design)
            || sample >= chat_view::SAMPLES.len()
        {
            return;
        }
        self.preview_requested = true;
        self.design = design;
        chat_view::reveal_design(&self.scroll, self.design_position());
        self.design = design;
        self.sample = sample;
        self.gallery.select(design, sample);
    }

    pub fn previewing(&self) -> bool {
        self.open
            && self.preview_requested
            && matches!(self.step, Step::Design | Step::Brief | Step::Review)
    }

    pub fn choosing_design(&self) -> bool {
        self.open && matches!(self.step, Step::Design)
    }

    pub fn design_id(&self) -> &'static str {
        DESIGNS[self.design].id
    }

    pub fn canvas_reference(&self, p: DeskPalette, size: (f32, f32)) -> Option<Div> {
        if !self.open || matches!(self.step, Step::Thread(_)) {
            return None;
        }
        if matches!(self.step, Step::Target) {
            let hint = if self.release.is_some_and(ReleaseTarget::valid) {
                "Continue to compare design systems on this canvas."
            } else {
                "Choose a panel layout to preview designs here."
            };
            return Some(css::text(BODY, p.ink_dim, hint));
        }
        self.gallery.reference(size.0 - 48., size.1 - 48., p)
    }

    pub fn attach(&mut self, controller: Entity<FixHereController>, cx: &mut Context<Workbench>) {
        // The thread can receive a reply with no canvas or input events to redraw the dock.
        // Sending may notify while Workbench itself is updating. Don't borrow it again.
        let dock = cx.weak_entity().entity_id();
        self.thread_updates = Some(
            cx.app_mut()
                .observe(&controller, move |_, app| app.notify(dock)),
        );
        self.preview_requested = false;
        let covered = std::mem::replace(&mut self.step, Step::Thread(controller));
        if !matches!(covered, Step::Thread(_)) {
            self.paused = Some(covered);
        }
        self.hint = None;
        self.draft_epoch = self.draft_epoch.wrapping_add(1).max(1);
        self.gallery = Gallery::default();
        self.scroll.scroll_to_bottom();
    }

    fn composer_focus(&self, cx: &App) -> FocusHandle {
        match &self.step {
            Step::Brief => self.draft.read(cx).focus_handle().clone(),
            Step::Thread(c) => c.read(cx).composer().read(cx).focus_handle().clone(),
            Step::Design => css::focus_for(&format!("chat-design-{}", self.design)),
            Step::Review => css::focus_for("chat-build"),
            Step::Target => css::focus_for("chat-target"),
        }
    }
}

/// Only known, versioned design IDs may supply agent instructions.
pub(super) fn apply_design(target: &mut FixHereTarget, id: &str) {
    let (name, after, guide, [a, b, c]) = match DESIGNS.iter().find(|d| d.id == id) {
        Some(style) => (style.name, style.after, style.guide, style.colors),
        // Older frames retain their original instructions on follow-up edits.
        None if id == "workbench-v1" => (
            "Workbench",
            "",
            "Use the native Workbench theme, compact controls, clear rows and mint focus accents.",
            [0x25292a, 0x899395, 0x8fdbbb],
        ),
        None => return,
    };
    let spec = if after.is_empty() {
        format!(
            "Locked design system: {} ({id}). {} Palette: #{a:06x}, #{b:06x}, #{c:06x}. \
             Use this one direction for every surface, control and display: its materials, one \
             top-left light, its print and its single accent. Keep global motion defaults. \
             Use native gedk controls, accessible roles and keyboard focus.",
            name, guide
        )
    } else {
        format!(
            "Locked design system: {name} ({id}), a flat desktop system that varies {after}'s \
             visual language. Never copy its logos, wordmarks, icons or product names. {guide} \
             Palette: #{a:06x}, #{b:06x}, #{c:06x}. Derive every other colour in OKLCH from these: \
             step neutrals by lightness at the palette's hue, keep category colours at one \
             lightness and chroma, mix tints in OKLab and pass ColorSpace::Oklab to gradients. \
             Use flat fills with no gloss or texture, one accent, and the system's radii and \
             type everywhere. Keep global motion defaults. Use native gedk controls, accessible \
             roles and keyboard focus."
        )
    };
    target.app_context.retain(|(key, _)| key != "App design");
    target
        .app_context
        .insert(1.min(target.app_context.len()), ("App design".into(), spec));
}

pub(super) fn apply_release(target: &mut FixHereTarget, release: Option<ReleaseTarget>) {
    if let Some(release) = release.filter(|r| r.valid()) {
        target
            .app_context
            .insert(0, ("Panel layout".into(), release.guidance()));
    }
}

pub(super) fn apply_frame_setup(target: &mut FixHereTarget, frame: &FrameRecord) {
    if let Some(id) = &frame.design_system {
        apply_design(target, id);
    }
    apply_release(target, frame.release_target);
}

/// Returns the scope of the message the agent is working on, or last worked on.
pub(super) fn running_scope(c: &FixHereController) -> Scope {
    // A message without a scope, such as the answer to a question, leaves it as it was.
    let scopes: Vec<(bool, Scope)> = c
        .messages()
        .iter()
        .filter(|m| m.role == FixHereMessageRole::User)
        .filter_map(|m| Some((m.pending, Scope::read(&m.text)?.0)))
        .collect();
    // A message still waiting its turn is not what the agent works on.
    let sent = scopes.iter().rev().find(|(pending, _)| !pending);
    sent.or(scopes.last())
        .map(|(_, scope)| scope.clone())
        .unwrap_or_default()
}

/// How many messages with a scope `c` holds, which tells one scoped request from the next.
pub(super) fn scoped_messages(c: &FixHereController) -> usize {
    c.messages()
        .iter()
        .filter(|m| m.role == FixHereMessageRole::User && Scope::read(&m.text).is_some())
        .count()
}

/// Returns the options the agent's last reply ends with, once it stopped to wait for one.
fn offered_choices(c: &FixHereController) -> Option<Vec<Choice>> {
    let last = c
        .messages()
        .iter()
        .rev()
        .find(|m| m.role != FixHereMessageRole::System)?;
    if last.role != FixHereMessageRole::Agent || c.status().is_active() {
        return None;
    }
    scope::read_choices(&last.text).map(|(_, choices)| choices)
}

/// Returns the views outside the running scope that the agent asks about, by id.
pub(super) fn affected_views(c: &FixHereController, plan: Option<&AppPlan>) -> Vec<String> {
    let Some(plan) = plan else {
        return Vec::new();
    };
    let offered = offered_choices(c).unwrap_or_default();
    let asked: Vec<String> = c
        .pending_requests()
        .iter()
        .flat_map(|r| &r.questions)
        .flat_map(|q| {
            q.options
                .iter()
                .map(|o| format!("{} {}", o.label, o.description))
                .chain([q.question.clone()])
        })
        .flat_map(|text| scope::named_views(&text, plan))
        .collect();
    let scope = running_scope(c);
    if scope == Scope::App {
        return Vec::new();
    }
    plan.views
        .iter()
        .filter(|v| !scope.covers(&v.id))
        .filter(|v| {
            offered.iter().any(|choice| choice.views.contains(&v.id)) || asked.contains(&v.id)
        })
        .map(|v| v.id.clone())
        .collect()
}

/// Where the choices under a question came from, which decides how a pick is sent.
enum Asked {
    /// The agent's own question tool. `single` answers as soon as a choice is picked.
    Request {
        request: String,
        question: String,
        single: bool,
    },
    /// `Option:` lines at the end of its reply.
    Reply(Vec<Choice>),
}

/// Returns what the agent waits for an answer to. The chat names a question and a choice by
/// their places in this list.
fn questions(c: &FixHereController) -> Vec<(ChatQuestion, Asked)> {
    let mut asked = Vec::new();
    for request in c.pending_requests() {
        let single = request.questions.len() == 1 && !request.questions[0].multi_select;
        for (i, question) in request.questions.iter().enumerate() {
            let picks = c.question_picks(&request.request_id, &question.id);
            let choices = question.options.iter().map(|option| ChatChoice {
                label: option.label.clone(),
                detail: option.description.clone(),
                picked: picks.contains(&option.label),
            });
            asked.push((
                ChatQuestion {
                    text: question.question.clone(),
                    choices: choices.collect(),
                    submit: !single && i + 1 == request.questions.len(),
                },
                Asked::Request {
                    request: request.request_id.clone(),
                    question: question.id.clone(),
                    single,
                },
            ));
        }
    }
    if asked.is_empty() {
        if let Some(offered) = offered_choices(c) {
            let choices = offered.iter().map(|choice| ChatChoice {
                label: choice.label.clone(),
                detail: choice.detail.clone(),
                picked: false,
            });
            let question = ChatQuestion {
                text: String::new(),
                choices: choices.collect(),
                submit: false,
            };
            asked.push((question, Asked::Reply(offered)));
        }
    }
    asked
}

/// Says what the last change to some views did to the rest, from the files that changed.
fn aftermath_note(wb: &Workbench, plan: &AppPlan) -> Option<String> {
    let after = wb.current_aftermath()?;
    let names: Vec<&str> = after
        .views
        .iter()
        .filter_map(|id| Some(plan.view(id)?.title.as_str()))
        .collect();
    Some(match (names.is_empty(), after.shared.as_slice()) {
        (true, []) => format!("Only {} changed.", after.scope.label(Some(plan))),
        (false, []) => format!("{} changed too.", scope::and_list(&names)),
        (none, shared) => {
            let file = shared[0].display();
            let more = match shared.len() {
                1 => String::new(),
                n => format!(" and {} more", n - 1),
            };
            let also = if none {
                String::new()
            } else {
                format!("{} changed too. ", scope::and_list(&names))
            };
            format!("{also}Shared code changed ({file}{more}), so other views may look different.")
        }
    })
}

pub(super) fn single_dock(window: &Window) -> bool {
    window.viewport_size().width.0 < WIDTH + rail::RAIL_W + 300.
}

impl Workbench {
    pub(super) fn focus_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chat.open = true;
        if single_dock(window) {
            self.tools_open = false;
        }
        if self.section_live(protocol::CHAT) {
            self.chat.focus.focus(window, cx.app_mut());
        } else {
            self.chat.composer_focus(cx).focus(window, cx.app_mut());
        }
        cx.notify();
    }

    pub(super) fn show_tools(&mut self, window: &Window) {
        self.tools_open = true;
        if single_dock(window) {
            self.chat.open = false;
        }
        self.refresh_rail();
    }

    pub(super) fn build_from_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = self.chat.draft.read(cx).text().trim().to_owned();
        if !matches!(self.chat.step, Step::Review)
            || prompt.is_empty()
            || !self.chat.release.is_some_and(ReleaseTarget::valid)
        {
            return;
        }
        if let Some(controller) = self.prepare_build(cx) {
            controller.update(cx, |c, cx| c.send_prompt(prompt, cx));
            self.chat.attach(controller, cx);
            // This setup is done; the next app starts from an empty one.
            self.chat.paused = None;
            self.focus_chat(window, cx);
        }
    }

    /// Answers question `q` of the chat with its choice `i`.
    pub(super) fn choose(&mut self, q: usize, i: usize, cx: &mut Context<Self>) {
        let Some(controller) = self.chat.controller() else {
            return;
        };
        let mut asked = questions(controller.read(cx));
        if q >= asked.len() {
            return;
        }
        let (question, asked) = asked.swap_remove(q);
        let Some(choice) = question.choices.get(i) else {
            return;
        };
        let label = choice.label.clone();
        match asked {
            Asked::Request {
                request,
                question,
                single,
            } => {
                if single {
                    self.widen_scope(&label, cx);
                }
                controller.update(cx, |c, cx| c.pick_answer(&request, &question, &label, cx));
            }
            // Picking an option sends it as a message about exactly the views it names.
            Asked::Reply(choices) => {
                let preamble = self.current_plan().filter(|p| p.views.len() > 1).map(|plan| {
                    let known: Vec<String> = choices[i]
                        .views
                        .iter()
                        .filter(|id| plan.view(id).is_some())
                        .cloned()
                        .collect();
                    let scope = if known.is_empty() {
                        running_scope(controller.read(cx))
                    } else {
                        Scope::Views(known)
                    };
                    scope.preamble(plan)
                });
                controller.update(cx, |c, cx| {
                    let usual = c.message_preamble().map(str::to_owned);
                    c.set_message_preamble(preamble);
                    c.send_prompt(label, cx);
                    c.set_message_preamble(usual);
                });
            }
        }
    }

    /// Sends the picks of the request that question `q` of the chat belongs to.
    pub(super) fn answer(&mut self, q: usize, cx: &mut Context<Self>) {
        let Some(controller) = self.chat.controller() else {
            return;
        };
        let mut asked = questions(controller.read(cx));
        if q >= asked.len() {
            return;
        }
        let (_, Asked::Request { request, .. }) = asked.swap_remove(q) else {
            return;
        };
        let picks: Vec<String> = {
            let c = controller.read(cx);
            c.pending_requests()
                .iter()
                .filter(|r| r.request_id == request)
                .flat_map(|r| &r.questions)
                .flat_map(|q| c.question_picks(&request, &q.id))
                .cloned()
                .collect()
        };
        self.widen_scope(&picks.join(", "), cx);
        controller.update(cx, |c, cx| c.submit_answers(&request, cx));
    }
}

pub(super) fn dock_width(wb: &Workbench, window: &Window) -> f32 {
    WIDTH.min(
        (window.viewport_size().width.0 - if wb.tools_open { rail::RAIL_W } else { 0. } - 160.)
            .max(280.),
    )
}

pub(super) fn model(wb: &Workbench, window: &Window, cx: &App) -> ChatModel {
    let width = dock_width(wb, window);
    let has_apps = wb.shown_ghost().is_none() && !wb.visible_frame_refs().is_empty();
    let occupied = !wb.chat.gallery.active;
    let chat = &wb.chat;
    let step = chat.step_kind();
    let mut can_stop = false;
    let mut thread_failed = false;
    let (draft, thread_status, thread_active, thread_busy, discovering, details_open, messages) =
        match &chat.step {
            Step::Thread(controller) => {
                let c = controller.read(cx);
                let status = c.status();
                let active = status.is_active() || *status == FixHereThreadState::WaitingForInput;
                can_stop = active
                    && c.thread_id().is_some()
                    && c.capabilities().is_some_and(|caps| caps.interrupt);
                thread_failed = matches!(status, FixHereThreadState::Error(_));
                let disc = wb
                    .shown_ghost()
                    .is_some_and(|g| g.phase == super::GhostPhase::Building);
                // The transport start note carries a checkout path and internal ID.
                // Keep it in the full transcript only, where it can be useful for debugging.
                let visible = |msg: &&gedk::fix_here::FixHereMessage| !(msg.role == FixHereMessageRole::System &&
                    msg.text.starts_with("Started ") && msg.text.contains(" thread ") && msg.text.contains(" in "));
                let total = c.messages().iter().filter(visible).count();
                let mut msgs: Vec<ChatMessage> = c
                    .messages()
                    .iter()
                    .rev()
                    .filter(visible)
                    .take(60)
                    .map(|msg| {
                        // The scope line and the options have controls of their own.
                        let (scope, text) = match msg.role {
                            FixHereMessageRole::User => match Scope::read(&msg.text) {
                                Some((scope, typed)) => (Some(scope), typed),
                                None => (None, msg.text.as_str()),
                            },
                            FixHereMessageRole::Agent => (
                                None,
                                scope::read_choices(&msg.text)
                                    .map_or(msg.text.as_str(), |(before, _)| before),
                            ),
                            FixHereMessageRole::System => (None, msg.text.as_str()),
                        };
                        ChatMessage {
                            role: match msg.role {
                                FixHereMessageRole::Agent => ChatRole::Agent,
                                FixHereMessageRole::User => ChatRole::User,
                                FixHereMessageRole::System => ChatRole::System,
                            },
                            text: text.to_owned(),
                            scope: scope.map(|scope| scope_model(wb, &scope)),
                        }
                    })
                    .collect();
                msgs.reverse();
                if total > msgs.len() {
                    // The dock only draws the newest messages; say so instead of
                    // silently dropping the start of the conversation.
                    msgs.insert(
                        0,
                        ChatMessage {
                            role: ChatRole::System,
                            text: format!(
                                "Showing the latest {} of {total} messages.",
                                msgs.len()
                            ),
                            scope: None,
                        },
                    );
                }
                (
                    c.composer().read(cx).text().to_owned(),
                    if thread_failed && c.thread_id().is_none() {
                        "Brief not sent".to_owned()
                    } else if disc && !active {
                        "Checking workspace…".to_owned()
                    } else {
                        status.badge_label().to_owned()
                    },
                    active,
                    status.is_active(),
                    disc,
                    c.is_open(),
                    Rc::new(msgs),
                )
            }
            _ => (
                chat.draft.read(cx).text().to_owned(),
                String::new(),
                false,
                false,
                false,
                false,
                Rc::default(),
            ),
        };
    let (target,preview) = match &chat.step {
        Step::Thread(ctrl) => {
            let c = ctrl.read(cx);
            let t = c.active_target();
            // The header already names an app that has a canvas of its own.
            let app = wb.canvas.current_app().map(|a| a.name.as_str());
            (t.name.as_deref().filter(|n| *n != super::agent::NEW_APP_LABEL && Some(*n) != app).map(|_| t.short_label()), c.target_snapshot().cloned())
        }
        _ => (None,None),
    };
    let mut model = ChatModel {
        title: String::new(),
        subtitle: String::new(),
        scope: None,
        reach: String::new(),
        send_label: String::new(),
        placeholder: String::new(),
        views: Vec::new(),
        questions: Vec::new(),
        note: String::new(),
        can_new: false,
        target,preview,
        width,
        step,
        release: chat.release.map(to_chat_release),
        design: chat.design,
        sample: chat.sample,
        has_apps,
        occupied,
        preview_requested: chat.preview_requested,
        supported: wb.supported && !wb.building_elsewhere(),
        draft,
        draft_epoch: chat.draft_epoch,
        thread_status,
        thread_active,
        thread_busy,
        can_stop,
        thread_failed,
        discovering,
        details_open,
        messages,
    };
    match &chat.step {
        Step::Thread(controller) => describe_app(&mut model, wb, controller.read(cx), cx),
        Step::Review if wb.building_elsewhere() => {
            model.note = "Another app is being planned. Build this one when its first view shows."
                .to_owned();
        }
        _ => {}
    }
    model
}

fn scope_model(wb: &Workbench, scope: &Scope) -> ChatScope {
    ChatScope {
        views: scope.views().to_vec(),
        label: scope.label(wb.current_plan()),
        map: wb.mini_map(scope),
    }
}

/// Fills in what a conversation shows about the app it belongs to: its name and views, what the
/// next message changes, and what the agent waits for.
fn describe_app(model: &mut ChatModel, wb: &Workbench, c: &FixHereController, cx: &App) {
    model.can_new = !model.details_open && !wb.planning_an_app();
    model.questions = questions(c).into_iter().map(|(question, _)| question).collect();
    let choosing = !model.questions.is_empty();
    if choosing {
        model.thread_status = "Waiting for you".to_owned();
        model.reach = "Nothing changes until you choose.".to_owned();
    }
    let Some(app) = wb.canvas.current_app() else {
        return;
    };
    model.title.clone_from(&app.name);
    if let Some((_, hint, _)) = &wb.chat.hint {
        model.placeholder.clone_from(hint);
    }
    let Some(plan) = wb.current_plan() else {
        return;
    };
    let active = model.thread_active;
    let scope = wb.edit_scope();
    let planned = plan.views.iter().filter(|v| v.panel.is_none()).count();
    if active && !choosing {
        if planned > 0 {
            let n = plan.views.len();
            model.thread_status = format!("Building view {} of {n}", n - planned + 1);
        } else if let running @ Scope::Views(_) = wb.run_scope(Some(&app.id), c) {
            model.thread_status = format!("Building {}", running.label(Some(plan)));
        }
    }
    if !choosing {
        model.reach = if !active || planned == 0 {
            scope.reach(plan)
        } else if c.capabilities().is_some_and(|caps| caps.send_modes) {
            "You can change the plan while it builds.".to_owned()
        } else {
            "You can change the plan when this run ends.".to_owned()
        };
        if !active {
            model.note = aftermath_note(wb, plan).unwrap_or_default();
        }
    }
    if plan.views.len() < 2 {
        return;
    }
    model.subtitle = format!("{} views", scope::count_word(plan.views.len()));
    model.send_label = match &scope {
        Scope::App => "Change app".to_owned(),
        scope => format!("Change {}", scope.label(Some(plan))),
    };
    if scope == Scope::App && !choosing {
        model.views = plan
            .views
            .iter()
            .map(|view| ChatView {
                id: view.id.clone(),
                title: view.title.clone(),
                purpose: view.purpose.clone(),
                state: wb.view_state(view, cx),
                map: wb.mini_map(&Scope::view(&view.id)),
            })
            .collect();
    }
    model.scope = Some(scope_model(wb, &scope));
}

pub(super) fn render(
    wb: &mut Workbench,
    window: &mut Window,
    cx: &mut Context<Workbench>,
) -> AnyElement {
    let state = Rc::new(model(wb, window, cx));
    if wb.sections.is_some() {
        if let Some(pane) = wb.mount(super::sections::Model::Chat(state.clone()), window, cx) {
            return pane.into_any_element();
        }
    }
    if let Step::Thread(_) = &wb.chat.step {
        if wb.chat.scroll.offset().y.0 >= wb.chat.scroll.max_offset().y.0 - 2. {
            wb.chat.scroll.scroll_to_bottom();
        }
    }
    let composer = match &wb.chat.step {
        Step::Brief => Some(wb.chat.draft.clone()),
        Step::Thread(c) if !c.read(cx).is_open() => Some(c.read(cx).composer().clone()),
        _ => None,
    };
    let draft_text = composer
        .as_ref()
        .map(|i| i.read(cx).text().to_owned())
        .unwrap_or_else(|| state.draft.clone());
    let emit: Emit = Rc::new(cx.value_listener(|this, action, win, cx| {
        this.section_action(action, win, cx);
    }));
    chat_view::render(
        &state,
        palette(window, cx),
        &wb.chat.scroll,
        composer.as_ref(),
        &draft_text,
        &emit,
    )
    .track_focus(&wb.chat.focus)
    .when(wb.sections.is_some(), |d| {
        d.on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, ev, win, cx| this.fix_section(protocol::CHAT, ev, win, cx)),
        )
    })
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_catalog_entry_locks_its_own_guide_and_palette() {
        let mut ids = std::collections::HashSet::new();
        let mut target = FixHereTarget::default();
        for style in DESIGNS {
            assert!(ids.insert(style.id));
            apply_design(&mut target, style.id);
            let entries: Vec<_> = target
                .app_context
                .iter()
                .filter(|(key, _)| key == "App design")
                .collect();
            assert_eq!(entries.len(), 1);
            let spec = &entries[0].1;
            assert!(spec.contains(style.name) && spec.contains(style.id));
            assert!(spec.contains(style.guide));
            for color in style.colors {
                assert!(spec.contains(&format!("#{color:06x}")));
            }
        }
    }

    #[test]
    fn every_design_has_a_wavetable_look() {
        let ids: Vec<_> = DESIGNS.iter().map(|design| design.id).collect();
        for id in &ids {
            assert!(gedk::WavetableStyle::for_design(id).is_some(), "{id}");
        }
        assert_eq!(ids.len(), gedk::WavetableStyle::DESIGNS.len());
    }
}
