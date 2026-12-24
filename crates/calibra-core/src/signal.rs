/// Pink noise generator (Paul Kellet's filter over a xorshift white source).
pub struct PinkNoise {
    state: u64,
    b: [f32; 7],
}

impl PinkNoise {
    pub fn new(seed: u64) -> Self {
        Self {
            state: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            b: [0.0; 7],
        }
    }

    fn white(&mut self) -> f32 {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        (self.state >> 40) as f32 / (1u64 << 23) as f32 - 1.0
    }

    /// Next sample, within -1.0..=1.0.
    pub fn next_sample(&mut self) -> f32 {
        let w = self.white();
        let b = &mut self.b;
        b[0] = 0.99886 * b[0] + w * 0.0555179;
        b[1] = 0.99332 * b[1] + w * 0.0750759;
        b[2] = 0.96900 * b[2] + w * 0.153852;
        b[3] = 0.86650 * b[3] + w * 0.3104856;
        b[4] = 0.55000 * b[4] + w * 0.5329522;
        b[5] = -0.7616 * b[5] - w * 0.016898;
        let out = b.iter().sum::<f32>() + w * 0.5362;
        b[6] = w * 0.115926;
        (out * 0.11).clamp(-1.0, 1.0)
    }
}
