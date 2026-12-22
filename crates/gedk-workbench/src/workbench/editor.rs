//! Opens a file at a line and column in the user's own editor.
//!
//! Resolution order: the `BTV_WORKBENCH_OPEN` template (`{file} {line} {column}`); then
//! `$VISUAL`, then `$EDITOR`, where a first word of `omarchy-launch-editor` resolves to
//! `~/.local/state/omarchy/defaults/editor`, falling back to `nvim`; known editors get their
//! go-to form (code/codium `-g f:l:c`; zed, subl, hx, micro `f:l:c`; nvim, vim, vi `+l f`;
//! emacsclient `+l:c f`; nano `+l,c f`); terminal editors launch through
//! `xdg-terminal-exec`, or `$TERMINAL -e` without it; anything else gets `xdg-open f`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Everything editor resolution reads from the environment, so it can be tested.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct EditorEnv {
    /// `BTV_WORKBENCH_OPEN`.
    pub open_template: Option<String>,
    /// `$VISUAL`.
    pub visual: Option<String>,
    /// `$EDITOR`.
    pub editor: Option<String>,
    /// The trimmed contents of `~/.local/state/omarchy/defaults/editor`.
    pub omarchy_default: Option<String>,
    /// `$TERMINAL`.
    pub terminal: Option<String>,
    /// Whether `xdg-terminal-exec` is on `PATH`.
    pub has_xdg_terminal_exec: bool,
}

impl EditorEnv {
    /// Reads the real environment. Empty variables count as unset.
    pub fn from_process() -> Self {
        let var = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let omarchy_default = var("HOME").and_then(|home| {
            let path = PathBuf::from(home).join(".local/state/omarchy/defaults/editor");
            // The file holds one word; anything larger is not what we expect to read.
            let meta = std::fs::metadata(&path).ok()?;
            if meta.len() > 4096 {
                return None;
            }
            std::fs::read_to_string(path)
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        });
        Self {
            open_template: var("BTV_WORKBENCH_OPEN"),
            visual: var("VISUAL"),
            editor: var("EDITOR"),
            omarchy_default,
            terminal: var("TERMINAL"),
            has_xdg_terminal_exec: on_path("xdg-terminal-exec"),
        }
    }
}

fn on_path(program: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| {
            std::fs::metadata(dir.join(program))
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    })
}

/// How an editor takes a position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GoTo {
    /// `-g f:l:c`.
    DashG,
    /// `f:l:c`.
    Colon,
    /// `+l f`.
    PlusLine,
    /// `+l:c f`.
    PlusLineColon,
    /// `+l,c f`.
    PlusLineComma,
}

/// Returns how `program` takes a position and whether it needs a terminal.
fn known(program: &str) -> Option<(GoTo, bool)> {
    let base = Path::new(program)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(program);
    Some(match base {
        "code" | "codium" | "code-insiders" | "vscodium" => (GoTo::DashG, false),
        "zed" | "zeditor" | "subl" => (GoTo::Colon, false),
        "hx" | "helix" | "micro" => (GoTo::Colon, true),
        "nvim" | "vim" | "vi" => (GoTo::PlusLine, true),
        "emacsclient" => (GoTo::PlusLineColon, false),
        "nano" => (GoTo::PlusLineComma, true),
        _ => return None,
    })
}

