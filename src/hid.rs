//! Headset base station protocol. `Set` is the allowlist: nothing else can be written, because other
//! opcodes on this interface reset or flash the device (06 01, 06 a1, 06 bb, 06 eb).
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::HumanInterfaceDevice::HidD_GetHidGuid;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::core::{HSTRING, PCWSTR, Result};

/// USB vendor and product ids of the supported base station.
pub const IDS: [&str; 2] = ["vid_1038&pid_12e0", "vid_1038&pid_12e5"];
const QUERIES: [u8; 3] = [0xb0, 0x20, 0x80];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Set {
    /// Index into never, 1, 5, 10, 15, 30, 60 minutes.
    AutoOff(u8),
    OledDim(u8),
    MicLed(u8),
    OledBrightness(u8),
    MicVolume(u8),
    Transparency(u8), // 1..=10
    BtAtPowerOn(bool),
    BtCall(u8),
    HomeScreen(u8),
    Radio(u8),
    Gain(u8),
    Sidetone(u8),
    Output(u8),
    /// 0 off, 1 transparency, 2 noise cancelling.
    Anc(u8),
    /// Makes the base station's dial report ChatMix turns. Not saved to the device.
    DialEvents(bool),
    /// Game, chat: moves the base station's own ChatMix position. Not saved, and not reported back as a turn.
    ChatMix([u8; 2]),
}

impl Set {
    pub fn report(self) -> [u8; 64] {
        use Set::*;
        let mut r = [0; 64];
        r[0] = 6;
        let (op, v) = match self {
            AutoOff(v) => (0xc1, v.min(6)),
            OledDim(v) => (0x83, v.min(6)),
            MicLed(v) => (0xbf, v.clamp(1, 10)),
            OledBrightness(v) => (0x85, v.clamp(1, 10)),
            MicVolume(v) => (0x37, v.clamp(1, 10)),
            Transparency(v) => (0xb9, v.clamp(1, 10)),
            BtAtPowerOn(v) => (0xb2, v as u8),
            BtCall(v) => (0xb3, v.min(2)),
            HomeScreen(v) => (0x89, v.min(1)),
            Radio(v) => (0xc3, v.min(1)),
            Gain(v) => (0x27, v.clamp(1, 2)),
            Sidetone(v) => (0x39, v.min(3)),
            Output(v) => (0x43, v.clamp(1, 2)),
            Anc(v) => (0xbd, v.min(2)),
            DialEvents(v) => (0x49, v as u8),
            ChatMix([game, chat]) => {
                r[3] = chat.min(100);
                (0x45, game.min(100))
            }
        };
        (r[1], r[2]) = (op, v);
        r
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Power {
    #[default]
    Unknown,
    Off,
    Charging,
    Charged,
    On,
}

/// Everything the base station reports. Values keep the device's own units.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct State {
    pub present: bool,
    pub power: Power,
    /// 0..=8, only meaningful while the headset is on.
    pub battery: u8,
    pub spare: u8,
    pub mic_muted: bool,
    pub anc: u8,
    pub transparency: u8,
    pub auto_off: u8,
    pub mic_led: u8,
    pub radio: u8,
    pub bt_at_power_on: bool,
    pub bt_call: u8,
    /// Attenuation steps from the volume wheel: 0 loudest, 56 silent.
    pub volume: u8,
    pub gain: u8,
    pub mic_volume: u8,
    pub sidetone: u8,
    pub output: u8,
    /// Game, chat: one side is always 100.
    pub chatmix: [u8; 2],
    /// Counts turns of the dial, to tell them from a position that was only read or that this app set.
    pub dial_turns: u32,
    pub oled_dim: u8,
    pub oled_brightness: u8,
    pub home_screen: u8,
}

impl State {
    pub fn percent(&self) -> Option<u32> {
        matches!(self.power, Power::On | Power::Charging | Power::Charged).then(|| self.battery.min(8) as u32 * 100 / 8)
    }

