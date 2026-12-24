//! Tunes several outputs one after the other with one microphone: each speaker
//! alone for its equalizer and arrival time, then delays, then polarity against
//! the first one. Any failure puts the console back as it was.
use crate::Session;
use crate::correction::{CONVERGED_DB, GOOD_DB, MAX_ROUNDS, PROGRESS_DB, difference};
use anyhow::{Context, Result, anyhow, bail};
use calibra_core::analyzer::Response;
use calibra_device::{DelayUnit, DspDevice, OutputDelay, OutputInfo};
use calibra_solver::Band;
use serde::Serialize;
use std::path::PathBuf;

/// A speaker whose measurement is reliable over less than this is not acted on.
const MIN_COHERENT_OCTAVES: f32 = 1.5;
/// A check that is reliable over less than this share of what was reliable
/// before the write proves nothing.
const KEPT_COHERENCE: f32 = 0.7;
/// A delay shorter than this is left switched off.
const NOTHING_MS: f32 = 0.25;
/// Points of the 48 per octave grid two speakers must share to judge polarity.
const MIN_OVERLAP: usize = 16;
/// Summing has to gain this much before a polarity is inverted (3 dB).
const INVERT_GAIN: f32 = 2.0;

#[derive(Clone, Copy, Debug)]
pub struct SequenceOptions {
    pub eq: bool,
    pub delay: bool,
    pub polarity: bool,
    /// Microphone positions averaged for the equalizer (1 to 3).
    pub positions: usize,
}

#[derive(Debug, PartialEq)]
pub enum Progress {
    /// Keep playing for a few seconds, then call `advance` again.
    Wait,
    /// The microphone must go to this position (counted from 1).
    MoveMic(usize),
    Done,
}

/// What an output held before the sequence.
#[derive(Clone, Serialize)]
struct Original {
    output: String,
    bands: Vec<Band>,
    delay: OutputDelay,
    inverted: bool,
    muted: bool,
}

struct Channel {
    label: String,
    original: Original,
    bands: Vec<Band>,
    delay: OutputDelay,
    /// Acoustic travel time: what the microphone hears without the console delay.
    travel_ms: f32,
    responses: Vec<Response>,
    /// Error and reliable octaves with the equalizer last confirmed.
    error_db: Option<f32>,
    octaves: f32,
    /// That equalizer, and how many writes are confirmed.
    confirmed: Vec<Band>,
    passes: usize,
}

#[derive(Clone, Copy)]
enum Task {
    Capture { position: usize, channel: usize },
    Move(usize),
    Verify(usize),
    Delays,
    Sum { channel: usize, inverted: bool },
    Ensemble,
}

pub struct Sequence {
    device: Box<dyn DspDevice>,
    channels: Vec<Channel>,
    options: SequenceOptions,
    tasks: Vec<Task>,
    current: usize,
    /// The arrival of the current task has been found; its response comes next.
    located: Option<f32>,
    /// Energy of a pair of speakers summed with normal polarity.
    normal_sum: f32,
    log: Vec<String>,
    finished: bool,
}

fn coherent_octaves(r: &Response) -> f32 {
    let points = r
        .freqs
        .iter()
        .zip(&r.coherence)
        .filter(|(f, c)| **f >= 30.0 && **f <= 16_000.0 && **c >= 0.6)
        .count();
    points as f32 / calibra_core::analyzer::POINTS_PER_OCTAVE as f32
}

/// Where a speaker plays: within 10 dB of its own loudest trustworthy point.
fn passband(r: &Response) -> Vec<bool> {
    let smooth = calibra_core::smooth::smooth_db(
        &r.magnitude_db,
        calibra_core::analyzer::POINTS_PER_OCTAVE,
        3,
    );
    let top = smooth
        .iter()
        .zip(&r.coherence)
        .filter(|(_, c)| **c >= 0.6)
        .map(|(m, _)| *m)
        .fold(f32::MIN, f32::max);
    smooth
        .iter()
        .zip(&r.coherence)
        .map(|(m, c)| *c >= 0.6 && *m > top - 10.0)
        .collect()
}

