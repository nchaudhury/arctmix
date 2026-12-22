//! Ties the parts together: owns the settings, the engine and the headset, and keeps them in step.
use crate::audio::{CHANNELS, Engine};
use crate::config::{Config, chatmix_to_dial, dial_to_chatmix};
use crate::plugin::Plugin;
use crate::route::{self, Borrowed, Device, Watch};
use crate::setup::{self, Installed};
use crate::{hid, route::Session};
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

/// Sound that stays in Windows, where the plug-in works on it.
struct Direct {
    plugin: Plugin,
    _watch: Option<Watch>,
}

/// Everything that exists only while sound runs through the app.
struct Running {
    engine: Option<Engine>,
    _watch: Option<Watch>,
    spare: IAudioEndpointVolume,
    borrowed: Borrowed,
}
impl Running {
    fn engine(&self) -> &Engine {
        self.engine.as_ref().expect("only taken on drop")
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        // stop first, or programs would briefly be heard twice
        self.engine = None;
        self.borrowed.give_back();
    }
}

pub struct App {
    pub cfg: Config,
    saved: Config,
    /// Outputs other than the headset, best first.
    pub spares: Vec<Device>,
    outputs: Vec<Device>,
    headset_id: Option<String>,
    mic: Option<IAudioEndpointVolume>,
    mic_id: Option<String>,
    listen: Option<route::Listen>,
    /// The tick of the last try to listen.
    listen_try: u32,
    pub mic_peak: f32,
    /// Windows' privacy settings keep programs away from microphones.
    pub mic_blocked: bool,
    pub mic_volume: f32,
    pub mic_muted: bool,
    pub master_muted: bool,
    sessions: Vec<Session>,
    /// What the engine should be playing. Sent again on every tick, because it drops programs that failed to open.
    routes: Vec<(u32, usize)>,
    pub apps: Vec<Row>,
    /// Programs that chose the headset themselves, so their sound cannot be routed.
    pub direct: Vec<String>,
    pub peaks: [f32; CHANNELS],
    pub rival: bool,
    pub autostart: bool,
    pub head: hid::State,
    pub headset: Option<hid::Headset>,
    running: Option<Running>,
    /// In use instead of `running` when the plug-in is installed and works.
    direct_sound: Option<Direct>,
    /// Windows did not run the plug-in; not tried again until something changes.
    plugin_failed: bool,
    pub plugin: Installed,
    /// The installer is at work.
    pub installing: bool,
    pub install_failed: bool,
    /// Puts everything back if this process dies without cleaning up. One lasts for the whole life of the app.
    guard: Option<std::process::Child>,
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
            spares: vec![],
            outputs: vec![],
            headset_id: None,
            mic: None,
            mic_id: None,
            listen: None,
            listen_try: u32::MAX,
            mic_peak: 0.0,
            mic_blocked: false,
            mic_volume: 1.0,
            mic_muted: false,
            master_muted: false,
            sessions: vec![],
            routes: vec![],
            apps: vec![],
            direct: vec![],
            peaks: [0.0; CHANNELS],
            rival: false,
            autostart: false,
            head: Default::default(),
            headset: None,
            running: None,
            direct_sound: None,
            plugin_failed: false,
            plugin: Installed::No,
            installing: false,
            install_failed: false,
            guard: None,
            notify: (0, 0),
            ticks: 0,
        }
    }

    /// Default settings and no devices; never saves.
    #[cfg(test)]
    pub fn demo() -> Self {
        let mut app = Self::blank(Config::default());
        app.spares = vec![Device { id: "x".into(), name: "Digital Output (Realtek)".into(), form: 8, headset: false }];
        (app.headset_id, app.autostart) = (Some("h".into()), true);
        app
    }

    pub fn running(&self) -> bool {
        self.running.is_some() || self.direct_sound.is_some()
    }
    /// Whether programs play straight to the headset, with the plug-in doing the EQ.
    pub fn direct_sound(&self) -> bool {
        self.direct_sound.is_some()
    }
    pub fn headset_id(&self) -> Option<&str> {
        self.headset_id.as_deref()
    }
    pub fn headset_found(&self) -> bool {
        self.headset_id.is_some()
    }
    /// The output programs play into: the user's choice while it exists, else the best guess.
    pub fn spare(&self) -> Option<&Device> {
        self.spares.iter().find(|d| d.id == self.cfg.spare).or(self.spares.first())
    }

    /// Runs twice a second. Returns true when something visible changed.
    pub fn tick(&mut self) -> bool {
        self.ticks = self.ticks.wrapping_add(1);
        let before = self.shown();
        if self.ticks % 4 == 1 {
            self.rival = !route::rival_processes(&route::processes()).is_empty();
            if self.headset_id.is_none() || self.spares.is_empty() {
                self.attach();
            }
            self.plugin = self.headset_id.as_ref().map_or(Installed::No, |h| setup::installed(h));
            if self.plugin == Installed::No {
                self.direct_sound = None; // removed, or a Windows update put its own effect back
            }
        }
        if self.rival {
            (self.running, self.direct_sound) = (None, None); // never play alongside it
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
        // for bug reports: set ARCTMIX_LOG to a file to follow the delay
        if let (Some(path), Some((ms, exclusive))) = (std::env::var_os("ARCTMIX_LOG"), self.delay()) {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().append(true).create(true).open(path) {
                let _ = writeln!(f, "{ms:.1} ms, {}", if exclusive { "exclusive" } else { "shared" });
            }
        }
        if self.cfg != self.saved && self.cfg.save().is_ok() {
            self.saved = self.cfg.clone();
        }
        changed || before != self.shown()
    }

    /// What the pages show that only a tick can notice changing.
    fn shown(&self) -> impl PartialEq + use<> {
        let delay = self.delay().map(|(ms, exclusive)| (ms.round() as u32, exclusive));
        (
            (self.rival, self.running(), self.direct_sound(), self.plugin, self.installing),
            self.cfg.master,
            self.master_muted,
            self.mic_volume,
            self.mic_muted,
            self.headset_found(),
            delay,
        )
    }

    /// Starts the sound if it is off and everything it needs is there.
    fn resume(&mut self) {
        if self.rival || self.running() || self.installing {
            return;
        }
        if self.plugin == Installed::Yes
            && !self.plugin_failed
            && let Some(headset) = self.headset_id.clone()
        {
            self.direct_sound = self.start_direct(&headset).ok();
            self.plugin_failed = self.direct_sound.is_none();
            self.sessions.clear();
        }
        if self.direct_sound.is_none()
            && let (Some(headset), Some(spare)) = (self.headset_id.clone(), self.spare().map(|d| d.id.clone()))
        {
            self.running = self.start(headset, spare).ok();
            self.sessions.clear();
            self.routes.clear();
        }
    }

    /// Starts again at once after a setting changed: waiting for the next tick leaves up to half a second unmixed.
    fn restart(&mut self) {
        if self.running.is_some() {
            self.running = None; // the old engine stops and gives the devices back before the new one borrows them
            self.resume();
            self.sync();
        }
    }

    fn start_direct(&self, headset: &str) -> Result<Direct> {
        let plugin = Plugin::open(headset, &self.params())?;
        if route::default_device(eRender).ok().as_deref() != Some(headset) {
            route::set_default(headset)?;
        }
        self.take_dial();
        Ok(Direct { plugin, _watch: Watch::new(headset, self.notify.0, self.notify.1).ok() })
    }

    fn start(&mut self, headset: String, spare: String) -> Result<Running> {
        let engine = Engine::start(headset.clone(), self.params(), self.cfg.exclusive)?;
        let volume = route::volume(&spare)?;
        let borrowed = Borrowed::begin(&spare, &headset)?;
        let running = Running { engine: Some(engine), _watch: Watch::new(&spare, self.notify.0, self.notify.1).ok(), spare: volume, borrowed };
        unsafe { running.spare.SetMasterVolumeLevelScalar(self.cfg.master, &route::OURS)? };
        let guarded = self.guard.as_mut().is_some_and(|g| matches!(g.try_wait(), Ok(None)));
        if !guarded && let Ok(exe) = std::env::current_exe() {
            self.guard = std::process::Command::new(exe).args(["--guard", &std::process::id().to_string()]).spawn().ok();
        }
        self.take_dial();
        Ok(running)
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
        self.spares = route::spare_outputs(&self.outputs);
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

    /// Takes over what volume keys did to the spare output. Returns whether anything changed.
    fn follow_volume(&mut self) -> bool {
        let Some(run) = &self.running else { return false };
        unsafe {
            let (Ok(v), Ok(muted)) = (run.spare.GetMasterVolumeLevelScalar(), run.spare.GetMute()) else { return false };
            let moved = (v - self.cfg.master).abs() > 0.004;
            if moved {
                if self.cfg.lock_volume {
                    let _ = run.spare.SetMasterVolumeLevelScalar(self.cfg.master, &route::OURS);
                } else {
                    self.cfg.set_master(v);
                }
            }
            // the spare output stays muted; a volume key that unmutes it is meant for us
            if !muted.as_bool() {
                let _ = run.spare.SetMute(true, &route::OURS);
                self.master_muted = !moved && !self.master_muted;
            }
            if moved || !muted.as_bool() {
                self.apply();
                return true;
            }
        }
        false
    }

    /// Whether the app must catch the volume keys. They do nothing on the headset's own output, and at 100 % they
    /// cannot raise the spare output any further, though the channels may still have room.
    pub fn wants_keys(&self) -> bool {
        let output = match &self.running {
            Some(r) if self.cfg.master == 1.0 => Some(&r.borrowed.spare),
            _ => self.headset_id.as_ref().filter(|_| self.direct_sound()),
        };
        output.is_some() && route::default_device(eRender).ok().as_ref() == output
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

    /// Follows volume keys and new programs. Called twice a second and whenever Windows reports a change.
    pub fn sync(&mut self) -> bool {
        if !self.running() {
            return false;
        }
        let mut changed = self.follow_volume();
        let now = route::sessions(&self.outputs);
        if now != self.sessions {
            // anything pinned to one of its virtual devices would play past us
            for s in &now {
                if self.outputs.iter().any(|d| d.id == s.device && d.name.contains(route::RIVAL_DEVICE)) {
                    let _ = route::follow_default(s.pid);
                }
            }
            self.sessions = now;
            changed = true;
        }
        if changed {
            self.reroute();
        } else if let Some(run) = &self.running {
            run.engine().route(self.routes.clone());
        }
        changed
    }

    /// Rebuilds the program list and tells the engine or the plug-in who plays where.
    fn reroute(&mut self) {
        let Some(output) = self.running.as_ref().map(|r| r.borrowed.spare.clone()).or(self.headset_id.clone().filter(|_| self.direct_sound())) else {
            return;
        };
        let ours: Vec<&Session> = self.sessions.iter().filter(|s| s.device == output).collect();
        let mut routes: Vec<(u32, usize)> = ours.iter().map(|s| (s.pid, self.cfg.route(&s.name))).collect();
        if let Some(d) = &self.direct_sound {
            d.plugin.route(routes.clone());
        }
        if let Some(run) = &self.running {
            let pids: Vec<u32> = ours.iter().map(|s| s.pid).collect();
            let top = route::topmost(&pids, &route::processes());
            routes.retain(|r| top.contains(&r.0));
            run.engine().route(routes.clone());
        }
        self.routes = routes;
        self.apps.clear();
        self.direct.clear();
        for s in &self.sessions {
            if s.device == output {
                if !self.apps.iter().any(|a| a.name == s.name) {
                    self.apps.push(Row { name: s.name.clone(), channel: self.cfg.route(&s.name) });
                }
            } else if Some(&s.device) == self.headset_id.as_ref() && !self.direct.contains(&s.name) {
                self.direct.push(s.name.clone());
            }
        }
    }

    pub fn send_app(&mut self, name: &str, channel: usize) {
        self.cfg.set_route(name, channel);
        // the full rebuild below only happens while sound runs
        for a in &mut self.apps {
            a.channel = self.cfg.route(&a.name);
        }
        self.reroute();
    }

    /// Measured delay in ms, and whether the headset is used exclusively.
    pub fn delay(&self) -> Option<(f32, bool)> {
        self.running.as_ref()?.engine().delay()
    }
    pub fn toggle_exclusive(&mut self) {
        self.cfg.exclusive ^= true;
        self.restart();
    }

    /// After the installer ran. Windows' sound services were restarted, so everything is opened again.
    pub fn plugin_changed(&mut self, failed: bool) {
        (self.installing, self.install_failed) = (false, failed);
        self.reset();
        self.tick();
    }

    pub fn use_spare(&mut self, id: String) {
        // choosing the output already in use must not interrupt the sound
        let same = self.running.as_ref().is_some_and(|r| r.borrowed.spare == id);
        self.cfg.spare = id;
        if !same {
            self.restart();
        }
    }

    /// After sleep, or when devices come and go: drop everything and find it again on the next tick.
    pub fn reset(&mut self) {
        (self.running, self.headset_id, self.mic, self.ticks) = (None, None, None, 0);
        (self.direct_sound, self.plugin_failed) = (None, false);
        (self.mic_id, self.listen, self.mic_peak) = (None, None, 0.0);
        (self.outputs, self.spares) = (vec![], vec![]);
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

    fn params(&self) -> Vec<crate::audio::Params> {
        // with the headset off the base station plays to its line out, where headphone EQ may not fit
        let flat = self.cfg.flat_when_off && self.head.present && self.head.power == hid::Power::Off;
        (0..CHANNELS).map(|c| self.cfg.params(c, flat, self.master_muted)).collect()
    }

    /// Pushes changed settings to the audio thread.
    pub fn apply(&self) {
        if let Some(r) = &self.running {
            r.engine().set(self.params());
        }
        if let Some(d) = &self.direct_sound {
            d.plugin.set(&self.params());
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
            let r = route::Listen::new(id);
            self.mic_blocked = r.as_ref().is_err_and(|e| e.code() == E_ACCESSDENIED);
            self.listen = r.ok();
        }
        let now = self.listen.as_ref().map(|l| l.peak());
        if matches!(now, Some(Err(_))) {
            self.listen = None;
        }
        self.mic_peak = fall(self.mic_peak, now.and_then(|p| p.ok()).unwrap_or(0.0));
    }

    pub fn read_peaks(&mut self) {
        let now = match (&self.running, &self.direct_sound) {
            (Some(r), _) => r.engine().peaks(),
            (_, Some(d)) => d.plugin.peaks(),
            _ => [0.0; CHANNELS],
        };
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

    /// Master is also the Windows volume, so volume keys and this fader always agree.
    pub fn set_master(&mut self, v: f32) {
        self.cfg.set_master(v);
        if let Some(r) = &self.running {
            unsafe {
                let _ = r.spare.SetMasterVolumeLevelScalar(self.cfg.master, &route::OURS);
            }
        }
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
        app.outputs = app.spares.clone();
        app.head.present = true;
        app.devices_changed(app.spares.clone());
        assert!(app.headset_found(), "nothing to hear changed");
        app.devices_changed(vec![]);
        assert!(!app.headset_found(), "a changed output list starts over");
    }
}
