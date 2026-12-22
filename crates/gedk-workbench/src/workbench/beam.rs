//! One-click BEAM/Nerves OTP node supervisor for the GEDK Workbench.
//!
//! Exports a Workbench frame's `gedk` crate as an OTP application, compiles its
//! native Rust Port (`mix compile` with shared `CARGO_TARGET_DIR`), and runs the BEAM VM
//! (`mix run --no-halt --no-compile`) connected live to the Workbench's `{:packet, 4}`
//! `LocalSocketBridge` (`BTV_NODE_BUS_SOCK`). Every spawned child runs in its own Unix
//! process group so stopping a node or closing the Workbench reaps both `beam.smp` and its
//! supervised native Rust Port cleanly with zero orphans.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::canvas::AppKey;
use super::template::{self, ExportEntry};
use crate::wake::Wake;

/// Maximum log lines retained per launched BEAM node for Inspect rail display.
pub const MAX_BEAM_LOGS: usize = 64;

/// Lifecycle state of a Workbench-launched BEAM/Nerves OTP node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BeamNodeState {
    Exporting,
    Compiling {
        otp_dir: PathBuf,
    },
    Running {
        otp_dir: PathBuf,
        pid: u32,
        node_name: String,
    },
    Stopped {
        otp_dir: PathBuf,
    },
    Failed {
        message: String,
    },
}

impl BeamNodeState {
    /// Returns true while the node is exporting, compiling, or running.
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Exporting | Self::Compiling { .. } | Self::Running { .. }
        )
    }

    /// Concise status string for the Inspect rail and menu items.
    pub fn short_label(&self) -> String {
        match self {
            Self::Exporting => "exporting…".to_owned(),
            Self::Compiling { .. } => "compiling mix + Rust port…".to_owned(),
            Self::Running { pid, node_name, .. } => format!("running ({node_name}, pid {pid})"),
            Self::Stopped { .. } => "stopped".to_owned(),
            Self::Failed { message } => format!("failed: {message}"),
        }
    }
}

/// Read-only snapshot of one managed BEAM node for the Workbench UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BeamNodeSnapshot {
    pub state: BeamNodeState,
    pub otp_dir: PathBuf,
    pub recent_logs: Vec<String>,
}

/// Parameters for launching a frame as a supervised BEAM/Nerves OTP node.
#[derive(Clone, Debug)]
pub struct BeamNodeLaunchSpec {
    pub key: AppKey,
    pub package: String,
    pub sandbox_dir: PathBuf,
    pub ok_crate: PathBuf,
    pub out_dir: PathBuf,
    pub entry: ExportEntry,
    pub cargo_target_dir: PathBuf,
    pub node_bus_sock: Option<PathBuf>,
    pub mix_bin: PathBuf,
    pub allow_crash_cmd: bool,
}

impl BeamNodeLaunchSpec {
    /// Returns the default `mix` executable path.
    pub fn default_mix_bin() -> PathBuf {
        PathBuf::from("mix")
    }
}

struct SharedNode {
    state: BeamNodeState,
    otp_dir: PathBuf,
    logs: VecDeque<String>,
    dirty: bool,
    active_pgid: Option<i32>,
}

impl SharedNode {
    fn set_state(&mut self, state: BeamNodeState) {
        self.state = state;
        self.dirty = true;
    }

    fn push_log(&mut self, line: String) {
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.is_empty() {
            return;
        }
        if self.logs.len() >= MAX_BEAM_LOGS {
            self.logs.pop_front();
        }
        self.logs.push_back(trimmed.to_owned());
        self.dirty = true;
    }
}

struct ManagedBeamNode {
    shared: Arc<Mutex<SharedNode>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ManagedBeamNode {
    fn request_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let pgid = self
            .shared
            .lock()
            .ok()
            .and_then(|s| s.active_pgid);
        if let Some(pgid) = pgid {
            signal_process_group(pgid, false);
        }
    }