impl Sequence {
    /// `outputs` in the order they are tuned; the first one is the reference.
    /// Everything they hold is saved to `journal` before anything is written.
    pub fn start(
        mut device: Box<dyn DspDevice>,
        outputs: Vec<OutputInfo>,
        mut options: SequenceOptions,
        journal: PathBuf,
        session: &mut Session,
    ) -> Result<Self> {
        if outputs.len() < 2 {
            bail!("choisissez au moins deux sorties");
        }
        options.positions = options.positions.clamp(1, 3);
        let mut channels = Vec::new();
        for info in outputs {
            let label = info.label;
            let key = info.key;
            let unsupported = || anyhow!("{label} : ce pilote ne permet pas la séquence");
            let muted = device.read_mute(&key)?.ok_or_else(unsupported)?;
            if muted {
                bail!("{label} est coupée sur la console : réactivez-la ou décochez-la");
            }
            let inverted = device.read_polarity(&key)?.ok_or_else(unsupported)?;
            let delay = device.read_delay(&key)?.ok_or_else(unsupported)?;
            let eq = device.read_eq(&key)?;
            if options.eq
                && let Some(reason) = eq.blocker
            {
                bail!("{label} : {reason}");
            }
            channels.push(Channel {
                original: Original {
                    output: key,
                    bands: eq.bands.clone(),
                    delay,
                    inverted,
                    muted,
                },
                label,
                confirmed: eq.bands.clone(),
                bands: eq.bands,
                delay,
                travel_ms: 0.0,
                responses: Vec::new(),
                error_db: None,
                octaves: 0.0,
                passes: 0,
            });
        }
        let saved: Vec<&Original> = channels.iter().map(|c| &c.original).collect();
        let content = serde_json::json!({ "device": device.name(), "outputs": saved });
        if let Some(dir) = journal.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&journal, serde_json::to_vec_pretty(&content)?).with_context(|| {
            format!(
                "impossible de sauvegarder les réglages dans {}",
                journal.display()
            )
        })?;

        let n = channels.len();
        let mut tasks = Vec::new();
        for position in 0..options.positions {
            if position > 0 {
                tasks.push(Task::Move(position + 1));
            }
            tasks.extend((0..n).map(|channel| Task::Capture { position, channel }));
        }
        if options.eq {
            tasks.extend((0..n).map(Task::Verify));
        }
        if options.delay {
            tasks.push(Task::Delays);
        }
        if options.polarity {
            for channel in 1..n {
                for inverted in [false, true] {
                    tasks.push(Task::Sum { channel, inverted });
                }
            }
        }
        tasks.push(Task::Ensemble);

