use calibra_core::signal::PinkNoise;
use calibra_device::{DelayUnit, DspDevice, OutputDelay};
use calibra_engine::{Aligner, Session, SimulatedDevice, SimulatedRoom};

const SR: f32 = 48_000.0;

/// Plays through a speaker `distance_ms` away, behind the console's delay.
fn hear(session: &mut Session, distance_ms: f32, desk: &SimulatedDevice) {
    let samples = ((distance_ms + desk.delay_ms()) / 1000.0 * SR) as usize;
    let mut room = SimulatedRoom::new(SR, vec![], samples, -20.0, 0.0);
    let mut noise = PinkNoise::new(5);
    session.reset_average();
    for _ in 0..(3.0 * SR / 480.0) as usize {
        let r: Vec<f32> = (0..480).map(|_| 0.2 * noise.next_sample()).collect();
        let m: Vec<f32> = r.iter().map(|s| room.process(*s)).collect();
        session.push(&r, &m);
    }
}

fn journal(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("calibra-align-{name}-{}.json", std::process::id()))
}

#[test]
fn delays_the_near_speaker_until_both_arrive_together_then_puts_it_back() {
    let (mut session, desk) = (Session::new(SR), SimulatedDevice::new());
    let mut a = Aligner::open(Box::new(desk.clone()), "main1", journal("ok")).unwrap();
    assert!(a.proposal().is_none() && a.apply(&mut session).is_err());
    hear(&mut session, 30.0, &SimulatedDevice::new());
    a.measure_reference(&mut session).unwrap();
    assert!(
        a.proposal().is_none(),
        "the other speaker is not measured yet"
    );
    hear(&mut session, 10.0, &desk);
    a.measure_target(&mut session).unwrap();
    let new_ms = a.proposal().unwrap().unwrap();
    assert!((new_ms - 20.0).abs() < 0.1, "{new_ms}");
    a.apply(&mut session).unwrap();
    assert!((desk.delay_ms() - 20.0).abs() < 0.1 && a.can_restore());
    assert!(a.proposal().is_none(), "a measurement is used once");
    // checking again finds nothing left to add
    hear(&mut session, 10.0, &desk);
    a.measure_target(&mut session).unwrap();
    assert!((a.proposal().unwrap().unwrap() - 20.0).abs() < 0.1);
    a.restore().unwrap();
    assert_eq!(desk.delay_ms(), 0.0);
}

#[test]
fn a_speaker_that_is_already_later_is_not_given_a_negative_delay() {
    let (mut session, desk) = (Session::new(SR), SimulatedDevice::new());
    let mut a = Aligner::open(Box::new(desk.clone()), "main1", journal("late")).unwrap();
    hear(&mut session, 10.0, &SimulatedDevice::new());
    a.measure_reference(&mut session).unwrap();
    hear(&mut session, 30.0, &desk);
    a.measure_target(&mut session).unwrap();
    assert!(a.proposal().unwrap().unwrap_err().contains("l'autre"));
    assert!(a.apply(&mut session).is_err());
}

#[test]
fn a_delay_set_in_meters_is_counted_and_restored_as_it_was() {
    let (mut session, desk) = (Session::new(SR), SimulatedDevice::new());
    let original = OutputDelay {
        on: true,
        unit: DelayUnit::Meters,
        value: 3.43,
    };
    desk.clone().write_delay("main1", &original).unwrap();
    let mut a = Aligner::open(Box::new(desk.clone()), "main1", journal("m")).unwrap();
    assert!((a.current_ms() - 10.0).abs() < 0.01);
    hear(&mut session, 30.0, &SimulatedDevice::new());
    a.measure_reference(&mut session).unwrap();
    hear(&mut session, 15.0, &desk);
    a.measure_target(&mut session).unwrap();
    a.apply(&mut session).unwrap();
    assert!((desk.delay_ms() - 15.0).abs() < 0.1, "{}", desk.delay_ms());
    a.restore().unwrap();
    assert_eq!(desk.clone().read_delay("main1").unwrap(), Some(original));
}
