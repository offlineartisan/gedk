//! The desk side of a module worker: spawning, supervision, and the [`Launcher`] and
//! [`WorkerLink`] traits that let `Session` and `Core` run against fake workers in tests.
//!
//! [`ProcessLauncher`] spawns `gedk --workbench-worker <module>` with fd 0 on
//! `/dev/null`, fds 1 and 2 on one log pipe, fd 3 on a `socketpair` and fd 4 on a shared
//! frame buffer. One supervisor thread (`btv-wb-worker-N`) per worker polls the socket, the
//! log pipe and a wakeup descriptor, validates every reply with `wire::validate_reply`,
//! enforces the deadlines and the RSS cap, and copies each frame out of shared memory.
//!
//! The supervisor queues events for the link in one bounded queue, so their order is kept
//! and a module that floods its log cannot grow the desk's memory without limit: past
//! [`MAX_QUEUED_LOGS`] undrained log lines, further lines are counted and reported as one
//! "… N lines skipped" line once the desk catches up.

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

static MEMFD_COPY_COUNT: AtomicU64 = AtomicU64::new(0);
static MEMFD_COPY_LAST_US: AtomicU64 = AtomicU64::new(0);
static MEMFD_COPY_TOTAL_US: AtomicU64 = AtomicU64::new(0);
static MEMFD_COPY_MAX_US: AtomicU64 = AtomicU64::new(0);

/// Returns `(count, last_us, avg_us, max_us)` for supervisor `memfd -> RgbaFrame` copies.
pub fn memfd_copy_stats() -> (u64, u64, f64, u64) {
    let count = MEMFD_COPY_COUNT.load(Ordering::Relaxed);
    let last = MEMFD_COPY_LAST_US.load(Ordering::Relaxed);
    let total = MEMFD_COPY_TOTAL_US.load(Ordering::Relaxed);
    let max = MEMFD_COPY_MAX_US.load(Ordering::Relaxed);
    let avg = if count > 0 {
        total as f64 / count as f64
    } else {
        0.0
    };
    (count, last, avg, max)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn record_memfd_copy_us(us: u64) {
    MEMFD_COPY_COUNT.fetch_add(1, Ordering::Relaxed);
    MEMFD_COPY_LAST_US.store(us, Ordering::Relaxed);
    MEMFD_COPY_TOTAL_US.fetch_add(us, Ordering::Relaxed);
    MEMFD_COPY_MAX_US.fetch_max(us, Ordering::Relaxed);
}

use super::wire::{CookJob, CookReply, ModuleInfo};

/// The default resident-memory cap for a worker: 4 GiB.
pub const DEFAULT_RSS_CAP: u64 = 4 << 30;
/// The longest log line kept, in bytes; longer lines are cut on a char boundary.
pub const LOG_LINE_MAX: usize = 2048;
/// The most undrained log lines one link holds before it starts skipping lines.
pub const MAX_QUEUED_LOGS: usize = 4096;
/// The longest load-failure or cook-error text kept from a worker, in bytes.
pub const MAX_ERROR_TEXT: usize = 4096;

/// Names one worker for the life of a `Core`. `Session` allocates ids; they are never reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WorkerId(pub u64);

/// How long a worker may take to answer before it is killed as hung.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deadlines {
    /// From spawn to `Loaded` or `LoadFailed`.
    pub load: Duration,
    /// The first cook, which pays for GL and font setup in debug builds.
    pub first_cook: Duration,
    /// Every later cook.
    pub cook: Duration,
}

impl Default for Deadlines {
    /// Returns 10 s to load, 20 s for the first cook and 5 s for later cooks.
    fn default() -> Self {
        Self {
            load: Duration::from_secs(10),
            first_cook: Duration::from_secs(20),
            cook: Duration::from_secs(5),
        }
    }
}

/// Everything needed to start one worker.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkerSpec {
    /// The executable to launch with the worker flag.
    pub exe: PathBuf,
    /// The staged module, passed as `argv[2]`.
    pub module: PathBuf,
    /// Answer deadlines.
    pub deadlines: Deadlines,
    /// Resident-memory cap in bytes, sampled once a second.
    pub rss_cap: u64,
    /// Extra environment variables passed to the worker process (e.g. `BTV_NODE_BUS_SOCK`, `BTV_NODE_NAME`).
    pub env: Vec<(String, String)>,
}

/// One frame copied out of a worker's shared buffer: straight RGBA8, top-down, tightly packed.
#[derive(Clone)]
pub struct RgbaFrame {
    /// Width in physical pixels.
    pub width: u32,
    /// Height in physical pixels.
    pub height: u32,
    /// The job's scale, physical pixels per module-logical pixel.
    pub scale: f32,
    /// Exactly `width*height*4` bytes.
    pub pixels: Arc<[u8]>,
    /// The `seq` of the cook that produced it.
    pub seq: u64,
}

impl fmt::Debug for RgbaFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The pixel buffer is megabytes; printing it would bury every other field.
        f.debug_struct("RgbaFrame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("scale", &self.scale)
            .field("bytes", &self.pixels.len())
            .field("seq", &self.seq)
            .finish()
    }
}

/// Why a worker is gone.
#[derive(Clone, Debug, PartialEq)]
pub enum WorkerExit {
    /// The process could not be started; the text is the OS error.
    SpawnFailed(String),
    /// The module failed its load checks; the text is the worker's user-facing copy.
    LoadFailed(String),
    /// The process died on its own.
    Crashed {
        signal: Option<i32>,
        code: Option<i32>,
    },
    /// It missed a deadline of this length and was killed.
    Hung(Duration),
    /// It broke the protocol, for this lowercase reason, and was killed.
    Protocol(String),
    /// Its RSS passed this cap, in bytes, and it was killed.
    OverMemory(u64),
    /// The desk killed it on purpose.
    Killed,
    /// A cook answered `ok: false` with this text and the session gave up on the worker:
    /// "panel panicked", or the reason a candidate could not produce its first frame.
    CookFailed(String),
}

/// Something a worker did, in the order it happened.
#[derive(Clone, Debug)]
pub enum WorkerEvent {
    /// The module loaded. Always the first event when it happens, and at most once.
    Loaded(ModuleInfo),
    /// A cook finished and its reply passed validation. `frame` is present exactly when
    /// `reply.frame` is, already copied out of shared memory.
    Cooked {
        reply: CookReply,
        frame: Option<Arc<RgbaFrame>>,
        round_trip_ms: f64,
    },
    /// One line the module wrote to stdout or stderr, at most [`LOG_LINE_MAX`] bytes.
    Log(String),
    /// The worker's resident memory in bytes, sampled about once a second.
    Rss(u64),
    /// The worker is gone. Always the last event; `try_recv` returns `None` afterwards.
    Exited(WorkerExit),
}

/// The desk's handle on one worker. All methods return at once; the work happens on the
/// supervisor thread.
pub trait WorkerLink {
    /// Notify the desk after queueing a reply, including one queued during startup.
    fn on_event(&mut self, _notify: Box<dyn Fn() + Send>) {}

    /// Sends one cook. The caller keeps the exchange lockstep: it never sends while a cook is
    /// in flight. A send after the worker exited is ignored.
    fn send(&mut self, job: CookJob);
    /// Returns the next event, or `None` when nothing is waiting.
    fn try_recv(&mut self) -> Option<WorkerEvent>;
    /// Kills the worker's process group and reaps it. After `kill` the link yields no further
    /// events; the caller drops it. Dropping a link also kills its worker.
    fn kill(&mut self);
    /// Returns true once the worker process has been reaped, or never existed. `Core` polls
    /// it after `kill` to bound shutdown; links without a process report true at once.
    fn is_gone(&self) -> bool {
        true
    }
}

/// Starts workers.
pub trait Launcher {
    /// Starts worker `id` for `spec`. An error means no process exists and no event follows.
    fn spawn(&self, id: WorkerId, spec: &WorkerSpec) -> io::Result<Box<dyn WorkerLink>>;
}

/// The real launcher: one child process and one supervisor thread per worker.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessLauncher;

