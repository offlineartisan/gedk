//! Browse families first or search for an example across the full catalog.
//! Keep just the visible thumbnails alive and build only after selection.
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use super::*;
use crate::workbench::fieldbook::{decode_strip, CatalogIndex};
use crate::workbench::host::RgbaFrame;
use gedk::ImageSource;

/// Maximum number of decoded 10-case PNG strips retained in the Fieldbook browser (~12 MB max).
const STRIP_CACHE_CAP: usize = 16;

pub(in crate::ui::workbench) struct Browser {
    pub search: Entity<TextInputState>,
    root: PathBuf,
    catalog: Arc<CatalogIndex>,
    raw_query: Option<String>,
    showing_families: bool,
    matches: Vec<usize>,
    page: usize,
    previews: HashMap<usize, Option<ImageSource>>,
    strip_cache: HashMap<(Arc<str>, usize), Option<Arc<RgbaFrame>>>,
    strip_order: VecDeque<(Arc<str>, usize)>,
}

pub(super) fn browse(wb: &mut Workbench, window: &mut Window, cx: &mut Context<Workbench>) {
    let Some(root) = wb.projects.fieldbook_root.clone() else {
        return;
    };
    let loaded = if let Some(cached) = &wb.projects.fieldbook_catalog {
        Ok(Arc::clone(cached))
    } else {
        CatalogIndex::load(&root).map(|idx| {
            let arc = Arc::new(idx);
            wb.projects.fieldbook_catalog = Some(Arc::clone(&arc));
            arc
        })
    };
    match loaded {
        Err(e) => wb.projects.add_error = Some(e.to_string()),
        Ok(catalog) => {
            let search =
                cx.new_entity(|icx| TextInputState::new(icx).a11y_label("Search Fieldbook"));
            cx.observe(&search, |_, _, cx| cx.notify()).detach();
            window.focus(&search.read(cx).focus_handle().clone(), cx.app_mut());
            wb.projects.fieldbook = Some(Browser {
                search,
                root,
                catalog,
                raw_query: None,
                showing_families: true,
                matches: Vec::new(),
                page: 0,
                previews: HashMap::new(),
                strip_cache: HashMap::new(),
                strip_order: VecDeque::new(),
            });
            wb.projects.add_error = None;
        }
    }
    cx.notify();
}

