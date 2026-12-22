//! Asynchronous macOS `NSOpenPanel` / `NSSavePanel` dialogs with per-request cancellation.
use super::MacOSBackend;
use crate::*;
use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_app_kit::{
    NSModalResponse, NSModalResponseCancel, NSModalResponseOK, NSOpenPanel, NSSavePanel,
};
use objc2_foundation::{NSArray, NSString, NSURL};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

struct ActiveDialog {
    panel: Retained<NSSavePanel>,
    cancelled: Arc<AtomicBool>,
}

pub(super) struct Dialogs {
    active: RefCell<HashMap<u64, ActiveDialog>>,
    results: Arc<Mutex<Vec<PlatformEvent>>>,
    closed: Arc<AtomicBool>,
    next: Cell<u64>,
}

impl Dialogs {
    pub fn new() -> Self {
        Self {
            active: RefCell::new(HashMap::new()),
            results: Arc::new(Mutex::new(Vec::new())),
            closed: Arc::new(AtomicBool::new(false)),
            next: Cell::new(1),
        }
    }

    pub fn take(&self) -> Vec<PlatformEvent> {
        std::mem::take(&mut *self.results.lock().unwrap())
    }

    pub fn pending(&self) -> bool {
        !self.results.lock().unwrap().is_empty()
    }

    pub fn cancel(&self, request_id: u64) {
        if let Some(entry) = self.active.borrow_mut().remove(&request_id) {
            entry.cancelled.store(true, Ordering::Release);
            dismiss_panel(&entry.panel);
        }
        self.results.lock().unwrap().retain(|ev| {
            !matches!(
                ev,
                PlatformEvent::FileDialogResult { request_id: id, .. } if *id == request_id
            )
        });
    }

    pub fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        let active = std::mem::take(&mut *self.active.borrow_mut());
        for (_, entry) in active {
            entry.cancelled.store(true, Ordering::Release);
            dismiss_panel(&entry.panel);
        }
        self.results.lock().unwrap().clear();
    }
}

fn dismiss_panel(panel: &NSSavePanel) {
    if let Some(parent) = panel.sheetParent() {
        parent.endSheet_returnCode(panel, NSModalResponseCancel);
    } else {
        unsafe {
            panel.cancel(None);
        }
    }
}

fn extract_filter_extensions(filters: &[String]) -> Vec<String> {
    let mut allow_all = false;
    let mut extensions = Vec::new();
    for raw in filters {
        let pattern_part = raw.split_once(';').map_or(raw.as_str(), |(p, _)| p);
        for part in pattern_part.split(',') {
            let pat = part.trim();
            if pat == "*" || pat == "*.*" {
                allow_all = true;
                continue;
            }
            let ext = pat
                .strip_prefix("*.")
                .or_else(|| pat.strip_prefix('.'))
                .unwrap_or(pat);
            if !ext.is_empty() && !ext.contains('*') && !extensions.iter().any(|e| e == ext) {
                extensions.push(ext.to_owned());
            }
        }
    }
    if allow_all { Vec::new() } else { extensions }
}

fn apply_panel_filters(panel: &NSSavePanel, filters: &[String]) {
    let extensions = extract_filter_extensions(filters);
    if extensions.is_empty() {
        return;
    }
    // Prefer UTType / allowedContentTypes on macOS 11+; fall back to allowedFileTypes.
    if let Some(ut_cls) = AnyClass::get(c"UTType") {
        let mut types: Vec<Retained<AnyObject>> = Vec::with_capacity(extensions.len());
        for ext in &extensions {
            let ns_ext = NSString::from_str(ext);
            let ut: Option<Retained<AnyObject>> =
                unsafe { msg_send![ut_cls, typeWithFilenameExtension: &*ns_ext] };
            if let Some(ut) = ut {
                types.push(ut);
            }
        }
        if !types.is_empty() {
            let refs: Vec<&AnyObject> = types.iter().map(|t| &**t).collect();
            let array = NSArray::from_slice(&refs);
            unsafe {
                let _: () = msg_send![panel, setAllowedContentTypes: &*array];
            }
            panel.setAllowsOtherFileTypes(false);
            return;
        }
    }
    #[allow(deprecated)]
    {
        let ns_exts: Vec<Retained<NSString>> =
            extensions.iter().map(|e| NSString::from_str(e)).collect();
        let refs: Vec<&NSString> = ns_exts.iter().map(|s| &**s).collect();
        let array = NSArray::from_slice(&refs);
        panel.setAllowedFileTypes(Some(&array));
        panel.setAllowsOtherFileTypes(false);
    }
}

