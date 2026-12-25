//! Popup tests. [`ReplyTransport`] implements only the required transport methods;
//! [`FakeHost`] is a scripted agent host with every capability, standing in for T3 Code.

use std::fs;
use std::sync::Mutex;

use super::*;
use crate::element::Render;
use crate::elements::{button, div};
use crate::style::Styled;
use crate::testing::TestApp;

struct DemoFixView {
    fix_here: Entity<FixHereController>,
}

impl Render for DemoFixView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .p(px(24.0))
            .child(button("conduit-btn", "Conduit Map"))
            .fix_here_host(&self.fix_here)
    }
}

type Harness = TestApp<DemoFixView>;

/// Opens the demo window with `config` tuned for fast tests.
fn open(mut config: FixHereConfig) -> (Harness, Entity<FixHereController>) {
    config.poll_interval = Duration::from_millis(2);
    config.idle_poll_interval = Duration::from_millis(4);
    let mut slot: Option<Entity<FixHereController>> = None;
    let harness = TestApp::open_window(960.0, 900.0, |app| {
        let ctrl = app.new_entity(|cx| FixHereController::new(config, cx));
        slot = Some(ctrl.clone());
        app.new_entity(|_| DemoFixView { fix_here: ctrl })
    });
    (harness, slot.expect("controller initialized"))
}

/// Right-clicks the demo button and picks "Fix … right here…".
fn open_popup(harness: &mut Harness, fix_here: &Entity<FixHereController>) {
    assert!(harness.right_click_by_name("Conduit Map"));
    harness.press_key("enter", Modifiers::empty());
    assert!(fix_here.read(harness.app()).is_open());
}

/// Runs foreground tasks until `done`, then redraws.
#[track_caller]
fn pump_until(harness: &mut Harness, what: &str, mut done: impl FnMut(&Harness) -> bool) {
    for _ in 0..2_000 {
        harness.app_mut().drain_foreground_tasks();
        if done(harness) {
            harness.draw();
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("timed out waiting until {what}");
}

/// Opens the Activity tab. The tab shows once the host's capabilities are read.
#[track_caller]
fn open_activity_tab(harness: &mut Harness, fix_here: &Entity<FixHereController>) {
    pump_until(harness, "the Activity tab is offered", |h| {
        fix_here
            .read(h.app())
            .visible_tabs()
            .contains(&FixHereTab::Activity)
    });
    assert!(harness.click_by_name("Activity"));
}

fn send(harness: &mut Harness, fix_here: &Entity<FixHereController>, prompt: &str) {
    harness.app_mut().update_entity(fix_here, |ctrl, cx| {
        ctrl.send_prompt(prompt.to_string(), cx)
    });
}

fn transcript(
    harness: &Harness,
    fix_here: &Entity<FixHereController>,
) -> Vec<(FixHereMessageRole, String)> {
    fix_here
        .read(harness.app())
        .messages()
        .iter()
        .map(|m| (m.role, m.text.clone()))
        .collect()
}

// ---------------------------------------------------------------------------------------------
// A transport with only the required methods: replies come back from the calls themselves.
// ---------------------------------------------------------------------------------------------

struct ReplyTransport {
    starts: Mutex<Vec<AgentStartRequest>>,
    followups: Mutex<Vec<(String, String)>>,
}

impl ReplyTransport {
    fn new() -> Self {
        Self {
            starts: Mutex::new(Vec::new()),
            followups: Mutex::new(Vec::new()),
        }
    }
}

impl AgentTransport for ReplyTransport {
    fn name(&self) -> &str {
        "Mock T3 Code"
    }

    fn start_thread(&self, req: &AgentStartRequest) -> Result<AgentStartResponse, String> {
        let idx = {
            let mut g = self.starts.lock().unwrap();
            g.push(req.clone());
            g.len()
        };
        Ok(AgentStartResponse {
            thread_id: format!("thread-mock-{idx}"),
            link: Some(format!("https://app.t3.codes/threads/mock/{idx}")),
            initial_reply: Some("Patched the button alignment.".to_string()),
            status: Some("completed".to_string()),
        })
    }

    fn send_message(&self, thread_id: &str, message: &str) -> Result<Option<String>, String> {
        self.followups
            .lock()
            .unwrap()
            .push((thread_id.to_string(), message.to_string()));
        Ok(Some("Applied follow-up tweak.".to_string()))
    }

    fn poll_thread(&self, thread_id: &str) -> Result<AgentThreadSnapshot, String> {
        Ok(AgentThreadSnapshot {
            thread_id: thread_id.to_string(),
            status: "completed".to_string(),
            link: Some("https://app.t3.codes/threads/mock/1".to_string()),
            messages: vec![FixHereMessage::agent("Patched the button alignment.")],
            ..Default::default()
        })
    }
}

#[test]
fn suggestions_preserve_the_draft_and_expansion_keeps_the_selection() {
    let transport = Arc::new(ReplyTransport::new());
    let (mut h, ctrl) =
        open(FixHereConfig::for_t3_code("Demo", "/tmp/demo").transport(transport.clone()));
    open_popup(&mut h, &ctrl);
    h.type_text("Keep the label.");
    assert!(h.click_by_name("Refine design"));
    assert!(h.click_by_name("Expand"));
    assert!(h.click_by_name("Copy UI context"));
    assert!(h.click_by_name("Collapse"));
    let c = ctrl.read(h.app());
    let draft = c.composer().read(h.app()).text();
    assert!(
        draft.starts_with("Keep the label.\nImprove the spacing"),
        "{draft}"
    );
    assert!(transport.starts.lock().unwrap().is_empty());
    assert_eq!(c.active_target().name.as_deref(), Some("Conduit Map"));
    assert!(h.click_by_name("Send to Agent"));
    pump_until(&mut h, "sent draft", |h| {
        ctrl.read(h.app()).thread_id().is_some()
    });
    let starts = transport.starts.lock().unwrap();
    assert_eq!(starts.len(), 1);
    assert!(starts[0].message.contains("Element role: Button"));
    assert!(starts[0].message.contains("Improve the spacing"));
    drop(starts);
    assert!(h.click_by_name("Expand"));
    assert!(h.click_by_name("Explain"));
    let follow_up = ctrl.read(h.app()).composer().read(h.app()).text();
    assert!(follow_up.starts_with("Explain how this part"));
}

#[test]
fn queued_prompt_keeps_the_selection_at_submission() {
    let transport = Arc::new(ReplyTransport::new());
    let (mut h, ctrl) =
        open(FixHereConfig::for_t3_code("Demo", "/tmp/demo").transport(transport.clone()));
    open_popup(&mut h, &ctrl);
    h.app_mut().update_entity(&ctrl, |c, cx| {
        c.send_prompt("Increase the label size.".into(), cx);
        c.active_target.name = Some("Later selection".into());
    });
    pump_until(&mut h, "sent draft", |h| {
        ctrl.read(h.app()).thread_id().is_some()
    });
    let starts = transport.starts.lock().unwrap();
    assert!(starts[0].message.contains("Conduit Map"));
    assert!(!starts[0].message.contains("Later selection"));
}

#[test]
fn changing_target_replaces_only_auto_snapshots_and_ignores_late_results() {
    let (mut h, ctrl) = open(
        FixHereConfig::for_t3_code("Demo", "/tmp/demo").transport(Arc::new(ReplyTransport::new())),
    );
    open_popup(&mut h, &ctrl);
    let old = ctrl.read(h.app()).target_revision();
    h.app_mut().update_entity(&ctrl, |c, cx| {
        c.attach_files([PathBuf::from("keep.txt")], cx);
        c.attach_snapshot(old, "preview.png".into(), cx);
    });
    h.press_key("escape", Modifiers::empty());
    open_popup(&mut h, &ctrl);
    h.app_mut().update_entity(&ctrl, |c, cx| {
        c.attach_snapshot(old, "late.png".into(), cx);
        c.refine_target(old, FixHereTarget::default(), cx);
        assert_eq!(c.attachments(), &[PathBuf::from("keep.txt")]);
        assert_eq!(c.active_target().name.as_deref(), Some("Conduit Map"));
    });
}

#[test]
fn right_click_captures_target_opens_chat_and_sends_to_transport() {
    let transport = Arc::new(ReplyTransport::new());
    let config = FixHereConfig::for_t3_code("Beyond the Veil", "/tmp/btv-repo")
        .vendored_gedk(Some(PathBuf::from("/tmp/vendor/gedk")))
        .transport(transport.clone())
        .context_provider(|_, _| vec![("Active view".to_string(), "Magazine".to_string())]);
    let (mut harness, fix_here) = open(config);

    assert!(harness.right_click_by_name("Conduit Map"));
    let captured = fix_here.read(harness.app()).pending_target().clone();
    assert_eq!(captured.name.as_deref(), Some("Conduit Map"));
    assert_eq!(captured.role, Some(AccessibilityRole::Button));
    assert_eq!(
        captured.app_context,
        vec![("Active view".to_string(), "Magazine".to_string())]
    );

    // Activate the first menu item ("Fix Button \"Conduit Map\" right here…") with Enter.
    harness.press_key("enter", Modifiers::empty());
    assert!(fix_here.read(harness.app()).is_open());

    send(
        &mut harness,
        &fix_here,
        "Make the Conduit Map label slightly brighter",
    );
    pump_until(&mut harness, "the thread starts", |h| {
        fix_here.read(h.app()).thread_id().is_some()
    });

    {
        let ctrl = fix_here.read(harness.app());
        assert_eq!(ctrl.thread_id(), Some("thread-mock-1"));
        assert_eq!(*ctrl.status(), FixHereThreadState::Completed);
        assert!(ctrl.messages().iter().any(|m| {
            m.role == FixHereMessageRole::Agent && m.text.contains("Patched the button alignment")
        }));
        let starts = transport.starts.lock().unwrap();
        assert_eq!(starts.len(), 1);
        assert_eq!(starts[0].project_dir, PathBuf::from("/tmp/btv-repo"));
        assert!(starts[0].message.contains("Conduit Map"));
        assert!(starts[0].message.contains("Active view: Magazine"));
        assert!(starts[0].generate_title);
        assert_eq!(starts[0].model, None, "no model picked: transport default");
        assert_eq!(starts[0].worktree, None);
    }

    // Follow-up message goes to the same thread, without repeating the context block.
    send(&mut harness, &fix_here, "Also add 2px horizontal padding");
    pump_until(&mut harness, "the follow-up is sent", |_| {
        !transport.followups.lock().unwrap().is_empty()
    });
    {
        let followups = transport.followups.lock().unwrap();
        assert_eq!(followups.len(), 1);
        assert_eq!(followups[0].0, "thread-mock-1");
        assert_eq!(followups[0].1, "Also add 2px horizontal padding");
    }
    pump_until(&mut harness, "the reply lands", |h| {
        fix_here
            .read(h.app())
            .messages()
            .iter()
            .any(|m| m.text == "Applied follow-up tweak.")
    });
    assert_eq!(
        transcript(&harness, &fix_here)
            .iter()
            .filter(|(role, _)| *role != FixHereMessageRole::System)
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>(),
        vec![
            "Make the Conduit Map label slightly brighter",
            "Patched the button alignment.",
            "Also add 2px horizontal padding",
            "Applied follow-up tweak.",
        ]
    );

    // Switching scope to vendored gedk starts a fresh thread in the vendored checkout.
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.set_scope(FixHereScope::Gedk, cx);
        ctrl.send_prompt("Fix popup shadow contrast".to_string(), cx);
    });
    pump_until(&mut harness, "the second thread starts", |h| {
        fix_here.read(h.app()).thread_id() == Some("thread-mock-2")
    });
    let starts = transport.starts.lock().unwrap();
    assert_eq!(starts.len(), 2);
    assert_eq!(
        starts[1].project_dir,
        PathBuf::from("/tmp/vendor/gedk")
    );
}

#[test]
fn context_menu_copy_ui_context_writes_clipboard() {
    let transport = Arc::new(ReplyTransport::new());
    let config = FixHereConfig::for_t3_code("Beyond the Veil", "/tmp/btv-repo")
        .vendored_gedk(None)
        .transport(transport);
    let (mut harness, _fix_here) = open(config);
    assert!(harness.right_click_by_name("Conduit Map"));
    // Item 0: Fix..., separator skipped, Item 1: Copy UI context.
    harness.press_key("down", Modifiers::empty());
    harness.press_key("enter", Modifiers::empty());
    let clip = harness.app().clipboard();
    assert!(clip.contains("Beyond the Veil"));
    assert!(clip.contains("Conduit Map"));
}

#[test]
fn changes_tab_renders_local_diff_preview() {
    let transport = Arc::new(ReplyTransport::new());
    let config = FixHereConfig::for_t3_code("Beyond the Veil", "/tmp/btv-repo")
        .transport(transport);
    let (mut harness, fix_here) = open(config);
    open_popup(&mut harness, &fix_here);

    // Populate a local diff preview as if the agent edited a file.
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.patch_preview = Some(FixHerePatchPreview {
            repo_dir: PathBuf::from("/tmp/btv-repo"),
            status_summary: " M app/src/ui/mod.rs\n".to_string(),
            files_changed: 1,
            insertions: 2,
            deletions: 1,
            diff: "diff --git a/app/src/ui/mod.rs b/app/src/ui/mod.rs\n@@ -1 +1,2 @@\n-old line\n+SECRET_DIFF_HUNK\n"
                .to_string(),
        });
        ctrl.set_tab(FixHereTab::Changes, cx);
    });
    harness.draw();

    // The Changes tab shows the files and the diff.
    harness.assert_has_text("1 file(s) changed, +2 / -1 lines in /tmp/btv-repo");
    harness.assert_has_text("M app/src/ui/mod.rs");
    harness.assert_has_text("+SECRET_DIFF_HUNK");
    harness.assert_has_text("-old line");
}

/// A transport that cannot queue: a message typed while the agent works waits for the run.
#[test]
fn transport_without_queueing_gets_the_message_when_the_run_settles() {
    struct SlowTransport {
        running: Mutex<bool>,
        sends: Mutex<Vec<String>>,
    }
    impl AgentTransport for SlowTransport {
        fn name(&self) -> &str {
            "Slow Agent"
        }
        fn start_thread(&self, _req: &AgentStartRequest) -> Result<AgentStartResponse, String> {
            Ok(AgentStartResponse {
                thread_id: "slow-1".to_string(),
                ..Default::default()
            })
        }
        fn send_message(&self, _id: &str, message: &str) -> Result<Option<String>, String> {
            self.sends.lock().unwrap().push(message.to_string());
            Ok(Some("Second reply.".to_string()))
        }
        fn poll_thread(&self, thread_id: &str) -> Result<AgentThreadSnapshot, String> {
            let running = *self.running.lock().unwrap();
            Ok(AgentThreadSnapshot {
                thread_id: thread_id.to_string(),
                status: if running { "running" } else { "completed" }.to_string(),
                messages: if running {
                    Vec::new()
                } else {
                    vec![FixHereMessage::agent("First reply.")]
                },
                ..Default::default()
            })
        }
    }

    let transport = Arc::new(SlowTransport {
        running: Mutex::new(true),
        sends: Mutex::new(Vec::new()),
    });
    let config = FixHereConfig::for_t3_code("Demo", "/tmp/demo-repo").transport(transport.clone());
    let (mut harness, fix_here) = open(config);
    open_popup(&mut harness, &fix_here);

    send(&mut harness, &fix_here, "First");
    pump_until(&mut harness, "the run is seen", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Running
            && fix_here.read(h.app()).capabilities().is_some()
    });
    send(&mut harness, &fix_here, "Second");
    for _ in 0..20 {
        harness.app_mut().drain_foreground_tasks();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        transport.sends.lock().unwrap().is_empty(),
        "held while the agent works"
    );
    harness.draw();
    harness.assert_has_text("A message you send now goes out when it finishes.");
    assert!(
        fix_here
            .read(harness.app())
            .messages()
            .iter()
            .any(|m| m.text == "Second" && m.pending)
    );

    *transport.running.lock().unwrap() = false;
    pump_until(&mut harness, "the held message goes out", |_| {
        transport.sends.lock().unwrap().as_slice() == ["Second".to_string()]
    });
    pump_until(&mut harness, "both replies show", |h| {
        let texts: Vec<_> = transcript(h, &fix_here)
            .into_iter()
            .filter(|(role, _)| *role == FixHereMessageRole::Agent)
            .map(|(_, text)| text)
            .collect();
        texts == ["First reply.", "Second reply."]
    });
}

#[test]
fn a_conversation_the_host_shows_is_followed_without_the_popup() {
    let host = FakeHost::new(false);
    host.add_thread(HostThread {
        id: "t-shown".to_string(),
        status: "completed".to_string(),
        messages: vec![FixHereMessage::agent("From last time.")],
        ..Default::default()
    });
    let cfg = FixHereConfig::for_t3_code("Demo App", PathBuf::from("."))
        .vendored_gedk(None)
        .transport(host.clone());
    let (mut harness, fix_here) = open(cfg);
    let reads = |h: &Harness, text: &str| {
        fix_here.read(h.app()).messages().iter().any(|m| m.text == text)
    };
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.restore_thread_session("t-shown", FixHereScope::App, false, cx);
        ctrl.set_shown_by_host(true, cx);
    });
    pump_until(&mut harness, "the earlier messages load", |h| reads(h, "From last time."));
    host.thread("t-shown", |t| t.messages.push(FixHereMessage::agent("Sent elsewhere.")));
    pump_until(&mut harness, "a later message arrives", |h| reads(h, "Sent elsewhere."));
}

#[test]
fn a_message_can_join_the_run_instead_of_waiting_for_it() {
    for steers in [false, true] {
        let host = FakeHost::connected();
        let cfg = FixHereConfig::for_t3_code("Demo App", PathBuf::from("."))
            .vendored_gedk(None)
            .transport(host.clone());
        let (mut harness, fix_here) = open(cfg);
        start_thread(&mut harness, &fix_here, "Build it");
        host.thread("t-1", |t| t.status = "running".to_string());
        pump_until(&mut harness, "the run is seen", |h| {
            *fix_here.read(h.app()).status() == FixHereThreadState::Running
        });
        harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
            ctrl.set_steers_while_busy(steers);
            ctrl.send_prompt("Make it one view".to_string(), cx);
        });
        let steered = |host: &FakeHost| {
            host.with(|s| s.option_sends.iter().any(|(_, _, o)| o.mode == AgentSendMode::Steer))
        };
        if steers {
            pump_until(&mut harness, "the message joins the run", |_| steered(&host));
        } else {
            pump_until(&mut harness, "the message is taken", |h| {
                !fix_here.read(h.app()).messages().iter().any(|m| m.pending)
            });
            assert!(!steered(&host));
        }
    }
}

#[test]
fn a_preamble_reaches_the_agent_but_not_a_draft_that_comes_back() {
    struct FlakyTransport {
        sent: Mutex<Vec<String>>,
    }
    impl AgentTransport for FlakyTransport {
        fn name(&self) -> &str {
            "Flaky"
        }
        fn start_thread(&self, req: &AgentStartRequest) -> Result<AgentStartResponse, String> {
            self.sent.lock().unwrap().push(req.message.clone());
            Err("Can't reach the agent.".to_string())
        }
        fn send_message(&self, _id: &str, _message: &str) -> Result<Option<String>, String> {
            Err("unused".to_string())
        }
        fn poll_thread(&self, _id: &str) -> Result<AgentThreadSnapshot, String> {
            Err("unused".to_string())
        }
    }
    let transport = Arc::new(FlakyTransport {
        sent: Mutex::new(Vec::new()),
    });
    let config =
        FixHereConfig::for_t3_code("Demo", "/tmp/demo-repo").transport(transport.clone());
    let (mut harness, fix_here) = open(config);
    open_popup(&mut harness, &fix_here);
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.set_message_preamble(Some("[Editing view a: A]\nOnly this view.".to_string()));
        ctrl.send_prompt("Fix the label\n\nand the color".to_string(), cx);
        // A preamble set while the message is on its way is not the one it was sent with.
        ctrl.set_message_preamble(None);
    });
    pump_until(&mut harness, "the send fails", |h| {
        matches!(
            fix_here.read(h.app()).status(),
            FixHereThreadState::Error(_)
        )
    });
    let sent = transport.sent.lock().unwrap()[0].clone();
    assert!(
        sent.ends_with("[Editing view a: A]\nOnly this view.\n\nFix the label\n\nand the color"),
        "{sent}"
    );
    let ctrl = fix_here.read(harness.app());
    assert_eq!(
        ctrl.composer().read(harness.app()).text(),
        "Fix the label\n\nand the color"
    );
}

#[test]
fn failed_start_reports_the_error_and_returns_the_text() {
    struct DownTransport;
    impl AgentTransport for DownTransport {
        fn name(&self) -> &str {
            "Down Agent"
        }
        fn start_thread(&self, _req: &AgentStartRequest) -> Result<AgentStartResponse, String> {
            Err("Can't reach the agent.".to_string())
        }
        fn send_message(&self, _id: &str, _message: &str) -> Result<Option<String>, String> {
            Err("unused".to_string())
        }
        fn poll_thread(&self, _id: &str) -> Result<AgentThreadSnapshot, String> {
            Err("unused".to_string())
        }
    }
    let config =
        FixHereConfig::for_t3_code("Demo", "/tmp/demo-repo").transport(Arc::new(DownTransport));
    let (mut harness, fix_here) = open(config);
    open_popup(&mut harness, &fix_here);

    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.attach_files([PathBuf::from("/tmp/shot.png")], cx);
        ctrl.send_prompt("Fix the label".to_string(), cx);
        ctrl.send_prompt("And the icon".to_string(), cx);
    });
    pump_until(&mut harness, "the error shows", |h| {
        matches!(
            fix_here.read(h.app()).status(),
            FixHereThreadState::Error(_)
        )
    });
    let ctrl = fix_here.read(harness.app());
    assert_eq!(ctrl.thread_id(), None);
    assert_eq!(
        ctrl.composer().read(harness.app()).text(),
        "Fix the label\n\nAttached files:\n- /tmp/shot.png\n\nAnd the icon",
        "nothing typed is lost"
    );
    assert_eq!(
        transcript(&harness, &fix_here),
        vec![(
            FixHereMessageRole::System,
            "Can't reach the agent.".to_string()
        )]
    );
    harness.assert_has_text("Can't reach the agent.");
}

// ---------------------------------------------------------------------------------------------
// A scripted agent host with every capability.
// ---------------------------------------------------------------------------------------------

