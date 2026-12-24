use anyhow::{Result, bail};
use calibra_core::signal::PinkNoise;
use calibra_device::{DspDevice, EqState, OutputInfo};
use calibra_engine::{AutoTune, Correction, Session, SimulatedDevice, SimulatedRoom, Step};
use calibra_solver::{Band, EqCaps, response_db};
use std::path::PathBuf;

const SR: f32 = 48_000.0;

struct Rig {
    session: Session,
    room: SimulatedRoom,
    noise: PinkNoise,
    desk: SimulatedDevice,
}

impl Rig {
    fn new() -> Self {
        let desk = SimulatedDevice::new();
        let mut rig = Rig {
            session: Session::new(SR),
            room: SimulatedRoom::demo(SR),
            noise: PinkNoise::new(3),
            desk,
        };
        rig.listen(3.0);
        rig.session.find_delay().unwrap();
        rig.listen(8.0);
        rig
    }

    fn listen(&mut self, seconds: f32) {
        self.room.set_eq(self.desk.bands());
        for _ in 0..(seconds * SR / 480.0) as usize {
            let r: Vec<f32> = (0..480).map(|_| 0.2 * self.noise.next_sample()).collect();
            let m: Vec<f32> = r.iter().map(|s| self.room.process(*s)).collect();
            self.session.push(&r, &m);
        }
    }

    fn correction(&mut self) -> Correction {
        Correction::open(
            Box::new(self.desk.clone()),
            "main1",
            &mut self.session,
            journal(),
        )
        .unwrap()
    }
}

fn journal() -> PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("calibra-test-{}-{n}.json", std::process::id()))
}

fn gain_at(bands: &[Band], f: f32) -> f32 {
    response_db(bands, f, SR)
}

#[test]
fn applying_reduces_the_error_and_proposing_again_is_stable() {
    let mut rig = Rig::new();
    let mut c = rig.correction();
    let before = rig.session.error_db().unwrap();
    let first = rig.session.propose(&EqCaps::wing()).unwrap().bands;
    c.apply(&mut rig.session, &first).unwrap();
    assert!(
        rig.session.snapshot().is_none(),
        "the old average must be thrown away"
    );
    rig.listen(8.0);
    let after = rig.session.error_db().unwrap();
    assert!(after < 0.75 * before, "{before} -> {after}");
    // the EQ now in the console is taken into account: no piling up
    let second = rig.session.propose(&EqCaps::wing()).unwrap().bands;
    for f in [72.0, 240.0, 1000.0, 3200.0] {
        assert!(
            (gain_at(&second, f) - gain_at(&first, f)).abs() < 1.0,
            "{f} Hz {first:?} {second:?}"
        );
    }
}

#[test]
fn restore_puts_back_what_was_there_and_the_backup_is_on_disk() {
    let mut rig = Rig::new();
    let original = vec![Band {
        freq: 500.0,
        gain_db: -2.0,
        q: 1.0,
    }];
    rig.desk.write_bands("main1", &original).unwrap();
    rig.listen(8.0);
    let file = journal();
    let mut c = Correction::open(
        Box::new(rig.desk.clone()),
        "main1",
        &mut rig.session,
        file.clone(),
    )
    .unwrap();
    assert!(!c.can_restore());
    c.apply(
        &mut rig.session,
        &[Band {
            freq: 80.0,
            gain_db: -6.0,
            q: 3.0,
        }],
    )
    .unwrap();
    assert!(std::fs::read_to_string(&file).unwrap().contains("500"));
    rig.listen(8.0);
    c.apply(
        &mut rig.session,
        &[Band {
            freq: 90.0,
            gain_db: -3.0,
            q: 3.0,
        }],
    )
    .unwrap();
    c.restore(&mut rig.session).unwrap();
    assert!((gain_at(&rig.desk.bands(), 500.0) + 2.0).abs() < 0.01);
    assert!(gain_at(&rig.desk.bands(), 80.0).abs() < 0.1);
}

#[test]
fn refuses_to_apply_if_the_console_was_changed_behind_our_back() {
    let mut rig = Rig::new();
    let mut c = rig.correction();
    rig.desk
        .write_bands(
            "main1",
            &[Band {
                freq: 1000.0,
                gain_db: -6.0,
                q: 1.0,
            }],
        )
        .unwrap();
    let error = c
        .apply(
            &mut rig.session,
            &[Band {
                freq: 80.0,
                gain_db: -6.0,
                q: 3.0,
            }],
        )
        .unwrap_err();
    assert!(error.to_string().contains("changé"), "{error}");
    assert!((gain_at(&rig.desk.bands(), 1000.0) + 6.0).abs() < 0.01);
}

