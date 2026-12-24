//! A measurement session: live analysis, stored positions and EQ proposal.
mod align;
mod drift;
mod sequence;
pub use sequence::{Progress, Sequence, SequenceOptions};
mod correction;
pub use align::Aligner;
mod sim;
pub use correction::{AutoTune, Correction, SimulatedDevice, Step};

use calibra_core::analyzer::{Analyzer, POINTS_PER_OCTAVE, Response};
use calibra_core::delay::find_delay;
use calibra_core::level::Meter;
use calibra_core::smooth::smooth_db;
use calibra_core::target::{Curve, TargetCurve};
use calibra_solver::{Band, EqCaps, propose, response_db};
use serde::Serialize;
use std::collections::VecDeque;

pub use sim::{SimulatedRoom, SimulatedStage, Speaker};

/// Peak level of the last block of audio.
#[derive(Clone, Copy, Serialize)]
pub struct Levels {
    pub reference_db: f32,
    pub mic_db: f32,
    pub mic_clipped: bool,
}

/// Live curves, ready to draw.
#[derive(Serialize)]
pub struct Snapshot {
    pub freqs: Vec<f32>,
    /// Calibrated, smoothed and level-aligned with the target.
    pub measured_db: Vec<f32>,
    pub target_db: Vec<f32>,
    /// Tolerance limits of the target's standard, empty when it has none.
    pub upper_db: Vec<Option<f32>>,
    pub lower_db: Vec<Option<f32>>,
    pub coherence: Vec<f32>,
    pub phase_deg: Vec<f32>,
}

#[derive(Serialize)]
pub struct Proposal {
    pub bands: Vec<Band>,
    /// The measurement the bands were computed from, and what they should give.
    pub basis_db: Vec<f32>,
    pub predicted_db: Vec<f32>,
}

fn peak(x: &[f32]) -> f32 {
    x.iter().fold(0.0f32, |a, v| a.max(v.abs()))
}

/// Moves a curve so its mid band sits on the target: by the median from
/// 200 Hz to 2 kHz, or by the mean over `mean_band` when a standard sets one.
fn level_onto(
    freqs: &[f32],
    values: &[f32],
    coherence: &[f32],
    target: &[f32],
    mean_band: Option<(f32, f32)>,
) -> Vec<f32> {
    let (low, high) = mean_band.unwrap_or((200.0, 2_000.0));
    let offset = |min_coherence: f32| {
        let mut d: Vec<f32> = (0..freqs.len())
            .filter(|&i| freqs[i] >= low && freqs[i] <= high && coherence[i] >= min_coherence)
            .map(|i| values[i] - target[i])
            .collect();
        if mean_band.is_some() {
            return (!d.is_empty()).then(|| d.iter().sum::<f32>() / d.len() as f32);
        }
        d.sort_by(f32::total_cmp);
        d.get(d.len() / 2).copied()
    };
    let offset = offset(0.6).or_else(|| offset(0.0)).unwrap_or(0.0);
    values.iter().map(|v| v - offset).collect()
}

pub struct Session {
    sample_rate: f32,
    analyzer: Analyzer,
    history: VecDeque<(f32, f32)>,
    positions: Vec<Response>,
    target: TargetCurve,
    calibration: Option<Curve>,
    smoothing: usize,
    levels: Levels,
    /// The equalizer active in the console while measuring.
    console_eq: Vec<Band>,
    /// Curves kept for comparison.
    traces: Vec<Trace>,
    /// A different delay seen once by the tracking, waiting to be confirmed.
    delay_candidate: Option<usize>,
    /// Samples heard since the session started.
    clock: u64,
    /// Set once a delay has been found: from then on the clocks are compared.
    drift: drift::Drift,
    compared_at: Option<u64>,
    /// Sound level meter and third-octave analyzer on the microphone.
    meter: Meter,
    /// Added to a digital level to get dB SPL, once calibrated.
    spl_offset: Option<f32>,
}

