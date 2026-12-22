//! EQ filters: RBJ biquads designed with Q, as Sonar draws and applies them.
use std::f64::consts::PI;

pub const RATE: f64 = 96_000.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Peak,
    LowShelf,
    HighShelf,
    LowPass,
    HighPass,
    Notch,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Band {
    pub on: bool,
    pub kind: Kind,
    pub freq: f32,
    pub gain: f32,
    pub q: f32,
}

impl Kind {
    pub fn has_gain(self) -> bool {
        !matches!(self, Self::LowPass | Self::HighPass | Self::Notch)
    }
}

/// Normalised coefficients (a0 = 1).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Coef {
    b: [f64; 3],
    a: [f64; 2],
}

impl Band {
    pub const fn new(kind: Kind, freq: f32, gain: f32, q: f32) -> Self {
        Self { on: true, kind, freq, gain, q }
    }

    pub fn coef(&self) -> Coef {
        let amp = 10f64.powf(self.gain as f64 / 40.0);
        let w = 2.0 * PI * (self.freq as f64).clamp(10.0, RATE * 0.49) / RATE;
        let (sin, cos) = w.sin_cos();
        let alpha = sin / (2.0 * (self.q as f64).max(0.05));
        let shelf = |s: f64| {
            let r = 2.0 * amp.sqrt() * alpha;
            let (p, m) = (amp + 1.0, amp - 1.0);
            (
                [amp * (p - s * m * cos + r), s * 2.0 * amp * (m - s * p * cos), amp * (p - s * m * cos - r)],
                [p + s * m * cos + r, -s * 2.0 * (m + s * p * cos), p + s * m * cos - r],
            )
        };
        let pass = [1.0 + alpha, -2.0 * cos, 1.0 - alpha];
        let (b, a) = match self.kind {
            Kind::Peak => ([1.0 + alpha * amp, -2.0 * cos, 1.0 - alpha * amp], [1.0 + alpha / amp, -2.0 * cos, 1.0 - alpha / amp]),
            Kind::LowShelf => shelf(1.0),
            Kind::HighShelf => shelf(-1.0),
            Kind::LowPass => ([(1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0], pass),
            Kind::HighPass => ([(1.0 + cos) / 2.0, -1.0 - cos, (1.0 + cos) / 2.0], pass),
            Kind::Notch => ([1.0, -2.0 * cos, 1.0], pass),
        };
        Coef { b: b.map(|x| x / a[0]), a: [a[1] / a[0], a[2] / a[0]] }
    }
}

impl Coef {
    /// Gain in dB at `freq`.
    pub fn db(&self, freq: f64) -> f64 {
        let w = 2.0 * PI * freq / RATE;
        let mag2 = |c0: f64, c1: f64, c2: f64| {
            let re = c0 + c1 * w.cos() + c2 * (2.0 * w).cos();
            let im = c1 * w.sin() + c2 * (2.0 * w).sin();
            re * re + im * im
        };
        10.0 * (mag2(self.b[0], self.b[1], self.b[2]).max(1e-30) / mag2(1.0, self.a[0], self.a[1])).log10()
    }
}

/// The Bass / Voice / Treble sliders are three more peaking filters.
pub fn tone_bands(tone: [f32; 3]) -> [Band; 3] {
    [Band::new(Kind::Peak, 80.0, tone[0], 0.707), Band::new(Kind::Peak, 2000.0, tone[1], 0.5), Band::new(Kind::Peak, 8000.0, tone[2], 0.707)]
}

pub fn total_db(coefs: &[Coef], freq: f64) -> f64 {
    coefs.iter().map(|c| c.db(freq)).sum()
}

/// Stereo filter chain. Swapping coefficients keeps the filter memory, so edits do not click.
#[derive(Default)]
pub struct Chain {
    coefs: Vec<Coef>,
    state: Vec<[[f64; 2]; 2]>,
}

impl Chain {
    pub fn set(&mut self, bands: impl Iterator<Item = Band>) {
        self.coefs.clear();
        self.coefs.extend(bands.map(|b| if b.on { b.coef() } else { Coef { b: [1.0, 0.0, 0.0], a: [0.0; 2] } }));
        self.state.resize(self.coefs.len(), [[0.0; 2]; 2]);
    }

