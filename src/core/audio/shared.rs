use crate::core::audio::PcmBlock;
use crate::core::queue::QueueTransition;
use crate::core::types::{OutputFormatInfo, OutputMode};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, Stream, StreamConfig};
use ringbuf::traits::{Consumer, Producer};
use ringbuf::{HeapCons, HeapProd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

const CONSUMED: u64 = 1 << 63;

pub(super) enum TransitionStatus {
    Waiting,
    Consumed,
    Cancelled,
}

pub struct OutputSharedState {
    queue_revision: AtomicU64,
    transition_gate: AtomicU64,
    /// Token of the transition that has happened last; the gate may already hold the next one.
    passed: AtomicU64,
    pub active_generation: AtomicU64,
    pub ended_generation: AtomicU64,
    pub current_track_id: AtomicU64,
    pub position_ms: AtomicU64,
    pub underruns: AtomicU64,
    pub paused: AtomicBool,
    /// The output stream died (device unplugged, route closed by the OS); the app reopens it.
    pub stream_lost: AtomicBool,
    volume_bits: AtomicU32,
    /// Extra gain while another app speaks (1.0 = none), separate from the user's volume.
    duck_bits: AtomicU32,
}

/// Ducking speed in dB per second: equal steps in dB sound like an even fade.
const DUCK_DOWN_DB_S: f32 = 40.0;
const DUCK_UP_DB_S: f32 = 25.0;

/// One sample of the ducking fade from `gain` towards `target`.
#[inline]
fn duck_step(gain: f32, target: f32, down: f32, up: f32) -> f32 {
    if gain > target {
        (gain * down).max(target)
    } else {
        (gain * up).min(target)
    }
}

fn db_per_sample(db_per_second: f32, sample_rate: f32) -> f32 {
    10.0f32.powf(db_per_second / 20.0 / sample_rate.max(1.0))
}

impl OutputSharedState {
    pub fn new(initial_volume: f32) -> Self {
        Self {
            queue_revision: AtomicU64::new(0),
            transition_gate: AtomicU64::new(0),
            passed: AtomicU64::new(0),
            active_generation: AtomicU64::new(0),
            ended_generation: AtomicU64::new(0),
            current_track_id: AtomicU64::new(0),
            position_ms: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            paused: AtomicBool::new(true),
            stream_lost: AtomicBool::new(false),
            volume_bits: AtomicU32::new(initial_volume.clamp(0.0, 1.0).to_bits()),
            duck_bits: AtomicU32::new(1.0f32.to_bits()),
        }
    }

    pub fn set_queue_revision(&self, revision: u64) {
        self.queue_revision.store(revision, Ordering::Release);
        let gate = self.transition_gate.load(Ordering::Acquire);
        if gate & CONSUMED == 0 {
            let _ =
                self.transition_gate
                    .compare_exchange(gate, 0, Ordering::AcqRel, Ordering::Acquire);
        }
    }

    pub fn current_queue_revision(&self) -> u64 {
        self.queue_revision.load(Ordering::Acquire)
    }

    pub fn arm_transition(&self, transition: QueueTransition) -> bool {
        if self.current_queue_revision() != transition.queue_revision {
            return false;
        }
        self.transition_gate
            .store(transition.token, Ordering::Release);
        if self.current_queue_revision() != transition.queue_revision {
            let _ = self.transition_gate.compare_exchange(
                transition.token,
                0,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            return false;
        }
        true
    }

    pub(super) fn transition_status(&self, token: u64) -> TransitionStatus {
        let gate = self.transition_gate.load(Ordering::Acquire);
        if gate == token | CONSUMED {
            TransitionStatus::Consumed
        } else if gate == token {
            TransitionStatus::Waiting
        } else {
            TransitionStatus::Cancelled
        }
    }

    pub fn transition_consumed(&self, token: u64) -> bool {
        self.transition_gate.load(Ordering::Acquire) == token | CONSUMED
    }

    pub(super) fn accept_block(&self, block: &PcmBlock) -> bool {
        let Some(transition) = block.transition else {
            return true;
        };
        // The first block turns the gate; the ones behind it belong to the same track.
        if self.passed.load(Ordering::Acquire) == transition.token {
            return true;
        }
        let passes = self.current_queue_revision() == transition.queue_revision
            && self
                .transition_gate
                .compare_exchange(
                    transition.token,
                    transition.token | CONSUMED,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok();
        if passes {
            self.passed.store(transition.token, Ordering::Release);
        }
        passes
    }

    pub fn set_volume(&self, v: f32) {
        self.volume_bits
            .store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    /// Level the music fades to (never 0: the fade multiplies).
    pub fn set_duck(&self, gain: f32) {
        self.duck_bits
            .store(gain.clamp(0.01, 1.0).to_bits(), Ordering::Relaxed);
    }

    fn duck(&self) -> f32 {
        f32::from_bits(self.duck_bits.load(Ordering::Relaxed))
    }

    pub fn volume_linear_ui(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed))
    }

    /// Logarithmic gain curve for natural loudness control (unity at 1.0).
    #[inline]
    pub fn target_gain(&self) -> f32 {
        let v = self.volume_linear_ui();
        if v <= 0.001 {
            0.0
        } else if v >= 0.999 {
            1.0
        } else {
            // -50 dB..0 dB curve
            let db = (v - 1.0) * 50.0;
            10.0f32.powf(db / 20.0)
        }
    }
}

pub fn list_output_devices() -> Vec<String> {
    let host = cpal::default_host();
    let Ok(devs) = host.output_devices() else {
        return Vec::new();
    };
    devs.filter_map(|d| d.description().ok().map(|desc| desc.name().to_string()))
        .collect()
}

pub struct SharedOutput {
    _stream: Stream,
    info: OutputFormatInfo,
}

impl SharedOutput {
    pub fn open_by_name(
        name: Option<&str>,
        cons: HeapCons<PcmBlock>,
        analysis_prod: HeapProd<(f32, f32)>,
        shared: Arc<OutputSharedState>,
    ) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = if let Some(target) = name {
            host.output_devices().ok().and_then(|mut iter| {
                iter.find(|d| {
                    d.description()
                        .map(|desc| desc.name() == target)
                        .unwrap_or(false)
                })
            })
        } else {
            host.default_output_device()
        }
        .ok_or_else(|| match name {
            Some(target) => format!("Аудиоустройство «{target}» не найдено"),
            None => "Системный аудиовыход не найден".to_string(),
        })?;

        Self::open_device(device, cons, analysis_prod, shared)
    }

    pub fn open_device(
        device: Device,
        cons: HeapCons<PcmBlock>,
        analysis_prod: HeapProd<(f32, f32)>,
        shared: Arc<OutputSharedState>,
    ) -> Result<Self, String> {
        let dev_name = device
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_else(|_| "Default Output".to_string());
        let default_cfg = device
            .default_output_config()
            .map_err(|e| format!("Не удалось получить конфигурацию аудио: {e}"))?;

        let sample_format = default_cfg.sample_format();
        let config: StreamConfig = default_cfg.into();
        let channels = config.channels.min(2);
        let sample_rate = config.sample_rate;

        let info = OutputFormatInfo {
            device_name: dev_name,
            sample_rate,
            channels,
            mode: OutputMode::Shared,
        };

        let lost = shared.clone();
        let mut engine_cb = CallbackState {
            duck_gain: shared.duck(),
            cons,
            analysis_prod,
            shared,
            channels: config.channels as usize,
            in_channels: channels as usize,
            current_block: None,
            block_frame_idx: 0,
            smoothed_gain: 0.0,
            ramp_step: 1.0 / ((sample_rate as f32 * 0.008).max(1.0)), // ~8 ms click-free ramp
            duck_down: db_per_sample(-DUCK_DOWN_DB_S, sample_rate as f32),
            duck_up: db_per_sample(DUCK_UP_DB_S, sample_rate as f32),
            was_starved: false,
        };

        // Android closes an AAudio stream when the route changes (a cable or headset goes
        // away); the stream then stays silent until it is opened again.
        let err_fn = move |err: cpal::Error| {
            if !matches!(
                err.kind(),
                cpal::ErrorKind::Xrun | cpal::ErrorKind::DeviceChanged
            ) {
                lost.stream_lost.store(true, Ordering::Release);
            }
        };

        let stream = match sample_format {
            SampleFormat::F32 => device
                .build_output_stream(
                    config,
                    move |data: &mut [f32], _| engine_cb.fill_f32(data),
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Ошибка открытия F32 потока: {e}"))?,
            SampleFormat::F64 => device
                .build_output_stream(
                    config,
                    move |data: &mut [f64], _| engine_cb.fill_f64(data),
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Ошибка открытия F64 потока: {e}"))?,
            SampleFormat::I32 => device
                .build_output_stream(
                    config,
                    move |data: &mut [i32], _| engine_cb.fill_i32(data),
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Ошибка открытия I32 потока: {e}"))?,
            SampleFormat::I16 => device
                .build_output_stream(
                    config,
                    move |data: &mut [i16], _| engine_cb.fill_i16(data),
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Ошибка открытия I16 потока: {e}"))?,
            SampleFormat::U16 => device
                .build_output_stream(
                    config,
                    move |data: &mut [u16], _| engine_cb.fill_u16(data),
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Ошибка открытия U16 потока: {e}"))?,
            other => return Err(format!("Неподдерживаемый формат вывода: {other:?}")),
        };

        stream
            .play()
            .map_err(|e| format!("Не удалось запустить поток вывода: {e}"))?;

        Ok(Self {
            _stream: stream,
            info,
        })
    }

    pub fn info(&self) -> &OutputFormatInfo {
        &self.info
    }

    /// Starts or stops the device stream itself (the phone stops it while paused, so Android
    /// sees the player as silent and other apps' sound can be detected).
    pub fn set_running(&self, running: bool) {
        let _ = if running {
            self._stream.play()
        } else {
            self._stream.pause()
        };
    }
}

struct CallbackState {
    cons: HeapCons<PcmBlock>,
    analysis_prod: HeapProd<(f32, f32)>,
    shared: Arc<OutputSharedState>,
    channels: usize,
    in_channels: usize,
    current_block: Option<PcmBlock>,
    block_frame_idx: usize,
    smoothed_gain: f32,
    ramp_step: f32,
    duck_gain: f32,
    duck_down: f32,
    duck_up: f32,
    was_starved: bool,
}

impl CallbackState {
    #[inline]
    fn next_stereo_frame(&mut self) -> (f32, f32) {
        let active_gen = self.shared.active_generation.load(Ordering::Acquire);
        let paused = self.shared.paused.load(Ordering::Acquire);
        let target_gain = if paused {
            0.0
        } else {
            self.shared.target_gain()
        };

        // Smooth gain ramp to prevent clicks on pause/resume/volume change
        if (self.smoothed_gain - target_gain).abs() <= self.ramp_step {
            self.smoothed_gain = target_gain;
        } else if self.smoothed_gain < target_gain {
            self.smoothed_gain += self.ramp_step;
        } else {
            self.smoothed_gain -= self.ramp_step;
        }

        if paused && self.smoothed_gain <= 0.0001 {
            return (0.0, 0.0);
        }
        // After the pause check: music paused while quiet fades in when it resumes.
        self.duck_gain = duck_step(
            self.duck_gain,
            self.shared.duck(),
            self.duck_down,
            self.duck_up,
        );

        // Discard stale generation blocks
        loop {
            if let Some(ref b) = self.current_block {
                if b.generation != active_gen || self.block_frame_idx >= b.valid_frames {
                    self.current_block = None;
                    self.block_frame_idx = 0;
                } else {
                    break;
                }
            }

            match self.cons.try_pop() {
                Some(b) => {
                    if b.generation != active_gen || !self.shared.accept_block(&b) {
                        continue;
                    }
                    if b.is_track_end {
                        self.shared
                            .ended_generation
                            .store(b.generation, Ordering::Release);
                        return (0.0, 0.0);
                    }
                    self.shared
                        .current_track_id
                        .store(b.track_id, Ordering::Relaxed);
                    self.shared.position_ms.store(b.start_ms, Ordering::Relaxed);
                    self.current_block = Some(b);
                    self.block_frame_idx = 0;
                    if self.was_starved {
                        self.smoothed_gain = 0.0;
                        self.was_starved = false;
                    }
                    break;
                }
                None => {
                    if !paused {
                        if !self.was_starved {
                            self.shared.underruns.fetch_add(1, Ordering::Relaxed);
                            self.was_starved = true;
                        }
                    }
                    return (0.0, 0.0);
                }
            }
        }

        if let Some(ref b) = self.current_block {
            let idx = self.block_frame_idx * self.in_channels;
            let (l, r) = if self.in_channels == 2 {
                (b.samples[idx], b.samples[idx + 1])
            } else {
                let m = b.samples[idx];
                (m, m)
            };
            self.block_frame_idx += 1;
            let _ = self.analysis_prod.try_push((l, r));
            let g = self.smoothed_gain * self.duck_gain;
            ((l * g).clamp(-1.0, 1.0), (r * g).clamp(-1.0, 1.0))
        } else {
            (0.0, 0.0)
        }
    }

    fn fill_f32(&mut self, data: &mut [f32]) {
        let ch = self.channels.max(1);
        for frame in data.chunks_mut(ch) {
            let (l, r) = self.next_stereo_frame();
            if ch >= 2 {
                frame[0] = l;
                frame[1] = r;
                for s in frame.iter_mut().skip(2) {
                    *s = 0.0;
                }
            } else {
                frame[0] = (l + r) * 0.5;
            }
        }
    }

    fn fill_f64(&mut self, data: &mut [f64]) {
        let ch = self.channels.max(1);
        for frame in data.chunks_mut(ch) {
            let (l, r) = self.next_stereo_frame();
            if ch >= 2 {
                frame[0] = l as f64;
                frame[1] = r as f64;
                for s in frame.iter_mut().skip(2) {
                    *s = 0.0;
                }
            } else {
                frame[0] = ((l + r) * 0.5) as f64;
            }
        }
    }

    fn fill_i32(&mut self, data: &mut [i32]) {
        let ch = self.channels.max(1);
        let scale = i32::MAX as f64;
        for frame in data.chunks_mut(ch) {
            let (l, r) = self.next_stereo_frame();
            let li = (l as f64 * scale).clamp(i32::MIN as f64, i32::MAX as f64) as i32;
            let ri = (r as f64 * scale).clamp(i32::MIN as f64, i32::MAX as f64) as i32;
            if ch >= 2 {
                frame[0] = li;
                frame[1] = ri;
                for s in frame.iter_mut().skip(2) {
                    *s = 0;
                }
            } else {
                frame[0] =
                    (((l + r) as f64 * 0.5) * scale).clamp(i32::MIN as f64, i32::MAX as f64) as i32;
            }
        }
    }

    fn fill_i16(&mut self, data: &mut [i16]) {
        let ch = self.channels.max(1);
        for frame in data.chunks_mut(ch) {
            let (l, r) = self.next_stereo_frame();
            let li = (l * i16::MAX as f32) as i16;
            let ri = (r * i16::MAX as f32) as i16;
            if ch >= 2 {
                frame[0] = li;
                frame[1] = ri;
                for s in frame.iter_mut().skip(2) {
                    *s = 0;
                }
            } else {
                frame[0] = (((l + r) * 0.5) * i16::MAX as f32) as i16;
            }
        }
    }

    fn fill_u16(&mut self, data: &mut [u16]) {
        let ch = self.channels.max(1);
        for frame in data.chunks_mut(ch) {
            let (l, r) = self.next_stereo_frame();
            let lu = ((l * 0.5 + 0.5) * u16::MAX as f32) as u16;
            let ru = ((r * 0.5 + 0.5) * u16::MAX as f32) as u16;
            if ch >= 2 {
                frame[0] = lu;
                frame[1] = ru;
                for s in frame.iter_mut().skip(2) {
                    *s = u16::MAX / 2;
                }
            } else {
                frame[0] = ((((l + r) * 0.25) + 0.5) * u16::MAX as f32) as u16;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use crate::config::AppConfig;
    use crate::core::audio::BLOCK_FRAMES;
    use crate::core::fft::{AudioAnalyzer, FFT_SIZE};
    use crate::core::types::{CoverMode, VisualizerMode};
    use ratatui::{Terminal, backend::TestBackend};
    use ringbuf::{HeapRb, traits::Split};

    #[test]
    fn ducking_fades_down_and_back_up() {
        let rate = 48_000.0;
        let (down, up) = (
            db_per_sample(-DUCK_DOWN_DB_S, rate),
            db_per_sample(DUCK_UP_DB_S, rate),
        );
        let samples = |mut gain: f32, target: f32| {
            let mut n = 0;
            while gain != target {
                gain = duck_step(gain, target, down, up);
                n += 1;
                assert!(n < 96_000, "the fade must end");
            }
            n as f32 / rate
        };
        // 8 dB for a notification, 18 dB for a voice message.
        assert!((0.15..0.3).contains(&samples(1.0, 0.4)));
        assert!((0.25..0.45).contains(&samples(0.4, 1.0)));
        assert!((0.35..0.6).contains(&samples(1.0, 0.125)));
        assert!((0.6..0.9).contains(&samples(0.125, 1.0)));
    }

    #[test]
    fn ten_percent_volume_still_drives_both_visualizers() {
        let (mut output, cons) = HeapRb::new(FFT_SIZE / BLOCK_FRAMES).split();
        let (analysis_prod, analysis_cons) = HeapRb::new(FFT_SIZE).split();
        let shared = Arc::new(OutputSharedState::new(0.1));
        shared.paused.store(false, Ordering::Release);
        let mut callback = CallbackState {
            cons,
            analysis_prod,
            shared,
            channels: 2,
            in_channels: 2,
            current_block: None,
            block_frame_idx: 0,
            smoothed_gain: 0.0,
            ramp_step: 1.0,
            duck_gain: 1.0,
            duck_down: 1.0,
            duck_up: 1.0,
            was_starved: false,
        };
        for start in (0..FFT_SIZE).step_by(BLOCK_FRAMES) {
            let mut block = PcmBlock {
                valid_frames: BLOCK_FRAMES,
                ..PcmBlock::default()
            };
            for (index, stereo) in block.samples.chunks_exact_mut(2).enumerate() {
                let phase = (start + index) as f32 * std::f32::consts::TAU / 48_000.0;
                let sample = 0.014
                    * ((phase * 210.0).sin() + (phase * 1170.0).sin() + (phase * 5070.0).sin());
                stereo.copy_from_slice(&[sample, -sample]);
            }
            assert!(output.try_push(block).is_ok());
        }
        let mut loudest: f32 = 0.0;
        for _ in 0..FFT_SIZE {
            loudest = loudest.max(callback.next_stereo_frame().0.abs());
        }
        assert!(loudest > 0.0 && loudest < 0.001);
        let (mut app, _, _) = App::for_test(AppConfig::default());
        app.analyzer = AudioAnalyzer::new(analysis_cons, 48_000);
        let level = app
            .analyzer
            .update(0.05, true)
            .bands
            .into_iter()
            .fold(0.0, f32::max);
        assert!(level > 0.1, "FFT band: {level}");
        let mut terminal = Terminal::new(TestBackend::new(60, 28)).unwrap();
        app.config.cover_mode = CoverMode::StaticGlow;
        for mode in [VisualizerMode::Perimeter, VisualizerMode::Bars] {
            app.config.visualizer_mode = mode;
            terminal
                .draw(|frame| crate::ui::cover_pane::draw(frame, &mut app, frame.area()))
                .unwrap();
            let buffer = terminal.backend().buffer();
            let cover = crate::ui::cover_pane::layout_for(&app, buffer.area).cover;
            assert!(
                buffer.content().iter().enumerate().any(|(index, cell)| {
                    let (x, y) = buffer.pos_of(index);
                    !cover.contains((x, y).into()) && cell.symbol() != " "
                }),
                "{mode:?} was blank"
            );
        }
        let decayed = app
            .analyzer
            .update(0.5, true)
            .bands
            .into_iter()
            .fold(0.0, f32::max);
        assert!(decayed < 0.01, "stale FFT: {decayed}");
    }
}
