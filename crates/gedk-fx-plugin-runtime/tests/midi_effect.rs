//! A MIDI effect at the seam of a host: a device with no audio bus that reads MIDI and
//! sends MIDI. The host calls `Device::process_buses` and reads the list of the block.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use gedk_fx_plugin_runtime::{
    BusLayoutSpec, Device, EffectSpec, Engine, MidiEvent, MidiEventData, MidiIoConfig,
    MidiOutEvent, MidiOutList, NativeDsp, ParamKind, ParamScale, ParamSpec, PluginFeature,
    ProcessContext, TransportInfo, new_link,
};

#[path = "common/alloc_tracker.rs"]
mod alloc_tracker;

use alloc_tracker::AllocScope;

/// The messages that each list of the test device holds in one span.
const DEVICE_ROOM: usize = 512;

/// A MIDI effect with no audio bus. It sends each note `Copies` times: copy `n` is the
/// note moved up by `n` octaves. It sends each other message as it is. Its own lists have
/// a fixed room, so it never allocates in a block: it drops a message that finds no room
/// and counts it, as a device that gedk generates does.
struct NoteCopiesDsp {
    copies: f64,
    received: Vec<[u8; 3]>,
    sent: Vec<[u8; 3]>,
    dropped: u32,
}

impl NativeDsp for NoteCopiesDsp {
    const NUM_INPUTS: usize = 0;
    const NUM_OUTPUTS: usize = 0;
    const NUM_PARAMS: usize = 1;
    const NUM_METERS: usize = 0;
    const NUM_DISPLAY_BUFFERS: usize = 0;
    const IS_INSTRUMENT: bool = true;

    fn new() -> Self {
        Self {
            copies: 1.0,
            received: Vec::with_capacity(DEVICE_ROOM),
            sent: Vec::with_capacity(DEVICE_ROOM),
            dropped: 0,
        }
    }
    fn set_voice_seed(&mut self, _: u32) {}
    fn init(&mut self, _: f64) {}
    fn reset(&mut self) {
        self.received.clear();
        self.sent.clear();
        self.dropped = 0;
    }
    fn set_param(&mut self, index: usize, value: f64) {
        if index == 0 {
            self.copies = value;
        }
    }
    fn get_param(&self, index: usize) -> f64 {
        if index == 0 { self.copies } else { 0.0 }
    }
    fn apply_sliders(&mut self) {}
    fn set_transport(&mut self, _: f64, _: i32, _: f64, _: f64, _: i32, _: i32) {}
    fn push_midi_short(&mut self, _: u32, status: u8, data1: u8, data2: u8) {
        if self.received.len() < DEVICE_ROOM {
            self.received.push([status, data1, data2]);
        } else {
            self.dropped += 1;
        }
    }
    fn push_midi_sysex(&mut self, _: u32, _: &[u8]) {}
    fn drain_midi_out(&mut self, f: &mut dyn FnMut(u32, &[u8])) {
        for message in &self.sent {
            f(0, message);
        }
        self.sent.clear();
    }
    fn take_midi_dropped(&mut self) -> u32 {
        std::mem::take(&mut self.dropped)
    }
    fn load_resource_bytes(&mut self, _: &str, _: &[u8]) {}
    fn load_audio_resource(&mut self, _: &str, _: usize, _: f64, _: &[f64]) {}
    fn set_gmem(&mut self, _: Option<Arc<Vec<AtomicU64>>>) {}
    fn begin_block(&mut self, _: usize) {
        let copies = self.copies as u8;
        for &[status, data1, data2] in &self.received {
            let is_note = matches!(status & 0xF0, 0x80 | 0x90);
            for copy in 1..=if is_note { copies } else { 1 } {
                let data1 = if is_note { data1 + 12 * copy } else { data1 };
                if self.sent.len() < DEVICE_ROOM {
                    self.sent.push([status, data1, data2]);
                } else {
                    self.dropped += 1;
                }
            }
        }
        self.received.clear();
    }
    fn process_sample(&mut self, _: &[f64], _: &mut [f64]) {}
    fn process_block(&mut self, _: &[&[f64]], _: &mut [&mut [f64]], frames: usize) {
        self.begin_block(frames);
    }
    fn read_meter(&self, _: usize) -> f64 {
        0.0
    }
    fn write_meter(&mut self, _: usize, _: f64) {}
    fn display_buffer(&self, _: usize) -> &[f64] {
        &[]
    }
    fn pdc_delay(&self) -> f64 {
        0.0
    }
    fn ext_tail_size(&self) -> f64 {
        0.0
    }
    fn serialize_save(&mut self) -> Vec<f64> {
        Vec::new()
    }
    fn serialize_load(&mut self, _: &[f64]) {}
}

