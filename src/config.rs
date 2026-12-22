//! Settings, stored as plain `key = value` lines in %APPDATA%\arctis\config.txt.
use crate::audio::Params;
use crate::dsp::{Band, Kind, tone_bands};
use std::path::PathBuf;

pub const NAMES: [&str; 5] = ["Game", "Chat", "Media", "Aux", "Mic"];
pub const MIC: usize = 4;
const KINDS: [(Kind, &str); 6] = [
    (Kind::Peak, "peak"),
    (Kind::LowShelf, "lowshelf"),
    (Kind::HighShelf, "highshelf"),
    (Kind::LowPass, "lowpass"),
    (Kind::HighPass, "highpass"),
    (Kind::Notch, "notch"),
];

#[derive(Clone, PartialEq, Debug)]
pub struct Eq {
    pub on: bool,
    pub bands: [Band; 10],
    pub tone: [f32; 3],
    pub boost: f32,
    pub level: f32,
}

impl Eq {
    pub fn flat() -> Self {
        let f = [31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
        Self { on: true, bands: f.map(|f| Band::new(Kind::Peak, f, 0.0, 0.707)), tone: [0.0; 3], boost: 0.0, level: 0.0 }
    }
    /// The tuning this app was built around, for the Arctis Nova Pro Wireless.
    pub fn tuned(bass: f32) -> Self {
        use Kind::*;
        let bands = [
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
        ];
        Self { bands: bands.map(|(k, f, g, q)| Band::new(k, f, g, q)), tone: [bass, 0.0, 0.0], ..Self::flat() }
    }
    pub fn active(&self) -> Vec<Band> {
        if !self.on {
            return vec![];
        }
        self.bands
            .into_iter()
            .chain(tone_bands(self.tone))
            .filter(|b| b.on && (b.gain != 0.0 || matches!(b.kind, Kind::LowPass | Kind::HighPass | Kind::Notch)))
            .collect()
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Config {
    pub eq: [Eq; 5],
    /// -1 all game .. 1 all chat.
    pub chatmix: f32,
    pub lock_volume: bool,
    /// Close SteelSeries GG whenever this app starts, so the two never fight over the headset.
    pub replace_gg: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self { eq: [Eq::tuned(2.0), Eq::flat(), Eq::tuned(3.0), Eq::flat(), Eq::flat()], chatmix: 0.0, lock_volume: false, replace_gg: false }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("arctis").join("config.txt")
    }
    pub fn load() -> Self {
        std::fs::read_to_string(Self::path()).map(|s| Self::parse(&s)).unwrap_or_default()
    }
    /// Writes a temporary file first, so a crash cannot leave half a config.
    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::path();
        std::fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, self.text())?;
        std::fs::rename(tmp, path)
    }

    fn text(&self) -> String {
        let mut o = format!("chatmix = {}\nlock_volume = {}\nreplace_gg = {}\n", self.chatmix, self.lock_volume, self.replace_gg);
        for (name, e) in NAMES.iter().zip(&self.eq) {
            let n = name.to_lowercase();
            o += &format!("{n}.on = {}\n{n}.tone = {} {} {}\n{n}.boost = {}\n{n}.level = {}\n", e.on, e.tone[0], e.tone[1], e.tone[2], e.boost, e.level);
            for (i, b) in e.bands.iter().enumerate() {
                let kind = KINDS.iter().find(|k| k.0 == b.kind).unwrap().1;
                o += &format!("{n}.band{} = {} {kind} {} {} {}\n", i + 1, if b.on { "on" } else { "off" }, b.freq, b.gain, b.q);
            }
        }
        o
    }

