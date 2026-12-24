//! Writing a correction into a console, safely and reversibly.
use crate::Session;
use anyhow::{Context, Result, anyhow, bail};
use calibra_device::{DelayUnit, DspDevice, EqState, OutputDelay, OutputInfo};
use calibra_solver::{Band, EqCaps, response_db};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// A console that only exists in memory, wired to the virtual room.
#[derive(Clone)]
pub struct SimulatedDevice(Arc<Mutex<Vec<Desk>>>);

struct Desk {
    key: &'static str,
    label: &'static str,
    bands: Vec<Band>,
    delay: OutputDelay,
    muted: bool,
    inverted: bool,
}

const NO_DELAY: OutputDelay = OutputDelay {
    on: false,
    unit: DelayUnit::Milliseconds,
    value: 0.0,
};

impl Default for SimulatedDevice {
    fn default() -> Self {
        // the extra outputs start muted: the demo is one loudspeaker
        let desk = |(key, label, muted)| Desk {
            key,
            label,
            bands: Vec::new(),
            delay: NO_DELAY,
            muted,
            inverted: false,
        };
        let outputs = [
            ("main1", "Main 1 · salle virtuelle", false),
            ("mtx1", "Matrice 1 · rappel virtuel", true),
            ("mtx2", "Matrice 2 · second rappel virtuel", true),
        ];
        Self(Arc::new(Mutex::new(outputs.map(desk).into())))
    }
}

impl SimulatedDevice {
    pub fn new() -> Self {
        Self::default()
    }

    fn desks(&self) -> std::sync::MutexGuard<'_, Vec<Desk>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn with<T>(&self, output: &str, f: impl FnOnce(&mut Desk) -> T) -> Result<T> {
        let mut desks = self.desks();
        let desk = desks
            .iter_mut()
            .find(|d| d.key == output)
            .with_context(|| format!("sortie inconnue : {output}"))?;
        Ok(f(desk))
    }

    /// The demonstration plays one loudspeaker; the others are muted unless a
    /// sequence is tuning them.
    pub fn mute_extras(&self, muted: bool) {
        for desk in self.desks().iter_mut().skip(1) {
            desk.muted = muted;
        }
    }

    /// Equalizer of the first output.
    pub fn bands(&self) -> Vec<Band> {
        self.desks()[0].bands.clone()
    }

    /// Time the first output's delay adds.
    pub fn delay_ms(&self) -> f32 {
        self.desks()[0].delay.ms()
    }

    /// What one output currently does to the sound.
    pub(crate) fn processing(&self, output: &str) -> (Vec<Band>, f32, f32) {
        self.with(output, |d| {
            let gain = match (d.muted, d.inverted) {
                (true, _) => 0.0,
                (false, true) => -1.0,
                (false, false) => 1.0,
            };
            (d.bands.clone(), d.delay.ms(), gain)
        })
        .unwrap_or_default()
    }
}

impl DspDevice for SimulatedDevice {
    fn name(&self) -> String {
        "Console simulée".into()
    }
    fn outputs(&mut self) -> Result<Vec<OutputInfo>> {
        Ok(self
            .desks()
            .iter()
            .map(|d| OutputInfo {
                key: d.key.into(),
                label: d.label.into(),
            })
            .collect())
    }
    fn caps(&self) -> EqCaps {
        EqCaps::wing()
    }
    fn read_eq(&mut self, output: &str) -> Result<EqState> {
        let slots = self.caps().max_bands;
        self.with(output, |d| EqState {
            slots,
            bands: d.bands.clone(),
            blocker: None,
        })
    }
    fn write_bands(&mut self, output: &str, bands: &[Band]) -> Result<()> {
        self.with(output, |d| d.bands = bands.to_vec())
    }
    fn read_mute(&mut self, output: &str) -> Result<Option<bool>> {
        self.with(output, |d| Some(d.muted))
    }
    fn write_mute(&mut self, output: &str, muted: bool) -> Result<()> {
        self.with(output, |d| d.muted = muted)
    }
    fn read_polarity(&mut self, output: &str) -> Result<Option<bool>> {
        self.with(output, |d| Some(d.inverted))
    }
    fn write_polarity(&mut self, output: &str, inverted: bool) -> Result<()> {
        self.with(output, |d| d.inverted = inverted)
    }
    fn read_delay(&mut self, output: &str) -> Result<Option<OutputDelay>> {
        self.with(output, |d| Some(d.delay))
    }
    fn delay_range_ms(&self) -> (f32, f32) {
        (0.5, 500.0)
    }
    fn write_delay(&mut self, output: &str, delay: &OutputDelay) -> Result<()> {
        self.with(output, |d| d.delay = *delay)
    }
}