struct NoteCopiesSpec;

impl EffectSpec for NoteCopiesSpec {
    type Dsp = NoteCopiesDsp;
    const NAME: &'static str = "Note Copies";
    const VENDOR: &'static str = "gedk";
    const VERSION: &'static str = "0.1.0";
    const DESCRIPTION: &'static str = "A MIDI effect with no audio bus";
    const CLAP_ID: &'static str = "test.note.copies";
    const LV2_URI: &'static str = "urn:test:note-copies";
    const VST3_CLASS_ID: [u8; 16] = *b"NoteCopiesTestV1";
    const FEATURES: &'static [PluginFeature] = &[PluginFeature::NoteEffect];
    const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[];
    const PARAMS: &'static [ParamSpec] = &[ParamSpec {
        number: 1,
        name: "Copies",
        label: "Copies",
        kind: ParamKind::Continuous,
        default: 1.0,
        min: 1.0,
        max: 4.0,
        step: 1.0,
        choices: &[],
        scale: ParamScale::Linear,
        hidden: false,
        unit: "",
        midi_cc: None,
        smooth_ms: 0.0,
    }];
    const MIDI_INPUT: MidiIoConfig = MidiIoConfig::Full;
    const MIDI_OUTPUT: MidiIoConfig = MidiIoConfig::Full;
}

const BLOCK: usize = 256;

/// A MIDI effect that a host holds as a device, prepared for blocks of [`BLOCK`] frames.
fn midi_effect(copies: f64) -> Box<dyn Device> {
    let mut device: Box<dyn Device> =
        Box::new(Engine::<NoteCopiesSpec>::new(new_link::<NoteCopiesSpec>()));
    device.prepare(48_000.0, BLOCK);
    device.set_param(0, copies);
    device
}

fn note_on(sample_offset: u32, key: u8) -> MidiEvent {
    MidiEvent {
        sample_offset,
        data: MidiEventData::NoteOn {
            channel: 0,
            key,
            velocity: 1.0,
        },
    }
}

fn note_off(sample_offset: u32, key: u8) -> MidiEvent {
    MidiEvent {
        sample_offset,
        data: MidiEventData::NoteOff {
            channel: 0,
            key,
            velocity: 0.0,
        },
    }
}

/// Runs one block of [`BLOCK`] frames with no audio bus, as a host does for a MIDI effect.
fn run_block(device: &mut dyn Device, midi_in: &[MidiEvent], midi_out: &mut MidiOutList) {
    let mut ctx = ProcessContext {
        input_buses: &[],
        output_buses: &mut [],
        frames: BLOCK,
        transport: TransportInfo::default(),
        midi_in,
        midi_out,
        param_changes: &[],
    };
    device.process_buses(&mut ctx);
}

/// What a device sent: the sample and the three bytes of each message.
fn sent(midi_out: &[MidiOutEvent]) -> Vec<(u32, [u8; 3])> {
    midi_out
        .iter()
        .map(|event| {
            let bytes = event.bytes.as_slice();
            (event.sample_offset, [bytes[0], bytes[1], bytes[2]])
        })
        .collect()
}

#[test]
fn a_note_that_starts_where_another_ends_leaves_a_midi_effect_on_that_sample() {
    let mut device = midi_effect(1.0);
    let mut midi_out = MidiOutList::with_capacity(16);

    let midi_in = [note_on(0, 60), note_off(100, 60), note_on(100, 62)];
    run_block(device.as_mut(), &midi_in, &mut midi_out);

    assert_eq!(
        sent(&midi_out),
        [
            (0, [0x90, 72, 127]),
            (100, [0x80, 72, 0]),
            (100, [0x90, 74, 127]),
        ]
    );
}

