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
    pub b: [f64; 3],
    pub a: [f64; 2],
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

    /// The same curve as `coef`, for sound at another rate. Designing at 48 kHz directly would bend the treble by up to
    /// 1.5 dB, and converting the sound to 96 kHz would add delay. Not for the audio thread: it compares some 20 designs.
    pub fn coef_at(&self, rate: f64) -> Coef {
        if !self.on {
            return Coef::FLAT;
        }
        if rate == RATE {
            return self.coef();
        }
        // a cut is the inverse of a boost, and the boost's sharper poles convert more exactly
        let cut = self.kind.has_gain() && self.gain < 0.0;
        let want = Band { gain: if cut { -self.gain } else { self.gain }, ..*self }.coef();
        let grid: Vec<(f64, f64)> = (0..64)
            .map(|i| 20.0 * 1000f64.powf(i as f64 / 63.0))
            .chain([self.freq as f64])
            .map(|f| (f, want.db(f)))
            .filter(|(f, db)| *f < rate / 2.0 && *db > -60.0)
            .collect();
        let a = scale_roots(want.a, RATE / rate);
        let errors = |b: [f64; 3]| {
            let c = Coef { b, a };
            grid.iter().map(|(f, db)| c.db_at(*f, rate) - db).fold((f64::MAX, f64::MIN), |(lo, hi), e| (lo.min(e), hi.max(e)))
        };
        // first design: move the zeros like the poles, with the level error split evenly
        let z = scale_roots([want.b[1] / want.b[0], want.b[2] / want.b[0]], RATE / rate);
        let (lo, hi) = errors([1.0, z[0], z[1]]);
        let level = 10f64.powf(-(lo + hi) / 40.0);
        let mut best = ((hi - lo) / 2.0, [level, level * z[0], level * z[1]]);
        // the others: hit the curve exactly at 0 Hz and two more points
        for middle in [0.15, 0.3, 0.5, 0.7, 0.85] {
            for top in [0.75, 0.83, 0.9, 0.97] {
                let (f, top) = (self.freq as f64, top * rate / 2.0);
                let mid = if f < 0.95 * top { f } else { middle * top };
                let Some(b) = zeros_through(&want, a, [mid, top], rate) else { continue };
                let (lo, hi) = errors(b);
                if hi.max(-lo) < best.0 {
                    best = (hi.max(-lo), b);
                }
            }
        }
        let b = best.1;
        if cut { Coef { b: [1.0 / b[0], a[0] / b[0], a[1] / b[0]], a: [b[1] / b[0], b[2] / b[0]] } } else { Coef { b, a } }
    }
}

/// Moves the roots of z^2 + c0 z + c1 to where they belong when each sample lasts `e` times as long.
fn scale_roots([c0, c1]: [f64; 2], e: f64) -> [f64; 2] {
    let d = c0 * c0 / 4.0 - c1;
    if d < 0.0 {
        let r = c1.sqrt();
        let turn = (-c0 / 2.0 / r).clamp(-1.0, 1.0).acos() * e;
        return [-2.0 * r.powf(e) * turn.cos(), r.powf(2.0 * e)];
    }
    let [p, q] = [d.sqrt(), -d.sqrt()].map(|d| d - c0 / 2.0).map(|r| r.abs().powf(e) * if r < 0.0 { (PI * e).cos() } else { 1.0 });
    [-(p + q), p * q]
}

/// The numerator that gives `want`'s gain at 0 Hz and at two more frequencies over the poles `a`, if there is one.
fn zeros_through(want: &Coef, a: [f64; 2], freqs: [f64; 2], rate: f64) -> Option<[f64; 3]> {
    // the squared size of a three-term polynomial on the unit circle is a parabola in cos w
    let power =
        |c: [f64; 3], cos: f64| c[0] * c[0] + c[1] * c[1] + c[2] * c[2] + 2.0 * c[1] * (c[0] + c[2]) * cos + 2.0 * c[0] * c[2] * (2.0 * cos * cos - 1.0);
    let point = |f: f64| {
        let (x, wide) = ((2.0 * PI * f / rate).cos(), (2.0 * PI * f / RATE).cos());
        (x, power(want.b, wide) / power([1.0, want.a[0], want.a[1]], wide) * power([1.0, a[0], a[1]], x))
    };
    let [(x0, y0), (x1, y1), (x2, y2)] = [0.0, freqs[0], freqs[1]].map(point);
    let slope = (y1 - y0) / (x1 - x0);
    let bend = ((y2 - y1) / (x2 - x1) - slope) / (x2 - x0);
    let at_top = y0 + slope * (-1.0 - x0) + bend * (-1.0 - x0) * (-1.0 - x1);
    if y0 < 0.0 || at_top < 0.0 {
        return None;
    }
    let (low, high) = (y0.sqrt(), at_top.sqrt());
    let sum = (low + high) / 2.0;
    let d = sum * sum - bend;
    let b0 = (sum + d.max(0.0).sqrt()) / 2.0;
    (d >= 0.0 && b0 > 0.0).then_some([b0, (low - high) / 2.0, sum - b0])
}

