//! The part of [`T3CodeTransport`] that talks to T3 Code's MCP endpoint.
//!
//! The `t3` CLI starts, messages, reads, lists and configures threads. The server's MCP endpoint
//! serves the rest of what a thread can do: stop a run, rename, archive and settle, upload
//! attachments, answer a question by its choices, manage queued messages, steer a run, read the
//! activity log, and pick the permission and plan modes of a new thread. A client reaches it
//! after the user approves it once in T3 Code (OAuth authorization code with PKCE).
//!
//! | MCP tool | Transport method |
//! | --- | --- |
//! | `t3_thread_interrupt` | [`AgentTransport::interrupt_thread`] |
//! | `t3_thread_update` | [`AgentTransport::rename_thread`] |
//! | `t3_thread_organize` | [`AgentTransport::organize_thread`] |
//! | `t3_attachment_prepare_upload`, `t3_thread_send_attachments` | [`AgentTransport::send_attachments`] |
//! | `t3_pending_request` | [`AgentTransport::pending_requests`], [`AgentTransport::answer_request`] |
//! | `t3_queue` | [`AgentTransport::queued_messages`], [`AgentTransport::queued_text`], [`AgentTransport::edit_queued`], [`AgentTransport::move_queued`], [`AgentTransport::cancel_queued`], [`AgentTransport::steer_with_queued`] |
//! | `t3_thread_send` (`mode`, `freshContext`) | [`AgentTransport::send_with_options`] |
//! | `t3_thread_read` (`view: activity`) | [`AgentTransport::thread_activity`] |
//! | `orchestrator_capabilities` | [`AgentTransport::model_catalog`] |
//! | `t3_thread_launch`, `t3_project_list` | [`AgentTransport::start_thread`] with attachments or modes |
//!
//! [`AgentTransport::interrupt_thread`]: super::AgentTransport::interrupt_thread
//! [`AgentTransport::rename_thread`]: super::AgentTransport::rename_thread
//! [`AgentTransport::organize_thread`]: super::AgentTransport::organize_thread
//! [`AgentTransport::send_attachments`]: super::AgentTransport::send_attachments
//! [`AgentTransport::pending_requests`]: super::AgentTransport::pending_requests
//! [`AgentTransport::answer_request`]: super::AgentTransport::answer_request
//! [`AgentTransport::queued_messages`]: super::AgentTransport::queued_messages
//! [`AgentTransport::cancel_queued`]: super::AgentTransport::cancel_queued
//! [`AgentTransport::steer_with_queued`]: super::AgentTransport::steer_with_queued
//! [`AgentTransport::queued_text`]: super::AgentTransport::queued_text
//! [`AgentTransport::edit_queued`]: super::AgentTransport::edit_queued
//! [`AgentTransport::move_queued`]: super::AgentTransport::move_queued
//! [`AgentTransport::send_with_options`]: super::AgentTransport::send_with_options
//! [`AgentTransport::model_catalog`]: super::AgentTransport::model_catalog
//! [`AgentTransport::thread_activity`]: super::AgentTransport::thread_activity
//! [`AgentTransport::start_thread`]: super::AgentTransport::start_thread

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::json::{JsonVal, parse_json};
use super::mcp::{Grant, HttpUrl, McpError, McpSession, PendingAuthorization, begin_authorization};
use super::transport::{
    AgentActivityItem, AgentActivityPage, AgentModelOffer, AgentModelOption, AgentModelSelection,
    AgentPendingRequest, AgentQuestion, AgentQuestionOption, AgentQueuedMessage, AgentSendMode,
    AgentSendOptions, AgentStartRequest, AgentStartResponse, AgentThreadAction,
    AgentWorktreeRequest, T3CodeTransport, needs_model_selection_error,
};

const NOT_CONNECTED: &str = "Connect to T3 Code in Settings first.";
const CONNECTION_LOST: &str =
    "T3 Code no longer accepts this connection. Connect again in Settings.";
const DEFAULT_ORIGIN: &str = "http://127.0.0.1:3773";
const MAX_ATTACHMENTS: usize = 8;
const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;

pub(super) const TOOL_INTERRUPT: &str = "t3_thread_interrupt";
pub(super) const TOOL_UPDATE: &str = "t3_thread_update";
pub(super) const TOOL_ORGANIZE: &str = "t3_thread_organize";
pub(super) const TOOL_PREPARE_UPLOAD: &str = "t3_attachment_prepare_upload";
pub(super) const TOOL_SEND_ATTACHMENTS: &str = "t3_thread_send_attachments";
pub(super) const TOOL_DISCARD_UPLOAD: &str = "t3_attachment_discard";
pub(super) const TOOL_PENDING_REQUEST: &str = "t3_pending_request";
pub(super) const TOOL_QUEUE: &str = "t3_queue";
pub(super) const TOOL_SEND: &str = "t3_thread_send";
pub(super) const TOOL_READ: &str = "t3_thread_read";
pub(super) const TOOL_LAUNCH: &str = "t3_thread_launch";
pub(super) const TOOL_PROJECT_LIST: &str = "t3_project_list";
pub(super) const TOOL_CATALOG: &str = "orchestrator_capabilities";

/// The transport's MCP connection: the open session, or an authorization in progress.
#[derive(Default)]
pub(super) struct McpLink {
    session: Option<McpSession>,
    grant: Option<Grant>,
    tools: Vec<String>,
    pending: Option<PendingAuthorization>,
    /// The credential file was read once already.
    restored: bool,
}

impl std::fmt::Debug for McpLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the token.
        f.debug_struct("McpLink")
            .field("connected", &self.session.is_some())
            .field("tools", &self.tools.len())
            .finish()
    }
}

fn s(text: impl Into<String>) -> JsonVal {
    JsonVal::string(text)
}

fn field(val: &JsonVal, key: &str) -> String {
    val.str_field(key).unwrap_or("").to_string()
}

/// MIME type and attachment kind (`image` or `file`) for a path, from its extension.
fn mime_for(path: &Path) -> (&'static str, &'static str) {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => ("image/png", "image"),
        "jpg" | "jpeg" => ("image/jpeg", "image"),
        "gif" => ("image/gif", "image"),
        "webp" => ("image/webp", "image"),
        "pdf" => ("application/pdf", "file"),
        "json" => ("application/json", "file"),
        "svg" => ("image/svg+xml", "file"),
        "zip" => ("application/zip", "file"),
        "md" => ("text/markdown", "file"),
        "html" | "htm" => ("text/html", "file"),
        "csv" => ("text/csv", "file"),
        "txt" | "log" | "rs" | "toml" | "yaml" | "yml" | "py" | "js" | "ts" | "tsx" | "jsx"
        | "c" | "h" | "cpp" | "go" | "java" | "sh" | "css" | "xml" | "diff" | "patch" => {
            ("text/plain", "file")
        }
        _ => ("application/octet-stream", "file"),
    }
}

fn parse_pending_request(val: &JsonVal, fallback_id: &str) -> AgentPendingRequest {
    AgentPendingRequest {
        request_id: val
            .str_field("requestId")
            .unwrap_or(fallback_id)
            .to_string(),
        questions: val
            .get("questions")
            .and_then(JsonVal::as_array)
            .unwrap_or(&[])
            .iter()
            .map(|q| AgentQuestion {
                id: field(q, "id"),
                header: field(q, "header"),
                question: field(q, "question"),
                options: q
                    .get("options")
                    .and_then(JsonVal::as_array)
                    .unwrap_or(&[])
                    .iter()
                    .map(|o| AgentQuestionOption {
                        label: field(o, "label"),
                        description: field(o, "description"),
                    })
                    .collect(),
                multi_select: q.get("multiSelect").and_then(JsonVal::as_bool) == Some(true),
            })
            .collect(),
    }
}

/// Characters of one activity entry per read. The host's limit.
const ACTIVITY_ITEM_PIECE: f64 = 20_000.0;

fn parse_activity(val: &JsonVal) -> AgentActivityPage {
    let mut items: Vec<AgentActivityItem> = val
        .get("items")
        .and_then(JsonVal::as_array)
        .unwrap_or(&[])
        .iter()
        .map(|item| AgentActivityItem {
            position: item
                .get("position")
                .and_then(JsonVal::as_f64)
                .unwrap_or(0.0) as u64,
            kind: field(item, "type"),
            status: field(item, "status"),
            title: item
                .str_field("title")
                .filter(|t| !t.trim().is_empty())
                .map(str::to_string),
            text: field(item, "text"),
            run_id: item.str_field("runId").map(str::to_string),
            item_id: item.str_field("itemId").map(str::to_string),
            truncated: item.get("textTruncated").and_then(JsonVal::as_bool) == Some(true),
        })
        .collect();
    items.sort_by_key(|item| item.position);
    // The host names `earlierPosition` only while older entries exist. Its `hasMore` is about
    // newer ones, so the latest page has `hasMore: false` and still pages back.
    let earlier = val
        .get("earlierPosition")
        .and_then(JsonVal::as_f64)
        .map(|position| position as u64);
    AgentActivityPage { items, earlier }
}