#[test]
fn a_midi_effect_takes_one_note_end_and_17_note_starts_on_one_sample_with_no_allocation() {
    let mut device = midi_effect(1.0);
    let mut midi_out = MidiOutList::with_capacity(64);

    let mut midi_in = vec![note_on(0, 40), note_off(100, 40)];
    midi_in.extend((0..17).map(|n| note_on(100, 41 + n)));

    let scope = AllocScope::enter();
    run_block(device.as_mut(), &midi_in, &mut midi_out);
    let allocations = scope.count();
    drop(scope);

    assert_eq!(allocations, 0, "the block allocated on the audio thread");
    assert_eq!(midi_out.len(), 19);
    assert!(
        midi_out[1..].iter().all(|event| event.sample_offset == 100),
        "each event of sample 100 leaves on sample 100"
    );
}

#[test]
fn a_note_end_reaches_a_midi_effect_while_the_sustain_pedal_is_down() {
    let mut device = midi_effect(1.0);
    let mut midi_out = MidiOutList::with_capacity(16);

    let pedal_down = MidiEvent {
        sample_offset: 0,
        data: MidiEventData::ControlChange {
            channel: 0,
            cc: 64,
            value: 1.0,
        },
    };
    let midi_in = [pedal_down, note_on(0, 60), note_off(10, 60)];
    run_block(device.as_mut(), &midi_in, &mut midi_out);

    // The instrument after the effect holds the note. The effect passes the pedal and
    // the note end on, each on its sample.
    assert_eq!(
        sent(&midi_out),
        [
            (0, [0xB0, 64, 127]),
            (0, [0x90, 72, 127]),
            (10, [0x80, 72, 0]),
        ]
    );
}

#[test]
fn a_midi_effect_that_sends_more_than_the_list_holds_keeps_the_first_events_and_counts_the_rest() {
    // 20 notes start on 20 samples, and the device sends each one twice: 40 events for a
    // list with room for 32.
    let mut device = midi_effect(2.0);
    let mut midi_out = MidiOutList::with_capacity(32);
    let midi_in: Vec<MidiEvent> = (0..20).map(|n| note_on(n * 10, 40 + n as u8)).collect();

    let scope = AllocScope::enter();
    run_block(device.as_mut(), &midi_in, &mut midi_out);
    let allocations = scope.count();
    drop(scope);

    assert_eq!(allocations, 0, "the block allocated on the audio thread");
    assert_eq!(
        midi_out.capacity(),
        32,
        "the list of the host keeps its size"
    );
    assert_eq!(
        midi_out.dropped(),
        8,
        "the host reads how many events found no room"
    );

    // The first 32 events, in the order in which the device sent them: both copies of
    // each of the first 16 notes.
    let expected: Vec<(u32, [u8; 3])> = (0..16u8)
        .flat_map(|n| {
            let frame = u32::from(n) * 10;
            [
                (frame, [0x90, 40 + n + 12, 127]),
                (frame, [0x90, 40 + n + 24, 127]),
            ]
        })
        .collect();
    assert_eq!(sent(&midi_out), expected);

    // The host empties the list for the next block. The count starts again.
    midi_out.clear();
    assert_eq!(midi_out.dropped(), 0);
    run_block(device.as_mut(), &[note_on(5, 60)], &mut midi_out);
    assert_eq!(
        sent(&midi_out),
        [(5, [0x90, 72, 127]), (5, [0x90, 84, 127])]
    );
    assert_eq!(midi_out.dropped(), 0);
}

#[test]
fn a_list_of_a_fixed_size_drops_a_message_that_needs_memory_of_its_own() {
    let mut list = MidiOutList::with_capacity(4);
    let short_sysex = [0xF0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 0xF7];
    let long_sysex = [
        0xF0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 0xF7,
    ];

    let scope = AllocScope::enter();
    let kept_short = list.push(0, &short_sysex);
    let kept_long = list.push(3, &long_sysex);
    let allocations = scope.count();
    drop(scope);

    assert_eq!(allocations, 0);
    assert!(kept_short, "a message of 16 bytes has room in the event");
    assert!(!kept_long, "a message of 17 bytes needs memory of its own");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].bytes, short_sysex);
    assert_eq!(list.dropped(), 1);

    // A list that grows keeps the long message, and it allocates for it.
    let mut growing = MidiOutList::growing(0);
    assert!(growing.push(3, &long_sysex));
    assert_eq!(growing[0].bytes, long_sysex);
    assert_eq!(growing.dropped(), 0);
}

