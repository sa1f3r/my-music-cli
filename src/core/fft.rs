use ringbuf::HeapCons;
use ringbuf::traits::Consumer;
use rustfft::FftPlanner;
use rustfft::num_complex::Complex;
use std::f32::consts::PI;
use std::sync::Arc;

pub const FFT_SIZE: usize = 2048;
pub const NUM_BANDS: usize = 32;
pub const WAVE_POINTS: usize = 128;
/// Triggered oscilloscope trace: 1024 mono samples decimated by 4.
pub const SCOPE_POINTS: usize = 256;
const SCOPE_SPAN: usize = SCOPE_POINTS * 4;
/// Latest stereo samples for the vectorscope (Lissajous figure).
pub const XY_POINTS: usize = 512;

#[derive(Debug, Clone)]
pub struct AnalysisFrame {
    pub bands: [f32; NUM_BANDS],
    pub peaks: [f32; NUM_BANDS],
    pub bass: f32,
    pub energy: f32,
    pub wave: [(f32, f32); WAVE_POINTS], // (min, max) per column for Braille rendering
    /// Auto-gained mono waveform in -1..1, started on a rising zero crossing
    /// so periodic sounds stand still on screen.
    pub scope: [f32; SCOPE_POINTS],
    /// Auto-gained (left, right) samples in -1..1, oldest first.
    pub xy: [(f32, f32); XY_POINTS],
}

impl Default for AnalysisFrame {
    fn default() -> Self {
        Self {
            bands: [0.0; NUM_BANDS],
            peaks: [0.0; NUM_BANDS],
            bass: 0.0,
            energy: 0.0,
            wave: [(0.0, 0.0); WAVE_POINTS],
            scope: [0.0; SCOPE_POINTS],
            xy: [(0.0, 0.0); XY_POINTS],
        }
    }
}

pub struct AudioAnalyzer {
    cons: HeapCons<(f32, f32)>,
    sample_rate: f32,
    ring_l: [f32; FFT_SIZE],
    ring_r: [f32; FFT_SIZE],
    write_pos: usize,
    hann: [f32; FFT_SIZE],
    norm: f32,
    fft: Arc<dyn rustfft::Fft<f32>>,
    buf_l: Vec<Complex<f32>>,
    buf_r: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    band_ranges: [(usize, usize); NUM_BANDS],
    frame: AnalysisFrame,
    bass_avg: f32,
    /// Slow peak follower driving the oscilloscope auto-gain.
    wave_env: f32,
    xy_env: f32,
}

impl AudioAnalyzer {
    pub fn new(cons: HeapCons<(f32, f32)>, sample_rate: u32) -> Self {
        let sr = (sample_rate.max(8000)) as f32;
        let mut hann = [0.0f32; FFT_SIZE];
        for (i, w) in hann.iter_mut().enumerate() {
            *w = 0.5 * (1.0 - (2.0 * PI * i as f32 / (FFT_SIZE - 1) as f32).cos());
        }

        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(FFT_SIZE);
        let scratch_len = fft.get_inplace_scratch_len();

        let band_ranges = compute_log_bands(sr, FFT_SIZE);

        Self {
            cons,
            sample_rate: sr,
            ring_l: [0.0; FFT_SIZE],
            ring_r: [0.0; FFT_SIZE],
            write_pos: 0,
            norm: 2.0 / hann.iter().sum::<f32>(),
            hann,
            fft,
            buf_l: vec![Complex::new(0.0, 0.0); FFT_SIZE],
            buf_r: vec![Complex::new(0.0, 0.0); FFT_SIZE],
            scratch: vec![Complex::new(0.0, 0.0); scratch_len],
            band_ranges,
            frame: AnalysisFrame::default(),
            bass_avg: 0.05,
            wave_env: 0.0,
            xy_env: 0.0,
        }
    }

