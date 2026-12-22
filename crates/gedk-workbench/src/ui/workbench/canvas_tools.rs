//! Canvas controls share commands between the floating toolbar, menus and keys.
use super::{
    canvas_view, css,
    protocol::{
        self, ArrangeKind, CanvasEditorModel, CanvasHudModel, CanvasPanel, CanvasPlaceKind, Emit,
        MinimapModel, SelectionModel,
    },
    selection_view, DeskPalette, Workbench, LABEL, SMALL,
};
use crate::ui::adw;
use crate::workbench::canvas::{self, Arrange, CanvasRect, SavedView, ScreenRect, Section};
use gedk::prelude::*;
use gedk::AnyElement;
use std::rc::Rc;

#[derive(Default)]
pub(super) struct Tools {
    pub(super) panel: Option<Panel>,
    pub(super) editor: Option<Editor>,
    pub(super) scroll: ScrollHandle,
    pub(super) editor_epoch: u64,
}

#[derive(PartialEq, Clone, Copy)]
pub(super) enum Panel {
    Places,
    Help,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    Section,
    View,
}

pub(super) struct Editor {
    pub(super) kind: Place,
    pub(super) input: Entity<TextInputState>,
    pub(super) error: Option<&'static str>,
}

impl Tools {
    pub(super) fn dismiss(&mut self) -> bool {
        self.editor.take().is_some() || self.panel.take().is_some()
    }
    fn toggle(&mut self, panel: Panel) {
        self.editor = None;
        self.panel = (self.panel != Some(panel)).then_some(panel);
    }
    pub(super) fn toggle_panel(&mut self) {
        self.toggle(Panel::Places);
    }
    pub(super) fn toggle_help(&mut self) {
        self.toggle(Panel::Help);
    }
}

pub(super) fn arrange_from_kind(kind: ArrangeKind) -> Arrange {
    match kind {
        ArrangeKind::Left => Arrange::Left,
        ArrangeKind::Center => Arrange::Center,
        ArrangeKind::Right => Arrange::Right,
        ArrangeKind::Top => Arrange::Top,
        ArrangeKind::Middle => Arrange::Middle,
        ArrangeKind::Bottom => Arrange::Bottom,
        ArrangeKind::Horizontal => Arrange::Horizontal,
        ArrangeKind::Vertical => Arrange::Vertical,
        ArrangeKind::Grid => Arrange::Grid,
    }
}

pub(super) fn place_from_kind(kind: CanvasPlaceKind) -> Place {
    match kind {
        CanvasPlaceKind::Section => Place::Section,
        CanvasPlaceKind::View => Place::View,
    }
}

impl Workbench {
    pub(super) fn arrange(&mut self, action: Arrange) {
        let keys = self.canvas.selection_keys();
        let rects: Vec<_> = keys
            .iter()
            .filter_map(|k| self.canvas.frame(k).map(|f| f.canvas_rect()))
            .collect();
        if rects.len() != keys.len() || rects.len() < action.minimum() {
            return;
        }
        let positions = action.positions(&rects);
        if positions.iter().zip(&rects).all(|(p, r)| *p == (r.x, r.y)) {
            return;
        }
        self.push_canvas_undo();
        for (key, pos) in keys.iter().zip(positions) {
            if let Some(f) = self.canvas.frame_mut(key) {
                (f.x, f.y) = pos;
            }
        }
        self.save_canvas_now();
    }

    pub(super) fn start_place(&mut self, kind: Place, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let input = cx.new_entity(|icx| {
            let mut input = TextInputState::new(icx)
                .a11y_label("Canvas name")
                .on_submit(move |name, win, app| {
                    if let Some(wb) = weak.upgrade() {
                        app.update_entity(&wb, |wb, cx| {
                            wb.save_place(name, win, cx);
                            cx.notify();
                        });
                    }
                });
            input.set_max_length(Some(64));
            input
        });
        let focus = input.read(cx).focus_handle().clone();
        self.canvas_tools.panel = Some(Panel::Places);
        self.canvas_tools.editor_epoch = self.canvas_tools.editor_epoch.wrapping_add(1).max(1);
        self.canvas_tools.editor = Some(Editor {
            kind,
            input,
            error: None,
        });
        if !self.focus_section(protocol::CANVAS, window, cx.app_mut()) {
            window.focus(&focus, cx.app_mut());
        }
    }

