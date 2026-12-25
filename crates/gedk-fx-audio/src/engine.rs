use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use rtrb::{Consumer, Producer, RingBuffer};

use crate::error::AudioError;
use crate::signal::{RouterControls, SignalRouter, SignalSource};
use crate::types::{IoMetrics, RawMidiMessage};
use crate::wav::WavClip;

/// Number of mono-mixed output waveform samples published in each host telemetry snapshot.
pub const HOST_SCOPE_LEN: usize = 256;

/// Fixed 64-sample equal-power crossfade length (~1.33 ms at 48 kHz).
pub const CROSSFADE_SAMPLES: usize = 64;

const CMD_QUEUE_CAP: usize = 512;
const RETIRE_QUEUE_CAP: usize = 64;
const OUT_EVENT_QUEUE_CAP: usize = 512;
const MAX_BLOCK_EVENTS: usize = 512;
const MAX_BLOCK_OUT_EVENTS: usize = 256;

/// Real-time audio processor driven by [`AudioProcessorCore`], [`DummyAudioDriver`], or [`crate::RealtimeAudioEngine`].
pub trait AudioProcessor: Send + 'static {
    type Event: Copy + Send + 'static;
    type OutEvent: Copy + Default + Send + 'static;

    fn num_inputs(&self) -> usize;
    fn num_outputs(&self) -> usize;

    fn process_block(
        &mut self,
        inputs: &[&[f32]],
        outputs: &mut [&mut [f32]],
        frames: usize,
        in_events: &[Self::Event],
        out_events: &mut [Self::OutEvent],
    ) -> Result<usize, AudioError>;

    fn reset(&mut self) {}
}

/// Stereo unity-gain passthrough processor for standalone signal routing and tests.
#[derive(Debug, Default)]
pub struct PassthroughProcessor;

impl AudioProcessor for PassthroughProcessor {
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
            let n = frames.min(out.len());
            if let Some(src) = inputs.get(ch) {
                let copy = n.min(src.len());
                out[..copy].copy_from_slice(&src[..copy]);
                out[copy..n].fill(0.0);
            } else {
                out[..n].fill(0.0);
            }
        }
        Ok(0)
    }
}

/// Lock-free commands sent from the control thread to the audio thread.
pub enum EngineCommand<P: AudioProcessor> {
    Event(P::Event),
    SetSignal(SignalSource),
    SetRouter(RouterControls),
    SetWavClip(Option<Arc<WavClip>>),
    SwapProcessor(Option<(u64, P)>),
    SwapProcessorCrossfaded(Option<(u64, P)>),
    ResetProcessor,
}

/// Resources returned from the audio thread so deallocation happens on the control thread.
pub enum RetiredResource<P> {
    Processor(u64, P),
    Wav(Arc<WavClip>),
}

/// Lock-free atomic snapshot of I/O peak, RMS, output scope, and frame counters.
pub struct AtomicMetrics {
    in_peak: [AtomicU32; 2],
    in_rms: [AtomicU32; 2],
    out_peak: [AtomicU32; 2],
    out_rms: [AtomicU32; 2],
    frames_processed: AtomicU64,
    scope_bufs: Box<[[AtomicU32; HOST_SCOPE_LEN]; 2]>,
    scope_ready: AtomicUsize,
}

impl AtomicMetrics {
    pub fn new() -> Self {
        Self {
            in_peak: [AtomicU32::new(0), AtomicU32::new(0)],
            in_rms: [AtomicU32::new(0), AtomicU32::new(0)],
            out_peak: [AtomicU32::new(0), AtomicU32::new(0)],
            out_rms: [AtomicU32::new(0), AtomicU32::new(0)],
            frames_processed: AtomicU64::new(0),
            scope_bufs: Box::new(std::array::from_fn(|_| {
                std::array::from_fn(|_| AtomicU32::new(0))
            })),
            scope_ready: AtomicUsize::new(0),
        }
    }

