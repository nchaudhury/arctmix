//! Ties the parts together: owns the settings, the plug-in and the headset, and keeps them in step.
use crate::config::{CHANNELS, Config, MIC, Params, chatmix_to_dial, dial_to_chatmix};
use crate::plugin::{Plugin, mix_rate};
use crate::route::{self, Device, Watch};
use crate::setup::{self, Installed};
use crate::spectrum::Spectrum;
use crate::{hid, route::Session, update};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{E_ACCESSDENIED, ERROR_SUCCESS};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eCapture, eRender};
use windows::Win32::System::Registry::*;
use windows::core::{HSTRING, Result, w};

/// One program in the mixer. Several processes of the same program share a row.
#[derive(Clone, PartialEq, Debug)]
pub struct Row {
    pub name: String,
    pub channel: usize,
}

/// Everything that exists only while the plug-in works for the app.
struct Running {
    plugin: Plugin,
    _watch: Option<Watch>,
}

/// Ticks between tries to start a plug-in that Windows does not run: each try holds up the window for a second.
const RETRY: u32 = 20;

pub struct App {
    pub cfg: Config,
    saved: Config,
    outputs: Vec<Device>,
    headset_id: Option<String>,
    mic: Option<IAudioEndpointVolume>,
    mic_id: Option<String>,
    listen: Option<route::Listen>,
    /// The tick of the last try to listen.
    listen_try: u32,
    pub mic_peak: f32,
    /// Hears what the headset plays, or the microphone, for the equalizer's graph.
    output: Option<route::Listen>,
    output_try: u32,
    output_is_mic: bool,
    pub spectrum: Spectrum,
    /// Windows' privacy settings keep programs away from microphones.
    pub mic_blocked: bool,
    pub mic_volume: f32,
    pub mic_muted: bool,
    pub master_muted: bool,
    sessions: Vec<Session>,
    pub apps: Vec<Row>,
    pub peaks: [f32; CHANNELS],
    pub rival: bool,
    pub autostart: bool,
    pub head: hid::State,
    pub headset: Option<hid::Headset>,
    running: Option<Running>,
    /// The tick at which Windows did not run the plug-in.
    failed: Option<u32>,
    pub plugin: Installed,
    /// The installer is at work.
    pub installing: bool,
    pub install_failed: bool,
    /// The equalizer is in the microphone.
    pub mic_eq: bool,
    pub mic_failed: bool,
    pub update: update::State,
    /// When to look for a new version; none while that is under way.
    update_at: Option<Instant>,
    /// Window and message for device notifications.
    notify: (usize, u32),
    ticks: u32,
}

impl App {
    pub fn new(headset: Option<hid::Headset>, notify: (usize, u32)) -> Self {
        let cfg = Config::load();
        if cfg.close_rival {
            route::close_rival();
        }
        let mut app = Self::blank(cfg);
        (app.headset, app.notify, app.autostart) = (headset, notify, autostart(None));
        app
    }

    fn blank(cfg: Config) -> Self {
        Self {
            saved: cfg.clone(),
            cfg,
            outputs: vec![],
            headset_id: None,
            mic: None,
            mic_id: None,
            listen: None,
            listen_try: u32::MAX,
            mic_peak: 0.0,
            output: None,
            output_try: u32::MAX,
            output_is_mic: false,
            spectrum: Spectrum::default(),
            mic_blocked: false,
            mic_volume: 1.0,
            mic_muted: false,
            master_muted: false,
            sessions: vec![],
            apps: vec![],
            peaks: [0.0; CHANNELS],
            rival: false,
            autostart: false,
            head: Default::default(),
            headset: None,
            running: None,
            failed: None,
            plugin: Installed::No,
            installing: false,
            install_failed: false,
            mic_eq: false,
            mic_failed: false,
            update: update::State::Current,
            update_at: Some(Instant::now()),
            notify: (0, 0),
            ticks: 0,
        }
    }

    /// Default settings and no devices; never saves.
    #[cfg(test)]
    pub fn demo() -> Self {
        let mut app = Self::blank(Config::default());
        app.outputs = vec![Device { id: "h".into(), name: "Headphones".into(), headset: true }];
        (app.headset_id, app.mic_id, app.autostart, app.plugin) = (Some("h".into()), Some("m".into()), true, Installed::Yes);
        app
    }

