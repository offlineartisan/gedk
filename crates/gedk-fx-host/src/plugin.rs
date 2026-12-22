use std::ffi::{CStr, c_void};
use std::path::Path;
use std::sync::Arc;

use libloading::Library;

use crate::bundle::resolve_bundle;
use crate::clap_host::{ClapAudioScratch, ClapShared};
use crate::editor::{PluginEditor, WindowApi};
use crate::error::HostError;
use crate::graph::MultiBusProcessor;
use crate::types::{
    AudioPortInfo, HostEvent, NotePortInfo, ParamInfo, PluginDescriptor, PluginFormat,
    PluginOutEvent, TransportInfo,
};
use crate::vst3_host::{Vst3AudioScratch, Vst3Shared};

enum PluginBackend {
    Clap(Arc<ClapShared>),
    Vst3(Arc<Vst3Shared>),
}

enum AudioScratch {
    Clap(ClapAudioScratch),
    Vst3(Vst3AudioScratch),
}

/// Exclusive audio-thread processing handle for an activated [`LoadedPlugin`].
///
/// Created on the control thread and transferred to the audio thread over a lock-free
/// queue. Keeps an [`Arc`] clone of the plug-in backend plus pre-allocated audio scratch
/// buffers so `process_block` and `process_buses` never lock or allocate.
pub struct AudioPluginHandle {
    backend: PluginBackend,
    scratch: AudioScratch,
    num_inputs: usize,
    num_outputs: usize,
}

impl AudioPluginHandle {
    pub fn num_inputs(&self) -> usize {
        self.num_inputs
    }

    pub fn num_outputs(&self) -> usize {
        self.num_outputs
    }

    pub fn audio_inputs(&self) -> &[AudioPortInfo] {
        match &self.backend {
            PluginBackend::Clap(shared) => &shared.audio_inputs,
            PluginBackend::Vst3(shared) => &shared.audio_inputs,
        }
    }

    pub fn audio_outputs(&self) -> &[AudioPortInfo] {
        match &self.backend {
            PluginBackend::Clap(shared) => &shared.audio_outputs,
            PluginBackend::Vst3(shared) => &shared.audio_outputs,
        }
    }

    /// Processes one single-bus block of audio without allocating on the audio thread.
    pub fn process_block(
        &mut self,
        inputs: &[&[f32]],
        outputs: &mut [&mut [f32]],
        frames: usize,
        in_events: &[HostEvent],
        out_events: &mut [PluginOutEvent],
    ) -> Result<usize, HostError> {
        self.process_block_with_transport(inputs, outputs, frames, in_events, out_events, None)
    }

    /// Processes one single-bus block of audio with optional host transport and zero allocations.
    pub fn process_block_with_transport(
        &mut self,
        inputs: &[&[f32]],
        outputs: &mut [&mut [f32]],
        frames: usize,
        in_events: &[HostEvent],
        out_events: &mut [PluginOutEvent],
        transport: Option<&TransportInfo>,
    ) -> Result<usize, HostError> {
        match (&self.backend, &mut self.scratch) {
            (PluginBackend::Clap(shared), AudioScratch::Clap(scratch)) => shared
                .process_block_with_transport(
                    scratch, inputs, outputs, frames, in_events, out_events, transport,
                ),
            (PluginBackend::Vst3(shared), AudioScratch::Vst3(scratch)) => shared
                .process_block_with_transport(
                    scratch, inputs, outputs, frames, in_events, out_events, transport,
                ),
            _ => Err(HostError::ProcessFailed(
                "mismatched plug-in backend and audio scratch".into(),
            )),
        }
    }

