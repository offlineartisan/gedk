//! Polychrome RGBA image (`img`) and monochrome tinted icon (`icon`) elements.
//!
//! [`img`] accepts pre-registered [`ImageId`] handles as well as lazy [`ImageSource`] inputs
//! (file paths, encoded image bytes when the `images` feature is enabled, or raw RGBA8 pixel
//! buffers) decoded and uploaded to the GPU automatically on the next render pass.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gedk_platform::{
    ImageId, MonochromeSource, PolychromeSource, SpriteId, TransformationMatrix,
};

use crate::app::App;
use crate::color::Rgba;
use crate::element::{Element, ElementId, GlobalElementId};
use crate::geometry::{Bounds, Length, Pixels};
use crate::layout::LayoutId;
use crate::style::{Style, StyleRefinement, Styled};
use crate::window::Window;

/// Source for an [`ImageElement`] created with [`img`].
#[derive(Clone, Debug)]
pub enum ImageSource {
    /// Pre-registered GPU image handle returned by `Renderer2D::register_rgba_image`.
    Id(ImageId),
    /// Image file on disk (PNG, JPEG, GIF, WebP, BMP, ICO when the `images` feature is enabled),
    /// decoded once and uploaded lazily to the GPU on the next frame.
    Path(PathBuf),
    /// Encoded image bytes in memory (PNG, JPEG, GIF, WebP, BMP, ICO when the `images` feature is
    /// enabled), decoded once and uploaded lazily to the GPU on the next frame.
    Bytes(Arc<[u8]>),
    /// Raw top-down tightly packed RGBA8 pixel buffer (`pixels.len() == width * height * 4`),
    /// uploaded lazily to the GPU on the next frame.
    Rgba {
        width: u32,
        height: u32,
        pixels: Arc<[u8]>,
    },
}

impl ImageSource {
    /// Constructs an [`ImageSource::Rgba`] from raw top-down tightly packed RGBA8 pixels.
    pub fn from_rgba(width: u32, height: u32, pixels: impl Into<Arc<[u8]>>) -> Self {
        Self::Rgba {
            width,
            height,
            pixels: pixels.into(),
        }
    }
}

impl From<ImageId> for ImageSource {
    fn from(id: ImageId) -> Self {
        Self::Id(id)
    }
}

impl From<PathBuf> for ImageSource {
    fn from(path: PathBuf) -> Self {
        Self::Path(path)
    }
}

impl From<&Path> for ImageSource {
    fn from(path: &Path) -> Self {
        Self::Path(path.to_path_buf())
    }
}

impl From<Arc<[u8]>> for ImageSource {
    fn from(bytes: Arc<[u8]>) -> Self {
        Self::Bytes(bytes)
    }
}

impl From<Vec<u8>> for ImageSource {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Bytes(Arc::from(bytes))
    }
}

impl From<&[u8]> for ImageSource {
    fn from(bytes: &[u8]) -> Self {
        Self::Bytes(Arc::from(bytes))
    }
}

/// Constructs a polychrome RGBA image element from an [`ImageId`], file path, encoded image bytes,
/// or raw RGBA8 pixel buffer ([`ImageSource`]).
pub fn img(source: impl Into<ImageSource>) -> ImageElement {
    ImageElement {
        source: source.into(),
        style: StyleRefinement::default(),
        grayscale: false,
        sync_decode: false,
    }
}

/// Polychrome RGBA sprite/image element supporting rounded clipping, opacity, grayscale mode,
/// and lazy post-startup loading from file paths or byte buffers.
pub struct ImageElement {
    source: ImageSource,
    style: StyleRefinement,
    grayscale: bool,
    sync_decode: bool,
}

impl ImageElement {
    pub fn grayscale(mut self, enabled: bool) -> Self {
        self.grayscale = enabled;
        self
    }

    /// Forces synchronous decoding on the UI thread instead of decoding on a background worker.
    /// Useful for small startup assets that must be visible on the very first frame.
    pub fn sync_decode(mut self, enabled: bool) -> Self {
        self.sync_decode = enabled;
        self
    }
}

impl Styled for ImageElement {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

pub struct ImageLayoutState {
    style: Style,
    resolved_id: Option<ImageId>,
}

impl Element for ImageElement {
    type RequestLayoutState = ImageLayoutState;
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
        let mut style = Style::from_refinement(&self.style);
        let (resolved_id, natural_size) = match &self.source {
            ImageSource::Id(id) => (Some(*id), None),
            other => match window.resolve_lazy_image(other, cx, self.sync_decode) {
                Some((id, w, h)) => (Some(id), Some((w, h))),
                None => (None, None),
            },
        };
        if let Some((nat_w, nat_h)) = natural_size {
            if matches!(style.size.width, Length::Auto) {
                style.size.width = Length::Px(nat_w as f32);
            }
            if matches!(style.size.height, Length::Auto) {
                style.size.height = Length::Px(nat_h as f32);
            }
        }
        let lid = window.request_layout(&style, &[]);
        (lid, ImageLayoutState { style, resolved_id })
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _bounds: Bounds<Pixels>,
        _req: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        if let Some(image_id) = req.resolved_id {
            window.scene_mut().insert_polychrome_sprite(
                bounds.to_rect(),
                PolychromeSource::Image(image_id),
                req.style.corner_radii.to_scene(),
                req.style.opacity,
                self.grayscale,
            );
        }
    }
}

/// Constructs a tinted monochrome sprite/icon element backed by a [`SpriteId`] registered on `Renderer2D`.
pub fn icon(sprite_id: SpriteId) -> IconElement {
    IconElement {
        sprite_id,
        style: StyleRefinement::default(),
        color: None,
        transformation: TransformationMatrix::IDENTITY,
    }
}

/// Tinted monochrome atlas sprite/icon element.
pub struct IconElement {
    sprite_id: SpriteId,
    style: StyleRefinement,
    color: Option<Rgba>,
    transformation: TransformationMatrix,
}

impl IconElement {
    pub fn color(mut self, color: impl Into<Rgba>) -> Self {
        self.color = Some(color.into());
        self
    }

    pub fn with_transformation(mut self, transformation: TransformationMatrix) -> Self {
        self.transformation = transformation;
        self
    }

    pub fn rotate(mut self, radians: f32) -> Self {
        self.transformation = TransformationMatrix::rotate(radians);
        self
    }
}

impl Styled for IconElement {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl Element for IconElement {
    type RequestLayoutState = Style;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let style = Style::from_refinement(&self.style);
        let lid = window.request_layout(&style, &[]);
        (lid, style)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _bounds: Bounds<Pixels>,
        _req: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        style: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        let tint = self
            .color
            .or(style.text_color)
            .unwrap_or_else(|| window.text_style().color)
            .opacity(style.opacity);
        let rect = bounds.to_rect();
        let xform = if self.transformation == TransformationMatrix::IDENTITY {
            TransformationMatrix::IDENTITY
        } else {
            let cx = rect.x + rect.width * 0.5;
            let cy = rect.y + rect.height * 0.5;
            TransformationMatrix::translate(cx, cy)
                .compose(self.transformation)
                .compose(TransformationMatrix::translate(-cx, -cy))
        };
        window.scene_mut().insert_monochrome_sprite_ex(
            rect,
            MonochromeSource::Sprite(self.sprite_id),
            tint.to_array(),
            1.0,
            xform,
            false,
            false,
            None,
        );
    }
}
