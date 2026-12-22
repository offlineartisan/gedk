//! The 340 px rail: Problems, Log and Inspect.
//!
//! Problems lists errors first, each row a mark, the message and `file:line`; the selected row
//! expands its rendered text in mono with [Open] and [Ask agent]. Log shows the module log with
//! a "— build 14 —" separator at each swap, then the cargo stderr tail. Inspect shows the
//! module, reload history, timing, state, channels, edits and RSS.

use std::rc::Rc;
use std::time::Instant;

use gedk::platform::Modifiers;
use gedk::prelude::*;
use gedk::AnyElement;

pub(super) use super::protocol::RailTab;
use super::protocol::{Emit, Problem, Tools};
use super::{palette, Workbench};
use crate::workbench::cargo_json::{Diagnostic, Level};
use crate::workbench::node_bus::NodeBusSnapshot;
use crate::workbench::session::{CarryNote, ReloadOutcome, RunState};
use crate::workbench::wire::CarrySkip;
use crate::workbench::{CoreView, LogLine, TimingField};

/// The cap on text sent to an agent about all build errors, in bytes.
pub(super) const ASK_ALL_CAP: usize = 16 * 1024;
/// The rail's width in logical pixels.
pub(super) const RAIL_W: f32 = 340.0;
/// The most log lines the Log tab lists: the whole ring, drawn a screenful at a time.
pub(super) const LOG_DRAWN: usize = crate::workbench::LOG_LINES;
/// The most problem rows drawn; the rest are counted.
pub(super) const PROBLEMS_DRAWN: usize = 200;
/// The most state values Inspect lists.
const STATE_SHOWN: usize = 8;
/// The most edit records Inspect lists, newest first.
const EDITS_SHOWN: usize = 200;

/// The rail's state.
#[derive(Debug, Default)]
pub(super) struct RailState {
    /// The visible tab.
    pub tab: RailTab,
    /// The selected problem, as an index into the core's diagnostics.
    pub selected: Option<usize>,
    /// Whether the selected problem's rendered text is expanded.
    pub expanded: bool,
    /// The Problems list scroll.
    pub problems_scroll: ScrollHandle,
    /// The Log scroll.
    pub log_scroll: ScrollHandle,
    /// The Inspect scroll.
    pub inspect_scroll: ScrollHandle,
    /// The Log tab's rows, rebuilt at most 4 times a second rather than every frame.
    pub log_rows: Rc<Vec<(bool, String)>>,
    /// The Inspect tab's rows, rebuilt at the same pace.
    pub detail: Option<(String,String)>,
    pub inspect_rows: Rc<Vec<(String, String)>>,
}

/// Returns indices into `diags` in display order: errors first, then warnings, each in
/// arrival order.
pub(super) fn problem_order(diags: &[Diagnostic]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..diags.len()).collect();
    // A stable sort keeps arrival order within each level.
    order.sort_by_key(|&i| diags[i].level);
    order
}

/// Returns the next (or previous, with `back`) problem in display order after `current`,
/// wrapping; `None` when there are no problems.
pub(super) fn step_problem(
    diags: &[Diagnostic],
    current: Option<usize>,
    back: bool,
) -> Option<usize> {
    let order = problem_order(diags);
    if order.is_empty() {
        return None;
    }
    let n = order.len();
    let at = current.and_then(|c| order.iter().position(|&i| i == c));
    let next = match (at, back) {
        (None, false) => 0,
        (None, true) => n - 1,
        (Some(k), false) => (k + 1) % n,
        (Some(k), true) => (k + n - 1) % n,
    };
    Some(order[next])
}

