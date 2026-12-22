//! Native adapters consume owned updates with all UI tree and registry borrows released.
use crate::{EventWaker, WindowId};
use accesskit::{ActionRequest, TreeUpdate};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(target_os = "macos")]
type NativeHandle = objc2::rc::Retained<crate::macos_backend::OkitContentView>;
#[cfg(not(target_os = "macos"))]
type NativeHandle = *mut std::ffi::c_void;

pub(crate) struct CallbackState {
    pub activated: AtomicBool,
    pub needs_full_tree: AtomicBool,
    closed: AtomicBool,
    actions: Mutex<Vec<ActionRequest>>,
    wake: Arc<Mutex<Option<EventWaker>>>,
}
impl CallbackState {
    fn new(wake: Arc<Mutex<Option<EventWaker>>>) -> Self {
        Self {
            activated: AtomicBool::new(false),
            needs_full_tree: AtomicBool::new(true),
            closed: AtomicBool::new(false),
            actions: Mutex::new(Vec::new()),
            wake,
        }
    }
    fn wake(&self) {
        let wake = self.wake.lock().unwrap().clone();
        if let Some(wake) = wake {
            wake.wake();
        }
    }
    pub fn take_actions(&self) -> Vec<ActionRequest> {
        std::mem::take(&mut *self.actions.lock().unwrap())
    }
    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.activated.store(false, Ordering::Release);
    }
}
#[derive(Clone)]
struct Callbacks(Arc<CallbackState>);
#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "android",
    target_os = "ios"
))]
impl accesskit::ActivationHandler for Callbacks {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        if !self.0.closed.load(Ordering::Acquire) {
            self.0.needs_full_tree.store(true, Ordering::Release);
            self.0.activated.store(true, Ordering::Release);
            self.0.wake();
        }
        None
    }
}
impl accesskit::DeactivationHandler for Callbacks {
    fn deactivate_accessibility(&mut self) {
        self.0.activated.store(false, Ordering::Release);
        self.0.needs_full_tree.store(true, Ordering::Release);
        self.0.wake();
    }
}
impl accesskit::ActionHandler for Callbacks {
    fn do_action(&mut self, request: ActionRequest) {
        if self.0.closed.load(Ordering::Acquire) {
            return;
        }
        self.0.actions.lock().unwrap().push(request);
        self.0.wake();
    }
}
/// Windows and macOS invoke activation on the window's UI thread, where the
/// authoritative bridge can supply the initial tree without a shadow consumer.
#[cfg(any(target_os = "windows", target_os = "macos"))]
struct UiActivation {
    bridge: Rc<RefCell<crate::rust_accessibility::Bridge>>,
    window: WindowId,
    state: Arc<CallbackState>,
}
#[cfg(any(target_os = "windows", target_os = "macos"))]
impl accesskit::ActivationHandler for UiActivation {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        if self.state.closed.load(Ordering::Acquire) {
            return None;
        }
        let update = self
            .bridge
            .borrow_mut()
            .windows
            .get_mut(&self.window)?
            .native_initial_update();
        self.state.needs_full_tree.store(false, Ordering::Release);
        self.state.activated.store(true, Ordering::Release);
        Some(update)
    }
}

/// Native event delivery may re-enter window registration. Raise only after
/// dropping both the adapter borrow and the registry borrow.
pub(crate) enum NativeEvents {
    None,
    #[cfg(target_os = "windows")]
    Windows(accesskit_windows::QueuedEvents),
    #[cfg(target_os = "macos")]
    MacOS(accesskit_macos::QueuedEvents),
    #[cfg(test)]
    Reenter(Box<dyn FnOnce()>),
}
impl NativeEvents {
    pub fn raise(self) {
        match self {
            Self::None => {}
            #[cfg(target_os = "windows")]
            Self::Windows(events) => events.raise(),
            #[cfg(target_os = "macos")]
            Self::MacOS(events) => events.raise(),
            #[cfg(test)]
            Self::Reenter(callback) => callback(),
        }
    }
}
trait Adapter {
    fn update(&mut self, update: TreeUpdate) -> NativeEvents;
    fn focus(&mut self, focused: bool) -> NativeEvents;
    fn bounds(&mut self, _outer: accesskit::Rect, _inner: accesskit::Rect) {}
}