/// A JSON scalar as the text an option takes: `high`, `true`, `3`.
fn scalar_text(val: &JsonVal) -> Option<String> {
    match val {
        JsonVal::Str(text) => Some(text.clone()),
        JsonVal::Bool(flag) => Some(flag.to_string()),
        JsonVal::Number(n) if n.fract() == 0.0 => Some(format!("{}", *n as i64)),
        JsonVal::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn parse_model_catalog(val: &JsonVal) -> Vec<AgentModelOffer> {
    let mut offers = Vec::new();
    for provider in val
        .get("providers")
        .and_then(JsonVal::as_array)
        .unwrap_or(&[])
    {
        let Some(provider_id) = provider.str_field("providerInstanceId") else {
            continue;
        };
        let disabled = provider
            .get("constraints")
            .and_then(JsonVal::as_array)
            .unwrap_or(&[])
            .iter()
            .filter_map(JsonVal::as_str)
            .any(|constraint| constraint.to_ascii_lowercase().contains("disabled"));
        if disabled {
            continue;
        }
        let provider_label = provider
            .str_field("displayName")
            .unwrap_or(provider_id)
            .to_string();
        for model in provider
            .get("models")
            .and_then(JsonVal::as_array)
            .unwrap_or(&[])
        {
            let Some(model_id) = model.str_field("id") else {
                continue;
            };
            let options = model
                .get("options")
                .and_then(JsonVal::as_array)
                .unwrap_or(&[])
                .iter()
                .filter_map(|option| {
                    Some(AgentModelOption {
                        id: option.str_field("id")?.to_string(),
                        values: option
                            .get("values")
                            .and_then(JsonVal::as_array)
                            .unwrap_or(&[])
                            .iter()
                            .filter_map(scalar_text)
                            .collect(),
                        default: option.get("default").and_then(scalar_text),
                    })
                })
                .collect();
            offers.push(AgentModelOffer {
                provider: provider_id.to_string(),
                provider_label: provider_label.clone(),
                model: model_id.to_string(),
                label: model.str_field("label").map(str::to_string),
                options,
            });
        }
    }
    offers
}

/// Days since 1970-01-01 as a proleptic Gregorian `(year, month, day)`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// `time` as ISO 8601 UTC with second precision: `2026-01-02T03:04:05.000Z`.
pub(super) fn iso8601_utc(time: SystemTime) -> String {
    let secs = time
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let rem = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.000Z",
        rem / 3_600,
        (rem % 3_600) / 60,
        rem % 60
    )
}

impl T3CodeTransport {
    /// The T3 Code server to connect to: [`Self::with_origin`] or `GEDK_T3_ORIGIN`, then
    /// the `origin` the running server wrote to `userdata/server-runtime.json`, then the
    /// default port.
    pub(super) fn server_origin(&self) -> Result<HttpUrl, String> {
        if let Some(origin) = self.origin.as_deref().filter(|o| !o.trim().is_empty()) {
            return HttpUrl::parse(origin).map(|url| url.with_path("/"));
        }
        let home = self.t3_home.clone().or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".t3"))
        });
        let recorded = home
            .map(|home| home.join("userdata").join("server-runtime.json"))
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| parse_json(&text).ok())
            .and_then(|val| val.str_field("origin").map(str::to_string));
        HttpUrl::parse(recorded.as_deref().unwrap_or(DEFAULT_ORIGIN)).map(|url| url.with_path("/"))
    }

    fn lock_link(&self) -> MutexGuard<'_, McpLink> {
        self.link.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reopens the session from the credential file, once per transport.
    fn restore(&self, link: &mut McpLink) {
        if link.restored || link.session.is_some() {
            return;
        }
        link.restored = true;
        let Some(grant) = self
            .credential_file
            .as_deref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| parse_json(&text).ok())
            .and_then(|val| {
                Some(Grant {
                    token: val.str_field("token")?.to_string(),
                    client_id: field(&val, "clientId"),
                    mcp: HttpUrl::parse(val.str_field("mcp")?).ok()?,
                    revocation: val
                        .str_field("revocation")
                        .and_then(|url| HttpUrl::parse(url).ok()),
                })
            })
        else {
            return;
        };
        match McpSession::open(
            grant.mcp.clone(),
            grant.token.clone(),
            &self.client_name,
            self.timeout,
        ) {
            Ok((session, tools)) => {
                link.session = Some(session);
                link.tools = tools;
                link.grant = Some(grant);
            }
            Err(McpError::Unauthorized) => self.forget_credential(),
            // The server may be down for now; the file stays for the next start.
            Err(McpError::Other(_)) => link.restored = false,
        }
    }

    fn store_credential(&self, grant: &Grant) -> Result<(), String> {
        let Some(path) = self.credential_file.as_deref() else {
            return Ok(());
        };
        let mut fields = vec![
            ("mcp".to_string(), s(grant.mcp.to_string())),
            ("token".to_string(), s(grant.token.clone())),
            ("clientId".to_string(), s(grant.client_id.clone())),
        ];
        if let Some(revocation) = &grant.revocation {
            fields.push(("revocation".to_string(), s(revocation.to_string())));
        }
        let text = JsonVal::Object(fields).to_json();
        let failed = |err: std::io::Error| {
            format!(
                "Connected, but the credential could not be saved to {}: {err}",
                path.display()
            )
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(failed)?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path).map_err(failed)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // An existing file keeps its old mode on open, so set it again.
            let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        std::io::Write::write_all(&mut file, text.as_bytes()).map_err(failed)
    }

    fn forget_credential(&self) {
        if let Some(path) = self.credential_file.as_deref() {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Tools the connected session may call, or `None` when not connected.
    pub(super) fn mcp_tools(&self) -> Option<Vec<String>> {
        let mut link = self.lock_link();
        self.restore(&mut link);
        link.session.is_some().then(|| link.tools.clone())
    }

    pub(super) fn has_tool(&self, tool: &str) -> bool {
        self.mcp_tools()
            .is_some_and(|tools| tools.iter().any(|t| t == tool))
    }

    fn with_session<R>(
        &self,
        run: impl FnOnce(&mut McpSession) -> Result<R, McpError>,
    ) -> Result<R, String> {
        let mut link = self.lock_link();
        self.restore(&mut link);
        let Some(session) = link.session.as_mut() else {
            return Err(NOT_CONNECTED.to_string());
        };
        match run(session) {
            Ok(value) => Ok(value),
            Err(McpError::Unauthorized) => {
                link.session = None;
                link.grant = None;
                link.tools.clear();
                self.forget_credential();
                Err(CONNECTION_LOST.to_string())
            }
            Err(McpError::Other(message)) => Err(message),
        }
    }

    fn call<const N: usize>(
        &self,
        tool: &str,
        arguments: [(&str, JsonVal); N],
    ) -> Result<JsonVal, String> {
        let arguments = JsonVal::object(arguments);
        self.with_session(|session| session.call(tool, arguments))
    }

    // -- Connecting -----------------------------------------------------------------------------

    pub(super) fn mcp_begin_connect(&self) -> Result<String, String> {
        let origin = self.server_origin()?;
        let pending = begin_authorization(&origin, &self.client_name, self.timeout)
            .map_err(|err| format!("{err} Is T3 Code running?"))?;
        let url = pending.url.clone();
        self.connect_cancel.store(false, Ordering::Relaxed);
        self.lock_link().pending = Some(pending);
        Ok(url)
    }

    pub(super) fn mcp_finish_connect(&self) -> Result<(), String> {
        // Wait without the lock: the popup keeps polling the thread meanwhile.
        let pending = self
            .lock_link()
            .pending
            .take()
            .ok_or("Start connecting first.")?;
        let grant = pending.wait(self.connect_timeout, &self.connect_cancel)?;
        let (session, tools) = McpSession::open(
            grant.mcp.clone(),
            grant.token.clone(),
            &self.client_name,
            self.timeout,
        )
        .map_err(|err| match err {
            McpError::Unauthorized => "T3 Code refused the new token.".to_string(),
            McpError::Other(message) => message,
        })?;
        let stored = self.store_credential(&grant);
        let mut link = self.lock_link();
        link.session = Some(session);
        link.tools = tools;
        link.grant = Some(grant);
        link.restored = true;
        stored
    }

    pub(super) fn mcp_cancel_connect(&self) {
        self.connect_cancel.store(true, Ordering::Relaxed);
        self.lock_link().pending = None;
    }

    pub(super) fn mcp_disconnect(&self) {
        let grant = {
            let mut link = self.lock_link();
            link.session = None;
            link.tools.clear();
            link.pending = None;
            link.restored = true;
            link.grant.take()
        };
        self.forget_credential();
        if let Some(grant) = grant {
            grant.revoke(Duration::from_secs(5));
        }
    }

    // -- Thread actions -------------------------------------------------------------------------

    pub(super) fn mcp_interrupt(&self, thread_id: &str) -> Result<(), String> {
        self.call(TOOL_INTERRUPT, [("threadId", s(thread_id))])
            .map(|_| ())
    }

    pub(super) fn mcp_rename(&self, thread_id: &str, title: Option<&str>) -> Result<(), String> {
        match title.map(str::trim) {
            Some("") => Err("Type a title first.".to_string()),
            Some(title) => self.call(
                TOOL_UPDATE,
                [
                    ("action", s("rename")),
                    ("threadId", s(thread_id)),
                    ("title", s(title)),
                ],
            ),
            None => self.call(
                TOOL_UPDATE,
                [
                    ("action", s("regenerate_title")),
                    ("threadId", s(thread_id)),
                ],
            ),
        }
        .map(|_| ())
    }

    pub(super) fn mcp_organize(
        &self,
        thread_id: &str,
        action: AgentThreadAction,
    ) -> Result<(), String> {
        let name = match action {
            AgentThreadAction::Archive => "archive",
            AgentThreadAction::Unarchive => "unarchive",
            AgentThreadAction::Settle => "settle",
            AgentThreadAction::Unsettle => "unsettle",
            AgentThreadAction::Pin => "pin",
            AgentThreadAction::Unpin => "unpin",
            AgentThreadAction::Snooze(_) => "snooze",
            AgentThreadAction::Unsnooze => "unsnooze",
            AgentThreadAction::MarkUnread => "mark_unread",
        };
        match action {
            AgentThreadAction::Snooze(span) => self.call(
                TOOL_ORGANIZE,
                [
                    ("action", s(name)),
                    ("threadId", s(thread_id)),
                    ("snoozedUntil", s(iso8601_utc(SystemTime::now() + span))),
                ],
            ),
            _ => self.call(
                TOOL_ORGANIZE,
                [("action", s(name)), ("threadId", s(thread_id))],
            ),
        }
        .map(|_| ())
    }

    pub(super) fn mcp_pending_requests(
        &self,
        thread_id: &str,
    ) -> Result<Vec<AgentPendingRequest>, String> {
        let listed = self.call(
            TOOL_PENDING_REQUEST,
            [("action", s("list")), ("threadId", s(thread_id))],
        )?;
        let ids: Vec<String> = listed
            .get("requestIds")
            .and_then(JsonVal::as_array)
            .unwrap_or(&[])
            .iter()
            .filter_map(JsonVal::as_str)
            .map(str::to_string)
            .collect();
        ids.iter()
            .map(|id| {
                self.call(
                    TOOL_PENDING_REQUEST,
                    [
                        ("action", s("read")),
                        ("threadId", s(thread_id)),
                        ("requestId", s(id.clone())),
                    ],
                )
                .map(|val| parse_pending_request(&val, id))
            })
            .collect()
    }

    pub(super) fn mcp_answer_request(
        &self,
        thread_id: &str,
        request_id: &str,
        answers: &[(String, Vec<String>)],
    ) -> Result<(), String> {
        let answers = JsonVal::Object(
            answers
                .iter()
                .map(|(question, picked)| {
                    let value = match picked.as_slice() {
                        [one] => s(one.clone()),
                        many => JsonVal::Array(many.iter().cloned().map(s).collect()),
                    };
                    (question.clone(), value)
                })
                .collect(),
        );
        self.call(
            TOOL_PENDING_REQUEST,
            [
                ("action", s("respond")),
                ("threadId", s(thread_id)),
                ("requestId", s(request_id)),
                ("answers", answers),
            ],
        )
        .map(|_| ())
    }

    pub(super) fn mcp_queued_messages(
        &self,
        thread_id: &str,
    ) -> Result<Vec<AgentQueuedMessage>, String> {
        let listed = self.call(
            TOOL_QUEUE,
            [("action", s("list")), ("threadId", s(thread_id))],
        )?;
        Ok(listed
            .get("items")
            .and_then(JsonVal::as_array)
            .unwrap_or(&[])
            .iter()
            .map(|item| AgentQueuedMessage {
                run_id: field(item, "queuedRunId"),
                text: field(item, "text"),
                truncated: item.get("truncated").and_then(JsonVal::as_bool) == Some(true),
            })
            .collect())
    }

    pub(super) fn mcp_cancel_queued(&self, thread_id: &str, run_id: &str) -> Result<(), String> {
        self.call(
            TOOL_QUEUE,
            [
                ("action", s("cancel")),
                ("threadId", s(thread_id)),
                ("queuedRunId", s(run_id)),
            ],
        )
        .map(|_| ())
    }

    pub(super) fn mcp_steer_with_queued(
        &self,
        thread_id: &str,
        run_id: &str,
    ) -> Result<(), String> {
        let thread = self.call(
            TOOL_READ,
            [("threadId", s(thread_id)), ("limit", JsonVal::Number(1.0))],
        )?;
        let active = thread
            .get("thread")
            .and_then(|t| t.str_field("activeRunId"))
            .ok_or("No run is in progress, so there is nothing to steer.")?
            .to_string();
        self.call(
            TOOL_QUEUE,
            [
                ("action", s("promote_to_steer")),
                ("threadId", s(thread_id)),
                ("queuedRunId", s(run_id)),
                ("targetRunId", s(active)),
            ],
        )
        .map(|_| ())
    }

    pub(super) fn mcp_queued_text(&self, thread_id: &str, run_id: &str) -> Result<String, String> {
        let read = self.call(
            TOOL_QUEUE,
            [
                ("action", s("read")),
                ("threadId", s(thread_id)),
                ("queuedRunId", s(run_id)),
            ],
        )?;
        read.str_field("text")
            .or_else(|| read.get("item").and_then(|item| item.str_field("text")))
            .map(str::to_string)
            .ok_or_else(|| "T3 Code returned no text for the queued message.".to_string())
    }

    pub(super) fn mcp_edit_queued(
        &self,
        thread_id: &str,
        run_id: &str,
        text: &str,
    ) -> Result<(), String> {
        self.call(
            TOOL_QUEUE,
            [
                ("action", s("edit")),
                ("threadId", s(thread_id)),
                ("queuedRunId", s(run_id)),
                ("text", s(text)),
            ],
        )
        .map(|_| ())
    }

    pub(super) fn mcp_move_queued(
        &self,
        thread_id: &str,
        run_id: &str,
        before: Option<&str>,
    ) -> Result<(), String> {
        self.call(
            TOOL_QUEUE,
            [
                ("action", s("reorder")),
                ("threadId", s(thread_id)),
                ("queuedRunId", s(run_id)),
                ("beforeRunId", before.map(s).unwrap_or(JsonVal::Null)),
            ],
        )
        .map(|_| ())
    }

    pub(super) fn mcp_send(
        &self,
        thread_id: &str,
        message: &str,
        options: AgentSendOptions,
    ) -> Result<(), String> {
        let mode = match options.mode {
            AgentSendMode::NextTurn => "queue",
            AgentSendMode::Steer => "steer",
            AgentSendMode::Restart => "restart",
        };
        let mut args = vec![
            ("threadId".to_string(), s(thread_id)),
            ("message".to_string(), s(message)),
            ("mode".to_string(), s(mode)),
        ];
        if options.fresh_context {
            args.push(("freshContext".to_string(), JsonVal::Bool(true)));
        }
        let arguments = JsonVal::Object(args);
        self.with_session(|session| session.call(TOOL_SEND, arguments))
            .map(|_| ())
    }

    pub(super) fn mcp_activity(
        &self,
        thread_id: &str,
        limit: usize,
        before: Option<u64>,
    ) -> Result<AgentActivityPage, String> {
        let mut args = vec![
            ("threadId".to_string(), s(thread_id)),
            ("view".to_string(), s("activity")),
            (
                "limit".to_string(),
                JsonVal::Number(limit.clamp(1, 100) as f64),
            ),
            ("maxCharsPerItem".to_string(), JsonVal::Number(600.0)),
        ];
        if let Some(before) = before {
            args.push(("beforePosition".to_string(), JsonVal::Number(before as f64)));
        }
        let arguments = JsonVal::Object(args);
        self.with_session(|session| session.call(TOOL_READ, arguments))
            .map(|val| parse_activity(&val))
    }

    /// Reads one activity entry to its end. The host hands out long text in pieces.
    pub(super) fn mcp_activity_item_text(
        &self,
        thread_id: &str,
        item_id: &str,
    ) -> Result<String, String> {
        let mut text = String::new();
        let mut offset = 0.0;
        // 64 pieces of 20,000 characters: more than any entry the host keeps.
        for _ in 0..64 {
            let arguments = JsonVal::Object(vec![
                ("threadId".to_string(), s(thread_id)),
                ("view".to_string(), s("activity")),
                ("itemId".to_string(), s(item_id)),
                ("textOffset".to_string(), JsonVal::Number(offset)),
                (
                    "maxCharsPerItem".to_string(),
                    JsonVal::Number(ACTIVITY_ITEM_PIECE),
                ),
            ]);
            let val = self.with_session(|session| session.call(TOOL_READ, arguments))?;
            let Some(item) = val
                .get("items")
                .and_then(JsonVal::as_array)
                .and_then(|items| items.first())
            else {
                return Err("That entry is no longer in the thread.".to_string());
            };
            text.push_str(item.str_field("text").unwrap_or(""));
            let more = item.get("textTruncated").and_then(JsonVal::as_bool) == Some(true);
            match item.get("nextTextOffset").and_then(JsonVal::as_f64) {
                Some(next) if more && next > offset => offset = next,
                _ => break,
            }
        }
        Ok(text)
    }

    pub(super) fn mcp_model_catalog(&self) -> Result<Vec<AgentModelOffer>, String> {
        self.with_session(|session| session.call(TOOL_CATALOG, JsonVal::Object(Vec::new())))
            .map(|val| parse_model_catalog(&val))
    }

    // -- Attachments and launch -----------------------------------------------------------------

    /// Uploads `files` and returns the attachment descriptors a send or launch call takes.
    fn upload_all(&self, files: &[PathBuf]) -> Result<JsonVal, String> {
        if files.len() > MAX_ATTACHMENTS {
            return Err(format!(
                "A message takes at most {MAX_ATTACHMENTS} attachments; this one has {}.",
                files.len()
            ));
        }
        let mut descriptors = Vec::with_capacity(files.len());
        for path in files {
            match self.upload_one(path) {
                Ok(descriptor) => descriptors.push(descriptor),
                Err(err) => {
                    self.discard_uploads(&JsonVal::Array(descriptors));
                    return Err(err);
                }
            }
        }
        Ok(JsonVal::Array(descriptors))
    }

    /// Drops uploads that no message will carry.
    fn discard_uploads(&self, attachments: &JsonVal) {
        if !self.has_tool(TOOL_DISCARD_UPLOAD) {
            return;
        }
        for attachment in attachments.as_array().unwrap_or(&[]) {
            if let Some(id) = attachment.str_field("id") {
                let _ = self.call(TOOL_DISCARD_UPLOAD, [("attachmentId", s(id))]);
            }
        }
    }

    /// Uploads one file and returns its attachment descriptor.
    fn upload_one(&self, path: &Path) -> Result<JsonVal, String> {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "attachment".to_string());
        let bytes =
            std::fs::read(path).map_err(|err| format!("Can't read {}: {err}", path.display()))?;
        let (mime, kind) = mime_for(path);
        let limit = if kind == "image" {
            MAX_IMAGE_BYTES
        } else {
            MAX_FILE_BYTES
        };
        if bytes.is_empty() || bytes.len() as u64 > limit {
            return Err(format!(
                "{name} is {} bytes. {} must be between 1 byte and {} MiB.",
                bytes.len(),
                if kind == "image" {
                    "An image"
                } else {
                    "A file"
                },
                limit / (1024 * 1024)
            ));
        }
        let describe = || {
            [
                ("type", s(kind)),
                ("name", s(name.clone())),
                ("mimeType", s(mime)),
                ("sizeBytes", JsonVal::Number(bytes.len() as f64)),
            ]
        };
        let slot = self.call(
            TOOL_PREPARE_UPLOAD,
            [("upload", JsonVal::object(describe()))],
        )?;
        let attachment_id = slot
            .str_field("attachmentId")
            .ok_or("T3 Code returned no upload slot.")?
            .to_string();
        let mut descriptor = describe().to_vec();
        descriptor.insert(1, ("id", s(attachment_id)));
        let descriptor = JsonVal::Object(
            descriptor
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect(),
        );
        let uploaded = self.with_session(|session| {
            let url = match slot.str_field("uploadUrl") {
                Some(url) => HttpUrl::parse(url)?,
                None => session
                    .url()
                    .with_path(slot.str_field("relativeUrl").unwrap_or("/")),
            };
            session.upload(&url, mime, &bytes)
        });
        if let Err(err) = uploaded {
            self.discard_uploads(&JsonVal::Array(vec![descriptor]));
            return Err(err);
        }
        Ok(descriptor)
    }

    pub(super) fn mcp_send_attachments(
        &self,
        thread_id: &str,
        message: &str,
        files: &[PathBuf],
    ) -> Result<(), String> {
        let attachments = self.upload_all(files)?;
        let sent = self.call(
            TOOL_SEND_ATTACHMENTS,
            [
                ("threadId", s(thread_id)),
                ("message", s(message)),
                ("attachments", attachments.clone()),
            ],
        );
        if sent.is_err() {
            self.discard_uploads(&attachments);
        }
        sent.map(|_| ())
    }

    /// The id of the T3 Code project whose folder holds `dir`.
    fn project_id_for(&self, dir: &Path) -> Result<String, String> {
        let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        let mut best: Option<(usize, String)> = None;
        let mut cursor: Option<f64> = None;
        for _ in 0..50 {
            let page = match cursor {
                Some(cursor) => self.call(
                    TOOL_PROJECT_LIST,
                    [
                        ("limit", JsonVal::Number(100.0)),
                        ("cursor", JsonVal::Number(cursor)),
                    ],
                )?,
                None => self.call(TOOL_PROJECT_LIST, [("limit", JsonVal::Number(100.0))])?,
            };
            for project in page
                .get("projects")
                .and_then(JsonVal::as_array)
                .unwrap_or(&[])
            {
                let removed = |key: &str| project.get(key).is_some_and(|v| *v != JsonVal::Null);
                if removed("deletedAt") || removed("archivedAt") {
                    continue;
                }
                let (Some(id), Some(root)) =
                    (project.str_field("id"), project.str_field("workspaceRoot"))
                else {
                    continue;
                };
                let root = Path::new(root);
                let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
                let depth = root.components().count();
                if dir.starts_with(&root) && best.as_ref().is_none_or(|(d, _)| depth > *d) {
                    best = Some((depth, id.to_string()));
                }
            }
            cursor = page.get("nextCursor").and_then(JsonVal::as_f64);
            if cursor.is_none() {
                break;
            }
        }
        best.map(|(_, id)| id).ok_or_else(|| {
            format!(
                "No T3 Code project holds {dir}. Add the folder first: t3 project add {dir}",
                dir = dir.display()
            )
        })
    }

    /// Starts a thread through `t3_thread_launch`, which takes attachments and modes.
    pub(super) fn mcp_launch(
        &self,
        req: &AgentStartRequest,
        model: Option<&AgentModelSelection>,
        worktree: Option<&AgentWorktreeRequest>,
    ) -> Result<AgentStartResponse, String> {
        let project_id = self.project_id_for(&req.project_dir)?;
        let title = match req.title.trim() {
            "" => req.message.lines().next().unwrap_or("New thread").trim(),
            title => title,
        };
        let attachments = match req.attachments.is_empty() {
            true => None,
            false => Some(self.upload_all(&req.attachments)?),
        };
        let launch = |model: Option<&AgentModelSelection>| {
            let mut args = vec![
                ("projectId".to_string(), s(project_id.clone())),
                (
                    "title".to_string(),
                    s(title.chars().take(120).collect::<String>()),
                ),
                ("message".to_string(), s(req.message.clone())),
            ];
            if req.generate_title {
                args.push(("generateTitle".to_string(), JsonVal::Bool(true)));
            }
            if let Some(model) = model {
                let options = model
                    .options
                    .iter()
                    .map(|(id, value)| {
                        let value = match value.as_str() {
                            "true" => JsonVal::Bool(true),
                            "false" => JsonVal::Bool(false),
                            other => s(other),
                        };
                        (id.clone(), value)
                    })
                    .collect();
                args.push((
                    "modelSelection".to_string(),
                    JsonVal::object([
                        ("instanceId", s(model.provider.clone())),
                        ("model", s(model.model.clone())),
                        ("options", JsonVal::Object(options)),
                    ]),
                ));
            }
            if let Some(mode) = req.runtime_mode.as_deref().filter(|m| !m.is_empty()) {
                args.push(("runtimeMode".to_string(), s(mode)));
            }
            if let Some(mode) = req.interaction_mode.as_deref().filter(|m| !m.is_empty()) {
                args.push(("interactionMode".to_string(), s(mode)));
            }
            if let Some(worktree) = worktree {
                let mut strategy = vec![
                    ("type".to_string(), s("worktree")),
                    ("baseRef".to_string(), s(worktree.base.clone())),
                    ("startFromOrigin".to_string(), JsonVal::Bool(false)),
                ];
                if let Some(branch) = worktree.branch.as_deref().filter(|b| !b.trim().is_empty()) {
                    strategy.push(("branch".to_string(), s(branch.trim())));
                }
                args.push(("workspaceStrategy".to_string(), JsonVal::Object(strategy)));
            }
            if let Some(attachments) = &attachments {
                args.push(("attachments".to_string(), attachments.clone()));
            }
            let arguments = JsonVal::Object(args);
            self.with_session(|session| session.call(TOOL_LAUNCH, arguments))
        };
        let mut started = launch(model);
        if model.is_none()
            && let Err(err) = &started
            && needs_model_selection_error(err)
        {
            // The project has no default model. Use the one its latest thread ran on, as a
            // start through the CLI does.
            started = match self.infer_recent_model(&req.project_dir) {
                Some((provider, model)) => launch(Some(&AgentModelSelection::new(provider, model))),
                None => Err(format!(
                    "{err} Pick a model in Settings, or set a default model for this project in T3 Code."
                )),
            };
        }
        if let (Err(_), Some(attachments)) = (&started, &attachments) {
            self.discard_uploads(attachments);
        }
        let started = started?;
        let thread_id = started
            .str_field("threadId")
            .or_else(|| started.get("thread").and_then(|t| t.str_field("threadId")))
            .ok_or("T3 Code started the thread but returned no id.")?
            .to_string();
        Ok(AgentStartResponse {
            thread_id,
            // The link here is a `t3-thread:` reference; the first poll brings the web link.
            link: None,
            initial_reply: None,
            status: started.str_field("status").map(str::to_string),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::fix_here::mcp::tests::{FAKE_TOKEN, FakeMcpHost, approve_in_browser};
    use crate::fix_here::transport::{AgentConnection, AgentTransport};

    const ALL_TOOLS: &[&str] = &[
        TOOL_INTERRUPT,
        TOOL_UPDATE,
        TOOL_ORGANIZE,
        TOOL_PREPARE_UPLOAD,
        TOOL_SEND_ATTACHMENTS,
        TOOL_DISCARD_UPLOAD,
        TOOL_PENDING_REQUEST,
        TOOL_QUEUE,
        TOOL_SEND,
        TOOL_READ,
        TOOL_LAUNCH,
        TOOL_PROJECT_LIST,
        TOOL_CATALOG,
    ];

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gedk-fix-here-mcp-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// A transport with no CLI behind it, pointed at the fake host.
    fn transport(host: &FakeMcpHost) -> T3CodeTransport {
        T3CodeTransport::new("/nonexistent/gedk-test-t3")
            .with_t3_home(None)
            .with_origin(host.origin.origin())
            .with_client_name("Demo App")
            .with_timeout(Duration::from_secs(5))
    }

    fn connect(transport: &T3CodeTransport) {
        let url = transport.begin_connect().expect("begin");
        let browser = std::thread::spawn(move || approve_in_browser(&url));
        transport.finish_connect().expect("finish");
        browser.join().unwrap();
    }

    fn call(tool: &str, arguments: &str) -> (String, String) {
        (tool.to_string(), arguments.to_string())
    }

    #[test]
    fn nothing_beyond_the_cli_is_offered_until_the_user_connects() {
        let host = FakeMcpHost::start(ALL_TOOLS);
        let transport = transport(&host);
        let caps = transport.capabilities();
        assert_eq!(caps.connection, AgentConnection::Disconnected);
        assert!(!caps.interrupt && !caps.rename && !caps.organize && !caps.upload_attachments);
        assert!(!caps.questions && !caps.queue_control && !caps.send_modes && !caps.activity);
        assert!(!caps.start_modes && !caps.model_catalog);
        assert_eq!(
            transport.interrupt_thread("t-1"),
            Err("Stopping a run needs the T3 Code connection. Connect in Settings.".to_string())
        );
        assert_eq!(
            transport.rename_thread("t-1", Some("New")),
            Err(NOT_CONNECTED.to_string())
        );
        assert!(host.calls().is_empty());
        assert!(host.state.lock().unwrap().registered_clients.is_empty());

        connect(&transport);
        let caps = transport.capabilities();
        assert_eq!(caps.connection, AgentConnection::Connected);
        assert!(caps.interrupt && caps.rename && caps.organize && caps.upload_attachments);
        assert!(caps.questions && caps.queue_control && caps.send_modes && caps.activity);
        assert!(caps.start_modes && caps.model_catalog);
        assert_eq!(
            host.state.lock().unwrap().registered_clients,
            vec!["Demo App".to_string()]
        );
    }

    #[test]
    fn a_host_that_serves_fewer_tools_unlocks_only_those() {
        let host = FakeMcpHost::start(&[TOOL_INTERRUPT, TOOL_PREPARE_UPLOAD]);
        let transport = transport(&host);
        connect(&transport);
        let caps = transport.capabilities();
        assert_eq!(caps.connection, AgentConnection::Connected);
        assert!(caps.interrupt);
        // Uploading needs both the slot tool and the send tool.
        assert!(!caps.upload_attachments);
        assert!(!caps.rename && !caps.organize && !caps.questions && !caps.queue_control);
        assert!(!caps.send_modes && !caps.activity && !caps.start_modes && !caps.model_catalog);
    }

    #[test]
    fn each_thread_action_calls_its_tool_with_the_thread_id() {
        let host = FakeMcpHost::start(ALL_TOOLS);
        host.on_call(|tool, args| {
            let action = args.str_field("action").unwrap_or("");
            Ok(match (tool, action) {
                (TOOL_PENDING_REQUEST, "list") => r#"{"requestIds":["req-1"]}"#.to_string(),
                (TOOL_PENDING_REQUEST, "read") => r#"{"requestId":"req-1","questions":[{"id":"color","header":"Color","question":"Which color?","options":[{"label":"Blue","description":"Calm"},{"label":"Red","description":"Loud"}],"multiSelect":false},{"id":"sizes","header":"Sizes","question":"Which sizes?","options":[{"label":"S","description":""},{"label":"L","description":""}],"multiSelect":true}]}"#.to_string(),
                (TOOL_QUEUE, "read") => r#"{"queuedRunId":"q-2","text":"a long one, in full","truncated":false}"#.to_string(),
                (TOOL_QUEUE, "list") => r#"{"items":[{"queuedRunId":"q-1","text":"then run the tests","truncated":false},{"queuedRunId":"q-2","text":"a long one","truncated":true}],"nextCursor":null}"#.to_string(),
                (TOOL_READ, _) if args.get("beforePosition").is_some() => r#"{"thread":{"threadId":"t-1","activeRunId":"run-9"},"items":[{"position":0,"itemId":"i-0","runId":"run-9","type":"user_message","status":"completed","title":null,"text":"Fix it."}],"nextPosition":0,"hasMore":true}"#.to_string(),
                (TOOL_READ, _) if args.str_field("view") == Some("activity") => r#"{"thread":{"threadId":"t-1","activeRunId":"run-9"},"items":[{"position":4,"itemId":"i-4","runId":"run-9","type":"tool_call","status":"completed","title":"Read src/main.rs","text":"42 lines","updatedAt":"2026-01-01T00:00:00Z"},{"position":5,"itemId":"i-5","runId":"run-9","type":"assistant_message","status":"completed","title":"","text":"Done."}],"nextPosition":5,"hasMore":false,"earlierPosition":4}"#.to_string(),
                (TOOL_READ, _) => r#"{"thread":{"threadId":"t-1","activeRunId":"run-9"},"items":[]}"#.to_string(),
                _ => r#"{"sequence":7}"#.to_string(),
            })
        });
        let transport = transport(&host);
        connect(&transport);

        transport.interrupt_thread("t-1").expect("interrupt");
        transport
            .rename_thread("t-1", Some("  Fix the Save button "))
            .expect("rename");
        transport.rename_thread("t-1", None).expect("regenerate");
        assert_eq!(
            transport.rename_thread("t-1", Some("  ")),
            Err("Type a title first.".to_string())
        );
        transport
            .organize_thread("t-1", AgentThreadAction::Archive)
            .expect("archive");
        transport
            .organize_thread("t-1", AgentThreadAction::Unarchive)
            .expect("unarchive");
        transport
            .organize_thread("t-1", AgentThreadAction::Settle)
            .expect("settle");
        transport
            .organize_thread("t-1", AgentThreadAction::Unsettle)
            .expect("unsettle");
        transport
            .organize_thread("t-1", AgentThreadAction::Pin)
            .expect("pin");
        transport
            .organize_thread("t-1", AgentThreadAction::Unpin)
            .expect("unpin");
        transport
            .organize_thread("t-1", AgentThreadAction::Unsnooze)
            .expect("unsnooze");
        transport
            .organize_thread("t-1", AgentThreadAction::MarkUnread)
            .expect("unread");

        let requests = transport.pending_requests("t-1").expect("requests");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].request_id, "req-1");
        assert_eq!(requests[0].questions.len(), 2);
        assert_eq!(requests[0].questions[0].question, "Which color?");
        assert_eq!(requests[0].questions[0].options[1].label, "Red");
        assert_eq!(requests[0].questions[0].options[0].description, "Calm");
        assert!(!requests[0].questions[0].multi_select);
        assert!(requests[0].questions[1].multi_select);
        transport
            .answer_request(
                "t-1",
                "req-1",
                &[
                    ("color".to_string(), vec!["Blue".to_string()]),
                    ("sizes".to_string(), vec!["S".to_string(), "L".to_string()]),
                ],
            )
            .expect("answer");

        let queue = transport.queued_messages("t-1").expect("queue");
        assert_eq!(queue.len(), 2);
        assert_eq!(queue[0].run_id, "q-1");
        assert_eq!(queue[0].text, "then run the tests");
        assert!(!queue[0].truncated && queue[1].truncated);
        assert_eq!(
            transport.queued_text("t-1", "q-2").expect("full text"),
            "a long one, in full"
        );
        transport
            .edit_queued("t-1", "q-2", "a shorter one")
            .expect("edit");
        transport
            .move_queued("t-1", "q-2", Some("q-1"))
            .expect("move up");
        transport
            .move_queued("t-1", "q-1", None)
            .expect("move to the end");
        transport.cancel_queued("t-1", "q-2").expect("cancel");
        transport.steer_with_queued("t-1", "q-1").expect("promote");
        let send = |mode, fresh_context| {
            transport.send_with_options(
                "t-1",
                "use the other file",
                AgentSendOptions {
                    mode,
                    fresh_context,
                },
            )
        };
        send(AgentSendMode::Steer, false).expect("steer");
        send(AgentSendMode::Restart, false).expect("restart");
        send(AgentSendMode::NextTurn, true).expect("fresh context");

        let page = transport
            .thread_activity("t-1", 500, None)
            .expect("activity");
        assert_eq!(page.earlier, Some(4), "there is more before position 4");
        let first = transport
            .thread_activity("t-1", 20, Some(4))
            .expect("earlier page");
        assert_eq!(first.items[0].position, 0);
        assert_eq!(
            first.earlier, None,
            "the page with the first entry ends the paging"
        );
        let activity = page.items;
        assert_eq!(activity.len(), 2);
        assert_eq!(activity[0].position, 4);
        assert_eq!(activity[0].kind, "tool_call");
        assert_eq!(activity[0].title.as_deref(), Some("Read src/main.rs"));
        assert_eq!(activity[0].run_id.as_deref(), Some("run-9"));
        assert_eq!(activity[1].title, None, "an empty title is no title");
        assert_eq!(activity[1].text, "Done.");

        assert_eq!(
            host.calls(),
            vec![
                call(TOOL_INTERRUPT, r#"{"threadId":"t-1"}"#),
                call(
                    TOOL_UPDATE,
                    r#"{"action":"rename","threadId":"t-1","title":"Fix the Save button"}"#
                ),
                call(
                    TOOL_UPDATE,
                    r#"{"action":"regenerate_title","threadId":"t-1"}"#
                ),
                call(TOOL_ORGANIZE, r#"{"action":"archive","threadId":"t-1"}"#),
                call(TOOL_ORGANIZE, r#"{"action":"unarchive","threadId":"t-1"}"#),
                call(TOOL_ORGANIZE, r#"{"action":"settle","threadId":"t-1"}"#),
                call(TOOL_ORGANIZE, r#"{"action":"unsettle","threadId":"t-1"}"#),
                call(TOOL_ORGANIZE, r#"{"action":"pin","threadId":"t-1"}"#),
                call(TOOL_ORGANIZE, r#"{"action":"unpin","threadId":"t-1"}"#),
                call(TOOL_ORGANIZE, r#"{"action":"unsnooze","threadId":"t-1"}"#),
                call(
                    TOOL_ORGANIZE,
                    r#"{"action":"mark_unread","threadId":"t-1"}"#
                ),
                call(
                    TOOL_PENDING_REQUEST,
                    r#"{"action":"list","threadId":"t-1"}"#
                ),
                call(
                    TOOL_PENDING_REQUEST,
                    r#"{"action":"read","threadId":"t-1","requestId":"req-1"}"#
                ),
                call(
                    TOOL_PENDING_REQUEST,
                    r#"{"action":"respond","threadId":"t-1","requestId":"req-1","answers":{"color":"Blue","sizes":["S","L"]}}"#
                ),
                call(TOOL_QUEUE, r#"{"action":"list","threadId":"t-1"}"#),
                call(
                    TOOL_QUEUE,
                    r#"{"action":"read","threadId":"t-1","queuedRunId":"q-2"}"#
                ),
                call(
                    TOOL_QUEUE,
                    r#"{"action":"edit","threadId":"t-1","queuedRunId":"q-2","text":"a shorter one"}"#
                ),
                call(
                    TOOL_QUEUE,
                    r#"{"action":"reorder","threadId":"t-1","queuedRunId":"q-2","beforeRunId":"q-1"}"#
                ),
                call(
                    TOOL_QUEUE,
                    r#"{"action":"reorder","threadId":"t-1","queuedRunId":"q-1","beforeRunId":null}"#
                ),
                call(
                    TOOL_QUEUE,
                    r#"{"action":"cancel","threadId":"t-1","queuedRunId":"q-2"}"#
                ),
                call(TOOL_READ, r#"{"threadId":"t-1","limit":1}"#),
                call(
                    TOOL_QUEUE,
                    r#"{"action":"promote_to_steer","threadId":"t-1","queuedRunId":"q-1","targetRunId":"run-9"}"#
                ),
                call(
                    TOOL_SEND,
                    r#"{"threadId":"t-1","message":"use the other file","mode":"steer"}"#
                ),
                call(
                    TOOL_SEND,
                    r#"{"threadId":"t-1","message":"use the other file","mode":"restart"}"#
                ),
                call(
                    TOOL_SEND,
                    r#"{"threadId":"t-1","message":"use the other file","mode":"queue","freshContext":true}"#
                ),
                call(
                    TOOL_READ,
                    r#"{"threadId":"t-1","view":"activity","limit":100,"maxCharsPerItem":600}"#
                ),
                call(
                    TOOL_READ,
                    r#"{"threadId":"t-1","view":"activity","limit":20,"maxCharsPerItem":600,"beforePosition":4}"#
                ),
            ]
        );
    }

    #[test]
    fn a_long_activity_entry_is_read_to_its_end() {
        let host = FakeMcpHost::start(ALL_TOOLS);
        let whole = "0123456789".repeat(5);
        let served = whole.clone();
        host.on_call(move |_, args| {
            // The host hands out 20 characters a read, whatever the client asks for.
            let offset = args.get("textOffset").and_then(JsonVal::as_f64).unwrap_or(0.0) as usize;
            let end = (offset + 20).min(served.len());
            let more = end < served.len();
            Ok(format!(
                r#"{{"items":[{{"position":7,"itemId":"i-7","type":"tool_call","text":"{}","textTruncated":{more}{}}}]}}"#,
                &served[offset..end],
                if more {
                    format!(r#","nextTextOffset":{end}"#)
                } else {
                    String::new()
                }
            ))
        });
        let transport = transport(&host);
        connect(&transport);

        let page = transport.thread_activity("t-1", 10, None).expect("page");
        assert_eq!(page.items[0].item_id.as_deref(), Some("i-7"));
        assert!(page.items[0].truncated);
        assert_eq!(page.items[0].text, "01234567890123456789");

        let before = host.calls().len();
        assert_eq!(transport.activity_item_text("t-1", "i-7"), Ok(whole));
        let calls = host.calls();
        assert_eq!(calls.len() - before, 3, "three pieces of 20");
        assert_eq!(
            calls[before + 1],
            call(
                TOOL_READ,
                r#"{"threadId":"t-1","view":"activity","itemId":"i-7","textOffset":20,"maxCharsPerItem":20000}"#
            )
        );
    }

    #[test]
    fn snoozing_names_the_time_the_thread_comes_back() {
        assert_eq!(iso8601_utc(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            iso8601_utc(UNIX_EPOCH + Duration::from_secs(951_782_400 + 3_723)),
            "2000-02-29T01:02:03.000Z",
            "a leap day"
        );
        assert_eq!(
            iso8601_utc(UNIX_EPOCH + Duration::from_secs(1_797_292_799)),
            "2026-12-14T23:59:59.000Z"
        );

        let host = FakeMcpHost::start(ALL_TOOLS);
        let transport = transport(&host);
        connect(&transport);
        let before = SystemTime::now();
        transport
            .organize_thread("t-1", AgentThreadAction::Snooze(Duration::from_secs(3_600)))
            .expect("snooze");
        let (tool, arguments) = host.calls().remove(0);
        assert_eq!(tool, TOOL_ORGANIZE);
        let arguments = parse_json(&arguments).unwrap();
        assert_eq!(arguments.str_field("action"), Some("snooze"));
        let until = arguments.str_field("snoozedUntil").expect("a time");
        let earliest = iso8601_utc(before + Duration::from_secs(3_600));
        let latest = iso8601_utc(SystemTime::now() + Duration::from_secs(3_600));
        assert!(
            earliest.as_str() <= until && until <= latest.as_str(),
            "{until} is an hour from now"
        );
    }

    #[test]
    fn the_model_catalog_lists_enabled_providers_with_their_options() {
        let host = FakeMcpHost::start(ALL_TOOLS);
        host.on_call(|_, _| {
            Ok(r#"{"providers":[{"providerInstanceId":"claudeAgent","displayName":"Claude","models":[{"id":"model-a","label":"Model A","options":[{"id":"effort","values":["low","high"],"default":"low"},{"id":"fastMode","values":[false,true]}],"favorite":true},{"id":"model-b"}],"constraints":[]},{"providerInstanceId":"off","displayName":"Off","models":[{"id":"default"}],"constraints":["Provider instance is disabled."]},{"providerInstanceId":"empty","displayName":"Empty","models":[],"constraints":[]}]}"#.to_string())
        });
        let transport = transport(&host);
        connect(&transport);
        let catalog = transport.model_catalog().expect("catalog");
        assert_eq!(
            catalog,
            vec![
                AgentModelOffer {
                    provider: "claudeAgent".to_string(),
                    provider_label: "Claude".to_string(),
                    model: "model-a".to_string(),
                    label: Some("Model A".to_string()),
                    options: vec![
                        AgentModelOption {
                            id: "effort".to_string(),
                            values: vec!["low".to_string(), "high".to_string()],
                            default: Some("low".to_string()),
                        },
                        AgentModelOption {
                            id: "fastMode".to_string(),
                            values: vec!["false".to_string(), "true".to_string()],
                            default: None,
                        },
                    ],
                },
                AgentModelOffer {
                    provider: "claudeAgent".to_string(),
                    provider_label: "Claude".to_string(),
                    model: "model-b".to_string(),
                    label: None,
                    options: Vec::new(),
                },
            ]
        );
        assert_eq!(host.calls(), vec![call(TOOL_CATALOG, "{}")]);
    }

    #[test]
    fn steering_with_a_queued_message_needs_a_run_in_progress() {
        let host = FakeMcpHost::start(ALL_TOOLS);
        host.on_call(|_, _| Ok(r#"{"thread":{"threadId":"t-1","activeRunId":null}}"#.to_string()));
        let transport = transport(&host);
        connect(&transport);
        assert_eq!(
            transport.steer_with_queued("t-1", "q-1"),
            Err("No run is in progress, so there is nothing to steer.".to_string())
        );
        assert_eq!(host.calls().len(), 1, "nothing was promoted");
    }

    #[test]
    fn a_tool_error_reaches_the_caller_as_its_message() {
        let host = FakeMcpHost::start(ALL_TOOLS);
        host.on_call(|_, _| Err(r#"{"message":"That thread is archived."}"#.to_string()));
        let transport = transport(&host);
        connect(&transport);
        assert_eq!(
            transport.interrupt_thread("t-1"),
            Err("That thread is archived.".to_string())
        );
        assert_eq!(
            transport.capabilities().connection,
            AgentConnection::Connected,
            "a failed call keeps the connection"
        );
    }

    #[test]
    fn a_restarted_host_is_reached_again_without_reconnecting() {
        let host = FakeMcpHost::start(ALL_TOOLS);
        let transport = transport(&host);
        connect(&transport);
        // The host forgets its sessions; the token is still good.
        host.state.lock().unwrap().session += 1;
        assert_eq!(transport.interrupt_thread("t-1"), Ok(()));
        assert_eq!(transport.interrupt_thread("t-2"), Ok(()));
        let state = host.state.lock().unwrap();
        assert_eq!(state.calls.len(), 2, "each stop reached the host once");
        assert_eq!(state.registered_clients.len(), 1, "no second approval");
        drop(state);
        assert_eq!(
            transport.capabilities().connection,
            AgentConnection::Connected
        );
    }

    #[test]
    fn files_are_uploaded_byte_for_byte_and_sent_as_attachments() {
        let host = FakeMcpHost::start(ALL_TOOLS);
        let upload_origin = host.origin.origin();
        let mut slot = 0;
        host.on_call(move |tool, _| {
            Ok(match tool {
                TOOL_PREPARE_UPLOAD => {
                    slot += 1;
                    format!(
                        r#"{{"attachmentId":"pending-{slot}","relativeUrl":"/upload/pending-{slot}","uploadUrl":"{upload_origin}/upload/pending-{slot}"}}"#
                    )
                }
                _ => r#"{"sequence":3}"#.to_string(),
            })
        });
        let transport = transport(&host);
        connect(&transport);

        let dir = temp_dir("upload");
        let image = dir.join("shot.PNG");
        let notes = dir.join("notes.md");
        let image_bytes: Vec<u8> = (0..=255u8).cycle().take(70_000).collect();
        fs::write(&image, &image_bytes).unwrap();
        fs::write(&notes, "# Notes\n").unwrap();

        transport
            .send_attachments("t-1", "See both files.", &[image.clone(), notes.clone()])
            .expect("send");

        let uploads = host.state.lock().unwrap().uploads.clone();
        assert_eq!(uploads.len(), 2);
        assert_eq!(uploads[0].0, "pending-1");
        assert!(uploads[0].1 == image_bytes, "the image arrives unchanged");
        assert_eq!(uploads[1], ("pending-2".to_string(), b"# Notes\n".to_vec()));
        assert_eq!(
            host.calls(),
            vec![
                call(
                    TOOL_PREPARE_UPLOAD,
                    r#"{"upload":{"type":"image","name":"shot.PNG","mimeType":"image/png","sizeBytes":70000}}"#
                ),
                call(
                    TOOL_PREPARE_UPLOAD,
                    r#"{"upload":{"type":"file","name":"notes.md","mimeType":"text/markdown","sizeBytes":8}}"#
                ),
                call(
                    TOOL_SEND_ATTACHMENTS,
                    r#"{"threadId":"t-1","message":"See both files.","attachments":[{"type":"image","id":"pending-1","name":"shot.PNG","mimeType":"image/png","sizeBytes":70000},{"type":"file","id":"pending-2","name":"notes.md","mimeType":"text/markdown","sizeBytes":8}]}"#
                ),
            ]
        );

        // Limits are checked before anything is sent.
        let empty = dir.join("empty.txt");
        fs::write(&empty, "").unwrap();
        let err = transport
            .send_attachments("t-1", "x", &[empty])
            .expect_err("empty file");
        assert!(err.contains("empty.txt is 0 bytes"), "{err}");
        let many: Vec<PathBuf> = (0..9).map(|_| notes.clone()).collect();
        let err = transport
            .send_attachments("t-1", "x", &many)
            .expect_err("too many");
        assert!(err.contains("at most 8 attachments"), "{err}");
        let err = transport
            .send_attachments("t-1", "x", &[dir.join("missing.png")])
            .expect_err("missing file");
        assert!(err.starts_with("Can't read "), "{err}");
        assert_eq!(
            host.calls().len(),
            3,
            "no call was made for the refused sends"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn uploads_are_discarded_when_the_message_is_refused() {
        let host = FakeMcpHost::start(ALL_TOOLS);
        let mut slot = 0;
        host.on_call(move |tool, _| match tool {
            TOOL_PREPARE_UPLOAD => {
                slot += 1;
                Ok(format!(
                    r#"{{"attachmentId":"pending-{slot}","relativeUrl":"/upload/pending-{slot}"}}"#
                ))
            }
            TOOL_SEND_ATTACHMENTS => Err(r#"{"message":"That thread is archived."}"#.to_string()),
            _ => Ok("{}".to_string()),
        });
        let transport = transport(&host);
        connect(&transport);
        let dir = temp_dir("discard");
        let (first, second) = (dir.join("a.txt"), dir.join("b.txt"));
        fs::write(&first, "a").unwrap();
        fs::write(&second, "b").unwrap();

        assert_eq!(
            transport.send_attachments("t-1", "Both.", &[first.clone(), second]),
            Err("That thread is archived.".to_string())
        );
        let discarded = |host: &FakeMcpHost| -> Vec<String> {
            host.calls()
                .into_iter()
                .filter(|(tool, _)| tool == TOOL_DISCARD_UPLOAD)
                .map(|(_, args)| args)
                .collect()
        };
        assert_eq!(
            discarded(&host),
            vec![
                r#"{"attachmentId":"pending-1"}"#.to_string(),
                r#"{"attachmentId":"pending-2"}"#.to_string(),
            ]
        );

        // A file that can't be read stops the message; the one already uploaded is dropped.
        let err = transport
            .send_attachments("t-1", "Both.", &[first, dir.join("missing.txt")])
            .expect_err("missing file");
        assert!(err.starts_with("Can't read "), "{err}");
        assert_eq!(
            discarded(&host).last().unwrap(),
            r#"{"attachmentId":"pending-3"}"#
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn a_launch_without_a_model_uses_the_projects_latest_one() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("launch-model");
        let root = dir.display().to_string();
        // A `t3` that lists one thread, the way `t3 thread list --json` does.
        let cli = dir.join("t3");
        fs::write(
            &cli,
            "#!/bin/sh\necho '[{\"threadId\":\"t-0\",\"providerInstanceId\":\"codex\",\"model\":\"model-b\",\"createdBy\":\"user\"}]'\n",
        )
        .unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();

        let serve = |host: &FakeMcpHost| {
            let root = root.clone();
            host.on_call(move |tool, args| match tool {
                TOOL_PROJECT_LIST => Ok(format!(
                    r#"{{"projects":[{{"id":"p-1","title":"Root","workspaceRoot":"{root}"}}],"nextCursor":null}}"#
                )),
                TOOL_LAUNCH if args.get("modelSelection").is_none() => Err(
                    r#"{"message":"Pass modelSelection: the project has no default model."}"#
                        .to_string(),
                ),
                TOOL_LAUNCH => Ok(r#"{"threadId":"t-new"}"#.to_string()),
                _ => Ok("{}".to_string()),
            });
        };
        let request = AgentStartRequest {
            project_dir: dir.clone(),
            title: "Plan it".to_string(),
            message: "Plan the change.".to_string(),
            interaction_mode: Some("plan".to_string()),
            ..Default::default()
        };

        let host = FakeMcpHost::start(ALL_TOOLS);
        serve(&host);
        let with_cli = T3CodeTransport::new(&cli)
            .with_t3_home(None)
            .with_origin(host.origin.origin())
            .with_timeout(Duration::from_secs(5));
        connect(&with_cli);
        assert_eq!(
            with_cli.start_thread(&request).map(|r| r.thread_id),
            Ok("t-new".to_string())
        );
        let launches: Vec<String> = host
            .calls()
            .into_iter()
            .filter(|(tool, _)| tool == TOOL_LAUNCH)
            .map(|(_, args)| args)
            .collect();
        assert_eq!(launches.len(), 2, "one refused, one with the model");
        assert!(
            launches[1].contains(r#""modelSelection":{"instanceId":"codex","model":"model-b""#),
            "{}",
            launches[1]
        );

        // No thread to learn a model from: the error says what to do.
        let host = FakeMcpHost::start(ALL_TOOLS);
        serve(&host);
        let without_cli = transport(&host);
        connect(&without_cli);
        let err = without_cli.start_thread(&request).expect_err("no model");
        assert!(
            err.ends_with(
                "Pick a model in Settings, or set a default model for this project in T3 Code."
            ),
            "{err}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_thread_with_files_or_modes_starts_through_the_launch_tool() {
        let dir = temp_dir("launch");
        let repo = dir.join("repo");
        let nested = repo.join("crates").join("app");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(dir.join("other")).unwrap();
        let shot = dir.join("shot.png");
        fs::write(&shot, b"\x89PNG").unwrap();

        let host = FakeMcpHost::start(ALL_TOOLS);
        let upload_origin = host.origin.origin();
        let (root, repo_s, nested_s, other_s) = (
            dir.display().to_string(),
            repo.display().to_string(),
            nested.display().to_string(),
            dir.join("other").display().to_string(),
        );
        host.on_call(move |tool, args| {
            Ok(match tool {
                // Two pages: the deepest live project that holds the folder wins.
                TOOL_PROJECT_LIST if args.get("cursor").is_none() => format!(
                    r#"{{"projects":[{{"id":"p-root","title":"Root","workspaceRoot":"{root}","archivedAt":null,"deletedAt":null}},{{"id":"p-other","title":"Other","workspaceRoot":"{other_s}","archivedAt":null,"deletedAt":null}}],"nextCursor":2}}"#
                ),
                TOOL_PROJECT_LIST => format!(
                    r#"{{"projects":[{{"id":"p-repo","title":"Repo","workspaceRoot":"{repo_s}","archivedAt":null,"deletedAt":null}},{{"id":"p-gone","title":"Gone","workspaceRoot":"{nested_s}","archivedAt":"2026-01-01T00:00:00Z","deletedAt":null}}],"nextCursor":null}}"#
                ),
                TOOL_PREPARE_UPLOAD => format!(
                    r#"{{"attachmentId":"pending-1","uploadUrl":"{upload_origin}/upload/pending-1"}}"#
                ),
                TOOL_LAUNCH => r#"{"threadId":"t-new","projectId":"p-repo","runId":"run-1"}"#.to_string(),
                _ => "{}".to_string(),
            })
        });
        let transport = transport(&host);

        let request = AgentStartRequest {
            project_dir: nested.clone(),
            title: "Fix Save".to_string(),
            message: "Fix the Save button.".to_string(),
            model: Some(
                AgentModelSelection::new("claudeAgent", "m-1").with_options(vec![
                    ("effort".to_string(), "high".to_string()),
                    ("fastMode".to_string(), "true".to_string()),
                ]),
            ),
            worktree: Some(AgentWorktreeRequest {
                base: "main".to_string(),
                branch: Some(" fix/save ".to_string()),
            }),
            generate_title: true,
            attachments: vec![shot.clone()],
            runtime_mode: Some("auto-accept-edits".to_string()),
            interaction_mode: Some("plan".to_string()),
        };
        assert_eq!(
            transport.start_thread(&request).map(|r| r.thread_id),
            Err(
                "Attachments and modes need the T3 Code connection. Connect in Settings."
                    .to_string()
            )
        );

        connect(&transport);
        let started = transport.start_thread(&request).expect("launch");
        assert_eq!(started.thread_id, "t-new");
        assert_eq!(
            host.state.lock().unwrap().uploads,
            vec![("pending-1".to_string(), b"\x89PNG".to_vec())]
        );
        assert_eq!(
            host.calls(),
            vec![
                call(TOOL_PROJECT_LIST, r#"{"limit":100}"#),
                call(TOOL_PROJECT_LIST, r#"{"limit":100,"cursor":2}"#),
                call(
                    TOOL_PREPARE_UPLOAD,
                    r#"{"upload":{"type":"image","name":"shot.png","mimeType":"image/png","sizeBytes":4}}"#
                ),
                call(
                    TOOL_LAUNCH,
                    r#"{"projectId":"p-repo","title":"Fix Save","message":"Fix the Save button.","generateTitle":true,"modelSelection":{"instanceId":"claudeAgent","model":"m-1","options":{"effort":"high","fastMode":true}},"runtimeMode":"auto-accept-edits","interactionMode":"plan","workspaceStrategy":{"type":"worktree","baseRef":"main","startFromOrigin":false,"branch":"fix/save"},"attachments":[{"type":"image","id":"pending-1","name":"shot.png","mimeType":"image/png","sizeBytes":4}]}"#
                ),
            ]
        );

        let elsewhere = AgentStartRequest {
            project_dir: std::env::temp_dir().join("gedk-no-such-project"),
            message: "hi".to_string(),
            runtime_mode: Some("auto".to_string()),
            ..Default::default()
        };
        let err = transport.start_thread(&elsewhere).expect_err("no project");
        assert!(err.contains("No T3 Code project holds"), "{err}");
        assert!(err.contains("t3 project add"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_token_stays_in_memory_unless_a_credential_file_is_named() {
        let host = FakeMcpHost::start(ALL_TOOLS);
        let dir = temp_dir("credential");
        let file = dir.join("nested").join("t3-connection.json");

        let in_memory = transport(&host);
        connect(&in_memory);
        assert!(!file.exists());
        assert!(
            !format!("{in_memory:?}").contains(FAKE_TOKEN),
            "the token is not printed with the transport"
        );
        // A second transport knows nothing of the first one's session.
        assert_eq!(
            transport(&host).capabilities().connection,
            AgentConnection::Disconnected
        );

        let saving = transport(&host).with_credential_file(&file);
        connect(&saving);
        let saved = fs::read_to_string(&file).expect("credential file");
        assert!(saved.contains(FAKE_TOKEN));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "only the user can read the credential");
        }

        // The next run of the app is connected without asking again.
        let next_run = transport(&host).with_credential_file(&file);
        assert_eq!(
            next_run.capabilities().connection,
            AgentConnection::Connected
        );
        next_run
            .interrupt_thread("t-1")
            .expect("restored session works");
        assert_eq!(
            host.state.lock().unwrap().registered_clients.len(),
            2,
            "restoring registers no new client"
        );

        // Disconnecting revokes the token at the host and deletes the file.
        next_run.disconnect().expect("disconnect");
        assert!(!file.exists());
        assert!(!host.state.lock().unwrap().token_valid);
        assert_eq!(
            next_run.capabilities().connection,
            AgentConnection::Disconnected
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_revoked_token_drops_the_connection_and_its_file() {
        let host = FakeMcpHost::start(ALL_TOOLS);
        let dir = temp_dir("revoked");
        let file = dir.join("t3-connection.json");
        let transport = transport(&host).with_credential_file(&file);
        connect(&transport);
        assert!(file.exists());

        // The user revokes the client in T3 Code.
        host.state.lock().unwrap().token_valid = false;
        assert_eq!(
            transport.interrupt_thread("t-1"),
            Err(CONNECTION_LOST.to_string())
        );
        assert!(!file.exists(), "a refused credential is not kept");
        let caps = transport.capabilities();
        assert_eq!(caps.connection, AgentConnection::Disconnected);
        assert!(!caps.interrupt && !caps.rename);

        // A stale file from an earlier run is dropped the same way.
        fs::write(
            &file,
            format!(
                r#"{{"mcp":"{}","token":"{FAKE_TOKEN}","clientId":"client-1"}}"#,
                host.origin.with_path("/mcp")
            ),
        )
        .unwrap();
        let next_run =
            super::super::transport::T3CodeTransport::new("/nonexistent/gedk-test-t3")
                .with_t3_home(None)
                .with_origin(host.origin.origin())
                .with_credential_file(&file);
        assert_eq!(
            next_run.capabilities().connection,
            AgentConnection::Disconnected
        );
        assert!(!file.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn connecting_can_be_cancelled_or_declined() {
        let host = FakeMcpHost::start(ALL_TOOLS);
        let transport = transport(&host);
        assert_eq!(
            transport.finish_connect(),
            Err("Start connecting first.".to_string())
        );

        transport.begin_connect().expect("begin");
        let waiting = {
            let transport = transport.clone();
            std::thread::spawn(move || transport.finish_connect())
        };
        std::thread::sleep(Duration::from_millis(150));
        transport.cancel_connect();
        assert_eq!(
            waiting.join().unwrap(),
            Err("Connecting was cancelled.".to_string())
        );
        assert_eq!(
            transport.capabilities().connection,
            AgentConnection::Disconnected
        );

        host.state.lock().unwrap().deny = true;
        let url = transport.begin_connect().expect("begin again");
        let browser = std::thread::spawn(move || approve_in_browser(&url));
        let err = transport.finish_connect().expect_err("declined");
        browser.join().unwrap();
        assert!(err.starts_with("The connection was not approved"), "{err}");

        // Declining once does not stop a later approval.
        host.state.lock().unwrap().deny = false;
        connect(&transport);
        assert_eq!(
            transport.capabilities().connection,
            AgentConnection::Connected
        );
    }

    #[test]
    fn the_server_address_comes_from_the_setting_then_the_running_server() {
        let dir = temp_dir("origin");
        let home = dir.join("t3");
        fs::create_dir_all(home.join("userdata")).unwrap();
        let base = T3CodeTransport::new("/nonexistent/gedk-test-t3");
        let mut unset = base.clone().with_t3_home(Some(home.clone()));
        unset.origin = None;

        assert_eq!(
            unset.server_origin().unwrap().to_string(),
            "http://127.0.0.1:3773/",
            "the default port when nothing is recorded"
        );
        fs::write(
            home.join("userdata").join("server-runtime.json"),
            r#"{"origin":"http://127.0.0.1:4111","port":4111}"#,
        )
        .unwrap();
        assert_eq!(
            unset.server_origin().unwrap().to_string(),
            "http://127.0.0.1:4111/"
        );
        assert_eq!(
            unset
                .clone()
                .with_origin("http://localhost:5222")
                .server_origin()
                .unwrap()
                .to_string(),
            "http://localhost:5222/"
        );
        // Tokens never travel in the clear to another machine.
        assert!(
            unset
                .clone()
                .with_origin("http://example.com:3773")
                .server_origin()
                .is_err()
        );
        assert!(
            unset
                .with_origin("https://127.0.0.1:3773")
                .server_origin()
                .is_err()
        );

        let offline = base.with_t3_home(None).with_origin("http://127.0.0.1:9");
        let err = offline.begin_connect().expect_err("nothing listens there");
        assert!(err.ends_with("Is T3 Code running?"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Checks every connected feature against the running T3 Code server. It starts a real
    /// thread and several short agent runs, and a person approves the connection once in
    /// T3 Code. Run it by hand:
    ///
    /// ```sh
    /// LIVE_T3_PROJECT=<dir> LIVE_T3_CREDENTIAL=<file> \
    ///   cargo test -p gedk --lib live_t3_connection_round_trip -- --ignored --nocapture
    /// ```
    ///
    /// `LIVE_T3_CREDENTIAL` keeps the token between runs; `LIVE_T3_DISCONNECT=1` revokes it at
    /// the end. `LIVE_T3_APPROVAL_URL_FILE` receives the approval link.
    #[test]
    #[ignore = "connects to the running T3 Code server; a person approves it in the browser"]
    fn live_t3_connection_round_trip() {
        use crate::fix_here::transport::{AgentThreadSnapshot, FixHereMessageRole};
        use std::time::Instant;

        let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let project = PathBuf::from(env("LIVE_T3_PROJECT").unwrap_or_else(|| ".".to_string()));
        let mut transport = T3CodeTransport::default()
            .with_client_name("gedk Fix Right Here (live check)")
            .with_connect_timeout(Duration::from_secs(
                env("LIVE_T3_APPROVAL_SECS")
                    .and_then(|secs| secs.parse().ok())
                    .unwrap_or(300),
            ));
        if let Some(file) = env("LIVE_T3_CREDENTIAL") {
            transport = transport.with_credential_file(file);
        }
        if transport.capabilities().connection != AgentConnection::Connected {
            let url = transport.begin_connect().expect("begin");
            println!("APPROVE: {url}");
            if let Some(file) = env("LIVE_T3_APPROVAL_URL_FILE") {
                fs::write(file, &url).expect("approval link file");
            }
            transport.finish_connect().expect("approved");
        }
        let mut tools = transport.mcp_tools().expect("connected");
        tools.sort();
        println!("ok: connected; tools: {}", tools.join(", "));
        let caps = transport.capabilities();
        println!("ok: {caps:?}");
        assert_eq!(caps.connection, AgentConnection::Connected);

        if caps.model_catalog {
            let catalog = transport.model_catalog().expect("catalog");
            assert!(!catalog.is_empty());
            println!("ok: catalog lists {} models", catalog.len());
        }

        let poll = |thread_id: &str| transport.poll_thread(thread_id).expect("poll");
        let working = |snap: &AgentThreadSnapshot| {
            matches!(snap.status.as_str(), "starting" | "running" | "queued")
        };
        let replies = |snap: &AgentThreadSnapshot| {
            snap.messages
                .iter()
                .filter(|m| m.role == FixHereMessageRole::Agent)
                .count()
        };
        let last_reply = |snap: &AgentThreadSnapshot| {
            snap.messages
                .iter()
                .rev()
                .find(|m| m.role == FixHereMessageRole::Agent)
                .map(|m| m.text.to_lowercase())
                .unwrap_or_default()
        };
        let wait_for =
            |thread_id: &str, what: &str, done: &dyn Fn(&AgentThreadSnapshot) -> bool| {
                let deadline = Instant::now() + Duration::from_secs(240);
                loop {
                    let snap = poll(thread_id);
                    if done(&snap) {
                        return snap;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "still waiting for {what}: status {}",
                        snap.status
                    );
                    std::thread::sleep(Duration::from_secs(2));
                }
            };
        let settle = |thread_id: &str, more_than: usize| {
            wait_for(thread_id, "the run to end", &|snap| {
                !working(snap) && !snap.waiting_for_input && replies(snap) > more_than
            })
        };

        // Start with an uploaded file and explicit modes.
        let dir = temp_dir("live");
        let note = dir.join("note.txt");
        fs::write(&note, "The secret word is marzipan.\n").unwrap();
        let started = transport
            .start_thread(&AgentStartRequest {
                project_dir: project.clone(),
                title: "gedk connection check".to_string(),
                message: "Reply with only the secret word from the attached file.".to_string(),
                attachments: vec![note.clone()],
                runtime_mode: Some("full-access".to_string()),
                interaction_mode: Some("default".to_string()),
                ..Default::default()
            })
            .expect("launch");
        let thread = started.thread_id.as_str();
        println!("ok: launched {thread}");
        let snap = settle(thread, 0);
        assert!(
            last_reply(&snap).contains("marzipan"),
            "{:?}",
            snap.messages
        );
        assert_eq!(snap.runtime_mode.as_deref(), Some("full-access"));
        println!(
            "ok: the uploaded file was read; modes {:?} / {:?}",
            snap.runtime_mode, snap.interaction_mode
        );

        // Title and organizing.
        transport
            .rename_thread(thread, Some("gedk connection check (renamed)"))
            .expect("rename");
        assert_eq!(
            poll(thread).title.as_deref(),
            Some("gedk connection check (renamed)")
        );
        println!("ok: renamed");
        let organize = |action| transport.organize_thread(thread, action).expect("organize");
        organize(AgentThreadAction::Pin);
        assert!(poll(thread).pinned);
        organize(AgentThreadAction::Unpin);
        assert!(!poll(thread).pinned);
        organize(AgentThreadAction::Settle);
        assert!(poll(thread).settled);
        organize(AgentThreadAction::Unsettle);
        assert!(!poll(thread).settled);
        organize(AgentThreadAction::Snooze(Duration::from_secs(3_600)));
        let snoozed = poll(thread);
        assert!(snoozed.snoozed && snoozed.snoozed_until.is_some());
        organize(AgentThreadAction::Unsnooze);
        assert!(!poll(thread).snoozed);
        organize(AgentThreadAction::MarkUnread);
        println!(
            "ok: pin, settle, snooze until {:?}, mark unread",
            snoozed.snoozed_until
        );

        // Activity log, with paging.
        let page = transport
            .thread_activity(thread, 2, None)
            .expect("activity");
        assert!(!page.items.is_empty());
        let kinds: Vec<&str> = page.items.iter().map(|i| i.kind.as_str()).collect();
        println!("ok: activity page {kinds:?}, earlier {:?}", page.earlier);
        let before = page
            .earlier
            .expect("a thread with a run has more than 2 entries");
        let earlier = transport
            .thread_activity(thread, 2, Some(before))
            .expect("earlier page");
        assert!(!earlier.items.is_empty());
        assert!(
            earlier
                .items
                .iter()
                .all(|i| i.position < page.items[0].position)
        );
        println!("ok: the page before it has {} entries", earlier.items.len());
        let mut oldest = earlier;
        for _ in 0..200 {
            let Some(before) = oldest.earlier else { break };
            oldest = transport
                .thread_activity(thread, 100, Some(before))
                .expect("older page");
        }
        assert_eq!(oldest.earlier, None, "paging back ends at the first entry");
        assert_eq!(oldest.items[0].position, 0);
        println!("ok: paged back to the first entry");
        // One entry read whole, by its id.
        let entry = page
            .items
            .iter()
            .find(|i| i.item_id.is_some() && !i.text.is_empty())
            .expect("an entry with an id and text");
        let whole = transport
            .activity_item_text(thread, entry.item_id.as_deref().unwrap())
            .expect("whole entry");
        assert!(
            whole.starts_with(entry.text.trim_end_matches('…')),
            "the whole text continues the page's text"
        );
        println!("ok: read a whole entry of {} characters", whole.len());

        // A question answered by its choice.
        let before = replies(&poll(thread));
        transport
            .send_message(
                thread,
                "Use your AskUserQuestion tool to ask me one question: which color, with the \
                 options Blue and Red. Then reply with only the option I picked.",
            )
            .expect("send");
        let deadline = Instant::now() + Duration::from_secs(180);
        let request = loop {
            if let Some(request) = transport.pending_requests(thread).expect("requests").pop() {
                break request;
            }
            assert!(Instant::now() < deadline, "no question arrived");
            std::thread::sleep(Duration::from_secs(2));
        };
        let question = &request.questions[0];
        let pick = question.options[0].label.clone();
        println!(
            "ok: question {:?} with {} options",
            question.question,
            question.options.len()
        );
        transport
            .answer_request(
                thread,
                &request.request_id,
                &[(question.id.clone(), vec![pick.clone()])],
            )
            .expect("answer");
        let snap = settle(thread, before);
        assert!(
            last_reply(&snap).contains(&pick.to_lowercase()),
            "{:?}",
            snap.messages.last()
        );
        println!("ok: answered {pick}");

        // The queue behind a long run: read, edit, reorder, cancel, steer, then stop.
        let long_run = "Run the shell command `sleep 60`, then reply with the word done.";
        transport.send_message(thread, long_run).expect("send");
        wait_for(thread, "the run to start", &|snap| snap.status == "running");
        transport
            .send_message(thread, "Reply with only the word queued-one.")
            .expect("queue one");
        transport
            .send_message(thread, "Reply with only the word queued-two.")
            .expect("queue two");
        let queue = transport.queued_messages(thread).expect("queue");
        assert_eq!(queue.len(), 2, "{queue:?}");
        let (one, two) = (queue[0].run_id.clone(), queue[1].run_id.clone());
        assert!(
            transport
                .queued_text(thread, &one)
                .expect("text")
                .contains("queued-one")
        );
        transport
            .edit_queued(thread, &one, "Reply with only the word edited-one.")
            .expect("edit");
        transport
            .move_queued(thread, &two, Some(&one))
            .expect("move up");
        let queue = transport.queued_messages(thread).expect("queue");
        assert_eq!(queue[0].run_id, two, "{queue:?}");
        assert!(queue[1].text.contains("edited-one"), "{queue:?}");
        transport
            .move_queued(thread, &two, None)
            .expect("move to the end");
        assert_eq!(
            transport.queued_messages(thread).expect("queue")[1].run_id,
            two
        );
        transport.cancel_queued(thread, &two).expect("cancel");
        println!("ok: queue read, edited, reordered, cancelled");
        transport
            .steer_with_queued(thread, &one)
            .expect("steer with queued");
        assert!(transport.queued_messages(thread).expect("queue").is_empty());
        transport
            .send_with_options(
                thread,
                "Also include the word steered in your reply.",
                AgentSendOptions {
                    mode: AgentSendMode::Steer,
                    fresh_context: false,
                },
            )
            .expect("steer");
        println!("ok: steered with a queued message and with a new one");
        transport.interrupt_thread(thread).expect("interrupt");
        let stopped = wait_for(thread, "the run to stop", &|snap| !working(snap));
        println!("ok: stopped; status {}", stopped.status);

        // Restart a run in progress, then a fresh context.
        transport.send_message(thread, long_run).expect("send");
        wait_for(thread, "the run to start", &|snap| snap.status == "running");
        let before = replies(&poll(thread));
        transport
            .send_with_options(
                thread,
                "Reply with only the word restarted.",
                AgentSendOptions {
                    mode: AgentSendMode::Restart,
                    fresh_context: false,
                },
            )
            .expect("restart");
        let snap = wait_for(thread, "the restarted run to end", &|snap| {
            !working(snap) && replies(snap) > before && last_reply(snap).contains("restarted")
        });
        println!("ok: restarted; status {}", snap.status);
        let before = replies(&snap);
        transport
            .send_with_options(
                thread,
                "Reply with only the word fresh.",
                AgentSendOptions {
                    mode: AgentSendMode::NextTurn,
                    fresh_context: true,
                },
            )
            .expect("fresh context");
        let snap = settle(thread, before);
        assert!(
            last_reply(&snap).contains("fresh"),
            "{:?}",
            snap.messages.last()
        );
        println!("ok: fresh context");

        organize(AgentThreadAction::Archive);
        assert!(poll(thread).archived);
        println!("ok: archived {thread}");

        if env("LIVE_T3_DISCONNECT").is_some() {
            transport.disconnect().expect("disconnect");
            assert_eq!(
                transport.capabilities().connection,
                AgentConnection::Disconnected
            );
            assert_eq!(
                transport.rename_thread(thread, Some("x")),
                Err(NOT_CONNECTED.to_string())
            );
            println!("ok: disconnected and revoked");
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
