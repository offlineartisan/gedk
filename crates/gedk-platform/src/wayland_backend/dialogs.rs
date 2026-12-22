//! Asynchronous pure-Rust Linux file dialogs via `org.freedesktop.portal.FileChooser` (`zbus`)
//! with `zenity` fallback. Zero `libdbus-1`.
use crate::{EventWaker, FileDialogMode, FileDialogOptions, PlatformEvent, WindowId};
use futures_lite::StreamExt;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{MatchRule, MessageStream, Proxy, message::Type};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";

struct ActiveRequest {
    cancel_tx: async_channel::Sender<()>,
}

pub(super) struct Dialogs {
    next_id: AtomicU64,
    cancelled: Arc<Mutex<HashSet<u64>>>,
    active: Arc<Mutex<HashMap<u64, ActiveRequest>>>,
    results: Arc<Mutex<Vec<PlatformEvent>>>,
}

impl Dialogs {
    pub(super) fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            cancelled: Arc::new(Mutex::new(HashSet::new())),
            active: Arc::new(Mutex::new(HashMap::new())),
            results: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub(super) fn show(
        &self,
        window_id: WindowId,
        options: &FileDialogOptions,
        wake: EventWaker,
    ) -> u64 {
        let request_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (cancel_tx, cancel_rx) = async_channel::bounded(1);
        self.active
            .lock()
            .unwrap()
            .insert(request_id, ActiveRequest { cancel_tx });

        let options = options.clone();
        let cancelled = Arc::clone(&self.cancelled);
        let active = Arc::clone(&self.active);
        let results = Arc::clone(&self.results);
        std::thread::spawn(move || {
            let outcome = async_io::block_on(run_portal_dialog(&options, &cancel_rx));
            let (confirmed, paths) = match outcome {
                Ok(res) => res,
                Err(()) => run_zenity_fallback(&options, &cancel_rx),
            };
            active.lock().unwrap().remove(&request_id);
            if !cancelled.lock().unwrap().remove(&request_id) {
                results
                    .lock()
                    .unwrap()
                    .push(PlatformEvent::FileDialogResult {
                        window_id,
                        request_id,
                        confirmed,
                        paths,
                    });
                wake.wake();
            }
        });
        request_id
    }

    pub(super) fn cancel(&self, request_id: u64) {
        self.cancelled.lock().unwrap().insert(request_id);
        if let Some(req) = self.active.lock().unwrap().remove(&request_id) {
            let _ = req.cancel_tx.try_send(());
        }
    }

    pub(super) fn take_events(&self) -> Vec<PlatformEvent> {
        std::mem::take(&mut *self.results.lock().unwrap())
    }
}

impl Drop for Dialogs {
    fn drop(&mut self) {
        let active = std::mem::take(&mut *self.active.lock().unwrap());
        for (_, req) in active {
            let _ = req.cancel_tx.try_send(());
        }
    }
}