#[cfg(target_os = "macos")]
pub(crate) struct MacAccessibility {
    adapter: accesskit_macos::Adapter,
    activation: UiActivation,
}

#[cfg(target_os = "macos")]
impl MacAccessibility {
    pub(crate) fn children(&mut self) -> *mut objc2::runtime::AnyObject {
        self.adapter.view_children(&mut self.activation).cast()
    }

    pub(crate) fn focused_element(&mut self) -> *mut objc2::runtime::AnyObject {
        self.adapter.focus(&mut self.activation).cast()
    }

    pub(crate) fn hit_test(
        &mut self,
        point: objc2_foundation::NSPoint,
    ) -> *mut objc2::runtime::AnyObject {
        let point = accesskit_macos::NSPoint::new(point.x, point.y);
        self.adapter.hit_test(point, &mut self.activation).cast()
    }
}

#[cfg(target_os = "macos")]
impl Adapter for Rc<RefCell<MacAccessibility>> {
    fn update(&mut self, update: TreeUpdate) -> NativeEvents {
        self.borrow_mut()
            .adapter
            .update_if_active(|| update)
            .map_or(NativeEvents::None, NativeEvents::MacOS)
    }

    fn focus(&mut self, focused: bool) -> NativeEvents {
        self.borrow_mut()
            .adapter
            .update_view_focus_state(focused)
            .map_or(NativeEvents::None, NativeEvents::MacOS)
    }
}

