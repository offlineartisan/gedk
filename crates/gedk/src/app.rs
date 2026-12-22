//! Retained typed Entity/View store (`App`, `Context<T>`, `AppContext`), observe/subscribe/emit/notify,
//! globals, keymap, revision-tracked invalidation, and text engine integration.

use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering as CmpOrdering;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::future::Future;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::marker::PhantomData;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use gedk_platform::{
    AccessibilityPreferences, Appearance, CursorShape, EventWaker, FontId, MouseMode, ShapedGlyph,
    ShapedText, TextDirection, TextEngine, WindowId,
};

use crate::assets::{AssetSource, EmptyAssetSource};
use crate::entity::{
    Entity, EntityId, EntityRefCount, EventEmitter, Global, Subscription, WeakEntity,
};
use crate::executor::{BackgroundExecutor, CancelFlag, ForegroundExecutor, Task, TaskShared};
use crate::focus::FocusHandle;
use crate::keymap::{KeyBinding, Keymap};
use crate::platform_services::PlatformServices;
use crate::window::Window;

thread_local! {
    static ACTIVE_APP_PTR: Cell<*mut App> = const { Cell::new(std::ptr::null_mut()) };
    /// Borrow state of the `App` behind [`ACTIVE_APP_PTR`] held by [`AsyncApp`] calls:
    /// `0` = free, `n > 0` = `n` live shared borrows, `-1` = one live exclusive borrow.
    static ACTIVE_APP_BORROW: Cell<isize> = const { Cell::new(0) };
}

struct ActiveAppGuard {
    prev: *mut App,
    prev_borrow: isize,
}

impl ActiveAppGuard {
    fn enter(app: &mut App) -> Self {
        let ptr = app as *mut App;
        let prev = ACTIVE_APP_PTR.with(|cell| cell.replace(ptr));
        // A fresh `&mut App` (for example a nested `drain_foreground_tasks` called from inside
        // `AsyncApp::update`) reborrows the outer one, so it starts with no outstanding borrows.
        let prev_borrow = ACTIVE_APP_BORROW.with(|cell| cell.replace(0));
        Self { prev, prev_borrow }
    }
}

impl Drop for ActiveAppGuard {
    fn drop(&mut self) {
        ACTIVE_APP_PTR.with(|cell| cell.set(self.prev));
        ACTIVE_APP_BORROW.with(|cell| cell.set(self.prev_borrow));
    }
}

/// Runtime borrow flag for the active `App`, released on drop (including during unwinding).
struct AppBorrowGuard {
    exclusive: bool,
}

impl AppBorrowGuard {
    fn exclusive() -> Self {
        ACTIVE_APP_BORROW.with(|cell| {
            assert!(
                cell.get() == 0,
                "AsyncApp re-entrancy: App is already borrowed by an enclosing AsyncApp call \
                 (e.g. update/update_entity called from inside read/read_entity/update on a \
                 cloned AsyncApp); use the `&mut App` or `&mut Context` passed to that call instead"
            );
            cell.set(-1);
        });
        Self { exclusive: true }
    }

    fn shared() -> Self {
        ACTIVE_APP_BORROW.with(|cell| {
            let state = cell.get();
            assert!(
                state >= 0,
                "AsyncApp re-entrancy: App is already mutably borrowed by an enclosing \
                 AsyncApp::update/update_entity call; use the `&mut App` or `&mut Context` \
                 passed to that call instead"
            );
            cell.set(state + 1);
        });
        Self { exclusive: false }
    }
}

impl Drop for AppBorrowGuard {
    fn drop(&mut self) {
        ACTIVE_APP_BORROW.with(|cell| {
            cell.set(if self.exclusive { 0 } else { cell.get() - 1 });
        });
    }
}

/// Asynchronous handle to [`App`] passed to futures spawned via [`App::spawn`] and
/// [`Context::spawn`].
///
/// `AsyncApp` is `!Send` and always runs on the UI thread inside [`App::drain_foreground_tasks`],
/// allowing background work (`.await`ing [`BackgroundExecutor::spawn`]) to resume directly with
/// safe mutable access to entities and views.
#[derive(Clone)]
pub struct AsyncApp {
    app_id: u64,
    background: BackgroundExecutor,
    _not_send: PhantomData<Rc<()>>,
}

impl AsyncApp {
    fn with_app_mut<R>(&mut self, f: impl FnOnce(&mut App) -> R) -> R {
        let ptr = ACTIVE_APP_PTR.with(|cell| cell.get());
        assert!(
            !ptr.is_null(),
            "AsyncApp methods may only be called while polled on the UI thread via App::drain_foreground_tasks"
        );
        let _borrow = AppBorrowGuard::exclusive();
        // SAFETY: `ActiveAppGuard` holds an exclusive `&mut App` for the duration of the current
        // poll on this thread, `AsyncApp` is `!Send` so it cannot cross threads, and
        // `AppBorrowGuard` rejects any other `AsyncApp` borrow of it while this one is live.
        let app = unsafe { &mut *ptr };
        assert_eq!(
            app.app_id, self.app_id,
            "AsyncApp belongs to a different App instance"
        );
        f(app)
    }

    fn with_app<R>(&self, f: impl FnOnce(&App) -> R) -> R {
        let ptr = ACTIVE_APP_PTR.with(|cell| cell.get());
        assert!(
            !ptr.is_null(),
            "AsyncApp methods may only be called while polled on the UI thread via App::drain_foreground_tasks"
        );
        let _borrow = AppBorrowGuard::shared();
        // SAFETY: `ActiveAppGuard` ensures the `App` reference is live on this thread during poll,
        // and `AppBorrowGuard` rejects any exclusive `AsyncApp` borrow while this one is live.
        let app = unsafe { &*ptr };
        assert_eq!(
            app.app_id, self.app_id,
            "AsyncApp belongs to a different App instance"
        );
        f(app)
    }

    /// Runs `f` with mutable access to [`App`] on the UI thread.
    pub fn update<R>(&mut self, f: impl FnOnce(&mut App) -> R) -> R {
        self.with_app_mut(f)
    }

    /// Runs `f` with shared access to [`App`] on the UI thread.
    pub fn read<R>(&self, f: impl FnOnce(&App) -> R) -> R {
        self.with_app(f)
    }

    /// Updates an [`Entity<T>`] on the UI thread.
    pub fn update_entity<T: 'static, R>(
        &mut self,
        entity: &Entity<T>,
        f: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> R {
        self.with_app_mut(|app| app.update_entity(entity, f))
    }

    /// Updates a [`WeakEntity<T>`] on the UI thread if it is still alive.
    pub fn try_update_entity<T: 'static, R>(
        &mut self,
        entity: &WeakEntity<T>,
        f: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> Option<R> {
        let strong = entity.upgrade()?;
        Some(self.with_app_mut(|app| app.update_entity(&strong, f)))
    }

    /// Reads an [`Entity<T>`] on the UI thread.
    pub fn read_entity<T: 'static, R>(&self, entity: &Entity<T>, f: impl FnOnce(&T) -> R) -> R {
        self.with_app(|app| f(app.read_entity(entity)))
    }

    /// Returns the multi-threaded [`BackgroundExecutor`] so an async UI task can offload
    /// blocking/CPU work and `.await` its result back on the UI thread.
    pub fn background_executor(&self) -> BackgroundExecutor {
        self.background.clone()
    }

    /// Returns a timer [`Task<()>`] that resolves after `duration` using the shared timer thread.
    pub fn timer(&self, duration: Duration) -> Task<()> {
        self.background.timer(duration)
    }
}

struct UiTaskWaker {
    task_id: u64,
    ready_queue: Arc<Mutex<VecDeque<u64>>>,
    event_waker: Arc<Mutex<Option<EventWaker>>>,
}

impl Wake for UiTaskWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if let Ok(mut q) = self.ready_queue.lock() {
            q.push_back(self.task_id);
        }
        if let Ok(guard) = self.event_waker.lock()
            && let Some(ew) = guard.as_ref()
        {
            ew.wake();
        }
    }
}

struct UiTaskEntry {
    future: Pin<Box<dyn Future<Output = ()> + 'static>>,
    cancel: Arc<CancelFlag>,
    waker: Waker,
}

/// Configuration for opening a secondary top-level window from inside [`crate::run`].
#[derive(Debug, Clone)]
pub struct ChildWindowOptions {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub position: Option<(i32, i32)>,
    pub resizable: bool,
    pub min_size: Option<(u32, u32)>,
    pub max_size: Option<(u32, u32)>,
    pub maximized: bool,
    pub icon: Option<(u32, u32, Vec<u8>)>,
    pub clear_color: [f32; 4],
}

impl Default for ChildWindowOptions {
    fn default() -> Self {
        Self {
            title: "gedk".to_string(),
            width: 640,
            height: 480,
            position: None,
            resizable: true,
            min_size: None,
            max_size: None,
            maximized: false,
            icon: None,
            clear_color: [0.0, 0.0, 0.0, 1.0],
        }
    }
}

/// Configuration for opening a native OS popup window (dropdown, context menu, tooltip) anchored
/// to a parent window from inside [`crate::run`].
#[derive(Debug, Clone)]
pub struct PopupOptions {
    pub parent: WindowId,
    pub rect: gedk_platform::Rect,
    pub clear_color: [f32; 4],
    /// Automatically closes the popup when it loses focus (default `true`).
    pub close_on_focus_loss: bool,
}

impl Default for PopupOptions {
    fn default() -> Self {
        Self {
            parent: WindowId::PRIMARY,
            rect: gedk_platform::Rect::new(0.0, 0.0, 220.0, 160.0),
            clear_color: [0.0, 0.0, 0.0, 1.0],
            close_on_focus_loss: true,
        }
    }
}

/// Opaque handle returned by [`App::open_window`] and [`App::open_popup`] that can be passed to
/// [`App::close_window_token`] to dismiss the window programmatically.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct WindowToken(pub(crate) u64);

pub(crate) trait ManagedRoot {
    fn draw_if_needed(&mut self, window: &mut Window, app: &mut App) -> bool;
    fn needs_redraw(&self, window: &Window, app: &App) -> bool;
}

