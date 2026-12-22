//! Agent transports for Fix Right Here: the [`AgentTransport`] contract and its T3 Code backend.
//!
//! [`T3CodeTransport`] drives a thread on the user's running T3 Code server through the `t3`
//! CLI. Everything the CLI offers for a thread is mapped here:
//!
//! | `t3 thread …` | Transport method |
//! | --- | --- |
//! | `start` (`--title`, `--generate-title`, `--provider`, `--model`, `--option`, `--worktree`, `--branch`) | [`AgentTransport::start_thread`] |
//! | `send` (queues on a busy thread, answers a waiting one) | [`AgentTransport::send_message`] |
//! | `show --messages N` | [`AgentTransport::poll_thread`] |
//! | `list --project` | [`AgentTransport::list_threads`] |
//! | `configure` | [`AgentTransport::thread_model`], [`AgentTransport::configure_thread`] |
//!
//! The CLI covers reading and messaging. Stopping a run, renaming, archiving, uploads, question
//! choices, the message queue, steering and the activity log come from the server's MCP
//! endpoint, which the transport reaches once the user approves it
//! ([`AgentTransport::begin_connect`]). The tool map is in the `t3_mcp` module. Until then,
//! attachments travel as file paths in the message, which an agent on the same machine can open.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::json::{JsonVal, parse_json};
use super::t3_client::OperatorLink;
use super::t3_mcp::{self, McpLink};

const DEFAULT_T3_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(300);
const DEFAULT_OPERATOR_TTL: Duration = Duration::from_secs(8 * 60 * 60);
const DEFAULT_MESSAGE_WINDOW: usize = 200;

/// Speaker role for a message in the Fix-Right-Here popup transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixHereMessageRole {
    User,
    Agent,
    System,
}

/// A single entry displayed in the Fix-Right-Here chat transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixHereMessage {
    pub role: FixHereMessageRole,
    pub text: String,
    /// Run (turn) the transport filed this message under, when it reports one.
    pub run_id: Option<String>,
    /// `true` while a message sent from the popup has not shown up in the thread yet.
    pub pending: bool,
}

impl FixHereMessage {
    pub fn new(role: FixHereMessageRole, text: impl Into<String>) -> Self {
        Self {
            role,
            text: text.into(),
            run_id: None,
            pending: false,
        }
    }

    pub fn user(text: impl Into<String>) -> Self {
        Self::new(FixHereMessageRole::User, text)
    }

    pub fn agent(text: impl Into<String>) -> Self {
        Self::new(FixHereMessageRole::Agent, text)
    }

    pub fn system(text: impl Into<String>) -> Self {
        Self::new(FixHereMessageRole::System, text)
    }
}

/// Provider, model and model options of a thread.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentModelSelection {
    /// Provider instance id, such as `claudeAgent` or `codex`.
    pub provider: String,
    /// Model slug.
    pub model: String,
    /// Model options as `(id, value)`, such as `("effort", "high")`.
    pub options: Vec<(String, String)>,
}

impl AgentModelSelection {
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
            options: Vec::new(),
        }
    }

    pub fn with_options(mut self, options: Vec<(String, String)>) -> Self {
        self.options = options;
        self
    }

    /// `model · provider`, the form the popup shows.
    pub fn label(&self) -> String {
        format!("{} · {}", self.model, self.provider)
    }

    /// `true` when `other` names the same provider and model, whatever its options.
    pub fn same_model(&self, other: &Self) -> bool {
        self.provider == other.provider && self.model == other.model
    }

    /// Options as editable text: `effort=high fastMode=true`.
    pub fn options_text(&self) -> String {
        self.options
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Parses `id=value` pairs separated by spaces, commas or newlines.
    pub fn parse_options(text: &str) -> Result<Vec<(String, String)>, String> {
        let mut out: Vec<(String, String)> = Vec::new();
        for token in text
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|t| !t.is_empty())
        {
            let Some((id, value)) = token.split_once('=') else {
                return Err(format!(
                    "Write options as id=value. \"{token}\" has no \"=\"."
                ));
            };
            if id.is_empty() || value.is_empty() {
                return Err(format!(
                    "Write options as id=value. \"{token}\" is missing a part."
                ));
            }
            match out.iter_mut().find(|(k, _)| k == id) {
                Some(entry) => entry.1 = value.to_string(),
                None => out.push((id.to_string(), value.to_string())),
            }
        }
        Ok(out)
    }
}

/// Git worktree a new thread should run in, instead of the project folder.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentWorktreeRequest {
    /// Branch, tag or commit to base the worktree on. Empty means the checkout's current branch.
    pub base: String,
    /// Name for the new branch. `None` lets the agent host pick one.
    pub branch: Option<String>,
}

/// Request sent to an [`AgentTransport`] when opening a brand-new fix thread.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentStartRequest {
    pub project_dir: PathBuf,
    pub title: String,
    pub message: String,
    /// Model to start with. `None` uses the transport's or the project's default.
    pub model: Option<AgentModelSelection>,
    /// Run in a new git worktree. `None` runs in `project_dir`.
    pub worktree: Option<AgentWorktreeRequest>,
    /// Ask the agent host to write a title from the message. `title` shows until it is ready.
    pub generate_title: bool,
    /// Files to upload with the message ([`AgentCapabilities::upload_attachments`]).
    pub attachments: Vec<PathBuf>,
    /// Permission mode to start in, such as `approval-required`
    /// ([`AgentCapabilities::start_modes`]). `None` keeps the host's default.
    pub runtime_mode: Option<String>,
    /// Interaction mode to start in: `default` or `plan`.
    pub interaction_mode: Option<String>,
}

/// Response returned when an [`AgentTransport`] creates a new thread.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentStartResponse {
    pub thread_id: String,
    pub link: Option<String>,
    pub initial_reply: Option<String>,
    pub status: Option<String>,
}

/// Work a thread is still waiting on after its turn, such as a subagent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentBackgroundTask {
    pub task_id: String,
    pub kind: String,
    pub description: String,
    /// Thread the task runs in, when it has one. The popup can open it.
    pub child_thread_id: Option<String>,
}

/// Polled thread state and message transcript returned by an [`AgentTransport`].
///
/// Only `thread_id`, `status` and `messages` are required. Build the rest with
/// `..Default::default()`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentThreadSnapshot {
    pub thread_id: String,
    pub status: String,
    pub waiting_for_input: bool,
    pub link: Option<String>,
    pub messages: Vec<FixHereMessage>,
    pub title: Option<String>,
    pub model: Option<AgentModelSelection>,
    pub branch: Option<String>,
    pub worktree_path: Option<PathBuf>,
    /// Permission mode, such as `full-access` or `approval-required`.
    pub runtime_mode: Option<String>,
    /// Interaction mode, such as `default` or `plan`.
    pub interaction_mode: Option<String>,
    /// Why the latest run failed, when it did.
    pub error: Option<String>,
    /// Questions or approvals the thread is waiting on.
    pub pending_request_count: usize,
    pub background_tasks: Vec<AgentBackgroundTask>,
    pub run_count: usize,
    /// Messages, tool calls and other items the thread holds. Grows while the agent works.
    pub item_count: usize,
    pub pull_request: Option<String>,
    /// Thread that started this one, for a subagent's thread.
    pub parent_thread_id: Option<String>,
    /// The thread takes no messages, as a subagent's thread does not.
    pub read_only: bool,
    pub archived: bool,
    /// The user marked the thread as done.
    pub settled: bool,
    pub pinned: bool,
    /// Hidden from the thread list until `snoozed_until`.
    pub snoozed: bool,
    /// ISO 8601 UTC time a snoozed thread comes back.
    pub snoozed_until: Option<String>,
}

/// What [`AgentTransport::organize_thread`] does to a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentThreadAction {
    Archive,
    Unarchive,
    /// Mark the thread as done.
    Settle,
    Unsettle,
    Pin,
    Unpin,
    /// Hide the thread from the list for this long.
    Snooze(Duration),
    Unsnooze,
    MarkUnread,
}

/// When a message sent with [`AgentTransport::send_with_options`] reaches the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentSendMode {
    /// As the thread's next turn, after the run in progress.
    #[default]
    NextTurn,
    /// Into the run in progress: the agent reads it between tool calls.
    Steer,
    /// Stop the run in progress and start again with this message.
    Restart,
}

/// How [`AgentTransport::send_with_options`] delivers a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AgentSendOptions {
    pub mode: AgentSendMode,
    /// Start a new agent session without the thread's earlier context. The transcript stays.
    pub fresh_context: bool,
}

/// One page of a thread's activity log.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentActivityPage {
    /// Oldest first.
    pub items: Vec<AgentActivityItem>,
    /// Pass as `before` to read the page before this one. `None` at the start of the log.
    pub earlier: Option<u64>,
}

/// One value-picking option of a model, such as `effort`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentModelOption {
    pub id: String,
    pub values: Vec<String>,
    pub default: Option<String>,
}

/// A model the agent host can run, from [`AgentTransport::model_catalog`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentModelOffer {
    /// Provider instance id, such as `claudeAgent`.
    pub provider: String,
    pub provider_label: String,
    /// Model slug.
    pub model: String,
    pub label: Option<String>,
    pub options: Vec<AgentModelOption>,
}

/// One choice of an [`AgentQuestion`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentQuestionOption {
    pub label: String,
    pub description: String,
}

/// A question the agent put to the user.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentQuestion {
    pub id: String,
    /// Short label, such as "Color".
    pub header: String,
    pub question: String,
    pub options: Vec<AgentQuestionOption>,
    pub multi_select: bool,
}

