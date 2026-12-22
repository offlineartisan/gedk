//! Runs `cargo build` for one module on a `btv-wb-build` thread and streams what happens.
//!
//! The command is `cargo build --manifest-path M -p PKG --lib --message-format=json
//! --target-dir <cache>/target/<hash(workspace_root)> --config 'profile.dev.debug="line-tables-only"'`
//! with `CARGO_*`, `RUSTFLAGS`, `RUSTUP_TOOLCHAIN` and `RUSTC_WRAPPER` removed and
//! `CARGO_TERM_COLOR=never` set. It goes through `t3::run_streaming_spec`, so a cancel sends
//! SIGTERM to cargo's process group.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Instant;

use super::cargo_json::{self, CargoLine, Diagnostic, Level};
use crate::t3::{
    run_streaming_spec, StreamingProcessOutcome, StreamingSpec, DEFAULT_PIPE_DRAIN_GRACE,
    DEFAULT_TERM_GRACE,
};

/// One build to run.
#[derive(Clone, Debug, PartialEq)]
pub struct BuildRequest {
    /// The generation this build belongs to; every event carries it.
    pub gen: u64,
    /// The manifest passed as `--manifest-path`.
    pub manifest: PathBuf,
    /// The package passed as `-p`.
    pub package: String,
    /// The lib target name that identifies the artifact.
    pub lib_name: String,
    /// The `--target-dir`; see [`target_dir_for`].
    pub target_dir: PathBuf,
    /// The workspace root that relative diagnostic paths are joined onto.
    pub workspace_root: PathBuf,
    /// The cargo binary.
    pub cargo: PathBuf,
    /// When true, passes `--offline` to Cargo (enforces the offline-only crate rail).
    pub offline: bool,
}

/// Something a build did. Events of one build arrive in order: `Started`, any number of
/// `Unit` and `Diagnostic`, then exactly one `Finished`.
#[derive(Clone, Debug, PartialEq)]
pub enum BuildEvent {
    /// Cargo is starting.
    Started { gen: u64 },
    /// A unit other than the module finished compiling.
    Unit { gen: u64, name: String },
    /// A diagnostic, de-duplicated within the build and capped at 500.
    Diagnostic { gen: u64, diag: Diagnostic },
    /// The build is over after `ms` milliseconds.
    Finished {
        gen: u64,
        outcome: BuildOutcome,
        ms: u64,
    },
}

/// How a build ended.
#[derive(Clone, Debug, PartialEq)]
pub enum BuildOutcome {
    /// The module's `.so` exists at `artifact`; `fresh` means cargo did not relink it.
    Built { artifact: PathBuf, fresh: bool },
    /// Cargo failed. `stderr_tail` is cargo's stderr (at most 64 KiB, trimmed), always kept
    /// so the UI can show it when no diagnostic arrived, as with manifest errors.
    Failed { errors: usize, stderr_tail: String },
    /// The build was cancelled.
    Cancelled,
    /// Cargo could not be started.
    SpawnError(String),
}

/// A running build. Dropping it does not cancel the build.
#[derive(Debug)]
pub struct BuildHandle {
    /// The build's generation.
    pub gen: u64,
    cancel: Arc<AtomicBool>,
}

impl BuildHandle {
    /// Asks the build to stop; it ends with `BuildOutcome::Cancelled` soon after.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// Starts `req` on a `btv-wb-build` thread and sends its events to `tx`. Send errors are
/// ignored, so a dropped receiver just discards the build's output.
pub fn start_build(req: BuildRequest, tx: mpsc::Sender<BuildEvent>) -> BuildHandle {
    start_waking(req, crate::wake::Wake::default().wrap(tx))
}

pub(super) fn start_waking(req: BuildRequest, tx: crate::wake::Sender<BuildEvent>) -> BuildHandle {
    let cancel = Arc::new(AtomicBool::new(false));
    let handle = BuildHandle {
        gen: req.gen,
        cancel: Arc::clone(&cancel),
    };
    let gen = req.gen;
    let fallback_tx = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("btv-wb-build".into())
        .spawn(move || run_build(&req, &cancel, &tx));
    if let Err(err) = spawned {
        eprintln!("btv-app: workbench build thread did not start: {err}");
        let _ = fallback_tx.send(BuildEvent::Started { gen });
        let _ = fallback_tx.send(BuildEvent::Finished {
            gen,
            outcome: BuildOutcome::SpawnError(format!("Could not start a build thread: {err}")),
            ms: 0,
        });
    }
    handle
}

pub(crate) struct Preparation {
    handle: BuildHandle,
    events: mpsc::Receiver<BuildEvent>,
    ready: usize,
    started: Instant,
    finished: bool,
}

impl Preparation {
    pub fn poll(&mut self) -> bool {
        if self.finished { return false; }
        let before = self.ready;
        loop {
            match self.events.try_recv() {
                Ok(BuildEvent::Unit { .. }) => self.ready += 1,
                Ok(BuildEvent::Finished { .. }) | Err(mpsc::TryRecvError::Disconnected) => {
                    self.finished = true;
                    return true;
                }
                Err(mpsc::TryRecvError::Empty) => return self.ready != before,
                _ => {}
            }
        }
    }

