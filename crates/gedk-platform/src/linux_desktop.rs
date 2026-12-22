//! Linux status monitoring is independent of optional portal desktop helpers.

// Desktop portals belong to the display backends; status monitoring belongs to accessibility.
#[cfg(any(feature = "wayland", feature = "x11"))]
pub(crate) mod portal {
    use crate::{
        AccessibilityPreferences, Appearance, EventWaker, PlatformError, PlatformEvent, Result,
    };
    use futures_lite::{StreamExt, future};
    use std::collections::HashMap;
    use std::sync::{Arc, Condvar, Mutex, mpsc};
    use std::time::{Duration, Instant};
    use zbus::{
        MatchRule, MessageStream, Proxy,
        message::Type,
        zvariant::{OwnedObjectPath, OwnedValue, Value},
    };

    const PORTAL: &str = "org.freedesktop.portal.Desktop";
    const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
    const APPEARANCE: &str = "org.freedesktop.appearance";

    struct State {
        appearance: Appearance,
        accent: [f32; 4],
        preferences: AccessibilityPreferences,
        kept_on: bool,
        events: Vec<PlatformEvent>,
        initial_done: bool,
    }
    enum Command {
        Open(String, mpsc::Sender<Result<()>>),
        KeepOn(bool, mpsc::Sender<Result<()>>),
    }
    pub(crate) struct Desktop {
        state: Arc<(Mutex<State>, Condvar)>,
        commands: async_channel::Sender<Command>,
        stop: async_channel::Sender<()>,
        worker: Option<std::thread::JoinHandle<()>>,
    }
    impl Desktop {
        pub fn new(wake: EventWaker) -> Self {
            let state = Arc::new((
                Mutex::new(State {
                    appearance: Appearance::Unknown,
                    accent: [0.; 4],
                    preferences: AccessibilityPreferences::default(),
                    kept_on: false,
                    events: Vec::new(),
                    initial_done: false,
                }),
                Condvar::new(),
            ));
            let (commands, receiver) = async_channel::unbounded();
            let (stop, stopped) = async_channel::bounded(1);
            let shared = Arc::clone(&state);
            let worker = std::thread::spawn(move || {
                async_io::block_on(future::or(
                    async {
                        let _ = run(Arc::clone(&shared), wake, receiver).await;
                    },
                    async {
                        let _ = stopped.recv().await;
                    },
                ));
                mark_initial_done(&shared);
            });
            Self {
                state,
                commands,
                stop,
                worker: Some(worker),
            }
        }
        fn wait_initial(&self) -> std::sync::MutexGuard<'_, State> {
            let (lock, cv) = &*self.state;
            let mut guard = lock.lock().unwrap();
            if !guard.initial_done {
                let deadline = Instant::now() + Duration::from_millis(500);
                while !guard.initial_done {
                    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    let (next, res) = cv.wait_timeout(guard, remaining).unwrap();
                    guard = next;
                    if res.timed_out() {
                        break;
                    }
                }
            }
            guard
        }
        pub fn appearance(&self) -> Appearance {
            self.wait_initial().appearance
        }
        pub fn accent(&self) -> [f32; 4] {
            self.wait_initial().accent
        }
        pub fn preferences(&self) -> AccessibilityPreferences {
            self.wait_initial().preferences
        }
        pub fn kept_on(&self) -> bool {
            self.state.0.lock().unwrap().kept_on
        }
        pub fn take_events(&self) -> Vec<PlatformEvent> {
            std::mem::take(&mut self.state.0.lock().unwrap().events)
        }
        fn request(&self, command: impl FnOnce(mpsc::Sender<Result<()>>) -> Command) -> Result<()> {
            let (reply, result) = mpsc::channel();
            self.commands
                .try_send(command(reply))
                .map_err(|e| error(e.to_string()))?;
            result
                .recv_timeout(Duration::from_secs(3))
                .map_err(|e| error(e.to_string()))?
        }
        pub fn open_uri(&self, uri: &str) -> Result<()> {
            if uri.is_empty() {
                return Err(PlatformError::InvalidArgument("empty URI".into()));
            }
            if std::path::Path::new("/.flatpak-info").exists() || std::env::var_os("SNAP").is_some()
            {
                return self.open_portal_uri(uri);
            }
            // Preserve the desktop launcher contract, including prompt return and reaping.
            // Sandboxed processes instead use the portal so the host opens the URI.
            let mut child = std::process::Command::new("xdg-open")
                .arg(uri)
                .spawn()
                .map_err(|e| error(e.to_string()))?;
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(())
        }
        pub fn open_portal_uri(&self, uri: &str) -> Result<()> {
            if uri.is_empty() {
                return Err(PlatformError::InvalidArgument("empty URI".into()));
            }
            self.request(|reply| Command::Open(uri.into(), reply))
        }
        pub fn keep_on(&self, enabled: bool) -> Result<()> {
            self.request(|reply| Command::KeepOn(enabled, reply))
        }
    }
    impl Drop for Desktop {
        fn drop(&mut self) {
            let _ = self.stop.try_send(());
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }
    fn error(message: String) -> PlatformError {
        PlatformError::BackendUnavailable(format!("desktop service: {message}"))
    }
    fn mark_initial_done(state: &(Mutex<State>, Condvar)) {
        let mut guard = state.0.lock().unwrap();
        if !guard.initial_done {
            guard.initial_done = true;
            state.1.notify_all();
        }
    }
    fn unwrap_u32(value: &OwnedValue) -> Option<u32> {
        let mut value = &**value;
        while let Value::Value(inner) = value {
            value = inner;
        }
        u32::try_from(value).ok()
    }
    fn scheme(value: &OwnedValue) -> Appearance {
        match unwrap_u32(value) {
            Some(1) => Appearance::Dark,
            Some(2) => Appearance::Light,
            _ => Appearance::Unknown,
        }
    }
    fn update_setting(
        state: &(Mutex<State>, Condvar),
        wake: &EventWaker,
        key: &str,
        value: &OwnedValue,
        emit_event: bool,
    ) {
        let changed = {
            let mut state = state.0.lock().unwrap();
            let mut appearance_or_accent_changed = false;
            match key {
                "color-scheme" => {
                    let value = scheme(value);
                    appearance_or_accent_changed = state.appearance != value;
                    state.appearance = value;
                }
                "accent-color" => {
                    let mut value = &**value;
                    while let Value::Value(inner) = value {
                        value = inner;
                    }
                    if let Ok((r, g, b)) = <(f64, f64, f64)>::try_from(value.clone()) {
                        let accent = [r as f32, g as f32, b as f32, 1.];
                        appearance_or_accent_changed = state.accent != accent;
                        state.accent = accent;
                    }
                }
                "contrast" => {
                    state.preferences.high_contrast = match unwrap_u32(value) {
                        Some(0) => Some(false),
                        Some(1) => Some(true),
                        _ => None,
                    };
                }
                "reduced-motion" => {
                    state.preferences.reduce_motion = match unwrap_u32(value) {
                        Some(0) => Some(false),
                        Some(1) => Some(true),
                        _ => None,
                    };
                }
                _ => {}
            }
            if emit_event && appearance_or_accent_changed {
                let appearance = state.appearance;
                state
                    .events
                    .push(PlatformEvent::AppearanceChanged { appearance });
            }
            emit_event && appearance_or_accent_changed
        };
        if changed {
            wake.wake();
        }
    }
    async fn run(
        state: Arc<(Mutex<State>, Condvar)>,
        wake: EventWaker,
        commands: async_channel::Receiver<Command>,
    ) -> zbus::Result<()> {
        let connection = zbus::connection::Builder::session()?
            .method_timeout(Duration::from_secs(1))
            .build()
            .await?;
        let settings = Proxy::new(
            &connection,
            PORTAL,
            PORTAL_PATH,
            "org.freedesktop.portal.Settings",
        )
        .await?;
        // Sender, path, interface and member are matched by the bus, then namespace by us.
        let portal_rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(PORTAL)?
            .path(PORTAL_PATH)?
            .interface("org.freedesktop.portal.Settings")?
            .member("SettingChanged")?
            .build();
        let mut portal = MessageStream::for_match_rule(portal_rule, &connection, Some(32)).await?;
        for key in ["color-scheme", "accent-color", "contrast", "reduced-motion"] {
            if let Ok(value) = settings
                .call::<_, _, OwnedValue>("Read", &(APPEARANCE, key))
                .await
            {
                update_setting(&state, &wake, key, &value, false);
            }
        }
        mark_initial_done(&state);
        let mut inhibitor: Option<OwnedObjectPath> = None;
        loop {
            enum Work {
                Portal(Option<zbus::Result<zbus::Message>>),
                Command(std::result::Result<Command, async_channel::RecvError>),
            }
            let work = future::or(async { Work::Portal(portal.next().await) }, async {
                Work::Command(commands.recv().await)
            })
            .await;
            match work {
                Work::Portal(Some(Ok(message))) => {
                    if let Ok((namespace, key, value)) =
                        message.body().deserialize::<(String, String, OwnedValue)>()
                        && namespace == APPEARANCE
                    {
                        update_setting(&state, &wake, &key, &value, true);
                    }
                }
                Work::Command(Ok(Command::Open(uri, reply))) => {
                    let result: zbus::Result<()> = async {
                        let proxy = Proxy::new(
                            &connection,
                            PORTAL,
                            PORTAL_PATH,
                            "org.freedesktop.portal.OpenURI",
                        )
                        .await?;
                        let options: HashMap<&str, Value<'_>> = HashMap::new();
                        proxy
                            .call::<_, _, OwnedObjectPath>("OpenURI", &("", uri, options))
                            .await
                            .map(|_| ())
                    }
                    .await;
                    let _ = reply.send(result.map_err(|e| error(e.to_string())));
                }
                Work::Command(Ok(Command::KeepOn(enabled, reply))) => {
                    let result: zbus::Result<()> = async {
                        if enabled && inhibitor.is_none() {
                            let proxy = Proxy::new(
                                &connection,
                                PORTAL,
                                PORTAL_PATH,
                                "org.freedesktop.portal.Inhibit",
                            )
                            .await?;
                            let options = HashMap::from([(
                                "reason",
                                Value::from("Application requested screen keep-on"),
                            )]);
                            let path = proxy
                                .call::<_, _, OwnedObjectPath>("Inhibit", &("", 8u32, options))
                                .await?;
                            inhibitor = Some(path);
                        } else if !enabled && let Some(path) = inhibitor.as_ref() {
                            let proxy = Proxy::new(
                                &connection,
                                PORTAL,
                                path.as_str(),
                                "org.freedesktop.portal.Request",
                            )
                            .await?;
                            proxy.call::<_, _, ()>("Close", &()).await?;
                            inhibitor = None;
                        }
                        Ok(())
                    }
                    .await;
                    if result.is_ok() {
                        state.0.lock().unwrap().kept_on = enabled;
                    }
                    let _ = reply.send(result.map_err(|e| error(e.to_string())));
                }
                Work::Portal(None) | Work::Command(Err(_)) => {
                    break;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(feature = "accessibility")]
mod status {
    use crate::EventWaker;
    use futures_lite::{StreamExt, future};
    use std::collections::HashMap;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::Duration;
    use zbus::{Connection, MatchRule, MessageStream, Proxy, message::Type, zvariant::OwnedValue};

    pub(crate) struct StatusMonitor {
        active: Arc<AtomicBool>,
        stop: async_channel::Sender<()>,
        worker: Option<std::thread::JoinHandle<()>>,
    }
    impl StatusMonitor {
        pub fn new(wake: EventWaker) -> Self {
            let active = Arc::new(AtomicBool::new(false));
            let shared = Arc::clone(&active);
            let (stop, stopped) = async_channel::bounded(1);
            let worker = std::thread::spawn(move || {
                async_io::block_on(future::or(
                    async {
                        let _ = run(&shared, &wake).await;
                    },
                    async {
                        let _ = stopped.recv().await;
                    },
                ));
                if shared.swap(false, Ordering::AcqRel) {
                    wake.wake();
                }
            });
            Self {
                active,
                stop,
                worker: Some(worker),
            }
        }
        pub fn screen_reader(&self) -> bool {
            self.active.load(Ordering::Acquire)
        }
    }
    impl Drop for StatusMonitor {
        fn drop(&mut self) {
            let _ = self.stop.try_send(());
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }
    async fn read_status(connection: &Connection) -> bool {
        let Ok(proxy) = Proxy::new(
            connection,
            "org.a11y.Bus",
            "/org/a11y/bus",
            "org.a11y.Status",
        )
        .await
        else {
            return false;
        };
        let enabled = proxy
            .get_property::<bool>("IsEnabled")
            .await
            .unwrap_or(false);
        enabled
            && proxy
                .get_property::<bool>("ScreenReaderEnabled")
                .await
                .unwrap_or(true)
    }

    async fn run(active: &AtomicBool, wake: &EventWaker) -> zbus::Result<()> {
        let connection = zbus::connection::Builder::session()?
            .method_timeout(Duration::from_secs(1))
            .build()
            .await?;
        let status_rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender("org.a11y.Bus")?
            .path("/org/a11y/bus")?
            .interface("org.freedesktop.DBus.Properties")?
            .member("PropertiesChanged")?
            .build();
        let owner_rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender("org.freedesktop.DBus")?
            .path("/org/freedesktop/DBus")?
            .interface("org.freedesktop.DBus")?
            .member("NameOwnerChanged")?
            .build();
        let mut status = MessageStream::for_match_rule(status_rule, &connection, Some(32)).await?;
        let mut owners = MessageStream::for_match_rule(owner_rule, &connection, Some(32)).await?;
        let update = |value| {
            if active.swap(value, Ordering::AcqRel) != value {
                wake.wake();
            }
        };
        update(read_status(&connection).await);
        loop {
            enum Signal {
                Status(Option<zbus::Result<zbus::Message>>),
                Owner(Option<zbus::Result<zbus::Message>>),
            }
            match future::or(async { Signal::Status(status.next().await) }, async {
                Signal::Owner(owners.next().await)
            })
            .await
            {
                Signal::Status(Some(Ok(message))) => {
                    if let Ok((interface, _, _)) =
                        message
                            .body()
                            .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                        && interface == "org.a11y.Status"
                    {
                        update(read_status(&connection).await);
                    }
                }
                Signal::Owner(Some(Ok(message))) => {
                    if let Ok((name, _, owner)) =
                        message.body().deserialize::<(String, String, String)>()
                        && name == "org.a11y.Bus"
                    {
                        update(!owner.is_empty() && read_status(&connection).await);
                    }
                }
                Signal::Status(None) | Signal::Owner(None) => return Ok(()),
                _ => {}
            }
        }
    }
}
#[cfg(feature = "accessibility")]
pub(crate) use status::StatusMonitor;

#[cfg(all(test, feature = "accessibility"))]
mod tests {
    use super::*;
    use std::time::Duration;
    struct A11yStatus {
        enabled: bool,
        reader: bool,
    }
    #[zbus::interface(name = "org.a11y.Status")]
    impl A11yStatus {
        #[zbus(property)]
        fn is_enabled(&self) -> bool {
            self.enabled
        }
        #[zbus(property)]
        fn set_is_enabled(&mut self, enabled: bool) {
            self.enabled = enabled;
        }
        #[zbus(property)]
        fn screen_reader_enabled(&self) -> bool {
            self.reader
        }
        #[zbus(property)]
        fn set_screen_reader_enabled(&mut self, reader: bool) {
            self.reader = reader;
        }
    }
    fn await_status(monitor: &StatusMonitor, expected: bool) {
        for _ in 0..200 {
            if monitor.screen_reader() == expected {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("status monitor did not reach {expected}");
    }
    #[test]
    fn status_changes_wake_without_activating_portal_services() {
        if std::env::var_os("OKIT_STATUS_MONITOR_CHILD").is_none() {
            assert!(std::process::Command::new("dbus-run-session").arg("--").arg(std::env::current_exe().unwrap()).args(["--exact", "linux_desktop::tests::status_changes_wake_without_activating_portal_services", "--nocapture"]).env("OKIT_STATUS_MONITOR_CHILD", "1").status().unwrap().success());
            return;
        }
        let connection = async_io::block_on(async {
            zbus::connection::Builder::session()
                .unwrap()
                .name("org.a11y.Bus")
                .unwrap()
                .serve_at(
                    "/org/a11y/bus",
                    A11yStatus {
                        enabled: true,
                        reader: true,
                    },
                )
                .unwrap()
                .build()
                .await
                .unwrap()
        });
        let wake = std::sync::Arc::new(crate::headless::WakeChannel::default());
        let monitor = StatusMonitor::new(crate::EventWaker::headless(std::sync::Arc::clone(&wake)));
        await_status(&monitor, true);
        wake.wait(Some(Duration::ZERO));
        async_io::block_on(async {
            let proxy = zbus::Proxy::new(
                &connection,
                "org.a11y.Bus",
                "/org/a11y/bus",
                "org.a11y.Status",
            )
            .await
            .unwrap();
            proxy
                .set_property("ScreenReaderEnabled", false)
                .await
                .unwrap();
        });
        wake.wait(Some(Duration::from_secs(2)));
        await_status(&monitor, false);
        async_io::block_on(async {
            let proxy = zbus::Proxy::new(
                &connection,
                "org.a11y.Bus",
                "/org/a11y/bus",
                "org.a11y.Status",
            )
            .await
            .unwrap();
            proxy
                .set_property("ScreenReaderEnabled", true)
                .await
                .unwrap();
            let bus = zbus::fdo::DBusProxy::new(&connection).await.unwrap();
            assert!(
                !bus.name_has_owner("org.freedesktop.portal.Desktop".try_into().unwrap())
                    .await
                    .unwrap()
            );
        });
        await_status(&monitor, true);
    }
    #[cfg(any(feature = "wayland", feature = "x11"))]
    struct Settings;
    #[cfg(any(feature = "wayland", feature = "x11"))]
    #[zbus::interface(name = "org.freedesktop.portal.Settings")]
    impl Settings {
        fn read(
            &self,
            namespace: &str,
            key: &str,
        ) -> zbus::fdo::Result<zbus::zvariant::OwnedValue> {
            if namespace == "org.freedesktop.appearance" && key == "color-scheme" {
                Ok(2u32.into())
            } else if namespace == "org.freedesktop.appearance" && key == "accent-color" {
                Ok(zbus::zvariant::Value::from((0.1f64, 0.2f64, 0.3f64))
                    .try_into()
                    .unwrap())
            } else {
                Err(zbus::fdo::Error::UnknownProperty(key.into()))
            }
        }
        #[zbus(signal)]
        async fn setting_changed(
            emitter: &zbus::object_server::SignalEmitter<'_>,
            namespace: &str,
            key: &str,
            value: zbus::zvariant::Value<'_>,
        ) -> zbus::Result<()>;
    }
    #[cfg(any(feature = "wayland", feature = "x11"))]
    #[test]
    fn portal_accent_signals_and_command_errors_preserve_worker() {
        if std::env::var_os("OKIT_PORTAL_HELPERS_CHILD").is_none() {
            assert!(std::process::Command::new("dbus-run-session").arg("--").arg(std::env::current_exe().unwrap()).args(["--exact", "linux_desktop::tests::portal_accent_signals_and_command_errors_preserve_worker", "--nocapture"]).env("OKIT_PORTAL_HELPERS_CHILD", "1").status().unwrap().success());
            return;
        }
        let connection = async_io::block_on(async {
            zbus::connection::Builder::session()
                .unwrap()
                .name("org.freedesktop.portal.Desktop")
                .unwrap()
                .serve_at("/org/freedesktop/portal/desktop", Settings)
                .unwrap()
                .build()
                .await
                .unwrap()
        });
        let wake = std::sync::Arc::new(crate::headless::WakeChannel::default());
        let desktop =
            portal::Desktop::new(crate::EventWaker::headless(std::sync::Arc::clone(&wake)));
        for _ in 0..200 {
            if desktop.accent() == [0.1, 0.2, 0.3, 1.] {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(desktop.appearance(), crate::Appearance::Light);
        assert_eq!(desktop.accent(), [0.1, 0.2, 0.3, 1.]);
        // Settings-only server rejects OpenURI; the next command and signals must still work.
        assert!(desktop.open_portal_uri("https://example.invalid/").is_err());
        desktop.keep_on(false).unwrap();
        desktop.take_events();
        wake.wait(Some(Duration::ZERO));
        async_io::block_on(async {
            let interface = connection
                .object_server()
                .interface::<_, Settings>("/org/freedesktop/portal/desktop")
                .await
                .unwrap();
            Settings::setting_changed(
                interface.signal_emitter(),
                "org.freedesktop.appearance",
                "accent-color",
                (0.8f64, 0.7f64, 0.6f64).into(),
            )
            .await
            .unwrap();
        });
        wake.wait(Some(Duration::from_secs(2)));
        assert_eq!(desktop.accent(), [0.8, 0.7, 0.6, 1.]);
        assert!(
            desktop
                .take_events()
                .iter()
                .any(|event| matches!(event, crate::PlatformEvent::AppearanceChanged { .. }))
        );
    }
}