/// Questions a thread is waiting on, asked together.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentPendingRequest {
    pub request_id: String,
    pub questions: Vec<AgentQuestion>,
}

/// One answer to an [`AgentApprovalRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentApprovalOption {
    /// What [`AgentTransport::respond_approval`] takes, such as `accept` or `decline`.
    pub decision: String,
    pub label: String,
    /// What the user should know before picking it.
    pub warning: Option<String>,
}

/// A permission the agent asks for before it acts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentApprovalRequest {
    pub request_id: String,
    /// The host's kind, such as `command`, `file-change` or `file-read`.
    pub kind: String,
    /// The kind in a few words, such as "Run a command".
    pub title: String,
    /// What the agent wants to do, in the host's words: a command line, a path.
    pub prompt: String,
    /// Why the agent asks, when it said.
    pub reason: Option<String>,
    pub options: Vec<AgentApprovalOption>,
    /// A `decline` may carry a note that tells the agent what to do instead.
    pub accepts_feedback: bool,
    /// Why the request can't be answered any more, when it can't.
    pub blocked: Option<String>,
}

/// A message the agent host holds for a later turn.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentQueuedMessage {
    pub run_id: String,
    pub text: String,
    /// `text` is cut short.
    pub truncated: bool,
}

/// One entry of a thread's activity log: a message, tool call, notice and so on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentActivityItem {
    pub position: u64,
    /// The host's item type, such as `assistant_message` or `tool_call`.
    pub kind: String,
    pub status: String,
    pub title: Option<String>,
    pub text: String,
    pub run_id: Option<String>,
    /// The host's id for the entry. [`AgentTransport::activity_item_text`] takes it.
    pub item_id: Option<String>,
    /// `text` is cut short. The whole text comes from
    /// [`AgentTransport::activity_item_text`].
    pub truncated: bool,
}

/// Whether a transport needs the user to connect it before its extended features work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentConnection {
    /// Nothing to connect: the capabilities are what they are.
    #[default]
    NotNeeded,
    /// [`AgentTransport::begin_connect`] would unlock more.
    Disconnected,
    Connected,
}

/// One row of a project's thread list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AgentThreadSummary {
    pub thread_id: String,
    pub title: String,
    pub status: String,
    pub waiting_for_input: bool,
    pub link: Option<String>,
    pub model: Option<AgentModelSelection>,
    /// Who made the thread: `user`, `workflow`, and so on.
    pub created_by: Option<String>,
    pub parent_thread_id: Option<String>,
    /// ISO 8601 UTC time of the latest change.
    pub updated_at: Option<String>,
    pub background_task_count: usize,
}

/// What a transport can do beyond start, send and poll. The popup hides what is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AgentCapabilities {
    /// [`AgentTransport::poll_thread`] returns the thread's messages in order, both roles. The
    /// popup then mirrors the thread, including turns sent from another client. Without it the
    /// popup appends only the newest agent reply.
    pub full_transcript: bool,
    /// A message sent to a busy thread is kept and run as its next turn.
    pub queue_while_busy: bool,
    /// [`AgentTransport::list_threads`] works.
    pub list_threads: bool,
    /// [`AgentTransport::thread_model`] and [`AgentTransport::configure_thread`] work.
    pub configure_model: bool,
    /// [`AgentStartRequest::worktree`] is honored.
    pub worktrees: bool,
    /// [`AgentStartRequest::generate_title`] is honored.
    pub generated_titles: bool,
    /// [`AgentTransport::interrupt_thread`] works.
    pub interrupt: bool,
    /// Whether [`AgentTransport::begin_connect`] would unlock more of the flags below.
    pub connection: AgentConnection,
    /// [`AgentTransport::rename_thread`] works.
    pub rename: bool,
    /// [`AgentTransport::organize_thread`] works.
    pub organize: bool,
    /// [`AgentTransport::send_attachments`] and [`AgentStartRequest::attachments`] upload files.
    pub upload_attachments: bool,
    /// [`AgentTransport::pending_requests`] and [`AgentTransport::answer_request`] work.
    pub questions: bool,
    /// [`AgentTransport::queued_messages`], [`AgentTransport::queued_text`],
    /// [`AgentTransport::edit_queued`], [`AgentTransport::move_queued`],
    /// [`AgentTransport::cancel_queued`] and [`AgentTransport::steer_with_queued`] work.
    pub queue_control: bool,
    /// [`AgentTransport::send_with_options`] works: steer, restart and fresh context.
    pub send_modes: bool,
    /// [`AgentTransport::model_catalog`] works.
    pub model_catalog: bool,
    /// [`AgentTransport::thread_activity`] works.
    pub activity: bool,
    /// [`AgentStartRequest::runtime_mode`] and [`AgentStartRequest::interaction_mode`] are honored.
    pub start_modes: bool,
    /// Whether [`AgentTransport::open_operator_session`] would unlock `approvals` and
    /// `change_modes`.
    pub operator: AgentConnection,
    /// [`AgentTransport::pending_approvals`] and [`AgentTransport::respond_approval`] work.
    pub approvals: bool,
    /// [`AgentTransport::set_runtime_mode`] and [`AgentTransport::set_interaction_mode`] work
    /// on a thread that already runs.
    pub change_modes: bool,
}

fn unsupported(transport: &str, what: &str) -> String {
    format!("{transport} can't {what}.")
}

/// Pluggable backend transport for the Fix-Right-Here chat popup.
///
/// The default implementation is [`T3CodeTransport`], which talks to the user's running T3 Code
/// server through the `t3` CLI. Applications and tests can supply their own. Only
/// [`Self::name`], [`Self::start_thread`], [`Self::send_message`] and [`Self::poll_thread`] are
/// required; the rest default to "not supported" and are gated by [`Self::capabilities`].
///
/// Every method except [`Self::name`] may block. The popup calls them from a background thread.
pub trait AgentTransport: Send + Sync + 'static {
    fn name(&self) -> &str;
    fn start_thread(&self, req: &AgentStartRequest) -> Result<AgentStartResponse, String>;
    fn send_message(&self, thread_id: &str, message: &str) -> Result<Option<String>, String>;
    fn poll_thread(&self, thread_id: &str) -> Result<AgentThreadSnapshot, String>;

    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities::default()
    }

    /// Used to initialize the worktree switch. Override when probing all capabilities
    /// would block startup on a server or subprocess.
    fn supports_worktrees(&self) -> bool {
        self.capabilities().worktrees
    }

    /// Threads of the project that holds `project_dir`, newest first.
    fn list_threads(&self, _project_dir: &Path) -> Result<Vec<AgentThreadSummary>, String> {
        Err(unsupported(self.name(), "list threads"))
    }

    /// Provider, model and options of `thread_id`.
    fn thread_model(&self, _thread_id: &str) -> Result<AgentModelSelection, String> {
        Err(unsupported(self.name(), "read a thread's model"))
    }

    /// Changes the model of `thread_id` and returns what the thread now uses.
    fn configure_thread(
        &self,
        _thread_id: &str,
        _selection: &AgentModelSelection,
    ) -> Result<AgentModelSelection, String> {
        Err(unsupported(self.name(), "change a thread's model"))
    }

    /// Stops the run in progress on `thread_id`.
    fn interrupt_thread(&self, _thread_id: &str) -> Result<(), String> {
        Err(unsupported(self.name(), "stop a run"))
    }

    /// Starts connecting ([`AgentConnection::Disconnected`]) and returns the page the user
    /// approves the connection on. Follow it with [`Self::finish_connect`].
    fn begin_connect(&self) -> Result<String, String> {
        Err(unsupported(self.name(), "be connected"))
    }

    /// Waits until the user approves or declines the page from [`Self::begin_connect`].
    fn finish_connect(&self) -> Result<(), String> {
        Err(unsupported(self.name(), "be connected"))
    }

    /// Ends a [`Self::finish_connect`] that is still waiting.
    fn cancel_connect(&self) {}

    /// Drops the connection and revokes its credential.
    fn disconnect(&self) -> Result<(), String> {
        Err(unsupported(self.name(), "be disconnected"))
    }

    /// Renames `thread_id`. `None` asks the agent host to write a new title.
    fn rename_thread(&self, _thread_id: &str, _title: Option<&str>) -> Result<(), String> {
        Err(unsupported(self.name(), "rename a thread"))
    }

    fn organize_thread(&self, _thread_id: &str, _action: AgentThreadAction) -> Result<(), String> {
        Err(unsupported(self.name(), "archive or settle a thread"))
    }

    /// Sends `message` to `thread_id` with `files` uploaded as attachments.
    fn send_attachments(
        &self,
        _thread_id: &str,
        _message: &str,
        _files: &[PathBuf],
    ) -> Result<(), String> {
        Err(unsupported(self.name(), "upload attachments"))
    }

    /// The questions `thread_id` is waiting on.
    fn pending_requests(&self, _thread_id: &str) -> Result<Vec<AgentPendingRequest>, String> {
        Err(unsupported(self.name(), "read a thread's questions"))
    }

    /// Answers a request. `answers` pairs each [`AgentQuestion::id`] with the picked labels.
    fn answer_request(
        &self,
        _thread_id: &str,
        _request_id: &str,
        _answers: &[(String, Vec<String>)],
    ) -> Result<(), String> {
        Err(unsupported(self.name(), "answer a question"))
    }

    /// Messages the agent host holds for later turns of `thread_id`, in send order.
    fn queued_messages(&self, _thread_id: &str) -> Result<Vec<AgentQueuedMessage>, String> {
        Err(unsupported(self.name(), "read a thread's queue"))
    }

    fn cancel_queued(&self, _thread_id: &str, _run_id: &str) -> Result<(), String> {
        Err(unsupported(self.name(), "cancel a queued message"))
    }

    /// The whole text of a queued message; [`AgentQueuedMessage::text`] may be cut short.
    fn queued_text(&self, _thread_id: &str, _run_id: &str) -> Result<String, String> {
        Err(unsupported(self.name(), "read a queued message"))
    }

    /// Replaces the text of a queued message. Its attachments stay.
    fn edit_queued(&self, _thread_id: &str, _run_id: &str, _text: &str) -> Result<(), String> {
        Err(unsupported(self.name(), "edit a queued message"))
    }

    /// Moves a queued message to just before `before`, or to the end of the queue for `None`.
    fn move_queued(
        &self,
        _thread_id: &str,
        _run_id: &str,
        _before: Option<&str>,
    ) -> Result<(), String> {
        Err(unsupported(self.name(), "reorder queued messages"))
    }

    /// Hands a queued message to the run in progress now, instead of after it.
    fn steer_with_queued(&self, _thread_id: &str, _run_id: &str) -> Result<(), String> {
        Err(unsupported(self.name(), "steer a run"))
    }

    /// Sends `message` the way `options` says: into the run in progress, as a restart, or
    /// with a fresh agent context.
    fn send_with_options(
        &self,
        _thread_id: &str,
        _message: &str,
        _options: AgentSendOptions,
    ) -> Result<(), String> {
        Err(unsupported(self.name(), "steer or restart a run"))
    }

    /// Up to `limit` entries of the thread's activity log: the latest ones, or with `before`
    /// the ones just before that position ([`AgentActivityPage::earlier`]).
    fn thread_activity(
        &self,
        _thread_id: &str,
        _limit: usize,
        _before: Option<u64>,
    ) -> Result<AgentActivityPage, String> {
        Err(unsupported(self.name(), "read a thread's activity"))
    }

    /// The whole text of one activity entry ([`AgentActivityItem::item_id`]), for an entry
    /// whose text arrived cut short.
    fn activity_item_text(&self, _thread_id: &str, _item_id: &str) -> Result<String, String> {
        Err(unsupported(self.name(), "read a whole activity entry"))
    }

    /// Every model the agent host can run now, with the options each takes.
    fn model_catalog(&self) -> Result<Vec<AgentModelOffer>, String> {
        Err(unsupported(self.name(), "list its models"))
    }

    /// Opens the session approvals and mode changes go through
    /// ([`AgentCapabilities::operator`]). The popup calls it only when the user asks.
    fn open_operator_session(&self) -> Result<(), String> {
        Err(unsupported(self.name(), "take approvals here"))
    }

    /// Ends the session from [`Self::open_operator_session`] and revokes its credential.
    fn close_operator_session(&self) -> Result<(), String> {
        Err(unsupported(self.name(), "take approvals here"))
    }

    /// When the open operator session ends by itself, as an ISO 8601 time.
    fn operator_session_expiry(&self) -> Option<String> {
        None
    }

    /// The permissions `thread_id` is waiting on.
    fn pending_approvals(&self, _thread_id: &str) -> Result<Vec<AgentApprovalRequest>, String> {
        Err(unsupported(self.name(), "list approvals"))
    }

    /// Answers a permission request with one of its [`AgentApprovalOption::decision`]s.
    /// `feedback` goes with a decline of a request that
    /// [accepts it](AgentApprovalRequest::accepts_feedback).
    fn respond_approval(
        &self,
        _thread_id: &str,
        _request_id: &str,
        _decision: &str,
        _feedback: Option<&str>,
    ) -> Result<(), String> {
        Err(unsupported(self.name(), "answer approvals"))
    }

    /// Changes the permission mode of `thread_id`, such as `approval-required` or
    /// `full-access`.
    fn set_runtime_mode(&self, _thread_id: &str, _mode: &str) -> Result<(), String> {
        Err(unsupported(self.name(), "change a thread's permissions"))
    }

    /// Changes the interaction mode of `thread_id`: `plan` or `default`.
    fn set_interaction_mode(&self, _thread_id: &str, _mode: &str) -> Result<(), String> {
        Err(unsupported(self.name(), "change a thread's plan mode"))
    }
}

