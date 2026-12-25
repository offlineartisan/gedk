//! Projects: the store, background discovery across every added project, and the anchored
//! "Import folder" popover.

mod fieldbook;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;

use gedk::prelude::*;
use gedk::AnyElement;

use super::agent::dir_name;
use super::{palette, Workbench};
use crate::ui::css::{self, Ty};
use crate::ui::theme::DeskPalette;
use crate::workbench::canvas::AppKey;
use crate::workbench::project::{self, Discovery, ProjectStore, Target};

/// The adapter caveat, shown on adapter targets.
pub(super) const ADAPTER_COPY: &str =
    "This app starts fresh on each reload. File dialogs, clipboard and child windows don't run here.";
/// The tooltip on the unhostable-crates line.
pub(super) const UNHOSTABLE_TIP: &str =
    "Export gedk_module, or name a workbench_root under [package.metadata.workbench]. Every app in a project must use the same gedk copy.";

const TEXT: Ty = Ty::mono_ui(13.0, 1.5);
const LABEL: Ty = Ty::mono_ui(12.0, 1.5);
const SMALL: Ty = Ty::mono_ui(11.0, 1.5);

/// Background read state for one project's discovery.
#[derive(Debug)]
pub(super) enum RefreshState {
    /// No read in flight and no active error.
    Idle,
    /// `cargo metadata` is running.
    Pending(mpsc::Receiver<Result<Discovery, String>>),
    /// The last read failed; shown in one line on the strip's status line.
    Failed(String),
}

/// One project's discovery: keeps the last good [`Discovery`] across in-flight and failed
/// re-reads so apps never disappear from the canvas mid-edit.
#[derive(Debug)]
pub(super) struct DiscoverySlot {
    /// The last successful discovery, if any.
    pub current: Option<Discovery>,
    /// Current background read / error state.
    pub refresh: RefreshState,
}

impl DiscoverySlot {
    /// A slot that has never been read and has no read in flight.
    pub(super) fn idle() -> Self {
        Self {
            current: None,
            refresh: RefreshState::Idle,
        }
    }

    /// Returns whether a `cargo metadata` read is currently in flight for this slot.
    pub(super) fn is_pending(&self) -> bool {
        matches!(self.refresh, RefreshState::Pending(_))
    }

    /// Returns whether the last read for this slot failed.
    pub(super) fn is_failed(&self) -> bool {
        matches!(self.refresh, RefreshState::Failed(_))
    }

    #[cfg(test)]
    pub(super) fn ready(d: Discovery) -> Self {
        Self {
            current: Some(d),
            refresh: RefreshState::Idle,
        }
    }

    #[cfg(test)]
    pub(super) fn pending(rx: mpsc::Receiver<Result<Discovery, String>>) -> Self {
        Self {
            current: None,
            refresh: RefreshState::Pending(rx),
        }
    }

    #[cfg(test)]
    pub(super) fn failed(err: impl Into<String>) -> Self {
        Self {
            current: None,
            refresh: RefreshState::Failed(err.into()),
        }
    }
}

/// The projects the user added and what each contains.
pub(super) struct Projects {
    pub wake: crate::wake::Wake,
    /// The persisted list.
    pub store: ProjectStore,
    /// One slot per `store.records` entry, same order.
    pub slots: Vec<DiscoverySlot>,
    /// The path entry's state, created on first render of the Import folder popover.
    pub path_input: Option<Entity<TextInputState>>,
    /// The last add error, shown inside the Import folder popover.
    pub add_error: Option<String>,
    // Archived catalog fixtures. Normal imports only offer user-supplied paths.
    pub studio: Option<PathBuf>,
    pub atlas: Option<PathBuf>,
    pub atlas_search: Option<Entity<TextInputState>>,
    pub fieldbook_root: Option<PathBuf>,
    pub fieldbook_catalog: Option<std::sync::Arc<crate::workbench::fieldbook::CatalogIndex>>,
    pub fieldbook: Option<fieldbook::Browser>,
    atlas_groups: Rc<Vec<AtlasGroup>>,
    atlas_query: Option<String>,
    atlas_matches: Rc<Vec<AtlasMatch>>,
    atlas_scroll: ScrollHandle,
}

/// Returns the gedk crate a new module builds against: `crates/gedk` under the
/// source checkout, or the checkout itself when it is the crate.
pub(super) fn gedk_crate() -> Option<PathBuf> {
    let root = gedk::default_gedk_source_dir()?;
    let nested = root.join("crates").join("gedk");
    if nested.join("Cargo.toml").is_file() {
        Some(nested)
    } else if root.join("src").join("host").is_dir() {
        Some(root)
    } else {
        None
    }
}

