//! Windows side of routing: devices, which programs make sound, and the defaults this app borrows.
use std::path::PathBuf;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, PROPERTYKEY};
use windows::Win32::Media::Audio::Endpoints::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::RoGetActivationFactory;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, Interface, PCWSTR, PWSTR, Ref, Result, implement, interface};

// the other vendor's software and virtual devices: detecting them takes their real names
const RIVALS: [&str; 6] =
    ["steelseriesggez.exe", "steelseriesggclient.exe", "steelseriesgg.exe", "steelseriessonar.exe", "steelseriesengine.exe", "steelseriesprism.exe"];
pub const RIVAL_DEVICE: &str = "SteelSeries Sonar";

/// Whether a device instance path, such as `{1}.USB\VID_1038&PID_12E5&MI_00\...`, is the supported headset's.
fn is_headset(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    crate::hid::IDS.iter().any(|id| path.contains(id))
}

pub fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// Windows' form factor: 1 speakers, 3 headphones, 8 S/PDIF, 9 HDMI or DisplayPort.
    pub form: u32,
    /// The supported headset, told by its USB ids: names differ between PCs and can be changed.
    pub headset: bool,
}

/// Active devices.
pub fn devices(flow: EDataFlow) -> Result<Vec<Device>> {
    const FORM: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e), pid: 0 };
    const PATH: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xb3f8fa53_0004_438e_9003_51a46e139bfc), pid: 2 };
    unsafe {
        let all = enumerator()?.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
        (0..all.GetCount()?)
            .map(|i| {
                let d = all.Item(i)?;
                let props = d.OpenPropertyStore(STGM_READ)?;
                Ok(Device {
                    id: take(d.GetId()?),
                    name: props.GetValue(&PKEY_Device_FriendlyName)?.to_string(),
                    form: u32::try_from(&props.GetValue(&FORM)?).unwrap_or(0),
                    headset: props.GetValue(&PATH).is_ok_and(|p| is_headset(&p.to_string())),
                })
            })
            .collect()
    }
}

unsafe fn take(s: PWSTR) -> String {
    unsafe {
        let r = s.to_string().unwrap_or_default();
        CoTaskMemFree(Some(s.0 as _));
        r
    }
}

pub fn default_device(flow: EDataFlow) -> Result<String> {
    unsafe { Ok(take(enumerator()?.GetDefaultAudioEndpoint(flow, eMultimedia)?.GetId()?)) }
}

/// Outputs that could take the programs' sound, best first: something with nothing plugged in.
pub fn spare_outputs(all: &[Device]) -> Vec<Device> {
    let mut v: Vec<Device> = all.iter().filter(|d| !d.headset && !d.name.contains(RIVAL_DEVICE)).cloned().collect();
    v.sort_by_key(|d| match d.form {
        8 => 0,
        9 => 1,
        1 => 3,
        _ => 2,
    });
    v
}

#[derive(Clone, PartialEq, Debug)]
pub struct Session {
    pub pid: u32,
    pub name: String,
    pub device: String,
}

/// Programs with an open audio session on any output, this app excluded.
pub fn sessions(outputs: &[Device]) -> Vec<Session> {
    let mut out: Vec<Session> = vec![];
    for d in outputs {
        let _ = each_session(&d.id, |pid| {
            if pid == 0 || pid == std::process::id() || out.iter().any(|s| s.pid == pid && s.device == d.id) {
                return;
            }
            let Some(name) = process_name(pid) else { return };
            if !name.eq_ignore_ascii_case("audiodg") {
                out.push(Session { pid, name, device: d.id.clone() });
            }
        });
    }
    out
}

fn each_session(device: &str, mut f: impl FnMut(u32)) -> Result<()> {
    unsafe {
        let m: IAudioSessionManager2 = enumerator()?.GetDevice(&HSTRING::from(device))?.Activate(CLSCTX_ALL, None)?;
        let list = m.GetSessionEnumerator()?;
        for i in 0..list.GetCount()? {
            let s: IAudioSessionControl2 = list.GetSession(i)?.cast()?;
            if s.GetState()? != AudioSessionStateExpired {
                f(s.GetProcessId().unwrap_or(0));
            }
        }
        Ok(())
    }
}

fn process_name(pid: u32) -> Option<String> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut buf, mut len) = ([0u16; 1024], 1024);
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(p);
        ok.ok()?;
        std::path::Path::new(&String::from_utf16_lossy(&buf[..len as usize])).file_stem().map(|s| s.to_string_lossy().into_owned())
    }
}

/// Every running process as (id, parent id, exe name in lower case).
pub fn processes() -> Vec<(u32, u32, String)> {
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return vec![] };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut out = vec![];
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            let name: Vec<u16> = e.szExeFile.iter().copied().take_while(|c| *c != 0).collect();
            out.push((e.th32ProcessID, e.th32ParentProcessID, String::from_utf16_lossy(&name).to_lowercase()));
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        out
    }
}

