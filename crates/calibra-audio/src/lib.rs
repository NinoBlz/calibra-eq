//! Plays the test noise and captures microphone and reference with the sound card.
use anyhow::{Context, Result, anyhow, bail};
use calibra_core::signal::PinkNoise;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ringbuf::HeapRb;
use ringbuf::traits::{Consumer, Producer, Split};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Loudest noise the application can ever ask for.
pub const MAX_LEVEL_DB: f32 = -6.0;
const FADE_SECONDS: f32 = 2.0;

pub fn level_to_gain(db: f32) -> f32 {
    10f32.powf(db.min(MAX_LEVEL_DB) / 20.0)
}

/// Pink noise on one output channel, with a progressive level change.
pub struct Generator {
    noise: PinkNoise,
    channel: usize,
    gain: f32,
    target: Arc<AtomicU32>,
    step: f32,
}

impl Generator {
    pub fn new(sample_rate: u32, channel: usize, gain: f32) -> Self {
        Self {
            noise: PinkNoise::new(1),
            channel,
            gain: 0.0,
            target: Arc::new(AtomicU32::new(gain.to_bits())),
            step: level_to_gain(MAX_LEVEL_DB) / (FADE_SECONDS * sample_rate as f32),
        }
    }

    fn target_handle(&self) -> Arc<AtomicU32> {
        self.target.clone()
    }

    fn next_sample(&mut self) -> f32 {
        let target = f32::from_bits(self.target.load(Ordering::Relaxed));
        self.gain += (target - self.gain).clamp(-self.step, self.step);
        self.noise.next_sample() * self.gain
    }

    /// Fills interleaved frames and returns what was sent to the output channel.
    pub fn fill(&mut self, buffer: &mut [f32], channels: usize) -> Vec<f32> {
        buffer
            .chunks_mut(channels)
            .map(|frame| {
                let s = self.next_sample();
                frame.fill(0.0);
                if let Some(out) = frame.get_mut(self.channel) {
                    *out = s;
                }
                s
            })
            .collect()
    }
}

pub fn extract_channel(
    frames: &[f32],
    channels: usize,
    channel: usize,
) -> impl Iterator<Item = f32> + '_ {
    frames.chunks_exact(channels).map(move |f| f[channel])
}

/// Keeps a reserve of generated samples before pairing them with the input, so
/// that two clocks running slightly apart slide instead of losing samples.
const CUSHION: usize = 4_096;

#[derive(Default)]
struct Cushion {
    primed: bool,
}

impl Cushion {
    fn take(&mut self, sent: &mut impl Consumer<Item = f32>) -> Option<f32> {
        self.primed = self.primed || sent.occupied_len() >= CUSHION;
        let sample = self.primed.then(|| sent.try_pop()).flatten();
        self.primed = sample.is_some();
        sample
    }
}

/// A sound card, as listed to the user.
#[derive(Clone, Debug, serde::Serialize)]
pub struct DeviceInfo {
    pub name: String,
    pub inputs: u16,
    pub outputs: u16,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct AudioSettings {
    pub input_device: String,
    pub output_device: String,
    /// Channels are counted from 0.
    pub mic_channel: usize,
    /// `None` uses the generated signal itself as the reference.
    pub reference_channel: Option<usize>,
    pub output_channel: usize,
    pub level_db: f32,
}

fn name_of(device: &cpal::Device) -> String {
    device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "?".into())
}

pub fn list_devices() -> Result<Vec<DeviceInfo>> {
    Ok(cpal::default_host()
        .devices()?
        .map(|d| DeviceInfo {
            name: name_of(&d),
            inputs: d.default_input_config().map(|c| c.channels()).unwrap_or(0),
            outputs: d.default_output_config().map(|c| c.channels()).unwrap_or(0),
        })
        .collect())
}

fn find_device(name: &str, input: bool) -> Result<cpal::Device> {
    cpal::default_host()
        .devices()?
        .find(|d| {
            let usable = if input {
                d.default_input_config().is_ok()
            } else {
                d.default_output_config().is_ok()
            };
            usable && name_of(d) == name
        })
        .ok_or_else(|| anyhow!("carte son introuvable : {name}"))
}

/// Running playback and capture. Dropping it stops the sound at once.
pub struct AudioRun {
    pub sample_rate: u32,
    samples: ringbuf::HeapCons<(f32, f32)>,
    level: Arc<AtomicU32>,
    failed: Arc<AtomicBool>,
    _streams: (cpal::Stream, cpal::Stream),
}

