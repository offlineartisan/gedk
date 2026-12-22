//! Pure-Rust XDG Desktop Portal `FileChooser` via `zbus` (zero `libdbus-1`).

use crate::{
    EventWaker, FileDialogMode, FileDialogOptions, PlatformError, PlatformEvent, Result, WindowId,
};
use futures_lite::StreamExt;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{MatchRule, MessageStream, Proxy, message::Type};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";

pub(super) struct Dialogs {
    next_id: AtomicU64,
    results: Arc<Mutex<Vec<PlatformEvent>>>,
    active_paths: Arc<Mutex<HashMap<u64, OwnedObjectPath>>>,
    wake: EventWaker,
}

impl Dialogs {
    pub fn new(wake: EventWaker) -> Self {
        Self {
            next_id: AtomicU64::new(1),
            results: Arc::new(Mutex::new(Vec::new())),
            active_paths: Arc::new(Mutex::new(HashMap::new())),
            wake,
        }
    }

    pub fn show(&self, window_id: WindowId, xwin: u32, options: &FileDialogOptions) -> Result<u64> {
        let request_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let parent_window = format!("x11:{xwin:x}");
        let opts = options.clone();
        let results = Arc::clone(&self.results);
        let active_paths = Arc::clone(&self.active_paths);
        let wake = self.wake.clone();

        std::thread::spawn(move || {
            let outcome = async_io::block_on(run_file_chooser(
                request_id,
                parent_window,
                opts,
                Arc::clone(&active_paths),
            ));
            active_paths.lock().unwrap().remove(&request_id);
            let (confirmed, paths) = outcome.unwrap_or((false, Vec::new()));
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
        });
        Ok(request_id)
    }

    pub fn cancel(&self, request_id: u64) -> Result<()> {
        let Some(path) = self.active_paths.lock().unwrap().remove(&request_id) else {
            return Err(PlatformError::InvalidArgument(format!(
                "no active file dialog {request_id}"
            )));
        };
        std::thread::spawn(move || {
            let _ = async_io::block_on(async move {
                let conn = zbus::connection::Builder::session()?
                    .method_timeout(Duration::from_secs(2))
                    .build()
                    .await?;
                let proxy = Proxy::new(
                    &conn,
                    PORTAL,
                    path.as_str(),
                    "org.freedesktop.portal.Request",
                )
                .await?;
                proxy.call::<_, _, ()>("Close", &()).await
            });
        });
        Ok(())
    }

    pub fn pending(&self) -> bool {
        !self.results.lock().unwrap().is_empty()
    }

    pub fn take(&self) -> Vec<PlatformEvent> {
        std::mem::take(&mut *self.results.lock().unwrap())
    }
}

async fn run_file_chooser(
    request_id: u64,
    parent_window: String,
    options: FileDialogOptions,
    active_paths: Arc<Mutex<HashMap<u64, OwnedObjectPath>>>,
) -> zbus::Result<(bool, Vec<PathBuf>)> {
    let conn = zbus::connection::Builder::session()?
        .method_timeout(Duration::from_secs(5))
        .build()
        .await?;
    let proxy = Proxy::new(
        &conn,
        PORTAL,
        PORTAL_PATH,
        "org.freedesktop.portal.FileChooser",
    )
    .await?;

    let token = format!("okit_{}_{}", std::process::id(), request_id);
    let unique = conn
        .unique_name()
        .map(|n| n.as_str().trim_start_matches(':').replace('.', "_"))
        .unwrap_or_default();
    let expected_path = format!("/org/freedesktop/portal/desktop/request/{unique}/{token}");

    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(PORTAL)?
        .path(expected_path.as_str())?
        .interface("org.freedesktop.portal.Request")?
        .member("Response")?
        .build();
    let mut responses = MessageStream::for_match_rule(rule, &conn, Some(4)).await?;

    let mut portal_opts: HashMap<&str, Value<'_>> = HashMap::new();
    portal_opts.insert("handle_token", Value::from(token.as_str()));
    match options.mode {
        FileDialogMode::OpenFiles => {
            portal_opts.insert("multiple", Value::from(true));
        }
        FileDialogMode::OpenDir => {
            portal_opts.insert("directory", Value::from(true));
        }
        _ => {}
    }
    let dir_bytes: Option<Vec<u8>> = options.directory.as_ref().map(|d| {
        let mut b = d.to_string_lossy().as_bytes().to_vec();
        b.push(0);
        b
    });
    if let Some(ref b) = dir_bytes {
        portal_opts.insert("current_folder", Value::from(b.as_slice()));
    }
    if let Some(ref name) = options.filename {
        portal_opts.insert("current_name", Value::from(name.as_str()));
    }

    let method = if options.mode == FileDialogMode::SaveFile {
        "SaveFile"
    } else {
        "OpenFile"
    };
    let req_path: OwnedObjectPath = proxy
        .call(
            method,
            &(parent_window.as_str(), options.title.as_str(), portal_opts),
        )
        .await?;
    active_paths.lock().unwrap().insert(request_id, req_path);

    if let Some(Ok(msg)) = responses.next().await
        && let Ok((response, body)) = msg
            .body()
            .deserialize::<(u32, HashMap<String, OwnedValue>)>()
    {
        if response != 0 {
            return Ok((false, Vec::new()));
        }
        let mut paths = Vec::new();
        if let Some(uris_val) = body.get("uris")
            && let Ok(uris) = Vec::<String>::try_from(uris_val.clone())
        {
            for uri in uris {
                if let Some(p) = uri.strip_prefix("file://") {
                    paths.push(PathBuf::from(percent_decode(p)));
                }
            }
        }
        return Ok((true, paths));
    }
    Ok((false, Vec::new()))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
