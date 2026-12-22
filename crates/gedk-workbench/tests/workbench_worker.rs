//! End-to-end tests of the Workbench module worker: the real `gedk --workbench-worker`
//! process loading the `tests/fixtures/okfake.rs` module, with fds 3 and 4 wired the way the
//! desk wires them (a socketpair and shared memory).
#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::collections::HashMap;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gedk_workbench::workbench::wire::{
    self, kind, CarrySkip, CookJob, CookReply, FromWorker, ModuleInfo, RestoreOutcome, StateCarry,
    ToWorker, WireEvent, FRAME_BYTES, WORKER_FLAG,
};

/// How long any single answer from a worker may take before the test fails.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// Builds the fixture for `mode` and `color` once per test run and returns its path.
fn fixture(mode: &str, color: &str) -> PathBuf {
    static BUILT: OnceLock<Mutex<HashMap<(String, String), PathBuf>>> = OnceLock::new();
    let mut built = BUILT
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let key = (mode.to_owned(), color.to_owned());
    if let Some(path) = built.get(&key) {
        return path.clone();
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("okfake");
    std::fs::create_dir_all(&dir).expect("create the fixture directory");
    let out = dir.join(format!("libokfake-{mode}-{color}.so"));
    // Built under a private name and renamed into place, so a parallel test run never loads
    // a half-written library.
    let tmp = dir.join(format!(
        ".libokfake-{mode}-{color}-{}.so",
        std::process::id()
    ));
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/okfake.rs");
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let result = Command::new(rustc)
        .args([
            "--edition",
            "2024",
            "--crate-type",
            "cdylib",
            "--crate-name",
            "okfake",
        ])
        .args(["-C", "debuginfo=0"])
        .arg("--cfg")
        .arg(format!("mode=\"{mode}\""))
        .arg("--cfg")
        .arg(format!("color=\"{color}\""))
        .arg("-o")
        .arg(&tmp)
        .arg(&src)
        .output()
        .expect("run rustc");
    assert!(
        result.status.success(),
        "okfake ({mode}, {color}) did not build:\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    std::fs::rename(&tmp, &out).expect("move the fixture into place");
    built.insert(key, out.clone());
    out
}

/// One running worker and the desk's ends of its descriptors.
struct Worker {
    child: Child,
    control: UnixStream,
    frame: *const u8,
    frame_len: usize,
    stderr: Option<JoinHandle<String>>,
}

impl Worker {
    /// Spawns a worker for `module` with a full-size shared frame buffer.
    fn spawn(module: &Path) -> Self {
        Self::spawn_with_frame(module, FRAME_BYTES)
    }

    /// Spawns a worker for `module` with a shared frame buffer of `frame_len` bytes.
    fn spawn_with_frame(module: &Path, frame_len: usize) -> Self {
        let (control, child_end) = UnixStream::pair().expect("socketpair");
        let memfd = frame_fd(frame_len);
        // SAFETY: a fresh read-only shared mapping of the memfd just created.
        let frame = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                frame_len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                memfd.as_raw_fd(),
                0,
            )
        };
        assert_ne!(frame, libc::MAP_FAILED, "map the shared frame buffer");

        let (sock_fd, mem_fd) = (child_end.as_raw_fd(), memfd.as_raw_fd());
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_gedk"));
        cmd.arg(WORKER_FLAG)
            .arg(module)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        // SAFETY: only async-signal-safe fcntl and dup2 run between fork and exec.
        unsafe {
            cmd.pre_exec(move || {
                // Moving both above 9 first means neither can already sit on 3 or 4, where
                // dup2 onto itself would leave CLOEXEC set and lose the descriptor at exec.
                let sock = libc::fcntl(sock_fd, libc::F_DUPFD, 10);
                let mem = libc::fcntl(mem_fd, libc::F_DUPFD, 10);
                if sock < 0 || mem < 0 || libc::dup2(sock, 3) < 0 || libc::dup2(mem, 4) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn().expect("spawn the worker");
        drop(child_end);
        drop(memfd);
        control
            .set_read_timeout(Some(ANSWER_TIMEOUT))
            .expect("set the read timeout");
        let mut pipe = child.stderr.take().expect("stderr pipe");
        let stderr = std::thread::Builder::new()
            .name("btv-wb-test-log".into())
            .spawn(move || {
                let mut text = String::new();
                let _ = pipe.read_to_string(&mut text);
                text
            })
            .expect("spawn the log reader");
        Self {
            child,
            control,
            frame: frame.cast(),
            frame_len,
            stderr: Some(stderr),
        }
    }

    /// Returns the next message from the worker.
    fn recv(&mut self) -> FromWorker {
        wire::read_msg(&mut self.control).expect("a message from the worker")
    }

    /// Expects the worker's `Loaded` message and returns it.
    fn loaded(&mut self) -> ModuleInfo {
        match self.recv() {
            FromWorker::Loaded(info) => info,
            other => panic!("expected Loaded, got {other:?}"),
        }
    }

    /// Sends one cook and returns the reply.
    fn cook(&mut self, job: CookJob) -> CookReply {
        let seq = job.seq;
        wire::write_msg(&mut self.control, &ToWorker::Cook(job.clone())).expect("send a cook");
        match self.recv() {
            FromWorker::Cooked(reply) => {
                assert_eq!(reply.seq, seq, "the reply echoes the job's seq");
                assert_eq!(wire::validate_reply(&reply, &job), Ok(()));
                reply
            }
            other => panic!("expected Cooked, got {other:?}"),
        }
    }

    /// Returns the first `w*h*4` bytes of the shared frame buffer.
    fn pixels(&self, w: u32, h: u32) -> &[u8] {
        let len = (w * h * 4) as usize;
        assert!(len <= self.frame_len);
        // SAFETY: within the mapping, and the worker is idle between cooks.
        unsafe { std::slice::from_raw_parts(self.frame, len) }
    }

    /// Closes the control socket and returns the worker's exit status and stderr.
    fn finish(mut self) -> (ExitStatus, String) {
        // Shutting down the socket is how the desk tells a worker to leave.
        let _ = self.control.shutdown(std::net::Shutdown::Both);
        let status = wait(&mut self.child);
        let log = self.stderr.take().map(|h| h.join().unwrap_or_default());
        (status, log.unwrap_or_default())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // SAFETY: unmapping exactly the region this worker's spawn mapped; nothing refers to
        // it once the worker is gone.
        unsafe { libc::munmap(self.frame as *mut _, self.frame_len) };
    }
}

/// Waits up to 10 s for `child` to exit, killing it if it does not.
fn wait(child: &mut Child) -> ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().expect("poll the worker") {
            return status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("the worker did not exit within 10 s");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Returns a memfd of `len` bytes sealed against resizing, as the desk creates it.
#[cfg(target_os = "linux")]
fn frame_fd(len: usize) -> OwnedFd {
    // SAFETY: plain syscalls on a descriptor this function owns.
    unsafe {
        let fd = libc::memfd_create(
            c"btv-wb-test".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        );
        assert!(fd >= 0, "memfd_create: {}", io::Error::last_os_error());
        let fd = OwnedFd::from_raw_fd(fd);
        assert_eq!(libc::ftruncate(fd.as_raw_fd(), len as libc::off_t), 0);
        let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
        assert_eq!(libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, seals), 0);
        fd
    }
}

#[cfg(target_os = "macos")]
fn frame_fd(len: usize) -> OwnedFd {
    let name = std::ffi::CString::new(format!("/gedk-test-{:08x}", unsafe { libc::arc4random() }))
        .unwrap();
    unsafe {
        let fd = libc::shm_open(
            name.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
            0o600,
        );
        assert!(fd >= 0, "shm_open: {}", io::Error::last_os_error());
        let fd = OwnedFd::from_raw_fd(fd);
        assert_eq!(libc::shm_unlink(name.as_ptr()), 0);
        assert_eq!(libc::ftruncate(fd.as_raw_fd(), len as libc::off_t), 0);
        fd
    }
}

fn job(seq: u64, width: u32, height: u32) -> CookJob {
    CookJob {
        seq,
        width,
        height,
        scale: 1.0,
        ..CookJob::default()
    }
}

fn click(x: f32, y: f32) -> WireEvent {
    WireEvent {
        kind: kind::BUTTON,
        x,
        y,
        code: 1,
        pressed: true,
        ..WireEvent::default()
    }
}

fn state_values(reply: &CookReply) -> Vec<f64> {
    reply.state.as_ref().expect("saved state").values()
}

/// Asserts that every pixel of row `y` in a `w`-wide frame is `rgba`.
fn assert_row(pixels: &[u8], w: u32, y: u32, rgba: [u8; 4]) {
    let row = &pixels[(y * w * 4) as usize..((y + 1) * w * 4) as usize];
    for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
        assert_eq!(*px, rgba, "pixel ({x},{y})");
    }
}

#[test]
fn a_module_loads_cooks_and_delivers_straight_top_down_pixels() {
    let mut w = Worker::spawn(&fixture("ok", "red"));
    assert_eq!(
        w.loaded(),
        ModuleInfo {
            name: "okfake".into(),
            app_size: None,
            version: "0.1.0".into(),
            schema: 1,
        }
    );

    let first = w.cook(CookJob {
        focus: Some(true),
        ..job(1, 4, 3)
    });
    assert!(first.ok, "{first:?}");
    assert_eq!(first.frame, Some((4, 3)));
    assert!(first.stats.redrawn);
    assert_eq!(first.restore, RestoreOutcome::NotAsked);
    // The fixture paints the top of the image white; the worker turned it top-down.
    let px = w.pixels(4, 3);
    assert_row(px, 4, 0, [255, 255, 255, 255]);
    assert_row(px, 4, 1, [255, 0, 0, 255]);
    assert_row(px, 4, 2, [255, 0, 0, 255]);
    // The focus event reached the module before the cook: state is [clicks, focused].
    assert_eq!(state_values(&first), vec![0.0, 1.0]);

    let second = w.cook(CookJob {
        events: vec![click(1.0, 1.0)],
        ..job(2, 4, 3)
    });
    assert!(second.ok);
    assert_eq!(second.edits.len(), 1);
    assert_eq!(
        (second.edits[0].serial, second.edits[0].name.as_str()),
        (1, "clicks")
    );
    assert_eq!(second.edits[0].value, 1.0);
    assert_eq!(second.stats.edit_serial, 1);
    assert_eq!(state_values(&second), vec![1.0, 1.0]);

    // Acknowledging the edit clears it, and an unchanged cook delivers no new frame.
    let third = w.cook(CookJob {
        edit_ack: 1,
        ..job(3, 4, 3)
    });
    assert!(third.ok);
    assert!(third.edits.is_empty());
    assert!(!third.stats.redrawn);
    assert_eq!(third.frame, None);

    let (status, log) = w.finish();
    assert_eq!(status.code(), Some(0), "EOF on fd 3 exits 0; log:\n{log}");
    assert!(log.contains("okfake: cook 3"), "{log}");
}

#[test]
fn premultiplied_frames_arrive_straight() {
    let mut w = Worker::spawn(&fixture("ok", "halfred"));
    w.loaded();
    let reply = w.cook(job(1, 2, 2));
    assert!(reply.ok);
    let px = w.pixels(2, 2);
    assert_row(px, 2, 0, [255, 255, 255, 255]);
    assert_row(px, 2, 1, [255, 0, 0, 128]);
}

#[test]
fn restore_follows_the_carry_rule() {
    let carry = |name: &str, schema: u64| StateCarry::from_values(name, schema, &[5.0, 0.0]);

    let mut w = Worker::spawn(&fixture("ok", "red"));
    w.loaded();
    let reply = w.cook(CookJob {
        restore: Some(carry("okfake", 1)),
        ..job(1, 2, 2)
    });
    assert_eq!(reply.restore, RestoreOutcome::Applied);
    assert_eq!(state_values(&reply), vec![5.0, 0.0]);
    let reply = w.cook(CookJob {
        restore: Some(carry("other", 1)),
        ..job(2, 2, 2)
    });
    assert_eq!(
        reply.restore,
        RestoreOutcome::Skipped(CarrySkip::NameChanged)
    );
    let reply = w.cook(CookJob {
        restore: Some(carry("okfake", 2)),
        ..job(3, 2, 2)
    });
    assert_eq!(
        reply.restore,
        RestoreOutcome::Skipped(CarrySkip::SchemaChanged { from: 2, to: 1 })
    );
    assert_eq!(
        state_values(&reply),
        vec![5.0, 0.0],
        "a skip keeps the state"
    );

    let mut w = Worker::spawn(&fixture("schema2", "red"));
    assert_eq!(w.loaded().schema, 2);
    let reply = w.cook(CookJob {
        restore: Some(carry("okfake", 1)),
        ..job(1, 2, 2)
    });
    assert_eq!(
        reply.restore,
        RestoreOutcome::Skipped(CarrySkip::SchemaChanged { from: 1, to: 2 })
    );
    assert_eq!(state_values(&reply), vec![0.0, 0.0]);

    let mut w = Worker::spawn(&fixture("stateless", "red"));
    assert_eq!(w.loaded().schema, 0);
    let reply = w.cook(CookJob {
        restore: Some(carry("okfake", 0)),
        ..job(1, 2, 2)
    });
    assert_eq!(reply.restore, RestoreOutcome::Skipped(CarrySkip::NoSchema));
    assert_eq!(reply.state, Some(StateCarry::from_values("okfake", 0, &[])));

    let mut w = Worker::spawn(&fixture("reject_restore", "red"));
    w.loaded();
    let reply = w.cook(CookJob {
        restore: Some(carry("okfake", 1)),
        ..job(1, 2, 2)
    });
    assert!(reply.ok, "a rejected restore still cooks: {reply:?}");
    assert_eq!(reply.restore, RestoreOutcome::Rejected);
    assert_eq!(state_values(&reply), vec![0.0, 0.0]);
}

#[test]
fn a_panic_is_reported_and_poisons_the_instance() {
    let mut w = Worker::spawn(&fixture("panic", "red"));
    w.loaded();
    for seq in 1..=2 {
        let reply = w.cook(job(seq, 2, 2));
        assert!(!reply.ok);
        assert!(reply.panicked);
        assert_eq!(reply.error.as_deref(), Some("panel panicked"));
        assert_eq!(reply.frame, None);
        assert_eq!(reply.state, None);
    }
    let (status, log) = w.finish();
    assert_eq!(status.code(), Some(0));
    assert!(log.contains("okfake: cook 1"), "{log}");
    assert!(
        !log.contains("okfake: cook 2"),
        "a poisoned instance is never cooked again:\n{log}"
    );
}

#[test]
fn load_failures_send_copy_and_exit_cleanly() {
    let cases = [
        (
            fixture("badabi", "red"),
            "Built for module ABI 1; the Workbench loads ABI 2.",
        ),
        (
            fixture("noexport", "red"),
            "This library has no gedk_module export.",
        ),
        (
            fixture("nopanel", "red"),
            "The module returned no panel. Its log may say why.",
        ),
    ];
    for (path, copy) in cases {
        let mut w = Worker::spawn(&path);
        assert_eq!(w.recv(), FromWorker::LoadFailed(copy.into()));
        let (status, log) = w.finish();
        assert_eq!(status.code(), Some(0), "{log}");
    }

    let missing = Path::new(env!("CARGO_TARGET_TMPDIR")).join("okfake/no-such-module.so");
    let mut w = Worker::spawn(&missing);
    match w.recv() {
        FromWorker::LoadFailed(text) => {
            assert!(
                text.starts_with("The library could not be loaded: "),
                "{text}"
            )
        }
        other => panic!("expected LoadFailed, got {other:?}"),
    }
}

#[test]
fn module_stdout_lands_in_the_log_not_the_protocol() {
    let mut w = Worker::spawn(&fixture("stdout", "red"));
    w.loaded();
    for seq in 1..=3 {
        assert!(w.cook(job(seq, 3, 3)).ok);
    }
    let (status, log) = w.finish();
    assert_eq!(status.code(), Some(0));
    assert!(log.contains("okfake stdout at load"), "{log}");
    assert!(log.contains("okfake stdout 3"), "{log}");
}

#[test]
fn nan_state_survives_bit_for_bit() {
    let mut w = Worker::spawn(&fixture("nan_state", "red"));
    w.loaded();
    let reply = w.cook(job(1, 2, 2));
    assert!(reply.ok);
    let state = reply.state.expect("saved state");
    assert_eq!(state.bits[2], 0x7ff8_0000_dead_beef);
    assert_eq!(state.bits[3], f64::NEG_INFINITY.to_bits());

    // The same state restores into a fresh worker.
    let mut w = Worker::spawn(&fixture("nan_state", "red"));
    w.loaded();
    let reply = w.cook(CookJob {
        restore: Some(state.clone()),
        ..job(1, 2, 2)
    });
    assert_eq!(reply.restore, RestoreOutcome::Applied);
    assert_eq!(reply.state, Some(state));
}

#[test]
fn a_null_create_is_reported_and_the_worker_stays_up() {
    let mut w = Worker::spawn(&fixture("nullcreate", "red"));
    w.loaded();
    for seq in 1..=2 {
        let reply = w.cook(job(seq, 2, 2));
        assert!(!reply.ok);
        assert_eq!(reply.error.as_deref(), Some("create returned nothing"));
    }
    let (status, _) = w.finish();
    assert_eq!(status.code(), Some(0));
}

#[test]
fn oversized_state_is_dropped_with_a_log_line() {
    let mut w = Worker::spawn(&fixture("bigstate", "red"));
    w.loaded();
    for seq in 1..=2 {
        let reply = w.cook(job(seq, 2, 2));
        assert!(reply.ok);
        assert_eq!(reply.state, None);
    }
    let (_, log) = w.finish();
    let line = "keeps more than 256 state values";
    assert_eq!(log.matches(line).count(), 1, "logged once:\n{log}");
    assert!(log.contains("gedk: "), "{log}");
}

#[test]
fn a_protocol_error_exits_2() {
    let mut w = Worker::spawn(&fixture("ok", "red"));
    w.loaded();
    use std::io::Write;
    // A length over the 1 MiB cap.
    w.control
        .write_all(&u32::MAX.to_le_bytes())
        .expect("write a bad length");
    let (status, log) = w.finish();
    assert_eq!(status.code(), Some(2), "{log}");
}

#[test]
fn a_small_frame_buffer_is_refused() {
    let mut w = Worker::spawn_with_frame(&fixture("ok", "red"), 4096);
    assert_eq!(
        w.recv(),
        FromWorker::LoadFailed("The worker could not open its frame buffer.".into())
    );
    let (status, _) = w.finish();
    assert_eq!(status.code(), Some(2));
}

#[test]
#[cfg(target_os = "linux")]
fn the_worker_disables_core_dumps_and_keeps_only_its_descriptors() {
    let mut w = Worker::spawn(&fixture("ok", "red"));
    w.loaded();
    let pid = w.child.id();

    let limits = std::fs::read_to_string(format!("/proc/{pid}/limits")).expect("limits");
    let core = limits
        .lines()
        .find(|l| l.starts_with("Max core file size"))
        .expect("a core limit line");
    let fields: Vec<&str> = core.split_whitespace().collect();
    assert_eq!(&fields[4..6], ["0", "0"], "{core}");

    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).expect("comm");
    assert_eq!(comm.trim(), "btv-wb-module");

    let mut fds: Vec<i32> = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .expect("fd list")
        .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    fds.sort_unstable();
    // fd 4 is closed once the shared frame buffer is mapped.
    assert_eq!(fds, vec![0, 1, 2, 3]);

    assert!(w.cook(job(1, 1, 1)).ok);
    let (status, _) = w.finish();
    assert_eq!(status.code(), Some(0));
}

/// The worker cannot notice a socket EOF while blocked inside a module. Run a
/// disposable desk so this test can observe the worker after its parent exits.
#[cfg(target_os = "macos")]
#[test]
fn hung_worker_exits_when_its_parent_dies() {
    const CHILD: &str = "GEDK_TEST_HUNG_WORKER";
    if let Some(module) = std::env::var_os(CHILD) {
        let mut w = Worker::spawn(Path::new(&module));
        w.loaded();
        wire::write_msg(&mut w.control, &ToWorker::Cook(job(1, 1, 1))).unwrap();
        w.control
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let err = w.control.read(&mut [0]).unwrap_err();
        assert!(matches!(
            err.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ));
        println!("worker-pid={}", w.child.id());
        // Simulate loss of the desk without Worker::drop killing the worker.
        std::mem::forget(w);
        return;
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "hung_worker_exits_when_its_parent_dies",
            "--nocapture",
        ])
        .env(CHILD, fixture("hang", "red"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let pid: libc::pid_t = stdout
        .split_once("worker-pid=")
        .unwrap()
        .1
        .lines()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while unsafe { libc::kill(pid, 0) } == 0 {
        if Instant::now() >= until {
            unsafe { libc::kill(pid, libc::SIGKILL) };
            panic!("a hung worker survived its parent");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
