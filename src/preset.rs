//! EQ settings as text, in the format Equalizer APO reads and AutoEq writes: for presets, sharing and the clipboard.
use crate::config::{Eq, Q_MIN};
use crate::dsp::{Band, Kind, tone_bands};
use std::path::{Path, PathBuf};

/// AutoEq's curves for this headset (MIT, see assets/autoeq/LICENSE), named by who measured it and how.
pub const BUILT_IN: [(&str, &str); 4] = [
    ("AutoEq: Rtings", include_str!("../assets/autoeq/rtings.txt")),
    ("AutoEq: oratory1990, wired", include_str!("../assets/autoeq/oratory-wired.txt")),
    ("AutoEq: oratory1990, Bluetooth, ANC on", include_str!("../assets/autoeq/oratory-anc-on.txt")),
    ("AutoEq: oratory1990, Bluetooth, ANC off", include_str!("../assets/autoeq/oratory-anc-off.txt")),
];
const KINDS: [(Kind, &str); 6] =
    [(Kind::Peak, "PK"), (Kind::LowShelf, "LSC"), (Kind::HighShelf, "HSC"), (Kind::LowPass, "LPQ"), (Kind::HighPass, "HPQ"), (Kind::Notch, "NO")];

const NONE: &str = "No EQ found in that text";
const UNREADABLE: &str = "Nothing changed: that EQ has a filter this app cannot read";
const RANGE: &str = "Nothing changed: that EQ goes beyond \u{b1}12 dB, Q 0.1\u{2013}10 or 20 Hz\u{2013}20 kHz";
const TOO_MANY: &str = "Nothing changed: that EQ has more than 10 filters";

/// Bass, voice and treble follow the ten points as filters of their own.
pub fn text(e: &Eq) -> String {
    let mut o = format!("Preamp: {} dB\n", e.boost);
    for (i, b) in e.bands.into_iter().chain(tone_bands(e.tone).into_iter().filter(|b| b.gain != 0.0)).enumerate() {
        let kind = KINDS.iter().find(|k| k.0 == b.kind).unwrap().1;
        let gain = if b.kind.has_gain() { format!(" Gain {} dB", b.gain) } else { String::new() };
        o += &format!("Filter {}: {} {kind} Fc {} Hz{gain} Q {}\n", i + 1, if b.on { "ON" } else { "OFF" }, b.freq, b.q);
    }
    o
}

/// All or nothing: a curve that would come out different is refused, with the reason to show.
pub fn parse(s: &str) -> Result<Eq, &'static str> {
    let (mut boost, mut found) = (0.0, vec![]);
    for line in s.trim_start_matches('\u{feff}').lines() {
        let Some((key, rest)) = line.split_once(':') else { continue };
        let rest = rest.replace(',', ".").replace('\u{2212}', "-").to_lowercase();
        let words: Vec<&str> = rest.split_whitespace().collect();
        match key.split_whitespace().next().unwrap_or("").to_lowercase().as_str() {
            "preamp" => boost += number(words.first()).ok_or(UNREADABLE)?,
            "filter" if words.get(1) == Some(&"none") => {}
            "filter" => match (words.first(), filter(&words)) {
                (Some(&"on"), b) => found.push(b?),
                (Some(&"off"), Ok(b)) => found.push(Band { on: false, ..b }),
                (Some(&"off"), Err(_)) => {} // it does nothing anyway
                _ => return Err(UNREADABLE),
            },
            // left and right apart, or a curve that is not made of filters
            "channel" | "graphiceq" => return Err(UNREADABLE),
            _ => {}
        }
    }
    if found.is_empty() {
        return Err(NONE);
    }
    if !(-12.0..=12.0).contains(&boost) {
        return Err(RANGE);
    }
    let mut e = Eq { boost, ..Eq::flat() };
    for (i, b) in found.into_iter().enumerate() {
        if let Some(slot) = e.bands.get_mut(i) {
            *slot = b;
        } else if b.on {
            let tone = tone_bands([0.0; 3]).iter().position(|t| (t.kind, t.freq, t.q) == (b.kind, b.freq, b.q)).ok_or(TOO_MANY)?;
            e.tone[tone] = b.gain;
        }
    }
    Ok(e)
}
fn number(s: Option<&&str>) -> Option<f32> {
    s?.trim_end_matches("db").parse().ok().filter(|x: &f32| x.is_finite())
}
/// The words after `Filter 1:`, in lower case.
fn filter(words: &[&str]) -> Result<Band, &'static str> {
    let after = |name: &str| number(words.get(words.iter().position(|w| *w == name)? + 1));
    let kind = match words.get(1).copied().unwrap_or("") {
        "pk" | "peq" => Kind::Peak,
        "ls" | "lsc" => Kind::LowShelf,
        "hs" | "hsc" => Kind::HighShelf,
        "lp" | "lpq" => Kind::LowPass,
        "hp" | "hpq" => Kind::HighPass,
        "no" => Kind::Notch,
        _ => return Err(UNREADABLE),
    };
    let pass = matches!(kind, Kind::LowPass | Kind::HighPass);
    let freq = after("fc").ok_or(UNREADABLE)?;
    let gain = if kind.has_gain() { after("gain").ok_or(UNREADABLE)? } else { 0.0 };
    let q = after("q").or(pass.then_some(0.707)).ok_or(UNREADABLE)?;
    let fits = (20.0..=20_000.0).contains(&freq) && (-12.0..=12.0).contains(&gain) && (Q_MIN..=10.0).contains(&q);
    if fits { Ok(Band::new(kind, freq, gain, q)) } else { Err(RANGE) }
}