/// Recording a process includes its children, so a child of a recorded process must not be recorded again.
pub fn topmost(pids: &[u32], procs: &[(u32, u32, String)]) -> Vec<u32> {
    let parent = |p: u32| procs.iter().find(|x| x.0 == p).map(|x| x.1);
    pids.iter()
        .copied()
        .filter(|p| {
            let mut at = *p;
            // process ids are reused, so a parent chain can loop: stop after a while
            for _ in 0..32 {
                match parent(at) {
                    Some(up) if up != 0 && up != at => at = up,
                    _ => return true,
                }
                if at == *p {
                    return true;
                }
                if pids.contains(&at) {
                    return false;
                }
            }
            true
        })
        .collect()
}

pub fn volume(device: &str) -> Result<IAudioEndpointVolume> {
    unsafe { enumerator()?.GetDevice(&HSTRING::from(device))?.Activate(CLSCTX_ALL, None) }
}

/// Listens to a microphone for its level only. Windows shows the microphone as in use while this exists.
pub struct Listen {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    samples: usize,
}
impl Listen {
    pub fn new(device: &str) -> Result<Self> {
        unsafe {
            let client: IAudioClient = enumerator()?.GetDevice(&HSTRING::from(device))?.Activate(CLSCTX_ALL, None)?;
            let format = client.GetMixFormat()?; // always 32-bit float in shared mode
            let samples = (*format).nChannels as usize;
            let r = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 2_000_000, 0, format, None);
            CoTaskMemFree(Some(format as _));
            r?;
            let capture = client.GetService()?;
            client.Start()?;
            Ok(Self { client, capture, samples })
        }
    }
    /// Highest level since the last call, 0..1. Fails when the microphone has gone.
    pub fn peak(&self) -> Result<f32> {
        let mut peak = 0f32;
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 == 0 && frames > 0 {
                    let heard = std::slice::from_raw_parts(data as *const f32, frames as usize * self.samples);
                    peak = heard.iter().fold(peak, |m, x| m.max(x.abs()));
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
        Ok(peak.min(1.0))
    }
}
impl Drop for Listen {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// Marks the volume changes this app makes, so they do not come back to it as news.
pub const OURS: GUID = GUID::from_u128(0x6e1d3f0a_5b2c_4c77_9f41_8a0d2c9e7b15);

/// Posts `msg` to a window as soon as a volume key is pressed or a program opens a sound session.
#[implement(IAudioEndpointVolumeCallback, IAudioSessionNotification)]
struct Notify(usize, u32);
impl Notify_Impl {
    fn post(&self) -> Result<()> {
        unsafe { PostMessageW(Some(windows::Win32::Foundation::HWND(self.0 as _)), self.1, Default::default(), Default::default()) }
    }
}
impl IAudioEndpointVolumeCallback_Impl for Notify_Impl {
    fn OnNotify(&self, data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        // a fader drag would otherwise rescan every program once per mouse move
        if unsafe { data.as_ref() }.is_some_and(|d| d.guidEventContext == OURS) {
            return Ok(());
        }
        self.post()
    }
}
impl IAudioSessionNotification_Impl for Notify_Impl {
    fn OnSessionCreated(&self, _: Ref<IAudioSessionControl>) -> Result<()> {
        self.post()
    }
}

/// Keeps the notifications above registered for one device.
pub struct Watch {
    volume: IAudioEndpointVolume,
    on_volume: IAudioEndpointVolumeCallback,
    sessions: IAudioSessionManager2,
    on_session: IAudioSessionNotification,
}
impl Watch {
    pub fn new(device: &str, hwnd: usize, msg: u32) -> Result<Self> {
        unsafe {
            let volume = volume(device)?;
            let on_volume: IAudioEndpointVolumeCallback = Notify(hwnd, msg).into();
            volume.RegisterControlChangeNotify(&on_volume)?;
            let sessions: IAudioSessionManager2 = enumerator()?.GetDevice(&HSTRING::from(device))?.Activate(CLSCTX_ALL, None)?;
            let on_session: IAudioSessionNotification = Notify(hwnd, msg).into();
            sessions.RegisterSessionNotification(&on_session)?;
            // Windows only starts sending session notifications after the list was read once
            sessions.GetSessionEnumerator()?.GetCount()?;
            Ok(Self { volume, on_volume, sessions, on_session })
        }
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            let _ = self.volume.UnregisterControlChangeNotify(&self.on_volume);
            let _ = self.sessions.UnregisterSessionNotification(&self.on_session);
        }
    }
}

