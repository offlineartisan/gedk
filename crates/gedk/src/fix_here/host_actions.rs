//! Controller actions that need more than start, send and poll: connecting the transport,
//! renaming and organizing the thread, answering questions by their choices, the agent host's
//! message queue, and the activity log.

use std::sync::Arc;

use crate::app::Context;
use crate::elements::TextInputState;
use crate::entity::{Entity, WeakEntity};

use super::{
    ACTIVITY_LIMIT, AgentActivityItem, AgentActivityPage, AgentApprovalRequest, AgentConnection,
    AgentModelOffer, AgentModelSelection, AgentPendingRequest, AgentQueuedMessage,
    AgentThreadAction, AgentTransport, FixHereController, FixHereTab, PollExtras,
};

/// Permission modes a new thread can start in, with the label the picker shows.
pub(super) const RUNTIME_MODES: [(&str, &str); 4] = [
    ("approval-required", "Ask before each action"),
    ("auto-accept-edits", "Accept edits, ask for the rest"),
    ("auto", "Auto"),
    ("full-access", "Full access"),
];

impl FixHereController {
    /// Tabs to show: Activity appears when the transport can read the activity log.
    pub fn visible_tabs(&self) -> Vec<FixHereTab> {
        FixHereTab::ALL
            .into_iter()
            .filter(|tab| *tab != FixHereTab::Activity || self.has_capability(|c| c.activity))
            .collect()
    }

    /// Whether the transport is connected, could be, or has nothing to connect.
    pub fn connection(&self) -> AgentConnection {
        self.capabilities
            .map(|caps| caps.connection)
            .unwrap_or_default()
    }

    /// `true` between [`Self::connect_transport`] and the user's answer.
    pub fn is_connecting(&self) -> bool {
        self.connecting
    }

    /// The approval page of a connection in progress, for a "copy link" fallback.
    pub fn connect_url(&self) -> Option<&str> {
        self.connect_url.as_deref()
    }