/// Default [`AgentTransport`] backed by the user's local **T3 Code** instance (`t3` CLI).
#[derive(Debug, Clone)]
pub struct T3CodeTransport {
    pub binary: PathBuf,
    pub t3_home: Option<PathBuf>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub options: Vec<String>,
    pub worktree_base: Option<String>,
    pub worktree_branch: Option<String>,
    pub timeout: Duration,
    /// How many of the latest messages each poll reads.
    pub message_window: usize,
    /// The T3 Code server, such as `http://127.0.0.1:3773`. `None` reads it from the running
    /// server's `userdata/server-runtime.json`.
    pub origin: Option<String>,
    /// Name the user sees when approving the connection in T3 Code.
    pub client_name: String,
    /// Where the access token is kept between runs, readable by the user only. `None` keeps
    /// it in memory, so each run of the app connects again.
    pub credential_file: Option<PathBuf>,
    /// How long [`AgentTransport::finish_connect`] waits for the user's approval.
    pub connect_timeout: Duration,
    /// How long a session from [`AgentTransport::open_operator_session`] lasts before T3 Code
    /// ends it.
    pub operator_ttl: Duration,
    thread_subcommands: Arc<OnceLock<Vec<String>>>,
    pub(super) link: Arc<Mutex<McpLink>>,
    pub(super) connect_cancel: Arc<AtomicBool>,
    pub(super) operator: Arc<Mutex<OperatorLink>>,
}

