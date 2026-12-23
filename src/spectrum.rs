//! What the headset plays, as columns for the equalizer's graph.
use std::f32::consts::PI;

/// Evenly spread over the graph's log scale, the first at 20 Hz and the last at 20 kHz.
pub const COLUMNS: usize = 96;
/// Samples per picture: 85 ms at 48 kHz, enough to tell bass notes apart.
const SIZE: usize = 4096;
/// Full height to nothing takes about a second.
const FALL: f32 = 0.03;

pub struct Spectrum {
    /// The last `SIZE` samples, oldest first.
    heard: Vec<f32>,
    /// Heights, 0..1.
    pub columns: [f32; COLUMNS],
}

impl Default for Spectrum {
    fn default() -> Self {
        Self { heard: vec![0.0; SIZE], columns: [0.0; COLUMNS] }
    }
}

impl Spectrum {
    pub fn hear(&mut self, samples: &[f32], channels: usize) {
        self.heard.extend(samples.chunks_exact(channels).map(|f| f.iter().sum::<f32>() / channels as f32));
        self.heard.drain(..self.heard.len() - SIZE);
    }
    /// Columns jump up and sink back. Without a rate there is silence. Returns whether anything moved.
    pub fn step(&mut self, rate: Option<f32>) -> bool {
        let now = match rate {
            Some(r) => heights(&self.heard, r),
            None => {
                self.heard.fill(0.0);
                [0.0; COLUMNS]
            }
        };
        let old = self.columns;
        for (c, n) in self.columns.iter_mut().zip(now) {
            *c = n.max(*c - FALL);
        }
        old != self.columns
    }
}

/// The power in each column's range on a 60 dB scale, so equally loud octaves stand equally high.
fn heights(x: &[f32], rate: f32) -> [f32; COLUMNS] {
    let n = x.len();
    let mut z: Vec<[f32; 2]> = x.iter().enumerate().map(|(i, x)| [x * (0.5 - 0.5 * (2.0 * PI * i as f32 / n as f32).cos()), 0.0]).collect();
    fft(&mut z);
    // power below each bin's upper edge; a full-scale sine adds up to 1. In f64, or loud bass would drown quiet treble
    let mut sum = 0.0;
    let below: Vec<f64> = z[..n / 2]
        .iter()
        .map(|[re, im]| {
            sum += ((re * re + im * im) * 32.0 / 3.0 / (n * n) as f32) as f64;
            sum
        })
        .collect();
    let up_to = |column: f32| {
        let bin = (20.0 * 1000f32.powf(column / (COLUMNS - 1) as f32) * n as f32 / rate - 0.5).clamp(0.0, (n / 2 - 1) as f32);
        let i = (bin as usize).min(n / 2 - 2);
        below[i] + (below[i + 1] - below[i]) * (bin - i as f32) as f64
    };
    std::array::from_fn(|c| {
        let power = up_to(c as f32 + 0.5) - up_to(c as f32 - 0.5);
        ((10.0 * power.max(1e-12).log10() + 72.0) / 60.0).clamp(0.0, 1.0) as f32
    })
}

/// In place; the length must be a power of two.
fn fft(z: &mut [[f32; 2]]) {
    let n = z.len();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - n.trailing_zeros());
        if i < j {
            z.swap(i, j);
        }
    }
    let mut half = 1;
    while half < n {
        for k in 0..half {
            let (sin, cos) = (-PI * k as f32 / half as f32).sin_cos();
            for a in (k..n).step_by(2 * half) {
                let ([ar, ai], [br, bi]) = (z[a], z[a + half]);
                let (r, i) = (br * cos - bi * sin, br * sin + bi * cos);
                (z[a], z[a + half]) = ([ar + r, ai + i], [ar - r, ai - i]);
            }
        }
        half *= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loud_bass_leaves_the_treble_empty() {
        let tone: Vec<f32> = (0..SIZE).map(|i| (2.0 * PI * 60.0 * i as f32 / 48_000.0).sin()).collect();
        assert!(heights(&tone, 48_000.0)[70..].iter().all(|h| *h < 0.01));
    }

    #[test]
    fn a_tone_stands_where_the_graph_has_its_frequency() {
        for (rate, freq) in [(48_000.0, 63.0), (48_000.0, 1000.0), (44_100.0, 8000.0), (96_000.0, 1000.0)] {
            let mut s = Spectrum::default();
            let tone: Vec<f32> = (0..2 * SIZE).flat_map(|i| [(2.0 * PI * freq * (i as f32 / rate)).sin() * 0.05; 2]).collect();
            tone.chunks(960).for_each(|c| s.hear(c, 2));
            assert!(s.step(Some(rate)));
            let top = (0..COLUMNS).max_by(|a, b| s.columns[*a].total_cmp(&s.columns[*b])).unwrap();
            let want = (freq / 20.0f32).log10() / 3.0 * (COLUMNS - 1) as f32;
            assert!((top as f32 - want).abs() <= 2.0, "{freq} Hz at {rate}: column {top}, not {want}");
            assert!(s.columns[COLUMNS - 1] < 0.05 && (0.5..0.8).contains(&s.columns[top]), "-26 dB: {}", s.columns[top]);
            for _ in 0..40 {
                s.step(None);
            }
            assert!(s.columns == [0.0; COLUMNS] && !s.step(None), "silence sinks to nothing and then needs no repaint");
        }
    }
}
