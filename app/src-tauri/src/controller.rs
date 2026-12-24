//! Owns the measurement session and the thread that feeds it with audio.
use calibra_audio::{AudioRun, AudioSettings, level_to_gain};
use calibra_core::signal::PinkNoise;
use calibra_device::{DspDevice, OutputInfo};
use calibra_driver_wing::WingDevice;
use calibra_driver_x32::X32Device;
use calibra_engine::{
    Aligner, AutoTune, Correction, Levels, Progress, Proposal, Sequence, SequenceOptions, Session,
    SimulatedDevice, SimulatedStage, Snapshot, Sound, Step, TraceCurve,
};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const SIMULATION_RATE: u32 = 48_000;
/// The delay is searched automatically once this much audio has been captured.
const AUTO_DELAY_SECONDS: f32 = 3.0;
/// Audio needed after a write before the average can be trusted again.
const SETTLE_SECONDS: f32 = 9.0;
/// How often the delay is checked when tracking is on.
const TRACK_SECONDS: f32 = 2.0;
/// Audio captured between two moves of a sequence.
const STEP_SECONDS: f32 = 4.0;
/// Each step of a sequence fades its noise in from 20 dB below.
const FADE_SECONDS: f32 = 1.0;
const FADE_DB: f32 = 20.0;
const TRACES_FILE: &str = "courbes.json";
const SPL_FILE: &str = "calibration-spl.json";
/// Output level standing for silence.
const SILENT_DB: f32 = -200.0;
/// Which driver talks to the console.
#[derive(Clone, Copy, PartialEq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConsoleKind {
    /// The console that only exists in memory.
    Demo,
    Wing,
    X32,
}

/// Where the captured samples come from.
enum Source {
    Card(Box<AudioRun>),
    Demo {
        stage: Box<SimulatedStage>,
        noise: Box<PinkNoise>,
        started: Instant,
        sent: u64,
    },
}

impl Source {
    fn sample_rate(&self) -> u32 {
        match self {
            Source::Card(a) => a.sample_rate,
            Source::Demo { .. } => SIMULATION_RATE,
        }
    }

    fn read(&mut self, level_db: f32, reference: &mut Vec<f32>, mic: &mut Vec<f32>) {
        match self {
            Source::Card(a) => {
                a.set_level_db(level_db);
                a.read(reference, mic);
            }
            Source::Demo {
                stage,
                noise,
                started,
                sent,
            } => {
                stage.update();
                let due = (started.elapsed().as_secs_f64() * SIMULATION_RATE as f64) as u64;
                let gain = level_to_gain(level_db);
                for _ in *sent..due {
                    let s = gain * noise.next_sample();
                    reference.push(s);
                    mic.push(stage.process(s));
                }
                *sent = due;
            }
        }
    }
}