impl Default for T3CodeTransport {
    fn default() -> Self {
        Self {
            binary: default_t3_binary_path(),
            t3_home: std::env::var_os("T3CODE_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            provider: std::env::var("GEDK_T3_PROVIDER")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            model: std::env::var("GEDK_T3_MODEL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            options: Vec::new(),
            worktree_base: None,
            worktree_branch: None,
            timeout: DEFAULT_T3_TIMEOUT,
            message_window: DEFAULT_MESSAGE_WINDOW,
            origin: std::env::var("GEDK_T3_ORIGIN")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            client_name: "gedk Fix Right Here".to_string(),
            credential_file: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            operator_ttl: DEFAULT_OPERATOR_TTL,
            thread_subcommands: Arc::new(OnceLock::new()),
            link: Arc::new(Mutex::new(McpLink::default())),
            connect_cancel: Arc::new(AtomicBool::new(false)),
            operator: Arc::new(Mutex::new(OperatorLink::default())),
        }
    }
}

impl T3CodeTransport {
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            ..Self::default()
        }
    }

    pub fn with_t3_home(mut self, home: Option<PathBuf>) -> Self {
        self.t3_home = home;
        self
    }

    pub fn with_model(mut self, provider: impl Into<String>, model: impl Into<String>) -> Self {
        self.provider = Some(provider.into());
        self.model = Some(model.into());
        self
    }

    pub fn with_worktree(mut self, base: impl Into<String>, branch: Option<String>) -> Self {
        self.worktree_base = Some(base.into());
        self.worktree_branch = branch;
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_message_window(mut self, messages: usize) -> Self {
        self.message_window = messages.max(1);
        self
    }

    /// Sets the T3 Code server to connect to, such as `http://127.0.0.1:3773`.
    pub fn with_origin(mut self, origin: impl Into<String>) -> Self {
        self.origin = Some(origin.into());
        self
    }

    /// Sets the name the user sees when approving the connection in T3 Code.
    pub fn with_client_name(mut self, name: impl Into<String>) -> Self {
        self.client_name = name.into();
        self
    }

    /// Keeps the access token in `path` between runs. The file is created readable by the
    /// user only; disconnecting deletes it.
    pub fn with_credential_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.credential_file = Some(path.into());
        self
    }

    /// Sets how long connecting waits for the user's approval. Default: five minutes.
    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// Sets how long the session for approvals and mode changes lasts once the user allows
    /// it. Default: eight hours. T3 Code ends it then; the user allows it again.
    pub fn with_operator_ttl(mut self, ttl: Duration) -> Self {
        self.operator_ttl = ttl;
        self
    }

    /// Runs `t3 <args>`, writing `stdin` to the child when given, and returns trimmed stdout.
    pub(super) fn run_t3(&self, args: &[String], stdin: Option<&str>) -> Result<String, String> {
        let mut cmd = Command::new(&self.binary);
        cmd.args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(ref home) = self.t3_home {
            cmd.env("T3CODE_HOME", home);
        }
        // A binary that is being written (an update in progress) refuses to start for a moment.
        let mut attempts = 0;
        let spawned = loop {
            match cmd.spawn() {
                Err(err)
                    if err.kind() == std::io::ErrorKind::ExecutableFileBusy && attempts < 20 =>
                {
                    attempts += 1;
                    std::thread::sleep(Duration::from_millis(10));
                }
                other => break other,
            }
        };
        let mut child = spawned.map_err(|err| {
            format!(
                "Can't start the T3 Code CLI at {}: {err}. Install T3 Code, or set T3CODE_CLI_PATH to its location.",
                self.binary.display()
            )
        })?;
        // Feed stdin and drain stdout and stderr on their own threads, so neither a long message
        // nor a JSON reply past the 64 KiB OS pipe buffer can deadlock `try_wait`.
        let stdin_writer = match (child.stdin.take(), stdin) {
            (Some(mut pipe), Some(payload)) => {
                let payload = payload.to_string();
                Some(std::thread::spawn(move || {
                    let _ = pipe.write_all(payload.as_bytes());
                }))
            }
            _ => None,
        };
        let stdout_reader = child.stdout.take().map(|mut pipe| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                buf
            })
        });
        let stderr_reader = child.stderr.take().map(|mut pipe| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                buf
            })
        });
        let deadline = Instant::now() + self.timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if let Some(writer) = stdin_writer {
                        let _ = writer.join();
                    }
                    let stdout_bytes = stdout_reader
                        .and_then(|h| h.join().ok())
                        .unwrap_or_default();
                    let stderr_bytes = stderr_reader
                        .and_then(|h| h.join().ok())
                        .unwrap_or_default();
                    let stdout = String::from_utf8_lossy(&stdout_bytes).trim().to_string();
                    let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
                    if status.success() {
                        return Ok(stdout);
                    }
                    let detail = if !stderr.is_empty() {
                        stderr.lines().next().unwrap_or(&stderr).to_string()
                    } else if !stdout.is_empty() {
                        stdout.lines().next().unwrap_or(&stdout).to_string()
                    } else {
                        format!("exit status {status}")
                    };
                    return Err(describe_cli_failure(&detail));
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(format!(
                            "t3 command timed out after {}s",
                            self.timeout.as_secs()
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("Error waiting for T3 Code CLI: {err}"));
                }
            }
        }
    }

    pub(super) fn push_base_dir(&self, args: &mut Vec<String>) {
        if let Some(ref home) = self.t3_home {
            args.push("--base-dir".to_string());
            args.push(home.display().to_string());
        }
    }

    /// Builds `t3 thread start` arguments. The message itself goes to stdin (`-`), so text of
    /// any length or one that starts with `-` reaches the agent unchanged.
    fn build_start_args(
        &self,
        req: &AgentStartRequest,
        model: Option<&AgentModelSelection>,
        worktree: Option<&AgentWorktreeRequest>,
    ) -> Vec<String> {
        let mut args = vec!["thread".to_string(), "start".to_string()];
        self.push_base_dir(&mut args);
        if !req.title.trim().is_empty() {
            args.push("--title".to_string());
            args.push(req.title.trim().to_string());
        }
        if req.generate_title {
            args.push("--generate-title".to_string());
        }
        if let Some(selection) =
            model.filter(|m| !m.provider.trim().is_empty() && !m.model.trim().is_empty())
        {
            push_model_args(&mut args, selection);
        }
        if let Some(wt) = worktree.filter(|w| !w.base.trim().is_empty()) {
            args.push("--worktree".to_string());
            args.push(wt.base.trim().to_string());
            if let Some(br) = wt.branch.as_deref().filter(|s| !s.trim().is_empty()) {
                args.push("--branch".to_string());
                args.push(br.trim().to_string());
            }
        }
        args.push("--json".to_string());
        args.push(req.project_dir.display().to_string());
        args.push("-".to_string());
        args
    }

    /// Model this transport was built with (`with_model` or the `GEDK_T3_*` variables).
    fn configured_model(&self) -> Option<AgentModelSelection> {
        let provider = self.provider.as_deref().map(str::trim).unwrap_or("");
        let model = self.model.as_deref().map(str::trim).unwrap_or("");
        if provider.is_empty() || model.is_empty() {
            return None;
        }
        let options = self
            .options
            .iter()
            .filter_map(|opt| opt.trim().split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Some(AgentModelSelection::new(provider, model).with_options(options))
    }

    fn configured_worktree(&self) -> Option<AgentWorktreeRequest> {
        let base = self.worktree_base.as_deref().map(str::trim).unwrap_or("");
        if base.is_empty() {
            return None;
        }
        Some(AgentWorktreeRequest {
            base: base.to_string(),
            branch: self.worktree_branch.clone(),
        })
    }

    /// Queries `t3 thread list` for `project_dir` (then default scope) to infer the most recent
    /// `(providerInstanceId, model)` pair used in T3 Code.
    pub fn infer_recent_model(&self, project_dir: &Path) -> Option<(String, String)> {
        let mut proj_args = vec!["thread".to_string(), "list".to_string()];
        self.push_base_dir(&mut proj_args);
        proj_args.push("--project".to_string());
        proj_args.push(project_dir.display().to_string());
        proj_args.push("--json".to_string());
        if let Ok(stdout) = self.run_t3(&proj_args, None)
            && let Some(found) = parse_recent_thread_model(&stdout)
        {
            return Some(found);
        }

        let mut fallback_args = vec!["thread".to_string(), "list".to_string()];
        self.push_base_dir(&mut fallback_args);
        fallback_args.push("--json".to_string());
        if let Ok(stdout) = self.run_t3(&fallback_args, None)
            && let Some(found) = parse_recent_thread_model(&stdout)
        {
            return Some(found);
        }
        None
    }

    /// Subcommands `t3 thread` offers, read once from `t3 thread --help`.
    fn thread_subcommands(&self) -> &[String] {
        self.thread_subcommands.get_or_init(|| {
            let args = vec!["thread".to_string(), "--help".to_string()];
            self.run_t3(&args, None)
                .map(|help| parse_help_subcommands(&help))
                .unwrap_or_default()
        })
    }
}

/// Turns the CLI's first error line into the popup's message. A missing thread gets its own
/// wording: the CLI's text goes on to name agent tools the reader does not have.
fn describe_cli_failure(detail: &str) -> String {
    if detail.starts_with("The thread was not found") {
        return "T3 Code no longer has this thread. Start a new one, or pick another in Threads."
            .to_string();
    }
    format!("t3 command failed: {detail}")
}

fn push_model_args(args: &mut Vec<String>, selection: &AgentModelSelection) {
    args.push("--provider".to_string());
    args.push(selection.provider.trim().to_string());
    args.push("--model".to_string());
    args.push(selection.model.trim().to_string());
    for (id, value) in &selection.options {
        if !id.trim().is_empty() && !value.trim().is_empty() {
            args.push("--option".to_string());
            args.push(format!("{}={}", id.trim(), value.trim()));
        }
    }
}

/// Current branch of `dir`, or its commit when `HEAD` is detached.
fn current_git_ref(dir: &Path) -> Option<String> {
    let run = |args: &[&str]| -> Option<String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!text.is_empty()).then_some(text)
    };
    match run(&["rev-parse", "--abbrev-ref", "HEAD"]) {
        Some(branch) if branch != "HEAD" => Some(branch),
        _ => run(&["rev-parse", "HEAD"]),
    }
}

impl AgentTransport for T3CodeTransport {
    fn supports_worktrees(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "T3 Code"
    }

    fn start_thread(&self, req: &AgentStartRequest) -> Result<AgentStartResponse, String> {
        let explicit_model = req.model.clone().or_else(|| self.configured_model());
        let mut worktree = req.worktree.clone().or_else(|| self.configured_worktree());
        if let Some(wt) = worktree.as_mut()
            && wt.base.trim().is_empty()
        {
            wt.base = current_git_ref(&req.project_dir).ok_or_else(|| {
                format!(
                    "Can't read the current git branch of {}. A worktree needs a branch, tag or commit to start from.",
                    req.project_dir.display()
                )
            })?;
        }
        let needs_launch = !req.attachments.is_empty()
            || req.runtime_mode.is_some()
            || req.interaction_mode.is_some();
        if needs_launch {
            // The CLI takes neither files nor modes; the MCP launch tool does.
            if !self.has_tool(t3_mcp::TOOL_LAUNCH) {
                return Err(
                    "Attachments and modes need the T3 Code connection. Connect in Settings."
                        .to_string(),
                );
            }
            return self.mcp_launch(req, explicit_model.as_ref(), worktree.as_ref());
        }
        let args = self.build_start_args(req, explicit_model.as_ref(), worktree.as_ref());

        match self.run_t3(&args, Some(&req.message)) {
            Ok(stdout) => parse_t3_start_response(&stdout),
            Err(err) if explicit_model.is_none() && needs_model_selection_error(&err) => {
                if let Some((inferred_provider, inferred_model)) =
                    self.infer_recent_model(&req.project_dir)
                {
                    let inferred = AgentModelSelection::new(inferred_provider, inferred_model);
                    let retry_args = self.build_start_args(req, Some(&inferred), worktree.as_ref());
                    let stdout = self.run_t3(&retry_args, Some(&req.message))?;
                    parse_t3_start_response(&stdout)
                } else {
                    Err(format!(
                        "{err} Set a default model for this project in T3 Code, or set GEDK_T3_PROVIDER and GEDK_T3_MODEL."
                    ))
                }
            }
            Err(err) if is_unknown_project_error(&err) => Err(format!(
                "{err} Add the folder first: t3 project add {}",
                req.project_dir.display()
            )),
            Err(err) => Err(err),
        }
    }

    fn send_message(&self, thread_id: &str, message: &str) -> Result<Option<String>, String> {
        let mut args = vec!["thread".to_string(), "send".to_string()];
        self.push_base_dir(&mut args);
        args.push("--json".to_string());
        args.push(thread_id.to_string());
        args.push("-".to_string());
        let _stdout = self.run_t3(&args, Some(message))?;
        Ok(None)
    }

    fn poll_thread(&self, thread_id: &str) -> Result<AgentThreadSnapshot, String> {
        let mut args = vec!["thread".to_string(), "show".to_string()];
        self.push_base_dir(&mut args);
        args.push("--messages".to_string());
        args.push(self.message_window.max(1).to_string());
        args.push("--json".to_string());
        args.push(thread_id.to_string());
        let stdout = self.run_t3(&args, None)?;
        parse_t3_show_response(thread_id, &stdout)
    }