    /// Processes multiple input and output audio buses with optional host transport and zero allocations.
    pub fn process_buses(
        &mut self,
        inputs: &[&[&[f32]]],
        outputs: &mut [&mut [&mut [f32]]],
        frames: usize,
        in_events: &[HostEvent],
        out_events: &mut [PluginOutEvent],
        transport: Option<&TransportInfo>,
    ) -> Result<usize, HostError> {
        match (&self.backend, &mut self.scratch) {
            (PluginBackend::Clap(shared), AudioScratch::Clap(scratch)) => shared.process_buses(
                scratch, inputs, outputs, frames, in_events, out_events, transport,
            ),
            (PluginBackend::Vst3(shared), AudioScratch::Vst3(scratch)) => shared.process_buses(
                scratch, inputs, outputs, frames, in_events, out_events, transport,
            ),
            _ => Err(HostError::ProcessFailed(
                "mismatched plug-in backend and audio scratch".into(),
            )),
        }
    }
}

impl gedk_fx_audio::AudioProcessor for AudioPluginHandle {
    type Event = HostEvent;
    type OutEvent = PluginOutEvent;

    fn num_inputs(&self) -> usize {
        self.num_inputs
    }

    fn num_outputs(&self) -> usize {
        self.num_outputs
    }

    fn process_block(
        &mut self,
        inputs: &[&[f32]],
        outputs: &mut [&mut [f32]],
        frames: usize,
        in_events: &[Self::Event],
        out_events: &mut [Self::OutEvent],
    ) -> Result<usize, gedk_fx_audio::AudioError> {
        AudioPluginHandle::process_block(self, inputs, outputs, frames, in_events, out_events)
            .map_err(|e| gedk_fx_audio::AudioError::ProcessFailed(e.to_string()))
    }
}

impl MultiBusProcessor for AudioPluginHandle {
    fn input_buses(&self) -> &[AudioPortInfo] {
        self.audio_inputs()
    }

    fn output_buses(&self) -> &[AudioPortInfo] {
        self.audio_outputs()
    }

    fn process_buses(
        &mut self,
        inputs: &[&[&[f32]]],
        outputs: &mut [&mut [&mut [f32]]],
        frames: usize,
        in_events: &[HostEvent],
        out_events: &mut [PluginOutEvent],
        transport: Option<&TransportInfo>,
    ) -> Result<usize, HostError> {
        AudioPluginHandle::process_buses(
            self, inputs, outputs, frames, in_events, out_events, transport,
        )
    }
}

/// Loaded native CLAP or VST3 plug-in instance.
pub struct LoadedPlugin {
    backend: PluginBackend,
    inline_scratch: Option<AudioScratch>,
    max_block_size: usize,
}

impl LoadedPlugin {
    /// Loads a `.clap` or `.vst3` bundle from disk, inferring format from its extension.
    pub fn load(path: &Path) -> Result<Self, HostError> {
        Self::load_inner(path, None)
    }

    /// Loads a plug-in bundle with an explicit format override.
    pub fn load_with_format(path: &Path, format: PluginFormat) -> Result<Self, HostError> {
        Self::load_inner(path, Some(format))
    }

    fn load_inner(path: &Path, format: Option<PluginFormat>) -> Result<Self, HostError> {
        let resolved = resolve_bundle(path, format)?;
        let backend = match resolved.format {
            PluginFormat::Clap => PluginBackend::Clap(ClapShared::load(&resolved)?),
            PluginFormat::Vst3 => PluginBackend::Vst3(Vst3Shared::load(&resolved)?),
        };
        Ok(Self {
            backend,
            inline_scratch: None,
            max_block_size: 0,
        })
    }

    pub fn descriptor(&self) -> &PluginDescriptor {
        match &self.backend {
            PluginBackend::Clap(shared) => &shared.descriptor,
            PluginBackend::Vst3(shared) => &shared.descriptor,
        }
    }

    pub fn audio_inputs(&self) -> &[AudioPortInfo] {
        match &self.backend {
            PluginBackend::Clap(shared) => &shared.audio_inputs,
            PluginBackend::Vst3(shared) => &shared.audio_inputs,
        }
    }