/// Returns `s` cut to at most `cap` bytes on a char boundary.
pub(super) fn cut(s: &str, cap: usize) -> &str {
    if s.len() <= cap {
        return s;
    }
    let mut end = cap;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Returns the "Ask an agent to fix the build" prompt body: every error's rendered text in
/// display order, cut at [`ASK_ALL_CAP`] bytes on a char boundary.
pub(super) fn ask_all_text(diags: &[Diagnostic]) -> String {
    let mut out = String::new();
    for i in problem_order(diags) {
        let d = &diags[i];
        if d.level != Level::Error {
            break;
        }
        let body = if d.rendered.trim().is_empty() {
            format!("{}\n --> {}\n", d.heading(), d.location())
        } else {
            d.rendered.clone()
        };
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(body.trim_end());
        out.push('\n');
        if out.len() >= ASK_ALL_CAP {
            break;
        }
    }
    cut(&out, ASK_ALL_CAP).to_owned()
}

/// Returns `file:line` for a row, with the file cut to its name.
fn short_location(d: &Diagnostic) -> Option<String> {
    let file = d.file.as_ref()?;
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    Some(format!("{name}:{}", d.line))
}

fn ms(v: Option<f64>) -> String {
    v.map(|v| format!("{v:.1} ms"))
        .unwrap_or_else(|| "—".to_owned())
}

fn bytes(v: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    if v as f64 >= 1024.0 * MIB {
        format!("{:.2} GB", v as f64 / (1024.0 * MIB))
    } else {
        format!("{:.0} MB", v as f64 / MIB)
    }
}

fn carry_phrase(c: &CarryNote) -> String {
    match c {
        CarryNote::Carried => "carried".to_owned(),
        CarryNote::Reset(CarrySkip::SchemaChanged { from, to }) => {
            format!("reset: schema {from} → {to}")
        }
        CarryNote::Reset(CarrySkip::NameChanged) => "reset: name changed".to_owned(),
        CarryNote::Reset(CarrySkip::NoSchema) | CarryNote::NoState => "no state".to_owned(),
        CarryNote::Refused => "refused by the new build".to_owned(),
    }
}

/// Returns the Inspect tab's text rows as (label, value), in order. Pure, so the UI test can
/// assert on it.
#[cfg(test)]
pub(super) fn inspect_rows(view: &CoreView<'_>) -> Vec<(String, String)> {
    let mut rows = module_rows(view);
    rows.extend(timing_rows(view.timing, Instant::now()));
    rows.extend(record_rows(view));
    rows
}

/// Returns the module, status, clock, viewport and memory rows.
fn module_rows(view: &CoreView<'_>) -> Vec<(String, String)> {
    let s = view.session;
    let mut rows: Vec<(String, String)> = Vec::new();
    let mut row = |label: &str, value: String| rows.push((label.to_owned(), value));

    match &s.module {
        Some(m) => {
            row("Module", m.name.clone());
            row("Version", m.version.clone());
            row(
                "State schema",
                if m.schema == 0 {
                    "none".to_owned()
                } else {
                    m.schema.to_string()
                },
            );
        }
        None => row("Module", "Not running".to_owned()),
    }
    if let Some(gen) = s.gen_running {
        row("Build", gen.to_string());
    }
    let run = match &s.run {
        RunState::Empty => "Not started".to_owned(),
        RunState::Starting => "Starting".to_owned(),
        RunState::Running if s.paused => format!("Paused at {:.2} s", s.clock),
        RunState::Running => "Running".to_owned(),
        RunState::Stopped { reason } => reason.to_string(),
    };
    row("Status", run);
    row("Clock", format!("{:.2} s", s.clock));
    row(
        "Viewport",
        format!(
            "{}×{} at {}×",
            s.viewport.width,
            s.viewport.height,
            trim_float(s.viewport.scale)
        ),
    );
    if let Some(rss) = view.rss {
        row("Memory", bytes(rss));
    }
    rows
}

/// Returns the cook timing rows.
fn timing_rows(t: &crate::workbench::Timing, now: Instant) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = Vec::new();
    let mut row = |label: &str, value: String| rows.push((label.to_owned(), value));
    row("Preparation p50 / p95", pair(t, TimingField::Preparation));
    row("Readback p50 / p95", pair(t, TimingField::Readback));
    row("Convert p50 / p95", pair(t, TimingField::Convert));
    row("Round trip p50 / p95", pair(t, TimingField::RoundTrip));
    row("Frames per second", format!("{:.0}", t.fps(now)));
    if let Some(ms) = t.save_to_pixels_ms {
        row("Save to pixels", format!("{:.1} s", ms as f64 / 1000.0));
    }
    if let Some(ms) = t.last_build_ms {
        row("Last build", format!("{:.1} s", ms as f64 / 1000.0));
    }
    rows
}

