//! Sound level meter and third-octave analyzer for one microphone signal.
//!
//! Levels are in dB relative to digital full scale (RMS); adding the offset
//! found with a calibrator turns them into dB SPL. Frequency weightings are
//! applied to the spectrum, so they follow the analog curves up to Nyquist.
//! This is a working instrument, not a certified sound level meter.
use crate::target::Curve;
use realfft::{RealFftPlanner, RealToComplex, num_complex::Complex32};
use std::sync::Arc;

/// Samples per analysis block; blocks overlap by half.
const SIZE: usize = 8_192;
const HOP: usize = SIZE / 2;
const FAST_SECONDS: f32 = 0.125;
const SLOW_SECONDS: f32 = 1.0;
/// Below this the signal is offset and rumble, not sound.
const LOWEST_HZ: f32 = 10.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Weighting {
    A,
    C,
    Z,
}

const WEIGHTINGS: [Weighting; 3] = [Weighting::A, Weighting::C, Weighting::Z];

/// Gain of the standard weighting curve at `f`, in dB.
pub fn weighting_db(weighting: Weighting, f: f32) -> f32 {
    let f2 = (f as f64).powi(2);
    let p = |x: f64| x * x;
    let c = p(12_194.0) * f2 / ((f2 + p(20.6)) * (f2 + p(12_194.0)));
    let db = |r: f64| (20.0 * r.max(1e-12).log10()) as f32;
    match weighting {
        Weighting::Z => 0.0,
        Weighting::C => db(c) + 0.06,
        Weighting::A => db(c * f2 / ((f2 + p(107.7)) * (f2 + p(737.9))).sqrt()) + 2.0,
    }
}

#[derive(Clone, Copy, serde::Serialize)]
pub struct Reading {
    /// Time weightings of 125 ms and 1 s.
    pub fast: f32,
    pub slow: f32,
    /// Energy average since the last reset.
    pub leq: f32,
    /// Highest `fast` since the last reset.
    pub max: f32,
}

#[derive(Clone, Copy, Default)]
struct Energy {
    fast: f64,
    slow: f64,
    sum: f64,
    max: f64,
}

pub struct Meter {
    sample_rate: f32,
    window: Vec<f32>,
    fft: Arc<dyn RealToComplex<f32>>,
    pending: Vec<f32>,
    energy: [Energy; 3],
    bands: Vec<(f32, f64)>,
    /// Blocks seen at all, and since the last reset.
    blocks: usize,
    summed: usize,
}

fn db(power: f64) -> f32 {
    (10.0 * power.max(1e-20).log10()) as f32
}

