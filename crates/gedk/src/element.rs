//! `Element` 3-phase lifecycle (`request_layout`, `prepaint`, `paint`), `Render`, `RenderOnce`,
//! `IntoElement`, `AnyElement`, and `ElementId`.

use std::hash::{DefaultHasher, Hash, Hasher};

use crate::app::{App, Context};
use crate::elements::text::{TextElement, TextLayoutState};
use crate::entity::Entity;
use crate::geometry::{Bounds, Pixels, Point};
use crate::layout::LayoutId;
use crate::style::SharedString;
use crate::window::Window;

/// Identifier attached to stateful elements (e.g. `div().id("submit-btn")`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ElementId {
    Name(SharedString),
    Integer(usize),
    NamedInteger(SharedString, usize),
}

impl From<&'static str> for ElementId {
    fn from(s: &'static str) -> Self {
        Self::Name(SharedString::new_static(s))
    }
}

impl From<String> for ElementId {
    fn from(s: String) -> Self {
        Self::Name(SharedString::from(s))
    }
}

impl From<SharedString> for ElementId {
    fn from(s: SharedString) -> Self {
        Self::Name(s)
    }
}

impl From<usize> for ElementId {
    fn from(n: usize) -> Self {
        Self::Integer(n)
    }
}

impl From<(&'static str, usize)> for ElementId {
    fn from((s, n): (&'static str, usize)) -> Self {
        Self::NamedInteger(SharedString::new_static(s), n)
    }
}

impl From<(&'static str, u64)> for ElementId {
    fn from((s, n): (&'static str, u64)) -> Self {
        Self::NamedInteger(SharedString::new_static(s), n as usize)
    }
}

/// Path-qualified unique element identifier valid across frames for state persistence.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GlobalElementId(pub Vec<ElementId>);

impl GlobalElementId {
    pub fn stable_hash(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.hash(&mut h);
        h.finish()
    }
}

/// Core 3-phase element protocol (`request_layout` -> `prepaint` -> `paint`).
pub trait Element: 'static + Sized {
    type RequestLayoutState: 'static;
    type PrepaintState: 'static;

    fn id(&self) -> Option<ElementId>;

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState);

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState;

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    );
}

/// Conversion into a type-erased [`AnyElement`].
pub trait IntoElement: Sized {
    type Element: Element;

    fn into_element(self) -> Self::Element;

    fn into_any_element(self) -> AnyElement {
        AnyElement::new(self.into_element())
    }
}

impl<E: Element> IntoElement for E {
    type Element = E;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// Stateful retained view stored as `Entity<V>` inside [`App`].
pub trait Render: 'static + Sized {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement;
}

/// Stateless value component rendered once per frame.
pub trait RenderOnce: 'static + Sized {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement;
}

/// Element adapter wrapping a [`RenderOnce`] component.
pub struct Component<T: RenderOnce> {
    component: Option<T>,
}

impl<T: RenderOnce> Component<T> {
    pub fn new(component: T) -> Self {
        Self {
            component: Some(component),
        }
    }
}

impl<T: RenderOnce> Element for Component<T> {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut child = self
            .component
            .take()
            .expect("RenderOnce component already rendered")
            .render(window, cx)
            .into_any_element();
        let layout_id = child.request_layout(window, cx);
        (layout_id, child)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.prepaint_at(bounds, window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.paint_at(bounds, window, cx);
    }
}

/// Element adapter rendering an [`Entity<V>`] where `V: Render`.
pub struct ViewElement<V: Render> {
    entity: Entity<V>,
}

impl<V: Render> Element for ViewElement<V> {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Integer(self.entity.entity_id().raw() as usize))
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut rendered = cx.update_entity(&self.entity, |view, view_cx| {
            view.render(window, view_cx).into_any_element()
        });
        let layout_id = rendered.request_layout(window, cx);
        (layout_id, rendered)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.prepaint_at(bounds, window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.paint_at(bounds, window, cx);
    }
}

impl<V: Render> IntoElement for Entity<V> {
    type Element = ViewElement<V>;

    fn into_element(self) -> Self::Element {
        ViewElement { entity: self }
    }
}

/// Empty no-op element (useful for `Option<E>`).
pub struct Empty;

impl Element for Empty {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = crate::style::Style {
            display: crate::style::Display::None,
            ..Default::default()
        };
        (window.request_layout(&style, &[]), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut (),
        _prepaint: &mut (),
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

impl<E: IntoElement> IntoElement for Option<E> {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        match self {
            Some(e) => e.into_any_element(),
            None => AnyElement::empty(),
        }
    }

    fn into_any_element(self) -> AnyElement {
        self.into_element()
    }
}

trait ElementObject {
    fn id(&self) -> Option<ElementId>;
    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> LayoutId;
    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    );
    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    );
}

struct DrawableElement<E: Element> {
    element: E,
    request_layout_state: Option<E::RequestLayoutState>,
    prepaint_state: Option<E::PrepaintState>,
}

