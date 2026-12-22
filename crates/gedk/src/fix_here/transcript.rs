//! Transcript model for the Fix-Right-Here popup.
//!
//! A thread can be driven from several places at once: this popup, the agent host's own window,
//! a phone. The transcript therefore mirrors what the transport reports and layers on top only
//! what the transport cannot know yet: messages typed here that are still on their way, replies
//! the transport handed back directly, and local notes such as errors.

use super::transport::{FixHereMessage, FixHereMessageRole};

/// First line of the context block that opens a Fix-Right-Here thread.
pub(super) const CONTEXT_HEADING: &str = "## UI Context (captured via gedk Fix Right Here)";
/// Heading that separates the context block from what the user typed.
pub(super) const REQUEST_HEADING: &str = "## User Request";
/// Polls a sent message may go unseen before any copy of its text counts as its arrival.
const STALE_AFTER_POLLS: u32 = 30;

/// Joins the captured UI context and the user's text into a thread's opening message.
pub(super) fn compose_opening_message(context_block: &str, prompt: &str) -> String {
    format!("{context_block}\n{REQUEST_HEADING}\n{prompt}")
}

/// The part of a user message the user typed, without the context block that opens a thread.
pub(super) fn user_visible_text(text: &str) -> &str {
    if !text.trim_start().starts_with(CONTEXT_HEADING) {
        return text;
    }
    let marker = format!("\n{REQUEST_HEADING}\n");
    match text.find(&marker) {
        Some(pos) => text[pos + marker.len()..].trim(),
        None => text,
    }
}