#[derive(Default, Clone)]
struct HostThread {
    id: String,
    title: String,
    status: String,
    waiting_for_input: bool,
    messages: Vec<FixHereMessage>,
    model: AgentModelSelection,
    tasks: Vec<AgentBackgroundTask>,
    created_by: String,
    worktree_path: Option<PathBuf>,
    branch: Option<String>,
    /// Set on a subagent's thread, which is read-only.
    parent: Option<String>,
    requests: Vec<AgentPendingRequest>,
    approvals: Vec<AgentApprovalRequest>,
    queue: Vec<AgentQueuedMessage>,
    activity: Vec<AgentActivityItem>,
    /// Whole text of the activity entries the host cut short, by item id.
    full_texts: Vec<(String, String)>,
    archived: bool,
    settled: bool,
    pinned: bool,
    snoozed: bool,
    runtime_mode: Option<String>,
    interaction_mode: Option<String>,
    run_count: usize,
    /// When non-zero, `send_message` leaves `status` at `"completed"` for this many polls
    /// after persisting the user message (modeling T3's async run-startup race).
    stale_completed_polls_after_send: usize,
}

#[derive(Default)]
struct HostState {
    threads: Vec<HostThread>,
    starts: Vec<AgentStartRequest>,
    sends: Vec<(String, String)>,
    configures: Vec<(String, AgentModelSelection)>,
    interrupts: Vec<String>,
    polls: usize,
    /// Polls that fail before polls work again.
    failing_polls: usize,
    /// The user approved the connection page.
    approved: bool,
    connected: bool,
    connect_cancelled: bool,
    renames: Vec<(String, Option<String>)>,
    organized: Vec<(String, AgentThreadAction)>,
    answers: Vec<(String, String, Vec<(String, Vec<String>)>)>,
    cancelled_queue: Vec<String>,
    steered_queue: Vec<String>,
    option_sends: Vec<(String, String, AgentSendOptions)>,
    edited_queue: Vec<(String, String)>,
    moved_queue: Vec<(String, Option<String>)>,
    uploads: Vec<(String, String, Vec<PathBuf>)>,
    /// The session for approvals and mode changes is open.
    operator_open: bool,
    operator_opens: usize,
    /// `(thread, request, decision, feedback)` of every answered approval.
    approval_answers: Vec<(String, String, String, Option<String>)>,
    /// `(thread, kind, mode)` of every mode change on a running thread.
    mode_sets: Vec<(String, &'static str, String)>,
}

struct FakeHost {
    state: Mutex<HostState>,
    can_interrupt: bool,
    /// The host keeps stop, rename, uploads and the rest behind a connection.
    connectable: bool,
    /// The host takes approvals and mode changes on a session the user allows.
    operator: bool,
}

impl FakeHost {
    fn new(can_interrupt: bool) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(HostState::default()),
            can_interrupt,
            connectable: false,
            operator: false,
        })
    }

    /// A host that offers its extended features once the user connects.
    fn connectable() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(HostState::default()),
            can_interrupt: false,
            connectable: true,
            operator: false,
        })
    }

    /// A connected host that also takes approvals and mode changes, once the user allows it.
    fn with_operator() -> Arc<Self> {
        let host = Arc::new(Self {
            state: Mutex::new(HostState::default()),
            can_interrupt: false,
            connectable: true,
            operator: true,
        });
        host.with(|s| s.connected = true);
        host
    }

    fn require_operator(&self) -> Result<(), String> {
        if self.with(|s| s.operator_open) {
            Ok(())
        } else {
            Err("Allow approvals in Settings first.".to_string())
        }
    }

    /// A connectable host the user already approved.
    fn connected() -> Arc<Self> {
        let host = Self::connectable();
        host.with(|s| s.connected = true);
        host
    }

    fn require_connection(&self) -> Result<(), String> {
        if self.with(|s| s.connected) {
            Ok(())
        } else {
            Err("Connect to Fake Host in Settings first.".to_string())
        }
    }

    fn with<R>(&self, f: impl FnOnce(&mut HostState) -> R) -> R {
        f(&mut self.state.lock().unwrap())
    }

    fn thread<R>(&self, id: &str, f: impl FnOnce(&mut HostThread) -> R) -> R {
        self.with(|state| {
            let thread = state
                .threads
                .iter_mut()
                .find(|t| t.id == id)
                .unwrap_or_else(|| panic!("no thread {id}"));
            f(thread)
        })
    }

    /// The agent writes `text` and the run ends.
    fn reply(&self, id: &str, text: &str) {
        self.thread(id, |t| {
            t.messages.push(FixHereMessage::agent(text));
            t.status = "completed".to_string();
            t.waiting_for_input = false;
        });
    }

    fn add_thread(&self, thread: HostThread) {
        self.with(|state| state.threads.push(thread));
    }
}

impl AgentTransport for FakeHost {
    fn name(&self) -> &str {
        "Fake Host"
    }

    fn start_thread(&self, req: &AgentStartRequest) -> Result<AgentStartResponse, String> {
        self.with(|state| {
            state.starts.push(req.clone());
            let id = format!("t-{}", state.threads.len() + 1);
            state.threads.push(HostThread {
                id: id.clone(),
                title: req.title.clone(),
                status: "running".to_string(),
                messages: vec![FixHereMessage::user(req.message.clone())],
                model: req
                    .model
                    .clone()
                    .unwrap_or_else(|| AgentModelSelection::new("claudeAgent", "model-a")),
                created_by: "user".to_string(),
                worktree_path: req
                    .worktree
                    .as_ref()
                    .map(|_| PathBuf::from("/tmp/worktrees/fix")),
                branch: Some("main".to_string()),
                runtime_mode: req.runtime_mode.clone(),
                interaction_mode: req.interaction_mode.clone(),
                ..Default::default()
            });
            if !req.attachments.is_empty() {
                state
                    .uploads
                    .push((id.clone(), req.message.clone(), req.attachments.clone()));
            }
            Ok(AgentStartResponse {
                thread_id: id.clone(),
                link: Some(format!("https://host.test/{id}")),
                initial_reply: None,
                status: Some("running".to_string()),
            })
        })
    }

    fn send_message(&self, thread_id: &str, message: &str) -> Result<Option<String>, String> {
        self.with(|state| {
            state
                .sends
                .push((thread_id.to_string(), message.to_string()));
            let thread = state
                .threads
                .iter_mut()
                .find(|t| t.id == thread_id)
                .ok_or_else(|| format!("no thread {thread_id}"))?;
            thread.messages.push(FixHereMessage::user(message));
            if thread.stale_completed_polls_after_send == 0 {
                thread.status = "running".to_string();
            }
            thread.waiting_for_input = false;
            Ok(None)
        })
    }

    fn poll_thread(&self, thread_id: &str) -> Result<AgentThreadSnapshot, String> {
        self.with(|state| {
            state.polls += 1;
            if state.failing_polls > 0 {
                state.failing_polls -= 1;
                return Err("The agent host did not answer.".to_string());
            }
            let thread = state
                .threads
                .iter_mut()
                .find(|t| t.id == thread_id)
                .ok_or_else(|| format!("no thread {thread_id}"))?;
            if thread.stale_completed_polls_after_send > 0 {
                thread.stale_completed_polls_after_send -= 1;
            }
            Ok(AgentThreadSnapshot {
                thread_id: thread.id.clone(),
                status: thread.status.clone(),
                waiting_for_input: thread.waiting_for_input,
                link: Some(format!("https://host.test/{}", thread.id)),
                messages: thread.messages.clone(),
                title: Some(thread.title.clone()),
                model: Some(AgentModelSelection::new(
                    thread.model.provider.clone(),
                    thread.model.model.clone(),
                )),
                branch: thread.branch.clone(),
                worktree_path: thread.worktree_path.clone(),
                runtime_mode: thread
                    .runtime_mode
                    .clone()
                    .or_else(|| Some("full-access".to_string())),
                interaction_mode: thread
                    .interaction_mode
                    .clone()
                    .or_else(|| Some("default".to_string())),
                pending_request_count: (thread.requests.len() + thread.approvals.len())
                    .max(usize::from(thread.waiting_for_input)),
                archived: thread.archived,
                settled: thread.settled,
                pinned: thread.pinned,
                snoozed: thread.snoozed,
                snoozed_until: thread
                    .snoozed
                    .then(|| "2026-12-16T09:00:00.000Z".to_string()),
                background_tasks: thread.tasks.clone(),
                run_count: thread.run_count.max(1),
                item_count: thread.messages.len() * 3,
                parent_thread_id: thread.parent.clone(),
                read_only: thread.parent.is_some(),
                ..Default::default()
            })
        })
    }

    fn capabilities(&self) -> AgentCapabilities {
        let gated = self.connection_capabilities();
        let operator_open = self.operator && self.with(|s| s.operator_open);
        AgentCapabilities {
            full_transcript: true,
            queue_while_busy: true,
            list_threads: true,
            configure_model: true,
            worktrees: true,
            generated_titles: true,
            interrupt: self.can_interrupt || gated.interrupt,
            operator: match (self.operator, operator_open) {
                (false, _) => AgentConnection::NotNeeded,
                (true, false) => AgentConnection::Disconnected,
                (true, true) => AgentConnection::Connected,
            },
            approvals: operator_open,
            change_modes: operator_open,
            ..gated
        }
    }

    fn open_operator_session(&self) -> Result<(), String> {
        self.with(|s| {
            s.operator_open = true;
            s.operator_opens += 1;
        });
        Ok(())
    }

    fn close_operator_session(&self) -> Result<(), String> {
        self.with(|s| s.operator_open = false);
        Ok(())
    }

    fn operator_session_expiry(&self) -> Option<String> {
        self.with(|s| s.operator_open)
            .then(|| "2026-12-16T17:30:00.000Z".to_string())
    }

    fn pending_approvals(&self, thread_id: &str) -> Result<Vec<AgentApprovalRequest>, String> {
        self.require_operator()?;
        Ok(self.thread(thread_id, |t| t.approvals.clone()))
    }

    fn respond_approval(
        &self,
        thread_id: &str,
        request_id: &str,
        decision: &str,
        feedback: Option<&str>,
    ) -> Result<(), String> {
        self.require_operator()?;
        self.thread(thread_id, |t| {
            t.approvals.retain(|r| r.request_id != request_id);
            if t.approvals.is_empty() && t.requests.is_empty() {
                t.waiting_for_input = false;
                t.status = "running".to_string();
            }
        });
        self.with(|s| {
            s.approval_answers.push((
                thread_id.to_string(),
                request_id.to_string(),
                decision.to_string(),
                feedback.map(str::to_string),
            ));
        });
        Ok(())
    }

    fn set_runtime_mode(&self, thread_id: &str, mode: &str) -> Result<(), String> {
        self.require_operator()?;
        self.thread(thread_id, |t| t.runtime_mode = Some(mode.to_string()));
        self.with(|s| {
            s.mode_sets
                .push((thread_id.to_string(), "runtime", mode.to_string()))
        });
        Ok(())
    }

    fn set_interaction_mode(&self, thread_id: &str, mode: &str) -> Result<(), String> {
        self.require_operator()?;
        self.thread(thread_id, |t| t.interaction_mode = Some(mode.to_string()));
        self.with(|s| {
            s.mode_sets
                .push((thread_id.to_string(), "interaction", mode.to_string()))
        });
        Ok(())
    }

    fn list_threads(&self, _project_dir: &Path) -> Result<Vec<AgentThreadSummary>, String> {
        self.with(|state| {
            Ok(state
                .threads
                .iter()
                .rev()
                .map(|t| AgentThreadSummary {
                    thread_id: t.id.clone(),
                    title: t.title.clone(),
                    status: t.status.clone(),
                    waiting_for_input: t.waiting_for_input,
                    link: Some(format!("https://host.test/{}", t.id)),
                    model: Some(AgentModelSelection::new(
                        t.model.provider.clone(),
                        t.model.model.clone(),
                    )),
                    created_by: Some(t.created_by.clone()),
                    parent_thread_id: t.parent.clone(),
                    updated_at: Some("2026-12-16T05:56:29.127Z".to_string()),
                    background_task_count: t.tasks.len(),
                })
                .collect())
        })
    }

    fn thread_model(&self, thread_id: &str) -> Result<AgentModelSelection, String> {
        Ok(self.thread(thread_id, |t| t.model.clone()))
    }

    fn configure_thread(
        &self,
        thread_id: &str,
        selection: &AgentModelSelection,
    ) -> Result<AgentModelSelection, String> {
        self.with(|state| {
            state
                .configures
                .push((thread_id.to_string(), selection.clone()));
        });
        self.thread(thread_id, |t| t.model = selection.clone());
        Ok(selection.clone())
    }

    fn interrupt_thread(&self, thread_id: &str) -> Result<(), String> {
        self.with(|state| state.interrupts.push(thread_id.to_string()));
        self.thread(thread_id, |t| t.status = "interrupted".to_string());
        Ok(())
    }

    fn begin_connect(&self) -> Result<String, String> {
        self.with(|s| s.connect_cancelled = false);
        Ok("https://host.test/connect-agent?client=demo".to_string())
    }

    fn finish_connect(&self) -> Result<(), String> {
        for _ in 0..2_000 {
            let (approved, cancelled) = self.with(|s| (s.approved, s.connect_cancelled));
            if cancelled {
                return Err("Connecting was cancelled.".to_string());
            }
            if approved {
                self.with(|s| s.connected = true);
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Err("Nobody approved the connection in time. Try again.".to_string())
    }

    fn cancel_connect(&self) {
        self.with(|s| s.connect_cancelled = true);
    }

    fn disconnect(&self) -> Result<(), String> {
        self.with(|s| {
            s.connected = false;
            s.approved = false;
        });
        Ok(())
    }

    fn rename_thread(&self, thread_id: &str, title: Option<&str>) -> Result<(), String> {
        self.require_connection()?;
        self.with(|s| {
            s.renames
                .push((thread_id.to_string(), title.map(str::to_string)))
        });
        self.thread(thread_id, |t| {
            t.title = title.unwrap_or("A generated title").to_string();
        });
        Ok(())
    }

    fn organize_thread(&self, thread_id: &str, action: AgentThreadAction) -> Result<(), String> {
        self.require_connection()?;
        self.with(|s| s.organized.push((thread_id.to_string(), action)));
        self.thread(thread_id, |t| match action {
            AgentThreadAction::Archive => t.archived = true,
            AgentThreadAction::Unarchive => t.archived = false,
            AgentThreadAction::Settle => t.settled = true,
            AgentThreadAction::Unsettle => t.settled = false,
            AgentThreadAction::Pin => t.pinned = true,
            AgentThreadAction::Unpin => t.pinned = false,
            AgentThreadAction::Snooze(_) => t.snoozed = true,
            AgentThreadAction::Unsnooze => t.snoozed = false,
            AgentThreadAction::MarkUnread => {}
        });
        Ok(())
    }

    fn send_attachments(
        &self,
        thread_id: &str,
        message: &str,
        files: &[PathBuf],
    ) -> Result<(), String> {
        self.require_connection()?;
        self.with(|s| {
            s.uploads
                .push((thread_id.to_string(), message.to_string(), files.to_vec()))
        });
        self.send_message(thread_id, message).map(|_| ())
    }

    fn pending_requests(&self, thread_id: &str) -> Result<Vec<AgentPendingRequest>, String> {
        self.require_connection()?;
        Ok(self.thread(thread_id, |t| t.requests.clone()))
    }

    fn answer_request(
        &self,
        thread_id: &str,
        request_id: &str,
        answers: &[(String, Vec<String>)],
    ) -> Result<(), String> {
        self.require_connection()?;
        self.with(|s| {
            s.answers.push((
                thread_id.to_string(),
                request_id.to_string(),
                answers.to_vec(),
            ))
        });
        self.thread(thread_id, |t| {
            t.requests.retain(|r| r.request_id != request_id);
            t.waiting_for_input = false;
            t.status = "running".to_string();
        });
        Ok(())
    }

    fn queued_messages(&self, thread_id: &str) -> Result<Vec<AgentQueuedMessage>, String> {
        self.require_connection()?;
        Ok(self.thread(thread_id, |t| t.queue.clone()))
    }

    fn cancel_queued(&self, thread_id: &str, run_id: &str) -> Result<(), String> {
        self.require_connection()?;
        self.with(|s| s.cancelled_queue.push(run_id.to_string()));
        self.thread(thread_id, |t| t.queue.retain(|m| m.run_id != run_id));
        Ok(())
    }

    fn steer_with_queued(&self, thread_id: &str, run_id: &str) -> Result<(), String> {
        self.require_connection()?;
        self.with(|s| s.steered_queue.push(run_id.to_string()));
        self.thread(thread_id, |t| t.queue.retain(|m| m.run_id != run_id));
        Ok(())
    }

    fn queued_text(&self, thread_id: &str, run_id: &str) -> Result<String, String> {
        self.require_connection()?;
        self.thread(thread_id, |t| {
            t.queue
                .iter()
                .find(|m| m.run_id == run_id)
                // The list cuts long messages short; this returns all of it.
                .map(|m| {
                    format!(
                        "{}{}",
                        m.text,
                        if m.truncated { " and the rest" } else { "" }
                    )
                })
                .ok_or_else(|| "That message already ran.".to_string())
        })
    }

    fn edit_queued(&self, thread_id: &str, run_id: &str, text: &str) -> Result<(), String> {
        self.require_connection()?;
        self.with(|s| s.edited_queue.push((run_id.to_string(), text.to_string())));
        self.thread(thread_id, |t| {
            if let Some(queued) = t.queue.iter_mut().find(|m| m.run_id == run_id) {
                queued.text = text.to_string();
                queued.truncated = false;
            }
        });
        Ok(())
    }

    fn move_queued(
        &self,
        thread_id: &str,
        run_id: &str,
        before: Option<&str>,
    ) -> Result<(), String> {
        self.require_connection()?;
        self.with(|s| {
            s.moved_queue
                .push((run_id.to_string(), before.map(str::to_string)))
        });
        self.thread(thread_id, |t| {
            let Some(from) = t.queue.iter().position(|m| m.run_id == run_id) else {
                return;
            };
            let moved = t.queue.remove(from);
            let to = before
                .and_then(|before| t.queue.iter().position(|m| m.run_id == before))
                .unwrap_or(t.queue.len());
            t.queue.insert(to, moved);
        });
        Ok(())
    }

    fn send_with_options(
        &self,
        thread_id: &str,
        message: &str,
        options: AgentSendOptions,
    ) -> Result<(), String> {
        self.require_connection()?;
        self.with(|s| {
            s.option_sends
                .push((thread_id.to_string(), message.to_string(), options))
        });
        self.thread(thread_id, |t| {
            t.messages.push(FixHereMessage::user(message));
            t.status = "running".to_string();
        });
        Ok(())
    }

    fn thread_activity(
        &self,
        thread_id: &str,
        limit: usize,
        before: Option<u64>,
    ) -> Result<AgentActivityPage, String> {
        self.require_connection()?;
        Ok(self.thread(thread_id, |t| {
            let upto: Vec<AgentActivityItem> = t
                .activity
                .iter()
                .filter(|item| before.is_none_or(|before| item.position < before))
                .cloned()
                .collect();
            let start = upto.len().saturating_sub(limit);
            AgentActivityPage {
                earlier: (start > 0).then(|| upto[start].position),
                items: upto[start..].to_vec(),
            }
        }))
    }

    fn activity_item_text(&self, thread_id: &str, item_id: &str) -> Result<String, String> {
        self.require_connection()?;
        self.thread(thread_id, |t| {
            t.full_texts
                .iter()
                .find(|(id, _)| id == item_id)
                .map(|(_, text)| text.clone())
                .ok_or_else(|| "That entry is no longer in the thread.".to_string())
        })
    }

    fn model_catalog(&self) -> Result<Vec<AgentModelOffer>, String> {
        self.require_connection()?;
        Ok(vec![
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
                provider: "codex".to_string(),
                provider_label: "Codex".to_string(),
                model: "model-z".to_string(),
                label: None,
                options: Vec::new(),
            },
        ])
    }
}

impl FakeHost {
    fn connection_capabilities(&self) -> AgentCapabilities {
        if !self.connectable {
            return AgentCapabilities::default();
        }
        let connected = self.with(|s| s.connected);
        AgentCapabilities {
            interrupt: connected,
            connection: if connected {
                AgentConnection::Connected
            } else {
                AgentConnection::Disconnected
            },
            rename: connected,
            organize: connected,
            upload_attachments: connected,
            questions: connected,
            queue_control: connected,
            send_modes: connected,
            model_catalog: connected,
            activity: connected,
            start_modes: connected,
            ..Default::default()
        }
    }
}

fn open_with_host(host: &Arc<FakeHost>) -> (Harness, Entity<FixHereController>) {
    let config = FixHereConfig::for_t3_code("Demo", "/tmp/demo-repo")
        .vendored_gedk(None)
        .transport(host.clone());
    open(config)
}

fn start_thread(harness: &mut Harness, fix_here: &Entity<FixHereController>, prompt: &str) {
    open_popup(harness, fix_here);
    send(harness, fix_here, prompt);
    pump_until(harness, "the thread starts", |h| {
        fix_here.read(h.app()).thread_id().is_some()
    });
}

#[test]
fn transcript_mirrors_the_thread_including_turns_from_other_clients() {
    let host = FakeHost::new(false);
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Make the label brighter");

    // The host holds the context block; the popup shows only what was typed.
    let opening = host.thread("t-1", |t| t.messages[0].text.clone());
    assert!(opening.starts_with(transcript::CONTEXT_HEADING));
    assert!(opening.contains("- Element name: Conduit Map"));
    assert!(opening.ends_with("## User Request\nMake the label brighter"));
    pump_until(&mut harness, "the opening message is acknowledged", |h| {
        let ctrl = fix_here.read(h.app());
        ctrl.messages()
            .iter()
            .any(|m| m.text == "Make the label brighter" && !m.pending)
    });
    {
        let ctrl = fix_here.read(harness.app());
        assert_eq!(*ctrl.status(), FixHereThreadState::Running);
        assert_eq!(
            ctrl.thread_title(),
            Some("Fix Demo: Button \"Conduit Map\"")
        );
        assert_eq!(ctrl.thread_link(), Some("https://host.test/t-1"));
        assert_eq!(ctrl.model().map(|m| m.model.as_str()), Some("model-a"));
        assert_eq!(ctrl.thread_details().branch.as_deref(), Some("main"));
    }
    harness.assert_has_text("Fix Demo: Button \"Conduit Map\" · model-a · full-access");

    // The agent answers in Markdown, then someone continues the thread from another client.
    host.thread("t-1", |t| {
        t.messages.push(FixHereMessage::agent(
            "## Done\n\nRaised the **label** contrast in `ui/mod.rs`.\n\n- Checked dark mode\n- Ran the tests",
        ));
        t.messages
            .push(FixHereMessage::user("Typed on my phone: also bump the icon"));
        t.messages.push(FixHereMessage::agent("Icon bumped."));
        t.status = "completed".to_string();
    });
    pump_until(&mut harness, "the thread settles", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Completed
    });