/// Whether two sets of bands sound the same (flat or rounded bands aside).
fn same_sound(a: &[Band], b: &[Band], sample_rate: f32) -> bool {
    calibra_core::smooth::log_grid(20.0, 20_000.0, 12)
        .iter()
        .all(|f| (response_db(a, *f, sample_rate) - response_db(b, *f, sample_rate)).abs() < 0.5)
}

/// One console output being corrected.
pub struct Correction {
    device: Box<dyn DspDevice>,
    output: String,
    /// What the output held before the first write.
    backup: Option<Vec<Band>>,
    journal: PathBuf,
    /// How many bands this output lets us write.
    slots: usize,
}

impl Correction {
    /// Reads the output's equalizer and tells the session it is part of what
    /// is being measured. `journal` is where the original settings are saved.
    pub fn open(
        mut device: Box<dyn DspDevice>,
        output: &str,
        session: &mut Session,
        journal: PathBuf,
    ) -> Result<Self> {
        let eq = device.read_eq(output)?;
        if let Some(reason) = eq.blocker {
            bail!("{reason}");
        }
        let slots = eq.slots;
        session.assume_console_eq(eq.bands);
        Ok(Self {
            slots,
            device,
            output: output.to_string(),
            backup: None,
            journal,
        })
    }

    pub fn device_name(&self) -> String {
        self.device.name()
    }

    pub fn output(&self) -> &str {
        &self.output
    }

    pub fn can_restore(&self) -> bool {
        self.backup.is_some()
    }

    pub fn caps(&self) -> EqCaps {
        let caps = self.device.caps();
        EqCaps {
            max_bands: caps.max_bands.min(self.slots),
            ..caps
        }
    }

    /// Tells the session what the console holds after a write: a console may
    /// round the values it is given.
    fn written(&mut self, session: &mut Session, asked: Vec<Band>) {
        let held = self.device.read_eq(&self.output).map(|eq| eq.bands);
        session.console_eq_changed(held.unwrap_or(asked));
    }

    fn save_backup(&self, bands: &[Band]) -> Result<()> {
        let content = serde_json::json!({ "device": self.device.name(), "output": self.output, "bands": bands });
        if let Some(dir) = self.journal.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&self.journal, serde_json::to_vec_pretty(&content)?).with_context(|| {
            format!(
                "impossible de sauvegarder l'EQ d'origine dans {}",
                self.journal.display()
            )
        })
    }

    /// Writes `bands` to the console. Nothing is written if the original
    /// cannot be saved; a failed write is undone.
    pub fn apply(&mut self, session: &mut Session, bands: &[Band]) -> Result<()> {
        let limit = self.device.caps().max_boost_db + 0.1;
        let rate = session.sample_rate();
        if calibra_core::smooth::log_grid(20.0, 20_000.0, 24)
            .iter()
            .any(|f| response_db(bands, *f, rate) > limit)
        {
            bail!(
                "correction refusée : elle amplifierait de plus de {:.0} dB",
                limit
            );
        }
        let current = self.device.read_eq(&self.output)?;
        if let Some(reason) = current.blocker {
            bail!("{reason}");
        }
        if !same_sound(&current.bands, session.console_eq(), rate) {
            session.console_eq_changed(current.bands);
            bail!(
                "L'EQ a changé sur la console depuis la mesure. Attendez la nouvelle mesure puis recalculez."
            );
        }
        if self.backup.is_none() {
            self.save_backup(&current.bands)?;
            self.backup = Some(current.bands.clone());
        }
        if let Err(error) = self.device.write_bands(&self.output, bands) {
            let undo = self.device.write_bands(&self.output, &current.bands);
            // whatever the console holds now, the old average no longer applies
            session.console_eq_changed(current.bands);
            return Err(match undo {
                Ok(()) => anyhow!("écriture échouée, réglages précédents remis : {error}"),
                Err(e) => anyhow!(
                    "écriture échouée ({error}) et retour arrière impossible ({e}). Vérifiez la console ; sauvegarde : {}",
                    self.journal.display()
                ),
            });
        }
        self.written(session, bands.to_vec());
        Ok(())
    }

    /// Writes back what the output held before the first `apply`.
    pub fn restore(&mut self, session: &mut Session) -> Result<()> {
        let backup = self.backup.clone().context("rien à annuler")?;
        self.device.write_bands(&self.output, &backup)?;
        self.written(session, backup);
        Ok(())
    }

    /// Writes `bands` without the usual checks, to step back during auto tuning.
    fn put_back(&mut self, session: &mut Session, bands: Vec<Band>) -> Result<()> {
        self.device.write_bands(&self.output, &bands)?;
        self.written(session, bands);
        Ok(())
    }
}

