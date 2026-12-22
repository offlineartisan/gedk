//! Static studies share the Workbench canvas and gestures, but never enter the project store.
use super::{chat_view, css, to_chat_release, DeskPalette, ReleaseTarget, Study, CAPTION, DESIGNS, STUDIES};
use crate::workbench::canvas::{Camera, CanvasRect, ScreenRect};
use gedk::prelude::*;
use std::sync::Arc;
use std::time::Instant;

const GAP: f32 = 56.;
const HEADER: f32 = 34.;
const INSET: f32 = 6.;
const LAYOUT_GAP: f32 = 12.;

struct Picture {
    source: ImageSource,
    width: f32,
    height: f32,
}

impl Picture {
    fn new(png: &'static [u8]) -> Self {
        // Embedded PNGs have a fixed IHDR. Let the window cache decode pixels off-thread.
        Self {
            source: ImageSource::Bytes(Arc::from(png)),
            width: u32::from_be_bytes(png[16..20].try_into().unwrap()) as f32,
            height: u32::from_be_bytes(png[20..24].try_into().unwrap()) as f32,
        }
    }
}

pub(in crate::ui::workbench) struct Board {
    design: usize,
    sample: usize,
    rect: CanvasRect,
    pictures: Vec<Picture>,
}

impl Board {
    pub(in crate::ui::workbench) fn example(design: usize, sample: usize) -> Self {
        Self::new(
            design,
            sample,
            &STUDIES[design][sample],
            ReleaseTarget::DesktopApp { platform: Default::default() },
        )
    }

    pub(in crate::ui::workbench) fn fitted(
        &self,
        width: f32,
        height: f32,
        selected: bool,
        p: DeskPalette,
    ) -> Div {
        let scale = (width / self.rect.w)
            .min(height / self.rect.h)
            .clamp(0.1, 1.);
        self.render(scale, selected, p)
    }

    fn new(design: usize, sample: usize, study: &Study, release: ReleaseTarget) -> Self {
        let pictures = vec![Picture::new(study.picture(release))];
        let w = pictures.iter().map(|pic| pic.width).fold(0., f32::max);
        let h = pictures.iter().map(|pic| pic.height).sum::<f32>()
            + LAYOUT_GAP * pictures.len().saturating_sub(1) as f32;
        Self {
            design,
            sample,
            rect: CanvasRect {
                x: 0.,
                y: 0.,
                w: w + 2. * INSET,
                h: h + HEADER + 2. * INSET,
            },
            pictures,
        }
    }

    fn render(&self, scale: f32, selected: bool, p: DeskPalette) -> Div {
        let style = &DESIGNS[self.design];
        let name = format!("{} · {}", style.name, chat_view::SAMPLES[self.sample]);
        let width = self.rect.w * scale;
        let title = if width < 190. {
            style.name.to_owned()
        } else {
            name.clone()
        };
        let color = if selected { p.accent } else { p.ink_dim };
        // Reserve a line at overview zoom without stretching the static artwork.
        let height = self.rect.h * scale;
        let show_title = width >= 150. && height >= 82.;
        let image_scale = if show_title {
            scale.min((height - 25.) / (self.rect.h - HEADER))
        } else {
            scale
        };
        let mut board = div()
            .w(px(width))
            .h(px(height))
            .flex()
            .flex_col()
            .items_center()
            .justify_end()
            .pb(px(INSET * image_scale))
            .overflow_hidden()
            .border_1()
            .border_color(if selected { p.accent } else { p.border_strong })
            .bg(p.rail)
            .a11y_role(AccessibilityRole::Region)
            .a11y_name(name)
            .a11y_selected(selected);
        if show_title {
            board = board.child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w_full()
                    .flex_1()
                    .min_h(px(0.))
                    .child(css::line(CAPTION.bold(), color, title)),
            );
        }
        for (i, pic) in self.pictures.iter().enumerate() {
            board = board.child(
                div()
                    .relative()
                    .flex_shrink_0()
                    .mt(px(if i == 0 { 0. } else { LAYOUT_GAP * image_scale }))
                    .w(px(pic.width * image_scale))
                    .h(px(pic.height * image_scale))
                    .child(super::super::preview::skeleton(p, false))
                    .child(img(pic.source.clone()).absolute().inset_0().size_full()),
            );
        }
        board
    }
}