    assert_eq!(
        transcript(&harness, &fix_here)
            .into_iter()
            .filter(|(role, _)| *role != FixHereMessageRole::System)
            .map(|(_, text)| text)
            .collect::<Vec<_>>(),
        vec![
            "Make the label brighter".to_string(),
            "## Done\n\nRaised the **label** contrast in `ui/mod.rs`.\n\n- Checked dark mode\n- Ran the tests".to_string(),
            "Typed on my phone: also bump the icon".to_string(),
            "Icon bumped.".to_string(),
        ]
    );

    // Agent replies render as Markdown blocks, not as raw markup.
    let texts = harness.text_content();
    assert!(texts.iter().any(|t| t == "Done"), "{texts:?}");
    assert!(
        texts
            .iter()
            .any(|t| t == "Raised the label contrast in `ui/mod.rs`."),
        "{texts:?}"
    );
    assert!(texts.iter().any(|t| t == "Checked dark mode"));
    assert!(!texts.iter().any(|t| t.contains("## Done")));
    assert!(harness.find_by_name("Send Follow-Up").is_some());

    // Copy one reply, then the whole transcript.
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        let idx = ctrl
            .messages()
            .iter()
            .position(|m| m.text == "Icon bumped.")
            .unwrap();
        ctrl.copy_message(idx, cx);
    });
    assert_eq!(harness.app().clipboard(), "Icon bumped.");
    assert!(harness.click_by_name("Copy Transcript"));
    let copied = harness.app().clipboard();
    assert!(copied.starts_with("# Fix Demo: Button \"Conduit Map\"\n\n"));
    assert!(copied.contains("## You\n\nTyped on my phone: also bump the icon"));
    assert!(copied.contains("## Fake Host\n\nIcon bumped."));
}

#[test]
fn message_sent_while_the_agent_works_is_queued_as_the_next_turn() {
    let host = FakeHost::new(false);
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "First request");
    pump_until(&mut harness, "the run is seen", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Running
            && !fix_here.read(h.app()).transcript.has_unacknowledged()
    });
    assert!(harness.find_by_name("Queue Message").is_some());
    harness.assert_has_text("A message you send now runs as its next turn.");
    harness.assert_has_text("To stop this run, open the thread in Fake Host.");
    assert!(harness.find_by_name("Stop").is_none());

    // Type and send through the composer while the agent is still working.
    harness.type_text("Second request");
    assert!(harness.click_by_name("Queue Message"));
    pump_until(&mut harness, "the host takes the second message", |_| {
        host.with(|s| s.sends.len()) == 1
    });
    assert_eq!(
        host.with(|s| s.sends.clone()),
        vec![("t-1".to_string(), "Second request".to_string())]
    );
    assert_eq!(
        host.with(|s| s.starts.len()),
        1,
        "the second message joins the thread; it does not start another"
    );

    host.reply("t-1", "Both done.");
    pump_until(&mut harness, "the thread settles", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Completed
    });
    assert_eq!(
        transcript(&harness, &fix_here)
            .into_iter()
            .filter(|(role, _)| *role != FixHereMessageRole::System)
            .map(|(_, text)| text)
            .collect::<Vec<_>>(),
        vec!["First request", "Second request", "Both done."]
    );
    assert!(
        fix_here
            .read(harness.app())
            .messages()
            .iter()
            .all(|m| !m.pending)
    );
}

#[test]
fn a_waiting_thread_takes_the_next_message_as_the_answer() {
    let host = FakeHost::new(false);
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Rename the button");

    host.thread("t-1", |t| {
        t.messages
            .push(FixHereMessage::agent("Rename it to \"Map\" or \"Atlas\"?"));
        t.status = "waiting".to_string();
        t.waiting_for_input = true;
    });
    pump_until(&mut harness, "the question is seen", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::WaitingForInput
    });
    harness.assert_has_text("The agent is waiting for your reply. Your next message answers it.");
    harness.assert_has_text("Waiting for your reply");
    assert!(harness.find_by_name("Send Answer").is_some());

    harness.type_text("Atlas");
    assert!(harness.click_by_name("Send Answer"));
    pump_until(&mut harness, "the answer reaches the host", |_| {
        host.with(|s| s.sends.len()) == 1
    });
    assert_eq!(
        host.with(|s| s.sends[0].clone()),
        ("t-1".to_string(), "Atlas".to_string())
    );
    pump_until(&mut harness, "the run resumes", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Running
    });
}

#[test]
fn background_tasks_keep_the_thread_active_and_are_named() {
    let host = FakeHost::new(false);
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Audit the menu");

    host.thread("t-1", |t| {
        t.messages
            .push(FixHereMessage::agent("Waiting on the audit."));
        t.status = "waiting".to_string();
        t.tasks = vec![AgentBackgroundTask {
            task_id: "task-1".to_string(),
            kind: "subagent".to_string(),
            description: "Audit menu contrast".to_string(),
            child_thread_id: None,
        }];
    });
    pump_until(&mut harness, "the background task is seen", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::WaitingOnTasks
    });
    assert!(fix_here.read(harness.app()).status().is_active());
    harness.assert_has_text("Background tasks: Audit menu contrast (subagent)");
    harness.assert_has_text("Waiting on background tasks");
}

#[test]
fn a_subagent_thread_opens_read_only_and_leads_back_to_its_parent() {
    let host = FakeHost::new(false);
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Audit the menu");

    host.add_thread(HostThread {
        id: "sub-1".to_string(),
        title: "Audit menu contrast".to_string(),
        status: "running".to_string(),
        messages: vec![FixHereMessage::agent("Checking contrast ratios.")],
        created_by: "agent".to_string(),
        parent: Some("t-1".to_string()),
        ..Default::default()
    });
    host.thread("t-1", |t| {
        t.status = "waiting".to_string();
        t.tasks = vec![AgentBackgroundTask {
            task_id: "task-1".to_string(),
            kind: "subagent".to_string(),
            description: "Audit menu contrast".to_string(),
            child_thread_id: Some("sub-1".to_string()),
        }];
    });
    pump_until(&mut harness, "the background task is seen", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::WaitingOnTasks
    });

    assert!(harness.click_by_name("View: Audit menu contrast"));
    pump_until(&mut harness, "the subagent's thread loads", |h| {
        fix_here.read(h.app()).is_read_only()
    });
    assert_eq!(fix_here.read(harness.app()).thread_id(), Some("sub-1"));
    harness.assert_has_text("Checking contrast ratios.");
    harness.assert_has_text("A subagent's thread. You can read it; its parent takes the messages.");

    // A read-only thread takes no message; the text stays in the composer.
    send(&mut harness, &fix_here, "Also check the tooltip");
    harness.app_mut().drain_foreground_tasks();
    assert_eq!(host.with(|s| s.sends.len()), 0);
    assert_eq!(
        fix_here
            .read(harness.app())
            .composer()
            .read(harness.app())
            .text(),
        "Also check the tooltip"
    );

    assert!(harness.click_by_name("Back to Parent Thread"));
    pump_until(&mut harness, "the parent loads", |h| {
        let ctrl = fix_here.read(h.app());
        ctrl.thread_id() == Some("t-1") && !ctrl.is_read_only() && !ctrl.messages().is_empty()
    });
    assert_eq!(
        transcript(&harness, &fix_here)[0],
        (FixHereMessageRole::User, "Audit the menu".to_string())
    );
}

/// Presses Tab until the focused node satisfies `found`.
#[track_caller]
fn tab_to(harness: &mut Harness, what: &str, found: impl Fn(&crate::testing::TestNode) -> bool) {
    for _ in 0..60 {
        if harness.focused_node().is_some_and(|node| found(&node)) {
            return;
        }
        harness.press_key("tab", Modifiers::empty());
    }
    panic!(
        "Tab never reached {what}; focus is on {:?}",
        harness.focused_node()
    );
}

#[test]
fn the_popup_works_from_the_keyboard_alone() {
    let host = FakeHost::new(false);
    let (mut harness, fix_here) = open_with_host(&host);

    // Shift+F10 on the focused button opens the menu; Enter takes "Fix … right here…".
    tab_to(&mut harness, "the demo button", |n| {
        n.name.as_deref() == Some("Conduit Map")
    });
    harness.press_key("f10", Modifiers::SHIFT);
    assert!(fix_here.read(harness.app()).is_menu_open());
    harness.press_key("enter", Modifiers::empty());
    assert!(fix_here.read(harness.app()).is_open());
    assert_eq!(
        fix_here.read(harness.app()).active_target().name.as_deref(),
        Some("Conduit Map")
    );

    // Type in the composer and send with Ctrl+Enter.
    tab_to(&mut harness, "the composer", |n| {
        n.role == AccessibilityRole::MultilineTextField
    });
    harness.type_text("Make it wider");
    harness.press_key("enter", Modifiers::CTRL);
    pump_until(&mut harness, "the thread starts", |h| {
        fix_here.read(h.app()).thread_id().is_some()
    });
    assert!(host.with(|s| s.starts[0].message.ends_with("Make it wider")));

    // Every tab is reachable with Tab and the arrow keys.
    tab_to(&mut harness, "the tab bar", |n| {
        n.role == AccessibilityRole::Tab
    });
    for expected in [
        FixHereTab::Changes,
        FixHereTab::Threads,
        FixHereTab::Settings,
    ] {
        harness.press_key("right", Modifiers::empty());
        assert_eq!(fix_here.read(harness.app()).tab(), expected);
    }
    harness.press_key("home", Modifiers::empty());
    assert_eq!(fix_here.read(harness.app()).tab(), FixHereTab::Chat);

    // Escape closes the popup and the thread stays tracked.
    harness.press_key("escape", Modifiers::empty());
    assert!(!fix_here.read(harness.app()).is_open());
    assert_eq!(fix_here.read(harness.app()).thread_id(), Some("t-1"));
}

#[test]
fn a_long_run_is_polled_until_it_ends_and_survives_failed_polls() {
    let host = FakeHost::new(false);
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Refactor the theme");

    // Far past the 120 polls an earlier version stopped at, with two failed polls on the way.
    pump_until(&mut harness, "150 polls", |_| host.with(|s| s.polls) >= 150);
    host.with(|s| s.failing_polls = 2);
    let polls_before = host.with(|s| s.polls);
    pump_until(&mut harness, "polling recovers", |_| {
        host.with(|s| s.polls) >= polls_before + 6
    });
    assert_eq!(
        *fix_here.read(harness.app()).status(),
        FixHereThreadState::Running,
        "two failed polls are retried quietly"
    );

    // Closing the popup does not drop a run in progress.
    harness
        .app_mut()
        .update_entity(&fix_here, |ctrl, cx| ctrl.close(cx));
    host.reply("t-1", "Refactor finished.");
    pump_until(&mut harness, "the closed popup sees the run end", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Completed
    });

    // Idle and closed: polling stops. Reopening catches up at once.
    for _ in 0..30 {
        harness.app_mut().drain_foreground_tasks();
        std::thread::sleep(Duration::from_millis(2));
    }
    let settled_polls = host.with(|s| s.polls);
    for _ in 0..30 {
        harness.app_mut().drain_foreground_tasks();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        host.with(|s| s.polls),
        settled_polls,
        "no polls while idle and closed"
    );
    assert!(harness.right_click_by_name("Conduit Map"));
    assert!(
        harness
            .find_by_name("Resume agent chat… (replied)")
            .is_some()
    );
    host.thread("t-1", |t| {
        t.messages
            .push(FixHereMessage::user("From the desktop app"));
    });
    assert!(harness.click_by_name("Resume agent chat… (replied)"));
    pump_until(&mut harness, "the reopened popup catches up", |h| {
        fix_here
            .read(h.app())
            .messages()
            .iter()
            .any(|m| m.text == "From the desktop app")
    });

    // Three failed polls in a row surface the error.
    host.with(|s| s.failing_polls = 3);
    pump_until(&mut harness, "the poll error shows", |h| {
        matches!(
            fix_here.read(h.app()).status(),
            FixHereThreadState::Error(_)
        )
    });
    harness.assert_has_text("The agent host did not answer.");
}

#[test]
fn threads_tab_lists_the_project_and_resumes_a_thread() {
    let host = FakeHost::new(false);
    host.add_thread(HostThread {
        id: "old-1".to_string(),
        title: "Fix Demo: Slider thumb".to_string(),
        status: "completed".to_string(),
        messages: vec![
            FixHereMessage::user(format!(
                "{}\n- App: Demo\n\n## User Request\nThe thumb is off-center",
                transcript::CONTEXT_HEADING
            )),
            FixHereMessage::agent("Centered the thumb."),
        ],
        model: AgentModelSelection::new("codex", "model-b"),
        created_by: "user".to_string(),
        ..Default::default()
    });
    host.add_thread(HostThread {
        id: "workflow:9".to_string(),
        title: "probe builder".to_string(),
        status: "completed".to_string(),
        model: AgentModelSelection::new("claudeAgent", "model-a"),
        created_by: "workflow".to_string(),
        ..Default::default()
    });
    let (mut harness, fix_here) = open_with_host(&host);
    open_popup(&mut harness, &fix_here);

    assert!(harness.click_by_name("Threads"));
    pump_until(&mut harness, "the thread list loads", |h| {
        !fix_here.read(h.app()).threads().is_empty()
    });
    assert_eq!(
        fix_here
            .read(harness.app())
            .threads()
            .iter()
            .map(|t| t.thread_id.as_str())
            .collect::<Vec<_>>(),
        vec!["old-1"],
        "workflow runs are left out"
    );
    harness.assert_has_text("Threads in /tmp/demo-repo");
    assert!(
        harness
            .text_content()
            .iter()
            .any(|t| t.starts_with("completed · model-b · ")),
        "{:?}",
        harness.text_content()
    );

    assert!(harness.click_by_name("Fix Demo: Slider thumb"));
    pump_until(&mut harness, "the old thread loads", |h| {
        fix_here.read(h.app()).messages().len() == 2
    });
    {
        let ctrl = fix_here.read(harness.app());
        assert_eq!(ctrl.thread_id(), Some("old-1"));
        assert_eq!(ctrl.tab(), FixHereTab::Chat);
        assert_eq!(*ctrl.status(), FixHereThreadState::Completed);
        assert_eq!(ctrl.thread_title(), Some("Fix Demo: Slider thumb"));
        assert_eq!(ctrl.messages()[0].text, "The thumb is off-center");
        assert_eq!(ctrl.messages()[1].text, "Centered the thumb.");
    }

    // Continuing it sends to that thread, with the element the popup was opened on.
    send(&mut harness, &fix_here, "Same problem on this button");
    pump_until(&mut harness, "the follow-up reaches the old thread", |_| {
        host.with(|s| s.sends.len()) == 1
    });
    let (thread_id, message) = host.with(|s| s.sends[0].clone());
    assert_eq!(thread_id, "old-1");
    assert!(message.starts_with(transcript::CONTEXT_HEADING));
    assert!(message.contains("- Element name: Conduit Map"));
    assert!(message.ends_with("## User Request\nSame problem on this button"));
    assert_eq!(host.with(|s| s.starts.len()), 0);

    // The next follow-up about the same element is sent bare.
    host.reply("old-1", "Fixed here too.");
    pump_until(&mut harness, "the reply lands", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Completed
    });
    send(&mut harness, &fix_here, "Thanks");
    pump_until(&mut harness, "the second follow-up is sent", |_| {
        host.with(|s| s.sends.len()) == 2
    });
    assert_eq!(host.with(|s| s.sends[1].1.clone()), "Thanks");

    // "New Thread" detaches; the old thread stays on the host.
    assert!(harness.click_by_name("New Thread"));
    assert_eq!(fix_here.read(harness.app()).thread_id(), None);
    assert!(fix_here.read(harness.app()).messages().is_empty());
}

#[test]
fn settings_pick_the_model_options_and_worktree_for_a_new_thread() {
    let host = FakeHost::new(false);
    host.add_thread(HostThread {
        id: "old-1".to_string(),
        title: "Earlier".to_string(),
        status: "completed".to_string(),
        model: AgentModelSelection::new("codex", "model-b"),
        created_by: "user".to_string(),
        ..Default::default()
    });
    let (mut harness, fix_here) = open_with_host(&host);
    open_popup(&mut harness, &fix_here);
    pump_until(&mut harness, "models are known", |h| {
        !fix_here.read(h.app()).model_choices().is_empty()
    });

    assert!(harness.click_by_name("Settings"));
    harness.assert_has_text("The model and options apply when the thread starts.");
    assert!(
        harness
            .find_by_name("Run the next thread in a new git worktree")
            .is_some()
    );
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        let choice = ctrl.model_choices()[0].clone();
        assert_eq!(choice.label(), "model-b · codex");
        ctrl.choose_model(choice, cx);
        ctrl.options_input
            .update(cx, |input, _| input.set_text("reasoningEffort=high"));
        ctrl.set_use_worktree(true, cx);
        ctrl.send_prompt("Tighten the padding".to_string(), cx);
    });
    pump_until(&mut harness, "the thread starts", |h| {
        fix_here.read(h.app()).thread_id().is_some()
    });
    let start = host.with(|s| s.starts[0].clone());
    assert_eq!(
        start.model,
        Some(
            AgentModelSelection::new("codex", "model-b")
                .with_options(vec![("reasoningEffort".to_string(), "high".to_string())])
        )
    );
    assert_eq!(start.worktree, Some(AgentWorktreeRequest::default()));
    assert!(start.generate_title);

    // The thread runs in a worktree: the header and the change preview follow it there.
    pump_until(&mut harness, "the worktree is reported", |h| {
        fix_here
            .read(h.app())
            .thread_details()
            .worktree_path
            .is_some()
    });
    assert_eq!(
        fix_here.read(harness.app()).changes_dir(),
        PathBuf::from("/tmp/worktrees/fix")
    );
    harness.assert_has_text("Worktree: /tmp/worktrees/fix · branch main");
}

#[test]
fn settings_change_the_model_of_a_running_thread() {
    let host = FakeHost::new(false);
    host.add_thread(HostThread {
        id: "old-1".to_string(),
        title: "Earlier".to_string(),
        status: "completed".to_string(),
        model: AgentModelSelection::new("codex", "model-b"),
        created_by: "user".to_string(),
        ..Default::default()
    });
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Fix the tooltip");
    pump_until(&mut harness, "the thread's model is read", |h| {
        fix_here.read(h.app()).model().is_some() && !fix_here.read(h.app()).threads().is_empty()
    });
    harness
        .app_mut()
        .update_entity(&fix_here, |ctrl, cx| ctrl.refresh_threads(cx));
    // The modes come with a poll, which may land after the model is read.
    pump_until(&mut harness, "both models and the modes are known", |h| {
        let ctrl = fix_here.read(h.app());
        ctrl.model_choices().len() == 2 && ctrl.thread_details().runtime_mode.is_some()
    });

    assert!(harness.click_by_name("Settings"));
    assert!(harness.find_by_name("Change Model").is_some());
    harness.assert_has_text("Permissions: full-access");

    // A malformed option is reported and nothing is sent.
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        let other = ctrl
            .model_choices()
            .into_iter()
            .find(|m| m.model == "model-b")
            .expect("model-b offered");
        ctrl.choose_model(other, cx);
        ctrl.options_input
            .update(cx, |input, _| input.set_text("high"));
    });
    harness.draw();
    assert!(harness.click_by_name("Change Model"));
    harness.assert_has_text("Write options as id=value. \"high\" has no \"=\".");
    assert!(host.with(|s| s.configures.is_empty()));

    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.options_input
            .update(cx, |input, _| input.set_text("reasoningEffort=high"));
    });
    harness.draw();
    assert!(harness.click_by_name("Change Model"));
    pump_until(&mut harness, "the host is reconfigured", |_| {
        host.with(|s| s.configures.len()) == 1
    });
    assert_eq!(
        host.with(|s| s.configures[0].clone()),
        (
            "t-2".to_string(),
            AgentModelSelection::new("codex", "model-b")
                .with_options(vec![("reasoningEffort".to_string(), "high".to_string())])
        )
    );
    pump_until(&mut harness, "the change is confirmed", |h| {
        fix_here.read(h.app()).model().map(|m| m.model.as_str()) == Some("model-b")
    });
    harness.assert_has_text("Model set to model-b · codex (reasoningEffort=high).");
}

#[test]
fn stop_is_offered_only_when_the_transport_can_interrupt() {
    let host = FakeHost::new(true);
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Rewrite the layout");
    pump_until(&mut harness, "the run is seen", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Running
    });
    assert!(harness.click_by_name("Stop"));
    pump_until(&mut harness, "the run stops", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Stopped
    });
    assert_eq!(host.with(|s| s.interrupts.clone()), vec!["t-1".to_string()]);
    assert!(harness.find_by_name("Stop").is_none());
    harness.assert_has_text("Stopped");
}

#[test]
fn attachments_travel_as_paths_in_the_message() {
    let host = FakeHost::new(false);
    let (mut harness, fix_here) = open_with_host(&host);
    open_popup(&mut harness, &fix_here);

    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.attach_files(
            [
                PathBuf::from("/tmp/shots/before.png"),
                PathBuf::from("/tmp/shots/after.png"),
                PathBuf::from("/tmp/shots/before.png"),
            ],
            cx,
        );
    });
    harness.draw();
    assert_eq!(fix_here.read(harness.app()).attachments().len(), 2);
    assert!(harness.click_by_name("Remove after.png"));
    assert_eq!(
        fix_here.read(harness.app()).attachments(),
        [PathBuf::from("/tmp/shots/before.png")]
    );

    send(&mut harness, &fix_here, "Match this screenshot");
    pump_until(&mut harness, "the thread starts", |h| {
        fix_here.read(h.app()).thread_id().is_some()
    });
    let opening = host.thread("t-1", |t| t.messages[0].text.clone());
    assert!(
        opening.ends_with(
            "## User Request\nMatch this screenshot\n\nAttached files:\n- /tmp/shots/before.png"
        ),
        "{opening}"
    );
    assert!(fix_here.read(harness.app()).attachments().is_empty());
}

