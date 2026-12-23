//! What happens to the sound of one program, or to what one program hears from the microphone. Runs on Windows' audio thread: no allocation, no locks, no waiting.
use crate::dsp::{Chain, Leveler};
use crate::link::{FILTERS, Link, MIC, NONE, Setting, Stream};
use std::sync::atomic::Ordering::Relaxed;

pub struct Sound<'a> {
    link: &'a Link,
    slot: Option<&'a Stream>,
    mic: bool,
    rate: u32,
    chain: Chain,
    leveler: Leveler,
    gain: f32,
    want: f32,
    /// Channel and version of the settings in use; none while passing through.
    using: Option<(u32, u32)>,
    fresh: bool,
}

impl<'a> Sound<'a> {
    pub fn new(link: &'a Link, me: u32, rate: u32) -> Self {
        Self::with(link, rate, false, link.claim(me))
    }
    /// Takes no slot: the app looks for the program behind each slot, and would look for this one forever.
    pub fn mic(link: &'a Link, rate: u32) -> Self {
        Self::with(link, rate, true, None)
    }
    fn with(link: &'a Link, rate: u32, mic: bool, slot: Option<&'a Stream>) -> Self {
        let mut chain = Chain::default();
        chain.set_coefs(Setting::PLAIN.coefs.into_iter()); // allocates here, so it never has to later
        debug_assert_eq!(Setting::PLAIN.coefs.len(), FILTERS);
        Self { link, slot, mic, rate, chain, leveler: Leveler::default(), gain: 1.0, want: 1.0, using: None, fresh: true }
    }

    fn settings(&mut self, now: u64) {
        if !self.link.app_lives(now) || (if self.mic { &self.link.mic_rate } else { &self.link.rate }).load(Relaxed) != self.rate {
            if self.using.take().is_some() {
                self.apply(&Setting::PLAIN);
            }
            return;
        }
        let mine = self.slot.map_or(NONE, |s| s.channel.load(Relaxed));
        let c = match mine {
            _ if self.mic => MIC as u32,
            NONE => self.link.fallback.load(Relaxed),
            c => c,
        };
        let Some(channel) = (if self.mic { Some(&self.link.mic) } else { self.link.channels.get(c as usize) }) else { return };
        let seen = self.using.filter(|u| u.0 == c).map(|u| u.1);
        if let Some((version, s)) = channel.read(seen) {
            self.using = Some((c, version));
            self.apply(&s);
        }
    }
    fn apply(&mut self, s: &Setting) {
        self.chain.set_coefs(s.coefs.into_iter());
        self.leveler.amount = s.level;
        self.want = s.gain;
    }

    pub fn run(&mut self, frames: &mut [[f32; 2]], now: u64) {
        self.settings(now);
        // the app knows a program by its level, so an unknown one must not go fully silent: -100 dB is inaudible
        let unknown = self.slot.is_some_and(|s| s.channel.load(Relaxed) == NONE);
        let want = if unknown { self.want.max(1e-5) } else { self.want };
        if std::mem::take(&mut self.fresh) {
            self.gain = want; // a new sound starts at its level instead of fading to it
        }
        self.chain.run(frames);
        self.leveler.run(frames, (self.rate as usize / 1000).max(1));
        for f in frames.iter_mut() {
            self.gain += (want - self.gain) * 0.004; // 5 ms glide, no zipper noise
            *f = f.map(|x| x * self.gain);
        }
        let peak = peak(frames);
        if let Some(s) = self.slot {
            s.heard(peak);
        }
        if let Some(c) = self.using.and_then(|u| self.link.channel(u.0 as usize)) {
            c.peak.fetch_max(peak.to_bits(), Relaxed); // positive floats order like their bits
        }
    }
    /// The same for sound with one channel, as microphones have in calls.
    pub fn run_mono(&mut self, samples: &mut [f32], now: u64) {
        let mut both = [[0f32; 2]; 480];
        for part in samples.chunks_mut(both.len()) {
            let both = &mut both[..part.len()];
            both.iter_mut().zip(&*part).for_each(|(b, x)| *b = [*x; 2]);
            self.run(both, now);
            part.iter_mut().zip(both).for_each(|(x, b)| *x = b[0]);
        }
    }
}

impl Drop for Sound<'_> {
    fn drop(&mut self) {
        if let Some(s) = self.slot {
            s.owner.store(0, std::sync::atomic::Ordering::Release);
        }
    }
}

