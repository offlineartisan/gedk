//! Permission approvals and mode changes for [`T3CodeTransport`], over a T3 Code client session.
//!
//! T3 Code's MCP endpoint takes neither: an approval and the permission or plan mode of a
//! running thread are commands of a signed-in client, sent on the socket T3 Code's own app
//! uses. When the user allows it in the popup, the transport asks the `t3` command for such a
//! session (`t3 auth session issue`, two scopes, a set lifetime), keeps its token in memory
//! only, and revokes it when the user turns the feature off or the transport goes away. Like
//! the MCP client, it speaks plain `http://` and `ws://` to this machine only.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{MutexGuard, PoisonError};
use std::time::Instant;

use super::json::{JsonVal, parse_json};
use super::mcp::{http_request, percent_encode, random_bytes};
use super::transport::{AgentApprovalOption, AgentApprovalRequest, T3CodeTransport};
use super::ws::{WebSocket, WsError};

/// What the session may do: read threads and send commands to them. Nothing else of T3 Code.
const SCOPES: [&str; 2] = ["orchestration:read", "orchestration:operate"];
/// The client protocol version this module speaks.
const PROTOCOL: &str = "2";
const NOT_ALLOWED: &str = "Allow approvals in Settings first.";
const SESSION_ENDED: &str =
    "T3 Code ended the session for approvals. Allow them in Settings again.";
const PROTOCOL_MISMATCH: &str =
    "This T3 Code speaks another client protocol than this app. Answer in T3 Code instead.";

/// A client session the `t3` command issued.
struct OperatorSession {
    id: String,
    token: String,
    expires_at: Option<String>,
    /// How to reach the `t3` command that revokes the session.
    binary: PathBuf,
    t3_home: Option<PathBuf>,
}

impl OperatorSession {
    fn revoke_command(&self) -> Command {
        let mut cmd = Command::new(&self.binary);
        cmd.args(["auth", "session", "revoke"]);
        if let Some(home) = &self.t3_home {
            cmd.arg("--base-dir").arg(home).env("T3CODE_HOME", home);
        }
        cmd.arg(&self.id)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd
    }
}

/// The transport's client session, when the user allowed one.
#[derive(Default)]
pub(super) struct OperatorLink {
    session: Option<OperatorSession>,
}

impl std::fmt::Debug for OperatorLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the token.
        f.debug_struct("OperatorLink")
            .field("open", &self.session.is_some())
            .finish()
    }
}

impl Drop for OperatorLink {
    fn drop(&mut self) {
        // The last copy of the transport is going away: end the session rather than leave it
        // valid until it expires. Not waited for, so closing the app is not held up.
        if let Some(session) = self.session.take() {
            let _ = session.revoke_command().spawn();
        }
    }
}

fn s(text: impl Into<String>) -> JsonVal {
    JsonVal::string(text)
}

/// A fresh id for one command. The host treats it as an idempotency key.
fn command_id() -> String {
    let bytes = random_bytes(16);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// What the host calls each kind of permission, in the popup's words.
fn kind_title(kind: &str) -> &'static str {
    match kind {
        "command" => "Run a command",
        "file-change" => "Change files",
        "file-read" => "Read a file",
        "mcp-elicitation" => "Answer a tool",
        _ => "Permission",
    }
}

/// The choices offered when the host names none.
fn default_options() -> Vec<AgentApprovalOption> {
    [
        ("accept", "Approve"),
        ("acceptForSession", "Approve for This Session"),
        ("decline", "Deny"),
    ]
    .into_iter()
    .map(|(decision, label)| AgentApprovalOption {
        decision: decision.to_string(),
        label: label.to_string(),
        warning: None,
    })
    .collect()
}