impl<E: Element> ElementObject for DrawableElement<E> {
    fn id(&self) -> Option<ElementId> {
        self.element.id()
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> LayoutId {
        let (lid, state) = self.element.request_layout(id, window, cx);
        self.request_layout_state = Some(state);
        lid
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let req_state = self
            .request_layout_state
            .as_mut()
            .expect("request_layout must run before prepaint");
        let ps = self.element.prepaint(id, bounds, req_state, window, cx);
        self.prepaint_state = Some(ps);
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let req_state = self
            .request_layout_state
            .as_mut()
            .expect("request_layout must run before paint");
        let pp_state = self
            .prepaint_state
            .as_mut()
            .expect("prepaint must run before paint");
        self.element
            .paint(id, bounds, req_state, pp_state, window, cx);
    }
}

enum AnyElementInner {
    Empty,
    Text {
        element: TextElement,
        layout_state: Option<TextLayoutState>,
    },
    Boxed(Box<dyn ElementObject>),
}

/// Type-erased element capable of running through `request_layout` -> `prepaint` -> `paint`.
pub struct AnyElement {
    inner: AnyElementInner,
    layout_id: Option<LayoutId>,
    global_id: Option<GlobalElementId>,
    bounds: Bounds<Pixels>,
    /// How far the element's unrounded layout position lies from `bounds.origin`, once
    /// prepaint has placed it.
    residual: Option<Point<Pixels>>,
}

impl AnyElement {
    pub fn new<E: Element>(element: E) -> Self {
        Self {
            inner: AnyElementInner::Boxed(Box::new(DrawableElement {
                element,
                request_layout_state: None,
                prepaint_state: None,
            })),
            layout_id: None,
            global_id: None,
            bounds: Bounds::ZERO,
            residual: None,
        }
    }

    #[inline]
    pub(crate) fn empty() -> Self {
        Self {
            inner: AnyElementInner::Empty,
            layout_id: None,
            global_id: None,
            bounds: Bounds::ZERO,
            residual: None,
        }
    }

    #[inline]
    pub(crate) fn from_text(element: TextElement) -> Self {
        Self {
            inner: AnyElementInner::Text {
                element,
                layout_state: None,
            },
            layout_id: None,
            global_id: None,
            bounds: Bounds::ZERO,
            residual: None,
        }
    }

    pub fn layout_id(&self) -> Option<LayoutId> {
        self.layout_id
    }

    pub fn bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }

    pub fn request_layout(&mut self, window: &mut Window, cx: &mut App) -> LayoutId {
        match &mut self.inner {
            AnyElementInner::Empty => {
                let (layout_id, ()) = Empty.request_layout(None, window, cx);
                self.layout_id = Some(layout_id);
                layout_id
            }
            AnyElementInner::Text {
                element,
                layout_state,
            } => {
                let (layout_id, state) = element.request_layout(None, window, cx);
                *layout_state = Some(state);
                self.layout_id = Some(layout_id);
                layout_id
            }
            AnyElementInner::Boxed(inner) => {
                let gid = inner.id().map(|id| window.push_element_id(id));
                let layout_id = inner.request_layout(gid.as_ref(), window, cx);
                if gid.is_some() {
                    window.pop_element_id();
                }
                self.global_id = gid;
                self.layout_id = Some(layout_id);
                layout_id
            }
        }
    }

    pub fn prepaint_at(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        self.bounds = bounds;
        let residual = *self.residual.get_or_insert(window.layout_residual());
        let outer = window.replace_layout_residual(residual);
        self.prepaint_inner(bounds, window, cx);
        window.replace_layout_residual(outer);
    }

    fn prepaint_inner(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        match &mut self.inner {
            AnyElementInner::Empty => {}
            AnyElementInner::Text {
                element,
                layout_state,
            } => {
                let req = layout_state
                    .as_mut()
                    .expect("request_layout must run before prepaint");
                element.prepaint(None, bounds, req, window, cx);
            }
            AnyElementInner::Boxed(inner) => {
                let pushed = if let Some(id) = inner.id() {
                    window.push_element_id_only(id);
                    true
                } else {
                    false
                };
                inner.prepaint(self.global_id.as_ref(), bounds, window, cx);
                if pushed {
                    window.pop_element_id();
                }
            }
        }
    }

    pub fn prepaint_with_origin(
        &mut self,
        parent_origin: crate::geometry::Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let lid = self
            .layout_id
            .expect("request_layout must run before prepaint");
        let bounds = window.layout_bounds(lid, parent_origin);
        let own = window.rounding_residual(lid);
        let outer = window.layout_residual();
        self.residual = Some(Point::new(
            Pixels(outer.x.0 + own.x.0),
            Pixels(outer.y.0 + own.y.0),
        ));
        self.prepaint_at(bounds, window, cx);
    }

    pub fn paint_at(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let residual = self.residual.unwrap_or(window.layout_residual());
        let outer = window.replace_layout_residual(residual);
        self.paint_inner(bounds, window, cx);
        window.replace_layout_residual(outer);
    }

    fn paint_inner(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        match &mut self.inner {
            AnyElementInner::Empty => {}
            AnyElementInner::Text {
                element,
                layout_state,
            } => {
                let req = layout_state
                    .as_mut()
                    .expect("request_layout must run before paint");
                let mut pp = ();
                element.paint(None, bounds, req, &mut pp, window, cx);
            }
            AnyElementInner::Boxed(inner) => {
                inner.paint(self.global_id.as_ref(), bounds, window, cx);
            }
        }
    }

    pub fn paint(&mut self, window: &mut Window, cx: &mut App) {
        let bounds = self.bounds;
        self.paint_at(bounds, window, cx);
    }
}

impl Element for AnyElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        match &self.inner {
            AnyElementInner::Empty | AnyElementInner::Text { .. } => None,
            AnyElementInner::Boxed(inner) => inner.id(),
        }
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (AnyElement::request_layout(self, window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        _req: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.prepaint_at(bounds, window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        _req: &mut (),
        _prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.paint_at(bounds, window, cx);
    }
}