// Two undocumented Windows interfaces, the ones behind the Sound settings page. EarTrumpet and
// SoundSwitch rely on them too.
#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    fn u0(&self) -> HRESULT;
    fn u1(&self) -> HRESULT;
    fn u2(&self) -> HRESULT;
    fn u3(&self) -> HRESULT;
    fn u4(&self) -> HRESULT;
    fn u5(&self) -> HRESULT;
    fn u6(&self) -> HRESULT;
    fn u7(&self) -> HRESULT;
    fn u8(&self) -> HRESULT;
    fn u9(&self) -> HRESULT;
    fn set_default(&self, device: PCWSTR, role: ERole) -> HRESULT;
}

/// Makes `device` the default for everything, calls included.
pub fn set_default(device: &str) -> Result<()> {
    unsafe {
        let p: IPolicyConfig = CoCreateInstance(&GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9), None, CLSCTX_ALL)?;
        let id = HSTRING::from(device);
        for role in [eConsole, eMultimedia, eCommunications] {
            p.set_default(PCWSTR(id.as_ptr()), role).ok()?;
        }
        Ok(())
    }
}

#[interface("ab3d4648-e242-459f-b02f-541c70306324")]
unsafe trait IPolicyFactory: IUnknown {
    // the first three belong to IInspectable, the rest are not used here
    fn i0(&self) -> HRESULT;
    fn i1(&self) -> HRESULT;
    fn i2(&self) -> HRESULT;
    fn u0(&self) -> HRESULT;
    fn u1(&self) -> HRESULT;
    fn u2(&self) -> HRESULT;
    fn u3(&self) -> HRESULT;
    fn u4(&self) -> HRESULT;
    fn u5(&self) -> HRESULT;
    fn u6(&self) -> HRESULT;
    fn u7(&self) -> HRESULT;
    fn u8(&self) -> HRESULT;
    fn u9(&self) -> HRESULT;
    fn u10(&self) -> HRESULT;
    fn u11(&self) -> HRESULT;
    fn u12(&self) -> HRESULT;
    fn u13(&self) -> HRESULT;
    fn u14(&self) -> HRESULT;
    fn u15(&self) -> HRESULT;
    fn u16(&self) -> HRESULT;
    fn u17(&self) -> HRESULT;
    fn u18(&self) -> HRESULT;
    fn set_endpoint(&self, pid: u32, flow: EDataFlow, role: ERole, device: *mut core::ffi::c_void) -> HRESULT;
}

/// Clears a program's own output choice in Windows' volume mixer, so it follows the default again.
pub fn follow_default(pid: u32) -> Result<()> {
    unsafe {
        let p: IPolicyFactory = RoGetActivationFactory(&HSTRING::from("Windows.Media.Internal.AudioPolicyConfig"))?;
        for role in [eConsole, eMultimedia] {
            p.set_endpoint(pid, eRender, role, std::ptr::null_mut()).ok()?;
        }
        Ok(())
    }
}

/// What must be put back when the app stops. It is on disk while the app runs, so a crash or a power
/// cut cannot leave the PC silent: the guard process or the next start reads it.
#[derive(Clone, PartialEq, Debug)]
pub struct Borrowed {
    /// The app instance it belongs to.
    pub owner: u32,
    pub spare: String,
    pub volume: f32,
    pub muted: bool,
    pub headset: String,
}
impl Borrowed {
    fn path() -> PathBuf {
        crate::config::folder().join("restore.txt")
    }
    pub fn load() -> Option<Self> {
        Self::parse(&std::fs::read_to_string(Self::path()).ok()?)
    }
    fn parse(s: &str) -> Option<Self> {
        let l: Vec<&str> = s.lines().collect();
        let [owner, spare, volume, muted, headset] = l[..] else { return None };
        Some(Self {
            owner: owner.parse().ok()?,
            spare: spare.into(),
            volume: volume.parse().ok().filter(|v| (0.0..=1.0).contains(v))?,
            muted: muted == "true",
            headset: headset.into(),
        })
    }
    fn text(&self) -> String {
        format!("{}\n{}\n{}\n{}\n{}\n", self.owner, self.spare, self.volume, self.muted, self.headset)
    }

    /// Sends every program to the muted spare output.
    pub fn begin(spare: &str, headset: &str) -> Result<Self> {
        // a leftover file holds the real original values; what Windows says now is our own doing
        if let Some(old) = Self::load() {
            old.give_back();
        }
        unsafe {
            let v = volume(spare)?;
            let b = Self {
                owner: std::process::id(),
                spare: spare.into(),
                volume: v.GetMasterVolumeLevelScalar()?,
                muted: v.GetMute()?.as_bool(),
                headset: headset.into(),
            };
            let _ = std::fs::create_dir_all(crate::config::folder());
            std::fs::write(Self::path(), b.text()).map_err(|e| windows::core::Error::new(windows::Win32::Foundation::E_FAIL, e.to_string()))?;
            v.SetMute(true, std::ptr::null())?;
            if let Err(e) = set_default(spare) {
                b.give_back();
                return Err(e);
            }
            Ok(b)
        }
    }