    /// The current status or error shown by the controller, including connection failures.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub fn pending_requests(&self) -> &[AgentPendingRequest] {
        &self.pending_requests
    }

    /// Whether approvals and mode changes need a session the user allows first, have one, or
    /// are not something the transport offers.
    pub fn operator(&self) -> AgentConnection {
        self.capabilities
            .map(|caps| caps.operator)
            .unwrap_or_default()
    }

    /// `true` while the session for approvals is being opened or closed.
    pub fn is_operator_busy(&self) -> bool {
        self.operator_busy
    }

    /// When the open session for approvals ends, as the agent host wrote it.
    pub fn operator_expiry(&self) -> Option<&str> {
        self.operator_expiry.as_deref()
    }

    /// Permissions the thread waits on.
    pub fn pending_approvals(&self) -> &[AgentApprovalRequest] {
        &self.pending_approvals
    }

    /// The note that goes to the agent with a denial.
    pub fn approval_feedback(&self) -> &Entity<TextInputState> {
        &self.approval_feedback
    }

    /// Labels picked so far for one question.
    pub fn question_picks(&self, request_id: &str, question_id: &str) -> &[String] {
        self.question_picks
            .get(&(request_id.to_string(), question_id.to_string()))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Messages the agent host holds for later turns.
    pub fn host_queue(&self) -> &[AgentQueuedMessage] {
        &self.host_queue
    }

    pub fn activity(&self) -> &[AgentActivityItem] {
        &self.activity
    }

    /// `true` when the activity log has entries older than the loaded ones.
    pub fn has_earlier_activity(&self) -> bool {
        self.activity_earlier.is_some()
    }

    /// Run id of the queued message being edited in the composer.
    pub fn editing_queued(&self) -> Option<&str> {
        self.editing_queued.as_deref()
    }

    /// The agent host's catalog entry for `selection`, with the options the model takes.
    pub fn model_offer(&self, selection: &AgentModelSelection) -> Option<&AgentModelOffer> {
        self.catalog
            .iter()
            .find(|offer| offer.provider == selection.provider && offer.model == selection.model)
    }

    /// Reads the agent host's model catalog off the UI thread, once per connection.
    pub(super) fn load_model_catalog(&mut self, cx: &mut Context<Self>) {
        if !self.has_capability(|c| c.model_catalog) {
            self.catalog.clear();
            return;
        }
        if self.catalog_loading || !self.catalog.is_empty() {
            return;
        }
        self.catalog_loading = true;
        let transport = Arc::clone(&self.config.transport);
        cx.spawn(move |weak: WeakEntity<Self>, mut async_app| async move {
            let res = async_app
                .background_executor()
                .spawn(async move { transport.model_catalog() })
                .await;
            let _ = async_app.try_update_entity(&weak, |this, cx| {
                this.catalog_loading = false;
                // The picker still offers the models the project's threads used.
                if let Ok(catalog) = res {
                    this.catalog = catalog;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn title_input(&self) -> &Entity<TextInputState> {
        &self.title_input
    }

    /// Permission mode a new thread starts in. `None` keeps the agent host's default.
    pub fn runtime_mode_choice(&self) -> Option<&str> {
        self.runtime_mode_choice.as_deref()
    }

    pub fn set_runtime_mode_choice(&mut self, mode: Option<String>, cx: &mut Context<Self>) {
        self.runtime_mode_choice = mode;
        cx.notify();
    }

    /// Whether a new thread starts in plan mode.
    pub fn plan_mode(&self) -> bool {
        self.plan_mode
    }

    pub fn set_plan_mode(&mut self, plan: bool, cx: &mut Context<Self>) {
        self.plan_mode = plan;
        cx.notify();
    }

    /// Reads the transport's capabilities again, after connecting or losing the connection.
    pub fn refresh_capabilities(&mut self, cx: &mut Context<Self>) {
        let transport = Arc::clone(&self.config.transport);
        self._capabilities_task = Some(cx.spawn(
            move |weak: WeakEntity<Self>, mut async_app| async move {
                let caps = async_app
                    .background_executor()
                    .spawn(async move { transport.capabilities() })
                    .await;
                let _ = async_app.try_update_entity(&weak, |this, cx| {
                    let had_operator = this.operator() == AgentConnection::Connected;
                    this.set_capabilities(caps);
                    if had_operator && caps.operator == AgentConnection::Disconnected {
                        // The agent host ended the session; the user did not.
                        this.operator_expiry = None;
                        this.pending_approvals.clear();
                        this.notice = Some(format!(
                            "{} ended the session for approvals. Turn them on again in Settings.",
                            this.config.transport.name()
                        ));
                    }
                    if !caps.activity && this.tab == FixHereTab::Activity {
                        this.tab = FixHereTab::Chat;
                    }
                    this.load_model_catalog(cx);
                    cx.notify();
                });
            },
        ));
    }

    /// Opens the agent host's approval page and waits for the user's answer. Approval unlocks
    /// the capabilities behind [`AgentConnection::Disconnected`].
    pub fn connect_transport(&mut self, cx: &mut Context<Self>) {
        if self.connecting {
            return;
        }
        self.connecting = true;
        self.connect_cancelled = false;
        self.connect_url = None;
        self.notice = None;
        cx.notify();
        let transport = Arc::clone(&self.config.transport);
        let name = transport.name().to_string();
        self._connect_task = Some(cx.spawn(
            move |weak: WeakEntity<Self>, mut async_app| async move {
                let begin = Arc::clone(&transport);
                let begun = async_app
                    .background_executor()
                    .spawn(async move { begin.begin_connect() })
                    .await;
                let url = match begun {
                    Ok(url) => url,
                    Err(err) => {
                        let _ = async_app.try_update_entity(&weak, |this, cx| {
                            this.connecting = false;
                            this.notice = Some(err);
                            cx.notify();
                        });
                        return;
                    }
                };
                let page = url.clone();
                let shown = async_app.try_update_entity(&weak, |this, cx| {
                    // The user can leave the setup screen before begin_connect returns.
                    if this.connect_cancelled {
                        this.connecting = false;
                        cx.notify();
                        return false;
                    }
                    this.connect_url = Some(page.clone());
                    cx.app().open_url(&page);
                    cx.notify();
                    true
                });
                if shown != Some(true) {
                    async_app.background_executor()
                        .spawn(async move { transport.cancel_connect() })
                        .detach();
                    return;
                }
                let finish = Arc::clone(&transport);
                let done = async_app
                    .background_executor()
                    .spawn(async move { finish.finish_connect().map(|()| finish.capabilities()) })
                    .await;
                let _ = async_app.try_update_entity(&weak, |this, cx| {
                    this.connecting = false;
                    this.connect_url = None;
                    match done {
                        Ok(caps) => {
                            this.set_capabilities(caps);
                            this.load_model_catalog(cx);
                            this.notice = Some(format!("Connected to {name}."));
                            this.start_polling(true, cx);
                        }
                        Err(err) => this.notice = Some(err),
                    }
                    cx.notify();
                });
            },
        ));
    }

    /// Stops waiting for the approval page.
    pub fn cancel_connect(&mut self, cx: &mut Context<Self>) {
        if !self.connecting || self.connect_cancelled {
            return;
        }
        self.connect_cancelled = true;
        let transport = Arc::clone(&self.config.transport);
        cx.app()
            .background_executor()
            .spawn(async move { transport.cancel_connect() })
            .detach();
    }

    /// Drops the connection and revokes its credential.
    pub fn disconnect_transport(&mut self, cx: &mut Context<Self>) {
        let transport = Arc::clone(&self.config.transport);
        let name = transport.name().to_string();
        self.pending_requests.clear();
        self.question_picks.clear();
        self.host_queue.clear();
        self.activity.clear();
        self.activity_earlier = None;
        self.activity_full.clear();
        self.fresh_context = false;
        if self.editing_queued.take().is_some() {
            self.composer.update(cx, |input, _| input.clear());
        }
        cx.spawn(move |weak: WeakEntity<Self>, mut async_app| async move {
            let res = async_app
                .background_executor()
                .spawn(async move { transport.disconnect().map(|()| transport.capabilities()) })
                .await;
            let _ = async_app.try_update_entity(&weak, |this, cx| {
                match res {
                    Ok(caps) => {
                        this.set_capabilities(caps);
                        this.load_model_catalog(cx);
                        if !caps.activity && this.tab == FixHereTab::Activity {
                            this.tab = FixHereTab::Chat;
                        }
                        this.notice = Some(format!("Disconnected from {name}."));
                    }
                    Err(err) => this.notice = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens the session approvals and mode changes go through. Call it for the user's own
    /// request only: it lets this popup approve what the agent asks permission for.
    pub fn allow_approvals(&mut self, cx: &mut Context<Self>) {
        if self.operator_busy {
            return;
        }
        self.operator_busy = true;
        self.notice = None;
        cx.notify();
        let transport = Arc::clone(&self.config.transport);
        cx.spawn(move |weak: WeakEntity<Self>, mut async_app| async move {
            let res = async_app
                .background_executor()
                .spawn(async move {
                    transport.open_operator_session().map(|()| {
                        (
                            transport.capabilities(),
                            transport.operator_session_expiry(),
                        )
                    })
                })
                .await;
            let _ = async_app.try_update_entity(&weak, |this, cx| {
                this.operator_busy = false;
                match res {
                    Ok((caps, expiry)) => {
                        this.set_capabilities(caps);
                        this.operator_expiry = expiry;
                        this.notice = Some("Approvals are answered here now.".to_string());
                        this.start_polling(true, cx);
                    }
                    Err(err) => this.notice = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Ends the session from [`Self::allow_approvals`] and revokes its credential.
    pub fn stop_allowing_approvals(&mut self, cx: &mut Context<Self>) {
        if self.operator_busy {
            return;
        }
        self.operator_busy = true;
        self.pending_approvals.clear();
        cx.notify();
        let transport = Arc::clone(&self.config.transport);
        let name = transport.name().to_string();
        cx.spawn(move |weak: WeakEntity<Self>, mut async_app| async move {
            let res = async_app
                .background_executor()
                .spawn(async move {
                    transport
                        .close_operator_session()
                        .map(|()| transport.capabilities())
                })
                .await;
            let _ = async_app.try_update_entity(&weak, |this, cx| {
                this.operator_busy = false;
                this.operator_expiry = None;
                match res {
                    Ok(caps) => {
                        this.set_capabilities(caps);
                        this.notice = Some(format!("Approvals are answered in {name} again."));
                    }
                    Err(err) => {
                        this.notice = Some(err);
                        this.refresh_capabilities(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Answers a permission request with one of its decisions. A denial carries the note in
    /// [`Self::approval_feedback`] when the request takes one.
    pub fn respond_to_approval(
        &mut self,
        request_id: &str,
        decision: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(request) = self
            .pending_approvals
            .iter()
            .find(|r| r.request_id == request_id)
        else {
            return;
        };
        if request.blocked.is_some() || !request.options.iter().any(|o| o.decision == decision) {
            return;
        }
        // The note field sits on the first request's card.
        let first = self
            .pending_approvals
            .first()
            .is_some_and(|r| r.request_id == request_id);
        let feedback = (first && decision == "decline" && request.accepts_feedback)
            .then(|| {
                self.approval_feedback
                    .read(cx.app())
                    .text()
                    .trim()
                    .to_string()
            })
            .filter(|note| !note.is_empty());
        let (request_id, decision) = (request_id.to_string(), decision.to_string());
        // Hide the card now; a refused answer brings it back on the next poll.
        self.pending_approvals
            .retain(|r| r.request_id != request_id);
        self.approval_feedback.update(cx, |input, _| input.clear());
        self.run_host_action(
            None,
            move |transport, thread_id| {
                transport.respond_approval(thread_id, &request_id, &decision, feedback.as_deref())
            },
            cx,
        );
        cx.notify();
    }

    /// Changes the permission mode of the running thread.
    pub fn set_thread_runtime_mode(&mut self, mode: &str, cx: &mut Context<Self>) {
        let Some((_, label)) = RUNTIME_MODES.iter().find(|(id, _)| *id == mode) else {
            return;
        };
        if self.details.runtime_mode.as_deref() == Some(mode) {
            return;
        }
        let mode = mode.to_string();
        // Show the pick now; a refused change comes back with the next poll.
        self.details.runtime_mode = Some(mode.clone());
        self.run_host_action(
            Some(format!("Permissions: {label}.")),
            move |transport, thread_id| transport.set_runtime_mode(thread_id, &mode),
            cx,
        );
        cx.notify();
    }

    /// Turns plan mode on or off for the running thread.
    pub fn set_thread_plan_mode(&mut self, plan: bool, cx: &mut Context<Self>) {
        let mode = if plan { "plan" } else { "default" };
        if self.details.interaction_mode.as_deref() == Some(mode) {
            return;
        }
        self.details.interaction_mode = Some(mode.to_string());
        self.run_host_action(
            Some(
                if plan {
                    "Plan mode is on."
                } else {
                    "Plan mode is off."
                }
                .to_string(),
            ),
            move |transport, thread_id| transport.set_interaction_mode(thread_id, mode),
            cx,
        );
        cx.notify();
    }

    /// Runs `action` against the active thread off the UI thread, then polls once so the
    /// popup shows the result.
    fn run_host_action(
        &mut self,
        done: Option<String>,
        action: impl FnOnce(&dyn AgentTransport, &str) -> Result<(), String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(thread_id) = self.thread_id.clone() else {
            return;
        };
        // A poll already under way read the thread before this change. Drop its result, or
        // it would undo what the popup just showed until the next poll.
        self.poll_generation += 1;
        let transport = Arc::clone(&self.config.transport);
        cx.spawn(move |weak: WeakEntity<Self>, mut async_app| async move {
            let tid = thread_id.clone();
            let res = async_app
                .background_executor()
                .spawn(async move { action(transport.as_ref(), &tid) })
                .await;
            let _ = async_app.try_update_entity(&weak, |this, cx| {
                if this.thread_id.as_deref() != Some(thread_id.as_str()) {
                    return;
                }
                match res {
                    Ok(()) => {
                        if done.is_some() {
                            this.notice = done;
                        }
                    }
                    Err(err) => {
                        this.notice = Some(err);
                        // A refused call may mean the connection is gone.
                        this.refresh_capabilities(cx);
                    }
                }
                this.start_polling(true, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Renames the thread to the text in [`Self::title_input`].
    pub fn rename_thread(&mut self, cx: &mut Context<Self>) {
        let title = self.title_input.read(cx.app()).text().trim().to_string();
        if title.is_empty() {
            self.notice = Some("Type a title first.".to_string());
            cx.notify();
            return;
        }
        self.run_host_action(
            Some(format!("Renamed to \"{title}\".")),
            move |transport, thread_id| transport.rename_thread(thread_id, Some(&title)),
            cx,
        );
    }

    /// Asks the agent host to write a new title from the conversation.
    pub fn regenerate_title(&mut self, cx: &mut Context<Self>) {
        self.run_host_action(
            Some("Writing a new title…".to_string()),
            |transport, thread_id| transport.rename_thread(thread_id, None),
            cx,
        );
    }

    /// Archives, settles, pins, snoozes or marks the thread unread, or undoes one of those.
    pub fn organize_thread(&mut self, action: AgentThreadAction, cx: &mut Context<Self>) {
        let done = match action {
            AgentThreadAction::Archive => "Archived the thread.",
            AgentThreadAction::Unarchive => "Took the thread out of the archive.",
            AgentThreadAction::Settle => "Marked the thread as done.",
            AgentThreadAction::Unsettle => "Marked the thread as not done.",
            AgentThreadAction::Pin => "Pinned the thread.",
            AgentThreadAction::Unpin => "Unpinned the thread.",
            AgentThreadAction::Snooze(_) => "Snoozed the thread.",
            AgentThreadAction::Unsnooze => "Woke the thread.",
            AgentThreadAction::MarkUnread => "Marked the thread as unread.",
        };
        self.run_host_action(
            Some(done.to_string()),
            move |transport, thread_id| transport.organize_thread(thread_id, action),
            cx,
        );
    }

    /// Picks `label` for a question. A request with one single-choice question is answered at
    /// once; otherwise the pick is kept until [`Self::submit_answers`].
    pub fn pick_answer(
        &mut self,
        request_id: &str,
        question_id: &str,
        label: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(request) = self
            .pending_requests
            .iter()
            .find(|r| r.request_id == request_id)
        else {
            return;
        };
        let Some(question) = request.questions.iter().find(|q| q.id == question_id) else {
            return;
        };
        let answers_at_once = request.questions.len() == 1 && !question.multi_select;
        let multi = question.multi_select;
        let picks = self
            .question_picks
            .entry((request_id.to_string(), question_id.to_string()))
            .or_default();
        if multi {
            match picks.iter().position(|p| p == label) {
                Some(idx) => {
                    picks.remove(idx);
                }
                None => picks.push(label.to_string()),
            }
        } else {
            *picks = vec![label.to_string()];
        }
        if answers_at_once {
            self.submit_answers(request_id, cx);
        }
        cx.notify();
    }

    /// Sends the picked labels as the answer to `request_id`. Every question needs a pick.
    pub fn submit_answers(&mut self, request_id: &str, cx: &mut Context<Self>) {
        let Some(request) = self
            .pending_requests
            .iter()
            .find(|r| r.request_id == request_id)
        else {
            return;
        };
        let mut answers = Vec::with_capacity(request.questions.len());
        for question in &request.questions {
            let picks = self.question_picks(request_id, &question.id).to_vec();
            if picks.is_empty() {
                self.notice = Some(format!("Pick an answer for \"{}\" first.", question.header));
                cx.notify();
                return;
            }
            answers.push((question.id.clone(), picks));
        }
        let request_id = request_id.to_string();
        // Hide the card now; a failed call brings it back on the next poll.
        self.pending_requests.retain(|r| r.request_id != request_id);
        self.question_picks.retain(|(req, _), _| *req != request_id);
        self.run_host_action(
            None,
            move |transport, thread_id| transport.answer_request(thread_id, &request_id, &answers),
            cx,
        );
        cx.notify();
    }

    /// Takes a message out of the agent host's queue before it runs.
    pub fn cancel_queued_message(&mut self, run_id: &str, cx: &mut Context<Self>) {
        let run_id = run_id.to_string();
        self.host_queue.retain(|m| m.run_id != run_id);
        self.run_host_action(
            Some("Cancelled the queued message.".to_string()),
            move |transport, thread_id| transport.cancel_queued(thread_id, &run_id),
            cx,
        );
        cx.notify();
    }

    /// Puts the whole text of a queued message in the composer. The next send saves it back
    /// ([`Self::save_queued_edit`]); [`Self::cancel_queued_edit`] leaves it as it was.
    pub fn begin_queued_edit(&mut self, run_id: &str, cx: &mut Context<Self>) {
        let Some(thread_id) = self.thread_id.clone() else {
            return;
        };
        if self.editing_queued.is_some() {
            return;
        }
        if !self.composer.read(cx.app()).text().trim().is_empty() {
            self.notice = Some("Send or clear the text in the box first.".to_string());
            cx.notify();
            return;
        }
        let run_id = run_id.to_string();
        let transport = Arc::clone(&self.config.transport);
        cx.spawn(move |weak: WeakEntity<Self>, mut async_app| async move {
            let (tid, rid) = (thread_id.clone(), run_id.clone());
            let res = async_app
                .background_executor()
                .spawn(async move { transport.queued_text(&tid, &rid) })
                .await;
            let _ = async_app.try_update_entity(&weak, |this, cx| {
                if this.thread_id.as_deref() != Some(thread_id.as_str()) {
                    return;
                }
                match res {
                    Ok(text) => {
                        this.composer.update(cx, |input, _| input.set_text(text));
                        this.editing_queued = Some(run_id);
                        this.notice = None;
                    }
                    Err(err) => this.notice = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Stops editing a queued message and leaves it unchanged.
    pub fn cancel_queued_edit(&mut self, cx: &mut Context<Self>) {
        if self.editing_queued.take().is_some() {
            self.composer.update(cx, |input, _| input.clear());
            cx.notify();
        }
    }

    /// Replaces the queued message being edited with the composer's text.
    pub fn save_queued_edit(&mut self, cx: &mut Context<Self>) {
        let Some(run_id) = self.editing_queued.clone() else {
            return;
        };
        let text = self.composer.read(cx.app()).text().trim().to_string();
        if text.is_empty() {
            self.notice =
                Some("Type the message, or cancel the edit to keep it as it was.".to_string());
            cx.notify();
            return;
        }
        self.editing_queued = None;
        self.composer.update(cx, |input, _| input.clear());
        if let Some(queued) = self.host_queue.iter_mut().find(|m| m.run_id == run_id) {
            queued.text = text.clone();
            queued.truncated = false;
        }
        self.run_host_action(
            Some("Saved the queued message.".to_string()),
            move |transport, thread_id| transport.edit_queued(thread_id, &run_id, &text),
            cx,
        );
        cx.notify();
    }

    /// Moves a queued message one place earlier (`up`) or later in the queue.
    pub fn move_queued_message(&mut self, run_id: &str, up: bool, cx: &mut Context<Self>) {
        let Some(from) = self.host_queue.iter().position(|m| m.run_id == run_id) else {
            return;
        };
        let to = if up {
            let Some(to) = from.checked_sub(1) else {
                return;
            };
            to
        } else if from + 1 < self.host_queue.len() {
            from + 1
        } else {
            return;
        };
        let moved = self.host_queue.remove(from);
        self.host_queue.insert(to, moved);
        // The message now sits before whatever follows it, or at the end.
        let before = self.host_queue.get(to + 1).map(|m| m.run_id.clone());
        let run_id = run_id.to_string();
        self.run_host_action(
            None,
            move |transport, thread_id| {
                transport.move_queued(thread_id, &run_id, before.as_deref())
            },
            cx,
        );
        cx.notify();
    }

    /// Loads the page of activity before the oldest loaded entry.
    pub fn load_earlier_activity(&mut self, cx: &mut Context<Self>) {
        let (Some(thread_id), Some(before)) = (self.thread_id.clone(), self.activity_earlier)
        else {
            return;
        };
        if self.activity_loading {
            return;
        }
        self.activity_loading = true;
        cx.notify();
        let transport = Arc::clone(&self.config.transport);
        cx.spawn(move |weak: WeakEntity<Self>, mut async_app| async move {
            let tid = thread_id.clone();
            let res = async_app
                .background_executor()
                .spawn(async move { transport.thread_activity(&tid, ACTIVITY_LIMIT, Some(before)) })
                .await;
            let _ = async_app.try_update_entity(&weak, |this, cx| {
                this.activity_loading = false;
                if this.thread_id.as_deref() != Some(thread_id.as_str()) {
                    return;
                }
                match res {
                    Ok(page) => {
                        this.activity_earlier = page.earlier;
                        this.merge_activity(page.items);
                        // Reading goes on from the oldest entry now loaded.
                        this.activity_scroll.scroll_to_top();
                    }
                    Err(err) => this.notice = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The whole text of the activity entry at `position`, once the user opened it.
    pub fn full_activity_text(&self, position: u64) -> Option<&str> {
        self.activity_full.get(&position).map(String::as_str)
    }

    /// Shows the whole text of the activity entry at `position`. Text the agent host cut
    /// short is read from it first.
    pub fn show_full_activity_entry(&mut self, position: u64, cx: &mut Context<Self>) {
        let Some(item) = self.activity.iter().find(|item| item.position == position) else {
            return;
        };
        let (Some(thread_id), Some(item_id), true) =
            (self.thread_id.clone(), item.item_id.clone(), item.truncated)
        else {
            // The entry is whole already; only the view shortened it.
            self.activity_full.insert(position, item.text.clone());
            cx.notify();
            return;
        };
        let transport = Arc::clone(&self.config.transport);
        cx.spawn(move |weak: WeakEntity<Self>, mut async_app| async move {
            let tid = thread_id.clone();
            let res = async_app
                .background_executor()
                .spawn(async move { transport.activity_item_text(&tid, &item_id) })
                .await;
            let _ = async_app.try_update_entity(&weak, |this, cx| {
                if this.thread_id.as_deref() != Some(thread_id.as_str()) {
                    return;
                }
                match res {
                    Ok(text) => {
                        this.activity_full.insert(position, text);
                    }
                    Err(err) => this.notice = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Shortens the activity entry at `position` again.
    pub fn show_less_of_activity_entry(&mut self, position: u64, cx: &mut Context<Self>) {
        if self.activity_full.remove(&position).is_some() {
            cx.notify();
        }
    }

    /// Adds `items` to the loaded activity. An entry that was already loaded takes the new
    /// text and status.
    fn merge_activity(&mut self, items: Vec<AgentActivityItem>) {
        for item in items {
            match self
                .activity
                .iter_mut()
                .find(|known| known.position == item.position)
            {
                Some(known) => *known = item,
                None => self.activity.push(item),
            }
        }
        self.activity.sort_by_key(|item| item.position);
    }

    /// Hands a queued message to the run in progress now.
    pub fn steer_with_queued_message(&mut self, run_id: &str, cx: &mut Context<Self>) {
        let run_id = run_id.to_string();
        self.host_queue.retain(|m| m.run_id != run_id);
        self.run_host_action(
            None,
            move |transport, thread_id| transport.steer_with_queued(thread_id, &run_id),
            cx,
        );
        cx.notify();
    }

    pub(super) fn apply_poll_extras(&mut self, extras: PollExtras, cx: &mut Context<Self>) {
        if let Some(requests) = extras.requests {
            self.question_picks
                .retain(|(req, _), _| requests.iter().any(|r| r.request_id == *req));
            let asks_more = requests.iter().any(|r| {
                !self
                    .pending_requests
                    .iter()
                    .any(|known| known.request_id == r.request_id)
            });
            self.pending_requests = requests;
            if asks_more {
                // A new question sits at the end of the conversation.
                self.transcript_scroll.scroll_to_bottom();
            }
        }
        // A poll that started before approvals were turned off, or before the agent host ended
        // the session, must not bring back cards that can no longer be answered.
        if let Some(approvals) = extras.approvals
            && !self.operator_busy
            && self.has_capability(|caps| caps.approvals)
        {
            // A new or changed request sits at the end of the conversation.
            let changed = !approvals.is_empty() && approvals != self.pending_approvals;
            self.pending_approvals = approvals;
            if changed {
                self.transcript_scroll.scroll_to_bottom();
            }
        }
        if let Some(queue) = extras.queue {
            if let Some(editing) = self.editing_queued.as_deref()
                && !queue.iter().any(|m| m.run_id == editing)
            {
                // The message left the queue while it was being edited; keep the text.
                self.editing_queued = None;
                self.notice =
                    Some("That message already ran. Send the text as a new message.".to_string());
            }
            if queue.len() > self.host_queue.len() {
                // The queue sits at the end of the conversation.
                self.transcript_scroll.scroll_to_bottom();
            }
            self.host_queue = queue;
        }
        if let Some(AgentActivityPage { items, earlier }) = extras.activity {
            let oldest_new = items.first().map(|item| item.position);
            let holds_older = match (self.activity.first(), oldest_new) {
                (Some(known), Some(oldest)) => known.position < oldest,
                _ => false,
            };
            if !holds_older {
                // Pages loaded with "Show Earlier Activity" keep their own start.
                self.activity_earlier = earlier;
            }
            let newest_known = self.activity.last().map(|item| item.position);
            self.merge_activity(items);
            if self.activity.last().map(|item| item.position) != newest_known {
                self.activity_scroll.scroll_to_bottom();
            }
        }
        if self.details.title != self.synced_title {
            // Follow the thread's title unless the user is editing it.
            self.synced_title = self.details.title.clone();
            let title = self.synced_title.clone().unwrap_or_default();
            self.title_input
                .update(cx, |input, _| input.set_text(title));
        }
        if extras.failed {
            self.refresh_capabilities(cx);
        }
    }
}
