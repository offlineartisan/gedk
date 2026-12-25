//! Minimal supervised subprocess runner and `t3 project add` helper used by the Workbench.

use std::fmt;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_MUTATION_TIMEOUT: Duration = Duration::from_secs(25);
pub const DEFAULT_TERM_GRACE: Duration = Duration::from_millis(600);
pub const DEFAULT_PIPE_DRAIN_GRACE: Duration = Duration::from_millis(150);

#[derive(Debug, Clone)]
pub struct T3Client {
    pub binary: PathBuf,
    pub t3_home: Option<PathBuf>,
    pub read_timeout: Duration,
    pub mutation_timeout: Duration,
    pub term_grace: Duration,
    pub pipe_drain_grace: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum T3Error {
    SpawnFailed {
        binary: String,
        message: String,
    },
    TimedOut {
        command: String,
        timeout_ms: u64,
    },
    NonZeroExit {
        command: String,
        code: Option<i32>,
        stderr: String,
    },
}

impl fmt::Display for T3Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            T3Error::SpawnFailed { binary, message } => {
                write!(f, "failed to launch t3 ({binary}): {message}")
            }
            T3Error::TimedOut {
                command,
                timeout_ms,
            } => {
                write!(f, "t3 {command} timed out after {timeout_ms} ms")
            }
            T3Error::NonZeroExit {
                command,
                code,
                stderr,
            } => {
                let first_line = stderr.lines().next().unwrap_or("no error output").trim();
                match code {
                    Some(c) => write!(f, "t3 {command} exited {c}: {first_line}"),
                    None => write!(f, "t3 {command} terminated by signal: {first_line}"),
                }
            }
        }
    }
}

impl std::error::Error for T3Error {}

