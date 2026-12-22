//! End-to-end live integration tests exercising the GEDK Workbench Node Bus alongside real
//! Elixir/OTP BEAM VMs, supervised native Rust `gedk` Ports, Unix `{:packet, 4}`
//! `LocalSocketBridge` interop, and multi-node Distributed Erlang retained state sync.
//!
//! Marked `#[ignore]` so `cargo test` in environments without Elixir/Mix or an `gedk`
//! checkout containing `src/software.rs` never fails. Run explicitly with:
//! `cargo test --test beam_nerves_integration -- --ignored --nocapture --test-threads=1`

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gedk_workbench::workbench::beam::{BeamNodeLaunchSpec, BeamNodeManager, BeamNodeState};
use gedk_workbench::workbench::canvas::AppKey;
use gedk_workbench::workbench::node_bus::{
    BusPacket, LocalSocketBridge, NodeBus, NodeStatus, node_name,
};
use gedk_workbench::workbench::template::{
    ExportEntry, create_sandbox_app, export_nerves_otp_app, export_nerves_otp_app_with_entry,
};

struct CompiledOtpFixture {
    root: PathBuf,
    otp_dir: PathBuf,
    ok_crate: PathBuf,
    cargo_target_dir: PathBuf,
}

static FIXTURE: OnceLock<CompiledOtpFixture> = OnceLock::new();

fn resolve_software_gedk() -> PathBuf {
    let candidates = [
        std::env::var_os("GEDK_PATH").map(PathBuf::from),
        gedk::default_gedk_source_dir(),
        Some(PathBuf::from("/home/offlineartisan/code/gedk")),
    ];
    for base in candidates.into_iter().flatten() {
        let nested = base.join("crates/gedk");
        if nested.join("src/software.rs").is_file() {
            return nested;
        }
        if base.join("src/software.rs").is_file() {
            return base;
        }
    }
    panic!("no local gedk checkout with src/software.rs found");
}

fn cache_base() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("btv").join("beam-integration");
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".cache")
            .join("btv")
            .join("beam-integration");
    }
    std::env::temp_dir().join("btv-beam-integration")
}

