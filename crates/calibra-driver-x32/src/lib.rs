//! Behringer X32 / Midas M32 driver: OSC over UDP (port 10023), written from
//! P.-G. Maillot's description of the protocol. Only the bell (PEQ) bands of the
//! main and matrix equalizers are ever written; cuts and shelves are left alone.
//! Only ever tested against the fake console in `tests/`, never a real one.
use anyhow::{Context, Result, anyhow, bail};
use calibra_device::{DspDevice, EqState, OutputInfo};
use calibra_solver::{Band, EqCaps};
use rosc::{OscMessage, OscPacket, OscType};
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

const PORT: u16 = 10023;
const PEQ: i32 = 2;
const BANDS: usize = 6;
/// UDP loses datagrams: a question is asked again before giving up.
const ATTEMPTS: usize = 4;
const ANSWER_TIMEOUT: Duration = Duration::from_millis(300);
const DISCOVERY_TIME: Duration = Duration::from_millis(800);

/// (key, OSC prefix, name shown to the user)
const OUTPUTS: [(&str, &str, &str); 8] = [
    ("st", "/main/st", "Main stéréo"),
    ("mono", "/main/m", "Main mono"),
    ("mtx1", "/mtx/01", "Matrice 1"),
    ("mtx2", "/mtx/02", "Matrice 2"),
    ("mtx3", "/mtx/03", "Matrice 3"),
    ("mtx4", "/mtx/04", "Matrice 4"),
    ("mtx5", "/mtx/05", "Matrice 5"),
    ("mtx6", "/mtx/06", "Matrice 6"),
];

/// The console's controls run from 0.0 to 1.0 in a fixed number of steps.
#[derive(Clone, Copy)]
struct Scale {
    at_zero: f32,
    at_one: f32,
    logarithmic: bool,
    steps: f32,
}

const FREQ: Scale = Scale {
    at_zero: 20.0,
    at_one: 20_000.0,
    logarithmic: true,
    steps: 200.0,
};
const GAIN: Scale = Scale {
    at_zero: -15.0,
    at_one: 15.0,
    logarithmic: false,
    steps: 120.0,
};
/// Inverted: the control at zero is the narrowest filter.
const Q: Scale = Scale {
    at_zero: 10.0,
    at_one: 0.3,
    logarithmic: true,
    steps: 71.0,
};

impl Scale {
    fn position(&self, value: f32) -> f32 {
        let p = if self.logarithmic {
            (value / self.at_zero).ln() / (self.at_one / self.at_zero).ln()
        } else {
            (value - self.at_zero) / (self.at_one - self.at_zero)
        };
        (p.clamp(0.0, 1.0) * self.steps).round() / self.steps
    }

    fn value(&self, position: f32) -> f32 {
        if self.logarithmic {
            self.at_zero * (self.at_one / self.at_zero).powf(position)
        } else {
            self.at_zero + position * (self.at_one - self.at_zero)
        }
    }
}

fn packet(address: &str, args: Vec<OscType>) -> Result<Vec<u8>> {
    rosc::encoder::encode(&OscPacket::Message(OscMessage {
        addr: address.to_string(),
        args,
    }))
    .map_err(|e| anyhow!("message OSC impossible à construire : {e}"))
}

fn decode(datagram: &[u8]) -> Option<OscMessage> {
    match rosc::decoder::decode_udp(datagram) {
        Ok((_, OscPacket::Message(m))) => Some(m),
        _ => None,
    }
}

