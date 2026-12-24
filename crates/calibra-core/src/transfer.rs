use realfft::{RealFftPlanner, RealToComplex, num_complex::Complex32};
use std::sync::Arc;

/// Dual-channel (reference / measured) transfer function, per FFT bin.
pub struct TransferResult {
    pub magnitude_db: Vec<f32>,
    pub phase_deg: Vec<f32>,
    pub coherence: Vec<f32>,
}

/// Welch estimator: Hann window, 50 % overlap.
pub struct TransferEstimator {
    size: usize,
    window: Vec<f32>,
    fft: Arc<dyn RealToComplex<f32>>,
    pending_ref: Vec<f32>,
    pending_mic: Vec<f32>,
    sxx: Vec<f64>,
    syy: Vec<f64>,
    sxy: Vec<(f64, f64)>,
    blocks: usize,
    max_blocks: usize,
}

impl TransferEstimator {
    pub fn new(size: usize) -> Self {
        let bins = size / 2 + 1;
        Self {
            size,
            window: (0..size)
                .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / size as f32).cos())
                .collect(),
            fft: RealFftPlanner::new().plan_fft_forward(size),
            pending_ref: Vec::new(),
            pending_mic: Vec::new(),
            sxx: vec![0.0; bins],
            syy: vec![0.0; bins],
            sxy: vec![(0.0, 0.0); bins],
            blocks: 0,
            max_blocks: usize::MAX,
        }
    }

    /// After `n` blocks the average becomes exponential, so it follows changes.
    pub fn with_max_blocks(mut self, n: usize) -> Self {
        self.max_blocks = n.max(1);
        self
    }

    pub fn blocks(&self) -> usize {
        self.blocks
    }

    pub fn size(&self) -> usize {
        self.size
    }

    pub fn reset(&mut self) {
        self.pending_ref.clear();
        self.pending_mic.clear();
        self.sxx.fill(0.0);
        self.syy.fill(0.0);
        self.sxy.fill((0.0, 0.0));
        self.blocks = 0;
    }

    pub fn push(&mut self, reference: &[f32], measured: &[f32]) {
        let n = reference.len().min(measured.len());
        self.pending_ref.extend_from_slice(&reference[..n]);
        self.pending_mic.extend_from_slice(&measured[..n]);
        let mut start = 0;
        while start + self.size <= self.pending_ref.len() {
            let x = self.spectrum(&self.pending_ref[start..start + self.size]);
            let y = self.spectrum(&self.pending_mic[start..start + self.size]);
            self.blocks += 1;
            let a = 1.0 / self.blocks.min(self.max_blocks) as f64;
            for k in 0..x.len() {
                let cross = x[k].conj() * y[k];
                self.sxx[k] += a * (x[k].norm_sqr() as f64 - self.sxx[k]);
                self.syy[k] += a * (y[k].norm_sqr() as f64 - self.syy[k]);
                self.sxy[k].0 += a * (cross.re as f64 - self.sxy[k].0);
                self.sxy[k].1 += a * (cross.im as f64 - self.sxy[k].1);
            }
            start += self.size / 2;
        }
        self.pending_ref.drain(..start);
        self.pending_mic.drain(..start);
    }

    fn spectrum(&self, block: &[f32]) -> Vec<Complex32> {
        let mut buf: Vec<f32> = block.iter().zip(&self.window).map(|(s, w)| s * w).collect();
        let mut out = self.fft.make_output_vec();
        self.fft
            .process(&mut buf, &mut out)
            .expect("buffer sizes match the FFT plan");
        out
    }

    /// Averaged spectra summed over the bins `lo..=hi`: (sxx, syy, re sxy, im sxy).
    pub(crate) fn sum(&self, lo: usize, hi: usize) -> (f64, f64, f64, f64) {
        (lo..=hi).fold((0.0, 0.0, 0.0, 0.0), |a, k| {
            (
                a.0 + self.sxx[k],
                a.1 + self.syy[k],
                a.2 + self.sxy[k].0,
                a.3 + self.sxy[k].1,
            )
        })
    }

    pub fn result(&self) -> Option<TransferResult> {
        if self.blocks == 0 {
            return None;
        }
        let mut r = TransferResult {
            magnitude_db: vec![],
            phase_deg: vec![],
            coherence: vec![],
        };
        for k in 0..self.sxx.len() {
            let (m, p, c) = response(self.sum(k, k));
            r.magnitude_db.push(m);
            r.phase_deg.push(p);
            r.coherence.push(c);
        }
        Some(r)
    }
}

/// (magnitude dB, phase degrees, coherence) from summed spectra (H1 estimator).
pub(crate) fn response((sxx, syy, re, im): (f64, f64, f64, f64)) -> (f32, f32, f32) {
    let cross = re * re + im * im;
    let mag = 10.0 * (cross / (sxx * sxx).max(1e-30)).max(1e-20).log10();
    let coh = if sxx * syy > 1e-30 {
        (cross / (sxx * syy)).min(1.0)
    } else {
        0.0
    };
    (mag as f32, im.atan2(re).to_degrees() as f32, coh as f32)
}
