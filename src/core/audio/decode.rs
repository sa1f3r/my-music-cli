use crate::core::audio::speed::{self, Wsola};
use crate::core::audio::{BLOCK_FRAMES, MAX_CHANNELS, PcmBlock};
use crate::core::stream::hls::HlsReader;
use crate::core::stream::http_source::RangeMediaSource;
use crate::core::stream::icy::LiveIcySource;
use crate::core::types::{Playable, SourceCapabilities, SourceFormatInfo, TrackId, TrackSource};
use audioadapter_buffers::direct::SequentialSliceOfVecs;
use crossbeam_channel::Sender;
use rubato::{
    Async, FixedAsync, Resampler, SincInterpolationParameters, SincInterpolationType,
    WindowFunction,
};
use std::collections::VecDeque;
use std::fs::File;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::common::Tier;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Time;
use symphonia_opus::OpusDecoder;

pub enum DecodeStep {
    Block(PcmBlock),
    Eof,
    Error(String),
}

pub struct TrackDecoder {
    track_id: TrackId,
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    sym_track_id: u32,
    src_rate: u32,
    out_rate: u32,
    out_channels: usize,
    duration_ms: Option<u64>,
    seekable: bool,
    is_live: bool,
    source_format: SourceFormatInfo,

    // Scratch buffer for interleaved f32 samples from decoded packets
    decode_scratch: Vec<f32>,
    // Interleaved f32 buffer in source sample rate (already downmixed/upmixed to out_channels)
    src_queue: VecDeque<f32>,
    // Interleaved f32 buffer in output sample rate ready to emit in BLOCK_FRAMES chunks
    out_queue: VecDeque<f32>,

    resampler: Option<Async<f32>>,
    resampler_in_chunk: usize,
    resampler_in_buf: Vec<Vec<f32>>,
    resampler_out_buf: Vec<Vec<f32>>,

    // Playback speed state (see `speed.rs`). `varispeed` is the speed applied through the
    // resampler (pitch follows), `stretch` keeps pitch while changing tempo.
    varispeed: f64,
    stretch: Option<Wsola>,
    stretch_tempo: f32,
    /// Fixed (speed, change_pitch) instead of the global setting; used by tests.
    speed_override: Option<(f32, bool)>,

    // Source frames decoded since `base_ms`; positions are derived from it minus what is still
    // buffered, so speed changes never make the clock drift.
    decoded_src_frames: u64,
    last_end_ms: u64,
    base_ms: u64,
    first_block: bool,
    eof_reached: bool,
}

fn build_codec_registry() -> CodecRegistry {
    let mut reg = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut reg);
    reg.register_audio_decoder_at_tier::<OpusDecoder>(Tier::Fallback);
    reg
}

impl TrackDecoder {
    /// Decode at 1.0x whatever the speed knob says (for converting files, not playback).
    pub fn ignore_speed_knob(&mut self) {
        self.speed_override = Some((1.0, true));
    }