impl Launcher for ProcessLauncher {
    /// The supervisor spawns its own worker because Linux ties PR_SET_PDEATHSIG
    /// to the spawning thread. macOS workers watch the parent through kqueue.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn spawn(&self, id: WorkerId, spec: &WorkerSpec) -> io::Result<Box<dyn WorkerLink>> {
        let link = process::spawn(id, spec)?;
        Ok(Box::new(link))
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn spawn(&self, _id: WorkerId, _spec: &WorkerSpec) -> io::Result<Box<dyn WorkerLink>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the Workbench runs on Linux and macOS",
        ))
    }
}

/// One link's undrained events. Log lines are counted so a flood can be cut short.
#[derive(Default)]
struct EventQueue {
    notify: Option<Box<dyn Fn() + Send>>,
    items: std::collections::VecDeque<WorkerEvent>,
    logs: usize,
    skipped: u64,
}

impl EventQueue {
    /// Queues a log line, or counts it as skipped while [`MAX_QUEUED_LOGS`] lines wait.
    fn push_log(&mut self, line: String) {
        if self.logs >= MAX_QUEUED_LOGS {
            self.skipped += 1;
            return;
        }
        self.flush_skipped();
        if self.logs >= MAX_QUEUED_LOGS {
            self.skipped += 1;
            return;
        }
        self.push(WorkerEvent::Log(line));
        self.logs += 1;
    }

    /// Queues any other event. The lockstep exchange bounds these, so they always fit.
    fn push(&mut self, ev: WorkerEvent) {
        self.items.push_back(ev);
        if let Some(notify) = &self.notify {
            notify();
        }
    }

    /// Returns the oldest event.
    fn pop(&mut self) -> Option<WorkerEvent> {
        let ev = self.items.pop_front()?;
        if matches!(ev, WorkerEvent::Log(_)) {
            self.logs -= 1;
        }
        Some(ev)
    }

    /// Reports skipped lines as one "… N lines skipped" line once there is room for it.
    fn flush_skipped(&mut self) {
        if self.skipped == 0 || self.logs >= MAX_QUEUED_LOGS {
            return;
        }
        let n = std::mem::take(&mut self.skipped);
        let noun = if n == 1 { "line" } else { "lines" };
        // Keep `Exited` last: the notice goes in front of it when the worker is already gone.
        let at = match self.items.back() {
            Some(WorkerEvent::Exited(_)) => self.items.len() - 1,
            _ => self.items.len(),
        };
        self.items
            .insert(at, WorkerEvent::Log(format!("… {n} {noun} skipped")));
        self.logs += 1;
    }
}