/// Returns a local gedk crate containing `src/software.rs` (`SoftwareRunner`) when
/// available on this machine, checking `GEDK_PATH`, `~/code/gedk`, and the
/// default gedk checkout.
pub(super) fn gedk_software_crate() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(env_path) = std::env::var_os("GEDK_PATH") {
        if !env_path.is_empty() {
            candidates.push(PathBuf::from(env_path));
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join("code").join("gedk"));
    }
    if let Some(default) = gedk::default_gedk_source_dir() {
        candidates.push(default);
    }
    for base in candidates {
        let nested = base.join("crates").join("gedk");
        if nested.join("src/software.rs").is_file() {
            return Some(nested);
        }
        if base.join("src/software.rs").is_file() {
            return Some(base);
        }
    }
    None
}

/// Expands a leading `~` and trims what the user typed or dropped.
pub(super) fn expand_path(raw: &str, home: Option<&Path>) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_matches(|c| c == '"' || c == '\'');
    let trimmed = trimmed.strip_prefix("file://").unwrap_or(trimmed);
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "~" {
        return home.map(Path::to_path_buf);
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return home.map(|h| h.join(rest));
    }
    Some(PathBuf::from(trimmed))
}

/// Returns `$HOME` when it is set.
pub(super) fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

impl Projects {
    /// Loads the store from `data_dir`, with every slot `Idle`.
    pub(super) fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("projects.json");
        // A desk that never added a project has no file, and needs no parse to say so.
        let store = if path.exists() {
            ProjectStore::load(data_dir)
        } else {
            ProjectStore {
                path,
                records: Vec::new(),
            }
        };
        let slots = store
            .records
            .iter()
            .map(|_| DiscoverySlot::idle())
            .collect();
        Self {
            store,
            wake: Default::default(),
            slots,
            path_input: None,
            add_error: None,
            // A source checkout may contain retired catalogs. Never register them
            // implicitly in a user's Workbench.
            atlas: None,
            fieldbook_root: None,
            fieldbook_catalog: None,
            fieldbook: None,
            atlas_search: None,
            atlas_groups: Rc::new(Vec::new()),
            atlas_query: None,
            atlas_matches: Rc::new(Vec::new()),
            atlas_scroll: ScrollHandle::new(),
            studio: None,
        }
    }

    /// Starts discovery for every project that has not been read yet and is idle.
    pub(super) fn discover_all(&mut self, cargo: &Path) {
        for i in 0..self.store.records.len() {
            if self
                .slots
                .get(i)
                .is_some_and(|s| s.current.is_none() && matches!(s.refresh, RefreshState::Idle))
            {
                self.discover(i, cargo);
            }
        }
    }

    /// Re-runs discovery for every project whose last read failed, returning whether any restarted.
    pub(super) fn rediscover_failed(&mut self, cargo: &Path) -> bool {
        let mut restarted = false;
        for i in 0..self.store.records.len() {
            if self.slots.get(i).is_some_and(DiscoverySlot::is_failed) {
                self.discover(i, cargo);
                restarted = true;
            }
        }
        restarted
    }

    /// Starts discovery for project `i` with `cargo` unless one is already in flight, keeping
    /// the last good [`Discovery`] intact until the new read completes.
    pub(super) fn discover(&mut self, i: usize, cargo: &Path) {
        let Some(record) = self.store.records.get(i) else {
            return;
        };
        if self.slots.get(i).is_some_and(DiscoverySlot::is_pending) {
            return;
        }
        let rx = project::discover_waking(cargo.to_path_buf(), record.manifest.clone(), &self.wake);
        if let Some(slot) = self.slots.get_mut(i) {
            slot.refresh = RefreshState::Pending(rx);
        }
    }

    /// Starts discovery for the project matching `ws` unless a read is already in flight.
    pub(super) fn discover_workspace(&mut self, ws: &Path, cargo: &Path) -> bool {
        let Some(i) = self.project_index_for_workspace(ws) else {
            return false;
        };
        if self.slots.get(i).is_some_and(DiscoverySlot::is_pending) {
            return false;
        }
        self.discover(i, cargo);
        true
    }

    /// Returns whether discovery for `ws` is currently running.
    pub(super) fn is_workspace_pending(&self, ws: &Path) -> bool {
        self.project_index_for_workspace(ws)
            .and_then(|i| self.slots.get(i))
            .is_some_and(DiscoverySlot::is_pending)
    }

    /// Collects finished discoveries and returns the indices of slots that transitioned.
    /// Failed reads keep the slot's last good [`Discovery`] intact.
    pub(super) fn poll(&mut self) -> Vec<usize> {
        let mut finished = Vec::new();
        for (i, slot) in self.slots.iter_mut().enumerate() {
            let RefreshState::Pending(rx) = &slot.refresh else {
                continue;
            };
            match rx.try_recv() {
                Ok(Ok(d)) => {
                    slot.current = Some(d);
                    slot.refresh = RefreshState::Idle;
                    finished.push(i);
                }
                Ok(Err(e)) => {
                    slot.refresh = RefreshState::Failed(e);
                    finished.push(i);
                }
                Err(mpsc::TryRecvError::Empty) => continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    slot.refresh = RefreshState::Failed(
                        "Reading the project stopped before it finished.".into(),
                    );
                    finished.push(i);
                }
            }
        }
        finished
    }

    /// Adds and saves a project from a folder or manifest path, starts its discovery if
    /// needed, and returns its index. The error is user-facing copy.
    pub(super) fn add(&mut self, path: &Path, cargo: &Path) -> Result<usize, String> {
        let before = self.store.records.len();
        let i = self.store.add(path)?;
        if self.store.records.len() > before {
            if let Err(e) = self.store.save() {
                eprintln!("btv-app: could not save workbench projects: {e}");
            }
        }
        while self.slots.len() < self.store.records.len() {
            self.slots.push(DiscoverySlot::idle());
        }
        self.add_error = None;
        if self
            .slots
            .get(i)
            .is_some_and(|s| !s.is_pending() && (s.current.is_none() || s.is_failed()))
        {
            self.discover(i, cargo);
        }
        Ok(i)
    }

    /// Finds the project index matching workspace root `ws`, checking both the last good
    /// discovery and the stored manifest path so pending or failed slots are always found.
    pub(super) fn project_index_for_workspace(&self, ws: &Path) -> Option<usize> {
        for (i, slot) in self.slots.iter().enumerate() {
            if let Some(d) = &slot.current {
                if d.workspace_root == ws {
                    return Some(i);
                }
            }
        }
        if let Some(i) = self
            .store
            .records
            .iter()
            .position(|r| r.manifest.parent() == Some(ws))
        {
            return Some(i);
        }
        let canon_ws = ws.canonicalize().ok();
        self.store.records.iter().position(|r| {
            let parent = r.manifest.parent();
            if let Some(cws) = canon_ws.as_deref() {
                if parent == Some(cws) {
                    return true;
                }
            }
            parent
                .and_then(|p| p.canonicalize().ok())
                .is_some_and(|cp| cp == ws || canon_ws.as_deref() == Some(cp.as_path()))
        })
    }

    /// Returns the last good discovery for workspace root `ws`, if any.
    pub(super) fn discovery_for_workspace(&self, ws: &Path) -> Option<&Discovery> {
        self.slots
            .iter()
            .filter_map(|s| s.current.as_ref())
            .find(|d| d.workspace_root == ws)
    }

    /// Returns every hostable target across all projects with a last good discovery,
    /// deduplicated by [`AppKey`].
    pub(super) fn all_hostable_targets(&self) -> Vec<(usize, &Discovery, &Target)> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for (i, slot) in self.slots.iter().enumerate() {
            let Some(d) = slot.current.as_ref() else {
                continue;
            };
            for t in &d.targets {
                if !t.ok_has_host {
                    continue;
                }
                let key = AppKey::of(&d.workspace_root, t);
                if seen.insert(key) {
                    out.push((i, d, t));
                }
            }
        }
        out
    }

    /// Finds the discovery and target matching `key`, if hostable and present in the last good
    /// discovery.
    pub(super) fn find_target(&self, key: &AppKey) -> Option<(usize, &Discovery, &Target)> {
        for (i, slot) in self.slots.iter().enumerate() {
            let Some(d) = slot.current.as_ref() else {
                continue;
            };
            if d.workspace_root != key.workspace {
                continue;
            }
            if let Some(t) = d
                .targets
                .iter()
                .find(|t| t.package == key.package && t.view == key.view && t.ok_has_host)
            {
                return Some((i, d, t));
            }
        }
        None
    }

    /// Returns the name of the first project being read for the first time, if any. A re-read
    /// of a project that is already on the canvas stays quiet, so the strip does not blink
    /// "Reading…" every couple of seconds while T3 Code builds.
    pub(super) fn pending_name(&self) -> Option<String> {
        self.slots
            .iter()
            .enumerate()
            .find_map(|(i, s)| (s.is_pending() && s.current.is_none()).then(|| self.name(i)))
    }

    /// Returns the first failed project's name and first line of its error, if any.
    pub(super) fn first_failure(&self) -> Option<(String, String)> {
        self.slots
            .iter()
            .enumerate()
            .find_map(|(i, s)| match &s.refresh {
                RefreshState::Failed(e) => {
                    let line = e
                        .lines()
                        .find(|l| !l.trim().is_empty())
                        .unwrap_or(e)
                        .trim()
                        .to_owned();
                    Some((self.name(i), line))
                }
                _ => None,
            })
    }

    /// Every failed project's name and first error line, for a retry affordance.
    pub(super) fn failures(&self) -> Vec<(String, String)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| match &s.refresh {
                RefreshState::Failed(e) => {
                    let line = e
                        .lines()
                        .find(|l| !l.trim().is_empty())
                        .unwrap_or(e)
                        .trim()
                        .to_owned();
                    Some((self.name(i), line))
                }
                _ => None,
            })
            .collect()
    }

    /// Total unhostable crates across all projects with a last good discovery.
    pub(super) fn unhostable_summary(&self) -> Option<String> {
        let mut total = 0usize;
        let mut any_hostable = false;
        for slot in &self.slots {
            if let Some(d) = &slot.current {
                total += d.unhostable.len();
                any_hostable |= d.targets.iter().any(|t| t.ok_has_host);
            }
        }
        let more = if any_hostable { " more" } else { "" };
        match total {
            0 => None,
            1 => Some(format!("1{more} crate uses gedk but can't load here.")),
            n => Some(format!("{n}{more} crates use gedk but can't load here.")),
        }
    }

    /// Returns project `i`'s short name: its workspace folder once read, else its folder.
    pub(super) fn name(&self, i: usize) -> String {
        if let Some(d) = self.slots.get(i).and_then(|s| s.current.as_ref()) {
            return dir_name(&d.workspace_root);
        }
        self.store
            .records
            .get(i)
            .map(|r| dir_name(r.manifest.parent().unwrap_or(&r.manifest)))
            .unwrap_or_default()
    }
}

