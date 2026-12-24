use calibra_core::signal::PinkNoise;
use calibra_core::target::{Curve, TargetCurve};
use calibra_engine::{Session, SimulatedRoom};
use calibra_solver::{Band, EqCaps, response_db};

const SR: f32 = 48_000.0;

fn run(session: &mut Session, room: &mut SimulatedRoom, seconds: f32) {
    let mut noise = PinkNoise::new(9);
    for _ in 0..(seconds * SR / 480.0) as usize {
        let r: Vec<f32> = (0..480).map(|_| 0.2 * noise.next_sample()).collect();
        let m: Vec<f32> = r.iter().map(|s| room.process(*s)).collect();
        session.push(&r, &m);
    }
}

fn room() -> SimulatedRoom {
    // a resonance at 80 Hz, 20 ms away, 20 dB down
    SimulatedRoom::new(
        SR,
        vec![Band {
            freq: 80.0,
            gain_db: 8.0,
            q: 3.0,
        }],
        960,
        -20.0,
        0.0,
    )
}

fn at(freqs: &[f32], v: &[f32], f: f32) -> f32 {
    v[freqs.iter().position(|x| *x >= f).unwrap()]
}

#[test]
fn measures_a_virtual_room_and_proposes_the_cut() {
    let (mut s, mut r) = (Session::new(SR), room());
    run(&mut s, &mut r, 3.0);
    assert_eq!(s.find_delay(), Some(960.0 / SR * 1000.0));
    run(&mut s, &mut r, 8.0);
    s.set_target(TargetCurve::Flat);
    let snap = s.snapshot().unwrap();
    // the level is aligned, so only the resonance stands out
    assert!(at(&snap.freqs, &snap.measured_db, 1000.0).abs() < 0.5);
    assert!(at(&snap.freqs, &snap.measured_db, 80.0) > 6.0);
    let p = s.propose(&EqCaps::wing()).unwrap();
    assert!(
        p.bands
            .iter()
            .any(|b| (b.freq - 80.0).abs() < 8.0 && b.gain_db < -5.0),
        "{:?}",
        p.bands
    );
    assert!(at(&snap.freqs, &p.predicted_db, 80.0).abs() < 1.5);
    assert!((response_db(&p.bands, 80.0, SR) + 8.0).abs() < 1.5);
}

#[test]
fn nothing_to_show_before_any_audio() {
    let s = Session::new(SR);
    assert!(s.snapshot().is_none());
    assert!(s.propose(&EqCaps::wing()).is_none());
}

#[test]
fn stored_positions_are_averaged_and_can_be_cleared() {
    let mut s = Session::new(SR);
    s.set_target(TargetCurve::Flat);
    assert!(!s.store_position());
    let mut a = room();
    run(&mut s, &mut a, 8.0);
    assert!(s.store_position());
    s.reset_average();
    let mut b = SimulatedRoom::new(SR, vec![], 0, -20.0, 0.0);
    run(&mut s, &mut b, 8.0);
    assert!(s.store_position());
    assert_eq!(s.positions(), 2);
    // power average of +8 dB and 0 dB is about +5.6 dB
    let p = s.propose(&EqCaps::wing()).unwrap();
    let at80 = response_db(&p.bands, 80.0, SR);
    assert!(at80 < -3.0 && at80 > -7.0, "{at80}");
    s.clear_positions();
    assert_eq!(s.positions(), 0);
}

#[test]
fn microphone_calibration_is_removed_from_the_measurement() {
    let (mut s, mut r) = (
        Session::new(SR),
        SimulatedRoom::new(SR, vec![], 0, -20.0, 0.0),
    );
    s.set_target(TargetCurve::Flat);
    s.set_mic_calibration(Curve::parse("20 0\n4000 0\n8000 4\n20000 4"));
    run(&mut s, &mut r, 8.0);
    let snap = s.snapshot().unwrap();
    assert!((at(&snap.freqs, &snap.measured_db, 10_000.0) + 4.0).abs() < 0.5);
}

#[test]
fn reports_levels_and_clipping() {
    let mut s = Session::new(SR);
    s.push(&[0.5; 100], &[1.0; 100]);
    let l = s.levels();
    assert!((l.reference_db + 6.02).abs() < 0.1 && l.mic_clipped);
}

#[test]
fn captured_curves_stay_to_be_compared_after_the_room_changes() {
    let (mut s, mut r) = (Session::new(SR), room());
    s.set_target(TargetCurve::Flat);
    assert!(s.capture_trace("vide").is_err(), "nothing measured yet");
    run(&mut s, &mut r, 8.0);
    let before = s.capture_trace("Avant").unwrap();
    s.reset_average();
    let mut flat = SimulatedRoom::new(SR, vec![], 0, -20.0, 0.0);
    run(&mut s, &mut flat, 8.0);
    let after = s.capture_trace("  ").unwrap();
    let curves = s.trace_curves();
    assert_eq!(curves.len(), 2);
    assert_eq!((curves[0].id, curves[0].name.as_str()), (before, "Avant"));
    assert_eq!(curves[1].name, "Courbe 2");
    assert!(at(&curves[0].freqs, &curves[0].measured_db, 80.0) > 6.0);
    assert!(at(&curves[1].freqs, &curves[1].measured_db, 80.0).abs() < 0.5);
    assert_ne!(curves[0].color, curves[1].color);
    // a new sound card must not lose them, and colors follow their curve
    let mut other = s.with_sample_rate(44_100.0);
    other.remove_trace(before);
    let left = other.trace_curves();
    assert_eq!(
        (left.len(), left[0].id, left[0].color),
        (1, after, curves[1].color)
    );
}

