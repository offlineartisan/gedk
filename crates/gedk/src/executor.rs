//! Lightweight task and background/foreground executor primitives (`Task`,
//! `BackgroundExecutor`, `ForegroundExecutor`) with drop-cancellation, a single shared background
//! timer thread, and zero external async-runtime bloat.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::task::{Context as TaskContext, Poll, Wake, Waker};
use std::thread;
use std::time::{Duration, Instant};

use gedk_platform::EventWaker;

struct SignalWaker {
    ready: Mutex<bool>,
    cv: Condvar,
}

impl SignalWaker {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            ready: Mutex::new(false),
            cv: Condvar::new(),
        })
    }

    fn wait(&self) {
        let mut guard = self.ready.lock().unwrap();
        while !*guard {
            guard = self.cv.wait(guard).unwrap();
        }
        *guard = false;
    }
}

impl Wake for SignalWaker {
    fn wake(self: Arc<Self>) {
        let mut guard = self.ready.lock().unwrap();
        *guard = true;
        self.cv.notify_one();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        let mut guard = self.ready.lock().unwrap();
        *guard = true;
        self.cv.notify_one();
    }
}

/// Blocks the current thread until `fut` resolves.
pub fn block_on<F: Future>(fut: F) -> F::Output {
    let signal = SignalWaker::new();
    let waker = Waker::from(signal.clone());
    let mut cx = TaskContext::from_waker(&waker);
    let mut fut = std::pin::pin!(fut);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(val) => return val,
            Poll::Pending => signal.wait(),
        }
    }
}

/// Like [`block_on`], but drops `fut` without polling it again once `cancel` is set. The
/// cancelling [`Task`] drop wakes the blocked thread, so a pending future never resumes (and
/// never runs its remaining side effects) after its handle is gone.
fn block_on_cancellable<F: Future>(fut: F, cancel: &CancelFlag) -> Option<F::Output> {
    let signal = SignalWaker::new();
    let waker = Waker::from(signal.clone());
    cancel.set_waker(waker.clone());
    let mut cx = TaskContext::from_waker(&waker);
    let mut fut = std::pin::pin!(fut);
    loop {
        if cancel.is_cancelled() {
            return None;
        }
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(val) => return Some(val),
            Poll::Pending => signal.wait(),
        }
    }
}

enum TaskSlot<T> {
    Pending,
    Ready(T),
    Taken,
}

pub(crate) struct TaskShared<T> {
    slot: Mutex<TaskSlot<T>>,
    cv: Condvar,
    waker: Mutex<Option<Waker>>,
}

impl<T> TaskShared<T> {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            slot: Mutex::new(TaskSlot::Pending),
            cv: Condvar::new(),
            waker: Mutex::new(None),
        })
    }

    pub(crate) fn complete(&self, value: T) {
        {
            let mut slot = self.slot.lock().unwrap();
            *slot = TaskSlot::Ready(value);
            self.cv.notify_all();
        }
        if let Some(waker) = self.waker.lock().unwrap().take() {
            waker.wake();
        }
    }
}

/// Cancellation flag shared between a [`Task`] handle and the executor running its work.
///
/// Dropping the handle sets the flag and wakes the registered executor waker, so the executor
/// can drop a pending future (and everything it captured) promptly instead of waiting for an
/// unrelated wake-up.
#[derive(Default)]
pub(crate) struct CancelFlag {
    cancelled: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

impl CancelFlag {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(AtomicOrdering::Acquire)
    }

    /// Registers the waker to run on cancellation, waking it at once if already cancelled.
    pub(crate) fn set_waker(&self, waker: Waker) {
        let mut slot = self.waker.lock().unwrap();
        if self.is_cancelled() {
            drop(slot);
            waker.wake();
        } else {
            *slot = Some(waker);
        }
    }

    fn cancel(&self) {
        let waker = {
            let mut slot = self.waker.lock().unwrap();
            self.cancelled.store(true, AtomicOrdering::Release);
            slot.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// Handle to an asynchronous computation spawned on [`BackgroundExecutor`], [`ForegroundExecutor`],
/// [`crate::App::spawn`], or [`crate::Context::spawn`].
///
/// Dropping a [`Task`] cancels it unless [`Self::detach`] was called.
pub struct Task<T> {
    shared: Arc<TaskShared<T>>,
    cancel: Option<Arc<CancelFlag>>,
}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        if let Some(flag) = &self.cancel {
            flag.cancel();
        }
    }
}

impl<T> Task<T> {
    /// Creates an immediately completed task holding `value`.
    pub fn ready(value: T) -> Self {
        Self {
            shared: Arc::new(TaskShared {
                slot: Mutex::new(TaskSlot::Ready(value)),
                cv: Condvar::new(),
                waker: Mutex::new(None),
            }),
            cancel: None,
        }
    }

    pub(crate) fn from_parts(shared: Arc<TaskShared<T>>, cancel: Arc<CancelFlag>) -> Self {
        Self {
            shared,
            cancel: Some(cancel),
        }
    }

    /// Detaches this task so it continues running after the handle is dropped.
    pub fn detach(mut self) {
        self.cancel = None;
    }