#[test]
fn refuses_to_boost_past_the_safety_limit() {
    let mut rig = Rig::new();
    let mut c = rig.correction();
    let loud = Band {
        freq: 100.0,
        gain_db: 2.5,
        q: 1.0,
    };
    assert!(c.apply(&mut rig.session, &[loud, loud]).is_err());
    assert!(rig.desk.bands().is_empty());
}

/// Accepts the first band only, then fails, like a link that drops mid-write.
struct Flaky(SimulatedDevice, bool);

impl DspDevice for Flaky {
    fn name(&self) -> String {
        "flaky".into()
    }
    fn outputs(&mut self) -> Result<Vec<OutputInfo>> {
        self.0.outputs()
    }
    fn caps(&self) -> EqCaps {
        self.0.caps()
    }
    fn read_eq(&mut self, o: &str) -> Result<EqState> {
        self.0.read_eq(o)
    }
    fn write_bands(&mut self, o: &str, bands: &[Band]) -> Result<()> {
        if !self.1 {
            self.1 = true;
            self.0.write_bands(o, &bands[..1])?;
            bail!("liaison coupée");
        }
        self.0.write_bands(o, bands)
    }
}

#[test]
fn a_failed_write_is_rolled_back() {
    let mut rig = Rig::new();
    let mut c = Correction::open(
        Box::new(Flaky(rig.desk.clone(), false)),
        "main1",
        &mut rig.session,
        journal(),
    )
    .unwrap();
    let bands = [
        Band {
            freq: 80.0,
            gain_db: -6.0,
            q: 3.0,
        },
        Band {
            freq: 3000.0,
            gain_db: -3.0,
            q: 2.0,
        },
    ];
    assert!(c.apply(&mut rig.session, &bands).is_err());
    assert!(gain_at(&rig.desk.bands(), 80.0).abs() < 0.01);
}

#[test]
fn automatic_tuning_stops_by_itself_after_a_few_rounds() {
    let mut rig = Rig::new();
    let mut c = rig.correction();
    let before = rig.session.error_db().unwrap();
    let mut auto = AutoTune::new();
    let mut applied = 0;
    while let Step::Applied = auto.step(&mut rig.session, &mut c).unwrap() {
        applied += 1;
        rig.listen(8.0);
    }
    assert!((1..=3).contains(&applied), "{applied}");
    assert!(rig.session.error_db().unwrap() < 0.75 * before);
}

#[test]
fn automatic_tuning_refuses_an_unreliable_measurement() {
    let mut rig = Rig::new();
    // loud crowd noise, unrelated to the test signal
    rig.room = SimulatedRoom::new(SR, vec![], 0, -40.0, 0.5);
    rig.session.reset_average();
    rig.listen(8.0);
    let mut c = rig.correction();
    assert!(
        matches!(AutoTune::new().step(&mut rig.session, &mut c).unwrap(), Step::Done(m) if m.contains("fiable"))
    );
    assert!(rig.desk.bands().is_empty());
}

/// Stores what it is given the way a coarse console would, with `slots` bands.
struct Coarse {
    bands: Vec<Band>,
    slots: usize,
}

impl DspDevice for Coarse {
    fn name(&self) -> String {
        "grossière".into()
    }
    fn outputs(&mut self) -> Result<Vec<OutputInfo>> {
        Ok(Vec::new())
    }
    fn caps(&self) -> EqCaps {
        EqCaps::wing()
    }
    fn read_eq(&mut self, _: &str) -> Result<EqState> {
        Ok(EqState {
            bands: self.bands.clone(),
            slots: self.slots,
            blocker: None,
        })
    }
    fn write_bands(&mut self, _: &str, bands: &[Band]) -> Result<()> {
        self.bands = bands
            .iter()
            .map(|b| Band {
                freq: b.freq * 1.03,
                ..*b
            })
            .collect();
        Ok(())
    }
}