    /// Whether to look for a new version now. The caller does, and reports to `updated`.
    pub fn update_due(&mut self) -> bool {
        // a version that waits for the next start is new enough
        let waiting = matches!(self.update, update::State::Ready(_));
        self.cfg.auto_update && !waiting && self.update_at.take_if(|t| *t <= Instant::now()).is_some()
    }
    pub fn updated(&mut self, s: update::State) {
        // right after signing in, the network may not be there yet
        let hours = if s == update::State::Failed { 1 } else { 24 };
        (self.update, self.update_at) = (s, Some(Instant::now() + Duration::from_secs(hours * 3600)));
    }
    pub fn toggle_updates(&mut self) {
        self.cfg.auto_update ^= true;
        // none means a look is under way
        self.update_at = self.update_at.map(|_| Instant::now());
    }

    /// Whether the plug-in is doing the EQ and mixing.
    pub fn running(&self) -> bool {
        // the README pictures show the app at work
        self.running.is_some() || cfg!(test) && std::env::var_os("ARCTMIX_SHOTS").is_some()
    }
    pub fn headset_id(&self) -> Option<&str> {
        self.headset_id.as_deref()
    }
    pub fn mic_id(&self) -> Option<&str> {
        self.mic_id.as_deref()
    }
    pub fn headset_found(&self) -> bool {
        self.headset_id.is_some()
    }
    /// Runs twice a second. Returns true when something visible changed.
    pub fn tick(&mut self) -> bool {
        self.ticks = self.ticks.wrapping_add(1);
        let before = self.shown();
        if self.ticks % 4 == 1 {
            self.rival = !route::rival_processes(&route::processes()).is_empty();
            // right after the sound services start, the microphone can turn up later than the output
            if self.headset_id.is_none() || self.mic_id.is_none() {
                self.attach();
                if self.mic_id.is_some() {
                    self.running = None; // starts again below, now with the microphone
                }
            }
            let was = std::mem::replace(&mut self.plugin, self.headset_id.as_ref().map_or(Installed::No, |h| setup::installed(h)));
            if self.plugin != was {
                self.failed = None;
            }
            self.mic_eq = self.mic_id.as_ref().is_some_and(|m| setup::mic_on(m));
            // its format can be changed in Windows at any time, and could not be read if it was not ready at the start
            if self.mic_eq
                && let (Some(r), Some(Ok(rate))) = (&self.running, self.mic_id.as_ref().map(|m| mix_rate(m)))
                && !r.plugin.mic_fits(rate)
            {
                self.running = None;
            }
        }
        // removed, switched off, or a Windows update put its own effect back; and never play alongside the other software
        if self.plugin != Installed::Yes || self.rival {
            self.running = None;
        }
        self.resume();
        if let Some(m) = &self.mic {
            unsafe {
                if let (Ok(v), Ok(q)) = (m.GetMasterVolumeLevelScalar(), m.GetMute()) {
                    (self.mic_volume, self.mic_muted) = (v, q.as_bool());
                }
            }
        }
        let changed = self.sync();
        if self.cfg != self.saved && self.cfg.save().is_ok() {
            self.saved = self.cfg.clone();
        }
        changed || before != self.shown()
    }

    /// What the pages show that only a tick can notice changing.
    fn shown(&self) -> impl PartialEq + use<> {
        (
            (self.rival, self.running(), self.plugin, self.installing, self.mic_eq),
            self.cfg.master,
            self.master_muted,
            self.mic_volume,
            self.mic_muted,
            self.headset_found(),
        )
    }

    /// Starts the plug-in's work if it is off and everything it needs is there.
    fn resume(&mut self) {
        if self.rival || self.running() || self.installing || self.plugin != Installed::Yes {
            return;
        }
        // right after Windows' sound services start, the first try can come too early
        if self.failed.is_some_and(|t| self.ticks.wrapping_sub(t) < RETRY) {
            return;
        }
        let Some(headset) = self.headset_id.clone() else { return };
        self.running = self.start(&headset).ok();
        self.failed = self.running.is_none().then_some(self.ticks);
        self.sessions.clear();
    }

    fn start(&self, headset: &str) -> Result<Running> {
        let plugin = Plugin::open(headset, self.mic_id.as_deref(), &self.params())?;
        if route::default_device(eRender).ok().as_deref() != Some(headset) {
            route::set_default(headset)?;
        }
        self.take_dial();
        Ok(Running { plugin, _watch: Watch::new(headset, self.notify.0, self.notify.1).ok() })
    }

    /// Makes the dial turn ChatMix, starting from the app's own setting.
    fn take_dial(&self) {
        if let Some(h) = &self.headset {
            h.set(hid::Set::DialEvents(true));
            h.set(hid::Set::ChatMix(chatmix_to_dial(self.cfg.chatmix)));
        }
    }

