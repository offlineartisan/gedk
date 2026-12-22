//! A producer signals only after publishing. The consumer clears readiness *before*
//! draining, so a racing send is either observed in that drain or wakes the next wait.
use gedk::platform::EventWaker;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, OnceLock};

#[derive(Default)]
struct State {
    waker: OnceLock<EventWaker>,
    ready: AtomicBool,
    muted: AtomicBool,
    jobs: AtomicUsize,
}

#[derive(Clone, Default)]
pub(crate) struct Wake(Arc<State>);

impl Wake {
    pub fn new(waker: Option<EventWaker>) -> Self {
        let wake = Self::default();
        wake.listen(waker);
        wake
    }

    // A stream may already have queued its first reply when the reader attaches.
    pub fn listen(&self, waker: Option<EventWaker>) {
        if let Some(waker) = waker {
            self.0.waker.get_or_init(|| waker);
        }
        self.set_enabled(true);
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.0.muted.store(!enabled, Ordering::SeqCst);
    }

    pub fn signal(&self) {
        if !self.0.ready.swap(true, Ordering::SeqCst) && !self.0.muted.load(Ordering::SeqCst) {
            if let Some(waker) = self.0.waker.get() {
                waker.wake();
            }
        }
    }

    pub fn busy(&self) -> bool {
        self.0.jobs.load(Ordering::Relaxed) != 0
    }

    pub fn take_ready(&self) -> bool {
        self.0.ready.swap(false, Ordering::SeqCst)
    }

    pub fn channel<T>(&self) -> (Sender<T>, mpsc::Receiver<T>) {
        let (tx, rx) = mpsc::channel();
        (self.wrap(tx), rx)
    }

    pub fn wrap<T>(&self, tx: mpsc::Sender<T>) -> Sender<T> {
        Sender {
            tx,
            wake: self.clone(),
        }
    }
}

pub(crate) struct Sender<T> {
    tx: mpsc::Sender<T>,
    wake: Wake,
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        self.wake.wrap(self.tx.clone())
    }
}

impl<T> Sender<T> {
    pub fn send(&self, value: T) -> Result<(), mpsc::SendError<T>> {
        self.tx.send(value)?;
        self.wake.signal();
        Ok(())
    }

    pub fn job(&self) -> Job<T> {
        self.wake.0.jobs.fetch_add(1, Ordering::Relaxed);
        Job(self.clone())
    }
}

/// Catalog scans can publish many batches or finish without publishing any.
pub(crate) struct Job<T>(Sender<T>);

impl<T> Job<T> {
    pub fn send(&self, value: T) -> Result<(), mpsc::SendError<T>> {
        self.0.send(value)
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        let wake = &self.0.wake;
        if wake.0.jobs.fetch_sub(1, Ordering::Relaxed) == 1 {
            wake.signal();
        }
    }
}