#[test]
fn at_most_three_curves_are_kept() {
    let (mut s, mut r) = (Session::new(SR), room());
    run(&mut s, &mut r, 8.0);
    for _ in 0..3 {
        s.capture_trace("a").unwrap();
    }
    assert!(s.capture_trace("b").unwrap_err().contains("3"));
    let first = s.trace_curves()[0].id;
    s.set_trace_visible(first, false);
    assert!(!s.trace_curves()[0].visible);
    // saved and read back
    let saved = s.traces().to_vec();
    let mut again = Session::new(SR);
    again.load_traces(saved);
    assert_eq!(again.trace_curves().len(), 3);
}

#[test]
fn the_impulse_response_peaks_at_the_true_delay() {
    let (mut s, mut r) = (Session::new(SR), room());
    assert!(s.impulse().is_none());
    run(&mut s, &mut r, 3.0);
    // before the delay is found the peak already shows where the sound arrives
    let raw = s.impulse().unwrap();
    assert!((raw.peak_ms - 20.0).abs() < 0.2, "{}", raw.peak_ms);
    s.find_delay().unwrap();
    let ir = s.impulse().unwrap();
    assert!((ir.peak_ms - 20.0).abs() < 0.2 && (ir.delay_ms - 20.0).abs() < 0.01);
    assert!((ir.start_ms - 0.0).abs() < 0.01, "{}", ir.start_ms);
    let at_peak = ((ir.peak_ms - ir.start_ms) / ir.step_ms) as usize;
    assert!(
        ir.values[at_peak.saturating_sub(1)..=at_peak + 1]
            .iter()
            .any(|v| v.abs() > 0.99)
    );
    assert!(ir.values.len() <= 700);
}

#[test]
fn delay_tracking_follows_a_moved_microphone_without_twitching() {
    let (mut s, mut r) = (Session::new(SR), room());
    run(&mut s, &mut r, 3.0);
    s.find_delay().unwrap();
    assert!(!s.track_delay() && !s.track_delay(), "nothing moved");
    let mut further = SimulatedRoom::new(SR, vec![], 1440, -20.0, 0.0);
    run(&mut s, &mut further, 3.0);
    assert!(!s.track_delay(), "one reading is not enough");
    run(&mut s, &mut further, 1.0);
    assert!(s.track_delay());
    assert!((s.delay_ms() - 30.0).abs() < 0.1, "{}", s.delay_ms());
}

fn tone(session: &mut Session, amplitude: f32) {
    let x: Vec<f32> = (0..(3.0 * SR) as usize)
        .map(|i| amplitude * (std::f32::consts::TAU * 1000.0 * i as f32 / SR).sin())
        .collect();
    session.listen(&x);
}

#[test]
fn a_calibrator_turns_levels_into_db_spl() {
    let mut s = Session::new(SR);
    assert!(s.sound().is_none());
    assert!(s.calibrate_spl(94.0).is_err(), "nothing heard yet");
    tone(&mut s, 0.1);
    assert!(!s.sound().unwrap().calibrated);
    let offset = s.calibrate_spl(94.0).unwrap();
    assert!((offset - 117.0).abs() < 0.2, "{offset}");
    let sound = s.sound().unwrap();
    assert!(sound.calibrated && (sound.a.slow - 94.0).abs() < 0.2);
    let band = sound.bands.iter().find(|b| b.0 == 1000.0).unwrap();
    assert!((band.1 - 94.0).abs() < 0.3, "{}", band.1);
    // listening alone does not feed the transfer function
    assert!(s.snapshot().is_none());
}

#[test]
fn calibration_is_refused_on_silence_or_saturation() {
    let mut s = Session::new(SR);
    tone(&mut s, 0.00001);
    assert!(s.calibrate_spl(94.0).is_err());
    let mut s = Session::new(SR);
    tone(&mut s, 1.0);
    assert!(s.calibrate_spl(94.0).unwrap_err().contains("sature"));
}

#[test]
fn a_tolerance_standard_levels_on_the_mean_of_200_hz_to_4_khz_and_gives_its_limits() {
    let mut s = Session::new(SR);
    let bump = Band {
        freq: 1_000.0,
        gain_db: 9.0,
        q: 0.7,
    };
    let mut r = SimulatedRoom::new(SR, vec![bump], 0, -20.0, 0.0);
    run(&mut s, &mut r, 8.0);
    s.set_target(TargetCurve::standard("ebu-3276").unwrap());
    let snap = s.snapshot().unwrap();
    let mid: Vec<f32> = (0..snap.freqs.len())
        .filter(|&i| (200.0..=4_000.0).contains(&snap.freqs[i]))
        .map(|i| snap.measured_db[i])
        .collect();
    let mean = mid.iter().sum::<f32>() / mid.len() as f32;
    assert!(mean.abs() < 0.2, "mean {mean}");
    let i = snap.freqs.iter().position(|f| *f >= 4_000.0).unwrap();
    assert!((snap.upper_db[i].unwrap() - 3.0).abs() < 0.05);
    assert!((snap.lower_db[i].unwrap() + 4.0).abs() < 0.05);
    assert_eq!(snap.upper_db[0], None);

    s.set_target(TargetCurve::Flat);
    assert!(s.snapshot().unwrap().upper_db.is_empty());
}