    fn capabilities(&self) -> AgentCapabilities {
        let tools = self.mcp_tools();
        let operator = self.operator_open();
        let has = |tool: &str| {
            tools
                .as_ref()
                .is_some_and(|tools| tools.iter().any(|t| t == tool))
        };
        AgentCapabilities {
            full_transcript: true,
            queue_while_busy: true,
            list_threads: true,
            configure_model: true,
            worktrees: true,
            generated_titles: true,
            interrupt: has(t3_mcp::TOOL_INTERRUPT)
                || self
                    .thread_subcommands()
                    .iter()
                    .any(|cmd| cmd == "interrupt"),
            connection: if tools.is_some() {
                AgentConnection::Connected
            } else {
                AgentConnection::Disconnected
            },
            rename: has(t3_mcp::TOOL_UPDATE),
            organize: has(t3_mcp::TOOL_ORGANIZE),
            upload_attachments: has(t3_mcp::TOOL_PREPARE_UPLOAD)
                && has(t3_mcp::TOOL_SEND_ATTACHMENTS),
            questions: has(t3_mcp::TOOL_PENDING_REQUEST),
            queue_control: has(t3_mcp::TOOL_QUEUE) && has(t3_mcp::TOOL_READ),
            send_modes: has(t3_mcp::TOOL_SEND),
            model_catalog: has(t3_mcp::TOOL_CATALOG),
            activity: has(t3_mcp::TOOL_READ),
            start_modes: has(t3_mcp::TOOL_LAUNCH) && has(t3_mcp::TOOL_PROJECT_LIST),
            operator: if operator {
                AgentConnection::Connected
            } else {
                AgentConnection::Disconnected
            },
            approvals: operator,
            change_modes: operator,
        }
    }

    fn list_threads(&self, project_dir: &Path) -> Result<Vec<AgentThreadSummary>, String> {
        let mut args = vec!["thread".to_string(), "list".to_string()];
        self.push_base_dir(&mut args);
        args.push("--project".to_string());
        args.push(project_dir.display().to_string());
        args.push("--json".to_string());
        let stdout = self.run_t3(&args, None)?;
        parse_t3_list_response(&stdout)
    }

    fn thread_model(&self, thread_id: &str) -> Result<AgentModelSelection, String> {
        let mut args = vec!["thread".to_string(), "configure".to_string()];
        self.push_base_dir(&mut args);
        args.push("--json".to_string());
        args.push(thread_id.to_string());
        let stdout = self.run_t3(&args, None)?;
        parse_t3_configure_response(&stdout)
    }

    fn configure_thread(
        &self,
        thread_id: &str,
        selection: &AgentModelSelection,
    ) -> Result<AgentModelSelection, String> {
        if selection.provider.trim().is_empty() || selection.model.trim().is_empty() {
            return Err("Pick a provider and a model.".to_string());
        }
        let mut args = vec!["thread".to_string(), "configure".to_string()];
        self.push_base_dir(&mut args);
        push_model_args(&mut args, selection);
        args.push("--json".to_string());
        args.push(thread_id.to_string());
        let stdout = self.run_t3(&args, None)?;
        // Older CLIs print nothing useful after a change, so fall back to reading it again.
        parse_t3_configure_response(&stdout).or_else(|_| self.thread_model(thread_id))
    }

    fn interrupt_thread(&self, thread_id: &str) -> Result<(), String> {
        if self.has_tool(t3_mcp::TOOL_INTERRUPT) {
            return self.mcp_interrupt(thread_id);
        }
        if !self
            .thread_subcommands()
            .iter()
            .any(|cmd| cmd == "interrupt")
        {
            return Err(
                "Stopping a run needs the T3 Code connection. Connect in Settings.".to_string(),
            );
        }
        let mut args = vec!["thread".to_string(), "interrupt".to_string()];
        self.push_base_dir(&mut args);
        args.push(thread_id.to_string());
        self.run_t3(&args, None).map(|_| ())
    }

    fn begin_connect(&self) -> Result<String, String> {
        self.mcp_begin_connect()
    }

    fn finish_connect(&self) -> Result<(), String> {
        self.mcp_finish_connect()
    }

    fn cancel_connect(&self) {
        self.mcp_cancel_connect();
    }

    fn disconnect(&self) -> Result<(), String> {
        self.mcp_disconnect();
        Ok(())
    }

    fn rename_thread(&self, thread_id: &str, title: Option<&str>) -> Result<(), String> {
        self.mcp_rename(thread_id, title)
    }

    fn organize_thread(&self, thread_id: &str, action: AgentThreadAction) -> Result<(), String> {
        self.mcp_organize(thread_id, action)
    }

    fn send_attachments(
        &self,
        thread_id: &str,
        message: &str,
        files: &[PathBuf],
    ) -> Result<(), String> {
        self.mcp_send_attachments(thread_id, message, files)
    }

    fn pending_requests(&self, thread_id: &str) -> Result<Vec<AgentPendingRequest>, String> {
        self.mcp_pending_requests(thread_id)
    }

    fn open_operator_session(&self) -> Result<(), String> {
        self.operator_begin()
    }

    fn close_operator_session(&self) -> Result<(), String> {
        self.operator_end();
        Ok(())
    }

    fn operator_session_expiry(&self) -> Option<String> {
        self.operator_expiry()
    }

    fn pending_approvals(&self, thread_id: &str) -> Result<Vec<AgentApprovalRequest>, String> {
        self.client_pending_approvals(thread_id)
    }

    fn respond_approval(
        &self,
        thread_id: &str,
        request_id: &str,
        decision: &str,
        feedback: Option<&str>,
    ) -> Result<(), String> {
        self.client_respond_approval(thread_id, request_id, decision, feedback)
    }

    fn set_runtime_mode(&self, thread_id: &str, mode: &str) -> Result<(), String> {
        self.client_set_runtime_mode(thread_id, mode)
    }

    fn set_interaction_mode(&self, thread_id: &str, mode: &str) -> Result<(), String> {
        self.client_set_interaction_mode(thread_id, mode)
    }

    fn answer_request(
        &self,
        thread_id: &str,
        request_id: &str,
        answers: &[(String, Vec<String>)],
    ) -> Result<(), String> {
        self.mcp_answer_request(thread_id, request_id, answers)
    }

    fn queued_messages(&self, thread_id: &str) -> Result<Vec<AgentQueuedMessage>, String> {
        self.mcp_queued_messages(thread_id)
    }

    fn cancel_queued(&self, thread_id: &str, run_id: &str) -> Result<(), String> {
        self.mcp_cancel_queued(thread_id, run_id)
    }

    fn queued_text(&self, thread_id: &str, run_id: &str) -> Result<String, String> {
        self.mcp_queued_text(thread_id, run_id)
    }

    fn edit_queued(&self, thread_id: &str, run_id: &str, text: &str) -> Result<(), String> {
        self.mcp_edit_queued(thread_id, run_id, text)
    }

    fn move_queued(
        &self,
        thread_id: &str,
        run_id: &str,
        before: Option<&str>,
    ) -> Result<(), String> {
        self.mcp_move_queued(thread_id, run_id, before)
    }

    fn steer_with_queued(&self, thread_id: &str, run_id: &str) -> Result<(), String> {
        self.mcp_steer_with_queued(thread_id, run_id)
    }

    fn send_with_options(
        &self,
        thread_id: &str,
        message: &str,
        options: AgentSendOptions,
    ) -> Result<(), String> {
        self.mcp_send(thread_id, message, options)
    }

    fn thread_activity(
        &self,
        thread_id: &str,
        limit: usize,
        before: Option<u64>,
    ) -> Result<AgentActivityPage, String> {
        self.mcp_activity(thread_id, limit, before)
    }

    fn activity_item_text(&self, thread_id: &str, item_id: &str) -> Result<String, String> {
        self.mcp_activity_item_text(thread_id, item_id)
    }

    fn model_catalog(&self) -> Result<Vec<AgentModelOffer>, String> {
        self.mcp_model_catalog()
    }
}

/// Resolves the default `t3` CLI binary path (`$T3CODE_CLI_PATH`, `~/.t3/bin/t3`, or `t3` on `PATH`).
pub fn default_t3_binary_path() -> PathBuf {
    if let Some(p) = std::env::var_os("T3CODE_CLI_PATH").filter(|v| !v.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(home).join(".t3/bin/t3");
        if candidate.exists() {
            return candidate;
        }
    }
    PathBuf::from("t3")
}

pub(super) fn needs_model_selection_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("modelselection") || lower.contains("no default model")
}

fn is_unknown_project_error(err: &str) -> bool {
    err.to_ascii_lowercase()
        .contains("no t3 code project matches")
}

/// First word of each line under the `SUBCOMMANDS` heading of a `t3 … --help` page.
fn parse_help_subcommands(help: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_section = false;
    for line in help.lines() {
        let trimmed = line.trim();
        if !line.starts_with(' ') && !trimmed.is_empty() {
            in_section = trimmed == "SUBCOMMANDS";
            continue;
        }
        if in_section && let Some(name) = trimmed.split_whitespace().next() {
            out.push(name.to_string());
        }
    }
    out
}

fn thread_items(val: &JsonVal) -> Option<&[JsonVal]> {
    val.as_array()
        .or_else(|| val.get("threads").and_then(JsonVal::as_array))
}

fn model_of(item: &JsonVal) -> Option<AgentModelSelection> {
    let provider = item
        .str_field("providerInstanceId")
        .or_else(|| item.str_field("instanceId"))
        .or_else(|| item.str_field("provider"))?;
    let model = item.str_field("model")?;
    Some(AgentModelSelection::new(provider, model))
}

