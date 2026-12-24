//! Turns a measured error curve into parametric EQ settings within a device's limits.
use calibra_core::smooth::smooth_db;

/// One peaking (bell) filter.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Band {
    pub freq: f32,
    pub gain_db: f32,
    pub q: f32,
}

/// What the target equalizer can do.
#[derive(Clone, Copy, Debug)]
pub struct EqCaps {
    pub max_bands: usize,
    pub min_gain_db: f32,
    pub max_gain_db: f32,
    /// Safety limit on boosts, usually lower than what the device allows.
    pub max_boost_db: f32,
    pub min_q: f32,
    pub max_q: f32,
}

impl EqCaps {
    /// The six middle bands of a Behringer Wing main or matrix EQ (bells only).
    pub fn wing() -> Self {
        Self {
            max_bands: 6,
            min_gain_db: -15.0,
            max_gain_db: 15.0,
            max_boost_db: 3.0,
            min_q: 0.44,
            max_q: 10.0,
        }
    }
}

/// Magnitude of a cascade of peaking biquads (RBJ cookbook) at `f` Hz.
pub fn response_db(bands: &[Band], f: f32, sample_rate: f32) -> f32 {
    bands.iter().map(|b| band_db(b, f, sample_rate)).sum()
}

fn band_db(b: &Band, f: f32, sample_rate: f32) -> f32 {
    use std::f64::consts::TAU;
    let a = 10f64.powf(b.gain_db as f64 / 40.0);
    let w0 = TAU * b.freq as f64 / sample_rate as f64;
    let alpha = w0.sin() / (2.0 * b.q as f64);
    let w = TAU * f as f64 / sample_rate as f64;
    let power = |c0: f64, c1: f64, c2: f64| {
        let re = c0 + c1 * w.cos() + c2 * (2.0 * w).cos();
        let im = c1 * w.sin() + c2 * (2.0 * w).sin();
        re * re + im * im
    };
    let num = power(1.0 + alpha * a, -2.0 * w0.cos(), 1.0 - alpha * a);
    let den = power(1.0 + alpha / a, -2.0 * w0.cos(), 1.0 - alpha / a);
    (10.0 * (num / den).log10()) as f32
}

fn running_median(values: &[f32], half: usize) -> Vec<f32> {
    (0..values.len())
        .map(|i| {
            let mut w = values[i.saturating_sub(half)..(i + half + 1).min(values.len())].to_vec();
            w.sort_by(f32::total_cmp);
            w[w.len() / 2]
        })
        .collect()
}

const POINTS_PER_OCTAVE: usize = 48;
const MIN_COHERENCE: f32 = 0.6;
const RANGE_HZ: (f32, f32) = (30.0, 16_000.0);
/// Broad dips shallower than this are not boosted.
const DIP_TOLERANCE_DB: f32 = 1.5;
/// A band must remove at least this much weighted squared error (mean dB²).
const MIN_IMPROVEMENT: f32 = 0.02;

/// Never cut deeper than this, whatever the console allows: a measurement
/// asking for more is usually reading a cancellation or going wrong.
const MAX_CUT_DB: f32 = 9.0;