    pub fn open(
        playable: &Playable,
        out_rate: u32,
        out_channels: u16,
        icy_title_tx: Option<Sender<String>>,
    ) -> Result<Self, String> {
        if let TrackSource::HttpVod { url, ext, .. } = &playable.source
            && ext == crate::core::soundcloud::HLS_EXT
        {
            let reader = HlsReader::open(url)?;
            return Self::from_format(
                playable,
                Box::new(reader),
                true,
                false,
                "AAC".into(),
                out_rate,
                out_channels,
            );
        }
        let mut hint = Hint::new();
        let (media_src, seekable, is_live, codec_fallback): (
            Box<dyn MediaSource>,
            bool,
            bool,
            String,
        ) = match &playable.source {
            TrackSource::Local(p) => {
                let file = File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
                let ext = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("AUDIO")
                    .to_string();
                if !ext.is_empty() {
                    hint.with_extension(&ext);
                }
                (Box::new(file), true, false, ext.to_ascii_uppercase())
            }
            TrackSource::HttpVod {
                url, ext, headers, ..
            } => {
                let src = RangeMediaSource::open(url.clone(), headers.clone())
                    .map_err(|e| e.to_string())?;
                let sk = src.is_seekable();
                if !ext.is_empty() {
                    hint.with_extension(ext);
                }
                (Box::new(src), sk, false, ext.to_ascii_uppercase())
            }
            TrackSource::LiveStream { url, .. } => {
                let src = LiveIcySource::open(url.clone(), icy_title_tx)?;
                let label = if let Some(ref mime) = src.mime_hint {
                    hint.mime_type(mime);
                    if mime.contains("aac") {
                        "AAC"
                    } else if mime.contains("ogg") {
                        "OGG"
                    } else if mime.contains("flac") {
                        "FLAC"
                    } else {
                        "MP3"
                    }
                } else {
                    "RADIO"
                };
                (Box::new(src), false, true, label.to_string())
            }
        };

        let mss = MediaSourceStream::new(media_src, Default::default());

        let format = symphonia::default::get_probe()
            .probe(
                &hint,
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| {
                if !seekable && matches!(codec_fallback.as_str(), "M4A" | "MP4") {
                    format!("Для этого файла {codec_fallback} нужна перемотка. Сервер не поддерживает HTTP Range: {e}")
                } else {
                    format!("Формат не поддерживается: {e}")
                }
            })?;
        Self::from_format(
            playable,
            format,
            seekable,
            is_live,
            codec_fallback,
            out_rate,
            out_channels,
        )
    }

    fn from_format(
        playable: &Playable,
        format: Box<dyn FormatReader>,
        seekable: bool,
        is_live: bool,
        codec_fallback: String,
        out_rate: u32,
        out_channels: u16,
    ) -> Result<Self, String> {
        let track = format
            .default_track(TrackType::Audio)
            .or_else(|| {
                format
                    .tracks()
                    .iter()
                    .find(|t| t.codec_params.as_ref().and_then(|p| p.audio()).is_some())
            })
            .ok_or_else(|| "Аудиодорожка не найдена".to_string())?;

        let sym_track_id = track.id;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or_else(|| "Нет аудио-параметров кодека".to_string())?
            .clone();

        let src_rate = params.sample_rate.unwrap_or(44_100);
        let src_channels = params
            .channels
            .as_ref()
            .map(|c| c.count() as u16)
            .unwrap_or(2);
        let bit_depth = params.bits_per_sample.map(|b| b as u8);

        let duration_ms = if is_live {
            None
        } else {
            track
                .num_frames
                .map(|n| (n as u128 * 1000 / src_rate as u128) as u64)
                .or(playable.duration_ms)
        };

        let registry = build_codec_registry();
        let decoder = registry
            .make_audio_decoder(&params, &AudioDecoderOptions::default())
            .map_err(|e| format!("Не удалось создать декодер: {e}"))?;

        let out_ch = (out_channels as usize).clamp(1, MAX_CHANNELS);

        let mut decoder = Self {
            track_id: playable.track_id,
            format,
            decoder,
            sym_track_id,
            src_rate,
            out_rate,
            out_channels: out_ch,
            duration_ms,
            seekable,
            is_live,
            source_format: SourceFormatInfo {
                codec: codec_fallback,
                sample_rate: src_rate,
                channels: src_channels,
                bit_depth,
            },
            decode_scratch: Vec::with_capacity(8192),
            src_queue: VecDeque::with_capacity(8192),
            out_queue: VecDeque::with_capacity(8192),
            resampler: None,
            resampler_in_chunk: 0,
            resampler_in_buf: Vec::new(),
            resampler_out_buf: Vec::new(),
            varispeed: 1.0,
            stretch: None,
            stretch_tempo: 1.0,
            speed_override: None,
            decoded_src_frames: 0,
            last_end_ms: 0,
            base_ms: 0,
            first_block: true,
            eof_reached: false,
        };
        if src_rate != out_rate {
            decoder.create_resampler()?;
        }
        decoder.apply_speed();
        Ok(decoder)
    }

    fn base_ratio(&self) -> f64 {
        self.out_rate as f64 / self.src_rate as f64
    }