#[test]
fn only_the_latest_messages_are_drawn_until_asked() {
    let host = FakeHost::new(false);
    let mut messages = Vec::new();
    for n in 0..40 {
        messages.push(FixHereMessage::user(format!("question {n}")));
        messages.push(FixHereMessage::agent(format!("answer {n}")));
    }
    host.add_thread(HostThread {
        id: "long-1".to_string(),
        title: "Long thread".to_string(),
        status: "completed".to_string(),
        messages,
        model: AgentModelSelection::new("codex", "model-b"),
        created_by: "user".to_string(),
        ..Default::default()
    });
    let config = FixHereConfig::for_t3_code("Demo", "/tmp/demo-repo")
        .vendored_gedk(None)
        .transport(host.clone())
        .max_rendered_messages(10);
    let (mut harness, fix_here) = open(config);
    open_popup(&mut harness, &fix_here);
    harness
        .app_mut()
        .update_entity(&fix_here, |ctrl, cx| ctrl.attach_thread("long-1", cx));
    pump_until(&mut harness, "the thread loads", |h| {
        fix_here.read(h.app()).messages().len() == 80
    });
    let texts = harness.text_content();
    assert!(texts.iter().any(|t| t == "answer 39"));
    assert!(!texts.iter().any(|t| t == "answer 0"));
    // The transcript opens at its newest message; the button is at the top.
    fix_here
        .read(harness.app())
        .transcript_scroll
        .scroll_to_top();
    harness.draw();
    assert!(harness.click_by_name("Show 70 earlier messages"));
    assert!(harness.text_content().iter().any(|t| t == "answer 0"));
}

// ---------------------------------------------------------------------------------------------
// A host that keeps its extended features behind a connection the user approves.
// ---------------------------------------------------------------------------------------------

fn notice_is(harness: &Harness, fix_here: &Entity<FixHereController>, text: &str) -> bool {
    fix_here.read(harness.app()).notice.as_deref() == Some(text)
}

fn set_composer(harness: &mut Harness, fix_here: &Entity<FixHereController>, text: &str) {
    harness.app_mut().update_entity(fix_here, |ctrl, cx| {
        ctrl.composer.update(cx, |input, _| input.set_text(text));
    });
    harness.draw();
}

fn question(id: &str, header: &str, text: &str, options: &[&str], multi: bool) -> AgentQuestion {
    AgentQuestion {
        id: id.to_string(),
        header: header.to_string(),
        question: text.to_string(),
        options: options
            .iter()
            .map(|label| AgentQuestionOption {
                label: label.to_string(),
                description: format!("{label} it is"),
            })
            .collect(),
        multi_select: multi,
    }
}

fn queued(run_id: &str, text: &str, truncated: bool) -> AgentQueuedMessage {
    AgentQueuedMessage {
        run_id: run_id.to_string(),
        text: text.to_string(),
        truncated,
    }
}

#[test]
fn connecting_opens_the_approval_page_and_unlocks_the_thread_features() {
    let host = FakeHost::connectable();
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Rewrite the layout");
    pump_until(&mut harness, "the run is seen", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Running
    });

    // Chat works without the connection; the rest says where to turn it on.
    {
        let ctrl = fix_here.read(harness.app());
        assert_eq!(ctrl.connection(), AgentConnection::Disconnected);
        assert!(!ctrl.visible_tabs().contains(&FixHereTab::Activity));
    }
    assert!(harness.find_by_name("Stop").is_none());
    assert!(harness.find_by_name("Steer Now").is_none());
    harness.assert_has_text("To stop this run from here, connect to Fake Host in Settings.");

    assert!(harness.click_by_name("Settings"));
    assert!(harness.find_by_name("Rename Thread").is_none());
    assert!(harness.click_by_name("Connect to Fake Host"));
    pump_until(&mut harness, "the approval page opens", |h| {
        fix_here.read(h.app()).connect_url().is_some()
    });
    let page = "https://host.test/connect-agent?client=demo".to_string();
    assert_eq!(harness.opened_urls(), vec![page.clone()]);
    assert!(fix_here.read(harness.app()).is_connecting());
    assert!(harness.find_by_name("Connect to Fake Host").is_none());
    // The link can be carried to another browser.
    assert!(harness.click_by_name("Copy Approval Link"));
    assert_eq!(harness.clipboard(), page);

    // The user approves on that page.
    host.with(|s| s.approved = true);
    pump_until(&mut harness, "the connection is made", |h| {
        fix_here.read(h.app()).connection() == AgentConnection::Connected
    });
    assert!(notice_is(&harness, &fix_here, "Connected to Fake Host."));
    assert!(!fix_here.read(harness.app()).is_connecting());
    assert!(
        fix_here
            .read(harness.app())
            .visible_tabs()
            .contains(&FixHereTab::Activity)
    );
    assert!(harness.find_by_name("Rename Thread").is_some());
    assert!(harness.find_by_name("Disconnect").is_some());

    // Stop now works from the popup.
    assert!(harness.click_by_name("Chat"));
    assert!(harness.find_by_name("Steer Now").is_some());
    assert!(harness.click_by_name("Stop"));
    pump_until(&mut harness, "the run stops", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Stopped
    });
    assert_eq!(host.with(|s| s.interrupts.clone()), vec!["t-1".to_string()]);

    // Disconnecting takes the extras away again and keeps the chat.
    open_activity_tab(&mut harness, &fix_here);
    assert_eq!(fix_here.read(harness.app()).tab(), FixHereTab::Activity);
    harness
        .app_mut()
        .update_entity(&fix_here, |ctrl, cx| ctrl.disconnect_transport(cx));
    pump_until(&mut harness, "the connection is dropped", |h| {
        fix_here.read(h.app()).connection() == AgentConnection::Disconnected
    });
    assert!(notice_is(
        &harness,
        &fix_here,
        "Disconnected from Fake Host."
    ));
    assert!(!host.with(|s| s.connected));
    let ctrl = fix_here.read(harness.app());
    assert_eq!(ctrl.tab(), FixHereTab::Chat, "a tab that went away is left");
    assert_eq!(ctrl.thread_id(), Some("t-1"));
    assert!(harness.find_by_name("Activity").is_none());
}

#[test]
fn connecting_can_be_cancelled_and_tried_again() {
    let host = FakeHost::connectable();
    let (mut harness, fix_here) = open_with_host(&host);
    open_popup(&mut harness, &fix_here);
    pump_until(&mut harness, "capabilities are known", |h| {
        fix_here.read(h.app()).connection() == AgentConnection::Disconnected
    });
    assert!(harness.click_by_name("Settings"));
    harness.assert_has_text("You approve it once in Fake Host.");

    assert!(harness.click_by_name("Connect to Fake Host"));
    pump_until(&mut harness, "the approval page opens", |h| {
        fix_here.read(h.app()).connect_url().is_some()
    });
    assert!(harness.click_by_name("Cancel Connecting"));
    pump_until(&mut harness, "the wait ends", |h| {
        !fix_here.read(h.app()).is_connecting()
    });
    assert!(notice_is(&harness, &fix_here, "Connecting was cancelled."));
    assert_eq!(
        fix_here.read(harness.app()).connection(),
        AgentConnection::Disconnected
    );
    assert_eq!(fix_here.read(harness.app()).connect_url(), None);

    assert!(harness.click_by_name("Connect to Fake Host"));
    host.with(|s| s.approved = true);
    pump_until(&mut harness, "the second try connects", |h| {
        fix_here.read(h.app()).connection() == AgentConnection::Connected
    });
    assert_eq!(harness.opened_urls().len(), 2);
}

#[test]
fn a_question_is_answered_by_picking_its_choices() {
    let host = FakeHost::connected();
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Restyle the button");

    // One single-choice question: a click on the choice answers it.
    host.thread("t-1", |t| {
        t.waiting_for_input = true;
        t.requests = vec![AgentPendingRequest {
            request_id: "req-1".to_string(),
            questions: vec![question(
                "color",
                "Color",
                "Which color?",
                &["Blue", "Red"],
                false,
            )],
        }];
    });
    pump_until(&mut harness, "the question shows", |h| {
        fix_here.read(h.app()).pending_requests().len() == 1
    });
    harness.assert_has_text("Color: Which color?");
    harness.assert_has_text("Blue: Blue it is · Red: Red it is");
    harness.assert_has_node(AccessibilityRole::Button, "Blue");
    assert!(harness.find_by_name("Submit Answers").is_none());
    assert!(harness.click_by_name("Blue"));
    pump_until(&mut harness, "the answer arrives", |_| {
        host.with(|s| s.answers.len()) == 1
    });
    assert_eq!(
        host.with(|s| s.answers[0].clone()),
        (
            "t-1".to_string(),
            "req-1".to_string(),
            vec![("color".to_string(), vec!["Blue".to_string()])]
        )
    );
    pump_until(&mut harness, "the card goes away", |h| {
        fix_here.read(h.app()).pending_requests().is_empty()
            && *fix_here.read(h.app()).status() == FixHereThreadState::Running
    });
    assert!(harness.find_by_name("Blue").is_none());

    // Two questions, one of them multi-select: picks are kept until Submit Answers.
    host.thread("t-1", |t| {
        t.waiting_for_input = true;
        t.requests = vec![AgentPendingRequest {
            request_id: "req-2".to_string(),
            questions: vec![
                question("color", "Color", "Which color?", &["Blue", "Red"], false),
                question("sizes", "Sizes", "Which sizes?", &["Small", "Large"], true),
            ],
        }];
    });
    pump_until(&mut harness, "the second request shows", |h| {
        fix_here.read(h.app()).pending_requests().len() == 1
    });
    harness.assert_has_text("Pick one or more.");
    harness.assert_has_node(AccessibilityRole::RadioButton, "Red");
    harness.assert_has_node(AccessibilityRole::CheckBox, "Small");
    // Each set of choices sits in a group named by its question.
    harness.assert_has_node(AccessibilityRole::RadioGroup, "Color: Which color?");
    harness.assert_has_node(AccessibilityRole::Panel, "Sizes: Which sizes?");
    assert!(harness.click_by_name("Red"));
    assert_eq!(
        harness.find_by_name("Red").and_then(|n| n.checked),
        Some(true),
        "the pick is exposed as state, not only as color"
    );
    assert!(harness.click_by_name("Submit Answers"));
    assert!(notice_is(
        &harness,
        &fix_here,
        "Pick an answer for \"Sizes\" first."
    ));
    assert_eq!(host.with(|s| s.answers.len()), 1, "nothing was sent yet");

    assert!(harness.click_by_name("Small"));
    assert!(harness.click_by_name("Large"));
    assert!(
        harness.click_by_name("Small"),
        "a second click takes the pick back"
    );
    assert_eq!(
        fix_here
            .read(harness.app())
            .question_picks("req-2", "sizes"),
        ["Large".to_string()]
    );
    assert_eq!(
        harness.find_by_name("Large").and_then(|n| n.checked),
        Some(true)
    );
    assert!(harness.click_by_name("Small"));
    assert!(harness.click_by_name("Submit Answers"));
    pump_until(&mut harness, "both answers arrive", |_| {
        host.with(|s| s.answers.len()) == 2
    });
    assert_eq!(
        host.with(|s| s.answers[1].2.clone()),
        vec![
            ("color".to_string(), vec!["Red".to_string()]),
            (
                "sizes".to_string(),
                vec!["Large".to_string(), "Small".to_string()]
            ),
        ]
    );
}

#[test]
fn a_wait_that_is_not_a_question_leads_to_the_agent_host() {
    let host = FakeHost::connected();
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Delete the old cache");

    // The host counts a pending request but lists no question: a permission approval.
    host.thread("t-1", |t| t.waiting_for_input = true);
    pump_until(&mut harness, "the wait is seen", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::WaitingForInput
    });
    harness.assert_has_text(
        "The agent is waiting for a permission approval. Fake Host takes approvals in its own window.",
    );
    assert!(
        !harness
            .text_content()
            .iter()
            .any(|t| t.contains("Your next message answers it"))
    );
    assert!(harness.click_by_name("Approve in Fake Host"));
    assert_eq!(
        harness.opened_urls(),
        vec!["https://host.test/t-1".to_string()]
    );
}

fn command_approval(id: &str, prompt: &str, accepts_feedback: bool) -> AgentApprovalRequest {
    AgentApprovalRequest {
        request_id: id.to_string(),
        kind: "command".to_string(),
        title: "Run a command".to_string(),
        prompt: prompt.to_string(),
        reason: Some("To check the fix.".to_string()),
        options: [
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
        .collect(),
        accepts_feedback,
        blocked: None,
    }
}

/// The **Permissions** picker of the Settings tab, apart from the heading of the same name.
fn permissions_picker(harness: &Harness) -> Option<crate::testing::TestNode> {
    harness
        .nodes()
        .into_iter()
        .find(|n| n.role == AccessibilityRole::ComboBox && n.name.as_deref() == Some("Permissions"))
}

/// Turns on **Answer Approvals Here** in Settings and goes back to the chat.
#[track_caller]
fn allow_approvals(harness: &mut Harness, fix_here: &Entity<FixHereController>) {
    pump_until(harness, "capabilities are known", |h| {
        fix_here.read(h.app()).operator() == AgentConnection::Disconnected
    });
    assert!(harness.click_by_name("Settings"));
    assert!(harness.click_by_name("Answer Approvals Here"));
    pump_until(harness, "approvals are on", |h| {
        fix_here.read(h.app()).operator() == AgentConnection::Connected
    });
    assert!(harness.click_by_name("Chat"));
}

#[test]
fn permission_approvals_are_answered_here_once_the_user_allows_it() {
    let host = FakeHost::with_operator();
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Run the tests and fix what fails");
    host.thread("t-1", |t| {
        t.approvals = vec![command_approval("r-1", "cargo test -p demo", true)];
        t.waiting_for_input = true;
    });
    pump_until(&mut harness, "the wait is seen", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::WaitingForInput
    });

    // Nothing was opened unasked: the popup points at the host and at the setting.
    assert_eq!(host.with(|s| s.operator_opens), 0);
    harness.assert_has_text(
        "The agent is waiting for a permission approval. Answer it in Fake Host, or turn on approvals here in Settings.",
    );
    assert!(harness.find_by_name("Approve in Fake Host").is_some());
    assert!(harness.find_by_name("Approve").is_none());

    assert!(harness.click_by_name("Settings"));
    harness.assert_has_text("Approvals and modes");
    assert!(
        harness
            .text_content()
            .iter()
            .any(|t| t.starts_with("Off. Turn it on to answer permission approvals here"))
    );
    assert!(harness.click_by_name("Answer Approvals Here"));
    pump_until(&mut harness, "approvals are on", |h| {
        fix_here.read(h.app()).operator() == AgentConnection::Connected
    });
    assert_eq!(host.with(|s| s.operator_opens), 1);
    assert!(notice_is(
        &harness,
        &fix_here,
        "Approvals are answered here now."
    ));
    assert!(
        harness.text_content().iter().any(|t| t
            .starts_with("On. Permission approvals are answered in the chat")
            && t.ends_with("It ends by itself at 2026-12-16 17:30 UTC.")),
        "{:?}",
        harness.text_content()
    );
    assert!(
        harness
            .find_by_name("Stop Answering Approvals Here")
            .is_some()
    );

    // The request shows in the chat with what the agent wants to do and why.
    assert!(harness.click_by_name("Chat"));
    pump_until(&mut harness, "the approval is listed", |h| {
        fix_here.read(h.app()).pending_approvals().len() == 1
    });
    let card = harness
        .find_by_name("Permission needed: Run a command")
        .expect("a named approval card");
    assert_eq!(card.role, AccessibilityRole::Panel);
    harness.assert_has_text("cargo test -p demo");
    harness.assert_has_text("The agent's reason: To check the fix.");
    harness.assert_has_text("The agent is waiting for your permission. Answer it above.");
    assert!(harness.find_by_name("Approve in Fake Host").is_none());
    for choice in ["Approve", "Approve for This Session", "Deny"] {
        let button = harness.find_by_name(choice).expect(choice);
        assert_eq!(button.role, AccessibilityRole::Button, "{choice}");
        assert_eq!(
            button.parent_key,
            Some(card.key),
            "{choice} is inside the card"
        );
    }

    // A denial carries the note; the card goes at once.
    let note = harness
        .find_by_name("Note to the agent when denying")
        .expect("the note field");
    assert_eq!(note.role, AccessibilityRole::TextField);
    let feedback = fix_here.read(harness.app()).approval_feedback().clone();
    harness.app_mut().update_entity(&feedback, |input, cx| {
        input.set_text("Run clippy instead.");
        cx.notify();
    });
    harness.draw();
    assert!(harness.click_by_name("Deny"));
    assert!(fix_here.read(harness.app()).pending_approvals().is_empty());
    pump_until(&mut harness, "the denial arrives", |_| {
        host.with(|s| s.approval_answers.len()) == 1
    });
    assert_eq!(
        host.with(|s| s.approval_answers[0].clone()),
        (
            "t-1".to_string(),
            "r-1".to_string(),
            "decline".to_string(),
            Some("Run clippy instead.".to_string())
        )
    );
    assert_eq!(feedback.read(harness.app()).text(), "");
    pump_until(&mut harness, "the agent works again", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Running
    });
    assert!(
        harness
            .find_by_name("Permission needed: Run a command")
            .is_none()
    );

    // The next request takes no note, and each choice sends its own decision.
    for (request, choice, decision) in [
        ("r-2", "Approve", "accept"),
        ("r-3", "Approve for This Session", "acceptForSession"),
    ] {
        host.thread("t-1", |t| {
            t.approvals = vec![command_approval(request, "cargo clippy", false)];
            t.waiting_for_input = true;
        });
        pump_until(&mut harness, "the approval is listed", |h| {
            fix_here
                .read(h.app())
                .pending_approvals()
                .iter()
                .any(|r| r.request_id == request)
        });
        assert!(
            harness
                .find_by_name("Note to the agent when denying")
                .is_none()
        );
        let answered = host.with(|s| s.approval_answers.len());
        assert!(harness.click_by_name(choice));
        pump_until(&mut harness, "the answer arrives", |_| {
            host.with(|s| s.approval_answers.len()) == answered + 1
        });
        assert_eq!(
            host.with(|s| s.approval_answers[answered].clone()),
            (
                "t-1".to_string(),
                request.to_string(),
                decision.to_string(),
                None
            )
        );
    }
}

#[test]
fn an_approval_that_can_no_longer_be_answered_says_why() {
    let host = FakeHost::with_operator();
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Edit the config");
    allow_approvals(&mut harness, &fix_here);
    host.thread("t-1", |t| {
        t.approvals = vec![AgentApprovalRequest {
            blocked: Some("The provider session ended.".to_string()),
            options: vec![AgentApprovalOption {
                decision: "accept".to_string(),
                label: "Apply".to_string(),
                warning: Some("Overwrites the file.".to_string()),
            }],
            ..command_approval("r-1", "config.toml", true)
        }];
        t.waiting_for_input = true;
    });
    pump_until(&mut harness, "the approval is listed", |h| {
        fix_here.read(h.app()).pending_approvals().len() == 1
    });
    harness.assert_has_text("The provider session ended.");
    assert!(harness.find_by_name("Apply").is_none());
    assert!(
        harness
            .find_by_name("Note to the agent when denying")
            .is_none()
    );
    // Nothing is sent for it, whatever asks.
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.respond_to_approval("r-1", "accept", cx);
    });
    assert_eq!(fix_here.read(harness.app()).pending_approvals().len(), 1);
    assert!(host.with(|s| s.approval_answers.is_empty()));

    // A live request shows the host's own choices and what each one costs.
    host.thread("t-1", |t| t.approvals[0].blocked = None);
    pump_until(&mut harness, "the choices show", |h| {
        fix_here.read(h.app()).pending_approvals()[0]
            .blocked
            .is_none()
    });
    harness.assert_has_text("Apply: Overwrites the file.");
    // A decision the request does not offer is not sent.
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.respond_to_approval("r-1", "decline", cx);
    });
    assert!(host.with(|s| s.approval_answers.is_empty()));
    assert!(harness.click_by_name("Apply"));
    pump_until(&mut harness, "the answer arrives", |_| {
        host.with(|s| s.approval_answers.len()) == 1
    });
}

#[test]
fn permission_and_plan_mode_change_on_a_running_thread() {
    let host = FakeHost::with_operator();
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Refactor the parser");
    pump_until(&mut harness, "the modes are read", |h| {
        fix_here
            .read(h.app())
            .thread_details()
            .runtime_mode
            .is_some()
    });

    // Until the user allows it, the modes are shown and not offered for change.
    assert!(harness.click_by_name("Settings"));
    assert!(permissions_picker(&harness).is_none());
    assert!(harness.click_by_name("Answer Approvals Here"));
    pump_until(&mut harness, "approvals are on", |h| {
        fix_here.read(h.app()).operator() == AgentConnection::Connected
    });
    let picker = permissions_picker(&harness).expect("the mode picker");
    assert_eq!(picker.value.as_deref(), Some("Full access"));
    harness.assert_has_text("Both change this thread now.");
    let plan = "Plan mode: the agent proposes a plan before it edits";
    assert_eq!(
        harness.find_by_name(plan).and_then(|n| n.checked),
        Some(false)
    );

    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.set_thread_runtime_mode("approval-required", cx);
    });
    pump_until(&mut harness, "the permission mode arrives", |_| {
        host.with(|s| s.mode_sets.len()) == 1
    });
    assert!(harness.click_by_name(plan));
    pump_until(&mut harness, "plan mode arrives", |_| {
        host.with(|s| s.mode_sets.len()) == 2
    });
    assert_eq!(
        host.with(|s| s.mode_sets.clone()),
        [
            (
                "t-1".to_string(),
                "runtime",
                "approval-required".to_string()
            ),
            ("t-1".to_string(), "interaction", "plan".to_string()),
        ]
    );
    assert!(notice_is(&harness, &fix_here, "Plan mode is on."));
    pump_until(&mut harness, "the thread reports its modes", |h| {
        let details = fix_here.read(h.app()).thread_details();
        details.runtime_mode.as_deref() == Some("approval-required")
            && details.interaction_mode.as_deref() == Some("plan")
    });
    assert_eq!(
        permissions_picker(&harness).and_then(|n| n.value),
        Some("Ask before each action".to_string())
    );
    assert_eq!(
        harness.find_by_name(plan).and_then(|n| n.checked),
        Some(true)
    );

    // Picking what the thread already has sends nothing, and neither does an unknown mode.
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.set_thread_runtime_mode("approval-required", cx);
        ctrl.set_thread_runtime_mode("anything-goes", cx);
        ctrl.set_thread_plan_mode(true, cx);
    });
    assert!(harness.click_by_name(plan));
    pump_until(&mut harness, "plan mode goes off", |_| {
        host.with(|s| s.mode_sets.len()) == 3
    });
    assert_eq!(
        host.with(|s| s.mode_sets[2].clone()),
        ("t-1".to_string(), "interaction", "default".to_string())
    );
}