    pub fn audio_outputs(&self) -> &[AudioPortInfo] {
        match &self.backend {
            PluginBackend::Clap(shared) => &shared.audio_outputs,
            PluginBackend::Vst3(shared) => &shared.audio_outputs,
        }
    }

    pub fn note_inputs(&self) -> &[NotePortInfo] {
        match &self.backend {
            PluginBackend::Clap(shared) => &shared.note_inputs,
            PluginBackend::Vst3(shared) => &shared.note_inputs,
        }
    }

    pub fn note_outputs(&self) -> &[NotePortInfo] {
        match &self.backend {
            PluginBackend::Clap(shared) => &shared.note_outputs,
            PluginBackend::Vst3(shared) => &shared.note_outputs,
        }
    }

    pub fn parameters(&self) -> &[ParamInfo] {
        match &self.backend {
            PluginBackend::Clap(shared) => &shared.parameters,
            PluginBackend::Vst3(shared) => &shared.parameters,
        }
    }

    pub fn main_input_channels(&self) -> usize {
        self.audio_inputs()
            .first()
            .map_or(0, |p| p.channel_count as usize)
    }

    pub fn main_output_channels(&self) -> usize {
        self.audio_outputs()
            .first()
            .map_or(0, |p| p.channel_count as usize)
    }

    pub fn input_bus_count(&self) -> usize {
        self.audio_inputs().len()
    }

    pub fn output_bus_count(&self) -> usize {
        self.audio_outputs().len()
    }

    pub fn activate(&mut self, sample_rate: f64, max_block_size: usize) -> Result<(), HostError> {
        let block = max_block_size.max(1);
        match &self.backend {
            PluginBackend::Clap(shared) => {
                shared.activate(sample_rate, block)?;
                self.inline_scratch = Some(AudioScratch::Clap(ClapAudioScratch::new(
                    &shared.audio_inputs,
                    &shared.audio_outputs,
                    block,
                )));
            }
            PluginBackend::Vst3(shared) => {
                shared.activate(sample_rate, block)?;
                self.inline_scratch = Some(AudioScratch::Vst3(Vst3AudioScratch::new(
                    &shared.audio_inputs,
                    &shared.audio_outputs,
                    block,
                )));
            }
        }
        self.max_block_size = block;
        Ok(())
    }

    pub fn deactivate(&mut self) {
        match &self.backend {
            PluginBackend::Clap(shared) => shared.deactivate(),
            PluginBackend::Vst3(shared) => shared.deactivate(),
        }
        self.inline_scratch = None;
    }

    pub fn reset(&mut self) {
        match &self.backend {
            PluginBackend::Clap(shared) => shared.reset(),
            PluginBackend::Vst3(shared) => shared.reset(),
        }
    }

    /// Creates an [`AudioPluginHandle`] for transferring execution to the audio thread.
    pub fn make_audio_handle(&self) -> Result<AudioPluginHandle, HostError> {
        if self.max_block_size == 0 {
            return Err(HostError::ActivationFailed(
                "plug-in must be activated before creating an audio handle".into(),
            ));
        }
        let num_inputs = self.main_input_channels();
        let num_outputs = self.main_output_channels();
        let (backend, scratch) = match &self.backend {
            PluginBackend::Clap(shared) => (
                PluginBackend::Clap(shared.clone()),
                AudioScratch::Clap(ClapAudioScratch::new(
                    &shared.audio_inputs,
                    &shared.audio_outputs,
                    self.max_block_size,
                )),
            ),
            PluginBackend::Vst3(shared) => (
                PluginBackend::Vst3(shared.clone()),
                AudioScratch::Vst3(Vst3AudioScratch::new(
                    &shared.audio_inputs,
                    &shared.audio_outputs,
                    self.max_block_size,
                )),
            ),
        };
        Ok(AudioPluginHandle {
            backend,
            scratch,
            num_inputs,
            num_outputs,
        })
    }

