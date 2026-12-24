use calibra_core::level::{Meter, Weighting, weighting_db};
use calibra_core::target::Curve;

const SR: f32 = 48_000.0;

fn sine(f: f32, amplitude: f32, seconds: f32) -> Vec<f32> {
    (0..(seconds * SR) as usize)
        .map(|i| amplitude * (std::f32::consts::TAU * f * i as f32 / SR).sin())
        .collect()
}

fn close(a: f32, b: f32, tolerance: f32) {
    assert!((a - b).abs() < tolerance, "{a} != {b}");
}

#[test]
fn weighting_curves_match_the_standard_table() {
    for (f, a, c) in [
        (31.5, -39.4, -3.0),
        (100.0, -19.1, -0.3),
        (1000.0, 0.0, 0.0),
        (10_000.0, -2.5, -4.4),
    ] {
        close(weighting_db(Weighting::A, f), a, 0.15);
        close(weighting_db(Weighting::C, f), c, 0.15);
        close(weighting_db(Weighting::Z, f), 0.0, 1e-6);
    }
}

#[test]
fn a_full_scale_sine_reads_minus_three_db_rms() {
    let mut m = Meter::new(SR);
    assert!(m.reading(Weighting::Z).is_none());
    m.push(&sine(1000.0, 1.0, 3.0), None);
    let z = m.reading(Weighting::Z).unwrap();
    for v in [z.fast, z.slow, z.leq, z.max] {
        close(v, -3.01, 0.1);
    }
    close(m.reading(Weighting::A).unwrap().leq, -3.01, 0.1);
}

#[test]
fn low_frequencies_count_less_in_dba() {
    let mut m = Meter::new(SR);
    m.push(&sine(100.0, 0.5, 3.0), None);
    let level = |w| m.reading(w).unwrap().slow;
    close(level(Weighting::A) - level(Weighting::Z), -19.1, 0.5);
}

#[test]
fn leq_averages_energy_while_fast_follows_the_signal() {
    let mut m = Meter::new(SR);
    m.push(&sine(1000.0, 1.0, 5.0), None);
    m.push(&sine(1000.0, 0.01, 5.0), None);
    let r = m.reading(Weighting::Z).unwrap();
    close(r.fast, -43.0, 1.0);
    close(r.leq, -6.0, 0.3);
    close(r.max, -3.0, 0.2);
    assert!((m.leq_seconds() - 10.0).abs() < 0.3);
    m.reset_leq();
    m.push(&sine(1000.0, 0.01, 1.0), None);
    close(m.reading(Weighting::Z).unwrap().leq, -43.0, 0.5);
}

#[test]
fn third_octave_bands_put_a_tone_in_its_band() {
    let mut m = Meter::new(SR);
    m.push(&sine(1000.0, 1.0, 3.0), None);
    let bands = m.bands();
    assert_eq!(bands.len(), 31);
    let loudest = bands.iter().max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
    close(loudest.0, 1000.0, 1.0);
    close(loudest.1, -3.01, 0.2);
    assert!(bands.iter().filter(|b| b.0 < 500.0).all(|b| b.1 < -60.0));
}

#[test]
fn the_microphone_calibration_is_taken_out() {
    let mic = Curve::parse("20 0\n500 0\n1000 4\n20000 4").unwrap();
    let mut m = Meter::new(SR);
    m.push(&sine(1000.0, 1.0, 3.0), Some(&mic));
    close(m.reading(Weighting::Z).unwrap().slow, -7.01, 0.1);
}