/// The approvals a thread waits on, from its snapshot: each pending runtime request that is
/// not a question, with the detail of the approval item that goes with it.
pub(super) fn parse_pending_approvals(snapshot: &JsonVal) -> Vec<AgentApprovalRequest> {
    let projection = snapshot.get("projection").unwrap_or(snapshot);
    let list = |key: &str| {
        projection
            .get(key)
            .and_then(JsonVal::as_array)
            .unwrap_or(&[])
    };
    let items = list("turnItems");
    let mut out = Vec::new();
    for request in list("runtimeRequests") {
        let kind = request.str_field("kind").unwrap_or("");
        // Questions go to the question cards; the other two are not the user's to answer.
        if request.str_field("status") != Some("pending")
            || matches!(kind, "user_input" | "auth_refresh" | "dynamic_tool_call")
        {
            continue;
        }
        let Some(id) = request.str_field("id").filter(|id| !id.is_empty()) else {
            continue;
        };
        let item = items.iter().rev().find(|item| {
            item.str_field("type") == Some("approval_request")
                && item.str_field("requestId") == Some(id)
        });
        let text = |key: &str| {
            item.and_then(|item| item.str_field(key))
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        };
        let capability = request.get("responseCapability");
        let blocked = capability
            .filter(|cap| cap.str_field("type") == Some("not_resumable"))
            .map(|cap| {
                cap.str_field("reason")
                    .filter(|reason| !reason.trim().is_empty())
                    .unwrap_or("The agent can no longer take an answer to this request.")
                    .to_string()
            });
        let options: Vec<AgentApprovalOption> = item
            .and_then(|item| item.get("options"))
            .and_then(JsonVal::as_array)
            .unwrap_or(&[])
            .iter()
            .filter_map(|option| {
                let decision = option.str_field("decision").filter(|d| !d.is_empty())?;
                Some(AgentApprovalOption {
                    decision: decision.to_string(),
                    label: option
                        .str_field("label")
                        .filter(|label| !label.trim().is_empty())
                        .unwrap_or(decision)
                        .to_string(),
                    warning: option
                        .str_field("warning")
                        .filter(|warning| !warning.trim().is_empty())
                        .map(str::to_string),
                })
            })
            .collect();
        // Commands a push would run, when the request is about one.
        let hooks = item
            .and_then(|item| item.get("pushHooks"))
            .and_then(|hooks| hooks.get("commands"))
            .and_then(JsonVal::as_array)
            .unwrap_or(&[])
            .iter()
            .filter_map(|hook| {
                let command = hook.str_field("command").filter(|c| !c.is_empty())?;
                Some(match hook.str_field("name").filter(|n| !n.is_empty()) {
                    Some(name) => format!("{name}: {command}"),
                    None => command.to_string(),
                })
            })
            .collect::<Vec<_>>();
        let mut prompt = text("prompt").or_else(|| text("title")).unwrap_or_default();
        if !hooks.is_empty() {
            if !prompt.is_empty() {
                prompt.push('\n');
            }
            prompt.push_str(&format!("Push hooks:\n{}", hooks.join("\n")));
        }
        out.push(AgentApprovalRequest {
            request_id: id.to_string(),
            kind: kind.to_string(),
            title: match text("appName") {
                Some(app) => format!("{}: {app}", kind_title(kind)),
                None => kind_title(kind).to_string(),
            },
            prompt,
            reason: text("reason"),
            options: if options.is_empty() {
                default_options()
            } else {
                options
            },
            accepts_feedback: capability
                .and_then(|cap| cap.get("supportsFeedback"))
                .and_then(JsonVal::as_bool)
                .unwrap_or(false),
            blocked,
        });
    }
    out
}

/// What a command's reply says: `Ok` for a success, otherwise the host's reason.
fn exit_result(exit: Option<&JsonVal>) -> Result<(), String> {
    const REFUSED: &str = "T3 Code refused the command.";
    let Some(exit) = exit else {
        return Err(REFUSED.to_string());
    };
    if exit.str_field("_tag") == Some("Success") {
        return Ok(());
    }
    let reason = exit
        .get("cause")
        .and_then(JsonVal::as_array)
        .unwrap_or(&[])
        .iter()
        .find_map(|entry| {
            let error = entry.get("error");
            error
                .and_then(|error| error.str_field("message"))
                .or_else(|| error.and_then(|error| error.str_field("detail")))
                .or_else(|| entry.str_field("defect"))
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        });
    Err(reason.unwrap_or_else(|| REFUSED.to_string()))
}

impl T3CodeTransport {
    fn lock_operator(&self) -> MutexGuard<'_, OperatorLink> {
        self.operator.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a client session is open.
    pub(super) fn operator_open(&self) -> bool {
        self.lock_operator().session.is_some()
    }

    /// When the open session ends, as the host wrote it (ISO 8601).
    pub(super) fn operator_expiry(&self) -> Option<String> {
        self.lock_operator()
            .session
            .as_ref()
            .and_then(|session| session.expires_at.clone())
    }

    fn operator_token(&self) -> Result<String, String> {
        self.lock_operator()
            .session
            .as_ref()
            .map(|session| session.token.clone())
            .ok_or_else(|| NOT_ALLOWED.to_string())
    }

