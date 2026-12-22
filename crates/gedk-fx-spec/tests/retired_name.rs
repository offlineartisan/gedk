//! Guards against the retired predecessor project's name reappearing anywhere in the repository.
//!
//! gedk replaces an unpublished private predecessor. That name must not appear in any path or
//! file of this repository. The needle is assembled at run time so this file does not match itself.

use std::path::Path;
use std::process::Command;

#[test]
fn retired_name_absent_from_tracked_files() {
    let needle = ["t", "s", "f", "x"].concat();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = match Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"])
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => {
            eprintln!("skipping: git ls-files is unavailable outside a git checkout");
            return;
        }
    };

    let mut hits = Vec::new();
    for path in output.stdout.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let rel = String::from_utf8_lossy(path).into_owned();
        if rel.to_ascii_lowercase().contains(&needle) {
            hits.push(format!("{rel} (path)"));
            continue;
        }
        let Ok(bytes) = std::fs::read(root.join(&rel)) else {
            continue;
        };
        if bytes
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
        {
            hits.push(rel);
        }
    }

    assert!(
        hits.is_empty(),
        "retired predecessor name found in {} file(s); use `gedk` instead:\n{}",
        hits.len(),
        hits.join("\n")
    );
}
