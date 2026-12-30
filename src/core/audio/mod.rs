pub mod decode;
#[cfg(windows)]
pub mod exclusive;
pub mod shared;
pub mod speed;

use crate::core::queue::QueueTransition;
use crate::core::stream::http_source::{EXPIRED_URL, NETWORK_ERROR};
use crate::core::types::{
    AnalysisConsumer, AudioCommand, AudioEvent, OutputFormatInfo, OutputMode, Playable,
    PlaybackSnapshot, SourceFormatInfo, TrackId, TrackSource, TransportState,
};
use crossbeam_channel::{Receiver, Sender, bounded};
use decode::{DecodeStep, TrackDecoder};
#[cfg(windows)]
use exclusive::ExclusiveOutput;
use ringbuf::HeapRb;
use ringbuf::traits::{Observer, Producer, Split};
use shared::{OutputSharedState, SharedOutput, TransitionStatus};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const BLOCK_FRAMES: usize = 256;
pub const MAX_CHANNELS: usize = 2;
/// Decoded sound waiting for the device: about half a second at 48 kHz.
const PCM_BLOCKS: usize = 96;

#[allow(dead_code)]
#[derive(Clone)]
pub struct PcmBlock {
    pub generation: u64,
    pub track_id: TrackId,
    pub start_ms: u64,
    pub end_ms: u64,
    pub valid_frames: usize,
    pub is_track_start: bool,
    pub is_track_end: bool,
    pub transition: Option<QueueTransition>,
    pub samples: [f32; BLOCK_FRAMES * MAX_CHANNELS],
}

impl Default for PcmBlock {
    fn default() -> Self {
        Self {
            generation: 0,
            track_id: 0,
            start_ms: 0,
            end_ms: 0,
            valid_frames: 0,
            is_track_start: false,
            is_track_end: false,
            transition: None,
            samples: [0.0; BLOCK_FRAMES * MAX_CHANNELS],
        }
    }
}

enum ActiveOutput {
    Shared(SharedOutput),
    #[cfg(windows)]
    Exclusive(ExclusiveOutput),
    #[cfg(test)]
    Simulated(OutputFormatInfo),
}

impl ActiveOutput {
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn set_running(&self, running: bool) {
        match self {
            Self::Shared(s) => s.set_running(running),
            #[cfg(windows)]
            Self::Exclusive(_) => {}
            #[cfg(test)]
            Self::Simulated(_) => {}
        }
    }

    fn info(&self) -> &OutputFormatInfo {
        match self {
            Self::Shared(s) => s.info(),
            #[cfg(windows)]
            Self::Exclusive(e) => e.info(),
            #[cfg(test)]
            Self::Simulated(info) => info,
        }
    }
}

pub struct AudioEngine {
    pub cmd_tx: Sender<AudioCommand>,
    pub evt_rx: Receiver<AudioEvent>,
    shared_state: Arc<OutputSharedState>,
    snapshot_meta: Arc<std::sync::Mutex<SnapshotMeta>>,
    _control_thread: Option<JoinHandle<()>>,
}

#[derive(Default, Clone)]
struct SnapshotMeta {
    duration_ms: Option<u64>,
    output_format: Option<OutputFormatInfo>,
    source_format: Option<SourceFormatInfo>,
    seekable: bool,
    state: TransportState,
}

impl AudioEngine {
    /// The output stream died since the last call: the caller should open it again.
    pub fn take_stream_lost(&self) -> bool {
        self.shared_state.stream_lost.swap(false, Ordering::AcqRel)
    }

    #[cfg(test)]
    pub(crate) fn lose_stream(&self) {
        self.shared_state.stream_lost.store(true, Ordering::Release);
    }

    pub fn start(
        initial_volume: f32,
        initial_device: Option<String>,
        initial_mode: OutputMode,
    ) -> Result<(Self, AnalysisConsumer, u32), String> {
        let (cmd_tx, cmd_rx) = bounded::<AudioCommand>(64);
        let (evt_tx, evt_rx) = bounded::<AudioEvent>(128);

        let shared_state = Arc::new(OutputSharedState::new(initial_volume));
        let snapshot_meta = Arc::new(std::sync::Mutex::new(SnapshotMeta::default()));
        let mut fallback_msg = None;

        let mut try_output = |device: Option<&str>| {
            open_output(device, initial_mode, &shared_state).or_else(|error| {
                if initial_mode == OutputMode::Shared {
                    return Err(error);
                }
                let opened = open_output(device, OutputMode::Shared, &shared_state)?;
                fallback_msg = Some(format!("Exclusive недоступен ({error}) → Shared"));
                Ok(opened)
            })
        };
        let opened = match try_output(initial_device.as_deref()) {
            Ok(opened) => opened,
            Err(error) if initial_device.is_some() => {
                let opened = try_output(None)?;
                fallback_msg = Some(format!("{error} · выбран системный выход"));
                opened
            }
            Err(error) => return Err(error),
        };
        let OpenedOutput {
            output,
            pcm: prod,
            analysis: analysis_cons,
        } = opened;
        let out_info = output.info().clone();
        let out_rate = out_info.sample_rate;
        if let Ok(mut m) = snapshot_meta.lock() {
            m.output_format = Some(out_info);
        }
        if let Some(message) = fallback_msg {
            let _ = evt_tx.send(AudioEvent::Error {
                message,
                recoverable: true,
            });
        }

        let shared_clone = shared_state.clone();
        let meta_clone = snapshot_meta.clone();

        let handle = std::thread::Builder::new()
            .name("audio-control".into())
            .spawn(move || {
                run_control_loop(
                    cmd_rx,
                    evt_tx,
                    prod,
                    output,
                    shared_clone,
                    meta_clone,
                    open_output,
                );
            })
            .map_err(|e| format!("Не удалось запустить аудиопоток: {e}"))?;

        Ok((
            Self {
                cmd_tx,
                evt_rx,
                shared_state,
                snapshot_meta,
                _control_thread: Some(handle),
            },
            analysis_cons,
            out_rate,
        ))
    }

