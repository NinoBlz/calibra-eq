//! The microphone and the console run on separate clocks.
use calibra_core::signal::PinkNoise;
use calibra_engine::{Session, SimulatedRoom};

const SR: f32 = 48_000.0;

/// Band limited resampling: what a clock `ppm` away records.
fn drift(signal: &[f32], ppm: f64) -> Vec<f32> {
    let step = 1.0 + ppm * 1e-6;
    (0..signal.len())
        .map(|i| {
            let t = i as f64 * step;
            let n = t.floor() as isize;
            (-16..=16)
                .map(|k| {
                    let j = n + k;
                    let d = t - j as f64;
                    if j < 0 || j as usize >= signal.len() || d.abs() >= 16.0 {
                        return 0.0;
                    }
                    let x = std::f64::consts::PI * d;
                    let sinc = if d.abs() < 1e-9 { 1.0 } else { x.sin() / x };
                    signal[j as usize] as f64 * sinc * (0.5 + 0.5 * (x / 16.0).cos())
                })
                .sum::<f64>() as f32
        })
        .collect()
}

/// Twenty seconds as the application runs them: delay searched after three.
fn measure(ppm: f64) -> (Session, Vec<f32>) {
    let mut noise = PinkNoise::new(3);
    let mut room = SimulatedRoom::new(SR, Vec::new(), 960, -12.0, 0.0);
    let reference: Vec<f32> = (0..20 * SR as usize)
        .map(|_| 0.2 * noise.next_sample())
        .collect();
    let clean: Vec<f32> = reference.iter().map(|s| room.process(*s)).collect();
    let mic = if ppm == 0.0 { clean } else { drift(&clean, ppm) };
    let mut session = Session::new(SR);
    let mut arrivals = Vec::new();
    for (i, (r, m)) in reference.chunks(480).zip(mic.chunks(480)).enumerate() {
        session.push(r, m);
        let t = (i + 1) * 480;
        if t == 3 * SR as usize || t == 15 * SR as usize {
            session.find_delay().expect("delay found");
            arrivals.push(session.arrival_ms());
        }
    }
    (session, arrivals)
}

fn worst_error_db(session: &Session) -> f32 {
    let r = session.live().unwrap();
    r.freqs
        .iter()
        .zip(&r.magnitude_db)
        .filter(|(f, _)| (60.0..=12_000.0).contains(*f))
        .map(|(_, m)| (m - -12.0).abs())
        .fold(0.0, f32::max)
}

#[test]
fn a_drifting_clock_does_not_spoil_the_measurement() {
    for ppm in [10.0, 40.0, -100.0] {
        let (session, _) = measure(ppm);
        let worst = worst_error_db(&session);
        assert!(worst < 0.5, "{ppm} ppm: {worst} dB away");
        let found = session.clock_drift_ppm();
        assert!((found.abs() - ppm.abs() as f32).abs() < 1.0, "{ppm} ppm read as {found}");
    }
}

#[test]
fn arrivals_taken_at_different_times_stay_comparable() {
    let (_, arrivals) = measure(40.0);
    // uncorrected, 12 s at 40 ppm would move the arrival by 0.48 ms
    assert!((arrivals[0] - arrivals[1]).abs() < 0.08, "{arrivals:?}");
}

#[test]
fn a_shared_clock_reads_as_no_drift() {
    let (session, _) = measure(0.0);
    assert_eq!(session.clock_drift_ppm(), 0.0);
    assert_eq!(session.delay_ms(), 20.0);
}
