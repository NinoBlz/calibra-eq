use calibra_core::analyzer::Analyzer;
use calibra_core::delay::find_delay;
use calibra_core::signal::PinkNoise;
use calibra_core::smooth::{log_grid, smooth_db};
use calibra_core::target::{Curve, TargetCurve};
use calibra_core::transfer::TransferEstimator;

const SR: f32 = 48_000.0;

fn noise(n: usize, seed: u64) -> Vec<f32> {
    let mut p = PinkNoise::new(seed);
    (0..n).map(|_| p.next_sample()).collect()
}

fn delayed(x: &[f32], d: usize, gain: f32) -> Vec<f32> {
    (0..x.len())
        .map(|i| if i >= d { gain * x[i - d] } else { 0.0 })
        .collect()
}

#[test]
fn pink_noise_is_bounded_and_falls_3_db_per_octave() {
    let x = noise(1 << 20, 1);
    assert!(x.iter().all(|v| v.abs() <= 1.0));
    // energy per octave of pink noise is constant
    let mut planner = realfft::RealFftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(x.len());
    let mut buf = x.clone();
    let mut spec = fft.make_output_vec();
    fft.process(&mut buf, &mut spec).unwrap();
    let octave = |lo: f32| -> f32 {
        let bin = |f: f32| (f * x.len() as f32 / SR) as usize;
        10.0 * spec[bin(lo)..bin(lo * 2.0)]
            .iter()
            .map(|c| c.norm_sqr())
            .sum::<f32>()
            .log10()
    };
    for lo in [125.0, 1000.0, 4000.0] {
        assert!((octave(lo) - octave(500.0)).abs() < 1.5, "octave {lo}");
    }
}

#[test]
fn transfer_of_a_pure_gain_is_flat_with_full_coherence() {
    let x = noise(48_000, 2);
    let y = delayed(&x, 0, 0.5);
    let mut est = TransferEstimator::new(4096);
    est.push(&x, &y);
    let r = est.result().unwrap();
    for k in 10..1500 {
        assert!((r.magnitude_db[k] + 6.0206).abs() < 0.05);
        assert!(r.coherence[k] > 0.999);
        assert!(r.phase_deg[k].abs() < 0.5);
    }
}

#[test]
fn coherence_collapses_for_unrelated_signals() {
    let mut est = TransferEstimator::new(2048);
    est.push(&noise(96_000, 3), &noise(96_000, 4));
    let r = est.result().unwrap();
    let mean: f32 = r.coherence[10..900].iter().sum::<f32>() / 890.0;
    assert!(mean < 0.15, "{mean}");
}

#[test]
fn no_result_before_one_full_block() {
    let mut est = TransferEstimator::new(4096);
    est.push(&noise(4095, 1), &noise(4095, 1));
    assert!(est.result().is_none());
}

#[test]
fn finds_the_delay_between_reference_and_mic() {
    let x = noise(48_000, 5);
    let y = delayed(&x, 1234, 0.3);
    assert_eq!(find_delay(&x, &y, 24_000), Some(1234));
}

#[test]
fn no_delay_is_reported_for_silence() {
    assert_eq!(
        find_delay(&noise(48_000, 5), &vec![0.0; 48_000], 24_000),
        None
    );
}

#[test]
fn log_grid_spans_the_audio_band() {
    let g = log_grid(20.0, 20_000.0, 48);
    assert!((g[0] - 20.0).abs() < 1e-3);
    assert!(*g.last().unwrap() <= 20_000.0 && *g.last().unwrap() > 19_000.0);
    assert!((g[48] - 40.0).abs() < 1e-2);
}

#[test]
fn smoothing_keeps_flat_curves_and_tames_spikes() {
    let g = log_grid(20.0, 20_000.0, 48);
    let flat = vec![3.0; g.len()];
    assert!(
        smooth_db(&flat, 48, 3)
            .iter()
            .all(|v| (v - 3.0).abs() < 1e-4)
    );
    let mut spike = vec![0.0; g.len()];
    spike[200] = 12.0;
    let s = smooth_db(&spike, 48, 3);
    assert!(s[200] < 3.0 && s[200] > 0.0);
}

#[test]
fn analyzer_compensates_delay_and_reports_on_a_log_grid() {
    let x = noise(48_000 * 6, 6);
    let y = delayed(&x, 2400, 0.5); // 50 ms, far longer than the short HF window
    let mut a = Analyzer::new(SR);
    a.set_delay(2400);
    for (cx, cy) in x.chunks(512).zip(y.chunks(512)) {
        a.push(cx, cy);
    }
    let r = a.result().unwrap();
    for (i, f) in r
        .freqs
        .iter()
        .enumerate()
        .filter(|(_, f)| **f > 30.0 && **f < 18_000.0)
    {
        assert!(
            (r.magnitude_db[i] + 6.02).abs() < 0.3,
            "{f} Hz {}",
            r.magnitude_db[i]
        );
        assert!(r.coherence[i] > 0.95, "{f} Hz {}", r.coherence[i]);
    }
}