    /// Returns `Some(T)` if the task has already finished, or `None` if still pending.
    pub fn try_take(&mut self) -> Option<T> {
        let mut slot = self.shared.slot.lock().unwrap();
        if matches!(*slot, TaskSlot::Ready(_))
            && let TaskSlot::Ready(v) = std::mem::replace(&mut *slot, TaskSlot::Taken)
        {
            return Some(v);
        }
        None
    }

    /// Blocks until the task completes and returns its output.
    pub fn wait(mut self) -> T {
        // Keep the task alive while waiting, and don't cancel on return.
        self.cancel = None;
        let mut slot = self.shared.slot.lock().unwrap();
        loop {
            if matches!(*slot, TaskSlot::Ready(_))
                && let TaskSlot::Ready(v) = std::mem::replace(&mut *slot, TaskSlot::Taken)
            {
                return v;
            }
            slot = self.shared.cv.wait(slot).unwrap();
        }
    }
}

impl<T> Future for Task<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let mut slot = self.shared.slot.lock().unwrap();
        if matches!(*slot, TaskSlot::Ready(_))
            && let TaskSlot::Ready(v) = std::mem::replace(&mut *slot, TaskSlot::Taken)
        {
            return Poll::Ready(v);
        }
        *self.shared.waker.lock().unwrap() = Some(cx.waker().clone());
        Poll::Pending
    }
}

// ---- Single shared background timer thread ----

struct BgTimerEntry {
    deadline: Instant,
    id: u64,
    shared: Arc<TaskShared<()>>,
    cancel: Arc<CancelFlag>,
    event_waker: Arc<Mutex<Option<EventWaker>>>,
}

impl PartialEq for BgTimerEntry {
    fn eq(&self, other: &Self) -> bool {
        self.deadline == other.deadline && self.id == other.id
    }
}
impl Eq for BgTimerEntry {}
impl PartialOrd for BgTimerEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for BgTimerEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reverse ordering so `BinaryHeap` acts as a min-heap by earliest deadline.
        other
            .deadline
            .cmp(&self.deadline)
            .then_with(|| other.id.cmp(&self.id))
    }
}

struct SharedTimerThread {
    heap: Mutex<BinaryHeap<BgTimerEntry>>,
    cv: Condvar,
    next_id: AtomicU64,
}

impl SharedTimerThread {
    fn global() -> &'static Arc<Self> {
        static INSTANCE: OnceLock<Arc<SharedTimerThread>> = OnceLock::new();
        INSTANCE.get_or_init(|| {
            let driver = Arc::new(SharedTimerThread {
                heap: Mutex::new(BinaryHeap::new()),
                cv: Condvar::new(),
                next_id: AtomicU64::new(1),
            });
            let worker = Arc::clone(&driver);
            let _ = thread::Builder::new()
                .name("okit-timer".to_string())
                .spawn(move || worker.run_loop());
            driver
        })
    }

    fn schedule(
        &self,
        duration: Duration,
        event_waker: Arc<Mutex<Option<EventWaker>>>,
    ) -> Task<()> {
        let shared = TaskShared::new();
        let cancel = CancelFlag::new();
        let deadline = Instant::now() + duration;
        let id = self.next_id.fetch_add(1, AtomicOrdering::Relaxed);
        {
            let mut heap = self.heap.lock().unwrap();
            heap.push(BgTimerEntry {
                deadline,
                id,
                shared: Arc::clone(&shared),
                cancel: Arc::clone(&cancel),
                event_waker,
            });
            self.cv.notify_one();
        }
        Task::from_parts(shared, cancel)
    }

    fn run_loop(&self) {
        let mut heap = self.heap.lock().unwrap();
        loop {
            let Some(top) = heap.peek() else {
                heap = self.cv.wait(heap).unwrap();
                continue;
            };
            let now = Instant::now();
            if top.deadline <= now {
                let entry = heap.pop().unwrap();
                if entry.cancel.is_cancelled() {
                    continue;
                }
                drop(heap);
                entry.shared.complete(());
                if let Some(ew) = entry.event_waker.lock().unwrap().as_ref() {
                    ew.wake();
                }
                heap = self.heap.lock().unwrap();
            } else {
                let wait = top.deadline.saturating_duration_since(now);
                let (guard, _) = self.cv.wait_timeout(heap, wait).unwrap();
                heap = guard;
            }
        }
    }
}

/// Multi-threaded background task executor.
#[derive(Clone, Default)]
pub struct BackgroundExecutor {
    event_waker: Arc<Mutex<Option<EventWaker>>>,
}