fn peak(frames: &[[f32; 2]]) -> f32 {
    frames.iter().flatten().fold(0.0, |m, x| m.max(x.abs()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::{Band, Coef, Kind};
    use std::f64::consts::TAU;

    fn link() -> Box<Link> {
        // all atomics, for which zero is a valid value
        unsafe { Box::<Link>::new_zeroed().assume_init() }
    }
    fn setting(gain: f32, db: f32) -> Setting {
        let mut s = Setting { gain, ..Setting::PLAIN };
        s.coefs[3] = Band::new(Kind::Peak, 1000.0, db, 1.0).coef_at(48_000.0);
        s
    }
    /// Level of a settled 1 kHz tone in dB, relative to what went in.
    fn level(s: &mut Sound, now: u64) -> f64 {
        let mut x: Vec<[f32; 2]> = (0..24_000).map(|i| [(TAU * i as f64 / 48.0).sin() as f32 * 0.1; 2]).collect();
        x.chunks_mut(480).for_each(|c| s.run(c, now));
        20.0 * (peak(&x[19_200..]) as f64 / 0.1).log10()
    }

    #[test]
    fn each_stream_gets_its_own_channel() {
        let l = link();
        l.alive.store(1000, Relaxed);
        l.rate.store(48_000, Relaxed);
        l.channels[0].write(&setting(1.0, 6.0));
        l.channels[2].write(&setting(0.5, 0.0));
        let (mut a, mut b) = (Sound::new(&l, 7, 48_000), Sound::new(&l, 7, 48_000));
        l.streams[1].channel.store(2, Relaxed);
        assert!((level(&mut a, 1000) - 6.0).abs() < 0.02, "unknown programs use the fallback");
        assert!((level(&mut b, 1000) + 6.02).abs() < 0.02);
        l.streams[0].channel.store(2, Relaxed);
        assert!((level(&mut a, 1000) + 6.02).abs() < 0.02, "a running stream can move");
        l.channels[2].peak.store(0, Relaxed);
        level(&mut b, 1000);
        assert!((f32::from_bits(l.channels[2].peak.load(Relaxed)) - 0.05).abs() < 1e-3);
    }

    #[test]
    fn sound_is_untouched_without_the_app() {
        let l = link();
        l.rate.store(48_000, Relaxed);
        l.channels[0].write(&setting(0.0, 6.0));
        let mut s = Sound::new(&l, 7, 48_000);
        let x: Vec<[f32; 2]> = (0..480).map(|i| [i as f32 / 480.0, -0.3]).collect();
        let mut y = x.clone();
        s.run(&mut y, 60_000);
        assert_eq!(x, y);
        l.alive.store(60_000, Relaxed);
        assert!(level(&mut s, 60_000) < -90.0 && l.streams[0].peaks[0].load(Relaxed) != 0, "inaudible, but still to be recognised");
        l.streams[0].channel.store(0, Relaxed);
        level(&mut s, 60_000);
        assert!(level(&mut s, 60_000) < -200.0, "muted");
        assert!(level(&mut s, 70_000).abs() < 0.01, "and back when it has gone");
        l.rate.store(44_100, Relaxed);
        l.alive.store(70_000, Relaxed);
        assert!(level(&mut s, 70_000).abs() < 0.01, "filters for another rate are not used");
    }

    #[test]
    fn the_microphone_has_its_own_settings_and_rate() {
        let l = link();
        l.alive.store(1000, Relaxed);
        l.rate.store(96_000, Relaxed);
        l.channels[0].write(&setting(0.0, 0.0));
        l.mic.write(&setting(1.0, 6.0));
        let mut m = Sound::mic(&l, 48_000);
        assert!(level(&mut m, 1000).abs() < 0.01, "no rate yet, so no filters for it");
        l.mic_rate.store(48_000, Relaxed);
        let mut mono: Vec<f32> = (0..24_100).map(|i| (TAU * i as f64 / 48.0).sin() as f32 * 0.1).collect();
        let mut both: Vec<[f32; 2]> = mono.iter().map(|x| [*x; 2]).collect();
        mono.chunks_mut(528).for_each(|c| m.run_mono(c, 1000));
        let mut m = Sound::mic(&l, 48_000);
        both.chunks_mut(480).for_each(|c| m.run(c, 1000));
        let top = mono[19_200..].iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!((20.0 * (top as f64 / 0.1).log10() - 6.0).abs() < 0.02, "{top}");
        assert!((top - peak(&both[19_200..])).abs() < 1e-4, "one channel or two make no difference");
        assert!(l.streams.iter().all(|s| s.owner.load(Relaxed) == 0), "and it takes no program's slot");
        let mut m = Sound::mic(&l, 48_000);
        let x = mono.clone();
        m.run_mono(&mut mono, 60_000);
        assert_eq!(x, mono, "untouched without the app");
    }

    /// Any program can write to the shared memory.
    #[test]
    fn damaged_settings_never_reach_the_ears() {
        let l = link();
        l.alive.store(1, Relaxed);
        l.rate.store(48_000, Relaxed);
        let mut s = Sound::new(&l, 7, 48_000);
        let wild = Coef { b: [1.0, 0.0, 0.0], a: [-2.1, 1.05] };
        let bad = [
            setting(f32::NAN, 0.0),
            setting(1e9, 0.0),
            Setting { level: -5.0, ..Setting::PLAIN },
            Setting { coefs: [wild; FILTERS], ..Setting::PLAIN },
            Setting { coefs: [Coef { b: [f64::INFINITY; 3], a: [0.0; 2] }; FILTERS], ..Setting::PLAIN },
        ];
        for b in bad {
            l.channels[0].write(&b);
            assert!(level(&mut s, 1).abs() < 0.01, "{b:?}");
        }
        l.mic.write(&setting(1.0, 6.0));
        for none in [MIC as u32, 99] {
            l.streams[0].channel.store(none, Relaxed);
            assert!(level(&mut s, 1).abs() < 0.01);
        }
    }

    #[test]
    fn slots_come_back() {
        let l = link();
        let old: Vec<_> = (0..64).map(|_| Sound::new(&l, 1, 48_000)).collect();
        assert!(Sound::new(&l, 1, 48_000).slot.is_none(), "one stream too many still plays, on the fallback channel");
        std::mem::forget(old); // the audio engine crashed
        assert!(Sound::new(&l, 2, 48_000).slot.is_some());
        let turn = l.streams[0].turn.load(Relaxed);
        drop(Sound::new(&l, 2, 48_000));
        assert!(l.streams[0].turn.load(Relaxed) != turn);
    }
}