pub(crate) struct TypedManagedRoot<V: crate::element::Render + 'static> {
    pub(crate) entity: Entity<V>,
}

impl<V: crate::element::Render + 'static> ManagedRoot for TypedManagedRoot<V> {
    fn draw_if_needed(&mut self, window: &mut Window, app: &mut App) -> bool {
        window.draw_if_needed(&self.entity, app)
    }

    fn needs_redraw(&self, window: &Window, app: &App) -> bool {
        window.needs_redraw_for(&self.entity, app)
    }
}

pub(crate) enum PendingWindowSpec {
    TopLevel(ChildWindowOptions),
    Popup(PopupOptions),
}

pub(crate) struct PendingWindowOpen {
    pub(crate) token: WindowToken,
    pub(crate) spec: PendingWindowSpec,
    pub(crate) build: Box<dyn FnOnce(&mut Window, &mut App) -> Box<dyn ManagedRoot>>,
}

pub(crate) enum PendingWindowClose {
    Id(WindowId),
    Token(WindowToken),
}

struct ScheduledTimer {
    deadline: Instant,
    id: u64,
    interval: Option<Duration>,
    cancelled: Rc<Cell<bool>>,
    callback: Box<dyn FnMut(&mut App) -> bool>,
}

impl PartialEq for ScheduledTimer {
    fn eq(&self, other: &Self) -> bool {
        self.deadline == other.deadline && self.id == other.id
    }
}
impl Eq for ScheduledTimer {}
impl PartialOrd for ScheduledTimer {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}
impl Ord for ScheduledTimer {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        other
            .deadline
            .cmp(&self.deadline)
            .then_with(|| other.id.cmp(&self.id))
    }
}

const DEFAULT_SHAPED_TEXT_CACHE_CAPACITY: usize = 4096;

#[derive(Default)]
pub(crate) struct FxHasher(u64);

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut h = self.0;
        let (chunks, remainder) = bytes.as_chunks::<8>();
        for &chunk in chunks {
            let word = u64::from_ne_bytes(chunk);
            h = (h.rotate_left(5) ^ word).wrapping_mul(K);
        }
        for &b in remainder {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(K);
        }
        self.0 = h;
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(K);
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.write_u64(u64::from(i));
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

pub(crate) type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;
pub(crate) type FxHashSet<K> = std::collections::HashSet<K, BuildHasherDefault<FxHasher>>;

pub(crate) struct ShapedTextRun {
    pub(crate) metrics: Option<(f32, f32, f32, f32)>,
    pub(crate) glyphs: Option<Vec<ShapedGlyph>>,
}

type FontSize<F> = (F, u32);
type ShapedRuns = FxHashMap<Rc<str>, Rc<ShapedTextRun>>;
type FeatureRuns = FxHashMap<Rc<str>, ShapedRuns>;

struct ShapedTextCache<F = FontId> {
    capacity: usize,
    validated_epoch: u64,
    entries: FxHashMap<FontSize<F>, FeatureRuns>,
    insertion_order: VecDeque<(FontSize<F>, Rc<str>, Rc<str>)>,
}

impl<F: Copy + Eq + Hash> ShapedTextCache<F> {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            validated_epoch: 0,
            entries: FxHashMap::default(),
            insertion_order: VecDeque::new(),
        }
    }

    fn get(&self, key: FontSize<F>, features: &str, text: &str) -> Option<Rc<ShapedTextRun>> {
        self.entries.get(&key)?.get(features)?.get(text).cloned()
    }

    fn insert(&mut self, key: FontSize<F>, features: &str, text: &str, run: Rc<ShapedTextRun>) {
        if self.capacity == 0 {
            return;
        }
        let feature_map = self.entries.entry(key).or_default();
        let (feat_key, runs) =
            if let Some((existing_feat, runs)) = feature_map.get_key_value(features) {
                let feat_key = Rc::clone(existing_feat);
                let _ = runs;
                let runs = feature_map.get_mut(features).unwrap();
                (feat_key, runs)
            } else {
                let feat_rc: Rc<str> = Rc::from(features);
                let runs = feature_map.entry(Rc::clone(&feat_rc)).or_default();
                (feat_rc, runs)
            };
        let text_rc: Rc<str> = Rc::from(text);
        if runs.insert(Rc::clone(&text_rc), run).is_none() {
            self.insertion_order.push_back((key, feat_key, text_rc));
            self.evict_to_capacity();
        }
    }

    fn remove_font(&mut self, font: F) {
        let before = self.entries.len();
        self.entries
            .retain(|&(entry_font, _), _| entry_font != font);
        if self.entries.len() != before {
            self.insertion_order
                .retain(|((entry_font, _), _, _)| *entry_font != font);
        }
    }

    fn evict_to_capacity(&mut self) {
        if self.capacity == 0 {
            self.entries.clear();
            self.insertion_order.clear();
            return;
        }
        while self.insertion_order.len() > self.capacity {
            let Some((key, features, text)) = self.insertion_order.pop_front() else {
                break;
            };
            if let Some(feature_map) = self.entries.get_mut(&key) {
                if let Some(runs) = feature_map.get_mut(features.as_ref()) {
                    runs.remove(text.as_ref());
                    if runs.is_empty() {
                        feature_map.remove(features.as_ref());
                    }
                }
                if feature_map.is_empty() {
                    self.entries.remove(&key);
                }
            }
        }
    }
}

static NEXT_APP_ID: AtomicU64 = AtomicU64::new(1);

type ObserverFn = Box<dyn FnMut(&mut App) -> bool>;
type SubscriberFn = Box<dyn FnMut(&dyn Any, &mut App) -> bool>;

enum PendingEffect {
    Notify {
        emitter: EntityId,
    },
    Emit {
        emitter: EntityId,
        event_type: TypeId,
        event: Box<dyn Any>,
    },
}

struct ObserverEntry {
    id: u64,
    cancelled: Rc<std::cell::Cell<bool>>,
    callback: ObserverFn,
}

struct SubscriberEntry {
    id: u64,
    cancelled: Rc<std::cell::Cell<bool>>,
    callback: SubscriberFn,
}

/// Shared interface implemented by [`App`], [`Context<T>`], and [`AsyncApp`] for updating
/// entities via [`WeakEntity::update`].
pub trait EntityUpdateContext {
    fn try_update_entity_any<T: 'static, R>(
        &mut self,
        entity: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> Option<R>;
}

impl<C: AppContext> EntityUpdateContext for C {
    fn try_update_entity_any<T: 'static, R>(
        &mut self,
        entity: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> Option<R> {
        self.try_update_entity(entity, update)
    }
}

impl EntityUpdateContext for AsyncApp {
    fn try_update_entity_any<T: 'static, R>(
        &mut self,
        entity: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> Option<R> {
        self.with_app_mut(|app| app.try_update_entity(entity, update))
    }
}

/// Shared interface implemented by both [`App`] and [`Context<T>`].
pub trait AppContext {
    fn new_entity<T: 'static>(&mut self, build: impl FnOnce(&mut Context<T>) -> T) -> Entity<T>;
    fn read_entity<'a, T: 'static>(&'a self, entity: &Entity<T>) -> &'a T;
    fn update_entity<T: 'static, R>(
        &mut self,
        entity: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> R;
    fn try_update_entity<T: 'static, R>(
        &mut self,
        entity: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> Option<R>;
}

/// Central application state store owning all retained entities, observers, event
/// subscriptions, globals, keymap, monotonic revision counter, and optional text engine / fonts.
pub struct App {
    app_id: u64,
    next_entity_id: u64,
    next_sub_id: u64,
    state_revision: u64,
    entities: HashMap<EntityId, Box<dyn Any>>,
    dropped_entities: Rc<RefCell<Vec<EntityId>>>,
    observers: HashMap<EntityId, Vec<ObserverEntry>>,
    subscribers: HashMap<(EntityId, TypeId), Vec<SubscriberEntry>>,
    effects: VecDeque<PendingEffect>,
    update_depth: usize,
    flushing_effects: bool,
    globals: HashMap<TypeId, Box<dyn Any>>,
    keymap: Keymap,
    text_engine: Option<TextEngine>,
    pub(crate) text_engine_generation: u64,
    default_font: Option<FontId>,
    named_fonts: HashMap<String, FontId>,
    shaped_text_cache: ShapedTextCache,
    svg_mesh_cache: crate::elements::svg::SvgMeshCache,
    asset_source: Arc<dyn AssetSource>,
    background_executor: BackgroundExecutor,
    foreground_executor: ForegroundExecutor,
    platform_services: PlatformServices,
    event_waker: Option<EventWaker>,
    shared_event_waker: Arc<Mutex<Option<EventWaker>>>,
    next_ui_task_id: u64,
    ui_tasks: HashMap<u64, UiTaskEntry>,
    ui_task_ready_queue: Arc<Mutex<VecDeque<u64>>>,
    next_timer_id: u64,
    timers: BinaryHeap<ScheduledTimer>,
    timer_clock_offset: Duration,
    quit_requested: bool,
    next_window_token: u64,
    pending_window_opens: Vec<PendingWindowOpen>,
    pending_window_closes: Vec<PendingWindowClose>,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        Self {
            app_id: NEXT_APP_ID.fetch_add(1, Ordering::Relaxed),
            next_entity_id: 1,
            next_sub_id: 1,
            state_revision: 1,
            entities: HashMap::new(),
            dropped_entities: Rc::new(RefCell::new(Vec::new())),
            observers: HashMap::new(),
            subscribers: HashMap::new(),
            effects: VecDeque::new(),
            update_depth: 0,
            flushing_effects: false,
            globals: HashMap::new(),
            keymap: Keymap::new(),
            text_engine: None,
            text_engine_generation: 0,
            default_font: None,
            named_fonts: HashMap::new(),
            shaped_text_cache: ShapedTextCache::new(DEFAULT_SHAPED_TEXT_CACHE_CAPACITY),
            svg_mesh_cache: crate::elements::svg::SvgMeshCache::default(),
            asset_source: Arc::new(EmptyAssetSource),
            background_executor: BackgroundExecutor::new(),
            foreground_executor: ForegroundExecutor::new(),
            platform_services: PlatformServices::default(),
            event_waker: None,
            shared_event_waker: Arc::new(Mutex::new(None)),
            next_ui_task_id: 1,
            ui_tasks: HashMap::new(),
            ui_task_ready_queue: Arc::new(Mutex::new(VecDeque::new())),
            next_timer_id: 1,
            timers: BinaryHeap::new(),
            timer_clock_offset: Duration::ZERO,
            quit_requested: false,
            next_window_token: 1,
            pending_window_opens: Vec::new(),
            pending_window_closes: Vec::new(),
        }
    }