fn parse_recent_thread_model(stdout: &str) -> Option<(String, String)> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val = parse_json(trimmed).ok()?;
    let items = thread_items(&val)?;

    let mut fallback: Option<(String, String)> = None;
    for item in items {
        if let Some(selection) = model_of(item) {
            let pair = (selection.provider, selection.model);
            if item.str_field("createdBy") == Some("user") {
                return Some(pair);
            }
            if fallback.is_none() {
                fallback = Some(pair);
            }
        }
    }
    fallback
}

fn parse_t3_start_response(stdout: &str) -> Result<AgentStartResponse, String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err("t3 thread start returned empty output".to_string());
    }
    let val =
        parse_json(trimmed).map_err(|err| format!("invalid JSON from t3 thread start ({err})"))?;
    let thread_obj = val.get("thread");
    let thread_id = val
        .str_field("threadId")
        .or_else(|| val.str_field("thread_id"))
        .or_else(|| val.str_field("id"))
        .or_else(|| thread_obj.and_then(|t| t.str_field("threadId").or_else(|| t.str_field("id"))))
        .ok_or_else(|| "t3 thread start JSON did not include threadId".to_string())?
        .to_string();

    let link = val
        .str_field("link")
        .or_else(|| thread_obj.and_then(|t| t.str_field("link")))
        .map(str::to_string);

    let status = val
        .str_field("status")
        .or_else(|| thread_obj.and_then(|t| t.str_field("status")))
        .map(str::to_string);

    let initial_reply = val.str_field("reply").map(str::to_string);

    Ok(AgentStartResponse {
        thread_id,
        link,
        initial_reply,
        status,
    })
}

fn count_field(obj: &JsonVal, key: &str) -> usize {
    obj.get(key)
        .and_then(JsonVal::as_f64)
        .filter(|n| *n >= 0.0)
        .map(|n| n as usize)
        .unwrap_or(0)
}

fn background_tasks_of(obj: &JsonVal) -> Vec<AgentBackgroundTask> {
    obj.get("pendingBackgroundTasks")
        .and_then(JsonVal::as_array)
        .unwrap_or(&[])
        .iter()
        .map(|task| AgentBackgroundTask {
            task_id: task.str_field("taskId").unwrap_or("").to_string(),
            kind: task.str_field("kind").unwrap_or("task").to_string(),
            description: task.str_field("description").unwrap_or("").to_string(),
            child_thread_id: task
                .str_field("childThreadId")
                .filter(|id| !id.is_empty())
                .map(str::to_string),
        })
        .collect()
}

fn error_text(val: &JsonVal) -> Option<String> {
    match val {
        JsonVal::Str(s) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
        JsonVal::Object(_) => val
            .str_field("message")
            .or_else(|| val.str_field("error"))
            .or_else(|| val.str_field("detail"))
            .map(str::to_string),
        _ => None,
    }
}

fn pull_request_text(val: &JsonVal) -> Option<String> {
    match val {
        JsonVal::Str(s) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
        JsonVal::Object(_) => val
            .str_field("url")
            .or_else(|| val.str_field("link"))
            .map(str::to_string)
            .or_else(|| {
                val.get("number")
                    .and_then(JsonVal::scalar_to_string)
                    .map(|n| format!("#{n}"))
            }),
        _ => None,
    }
}

fn parse_t3_show_response(
    fallback_thread_id: &str,
    stdout: &str,
) -> Result<AgentThreadSnapshot, String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err("t3 thread show returned empty output".to_string());
    }
    let val =
        parse_json(trimmed).map_err(|err| format!("invalid JSON from t3 thread show ({err})"))?;
    let thread_obj = val.get("thread").unwrap_or(&val);
    let thread_id = thread_obj
        .str_field("threadId")
        .or_else(|| thread_obj.str_field("id"))
        .unwrap_or(fallback_thread_id)
        .to_string();
    let status = thread_obj
        .str_field("status")
        .unwrap_or("running")
        .to_string();
    let pending_request_count = count_field(thread_obj, "pendingRequestCount");
    let waiting_for_input = thread_obj
        .get("waitingForInput")
        .and_then(JsonVal::as_bool)
        .unwrap_or(false)
        || pending_request_count > 0;

    let mut messages = Vec::new();
    if let Some(arr) = val.get("messages").and_then(JsonVal::as_array) {
        for item in arr {
            let role_str = item.get("role").and_then(JsonVal::as_str).unwrap_or("");
            let text = item
                .get("text")
                .or_else(|| item.get("content"))
                .and_then(JsonVal::as_str)
                .unwrap_or("")
                .trim();
            if text.is_empty() {
                continue;
            }
            let role = match role_str {
                "assistant" | "agent" => FixHereMessageRole::Agent,
                "user" => FixHereMessageRole::User,
                _ => FixHereMessageRole::System,
            };
            messages.push(FixHereMessage {
                role,
                text: text.to_string(),
                run_id: item.str_field("runId").map(str::to_string),
                pending: false,
            });
        }
    }

    Ok(AgentThreadSnapshot {
        thread_id,
        status,
        waiting_for_input,
        link: thread_obj.str_field("link").map(str::to_string),
        messages,
        title: thread_obj.str_field("title").map(str::to_string),
        model: model_of(thread_obj),
        branch: thread_obj.str_field("branch").map(str::to_string),
        worktree_path: thread_obj.str_field("worktreePath").map(PathBuf::from),
        runtime_mode: thread_obj.str_field("runtimeMode").map(str::to_string),
        interaction_mode: thread_obj.str_field("interactionMode").map(str::to_string),
        error: val
            .get("error")
            .and_then(error_text)
            .or_else(|| thread_obj.get("error").and_then(error_text)),
        pending_request_count,
        background_tasks: background_tasks_of(thread_obj),
        run_count: count_field(thread_obj, "runCount"),
        item_count: count_field(thread_obj, "itemCount"),
        pull_request: thread_obj
            .get("linkedPullRequest")
            .and_then(pull_request_text),
        parent_thread_id: thread_obj
            .str_field("parentThreadId")
            .filter(|id| !id.is_empty())
            .map(str::to_string),
        read_only: thread_obj
            .get("readOnly")
            .and_then(JsonVal::as_bool)
            .unwrap_or(false),
        archived: thread_obj.get("archived").and_then(JsonVal::as_bool) == Some(true),
        settled: thread_obj.get("settled").and_then(JsonVal::as_bool) == Some(true),
        pinned: thread_obj.get("pinned").and_then(JsonVal::as_bool) == Some(true),
        snoozed: thread_obj.get("snoozed").and_then(JsonVal::as_bool) == Some(true),
        snoozed_until: thread_obj
            .str_field("snoozedUntil")
            .filter(|until| !until.is_empty())
            .map(str::to_string),
    })
}

fn parse_t3_list_response(stdout: &str) -> Result<Vec<AgentThreadSummary>, String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let val =
        parse_json(trimmed).map_err(|err| format!("invalid JSON from t3 thread list ({err})"))?;
    let items = thread_items(&val)
        .ok_or_else(|| "t3 thread list JSON was not a list of threads".to_string())?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(thread_id) = item.str_field("threadId").or_else(|| item.str_field("id")) else {
            continue;
        };
        out.push(AgentThreadSummary {
            thread_id: thread_id.to_string(),
            title: item.str_field("title").unwrap_or("Untitled").to_string(),
            status: item.str_field("status").unwrap_or("").to_string(),
            waiting_for_input: item
                .get("waitingForInput")
                .and_then(JsonVal::as_bool)
                .unwrap_or(false),
            link: item.str_field("link").map(str::to_string),
            model: model_of(item),
            created_by: item.str_field("createdBy").map(str::to_string),
            parent_thread_id: item.str_field("parentThreadId").map(str::to_string),
            updated_at: item.str_field("updatedAt").map(str::to_string),
            background_task_count: background_tasks_of(item).len(),
        });
    }
    Ok(out)
}

fn parse_t3_configure_response(stdout: &str) -> Result<AgentModelSelection, String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err("t3 thread configure returned empty output".to_string());
    }
    let val = parse_json(trimmed)
        .map_err(|err| format!("invalid JSON from t3 thread configure ({err})"))?;
    let obj = val.get("modelSelection").unwrap_or(&val);
    let mut selection = model_of(obj)
        .ok_or_else(|| "t3 thread configure JSON did not include a model".to_string())?;
    if let Some(options) = obj.get("options").and_then(JsonVal::as_array) {
        for opt in options {
            if let (Some(id), Some(value)) = (
                opt.str_field("id"),
                opt.get("value").and_then(JsonVal::scalar_to_string),
            ) {
                selection.options.push((id.to_string(), value));
            }
        }
    }
    Ok(selection)
}

/// Seconds since the Unix epoch for an ISO 8601 UTC time such as `2026-12-16T05:56:29.127Z`.
pub(super) fn parse_iso8601_utc(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    if bytes.len() < 19 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[13] != b':' {
        return None;
    }
    let num = |range: std::ops::Range<usize>| -> Option<i64> { text.get(range)?.parse().ok() };
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
        return None;
    }
    // Days from civil date (Howard Hinnant's algorithm), valid for the proleptic Gregorian calendar.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hour * 3_600 + minute * 60 + second;
    u64::try_from(secs).ok()
}

