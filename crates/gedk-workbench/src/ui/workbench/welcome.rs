//! Local, replayable setup. Sample boards never touch the user's canvas or draft.
use super::*;
use gedk::AgentConnection;

const SEEN: &str = "welcome-complete";
const BODY: Ty = Ty::sans_ui(15., 1.5);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Connect,
    Design,
    Canvas,
}

pub(super) struct Welcome {
    page: Page,
    connection: Entity<FixHereController>,
    _updates: gedk::Subscription,
    design: usize,
    boards: [chat::Board; 2],
    zoomed: bool,
}

impl Workbench {
    pub(in crate::ui) fn show_first_run(&mut self, cx: &mut Context<Self>) {
        if self.projects.store.records.is_empty()
            && self.canvas.frames.is_empty()
            && self.canvas.removed.is_empty()
            && !self.cfg.data_dir.join(SEEN).exists()
        {
            self.show_welcome(cx);
        }
    }

    pub(super) fn show_welcome(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        if let Some(sections) = &mut self.sections {
            sections.hide_all();
        }
        // Share the transport, but keep setup out of the list of conversations.
        let config = FixHereConfig::for_t3_code("Workbench", &self.cfg.data_dir)
            .default_use_worktree(false)
            .transport(Arc::clone(&self.agents.transport));
        let connection = cx.new_entity(|cx| FixHereController::new(config, cx));
        let id = cx.weak_entity().entity_id();
        let updates = cx
            .app_mut()
            .observe(&connection, move |_, app| app.notify(id));
        connection.update(cx, |c, cx| c.refresh_capabilities(cx));
        self.welcome = Some(Welcome {
            page: Page::Connect,
            connection,
            _updates: updates,
            design: 0,
            boards: Welcome::examples(0),
            zoomed: false,
        });
        cx.notify();
    }

    pub(in crate::ui) fn cancel_welcome(&mut self, cx: &mut Context<Self>) {
        if let Some(welcome) = self.welcome.take() {
            welcome.connection.update(cx, |c, cx| c.cancel_connect(cx));
        }
    }

    fn finish_welcome(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let connected = self
            .welcome
            .as_ref()
            .is_some_and(|w| w.connection.read(cx).connection() == AgentConnection::Connected);
        self.cancel_welcome(cx);
        if connected {
            for controller in self.agents.controllers.values() {
                if controller.read(cx).connection() != AgentConnection::Connected {
                    controller.update(cx, |c, cx| c.refresh_capabilities(cx));
                }
            }
        }
        let dir = &self.cfg.data_dir;
        if let Err(err) =
            std::fs::create_dir_all(dir).and_then(|_| std::fs::write(dir.join(SEEN), b"1\n"))
        {
            self.flash(format!("Could not save tutorial preference: {err}"));
        }
        if self.chat.open && matches!(self.chat.step, chat::Step::Thread(_) | chat::Step::Brief) {
            self.focus_chat(window, cx);
        } else {
            self.focus.focus(window, cx.app_mut());
        }
        cx.notify();
    }

    fn tour_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(w) = &mut self.welcome {
            if w.page == Page::Connect {
                w.connection.update(cx, |c, cx| c.cancel_connect(cx));
            }
            w.page = page;
            w.zoomed = false;
            self.focus.focus(window, cx.app_mut());
            cx.notify();
        }
    }
}

impl Welcome {
    fn examples(design: usize) -> [chat::Board; 2] {
        [
            chat::Board::example(design, 0),
            chat::Board::example(design, 1),
        ]
    }