    fn create_resampler(&mut self) -> Result<(), String> {
        let chunk = 512usize;
        let sinc_params = SincInterpolationParameters {
            sinc_len: 128,
            f_cutoff: 0.925,
            interpolation: SincInterpolationType::Cubic,
            oversampling_factor: 128,
            window: WindowFunction::BlackmanHarris2,
        };
        let ch = self.out_channels;
        // Headroom for varispeed: the ratio may move between base/MAX_SPEED and base/MIN_SPEED.
        let max_relative = f64::from(speed::MAX_SPEED.max(1.0 / speed::MIN_SPEED)) + 0.05;
        let mut r = Async::<f32>::new_sinc(
            self.base_ratio(),
            max_relative,
            &sinc_params,
            chunk,
            ch,
            FixedAsync::Input,
        )
        .map_err(|e| format!("Ошибка создания ресемплера: {e}"))?;
        if (self.varispeed - 1.0).abs() > 1e-6 {
            r.set_resample_ratio(self.base_ratio() / self.varispeed, false)
                .map_err(|e| format!("Ошибка скорости ресемплера: {e}"))?;
        }
        self.resampler_in_buf = vec![vec![0.0f32; chunk]; ch];
        self.resampler_out_buf = vec![vec![0.0f32; r.output_frames_max()]; ch];
        self.resampler_in_chunk = chunk;
        self.resampler = Some(r);
        Ok(())
    }

    /// Picks up the global speed / pitch settings. Live radio always plays at 1.0x.
    fn apply_speed(&mut self) {
        let (global_speed, change_pitch) = self
            .speed_override
            .unwrap_or_else(|| (speed::speed(), speed::change_pitch()));
        let wanted = if self.is_live { 1.0 } else { global_speed };
        let (vari, tempo) = if change_pitch {
            (wanted, 1.0)
        } else {
            (1.0, wanted)
        };

        let vari = f64::from(vari);
        if (vari - self.varispeed).abs() > 1e-6 {
            // No ramping: rubato 1.0.1 can index past its input buffer while ramping
            // (panics in the sinc interpolator). Steps of 0.05x land on a chunk boundary.
            let ramp = false;
            self.varispeed = vari;
            if self.resampler.is_none() {
                if self.create_resampler().is_err() {
                    self.varispeed = 1.0;
                }
            } else if let Some(r) = self.resampler.as_mut() {
                let ratio = self.out_rate as f64 / self.src_rate as f64 / vari;
                let _ = r.set_resample_ratio(ratio, ramp);
            }
        }

        if (tempo - self.stretch_tempo).abs() > 1e-6 {
            self.stretch_tempo = tempo;
            let stretch = self
                .stretch
                .get_or_insert_with(|| Wsola::new(self.out_rate, self.out_channels));
            stretch.set_tempo(tempo);
        }
    }

    /// Track position of the first frame waiting in `out_queue`: everything decoded minus what
    /// is still buffered in the queues, the resampler and the time-stretcher.
    fn buffered_position_ms(&self) -> u64 {
        let ch = self.out_channels as f64;
        // Output-rate frames per source frame through the resampler.
        let per_src = self.base_ratio() / self.varispeed;
        let mut pending = self.src_queue.len() as f64 / ch;
        if let Some(r) = self.resampler.as_ref() {
            pending += r.output_delay() as f64 / per_src;
        }
        if let Some(stretch) = self.stretch.as_ref() {
            pending += stretch.pending_input_frames() / per_src;
        }
        pending += self.out_queue.len() as f64 / ch * f64::from(self.stretch_tempo) / per_src;
        let played = (self.decoded_src_frames as f64 - pending).max(0.0);
        self.base_ms + (played * 1000.0 / self.src_rate as f64) as u64
    }

    /// Effective playback speed: source seconds played per output second.
    fn effective_speed(&self) -> f64 {
        self.varispeed * f64::from(self.stretch_tempo)
    }

