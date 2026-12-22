//! Each live view has a stable GPU image. The UI publishes the newest frame here and `main.rs` calls
//! [`flush`] just before `render_to_renderer`, so a frame costs one copy and one texture
//! upload, with no hashing and no image-cache churn. Everything here is thread-local to the UI
//! thread, which owns the renderer.
//!
//! A window with no renderer hook (a headless test, or a host that never calls [`flush`])
//! draws the frame through [`image_source`]'s fallback instead: the content-keyed RGBA path,
//! which costs a hash and a cache entry per frame but needs no plumbing.

use std::cell::RefCell;
use std::sync::Arc;

use gedk::platform::ImageId;
use gedk::renderer::Renderer2D;
use gedk::ImageSource;

use super::host::RgbaFrame;

/// The stable image id the preview draws. The registry counts up from 1 and lazy images set
/// bit 63, so this id collides with neither.
pub const PREVIEW_IMAGE: ImageId = ImageId(0x4000_0000_5742_0001);

#[derive(Default)]
struct Slot {
    current: Option<Arc<RgbaFrame>>,
    pending: bool,
    published: u64,
    uploaded: Option<(u32, u32)>,
    uploads: u64,
    // Set once `flush` runs, which proves a renderer draws this thread's windows.
    renderer: bool,
}

thread_local! {
    static SLOT: RefCell<Slot> = RefCell::new(Slot::default());
}

/// Makes `f` the frame the preview shows and marks it for upload on the next [`flush`].
pub fn publish(f: Arc<RgbaFrame>) {
    SLOT.with(|s| {
        let mut s = s.borrow_mut();
        s.current = Some(f);
        s.pending = true;
        s.published += 1;
    });
}

/// Returns the frame the preview shows, if any.
pub fn current() -> Option<Arc<RgbaFrame>> {
    SLOT.with(|s| s.borrow().current.clone())
}

/// Returns how many frames were published on this thread.
pub fn published_count() -> u64 {
    SLOT.with(|s| s.borrow().published)
}

/// Returns how many times [`flush`] uploaded pixels on this thread.
pub fn upload_count() -> u64 {
    SLOT.with(|s| s.borrow().uploads)
}

/// Forgets the current frame, so the preview shows nothing until the next [`publish`]. The
/// GPU image stays registered and is overwritten by the next upload.
pub fn clear() {
    SLOT.with(|s| {
        let mut s = s.borrow_mut();
        s.current = None;
        s.pending = false;
    });
}

/// Returns what the preview's `img` should draw: [`PREVIEW_IMAGE`] once a renderer flushes
/// this thread, otherwise the current frame's pixels through the window's lazy image path.
/// `None` when there is no frame.
pub fn image_source() -> Option<ImageSource> {
    SLOT.with(|s| source(&s.borrow(), PREVIEW_IMAGE))
}

fn source(s: &Slot, id: ImageId) -> Option<ImageSource> {
    let frame = s.current.as_ref()?;
    if s.renderer {
        return Some(ImageSource::Id(id));
    }
    Some(ImageSource::Rgba {
        width: frame.width,
        height: frame.height,
        pixels: Arc::clone(&frame.pixels),
    })
}

/// What [`flush`] must do with the image for the current frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Upload {
    /// Nothing changed and the image is in place.
    None,
    /// Register under [`PREVIEW_IMAGE`]: first use, a size change, or a missing image.
    Register,
    /// Overwrite the registered image in place.
    Update,
}

fn plan(pending: bool, uploaded: Option<(u32, u32)>, size: (u32, u32), present: bool) -> Upload {
    if !present || uploaded != Some(size) {
        Upload::Register
    } else if pending {
        Upload::Update
    } else {
        Upload::None
    }
}

/// Uploads the current frame to [`PREVIEW_IMAGE`] when one is pending or the image is
/// missing from `r` (a tray window reopening clears it). It calls
/// `register_rgba_image_with_id` on first use, a size change or a missing image, and
/// `update_rgba_image` otherwise. Errors are printed to stderr with a `btv-app:` prefix.
pub fn flush(r: &mut Renderer2D) {
    SLOT.with(|s| upload(&mut s.borrow_mut(), PREVIEW_IMAGE, r));
}