/// Cuts `text` to `max` bytes on a char boundary.
fn cut(text: &str, max: usize) -> String {
    super::wire::truncate_to_boundary(text, max).to_owned()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod process {
    //! The Unix worker process and its supervisor thread.

    use std::collections::VecDeque;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc, Mutex, MutexGuard};
    use std::time::{Duration, Instant};
    use std::{io, ptr, thread};

    use super::super::wire::{
        self, CookJob, FromWorker, ToWorker, FD_CONTROL, FD_FRAME, FRAME_BYTES, MAX_MESSAGE,
        WORKER_FLAG,
    };
    use super::{
        cut, Deadlines, EventQueue, RgbaFrame, WorkerEvent, WorkerExit, WorkerId, WorkerLink,
        WorkerSpec, LOG_LINE_MAX, MAX_ERROR_TEXT,
    };

    /// How often RSS is sampled.
    const RSS_INTERVAL: Duration = Duration::from_secs(1);
    /// How long a worker that closed its control socket gets to finish exiting before it is
    /// killed, so a crash reports its real signal.
    const EXIT_GRACE: Duration = Duration::from_secs(1);
    /// The most log bytes read per wake before the socket gets a turn.
    const LOG_BURST: usize = 1 << 20;
    /// The longest ETXTBSY retry window for the spawn.
    const SPAWN_RETRY: Duration = Duration::from_secs(2);

    /// Returns the result of a libc call that signals failure with -1.
    fn cvt(r: libc::c_int) -> io::Result<libc::c_int> {
        if r < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(r)
        }
    }

    /// Locks a mutex, taking the data even if another thread panicked while holding it.
    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A read-only mapping of the shared frame.
    struct Mapping {
        ptr: *mut libc::c_void,
        len: usize,
    }

    // Only the supervisor thread that owns the mapping reads it.
    unsafe impl Send for Mapping {}

    impl Mapping {
        /// Returns the first `n` bytes, at most the whole mapping.
        fn bytes(&self, n: usize) -> &[u8] {
            let n = n.min(self.len);
            // Fixed against shrinking, so every mapped page stays backed and a read never
            // faults, whatever the worker does.
            unsafe { std::slice::from_raw_parts(self.ptr as *const u8, n) }
        }
    }

    impl Drop for Mapping {
        fn drop(&mut self) {
            unsafe {
                libc::munmap(self.ptr, self.len);
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn frame_fd() -> io::Result<OwnedFd> {
        let fd = cvt(unsafe {
            libc::memfd_create(
                c"btv-wb".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            )
        })?;
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        cvt(unsafe { libc::ftruncate(fd.as_raw_fd(), FRAME_BYTES as libc::off_t) })?;
        // Without these seals a worker could shrink the file under the desk's mapping and
        // turn the next frame copy into SIGBUS in the desk.
        cvt(unsafe {
            libc::fcntl(
                fd.as_raw_fd(),
                libc::F_ADD_SEALS,
                libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL,
            )
        })?;
        Ok(fd)
    }

    #[cfg(target_os = "macos")]
    fn frame_fd() -> io::Result<OwnedFd> {
        // Darwin POSIX shm can only be sized once. Unlink before sharing the
        // descriptor so no other process can reopen it by name.
        let (hi, lo) = unsafe { (libc::arc4random(), libc::arc4random()) };
        let name = std::ffi::CString::new(format!("/gedk-{hi:08x}{lo:08x}")).unwrap();
        let fd = cvt(unsafe {
            libc::shm_open(
                name.as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
                0o600,
            )
        })?;
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        cvt(unsafe { libc::shm_unlink(name.as_ptr()) })?;
        cvt(unsafe { libc::ftruncate(fd.as_raw_fd(), FRAME_BYTES as libc::off_t) })?;
        Ok(fd)
    }

    fn frame_mapping() -> io::Result<(OwnedFd, Mapping)> {
        let fd = frame_fd()?;
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                FRAME_BYTES,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok((
            fd,
            Mapping {
                ptr,
                len: FRAME_BYTES,
            },
        ))
    }

    // Hold both ends together so ringing after supervisor teardown cannot
    // write into a pipe without readers.
    struct Doorbell {
        read: OwnedFd,
        #[cfg(target_os = "macos")]
        write: OwnedFd,
    }

    impl Doorbell {
        #[cfg(target_os = "linux")]
        fn new() -> io::Result<Self> {
            let fd = cvt(unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) })?;
            Ok(Self {
                read: unsafe { OwnedFd::from_raw_fd(fd) },
            })
        }

        #[cfg(target_os = "macos")]
        fn new() -> io::Result<Self> {
            let (reader, writer) = io::pipe()?;
            let read = reader.into();
            let write = writer.into();
            set_nonblocking(&read)?;
            set_nonblocking(&write)?;
            Ok(Self { read, write })
        }
    }

    fn set_nonblocking(fd: &OwnedFd) -> io::Result<()> {
        let flags = cvt(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) })?;
        cvt(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) })?;
        Ok(())
    }

    /// Wakes the supervisor.
    fn ring(bell: &Doorbell) {
        #[cfg(target_os = "linux")]
        let fd = &bell.read;
        #[cfg(target_os = "macos")]
        let fd = &bell.write;
        let one: u64 = 1;
        // EAGAIN means a wakeup is already pending, so the supervisor wakes anyway.
        unsafe {
            libc::write(fd.as_raw_fd(), &one as *const u64 as *const libc::c_void, 8);
        }
    }

    /// Whether the worker has been reaped. The desk signals the process group only under
    /// this lock and only while the leader is unreaped, because until then the kernel cannot
    /// hand its pid, and so the group id, to anyone else.
    struct Reap {
        pid: libc::pid_t,
        reaped: bool,
    }

    /// State the link and the supervisor share.
    struct Shared {
        events: Mutex<EventQueue>,
        killed: AtomicBool,
        reap: Mutex<Reap>,
    }

    impl Shared {
        /// Sends SIGKILL to the worker's process group unless it was already reaped.
        fn kill_group(&self) {
            let r = lock(&self.reap);
            if !r.reaped && r.pid > 0 {
                unsafe {
                    libc::kill(-r.pid, libc::SIGKILL);
                }
            }
        }
    }

    /// The desk's end of one worker.
    pub(super) struct ProcessLink {
        shared: Arc<Shared>,
        jobs: mpsc::Sender<CookJob>,
        bell: Arc<Doorbell>,
    }

    impl WorkerLink for ProcessLink {
        fn on_event(&mut self, notify: Box<dyn Fn() + Send>) {
            let mut q = lock(&self.shared.events);
            if !q.items.is_empty() {
                notify();
            }
            q.notify = Some(notify);
        }

        fn send(&mut self, job: CookJob) {
            if self.shared.killed.load(Ordering::SeqCst) {
                return;
            }
            // A send error means the supervisor is gone and its `Exited` is already queued.
            if self.jobs.send(job).is_ok() {
                ring(&self.bell);
            }
        }

        fn try_recv(&mut self) -> Option<WorkerEvent> {
            if self.shared.killed.load(Ordering::SeqCst) {
                return None;
            }
            let mut q = lock(&self.shared.events);
            if q.items.is_empty() {
                q.flush_skipped();
            }
            q.pop()
        }

        fn kill(&mut self) {
            if self.shared.killed.swap(true, Ordering::SeqCst) {
                return;
            }
            // Signal here rather than on the supervisor, so the worker is gone even if the
            // desk execs a new binary right after this returns.
            self.shared.kill_group();
            ring(&self.bell);
            *lock(&self.shared.events) = EventQueue::default();
        }

        fn is_gone(&self) -> bool {
            lock(&self.shared.reap).reaped
        }
    }

    #[cfg(test)]
    impl ProcessLink {
        /// Returns the worker's pid, so tests can watch the process itself.
        pub(super) fn pid(&self) -> libc::pid_t {
            lock(&self.shared.reap).pid
        }
    }

    impl Drop for ProcessLink {
        fn drop(&mut self) {
            self.kill();
        }
    }

    /// Everything the worker inherits or the supervisor keeps, created before the spawn.
    struct Pieces {
        desk_sock: OwnedFd,
        child_sock: OwnedFd,
        log_r: OwnedFd,
        log_w: OwnedFd,
        memfd: OwnedFd,
        map: Mapping,
        bell: Arc<Doorbell>,
    }

    /// Starts worker `id`: creates its fds, then spawns and supervises it on a
    /// `btv-wb-worker-N` thread, because `PR_SET_PDEATHSIG` follows the spawning thread.
    pub(super) fn spawn(id: WorkerId, spec: &WorkerSpec) -> io::Result<ProcessLink> {
        let (desk_sock, child_sock) = std::os::unix::net::UnixStream::pair()?;
        let (desk_sock, child_sock) = (desk_sock.into(), child_sock.into());
        let (log_r, log_w) = io::pipe()?;
        let (log_r, log_w) = (log_r.into(), log_w.into());
        let (memfd, map) = frame_mapping()?;
        let bell = Arc::new(Doorbell::new()?);
        set_nonblocking(&desk_sock)?;
        set_nonblocking(&log_r)?;
        let pieces = Pieces {
            desk_sock,
            child_sock,
            log_r,
            log_w,
            memfd,
            map,
            bell: bell.clone(),
        };
        let shared = Arc::new(Shared {
            events: Mutex::new(EventQueue::default()),
            killed: AtomicBool::new(false),
            reap: Mutex::new(Reap {
                pid: 0,
                reaped: false,
            }),
        });
        let (jobs_tx, jobs_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<io::Result<()>>(1);
        let spec = spec.clone();
        let thread_shared = shared.clone();
        thread::Builder::new()
            .name(format!("btv-wb-worker-{}", id.0))
            .spawn(move || match start(&spec, pieces, thread_shared, jobs_rx) {
                Ok(mut sup) => {
                    let _ = ready_tx.send(Ok(()));
                    sup.run();
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            })?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(ProcessLink {
                shared,
                jobs: jobs_tx,
                bell,
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(io::Error::other(
                "the worker supervisor stopped before spawning",
            )),
        }
    }

    /// Wires the child's fds and process state between fork and exec. Only async-signal-safe
    /// calls belong here.
    unsafe fn child_setup(sock: RawFd, mem: RawFd, desk: libc::pid_t) -> io::Result<()> {
        // Lift both fds above 0..=4 first, so neither dup2 below has source == target, which
        // would leave CLOEXEC set and close the fd at exec.
        let s = cvt(libc::fcntl(sock, libc::F_DUPFD_CLOEXEC, 10))?;
        let m = cvt(libc::fcntl(mem, libc::F_DUPFD_CLOEXEC, 10))?;
        cvt(libc::dup2(s, FD_CONTROL))?;
        cvt(libc::dup2(m, FD_FRAME))?;
        libc::close(s);
        libc::close(m);
        cvt(libc::setpgid(0, 0))?;
        #[cfg(target_os = "linux")]
        cvt(libc::prctl(
            libc::PR_SET_PDEATHSIG,
            libc::SIGKILL as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
        ))?;
        // The desk may have died between fork and prctl, and then the death signal never comes.
        if libc::getppid() != desk {
            libc::_exit(1);
        }
        for sig in 1..65 {
            if sig != libc::SIGKILL && sig != libc::SIGSTOP {
                // Fails harmlessly for the signals glibc reserves.
                libc::signal(sig, libc::SIG_DFL);
            }
        }
        let no_core = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        libc::setrlimit(libc::RLIMIT_CORE, &no_core);
        Ok(())
    }

    /// Spawns the process on the current thread and returns its supervisor.
    fn start(
        spec: &super::WorkerSpec,
        pieces: Pieces,
        shared: Arc<Shared>,
        jobs: mpsc::Receiver<CookJob>,
    ) -> io::Result<Supervisor> {
        let Pieces {
            desk_sock,
            child_sock,
            log_r,
            log_w,
            memfd,
            map,
            bell,
        } = pieces;
        let desk_pid = unsafe { libc::getpid() };
        let sock_fd = child_sock.as_raw_fd();
        let mem_fd = memfd.as_raw_fd();
        let mut cmd = Command::new(&spec.exe);
        cmd.arg(WORKER_FLAG)
            .arg(&spec.module)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_w.try_clone()?))
            .stderr(Stdio::from(log_w));
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        unsafe {
            cmd.pre_exec(move || child_setup(sock_fd, mem_fd, desk_pid));
        }
        let deadline = Instant::now() + SPAWN_RETRY;
        let mut backoff = Duration::from_millis(5);
        let child = loop {
            match cmd.spawn() {
                Ok(child) => break child,
                // A file a forked sibling still holds open for writing refuses exec briefly.
                Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && Instant::now() < deadline => {
                    thread::sleep(backoff);
                    backoff = (backoff * 2).min(Duration::from_millis(50));
                }
                Err(e) => return Err(e),
            }
        };
        // Close the worker's ends here, so the desk sees EOF when the worker goes away.
        drop(cmd);
        drop(child_sock);
        drop(memfd);
        let pid = child.id() as libc::pid_t;
        lock(&shared.reap).pid = pid;
        let now = Instant::now();
        Ok(Supervisor {
            deadlines: spec.deadlines,
            rss_cap: spec.rss_cap,
            shared,
            jobs,
            bell,
            sock: desk_sock,
            log: Some(log_r),
            map,
            child,
            pid,
            #[cfg(target_os = "linux")]
            pidfd: pidfd_open(pid),
            #[cfg(target_os = "macos")]
            pidfd: None,
            status: None,
            phase: Phase::Loading {
                deadline: now + spec.deadlines.load,
            },
            pending: VecDeque::new(),
            out: Vec::new(),
            inbuf: Vec::new(),
            partial: Vec::new(),
            cooked_once: false,
            next_rss: now + RSS_INTERVAL,
            last_emitted_rss: None,
            #[cfg(target_os = "linux")]
            page_size: page_size(),
            frame_pool: Vec::with_capacity(4),
        })
    }

    /// Whether child `pid` has exited, without reaping it, so its pid and group id stay
    /// reserved.
    fn leader_exited(pid: libc::pid_t) -> io::Result<bool> {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        cvt(unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        })?;
        // With WNOHANG and no exit yet, waitid leaves si_pid at the zero it was given.
        Ok(unsafe { info.si_pid() } != 0)
    }

    /// Opens a pidfd for `pid`, which polls readable once the process exits. `None` on
    /// kernels before 5.3, where the once-a-second exit check stands in.
    #[cfg(target_os = "linux")]
    fn pidfd_open(pid: libc::pid_t) -> Option<OwnedFd> {
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        if fd < 0 {
            return None;
        }
        Some(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
    }

    #[cfg(target_os = "linux")]
    fn page_size() -> u64 {
        let n = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if n > 0 {
            n as u64
        } else {
            4096
        }
    }

    /// Where the exchange is.
    enum Phase {
        /// Waiting for `Loaded` or `LoadFailed`.
        Loading { deadline: Instant },
        /// Loaded, with nothing in flight.
        Idle,
        /// A cook is in flight.
        Cooking {
            job: CookJob,
            sent: Instant,
            deadline: Instant,
            limit: Duration,
        },
    }

    /// The supervisor thread's state for one worker.
    struct Supervisor {
        deadlines: Deadlines,
        rss_cap: u64,
        shared: Arc<Shared>,
        jobs: mpsc::Receiver<CookJob>,
        bell: Arc<Doorbell>,
        sock: OwnedFd,
        log: Option<OwnedFd>,
        map: Mapping,
        child: Child,
        pid: libc::pid_t,
        /// Readable once the worker exits, even while a forked child holds the socket open.
        pidfd: Option<OwnedFd>,
        status: Option<ExitStatus>,
        phase: Phase,
        /// Cooks waiting for the exchange to be idle.
        pending: VecDeque<CookJob>,
        /// Encoded bytes not yet written to the socket.
        out: Vec<u8>,
        /// Bytes read from the socket and not yet parsed.
        inbuf: Vec<u8>,
        /// The log line being assembled, at most `LOG_LINE_MAX` plus four bytes.
        partial: Vec<u8>,
        cooked_once: bool,
        next_rss: Instant,
        last_emitted_rss: Option<u64>,
        #[cfg(target_os = "linux")]
        page_size: u64,
        /// Reusable `Arc<[u8]>` buffers recycled via `Arc::get_mut` once the UI drops prior frames,
        /// avoiding per-frame multi-MB `mmap` + page-fault churn at high resolutions.
        frame_pool: Vec<Arc<[u8]>>,
    }

    /// What ended a read of the socket.
    enum ReadEnd {
        /// No more bytes for now.
        WouldBlock,
        /// The worker closed its end.
        Eof,
    }

    impl Supervisor {
        /// Copies `src` into a recycled `Arc<[u8]>` slot when one is exclusively owned, or
        /// allocates a fresh buffer on resize/startup (capped at 4 pooled buffers).
        fn copy_frame_pooled(pool: &mut Vec<Arc<[u8]>>, src: &[u8]) -> Arc<[u8]> {
            let n = src.len();
            // Drop stale buffers from previous frame dimensions.
            pool.retain(|buf| buf.len() == n);
            for slot in pool.iter_mut() {
                if let Some(dst) = Arc::get_mut(slot) {
                    dst.copy_from_slice(src);
                    return Arc::clone(slot);
                }
            }
            let buf: Arc<[u8]> = Arc::from(src);
            if pool.len() < 4 {
                pool.push(Arc::clone(&buf));
            }
            buf
        }

        fn killed(&self) -> bool {
            self.shared.killed.load(Ordering::SeqCst)
        }

        fn emit(&self, ev: WorkerEvent) {
            lock(&self.shared.events).push(ev);
        }

        /// Runs until the worker is gone, then reaps it and reports why.
        fn run(&mut self) {
            let exit = self.watch();
            // Kill the whole group before reaping: until the leader is reaped the group id
            // still names this worker and any children it started. A worker that died on its
            // own was reaped in `closed`, and `try_reap` killed its group there.
            self.shared.kill_group();
            self.reap_blocking();
            self.drain_log();
            self.flush_partial();
            if let Some(exit) = exit {
                if !self.killed() {
                    self.emit(WorkerEvent::Exited(exit));
                }
            }
        }

        /// Supervises the live worker. Returns why it ended, or `None` when the desk killed it.
        fn watch(&mut self) -> Option<WorkerExit> {
            loop {
                if self.killed() {
                    return None;
                }
                let now = Instant::now();
                let wake = match self.deadline() {
                    Some(d) => d.min(self.next_rss),
                    None => self.next_rss,
                };
                let timeout = wake.saturating_duration_since(now);
                // Round up, so a wake never comes a hair before the deadline it is for.
                let timeout_ms = (timeout.as_millis() as u64 + 1).min(i32::MAX as u64) as i32;
                let sock_events = if self.out.is_empty() {
                    libc::POLLIN
                } else {
                    libc::POLLIN | libc::POLLOUT
                };
                let mut fds = [
                    libc::pollfd {
                        fd: self.sock.as_raw_fd(),
                        events: sock_events,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: self.bell.read.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        // poll skips a negative fd, which is what a closed log pipe becomes.
                        fd: self.log.as_ref().map_or(-1, |f| f.as_raw_fd()),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: self.pidfd.as_ref().map_or(-1, |f| f.as_raw_fd()),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                let r =
                    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
                if r < 0 {
                    let e = io::Error::last_os_error();
                    if e.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Some(WorkerExit::Protocol(format!("poll failed: {e}")));
                }

                // The log goes first, so a module blocked on a full stderr pipe never looks
                // hung while its reply waits behind the log.
                if fds[2].revents != 0 {
                    self.drain_log();
                }
                if fds[1].revents != 0 {
                    let mut buf = [0u8; 8];
                    unsafe {
                        libc::read(
                            self.bell.read.as_raw_fd(),
                            buf.as_mut_ptr() as *mut libc::c_void,
                            8,
                        );
                    }
                }
                if self.killed() {
                    return None;
                }
                while let Ok(job) = self.jobs.try_recv() {
                    self.pending.push_back(job);
                }
                if let Err(exit) = self.start_next_cook() {
                    return Some(exit);
                }
                self.write_out();
                if fds[0].revents != 0 {
                    match self.read_in() {
                        Ok(ReadEnd::WouldBlock) => {}
                        Ok(ReadEnd::Eof) => return Some(self.closed()),
                        Err(exit) => return Some(exit),
                    }
                    // A reply makes the exchange idle; send the next queued cook right away.
                    if let Err(exit) = self.start_next_cook() {
                        return Some(exit);
                    }
                    self.write_out();
                }

                let now = Instant::now();
                // EOF alone misses a death when a child the module forked still holds the
                // socket, and an idle worker has no deadline to catch it. The socket was read
                // first, so a reply sent just before the exit is not lost.
                if (fds[3].revents != 0 || now >= self.next_rss)
                    && leader_exited(self.pid).unwrap_or(false)
                {
                    return Some(self.closed());
                }
                if let Some(exit) = self.check_deadline(now) {
                    return Some(exit);
                }
                if now >= self.next_rss {
                    self.next_rss = now + RSS_INTERVAL;
                    if let Some(rss) = self.sample_rss() {
                        if self.last_emitted_rss != Some(rss) {
                            self.last_emitted_rss = Some(rss);
                            self.emit(WorkerEvent::Rss(rss));
                        }
                        if rss > self.rss_cap {
                            return Some(WorkerExit::OverMemory(self.rss_cap));
                        }
                    }
                }
            }
        }

        fn deadline(&self) -> Option<Instant> {
            match &self.phase {
                Phase::Loading { deadline } | Phase::Cooking { deadline, .. } => Some(*deadline),
                Phase::Idle => None,
            }
        }

        fn check_deadline(&self, now: Instant) -> Option<WorkerExit> {
            match &self.phase {
                Phase::Loading { deadline } if now >= *deadline => {
                    Some(WorkerExit::Hung(self.deadlines.load))
                }
                Phase::Cooking {
                    deadline, limit, ..
                } if now >= *deadline => Some(WorkerExit::Hung(*limit)),
                _ => None,
            }
        }

        /// Encodes the next queued cook once the exchange is idle and starts its deadline.
        fn start_next_cook(&mut self) -> Result<(), WorkerExit> {
            if !matches!(self.phase, Phase::Idle) || !self.out.is_empty() {
                return Ok(());
            }
            let Some(job) = self.pending.pop_front() else {
                return Ok(());
            };
            let msg = ToWorker::Cook(job);
            if let Err(e) = wire::write_msg(&mut self.out, &msg) {
                return Err(WorkerExit::Protocol(format!(
                    "the cook could not be encoded: {e}"
                )));
            }
            let ToWorker::Cook(job) = msg;
            let limit = if self.cooked_once {
                self.deadlines.cook
            } else {
                self.deadlines.first_cook
            };
            let sent = Instant::now();
            self.phase = Phase::Cooking {
                job,
                sent,
                deadline: sent + limit,
                limit,
            };
            Ok(())
        }

        /// Writes what the socket takes without blocking. A write error means the worker is
        /// gone; the read side reports how it ended.
        fn write_out(&mut self) {
            while !self.out.is_empty() {
                // MSG_NOSIGNAL, so a worker that already died is EPIPE here, not SIGPIPE.
                let n = unsafe {
                    libc::send(
                        self.sock.as_raw_fd(),
                        self.out.as_ptr() as *const libc::c_void,
                        self.out.len(),
                        libc::MSG_NOSIGNAL,
                    )
                };
                if n < 0 {
                    let e = io::Error::last_os_error();
                    match e.kind() {
                        io::ErrorKind::Interrupted => continue,
                        io::ErrorKind::WouldBlock => return,
                        _ => {
                            self.out.clear();
                            return;
                        }
                    }
                }
                self.out.drain(..n as usize);
            }
        }

        /// Reads what the socket holds and handles every complete message.
        fn read_in(&mut self) -> Result<ReadEnd, WorkerExit> {
            let mut buf = [0u8; 65536];
            loop {
                let n = unsafe {
                    libc::read(
                        self.sock.as_raw_fd(),
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len(),
                    )
                };
                if n < 0 {
                    let e = io::Error::last_os_error();
                    match e.kind() {
                        io::ErrorKind::Interrupted => continue,
                        io::ErrorKind::WouldBlock => return Ok(ReadEnd::WouldBlock),
                        _ => return Ok(ReadEnd::Eof),
                    }
                }
                if n == 0 {
                    return Ok(ReadEnd::Eof);
                }
                self.inbuf.extend_from_slice(&buf[..n as usize]);
                self.parse_messages()?;
            }
        }

        /// Handles each complete message in `inbuf`, which therefore never holds more than one
        /// maximal message plus one read.
        fn parse_messages(&mut self) -> Result<(), WorkerExit> {
            loop {
                if self.inbuf.len() < 4 {
                    return Ok(());
                }
                let len = u32::from_le_bytes([
                    self.inbuf[0],
                    self.inbuf[1],
                    self.inbuf[2],
                    self.inbuf[3],
                ]) as usize;
                if len > MAX_MESSAGE {
                    return Err(WorkerExit::Protocol(format!(
                        "message length {len} exceeds the cap"
                    )));
                }
                if self.inbuf.len() < 4 + len {
                    return Ok(());
                }
                let msg: FromWorker = wire::read_msg(&mut &self.inbuf[..4 + len])
                    .map_err(|e| WorkerExit::Protocol(format!("unreadable message: {e}")))?;
                self.inbuf.drain(..4 + len);
                self.handle(msg)?;
            }
        }

        /// Applies one message to the exchange.
        fn handle(&mut self, msg: FromWorker) -> Result<(), WorkerExit> {
            let phase = std::mem::replace(&mut self.phase, Phase::Idle);
            match (phase, msg) {
                (Phase::Loading { .. }, FromWorker::Loaded(info)) => {
                    if info.name.len() > MAX_ERROR_TEXT || info.version.len() > MAX_ERROR_TEXT {
                        return Err(WorkerExit::Protocol(
                            "module name or version too long".into(),
                        ));
                    }
                    self.emit(WorkerEvent::Loaded(info));
                    Ok(())
                }
                (Phase::Loading { .. }, FromWorker::LoadFailed(text)) => {
                    Err(WorkerExit::LoadFailed(cut(&text, MAX_ERROR_TEXT)))
                }
                (Phase::Cooking { job, sent, .. }, FromWorker::Cooked(mut reply)) => {
                    wire::validate_reply(&reply, &job).map_err(WorkerExit::Protocol)?;
                    if let Some(err) = &mut reply.error {
                        if err.len() > MAX_ERROR_TEXT {
                            *err = cut(err, MAX_ERROR_TEXT);
                        }
                    }
                    // validate_reply holds the dims to the job's and w·h·4 to FRAME_BYTES.
                    let frame = reply.frame.map(|(w, h)| {
                        let t_copy = Instant::now();
                        let n = w as usize * h as usize * 4;
                        let pixels =
                            Self::copy_frame_pooled(&mut self.frame_pool, self.map.bytes(n));
                        super::record_memfd_copy_us(t_copy.elapsed().as_micros() as u64);
                        Arc::new(RgbaFrame {
                            width: w,
                            height: h,
                            scale: job.scale,
                            pixels,
                            seq: job.seq,
                        })
                    });
                    let round_trip_ms = sent.elapsed().as_secs_f64() * 1000.0;
                    self.cooked_once = true;
                    self.emit(WorkerEvent::Cooked {
                        reply,
                        frame,
                        round_trip_ms,
                    });
                    Ok(())
                }
                (phase, msg) => {
                    let what = match msg {
                        FromWorker::Loaded(_) => "Loaded",
                        FromWorker::LoadFailed(_) => "LoadFailed",
                        FromWorker::Cooked(_) => "Cooked",
                    };
                    let when = match phase {
                        Phase::Loading { .. } => "while loading",
                        Phase::Idle => "with no cook in flight",
                        Phase::Cooking { .. } => "during a cook",
                    };
                    Err(WorkerExit::Protocol(format!(
                        "unexpected {what} message {when}"
                    )))
                }
            }
        }

        /// The worker closed its control socket: wait briefly for it to exit, so a crash
        /// reports its signal.
        fn closed(&mut self) -> WorkerExit {
            let until = Instant::now() + EXIT_GRACE;
            loop {
                if let Some(status) = self.try_reap() {
                    return WorkerExit::Crashed {
                        signal: status.signal(),
                        code: status.code(),
                    };
                }
                if Instant::now() >= until {
                    return WorkerExit::Protocol("closed its control channel".into());
                }
                self.drain_log();
                thread::sleep(Duration::from_millis(5));
            }
        }

        /// Reaps the worker if it has exited, under the reap lock, after killing its process
        /// group.
        fn try_reap(&mut self) -> Option<ExitStatus> {
            if self.status.is_some() {
                return self.status;
            }
            let mut r = lock(&self.shared.reap);
            if r.reaped {
                return None;
            }
            // A worker that died on its own still leaves its children in the group. Kill them
            // while the unreaped zombie keeps the group id from being reused; once it is
            // reaped, `kill_group` can no longer reach them.
            match leader_exited(self.pid) {
                Ok(false) => return None,
                Ok(true) => unsafe {
                    libc::kill(-self.pid, libc::SIGKILL);
                },
                // ECHILD: try_wait below reports it and marks the worker reaped.
                Err(_) => {}
            }
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    r.reaped = true;
                    self.status = Some(status);
                    Some(status)
                }
                Ok(None) => None,
                Err(_) => {
                    // ECHILD: nothing is left to reap, so nothing may be signalled either.
                    r.reaped = true;
                    None
                }
            }
        }

        /// Reaps the worker after it was sent SIGKILL. Sleeps between tries so the reap lock
        /// is never held while waiting.
        fn reap_blocking(&mut self) {
            loop {
                if self.try_reap().is_some() || lock(&self.shared.reap).reaped {
                    return;
                }
                thread::sleep(Duration::from_millis(2));
            }
        }

        /// Reads the log pipe until it would block, up to [`LOG_BURST`] bytes.
        fn drain_log(&mut self) {
            let Some(fd) = self.log.as_ref().map(|f| f.as_raw_fd()) else {
                return;
            };
            let mut buf = [0u8; 16384];
            let mut total = 0usize;
            loop {
                let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
                if n < 0 {
                    let e = io::Error::last_os_error();
                    if e.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    if e.kind() != io::ErrorKind::WouldBlock {
                        self.log = None;
                    }
                    return;
                }
                if n == 0 {
                    self.flush_partial();
                    self.log = None;
                    return;
                }
                self.split_lines(&buf[..n as usize]);
                total += n as usize;
                if total >= LOG_BURST {
                    return;
                }
            }
        }

        /// Splits bytes into log lines, keeping at most [`LOG_LINE_MAX`] bytes of each.
        fn split_lines(&mut self, mut bytes: &[u8]) {
            while !bytes.is_empty() {
                match bytes.iter().position(|b| *b == b'\n') {
                    Some(i) => {
                        self.keep(&bytes[..i]);
                        self.flush_partial_line();
                        bytes = &bytes[i + 1..];
                    }
                    None => {
                        self.keep(bytes);
                        bytes = &[];
                    }
                }
            }
        }

        /// Appends to the partial line and drops what is past the cap. Four spare bytes let
        /// the cut land on a char boundary.
        fn keep(&mut self, bytes: &[u8]) {
            let room = (LOG_LINE_MAX + 4).saturating_sub(self.partial.len());
            self.partial
                .extend_from_slice(&bytes[..bytes.len().min(room)]);
        }

        fn flush_partial_line(&mut self) {
            let text = String::from_utf8_lossy(&self.partial);
            let line = cut(text.trim_end_matches('\r'), LOG_LINE_MAX);
            self.partial.clear();
            lock(&self.shared.events).push_log(line);
        }

        /// Emits an unterminated last line, if there is one.
        fn flush_partial(&mut self) {
            if !self.partial.is_empty() {
                self.flush_partial_line();
            }
        }

        #[cfg(target_os = "macos")]
        fn sample_rss(&self) -> Option<u64> {
            let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
            let len = std::mem::size_of_val(&info) as i32;
            let n = unsafe {
                libc::proc_pidinfo(
                    self.pid,
                    libc::PROC_PIDTASKINFO,
                    0,
                    std::ptr::from_mut(&mut info).cast(),
                    len,
                )
            };
            (n == len).then_some(info.pti_resident_size)
        }

        #[cfg(target_os = "linux")]
        /// Returns the worker's resident memory in bytes, from `/proc/<pid>/statm`.
        fn sample_rss(&self) -> Option<u64> {
            let text = std::fs::read_to_string(format!("/proc/{}/statm", self.pid)).ok()?;
            let pages: u64 = text.split_whitespace().nth(1)?.parse().ok()?;
            Some(pages.saturating_mul(self.page_size))
        }
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    #[test]
    fn a_log_flood_is_cut_and_counted_without_losing_order_or_the_exit() {
        let mut q = EventQueue::default();
        for i in 0..(MAX_QUEUED_LOGS + 10) {
            q.push_log(format!("line {i}"));
        }
        q.push(WorkerEvent::Exited(WorkerExit::Killed));
        let mut logs = 0;
        while let Some(WorkerEvent::Log(_)) = q.items.front() {
            q.pop();
            logs += 1;
        }
        assert_eq!(logs, MAX_QUEUED_LOGS);
        q.flush_skipped();
        match q.pop() {
            Some(WorkerEvent::Log(l)) => assert_eq!(l, "… 10 lines skipped"),
            other => panic!("expected the skipped count, got {other:?}"),
        }
        assert!(matches!(q.pop(), Some(WorkerEvent::Exited(_))));
        assert!(q.pop().is_none());
    }

    #[test]
    fn skipped_lines_are_reported_before_the_next_kept_line() {
        let mut q = EventQueue::default();
        for i in 0..(MAX_QUEUED_LOGS + 1) {
            q.push_log(format!("line {i}"));
        }
        q.pop();
        q.pop();
        q.push_log("after".into());
        let tail: Vec<String> = std::iter::from_fn(|| q.pop())
            .filter_map(|e| match e {
                WorkerEvent::Log(l) => Some(l),
                _ => None,
            })
            .collect();
        let n = tail.len();
        assert_eq!(tail[n - 2], "… 1 line skipped");
        assert_eq!(tail[n - 1], "after");
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    //! These tests run real worker processes. The worker is this test binary, started through
    //! a small shell shim that maps the module path's file name to a fake-worker mode and
    //! runs only [`fake_worker_main`].

    use super::*;
    use crate::workbench::wire::{
        self, CookJob, CookReply, FromWorker, ModuleInfo, StateCarry, ToWorker, FRAME_BYTES,
    };
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::OnceLock;
    use std::time::Instant;

    const FAKE_ENV: &str = "BTV_WB_FAKE_WORKER_MODE";

    /// Runs as the fake worker when the shim starts this binary; a no-op otherwise.
    #[test]
    #[ignore = "runs only as a fake worker child process"]
    fn fake_worker_main() {
        let Ok(mode) = std::env::var(FAKE_ENV) else {
            return;
        };
        fake_worker(&mode);
        unsafe { libc::_exit(0) }
    }

    fn fake_worker(mode: &str) {
        let mut ctl = unsafe { UnixStream::from_raw_fd(wire::FD_CONTROL) };
        let info = ModuleInfo {
            app_size: None,
            name: "fake".into(),
            version: "1".into(),
            schema: 1,
        };
        match mode {
            "loadfail" => {
                let msg = FromWorker::LoadFailed("This library has no gedk_module export.".into());
                let _ = wire::write_msg(&mut ctl, &msg);
                return;
            }
            "silent" => loop {
                std::thread::sleep(Duration::from_secs(1));
            },
            "spam" => {
                for i in 0..20_000 {
                    eprintln!("spam line {i}");
                }
            }
            "longline" => {
                // libtest leaves "test … " unterminated on the shared pipe; end that line first.
                eprintln!();
                eprintln!("{}", "é".repeat(5000));
            }
            _ => {}
        }
        if wire::write_msg(&mut ctl, &FromWorker::Loaded(info)).is_err() {
            return;
        }
        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                FRAME_BYTES,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                wire::FD_FRAME,
                0,
            )
        };
        assert_ne!(map, libc::MAP_FAILED, "fd 4 is the frame buffer");
        if mode == "forkidle" {
            // A plain fork with no exec copies fd 3 even with CLOEXEC set, so the child holds
            // the socket open and the desk never sees EOF when this process dies idle.
            let pid = unsafe { libc::fork() };
            if pid == 0 {
                loop {
                    unsafe { libc::pause() };
                }
            }
            eprintln!("helper {pid}");
            std::thread::sleep(Duration::from_millis(300));
            unsafe { libc::abort() }
        }
        let mut hoard: Vec<Vec<u8>> = Vec::new();
        if mode == "hog" {
            // Touch every page so it counts as resident.
            hoard.push(vec![1u8; 256 << 20]);
        }
        loop {
            let ToWorker::Cook(job) = match wire::read_msg::<_, ToWorker>(&mut ctl) {
                Ok(m) => m,
                Err(_) => return,
            };
            match mode {
                "crash" => unsafe { libc::abort() },
                "helper" => {
                    // Like the real worker, keep fds 3 and 4 out of exec'd children, so the
                    // socket reaches EOF when this process dies and only the group kill is
                    // left to stop the helper.
                    for fd in [wire::FD_CONTROL, wire::FD_FRAME] {
                        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
                    }
                    let helper = std::process::Command::new("sleep")
                        .arg("60")
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                        .expect("start the helper");
                    eprintln!("helper {}", helper.id());
                    unsafe { libc::abort() }
                }
                "exit3" => unsafe { libc::_exit(3) },
                "hang" => loop {
                    std::thread::sleep(Duration::from_secs(1));
                },
                _ => {}
            }
            // Neither platform allows the worker to shrink the shared frame.
            let sealed = unsafe { libc::ftruncate(wire::FD_FRAME, 0) } != 0;
            println!("cook {} on stdout", job.seq);
            eprintln!("cook {} on stderr", job.seq);
            let n = job.width as usize * job.height as usize * 4;
            let px = unsafe { std::slice::from_raw_parts_mut(map as *mut u8, n) };
            for p in px.as_chunks_mut::<4>().0 {
                p.copy_from_slice(&[job.seq as u8, 1, 2, 255]);
            }
            let reply = CookReply {
                seq: if mode == "badseq" {
                    job.seq + 1
                } else {
                    job.seq
                },
                ok: sealed,
                error: (!sealed).then(|| "the frame buffer could be resized".to_owned()),
                frame: sealed.then_some((job.width, job.height)),
                state: Some(StateCarry::from_values("fake", 1, &[job.seq as f64])),
                ..CookReply::default()
            };
            if wire::write_msg(&mut ctl, &FromWorker::Cooked(reply)).is_err() {
                return;
            }
        }
    }

    /// Returns the shim that starts this binary as a fake worker. It is written next to the
    /// binary under a name tied to it, atomically, so parallel tests and runs share one file.
    fn shim() -> &'static Path {
        static SHIM: OnceLock<PathBuf> = OnceLock::new();
        SHIM.get_or_init(|| {
            let exe = std::env::current_exe().expect("the test binary has a path");
            let name = exe.file_name().unwrap().to_string_lossy().into_owned();
            let dir = exe.parent().unwrap();
            let path = dir.join(format!("{name}-fake-worker.sh"));
            // macOS strips DYLD_* when launching /bin/sh. Restore Cargo's
            // library path for the dynamically linked test binary.
            let body = format!(
                "#!/bin/sh\nmode=$(basename \"$2\")\nexport DYLD_FALLBACK_LIBRARY_PATH=\"$TEST_DYLD_PATH\"\n{FAKE_ENV}=\"$mode\" exec '{}' \
                 workbench::host::tests::fake_worker_main --exact --ignored --nocapture \
                 --test-threads=1\n",
                exe.display()
            );
            if std::fs::read_to_string(&path).ok().as_deref() != Some(body.as_str()) {
                let tmp = dir.join(format!("{name}-fake-worker.{}.tmp", std::process::id()));
                std::fs::write(&tmp, &body).expect("write the shim");
                std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
                    .expect("make the shim executable");
                std::fs::rename(&tmp, &path).expect("install the shim");
            }
            path
        })
    }

    fn shim_env() -> Vec<(String, String)> {
        std::env::var("DYLD_FALLBACK_LIBRARY_PATH")
            .into_iter()
            .map(|v| ("TEST_DYLD_PATH".into(), v))
            .collect()
    }

    fn quick() -> Deadlines {
        Deadlines {
            load: Duration::from_secs(10),
            first_cook: Duration::from_secs(10),
            cook: Duration::from_secs(10),
        }
    }

    fn spawn(mode: &str, deadlines: Deadlines, rss_cap: u64) -> Box<dyn WorkerLink> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let spec = WorkerSpec {
            exe: shim().to_path_buf(),
            module: PathBuf::from(format!("/fake/{mode}")),
            deadlines,
            rss_cap,
            env: shim_env(),
        };
        let id = WorkerId(NEXT.fetch_add(1, Ordering::SeqCst));
        ProcessLauncher
            .spawn(id, &spec)
            .expect("the fake worker starts")
    }

    fn job(seq: u64, w: u32, h: u32) -> CookJob {
        CookJob {
            seq,
            width: w,
            height: h,
            scale: 2.0,
            ..CookJob::default()
        }
    }

    /// Waits for the next event other than a log line or an RSS sample, collecting the logs.
    fn next(link: &mut dyn WorkerLink, logs: &mut Vec<String>, within: Duration) -> WorkerEvent {
        let until = Instant::now() + within;
        loop {
            match link.try_recv() {
                Some(WorkerEvent::Log(l)) => logs.push(l),
                Some(WorkerEvent::Rss(_)) => {}
                Some(ev) => return ev,
                None => {
                    assert!(Instant::now() < until, "no event within {within:?}");
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        }
    }

    fn loaded(link: &mut dyn WorkerLink, logs: &mut Vec<String>) {
        match next(link, logs, Duration::from_secs(10)) {
            WorkerEvent::Loaded(info) => assert_eq!(info.name, "fake"),
            other => panic!("expected Loaded, got {other:?}"),
        }
    }

    fn exited(link: &mut dyn WorkerLink, logs: &mut Vec<String>, within: Duration) -> WorkerExit {
        match next(link, logs, within) {
            WorkerEvent::Exited(exit) => exit,
            other => panic!("expected Exited, got {other:?}"),
        }
    }

    fn wait_gone(link: &dyn WorkerLink) {
        let until = Instant::now() + Duration::from_secs(2);
        while !link.is_gone() {
            assert!(Instant::now() < until, "the worker was not reaped");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_worker_loads_cooks_and_hands_back_copied_frames() {
        let mut link = spawn("ok", quick(), DEFAULT_RSS_CAP);
        let mut logs = Vec::new();
        loaded(link.as_mut(), &mut logs);
        for seq in 1..=3 {
            link.send(job(seq, 64, 32));
            match next(link.as_mut(), &mut logs, Duration::from_secs(10)) {
                WorkerEvent::Cooked {
                    reply,
                    frame,
                    round_trip_ms,
                } => {
                    assert!(reply.ok, "{:?}", reply.error);
                    assert_eq!(reply.seq, seq);
                    let f = frame.expect("a frame with the reply");
                    assert_eq!((f.width, f.height, f.scale, f.seq), (64, 32, 2.0, seq));
                    assert_eq!(f.pixels.len(), 64 * 32 * 4);
                    assert_eq!(&f.pixels[..4], &[seq as u8, 1, 2, 255]);
                    assert!(round_trip_ms >= 0.0);
                }
                other => panic!("expected Cooked, got {other:?}"),
            }
        }
        // Stdout and stderr both land in the log, never on the protocol.
        let until = Instant::now() + Duration::from_secs(2);
        while !(logs.iter().any(|l| l == "cook 3 on stdout")
            && logs.iter().any(|l| l == "cook 3 on stderr"))
        {
            assert!(Instant::now() < until, "log lines missing: {logs:?}");
            if let Some(WorkerEvent::Log(l)) = link.try_recv() {
                logs.push(l);
            } else {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        link.kill();
        assert!(link.try_recv().is_none(), "a killed link is silent");
        wait_gone(link.as_ref());
        link.send(job(4, 8, 8));
        assert!(link.try_recv().is_none());
    }

    #[test]
    fn queued_cooks_are_sent_one_at_a_time() {
        let mut link = spawn("ok", quick(), DEFAULT_RSS_CAP);
        let mut logs = Vec::new();
        loaded(link.as_mut(), &mut logs);
        link.send(job(1, 8, 8));
        link.send(job(2, 8, 8));
        for seq in 1..=2 {
            match next(link.as_mut(), &mut logs, Duration::from_secs(10)) {
                WorkerEvent::Cooked { reply, .. } => assert_eq!(reply.seq, seq),
                other => panic!("expected Cooked, got {other:?}"),
            }
        }
    }

    #[test]
    fn a_load_failure_reports_the_workers_copy() {
        let mut link = spawn("loadfail", quick(), DEFAULT_RSS_CAP);
        let mut logs = Vec::new();
        let exit = exited(link.as_mut(), &mut logs, Duration::from_secs(10));
        assert_eq!(
            exit,
            WorkerExit::LoadFailed("This library has no gedk_module export.".into())
        );
        assert!(link.try_recv().is_none(), "Exited is the last event");
        wait_gone(link.as_ref());
    }

    #[test]
    fn a_crash_reports_its_signal_and_an_exit_its_code() {
        let mut logs = Vec::new();
        let mut link = spawn("crash", quick(), DEFAULT_RSS_CAP);
        loaded(link.as_mut(), &mut logs);
        link.send(job(1, 8, 8));
        assert_eq!(
            exited(link.as_mut(), &mut logs, Duration::from_secs(10)),
            WorkerExit::Crashed {
                signal: Some(libc::SIGABRT),
                code: None
            }
        );
        let mut link = spawn("exit3", quick(), DEFAULT_RSS_CAP);
        loaded(link.as_mut(), &mut logs);
        link.send(job(1, 8, 8));
        assert_eq!(
            exited(link.as_mut(), &mut logs, Duration::from_secs(10)),
            WorkerExit::Crashed {
                signal: None,
                code: Some(3)
            }
        );
    }

    /// A process a fake worker started, killed on drop so a failing test leaks nothing.
    struct Helper(libc::pid_t);

    impl Helper {
        /// Finds the `helper <pid>` a fake worker logs, which may follow libtest's
        /// unterminated "test … " on the same line.
        fn from_logs(logs: &[String]) -> Helper {
            let pid = logs
                .iter()
                .find_map(|l| l.rsplit_once("helper ")?.1.parse().ok())
                .unwrap_or_else(|| panic!("no helper pid in {logs:?}"));
            Helper(pid)
        }

        /// Whether the helper is gone or a zombie within `within`, so the group kill reached it.
        fn dead_within(&self, within: Duration) -> bool {
            let until = Instant::now() + within;
            loop {
                #[cfg(target_os = "macos")]
                let state = (unsafe { libc::kill(self.0, 0) } == 0).then(String::new);
                #[cfg(target_os = "linux")]
                let stat = std::fs::read_to_string(format!("/proc/{}/stat", self.0));
                // The state follows the parenthesised command name.
                #[cfg(target_os = "linux")]
                let state = stat
                    .ok()
                    .and_then(|s| s.rsplit_once(')').map(|(_, rest)| rest.trim().to_owned()));
                match state {
                    None => return true,
                    Some(s) if s.starts_with('Z') || s.starts_with('X') => return true,
                    Some(_) if Instant::now() >= until => return false,
                    Some(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        }
    }

    impl Drop for Helper {
        fn drop(&mut self) {
            unsafe { libc::kill(self.0, libc::SIGKILL) };
        }
    }

    #[test]
    fn a_crash_kills_what_the_worker_started() {
        let mut logs = Vec::new();
        let mut link = spawn("helper", quick(), DEFAULT_RSS_CAP);
        loaded(link.as_mut(), &mut logs);
        link.send(job(1, 8, 8));
        assert_eq!(
            exited(link.as_mut(), &mut logs, Duration::from_secs(10)),
            WorkerExit::Crashed {
                signal: Some(libc::SIGABRT),
                code: None
            }
        );
        let helper = Helper::from_logs(&logs);
        assert!(
            helper.dead_within(Duration::from_secs(2)),
            "the helper outlived the crashed worker"
        );
    }

    #[test]
    fn an_idle_worker_that_dies_is_reported_while_a_fork_holds_its_socket() {
        let mut logs = Vec::new();
        let mut link = spawn("forkidle", quick(), DEFAULT_RSS_CAP);
        loaded(link.as_mut(), &mut logs);
        // No cook is in flight, so no deadline would ever catch the death.
        assert_eq!(
            exited(link.as_mut(), &mut logs, Duration::from_secs(5)),
            WorkerExit::Crashed {
                signal: Some(libc::SIGABRT),
                code: None
            }
        );
        wait_gone(link.as_ref());
        let helper = Helper::from_logs(&logs);
        assert!(
            helper.dead_within(Duration::from_secs(2)),
            "the forked child outlived the worker"
        );
    }

    #[test]
    fn a_hung_cook_and_a_silent_load_are_killed_at_their_deadlines() {
        let mut logs = Vec::new();
        let d = Deadlines {
            load: Duration::from_secs(10),
            first_cook: Duration::from_millis(300),
            cook: Duration::from_millis(300),
        };
        let mut link = spawn("hang", d, DEFAULT_RSS_CAP);
        loaded(link.as_mut(), &mut logs);
        let sent = Instant::now();
        link.send(job(1, 8, 8));
        assert_eq!(
            exited(link.as_mut(), &mut logs, Duration::from_secs(10)),
            WorkerExit::Hung(Duration::from_millis(300))
        );
        assert!(sent.elapsed() >= Duration::from_millis(300));
        wait_gone(link.as_ref());

        let d = Deadlines {
            load: Duration::from_millis(300),
            ..quick()
        };
        let mut link = spawn("silent", d, DEFAULT_RSS_CAP);
        assert_eq!(
            exited(link.as_mut(), &mut logs, Duration::from_secs(10)),
            WorkerExit::Hung(Duration::from_millis(300))
        );
        wait_gone(link.as_ref());
    }

    #[test]
    fn a_reply_that_breaks_the_protocol_kills_the_worker() {
        let mut logs = Vec::new();
        let mut link = spawn("badseq", quick(), DEFAULT_RSS_CAP);
        loaded(link.as_mut(), &mut logs);
        link.send(job(1, 8, 8));
        match exited(link.as_mut(), &mut logs, Duration::from_secs(10)) {
            WorkerExit::Protocol(why) => assert!(why.contains("seq"), "{why}"),
            other => panic!("expected a protocol exit, got {other:?}"),
        }
        wait_gone(link.as_ref());
    }

    #[test]
    fn a_worker_over_its_memory_cap_is_killed() {
        let mut logs = Vec::new();
        let cap = 64 << 20;
        let mut link = spawn("hog", quick(), cap);
        loaded(link.as_mut(), &mut logs);
        assert_eq!(
            exited(link.as_mut(), &mut logs, Duration::from_secs(10)),
            WorkerExit::OverMemory(cap)
        );
        wait_gone(link.as_ref());
    }

    #[test]
    fn a_log_flood_is_bounded_and_long_lines_are_cut() {
        let mut link = spawn("spam", quick(), DEFAULT_RSS_CAP);
        // Let the worker write everything before the desk drains anything.
        std::thread::sleep(Duration::from_millis(1500));
        let mut logs = Vec::new();
        loaded(link.as_mut(), &mut logs);
        link.send(job(1, 8, 8));
        assert!(matches!(
            next(link.as_mut(), &mut logs, Duration::from_secs(10)),
            WorkerEvent::Cooked { .. }
        ));
        let until = Instant::now() + Duration::from_millis(500);
        while Instant::now() < until {
            match link.try_recv() {
                Some(WorkerEvent::Log(l)) => logs.push(l),
                _ => std::thread::sleep(Duration::from_millis(2)),
            }
        }
        let spam = logs.iter().filter(|l| l.starts_with("spam line")).count();
        assert!(spam <= MAX_QUEUED_LOGS, "{spam} spam lines kept");
        assert!(
            logs.iter()
                .any(|l| l.starts_with('…') && l.ends_with("lines skipped")),
            "the skipped lines are counted"
        );

        let mut link = spawn("longline", quick(), DEFAULT_RSS_CAP);
        let mut logs = Vec::new();
        loaded(link.as_mut(), &mut logs);
        let until = Instant::now() + Duration::from_secs(2);
        let line = loop {
            if let Some(l) = logs.iter().find(|l| l.starts_with('é')) {
                break l.clone();
            }
            assert!(Instant::now() < until, "the long line never arrived");
            match link.try_recv() {
                Some(WorkerEvent::Log(l)) => logs.push(l),
                _ => std::thread::sleep(Duration::from_millis(2)),
            }
        };
        assert_eq!(
            line.len(),
            LOG_LINE_MAX,
            "cut on a char boundary at the cap"
        );
    }

    #[test]
    fn a_missing_executable_is_a_spawn_error() {
        let spec = WorkerSpec {
            exe: PathBuf::from("/nonexistent/btv-worker"),
            module: PathBuf::from("/fake/ok"),
            deadlines: quick(),
            rss_cap: DEFAULT_RSS_CAP,
            env: Vec::new(),
        };
        let err = ProcessLauncher
            .spawn(WorkerId(u64::MAX), &spec)
            .err()
            .expect("no process");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn dropping_a_link_kills_and_reaps_its_worker() {
        let spec = WorkerSpec {
            exe: shim().to_path_buf(),
            module: PathBuf::from("/fake/ok"),
            deadlines: quick(),
            rss_cap: DEFAULT_RSS_CAP,
            env: shim_env(),
        };
        let mut link = super::process::spawn(WorkerId(u64::MAX - 1), &spec).expect("spawn");
        let mut logs = Vec::new();
        loaded(&mut link, &mut logs);
        let pid = link.pid();
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
        drop(link);
        let until = Instant::now() + Duration::from_secs(2);
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(Instant::now() < until, "the worker outlived its link");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