impl AudioRun {
    pub fn start(settings: &AudioSettings) -> Result<Self> {
        let input = find_device(&settings.input_device, true)?;
        let output = find_device(&settings.output_device, false)?;
        let out_config = output.default_output_config()?;
        let in_config = input.default_input_config()?;
        let rate = out_config.sample_rate();
        if in_config.sample_rate() != rate {
            bail!(
                "l'entrée ({} Hz) et la sortie ({rate} Hz) doivent avoir la même fréquence : réglez-la dans Configuration audio et MIDI",
                in_config.sample_rate()
            );
        }
        let in_channels = in_config.channels() as usize;
        let out_channels = out_config.channels() as usize;
        let needed = settings
            .mic_channel
            .max(settings.reference_channel.unwrap_or(0));
        if needed >= in_channels || settings.output_channel >= out_channels {
            bail!(
                "canal hors limites : cette carte a {in_channels} entrées et {out_channels} sorties"
            );
        }

        let (mut samples_in, samples) = HeapRb::<(f32, f32)>::new(rate as usize * 4).split();
        let (mut sent_in, mut sent) = HeapRb::<f32>::new(rate as usize).split();
        let failed = Arc::new(AtomicBool::new(false));
        let on_error = |flag: Arc<AtomicBool>| {
            move |e: cpal::Error| {
                eprintln!("audio : {e}");
                flag.store(true, Ordering::Relaxed);
            }
        };

        let mut generator = Generator::new(
            rate,
            settings.output_channel,
            level_to_gain(settings.level_db),
        );
        let level = generator.target_handle();
        let internal = settings.reference_channel.is_none();
        let output_stream = output
            .build_output_stream(
                out_config.config(),
                move |buffer: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    // no allocation in the audio thread
                    for frame in buffer.chunks_mut(out_channels) {
                        let s = generator.next_sample();
                        frame.fill(0.0);
                        frame[generator.channel] = s;
                        if internal {
                            let _ = sent_in.try_push(s);
                        }
                    }
                },
                on_error(failed.clone()),
                None,
            )
            .context("ouverture de la sortie audio")?;

        let (mic, reference) = (settings.mic_channel, settings.reference_channel);
        let mut cushion = Cushion::default();
        let input_stream = input
            .build_input_stream(
                in_config.config(),
                move |buffer: &[f32], _: &cpal::InputCallbackInfo| {
                    for frame in buffer.chunks_exact(in_channels) {
                        let r = match reference {
                            Some(c) => Some(frame[c]),
                            None => cushion.take(&mut sent),
                        };
                        if let Some(r) = r {
                            let _ = samples_in.try_push((r, frame[mic]));
                        }
                    }
                },
                on_error(failed.clone()),
                None,
            )
            .context("ouverture de l'entrée audio")?;

        input_stream.play()?;
        output_stream.play()?;
        Ok(Self {
            sample_rate: rate,
            samples,
            level,
            failed,
            _streams: (input_stream, output_stream),
        })
    }

    pub fn set_level_db(&self, db: f32) {
        self.level
            .store(level_to_gain(db).to_bits(), Ordering::Relaxed);
    }

    /// True once the sound card has reported an error (unplugged, for instance).
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }

    /// Moves what has been captured into `reference` and `mic`.
    pub fn read(&mut self, reference: &mut Vec<f32>, mic: &mut Vec<f32>) {
        while let Some((r, m)) = self.samples.try_pop() {
            reference.push(r);
            mic.push(m);
        }
    }
}

#[cfg(test)]
mod cushion_tests {
    use super::*;

    #[test]
    fn pairing_waits_for_a_reserve_and_rebuilds_it_once_empty() {
        let (mut made, mut sent) = HeapRb::<f32>::new(3 * CUSHION).split();
        let mut cushion = Cushion::default();
        made.push_iter(&mut (0..CUSHION - 1).map(|i| i as f32));
        assert_eq!(cushion.take(&mut sent), None);
        made.try_push(1.0).unwrap();
        assert_eq!(cushion.take(&mut sent), Some(0.0));
        // a momentary shortage of one sample does not lose the pairing
        assert_eq!(cushion.take(&mut sent), Some(1.0));
        while cushion.take(&mut sent).is_some() {}
        made.try_push(5.0).unwrap();
        assert_eq!(cushion.take(&mut sent), None);
    }
}