    #[cfg(test)]
    pub(crate) fn for_test(volume: f32) -> (Self, Receiver<AudioCommand>, Sender<AudioEvent>) {
        let (cmd_tx, commands) = bounded(64);
        let (events, evt_rx) = bounded(128);
        let engine = Self {
            cmd_tx,
            evt_rx,
            shared_state: Arc::new(OutputSharedState::new(volume)),
            snapshot_meta: Arc::new(std::sync::Mutex::new(SnapshotMeta::default())),
            _control_thread: None,
        };
        (engine, commands, events)
    }

    #[cfg(test)]
    pub(crate) fn for_stream_test() -> (Self, impl FnMut() -> Option<PcmBlock>) {
        Self::for_stream_test_with(16)
    }

    #[cfg(test)]
    pub(crate) fn for_stream_test_with(blocks: usize) -> (Self, impl FnMut() -> Option<PcmBlock>) {
        use ringbuf::traits::Consumer;
        let (cmd_tx, cmd_rx) = bounded(64);
        let (evt_tx, evt_rx) = bounded(128);
        let shared_state = Arc::new(OutputSharedState::new(1.0));
        let snapshot_meta = Arc::new(std::sync::Mutex::new(SnapshotMeta::default()));
        let (pcm, mut output) = HeapRb::<PcmBlock>::new(blocks).split();
        let format = OutputFormatInfo {
            device_name: "Test".into(),
            sample_rate: 48_000,
            channels: 1,
            mode: OutputMode::Shared,
        };
        let shared = shared_state.clone();
        let meta = snapshot_meta.clone();
        let thread = std::thread::spawn(move || {
            run_control_loop(
                cmd_rx,
                evt_tx,
                pcm,
                ActiveOutput::Simulated(format),
                shared,
                meta,
                |_, _, _| Err("Test output".into()),
            );
        });
        let shared = shared_state.clone();
        let pull = move || {
            if shared.paused.load(Ordering::Acquire) {
                return None;
            }
            let generation = shared.active_generation.load(Ordering::Acquire);
            while let Some(block) = output.try_pop() {
                if block.generation != generation || !shared.accept_block(&block) {
                    continue;
                }
                if block.is_track_end {
                    shared
                        .ended_generation
                        .store(block.generation, Ordering::Release);
                } else {
                    shared
                        .current_track_id
                        .store(block.track_id, Ordering::Relaxed);
                    shared.position_ms.store(block.end_ms, Ordering::Release);
                }
                return Some(block);
            }
            None
        };
        (
            Self {
                cmd_tx,
                evt_rx,
                shared_state,
                snapshot_meta,
                _control_thread: Some(thread),
            },
            pull,
        )
    }

    #[cfg(test)]
    pub(crate) fn set_test_state(&self, state: TransportState) {
        self.snapshot_meta.lock().unwrap().state = state;
    }

    pub fn set_volume(&self, volume: f32) {
        self.shared_state.set_volume(volume);
    }

    pub fn set_queue_revision(&self, revision: u64) {
        self.shared_state.set_queue_revision(revision);
    }

    pub fn transition_consumed(&self, token: u64) -> bool {
        self.shared_state.transition_consumed(token)
    }

    #[cfg(test)]
    pub(crate) fn transition_armed(&self, token: u64) -> bool {
        matches!(
            self.shared_state.transition_status(token),
            TransitionStatus::Waiting
        )
    }

    pub fn snapshot(&self) -> PlaybackSnapshot {
        let meta = self
            .snapshot_meta
            .lock()
            .map(|m| m.clone())
            .unwrap_or_default();
        let track_raw = self.shared_state.current_track_id.load(Ordering::Relaxed);
        PlaybackSnapshot {
            track_id: if track_raw == 0 {
                None
            } else {
                Some(track_raw)
            },
            generation: self.shared_state.active_generation.load(Ordering::Relaxed),
            position_ms: self.shared_state.position_ms.load(Ordering::Relaxed),
            duration_ms: meta.duration_ms,
            state: meta.state,
            volume: self.shared_state.volume_linear_ui(),
            underruns: self.shared_state.underruns.load(Ordering::Relaxed),
            output_format: meta.output_format,
            source_format: meta.source_format,
            seekable: meta.seekable,
        }
    }

