//! Multiple time window analysis: long FFTs in the bass, short ones in the treble.
use crate::smooth::log_grid;
use crate::transfer::{TransferEstimator, response};

pub const POINTS_PER_OCTAVE: usize = 48;
/// (FFT size, upper frequency in Hz). Sizes are meant for 44.1 to 96 kHz.
const WINDOWS: [(usize, f32); 3] = [(32_768, 180.0), (8_192, 1_500.0), (4_096, f32::MAX)];
/// Time span of the running average.
const AVERAGE_SECONDS: f32 = 6.0;

/// Response on a logarithmic frequency grid.
#[derive(Clone, serde::Serialize)]
pub struct Response {
    pub freqs: Vec<f32>,
    pub magnitude_db: Vec<f32>,
    pub phase_deg: Vec<f32>,
    pub coherence: Vec<f32>,
}

pub struct Analyzer {
    sample_rate: f32,
    line: ReferenceLine,
    estimators: Vec<TransferEstimator>,
}

/// Half width of the interpolator used to delay by a fraction of a sample.
const TAPS: isize = 16;
/// Ring size, a power of two longer than any delay plus its drift.
const LINE: usize = 1 << 19;

/// Delays the reference by an amount that can slide, to follow a microphone
/// running on its own clock.
struct ReferenceLine {
    ring: Vec<f32>,
    /// Samples written since the last reset, and when the rate last changed.
    written: u64,
    since: u64,
    delay: usize,
    offset: f64,
    /// Samples of extra delay per sample.
    rate: f64,
}

impl ReferenceLine {
    fn lag(&self) -> f64 {
        self.delay as f64 + self.offset + self.rate * (self.written - self.since) as f64
    }

    /// Folds the drift so far into the offset.
    fn settle(&mut self) {
        self.offset += self.rate * (self.written - self.since) as f64;
        self.since = self.written;
    }

    fn clear(&mut self) {
        self.settle();
        self.ring.fill(0.0);
        (self.written, self.since) = (0, 0);
    }

    fn push(&mut self, x: f32) -> f32 {
        let n = self.written as usize;
        self.ring[n % LINE] = x;
        let lag = self.lag().max(0.0);
        self.written += 1;
        let whole = lag.floor();
        // how far after the sample `n - whole - 1` the wanted instant falls
        let after = 1.0 - (lag - whole);
        let newest = n as isize - whole as isize;
        let at = |i: isize| {
            if i < 0 || i > n as isize {
                0.0
            } else {
                self.ring[i as usize % LINE]
            }
        };
        if lag == whole || whole < TAPS as f64 {
            return at(n as isize - lag.round() as isize);
        }
        let base = newest - 1;
        (1 - TAPS..=TAPS)
            .map(|k| {
                let x = std::f64::consts::PI * (after - k as f64);
                let sinc = if x.abs() < 1e-9 { 1.0 } else { x.sin() / x };
                at(base + k) as f64 * sinc * (0.5 + 0.5 * (x / TAPS as f64).cos())
            })
            .sum::<f64>() as f32
    }
}

impl Analyzer {
    pub fn new(sample_rate: f32) -> Self {
        let estimators = WINDOWS
            .iter()
            .map(|(size, _)| {
                let blocks = (AVERAGE_SECONDS * sample_rate / (*size as f32 / 2.0)) as usize;
                TransferEstimator::new(*size).with_max_blocks(blocks)
            })
            .collect();
        Self {
            sample_rate,
            line: ReferenceLine {
                ring: vec![0.0; LINE],
                written: 0,
                since: 0,
                delay: 0,
                offset: 0.0,
                rate: 0.0,
            },
            estimators,
        }
    }

    /// Delays the reference by `samples` so it lines up with the microphone.
    pub fn set_delay(&mut self, samples: usize) {
        self.line.delay = samples;
        self.line.offset = 0.0;
        self.line.since = self.line.written;
        self.reset();
        self.line.offset = 0.0;
    }

    pub fn delay(&self) -> usize {
        self.line.lag().round().max(0.0) as usize
    }

    /// The delay including its fraction, in samples.
    pub fn exact_delay(&self) -> f64 {
        self.line.lag()
    }

    /// The delay grows by `rate` samples per sample. The average restarts when
    /// this changes by more than what an average can absorb.
    pub fn set_rate(&mut self, rate: f64) {
        if (rate - self.line.rate).abs() > 2e-6 {
            self.estimators
                .iter_mut()
                .for_each(TransferEstimator::reset);
        }
        self.line.settle();
        self.line.rate = rate;
    }

    pub fn rate(&self) -> f64 {
        self.line.rate
    }

    /// Small correction of the delay, without restarting the average.
    pub fn nudge(&mut self, samples: f64) {
        self.line.offset += samples;
    }

    pub fn reset(&mut self) {
        self.line.clear();
        self.estimators
            .iter_mut()
            .for_each(TransferEstimator::reset);
    }

    pub fn push(&mut self, reference: &[f32], measured: &[f32]) {
        let n = reference.len().min(measured.len());
        let aligned: Vec<f32> = reference[..n].iter().map(|x| self.line.push(*x)).collect();
        for e in &mut self.estimators {
            e.push(&aligned, &measured[..n]);
        }
    }

    /// `None` until every window has averaged at least two blocks.
    pub fn result(&self) -> Option<Response> {
        if self.estimators.iter().any(|e| e.blocks() < 2) {
            return None;
        }
        let freqs = log_grid(
            20.0,
            20_000.0f32.min(self.sample_rate * 0.45),
            POINTS_PER_OCTAVE,
        );
        let mut r = Response {
            magnitude_db: Vec::with_capacity(freqs.len()),
            phase_deg: Vec::with_capacity(freqs.len()),
            coherence: Vec::with_capacity(freqs.len()),
            freqs,
        };
        let half = 2f32.powf(0.5 / POINTS_PER_OCTAVE as f32);
        for &f in &r.freqs {
            let i = WINDOWS
                .iter()
                .position(|(_, top)| f <= *top)
                .unwrap_or(WINDOWS.len() - 1);
            let e = &self.estimators[i];
            let bin = e.size() as f32 / self.sample_rate;
            // At least three bins: a single averaged bin reads a falsely high coherence.
            let centre = (f * bin).round() as usize;
            let lo = ((f / half * bin) as usize)
                .min(centre.saturating_sub(1))
                .max(1);
            let hi = ((f * half * bin).ceil() as usize)
                .max(centre + 1)
                .min(e.size() / 2);
            let (m, p, c) = response(e.sum(lo, hi));
            r.magnitude_db.push(m);
            r.phase_deg.push(p);
            // Coherence means nothing over very few averages.
            r.coherence.push(if e.blocks() < 4 { 0.0 } else { c });
        }
        Some(r)
    }
}
