//! Projects the user added, and what `cargo metadata` says can run in each.
//!
//! A target is a Module when its lib's `crate_types` include `cdylib` and the package depends
//! on `gedk`; the `gedk_module` export itself is confirmed when a worker loads it. A
//! package with `[package.metadata.workbench] root = "crate::path::workbench_root"` is an
//! Adapter target. Every other package that depends on gedk is listed as unhostable,
//! and so is an Adapter whose resolved gedk comes from a source its generated crate
//! cannot name.
//!
//! A package can also declare several views in `[[package.metadata.workbench.views]]`. It is
//! then one [`AppPlan`], with one View target for each view that already names its `panel`.
//! Views without one are planned: the Workbench draws them as placeholders on the app's canvas.
//!
//! Each target carries the gedk copy it resolves, and whether that copy hosts modules,
//! because one workspace can mix copies: a module built on a new copy runs even when an
//! adapter beside it is still on one that predates hosting.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::t3::{
    run_streaming_spec, StreamingProcessOutcome, DEFAULT_PIPE_DRAIN_GRACE, DEFAULT_TERM_GRACE,
};

/// A preview size. Fixed presets are module-logical sizes; the module renders them at the
/// chosen scale.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Preset {
    /// The pane's size at the window's scale factor.
    #[default]
    Fit,
    /// 480×280.
    Small,
    /// 800×600.
    Medium,
    /// 1280×720.
    Hd,
    /// 1920×1080.
    FullHd,
    /// 1680×720, a 21:9 desktop.
    Ultrawide,
    /// Last logical dimensions reported by the sandbox worker.
    App(u32, u32),
    /// Explicit logical dimensions, independent of subsequent reloads.
    Custom(u32, u32),
    /// Follow the app width at Ableton Live device height.
    Live(u32),
}

impl Preset {
    pub fn for_target(target: Option<super::canvas::ReleaseTarget>) -> Self {
        match target {
            Some(super::canvas::ReleaseTarget::AudioPlugin { live_height: true }) => Self::Live(800),
            Some(super::canvas::ReleaseTarget::AudioPlugin { .. }) => Self::App(800, 450),
            _ => Self::Medium,
        }
    }

    pub fn custom(text: &str) -> Option<Self> {
        let (w, h) = text.split_once(['x','X','×'])?;
        let w = w.trim().parse().ok()?;
        let h = h.trim().parse().ok()?;
        ((1..=4096).contains(&w) && (1..=4096).contains(&h)).then_some(Self::Custom(w,h))
    }

    pub fn resolve(self, (w,h): (u32,u32)) -> Self {
        match self {
            Self::App(..) => Self::App(w,h).normalized_fixed(),
            Self::Live(_) => Self::Live(w).normalized_fixed(),
            _ => self,
        }
    }

    /// Every static preset, in menu order.
    pub const ALL: [Preset; 6] = [
        Preset::Fit,
        Preset::Small,
        Preset::Medium,
        Preset::Hd,
        Preset::FullHd,
        Preset::Ultrawide,
    ];

    /// The fixed presets offered on the Workbench canvas, in menu order.
    pub const FIXED: [Preset; 5] = [
        Preset::Small,
        Preset::Medium,
        Preset::Hd,
        Preset::FullHd,
        Preset::Ultrawide,
    ];

    /// The scales a fixed preset offers.
    pub const SCALES: [f32; 3] = [1.0, 1.5, 2.0];

    /// Normalizes legacy `Fit` to the default fixed canvas preset (`Small`, 480×280).
    pub fn normalized_fixed(self) -> Preset {
        match self {
            Preset::Fit => Preset::Small,
            Self::App(w,h) => Self::App(w.clamp(1,4096), h.clamp(1,4096)),
            Self::Custom(w,h) => Self::Custom(w.clamp(1,4096), h.clamp(1,4096)),
            Self::Live(w) => Self::Live(w.clamp(1,4096)),
            other => other,
        }
    }

    /// Returns the module-logical size for a fixed canvas frame (`Fit` normalizes to 480×280).
    pub fn fixed_dims(self) -> (u32, u32) {
        self.normalized_fixed().dims().unwrap_or((480, 280))
    }

    /// Returns the module-logical size, or `None` for Fit.
    pub fn dims(self) -> Option<(u32, u32)> {
        match self {
            Self::App(w,h) | Self::Custom(w,h) => Some((w,h)),
            Self::Live(w) => Some((w,169)),
            Preset::Fit => None,
            Preset::Small => Some((480, 280)),
            Preset::Medium => Some((800, 600)),
            Preset::Hd => Some((1280, 720)),
            Preset::FullHd => Some((1920, 1080)),
            Preset::Ultrawide => Some((1680, 720)),
        }
    }

    /// Returns the menu label: "Fit" or "1280×720".
    pub fn label(self) -> String {
        match self.dims() {
            None => "Fit".to_owned(),
            Some((w, h)) => format!("{w}×{h}"),
        }
    }
}

fn default_scale() -> f32 {
    1.0
}

/// One added project, as stored in `projects.json`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ProjectRecord {
    /// The project's `Cargo.toml`.
    pub manifest: PathBuf,
    /// The package last run, by name.
    #[serde(default)]
    pub last_target: Option<String>,
    /// The preview size.
    #[serde(default)]
    pub preset: Preset,
    /// The scale for fixed presets.
    #[serde(default = "default_scale")]
    pub scale: f32,
}

/// The file layout of `projects.json`.
#[derive(Serialize, Deserialize)]
struct StoreFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    projects: Vec<ProjectRecord>,
}

/// The `projects.json` layout version this desk writes.
const STORE_VERSION: u32 = 1;

/// The largest `projects.json` read; a list of projects is a few KiB.
const MAX_STORE_BYTES: u64 = 4 << 20;

/// The added projects, kept in `<data_dir>/projects.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectStore {
    /// The file the store saves to.
    pub path: PathBuf,
    /// The projects, in the order added.
    pub records: Vec<ProjectRecord>,
}

impl ProjectStore {
    /// Loads `<data_dir>/projects.json`. A missing or unreadable file gives an empty store.
    /// A file that does not parse is moved to `projects.json.bad`, so the next save cannot
    /// overwrite the only copy.
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("projects.json");
        let mut store = Self {
            path: path.clone(),
            records: Vec::new(),
        };
        let too_big = std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_STORE_BYTES);
        let text = if too_big {
            None
        } else {
            std::fs::read_to_string(&path).ok()
        };
        let Some(text) = text else {
            if too_big {
                set_aside(&path, "is too large");
            }
            return store;
        };
        match serde_json::from_str::<StoreFile>(&text) {
            Ok(file) => {
                store.records = file
                    .projects
                    .into_iter()
                    .map(|mut r| {
                        if !r.scale.is_finite() || r.scale <= 0.0 || r.scale > 4.0 {
                            r.scale = 1.0;
                        }
                        r
                    })
                    .collect();
            }
            Err(err) => set_aside(&path, &format!("did not parse ({err})")),
        }
        store
    }

    /// Writes the store atomically (temp file and rename), creating the directory.
    pub fn save(&self) -> io::Result<()> {
        let dir = self.path.parent().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "store path has no parent")
        })?;
        std::fs::create_dir_all(dir)?;
        let body = serde_json::to_vec_pretty(&StoreFile {
            version: STORE_VERSION,
            projects: self.records.clone(),
        })
        .map_err(io::Error::other)?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, body)?;
        std::fs::rename(&tmp, &self.path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }

    /// Adds a project from a directory or a `Cargo.toml` path, canonicalised, and returns its
    /// index. Adding a project already present returns its existing index. The error is
    /// user-facing copy, such as "There is no Cargo.toml in that folder." It does not save.
    /// A leading `~/` means the home directory.
    pub fn add(&mut self, path: &Path) -> Result<usize, String> {
        let manifest = manifest_for(path)?;
        if let Some(i) = self.records.iter().position(|r| r.manifest == manifest) {
            return Ok(i);
        }
        self.records.push(ProjectRecord {
            manifest,
            last_target: None,
            preset: Preset::Fit,
            scale: 1.0,
        });
        Ok(self.records.len() - 1)
    }

    /// Removes the project at `i`; an index out of range does nothing. It does not save.
    pub fn remove(&mut self, i: usize) {
        if i < self.records.len() {
            self.records.remove(i);
        }
    }
}