    /// Hands samples in output rate to the time-stretcher (if any) or straight to the output.
    fn emit_converted(&mut self, samples: impl IntoIterator<Item = f32>) {
        match self.stretch.as_mut() {
            Some(stretch) => stretch.push(samples, &mut self.out_queue),
            None => self.out_queue.extend(samples),
        }
    }

    pub fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities {
            seekable: self.seekable,
            is_live: self.is_live,
            duration_ms: self.duration_ms,
        }
    }

    pub fn source_format(&self) -> &SourceFormatInfo {
        &self.source_format
    }

    pub fn seek_ms(&mut self, target_ms: u64) -> Result<u64, String> {
        let clamped_ms = match self.duration_ms {
            Some(dur) => target_ms.min(dur.saturating_sub(50)),
            None => target_ms,
        };
        let secs = (clamped_ms / 1000) as i64;
        let nanos = ((clamped_ms % 1000) * 1_000_000) as u32;
        let target_time = Time::try_new(secs, nanos)
            .ok_or_else(|| "Некорректная позиция перемотки".to_string())?;
        let _seeked = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time: target_time,
                    track_id: Some(self.sym_track_id),
                },
            )
            .map_err(|e| format!("{e}"))?;

        self.decoder.reset();
        self.src_queue.clear();
        self.out_queue.clear();
        if let Some(r) = self.resampler.as_mut() {
            // reset() also puts the ratio back to the base rate; restore the playback speed.
            r.reset();
            let ratio = self.out_rate as f64 / self.src_rate as f64 / self.varispeed;
            let _ = r.set_resample_ratio(ratio, false);
        }
        if let Some(stretch) = self.stretch.as_mut() {
            stretch.reset();
        }
        self.eof_reached = false;
        self.decoded_src_frames = 0;
        self.last_end_ms = clamped_ms;

        self.base_ms = clamped_ms;
        Ok(self.base_ms)
    }

    pub fn next_block(&mut self, generation: u64) -> DecodeStep {
        self.apply_speed();
        let needed_samples = BLOCK_FRAMES * self.out_channels;

        while self.out_queue.len() < needed_samples && !self.eof_reached {
            match self.decode_one_packet() {
                Ok(true) => {}
                Ok(false) => {
                    self.eof_reached = true;
                    self.flush_resampler();
                    if let Some(stretch) = self.stretch.as_mut() {
                        stretch.finish(&mut self.out_queue);
                    }
                    break;
                }
                Err(e) => return DecodeStep::Error(e),
            }
            self.pump_resampler();
        }

        if self.out_queue.is_empty() {
            return DecodeStep::Eof;
        }

        let take_samples = self.out_queue.len().min(needed_samples);
        let valid_frames = take_samples / self.out_channels;
        if valid_frames == 0 {
            return DecodeStep::Eof;
        }

        // Positions stay in source time, so progress, seeking and lyrics follow the track itself.
        let start_ms = self.buffered_position_ms().max(self.last_end_ms);
        let end_ms = start_ms
            + (valid_frames as f64 * 1000.0 * self.effective_speed() / self.out_rate as f64) as u64;
        self.last_end_ms = end_ms;

        let mut block = PcmBlock {
            generation,
            track_id: self.track_id,
            start_ms,
            end_ms,
            valid_frames,
            is_track_start: self.first_block,
            is_track_end: false,
            transition: None,
            samples: [0.0; BLOCK_FRAMES * MAX_CHANNELS],
        };
        self.first_block = false;

        for i in 0..(valid_frames * self.out_channels) {
            block.samples[i] = self.out_queue.pop_front().unwrap_or(0.0);
        }

        DecodeStep::Block(block)
    }

    fn decode_one_packet(&mut self) -> Result<bool, String> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return Ok(false),
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(false);
                }
                Err(SymError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => return Err(format!("Ошибка чтения пакета: {e}")),
            };

            if packet.track_id != self.sym_track_id {
                continue;
            }

            let decoded = match self.decoder.decode(&packet) {
                Ok(d) => d,
                Err(SymError::DecodeError(_)) => continue,
                Err(e) => return Err(format!("Ошибка декодирования: {e}")),
            };

            let spec = decoded.spec();
            let in_ch = spec.channels().count();
            let frames = decoded.frames();
            if frames == 0 || in_ch == 0 {
                continue;
            }

            let total = frames * in_ch;
            if self.decode_scratch.len() < total {
                self.decode_scratch.resize(total, 0.0);
            }
            decoded.copy_to_slice_interleaved(&mut self.decode_scratch[..total]);

            self.decoded_src_frames += frames as u64;
            let target = &mut self.src_queue;

            for f in 0..frames {
                let base = f * in_ch;
                if self.out_channels == 2 {
                    match in_ch {
                        1 => {
                            let s = self.decode_scratch[base];
                            target.push_back(s);
                            target.push_back(s);
                        }
                        2 => {
                            target.push_back(self.decode_scratch[base]);
                            target.push_back(self.decode_scratch[base + 1]);
                        }
                        _ => {
                            target.push_back(self.decode_scratch[base]);
                            target.push_back(self.decode_scratch[base + 1]);
                        }
                    }
                } else {
                    let mut sum = 0.0f32;
                    for c in 0..in_ch {
                        sum += self.decode_scratch[base + c];
                    }
                    target.push_back(sum / in_ch as f32);
                }
            }

            return Ok(true);
        }
    }

    fn pump_resampler(&mut self) {
        if self.resampler.is_none() {
            let samples = std::mem::take(&mut self.src_queue);
            self.emit_converted(samples);
            return;
        }
        let chunk = self.resampler_in_chunk;
        let ch = self.out_channels;

        while self.src_queue.len() >= chunk * ch {
            for f in 0..chunk {
                for c in 0..ch {
                    self.resampler_in_buf[c][f] = self.src_queue.pop_front().unwrap_or(0.0);
                }
            }
            let out_frames = self.run_resampler();
            self.emit_resampled(out_frames);
        }
    }

    fn run_resampler(&mut self) -> usize {
        let ch = self.out_channels;
        let chunk = self.resampler_in_chunk;
        let Some(resampler) = self.resampler.as_mut() else {
            return 0;
        };
        let max = resampler.output_frames_max();
        match (
            SequentialSliceOfVecs::new(&self.resampler_in_buf, ch, chunk),
            SequentialSliceOfVecs::new_mut(&mut self.resampler_out_buf, ch, max),
        ) {
            (Ok(in_adapter), Ok(mut out_adapter)) => resampler
                .process_into_buffer(&in_adapter, &mut out_adapter, None)
                .map_or(0, |(_, frames)| frames),
            _ => 0,
        }
    }

    fn emit_resampled(&mut self, frames: usize) {
        let out = std::mem::take(&mut self.resampler_out_buf);
        self.emit_converted((0..frames).flat_map(|f| out.iter().map(move |c| c[f])));
        self.resampler_out_buf = out;
    }

    fn flush_resampler(&mut self) {
        if self.resampler.is_none() {
            let samples = std::mem::take(&mut self.src_queue);
            self.emit_converted(samples);
            return;
        }
        let ch = self.out_channels;
        let rem_frames = self.src_queue.len() / ch;
        if rem_frames == 0 {
            return;
        }
        let chunk = self.resampler_in_chunk;
        for c in 0..ch {
            self.resampler_in_buf[c].fill(0.0);
        }
        for f in 0..rem_frames.min(chunk) {
            for c in 0..ch {
                self.resampler_in_buf[c][f] = self.src_queue.pop_front().unwrap_or(0.0);
            }
        }
        let out_frames = self.run_resampler();
        let expected = (rem_frames as f64 * self.base_ratio() / self.varispeed).ceil() as usize;
        self.emit_resampled(out_frames.min(expected));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::library::{inspect_file, is_supported_audio};
    use std::collections::HashMap;

    /// Two seconds of a 440 Hz sine, 44.1 kHz stereo 16-bit WAV.
    fn sine_wav(dir: &std::path::Path) -> std::path::PathBuf {
        let rate = 44_100u32;
        let frames = rate * 2;
        let size = frames * 4;
        let mut wav = Vec::new();
        wav.extend(b"RIFF");
        wav.extend((36 + size).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(rate.to_le_bytes());
        wav.extend((rate * 4).to_le_bytes());
        wav.extend(4u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend(size.to_le_bytes());
        for i in 0..frames {
            let s =
                ((std::f32::consts::TAU * 440.0 * i as f32 / rate as f32).sin() * 12_000.0) as i16;
            wav.extend(s.to_le_bytes());
            wav.extend(s.to_le_bytes());
        }
        let path = dir.join(format!("sine-{}.wav", std::process::id()));
        std::fs::write(&path, wav).unwrap();
        path
    }

    #[test]
    fn speed_changes_output_length_and_keeps_positions_in_track_time() {
        let dir = std::env::temp_dir();
        let path = sine_wav(&dir);
        let playable = Playable {
            track_id: 7,
            source: TrackSource::Local(path.clone()),
            title: "sine".into(),
            artist: String::new(),
            duration_ms: None,
        };
        for (speed, change_pitch) in [
            (1.0, true),
            (0.5, true),
            (2.0, true),
            (0.5, false),
            (1.5, false),
        ] {
            for out_rate in [44_100, 48_000] {
                let mut dec = TrackDecoder::open(&playable, out_rate, 2, None).unwrap();
                dec.speed_override = Some((speed, change_pitch));
                let (mut frames, mut last_end) = (0usize, 0u64);
                let mut left: Vec<f32> = Vec::new();
                loop {
                    match dec.next_block(1) {
                        DecodeStep::Block(b) => {
                            frames += b.valid_frames;
                            last_end = b.end_ms;
                            left.extend(b.samples[..b.valid_frames * 2].iter().step_by(2));
                        }
                        DecodeStep::Eof => break,
                        DecodeStep::Error(e) => panic!("{e}"),
                    }
                }
                let secs = frames as f32 / out_rate as f32;
                let expected = 2.0 / speed;
                assert!(
                    (secs - expected).abs() < 0.08,
                    "speed {speed} pitch {change_pitch} @ {out_rate}: {secs}s vs {expected}s"
                );
                assert!(
                    last_end.abs_diff(2000) < 60,
                    "speed {speed} @ {out_rate}: track ends at {last_end} ms"
                );
                let body = &left[left.len() / 10..left.len() * 9 / 10];
                let crossings = body
                    .windows(2)
                    .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
                    .count();
                let hz = crossings as f32 / 2.0 / (body.len() as f32 / out_rate as f32);
                let expected_hz = if change_pitch { 440.0 * speed } else { 440.0 };
                assert!(
                    (hz - expected_hz).abs() < expected_hz * 0.03,
                    "speed {speed} pitch {change_pitch} @ {out_rate}: {hz} Hz vs {expected_hz}"
                );
            }
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn speed_survives_seeking() {
        let dir = std::env::temp_dir().join(format!("seek-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = sine_wav(&dir);
        let playable = Playable {
            track_id: 9,
            source: TrackSource::Local(path.clone()),
            title: "sine".into(),
            artist: String::new(),
            duration_ms: None,
        };
        for out_rate in [44_100, 48_000] {
            for change_pitch in [true, false] {
                let mut dec = TrackDecoder::open(&playable, out_rate, 2, None).unwrap();
                dec.speed_override = Some((0.5, change_pitch));
                for _ in 0..8 {
                    let _ = dec.next_block(1);
                }
                dec.seek_ms(500).unwrap();
                let (mut frames, mut left) = (0usize, Vec::<f32>::new());
                loop {
                    match dec.next_block(2) {
                        DecodeStep::Block(b) => {
                            frames += b.valid_frames;
                            left.extend(b.samples[..b.valid_frames * 2].iter().step_by(2));
                        }
                        DecodeStep::Eof => break,
                        DecodeStep::Error(e) => panic!("{e}"),
                    }
                }
                // 1.5 s of track left at 0.5x → 3 s of audio.
                let secs = frames as f32 / out_rate as f32;
                assert!(
                    (secs - 3.0).abs() < 0.1,
                    "pitch {change_pitch} @ {out_rate}: {secs}s after seek"
                );
                let body = &left[left.len() / 10..left.len() * 9 / 10];
                let crossings = body
                    .windows(2)
                    .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
                    .count();
                let hz = crossings as f32 / 2.0 / (body.len() as f32 / out_rate as f32);
                let expected = if change_pitch { 220.0 } else { 440.0 };
                assert!(
                    (hz - expected).abs() < expected * 0.03,
                    "pitch {change_pitch} @ {out_rate}: {hz} Hz after seek"
                );
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn turning_the_speed_knob_while_playing_is_glitch_free() {
        let dir = std::env::temp_dir().join(format!("knob-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = sine_wav(&dir);
        let playable = Playable {
            track_id: 8,
            source: TrackSource::Local(path.clone()),
            title: "sine".into(),
            artist: String::new(),
            duration_ms: None,
        };
        // Down to 0.5x and up to 2.0x in 0.05 steps, then the pitch toggle mid-way.
        let mut steps: Vec<f32> = (0..=10).map(|i| 1.0 - i as f32 * 0.05).collect();
        steps.extend((0..=30).map(|i| 0.5 + i as f32 * 0.05));
        for out_rate in [44_100, 48_000, 96_000] {
            for change_pitch in [true, false] {
                let mut dec = TrackDecoder::open(&playable, out_rate, 2, None).unwrap();
                let mut last_end = 0;
                let mut blocks = 0usize;
                loop {
                    let speed = steps[(blocks / 4).min(steps.len() - 1)];
                    let pitch = if blocks > 60 {
                        !change_pitch
                    } else {
                        change_pitch
                    };
                    dec.speed_override = Some((speed, pitch));
                    match dec.next_block(1) {
                        DecodeStep::Block(b) => {
                            assert!(b.end_ms >= last_end);
                            assert!(b.samples.iter().all(|s| s.is_finite() && s.abs() < 1.5));
                            last_end = b.end_ms;
                            blocks += 1;
                        }
                        DecodeStep::Eof => break,
                        DecodeStep::Error(e) => panic!("{e}"),
                    }
                }
                assert!(last_end.abs_diff(2000) < 80, "ends at {last_end} ms");
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn decode_and_seek_real_library_tracks() {
        let Some(root) = std::env::var_os("MUSIC_CLI_TEST_LIBRARY") else {
            return;
        };
        let root = std::path::PathBuf::from(root);
        assert!(root.is_dir(), "Missing test library at {}", root.display());
        let cache = HashMap::new();
        let mut tested = 0usize;
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if is_supported_audio(&path) {
                    let meta = inspect_file(&path, &cache).expect("inspect_file should succeed");
                    let playable = Playable::from(&meta);
                    // Test with 48 kHz output (exercises resampler on 44.1 / 96 kHz tracks too)
                    let mut dec = TrackDecoder::open(&playable, 48_000, 2, None)
                        .expect("TrackDecoder::open should succeed");
                    let mut frames = 0usize;
                    for _ in 0..8 {
                        match dec.next_block(1) {
                            DecodeStep::Block(b) => frames += b.valid_frames,
                            DecodeStep::Eof => break,
                            DecodeStep::Error(e) => {
                                panic!("Decode error on {}: {e}", path.display())
                            }
                        }
                    }
                    assert!(
                        frames > 0,
                        "Expected decoded PCM frames for {}",
                        path.display()
                    );
                    let actual = dec.seek_ms(10_000).expect("seek_ms should succeed");
                    assert!(actual <= meta.duration_ms.unwrap_or(u64::MAX));
                    match dec.next_block(2) {
                        DecodeStep::Block(b) => assert!(b.valid_frames > 0),
                        DecodeStep::Eof => {}
                        DecodeStep::Error(e) => panic!("Post-seek decode error: {e}"),
                    }
                    tested += 1;
                    if tested >= 3 {
                        return;
                    }
                }
            }
        }
        assert!(tested > 0, "No supported tracks in MUSIC_CLI_TEST_LIBRARY");
    }
}