impl Session {
    pub fn new(sample_rate: f32) -> Self {
        Self {
            console_eq: Vec::new(),
            traces: Vec::new(),
            delay_candidate: None,
            clock: 0,
            drift: drift::Drift::default(),
            compared_at: None,
            meter: Meter::new(sample_rate),
            spl_offset: None,
            sample_rate,
            analyzer: Analyzer::new(sample_rate),
            history: VecDeque::new(),
            positions: Vec::new(),
            target: TargetCurve::House,
            calibration: None,
            smoothing: 12,
            levels: Levels {
                reference_db: -120.0,
                mic_db: -120.0,
                mic_clipped: false,
            },
        }
    }

    /// A fresh session at another rate with the same user settings. Stored
    /// positions are on a common frequency grid only from 44.1 kHz up, so they
    /// are dropped.
    pub fn with_sample_rate(&self, sample_rate: f32) -> Self {
        Self {
            target: self.target.clone(),
            calibration: self.calibration.clone(),
            smoothing: self.smoothing,
            traces: self.traces.clone(),
            spl_offset: self.spl_offset,
            ..Self::new(sample_rate)
        }
    }

    pub fn sample_rate(&self) -> f32 {
        self.sample_rate
    }

    pub fn push(&mut self, reference: &[f32], mic: &[f32]) {
        let n = reference.len().min(mic.len());
        if n == 0 {
            return;
        }
        self.hear(peak(&reference[..n]), &mic[..n]);
        self.history
            .extend(reference[..n].iter().copied().zip(mic[..n].iter().copied()));
        let keep = (3.0 * self.sample_rate) as usize;
        self.history
            .drain(..self.history.len().saturating_sub(keep));
        self.analyzer.push(&reference[..n], &mic[..n]);
        self.clock += n as u64;
        if self
            .compared_at
            .is_some_and(|at| self.clock - at >= self.sample_rate as u64)
        {
            self.compare_clocks();
        }
    }

    fn compare_clocks(&mut self) {
        self.compared_at = Some(self.clock);
        let expected = self.analyzer.exact_delay();
        if let Some(delay) = drift::segment_delay(&self.history, 0, expected) {
            let time = self.clock as f64 - drift::Drift::SEGMENT as f64 / 2.0;
            self.drift.add(time, delay);
            self.follow_drift();
        }
    }

    fn follow_drift(&mut self) {
        let Some((rate, at_zero)) = self.drift.line() else {
            return;
        };
        self.analyzer.set_rate(rate);
        if rate != 0.0 {
            let now = at_zero + rate * self.clock as f64;
            self.analyzer.nudge(now - self.analyzer.exact_delay());
        }
    }

    /// How far apart the two clocks run, in parts per million.
    pub fn clock_drift_ppm(&self) -> f32 {
        (self.analyzer.rate() * 1e6) as f32
    }

    /// The delay found, referred to the start of the session, so that arrivals
    /// measured at different times can be compared despite drifting clocks.
    pub fn arrival_ms(&self) -> f32 {
        let delay = if self.analyzer.rate() == 0.0 {
            self.analyzer.delay() as f64
        } else {
            self.analyzer.exact_delay() - self.analyzer.rate() * self.clock as f64
        };
        (delay / self.sample_rate as f64 * 1000.0) as f32
    }

    /// Microphone alone, with no test signal: levels and spectrum only.
    pub fn listen(&mut self, mic: &[f32]) {
        if !mic.is_empty() {
            self.clock += mic.len() as u64;
            self.hear(0.0, mic);
        }
    }

    fn hear(&mut self, reference_peak: f32, mic: &[f32]) {
        let db = |v: f32| 20.0 * v.max(1e-6).log10();
        let mic_peak = peak(mic);
        self.levels = Levels {
            reference_db: db(reference_peak),
            mic_db: db(mic_peak),
            mic_clipped: mic_peak >= 0.999,
        };
        self.meter.push(mic, self.calibration.as_ref());
    }

