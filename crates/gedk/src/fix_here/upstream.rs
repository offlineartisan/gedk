//! Local git change preview and diff formatting for the Fix Right Here Changes tab.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MAX_PATCH_BYTES: usize = 64 * 1024;

/// Local git diff preview displayed in the Fix Right Here Changes tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixHerePatchPreview {
    pub repo_dir: PathBuf,
    pub status_summary: String,
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub diff: String,
}

impl FixHerePatchPreview {
    /// Collects `git status --short` and the unified diff of `repo_dir` against `base` (or `HEAD`
    /// when `base` is `None` or does not resolve).
    pub fn collect(repo_dir: &Path, base: Option<&str>) -> Result<Self, String> {
        collect_local_git_patch(repo_dir, base)
    }

    pub fn has_changes(&self) -> bool {
        !self.diff.trim().is_empty() || !self.status_summary.trim().is_empty()
    }
}

fn git_output(repo_dir: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| {
            format!(
                "Failed to run git {} in {}: {err}",
                args.first().copied().unwrap_or(""),
                repo_dir.display()
            )
        })
}

/// Commit `HEAD` points at in `repo_dir`, recorded when a thread starts so the change preview
/// can also show what the agent committed.
pub(super) fn git_head_commit(repo_dir: &Path) -> Option<String> {
    let out = git_output(repo_dir, &["rev-parse", "--verify", "HEAD"]).ok()?;
    if !out.status.success() {
        return None;
    }
    let commit = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!commit.is_empty()).then_some(commit)
}

/// Reads `git status --short` and the diff of `repo_dir` against `base` (a commit), or against
/// `HEAD` when `base` is `None` or no longer resolves.
pub(super) fn collect_local_git_patch(
    repo_dir: &Path,
    base: Option<&str>,
) -> Result<FixHerePatchPreview, String> {
    let status_out = git_output(repo_dir, &["status", "--short"])?;
    if !status_out.status.success() {
        let stderr = String::from_utf8_lossy(&status_out.stderr);
        return Err(format!(
            "git status failed in {}: {}",
            repo_dir.display(),
            stderr.trim()
        ));
    }
    let mut status_summary = String::from_utf8_lossy(&status_out.stdout).to_string();

    let mut diff_out = None;
    let mut committed_files = String::new();
    if let Some(base) = base.map(str::trim).filter(|b| !b.is_empty()) {
        let out = git_output(repo_dir, &["diff", "--no-color", base])?;
        if out.status.success() {
            diff_out = Some(out);
            // Files the agent already committed no longer show in `git status`.
            if let Ok(names) = git_output(repo_dir, &["diff", "--name-status", base, "HEAD"])
                && names.status.success()
            {
                committed_files = String::from_utf8_lossy(&names.stdout).to_string();
            }
        }
    }
    let diff_out = match diff_out {
        Some(out) => out,
        None => git_output(repo_dir, &["diff", "--no-color", "HEAD"])?,
    };
    let mut diff = String::from_utf8_lossy(&diff_out.stdout).to_string();
    for line in committed_files.lines() {
        let mut parts = line.split_whitespace();
        let (Some(code), Some(path)) = (parts.next(), parts.last()) else {
            continue;
        };
        let already_listed = status_summary
            .lines()
            .any(|l| l.split_whitespace().last() == Some(path));
        if !already_listed {
            status_summary.push_str(&format!(" {} {path} (committed)\n", &code[..1]));
        }
    }

    let mut files_changed = 0usize;
    let mut insertions = 0usize;
    let mut deletions = 0usize;
    for line in status_summary.lines() {
        if !line.trim().is_empty() {
            files_changed += 1;
        }
    }
    for line in diff.lines() {
        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }
        if line.starts_with('+') {
            insertions += 1;
        } else if line.starts_with('-') {
            deletions += 1;
        }
    }
    if diff.len() > MAX_PATCH_BYTES {
        let mut end = MAX_PATCH_BYTES;
        while end > 0 && !diff.is_char_boundary(end) {
            end -= 1;
        }
        diff.truncate(end);
        diff.push_str("\n... (diff truncated at 64 KiB)\n");
    }

    Ok(FixHerePatchPreview {
        repo_dir: repo_dir.to_path_buf(),
        status_summary,
        files_changed,
        insertions,
        deletions,
        diff,
    })
}

/// What a line of a unified diff is, for coloring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DiffLineKind {
    /// File header: `diff --git`, `index`, `---`, `+++`, renames and mode changes.
    File,
    /// Hunk header: `@@ -1,4 +1,6 @@`.
    Hunk,
    Added,
    Removed,
    Context,
}

