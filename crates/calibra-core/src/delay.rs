use realfft::RealFftPlanner;

/// Delay of `measured` behind `reference`, in samples, up to `max` (GCC-PHAT).
/// `None` when there is no signal or no clear correlation peak.
pub fn find_delay(reference: &[f32], measured: &[f32], max: usize) -> Option<usize> {
    let n = reference.len().min(measured.len());
    let corr = correlation(&reference[..n], &measured[..n])?;
    peak(&corr, max.min(n - 1))
}

/// The same delay to a fraction of a sample.
pub fn fine_delay(reference: &[f32], measured: &[f32], max: usize) -> Option<f64> {
    let n = reference.len().max(measured.len());
    let corr = correlation(reference, measured)?;
    let lag = peak(&corr, max.min(n - 1))?;
    // a parabola through the peak and its two neighbours
    let at = |i: usize| corr[i % corr.len()].abs() as f64;
    let (a, b, c) = (at(lag + corr.len() - 1), at(lag), at(lag + 1));
    let curve = a - 2.0 * b + c;
    let shift = if curve < 0.0 { 0.5 * (a - c) / curve } else { 0.0 };
    Some(lag as f64 + shift.clamp(-0.5, 0.5))
}

fn peak(corr: &[f32], max: usize) -> Option<usize> {
    let (lag, peak) = corr[..=max]
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))?;
    let rms = (corr.iter().map(|v| v * v).sum::<f32>() / corr.len() as f32).sqrt();
    (peak.abs() > 6.0 * rms).then_some(lag)
}

/// Phase-only cross-correlation; index = how far `measured` lags.
fn correlation(reference: &[f32], measured: &[f32]) -> Option<Vec<f32>> {
    let n = reference.len().max(measured.len());
    let energy = |x: &[f32]| x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32;
    if n < 2 || energy(reference) < 1e-10 || energy(measured) < 1e-10 {
        return None;
    }
    let size = (2 * n).next_power_of_two();
    let mut planner = RealFftPlanner::<f32>::new();
    let forward = planner.plan_fft_forward(size);
    let inverse = planner.plan_fft_inverse(size);
    let spectrum = |x: &[f32]| {
        let mut buf = x.to_vec();
        buf.resize(size, 0.0);
        let mut out = forward.make_output_vec();
        forward
            .process(&mut buf, &mut out)
            .expect("buffer sizes match the FFT plan");
        out
    };
    let x = spectrum(reference);
    let mut cross = spectrum(measured);
    for (c, r) in cross.iter_mut().zip(&x) {
        let v = *c * r.conj();
        *c = v / v.norm().max(1e-12);
    }
    // the DC and Nyquist bins of a real signal must have no imaginary part
    cross[0].im = 0.0;
    cross.last_mut()?.im = 0.0;
    let mut corr = inverse.make_output_vec();
    inverse
        .process(&mut cross, &mut corr)
        .expect("buffer sizes match the FFT plan");
    Some(corr)
}