/// Outcome of one round of automatic tuning.
#[derive(Debug)]
pub enum Step {
    /// New settings were written: measure again before the next step.
    Applied,
    Done(String),
}

pub(crate) const MAX_ROUNDS: usize = 3;
/// Changes smaller than this everywhere are not worth another round.
pub(crate) const CONVERGED_DB: f32 = 0.75;
/// An output this close to its target (RMS) is left alone.
pub(crate) const GOOD_DB: f32 = 1.0;
/// A round that gains less than this is the last one.
pub(crate) const PROGRESS_DB: f32 = 0.2;

/// Largest difference between two equalizers over the corrected range.
pub(crate) fn difference(a: &[Band], b: &[Band], sample_rate: f32) -> f32 {
    calibra_core::smooth::log_grid(30.0, 16_000.0, 12)
        .iter()
        .map(|f| (response_db(a, *f, sample_rate) - response_db(b, *f, sample_rate)).abs())
        .fold(0.0f32, f32::max)
}

/// A bounded series of measure, apply, check.
#[derive(Default)]
pub struct AutoTune {
    rounds: usize,
    /// Error and settings before the last write, until it has been checked.
    previous: Option<(f32, Vec<Band>)>,
}

impl AutoTune {
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes back a write no measurement has checked yet. `false` if there is
    /// none.
    pub fn abandon(&mut self, session: &mut Session, correction: &mut Correction) -> Result<bool> {
        let Some((_, bands)) = self.previous.take() else {
            return Ok(false);
        };
        correction
            .put_back(session, bands)
            .context("impossible de remettre les réglages précédents, vérifiez la console")?;
        Ok(true)
    }

    pub fn step(&mut self, session: &mut Session, correction: &mut Correction) -> Result<Step> {
        let done = |message: String| Ok(Step::Done(message));
        if !session.reliable() {
            return done(if self.abandon(session, correction)? {
                "Mesure devenue peu fiable après l'écriture (cohérence faible) : réglages précédents remis.".into()
            } else {
                "Mesure pas assez fiable (cohérence faible) : rien de plus n'a été modifié.".into()
            });
        }
        let error = session.error_db().context("mesure indisponible")?;
        let finished = |rounds: usize, why: &str, left: f32| {
            done(format!(
                "Réglage terminé après {rounds} passe(s) : {why}. Écart restant : {left:.1} dB."
            ))
        };
        if let Some(before) = self.previous.as_ref().map(|p| p.0) {
            if error > before {
                self.abandon(session, correction)?;
                return finished(
                    self.rounds,
                    "la dernière passe n'améliorait rien, réglages précédents remis",
                    before,
                );
            }
            self.previous = None;
            if error > before - PROGRESS_DB {
                return finished(self.rounds, "plus de progrès", error);
            }
        }
        if error <= GOOD_DB {
            return finished(self.rounds, "assez proche de la cible", error);
        }
        if self.rounds >= MAX_ROUNDS {
            return finished(self.rounds, "nombre de passes atteint", error);
        }
        let proposal = session
            .propose(&correction.caps())
            .context("mesure indisponible")?;
        let current = session.console_eq().to_vec();
        if difference(&proposal.bands, &current, session.sample_rate()) < CONVERGED_DB {
            return finished(self.rounds, "rien de plus à corriger", error);
        }
        correction.apply(session, &proposal.bands)?;
        self.rounds += 1;
        self.previous = Some((error, current));
        Ok(Step::Applied)
    }
}