fn ensure_fixture() -> &'static CompiledOtpFixture {
    FIXTURE.get_or_init(|| {
        let ok_crate = resolve_software_gedk();
        let base = cache_base();
        let cargo_target_dir = base.join("cargo-target");
        let root = base.join(format!("run-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let sb = root.join("sandbox");
        let otp_dir = root.join("otp");
        fs::create_dir_all(&cargo_target_dir).expect("create cargo target cache");

        create_sandbox_app(&sb, "beam_it_app", &ok_crate).expect("scaffold sandbox");
        export_nerves_otp_app(&otp_dir, "beam_it_app", &sb, &ok_crate).expect("export otp");

        assert!(
            !otp_dir.join("priv").exists(),
            "exported OTP source tree must never contain a source priv/ directory"
        );

        let compile = Command::new("mix")
            .args(["compile", "--warnings-as-errors"])
            .current_dir(&otp_dir)
            .env("CARGO_TARGET_DIR", &cargo_target_dir)
            .output()
            .expect("invoke mix compile --warnings-as-errors");
        assert!(
            compile.status.success(),
            "mix compile --warnings-as-errors failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&compile.stdout),
            String::from_utf8_lossy(&compile.stderr),
        );

        let port_bin = otp_dir.join("_build/dev/lib/beam_it_app/priv/beam_it_app_port");
        assert!(
            port_bin.is_file(),
            "expected compiled Rust Port binary at {}",
            port_bin.display()
        );

        CompiledOtpFixture {
            root,
            otp_dir,
            ok_crate,
            cargo_target_dir,
        }
    })
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn wait_with_output(mut self) -> std::process::Output {
        self.0
            .take()
            .expect("child present")
            .wait_with_output()
            .expect("wait child output")
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn wait_for(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    pred()
}

fn ensure_epmd() {
    let status = Command::new("epmd")
        .arg("-daemon")
        .status()
        .expect("start epmd -daemon");
    assert!(status.success(), "epmd -daemon failed with {status}");
}

#[test]
#[ignore = "requires local elixir/mix and gedk with software.rs"]
fn scenario_1_mix_compile_warnings_as_errors_and_port_protocol() {
    let fx = ensure_fixture();

    // Verify AdapterRoot export compiles cleanly with `mix compile --warnings-as-errors` as well.
    let adapter_root = fx.root.join("adapter-case");
    let _ = fs::remove_dir_all(&adapter_root);
    let adapter_sb = adapter_root.join("adapter_sb");
    fs::create_dir_all(adapter_sb.join("src")).expect("mkdir adapter_sb");
    fs::write(
        adapter_sb.join("Cargo.toml"),
        format!(
            "[package]\nname = \"adapter_it\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\ngedk = {{ path = {:?}, default-features = false, features = [\"renderer\"] }}\n",
            fx.ok_crate.to_string_lossy()
        ),
    )
    .expect("write adapter_sb Cargo.toml");
    fs::write(
        adapter_sb.join("src/lib.rs"),
        r#"use gedk::prelude::*;

pub struct RootView;

impl Render for RootView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child("adapter ok")
    }
}

pub fn workbench_root<T: 'static>(cx: &mut Context<T>) -> Entity<RootView> {
    cx.app_mut().new_entity(|_| RootView)
}
"#,
    )
    .expect("write adapter_sb src/lib.rs");

    let adapter_otp = adapter_root.join("otp");
    export_nerves_otp_app_with_entry(
        &adapter_otp,
        "adapter_it",
        &adapter_sb,
        &fx.ok_crate,
        ExportEntry::AdapterRoot("crate::workbench_root".to_owned()),
    )
    .expect("export AdapterRoot otp");
    assert!(!adapter_otp.join("priv").exists());

    let adapter_compile = Command::new("mix")
        .args(["compile", "--warnings-as-errors"])
        .current_dir(&adapter_otp)
        .env("CARGO_TARGET_DIR", &fx.cargo_target_dir)
        .output()
        .expect("mix compile AdapterRoot");
    assert!(
        adapter_compile.status.success(),
        "AdapterRoot mix compile failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&adapter_compile.stdout),
        String::from_utf8_lossy(&adapter_compile.stderr),
    );
    assert!(
        adapter_otp
            .join("_build/dev/lib/adapter_it/priv/adapter_it_port")
            .is_file()
    );

    // Boot SandboxCreateApp OTP release and verify ping + malformed/unknown tag handling without crash.
    let script = r#"
      wait_ready = fn f, 0 -> raise "port never ready"
        f, n ->
          info = BeamItApp.UiPort.port_info()
          if info.ready and is_integer(info.os_pid), do: info, else: (Process.sleep(25); f.(f, n - 1))
      end

      info0 = wait_ready.(wait_ready, 120)
      {:ok, "roundtrip-check"} = BeamItApp.UiPort.ping("roundtrip-check")

      # Send an unknown tag (0x77): Port must emit TAG_ERROR(7) and stay alive with same OS PID.
      :ok = BeamItApp.UiPort.send_raw(<<0x77>>)
      # Disabled crash command must return TAG_ERROR(6) without aborting.
      :ok = BeamItApp.UiPort.send_raw(<<0x0F>>)

      wait_err = fn f, 0 -> raise "expected last_error from port"
        f, n ->
          info = BeamItApp.UiPort.port_info()
          case info.last_error do
            {6, msg} -> {info, msg}
            _ -> Process.sleep(25); f.(f, n - 1)
          end
      end

      {info1, msg} = wait_err.(wait_err, 80)
      true = info1.os_pid == info0.os_pid
      true = String.contains?(msg, "disabled")
      {:ok, "still-alive"} = BeamItApp.UiPort.ping("still-alive")
      IO.puts("SCENARIO_1_OK os_pid=#{info1.os_pid}")
    "#;

    let out = Command::new("mix")
        .args(["run", "--no-compile", "-e", script])
        .current_dir(&fx.otp_dir)
        .output()
        .expect("run scenario 1");
    assert!(
        out.status.success(),
        "scenario 1 failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("SCENARIO_1_OK"),
        "unexpected stdout: {}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
#[ignore = "requires local elixir/mix and gedk with software.rs"]
fn scenario_2_port_crash_supervisor_auto_recovery_and_retained_replay() {
    let fx = ensure_fixture();

    let script = r#"
      wait_ready = fn f, 0 -> raise "port never ready"
        f, n ->
          try do
            info = BeamItApp.UiPort.port_info()
            if info.ready and is_integer(info.os_pid), do: info, else: (Process.sleep(25); f.(f, n - 1))
          catch
            :exit, _ -> Process.sleep(25); f.(f, n - 1)
          end
      end

      bus_pid_1 = Process.whereis(BeamItApp.NodeBus)
      port_pid_1 = Process.whereis(BeamItApp.UiPort)
      info_1 = wait_ready.(wait_ready, 120)

      # Publish retained state while Port #1 is alive.
      :ok = BeamItApp.NodeBus.publish("tester@beam", "workbench/canvas", "preset=warm", true)
      Process.sleep(50)
      {"tester@beam", "preset=warm"} = BeamItApp.NodeBus.retained("workbench/canvas")

      # Trigger a real OS-process abort inside the native Rust Port.
      :ok = BeamItApp.UiPort.send_raw(<<0x0F>>)

      # Wait for OTP Supervisor to restart UiPort with a new Elixir PID and new OS PID.
      wait_restarted = fn f, 0 -> raise "UiPort did not recover after crash"
        f, n ->
          pid = Process.whereis(BeamItApp.UiPort)
          if pid != nil and pid != port_pid_1 do
            try do
              info = BeamItApp.UiPort.port_info()
              if info.ready and is_integer(info.os_pid) and info.os_pid != info_1.os_pid and info.deliveries >= 1 do
                {pid, info}
              else
                Process.sleep(30); f.(f, n - 1)
              end
            catch
              :exit, _ -> Process.sleep(30); f.(f, n - 1)
            end
          else
            Process.sleep(30); f.(f, n - 1)
          end
      end

      {port_pid_2, info_2} = wait_restarted.(wait_restarted, 160)

      # NodeBus survived untouched; retained state survived and replayed to restarted Port #2.
      ^bus_pid_1 = Process.whereis(BeamItApp.NodeBus)
      true = port_pid_2 != port_pid_1
      true = info_2.os_pid != info_1.os_pid
      {"tester@beam", "workbench/canvas", true, "preset=warm"} = info_2.last_delivery

      # Verify inside the restarted Rust OS process itself via directed RPC `stats`.
      BeamItApp.NodeBus.join({:node, "probe@beam"}, self())
      :ok = BeamItApp.NodeBus.rpc_call(42, "probe@beam", info_2.node_name, "stats", "")

      receive do
        {:node_bus_rpc_reply, 42, from_node, "probe@beam", true, stats} ->
          true = from_node == info_2.node_name
          true = String.contains?(stats, "last_topic=workbench/canvas")
          true = String.contains?(stats, "last_payload=preset=warm")
          IO.puts("SCENARIO_2_OK old_os=#{info_1.os_pid} new_os=#{info_2.os_pid} stats=#{stats}")
      after
        5_000 -> raise "timed out waiting for RPC stats from restarted Rust Port"
      end
    "#;

    let out = Command::new("mix")
        .args(["run", "--no-compile", "-e", script])
        .current_dir(&fx.otp_dir)
        .env("GEDK_ALLOW_CRASH_CMD", "1")
        .output()
        .expect("run scenario 2");
    assert!(
        out.status.success(),
        "scenario 2 failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("SCENARIO_2_OK"),
        "unexpected stdout: {}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
#[ignore = "requires local elixir/mix and gedk with software.rs"]
fn scenario_3_live_rust_local_socket_bridge_bidirectional_interop() {
    let fx = ensure_fixture();

    let sock_path = fx.root.join("workbench-node-bus.sock");
    let bus = Arc::new(Mutex::new(NodeBus::new()));
    {
        let mut guard = bus.lock().expect("bus lock");
        let synth = guard.register_node("canvas_synth");
        guard.join_topic(&synth, "mesh/tempo");
        guard.join_topic(&synth, "workbench/canvas");
        guard.publish(&synth, "workbench/canvas", b"scene=workbench_live".to_vec(), true);
    }

    let bridge = LocalSocketBridge::start(sock_path.clone(), Arc::clone(&bus))
        .expect("start LocalSocketBridge");
    assert!(sock_path.exists(), "socket file should exist");

    let script = r#"
      wait_ready = fn f, 0 -> raise "port/bridge never ready"
        f, n ->
          info = BeamItApp.UiPort.port_info()
          if info.ready and BeamItApp.NodeBus.bridge_connected?() and info.deliveries >= 1 do
            info
          else
            Process.sleep(25); f.(f, n - 1)
          end
      end

      info = wait_ready.(wait_ready, 160)
      peers = BeamItApp.NodeBus.peers()
      true = Enum.member?(peers, "canvas_synth@workbench")
      {"canvas_synth@workbench", "workbench/canvas", true, "scene=workbench_live"} = info.last_delivery

      # Subscribe to shutdown signal topic and publish retained tempo over the bridge to Rust.
      BeamItApp.NodeBus.join("mesh/done", self())
      :ok = BeamItApp.NodeBus.publish(info.node_name, "mesh/tempo", "bpm=128", true)

      receive do
        {:node_bus_deliver, "canvas_synth@workbench", "mesh/done", _ret, "quit"} ->
          IO.puts("SCENARIO_3_ELIXIR_OK node=#{info.node_name}")
      after
        10_000 -> raise "timed out waiting for mesh/done from Rust Workbench"
      end
    "#;

    let child = ChildGuard::new(
        Command::new("mix")
            .args(["run", "--no-compile", "-e", script])
            .current_dir(&fx.otp_dir)
            .env("BTV_NODE_BUS_SOCK", &sock_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn elixir bridge client"),
    );

    // 1. Wait for BEAM peer to appear online on Rust's NodeBus and deliver `mesh/tempo`.
    let synth = node_name("canvas_synth");
    let mut beam_peer_name: Option<String> = None;
    let mut got_tempo = false;
    let ok_tempo = wait_for(Duration::from_secs(10), || {
        let mut guard = bus.lock().expect("bus lock");
        if beam_peer_name.is_none() {
            beam_peer_name = guard
                .peers()
                .into_iter()
                .find(|p| p.name.starts_with("beam_it_app@") && p.status == NodeStatus::Online)
                .map(|p| p.name);
        }
        for pkt in guard.drain_inbox(&synth) {
            if let BusPacket::Deliver {
                topic, payload, ..
            } = pkt
            {
                if topic == "mesh/tempo" && payload == b"bpm=128" {
                    got_tempo = true;
                }
            }
        }
        beam_peer_name.is_some() && got_tempo
    });
    assert!(
        ok_tempo,
        "timed out waiting for BEAM peer ({beam_peer_name:?}) and mesh/tempo delivery"
    );
    let beam_node = beam_peer_name.expect("beam node name");

    // 2. Send a directed RPC `stats` from Rust `canvas_synth@workbench` -> socket -> Elixir NodeBus
    //    -> Elixir UiPort -> native Rust Port -> reply all the way back to `canvas_synth@workbench`!
    let req_id = {
        let mut guard = bus.lock().expect("bus lock");
        guard
            .rpc_call(&synth, &beam_node, "stats", Vec::new())
            .expect("queue rpc_call to BEAM node")
    };

    let mut rpc_stats: Option<String> = None;
    let ok_rpc = wait_for(Duration::from_secs(10), || {
        let mut guard = bus.lock().expect("bus lock");
        for pkt in guard.drain_inbox(&synth) {
            if let BusPacket::RpcReply {
                req_id: rid,
                ok,
                payload,
                ..
            } = pkt
            {
                if rid == req_id {
                    assert!(ok, "expected ok=true RPC reply, got payload {:?}", payload);
                    rpc_stats = Some(String::from_utf8_lossy(&payload).into_owned());
                    return true;
                }
            }
        }
        false
    });
    assert!(ok_rpc, "timed out waiting for RpcReply over LocalSocketBridge");
    let stats = rpc_stats.expect("rpc stats");
    assert!(
        stats.contains("last_topic=workbench/canvas")
            && stats.contains("last_payload=scene=workbench_live"),
        "expected Rust Port to reflect Workbench retained delivery, got stats: {stats:?}"
    );

    // 3. Signal Elixir child to exit cleanly and confirm socket peer goes Offline.
    {
        let mut guard = bus.lock().expect("bus lock");
        guard.publish(&synth, "mesh/done", b"quit".to_vec(), false);
    }
    let out = child.wait_with_output();
    assert!(
        out.status.success(),
        "scenario 3 elixir failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("SCENARIO_3_ELIXIR_OK"));

    let went_offline = wait_for(Duration::from_secs(3), || {
        let guard = bus.lock().expect("bus lock");
        guard
            .peers()
            .into_iter()
            .any(|p| p.name == beam_node && p.status == NodeStatus::Offline)
    });
    assert!(went_offline, "expected BEAM peer {beam_node} to transition Offline on disconnect");

    drop(bridge);
    assert!(
        !Path::new(&sock_path).exists(),
        "LocalSocketBridge drop must delete socket file"
    );
}

#[test]
#[ignore = "requires local elixir/mix and gedk with software.rs"]
fn scenario_4_distributed_erlang_cluster_retained_sync() {
    let fx = ensure_fixture();
    ensure_epmd();

    let pid = std::process::id();
    let sname_a = format!("btv_a_{pid}");
    let sname_b = format!("btv_b_{pid}");
    let cookie = format!("btv_cluster_{pid}");
    let ready_file = fx.root.join("node_a_ready");
    let _ = fs::remove_file(&ready_file);

    let script_a = format!(
        r#"
          :ok = BeamItApp.NodeBus.publish("node_a@beam", "cluster/late", "late=99", true)
          BeamItApp.NodeBus.join("cluster/live", self())
          File.write!({ready:?}, Atom.to_string(node()))

          receive do
            {{:node_bus_deliver, "node_b@beam", "cluster/live", false, "ack=from_b"}} ->
              wait_ret = fn f, 0 -> raise "node A never got retained cluster/live"
                f, n ->
                  case BeamItApp.NodeBus.retained("cluster/live") do
                    {{"node_b@beam", "ack=from_b"}} -> :ok
                    _ -> Process.sleep(25); f.(f, n - 1)
                  end
              end
              :ok = wait_ret.(wait_ret, 80)
              IO.puts("NODE_A_OK node=#{{node()}}")
          after
            12_000 -> raise "node A timed out waiting for live delivery from node B"
          end
        "#,
        ready = ready_file.to_string_lossy()
    );

    let child_a = ChildGuard::new(
        Command::new("elixir")
            .args([
                "--sname",
                &sname_a,
                "--cookie",
                &cookie,
                "-S",
                "mix",
                "run",
                "--no-compile",
                "-e",
                &script_a,
            ])
            .current_dir(&fx.otp_dir)
            .env("BTV_DISABLE_PORT", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn distributed node A"),
    );

    assert!(
        wait_for(Duration::from_secs(10), || ready_file.is_file()),
        "node A never signaled readiness"
    );
    let node_a_full = fs::read_to_string(&ready_file).expect("read node A name");

    let script_b = format!(
        r#"
          target = String.to_atom({node_a:?})
          true = Node.connect(target)

          # Wait for :pg.monitor + :sync_retained to replicate Node A's pre-existing retained topic.
          wait_sync = fn f, 0 -> raise "node B never synced cluster/late from node A"
            f, n ->
              case BeamItApp.NodeBus.retained("cluster/late") do
                {{"node_a@beam", "late=99"}} -> :ok
                _ -> Process.sleep(25); f.(f, n - 1)
              end
          end
          :ok = wait_sync.(wait_sync, 120)
          true = Enum.member?(BeamItApp.NodeBus.peers(), target)

          # Wait briefly until :pg sees Node A's subscription to cluster/live, then publish retained.
          wait_pg = fn f, 0 -> raise ":pg never saw node A subscriber on cluster/live"
            f, n ->
              if length(:pg.get_members(:btv_node_bus, "cluster/live")) >= 1 do
                :ok
              else
                Process.sleep(25); f.(f, n - 1)
              end
          end
          :ok = wait_pg.(wait_pg, 120)

          :ok = BeamItApp.NodeBus.publish("node_b@beam", "cluster/live", "ack=from_b", true)
          Process.sleep(250)
          IO.puts("NODE_B_OK node=#{{node()}} peer=#{{target}}")
        "#,
        node_a = node_a_full.trim()
    );

    let out_b = Command::new("elixir")
        .args([
            "--sname",
            &sname_b,
            "--cookie",
            &cookie,
            "-S",
            "mix",
            "run",
            "--no-compile",
            "-e",
            &script_b,
        ])
        .current_dir(&fx.otp_dir)
        .env("BTV_DISABLE_PORT", "1")
        .output()
        .expect("run distributed node B");

    let out_a = child_a.wait_with_output();

    assert!(
        out_b.status.success(),
        "node B failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out_b.stdout),
        String::from_utf8_lossy(&out_b.stderr),
    );
    assert!(
        out_a.status.success(),
        "node A failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out_a.stdout),
        String::from_utf8_lossy(&out_a.stderr),
    );
    assert!(String::from_utf8_lossy(&out_a.stdout).contains("NODE_A_OK"));
    assert!(String::from_utf8_lossy(&out_b.stdout).contains("NODE_B_OK"));
}

#[test]
#[ignore = "requires local elixir/mix and gedk with software.rs"]
fn scenario_5_two_scaffolded_sandbox_clients_exchange_pubsub_and_rpc_live() {
    let fx = ensure_fixture();

    let sock_path = fx.root.join("sandbox-mesh.sock");
    let bus = Arc::new(Mutex::new(NodeBus::new()));
    let bridge = LocalSocketBridge::start(sock_path.clone(), Arc::clone(&bus))
        .expect("start LocalSocketBridge");

    let sb_dir = fx.root.join("mesh_sandbox");
    let _ = fs::remove_dir_all(&sb_dir);
    create_sandbox_app(&sb_dir, "mesh_sandbox", &fx.ok_crate).expect("scaffold sandbox");

    // Append an integration test inside the scaffolded sandbox crate that exercises the
    // generated `crate::node_bus::NodeBusClient` directly against our live `LocalSocketBridge`.
    fs::create_dir_all(sb_dir.join("tests")).expect("mkdir tests");
    fs::write(
        sb_dir.join("tests/mesh_roundtrip.rs"),
        r#"use std::path::PathBuf;
use std::time::{Duration, Instant};
use mesh_sandbox::node_bus::{BusEvent, NodeBusClient};

fn wait_event(client: &NodeBusClient, timeout: Duration, mut match_ev: impl FnMut(&BusEvent) -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        for ev in client.drain_events() {
            if match_ev(&ev) {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    false
}

#[test]
fn two_sandbox_clients_exchange_retained_pubsub_and_directed_rpc() {
    let sock = PathBuf::from(std::env::var("BTV_NODE_BUS_SOCK").expect("BTV_NODE_BUS_SOCK"));
    let synth = NodeBusClient::connect(&sock, "synth_a@workbench").expect("connect synth");
    let pad = NodeBusClient::connect(&sock, "pad_b@workbench").expect("connect pad");

    synth.join("workbench/canvas").expect("synth join");
    pad.join("workbench/canvas").expect("pad join");

    // 1. Pub/Sub with retain from synth -> pad
    synth.publish("workbench/canvas", b"tempo=132", true).expect("publish");
    let got_pub = wait_event(&pad, Duration::from_secs(5), |ev| {
        matches!(ev, BusEvent::Deliver { from, topic, payload, .. }
            if from == "synth_a@workbench" && topic == "workbench/canvas" && payload == b"tempo=132")
    });
    assert!(got_pub, "pad_b did not receive retained pub/sub from synth_a");

    // 2. Late joiner receives retained message immediately on join
    let late = NodeBusClient::connect(&sock, "late_c@workbench").expect("connect late");
    late.join("workbench/canvas").expect("late join");
    let got_ret = wait_event(&late, Duration::from_secs(5), |ev| {
        matches!(ev, BusEvent::Deliver { retained: true, topic, payload, .. }
            if topic == "workbench/canvas" && payload == b"tempo=132")
    });
    assert!(got_ret, "late_c did not receive retained replay on join");

    // 3. Directed RPC from synth -> pad -> synth
    let req_id = synth.rpc_call("pad_b@workbench", "ping", b"hello").expect("rpc_call");
    let got_call = wait_event(&pad, Duration::from_secs(5), |ev| {
        if let BusEvent::RpcCall { req_id: rid, from, method, payload, .. } = ev {
            if *rid == req_id && from == "synth_a@workbench" && method == "ping" && payload == b"hello" {
                pad.rpc_reply(*rid, from, true, b"pong-from-pad").expect("rpc_reply");
                return true;
            }
        }
        false
    });
    assert!(got_call, "pad_b did not receive directed RpcCall");

    let got_reply = wait_event(&synth, Duration::from_secs(5), |ev| {
        matches!(ev, BusEvent::RpcReply { req_id: rid, from, ok: true, payload, .. }
            if *rid == req_id && from == "pad_b@workbench" && payload == b"pong-from-pad")
    });
    assert!(got_reply, "synth_a did not receive RpcReply from pad_b");
}
"#,
    )
    .expect("write mesh_roundtrip.rs");

    let run = Command::new("cargo")
        .args(["test", "--test", "mesh_roundtrip", "--offline"])
        .current_dir(&sb_dir)
        .env("CARGO_TARGET_DIR", &fx.cargo_target_dir)
        .env("BTV_NODE_BUS_SOCK", &sock_path)
        .output()
        .expect("run sandbox mesh_roundtrip test");
    assert!(
        run.status.success(),
        "scaffolded sandbox NodeBusClient test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr),
    );
    // Verify the generated sandbox crate itself compiles with zero warnings.
    let check = Command::new("cargo")
        .args(["rustc", "--offline", "--lib", "--", "-D", "warnings"])
        .current_dir(&sb_dir)
        .env("CARGO_TARGET_DIR", &fx.cargo_target_dir)
        .output()
        .expect("cargo rustc scaffolded sandbox -D warnings");
    assert!(
        check.status.success(),
        "scaffolded sandbox has compiler warnings:\nstderr:\n{}",
        String::from_utf8_lossy(&check.stderr)
    );

    drop(bridge);
    assert!(!sock_path.exists());
}

#[test]
#[ignore = "requires local elixir/mix and gedk with software.rs"]
fn scenario_6_beam_node_manager_live_launch_mesh_interop_and_clean_teardown() {
    let fx = ensure_fixture();

    let sock_path = fx.root.join("beam-mgr.sock");
    let bus = Arc::new(Mutex::new(NodeBus::new()));
    let canvas_peer = {
        let mut g = bus.lock().expect("bus");
        let name = g.register_node("canvas_desk");
        g.join_topic(&name, "workbench/canvas");
        g.publish(&name, "workbench/canvas", b"scene=from_manager".to_vec(), true);
        name
    };
    let bridge = LocalSocketBridge::start(sock_path.clone(), Arc::clone(&bus))
        .expect("start LocalSocketBridge");

    let sb_dir = fx.root.join("sandbox");
    let out_dir = fx.root.join("beam-mgr-otp");
    let key = AppKey::new(&sb_dir, "beam_it_app");

    let mut mgr = BeamNodeManager::default();
    mgr.launch(BeamNodeLaunchSpec {
        key: key.clone(),
        package: "beam_it_app".to_owned(),
        sandbox_dir: sb_dir,
        ok_crate: fx.ok_crate.clone(),
        out_dir,
        entry: ExportEntry::SandboxCreateApp,
        cargo_target_dir: fx.cargo_target_dir.clone(),
        node_bus_sock: Some(sock_path.clone()),
        mix_bin: BeamNodeLaunchSpec::default_mix_bin(),
        allow_crash_cmd: false,
    });

    // Wait for BeamNodeManager to finish export+compile and boot the live BEAM node.
    let mut beam_pid: Option<u32> = None;
    let mut beam_node_name: Option<String> = None;
    let started = wait_for(Duration::from_secs(90), || {
        if let Some(snap) = mgr.snapshot(&key) {
            match snap.state {
                BeamNodeState::Running { pid, node_name, .. } => {
                    beam_pid = Some(pid);
                    beam_node_name = Some(node_name);
                    return true;
                }
                BeamNodeState::Failed { message } => {
                    panic!(
                        "BeamNodeManager failed: {message}\nlogs:\n{}",
                        snap.recent_logs.join("\n")
                    );
                }
                _ => {}
            }
        }
        false
    });
    assert!(started, "BeamNodeManager never reached Running state");
    let pid = beam_pid.expect("beam pid");
    let beam_node = beam_node_name.expect("beam node name");

    // Wait until the BEAM node connects over node-bus.sock and joins workbench/canvas.
    let joined = wait_for(Duration::from_secs(15), || {
        let g = bus.lock().expect("bus");
        g.peers()
            .into_iter()
            .any(|p| p.name == beam_node && p.status == NodeStatus::Online && p.topics.iter().any(|t| t == "workbench/canvas"))
    });
    assert!(joined, "launched BEAM node {beam_node} did not register and join workbench/canvas");

    // Directed RPC `stats` from canvas_desk@workbench -> BEAM -> native Rust Port -> reply!
    let req_id = {
        let mut g = bus.lock().expect("bus");
        g.rpc_call(&canvas_peer, &beam_node, "stats", Vec::new())
            .expect("queue rpc_call")
    };
    let mut got_stats = None;
    let rpc_ok = wait_for(Duration::from_secs(10), || {
        let mut g = bus.lock().expect("bus");
        for pkt in g.drain_inbox(&canvas_peer) {
            if let BusPacket::RpcReply {
                req_id: rid,
                ok,
                payload,
                ..
            } = pkt
            {
                if rid == req_id {
                    assert!(ok, "expected ok RPC reply");
                    got_stats = Some(String::from_utf8_lossy(&payload).into_owned());
                    return true;
                }
            }
        }
        false
    });
    assert!(rpc_ok, "timed out waiting for RPC stats from BeamNodeManager-launched node");
    let stats = got_stats.expect("stats");
    assert!(
        stats.contains("last_payload=scene=from_manager"),
        "expected retained Workbench payload inside BEAM Rust Port, got: {stats:?}"
    );

    // Stop the managed BEAM node and verify clean process-group teardown + Offline status.
    mgr.stop(&key);
    assert!(
        matches!(
            mgr.snapshot(&key).map(|s| s.state),
            Some(BeamNodeState::Stopped { .. })
        ),
        "expected Stopped state after mgr.stop()"
    );
    let gone = wait_for(Duration::from_secs(5), || unsafe {
        libc::kill(pid as i32, 0) != 0
    });
    assert!(gone, "BEAM OS pid {pid} outlived BeamNodeManager::stop()");
    let offline = wait_for(Duration::from_secs(5), || {
        let g = bus.lock().expect("bus");
        g.peers()
            .into_iter()
            .any(|p| p.name == beam_node && p.status == NodeStatus::Offline)
    });
    assert!(offline, "expected {beam_node} to transition Offline after stop()");

    drop(bridge);
    assert!(!sock_path.exists());
}