#[test]
fn turning_approvals_off_or_losing_the_session_hands_them_back_to_the_host() {
    let host = FakeHost::with_operator();
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Clean the build directory");
    allow_approvals(&mut harness, &fix_here);
    host.thread("t-1", |t| {
        t.approvals = vec![command_approval("r-1", "rm -rf target", false)];
        t.waiting_for_input = true;
    });
    pump_until(&mut harness, "the approval is listed", |h| {
        fix_here.read(h.app()).pending_approvals().len() == 1
    });

    assert!(harness.click_by_name("Settings"));
    assert!(harness.click_by_name("Stop Answering Approvals Here"));
    assert!(fix_here.read(harness.app()).pending_approvals().is_empty());
    pump_until(&mut harness, "approvals are off", |h| {
        fix_here.read(h.app()).operator() == AgentConnection::Disconnected
    });
    assert!(!host.with(|s| s.operator_open), "the session is closed");
    assert!(notice_is(
        &harness,
        &fix_here,
        "Approvals are answered in Fake Host again."
    ));
    assert!(permissions_picker(&harness).is_none());
    // A poll that read the approvals before they were turned off arrives late and is dropped.
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        let late = super::PollExtras {
            approvals: Some(vec![command_approval("r-1", "rm -rf target", false)]),
            ..Default::default()
        };
        ctrl.apply_poll_extras(late, cx);
    });
    assert!(fix_here.read(harness.app()).pending_approvals().is_empty());
    assert!(harness.click_by_name("Chat"));
    pump_until(&mut harness, "the wait is seen again", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::WaitingForInput
    });
    assert!(harness.find_by_name("Approve").is_none());
    assert!(harness.find_by_name("Approve in Fake Host").is_some());

    // On again; then the host ends the session by itself.
    allow_approvals(&mut harness, &fix_here);
    pump_until(&mut harness, "the approval is listed", |h| {
        fix_here.read(h.app()).pending_approvals().len() == 1
    });
    host.with(|s| s.operator_open = false);
    pump_until(&mut harness, "the popup notices", |h| {
        fix_here.read(h.app()).operator() == AgentConnection::Disconnected
    });
    assert!(notice_is(
        &harness,
        &fix_here,
        "Fake Host ended the session for approvals. Turn them on again in Settings."
    ));
    assert!(fix_here.read(harness.app()).pending_approvals().is_empty());
    assert!(harness.find_by_name("Approve").is_none());
    assert!(harness.find_by_name("Approve in Fake Host").is_some());
    assert!(host.with(|s| s.approval_answers.is_empty()));
}

#[test]
fn queued_messages_are_edited_reordered_steered_and_cancelled() {
    let host = FakeHost::connected();
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Rewrite the layout");
    host.thread("t-1", |t| {
        t.queue = vec![
            queued("q-1", "then run the tests", false),
            queued("q-2", "then update the changelog", true),
            queued("q-3", "then open a pull request", false),
        ];
    });
    pump_until(&mut harness, "the queue shows", |h| {
        fix_here.read(h.app()).host_queue().len() == 3
    });
    harness.assert_has_text("Queued for later turns");
    harness.assert_has_text("2. then update the changelog");
    assert!(harness.find_by_name("Move Up: message 1").is_none());
    assert!(harness.find_by_name("Move Down: message 3").is_none());

    // Reorder: the first message moves behind the second.
    assert!(harness.click_by_name("Move Down: message 1"));
    pump_until(&mut harness, "the move arrives", |_| {
        host.with(|s| s.moved_queue.len()) == 1
    });
    assert_eq!(
        host.with(|s| s.moved_queue[0].clone()),
        ("q-1".to_string(), Some("q-3".to_string()))
    );
    let order = |h: &Harness| -> Vec<String> {
        fix_here
            .read(h.app())
            .host_queue()
            .iter()
            .map(|m| m.run_id.clone())
            .collect()
    };
    assert_eq!(order(&harness), ["q-2", "q-1", "q-3"]);
    harness.draw();
    assert!(harness.click_by_name("Move Up: message 3"));
    pump_until(&mut harness, "the second move arrives", |_| {
        host.with(|s| s.moved_queue.len()) == 2
    });
    assert_eq!(
        host.with(|s| s.moved_queue[1].clone()),
        ("q-3".to_string(), Some("q-1".to_string()))
    );
    assert_eq!(order(&harness), ["q-2", "q-3", "q-1"]);
    harness.draw();

    // Edit: the whole text comes into the box, and Send saves it back.
    assert!(harness.click_by_name("Edit message 1"));
    pump_until(&mut harness, "the text is loaded", |h| {
        fix_here.read(h.app()).editing_queued() == Some("q-2")
    });
    assert_eq!(
        fix_here
            .read(harness.app())
            .composer()
            .read(harness.app())
            .text(),
        "then update the changelog and the rest",
        "the list had cut the text short"
    );
    harness.assert_has_text("1. then update the changelog (editing below)");
    assert!(harness.find_by_name("Steer Now").is_none());
    assert!(harness.find_by_name("Queue Message").is_none());
    assert!(harness.click_by_name("Cancel Edit"));
    assert_eq!(fix_here.read(harness.app()).editing_queued(), None);
    assert_eq!(
        fix_here
            .read(harness.app())
            .composer()
            .read(harness.app())
            .text(),
        ""
    );
    assert!(host.with(|s| s.edited_queue.is_empty()));

    assert!(harness.click_by_name("Edit message 1"));
    pump_until(&mut harness, "the text is loaded again", |h| {
        fix_here.read(h.app()).editing_queued() == Some("q-2")
    });
    set_composer(&mut harness, &fix_here, "then update CHANGELOG.md");
    assert!(harness.click_by_name("Save Queued Message"));
    pump_until(&mut harness, "the edit arrives", |_| {
        host.with(|s| s.edited_queue.len()) == 1
    });
    assert_eq!(
        host.with(|s| s.edited_queue[0].clone()),
        ("q-2".to_string(), "then update CHANGELOG.md".to_string())
    );
    assert!(
        host.with(|s| s.sends.is_empty() && s.option_sends.is_empty()),
        "saving an edit sends no new message"
    );
    pump_until(&mut harness, "the saved text shows", |h| {
        notice_is(h, &fix_here, "Saved the queued message.")
    });
    harness.assert_has_text("1. then update CHANGELOG.md");

    // Steer with a queued message, then cancel another.
    assert!(harness.click_by_name("Steer Now: message 2"));
    pump_until(&mut harness, "the promotion arrives", |_| {
        host.with(|s| s.steered_queue.clone()) == ["q-3".to_string()]
    });
    pump_until(&mut harness, "two messages stay queued", |h| {
        order(h) == ["q-2", "q-1"]
    });
    assert!(harness.click_by_name("Cancel message 2"));
    pump_until(&mut harness, "the cancel arrives", |_| {
        host.with(|s| s.cancelled_queue.clone()) == ["q-1".to_string()]
    });
    pump_until(&mut harness, "one message stays queued", |h| {
        order(h) == ["q-2"]
    });
    assert!(notice_is(
        &harness,
        &fix_here,
        "Cancelled the queued message."
    ));

    // A message that runs while it is being edited keeps its text in the box.
    assert!(harness.click_by_name("Edit message 1"));
    pump_until(&mut harness, "the text is loaded", |h| {
        fix_here.read(h.app()).editing_queued() == Some("q-2")
    });
    host.thread("t-1", |t| t.queue.clear());
    pump_until(&mut harness, "the edit ends", |h| {
        fix_here.read(h.app()).editing_queued().is_none()
    });
    assert!(notice_is(
        &harness,
        &fix_here,
        "That message already ran. Send the text as a new message."
    ));
    assert_eq!(
        fix_here
            .read(harness.app())
            .composer()
            .read(harness.app())
            .text(),
        "then update CHANGELOG.md"
    );
}

#[test]
fn a_message_steers_or_restarts_the_run_or_starts_with_a_fresh_context() {
    let host = FakeHost::connected();
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Rewrite the layout");
    pump_until(&mut harness, "the run is seen", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Running
    });

    set_composer(&mut harness, &fix_here, "Use the grid, not flex");
    assert!(harness.click_by_name("Steer Now"));
    pump_until(&mut harness, "the steer arrives", |_| {
        host.with(|s| s.option_sends.len()) == 1
    });
    set_composer(&mut harness, &fix_here, "Start again from the header");
    assert!(harness.click_by_name("Restart With This"));
    pump_until(&mut harness, "the restart arrives", |_| {
        host.with(|s| s.option_sends.len()) == 2
    });
    let steer = AgentSendOptions {
        mode: AgentSendMode::Steer,
        fresh_context: false,
    };
    let restart = AgentSendOptions {
        mode: AgentSendMode::Restart,
        fresh_context: false,
    };
    assert_eq!(
        host.with(|s| s.option_sends.clone()),
        vec![
            (
                "t-1".to_string(),
                "Use the grid, not flex".to_string(),
                steer
            ),
            (
                "t-1".to_string(),
                "Start again from the header".to_string(),
                restart
            ),
        ]
    );
    assert!(
        host.with(|s| s.sends.is_empty()),
        "neither was queued as a turn"
    );

    // With no run in progress there is nothing to steer.
    host.reply("t-1", "Done.");
    pump_until(&mut harness, "the run ends", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Completed
    });
    assert!(harness.find_by_name("Steer Now").is_none());
    assert!(harness.find_by_name("Restart With This").is_none());

    // A fresh context applies to the next message only.
    assert!(harness.click_by_name("Clear the agent's context before the next message"));
    assert!(fix_here.read(harness.app()).fresh_context());
    set_composer(&mut harness, &fix_here, "Now the footer");
    assert!(harness.click_by_name("Send Follow-Up"));
    pump_until(&mut harness, "the fresh message arrives", |_| {
        host.with(|s| s.option_sends.len()) == 3
    });
    assert_eq!(
        host.with(|s| s.option_sends[2].clone()),
        (
            "t-1".to_string(),
            "Now the footer".to_string(),
            AgentSendOptions {
                mode: AgentSendMode::NextTurn,
                fresh_context: true,
            }
        )
    );
    assert!(!fix_here.read(harness.app()).fresh_context());
    host.reply("t-1", "Footer done.");
    pump_until(&mut harness, "the run ends again", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Completed
    });
    send(&mut harness, &fix_here, "Thanks");
    pump_until(&mut harness, "the plain message arrives", |_| {
        host.with(|s| s.sends.clone()) == [("t-1".to_string(), "Thanks".to_string())]
    });
    assert_eq!(host.with(|s| s.option_sends.len()), 3);
}

#[test]
fn the_thread_is_renamed_and_organized_from_settings() {
    let host = FakeHost::connected();
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Widen the Save button");
    host.reply("t-1", "Done.");
    pump_until(&mut harness, "the run ends", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Completed
    });
    assert!(harness.click_by_name("Settings"));
    harness.assert_has_text("Manage thread");
    let title_text = |h: &Harness| {
        fix_here
            .read(h.app())
            .title_input()
            .read(h.app())
            .text()
            .to_string()
    };
    assert_eq!(
        title_text(&harness),
        "Fix Demo: Button \"Conduit Map\"",
        "the box starts with the thread's title"
    );
    harness.assert_has_node(AccessibilityRole::TextField, "Thread title");

    let set_title = |h: &mut Harness, text: &str| {
        h.app_mut().update_entity(&fix_here, |ctrl, cx| {
            ctrl.title_input.update(cx, |input, _| input.set_text(text));
        });
    };
    set_title(&mut harness, "   ");
    assert!(harness.click_by_name("Rename Thread"));
    assert!(notice_is(&harness, &fix_here, "Type a title first."));
    set_title(&mut harness, "Wider Save button");
    assert!(harness.click_by_name("Rename Thread"));
    pump_until(&mut harness, "the new title is read back", |h| {
        fix_here.read(h.app()).thread_title() == Some("Wider Save button")
    });
    assert!(notice_is(
        &harness,
        &fix_here,
        "Renamed to \"Wider Save button\"."
    ));
    assert!(harness.click_by_name("Regenerate Title"));
    pump_until(&mut harness, "the host's title is read back", |h| {
        fix_here.read(h.app()).thread_title() == Some("A generated title")
    });
    assert_eq!(title_text(&harness), "A generated title");
    assert_eq!(
        host.with(|s| s.renames.clone()),
        vec![
            ("t-1".to_string(), Some("Wider Save button".to_string())),
            ("t-1".to_string(), None),
        ]
    );

    // Each organize button turns into its opposite once the host reports the change.
    let flags = |h: &Harness| {
        let details = fix_here.read(h.app()).thread_details();
        [
            details.settled,
            details.archived,
            details.pinned,
            details.snoozed,
        ]
    };
    for (idx, (label, opposite)) in [
        ("Mark as Done", "Mark as Not Done"),
        ("Archive Thread", "Unarchive Thread"),
        ("Pin Thread", "Unpin Thread"),
        ("Snooze 1 Hour", "Wake Thread"),
    ]
    .into_iter()
    .enumerate()
    {
        assert!(harness.click_by_name(label), "{label}");
        pump_until(&mut harness, opposite, |h| flags(h)[idx]);
        assert!(harness.find_by_name(opposite).is_some(), "{opposite}");
        assert!(harness.find_by_name(label).is_none(), "{label}");
    }
    assert!(harness.find_by_name("Snooze 1 Day").is_none());
    harness
        .assert_has_text("State: done, archived, pinned, snoozed until 2026-12-16T09:00:00.000Z");
    assert!(harness.click_by_name("Mark as Unread"));
    pump_until(&mut harness, "the mark arrives", |h| {
        notice_is(h, &fix_here, "Marked the thread as unread.")
    });
    let hour = Duration::from_secs(3_600);
    assert_eq!(
        host.with(|s| s
            .organized
            .iter()
            .map(|(_, action)| *action)
            .collect::<Vec<_>>()),
        vec![
            AgentThreadAction::Settle,
            AgentThreadAction::Archive,
            AgentThreadAction::Pin,
            AgentThreadAction::Snooze(hour),
            AgentThreadAction::MarkUnread,
        ]
    );
    for (idx, label, opposite) in [
        (3, "Wake Thread", "Snooze 1 Day"),
        (2, "Unpin Thread", "Pin Thread"),
        (1, "Unarchive Thread", "Archive Thread"),
        (0, "Mark as Not Done", "Mark as Done"),
    ] {
        assert!(harness.click_by_name(label), "{label}");
        pump_until(&mut harness, opposite, |h| !flags(h)[idx]);
        assert!(harness.find_by_name(opposite).is_some(), "{opposite}");
    }
    assert!(
        !harness
            .text_content()
            .iter()
            .any(|t| t.starts_with("State:")),
        "nothing is left to report"
    );
}

#[test]
fn the_activity_tab_follows_the_thread_and_pages_back() {
    let host = FakeHost::connected();
    let item = |position: u64| AgentActivityItem {
        position,
        kind: match position % 3 {
            0 => "checkpoint",
            1 => "tool_call",
            _ => "assistant_message",
        }
        .to_string(),
        status: if position == 150 {
            "in_progress"
        } else {
            "completed"
        }
        .to_string(),
        title: (position % 3 == 1).then(|| format!("Read file {position}")),
        text: format!("entry {position}"),
        run_id: Some("run-1".to_string()),
        ..Default::default()
    };
    host.add_thread(HostThread {
        id: "busy-1".to_string(),
        title: "Busy thread".to_string(),
        status: "running".to_string(),
        activity: (1..=150).map(item).collect(),
        model: AgentModelSelection::new("codex", "model-b"),
        created_by: "user".to_string(),
        ..Default::default()
    });
    let (mut harness, fix_here) = open_with_host(&host);
    open_popup(&mut harness, &fix_here);
    harness
        .app_mut()
        .update_entity(&fix_here, |ctrl, cx| ctrl.attach_thread("busy-1", cx));
    pump_until(&mut harness, "the thread loads", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Running
    });
    assert!(
        fix_here.read(harness.app()).activity().is_empty(),
        "the log is read only while its tab is open"
    );

    open_activity_tab(&mut harness, &fix_here);
    pump_until(&mut harness, "the latest page loads", |h| {
        fix_here.read(h.app()).activity().len() == 60
    });
    let positions = |h: &Harness| -> (u64, u64) {
        let ctrl = fix_here.read(h.app());
        (
            ctrl.activity().first().unwrap().position,
            ctrl.activity().last().unwrap().position,
        )
    };
    assert_eq!(positions(&harness), (91, 150));
    let to_top = |h: &mut Harness| {
        fix_here.read(h.app()).activity_scroll.scroll_to_top();
        h.draw();
    };
    let texts = harness.text_content();
    assert!(
        texts.iter().any(|t| t == "Read file 148\nentry 148"),
        "{texts:?}"
    );
    assert!(texts.iter().any(|t| t == "Agent"));
    assert!(texts.iter().any(|t| t == "tool call"));
    assert!(
        !texts.iter().any(|t| t.contains("entry 150")),
        "checkpoints are left out"
    );
    assert_eq!(item(150).kind, "checkpoint");

    // Page back to the start of the log. The log opens at its newest entry; the button is
    // at the top.
    to_top(&mut harness);
    assert!(harness.click_by_name("Show Earlier Activity"));
    pump_until(&mut harness, "the page before loads", |h| {
        fix_here.read(h.app()).activity().len() == 120
    });
    assert_eq!(positions(&harness), (31, 150));
    assert!(fix_here.read(harness.app()).has_earlier_activity());
    assert!(harness.click_by_name("Show Earlier Activity"));
    pump_until(&mut harness, "the first page loads", |h| {
        fix_here.read(h.app()).activity().len() == 150
    });
    assert_eq!(positions(&harness), (1, 150));
    assert!(!fix_here.read(harness.app()).has_earlier_activity());
    assert!(harness.find_by_name("Show Earlier Activity").is_none());

    // New entries arrive and the earlier pages stay loaded.
    host.thread("busy-1", |t| {
        t.activity.push(AgentActivityItem {
            position: 151,
            kind: "tool_call".to_string(),
            status: "in_progress".to_string(),
            title: Some("Run cargo test".to_string()),
            text: String::new(),
            run_id: Some("run-1".to_string()),
            ..Default::default()
        });
    });
    pump_until(&mut harness, "the new entry shows", |h| {
        fix_here.read(h.app()).activity().len() == 151
    });
    assert_eq!(positions(&harness), (1, 151));
    assert!(!fix_here.read(harness.app()).has_earlier_activity());
    harness.assert_has_text("tool call · in progress");
    harness.assert_has_text("Run cargo test");
}

#[test]
fn files_are_uploaded_when_the_host_takes_uploads() {
    let host = FakeHost::connected();
    let (mut harness, fix_here) = open_with_host(&host);
    open_popup(&mut harness, &fix_here);
    pump_until(&mut harness, "capabilities are known", |h| {
        fix_here.read(h.app()).connection() == AgentConnection::Connected
    });
    let before = PathBuf::from("/tmp/shots/before.png");
    let after = PathBuf::from("/tmp/shots/after.png");
    let notes = PathBuf::from("/tmp/shots/notes.md");

    // A new thread: the files go up with it and the message is what was typed.
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.attach_files([before.clone(), after.clone()], cx);
        ctrl.send_prompt("Match this screenshot".to_string(), cx);
    });
    pump_until(&mut harness, "the thread starts", |h| {
        fix_here.read(h.app()).thread_id().is_some()
    });
    let start = host.with(|s| s.starts[0].clone());
    assert_eq!(start.attachments, vec![before.clone(), after.clone()]);
    assert!(
        start
            .message
            .ends_with("## User Request\nMatch this screenshot"),
        "no path list is appended: {}",
        start.message
    );
    assert!(fix_here.read(harness.app()).attachments().is_empty());
    assert!(
        transcript(&harness, &fix_here).contains(&(
            FixHereMessageRole::System,
            "Uploaded before.png, after.png".to_string()
        )),
        "{:?}",
        transcript(&harness, &fix_here)
    );

    // A follow-up with a file.
    host.reply("t-1", "Matched.");
    pump_until(&mut harness, "the run ends", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Completed
    });
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.attach_files([notes.clone()], cx);
        ctrl.send_prompt("And follow these notes".to_string(), cx);
    });
    pump_until(&mut harness, "the upload arrives", |_| {
        host.with(|s| s.uploads.len()) == 2
    });
    assert_eq!(
        host.with(|s| s.uploads[1].clone()),
        (
            "t-1".to_string(),
            "And follow these notes".to_string(),
            vec![notes.clone()]
        )
    );
    pump_until(&mut harness, "the upload is noted", |h| {
        transcript(h, &fix_here)
            .contains(&(FixHereMessageRole::System, "Uploaded notes.md".to_string()))
    });

    // A failed upload hands the text and the file back.
    host.reply("t-1", "Followed.");
    pump_until(&mut harness, "the second run ends", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Completed
    });
    host.with(|s| s.connected = false);
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.attach_files([after.clone()], cx);
        ctrl.send_prompt("One more".to_string(), cx);
    });
    pump_until(&mut harness, "the failure shows", |h| {
        fix_here.read(h.app()).attachments() == [after.clone()]
    });
    assert_eq!(
        fix_here
            .read(harness.app())
            .composer()
            .read(harness.app())
            .text(),
        "One more"
    );
    assert_eq!(host.with(|s| s.uploads.len()), 2);
    harness.assert_has_text("Connect to Fake Host in Settings first.");
}

#[test]
fn a_new_thread_starts_in_the_picked_permission_and_plan_mode() {
    let host = FakeHost::connected();
    let (mut harness, fix_here) = open_with_host(&host);
    open_popup(&mut harness, &fix_here);
    pump_until(&mut harness, "capabilities are known", |h| {
        fix_here.read(h.app()).connection() == AgentConnection::Connected
    });
    assert!(harness.click_by_name("Settings"));
    harness.assert_has_text("Both apply when the thread starts and stay for its lifetime.");
    assert!(harness.find_by_name("Permissions").is_some());
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.set_runtime_mode_choice(Some("approval-required".to_string()), cx);
    });
    harness.draw();
    assert!(harness.click_by_name("Start in plan mode: the agent proposes a plan before it edits"));
    assert!(fix_here.read(harness.app()).plan_mode());

    send(&mut harness, &fix_here, "Plan the refactor");
    pump_until(&mut harness, "the thread starts", |h| {
        fix_here.read(h.app()).thread_id().is_some()
    });
    let start = host.with(|s| s.starts[0].clone());
    assert_eq!(start.runtime_mode.as_deref(), Some("approval-required"));
    assert_eq!(start.interaction_mode.as_deref(), Some("plan"));
    pump_until(&mut harness, "the modes are read back", |h| {
        fix_here
            .read(h.app())
            .thread_details()
            .interaction_mode
            .as_deref()
            == Some("plan")
    });
    harness.assert_has_text("Permissions: approval-required");
    harness.assert_has_text("Mode: plan");
    assert!(
        harness
            .find_by_name("Start in plan mode: the agent proposes a plan before it edits")
            .is_none(),
        "the pickers are for new threads"
    );

    // Without the connection a thread starts in the host's defaults.
    let plain = FakeHost::new(false);
    let (mut harness, fix_here) = open_with_host(&plain);
    open_popup(&mut harness, &fix_here);
    assert!(harness.click_by_name("Settings"));
    assert!(harness.find_by_name("Permissions").is_none());
    send(&mut harness, &fix_here, "Just fix it");
    pump_until(&mut harness, "the thread starts", |h| {
        fix_here.read(h.app()).thread_id().is_some()
    });
    let start = plain.with(|s| s.starts[0].clone());
    assert_eq!((start.runtime_mode, start.interaction_mode), (None, None));
}