/// Where a message typed in the popup is on its way to the thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outgoing {
    /// Waiting for an earlier send to finish.
    Queued,
    /// The transport call is in flight.
    Sending,
    /// The transport took it. On a full-transcript transport it stays until a poll shows it.
    Sent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LocalKind {
    User {
        state: Outgoing,
        /// Remote user messages with the same text that existed before this one was typed.
        baseline: usize,
        /// Polls that have not shown this message since it was sent.
        polls_unseen: u32,
    },
    Agent,
    Note {
        /// Number of remote messages that existed when the note was written.
        anchor: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LocalEntry {
    id: u64,
    kind: LocalKind,
    text: String,
}

/// Ordered messages of the active thread, as the popup shows them.
#[derive(Debug, Default)]
pub(super) struct Transcript {
    /// Messages the transport reported, oldest first. Authoritative when `mirrors_remote`.
    remote: Vec<FixHereMessage>,
    local: Vec<LocalEntry>,
    merged: Vec<FixHereMessage>,
    next_id: u64,
    mirrors_remote: bool,
}

impl Transcript {
    /// Sets whether polls carry the whole thread ([`super::AgentCapabilities::full_transcript`]).
    pub(super) fn set_mirrors_remote(&mut self, mirrors: bool) {
        if self.mirrors_remote != mirrors {
            self.mirrors_remote = mirrors;
            self.rebuild();
        }
    }

    pub(super) fn messages(&self) -> &[FixHereMessage] {
        &self.merged
    }

    pub(super) fn clear(&mut self) {
        self.remote.clear();
        self.local.clear();
        self.merged.clear();
    }

    fn remote_user_matches(&self, text: &str) -> usize {
        self.remote
            .iter()
            .filter(|m| m.role == FixHereMessageRole::User && m.text.trim() == text.trim())
            .count()
    }

    fn push_local(&mut self, kind: LocalKind, text: String) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.local.push(LocalEntry { id, kind, text });
        self.rebuild();
        id
    }

    /// Adds a message the user just typed and returns its id.
    pub(super) fn push_user(&mut self, text: impl Into<String>) -> u64 {
        let text = text.into();
        let baseline = self.remote_user_matches(&text);
        self.push_local(
            LocalKind::User {
                state: Outgoing::Queued,
                baseline,
                polls_unseen: 0,
            },
            text,
        )
    }

    /// Adds a reply the transport returned directly, unless it repeats the latest agent message.
    pub(super) fn push_agent(&mut self, text: impl Into<String>) {
        let text = text.into();
        let repeats = self
            .merged
            .iter()
            .rev()
            .find(|m| m.role == FixHereMessageRole::Agent)
            .is_some_and(|m| m.text.trim() == text.trim());
        if !repeats {
            self.push_local(LocalKind::Agent, text);
        }
    }

    /// Adds a local note, such as an error or "thread started".
    pub(super) fn push_note(&mut self, text: impl Into<String>) {
        let anchor = self.remote.len();
        self.push_local(LocalKind::Note { anchor }, text.into());
    }

    /// The oldest message that has not been handed to the transport yet.
    pub(super) fn next_queued(&self) -> Option<(u64, String)> {
        self.local.iter().find_map(|entry| match entry.kind {
            LocalKind::User {
                state: Outgoing::Queued,
                ..
            } => Some((entry.id, entry.text.clone())),
            _ => None,
        })
    }

    fn set_state(&mut self, id: u64, next: Outgoing) {
        if let Some(entry) = self.local.iter_mut().find(|e| e.id == id)
            && let LocalKind::User { state, .. } = &mut entry.kind
        {
            *state = next;
            self.rebuild();
        }
    }

    pub(super) fn mark_sending(&mut self, id: u64) {
        self.set_state(id, Outgoing::Sending);
    }

    pub(super) fn mark_sent(&mut self, id: u64) {
        self.set_state(id, Outgoing::Sent);
    }

    /// Removes a message the transport refused and returns its text, so the composer can take
    /// it back.
    pub(super) fn take_failed(&mut self, id: u64) -> Option<String> {
        let pos = self.local.iter().position(|e| e.id == id)?;
        let entry = self.local.remove(pos);
        self.rebuild();
        Some(entry.text)
    }

    /// Removes every message that has not been handed to the transport and returns their texts.
    pub(super) fn take_queued(&mut self) -> Vec<String> {
        let mut taken = Vec::new();
        self.local.retain(|entry| match entry.kind {
            LocalKind::User {
                state: Outgoing::Queued,
                ..
            } => {
                taken.push(entry.text.clone());
                false
            }
            _ => true,
        });
        if !taken.is_empty() {
            self.rebuild();
        }
        taken
    }

    /// `true` while a typed message is queued or in flight.
    pub(super) fn has_unsent(&self) -> bool {
        self.local.iter().any(|entry| {
            matches!(
                entry.kind,
                LocalKind::User {
                    state: Outgoing::Queued | Outgoing::Sending,
                    ..
                }
            )
        })
    }

    /// `true` while a transport call for a typed message is in flight.
    pub(super) fn has_in_flight(&self) -> bool {
        self.local.iter().any(|entry| {
            matches!(
                entry.kind,
                LocalKind::User {
                    state: Outgoing::Sending,
                    ..
                }
            )
        })
    }

    /// `true` while the thread has not shown a message the transport already took.
    pub(super) fn has_unacknowledged(&self) -> bool {
        self.mirrors_remote
            && self.local.iter().any(|entry| {
                matches!(
                    entry.kind,
                    LocalKind::User {
                        state: Outgoing::Sent,
                        ..
                    }
                )
            })
    }

    /// Replaces the mirrored thread with `messages` (oldest first) and drops local entries the
    /// thread now holds.
    pub(super) fn apply_remote(&mut self, messages: Vec<FixHereMessage>) {
        self.remote = messages
            .into_iter()
            .map(|mut m| {
                if m.role == FixHereMessageRole::User {
                    m.text = user_visible_text(&m.text).to_string();
                }
                m.pending = false;
                m
            })
            .collect();

        let mut idx = 0;
        while idx < self.local.len() {
            let seen = self.remote_user_matches(&self.local[idx].text);
            let acknowledged = match &mut self.local[idx].kind {
                LocalKind::User {
                    state,
                    baseline,
                    polls_unseen,
                } if *state != Outgoing::Queued => {
                    // A twin that scrolled out of the polled window lowers the count for good.
                    // After enough polls, any copy in the thread counts as this message.
                    *polls_unseen += 1;
                    seen > *baseline || (*polls_unseen > STALE_AFTER_POLLS && seen > 0)
                }
                LocalKind::Agent => {
                    let text = self.local[idx].text.trim();
                    self.remote
                        .iter()
                        .any(|m| m.role == FixHereMessageRole::Agent && m.text.trim() == text)
                }
                _ => false,
            };
            if !acknowledged {
                idx += 1;
                continue;
            }
            let removed = self.local.remove(idx);
            if matches!(removed.kind, LocalKind::User { .. }) {
                // The remote copy now belongs to the removed entry: later twins must wait for
                // one more.
                for later in self.local[idx..].iter_mut() {
                    if later.text.trim() == removed.text.trim()
                        && let LocalKind::User { baseline, .. } = &mut later.kind
                    {
                        *baseline += 1;
                    }
                }
            }
        }
        let remote_len = self.remote.len();
        for entry in &mut self.local {
            if let LocalKind::Note { anchor } = &mut entry.kind {
                *anchor = (*anchor).min(remote_len);
            }
        }
        self.rebuild();
    }

    /// Appends the newest agent reply of a transport that does not mirror the whole thread.
    pub(super) fn apply_latest_agent(&mut self, messages: &[FixHereMessage]) {
        let latest = messages
            .iter()
            .rev()
            .find(|m| m.role == FixHereMessageRole::Agent && !m.text.trim().is_empty());
        let Some(reply) = latest else {
            return;
        };
        // A poll that was under way while a reply came back from a send still names the
        // reply before it. That one is on screen already.
        let stale = self
            .merged
            .iter()
            .rev()
            .filter(|m| m.role == FixHereMessageRole::Agent)
            .nth(1)
            .is_some_and(|m| m.text.trim() == reply.text.trim());
        if !stale {
            self.push_agent(reply.text.clone());
        }
    }

    /// Everything the user typed in this thread, oldest first.
    #[cfg(test)]
    pub(super) fn user_prompts(&self) -> Vec<String> {
        self.merged
            .iter()
            .filter(|m| m.role == FixHereMessageRole::User)
            .map(|m| m.text.clone())
            .collect()
    }

    fn local_message(&self, entry: &LocalEntry) -> FixHereMessage {
        let (role, pending) = match entry.kind {
            LocalKind::User { state, .. } => (
                FixHereMessageRole::User,
                state != Outgoing::Sent || self.mirrors_remote,
            ),
            LocalKind::Agent => (FixHereMessageRole::Agent, false),
            LocalKind::Note { .. } => (FixHereMessageRole::System, false),
        };
        FixHereMessage {
            role,
            text: entry.text.clone(),
            run_id: None,
            pending,
        }
    }

    fn rebuild(&mut self) {
        let remote_len = self.remote.len();
        let inside = |entry: &LocalEntry| match entry.kind {
            LocalKind::Note { anchor } => anchor < remote_len,
            _ => false,
        };
        let mut merged = Vec::with_capacity(remote_len + self.local.len());
        for (idx, message) in self.remote.iter().enumerate() {
            for entry in &self.local {
                if matches!(entry.kind, LocalKind::Note { anchor } if anchor == idx && anchor < remote_len)
                {
                    merged.push(self.local_message(entry));
                }
            }
            merged.push(message.clone());
        }
        for entry in &self.local {
            if !inside(entry) {
                merged.push(self.local_message(entry));
            }
        }
        self.merged = merged;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(t: &Transcript) -> Vec<(FixHereMessageRole, &str, bool)> {
        t.messages()
            .iter()
            .map(|m| (m.role, m.text.as_str(), m.pending))
            .collect()
    }

    use FixHereMessageRole::{Agent, System, User};

    #[test]
    fn opening_message_shows_only_what_the_user_typed() {
        let opening = compose_opening_message(
            &format!("{CONTEXT_HEADING}\n- App: Demo\n- Element role: Button\n"),
            "Make it brighter\n\n## Attached files\n- /tmp/shot.png",
        );
        assert_eq!(
            user_visible_text(&opening),
            "Make it brighter\n\n## Attached files\n- /tmp/shot.png"
        );
        assert_eq!(user_visible_text("plain follow-up"), "plain follow-up");
        assert_eq!(
            user_visible_text("## User Request\nnot ours"),
            "## User Request\nnot ours"
        );
    }

    #[test]
    fn mirrored_thread_replaces_local_copies_and_keeps_turns_from_elsewhere() {
        let mut t = Transcript::default();
        t.set_mirrors_remote(true);

        let first = t.push_user("Fix the padding");
        assert_eq!(texts(&t), vec![(User, "Fix the padding", true)]);
        assert_eq!(
            t.next_queued(),
            Some((first, "Fix the padding".to_string()))
        );
        t.mark_sending(first);
        assert_eq!(t.next_queued(), None);
        assert!(t.has_unsent());
        t.mark_sent(first);
        assert!(!t.has_unsent());
        assert!(t.has_unacknowledged());
        t.push_note("Started thread t-1");

        // The thread reports the opening message with its context block, then the reply.
        let opening = compose_opening_message(
            &format!("{CONTEXT_HEADING}\n- App: Demo\n"),
            "Fix the padding",
        );
        t.apply_remote(vec![
            FixHereMessage::user(opening),
            FixHereMessage::agent("Looking at `ui/mod.rs`."),
        ]);
        assert!(!t.has_unacknowledged());
        assert_eq!(
            texts(&t),
            vec![
                (System, "Started thread t-1", false),
                (User, "Fix the padding", false),
                (Agent, "Looking at `ui/mod.rs`.", false),
            ]
        );

        // A turn typed in the agent host's own window shows up here too.
        t.apply_remote(vec![
            FixHereMessage::user("Fix the padding"),
            FixHereMessage::agent("Looking at `ui/mod.rs`."),
            FixHereMessage::agent("Done."),
            FixHereMessage::user("Also check dark mode"),
            FixHereMessage::agent("Dark mode is fine."),
        ]);
        assert_eq!(t.messages().len(), 6);
        assert_eq!(t.messages()[4].text, "Also check dark mode");
        assert_eq!(
            t.user_prompts(),
            vec!["Fix the padding", "Also check dark mode"]
        );
    }

    #[test]
    fn repeated_text_is_acknowledged_once_per_remote_copy() {
        let mut t = Transcript::default();
        t.set_mirrors_remote(true);
        t.apply_remote(vec![FixHereMessage::user("yes")]);

        let a = t.push_user("yes");
        let b = t.push_user("yes");
        t.mark_sent(a);
        t.mark_sent(b);

        // Only the old copy is there: nothing is acknowledged while the thread runs.
        t.apply_remote(vec![FixHereMessage::user("yes")]);
        assert_eq!(t.messages().iter().filter(|m| m.pending).count(), 2);

        t.apply_remote(vec![
            FixHereMessage::user("yes"),
            FixHereMessage::user("yes"),
        ]);
        assert_eq!(t.messages().iter().filter(|m| m.pending).count(), 1);
        // The same poll again must not acknowledge the second copy.
        t.apply_remote(vec![
            FixHereMessage::user("yes"),
            FixHereMessage::user("yes"),
        ]);
        assert_eq!(t.messages().iter().filter(|m| m.pending).count(), 1);

        t.apply_remote(vec![
            FixHereMessage::user("yes"),
            FixHereMessage::user("yes"),
            FixHereMessage::user("yes"),
        ]);
        assert_eq!(t.messages().iter().filter(|m| m.pending).count(), 0);
        assert_eq!(t.messages().len(), 3);
    }

    #[test]
    fn queued_messages_wait_their_turn_and_failures_hand_text_back() {
        let mut t = Transcript::default();
        t.set_mirrors_remote(true);
        let a = t.push_user("first");
        let b = t.push_user("second");
        t.mark_sending(a);
        assert_eq!(t.next_queued(), Some((b, "second".to_string())));

        // A poll that lands while "second" is still queued locally must not consume it.
        t.apply_remote(vec![
            FixHereMessage::user("first"),
            FixHereMessage::user("second"),
        ]);
        assert_eq!(
            texts(&t),
            vec![
                (User, "first", false),
                (User, "second", false),
                (User, "second", true),
            ]
        );

        assert_eq!(t.take_failed(b), Some("second".to_string()));
        assert_eq!(t.take_failed(b), None);
        let c = t.push_user("third");
        assert_eq!(t.take_queued(), vec!["third".to_string()]);
        assert_eq!(t.take_failed(c), None);
    }

    #[test]
    fn reply_only_transport_appends_new_agent_replies_in_order() {
        let mut t = Transcript::default();
        let a = t.push_user("Fix it");
        t.mark_sending(a);
        t.mark_sent(a);
        t.push_note("Started thread");
        t.push_agent("Patched.");
        t.apply_latest_agent(&[FixHereMessage::agent("Patched.")]);
        t.apply_latest_agent(&[
            FixHereMessage::agent("Patched."),
            FixHereMessage::agent("Verified."),
        ]);
        assert_eq!(
            texts(&t),
            vec![
                (User, "Fix it", false),
                (System, "Started thread", false),
                (Agent, "Patched.", false),
                (Agent, "Verified.", false),
            ]
        );
        assert!(!t.has_unacknowledged());

        // A poll that began before "Verified." came back still names "Patched.".
        t.apply_latest_agent(&[FixHereMessage::agent("Patched.")]);
        assert_eq!(
            t.messages().len(),
            4,
            "the earlier reply is not shown twice"
        );
        t.apply_latest_agent(&[FixHereMessage::agent("Shipped.")]);
        assert_eq!(t.messages().last().unwrap().text, "Shipped.");
    }

    #[test]
    fn notes_keep_their_place_as_the_thread_grows() {
        let mut t = Transcript::default();
        t.set_mirrors_remote(true);
        t.apply_remote(vec![FixHereMessage::user("a"), FixHereMessage::agent("b")]);
        t.push_note("Model changed");
        assert_eq!(t.messages()[2].text, "Model changed");
        t.apply_remote(vec![
            FixHereMessage::user("a"),
            FixHereMessage::agent("b"),
            FixHereMessage::user("c"),
        ]);
        assert_eq!(
            texts(&t),
            vec![
                (User, "a", false),
                (Agent, "b", false),
                (System, "Model changed", false),
                (User, "c", false),
            ]
        );
    }
}