/// Returns the line under a project's targets that names crates the Workbench cannot run.
#[cfg(test)]
pub(super) fn unhostable_line(d: &Discovery) -> Option<String> {
    let n = d.unhostable.len();
    let more = if d.targets.is_empty() { "" } else { " more" };
    match n {
        0 => None,
        1 => Some(format!("1{more} crate uses gedk but can't load here.")),
        n => Some(format!("{n}{more} crates use gedk but can't load here.")),
    }
}

fn action_button(
    id: &'static str,
    name: &'static str,
    label: &'static str,
    p: DeskPalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    css::press(id, name, on_click)
        .border_1()
        .border_color(p.border_strong)
        .px(px(10.0))
        .py(px(5.0))
        .flex_shrink_0()
        .hover(move |s| s.bg(p.surface_hover))
        .focus(move |s| s.border_color(p.accent))
        .child(css::line(LABEL, p.accent, label))
}

pub(super) fn ensure_path_input(
    slot: &mut Option<Entity<TextInputState>>,
    cx: &mut Context<Workbench>,
) -> Entity<TextInputState> {
    if let Some(existing) = slot {
        return existing.clone();
    }
    let weak = cx.weak_entity();
    let entity = cx.new_entity(|icx| {
        TextInputState::new(icx)
            .a11y_label("Project folder or Cargo.toml")
            .on_submit(move |text, _, app| {
                let text = text.to_owned();
                if let Some(wb) = weak.upgrade() {
                    app.update_entity(&wb, |this, cx| {
                        this.add_typed_path(&text);
                        cx.notify();
                    });
                }
            })
    });
    // Typing must redraw the popover so Add project's disabled state tracks the path.
    cx.observe(&entity, |_, _, cx| cx.notify()).detach();
    *slot = Some(entity.clone());
    entity
}