struct CameraMove {
    from: Camera,
    to: Camera,
    start: Instant,
}

impl CameraMove {
    fn sample(&self, now: Instant) -> Option<Camera> {
        let t = now.saturating_duration_since(self.start).as_secs_f32() / 0.36;
        if t >= 1. {
            return None;
        }
        let t = t * t * (3. - 2. * t);
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Some(Camera {
            pan_x: mix(self.from.pan_x, self.to.pan_x),
            pan_y: mix(self.from.pan_y, self.to.pan_y),
            zoom: mix(self.from.zoom, self.to.zoom),
        })
    }
}

#[derive(Default)]
pub(in crate::ui::workbench) struct Gallery {
    boards: Vec<Board>,
    selected: usize,
    pub active: bool,
    pub camera: Camera,
    viewport: (f32, f32),
    movement: Option<CameraMove>,
    recenter: bool,
    overview: bool,
}

impl Gallery {
    pub(super) fn new(release: ReleaseTarget, design: usize, sample: usize) -> Self {
        let mut gallery = Self::default();
        // Wrap whole three-instrument columns so the overview fits at minimum zoom.
        let range = chat_view::design_range(Some(to_chat_release(release)));
        let columns = match release {
            ReleaseTarget::AudioPlugin { .. } => 10,
            ReleaseTarget::DesktopApp { .. } => 5,
        };
        let mut x = 0.;
        let mut top = 0.;
        let mut bottom = 0_f32;
        for (idx, studies) in STUDIES.iter().enumerate().skip(range.start).take(range.len()) {
            let column_index = idx - range.start;
            if column_index > 0 && column_index % columns == 0 {
                x = 0.;
                top = bottom + GAP + 185.;
            }
            let mut y = top;
            let column = gallery.boards.len();
            let mut column_width = 0_f32;
            for (i, study) in studies.iter().enumerate() {
                let mut board = Board::new(idx, i, study, release);
                board.rect.x = x;
                board.rect.y = y;
                column_width = column_width.max(board.rect.w);
                y += board.rect.h + GAP;
                gallery.boards.push(board);
            }
            for board in &mut gallery.boards[column..] {
                board.rect.x += (column_width - board.rect.w) * 0.5;
            }
            bottom = bottom.max(y);
            x += column_width + GAP;
        }
        gallery.select(design, sample);
        gallery
    }

    pub(super) fn select(&mut self, design: usize, sample: usize) {
        if let Some(i) = self
            .boards
            .iter()
            .position(|b| b.design == design && b.sample == sample)
        {
            self.overview = false;
            self.selected = i;
            self.recenter = true;
        }
    }

    pub fn update(&mut self, active: bool, viewport: (f32, f32), win: &mut Window) {
        let entering = active && !self.active;
        self.active = active && !self.boards.is_empty();
        if !self.active {
            self.movement = None;
            return;
        }
        let resized = self.viewport != viewport;
        self.viewport = viewport;
        let reduced = win.prefers_reduced_motion();
        if entering || (resized && self.overview) {
            self.fit_all();
            return;
        }
        if resized || self.recenter {
            self.recenter = false;
            let mut to = Camera::default();
            to.fit_all(&[self.boards[self.selected].rect], viewport, 36.);
            if resized || reduced || self.camera == to {
                self.camera = to;
                self.movement = None;
            } else {
                self.movement = Some(CameraMove {
                    from: self.camera,
                    to,
                    start: win.animation_time(),
                });
            }
        }
        if let Some(movement) = &self.movement {
            if let Some(camera) = movement.sample(win.animation_time()).filter(|_| !reduced) {
                self.camera = camera;
                win.request_animation_frame();
            } else {
                self.camera = movement.to;
                self.movement = None;
            }
        }
    }

