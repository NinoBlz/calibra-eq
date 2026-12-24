//! Behringer Wing driver over its native protocol (TCP 2222), through libwing.
//! Only ever tested against the fake console in `tests/`, never a real Wing.
pub mod ids;

use anyhow::{Context, Result, anyhow, bail};
use calibra_device::{DelayUnit, DspDevice, EqState, OutputDelay, OutputInfo};
use calibra_solver::{Band, EqCaps};
use ids::{OUTPUTS, Output};
use libwing::{WingConsole, WingNodeData, WingResponse};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const ANSWER_TIMEOUT: Duration = Duration::from_millis(1500);
/// The console needs a moment to change a delay's unit before taking a value.
const UNIT_CHANGE: Duration = Duration::from_millis(100);
const DELAY_UNITS: [(&str, DelayUnit); 4] = [
    ("MS", DelayUnit::Milliseconds),
    ("M", DelayUnit::Meters),
    ("FT", DelayUnit::Feet),
    ("SMP", DelayUnit::Samples),
];

/// Consoles that answered on the local network: (address, name and model).
pub fn discover() -> Result<Vec<(String, String)>> {
    Ok(WingConsole::scan(false)?
        .into_iter()
        .map(|d| {
            (
                d.ip,
                format!("{} ({}, firmware {})", d.name, d.model, d.firmware),
            )
        })
        .collect())
}

enum Message {
    Data(i32, WingNodeData),
    End,
}

pub struct WingDevice {
    address: String,
    console: WingConsole,
    messages: Receiver<Message>,
}

impl WingDevice {
    pub fn connect(address: &str) -> Result<Self> {
        // libwing can block for a long time: connect and read on their own threads.
        let (connected_tx, connected_rx) = channel();
        let host = address.to_string();
        std::thread::spawn(move || {
            let _ = connected_tx.send(WingConsole::connect(Some(&host)));
        });
        let console = connected_rx
            .recv_timeout(CONNECT_TIMEOUT)
            .map_err(|_| anyhow!("la Wing ne répond pas à l'adresse {address}"))?
            .map_err(|e| anyhow!("connexion à la Wing ({address}) impossible : {e}"))?;
        let (tx, messages) = channel();
        let mut reader = console.clone();
        std::thread::spawn(move || {
            while let Ok(response) = reader.read() {
                let message = match response {
                    WingResponse::NodeData(id, data) => Message::Data(id, data),
                    WingResponse::RequestEnd => Message::End,
                    WingResponse::NodeDef(_) => continue,
                };
                if tx.send(message).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            address: address.to_string(),
            console,
            messages,
        })
    }

    fn get(&mut self, id: i32) -> Result<WingNodeData> {
        while self.messages.try_recv().is_ok() {}
        self.console
            .request_node_data(id)
            .map_err(|e| anyhow!("liaison avec la Wing perdue : {e}"))?;
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        let mut value = None;
        loop {
            match self
                .messages
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(Message::Data(i, data)) if i == id => value = Some(data),
                Ok(Message::End) if value.is_some() => break,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        value.context("la Wing n'a pas répondu")
    }

    /// Sets an on/off parameter and checks the console took it.
    fn switch(&mut self, id: i32, on: bool, what: &str) -> Result<()> {
        self.console
            .set_int(id, i32::from(on))
            .map_err(|e| anyhow!("écriture vers la Wing impossible : {e}"))?;
        if (self.number(id)? >= 0.5) != on {
            bail!("la Wing n'a pas pris {what}");
        }
        Ok(())
    }

    fn number(&mut self, id: i32) -> Result<f32> {
        let data = self.get(id)?;
        if data.has_float() {
            Ok(data.get_float())
        } else {
            data.get_string()
                .parse()
                .context("valeur inattendue reçue de la Wing")
        }
    }

    fn set(&mut self, id: i32, value: f32) -> Result<()> {
        // libwing does not escape the protocol's 0xDF byte inside values, so
        // move to the nearest number that does not contain it.
        let mut bits = value.to_bits();
        while bits.to_be_bytes().contains(&0xdf) {
            bits -= 1;
        }
        self.console
            .set_float(id, f32::from_bits(bits))
            .map_err(|e| anyhow!("écriture vers la Wing impossible : {e}"))
    }

    fn blocker(&mut self, output: &Output) -> Result<Option<String>> {
        if self.number(output.on)? < 0.5 {
            return Ok(Some(
                "L'EQ de cette sortie est désactivé sur la console : activez-le.".into(),
            ));
        }
        let model = self.get(output.model)?.get_string();
        if model != "STD" {
            return Ok(Some(format!(
                "Le modèle d'EQ est « {model} » : choisissez « STD » (Wing EQ) sur la console."
            )));
        }
        let mix = self.number(output.mix)?;
        if (mix - 100.0).abs() > 0.5 {
            return Ok(Some(format!(
                "Le mix de l'EQ est à {mix:.0} % : remettez-le à 100 %."
            )));
        }
        Ok(None)
    }

    fn bands(&mut self, output: &Output) -> Result<Vec<Band>> {
        output
            .bands
            .iter()
            .map(|[g, f, q]| {
                Ok(Band {
                    gain_db: self.number(*g)?,
                    freq: self.number(*f)?,
                    q: self.number(*q)?,
                })
            })
            .collect()
    }
}

fn find(key: &str) -> Result<&'static Output> {
    OUTPUTS
        .iter()
        .find(|o| o.key == key)
        .with_context(|| format!("sortie inconnue : {key}"))
}

impl DspDevice for WingDevice {
    fn name(&self) -> String {
        format!("Behringer Wing ({})", self.address)
    }