    pub fn attach(&mut self) {
        self.outputs = route::devices(eRender).unwrap_or_default();
        self.headset_id = self.outputs.iter().find(|d| d.headset).map(|d| d.id.clone());
        let inputs = route::devices(eCapture).unwrap_or_default();
        let mic = inputs.iter().find(|d| d.headset);
        self.mic = mic.and_then(|d| route::volume(&d.id).ok());
        self.mic_id = mic.map(|d| d.id.clone());
        // programs use the real microphone; the other software's virtual one is silent without it
        if let (Some(mic), Ok(now)) = (mic, route::default_device(eCapture))
            && !self.rival
            && inputs.iter().any(|d| d.id == now && d.name.contains(route::RIVAL_DEVICE))
        {
            let _ = route::set_default(&mic.id);
        }
    }

    /// Whether the app must catch the volume keys: they do nothing on the headset's own output.
    pub fn wants_keys(&self) -> bool {
        self.running() && route::default_device(eRender).ok() == self.headset_id
    }

    /// A caught volume key. `steps` is 0 for the mute key.
    pub fn volume_key(&mut self, steps: i32) {
        if steps == 0 {
            self.toggle_master_mute();
        } else if !self.cfg.lock_volume {
            self.master_muted = false;
            if steps > 0 && self.cfg.master == 1.0 {
                // counted in whole percents, so a channel ends on exactly 100 %
                self.cfg.volume = self.cfg.volume.map(|v| ((v * 100.0).round() + 2.0).min(100.0) / 100.0);
            }
            self.set_master(((self.cfg.master * 50.0).round() + steps as f32) / 50.0); // Windows' own step
        }
    }

    /// Follows new programs. Called twice a second and whenever Windows reports a change.
    pub fn sync(&mut self) -> bool {
        if !self.running() {
            return false;
        }
        let now = route::sessions(&self.outputs);
        let changed = now != self.sessions;
        if changed {
            // anything pinned to one of its virtual devices would play past us
            for s in &now {
                if self.outputs.iter().any(|d| d.id == s.device && d.name.contains(route::RIVAL_DEVICE)) {
                    let _ = route::follow_default(s.pid);
                }
            }
            self.sessions = now;
            self.reroute();
        }
        changed
    }

    /// Rebuilds the program list and tells the plug-in who plays where.
    fn reroute(&mut self) {
        let Some(run) = &self.running else { return };
        let ours: Vec<&Session> = self.sessions.iter().filter(|s| Some(&s.device) == self.headset_id.as_ref()).collect();
        run.plugin.route(ours.iter().map(|s| (s.pid, self.cfg.route(&s.name))).collect());
        self.apps.clear();
        for s in ours {
            if !self.apps.iter().any(|a| a.name == s.name) {
                self.apps.push(Row { name: s.name.clone(), channel: self.cfg.route(&s.name) });
            }
        }
    }

    pub fn send_app(&mut self, name: &str, channel: usize) {
        self.cfg.set_route(name, channel);
        self.rerouted();
    }
    fn rerouted(&mut self) {
        // the full rebuild below only happens while sound runs
        for a in &mut self.apps {
            a.channel = self.cfg.route(&a.name);
        }
        self.reroute();
    }

    /// After the installer ran. Windows' sound services were restarted, so everything is opened again.
    pub fn plugin_changed(&mut self, failed: bool, mic: bool) {
        self.installing = false;
        *(if mic { &mut self.mic_failed } else { &mut self.install_failed }) = failed;
        self.reset();
        self.tick();
    }

    /// Turns Windows' "Audio enhancements" on for the headset.
    pub fn allow_effects(&mut self) {
        self.install_failed = self.headset_id.as_ref().is_some_and(|h| route::allow_effects(h).is_err());
        self.ticks = 0; // look again on the next tick
    }
    /// After sleep, or when devices come and go: drop everything and find it again on the next tick.
    pub fn reset(&mut self) {
        (self.running, self.headset_id, self.mic, self.ticks) = (None, None, None, 0);
        self.failed = None;
        (self.mic_id, self.listen, self.mic_peak, self.output) = (None, None, 0.0, None);
        self.outputs = vec![];
        if let Some(h) = &self.headset {
            h.reopen();
        }
    }

    /// After a USB device came or went. Mice and pads do that all day, so only a change of outputs restarts anything.
    pub fn devices_changed(&mut self, outputs: Vec<Device>) {
        // a base station that was replugged within the wait brings back the same outputs, but not its connection
        if outputs != self.outputs || !self.head.present {
            self.reset();
        }
    }