fn set_aside(path: &Path, why: &str) {
    let bad = path.with_extension("json.bad");
    match std::fs::rename(path, &bad) {
        Ok(()) => eprintln!(
            "btv-app: workbench {} {why}; moved it to {}",
            path.display(),
            bad.display()
        ),
        Err(err) => eprintln!("btv-app: workbench {} {why}: {err}", path.display()),
    }
}

/// Resolves what the user typed to a canonical `Cargo.toml`.
fn manifest_for(path: &Path) -> Result<PathBuf, String> {
    let text = path.to_string_lossy();
    let text = text.trim();
    if text.is_empty() {
        return Err("Enter a folder or a Cargo.toml path.".into());
    }
    let expanded = match text.strip_prefix("~/") {
        Some(rest) => match std::env::var_os("HOME").filter(|h| !h.is_empty()) {
            Some(home) => PathBuf::from(home).join(rest),
            None => PathBuf::from(text),
        },
        None => PathBuf::from(text),
    };
    let meta = std::fs::metadata(&expanded).map_err(|_| "Nothing is at that path.".to_owned())?;
    let manifest = if meta.is_dir() {
        let m = expanded.join("Cargo.toml");
        if !m.is_file() {
            return Err("There is no Cargo.toml in that folder.".into());
        }
        m
    } else if expanded.file_name().is_some_and(|n| n == "Cargo.toml") {
        expanded
    } else {
        return Err("Choose a folder or its Cargo.toml.".into());
    };
    manifest
        .canonicalize()
        .map_err(|_| "Nothing is at that path.".to_owned())
}

/// How a target runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tier {
    /// The crate is a cdylib that exports `gedk_module`.
    Module,
    /// The crate names a root view function; a generated adapter crate hosts it.
    Adapter {
        /// The path from `[package.metadata.workbench] root`.
        root: String,
    },
    /// A single-binary Cargo sandbox crate whose lib exports
    /// `pub fn create_app(app: &mut App) -> Entity<...>`; hosted via a generated adapter.
    Sandbox {
        /// The path to the sandbox entry function (e.g. `crate::create_app`).
        root: String,
    },
    /// One declared view of an app; a generated adapter crate exports its `HostView` type.
    View {
        /// The path from the view's `panel` key, such as `crate::views::setlist::Setlist`.
        panel: String,
    },
}

/// A link from one view to another, such as "Play" from a setlist to the player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewLink {
    /// The id of the view it opens.
    pub view: String,
    /// What the user does to follow it.
    pub label: String,
}

/// One view an app declares in `[[package.metadata.workbench.views]]`.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ViewSpec {
    /// A short kebab-case id, unique in the app.
    pub id: String,
    /// The name people see.
    pub title: String,
    /// What the view is for, in a few words.
    pub purpose: String,
    /// When someone uses it.
    pub when: String,
    /// What it shows.
    pub shows: String,
    /// What it deliberately leaves to other views.
    pub leaves_out: String,
    /// The views it leads to.
    pub opens: Vec<ViewLink>,
    /// The view's `HostView` type, or `None` while it is only planned.
    pub panel: Option<String>,
}

/// An app and the views it declares, in the order the manifest lists them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppPlan {
    /// The package name.
    pub package: String,
    /// The package's manifest.
    pub manifest: PathBuf,
    /// The name people see.
    pub title: String,
    /// Every declared view, built or planned. Never empty.
    pub views: Vec<ViewSpec>,
}

impl AppPlan {
    /// Returns the view with `id`.
    pub fn view(&self, id: &str) -> Option<&ViewSpec> {
        self.views.iter().find(|v| v.id == id)
    }
}

/// Returns `id` as people would write it: `song-setup` becomes `Song setup`.
pub fn readable_name(id: &str) -> String {
    let text = id.replace(['-', '_'], " ");
    let mut chars = text.trim().chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// One runnable package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// The package name.
    pub package: String,
    /// The package's manifest.
    pub manifest: PathBuf,
    /// The lib target name, which names the artifact.
    pub lib_name: String,
    /// How it runs.
    pub tier: Tier,
    /// The gedk checkout this target builds against, laid out as
    /// [`Discovery::ok_dir`] is. `None` when no gedk resolves.
    pub ok_dir: Option<PathBuf>,
    /// Whether that copy has module hosting (`host/abi.rs`). [`parse_metadata`] leaves it
    /// false; [`discover`] fills it in.
    pub ok_has_host: bool,
    /// The declared view this target runs, or `None` for a package that is one whole view.
    pub view: Option<String>,
}

/// What a project contains, from `cargo metadata`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Discovery {
    /// The workspace root.
    pub workspace_root: PathBuf,
    /// The gedk source checkout modules here build against: the directory holding
    /// `crates/gedk`, or the vendored crate itself. It is the first Module's resolved
    /// copy, else the first Adapter's. Each target's own copy is [`Target::ok_dir`].
    pub ok_dir: Option<PathBuf>,
    /// Whether any target's gedk has `host/abi.rs`, at
    /// `crates/gedk/src/host/abi.rs` or `src/host/abi.rs` under its checkout. With no
    /// targets, whether `ok_dir`'s does.
    pub ok_has_host: bool,
    /// Runnable packages, sorted by name. An app with declared views has one per built view,
    /// in the order it declares them.
    pub targets: Vec<Target>,
    /// Apps that declare their views, sorted by package.
    pub apps: Vec<AppPlan>,
    /// Packages that depend on gedk but cannot run here, by name.
    pub unhostable: Vec<String>,
    /// Directories of every path package (`source == null`), including the resolved
    /// gedk and gedk-platform, plus the workspace `Cargo.lock`.
    pub watch_roots: Vec<PathBuf>,
}

impl Target {
    /// Returns what tells this target apart from the others of its workspace: the package name,
    /// followed by the view when it runs one.
    pub fn slug(&self) -> String {
        super::canvas::app_slug(&self.package, self.view.as_deref())
    }
}

impl Discovery {
    /// Returns the declared views of `package`, if it declares any.
    pub fn app(&self, package: &str) -> Option<&AppPlan> {
        self.apps.iter().find(|a| a.package == package)
    }
}

/// The package name gedk publishes under.
const OK_PACKAGE: &str = "gedk";

/// The lib target kinds a cdylib or rlib can be built from; `proc-macro` is not one.
const LIB_KINDS: [&str; 5] = ["lib", "rlib", "cdylib", "dylib", "staticlib"];

/// Parses `cargo metadata --format-version 1` output. The error is lowercase and names what
/// was missing. It reads no files, so `ok_has_host` is always false here; [`discover`] fills
/// it in with [`has_host_abi`] and detects `create_app` sandbox crates.
pub fn parse_metadata(json: &str) -> Result<Discovery, String> {
    parse_metadata_with(json, |_| false)
}

/// Returns whether Rust source file `src_path` exports a Workbench sandbox entry
/// (`pub fn create_app(`).
pub fn has_sandbox_entry(src_path: &Path) -> bool {
    std::fs::read_to_string(src_path)
        .is_ok_and(|src| src.contains("pub fn create_app("))
}

