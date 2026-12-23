//! Settings, stored as plain `key = value` lines in %APPDATA%\arctmix\config.txt.
use crate::dsp::{Band, Kind, tone_bands};
use std::path::PathBuf;

pub const CHANNELS: usize = 4;
/// Wide enough for the curves AutoEq makes.
pub const Q_MIN: f32 = 0.1;
pub const NAMES: [&str; CHANNELS] = ["Game", "Chat", "Media", "Aux"];
/// What has an equalizer: the channels, and after them the microphone.
pub const EQS: [&str; CHANNELS + 1] = ["Game", "Chat", "Media", "Aux", "Mic"];
pub const MIC: usize = crate::link::MIC;
/// Before the channel's name on the lines of `Config::tuned`.
const OWN: &str = "default-";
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
    /// Preamp in dB. Below zero it makes room for the boosts of a loaded curve.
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
    /// What "Default tuning" loads on a channel until the user saves their own.
    pub fn factory(ch: usize) -> Self {
        Self::tuned(if ch == 2 { 3.0 } else { 2.0 })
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

/// What the plug-in applies to one channel.
#[derive(Clone, PartialEq, Debug)]
pub struct Params {
    pub bands: Vec<Band>,
    pub gain: f32,
    pub level: f32,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Config {
    pub eq: [Eq; EQS.len()],
    /// The user's own default tuning per channel, in place of `Eq::factory`.
    pub tuned: [Option<Eq>; CHANNELS],
    pub volume: [f32; CHANNELS],
    pub mute: [bool; CHANNELS],
    pub master: f32,
    /// Which channel each program plays on, by exe name in lower case.
    pub routes: Vec<(String, usize)>,
    /// Skip the EQ while the headset is off and the base station plays to its line out.
    pub flat_when_off: bool,
    /// -1 all game .. 1 all chat.
    pub chatmix: f32,
    pub lock_volume: bool,
    /// Close the other vendor's software whenever this app starts, so the two never fight over the headset.
    pub close_rival: bool,
    /// Replace the exe when GitHub has a newer release.
    pub auto_update: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            eq: [Eq::factory(0), Eq::flat(), Eq::factory(2), Eq::flat(), Eq::flat()],
            tuned: [const { None }; CHANNELS],
            volume: [1.0; CHANNELS],
            mute: [false; CHANNELS],
            master: 1.0,
            routes: vec![],
            flat_when_off: false,
            chatmix: 0.0,
            lock_volume: false,
            close_rival: false,
            auto_update: true,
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
            "chatmix = {}\nlock_volume = {}\nclose_rival = {}\nauto_update = {}\nmaster = {}\nflat_when_off = {}\n",
            self.chatmix, self.lock_volume, self.close_rival, self.auto_update, self.master, self.flat_when_off
        );
        for (app, ch) in &self.routes {
            o += &format!("route.{app} = {}\n", NAMES[*ch].to_lowercase());
        }
        for i in 0..CHANNELS {
            o += &format!("{0}.volume = {1}\n{0}.mute = {2}\n", NAMES[i].to_lowercase(), self.volume[i], self.mute[i]);
        }
        let own = NAMES.iter().zip(&self.tuned).filter_map(|(n, e)| Some((format!("{OWN}{n}"), e.as_ref()?)));
        for (name, e) in EQS.iter().map(|n| n.to_string()).zip(&self.eq).chain(own) {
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
                "auto_update" => c.auto_update = v == "true",
                "flat_when_off" => c.flat_when_off = v == "true",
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
                    let (own, name) = name.strip_prefix(OWN).map_or((false, name), |n| (true, n));
                    let Some(ch) = EQS.iter().position(|n| n.eq_ignore_ascii_case(name)) else { continue };
                    let e = match c.tuned.get_mut(ch) {
                        Some(t) if own => t.get_or_insert_with(|| Eq::factory(ch)),
                        None if own => continue, // the microphone has none
                        _ => &mut c.eq[ch],
                    };
                    let parts: Vec<&str> = v.split_whitespace().collect();
                    match (field, parts.as_slice()) {
                        ("volume", [x]) if ch < CHANNELS && !own => {
                            if let Some(x) = num(x, 0.0, 1.0) {
                                c.volume[ch] = x
                            }
                        }
                        ("mute", _) if ch < CHANNELS && !own => c.mute[ch] = v == "true",
                        ("on", _) => e.on = v == "true",
                        ("boost", [b]) => {
                            if let Some(x) = num(b, -12.0, 12.0) {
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
                                (slot, kind, num(f, 20.0, 20_000.0), num(g, -12.0, 12.0), num(q, Q_MIN, 10.0))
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

    /// Repeats the change from one state to another. What that change did not touch, or what volume keys, the dial or
    /// the tray have moved since, stays: undo must never make the sound suddenly loud.
    pub fn redo(&mut self, from: &Self, to: &Self) {
        fn one<T: PartialEq + Clone>(now: &mut T, from: &T, to: &T) {
            if from != to && now == from {
                *now = to.clone();
            }
        }
        // locking again would pull a master that was moved since up to 100%
        let moved = to.lock_volume && self.master != from.master;
        for c in 0..EQS.len() {
            one(&mut self.eq[c], &from.eq[c], &to.eq[c]);
        }
        for c in 0..CHANNELS {
            one(&mut self.tuned[c], &from.tuned[c], &to.tuned[c]);
            one(&mut self.volume[c], &from.volume[c], &to.volume[c]);
            one(&mut self.mute[c], &from.mute[c], &to.mute[c]);
        }
        one(&mut self.master, &from.master, &to.master);
        one(&mut self.routes, &from.routes, &to.routes);
        one(&mut self.flat_when_off, &from.flat_when_off, &to.flat_when_off);
        one(&mut self.chatmix, &from.chatmix, &to.chatmix);
        if !moved {
            one(&mut self.lock_volume, &from.lock_volume, &to.lock_volume);
        }
        one(&mut self.close_rival, &from.close_rival, &to.close_rival);
        one(&mut self.auto_update, &from.auto_update, &to.auto_update);
        // the lock may have been set from the tray since
        self.set_master(if self.lock_volume { 1.0 } else { self.master });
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

    /// The same for the microphone, whose volume and mute are Windows' own.
    pub fn mic_params(&self) -> Params {
        let e = &self.eq[MIC];
        Params { bands: e.active(), gain: 10f32.powf(e.boost / 20.0), level: e.level }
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

/// The other way round. The base station has 12 steps per side and rounds down to the next one, so each
/// step is sent as the smallest number that still lands on it.
pub fn chatmix_to_dial(v: f32) -> [u8; 2] {
    let side = |away: f32| 100 - (100 * (away.clamp(0.0, 1.0) * 12.0).round() as u32 / 12) as u8;
    [side(v), side(-v)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::Chain;

    #[test]
    fn settings_survive_a_round_trip() {
        let mut c = Config { chatmix: -0.25, lock_volume: true, close_rival: true, auto_update: false, ..Default::default() };
        c.eq[3].bands[4] = Band { on: false, kind: Kind::Notch, freq: 1234.5, gain: 0.0, q: 7.0 };
        (c.eq[1].boost, c.eq[2].boost, c.eq[MIC].boost) = (3.5, -5.8, 2.0);
        (c.volume[2], c.mute[3], c.flat_when_off) = (0.4, true, true);
        c.set_master(0.9);
        c.set_route("My Game = 2.exe", 3);
        c.tuned[1] = Some(Eq { boost: -4.0, ..c.eq[3].clone() });
        assert_eq!(Config::parse(&c.text()), c);
        let odd = Config::parse("mic.volume = 0.2\nmic.mute = true\nroute.game = mic");
        assert_eq!(odd, Config::default(), "the microphone is no channel for programs");
        assert_eq!(Config::parse("default-mic.boost = 3"), Config::default(), "and has no default tuning");
        let c = Config::parse("default-game.volume = 0.2\ndefault-game.mute = true");
        assert_eq!((c.volume[0], c.mute[0]), (1.0, false), "a saved tuning holds no fader");
    }

    #[test]
    fn damaged_settings_never_reach_the_audio() {
        let c = Config::parse(
            "chatmix = NaN\ngame.boost = 900\ngame.band1 = on peak inf 5 1\ngame.band2 = on peak 99999 -80 0\ngame.band99 = on peak 1 1 1\nnonsense\ngame.tone = 1 2",
        );
        let d = Config::default();
        assert_eq!((c.chatmix, c.eq[0].boost, c.eq[0].bands[0], c.eq[0].tone), (0.0, 12.0, d.eq[0].bands[0], d.eq[0].tone));
        assert_eq!((c.eq[0].bands[1].freq, c.eq[0].bands[1].gain, c.eq[0].bands[1].q), (20_000.0, -12.0, Q_MIN));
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
        assert_eq!([0.0, 0.5, -1.0, 0.09, 0.02].map(chatmix_to_dial), [[100, 100], [50, 100], [100, 0], [92, 100], [100, 100]]);
    }
}