fn entry(
    state: &Entity<TextInputState>,
    placeholder: &str,
    p: DeskPalette,
    window: &Window,
    cx: &App,
) -> Div {
    let st = state.read(cx);
    crate::ui::adw::entry(
        state,
        st.text().is_empty(),
        st.focus_handle().is_focused(window),
        placeholder,
        30.0,
        8.0,
        p.ground,
        Some((p.border_strong, p.accent)),
        p.ink,
        p.ink_muted,
    )
}

/// Scan only on demand. Opening the picker needs no Cargo processes or network.
struct AtlasGroup {
    manifest: PathBuf,
    name: String,
    packages: Vec<String>,
}

struct AtlasMatch {
    manifest: PathBuf,
    group_name: String,
    target: Option<String>,
    title: String,
    a11y_label: String,
    id: String,
    info: String,
}

fn atlas_groups(root: &Path) -> Vec<AtlasGroup> {
    fn projects_at(root: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.path().join("Cargo.toml").is_file())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        names.sort();
        names
    }
    projects_at(root)
        .into_iter()
        .filter_map(|name| {
            let path = root.join(&name);
            let packages = projects_at(&path);
            (!packages.is_empty()).then(|| AtlasGroup {
                manifest: path.join("Cargo.toml"),
                name,
                packages,
            })
        })
        .collect()
}