async fn run_portal_dialog(
    options: &FileDialogOptions,
    cancel_rx: &async_channel::Receiver<()>,
) -> std::result::Result<(bool, Vec<PathBuf>), ()> {
    let connection = zbus::connection::Builder::session()
        .map_err(|_| ())?
        .build()
        .await
        .map_err(|_| ())?;
    let proxy = Proxy::new(
        &connection,
        PORTAL,
        PORTAL_PATH,
        "org.freedesktop.portal.FileChooser",
    )
    .await
    .map_err(|_| ())?;

    let mut portal_opts: HashMap<&str, Value<'_>> = HashMap::new();
    match options.mode {
        FileDialogMode::OpenFile | FileDialogMode::OpenAny => {}
        FileDialogMode::OpenFiles => {
            portal_opts.insert("multiple", Value::from(true));
        }
        FileDialogMode::OpenDir => {
            portal_opts.insert("directory", Value::from(true));
        }
        FileDialogMode::SaveFile => {
            if let Some(name) = &options.filename {
                portal_opts.insert("current_name", Value::from(name.as_str()));
            }
        }
    }
    let dir_bytes;
    if let Some(dir) = &options.directory {
        let mut bytes = dir.as_os_str().as_encoded_bytes().to_vec();
        bytes.push(0);
        dir_bytes = bytes;
        portal_opts.insert("current_folder", Value::from(dir_bytes.as_slice()));
    }

    let method = if options.mode == FileDialogMode::SaveFile {
        "SaveFile"
    } else {
        "OpenFile"
    };
    let req_path: OwnedObjectPath = proxy
        .call(method, &("", options.title.as_str(), portal_opts))
        .await
        .map_err(|_| ())?;

    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(PORTAL)
        .map_err(|_| ())?
        .path(req_path.as_str())
        .map_err(|_| ())?
        .interface("org.freedesktop.portal.Request")
        .map_err(|_| ())?
        .member("Response")
        .map_err(|_| ())?
        .build();
    let mut stream = MessageStream::for_match_rule(rule, &connection, Some(4))
        .await
        .map_err(|_| ())?;

    enum Wait {
        Msg(Option<zbus::Result<zbus::Message>>),
        Cancelled,
    }
    let res = futures_lite::future::or(async { Wait::Msg(stream.next().await) }, async {
        let _ = cancel_rx.recv().await;
        Wait::Cancelled
    })
    .await;

    match res {
        Wait::Cancelled => {
            if let Ok(req_proxy) = Proxy::new(
                &connection,
                PORTAL,
                req_path.as_str(),
                "org.freedesktop.portal.Request",
            )
            .await
            {
                let _ = req_proxy.call::<_, _, ()>("Close", &()).await;
            }
            Ok((false, Vec::new()))
        }
        Wait::Msg(Some(Ok(msg))) => {
            let Ok((code, results)) = msg
                .body()
                .deserialize::<(u32, HashMap<String, OwnedValue>)>()
            else {
                return Ok((false, Vec::new()));
            };
            if code != 0 {
                return Ok((false, Vec::new()));
            }
            let mut paths = Vec::new();
            if let Some(uris_val) = results.get("uris")
                && let Ok(uris) = Vec::<String>::try_from(uris_val.clone())
            {
                for uri in uris {
                    if let Some(path) = super::decode_file_uri(&uri) {
                        paths.push(path);
                    }
                }
            }
            Ok((true, paths))
        }
        _ => Ok((false, Vec::new())),
    }
}

fn run_zenity_fallback(
    options: &FileDialogOptions,
    cancel_rx: &async_channel::Receiver<()>,
) -> (bool, Vec<PathBuf>) {
    let mut cmd = std::process::Command::new("zenity");
    cmd.arg("--file-selection").arg("--separator=\n");
    if !options.title.is_empty() {
        cmd.arg(format!("--title={}", options.title));
    }
    match options.mode {
        FileDialogMode::OpenFile | FileDialogMode::OpenAny => {}
        FileDialogMode::OpenFiles => {
            cmd.arg("--multiple");
        }
        FileDialogMode::OpenDir => {
            cmd.arg("--directory");
        }
        FileDialogMode::SaveFile => {
            cmd.arg("--save");
        }
    }
    if let Some(dir) = &options.directory {
        let mut path = dir.clone();
        if let Some(name) = &options.filename {
            path.push(name);
        }
        cmd.arg(format!("--filename={}", path.display()));
    }
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let Ok(mut child) = cmd.spawn() else {
        return (false, Vec::new());
    };
    loop {
        if cancel_rx.try_recv().is_ok() {
            let _ = child.kill();
            let _ = child.wait();
            return (false, Vec::new());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return (false, Vec::new());
                }
                let mut out = String::new();
                if let Some(mut stdout) = child.stdout.take() {
                    let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
                }
                let paths = out
                    .lines()
                    .filter(|line| !line.is_empty())
                    .map(PathBuf::from)
                    .collect();
                return (true, paths);
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(_) => return (false, Vec::new()),
        }
    }
}