    /// Forgets a session the host no longer takes. Nothing is left to revoke.
    fn operator_forget(&self) {
        self.lock_operator().session = None;
    }

    /// Asks the `t3` command for a client session and checks it against the running server.
    pub(super) fn operator_begin(&self) -> Result<(), String> {
        let origin = self.server_origin()?;
        self.operator_end();
        let mut args: Vec<String> = ["auth", "session", "issue"].map(String::from).into();
        self.push_base_dir(&mut args);
        for scope in SCOPES {
            args.extend(["--scope".to_string(), scope.to_string()]);
        }
        let ttl = self.operator_ttl.as_secs().max(60);
        args.extend([
            "--ttl".to_string(),
            format!("{ttl}s"),
            "--label".to_string(),
            self.client_name.clone(),
            "--json".to_string(),
        ]);
        let stdout = self.run_t3(&args, None)?;
        // The reply holds the token: no part of it goes into an error message.
        let no_session = || "T3 Code did not issue a session.".to_string();
        let issued = parse_json(stdout.trim()).map_err(|_| no_session())?;
        let field = |key: &str| {
            issued
                .str_field(key)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        let session = OperatorSession {
            id: field("sessionId").ok_or_else(no_session)?,
            token: field("token").ok_or_else(no_session)?,
            expires_at: field("expiresAt"),
            binary: self.binary.clone(),
            t3_home: self.t3_home.clone(),
        };
        let auth = format!("Bearer {}", session.token);
        let checked = http_request(
            &origin.with_path("/api/auth/session"),
            "GET",
            &[("Authorization", &auth), ("Accept", "application/json")],
            b"",
            self.timeout,
            None,
        )
        .map_err(|err| format!("{err} Is T3 Code running?"))
        .and_then(|resp| match resp.status {
            200 => Ok(()),
            401 | 403 => Err("T3 Code did not take the new session.".to_string()),
            status => Err(format!("T3 Code answered HTTP {status}.")),
        });
        if let Err(err) = checked {
            self.operator_revoke(&session.id);
            return Err(err);
        }
        self.lock_operator().session = Some(session);
        Ok(())
    }

    /// Runs `t3 auth session revoke`, within the transport's timeout.
    fn operator_revoke(&self, session_id: &str) {
        let mut args: Vec<String> = ["auth", "session", "revoke"].map(String::from).into();
        self.push_base_dir(&mut args);
        args.push(session_id.to_string());
        let _ = self.run_t3(&args, None);
    }

    /// Revokes the client session, if one is open.
    pub(super) fn operator_end(&self) {
        let session = self.lock_operator().session.take();
        if let Some(session) = session {
            self.operator_revoke(&session.id);
        }
    }

    fn operator_get(&self, path: &str) -> Result<JsonVal, String> {
        let auth = format!("Bearer {}", self.operator_token()?);
        let resp = http_request(
            &self.server_origin()?.with_path(path),
            "GET",
            &[
                ("Authorization", &auth),
                ("x-t3-orchestration-protocol", PROTOCOL),
                ("Accept", "application/json"),
            ],
            b"",
            self.timeout,
            None,
        )?;
        match resp.status {
            200 => parse_json(&resp.text())
                .map_err(|_| "T3 Code sent a reply this app can't read.".to_string()),
            401 => {
                self.operator_forget();
                Err(SESSION_ENDED.to_string())
            }
            403 => Err("T3 Code does not let this session read the thread.".to_string()),
            404 => Err("T3 Code no longer has that thread.".to_string()),
            426 => Err(PROTOCOL_MISMATCH.to_string()),
            status => Err(format!("T3 Code answered HTTP {status}.")),
        }
    }

    /// Sends one command for `thread_id` and waits for the host to record it.
    fn operator_dispatch<const N: usize>(
        &self,
        kind: &str,
        thread_id: &str,
        fields: [(&str, JsonVal); N],
    ) -> Result<(), String> {
        let auth = format!("Bearer {}", self.operator_token()?);
        let origin = self.server_origin()?;
        let url = origin.with_path(&format!("/ws?orchestrationProtocol={PROTOCOL}"));
        let mut socket = WebSocket::connect(&url, &[("Authorization", &auth)], self.timeout)
            .map_err(|err| match err {
                WsError::Refused { status: 401, .. } => {
                    self.operator_forget();
                    SESSION_ENDED.to_string()
                }
                WsError::Refused { status: 426, .. } => PROTOCOL_MISMATCH.to_string(),
                other => other.message(&origin.origin()),
            })?;
        let mut payload = vec![
            ("type".to_string(), s(kind)),
            ("commandId".to_string(), s(command_id())),
            ("threadId".to_string(), s(thread_id)),
        ];
        payload.extend(
            fields
                .into_iter()
                .map(|(key, value)| (key.to_string(), value)),
        );
        const REQUEST_ID: &str = "1";
        let request = JsonVal::object([
            ("_tag", s("Request")),
            ("id", s(REQUEST_ID)),
            ("tag", s("orchestration.dispatchCommand")),
            ("payload", JsonVal::Object(payload)),
            // The host requires the list, empty or not.
            ("headers", JsonVal::Array(Vec::new())),
        ]);
        socket.send_text(&request.to_json())?;
        let deadline = Instant::now() + self.timeout;
        loop {
            let text = socket.read_text(deadline)?;
            let Ok(frame) = parse_json(&text) else {
                continue;
            };
            match frame.str_field("_tag") {
                Some("Exit")
                    if frame
                        .get("requestId")
                        .and_then(JsonVal::scalar_to_string)
                        .as_deref()
                        == Some(REQUEST_ID) =>
                {
                    return exit_result(frame.get("exit"));
                }
                Some("Defect") => {
                    return Err(frame
                        .str_field("defect")
                        .filter(|text| !text.trim().is_empty())
                        .unwrap_or("T3 Code could not read the command.")
                        .to_string());
                }
                // Keepalive frames and replies to other requests.
                _ => {}
            }
        }
    }

    pub(super) fn client_pending_approvals(
        &self,
        thread_id: &str,
    ) -> Result<Vec<AgentApprovalRequest>, String> {
        let snapshot = self.operator_get(&format!(
            "/api/orchestration/threads/{}/bounded",
            percent_encode(thread_id)
        ))?;
        Ok(parse_pending_approvals(&snapshot))
    }

    pub(super) fn client_respond_approval(
        &self,
        thread_id: &str,
        request_id: &str,
        decision: &str,
        feedback: Option<&str>,
    ) -> Result<(), String> {
        let feedback = feedback.map(str::trim).filter(|text| !text.is_empty());
        match feedback {
            Some(feedback) => self.operator_dispatch(
                "runtime-request.respond",
                thread_id,
                [
                    ("requestId", s(request_id)),
                    ("decision", s(decision)),
                    ("feedback", s(feedback)),
                ],
            ),
            None => self.operator_dispatch(
                "runtime-request.respond",
                thread_id,
                [("requestId", s(request_id)), ("decision", s(decision))],
            ),
        }
    }

    pub(super) fn client_set_runtime_mode(
        &self,
        thread_id: &str,
        mode: &str,
    ) -> Result<(), String> {
        self.operator_dispatch(
            "thread.runtime-mode.set",
            thread_id,
            [("runtimeMode", s(mode))],
        )
    }

    pub(super) fn client_set_interaction_mode(
        &self,
        thread_id: &str,
        mode: &str,
    ) -> Result<(), String> {
        self.operator_dispatch(
            "thread.interaction-mode.set",
            thread_id,
            [("interactionMode", s(mode))],
        )
    }
}

#[cfg(test)]
#[cfg_attr(not(unix), allow(dead_code, unused_imports))]
mod tests {
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::*;
    use crate::fix_here::mcp::HttpUrl;
    use crate::fix_here::transport::{AgentConnection, AgentTransport};
    use crate::fix_here::ws::tests::{
        accept_upgrade, header, read_client_frame, read_upgrade, server_frame,
    };