/// Returns the full command line, program first, that opens `file` at `line` and `col`.
/// Never empty. Template and variable values are split on whitespace.
pub fn editor_argv(file: &Path, line: u32, col: u32, env: &EditorEnv) -> Vec<String> {
    let f = file.to_string_lossy().into_owned();
    let (l, c) = (line.max(1).to_string(), col.max(1).to_string());

    if let Some(template) = &env.open_template {
        // Substitution is per word, so a file name with spaces stays one argument.
        let mut words: Vec<String> = template
            .split_whitespace()
            .map(|w| {
                w.replace("{file}", &f)
                    .replace("{line}", &l)
                    .replace("{column}", &c)
            })
            .collect();
        if !words.is_empty() {
            if !template.contains("{file}") {
                words.push(f);
            }
            return words;
        }
    }

    let configured = env.visual.as_deref().or(env.editor.as_deref());
    let mut words: Vec<String> = configured
        .map(|e| e.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default();
    if words
        .first()
        .and_then(|w| Path::new(w).file_name())
        .is_some_and(|n| n == "omarchy-launch-editor")
    {
        // Omarchy's launcher takes no position, so open its configured editor directly. Its
        // own flags such as --inline belong to the launcher and are dropped with it.
        words = env
            .omarchy_default
            .as_deref()
            .unwrap_or("nvim")
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        if words.is_empty() {
            words.push("nvim".into());
        }
    }

    // Terminal editors in emacsclient's -t/-nw form need a terminal too.
    let Some((goto, mut terminal)) = words.first().and_then(|p| known(p)) else {
        return vec!["xdg-open".into(), f];
    };
    if words
        .iter()
        .any(|w| w == "-t" || w == "-nw" || w == "--tty")
    {
        terminal = true;
    }
    match goto {
        GoTo::DashG => words.extend(["-g".into(), format!("{f}:{l}:{c}")]),
        GoTo::Colon => words.push(format!("{f}:{l}:{c}")),
        GoTo::PlusLine => words.extend([format!("+{l}"), f.clone()]),
        GoTo::PlusLineColon => words.extend([format!("+{l}:{c}"), f.clone()]),
        GoTo::PlusLineComma => words.extend([format!("+{l},{c}"), f.clone()]),
    }
    if !terminal {
        return words;
    }
    if env.has_xdg_terminal_exec {
        let mut argv = vec!["xdg-terminal-exec".to_owned()];
        argv.extend(words);
        return argv;
    }
    match &env.terminal {
        Some(term) if !term.split_whitespace().next().unwrap_or("").is_empty() => {
            let mut argv: Vec<String> = term.split_whitespace().map(str::to_owned).collect();
            argv.push("-e".into());
            argv.extend(words);
            argv
        }
        // Without a terminal a terminal editor has nowhere to draw.
        _ => vec!["xdg-open".into(), f],
    }
}

/// Spawns [`editor_argv`] for the real environment, detached in its own process group with
/// stdio on `/dev/null`. The error is user-facing copy, such as "Could not start nvim."
pub fn open_at(file: &Path, line: u32, col: u32) -> Result<(), String> {
    spawn_detached(&editor_argv(file, line, col, &EditorEnv::from_process()))
}

/// Starts `argv` detached and reaps it on a `btv-wb-editor` thread.
fn spawn_detached(argv: &[String]) -> Result<(), String> {
    let Some(program) = argv.first() else {
        return Err("Could not start the editor.".into());
    };
    let name = Path::new(program)
        .file_name()
        .map_or_else(|| program.clone(), |n| n.to_string_lossy().into_owned());
    let mut cmd = Command::new(program);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own group keeps the editor out of signals sent to the desk's group.
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().map_err(|err| {
        eprintln!("btv-app: workbench could not start {program}: {err}");
        format!("Could not start {name}.")
    })?;
    // Someone has to reap the editor, or it stays a zombie until the desk exits.
    let reaper = std::thread::Builder::new()
        .name("btv-wb-editor".into())
        .spawn(move || {
            let _ = child.wait();
        });
    if let Err(err) = reaper {
        eprintln!("btv-app: workbench editor reaper did not start: {err}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> EditorEnv {
        EditorEnv::default()
    }

    fn argv(env: &EditorEnv) -> Vec<String> {
        editor_argv(Path::new("/w/src/lib.rs"), 12, 5, env)
    }

    #[test]
    fn the_resolution_table() {
        let xte = |editor: &str| EditorEnv {
            editor: Some(editor.into()),
            has_xdg_terminal_exec: true,
            ..env()
        };
        let cases: Vec<(EditorEnv, Vec<&str>)> = vec![
            (env(), vec!["xdg-open", "/w/src/lib.rs"]),
            (xte("code"), vec!["code", "-g", "/w/src/lib.rs:12:5"]),
            (
                xte("codium --wait"),
                vec!["codium", "--wait", "-g", "/w/src/lib.rs:12:5"],
            ),
            (xte("zed"), vec!["zed", "/w/src/lib.rs:12:5"]),
            (xte("subl"), vec!["subl", "/w/src/lib.rs:12:5"]),
            (
                xte("hx"),
                vec!["xdg-terminal-exec", "hx", "/w/src/lib.rs:12:5"],
            ),
            (
                xte("micro"),
                vec!["xdg-terminal-exec", "micro", "/w/src/lib.rs:12:5"],
            ),
            (
                xte("nvim"),
                vec!["xdg-terminal-exec", "nvim", "+12", "/w/src/lib.rs"],
            ),
            (
                xte("/usr/bin/vim"),
                vec!["xdg-terminal-exec", "/usr/bin/vim", "+12", "/w/src/lib.rs"],
            ),
            (
                xte("vi"),
                vec!["xdg-terminal-exec", "vi", "+12", "/w/src/lib.rs"],
            ),
            (
                xte("emacsclient -c"),
                vec!["emacsclient", "-c", "+12:5", "/w/src/lib.rs"],
            ),
            (
                xte("emacsclient -nw"),
                vec![
                    "xdg-terminal-exec",
                    "emacsclient",
                    "-nw",
                    "+12:5",
                    "/w/src/lib.rs",
                ],
            ),
            (
                xte("nano"),
                vec!["xdg-terminal-exec", "nano", "+12,5", "/w/src/lib.rs"],
            ),
            (xte("kak"), vec!["xdg-open", "/w/src/lib.rs"]),
        ];
        for (env, want) in cases {
            assert_eq!(argv(&env), want, "{env:?}");
        }
    }

    #[test]
    fn omarchy_resolves_to_its_default_editor() {
        // This machine's setup: EDITOR is the launcher and the state file says nvim.
        let e = EditorEnv {
            editor: Some("omarchy-launch-editor --inline".into()),
            omarchy_default: Some("nvim".into()),
            has_xdg_terminal_exec: true,
            ..env()
        };
        assert_eq!(
            argv(&e),
            ["xdg-terminal-exec", "nvim", "+12", "/w/src/lib.rs"]
        );
        let e = EditorEnv {
            omarchy_default: None,
            ..e
        };
        assert_eq!(
            argv(&e),
            ["xdg-terminal-exec", "nvim", "+12", "/w/src/lib.rs"]
        );
        let e = EditorEnv {
            omarchy_default: Some("code".into()),
            ..e
        };
        assert_eq!(argv(&e), ["code", "-g", "/w/src/lib.rs:12:5"]);
    }

    #[test]
    fn visual_wins_over_editor() {
        let e = EditorEnv {
            visual: Some("zed".into()),
            editor: Some("nano".into()),
            ..env()
        };
        assert_eq!(argv(&e), ["zed", "/w/src/lib.rs:12:5"]);
    }

    #[test]
    fn terminal_fallbacks() {
        let e = EditorEnv {
            editor: Some("nvim".into()),
            terminal: Some("alacritty --class x".into()),
            ..env()
        };
        assert_eq!(
            argv(&e),
            [
                "alacritty",
                "--class",
                "x",
                "-e",
                "nvim",
                "+12",
                "/w/src/lib.rs"
            ]
        );
        let e = EditorEnv {
            terminal: None,
            ..e
        };
        assert_eq!(argv(&e), ["xdg-open", "/w/src/lib.rs"]);
    }

    #[test]
    fn the_template_overrides_everything() {
        let e = EditorEnv {
            open_template: Some("kak +{line}:{column} {file}".into()),
            editor: Some("nvim".into()),
            ..env()
        };
        assert_eq!(argv(&e), ["kak", "+12:5", "/w/src/lib.rs"]);
        // A file name with spaces stays one argument.
        let spaced = editor_argv(Path::new("/my dir/a.rs"), 1, 1, &e);
        assert_eq!(spaced, ["kak", "+1:1", "/my dir/a.rs"]);
        // Without {file} the file goes last; a blank template is ignored.
        let e = EditorEnv {
            open_template: Some("myopen".into()),
            ..env()
        };
        assert_eq!(argv(&e), ["myopen", "/w/src/lib.rs"]);
        let e = EditorEnv {
            open_template: Some("   ".into()),
            editor: Some("zed".into()),
            ..env()
        };
        assert_eq!(argv(&e), ["zed", "/w/src/lib.rs:12:5"]);
    }

    #[test]
    fn line_zero_opens_at_the_top() {
        let e = EditorEnv {
            editor: Some("zed".into()),
            ..env()
        };
        assert_eq!(
            editor_argv(Path::new("/a.rs"), 0, 0, &e),
            ["zed", "/a.rs:1:1"]
        );
    }

    #[test]
    fn a_missing_program_is_reported_by_name() {
        let argv = vec!["/nonexistent/btv-editor".to_owned(), "/a.rs".to_owned()];
        assert_eq!(
            spawn_detached(&argv),
            Err("Could not start btv-editor.".to_owned())
        );
        assert_eq!(
            spawn_detached(&[]),
            Err("Could not start the editor.".to_owned())
        );
    }

    #[test]
    fn a_detached_program_runs_and_is_reaped() {
        let argv = vec!["/bin/sh".to_owned(), "-c".to_owned(), "exit 0".to_owned()];
        assert_eq!(spawn_detached(&argv), Ok(()));
    }
}