    pub fn get_param(&self, param_id: u32) -> Result<f64, HostError> {
        match &self.backend {
            PluginBackend::Clap(shared) => shared.get_param(param_id),
            PluginBackend::Vst3(shared) => shared.get_param(param_id),
        }
    }

    pub fn set_param(&mut self, param_id: u32, value: f64) -> Result<(), HostError> {
        match &self.backend {
            PluginBackend::Clap(shared) => shared.set_param(param_id, value),
            PluginBackend::Vst3(shared) => shared.set_param(param_id, value),
        }
    }

    pub fn value_to_text(&self, param_id: u32, value: f64) -> Result<String, HostError> {
        match &self.backend {
            PluginBackend::Clap(shared) => shared.value_to_text(param_id, value),
            PluginBackend::Vst3(shared) => shared.value_to_text(param_id, value),
        }
    }

    pub fn text_to_value(&self, param_id: u32, text: &str) -> Result<f64, HostError> {
        match &self.backend {
            PluginBackend::Clap(shared) => shared.text_to_value(param_id, text),
            PluginBackend::Vst3(shared) => shared.text_to_value(param_id, text),
        }
    }

    pub fn latency_samples(&self) -> u32 {
        match &self.backend {
            PluginBackend::Clap(shared) => shared.latency_samples(),
            PluginBackend::Vst3(shared) => shared.latency_samples(),
        }
    }

    pub fn tail_samples(&self) -> u32 {
        match &self.backend {
            PluginBackend::Clap(shared) => shared.tail_samples(),
            PluginBackend::Vst3(shared) => shared.tail_samples(),
        }
    }

    pub fn save_state(&self) -> Result<Vec<u8>, HostError> {
        match &self.backend {
            PluginBackend::Clap(shared) => shared.save_state(),
            PluginBackend::Vst3(shared) => shared.save_state(),
        }
    }

    pub fn load_state(&mut self, data: &[u8]) -> Result<(), HostError> {
        match &self.backend {
            PluginBackend::Clap(shared) => shared.load_state(data),
            PluginBackend::Vst3(shared) => shared.load_state(data),
        }
    }

    pub fn poll_main_thread(&mut self) -> Vec<PluginOutEvent> {
        match &self.backend {
            PluginBackend::Clap(shared) => shared.poll_main_thread(),
            PluginBackend::Vst3(shared) => shared.poll_main_thread(),
        }
    }

    /// Looks up a dynamic C symbol on the loaded plug-in binary.
    ///
    /// Dev telemetry bridges use this hook to probe optional `gedk_fx_inspector_*` exports
    /// without reloading the bundle.
    pub fn lookup_symbol(&self, name: &CStr) -> Option<*const c_void> {
        match &self.backend {
            PluginBackend::Clap(shared) => shared.lookup_symbol(name),
            PluginBackend::Vst3(shared) => shared.lookup_symbol(name),
        }
    }

    /// Returns a reference to the loaded dynamic library.
    pub fn library(&self) -> &Library {
        match &self.backend {
            PluginBackend::Clap(shared) => shared.library(),
            PluginBackend::Vst3(shared) => shared.library(),
        }
    }

    /// Returns a shared handle to the loaded dynamic library.
    pub fn library_arc(&self) -> Arc<Library> {
        match &self.backend {
            PluginBackend::Clap(shared) => shared.library_arc(),
            PluginBackend::Vst3(shared) => shared.library_arc(),
        }
    }

    /// Processes one single-bus audio block synchronously with zero heap allocations.
    pub fn process_block(
        &mut self,
        inputs: &[&[f32]],
        outputs: &mut [&mut [f32]],
        frames: usize,
        in_events: &[HostEvent],
        out_events: &mut [PluginOutEvent],
    ) -> Result<usize, HostError> {
        self.process_block_with_transport(inputs, outputs, frames, in_events, out_events, None)
    }

