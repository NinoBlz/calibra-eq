use calibra_core::signal::PinkNoise;
use calibra_device::{DelayUnit, DspDevice, EqState, OutputDelay, OutputInfo};
use calibra_engine::{
    Progress, Sequence, SequenceOptions, Session, SimulatedDevice, SimulatedStage, Speaker,
};
use calibra_solver::{Band, EqCaps};

const SR: f32 = 48_000.0;

/// Three loudspeakers at 20, 8 and 14 ms; the last one is wired backwards.
struct Rig {
    desk: SimulatedDevice,
    stage: SimulatedStage,
    noise: PinkNoise,
    session: Session,
    /// Treble noise added to the microphone, as a passing disturbance would.
    hiss: f32,
}

impl Rig {
    fn new() -> Self {
        let mut desk = SimulatedDevice::new();
        for o in ["main1", "mtx1", "mtx2"] {
            desk.write_mute(o, false).unwrap();
        }
        let band = |freq, gain_db, q| Band { freq, gain_db, q };
        let stage = SimulatedStage::new(
            desk.clone(),
            vec![
                Speaker::new("main1", SR, 20.0, vec![band(250.0, 7.0, 1.4)], false),
                Speaker::new("mtx1", SR, 8.0, vec![band(900.0, 6.0, 1.5)], false),
                Speaker::new("mtx2", SR, 14.0, vec![band(2500.0, 5.0, 2.0)], true),
            ],
        );
        Self {
            desk,
            stage,
            noise: PinkNoise::new(5),
            session: Session::new(SR),
            hiss: 0.0,
        }
    }

    fn play(&mut self) {
        for _ in 0..(3.0 * SR / 480.0) as usize {
            self.stage.update();
            let r: Vec<f32> = (0..480).map(|_| 0.2 * self.noise.next_sample()).collect();
            let mut m: Vec<f32> = r.iter().map(|s| self.stage.process(*s)).collect();
            if self.hiss > 0.0 {
                let mut other = PinkNoise::new(99);
                let mut last = 0.0;
                for v in &mut m {
                    let n = other.next_sample();
                    *v += self.hiss * (n - last);
                    last = n;
                }
            }
            self.session.push(&r, &m);
        }
    }

    fn start(&mut self, name: &str, options: SequenceOptions) -> anyhow::Result<Sequence> {
        let outputs: Vec<OutputInfo> = self.desk.outputs().unwrap();
        let journal =
            std::env::temp_dir().join(format!("calibra-seq-{name}-{}.json", std::process::id()));
        Sequence::start(
            Box::new(self.desk.clone()),
            outputs,
            options,
            journal,
            &mut self.session,
        )
    }

    fn run(&mut self, sequence: &mut Sequence) -> anyhow::Result<usize> {
        let mut moves = 0;
        for _ in 0..80 {
            self.play();
            match sequence.advance(&mut self.session)? {
                Progress::Wait => {}
                Progress::MoveMic(_) => {
                    moves += 1;
                    sequence.mic_moved(&mut self.session)?;
                }
                Progress::Done => return Ok(moves),
            }
        }
        panic!("the sequence never ends: {:?}", sequence.log());
    }

    fn state(&mut self, output: &str) -> (usize, f32, bool, bool) {
        let d = &mut self.desk;
        (
            d.read_eq(output).unwrap().bands.len(),
            d.read_delay(output).unwrap().unwrap().ms(),
            d.read_polarity(output).unwrap().unwrap(),
            d.read_mute(output).unwrap().unwrap(),
        )
    }
}

const ALL: SequenceOptions = SequenceOptions {
    eq: true,
    delay: true,
    polarity: true,
    positions: 1,
};

#[test]
fn equalizes_aligns_and_flips_the_backwards_speaker_then_puts_it_all_back() {
    let mut rig = Rig::new();
    let mut s = rig.start("all", ALL).unwrap();
    rig.run(&mut s).unwrap();
    let log = s.log().join("\n");
    for (output, delay, inverted) in [
        ("main1", 0.0, false),
        ("mtx1", 12.0, false),
        ("mtx2", 6.0, true),
    ] {
        let (bands, ms, inv, muted) = rig.state(output);
        assert!(bands > 0, "{output} got no equalizer\n{log}");
        assert!((ms - delay).abs() < 0.3, "{output}: {ms} ms\n{log}");
        assert_eq!(inv, inverted, "{output}\n{log}");
        assert!(!muted, "{output} left muted");
    }
    s.revert().unwrap();
    for output in ["main1", "mtx1", "mtx2"] {
        assert_eq!(rig.state(output), (0, 0.0, false, false));
    }
}