    pub fn close_rival(&mut self) {
        route::close_rival();
        self.rival = false;
        self.ticks = 0;
    }

    fn params(&self) -> Vec<Params> {
        // with the headset off the base station plays to its line out, where headphone EQ may not fit
        let flat = self.cfg.flat_when_off && self.head.present && self.head.power == hid::Power::Off;
        (0..CHANNELS).map(|c| self.cfg.params(c, flat, self.master_muted)).chain([self.cfg.mic_params()]).collect()
    }

    /// Pushes changed settings to the plug-in.
    pub fn apply(&self) {
        if let Some(r) = &self.running {
            r.plugin.set(&self.params());
        }
    }

    /// The microphone is only listened to while its level is on screen.
    pub fn read_mic(&mut self, shown: bool) {
        if !shown {
            (self.listen, self.mic_peak, self.listen_try) = (None, 0.0, u32::MAX);
            return;
        }
        // twice a second is often enough to look for a microphone that cannot be opened
        if self.listen.is_none()
            && self.listen_try != self.ticks
            && let Some(id) = &self.mic_id
        {
            self.listen_try = self.ticks;
            let r = route::Listen::new(id, false);
            self.mic_blocked = r.as_ref().is_err_and(|e| e.code() == E_ACCESSDENIED);
            self.listen = r.ok();
        }
        let now = self.listen.as_ref().map(|l| l.peak());
        if matches!(now, Some(Err(_))) {
            self.listen = None;
        }
        self.mic_peak = fall(self.mic_peak, now.and_then(|p| p.ok()).unwrap_or(0.0));
    }

    /// Follows the sound while the equalizer is on screen. Returns whether the picture moved.
    pub fn read_spectrum(&mut self, shown: bool, channel: usize) -> bool {
        let mic = channel == MIC;
        if self.output_is_mic != mic {
            (self.output, self.output_try, self.output_is_mic) = (None, u32::MAX, mic);
            self.spectrum = Spectrum::default();
        }
        // listening keeps the output awake, and then neither the headset nor the PC would go to sleep: only while sound plays
        if !shown || if mic { !self.mic_eq } else { self.peaks == [0.0; CHANNELS] } {
            (self.output, self.output_try) = (None, u32::MAX);
        } else if self.output.is_none()
            && self.output_try != self.ticks
            && let Some(id) = if mic { &self.mic_id } else { &self.headset_id }
        {
            self.output_try = self.ticks;
            self.output = route::Listen::new(id, !mic).ok();
        }
        if !shown {
            self.spectrum = Spectrum::default(); // or the old picture would flash up when the page opens again
        }
        let mut rate = None;
        if let Some(l) = &self.output {
            let read = l.read(|heard| {
                self.spectrum.hear(heard, l.channels);
                rate = Some(l.rate);
            });
            if read.is_err() {
                self.output = None;
            }
        }
        self.spectrum.step(rate)
    }

    pub fn read_peaks(&mut self) {
        let now = self.running.as_ref().map_or([0.0; CHANNELS], |r| r.plugin.peaks());
        for (p, n) in self.peaks.iter_mut().zip(now) {
            *p = fall(*p, n);
        }
    }

    pub fn set_volume(&mut self, ch: usize, v: f32) {
        self.cfg.volume[ch] = v.clamp(0.0, self.cfg.master);
        self.apply();
    }
    pub fn set_chatmix(&mut self, v: f32) {
        let (was, now) = (chatmix_to_dial(self.cfg.chatmix), chatmix_to_dial(v));
        self.cfg.chatmix = v;
        if let (Some(h), true) = (&self.headset, self.running() && was != now) {
            h.set(hid::Set::ChatMix(now));
        }
        self.apply();
    }
    /// Repeats a change of the settings, for undo and redo.
    pub fn redo(&mut self, from: &Config, to: &Config) {
        let mix = self.cfg.chatmix;
        self.cfg.redo(from, to);
        // the base station has to hear of a new ChatMix
        let mix = std::mem::replace(&mut self.cfg.chatmix, mix);
        self.set_chatmix(mix);
        self.rerouted();
    }
    pub fn toggle_mute(&mut self, ch: usize) {
        self.cfg.mute[ch] ^= true;
        self.apply();
    }
    pub fn set_mic_volume(&mut self, v: f32) {
        self.mic_volume = v.clamp(0.0, 1.0);
        if let Some(m) = &self.mic {
            unsafe {
                let _ = m.SetMasterVolumeLevelScalar(self.mic_volume, std::ptr::null());
            }
        }
    }
    pub fn toggle_mic(&mut self) {
        self.mic_muted ^= true;
        if let Some(m) = &self.mic {
            unsafe {
                let _ = m.SetMute(self.mic_muted, std::ptr::null());
            }
        }
    }