impl BackgroundExecutor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches an [`EventWaker`] so completing background tasks immediately wake an idle event loop.
    pub fn set_event_waker(&self, waker: Option<EventWaker>) {
        *self.event_waker.lock().unwrap() = waker;
    }

    /// Spawns a future onto a background OS thread.
    pub fn spawn<R: Send + 'static>(
        &self,
        future: impl Future<Output = R> + Send + 'static,
    ) -> Task<R> {
        let shared = TaskShared::new();
        let cancel = CancelFlag::new();
        let worker_shared = Arc::clone(&shared);
        let worker_cancel = Arc::clone(&cancel);
        let event_waker = self.event_waker.clone();
        thread::spawn(move || {
            let Some(output) = block_on_cancellable(future, &worker_cancel) else {
                return;
            };
            if worker_cancel.is_cancelled() {
                return;
            }
            worker_shared.complete(output);
            if let Some(ew) = event_waker.lock().unwrap().as_ref() {
                ew.wake();
            }
        });
        Task::from_parts(shared, cancel)
    }

    /// Returns a timer task that resolves after `duration`, backed by a single shared timer
    /// thread rather than spawning a thread per timer.
    pub fn timer(&self, duration: Duration) -> Task<()> {
        SharedTimerThread::global().schedule(duration, self.event_waker.clone())
    }
}

type ForegroundJob = Box<dyn FnOnce() + 'static>;

/// Single-threaded UI-loop foreground task executor.
#[derive(Clone, Default)]
pub struct ForegroundExecutor {
    queue: std::rc::Rc<std::cell::RefCell<VecDeque<ForegroundJob>>>,
    event_waker: Arc<Mutex<Option<EventWaker>>>,
}

impl ForegroundExecutor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches an [`EventWaker`] so newly queued foreground jobs wake an idle event loop.
    pub fn set_event_waker(&self, waker: Option<EventWaker>) {
        *self.event_waker.lock().unwrap() = waker;
    }

    /// Queues a closure to execute on the foreground UI thread when [`Self::drain`] runs.
    pub fn spawn_fn<R: 'static>(&self, f: impl FnOnce() -> R + 'static) -> Task<R> {
        let shared = TaskShared::new();
        let cancel = CancelFlag::new();
        let job_shared = Arc::clone(&shared);
        let job_cancel = Arc::clone(&cancel);
        self.queue.borrow_mut().push_back(Box::new(move || {
            if job_cancel.is_cancelled() {
                return;
            }
            let out = f();
            job_shared.complete(out);
        }));
        if let Some(ew) = self.event_waker.lock().unwrap().as_ref() {
            ew.wake();
        }
        Task::from_parts(shared, cancel)
    }

    /// Executes all currently queued foreground jobs and returns the number executed.
    pub fn drain(&self) -> usize {
        let mut count = 0;
        loop {
            // Release the queue borrow before running the job so it can queue more work.
            let Some(job) = self.queue.borrow_mut().pop_front() else {
                break;
            };
            job();
            count += 1;
        }
        count
    }

    pub fn pending_count(&self) -> usize {
        self.queue.borrow().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreground_job_can_queue_another_job() {
        let fg = ForegroundExecutor::new();
        let inner = fg.clone();
        let ran = std::rc::Rc::new(std::cell::Cell::new(false));
        let ran_inner = ran.clone();
        fg.spawn_fn(move || {
            inner.spawn_fn(move || ran_inner.set(true)).detach();
        })
        .detach();
        assert_eq!(fg.drain(), 2);
        assert!(ran.get());
    }

    #[test]
    fn background_and_foreground_executors_complete_tasks() {
        let bg = BackgroundExecutor::new();
        let t = bg.spawn(async { 21 + 21 });
        assert_eq!(t.wait(), 42);

        let fg = ForegroundExecutor::new();
        let mut ft = fg.spawn_fn(|| "hello");
        assert!(ft.try_take().is_none());
        assert_eq!(fg.drain(), 1);
        assert_eq!(ft.try_take(), Some("hello"));
    }

    #[test]
    fn dropped_foreground_task_is_cancelled_before_running() {
        let fg = ForegroundExecutor::new();
        let ran = Arc::new(AtomicBool::new(false));
        let ran_clone = Arc::clone(&ran);
        let task = fg.spawn_fn(move || {
            ran_clone.store(true, AtomicOrdering::Release);
        });
        drop(task);
        fg.drain();
        assert!(!ran.load(AtomicOrdering::Acquire));
    }

    #[test]
    fn shared_timer_resolves_multiple_timers() {
        let bg = BackgroundExecutor::new();
        let t1 = bg.timer(Duration::from_millis(5));
        let t2 = bg.timer(Duration::from_millis(10));
        t1.wait();
        t2.wait();
    }

    #[test]
    fn dropped_background_task_does_not_resume_after_await() {
        use std::sync::mpsc;

        let bg = BackgroundExecutor::new();
        let timer_source = bg.clone();
        let (started_tx, started_rx) = mpsc::channel();
        let resumed = Arc::new(AtomicBool::new(false));
        let resumed_flag = Arc::clone(&resumed);
        let task = bg.spawn(async move {
            started_tx.send(()).unwrap();
            timer_source.timer(Duration::from_millis(30)).await;
            resumed_flag.store(true, AtomicOrdering::SeqCst);
        });
        started_rx.recv().unwrap();
        drop(task);
        thread::sleep(Duration::from_millis(80));
        assert!(
            !resumed.load(AtomicOrdering::SeqCst),
            "a dropped background task must not run code after its pending await"
        );
    }
}