/// The most views one app may declare. A plan past this is a mistake, not a canvas.
const MAX_VIEWS: usize = 24;

/// Reads `metadata.workbench.views` of package `p`. An entry that is not a table, has no usable
/// id or repeats one is skipped, so one bad entry does not hide the others. Returns `None` when
/// no usable view is declared.
fn app_plan(p: &Value, package: &str, manifest: &Path) -> Option<AppPlan> {
    let workbench = p.get("metadata")?.get("workbench")?;
    let text = |v: &Value, key: &str| {
        v.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned()
    };
    let mut views: Vec<ViewSpec> = Vec::new();
    for entry in workbench.get("views")?.as_array()? {
        let id = text(entry, "id");
        if !super::template::valid_name(&id) || views.iter().any(|v| v.id == id) {
            continue;
        }
        let title = Some(text(entry, "title"))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| readable_name(&id));
        let opens = entry
            .get("opens")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|link| {
                let view = match link.as_str() {
                    Some(id) => id.trim().to_owned(),
                    None => text(link, "view"),
                };
                (!view.is_empty() && view != id).then(|| ViewLink {
                    view,
                    label: text(link, "label"),
                })
            })
            .collect();
        views.push(ViewSpec {
            title,
            purpose: text(entry, "purpose"),
            when: text(entry, "when"),
            shows: text(entry, "shows"),
            leaves_out: text(entry, "leaves_out"),
            opens,
            panel: Some(text(entry, "panel")).filter(|p| !p.is_empty()),
            id,
        });
        if views.len() == MAX_VIEWS {
            break;
        }
    }
    if views.is_empty() {
        return None;
    }
    let ids: Vec<String> = views.iter().map(|v| v.id.clone()).collect();
    for view in &mut views {
        view.opens.retain(|link| ids.contains(&link.view));
    }
    Some(AppPlan {
        package: package.to_owned(),
        manifest: manifest.to_path_buf(),
        title: Some(text(workbench, "title"))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| readable_name(package)),
        views,
    })
}