/// Returns the reload history, state, channel and edit rows.
fn record_rows(view: &CoreView<'_>) -> Vec<(String, String)> {
    let s = view.session;
    let mut rows: Vec<(String, String)> = Vec::new();
    let mut row = |label: &str, value: String| rows.push((label.to_owned(), value));
    for r in s.history.iter().rev() {
        let what = match &r.outcome {
            ReloadOutcome::Reloaded(c) => format!("reloaded · {}", carry_phrase(c)),
            ReloadOutcome::Failed(exit) => {
                format!("failed · {}", crate::workbench::session::exit_phrase(exit))
            }
        };
        row(
            &format!("Reload {}", r.gen),
            format!("{what} · {:.1} s", r.ms as f64 / 1000.0),
        );
    }

    match &s.state {
        Some(state) if !state.bits.is_empty() => {
            for (i, v) in state.values().iter().take(STATE_SHOWN).enumerate() {
                row(&format!("State [{i}]"), format!("{v}"));
            }
            if state.bits.len() > STATE_SHOWN {
                row(
                    "State",
                    format!("{} more values", state.bits.len() - STATE_SHOWN),
                );
            }
        }
        _ => row("State", "none saved".to_owned()),
    }
    for (name, value) in &s.channels {
        row(&format!("Channel {name}"), format!("{value}"));
    }
    for e in s.edits.iter().rev().take(EDITS_SHOWN) {
        row(
            &format!("Edit {}", e.serial),
            format!("{} = {}", e.name, e.value),
        );
    }
    rows
}

fn trim_float(v: f32) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn pair(t: &crate::workbench::Timing, f: TimingField) -> String {
    format!(
        "{} / {}",
        ms(t.percentile(f, 0.5)),
        ms(t.percentile(f, 0.95))
    )
}

/// Returns the Log tab's lines, oldest first: at most [`LOG_DRAWN`] ring lines, each
/// separator written out, then the failed build's cargo stderr tail.
pub(super) fn log_lines(view: &CoreView<'_>) -> Vec<(bool, String)> {
    let ring = view.log.lines();
    let skip = ring.len().saturating_sub(LOG_DRAWN);
    let mut out: Vec<(bool, String)> = ring
        .iter()
        .skip(skip)
        .map(|l| match l {
            LogLine::Module(text) => (false, text.clone()),
            LogLine::Separator { gen } => (true, format!("— build {gen} —")),
        })
        .collect();
    let failed = view.build.last.as_ref().is_some_and(|b| !b.ok);
    if failed && !view.build.stderr_tail.trim().is_empty() {
        out.push((true, "— cargo —".to_owned()));
        out.extend(
            view.build
                .stderr_tail
                .lines()
                .map(|l| (false, l.to_owned())),
        );
    }
    out
}

/// Returns the BEAM/Nerves Node Bus section rows for the Inspect tab.
pub(super) fn node_bus_rows(bus: &NodeBusSnapshot) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = Vec::new();
    let mut row = |label: &str, value: String| rows.push((label.to_owned(), value));

    row(
        "Node",
        bus.active_node.clone().unwrap_or_else(|| "none".to_owned()),
    );
    let peer_list = if bus.peers.is_empty() {
        "none".to_owned()
    } else {
        const MAX_SHOWN: usize = 6;
        let mut names: Vec<String> = bus
            .peers
            .iter()
            .take(MAX_SHOWN)
            .map(|p| {
                let short = p.name.strip_suffix("@workbench").unwrap_or(&p.name);
                format!("{short} ({})", p.status.label())
            })
            .collect();
        if bus.peers.len() > MAX_SHOWN {
            names.push(format!("+{} more", bus.peers.len() - MAX_SHOWN));
        }
        names.join(", ")
    };
    row("Peers", format!("{} · {peer_list}", bus.peers.len()));
    let topic_list = if bus.topics.is_empty() {
        "none".to_owned()
    } else {
        bus.topics.join(", ")
    };
    row(
        "Topics",
        format!("{topic_list} ({} retained)", bus.retained_count),
    );
    if let Some(sock) = bus.socket_path.as_ref() {
        let name = sock.display();
        row("Bus socket", format!("{name} ({{:packet, 4}})"));
    }
    for msg in bus.recent.iter().rev().take(6) {
        let compact = msg
            .summary
            .replace("@workbench", "")
            .replace("workbench/", "");
        row(
            &format!("Bus #{}", msg.seq),
            format!("[{}] {compact}", msg.kind),
        );
    }
    rows
}

