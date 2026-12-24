use calibra_core::smooth::log_grid;
use calibra_solver::{Band, EqCaps, propose, response_db};

const SR: f32 = 48_000.0;

fn grid() -> Vec<f32> {
    log_grid(20.0, 20_000.0, 48)
}

fn curve(bands: &[Band]) -> Vec<f32> {
    grid().iter().map(|f| response_db(bands, *f, SR)).collect()
}

fn peak(freq: f32, gain_db: f32, q: f32) -> Band {
    Band { freq, gain_db, q }
}

fn residual_rms(error: &[f32], bands: &[Band]) -> f32 {
    let r: Vec<f32> = error.iter().zip(curve(bands)).map(|(e, c)| e + c).collect();
    (r.iter().map(|v| v * v).sum::<f32>() / r.len() as f32).sqrt()
}

#[test]
fn a_peaking_band_has_its_gain_at_its_centre() {
    let b = [peak(1000.0, -6.0, 2.0)];
    assert!((response_db(&b, 1000.0, SR) + 6.0).abs() < 0.01);
    assert!(response_db(&b, 50.0, SR).abs() < 0.1);
}

#[test]
fn cuts_a_room_resonance() {
    let error = curve(&[peak(80.0, 8.0, 3.0)]);
    let bands = propose(
        &grid(),
        &error,
        &vec![1.0; error.len()],
        &EqCaps::wing(),
        SR,
    );
    assert!(!bands.is_empty());
    assert!(
        residual_rms(&error, &bands) < 0.4,
        "{}",
        residual_rms(&error, &bands)
    );
}

#[test]
fn stays_within_the_device_limits() {
    let error: Vec<f32> = grid()
        .iter()
        .map(|f| 12.0 * (f.log2() * 3.0).sin())
        .collect();
    let caps = EqCaps {
        max_bands: 3,
        ..EqCaps::wing()
    };
    let bands = propose(&grid(), &error, &vec![1.0; error.len()], &caps, SR);
    assert!(bands.len() <= 3);
    for b in bands {
        assert!(
            b.gain_db <= 3.0 && b.gain_db >= -15.0 && b.q >= 0.44 && b.q <= 10.0,
            "{b:?}"
        );
    }
}

#[test]
fn ignores_frequencies_with_low_coherence() {
    let error = curve(&[peak(80.0, 8.0, 3.0)]);
    let coherence: Vec<f32> = grid()
        .iter()
        .map(|f| if *f < 200.0 { 0.2 } else { 1.0 })
        .collect();
    let bands = propose(&grid(), &error, &coherence, &EqCaps::wing(), SR);
    assert!(bands.iter().all(|b| b.freq > 150.0), "{bands:?}");
}

#[test]
fn does_not_fill_a_narrow_dip() {
    let error = curve(&[peak(500.0, -12.0, 9.0)]);
    let bands = propose(
        &grid(),
        &error,
        &vec![1.0; error.len()],
        &EqCaps::wing(),
        SR,
    );
    assert!(bands.iter().all(|b| b.gain_db < 1.0), "{bands:?}");
}

#[test]
fn a_flat_response_needs_no_correction() {
    let flat = vec![0.0; grid().len()];
    assert!(propose(&grid(), &flat, &vec![1.0; flat.len()], &EqCaps::wing(), SR).is_empty());
}

#[test]
fn stacked_boosts_never_exceed_the_limit() {
    let error = vec![-12.0; grid().len()];
    let bands = propose(
        &grid(),
        &error,
        &vec![1.0; error.len()],
        &EqCaps::wing(),
        SR,
    );
    assert!(!bands.is_empty());
    let top = curve(&bands).into_iter().fold(0.0f32, f32::max);
    assert!(top <= 3.05, "{top} {bands:?}");
}

#[test]
fn brings_a_whole_virtual_room_within_tolerance() {
    // several resonances, as in a real room
    let room = [
        peak(55.0, 6.0, 4.0),
        peak(110.0, 7.0, 3.0),
        peak(240.0, 4.0, 1.4),
        peak(900.0, -2.0, 1.0),
        peak(3200.0, 4.0, 2.0),
    ];
    let error = curve(&room);
    let bands = propose(
        &grid(),
        &error,
        &vec![1.0; error.len()],
        &EqCaps::wing(),
        SR,
    );
    // Peaks must be tamed; dips are deliberately corrected less (boost rules).
    for (f, (e, c)) in grid().iter().zip(error.iter().zip(curve(&bands))) {
        if *f > 35.0 && *f < 14_000.0 {
            assert!(e + c < 1.5 && e + c > -2.5, "{f} Hz {} {bands:?}", e + c);
        }
    }
}

/// A very deep cut asked by a measurement is more often a bad reading than a
/// system that needs it.
#[test]
fn never_cuts_more_than_nine_decibels() {
    let freqs = calibra_core::smooth::log_grid(20.0, 20_000.0, 48);
    let error: Vec<f32> = freqs
        .iter()
        .map(|f| if (200.0..400.0).contains(f) { 18.0 } else { 0.0 })
        .collect();
    let coherence = vec![1.0; freqs.len()];
    let bands = calibra_solver::propose(&freqs, &error, &coherence, &calibra_solver::EqCaps::wing(), 48_000.0);
    assert!(!bands.is_empty());
    for f in &freqs {
        let total = calibra_solver::response_db(&bands, *f, 48_000.0);
        assert!(total >= -9.05, "{total} dB at {f} Hz");
    }
}
