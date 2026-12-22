//! Object-safe, type-erased [`Device`] trait for hosting mixed effects, instruments,
//! and MIDI devices uniformly in a DAW device chain (`Vec<Box<dyn Device>>`).

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use crate::engine::{Engine, ParamChange, ProcessContext};
use crate::link::PanelLink;
use crate::spec::{EffectDescriptor, EffectSpec, ResourceProvider};

/// Type-erased audio/MIDI device interface implemented by [`Engine<S>`] and
/// [`crate::abi::DynamicDevice`].
pub trait Device: Send {
    /// Static and runtime metadata describing this device.
    fn spec(&self) -> &EffectDescriptor;

    /// Prepares audio buffers and voices for `sample_rate` and `max_block_size`.
    fn prepare(&mut self, sample_rate: f64, max_block_size: usize);

    /// Resets DSP state, active voices, and modulation ramps.
    fn reset(&mut self);

    /// Processes a multi-bus block with transport, MIDI I/O, and sample-accurate parameter changes.
    ///
    /// The host owns `ctx.midi_out`. The section "The MIDI of a block" of
    /// [`crate::engine`] holds the rules of its room and of the dropped messages.
    fn process_buses(&mut self, ctx: &mut ProcessContext<'_>);

    /// Sets user parameter `index` to plain value `value`.
    fn set_param(&mut self, index: usize, value: f64);

    /// Reads the current plain value of user parameter `index`.
    fn get_param(&self, index: usize) -> Option<f64>;

    /// Schedules a sample-accurate parameter step or ramp for the next block.
    fn schedule_param(&mut self, change: ParamChange);

    /// Reconfigures runtime polyphony (clamped to `1..=MAX_VOICES`).
    /// A device with no audio output keeps its one voice.
    fn set_max_voices(&mut self, voices: usize);

    /// Returns the current runtime voice count.
    fn max_voices(&self) -> usize;

    /// Returns the live processing latency in samples (`pdc_delay`).
    fn latency_samples(&self) -> u32;

    /// Returns the live tail length in samples (`ext_tail_size`; `u32::MAX` = infinite).
    fn tail_samples(&self) -> u32;

    /// Serializes custom DSP state into portable bytes.
    fn save_state(&mut self) -> Vec<u8>;

    /// Restores custom DSP state previously produced by [`Self::save_state`].
    fn load_state(&mut self, data: &[u8]);

    /// Reads aggregated meter probe `index`.
    fn read_meter(&self, index: usize) -> Option<f64>;

    /// Writes a bidirectional meter probe value into the device.
    fn write_meter(&mut self, index: usize, value: f64);

    /// Returns the latest snapshot slice for display buffer `index`.
    fn display_buffer(&self, index: usize) -> &[f64];

    /// Shared lock-free [`PanelLink`] connecting this device to its panel and host.
    fn panel_link(&self) -> &Arc<PanelLink>;

    /// Loads declared binary/audio resources from `provider`.
    fn load_resources(&mut self, _provider: &mut dyn ResourceProvider) {}

    /// Attaches a shared `gmem` atomic buffer.
    fn set_gmem(&mut self, _gmem: Option<Arc<Vec<AtomicU64>>>) {}
}

impl<S: EffectSpec> Device for Engine<S> {
    fn spec(&self) -> &EffectDescriptor {
        self.descriptor()
    }

    fn prepare(&mut self, sample_rate: f64, max_block_size: usize) {
        Engine::prepare(self, sample_rate, max_block_size);
    }

    fn reset(&mut self) {
        Engine::reset(self);
    }

    fn process_buses(&mut self, ctx: &mut ProcessContext<'_>) {
        Engine::process_buses(self, ctx);
    }

    fn set_param(&mut self, index: usize, value: f64) {
        Engine::set_param(self, index, value);
    }

    fn get_param(&self, index: usize) -> Option<f64> {
        Engine::param(self, index)
    }

    fn schedule_param(&mut self, change: ParamChange) {
        Engine::schedule_param(self, change);
    }

    fn set_max_voices(&mut self, voices: usize) {
        Engine::set_max_voices(self, voices);
    }

    fn max_voices(&self) -> usize {
        Engine::max_voices(self)
    }

    fn latency_samples(&self) -> u32 {
        Engine::latency_samples(self)
    }

    fn tail_samples(&self) -> u32 {
        Engine::tail_samples(self)
    }

    fn save_state(&mut self) -> Vec<u8> {
        Engine::save_custom_state(self)
    }

    fn load_state(&mut self, data: &[u8]) {
        Engine::load_custom_state(self, data);
    }

