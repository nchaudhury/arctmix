//! Windows side of routing: devices, which programs make sound, and the default output.
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, PROPERTYKEY};
use windows::Win32::Media::Audio::Endpoints::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::RoGetActivationFactory;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::{BOOL, GUID, HRESULT, HSTRING, IUnknown, Interface, PCWSTR, PWSTR, Ref, Result, implement, interface};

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
    /// The supported headset, told by its USB ids: names differ between PCs and can be changed.
    pub headset: bool,
}

/// Active devices.
pub fn devices(flow: EDataFlow) -> Result<Vec<Device>> {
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

pub fn volume(device: &str) -> Result<IAudioEndpointVolume> {
    unsafe { enumerator()?.GetDevice(&HSTRING::from(device))?.Activate(CLSCTX_ALL, None) }
}

/// Listens to a microphone, or to what an output plays. Windows shows a microphone as in use while this exists.
pub struct Listen {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    pub channels: usize,
    pub rate: f32,
}
impl Listen {
    pub fn new(device: &str, output: bool) -> Result<Self> {
        unsafe {
            let client: IAudioClient = enumerator()?.GetDevice(&HSTRING::from(device))?.Activate(CLSCTX_ALL, None)?;
            let format = client.GetMixFormat()?; // always 32-bit float in shared mode
            let (channels, rate) = ((*format).nChannels as usize, (*format).nSamplesPerSec as f32);
            let r = client.Initialize(AUDCLNT_SHAREMODE_SHARED, if output { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 }, 2_000_000, 0, format, None);
            CoTaskMemFree(Some(format as _));
            r?;
            let capture = client.GetService()?;
            client.Start()?;
            Ok(Self { client, capture, channels, rate })
        }
    }
    /// Highest level since the last call, 0..1. Fails when the microphone has gone.
    pub fn peak(&self) -> Result<f32> {
        let mut peak = 0f32;
        self.read(|heard| peak = heard.iter().fold(peak, |m, x| m.max(x.abs())))?;
        Ok(peak.min(1.0))
    }
    /// Hands over everything but silence since the last call, with the channels interleaved.
    pub fn read(&self, mut f: impl FnMut(&[f32])) -> Result<()> {
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 == 0 && frames > 0 {
                    f(std::slice::from_raw_parts(data as *const f32, frames as usize * self.channels));
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
        Ok(())
    }
}
impl Drop for Listen {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

/// Posts `msg` to a window as soon as a program opens a sound session.
#[implement(IAudioSessionNotification)]
struct Notify(usize, u32);
impl IAudioSessionNotification_Impl for Notify_Impl {
    fn OnSessionCreated(&self, _: Ref<IAudioSessionControl>) -> Result<()> {
        unsafe { PostMessageW(Some(windows::Win32::Foundation::HWND(self.0 as _)), self.1, Default::default(), Default::default()) }
    }
}

/// Keeps the notification above registered for one device.
pub struct Watch {
    sessions: IAudioSessionManager2,
    on_session: IAudioSessionNotification,
}
impl Watch {
    pub fn new(device: &str, hwnd: usize, msg: u32) -> Result<Self> {
        unsafe {
            let sessions: IAudioSessionManager2 = enumerator()?.GetDevice(&HSTRING::from(device))?.Activate(CLSCTX_ALL, None)?;
            let on_session: IAudioSessionNotification = Notify(hwnd, msg).into();
            sessions.RegisterSessionNotification(&on_session)?;
            // Windows only starts sending session notifications after the list was read once
            sessions.GetSessionEnumerator()?.GetCount()?;
            Ok(Self { sessions, on_session })
        }
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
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
    fn set_property(&self, device: PCWSTR, effects: BOOL, key: *const PROPERTYKEY, value: *const PROPVARIANT) -> HRESULT;
    fn set_default(&self, device: PCWSTR, role: ERole) -> HRESULT;
}

fn policy() -> Result<IPolicyConfig> {
    unsafe { CoCreateInstance(&GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9), None, CLSCTX_ALL) }
}

/// Turns on "Audio enhancements" for an output, the switch in Windows' Sound settings. Without it Windows runs no
/// plug-in there. Needs no admin rights and works at once.
pub fn allow_effects(device: &str) -> Result<()> {
    const DISABLED: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e), pid: 5 };
    unsafe { policy()?.set_property(PCWSTR(HSTRING::from(device).as_ptr()), true.into(), &DISABLED, &PROPVARIANT::from(0u32)).ok() }
}

/// Makes `device` the default for everything, calls included.
pub fn set_default(device: &str) -> Result<()> {
    unsafe {
        let p = policy()?;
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
    fn the_headset_is_known_by_its_usb_ids() {
        assert!(is_headset(r"{1}.USB\VID_1038&PID_12E5&MI_00\9&8F91A61&0&0000"));
        assert!(is_headset(r"{1}.usb\vid_1038&pid_12e0&mi_00\x"));
        assert!(!is_headset(r"{1}.USB\VID_413C&PID_B100&MI_00\7&1A0C2292&0&0000"));
        assert!(!is_headset(""));
    }

    /// Needs the headset. Turn "Audio enhancements" off for it in Windows first to see the change.
    #[test]
    #[ignore = "needs the headset"]
    fn live_effects_can_be_allowed() {
        unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED).unwrap() };
        let headset = devices(eRender).unwrap().into_iter().find(|d| d.headset).unwrap();
        allow_effects(&headset.id).unwrap();
        assert_ne!(crate::setup::installed(&headset.id), crate::setup::Installed::Off);
    }
}
