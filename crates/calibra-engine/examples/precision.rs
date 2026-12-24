//! Measures how far the application is from a known answer, in simulation.
//! Run with `cargo run --release -p calibra-engine --example precision`.
use calibra_core::signal::PinkNoise;
use calibra_core::smooth::{log_grid, smooth_db};
use calibra_engine::{Session, SimulatedRoom};
use calibra_solver::{Band, EqCaps, response_db};

const SR: f32 = 48_000.0;
const BLOCK: usize = 480;

fn system() -> Vec<Band> {
    let b = |freq, gain_db, q| Band { freq, gain_db, q };
    vec![b(90.0, 7.0, 2.0), b(420.0, -4.0, 1.0), b(2_500.0, 5.0, 2.5), b(7_000.0, -3.0, 1.5)]
}

/// Sparse reflections after the direct sound, different for each microphone spot.
#[derive(Clone)]
struct Reflections {
    taps: Vec<(usize, f32)>,
    past: Vec<f32>,
    at: usize,
}

impl Reflections {
    fn new(seed: u32, level: f32) -> Self {
        let mut s = seed;
        let mut rand = || {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            (s >> 8) as f32 / (1u32 << 24) as f32
        };
        let taps = (0..60)
            .map(|_| {
                let t = 0.003 + 0.25 * rand().powi(2);
                let sign = if rand() > 0.5 { 1.0 } else { -1.0 };
                ((t * SR) as usize, sign * level * (-t / 0.08).exp() * (0.3 + 0.7 * rand()))
            })
            .filter(|_| level > 0.0)
            .collect();
        Self { taps, past: vec![0.0; 16_384], at: 0 }
    }

    fn process(&mut self, x: f32) -> f32 {
        let n = self.past.len();
        self.past[self.at] = x;
        let y = x + self.taps.iter().map(|(d, g)| g * self.past[(self.at + n - d) % n]).sum::<f32>();
        self.at = (self.at + 1) % n;
        y
    }
}

/// The microphone's clock runs `ppm` away from the one playing the noise.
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
                    let sinc = if d.abs() < 1e-9 { 1.0 } else { (std::f64::consts::PI * d).sin() / (std::f64::consts::PI * d) };
                    signal[j as usize] as f64 * sinc * (0.5 + 0.5 * (std::f64::consts::PI * d / 16.0).cos())
                })
                .sum::<f64>() as f32
        })
        .collect()
}

struct Case {
    ambient: f32,
    reverb: f32,
    ppm: f64,
    spot: u32,
    seconds: f32,
}

const CLEAN: Case = Case { ambient: 0.0, reverb: 0.0, ppm: 0.0, spot: 7, seconds: 20.0 };

/// Plays noise through the virtual system into a fresh session.
fn measure(case: &Case, eq: &[Band]) -> Session {
    let mut noise = PinkNoise::new(3);
    let mut room = SimulatedRoom::new(SR, system(), 960, -12.0, 0.0);
    room.set_eq(eq.to_vec());
    let mut reflections = Reflections::new(case.spot, case.reverb);
    let mut hiss = PinkNoise::new(91);
    let n = (case.seconds * SR) as usize;
    let reference: Vec<f32> = (0..n).map(|_| 0.2 * noise.next_sample()).collect();
    let clean: Vec<f32> = reference.iter().map(|s| reflections.process(room.process(*s))).collect();
    let mut mic = if case.ppm == 0.0 { clean } else { drift(&clean, case.ppm) };
    mic.iter_mut().for_each(|m| *m += case.ambient * hiss.next_sample());
    let mut session = Session::new(SR);
    // as the application does: find the delay after 3 s, then check it every second
    let mut found = false;
    for (i, (r, m)) in reference.chunks(BLOCK).zip(mic.chunks(BLOCK)).enumerate() {
        session.push(r, m);
        let t = (i + 1) * BLOCK;
        if !found && t >= 3 * SR as usize {
            found = session.find_delay().is_some();
        } else if found && t.is_multiple_of(SR as usize) {
            session.track_delay();
        }
    }
    session
}