    pub fn store(&self, m: IoMetrics) {
        self.in_peak[0].store(m.input_peak[0].to_bits(), Ordering::Relaxed);
        self.in_peak[1].store(m.input_peak[1].to_bits(), Ordering::Relaxed);
        self.in_rms[0].store(m.input_rms[0].to_bits(), Ordering::Relaxed);
        self.in_rms[1].store(m.input_rms[1].to_bits(), Ordering::Relaxed);
        self.out_peak[0].store(m.output_peak[0].to_bits(), Ordering::Relaxed);
        self.out_peak[1].store(m.output_peak[1].to_bits(), Ordering::Relaxed);
        self.out_rms[0].store(m.output_rms[0].to_bits(), Ordering::Relaxed);
        self.out_rms[1].store(m.output_rms[1].to_bits(), Ordering::Relaxed);
        self.frames_processed
            .store(m.frames_processed, Ordering::Release);
    }

    /// Publishes `HOST_SCOPE_LEN` chronological mono-mixed output samples without allocating.
    #[inline]
    pub fn store_scope(&self, ring: &[f32; HOST_SCOPE_LEN], write_pos: usize) {
        let next = 1 - self.scope_ready.load(Ordering::Relaxed);
        let slot = &self.scope_bufs[next];
        let start = write_pos % HOST_SCOPE_LEN;
        for (i, atom) in slot.iter().enumerate() {
            let sample = ring[(start + i) % HOST_SCOPE_LEN];
            atom.store(sample.to_bits(), Ordering::Relaxed);
        }
        self.scope_ready.store(next, Ordering::Release);
    }

    /// Copies the latest published host output scope waveform into `dst`.
    pub fn load_scope(&self, dst: &mut Vec<f32>) {
        let idx = self.scope_ready.load(Ordering::Acquire);
        let slot = &self.scope_bufs[idx];
        dst.clear();
        dst.reserve(HOST_SCOPE_LEN);
        for atom in slot {
            dst.push(f32::from_bits(atom.load(Ordering::Relaxed)));
        }
    }

    pub fn load(&self) -> IoMetrics {
        let frames_processed = self.frames_processed.load(Ordering::Acquire);
        IoMetrics {
            input_peak: [
                f32::from_bits(self.in_peak[0].load(Ordering::Relaxed)),
                f32::from_bits(self.in_peak[1].load(Ordering::Relaxed)),
            ],
            input_rms: [
                f32::from_bits(self.in_rms[0].load(Ordering::Relaxed)),
                f32::from_bits(self.in_rms[1].load(Ordering::Relaxed)),
            ],
            output_peak: [
                f32::from_bits(self.out_peak[0].load(Ordering::Relaxed)),
                f32::from_bits(self.out_peak[1].load(Ordering::Relaxed)),
            ],
            output_rms: [
                f32::from_bits(self.out_rms[0].load(Ordering::Relaxed)),
                f32::from_bits(self.out_rms[1].load(Ordering::Relaxed)),
            ],
            frames_processed,
        }
    }
}

impl Default for AtomicMetrics {
    fn default() -> Self {
        Self::new()
    }
}

/// Audio-thread processing core shared by the real-time and dummy audio drivers.
///
/// All buffers and queues are pre-allocated on construction so `render_block` never
/// allocates or blocks.
pub struct AudioProcessorCore<P: AudioProcessor> {
    max_block_size: usize,
    router: SignalRouter,
    fading_out: Option<(u64, P)>,
    processor: Option<(u64, P)>,
    fade_pos: usize,
    fade_cos: [f32; CROSSFADE_SAMPLES],
    fade_sin: [f32; CROSSFADE_SAMPLES],
    fade_old_l: Vec<f32>,
    fade_old_r: Vec<f32>,
    cmd_rx: Consumer<EngineCommand<P>>,
    midi_rx: Option<Consumer<P::Event>>,
    retire_tx: Producer<RetiredResource<P>>,
    out_event_tx: Producer<P::OutEvent>,
    metrics: Arc<AtomicMetrics>,
    frames_processed: u64,
    in_l: Vec<f32>,
    in_r: Vec<f32>,
    wet_l: Vec<f32>,
    wet_r: Vec<f32>,
    events: Vec<P::Event>,
    out_events: Vec<P::OutEvent>,
    scope: [f32; HOST_SCOPE_LEN],
}

