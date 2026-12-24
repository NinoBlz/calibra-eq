//! Impulse response, from the averaged dual-channel spectra.
use crate::transfer::TransferEstimator;
use realfft::{RealFftPlanner, num_complex::Complex32};

/// Samples in one analysis block, and in the response.
pub const LENGTH: usize = 16_384;

/// Response of `measured` to `reference`, both already roughly aligned. The
/// second half holds what arrives before the reference (negative time).
pub fn impulse_response(reference: &[f32], measured: &[f32]) -> Option<Vec<f32>> {
    let mut estimator = TransferEstimator::new(LENGTH);
    estimator.push(reference, measured);
    if estimator.blocks() < 2 {
        return None;
    }
    let bins = LENGTH / 2 + 1;
    let spectra: Vec<_> = (0..bins).map(|k| estimator.sum(k, k)).collect();
    // keeps bins the reference never excites from blowing up
    let floor = 1e-4 * spectra.iter().map(|s| s.0).sum::<f64>() / bins as f64;
    if floor <= 0.0 {
        return None;
    }
    let mut h: Vec<Complex32> = spectra
        .iter()
        .map(|(sxx, _, re, im)| {
            Complex32::new((re / (sxx + floor)) as f32, (im / (sxx + floor)) as f32)
        })
        .collect();
    // the DC and Nyquist bins of a real signal must have no imaginary part
    h[0].im = 0.0;
    h[bins - 1].im = 0.0;
    let inverse = RealFftPlanner::<f32>::new().plan_fft_inverse(LENGTH);
    let mut out = inverse.make_output_vec();
    inverse
        .process(&mut h, &mut out)
        .expect("buffer sizes match the FFT plan");
    out.iter_mut().for_each(|v| *v /= LENGTH as f32);
    Some(out)
}