// ---- files ----

pub fn folder() -> PathBuf {
    crate::config::folder().join("presets")
}
/// The user's presets by name.
pub fn list() -> Vec<(String, PathBuf)> {
    let mut all: Vec<_> = std::fs::read_dir(folder())
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let p = f.ok()?.path();
            p.extension()?.eq_ignore_ascii_case("txt").then(|| Some((p.file_stem()?.to_string_lossy().into_owned(), p.clone())))?
        })
        .collect();
    all.sort_by_key(|p| p.0.to_lowercase());
    all
}
pub fn read(path: &Path) -> Option<String> {
    // an EQ takes under 1 KB; anything huge is some other file
    let small = std::fs::metadata(path).ok()?.len() < 100_000;
    small.then(|| std::fs::read(path).ok())?.map(|b| String::from_utf8_lossy(&b).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_eq_survives_the_trip_through_text() {
        let mut e = Eq { boost: -5.8, tone: [2.0, 0.0, -1.5], ..Eq::tuned(0.0) };
        e.bands[3].on = false;
        e.bands[4] = Band::new(Kind::Notch, 1234.5, 0.0, 7.0);
        e.bands[5] = Band::new(Kind::HighPass, 30.0, 0.0, 0.5);
        assert_eq!(parse(&text(&e)), Ok(e));
    }

    #[test]
    fn the_built_in_curves_load() {
        for (name, t) in BUILT_IN {
            let e = parse(t).unwrap_or_else(|m| panic!("{name}: {m}"));
            assert!(e.boost < 0.0 && e.bands.iter().all(|b| b.gain != 0.0), "{name}");
        }
        let e = parse(BUILT_IN[0].1).unwrap();
        assert_eq!((e.boost, e.bands[1], e.bands[5].kind), (-5.8, Band::new(Kind::Peak, 4875.0, 6.6, 1.76), Kind::HighShelf));
    }

    #[test]
    fn text_from_elsewhere_is_read_or_refused_whole() {
        let one = |t: &str| parse(t).map(|e| e.bands[0]);
        assert_eq!(one("\u{feff}# mine\r\nFilter: on peq fc 1000 hz gain \u{2212}3,5 dB q 2\r\n"), Ok(Band::new(Kind::Peak, 1000.0, -3.5, 2.0)));
        assert_eq!(one("Filter 1: ON HP Fc 30 Hz"), Ok(Band::new(Kind::HighPass, 30.0, 0.0, 0.707)));
        assert_eq!(one("Filter 1: ON None\nFilter 2: OFF PK Fc 0 Hz\nFilter 3: ON NO Fc 50 Hz Q 5").map(|b| b.kind), Ok(Kind::Notch));
        let good = "Filter 1: ON PK Fc 100 Hz Gain 1 dB Q 1\n";
        for (t, why) in [
            ("", NONE),
            ("hello: world", NONE),
            ("Filter 1: ON PK Fc 100 Hz Gain 1 dB BW Oct 1", UNREADABLE),
            ("Filter 1: ON PK Fc NaN Hz Gain 1 dB Q 1", UNREADABLE),
            ("Filter 1: ON PK Fc", UNREADABLE),
            ("Filter 1:", UNREADABLE),
            (&format!("Channel: L\n{good}"), UNREADABLE),
            (&format!("Preamp: loud\n{good}"), UNREADABLE),
            (&format!("Preamp: -30 dB\n{good}"), RANGE),
            (&format!("{good}Filter 2: ON PK Fc 100 Hz Gain 15 dB Q 1"), RANGE),
            (&good.repeat(11), TOO_MANY),
        ] {
            assert_eq!(parse(t), Err(why), "{t}");
        }
    }
}
