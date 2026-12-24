//! Curves kept for comparison, the impulse response and delay tracking: the
//! parts of the session that help check a measurement.
use crate::{Session, level_onto};
use calibra_core::analyzer::POINTS_PER_OCTAVE;
use calibra_core::delay::find_delay;
use calibra_core::impulse::{LENGTH, impulse_response};
use calibra_core::smooth::smooth_db;

const MAX_TRACES: usize = 3;
/// Impulse response shown from this much before the delay in use...
const BEFORE_MS: f32 = 20.0;
/// ...to this much after it.
const AFTER_MS: f32 = 100.0;
const IMPULSE_POINTS: usize = 600;
/// The tracking ignores smaller moves: each change restarts the average.
const TRACK_DEAD_BAND_MS: f32 = 0.5;
/// Two readings closer than this confirm each other.
const TRACK_AGREE_MS: f32 = 0.1;

/// One measurement as it was captured (microphone calibration applied).
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Trace {
    pub id: u32,
    pub name: String,
    /// Which of the chart colors, kept for the life of the curve.
    pub color: usize,
    pub visible: bool,
    freqs: Vec<f32>,
    magnitude_db: Vec<f32>,
    phase_deg: Vec<f32>,
    coherence: Vec<f32>,
}

/// A stored curve ready to draw next to the live one.
#[derive(Clone, serde::Serialize)]
pub struct TraceCurve {
    pub id: u32,
    pub name: String,
    pub color: usize,
    pub visible: bool,
    pub freqs: Vec<f32>,
    pub measured_db: Vec<f32>,
    pub phase_deg: Vec<f32>,
}

#[derive(Clone, serde::Serialize)]
pub struct Impulse {
    /// The delay currently compensated.
    pub delay_ms: f32,
    /// Where the strongest arrival is.
    pub peak_ms: f32,
    pub start_ms: f32,
    pub step_ms: f32,
    /// Between -1 and 1, relative to the peak.
    pub values: Vec<f32>,
}

impl Session {
    /// Keeps the live measurement under `name`.
    pub fn capture_trace(&mut self, name: &str) -> Result<u32, String> {
        if self.traces.len() >= MAX_TRACES {
            return Err(format!(
                "Déjà {MAX_TRACES} courbes enregistrées : supprimez-en une."
            ));
        }
        let r = self
            .analyzer
            .result()
            .ok_or("Attendez que les courbes apparaissent.")?;
        let id = self.traces.iter().map(|t| t.id).max().unwrap_or(0) + 1;
        let color = (0..MAX_TRACES)
            .find(|c| self.traces.iter().all(|t| t.color != *c))
            .unwrap_or(0);
        let name = match name.trim() {
            "" => format!("Courbe {id}"),
            n => n.chars().take(40).collect(),
        };
        let magnitude_db = self.calibrated(&r.freqs, &r.magnitude_db);
        self.traces.push(Trace {
            id,
            name,
            color,
            visible: true,
            magnitude_db,
            freqs: r.freqs,
            phase_deg: r.phase_deg,
            coherence: r.coherence,
        });
        Ok(id)
    }

    pub fn remove_trace(&mut self, id: u32) {
        self.traces.retain(|t| t.id != id);
    }

    pub fn set_trace_visible(&mut self, id: u32, visible: bool) {
        if let Some(t) = self.traces.iter_mut().find(|t| t.id == id) {
            t.visible = visible;
        }
    }

    pub fn traces(&self) -> &[Trace] {
        &self.traces
    }

    /// Takes back curves saved earlier; damaged ones are left out.
    pub fn load_traces(&mut self, traces: Vec<Trace>) {
        self.traces = traces
            .into_iter()
            .filter(|t| {
                let n = t.freqs.len();
                n > 0 && [&t.magnitude_db, &t.phase_deg, &t.coherence].map(Vec::len) == [n; 3]
            })
            .take(MAX_TRACES)
            .collect();
    }

    /// The stored curves, leveled and smoothed like the live one.
    pub fn trace_curves(&self) -> Vec<TraceCurve> {
        self.traces
            .iter()
            .map(|t| {
                let target = self.target_for(&t.freqs);
                let leveled = level_onto(
                    &t.freqs,
                    &t.magnitude_db,
                    &t.coherence,
                    &target,
                    self.target.mean_band(),
                );
                TraceCurve {
                    id: t.id,
                    name: t.name.clone(),
                    color: t.color,
                    visible: t.visible,
                    freqs: t.freqs.clone(),
                    measured_db: smooth_db(&leveled, POINTS_PER_OCTAVE, self.smoothing),
                    phase_deg: t.phase_deg.clone(),
                }
            })
            .collect()
    }

    /// The impulse response around the delay in use, from the last two seconds.
    pub fn impulse(&self) -> Option<Impulse> {
        let delay = self.analyzer.delay();
        let (reference, mic): (Vec<f32>, Vec<f32>) = self.history.iter().copied().unzip();
        let n = reference.len().checked_sub(delay)?;
        let response = impulse_response(&reference[..n], &mic[delay..])?;
        // lag relative to the delay: the second half of the response is negative
        let at = |lag: isize| response[lag.rem_euclid(LENGTH as isize) as usize];
        let half = (LENGTH / 2) as isize;
        let peak_lag = (-half..half).max_by(|a, b| at(*a).abs().total_cmp(&at(*b).abs()))?;
        let peak = at(peak_lag).abs();
        if peak <= 0.0 {
            return None;
        }
        let ms = |samples: f32| samples / self.sample_rate * 1000.0;
        let samples = |ms: f32| (ms / 1000.0 * self.sample_rate) as isize;
        let (first, last) = (-samples(BEFORE_MS), samples(AFTER_MS));
        let bucket = ((last - first) as usize).div_ceil(IMPULSE_POINTS).max(1);
        // one value per bucket, its largest swing, so that no peak is lost
        let values = (first..last)
            .step_by(bucket)
            .map(|start| {
                (start..(start + bucket as isize).min(last))
                    .map(at)
                    .fold(0.0f32, |a, v| if v.abs() > a.abs() { v } else { a })
                    / peak
            })
            .collect();
        Some(Impulse {
            delay_ms: self.delay_ms(),
            peak_ms: self.delay_ms() + ms(peak_lag as f32),
            start_ms: self.delay_ms() + ms(first as f32),
            step_ms: ms(bucket as f32),
            values,
        })
    }

    /// Call every second or two: follows the delay once a new value has been
    /// read twice in a row. `true` when it changed (the average restarts).
    pub fn track_delay(&mut self) -> bool {
        let (reference, mic): (Vec<f32>, Vec<f32>) = self.history.iter().copied().unzip();
        let Some(found) = find_delay(&reference, &mic, self.sample_rate as usize) else {
            self.delay_candidate = None;
            return false;
        };
        let apart = |a: usize, b: usize| a.abs_diff(b) as f32 / self.sample_rate * 1000.0;
        if apart(found, self.analyzer.delay()) <= TRACK_DEAD_BAND_MS {
            self.delay_candidate = None;
            return false;
        }
        match self.delay_candidate.replace(found) {
            Some(before) if apart(before, found) <= TRACK_AGREE_MS => {
                self.delay_candidate = None;
                self.analyzer.set_delay(found);
                true
            }
            _ => false,
        }
    }
}