    /// Unknown or damaged lines keep their defaults; every number is clamped to its range.
    fn parse(text: &str) -> Self {
        let mut c = Self::default();
        let num = |s: &str, lo: f32, hi: f32| s.trim().parse::<f32>().ok().filter(|x| x.is_finite()).map(|x| x.clamp(lo, hi));
        for line in text.lines() {
            let Some((key, v)) = line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) else { continue };
            match key {
                "chatmix" => {
                    if let Some(x) = num(v, -1.0, 1.0) {
                        c.chatmix = x
                    }
                }
                "lock_volume" => c.lock_volume = v == "true",
                "replace_gg" => c.replace_gg = v == "true",
                _ => {
                    let Some((name, field)) = key.split_once('.') else { continue };
                    let Some(e) = NAMES.iter().position(|n| n.eq_ignore_ascii_case(name)).map(|i| &mut c.eq[i]) else { continue };
                    let parts: Vec<&str> = v.split_whitespace().collect();
                    match (field, parts.as_slice()) {
                        ("on", _) => e.on = v == "true",
                        ("boost", [b]) => {
                            if let Some(x) = num(b, 0.0, 12.0) {
                                e.boost = x
                            }
                        }
                        ("level", [l]) => {
                            if let Some(x) = num(l, 0.0, 1.0) {
                                e.level = x
                            }
                        }
                        ("tone", [b, m, t]) => {
                            if let (Some(b), Some(m), Some(t)) = (num(b, -12.0, 12.0), num(m, -12.0, 12.0), num(t, -12.0, 12.0)) {
                                e.tone = [b, m, t]
                            }
                        }
                        (band, [on, kind, f, g, q]) => {
                            let slot = band.strip_prefix("band").and_then(|n| n.parse::<usize>().ok()).and_then(|n| e.bands.get_mut(n.wrapping_sub(1)));
                            let kind = KINDS.iter().find(|k| k.1 == *kind).map(|k| k.0);
                            if let (Some(slot), Some(kind), Some(freq), Some(gain), Some(q)) =
                                (slot, kind, num(f, 20.0, 20_000.0), num(g, -12.0, 12.0), num(q, 0.5, 10.0))
                            {
                                *slot = Band { on: *on == "on", kind, freq, gain, q };
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        c
    }

    /// What the audio thread needs for one channel.
    pub fn params(&self, ch: usize) -> Params {
        let e = &self.eq[ch];
        let mix = match ch {
            0 => chatmix_gain(self.chatmix),
            1 => chatmix_gain(-self.chatmix),
            _ => 1.0,
        };
        Params { bands: e.active(), gain: mix * 10f32.powf(e.boost / 20.0), level: e.level }
    }
}

/// Sonar's ChatMix law: only the side the slider moves away from gets quieter.
fn chatmix_gain(toward_other: f32) -> f32 {
    let b = toward_other.clamp(0.0, 1.0);
    (1.0 - b) / (1.0 + b)
}

/// The headset dial reports game and chat 0..=100 with one side at 100.
pub fn dial_to_chatmix([game, chat]: [u8; 2]) -> f32 {
    (chat as f32 - game as f32) / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_survive_a_round_trip() {
        let mut c = Config { chatmix: -0.25, lock_volume: true, replace_gg: true, ..Default::default() };
        c.eq[3].bands[4] = Band { on: false, kind: Kind::Notch, freq: 1234.5, gain: 0.0, q: 7.0 };
        c.eq[1].boost = 3.5;
        assert_eq!(Config::parse(&c.text()), c);
    }

    #[test]
    fn damaged_settings_never_reach_the_audio() {
        let c = Config::parse(
            "chatmix = NaN\ngame.boost = 900\ngame.band1 = on peak inf 5 1\ngame.band2 = on peak 99999 -80 0\ngame.band99 = on peak 1 1 1\nnonsense\ngame.tone = 1 2",
        );
        let d = Config::default();
        assert_eq!((c.chatmix, c.eq[0].boost, c.eq[0].bands[0], c.eq[0].tone), (0.0, 12.0, d.eq[0].bands[0], d.eq[0].tone));
        assert_eq!((c.eq[0].bands[1].freq, c.eq[0].bands[1].gain, c.eq[0].bands[1].q), (20_000.0, -12.0, 0.5));
    }

    #[test]
    fn chatmix_follows_sonar() {
        let mut c = Config { chatmix: 0.5, ..Default::default() };
        assert!((20.0 * c.params(0).gain.log10() + 9.54).abs() < 0.01 && c.params(1).gain == 1.0 && c.params(2).gain == 1.0);
        c.chatmix = -1.0;
        assert!(c.params(1).gain == 0.0 && c.params(0).gain == 1.0);
        assert_eq!((dial_to_chatmix([100, 100]), dial_to_chatmix([50, 100]), dial_to_chatmix([100, 0])), (0.0, 0.5, -1.0));
    }
}