    /// Finds the reference-to-microphone delay in the last two seconds, applies
    /// it and restarts the average. Returns milliseconds.
    pub fn find_delay(&mut self) -> Option<f32> {
        let rate = self.sample_rate as usize;
        let last = |seconds: f32| -> (Vec<f32>, Vec<f32>) {
            let n = (seconds * self.sample_rate) as usize;
            let skip = self.history.len().saturating_sub(n);
            self.history.iter().skip(skip).copied().unzip()
        };
        // with drifting clocks the peak of a long window smears away
        let samples = [2.0, 0.5].into_iter().find_map(|s| {
            let (r, m) = last(s);
            find_delay(&r, &m, rate)
        })?;
        self.analyzer.set_delay(samples);
        // compare the clocks straight away from what is already recorded
        self.drift.clear();
        for i in (0..8).rev() {
            let back = i * 12_000;
            if let Some(delay) = drift::segment_delay(&self.history, back, samples as f64) {
                let time = self.clock as f64 - back as f64 - drift::Drift::SEGMENT as f64 / 2.0;
                self.drift.add(time, delay);
            }
        }
        self.follow_drift();
        self.compared_at = Some(self.clock);
        Some(self.delay_ms())
    }

    pub fn delay_ms(&self) -> f32 {
        self.analyzer.delay() as f32 / self.sample_rate * 1000.0
    }

    pub fn reset_average(&mut self) {
        self.analyzer.reset();
        self.history.clear();
    }

    pub fn set_target(&mut self, target: TargetCurve) {
        self.target = target;
    }

    pub fn set_mic_calibration(&mut self, calibration: Option<Curve>) {
        self.calibration = calibration;
    }

    /// Display smoothing, 1/`fraction` octave.
    pub fn set_smoothing(&mut self, fraction: usize) {
        self.smoothing = fraction.clamp(1, 48);
    }

    /// The running average, as measured.
    pub fn live(&self) -> Option<Response> {
        self.analyzer.result()
    }

    /// Replaces the stored microphone positions.
    pub fn use_positions(&mut self, positions: Vec<Response>) {
        self.positions = positions;
    }

    /// Keeps the current measurement as one microphone position.
    pub fn store_position(&mut self) -> bool {
        match self.analyzer.result() {
            Some(r) => {
                self.positions.push(r);
                true
            }
            None => false,
        }
    }

    pub fn clear_positions(&mut self) {
        self.positions.clear();
    }

    pub fn positions(&self) -> usize {
        self.positions.len()
    }

    pub fn levels(&self) -> Levels {
        self.levels
    }

    pub fn console_eq(&self) -> &[Band] {
        &self.console_eq
    }

    /// The console already held `bands` while the current data was measured.
    pub fn assume_console_eq(&mut self, bands: Vec<Band>) {
        self.console_eq = bands;
    }

    /// The console now holds `bands`: what was measured before is obsolete.
    pub fn console_eq_changed(&mut self, bands: Vec<Band>) {
        self.console_eq = bands;
        self.reset_average();
        self.positions.clear();
    }

    /// RMS distance to the target (40 Hz to 16 kHz, trustworthy points only).
    pub fn error_db(&self) -> Option<f32> {
        let r = self.basis()?;
        let target = self.target_for(&r.freqs);
        let measured = self.aligned(&r.freqs, &r.magnitude_db, &r.coherence, &target);
        let measured = smooth_db(&measured, POINTS_PER_OCTAVE, 6);
        let squares: Vec<f32> = (0..r.freqs.len())
            .filter(|&i| r.freqs[i] >= 40.0 && r.freqs[i] <= 16_000.0 && r.coherence[i] >= 0.6)
            .map(|i| (measured[i] - target[i]).powi(2))
            .collect();
        (!squares.is_empty()).then(|| (squares.iter().sum::<f32>() / squares.len() as f32).sqrt())
    }

    /// Whether most of the 100 Hz to 8 kHz range is coherent enough to act on
    /// without someone looking.
    pub fn reliable(&self) -> bool {
        let Some(r) = self.basis() else { return false };
        let mid: Vec<f32> = r
            .freqs
            .iter()
            .zip(&r.coherence)
            .filter(|(f, _)| **f >= 100.0 && **f <= 8_000.0)
            .map(|(_, c)| *c)
            .collect();
        mid.iter().filter(|c| **c >= 0.6).count() * 10 >= mid.len() * 7
    }