    /// Programs go straight to the headset again.
    pub fn give_back(&self) {
        // leave the default alone if the user has picked another device meanwhile
        if default_device(eRender).is_ok_and(|d| d == self.spare) {
            let _ = set_default(&self.headset);
        }
        if let Ok(v) = volume(&self.spare) {
            unsafe {
                let _ = v.SetMasterVolumeLevelScalar(self.volume, std::ptr::null());
                let _ = v.SetMute(self.muted, std::ptr::null());
            }
        }
        let _ = std::fs::remove_file(Self::path());
    }
}

/// Body of `arctmix --guard <pid>`: waits for the app to end, then cleans up if it could not.
pub fn guard(pid: u32) {
    unsafe {
        if let Ok(p) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(p, INFINITE);
            let _ = CloseHandle(p);
        }
    }
    // a newer instance may already be running with its own entry
    if let Some(b) = Borrowed::load().filter(|b| b.owner == pid) {
        b.give_back();
    }
}

/// Process ids of the other vendor's software, supervisor first so it cannot restart the others.
pub fn rival_processes(procs: &[(u32, u32, String)]) -> Vec<u32> {
    let mut found: Vec<(usize, u32)> = procs.iter().filter_map(|p| Some((RIVALS.iter().position(|g| *g == p.2)?, p.0))).collect();
    found.sort();
    found.into_iter().map(|p| p.1).collect()
}

/// That software overwrites headset settings while it runs, has no clean exit for outside programs and ignores close requests.
pub fn close_rival() {
    for pid in rival_processes(&processes()) {
        unsafe {
            if let Ok(p) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                let _ = TerminateProcess(p, 0);
                let _ = CloseHandle(p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_is_recorded_only_through_its_parent() {
        let p = |id, up| (id, up, String::new());
        let procs = [p(4, 0), p(10, 4), p(11, 10), p(12, 11), p(20, 4), p(30, 31), p(31, 30)];
        assert_eq!(topmost(&[10, 12, 20], &procs), [10, 20]);
        assert_eq!(topmost(&[12], &procs), [12]);
        // reused ids can make two processes look like each other's parent
        assert_eq!(topmost(&[30], &procs), [30]);
    }

    #[test]
    fn the_unused_digital_output_is_picked_before_speakers() {
        let d = |name: &str, form| Device { id: name.into(), name: name.into(), form, headset: name == "Headphones" };
        let rival = format!("{RIVAL_DEVICE} - Gaming");
        let all = [d("Speakers", 1), d("Headphones", 3), d(&rival, 1), d("Monitor", 9), d("Digital Output", 8)];
        assert_eq!(spare_outputs(&all).iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["Digital Output", "Monitor", "Speakers"]);
        assert!(spare_outputs(&all[1..3]).is_empty());
    }

    #[test]
    fn the_headset_is_known_by_its_usb_ids() {
        assert!(is_headset(r"{1}.USB\VID_1038&PID_12E5&MI_00\9&8F91A61&0&0000"));
        assert!(is_headset(r"{1}.usb\vid_1038&pid_12e0&mi_00\x"));
        assert!(!is_headset(r"{1}.USB\VID_413C&PID_B100&MI_00\7&1A0C2292&0&0000"));
        assert!(!is_headset(""));
    }

    #[test]
    fn our_own_volume_changes_do_not_ask_for_a_rescan() {
        use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW};
        const MSG_ID: u32 = 0x8003;
        // no window: the message goes to this thread's own queue
        let notify: IAudioEndpointVolumeCallback = Notify(0, MSG_ID).into();
        let posted = |context| unsafe {
            let mut data = AUDIO_VOLUME_NOTIFICATION_DATA { guidEventContext: context, ..Default::default() };
            notify.OnNotify(&mut data).unwrap();
            PeekMessageW(&mut MSG::default(), None, MSG_ID, MSG_ID, PM_REMOVE).as_bool()
        };
        assert!(posted(GUID::zeroed()), "a volume key must still reach the app");
        assert!(!posted(OURS));
    }

    #[test]
    fn restore_file_survives_a_round_trip_and_rejects_damage() {
        let b = Borrowed { owner: 42, spare: "{0.0.0}.{a}".into(), volume: 0.547, muted: false, headset: "{0.0.0}.{b}".into() };
        assert_eq!(Borrowed::parse(&b.text()), Some(b));
        assert_eq!(Borrowed::parse("1\nx\n7\ntrue\ny"), None);
        assert_eq!(Borrowed::parse("x\n"), None);
    }
}
