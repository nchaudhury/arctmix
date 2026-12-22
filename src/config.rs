//! Settings, stored as plain `key = value` lines in %APPDATA%\arctmix\config.txt.
use crate::audio::{CHANNELS, Params};
use crate::dsp::{Band, Kind, tone_bands};
use std::path::PathBuf;

pub const NAMES: [&str; CHANNELS] = ["Game", "Chat", "Media", "Aux"];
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
    /// The tuning this app was built around, for the supported headset.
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
    /// While on, every filter in a fixed order: the audio chain keeps each one's memory by its place.
    pub fn active(&self) -> Vec<Band> {
        if !self.on {
            return vec![];
        }
        self.bands.into_iter().chain(tone_bands(self.tone)).map(|b| Band { on: b.on && (b.gain != 0.0 || !b.kind.has_gain()), ..b }).collect()
    }
}

pub fn folder() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("arctmix")
}

#[derive(Clone, PartialEq, Debug)]
pub struct Config {
    pub eq: [Eq; CHANNELS],
    pub volume: [f32; CHANNELS],
    pub mute: [bool; CHANNELS],
    pub master: f32,
    /// Which channel each program plays on, by exe name in lower case.
    pub routes: Vec<(String, usize)>,
    /// Device id of the output programs play into; empty picks one.
    pub spare: String,
    /// Skip the EQ while the headset is off and the base station plays to its line out.
    pub flat_when_off: bool,
    /// Take the headset for this app alone, for the shortest delay.
    pub exclusive: bool,
    /// -1 all game .. 1 all chat.
    pub chatmix: f32,
    pub lock_volume: bool,
    /// Close the other vendor's software whenever this app starts, so the two never fight over the headset.
    pub close_rival: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            eq: [Eq::tuned(2.0), Eq::flat(), Eq::tuned(3.0), Eq::flat()],
            volume: [1.0; CHANNELS],
            mute: [false; CHANNELS],
            master: 1.0,
            routes: vec![],
            spare: String::new(),
            flat_when_off: false,
            exclusive: true,
            chatmix: 0.0,
            lock_volume: false,
            close_rival: false,
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        folder().join("config.txt")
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
        let mut o = format!(
            "chatmix = {}\nlock_volume = {}\nclose_rival = {}\nmaster = {}\nspare = {}\nflat_when_off = {}\nexclusive = {}\n",
            self.chatmix, self.lock_volume, self.close_rival, self.master, self.spare, self.flat_when_off, self.exclusive
        );
        for (app, ch) in &self.routes {
            o += &format!("route.{app} = {}\n", NAMES[*ch].to_lowercase());
        }
        for i in 0..CHANNELS {
            o += &format!("{0}.volume = {1}\n{0}.mute = {2}\n", NAMES[i].to_lowercase(), self.volume[i], self.mute[i]);
        }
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
            let Some((key, v)) = line.rsplit_once('=').map(|(k, v)| (k.trim(), v.trim())) else { continue };
            match key {
                "chatmix" => {
                    if let Some(x) = num(v, -1.0, 1.0) {
                        c.chatmix = x
                    }
                }
                "lock_volume" => c.lock_volume = v == "true",
                "close_rival" => c.close_rival = v == "true",
                "exclusive" => c.exclusive = v == "true",
                "flat_when_off" => c.flat_when_off = v == "true",
                "spare" => c.spare = v.into(),
                "master" => {
                    if let Some(x) = num(v, 0.0, 1.0) {
                        c.master = x
                    }
                }
                _ if key.starts_with("route.") => {
                    if let Some(ch) = NAMES.iter().position(|n| n.eq_ignore_ascii_case(v)) {
                        c.set_route(&key[6..], ch);
                    }
                }
                _ => {
                    let Some((name, field)) = key.split_once('.') else { continue };
                    let Some(ch) = NAMES.iter().position(|n| n.eq_ignore_ascii_case(name)) else { continue };
                    let e = &mut c.eq[ch];
                    let parts: Vec<&str> = v.split_whitespace().collect();
                    match (field, parts.as_slice()) {
                        ("volume", [x]) => {
                            if let Some(x) = num(x, 0.0, 1.0) {
                                c.volume[ch] = x
                            }
                        }
                        ("mute", _) => c.mute[ch] = v == "true",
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
        c.set_master(c.master); // the channel lines may come after the master's
        c
    }

    /// The master is a ceiling: lowering it takes louder channels down with it, raising it leaves them where they are.
    pub fn set_master(&mut self, v: f32) {
        self.master = v.clamp(0.0, 1.0);
        self.volume = self.volume.map(|x| x.min(self.master));
    }

    /// What the audio thread needs for one channel. `flat` skips the EQ but not the level controls.
    pub fn params(&self, ch: usize, flat: bool, muted: bool) -> Params {
        let e = &self.eq[ch];
        let mix = match ch {
            0 => chatmix_gain(self.chatmix),
            1 => chatmix_gain(-self.chatmix),
            _ => 1.0,
        };
        let gain = if muted || self.mute[ch] { 0.0 } else { mix * fader_gain(self.volume[ch]) * 10f32.powf(e.boost / 20.0) };
        Params { bands: if flat { vec![] } else { e.active() }, gain, level: e.level }
    }

    /// The channel a program plays on: the user's choice, else a guess from its name.
    pub fn route(&self, app: &str) -> usize {
        const CHAT: [&str; 9] = ["discord", "teams", "ms-teams", "zoom", "slack", "telegram", "whatsapp", "skype", "ts3client"];
        const MEDIA: [&str; 13] =
            ["chrome", "msedge", "msedgewebview2", "firefox", "brave", "opera", "vivaldi", "spotify", "vlc", "mpc-hc64", "foobar2000", "itunes", "applemusic"];
        let app = app.to_lowercase();
        if let Some(r) = self.routes.iter().find(|r| r.0 == app) {
            return r.1;
        }
        let one_of = |list: &[&str]| list.iter().any(|n| app == *n);
        if one_of(&CHAT) || app.starts_with("discord") {
            1
        } else if one_of(&MEDIA) {
            2
        } else {
            0
        }
    }

    pub fn set_route(&mut self, app: &str, ch: usize) {
        let app = app.to_lowercase();
        self.routes.retain(|r| r.0 != app);
        self.routes.push((app, ch));
    }
}

/// The curve Windows uses for volume sliders: half way is about -10.5 dB.
fn fader_gain(v: f32) -> f32 {
    v.powf(1.75)
}

/// The ChatMix law: only the side the slider moves away from gets quieter.
fn chatmix_gain(toward_other: f32) -> f32 {
    let b = toward_other.clamp(0.0, 1.0);
    (1.0 - b) / (1.0 + b)
}

/// The headset dial reports game and chat 0..=100 with one side at 100.
pub fn dial_to_chatmix([game, chat]: [u8; 2]) -> f32 {
    (chat as f32 - game as f32) / 100.0
}

/// The ChatMix a turn of the dial asks for. 0, 0 is a position not read yet (one side is always 100),
/// so the first reading after a connect does not replace the saved setting.
pub fn dial_moved(was: [u8; 2], now: [u8; 2]) -> Option<f32> {
    (was != [0, 0] && now != [0, 0] && was != now).then(|| dial_to_chatmix(now))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::Chain;

    #[test]
    fn settings_survive_a_round_trip() {
        let mut c = Config { chatmix: -0.25, lock_volume: true, close_rival: true, ..Default::default() };
        c.eq[3].bands[4] = Band { on: false, kind: Kind::Notch, freq: 1234.5, gain: 0.0, q: 7.0 };
        c.eq[1].boost = 3.5;
        (c.volume[2], c.mute[3], c.flat_when_off, c.exclusive) = (0.4, true, true, false);
        c.set_master(0.9);
        c.spare = "{0.0.0.00000000}.{abc}".into();
        c.set_route("My Game = 2.exe", 3);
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
    fn programs_go_where_the_user_put_them() {
        let mut c = Config::default();
        assert_eq!(["Discord", "DiscordCanary", "Spotify", "brave", "eldenring"].map(|a| c.route(a)), [1, 1, 2, 2, 0]);
        c.set_route("Spotify", 3);
        c.set_route("spotify", 0);
        assert_eq!((c.route("SPOTIFY"), c.routes.len()), (0, 1));
    }

    #[test]
    fn faders_mute_and_flat_mode_reach_the_audio() {
        let mut c = Config::default();
        c.volume[0] = 0.5;
        assert!((20.0 * c.params(0, false, false).gain.log10() + 10.5).abs() < 0.1, "same curve as Windows");
        assert!(c.params(0, true, false).bands.is_empty() && !c.params(0, false, false).bands.is_empty());
        assert_eq!(c.params(0, false, true).gain, 0.0);
        c.mute[2] = true;
        assert_eq!(c.params(2, false, false).gain, 0.0);
    }

    /// Dragging a point's gain through zero must not disturb the other filters.
    #[test]
    fn a_point_passing_zero_does_not_click() {
        let mut eq = Eq::tuned(2.0);
        eq.bands[1].gain = 0.1;
        let mut zero = eq.clone();
        zero.bands[1].gain = 0.0;
        let tone: Vec<[f32; 2]> = (0..48_000).map(|i| [(i as f32 * std::f32::consts::TAU * 60.0 / 96_000.0).sin() * 0.5; 2]).collect();
        let play = |first: &Eq| {
            let (mut chain, mut x) = (Chain::default(), tone.clone());
            chain.set(first.active().into_iter());
            chain.run(&mut x[..24_000]);
            chain.set(zero.active().into_iter());
            chain.run(&mut x[24_000..]);
            x
        };
        let worst = play(&eq).iter().zip(play(&zero)).skip(24_000).fold(0f32, |m, (a, b)| m.max((a[0] - b[0]).abs()));
        assert!(worst < 0.01, "{worst}");
    }

    #[test]
    fn channels_follow_the_master_down_but_not_up() {
        let mut c = Config { volume: [1.0, 0.7, 0.3, 0.0], ..Default::default() };
        c.set_master(0.5);
        assert_eq!(c.volume, [0.5, 0.5, 0.3, 0.0]);
        assert!((20.0 * c.params(0, false, false).gain.log10() + 10.5).abs() < 0.1, "the master must not count twice");
        c.set_master(1.0);
        assert_eq!(c.volume, [0.5, 0.5, 0.3, 0.0]);
        assert_eq!(Config::parse("master = 0.4\ngame.volume = 0.8").volume, [0.4; CHANNELS]);
    }

    #[test]
    fn chatmix_turns_down_one_side() {
        let mut c = Config { chatmix: 0.5, ..Default::default() };
        assert!(
            (20.0 * c.params(0, false, false).gain.log10() + 9.54).abs() < 0.01
                && c.params(1, false, false).gain == 1.0
                && c.params(2, false, false).gain == 1.0
        );
        c.chatmix = -1.0;
        assert!(c.params(1, false, false).gain == 0.0 && c.params(0, false, false).gain == 1.0);
        assert_eq!((dial_to_chatmix([100, 100]), dial_to_chatmix([50, 100]), dial_to_chatmix([100, 0])), (0.0, 0.5, -1.0));
        assert_eq!((dial_moved([0, 0], [100, 100]), dial_moved([100, 100], [0, 0]), dial_moved([100, 100], [100, 100])), (None, None, None));
        assert_eq!(dial_moved([100, 100], [50, 100]), Some(0.5));
    }
}