    fn outputs(&mut self) -> Result<Vec<OutputInfo>> {
        OUTPUTS
            .iter()
            .map(|o| {
                let base = match o.key.strip_prefix("main") {
                    Some(n) => format!("Main {n}"),
                    None => format!("Matrice {}", o.key.trim_start_matches("mtx")),
                };
                let name = self.get(o.name)?.get_string();
                let label = if name.is_empty() {
                    base
                } else {
                    format!("{base} · {name}")
                };
                Ok(OutputInfo {
                    key: o.key.to_string(),
                    label,
                })
            })
            .collect()
    }

    fn caps(&self) -> EqCaps {
        EqCaps {
            min_q: 0.442,
            ..EqCaps::wing()
        }
    }

    fn read_eq(&mut self, output: &str) -> Result<EqState> {
        let o = find(output)?;
        Ok(EqState {
            blocker: self.blocker(o)?,
            bands: self.bands(o)?,
            slots: o.bands.len(),
        })
    }

    fn read_mute(&mut self, output: &str) -> Result<Option<bool>> {
        let id = find(output)?.mute;
        Ok(Some(self.number(id)? >= 0.5))
    }

    fn write_mute(&mut self, output: &str, muted: bool) -> Result<()> {
        let id = find(output)?.mute;
        self.switch(id, muted, "la coupure")
    }

    fn read_polarity(&mut self, output: &str) -> Result<Option<bool>> {
        let id = find(output)?.invert;
        Ok(Some(self.number(id)? >= 0.5))
    }

    fn write_polarity(&mut self, output: &str, inverted: bool) -> Result<()> {
        let id = find(output)?.invert;
        self.switch(id, inverted, "la polarité")
    }

    fn read_delay(&mut self, output: &str) -> Result<Option<OutputDelay>> {
        let [on, unit, value] = find(output)?.delay;
        let text = self.get(unit)?.get_string();
        let unit = DELAY_UNITS
            .iter()
            .find(|u| u.0 == text)
            .map(|u| u.1)
            .with_context(|| format!("unité de délai inconnue reçue de la Wing : « {text} »"))?;
        Ok(Some(OutputDelay {
            on: self.number(on)? >= 0.5,
            unit,
            value: self.number(value)?,
        }))
    }

    fn delay_range_ms(&self) -> (f32, f32) {
        (0.5, 500.0)
    }

    fn write_delay(&mut self, output: &str, delay: &OutputDelay) -> Result<()> {
        let [on, unit, value] = find(output)?.delay;
        let name = DELAY_UNITS
            .iter()
            .find(|u| u.1 == delay.unit)
            .map(|u| u.0)
            .context("unité de délai inconnue")?;
        let lost = |e| anyhow!("écriture vers la Wing impossible : {e}");
        // switch off first, switch on last: never play through a half-set delay
        let new_unit = self.get(unit)?.get_string() != name;
        if !delay.on || new_unit {
            self.console.set_int(on, 0).map_err(lost)?;
        }
        if new_unit {
            self.console.set_string(unit, name).map_err(lost)?;
            std::thread::sleep(UNIT_CHANGE);
        }
        self.set(value, delay.value)?;
        if delay.on {
            self.console.set_int(on, 1).map_err(lost)?;
        }
        let read = self.read_delay(output)?.context("délai illisible")?;
        if read.on != delay.on || read.unit != delay.unit || (read.value - delay.value).abs() > 0.06
        {
            bail!("la relecture du délai ne correspond pas à ce qui a été envoyé à la Wing");
        }
        Ok(())
    }

    fn write_bands(&mut self, output: &str, bands: &[Band]) -> Result<()> {
        let o = find(output)?;
        if let Some(reason) = self.blocker(o)? {
            bail!("{reason}");
        }
        if bands.len() > o.bands.len() {
            bail!("trop de bandes pour la Wing");
        }
        let caps = self.caps();
        let wanted: Vec<Option<Band>> = (0..o.bands.len())
            .map(|i| {
                bands.get(i).map(|b| Band {
                    freq: b.freq.clamp(20.0, 20_000.0),
                    // cuts and boosts both stay within what the application allows
                    gain_db: b.gain_db.clamp(caps.min_gain_db, caps.max_gain_db),
                    q: b.q.clamp(caps.min_q, caps.max_q),
                })
            })
            .collect();
        for ([g, f, q], band) in o.bands.iter().zip(&wanted) {
            match band {
                Some(b) => {
                    self.set(*q, b.q)?;
                    self.set(*f, b.freq)?;
                    self.set(*g, b.gain_db)?;
                }
                None => self.set(*g, 0.0)?,
            }
        }
        // Read everything back: the console may refuse or round a value.
        for (read, band) in self.bands(o)?.iter().zip(&wanted) {
            let taken = match band {
                Some(b) => {
                    (read.gain_db - b.gain_db).abs() <= 0.15
                        && (read.freq / b.freq - 1.0).abs() <= 0.015
                        && (read.q / b.q - 1.0).abs() <= 0.04
                }
                None => read.gain_db.abs() <= 0.15,
            };
            if !taken {
                bail!("la relecture ne correspond pas à ce qui a été envoyé à la Wing");
            }
        }
        Ok(())
    }
}