    pub fn change_height(&mut self, release: ReleaseTarget) {
        let Some(selected) = self.boards.get(self.selected) else { return };
        let mut next = Self::new(release, selected.design, selected.sample);
        next.viewport = self.viewport;
        next.active = self.active;
        if self.overview {
            next.fit_all();
        } else {
            // Preserve the zoom and the position of the study at the viewport centre.
            let center = self.camera.screen_to_canvas((self.viewport.0/2.,self.viewport.1/2.));
            let distance = |r: CanvasRect| (center.0-r.x-r.w/2.).hypot(center.1-r.y-r.h/2.);
            let nearest = self.boards.iter().enumerate().min_by(|(_,a),(_,b)|distance(a.rect).total_cmp(&distance(b.rect))).unwrap().0;
            let a = self.boards[nearest].rect;
            let b = next.boards[nearest].rect;
            let cam = next.take_control();
            *cam = self.camera;
            cam.pan_x += (a.x-b.x+(a.w-b.w)/2.)*cam.zoom;
            cam.pan_y += (a.y-b.y+(a.h-b.h)/2.)*cam.zoom;
        }
        *self = next;
    }

    pub fn take_control(&mut self) -> &mut Camera {
        self.overview = false;
        self.movement = None;
        self.recenter = false;
        &mut self.camera
    }

    pub fn fit_all(&mut self) {
        let rects: Vec<_> = self.boards.iter().map(|b| b.rect).collect();
        let vp = self.viewport;
        self.take_control().fit_all(&rects, vp, 43.);
        self.overview = true;
    }

    pub fn hit(&self, point: (f32, f32)) -> Option<(usize, usize)> {
        let (x, y) = self.camera.screen_to_canvas(point);
        self.boards
            .iter()
            .find(|b| {
                let r = b.rect;
                x >= r.x && x < r.right() && y >= r.y && y < r.bottom()
            })
            .map(|b| (b.design, b.sample))
    }

    pub fn render(&self, p: DeskPalette) -> Div {
        let mut layer = div()
            .absolute()
            .inset_0()
            .size_full()
            .a11y_role(AccessibilityRole::Region)
            .a11y_name("Design gallery");
        for (idx, board) in self.boards.iter().enumerate() {
            let (x, y) = self.camera.canvas_to_screen((board.rect.x, board.rect.y));
            let z = self.camera.zoom;
            let rect = ScreenRect {
                x,
                y,
                w: board.rect.w * z,
                h: board.rect.h * z,
            };
            if board.sample == 0 && rect.intersects_viewport(self.viewport, 42.) {
                let width = self.boards[idx..idx+3].iter().map(|b| b.rect.w*z).fold(0., f32::max);
                let name = DESIGNS[board.design].name;
                let color = if self.selected/3 == idx/3 {p.accent} else {p.ink};
                let title = if width < 155. {name.replace(' ', "\n")} else {name.to_owned()};
                layer = layer.child(div().absolute().left(px(x+(rect.w-width)/2.)).top(px(y-38.))
                    .w(px(width)).h(px(36.)).flex().flex_col().justify_end().overflow_hidden()
                    .child(css::text(css::Ty::sans_ui(11.,1.25).bold(),color,title)));
            }
            if rect.intersects_viewport(self.viewport, 0.) {
                layer = layer.child(
                    board
                        .render(z, idx == self.selected, p)
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .cursor_pointer(),
                );
            }
        }
        layer
    }

