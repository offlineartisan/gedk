#![cfg(target_os = "linux")]

//! Live Linux verification that `org.freedesktop.portal.Settings::SettingChanged`
//! notifications from a controlled D-Bus portal flow through the UI-thread event pump
//! into `PlatformApp::poll_platform_events()` as `PlatformEvent::AppearanceChanged`.

use gedk_platform::{
    AccessibilityMode, Appearance, Backend, PlatformApp, PlatformConfig, PlatformEvent,
};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MOCK_PORTAL_PY: &str = r#"
import sys
import threading
from gi.repository import Gio, GLib

INTROSPECTION = """
<node>
  <interface name='org.freedesktop.portal.Settings'>
    <method name='Read'>
      <arg type='s' name='namespace' direction='in'/>
      <arg type='s' name='key' direction='in'/>
      <arg type='v' name='value' direction='out'/>
    </method>
    <signal name='SettingChanged'>
      <arg type='s' name='namespace'/>
      <arg type='s' name='key'/>
      <arg type='v' name='value'/>
    </signal>
  </interface>
</node>
"""

scheme = [2]  # 2 = light, 1 = dark
read_count = [0]
loop = GLib.MainLoop()
conn_holder = [None]

def on_method_call(conn, sender, obj_path, iface_name, method_name, params, invocation):
    if method_name == "Read":
        read_count[0] += 1
        ns, key = params.unpack()
        if ns == "org.freedesktop.appearance" and key == "color-scheme":
            inner = GLib.Variant("u", scheme[0])
            outer = GLib.Variant("v", inner)
            invocation.return_value(GLib.Variant("(v)", (outer,)))
            return
    invocation.return_dbus_error(
        "org.freedesktop.portal.Error.NotFound",
        "Requested setting not found",
    )

def on_bus_acquired(conn, name):
    conn_holder[0] = conn
    node_info = Gio.DBusNodeInfo.new_for_xml(INTROSPECTION)
    conn.register_object(
        "/org/freedesktop/portal/desktop",
        node_info.interfaces[0],
        on_method_call,
        None,
        None,
    )

def on_name_acquired(conn, name):
    sys.stdout.write("READY\n")
    sys.stdout.flush()

def stdin_watcher():
    for raw in sys.stdin:
        cmd = raw.strip()
        if cmd == "dark":
            def emit_dark():
                scheme[0] = 1
                conn_holder[0].emit_signal(
                    None,
                    "/org/freedesktop/portal/desktop",
                    "org.freedesktop.portal.Settings",
                    "SettingChanged",
                    GLib.Variant(
                        "(ssv)",
                        ("org.freedesktop.appearance", "color-scheme", GLib.Variant("u", 1)),
                    ),
                )
                conn_holder[0].flush_sync(None)
                sys.stdout.write("EMITTED_DARK\n")
                sys.stdout.flush()
                return False
            GLib.idle_add(emit_dark)
        elif cmd == "light":
            def emit_light():
                scheme[0] = 2
                conn_holder[0].emit_signal(
                    None,
                    "/org/freedesktop/portal/desktop",
                    "org.freedesktop.portal.Settings",
                    "SettingChanged",
                    GLib.Variant(
                        "(ssv)",
                        ("org.freedesktop.appearance", "color-scheme", GLib.Variant("u", 2)),
                    ),
                )
                conn_holder[0].flush_sync(None)
                sys.stdout.write("EMITTED_LIGHT\n")
                sys.stdout.flush()
                return False
            GLib.idle_add(emit_light)
        elif cmd == "spoof":
            def emit_spoof():
                conn_holder[0].emit_signal(
                    None,
                    "/org/freedesktop/portal/untrusted",
                    "org.freedesktop.portal.Settings",
                    "SettingChanged",
                    GLib.Variant(
                        "(ssv)",
                        ("org.freedesktop.appearance", "color-scheme", GLib.Variant("u", 1)),
                    ),
                )
                conn_holder[0].emit_signal(
                    None,
                    "/org/freedesktop/portal/desktop",
                    "org.freedesktop.portal.Settings",
                    "SettingChanged",
                    GLib.Variant(
                        "(ssv)",
                        ("org.example.other", "color-scheme", GLib.Variant("u", 1)),
                    ),
                )
                conn_holder[0].flush_sync(None)
                sys.stdout.write("EMITTED_SPOOF\n")
                sys.stdout.flush()
                return False
            GLib.idle_add(emit_spoof)
        elif cmd == "reads":
            def report_reads():
                sys.stdout.write(f"READS {read_count[0]}\n")
                sys.stdout.flush()
                return False
            GLib.idle_add(report_reads)
        elif cmd == "quit":
            GLib.idle_add(loop.quit)
            break
    GLib.idle_add(loop.quit)

owner_id = Gio.bus_own_name(
    Gio.BusType.SESSION,
    "org.freedesktop.portal.Desktop",
    Gio.BusNameOwnerFlags.NONE,
    on_bus_acquired,
    on_name_acquired,
    None,
)
threading.Thread(target=stdin_watcher, daemon=True).start()
loop.run()
Gio.bus_unown_name(owner_id)
"#;