    pub(super) fn save_place(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.canvas_tools.editor else {
            return;
        };
        let name = name.trim().to_owned();
        let places = &self.canvas.places;
        let duplicate = match edit.kind {
            Place::Section => places.sections.iter().any(|s| s.name == name),
            Place::View => places.views.iter().any(|v| v.name == name),
        };
        let members = self.canvas.selection_keys();
        edit.error = if name.is_empty() {
            Some("Enter a name")
        } else if duplicate {
            Some("Name already in use")
        } else if matches!(edit.kind, Place::Section) && members.is_empty() {
            Some("Select frames first")
        } else {
            None
        };
        if edit.error.is_some() {
            return;
        }
        let kind = edit.kind;
        self.push_canvas_undo();
        match kind {
            Place::Section => self.canvas.places.sections.push(Section { name, members }),
            Place::View => self.canvas.places.views.push(SavedView {
                name,
                camera: self.canvas.camera,
            }),
        }
        self.canvas_tools.editor = None;
        self.focus_canvas(window, cx);
        self.save_canvas_now();
    }

    pub(super) fn recall(&mut self, kind: Place, index: usize) {
        match kind {
            Place::Section => {
                let Some(section) = self.canvas.places.sections.get(index) else {
                    return;
                };
                let keys: Vec<_> = self
                    .visible_frame_refs()
                    .iter()
                    .map(|f| f.key())
                    .filter(|k| section.members.contains(k))
                    .collect();
                if keys.is_empty() {
                    self.flash("No frames in this section are on the canvas.");
                    return;
                }
                let primary = self.canvas.selected.clone().filter(|k| keys.contains(k));
                self.capture_open_frame_for_hold();
                self.canvas.replace_selection(keys, primary);
                self.slow_dirty = true;
                self.fit_selection();
            }
            Place::View => {
                let Some(view) = self.canvas.places.views.get(index) else {
                    return;
                };
                self.canvas.camera = view.camera;
                self.needs_initial_fit = false;
                self.save_canvas_now();
            }
        }
        self.canvas_tools = Tools::default();
    }

    pub(super) fn delete_place(&mut self, kind: Place, index: usize) {
        let len = match kind {
            Place::Section => self.canvas.places.sections.len(),
            Place::View => self.canvas.places.views.len(),
        };
        if index >= len {
            return;
        }
        let (what, name) = match kind {
            Place::Section => ("section", self.canvas.places.sections[index].name.clone()),
            Place::View => ("view", self.canvas.places.views[index].name.clone()),
        };
        self.push_canvas_undo();
        match kind {
            Place::Section => {
                self.canvas.places.sections.remove(index);
            }
            Place::View => {
                self.canvas.places.views.remove(index);
            }
        }
        self.save_canvas_now();
        self.flash_calm(format!("Deleted {what} “{name}”. Ctrl+Z brings it back."));
    }

    pub(super) fn pan_canvas_to(
        &mut self,
        x: f32,
        y: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let vp = self.preview.pane.get();
        let zoom = self.canvas.camera.zoom;
        self.canvas.camera.pan_x = vp.width.0 * 0.5 - x * zoom;
        self.canvas.camera.pan_y = vp.height.0 * 0.5 - y * zoom;
        self.needs_initial_fit = false;
        self.focus_canvas(window, cx);
        self.save_canvas_now();
    }
}

fn control(
    id: impl Into<String>,
    name: impl Into<String>,
    enabled: bool,
    p: DeskPalette,
    cx: &Context<Workbench>,
    action: impl Fn(&mut Workbench, &mut Window, &mut Context<Workbench>) + 'static,
) -> Div {
    css::press_enabled(
        id,
        name,
        enabled,
        cx.listener(move |wb: &mut Workbench, _, win, cx| {
            wb.context_menu = None;
            wb.empty_menu = None;
            wb.focus_canvas(win, cx);
            action(wb, win, cx);
            cx.notify();
        }),
    )
    .flex()
    .flex_shrink_0()
    .h(px(30.))
    .items_center()
    .justify_center()
    .rounded(px(4.))
    .when(enabled, |d| {
        d.hover(move |s| s.bg(p.surface_hover))
            .focus(move |s| s.bg(p.surface_selected))
    })
}

fn menu_icons(
    range: std::ops::Range<usize>,
    count: usize,
    p: DeskPalette,
    cx: &Context<Workbench>,
) -> Div {
    let mut row = div().flex().items_center().flex_shrink_0();
    for &(kind, name) in &selection_view::ACTIONS[range] {
        let action = arrange_from_kind(kind);
        let key = format!("menu-{kind:?}");
        let enabled = count >= action.minimum();
        let tip = if enabled {
            name.to_owned()
        } else {
            format!("{name} (select 3 or more)")
        };
        let b = control(key.clone(), name, enabled, p, cx, move |wb, _, _| {
            wb.arrange(action)
        })
        .w(px(30.))
        .a11y_tooltip(tip.clone())
        .child(selection_view::symbol(
            kind,
            if enabled { p.ink } else { p.ink_muted },
        ));
        row = row.child(adw::tooltip(b, key, tip));
    }
    row
}

