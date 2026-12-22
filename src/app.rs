//! Ties the parts together: owns the settings, the audio graphs and the headset, and keeps them in step.
use crate::{
    audio::{Graph, Source},
    config::{Config, MIC, dial_to_chatmix},
    hid, route, sonar,
};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::System::Registry::*;
use windows::core::{HSTRING, Result, w};

/// Volume slots: the four channels, then the microphone, then the headset itself.
pub const HEADSET: usize = 5;

pub struct App {
    pub cfg: Config,
    saved: Config,
    pub devs: Option<sonar::Devices>,
    vols: Vec<Option<IAudioEndpointVolume>>,
    pub vol: [f32; 6],
    pub mute: [bool; 6],
    /// Volumes this app last set or accepted; the lock puts these back.
    held: [f32; 6],
    pub apps: Vec<route::App>,
    pub peaks: [f32; 5],
    pub gg: bool,
    pub autostart: bool,
    pub head: hid::State,
    pub headset: Option<hid::Headset>,
    main: Option<(Graph, sonar::Takeover)>,
    mic: Option<Graph>,
    ticks: u32,
}

impl App {
    pub fn new(headset: Option<hid::Headset>) -> Self {
        let cfg = Config::load();
        if cfg.replace_gg {
            sonar::close_gg();
        }
        Self {
            saved: cfg.clone(),
            cfg,
            devs: None,
            vols: vec![],
            vol: [1.0; 6],
            mute: [false; 6],
            held: [1.0; 6],
            apps: vec![],
            peaks: [0.0; 5],
            gg: false,
            autostart: autostart(None),
            head: Default::default(),
            headset,
            main: None,
            mic: None,
            ticks: 0,
        }
    }

    /// No devices and default settings; never saves.
    #[cfg(test)]
    pub fn demo() -> Self {
        let cfg = Config::default();
        Self {
            saved: cfg.clone(),
            cfg,
            devs: Some(sonar::Devices { channels: Default::default(), mic_in: None, mic_feed: None, mic_out: None, headphones: String::new() }),
            vols: vec![],
            vol: [1.0; 6],
            mute: [false; 6],
            held: [1.0; 6],
            apps: vec![],
            peaks: [0.0; 5],
            gg: false,
            autostart: true,
            head: Default::default(),
            headset: None,
            main: None,
            mic: None,
            ticks: 0,
        }
    }

    pub fn running(&self) -> bool {
        self.main.is_some()
    }

    /// Runs twice a second. Returns true when something visible changed.
    pub fn tick(&mut self, visible: bool) -> bool {
        self.ticks = self.ticks.wrapping_add(1);
        let before = (self.gg, self.running(), self.vol, self.mute, self.apps.clone(), self.devs.is_some());
        if self.ticks % 4 == 1 {
            self.gg = !sonar::gg_processes().is_empty();
        }
        if self.devs.is_none() && self.ticks % 4 == 1 {
            self.attach();
        }
        if self.gg {
            self.main = None;
            self.mic = None;
        } // never play alongside GG
        if let (Some(d), false) = (&self.devs, self.gg) {
            if self.main.is_none() {
                let sources = d.channels.iter().map(|c| Source { device: c.clone(), loopback: true }).collect();
                let params = (0..4).map(|c| self.cfg.params(c)).collect();
                // take over only once the graph exists, so a failure leaves the plug-in playing
                if let Ok(g) = Graph::start(sources, d.headphones.clone(), params)
                    && let Ok(t) = sonar::Takeover::begin()
                {
                    self.main = Some((g, t));
                }
                if let Some(h) = &self.headset {
                    h.set(hid::Set::DialEvents(true));
                }
            }
            // the real microphone opens only while some program listens to the virtual one
            if let (Some(mic), Some(feed), Some(out)) = (&d.mic_in, &d.mic_feed, &d.mic_out) {
                let used = route::in_use(out);
                if used && self.mic.is_none() {
                    self.mic = Graph::start(vec![Source { device: mic.clone(), loopback: false }], feed.clone(), vec![self.cfg.params(MIC)]).ok();
                } else if !used {
                    self.mic = None;
                }
            }
        }
        for (i, v) in self.vols.iter().enumerate() {
            if let Some(v) = v {
                unsafe {
                    if let (Ok(x), Ok(m)) = (v.GetMasterVolumeLevelScalar(), v.GetMute()) {
                        (self.vol[i], self.mute[i]) = (x, m.as_bool());
                    }
                }
            }
        }
        self.guard();
        if visible && let Some(d) = &self.devs {
            self.apps = route::apps(&d.channels);
        }
        if self.cfg != self.saved && self.cfg.save().is_ok() {
            self.saved = self.cfg.clone();
        }
        before != (self.gg, self.running(), self.vol, self.mute, self.apps.clone(), self.devs.is_some())
    }

    /// Volume keys and other programs change the default device, which is one of our channels.
    fn guard(&mut self) {
        for i in (0..4).chain([HEADSET]) {
            if !self.cfg.lock_volume {
                self.held[i] = self.vol[i];
            } else if (self.vol[i] - self.held[i]).abs() > 0.004 {
                self.set_volume(i, self.held[i]);
            }
        }
    }

