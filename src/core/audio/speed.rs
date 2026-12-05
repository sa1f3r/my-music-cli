//! Playback speed: "vinyl" varispeed (pitch follows speed) and a WSOLA
//! time-stretcher for the optional pitch-preserving mode.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

pub const MIN_SPEED: f32 = 0.5;
pub const MAX_SPEED: f32 = 2.0;
pub const SPEED_STEP: f32 = 0.05;

// Shared by the UI and audio threads. Tests get a per-thread copy so parallel tests can't
// change each other's playback speed.
#[cfg(not(test))]
static SPEED_BITS: AtomicU32 = AtomicU32::new(0x3F80_0000); // 1.0f32
#[cfg(not(test))]
static CHANGE_PITCH: AtomicBool = AtomicBool::new(true);
#[cfg(test)]
thread_local! {
    static SPEED_BITS: AtomicU32 = const { AtomicU32::new(0x3F80_0000) };
    static CHANGE_PITCH: AtomicBool = const { AtomicBool::new(true) };
}

#[cfg(not(test))]
fn with<T: 'static, R>(cell: &'static T, f: impl FnOnce(&T) -> R) -> R {
    f(cell)
}
#[cfg(test)]
fn with<T: 'static, R>(cell: &'static std::thread::LocalKey<T>, f: impl FnOnce(&T) -> R) -> R {
    cell.with(f)
}

pub fn clamp_speed(speed: f32) -> f32 {
    if !speed.is_finite() {
        return 1.0;
    }
    ((speed.clamp(MIN_SPEED, MAX_SPEED) * 100.0).round()) / 100.0
}

pub fn set_speed(speed: f32) {
    with(&SPEED_BITS, |s| {
        s.store(clamp_speed(speed).to_bits(), Ordering::Relaxed)
    });
}

pub fn speed() -> f32 {
    f32::from_bits(with(&SPEED_BITS, |s| s.load(Ordering::Relaxed)))
}

/// `true` (default): pitch moves with speed, like a record. `false`: keep pitch (time-stretch).
pub fn set_change_pitch(on: bool) {
    with(&CHANGE_PITCH, |p| p.store(on, Ordering::Relaxed));
}

pub fn change_pitch() -> bool {
    with(&CHANGE_PITCH, |p| p.load(Ordering::Relaxed))
}

/// Streaming WSOLA (waveform-similarity overlap-add) time-stretcher on interleaved f32.
pub struct Wsola {
    channels: usize,
    frame: usize,
    hop: usize,
    tolerance: usize,
    window: Vec<f32>,
    input: VecDeque<f32>,
    /// Analysis position (frames, relative to the front of `input`) of the next nominal frame.
    in_pos: f64,
    /// Start of the last copied segment, relative to the front of `input`.
    last: Option<usize>,
    ola: Vec<f32>,
    tempo: f64,
}

impl Wsola {
    pub fn new(sample_rate: u32, channels: usize) -> Self {
        let frame = ((sample_rate as usize * 40) / 1000).max(64) & !1;
        let hop = frame / 2;
        let tolerance = (sample_rate as usize * 12) / 1000;
        let window = (0..frame)
            .map(|n| 0.5 - 0.5 * (std::f32::consts::TAU * n as f32 / frame as f32).cos())
            .collect();
        Self {
            channels,
            frame,
            hop,
            tolerance,
            window,
            input: VecDeque::new(),
            in_pos: 0.0,
            last: None,
            ola: vec![0.0; frame * channels],
            tempo: 1.0,
        }
    }

    pub fn set_tempo(&mut self, tempo: f32) {
        self.tempo = f64::from(tempo.clamp(MIN_SPEED, MAX_SPEED));
    }

    pub fn reset(&mut self) {
        self.input.clear();
        self.in_pos = 0.0;
        self.last = None;
        self.ola.iter_mut().for_each(|s| *s = 0.0);
    }

    pub fn push(&mut self, samples: impl IntoIterator<Item = f32>, out: &mut VecDeque<f32>) {
        self.input.extend(samples);
        self.process(out);
    }

    /// Pads the tail with silence and emits everything still buffered.
    pub fn finish(&mut self, out: &mut VecDeque<f32>) {
        if self.input.is_empty() && self.last.is_none() {
            return;
        }
        let pad = (self.frame + 2 * self.tolerance) * self.channels;
        let real_end = self.input.len() / self.channels;
        self.input.extend(std::iter::repeat_n(0.0, pad));
        while (self.in_pos as usize) < real_end && self.step(out) {}
        out.extend(self.ola[..self.hop * self.channels].iter().copied());
        self.reset();
    }

    /// Input frames buffered here that have not yet been played (approximate).
    pub fn pending_input_frames(&self) -> f64 {
        (self.frames() as f64 - self.in_pos).max(0.0)
    }

    fn frames(&self) -> usize {
        self.input.len() / self.channels
    }