pub(super) fn menu_actions(count: usize, p: DeskPalette, cx: &Context<Workbench>) -> Div {
    div()
        .flex()
        .flex_col()
        .px(px(8.))
        .pb(px(4.))
        .border_b_1()
        .border_color(p.border)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(css::line(SMALL, p.ink_dim, "Align"))
                .child(menu_icons(0..6, count, p, cx)),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(css::line(SMALL, p.ink_dim, "Space / tidy"))
                .child(menu_icons(6..9, count, p, cx)),
        )
        .child(
            div()
                .flex()
                .items_center()
                .child(
                    control("menu-fit", "Fit selection", true, p, cx, |wb, _, _| {
                        wb.fit_selection()
                    })
                    .flex_1()
                    .child(css::line(LABEL, p.ink, "Fit selection")),
                )
                .child(
                    control("menu-section", "New section", true, p, cx, |wb, w, c| {
                        wb.start_place(Place::Section, w, c)
                    })
                    .flex_1()
                    .child(css::line(LABEL, p.ink, "New section")),
                ),
        )
}

pub(super) fn sections(
    wb: &Workbench,
    vp: (f32, f32),
    p: DeskPalette,
    cx: &Context<Workbench>,
) -> (Vec<AnyElement>,Vec<AnyElement>) {
    let mut outlines = Vec::new();
    let mut out = Vec::new();
    if wb.canvas.places.sections.is_empty() {
        return (outlines,out);
    }
    let visible = wb.visible_frame_refs();
    let mut labels: Vec<ScreenRect> = Vec::new();
    for (i, section) in wb.canvas.places.sections.iter().enumerate() {
        let mut rects = visible
            .iter()
            .filter(|f| section.members.contains(&f.key()))
            .map(|f| canvas::frame_screen_rects(f.x, f.y, f.preset, wb.canvas.camera).outer);
        let Some(first) = rects.next() else { continue };
        let r = rects.fold(first, |a, b| {
            let x = a.x.min(b.x);
            let y = a.y.min(b.y);
            ScreenRect {
                x,
                y,
                w: a.right().max(b.right()) - x,
                h: a.bottom().max(b.bottom()) - y,
            }
        });
        if !r.intersects_viewport(vp, 40.) {
            continue;
        }
        let pad = (12. * wb.canvas.camera.zoom).clamp(1.,12.);
        outlines.push(div().absolute().left(px(r.x-pad)).top(px(r.y-pad))
            .w(px(r.w+pad*2.)).h(px(r.h+pad*2.))
            .border_1().border_color(p.border_strong).rounded(px(pad.min(7.)))
            .bg(adw::alpha(p.ink,0.025)).into_any_element());
        let w = (section.name.chars().count() as f32 * 7.5 + 22.).clamp(65.,230.);
        let mut badge = ScreenRect { x: (r.x-pad).clamp(0.,(vp.0-w).max(0.)), y:r.y-36.,w,h:31. };
        if wb.canvas.camera.zoom < 0.3 && r.x > w + 9. {
            badge.x = r.x-w-9.;
            badge.y = r.y;
        }
        if badge.y + badge.h < 0. || badge.y > vp.1 {continue;}
        badge.y = badge.y.max(0.);
        // Prefer the space immediately above the group's left edge. Move only
        // its label on crowded overviews, never the user's saved frames.
        while labels.iter().any(|other| other.intersects(badge)) {
            badge.y += badge.h + 2.;
        }
        labels.push(badge);
        out.push(control(format!("section-{i}"),format!("Select section {}",section.name),true,p,cx,
                move |wb,_,_|wb.recall(Place::Section,i))
            .absolute().left(px(badge.x)).top(px(badge.y)).w(px(w)).px(px(7.))
            .bg(p.rail).border_1().border_color(p.border_strong).occlude()
            .on_mouse_down(MouseButton::Left,|_,w,_|w.stop_propagation())
            .child(css::ellipsized(SMALL.bold(),p.ink,&section.name)).into_any_element());
    }
    (outlines,out)
}

