//! Each native dialog owns an STA; only owned results cross back to the UI thread.
use super::*;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use windows::Win32::Foundation::{E_ABORT, HWND as WinHwnd};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Ole::IOleWindow;
use windows::Win32::UI::Shell::*;
use windows::core::{Interface, PCWSTR, Ref, implement};

#[derive(Default)]
struct Request {
    cancelled: AtomicBool,
    hwnd: AtomicUsize,
}
impl Request {
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let hwnd = self.hwnd.load(Ordering::Acquire);
        if hwnd != 0 {
            unsafe {
                PostMessageW(hwnd as _, WM_CLOSE, 0, 0);
            }
        }
    }
}
#[derive(Default)]
struct State {
    requests: HashMap<u64, Arc<Request>>,
    results: Vec<PlatformEvent>,
    closed: bool,
}
pub(super) struct Dialogs {
    state: Arc<Mutex<State>>,
    next: Cell<u64>,
}
impl Dialogs {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
            next: Cell::new(1),
        }
    }
    pub fn take(&self) -> Vec<PlatformEvent> {
        std::mem::take(&mut self.state.lock().unwrap().results)
    }
    pub fn pending(&self) -> bool {
        !self.state.lock().unwrap().results.is_empty()
    }
    pub fn shutdown(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        for request in state.requests.values() {
            request.cancel();
        }
        state.results.clear();
    }
}
impl WindowsBackend {
    pub fn show_file_dialog(&self, id: WindowId, options: &FileDialogOptions) -> Result<u64> {
        let hwnd = self.hwnd(id)? as usize;
        let number = self.dialogs.next.get();
        self.dialogs
            .next
            .set(number.checked_add(1).ok_or(PlatformError::Internal)?);
        let request = Arc::new(Request::default());
        self.dialogs
            .state
            .lock()
            .unwrap()
            .requests
            .insert(number, Arc::clone(&request));
        let state = Arc::clone(&self.dialogs.state);
        let wake = Arc::clone(&self.wake);
        let options = options.clone();
        let spawned = std::thread::Builder::new()
            .name("gedk-file-dialog".into())
            .spawn(move || {
                let result = dialog(hwnd, &options, Arc::clone(&request));
                let mut state = state.lock().unwrap();
                state.requests.remove(&number);
                if !state.closed && !request.cancelled.load(Ordering::Acquire) {
                    let (confirmed, paths) =
                        result.map_or((false, Vec::new()), |paths| (true, paths));
                    state.results.push(PlatformEvent::FileDialogResult {
                        window_id: id,
                        request_id: number,
                        confirmed,
                        paths,
                    });
                    drop(state);
                    wake.wake();
                }
            });
        if let Err(error) = spawned {
            self.dialogs.state.lock().unwrap().requests.remove(&number);
            return Err(error.into());
        }
        Ok(number)
    }
    pub fn cancel_file_dialog(&self, id: u64) {
        let mut state = self.dialogs.state.lock().unwrap();
        if let Some(request) = state.requests.get(&id) {
            request.cancel();
        }
        state.results.retain(|event| !matches!(event, PlatformEvent::FileDialogResult { request_id, .. } if *request_id == id));
    }
}
#[implement(IFileDialogEvents)]
struct Events(Arc<Request>);
#[allow(non_snake_case)]
impl IFileDialogEvents_Impl for Events_Impl {
    fn OnFileOk(&self, _: Ref<IFileDialog>) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnFolderChanging(
        &self,
        _: Ref<IFileDialog>,
        _: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnFolderChange(&self, dialog: Ref<IFileDialog>) -> windows::core::Result<()> {
        let dialog = dialog.ok()?;
        if let Ok(window) = dialog.cast::<IOleWindow>()
            && let Ok(hwnd) = unsafe { window.GetWindow() }
        {
            self.0.hwnd.store(hwnd.0 as usize, Ordering::Release);
        }
        if self.0.cancelled.load(Ordering::Acquire) {
            unsafe {
                dialog.Close(E_ABORT)?;
            }
        }
        Ok(())
    }
    fn OnSelectionChange(&self, _: Ref<IFileDialog>) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnShareViolation(
        &self,
        _: Ref<IFileDialog>,
        _: Ref<IShellItem>,
    ) -> windows::core::Result<FDE_SHAREVIOLATION_RESPONSE> {
        Ok(FDESVR_DEFAULT)
    }
    fn OnTypeChange(&self, _: Ref<IFileDialog>) -> windows::core::Result<()> {
        Ok(())
    }
    fn OnOverwrite(
        &self,
        _: Ref<IFileDialog>,
        _: Ref<IShellItem>,
    ) -> windows::core::Result<FDE_OVERWRITE_RESPONSE> {
        Ok(FDEOR_DEFAULT)
    }
}
fn dialog(
    owner: usize,
    options: &FileDialogOptions,
    request: Arc<Request>,
) -> windows::core::Result<Vec<PathBuf>> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }
    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            unsafe {
                CoUninitialize();
            }
        }
    }
    let _com = Com;
    let dialog: IFileDialog = unsafe {
        CoCreateInstance(
            if options.mode == FileDialogMode::SaveFile {
                &FileSaveDialog
            } else {
                &FileOpenDialog
            },
            None,
            CLSCTX_INPROC_SERVER,
        )?
    };
    let mut flags = unsafe { dialog.GetOptions()? } | FOS_FORCEFILESYSTEM;
    if options.mode == FileDialogMode::OpenFiles {
        flags |= FOS_ALLOWMULTISELECT;
    }
    if options.mode == FileDialogMode::OpenDir {
        flags |= FOS_PICKFOLDERS;
    }
    if options.show_hidden {
        flags |= FOS_FORCESHOWHIDDEN;
    }
    if options.mode != FileDialogMode::SaveFile {
        flags |= FOS_FILEMUSTEXIST;
    }
    unsafe {
        dialog.SetOptions(flags)?;
        if !options.title.is_empty() {
            dialog.SetTitle(PCWSTR(wide(&options.title).as_ptr()))?;
        }
        if let Some(name) = &options.filename {
            dialog.SetFileName(PCWSTR(wide(name).as_ptr()))?;
        }
        if let Some(path) = &options.directory {
            let item: IShellItem =
                SHCreateItemFromParsingName(PCWSTR(wide(&path.to_string_lossy()).as_ptr()), None)?;
            dialog.SetFolder(&item)?;
        }
    }
    let filters: Vec<_> = options
        .filters
        .iter()
        .map(|spec| {
            let (pattern, name) = spec.split_once(';').unwrap_or((spec, spec));
            (wide(pattern), wide(name))
        })
        .collect();
    let filter_specs: Vec<_> = filters
        .iter()
        .map(|(pattern, name)| Common::COMDLG_FILTERSPEC {
            pszName: PCWSTR(name.as_ptr()),
            pszSpec: PCWSTR(pattern.as_ptr()),
        })
        .collect();
    if !filter_specs.is_empty() {
        unsafe {
            dialog.SetFileTypes(&filter_specs)?;
        }
    }
    let sink: IFileDialogEvents = Events(Arc::clone(&request)).into();
    let cookie = unsafe { dialog.Advise(&sink)? };
    let result = if request.cancelled.load(Ordering::Acquire) {
        Err(E_ABORT.into())
    } else {
        unsafe { dialog.Show(Some(WinHwnd(owner as _))) }
    };
    unsafe {
        dialog.Unadvise(cookie)?;
    }
    request.hwnd.store(0, Ordering::Release);
    result?;
    let path = |item: IShellItem| -> windows::core::Result<PathBuf> {
        let name = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH)? };
        let result = unsafe { name.to_string() };
        unsafe {
            CoTaskMemFree(Some(name.0.cast()));
        }
        Ok(PathBuf::from(result?))
    };
    if options.mode == FileDialogMode::OpenFiles {
        let items = unsafe { dialog.cast::<IFileOpenDialog>()?.GetResults()? };
        (0..unsafe { items.GetCount()? })
            .map(|i| path(unsafe { items.GetItemAt(i)? }))
            .collect()
    } else {
        Ok(vec![path(unsafe { dialog.GetResult()? })?])
    }
}