        let mut sequence = Self {
            device,
            channels,
            options,
            tasks,
            current: 0,
            located: None,
            normal_sum: 0.0,
            log: Vec::new(),
            finished: false,
        };
        session.clear_positions();
        let prepared = sequence.prepare(session);
        sequence.or_revert(prepared)?;
        Ok(sequence)
    }

    pub fn log(&self) -> &[String] {
        &self.log
    }

    pub fn finished(&self) -> bool {
        self.finished
    }

    /// What is being done, for the screen.
    pub fn label(&self) -> String {
        let name = |i: usize| self.channels[i].label.as_str();
        let step = format!("Étape {}/{}", self.current + 1, self.tasks.len());
        match self.tasks.get(self.current) {
            Some(Task::Capture { position, channel }) => format!(
                "{step} : mesure de {}, position {}",
                name(*channel),
                position + 1
            ),
            Some(Task::Move(p)) => format!("{step} : placez le micro à la position {p}"),
            Some(Task::Verify(i)) => format!(
                "{step} : contrôle de l'EQ de {} (passe {})",
                name(*i),
                self.channels[*i].passes + 1
            ),
            Some(Task::Delays) => format!("{step} : délais"),
            Some(Task::Sum { channel, .. }) => {
                format!("{step} : polarité de {}", name(*channel))
            }
            Some(Task::Ensemble) => format!("{step} : mesure de l'ensemble"),
            None => "Séquence terminée".into(),
        }
    }

    /// Call after a few seconds of audio. On error the console is restored.
    pub fn advance(&mut self, session: &mut Session) -> Result<Progress> {
        let step = self.try_advance(session);
        self.or_revert(step)
    }

    pub fn mic_moved(&mut self, session: &mut Session) -> Result<()> {
        if !matches!(self.tasks.get(self.current), Some(Task::Move(_))) {
            return Ok(());
        }
        self.current += 1;
        let step = self.prepare(session);
        self.or_revert(step)
    }

    fn or_revert<T>(&mut self, step: Result<T>) -> Result<T> {
        step.map_err(|error| {
            self.finished = true;
            match self.revert() {
                Ok(()) => anyhow!("{error:#}. La console a été remise comme avant."),
                Err(e) => {
                    anyhow!("{error:#}. La remise en état a échoué ({e:#}) : vérifiez la console.")
                }
            }
        })
    }

    /// Puts every output back as it was before the sequence.
    pub fn revert(&mut self) -> Result<()> {
        let mut failed = None;
        for channel in &mut self.channels {
            let o = channel.original.clone();
            let d = &mut self.device;
            let mut keep = |r: Result<()>| {
                if let Err(e) = r {
                    failed.get_or_insert(e);
                }
            };
            if channel.bands.len() != o.bands.len() || self.options.eq {
                keep(d.write_bands(&o.output, &o.bands));
            }
            keep(d.write_delay(&o.output, &o.delay));
            keep(d.write_polarity(&o.output, o.inverted));
            keep(d.write_mute(&o.output, o.muted));
            channel.bands = o.bands;
            channel.delay = o.delay;
        }
        self.finished = true;
        failed.map_or(Ok(()), Err)
    }

    /// Only these channels are heard. Silences before it opens.
    fn solo(&mut self, playing: &[usize]) -> Result<()> {
        for open in [false, true] {
            for (i, c) in self.channels.iter().enumerate() {
                if playing.contains(&i) == open {
                    self.device.write_mute(&c.original.output, !open)?;
                }
            }
        }
        Ok(())
    }

    /// Sets the console up for the current task.
    fn prepare(&mut self, session: &mut Session) -> Result<()> {
        let all: Vec<usize> = (0..self.channels.len()).collect();
        loop {
            let Some(task) = self.tasks.get(self.current).copied() else {
                return Ok(());
            };
            self.located = None;
            match task {
                Task::Capture { channel, .. } => self.solo(&[channel])?,
                Task::Move(_) => self.solo(&[])?,
                Task::Verify(i) => {
                    if !self.equalize(session, i)? {
                        self.current += 1;
                        continue;
                    }
                    self.solo(&[i])?;
                }
                Task::Delays => {
                    self.align()?;
                    self.current += 1;
                    continue;
                }
                Task::Sum { channel, inverted } => {
                    if !self.overlaps(channel) {
                        if !inverted {
                            self.log.push(format!(
                                "{} : pas de recouvrement avec la référence, polarité inchangée",
                                self.channels[channel].label
                            ));
                        }
                        self.current += 1;
                        continue;
                    }
                    let c = &self.channels[channel].original;
                    self.device
                        .write_polarity(&c.output, c.inverted != inverted)?;
                    self.solo(&[0, channel])?;
                }
                Task::Ensemble => self.solo(&all)?,
            }
            session.reset_average();
            return Ok(());
        }
    }

    fn try_advance(&mut self, session: &mut Session) -> Result<Progress> {
        if self.finished {
            return Ok(Progress::Done);
        }
        let Some(task) = self.tasks.get(self.current).copied() else {
            return Ok(Progress::Done);
        };
        if let Task::Move(position) = task {
            return Ok(Progress::MoveMic(position));
        }
        // first find the arrival, which restarts the average, then measure
        let Some(arrival) = self.located else {
            let who = match task {
                Task::Capture { channel, .. } | Task::Verify(channel) => {
                    self.channels[channel].label.clone()
                }
                _ => "l'ensemble".into(),
            };
            session.find_delay().with_context(|| {
                format!("{who} : le micro ne l'entend pas (routage, niveau ou micro)")
            })?;
            self.located = Some(session.arrival_ms());
            return Ok(Progress::Wait);
        };
        let response = session.live().context("mesure indisponible")?;
        match task {
            Task::Capture { position, channel } => {
                let octaves = coherent_octaves(&response);
                if octaves < MIN_COHERENT_OCTAVES {
                    bail!(
                        "{} : mesure trop peu fiable ({octaves:.1} octave exploitable). Montez le niveau ou réduisez le bruit ambiant",
                        self.channels[channel].label
                    );
                }
                let last = position + 1 == self.options.positions;
                let error = last.then(|| session.error_db()).flatten();
                let c = &mut self.channels[channel];
                if position == 0 {
                    c.travel_ms = arrival - c.delay.ms();
                }
                if last {
                    c.error_db = error;
                    c.octaves = octaves;
                }
                c.responses.push(response);
            }
            Task::Verify(i) => {
                if self.check(session, i, coherent_octaves(&response))? {
                    // another pass was written: measure this speaker again
                    self.located = None;
                    session.reset_average();
                    return Ok(Progress::Wait);
                }
            }
            Task::Sum { channel, inverted } => self.judge(channel, inverted, &response)?,
            Task::Ensemble => {
                let octaves = coherent_octaves(&response);
                self.log
                    .push(format!("Ensemble : {octaves:.1} octaves fiables"));
            }
            Task::Move(_) | Task::Delays => {}
        }
        self.current += 1;
        self.prepare(session)?;
        if self.current < self.tasks.len() {
            return Ok(match self.tasks[self.current] {
                Task::Move(p) => Progress::MoveMic(p),
                _ => Progress::Wait,
            });
        }
        // the equalizers stay; the mutes go back to how they were
        for c in &self.channels {
            self.device
                .write_mute(&c.original.output, c.original.muted)?;
        }
        session.clear_positions();
        session.assume_console_eq(Vec::new());
        session.reset_average();
        self.finished = true;
        Ok(Progress::Done)
    }

    /// Writes the equalizer computed from all positions; false if none is needed.
    fn equalize(&mut self, session: &mut Session, i: usize) -> Result<bool> {
        session.assume_console_eq(self.channels[i].bands.clone());
        session.use_positions(self.channels[i].responses.clone());
        let proposal = session.propose(&self.device.caps());
        session.clear_positions();
        let bands = proposal.context("mesure indisponible")?.bands;
        let c = &mut self.channels[i];
        if bands.is_empty() {
            self.log
                .push(format!("{} : aucune correction d'EQ", c.label));
            return Ok(false);
        }
        self.device.write_bands(&c.original.output, &bands)?;
        c.bands = self.device.read_eq(&c.original.output)?.bands;
        session.assume_console_eq(c.bands.clone());
        Ok(true)
    }

    /// Keeps the new equalizer only if a trustworthy measurement does not find
    /// it worse, then writes a further pass while that helps: `true` if so.
    fn check(&mut self, session: &mut Session, i: usize, octaves: f32) -> Result<bool> {
        let trusted = octaves >= self.channels[i].octaves * KEPT_COHERENCE;
        let after = session.error_db().filter(|_| trusted);
        let c = &mut self.channels[i];
        let before = c.error_db;
        let Some((before, after)) = before.zip(after).filter(|(b, a)| *a <= b + PROGRESS_DB) else {
            let kept = c.confirmed.clone();
            self.device.write_bands(&c.original.output, &kept)?;
            c.bands = kept;
            let why = if trusted {
                "la mesure de contrôle ne confirme pas de progrès"
            } else {
                "la mesure de contrôle n'est pas fiable"
            };
            self.log.push(match (c.passes, c.error_db) {
                (0, _) | (_, None) => format!("{} : EQ retiré, {why}", c.label),
                (n, Some(error)) => format!(
                    "{} : EQ appliqué en {n} passe(s), écart {error:.1} dB (passe suivante retirée : {why})",
                    c.label
                ),
            });
            return Ok(false);
        };
        c.confirmed = c.bands.clone();
        c.error_db = Some(after);
        c.passes += 1;
        let first = c.passes == 1;
        // with several positions, one position alone cannot refine their average
        if self.options.positions == 1
            && c.passes < MAX_ROUNDS
            && after <= before - PROGRESS_DB
            && after > GOOD_DB
        {
            session.assume_console_eq(c.bands.clone());
            let proposal = session
                .propose(&self.device.caps())
                .context("mesure indisponible")?;
            if difference(&proposal.bands, &c.bands, session.sample_rate()) >= CONVERGED_DB {
                self.device
                    .write_bands(&c.original.output, &proposal.bands)?;
                c.bands = self.device.read_eq(&c.original.output)?.bands;
                session.assume_console_eq(c.bands.clone());
                if first {
                    self.log.push(format!(
                        "{} : écart {before:.1} → {after:.1} dB, on affine",
                        c.label
                    ));
                }
                return Ok(true);
            }
        }
        let start = if first {
            format!("{before:.1} → ")
        } else {
            String::new()
        };
        self.log.push(format!(
            "{} : EQ appliqué en {} passe(s), écart {start}{after:.1} dB",
            c.label, c.passes
        ));
        Ok(false)
    }

    /// Delays every speaker to arrive with the farthest one.
    fn align(&mut self) -> Result<()> {
        let farthest = self
            .channels
            .iter()
            .map(|c| c.travel_ms)
            .fold(f32::MIN, f32::max);
        let (shortest, longest) = self.device.delay_range_ms();
        // check them all before writing any
        if let Some(c) = self
            .channels
            .iter()
            .find(|c| farthest - c.travel_ms > longest)
        {
            bail!("{} : il faudrait plus de {longest:.0} ms de délai", c.label);
        }
        for c in &mut self.channels {
            let ms = farthest - c.travel_ms;
            c.delay = if ms < NOTHING_MS {
                OutputDelay {
                    on: false,
                    ..c.delay
                }
            } else {
                OutputDelay {
                    on: true,
                    unit: DelayUnit::Milliseconds,
                    value: (ms.clamp(shortest, longest) * 10.0).round() / 10.0,
                }
            };
            self.device.write_delay(&c.original.output, &c.delay)?;
            self.log
                .push(format!("{} : délai {:.1} ms", c.label, c.delay.ms()));
        }
        Ok(())
    }

    fn overlap(&self, channel: usize) -> Vec<bool> {
        let band = |i: usize| {
            self.channels[i]
                .responses
                .first()
                .map(passband)
                .unwrap_or_default()
        };
        band(0)
            .iter()
            .zip(band(channel))
            .map(|(a, b)| *a && b)
            .collect()
    }

    fn overlaps(&self, channel: usize) -> bool {
        self.overlap(channel).iter().filter(|x| **x).count() >= MIN_OVERLAP
    }

    fn judge(&mut self, channel: usize, inverted: bool, sum: &Response) -> Result<()> {
        let energy: f32 = sum
            .magnitude_db
            .iter()
            .zip(self.overlap(channel))
            .filter(|(_, shared)| *shared)
            .map(|(m, _)| 10f32.powf(m / 10.0))
            .sum();
        if !inverted {
            self.normal_sum = energy;
            return Ok(());
        }
        let c = &self.channels[channel];
        let flip = energy > self.normal_sum * INVERT_GAIN;
        self.device
            .write_polarity(&c.original.output, c.original.inverted != flip)?;
        self.log.push(format!(
            "{} : polarité {}",
            c.label,
            if flip { "inversée" } else { "conservée" }
        ));
        Ok(())
    }
}