impl Workbench {
    /// Rebuilds the visible tab's cached rows from the core.
    pub(super) fn refresh_rail(&mut self) {
        match self.rail.tab {
            RailTab::Problems => {}
            RailTab::Log => {
                let rows = log_lines(&self.view());
                self.rail.log_rows = Rc::new(rows);
            }
            RailTab::Inspect => {
                let bus = self.node_bus_snapshot();
                let beam = self.selected_beam_snapshot();
                let view = self.view();
                // Timings exist only once a core has cooked something. Put live BEAM and
                // Node Bus rows ahead of raw numeric `State [i]` dumps so they stay visible.
                let mut rows = module_rows(&view);
                if self.has_live_core() {
                    rows.extend(timing_rows(view.timing, Instant::now()));
                }
                if let Some(snap) = beam {
                    rows.push(("BEAM node".to_owned(), snap.state.short_label()));
                    for (idx, line) in snap.recent_logs.iter().rev().take(2).enumerate() {
                        rows.push((format!("BEAM log {}", idx + 1), line.clone()));
                    }
                }
                rows.extend(node_bus_rows(&bus));
                if self.has_live_core() {
                    rows.extend(record_rows(&view));
                }
                self.rail.inspect_rows = Rc::new(rows);
            }
        }
    }

    /// Moves the problem selection and shows it, as F8, Up and Down do.
    pub(super) fn select_problem(&mut self, back: bool) {
        let next = step_problem(self.view().diagnostics, self.rail.selected, back);
        self.rail.tab = RailTab::Problems;
        self.rail.selected = next;
        self.rail.expanded = next.is_some();
    }

    pub(super) fn rail_key(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Workbench>,
    ) -> bool {
        let mods = ev.keystroke.modifiers;
        if mods.intersects(Modifiers::ALT | Modifiers::META) {
            return false;
        }
        let ctrl = mods.contains(Modifiers::CTRL);
        let shift = mods.contains(Modifiers::SHIFT);
        let handled = match self.rail.tab {
            RailTab::Problems => match ev.keystroke.key.as_str() {
                "up" if !ctrl && !shift => {
                    self.select_problem(true);
                    true
                }
                "down" if !ctrl && !shift => {
                    self.select_problem(false);
                    true
                }
                "home" if !ctrl && !shift && !self.view().diagnostics.is_empty() => {
                    self.rail.selected = Some(0);
                    self.rail.expanded = true;
                    true
                }
                "end" if !ctrl && !shift && !self.view().diagnostics.is_empty() => {
                    self.rail.selected = Some(self.view().diagnostics.len() - 1);
                    self.rail.expanded = true;
                    true
                }
                "enter" if ctrl && !shift => {
                    if let Some(i) = self.rail.selected {
                        self.ask_about_diagnostic(i, window, cx);
                    }
                    true
                }
                "enter" if !ctrl && !shift => {
                    if let Some(i) = self.rail.selected {
                        self.open_diagnostic(i);
                    }
                    true
                }
                "c" if ctrl && !shift => {
                    if let Some(d) = self
                        .rail
                        .selected
                        .and_then(|i| self.view().diagnostics.get(i))
                    {
                        cx.app().set_clipboard(&d.location());
                    }
                    true
                }
                _ => false,
            },
            RailTab::Log | RailTab::Inspect if !ctrl && !shift => {
                let scroll = if self.rail.tab == RailTab::Log {
                    &self.rail.log_scroll
                } else {
                    &self.rail.inspect_scroll
                };
                super::tools_view::scroll_key(scroll, &ev.keystroke.key)
            }
            _ => false,
        };
        if handled {
            window.stop_propagation();
            cx.notify();
        }
        handled
    }
}