    /// Processes one single-bus audio block with optional host transport and zero allocations.
    pub fn process_block_with_transport(
        &mut self,
        inputs: &[&[f32]],
        outputs: &mut [&mut [f32]],
        frames: usize,
        in_events: &[HostEvent],
        out_events: &mut [PluginOutEvent],
        transport: Option<&TransportInfo>,
    ) -> Result<usize, HostError> {
        let scratch = self.inline_scratch.as_mut().ok_or_else(|| {
            HostError::ProcessFailed("plug-in must be activated before process_block".into())
        })?;
        match (&self.backend, scratch) {
            (PluginBackend::Clap(shared), AudioScratch::Clap(s)) => shared
                .process_block_with_transport(
                    s, inputs, outputs, frames, in_events, out_events, transport,
                ),
            (PluginBackend::Vst3(shared), AudioScratch::Vst3(s)) => shared
                .process_block_with_transport(
                    s, inputs, outputs, frames, in_events, out_events, transport,
                ),
            _ => Err(HostError::ProcessFailed(
                "mismatched plug-in backend and audio scratch".into(),
            )),
        }
    }

    /// Processes multiple audio buses (main + auxiliary/sidechain) with optional host transport.
    pub fn process_buses(
        &mut self,
        inputs: &[&[&[f32]]],
        outputs: &mut [&mut [&mut [f32]]],
        frames: usize,
        in_events: &[HostEvent],
        out_events: &mut [PluginOutEvent],
        transport: Option<&TransportInfo>,
    ) -> Result<usize, HostError> {
        let scratch = self.inline_scratch.as_mut().ok_or_else(|| {
            HostError::ProcessFailed("plug-in must be activated before process_buses".into())
        })?;
        match (&self.backend, scratch) {
            (PluginBackend::Clap(shared), AudioScratch::Clap(s)) => {
                shared.process_buses(s, inputs, outputs, frames, in_events, out_events, transport)
            }
            (PluginBackend::Vst3(shared), AudioScratch::Vst3(s)) => {
                shared.process_buses(s, inputs, outputs, frames, in_events, out_events, transport)
            }
            _ => Err(HostError::ProcessFailed(
                "mismatched plug-in backend and audio scratch".into(),
            )),
        }
    }

    /// Returns true if the plug-in exposes a native CLAP (`clap.gui`) or VST3 (`IPlugView`) editor.
    pub fn has_editor(&self) -> bool {
        match &self.backend {
            PluginBackend::Clap(shared) => shared.has_editor(),
            PluginBackend::Vst3(shared) => shared.has_editor(),
        }
    }

    /// Returns true if the plug-in editor supports embedding with `api`.
    pub fn supports_editor_api(&self, api: WindowApi) -> bool {
        match &self.backend {
            PluginBackend::Clap(shared) => shared.supports_editor_api(api),
            PluginBackend::Vst3(shared) => shared.supports_editor_api(api),
        }
    }

    /// Creates a native plug-in editor handle for embedding with `api`.
    pub fn open_editor(&self, api: WindowApi) -> Result<PluginEditor, HostError> {
        match &self.backend {
            PluginBackend::Clap(shared) => shared.open_editor(api).map(PluginEditor::from_clap),
            PluginBackend::Vst3(shared) => shared.open_editor(api).map(PluginEditor::from_vst3),
        }
    }
}

impl MultiBusProcessor for LoadedPlugin {
    fn input_buses(&self) -> &[AudioPortInfo] {
        self.audio_inputs()
    }

    fn output_buses(&self) -> &[AudioPortInfo] {
        self.audio_outputs()
    }

    fn process_buses(
        &mut self,
        inputs: &[&[&[f32]]],
        outputs: &mut [&mut [&mut [f32]]],
        frames: usize,
        in_events: &[HostEvent],
        out_events: &mut [PluginOutEvent],
        transport: Option<&TransportInfo>,
    ) -> Result<usize, HostError> {
        LoadedPlugin::process_buses(
            self, inputs, outputs, frames, in_events, out_events, transport,
        )
    }
}