    pub fn update(&mut self, dt_secs: f32, active: bool) -> &AnalysisFrame {
        let mut received = 0usize;
        // Drain up to 8192 samples per UI tick so we stay synced with latest output
        while received < 8192 {
            let Some((l, r)) = self.cons.try_pop() else {
                break;
            };
            self.ring_l[self.write_pos] = l;
            self.ring_r[self.write_pos] = r;
            self.write_pos = (self.write_pos + 1) % FFT_SIZE;
            received += 1;
        }

        if !active || received == 0 {
            if !active {
                self.ring_l.fill(0.0);
                self.ring_r.fill(0.0);
            }
            let decay = (-dt_secs * 10.0).exp();
            for i in 0..NUM_BANDS {
                self.frame.bands[i] *= decay;
                self.frame.peaks[i] = (self.frame.peaks[i] - dt_secs * 0.9).max(0.0);
            }
            self.frame.bass *= decay;
            self.frame.energy *= decay;
            for w in &mut self.frame.wave {
                w.0 *= decay;
                w.1 *= decay;
            }
            for s in &mut self.frame.scope {
                *s *= decay;
            }
            for p in &mut self.frame.xy {
                p.0 *= decay;
                p.1 *= decay;
            }
            return &self.frame;
        }

        // Fill windowed FFT buffers (L and R separately so out-of-phase stereo doesn't cancel)
        for i in 0..FFT_SIZE {
            let idx = (self.write_pos + i) % FFT_SIZE;
            let w = self.hann[i];
            self.buf_l[i] = Complex::new(self.ring_l[idx] * w, 0.0);
            self.buf_r[i] = Complex::new(self.ring_r[idx] * w, 0.0);
        }

        self.fft
            .process_with_scratch(&mut self.buf_l, &mut self.scratch);
        self.fft
            .process_with_scratch(&mut self.buf_r, &mut self.scratch);

        let norm = self.norm;
        let attack = 1.0 - (-dt_secs / 0.025).exp();
        let release = 1.0 - (-dt_secs / 0.16).exp();
        let peak_drop = dt_secs * 0.65;

        let mut total_energy = 0.0f32;
        for b in 0..NUM_BANDS {
            let (lo, hi) = self.band_ranges[b];
            let mut sum_pow = 0.0f32;
            let count = (hi - lo).max(1) as f32;
            for k in lo..hi {
                let pl = self.buf_l[k].norm_sqr();
                let pr = self.buf_r[k].norm_sqr();
                sum_pow += (pl + pr) * 0.5;
            }
            let mag = (sum_pow / count).sqrt() * norm;
            // Perceptual dB scaling (-60 dB .. -4 dB) with a mild high-frequency tilt.
            let tilt = 1.0 + (b as f32 / NUM_BANDS as f32) * 1.4;
            let db = 20.0 * (mag * tilt + 1e-6).log10();
            let level = ((db + 60.0) / 56.0).clamp(0.0, 1.0);

            let prev = self.frame.bands[b];
            let alpha = if level > prev { attack } else { release };
            let next = prev + (level - prev) * alpha;
            self.frame.bands[b] = next;
            if next >= self.frame.peaks[b] {
                self.frame.peaks[b] = next;
            } else {
                self.frame.peaks[b] = (self.frame.peaks[b] - peak_drop).max(next);
            }
            total_energy += next;
        }
        self.frame.energy = total_energy / NUM_BANDS as f32;

        // Bass detector (45..150 Hz) with adaptive floor for reactive glow
        let bin_hz = self.sample_rate / FFT_SIZE as f32;
        let bass_lo = ((45.0 / bin_hz).floor() as usize).max(1);
        let bass_hi = ((150.0 / bin_hz).ceil() as usize).clamp(bass_lo + 1, FFT_SIZE / 2);
        let mut bass_pow = 0.0f32;
        for k in bass_lo..bass_hi {
            bass_pow += (self.buf_l[k].norm_sqr() + self.buf_r[k].norm_sqr()) * 0.5;
        }
        let bass_mag = (bass_pow / (bass_hi - bass_lo) as f32).sqrt() * norm;
        let bass_db = 20.0 * (bass_mag + 1e-6).log10();
        let raw_bass = ((bass_db + 48.0) / 40.0).clamp(0.0, 1.0);

        self.bass_avg += (raw_bass - self.bass_avg) * (1.0 - (-dt_secs * 1.5).exp());
        let boosted = ((raw_bass - self.bass_avg * 0.35) * 1.35).clamp(0.0, 1.0);
        let bass_alpha = if boosted > self.frame.bass {
            1.0 - (-dt_secs / 0.025).exp()
        } else {
            1.0 - (-dt_secs / 0.21).exp()
        };
        self.frame.bass += (boosted - self.frame.bass) * bass_alpha;

        // Oscilloscope min/max columns over latest 1024 samples
        let wave_span = 1024usize;
        let step = wave_span / WAVE_POINTS;
        let start = (self.write_pos + FFT_SIZE - wave_span) % FFT_SIZE;
        for c in 0..WAVE_POINTS {
            let mut mn = 1.0f32;
            let mut mx = -1.0f32;
            for s in 0..step {
                let idx = (start + c * step + s) % FFT_SIZE;
                let v = (self.ring_l[idx] + self.ring_r[idx]) * 0.5;
                if v < mn {
                    mn = v;
                }
                if v > mx {
                    mx = v;
                }
            }
            self.frame.wave[c] = (mn.clamp(-1.0, 1.0), mx.clamp(-1.0, 1.0));
        }

        self.update_scope(dt_secs);
        &self.frame
    }

