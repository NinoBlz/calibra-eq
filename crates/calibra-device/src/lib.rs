//! What every console or amplifier driver offers to the rest of the application.
use anyhow::{Result, bail};
use calibra_solver::{Band, EqCaps};
use serde::{Deserialize, Serialize};

/// An output whose equalizer can be corrected.
#[derive(Clone, Debug, Serialize)]
pub struct OutputInfo {
    pub key: String,
    pub label: String,
}

/// The part of an output equalizer that the application manages.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EqState {
    pub bands: Vec<Band>,
    /// How many bands the application may write on this output.
    pub slots: usize,
    /// Why this equalizer must not be written right now, if it must not.
    pub blocker: Option<String>,
}

/// Assumed by consoles that express a delay as a distance.
const SPEED_OF_SOUND_M_S: f32 = 343.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum DelayUnit {
    Milliseconds,
    Meters,
    Feet,
    /// Samples at 48 kHz.
    Samples,
}

/// An output delay as the device holds it, so that it can be put back exactly.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutputDelay {
    pub on: bool,
    pub unit: DelayUnit,
    pub value: f32,
}

impl OutputDelay {
    /// The time actually added to the signal.
    pub fn ms(&self) -> f32 {
        if !self.on {
            return 0.0;
        }
        match self.unit {
            DelayUnit::Milliseconds => self.value,
            DelayUnit::Meters => self.value / SPEED_OF_SOUND_M_S * 1000.0,
            DelayUnit::Feet => self.value * 0.3048 / SPEED_OF_SOUND_M_S * 1000.0,
            DelayUnit::Samples => self.value / 48.0,
        }
    }
}

pub trait DspDevice: Send {
    fn name(&self) -> String;
    fn outputs(&mut self) -> Result<Vec<OutputInfo>>;
    fn caps(&self) -> EqCaps;
    fn read_eq(&mut self, output: &str) -> Result<EqState>;
    /// Replaces the managed bands. Bands beyond `bands.len()` are flattened.
    fn write_bands(&mut self, output: &str, bands: &[Band]) -> Result<()>;
    /// `None` when the driver cannot silence this output.
    fn read_mute(&mut self, _output: &str) -> Result<Option<bool>> {
        Ok(None)
    }
    fn write_mute(&mut self, _output: &str, _muted: bool) -> Result<()> {
        bail!("ce pilote ne coupe pas les sorties")
    }
    /// Whether the output's polarity is inverted; `None` when the driver cannot set it.
    fn read_polarity(&mut self, _output: &str) -> Result<Option<bool>> {
        Ok(None)
    }
    fn write_polarity(&mut self, _output: &str, _inverted: bool) -> Result<()> {
        bail!("ce pilote ne règle pas la polarité")
    }
    /// `None` when the driver cannot set this output's delay.
    fn read_delay(&mut self, _output: &str) -> Result<Option<OutputDelay>> {
        Ok(None)
    }
    /// (shortest, longest) delay in ms that can be switched on.
    fn delay_range_ms(&self) -> (f32, f32) {
        (0.0, 0.0)
    }
    fn write_delay(&mut self, _output: &str, _delay: &OutputDelay) -> Result<()> {
        bail!("ce pilote ne règle pas le délai")
    }
}