fn hud_model(wb: &Workbench, vp: (f32, f32), cx: &App) -> CanvasHudModel {
    let tools = &wb.canvas_tools;
    let panel = tools.panel.map(|p| match p {
        Panel::Places => CanvasPanel::Places,
        Panel::Help => CanvasPanel::Help,
    });
    let editor = tools.editor.as_ref().map(|e| CanvasEditorModel {
        kind: match e.kind {
            Place::Section => CanvasPlaceKind::Section,
            Place::View => CanvasPlaceKind::View,
        },
        text: e.input.read(cx).text().to_owned(),
        epoch: tools.editor_epoch,
        error: e.error.map(str::to_owned),
    });
    let map =
        (panel.is_none() && wb.canvas.options.minimap && vp.0 > 210. && vp.1 > 184.).then(|| {
            let camera = wb.canvas.camera;
            let (x, y) = camera.screen_to_canvas((0., 0.));
            let viewport = [x, y, vp.0 / camera.zoom, vp.1 / camera.zoom];
            let frames = wb
                .visible_frame_refs()
                .into_iter()
                .map(|f| {
                    let CanvasRect { x, y, w, h } = f.canvas_rect();
                    ([x, y, w, h], wb.canvas.is_in_selection(&f.key()))
                })
                .collect();
            MinimapModel { viewport, frames }
        });
    CanvasHudModel {
        vp_w: vp.0,
        vp_h: vp.1,
        panel,
        grid_snap: wb.canvas.options.grid_snap,
        guides: wb.canvas.options.guides,
        minimap: wb.canvas.options.minimap,
        has_selection: wb.canvas.selected.is_some(),
        sections: wb
            .canvas
            .places
            .sections
            .iter()
            .map(|s| s.name.clone())
            .collect(),
        views: wb
            .canvas
            .places
            .views
            .iter()
            .map(|v| v.name.clone())
            .collect(),
        editor,
        map,
    }
}

pub(super) fn render(
    wb: &mut Workbench,
    union: Option<ScreenRect>,
    vp: (f32, f32),
    p: DeskPalette,
    window: &mut Window,
    cx: &mut Context<Workbench>,
) -> Vec<AnyElement> {
    let mut out = Vec::new();
    if vp.0 < 150. || vp.1 < 80. || wb.preview.gesture.is_layout() {
        if let Some(sections) = &mut wb.sections {
            sections.hide(protocol::CANVAS);
            sections.hide(protocol::SELECTION);
        }
        return out;
    }

    let emit: Emit = Rc::new(cx.value_listener(|this, action, win, cx| {
        this.section_action(action, win, cx);
    }));

    if let Some(bounds) = union
        .filter(|_| vp.0 >= 296. && wb.context_menu.is_none() && wb.canvas_tools.panel.is_none())
    {
        let narrow = vp.0 < 475.;
        let (width, height) = selection_view::toolbar_size(narrow);
        let x = (bounds.x + (bounds.w - width) * 0.5).clamp(6., (vp.0 - width - 6.).max(6.));
        let clearance = if !wb.canvas.places.sections.is_empty() && bounds.y > height + 50. {
            44.
        } else {
            8.
        };
        let y = if bounds.y > height + clearance + 4. {
            bounds.y - height - clearance
        } else if bounds.bottom() + height + 12. < vp.1 {
            bounds.bottom() + 8.
        } else {
            6.
        };
        let sel_model = SelectionModel {
            count: wb.canvas.selection.len(),
            narrow,
        };
        let bar = if let Some(pane) = wb.mount(
            super::sections::Model::Selection(sel_model.clone()),
            window,
            cx,
        ) {
            pane.absolute().left(px(x)).top(px(y)).into_any_element()
        } else {
            selection_view::render(&sel_model, p, &emit)
                .absolute()
                .left(px(x))
                .top(px(y))
                .when(wb.sections.is_some(), |d| {
                    d.on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, ev, win, cx| {
                            this.fix_section(protocol::SELECTION, ev, win, cx)
                        }),
                    )
                })
                .into_any_element()
        };
        out.push(bar);
    } else if let Some(sections) = &mut wb.sections {
        sections.hide(protocol::SELECTION);
    }

    let hud = Rc::new(hud_model(wb, vp, cx));
    let (hud_w, hud_h) = canvas_view::hud_size(&hud);
    let hud_el = if let Some(pane) =
        wb.mount(super::sections::Model::Canvas(hud.clone()), window, cx)
    {
        pane.absolute()
            .right(px(12.))
            .bottom(px(12.))
            .into_any_element()
    } else {
        let editor_input = wb.canvas_tools.editor.as_ref().map(|e| e.input.clone());
        let (editor_text, editor_focused) = editor_input
            .as_ref()
            .map(|i| {
                let s = i.read(cx);
                (s.text().to_owned(), s.focus_handle().is_focused(window))
            })
            .unwrap_or_default();
        canvas_view::render(
            &hud,
            p,
            &wb.canvas_tools.scroll,
            editor_input.as_ref(),
            &editor_text,
            editor_focused,
            &emit,
        )
        .absolute()
        .right(px(12.))
        .bottom(px(12.))
        .w(px(hud_w))
        .h(px(hud_h))
        .when(wb.sections.is_some(), |d| {
            d.on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev, win, cx| this.fix_section(protocol::CANVAS, ev, win, cx)),
            )
        })
        .into_any_element()
    };
    out.push(hud_el);
    out
}