    pub fn label(&self) -> Option<String> {
        (!self.finished).then(|| format!("Preparing GEDK · {} crates ready · {}s", self.ready, self.started.elapsed().as_secs()))
    }
}

impl Drop for Preparation {
    fn drop(&mut self) { self.handle.cancel(); }
}

/// Warm the same profile, features and target directory the sandbox adapter uses.
/// This builds only a generated empty library against the local toolkit. No app
/// source or user workspace is touched. The actual build reports any errors.
pub(crate) fn prewarm(cfg: &super::WorkbenchConfig, ok: PathBuf, wake: crate::wake::Wake) -> Preparation {
    let (tx,events) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let handle = BuildHandle { gen: 0, cancel: cancel.clone() };
    let cargo = cfg.cargo.clone();
    let cache = cfg.cache_dir.clone();
    let _ = std::thread::Builder::new().name("workbench-prewarm".into()).spawn(move || -> std::io::Result<()> {
        let checkout = super::project::checkout_of(&ok);
        let dir = tempfile::tempdir()?;
        let manifest = dir.path().join("Cargo.toml");
        std::fs::write(&manifest, format!(r#"[workspace]
[package]
name = "workbench-prewarm"
version = "0.0.0"
edition = "2024"
[lib]
path = "lib.rs"
crate-type = ["cdylib"]
[dependencies]
gedk = {{ path = {} }}
"#,super::adapter::toml_str(&ok.to_string_lossy())))?;
        std::fs::write(dir.path().join("lib.rs"), "")?;
        if checkout.join("Cargo.lock").exists() {
            std::fs::copy(checkout.join("Cargo.lock"),dir.path().join("Cargo.lock"))?;
        }
        let req = BuildRequest {gen:0, cargo, manifest, package:"workbench-prewarm".into(),
            lib_name:"workbench_prewarm".into(),workspace_root: dir.path().to_owned(),
            target_dir: target_dir_for(&cache,&checkout), offline:true};
        run_build(&req,&cancel,&wake.wrap(tx));
        Ok(())
    });
    Preparation {handle, events, ready:0, started:Instant::now(), finished:false}
}

/// Returns the cargo arguments for `req`, in order, without the binary.
pub fn cargo_args(req: &BuildRequest) -> Vec<String> {
    let mut args = vec![
        "build".into(),
        "--manifest-path".into(),
        req.manifest.display().to_string(),
        "-p".into(),
        req.package.clone(),
        "--lib".into(),
        "--message-format=json".into(),
        "--target-dir".into(),
        req.target_dir.display().to_string(),
        "--config".into(),
        r#"profile.dev.debug="line-tables-only""#.into(),
        "--config".into(),
        r#"profile.dev.package."*".opt-level=2"#.into(),
    ];
    if req.offline {
        args.push("--offline".into());
    }
    args
}

/// Variables removed by name besides every `CARGO_*`: what `cargo run` or a rustup proxy may
/// leave in the desk's environment and that would change how the module builds.
const SCRUBBED: [&str; 5] = [
    "CARGO",
    "RUSTFLAGS",
    "RUSTUP_TOOLCHAIN",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
];

/// Returns the names to remove from an environment with variable names `names` before
/// running cargo: every `CARGO_*` except `CARGO_HOME`, plus [`SCRUBBED`]. `CARGO_HOME` stays
/// because it says where the registry cache is, not how to build.
pub fn scrubbed_env(names: impl IntoIterator<Item = OsString>) -> Vec<String> {
    let mut out: Vec<String> = names
        .into_iter()
        .filter_map(|n| n.into_string().ok())
        .filter(|n| {
            (n.starts_with("CARGO_") && n != "CARGO_HOME") || SCRUBBED.contains(&n.as_str())
        })
        .collect();
    for name in SCRUBBED {
        if !out.iter().any(|n| n == name) {
            out.push(name.to_owned());
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Returns the spec that runs cargo with `args` in `cwd` under the scrubbed environment.
pub(crate) fn cargo_spec(cargo: &Path, args: Vec<String>, cwd: Option<PathBuf>) -> StreamingSpec {
    StreamingSpec {
        binary: cargo.to_path_buf(),
        args,
        // Cargo reads `.cargo/config.toml` from the working directory up, not from the
        // manifest, so the project's own config only applies when cargo runs inside it.
        cwd,
        env_remove: scrubbed_env(std::env::vars_os().map(|(k, _)| k)),
        env_set: vec![("CARGO_TERM_COLOR".into(), "never".into())],
        stderr_tail: true,
    }
}

/// What the stdout callback learned, kept apart so the outcome logic is testable.
#[derive(Debug, Default)]
struct Progress {
    diagnostics: Vec<Diagnostic>,
    errors: usize,
    artifact: Option<(PathBuf, bool)>,
    finished: Option<bool>,
}

impl Progress {
    /// Folds one cargo line in and returns the event to send for it, if any.
    fn take(&mut self, line: CargoLine, gen: u64) -> Option<BuildEvent> {
        match line {
            CargoLine::Diagnostic(d) => {
                let is_error = d.level == Level::Error;
                if cargo_json::push_unique(&mut self.diagnostics, d.clone()) {
                    if is_error {
                        self.errors += 1;
                    }
                    Some(BuildEvent::Diagnostic { gen, diag: d })
                } else {
                    // Past the cap the list stops growing but errors still count, so the
                    // status line never claims fewer errors than cargo saw.
                    if is_error && self.diagnostics.len() >= cargo_json::MAX_DIAGNOSTICS {
                        self.errors += 1;
                    }
                    None
                }
            }
            CargoLine::Artifact { path, fresh } => {
                self.artifact = Some((path, fresh));
                None
            }
            CargoLine::Unit(name) => Some(BuildEvent::Unit { gen, name }),
            CargoLine::Finished { success } => {
                self.finished = Some(success);
                None
            }
        }
    }

    /// Returns the build's outcome for cargo's `exit` and `cancelled` flag.
    fn outcome(
        self,
        exit: StreamingProcessOutcome,
        cancelled: bool,
        lib_name: &str,
    ) -> BuildOutcome {
        if cancelled {
            return BuildOutcome::Cancelled;
        }
        match exit {
            StreamingProcessOutcome::Interrupted => BuildOutcome::Cancelled,
            StreamingProcessOutcome::SpawnError(msg) => BuildOutcome::SpawnError(msg),
            StreamingProcessOutcome::Exited { exit_code, stderr } => {
                match (exit_code, self.artifact) {
                    (Some(0), Some((artifact, fresh))) if self.finished != Some(false) => {
                        BuildOutcome::Built { artifact, fresh }
                    }
                    (Some(0), _) => BuildOutcome::Failed {
                        errors: self.errors,
                        stderr_tail: join_note(
                            &stderr,
                            &format!(
                                "Cargo finished without building lib{lib_name}{}. The lib needs crate-type = [\"cdylib\"].", std::env::consts::DLL_SUFFIX
                            ),
                        ),
                    },
                    _ => BuildOutcome::Failed {
                        errors: self.errors,
                        stderr_tail: stderr,
                    },
                }
            }
        }
    }
}

fn join_note(stderr: &str, note: &str) -> String {
    if stderr.trim().is_empty() {
        note.to_owned()
    } else {
        format!("{}\n{note}", stderr.trim_end())
    }
}

fn run_build(req: &BuildRequest, cancel: &AtomicBool, tx: &crate::wake::Sender<BuildEvent>) {
    let started = Instant::now();
    let gen = req.gen;
    let _ = tx.send(BuildEvent::Started { gen });
    let cwd = req
        .manifest
        .parent()
        .filter(|p| p.is_dir())
        .map(Path::to_path_buf);
    let spec = cargo_spec(&req.cargo, cargo_args(req), cwd);
    let mut progress = Progress::default();
    let exit = run_streaming_spec(
        &spec,
        &[],
        cancel,
        DEFAULT_TERM_GRACE,
        DEFAULT_PIPE_DRAIN_GRACE,
        |line| {
            if let Some(parsed) = cargo_json::parse_line(line, &req.workspace_root, &req.lib_name) {
                if let Some(event) = progress.take(parsed, gen) {
                    let _ = tx.send(event);
                }
            }
            !cancel.load(Ordering::SeqCst)
        },
    );
    let outcome = progress.outcome(exit, cancel.load(Ordering::SeqCst), &req.lib_name);
    let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let _ = tx.send(BuildEvent::Finished { gen, outcome, ms });
}

/// Returns `<cache_dir>/target/<path_hash(workspace_root)>`, one target dir per workspace so
/// every module in a workspace shares one gedk build.
pub fn target_dir_for(cache_dir: &Path, workspace_root: &Path) -> PathBuf {
    cache_dir.join("target").join(path_hash(workspace_root))
}

/// Returns a stable 16-hex-digit FNV-1a hash of a path's bytes, for cache directory names.
pub fn path_hash(p: &Path) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in p.as_os_str().as_encoded_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    fn temp(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "btv-wb-build-{label}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn request(dir: &Path, cargo: PathBuf) -> BuildRequest {
        BuildRequest {
            gen: 7,
            manifest: dir.join("Cargo.toml"),
            package: "probe-mod".into(),
            lib_name: "probe_mod".into(),
            target_dir: dir.join("tgt"),
            workspace_root: PathBuf::from("/work/probe"),
            cargo,
            offline: false,
        }
    }

    /// Writes a fake cargo that prints `stdout_file`, then `stderr_text` to stderr, and exits
    /// with `code`; with `sleep` it first waits that many seconds.
    fn fake_cargo(
        dir: &Path,
        stdout_file: &str,
        stderr_text: &str,
        code: i32,
        sleep: u32,
    ) -> PathBuf {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workbench");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" > '{args}'\nenv > '{env}'\npwd > '{cwd}'\nsleep {sleep}\ncat '{out}'\nprintf '%s' '{err}' >&2\nexit {code}\n",
            args = dir.join("args").display(),
            env = dir.join("env").display(),
            cwd = dir.join("cwd").display(),
            out = fixtures.join(stdout_file).display(),
            err = stderr_text,
        );
        let path = dir.join("cargo");
        std::fs::write(&path, script).expect("write fake cargo");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    fn collect(rx: &mpsc::Receiver<BuildEvent>) -> Vec<BuildEvent> {
        let mut events = Vec::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(20)) {
                Ok(e) => {
                    let done = matches!(e, BuildEvent::Finished { .. });
                    events.push(e);
                    if done {
                        return events;
                    }
                }
                Err(err) => panic!("build did not finish: {err}; got {events:?}"),
            }
        }
    }

    fn outcome(events: &[BuildEvent]) -> &BuildOutcome {
        match events.last() {
            Some(BuildEvent::Finished {
                outcome, gen: 7, ..
            }) => outcome,
            other => panic!("last event {other:?}"),
        }
    }

    #[test]
    fn args_are_the_designed_command() {
        let req = request(Path::new("/w"), PathBuf::from("cargo"));
        assert_eq!(
            cargo_args(&req),
            [
                "build",
                "--manifest-path",
                "/w/Cargo.toml",
                "-p",
                "probe-mod",
                "--lib",
                "--message-format=json",
                "--target-dir",
                "/w/tgt",
                "--config",
                "profile.dev.debug=\"line-tables-only\"",
                "--config",
                "profile.dev.package.\"*\".opt-level=2",
            ]
        );
    }

    #[test]
    fn env_scrub_keeps_cargo_home_and_unrelated_names() {
        let names = [
            "CARGO_HOME",
            "CARGO_TARGET_DIR",
            "CARGO_PKG_NAME",
            "PATH",
            "RUSTFLAGS",
            "HOME",
        ]
        .map(OsString::from);
        let out = scrubbed_env(names);
        assert!(out.contains(&"CARGO_TARGET_DIR".to_owned()));
        assert!(out.contains(&"CARGO_PKG_NAME".to_owned()));
        assert!(out.contains(&"RUSTUP_TOOLCHAIN".to_owned()));
        assert!(out.contains(&"RUSTC_WRAPPER".to_owned()));
        assert!(!out.contains(&"CARGO_HOME".to_owned()));
        assert!(!out.contains(&"PATH".to_owned()));
        assert_eq!(out.iter().filter(|n| *n == "RUSTFLAGS").count(), 1);
    }

    #[test]
    fn target_dirs_are_per_workspace() {
        let a = target_dir_for(Path::new("/c"), Path::new("/w/a"));
        let b = target_dir_for(Path::new("/c"), Path::new("/w/b"));
        assert_ne!(a, b);
        assert!(a.starts_with("/c/target"));
        assert_eq!(path_hash(Path::new("/w/a")).len(), 16);
    }

    #[test]
    fn a_successful_build_streams_and_finds_the_artifact() {
        let dir = temp("ok");
        std::fs::write(dir.join("Cargo.toml"), "").expect("manifest");
        let cargo = fake_cargo(&dir, "cargo-success.jsonl", "   Compiling probe-mod", 0, 0);
        let (tx, rx) = mpsc::channel();
        let _handle = start_build(request(&dir, cargo), tx);
        let events = collect(&rx);
        assert_eq!(events[0], BuildEvent::Started { gen: 7 });
        assert!(events.contains(&BuildEvent::Unit {
            gen: 7,
            name: "probe-dep".into()
        }));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, BuildEvent::Diagnostic { .. }))
                .count(),
            1
        );
        assert_eq!(
            outcome(&events),
            &BuildOutcome::Built {
                artifact: PathBuf::from("/work/tgt/debug/libprobe_mod.so"),
                fresh: false
            }
        );
        let env = std::fs::read_to_string(dir.join("env")).expect("env");
        assert!(env.lines().any(|l| l == "CARGO_TERM_COLOR=never"));
        assert!(!env.lines().any(|l| l.starts_with("RUSTFLAGS=")));
        assert!(!env.lines().any(|l| l.starts_with("CARGO_PKG_NAME=")));
        let cwd = std::fs::read_to_string(dir.join("cwd")).expect("cwd");
        assert_eq!(
            Path::new(cwd.trim()),
            dir.canonicalize().expect("canonical")
        );
        let args = std::fs::read_to_string(dir.join("args")).expect("args");
        assert!(args.contains("--message-format=json"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_build_counts_errors_and_keeps_stderr() {
        let dir = temp("err");
        let cargo = fake_cargo(
            &dir,
            "cargo-errors.jsonl",
            "error: could not compile `probe-mod` (lib) due to 2 previous errors",
            101,
            0,
        );
        let (tx, rx) = mpsc::channel();
        let _handle = start_build(request(&dir, cargo), tx);
        let events = collect(&rx);
        match outcome(&events) {
            BuildOutcome::Failed {
                errors,
                stderr_tail,
            } => {
                assert_eq!(*errors, 2);
                assert!(stderr_tail.contains("could not compile"));
            }
            other => panic!("unexpected {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_manifest_error_has_no_json_and_keeps_stderr() {
        let dir = temp("manifest");
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workbench");
        let stderr =
            std::fs::read_to_string(fixtures.join("cargo-manifest-error.stderr")).expect("fixture");
        // The recorded stderr has no single quotes, so it embeds in the shell script as is.
        assert!(!stderr.contains('\''));
        // An absolute path replaces the fixtures dir in the join, so stdout stays empty.
        let cargo = fake_cargo(&dir, "/dev/null", &stderr, 101, 0);
        let (tx, rx) = mpsc::channel();
        let _handle = start_build(request(&dir, cargo), tx);
        let events = collect(&rx);
        assert_eq!(events.len(), 2, "{events:?}");
        match outcome(&events) {
            BuildOutcome::Failed {
                errors: 0,
                stderr_tail,
            } => {
                assert!(stderr_tail.contains("string values must be quoted"));
            }
            other => panic!("unexpected {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_stops_a_running_build() {
        let dir = temp("cancel");
        let cargo = fake_cargo(&dir, "cargo-success.jsonl", "", 0, 30);
        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        let handle = start_build(request(&dir, cargo), tx);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)),
            Ok(BuildEvent::Started { gen: 7 })
        );
        std::thread::sleep(Duration::from_millis(100));
        handle.cancel();
        let events = collect(&rx);
        assert_eq!(outcome(&events), &BuildOutcome::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_cargo_is_a_spawn_error() {
        let dir = temp("spawn");
        let (tx, rx) = mpsc::channel();
        let _handle = start_build(request(&dir, dir.join("no-such-cargo")), tx);
        let events = collect(&rx);
        assert!(matches!(outcome(&events), BuildOutcome::SpawnError(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn success_without_a_cdylib_is_a_failure_with_a_reason() {
        let p = Progress::default();
        let out = p.outcome(
            StreamingProcessOutcome::Exited {
                exit_code: Some(0),
                stderr: String::new(),
            },
            false,
            "probe_mod",
        );
        match out {
            BuildOutcome::Failed {
                errors: 0,
                stderr_tail,
            } => {
                assert!(
                    stderr_tail.contains(&format!("libprobe_mod{}", std::env::consts::DLL_SUFFIX))
                );
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn cargo_args_enforces_offline_flag_only_when_requested() {
        let dir = PathBuf::from("/tmp/wb-offline-test");
        let mut req = request(&dir, PathBuf::from("cargo"));
        req.offline = false;
        assert!(!cargo_args(&req).iter().any(|a| a == "--offline"));
        req.offline = true;
        assert!(cargo_args(&req).iter().any(|a| a == "--offline"));
    }
}