    pub fn set_master(&mut self, v: f32) {
        self.cfg.set_master(v);
        self.apply();
    }
    pub fn toggle_master_mute(&mut self) {
        self.master_muted ^= true;
        self.apply();
    }
    /// Locked, the master and all channels go to 100 % and volume keys can no longer move the master.
    pub fn toggle_lock(&mut self) {
        self.cfg.lock_volume ^= true;
        if self.cfg.lock_volume {
            self.master_muted = false;
            self.cfg.volume = [1.0; CHANNELS];
            self.set_master(1.0);
        }
    }

    pub fn head_changed(&mut self, s: hid::State) {
        // the dial speaks for ChatMix only when it moves
        if self.running() && s.dial_turns != 0 && s.dial_turns != self.head.dial_turns {
            self.cfg.chatmix = dial_to_chatmix(s.chatmix);
        }
        self.head = s;
        self.apply();
    }

    pub fn set_autostart(&mut self, on: bool) {
        self.autostart = autostart(Some(on));
    }
}

/// A meter jumps up and sinks back slowly.
fn fall(old: f32, new: f32) -> f32 {
    let p = new.max(old * 0.82);
    if p < 0.001 { 0.0 } else { p }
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
            let name = w!("Arct*Mix");
            let on = change.unwrap_or(RegQueryValueExW(k, name, None, None, None, None) == ERROR_SUCCESS);
            let done = if on {
                let cmd = HSTRING::from(format!("\"{}\" --tray", std::env::current_exe().unwrap_or_default().display()));
                let cmd: Vec<u16> = cmd.iter().copied().chain([0]).collect();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_version_is_looked_for_once_a_day_and_only_when_wanted() {
        use update::State::*;
        let mut app = App::demo();
        assert!(app.update_due());
        assert!(!app.update_due(), "one at a time");
        app.toggle_updates();
        app.toggle_updates();
        assert!(!app.update_due(), "still under way");
        app.updated(Failed);
        assert!(!app.update_due());
        app.toggle_updates();
        assert!(!app.update_due(), "switched off");
        app.toggle_updates();
        assert!(app.update_due(), "switching it on looks at once");
        app.updated(Ready("9.0.0".into()));
        app.toggle_updates();
        app.toggle_updates();
        assert!(!app.update_due(), "it is in place already");
    }

    #[test]
    fn volume_keys_move_the_master() {
        let mut app = App::demo();
        app.volume_key(-1);
        assert_eq!((app.cfg.master, app.cfg.volume), (0.98, [0.98; CHANNELS]));
        app.volume_key(0);
        assert!(app.master_muted);
        app.volume_key(1);
        app.volume_key(1);
        assert_eq!((app.cfg.master, app.master_muted), (1.0, false), "a volume key ends the mute, and 100% is the end");
        app.toggle_lock();
        app.volume_key(-1);
        assert_eq!(app.cfg.master, 1.0);
    }

    #[test]
    fn volume_up_at_full_master_raises_the_channels() {
        let mut app = App::demo();
        (app.cfg.master, app.cfg.volume, app.mic_volume) = (0.98, [0.33, 0.97, 0.98, 0.0], 0.5);
        app.volume_key(1);
        assert_eq!((app.cfg.master, app.cfg.volume), (1.0, [0.33, 0.97, 0.98, 0.0]), "reaching 100% only moves the master");
        app.volume_key(1);
        assert_eq!(app.cfg.volume, [0.35, 0.99, 1.0, 0.02]);
        for _ in 0..49 {
            app.volume_key(1);
        }
        assert_eq!((app.cfg.volume, app.mic_volume), ([1.0; CHANNELS], 0.5));
        app.toggle_lock();
        app.set_volume(0, 0.5);
        app.volume_key(1);
        assert_eq!(app.cfg.volume[0], 0.5, "locked");
    }

    #[test]
    fn a_new_mouse_leaves_the_sound_alone() {
        let mut app = App::demo();
        app.head.present = true;
        app.devices_changed(app.outputs.clone());
        assert!(app.headset_found(), "nothing to hear changed");
        app.devices_changed(vec![]);
        assert!(!app.headset_found(), "a changed output list starts over");
    }
}
