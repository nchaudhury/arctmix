//! Which app plays where, and the Windows volume of each device.
use crate::audio::enumerator;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::RoGetActivationFactory;
use windows::core::{HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, Interface, PWSTR, Result, interface};

#[derive(Clone, PartialEq, Debug)]
pub struct App { pub pid: u32, pub name: String, pub device: usize }

/// Apps with an open audio session on any of `devices`, one entry per program and device.
pub fn apps(devices: &[String]) -> Vec<App> {
    let mut out: Vec<App> = vec![];
    for (n, id) in devices.iter().enumerate() {
        let _ = each_session(id, |s, state| {
            if state == AudioSessionStateExpired { return; }
            let pid = unsafe { s.GetProcessId() }.unwrap_or(0);
            if pid == 0 || pid == std::process::id() { return; }
            let Some(name) = process_name(pid) else { return };
            if name.eq_ignore_ascii_case("audiodg") || out.iter().any(|a| a.device == n && a.name == name) { return; }
            out.push(App { pid, name, device: n });
        });
    }
    out
}

/// True while some program is recording from (or playing to) the device.
pub fn in_use(device: &str) -> bool {
    let mut used = false;
    let _ = each_session(device, |_, state| used |= state == AudioSessionStateActive);
    used
}

fn each_session(device: &str, mut f: impl FnMut(&IAudioSessionControl2, AudioSessionState)) -> Result<()> { unsafe {
    let m: IAudioSessionManager2 = enumerator()?.GetDevice(&HSTRING::from(device))?.Activate(CLSCTX_ALL, None)?;
    let list = m.GetSessionEnumerator()?;
    for i in 0..list.GetCount()? {
        let s: IAudioSessionControl2 = list.GetSession(i)?.cast()?;
        f(&s, s.GetState()?);
    }
    Ok(())
}}

fn process_name(pid: u32) -> Option<String> { unsafe {
    let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let (mut buf, mut len) = ([0u16; 1024], 1024);
    let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
    let _ = CloseHandle(p);
    ok.ok()?;
    std::path::Path::new(&String::from_utf16_lossy(&buf[..len as usize])).file_stem().map(|s| s.to_string_lossy().into_owned())
}}

pub fn volume(device: &str) -> Result<IAudioEndpointVolume> { unsafe { enumerator()?.GetDevice(&HSTRING::from(device))?.Activate(CLSCTX_ALL, None) } }

// Windows' own per-app output setting, the one behind Settings > Volume mixer. It is undocumented;
// EarTrumpet and SoundSwitch use the same interface.
#[interface("ab3d4648-e242-459f-b02f-541c70306324")]
unsafe trait IPolicyFactory: IUnknown {
    // the first three belong to IInspectable, the rest are not used here
    fn i0(&self) -> HRESULT; fn i1(&self) -> HRESULT; fn i2(&self) -> HRESULT;
    fn u0(&self) -> HRESULT; fn u1(&self) -> HRESULT; fn u2(&self) -> HRESULT; fn u3(&self) -> HRESULT; fn u4(&self) -> HRESULT;
    fn u5(&self) -> HRESULT; fn u6(&self) -> HRESULT; fn u7(&self) -> HRESULT; fn u8(&self) -> HRESULT; fn u9(&self) -> HRESULT;
    fn u10(&self) -> HRESULT; fn u11(&self) -> HRESULT; fn u12(&self) -> HRESULT; fn u13(&self) -> HRESULT; fn u14(&self) -> HRESULT;
    fn u15(&self) -> HRESULT; fn u16(&self) -> HRESULT; fn u17(&self) -> HRESULT; fn u18(&self) -> HRESULT;
    fn set_endpoint(&self, pid: u32, flow: EDataFlow, role: ERole, device: *mut core::ffi::c_void) -> HRESULT;
    fn get_endpoint(&self, pid: u32, flow: EDataFlow, role: ERole, device: *mut *mut core::ffi::c_void) -> HRESULT;
}

fn policy() -> Result<IPolicyFactory> { unsafe { RoGetActivationFactory(&HSTRING::from("Windows.Media.Internal.AudioPolicyConfig")) } }

/// Sends one program's sound to `device`. Windows remembers it for that program.
pub fn send_app(pid: u32, device: &str) -> Result<()> {
    let path = HSTRING::from(format!(r"\\?\SWD#MMDEVAPI#{device}#{{e6327cad-dcec-4949-ae8a-991e976a79d2}}"));
    let p = policy()?;
    for role in [eConsole, eMultimedia] { unsafe { p.set_endpoint(pid, eRender, role, std::mem::transmute_copy(&path)).ok()?; } }
    Ok(())
}

/// The device id Windows has stored for a program, if any.
pub fn app_device(pid: u32) -> Result<String> { unsafe {
    let mut h = HSTRING::new();
    policy()?.get_endpoint(pid, eRender, eMultimedia, &mut h as *mut _ as _).ok()?;
    Ok(h.to_string_lossy())
}}