#[test]
fn a_midi_effect_takes_more_events_than_any_list_of_the_runtime_holds_with_no_allocation() {
    // 600 notes start in one block of 256 frames, two or three on each frame.
    let mut device = midi_effect(1.0);
    let mut midi_out = MidiOutList::with_capacity(1024);
    let midi_in: Vec<MidiEvent> = (0..600u32)
        .map(|n| note_on(n * 256 / 600, (n % 100) as u8))
        .collect();

    let scope = AllocScope::enter();
    run_block(device.as_mut(), &midi_in, &mut midi_out);
    let allocations = scope.count();
    drop(scope);

    assert_eq!(allocations, 0, "the block allocated on the audio thread");
    assert_eq!(midi_out.dropped(), 0);
    let expected: Vec<(u32, [u8; 3])> = (0..600u32)
        .map(|n| (n * 256 / 600, [0x90, (n % 100) as u8 + 12, 127]))
        .collect();
    assert_eq!(sent(&midi_out), expected);
}

#[test]
fn events_that_the_host_gives_out_of_order_reach_a_midi_effect_in_the_order_of_their_samples() {
    let mut device = midi_effect(1.0);
    let mut midi_out = MidiOutList::with_capacity(16);

    let midi_in = [
        note_on(200, 61),
        note_on(10, 60),
        note_off(200, 60),
        note_on(10, 62),
    ];
    run_block(device.as_mut(), &midi_in, &mut midi_out);

    // The events of one sample keep the order of the list.
    assert_eq!(
        sent(&midi_out),
        [
            (10, [0x90, 72, 127]),
            (10, [0x90, 74, 127]),
            (200, [0x90, 73, 127]),
            (200, [0x80, 72, 0]),
        ]
    );
}

#[test]
fn the_host_reads_the_count_of_the_messages_that_found_no_room_in_the_device() {
    // 600 notes start on one sample. The device holds 512 messages of one sample.
    let mut device = midi_effect(1.0);
    let mut midi_out = MidiOutList::with_capacity(1024);
    let midi_in: Vec<MidiEvent> = (0..600u32).map(|n| note_on(7, (n % 100) as u8)).collect();

    let scope = AllocScope::enter();
    run_block(device.as_mut(), &midi_in, &mut midi_out);
    let allocations = scope.count();
    drop(scope);

    assert_eq!(allocations, 0, "the block allocated on the audio thread");
    assert_eq!(midi_out.len(), 512);
    assert_eq!(midi_out.dropped(), 88);
}

#[test]
fn a_block_of_more_frames_than_the_device_prepared_for_keeps_each_event_on_its_sample() {
    // The engine runs 700 frames as three runs of 256 frames at most.
    let mut device = midi_effect(1.0);
    let mut midi_out = MidiOutList::with_capacity(16);
    let midi_in = [
        note_on(10, 60),
        note_off(300, 60),
        note_on(300, 62),
        note_on(699, 64),
    ];

    let mut ctx = ProcessContext {
        input_buses: &[],
        output_buses: &mut [],
        frames: 700,
        transport: TransportInfo::default(),
        midi_in: &midi_in,
        midi_out: &mut midi_out,
        param_changes: &[],
    };
    device.process_buses(&mut ctx);

    assert_eq!(
        sent(&midi_out),
        [
            (10, [0x90, 72, 127]),
            (300, [0x80, 72, 0]),
            (300, [0x90, 74, 127]),
            (699, [0x90, 76, 127]),
        ]
    );
}

#[test]
fn a_midi_effect_keeps_one_voice_when_the_host_asks_for_more() {
    let mut device = midi_effect(1.0);
    device.set_max_voices(8);
    assert_eq!(device.max_voices(), 1);
    let mut midi_out = MidiOutList::with_capacity(16);

    // Two notes end on one sample, the later note first. A device with voices sends the
    // note ends in the order of its voices.
    let midi_in = [
        note_on(0, 60),
        note_on(0, 62),
        note_off(10, 62),
        note_off(10, 60),
    ];
    run_block(device.as_mut(), &midi_in, &mut midi_out);

    assert_eq!(
        sent(&midi_out),
        [
            (0, [0x90, 72, 127]),
            (0, [0x90, 74, 127]),
            (10, [0x80, 74, 0]),
            (10, [0x80, 72, 0]),
        ]
    );
}