fn browse_atlas(wb: &mut Workbench, window: &mut Window, cx: &mut Context<Workbench>) {
    let Some(root) = &wb.projects.atlas else {
        return;
    };
    if wb.projects.atlas_groups.is_empty() {
        wb.projects.atlas_groups = Rc::new(atlas_groups(root));
    }
    wb.projects.atlas_query = None;
    wb.projects.atlas_scroll.scroll_to_top();
    let search = cx.new_entity(|icx| TextInputState::new(icx).a11y_label("Search Atlas"));
    cx.observe(&search, |_, _, cx| cx.notify()).detach();
    window.focus(&search.read(cx).focus_handle().clone(), cx.app_mut());
    wb.projects.atlas_search = Some(search);
    wb.projects.add_error = None;
    cx.notify();
}

const ATLAS_ROW_H: f32 = 34.0;

fn atlas_picker(
    projects: &mut Projects,
    window: &Window,
    cx: &Context<Workbench>,
    p: DeskPalette,
) -> Div {
    let search = projects
        .atlas_search
        .clone()
        .expect("atlas_search checked before atlas_picker");
    let raw = search.read(cx).text();
    if projects.atlas_query.as_deref() != Some(raw) {
        // Package names separate words and punctuation with a single hyphen.
        let query = raw
            .to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        let mut matched = Vec::new();
        for group in projects.atlas_groups.iter() {
            let family = group.name.contains(&query).then_some(None);
            let pkg_matches = group
                .packages
                .iter()
                .filter(|name| !query.is_empty() && name.contains(&query))
                .map(|name| Some(name.clone()));
            for target in family.into_iter().chain(pkg_matches) {
                let raw_name = target.as_deref().unwrap_or(&group.name).replace('-', " ");
                let info = if target.is_none() {
                    format!("{} apps", group.packages.len())
                } else {
                    group.name.clone()
                };
                let mut title = raw_name.clone();
                if let Some(first) = title.get_mut(..1) {
                    first.make_ascii_uppercase();
                }
                matched.push(AtlasMatch {
                    manifest: group.manifest.clone(),
                    group_name: group.name.clone(),
                    target,
                    id: format!("atlas-{}-{raw_name}", group.name),
                    a11y_label: format!("Open {raw_name}"),
                    title,
                    info,
                });
            }
        }
        projects.atlas_matches = Rc::new(matched);
        projects.atlas_query = Some(raw.to_owned());
        projects.atlas_scroll.scroll_to_top();
    }

    let list_h = (window.viewport_size().height.0 - 210.).clamp(90., 360.);
    let matches = Rc::clone(&projects.atlas_matches);
    let results: AnyElement = if matches.is_empty() {
        div()
            .id("atlas-results")
            .h(px(list_h))
            .child(css::text(LABEL, p.ink_muted, "No matching examples."))
            .into_any_element()
    } else {
        let weak_wb = cx.weak_entity();
        uniform_list("atlas-results", matches.len(), move |range, _, _| {
            range
                .map(|idx| {
                    let row = &matches[idx];
                    let manifest = row.manifest.clone();
                    let target = row.target.clone();
                    let weak = weak_wb.clone();
                    let _ = &row.group_name;
                    css::press(row.id.clone(), row.a11y_label.clone(), move |_, _, app| {
                        if let Some(wb) = weak.upgrade() {
                            app.update_entity(&wb, |this, cx| {
                                this.add_project_at(&manifest, target.clone());
                                cx.notify();
                            });
                        }
                    })
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .h(px(ATLAS_ROW_H))
                    .px(px(8.))
                    .hover(move |s| s.bg(p.surface_hover))
                    .focus(move |s| s.bg(p.surface_hover))
                    .child(css::line(LABEL, p.accent, row.title.clone()))
                    .child(css::line(SMALL, p.ink_muted, row.info.clone()))
                })
                .collect()
        })
        .item_height(px(ATLAS_ROW_H))
        .track_scroll(&projects.atlas_scroll)
        .h(px(list_h))
        .w_full()
        .into_any_element()
    };

    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(entry(&search, "Search apps or families", p, window, cx))
        .child(css::text(
            SMALL,
            p.ink_muted,
            "Open an app with its family of 25 examples.",
        ))
        .child(results)
        .child(action_button(
            "atlas-back",
            "Back to import",
            "Back to import",
            p,
            cx.listener(|wb: &mut Workbench, _, window, cx| {
                wb.open_import_popover(window, cx);
                cx.notify();
            }),
        ))
}

