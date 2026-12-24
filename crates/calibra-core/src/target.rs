/// A curve given as (frequency Hz, dB) points, interpolated in log frequency.
#[derive(Clone, Debug)]
pub struct Curve(Vec<(f32, f32)>);

impl Curve {
    /// Reads "frequency dB" lines (microphone calibration or target files).
    /// Lines that do not start with two numbers are ignored.
    pub fn parse(text: &str) -> Option<Curve> {
        let mut points: Vec<(f32, f32)> = text
            .lines()
            .filter_map(|line| {
                let mut it = line
                    .split(|c: char| c.is_whitespace() || c == ';' || c == ',')
                    .filter(|s| !s.is_empty())
                    .map(str::parse::<f32>);
                let (f, db) = (it.next()?.ok()?, it.next()?.ok()?);
                (f > 0.0 && f.is_finite() && db.is_finite()).then_some((f, db))
            })
            .collect();
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        points.dedup_by(|a, b| a.0 == b.0);
        (points.len() >= 2).then_some(Curve(points))
    }

    pub fn value_at(&self, f: f32) -> f32 {
        interpolate(&self.0, f)
    }
}

fn interpolate(p: &[(f32, f32)], f: f32) -> f32 {
    let i = p.partition_point(|q| q.0 < f);
    if i == 0 {
        return p[0].1;
    }
    if i == p.len() {
        return p[i - 1].1;
    }
    let ((f0, a), (f1, b)) = (p[i - 1], p[i]);
    a + (b - a) * (f / f0).ln() / (f1 / f0).ln()
}

/// The response we want to reach, relative to the mid band.
#[derive(Clone, Debug)]
pub enum TargetCurve {
    Flat,
    House,
    Standard(&'static Standard),
    Custom(Curve),
}

/// A published standard: its points are (Hz, target, upper limit, lower limit),
/// in dB relative to the reference level, straight lines on a log scale.
#[derive(Debug)]
pub struct Standard {
    id: &'static str,
    points: &'static [(f32, f32, f32, f32)],
    /// Band whose mean level is the standard's reference, when it defines one.
    mean_band: Option<(f32, f32)>,
}

static STANDARDS: [Standard; 3] = [
    // SMPTE ST 202:2010, table 1 (medium-sized theater, third octaves).
    Standard {
        id: "smpte-x",
        mean_band: None,
        points: &[
            (31.5, -2.0, 1.0, -9.0),
            (40.0, -1.0, 2.0, -7.0),
            (50.0, 0.0, 3.0, -5.0),
            (63.0, 0.0, 3.0, -4.0),
            (80.0, 0.0, 3.0, -3.0),
            (2_000.0, 0.0, 3.0, -3.0),
            (2_500.0, -1.0, 2.0, -4.0),
            (3_150.0, -2.0, 1.0, -5.0),
            (4_000.0, -3.0, 0.0, -6.0),
            (5_000.0, -4.0, -1.0, -7.0),
            (6_300.0, -5.0, -2.0, -8.0),
            (8_000.0, -6.0, -3.0, -9.0),
            (10_000.0, -7.0, -4.0, -11.0),
            (12_500.0, -9.0, -6.0, -14.0),
            (16_000.0, -11.0, -8.0, -17.0),
        ],
    },
    // EBU Tech 3276 (2nd edition, 1998), figure 2.
    Standard {
        id: "ebu-3276",
        mean_band: Some((200.0, 4_000.0)),
        points: &[
            (50.0, 0.0, 3.0, -3.0),
            (2_000.0, 0.0, 3.0, -3.0),
            (16_000.0, 0.0, 3.0, -6.0),
        ],
    },
    // ITU-R BS.1116-3, figure 2. It does not say which band Lm averages:
    // the EBU one is used.
    Standard {
        id: "itu-1116",
        mean_band: Some((200.0, 4_000.0)),
        points: &[
            // -3 dB at 250 Hz, then 2 dB per octave down to 50 Hz
            (50.0, 0.0, 3.0, -7.644),
            (250.0, 0.0, 3.0, -3.0),
            (2_000.0, 0.0, 3.0, -3.0),
            (16_000.0, 0.0, 3.0, -7.5),
        ],
    },
];

const HOUSE: [(f32, f32); 6] = [
    (20.0, 6.0),
    (80.0, 4.5),
    (250.0, 0.0),
    (2_000.0, 0.0),
    (8_000.0, -2.0),
    (20_000.0, -4.5),
];

impl TargetCurve {
    pub fn value_at(&self, f: f32) -> f32 {
        match self {
            TargetCurve::Flat => 0.0,
            TargetCurve::House => interpolate(&HOUSE, f),
            TargetCurve::Standard(s) => {
                interpolate(&s.points.iter().map(|p| (p.0, p.1)).collect::<Vec<_>>(), f)
            }
            TargetCurve::Custom(c) => c.value_at(f),
        }
    }

    /// The standard with this identifier.
    pub fn standard(id: &str) -> Option<TargetCurve> {
        STANDARDS
            .iter()
            .find(|s| s.id == id)
            .map(TargetCurve::Standard)
    }

    /// A concert sound target: a bass lift below 80 Hz and a gentle fall above
    /// 2 kHz. This is common practice, not a standard.
    pub fn concert(bass_db: f32, treble_db: f32) -> TargetCurve {
        let bass = bass_db.clamp(0.0, 18.0);
        let treble = treble_db.clamp(-12.0, 0.0);
        TargetCurve::Custom(Curve(vec![
            (20.0, bass),
            (80.0, bass),
            (250.0, 0.0),
            (2_000.0, 0.0),
            (16_000.0, treble),
            (20_000.0, treble),
        ]))
    }

    /// Upper and lower tolerance at `f`, where a standard gives one.
    pub fn limits_at(&self, f: f32) -> Option<(f32, f32)> {
        let TargetCurve::Standard(s) = self else {
            return None;
        };
        let (first, last) = (s.points[0].0, s.points[s.points.len() - 1].0);
        if f < first || f > last {
            return None;
        }
        let upper: Vec<_> = s.points.iter().map(|p| (p.0, p.2)).collect();
        let lower: Vec<_> = s.points.iter().map(|p| (p.0, p.3)).collect();
        Some((interpolate(&upper, f), interpolate(&lower, f)))
    }

    /// Band whose mean level places the measurement against this target.
    pub fn mean_band(&self) -> Option<(f32, f32)> {
        match self {
            TargetCurve::Standard(s) => s.mean_band,
            _ => None,
        }
    }
}