fn diff_line_kind(line: &str) -> DiffLineKind {
    const FILE_PREFIXES: [&str; 10] = [
        "diff --git",
        "index ",
        "--- ",
        "+++ ",
        "new file",
        "deleted file",
        "rename ",
        "similarity ",
        "old mode",
        "new mode",
    ];
    if FILE_PREFIXES.iter().any(|p| line.starts_with(p)) {
        DiffLineKind::File
    } else if line.starts_with("@@") {
        DiffLineKind::Hunk
    } else if line.starts_with('+') {
        DiffLineKind::Added
    } else if line.starts_with('-') {
        DiffLineKind::Removed
    } else {
        DiffLineKind::Context
    }
}

/// Groups the first `max_lines` lines of `diff` into runs of one kind, so each run draws as a
/// single text block. Returns the runs and how many lines were left out.
pub(super) fn diff_segments(diff: &str, max_lines: usize) -> (Vec<(DiffLineKind, String)>, usize) {
    let mut segments: Vec<(DiffLineKind, String)> = Vec::new();
    let mut hidden = 0usize;
    for (idx, line) in diff.lines().enumerate() {
        if idx >= max_lines {
            hidden += 1;
            continue;
        }
        let kind = diff_line_kind(line);
        match segments.last_mut() {
            Some((last_kind, text)) if *last_kind == kind => {
                text.push('\n');
                text.push_str(line);
            }
            _ => segments.push((kind, line.to_string())),
        }
    }
    (segments, hidden)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn diff_lines_group_by_kind_and_cap() {
        let diff = "diff --git a/x.rs b/x.rs\nindex 1..2 100644\n--- a/x.rs\n+++ b/x.rs\n@@ -1,3 +1,4 @@\n keep\n-old\n+new\n+newer\n keep";
        let (segments, hidden) = diff_segments(diff, 100);
        assert_eq!(hidden, 0);
        assert_eq!(
            segments,
            vec![
                (
                    DiffLineKind::File,
                    "diff --git a/x.rs b/x.rs\nindex 1..2 100644\n--- a/x.rs\n+++ b/x.rs"
                        .to_string()
                ),
                (DiffLineKind::Hunk, "@@ -1,3 +1,4 @@".to_string()),
                (DiffLineKind::Context, " keep".to_string()),
                (DiffLineKind::Removed, "-old".to_string()),
                (DiffLineKind::Added, "+new\n+newer".to_string()),
                (DiffLineKind::Context, " keep".to_string()),
            ]
        );
        let (segments, hidden) = diff_segments(diff, 6);
        assert_eq!(hidden, 4);
        assert_eq!(segments.len(), 3);
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Fix Here Test",
                "-c",
                "user.email=fix-here@example.test",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// The preview diffs against the commit the thread started from, so a fix the agent
    /// committed still shows, next to uncommitted edits.
    #[test]
    fn change_preview_covers_commits_and_edits_since_the_thread_started() {
        let dir = std::env::temp_dir().join(format!(
            "gedk-fix-here-git-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        git(&dir, &["init", "-q"]);
        fs::write(dir.join("a.txt"), "one\n").expect("write");
        fs::write(dir.join("b.txt"), "one\n").expect("write");
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "base"]);
        let base = git_head_commit(&dir).expect("base commit");

        // The agent commits one fix and leaves another edit uncommitted.
        fs::write(dir.join("a.txt"), "one\ncommitted\n").expect("write");
        git(&dir, &["commit", "-q", "-am", "agent fix"]);
        fs::write(dir.join("b.txt"), "one\nuncommitted\n").expect("write");

        let since_base = collect_local_git_patch(&dir, Some(&base)).expect("preview");
        assert!(since_base.diff.contains("+committed"));
        assert!(since_base.diff.contains("+uncommitted"));
        assert_eq!(since_base.insertions, 2);
        assert_eq!(since_base.files_changed, 2);
        assert!(since_base.status_summary.contains("a.txt (committed)"));
        assert!(since_base.status_summary.contains("b.txt"));

        let head_only = collect_local_git_patch(&dir, None).expect("preview");
        assert!(!head_only.diff.contains("+committed"));
        assert!(head_only.diff.contains("+uncommitted"));
        assert_eq!(head_only.files_changed, 1);

        // A base that no longer resolves falls back to HEAD.
        let stale = collect_local_git_patch(&dir, Some("0000000000000000000000000000000000000000"))
            .expect("preview");
        assert_eq!(stale.diff, head_only.diff);
        let _ = fs::remove_dir_all(&dir);
    }
}