impl<P: AudioProcessor> AudioProcessorCore<P> {
    /// Creates a matched `(AudioControl<P>, AudioProcessorCore<P>)` pair over bounded SPSC queues.
    pub fn pair(
        sample_rate: f64,
        max_block_size: usize,
        midi_rx: Option<Consumer<P::Event>>,
    ) -> (AudioControl<P>, Self) {
        Self::pair_with_owner(sample_rate, max_block_size, midi_rx)
    }

    /// Creates a matched `(AudioControl<P, O>, AudioProcessorCore<P>)` pair with a control-thread owner `O`.
    pub fn pair_with_owner<O>(
        sample_rate: f64,
        max_block_size: usize,
        midi_rx: Option<Consumer<P::Event>>,
    ) -> (AudioControl<P, O>, Self) {
        let block = max_block_size.max(1);
        let (cmd_tx, cmd_rx) = RingBuffer::new(CMD_QUEUE_CAP);
        let (retire_tx, retire_rx) = RingBuffer::new(RETIRE_QUEUE_CAP);
        let (out_event_tx, out_event_rx) = RingBuffer::new(OUT_EVENT_QUEUE_CAP);
        let metrics = Arc::new(AtomicMetrics::new());

        let control = AudioControl {
            sample_rate,
            max_block_size: block,
            cmd_tx,
            retire_rx,
            out_event_rx,
            metrics: metrics.clone(),
            active_wav: None,
            retiring_wavs: VecDeque::new(),
            next_processor_id: 1,
            active_processor_id: None,
            active_owner: None,
            retiring_owners: VecDeque::new(),
        };

        let (fade_cos, fade_sin) = build_crossfade_tables();

        let core = Self {
            max_block_size: block,
            router: SignalRouter::new(sample_rate),
            fading_out: None,
            processor: None,
            fade_pos: CROSSFADE_SAMPLES,
            fade_cos,
            fade_sin,
            fade_old_l: vec![0.0; block],
            fade_old_r: vec![0.0; block],
            cmd_rx,
            midi_rx,
            retire_tx,
            out_event_tx,
            metrics,
            frames_processed: 0,
            in_l: vec![0.0; block],
            in_r: vec![0.0; block],
            wet_l: vec![0.0; block],
            wet_r: vec![0.0; block],
            events: Vec::with_capacity(MAX_BLOCK_EVENTS),
            out_events: vec![P::OutEvent::default(); MAX_BLOCK_OUT_EVENTS],
            scope: [0.0; HOST_SCOPE_LEN],
        };

        (control, core)
    }

    pub fn max_block_size(&self) -> usize {
        self.max_block_size
    }