    /// Attaches a [`PlatformServices`] backend so views and event handlers can synchronously
    /// reach clipboard, URL opening, file dialogs, mouse capture, icons, cursors, and OS
    /// preferences. Called automatically by [`crate::run`].
    pub fn attach_platform_services(&mut self, services: PlatformServices) {
        self.platform_services = services;
    }

    /// Returns the attached [`PlatformServices`] handle.
    pub fn platform(&self) -> &PlatformServices {
        &self.platform_services
    }

    /// Attaches an [`EventWaker`] to this app and its background/foreground executors so
    /// completing tasks wake an idle blocking event loop. Called automatically by [`crate::run`].
    pub fn attach_event_waker(&mut self, waker: EventWaker) {
        self.background_executor
            .set_event_waker(Some(waker.clone()));
        self.foreground_executor
            .set_event_waker(Some(waker.clone()));
        if let Ok(mut guard) = self.shared_event_waker.lock() {
            *guard = Some(waker.clone());
        }
        self.event_waker = Some(waker);
    }

    /// Returns a thread-safe [`EventWaker`] if attached (always `Some` inside [`crate::run`]).
    pub fn event_waker(&self) -> Option<EventWaker> {
        self.event_waker.clone()
    }

    /// Reads UTF-8 text from the OS clipboard (or the in-memory fallback in unit tests).
    pub fn clipboard(&self) -> String {
        self.platform_services.clipboard().unwrap_or_default()
    }

    /// Writes UTF-8 text to the OS clipboard (or the in-memory fallback in unit tests).
    pub fn set_clipboard(&self, text: &str) {
        let _ = self.platform_services.set_clipboard(text);
    }

    /// Opens `uri` (e.g. an `https://` link) in the system's default handler.
    pub fn open_url(&self, uri: &str) {
        let _ = self.platform_services.open_url(uri);
    }

    /// Returns the active [`crate::Theme`]: an explicit override set via [`Self::set_theme`], or
    /// otherwise the [`crate::ThemeFamily`] palette for the OS appearance and high-contrast
    /// preference.
    pub fn theme(&self) -> crate::theme::Theme {
        if let Some(custom) = self.try_global::<crate::theme::Theme>() {
            return custom.clone();
        }
        self.theme_family()
            .resolve(self.appearance(), self.accessibility_preferences())
    }

    /// Returns the [`crate::ThemeFamily`] automatic theme tracking draws from (the default
    /// family unless [`Self::set_theme_family`] chose another).
    pub fn theme_family(&self) -> crate::theme::ThemeFamily {
        self.try_global::<crate::theme::ThemeFamily>()
            .copied()
            .unwrap_or_default()
    }

    /// Chooses the [`crate::ThemeFamily`] that windows draw their palette from. Windows keep
    /// following the OS appearance and high-contrast preference within that family; an explicit
    /// [`Self::set_theme`] override still wins.
    pub fn set_theme_family(&mut self, family: crate::theme::ThemeFamily) {
        self.set_global(family);
    }

    /// Overrides the active [`crate::Theme`] for all windows in this app.
    pub fn set_theme(&mut self, theme: crate::theme::Theme) {
        self.set_global(theme);
    }

    /// Clears any manual theme override so windows follow the OS appearance and high-contrast
    /// accessibility preference automatically.
    pub fn use_system_theme(&mut self) {
        self.remove_global::<crate::theme::Theme>();
    }

    /// Queries the current OS light/dark appearance.
    pub fn appearance(&self) -> Appearance {
        self.platform_services
            .appearance()
            .unwrap_or(Appearance::Unknown)
    }

    /// Queries OS accessibility preferences (high contrast, reduce motion, reduce transparency).
    pub fn accessibility_preferences(&self) -> AccessibilityPreferences {
        self.platform_services
            .accessibility_preferences()
            .unwrap_or_default()
    }

    /// Sets pointer visibility / capture / confinement mode (e.g. `MouseMode::Captured`).
    pub fn set_mouse_mode(&self, mode: MouseMode) {
        let _ = self.platform_services.set_mouse_mode(mode);
    }

    /// Warps the pointer to logical coordinates `(x, y)` inside `window_id`.
    pub fn warp_mouse(&self, window_id: WindowId, x: f32, y: f32) {
        let _ = self.platform_services.warp_mouse(window_id, x, y);
    }

    /// Prevents the display from sleeping/dimming when `enabled` is `true`.
    pub fn set_keep_screen_on(&self, enabled: bool) {
        let _ = self.platform_services.set_keep_screen_on(enabled);
    }

    /// Sets the window icon for `window_id` from raw RGBA8 pixels.
    pub fn set_window_icon(&self, window_id: WindowId, width: u32, height: u32, rgba8: &[u8]) {
        let _ = self
            .platform_services
            .set_window_icon(window_id, width, height, rgba8);
    }

    /// Sets a custom RGBA8 cursor image (max 256×256) for `shape`.
    pub fn set_custom_cursor_image(
        &self,
        shape: CursorShape,
        width: u32,
        height: u32,
        rgba8: &[u8],
        hotspot: (f32, f32),
    ) {
        let _ = self
            .platform_services
            .set_custom_cursor_image(shape, width, height, rgba8, hotspot);
    }

    /// Resets `shape` back to the system cursor image.
    pub fn clear_custom_cursor_image(&self, shape: CursorShape) {
        let _ = self.platform_services.clear_custom_cursor_image(shape);
    }

    /// Shapes a string into a live [`ShapedText`] handle for BiDi-aware caret, selection, and
    /// hit-testing queries. Returns `None` when no text engine or font is attached.
    pub fn shape_text_interactive(
        &self,
        text: &str,
        font: FontId,
        font_size: u32,
        direction: TextDirection,
    ) -> Option<ShapedText> {
        let engine = self.text_engine.as_ref()?;
        let mut shaped = engine.create_shaped_text(direction).ok()?;
        if !text.is_empty() {
            shaped.add_string(text, font, font_size, None, None).ok()?;
        }
        shaped.shape().ok()?;
        Some(shaped)
    }

    /// Returns the registered [`AssetSource`] for loading SVG/icon/font assets.
    pub fn asset_source(&self) -> &Arc<dyn AssetSource> {
        &self.asset_source
    }

    /// Replaces this application's [`AssetSource`].
    pub fn set_asset_source(&mut self, source: impl AssetSource) {
        self.asset_source = Arc::new(source);
        self.svg_mesh_cache.clear();
        self.bump_revision();
    }

    pub(crate) fn svg_mesh_cache_mut(&mut self) -> &mut crate::elements::svg::SvgMeshCache {
        &mut self.svg_mesh_cache
    }

    /// Returns the multi-threaded [`BackgroundExecutor`].
    pub fn background_executor(&self) -> &BackgroundExecutor {
        &self.background_executor
    }

    /// Returns the UI-thread [`ForegroundExecutor`].
    pub fn foreground_executor(&self) -> &ForegroundExecutor {
        &self.foreground_executor
    }

    /// Spawns a UI-thread async future with access to [`AsyncApp`].
    ///
    /// The future is polled on the UI thread inside [`Self::drain_foreground_tasks`]; whenever an
    /// `.await`ed background task or timer finishes, the attached [`EventWaker`] wakes the event
    /// loop immediately. Dropping the returned [`Task`] cancels the future unless `.detach()` is
    /// called.
    pub fn spawn<Fut, R>(&mut self, f: impl FnOnce(AsyncApp) -> Fut) -> Task<R>
    where
        Fut: Future<Output = R> + 'static,
        R: 'static,
    {
        let async_app = AsyncApp {
            app_id: self.app_id,
            background: self.background_executor.clone(),
            _not_send: PhantomData,
        };
        let fut = f(async_app);
        let shared = TaskShared::new();
        let cancel = CancelFlag::new();
        let task_id = self.next_ui_task_id;
        self.next_ui_task_id = self.next_ui_task_id.wrapping_add(1).max(1);

        let shared_for_fut = Arc::clone(&shared);
        let wrapped = async move {
            let output = fut.await;
            shared_for_fut.complete(output);
        };
        let waker = Waker::from(Arc::new(UiTaskWaker {
            task_id,
            ready_queue: Arc::clone(&self.ui_task_ready_queue),
            event_waker: Arc::clone(&self.shared_event_waker),
        }));
        // Dropping the `Task` re-queues this ID so the next drain drops the cancelled future.
        cancel.set_waker(waker.clone());
        self.ui_tasks.insert(
            task_id,
            UiTaskEntry {
                future: Box::pin(wrapped),
                cancel: Arc::clone(&cancel),
                waker,
            },
        );
        if let Ok(mut q) = self.ui_task_ready_queue.lock() {
            q.push_back(task_id);
        }
        if let Some(ew) = self.event_waker.as_ref() {
            ew.wake();
        }
        Task::from_parts(shared, cancel)
    }

    fn current_timer_now(&self) -> Instant {
        Instant::now() + self.timer_clock_offset
    }

    /// Schedules a one-shot callback on the UI thread after `duration`, using the event loop's
    /// single timer queue (zero OS threads spawned). Dropping the returned [`Subscription`]
    /// cancels the timer before it fires.
    pub fn after(
        &mut self,
        duration: Duration,
        callback: impl FnOnce(&mut App) + 'static,
    ) -> Subscription {
        let cancelled = Rc::new(Cell::new(false));
        let id = self.next_timer_id;
        self.next_timer_id = self.next_timer_id.wrapping_add(1).max(1);
        let mut cb_opt = Some(callback);
        let deadline = self.current_timer_now() + duration;
        self.timers.push(ScheduledTimer {
            deadline,
            id,
            interval: None,
            cancelled: Rc::clone(&cancelled),
            callback: Box::new(move |app| {
                if let Some(cb) = cb_opt.take() {
                    cb(app);
                }
                false
            }),
        });
        if let Some(ew) = self.event_waker.as_ref() {
            ew.wake();
        }
        Subscription::new(move || cancelled.set(true))
    }