    fn stop_and_join(&mut self) {
        self.request_stop();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Manages one-click BEAM/Nerves OTP nodes launched from the GEDK Workbench.
pub struct BeamNodeManager {
    nodes: HashMap<AppKey, ManagedBeamNode>,
    wake: Wake,
}

impl Default for BeamNodeManager {
    fn default() -> Self {
        Self::new(Wake::default())
    }
}

impl BeamNodeManager {
    /// Creates an empty manager that signals `wake` whenever a node changes state or logs output.
    pub(crate) fn new(wake: Wake) -> Self {
        Self {
            nodes: HashMap::new(),
            wake,
        }
    }

    /// Exports, compiles, and launches the frame described by `spec` as a live BEAM/Nerves node.
    /// Any previously running BEAM node for `spec.key` is stopped first.
    pub fn launch(&mut self, spec: BeamNodeLaunchSpec) {
        self.stop(&spec.key);

        let key = spec.key.clone();
        let shared = Arc::new(Mutex::new(SharedNode {
            state: BeamNodeState::Exporting,
            otp_dir: spec.out_dir.clone(),
            logs: VecDeque::new(),
            dirty: true,
            active_pgid: None,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_shared = Arc::clone(&shared);
        let thread_stop = Arc::clone(&stop);
        let wake = self.wake.clone();
        let thread_name = format!(
            "btv-wb-beam-{}",
            spec.package
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .take(12)
                .collect::<String>()
        );
        let handle = thread::Builder::new()
            .name(thread_name)
            .spawn(move || run_beam_lifecycle(spec, thread_shared, thread_stop, wake))
            .ok();

        self.nodes.insert(
            key,
            ManagedBeamNode {
                shared,
                stop,
                handle,
            },
        );
        self.wake.signal();
    }

    /// Stops any active BEAM node for `key` and reaps its entire process group.
    pub fn stop(&mut self, key: &AppKey) {
        if let Some(node) = self.nodes.get_mut(key) {
            node.stop_and_join();
            if let Ok(mut guard) = node.shared.lock() {
                if guard.state.is_active() {
                    let otp_dir = guard.otp_dir.clone();
                    guard.set_state(BeamNodeState::Stopped { otp_dir });
                }
            }
            self.wake.signal();
        }
    }

    /// Stops and reaps every launched BEAM node.
    pub fn stop_all(&mut self) {
        for node in self.nodes.values() {
            node.request_stop();
        }
        for node in self.nodes.values_mut() {
            node.stop_and_join();
        }
        self.nodes.clear();
    }

    /// Drains dirty flags across all managed nodes and returns true if any state changed.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        for node in self.nodes.values() {
            if let Ok(mut guard) = node.shared.lock() {
                if guard.dirty {
                    guard.dirty = false;
                    changed = true;
                }
            }
        }
        changed
    }

    /// Returns a snapshot of the BEAM node associated with `key`, if any.
    pub fn snapshot(&self, key: &AppKey) -> Option<BeamNodeSnapshot> {
        let node = self.nodes.get(key)?;
        let guard = node.shared.lock().ok()?;
        Some(BeamNodeSnapshot {
            state: guard.state.clone(),
            otp_dir: guard.otp_dir.clone(),
            recent_logs: guard.logs.iter().cloned().collect(),
        })
    }

    /// Returns whether `key` currently has an exporting, compiling, or running BEAM node.
    pub fn is_active(&self, key: &AppKey) -> bool {
        self.snapshot(key)
            .is_some_and(|snap| snap.state.is_active())
    }

    /// Returns the number of currently active (exporting/compiling/running) BEAM nodes.
    pub fn active_count(&self) -> usize {
        self.nodes
            .values()
            .filter(|n| {
                n.shared
                    .lock()
                    .ok()
                    .is_some_and(|g| g.state.is_active())
            })
            .count()
    }
}

impl Drop for BeamNodeManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}

fn run_beam_lifecycle(
    spec: BeamNodeLaunchSpec,
    shared: Arc<Mutex<SharedNode>>,
    stop: Arc<AtomicBool>,
    wake: Wake,
) {
    let set_state = |st: BeamNodeState| {
        if let Ok(mut g) = shared.lock() {
            g.set_state(st);
        }
        wake.signal();
    };
    let push_log = |line: String| {
        if let Ok(mut g) = shared.lock() {
            g.push_log(line);
        }
        wake.signal();
    };

    // 1. Export the Nerves OTP project.
    if let Err(e) = template::export_nerves_otp_app_with_entry(
        &spec.out_dir,
        &spec.package,
        &spec.sandbox_dir,
        &spec.ok_crate,
        spec.entry.clone(),
    ) {
        push_log(format!("export error: {e}"));
        set_state(BeamNodeState::Failed { message: e });
        return;
    }
    if stop.load(Ordering::SeqCst) {
        set_state(BeamNodeState::Stopped {
            otp_dir: spec.out_dir,
        });
        return;
    }

    // 2. Compile Mix + native Rust Port binary into _build/.../priv/.
    set_state(BeamNodeState::Compiling {
        otp_dir: spec.out_dir.clone(),
    });
    if let Err(e) = std::fs::create_dir_all(&spec.cargo_target_dir) {
        let msg = format!("could not create cargo target dir: {e}");
        push_log(msg.clone());
        set_state(BeamNodeState::Failed { message: msg });
        return;
    }

    let mut compile_cmd = Command::new(&spec.mix_bin);
    compile_cmd
        .args(["compile"])
        .current_dir(&spec.out_dir)
        .env("CARGO_TARGET_DIR", &spec.cargo_target_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    configure_process_group(&mut compile_cmd);

    let compile_child = match compile_cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let msg = format!(
                "could not run `{}`: {e} (is Elixir/Mix installed?)",
                spec.mix_bin.display()
            );
            push_log(msg.clone());
            set_state(BeamNodeState::Failed { message: msg });
            return;
        }
    };
    let compile_outcome = supervise_child(compile_child, &shared, &stop, &wake);
    match compile_outcome {
        ChildOutcome::Stopped => {
            set_state(BeamNodeState::Stopped {
                otp_dir: spec.out_dir,
            });
            return;
        }
        ChildOutcome::Exited(code) if code == 0 => {}
        ChildOutcome::Exited(code) => {
            let msg = format!("mix compile exited with status {code}");
            push_log(msg.clone());
            set_state(BeamNodeState::Failed { message: msg });
            return;
        }
        ChildOutcome::Error(msg) => {
            push_log(msg.clone());
            set_state(BeamNodeState::Failed { message: msg });
            return;
        }
    }

    if stop.load(Ordering::SeqCst) {
        set_state(BeamNodeState::Stopped {
            otp_dir: spec.out_dir,
        });
        return;
    }

    // 3. Run the OTP application connected live to Workbench's node-bus.sock.
    let mut run_cmd = Command::new(&spec.mix_bin);
    run_cmd
        .args(["run", "--no-halt", "--no-compile"])
        .current_dir(&spec.out_dir)
        .env("CARGO_TARGET_DIR", &spec.cargo_target_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(ref sock) = spec.node_bus_sock {
        run_cmd.env("BTV_NODE_BUS_SOCK", sock);
    }
    if spec.allow_crash_cmd {
        run_cmd.env("GEDK_ALLOW_CRASH_CMD", "1");
    }
    configure_process_group(&mut run_cmd);

    let run_child = match run_cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let msg = format!("could not launch BEAM node: {e}");
            push_log(msg.clone());
            set_state(BeamNodeState::Failed { message: msg });
            return;
        }
    };
    let pid = run_child.id();
    let node_name = format!("{}@nonode@nohost", spec.package);
    set_state(BeamNodeState::Running {
        otp_dir: spec.out_dir.clone(),
        pid,
        node_name,
    });