    /// Renders one stereo audio block into `out_l[..frames]` and `out_r[..frames]`
    /// with zero heap allocations and zero locks.
    pub fn render_block(
        &mut self,
        live_in: Option<(&[f32], &[f32])>,
        out_l: &mut [f32],
        out_r: &mut [f32],
        frames: usize,
    ) -> Result<IoMetrics, AudioError> {
        let n = frames
            .min(self.max_block_size)
            .min(out_l.len())
            .min(out_r.len());

        self.events.clear();
        while let Ok(cmd) = self.cmd_rx.pop() {
            match cmd {
                EngineCommand::Event(ev) => {
                    if self.events.len() < self.events.capacity() {
                        self.events.push(ev);
                    }
                }
                EngineCommand::SetSignal(source) => self.router.set_source(source),
                EngineCommand::SetRouter(controls) => self.router.set_controls(controls),
                EngineCommand::SetWavClip(clip) => {
                    if let Some(old) = self.router.replace_wav_clip(clip) {
                        let _ = self.retire_tx.push(RetiredResource::Wav(old));
                    }
                }
                EngineCommand::SwapProcessor(next) => {
                    if let Some((fading_id, fading)) = self.fading_out.take() {
                        let _ = self
                            .retire_tx
                            .push(RetiredResource::Processor(fading_id, fading));
                    }
                    self.fade_pos = CROSSFADE_SAMPLES;
                    if let Some((old_id, old)) = std::mem::replace(&mut self.processor, next) {
                        let _ = self.retire_tx.push(RetiredResource::Processor(old_id, old));
                    }
                }
                EngineCommand::SwapProcessorCrossfaded(next) => {
                    if let Some((prev_id, prev)) = self.fading_out.take() {
                        let _ = self
                            .retire_tx
                            .push(RetiredResource::Processor(prev_id, prev));
                    }
                    self.fading_out = std::mem::replace(&mut self.processor, next);
                    if self.fading_out.is_some() || self.processor.is_some() {
                        self.fade_pos = 0;
                    } else {
                        self.fade_pos = CROSSFADE_SAMPLES;
                    }
                }
                EngineCommand::ResetProcessor => {
                    if let Some((_, proc)) = &mut self.processor {
                        proc.reset();
                    }
                }
            }
        }
        if let Some(midi_rx) = &mut self.midi_rx {
            while let Ok(ev) = midi_rx.pop() {
                if self.events.len() < self.events.capacity() {
                    self.events.push(ev);
                }
            }
        }

        self.router
            .fill_input(live_in, &mut self.in_l, &mut self.in_r, n);

        let (in_peak, in_rms) = measure_stereo(&self.in_l[..n], &self.in_r[..n]);

        render_processor_into(
            &mut self.processor,
            &self.in_l,
            &self.in_r,
            &mut self.wet_l,
            &mut self.wet_r,
            n,
            &self.events,
            &mut self.out_events,
            Some(&mut self.out_event_tx),
        )?;

        if self.fade_pos < CROSSFADE_SAMPLES {
            let mix_n = n.min(CROSSFADE_SAMPLES - self.fade_pos);
            if mix_n > 0 {
                render_processor_into(
                    &mut self.fading_out,
                    &self.in_l,
                    &self.in_r,
                    &mut self.fade_old_l,
                    &mut self.fade_old_r,
                    mix_n,
                    &[],
                    &mut self.out_events,
                    None,
                )?;
                for k in 0..mix_n {
                    let idx = self.fade_pos + k;
                    let go = self.fade_cos[idx];
                    let gn = self.fade_sin[idx];
                    let nl = finite_or_zero_f32(self.wet_l[k]);
                    let nr = finite_or_zero_f32(self.wet_r[k]);
                    let ol = finite_or_zero_f32(self.fade_old_l[k]);
                    let or = finite_or_zero_f32(self.fade_old_r[k]);
                    self.wet_l[k] = finite_or_zero_f32(gn.mul_add(nl, go * ol));
                    self.wet_r[k] = finite_or_zero_f32(gn.mul_add(nr, go * or));
                }
                self.fade_pos += mix_n;
            }
            if self.fade_pos >= CROSSFADE_SAMPLES
                && let Some((old_id, old)) = self.fading_out.take()
            {
                let _ = self.retire_tx.push(RetiredResource::Processor(old_id, old));
            }
        }

        self.router.apply_post_mix(
            &self.in_l,
            &self.in_r,
            &self.wet_l,
            &self.wet_r,
            out_l,
            out_r,
            n,
        );

        // Keep the scope in chronological order. For blocks at least a
        // window long, discard the entire history and mix only the last window.
        let count = n.min(HOST_SCOPE_LEN);
        self.scope.copy_within(count.., 0);
        let newest = &mut self.scope[HOST_SCOPE_LEN - count..];
        for i in 0..count {
            newest[i] = 0.5 * (out_l[n - count + i] + out_r[n - count + i]);
        }
        self.metrics.store_scope(&self.scope, 0);

        let (out_peak, out_rms) = measure_stereo(&out_l[..n], &out_r[..n]);
        self.frames_processed += n as u64;
        let snap = IoMetrics {
            input_peak: in_peak,
            input_rms: in_rms,
            output_peak: out_peak,
            output_rms: out_rms,
            frames_processed: self.frames_processed,
        };
        self.metrics.store(snap);
        Ok(snap)
    }
}