    pub(super) fn reference(&self, width: f32, height: f32, p: DeskPalette) -> Option<Div> {
        let board = self.boards.get(self.selected)?;
        Some(
            div()
                .a11y_role(AccessibilityRole::Region)
                .a11y_name("Style reference")
                .flex_shrink_0()
                .child(board.fitted(width, height, false, p)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_height_preserves_the_study_at_the_center_and_zoom() {
        let mut gallery=Gallery::new(ReleaseTarget::AudioPlugin{live_height:false},14,1);
        gallery.viewport=(900.,600.);
        let index=gallery.selected;
        let old=gallery.boards[index].rect;
        let cam=gallery.take_control();
        cam.zoom=1.25;
        cam.pan_x=450.-old.center_x()*cam.zoom;
        cam.pan_y=300.-old.center_y()*cam.zoom;
        gallery.change_height(ReleaseTarget::AudioPlugin{live_height:true});
        assert_eq!(gallery.selected,index);
        assert_eq!(gallery.camera.zoom,1.25);
        let new=gallery.boards[index].rect;
        assert_eq!(gallery.camera.canvas_to_screen((new.center_x(), new.center_y())),(450.,300.));
    }

    #[test]
    fn desktop_platforms_show_their_own_chrome() {
        use crate::workbench::canvas::DesktopPlatform;
        let start = chat_view::AUDIO_DESIGNS;
        let pictures: Vec<_> = DesktopPlatform::ALL
            .into_iter()
            .map(|platform| {
                let board = &Gallery::new(ReleaseTarget::DesktopApp { platform }, start, 0).boards[0];
                (board.design, STUDIES[start][0].picture(ReleaseTarget::DesktopApp { platform }).as_ptr())
            })
            .collect();
        assert!(pictures.iter().all(|(design, _)| *design == start));
        assert_ne!(pictures[0].1, pictures[1].1);
        assert_ne!(pictures[1].1, pictures[2].1);
        assert_ne!(pictures[0].1, pictures[2].1);
    }

    #[test]
    fn all_studies_follow_the_target_and_fit_without_overlap() {
        use crate::workbench::canvas::DesktopPlatform;
        use ReleaseTarget::*;
        // Boards have a natural size at plugin scale: software editors are as wide as
        // their row of sections, hardware editors at least 560×260. A Live body is always 169 px high.
        // Desktop windows draw each app at a fixed size in each platform's chrome.
        let desktop = |platform| DesktopApp { platform };
        for target in [
            desktop(DesktopPlatform::Linux),
            desktop(DesktopPlatform::MacOs),
            desktop(DesktopPlatform::Windows),
            AudioPlugin { live_height: false },
            AudioPlugin { live_height: true },
        ] {
            let live = target == (AudioPlugin { live_height: true });
            let is_desktop = matches!(target, DesktopApp { .. });
            let range = chat_view::design_range(Some(to_chat_release(target)));
            let mut gallery = Gallery::new(target, range.start, 0);
            assert_eq!(gallery.boards.len(), if is_desktop { 30 } else { 60 });
            assert!(gallery.boards.iter().all(|b| range.contains(&b.design)));
            for (i, board) in gallery.boards.iter().enumerate() {
                assert_eq!(board.pictures.len(), 1);
                let picture = &board.pictures[0];
                let (w, h) = (picture.width, picture.height);
                if is_desktop {
                    let expected = [(520., 320.), (560., 340.), (540., 330.)][board.sample];
                    assert_eq!((w, h), expected, "desktop board {i}");
                }
                assert!((260. ..=720.).contains(&w), "board {i} is {w} px wide");
                if live {
                    assert_eq!(h, 169.);
                } else {
                    assert!((120. ..=340.).contains(&h), "board {i} is {h} px high");
                }
                for other in &gallery.boards[..i] {
                    assert!(!board.rect.overlaps_with_gap(other.rect, 0.));
                }
            }
            for (w, h) in [(917., 1030.), (1024., 576.), (1680., 945.), (1896., 1030.)] {
                gallery.viewport = (w - super::super::WIDTH, h - 40.);
                gallery.fit_all();
                for board in &gallery.boards {
                    let r = board.rect;
                    let (x, y) = gallery.camera.canvas_to_screen((r.x, r.y));
                    let (right, bottom) = gallery.camera.canvas_to_screen((r.right(), r.bottom()));
                    assert!(
                        x >= 0.
                            && y >= 0.
                            && right <= gallery.viewport.0
                            && bottom <= gallery.viewport.1
                    );
                    assert_eq!(
                        gallery.hit(((x + right) * 0.5, (y + bottom) * 0.5)),
                        Some((board.design, board.sample))
                    );
                }
            }
        }
    }
}
