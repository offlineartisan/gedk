//! A generated MIDI effect behind the list of a host, end to end.
//!
//! The test generates the crate of one device in the library mode and a host that links
//! it. The host gives the device a `MidiOutList` of a fixed size and counts its own
//! allocations while the device sends more MIDI than the device and the list hold.

mod common;

use std::fs;
use std::path::Path;
use std::process::Command;

use common::shared_cache_dir;
use gedk_fx_compiler::MemoryModules;
use gedk_fx_plugin::{
    CrateGenConfig, DependencySpec, GenerationMode, PluginBuildRequest, build_plugin,
    runtime_crate_dir,
};

/// For each message that it gets, the device fans out 8 messages (`MAX_MIDI_FANOUT = 8`),
/// alternating a constructed NoteOn `[0x90, 60, 100]` and the incoming event. With 130
/// incoming events at sample 5, the device emits 1040 messages (past the 1024-event device
/// buffer and the 64-event host `MidiOutList`).
const MIDI_FLOOD_GEDK: &str = r#"
import { createPlugin, useMidi } from "gedk/std";

function MidiFlood() {
  useMidi((ev) => {
    const note60 = { kind: "noteOn", channel: 0, note: 60, velocity: 100 / 127 };
    return [note60, ev, note60, ev, note60, ev, note60, ev];
  });
  return null;
}

export default createPlugin(MidiFlood, {
  name: "MIDI Flood",
  description: "Sends more MIDI than a device holds",
  inputs: [],
  outputs: [],
});
"#;

const HOST_MAIN_RS: &str = r#"
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use gedk_fx_plugin_runtime::{
    MidiEvent, MidiEventData, MidiOutList, ProcessContext, TransportInfo,
};

static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

struct Counter;

fn count() {
    if COUNTING.load(Ordering::Relaxed) {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
    }
}

unsafe impl GlobalAlloc for Counter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(ptr, layout, size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static COUNTER: Counter = Counter;

fn main() {
    let mut device = gedk_fx_midi_flood::create_device();
    device.prepare(48_000.0, 64);
    let mut midi_out = MidiOutList::with_capacity(64);
    let notes: [MidiEvent; 130] = std::array::from_fn(|_| MidiEvent {
        sample_offset: 5,
        data: MidiEventData::NoteOn {
            channel: 1,
            key: 64,
            velocity: 1.0,
        },
    });

    // The first block has no MIDI. The second one is the block that the host counts.
    for midi_in in [&[][..], &notes[..]] {
        midi_out.clear();
        COUNTING.store(!midi_in.is_empty(), Ordering::Relaxed);
        let mut ctx = ProcessContext {
            input_buses: &[],
            output_buses: &mut [],
            frames: 64,
            transport: TransportInfo::default(),
            midi_in,
            midi_out: &mut midi_out,
            param_changes: &[],
        };
        device.process_buses(&mut ctx);
        COUNTING.store(false, Ordering::Relaxed);
    }

    let from_buffer = midi_out.iter().filter(|event| event.bytes == [0x90, 60, 100]).count();
    let from_string = midi_out.iter().filter(|event| event.bytes == [0x91, 64, 127]).count();
    let on_sample_5 = midi_out.iter().filter(|event| event.sample_offset == 5).count();
    println!(
        "allocations={} kept={} dropped={} from_buffer={} from_string={} on_sample_5={}",
        ALLOCATIONS.load(Ordering::Relaxed),
        midi_out.len(),
        midi_out.dropped(),
        from_buffer,
        from_string,
        on_sample_5,
    );
}
"#;

fn toml_path(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy())
}

#[test]
fn a_generated_midi_effect_sends_past_the_bound_of_a_fixed_list_with_no_allocation() {
    let ws = tempfile::tempdir().expect("temp workspace");
    let ws_root = ws.path();
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());

    let mut modules = MemoryModules::new();
    modules.insert("midi_flood.gedk", MIDI_FLOOD_GEDK);
    let mut request = PluginBuildRequest::new("midi_flood.gedk", ws_root);
    request.mode = GenerationMode::Library;
    request.build_dir = Some(ws_root.join("midi_flood"));
    request.crate_config = Some(CrateGenConfig {
        mode: GenerationMode::Library,
        runtime_dep: DependencySpec::Path(runtime_crate_dir()),
        emit_workspace_table: false,
        emit_profile_tables: false,
    });
    request.release = false;
    build_plugin(&request, &modules).expect("generate the crate of the device");

    let host_dir = ws_root.join("host");
    fs::create_dir_all(host_dir.join("src")).expect("create host/src");
    let runtime_toml = toml_path(&runtime_crate_dir());
    fs::write(
        host_dir.join("Cargo.toml"),
        format!(
            r#"[package]
name = "midi-bound-host"
version = "0.1.0"
edition = "2024"
publish = false

[dependencies]
gedk-fx-plugin-runtime = {{ path = {runtime_toml}, default-features = false }}
gedk-fx-midi-flood = {{ path = "../midi_flood" }}
"#
        ),
    )
    .expect("write host/Cargo.toml");
    fs::write(host_dir.join("src/main.rs"), HOST_MAIN_RS).expect("write host/src/main.rs");
    fs::write(
        ws_root.join("Cargo.toml"),
        "[workspace]\nresolver = \"3\"\nmembers = [\"midi_flood\", \"host\"]\n",
    )
    .expect("write the workspace Cargo.toml");
    let lock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
    if lock.is_file() {
        let _ = fs::copy(lock, ws_root.join("Cargo.lock"));
    }

    let run = Command::new(&cargo)
        .args(["run", "--manifest-path"])
        .arg(host_dir.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(shared_cache_dir().join("cargo-target"))
        .env_remove("CARGO_TARGET_DIR")
        .output()
        .expect("run the host");
    assert!(
        run.status.success(),
        "the host failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );

    // The device emits 130 * 8 = 1040 messages on sample 5 and holds 1024 of them
    // (dropping 16). The list has room for 64 events: it keeps the first 32 `[0x90, 60, 100]`
    // and the first 32 `[0x91, 64, 127]`, and drops 1024 - 64 = 960. Total dropped: 976.
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert_eq!(
        stdout.trim(),
        "allocations=0 kept=64 dropped=976 from_buffer=32 from_string=32 on_sample_5=64"
    );
}