/// Control-thread handle for driving an [`AudioProcessorCore`] over lock-free SPSC queues.
///
/// Field declaration order ensures `cmd_tx` and `retire_rx` drop before `active_owner` and
/// `retiring_owners`, so any queued or retired `P` drops before its paired owner `O`.
pub struct AudioControl<P: AudioProcessor, O = ()> {
    sample_rate: f64,
    max_block_size: usize,
    cmd_tx: Producer<EngineCommand<P>>,
    retire_rx: Consumer<RetiredResource<P>>,
    out_event_rx: Consumer<P::OutEvent>,
    metrics: Arc<AtomicMetrics>,
    active_wav: Option<Arc<WavClip>>,
    retiring_wavs: VecDeque<Arc<WavClip>>,
    next_processor_id: u64,
    active_processor_id: Option<u64>,
    active_owner: Option<O>,
    retiring_owners: VecDeque<(u64, O)>,
}

impl<P: AudioProcessor, O> AudioControl<P, O> {
    pub fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    pub fn max_block_size(&self) -> usize {
        self.max_block_size
    }

    pub fn active_owner(&self) -> Option<&O> {
        self.active_owner.as_ref()
    }

    pub fn active_owner_mut(&mut self) -> Option<&mut O> {
        self.active_owner.as_mut()
    }

    pub fn send_event(&mut self, event: P::Event) -> Result<(), AudioError> {
        self.cmd_tx
            .push(EngineCommand::Event(event))
            .map_err(|_| AudioError::QueueFull)
    }

    pub fn set_signal(&mut self, source: SignalSource) -> Result<(), AudioError> {
        self.cmd_tx
            .push(EngineCommand::SetSignal(source))
            .map_err(|_| AudioError::QueueFull)
    }

    pub fn set_router(&mut self, controls: RouterControls) -> Result<(), AudioError> {
        self.cmd_tx
            .push(EngineCommand::SetRouter(controls))
            .map_err(|_| AudioError::QueueFull)
    }

    /// Resamples a WAV clip off the audio thread, then atomically swaps it in.
    pub fn set_wav_clip(&mut self, clip: Option<WavClip>) -> Result<(), AudioError> {
        self.drain_retired();
        let next = clip.map(|c| Arc::new(c.resample_to(self.sample_rate)));
        self.cmd_tx
            .push(EngineCommand::SetWavClip(next.clone()))
            .map_err(|_| AudioError::QueueFull)?;
        if let Some(prev) = std::mem::replace(&mut self.active_wav, next) {
            self.retiring_wavs.push_back(prev);
        }
        Ok(())
    }

    /// Atomically swaps `processor` and its paired control-thread `owner` into the engine
    /// without dropping the previous processor on the audio thread.
    pub fn swap_processor_with_owner(
        &mut self,
        processor: Option<P>,
        owner: Option<O>,
    ) -> Result<(), AudioError> {
        let tagged = processor.map(|p| {
            let id = self.next_processor_id;
            self.next_processor_id = self.next_processor_id.wrapping_add(1);
            (id, p)
        });
        let next_id = tagged.as_ref().map(|(id, _)| *id);
        self.cmd_tx
            .push(EngineCommand::SwapProcessor(tagged))
            .map_err(|_| AudioError::QueueFull)?;
        let prev_owner = std::mem::replace(&mut self.active_owner, owner);
        let prev_id = std::mem::replace(&mut self.active_processor_id, next_id);
        if let (Some(id), Some(prev)) = (prev_id, prev_owner) {
            self.retiring_owners.push_back((id, prev));
        }
        Ok(())
    }

