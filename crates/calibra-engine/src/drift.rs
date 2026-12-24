//! Follows the difference between the clock playing the noise and the clock
//! recording it: without this a long average cancels the treble.
use calibra_core::delay::fine_delay;
use std::collections::VecDeque;

const SEGMENT: usize = 16_384;
/// How far around the expected delay a segment is searched, in samples.
const SPAN: usize = 96;
const KEPT: usize = 20;
/// Slower drifts than this are indistinguishable from none.
const NONE_BELOW: f64 = 1e-6;
const IMPLAUSIBLE: f64 = 500e-6;
/// A point this far from the line means the speaker or the path changed.
const JUMP: f64 = 8.0;

/// Delay of the segment of `history` ending `back` samples ago, near `expected`.
pub(crate) fn segment_delay(history: &VecDeque<(f32, f32)>, back: usize, expected: f64) -> Option<f64> {
    let expected = expected.round().max(0.0) as usize;
    let end = history.len().checked_sub(back)?;
    let start = end.checked_sub(SEGMENT)?;
    let from = start.checked_sub(expected + SPAN)?;
    let mic: Vec<f32> = history.range(start..end).map(|s| s.1).collect();
    let to = (from + SEGMENT + 2 * SPAN).min(history.len());
    let reference: Vec<f32> = history.range(from..to).map(|s| s.0).collect();
    let k = fine_delay(&mic, &reference, 2 * SPAN)?;
    Some((expected + SPAN) as f64 - k)
}

/// Delays measured over time, and the straight line through them.
#[derive(Default)]
pub(crate) struct Drift {
    /// (time in samples, delay in samples)
    points: VecDeque<(f64, f64)>,
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    (v[(v.len() - 1) / 2] + v[v.len() / 2]) / 2.0
}

impl Drift {
    pub fn clear(&mut self) {
        self.points.clear();
    }

    pub fn add(&mut self, time: f64, delay: f64) {
        if let Some((rate, at_zero)) = self.line()
            && (at_zero + rate * time - delay).abs() > JUMP
        {
            self.clear();
        }
        self.points.push_back((time, delay));
        if self.points.len() > KEPT {
            self.points.pop_front();
        }
    }

    /// (samples of delay per sample, delay at time zero), by the median of the
    /// slopes so that a bad reading does not count.
    pub fn line(&self) -> Option<(f64, f64)> {
        if self.points.len() < 3 {
            return None;
        }
        let mut slopes = Vec::new();
        for (i, a) in self.points.iter().enumerate() {
            for b in self.points.iter().skip(i + 1) {
                if (b.0 - a.0).abs() > 1.0 {
                    slopes.push((b.1 - a.1) / (b.0 - a.0));
                }
            }
        }
        if slopes.is_empty() {
            return None;
        }
        let mut rate = median(slopes);
        if rate.abs() < NONE_BELOW {
            rate = 0.0;
        }
        if rate.abs() > IMPLAUSIBLE {
            return None;
        }
        let at_zero = median(self.points.iter().map(|(t, d)| d - rate * t).collect());
        Some((rate, at_zero))
    }

    pub const SEGMENT: usize = SEGMENT;
}