impl Coef {
    pub const FLAT: Self = Self { b: [1.0, 0.0, 0.0], a: [0.0; 2] };

    #[allow(dead_code)] // for the plug-in
    /// Whether the filter settles, and is a filter at all: the plug-in gets these numbers from outside.
    pub fn stable(&self) -> bool {
        self.b.iter().all(|b| b.abs() < 1e3) && self.a[1].abs() < 1.0 && self.a[0].abs() < 1.0 + self.a[1]
    }

    /// Gain in dB at `freq`.
    pub fn db(&self, freq: f64) -> f64 {
        self.db_at(freq, RATE)
    }
    /// The same for a filter that runs at `rate`.
    pub fn db_at(&self, freq: f64, rate: f64) -> f64 {
        let w = 2.0 * PI * freq / rate;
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
        self.set_coefs(bands.map(|b| if b.on { b.coef() } else { Coef::FLAT }));
    }
    /// Allocates only when there are more filters than ever before.
    pub fn set_coefs(&mut self, coefs: impl Iterator<Item = Coef>) {
        self.coefs.clear();
        self.coefs.extend(coefs);
        self.state.resize(self.coefs.len(), [[0.0; 2]; 2]);
    }

    pub fn run(&mut self, frames: &mut [[f32; 2]]) {
        for (c, state) in self.coefs.iter().zip(&mut self.state) {
            if *c == Coef::FLAT {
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
    /// `ms` is the number of frames in a millisecond.
    pub fn run(&mut self, frames: &mut [[f32; 2]], ms: usize) {
        if self.amount <= 0.0 {
            self.gain = 0.0;
            return;
        }
        for chunk in frames.chunks_mut(ms) {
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

    fn worst(bands: &[Band], rate: f64) -> f64 {
        let (want, got): (Vec<_>, Vec<_>) = bands.iter().map(|b| (b.coef(), b.coef_at(rate))).unzip();
        let off = |f: f64| (total_db(&want, f) - got.iter().map(|c| c.db_at(f, rate)).sum::<f64>()).abs();
        (0..400).map(|i| 20.0 * 1000f64.powf(i as f64 / 400.0)).map(off).fold(0.0, f64::max)
    }

    #[test]
    fn the_curve_is_the_same_at_other_rates() {
        assert_eq!(worst(&user_eq(), RATE), 0.0);
        assert!(worst(&user_eq(), 48_000.0) < 0.1, "{}", worst(&user_eq(), 48_000.0));
        assert!(worst(&user_eq(), 44_100.0) < 0.2, "{}", worst(&user_eq(), 44_100.0));
    }

    /// Every slider position gives a filter that settles, and in the range music lives in, the right curve.
    #[test]
    fn no_setting_makes_an_unstable_filter() {
        use Kind::*;
        for kind in [Peak, LowShelf, HighShelf, LowPass, HighPass, Notch] {
            for f in (0..=30).map(|i| 20.0 * 1000f32.powf(i as f32 / 30.0)) {
                for gain in [-12.0, -6.0, -0.1, 0.0, 0.1, 6.0, 12.0] {
                    for q in [0.5, 0.707, 2.0, 10.0] {
                        let b = Band::new(kind, f, gain, q);
                        for rate in [44_100.0, 48_000.0, 192_000.0] {
                            let c = b.coef_at(rate);
                            assert!(c.stable(), "{b:?} at {rate}: {c:?}");
                        }
                        if f <= 12_000.0 && kind == Peak {
                            assert!(worst(&[b], 48_000.0) < 0.8, "{b:?}: {}", worst(&[b], 48_000.0));
                        }
                    }
                }
            }
        }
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
            Leveler { amount, ..Default::default() }.run(&mut x, 96);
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