    fn calibrated(&self, freqs: &[f32], magnitude: &[f32]) -> Vec<f32> {
        freqs
            .iter()
            .zip(magnitude)
            .map(|(f, m)| m - self.calibration.as_ref().map_or(0.0, |c| c.value_at(*f)))
            .collect()
    }

    /// Calibrated magnitude with its overall level moved onto the target.
    fn aligned(
        &self,
        freqs: &[f32],
        magnitude: &[f32],
        coherence: &[f32],
        target: &[f32],
    ) -> Vec<f32> {
        level_onto(
            freqs,
            &self.calibrated(freqs, magnitude),
            coherence,
            target,
            self.target.mean_band(),
        )
    }

    fn target_for(&self, freqs: &[f32]) -> Vec<f32> {
        freqs.iter().map(|f| self.target.value_at(*f)).collect()
    }

    pub fn snapshot(&self) -> Option<Snapshot> {
        let r = self.analyzer.result()?;
        let target_db = self.target_for(&r.freqs);
        let aligned = self.aligned(&r.freqs, &r.magnitude_db, &r.coherence, &target_db);
        let limits: Vec<_> = r.freqs.iter().map(|f| self.target.limits_at(*f)).collect();
        let has_limits = limits.iter().any(Option::is_some);
        let side = |pick: fn((f32, f32)) -> f32| -> Vec<Option<f32>> {
            if !has_limits {
                return Vec::new();
            }
            limits.iter().map(|l| l.map(pick)).collect()
        };
        Some(Snapshot {
            upper_db: side(|l| l.0),
            lower_db: side(|l| l.1),
            measured_db: smooth_db(&aligned, POINTS_PER_OCTAVE, self.smoothing),
            target_db,
            coherence: r.coherence,
            phase_deg: r.phase_deg,
            freqs: r.freqs,
        })
    }

    /// Stored positions averaged in power, or the live measurement if none.
    fn basis(&self) -> Option<Response> {
        let Some(first) = self.positions.first() else {
            return self.analyzer.result();
        };
        let mut avg = first.clone();
        let n = self.positions.len() as f32;
        for i in 0..avg.freqs.len() {
            let power: f32 = self
                .positions
                .iter()
                .map(|p| 10f32.powf(p.magnitude_db[i] / 10.0))
                .sum();
            avg.magnitude_db[i] = 10.0 * (power / n).log10();
            avg.coherence[i] = self.positions.iter().map(|p| p.coherence[i]).sum::<f32>() / n;
        }
        Some(avg)
    }

    pub fn propose(&self, caps: &EqCaps) -> Option<Proposal> {
        let r = self.basis()?;
        let target = self.target_for(&r.freqs);
        // Take out what the console EQ is already doing, so the bands computed
        // here replace it instead of piling up on top of it.
        let current: Vec<f32> = r
            .freqs
            .iter()
            .map(|f| response_db(&self.console_eq, *f, self.sample_rate))
            .collect();
        let raw: Vec<f32> = r
            .magnitude_db
            .iter()
            .zip(&current)
            .map(|(m, c)| m - c)
            .collect();
        let without = self.aligned(&r.freqs, &raw, &r.coherence, &target);
        let error: Vec<f32> = without.iter().zip(&target).map(|(m, t)| m - t).collect();
        let bands = propose(&r.freqs, &error, &r.coherence, caps, self.sample_rate);
        let with = |eq: &[f32]| -> Vec<f32> {
            let sum: Vec<f32> = without.iter().zip(eq).map(|(m, c)| m + c).collect();
            smooth_db(&sum, POINTS_PER_OCTAVE, self.smoothing)
        };
        let proposed: Vec<f32> = r
            .freqs
            .iter()
            .map(|f| response_db(&bands, *f, self.sample_rate))
            .collect();
        Some(Proposal {
            basis_db: with(&current),
            predicted_db: with(&proposed),
            bands,
        })
    }
}

mod sound;
mod traces;
pub use sound::Sound;
pub use traces::{Impulse, Trace, TraceCurve};
