//! Fix Right Here transport wrapper that registers unregistered workspace folders in T3 Code
//! before retrying thread creation.
//!
//! Workbench creates new workspaces on disk (such as `~/code/ok-modules`) and opens Fix Right Here
//! on arbitrary local Rust projects. T3 Code requires a folder to be registered via `t3 project add`
//! before `t3 thread start` or `t3_thread_launch` will accept it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gedk::fix_here::{
    AgentActivityPage, AgentApprovalRequest, AgentCapabilities, AgentModelOffer,
    AgentModelSelection, AgentPendingRequest, AgentQueuedMessage, AgentSendOptions,
    AgentStartRequest, AgentStartResponse, AgentThreadAction, AgentThreadSnapshot,
    AgentThreadSummary, AgentTransport, T3CodeTransport,
};

use crate::t3::T3Client;

type RegisterFn = Arc<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;

/// Wraps a T3 Code [`AgentTransport`] so that starting a thread in an unregistered existing
/// directory runs `t3 project add <dir>` automatically and retries once.
pub struct AutoRegisterT3Transport {
    inner: Arc<dyn AgentTransport>,
    register: RegisterFn,
}

impl AutoRegisterT3Transport {
    pub fn new(t3_path: PathBuf, t3_home: Option<PathBuf>) -> Self {
        Self::for_workbench(t3_path, t3_home, None)
    }

    pub(super) fn for_workbench(
        t3_path: PathBuf,
        t3_home: Option<PathBuf>,
        credential: Option<PathBuf>,
    ) -> Self {
        let mut transport = T3CodeTransport::new(t3_path.clone())
            .with_t3_home(t3_home.clone())
            .with_client_name("GEDK Workbench");
        if let Some(path) = credential {
            transport = transport.with_credential_file(path);
        }
        let inner: Arc<dyn AgentTransport> = Arc::new(transport);
        let client = T3Client::new(t3_path, t3_home);
        let register: RegisterFn = Arc::new(move |dir: &Path| {
            client.project_add(dir).map_err(|err| err.to_string())
        });
        Self { inner, register }
    }

    #[cfg(test)]
    fn with_parts(inner: Arc<dyn AgentTransport>, register: RegisterFn) -> Self {
        Self { inner, register }
    }
}

pub(super) fn is_missing_t3_project_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("no t3 code project matches") || lower.contains("no t3 code project holds")
}

impl AgentTransport for AutoRegisterT3Transport {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn start_thread(&self, req: &AgentStartRequest) -> Result<AgentStartResponse, String> {
        match self.inner.start_thread(req) {
            Ok(resp) => Ok(resp),
            Err(err) if is_missing_t3_project_error(&err) && req.project_dir.is_dir() => {
                (self.register)(&req.project_dir).map_err(|reg_err| {
                    format!(
                        "Could not add {} as a T3 Code project ({reg_err}). {err}",
                        req.project_dir.display()
                    )
                })?;
                self.inner.start_thread(req)
            }
            Err(err) => Err(err),
        }
    }

    fn send_message(&self, thread_id: &str, message: &str) -> Result<Option<String>, String> {
        self.inner.send_message(thread_id, message)
    }

    fn poll_thread(&self, thread_id: &str) -> Result<AgentThreadSnapshot, String> {
        self.inner.poll_thread(thread_id)
    }

    fn supports_worktrees(&self) -> bool {
        self.inner.supports_worktrees()
    }

    fn capabilities(&self) -> AgentCapabilities {
        self.inner.capabilities()
    }

    fn list_threads(&self, project_dir: &Path) -> Result<Vec<AgentThreadSummary>, String> {
        match self.inner.list_threads(project_dir) {
            Ok(threads) => Ok(threads),
            Err(err) if is_missing_t3_project_error(&err) => Ok(Vec::new()),
            Err(err) => Err(err),
        }
    }

    fn thread_model(&self, thread_id: &str) -> Result<AgentModelSelection, String> {
        self.inner.thread_model(thread_id)
    }