fn parse_metadata_with(
    json: &str,
    detect_sandbox: impl Fn(&Path) -> bool,
) -> Result<Discovery, String> {
    let v: Value = serde_json::from_str(json)
        .map_err(|e| format!("cargo metadata output is not json: {e}"))?;
    let workspace_root = PathBuf::from(
        v.get("workspace_root")
            .and_then(Value::as_str)
            .ok_or("cargo metadata output has no workspace_root")?,
    );
    let packages = v
        .get("packages")
        .and_then(Value::as_array)
        .ok_or("cargo metadata output has no packages")?;
    let members: Vec<&str> = v
        .get("workspace_members")
        .and_then(Value::as_array)
        .ok_or("cargo metadata output has no workspace_members")?
        .iter()
        .filter_map(Value::as_str)
        .collect();

    let by_id: HashMap<&str, &Value> = packages
        .iter()
        .filter_map(|p| Some((p.get("id")?.as_str()?, p)))
        .collect();
    let nodes: HashMap<&str, &Value> = v
        .get("resolve")
        .and_then(|r| r.get("nodes"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|n| Some((n.get("id")?.as_str()?, n)))
        .collect();

    let mut targets = Vec::new();
    let mut apps = Vec::new();
    let mut unhostable = Vec::new();
    // The first member's declared gedk path, for when no target resolves a copy.
    let mut first_path: Option<PathBuf> = None;
    // The gedk crate the first Module and the first Adapter resolve.
    let mut module_copy: Option<PathBuf> = None;
    let mut adapter_copy: Option<PathBuf> = None;
    let mut watch_dirs: Vec<PathBuf> = Vec::new();

    for p in packages {
        let Some(manifest) = p
            .get("manifest_path")
            .and_then(Value::as_str)
            .map(PathBuf::from)
        else {
            continue;
        };
        if p.get("source").is_some_and(Value::is_null) {
            if let Some(dir) = manifest.parent() {
                watch_dirs.push(dir.to_path_buf());
            }
        }
        let Some(id) = p.get("id").and_then(Value::as_str) else {
            continue;
        };
        if !members.contains(&id) {
            continue;
        }
        let Some(name) = p.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(ok_dep) = gedk_dependency(p) else {
            continue;
        };
        if first_path.is_none() {
            first_path = ok_dep
                .get("path")
                .and_then(Value::as_str)
                .map(PathBuf::from);
        }
        let lib = p
            .get("targets")
            .and_then(Value::as_array)
            .and_then(|ts| ts.iter().find(|t| has_any(t, "kind", &LIB_KINDS)));
        if let Some(plan) = app_plan(p, name, &manifest) {
            let copy = resolved_gedk(id, ok_dep, &by_id, &nodes, packages);
            let lib_name = lib.and_then(|l| l.get("name")).and_then(Value::as_str);
            let nameable = copy.as_ref().is_some_and(|c| adapter_can_name(&c.source));
            if let Some(lib_name) = lib_name.filter(|_| nameable) {
                if adapter_copy.is_none() {
                    adapter_copy = copy.as_ref().map(|c| c.dir.clone());
                }
                let ok_dir = copy.map(|c| checkout_of(&c.dir));
                targets.extend(plan.views.iter().filter_map(|v| {
                    Some(Target {
                        package: name.to_owned(),
                        manifest: manifest.clone(),
                        lib_name: lib_name.to_owned(),
                        tier: Tier::View {
                            panel: v.panel.clone()?,
                        },
                        ok_dir: ok_dir.clone(),
                        ok_has_host: false,
                        view: Some(v.id.clone()),
                    })
                }));
            } else if plan.views.iter().any(|v| v.panel.is_some()) {
                unhostable.push(name.to_owned());
            }
            apps.push(plan);
            continue;
        }
        let root = p
            .get("metadata")
            .and_then(|m| m.get("workbench"))
            .and_then(|w| w.get("root"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|r| !r.is_empty());
        let tier = match (lib, root) {
            (Some(_), Some(root)) => Some(Tier::Adapter {
                root: root.to_owned(),
            }),
            (Some(lib), None) if has_any(lib, "crate_types", &["cdylib"]) => Some(Tier::Module),
            (Some(lib), None)
                if lib
                    .get("src_path")
                    .and_then(Value::as_str)
                    .is_some_and(|p| detect_sandbox(Path::new(p))) =>
            {
                Some(Tier::Sandbox {
                    root: "crate::create_app".to_owned(),
                })
            }
            _ => None,
        };
        match (
            tier,
            lib.and_then(|l| l.get("name")).and_then(Value::as_str),
        ) {
            (Some(tier), Some(lib_name)) => {
                let copy = resolved_gedk(id, ok_dep, &by_id, &nodes, packages);
                let first = match tier {
                    Tier::Module => &mut module_copy,
                    Tier::Adapter { .. } | Tier::Sandbox { .. } | Tier::View { .. } => {
                        &mut adapter_copy
                    }
                };
                if first.is_none() {
                    *first = copy.as_ref().map(|c| c.dir.clone());
                }
                // An adapter is compiled against the exact copy its crate resolves, so one
                // from a source the generated crate cannot name would not build.
                if matches!(tier, Tier::Adapter { .. } | Tier::Sandbox { .. })
                    && !copy.as_ref().is_some_and(|c| adapter_can_name(&c.source))
                {
                    unhostable.push(name.to_owned());
                    continue;
                }
                targets.push(Target {
                    package: name.to_owned(),
                    manifest,
                    lib_name: lib_name.to_owned(),
                    tier,
                    ok_dir: copy.map(|c| checkout_of(&c.dir)),
                    ok_has_host: false,
                    view: None,
                })
            }
            _ => unhostable.push(name.to_owned()),
        }
    }

    // A module meets the host over the C ABI, so the copy modules use is the one the desk
    // reads diagnostics and vendored sources against.
    let ok_crate = module_copy
        .or(adapter_copy)
        .or(first_path)
        // A dependency without a path (git or registry) still names a package with a
        // manifest.
        .or_else(|| {
            packages
                .iter()
                .find(|p| p.get("name").and_then(Value::as_str) == Some(OK_PACKAGE))
                .and_then(|p| p.get("manifest_path").and_then(Value::as_str))
                .and_then(|m| Path::new(m).parent().map(Path::to_path_buf))
        });
    let ok_dir = ok_crate.map(|c| checkout_of(&c));
    for t in &mut targets {
        if t.ok_dir.is_none() {
            t.ok_dir.clone_from(&ok_dir);
        }
    }

    // Stable, so the views of one app keep the order its manifest lists them in.
    targets.sort_by(|a, b| a.package.cmp(&b.package));
    apps.sort_by(|a, b| a.package.cmp(&b.package));
    unhostable.sort();
    unhostable.dedup();

    watch_dirs.sort();
    watch_dirs.dedup();
    let mut watch_roots: Vec<PathBuf> = watch_dirs
        .iter()
        .filter(|d| !watch_dirs.iter().any(|o| o != *d && d.starts_with(o)))
        .cloned()
        .collect();
    watch_roots.push(workspace_root.join("Cargo.lock"));

    Ok(Discovery {
        workspace_root,
        ok_dir,
        ok_has_host: false,
        targets,
        apps,
        unhostable,
        watch_roots,
    })
}

/// One resolved gedk package.
#[derive(Debug)]
struct OkCopy {
    /// Its crate directory.
    dir: PathBuf,
    /// Its `source`: `None` for a path package, else `git+…` or `registry+…`.
    source: Option<String>,
}

/// Returns the gedk package member `id` builds against. The resolve graph names it
/// exactly; without one, the declared path names it, or the only gedk there is.
fn resolved_gedk(
    id: &str,
    ok_dep: &Value,
    by_id: &HashMap<&str, &Value>,
    nodes: &HashMap<&str, &Value>,
    packages: &[Value],
) -> Option<OkCopy> {
    let copy = |p: &Value| {
        Some(OkCopy {
            dir: Path::new(p.get("manifest_path")?.as_str()?)
                .parent()?
                .to_path_buf(),
            source: p.get("source").and_then(Value::as_str).map(str::to_owned),
        })
    };
    let is_ok = |p: &&Value| p.get("name").and_then(Value::as_str) == Some(OK_PACKAGE);
    if let Some(node) = nodes.get(id) {
        // A normal dependency is what the adapter links; a build dependency is next best.
        let rank = |d: &Value| {
            let kinds: Vec<Option<&str>> = d
                .get("dep_kinds")
                .and_then(Value::as_array)
                .map(|ks| {
                    ks.iter()
                        .map(|k| k.get("kind").and_then(Value::as_str))
                        .collect()
                })
                .unwrap_or_else(|| vec![None]);
            if kinds.contains(&None) {
                Some(0)
            } else if kinds.contains(&Some("build")) {
                Some(1)
            } else {
                None
            }
        };
        return node
            .get("deps")?
            .as_array()?
            .iter()
            .filter_map(|d| {
                let pkg = by_id.get(d.get("pkg")?.as_str()?).copied().filter(is_ok)?;
                Some((rank(d)?, pkg))
            })
            .min_by_key(|(r, _)| *r)
            .and_then(|(_, p)| copy(p));
    }
    if let Some(path) = ok_dep.get("path").and_then(Value::as_str) {
        let found = packages
            .iter()
            .filter(is_ok)
            .find(|p| {
                p.get("manifest_path")
                    .and_then(Value::as_str)
                    .and_then(|m| Path::new(m).parent())
                    == Some(Path::new(path))
            })
            .and_then(copy);
        return Some(found.unwrap_or_else(|| OkCopy {
            dir: PathBuf::from(path),
            source: None,
        }));
    }
    let mut all = packages.iter().filter(is_ok);
    match (all.next(), all.next()) {
        (Some(only), None) => copy(only),
        _ => None,
    }
}

/// Returns whether a generated adapter can depend on gedk from `source` the same
/// way the user crate does: by path, from git, or from crates.io.
fn adapter_can_name(source: &Option<String>) -> bool {
    match source.as_deref() {
        None => true,
        Some(s) => s.starts_with("git+") || CRATES_IO.contains(&s),
    }
}

/// crates.io's index, as a `source` in cargo metadata and Cargo.lock.
pub(crate) const CRATES_IO: [&str; 2] = [
    "registry+https://github.com/rust-lang/crates.io-index",
    "sparse+https://index.crates.io/",
];

/// Returns a package's normal or build dependency on gedk, renamed or not. A
/// dev-dependency does not count: tests are not what the Workbench runs.
fn gedk_dependency(p: &Value) -> Option<&Value> {
    p.get("dependencies")?.as_array()?.iter().find(|d| {
        d.get("name").and_then(Value::as_str) == Some(OK_PACKAGE)
            && d.get("kind").and_then(Value::as_str) != Some("dev")
    })
}

fn has_any(target: &Value, key: &str, wanted: &[&str]) -> bool {
    target.get(key).and_then(Value::as_array).is_some_and(|a| {
        a.iter()
            .any(|k| k.as_str().is_some_and(|k| wanted.contains(&k)))
    })
}

/// Returns the checkout holding gedk crate dir `c`: its grandparent when `c` is
/// `…/crates/gedk`, otherwise `c` itself.
pub(super) fn checkout_of(c: &Path) -> PathBuf {
    let parent = c.parent();
    if c.file_name().is_some_and(|n| n == OK_PACKAGE)
        && parent
            .and_then(Path::file_name)
            .is_some_and(|n| n == "crates")
    {
        if let Some(root) = parent.and_then(Path::parent) {
            return root.to_path_buf();
        }
    }
    c.to_path_buf()
}

/// Returns whether the gedk at `ok_dir` has module hosting (`host/abi.rs`).
pub fn has_host_abi(ok_dir: &Path) -> bool {
    ok_dir.join("crates/gedk/src/host/abi.rs").is_file()
        || ok_dir.join("src/host/abi.rs").is_file()
}

/// Fills in `ok_has_host` on each target from its own copy, and on `d`, asking `has_host`
/// once per distinct copy.
fn fill_hosts(d: &mut Discovery, has_host: impl Fn(&Path) -> bool) {
    let mut seen: HashMap<PathBuf, bool> = HashMap::new();
    let mut check = |dir: Option<&Path>| {
        dir.is_some_and(|dir| {
            *seen
                .entry(dir.to_path_buf())
                .or_insert_with(|| has_host(dir))
        })
    };
    for t in &mut d.targets {
        t.ok_has_host = check(t.ok_dir.as_deref());
    }
    d.ok_has_host = if d.targets.is_empty() {
        check(d.ok_dir.as_deref())
    } else {
        d.targets.iter().any(|t| t.ok_has_host)
    };
}

/// The longest `cargo metadata` may take, including a registry index update.
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(120);

/// The most metadata output read; the largest real workspaces print a few MiB.
const MAX_METADATA_BYTES: usize = 64 << 20;

/// Runs `cargo metadata --format-version 1 --manifest-path <manifest>` and parses it. Blocks;
/// call it off the UI thread. The error is cargo's stderr, trimmed, or the parse error.
pub fn discover(cargo: &Path, manifest: &Path) -> Result<Discovery, String> {
    let args = vec![
        "metadata".to_owned(),
        "--format-version".to_owned(),
        "1".to_owned(),
        "--manifest-path".to_owned(),
        manifest.display().to_string(),
    ];
    let cwd = manifest
        .parent()
        .filter(|p| p.is_dir())
        .map(Path::to_path_buf);
    let spec = super::build::cargo_spec(cargo, args, cwd);

    let cancel = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let timed_out = Arc::new(AtomicBool::new(false));
    {
        let (cancel, done, timed_out) = (
            Arc::clone(&cancel),
            Arc::clone(&done),
            Arc::clone(&timed_out),
        );
        let started = Instant::now();
        // The supervisor only checks a flag, so a small timer thread raises it at the deadline.
        let spawned = std::thread::Builder::new()
            .name("btv-wb-discover-timer".into())
            .spawn(move || {
                while !done.load(Ordering::SeqCst) {
                    if started.elapsed() >= DISCOVER_TIMEOUT {
                        timed_out.store(true, Ordering::SeqCst);
                        cancel.store(true, Ordering::SeqCst);
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            });
        if let Err(err) = spawned {
            eprintln!("btv-app: workbench discovery runs without a timeout: {err}");
        }
    }

    let mut out = String::new();
    let mut overflow = false;
    let exit = run_streaming_spec(
        &spec,
        &[],
        &cancel,
        DEFAULT_TERM_GRACE,
        DEFAULT_PIPE_DRAIN_GRACE,
        |line| {
            if out.len() + line.len() > MAX_METADATA_BYTES {
                overflow = true;
                return false;
            }
            out.push_str(line);
            out.push('\n');
            true
        },
    );
    done.store(true, Ordering::SeqCst);

    match exit {
        StreamingProcessOutcome::SpawnError(e) => Err(format!("Could not start cargo: {e}")),
        StreamingProcessOutcome::Interrupted if overflow => {
            Err("cargo metadata printed more than 64 MiB.".to_owned())
        }
        StreamingProcessOutcome::Interrupted if timed_out.load(Ordering::SeqCst) => {
            Err("cargo metadata did not finish within 2 minutes.".to_owned())
        }
        StreamingProcessOutcome::Interrupted => Err("cargo metadata was stopped.".to_owned()),
        StreamingProcessOutcome::Exited { exit_code, stderr } if exit_code != Some(0) => {
            // A freshly scaffolded workspace (`members = []`) is valid and has no apps yet.
            if stderr.contains("The manifest is virtual, and the workspace has no members") {
                let workspace_root = manifest
                    .parent()
                    .and_then(|p| p.canonicalize().ok())
                    .or_else(|| manifest.parent().map(Path::to_path_buf))
                    .unwrap_or_else(|| manifest.to_path_buf());
                Ok(Discovery {
                    workspace_root,
                    ..Discovery::default()
                })
            } else {
                Err(cargo_error(&stderr))
            }
        }
        StreamingProcessOutcome::Exited { .. } => {
            let mut d = parse_metadata_with(&out, has_sandbox_entry)?;
            fill_hosts(&mut d, has_host_abi);
            Ok(d)
        }
    }
}

/// The most of cargo's stderr an error keeps.
const MAX_ERROR_CHARS: usize = 4000;

/// Returns cargo's stderr from its first `error` line, so "Updating crates.io index" and
/// other progress lines do not bury the reason, cut to [`MAX_ERROR_CHARS`].
fn cargo_error(stderr: &str) -> String {
    let text = stderr.trim();
    let start = text
        .lines()
        .position(|l| l.starts_with("error"))
        .map_or(text, |i| {
            let offset: usize = text.lines().take(i).map(|l| l.len() + 1).sum();
            &text[offset.min(text.len())..]
        });
    let mut s: String = start.chars().take(MAX_ERROR_CHARS).collect();
    if s.is_empty() {
        s = "cargo metadata failed without saying why.".to_owned();
    } else if start.chars().count() > MAX_ERROR_CHARS {
        s.push('…');
    }
    s
}

/// Runs [`discover`] on a `btv-wb-discover` thread and returns a receiver for its one result.
pub fn discover_in_background(
    cargo: PathBuf,
    manifest: PathBuf,
) -> mpsc::Receiver<Result<Discovery, String>> {
    discover_waking(cargo, manifest, &Default::default())
}

pub(crate) fn discover_waking(
    cargo: PathBuf,
    manifest: PathBuf,
    wake: &crate::wake::Wake,
) -> mpsc::Receiver<Result<Discovery, String>> {
    let (tx, rx) = wake.channel();
    let fallback = tx.clone();
    let spawned = std::thread::Builder::new()
        .name("btv-wb-discover".into())
        .spawn(move || {
            let _ = tx.send(discover(&cargo, &manifest));
        });
    if let Err(err) = spawned {
        let _ = fallback.send(Err(format!("Could not start project discovery: {err}")));
    }
    rx
}

/// Returns `<default_gedk_source_dir()>/examples/workbench/Cargo.toml` when it exists.
pub fn examples_manifest() -> Option<PathBuf> {
    let m = gedk::default_gedk_source_dir()?
        .join("examples")
        .join("workbench")
        .join("Cargo.toml");
    m.is_file().then_some(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Real `cargo metadata --format-version 1` output for godot-platform-rs's
    /// `tools/touchdesigner` workspace (cargo 1.100.1), with `/home/<user>/.t3/projects`
    /// written as `/home/dev`, `resolve` dropped, and registry packages cut to their targets.
    const TD: &str = include_str!("../../tests/fixtures/workbench/td-metadata.json");

    fn temp(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("btv-wb-project-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir.canonicalize().expect("canonical")
    }

    #[test]
    fn ultrawide_is_a_persistable_fixed_canvas_size() {
        let preset = Preset::Ultrawide;
        assert!(Preset::ALL.contains(&preset));
        assert!(Preset::FIXED.contains(&preset));
        assert_eq!(preset.fixed_dims(), (1680, 720));
        assert_eq!(preset.label(), "1680×720");
        let value = serde_json::to_value(preset).unwrap();
        assert_eq!(serde_json::from_value::<Preset>(value).unwrap(), preset);
    }

    #[test]
    fn the_touchdesigner_workspace_has_six_modules() {
        let d = parse_metadata(TD).expect("parses");
        let gp = Path::new("/home/dev/godot-platform-rs");
        assert_eq!(d.workspace_root, gp.join("tools/touchdesigner"));
        assert_eq!(d.ok_dir.as_deref(), Some(gp));
        assert!(!d.ok_has_host, "parse_metadata reads no files");
        let names: Vec<&str> = d.targets.iter().map(|t| t.package.as_str()).collect();
        assert_eq!(
            names,
            [
                "gedk-td-counter",
                "gedk-td-meter",
                "tdfam-ok-family-ui",
                "tdfam-ok-palette-drawer",
                "tdfam-ok-param-window",
                "tdfam-ok-synth-strip",
            ]
        );
        assert!(d.targets.iter().all(|t| t.tier == Tier::Module));
        let counter = &d.targets[0];
        assert_eq!(counter.lib_name, "gedk_td_counter");
        assert_eq!(
            counter.manifest,
            gp.join("tools/touchdesigner/examples/counter/Cargo.toml")
        );
        // tdfam-core is a cdylib but does not use gedk, so it is not listed at all.
        assert!(d.unhostable.is_empty());
        assert!(d.watch_roots.contains(&gp.join("crates/gedk")));
        assert!(d
            .watch_roots
            .contains(&gp.join("crates/gedk-platform")));
        assert!(d
            .watch_roots
            .contains(&gp.join("tools/touchdesigner/examples/counter")));
        assert!(d
            .watch_roots
            .contains(&gp.join("tools/touchdesigner/tdfam/native")));
        assert_eq!(
            d.watch_roots.last(),
            Some(&gp.join("tools/touchdesigner/Cargo.lock"))
        );
        assert!(!d
            .watch_roots
            .iter()
            .any(|r| r.starts_with("/home/dev/.cargo")));
    }

    fn package(name: &str, dir: &str, deps: Value, targets: Value, metadata: Value) -> Value {
        json!({
            "name": name,
            "id": format!("path+file://{dir}#{name}@0.1.0"),
            "source": null,
            "manifest_path": format!("{dir}/Cargo.toml"),
            "dependencies": deps,
            "targets": targets,
            "metadata": metadata,
        })
    }

    fn ok_dep(path: &str, kind: Value, rename: Value) -> Value {
        json!([{ "name": "gedk", "source": null, "kind": kind, "rename": rename, "path": path }])
    }

    fn lib(name: &str, types: &[&str]) -> Value {
        json!([{ "kind": types, "crate_types": types, "name": name }])
    }

    fn metadata(root: &str, packages: Vec<Value>, members: &[usize]) -> String {
        let ids: Vec<Value> = members.iter().map(|i| packages[*i]["id"].clone()).collect();
        json!({ "packages": packages, "workspace_members": ids, "workspace_root": root })
            .to_string()
    }

    #[test]
    fn declared_views_make_a_plan_and_only_those_with_a_panel_run() {
        let views = json!([
            {
                "id": "setlist", "title": "Setlist", "purpose": "Pick tonight's songs",
                "panel": "crate::views::setlist::Setlist",
                "opens": [{ "view": "song-setup", "label": "Edit" }, { "view": "gone" }, "setlist"],
            },
            { "id": "song-setup", "opens": ["setlist"] },
            { "id": "../escape", "title": "Not a name" },
            { "title": "No id" },
            { "id": "setlist", "title": "A second setlist" },
            "not a table",
        ]);
        let app = |metadata| {
            package(
                "rehearsal",
                "/r/rehearsal",
                ok_dep("/ok/crates/gedk", Value::Null, Value::Null),
                lib("rehearsal", &["rlib"]),
                metadata,
            )
        };
        let read = |metadata| parse_metadata(&self::metadata("/r", vec![app(metadata)], &[0]));
        // The app people run by itself does not add a frame beside its views.
        let d = read(json!({ "workbench": {
            "views": views, "title": "Rehearsal player", "root": "crate::create_app",
        } }))
            .expect("parses");
        let plan = d.app("rehearsal").expect("plan");
        assert_eq!(plan.title, "Rehearsal player");
        let ids: Vec<&str> = plan.views.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(ids, ["setlist", "song-setup"]);
        assert_eq!(plan.views[1].title, "Song setup");
        // Links to a view that is not there, or to itself, are left out.
        assert_eq!(plan.views[0].opens.len(), 1);
        assert_eq!(plan.views[0].opens[0].label, "Edit");
        assert!(plan.views[1].panel.is_none());

        let [target] = d.targets.as_slice() else {
            panic!("one view runs: {:?}", d.targets);
        };
        assert_eq!(target.view.as_deref(), Some("setlist"));
        assert_eq!(target.slug(), "rehearsal--setlist");
        assert!(matches!(&target.tier, Tier::View { panel } if panel.ends_with("::Setlist")));
        assert!(d.unhostable.is_empty(), "{:?}", d.unhostable);

        // Before any view is built the plan is all there is.
        let d = read(json!({ "workbench": { "views": [{ "id": "setlist" }] } })).expect("parses");
        assert!(d.targets.is_empty() && d.unhostable.is_empty());
        assert_eq!(d.app("rehearsal").expect("plan").title, "Rehearsal");
    }

    #[test]
    fn adapters_unhostable_crates_and_the_gedk_vendor_copy() {
        let ok = "/r/crates/gedk";
        let pkgs = vec![
            package(
                "studio",
                "/r/studio",
                ok_dep(ok, Value::Null, json!("kit")),
                lib("studio", &["lib"]),
                json!({ "workbench": { "root": "crate::app::workbench_root" } }),
            ),
            package(
                "rack-standalone",
                "/r/rack",
                ok_dep(ok, Value::Null, Value::Null),
                json!([{ "kind": ["bin"], "crate_types": ["bin"], "name": "rack" }]),
                Value::Null,
            ),
            package(
                "rack-ui",
                "/r/rack-ui",
                ok_dep(ok, Value::Null, Value::Null),
                lib("rack_ui", &["lib"]),
                Value::Null,
            ),
            package(
                "tests-only",
                "/r/tests-only",
                ok_dep(ok, json!("dev"), Value::Null),
                lib("tests_only", &["cdylib"]),
                Value::Null,
            ),
            package(
                "gedk",
                "/r/crates/gedk",
                json!([]),
                lib("gedk", &["lib"]),
                Value::Null,
            ),
        ];
        let d = parse_metadata(&metadata("/r", pkgs, &[0, 1, 2, 3, 4])).expect("parses");
        assert_eq!(
            d.ok_dir.as_deref(),
            Some(Path::new("/r"))
        );
        assert_eq!(
            d.targets,
            [Target {
                package: "studio".into(),
                manifest: PathBuf::from("/r/studio/Cargo.toml"),
                lib_name: "studio".into(),
                tier: Tier::Adapter {
                    root: "crate::app::workbench_root".into()
                },
                ok_dir: Some(PathBuf::from("/r")),
                ok_has_host: false,
                view: None,
            }]
        );
        assert_eq!(d.unhostable, ["rack-standalone", "rack-ui"]);
        assert_eq!(d.watch_roots.last(), Some(&PathBuf::from("/r/Cargo.lock")));
    }

    /// Adds a `resolve` graph where each `(member, gedk id, kind)` edge exists.
    fn with_resolve(json: &str, edges: &[(usize, &str, Value)], ids: &[Value]) -> String {
        let mut v: Value = serde_json::from_str(json).expect("json");
        let nodes: Vec<Value> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let deps: Vec<Value> = edges
                    .iter()
                    .filter(|(m, _, _)| *m == i)
                    .map(|(_, pkg, kind)| {
                        json!({ "name": "gedk", "pkg": pkg, "dep_kinds": [{ "kind": kind, "target": null }] })
                    })
                    .collect();
                json!({ "id": id, "deps": deps })
            })
            .collect();
        v["resolve"] = json!({ "nodes": nodes, "root": null });
        v.to_string()
    }

    fn ok_package(id: &str, dir: &str, source: Value) -> Value {
        json!({
            "name": "gedk",
            "id": id,
            "source": source,
            "manifest_path": format!("{dir}/Cargo.toml"),
            "dependencies": [],
            "targets": lib("gedk", &["lib"]),
            "metadata": null,
        })
    }

    #[test]
    fn an_adapter_uses_the_gedk_copy_its_crate_resolves() {
        let (a, b) = ("/r/a/crates/gedk", "/r/vendor/okit");
        let git_dir = "/home/dev/.cargo/git/checkouts/gedk-1a2b/8d298cb/crates/gedk";
        let git_src = "git+https://github.com/offlineartisan/gedk?branch=master#8d298cb0";
        let alt_src = "registry+https://my.example/index";
        let adapter = |name: &str, dep: &str| {
            package(
                name,
                &format!("/r/{name}"),
                ok_dep(dep, Value::Null, Value::Null),
                lib(name, &["lib"]),
                json!({ "workbench": { "root": "crate::root" } }),
            )
        };
        let pkgs = vec![
            // A module listed first, on copy b: the old rule took its path for the project.
            package(
                "m",
                "/r/m",
                ok_dep(b, Value::Null, Value::Null),
                lib("m", &["cdylib"]),
                Value::Null,
            ),
            adapter("studio", a),
            adapter("viewer", b),
            ok_package("ok-a", a, Value::Null),
            ok_package("ok-b", b, Value::Null),
        ];
        let ids: Vec<Value> = pkgs.iter().map(|p| p["id"].clone()).collect();
        let base = metadata("/r", pkgs, &[0, 1, 2]);
        let edges = [
            (0, "ok-b", Value::Null),
            (1, "ok-a", Value::Null),
            (2, "ok-a", json!("dev")),
            (2, "ok-b", Value::Null),
        ];
        let d = parse_metadata(&with_resolve(&base, &edges, &ids)).expect("parses");
        // The module's copy is the project's; each adapter builds against its own.
        assert_eq!(d.ok_dir.as_deref(), Some(Path::new(b)));
        let copies: Vec<(&str, Option<&Path>)> = d
            .targets
            .iter()
            .map(|t| (t.package.as_str(), t.ok_dir.as_deref()))
            .collect();
        // viewer links copy b; its dev-dependency on a does not count.
        assert_eq!(
            copies,
            [
                ("m", Some(Path::new(b))),
                ("studio", Some(Path::new("/r/a"))),
                ("viewer", Some(Path::new(b))),
            ]
        );
        assert!(d.unhostable.is_empty());

        // A git copy is the checkout cargo made; the adapter names the same git source.
        let pkgs = vec![
            adapter("studio", ""),
            ok_package("ok-git", git_dir, json!(git_src)),
        ];
        let ids: Vec<Value> = pkgs.iter().map(|p| p["id"].clone()).collect();
        let mut base: Value = serde_json::from_str(&metadata("/r", pkgs, &[0])).expect("json");
        base["packages"][0]["dependencies"][0]["path"] = Value::Null;
        let json = with_resolve(&base.to_string(), &[(0, "ok-git", Value::Null)], &ids);
        let d = parse_metadata(&json).expect("parses");
        assert_eq!(
            d.ok_dir.as_deref(),
            Some(Path::new(
                "/home/dev/.cargo/git/checkouts/gedk-1a2b/8d298cb"
            ))
        );
        assert_eq!(d.targets.len(), 1);

        // A registry other than crates.io cannot be named by the adapter.
        let pkgs = vec![
            adapter("studio", ""),
            ok_package("ok-alt", "/c/okit", json!(alt_src)),
        ];
        let ids: Vec<Value> = pkgs.iter().map(|p| p["id"].clone()).collect();
        let json = with_resolve(
            &metadata("/r", pkgs, &[0]),
            &[(0, "ok-alt", Value::Null)],
            &ids,
        );
        let d = parse_metadata(&json).expect("parses");
        assert!(d.targets.is_empty());
        assert_eq!(d.unhostable, ["studio"]);
    }

    #[test]
    fn each_target_is_gated_by_its_own_gedk_copy() {
        let dir = temp("hosts");
        let (new, old) = (dir.join("new"), dir.join("old/crates/gedk"));
        std::fs::create_dir_all(new.join("src/host")).expect("new kit");
        std::fs::write(new.join("src/host/abi.rs"), "").expect("abi");
        std::fs::create_dir_all(old.join("src")).expect("old kit");
        let (new_s, old_s) = (new.to_string_lossy(), old.to_string_lossy());
        let pkgs = vec![
            // The adapter comes first, on a copy that predates hosting.
            package(
                "studio",
                "/r/studio",
                ok_dep(&old_s, Value::Null, Value::Null),
                lib("studio", &["lib"]),
                json!({ "workbench": { "root": "crate::root" } }),
            ),
            package(
                "m",
                "/r/m",
                ok_dep(&new_s, Value::Null, Value::Null),
                lib("m", &["cdylib"]),
                Value::Null,
            ),
            package(
                "m2",
                "/r/m2",
                ok_dep(&new_s, Value::Null, Value::Null),
                lib("m2", &["cdylib"]),
                Value::Null,
            ),
            ok_package("ok-old", &old_s, Value::Null),
            ok_package("ok-new", &new_s, Value::Null),
        ];
        let ids: Vec<Value> = pkgs.iter().map(|p| p["id"].clone()).collect();
        let edges = [
            (0, "ok-old", Value::Null),
            (1, "ok-new", Value::Null),
            (2, "ok-new", Value::Null),
        ];
        let json = with_resolve(&metadata("/r", pkgs, &[0, 1, 2]), &edges, &ids);
        let mut d = parse_metadata(&json).expect("parses");
        let asked = std::cell::Cell::new(0);
        fill_hosts(&mut d, |p| {
            asked.set(asked.get() + 1);
            has_host_abi(p)
        });
        // Modules meet the desk through the module's copy, whatever the adapter uses.
        assert_eq!(d.ok_dir.as_deref(), Some(new.as_path()));
        let hosts: Vec<(&str, bool)> = d
            .targets
            .iter()
            .map(|t| (t.package.as_str(), t.ok_has_host))
            .collect();
        assert_eq!(hosts, [("m", true), ("m2", true), ("studio", false)]);
        assert!(d.ok_has_host, "one target can run");
        assert_eq!(
            d.targets[2].ok_dir.as_deref(),
            Some(dir.join("old").as_path())
        );
        assert_eq!(asked.get(), 2, "each copy is checked once");

        // With no targets, the project's copy decides.
        let mut none = Discovery {
            ok_dir: Some(dir.join("old")),
            ..Discovery::default()
        };
        fill_hosts(&mut none, has_host_abi);
        assert!(!none.ok_has_host);
        none.ok_dir = Some(new.clone());
        fill_hosts(&mut none, has_host_abi);
        assert!(none.ok_has_host);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_vendored_crate_without_a_crates_dir_is_its_own_checkout() {
        let pkgs = vec![package(
            "m",
            "/p/m",
            ok_dep("/p/third_party/okit", Value::Null, Value::Null),
            lib("m", &["cdylib", "rlib"]),
            Value::Null,
        )];
        let d = parse_metadata(&metadata("/p", pkgs, &[0])).expect("parses");
        assert_eq!(d.ok_dir.as_deref(), Some(Path::new("/p/third_party/okit")));
        assert_eq!(d.targets[0].tier, Tier::Module);
        // The root package directory holds the member, so only one tree is watched.
        let nested = vec![
            package("a", "/p", json!([]), lib("a", &["lib"]), Value::Null),
            package("b", "/p/b", json!([]), lib("b", &["lib"]), Value::Null),
        ];
        let d = parse_metadata(&metadata("/p", nested, &[0, 1])).expect("parses");
        assert_eq!(
            d.watch_roots,
            [PathBuf::from("/p"), PathBuf::from("/p/Cargo.lock")]
        );
        assert_eq!(d.ok_dir, None);
    }

    #[test]
    fn malformed_metadata_names_what_is_missing() {
        assert!(parse_metadata("nope").unwrap_err().contains("not json"));
        assert!(parse_metadata("{}").unwrap_err().contains("workspace_root"));
        assert!(parse_metadata(r#"{"workspace_root":"/x"}"#)
            .unwrap_err()
            .contains("packages"));
        assert!(parse_metadata(r#"{"workspace_root":"/x","packages":[]}"#)
            .unwrap_err()
            .contains("workspace_members"));
    }

    #[test]
    fn host_abi_is_found_in_either_layout() {
        let dir = temp("abi");
        assert!(!has_host_abi(&dir));
        std::fs::create_dir_all(dir.join("src/host")).expect("mkdir");
        std::fs::write(dir.join("src/host/abi.rs"), "").expect("write");
        assert!(has_host_abi(&dir));
        let dir2 = temp("abi2");
        std::fs::create_dir_all(dir2.join("crates/gedk/src/host")).expect("mkdir");
        std::fs::write(dir2.join("crates/gedk/src/host/abi.rs"), "").expect("write");
        assert!(has_host_abi(&dir2));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn the_store_adds_saves_and_loads() {
        let dir = temp("store");
        let proj = dir.join("proj");
        std::fs::create_dir_all(&proj).expect("proj");
        let mut store = ProjectStore::load(&dir.join("data"));
        assert!(store.records.is_empty());
        assert_eq!(
            store.add(&proj),
            Err("There is no Cargo.toml in that folder.".to_owned())
        );
        assert_eq!(
            store.add(&dir.join("missing")),
            Err("Nothing is at that path.".to_owned())
        );
        assert_eq!(
            store.add(Path::new("  ")),
            Err("Enter a folder or a Cargo.toml path.".to_owned())
        );
        std::fs::write(proj.join("Cargo.toml"), "[package]").expect("manifest");
        std::fs::write(proj.join("README.md"), "").expect("readme");
        assert_eq!(
            store.add(&proj.join("README.md")),
            Err("Choose a folder or its Cargo.toml.".to_owned())
        );
        assert_eq!(store.add(&proj), Ok(0));
        assert_eq!(store.add(&proj.join("Cargo.toml")), Ok(0));
        assert_eq!(store.add(&proj.join(".")), Ok(0));
        assert_eq!(store.records[0].manifest, proj.join("Cargo.toml"));
        store.records[0].preset = Preset::Hd;
        store.records[0].scale = 2.0;
        store.records[0].last_target = Some("counter".into());
        store.save().expect("save");
        assert!(!dir.join("data/projects.json.tmp").exists());
        let back = ProjectStore::load(&dir.join("data"));
        assert_eq!(back, store);
        let mut back = back;
        back.remove(5);
        back.remove(0);
        assert!(back.records.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_store_is_set_aside_and_bad_scales_reset() {
        let dir = temp("corrupt");
        std::fs::write(dir.join("projects.json"), "{ not json").expect("write");
        let store = ProjectStore::load(&dir);
        assert!(store.records.is_empty());
        assert!(dir.join("projects.json.bad").exists());
        assert!(!dir.join("projects.json").exists());
        std::fs::write(
            dir.join("projects.json"),
            r#"{"projects":[{"manifest":"/a/Cargo.toml","scale":-3}]}"#,
        )
        .expect("write");
        let store = ProjectStore::load(&dir);
        assert_eq!(store.records[0].scale, 1.0);
        assert_eq!(store.records[0].preset, Preset::Fit);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cargo_errors_skip_progress_lines() {
        let e = cargo_error(
            "    Updating crates.io index\nerror: failed to parse manifest at `/x/Cargo.toml`\n\nCaused by:\n  oops",
        );
        assert!(e.starts_with("error: failed to parse manifest"));
        assert!(e.ends_with("oops"));
        assert_eq!(
            cargo_error("  "),
            "cargo metadata failed without saying why."
        );
        assert!(cargo_error(&"e".repeat(5000)).ends_with('…'));
    }

    #[test]
    fn discover_reads_a_real_workspace() {
        let dir = temp("discover");
        std::fs::create_dir_all(dir.join("m/src")).expect("mkdir");
        std::fs::write(
            dir.join("m/Cargo.toml"),
            "[package]\nname = \"m\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[lib]\ncrate-type = [\"cdylib\"]\n[workspace]\n",
        )
        .expect("manifest");
        std::fs::write(dir.join("m/src/lib.rs"), "").expect("lib");
        let cargo = crate::workbench::cargo_binary();
        let rx = discover_in_background(cargo.clone(), dir.join("m/Cargo.toml"));
        let d = rx
            .recv_timeout(Duration::from_secs(60))
            .expect("one result")
            .expect("discovers");
        assert_eq!(d.workspace_root, dir.join("m"));
        // It does not use gedk, so nothing runs here.
        assert!(d.targets.is_empty() && d.unhostable.is_empty());
        assert_eq!(d.watch_roots, [dir.join("m"), dir.join("m/Cargo.lock")]);

        std::fs::write(dir.join("m/Cargo.toml"), "[package\n").expect("break");
        let err = discover(&cargo, &dir.join("m/Cargo.toml")).expect_err("broken manifest");
        assert!(err.starts_with("error"), "{err}");
        let err = discover(&dir.join("no-cargo"), &dir.join("m/Cargo.toml")).expect_err("no cargo");
        assert!(err.starts_with("Could not start cargo"), "{err}");

        // An empty virtual workspace (`members = []`) discovers as empty rather than failing.
        let empty = dir.join("empty-ws");
        std::fs::create_dir_all(&empty).expect("empty dir");
        std::fs::write(
            empty.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = []\n",
        )
        .expect("empty ws");
        let empty_d = discover(&cargo, &empty.join("Cargo.toml")).expect("empty virtual workspace");
        assert_eq!(empty_d.workspace_root, empty.canonicalize().unwrap());
        assert!(empty_d.targets.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn examples_live_under_the_gedk_checkout() {
        if let Some(m) = examples_manifest() {
            assert!(m.ends_with("examples/workbench/Cargo.toml"));
            assert!(m.is_file());
        }
    }

    #[test]
    fn sandbox_crate_with_create_app_is_detected_as_tier_sandbox() {
        let dir = temp("sandbox-detect");
        let src_dir = dir.join("src");
        std::fs::create_dir_all(&src_dir).expect("mkdir");
        let lib_rs = src_dir.join("lib.rs");
        std::fs::write(
            &lib_rs,
            "use gedk::prelude::*;\npub fn create_app(app: &mut App) -> Entity<AppView> { todo!() }\n",
        )
        .expect("write lib.rs");
        assert!(has_sandbox_entry(&lib_rs));

        let plain_rs = src_dir.join("plain.rs");
        std::fs::write(&plain_rs, "pub fn helper() {}\n").expect("write plain.rs");
        assert!(!has_sandbox_entry(&plain_rs));

        let meta = serde_json::json!({
            "workspace_root": dir,
            "workspace_members": ["sb#0.1.0"],
            "packages": [
                {
                    "id": "sb#0.1.0",
                    "name": "gedk_app",
                    "manifest_path": dir.join("Cargo.toml"),
                    "source": null,
                    "dependencies": [
                        { "name": "gedk", "path": "/opt/ok/crates/gedk" }
                    ],
                    "targets": [
                        {
                            "name": "gedk_app",
                            "kind": ["lib"],
                            "crate_types": ["lib"],
                            "src_path": lib_rs
                        }
                    ],
                    "metadata": null
                },
                {
                    "id": "ok#0.1.0",
                    "name": "gedk",
                    "manifest_path": "/opt/ok/crates/gedk/Cargo.toml",
                    "source": null,
                    "dependencies": [],
                    "targets": [],
                    "metadata": null
                }
            ],
            "resolve": {
                "nodes": [
                    {
                        "id": "sb#0.1.0",
                        "deps": [{ "pkg": "ok#0.1.0", "name": "gedk" }]
                    }
                ]
            }
        });
        let d = parse_metadata_with(&meta.to_string(), has_sandbox_entry).expect("parse");
        assert_eq!(d.targets.len(), 1);
        assert_eq!(d.targets[0].package, "gedk_app");
        assert_eq!(
            d.targets[0].tier,
            Tier::Sandbox {
                root: "crate::create_app".to_owned()
            }
        );
        assert_eq!(d.targets[0].ok_dir, Some(PathBuf::from("/opt/ok")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