impl MacOSBackend {
    pub fn show_file_dialog(&self, id: WindowId, options: &FileDialogOptions) -> Result<u64> {
        let win = self.window(id)?;
        let request_id = self.dialogs.next.get();
        self.dialogs
            .next
            .set(request_id.checked_add(1).ok_or(PlatformError::Internal)?);

        let (panel, is_open_panel): (Retained<NSSavePanel>, bool) =
            if options.mode == FileDialogMode::SaveFile {
                let save = NSSavePanel::savePanel(self.mtm);
                save.setCanCreateDirectories(true);
                if let Some(name) = &options.filename
                    && !name.is_empty()
                {
                    save.setNameFieldStringValue(&NSString::from_str(name));
                }
                (save, false)
            } else {
                let open = NSOpenPanel::openPanel(self.mtm);
                open.setCanCreateDirectories(true);
                match options.mode {
                    FileDialogMode::OpenFile => {
                        open.setCanChooseFiles(true);
                        open.setCanChooseDirectories(false);
                        open.setAllowsMultipleSelection(false);
                    }
                    FileDialogMode::OpenFiles => {
                        open.setCanChooseFiles(true);
                        open.setCanChooseDirectories(false);
                        open.setAllowsMultipleSelection(true);
                    }
                    FileDialogMode::OpenDir => {
                        open.setCanChooseFiles(false);
                        open.setCanChooseDirectories(true);
                        open.setAllowsMultipleSelection(false);
                    }
                    FileDialogMode::OpenAny => {
                        open.setCanChooseFiles(true);
                        open.setCanChooseDirectories(true);
                        open.setAllowsMultipleSelection(false);
                    }
                    FileDialogMode::SaveFile => unreachable!(),
                }
                (Retained::into_super(open), true)
            };

        if !options.title.is_empty() {
            panel.setTitle(Some(&NSString::from_str(&options.title)));
        }
        panel.setShowsHiddenFiles(options.show_hidden);
        if let Some(dir) = &options.directory {
            let dir_str = NSString::from_str(&dir.to_string_lossy());
            let url = NSURL::fileURLWithPath_isDirectory(&dir_str, true);
            panel.setDirectoryURL(Some(&url));
        }
        apply_panel_filters(&panel, &options.filters);

        let cancelled = Arc::new(AtomicBool::new(false));
        self.dialogs.active.borrow_mut().insert(
            request_id,
            ActiveDialog {
                panel: panel.clone(),
                cancelled: Arc::clone(&cancelled),
            },
        );

        let results = Arc::clone(&self.dialogs.results);
        let closed = Arc::clone(&self.dialogs.closed);
        let wake = Arc::clone(&self.wake);
        let panel_for_block = panel.clone();

        let completion = RcBlock::new(move |response: NSModalResponse| {
            if closed.load(Ordering::Acquire) || cancelled.load(Ordering::Acquire) {
                return;
            }
            let confirmed = response == NSModalResponseOK;
            let mut paths = Vec::new();
            if confirmed {
                if is_open_panel {
                    let urls: Option<Retained<NSArray<NSURL>>> =
                        unsafe { msg_send![&*panel_for_block, URLs] };
                    if let Some(urls) = urls {
                        for i in 0..urls.len() {
                            if let Some(path) = urls.objectAtIndex(i).path() {
                                let s = path.to_string();
                                if !s.is_empty() {
                                    paths.push(PathBuf::from(s));
                                }
                            }
                        }
                    }
                } else if let Some(url) = panel_for_block.URL()
                    && let Some(path) = url.path()
                {
                    let s = path.to_string();
                    if !s.is_empty() {
                        paths.push(PathBuf::from(s));
                    }
                }
            }
            results
                .lock()
                .unwrap()
                .push(PlatformEvent::FileDialogResult {
                    window_id: id,
                    request_id,
                    confirmed,
                    paths,
                });
            wake.wake();
        });

        if let Some(parent_window) = win.host_or_owned_window() {
            panel.beginSheetModalForWindow_completionHandler(&parent_window, &completion);
        } else {
            panel.beginWithCompletionHandler(&completion);
        }

        Ok(request_id)
    }

    pub fn cancel_file_dialog(&self, request_id: u64) {
        self.dialogs.cancel(request_id);
    }
}
