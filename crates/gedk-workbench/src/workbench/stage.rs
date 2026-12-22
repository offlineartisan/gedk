//! Staging of built modules. Each build is copied to a unique path before a worker loads it,
//! so cargo's next link never writes into a mapped file and the dynamic loader
//! never hands back an old build.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Identifies one version of a file on disk: `(dev, ino, mtime)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileStamp {
    /// Device number.
    pub dev: u64,
    /// Inode number.
    pub ino: u64,
    /// Modification time in nanoseconds since the epoch.
    pub mtime_ns: i128,
}

/// Returns the stamp of `path`, following symlinks.
pub fn stamp(path: &Path) -> io::Result<FileStamp> {
    let m = fs::metadata(path)?;
    Ok(FileStamp {
        dev: m.dev(),
        ino: m.ino(),
        mtime_ns: i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec()),
    })
}

/// Returns this desk's stage directory, `<cache_dir>/stage/<pid>`.
pub fn stage_dir(cache_dir: &Path) -> PathBuf {
    cache_dir.join("stage").join(std::process::id().to_string())
}

/// Copies `artifact` to a temporary file, then renames it to `<dir>/<pkg>-<gen>.<ext>`
/// and returns that path. It is a copy (a reflink where the filesystem has them), never a
/// hardlink. Creates `dir` when missing.
pub fn stage(artifact: &Path, dir: &Path, pkg: &str, gen: u64) -> io::Result<PathBuf> {
    if pkg.is_empty() || pkg.contains(['/', '\0']) || pkg.starts_with('.') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a package name: {pkg:?}"),
        ));
    }
    fs::create_dir_all(dir)?;
    let ext = if artifact.extension().is_some_and(|ext| ext == "dylib") {
        "dylib"
    } else {
        "so"
    };
    let dst = dir.join(format!("{pkg}-{gen}.{ext}"));
    let tmp = dir.join(format!("{pkg}-{gen}.{ext}.tmp"));
    let _ = fs::remove_file(&tmp);
    if let Err(err) = copy(artifact, &tmp) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    // A rename gives the staged file a new inode, so a worker that still maps an older copy
    // under the same name keeps its pages.
    if let Err(err) = fs::rename(&tmp, &dst) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(dst)
}

/// Copies with a reflink when the filesystem supports one, which makes a 100 MB debug `.so`
/// free to stage on btrfs and XFS, and with `fs::copy` otherwise.
fn copy(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let from = fs::File::open(src)?;
        let to = fs::File::create(dst)?;
        // SAFETY: FICLONE takes the source fd as its argument; both fds are open files.
        let rc = unsafe { libc::ioctl(to.as_raw_fd(), libc::FICLONE, from.as_raw_fd()) };
        if rc == 0 {
            let perms = from.metadata()?.permissions();
            to.set_permissions(perms)?;
            return Ok(());
        }
    }
    fs::copy(src, dst).map(|_| ())
}

/// Removes every file in `dir` that is not in `keep`. Errors are ignored.
pub fn prune(dir: &Path, keep: &[PathBuf]) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let kept = keep
            .iter()
            .any(|k| k == &path || (k.file_name() == path.file_name() && same_dir(k, dir)));
        if kept {
            continue;
        }
        if entry
            .file_type()
            .is_ok_and(|t| t.is_file() || t.is_symlink())
        {
            let _ = fs::remove_file(&path);
        }
    }
}

fn same_dir(path: &Path, dir: &Path) -> bool {
    match (path.parent(), dir) {
        (Some(p), d) if p == d => true,
        (Some(p), d) => match (p.canonicalize(), d.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        },
        _ => false,
    }
}

/// Removes `<cache_dir>/stage/<pid>` directories whose pid no longer runs. Run once when the
/// Workbench starts. Errors are ignored.
pub fn sweep_stale(cache_dir: &Path) {
    let root = cache_dir.join("stage");
    let Ok(entries) = fs::read_dir(&root) else {
        return;
    };
    let me = std::process::id();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == me || pid_alive(pid) {
            continue;
        }
        let _ = fs::remove_dir_all(entry.path());
    }
}

/// Returns whether a process with `pid` exists. A pid reused by another program counts as
/// alive, which only delays that directory's removal to a later sweep.
fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 only checks that the pid exists and may be signalled.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("btv-wb-stage-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn stage_copies_to_a_unique_name_with_a_new_inode() {
        let dir = temp("copy");
        let artifact = dir.join("libm.so");
        fs::write(&artifact, b"first").expect("artifact");
        let stage = dir.join("stage");
        let a = super::stage(&artifact, &stage, "counter", 3).expect("stage 3");
        assert_eq!(a, stage.join("counter-3.so"));
        assert_eq!(fs::read(&a).expect("read"), b"first");
        assert_ne!(
            stamp(&a).expect("a").ino,
            stamp(&artifact).expect("src").ino
        );
        assert!(!stage.join("counter-3.so.tmp").exists());

        fs::write(&artifact, b"second").expect("rewrite");
        let b = super::stage(&artifact, &stage, "counter", 4).expect("stage 4");
        assert_eq!(fs::read(&b).expect("read"), b"second");
        assert_eq!(fs::read(&a).expect("read"), b"first");
        assert!(super::stage(&artifact, &stage, "../x", 5).is_err());
        assert!(super::stage(&dir.join("missing.so"), &stage, "counter", 6).is_err());
        assert!(!stage.join("counter-6.so.tmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stamps_change_when_a_file_is_replaced() {
        let dir = temp("stamp");
        let f = dir.join("lib.so");
        fs::write(&f, b"a").expect("write");
        let s1 = stamp(&f).expect("s1");
        assert_eq!(s1, stamp(&f).expect("again"));
        let tmp = dir.join("lib.so.new");
        fs::write(&tmp, b"b").expect("write");
        fs::rename(&tmp, &f).expect("rename");
        assert_ne!(s1, stamp(&f).expect("s2"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_keeps_only_the_named_copies() {
        let dir = temp("prune");
        for n in ["m-1.so", "m-2.so", "m-3.so", "m-4.so.tmp"] {
            fs::write(dir.join(n), b"x").expect("write");
        }
        fs::create_dir(dir.join("sub")).expect("subdir");
        prune(&dir, &[dir.join("m-2.so"), dir.join("m-3.so")]);
        let mut left: Vec<String> = fs::read_dir(&dir)
            .expect("list")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["m-2.so", "m-3.so", "sub"]);
        prune(&dir.join("missing"), &[]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sweep_removes_dead_pids_only() {
        let cache = temp("sweep");
        let me = std::process::id().to_string();
        // Pid 1 always runs; a pid above the kernel's limit never does.
        for n in [me.as_str(), "1", "4194399", "notes"] {
            fs::create_dir_all(cache.join("stage").join(n)).expect("mkdir");
        }
        sweep_stale(&cache);
        assert!(cache.join("stage").join(&me).exists());
        assert!(cache.join("stage/1").exists());
        assert!(cache.join("stage/notes").exists());
        assert!(!cache.join("stage/4194399").exists());
        assert_eq!(stage_dir(&cache), cache.join("stage").join(&me));
        sweep_stale(&cache.join("missing"));
        let _ = fs::remove_dir_all(&cache);
    }
}