    fn connection_controls(&self, p: DeskPalette, cx: &mut Context<Workbench>) -> Div {
        use chat_view::action;
        let c = self.connection.read(cx);
        let status = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .w_full()
            .a11y_live(true);
        if c.capabilities().is_none() {
            return status.child(css::line(LABEL, p.ink_dim, "Checking T3 Code…"));
        }
        if c.is_connecting() {
            let url = c.connect_url().map(str::to_owned);
            let ctrl = self.connection.clone();
            let mut buttons = div().flex().gap(px(6.));
            if let Some(page) = url {
                buttons = buttons.child(action(
                    "welcome-reopen",
                    "Reopen approval",
                    false,
                    true,
                    p,
                    move |_, _, app| app.open_url(&page),
                ));
            }
            return status
                .child(css::text(
                    BODY,
                    p.accent,
                    if c.connect_url().is_some() {
                        "Waiting for approval in your browser…"
                    } else {
                        "Requesting approval from T3 Code…"
                    },
                ))
                .child(buttons.child(action(
                    "welcome-cancel",
                    "Cancel",
                    false,
                    true,
                    p,
                    move |_, _, app| ctrl.update(app, |c, cx| c.cancel_connect(cx)),
                )));
        }
        match c.connection() {
            AgentConnection::NotNeeded => status.child(css::text(
                BODY,
                p.ink_dim,
                "This session works without a T3 Code connection.",
            )),
            AgentConnection::Connected => status
                .child(css::line(BODY.bold(), p.ok, "Connected to T3 Code"))
                .child(css::text(
                    BODY,
                    p.ink_dim,
                    "You can now answer questions and follow agent activity in Chat details.",
                )),
            AgentConnection::Disconnected => {
                let ctrl = self.connection.clone();
                let mut status = status.child(css::text(BODY, p.ink_dim,
                    "Open T3 Code, then approve access in your browser. Workbench saves the connection on this device."));
                if let Some(error) = c.notice() {
                    status = status.child(css::text(Ty::sans_ui(13., 1.4), p.error, error));
                }
                status.child(div().flex().child(action(
                    "welcome-connect",
                    if c.notice().is_some() {
                        "Try again"
                    } else {
                        "Connect T3 Code"
                    },
                    true,
                    true,
                    p,
                    move |_, _, app| ctrl.update(app, |c, cx| c.connect_transport(cx)),
                )))
            }
        }
    }

    fn lesson(&self, p: DeskPalette, cx: &mut Context<Workbench>) -> Div {
        use chat_view::action;
        let (title, intro) = match self.page {
            Page::Connect => ("Welcome to Workbench", "Build an app with T3 Code in Chat, or import a local project to explore it on the canvas."),
            Page::Design => ("From brief to app", "In Chat, choose a panel layout and a design system. Try switching the style of this example."),
            Page::Canvas => ("Find your way around", "Each app has a frame. Try the canvas shortcuts here. Press 2 to fit the selection and 0 to see all frames."),
        };
        let column = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(css::text(Ty::sans_ui(26., 1.2).bold(), p.ink, title))
            .child(css::text(BODY, p.ink_dim, intro));
        match self.page {
            Page::Connect => column.child(self.connection_controls(p, cx)),
            Page::Design => {
                let mut choices = div().flex().flex_col().gap(px(6.));
                for (i, id) in [(0, "welcome-heritage"), (3, "welcome-portable")] {
                    choices = choices.child(action(id, chat_view::DESIGNS[i].name,
                        self.design == i, true, p, cx.listener(move |wb, _, _, cx| {
                            if let Some(w) = &mut wb.welcome {
                                w.design = i;
                                w.boards = Self::examples(i);
                                cx.notify();
                            }
                        })).a11y_selected(self.design == i));
                }
                column.child(choices).child(css::text(BODY, p.ink_dim,
                    "Describe how your app should work. Review the brief, then select Build app to send it to T3 Code."))
            }
            Page::Canvas => column.child(div().flex().gap(px(8.))
                .child(action("welcome-fit", "0   Fit all", !self.zoomed, true, p, cx.listener(|wb, _, _, cx| {
                    if let Some(w) = &mut wb.welcome { w.zoomed = false; cx.notify(); }
                })))
                .child(action("welcome-zoom", "2   Fit selection", self.zoomed, true, p, cx.listener(|wb, _, _, cx| {
                    if let Some(w) = &mut wb.welcome { w.zoomed = true; cx.notify(); }
                }))))
                .child(css::text(BODY, p.ink_dim, "Select a frame and open Tools to inspect it or read build errors. Use Apps to find a project again.")),
        }
    }