    pub fn shutdown(&mut self) {
        let _ = self.cmd_tx.send(AudioCommand::Shutdown);
        if let Some(h) = self._control_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct OpenedOutput {
    output: ActiveOutput,
    pcm: ringbuf::HeapProd<PcmBlock>,
    analysis: AnalysisConsumer,
}

fn open_output(
    device_name: Option<&str>,
    mode: OutputMode,
    shared: &Arc<OutputSharedState>,
) -> Result<OpenedOutput, String> {
    allocate_output(|consumer, analysis_producer| match mode {
        #[cfg(windows)]
        OutputMode::Exclusive => Ok(ActiveOutput::Exclusive(ExclusiveOutput::open_by_name(
            device_name,
            consumer,
            analysis_producer,
            shared.clone(),
        )?)),
        _ => Ok(ActiveOutput::Shared(SharedOutput::open_by_name(
            device_name,
            consumer,
            analysis_producer,
            shared.clone(),
        )?)),
    })
}

fn allocate_output(
    open: impl FnOnce(
        ringbuf::HeapCons<PcmBlock>,
        ringbuf::HeapProd<(f32, f32)>,
    ) -> Result<ActiveOutput, String>,
) -> Result<OpenedOutput, String> {
    let (pcm, consumer) = HeapRb::<PcmBlock>::new(PCM_BLOCKS).split();
    let (analysis_producer, analysis) = HeapRb::<(f32, f32)>::new(16384).split();
    let output = open(consumer, analysis_producer)?;
    Ok(OpenedOutput {
        output,
        pcm,
        analysis,
    })
}

fn reconnect_track(
    playable: &Playable,
    format: &OutputFormatInfo,
    position: u64,
    icy_tx: Sender<String>,
) -> Result<(TrackDecoder, u64), String> {
    let mut decoder =
        TrackDecoder::open(playable, format.sample_rate, format.channels, Some(icy_tx))?;
    let position = if position > 0 && decoder.capabilities().seekable {
        decoder.seek_ms(position)?
    } else {
        0
    };
    Ok((decoder, position))
}

/// How long the queue lasts until it is half empty; commands still wake the thread at once.
fn refill_wait(queued: usize, sample_rate: u32) -> Duration {
    let blocks = queued.saturating_sub(PCM_BLOCKS / 2) as u64;
    let ms = blocks * BLOCK_FRAMES as u64 * 1000 / u64::from(sample_rate.max(1));
    Duration::from_millis(ms.clamp(2, 200))
}

fn run_control_loop(
    cmd_rx: Receiver<AudioCommand>,
    evt_tx: Sender<AudioEvent>,
    mut prod: ringbuf::HeapProd<PcmBlock>,
    initial_output: ActiveOutput,
    shared: Arc<OutputSharedState>,
    meta: Arc<std::sync::Mutex<SnapshotMeta>>,
    open_output: impl Fn(
        Option<&str>,
        OutputMode,
        &Arc<OutputSharedState>,
    ) -> Result<OpenedOutput, String>,
) {
    let mut out_info = initial_output.info().clone();
    let mut output = Some(initial_output);
    let mut current: Option<TrackDecoder> = None;
    let mut current_playable: Option<Playable> = None;
    let mut primed: Option<(QueueTransition, Playable, TrackDecoder)> = None;
    let mut pending_transition: Option<(QueueTransition, Playable, TrackDecoder)> = None;
    let mut active_request_id = 0;
    let mut generation: u64 = 1;
    let mut playing = false;
    // Phone: the device stream stops after a short silence on pause and starts again on play.
    let mut stream_running = true;
    let mut idle_since: Option<Instant> = None;
    let mut active_track_id: Option<TrackId> = None;
    let mut last_reported_ended_gen: u64 = 0;
    // Half a second of sound is decoded ahead: fill it to the top, then sleep until half is
    // played, instead of waking for every five milliseconds of it.
    let mut filling = true;
    // Blocks queued since the last seek or track change; the older ones are thrown away unheard.
    let mut fresh = 0usize;
    // The track is decoded to its end and its last half second is still playing.
    let mut drained: Option<TrackDecoder> = None;

    let (icy_tx, icy_rx) = bounded::<String>(16);

    let set_state = |state: TransportState,
                     meta: &Arc<std::sync::Mutex<SnapshotMeta>>,
                     evt_tx: &Sender<AudioEvent>| {
        if let Ok(mut m) = meta.lock() {
            if m.state == state {
                return;
            }
            m.state = state;
        }
        let _ = evt_tx.send(AudioEvent::TransportChanged(state));
    };

    loop {
        if cfg!(target_os = "android") {
            if playing {
                idle_since = None;
                if !stream_running {
                    if let Some(output) = &output {
                        output.set_running(true);
                    }
                    stream_running = true;
                }
            } else if stream_running
                && idle_since.get_or_insert_with(Instant::now).elapsed()
                    > Duration::from_millis(600)
            {
                if let Some(output) = &output {
                    output.set_running(false);
                }
                stream_running = false;
            }
        }
        // Forward any ICY stream title updates from live radio
        while let Ok(title) = icy_rx.try_recv() {
            let _ = evt_tx.send(AudioEvent::StreamMetadata { title });
        }

        let mut pending_seek: Option<(u64, u64)> = None;
        let mut pending_vol: Option<f32> = None;
        let mut should_exit = false;

        let queued = prod.occupied_len().min(fresh);
        if queued <= PCM_BLOCKS / 2 {
            filling = true;
        } else if prod.vacant_len() == 0 {
            filling = false;
        }
        // Full of blocks from before a seek: the device throws them out within a few milliseconds.
        let clogged = filling && prod.vacant_len() == 0;
        let poll_timeout = if current.is_some() && (playing || !filling) {
            refill_wait(queued, out_info.sample_rate)
        } else {
            Duration::from_millis(15)
        };

        let first_cmd = if !playing && (clogged || pending_transition.is_some()) {
            // Paused: the device takes nothing, and a command wakes the thread anyway.
            cmd_rx.recv_timeout(Duration::from_millis(200)).ok()
        } else if pending_transition.is_some() || clogged {
            cmd_rx.recv_timeout(Duration::from_millis(3)).ok()
        } else if current.is_some() && playing && filling {
            cmd_rx.try_recv().ok()
        } else {
            cmd_rx.recv_timeout(poll_timeout).ok()
        };

        let mut cmds = Vec::new();
        if let Some(c) = first_cmd {
            cmds.push(c);
            while let Ok(next) = cmd_rx.try_recv() {
                cmds.push(next);
            }
            // A seek or another track empties the queue at once: fill it without waiting.
            filling = true;
        }

        if let Some((transition, _, _)) = &pending_transition {
            match shared.transition_status(transition.token) {
                TransitionStatus::Consumed => {
                    filling = true;
                    let (transition, playable, decoder) = pending_transition.take().unwrap();
                    let capabilities = decoder.capabilities();
                    let source_format = decoder.source_format().clone();
                    active_track_id = Some(playable.track_id);
                    current_playable = Some(playable);
                    current = Some(decoder);
                    if let Ok(mut m) = meta.lock() {
                        m.duration_ms = capabilities.duration_ms;
                        m.source_format = Some(source_format.clone());
                        m.seekable = capabilities.seekable;
                    }
                    let _ = evt_tx.send(AudioEvent::TrackChanged {
                        transition,
                        track_id: active_track_id.unwrap(),
                        source_format,
                        capabilities,
                        generation,
                    });
                }
                TransitionStatus::Cancelled => {
                    pending_transition = None;
                    fresh = 0;
                    filling = true;
                }
                TransitionStatus::Waiting => {}
            }
        }

        for cmd in cmds {
            match cmd {
                AudioCommand::Shutdown => {
                    shared.paused.store(true, Ordering::Release);
                    should_exit = true;
                    break;
                }
                AudioCommand::SetVolume(v) => {
                    pending_vol = Some(v.clamp(0.0, 1.0));
                }
                AudioCommand::Duck(gain) => shared.set_duck(gain),
                AudioCommand::Seek {
                    target_ms,
                    request_id,
                } => {
                    pending_seek = Some((target_ms, request_id));
                }
                AudioCommand::SetPaused(p) => {
                    playing = !p;
                    shared.paused.store(p, Ordering::Release);
                    if current.is_some() || pending_transition.is_some() || drained.is_some() {
                        set_state(
                            if p {
                                TransportState::Paused
                            } else {
                                TransportState::Playing
                            },
                            &meta,
                            &evt_tx,
                        );
                    }
                }
                AudioCommand::SetDevice {
                    request_id,
                    device_name,
                    mode,
                } => {
                    let was_paused = shared.paused.swap(true, Ordering::AcqRel);
                    let mut opened = open_output(device_name.as_deref(), mode, &shared);
                    let mut resume_ms = shared.position_ms.load(Ordering::Acquire);

                    // Exclusive WASAPI can require the current client to release the endpoint.
                    // Try opening alongside it first, so an unavailable endpoint usually leaves
                    // the old stream and its buffered PCM intact.
                    let released = if cfg!(windows)
                        && opened.is_err()
                        && output.is_some()
                        && (mode == OutputMode::Exclusive || out_info.mode == OutputMode::Exclusive)
                        && device_name
                            .as_ref()
                            .is_none_or(|name| *name == out_info.device_name)
                    {
                        drop(output.take());
                        resume_ms = shared.position_ms.load(Ordering::Acquire);
                        opened = open_output(device_name.as_deref(), mode, &shared);
                        true
                    } else {
                        false
                    };

                    let playing_track = current_playable.as_ref().filter(|_| {
                        current.is_some()
                            || playing
                            || meta.lock().is_ok_and(|m| m.state == TransportState::Paused)
                    });
                    let switched = opened.and_then(|opened| {
                        let resumed = playing_track
                            .map(|playable| {
                                reconnect_track(
                                    playable,
                                    opened.output.info(),
                                    resume_ms,
                                    icy_tx.clone(),
                                )
                            })
                            .transpose()
                            .map_err(|error| format!("Не удалось восстановить трек: {error}"))?;
                        Ok((opened, resumed))
                    });

                    match switched {
                        Ok((opened, resumed)) => {
                            // Drop the old callback before changing its generation or position.
                            out_info = opened.output.info().clone();
                            output = Some(opened.output);
                            drained = None;
                            stream_running = true;
                            idle_since = None;
                            prod = opened.pcm;
                            generation += 1;
                            fresh = 0;
                            shared
                                .active_generation
                                .store(generation, Ordering::Release);
                            primed = None;
                            pending_transition = None;
                            let mut restarted_vod = false;
                            if let Some((decoder, position)) = resumed {
                                let caps = decoder.capabilities();
                                restarted_vod = resume_ms > 0
                                    && !caps.seekable
                                    && playing_track.is_some_and(|p| {
                                        matches!(p.source, TrackSource::HttpVod { .. })
                                    });
                                if let Ok(mut m) = meta.lock() {
                                    m.seekable = caps.seekable;
                                    m.duration_ms = caps.duration_ms;
                                    m.source_format = Some(decoder.source_format().clone());
                                }
                                current = Some(decoder);
                                shared.position_ms.store(position, Ordering::Release);
                            }
                            if let Ok(mut m) = meta.lock() {
                                m.output_format = Some(out_info.clone());
                            }
                            shared.paused.store(was_paused, Ordering::Release);
                            let _ = evt_tx.send(AudioEvent::DeviceConfirmed {
                                request_id,
                                format: out_info.clone(),
                                analysis: opened.analysis,
                            });
                            if restarted_vod {
                                let _ = evt_tx.send(AudioEvent::Error {
                                    message:
                                        "Поток не поддерживает перемотку и воспроизводится с начала"
                                            .into(),
                                    recoverable: true,
                                });
                            }
                        }
                        Err(mut message) => {
                            let mut analysis = None;
                            if released {
                                match open_output(
                                    Some(&out_info.device_name),
                                    out_info.mode,
                                    &shared,
                                ) {
                                    Ok(restored) => {
                                        out_info = restored.output.info().clone();
                                        prod = restored.pcm;
                                        output = Some(restored.output);
                                        stream_running = true;
                                        idle_since = None;
                                        analysis = Some(restored.analysis);
                                        generation += 1;
                                        fresh = 0;
                                        shared
                                            .active_generation
                                            .store(generation, Ordering::Release);
                                        if let Some(decoder) = current.as_mut()
                                            && decoder.capabilities().seekable
                                        {
                                            match decoder.seek_ms(resume_ms) {
                                                Ok(position) => shared
                                                    .position_ms
                                                    .store(position, Ordering::Release),
                                                Err(error) => message.push_str(&format!(
                                                    " · позиция трека: {error}"
                                                )),
                                            }
                                        }
                                    }
                                    Err(error) => {
                                        message.push_str(&format!(
                                            " · прежний выход недоступен: {error}"
                                        ));
                                        playing = false;
                                        current = None;
                                        primed = None;
                                        pending_transition = None;
                                        set_state(TransportState::Stopped, &meta, &evt_tx);
                                    }
                                }
                            }
                            let active = output.as_ref().map(|output| output.info().clone());
                            if let Ok(mut m) = meta.lock() {
                                m.output_format = active.clone();
                            }
                            shared
                                .paused
                                .store(was_paused || active.is_none(), Ordering::Release);
                            let _ = evt_tx.send(AudioEvent::DeviceFailed {
                                request_id,
                                active,
                                analysis,
                                message,
                            });
                        }
                    }
                }
                AudioCommand::Stop => {
                    drained = None;
                    generation += 1;
                    fresh = 0;
                    shared
                        .active_generation
                        .store(generation, Ordering::Release);
                    shared.paused.store(true, Ordering::Release);
                    shared.current_track_id.store(0, Ordering::Release);
                    shared.position_ms.store(0, Ordering::Release);
                    current = None;
                    current_playable = None;
                    primed = None;
                    pending_transition = None;
                    active_track_id = None;
                    playing = false;
                    if let Ok(mut m) = meta.lock() {
                        m.duration_ms = None;
                        m.source_format = None;
                        m.seekable = false;
                    }
                    set_state(TransportState::Stopped, &meta, &evt_tx);
                }
                AudioCommand::PrimeNext {
                    playable,
                    transition,
                } => {
                    primed = None;
                    if let (Some(p), Some(transition)) = (playable, transition)
                        && transition.queue_revision == shared.current_queue_revision()
                        && matches!(p.source, crate::core::types::TrackSource::Local(_))
                        && let Ok(dec) =
                            TrackDecoder::open(&p, out_info.sample_rate, out_info.channels, None)
                    {
                        primed = Some((transition, p, dec));
                    }
                }
                AudioCommand::Open {
                    playable,
                    autoplay,
                    resume_ms,
                    request_id,
                } => {
                    pending_seek = None;
                    drained = None;
                    active_request_id = request_id;
                    pending_transition = None;
                    generation += 1;
                    fresh = 0;
                    shared
                        .active_generation
                        .store(generation, Ordering::Release);
                    shared.paused.store(true, Ordering::Release);
                    primed = None;
                    set_state(TransportState::Buffering, &meta, &evt_tx);

                    let opened = TrackDecoder::open(
                        &playable,
                        out_info.sample_rate,
                        out_info.channels,
                        Some(icy_tx.clone()),
                    )
                    .and_then(|mut decoder| {
                        let position = if let Some(target) = resume_ms
                            && decoder.capabilities().seekable
                        {
                            decoder.seek_ms(target).map_err(|error| {
                                format!("Не удалось восстановить позицию: {error}")
                            })?
                        } else {
                            0
                        };
                        for _ in 0..16 {
                            if prod.vacant_len() == 0 {
                                break;
                            }
                            match decoder.next_block(generation) {
                                DecodeStep::Block(block) => {
                                    if prod.try_push(block).is_ok() {
                                        fresh += 1;
                                    }
                                }
                                DecodeStep::Eof => break,
                                DecodeStep::Error(error) => return Err(error),
                            }
                        }
                        Ok((decoder, position))
                    });
                    match opened {
                        Ok((dec, position)) => {
                            let caps = dec.capabilities();
                            let src_fmt = dec.source_format().clone();
                            active_track_id = Some(playable.track_id);
                            current_playable = Some(playable.clone());
                            shared
                                .current_track_id
                                .store(playable.track_id, Ordering::Release);
                            shared.position_ms.store(position, Ordering::Release);
                            if let Ok(mut m) = meta.lock() {
                                m.duration_ms = caps.duration_ms;
                                m.source_format = Some(src_fmt.clone());
                                m.seekable = caps.seekable;
                            }
                            current = Some(dec);

                            playing = autoplay;
                            shared.paused.store(!autoplay, Ordering::Release);
                            let _ = evt_tx.send(AudioEvent::Opened {
                                track_id: playable.track_id,
                                capabilities: caps,
                                source_format: src_fmt,
                                generation,
                                request_id,
                            });
                            set_state(
                                if autoplay {
                                    TransportState::Playing
                                } else {
                                    TransportState::Paused
                                },
                                &meta,
                                &evt_tx,
                            );
                        }
                        Err(e) => {
                            current = None;
                            current_playable = None;
                            active_track_id = None;
                            playing = false;
                            set_state(TransportState::Stopped, &meta, &evt_tx);
                            report_source_error(
                                &evt_tx,
                                format!("Не удалось открыть поток: {e}"),
                                request_id,
                                playable.track_id,
                                resume_ms.unwrap_or(0),
                                autoplay,
                            );
                        }
                    }
                }
            }
        }

        if should_exit {
            break;
        }

        if let Some(v) = pending_vol {
            shared.set_volume(v);
        }

        if pending_seek.is_some() && current.is_none() {
            // A seek back from the last half second.
            current = drained.take();
        }
        if let Some((target_ms, request_id)) = pending_seek
            && let Some(dec) = current.as_mut()
        {
            pending_transition = None;
            primed = None;
            generation += 1;
            fresh = 0;
            shared
                .active_generation
                .store(generation, Ordering::Release);
            match dec.seek_ms(target_ms) {
                Ok(actual_ms) => {
                    shared.position_ms.store(actual_ms, Ordering::Release);
                    let _ = evt_tx.send(AudioEvent::SeekCompleted {
                        request_id,
                        actual_ms,
                    });
                }
                Err(e) => {
                    report_source_error(
                        &evt_tx,
                        format!("Ошибка перемотки: {e}"),
                        active_request_id,
                        active_track_id.unwrap_or(0),
                        shared.position_ms.load(Ordering::Acquire),
                        playing,
                    );
                    if e.contains(EXPIRED_URL) || e.contains(NETWORK_ERROR) {
                        current = None;
                        playing = false;
                        shared.paused.store(true, Ordering::Release);
                        set_state(TransportState::Stopped, &meta, &evt_tx);
                    }
                }
            }
        }

        let ended_gen = shared.ended_generation.load(Ordering::Acquire);
        if ended_gen == generation && ended_gen != last_reported_ended_gen {
            last_reported_ended_gen = ended_gen;
            drained = None;
            if let Some(tid) = active_track_id {
                playing = false;
                shared.paused.store(true, Ordering::Release);
                set_state(TransportState::Stopped, &meta, &evt_tx);
                let _ = evt_tx.send(AudioEvent::Ended {
                    track_id: tid,
                    request_id: active_request_id,
                });
            }
        }

        // The next track goes on right behind the first block of it: with that one alone the
        // device would run dry at the seam before this thread wakes.
        if let Some((transition, _, decoder)) = pending_transition.as_mut() {
            while prod.vacant_len() > 0 {
                match decoder.next_block(generation) {
                    DecodeStep::Block(mut block) => {
                        block.transition = Some(*transition);
                        if prod.try_push(block).is_err() {
                            break;
                        }
                        fresh = (fresh + 1).min(PCM_BLOCKS);
                    }
                    // Its end or an error is met again when it has become the current track.
                    DecodeStep::Eof | DecodeStep::Error(_) => break,
                }
            }
        }

        if current.is_some() && pending_transition.is_none() && filling {
            let mut pushed = 0;
            while prod.vacant_len() > 0 && pushed < 8 {
                let step = match current.as_mut() {
                    Some(d) => d.next_block(generation),
                    None => break,
                };
                match step {
                    DecodeStep::Block(b) => {
                        if prod.try_push(b).is_err() {
                            break;
                        }
                        fresh = (fresh + 1).min(PCM_BLOCKS);
                        pushed += 1;
                    }
                    DecodeStep::Eof => {
                        if let Some((transition, playable, mut decoder)) = primed.take()
                            && let DecodeStep::Block(mut block) = decoder.next_block(generation)
                            && shared.arm_transition(transition)
                        {
                            block.transition = Some(transition);
                            if prod.try_push(block).is_ok() {
                                fresh = (fresh + 1).min(PCM_BLOCKS);
                            }
                            pending_transition = Some((transition, playable, decoder));
                        } else {
                            let eof_block = PcmBlock {
                                generation,
                                track_id: active_track_id.unwrap_or(0),
                                is_track_end: true,
                                ..PcmBlock::default()
                            };
                            if prod.try_push(eof_block).is_ok() {
                                fresh = (fresh + 1).min(PCM_BLOCKS);
                                drained = current.take();
                            }
                        }
                        break;
                    }
                    DecodeStep::Error(e) => {
                        let autoplay = playing;
                        playing = false;
                        shared.paused.store(true, Ordering::Release);
                        let position_ms = shared.position_ms.load(Ordering::Acquire);
                        set_state(TransportState::Stopped, &meta, &evt_tx);
                        report_source_error(
                            &evt_tx,
                            e,
                            active_request_id,
                            active_track_id.unwrap_or(0),
                            position_ms,
                            autoplay,
                        );
                        current = None;
                        break;
                    }
                }
            }
        }
    }
}

fn report_source_error(
    events: &Sender<AudioEvent>,
    message: String,
    request_id: u64,
    track_id: TrackId,
    position_ms: u64,
    autoplay: bool,
) {
    let network = message.contains(NETWORK_ERROR);
    let event = if network || message.contains(EXPIRED_URL) {
        AudioEvent::SourceExpired {
            network,
            request_id,
            track_id,
            position_ms,
            autoplay,
        }
    } else {
        AudioEvent::Error {
            message,
            recoverable: true,
        }
    };
    let _ = events.send(event);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::fft::{AudioAnalyzer, FFT_SIZE};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    fn simulated_output(
        device: Option<&str>,
        mode: OutputMode,
        _shared: &Arc<OutputSharedState>,
    ) -> Result<OpenedOutput, String> {
        let (device_name, sample_rate) = match device {
            Some("USB DAC") => ("USB DAC", 96_000),
            None => ("Default", 48_000),
            _ => return Err("нет такого устройства".into()),
        };
        allocate_output(|_, mut producer| {
            for i in 0..FFT_SIZE {
                let t = i as f32 / sample_rate as f32;
                let sample = (std::f32::consts::TAU * 1300.0 * t).sin() * 0.6;
                producer.try_push((sample, sample)).unwrap();
            }
            Ok(ActiveOutput::Simulated(OutputFormatInfo {
                device_name: device_name.into(),
                sample_rate,
                channels: 2,
                mode,
            }))
        })
    }

    fn strongest_band(analysis: &mut AudioAnalyzer) -> usize {
        let frame = analysis.update(0.1, true);
        assert!(frame.energy > 0.01);
        frame
            .bands
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.total_cmp(b))
            .unwrap()
            .0
    }

    /// A device that plays in real time, eight blocks at once; returns how long it was silent.
    fn silence_after(
        pull: &mut impl FnMut() -> Option<PcmBlock>,
        wanted: impl Fn(&PcmBlock) -> bool,
        time: Duration,
    ) -> Duration {
        let block = Duration::from_micros(BLOCK_FRAMES as u64 * 1_000_000 / 48_000);
        let end = Instant::now() + time;
        let (mut heard, mut dry) = (false, Duration::ZERO);
        while Instant::now() < end {
            for _ in 0..4 {
                match pull() {
                    Some(b) if wanted(&b) => heard = true,
                    Some(_) => {}
                    None if heard => dry += block,
                    None => {}
                }
            }
            std::thread::sleep(block * 4);
        }
        assert!(heard, "nothing was played");
        dry
    }

    fn silent_wav(name: &str, seconds: f32) -> (std::path::PathBuf, Playable) {
        let bytes = (seconds * 48_000.0) as usize * 2;
        let mut wav = Vec::with_capacity(44 + bytes);
        wav.extend(b"RIFF");
        wav.extend((bytes as u32 + 36).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(48_000u32.to_le_bytes());
        wav.extend(96_000u32.to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend((bytes as u32).to_le_bytes());
        wav.resize(44 + bytes, 0);
        let path = std::env::temp_dir().join(format!("music-{}-{name}.wav", std::process::id()));
        std::fs::write(&path, wav).unwrap();
        let playable = Playable {
            track_id: 7,
            title: name.into(),
            artist: String::new(),
            duration_ms: None,
            source: TrackSource::Local(path.clone()),
        };
        (path, playable)
    }

    fn open(engine: &AudioEngine, playable: Playable) {
        engine
            .cmd_tx
            .send(AudioCommand::Open {
                playable,
                autoplay: true,
                resume_ms: None,
                request_id: 1,
            })
            .unwrap();
    }

    fn wait_for(engine: &AudioEngine, state: TransportState) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while engine.snapshot().state != state {
            assert!(Instant::now() < deadline, "never became {state:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn seeking_does_not_leave_a_hole_behind_the_old_blocks() {
        let (path, playable) = silent_wav("seek", 30.0);
        let (engine, mut pull) = AudioEngine::for_stream_test_with(PCM_BLOCKS);
        open(&engine, playable);
        wait_for(&engine, TransportState::Playing);
        let mut dry = Duration::ZERO;
        for (n, target_ms) in [12_000u64, 3_000, 20_000, 8_000].into_iter().enumerate() {
            silence_after(&mut pull, |_| true, Duration::from_millis(330));
            engine
                .cmd_tx
                .send(AudioCommand::Seek {
                    target_ms,
                    request_id: n as u64 + 2,
                })
                .unwrap();
            dry += silence_after(
                &mut pull,
                move |b| b.start_ms.abs_diff(target_ms) < 400,
                Duration::from_millis(260),
            );
        }
        std::fs::remove_file(path).unwrap();
        // The old loop slept up to 200 ms after each of these seeks.
        assert!(dry < Duration::from_millis(90), "silent for {dry:?}");
    }

    #[test]
    fn a_track_can_be_paused_and_rewound_in_its_last_half_second() {
        let (path, playable) = silent_wav("tail", 0.4);
        let (engine, mut pull) = AudioEngine::for_stream_test_with(PCM_BLOCKS);
        open(&engine, playable);
        wait_for(&engine, TransportState::Playing);
        // All of it is decoded by now, most of it still waits to be played.
        std::thread::sleep(Duration::from_millis(60));
        assert!(pull().is_some());
        engine.cmd_tx.send(AudioCommand::SetPaused(true)).unwrap();
        wait_for(&engine, TransportState::Paused);
        engine.cmd_tx.send(AudioCommand::SetPaused(false)).unwrap();
        wait_for(&engine, TransportState::Playing);
        engine
            .cmd_tx
            .send(AudioCommand::Seek {
                target_ms: 0,
                request_id: 2,
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut again = 0;
        loop {
            match pull() {
                Some(block) if block.is_track_end => break,
                Some(_) => again += 1,
                None => std::thread::sleep(Duration::from_millis(1)),
            }
            assert!(Instant::now() < deadline, "no end after the seek");
        }
        std::fs::remove_file(path).unwrap();
        assert!(again > 60, "only {again} blocks after the seek");
        wait_for(&engine, TransportState::Stopped);
    }

    #[test]
    fn control_loop_reports_actual_output_and_hands_off_its_analysis_ring() {
        let (cmd_tx, cmd_rx) = bounded(8);
        let (evt_tx, evt_rx) = bounded(8);
        let shared = Arc::new(OutputSharedState::new(0.8));
        let meta = Arc::new(std::sync::Mutex::new(SnapshotMeta::default()));
        let initial = simulated_output(None, OutputMode::Shared, &shared).unwrap();
        let initial_band = strongest_band(&mut AudioAnalyzer::new(initial.analysis, 48_000));

        let worker = std::thread::spawn(move || {
            run_control_loop(
                cmd_rx,
                evt_tx,
                initial.pcm,
                initial.output,
                shared,
                meta,
                simulated_output,
            );
        });
        cmd_tx
            .send(AudioCommand::SetDevice {
                request_id: 17,
                device_name: Some("USB DAC".into()),
                mode: OutputMode::Exclusive,
            })
            .unwrap();
        let AudioEvent::DeviceConfirmed {
            request_id,
            format,
            analysis,
        } = evt_rx.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("expected confirmation");
        };
        assert_eq!(request_id, 17);
        assert_eq!(format.device_name, "USB DAC");
        assert_eq!(format.mode, OutputMode::Exclusive);
        assert_eq!(format.sample_rate, 96_000);
        let new_band = strongest_band(&mut AudioAnalyzer::new(analysis, format.sample_rate));
        assert!(
            initial_band.abs_diff(new_band) <= 1,
            "{initial_band} vs {new_band}"
        );

        cmd_tx
            .send(AudioCommand::SetDevice {
                request_id: 18,
                device_name: Some("missing".into()),
                mode: OutputMode::Shared,
            })
            .unwrap();
        let AudioEvent::DeviceFailed {
            request_id,
            active: Some(active),
            analysis: None,
            message,
        } = evt_rx.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("expected failure with the unchanged active output");
        };
        assert_eq!(request_id, 18);
        assert_eq!(active.device_name, format.device_name);
        assert_eq!(active.mode, format.mode);
        assert_eq!(active.sample_rate, format.sample_rate);
        assert!(message.contains("нет такого устройства"));

        cmd_tx.send(AudioCommand::Shutdown).unwrap();
        worker.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn exclusive_failure_on_current_endpoint_restores_previous_output_and_fft() {
        let (cmd_tx, cmd_rx) = bounded(8);
        let (evt_tx, evt_rx) = bounded(8);
        let shared = Arc::new(OutputSharedState::new(0.8));
        let meta = Arc::new(std::sync::Mutex::new(SnapshotMeta::default()));
        let initial = simulated_output(None, OutputMode::Shared, &shared).unwrap();
        let initial_format = initial.output.info().clone();
        let worker = std::thread::spawn(move || {
            run_control_loop(
                cmd_rx,
                evt_tx,
                initial.pcm,
                initial.output,
                shared,
                meta,
                |device, mode, shared| {
                    assert_eq!(device, Some("Default"));
                    if mode == OutputMode::Exclusive {
                        Err("Exclusive недоступен".into())
                    } else {
                        simulated_output(None, mode, shared)
                    }
                },
            );
        });
        cmd_tx
            .send(AudioCommand::SetDevice {
                request_id: 31,
                device_name: Some("Default".into()),
                mode: OutputMode::Exclusive,
            })
            .unwrap();
        let AudioEvent::DeviceFailed {
            request_id,
            active: Some(active),
            analysis: Some(analysis),
            message,
        } = evt_rx.recv_timeout(Duration::from_secs(2)).unwrap()
        else {
            panic!("expected confirmation of the restored stream in the failure event")
        };
        assert_eq!(request_id, 31);
        assert_eq!(active.device_name, initial_format.device_name);
        assert_eq!(active.mode, initial_format.mode);
        assert_eq!(active.sample_rate, initial_format.sample_rate);
        assert!(message.contains("Exclusive недоступен"));
        strongest_band(&mut AudioAnalyzer::new(analysis, active.sample_rate));
        cmd_tx.send(AudioCommand::Shutdown).unwrap();
        worker.join().unwrap();
    }

    fn wave_fixture() -> Vec<u8> {
        let samples = 48_000 * 2;
        let size = (samples * 2) as u32;
        let mut wav = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + size).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes()); // Linear PCM
        wav.extend(1u16.to_le_bytes()); // Mono
        wav.extend(48_000u32.to_le_bytes());
        wav.extend(96_000u32.to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend(size.to_le_bytes());
        for index in 0..samples {
            let value: i16 = if index < samples / 2 { -12_000 } else { 12_000 };
            wav.extend(value.to_le_bytes());
        }
        wav
    }

    #[test]
    fn reconnect_seeks_range_vod_and_restarts_vod_without_range() {
        for seekable in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/fixture.wav", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut request = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    request.push_str(&line);
                }
                assert!(request.to_ascii_lowercase().contains("range: bytes=0-"));
                let body = wave_fixture();
                let status = if seekable {
                    "206 Partial Content"
                } else {
                    "200 OK"
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                )
                .unwrap();
                if seekable {
                    write!(
                        stream,
                        "Content-Range: bytes 0-{}/{}\r\n",
                        body.len() - 1,
                        body.len()
                    )
                    .unwrap();
                }
                stream.write_all(b"\r\n").unwrap();
                stream.write_all(&body).unwrap();
            });
            let playable = Playable {
                track_id: 1,
                source: TrackSource::HttpVod {
                    url,
                    ext: "wav".into(),
                    headers: Vec::new(),
                    cover_url: None,
                },
                title: "fixture".into(),
                artist: String::new(),
                duration_ms: Some(2000),
            };
            let format = OutputFormatInfo {
                device_name: "New output".into(),
                sample_rate: 48_000,
                channels: 1,
                mode: OutputMode::Shared,
            };
            let (icy_tx, _) = bounded(1);
            let (mut decoder, position) =
                reconnect_track(&playable, &format, 1500, icy_tx).unwrap();
            assert_eq!(decoder.capabilities().seekable, seekable);
            assert_eq!(position, if seekable { 1500 } else { 0 });
            let DecodeStep::Block(block) = decoder.next_block(2) else {
                panic!("expected PCM after reconnect");
            };
            assert_eq!(block.start_ms, position);
            assert_eq!(block.samples[0].is_sign_positive(), seekable);
            server.join().unwrap();
        }
    }
}