    match supervise_child(run_child, &shared, &stop, &wake) {
        ChildOutcome::Stopped | ChildOutcome::Exited(0) => {
            set_state(BeamNodeState::Stopped {
                otp_dir: spec.out_dir,
            });
        }
        ChildOutcome::Exited(code) => {
            let msg = format!("BEAM node exited with status {code}");
            push_log(msg.clone());
            set_state(BeamNodeState::Failed { message: msg });
        }
        ChildOutcome::Error(msg) => {
            push_log(msg.clone());
            set_state(BeamNodeState::Failed { message: msg });
        }
    }
}

enum ChildOutcome {
    Stopped,
    Exited(i32),
    Error(String),
}

fn supervise_child(
    mut child: Child,
    shared: &Arc<Mutex<SharedNode>>,
    stop: &Arc<AtomicBool>,
    wake: &Wake,
) -> ChildOutcome {
    let pgid = child.id() as i32;
    if let Ok(mut g) = shared.lock() {
        g.active_pgid = Some(pgid);
    }

    let stdout_handle = child.stdout.take().map(|out| {
        let s = Arc::clone(shared);
        let w = wake.clone();
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if let Ok(mut g) = s.lock() {
                    g.push_log(line);
                }
                w.signal();
            }
        })
    });
    let stderr_handle = child.stderr.take().map(|err| {
        let s = Arc::clone(shared);
        let w = wake.clone();
        thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if let Ok(mut g) = s.lock() {
                    g.push_log(line);
                }
                w.signal();
            }
        })
    });

    let outcome = loop {
        if stop.load(Ordering::SeqCst) {
            terminate_and_reap(&mut child, pgid);
            break ChildOutcome::Stopped;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                break ChildOutcome::Exited(status.code().unwrap_or(1));
            }
            Ok(None) => thread::sleep(Duration::from_millis(25)),
            Err(e) => {
                terminate_and_reap(&mut child, pgid);
                break ChildOutcome::Error(format!("wait failed: {e}"));
            }
        }
    };

    if let Ok(mut g) = shared.lock() {
        g.active_pgid = None;
    }
    if let Some(h) = stdout_handle {
        let _ = h.join();
    }
    if let Some(h) = stderr_handle {
        let _ = h.join();
    }
    outcome
}