    /// Atomically swaps `processor` into the audio thread without dropping the previous one there.
    pub fn swap_processor(&mut self, processor: Option<P>) -> Result<(), AudioError> {
        self.swap_processor_with_owner(processor, None)
    }

    /// Atomically swaps `processor` and its paired control-thread `owner` into the engine
    /// using a click-free 64-sample equal-power crossfade on the audio thread.
    pub fn swap_processor_with_owner_crossfaded(
        &mut self,
        processor: Option<P>,
        owner: Option<O>,
    ) -> Result<(), AudioError> {
        let tagged = processor.map(|p| {
            let id = self.next_processor_id;
            self.next_processor_id = self.next_processor_id.wrapping_add(1);
            (id, p)
        });
        let next_id = tagged.as_ref().map(|(id, _)| *id);
        self.cmd_tx
            .push(EngineCommand::SwapProcessorCrossfaded(tagged))
            .map_err(|_| AudioError::QueueFull)?;
        let prev_owner = std::mem::replace(&mut self.active_owner, owner);
        let prev_id = std::mem::replace(&mut self.active_processor_id, next_id);
        if let (Some(id), Some(prev)) = (prev_id, prev_owner) {
            self.retiring_owners.push_back((id, prev));
        }
        Ok(())
    }

    /// Atomically swaps `processor` into the audio thread using a click-free 64-sample
    /// equal-power crossfade without dropping the previous one on the audio thread.
    pub fn swap_processor_crossfaded(&mut self, processor: Option<P>) -> Result<(), AudioError> {
        self.swap_processor_with_owner_crossfaded(processor, None)
    }

    /// Requests a reset on the active audio-thread processor.
    pub fn reset_processor(&mut self) -> Result<(), AudioError> {
        self.cmd_tx
            .push(EngineCommand::ResetProcessor)
            .map_err(|_| AudioError::QueueFull)
    }

    pub fn metrics(&self) -> IoMetrics {
        self.metrics.load()
    }

    pub fn output_scope(&self, dst: &mut Vec<f32>) {
        self.metrics.load_scope(dst);
    }

    pub fn drain_out_events(&mut self) -> Vec<P::OutEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.out_event_rx.pop() {
            out.push(ev);
        }
        out
    }

    /// Drains and drops all retired audio-thread resources on the control thread.
    ///
    /// Each retired processor `P` drops before its paired control-thread owner `O`.
    pub fn drain_retired(&mut self) {
        while let Ok(item) = self.retire_rx.pop() {
            match item {
                RetiredResource::Processor(id, proc) => {
                    drop(proc);
                    while self
                        .retiring_owners
                        .front()
                        .is_some_and(|(owner_id, _)| *owner_id <= id)
                    {
                        drop(self.retiring_owners.pop_front());
                    }
                }
                RetiredResource::Wav(arc) => {
                    drop(arc);
                    self.retiring_wavs.pop_front();
                }
            }
        }
    }
}

impl<P: AudioProcessor> AudioControl<P, ()> {
    /// Drains retired resources from the audio thread, returning retired processors to the caller.
    pub fn drain_retired_processors(&mut self) -> Vec<P> {
        let mut retired = Vec::new();
        while let Ok(item) = self.retire_rx.pop() {
            match item {
                RetiredResource::Processor(id, proc) => {
                    retired.push(proc);
                    while self
                        .retiring_owners
                        .front()
                        .is_some_and(|(owner_id, _)| *owner_id <= id)
                    {
                        self.retiring_owners.pop_front();
                    }
                }
                RetiredResource::Wav(arc) => {
                    drop(arc);
                    self.retiring_wavs.pop_front();
                }
            }
        }
        retired
    }
}

/// Output of one deterministic block step on [`DummyAudioDriver`].
#[derive(Debug, Clone)]
pub struct DummyBlockOutput<E> {
    pub channels: [Vec<f32>; 2],
    pub metrics: IoMetrics,
    pub out_events: Vec<E>,
}