    /// Sample `age` positions back from the newest one (0 = newest).
    fn sample(&self, age: usize) -> (f32, f32) {
        let idx = (self.write_pos + FFT_SIZE - 1 - age) % FFT_SIZE;
        (self.ring_l[idx], self.ring_r[idx])
    }

    fn update_scope(&mut self, dt_secs: f32) {
        // Auto-gain: follow the recent peaks so quiet tracks still fill the
        // scopes: the mono trace and the stereo pair each get their own gain.
        let (mut peak_mono, mut peak_lr) = (0.0f32, 0.0f32);
        for age in 0..SCOPE_SPAN.max(XY_POINTS) {
            let (l, r) = self.sample(age);
            peak_mono = peak_mono.max(((l + r) * 0.5).abs());
            peak_lr = peak_lr.max(l.abs()).max(r.abs());
        }
        let release = 1.0 - (-dt_secs / 0.8).exp();
        let follow = |env: &mut f32, peak: f32| {
            if peak > *env {
                *env = peak;
            } else {
                *env += (peak - *env) * release;
            }
            (0.9 / env.max(0.02)).min(12.0)
        };
        let gain = follow(&mut self.wave_env, peak_mono);
        let gain_lr = follow(&mut self.xy_env, peak_lr);

        // Trigger: the newest rising zero crossing (of a lightly smoothed mono
        // signal) that still leaves a full window after it.
        let mono = |this: &Self, age: usize| {
            let (l, r) = this.sample(age);
            (l + r) * 0.5
        };
        let search = FFT_SIZE - SCOPE_SPAN - 8;
        let mut start_age = SCOPE_SPAN - 1;
        let mut prev = mono(self, start_age);
        for age in SCOPE_SPAN..SCOPE_SPAN + search {
            let cur = (0..4).map(|k| mono(self, age + k)).sum::<f32>() * 0.25;
            // Walking back in time: `cur` is older than `prev`.
            if cur < 0.0 && prev >= 0.0 && (prev - cur) * gain > 0.01 {
                start_age = age - 1;
                break;
            }
            prev = cur;
        }

        let scope: [f32; SCOPE_POINTS] = std::array::from_fn(|i| {
            let base = start_age - i * 4;
            let sum: f32 = (0..4).map(|k| mono(self, base - k)).sum();
            (sum * 0.25 * gain).clamp(-1.0, 1.0)
        });
        let xy: [(f32, f32); XY_POINTS] = std::array::from_fn(|i| {
            let (l, r) = self.sample(XY_POINTS - 1 - i);
            (
                (l * gain_lr).clamp(-1.0, 1.0),
                (r * gain_lr).clamp(-1.0, 1.0),
            )
        });
        self.frame.scope = scope;
        self.frame.xy = xy;
    }

    #[cfg(test)]
    pub(crate) fn frame_mut(&mut self) -> &mut AnalysisFrame {
        &mut self.frame
    }

    pub fn frame(&self) -> &AnalysisFrame {
        &self.frame
    }
}