impl Meter {
    pub fn new(sample_rate: f32) -> Self {
        // nominal third-octave centers, 20 Hz to 20 kHz
        let bands = (-17..=13)
            .map(|i| (1000.0 * 10f32.powf(i as f32 / 10.0), 0.0))
            .collect();
        Self {
            sample_rate,
            window: (0..SIZE)
                .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / SIZE as f32).cos())
                .collect(),
            fft: RealFftPlanner::new().plan_fft_forward(SIZE),
            pending: Vec::new(),
            energy: Default::default(),
            bands,
            blocks: 0,
            summed: 0,
        }
    }

    /// `calibration` is the microphone's own response, removed here.
    pub fn push(&mut self, samples: &[f32], calibration: Option<&Curve>) {
        self.pending.extend_from_slice(samples);
        let mut start = 0;
        while start + SIZE <= self.pending.len() {
            let power = self.spectrum(start, calibration);
            self.add(&power);
            start += HOP;
        }
        self.pending.drain(..start);
    }

    /// Mean square carried by each bin of the block at `start`.
    fn spectrum(&self, start: usize, calibration: Option<&Curve>) -> Vec<f64> {
        let mut block: Vec<f32> = self.pending[start..start + SIZE]
            .iter()
            .zip(&self.window)
            .map(|(s, w)| s * w)
            .collect();
        let mut out: Vec<Complex32> = self.fft.make_output_vec();
        self.fft
            .process(&mut block, &mut out)
            .expect("buffer sizes match the FFT plan");
        let norm = SIZE as f64 * self.window.iter().map(|w| (*w as f64).powi(2)).sum::<f64>();
        let bin = self.sample_rate / SIZE as f32;
        out.iter()
            .enumerate()
            .map(|(k, v)| {
                let f = k as f32 * bin;
                if f < LOWEST_HZ {
                    return 0.0;
                }
                let mirrored = if k == SIZE / 2 { 1.0 } else { 2.0 };
                let mic = calibration.map_or(0.0, |c| c.value_at(f));
                mirrored * v.norm_sqr() as f64 / norm * 10f64.powf(-mic as f64 / 10.0)
            })
            .collect()
    }

    fn add(&mut self, power: &[f64]) {
        let bin = self.sample_rate / SIZE as f32;
        let hop = HOP as f64 / self.sample_rate as f64;
        let alpha = |tau: f32| 1.0 - (-hop / tau as f64).exp();
        let first = self.blocks == 0;
        for (weighting, e) in WEIGHTINGS.into_iter().zip(&mut self.energy) {
            let total: f64 = power
                .iter()
                .enumerate()
                .skip(1)
                .map(|(k, p)| p * 10f64.powf(weighting_db(weighting, k as f32 * bin) as f64 / 10.0))
                .sum();
            if first {
                (e.fast, e.slow) = (total, total);
            } else {
                e.fast += alpha(FAST_SECONDS) * (total - e.fast);
                e.slow += alpha(SLOW_SECONDS) * (total - e.slow);
            }
            e.sum += total;
            e.max = e.max.max(e.fast);
        }
        for (center, average) in &mut self.bands {
            let (lo, hi) = (*center * 10f32.powf(-0.05), *center * 10f32.powf(0.05));
            // each bin covers its own width: share it between neighbouring bands
            let first_bin = (lo / bin - 0.5).floor().max(0.0) as usize;
            let last_bin = ((hi / bin + 0.5).ceil() as usize).min(power.len() - 1);
            let total: f64 = (first_bin..=last_bin)
                .map(|k| {
                    let (a, b) = ((k as f32 - 0.5) * bin, (k as f32 + 0.5) * bin);
                    power[k] * ((b.min(hi) - a.max(lo)).max(0.0) / bin) as f64
                })
                .sum();
            if first {
                *average = total;
            } else {
                *average += alpha(SLOW_SECONDS) * (total - *average);
            }
        }
        self.blocks += 1;
        self.summed += 1;
    }

    pub fn reading(&self, weighting: Weighting) -> Option<Reading> {
        if self.blocks == 0 {
            return None;
        }
        let e = self.energy[weighting as usize];
        Some(Reading {
            fast: db(e.fast),
            slow: db(e.slow),
            // just after a reset there is nothing to average yet
            leq: db(if self.summed == 0 {
                e.fast
            } else {
                e.sum / self.summed as f64
            }),
            max: db(e.max.max(if self.summed == 0 { e.fast } else { 0.0 })),
        })
    }

    /// (center frequency, level) per third of an octave; empty before any audio.
    pub fn bands(&self) -> Vec<(f32, f32)> {
        if self.blocks == 0 {
            return Vec::new();
        }
        self.bands
            .iter()
            .filter(|(f, _)| *f < self.sample_rate * 0.45)
            .map(|(f, p)| (*f, db(*p)))
            .collect()
    }

    pub fn leq_seconds(&self) -> f32 {
        self.summed as f32 * HOP as f32 / self.sample_rate
    }

    pub fn reset_leq(&mut self) {
        self.summed = 0;
        for e in &mut self.energy {
            (e.sum, e.max) = (0.0, 0.0);
        }
    }
}
