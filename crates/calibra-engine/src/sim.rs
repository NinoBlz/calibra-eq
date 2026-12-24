//! A virtual loudspeaker in a room, to try the whole chain without hardware.
use crate::correction::SimulatedDevice;
use calibra_core::signal::PinkNoise;
use calibra_solver::Band;
use std::collections::VecDeque;

struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    fn peaking(band: &Band, sample_rate: f32) -> Self {
        let a = 10f64.powf(band.gain_db as f64 / 40.0);
        let w0 = std::f64::consts::TAU * band.freq as f64 / sample_rate as f64;
        let alpha = w0.sin() / (2.0 * band.q as f64);
        let a0 = 1.0 + alpha / a;
        Self {
            b: [
                (1.0 + alpha * a) / a0,
                -2.0 * w0.cos() / a0,
                (1.0 - alpha * a) / a0,
            ],
            a: [-2.0 * w0.cos() / a0, (1.0 - alpha / a) / a0],
            z: [0.0; 2],
        }
    }

    fn process(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

pub struct SimulatedRoom {
    sample_rate: f32,
    eq_bands: Vec<Band>,
    eq: Vec<Biquad>,
    filters: Vec<Biquad>,
    delay: VecDeque<f32>,
    /// The console's output delay, on top of the distance to the microphone.
    output_delay: VecDeque<f32>,
    gain: f32,
    /// What the console lets through: 0 muted, -1 polarity inverted.
    feed: f32,
    noise: PinkNoise,
    noise_gain: f32,
}

impl SimulatedRoom {
    /// `ambient` is the linear level of the room noise added to the microphone.
    pub fn new(
        sample_rate: f32,
        resonances: Vec<Band>,
        delay: usize,
        gain_db: f32,
        ambient: f32,
    ) -> Self {
        Self {
            sample_rate,
            eq_bands: Vec::new(),
            eq: Vec::new(),
            filters: resonances
                .iter()
                .map(|b| Biquad::peaking(b, sample_rate))
                .collect(),
            delay: std::iter::repeat_n(0.0, delay).collect(),
            output_delay: VecDeque::new(),
            gain: 10f32.powf(gain_db / 20.0),
            feed: 1.0,
            noise: PinkNoise::new(0xC0FFEE),
            noise_gain: ambient,
        }
    }

    /// The demo room shown by the application: two resonances and a dull top end.
    pub fn demo(sample_rate: f32) -> Self {
        let band = |freq, gain_db, q| Band { freq, gain_db, q };
        Self::new(
            sample_rate,
            vec![
                band(72.0, 8.0, 3.5),
                band(240.0, 4.0, 1.4),
                band(3_200.0, 3.5, 2.0),
                band(14_000.0, -5.0, 0.7),
            ],
            (0.018 * sample_rate) as usize,
            -12.0,
            0.001,
        )
    }

    /// The console equalizer in front of the virtual loudspeaker.
    pub fn set_eq(&mut self, bands: Vec<Band>) {
        let key = |b: &Band| (b.freq, b.gain_db, b.q);
        if !bands.iter().map(key).eq(self.eq_bands.iter().map(key)) {
            self.eq = bands
                .iter()
                .map(|b| Biquad::peaking(b, self.sample_rate))
                .collect();
            self.eq_bands = bands;
        }
    }

    pub fn set_output_delay(&mut self, ms: f32) {
        let samples = (ms / 1000.0 * self.sample_rate).round() as usize;
        if samples != self.output_delay.len() {
            self.output_delay.clear();
            self.output_delay.resize(samples, 0.0);
        }
    }

    pub fn process(&mut self, sample: f32) -> f32 {
        let y = self
            .filters
            .iter_mut()
            .chain(self.eq.iter_mut())
            .fold(sample as f64, |x, f| f.process(x));
        self.output_delay.push_back(y as f32);
        let delayed = self.output_delay.pop_front().unwrap_or(0.0);
        self.delay.push_back(delayed * self.feed);
        self.delay.pop_front().unwrap_or(0.0) * self.gain
            + self.noise.next_sample() * self.noise_gain
    }
}

/// One virtual loudspeaker fed by one output of the simulated console.
pub struct Speaker {
    output: &'static str,
    room: SimulatedRoom,
}

impl Speaker {
    /// `wired_backwards` stands for a swapped cable: the console has to invert.
    pub fn new(
        output: &'static str,
        sample_rate: f32,
        distance_ms: f32,
        resonances: Vec<Band>,
        wired_backwards: bool,
    ) -> Self {
        let samples = (distance_ms / 1000.0 * sample_rate) as usize;
        let mut room = SimulatedRoom::new(sample_rate, resonances, samples, -12.0, 0.0003);
        if wired_backwards {
            room.gain = -room.gain;
        }
        Self { output, room }
    }
}

/// Several loudspeakers heard by one microphone.
pub struct SimulatedStage {
    desk: SimulatedDevice,
    speakers: Vec<Speaker>,
}

impl SimulatedStage {
    pub fn new(desk: SimulatedDevice, speakers: Vec<Speaker>) -> Self {
        Self { desk, speakers }
    }

    /// Three loudspeakers for the demonstration: the room, and two fills.
    pub fn demo(desk: SimulatedDevice, sample_rate: f32) -> Self {
        let band = |freq, gain_db, q| Band { freq, gain_db, q };
        let mut main = SimulatedRoom::demo(sample_rate);
        main.noise_gain = 0.001;
        Self::new(
            desk,
            vec![
                Speaker {
                    output: "main1",
                    room: main,
                },
                Speaker::new("mtx1", sample_rate, 8.0, vec![band(500.0, 6.0, 1.5)], false),
                Speaker::new(
                    "mtx2",
                    sample_rate,
                    12.0,
                    vec![band(1500.0, 5.0, 2.0)],
                    true,
                ),
            ],
        )
    }

    /// Takes over what the console currently does; call once per audio block.
    pub fn update(&mut self) {
        for speaker in &mut self.speakers {
            let (bands, delay_ms, gain) = self.desk.processing(speaker.output);
            speaker.room.set_eq(bands);
            speaker.room.set_output_delay(delay_ms);
            speaker.room.feed = gain;
        }
    }

    pub fn process(&mut self, sample: f32) -> f32 {
        self.speakers
            .iter_mut()
            .map(|s| s.room.process(sample))
            .sum()
    }
}
