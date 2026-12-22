//! The app's side of the audio plug-in: hands it the settings and finds out which program each stream belongs to.
//! Windows does not tell a plug-in whose sound it gets. But the level Windows shows for a program is the highest peak
//! among the last ten blocks that left the plug-in, to the last bit (measured on build 26300). So a level that turns
//! up in the history of one stream gives the program away.
use crate::audio::{CHANNELS, Params};
use crate::dsp::{Band, Coef};
use crate::link::*;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::core::{HSTRING, Interface, Result};

struct Shared {
    view: View,
    /// Program id and channel.
    routes: Mutex<Vec<(u32, usize)>>,
    quit: AtomicBool,
}

/// The connection to the plug-in. Dropping it lets sound pass through untouched again.
pub struct Plugin {
    shared: Arc<Shared>,
    rate: f64,
    /// Filters worked out so far: a drag changes one band, and the others need no new design.
    known: Mutex<Vec<(Band, Coef)>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Plugin {
    /// Fails when the plug-in is not installed or Windows did not load it.
    pub fn open(headset: &str, params: &[Params]) -> Result<Self> {
        unsafe {
            let view = View::open()?;
            // an empty stream shows whether Windows runs the plug-in on this output: a slot changes hands
            let turns = || view.streams.iter().map(|s| s.turn.load(Acquire)).collect::<Vec<_>>();
            let before = turns();
            let probe: IAudioClient = crate::route::enumerator()?.GetDevice(&HSTRING::from(headset))?.Activate(CLSCTX_ALL, None)?;
            let format = probe.GetMixFormat()?;
            let rate = (*format).nSamplesPerSec;
            let r = probe.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 0, 0, format, None);
            CoTaskMemFree(Some(format as _));
            r?;
            probe.Start()?;
            let runs = (0..100).any(|_| {
                std::thread::sleep(Duration::from_millis(10));
                turns() != before
            });
            let _ = probe.Stop(); // or the headset would never turn itself off
            if !runs {
                return Err(windows::core::Error::new(windows::Win32::Foundation::E_FAIL, "Windows does not run the plug-in"));
            }
            let shared = Arc::new(Shared { view, routes: Default::default(), quit: false.into() });
            let mut p = Self { shared: shared.clone(), rate: rate as f64, known: Default::default(), thread: None };
            p.set(params);
            shared.view.rate.store(rate, Relaxed);
            shared.view.fallback.store(0, Relaxed);
            shared.view.alive.store(GetTickCount64(), Release);
            let device = headset.to_string();
            p.thread = std::thread::Builder::new()
                .name("pairing".into())
                .spawn(move || {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    pair(&shared, &device)
                })
                .ok();
            Ok(p)
        }
    }

    pub fn set(&self, params: &[Params]) {
        let mut known = self.known.lock().unwrap();
        let mut used = vec![];
        for (channel, p) in self.shared.view.channels.iter().zip(params) {
            let mut s = Setting { gain: p.gain, level: p.level, ..Setting::PLAIN };
            for (c, b) in s.coefs.iter_mut().zip(&p.bands) {
                *c = known.iter().find(|k| k.0 == *b).map_or_else(|| b.coef_at(self.rate), |k| k.1);
                used.push((*b, *c));
            }
            channel.write(&s);
        }
        *known = used;
    }
    /// The programs that play and the channel for each.
    pub fn route(&self, routes: Vec<(u32, usize)>) {
        *self.shared.routes.lock().unwrap() = routes;
    }
    /// Highest level per channel since the last call, 0..1.
    pub fn peaks(&self) -> [f32; CHANNELS] {
        std::array::from_fn(|i| f32::from_bits(self.shared.view.channels[i].peak.swap(0, Relaxed)).clamp(0.0, 1.0))
    }
}

