//! Reusable real-time audio and MIDI I/O, signal routing, WAV decoding, and lock-free audio engine.

pub mod engine;
pub mod error;
pub mod realtime;
pub mod signal;
pub mod simd_dsp;
pub mod soa_bus;
pub mod types;
pub mod wav;

pub use engine::{
    AtomicMetrics, AudioControl, AudioProcessor, AudioProcessorCore, CROSSFADE_SAMPLES,
    DummyAudioDriver, DummyBlockOutput, EngineCommand, HOST_SCOPE_LEN, PassthroughProcessor,
    RetiredResource,
};
pub use error::AudioError;
pub use realtime::{
    AudioCallbacks, AudioDeviceInfo, AudioDeviceList, AudioStreamConfig, AudioStreams,
    MidiCcCallback, MidiDeviceInfo, MidiInputPort, RealtimeAudioEngine, StreamErrorCallback,
    discard_late_live_input, handle_hardware_midi_message, list_audio_devices, list_midi_inputs,
};
pub use signal::{RouterControls, SignalRouter, SignalSource, db_to_linear};
pub use simd_dsp::{
    ADAM_M_MAX_F32, ADAM_V_MAX_F32, BiQuadSsLa4F64, BiquadF32Params, DiffEqAdamConfig,
    DiffEqOptimizer, Eq3Dual16Ad, Eq3Dual16Coeffs, Eq3F32Params, FEEDFORWARD_MAX_F32,
    GRAD_CLIP_MAX_F32, JURY_EPS_F32, JURY_EPS_GUARD_F32, JURY_R_F32, JURY_R_SAFE_F32, SimdBackend,
    active_simd_backend, clamp_sae_f64_block, gain_bcast_f64_block, is_jury_stable_f32,
    masked_fma_mix_f64_block, masked_gain_f64_block, project_eq3_params_safe, project_jury_f32,
    project_jury_f32_safe, softclip_cubic_primal_deriv, softclip_dual16_chain,
};
pub use soa_bus::{
    RotatingSoaBus, STAGE2_FRAMES, STAGE2_SOA_LEN, STAGE2_VOICES, Stage2SoaBus,
    biquad_output_within_half, clamp_half_f64, fanout_mono_to_soa16, fold_soa_to_stereo,
};
pub use types::{FromRawMidi, IoMetrics, ParsedMidiMessage, RawMidiMessage, parse_midi_message};
pub use wav::WavClip;