struct Worker {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

#[derive(Default)]
struct Status {
    running: bool,
    error: Option<String>,
}

/// The console chosen by the user.
#[derive(Default)]
struct Console {
    target: Option<(ConsoleKind, String)>,
    correction: Option<Correction>,
    aligner: Option<Aligner>,
    proposal: Option<Vec<calibra_solver::Band>>,
    auto: Option<AutoRun>,
    note: Option<String>,
    sequence: Option<SequenceRun>,
}

struct SequenceRun {
    sequence: Sequence,
    /// Samples captured since the last move.
    heard: usize,
    /// The position the microphone has to be moved to.
    move_to: Option<usize>,
    message: Option<String>,
    failed: bool,
    demo: bool,
}

impl SequenceRun {
    fn active(&self) -> bool {
        !self.sequence.finished()
    }
}

#[derive(Serialize)]
pub struct SequenceState {
    pub running: bool,
    pub label: String,
    pub move_to: Option<usize>,
    pub log: Vec<String>,
    pub message: Option<String>,
    /// Finished, with settings to keep or undo.
    pub can_revert: bool,
}

impl Console {
    fn sequencing(&self) -> Result<(), String> {
        match &self.sequence {
            Some(run) if run.active() => Err("Une séquence est en cours.".into()),
            _ => Ok(()),
        }
    }
}

/// Stops a running sequence and puts the console back.
fn abort_sequence(console: &mut Console, desk: &SimulatedDevice, why: &str) {
    let Some(run) = console.sequence.as_mut().filter(|r| r.active()) else {
        return;
    };
    run.message = Some(match run.sequence.revert() {
        Ok(()) => format!("Séquence interrompue ({why}). La console a été remise comme avant."),
        Err(e) => format!(
            "Séquence interrompue ({why}) mais la remise en état a échoué : {e:#}. Vérifiez la console."
        ),
    });
    run.failed = true;
    run.move_to = None;
    if run.demo {
        desk.mute_extras(true);
    }
}

/// Moves the sequence on once enough fresh audio is in. Returns how much to
/// lower the noise, in dB, while a step fades in.
fn sequence_step(
    console: &Mutex<Console>,
    session: &Mutex<Session>,
    desk: &SimulatedDevice,
    fresh: usize,
) -> Option<f32> {
    let mut console = lock(console);
    let run = console.sequence.as_mut().filter(|r| r.active())?;
    let mut session = lock(session);
    let rate = session.sample_rate();
    if run.move_to.is_none() {
        run.heard += fresh;
    }
    if run.move_to.is_none() && run.heard as f32 >= STEP_SECONDS * rate {
        run.heard = 0;
        match run.sequence.advance(&mut session) {
            Ok(Progress::Wait) => {}
            Ok(Progress::MoveMic(p)) => run.move_to = Some(p),
            Ok(Progress::Done) => {
                run.message = Some(
                    "Séquence terminée. Écoutez, puis gardez les réglages ou annulez tout.".into(),
                );
            }
            Err(e) => {
                run.message = Some(format!("{e:#}"));
                run.failed = true;
            }
        }
        if run.sequence.finished() && run.demo {
            desk.mute_extras(true);
        }
    }
    let faded = (run.heard as f32 / (FADE_SECONDS * rate)).min(1.0);
    Some(FADE_DB * (1.0 - faded))
}

struct AutoRun {
    tune: AutoTune,
    /// Samples to capture before the next round.
    wait: usize,
}

#[derive(Serialize)]
pub struct AlignState {
    pub output: String,
    pub current_ms: f32,
    pub reference_ms: Option<f32>,
    pub target_ms: Option<f32>,
    /// The delay to write, or why none can be.
    pub proposal_ms: Option<f32>,
    pub problem: Option<String>,
    pub can_restore: bool,
}

#[derive(Serialize)]
pub struct ConsoleState {
    pub output: String,
    pub can_restore: bool,
    pub can_apply: bool,
    pub tuning: bool,
    pub note: Option<String>,
}

pub struct Controller {
    console: Arc<Mutex<Console>>,
    desk: SimulatedDevice,
    /// Whether the data in the session comes from the virtual room.
    demo_data: AtomicBool,
    journal_dir: PathBuf,
    session: Arc<Mutex<Session>>,
    status: Arc<Mutex<Status>>,
    level: Arc<AtomicU32>,
    worker: Mutex<Option<Worker>>,
    /// Whether the delay is followed while measuring.
    tracking: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    /// Asks the measurement thread to search for the delay again.
    retime: Arc<AtomicBool>,
    /// Sound card input in use, which the SPL calibration belongs to.
    input: Mutex<Option<(String, usize)>>,
}
/// SPL offset found with a calibrator, for one input.
#[derive(Serialize, serde::Deserialize)]
struct SplCalibration {
    device: String,
    channel: usize,
    offset: f32,
}

/// Everything the interface needs to redraw itself.
#[derive(Serialize)]
pub struct State {
    pub traces: Vec<TraceCurve>,
    /// The test noise is cut: levels are measured, not the system's response.
    pub muted: bool,
    pub sound: Option<Sound>,
    pub console: Option<ConsoleState>,
    pub align: Option<AlignState>,
    pub sequence: Option<SequenceState>,
    pub running: bool,
    pub error: Option<String>,
    pub delay_ms: f32,
    pub drift_ppm: f32,
    pub positions: usize,
    pub levels: Levels,
    pub snapshot: Option<Snapshot>,
}

/// Ends the automatic tuning early: a pass nobody has measured is taken back.
fn abandon_auto(console: &mut Console, session: &Mutex<Session>, why: &str) {
    let Some(mut run) = console.auto.take() else {
        return;
    };
    let Some(correction) = console.correction.as_mut() else {
        return;
    };
    console.note = Some(match run.tune.abandon(&mut lock(session), correction) {
        Ok(true) => {
            format!("Réglage automatique interrompu ({why}). La passe non contrôlée a été retirée.")
        }
        Ok(false) => format!("Réglage automatique interrompu ({why})."),
        Err(e) => format!("Réglage automatique interrompu ({why}) : {e:#}"),
    });
}

/// Runs one round of automatic tuning when enough fresh audio is in.
fn auto_step(console: &Mutex<Console>, session: &Mutex<Session>, fresh: usize) {
    let mut console = lock(console);
    let Console {
        auto: Some(run),
        correction: Some(correction),
        note,
        ..
    } = &mut *console
    else {
        return;
    };
    run.wait = run.wait.saturating_sub(fresh);
    if run.wait > 0 {
        return;
    }
    let mut session = lock(session);
    // not enough audio for a first result yet
    if session.error_db().is_none() {
        return;
    }
    match run.tune.step(&mut session, correction) {
        Ok(Step::Applied) => {
            run.wait = (SETTLE_SECONDS * session.sample_rate()) as usize;
            return;
        }
        Ok(Step::Done(message)) => {
            *note = Some(format!(
                "{message} Écoutez ; « Revenir aux réglages d’origine » annule tout."
            ));
        }
        Err(e) => *note = Some(format!("Réglage automatique arrêté : {e:#}")),
    }
    console.auto = None;
}

/// Makes each saved backup a new file.
fn stamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Controller {
    pub fn new(journal_dir: PathBuf) -> Self {
        let mut session = Session::new(SIMULATION_RATE as f32);
        // curves kept from an earlier run
        if let Some(traces) = std::fs::read(journal_dir.join(TRACES_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        {
            session.load_traces(traces);
        }
        Self {
            tracking: Arc::default(),
            muted: Arc::default(),
            retime: Arc::default(),
            input: Mutex::new(None),
            console: Arc::default(),
            desk: SimulatedDevice::new(),
            demo_data: AtomicBool::new(true),
            journal_dir,
            session: Arc::new(Mutex::new(session)),
            status: Arc::default(),
            level: Arc::new(AtomicU32::new((-30.0f32).to_bits())),
            worker: Mutex::new(None),
        }
    }

    pub fn session(&self) -> MutexGuard<'_, Session> {
        lock(&self.session)
    }

    pub fn set_tracking(&self, on: bool) {
        self.tracking.store(on, Ordering::Relaxed);
    }

    pub fn capture_trace(&self, name: &str) -> Result<(), String> {
        let mut session = self.session();
        session.capture_trace(name)?;
        self.save_traces(&session)
    }

    pub fn remove_trace(&self, id: u32) -> Result<(), String> {
        let mut session = self.session();
        session.remove_trace(id);
        self.save_traces(&session)
    }

    pub fn show_trace(&self, id: u32, visible: bool) -> Result<(), String> {
        let mut session = self.session();
        session.set_trace_visible(id, visible);
        self.save_traces(&session)
    }

    fn save_traces(&self, session: &Session) -> Result<(), String> {
        let write = || -> std::io::Result<()> {
            std::fs::create_dir_all(&self.journal_dir)?;
            let path = self.journal_dir.join(TRACES_FILE);
            std::fs::write(path, serde_json::to_vec(session.traces())?)
        };
        write().map_err(|e| format!("impossible d'enregistrer les courbes sur le disque : {e}"))
    }

    pub fn set_muted(&self, on: bool) {
        if self.muted.swap(on, Ordering::Relaxed) == on {
            return;
        }
        if on {
            let mut console = lock(&self.console);
            if console.auto.take().is_some() {
                console.note = Some("Réglage automatique interrompu : bruit coupé.".into());
            }
            abort_sequence(&mut console, &self.desk, "bruit coupé");
        } else {
            // what is heard during the fade-in must not enter the average
            self.session().reset_average();
        }
    }

    pub fn reset_leq(&self) {
        self.session().reset_leq();
    }

    /// The microphone hears `reference_db` dB SPL now.
    pub fn calibrate_spl(&self, reference_db: f32) -> Result<(), String> {
        if !lock(&self.status).running {
            return Err("Démarrez d'abord la mesure.".into());
        }
        if !self.muted.load(Ordering::Relaxed) {
            return Err("Coupez d'abord le bruit rose.".into());
        }
        let offset = self.session().calibrate_spl(reference_db)?;
        let Some((device, channel)) = lock(&self.input).clone() else {
            // the virtual room: nothing worth keeping
            return Ok(());
        };
        let saved = SplCalibration {
            device,
            channel,
            offset,
        };
        let write = || -> std::io::Result<()> {
            std::fs::create_dir_all(&self.journal_dir)?;
            let path = self.journal_dir.join(SPL_FILE);
            std::fs::write(path, serde_json::to_vec(&saved)?)
        };
        write().map_err(|e| format!("impossible d'enregistrer la calibration : {e}"))
    }

    fn saved_spl_offset(&self, input: &(String, usize)) -> Option<f32> {
        let bytes = std::fs::read(self.journal_dir.join(SPL_FILE)).ok()?;
        let saved: SplCalibration = serde_json::from_slice(&bytes).ok()?;
        (saved.device == input.0 && saved.channel == input.1).then_some(saved.offset)
    }

    pub fn set_level_db(&self, db: f32) {
        self.level.store(db.to_bits(), Ordering::Relaxed);
    }

    /// Starts measuring with a sound card, or with the virtual room if `None`.
    pub fn start(&self, settings: Option<AudioSettings>) -> Result<(), String> {
        self.stop();
        let demo = settings.is_none();
        if self.demo_data.swap(demo, Ordering::Relaxed) != demo {
            // never carry a virtual room's measurement over to real hardware
            if matches!(lock(&self.console).target, Some((ConsoleKind::Demo, _))) {
                self.disconnect();
            }
            self.invalidate();
            let mut s = self.session();
            s.clear_positions();
            s.reset_average();
        }
        let input = settings
            .as_ref()
            .map(|s| (s.input_device.clone(), s.mic_channel));
        let spl_offset = input.as_ref().and_then(|i| self.saved_spl_offset(i));
        *lock(&self.input) = input;
        let muted = self.muted.clone();
        let retime = self.retime.clone();
        let desk = self.desk.clone();
        let sequence_desk = self.desk.clone();
        let console = self.console.clone();
        let tracking = self.tracking.clone();
        if let Some(s) = &settings {
            self.set_level_db(s.level_db);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel();
        let (session, status, level, stopping) = (
            self.session.clone(),
            self.status.clone(),
            self.level.clone(),
            stop.clone(),
        );
        // The sound card streams live and die on this thread.
        let thread = std::thread::spawn(move || {
            let source = match settings {
                Some(s) => AudioRun::start(&s).map(|a| Source::Card(Box::new(a))),
                None => Ok(Source::Demo {
                    stage: Box::new(SimulatedStage::demo(desk.clone(), SIMULATION_RATE as f32)),
                    noise: Box::new(PinkNoise::new(1)),
                    started: Instant::now(),
                    sent: 0,
                }),
            };
            let mut source = match source {
                Ok(source) => source,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("{e:#}")));
                    return;
                }
            };
            {
                let rate = source.sample_rate() as f32;
                let mut s = lock(&session);
                if s.sample_rate() != rate {
                    *s = s.with_sample_rate(rate);
                }
                s.reset_average();
                s.reset_meter();
                s.set_spl_offset(spl_offset);
            }
            lock(&status).running = true;
            let _ = ready_tx.send(Ok(()));
            let (mut reference, mut mic) = (Vec::new(), Vec::new());
            let (mut captured, mut searched) = (0usize, false);
            let mut tracked_at = 0usize;
            // while a sequence runs it owns the delay and the noise level
            let mut fade: Option<f32> = None;
            while !stopping.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(20));
                if let Source::Card(a) = &source
                    && a.failed()
                {
                    lock(&status).error =
                        Some("La carte son a signalé une erreur. Mesure arrêtée.".into());
                    break;
                }
                let silent = muted.load(Ordering::Relaxed);
                let level_db = if silent {
                    SILENT_DB
                } else {
                    f32::from_bits(level.load(Ordering::Relaxed)) - fade.unwrap_or(0.0)
                };
                source.read(level_db, &mut reference, &mut mic);
                if silent {
                    lock(&session).listen(&mic);
                    reference.clear();
                    mic.clear();
                    continue;
                }
                if retime.swap(false, Ordering::Relaxed) {
                    (captured, searched, tracked_at) = (0, false, 0);
                }
                let fresh = reference.len();
                captured += reference.len();
                let mut s = lock(&session);
                s.push(&reference, &mic);
                reference.clear();
                mic.clear();
                if fade.is_none()
                    && !searched
                    && captured as f32 > AUTO_DELAY_SECONDS * s.sample_rate()
                {
                    searched = true;
                    if s.find_delay().is_none() {
                        lock(&status).error = Some(
                            "Délai introuvable : vérifiez le micro, le niveau, le routage et l'autorisation d'accès au micro.".into(),
                        );
                    }
                }
                if fade.is_none()
                    && searched
                    && tracking.load(Ordering::Relaxed)
                    && (captured - tracked_at) as f32 > TRACK_SECONDS * s.sample_rate()
                {
                    tracked_at = captured;
                    s.track_delay();
                }
                drop(s);
                auto_step(&console, &session, fresh);
                let sequencing = sequence_step(&console, &session, &sequence_desk, fresh);
                if fade.is_some() && sequencing.is_none() {
                    (captured, searched, tracked_at) = (0, false, 0);
                }
                fade = sequencing;
            }
            abandon_auto(&mut lock(&console), &session, "mesure arrêtée");
            lock(&status).running = false;
        });
        lock(&self.status).error = None;
        match ready_rx.recv() {
            Ok(Ok(())) => {
                *lock(&self.worker) = Some(Worker { stop, thread });
                Ok(())
            }
            Ok(Err(e)) => Err(e),
            Err(_) => Err("le moteur audio s'est arrêté au démarrage".into()),
        }
    }

    pub fn stop(&self) {
        if let Some(w) = lock(&self.worker).take() {
            w.stop.store(true, Ordering::Relaxed);
            let _ = w.thread.join();
        }
        abort_sequence(&mut lock(&self.console), &self.desk, "mesure arrêtée");
    }

    pub fn discover(kind: ConsoleKind) -> Result<Vec<(String, String)>, String> {
        match kind {
            ConsoleKind::Demo => Ok(Vec::new()),
            ConsoleKind::Wing => calibra_driver_wing::discover(),
            ConsoleKind::X32 => calibra_driver_x32::discover(),
        }
        .map_err(|e| format!("{e:#}"))
    }

    fn device(&self, kind: ConsoleKind, address: &str) -> Result<Box<dyn DspDevice>, String> {
        let error = |e: anyhow::Error| format!("{e:#}");
        Ok(match kind {
            ConsoleKind::Demo => Box::new(self.desk.clone()),
            ConsoleKind::Wing => Box::new(WingDevice::connect(address).map_err(error)?),
            ConsoleKind::X32 => Box::new(X32Device::connect(address).map_err(error)?),
        })
    }

    pub fn console_connect(
        &self,
        kind: ConsoleKind,
        address: &str,
    ) -> Result<Vec<OutputInfo>, String> {
        self.disconnect();
        let outputs = self
            .device(kind, address)?
            .outputs()
            .map_err(|e| format!("{e:#}"))?;
        lock(&self.console).target = Some((kind, address.to_string()));
        Ok(outputs)
    }

    pub fn console_select(&self, output: &str) -> Result<(), String> {
        let (kind, address) = lock(&self.console)
            .target
            .clone()
            .ok_or("Connectez d'abord la console.")?;
        lock(&self.console).sequencing()?;
        let device = self.device(kind, &address)?;
        let stamp = stamp();
        let journal = self
            .journal_dir
            .join(format!("eq-origine-{output}-{stamp}.json"));
        let mut console = lock(&self.console);
        console.correction = None;
        console.proposal = None;
        console.auto = None;
        let correction = Correction::open(device, output, &mut self.session(), journal)
            .map_err(|e| format!("{e:#}"))?;
        console.correction = Some(correction);
        console.note = None;
        Ok(())
    }

    pub fn align_select(&self, output: &str) -> Result<(), String> {
        let (kind, address) = lock(&self.console)
            .target
            .clone()
            .ok_or("Connectez d'abord la console.")?;
        lock(&self.console).sequencing()?;
        let device = self.device(kind, &address)?;
        let journal = self
            .journal_dir
            .join(format!("delai-origine-{output}-{}.json", stamp()));
        lock(&self.console).aligner = None;
        let aligner = Aligner::open(device, output, journal).map_err(|e| format!("{e:#}"))?;
        lock(&self.console).aligner = Some(aligner);
        Ok(())
    }

    /// Runs `action` on the aligner while the noise is playing.
    fn measure(
        &self,
        action: impl FnOnce(&mut Aligner, &mut Session) -> anyhow::Result<()>,
    ) -> Result<(), String> {
        if !lock(&self.status).running || self.muted.load(Ordering::Relaxed) {
            return Err("Démarrez la mesure, bruit rose activé.".into());
        }
        let mut console = lock(&self.console);
        console.sequencing()?;
        console.proposal = None;
        let aligner = console
            .aligner
            .as_mut()
            .ok_or("Choisissez la sortie à retarder.")?;
        action(aligner, &mut self.session()).map_err(|e| format!("{e:#}"))
    }

    pub fn align_reference(&self) -> Result<(), String> {
        self.measure(Aligner::measure_reference)
    }

    pub fn align_target(&self) -> Result<(), String> {
        self.measure(Aligner::measure_target)
    }

    pub fn align_apply(&self) -> Result<(), String> {
        let mut console = lock(&self.console);
        console.sequencing()?;
        self.check_source(&console)?;
        if console.auto.is_some() {
            return Err("Interrompez d'abord le réglage automatique.".into());
        }
        console.proposal = None;
        let aligner = console
            .aligner
            .as_mut()
            .ok_or("Choisissez la sortie à retarder.")?;
        aligner
            .apply(&mut self.session())
            .map_err(|e| format!("{e:#}"))?;
        self.retime.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub fn align_restore(&self) -> Result<(), String> {
        let mut console = lock(&self.console);
        console.sequencing()?;
        let aligner = console
            .aligner
            .as_mut()
            .ok_or("Aucune console connectée.")?;
        aligner.restore().map_err(|e| format!("{e:#}"))?;
        self.session().reset_average();
        self.retime.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub fn disconnect(&self) {
        let mut console = lock(&self.console);
        abort_sequence(&mut console, &self.desk, "console déconnectée");
        *console = Console::default();
        drop(console);
        self.session().assume_console_eq(Vec::new());
    }

    /// Forgets the computed correction: the data or the target has changed.
    pub fn invalidate(&self) {
        lock(&self.console).proposal = None;
    }

    pub fn propose(&self) -> Result<Proposal, String> {
        let mut console = lock(&self.console);
        let caps = console
            .correction
            .as_ref()
            .map_or_else(calibra_solver::EqCaps::wing, Correction::caps);
        let proposal = self
            .session()
            .propose(&caps)
            .ok_or("Aucune mesure à corriger pour l'instant.")?;
        console.proposal = Some(proposal.bands.clone());
        Ok(proposal)
    }

    /// A correction computed on simulated data must never reach real hardware.
    fn check_source(&self, console: &Console) -> Result<(), String> {
        let demo_console = matches!(console.target, Some((ConsoleKind::Demo, _)));
        match (demo_console, self.demo_data.load(Ordering::Relaxed)) {
            (true, false) => Err("La console simulée ne sert qu'avec la démonstration.".into()),
            (false, true) => {
                Err("Mesurez avec la carte son avant d'écrire dans la console.".into())
            }
            _ => Ok(()),
        }
    }

    /// Tunes `outputs` one after the other; the first one is the reference.
    pub fn start_sequence(
        &self,
        outputs: &[String],
        options: SequenceOptions,
    ) -> Result<(), String> {
        if !lock(&self.status).running || self.muted.load(Ordering::Relaxed) {
            return Err("Démarrez la mesure, bruit rose activé.".into());
        }
        let (kind, address) = {
            let console = lock(&self.console);
            console.sequencing()?;
            self.check_source(&console)?;
            console
                .target
                .clone()
                .ok_or("Connectez d'abord la console.")?
        };
        let demo = kind == ConsoleKind::Demo;
        let mut device = self.device(kind, &address)?;
        let known = device.outputs().map_err(|e| format!("{e:#}"))?;
        let chosen: Vec<OutputInfo> = known
            .into_iter()
            .filter(|o| outputs.contains(&o.key))
            .collect();
        let journal = self
            .journal_dir
            .join(format!("sequence-origine-{}.json", stamp()));
        let mut console = lock(&self.console);
        console.correction = None;
        console.aligner = None;
        console.proposal = None;
        console.auto = None;
        console.sequence = None;
        // the virtual extra loudspeakers are only heard when chosen
        if demo {
            let mut desk = self.desk.clone();
            for o in &chosen {
                desk.write_mute(&o.key, false)
                    .map_err(|e| format!("{e:#}"))?;
            }
        }
        let sequence = Sequence::start(device, chosen, options, journal, &mut self.session())
            .map_err(|e| {
                if demo {
                    self.desk.mute_extras(true);
                }
                format!("{e:#}")
            })?;
        console.sequence = Some(SequenceRun {
            sequence,
            heard: 0,
            move_to: None,
            message: None,
            failed: false,
            demo,
        });
        Ok(())
    }

    pub fn sequence_mic_moved(&self) -> Result<(), String> {
        let mut console = lock(&self.console);
        let run = console.sequence.as_mut().ok_or("Aucune séquence.")?;
        run.move_to = None;
        run.heard = 0;
        run.sequence.mic_moved(&mut self.session()).map_err(|e| {
            run.failed = true;
            run.message = Some(format!("{e:#}"));
            format!("{e:#}")
        })
    }

    /// Stops the sequence if it runs, and undoes everything it wrote.
    pub fn sequence_revert(&self) -> Result<(), String> {
        let mut console = lock(&self.console);
        let demo = self.desk.clone();
        let Some(run) = console.sequence.as_mut() else {
            return Ok(());
        };
        if run.active() {
            abort_sequence(&mut console, &demo, "à votre demande");
        } else {
            run.sequence.revert().map_err(|e| format!("{e:#}"))?;
            run.message = Some("Réglages d'origine remis.".into());
            run.failed = true;
        }
        self.session().reset_average();
        self.retime.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Accepts what the sequence wrote and clears it from the screen.
    pub fn sequence_close(&self) -> Result<(), String> {
        let mut console = lock(&self.console);
        console.sequencing()?;
        console.sequence = None;
        Ok(())
    }

    /// Writes the last computed correction, once.
    pub fn apply(&self) -> Result<(), String> {
        let mut console = lock(&self.console);
        console.sequencing()?;
        self.check_source(&console)?;
        let bands = console
            .proposal
            .take()
            .ok_or("Calculez d'abord la correction.")?;
        let correction = console
            .correction
            .as_mut()
            .ok_or("Connectez la console et choisissez une sortie.")?;
        correction
            .apply(&mut self.session(), &bands)
            .map_err(|e| format!("{e:#}"))?;
        console.note = Some("Correction écrite et relue. Nouvelle mesure en cours.".into());
        Ok(())
    }

    pub fn restore(&self) -> Result<(), String> {
        let mut console = lock(&self.console);
        console.sequencing()?;
        console.auto = None;
        console.proposal = None;
        let correction = console
            .correction
            .as_mut()
            .ok_or("Aucune console connectée.")?;
        correction
            .restore(&mut self.session())
            .map_err(|e| format!("{e:#}"))?;
        console.note = Some("Réglages d'origine remis.".into());
        Ok(())
    }

    pub fn start_auto(&self) -> Result<(), String> {
        if !lock(&self.status).running {
            return Err("Démarrez d'abord la mesure.".into());
        }
        if self.muted.load(Ordering::Relaxed) {
            return Err("Remettez d'abord le bruit rose.".into());
        }
        let mut console = lock(&self.console);
        console.sequencing()?;
        self.check_source(&console)?;
        if console.correction.is_none() {
            return Err("Connectez la console et choisissez une sortie.".into());
        }
        console.proposal = None;
        console.auto = Some(AutoRun {
            tune: AutoTune::new(),
            wait: 0,
        });
        console.note = Some("Réglage automatique en cours (3 passes au plus).".into());
        Ok(())
    }

    pub fn stop_auto(&self) {
        abandon_auto(&mut lock(&self.console), &self.session, "à votre demande");
    }

    pub fn clear_error(&self) {
        lock(&self.status).error = None;
    }

    pub fn state(&self) -> State {
        // lock order everywhere: console, then session
        let console = lock(&self.console);
        let console_state = console.correction.as_ref().map(|c| ConsoleState {
            output: c.output().to_string(),
            can_restore: c.can_restore(),
            can_apply: console.proposal.is_some() && console.auto.is_none(),
            tuning: console.auto.is_some(),
            note: console.note.clone(),
        });
        let align = console.aligner.as_ref().map(|a| {
            let proposal = a.proposal();
            AlignState {
                output: a.output().to_string(),
                current_ms: a.current_ms(),
                reference_ms: a.reference_ms(),
                target_ms: a.target_ms(),
                proposal_ms: proposal.as_ref().and_then(|p| p.as_ref().ok().copied()),
                problem: proposal.and_then(Result::err),
                can_restore: a.can_restore(),
            }
        });
        let sequence = console.sequence.as_ref().map(|r| SequenceState {
            running: r.active(),
            label: r.sequence.label(),
            move_to: r.move_to,
            log: r.sequence.log().to_vec(),
            message: r.message.clone(),
            can_revert: !r.active() && !r.failed,
        });
        let session = self.session();
        let status = lock(&self.status);
        State {
            muted: self.muted.load(Ordering::Relaxed),
            sound: status.running.then(|| session.sound()).flatten(),
            traces: session.trace_curves(),
            console: console_state,
            align,
            sequence,
            running: status.running,
            error: status.error.clone(),
            delay_ms: session.delay_ms(),
            drift_ppm: session.clock_drift_ppm(),
            positions: session.positions(),
            levels: session.levels(),
            snapshot: status.running.then(|| session.snapshot()).flatten(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn demo_measurement_runs_finds_its_delay_and_stops() {
        let c = Controller::new(std::env::temp_dir().join("calibra-ctl-test"));
        assert!(!c.state().running);
        c.start(None).unwrap();
        std::thread::sleep(Duration::from_secs(6));
        let s = c.state();
        assert!(s.running);
        assert!((s.delay_ms - 18.0).abs() < 1.0, "{}", s.delay_ms);
        assert!(s.snapshot.is_some());
        c.stop();
        assert!(!c.state().running);
    }

    #[test]
    fn demo_console_is_corrected_then_restored() {
        let c = Controller::new(std::env::temp_dir().join("calibra-ctl-test"));
        assert!(c.apply().is_err(), "nothing to apply without a console");
        c.console_connect(ConsoleKind::Demo, "").unwrap();
        c.console_select("main1").unwrap();
        c.start(None).unwrap();
        std::thread::sleep(Duration::from_secs(9));
        assert!(c.apply().is_err(), "nothing was computed yet");
        assert!(!c.propose().unwrap().bands.is_empty());
        c.apply().unwrap();
        assert!(c.apply().is_err(), "a correction is applied only once");
        assert!(c.state().console.unwrap().can_restore);
        c.restore().unwrap();
        c.stop();
    }

    fn wait_for(c: &Controller, seconds: u64, done: impl Fn(&SequenceState) -> bool) {
        for _ in 0..seconds * 4 {
            std::thread::sleep(Duration::from_millis(250));
            if c.state().sequence.is_some_and(|s| done(&s)) {
                return;
            }
        }
        panic!("the sequence did not get there");
    }

    #[test]
    fn the_demo_sequence_aligns_two_speakers_then_muting_the_noise_restores() {
        let c = Controller::new(std::env::temp_dir().join("calibra-ctl-test"));
        c.console_connect(ConsoleKind::Demo, "").unwrap();
        let outputs = ["main1".to_string(), "mtx1".to_string()];
        let options = SequenceOptions {
            eq: false,
            delay: true,
            polarity: false,
            positions: 1,
        };
        assert!(
            c.start_sequence(&outputs, options).is_err(),
            "nothing plays"
        );
        c.start(None).unwrap();
        c.start_sequence(&outputs, options).unwrap();
        assert!(c.console_select("main1").is_err(), "busy");
        wait_for(&c, 45, |s| !s.running);
        let done = c.state().sequence.unwrap();
        assert!(done.can_revert, "{:?}", done.message);
        assert!(
            done.log.iter().any(|l| l.contains("délai 10")),
            "{:?}",
            done.log
        );
        c.sequence_revert().unwrap();

        c.start_sequence(&outputs, options).unwrap();
        c.set_muted(true);
        let stopped = c.state().sequence.unwrap();
        assert!(!stopped.running && !stopped.can_revert);
        assert!(stopped.message.unwrap().contains("remise comme avant"));
        c.stop();
    }

    #[test]
    fn a_missing_sound_card_is_reported() {
        let c = Controller::new(std::env::temp_dir().join("calibra-ctl-test"));
        let settings = calibra_audio::AudioSettings {
            input_device: "aucune".into(),
            output_device: "aucune".into(),
            mic_channel: 0,
            reference_channel: None,
            output_channel: 0,
            level_db: -40.0,
        };
        assert!(c.start(Some(settings)).unwrap_err().contains("introuvable"));
        assert!(!c.state().running);
    }

    #[test]
    fn captured_curves_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("calibra-curves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let c = Controller::new(dir.clone());
        c.start(None).unwrap();
        std::thread::sleep(Duration::from_secs(6));
        c.capture_trace("Avant").unwrap();
        c.stop();
        let again = Controller::new(dir.clone());
        let traces = again.state().traces;
        assert_eq!((traces.len(), traces[0].name.as_str()), (1, "Avant"));
        again.remove_trace(traces[0].id).unwrap();
        assert!(Controller::new(dir.clone()).state().traces.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_room_is_heard_without_noise_and_the_spl_calibrated() {
        let c = Controller::new(std::env::temp_dir().join("calibra-ctl-test-spl"));
        c.start(None).unwrap();
        std::thread::sleep(Duration::from_secs(1));
        assert!(c.calibrate_spl(94.0).is_err(), "not while the noise plays");
        c.set_muted(true);
        std::thread::sleep(Duration::from_secs(4));
        let state = c.state();
        assert!(state.muted);
        // only the virtual room's ambient noise is left
        let heard = state.sound.unwrap();
        assert!(
            !heard.calibrated && heard.z.fast < -55.0,
            "{}",
            heard.z.fast
        );
        assert!(c.start_auto().is_err());
        c.calibrate_spl(60.0).unwrap();
        assert!(c.state().sound.unwrap().calibrated);
        c.set_muted(false);
        c.stop();
    }

    #[test]
    fn the_demo_output_delay_is_aligned_then_restored() {
        let c = Controller::new(std::env::temp_dir().join("calibra-ctl-test-align"));
        c.console_connect(ConsoleKind::Demo, "").unwrap();
        c.align_select("main1").unwrap();
        assert!(c.align_reference().is_err(), "not measuring yet");
        c.start(None).unwrap();
        std::thread::sleep(Duration::from_secs(5));
        c.align_reference().unwrap();
        c.align_target().unwrap();
        let align = c.state().align.unwrap();
        assert!(align.proposal_ms.unwrap().abs() < 0.1, "one speaker only");
        c.align_apply().unwrap();
        assert!(c.state().align.unwrap().can_restore);
        c.align_restore().unwrap();
        c.stop();
    }

    /// The first measurement after launch used to drop the console while the
    /// window still showed it as connected.
    #[test]
    fn a_real_console_stays_connected_when_the_sound_card_starts() {
        let c = Controller::new(std::env::temp_dir().join("calibra-ctl-test-keep"));
        lock(&c.console).target = Some((ConsoleKind::Wing, "192.0.2.1".into()));
        let no_card = AudioSettings {
            input_device: "aucune".into(),
            output_device: "aucune".into(),
            mic_channel: 0,
            reference_channel: None,
            output_channel: 0,
            level_db: -40.0,
        };
        assert!(c.start(Some(no_card)).is_err());
        assert!(lock(&c.console).target.is_some());
    }
}