/// `just now`, `5m ago`, `3h ago`, `2d ago` for an ISO 8601 time relative to `now_unix`.
pub(super) fn relative_age(updated_at: &str, now_unix: u64) -> Option<String> {
    let then = parse_iso8601_utc(updated_at)?;
    let delta = now_unix.saturating_sub(then);
    Some(match delta {
        0..=59 => "just now".to_string(),
        60..=3_599 => format!("{}m ago", delta / 60),
        3_600..=86_399 => format!("{}h ago", delta / 3_600),
        _ => format!("{}d ago", delta / 86_400),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_t3_start_and_show_json() {
        let start_json = r#"{
            "threadId": "e27a4c5b-09ac-491b-bb90-be64d6ab9c84",
            "link": "https://app.t3.codes/threads/env/e27a4c5b",
            "status": "running"
        }"#;
        let parsed = parse_t3_start_response(start_json).expect("start json parses");
        assert_eq!(parsed.thread_id, "e27a4c5b-09ac-491b-bb90-be64d6ab9c84");
        assert_eq!(
            parsed.link.as_deref(),
            Some("https://app.t3.codes/threads/env/e27a4c5b")
        );
        assert_eq!(parsed.status.as_deref(), Some("running"));

        let show_json = r#"{
            "thread": {
                "threadId": "e27a4c5b-09ac-491b-bb90-be64d6ab9c84",
                "status": "completed",
                "waitingForInput": false,
                "link": "https://app.t3.codes/threads/env/e27a4c5b"
            },
            "messages": [
                {"role": "user", "text": "Fix the button padding\nplease"},
                {"role": "assistant", "text": "Updated \"Conduit Map\" padding — verified."}
            ]
        }"#;
        let snap = parse_t3_show_response("fallback", show_json).expect("show json parses");
        assert_eq!(snap.status, "completed");
        assert!(!snap.waiting_for_input);
        assert_eq!(snap.messages.len(), 2);
        assert_eq!(snap.messages[0].role, FixHereMessageRole::User);
        assert_eq!(snap.messages[0].text, "Fix the button padding\nplease");
        assert_eq!(snap.messages[1].role, FixHereMessageRole::Agent);
        assert_eq!(
            snap.messages[1].text,
            "Updated \"Conduit Map\" padding — verified."
        );

        let list_json = r#"[
            {"threadId":"wf-1","createdBy":"workflow","providerInstanceId":"claudeAgent","model":"claude-haiku"},
            {"threadId":"u-1","createdBy":"user","providerInstanceId":"codex","model":"example-model"}
        ]"#;
        assert_eq!(
            parse_recent_thread_model(list_json),
            Some(("codex".to_string(), "example-model".to_string()))
        );
        assert!(needs_model_selection_error(
            "t3 command failed: Pass modelSelection: the project has no default model."
        ));
    }

    /// Shape printed by `t3 thread show --json` in t3 0.1.16.
    #[test]
    fn show_json_carries_title_model_worktree_tasks_and_error() {
        let show_json = r#"{
            "thread": {
                "threadId": "f516bd84",
                "title": "Fix Demo: Button \"Save\"",
                "link": "https://app.t3.codes/threads/env/f516bd84",
                "status": "waiting",
                "activeRunId": null,
                "providerInstanceId": "claudeAgent",
                "model": "claude-opus-5-5",
                "runtimeMode": "full-access",
                "interactionMode": "default",
                "linkedPullRequest": {"number": 12, "url": "https://example.test/pr/12"},
                "branch": "fix/save-button",
                "worktreePath": "/tmp/worktrees/fix-save-button",
                "runCount": 3,
                "itemCount": 170,
                "pendingRequestCount": 0,
                "pendingBackgroundTasks": [
                    {"taskId": "ad31", "kind": "subagent", "description": "Collect reference images", "childThreadId": "thread:subagent:53"}
                ]
            },
            "messages": [
                {"role": "user", "runId": "run:1", "text": "Fix it"},
                {"role": "assistant", "runId": "run:1", "text": "Working on it."},
                {"role": "assistant", "runId": "run:1", "text": "   "}
            ],
            "error": {"message": "Provider quota reached"}
        }"#;
        let snap = parse_t3_show_response("fallback", show_json).expect("parses");
        assert_eq!(snap.title.as_deref(), Some("Fix Demo: Button \"Save\""));
        assert_eq!(
            snap.model,
            Some(AgentModelSelection::new("claudeAgent", "claude-opus-5-5"))
        );
        assert_eq!(snap.branch.as_deref(), Some("fix/save-button"));
        assert_eq!(
            snap.worktree_path,
            Some(PathBuf::from("/tmp/worktrees/fix-save-button"))
        );
        assert_eq!(snap.runtime_mode.as_deref(), Some("full-access"));
        assert_eq!(snap.interaction_mode.as_deref(), Some("default"));
        assert_eq!(snap.run_count, 3);
        assert_eq!(snap.item_count, 170);
        assert!(!snap.waiting_for_input);
        assert_eq!(snap.background_tasks.len(), 1);
        assert_eq!(snap.background_tasks[0].kind, "subagent");
        assert_eq!(
            snap.background_tasks[0].description,
            "Collect reference images"
        );
        assert_eq!(
            snap.background_tasks[0].child_thread_id.as_deref(),
            Some("thread:subagent:53")
        );
        assert_eq!(snap.parent_thread_id, None);
        assert!(!snap.read_only);
        assert_eq!(snap.error.as_deref(), Some("Provider quota reached"));
        assert_eq!(
            snap.pull_request.as_deref(),
            Some("https://example.test/pr/12")
        );
        assert_eq!(snap.messages.len(), 2, "blank messages are dropped");
        assert_eq!(snap.messages[1].run_id.as_deref(), Some("run:1"));

        let waiting = r#"{"thread":{"threadId":"t","status":"waiting","pendingRequestCount":1},"messages":[],"error":null}"#;
        let snap = parse_t3_show_response("t", waiting).expect("parses");
        assert!(
            snap.waiting_for_input,
            "a pending request means the thread waits on the user"
        );
        assert_eq!(snap.error, None);

        let child = r#"{"thread":{"threadId":"thread:subagent:53","status":"running","parentThreadId":"f516bd84","relationshipToParent":"subagent","readOnly":true},"messages":[]}"#;
        let snap = parse_t3_show_response("t", child).expect("parses");
        assert_eq!(snap.parent_thread_id.as_deref(), Some("f516bd84"));
        assert!(snap.read_only);
    }

    #[test]
    fn list_and_configure_json_parse() {
        let list_json = r#"[
            {"threadId":"a","title":"Fix Demo: Save","status":"running","createdBy":"user",
             "providerInstanceId":"claudeAgent","model":"claude-opus-5-5","waitingForInput":false,
             "parentThreadId":null,"updatedAt":"2026-12-16T05:56:29.127Z",
             "pendingBackgroundTasks":[{"taskId":"x","kind":"subagent","description":"d"}],
             "link":"https://app.t3.codes/threads/env/a"},
            {"threadId":"workflow:1","title":"probe","status":"completed","createdBy":"workflow"},
            {"title":"no id"}
        ]"#;
        let threads = parse_t3_list_response(list_json).expect("parses");
        assert_eq!(threads.len(), 2);
        assert_eq!(threads[0].title, "Fix Demo: Save");
        assert_eq!(threads[0].created_by.as_deref(), Some("user"));
        assert_eq!(threads[0].background_task_count, 1);
        assert_eq!(
            threads[0].model.as_ref().map(AgentModelSelection::label),
            Some("claude-opus-5-5 · claudeAgent".to_string())
        );
        assert_eq!(threads[1].created_by.as_deref(), Some("workflow"));
        assert!(
            parse_t3_list_response("")
                .expect("empty is fine")
                .is_empty()
        );

        let configure_json = r#"{"instanceId":"claudeAgent","model":"claude-opus-5-5",
            "options":[{"id":"effort","value":"high"},{"id":"ultracode","value":false},{"id":"budget","value":3}]}"#;
        let selection = parse_t3_configure_response(configure_json).expect("parses");
        assert_eq!(selection.provider, "claudeAgent");
        assert_eq!(selection.model, "claude-opus-5-5");
        assert_eq!(
            selection.options_text(),
            "effort=high ultracode=false budget=3"
        );
    }

    #[test]
    fn model_options_round_trip_and_reject_bad_pairs() {
        assert_eq!(
            AgentModelSelection::parse_options("effort=high, fastMode=true\neffort=low"),
            Ok(vec![
                ("effort".to_string(), "low".to_string()),
                ("fastMode".to_string(), "true".to_string()),
            ])
        );
        assert_eq!(AgentModelSelection::parse_options("  "), Ok(Vec::new()));
        assert!(AgentModelSelection::parse_options("effort").is_err());
        assert!(AgentModelSelection::parse_options("=high").is_err());
    }

    #[test]
    fn help_subcommands_and_iso_times_parse() {
        let help = "DESCRIPTION\n  Start threads.\n\nUSAGE\n  t3 thread <subcommand>\n\nSUBCOMMANDS\n  list         List threads.\n  start        Start a thread.\n  interrupt    Stop a run.\n\nERROR\n  nope\n";
        assert_eq!(
            parse_help_subcommands(help),
            vec!["list", "start", "interrupt"]
        );

        assert_eq!(parse_iso8601_utc("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_iso8601_utc("2026-12-16T05:56:29.127Z"),
            Some(1_797_400_589)
        );
        assert_eq!(parse_iso8601_utc("not a time"), None);
        let now = 1_797_400_589 + 7_260;
        assert_eq!(
            relative_age("2026-12-16T05:56:29.127Z", now).as_deref(),
            Some("2h ago")
        );
        assert_eq!(
            relative_age("2026-12-16T05:56:29.127Z", 1_797_400_600).as_deref(),
            Some("just now")
        );
    }

    #[cfg(unix)]
    mod fake_cli {
        use super::*;
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        /// Writes a fake `t3` that logs each call's arguments and stdin, then prints canned JSON.
        fn fake_t3(dir: &Path, with_interrupt: bool) -> PathBuf {
            let interrupt_help = if with_interrupt {
                "  interrupt    Stop a run.\n"
            } else {
                ""
            };
            let script = format!(
                r#"#!/bin/sh
log="{dir}/calls.log"
printf 'ARGS:' >> "$log"
for a in "$@"; do printf ' [%s]' "$a" >> "$log"; done
printf '\n' >> "$log"
case "$1 $2" in
  "thread --help")
    printf 'SUBCOMMANDS\n  list         List.\n  start        Start.\n{interrupt_help}'
    ;;
  "thread start")
    printf 'STDIN: %s\n' "$(cat)" >> "$log"
    printf '{{"threadId":"t-1","link":"https://t3.test/t-1","status":"running"}}'
    ;;
  "thread send")
    printf 'STDIN: %s\n' "$(cat)" >> "$log"
    printf '{{"ok":true}}'
    ;;
  "thread show")
    printf '{{"thread":{{"threadId":"t-1","title":"Fix it","status":"completed","providerInstanceId":"codex","model":"m-1"}},"messages":[{{"role":"user","text":"hi"}},{{"role":"assistant","text":"done"}}],"error":null}}'
    ;;
  "thread list")
    printf '[{{"threadId":"t-1","title":"Fix it","status":"completed","createdBy":"user","providerInstanceId":"codex","model":"m-1"}}]'
    ;;
  "thread configure")
    printf '{{"instanceId":"codex","model":"m-2","options":[{{"id":"reasoningEffort","value":"high"}}]}}'
    ;;
  "thread interrupt")
    printf 'stopped'
    ;;
  *)
    echo "unexpected: $*" >&2
    exit 1
    ;;