/// Proposes filters that bring `error_db` (measured minus target, on a 48 points
/// per octave grid) towards zero. Frequencies with low coherence are ignored.
pub fn propose(
    freqs: &[f32],
    error_db: &[f32],
    coherence: &[f32],
    caps: &EqCaps,
    sample_rate: f32,
) -> Vec<Band> {
    let weight: Vec<f32> = freqs
        .iter()
        .zip(coherence)
        .map(|(f, c)| {
            if *f >= RANGE_HZ.0 && *f <= RANGE_HZ.1 && *c >= MIN_COHERENCE {
                *c
            } else {
                0.0
            }
        })
        .collect();
    // Peaks are corrected in detail; dips only as far as the median over one
    // octave shows them, so that narrow cancellations are left alone.
    let fine = smooth_db(error_db, POINTS_PER_OCTAVE, 12);
    let wide = running_median(error_db, POINTS_PER_OCTAVE / 2);
    let wanted: Vec<f32> = fine
        .iter()
        .zip(&wide)
        .map(|(f, w)| {
            if *f > 0.0 {
                -f
            } else {
                (-w - DIP_TOLERANCE_DB).max(0.0).min(-f)
            }
        })
        .collect();

    let cost = |residual: &[f32]| {
        residual
            .iter()
            .zip(&weight)
            .map(|(r, w)| w * r * r)
            .sum::<f32>()
            / residual.len().max(1) as f32
    };
    let clamp = |b: Band| Band {
        freq: b.freq.clamp(RANGE_HZ.0, RANGE_HZ.1),
        gain_db: b
            .gain_db
            .clamp(
                caps.min_gain_db.max(-MAX_CUT_DB),
                caps.max_gain_db.min(caps.max_boost_db),
            ),
        q: b.q.clamp(caps.min_q, caps.max_q),
    };

    // Cost of one band against what the other bands leave, or infinity if the
    // whole cascade would boost past the limit.
    let score = |b: &Band, residual: &[f32], others: &[f32]| {
        let mut sum = 0.0f32;
        for i in 0..residual.len() {
            let db = band_db(b, freqs[i], sample_rate);
            if b.gain_db > 0.0 && others[i] + db > caps.max_boost_db + 0.01 {
                return f32::INFINITY;
            }
            if b.gain_db < 0.0 && others[i] + db < -MAX_CUT_DB - 0.01 {
                return f32::INFINITY;
            }
            sum += weight[i] * (residual[i] - db).powi(2);
        }
        sum / residual.len().max(1) as f32
    };
    // Coordinate descent with shrinking steps.
    let refine = |start: Band, residual: &[f32], others: &[f32]| {
        let mut best = clamp(start);
        while best.gain_db != 0.0 && score(&best, residual, others).is_infinite() {
            best.gain_db -= best.gain_db.signum() * best.gain_db.abs().min(0.25);
        }
        let mut best_cost = score(&best, residual, others);
        let (mut df, mut dg, mut dq) = (0.25f32, 2.0f32, 1.0f32);
        for _ in 0..40 {
            let mut improved = false;
            for (f, g, q) in [
                (df, 0.0, 0.0),
                (-df, 0.0, 0.0),
                (0.0, dg, 0.0),
                (0.0, -dg, 0.0),
                (0.0, 0.0, dq),
                (0.0, 0.0, -dq),
            ] {
                let next = clamp(Band {
                    freq: best.freq * 2f32.powf(f),
                    gain_db: best.gain_db + g,
                    q: best.q * 2f32.powf(q),
                });
                let c = score(&next, residual, others);
                if c < best_cost {
                    (best, best_cost, improved) = (next, c, true);
                }
            }
            if !improved {
                (df, dg, dq) = (df * 0.5, dg * 0.5, dq * 0.5);
            }
        }
        (best, best_cost)
    };

    let mut total = vec![0.0f32; freqs.len()];
    let mut residual = wanted;
    let mut bands: Vec<Band> = Vec::new();
    let add = |v: &mut [f32], b: &Band, sign: f32| {
        v.iter_mut()
            .zip(freqs)
            .for_each(|(x, f)| *x += sign * band_db(b, *f, sample_rate));
    };
    while bands.len() < caps.max_bands {
        // Seed at the largest weighted error, trying a wide, medium and narrow bell.
        let seed = (0..residual.len()).max_by(|&i, &j| {
            (weight[i] * residual[i].abs()).total_cmp(&(weight[j] * residual[j].abs()))
        });
        let Some(seed) = seed else { break };
        let (best, best_cost) = [0.7, 2.0, 6.0]
            .map(|q| {
                refine(
                    Band {
                        freq: freqs[seed],
                        gain_db: residual[seed],
                        q,
                    },
                    &residual,
                    &total,
                )
            })
            .into_iter()
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .expect("three candidates");
        if cost(&residual) - best_cost < MIN_IMPROVEMENT || best.gain_db.abs() < 0.5 {
            break;
        }
        add(&mut residual, &best, -1.0);
        add(&mut total, &best, 1.0);
        bands.push(best);
        // Adjust every band again now that they all interact.
        for _ in 0..4 {
            for band in &mut bands {
                add(&mut residual, band, 1.0);
                add(&mut total, band, -1.0);
                *band = refine(*band, &residual, &total).0;
                add(&mut residual, band, -1.0);
                add(&mut total, band, 1.0);
            }
        }
    }
    bands.retain(|b| b.gain_db.abs() >= 0.3);
    bands.sort_by(|a, b| a.freq.total_cmp(&b.freq));
    bands
}
