//! Watches a project's source directories and reports debounced batches of changes.
//!
//! On Linux a `btv-wb-watch` thread uses libc inotify (`IN_NONBLOCK|IN_CLOEXEC`) on every
//! directory under each root, with `CLOSE_WRITE|MOVED_TO|CREATE|DELETE|MOVED_FROM|
//! DELETE_SELF|MOVE_SELF`, adding a watch for each new directory and rescanning on
//! `IN_Q_OVERFLOW`. On macOS, FSEvents delivers recursive changes for the same roots.
//!
//! A directory renamed inside a tree is unwatched under its old path and watched again under
//! the new one, and one moved out stops counting. A root that is missing (a branch switch
//! removed the crate) is waited for: its nearest existing ancestor is watched for the missing
//! name, and the set is rebuilt when it appears.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

/// The debounce the Workbench uses: 150 ms.
pub const DEBOUNCE: Duration = Duration::from_millis(150);

/// The most directories one watcher adds. A project past this is mostly vendored or generated
/// files, and the kernel's per-user watch limit is shared with every other program.
pub const MAX_WATCHED_DIRS: usize = 16_384;

/// A running watch. Dropping it stops the thread.
pub struct Watcher {
    roots: Sender<Vec<PathBuf>>,
    stop: Arc<AtomicBool>,
    // On unsupported platforms nothing sends, but the receiver must read as empty, not disconnected.
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    _events: crate::wake::Sender<()>,
}

impl Watcher {
    /// Starts watching `roots` and returns the watcher and a receiver that gets one `()` per
    /// batch of relevant changes, sent once `debounce` passes with no further change. A root
    /// may be a directory (watched recursively) or a file (its parent is watched and only that
    /// name counts). Missing roots are watched for creation.
    pub fn start(roots: Vec<PathBuf>, debounce: Duration) -> (Watcher, Receiver<()>) {
        Self::start_waking(roots, debounce, Default::default())
    }