impl Drop for Plugin {
    fn drop(&mut self) {
        self.shared.quit.store(true, Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.shared.view.alive.store(0, Release);
    }
}

/// What is known about the stream in one slot.
#[derive(Clone, Default)]
struct Guess {
    turn: u32,
    blocks: u32,
    /// Looks since the last new block.
    idle: u32,
    pid: Option<u32>,
    hits: Vec<Hit>,
}
/// How well a program fits a stream.
#[derive(Clone)]
struct Hit {
    pid: u32,
    score: u32,
    level: f32,
}
impl Guess {
    fn playing(&self) -> bool {
        self.idle < 50
    }
    /// Counts one match. A second level settles it, or one that stays for long, as with a steady tone.
    fn hit(&mut self, pid: u32, level: f32) {
        let mut old = self.hits.iter().position(|h| h.pid == pid).map_or(Hit { pid, score: 0, level: 0.0 }, |i| self.hits.swap_remove(i));
        old.score += if old.level == level { 1 } else { 50 };
        old.level = level;
        let rival = self.hits.iter().map(|h| h.score).max().unwrap_or(0);
        if old.score >= 100 && old.score > rival * 3 {
            self.pid = Some(pid);
        }
        self.hits.push(old);
    }
}

/// Matches program levels against the streams. A level found in more than one stream proves nothing.
fn compare(link: &Link, guesses: &mut [Guess], levels: &[(u32, f32)]) {
    for (pid, level) in levels.iter().filter(|l| l.1 > 0.0) {
        let mut found = (0..STREAMS).filter(|i| guesses[*i].playing() && link.streams[*i].peaks.iter().any(|p| p.load(Relaxed) == level.to_bits()));
        if let (Some(i), None) = (found.next(), found.next())
            && guesses[i].pid.is_none()
        {
            guesses[i].hit(*pid, *level);
        }
    }
}

/// Notes which slots play something new. Returns whether any of them still needs a program.
fn look(link: &Link, guesses: &mut [Guess]) -> bool {
    for (s, g) in link.streams.iter().zip(guesses.iter_mut()) {
        let (turn, blocks) = (s.turn.load(Acquire), s.blocks.load(Acquire));
        if turn != g.turn {
            *g = Guess { turn, blocks: blocks.wrapping_sub(1), ..Default::default() };
        }
        let moved = blocks != g.blocks && s.owner.load(Relaxed) != 0;
        g.idle = if moved { 0 } else { g.idle.saturating_add(1) };
        g.blocks = blocks;
    }
    guesses.iter().any(|g| g.playing() && g.pid.is_none())
}

/// Tells every stream its channel, and the rest where to go meanwhile.
fn assign(link: &Link, guesses: &[Guess], routes: &[(u32, usize)]) {
    let channel = |pid: u32| routes.iter().find(|r| r.0 == pid).map_or(NONE, |r| r.1 as u32);
    for (s, g) in link.streams.iter().zip(guesses) {
        if let Some(pid) = g.pid {
            s.channel.store(channel(pid), Relaxed);
        }
    }
    // when all programs without a stream play on one channel, a new stream must belong there
    let mut open = routes.iter().filter(|r| !guesses.iter().any(|g| g.playing() && g.pid == Some(r.0))).map(|r| r.1 as u32);
    let first = open.next().unwrap_or(0);
    link.fallback.store(if open.all(|c| c == first) { first } else { 0 }, Relaxed);
}

fn meters(device: &str) -> Result<Vec<(u32, IAudioMeterInformation)>> {
    unsafe {
        let m: IAudioSessionManager2 = crate::route::enumerator()?.GetDevice(&HSTRING::from(device))?.Activate(CLSCTX_ALL, None)?;
        let list = m.GetSessionEnumerator()?;
        (0..list.GetCount()?)
            .map(|i| {
                let s: IAudioSessionControl2 = list.GetSession(i)?.cast()?;
                Ok((s.GetProcessId().unwrap_or(0), s.cast()?))
            })
            .collect()
    }
}

fn pair(s: &Shared, device: &str) {
    let link: &Link = &s.view;
    let mut guesses = vec![Guess { idle: u32::MAX, ..Default::default() }; STREAMS];
    let (mut sessions, mut age) = (vec![], u32::MAX);
    while !s.quit.load(Acquire) {
        link.alive.store(unsafe { GetTickCount64() }, Release);
        let searching = look(link, &mut guesses);
        if searching {
            // a new program shows up as a new session
            if age >= 50 {
                (sessions, age) = (meters(device).unwrap_or_default(), 0);
            }
            age += 1;
            let levels: Vec<_> = sessions.iter().filter_map(|(pid, m)| Some((*pid, unsafe { m.GetPeakValue() }.ok()?))).collect();
            look(link, &mut guesses); // the levels may come from a block after the first look
            compare(link, &mut guesses, &levels);
        } else {
            age = u32::MAX;
        }
        assign(link, &guesses, &s.routes.lock().unwrap());
        std::thread::sleep(Duration::from_millis(if searching { 4 } else { 50 }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link() -> Box<Link> {
        // all atomics, for which zero is a valid value
        unsafe { Box::<Link>::new_zeroed().assume_init() }
    }

    /// Three programs with different sound, two of them starting together, are told apart from their levels alone.
    #[test]
    fn levels_tell_programs_apart() {
        let (l, mut g) = (link(), vec![Guess { idle: u32::MAX, ..Default::default() }; STREAMS]);
        let streams: Vec<_> = (0..3).map(|_| l.claim(9).unwrap()).collect();
        let routes = [(100, 0), (200, 2), (300, 1)];
        for block in 1..20u32 {
            let level = |i: u32| (block * (7 + i * 4) % 31) as f32 / 40.0 + i as f32 * 0.001 + 0.01;
            for (i, s) in streams.iter().enumerate() {
                s.heard(level(i as u32));
            }
            assert_eq!(look(&l, &mut g), block <= 2, "{block}");
            compare(&l, &mut g, &[(200, level(0)), (300, level(1)), (100, level(2))]);
            assign(&l, &g, &routes);
        }
        assert_eq!(streams.iter().map(|s| s.channel.load(Relaxed)).collect::<Vec<_>>(), [2, 1, 0]);
        // the slot goes to another stream: what was known about it is void
        streams[0].owner.store(0, Relaxed);
        l.claim(9).unwrap().heard(0.5);
        assert!(look(&l, &mut g) && g[0].pid.is_none());
        assign(&l, &g, &routes);
        assert_eq!((streams[0].channel.load(Relaxed), l.fallback.load(Relaxed)), (NONE, 2), "only the program on Media has no stream");
    }

    #[test]
    fn equal_levels_prove_nothing() {
        let (l, mut g) = (link(), vec![Guess { idle: u32::MAX, ..Default::default() }; STREAMS]);
        let streams = [l.claim(9).unwrap(), l.claim(9).unwrap()];
        for _ in 0..50 {
            streams.iter().for_each(|s| s.heard(1.0));
            look(&l, &mut g);
            compare(&l, &mut g, &[(100, 1.0), (200, 1.0)]);
        }
        assert!(g[0].pid.is_none() && g[1].pid.is_none());
    }
}

/// Needs the plug-in installed on the output whose id is in ARCTMIX_TEST_OUTPUT, no other sound, and this app closed:
/// `cargo test --release live_sound -- --ignored --nocapture`
#[cfg(test)]
mod live {
    use super::*;
    use crate::config::Config;
    use std::f64::consts::TAU;
    use std::time::Instant;

    const FIRST: [f64; 12] = [40.0, 100.0, 380.0, 950.0, 1500.0, 2500.0, 4000.0, 7350.0, 8500.0, 10800.0, 14000.0, 18000.0];
    const SECOND: [f64; 12] = [60.0, 150.0, 450.0, 1100.0, 1700.0, 2800.0, 4500.0, 6500.0, 9200.0, 11500.0, 15000.0, 19000.0];
    const AMP: f64 = 1e-4; // hardly audible: the headset has no volume control of its own in Windows

    fn client(flags: u32) -> (IAudioClient, usize, f64) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let id = std::env::var("ARCTMIX_TEST_OUTPUT").unwrap();
            let c: IAudioClient = crate::route::enumerator().unwrap().GetDevice(&HSTRING::from(id)).unwrap().Activate(CLSCTX_ALL, None).unwrap();
            let f = c.GetMixFormat().unwrap();
            let (ch, rate) = ((*f).nChannels as usize, (*f).nSamplesPerSec as f64);
            c.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, f, None).unwrap();
            (c, ch, rate)
        }
    }

    /// Runs in a process of its own: one program that makes sound.
    #[test]
    #[ignore]
    fn live_player() {
        let Ok(which) = std::env::var("ARCTMIX_TEST_TONES") else { return };
        let tones = if which == "1" { FIRST } else { SECOND };
        unsafe {
            let (c, ch, rate) = client(0);
            let volume: ISimpleAudioVolume = c.GetService().unwrap();
            volume.SetMasterVolume(std::env::var("ARCTMIX_TEST_VOLUME").unwrap().parse().unwrap(), std::ptr::null()).unwrap();
            let r: IAudioRenderClient = c.GetService().unwrap();
            let size = c.GetBufferSize().unwrap();
            let (start, mut n) = (Instant::now(), 0u64);
            c.Start().unwrap();
            while start.elapsed() < Duration::from_secs(9) {
                let free = size - c.GetCurrentPadding().unwrap();
                let b = std::slice::from_raw_parts_mut(r.GetBuffer(free).unwrap() as *mut f32, free as usize * ch);
                for f in b.chunks_exact_mut(ch) {
                    let x: f64 = tones.iter().enumerate().map(|(i, t)| (TAU * (t * n as f64 / rate + i as f64 * 0.37)).sin() * AMP).sum();
                    f.fill(x as f32);
                    n += 1;
                }
                r.ReleaseBuffer(free, 0).unwrap();
                std::thread::sleep(Duration::from_millis(20));
            }
            volume.SetMasterVolume(1.0, std::ptr::null()).unwrap();
        }
    }

    /// Level of each tone in the output over one second, in dB relative to what the players send.
    fn record(tones: &[f64]) -> Vec<f64> {
        unsafe {
            let (c, ch, rate) = client(AUDCLNT_STREAMFLAGS_LOOPBACK);
            let cap: IAudioCaptureClient = c.GetService().unwrap();
            c.Start().unwrap();
            let mut x: Vec<f64> = vec![];
            let start = Instant::now();
            while x.len() < rate as usize && start.elapsed() < Duration::from_secs(4) {
                std::thread::sleep(Duration::from_millis(5));
                while cap.GetNextPacketSize().unwrap() > 0 {
                    let (mut data, mut n, mut flags) = (std::ptr::null_mut(), 0, 0);
                    cap.GetBuffer(&mut data, &mut n, &mut flags, None, None).unwrap();
                    x.extend(std::slice::from_raw_parts(data as *const f32, n as usize * ch).chunks_exact(ch).map(|f| f[1] as f64));
                    cap.ReleaseBuffer(n).unwrap();
                }
            }
            assert!(x.len() >= rate as usize, "recorded only {} frames", x.len());
            x.truncate(rate as usize); // whole periods of every tone
            let level = |t: &f64| {
                let (re, im) = x.iter().enumerate().fold((0.0, 0.0), |(re, im), (i, x)| {
                    let (s, c) = (TAU * t * i as f64 / rate).sin_cos();
                    (re + x * c, im + x * s)
                });
                20.0 * (2.0 * (re * re + im * im).sqrt() / rate / AMP).max(1e-9).log10()
            };
            tones.iter().map(level).collect()
        }
    }

    /// With the app itself running and the plug-in installed: a program it knows nothing about plays on Game.
    #[test]
    #[ignore]
    fn live_app() {
        let play = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["live_player", "--ignored"])
            .envs([("ARCTMIX_TEST_TONES", "1"), ("ARCTMIX_TEST_VOLUME", "1")])
            .stdout(std::process::Stdio::null())
            .spawn();
        std::thread::sleep(Duration::from_millis(1800));
        let p = Config::load().params(0, false, false);
        let coefs: Vec<_> = p.bands.iter().filter(|b| b.on).map(Band::coef).collect();
        let worst = FIRST.iter().zip(record(&FIRST)).fold(0f64, |w, (f, g)| {
            let want = crate::dsp::total_db(&coefs, *f) + 20.0 * (p.gain as f64).log10();
            println!("{f:>6} Hz: {g:+.3} dB, want {want:+.3}");
            w.max((g - want).abs())
        });
        println!("worst error {worst:.3} dB at gain {}", p.gain);
        let _ = play.unwrap().wait();
        assert!(worst < 0.15);
    }