/// Prepare only the visible tab. Paths and agent prompts stay with the host.
pub(super) fn model(wb: &Workbench) -> Tools {
    let view = wb.view();
    let rail = &wb.rail;
    let diags = view.diagnostics;
    let mut model = Tools {
        tab: rail.tab,
        count: diags.len(),
        errors: diags.iter().filter(|d| d.level == Level::Error).count(),
        selected: rail.selected,
        last_ok: view.build.last.as_ref().map(|b| b.ok),
        problems: vec![],
        log: Rc::default(),
        detail: wb.rail.detail.clone(),
        inspect: Rc::default(),
    };
    match rail.tab {
        RailTab::Log => model.log = rail.log_rows.clone(),
        RailTab::Inspect => model.inspect = rail.inspect_rows.clone(),
        RailTab::Problems => {
            for index in problem_order(diags).into_iter().take(PROBLEMS_DRAWN) {
                let d = &diags[index];
                let detail = (rail.selected == Some(index) && rail.expanded).then(|| {
                    if d.rendered.trim().is_empty() {
                        d.heading()
                    } else {
                        cut(d.rendered.trim_end(), super::agent::DIAGNOSTIC_CAP).to_owned()
                    }
                });
                model.problems.push(Problem {
                    index,
                    detail,
                    error: d.level == Level::Error,
                    name: format!("{} {}", d.heading(), d.location()),
                    message: d.message.clone(),
                    location: short_location(d),
                });
            }
        }
    }
    model
}