#[derive(Debug, Clone)]
struct BinaryOutput {
    success: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl T3Client {
    pub fn new(binary: PathBuf, t3_home: Option<PathBuf>) -> Self {
        Self {
            binary,
            t3_home,
            read_timeout: DEFAULT_READ_TIMEOUT,
            mutation_timeout: DEFAULT_MUTATION_TIMEOUT,
            term_grace: DEFAULT_TERM_GRACE,
            pipe_drain_grace: DEFAULT_PIPE_DRAIN_GRACE,
        }
    }

    /// `t3 project add [--base-dir <t3_home>] <dir>`
    ///
    /// Registers a workspace folder as a T3 Code project. Succeeds idempotently if an active
    /// project already exists for `dir`.
    pub fn project_add(&self, dir: &Path) -> Result<(), T3Error> {
        let dir_str = dir.to_string_lossy().into_owned();
        let base_dir = self
            .t3_home
            .as_ref()
            .map(|h| h.to_string_lossy().into_owned());
        let mut args: Vec<&str> = vec!["project", "add"];
        if let Some(ref home) = base_dir {
            args.push("--base-dir");
            args.push(home.as_str());
        }
        args.push(dir_str.as_str());
        match self.run_binary_raw(&self.binary, &args, self.mutation_timeout) {
            Ok(_) => Ok(()),
            Err(T3Error::NonZeroExit { ref stderr, .. })
                if is_project_already_exists_error(stderr) =>
            {
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    fn run_binary_raw(
        &self,
        binary: &Path,
        args: &[&str],
        timeout: Duration,
    ) -> Result<String, T3Error> {
        let out = self.run_binary_output(binary, args, timeout)?;
        if !out.success {
            let stderr_text = out.stderr.trim().to_string();
            let stdout_text = out.stdout.trim().to_string();
            let msg = if !stderr_text.is_empty() {
                stderr_text
            } else {
                stdout_text
            };
            return Err(T3Error::NonZeroExit {
                command: args.join(" "),
                code: out.code,
                stderr: msg,
            });
        }
        Ok(out.stdout)
    }

    fn run_binary_output(
        &self,
        binary: &Path,
        args: &[&str],
        timeout: Duration,
    ) -> Result<BinaryOutput, T3Error> {
        let mut cmd = Command::new(binary);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        // SAFETY: `libc::signal(..., SIG_DFL)` is async-signal-safe. Resetting inherited
        // `SIG_IGN` dispositions ensures child wrappers can signal their own helpers.
        unsafe {
            cmd.pre_exec(|| {
                for sig in [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM] {
                    libc::signal(sig, libc::SIG_DFL);
                }
                Ok(())
            });
        }
        if let Some(home) = &self.t3_home {
            cmd.env("T3CODE_HOME", home);
        }

        let command = args.join(" ");
        let deadline = Instant::now() + timeout;
        let mut child = spawn_with_etxtbsy_retry(&mut cmd, binary, deadline)?;

        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();
        if let Some(ref p) = stdout_pipe {
            set_nonblocking(p.as_raw_fd());
        }
        if let Some(ref p) = stderr_pipe {
            set_nonblocking(p.as_raw_fd());
        }

        let mut stdout_bytes = Vec::new();
        let mut stderr_bytes = Vec::new();
        let mut stdout_eof = stdout_pipe.is_none();
        let mut stderr_eof = stderr_pipe.is_none();

        let mut exit_status = None;
        let mut pipe_deadline: Option<Instant> = None;

        loop {
            let now = Instant::now();
            let active_deadline = match pipe_deadline {
                Some(pd) => pd.min(deadline),
                None => deadline,
            };

            let wait_ms = active_deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(20))
                .as_millis() as i32;

            poll_and_drain(
                &mut stdout_pipe,
                &mut stdout_eof,
                &mut stdout_bytes,
                &mut stderr_pipe,
                &mut stderr_eof,
                &mut stderr_bytes,
                wait_ms,
            );

            if exit_status.is_none() {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        exit_status = Some(status);
                        pipe_deadline = Some(Instant::now() + self.pipe_drain_grace);
                    }
                    Ok(None) => {}
                    Err(err) => {
                        terminate_process_group(&mut child, self.term_grace);
                        drop(stdout_pipe);
                        drop(stderr_pipe);
                        return Err(T3Error::SpawnFailed {
                            binary: binary.display().to_string(),
                            message: err.to_string(),
                        });
                    }
                }
            }

            if exit_status.is_some() && stdout_eof && stderr_eof {
                break;
            }

            if let Some(pd) = pipe_deadline {
                if Instant::now() >= pd {
                    let pgid = child.id() as libc::pid_t;
                    if pgid > 0 {
                        cleanup_lingering_group(pgid, Duration::from_millis(80));
                    }
                    break;
                }
            }

            if Instant::now() >= deadline {
                terminate_process_group(&mut child, self.term_grace);
                drop(stdout_pipe);
                drop(stderr_pipe);
                return Err(T3Error::TimedOut {
                    command,
                    timeout_ms: timeout.as_millis() as u64,
                });
            }
        }

        drop(stdout_pipe);
        drop(stderr_pipe);

        let status = match exit_status {
            Some(s) => s,
            None => {
                terminate_process_group(&mut child, self.term_grace);
                return Err(T3Error::TimedOut {
                    command,
                    timeout_ms: timeout.as_millis() as u64,
                });
            }
        };

        Ok(BinaryOutput {
            success: status.success(),
            code: status.code(),
            stdout: String::from_utf8_lossy(&stdout_bytes).into_owned(),
            stderr: String::from_utf8_lossy(&stderr_bytes).into_owned(),
        })
    }
}

fn spawn_with_etxtbsy_retry(
    cmd: &mut Command,
    binary: &Path,
    deadline: Instant,
) -> Result<Child, T3Error> {
    const MAX_RETRIES: u32 = 10;
    let mut backoff_ms = 5u64;
    for attempt in 0..=MAX_RETRIES {
        match cmd.spawn() {
            Ok(child) => return Ok(child),
            Err(err)
                if attempt < MAX_RETRIES
                    && (err.raw_os_error() == Some(libc::ETXTBSY)
                        || err.kind() == std::io::ErrorKind::ExecutableFileBusy) =>
            {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(T3Error::SpawnFailed {
                        binary: binary.display().to_string(),
                        message: err.to_string(),
                    });
                }
                std::thread::sleep(remaining.min(Duration::from_millis(backoff_ms)));
                backoff_ms = (backoff_ms * 2).min(50);
            }
            Err(err) => {
                return Err(T3Error::SpawnFailed {
                    binary: binary.display().to_string(),
                    message: err.to_string(),
                });
            }
        }
    }
    unreachable!("loop returns on final attempt")
}