    /// Schedules a repeating callback on the UI thread every `interval`, using the event loop's
    /// single timer queue (zero OS threads spawned). Dropping the returned [`Subscription`] stops
    /// future ticks.
    pub fn every(
        &mut self,
        interval: Duration,
        mut callback: impl FnMut(&mut App) + 'static,
    ) -> Subscription {
        let interval = interval.max(Duration::from_millis(1));
        let cancelled = Rc::new(Cell::new(false));
        let id = self.next_timer_id;
        self.next_timer_id = self.next_timer_id.wrapping_add(1).max(1);
        let deadline = self.current_timer_now() + interval;
        self.timers.push(ScheduledTimer {
            deadline,
            id,
            interval: Some(interval),
            cancelled: Rc::clone(&cancelled),
            callback: Box::new(move |app| {
                callback(app);
                true
            }),
        });
        if let Some(ew) = self.event_waker.as_ref() {
            ew.wake();
        }
        Subscription::new(move || cancelled.set(true))
    }

    /// Returns the remaining duration until the earliest active [`Self::after`] / [`Self::every`]
    /// timer fires, or `None` if no active timers are pending.
    pub fn next_timer_deadline(&mut self) -> Option<Duration> {
        while self.timers.peek().is_some_and(|t| t.cancelled.get()) {
            self.timers.pop();
        }
        let next = self.timers.peek()?;
        let now = self.current_timer_now();
        Some(next.deadline.saturating_duration_since(now))
    }

    /// Advances the app's timer clock by `delta` and fires any timers that become due. Intended
    /// for deterministic unit and integration tests without `std::thread::sleep`.
    pub fn advance_timers(&mut self, delta: Duration) -> usize {
        self.timer_clock_offset += delta;
        self.drain_foreground_tasks()
    }

    /// Whether UI futures await completion, including futures not ready to poll yet.
    /// Hosts without an event waker can continue scheduling ticks while this is true.
    pub fn has_pending_async_tasks(&self) -> bool {
        !self.ui_tasks.is_empty()
    }

    /// Returns `true` if any foreground closure, ready UI async task, or due timer is ready to
    /// run immediately without waiting.
    pub fn has_pending_foreground_work(&mut self) -> bool {
        if self.foreground_executor.pending_count() > 0 {
            return true;
        }
        let has_ready_ui = self
            .ui_task_ready_queue
            .lock()
            .map(|q| !q.is_empty())
            .unwrap_or(false);
        if has_ready_ui {
            return true;
        }
        self.next_timer_deadline().is_some_and(|d| d.is_zero())
    }

    /// Runs any pending foreground executor jobs, due timers ([`Self::after`] / [`Self::every`]),
    /// and ready UI-thread async tasks ([`Self::spawn`] / [`Context::spawn`]).
    pub fn drain_foreground_tasks(&mut self) -> usize {
        let mut total = 0usize;
        // Bounded pass loop so a task/timer that immediately schedules another foreground job
        // settles within the same frame without risking an infinite loop from zero-delay repeats.
        for _ in 0..16 {
            let mut ran = self.foreground_executor.drain();

            // 1. Fire all due timers.
            let now = self.current_timer_now();
            while let Some(top) = self.timers.peek() {
                if top.cancelled.get() {
                    self.timers.pop();
                    continue;
                }
                if top.deadline > now {
                    break;
                }
                let mut timer = self.timers.pop().unwrap();
                if timer.cancelled.get() {
                    continue;
                }
                let keep = (timer.callback)(self);
                ran += 1;
                if keep
                    && !timer.cancelled.get()
                    && let Some(interval) = timer.interval
                {
                    let next_deadline = (timer.deadline + interval).max(now + interval);
                    timer.deadline = next_deadline;
                    self.timers.push(timer);
                }
            }

            // 2. Poll ready UI-thread async tasks.
            let ready_ids: Vec<u64> = {
                let Ok(mut q) = self.ui_task_ready_queue.lock() else {
                    break;
                };
                q.drain(..).collect()
            };
            for task_id in ready_ids {
                let Some(mut entry) = self.ui_tasks.remove(&task_id) else {
                    continue;
                };
                if entry.cancel.is_cancelled() {
                    continue;
                }
                let poll_res = {
                    let _guard = ActiveAppGuard::enter(self);
                    let mut task_cx = TaskContext::from_waker(&entry.waker);
                    entry.future.as_mut().poll(&mut task_cx)
                };
                ran += 1;
                if matches!(poll_res, Poll::Pending) && !entry.cancel.is_cancelled() {
                    self.ui_tasks.insert(task_id, entry);
                }
            }

            total += ran;
            if ran == 0 {
                break;
            }
        }
        if total > 0 {
            self.bump_revision();
        }
        total
    }

    /// Requests that the application event loop (such as [`crate::run`]) exit cleanly on the
    /// next turn.
    pub fn quit(&mut self) {
        self.quit_requested = true;
        self.bump_revision();
        if let Some(ew) = self.event_waker.as_ref() {
            ew.wake();
        }
    }

    /// Returns `true` if [`Self::quit`] has been called.
    pub fn is_quit_requested(&self) -> bool {
        self.quit_requested
    }

    /// Resets the quit flag (useful in tests reusing an `App`).
    pub fn clear_quit_request(&mut self) {
        self.quit_requested = false;
    }

