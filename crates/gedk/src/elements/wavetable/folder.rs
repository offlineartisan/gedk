//! Finds sounds on disk.

use std::path::{Path, PathBuf};

pub(super) struct File {
    pub path: PathBuf,
    /// Without the extension.
    pub name: String,
    /// The folder it is in, or nothing at the top.
    pub group: String,
}

impl File {
    pub fn read(&self) -> Option<Vec<u8>> {
        std::fs::read(&self.path).ok()
    }
}

/// The files below `top` with one of the extensions, folder by folder, each sorted by name.
pub(super) fn files(top: &Path, extensions: &[&str]) -> impl Iterator<Item = File> {
    let mut found = Vec::new();
    collect(top, "", extensions, 0, &mut found);
    found.into_iter()
}

fn collect(folder: &Path, group: &str, extensions: &[&str], depth: usize, out: &mut Vec<File>) {
    // A link can lead back up.
    if depth > 8 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    let (folders, files): (Vec<_>, Vec<_>) = paths.into_iter().partition(|path| path.is_dir());
    let name = |part: Option<&std::ffi::OsStr>| part.unwrap_or_default().to_string_lossy().into();
    for path in files {
        let extension = path.extension().unwrap_or_default().to_string_lossy();
        if extensions.iter().any(|e| extension.eq_ignore_ascii_case(e)) {
            out.push(File {
                name: name(path.file_stem()),
                group: group.into(),
                path,
            });
        }
    }
    for path in folders {
        let group: String = name(path.file_name());
        collect(&path, &group, extensions, depth + 1, out);
    }
}

/// Where this user's sounds of one kind are.
pub(super) fn installed(kind: &str) -> Option<PathBuf> {
    let var = |name| {
        std::env::var_os(name)
            .filter(|x| !x.is_empty())
            .map(PathBuf::from)
    };
    let data = if cfg!(target_os = "macos") {
        var("HOME")?.join("Library/Application Support")
    } else if cfg!(windows) {
        var("APPDATA")?
    } else {
        var("XDG_DATA_HOME").or_else(|| Some(var("HOME")?.join(".local/share")))?
    };
    Some(data.join("gedk").join(kind))
}