    pub(super) fn render(
        &self,
        wb: &Workbench,
        p: DeskPalette,
        window: &Window,
        cx: &mut Context<Workbench>,
    ) -> Div {
        use chat_view::action;
        let viewport = window.viewport_size();
        let width = (viewport.width.0 - 32.).clamp(260., 900.);
        let stacked = width < 660.;
        let image_width = if stacked {
            width - 32.
        } else {
            width * 0.5 - 24.
        };
        let height = (viewport.height.0 - 24.).clamp(210., 490.);
        let image_height = if stacked {
            (height - 350.).clamp(96., 160.)
        } else {
            320.
        };
        let show_sample = !stacked || self.page != Page::Connect;
        let all = self.page == Page::Canvas && !self.zoomed;
        let mut sample = div()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .w(px(image_width))
            .flex_shrink_0();
        if all {
            for (i, board) in self.boards.iter().enumerate() {
                sample =
                    sample.child(board.fitted((image_width - 10.) * 0.5, image_height, i == 0, p));
            }
        } else {
            sample = sample.child(self.boards[0].fitted(image_width, image_height, self.zoomed, p));
        }
        let connection = self.connection.read(cx);
        let (step, next) = match self.page {
            Page::Connect if connection.is_connecting() => {
                ("01 / 03    SETUP", "Cancel & take tour")
            }
            Page::Connect => ("01 / 03    SETUP", "Take the tour"),
            Page::Design => ("02 / 03    CHAT", "Explore canvas"),
            Page::Canvas => ("03 / 03    CANVAS", "Open Workbench"),
        };
        let mut footer = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .w_full()
            .flex_shrink_0();
        if self.page != Page::Connect {
            footer = footer.child(action(
                "welcome-back",
                "Back",
                false,
                true,
                p,
                cx.listener(|wb, _, window, cx| {
                    let prev = if wb.welcome.as_ref().is_some_and(|w| w.page == Page::Canvas) {
                        Page::Design
                    } else {
                        Page::Connect
                    };
                    wb.tour_page(prev, window, cx);
                }),
            ));
        }
        if width >= 620. {
            footer = footer.child(css::line(
                Ty::sans_ui(13., 1.35),
                p.ink_dim,
                "Revisit anytime in Actions → Welcome & T3 Code",
            ));
        }
        let ready = connection.connection() != AgentConnection::Disconnected;
        footer = footer.child(div().flex_1()).child(action(
            "welcome-next",
            next,
            self.page != Page::Connect || ready,
            true,
            p,
            cx.listener(
                |wb, _, window, cx| match wb.welcome.as_ref().map(|w| w.page) {
                    Some(Page::Connect) => wb.tour_page(Page::Design, window, cx),
                    Some(Page::Design) => wb.tour_page(Page::Canvas, window, cx),
                    Some(Page::Canvas) => wb.finish_welcome(window, cx),
                    None => {}
                },
            ),
        ));
        let dots = crate::ui::adw::alpha(p.ink_muted, 0.28);
        div()
            .id("workbench-welcome-screen")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&wb.focus)
            .items_center()
            .justify_center()
            .bg(p.ground)
            .text_color(p.ink)
            .capture_key_down(cx.listener(|wb, ev: &KeyDownEvent, window, cx| {
                if !ev.keystroke.modifiers.is_empty() {
                    return;
                }
                match ev.keystroke.key.as_str() {
                    "escape" if !ev.is_held => wb.finish_welcome(window, cx),
                    "0" | "2" => {
                        if let Some(w) = &mut wb.welcome {
                            if w.page != Page::Canvas {
                                return;
                            }
                            w.zoomed = ev.keystroke.key == "2";
                            cx.notify();
                        }
                    }
                    _ => return,
                }
                window.stop_propagation();
            }))
            .child(
                canvas(move |bounds, win, _| {
                    preview::paint_dots(win, bounds, canvas::Camera::default(), dots)
                })
                .absolute()
                .inset_0()
                .size_full(),
            )
            .child(
                div()
                    .w(px(width))
                    .h(px(height))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .w_full()
                            .flex_shrink_0()
                            .child(css::line(LABEL.bold(), p.accent, step).a11y_live(true))
                            .child(action(
                                "welcome-skip",
                                if self.page == Page::Connect
                                    && connection.connection() == AgentConnection::Connected
                                {
                                    "Open Workbench"
                                } else {
                                    "Skip tutorial"
                                },
                                false,
                                true,
                                p,
                                cx.listener(|wb, _, window, cx| wb.finish_welcome(window, cx)),
                            )),
                    )
                    .child(
                        div()
                            .id(format!("welcome-lesson-{step}"))
                            .w_full()
                            .flex_1()
                            .min_h(px(0.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .w_full()
                                    .min_h(px(height - 92.))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(if stacked { 8. } else { 24. }))
                                    .when(stacked, |d| d.flex_col())
                                    .when(show_sample, |d| d.child(sample))
                                    .child(
                                        div()
                                            .w(px(if stacked { width - 8. } else { width * 0.5 }))
                                            .bg(p.rail)
                                            .rounded(px(10.))
                                            .border_1()
                                            .border_color(p.border)
                                            .p(px(if stacked { 14. } else { 22. }))
                                            .child(self.lesson(p, cx)),
                                    ),
                            ),
                    )
                    .child(footer),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open;
    use super::*;
    use gedk::{
        fix_here::{AgentCapabilities, AgentStartRequest, AgentStartResponse, AgentThreadSnapshot},
        platform::Modifiers,
        testing::TestApp,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

    #[derive(Default)]
    struct Host {
        attempts: AtomicUsize,
        cancelled: AtomicBool,
        approve: AtomicBool,
        connected: AtomicBool,
    }

    impl AgentTransport for Host {
        fn name(&self) -> &str {
            "Test host"
        }
        fn capabilities(&self) -> AgentCapabilities {
            AgentCapabilities {
                connection: if self.connected.load(SeqCst) {
                    AgentConnection::Connected
                } else {
                    AgentConnection::Disconnected
                },
                ..Default::default()
            }
        }
        fn begin_connect(&self) -> Result<String, String> {
            self.cancelled.store(false, SeqCst);
            if self.attempts.fetch_add(1, SeqCst) == 0 {
                return Err("Start T3 Code first.".into());
            }
            Ok("https://host.test/approve".into())
        }
        fn finish_connect(&self) -> Result<(), String> {
            for _ in 0..1500 {
                if self.cancelled.load(SeqCst) {
                    return Err("Cancelled".into());
                }
                if self.approve.load(SeqCst) {
                    self.connected.store(true, SeqCst);
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Err("Timed out".into())
        }
        fn cancel_connect(&self) {
            self.cancelled.store(true, SeqCst);
        }
        fn start_thread(&self, _: &AgentStartRequest) -> Result<AgentStartResponse, String> {
            Err("Host offline".into())
        }
        fn send_message(&self, _: &str, _: &str) -> Result<Option<String>, String> {
            unreachable!()
        }
        fn poll_thread(&self, _: &str) -> Result<AgentThreadSnapshot, String> {
            unreachable!()
        }
    }

    fn wait_for(win: &mut TestApp<Workbench>, label: &str) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while win.find_by_name_contains(label).is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            win.draw();
        }
        assert!(
            win.find_by_name_contains(label).is_some(),
            "{label} missing from {:?}",
            win.text_content()
        );
    }

    #[test]
    fn setup_is_optional_replayable_and_isolated_from_the_canvas() {
        let (mut win, data) = open("welcome");
        let host = Arc::new(Host::default());
        win.update_root(|wb, cx| {
            wb.agents.transport = host.clone();
            wb.show_first_run(cx);
        });
        wait_for(&mut win, "Connect T3 Code");
        assert_eq!(host.attempts.load(SeqCst), 0);
        assert!(win.click_by_name("Take the tour"));
        assert!(win.click_by_name("Scandinavian Portable"));
        assert!(win.click_by_name("Explore canvas"));
        win.press_key("2", Modifiers::empty());
        assert!(win.read_root().welcome.as_ref().unwrap().zoomed);
        win.press_key("0", Modifiers::empty());
        assert!(!win.read_root().welcome.as_ref().unwrap().zoomed);
        assert!(win.click_by_name("Back"));
        assert!(win.click_by_name("Explore canvas"));
        assert!(win.click_by_name("Open Workbench"));
        win.update_root(Workbench::show_first_run);
        win.assert_has_text("Choose a panel layout");
        assert!(win.read_root().canvas.frames.is_empty());
        assert!(win.read_root().agents.controllers.is_empty());
        assert_eq!(win.read_root().chat.design, 0);
        assert!(win.click_by_name("Actions"));
        assert!(win.click_by_name("Welcome & T3 Code"));
        win.press_key("escape", Modifiers::empty());
        assert!(win.read_root().welcome.is_none());
        assert_eq!(host.attempts.load(SeqCst), 0);
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn setup_handles_unavailable_host_cancellation_retry_and_approval() {
        let (mut win, data) = open("approval");
        let host = Arc::new(Host::default());
        win.update_root(|wb, cx| {
            wb.agents.transport = host.clone();
            wb.show_first_run(cx);
        });
        wait_for(&mut win, "Connect T3 Code");
        assert!(win.click_by_name("Connect T3 Code"));
        wait_for(&mut win, "Try again");
        win.assert_has_text("Start T3 Code first.");
        assert!(win.click_by_name("Try again"));
        wait_for(&mut win, "Reopen approval");
        assert!(win.click_by_name("Cancel"));
        wait_for(&mut win, "Try again");
        assert!(host.cancelled.load(SeqCst));
        assert!(win.click_by_name("Try again"));
        wait_for(&mut win, "Reopen approval");
        host.approve.store(true, SeqCst);
        wait_for(&mut win, "Connected to T3 Code");
        assert!(win.click_by_name("Open Workbench"));
        assert!(host.connected.load(SeqCst));
        assert!(win.read_root().agents.controllers.is_empty());
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn leaving_setup_before_the_url_arrives_does_not_launch_a_browser() {
        let (mut win, data) = open("early-cancel");
        let host = Arc::new(Host::default());
        host.attempts.store(1, SeqCst);
        win.update_root(|wb, cx| {
            wb.agents.transport = host;
            wb.show_first_run(cx);
        });
        wait_for(&mut win, "Connect T3 Code");
        let controller = win.read_root().welcome.as_ref().unwrap().connection.clone();
        win.update_root(|wb, cx| {
            controller.update(cx, |c, cx| c.connect_transport(cx));
            wb.cancel_welcome(cx);
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        while controller.read(win.app()).is_connecting() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            win.draw();
        }
        assert!(!controller.read(win.app()).is_connecting());
        assert!(win.opened_urls().is_empty());
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn an_unsent_brief_survives_visiting_setup() {
        let (mut win, data) = open("brief-recovery");
        let ws = data.join("ok-modules");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        win.update_root(|wb, _| wb.agents.transport = Arc::new(Host::default()));
        win.force_draw();
        for button in [
            "Panel layout",
            "Desktop app",
            "Choose design",
            "Write brief",
        ] {
            assert!(win.click_by_name(button), "{button}");
        }
        win.type_text("Build a tuner");
        assert!(win.click_by_name("Review"));
        assert!(win.click_by_name("Build app"));
        assert!(win.find_by_name("Stop").is_none());
        wait_for(&mut win, "Brief not sent");
        win.update_root(|wb, cx| {
            wb.poll_ghost(Instant::now(), cx);
            cx.notify();
        });
        assert!(win.click_by_name("T3 Code setup"));
        assert!(win.click_by_name("Skip tutorial"));
        assert!(!win.find_by_name("Send").unwrap().disabled);
        let chat::Step::Thread(c) = &win.read_root().chat.step else {
            panic!()
        };
        assert_eq!(
            c.read(win.app()).composer().read(win.app()).text(),
            "Build a tuner"
        );
        win.update_root(|wb, _| wb.shutdown());
        let _ = std::fs::remove_dir_all(data);
    }
}