    /// Queues opening a secondary top-level window managed by [`crate::run`].
    pub fn open_window<V: crate::element::Render + 'static>(
        &mut self,
        options: ChildWindowOptions,
        build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
    ) -> WindowToken {
        let token = WindowToken(self.next_window_token);
        self.next_window_token = self.next_window_token.wrapping_add(1).max(1);
        self.pending_window_opens.push(PendingWindowOpen {
            token,
            spec: PendingWindowSpec::TopLevel(options),
            build: Box::new(move |win, app| {
                Box::new(TypedManagedRoot {
                    entity: build(win, app),
                })
            }),
        });
        self.bump_revision();
        if let Some(ew) = self.event_waker.as_ref() {
            ew.wake();
        }
        token
    }

    /// Queues opening a native popup window (e.g. context menu or dropdown) managed by
    /// [`crate::run`].
    pub fn open_popup<V: crate::element::Render + 'static>(
        &mut self,
        options: PopupOptions,
        build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
    ) -> WindowToken {
        let token = WindowToken(self.next_window_token);
        self.next_window_token = self.next_window_token.wrapping_add(1).max(1);
        self.pending_window_opens.push(PendingWindowOpen {
            token,
            spec: PendingWindowSpec::Popup(options),
            build: Box::new(move |win, app| {
                Box::new(TypedManagedRoot {
                    entity: build(win, app),
                })
            }),
        });
        self.bump_revision();
        if let Some(ew) = self.event_waker.as_ref() {
            ew.wake();
        }
        token
    }

    /// Queues closing a window by its [`WindowId`].
    pub fn close_window(&mut self, window_id: WindowId) {
        self.pending_window_closes
            .push(PendingWindowClose::Id(window_id));
        self.bump_revision();
        if let Some(ew) = self.event_waker.as_ref() {
            ew.wake();
        }
    }

    /// Queues closing a window or popup previously opened via [`Self::open_window`] or
    /// [`Self::open_popup`].
    pub fn close_window_token(&mut self, token: WindowToken) {
        self.pending_window_closes
            .push(PendingWindowClose::Token(token));
        self.bump_revision();
        if let Some(ew) = self.event_waker.as_ref() {
            ew.wake();
        }
    }

    pub(crate) fn has_pending_window_ops(&self) -> bool {
        !self.pending_window_opens.is_empty() || !self.pending_window_closes.is_empty()
    }

    pub(crate) fn take_pending_window_opens(&mut self) -> Vec<PendingWindowOpen> {
        std::mem::take(&mut self.pending_window_opens)
    }

    pub(crate) fn take_pending_window_closes(&mut self) -> Vec<PendingWindowClose> {
        std::mem::take(&mut self.pending_window_closes)
    }

    /// Monotonic revision incremented on every entity notification, creation, or global mutation.
    ///
    /// Each [`Window`] observes this revision independently so multiple windows are
    /// invalidated without stealing one another's redraw state.
    pub fn state_revision(&self) -> u64 {
        self.state_revision
    }

    pub fn mark_needs_redraw(&mut self) {
        self.bump_revision();
    }

    fn bump_revision(&mut self) {
        self.state_revision = self.state_revision.wrapping_add(1).max(1);
    }

    fn assert_entity_belongs_to_app<T: 'static>(&self, entity: &Entity<T>, op: &str) {
        assert_eq!(
            entity.app_id(),
            self.app_id,
            "cannot {op} entity {:?} of type {} belonging to App({}) inside App({})",
            entity.entity_id(),
            std::any::type_name::<T>(),
            entity.app_id(),
            self.app_id
        );
    }

    /// Attaches a [`TextEngine`] (and optional default [`FontId`]) from `PlatformApp` so
    /// `TextElement`s shape and rasterize real glyphs.
    pub fn attach_text_engine(&mut self, engine: TextEngine, default_font: Option<FontId>) {
        self.text_engine_generation = self.text_engine_generation.wrapping_add(1);
        self.text_engine = Some(engine);
        self.default_font = default_font;
        self.shaped_text_cache = ShapedTextCache::new(self.shaped_text_cache.capacity);
        self.bump_revision();
    }

    /// Sets the maximum number of successful shaping results retained by this app.
    ///
    /// The default is 4,096 results. A capacity of zero disables caching. Shrinking
    /// the cache evicts the oldest results first, as does reaching the capacity.
    pub fn set_shaped_text_cache_capacity(&mut self, capacity: usize) {
        self.shaped_text_cache.capacity = capacity;
        self.shaped_text_cache.evict_to_capacity();
    }

    pub(crate) fn shape_text_run_with_features(
        &mut self,
        text: &str,
        font_family: Option<&str>,
        size_px: u32,
        features: Option<&str>,
    ) -> Option<Rc<ShapedTextRun>> {
        let font = self.resolve_font(font_family)?;
        self.shape_text_run_for_font(text, font, size_px, features)
    }

    pub(crate) fn shape_text_run_for_font(
        &mut self,
        text: &str,
        font: FontId,
        size_px: u32,
        features: Option<&str>,
    ) -> Option<Rc<ShapedTextRun>> {
        let engine = self.text_engine.as_ref()?;
        let epoch = engine.font_epoch();
        if self.shaped_text_cache.validated_epoch != epoch {
            if !self.shaped_text_cache.entries.is_empty() {
                let stale_fonts: Vec<FontId> = self
                    .shaped_text_cache
                    .entries
                    .keys()
                    .map(|&(f, _)| f)
                    .filter(|&f| !engine.is_font_valid(f))
                    .collect();
                for f in stale_fonts {
                    self.shaped_text_cache.remove_font(f);
                }
            }
            self.shaped_text_cache.validated_epoch = epoch;
        }
        let cache_feat = features.unwrap_or("");
        let key = (font, size_px);
        if self.shaped_text_cache.capacity > 0
            && let Some(run) = self.shaped_text_cache.get(key, cache_feat, text)
        {
            return Some(run);
        }

        let feat_arg = features.or(Some("liga=1"));
        let shaped =
            match engine.shape_text(text, font, size_px, TextDirection::Auto, None, feat_arg) {
                Ok(shaped) => shaped,
                Err(_) => {
                    if !engine.is_font_valid(font) {
                        self.shaped_text_cache.remove_font(font);
                    }
                    return None;
                }
            };
        let run = Rc::new(ShapedTextRun {
            metrics: shaped.metrics().ok(),
            glyphs: shaped.glyphs().ok(),
        });
        if run.metrics.is_some() && run.glyphs.is_some() {
            self.shaped_text_cache
                .insert(key, cache_feat, text, Rc::clone(&run));
        }
        Some(run)
    }

    pub(crate) fn resolve_font_with_weight(
        &self,
        family: Option<&str>,
        bold: bool,
    ) -> Option<FontId> {
        if bold && let Some(fam) = family {
            let needed = fam.len() + 5;
            if needed <= 128 {
                let mut buf = [0u8; 128];
                buf[..fam.len()].copy_from_slice(fam.as_bytes());
                buf[fam.len()..needed].copy_from_slice(b" Bold");
                if let Ok(bold_name) = std::str::from_utf8(&buf[..needed])
                    && let Some(&bold_font) = self.named_fonts.get(bold_name)
                    && (Some(bold_font) != self.default_font || fam.eq_ignore_ascii_case(bold_name))
                {
                    return Some(bold_font);
                }
            } else {
                let bold_name = format!("{fam} Bold");
                if let Some(&bold_font) = self.named_fonts.get(&bold_name)
                    && (Some(bold_font) != self.default_font
                        || fam.eq_ignore_ascii_case(&bold_name))
                {
                    return Some(bold_font);
                }
            }
        }
        self.resolve_font(family)
    }

    /// Loads TrueType/OpenType font bytes into the attached [`TextEngine`] (reusing an existing
    /// unmodified live handle when identical bytes were already loaded via this method) and
    /// registers them under `family`.
    pub fn load_font_bytes(
        &mut self,
        family: impl Into<String>,
        bytes: &[u8],
    ) -> gedk_platform::Result<FontId> {
        let font_id = self
            .text_engine
            .as_mut()
            .ok_or_else(|| {
                gedk_platform::PlatformError::InvalidArgument(
                    "text engine not attached".to_string(),
                )
            })?
            .load_font_bytes_cached(bytes)?;
        let family_str = family.into();
        if self.default_font.is_none() {
            self.default_font = Some(font_id);
        }
        self.named_fonts.insert(family_str, font_id);
        self.bump_revision();
        Ok(font_id)
    }

    /// Decompresses zlib-compressed (`.ttf.z`/`.otf.z`) font bytes, loads them into the attached
    /// [`TextEngine`], and registers them under `family`.
    pub fn load_compressed_font_bytes(
        &mut self,
        family: impl Into<String>,
        zlib_bytes: &[u8],
    ) -> gedk_platform::Result<FontId> {
        let raw = gedk_platform::decompress_font_bytes(zlib_bytes)?;
        self.load_font_bytes(family, &raw)
    }

    /// Loads the built-in Inter (Regular + Bold) and JetBrains Mono (Regular + Bold) variable
    /// fonts into the attached [`TextEngine`], sets Inter Regular as the default font, and
    /// registers `"sans-serif"`, `"system-ui"`, `"Inter"`, `"monospace"`, `"JetBrains Mono"`, and
    /// their `" Bold"` variants.
    #[cfg(feature = "bundled-fonts")]
    pub fn load_bundled_fonts(
        &mut self,
    ) -> gedk_platform::Result<crate::bundled_fonts::BundledFontIds> {
        let ids = {
            let engine = self.text_engine.as_mut().ok_or_else(|| {
                gedk_platform::PlatformError::InvalidArgument(
                    "text engine not attached".to_string(),
                )
            })?;
            crate::bundled_fonts::load_into_engine(engine)?
        };
        crate::bundled_fonts::register_on_app(self, ids);
        Ok(ids)
    }

    /// Measures a single line of text with optional family and HarfBuzz OpenType features.
    pub fn measure_text_with_features(
        &mut self,
        text: &str,
        font_family: Option<&str>,
        font_size: f32,
        features: Option<&str>,
    ) -> (f32, f32) {
        let sz = font_size.max(1.0);
        let size_px = sz.round().max(1.0) as u32;
        if let Some(run) = self.shape_text_run_with_features(text, font_family, size_px, features)
            && let Some((w, h, _, _)) = run.metrics
        {
            return (w.max(0.0), h.max(sz * 1.15));
        }
        (text.chars().count() as f32 * sz * 0.58, sz * 1.2)
    }

    pub fn text_engine(&self) -> Option<&TextEngine> {
        self.text_engine.as_ref()
    }

    pub fn text_engine_mut(&mut self) -> Option<&mut TextEngine> {
        self.text_engine.as_mut()
    }

    pub fn default_font(&self) -> Option<FontId> {
        self.default_font
    }

    pub fn set_default_font(&mut self, font: FontId) {
        self.default_font = Some(font);
        self.bump_revision();
    }

    pub fn register_font_family(&mut self, family: impl Into<String>, font: FontId) {
        self.named_fonts.insert(family.into(), font);
        self.bump_revision();
    }

    pub fn resolve_font(&self, family: Option<&str>) -> Option<FontId> {
        if let Some(fam) = family {
            if let Some(&font) = self.named_fonts.get(fam) {
                return Some(font);
            }
            crate::logging::okit_debug!(
                "font family {fam:?} is not registered; falling back to default font"
            );
        }
        if self.default_font.is_none() {
            crate::logging::okit_warn!(
                "no default font attached when resolving font family {family:?}"
            );
        }
        self.default_font
    }

    /// Registers global keybindings in the application [`Keymap`].
    pub fn bind_keys(&mut self, bindings: impl IntoIterator<Item = KeyBinding>) {
        self.keymap.add_bindings(bindings);
    }

    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    pub fn keymap_mut(&mut self) -> &mut Keymap {
        &mut self.keymap
    }

    /// Creates a new [`FocusHandle`].
    pub fn focus_handle(&self) -> FocusHandle {
        FocusHandle::new()
    }

    // ---- Globals ----

    pub fn set_global<G: Global>(&mut self, global: G) {
        self.globals.insert(TypeId::of::<G>(), Box::new(global));
        self.bump_revision();
    }

    pub fn remove_global<G: Global>(&mut self) -> Option<G> {
        let removed = self
            .globals
            .remove(&TypeId::of::<G>())
            .and_then(|b| b.downcast::<G>().ok())
            .map(|b| *b);
        if removed.is_some() {
            self.bump_revision();
        }
        removed
    }

    pub fn has_global<G: Global>(&self) -> bool {
        self.globals.contains_key(&TypeId::of::<G>())
    }

    pub fn global<G: Global>(&self) -> &G {
        self.try_global::<G>()
            .unwrap_or_else(|| panic!("global {} not initialized", std::any::type_name::<G>()))
    }

    pub fn try_global<G: Global>(&self) -> Option<&G> {
        self.globals
            .get(&TypeId::of::<G>())
            .and_then(|b| b.downcast_ref::<G>())
    }

    pub fn update_global<G: Global, R>(
        &mut self,
        update: impl FnOnce(&mut G, &mut Self) -> R,
    ) -> R {
        let mut boxed = self
            .globals
            .remove(&TypeId::of::<G>())
            .unwrap_or_else(|| panic!("global {} not initialized", std::any::type_name::<G>()));
        self.update_depth += 1;
        let result = {
            let g = boxed
                .downcast_mut::<G>()
                .expect("global type matches TypeId");
            update(g, self)
        };
        self.update_depth -= 1;
        self.globals.insert(TypeId::of::<G>(), boxed);
        self.bump_revision();
        if self.update_depth == 0 {
            self.flush_effects();
        }
        result
    }

    // ---- Entity lifecycle ----

    pub fn collect_dropped_entities(&mut self) {
        let dropped: Vec<EntityId> = self.dropped_entities.borrow_mut().drain(..).collect();
        for id in dropped {
            self.entities.remove(&id);
            self.observers.remove(&id);
            self.subscribers.retain(|&(emitter, _), _| emitter != id);
        }
    }

    pub fn entity_count(&mut self) -> usize {
        self.collect_dropped_entities();
        self.entities.len()
    }

    /// Allocates and retains a new entity `T` inside `App`.
    pub fn new_entity<T: 'static>(
        &mut self,
        build: impl FnOnce(&mut Context<T>) -> T,
    ) -> Entity<T> {
        self.collect_dropped_entities();
        let id = EntityId(self.next_entity_id);
        self.next_entity_id += 1;
        let entity = Entity {
            rc: Rc::new(EntityRefCount {
                app_id: self.app_id,
                id,
                type_id: TypeId::of::<T>(),
                dropped_queue: Rc::clone(&self.dropped_entities),
            }),
            _marker: PhantomData,
        };
        let value = {
            self.update_depth += 1;
            let mut cx = Context {
                app: self,
                entity: entity.clone(),
            };
            let v = build(&mut cx);
            cx.app.update_depth -= 1;
            v
        };
        self.entities.insert(id, Box::new(value));
        self.bump_revision();
        if self.update_depth == 0 {
            self.flush_effects();
        }
        entity
    }

    pub fn try_read_entity<T: 'static>(&self, entity: &Entity<T>) -> Option<&T> {
        if entity.app_id() != self.app_id {
            return None;
        }
        self.entities
            .get(&entity.entity_id())
            .and_then(|b| b.downcast_ref::<T>())
    }

    pub fn read_entity<T: 'static>(&self, entity: &Entity<T>) -> &T {
        self.assert_entity_belongs_to_app(entity, "read");
        self.try_read_entity(entity).unwrap_or_else(|| {
            panic!(
                "cannot read entity {:?} of type {} (missing or currently leased)",
                entity.entity_id(),
                std::any::type_name::<T>()
            )
        })
    }

    /// Attempts to lease entity `T` out of this arena, returning `None` if `entity` belongs to
    /// a different [`App`] or is not currently available in this arena.
    pub fn try_update_entity<T: 'static, R>(
        &mut self,
        entity: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> Option<R> {
        if entity.app_id() != self.app_id {
            return None;
        }
        let id = entity.entity_id();
        let mut boxed = self.entities.remove(&id)?;
        self.update_depth += 1;
        let result = {
            let val = boxed
                .downcast_mut::<T>()
                .expect("entity type matches handle");
            let mut cx = Context {
                app: self,
                entity: entity.clone(),
            };
            update(val, &mut cx)
        };
        self.update_depth -= 1;
        self.entities.insert(id, boxed);
        if self.update_depth == 0 {
            self.flush_effects();
        }
        Some(result)
    }

    /// Leases entity `T` out of the arena for safe reentrant mutation, re-inserts it, and
    /// flushes queued `notify()` / `emit()` effects once the outermost update completes.
    pub fn update_entity<T: 'static, R>(
        &mut self,
        entity: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> R {
        self.assert_entity_belongs_to_app(entity, "update");
        self.try_update_entity(entity, update).unwrap_or_else(|| {
            panic!(
                "cannot update entity {:?} of type {} (dropped or reentrantly leased)",
                entity.entity_id(),
                std::any::type_name::<T>()
            )
        })
    }

    /// Marks `entity_id` dirty and schedules its observers to run.
    pub fn notify(&mut self, entity_id: EntityId) {
        self.bump_revision();
        self.effects
            .push_back(PendingEffect::Notify { emitter: entity_id });
        if self.update_depth == 0 && !self.flushing_effects {
            self.flush_effects();
        }
    }

    /// Registers an app-level observer invoked whenever `observed` calls `cx.notify()`.
    pub fn observe<T: 'static>(
        &mut self,
        observed: &Entity<T>,
        mut on_notify: impl FnMut(Entity<T>, &mut App) + 'static,
    ) -> Subscription {
        self.assert_entity_belongs_to_app(observed, "observe");
        let observed_id = observed.entity_id();
        let weak_observed = observed.downgrade();
        let sub_id = self.next_sub_id;
        self.next_sub_id += 1;
        let cancelled = Rc::new(std::cell::Cell::new(false));
        let entry = ObserverEntry {
            id: sub_id,
            cancelled: Rc::clone(&cancelled),
            callback: Box::new(move |app| {
                let Some(ent) = weak_observed.upgrade() else {
                    return false;
                };
                on_notify(ent, app);
                true
            }),
        };
        self.observers.entry(observed_id).or_default().push(entry);
        Subscription::new(move || cancelled.set(true))
    }

    /// Registers an app-level typed event subscriber invoked whenever `emitter` calls `cx.emit(event)`.
    pub fn subscribe<T, E>(
        &mut self,
        emitter: &Entity<T>,
        mut on_event: impl FnMut(Entity<T>, &E, &mut App) + 'static,
    ) -> Subscription
    where
        T: EventEmitter<E>,
        E: 'static,
    {
        self.assert_entity_belongs_to_app(emitter, "subscribe to");
        let emitter_id = emitter.entity_id();
        let weak_emitter = emitter.downgrade();
        let sub_id = self.next_sub_id;
        self.next_sub_id += 1;
        let cancelled = Rc::new(std::cell::Cell::new(false));
        let entry = SubscriberEntry {
            id: sub_id,
            cancelled: Rc::clone(&cancelled),
            callback: Box::new(move |any_ev, app| {
                let Some(ent) = weak_emitter.upgrade() else {
                    return false;
                };
                let ev = any_ev.downcast_ref::<E>().expect("event type matches");
                on_event(ent, ev, app);
                true
            }),
        };
        self.subscribers
            .entry((emitter_id, TypeId::of::<E>()))
            .or_default()
            .push(entry);
        Subscription::new(move || cancelled.set(true))
    }

    /// Drains all queued `notify` and `emit` effects in FIFO order.
    pub fn flush_effects(&mut self) {
        if self.flushing_effects {
            return;
        }
        self.flushing_effects = true;
        while let Some(effect) = self.effects.pop_front() {
            match effect {
                PendingEffect::Notify { emitter } => {
                    let Some(mut entries) = self.observers.remove(&emitter) else {
                        continue;
                    };
                    let mut kept = Vec::with_capacity(entries.len());
                    for mut entry in entries.drain(..) {
                        if entry.cancelled.get() {
                            continue;
                        }
                        if (entry.callback)(self) && !entry.cancelled.get() {
                            kept.push(entry);
                        }
                    }
                    if !kept.is_empty() {
                        if let Some(added) = self.observers.remove(&emitter) {
                            kept.extend(added);
                        }
                        kept.sort_by_key(|e| e.id);
                        self.observers.insert(emitter, kept);
                    }
                }
                PendingEffect::Emit {
                    emitter,
                    event_type,
                    event,
                } => {
                    let key = (emitter, event_type);
                    let Some(mut entries) = self.subscribers.remove(&key) else {
                        continue;
                    };
                    let mut kept = Vec::with_capacity(entries.len());
                    for mut entry in entries.drain(..) {
                        if entry.cancelled.get() {
                            continue;
                        }
                        if (entry.callback)(event.as_ref(), self) && !entry.cancelled.get() {
                            kept.push(entry);
                        }
                    }
                    if !kept.is_empty() {
                        if let Some(added) = self.subscribers.remove(&key) {
                            kept.extend(added);
                        }
                        kept.sort_by_key(|e| e.id);
                        self.subscribers.insert(key, kept);
                    }
                }
            }
        }
        self.flushing_effects = false;
        self.collect_dropped_entities();
    }
}