#[test]
fn analyzer_reset_forgets_the_average() {
    let x = noise(48_000 * 3, 6);
    let mut a = Analyzer::new(SR);
    a.push(&x, &x);
    a.reset();
    assert!(a.result().is_none());
}

#[test]
fn curve_parses_calibration_files_and_interpolates_in_log_frequency() {
    let c = Curve::parse("\"Sens Factor =-1.2dB\"\n* comment\n100 0.0\n400\t2.0\n").unwrap();
    assert!((c.value_at(200.0) - 1.0).abs() < 1e-4);
    assert_eq!(c.value_at(20.0), 0.0);
    assert_eq!(c.value_at(10_000.0), 2.0);
    assert!(Curve::parse("nothing here").is_none());
}

#[test]
fn house_curve_boosts_bass_and_rolls_off_treble() {
    let t = TargetCurve::House;
    assert!(t.value_at(40.0) > 3.0);
    assert!(t.value_at(1000.0).abs() < 0.5);
    assert!(t.value_at(16_000.0) < -2.0);
    assert_eq!(TargetCurve::Flat.value_at(40.0), 0.0);
}

fn standard(id: &str) -> TargetCurve {
    TargetCurve::standard(id).unwrap()
}

fn close(a: (f32, f32), b: (f32, f32)) {
    assert!(
        (a.0 - b.0).abs() < 0.05 && (a.1 - b.1).abs() < 0.05,
        "{a:?} != {b:?}"
    );
}

/// SMPTE ST 202:2010, table 1 (level, +tolerance, -tolerance).
#[test]
fn x_curve_follows_the_smpte_table() {
    let t = standard("smpte-x");
    for (f, level, plus, minus) in [
        (31.5, -2.0, 3.0, 7.0),
        (63.0, 0.0, 3.0, 4.0),
        (1_000.0, 0.0, 3.0, 3.0),
        (2_500.0, -1.0, 3.0, 3.0),
        (8_000.0, -6.0, 3.0, 3.0),
        (10_000.0, -7.0, 3.0, 4.0),
        (16_000.0, -11.0, 3.0, 6.0),
    ] {
        assert!((t.value_at(f) - level).abs() < 0.05, "{f} Hz");
        close(t.limits_at(f).unwrap(), (level + plus, level - minus));
    }
    assert!(t.limits_at(25.0).is_none() && t.limits_at(18_000.0).is_none());
}

/// EBU Tech 3276, figure 2: ±3 dB, lower limit falling 1 dB/octave above 2 kHz.
#[test]
fn ebu_room_response_mask() {
    let t = standard("ebu-3276");
    assert_eq!(t.value_at(4_000.0), 0.0);
    close(t.limits_at(50.0).unwrap(), (3.0, -3.0));
    close(t.limits_at(2_000.0).unwrap(), (3.0, -3.0));
    close(t.limits_at(4_000.0).unwrap(), (3.0, -4.0));
    close(t.limits_at(16_000.0).unwrap(), (3.0, -6.0));
    assert!(t.limits_at(40.0).is_none());
}

/// ITU-R BS.1116-3, figure 2: 2 dB/octave below 250 Hz, 1.5 dB/octave above 2 kHz.
#[test]
fn itu_room_response_mask() {
    let t = standard("itu-1116");
    assert_eq!(t.value_at(100.0), 0.0);
    close(t.limits_at(50.0).unwrap(), (3.0, -7.64));
    close(t.limits_at(125.0).unwrap(), (3.0, -5.0));
    close(t.limits_at(1_000.0).unwrap(), (3.0, -3.0));
    close(t.limits_at(4_000.0).unwrap(), (3.0, -4.5));
    close(t.limits_at(16_000.0).unwrap(), (3.0, -7.5));
}

#[test]
fn only_standards_have_limits() {
    assert!(TargetCurve::Flat.limits_at(1_000.0).is_none());
    assert!(TargetCurve::House.limits_at(1_000.0).is_none());
    assert!(TargetCurve::standard("unknown").is_none());
}

#[test]
fn concert_curve_takes_the_chosen_bass_lift_and_treble_cut() {
    let t = TargetCurve::concert(9.0, -4.0);
    assert_eq!(t.value_at(40.0), 9.0);
    assert_eq!(t.value_at(80.0), 9.0);
    assert_eq!(t.value_at(1_000.0), 0.0);
    assert_eq!(t.value_at(16_000.0), -4.0);
    assert!(t.value_at(150.0) > 0.0 && t.value_at(150.0) < 9.0);
    assert!(t.limits_at(1_000.0).is_none());
}

#[test]
fn concert_curve_settings_are_bounded() {
    let t = TargetCurve::concert(60.0, 5.0);
    assert_eq!(t.value_at(40.0), 18.0);
    assert_eq!(t.value_at(16_000.0), 0.0);
}