#[test]
fn the_model_picker_offers_the_hosts_catalog_and_names_the_options() {
    let host = FakeHost::connected();
    let (mut harness, fix_here) = open_with_host(&host);
    open_popup(&mut harness, &fix_here);
    pump_until(&mut harness, "the catalog loads", |h| {
        fix_here.read(h.app()).model_choices().len() == 2
    });
    let choices = fix_here.read(harness.app()).model_choices();
    assert_eq!(
        choices.iter().map(|m| m.label()).collect::<Vec<_>>(),
        ["model-a · claudeAgent", "model-z · codex"],
        "no thread has used these models yet"
    );
    assert!(harness.click_by_name("Settings"));
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.choose_model(choices[0].clone(), cx)
    });
    harness.draw();
    harness.assert_has_text(
        "Options, as id=value pairs. This model takes: effort=low | high (default low); fastMode=false | true",
    );
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.choose_model(choices[1].clone(), cx)
    });
    harness.draw();
    harness.assert_has_text(
        "Options, as id=value pairs (Claude: effort=high; Codex: reasoningEffort=high):",
    );
}

#[test]
fn a_long_activity_entry_opens_in_full() {
    let host = FakeHost::connected();
    let whole = "line of build output. ".repeat(100);
    host.add_thread(HostThread {
        id: "busy-1".to_string(),
        title: "Busy thread".to_string(),
        status: "completed".to_string(),
        activity: vec![
            AgentActivityItem {
                position: 1,
                kind: "tool_call".to_string(),
                status: "completed".to_string(),
                title: Some("Run the build".to_string()),
                // The host sends the first part and says there is more.
                text: whole[..600].to_string(),
                item_id: Some("i-1".to_string()),
                truncated: true,
                ..Default::default()
            },
            AgentActivityItem {
                position: 2,
                kind: "assistant_message".to_string(),
                status: "completed".to_string(),
                text: "Built.".to_string(),
                ..Default::default()
            },
        ],
        full_texts: vec![("i-1".to_string(), whole.clone())],
        model: AgentModelSelection::new("codex", "model-b"),
        created_by: "user".to_string(),
        ..Default::default()
    });
    let (mut harness, fix_here) = open_with_host(&host);
    open_popup(&mut harness, &fix_here);
    harness
        .app_mut()
        .update_entity(&fix_here, |ctrl, cx| ctrl.attach_thread("busy-1", cx));
    pump_until(&mut harness, "the thread loads", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Completed
    });
    open_activity_tab(&mut harness, &fix_here);
    pump_until(&mut harness, "the log loads", |h| {
        fix_here.read(h.app()).activity().len() == 2
    });
    let shown = |h: &Harness| -> String {
        h.text_content()
            .into_iter()
            .find(|t| t.starts_with("Run the build\n"))
            .expect("the entry")
    };
    assert_eq!(shown(&harness).chars().count(), 401, "400 characters and …");
    assert!(
        harness.find_by_name("Show Full Entry: Agent").is_none(),
        "a short entry has nothing more to show"
    );

    fix_here.read(harness.app()).activity_scroll.scroll_to_top();
    harness.draw();
    assert!(harness.click_by_name("Show Full Entry: Run the build"));
    pump_until(&mut harness, "the whole text arrives", |h| {
        fix_here.read(h.app()).full_activity_text(1).is_some()
    });
    assert_eq!(
        shown(&harness),
        format!("Run the build\n{}", whole.trim()),
        "the whole text, read from the host"
    );

    // A poll brings the short text again; the opened entry stays whole.
    harness
        .app_mut()
        .update_entity(&fix_here, |ctrl, cx| ctrl.refresh_thread(cx));
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(3));
        harness.draw();
    }
    assert_eq!(
        shown(&harness).chars().count(),
        whole.trim().chars().count() + 14
    );

    // The button follows the text, below the fold now.
    fix_here
        .read(harness.app())
        .activity_scroll
        .scroll_to_bottom();
    harness.draw();
    assert!(harness.click_by_name("Show Less: Run the build"));
    harness.draw();
    assert_eq!(shown(&harness).chars().count(), 401);
}

/// Whether the node named `name` sits in a live region, which a screen reader announces.
fn is_announced(harness: &Harness, name: &str) -> bool {
    let nodes = harness.nodes();
    let Some(mut node) = nodes.iter().find(|n| n.name.as_deref() == Some(name)) else {
        panic!("no node named {name:?}");
    };
    loop {
        if node.live {
            return true;
        }
        match node
            .parent_key
            .and_then(|key| nodes.iter().find(|n| n.key == key))
        {
            Some(parent) => node = parent,
            None => return false,
        }
    }
}

#[test]
fn status_changes_and_notices_are_announced_but_the_timer_is_not() {
    let host = FakeHost::connected();
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Widen the Save button");
    pump_until(&mut harness, "the run is tracked", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Running
    });
    assert!(is_announced(&harness, "Agent working…"));
    let elapsed = fix_here
        .read(harness.app())
        .run_elapsed_label()
        .expect("a running thread shows its elapsed time");
    harness.draw();
    assert!(
        !is_announced(&harness, &elapsed),
        "the timer would be read out on every tick"
    );

    host.reply("t-1", "Done.");
    pump_until(&mut harness, "the run ends", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Completed
    });
    assert!(is_announced(&harness, "Agent replied"));

    assert!(harness.click_by_name("Settings"));
    assert!(harness.click_by_name("Pin Thread"));
    pump_until(&mut harness, "the pin is confirmed", |h| {
        notice_is(h, &fix_here, "Pinned the thread.")
    });
    assert!(is_announced(&harness, "Pinned the thread."));
}

#[test]
fn the_connected_controls_work_from_the_keyboard_alone() {
    let host = FakeHost::connected();
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Restyle the button");
    host.thread("t-1", |t| {
        t.waiting_for_input = true;
        t.requests = vec![AgentPendingRequest {
            request_id: "req-1".to_string(),
            questions: vec![
                question("color", "Color", "Which color?", &["Blue", "Red"], false),
                question("sizes", "Sizes", "Which sizes?", &["Small", "Large"], true),
            ],
        }];
        t.queue = vec![queued("q-1", "then run the tests", false)];
    });
    pump_until(&mut harness, "the question shows", |h| {
        fix_here.read(h.app()).pending_requests().len() == 1
            && fix_here.read(h.app()).host_queue().len() == 1
    });

    // Radios take the arrow keys, checkboxes take Space, the button takes Enter.
    tab_to(&mut harness, "the first choice", |n| {
        n.role == AccessibilityRole::RadioButton
    });
    harness.press_key("space", Modifiers::empty());
    harness.press_key("right", Modifiers::empty());
    assert_eq!(
        fix_here
            .read(harness.app())
            .question_picks("req-1", "color"),
        ["Red".to_string()]
    );
    tab_to(&mut harness, "the Large checkbox", |n| {
        n.name.as_deref() == Some("Large")
    });
    harness.press_key("space", Modifiers::empty());
    tab_to(&mut harness, "Submit Answers", |n| {
        n.name.as_deref() == Some("Submit Answers")
    });
    harness.press_key("enter", Modifiers::empty());
    pump_until(&mut harness, "the answers arrive", |_| {
        host.with(|s| s.answers.len()) == 1
    });
    assert_eq!(
        host.with(|s| s.answers[0].2.clone()),
        vec![
            ("color".to_string(), vec!["Red".to_string()]),
            ("sizes".to_string(), vec!["Large".to_string()]),
        ]
    );

    // The queue row's buttons are in the tab order.
    tab_to(&mut harness, "the queue's cancel button", |n| {
        n.name.as_deref() == Some("Cancel message 1")
    });
    harness.press_key("enter", Modifiers::empty());
    pump_until(&mut harness, "the cancel arrives", |_| {
        host.with(|s| s.cancelled_queue.clone()) == ["q-1".to_string()]
    });

    // The Activity tab sits between Chat and Changes.
    tab_to(&mut harness, "the tab bar", |n| {
        n.role == AccessibilityRole::Tab
    });
    harness.press_key("home", Modifiers::empty());
    for expected in [
        FixHereTab::Activity,
        FixHereTab::Changes,
        FixHereTab::Threads,
        FixHereTab::Settings,
    ] {
        harness.press_key("right", Modifiers::empty());
        assert_eq!(fix_here.read(harness.app()).tab(), expected);
    }

    // Rename from Settings: type in the title box, Tab to the button, Enter.
    tab_to(&mut harness, "the title box", |n| {
        n.name.as_deref() == Some("Thread title")
    });
    harness.press_key("a", Modifiers::CTRL);
    harness.type_text("Bluer button");
    tab_to(&mut harness, "Rename Thread", |n| {
        n.name.as_deref() == Some("Rename Thread")
    });
    harness.press_key("enter", Modifiers::empty());
    pump_until(&mut harness, "the rename arrives", |_| {
        host.with(|s| s.renames.clone()) == [("t-1".to_string(), Some("Bluer button".to_string()))]
    });
}

#[test]
fn popup_text_meets_contrast_in_both_themes() {
    use super::view::{contrast_ratio, text_tone};
    // SC 1.4.3: the text colors the popup uses, on the fills they are drawn on.
    for theme in [crate::theme::Theme::dark(), crate::theme::Theme::light()] {
        let name = if theme.is_dark { "dark" } else { "light" };
        let tone = |color, fill| text_tone(&theme, color, fill);
        for (what, text, fill) in [
            ("text on a card", theme.text, theme.surface_elevated),
            ("text in the transcript", theme.text, theme.background),
            (
                "muted text on a card",
                theme.text_muted,
                theme.surface_elevated,
            ),
            ("muted text on the dialog", theme.text_muted, theme.surface),
            (
                "activity heading",
                tone(theme.accent, theme.background),
                theme.background,
            ),
            ("notice", tone(theme.accent, theme.surface), theme.surface),
            (
                "your name on a message",
                tone(theme.accent, theme.surface),
                theme.surface,
            ),
            (
                "the agent's name on a message",
                tone(theme.success, theme.surface_elevated),
                theme.surface_elevated,
            ),
            (
                "waiting banner",
                tone(theme.warning, theme.surface),
                theme.surface,
            ),
            (
                "error banner",
                tone(theme.danger, theme.surface),
                theme.surface,
            ),
            (
                "removed diff line",
                tone(theme.danger, theme.background),
                theme.background,
            ),
            (
                "added diff line",
                tone(theme.success, theme.background),
                theme.background,
            ),
        ] {
            let ratio = contrast_ratio(text, fill);
            assert!(ratio >= 4.5, "{name} theme, {what}: {ratio:.2}:1");
        }
        // A color that already reads well keeps its hue.
        assert_eq!(tone(theme.text, theme.surface), theme.text);
    }
    // The dark theme's fill colors are the ones that needed a lighter tone.
    let dark = crate::theme::Theme::dark();
    assert!(contrast_ratio(dark.accent, dark.background) < 4.5);
    assert_ne!(text_tone(&dark, dark.accent, dark.background), dark.accent);
}

/// Every control that takes focus has a name, and a pointer target of at least 24 by 24
/// (SC 4.1.2 and 2.5.8).
#[track_caller]
fn assert_controls_are_named_and_reachable(harness: &Harness, state: &str) {
    let controls: Vec<_> = harness
        .nodes()
        .into_iter()
        .filter(|node| node.focus_id.is_some() && !node.hidden)
        .collect();
    assert!(controls.len() > 5, "{state}: {} controls", controls.len());
    for node in controls {
        let name = node.name.as_deref().unwrap_or("").trim();
        assert!(!name.is_empty(), "{state}: a {:?} has no name", node.role);
        let (width, height) = (node.bounds.size.width.0, node.bounds.size.height.0);
        assert!(
            width >= 24.0 && height >= 24.0,
            "{state}: {name:?} is {width} by {height}"
        );
    }
}

#[test]
fn every_control_of_the_connected_popup_is_named_and_large_enough() {
    let host = FakeHost::connected();
    let (mut harness, fix_here) = open_with_host(&host);
    start_thread(&mut harness, &fix_here, "Restyle the button");
    host.thread("t-1", |t| {
        t.waiting_for_input = true;
        t.requests = vec![AgentPendingRequest {
            request_id: "req-1".to_string(),
            questions: vec![
                question("color", "Color", "Which color?", &["Blue", "Red"], false),
                question("sizes", "Sizes", "Which sizes?", &["Small", "Large"], true),
            ],
        }];
        t.queue = vec![
            queued("q-1", "then run the tests", false),
            queued("q-2", "then update the changelog", false),
        ];
        t.activity = vec![AgentActivityItem {
            position: 1,
            kind: "tool_call".to_string(),
            status: "completed".to_string(),
            title: Some("Read src/main.rs".to_string()),
            // Long enough for the Show Full Entry button.
            text: "42 lines. ".repeat(60),
            run_id: None,
            ..Default::default()
        }];
    });
    pump_until(&mut harness, "the question and queue show", |h| {
        let ctrl = fix_here.read(h.app());
        ctrl.pending_requests().len() == 1 && ctrl.host_queue().len() == 2
    });
    assert_controls_are_named_and_reachable(&harness, "chat, waiting on a question");
    // The queue's short labels are told apart by name.
    let names: Vec<String> = harness
        .nodes()
        .into_iter()
        .filter(|n| n.focus_id.is_some())
        .filter_map(|n| n.name)
        .filter(|name| name.contains("message "))
        .collect();
    assert_eq!(
        names,
        [
            "Edit message 1",
            "Move Down: message 1",
            "Cancel message 1",
            "Edit message 2",
            "Move Up: message 2",
            "Cancel message 2",
        ]
    );
    // The radio group carries its question as its name.
    assert!(
        harness
            .nodes()
            .iter()
            .any(|n| n.name.as_deref() == Some("Color: Which color?")
                && n.role == AccessibilityRole::RadioGroup),
        "the choices are grouped under their question"
    );

    host.thread("t-1", |t| {
        t.requests.clear();
        t.waiting_for_input = false;
    });
    pump_until(&mut harness, "the run goes on", |h| {
        *fix_here.read(h.app()).status() == FixHereThreadState::Running
    });
    assert_controls_are_named_and_reachable(&harness, "chat, running");
    for name in ["Stop", "Steer Now", "Restart With This", "Queue Message"] {
        harness.assert_has_node(AccessibilityRole::Button, name);
    }

    open_activity_tab(&mut harness, &fix_here);
    pump_until(&mut harness, "the activity loads", |h| {
        !fix_here.read(h.app()).activity().is_empty()
    });
    assert_controls_are_named_and_reachable(&harness, "activity");

    assert!(harness.click_by_name("Settings"));
    harness.draw();
    assert_controls_are_named_and_reachable(&harness, "settings");
}

/// Renders each popup tab to a PNG for visual review. Needs a GPU context and a Noto font:
///
/// ```sh
/// GEDK_FIX_HERE_SHOTS=/tmp/shots \
///   cargo test -p gedk --lib fix_here::tests::popup_screenshots -- --ignored
/// ```
#[test]
#[ignore = "writes PNGs to $GEDK_FIX_HERE_SHOTS for visual review"]
#[cfg(target_os = "linux")]
fn popup_screenshots() {
    use crate::offscreen::OffscreenRunner;
    use gedk_platform::testing::{NotoFont, find_noto_font};
    use gedk_renderer::Renderer2D;

    let Some(out_dir) = std::env::var_os("GEDK_FIX_HERE_SHOTS").map(PathBuf::from) else {
        panic!("set GEDK_FIX_HERE_SHOTS to an output folder");
    };
    fs::create_dir_all(&out_dir).expect("output folder");

    let host = FakeHost::new(true);
    host.add_thread(HostThread {
        id: "old-1".to_string(),
        title: "Fix Demo: Slider thumb is off-center".to_string(),
        status: "completed".to_string(),
        model: AgentModelSelection::new("codex", "example-codex-model"),
        created_by: "user".to_string(),
        ..Default::default()
    });
    host.add_thread(HostThread {
        id: "old-2".to_string(),
        title: "Fix Demo: Menu contrast in light theme".to_string(),
        status: "waiting".to_string(),
        waiting_for_input: true,
        model: AgentModelSelection::new("claudeAgent", "example-claude-model"),
        created_by: "user".to_string(),
        ..Default::default()
    });

    let mut config = FixHereConfig::for_t3_code("Demo", "/home/you/code/demo")
        .vendored_gedk(Some(PathBuf::from(
            "/home/you/code/demo/vendor/gedk",
        )))
        .transport(host.clone());
    config.poll_interval = Duration::from_millis(2);
    config.idle_poll_interval = Duration::from_millis(4);

    let (width, height) = (1000u32, 860u32);
    let mut slot: Option<Entity<FixHereController>> = None;
    let mut runner = OffscreenRunner::new((width, height), 1.0, |app, _| {
        let ctrl = app.new_entity(|cx| FixHereController::new(config, cx));
        slot = Some(ctrl.clone());
        app.new_entity(|_| DemoFixView { fix_here: ctrl })
    })
    .expect("offscreen renderer");
    let font = find_noto_font(NotoFont::Latin)
        .ok()
        .flatten()
        .expect("a Latin Noto font");
    runner
        .load_font(&fs::read(font).expect("font bytes"))
        .expect("font loads");
    let fix_here = slot.expect("controller");

    let clear = [0.07, 0.08, 0.12, 1.0];
    let shoot = |runner: &mut OffscreenRunner<DemoFixView>, name: &str| {
        for _ in 0..40 {
            runner.frame(clear).expect("frame");
            std::thread::sleep(Duration::from_millis(3));
        }
        runner.window.mark_dirty();
        runner.frame(clear).expect("frame");
        // Premultiplied BGRA to straight RGBA.
        let mut rgba = runner.pixels().to_vec();
        for px in rgba.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
            px[3] = 255;
        }
        let path = out_dir.join(format!("{name}.png"));
        Renderer2D::save_rgba_png(&path, width, height, &rgba).expect("png");
        println!("wrote {}", path.display());
    };

    runner.frame(clear).expect("first frame");
    let target = FixHereTarget {
        role: Some(AccessibilityRole::Button),
        name: Some("Conduit Map".to_string()),
        ..Default::default()
    };
    {
        let OffscreenRunner { app, window, .. } = &mut runner;
        app.update_entity(&fix_here, |ctrl, cx| {
            ctrl.open_for_target(target, FixHereScope::App, window, cx);
        });
    }
    shoot(&mut runner, "1-chat-empty");

    runner.app.update_entity(&fix_here, |ctrl, cx| {
        ctrl.send_prompt(
            "The label is hard to read on the dark theme.".to_string(),
            cx,
        );
    });
    for _ in 0..40 {
        runner.frame(clear).expect("frame");
        std::thread::sleep(Duration::from_millis(3));
    }
    host.thread("t-3", |t| {
        t.messages.push(FixHereMessage::agent(
            "## Fixed the label contrast\n\nThe **Conduit Map** button used `theme.text_muted` on `theme.surface`. It now uses `theme.text`.\n\n- Contrast went from 3.1:1 to 11.4:1\n- Checked both themes\n  - dark\n  - light\n\n```rust\n.text_color(theme.text)\n```\n\n| File | Lines |\n| --- | --- |\n| `src/ui/map.rs` | +1 / -1 |\n\n> Run `./scripts/check --headless` before you commit.",
        ));
        t.tasks = vec![AgentBackgroundTask {
            task_id: "task-1".to_string(),
            kind: "subagent".to_string(),
            description: "Audit the other buttons".to_string(),
            child_thread_id: Some("sub-1".to_string()),
        }];
    });
    runner.app.update_entity(&fix_here, |ctrl, cx| {
        ctrl.attach_files([PathBuf::from("/home/you/shots/before.png")], cx);
        ctrl.send_prompt("Also check the tooltip.".to_string(), cx);
    });
    shoot(&mut runner, "2-chat-running");

    host.reply("t-3", "The tooltip already meets 4.5:1.");
    runner.app.update_entity(&fix_here, |ctrl, cx| {
        ctrl.patch_preview = Some(FixHerePatchPreview {
            repo_dir: PathBuf::from("/home/you/code/demo"),
            status_summary: " M src/ui/map.rs\n".to_string(),
            files_changed: 1,
            insertions: 1,
            deletions: 1,
            diff: "diff --git a/src/ui/map.rs b/src/ui/map.rs\nindex 3f1c2aa..9b0d4e1 100644\n--- a/src/ui/map.rs\n+++ b/src/ui/map.rs\n@@ -41,7 +41,7 @@ fn conduit_button(theme: &Theme) -> Button {\n     button(\"conduit-btn\", \"Conduit Map\")\n         .variant(ButtonVariant::Secondary)\n-        .text_color(theme.text_muted)\n+        .text_color(theme.text)\n         .on_click(open_map)\n }\n".to_string(),
        });
        ctrl.set_tab(FixHereTab::Changes, cx);
    });
    shoot(&mut runner, "3-changes");

    runner
        .app
        .update_entity(&fix_here, |ctrl, cx| ctrl.set_tab(FixHereTab::Threads, cx));
    runner
        .app
        .update_entity(&fix_here, |ctrl, cx| ctrl.refresh_threads(cx));
    shoot(&mut runner, "4-threads");

    runner
        .app
        .update_entity(&fix_here, |ctrl, cx| ctrl.set_tab(FixHereTab::Settings, cx));
    shoot(&mut runner, "5-settings");

    runner
        .app
        .update_entity(&fix_here, |ctrl, cx| ctrl.set_tab(FixHereTab::Chat, cx));
    shoot(&mut runner, "6-chat-settled");
    drop(runner);

    // The same popup on a host the user connected.
    let host = FakeHost::connected();
    let mut config =
        FixHereConfig::for_t3_code("Demo", "/home/you/code/demo").transport(host.clone());
    config.poll_interval = Duration::from_millis(2);
    config.idle_poll_interval = Duration::from_millis(4);
    let mut slot: Option<Entity<FixHereController>> = None;
    let mut runner = OffscreenRunner::new((width, height), 1.0, |app, _| {
        let ctrl = app.new_entity(|cx| FixHereController::new(config, cx));
        slot = Some(ctrl.clone());
        app.new_entity(|_| DemoFixView { fix_here: ctrl })
    })
    .expect("offscreen renderer");
    let font = find_noto_font(NotoFont::Latin)
        .ok()
        .flatten()
        .expect("a Latin Noto font");
    runner
        .load_font(&fs::read(font).expect("font bytes"))
        .expect("font loads");
    let fix_here = slot.expect("controller");
    runner.frame(clear).expect("first frame");
    let target = FixHereTarget {
        role: Some(AccessibilityRole::Button),
        name: Some("Conduit Map".to_string()),
        ..Default::default()
    };
    {
        let OffscreenRunner { app, window, .. } = &mut runner;
        app.update_entity(&fix_here, |ctrl, cx| {
            ctrl.open_for_target(target, FixHereScope::App, window, cx);
        });
    }
    runner.app.update_entity(&fix_here, |ctrl, cx| {
        ctrl.send_prompt("Restyle this button.".to_string(), cx);
    });
    for _ in 0..40 {
        runner.frame(clear).expect("frame");
        std::thread::sleep(Duration::from_millis(3));
    }
    host.thread("t-1", |t| {
        t.messages
            .push(FixHereMessage::agent("Two things to settle before I edit."));
        t.waiting_for_input = true;
        t.requests = vec![AgentPendingRequest {
            request_id: "req-1".to_string(),
            questions: vec![
                question("color", "Color", "Which color?", &["Blue", "Red"], false),
                question(
                    "sizes",
                    "Sizes",
                    "Which sizes get the new style?",
                    &["Small", "Large"],
                    true,
                ),
            ],
        }];
        t.queue = vec![
            queued("q-1", "then run the tests", false),
            queued("q-2", "then update the changelog", false),
        ];
        t.activity = vec![
            AgentActivityItem {
                position: 1,
                kind: "user_message".to_string(),
                status: "completed".to_string(),
                title: None,
                text: "Restyle this button.".to_string(),
                run_id: Some("run-1".to_string()),
                ..Default::default()
            },
            AgentActivityItem {
                position: 2,
                kind: "tool_call".to_string(),
                status: "completed".to_string(),
                title: Some("Read src/ui/map.rs".to_string()),
                text: "212 lines".to_string(),
                run_id: Some("run-1".to_string()),
                ..Default::default()
            },
            AgentActivityItem {
                position: 3,
                kind: "tool_call".to_string(),
                status: "in_progress".to_string(),
                title: Some("Search for other uses of conduit-btn".to_string()),
                text: String::new(),
                run_id: Some("run-1".to_string()),
                ..Default::default()
            },
            AgentActivityItem {
                position: 4,
                kind: "assistant_message".to_string(),
                status: "completed".to_string(),
                title: None,
                text: "Two things to settle before I edit.".to_string(),
                run_id: Some("run-1".to_string()),
                ..Default::default()
            },
        ];
    });
    for _ in 0..40 {
        runner.frame(clear).expect("frame");
        std::thread::sleep(Duration::from_millis(3));
    }
    runner.app.update_entity(&fix_here, |ctrl, cx| {
        ctrl.pick_answer("req-1", "color", "Blue", cx);
        ctrl.pick_answer("req-1", "sizes", "Large", cx);
    });
    shoot(&mut runner, "7-connected-question-and-queue");

    runner
        .app
        .update_entity(&fix_here, |ctrl, cx| ctrl.set_tab(FixHereTab::Activity, cx));
    shoot(&mut runner, "8-connected-activity");

    runner
        .app
        .update_entity(&fix_here, |ctrl, cx| ctrl.set_tab(FixHereTab::Settings, cx));
    shoot(&mut runner, "9-connected-settings");

    host.thread("t-1", |t| {
        t.requests.clear();
        t.waiting_for_input = false;
        t.status = "running".to_string();
    });
    runner
        .app
        .update_entity(&fix_here, |ctrl, cx| ctrl.set_tab(FixHereTab::Chat, cx));
    shoot(&mut runner, "10-connected-running");
}