pub(super) fn render(
    wb: &mut Workbench,
    window: &mut Window,
    cx: &mut Context<Workbench>,
) -> AnyElement {
    let state = Rc::new(model(wb));
    if wb.sections.is_some() {
        if let Some(pane) = wb.mount(super::sections::Model::Tools(state.clone()), window, cx) {
            return pane.into_any_element();
        }
    }
    let scroll = match state.tab {
        RailTab::Problems => &wb.rail.problems_scroll,
        RailTab::Log => &wb.rail.log_scroll,
        RailTab::Inspect => &wb.rail.inspect_scroll,
    };
    let emit: Emit = Rc::new(cx.value_listener(|this, action, win, cx| {
        this.section_action(action, win, cx);
    }));
    super::tools_view::render(&state, palette(window, cx), scroll, &emit)
        .w(px(RAIL_W))
        .flex_shrink_0()
        .track_focus(&wb.rail_focus)
        .when(wb.sections.is_some(), |d| {
            d.on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev, win, cx| {
                    this.fix_section(super::protocol::TOOLS, ev, win, cx)
                }),
            )
        })
        .on_key_down(cx.listener(|this, ev, win, cx| {
            this.rail_key(ev, win, cx);
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use crate::workbench::session::{EditRecord, ReloadRecord, SessionView, Viewport};
    use crate::workbench::wire::{ModuleInfo, StateCarry};
    use crate::workbench::{BuildStatus, BuildSummary, LogRing, Timing};

    fn diag(level: Level, message: &str) -> Diagnostic {
        Diagnostic {
            level,
            code: Some("E0308".into()),
            message: message.into(),
            file: Some(PathBuf::from("/ws/src/lib.rs")),
            line: 12,
            column: 5,
            label: None,
            rendered: format!("{message}\n --> src/lib.rs:12:5\n"),
        }
    }

    #[test]
    fn problems_list_errors_first_in_arrival_order() {
        let d = vec![
            diag(Level::Warning, "w0"),
            diag(Level::Error, "e1"),
            diag(Level::Warning, "w2"),
            diag(Level::Error, "e3"),
        ];
        assert_eq!(problem_order(&d), vec![1, 3, 0, 2]);
        assert_eq!(step_problem(&d, None, false), Some(1));
        assert_eq!(step_problem(&d, None, true), Some(2));
        assert_eq!(step_problem(&d, Some(1), false), Some(3));
        assert_eq!(step_problem(&d, Some(2), false), Some(1));
        assert_eq!(step_problem(&d, Some(1), true), Some(2));
        assert_eq!(step_problem(&[], Some(1), true), None);
        // A selection the new build no longer has starts over.
        assert_eq!(step_problem(&d, Some(40), false), Some(1));
    }

    #[test]
    fn ask_all_text_joins_errors_only_and_respects_the_cap() {
        let d = vec![
            diag(Level::Warning, "unused"),
            diag(Level::Error, "mismatched types"),
        ];
        let text = ask_all_text(&d);
        assert!(text.contains("mismatched types"));
        assert!(!text.contains("unused"));
        let huge: Vec<Diagnostic> = (0..400)
            .map(|i| {
                let mut x = diag(Level::Error, &format!("é error {i}"));
                x.rendered = "é".repeat(100);
                x
            })
            .collect();
        let text = ask_all_text(&huge);
        assert!(text.len() <= ASK_ALL_CAP);
        assert!(text.len() > ASK_ALL_CAP - 4);
        assert!(std::str::from_utf8(text.as_bytes()).is_ok());
    }

    #[test]
    fn inspect_rows_describe_module_state_history_and_edits() {
        let mut session = SessionView::default();
        session.module = Some(ModuleInfo {
            app_size: None,
            name: "counter".into(),
            version: "0.1.0".into(),
            schema: 1,
        });
        session.run = RunState::Running;
        session.gen_running = Some(13);
        session.clock = 12.4;
        session.paused = true;
        session.viewport = Viewport {
            width: 960,
            height: 560,
            scale: 2.0,
        };
        session.state = Some(StateCarry::from_values("counter", 1, &[3.0, f64::NAN]));
        session.channels.insert("level".into(), 0.5);
        session.edits.push_back(EditRecord {
            serial: 4,
            name: "level".into(),
            value: 0.5,
        });
        session.history.push_back(ReloadRecord {
            gen: 13,
            outcome: ReloadOutcome::Reloaded(CarryNote::Reset(CarrySkip::SchemaChanged {
                from: 1,
                to: 2,
            })),
            ms: 1800,
        });
        let build = BuildStatus {
            gen: 13,
            last: Some(BuildSummary {
                gen: 13,
                ok: true,
                errors: 0,
                warnings: 0,
                ms: 1200,
            }),
            ..BuildStatus::default()
        };
        let log = LogRing::default();
        let timing = Timing::default();
        let view = CoreView {
            session: &session,
            discovery: None,
            target: None,
            build: &build,
            diagnostics: &[],
            log: &log,
            timing: &timing,
            rss: Some(300 * 1024 * 1024),
            notice: None,
        };
        // Timing rows are left out: their percentiles belong to `Timing`'s own tests.
        let mut rows = module_rows(&view);
        rows.extend(record_rows(&view));
        let get = |k: &str| rows.iter().find(|(l, _)| l == k).map(|(_, v)| v.as_str());
        assert_eq!(get("Module"), Some("counter"));
        assert_eq!(get("Version"), Some("0.1.0"));
        assert_eq!(get("State schema"), Some("1"));
        assert_eq!(get("Build"), Some("13"));
        assert_eq!(get("Status"), Some("Paused at 12.40 s"));
        assert_eq!(get("Viewport"), Some("960×560 at 2×"));
        assert_eq!(get("Memory"), Some("300 MB"));
        assert_eq!(
            get("Reload 13"),
            Some("reloaded · reset: schema 1 → 2 · 1.8 s")
        );
        assert_eq!(get("State [0]"), Some("3"));
        assert_eq!(get("State [1]"), Some("NaN"));
        assert_eq!(get("Channel level"), Some("0.5"));
        assert_eq!(get("Edit 4"), Some("level = 0.5"));
    }

    #[test]
    fn log_lines_write_separators_and_append_the_cargo_tail_after_a_failure() {
        let session = SessionView::default();
        let mut log = LogRing::default();
        log.push(LogLine::Module("hello".into()));
        log.push(LogLine::Separator { gen: 14 });
        log.push(LogLine::Module("again".into()));
        let mut build = BuildStatus::default();
        build.last = Some(BuildSummary {
            gen: 15,
            ok: false,
            errors: 0,
            warnings: 0,
            ms: 10,
        });
        build.stderr_tail = "error: failed to parse manifest\n".into();
        let timing = Timing::default();
        let view = CoreView {
            session: &session,
            discovery: None,
            target: None,
            build: &build,
            diagnostics: &[],
            log: &log,
            timing: &timing,
            rss: None,
            notice: None,
        };
        let lines = log_lines(&view);
        assert_eq!(
            lines,
            vec![
                (false, "hello".to_owned()),
                (true, "— build 14 —".to_owned()),
                (false, "again".to_owned()),
                (true, "— cargo —".to_owned()),
                (false, "error: failed to parse manifest".to_owned()),
            ]
        );
    }

    #[test]
    fn cut_never_splits_a_char() {
        assert_eq!(cut("héllo", 2), "h");
        assert_eq!(cut("héllo", 3), "hé");
        assert_eq!(cut("abc", 10), "abc");
    }
}