esac
"#,
                dir = dir.display()
            );
            let path = dir.join("t3");
            fs::write(&path, script).expect("write fake t3");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
            path
        }

        fn temp_dir(tag: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!(
                "gedk-fix-here-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("temp dir");
            dir
        }

        #[test]
        fn t3_transport_maps_every_thread_command() {
            let dir = temp_dir("cli");
            let transport = T3CodeTransport::new(fake_t3(&dir, true)).with_t3_home(None);

            let caps = transport.capabilities();
            assert!(caps.full_transcript && caps.queue_while_busy && caps.list_threads);
            assert!(caps.configure_model && caps.worktrees && caps.generated_titles);
            assert!(caps.interrupt, "help lists `interrupt`");

            let started = transport
                .start_thread(&AgentStartRequest {
                    project_dir: PathBuf::from("/repo"),
                    title: "Fix Demo".to_string(),
                    message: "--help me\nsecond line".to_string(),
                    model: Some(
                        AgentModelSelection::new("codex", "m-1")
                            .with_options(vec![("reasoningEffort".into(), "high".into())]),
                    ),
                    worktree: Some(AgentWorktreeRequest {
                        base: "main".to_string(),
                        branch: Some("fix/demo".to_string()),
                    }),
                    generate_title: true,
                    ..Default::default()
                })
                .expect("start");
            assert_eq!(started.thread_id, "t-1");
            assert_eq!(started.link.as_deref(), Some("https://t3.test/t-1"));

            assert_eq!(
                transport.send_message("t-1", "-rf is fine").expect("send"),
                None
            );
            let snap = transport.poll_thread("t-1").expect("show");
            assert_eq!(snap.title.as_deref(), Some("Fix it"));
            assert_eq!(snap.messages.len(), 2);
            let threads = transport.list_threads(Path::new("/repo")).expect("list");
            assert_eq!(threads[0].thread_id, "t-1");
            assert_eq!(transport.thread_model("t-1").expect("model").model, "m-2");
            let changed = transport
                .configure_thread(
                    "t-1",
                    &AgentModelSelection::new("codex", "m-2")
                        .with_options(vec![("reasoningEffort".into(), "high".into())]),
                )
                .expect("configure");
            assert_eq!(changed.options_text(), "reasoningEffort=high");
            transport.interrupt_thread("t-1").expect("interrupt");

            let log = fs::read_to_string(dir.join("calls.log")).expect("log");
            assert!(
                log.contains(
                    "ARGS: [thread] [start] [--title] [Fix Demo] [--generate-title] [--provider] [codex] [--model] [m-1] [--option] [reasoningEffort=high] [--worktree] [main] [--branch] [fix/demo] [--json] [/repo] [-]"
                ),
                "start args: {log}"
            );
            assert!(
                log.contains("STDIN: --help me\nsecond line"),
                "the message travels on stdin: {log}"
            );
            assert!(log.contains("ARGS: [thread] [send] [--json] [t-1] [-]"));
            assert!(log.contains("STDIN: -rf is fine"));
            assert!(log.contains("ARGS: [thread] [show] [--messages] [200] [--json] [t-1]"));
            assert!(log.contains("ARGS: [thread] [list] [--project] [/repo] [--json]"));
            assert!(log.contains(
                "ARGS: [thread] [configure] [--provider] [codex] [--model] [m-2] [--option] [reasoningEffort=high] [--json] [t-1]"
            ));
            assert!(log.contains("ARGS: [thread] [interrupt] [t-1]"));
            let _ = fs::remove_dir_all(&dir);
        }

        #[test]
        fn t3_transport_without_interrupt_command_reports_it() {
            let dir = temp_dir("nointerrupt");
            let transport = T3CodeTransport::new(fake_t3(&dir, false)).with_t3_home(None);
            assert!(!transport.capabilities().interrupt);
            let err = transport.interrupt_thread("t-1").expect_err("no command");
            assert!(err.contains("Connect in Settings"), "{err}");
            let log = fs::read_to_string(dir.join("calls.log")).expect("log");
            assert!(!log.contains("[interrupt]"));
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn missing_thread_error_drops_the_agent_tool_hint() {
        let cli = "The thread was not found. Thread ids belong to one environment: for a thread \
                   on a linked one, find it with `t3_environment_links`.";
        assert_eq!(
            describe_cli_failure(cli),
            "T3 Code no longer has this thread. Start a new one, or pick another in Threads."
        );
        assert_eq!(
            describe_cli_failure("No T3 Code project matches '/x'."),
            "t3 command failed: No T3 Code project matches '/x'."
        );
    }

    #[test]
    #[ignore]
    fn live_t3_infer_recent_model_smoke() {
        let project = std::env::var("LIVE_T3_PROJECT").unwrap_or_else(|_| ".".to_string());
        let transport = T3CodeTransport::default();
        let found = transport.infer_recent_model(Path::new(&project));
        println!("inferred model for {project}: {found:?}");
        assert!(found.is_some(), "expected recent model for {project}");
    }

    /// Starts a real thread, so it costs one short agent run per message. Run it by hand:
    /// `LIVE_T3_PROJECT=<dir> cargo test -p gedk --lib live_t3_round_trip -- --ignored`.
    #[test]
    #[ignore = "starts a real T3 Code thread"]
    fn live_t3_round_trip() {
        let project = std::env::var("LIVE_T3_PROJECT").unwrap_or_else(|_| ".".to_string());
        let project = Path::new(&project);
        let transport = T3CodeTransport::default();
        let settle = |thread_id: &str, agent_replies: usize| -> AgentThreadSnapshot {
            let deadline = Instant::now() + Duration::from_secs(180);
            loop {
                let snap = transport.poll_thread(thread_id).expect("poll");
                let replies = snap
                    .messages
                    .iter()
                    .filter(|m| m.role == FixHereMessageRole::Agent)
                    .count();
                let working = matches!(snap.status.as_str(), "starting" | "running" | "waiting");
                if !working && replies >= agent_replies {
                    return snap;
                }
                assert!(Instant::now() < deadline, "thread still {}", snap.status);
                std::thread::sleep(Duration::from_secs(2));
            }
        };

        // A leading dash and a quote check that the message travels on stdin untouched.
        let opening = "- Reply with exactly the word \"pong\". Do not use any tools.";
        let started = transport
            .start_thread(&AgentStartRequest {
                project_dir: project.to_path_buf(),
                title: "gedk transport check".to_string(),
                message: opening.to_string(),
                ..AgentStartRequest::default()
            })
            .expect("start");
        println!("started {} ({:?})", started.thread_id, started.link);

        let first = settle(&started.thread_id, 1);
        assert_eq!(first.messages[0].role, FixHereMessageRole::User);
        assert_eq!(first.messages[0].text, opening);
        assert!(
            first
                .messages
                .last()
                .unwrap()
                .text
                .to_lowercase()
                .contains("pong")
        );

        transport
            .send_message(
                &started.thread_id,
                "Now reply with exactly the word \"ping\".",
            )
            .expect("send");
        let second = settle(&started.thread_id, 2);
        assert!(
            second
                .messages
                .last()
                .unwrap()
                .text
                .to_lowercase()
                .contains("ping")
        );
        assert_eq!(second.run_count, 2);

        let model = transport.thread_model(&started.thread_id).expect("model");
        assert!(!model.model.is_empty() && !model.provider.is_empty());
        let kept = transport
            .configure_thread(&started.thread_id, &model)
            .expect("configure");
        assert!(kept.same_model(&model));

        let listed = transport.list_threads(project).expect("list");
        assert!(listed.iter().any(|t| t.thread_id == started.thread_id));
        println!("settled as {} with {model:?}", second.status);
    }
}