fn text(arg: Option<&OscType>) -> String {
    match arg {
        Some(OscType::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// Consoles that answered on the local network: (address, name and model).
pub fn discover() -> Result<Vec<(String, String)>> {
    discover_at(SocketAddr::from(([255, 255, 255, 255], PORT)))
}

pub fn discover_at(target: SocketAddr) -> Result<Vec<(String, String)>> {
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.set_broadcast(true)?;
    socket.send_to(&packet("/xinfo", Vec::new())?, target)?;
    let deadline = Instant::now() + DISCOVERY_TIME;
    let mut found: Vec<(String, String)> = Vec::new();
    let mut buffer = [0u8; 1024];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        socket.set_read_timeout(Some(left))?;
        let Ok((n, from)) = socket.recv_from(&mut buffer) else {
            break;
        };
        let Some(m) = decode(&buffer[..n]).filter(|m| m.addr == "/xinfo") else {
            continue;
        };
        let ip = from.ip().to_string();
        if found.iter().all(|(known, _)| *known != ip) {
            let label = format!(
                "{} ({}, firmware {})",
                text(m.args.get(1)),
                text(m.args.get(2)),
                text(m.args.get(3))
            );
            found.push((ip, label));
        }
    }
    Ok(found)
}

pub struct X32Device {
    address: String,
    socket: UdpSocket,
}

impl X32Device {
    /// `address` is the console's IP, with an optional `:port`.
    pub fn connect(address: &str) -> Result<Self> {
        let target = address
            .to_socket_addrs()
            .or_else(|_| (address, PORT).to_socket_addrs())
            .ok()
            .and_then(|mut a| a.next())
            .with_context(|| format!("adresse de console invalide : {address}"))?;
        let socket = UdpSocket::bind("0.0.0.0:0")?;
        socket.connect(target)?;
        let mut device = Self {
            address: address.to_string(),
            socket,
        };
        device
            .query("/xinfo")
            .with_context(|| format!("la X32 ne répond pas à l'adresse {address}"))?;
        Ok(device)
    }

    fn send(&self, address: &str, args: Vec<OscType>) -> Result<()> {
        self.socket
            .send(&packet(address, args)?)
            .context("envoi vers la console impossible")?;
        Ok(())
    }

    fn query(&mut self, address: &str) -> Result<Vec<OscType>> {
        let mut buffer = [0u8; 1024];
        // forget late answers to earlier questions
        self.socket.set_nonblocking(true)?;
        while self.socket.recv(&mut buffer).is_ok() {}
        self.socket.set_nonblocking(false)?;
        for _ in 0..ATTEMPTS {
            self.send(address, Vec::new())?;
            let deadline = Instant::now() + ANSWER_TIMEOUT;
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                self.socket.set_read_timeout(Some(left))?;
                let Ok(n) = self.socket.recv(&mut buffer) else {
                    // e.g. nothing listens there yet: wait out the delay
                    std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                    break;
                };
                if let Some(m) = decode(&buffer[..n]).filter(|m| m.addr == address) {
                    return Ok(m.args);
                }
            }
        }
        bail!("la console n'a pas répondu ({address})")
    }

    fn int(&mut self, address: &str) -> Result<i32> {
        match self.query(address)?.first() {
            Some(OscType::Int(v)) => Ok(*v),
            other => bail!("valeur inattendue reçue de la console : {other:?}"),
        }
    }

    fn float(&mut self, address: &str) -> Result<f32> {
        match self.query(address)?.first() {
            Some(OscType::Float(v)) => Ok(*v),
            other => bail!("valeur inattendue reçue de la console : {other:?}"),
        }
    }

    /// The numbers (1 to 6) of the bands set to bell.
    fn bells(&mut self, prefix: &str) -> Result<Vec<usize>> {
        let mut bells = Vec::new();
        for n in 1..=BANDS {
            if self.int(&format!("{prefix}/eq/{n}/type"))? == PEQ {
                bells.push(n);
            }
        }
        Ok(bells)
    }

    fn blocker(&mut self, prefix: &str, bells: &[usize]) -> Result<Option<String>> {
        if self.int(&format!("{prefix}/eq/on"))? == 0 {
            return Ok(Some(
                "L'EQ de cette sortie est désactivé sur la console : activez-le.".into(),
            ));
        }
        if bells.is_empty() {
            return Ok(Some(
                "Aucune bande PEQ sur cette sortie : réglez au moins une bande sur « PEQ ».".into(),
            ));
        }
        Ok(None)
    }
}

fn prefix(key: &str) -> Result<&'static str> {
    OUTPUTS
        .iter()
        .find(|o| o.0 == key)
        .map(|o| o.1)
        .with_context(|| format!("sortie inconnue : {key}"))
}

impl DspDevice for X32Device {
    fn name(&self) -> String {
        format!("X32 / M32 ({})", self.address)
    }

    fn outputs(&mut self) -> Result<Vec<OutputInfo>> {
        OUTPUTS
            .iter()
            .map(|(key, prefix, base)| {
                let name = text(self.query(&format!("{prefix}/config/name"))?.first());
                let label = if name.is_empty() {
                    base.to_string()
                } else {
                    format!("{base} · {name}")
                };
                Ok(OutputInfo {
                    key: key.to_string(),
                    label,
                })
            })
            .collect()
    }

    fn caps(&self) -> EqCaps {
        EqCaps {
            min_q: 0.3,
            max_q: 10.0,
            ..EqCaps::wing()
        }
    }

    fn read_eq(&mut self, output: &str) -> Result<EqState> {
        let prefix = prefix(output)?;
        let bells = self.bells(prefix)?;
        let blocker = self.blocker(prefix, &bells)?;
        let bands = bells
            .iter()
            .map(|n| {
                let band = format!("{prefix}/eq/{n}");
                Ok(Band {
                    freq: FREQ.value(self.float(&format!("{band}/f"))?),
                    gain_db: GAIN.value(self.float(&format!("{band}/g"))?),
                    q: Q.value(self.float(&format!("{band}/q"))?),
                })
            })
            .collect::<Result<_>>()?;
        Ok(EqState {
            bands,
            slots: bells.len(),
            blocker,
        })
    }

    fn write_bands(&mut self, output: &str, bands: &[Band]) -> Result<()> {
        let prefix = prefix(output)?;
        let bells = self.bells(prefix)?;
        if let Some(reason) = self.blocker(prefix, &bells)? {
            bail!("{reason}");
        }
        if bands.len() > bells.len() {
            bail!(
                "{} filtres à écrire mais seulement {} bandes PEQ sur cette sortie",
                bands.len(),
                bells.len()
            );
        }
        let mut wanted = Vec::new();
        for (i, n) in bells.iter().enumerate() {
            let band = format!("{prefix}/eq/{n}");
            match bands.get(i) {
                Some(b) => wanted.extend([
                    (format!("{band}/f"), FREQ.position(b.freq)),
                    (format!("{band}/q"), Q.position(b.q)),
                    (format!("{band}/g"), GAIN.position(b.gain_db)),
                ]),
                // unused bells are flattened
                None => wanted.push((format!("{band}/g"), GAIN.position(0.0))),
            }
        }
        // The console does not acknowledge writes: read back, send again.
        for _ in 0..ATTEMPTS {
            let mut wrong = Vec::new();
            for (address, position) in &wanted {
                if (self.float(address)? - position).abs() > 0.003 {
                    wrong.push((address.clone(), *position));
                }
            }
            if wrong.is_empty() {
                return Ok(());
            }
            for (address, position) in wrong {
                self.send(&address, vec![OscType::Float(position)])?;
            }
        }
        bail!("la console n'a pas pris les réglages (relecture différente)")
    }
}