/// The true response of the virtual system, at the same spot.
fn truth(freqs: &[f32], case: &Case) -> Vec<f32> {
    let mut reflections = Reflections::new(case.spot, case.reverb);
    let impulse: Vec<f32> = (0..32_768).map(|i| reflections.process(if i == 0 { 1.0 } else { 0.0 })).collect();
    freqs
        .iter()
        .map(|f| {
            // average power over the 1/12 octave the screen shows
            let power: f32 = (-3..=3)
                .map(|k| {
                    let f = f * 2f32.powf(k as f32 / 84.0);
                    let w = std::f32::consts::TAU * f / SR;
                    let (re, im) = impulse
                        .iter()
                        .enumerate()
                        .filter(|(_, v)| **v != 0.0)
                        .fold((0.0, 0.0), |(a, b), (i, v)| (a + v * (w * i as f32).cos(), b - v * (w * i as f32).sin()));
                    re * re + im * im
                })
                .sum::<f32>()
                / 7.0;
            10.0 * power.log10() + response_db(&system(), *f, SR)
        })
        .collect()
}

/// RMS of the differences once their mean (the level) is removed.
fn rms(d: &[f32]) -> f32 {
    let mean = d.iter().sum::<f32>() / d.len() as f32;
    (d.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / d.len() as f32).sqrt()
}

fn main() {
    let grid = log_grid(60.0, 12_000.0, 48);
    println!("cas                        écart mesure  cohérence moyenne");
    for (name, case) in [
        ("calme", CLEAN),
        ("bruit ambiant", Case { ambient: 0.02, ..CLEAN }),
        ("réverbération", Case { reverb: 0.5, ..CLEAN }),
        ("horloges +10 ppm", Case { ppm: 10.0, ..CLEAN }),
        ("horloges +40 ppm", Case { ppm: 40.0, ..CLEAN }),
        ("horloges -100 ppm", Case { ppm: -100.0, ..CLEAN }),
        ("tout, +40 ppm", Case { ambient: 0.01, reverb: 0.5, ppm: 40.0, ..CLEAN }),
    ] {
        let mut session = measure(&case, &[]);
        session.set_smoothing(12);
        let Some(snap) = session.snapshot() else {
            println!("{name:<26} aucune mesure");
            continue;
        };
        let real = smooth_db(&truth(&snap.freqs, &case), 48, 12);
        let inside: Vec<usize> = (0..snap.freqs.len()).filter(|&i| snap.freqs[i] >= grid[0] && snap.freqs[i] <= 12_000.0).collect();
        let d: Vec<f32> = inside.iter().map(|&i| snap.measured_db[i] - real[i]).collect();
        let coherence = inside.iter().map(|&i| snap.coherence[i]).sum::<f32>() / inside.len() as f32;
        println!("{name:<26} {:>7.2} dB     {coherence:.2}", rms(&d));
    }

    println!("\nEQ calculé à un emplacement du micro, jugé à deux autres (100 Hz à 10 kHz)");
    for (name, reverb) in [("sans réverbération", 0.0), ("réverbération moyenne", 0.5), ("salle très réfléchissante", 0.9)] {
        let here = Case { reverb, ..CLEAN };
        let mut session = measure(&here, &[]);
        session.set_target(calibra_core::target::TargetCurve::Flat);
        let bands = session.propose(&EqCaps::wing()).map(|p| p.bands).unwrap_or_default();
        let score = |spot: u32, eq: &[Band]| {
            let case = Case { reverb, spot, ..CLEAN };
            let f = log_grid(100.0, 10_000.0, 48);
            let mut r = truth(&f, &case);
            r.iter_mut().zip(&f).for_each(|(v, f)| *v += response_db(eq, *f, SR));
            rms(&smooth_db(&r, 48, 6))
        };
        let elsewhere = |eq: &[Band]| (score(11, eq) + score(23, eq)) / 2.0;
        let cut = bands.iter().map(|b| b.gain_db).fold(0.0f32, f32::min);
        let q = bands.iter().map(|b| b.q).fold(0.0f32, f32::max);
        println!(
            "{name:<26} ici {:.2} -> {:.2} dB | ailleurs {:.2} -> {:.2} dB | coupe max {cut:.1} dB, Q max {q:.1}",
            score(7, &[]), score(7, &bands), elsewhere(&[]), elsewhere(&bands)
        );
    }
}
