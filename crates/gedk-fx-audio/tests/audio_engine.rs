use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use gedk_fx_audio::{
    AtomicMetrics, AudioCallbacks, AudioError, AudioProcessor, AudioStreamConfig, DummyAudioDriver,
    HOST_SCOPE_LEN, IoMetrics, MidiInputPort, ParsedMidiMessage, PassthroughProcessor,
    RawMidiMessage, RealtimeAudioEngine, RouterControls, SignalRouter, SignalSource, WavClip,
    db_to_linear, discard_late_live_input, handle_hardware_midi_message, list_audio_devices,
    list_midi_inputs, parse_midi_message,
};

fn encode_pcm16_wav(sample_rate: u32, left: &[f32], right: &[f32]) -> Vec<u8> {
    let frames = left.len();
    let channels = 2u16;
    let bits_per_sample = 16u16;
    let byte_rate = sample_rate * u32::from(channels) * u32::from(bits_per_sample / 8);
    let block_align = channels * (bits_per_sample / 8);
    let data_bytes = (frames * usize::from(block_align)) as u32;
    let riff_size = 36 + data_bytes;

    let mut out = Vec::with_capacity((44 + data_bytes) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..frames {
        let l = (left[i].clamp(-1.0, 1.0) * 32767.0).round() as i16;
        let r = (right[i].clamp(-1.0, 1.0) * 32767.0).round() as i16;
        out.extend_from_slice(&l.to_le_bytes());
        out.extend_from_slice(&r.to_le_bytes());
    }
    out
}

fn encode_float32_wav(sample_rate: u32, mono: &[f32]) -> Vec<u8> {
    let data_bytes = (mono.len() * 4) as u32;
    let riff_size = 36 + data_bytes;
    let mut out = Vec::with_capacity((44 + data_bytes) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 4).to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in mono {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

struct GainProcessor {
    gain: f32,
    events_seen: Arc<AtomicUsize>,
}

impl AudioProcessor for GainProcessor {
    type Event = RawMidiMessage;
    type OutEvent = u32;

    fn num_inputs(&self) -> usize {
        2
    }

    fn num_outputs(&self) -> usize {
        2
    }

    fn process_block(
        &mut self,
        inputs: &[&[f32]],
        outputs: &mut [&mut [f32]],
        frames: usize,
        in_events: &[Self::Event],
        out_events: &mut [Self::OutEvent],
    ) -> Result<usize, AudioError> {
        self.events_seen
            .fetch_add(in_events.len(), Ordering::Relaxed);
        for (ch, out) in outputs.iter_mut().enumerate() {
            for i in 0..frames {
                let s = inputs
                    .get(ch)
                    .and_then(|b| b.get(i))
                    .copied()
                    .unwrap_or(0.0);
                out[i] = s * self.gain;
            }
        }
        let mut written = 0;
        for ev in in_events {
            if written < out_events.len() {
                out_events[written] = u32::from(ev.data[1]);
                written += 1;
            }
        }
        Ok(written)
    }
}

#[test]
fn device_enumeration_is_safe_and_invalid_device_returns_audio_error() {
    let audio = list_audio_devices();
    let midi = list_midi_inputs();
    let _ = (audio.inputs.len(), audio.outputs.len(), midi.len());

    let bad = RealtimeAudioEngine::<PassthroughProcessor>::start(AudioStreamConfig {
        output_device: Some("__gedk_fx_audio_nonexistent_device__".into()),
        ..AudioStreamConfig::default()
    });
    assert!(matches!(bad, Err(AudioError::AudioDevice(_))));
}

#[test]
fn start_with_callbacks_returns_the_setup_error_and_calls_no_stream_error_callback() {
    let stream_errors = Arc::new(AtomicUsize::new(0));
    let counted = stream_errors.clone();
    let callbacks = AudioCallbacks {
        on_midi_cc: None,
        on_stream_error: Some(Arc::new(move |_error| {
            counted.fetch_add(1, Ordering::Relaxed);
        })),
    };

    let bad = RealtimeAudioEngine::<PassthroughProcessor>::start_with_callbacks(
        AudioStreamConfig {
            output_device: Some("__gedk_fx_audio_nonexistent_device__".into()),
            ..AudioStreamConfig::default()
        },
        callbacks,
    );

    assert!(matches!(bad, Err(AudioError::AudioDevice(_))));
    assert_eq!(stream_errors.load(Ordering::Relaxed), 0);
    assert_eq!(
        AudioError::StreamFailed("output stream: gone".into()).to_string(),
        "audio stream failed: output stream: gone"
    );
}

#[test]
fn midi_input_port_reports_a_port_that_does_not_exist() {
    let opened = MidiInputPort::open("gedk-fx-audio-test", "__gedk_fx_audio_nonexistent_port__", |_| {});

    match opened {
        Err(AudioError::MidiDevice(message)) => {
            // A machine with no MIDI system fails before it looks for the port.
            assert!(
                message.contains("__gedk_fx_audio_nonexistent_port__")
                    || message.contains("failed to initialize MIDI input"),
                "{message}"
            );
        }
        Err(other) => panic!("unexpected error: {other}"),
        Ok(port) => panic!("opened a port that does not exist: {}", port.name()),
    }
}

#[test]
fn late_live_input_is_dropped_and_the_newest_frames_stay() {
    let (mut tx, mut rx) = rtrb::RingBuffer::<f32>::new(64);
    // Six stereo frames wait: (1, 2), (3, 4) and so on up to (11, 12).
    for value in 1..=12 {
        tx.push(value as f32).unwrap();
    }

    // The callback wants two frames, and one more frame may wait.
    assert_eq!(discard_late_live_input(&mut rx, 2, 1), 3);
    let kept: Vec<f32> = std::iter::from_fn(|| rx.pop().ok()).collect();
    assert_eq!(kept, [7.0, 8.0, 9.0, 10.0, 11.0, 12.0]);

    // Input that is not late stays whole, and an odd sample never splits a frame.
    for value in 1..=7 {
        tx.push(value as f32).unwrap();
    }
    assert_eq!(discard_late_live_input(&mut rx, 2, 1), 0);
    assert_eq!(rx.slots(), 7);
    assert_eq!(discard_late_live_input(&mut rx, 1, 1), 1);
    assert_eq!(rx.pop().unwrap(), 3.0);
}

#[test]
fn wav_clip_decodes_resamples_and_rejects_corrupt_payloads() {
    let left = [0.0f32, 0.5, -0.5, 0.25];
    let right = [0.25f32, -0.25, 0.75, -0.75];
    let clip = WavClip::decode_bytes(&encode_pcm16_wav(48_000, &left, &right)).expect("pcm16");
    assert_eq!(clip.sample_rate, 48_000);
    assert_eq!(clip.source_channels, 2);
    assert_eq!(clip.frames(), 4);
    for i in 0..4 {
        assert!((clip.sample(0, i) - left[i]).abs() < 1e-4);
        assert!((clip.sample(1, i) - right[i]).abs() < 1e-4);
    }

    // Float32 mono decodes into both stereo channels with exact precision.
    let mono = [0.25f32, 0.75, -0.25, -0.75];
    let fclip = WavClip::decode_bytes(&encode_float32_wav(24_000, &mono)).expect("f32");
    assert_eq!(fclip.sample_rate, 24_000);
    assert_eq!(fclip.source_channels, 1);
    assert_eq!(fclip.frames(), 4);
    for (i, &v) in mono.iter().enumerate() {
        assert!((fclip.sample(0, i) - v).abs() < 1e-6);
        assert!((fclip.sample(1, i) - v).abs() < 1e-6);
    }

    // Upsampling 24 kHz -> 48 kHz (ratio 0.5): check linear midpoints and clamped end sample.
    let upsampled = fclip.resample_to(48_000.0);
    assert_eq!(upsampled.sample_rate, 48_000);
    assert_eq!(upsampled.frames(), 8);
    let expected_up = [0.25f32, 0.5, 0.75, 0.25, -0.25, -0.5, -0.75, -0.75];
    for (i, &want) in expected_up.iter().enumerate() {
        assert!(
            (upsampled.sample(0, i) - want).abs() < 1e-6,
            "upsample ch0[{i}]: expected {want}, got {}",
            upsampled.sample(0, i)
        );
        assert!(
            (upsampled.sample(1, i) - want).abs() < 1e-6,
            "upsample ch1[{i}]: expected {want}, got {}",
            upsampled.sample(1, i)
        );
    }

    // Downsampling stereo 48 kHz -> 32 kHz (ratio 1.5) and 24 kHz (ratio 2.0).
    let ds_l = [0.0f32, 0.2, 0.4, 0.6, 0.8, 1.0];
    let ds_r = [1.0f32, 0.6, 0.2, -0.2, -0.6, -1.0];
    let ds_clip = WavClip::decode_bytes(&encode_pcm16_wav(48_000, &ds_l, &ds_r)).expect("ds pcm16");

    let down_32k = ds_clip.resample_to(32_000.0);
    assert_eq!(down_32k.sample_rate, 32_000);
    assert_eq!(down_32k.frames(), 4);
    let want_32k_l = [0.0f32, 0.3, 0.6, 0.9];
    let want_32k_r = [1.0f32, 0.4, -0.2, -0.8];
    for i in 0..4 {
        assert!(
            (down_32k.sample(0, i) - want_32k_l[i]).abs() < 2e-4,
            "32k ch0[{i}]: expected {}, got {}",
            want_32k_l[i],
            down_32k.sample(0, i)
        );
        assert!(
            (down_32k.sample(1, i) - want_32k_r[i]).abs() < 2e-4,
            "32k ch1[{i}]: expected {}, got {}",
            want_32k_r[i],
            down_32k.sample(1, i)
        );
    }

    let down_24k = ds_clip.resample_to(24_000.0);
    assert_eq!(down_24k.sample_rate, 24_000);
    assert_eq!(down_24k.frames(), 3);
    let want_24k_l = [0.0f32, 0.4, 0.8];
    let want_24k_r = [1.0f32, 0.2, -0.6];
    for i in 0..3 {
        assert!((down_24k.sample(0, i) - want_24k_l[i]).abs() < 2e-4);
        assert!((down_24k.sample(1, i) - want_24k_r[i]).abs() < 2e-4);
    }

    // Same-rate resampling returns identical samples.
    let same = fclip.resample_to(24_000.0);
    assert_eq!(same.left(), fclip.left());
    assert_eq!(same.right(), fclip.right());

    // Invalid payloads are rejected.
    assert!(matches!(
        WavClip::decode_bytes(b"NOPE"),
        Err(AudioError::InvalidWav(_))
    ));
    assert!(matches!(
        WavClip::decode_bytes(b"RIFF\x04\x00\x00\x00WAVE"),
        Err(AudioError::InvalidWav(_))
    ));
}

#[test]
fn signal_router_db_sources_and_bypass_crossfade() {
    assert_eq!(db_to_linear(0.0), 1.0);
    assert_eq!(db_to_linear(-130.0), 0.0);
    assert!((db_to_linear(-6.0206) - 0.5).abs() < 1e-3);

    let mut router = SignalRouter::new(48_000.0);
    router.set_source(SignalSource::Impulse {
        interval_secs: 10.0 / 48_000.0,
        gain_db: 0.0,
    });
    let mut in_l = [0.0f32; 30];
    let mut in_r = [0.0f32; 30];
    router.fill_input(None, &mut in_l, &mut in_r, 30);
    assert_eq!(in_l[0], 1.0);
    assert_eq!(in_l[10], 1.0);
    assert_eq!(in_l[20], 1.0);
    assert_eq!(in_l[1], 0.0);

    let dry = [1.0f32; 300];
    let wet = [0.0f32; 300];
    let mut out_l = [0.0f32; 300];
    let mut out_r = [0.0f32; 300];
    router.set_controls(RouterControls {
        bypass: true,
        ..RouterControls::default()
    });
    router.apply_post_mix(&dry, &dry, &wet, &wet, &mut out_l, &mut out_r, 300);
    assert!(out_l[0] < 0.05);
    assert!((out_l[299] - 1.0).abs() < 1e-5);
}

#[test]
fn midi_parsing_and_hardware_callback_dispatch() {
    assert_eq!(
        parse_midi_message(&[0x92, 60, 127], 12),
        Some(ParsedMidiMessage::NoteOn {
            channel: 2,
            key: 60,
            velocity: 1.0,
            sample_offset: 12,
        })
    );
    assert_eq!(
        parse_midi_message(&[0x92, 60, 0], 4),
        Some(ParsedMidiMessage::NoteOff {
            channel: 2,
            key: 60,
            velocity: 0.0,
            sample_offset: 4,
        })
    );
    assert_eq!(
        parse_midi_message(&[0xB1, 74, 127], 0),
        Some(ParsedMidiMessage::ControlChange {
            channel: 1,
            cc: 74,
            value: 1.0,
            sample_offset: 0,
        })
    );
    match parse_midi_message(&[0xE0, 0x00, 0x40], 0) {
        Some(ParsedMidiMessage::PitchBend {
            channel: 0, value, ..
        }) => {
            assert!(
                value.abs() < 1e-3,
                "center pitch bend should be ~0, got {value}"
            );
        }
        other => panic!("unexpected pitch bend parse: {other:?}"),
    }

    let (mut tx, mut rx) = rtrb::RingBuffer::<RawMidiMessage>::new(8);
    let cc_hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = cc_hits.clone();
    let cb: gedk_fx_audio::MidiCcCallback = Arc::new(move |cc, val| {
        assert_eq!(cc, 74);
        assert!((val - (64.0 / 127.0)).abs() < 1e-6);
        hits_clone.fetch_add(1, Ordering::Relaxed);
    });

    handle_hardware_midi_message(&[0xB3, 74, 64], &mut tx, Some(&cb));
    handle_hardware_midi_message(&[0x90, 64, 100], &mut tx, Some(&cb));

    assert_eq!(cc_hits.load(Ordering::Relaxed), 1);
    assert_eq!(rx.pop().unwrap().data, [0xB3, 74, 64]);
    assert_eq!(rx.pop().unwrap().data, [0x90, 64, 100]);
}

#[test]
fn dummy_driver_swaps_generic_processors_and_publishes_metrics_and_scope() {
    let mut driver = DummyAudioDriver::<GainProcessor>::new(48_000.0, 128);
    let events_seen = Arc::new(AtomicUsize::new(0));
    driver
        .control_mut()
        .swap_processor(Some(GainProcessor {
            gain: 0.5,
            events_seen: events_seen.clone(),
        }))
        .unwrap();
    driver
        .control_mut()
        .set_signal(SignalSource::LiveInput)
        .unwrap();
    driver
        .control_mut()
        .send_event(RawMidiMessage {
            data: [0x90, 60, 100],
            sample_offset: 0,
        })
        .unwrap();

    let inp = vec![0.8f32; 64];
    let out = driver.step_block(Some(&[&inp, &inp]), 64).unwrap();
    assert!((out.channels[0][0] - 0.4).abs() < 1e-6);
    assert_eq!(out.out_events, vec![60]);
    assert_eq!(events_seen.load(Ordering::Relaxed), 1);
    assert_eq!(out.metrics.frames_processed, 64);

    let mut scope = Vec::new();
    driver.control().output_scope(&mut scope);
    assert_eq!(scope.len(), HOST_SCOPE_LEN);
    assert!((scope[HOST_SCOPE_LEN - 1] - 0.4).abs() < 1e-6);

    // Swap out processor and verify retirement occurs on control thread.
    driver.control_mut().swap_processor(None).unwrap();
    let _ = driver.step_block(Some(&[&inp, &inp]), 32).unwrap();
    let retired = driver.control_mut().drain_retired_processors();
    assert_eq!(retired.len(), 1);

    // AtomicMetrics direct round-trip.
    let metrics = AtomicMetrics::new();
    let expected = IoMetrics {
        input_peak: [0.5, 0.4],
        input_rms: [0.3, 0.25],
        output_peak: [0.8, 0.7],
        output_rms: [0.5, 0.45],
        frames_processed: 512,
    };
    metrics.store(expected);
    assert_eq!(metrics.load(), expected);
}

struct LoggedProcessor {
    tag: &'static str,
    log: Arc<Mutex<Vec<&'static str>>>,
}

impl Drop for LoggedProcessor {
    fn drop(&mut self) {
        self.log.lock().unwrap().push(self.tag);
    }
}

impl AudioProcessor for LoggedProcessor {
    type Event = RawMidiMessage;
    type OutEvent = ();

    fn num_inputs(&self) -> usize {
        2
    }

    fn num_outputs(&self) -> usize {
        2
    }

    fn process_block(
        &mut self,
        inputs: &[&[f32]],
        outputs: &mut [&mut [f32]],
        frames: usize,
        _in_events: &[Self::Event],
        _out_events: &mut [Self::OutEvent],
    ) -> Result<usize, AudioError> {
        for (ch, out) in outputs.iter_mut().enumerate() {
            let src = inputs.get(ch).copied().unwrap_or(&[]);
            for i in 0..frames {
                out[i] = src.get(i).copied().unwrap_or(0.0);
            }
        }
        Ok(0)
    }
}

struct LoggedOwner {
    tag: &'static str,
    id: u32,
    log: Arc<Mutex<Vec<&'static str>>>,
}

impl Drop for LoggedOwner {
    fn drop(&mut self) {
        self.log.lock().unwrap().push(self.tag);
    }
}

#[test]
fn paired_owner_drops_processor_strictly_before_owner_on_retire_and_driver_drop() {
    let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let mut driver = DummyAudioDriver::<LoggedProcessor, LoggedOwner>::new(48_000.0, 64);
    assert!(driver.control().active_owner().is_none());

    driver
        .control_mut()
        .swap_processor_with_owner(
            Some(LoggedProcessor {
                tag: "p1",
                log: log.clone(),
            }),
            Some(LoggedOwner {
                tag: "o1",
                id: 1,
                log: log.clone(),
            }),
        )
        .unwrap();
    assert_eq!(driver.control().active_owner().map(|o| o.id), Some(1));
    driver.control_mut().active_owner_mut().unwrap().id = 10;
    assert_eq!(driver.control().active_owner().map(|o| o.id), Some(10));

    driver.step_block(None, 64).unwrap();
    assert!(log.lock().unwrap().is_empty());

    // Swap to (p2, o2), step so p1 retires, then drain on control thread.
    driver
        .control_mut()
        .swap_processor_with_owner(
            Some(LoggedProcessor {
                tag: "p2",
                log: log.clone(),
            }),
            Some(LoggedOwner {
                tag: "o2",
                id: 2,
                log: log.clone(),
            }),
        )
        .unwrap();
    assert_eq!(driver.control().active_owner().map(|o| o.id), Some(2));
    driver.step_block(None, 64).unwrap();
    // Neither p1 nor o1 may be dropped on the audio thread.
    assert!(log.lock().unwrap().is_empty());

    driver.control_mut().drain_retired();
    assert_eq!(*log.lock().unwrap(), vec!["p1", "o1"]);

    // Queue (p3, o3) and swap to (p4, o4) with p2 retired-but-undrained and p4 queued-but-unprocessed,
    // then drop the driver directly without draining.
    driver
        .control_mut()
        .swap_processor_with_owner(
            Some(LoggedProcessor {
                tag: "p3",
                log: log.clone(),
            }),
            Some(LoggedOwner {
                tag: "o3",
                id: 3,
                log: log.clone(),
            }),
        )
        .unwrap();
    driver.step_block(None, 64).unwrap();
    driver
        .control_mut()
        .swap_processor_with_owner(
            Some(LoggedProcessor {
                tag: "p4",
                log: log.clone(),
            }),
            Some(LoggedOwner {
                tag: "o4",
                id: 4,
                log: log.clone(),
            }),
        )
        .unwrap();
    drop(driver);

    let entries = log.lock().unwrap();
    for (p, o) in [("p1", "o1"), ("p2", "o2"), ("p3", "o3"), ("p4", "o4")] {
        let p_pos = entries
            .iter()
            .position(|&tag| tag == p)
            .unwrap_or_else(|| panic!("missing drop for {p}: {entries:?}"));
        let o_pos = entries
            .iter()
            .position(|&tag| tag == o)
            .unwrap_or_else(|| panic!("missing drop for {o}: {entries:?}"));
        assert!(
            p_pos < o_pos,
            "{p} (pos {p_pos}) must drop strictly before {o} (pos {o_pos}): {entries:?}"
        );
    }
}

#[test]
fn back_to_back_swaps_retire_owners_in_fifo_order_without_premature_drops() {
    let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let mut driver = DummyAudioDriver::<LoggedProcessor, LoggedOwner>::new(48_000.0, 64);

    // Queue three paired swaps and an unload before stepping any block.
    for (p_tag, o_tag, id) in [("p1", "o1", 1), ("p2", "o2", 2), ("p3", "o3", 3)] {
        driver
            .control_mut()
            .swap_processor_with_owner(
                Some(LoggedProcessor {
                    tag: p_tag,
                    log: log.clone(),
                }),
                Some(LoggedOwner {
                    tag: o_tag,
                    id,
                    log: log.clone(),
                }),
            )
            .unwrap();
    }
    driver
        .control_mut()
        .swap_processor_with_owner(None, None)
        .unwrap();
    assert!(driver.control().active_owner().is_none());
    assert!(
        log.lock().unwrap().is_empty(),
        "no premature drops before audio step and drain"
    );

    driver.step_block(None, 64).unwrap();
    assert!(
        log.lock().unwrap().is_empty(),
        "audio thread must not drop retired processors or owners"
    );

    driver.control_mut().drain_retired();
    assert_eq!(
        *log.lock().unwrap(),
        vec!["p1", "o1", "p2", "o2", "p3", "o3"]
    );

    // Mixing an unowned swap_processor with a subsequent owned swap must not prematurely
    // drop the later owner when the unowned processor retires.
    log.lock().unwrap().clear();
    driver
        .control_mut()
        .swap_processor(Some(LoggedProcessor {
            tag: "p_unowned",
            log: log.clone(),
        }))
        .unwrap();
    driver.step_block(None, 64).unwrap();
    driver
        .control_mut()
        .swap_processor_with_owner(
            Some(LoggedProcessor {
                tag: "p4",
                log: log.clone(),
            }),
            Some(LoggedOwner {
                tag: "o4",
                id: 4,
                log: log.clone(),
            }),
        )
        .unwrap();
    driver.step_block(None, 64).unwrap();
    driver.control_mut().drain_retired();
    assert_eq!(*log.lock().unwrap(), vec!["p_unowned"]);
    assert_eq!(driver.control().active_owner().map(|o| o.id), Some(4));

    driver
        .control_mut()
        .swap_processor_with_owner(None, None)
        .unwrap();
    driver.step_block(None, 64).unwrap();
    driver.control_mut().drain_retired();
    assert_eq!(*log.lock().unwrap(), vec!["p_unowned", "p4", "o4"]);
}

#[test]
fn owner_retirement_resynchronizes_after_retire_ring_overflow() {
    struct IndexedProcessor {
        id: usize,
        log: Arc<Mutex<Vec<(char, usize)>>>,
    }
    impl Drop for IndexedProcessor {
        fn drop(&mut self) {
            self.log.lock().unwrap().push(('p', self.id));
        }
    }
    impl AudioProcessor for IndexedProcessor {
        type Event = RawMidiMessage;
        type OutEvent = ();
        fn num_inputs(&self) -> usize {
            2
        }
        fn num_outputs(&self) -> usize {
            2
        }
        fn process_block(
            &mut self,
            _inputs: &[&[f32]],
            outputs: &mut [&mut [f32]],
            frames: usize,
            _in_events: &[Self::Event],
            _out_events: &mut [Self::OutEvent],
        ) -> Result<usize, AudioError> {
            for out in outputs.iter_mut() {
                out[..frames].fill(0.0);
            }
            Ok(0)
        }
    }

    struct IndexedOwner {
        id: usize,
        log: Arc<Mutex<Vec<(char, usize)>>>,
    }
    impl Drop for IndexedOwner {
        fn drop(&mut self) {
            self.log.lock().unwrap().push(('o', self.id));
        }
    }

    let log = Arc::new(Mutex::new(Vec::<(char, usize)>::new()));
    let mut driver = DummyAudioDriver::<IndexedProcessor, IndexedOwner>::new(48_000.0, 64);

    // Swap more than RETIRE_QUEUE_CAP (64) times without draining so the retire ring overflows.
    const BURST: usize = 72;
    for id in 1..=BURST {
        driver
            .control_mut()
            .swap_processor_with_owner(
                Some(IndexedProcessor {
                    id,
                    log: log.clone(),
                }),
                Some(IndexedOwner {
                    id,
                    log: log.clone(),
                }),
            )
            .unwrap();
        driver.step_block(None, 64).unwrap();
    }

    // Drain the first 64 retired processors, then swap out the final active processor so
    // a new retirement arrives and catches up all owners whose processors overflowed.
    driver.control_mut().drain_retired();
    driver
        .control_mut()
        .swap_processor_with_owner(None, None)
        .unwrap();
    driver.step_block(None, 64).unwrap();
    driver.control_mut().drain_retired();

    let entries = log.lock().unwrap();
    for id in 1..=BURST {
        let p_pos = entries
            .iter()
            .position(|&ev| ev == ('p', id))
            .unwrap_or_else(|| panic!("missing processor drop for id {id}"));
        let o_pos = entries
            .iter()
            .position(|&ev| ev == ('o', id))
            .unwrap_or_else(|| panic!("missing owner drop for id {id}"));
        assert!(
            p_pos < o_pos,
            "processor {id} (pos {p_pos}) must drop strictly before owner {id} (pos {o_pos})"
        );
    }
    assert_eq!(entries.len(), BURST * 2);
}

struct ConstantProcessor {
    left: f32,
    right: f32,
    events_seen: Arc<AtomicUsize>,
    out_event_tag: u32,
}

impl AudioProcessor for ConstantProcessor {
    type Event = RawMidiMessage;
    type OutEvent = u32;

    fn num_inputs(&self) -> usize {
        2
    }

    fn num_outputs(&self) -> usize {
        2
    }

    fn process_block(
        &mut self,
        _inputs: &[&[f32]],
        outputs: &mut [&mut [f32]],
        frames: usize,
        in_events: &[Self::Event],
        out_events: &mut [Self::OutEvent],
    ) -> Result<usize, AudioError> {
        self.events_seen
            .fetch_add(in_events.len(), Ordering::Relaxed);
        if let Some(l) = outputs.first_mut() {
            l[..frames].fill(self.left);
        }
        if let Some(r) = outputs.get_mut(1) {
            r[..frames].fill(self.right);
        }
        if !out_events.is_empty() && self.out_event_tag != 0 {
            out_events[0] = self.out_event_tag;
            Ok(1)
        } else {
            Ok(0)
        }
    }
}

#[test]
fn crossfaded_swap_blends_smoothly_across_split_blocks_and_retires_at_sample_64() {
    let mut driver = DummyAudioDriver::<ConstantProcessor>::new(48_000.0, 128);
    let old_events = Arc::new(AtomicUsize::new(0));
    let new_events = Arc::new(AtomicUsize::new(0));

    // Install initial processor emitting +1.0 / -0.5.
    driver
        .control_mut()
        .swap_processor(Some(ConstantProcessor {
            left: 1.0,
            right: -0.5,
            events_seen: old_events.clone(),
            out_event_tag: 11,
        }))
        .unwrap();
    let warm = driver.step_block(None, 32).unwrap();
    assert!(warm.channels[0].iter().all(|&s| (s - 1.0).abs() < 1e-6));
    assert!(warm.channels[1].iter().all(|&s| (s + 0.5).abs() < 1e-6));
    assert_eq!(warm.out_events, vec![11]);

    // Trigger crossfaded swap to new processor emitting -1.0 / +0.75 and send a MIDI event.
    driver
        .control_mut()
        .swap_processor_crossfaded(Some(ConstantProcessor {
            left: -1.0,
            right: 0.75,
            events_seen: new_events.clone(),
            out_event_tag: 22,
        }))
        .unwrap();
    driver
        .control_mut()
        .send_event(RawMidiMessage {
            data: [0x90, 60, 100],
            sample_offset: 0,
        })
        .unwrap();

    // Block 1 (32 frames): blends samples 0..32, must NOT retire old processor yet,
    // events go ONLY to the newly active processor, and retiring out_events are discarded.
    let b1 = driver.step_block(None, 32).unwrap();
    assert_eq!(old_events.load(Ordering::Relaxed), 0);
    assert_eq!(new_events.load(Ordering::Relaxed), 1);
    assert_eq!(b1.out_events, vec![22]);
    assert!(
        driver.control_mut().drain_retired_processors().is_empty(),
        "old processor must not retire before 64 crossfade samples complete"
    );

    // Block 2 (32 frames): blends samples 32..64 and retires old processor at sample 64.
    let b2 = driver.step_block(None, 32).unwrap();
    assert_eq!(b2.out_events, vec![22]);
    let retired = driver.control_mut().drain_retired_processors();
    assert_eq!(
        retired.len(),
        1,
        "old processor must retire immediately when sample 64 completes"
    );

    // Block 3 (32 frames): 100% new processor.
    let b3 = driver.step_block(None, 32).unwrap();
    assert!(b3.channels[0].iter().all(|&s| (s + 1.0).abs() < 1e-6));
    assert!(b3.channels[1].iter().all(|&s| (s - 0.75).abs() < 1e-6));

    // Verify smooth equal-power trajectory across all 64 fade samples with no discontinuity spike.
    let mut fade_l = Vec::with_capacity(64);
    fade_l.extend_from_slice(&b1.channels[0]);
    fade_l.extend_from_slice(&b2.channels[0]);
    let mut fade_r = Vec::with_capacity(64);
    fade_r.extend_from_slice(&b1.channels[1]);
    fade_r.extend_from_slice(&b2.channels[1]);

    // Check exact equal-power samples and monotone transition from +1.0 -> -1.0.
    let step = std::f64::consts::FRAC_PI_2 / 64.0;
    let mut prev_l = 1.0f32;
    for k in 0..64 {
        let theta = ((k + 1) as f64) * step;
        let go = if k == 63 { 0.0 } else { theta.cos() as f32 };
        let gn = if k == 63 { 1.0 } else { theta.sin() as f32 };
        let expected_l = gn.mul_add(-1.0, go * 1.0);
        let expected_r = gn.mul_add(0.75, go * -0.5);
        assert!(
            (fade_l[k] - expected_l).abs() < 1e-5,
            "fade_l[{k}]: got {}, want {expected_l}",
            fade_l[k]
        );
        assert!(
            (fade_r[k] - expected_r).abs() < 1e-5,
            "fade_r[{k}]: got {}, want {expected_r}",
            fade_r[k]
        );
        let delta = (fade_l[k] - prev_l).abs();
        assert!(
            delta < 0.06,
            "discontinuity spike at fade sample {k}: delta={delta} (prev={prev_l}, cur={})",
            fade_l[k]
        );
        prev_l = fade_l[k];
    }
    // Exact endpoint pinning at sample 63 -> seamless handoff to block 3.
    assert_eq!(fade_l[63], -1.0);
    assert_eq!(fade_r[63], 0.75);
}

#[test]
fn crossfaded_swap_handles_mid_fade_back_to_back_swaps_and_owner_drop_order() {
    let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let mut driver = DummyAudioDriver::<LoggedProcessor, LoggedOwner>::new(48_000.0, 64);

    // Install (p1, o1)
    driver
        .control_mut()
        .swap_processor_with_owner(
            Some(LoggedProcessor {
                tag: "p1",
                log: log.clone(),
            }),
            Some(LoggedOwner {
                tag: "o1",
                id: 1,
                log: log.clone(),
            }),
        )
        .unwrap();
    driver.step_block(None, 32).unwrap();

    // Crossfaded swap to (p2, o2), step 32 frames (mid-fade: p1 still fading out).
    driver
        .control_mut()
        .swap_processor_with_owner_crossfaded(
            Some(LoggedProcessor {
                tag: "p2",
                log: log.clone(),
            }),
            Some(LoggedOwner {
                tag: "o2",
                id: 2,
                log: log.clone(),
            }),
        )
        .unwrap();
    driver.step_block(None, 32).unwrap();
    driver.control_mut().drain_retired();
    assert!(
        log.lock().unwrap().is_empty(),
        "p1 and o1 must remain alive while p1 is still fading out"
    );

    // Back-to-back mid-fade swap to (p3, o3): p1 retires immediately on next block, p2 enters fade.
    driver
        .control_mut()
        .swap_processor_with_owner_crossfaded(
            Some(LoggedProcessor {
                tag: "p3",
                log: log.clone(),
            }),
            Some(LoggedOwner {
                tag: "o3",
                id: 3,
                log: log.clone(),
            }),
        )
        .unwrap();
    driver.step_block(None, 32).unwrap();
    driver.control_mut().drain_retired();
    assert_eq!(*log.lock().unwrap(), vec!["p1", "o1"]);

    // Complete p2's 64-sample fade on the second 32-frame block.
    driver.step_block(None, 32).unwrap();
    driver.control_mut().drain_retired();
    assert_eq!(*log.lock().unwrap(), vec!["p1", "o1", "p2", "o2"]);

    // Mid-fade drop of driver must still drop every processor strictly before its paired owner.
    driver
        .control_mut()
        .swap_processor_with_owner_crossfaded(
            Some(LoggedProcessor {
                tag: "p4",
                log: log.clone(),
            }),
            Some(LoggedOwner {
                tag: "o4",
                id: 4,
                log: log.clone(),
            }),
        )
        .unwrap();
    driver.step_block(None, 16).unwrap();
    drop(driver);

    let entries = log.lock().unwrap();
    for (p, o) in [("p1", "o1"), ("p2", "o2"), ("p3", "o3"), ("p4", "o4")] {
        let p_pos = entries.iter().position(|&t| t == p).unwrap();
        let o_pos = entries.iter().position(|&t| t == o).unwrap();
        assert!(
            p_pos < o_pos,
            "{p} (pos {p_pos}) must drop before {o} (pos {o_pos}): {entries:?}"
        );
    }
}

#[test]
fn crossfaded_swap_sanitizes_nan_and_inf_outputs() {
    let mut driver = DummyAudioDriver::<ConstantProcessor>::new(48_000.0, 64);
    let ev = Arc::new(AtomicUsize::new(0));
    driver
        .control_mut()
        .swap_processor(Some(ConstantProcessor {
            left: f32::NAN,
            right: f32::INFINITY,
            events_seen: ev.clone(),
            out_event_tag: 0,
        }))
        .unwrap();
    let _ = driver.step_block(None, 32).unwrap();

    driver
        .control_mut()
        .swap_processor_crossfaded(Some(ConstantProcessor {
            left: 0.5,
            right: f32::NEG_INFINITY,
            events_seen: ev,
            out_event_tag: 0,
        }))
        .unwrap();
    let out = driver.step_block(None, 64).unwrap();
    assert!(
        out.channels[0].iter().all(|s| s.is_finite()),
        "left crossfade channel must sanitize NaN/Inf"
    );
    assert!(
        out.channels[1].iter().all(|s| s.is_finite()),
        "right crossfade channel must sanitize NaN/Inf"
    );
    // Final sample is pinned to new processor (left = 0.5, right = sanitized -Inf -> 0.0).
    assert_eq!(out.channels[0][63], 0.5);
    assert_eq!(out.channels[1][63], 0.0);
}

#[test]
fn live_scope_tracks_last_window_across_uneven_blocks() {
    let (mut control, mut core) =
        gedk_fx_audio::AudioProcessorCore::<PassthroughProcessor>::pair(48_000.0, 513, None);
    control.set_signal(SignalSource::LiveInput).unwrap();
    let mut expected = vec![0.0; HOST_SCOPE_LEN];
    let mut scope = Vec::new();
    for n in [17, 0, 255, 1, 256, 257, 513, 63] {
        let l: Vec<_> = (0..n).map(|i| (expected.len() + i) as f32).collect();
        let r = vec![-1.0; n];
        let mut out_l = vec![0.0; n];
        let mut out_r = vec![0.0; n];
        let metrics = core
            .render_block(Some((&l, &r)), &mut out_l, &mut out_r, n)
            .unwrap();
        expected.extend(l.iter().map(|x| (x - 1.0) * 0.5));
        control.output_scope(&mut scope);
        assert_eq!(scope, &expected[expected.len() - HOST_SCOPE_LEN..]);
        let energy: f64 = l.iter().map(|&x| f64::from(x).powi(2)).sum();
        let rms = (energy / n.max(1) as f64).sqrt() as f32;
        let right = if n == 0 { 0.0 } else { 1.0 };
        assert_eq!(
            metrics.output_peak,
            [l.last().copied().unwrap_or(0.0), right]
        );
        assert_eq!(metrics.output_rms, [rms, right]);
    }
}

#[test]
fn periodic_sources_keep_phase_and_respect_short_buffers() {
    let mut router = SignalRouter::new(48_000.0);
    let l = [0.0, 0.25, 0.5, 0.75, 1.0];
    let r = [-0.25, -0.5, -0.75, -1.0, 0.0];
    let clip = Arc::new(WavClip::decode_bytes(&encode_pcm16_wav(48_000, &l, &r)).unwrap());
    router.replace_wav_clip(Some(clip.clone()));
    for period in [None, Some(1), Some(5), Some(241)] {
        router.set_source(match period {
            None => SignalSource::WavLoop,
            Some(p) => SignalSource::Impulse {
                interval_secs: p as f64 / 48_000.0,
                gain_db: 0.0,
            },
        });
        let mut time = 0;
        for n in [0, 3, 5, 2, 64, 513, 7] {
            let mut left = vec![9.0; n + 2];
            let mut right = vec![9.0; n];
            router.fill_input(None, &mut left, &mut right, n + 1);
            for i in 0..n {
                let frame = (time + i) % clip.frames();
                let expected = match period {
                    None => (clip.left()[frame], clip.right()[frame]),
                    Some(p) if (time + i) % p == 0 => (1.0, 1.0),
                    Some(_) => (0.0, 0.0),
                };
                assert_eq!((left[i], right[i]), expected);
            }
            assert_eq!(left[n..], [9.0; 2]);
            time += n;
        }
    }
}

#[test]
fn post_mix_matches_framewise_fade_through_reversals_and_settling() {
    let mut router = SignalRouter::new(48_000.0);
    let mut bypass = 0.0_f32;
    let step = 1.0 / 240.0;
    let trim = db_to_linear(-3.0);
    for (enabled, n) in [
        (false, 32),
        (true, 71),
        (false, 29),
        (true, 512),
        (false, 511),
    ] {
        router.set_controls(RouterControls {
            wet_dry_mix: 0.375,
            output_trim_db: -3.0,
            bypass: enabled,
            ..Default::default()
        });
        let a: Vec<_> = (0..n).map(|i| -(i as f32) / 113.0).collect();
        let b = vec![0.75; n];
        let mut l = vec![0.0; n];
        let mut r = vec![0.0; n];
        router.apply_post_mix(&a, &b, &b, &a, &mut l, &mut r, n);
        for i in 0..n {
            bypass = (bypass + if enabled { step } else { -step }).clamp(0.0, 1.0);
            for (dry, wet, out) in [(a[i], b[i], l[i]), (b[i], a[i], r[i])] {
                let active = (dry * 0.625 + wet * 0.375) * trim;
                let expected = active * (1.0 - bypass) + dry * bypass;
                assert_eq!(out.to_bits(), expected.to_bits());
            }
        }
    }
}
