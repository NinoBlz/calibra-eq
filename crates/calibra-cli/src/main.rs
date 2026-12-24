//! Command line front end, for tests and troubleshooting.
use anyhow::{Context, Result, bail};
use calibra_audio::{AudioRun, AudioSettings, list_devices};
use calibra_core::signal::PinkNoise;
use calibra_engine::{Session, SimulatedRoom};
use calibra_solver::EqCaps;
use std::time::{Duration, Instant};

const USAGE: &str = "usage:
  calibra devices
  calibra simulate
  calibra measure --in NOM --out NOM [--mic 1] [--ref 2|interne] [--sortie 1] [--niveau -30] [--duree 15]";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let option = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let channel = |name: &str, default: usize| -> Result<usize> {
        let n: usize = option(name)
            .map_or(Ok(default), |v| v.parse())
            .context("canal invalide")?;
        n.checked_sub(1).context("les canaux commencent à 1")
    };
    match args.first().map(String::as_str) {
        Some("devices") => {
            for d in list_devices()? {
                println!("{:<40} {} entrées, {} sorties", d.name, d.inputs, d.outputs);
            }
        }
        Some("simulate") => {
            let rate = 48_000.0;
            let (mut session, mut room, mut noise) = (
                Session::new(rate),
                SimulatedRoom::demo(rate),
                PinkNoise::new(1),
            );
            let mut run = |session: &mut Session, seconds: usize| {
                for _ in 0..seconds * 100 {
                    let r: Vec<f32> = (0..480).map(|_| 0.1 * noise.next_sample()).collect();
                    let m: Vec<f32> = r.iter().map(|s| room.process(*s)).collect();
                    session.push(&r, &m);
                }
            };
            run(&mut session, 3);
            session.find_delay();
            run(&mut session, 10);
            report(&session)?;
        }
        Some("measure") => {
            let settings = AudioSettings {
                input_device: option("--in").context(USAGE)?,
                output_device: option("--out").context(USAGE)?,
                mic_channel: channel("--mic", 1)?,
                reference_channel: match option("--ref").as_deref() {
                    None | Some("interne") => None,
                    Some(_) => Some(channel("--ref", 2)?),
                },
                output_channel: channel("--sortie", 1)?,
                level_db: option("--niveau").map_or(Ok(-30.0), |v| v.parse())?,
            };
            let seconds: u64 = option("--duree").map_or(Ok(15), |v| v.parse())?;
            let mut audio = AudioRun::start(&settings)?;
            let mut session = Session::new(audio.sample_rate as f32);
            let start = Instant::now();
            let mut delay_found = false;
            let (mut r, mut m) = (Vec::new(), Vec::new());
            while start.elapsed() < Duration::from_secs(seconds) {
                std::thread::sleep(Duration::from_millis(20));
                if audio.failed() {
                    bail!("la carte son a signalé une erreur");
                }
                audio.read(&mut r, &mut m);
                session.push(&r, &m);
                r.clear();
                m.clear();
                if !delay_found && start.elapsed() > Duration::from_secs(4) {
                    delay_found = session.find_delay().is_some();
                    if !delay_found {
                        bail!("délai introuvable : vérifiez le micro, le niveau et le routage");
                    }
                }
            }
            drop(audio);
            report(&session)?;
        }
        _ => println!("{USAGE}"),
    }
    Ok(())
}

fn report(session: &Session) -> Result<()> {
    let snap = session.snapshot().context("mesure trop courte")?;
    println!(
        "délai : {:.2} ms\n\n  Fréquence   Mesure    Cible  Cohérence",
        session.delay_ms()
    );
    for i in (0..snap.freqs.len()).step_by(16) {
        println!(
            "{:>8.0} Hz {:>+7.1} {:>+7.1} dB {:>6.2}",
            snap.freqs[i], snap.measured_db[i], snap.target_db[i], snap.coherence[i]
        );
    }
    println!("\nRéglages proposés (filtres en cloche) :");
    for b in session
        .propose(&EqCaps::wing())
        .context("mesure trop courte")?
        .bands
    {
        println!("{:>8.0} Hz  {:>+5.1} dB  Q {:.2}", b.freq, b.gain_db, b.q);
    }
    Ok(())
}