impl Browser {
    fn filter(&mut self, raw: &str) -> bool {
        if self.raw_query.as_deref() == Some(raw) {
            return self.showing_families;
        }
        let lower = raw.to_ascii_lowercase();
        let terms: Vec<&str> = lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|t| !t.is_empty())
            .collect();
        let families = terms.is_empty();
        self.page = 0;
        self.matches.clear();
        if families {
            self.matches.extend_from_slice(&self.catalog.family_starts);
        } else if let Some(range) = terms
            .first()
            .and_then(|&word| self.catalog.family_ranges.get(word))
            .cloned()
        {
            let rest = &terms[1..];
            if rest.is_empty() {
                self.matches.extend(range);
            } else {
                for i in range {
                    let item = &self.catalog.items[i];
                    if rest.iter().all(|word| item.matches_word(word)) {
                        self.matches.push(i);
                    }
                }
            }
        } else {
            for (i, item) in self.catalog.items.iter().enumerate() {
                if terms.iter().all(|word| item.matches_word(word)) {
                    self.matches.push(i);
                }
            }
        }
        self.showing_families = families;
        self.raw_query = Some(raw.to_owned());
        families
    }

    fn prefetch_strips(&mut self, indices: &[usize]) {
        let mut missing: Vec<(Arc<str>, usize)> = Vec::new();
        for &idx in indices {
            if self.previews.contains_key(&idx) {
                continue;
            }
            let item = &self.catalog.items[idx];
            let key = (Arc::clone(&item.family), item.strip_index());
            if !self.strip_cache.contains_key(&key) && !missing.contains(&key) {
                missing.push(key);
            }
        }
        if missing.len() <= 1 {
            return;
        }
        let root = self.root.as_path();
        let decoded: Vec<((Arc<str>, usize), Option<Arc<RgbaFrame>>)> = std::thread::scope(|s| {
            let handles: Vec<_> = missing
                .into_iter()
                .map(|key| {
                    s.spawn(move || {
                        let frame = decode_strip(root, &key.0, key.1);
                        (key, frame)
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        for (key, frame) in decoded {
            if self.strip_order.len() >= STRIP_CACHE_CAP {
                if let Some(oldest) = self.strip_order.pop_front() {
                    self.strip_cache.remove(&oldest);
                }
            }
            self.strip_order.push_back(key.clone());
            self.strip_cache.insert(key, frame);
        }
    }

    fn preview_for(&mut self, idx: usize) -> Option<ImageSource> {
        if let Some(cached) = self.previews.get(&idx) {
            return cached.clone();
        }
        let item = &self.catalog.items[idx];
        let strip_key = (Arc::clone(&item.family), item.strip_index());
        let strip = if let Some(found) = self.strip_cache.get(&strip_key) {
            found.clone()
        } else {
            let decoded = decode_strip(&self.root, &item.family, strip_key.1);
            if self.strip_order.len() >= STRIP_CACHE_CAP {
                if let Some(oldest) = self.strip_order.pop_front() {
                    self.strip_cache.remove(&oldest);
                }
            }
            self.strip_order.push_back(strip_key.clone());
            self.strip_cache.insert(strip_key, decoded.clone());
            decoded
        };
        let img = strip
            .as_deref()
            .and_then(|s| item.slice_preview(s))
            .map(|rgba| ImageSource::from_rgba(160, 120, rgba));
        self.previews.insert(idx, img.clone());
        img
    }
}

fn open(wb: &mut Workbench, index: usize) {
    let Some(browser) = &wb.projects.fieldbook else {
        return;
    };
    let item = &browser.catalog.items[index];
    let Some(gedk) = gedk_crate() else {
        wb.projects.add_error = Some("Could not locate the gedk crate.".into());
        return;
    };
    match item.open(&browser.root, &wb.cfg.data_dir.join("fieldbook"), &gedk) {
        Ok(manifest) => {
            wb.add_project_at(&manifest, Some(item.package.clone()));
            if wb.menu.is_none() {
                wb.projects.fieldbook = None;
            }
        }
        Err(err) => wb.projects.add_error = Some(err.to_string()),
    }
}

pub(super) fn picker(
    b: &mut Browser,
    window: &Window,
    cx: &Context<Workbench>,
    p: DeskPalette,
) -> Div {
    let families = b.filter(b.search.read(cx).text());
    let count = b.matches.len();
    let size = ((window.viewport_size().height.0 - 218.) / 70.).clamp(1., 7.) as usize;
    b.page = b.page.min(count.saturating_sub(1) / size);
    let start = b.page * size;
    let end = (start + size).min(count);
    let visible: Vec<usize> = b.matches[start..end].to_vec();
    b.previews.retain(|k, _| visible.contains(k));
    b.prefetch_strips(&visible);
    let mut list = div().flex().flex_col().child(entry(
        &b.search,
        "Search by family, subject or technique",
        p,
        window,
        cx,
    ));
    let caption = if count == 0 {
        "No matching examples.".to_string()
    } else {
        let kind = if families { "families" } else { "examples" };
        format!("{}–{end} of {count} {kind}", start + 1)
    };
    list = list.child(
        div()
            .py(px(7.))
            .child(css::line(SMALL, p.ink_muted, caption)),
    );
    for i in visible {
        let preview = b.preview_for(i);
        let item = &b.catalog.items[i];
        let (label, name, detail) = if families {
            (
                format!("Browse {}", item.family),
                item.workflow.to_string(),
                format!("{}  ·  250 examples", item.family),
            )
        } else {
            (
                format!("Open {}", item.title),
                item.title.clone(),
                item.workflow.to_string(),
            )
        };
        let mut row = css::press(
            format!("pick-{}", item.package),
            label,
            cx.listener(move |wb: &mut Workbench, _, window, cx| {
                if families {
                    if let Some(browser) = &wb.projects.fieldbook {
                        let text = format!("{} ", browser.catalog.items[i].family);
                        browser.search.update(cx, |s, _| s.set_text(text));
                        window.focus(
                            &browser.search.read(cx).focus_handle().clone(),
                            cx.app_mut(),
                        );
                    }
                } else {
                    open(wb, i);
                }
                cx.notify();
            }),
        )
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.))
        .p(px(5.))
        .h(px(70.))
        .hover(move |s| s.bg(p.surface_hover))
        .focus(move |s| s.bg(p.surface_hover));
        if let Some(src) = preview {
            row = row.child(img(src).w(px(80.)).h(px(60.)));
        }
        list = list.child(
            row.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .min_w(px(0.))
                    .overflow_hidden()
                    .child(css::line(LABEL, p.accent, name))
                    .child(css::line(SMALL, p.ink_muted, detail)),
            ),
        );
    }
    let mut footer = div().flex().flex_row().gap(px(8.)).pt(px(8.));
    let back = if families {
        "Back to import"
    } else {
        "All families"
    };
    footer = footer.child(action_button(
        "field-back",
        back,
        back,
        p,
        cx.listener(move |wb: &mut Workbench, _, window, cx| {
            if families {
                wb.open_import_popover(window, cx);
            } else if let Some(b) = &wb.projects.fieldbook {
                b.search.update(cx, |s, _| s.set_text(""));
                window.focus(&b.search.read(cx).focus_handle().clone(), cx.app_mut());
                wb.projects.add_error = None;
            }
            cx.notify();
        }),
    ));
    for (enabled, id, label, delta) in [
        (start > 0, "field-prev", "Previous", -1),
        (end < count, "field-next", "Next", 1),
    ] {
        if enabled {
            footer = footer.child(action_button(
                id,
                label,
                label,
                p,
                cx.listener(move |wb: &mut Workbench, _, _, cx| {
                    if let Some(b) = &mut wb.projects.fieldbook {
                        b.page = b.page.saturating_add_signed(delta);
                    }
                    cx.notify();
                }),
            ));
        }
    }
    list.child(footer)
}
