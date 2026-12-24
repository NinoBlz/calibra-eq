//! Time alignment: delay one output so that its speaker reaches the microphone
//! together with a reference speaker. Each is measured playing alone.
use crate::Session;
use anyhow::{Context, Result, anyhow, bail};
use calibra_device::{DelayUnit, DspDevice, OutputDelay};
use std::path::PathBuf;

/// A correction smaller than this leaves the delay switched off.
const NOTHING_MS: f32 = 0.25;

pub struct Aligner {
    device: Box<dyn DspDevice>,
    output: String,
    current: OutputDelay,
    /// What the output held before the first write.
    backup: Option<OutputDelay>,
    reference_ms: Option<f32>,
    target_ms: Option<f32>,
    journal: PathBuf,
}

fn arrival(session: &mut Session) -> Result<f32> {
    session
        .find_delay()
        .context("arrivée introuvable : le micro reçoit-il l'enceinte ? Attendez 3 s et réessayez.")?;
    Ok(session.arrival_ms())
}

impl Aligner {
    /// `journal` is where the original delay is saved before any write.
    pub fn open(mut device: Box<dyn DspDevice>, output: &str, journal: PathBuf) -> Result<Self> {
        let current = device
            .read_delay(output)?
            .context("ce pilote ne règle pas encore le délai de sortie")?;
        Ok(Self {
            device,
            output: output.to_string(),
            current,
            backup: None,
            reference_ms: None,
            target_ms: None,
            journal,
        })
    }

    pub fn output(&self) -> &str {
        &self.output
    }

    pub fn current_ms(&self) -> f32 {
        self.current.ms()
    }

    pub fn reference_ms(&self) -> Option<f32> {
        self.reference_ms
    }

    pub fn target_ms(&self) -> Option<f32> {
        self.target_ms
    }

    pub fn can_restore(&self) -> bool {
        self.backup.is_some()
    }

    /// Only the reference speaker is playing.
    pub fn measure_reference(&mut self, session: &mut Session) -> Result<()> {
        self.target_ms = None;
        self.reference_ms = Some(arrival(session)?);
        Ok(())
    }

    /// Only the speaker fed by this output is playing.
    pub fn measure_target(&mut self, session: &mut Session) -> Result<()> {
        if self.reference_ms.is_none() {
            bail!("mesurez d'abord l'enceinte de référence");
        }
        self.target_ms = Some(arrival(session)?);
        Ok(())
    }

    /// The delay this output should have, once both speakers are measured.
    pub fn proposal(&self) -> Option<Result<f32, String>> {
        let new = self.current.ms() + (self.reference_ms? - self.target_ms?);
        let (_, longest) = self.device.delay_range_ms();
        Some(if new < -NOTHING_MS {
            Err(format!(
                "Cette enceinte arrive {:.2} ms après la référence : retardez plutôt l'autre.",
                -new
            ))
        } else if new > longest {
            Err(format!(
                "Il faudrait {new:.0} ms, au-delà des {longest:.0} ms possibles."
            ))
        } else {
            Ok(new.max(0.0))
        })
    }

    pub fn apply(&mut self, session: &mut Session) -> Result<()> {
        let new = self
            .proposal()
            .context("mesurez la référence puis l'enceinte à aligner")?
            .map_err(|e| anyhow!(e))?;
        let held = self
            .device
            .read_delay(&self.output)?
            .context("délai illisible")?;
        if held != self.current {
            self.current = held;
            self.target_ms = None;
            bail!("Le délai a changé sur la console : mesurez de nouveau l'enceinte à aligner.");
        }
        let wanted = if new < NOTHING_MS {
            OutputDelay { on: false, ..held }
        } else {
            let (shortest, longest) = self.device.delay_range_ms();
            OutputDelay {
                on: true,
                unit: DelayUnit::Milliseconds,
                // the consoles work in tenths of a millisecond
                value: (new.clamp(shortest, longest) * 10.0).round() / 10.0,
            }
        };
        if self.backup.is_none() {
            self.save(&held)?;
            self.backup = Some(held);
        }
        let written = self.device.write_delay(&self.output, &wanted);
        if let Err(error) = written {
            return Err(match self.device.write_delay(&self.output, &held) {
                Ok(()) => anyhow!("écriture échouée, délai précédent remis : {error}"),
                Err(e) => anyhow!(
                    "écriture échouée ({error}) et retour arrière impossible ({e}). Vérifiez la console."
                ),
            });
        }
        self.moved(session, wanted);
        Ok(())
    }

    /// Puts back what the output held before the first `apply`.
    pub fn restore(&mut self) -> Result<()> {
        let backup = self.backup.context("rien à annuler")?;
        self.device.write_delay(&self.output, &backup)?;
        self.current = backup;
        self.target_ms = None;
        Ok(())
    }

    fn moved(&mut self, session: &mut Session, now: OutputDelay) {
        self.current = now;
        self.target_ms = None;
        // what was measured so far no longer arrives at the same time
        session.reset_average();
        session.clear_positions();
    }

    fn save(&self, delay: &OutputDelay) -> Result<()> {
        let content = serde_json::json!({ "device": self.device.name(), "output": self.output, "delay": delay });
        if let Some(dir) = self.journal.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&self.journal, serde_json::to_vec_pretty(&content)?).with_context(|| {
            format!(
                "impossible de sauvegarder le délai d'origine dans {}",
                self.journal.display()
            )
        })
    }
}