    pub fn run(&mut self, frames: &mut [[f32; 2]]) {
        for (c, state) in self.coefs.iter().zip(&mut self.state) {
            if *c == (Coef { b: [1.0, 0.0, 0.0], a: [0.0; 2] }) {
                *state = Default::default(); // or old memory would come back when the filter does
                continue;
            }
            for frame in frames.iter_mut() {
                for (x, z) in frame.iter_mut().zip(state.iter_mut()) {
                    let i = *x as f64;
                    let y = c.b[0] * i + z[0];
                    z[0] = c.b[1] * i - c.a[0] * y + z[1];
                    z[1] = c.b[2] * i - c.a[1] * y;
                    *x = y as f32;
                }
            }
            // let silence decay to true zero instead of slow denormals
            for z in state.iter_mut().flatten() {
                if z.abs() < 1e-20 {
                    *z = 0.0;
                }
            }
        }
    }
}

/// Smart volume: pulls loud and quiet passages toward one level. `amount` 0 is off, 1 is strongest.
#[derive(Default)]
pub struct Leveler {
    pub amount: f32,
    power: f32,
    gain: f32,
}

impl Leveler {
    pub fn run(&mut self, frames: &mut [[f32; 2]]) {
        if self.amount <= 0.0 {
            self.gain = 0.0;
            return;
        }
        for chunk in frames.chunks_mut(96) {
            let p = chunk.iter().map(|f| f[0] * f[0] + f[1] * f[1]).sum::<f32>() / (2 * chunk.len()) as f32;
            // 20 ms up, 400 ms down
            self.power += (p - self.power) * if p > self.power { 0.05 } else { 0.0025 };
            let db = 10.0 * self.power.max(1e-12).log10();
            // leave near silence alone, or it would pull up hiss
            let want = if db < -60.0 { 0.0 } else { ((-23.0 - db) * 0.8 * self.amount).clamp(-18.0, 12.0) };
            let from = self.gain;
            self.gain += (want - self.gain) * 0.05;
            let n = chunk.len() as f32;
            for (i, f) in chunk.iter_mut().enumerate() {
                let g = 10f32.powf((from + (self.gain - from) * i as f32 / n) / 20.0);
                *f = f.map(|x| x * g);
            }
        }
    }
}

/// Look-ahead peak limiter: the user's EQ boosts by 5 dB, so full-scale audio would clip without it.
pub struct Limiter {
    delay: Vec<[f32; 2]>,
    pos: usize,
    gain: f32,
    hold: usize,
    target: f32,
}

pub const LOOK: usize = 48; // 0.5 ms at 96 kHz
const CEILING: f32 = 0.985;

impl Default for Limiter {
    fn default() -> Self {
        Self { delay: vec![[0.0; 2]; LOOK], pos: 0, gain: 1.0, hold: 0, target: 1.0 }
    }
}

impl Limiter {
    pub fn run(&mut self, frames: &mut [[f32; 2]]) {
        for f in frames {
            let need = CEILING / f[0].abs().max(f[1].abs()).max(CEILING);
            if need <= self.target {
                self.target = need;
                self.hold = LOOK;
            } else if self.hold > 0 {
                self.hold -= 1;
            } else {
                self.target += (1.0 - self.target) * 0.0002;
            }
            // reaches the target to within 0.1 % inside the look-ahead window
            self.gain += (self.target - self.gain) * if self.target < self.gain { 0.14 } else { 0.001 };
            let out = std::mem::replace(&mut self.delay[self.pos], *f);
            self.pos = (self.pos + 1) % LOOK;
            *f = out.map(|x| (x * self.gain).clamp(-1.0, 1.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user_eq() -> Vec<Band> {
        use Kind::*;
        [
            (LowShelf, 100.0, 2.0, 0.5),
            (Peak, 370.0, 4.0, 1.815),
            (Peak, 950.0, -3.5, 1.0),
            (Peak, 1500.0, 2.0, 2.0),
            (Peak, 2500.0, -2.0, 1.5),
            (Peak, 4000.0, 2.0, 4.0),
            (HighShelf, 5300.0, 4.0, 0.5),
            (Peak, 7350.0, 5.0, 3.5),
            (Peak, 8500.0, -4.0, 5.0),
            (Peak, 10800.0, -8.0, 2.0),
        ]
        .map(|(k, f, g, q)| Band::new(k, f, g, q))
        .to_vec()
    }

    #[test]
    fn single_bands_hit_their_defining_points() {
        assert!((Band::new(Kind::Peak, 1000.0, 6.0, 1.0).coef().db(1000.0) - 6.0).abs() < 1e-6);
        let low = Band::new(Kind::LowShelf, 100.0, 4.0, 0.7).coef();
        assert!((low.db(1.0) - 4.0).abs() < 0.01 && low.db(20_000.0).abs() < 0.01);
        let high = Band::new(Kind::HighShelf, 5000.0, -4.0, 0.7).coef();
        assert!((high.db(47_000.0) + 4.0).abs() < 0.05 && high.db(20.0).abs() < 0.01);
        assert!(Band::new(Kind::Notch, 1000.0, 0.0, 1.0).coef().db(1000.0) < -100.0);
        assert!((Band::new(Kind::LowPass, 1000.0, 0.0, 0.7071).coef().db(1000.0) + 3.01).abs() < 0.01);
    }

    /// Peak of the user's EQ at a 96 kHz design rate; an independent Python model gives 4.38 dB at 7162 Hz.
    #[test]
    fn user_curve_peaks_where_sonar_does() {
        let c: Vec<_> = user_eq().iter().map(Band::coef).collect();
        let (f, db) = (2000..20000).map(|i| i as f64).map(|f| (f, total_db(&c, f))).max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
        assert!((db - 4.38).abs() < 0.01 && (f - 7162.0).abs() < 30.0, "{db} at {f}");
    }

    /// The audio path must do what the drawn curve says.
    #[test]
    fn filtered_audio_matches_the_curve() {
        let bands = user_eq();
        let c: Vec<_> = bands.iter().map(Band::coef).collect();
        for freq in [100.0, 1000.0, 7000.0, 10_800.0] {
            let mut chain = Chain::default();
            chain.set(bands.iter().copied());
            let mut x: Vec<[f32; 2]> = (0..96_000).map(|i| [(2.0 * PI * freq * i as f64 / RATE).sin() as f32 * 0.1; 2]).collect();
            chain.run(&mut x);
            let rms = (x[48_000..].iter().map(|f| (f[1] as f64).powi(2)).sum::<f64>() / 48_000.0).sqrt();
            let db = 20.0 * (rms / (0.1 / 2f64.sqrt())).log10();
            assert!((db - total_db(&c, freq)).abs() < 0.02, "{freq} Hz: {db}");
        }
    }

    #[test]
    fn leveler_narrows_the_gap_between_loud_and_quiet() {
        let settled = |amp: f64, amount: f32| {
            let mut x: Vec<[f32; 2]> = (0..192_000).map(|i| [((2.0 * PI * 997.0 * i as f64 / RATE).sin() * amp) as f32; 2]).collect();
            Leveler { amount, ..Default::default() }.run(&mut x);
            20.0 * x[144_000..].iter().fold(0f32, |m, f| m.max(f[0].abs())).log10()
        };
        let gap = |amount| settled(0.5, amount) - settled(0.05, amount);
        assert!((gap(0.0) - 20.0).abs() < 0.01 && gap(1.0) < 8.0, "{}", gap(1.0));
    }

    #[test]
    fn limiter_caps_loud_audio_and_leaves_quiet_audio_alone() {
        let tone = |amp: f64| -> Vec<[f32; 2]> { (0..48_000).map(|i| [((2.0 * PI * 997.0 * i as f64 / RATE).sin() * amp) as f32; 2]).collect() };
        let mut loud = tone(1.8);
        Limiter::default().run(&mut loud);
        assert!(loud.iter().all(|f| f[0].abs() <= 1.0));
        // no flat-topping once settled: few samples sit on the ceiling
        assert!(loud[9600..].iter().filter(|f| f[0].abs() > 0.9999).count() == 0);
        let quiet = tone(0.5);
        let mut out = quiet.clone();
        Limiter::default().run(&mut out);
        assert!(out[LOOK..].iter().zip(&quiet).all(|(a, b)| (a[0] - b[0]).abs() < 1e-6));
    }
}