    /// Locking raises the mix until its loudest channel is at 100 %, then holds it there.
    pub fn toggle_lock(&mut self) {
        self.cfg.lock_volume ^= true;
        if self.cfg.lock_volume {
            self.set_master(1.0);
            self.set_volume(HEADSET, 1.0);
        }
    }

    fn attach(&mut self) {
        self.devs = sonar::Devices::find().ok().flatten();
        self.vols = match &self.devs {
            Some(d) => d.channels.iter().map(Some).chain([d.mic_in.as_ref(), Some(&d.headphones)]).map(|id| id.and_then(|id| route::volume(id).ok())).collect(),
            None => vec![],
        };
        for (i, v) in self.vols.iter().enumerate() {
            if let Some(Ok(x)) = v.as_ref().map(|v| unsafe { v.GetMasterVolumeLevelScalar() }) {
                self.vol[i] = x;
            }
        }
        if self.cfg.lock_volume {
            self.set_master(1.0);
        }
    }

    /// After sleep, or when devices come and go: drop everything and find it again on the next tick.
    pub fn reset(&mut self) {
        (self.main, self.mic, self.devs, self.vols, self.ticks) = (None, None, None, vec![], 0);
        if let Some(h) = &self.headset {
            h.reopen();
        }
    }

    pub fn close_gg(&mut self) {
        sonar::close_gg();
        self.gg = false;
        self.ticks = 0;
    }

    /// Pushes changed EQ, gain or ChatMix settings to the audio threads.
    pub fn apply(&self) {
        if let Some((g, _)) = &self.main {
            g.set((0..4).map(|c| self.cfg.params(c)).collect());
        }
        if let Some(g) = &self.mic {
            g.set(vec![self.cfg.params(MIC)]);
        }
    }

    pub fn read_peaks(&mut self) {
        let fresh = |g: Option<&Graph>, n| g.map_or(vec![0.0; n], Graph::peaks);
        let now = fresh(self.main.as_ref().map(|m| &m.0), 4).into_iter().chain(fresh(self.mic.as_ref(), 1));
        for (p, n) in self.peaks.iter_mut().zip(now) {
            *p = n.max(*p * 0.82);
            if *p < 0.001 {
                *p = 0.0;
            }
        }
    }

    pub fn set_volume(&mut self, slot: usize, v: f32) {
        let v = v.clamp(0.0, 1.0);
        (self.vol[slot], self.held[slot]) = (v, v);
        if let Some(Some(e)) = self.vols.get(slot) {
            unsafe {
                let _ = e.SetMasterVolumeLevelScalar(v, std::ptr::null());
            }
        }
    }
    pub fn toggle_mute(&mut self, slot: usize) {
        self.mute[slot] = !self.mute[slot];
        if let Some(Some(e)) = self.vols.get(slot) {
            unsafe {
                let _ = e.SetMute(self.mute[slot], std::ptr::null());
            }
        }
    }

    /// Master is the loudest channel; moving it scales the four together, as Sonar does.
    pub fn master(&self) -> f32 {
        self.vol[..4].iter().fold(0.0, |m, v| m.max(*v))
    }
    pub fn set_master(&mut self, v: f32) {
        let old = self.master();
        for i in 0..4 {
            self.set_volume(i, if old < 0.001 { v } else { self.vol[i] / old * v });
        }
    }

    pub fn head_changed(&mut self, s: hid::State) {
        // the dial speaks for ChatMix only when it moves
        if self.running() && self.head.present && s.present && s.chatmix != self.head.chatmix {
            self.cfg.chatmix = dial_to_chatmix(s.chatmix);
            self.apply();
        }
        self.head = s;
    }

    /// Stands in for a change made outside the app.
    #[cfg(test)]
    pub fn outside_change(&mut self, slot: usize, v: f32) {
        self.vol[slot] = v;
        self.guard();
    }

    pub fn set_autostart(&mut self, on: bool) {
        self.autostart = autostart(Some(on));
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if cfg!(not(test)) && self.cfg != self.saved {
            let _ = self.cfg.save();
        }
        if let (Some(h), true) = (&self.headset, self.running()) {
            h.set(hid::Set::DialEvents(false));
        }
    }
}

/// Reads, and optionally changes, the "start with Windows" entry. An enabled entry is refreshed so it follows a moved exe.
fn autostart(change: Option<bool>) -> bool {
    let run = || -> Result<bool> {
        unsafe {
            let mut k = HKEY::default();
            RegCreateKeyW(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\CurrentVersion\Run"), &mut k).ok()?;
            let name = w!("Arctis");
            let on = change.unwrap_or(RegQueryValueExW(k, name, None, None, None, None) == ERROR_SUCCESS);
            let done = if on {
                let cmd: Vec<u16> =
                    HSTRING::from(format!("\"{}\" --tray", std::env::current_exe().unwrap_or_default().display())).iter().copied().chain([0]).collect();
                RegSetValueExW(k, name, None, REG_SZ, Some(std::slice::from_raw_parts(cmd.as_ptr().cast(), cmd.len() * 2)))
            } else {
                let _ = RegDeleteValueW(k, name);
                ERROR_SUCCESS
            };
            let _ = RegCloseKey(k);
            done.ok()?;
            Ok(on)
        }
    };
    run().unwrap_or(false)
}