    /// Applies one input report. Returns false for reports it does not know.
    pub fn apply(&mut self, r: &[u8]) -> bool {
        if r.len() < 26 {
            return false;
        }
        let power = |b| match b {
            1 => Power::Off,
            2 => Power::Charging,
            4 => Power::Charged,
            8 => Power::On,
            _ => Power::Unknown,
        };
        match (r[0], r[1]) {
            (6, 0xb0) => {
                (self.bt_at_power_on, self.bt_call, self.battery, self.spare) = (r[2] == 1, r[3], r[6], r[7]);
                (self.transparency, self.mic_muted, self.anc, self.mic_led) = (r[8], r[9] == 1, r[10], r[11]);
                (self.auto_off, self.radio, self.power) = (r[12], r[13], power(r[15]));
            }
            (6 | 7, 0xb7) => (self.battery, self.spare, self.power) = (r[2], r[3], power(r[4])),
            (6, 0x20) => {
                (self.volume, self.gain) = (r[3], r[4]);
                (self.mic_volume, self.sidetone, self.output) = (r[17], r[18], r[19]);
                self.chatmix = [r[20], r[21]];
            }
            (6, 0x80) => (self.oled_dim, self.oled_brightness, self.home_screen) = (r[2], r[3], r[5]),
            (7, 0x25) => self.volume = r[2],
            (7, 0x27) => self.gain = r[2],
            (7, 0x45) => (self.chatmix, self.dial_turns) = ([r[2], r[3]], self.dial_turns + 1),
            (7, 0xbb) => self.mic_muted = r[2] == 1,
            (7, 0xbd) => self.anc = r[2],
            (7, 0xb9) => self.transparency = r[2],
            _ => return false,
        }
        true
    }
}

struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn event() -> Result<Owned> {
    unsafe { Ok(Owned(CreateEventW(None, false, false, None)?)) }
}

fn find(col: &str) -> Option<String> {
    unsafe {
        let guid = HidD_GetHidGuid();
        let mut len = 0;
        if CM_Get_Device_Interface_List_SizeW(&mut len, &guid, PCWSTR::null(), CM_GET_DEVICE_INTERFACE_LIST_PRESENT) != CR_SUCCESS {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        if CM_Get_Device_Interface_ListW(&guid, PCWSTR::null(), &mut buf, CM_GET_DEVICE_INTERFACE_LIST_PRESENT) != CR_SUCCESS {
            return None;
        }
        buf.split(|c| *c == 0).map(String::from_utf16_lossy).find(|p| {
            let p = p.to_lowercase();
            p.contains(col) && p.contains("&mi_04") && IDS.iter().any(|id| p.contains(id))
        })
    }
}

/// One open collection with a read always pending.
struct Port {
    file: Owned,
    ready: Owned,
    io: Box<OVERLAPPED>,
    buf: Box<[u8; 64]>,
}

impl Port {
    fn open(col: &str) -> Result<Self> {
        unsafe {
            let path = HSTRING::from(find(col).ok_or(ERROR_DEVICE_NOT_CONNECTED)?);
            let file = Owned(CreateFileW(
                &path,
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )?);
            let mut p = Port { file, ready: event()?, io: Default::default(), buf: Box::new([0; 64]) };
            p.arm()?;
            Ok(p)
        }
    }
    fn arm(&mut self) -> Result<()> {
        unsafe {
            *self.io = OVERLAPPED { hEvent: self.ready.0, ..Default::default() };
            pending(ReadFile(self.file.0, Some(&mut self.buf[..]), None, Some(&mut *self.io)))
        }
    }
    /// Takes the finished report and starts the next read.
    fn take(&mut self) -> Result<[u8; 64]> {
        unsafe {
            let mut n = 0;
            GetOverlappedResult(self.file.0, &*self.io, &mut n, false)?;
            let mut r = *self.buf;
            r[n as usize..].fill(0);
            self.arm()?;
            Ok(r)
        }
    }
    fn write(&self, report: &[u8; 64]) -> Result<()> {
        unsafe {
            let done = event()?;
            let mut io = OVERLAPPED { hEvent: done.0, ..Default::default() };
            pending(WriteFile(self.file.0, Some(report), None, Some(&mut io)))?;
            if WaitForMultipleObjects(&[done.0], false, 1000) != WAIT_OBJECT_0 {
                let _ = CancelIoEx(self.file.0, Some(&io));
            }
            GetOverlappedResult(self.file.0, &io, &mut 0, true)
        }
    }
}

impl Drop for Port {
    // the kernel owns io and buf until the pending read is really finished
    fn drop(&mut self) {
        unsafe {
            let _ = CancelIoEx(self.file.0, Some(&*self.io));
            let _ = GetOverlappedResult(self.file.0, &*self.io, &mut 0, true);
        }
    }
}

fn pending(r: Result<()>) -> Result<()> {
    match r {
        Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => Ok(()),
        r => r,
    }
}

enum Msg {
    Set(Set),
    Reopen,
    Quit,
}

/// Handle to the headset thread.
pub struct Headset {
    tx: Sender<Msg>,
    wake: Owned,
    thread: Option<std::thread::JoinHandle<()>>,
}
unsafe impl Send for Headset {}
unsafe impl Sync for Headset {}

impl Headset {
    /// `changed` runs on the headset thread whenever the state differs.
    pub fn start(changed: impl Fn(State) + Send + 'static) -> Result<Self> {
        let (tx, rx) = channel();
        let wake = event()?;
        let raw = wake.0.0 as usize;
        let thread = std::thread::Builder::new().name("headset".into()).spawn(move || run(rx, HANDLE(raw as _), changed, session)).ok();
        Ok(Self { tx, wake, thread })
    }
    fn send(&self, m: Msg) {
        let _ = self.tx.send(m);
        unsafe {
            let _ = SetEvent(self.wake.0);
        }
    }
    pub fn set(&self, s: Set) {
        self.send(Msg::Set(s));
    }
    /// Call after resume or when a device arrives.
    pub fn reopen(&self) {
        self.send(Msg::Reopen);
    }
}

impl Drop for Headset {
    fn drop(&mut self) {
        self.send(Msg::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// `session` is a parameter so the tests can run this loop without a device.
fn run<F: Fn(State)>(rx: Receiver<Msg>, wake: HANDLE, changed: F, mut session: impl FnMut(&Receiver<Msg>, HANDLE, &mut State, &F) -> Result<bool>) {
    loop {
        let mut state = State::default();
        let quit = session(&rx, wake, &mut state, &changed);
        changed(State::default());
        match quit {
            Ok(true) => return,
            // asked to reopen: waiting below would hide the headset and throw away the next setting sent
            Ok(false) => {
                // the reopen used up the signal; anything queued behind it must still wake the new session
                unsafe {
                    let _ = SetEvent(wake);
                }
                continue;
            }
            Err(_) => {}
        }
        // unplugged: sleep until something happens, with a slow retry in case a notification was missed
        unsafe {
            WaitForMultipleObjects(&[wake], false, 15_000);
        }
        while let Ok(m) = rx.try_recv() {
            if matches!(m, Msg::Quit) {
                return;
            }
        }
    }
}

fn session(rx: &Receiver<Msg>, wake: HANDLE, state: &mut State, changed: &impl Fn(State)) -> Result<bool> {
    let mut cmd = Port::open("col01")?;
    let mut events = Port::open("col02")?;
    state.present = true;
    let query = |cmd: &Port| -> Result<()> {
        for q in QUERIES {
            let mut r = [0; 64];
            (r[0], r[1]) = (6, q);
            cmd.write(&r)?;
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    };
    query(&cmd)?;
    let mut save_at: Option<Instant> = None;
    loop {
        let wait = save_at.map_or(60_000, |t| t.saturating_duration_since(Instant::now()).as_millis() as u32);
        debug_assert!(wait != INFINITE);
        let before = *state;
        match unsafe { WaitForMultipleObjects(&[wake, cmd.ready.0, events.ready.0], false, wait) } {
            WAIT_OBJECT_0 => {
                // only the newest position counts: writing every step of a drag would lag behind the mouse
                let mut mix = None;
                while let Ok(m) = rx.try_recv() {
                    match m {
                        Msg::Quit | Msg::Reopen => {
                            // store a change still waiting; a device that is already gone cannot take it
                            if save_at.is_some() {
                                let _ = save(&cmd);
                            }
                            return Ok(matches!(m, Msg::Quit));
                        }
                        Msg::Set(s @ Set::ChatMix(_)) => mix = Some(s),
                        Msg::Set(s) => {
                            cmd.write(&s.report())?;
                            std::thread::sleep(Duration::from_millis(50));
                            // persist once the user stops dragging, not on every step
                            if !matches!(s, Set::DialEvents(_)) {
                                save_at = Some(Instant::now() + Duration::from_millis(1500));
                            }
                        }
                    }
                }
                if let Some(s) = mix {
                    cmd.write(&s.report())?;
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            w if w.0 == 1 => {
                state.apply(&cmd.take()?);
            }
            w if w.0 == 2 => {
                state.apply(&events.take()?);
            }
            WAIT_TIMEOUT if save_at.is_some() => {
                save(&cmd)?;
                save_at = None;
                query(&cmd)?;
            }
            WAIT_TIMEOUT => query(&cmd)?,
            _ => return Err(windows::core::Error::from_thread()),
        }
        if *state != before {
            changed(*state);
        }
    }
}

fn save(cmd: &Port) -> Result<()> {
    let mut r = [0; 64];
    (r[0], r[1]) = (6, 9);
    cmd.write(&r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(hex: &str) -> [u8; 64] {
        let mut r = [0; 64];
        for (d, s) in r.iter_mut().zip(hex.split(' ')) {
            *d = u8::from_str_radix(s, 16).unwrap();
        }
        r
    }

    /// Both replies were read from the real headset.
    #[test]
    fn decodes_real_status_replies() {
        let mut s = State::default();
        assert!(s.apply(&report("06 b0 00 00 01 00 07 08 01 00 02 0a 06 01 08 08")));
        assert_eq!((s.power, s.percent(), s.spare, s.anc, s.auto_off, s.radio, s.mic_led, s.mic_muted), (Power::On, Some(87), 8, 2, 6, 1, 10, false));
        assert!(s.apply(&report("06 b0 00 00 01 00 00 08 01 00 02 0a 06 01 04 01")));
        assert_eq!((s.power, s.percent()), (Power::Off, None));
    }

    #[test]
    fn no_setting_can_emit_a_dangerous_opcode() {
        use Set::*;
        for v in 0..=255u8 {
            for s in [
                AutoOff(v),
                OledDim(v),
                MicLed(v),
                OledBrightness(v),
                MicVolume(v),
                Transparency(v),
                BtAtPowerOn(v & 1 == 1),
                BtCall(v),
                HomeScreen(v),
                Radio(v),
                Gain(v),
                Sidetone(v),
                Output(v),
                Anc(v),
                DialEvents(v & 1 == 1),
                ChatMix([v, 255 - v]),
            ] {
                let r = s.report();
                assert_eq!(r[0], 6);
                assert!(![0x01, 0xa1, 0xbb, 0xeb, 0xb0].contains(&r[1]), "{s:?}");
                assert!(r[2..].iter().all(|x| *x <= 100), "{s:?}");
            }
        }
    }

    #[test]
    fn a_reopen_starts_the_next_session_at_once() {
        let (_tx, rx) = channel();
        let wake = event().unwrap();
        let (mut sessions, began) = (0, Instant::now());
        run(
            rx,
            wake.0,
            |_| {},
            |_, wake, _, _| {
                sessions += 1;
                if sessions == 2 {
                    assert_eq!(unsafe { WaitForMultipleObjects(&[wake], false, 0) }, WAIT_OBJECT_0, "queued messages would sit unread");
                }
                Ok(sessions == 2)
            },
        );
        assert!(began.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn encodes_documented_reports() {
        assert_eq!(Set::Anc(2).report()[..4], [6, 0xbd, 2, 0]);
        assert_eq!(Set::AutoOff(6).report()[..3], [6, 0xc1, 6]);
        assert_eq!(Set::ChatMix([50, 100]).report()[..5], [6, 0x45, 50, 100, 0]);
    }

    #[test]
    fn only_the_dial_counts_as_a_turn() {
        let mut s = State::default();
        let mut read = [0; 64];
        (read[0], read[1], read[20], read[21]) = (6, 0x20, 50, 100);
        assert!(s.apply(&read));
        assert_eq!((s.chatmix, s.dial_turns), ([50, 100], 0));
        assert!(s.apply(&report("07 45 64 5b")));
        assert_eq!((s.chatmix, s.dial_turns), ([100, 91], 1));
    }

    /// Writes every ChatMix step to the real base station, reads each back, then restores the position.
    #[test]
    #[ignore = "needs the base station"]
    fn live_chatmix_position_can_be_set() {
        let mut cmd = Port::open("col01").unwrap();
        let mut events = Port::open("col02").unwrap();
        let mut read = |set: Option<[u8; 2]>| {
            if let Some(v) = set {
                cmd.write(&Set::ChatMix(v).report()).unwrap();
                std::thread::sleep(Duration::from_millis(50));
            }
            let mut q = [0; 64];
            (q[0], q[1]) = (6, 0x20);
            cmd.write(&q).unwrap();
            loop {
                assert_eq!(unsafe { WaitForMultipleObjects(&[cmd.ready.0], false, 1000) }, WAIT_OBJECT_0, "no reply");
                let r = cmd.take().unwrap();
                if r[1] == 0x20 {
                    std::thread::sleep(Duration::from_millis(50));
                    return [r[20], r[21]];
                }
            }
        };
        let was = read(None);
        let got: Vec<_> = (-12..=12).map(|i| crate::config::chatmix_to_dial(i as f32 / 12.0)).map(|v| (v, read(Some(v)))).collect();
        let back = read(Some(crate::config::chatmix_to_dial(crate::config::dial_to_chatmix(was))));
        println!("was {was:?}, back {back:?}\n{got:?}");
        let mut echoes = 0;
        while unsafe { WaitForMultipleObjects(&[events.ready.0], false, 200) } == WAIT_OBJECT_0 {
            echoes += (events.take().unwrap()[1] == 0x45) as u32;
        }
        println!("echoed as turns: {echoes}");
        assert_eq!(back, was);
        assert!(got.iter().all(|(v, r)| v.iter().zip(r).all(|(a, b)| a.abs_diff(*b) <= 1)));
        assert_eq!(echoes, 0);
    }
}