#[test]
fn asks_for_the_microphone_to_be_moved_between_positions() {
    let mut rig = Rig::new();
    let mut s = rig
        .start(
            "pos",
            SequenceOptions {
                positions: 3,
                polarity: false,
                ..ALL
            },
        )
        .unwrap();
    assert_eq!(rig.run(&mut s).unwrap(), 2);
}

#[test]
fn a_silent_speaker_stops_everything_and_restores_the_console() {
    let mut rig = Rig::new();
    let original = OutputDelay {
        on: true,
        unit: DelayUnit::Meters,
        value: 3.43,
    };
    rig.desk.write_delay("main1", &original).unwrap();
    // nothing is plugged into the last output
    rig.stage = SimulatedStage::new(
        rig.desk.clone(),
        vec![
            Speaker::new("main1", SR, 20.0, vec![], false),
            Speaker::new("mtx1", SR, 8.0, vec![], false),
        ],
    );
    let mut s = rig.start("silent", ALL).unwrap();
    let error = rig.run(&mut s).unwrap_err().to_string();
    assert!(error.contains("Matrice 2"), "{error}");
    assert_eq!(rig.desk.read_delay("main1").unwrap(), Some(original));
    for output in ["main1", "mtx1", "mtx2"] {
        let (bands, _, inverted, muted) = rig.state(output);
        assert_eq!((bands, inverted, muted), (0, false, false), "{output}");
    }
}

#[test]
fn will_not_unmute_an_output_the_user_has_muted() {
    let mut rig = Rig::new();
    rig.desk.write_mute("mtx1", true).unwrap();
    let error = rig.start("muted", ALL).err().unwrap().to_string();
    assert!(error.contains("coupée"), "{error}");
    assert!(rig.state("mtx1").3 && !rig.state("main1").3);
}

#[test]
fn a_check_that_lost_coherence_takes_the_equalizer_back() {
    let mut rig = Rig::new();
    let mut sequence = rig.start("hiss", ALL).unwrap();
    for _ in 0..80 {
        rig.hiss = if sequence.label().contains("contrôle de l'EQ de Main 1") {
            0.3
        } else {
            0.0
        };
        rig.play();
        if sequence.advance(&mut rig.session).unwrap() == Progress::Done {
            break;
        }
    }
    let log = sequence.log().join("\n");
    assert!(
        log.contains("Main 1 · salle virtuelle : EQ retiré"),
        "{log}"
    );
    assert_eq!(rig.state("main1").0, 0);
}

/// Does only half of the equalization it is asked for.
struct Half(SimulatedDevice);

impl DspDevice for Half {
    fn name(&self) -> String {
        "moitié".into()
    }
    fn outputs(&mut self) -> anyhow::Result<Vec<OutputInfo>> {
        self.0.outputs()
    }
    fn caps(&self) -> EqCaps {
        self.0.caps()
    }
    fn read_eq(&mut self, o: &str) -> anyhow::Result<EqState> {
        self.0.read_eq(o)
    }
    fn write_bands(&mut self, o: &str, bands: &[Band]) -> anyhow::Result<()> {
        let weak: Vec<Band> = bands
            .iter()
            .map(|b| Band {
                gain_db: b.gain_db / 2.0,
                ..*b
            })
            .collect();
        self.0.write_bands(o, &weak)
    }
    fn delay_range_ms(&self) -> (f32, f32) {
        self.0.delay_range_ms()
    }
    fn read_delay(&mut self, o: &str) -> anyhow::Result<Option<OutputDelay>> {
        self.0.read_delay(o)
    }
    fn write_delay(&mut self, o: &str, d: &OutputDelay) -> anyhow::Result<()> {
        self.0.write_delay(o, d)
    }
    fn read_mute(&mut self, o: &str) -> anyhow::Result<Option<bool>> {
        self.0.read_mute(o)
    }
    fn write_mute(&mut self, o: &str, on: bool) -> anyhow::Result<()> {
        self.0.write_mute(o, on)
    }
    fn read_polarity(&mut self, o: &str) -> anyhow::Result<Option<bool>> {
        self.0.read_polarity(o)
    }
    fn write_polarity(&mut self, o: &str, on: bool) -> anyhow::Result<()> {
        self.0.write_polarity(o, on)
    }
}

#[test]
fn each_speaker_gets_further_passes_while_they_help() {
    let mut rig = Rig::new();
    let outputs = rig.desk.outputs().unwrap();
    let journal =
        std::env::temp_dir().join(format!("calibra-seq-half-{}.json", std::process::id()));
    let mut sequence = Sequence::start(
        Box::new(Half(rig.desk.clone())),
        outputs,
        ALL,
        journal,
        &mut rig.session,
    )
    .unwrap();
    rig.run(&mut sequence).unwrap();
    let log = sequence.log().join("\n");
    assert!(
        log.lines()
            .any(|l| l.starts_with("Main 1") && (l.contains("2 passe") || l.contains("3 passe"))),
        "{log}"
    );
}