/// Draws the anchored "Import folder" popover under its strip button, right-aligned so it
/// stays inside the window.
pub(super) fn render_import_popover(
    wb: &mut Workbench,
    window: &mut Window,
    cx: &mut Context<Workbench>,
) -> Vec<AnyElement> {
    let p = palette(window, cx);
    let viewport = window.viewport_size();
    let path_input = ensure_path_input(&mut wb.projects.path_input, cx);

    let mut panel = div()
        .id("workbench-import-popover")
        .w(px(420.0))
        .p(px(12.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .bg(p.surface)
        .border_1()
        .border_color(p.border_strong)
        .occlude()
        .a11y_role(AccessibilityRole::Dialog)
        .a11y_name("Import folder");
    if let Some(browser) = &mut wb.projects.fieldbook {
        panel = panel.child(fieldbook::picker(browser, window, cx, p));
    } else if wb.projects.atlas_search.is_some() {
        panel = panel.child(atlas_picker(&mut wb.projects, window, cx, p));
    } else {
        panel = panel.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(div().flex_1().min_w(px(0.0)).child(entry(
                    &path_input,
                    "~/code/my-app or its Cargo.toml",
                    p,
                    window,
                    cx,
                )))
                .child({
                    let has_path = !path_input.read(cx).text().trim().is_empty();
                    css::press_enabled(
                        "workbench-add-project",
                        "Add project",
                        has_path,
                        cx.listener(|this: &mut Workbench, _, _, cx| {
                            let text = this
                                .projects
                                .path_input
                                .as_ref()
                                .map(|s| s.read(cx).text().to_owned())
                                .unwrap_or_default();
                            this.add_typed_path(&text);
                            cx.notify();
                        }),
                    )
                    .a11y_tooltip(if has_path {
                        "Add project"
                    } else {
                        "Type a project folder or its Cargo.toml first"
                    })
                    .border_1()
                    .border_color(p.border_strong)
                    .px(px(10.0))
                    .py(px(5.0))
                    .flex_shrink_0()
                    .when(has_path, |d| {
                        d.hover(move |s| s.bg(p.surface_hover))
                            .focus(move |s| s.border_color(p.accent))
                    })
                    .child(css::line(
                        LABEL,
                        if has_path { p.accent } else { p.ink_muted },
                        "Add project",
                    ))
                }),
        );

        if wb.projects.fieldbook_root.is_some() {
            panel = panel.child(action_button(
                "fieldbook-browse",
                "Browse 10,000 Fieldbook examples",
                "Browse 10,000 Fieldbook examples",
                p,
                cx.listener(|wb: &mut Workbench, _, window, cx| fieldbook::browse(wb, window, cx)),
            ));
        }
        if wb.projects.atlas.is_some() {
            panel = panel.child(action_button(
                "atlas-browse",
                "Browse 1,000 Atlas apps",
                "Browse 1,000 Atlas apps",
                p,
                cx.listener(|wb: &mut Workbench, _, window, cx| browse_atlas(wb, window, cx)),
            ));
        }
        panel = panel.child(css::text(
            SMALL,
            p.ink_muted,
            "A folder dropped on the canvas is added too.",
        ));
    }
    if let Some(err) = wb.projects.add_error.clone() {
        panel = panel.child(css::text(LABEL, p.error, err).a11y_live(true));
    }
    let backdrop = div()
        .id("workbench-import-popover-backdrop")
        .w(viewport.width)
        .h(viewport.height)
        .on_click(cx.listener(|this: &mut Workbench, _, _, cx| {
            this.menu = None;
            this.projects.add_error = None;
            cx.notify();
        }));

    let positioned = div()
        .absolute()
        .top(px(34.0))
        .right(px(0.0))
        .child(deferred(panel).with_priority(2));
    vec![
        deferred(anchored().position(point(px(0.0), px(0.0))).child(backdrop))
            .with_priority(1)
            .into_any_element(),
        positioned.into_any_element(),
    ]
}

/// Draws a plain message in the canvas area (used on unsupported platforms).
pub(super) fn render_message(
    title: String,
    detail: Option<(String, Option<String>)>,
    action: Option<(&'static str, &'static str, Rc<dyn Fn(&mut Workbench)>)>,
    p: DeskPalette,
    cx: &mut Context<Workbench>,
) -> AnyElement {
    let mut column = div()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .max_w(px(560.0))
        .child(css::text(TEXT, p.ink, title));
    if let Some((text, tip)) = detail {
        let line = div()
            .id("workbench-message-detail")
            .child(css::text(LABEL, p.ink_dim, text));
        column = column.child(match tip {
            Some(tip) => crate::ui::adw::tooltip(
                line.a11y_tooltip(tip.clone()),
                "workbench-message-detail",
                tip,
            ),
            None => line,
        });
    }
    if let Some((id, label, run)) = action {
        column = column.child(div().flex().flex_row().child(action_button(
            id,
            label,
            label,
            p,
            cx.listener(move |this: &mut Workbench, _, _, cx| {
                run(this);
                cx.notify();
            }),
        )));
    }
    div()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex()
        .items_center()
        .justify_center()
        .p(px(32.0))
        .bg(p.ground)
        .child(column)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::project::Tier;

    #[test]
    fn atlas_packages_have_distinct_studio_save_keys_and_readable_previews() {
        let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
        let root = examples.join("atlas/families");
        if !root.is_dir() {
            return; // The example workspaces are optional in installed builds.
        }
        let groups = atlas_groups(&root);
        assert_eq!(groups.len(), 40);
        let mut packages = HashSet::new();
        for group in groups {
            assert_eq!(group.packages.len(), 25, "{}", group.name);
            let workspace = group.manifest.parent().unwrap();
            for (i, name) in group.packages.iter().enumerate() {
                assert!(
                    packages.insert(name.clone()),
                    "duplicate Atlas package {name}"
                );
                assert!(!examples
                    .join("studio")
                    .join(name)
                    .join("Cargo.toml")
                    .exists());
                let dir = workspace.join(name);
                assert!(dir.join("src/profile.rs").is_file(), "{name}");
                let png = dir.join("preview.png");
                assert!(png.is_file(), "{name}");
                // Exercise the same decoder as the canvas on a sample from every family.
                if i == 0 {
                    assert!(
                        crate::workbench::canvas::read_png_frame(&png).is_some(),
                        "{name}"
                    );
                }
            }
        }
    }

    #[test]
    fn expand_path_handles_home_quotes_and_file_urls() {
        let home = Path::new("/home/me");
        assert_eq!(
            expand_path("  ~/code/app ", Some(home)),
            Some(PathBuf::from("/home/me/code/app"))
        );
        assert_eq!(
            expand_path("~", Some(home)),
            Some(PathBuf::from("/home/me"))
        );
        assert_eq!(
            expand_path("'/tmp/a b'", Some(home)),
            Some(PathBuf::from("/tmp/a b"))
        );
        assert_eq!(
            expand_path("file:///tmp/x", Some(home)),
            Some(PathBuf::from("/tmp/x"))
        );
        assert_eq!(expand_path("   ", Some(home)), None);
        assert_eq!(expand_path("~/x", None), None);
    }

    #[test]
    fn an_empty_data_dir_loads_an_empty_store_without_reading() {
        let dir = std::env::temp_dir().join(format!("btv-wb-projects-{}", std::process::id()));
        let projects = Projects::load(&dir);
        assert!(projects.store.records.is_empty());
        assert_eq!(projects.store.path, dir.join("projects.json"));
        assert!(projects.all_hostable_targets().is_empty());
    }

    #[test]
    fn unhostable_line_counts_crates() {
        let mut d = Discovery::default();
        assert_eq!(unhostable_line(&d), None);
        d.unhostable = vec!["a".into(), "b".into()];
        assert_eq!(
            unhostable_line(&d).as_deref(),
            Some("2 crates use gedk but can't load here.")
        );
        d.targets.push(Target {
            package: "counter".into(),
            manifest: PathBuf::from("/x/Cargo.toml"),
            lib_name: "counter".into(),
            tier: Tier::Module,
            ok_dir: None,
            ok_has_host: false,
            view: None,
        });
        assert_eq!(
            unhostable_line(&d).as_deref(),
            Some("2 more crates use gedk but can't load here.")
        );
    }

    fn discovery_with(ws: &Path, packages: &[&str]) -> Discovery {
        Discovery {
            workspace_root: ws.to_path_buf(),
            ok_has_host: true,
            targets: packages
                .iter()
                .map(|pkg| Target {
                    package: (*pkg).to_owned(),
                    manifest: ws.join(pkg).join("Cargo.toml"),
                    lib_name: pkg.replace('-', "_"),
                    tier: Tier::Module,
                    ok_dir: Some(PathBuf::from("/ok")),
                    ok_has_host: true,
                    view: None,
                })
                .collect(),
            ..Discovery::default()
        }
    }

    fn projects_with_one(ws: &Path, slot: DiscoverySlot) -> Projects {
        let mut projects = Projects::load(
            &std::env::temp_dir().join(format!("btv-wb-projects-slot-{}", std::process::id())),
        );
        projects
            .store
            .records
            .push(crate::workbench::project::ProjectRecord {
                manifest: ws.join("Cargo.toml"),
                last_target: None,
                preset: crate::workbench::project::Preset::Small,
                scale: 1.0,
            });
        projects.slots.push(slot);
        projects
    }

    #[test]
    fn targets_stay_listed_while_reread_is_pending() {
        let ws = PathBuf::from("/code/ok-modules");
        let mut projects =
            projects_with_one(&ws, DiscoverySlot::ready(discovery_with(&ws, &["alpha"])));
        let (tx, rx) = mpsc::channel();
        projects.slots[0].refresh = RefreshState::Pending(rx);

        assert!(projects.is_workspace_pending(&ws));
        // A re-read of a project already on the canvas does not announce itself.
        assert_eq!(projects.pending_name(), None);
        // At most one read in flight per slot.
        assert!(!projects.discover_workspace(&ws, Path::new("/no-cargo")));

        let targets = projects.all_hostable_targets();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].2.package, "alpha");
        assert!(projects.find_target(&AppKey::new(&ws, "alpha")).is_some());

        tx.send(Ok(discovery_with(&ws, &["alpha", "beta"])))
            .unwrap();
        assert_eq!(projects.poll(), vec![0]);
        assert!(!projects.is_workspace_pending(&ws));
        let names: Vec<&str> = projects
            .all_hostable_targets()
            .into_iter()
            .map(|(_, _, t)| t.package.as_str())
            .collect();
        assert_eq!(names, vec!["alpha", "beta"]);
    }

    #[test]
    fn failed_reread_keeps_last_good_targets_and_recovers_on_later_reread() {
        let ws = PathBuf::from("/code/ok-modules");
        let mut projects =
            projects_with_one(&ws, DiscoverySlot::ready(discovery_with(&ws, &["alpha"])));
        let (tx, rx) = mpsc::channel();
        projects.slots[0].refresh = RefreshState::Pending(rx);

        tx.send(Err("error: failed to parse manifest\nmore details".into()))
            .unwrap();
        assert_eq!(projects.poll(), vec![0]);
        assert!(!projects.is_workspace_pending(&ws));

        // Status reports the error, but the last good targets stay on the canvas.
        assert_eq!(
            projects.first_failure(),
            Some((
                "ok-modules".to_owned(),
                "error: failed to parse manifest".to_owned()
            ))
        );
        assert_eq!(projects.all_hostable_targets().len(), 1);
        assert!(projects.find_target(&AppKey::new(&ws, "alpha")).is_some());

        // A later re-read starts on the failed slot and recovers cleanly.
        assert!(projects.discover_workspace(&ws, Path::new("/no-cargo")));
        assert!(projects.is_workspace_pending(&ws));
        let (tx2, rx2) = mpsc::channel();
        projects.slots[0].refresh = RefreshState::Pending(rx2);
        tx2.send(Ok(discovery_with(&ws, &["alpha", "beta"])))
            .unwrap();
        assert_eq!(projects.poll(), vec![0]);
        assert!(projects.first_failure().is_none());
        let names: Vec<&str> = projects
            .all_hostable_targets()
            .into_iter()
            .map(|(_, _, t)| t.package.as_str())
            .collect();
        assert_eq!(names, vec!["alpha", "beta"]);
    }

    #[test]
    fn failed_slot_without_last_good_is_retried_by_discover_workspace() {
        let ws = PathBuf::from("/code/transient-ws");
        let mut projects = projects_with_one(&ws, DiscoverySlot::failed("manifest mid-write"));
        assert_eq!(projects.project_index_for_workspace(&ws), Some(0));
        assert!(!projects.is_workspace_pending(&ws));
        assert!(projects.all_hostable_targets().is_empty());

        // discover_workspace retries a Failed slot even when it has no last good discovery.
        assert!(projects.discover_workspace(&ws, Path::new("/no-cargo")));
        assert!(projects.is_workspace_pending(&ws));
        // Second call while pending does not start a concurrent read.
        assert!(!projects.discover_workspace(&ws, Path::new("/no-cargo")));
    }
}