    fn read_meter(&self, index: usize) -> Option<f64> {
        Engine::read_meter(self, index)
    }

    fn write_meter(&mut self, index: usize, value: f64) {
        Engine::write_meter(self, index, value);
    }

    fn display_buffer(&self, index: usize) -> &[f64] {
        Engine::display_buffer(self, index)
    }

    fn panel_link(&self) -> &Arc<PanelLink> {
        Engine::link(self)
    }

    fn load_resources(&mut self, provider: &mut dyn ResourceProvider) {
        Engine::load_resources(self, provider);
    }

    fn set_gmem(&mut self, gmem: Option<Arc<Vec<AtomicU64>>>) {
        Engine::set_gmem(self, gmem);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{MidiEvent, MidiEventData, MidiOutList, TransportInfo, new_link};
    use crate::testing::{MidiEchoSpec, MonoSpec, PolySpec};

    #[test]
    fn mixed_device_chain_runs_uniformly_as_trait_objects() {
        let mut chain: Vec<Box<dyn Device>> = vec![
            Box::new(Engine::<MidiEchoSpec>::new(new_link::<MidiEchoSpec>())),
            Box::new(Engine::<PolySpec>::new(new_link::<PolySpec>())),
            Box::new(Engine::<MonoSpec>::new(new_link::<MonoSpec>())),
        ];

        for dev in &mut chain {
            dev.prepare(48_000.0, 16);
        }
        assert_eq!(chain[0].spec().name, "Fake MIDI Echo");
        assert_eq!(chain[1].spec().name, "Fake Poly");
        assert_eq!(chain[2].spec().name, "Fake Mono");

        // Configure mono effect amount = 2.0 to double the poly synth's output.
        chain[2].set_param(0, 2.0);
        // Disable dry input gain on poly synth so output comes purely from notes.
        chain[1].set_param(0, 0.0);

        // Stage 1: MIDI Echo emits NoteOn at sample 1.
        let seed_midi = [MidiEvent {
            sample_offset: 1,
            data: MidiEventData::NoteOn {
                channel: 0,
                key: 69,
                velocity: 0.5,
            },
        }];
        let mut stage1_midi_out = MidiOutList::growing(0);
        {
            let mut empty_out: [&mut [&mut [f64]]; 0] = [];
            let mut ctx = ProcessContext {
                input_buses: &[],
                output_buses: &mut empty_out,
                frames: 4,
                transport: TransportInfo::default(),
                midi_in: &seed_midi,
                midi_out: &mut stage1_midi_out,
                param_changes: &[],
            };
            chain[0].process_buses(&mut ctx);
        }
        assert_eq!(stage1_midi_out.len(), 1);

        // Stage 2: Poly synth renders the echoed MIDI into audio buffer `synth_buf`.
        let midi_for_synth: Vec<MidiEvent> = stage1_midi_out
            .iter()
            .filter_map(|m| MidiEvent::from_raw(m.sample_offset, &m.bytes))
            .collect();
        let zero_in = [0.0_f64; 4];
        let mut synth_buf = [0.0_f64; 4];
        let mut unused_midi = MidiOutList::growing(0);
        {
            let in_bus: [&[f64]; 1] = [&zero_in];
            let in_buses: [&[&[f64]]; 1] = [&in_bus];
            let mut out_bus: [&mut [f64]; 1] = [&mut synth_buf];
            let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
            let mut ctx = ProcessContext {
                input_buses: &in_buses,
                output_buses: &mut out_buses,
                frames: 4,
                transport: TransportInfo::default(),
                midi_in: &midi_for_synth,
                midi_out: &mut unused_midi,
                param_changes: &[],
            };
            chain[1].process_buses(&mut ctx);
        }
        assert_eq!(synth_buf[0], 0.0);
        assert!(synth_buf[1] > 0.45);

        // Stage 3: Mono effect scales `synth_buf` by 2.0 into `fx_buf`.
        let mut fx_buf = [0.0_f64; 4];
        {
            let in_bus: [&[f64]; 1] = [&synth_buf];
            let in_buses: [&[&[f64]]; 1] = [&in_bus];
            let mut out_bus: [&mut [f64]; 1] = [&mut fx_buf];
            let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
            let mut ctx = ProcessContext {
                input_buses: &in_buses,
                output_buses: &mut out_buses,
                frames: 4,
                transport: TransportInfo::default(),
                midi_in: &[],
                midi_out: &mut unused_midi,
                param_changes: &[],
            };
            chain[2].process_buses(&mut ctx);
        }
        assert_eq!(fx_buf[0], 0.0);
        assert!((fx_buf[1] - synth_buf[1] * 2.0).abs() < 1e-9);
    }
}