    fn sample(&self, frame: usize, ch: usize) -> f32 {
        self.input[frame * self.channels + ch]
    }

    fn mono(&self, frame: usize) -> f32 {
        let mut s = 0.0;
        for c in 0..self.channels {
            s += self.sample(frame, c);
        }
        s
    }

    fn process(&mut self, out: &mut VecDeque<f32>) {
        while self.step(out) {}
        // Drop input that no future frame can reach.
        let keep_from = self
            .last
            .map_or(self.in_pos as usize, |l| l.min(self.in_pos as usize))
            .saturating_sub(self.tolerance);
        if keep_from > 0 {
            self.input.drain(..keep_from * self.channels);
            self.in_pos -= keep_from as f64;
            self.last = self.last.map(|l| l - keep_from);
        }
    }

    fn step(&mut self, out: &mut VecDeque<f32>) -> bool {
        let nominal = self.in_pos.round() as usize;
        if nominal + self.tolerance + self.frame > self.frames() {
            return false;
        }
        let selected = match self.last {
            None => nominal,
            Some(last) => {
                let natural = last + self.hop;
                if natural + self.hop > self.frames() {
                    return false;
                }
                self.best_offset(nominal, natural)
            }
        };

        let ch = self.channels;
        for n in 0..self.frame {
            let w = self.window[n];
            for c in 0..ch {
                self.ola[n * ch + c] += self.sample(selected + n, c) * w;
            }
        }
        out.extend(self.ola[..self.hop * ch].iter().copied());
        self.ola.copy_within(self.hop * ch.., 0);
        let tail = self.ola.len() - self.hop * ch;
        self.ola[tail..].iter_mut().for_each(|s| *s = 0.0);

        self.last = Some(selected);
        self.in_pos += self.hop as f64 * self.tempo;
        true
    }

    /// Picks the segment start near `nominal` that best continues the waveform at `natural`.
    fn best_offset(&self, nominal: usize, natural: usize) -> usize {
        let lo = nominal.saturating_sub(self.tolerance);
        let hi = nominal + self.tolerance;
        let len = self.hop;
        let mut best = nominal;
        let mut best_score = f32::MIN;
        // Coarse search, then refine around the winner.
        let score = |start: usize, stride: usize| {
            let (mut xy, mut yy) = (0.0f32, 1e-9f32);
            let mut n = 0;
            while n < len {
                let x = self.mono(natural + n);
                let y = self.mono(start + n);
                xy += x * y;
                yy += y * y;
                n += stride;
            }
            xy / yy.sqrt()
        };
        let mut k = lo;
        while k <= hi {
            let s = score(k, 4);
            if s > best_score {
                best_score = s;
                best = k;
            }
            k += 4;
        }
        let (rlo, rhi) = (best.saturating_sub(3).max(lo), (best + 3).min(hi));
        best_score = f32::MIN;
        for k in rlo..=rhi {
            let s = score(k, 2);
            if s > best_score {
                best_score = s;
                best = k;
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, secs: f32, hz: f32) -> Vec<f32> {
        (0..(rate as f32 * secs) as usize)
            .flat_map(|i| {
                let s = (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin() * 0.5;
                [s, s]
            })
            .collect()
    }

    fn stretch(tempo: f32) -> Vec<f32> {
        let mut w = Wsola::new(48_000, 2);
        w.set_tempo(tempo);
        let mut out = VecDeque::new();
        for chunk in sine(48_000, 2.0, 440.0).chunks(1024) {
            w.push(chunk.iter().copied(), &mut out);
        }
        w.finish(&mut out);
        out.into_iter().collect()
    }

    fn zero_crossings_per_sec(samples: &[f32], rate: u32) -> f32 {
        let left: Vec<f32> = samples.iter().step_by(2).copied().collect();
        let skip = rate as usize / 10;
        let body = &left[skip..left.len() - skip];
        let crossings = body
            .windows(2)
            .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
            .count();
        crossings as f32 / (body.len() as f32 / rate as f32)
    }

    #[test]
    fn wsola_changes_length_but_keeps_pitch() {
        for tempo in [0.5f32, 0.8, 1.0, 1.25, 2.0] {
            let out = stretch(tempo);
            let secs = out.len() as f32 / 2.0 / 48_000.0;
            let expected = 2.0 / tempo;
            assert!(
                (secs - expected).abs() < 0.1,
                "tempo {tempo}: {secs}s vs {expected}s"
            );
            let zc = zero_crossings_per_sec(&out, 48_000);
            assert!((zc - 880.0).abs() < 30.0, "tempo {tempo}: {zc} crossings/s");
        }
    }

    #[test]
    fn speed_is_clamped_and_rounded() {
        assert_eq!(clamp_speed(0.1), MIN_SPEED);
        assert_eq!(clamp_speed(9.0), MAX_SPEED);
        assert_eq!(clamp_speed(0.849_999), 0.85);
        assert_eq!(clamp_speed(f32::NAN), 1.0);
    }
}
