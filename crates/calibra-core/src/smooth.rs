/// Logarithmic frequency grid with `ppo` points per octave.
pub fn log_grid(lo: f32, hi: f32, ppo: usize) -> Vec<f32> {
    (0..)
        .map(|i| lo * 2f32.powf(i as f32 / ppo as f32))
        .take_while(|f| *f <= hi)
        .collect()
}

/// 1/`frac` octave smoothing (power average) of a dB curve on a `ppo` grid.
pub fn smooth_db(values: &[f32], ppo: usize, frac: usize) -> Vec<f32> {
    let half = ppo / (2 * frac.max(1));
    (0..values.len())
        .map(|i| {
            let w = &values[i.saturating_sub(half)..(i + half + 1).min(values.len())];
            10.0 * (w.iter().map(|v| 10f32.powf(v / 10.0)).sum::<f32>() / w.len() as f32).log10()
        })
        .collect()
}