/// Deterministic headless audio driver stepping exact sample blocks without audio hardware.
///
/// Field declaration order keeps `core` ahead of `control` so the active processor `P`
/// drops before its paired control-thread owner `O`.
pub struct DummyAudioDriver<P: AudioProcessor, O = ()> {
    core: AudioProcessorCore<P>,
    control: AudioControl<P, O>,
}

impl<P: AudioProcessor, O> DummyAudioDriver<P, O> {
    pub fn new(sample_rate: f64, max_block_size: usize) -> Self {
        let (control, core) =
            AudioProcessorCore::pair_with_owner(sample_rate, max_block_size, None);
        Self { core, control }
    }

    pub fn control(&self) -> &AudioControl<P, O> {
        &self.control
    }

    pub fn control_mut(&mut self) -> &mut AudioControl<P, O> {
        &mut self.control
    }

    /// Steps exactly `frames` samples and returns rendered stereo audio, metrics, and events.
    pub fn step_block(
        &mut self,
        live_input: Option<&[&[f32]]>,
        frames: usize,
    ) -> Result<DummyBlockOutput<P::OutEvent>, AudioError> {
        let mut out_l = vec![0.0f32; frames];
        let mut out_r = vec![0.0f32; frames];
        let metrics = self.step_block_into(live_input, &mut out_l, &mut out_r, frames)?;
        let out_events = self.control.drain_out_events();
        Ok(DummyBlockOutput {
            channels: [out_l, out_r],
            metrics,
            out_events,
        })
    }

    /// Steps `frames` samples into caller-provided buffers with zero heap allocations.
    pub fn step_block_into(
        &mut self,
        live_input: Option<&[&[f32]]>,
        out_left: &mut [f32],
        out_right: &mut [f32],
        frames: usize,
    ) -> Result<IoMetrics, AudioError> {
        let live_pair = live_input.and_then(|chs| match chs {
            [] => None,
            [mono] => Some((*mono, *mono)),
            [l, r, ..] => Some((*l, *r)),
        });
        let mut pos = 0;
        let mut last_metrics = self.control.metrics();
        while pos < frames {
            let chunk = (frames - pos).min(self.core.max_block_size());
            let live_chunk = live_pair.map(|(l, r)| {
                let end_l = (pos + chunk).min(l.len());
                let end_r = (pos + chunk).min(r.len());
                let start_l = pos.min(end_l);
                let start_r = pos.min(end_r);
                (&l[start_l..end_l], &r[start_r..end_r])
            });
            last_metrics = self.core.render_block(
                live_chunk,
                &mut out_left[pos..pos + chunk],
                &mut out_right[pos..pos + chunk],
                chunk,
            )?;
            pos += chunk;
        }
        Ok(last_metrics)
    }
}

#[inline(always)]
fn finite_or_zero_f32(x: f32) -> f32 {
    if x.is_finite() { x } else { 0.0 }
}

fn build_crossfade_tables() -> ([f32; CROSSFADE_SAMPLES], [f32; CROSSFADE_SAMPLES]) {
    let mut fade_cos = [0.0f32; CROSSFADE_SAMPLES];
    let mut fade_sin = [1.0f32; CROSSFADE_SAMPLES];
    let step = std::f64::consts::FRAC_PI_2 / (CROSSFADE_SAMPLES as f64);
    for k in 0..CROSSFADE_SAMPLES {
        let theta = ((k + 1) as f64) * step;
        fade_cos[k] = theta.cos().clamp(0.0, 1.0) as f32;
        fade_sin[k] = theta.sin().clamp(0.0, 1.0) as f32;
    }
    fade_cos[CROSSFADE_SAMPLES - 1] = 0.0;
    fade_sin[CROSSFADE_SAMPLES - 1] = 1.0;
    (fade_cos, fade_sin)
}

