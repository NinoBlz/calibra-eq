//! Sound levels and spectrum at the microphone, in dB SPL once calibrated.
use crate::Session;
use calibra_core::level::{Meter, Reading, Weighting};

/// Quieter than this there is no calibrator on the microphone.
const QUIETEST_CALIBRATION_DBFS: f32 = -80.0;

#[derive(Clone, serde::Serialize)]
pub struct Sound {
    /// Whether the figures are dB SPL (otherwise dB below full scale).
    pub calibrated: bool,
    pub a: Reading,
    pub c: Reading,
    pub z: Reading,
    /// (center frequency, level) per third of an octave.
    pub bands: Vec<(f32, f32)>,
    pub leq_seconds: f32,
}

impl Session {
    pub fn sound(&self) -> Option<Sound> {
        let offset = self.spl_offset.unwrap_or(0.0);
        let reading = |w| {
            self.meter.reading(w).map(|r| Reading {
                fast: r.fast + offset,
                slow: r.slow + offset,
                leq: r.leq + offset,
                max: r.max + offset,
            })
        };
        Some(Sound {
            calibrated: self.spl_offset.is_some(),
            a: reading(Weighting::A)?,
            c: reading(Weighting::C)?,
            z: reading(Weighting::Z)?,
            bands: self
                .meter
                .bands()
                .into_iter()
                .map(|(f, db)| (f, db + offset))
                .collect(),
            leq_seconds: self.meter.leq_seconds(),
        })
    }

    /// The microphone is hearing `reference_db` dB SPL right now (calibrator
    /// or sound level meter). Returns the offset to keep for this input.
    pub fn calibrate_spl(&mut self, reference_db: f32) -> Result<f32, String> {
        if !(40.0..=140.0).contains(&reference_db) {
            return Err("Niveau de référence attendu entre 40 et 140 dB.".into());
        }
        if self.levels.mic_clipped {
            return Err("Le micro sature : baissez le gain du préampli.".into());
        }
        let heard = self
            .meter
            .reading(Weighting::Z)
            .map(|r| r.slow)
            .filter(|db| *db > QUIETEST_CALIBRATION_DBFS)
            .ok_or("Le micro ne reçoit presque rien : démarrez l'écoute avec le calibreur.")?;
        let offset = reference_db - heard;
        self.spl_offset = Some(offset);
        self.meter.reset_leq();
        Ok(offset)
    }

    pub fn set_spl_offset(&mut self, offset: Option<f32>) {
        self.spl_offset = offset;
    }

    pub fn reset_leq(&mut self) {
        self.meter.reset_leq();
    }

    /// Forgets everything the meter has heard.
    pub fn reset_meter(&mut self) {
        self.meter = Meter::new(self.sample_rate);
    }
}