impl AppContext for App {
    fn new_entity<T: 'static>(&mut self, build: impl FnOnce(&mut Context<T>) -> T) -> Entity<T> {
        App::new_entity(self, build)
    }

    fn read_entity<'a, T: 'static>(&'a self, entity: &Entity<T>) -> &'a T {
        App::read_entity(self, entity)
    }

    fn update_entity<T: 'static, R>(
        &mut self,
        entity: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> R {
        App::update_entity(self, entity, update)
    }

    fn try_update_entity<T: 'static, R>(
        &mut self,
        entity: &Entity<T>,
        update: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> Option<R> {
        App::try_update_entity(self, entity, update)
    }
}

/// Entity-scoped mutable context passed into entity constructors, `update` closures,
/// `Render::render`, and event listeners.
pub struct Context<'a, T: 'static> {
    pub(crate) app: &'a mut App,
    pub(crate) entity: Entity<T>,
}

impl<'a, T: 'static> std::ops::Deref for Context<'a, T> {
    type Target = App;

    fn deref(&self) -> &Self::Target {
        self.app
    }
}

impl<'a, T: 'static> std::ops::DerefMut for Context<'a, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.app
    }
}

impl<'a, T: 'static> Context<'a, T> {
    pub fn entity(&self) -> Entity<T> {
        self.entity.clone()
    }

    pub fn entity_id(&self) -> EntityId {
        self.entity.entity_id()
    }

    pub fn weak_entity(&self) -> crate::entity::WeakEntity<T> {
        self.entity.downgrade()
    }

    pub fn app(&self) -> &App {
        self.app
    }

    pub fn app_mut(&mut self) -> &mut App {
        self.app
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.app.focus_handle()
    }

    /// Marks this entity dirty and notifies all observers (bumping the app revision).
    pub fn notify(&mut self) {
        let id = self.entity.entity_id();
        self.app.bump_revision();
        self.app
            .effects
            .push_back(PendingEffect::Notify { emitter: id });
    }

    /// Emits a typed event `E` to all subscribers of this entity.
    pub fn emit<E: 'static>(&mut self, event: E)
    where
        T: EventEmitter<E>,
    {
        self.app.effects.push_back(PendingEffect::Emit {
            emitter: self.entity.entity_id(),
            event_type: TypeId::of::<E>(),
            event: Box::new(event),
        });
    }

    /// Observes `observed`: whenever it notifies, updates `self` via `callback`.
    pub fn observe<O: 'static>(
        &mut self,
        observed: &Entity<O>,
        mut callback: impl FnMut(&mut T, Entity<O>, &mut Context<T>) + 'static,
    ) -> Subscription {
        let weak_self = self.weak_entity();
        self.app.observe(observed, move |obs, app| {
            if let Some(this) = weak_self.upgrade() {
                app.update_entity(&this, |state, cx| callback(state, obs, cx));
            }
        })
    }

    /// Subscribes `self` to typed events `E` emitted by `emitter`.
    pub fn subscribe<O, E>(
        &mut self,
        emitter: &Entity<O>,
        mut callback: impl FnMut(&mut T, Entity<O>, &E, &mut Context<T>) + 'static,
    ) -> Subscription
    where
        O: EventEmitter<E>,
        E: 'static,
    {
        let weak_self = self.weak_entity();
        self.app.subscribe(emitter, move |em, ev: &E, app| {
            if let Some(this) = weak_self.upgrade() {
                app.update_entity(&this, |state, cx| callback(state, em, ev, cx));
            }
        })
    }

    /// Binds an entity method/closure into an event listener compatible with `Div::on_click`,
    /// `Div::on_action`, etc., called as `cx.listener(|this, event, window, cx| ...)`.
    pub fn listener<E: ?Sized>(
        &self,
        f: impl Fn(&mut T, &E, &mut Window, &mut Context<T>) + 'static,
    ) -> impl Fn(&E, &mut Window, &mut App) + 'static {
        let weak = self.weak_entity();
        move |event: &E, window: &mut Window, app: &mut App| {
            if let Some(ent) = weak.upgrade() {
                app.update_entity(&ent, |this, cx| f(this, event, window, cx));
            }
        }
    }

    /// Binds a zero-argument entity callback compatible with `on_focus`, `on_blur`,
    /// `on_a11y_increment`, and `on_a11y_decrement`.
    pub fn handler(
        &self,
        f: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    ) -> impl Fn(&mut Window, &mut App) + 'static {
        let weak = self.weak_entity();
        move |window: &mut Window, app: &mut App| {
            if let Some(ent) = weak.upgrade() {
                app.update_entity(&ent, |this, cx| f(this, window, cx));
            }
        }
    }

    /// Binds a by-value entity callback compatible with `on_hover(bool, ...)` and
    /// `on_a11y_set_numeric_value(f64, ...)`.
    pub fn value_listener<V: 'static>(
        &self,
        f: impl Fn(&mut T, V, &mut Window, &mut Context<T>) + 'static,
    ) -> impl Fn(V, &mut Window, &mut App) + 'static {
        let weak = self.weak_entity();
        move |value: V, window: &mut Window, app: &mut App| {
            if let Some(ent) = weak.upgrade() {
                app.update_entity(&ent, |this, cx| f(this, value, window, cx));
            }
        }
    }

    /// Requests that the application exit cleanly on the next event-loop turn.
    pub fn quit(&mut self) {
        self.app.quit();
    }

    /// Queues opening a secondary top-level window managed by [`crate::run`].
    pub fn open_window<V: crate::element::Render + 'static>(
        &mut self,
        options: ChildWindowOptions,
        build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
    ) -> WindowToken {
        self.app.open_window(options, build)
    }

    /// Queues opening a native popup window managed by [`crate::run`].
    pub fn open_popup<V: crate::element::Render + 'static>(
        &mut self,
        options: PopupOptions,
        build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
    ) -> WindowToken {
        self.app.open_popup(options, build)
    }

    /// Queues closing a window by its [`WindowId`].
    pub fn close_window(&mut self, window_id: WindowId) {
        self.app.close_window(window_id);
    }

    /// Queues closing a secondary window or popup by its [`WindowToken`].
    pub fn close_window_token(&mut self, token: WindowToken) {
        self.app.close_window_token(token);
    }

    pub fn global<G: Global>(&self) -> &G {
        self.app.global::<G>()
    }

    pub fn update_global<G: Global, R>(&mut self, update: impl FnOnce(&mut G, &mut App) -> R) -> R {
        self.app.update_global(update)
    }

    /// Spawns a UI-thread async task bound to a [`WeakEntity<T>`] handle for `self` and an
    /// [`AsyncApp`] context. Dropping the returned [`Task`] cancels it unless `.detach()` is called.
    pub fn spawn<Fut, R>(&mut self, f: impl FnOnce(WeakEntity<T>, AsyncApp) -> Fut) -> Task<R>
    where
        Fut: Future<Output = R> + 'static,
        R: 'static,
    {
        let weak = self.weak_entity();
        self.app.spawn(move |async_app| f(weak, async_app))
    }

    /// Schedules a one-shot callback on `self` after `duration`. Automatically cancels if `self`
    /// is dropped or if the returned [`Subscription`] is dropped without `.detach()`.
    pub fn after(
        &mut self,
        duration: Duration,
        callback: impl FnOnce(&mut T, &mut Context<T>) + 'static,
    ) -> Subscription {
        let weak = self.weak_entity();
        self.app.after(duration, move |app| {
            if let Some(ent) = weak.upgrade() {
                app.update_entity(&ent, callback);
            }
        })
    }

    /// Schedules a repeating callback on `self` every `interval`. Stops automatically when `self`
    /// is dropped or when the returned [`Subscription`] is dropped without `.detach()`.
    pub fn every(
        &mut self,
        interval: Duration,
        mut callback: impl FnMut(&mut T, &mut Context<T>) + 'static,
    ) -> Subscription {
        let interval = interval.max(Duration::from_millis(1));
        let weak = self.weak_entity();
        let cancelled = Rc::new(Cell::new(false));
        let id = self.app.next_timer_id;
        self.app.next_timer_id = self.app.next_timer_id.wrapping_add(1).max(1);
        let deadline = self.app.current_timer_now() + interval;
        self.app.timers.push(ScheduledTimer {
            deadline,
            id,
            interval: Some(interval),
            cancelled: Rc::clone(&cancelled),
            callback: Box::new(move |app| {
                if let Some(ent) = weak.upgrade() {
                    app.update_entity(&ent, |this, cx| callback(this, cx));
                    true
                } else {
                    false
                }
            }),
        });
        if let Some(ew) = self.app.event_waker.as_ref() {
            ew.wake();
        }
        Subscription::new(move || cancelled.set(true))
    }
}