fn compute_log_bands(sample_rate: f32, fft_size: usize) -> [(usize, usize); NUM_BANDS] {
    let min_hz = 28.0f32;
    let max_hz = (sample_rate * 0.45).min(16_000.0);
    let bin_hz = sample_rate / fft_size as f32;
    let max_bin = fft_size / 2;

    let mut ranges = [(1usize, 2usize); NUM_BANDS];
    let log_min = min_hz.ln();
    let log_max = max_hz.ln();

    let mut prev_hi = 1usize;
    for b in 0..NUM_BANDS {
        let t0 = b as f32 / NUM_BANDS as f32;
        let t1 = (b + 1) as f32 / NUM_BANDS as f32;
        let f0 = (log_min + (log_max - log_min) * t0).exp();
        let f1 = (log_min + (log_max - log_min) * t1).exp();
        let lo = ((f0 / bin_hz).floor() as usize)
            .max(prev_hi)
            .min(max_bin - 1);
        let hi = ((f1 / bin_hz).ceil() as usize).max(lo + 1).min(max_bin);
        ranges[b] = (lo, hi);
        prev_hi = lo.max(1);
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;
    use ringbuf::HeapRb;
    use ringbuf::traits::{Producer, Split};

    #[test]
    fn scope_triggers_on_a_rising_crossing_and_auto_gains_quiet_input() {
        let rb = HeapRb::<(f32, f32)>::new(8192);
        let (mut prod, cons) = rb.split();
        let sr = 48_000u32;
        let mut analyzer = AudioAnalyzer::new(cons, sr);
        let mut first: Option<[f32; SCOPE_POINTS]> = None;
        for offset in [0usize, 37, 101] {
            for i in 0..FFT_SIZE {
                let t = (i + offset) as f32 / sr as f32;
                let s = (2.0 * PI * 440.0 * t).sin() * 0.1;
                let _ = prod.try_push((s, s * 0.5));
            }
            let frame = analyzer.update(0.03, true);
            let peak = frame.scope.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!((0.8..=1.0).contains(&peak), "auto-gain peak {peak}");
            assert!(frame.scope[0].abs() < 0.3, "starts near zero");
            assert!(frame.scope[3] > frame.scope[0], "starts rising");
            assert!(frame.xy.iter().all(|(l, r)| (r - l * 0.5).abs() < 1e-4));
            let lr_peak = frame.xy.iter().fold(0.0f32, |m, p| m.max(p.0.abs()));
            assert!((0.8..=1.0).contains(&lr_peak), "stereo gain {lr_peak}");
            // Shifting the input in time must not move the trace on screen.
            let first = *first.get_or_insert(frame.scope);
            let drift = first
                .iter()
                .zip(&frame.scope)
                .fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
            assert!(drift < 0.1, "trace moved by {drift} at offset {offset}");
        }
    }

    #[test]
    fn fft_detects_60hz_bass_and_1khz_band() {
        let rb = HeapRb::<(f32, f32)>::new(8192);
        let (mut prod, cons) = rb.split();
        let sr = 48_000u32;
        let mut analyzer = AudioAnalyzer::new(cons, sr);

        // Feed 60 Hz sine wave -> bass must rise strongly
        for i in 0..FFT_SIZE {
            let s = (2.0 * PI * 60.0 * i as f32 / sr as f32).sin() * 0.8;
            let _ = prod.try_push((s, s));
        }
        let f60 = analyzer.update(0.05, true).clone();
        assert!(
            f60.bass > 0.35,
            "Expected strong 60 Hz bass, got {}",
            f60.bass
        );

        // Feed 1 kHz sine wave -> mid band should peak higher than top band
        for i in 0..FFT_SIZE {
            let s = (2.0 * PI * 1000.0 * i as f32 / sr as f32).sin() * 0.8;
            let _ = prod.try_push((s, s));
        }
        let f1k = analyzer.update(0.05, true).clone();
        let peak_band = f1k
            .bands
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(idx, _)| idx)
            .unwrap();
        assert!(
            (14..=22).contains(&peak_band),
            "Expected 1 kHz peak in mid bands (14..=22), got band {peak_band}"
        );
    }
}