    pub(crate) fn start_waking(
        roots: Vec<PathBuf>,
        debounce: Duration,
        wake: crate::wake::Wake,
    ) -> (Watcher, Receiver<()>) {
        let (roots_tx, roots_rx) = mpsc::channel::<Vec<PathBuf>>();
        let (events_tx, events_rx) = wake.channel();
        let stop = Arc::new(AtomicBool::new(false));
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let thread_stop = Arc::clone(&stop);
            let spawned = std::thread::Builder::new()
                .name("btv-wb-watch".into())
                .spawn(move || platform::run(roots, debounce, roots_rx, events_tx, thread_stop));
            if let Err(err) = spawned {
                eprintln!("btv-app: workbench watch thread did not start: {err}");
            }
            (
                Watcher {
                    roots: roots_tx,
                    stop,
                },
                events_rx,
            )
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (roots, debounce, roots_rx);
            (
                Watcher {
                    roots: roots_tx,
                    stop,
                    _events: events_tx,
                },
                events_rx,
            )
        }
    }

    /// Replaces the watched roots. Changes during the switch may be reported once.
    pub fn set_roots(&self, roots: Vec<PathBuf>) {
        let _ = self.roots.send(roots);
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Returns true for paths a change in which never triggers a build: anything under `target/`
/// or `.git/`, and editor droppings named `*.swp`, `*~`, `4913` or `.#*`. Vim's other swap
/// names, `*.swo` and `*.swx`, count as droppings too. Pass a path relative to its watch root,
/// so a project that itself lives under a `target` directory still builds.
pub fn is_ignored(path: &Path) -> bool {
    let in_ignored_dir = path.components().any(|c| match c {
        Component::Normal(n) => n == OsStr::new("target") || n == OsStr::new(".git"),
        _ => false,
    });
    if in_ignored_dir {
        return true;
    }
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    name == "4913"
        || name.starts_with(".#")
        || name.ends_with('~')
        || name.ends_with(".swp")
        || name.ends_with(".swo")
        || name.ends_with(".swx")
}

/// The directories and single files a set of roots stands for.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
#[derive(Debug, Default, PartialEq)]
struct Plan {
    /// Directories watched with everything below them.
    trees: Vec<PathBuf>,
    /// `(parent, file name)` for file roots; only that name counts in the parent.
    files: Vec<(PathBuf, std::ffi::OsString)>,
    /// `(nearest existing ancestor, child name)` for roots that do not exist now. When that
    /// name appears in the ancestor the set is rebuilt, so a root that comes back is watched.
    missing: Vec<(PathBuf, std::ffi::OsString)>,
}

/// Sorts roots into trees and files, dropping trees nested in another. A missing root is
/// waited for under its nearest existing ancestor.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
fn plan(roots: &[PathBuf]) -> Plan {
    let mut trees: Vec<PathBuf> = Vec::new();
    let mut files = Vec::new();
    let mut missing = Vec::new();
    for root in roots {
        let Ok(meta) = std::fs::metadata(root) else {
            if let Some(wait) = nearest_existing(root) {
                if !missing.contains(&wait) {
                    missing.push(wait);
                }
            }
            continue;
        };
        if meta.is_dir() {
            trees.push(root.clone());
        } else if let (Some(parent), Some(name)) = (root.parent(), root.file_name()) {
            files.push((parent.to_path_buf(), name.to_owned()));
        }
    }
    trees.sort();
    trees.dedup();
    let nested: Vec<bool> = trees
        .iter()
        .map(|t| trees.iter().any(|o| o != t && t.starts_with(o)))
        .collect();
    let trees = trees
        .into_iter()
        .zip(nested)
        .filter_map(|(t, n)| (!n).then_some(t))
        .collect();
    Plan {
        trees,
        files,
        missing,
    }
}

/// Returns the nearest existing directory above `path` and the name of the component below
/// it on the way to `path`, which is the name whose appearance there matters.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
fn nearest_existing(path: &Path) -> Option<(PathBuf, std::ffi::OsString)> {
    let ancestor = path.ancestors().skip(1).find(|a| a.is_dir())?;
    let rest = path.strip_prefix(ancestor).ok()?;
    match rest.components().next()? {
        Component::Normal(name) => Some((ancestor.to_path_buf(), name.to_owned())),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher as _};
    use std::time::Instant;

    fn subscribe(
        roots: &[PathBuf],
        changed: mpsc::SyncSender<()>,
    ) -> notify::Result<RecommendedWatcher> {
        // FSEvents reports absolute, canonical paths (including /private/tmp).
        // Resolve the existing prefix even for a temporarily missing crate.
        let roots: Vec<_> = roots
            .iter()
            .filter_map(|root| {
                let base = root.ancestors().find(|p| p.is_dir())?;
                Some(
                    base.canonicalize()
                        .ok()?
                        .join(root.strip_prefix(base).ok()?),
                )
            })
            .collect();
        let plan = plan(&roots);
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            let relevant = match event {
                Err(_) => true,
                Ok(e) => {
                    e.need_rescan()
                        || e.paths.iter().any(|path| {
                            roots.iter().any(|root| {
                                path.strip_prefix(root).is_ok_and(|rel| !is_ignored(rel))
                            })
                        })
                }
            };
            if relevant {
                // Coalesce a burst without blocking the FSEvents callback.
                let _ = changed.try_send(());
            }
        })?;
        let mut paths = watcher.paths_mut();
        let mut dirs = plan.trees;
        dirs.extend(plan.files.into_iter().map(|(parent, _)| parent));
        dirs.extend(plan.missing.into_iter().map(|(parent, _)| parent));
        dirs.sort();
        dirs.dedup();
        for dir in dirs {
            paths.add(&dir, RecursiveMode::Recursive)?;
        }
        paths.commit()?;
        Ok(watcher)
    }

    pub(super) fn run(
        roots: Vec<PathBuf>,
        debounce: Duration,
        roots_rx: Receiver<Vec<PathBuf>>,
        events: crate::wake::Sender<()>,
        stop: Arc<AtomicBool>,
    ) {
        let (tx, rx) = mpsc::sync_channel(1);
        let watch = |roots: &[PathBuf]| {
            subscribe(roots, tx.clone())
                .map_err(|e| eprintln!("gedk: cannot watch project: {e}"))
                .ok()
        };
        let mut _watcher = watch(&roots);
        let mut pending = None::<Instant>;
        let tick = Duration::from_millis(50);
        while !stop.load(Ordering::SeqCst) {
            if let Some(roots) = roots_rx.try_iter().last() {
                _watcher = watch(&roots);
            }
            let wait = pending.map_or(tick, |t| tick.min(debounce.saturating_sub(t.elapsed())));
            if rx.recv_timeout(wait).is_ok() {
                pending = Some(Instant::now());
            } else if pending.is_some_and(|t| t.elapsed() >= debounce) {
                pending = None;
                if events.send(()).is_err() {
                    break;
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use std::collections::HashMap;
    use std::ffi::{CString, OsString};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::time::Instant;

    const MASK: u32 = libc::IN_CLOSE_WRITE
        | libc::IN_MOVED_TO
        | libc::IN_CREATE
        | libc::IN_DELETE
        | libc::IN_MOVED_FROM
        | libc::IN_DELETE_SELF
        | libc::IN_MOVE_SELF
        | libc::IN_ONLYDIR;

    /// How long one `poll` waits, which bounds how late a stop or a root change is noticed.
    const TICK_MS: i32 = 50;

    /// One watched directory.
    struct Entry {
        dir: PathBuf,
        /// The directory relative to its tree root, for [`is_ignored`]; `None` when it is only
        /// the parent of file roots.
        rel: Option<PathBuf>,
        /// File names that count when `rel` is `None`, or in addition to the tree.
        files: Vec<OsString>,
        /// Names of missing roots (or of the directory on the way to one) whose appearance
        /// here rebuilds the watch set.
        pending: Vec<OsString>,
    }

    /// The inotify fd and what each watch descriptor stands for.
    struct State {
        fd: libc::c_int,
        roots: Vec<PathBuf>,
        wds: HashMap<libc::c_int, Entry>,
        full_warned: bool,
    }

    impl State {
        /// Watches `dir` and returns its entry for the caller to give it a role, or `None`
        /// when the limit is reached or the kernel refuses.
        fn watch(&mut self, dir: &Path) -> Option<&mut Entry> {
            if self.wds.len() >= MAX_WATCHED_DIRS {
                if !self.full_warned {
                    self.full_warned = true;
                    eprintln!(
                        "btv-app: workbench watch stopped adding directories at {MAX_WATCHED_DIRS}"
                    );
                }
                return None;
            }
            let c = CString::new(dir.as_os_str().as_bytes()).ok()?;
            // SAFETY: fd is our inotify instance and c is a NUL-terminated path.
            let wd = unsafe { libc::inotify_add_watch(self.fd, c.as_ptr(), MASK) };
            if wd < 0 {
                return None;
            }
            // Adding a directory twice returns the same descriptor, so callers merge roles.
            Some(self.wds.entry(wd).or_insert_with(|| Entry {
                dir: dir.to_path_buf(),
                rel: None,
                files: Vec::new(),
                pending: Vec::new(),
            }))
        }

        /// Watches `dir` as part of a tree, `rel` below its root.
        fn add(&mut self, dir: &Path, rel: PathBuf) -> bool {
            let Some(entry) = self.watch(dir) else {
                return false;
            };
            // The kernel keys a watch by inode, so a directory renamed in place comes back
            // with its old descriptor. The path it was reached by now is the true one; keeping
            // the old one would send every later subdirectory to a path that is gone.
            entry.dir = dir.to_path_buf();
            entry.rel = Some(rel);
            true
        }

        /// Watches `dir` so that `name` appearing there counts as a change.
        fn add_file(&mut self, dir: &Path, name: OsString) {
            if let Some(entry) = self.watch(dir) {
                if !entry.files.contains(&name) {
                    entry.files.push(name);
                }
            }
        }

        /// Watches `dir` so that `name` appearing there rebuilds the set.
        fn add_pending(&mut self, dir: &Path, name: OsString) {
            if let Some(entry) = self.watch(dir) {
                if !entry.pending.contains(&name) {
                    entry.pending.push(name);
                }
            }
        }

        /// Stops watching the tree directories at or below `gone`, which moved away. A
        /// directory that also stands for a file root or a missing root keeps that role.
        fn forget_tree(&mut self, gone: &Path) {
            let mut dropped = Vec::new();
            for (wd, entry) in &mut self.wds {
                if entry.rel.is_none() || !entry.dir.starts_with(gone) {
                    continue;
                }
                if entry.files.is_empty() && entry.pending.is_empty() {
                    dropped.push(*wd);
                } else {
                    entry.rel = None;
                }
            }
            for wd in dropped {
                self.wds.remove(&wd);
                // SAFETY: wd came from inotify_add_watch on this fd.
                unsafe {
                    libc::inotify_rm_watch(self.fd, wd);
                }
            }
        }

        /// Watches `dir` and every directory below it that is not ignored, without following
        /// symlinks, so a link cycle cannot recurse.
        fn add_tree(&mut self, root: &Path, dir: &Path) {
            let mut stack = vec![dir.to_path_buf()];
            while let Some(d) = stack.pop() {
                let rel = d
                    .strip_prefix(root)
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                if !self.add(&d, rel.clone()) {
                    continue;
                }
                let Ok(entries) = std::fs::read_dir(&d) else {
                    continue;
                };
                for e in entries.flatten() {
                    if e.file_type().is_ok_and(|t| t.is_dir())
                        && !is_ignored(&rel.join(e.file_name()))
                    {
                        stack.push(e.path());
                    }
                }
            }
        }

        /// Drops every watch and watches the current roots again.
        fn rescan(&mut self) {
            // A missing root that appears between the plan and its ancestor's watch would be
            // missed, so plan again when one did. A few passes cover a burst of creations.
            for _ in 0..4 {
                for wd in self.wds.keys() {
                    // SAFETY: wd came from inotify_add_watch on this fd.
                    unsafe {
                        libc::inotify_rm_watch(self.fd, *wd);
                    }
                }
                self.wds.clear();
                self.full_warned = false;
                let p = plan(&self.roots);
                for t in &p.trees {
                    self.add_tree(t, t);
                }
                for (parent, name) in p.files {
                    self.add_file(&parent, name);
                }
                let mut appeared = false;
                for (ancestor, name) in p.missing {
                    appeared |= ancestor.join(&name).exists();
                    self.add_pending(&ancestor, name);
                }
                if !appeared {
                    return;
                }
            }
        }

        /// Handles one event and returns whether it is a relevant change and whether the
        /// watch set needs a rescan.
        fn event(&mut self, wd: libc::c_int, mask: u32, name: Option<OsString>) -> (bool, bool) {
            if mask & libc::IN_Q_OVERFLOW != 0 {
                return (true, true);
            }
            if mask & libc::IN_IGNORED != 0 {
                self.wds.remove(&wd);
                return (false, false);
            }
            let Some(entry) = self.wds.get(&wd) else {
                return (false, false);
            };
            if mask & (libc::IN_DELETE_SELF | libc::IN_MOVE_SELF) != 0 {
                // A root that moved or vanished may come back (a branch switch replaces
                // directories), so the whole set is rebuilt after the batch.
                let is_root = entry.rel.as_ref().is_none_or(|r| r.as_os_str().is_empty());
                return (entry.rel.is_some(), is_root);
            }
            let Some(name) = name else {
                return (false, false);
            };
            if mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0 && entry.pending.contains(&name) {
                // A missing root, or a directory on the way to one, is back.
                return (true, true);
            }
            let counts_as_file = entry.files.contains(&name);
            let Some(rel) = entry.rel.clone() else {
                return (counts_as_file, false);
            };
            let rel_path = rel.join(&name);
            if is_ignored(&rel_path) {
                return (counts_as_file, false);
            }
            if mask & libc::IN_ISDIR != 0 && mask & libc::IN_MOVED_FROM != 0 {
                // Renamed or moved out. A rename's MOVED_TO follows and watches it again under
                // the new path; a directory moved out of the tree stops counting.
                let gone = entry.dir.join(&name);
                self.forget_tree(&gone);
                return (true, false);
            }
            if mask & libc::IN_ISDIR != 0 && mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0 {
                let dir = entry.dir.join(&name);
                let root = dir
                    .ancestors()
                    .nth(rel_path.components().count())
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| dir.clone());
                self.add_tree(&root, &dir);
            }
            (true, false)
        }
    }

    impl Drop for State {
        fn drop(&mut self) {
            // SAFETY: fd is our inotify instance, closed exactly once here.
            unsafe {
                libc::close(self.fd);
            }
        }
    }

    pub(super) fn run(
        roots: Vec<PathBuf>,
        debounce: Duration,
        roots_rx: Receiver<Vec<PathBuf>>,
        events: crate::wake::Sender<()>,
        stop: Arc<AtomicBool>,
    ) {
        // SAFETY: inotify_init1 takes only flags.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            eprintln!(
                "btv-app: workbench watch unavailable: {}",
                std::io::Error::last_os_error()
            );
            // Keep the sender alive so the receiver reads as empty until the watcher drops.
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(TICK_MS as u64));
            }
            return;
        }
        let mut state = State {
            fd,
            roots,
            wds: HashMap::new(),
            full_warned: false,
        };
        state.rescan();
        // inotify records are u32-aligned; a u64 array gives that alignment with room for
        // dozens of events per read.
        let mut buf = [0u64; 1024];
        let mut pending_since: Option<Instant> = None;
        let mut rescan_after_batch = false;
        loop {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let mut new_roots = None;
            while let Ok(r) = roots_rx.try_recv() {
                new_roots = Some(r);
            }
            if let Some(r) = new_roots {
                state.roots = r;
                state.rescan();
            }
            let timeout = match pending_since {
                Some(t) => {
                    let left = debounce.saturating_sub(t.elapsed());
                    (left.as_millis() as i32).clamp(0, TICK_MS)
                }
                None => TICK_MS,
            };
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd.
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout) };
            if rc > 0 && pfd.revents & libc::POLLIN != 0 {
                loop {
                    // SAFETY: reads into our buffer of exactly this many bytes.
                    let n = unsafe {
                        libc::read(fd, buf.as_mut_ptr().cast(), std::mem::size_of_val(&buf))
                    };
                    if n <= 0 {
                        break;
                    }
                    let bytes = unsafe {
                        // SAFETY: the kernel wrote n bytes into buf.
                        std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n as usize)
                    };
                    for (wd, mask, name) in records(bytes) {
                        let (changed, rescan) = state.event(wd, mask, name);
                        if changed {
                            pending_since = Some(Instant::now());
                        }
                        rescan_after_batch |= rescan;
                    }
                }
            }
            if let Some(t) = pending_since {
                if t.elapsed() >= debounce {
                    pending_since = None;
                    if rescan_after_batch {
                        rescan_after_batch = false;
                        state.rescan();
                    }
                    if events.send(()).is_err() {
                        return;
                    }
                }
            } else if rescan_after_batch {
                rescan_after_batch = false;
                state.rescan();
            }
        }
    }

    /// Splits a read of inotify records into `(wd, mask, name)`.
    fn records(bytes: &[u8]) -> Vec<(libc::c_int, u32, Option<OsString>)> {
        let header = std::mem::size_of::<libc::inotify_event>();
        let mut out = Vec::new();
        let mut at = 0usize;
        while at + header <= bytes.len() {
            // SAFETY: at least `header` bytes remain; read_unaligned copies the header out.
            let ev: libc::inotify_event =
                unsafe { std::ptr::read_unaligned(bytes[at..].as_ptr().cast()) };
            let len = ev.len as usize;
            let end = (at + header).saturating_add(len).min(bytes.len());
            let raw = &bytes[at + header..end];
            let name_len = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
            let name = (name_len > 0).then(|| OsString::from_vec(raw[..name_len].to_vec()));
            out.push((ev.wd, ev.mask, name));
            at = end;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Instant;

    #[test]
    fn ignore_rules() {
        for p in [
            "target/debug/x.rs",
            "a/target",
            ".git/index",
            "src/.lib.rs.swp",
            "src/lib.rs~",
            "src/4913",
            "src/.#lib.rs",
            "src/.x.swo",
        ] {
            assert!(is_ignored(Path::new(p)), "{p} should be ignored");
        }
        for p in [
            "src/lib.rs",
            "Cargo.toml",
            "Cargo.lock",
            "targets/a.rs",
            "src/git.rs",
            "",
        ] {
            assert!(!is_ignored(Path::new(p)), "{p} should count");
        }
    }

    fn temp(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("btv-wb-watch-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        dir.canonicalize().expect("canonical temp dir")
    }

    #[test]
    fn plan_drops_missing_and_nested_roots() {
        let dir = temp("plan");
        fs::create_dir_all(dir.join("a/b")).expect("mkdir");
        fs::write(dir.join("Cargo.lock"), "").expect("lock");
        let p = plan(&[
            dir.join("a/b"),
            dir.join("a"),
            dir.join("missing"),
            dir.join("Cargo.lock"),
        ]);
        assert_eq!(p.trees, vec![dir.join("a")]);
        assert_eq!(p.files, vec![(dir.clone(), "Cargo.lock".into())]);
        // A missing root is waited for under its nearest existing ancestor.
        assert_eq!(p.missing, vec![(dir.clone(), "missing".into())]);
        let p = plan(&[dir.join("gone/crates/b"), dir.join("gone/crates/c")]);
        assert!(p.trees.is_empty());
        assert_eq!(p.missing, vec![(dir.clone(), "gone".into())]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn renamed_directories_follow_their_new_path() {
        let ws = temp("rename");
        let pkg = ws.join("pkg");
        fs::create_dir_all(pkg.join("src/widgets")).expect("widgets");
        let debounce = Duration::from_millis(60);
        let (_w, rx) = Watcher::start(vec![pkg.clone()], debounce);
        std::thread::sleep(Duration::from_millis(200));

        fs::rename(pkg.join("src/widgets"), pkg.join("src/ui")).expect("rename");
        assert!(batch(&rx, Duration::from_secs(3)), "a rename is a change");
        settle(&rx, Duration::from_millis(250));
        // The new subdirectory must be watched under the renamed path, not the old one.
        fs::create_dir(pkg.join("src/ui/panels")).expect("panels");
        assert!(
            batch(&rx, Duration::from_secs(3)),
            "a new directory is a change"
        );
        settle(&rx, Duration::from_millis(250));
        fs::write(pkg.join("src/ui/panels/mod.rs"), "// new").expect("write");
        assert!(
            batch(&rx, Duration::from_secs(3)),
            "files in a directory made after a rename count"
        );

        // A directory moved out of the tree no longer counts.
        settle(&rx, Duration::from_millis(250));
        fs::rename(pkg.join("src/ui"), ws.join("elsewhere")).expect("move out");
        assert!(batch(&rx, Duration::from_secs(3)), "a move out is a change");
        settle(&rx, Duration::from_millis(250));
        fs::write(ws.join("elsewhere/panels/mod.rs"), "// moved").expect("write outside");
        fs::write(ws.join("elsewhere/x.rs"), "// moved").expect("write outside");
        assert!(
            !batch(&rx, Duration::from_millis(400)),
            "writes outside the tree stay quiet"
        );
        let _ = fs::remove_dir_all(&ws);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_root_that_comes_back_later_is_watched_again() {
        let ws = temp("comeback");
        let crate_b = ws.join("crates/b");
        fs::create_dir_all(crate_b.join("src")).expect("b");
        fs::write(ws.join("Cargo.lock"), "").expect("lock");
        let debounce = Duration::from_millis(60);
        let (_w, rx) = Watcher::start(vec![crate_b.clone(), ws.join("Cargo.lock")], debounce);
        std::thread::sleep(Duration::from_millis(200));

        // A branch switch removes the crate, and the rescan runs while it is gone.
        fs::remove_dir_all(&crate_b).expect("remove");
        assert!(batch(&rx, Duration::from_secs(3)), "a removal is a change");
        settle(&rx, Duration::from_millis(400));

        // Switching back recreates it well after the rescan.
        fs::create_dir_all(crate_b.join("src")).expect("recreate");
        assert!(
            batch(&rx, Duration::from_secs(3)),
            "the root coming back is a change"
        );
        settle(&rx, Duration::from_millis(400));
        fs::write(crate_b.join("src/lib.rs"), "// back").expect("write");
        assert!(
            batch(&rx, Duration::from_secs(3)),
            "edits in a recreated root count"
        );
        let _ = fs::remove_dir_all(&ws);
    }

    /// Waits up to `limit` for a batch and returns whether one came.
    fn batch(rx: &Receiver<()>, limit: Duration) -> bool {
        rx.recv_timeout(limit).is_ok()
    }

    /// Drains batches already queued or arriving within `quiet`.
    fn settle(rx: &Receiver<()>, quiet: Duration) {
        while rx.recv_timeout(quiet).is_ok() {}
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn touching_files_produces_debounced_batches() {
        let ws = temp("live");
        let src = ws.join("pkg/src");
        fs::create_dir_all(&src).expect("src");
        fs::create_dir_all(ws.join("pkg/target/debug")).expect("target");
        fs::write(ws.join("Cargo.lock"), "").expect("lock");
        fs::write(ws.join("notes.txt"), "").expect("notes");
        let debounce = Duration::from_millis(80);
        let (_w, rx) = Watcher::start(vec![ws.join("pkg"), ws.join("Cargo.lock")], debounce);
        // The thread subscribes asynchronously. FSEvents may also deliver
        // setup writes that were still in the system batch at subscription.
        settle(&rx, Duration::from_millis(250));

        // A burst of writes is one batch, sent only after the quiet period.
        let t0 = Instant::now();
        for i in 0..5 {
            fs::write(src.join("lib.rs"), format!("// {i}")).expect("write");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(batch(&rx, Duration::from_secs(3)), "a write is reported");
        assert!(t0.elapsed() >= debounce);
        assert!(
            !batch(&rx, Duration::from_millis(300)),
            "the burst is one batch"
        );

        // Ignored places and editor droppings never trigger.
        fs::write(ws.join("pkg/target/debug/libx.so"), "x").expect("target write");
        fs::write(src.join(".lib.rs.swp"), "x").expect("swap");
        fs::write(src.join("4913"), "x").expect("probe");
        fs::write(ws.join("notes.txt"), "x").expect("sibling of a file root");
        assert!(
            !batch(&rx, Duration::from_millis(400)),
            "ignored writes stay quiet"
        );

        // A file root counts.
        fs::write(ws.join("Cargo.lock"), "# changed").expect("lock write");
        assert!(
            batch(&rx, Duration::from_secs(3)),
            "the lockfile is watched"
        );

        // A directory created after start is watched too.
        fs::create_dir(src.join("nested")).expect("nested");
        assert!(
            batch(&rx, Duration::from_secs(3)),
            "a new directory is a change"
        );
        settle(&rx, Duration::from_millis(300));
        fs::write(src.join("nested/mod.rs"), "// new").expect("nested write");
        assert!(
            batch(&rx, Duration::from_secs(3)),
            "files in new directories count"
        );

        // A rename into place, as editors save, counts.
        settle(&rx, Duration::from_millis(300));
        fs::write(ws.join("pkg/staged.tmp"), "// saved").expect("tmp");
        settle(&rx, Duration::from_millis(300));
        fs::rename(ws.join("pkg/staged.tmp"), src.join("lib.rs")).expect("rename");
        assert!(
            batch(&rx, Duration::from_secs(3)),
            "a rename into place counts"
        );
        let _ = fs::remove_dir_all(&ws);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn set_roots_moves_the_watch_and_drop_stops_it() {
        let a = temp("roots-a");
        let b = temp("roots-b");
        let (w, rx) = Watcher::start(vec![a.clone()], Duration::from_millis(50));
        std::thread::sleep(Duration::from_millis(200));
        w.set_roots(vec![b.clone()]);
        std::thread::sleep(Duration::from_millis(300));
        settle(&rx, Duration::from_millis(200));
        fs::write(a.join("x.rs"), "x").expect("write a");
        assert!(
            !batch(&rx, Duration::from_millis(300)),
            "the old root is dropped"
        );
        fs::write(b.join("x.rs"), "x").expect("write b");
        assert!(
            batch(&rx, Duration::from_secs(3)),
            "the new root is watched"
        );
        drop(w);
        // The thread notices the stop within a tick and drops its sender.
        let t0 = Instant::now();
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                _ if t0.elapsed() > Duration::from_secs(3) => panic!("watch thread kept running"),
                _ => {}
            }
        }
        let _ = fs::remove_dir_all(&a);
        let _ = fs::remove_dir_all(&b);
    }
}