impl<T: 'static> AppContext for Context<'_, T> {
    fn new_entity<U: 'static>(&mut self, build: impl FnOnce(&mut Context<U>) -> U) -> Entity<U> {
        self.app.new_entity(build)
    }

    fn read_entity<'a, U: 'static>(&'a self, entity: &Entity<U>) -> &'a U {
        self.app.read_entity(entity)
    }

    fn update_entity<U: 'static, R>(
        &mut self,
        entity: &Entity<U>,
        update: impl FnOnce(&mut U, &mut Context<U>) -> R,
    ) -> R {
        self.app.update_entity(entity, update)
    }

    fn try_update_entity<U: 'static, R>(
        &mut self,
        entity: &Entity<U>,
        update: impl FnOnce(&mut U, &mut Context<U>) -> R,
    ) -> Option<R> {
        self.app.try_update_entity(entity, update)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Counter {
        value: i32,
    }
    struct ValueChanged(i32);
    impl EventEmitter<ValueChanged> for Counter {}

    struct Mirror {
        observed_count: usize,
        last_emitted: Option<i32>,
    }

    #[test]
    fn entity_observe_subscribe_emit_notify_and_weak_cleanup() {
        let mut app = App::new();
        let counter = app.new_entity(|_| Counter { value: 0 });
        let weak_counter = counter.downgrade();

        let mirror = app.new_entity(|cx| {
            cx.observe(&counter, |this: &mut Mirror, c, cx| {
                this.observed_count += 1;
                let _ = c.read(cx.app()).value;
                cx.notify();
            })
            .detach();
            cx.subscribe(&counter, |this: &mut Mirror, _c, ev: &ValueChanged, _cx| {
                this.last_emitted = Some(ev.0);
            })
            .detach();
            Mirror {
                observed_count: 0,
                last_emitted: None,
            }
        });

        let rev_before = app.state_revision();
        counter.update(&mut app, |c, cx| {
            c.value = 42;
            cx.notify();
            cx.emit(ValueChanged(42));
        });
        assert!(app.state_revision() > rev_before);

        assert_eq!(mirror.read(&app).observed_count, 1);
        assert_eq!(mirror.read(&app).last_emitted, Some(42));
        assert!(weak_counter.upgrade().is_some());

        drop(counter);
        app.collect_dropped_entities();
        assert!(weak_counter.upgrade().is_none());
    }

    #[test]
    fn entities_from_different_apps_do_not_alias() {
        let mut app_a = App::new();
        let mut app_b = App::new();
        let ent_a = app_a.new_entity(|_| Counter { value: 11 });
        let ent_b = app_b.new_entity(|_| Counter { value: 99 });

        assert_eq!(ent_a.entity_id(), ent_b.entity_id());
        assert_ne!(ent_a, ent_b);
        assert_ne!(ent_a.downgrade(), ent_b.downgrade());
        assert_ne!(ent_a.clone().into_any(), ent_b.clone().into_any());

        assert!(app_b.try_read_entity(&ent_a).is_none());
        assert!(
            ent_a
                .downgrade()
                .read_with(&app_b, |c, _| c.value)
                .is_none()
        );
        assert!(
            ent_a
                .downgrade()
                .update(&mut app_b, |c, _| c.value = 0)
                .is_none()
        );
        assert_eq!(ent_b.read(&app_b).value, 99);
    }

    #[test]
    #[should_panic(expected = "belonging to App(")]
    fn cross_app_update_panics_cleanly() {
        let mut app_a = App::new();
        let mut app_b = App::new();
        let ent_a = app_a.new_entity(|_| Counter { value: 1 });
        let _ent_b = app_b.new_entity(|_| Counter { value: 2 });
        let _ = ent_a.update(&mut app_b, |c, _| c.value);
    }

    fn dummy_run(width: f32) -> Rc<ShapedTextRun> {
        Rc::new(ShapedTextRun {
            metrics: Some((width, 16.0, 12.0, 4.0)),
            glyphs: Some(Vec::new()),
        })
    }

    fn assert_cache_invariants<F: Copy + Eq + Hash>(cache: &ShapedTextCache<F>) {
        let map_entries: usize = cache
            .entries
            .values()
            .flat_map(|fmap| fmap.values())
            .map(HashMap::len)
            .sum();
        assert_eq!(cache.insertion_order.len(), map_entries);
        assert!(cache.insertion_order.len() <= cache.capacity);
        for fmap in cache.entries.values() {
            assert!(!fmap.is_empty());
            for runs in fmap.values() {
                assert!(!runs.is_empty());
            }
        }
    }

    #[test]
    fn shaped_text_cache_incremental_eviction_and_duplicate_insert() {
        assert_eq!(DEFAULT_SHAPED_TEXT_CACHE_CAPACITY, 4096);
        let mut cache = ShapedTextCache::<u64>::new(4);
        let key = (1, 14);
        cache.insert(key, "", "oldest", dummy_run(10.0));
        cache.insert(key, "", "second", dummy_run(20.0));
        cache.insert(key, "tnum=1", "third", dummy_run(30.0));
        cache.insert(key, "", "hot", dummy_run(40.0));
        assert_cache_invariants(&cache);

        // Over-capacity insert evicts only the oldest entry; the hot unrelated entry survives.
        cache.insert(key, "", "newest", dummy_run(50.0));
        assert_cache_invariants(&cache);
        assert!(cache.get(key, "", "oldest").is_none());
        assert!(cache.get(key, "", "second").is_some());
        assert!(cache.get(key, "tnum=1", "third").is_some());
        assert!(cache.get(key, "", "third").is_none());
        assert!(cache.get(key, "", "hot").is_some());
        assert!(cache.get(key, "", "newest").is_some());

        // Re-inserting an existing key updates in place without duplicating queue entries.
        cache.insert(key, "", "hot", dummy_run(42.0));
        assert_cache_invariants(&cache);
        assert_eq!(cache.get(key, "", "hot").unwrap().metrics.unwrap().0, 42.0);

        // Draining past the updated key must not panic or break invariants.
        for i in 0..8 {
            cache.insert(key, "", &format!("drain-{i}"), dummy_run(i as f32));
            assert_cache_invariants(&cache);
        }
        assert!(cache.get(key, "", "hot").is_none());
        assert!(cache.get(key, "", "drain-7").is_some());
    }

    #[test]
    fn shaped_text_cache_shrink_disable_and_remove_font() {
        let mut cache = ShapedTextCache::<u64>::new(6);
        let f1_10 = (1, 10);
        let f1_14 = (1, 14);
        let f2_14 = (2, 14);

        cache.insert(f1_10, "", "a", dummy_run(1.0));
        cache.insert(f1_14, "ss04=1", "b", dummy_run(2.0));
        cache.insert(f2_14, "", "c", dummy_run(3.0));
        cache.insert(f1_10, "", "d", dummy_run(4.0));
        cache.insert(f2_14, "tnum=1", "e", dummy_run(5.0));
        assert_cache_invariants(&cache);

        // Shrinking capacity evicts the oldest entries first.
        cache.capacity = 3;
        cache.evict_to_capacity();
        assert_cache_invariants(&cache);
        assert!(cache.get(f1_10, "", "a").is_none());
        assert!(cache.get(f1_14, "ss04=1", "b").is_none());
        assert!(cache.get(f2_14, "", "c").is_some());
        assert!(cache.get(f1_10, "", "d").is_some());
        assert!(cache.get(f2_14, "tnum=1", "e").is_some());

        // Removing a freed font purges all its size buckets while leaving other fonts intact.
        cache.remove_font(1);
        assert_cache_invariants(&cache);
        assert!(cache.get(f1_10, "", "d").is_none());
        assert!(cache.get(f2_14, "", "c").is_some());
        assert!(cache.get(f2_14, "tnum=1", "e").is_some());

        // Zero capacity clears the cache and disables subsequent inserts.
        cache.capacity = 0;
        cache.evict_to_capacity();
        assert_cache_invariants(&cache);
        assert!(cache.entries.is_empty());
        cache.insert(f2_14, "", "ignored", dummy_run(6.0));
        assert!(cache.get(f2_14, "", "ignored").is_none());
        assert_cache_invariants(&cache);
    }

    #[test]
    fn context_spawn_after_and_every_update_entities_and_cancel_on_drop() {
        let mut app = App::new();
        let counter = app.new_entity(|_| Counter { value: 0 });

        // 1. cx.spawn offloads to background executor and resumes with entity access.
        let mut task = counter.update(&mut app, |_, cx| {
            cx.spawn(|this, mut cx| async move {
                let computed = cx.background_executor().spawn(async { 10 + 25 }).await;
                this.update(&mut cx, |c, cx| {
                    c.value += computed;
                    cx.notify();
                });
                computed
            })
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while task.try_take().is_none() {
            app.drain_foreground_tasks();
            assert!(Instant::now() < deadline, "ui spawn task timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(counter.read(&app).value, 35);

        // 2. cx.after fires once after virtual timer advancement, and dropping cancels it.
        let _keep_after = counter.update(&mut app, |_, cx| {
            cx.after(Duration::from_millis(100), |c, cx| {
                c.value += 5;
                cx.notify();
            })
        });
        let dropped_after = counter.update(&mut app, |_, cx| {
            cx.after(Duration::from_millis(50), |c, cx| {
                c.value += 1000;
                cx.notify();
            })
        });
        drop(dropped_after);
        app.advance_timers(Duration::from_millis(60));
        assert_eq!(counter.read(&app).value, 35);
        app.advance_timers(Duration::from_millis(60));
        assert_eq!(counter.read(&app).value, 40);
        app.advance_timers(Duration::from_millis(500));
        assert_eq!(counter.read(&app).value, 40);

        // 3. cx.every ticks repeatedly until its subscription is dropped.
        let every_sub = counter.update(&mut app, |_, cx| {
            cx.every(Duration::from_millis(25), |c, cx| {
                c.value += 1;
                cx.notify();
            })
        });
        assert!(app.next_timer_deadline().is_some());
        app.advance_timers(Duration::from_millis(25));
        app.advance_timers(Duration::from_millis(25));
        app.advance_timers(Duration::from_millis(25));
        assert_eq!(counter.read(&app).value, 43);
        drop(every_sub);
        app.advance_timers(Duration::from_millis(100));
        assert_eq!(counter.read(&app).value, 43);
        assert!(app.next_timer_deadline().is_none());
    }

    #[test]
    #[should_panic(expected = "AsyncApp re-entrancy")]
    fn async_app_update_inside_read_entity_panics_instead_of_aliasing() {
        let mut app = App::new();
        let entity = app.new_entity(|_| 123u64);
        let _task = app.spawn(move |cx| async move {
            let mut other = cx.clone();
            cx.read_entity(&entity, |shared| {
                // Would hand out `&mut u64` aliasing `shared` without the borrow guard.
                other.update_entity(&entity, |unique, _| *unique = 124);
                assert_eq!(*shared, 123);
            });
        });
        app.drain_foreground_tasks();
    }

    #[test]
    #[should_panic(expected = "AsyncApp re-entrancy")]
    fn async_app_nested_update_panics_instead_of_aliasing() {
        let mut app = App::new();
        let entity = app.new_entity(|_| 0u64);
        let _task = app.spawn(move |mut cx| async move {
            let mut other = cx.clone();
            cx.update_entity(&entity, |value, _| {
                other.update_entity(&entity, |again, _| *again += 1);
                *value += 1;
            });
        });
        app.drain_foreground_tasks();
    }

    #[test]
    fn async_app_nested_reads_and_sequential_updates_are_allowed() {
        let mut app = App::new();
        let entity = app.new_entity(|_| 1u64);
        let mut task = app.spawn(move |mut cx| async move {
            let other = cx.clone();
            let sum = cx.read_entity(&entity, |a| other.read_entity(&entity, |b| *a + *b));
            cx.update_entity(&entity, |value, _| *value = sum);
            cx.read_entity(&entity, |value| *value)
        });
        app.drain_foreground_tasks();
        assert_eq!(task.try_take(), Some(2));
    }

    #[test]
    fn cancelled_pending_ui_task_drops_its_future_on_next_drain() {
        struct DropFlag(Rc<Cell<bool>>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }

        let mut app = App::new();
        let dropped = Rc::new(Cell::new(false));
        let guard = DropFlag(Rc::clone(&dropped));
        let task = app.spawn(move |_| async move {
            let _guard = guard;
            std::future::pending::<()>().await;
        });
        app.drain_foreground_tasks();
        assert!(!dropped.get());
        drop(task);
        assert!(app.has_pending_foreground_work());
        app.drain_foreground_tasks();
        assert!(
            dropped.get(),
            "cancelled UI task must release its captures without waiting for App drop"
        );
    }

    #[test]
    fn update_global_inside_entity_update_defers_effect_flush_until_unleased() {
        struct Counter(u32);
        struct GlobalState(u32);
        impl Global for GlobalState {}

        let mut app = App::new();
        app.set_global(GlobalState(10));
        let counter = app.new_entity(|_| Counter(1));

        let observed = Rc::new(RefCell::new(Vec::<(u32, u32)>::new()));
        let observed_ref = Rc::clone(&observed);
        let _sub = app.observe(&counter, move |ent, app| {
            let entity_val = ent.read(app).0;
            let global_val = app.global::<GlobalState>().0;
            observed_ref.borrow_mut().push((entity_val, global_val));
        });

        // Calling notify() then update_global() inside an entity update must not flush observers
        // while the entity is still leased out of App.
        counter.update(&mut app, |c, cx| {
            c.0 = 2;
            cx.notify();
            cx.update_global::<GlobalState, _>(|g, _| {
                g.0 = 20;
            });
            assert!(
                observed.borrow().is_empty(),
                "observer must not run while emitting entity is leased"
            );
            c.0 = 3;
        });

        assert_eq!(*observed.borrow(), vec![(3, 20)]);

        // Symmetrically, notifying inside a top-level update_global() must defer flushing until
        // the global is re-inserted into App.
        app.update_global::<GlobalState, _>(|g, app| {
            g.0 = 30;
            counter.update(app, |c, cx| {
                c.0 = 4;
                cx.notify();
            });
            assert_eq!(
                observed.borrow().len(),
                1,
                "observer must not run while global is leased"
            );
            g.0 = 31;
        });

        assert_eq!(*observed.borrow(), vec![(3, 20), (4, 31)]);
    }
}