struct NativeAdapter {
    adapter: Box<dyn Adapter>,
    state: Arc<CallbackState>,
    #[cfg(any(target_os = "android", target_os = "ios"))]
    callbacks: Callbacks,
    #[cfg(target_os = "android")]
    android_provider:
        Rc<RefCell<crate::android_backend::accessibility::AndroidAccessibilityProvider>>,
    #[cfg(target_os = "ios")]
    ios_bridge: Rc<RefCell<crate::ios_backend::accessibility::IosAccessibilityBridge>>,
    last_focus: Option<bool>,
    pending_focus: Option<bool>,
}
impl NativeAdapter {
    fn new(
        handle: NativeHandle,
        wake: Arc<Mutex<Option<EventWaker>>>,
        bridge: Rc<RefCell<crate::rust_accessibility::Bridge>>,
        window: WindowId,
    ) -> Self {
        let state = Arc::new(CallbackState::new(wake));
        let callbacks = Callbacks(Arc::clone(&state));
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        let adapter: Box<dyn Adapter> = {
            let _ = (handle, bridge, window);
            struct Unix(accesskit_unix::Adapter);
            impl Adapter for Unix {
                fn update(&mut self, update: TreeUpdate) -> NativeEvents {
                    self.0.update_if_active(|| update);
                    NativeEvents::None
                }
                fn focus(&mut self, focused: bool) -> NativeEvents {
                    self.0.update_window_focus_state(focused);
                    NativeEvents::None
                }
                fn bounds(&mut self, outer: accesskit::Rect, inner: accesskit::Rect) {
                    self.0.set_root_window_bounds(outer, inner);
                }
            }
            Box::new(Unix(accesskit_unix::Adapter::new(
                callbacks.clone(),
                callbacks.clone(),
                callbacks,
            )))
        };
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let activation = UiActivation {
            bridge,
            window,
            state: Arc::clone(&state),
        };
        #[cfg(target_os = "windows")]
        let adapter: Box<dyn Adapter> = {
            struct Windows(accesskit_windows::SubclassingAdapter);
            impl Adapter for Windows {
                fn update(&mut self, update: TreeUpdate) -> NativeEvents {
                    self.0
                        .update_if_active(|| update)
                        .map_or(NativeEvents::None, NativeEvents::Windows)
                }
                fn focus(&mut self, _: bool) -> NativeEvents {
                    NativeEvents::None
                }
            }
            Box::new(Windows(accesskit_windows::SubclassingAdapter::new(
                accesskit_windows::HWND(handle),
                activation,
                callbacks,
            )))
        };
        #[cfg(target_os = "macos")]
        let adapter: Box<dyn Adapter> = {
            // Multiple plug-in bundles can load their own copy of AccessKit into a host.
            // Dynamic subclasses have process-wide names, so use the view we already own.
            // SAFETY: the retained content view is live on the AppKit main thread. The
            // adapter stores a weak view reference and the view holds a weak adapter.
            let adapter = unsafe {
                accesskit_macos::Adapter::new(
                    objc2::rc::Retained::as_ptr(&handle).cast_mut().cast(),
                    false,
                    callbacks,
                )
            };
            let state = Rc::new(RefCell::new(MacAccessibility { adapter, activation }));
            handle.set_accessibility(Rc::downgrade(&state));
            Box::new(state)
        };
        #[cfg(target_os = "android")]
        let (adapter, android_provider): (
            Box<dyn Adapter>,
            Rc<RefCell<crate::android_backend::accessibility::AndroidAccessibilityProvider>>,
        ) = {
            let _ = (handle, bridge, window);
            let provider = Rc::new(RefCell::new(
                crate::android_backend::accessibility::AndroidAccessibilityProvider::new(),
            ));
            struct Android(
                Rc<RefCell<crate::android_backend::accessibility::AndroidAccessibilityProvider>>,
            );
            impl Adapter for Android {
                fn update(&mut self, update: TreeUpdate) -> NativeEvents {
                    self.0.borrow_mut().apply_update(&update);
                    NativeEvents::None
                }
                fn focus(&mut self, _focused: bool) -> NativeEvents {
                    NativeEvents::None
                }
            }
            (Box::new(Android(Rc::clone(&provider))), provider)
        };
        #[cfg(target_os = "ios")]
        let (adapter, ios_bridge): (
            Box<dyn Adapter>,
            Rc<RefCell<crate::ios_backend::accessibility::IosAccessibilityBridge>>,
        ) = {
            let _ = (handle, bridge, window);
            let ios = Rc::new(RefCell::new(
                crate::ios_backend::accessibility::IosAccessibilityBridge::new(),
            ));
            struct Ios(Rc<RefCell<crate::ios_backend::accessibility::IosAccessibilityBridge>>);
            impl Adapter for Ios {
                fn update(&mut self, update: TreeUpdate) -> NativeEvents {
                    self.0.borrow_mut().apply_update(&update);
                    NativeEvents::None
                }
                fn focus(&mut self, _focused: bool) -> NativeEvents {
                    NativeEvents::None
                }
            }
            (Box::new(Ios(Rc::clone(&ios))), ios)
        };
        #[cfg(not(any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "windows",
            target_os = "macos",
            target_os = "android",
            target_os = "ios"
        )))]
        let adapter: Box<dyn Adapter> = {
            let _ = (handle, bridge, window, callbacks);
            struct Noop;
            impl Adapter for Noop {
                fn update(&mut self, _: TreeUpdate) -> NativeEvents {
                    NativeEvents::None
                }
                fn focus(&mut self, _: bool) -> NativeEvents {
                    NativeEvents::None
                }
            }
            Box::new(Noop)
        };
        Self {
            adapter,
            state,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            callbacks,
            #[cfg(target_os = "android")]
            android_provider,
            #[cfg(target_os = "ios")]
            ios_bridge,
            last_focus: None,
            pending_focus: None,
        }
    }
}