    fn configure_thread(
        &self,
        thread_id: &str,
        selection: &AgentModelSelection,
    ) -> Result<AgentModelSelection, String> {
        self.inner.configure_thread(thread_id, selection)
    }

    fn interrupt_thread(&self, thread_id: &str) -> Result<(), String> {
        self.inner.interrupt_thread(thread_id)
    }

    fn begin_connect(&self) -> Result<String, String> {
        self.inner.begin_connect()
    }

    fn finish_connect(&self) -> Result<(), String> {
        self.inner.finish_connect()
    }

    fn cancel_connect(&self) {
        self.inner.cancel_connect()
    }

    fn disconnect(&self) -> Result<(), String> {
        self.inner.disconnect()
    }

    fn rename_thread(&self, thread_id: &str, title: Option<&str>) -> Result<(), String> {
        self.inner.rename_thread(thread_id, title)
    }

    fn organize_thread(&self, thread_id: &str, action: AgentThreadAction) -> Result<(), String> {
        self.inner.organize_thread(thread_id, action)
    }

    fn send_attachments(
        &self,
        thread_id: &str,
        message: &str,
        files: &[PathBuf],
    ) -> Result<(), String> {
        self.inner.send_attachments(thread_id, message, files)
    }

    fn pending_requests(&self, thread_id: &str) -> Result<Vec<AgentPendingRequest>, String> {
        self.inner.pending_requests(thread_id)
    }

    fn answer_request(
        &self,
        thread_id: &str,
        request_id: &str,
        answers: &[(String, Vec<String>)],
    ) -> Result<(), String> {
        self.inner.answer_request(thread_id, request_id, answers)
    }

    fn queued_messages(&self, thread_id: &str) -> Result<Vec<AgentQueuedMessage>, String> {
        self.inner.queued_messages(thread_id)
    }

    fn cancel_queued(&self, thread_id: &str, run_id: &str) -> Result<(), String> {
        self.inner.cancel_queued(thread_id, run_id)
    }

    fn queued_text(&self, thread_id: &str, run_id: &str) -> Result<String, String> {
        self.inner.queued_text(thread_id, run_id)
    }

    fn edit_queued(&self, thread_id: &str, run_id: &str, text: &str) -> Result<(), String> {
        self.inner.edit_queued(thread_id, run_id, text)
    }

    fn move_queued(
        &self,
        thread_id: &str,
        run_id: &str,
        before: Option<&str>,
    ) -> Result<(), String> {
        self.inner.move_queued(thread_id, run_id, before)
    }

    fn steer_with_queued(&self, thread_id: &str, run_id: &str) -> Result<(), String> {
        self.inner.steer_with_queued(thread_id, run_id)
    }

    fn send_with_options(
        &self,
        thread_id: &str,
        message: &str,
        options: AgentSendOptions,
    ) -> Result<(), String> {
        self.inner.send_with_options(thread_id, message, options)
    }

    fn thread_activity(
        &self,
        thread_id: &str,
        limit: usize,
        before: Option<u64>,
    ) -> Result<AgentActivityPage, String> {
        self.inner.thread_activity(thread_id, limit, before)
    }

    fn activity_item_text(&self, thread_id: &str, item_id: &str) -> Result<String, String> {
        self.inner.activity_item_text(thread_id, item_id)
    }

    fn model_catalog(&self) -> Result<Vec<AgentModelOffer>, String> {
        self.inner.model_catalog()
    }

    fn open_operator_session(&self) -> Result<(), String> {
        self.inner.open_operator_session()
    }

    fn close_operator_session(&self) -> Result<(), String> {
        self.inner.close_operator_session()
    }

    fn operator_session_expiry(&self) -> Option<String> {
        self.inner.operator_session_expiry()
    }

    fn pending_approvals(&self, thread_id: &str) -> Result<Vec<AgentApprovalRequest>, String> {
        self.inner.pending_approvals(thread_id)
    }

    fn respond_approval(
        &self,
        thread_id: &str,
        request_id: &str,
        decision: &str,
        feedback: Option<&str>,
    ) -> Result<(), String> {
        self.inner
            .respond_approval(thread_id, request_id, decision, feedback)
    }