    const TOKEN: &str = "client-token";

    #[derive(Default)]
    struct HostState {
        /// The bearer token the host takes.
        token: String,
        /// What the bounded thread snapshot returns.
        snapshot: String,
        /// Every dispatched command's payload, as JSON.
        commands: Vec<String>,
        /// The next command is refused with this message.
        refuse: Option<String>,
        /// Request lines of the plain HTTP requests.
        requests: Vec<String>,
    }

    /// A local host that speaks the part of T3 Code's client surface this module uses.
    struct FakeClientHost {
        origin: HttpUrl,
        state: Arc<Mutex<HostState>>,
        stop: Arc<AtomicBool>,
    }

    impl Drop for FakeClientHost {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    fn respond(stream: &mut TcpStream, status: &str, body: &str) {
        let _ = stream.write_all(
            format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        );
    }

    fn serve(stream: &mut TcpStream, state: &Arc<Mutex<HostState>>) {
        let head = read_upgrade(stream);
        let mut first = head.lines().next().unwrap_or_default().split_whitespace();
        let (method, target) = (
            first.next().unwrap_or_default().to_string(),
            first.next().unwrap_or_default().to_string(),
        );
        let token = state.lock().unwrap().token.clone();
        if header(&head, "authorization") != Some(format!("Bearer {token}").as_str()) {
            return respond(stream, "401 Unauthorized", r#"{"code":"auth_invalid"}"#);
        }
        if !target.starts_with("/ws") {
            state
                .lock()
                .unwrap()
                .requests
                .push(format!("{method} {target}"));
            if target == "/api/auth/session" {
                return respond(
                    stream,
                    "200 OK",
                    r#"{"authenticated":true,"sessionId":"s-1"}"#,
                );
            }
            if header(&head, "x-t3-orchestration-protocol") != Some("2") {
                return respond(stream, "400 Bad Request", r#"{"code":"bad_request"}"#);
            }
            let body = state.lock().unwrap().snapshot.clone();
            return respond(stream, "200 OK", &body);
        }
        if !target.contains("orchestrationProtocol=2") {
            return respond(
                stream,
                "426 Upgrade Required",
                r#"{"code":"orchestration_protocol_incompatible"}"#,
            );
        }
        accept_upgrade(stream, &head);
        while let Some((opcode, payload)) = read_client_frame(stream) {
            if opcode != 0x1 {
                break;
            }
            let Ok(request) = parse_json(&String::from_utf8_lossy(&payload)) else {
                break;
            };
            assert_eq!(request.str_field("_tag"), Some("Request"));
            assert_eq!(
                request.str_field("tag"),
                Some("orchestration.dispatchCommand")
            );
            assert!(
                request.get("headers").and_then(JsonVal::as_array).is_some(),
                "the host needs the headers list"
            );
            let id = request.str_field("id").unwrap_or_default().to_string();
            let refuse = {
                let mut state = state.lock().unwrap();
                state.commands.push(
                    request
                        .get("payload")
                        .map(JsonVal::to_json)
                        .unwrap_or_default(),
                );
                state.refuse.take()
            };
            let exit = match refuse {
                Some(message) => format!(
                    r#"{{"_tag":"Failure","cause":[{{"_tag":"Fail","error":{{"_tag":"OrchestrationV2DispatchCommandError","message":"{message}"}}}}]}}"#
                ),
                None => r#"{"_tag":"Success","value":{"sequence":7}}"#.to_string(),
            };
            // A keepalive comes first, as the host sends one whenever it has been quiet.
            let mut out = server_frame(true, 0x1, br#"{"_tag":"Pong"}"#);
            out.extend(server_frame(
                true,
                0x1,
                format!(r#"{{"_tag":"Exit","requestId":"{id}","exit":{exit}}}"#).as_bytes(),
            ));
            if stream.write_all(&out).is_err() {
                break;
            }
        }
    }

    impl FakeClientHost {
        fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let state = Arc::new(Mutex::new(HostState {
                token: TOKEN.to_string(),
                snapshot: "{}".to_string(),
                ..Default::default()
            }));
            let stop = Arc::new(AtomicBool::new(false));
            let (shared, stopping) = (Arc::clone(&state), Arc::clone(&stop));
            std::thread::spawn(move || {
                while !stopping.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let state = Arc::clone(&shared);
                            std::thread::spawn(move || serve(&mut stream, &state));
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(5)),
                    }
                }
            });
            Self {
                origin: HttpUrl::parse(&format!("http://127.0.0.1:{port}/")).unwrap(),
                state,
                stop,
            }
        }

        fn commands(&self) -> Vec<JsonVal> {
            self.state
                .lock()
                .unwrap()
                .commands
                .iter()
                .map(|text| parse_json(text).unwrap())
                .collect()
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gedk-fix-here-client-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// A `t3` that issues and revokes one session, and logs its `auth` calls.
    #[cfg(unix)]
    fn fake_cli(dir: &std::path::Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let cli = dir.join("t3");
        let log = dir.join("cli.log");
        std::fs::write(
            &cli,
            format!(
                "#!/bin/sh\n[ \"$1\" = auth ] && echo \"$@\" >> '{}'\ncase \"$3\" in\n  issue) echo '{{\"sessionId\":\"s-1\",\"token\":\"{TOKEN}\",\"method\":\"bearer-access-token\",\"expiresAt\":\"2026-12-16T17:30:00.000Z\"}}' ;;\n  revoke) echo \"Revoked session $4.\" ;;\nesac\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        cli
    }

    fn cli_log(dir: &std::path::Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("cli.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[cfg(unix)]
    fn transport(host: &FakeClientHost, dir: &std::path::Path) -> T3CodeTransport {
        T3CodeTransport::new(fake_cli(dir))
            .with_t3_home(None)
            .with_origin(host.origin.origin())
            .with_client_name("Demo App")
            .with_timeout(Duration::from_secs(5))
    }

    const SNAPSHOT: &str = r#"{"snapshotSequence":41,"projection":{
        "thread":{"id":"t-1","runtimeMode":"approval-required","interactionMode":"default"},
        "runtimeRequests":[
            {"id":"r-old","kind":"command","status":"resolved","decision":"accept",
             "responseCapability":{"type":"live","providerSessionId":"p-1"}},
            {"id":"r-ask","kind":"user_input","status":"pending",
             "responseCapability":{"type":"live","providerSessionId":"p-1"}},
            {"id":"r-1","kind":"command","status":"pending",
             "responseCapability":{"type":"live","providerSessionId":"p-1","supportsFeedback":true}},
            {"id":"r-2","kind":"file-change","status":"pending",
             "responseCapability":{"type":"not_resumable","reason":"The provider session ended."}}
        ],
        "turnItems":[
            {"id":"i-0","type":"approval_request","requestId":"r-1","prompt":"an earlier wording"},
            {"id":"i-1","type":"assistant_message","text":"I will run the tests."},
            {"id":"i-2","type":"approval_request","requestId":"r-1","status":"waiting",
             "prompt":"cargo test -p gedk","reason":"To check the fix."},
            {"id":"i-3","type":"approval_request","requestId":"r-2","prompt":"src/lib.rs",
             "options":[{"decision":"accept","label":"Apply"},
                        {"decision":"decline","label":"Skip","warning":"The edit is lost."}]}
        ]}}"#;

    #[test]
    fn a_snapshot_yields_the_approvals_a_thread_waits_on() {
        let approvals = parse_pending_approvals(&parse_json(SNAPSHOT).unwrap());
        assert_eq!(approvals.len(), 2, "{approvals:?}");

        // The latest approval item for the request carries the detail.
        let command = &approvals[0];
        assert_eq!(command.request_id, "r-1");
        assert_eq!(command.kind, "command");
        assert_eq!(command.title, "Run a command");
        assert_eq!(command.prompt, "cargo test -p gedk");
        assert_eq!(command.reason.as_deref(), Some("To check the fix."));
        assert!(command.accepts_feedback);
        assert_eq!(command.blocked, None);
        let decisions: Vec<(&str, &str)> = command
            .options
            .iter()
            .map(|o| (o.decision.as_str(), o.label.as_str()))
            .collect();
        assert_eq!(
            decisions,
            [
                ("accept", "Approve"),
                ("acceptForSession", "Approve for This Session"),
                ("decline", "Deny"),
            ]
        );

        // The host's own choices are offered as they are; a dead request says why.
        let edit = &approvals[1];
        assert_eq!(edit.title, "Change files");
        assert_eq!(edit.blocked.as_deref(), Some("The provider session ended."));
        assert!(!edit.accepts_feedback);
        assert_eq!(edit.options.len(), 2);
        assert_eq!(edit.options[0].label, "Apply");
        assert_eq!(
            edit.options[1].warning.as_deref(),
            Some("The edit is lost.")
        );

        // A push request lists the hooks it would run.
        let push = parse_pending_approvals(
            &parse_json(
                r#"{"runtimeRequests":[{"id":"r-9","kind":"permission","status":"pending"}],
                    "turnItems":[{"type":"approval_request","requestId":"r-9","appName":"git",
                        "pushHooks":{"branch":"main","files":[],"commands":[
                            {"name":"pre-push","command":"./scripts/check"}]}}]}"#,
            )
            .unwrap(),
        );
        assert_eq!(push[0].title, "Permission: git");
        assert_eq!(push[0].prompt, "Push hooks:\npre-push: ./scripts/check");
    }

    #[test]
    fn command_ids_are_distinct_and_replies_carry_the_hosts_reason() {
        let (first, second) = (command_id(), command_id());
        assert_ne!(first, second);
        assert_eq!(first.len(), 36);
        assert_eq!(first.matches('-').count(), 4);

        let exit = |text: &str| exit_result(Some(&parse_json(text).unwrap()));
        assert_eq!(exit(r#"{"_tag":"Success","value":{"sequence":1}}"#), Ok(()));
        assert_eq!(
            exit(
                r#"{"_tag":"Failure","cause":[{"_tag":"Fail","error":{"message":"Runtime request r-1 is resolved."}}]}"#
            ),
            Err("Runtime request r-1 is resolved.".to_string())
        );
        assert_eq!(
            exit(r#"{"_tag":"Failure","cause":[{"_tag":"Die","defect":"Unknown request tag"}]}"#),
            Err("Unknown request tag".to_string())
        );
        assert_eq!(
            exit(r#"{"_tag":"Failure","cause":[{"_tag":"Interrupt"}]}"#),
            Err("T3 Code refused the command.".to_string())
        );
    }

    #[test]
    #[cfg(unix)]
    fn approvals_and_modes_need_a_session_the_user_allows() {
        let dir = temp_dir("allow");
        let host = FakeClientHost::start();
        let transport = transport(&host, &dir);

        let caps = transport.capabilities();
        assert_eq!(caps.operator, AgentConnection::Disconnected);
        assert!(!caps.approvals && !caps.change_modes);
        assert_eq!(
            transport.pending_approvals("t-1"),
            Err(NOT_ALLOWED.to_string())
        );
        assert_eq!(
            transport.set_runtime_mode("t-1", "full-access"),
            Err(NOT_ALLOWED.to_string())
        );
        assert!(cli_log(&dir).is_empty(), "nothing is issued unasked");
        assert!(host.state.lock().unwrap().requests.is_empty());

        transport.open_operator_session().expect("open");
        assert_eq!(
            cli_log(&dir),
            [
                "auth session issue --scope orchestration:read --scope orchestration:operate --ttl 28800s --label Demo App --json"
            ]
        );
        let caps = transport.capabilities();
        assert_eq!(caps.operator, AgentConnection::Connected);
        assert!(caps.approvals && caps.change_modes);
        assert_eq!(
            transport.operator_session_expiry().as_deref(),
            Some("2026-12-16T17:30:00.000Z")
        );
        // The new session was checked against the running server.
        assert_eq!(
            host.state.lock().unwrap().requests,
            ["GET /api/auth/session"]
        );
        // The token is never part of what the transport prints.
        assert!(!format!("{transport:?}").contains(TOKEN));

        transport.close_operator_session().expect("close");
        assert_eq!(
            cli_log(&dir).last().map(String::as_str),
            Some("auth session revoke s-1")
        );
        assert_eq!(
            transport.capabilities().operator,
            AgentConnection::Disconnected
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn an_approval_is_read_answered_and_a_refusal_reported() {
        let dir = temp_dir("answer");
        let host = FakeClientHost::start();
        host.state.lock().unwrap().snapshot = SNAPSHOT.to_string();
        let transport = transport(&host, &dir);
        transport.open_operator_session().expect("open");

        let approvals = transport.pending_approvals("t 1").expect("approvals");
        assert_eq!(approvals.len(), 2);
        assert_eq!(
            host.state
                .lock()
                .unwrap()
                .requests
                .last()
                .map(String::as_str),
            Some("GET /api/orchestration/threads/t%201/bounded")
        );

        transport
            .respond_approval("t-1", "r-1", "accept", None)
            .expect("accept");
        transport
            .respond_approval("t-1", "r-1", "decline", Some("  Run clippy instead.  "))
            .expect("decline");
        // An empty note is not sent: the host takes one only with text in it.
        transport
            .respond_approval("t-1", "r-1", "decline", Some("  "))
            .expect("decline without a note");
        let commands = host.commands();
        assert_eq!(commands.len(), 3);
        for command in &commands {
            assert_eq!(command.str_field("type"), Some("runtime-request.respond"));
            assert_eq!(command.str_field("threadId"), Some("t-1"));
            assert_eq!(command.str_field("requestId"), Some("r-1"));
        }
        assert_eq!(commands[0].str_field("decision"), Some("accept"));
        assert!(commands[0].get("feedback").is_none());
        assert_eq!(commands[1].str_field("decision"), Some("decline"));
        assert_eq!(
            commands[1].str_field("feedback"),
            Some("Run clippy instead.")
        );
        assert!(commands[2].get("feedback").is_none());
        assert_ne!(
            commands[0].str_field("commandId"),
            commands[1].str_field("commandId"),
            "each answer is its own command"
        );

        host.state.lock().unwrap().refuse = Some("Runtime request r-1 is resolved.".to_string());
        assert_eq!(
            transport.respond_approval("t-1", "r-1", "accept", None),
            Err("Runtime request r-1 is resolved.".to_string())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn permission_and_plan_mode_change_on_a_running_thread() {
        let dir = temp_dir("modes");
        let host = FakeClientHost::start();
        let transport = transport(&host, &dir);
        transport.open_operator_session().expect("open");

        transport
            .set_runtime_mode("t-1", "auto-accept-edits")
            .expect("runtime mode");
        transport
            .set_interaction_mode("t-1", "plan")
            .expect("interaction mode");
        let commands = host.commands();
        assert_eq!(
            (
                commands[0].str_field("type"),
                commands[0].str_field("threadId"),
                commands[0].str_field("runtimeMode"),
            ),
            (
                Some("thread.runtime-mode.set"),
                Some("t-1"),
                Some("auto-accept-edits")
            )
        );
        assert_eq!(
            (
                commands[1].str_field("type"),
                commands[1].str_field("interactionMode"),
            ),
            (Some("thread.interaction-mode.set"), Some("plan"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn a_session_the_host_ended_is_forgotten_and_a_refused_one_revoked() {
        let dir = temp_dir("ended");
        let host = FakeClientHost::start();
        let transport = transport(&host, &dir);
        transport.open_operator_session().expect("open");

        // The host revoked the session, or it ran out.
        host.state.lock().unwrap().token = "another".to_string();
        assert_eq!(
            transport.pending_approvals("t-1"),
            Err(SESSION_ENDED.to_string())
        );
        assert_eq!(
            transport.capabilities().operator,
            AgentConnection::Disconnected
        );
        assert_eq!(
            transport.respond_approval("t-1", "r-1", "accept", None),
            Err(NOT_ALLOWED.to_string())
        );

        // The same on the socket.
        host.state.lock().unwrap().token = TOKEN.to_string();
        transport.open_operator_session().expect("open again");
        host.state.lock().unwrap().token = "another".to_string();
        assert_eq!(
            transport.set_interaction_mode("t-1", "plan"),
            Err(SESSION_ENDED.to_string())
        );
        assert!(!transport.capabilities().approvals);

        // A session the running server does not take is revoked at once.
        let before = cli_log(&dir).len();
        assert_eq!(
            transport.open_operator_session(),
            Err("T3 Code did not take the new session.".to_string())
        );
        assert_eq!(
            cli_log(&dir)[before..],
            [
                "auth session issue --scope orchestration:read --scope orchestration:operate --ttl 28800s --label Demo App --json",
                "auth session revoke s-1",
            ]
        );
        assert!(!transport.capabilities().approvals);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn the_session_is_revoked_when_the_transport_goes_away() {
        let dir = temp_dir("drop");
        let host = FakeClientHost::start();
        let transport = transport(&host, &dir);
        let copy = transport.clone();
        transport.open_operator_session().expect("open");
        drop(transport);
        assert_eq!(cli_log(&dir).len(), 1, "a copy still uses the session");
        assert!(copy.capabilities().approvals);
        drop(copy);
        let deadline = Instant::now() + Duration::from_secs(10);
        while cli_log(&dir).len() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            cli_log(&dir).last().map(String::as_str),
            Some("auth session revoke s-1")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn a_host_that_speaks_another_protocol_is_reported() {
        let dir = temp_dir("protocol");
        // Any reply but 101 to the upgrade: here a host that knows no such socket version.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let head = read_upgrade(&mut stream);
                if head.starts_with("GET /api/auth/session") {
                    respond(&mut stream, "200 OK", "{}");
                } else {
                    respond(&mut stream, "426 Upgrade Required", "{}");
                }
            }
        });
        let transport = T3CodeTransport::new(fake_cli(&dir))
            .with_t3_home(None)
            .with_origin(format!("http://127.0.0.1:{port}"))
            .with_timeout(Duration::from_secs(5));
        transport.open_operator_session().expect("open");
        assert_eq!(
            transport.set_runtime_mode("t-1", "auto"),
            Err(PROTOCOL_MISMATCH.to_string())
        );
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