    #[test]
    #[ignore]
    fn live_sound() {
        let device = std::env::var("ARCTMIX_TEST_OUTPUT").unwrap();
        let (_c, _, rate) = client(0);
        let mut cfg = Config::default(); // the tuned EQ on Game, none on Chat
        cfg.volume[1] = 0.5;
        let params: Vec<_> = (0..CHANNELS).map(|c| cfg.params(c, false, false)).collect();
        let t = Instant::now();
        let plugin = Plugin::open(&device, &params).unwrap();
        println!("rate {rate}, plug-in found after {:?}", t.elapsed());
        let play = |which: &str, volume: &str| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["live_player", "--ignored"])
                .envs([("ARCTMIX_TEST_TONES", which), ("ARCTMIX_TEST_VOLUME", volume)])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let (mut a, mut b) = (play("1", "1"), play("2", "0.5"));
        plugin.route(vec![(a.id(), 0), (b.id(), 1)]);
        let link = &plugin.shared.view;
        let paired = |c: u32| link.streams.iter().any(|s| s.owner.load(Relaxed) != 0 && s.channel.load(Relaxed) == c);
        let start = Instant::now();
        let (mut first, mut both) = (None, None);
        while both.is_none() && start.elapsed() < Duration::from_secs(3) {
            if first.is_none() && link.streams.iter().any(|s| s.owner.load(Relaxed) != 0 && s.peaks.iter().any(|p| p.load(Relaxed) != 0)) {
                first = Some(Instant::now());
            }
            if paired(0) && paired(1) {
                both = Some(Instant::now());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        println!("both programs found {:?} after the first sound", both.zip(first).map(|(b, f)| b - f));
        std::thread::sleep(Duration::from_millis(500));
        let (got_a, got_b) = (record(&FIRST), record(&SECOND));
        println!("peaks {:?}", plugin.peaks());
        let coefs: Vec<_> = params[0].bands.iter().filter(|b| b.on).map(Band::coef).collect();
        let mut worst = [0f64; 3];
        for (f, g) in FIRST.iter().zip(&got_a) {
            let want = crate::dsp::total_db(&coefs, *f);
            println!("game {f:>6} Hz: {g:+.3} dB, want {want:+.3}");
            worst[0] = worst[0].max((g - want).abs());
        }
        let want = 20.0 * (params[1].gain as f64 * 0.5).log10(); // the program's own volume counts too
        for (f, g) in SECOND.iter().zip(&got_b) {
            println!("chat {f:>6} Hz: {g:+.3} dB, want {want:+.3}");
            worst[1] = worst[1].max((g - want).abs());
        }
        drop(plugin);
        std::thread::sleep(Duration::from_millis(300));
        for (f, g) in FIRST.iter().zip(record(&FIRST)) {
            println!("app gone {f:>6} Hz: {g:+.3} dB");
            worst[2] = worst[2].max(g.abs());
        }
        println!("worst errors: game {:.3}, chat {:.3}, app gone {:.3} dB", worst[0], worst[1], worst[2]);
        let _ = (a.wait(), b.wait());
        assert!(both.is_some() && worst.iter().all(|w| *w < 0.15));
    }
}