/// Per-window native AccessKit adapters and shared wake/bridge state.
pub(crate) struct NativeAdapters {
    windows: RefCell<HashMap<WindowId, Rc<RefCell<NativeAdapter>>>>,
    bounds: RefCell<HashMap<WindowId, (accesskit::Rect, accesskit::Rect)>>,
    wake: Arc<Mutex<Option<EventWaker>>>,
    enabled: bool,
    bridge: Option<Rc<RefCell<crate::rust_accessibility::Bridge>>>,
}
impl NativeAdapters {
    pub fn new(
        enabled: bool,
        bridge: Option<Rc<RefCell<crate::rust_accessibility::Bridge>>>,
    ) -> Self {
        Self {
            windows: RefCell::new(HashMap::new()),
            bounds: RefCell::new(HashMap::new()),
            wake: Arc::new(Mutex::new(None)),
            enabled,
            bridge,
        }
    }
    pub fn set_waker(&self, wake: EventWaker) {
        *self.wake.lock().unwrap() = Some(wake);
    }
    pub fn window_ids(&self) -> Vec<WindowId> {
        self.windows.borrow().keys().copied().collect()
    }
    fn entry(&self, id: WindowId) -> Option<Rc<RefCell<NativeAdapter>>> {
        self.windows.borrow().get(&id).map(Rc::clone)
    }
    pub fn has_pending_work(&self) -> bool {
        self.window_ids()
            .into_iter()
            .filter_map(|id| self.callback_state(id))
            .any(|state| {
                !state.actions.lock().unwrap().is_empty()
                    || (state.activated.load(Ordering::Acquire)
                        && state.needs_full_tree.load(Ordering::Acquire))
            })
    }
    pub fn any_active(&self) -> bool {
        self.window_ids()
            .into_iter()
            .filter_map(|id| self.callback_state(id))
            .any(|state| state.activated.load(Ordering::Acquire))
    }
    pub fn callback_state(&self, id: WindowId) -> Option<Arc<CallbackState>> {
        self.entry(id)
            .map(|entry| Arc::clone(&entry.borrow().state))
    }
    pub fn needs_initial_focus(&self, id: WindowId) -> bool {
        self.entry(id).is_some_and(|entry| {
            let entry = entry.borrow();
            entry.last_focus.is_none() && entry.pending_focus.is_none()
        })
    }
    pub fn note_focus(&self, id: WindowId, focused: bool) {
        if let Some(entry) = self.entry(id) {
            entry.borrow_mut().pending_focus = Some(focused);
        }
    }
    pub fn update(&self, id: WindowId, update: TreeUpdate) {
        if let Some(entry) = self.entry(id) {
            let events = entry.borrow_mut().adapter.update(update);
            events.raise();
        }
    }
    pub fn flush_focus(&self, id: WindowId, initial: Option<bool>) {
        if let Some(entry) = self.entry(id) {
            let events = {
                let mut entry = entry.borrow_mut();
                let focused = entry.pending_focus.take().or(initial);
                if let Some(focused) = focused.filter(|focused| entry.last_focus != Some(*focused))
                {
                    entry.last_focus = Some(focused);
                    entry.adapter.focus(focused)
                } else {
                    NativeEvents::None
                }
            };
            events.raise();
        }
    }
    pub fn remove(&self, id: WindowId) {
        let entry = self.windows.borrow_mut().remove(&id);
        if let Some(entry) = &entry {
            entry.borrow().state.close();
        }
        self.bounds.borrow_mut().remove(&id);
        drop(entry);
    }
    pub fn clear(&self) {
        for id in self.window_ids() {
            self.remove(id);
        }
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    pub fn set_mobile_active(&self, id: WindowId, active: bool) {
        use accesskit::{ActivationHandler, DeactivationHandler};
        if let Some(entry) = self.entry(id) {
            let mut entry = entry.borrow_mut();
            if active {
                let _ = entry.callbacks.request_initial_tree();
            } else {
                entry.callbacks.deactivate_accessibility();
            }
        }
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    pub fn enqueue_mobile_action(&self, id: WindowId, request: ActionRequest) {
        use accesskit::ActionHandler;
        if let Some(entry) = self.entry(id) {
            entry.borrow_mut().callbacks.do_action(request);
        }
    }
    #[cfg(target_os = "android")]
    pub fn with_android_provider<R>(
        &self,
        id: WindowId,
        f: impl FnOnce(&mut crate::android_backend::accessibility::AndroidAccessibilityProvider) -> R,
    ) -> Option<R> {
        let entry = self.entry(id)?;
        let provider = Rc::clone(&entry.borrow().android_provider);
        let mut guard = provider.borrow_mut();
        Some(f(&mut guard))
    }
    #[cfg(target_os = "ios")]
    pub fn with_ios_bridge<R>(
        &self,
        id: WindowId,
        f: impl FnOnce(&mut crate::ios_backend::accessibility::IosAccessibilityBridge) -> R,
    ) -> Option<R> {
        let entry = self.entry(id)?;
        let bridge = Rc::clone(&entry.borrow().ios_bridge);
        let mut guard = bridge.borrow_mut();
        Some(f(&mut guard))
    }
    #[cfg(any(target_os = "linux", target_os = "freebsd", test))]
    pub(crate) fn set_bounds(&self, id: WindowId, outer: accesskit::Rect, inner: accesskit::Rect) {
        if !self.enabled {
            return;
        }
        self.bounds.borrow_mut().insert(id, (outer, inner));
        if let Some(entry) = self.entry(id) {
            entry.borrow_mut().adapter.bounds(outer, inner);
        }
    }
    pub(crate) fn window(&self, id: WindowId, handle: NativeHandle, remove: bool) {
        if !self.enabled {
            return;
        }
        if remove {
            self.remove(id);
            if let Some(bridge) = &self.bridge {
                bridge.borrow_mut().windows.remove(&id);
            }
            return;
        }
        if self.entry(id).is_some() {
            return;
        }
        let bridge = Rc::clone(self.bridge.as_ref().unwrap());
        bridge.borrow_mut().create(id);
        let mut adapter = NativeAdapter::new(handle, Arc::clone(&self.wake), bridge, id);
        let bounds = self.bounds.borrow().get(&id).copied();
        if let Some((outer, inner)) = bounds {
            adapter.adapter.bounds(outer, inner);
        }
        self.windows
            .borrow_mut()
            .insert(id, Rc::new(RefCell::new(adapter)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    struct Reentrant {
        registry: std::rc::Weak<NativeAdapters>,
        id: WindowId,
        focus_count: Rc<Cell<usize>>,
    }
    impl Adapter for Reentrant {
        fn update(&mut self, _: TreeUpdate) -> NativeEvents {
            let registry = self.registry.clone();
            let id = self.id;
            NativeEvents::Reenter(Box::new(move || {
                let registry = registry.upgrade().unwrap();
                registry.set_bounds(id, accesskit::Rect::ZERO, accesskit::Rect::ZERO);
                registry.remove(id);
            }))
        }
        fn focus(&mut self, _: bool) -> NativeEvents {
            self.focus_count.set(self.focus_count.get() + 1);
            let registry = self.registry.clone();
            let id = self.id;
            NativeEvents::Reenter(Box::new(move || {
                registry.upgrade().unwrap().set_bounds(
                    id,
                    accesskit::Rect::ZERO,
                    accesskit::Rect::ZERO,
                )
            }))
        }
    }
    #[test]
    fn native_events_reenter_registration_after_borrows_end() {
        let registry = Rc::new(NativeAdapters::new(true, None));
        let state = Arc::new(CallbackState::new(Arc::clone(&registry.wake)));
        let id = WindowId(7);
        let focus_count = Rc::new(Cell::new(0));
        registry.windows.borrow_mut().insert(
            id,
            Rc::new(RefCell::new(NativeAdapter {
                adapter: Box::new(Reentrant {
                    registry: Rc::downgrade(&registry),
                    id,
                    focus_count: Rc::clone(&focus_count),
                }),
                state: Arc::clone(&state),
                #[cfg(any(target_os = "android", target_os = "ios"))]
                callbacks: Callbacks(Arc::clone(&state)),
                #[cfg(target_os = "android")]
                android_provider: Rc::new(RefCell::new(
                    crate::android_backend::accessibility::AndroidAccessibilityProvider::new(),
                )),
                #[cfg(target_os = "ios")]
                ios_bridge: Rc::new(RefCell::new(
                    crate::ios_backend::accessibility::IosAccessibilityBridge::new(),
                )),
                last_focus: None,
                pending_focus: None,
            })),
        );
        registry.flush_focus(id, Some(true));
        registry.note_focus(id, true);
        registry.flush_focus(id, None);
        registry.note_focus(id, false);
        registry.flush_focus(id, None);
        assert_eq!(focus_count.get(), 2);
        registry.update(
            id,
            TreeUpdate {
                nodes: Vec::new(),
                tree: None,
                tree_id: accesskit::TreeId::ROOT,
                focus: accesskit::NodeId(1),
            },
        );
        assert!(registry.window_ids().is_empty());
        assert!(state.closed.load(Ordering::Acquire));
    }
}