#[allow(clippy::too_many_arguments)]
fn render_processor_into<P: AudioProcessor>(
    proc_opt: &mut Option<(u64, P)>,
    in_l: &[f32],
    in_r: &[f32],
    dst_l: &mut [f32],
    dst_r: &mut [f32],
    n: usize,
    events: &[P::Event],
    out_events: &mut [P::OutEvent],
    out_event_tx: Option<&mut Producer<P::OutEvent>>,
) -> Result<(), AudioError> {
    if let Some((_, processor)) = proc_opt {
        let num_in = processor.num_inputs();
        let num_out = processor.num_outputs();
        let written = if num_in == 0 {
            if num_out <= 1 {
                let mut out_slices: [&mut [f32]; 1] = [&mut dst_l[..n]];
                let c = processor.process_block(&[], &mut out_slices, n, events, out_events)?;
                dst_r[..n].copy_from_slice(&dst_l[..n]);
                c
            } else {
                let mut out_slices: [&mut [f32]; 2] = [&mut dst_l[..n], &mut dst_r[..n]];
                processor.process_block(&[], &mut out_slices, n, events, out_events)?
            }
        } else if num_in == 1 {
            let in_slices: [&[f32]; 1] = [&in_l[..n]];
            if num_out <= 1 {
                let mut out_slices: [&mut [f32]; 1] = [&mut dst_l[..n]];
                let c =
                    processor.process_block(&in_slices, &mut out_slices, n, events, out_events)?;
                dst_r[..n].copy_from_slice(&dst_l[..n]);
                c
            } else {
                let mut out_slices: [&mut [f32]; 2] = [&mut dst_l[..n], &mut dst_r[..n]];
                processor.process_block(&in_slices, &mut out_slices, n, events, out_events)?
            }
        } else {
            let in_slices: [&[f32]; 2] = [&in_l[..n], &in_r[..n]];
            let mut out_slices: [&mut [f32]; 2] = [&mut dst_l[..n], &mut dst_r[..n]];
            processor.process_block(&in_slices, &mut out_slices, n, events, out_events)?
        };

        if let Some(tx) = out_event_tx {
            let count = written.min(out_events.len());
            for &ev in &out_events[..count] {
                let _ = tx.push(ev);
            }
        }
    } else {
        dst_l[..n].copy_from_slice(&in_l[..n]);
        dst_r[..n].copy_from_slice(&in_r[..n]);
    }
    Ok(())
}

fn measure_stereo(left: &[f32], right: &[f32]) -> ([f32; 2], [f32; 2]) {
    let n = left.len().min(right.len());
    if n == 0 {
        return ([0.0, 0.0], [0.0, 0.0]);
    }
    let (mut pl, mut pr) = (0.0f32, 0.0f32);
    let (mut sl, mut sr) = (0.0f64, 0.0f64);
    for i in 0..n {
        // Keep the f64 sums in frame order. Zeroing invalid samples lets the
        // two channels share the same arithmetic without branching around it.
        let l = finite_or_zero_f32(left[i]).abs();
        let r = finite_or_zero_f32(right[i]).abs();
        if l > pl {
            pl = l;
        }
        if r > pr {
            pr = r;
        }
        sl += f64::from(l) * f64::from(l);
        sr += f64::from(r) * f64::from(r);
    }
    let inv = 1.0 / (n as f64);
    (
        [pl, pr],
        [(sl * inv).sqrt() as f32, (sr * inv).sqrt() as f32],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measure_stereo_ignores_non_finite_samples() {
        let l = [1.0_f32, f32::NAN, f32::INFINITY, -1.0_f32];
        let r = [0.0_f32, 0.5_f32, f32::NEG_INFINITY, -0.5_f32];
        let (peak, rms) = measure_stereo(&l, &r);
        assert_eq!(peak, [1.0, 0.5]);
        assert!(rms[0].is_finite() && (rms[0] - (2.0_f32 / 4.0).sqrt()).abs() < 1e-6);
        assert!(rms[1].is_finite() && (rms[1] - (0.5_f32 / 4.0).sqrt()).abs() < 1e-6);
    }
}