fn set_nonblocking(fd: libc::c_int) {
    // SAFETY: fcntl on an owned valid pipe fd.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

fn poll_and_drain(
    stdout_pipe: &mut Option<std::process::ChildStdout>,
    stdout_eof: &mut bool,
    stdout_bytes: &mut Vec<u8>,
    stderr_pipe: &mut Option<std::process::ChildStderr>,
    stderr_eof: &mut bool,
    stderr_bytes: &mut Vec<u8>,
    timeout_ms: i32,
) {
    let mut fds: [libc::pollfd; 2] = [
        libc::pollfd {
            fd: -1,
            events: 0,
            revents: 0,
        },
        libc::pollfd {
            fd: -1,
            events: 0,
            revents: 0,
        },
    ];
    let mut count = 0usize;
    let mut out_idx = None;
    let mut err_idx = None;

    if !*stdout_eof {
        if let Some(ref p) = stdout_pipe {
            fds[count] = libc::pollfd {
                fd: p.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            out_idx = Some(count);
            count += 1;
        }
    }
    if !*stderr_eof {
        if let Some(ref p) = stderr_pipe {
            fds[count] = libc::pollfd {
                fd: p.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            err_idx = Some(count);
            count += 1;
        }
    }

    if count == 0 {
        if timeout_ms > 0 {
            std::thread::sleep(Duration::from_millis(timeout_ms as u64));
        }
        return;
    }

    // SAFETY: fds[..count] contains valid owned pipe descriptors.
    let rc = unsafe { libc::poll(fds.as_mut_ptr(), count as libc::nfds_t, timeout_ms) };
    if rc <= 0 {
        return;
    }

    if let Some(i) = out_idx {
        if fds[i].revents != 0 {
            if let Some(ref mut pipe) = stdout_pipe {
                drain_nonblocking(pipe, stdout_bytes, stdout_eof);
            }
        }
    }
    if let Some(i) = err_idx {
        if fds[i].revents != 0 {
            if let Some(ref mut pipe) = stderr_pipe {
                drain_nonblocking(pipe, stderr_bytes, stderr_eof);
            }
        }
    }
}

fn drain_nonblocking<R: Read>(reader: &mut R, dst: &mut Vec<u8>, eof: &mut bool) {
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => {
                *eof = true;
                break;
            }
            Ok(n) => dst.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                *eof = true;
                break;
            }
        }
    }
}