#[test]
fn a_note_end_reaches_a_midi_effect_under_the_pedal_when_the_host_asks_for_more_voices() {
    let mut device = midi_effect(1.0);
    device.set_max_voices(8);
    let mut midi_out = MidiOutList::with_capacity(16);

    let pedal_down = MidiEvent {
        sample_offset: 0,
        data: MidiEventData::ControlChange {
            channel: 0,
            cc: 64,
            value: 1.0,
        },
    };
    let midi_in = [pedal_down, note_on(0, 60), note_off(10, 60)];
    run_block(device.as_mut(), &midi_in, &mut midi_out);

    assert_eq!(
        sent(&midi_out),
        [
            (0, [0xB0, 64, 127]),
            (0, [0x90, 72, 127]),
            (10, [0x80, 72, 0]),
        ]
    );
}

#[test]
fn a_long_list_out_of_order_costs_a_bounded_pass_and_counts_the_events_past_its_limit() {
    // 16,384 events in a block of 1,024 frames, from the last sample back to the first:
    // 16 events on each sample. The engine puts the first 1,024 events of the list into
    // the order of their samples. It drops the rest and counts them.
    let mut device = midi_effect(1.0);
    let mut midi_out = MidiOutList::with_capacity(2048);
    let event = |n: u32| (1023 - n / 16, (n % 100) as u8);
    let midi_in: Vec<MidiEvent> = (0..16_384u32)
        .map(|n| note_on(event(n).0, event(n).1))
        .collect();

    let scope = AllocScope::enter();
    let mut ctx = ProcessContext {
        input_buses: &[],
        output_buses: &mut [],
        frames: 1024,
        transport: TransportInfo::default(),
        midi_in: &midi_in,
        midi_out: &mut midi_out,
        param_changes: &[],
    };
    device.process_buses(&mut ctx);
    let allocations = scope.count();
    drop(scope);

    assert_eq!(allocations, 0, "the block allocated on the audio thread");
    assert_eq!(midi_out.dropped(), 16_384 - 1024);
    // The first 1,024 events of the list are those of the samples 960 to 1023. They leave
    // in the order of their samples, and the events of one sample keep the order of the list.
    let mut expected: Vec<(u32, [u8; 3])> = (0..1024u32)
        .map(|n| (event(n).0, [0x90, event(n).1 + 12, 127]))
        .collect();
    expected.sort_by_key(|&(sample, _)| sample);
    assert_eq!(sent(&midi_out), expected);
}

#[test]
fn engine_run_reports_the_count_of_the_dropped_messages() {
    // The path of a plug-in: `Engine::run` holds the MIDI of the run in a list of its own.
    // A NoteOn leaves on sample 0. Sample 5 then has 512 control changes and the NoteOff,
    // and the device holds 512 messages of one sample, so it drops the NoteOff.
    let mut engine = Engine::<NoteCopiesSpec>::new(new_link::<NoteCopiesSpec>());
    engine.prepare(48_000.0, BLOCK);
    engine.push_midi_event(note_on(0, 60));
    for n in 0..512u32 {
        engine.push_midi_event(MidiEvent {
            sample_offset: 5,
            data: MidiEventData::ControlChange {
                channel: 0,
                cc: 20,
                value: f64::from(n % 128) / 127.0,
            },
        });
    }
    engine.push_midi_event(note_off(5, 60));

    engine.run(BLOCK);

    let last = engine.last_midi_out();
    assert_eq!(last.len(), 513, "the NoteOn and the 512 control changes");
    assert_eq!(last[0].bytes, [0x90, 72, 127]);
    assert!(last[1..].iter().all(|event| event.bytes[0] == 0xB0));
    assert_eq!(
        engine.last_midi_dropped(),
        1,
        "the run reports the lost NoteOff"
    );

    engine.run(BLOCK);
    assert_eq!(
        engine.last_midi_dropped(),
        0,
        "the count is that of the last run"
    );
}