fn upload(s: &mut Slot, id: ImageId, r: &mut Renderer2D) {
    s.renderer = true;
    let Some(frame) = s.current.clone() else {
        return;
    };
    let size = (frame.width, frame.height);
    let expected = frame.width as usize * frame.height as usize * 4;
    if frame.pixels.len() != expected {
        // The supervisor guarantees the length; a mismatch must not reach the GPU.
        if s.pending {
            eprintln!(
                "btv-app: workbench frame {}×{} holds {} bytes, expected {expected}",
                frame.width,
                frame.height,
                frame.pixels.len()
            );
        }
        s.pending = false;
        return;
    }
    let result = match plan(s.pending, s.uploaded, size, r.has_rgba_image(id)) {
        Upload::None => return,
        Upload::Register => {
            r.register_rgba_image_arc_with_id(id, size.0, size.1, Arc::clone(&frame.pixels))
        }
        Upload::Update => r.update_rgba_image_arc(id, size.0, size.1, Arc::clone(&frame.pixels)),
    };
    s.pending = false;
    match result {
        Ok(()) => {
            s.uploaded = Some(size);
            s.uploads += 1;
        }
        Err(err) => {
            // Forget the size so the next frame registers afresh instead of updating.
            s.uploaded = None;
            eprintln!("btv-app: workbench preview upload failed: {err}");
        }
    }
}

/// A section keeps its own frame and GPU allocation, independent of the canvas.
pub(crate) struct SectionSurface {
    slot: RefCell<Slot>,
    id: ImageId,
}

impl SectionSurface {
    pub(crate) fn new(index: u32) -> Self {
        Self {
            slot: Default::default(),
            id: ImageId(PREVIEW_IMAGE.0 + 1 + u64::from(index)),
        }
    }

    pub(crate) fn publish(&mut self, frame: Arc<RgbaFrame>) {
        let s = self.slot.get_mut();
        s.current = Some(frame);
        s.pending = true;
    }

    pub(crate) fn current(&self) -> Option<Arc<RgbaFrame>> {
        self.slot.borrow().current.clone()
    }

    pub(crate) fn image_source(&self) -> Option<ImageSource> {
        source(&self.slot.borrow(), self.id)
    }

    pub(crate) fn flush(&self, r: &mut Renderer2D) {
        upload(&mut self.slot.borrow_mut(), self.id, r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: u32, h: u32) -> Arc<RgbaFrame> {
        Arc::new(RgbaFrame {
            width: w,
            height: h,
            scale: 1.0,
            pixels: vec![7u8; (w * h * 4) as usize].into(),
            seq: 1,
        })
    }

    #[test]
    fn plan_registers_on_first_use_size_change_and_missing_image() {
        assert_eq!(plan(true, None, (4, 4), false), Upload::Register);
        assert_eq!(plan(true, Some((4, 4)), (8, 4), true), Upload::Register);
        assert_eq!(plan(false, Some((4, 4)), (4, 4), false), Upload::Register);
        assert_eq!(plan(true, Some((4, 4)), (4, 4), true), Upload::Update);
        assert_eq!(plan(false, Some((4, 4)), (4, 4), true), Upload::None);
    }

    #[test]
    fn publish_counts_and_falls_back_to_rgba_without_a_renderer() {
        // Each test runs on its own thread, so the slot starts empty.
        assert!(image_source().is_none());
        let before = published_count();
        publish(frame(2, 3));
        assert_eq!(published_count(), before + 1);
        assert_eq!(current().map(|f| (f.width, f.height)), Some((2, 3)));
        match image_source() {
            Some(ImageSource::Rgba {
                width,
                height,
                pixels,
            }) => {
                assert_eq!((width, height, pixels.len()), (2, 3, 24));
            }
            other => panic!("expected the RGBA fallback, got {other:?}"),
        }
        clear();
        assert!(current().is_none());
        assert!(image_source().is_none());
    }
}