fn drain_nonblocking_bounded<R: Read>(
    reader: &mut R,
    dst: &mut Vec<u8>,
    eof: &mut bool,
    budget: usize,
    cap: Option<usize>,
) {
    let mut chunk = [0u8; 8192];
    let mut drained = 0usize;
    while drained < budget {
        let want = (budget - drained).min(chunk.len());
        match reader.read(&mut chunk[..want]) {
            Ok(0) => {
                *eof = true;
                break;
            }
            Ok(n) => {
                drained += n;
                match cap {
                    Some(max_bytes) => {
                        if dst.len() < max_bytes {
                            let take = (max_bytes - dst.len()).min(n);
                            dst.extend_from_slice(&chunk[..take]);
                        }
                    }
                    None => dst.extend_from_slice(&chunk[..n]),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                *eof = true;
                break;
            }
        }
    }
}

fn terminate_process_group(child: &mut Child, term_grace: Duration) {
    let pid = child.id() as libc::pid_t;
    if pid <= 0 {
        let _ = child.kill();
        let _ = child.wait();
        return;
    }

    let mut reaped = false;
    // SAFETY: pid is our live child process spawned in its own process group.
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }

    let grace_deadline = Instant::now() + term_grace;
    while Instant::now() < grace_deadline {
        if !reaped && matches!(child.try_wait(), Ok(Some(_))) {
            reaped = true;
        }
        if reaped && !process_group_alive(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    cleanup_lingering_group(pid, Duration::from_millis(120));

    if !reaped {
        let _ = child.wait();
    }
}

fn process_group_alive(pgid: libc::pid_t) -> bool {
    if pgid <= 0 {
        return false;
    }
    // SAFETY: signal 0 only probes whether any process exists in process group `pgid`.
    unsafe { libc::kill(-pgid, 0) == 0 }
}

fn cleanup_lingering_group(pgid: libc::pid_t, term_wait: Duration) {
    if !process_group_alive(pgid) {
        return;
    }
    // SAFETY: pgid is our child's dedicated process group created by process_group(0).
    unsafe {
        libc::kill(-pgid, libc::SIGTERM);
    }
    let deadline = Instant::now() + term_wait;
    while Instant::now() < deadline {
        if !process_group_alive(pgid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    if process_group_alive(pgid) {
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
}

/// Terminal outcome of a supervised streaming child process ([`run_streaming_spec`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StreamingProcessOutcome {
    Exited {
        exit_code: Option<i32>,
        stderr: String,
    },
    Interrupted,
    SpawnError(String),
}

/// What [`run_streaming_spec`] runs: the program, its arguments, and its working directory and
/// environment changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StreamingSpec {
    pub binary: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env_remove: Vec<String>,
    pub env_set: Vec<(String, String)>,
    pub stderr_tail: bool,
}

impl StreamingSpec {
    pub(crate) fn new(binary: &Path, args: &[String]) -> Self {
        Self {
            binary: binary.to_path_buf(),
            args: args.to_vec(),
            ..Self::default()
        }
    }
}

/// Supervise a streaming child process described by `spec` in its own process group.
pub(crate) fn run_streaming_spec<F>(
    spec: &StreamingSpec,
    stdin_bytes: &[u8],
    cancelled: &AtomicBool,
    term_grace: Duration,
    pipe_drain_grace: Duration,
    mut on_stdout_line: F,
) -> StreamingProcessOutcome
where
    F: FnMut(&str) -> bool,
{
    if cancelled.load(Ordering::Relaxed) {
        return StreamingProcessOutcome::Interrupted;
    }

    let binary = spec.binary.as_path();
    let mut cmd = Command::new(binary);
    cmd.args(&spec.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    if let Some(dir) = &spec.cwd {
        cmd.current_dir(dir);
    }
    for name in &spec.env_remove {
        cmd.env_remove(name);
    }
    for (name, value) in &spec.env_set {
        cmd.env(name, value);
    }
    // `pre_exec` makes std fork instead of using `posix_spawn`. On macOS the forked child can
    // crash before exec when several builds start at once, so inherited signals stay as they are.
    #[cfg(not(target_os = "macos"))]
    unsafe {
        cmd.pre_exec(|| {
            for sig in [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM] {
                libc::signal(sig, libc::SIG_DFL);
            }
            Ok(())
        });
    }

    let spawn_deadline = Instant::now() + Duration::from_secs(2);
    let mut child = match spawn_with_etxtbsy_retry(&mut cmd, binary, spawn_deadline) {
        Ok(c) => c,
        Err(err) => return StreamingProcessOutcome::SpawnError(err.to_string()),
    };

    let mut stdin_pipe = child.stdin.take();
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    if let Some(ref p) = stdin_pipe {
        set_nonblocking(p.as_raw_fd());
    }
    if let Some(ref p) = stdout_pipe {
        set_nonblocking(p.as_raw_fd());
    }
    if let Some(ref p) = stderr_pipe {
        set_nonblocking(p.as_raw_fd());
    }

    if stdin_bytes.is_empty() {
        stdin_pipe = None;
    }
    let mut stdin_written = 0usize;
    let mut stdout_pending: Vec<u8> = Vec::new();
    let mut stderr_bytes: Vec<u8> = Vec::new();
    const MAX_STDERR_BYTES: usize = 64 * 1024;
    const MAX_PIPE_BATCH_BYTES: usize = 64 * 1024;
    let mut stdout_eof = stdout_pipe.is_none();
    let mut stderr_eof = stderr_pipe.is_none();
    let mut exit_status = None;
    let mut pipe_deadline: Option<Instant> = None;

    loop {
        if cancelled.load(Ordering::Relaxed) {
            drop(stdin_pipe);
            drop(stdout_pipe);
            drop(stderr_pipe);
            terminate_process_group(&mut child, term_grace);
            return StreamingProcessOutcome::Interrupted;
        }

        let wait_ms = match pipe_deadline {
            Some(pd) => pd
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(25))
                .as_millis() as i32,
            None => 25,
        };

        let mut fds = [
            libc::pollfd {
                fd: -1,
                events: 0,
                revents: 0,
            };
            3
        ];
        let mut count = 0usize;
        let mut in_idx = None;
        let mut out_idx = None;
        let mut err_idx = None;

        if let Some(ref p) = stdin_pipe {
            fds[count] = libc::pollfd {
                fd: p.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            };
            in_idx = Some(count);
            count += 1;
        }
        if !stdout_eof {
            if let Some(ref p) = stdout_pipe {
                fds[count] = libc::pollfd {
                    fd: p.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                out_idx = Some(count);
                count += 1;
            }
        }
        if !stderr_eof {
            if let Some(ref p) = stderr_pipe {
                fds[count] = libc::pollfd {
                    fd: p.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                err_idx = Some(count);
                count += 1;
            }
        }

        if count > 0 {
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), count as libc::nfds_t, wait_ms) };
            if rc > 0 {
                if let Some(i) = in_idx {
                    if fds[i].revents != 0 {
                        if let Some(ref mut pipe) = stdin_pipe {
                            let mut wrote_batch = 0usize;
                            while wrote_batch < MAX_PIPE_BATCH_BYTES {
                                if stdin_written >= stdin_bytes.len() {
                                    stdin_pipe = None;
                                    break;
                                }
                                let rem = (stdin_bytes.len() - stdin_written)
                                    .min(MAX_PIPE_BATCH_BYTES - wrote_batch);
                                match pipe.write(&stdin_bytes[stdin_written..stdin_written + rem]) {
                                    Ok(0) => {
                                        stdin_pipe = None;
                                        break;
                                    }
                                    Ok(n) => {
                                        stdin_written += n;
                                        wrote_batch += n;
                                        if stdin_written >= stdin_bytes.len() {
                                            stdin_pipe = None;
                                            break;
                                        }
                                    }
                                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                                        continue
                                    }
                                    Err(_) => {
                                        stdin_pipe = None;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(i) = out_idx {
                    if fds[i].revents != 0 {
                        if let Some(ref mut pipe) = stdout_pipe {
                            drain_nonblocking_bounded(
                                pipe,
                                &mut stdout_pending,
                                &mut stdout_eof,
                                MAX_PIPE_BATCH_BYTES,
                                None,
                            );
                            if !flush_complete_lines(&mut stdout_pending, &mut on_stdout_line) {
                                drop(stdin_pipe);
                                drop(stdout_pipe);
                                drop(stderr_pipe);
                                terminate_process_group(&mut child, term_grace);
                                return StreamingProcessOutcome::Interrupted;
                            }
                        }
                    }
                }
                if let Some(i) = err_idx {
                    if fds[i].revents != 0 {
                        if let Some(ref mut pipe) = stderr_pipe {
                            if spec.stderr_tail {
                                drain_nonblocking_bounded(
                                    pipe,
                                    &mut stderr_bytes,
                                    &mut stderr_eof,
                                    MAX_PIPE_BATCH_BYTES,
                                    None,
                                );
                                if stderr_bytes.len() > MAX_STDERR_BYTES {
                                    stderr_bytes.drain(..stderr_bytes.len() - MAX_STDERR_BYTES);
                                }
                            } else {
                                drain_nonblocking_bounded(
                                    pipe,
                                    &mut stderr_bytes,
                                    &mut stderr_eof,
                                    MAX_PIPE_BATCH_BYTES,
                                    Some(MAX_STDERR_BYTES),
                                );
                            }
                        }
                    }
                }
            }
        } else if wait_ms > 0 {
            std::thread::sleep(Duration::from_millis(wait_ms as u64));
        }

        if exit_status.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_status = Some(status);
                    stdin_pipe = None;
                    pipe_deadline = Some(Instant::now() + pipe_drain_grace);
                }
                Ok(None) => {}
                Err(err) => {
                    drop(stdin_pipe);
                    drop(stdout_pipe);
                    drop(stderr_pipe);
                    terminate_process_group(&mut child, term_grace);
                    return StreamingProcessOutcome::SpawnError(err.to_string());
                }
            }
        }

        if exit_status.is_some() && stdout_eof && stderr_eof {
            break;
        }

        if let Some(pd) = pipe_deadline {
            if Instant::now() >= pd {
                let pgid = child.id() as libc::pid_t;
                if pgid > 0 {
                    cleanup_lingering_group(pgid, Duration::from_millis(80));
                }
                break;
            }
        }
    }

    if !stdout_pending.is_empty() {
        let line = String::from_utf8_lossy(&stdout_pending);
        let _ = on_stdout_line(&line);
    }

    drop(stdin_pipe);
    drop(stdout_pipe);
    drop(stderr_pipe);

    let exit_code = exit_status.and_then(|s| s.code());
    let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
    StreamingProcessOutcome::Exited { exit_code, stderr }
}

fn flush_complete_lines<F>(pending: &mut Vec<u8>, on_line: &mut F) -> bool
where
    F: FnMut(&str) -> bool,
{
    let mut start = 0usize;
    while let Some(rel) = pending[start..].iter().position(|&b| b == b'\n') {
        let end = start + rel;
        let line = String::from_utf8_lossy(&pending[start..end]);
        if !on_line(&line) {
            return false;
        }
        start = end + 1;
    }
    if start > 0 {
        pending.drain(..start);
    }
    true
}

fn is_project_already_exists_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("projectalreadyexistserror") || lower.contains("already exists")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_spec_sets_cwd_and_env_and_keeps_the_stderr_tail() {
        let dir = std::env::temp_dir().canonicalize().expect("temp dir");
        let mut spec = StreamingSpec::new(
            Path::new("/bin/sh"),
            &[
                "-c".to_owned(),
                "pwd; echo \"set=$GEDK_SPEC_SET removed=${HOME:-gone}\"; \
                 head -c 102400 /dev/zero | tr '\\0' x >&2; echo ' verdict' >&2"
                    .to_owned(),
            ],
        );
        spec.cwd = Some(dir.clone());
        spec.env_remove = vec!["HOME".to_owned()];
        spec.env_set = vec![("GEDK_SPEC_SET".to_owned(), "yes".to_owned())];
        spec.stderr_tail = true;
        let mut lines = Vec::new();
        let outcome = run_streaming_spec(
            &spec,
            &[],
            &AtomicBool::new(false),
            DEFAULT_TERM_GRACE,
            DEFAULT_PIPE_DRAIN_GRACE,
            |l| {
                lines.push(l.to_owned());
                true
            },
        );
        assert_eq!(
            lines,
            [dir.display().to_string(), "set=yes removed=gone".to_owned()]
        );
        match outcome {
            StreamingProcessOutcome::Exited {
                exit_code: Some(0),
                stderr,
            } => {
                assert!(stderr.ends_with("verdict"));
                assert!(stderr.len() <= 64 * 1024);
            }
            other => panic!("unexpected {other:?}"),
        }
        spec.stderr_tail = false;
        match run_streaming_spec(
            &spec,
            &[],
            &AtomicBool::new(false),
            DEFAULT_TERM_GRACE,
            DEFAULT_PIPE_DRAIN_GRACE,
            |_| true,
        ) {
            StreamingProcessOutcome::Exited { stderr, .. } => assert!(!stderr.ends_with("verdict")),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn run_binary_raw_resets_ignored_sighup_for_children() {
        let prev = unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
        let client = T3Client::new(PathBuf::from("/bin/sh"), None);
        let res = client.run_binary_raw(
            Path::new("/bin/sh"),
            // A non-interactive POSIX shell cannot trap a signal ignored on entry.
            &["-c", "trap 'echo caught' HUP; kill -HUP $$"],
            Duration::from_secs(5),
        );
        unsafe {
            libc::signal(libc::SIGHUP, prev);
        }
        assert_eq!(res.expect("sh probe should succeed").trim(), "caught");
    }
}