    fn set_runtime_mode(&self, thread_id: &str, mode: &str) -> Result<(), String> {
        self.inner.set_runtime_mode(thread_id, mode)
    }

    fn set_interaction_mode(&self, thread_id: &str, mode: &str) -> Result<(), String> {
        self.inner.set_interaction_mode(thread_id, mode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::Mutex;

    struct FakeT3 {
        registered: Arc<Mutex<HashSet<PathBuf>>>,
        missing_error: &'static str,
        start_calls: Mutex<usize>,
    }

    impl FakeT3 {
        fn new(registered: Arc<Mutex<HashSet<PathBuf>>>, missing_error: &'static str) -> Self {
            Self {
                registered,
                missing_error,
                start_calls: Mutex::new(0),
            }
        }
    }

    impl AgentTransport for FakeT3 {
        fn name(&self) -> &str {
            "Fake T3"
        }

        fn start_thread(&self, req: &AgentStartRequest) -> Result<AgentStartResponse, String> {
            *self.start_calls.lock().unwrap() += 1;
            if !self.registered.lock().unwrap().contains(&req.project_dir) {
                return Err(format!(
                    "{} '{}'. Add the folder first: t3 project add {}",
                    self.missing_error,
                    req.project_dir.display(),
                    req.project_dir.display()
                ));
            }
            Ok(AgentStartResponse {
                thread_id: "t-new".to_string(),
                link: None,
                initial_reply: None,
                status: None,
            })
        }

        fn send_message(&self, _thread_id: &str, _message: &str) -> Result<Option<String>, String> {
            Ok(None)
        }

        fn poll_thread(&self, _thread_id: &str) -> Result<AgentThreadSnapshot, String> {
            unreachable!()
        }

        fn list_threads(&self, project_dir: &Path) -> Result<Vec<AgentThreadSummary>, String> {
            if !self.registered.lock().unwrap().contains(project_dir) {
                return Err(format!(
                    "{} '{}'.",
                    self.missing_error,
                    project_dir.display()
                ));
            }
            Ok(Vec::new())
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "btv-auto-register-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn start_thread_auto_registers_untracked_cli_project_and_retries_once() {
        let dir = temp_dir("cli");
        let registered = Arc::new(Mutex::new(HashSet::new()));
        let inner = Arc::new(FakeT3::new(
            Arc::clone(&registered),
            "t3 command failed: No T3 Code project matches",
        ));
        let reg_calls = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let reg_seen = Arc::clone(&reg_calls);
        let reg_set = Arc::clone(&registered);
        let transport = AutoRegisterT3Transport::with_parts(
            Arc::clone(&inner) as Arc<dyn AgentTransport>,
            Arc::new(move |p: &Path| {
                reg_seen.lock().unwrap().push(p.to_path_buf());
                reg_set.lock().unwrap().insert(p.to_path_buf());
                Ok(())
            }),
        );

        let req = AgentStartRequest {
            project_dir: dir.clone(),
            message: "Build a synth".to_string(),
            ..Default::default()
        };
        let resp = transport.start_thread(&req).expect("retry after register");
        assert_eq!(resp.thread_id, "t-new");
        assert_eq!(*inner.start_calls.lock().unwrap(), 2);
        assert_eq!(*reg_calls.lock().unwrap(), vec![dir.clone()]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_thread_auto_registers_untracked_mcp_project_and_retries_once() {
        let dir = temp_dir("mcp");
        let registered = Arc::new(Mutex::new(HashSet::new()));
        let inner = Arc::new(FakeT3::new(
            Arc::clone(&registered),
            "No T3 Code project holds",
        ));
        let reg_set = Arc::clone(&registered);
        let transport = AutoRegisterT3Transport::with_parts(
            Arc::clone(&inner) as Arc<dyn AgentTransport>,
            Arc::new(move |p: &Path| {
                reg_set.lock().unwrap().insert(p.to_path_buf());
                Ok(())
            }),
        );

        let req = AgentStartRequest {
            project_dir: dir.clone(),
            message: "Build a synth".to_string(),
            ..Default::default()
        };
        let resp = transport.start_thread(&req).expect("retry after register");
        assert_eq!(resp.thread_id, "t-new");
        assert_eq!(*inner.start_calls.lock().unwrap(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_thread_skips_register_for_nonexistent_dir_and_propagates_register_failure() {
        let missing = std::env::temp_dir().join("btv-auto-register-does-not-exist-999999");
        let _ = std::fs::remove_dir_all(&missing);
        let registered = Arc::new(Mutex::new(HashSet::new()));
        let inner = Arc::new(FakeT3::new(
            Arc::clone(&registered),
            "t3 command failed: No T3 Code project matches",
        ));
        let reg_count = Arc::new(Mutex::new(0usize));
        let reg_count_c = Arc::clone(&reg_count);
        let transport = AutoRegisterT3Transport::with_parts(
            Arc::clone(&inner) as Arc<dyn AgentTransport>,
            Arc::new(move |_| {
                *reg_count_c.lock().unwrap() += 1;
                Err("server offline".to_string())
            }),
        );

        let err = transport
            .start_thread(&AgentStartRequest {
                project_dir: missing,
                message: "hi".to_string(),
                ..Default::default()
            })
            .expect_err("nonexistent dir should fail");
        assert!(err.contains("No T3 Code project matches"), "{err}");
        assert_eq!(*reg_count.lock().unwrap(), 0);

        let existing = temp_dir("fail-reg");
        let err = transport
            .start_thread(&AgentStartRequest {
                project_dir: existing.clone(),
                message: "hi".to_string(),
                ..Default::default()
            })
            .expect_err("register failure should surface");
        assert!(err.contains("server offline"), "{err}");
        assert_eq!(*reg_count.lock().unwrap(), 1);

        let _ = std::fs::remove_dir_all(&existing);
    }

    #[test]
    fn list_threads_returns_empty_for_unregistered_project() {
        let dir = temp_dir("list");
        let registered = Arc::new(Mutex::new(HashSet::new()));
        let inner = Arc::new(FakeT3::new(
            Arc::clone(&registered),
            "t3 command failed: No T3 Code project matches",
        ));
        let transport = AutoRegisterT3Transport::with_parts(
            inner as Arc<dyn AgentTransport>,
            Arc::new(|_| Ok(())),
        );

        let threads = transport
            .list_threads(&dir)
            .expect("unregistered folder has no threads");
        assert!(threads.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn real_cli_path_auto_registers_project_and_starts_thread() {
        use std::os::unix::fs::PermissionsExt;

        let dir = temp_dir("real-cli");
        let project = dir.join("ok-modules");
        std::fs::create_dir_all(&project).unwrap();
        let state = dir.join("registered");
        let fake_t3 = dir.join("fake-t3");
        let script = format!(
            r#"#!/bin/sh
if [ "$1" = "project" ] && [ "$2" = "add" ]; then
  touch "{state}"
  echo "Added project ok-modules at $3."
  exit 0
fi
if [ "$1" = "thread" ] && [ "$2" = "start" ]; then
  if [ ! -f "{state}" ]; then
    echo "No T3 Code project matches '{proj}'. Pass a project id or a path inside a project." >&2
    exit 1
  fi
  printf '%s\n' '{{"threadId":"t-ok-modules-1","status":"running"}}'
  exit 0
fi
exit 1
"#,
            state = state.display(),
            proj = project.display()
        );
        std::fs::write(&fake_t3, script).unwrap();
        std::fs::set_permissions(&fake_t3, std::fs::Permissions::from_mode(0o755)).unwrap();

        let transport = AutoRegisterT3Transport::new(fake_t3, None);
        let resp = transport
            .start_thread(&AgentStartRequest {
                project_dir: project.clone(),
                message: "Build a subtractive synth".to_string(),
                ..Default::default()
            })
            .expect("auto-registered and started");
        assert_eq!(resp.thread_id, "t-ok-modules-1");
        assert!(state.is_file(), "t3 project add should have been called");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
