use crate::error::HostError;
use crate::plugin::{AudioPluginHandle, LoadedPlugin};
use crate::types::PluginOutEvent;

pub use gedk_fx_audio::engine::{AtomicMetrics, AudioProcessor, HOST_SCOPE_LEN};

/// Audio-thread processing core specialized for [`AudioPluginHandle`].
pub type AudioProcessorCore = gedk_fx_audio::AudioProcessorCore<AudioPluginHandle>;

/// Lock-free commands sent from the control thread to the audio thread.
pub type EngineCommand = gedk_fx_audio::EngineCommand<AudioPluginHandle>;

/// Resources returned from the audio thread so deallocation happens on the control thread.
pub type RetiredResource = gedk_fx_audio::RetiredResource<AudioPluginHandle>;

/// Output of one deterministic block step on [`DummyAudioDriver`].
pub type DummyBlockOutput = gedk_fx_audio::DummyBlockOutput<PluginOutEvent>;

/// Control-thread handle driving [`AudioProcessorCore`] with [`LoadedPlugin`] lifetime management.
pub type HostControl = gedk_fx_audio::AudioControl<AudioPluginHandle, LoadedPlugin>;

/// Deterministic headless audio driver specialized for [`AudioPluginHandle`] and [`LoadedPlugin`].
pub type DummyAudioDriver = gedk_fx_audio::DummyAudioDriver<AudioPluginHandle, LoadedPlugin>;

/// Live `cpal` + `midir` real-time audio and MIDI host engine specialized for plug-ins.
pub type RealtimeAudioEngine = gedk_fx_audio::RealtimeAudioEngine<AudioPluginHandle, LoadedPlugin>;

/// Plug-in-specific control-thread helpers extending [`HostControl`].
pub trait HostControlExt {
    fn active_plugin(&self) -> Option<&LoadedPlugin>;
    fn active_plugin_mut(&mut self) -> Option<&mut LoadedPlugin>;

    /// Activates `plugin` for the engine's audio configuration and atomically swaps it into
    /// the audio thread without blocking or dropping the previous instance on the audio thread.
    fn swap_plugin(&mut self, plugin: Option<LoadedPlugin>) -> Result<(), HostError>;

    /// Atomically swaps an already activated plug-in into the audio thread.
    fn swap_activated_plugin(&mut self, plugin: LoadedPlugin) -> Result<(), HostError>;

    /// Atomically swaps an already activated plug-in into the audio thread using a
    /// click-free 64-sample equal-power crossfade.
    fn swap_activated_plugin_crossfaded(&mut self, plugin: LoadedPlugin) -> Result<(), HostError>;

    /// Captures state from the active plug-in (if any), activates `new_plugin`, restores
    /// the captured state onto it, and atomically swaps it into the audio thread.
    fn swap_plugin_preserving_state(&mut self, new_plugin: LoadedPlugin) -> Result<(), HostError>;

    /// Polls plug-in main-thread callbacks, drops retired resources, and drains output events.
    fn poll_plugin_events(&mut self) -> Vec<PluginOutEvent>;
}

impl HostControlExt for HostControl {
    fn active_plugin(&self) -> Option<&LoadedPlugin> {
        self.active_owner()
    }

    fn active_plugin_mut(&mut self) -> Option<&mut LoadedPlugin> {
        self.active_owner_mut()
    }

    fn swap_plugin(&mut self, plugin: Option<LoadedPlugin>) -> Result<(), HostError> {
        self.drain_retired();
        let (next_plugin, handle) = match plugin {
            Some(mut p) => {
                p.activate(self.sample_rate(), self.max_block_size())?;
                let handle = p.make_audio_handle()?;
                (Some(p), Some(handle))
            }
            None => (None, None),
        };
        self.swap_processor_with_owner(handle, next_plugin)?;
        Ok(())
    }

    fn swap_activated_plugin(&mut self, plugin: LoadedPlugin) -> Result<(), HostError> {
        let handle = plugin.make_audio_handle()?;
        self.drain_retired();
        self.swap_processor_with_owner(Some(handle), Some(plugin))?;
        Ok(())
    }

    fn swap_activated_plugin_crossfaded(&mut self, plugin: LoadedPlugin) -> Result<(), HostError> {
        let handle = plugin.make_audio_handle()?;
        self.drain_retired();
        self.swap_processor_with_owner_crossfaded(Some(handle), Some(plugin))?;
        Ok(())
    }

    fn swap_plugin_preserving_state(
        &mut self,
        mut new_plugin: LoadedPlugin,
    ) -> Result<(), HostError> {
        let saved_state = self.active_plugin().and_then(|p| p.save_state().ok());
        new_plugin.activate(self.sample_rate(), self.max_block_size())?;
        if let Some(state) = saved_state {
            let _ = new_plugin.load_state(&state);
        }
        let handle = new_plugin.make_audio_handle()?;
        self.drain_retired();
        self.swap_processor_with_owner(Some(handle), Some(new_plugin))?;
        Ok(())
    }

    fn poll_plugin_events(&mut self) -> Vec<PluginOutEvent> {
        let mut events = self
            .active_owner_mut()
            .map_or_else(Vec::new, LoadedPlugin::poll_main_thread);
        self.drain_retired();
        events.extend(self.drain_out_events());
        events
    }
}