struct ScriptedReloader {
    plan: Mutex<FixHereApplyPlan>,
    prepared: Mutex<FixHereReloadPrepared>,
    prepare_calls: std::sync::atomic::AtomicUsize,
}

impl ScriptedReloader {
    fn new(plan: FixHereApplyPlan, prepared: FixHereReloadPrepared) -> Arc<Self> {
        Arc::new(Self {
            plan: Mutex::new(plan),
            prepared: Mutex::new(prepared),
            prepare_calls: std::sync::atomic::AtomicUsize::new(0),
        })
    }
}

impl FixHereReloader for ScriptedReloader {
    fn plan(&self, _ctx: &FixHereReloadContext) -> FixHereApplyPlan {
        self.plan.lock().unwrap().clone()
    }

    fn prepare(
        &self,
        _ctx: &FixHereReloadContext,
        _plan: &FixHereApplyPlan,
    ) -> FixHereReloadPrepared {
        self.prepare_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.prepared.lock().unwrap().clone()
    }
}

#[test]
fn cargo_reloader_plans_hot_reload_vs_restart_and_stages_library() {
    let tmp =
        std::env::temp_dir().join(format!("gedk-cargo-reloader-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let src_lib = tmp.join("libdemo_ui.so");
    fs::write(&src_lib, b"fake-so-bytes").unwrap();
    let stage_dir = tmp.join("staged");

    let reloader = CargoFixHereReloader::with_hot_reload(
        ["app/src/"],
        CargoBuildSpec::cargo(["build", "-p", "demo-ui"], src_lib.clone()),
        CargoBuildSpec::cargo(["build"], tmp.join("demo-app")),
    )
    .restart_paths(["app/src/main.rs", "app/src/hot_session.rs"])
    .stage_dir(&stage_dir);

    let ctx = |scope, files: &[&str]| FixHereReloadContext {
        scope,
        target_dir: tmp.clone(),
        base_commit: None,
        changed_files: files.iter().map(|s| (*s).to_string()).collect(),
    };

    assert_eq!(
        reloader.plan(&ctx(FixHereScope::App, &["README.md", "docs/guide.md"])),
        FixHereApplyPlan::NoChange
    );
    assert!(matches!(
        reloader.plan(&ctx(FixHereScope::App, &["app/src/ui/conduit.rs"])),
        FixHereApplyPlan::HotReload { .. }
    ));
    assert!(matches!(
        reloader.plan(&ctx(FixHereScope::App, &["app/src/main.rs"])),
        FixHereApplyPlan::RestartRequired { ref reason } if reason.contains("app/src/main.rs")
    ));
    assert!(matches!(
        reloader.plan(&ctx(FixHereScope::App, &["app/Cargo.toml"])),
        FixHereApplyPlan::RestartRequired { ref reason } if reason.contains("Cargo.toml")
    ));
    assert!(matches!(
        reloader.plan(&ctx(FixHereScope::Gedk, &["crates/gedk/src/lib.rs"])),
        FixHereApplyPlan::RestartRequired { ref reason } if reason.contains("gedk")
    ));

    let staged = stage_library(&src_lib, &stage_dir, 7).expect("stage");
    assert!(staged.is_file());
    assert!(
        staged
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains("-7.so")
    );
    assert_eq!(
        extract_cargo_error_summary("compiling foo\nerror[E0308]: mismatched types\n  --> a.rs:1"),
        "error[E0308]: mismatched types"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn fix_here_auto_hot_reloads_live_when_agent_completes_even_with_popup_closed() {
    let host = FakeHost::new(true);
    let reloader = ScriptedReloader::new(
        FixHereApplyPlan::HotReload {
            summary: "Rebuilding UI module…".to_string(),
        },
        FixHereReloadPrepared::HotReady {
            artifact_path: Some(PathBuf::from("/tmp/libfake.1.so")),
            summary: "Applied live in 0.8s".to_string(),
        },
    );
    let applied = Rc::new(std::cell::RefCell::new(Vec::<PathBuf>::new()));
    let applied_cb = Rc::clone(&applied);

    let cfg = FixHereConfig::for_t3_code("Demo App", PathBuf::from("."))
        .vendored_gedk(None)
        .transport(host.clone())
        .poll_interval(Duration::from_millis(100))
        .reloader(Arc::clone(&reloader) as Arc<dyn FixHereReloader>)
        .on_hot_reload(move |prepared, _, _| match prepared {
            FixHereReloadPrepared::HotReady {
                artifact_path: Some(p),
                summary,
            } => {
                applied_cb.borrow_mut().push(p.clone());
                FixHereApplyResult::Applied(summary.clone())
            }
            _ => FixHereApplyResult::Failed("unexpected".to_string()),
        });
    let (mut harness, fix_here) = open(cfg);

    start_thread(&mut harness, &fix_here, "Tighten the sidebar");
    assert_eq!(
        *fix_here.read(harness.app()).status(),
        FixHereThreadState::Running
    );
    // Close the popup while the agent works; auto-reload must still run and surface a toast.
    harness
        .app_mut()
        .update_entity(&fix_here, |ctrl, cx| ctrl.close(cx));
    harness.draw();

    host.thread("t-1", |t| {
        t.status = "completed".to_string();
        t.messages.push(FixHereMessage::agent("Updated sidebar."));
    });
    pump_until(&mut harness, "hot reload prepares automatically", |h| {
        fix_here.read(h.app()).pending_hot_apply.is_some()
    });
    // `pump_until` draws once ready, which invokes `apply_pending_hot_reload` in `FixHereHost`.
    assert_eq!(
        applied.borrow().as_slice(),
        &[PathBuf::from("/tmp/libfake.1.so")]
    );
    harness.draw();
    assert_eq!(
        *fix_here.read(harness.app()).reload_state(),
        FixHereReloadState::Reloaded {
            summary: "Applied live in 0.8s".to_string(),
        }
    );
    assert!(
        harness
            .find_by_name_contains("Applied live in 0.8s")
            .is_some(),
        "expected floating live-reload confirmation toast when dialog is closed"
    );
}

#[test]
fn fix_here_prompts_before_restarting_and_only_restarts_on_user_confirmation() {
    let host = FakeHost::new(true);
    let rebuilt_bin = PathBuf::from("/tmp/demo-app-rebuilt");
    let reloader = ScriptedReloader::new(
        FixHereApplyPlan::RestartRequired {
            reason: "Changed app/src/main.rs outside the live-reloadable UI module.".to_string(),
        },
        FixHereReloadPrepared::RestartReady {
            reason: "Changed app/src/main.rs outside the live-reloadable UI module.".to_string(),
            detail: Some("Rebuilt in 2.1s".to_string()),
            binary_path: Some(rebuilt_bin.clone()),
        },
    );
    let restarted_with = Rc::new(std::cell::RefCell::new(Vec::<Option<PathBuf>>::new()));
    let restart_cb = Rc::clone(&restarted_with);

    let cfg = FixHereConfig::for_t3_code("Demo App", PathBuf::from("."))
        .vendored_gedk(None)
        .transport(host.clone())
        .poll_interval(Duration::from_millis(100))
        .reloader(Arc::clone(&reloader) as Arc<dyn FixHereReloader>)
        .on_restart_confirmed(move |bin, _, _| {
            restart_cb.borrow_mut().push(bin.map(Path::to_path_buf));
            Ok(())
        });
    let (mut harness, fix_here) = open(cfg);

    start_thread(&mut harness, &fix_here, "Change host shell startup");
    harness
        .app_mut()
        .update_entity(&fix_here, |ctrl, cx| ctrl.close(cx));
    harness.draw();

    host.thread("t-1", |t| {
        t.status = "completed".to_string();
        t.messages.push(FixHereMessage::agent("Updated main.rs."));
    });
    pump_until(&mut harness, "restart prompt appears", |h| {
        matches!(
            fix_here.read(h.app()).reload_state(),
            FixHereReloadState::RestartPrompt { .. }
        )
    });
    // Must NEVER restart silently without user confirmation.
    assert!(restarted_with.borrow().is_empty());
    assert!(harness.find_by_name("Restart Now").is_some());
    assert!(harness.find_by_name("Later").is_some());

    // Clicking Later hides the floating prompt without restarting.
    assert!(harness.click_by_name("Later"));
    harness.draw();
    assert!(restarted_with.borrow().is_empty());
    assert!(harness.find_by_name("Restart Now").is_none());

    // Reopening the dialog still shows the pending restart prompt so the user can confirm later.
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.open = true;
        cx.notify();
    });
    harness.draw();
    assert!(harness.click_by_name("Restart Now"));
    harness.draw();
    assert_eq!(restarted_with.borrow().as_slice(), &[Some(rebuilt_bin)]);
}

#[test]
fn fix_here_failed_reload_keeps_app_alive_and_hands_error_back_to_agent() {
    let host = FakeHost::new(true);
    let reloader = ScriptedReloader::new(
        FixHereApplyPlan::HotReload {
            summary: "Rebuilding UI module…".to_string(),
        },
        FixHereReloadPrepared::Failed {
            message: "error[E0425]: cannot find value `missing_var`".to_string(),
            diagnostics: Some(
                "error[E0425]: cannot find value `missing_var` in src/ui.rs:12".to_string(),
            ),
            origin: BuildErrorOrigin::TargetCheckout,
        },
    );

    let cfg = FixHereConfig::for_t3_code("Demo App", PathBuf::from("."))
        .vendored_gedk(None)
        .transport(host.clone())
        .poll_interval(Duration::from_millis(100))
        .reloader(Arc::clone(&reloader) as Arc<dyn FixHereReloader>);
    let (mut harness, fix_here) = open(cfg);

    start_thread(&mut harness, &fix_here, "Refactor sidebar");
    host.thread("t-1", |t| {
        t.status = "completed".to_string();
        t.messages.push(FixHereMessage::agent("Done."));
    });
    pump_until(&mut harness, "failed reload banner appears", |h| {
        matches!(
            fix_here.read(h.app()).reload_state(),
            FixHereReloadState::Failed { .. }
        )
    });
    assert!(harness.click_by_name("Ask Agent to Fix"));
    pump_until(&mut harness, "compiler error sent back to agent", |_| {
        host.thread("t-1", |t| {
            t.messages.iter().any(|m| m.text.contains("missing_var"))
        })
    });
}

#[test]
fn stage_library_never_reuses_filename_across_reloader_recreation() {
    let tmp = std::env::temp_dir().join(format!("gedk-stage-unique-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let src_lib = tmp.join("libdemo_ui.so");
    fs::write(&src_lib, b"generation-1").unwrap();
    let stage_dir = tmp.join("staged");

    // Simulate two successive hot reloads where the reloaded session instantiates a fresh
    // CargoFixHereReloader whose local `stage_seq` resets to 1.
    let staged_1 = stage_library(&src_lib, &stage_dir, 1).expect("stage 1");
    fs::write(&src_lib, b"generation-2").unwrap();
    let staged_2 = stage_library(&src_lib, &stage_dir, 1).expect("stage 2");

    assert_ne!(
        staged_1, staged_2,
        "successive hot reloads must NEVER reuse a staged filename (dlopen caches by path)"
    );
    assert_eq!(fs::read(&staged_1).unwrap(), b"generation-1");
    assert_eq!(fs::read(&staged_2).unwrap(), b"generation-2");

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn workspace_baseline_prevents_preexisting_dirty_restart_file_from_poisoning_hot_reload() {
    let tmp = std::env::temp_dir().join(format!("gedk-baseline-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("app/src/ui")).unwrap();

    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&tmp)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init"]);
    fs::write(tmp.join("app/src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(tmp.join("app/src/ui/button.rs"), "pub fn label() {}\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "init"]);

    // Pre-existing dirty edit to a restart_paths file BEFORE Fix Right Here starts.
    fs::write(tmp.join("app/src/main.rs"), "fn main() { /* dirty */ }\n").unwrap();
    let baseline = capture_workspace_baseline(&tmp);

    // Fix Right Here edits ONLY a hot-reloadable UI file.
    fs::write(
        tmp.join("app/src/ui/button.rs"),
        "pub fn label() { /* updated */ }\n",
    )
    .unwrap();
    let changed = collect_changed_files_since_baseline(&tmp, None, Some(&baseline));
    assert_eq!(changed, vec!["app/src/ui/button.rs".to_string()]);

    let reloader = CargoFixHereReloader::with_hot_reload(
        ["app/src/"],
        CargoBuildSpec::cargo(["build", "-p", "demo-ui"], tmp.join("libdemo.so")),
        CargoBuildSpec::cargo(["build"], tmp.join("demo-app")),
    )
    .restart_paths(["app/src/main.rs"]);
    let plan = reloader.plan(&FixHereReloadContext {
        scope: FixHereScope::App,
        target_dir: tmp.clone(),
        base_commit: None,
        changed_files: changed,
    });
    assert!(
        matches!(plan, FixHereApplyPlan::HotReload { .. }),
        "pre-existing untouched main.rs dirty edit must not force restart; got {plan:?}"
    );

    // Now if the agent actually edits main.rs, its stamp changes and plan requires restart.
    std::thread::sleep(Duration::from_millis(15));
    fs::write(
        tmp.join("app/src/main.rs"),
        "fn main() { /* agent touched host */ }\n",
    )
    .unwrap();
    let changed2 = collect_changed_files_since_baseline(&tmp, None, Some(&baseline));
    assert!(changed2.iter().any(|p| p == "app/src/main.rs"));
    let plan2 = reloader.plan(&FixHereReloadContext {
        scope: FixHereScope::App,
        target_dir: tmp.clone(),
        base_commit: None,
        changed_files: changed2,
    });
    assert!(matches!(plan2, FixHereApplyPlan::RestartRequired { .. }));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn fix_here_post_send_stale_completed_does_not_drop_polling_and_reloads_second_turn() {
    let tmp = std::env::temp_dir().join(format!("gedk-stale-send-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("app/src")).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&tmp)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git runs");
        assert!(out.status.success());
    };
    git(&["init"]);
    fs::write(tmp.join("app/src/ui.rs"), "pub const V: u32 = 1;\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "init"]);

    let host = FakeHost::new(true);
    let reloader = ScriptedReloader::new(
        FixHereApplyPlan::HotReload {
            summary: "Rebuilding UI module…".to_string(),
        },
        FixHereReloadPrepared::HotReady {
            artifact_path: Some(PathBuf::from("/tmp/libfake-turn.so")),
            summary: "Applied live".to_string(),
        },
    );
    let applied = Rc::new(std::cell::RefCell::new(0usize));
    let applied_cb = Rc::clone(&applied);

    let cfg = FixHereConfig::for_t3_code("Demo App", &tmp)
        .vendored_gedk(None)
        .default_use_worktree(false)
        .transport(host.clone())
        .poll_interval(Duration::from_millis(25))
        .idle_poll_interval(Duration::from_millis(50))
        .reloader(Arc::clone(&reloader) as Arc<dyn FixHereReloader>)
        .on_hot_reload(move |_, _, _| {
            *applied_cb.borrow_mut() += 1;
            FixHereApplyResult::Applied("Applied live".to_string())
        });
    let (mut harness, fix_here) = open(cfg);

    // Turn 1 completes and applies live.
    start_thread(&mut harness, &fix_here, "First edit");
    fs::write(tmp.join("app/src/ui.rs"), "pub const V: u32 = 2;\n").unwrap();
    host.thread("t-1", |t| {
        t.status = "completed".to_string();
        t.run_count = 1;
        t.messages.push(FixHereMessage::agent("Done turn 1."));
    });
    pump_until(&mut harness, "turn 1 hot reload prepares", |h| {
        fix_here.read(h.app()).has_pending_hot_reload()
    });
    assert_eq!(*applied.borrow(), 1);

    // Now simulate T3 persisting Turn 2's user message while `status` stays `"completed"` for
    // 4 polls before the agent run starts, AND the user closes the popup right after sending!
    host.thread("t-1", |t| {
        t.stale_completed_polls_after_send = 4;
    });
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.send_prompt("Add TypeScript syntax highlighting".to_string(), cx);
        ctrl.close(cx);
    });
    let polls_start = host.with(|s| s.polls);
    pump_until(&mut harness, "stale completed polls observed", |_| {
        host.with(|s| s.polls) >= polls_start + 3
    });
    assert_eq!(
        *fix_here.read(harness.app()).status(),
        FixHereThreadState::Running,
        "stale completed snapshot after send must keep thread Running"
    );
    assert_eq!(
        *applied.borrow(),
        1,
        "must not prematurely fire reload before Turn 2 finishes"
    );

    // Turn 2 now runs, edits the file, and finishes.
    fs::write(
        tmp.join("app/src/ui.rs"),
        "pub const V: u32 = 3; // highlighted\n",
    )
    .unwrap();
    host.thread("t-1", |t| {
        t.status = "completed".to_string();
        t.run_count = 2;
        t.messages
            .push(FixHereMessage::agent("Added highlighting."));
    });
    pump_until(&mut harness, "turn 2 hot reload prepares", |h| {
        fix_here.read(h.app()).has_pending_hot_reload()
    });
    assert_eq!(*applied.borrow(), 2);

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn fix_here_recovers_from_transient_poll_outage_and_still_auto_reloads() {
    let host = FakeHost::new(true);
    let reloader = ScriptedReloader::new(
        FixHereApplyPlan::HotReload {
            summary: "Rebuilding UI module…".to_string(),
        },
        FixHereReloadPrepared::HotReady {
            artifact_path: Some(PathBuf::from("/tmp/libfake-recovered.so")),
            summary: "Applied live after outage".to_string(),
        },
    );
    let applied = Rc::new(std::cell::RefCell::new(0usize));
    let applied_cb = Rc::clone(&applied);

    let cfg = FixHereConfig::for_t3_code("Demo App", PathBuf::from("."))
        .vendored_gedk(None)
        .transport(host.clone())
        .poll_interval(Duration::from_millis(20))
        .idle_poll_interval(Duration::from_millis(30))
        .reloader(Arc::clone(&reloader) as Arc<dyn FixHereReloader>)
        .on_hot_reload(move |_, _, _| {
            *applied_cb.borrow_mut() += 1;
            FixHereApplyResult::Applied("Applied live after outage".to_string())
        });
    let (mut harness, fix_here) = open(cfg);

    start_thread(&mut harness, &fix_here, "Long running edit");
    harness
        .app_mut()
        .update_entity(&fix_here, |ctrl, cx| ctrl.close(cx));

    // Inject 5 consecutive poll failures (> MAX_POLL_FAILURES = 3) while the agent finishes.
    host.with(|s| s.failing_polls = 5);
    host.thread("t-1", |t| {
        t.status = "completed".to_string();
        t.run_count = 1;
        t.messages
            .push(FixHereMessage::agent("Finished during outage."));
    });

    // Polling must recover after the outage clears and still auto-reload!
    pump_until(
        &mut harness,
        "hot reload prepares after poll recovery",
        |h| fix_here.read(h.app()).has_pending_hot_reload(),
    );
    assert_eq!(*applied.borrow(), 1);
    assert_eq!(
        *fix_here.read(harness.app()).status(),
        FixHereThreadState::Completed
    );
}

#[test]
fn fix_here_closed_popup_reconciles_external_turn_edits_after_restore() {
    let tmp = std::env::temp_dir().join(format!("gedk-reconcile-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("app/src")).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&tmp)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git runs");
        assert!(out.status.success());
    };
    git(&["init"]);
    fs::write(tmp.join("app/src/ui.rs"), "pub const X: u32 = 1;\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "init"]);

    let host = FakeHost::new(true);
    host.add_thread(HostThread {
        id: "t-restored".to_string(),
        title: "Edit Durable Workflow Code".to_string(),
        status: "completed".to_string(),
        run_count: 1,
        messages: vec![
            FixHereMessage::user("Turn 1"),
            FixHereMessage::agent("Turn 1 done"),
        ],
        ..Default::default()
    });

    let reloader = ScriptedReloader::new(
        FixHereApplyPlan::HotReload {
            summary: "Rebuilding UI module…".to_string(),
        },
        FixHereReloadPrepared::HotReady {
            artifact_path: Some(PathBuf::from("/tmp/libfake-reconciled.so")),
            summary: "Applied live".to_string(),
        },
    );
    let applied = Rc::new(std::cell::RefCell::new(0usize));
    let applied_cb = Rc::clone(&applied);

    let cfg = FixHereConfig::for_t3_code("Demo App", &tmp)
        .vendored_gedk(None)
        .default_use_worktree(false)
        .transport(host.clone())
        .poll_interval(Duration::from_millis(20))
        .idle_poll_interval(Duration::from_millis(40))
        .reloader(Arc::clone(&reloader) as Arc<dyn FixHereReloader>)
        .on_hot_reload(move |_, _, _| {
            *applied_cb.borrow_mut() += 1;
            FixHereApplyResult::Applied("Applied live".to_string())
        });
    let (mut harness, fix_here) = open(cfg);

    // Simulate restoring the session right after Hot Reload #1 with the popup CLOSED.
    let baseline = capture_workspace_baseline(&tmp);
    let changed_now = collect_changed_files_since_baseline(&tmp, None, Some(&baseline));
    let fp_now = compute_change_fingerprint(&tmp, &changed_now);
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.restore_thread_session("t-restored", FixHereScope::App, false, cx);
        ctrl.restore_reload_session_state(FixHereReloadSessionState {
            base_commit: baseline.head_commit.clone(),
            last_applied_fingerprint: Some(fp_now),
            last_seen_run_count: 1,
            workspace_baseline: Some(baseline),
        });
    });

    // Wait a couple of idle polls with no edits: must NOT spuriously reload!
    let polls_before = host.with(|s| s.polls);
    pump_until(
        &mut harness,
        "restored closed session polls in background",
        |_| host.with(|s| s.polls) >= polls_before + 2,
    );
    assert_eq!(
        *applied.borrow(),
        0,
        "restored session with no new edits must not spuriously reload"
    );

    // Now simulate an edit landing on disk from an external T3 window (even without status
    // flipping to running first!): convergent reconciliation must detect and hot-reload it!
    fs::write(
        tmp.join("app/src/ui.rs"),
        "pub const X: u32 = 2; // external edit\n",
    )
    .unwrap();
    host.thread("t-restored", |t| {
        t.run_count = 2;
        t.messages
            .push(FixHereMessage::agent("Added highlighting."));
    });
    pump_until(
        &mut harness,
        "external turn on closed popup prepares hot reload",
        |h| fix_here.read(h.app()).has_pending_hot_reload(),
    );
    assert_eq!(*applied.borrow(), 1);

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn hot_module_abi_header_macro_verifies_matching_and_rejects_mismatches() {
    const HEADER: HotModuleAbiHeader = crate::hot_module_abi_header!(7);
    assert_eq!(unsafe { HEADER.verify(7) }, Ok(()));
    assert_eq!(
        unsafe { HEADER.verify(8) },
        Err(HotModuleAbiError::AbiVersionMismatch {
            expected: 8,
            actual: 7,
        })
    );

    const BAD_RUSTC: HotModuleAbiHeader =
        HotModuleAbiHeader::new(7, "rustc 0.0.0 (fake)", PLATFORM_BUILD_ID);
    assert!(matches!(
        unsafe { BAD_RUSTC.verify(7) },
        Err(HotModuleAbiError::RustcVersionMismatch { .. })
    ));

    const BAD_BUILD_ID: HotModuleAbiHeader =
        HotModuleAbiHeader::new(7, PLATFORM_RUSTC_VERSION, "deadbeef");
    assert!(matches!(
        unsafe { BAD_BUILD_ID.verify(7) },
        Err(HotModuleAbiError::PlatformBuildIdMismatch { .. })
    ));
}

#[test]
fn cargo_reloader_plans_gedk_hot_reload_rules() {
    let tmp = std::env::temp_dir().join(format!(
        "gedk-reloader-ok-scope-{}",
        std::process::id()
    ));
    let reloader = CargoFixHereReloader::with_hot_reload(
        ["app/src/"],
        CargoBuildSpec::cargo(["build", "-p", "demo-ui"], tmp.join("libdemo_ui.so")),
        CargoBuildSpec::cargo(["build"], tmp.join("demo-app")),
    )
    .gedk_hot_reload(
        ["crates/gedk/src/"],
        ["crates/gedk-platform/"],
        ["*.md", "docs/"],
    );

    let ctx = |files: &[&str]| FixHereReloadContext {
        scope: FixHereScope::Gedk,
        target_dir: tmp.clone(),
        base_commit: None,
        changed_files: files.iter().map(|s| (*s).to_string()).collect(),
    };

    assert!(matches!(
        reloader.plan(&ctx(&["crates/gedk/src/elements/text_area.rs"])),
        FixHereApplyPlan::HotReload { ref summary } if summary.contains("gedk")
    ));
    assert!(matches!(
        reloader.plan(&ctx(&["crates/gedk-platform/src/app.rs"])),
        FixHereApplyPlan::RestartRequired { ref reason } if reason.contains("gedk-platform/src/app.rs")
    ));
    assert!(matches!(
        reloader.plan(&ctx(&["crates/gedk/Cargo.toml"])),
        FixHereApplyPlan::RestartRequired { ref reason } if reason.contains("Cargo.toml")
    ));
    assert_eq!(
        reloader.plan(&ctx(&["docs/notes.md"])),
        FixHereApplyPlan::NoChange
    );
}

#[test]
fn resolve_spec_for_target_gedk_preserves_app_manifest_and_injects_patch_override() {
    let tmp = std::env::temp_dir().join(format!("gedk-resolve-ok-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let app_repo = tmp.join("btv-repo");
    let ok_wt = tmp.join("godot-platform-wt");
    fs::create_dir_all(app_repo.join("app")).unwrap();
    fs::create_dir_all(ok_wt.join("crates/gedk")).unwrap();
    fs::create_dir_all(ok_wt.join("crates/gedk-platform")).unwrap();
    fs::write(
        app_repo.join("app/Cargo.toml"),
        "[package]\nname = \"btv-app\"\nversion = \"0.1.0\"\n\n[patch.crates-io]\ngedk = { path = \"../../godot-platform-rs/crates/gedk\" }\n",
    )
    .unwrap();
    fs::write(
        ok_wt.join("crates/gedk/Cargo.toml"),
        "[package]\nname = \"gedk\"\n",
    )
    .unwrap();
    fs::write(
        ok_wt.join("crates/gedk-platform/Cargo.toml"),
        "[package]\nname = \"gedk-platform\"\n",
    )
    .unwrap();

    let app_manifest = app_repo.join("app/Cargo.toml");
    let app_output = app_repo.join("app/target/debug/libbtv_ui.so");
    let hot_spec = CargoBuildSpec::cargo(
        [
            "build",
            "--manifest-path",
            app_manifest.to_string_lossy().as_ref(),
            "-p",
            "btv-ui",
        ],
        app_output.clone(),
    )
    .working_dir(&app_repo);
    let full_spec = CargoBuildSpec::cargo(
        ["build", "--manifest-path", &app_manifest.to_string_lossy()],
        app_repo.join("app/target/debug/btv-app"),
    )
    .working_dir(&app_repo);

    let reloader =
        CargoFixHereReloader::with_hot_reload(["app/src/"], hot_spec.clone(), full_spec.clone());
    let ov = GedkPatchOverride::new(&ok_wt);
    let (cwd, args, output_path) = reloader.resolve_spec_for_target(
        &hot_spec,
        &ok_wt,
        FixHereScope::Gedk,
        true,
        Some(&ov),
    );

    assert_eq!(cwd, app_repo, "Gedk scope must keep app working_dir");
    assert_eq!(
        output_path, app_output,
        "Gedk scope must not rewrite app output_path into godot-platform-rs"
    );
    assert!(
        args.iter()
            .any(|a| a == app_manifest.to_string_lossy().as_ref()),
        "Gedk scope must preserve app --manifest-path; got {args:?}"
    );
    assert!(
        !args
            .iter()
            .any(|a| a.contains("godot-platform-wt/app/Cargo.toml")),
        "Gedk scope must never rewrite app manifest path into worktree; got {args:?}"
    );
    assert!(
        args.iter().any(|a| {
            a.starts_with("patch.crates-io.gedk.path=")
                && a.contains(
                    &ok_wt
                        .join("crates/gedk")
                        .to_string_lossy()
                        .to_string(),
                )
        }),
        "expected --config patch.crates-io.gedk.path pointing at ok_wt; got {args:?}"
    );
    // Hot builds MUST NOT patch `gedk-platform` or `gedk-platform-dylib`:
    // changing their source path changes rustc's `-C metadata` crate disambiguator hash (`Cs...`)
    // and breaks `dlopen` against the host's already-loaded `libgedk_platform_dylib.so`.
    assert!(
        !args
            .iter()
            .any(|a| a.starts_with("patch.crates-io.gedk-platform")),
        "hot builds must never redirect gedk-platform*; got {args:?}"
    );

    // Full (`RestartRequired`, is_hot_build = false) builds DO redirect all crates including
    // `gedk-platform` so host binary + dylib rebuild together from `ok_wt`.
    let (_full_cwd, full_args, _full_out) = reloader.resolve_spec_for_target(
        &full_spec,
        &ok_wt,
        FixHereScope::Gedk,
        false,
        Some(&ov),
    );
    assert!(
        full_args.iter().any(|a| {
            a.starts_with("patch.crates-io.gedk-platform.path=")
                && a.contains(
                    &ok_wt
                        .join("crates/gedk-platform")
                        .to_string_lossy()
                        .to_string(),
                )
        }),
        "expected full build to patch gedk-platform to ok_wt; got {full_args:?}"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn resolve_spec_for_target_app_with_hot_target_dir_and_patch_override() {
    let tmp = std::env::temp_dir().join(format!("gedk-resolve-app-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let app_repo = tmp.join("app-repo");
    let app_wt = tmp.join("app-wt");
    let ok_snap = tmp.join("ok-snapshot");
    let hot_target = tmp.join("hot-target");
    fs::create_dir_all(&app_repo).unwrap();
    fs::create_dir_all(&app_wt).unwrap();
    fs::create_dir_all(ok_snap.join("crates/gedk")).unwrap();
    fs::write(
        app_wt.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[patch.crates-io]\ngedk = { path = \"../ok/crates/gedk\" }\n",
    )
    .unwrap();
    fs::write(
        ok_snap.join("crates/gedk/Cargo.toml"),
        "[package]\nname = \"gedk\"\n",
    )
    .unwrap();

    let debug_spec = CargoBuildSpec::cargo(
        ["build", "-p", "demo-ui"],
        app_repo.join("target/debug/libdemo_ui.so"),
    )
    .working_dir(&app_repo);
    let release_spec = CargoBuildSpec::cargo(
        ["build", "--release", "-p", "demo-ui"],
        app_repo.join("target/release/libdemo_ui.so"),
    )
    .working_dir(&app_repo);
    let full_spec = CargoBuildSpec::cargo(["build"], app_repo.join("target/debug/demo-app"))
        .working_dir(&app_repo);

    let reloader = CargoFixHereReloader::with_hot_reload(["src/"], debug_spec.clone(), full_spec)
        .hot_target_dir(&hot_target);

    let ov = GedkPatchOverride::new(&ok_snap);
    let (cwd, args, out) =
        reloader.resolve_spec_for_target(&debug_spec, &app_wt, FixHereScope::App, true, Some(&ov));
    assert_eq!(cwd, app_wt);
    assert_eq!(out, hot_target.join("debug/libdemo_ui.so"));
    assert!(
        args.windows(2)
            .any(|w| { w[0] == "--target-dir" && w[1] == hot_target.to_string_lossy() })
    );
    assert!(args.iter().any(|a| {
        a.starts_with("patch.crates-io.gedk.path=")
            && a.contains(
                &ok_snap
                    .join("crates/gedk")
                    .to_string_lossy()
                    .to_string(),
            )
    }));

    let (_, rel_args, rel_out) = reloader.resolve_spec_for_target(
        &release_spec,
        &app_wt,
        FixHereScope::App,
        true,
        Some(&ov),
    );
    assert_eq!(rel_out, hot_target.join("release/libdemo_ui.so"));
    assert!(
        rel_args
            .windows(2)
            .any(|w| { w[0] == "--target-dir" && w[1] == hot_target.to_string_lossy() })
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn fix_here_controller_defaults_use_worktree_from_capabilities_and_config() {
    // 1. Transport with worktrees=true -> defaults to true.
    let host = FakeHost::new(false);
    let (mut harness, fix_here) = open_with_host(&host);
    assert!(
        fix_here.read(harness.app()).use_worktree(),
        "use_worktree should default to true when capabilities.worktrees is true"
    );

    // Explicit opt-out via set_use_worktree(false).
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.set_use_worktree(false, cx);
    });
    assert!(!fix_here.read(harness.app()).use_worktree());

    // 2. Config override `.default_use_worktree(false)` -> false even when worktrees=true.
    let cfg_off = FixHereConfig::for_t3_code("Demo", "/tmp/demo-repo")
        .vendored_gedk(None)
        .default_use_worktree(false)
        .transport(host.clone());
    let (harness_off, ctrl_off) = open(cfg_off);
    assert!(!ctrl_off.read(harness_off.app()).use_worktree());

    // 3. Transport without worktrees capability (`ReplyTransport`) -> false by default.
    let reply_cfg = FixHereConfig::for_t3_code("Demo", "/tmp/demo-repo")
        .vendored_gedk(None)
        .transport(Arc::new(ReplyTransport::new()));
    let (harness_reply, ctrl_reply) = open(reply_cfg);
    assert!(!ctrl_reply.read(harness_reply.app()).use_worktree());
}

#[test]
fn fix_here_refuses_sending_external_dependency_error_to_agent_and_hides_button() {
    let host = FakeHost::new(true);
    let ext_file = PathBuf::from("/external/godot-platform-rs/crates/gedk/src/view.rs");
    let reloader = ScriptedReloader::new(
        FixHereApplyPlan::HotReload {
            summary: "Rebuilding UI module…".to_string(),
        },
        FixHereReloadPrepared::Failed {
            message: "error[E0425]: cannot find value `broken_ok`".to_string(),
            diagnostics: Some("error in external gedk crate".to_string()),
            origin: BuildErrorOrigin::ExternalDependency {
                crate_root: Some(PathBuf::from(
                    "/external/godot-platform-rs/crates/gedk",
                )),
                sample_file: ext_file.clone(),
            },
        },
    );

    let cfg = FixHereConfig::for_t3_code("Demo App", PathBuf::from("."))
        .vendored_gedk(None)
        .default_use_worktree(false)
        .transport(host.clone())
        .reloader(Arc::clone(&reloader) as Arc<dyn FixHereReloader>);
    let (mut harness, fix_here) = open(cfg);

    start_thread(&mut harness, &fix_here, "Adjust header spacing");
    host.thread("t-1", |t| {
        t.status = "completed".to_string();
        t.messages.push(FixHereMessage::agent("Adjusted spacing."));
    });
    pump_until(
        &mut harness,
        "external dependency reload failure appears",
        |h| {
            matches!(
                fix_here.read(h.app()).reload_state(),
                FixHereReloadState::Failed {
                    origin: BuildErrorOrigin::ExternalDependency { .. },
                    ..
                }
            )
        },
    );

    harness.assert_has_text("Reload blocked by an external dependency");
    harness.assert_has_text(&ext_file.display().to_string());
    assert!(
        harness.find_by_name("Ask Agent to Fix").is_none(),
        "external dependency error must NOT show 'Ask Agent to Fix'"
    );
    assert!(harness.find_by_name("Retry Reload").is_some());
    assert!(harness.find_by_name("Dismiss").is_some());

    // Even direct programmatic invocation of send_reload_error_to_agent must refuse to send.
    let sends_before = host.with(|s| s.sends.len());
    let mut dummy_win = Window::new(
        gedk_platform::WindowId::PRIMARY,
        Size::new(px(960.0), px(900.0)),
        1.0,
    );
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.send_reload_error_to_agent(&mut dummy_win, cx);
    });
    harness.app_mut().drain_foreground_tasks();
    assert_eq!(
        host.with(|s| s.sends.len()),
        sends_before,
        "external dependency error must never be sent to the agent thread"
    );
    assert!(
        fix_here
            .read(harness.app())
            .notice
            .as_deref()
            .is_some_and(|n| n.contains("outside this thread's checkout")),
        "expected explanatory notice when refusing external dependency error"
    );

    // Unknown origin still allows sending and shows Ask Agent to Fix / Retry / Dismiss.
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.report_reload_failure("linker failed: undefined symbol `foo`", None, cx);
    });
    harness.draw();
    assert!(harness.find_by_name("Ask Agent to Fix").is_some());
    assert!(harness.find_by_name("Retry").is_some());
    assert!(harness.find_by_name("Dismiss").is_some());
    assert!(harness.click_by_name("Ask Agent to Fix"));
    pump_until(&mut harness, "unknown-origin error sent to agent", |_| {
        host.thread("t-1", |t| {
            t.messages
                .iter()
                .any(|m| m.text.contains("undefined symbol"))
        })
    });
}

#[test]
fn worktree_baseline_isolates_primary_checkout_dirty_files_and_detects_worktree_edits() {
    let tmp = std::env::temp_dir().join(format!("gedk-wt-baseline-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let primary = tmp.join("primary");
    let wt_dir = tmp.join("wt");
    fs::create_dir_all(primary.join("app/src/ui")).unwrap();

    let git = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    git(&primary, &["init"]);
    fs::write(primary.join("app/src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(
        primary.join("app/src/ui/panel.rs"),
        "pub const V: u32 = 1;\n",
    )
    .unwrap();
    git(&primary, &["add", "."]);
    git(&primary, &["commit", "-m", "init"]);

    // Create a clean git worktree at HEAD (simulating T3 Code's worktree).
    git(
        &primary,
        &[
            "worktree",
            "add",
            "-b",
            "fix/panel",
            wt_dir.to_string_lossy().as_ref(),
            "HEAD",
        ],
    );

    // Dirty a restart-triggering file ONLY in the primary checkout!
    fs::write(
        primary.join("app/src/main.rs"),
        "fn main() { /* unrelated primary edit */ }\n",
    )
    .unwrap();

    // Custom reloader that records the exact FixHereReloadContext passed to plan().
    struct RecordingReloader {
        seen_contexts: Mutex<Vec<FixHereReloadContext>>,
    }
    impl FixHereReloader for RecordingReloader {
        fn plan(&self, ctx: &FixHereReloadContext) -> FixHereApplyPlan {
            self.seen_contexts.lock().unwrap().push(ctx.clone());
            if ctx.changed_files.is_empty() {
                FixHereApplyPlan::NoChange
            } else if ctx
                .changed_files
                .iter()
                .all(|f| f.starts_with("app/src/ui/"))
            {
                FixHereApplyPlan::HotReload {
                    summary: "Rebuilding UI module…".to_string(),
                }
            } else {
                FixHereApplyPlan::RestartRequired {
                    reason: format!("Non-hot: {:?}", ctx.changed_files),
                }
            }
        }
        fn prepare(
            &self,
            _ctx: &FixHereReloadContext,
            plan: &FixHereApplyPlan,
        ) -> FixHereReloadPrepared {
            match plan {
                FixHereApplyPlan::HotReload { .. } => FixHereReloadPrepared::HotReady {
                    artifact_path: Some(PathBuf::from("/tmp/libwt-panel.so")),
                    summary: "Applied live".to_string(),
                },
                _ => FixHereReloadPrepared::NoChange,
            }
        }
    }

    let reloader = Arc::new(RecordingReloader {
        seen_contexts: Mutex::new(Vec::new()),
    });
    let host = FakeHost::new(true);
    let wt_for_edit = wt_dir.clone();

    let cfg = FixHereConfig::for_t3_code("Demo App", &primary)
        .vendored_gedk(None)
        .transport(host.clone())
        .reloader(Arc::clone(&reloader) as Arc<dyn FixHereReloader>);
    let (mut harness, fix_here) = open(cfg);
    assert!(fix_here.read(harness.app()).use_worktree());

    start_thread(&mut harness, &fix_here, "Update panel color");

    // Point the FakeHost thread's worktree_path at our real git worktree AND write an agent edit
    // inside the worktree before the thread completes.
    fs::write(
        wt_for_edit.join("app/src/ui/panel.rs"),
        "pub const V: u32 = 2; // agent edit\n",
    )
    .unwrap();
    host.thread("t-1", |t| {
        t.worktree_path = Some(wt_dir.clone());
        t.status = "completed".to_string();
        t.messages.push(FixHereMessage::agent("Updated panel."));
    });

    pump_until(&mut harness, "worktree hot reload prepares", |h| {
        fix_here.read(h.app()).has_pending_hot_reload()
    });
    assert!(
        matches!(
            fix_here.read(harness.app()).reload_state(),
            FixHereReloadState::Reloaded { .. }
        ),
        "expected Reloaded state after draw; got {:?}",
        fix_here.read(harness.app()).reload_state()
    );
    assert!(
        !fix_here
            .read(harness.app())
            .workspace_baseline
            .as_ref()
            .is_some_and(|b| b.dirty_stamps.contains_key("app/src/main.rs")),
        "primary checkout's dirty app/src/main.rs must not appear in worktree workspace_baseline"
    );

    let seen = reloader.seen_contexts.lock().unwrap();
    assert!(
        !seen.is_empty(),
        "expected reloader.plan to be called for the worktree edit"
    );
    assert_eq!(seen[0].target_dir, wt_dir);
    assert_eq!(
        seen[0].changed_files,
        vec!["app/src/ui/panel.rs".to_string()],
        "primary checkout's dirty app/src/main.rs must NOT bleed into the worktree baseline, and wt edit must be detected"
    );

    let _ = fs::remove_dir_all(&tmp);
}