fn terminate_and_reap(child: &mut Child, pgid: i32) {
    signal_process_group(pgid, false);
    let deadline = Instant::now() + Duration::from_millis(350);
    while Instant::now() < deadline {
        if child.try_wait().ok().flatten().is_some() {
            return;
        }
        thread::sleep(Duration::from_millis(15));
    }
    signal_process_group(pgid, true);
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(unix)]
fn configure_process_group(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    unsafe {
        cmd.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(not(unix))]
fn configure_process_group(_cmd: &mut Command) {}

#[cfg(unix)]
fn signal_process_group(pgid: i32, force: bool) {
    if pgid > 0 {
        let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
        unsafe {
            libc::kill(-pgid, sig);
        }
    }
}

#[cfg(not(unix))]
fn signal_process_group(_pgid: i32, _force: bool) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("btv-wb-beam-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if f() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        f()
    }

    #[test]
    fn missing_mix_binary_transitions_cleanly_to_failed() {
        let dir = temp("missing-mix");
        let ok = dir.join("ok");
        std::fs::create_dir_all(&ok).expect("mkdir ok");
        std::fs::write(ok.join("Cargo.toml"), "[package]\nname = \"gedk\"\n")
            .expect("ok manifest");
        let sb = dir.join("sb");
        template::create_sandbox_app(&sb, "demo-node", &ok).expect("sandbox");
        let key = AppKey::new(&sb, "demo-node");

        let mut mgr = BeamNodeManager::default();
        mgr.launch(BeamNodeLaunchSpec {
            key: key.clone(),
            package: "demo-node".to_owned(),
            sandbox_dir: sb.clone(),
            ok_crate: ok,
            out_dir: dir.join("otp"),
            entry: ExportEntry::SandboxCreateApp,
            cargo_target_dir: dir.join("target"),
            node_bus_sock: None,
            mix_bin: dir.join("nonexistent-mix"),
            allow_crash_cmd: false,
        });

        let failed = wait_until(Duration::from_secs(5), || {
            matches!(
                mgr.snapshot(&key).map(|s| s.state),
                Some(BeamNodeState::Failed { .. })
            )
        });
        assert!(failed, "expected Failed state, got {:?}", mgr.snapshot(&key));
        assert!(mgr.poll());
        assert!(!mgr.is_active(&key));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn stop_and_drop_kill_entire_process_group_without_orphans() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp("stop-pgid");
        let ok = dir.join("ok");
        std::fs::create_dir_all(&ok).expect("mkdir ok");
        std::fs::write(ok.join("Cargo.toml"), "[package]\nname = \"gedk\"\n")
            .expect("ok manifest");
        let sb = dir.join("sb");
        template::create_sandbox_app(&sb, "pgid-node", &ok).expect("sandbox");
        let key = AppKey::new(&sb, "pgid-node");

        // Fake `mix` script: succeeds immediately on `compile`, and on `run` spawns a child
        // `sleep` subprocess and records the grandchild PID so we can assert both are reaped.
        let child_pid_file = dir.join("grandchild.pid");
        let fake_mix = dir.join("fake-mix");
        std::fs::write(
            &fake_mix,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"compile\" ]; then\n  echo \"compiled ok\"\n  exit 0\nfi\nsleep 60 &\necho $! > {:?}\necho \"beam running\"\nwait\n",
                child_pid_file.to_string_lossy()
            ),
        )
        .expect("write fake-mix");
        let mut perms = std::fs::metadata(&fake_mix).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_mix, perms).expect("chmod");

        let mut mgr = BeamNodeManager::default();
        mgr.launch(BeamNodeLaunchSpec {
            key: key.clone(),
            package: "pgid-node".to_owned(),
            sandbox_dir: sb.clone(),
            ok_crate: ok,
            out_dir: dir.join("otp"),
            entry: ExportEntry::SandboxCreateApp,
            cargo_target_dir: dir.join("target"),
            node_bus_sock: None,
            mix_bin: fake_mix,
            allow_crash_cmd: false,
        });

        let running = wait_until(Duration::from_secs(5), || {
            matches!(
                mgr.snapshot(&key).map(|s| s.state),
                Some(BeamNodeState::Running { .. })
            ) && child_pid_file.is_file()
        });
        assert!(running, "expected Running state, got {:?}", mgr.snapshot(&key));

        let grandchild_pid: i32 = std::fs::read_to_string(&child_pid_file)
            .expect("read grandchild pid")
            .trim()
            .parse()
            .expect("parse pid");

        mgr.stop(&key);
        assert!(
            matches!(
                mgr.snapshot(&key).map(|s| s.state),
                Some(BeamNodeState::Stopped { .. })
            ),
            "expected Stopped after stop(), got {:?}",
            mgr.snapshot(&key)
        );

        let grandchild_gone = wait_until(Duration::from_secs(2), || unsafe {
            libc::kill(grandchild_pid, 0) != 0
        });
        assert!(
            grandchild_gone,
            "grandchild pid {grandchild_pid} outlived BeamNodeManager::stop()"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