#[test]
fn a_console_that_rounds_values_is_not_mistaken_for_an_external_change() {
    let mut rig = Rig::new();
    let device = Box::new(Coarse {
        bands: Vec::new(),
        slots: 6,
    });
    let mut c = Correction::open(device, "x", &mut rig.session, journal()).unwrap();
    let narrow = [Band {
        freq: 120.0,
        gain_db: -12.0,
        q: 8.0,
    }];
    c.apply(&mut rig.session, &narrow).unwrap();
    c.apply(&mut rig.session, &narrow).unwrap();
}

#[test]
fn only_the_writable_bands_are_offered_to_the_solver() {
    let mut rig = Rig::new();
    let device = Box::new(Coarse {
        bands: Vec::new(),
        slots: 4,
    });
    let c = Correction::open(device, "x", &mut rig.session, journal()).unwrap();
    assert_eq!(c.caps().max_bands, 4);
}

/// A console that only does half of what it is asked: one pass is not enough.
struct Half(SimulatedDevice);

impl DspDevice for Half {
    fn name(&self) -> String {
        "moitié".into()
    }
    fn outputs(&mut self) -> Result<Vec<OutputInfo>> {
        self.0.outputs()
    }
    fn caps(&self) -> EqCaps {
        self.0.caps()
    }
    fn read_eq(&mut self, o: &str) -> Result<EqState> {
        self.0.read_eq(o)
    }
    fn write_bands(&mut self, o: &str, bands: &[Band]) -> Result<()> {
        let weak: Vec<Band> = bands
            .iter()
            .map(|b| Band {
                gain_db: b.gain_db / 2.0,
                ..*b
            })
            .collect();
        self.0.write_bands(o, &weak)
    }
}

#[test]
fn automatic_tuning_goes_on_until_the_measurement_confirms() {
    let mut rig = Rig::new();
    let mut c = Correction::open(
        Box::new(Half(rig.desk.clone())),
        "main1",
        &mut rig.session,
        journal(),
    )
    .unwrap();
    let mut auto = AutoTune::new();
    let mut errors = vec![rig.session.error_db().unwrap()];
    while let Step::Applied = auto.step(&mut rig.session, &mut c).unwrap() {
        rig.listen(8.0);
        errors.push(rig.session.error_db().unwrap());
    }
    assert!((3..=4).contains(&errors.len()), "{errors:?}");
    assert!(errors.last().unwrap() < &errors[1], "{errors:?}");
}

#[test]
fn a_measurement_that_turns_unreliable_after_a_write_takes_the_write_back() {
    let mut rig = Rig::new();
    let mut c = rig.correction();
    let mut auto = AutoTune::new();
    assert!(matches!(
        auto.step(&mut rig.session, &mut c).unwrap(),
        Step::Applied
    ));
    rig.room = SimulatedRoom::new(SR, vec![], 0, -40.0, 0.5);
    rig.session.reset_average();
    rig.listen(8.0);
    let step = auto.step(&mut rig.session, &mut c).unwrap();
    assert!(
        matches!(&step, Step::Done(m) if m.contains("remis")),
        "{step:?}"
    );
    assert!(rig.desk.bands().is_empty());
}

#[test]
fn interrupting_takes_back_the_pass_that_was_not_checked() {
    let mut rig = Rig::new();
    let mut c = rig.correction();
    let mut auto = AutoTune::new();
    auto.step(&mut rig.session, &mut c).unwrap();
    assert!(!rig.desk.bands().is_empty());
    assert!(auto.abandon(&mut rig.session, &mut c).unwrap());
    assert!(rig.desk.bands().is_empty());
    assert!(!auto.abandon(&mut rig.session, &mut c).unwrap());
}

#[test]
fn automatic_tuning_leaves_a_good_enough_output_alone() {
    let mut rig = Rig::new();
    rig.room = SimulatedRoom::new(
        SR,
        vec![Band {
            freq: 1000.0,
            gain_db: 1.0,
            q: 2.0,
        }],
        0,
        -20.0,
        0.0,
    );
    rig.session
        .set_target(calibra_core::target::TargetCurve::Flat);
    rig.session.reset_average();
    rig.listen(3.0);
    rig.session.find_delay().unwrap();
    rig.listen(8.0);
    let mut c = rig.correction();
    let step = AutoTune::new().step(&mut rig.session, &mut c).unwrap();
    assert!(
        matches!(&step, Step::Done(m) if m.contains("proche")),
        "{step:?}"
    );
    assert!(rig.desk.bands().is_empty());
}