#[test]
fn portal_setting_changed_delivers_appearance_changed_event() {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none() {
        eprintln!("skipping linux_portal_appearance_live: no WAYLAND_DISPLAY or DISPLAY");
        return;
    }

    // Re-exec inside a private dbus-run-session so we never collide with the host desktop portal.
    if std::env::var_os("OKIT_PORTAL_APPEARANCE_ISOLATED").is_none() {
        let exe = std::env::current_exe().expect("current_exe");
        let status = Command::new("dbus-run-session")
            .arg("--")
            .arg(exe)
            .arg("--exact")
            .arg("portal_setting_changed_delivers_appearance_changed_event")
            .arg("--nocapture")
            .env("OKIT_PORTAL_APPEARANCE_ISOLATED", "1")
            .status()
            .expect("spawn dbus-run-session");
        assert!(
            status.success(),
            "isolated portal appearance child failed with status: {status}"
        );
        return;
    }

    let mut portal = Command::new("python3")
        .arg("-c")
        .arg(MOCK_PORTAL_PY)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn controlled D-Bus portal");

    let mut portal_in = portal.stdin.take().expect("portal stdin");
    let portal_out = portal.stdout.take().expect("portal stdout");
    let mut portal_reader = BufReader::new(portal_out);

    let mut ready_line = String::new();
    portal_reader
        .read_line(&mut ready_line)
        .expect("read READY from mock portal");
    assert_eq!(ready_line.trim(), "READY", "mock portal failed to start");

    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Auto,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "Portal Appearance Live".into(),
        width: 240,
        height: 160,
        ..Default::default()
    })
    .expect("create live PlatformApp");

    assert_eq!(
        app.appearance().expect("read initial appearance"),
        Appearance::Light,
        "initial controlled portal color-scheme=2 must read as Light"
    );

    // First poll attaches the system theme callback and synchronously installs the D-Bus match rule.
    let _ = app
        .poll_platform_events()
        .expect("initial poll_platform_events");

    // Capture initial Settings.Read count before any signal delivery.
    writeln!(portal_in, "reads").expect("query reads");
    portal_in.flush().expect("flush reads");
    let mut reads_line = String::new();
    portal_reader
        .read_line(&mut reads_line)
        .expect("read initial READS");
    let initial_reads: u32 = reads_line
        .trim()
        .strip_prefix("READS ")
        .expect("READS prefix")
        .parse()
        .expect("parse initial reads");

    // Signals on an untrusted object path or foreign namespace must be ignored.
    writeln!(portal_in, "spoof").expect("send spoof command");
    portal_in.flush().expect("flush spoof command");
    let mut emitted = String::new();
    portal_reader
        .read_line(&mut emitted)
        .expect("read EMITTED_SPOOF");
    assert_eq!(emitted.trim(), "EMITTED_SPOOF");
    std::thread::sleep(Duration::from_millis(30));
    for ev in app.poll_platform_events().expect("poll after spoof") {
        assert!(
            !matches!(ev, PlatformEvent::AppearanceChanged { .. }),
            "untrusted object path / non-appearance namespace must not emit AppearanceChanged: {ev:?}"
        );
    }

    // Flip portal to dark and emit SettingChanged.
    writeln!(portal_in, "dark").expect("send dark command");
    portal_in.flush().expect("flush dark command");
    emitted.clear();
    portal_reader
        .read_line(&mut emitted)
        .expect("read EMITTED_DARK");
    assert_eq!(emitted.trim(), "EMITTED_DARK");

    let mut saw_dark = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !saw_dark {
        for ev in app.poll_platform_events().expect("poll_platform_events") {
            if matches!(
                ev,
                PlatformEvent::AppearanceChanged {
                    appearance: Appearance::Dark
                }
            ) {
                saw_dark = true;
            }
        }
        if !saw_dark {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert!(
        saw_dark,
        "expected PlatformEvent::AppearanceChanged(Dark) after portal SettingChanged signal"
    );
    assert_eq!(
        app.appearance().expect("read dark appearance"),
        Appearance::Dark
    );

    // Flip back to light and verify a second transition also arrives.
    writeln!(portal_in, "light").expect("send light command");
    portal_in.flush().expect("flush light command");
    emitted.clear();
    portal_reader
        .read_line(&mut emitted)
        .expect("read EMITTED_LIGHT");
    assert_eq!(emitted.trim(), "EMITTED_LIGHT");

    let mut saw_light = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !saw_light {
        for ev in app.poll_platform_events().expect("poll_platform_events") {
            if matches!(
                ev,
                PlatformEvent::AppearanceChanged {
                    appearance: Appearance::Light
                }
            ) {
                saw_light = true;
            }
        }
        if !saw_light {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert!(
        saw_light,
        "expected PlatformEvent::AppearanceChanged(Light) after second portal SettingChanged signal"
    );

    // Verify signal drain applied the trusted payload to the cache without synchronous Settings.Read calls.
    writeln!(portal_in, "reads").expect("query final reads");
    portal_in.flush().expect("flush final reads");
    reads_line.clear();
    portal_reader
        .read_line(&mut reads_line)
        .expect("read final READS");
    let final_reads: u32 = reads_line
        .trim()
        .strip_prefix("READS ")
        .expect("READS prefix")
        .parse()
        .expect("parse final reads");
    assert_eq!(
        final_reads, initial_reads,
        "SettingChanged signal drain must use cached payload without synchronous Settings.Read IPC"
    );

    let _ = writeln!(portal_in, "quit");
    let _ = portal_in.flush();
    drop(portal_in);
    let _ = portal.wait();
    drop(app);
}
