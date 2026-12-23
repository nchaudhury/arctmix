//! Puts the audio plug-in into Windows and takes it out again. Needs admin rights, so it runs as its own short
//! process: `arctmix --plugin-install <output id>` and `arctmix --plugin-remove`. No Windows protection is changed.
use crate::link::{View, folder, path};
use std::path::PathBuf;
use std::process::Command;
use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SetFileSecurityW};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::core::{Error, HSTRING, PCWSTR, Result, w};

/// Empty in a build made without the plug-in.
static DLL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/plugin.dll"));
const CLSID: &str = "{6F1D2C0A-5B1E-4A7E-9C55-2F1F8A7D3E01}";
const RENDER: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render";
/// What the outputs had before, one key per output.
const BACKUP: &str = r"SOFTWARE\ArctMix\Before";
/// The effect that gets each program's sound, and the kinds of sound it is for.
const EFFECT: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},5";
const MODES: &str = "{d3993a3f-99c2-4402-b5ec-a92a0367664b},5";
const MODE_DEFAULT: &str = "{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}";

/// Windows' "Audio enhancements" switch for the output: 1 is off, and then no plug-in runs there.
const DISABLED: &str = "{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5";

fn class() -> String {
    format!(r"SOFTWARE\Classes\CLSID\{CLSID}")
}
fn effect_entry() -> String {
    format!(r"SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\{CLSID}")
}
struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}
/// A value as stored: its type and bytes.
type Value = (REG_VALUE_TYPE, Vec<u8>);
impl Key {
    fn open(path: &str, rights: REG_SAM_FLAGS) -> Result<Self> {
        let mut k = HKEY::default();
        unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, &HSTRING::from(path), None, rights, &mut k).ok()? };
        Ok(Self(k))
    }
    fn create(path: &str) -> Result<Self> {
        let mut k = HKEY::default();
        unsafe { RegCreateKeyW(HKEY_LOCAL_MACHINE, &HSTRING::from(path), &mut k).ok()? };
        Ok(Self(k))
    }
    fn get(&self, name: &str) -> Result<Option<Value>> {
        unsafe {
            let (name, mut kind, mut buf, mut len) = (HSTRING::from(name), REG_VALUE_TYPE(0), vec![0u8; 4096], 4096);
            match RegQueryValueExW(self.0, &name, None, Some(&mut kind), Some(buf.as_mut_ptr()), Some(&mut len)) {
                ERROR_FILE_NOT_FOUND => Ok(None),
                ERROR_SUCCESS => {
                    buf.truncate(len as usize);
                    Ok(Some((kind, buf)))
                }
                e => Err(e.into()),
            }
        }
    }
    /// Writes a value, or removes it when there is none.
    fn put(&self, name: &str, v: Option<&Value>) -> Result<()> {
        let name = HSTRING::from(name);
        match unsafe {
            match v {
                Some((kind, bytes)) => RegSetValueExW(self.0, &name, None, *kind, Some(bytes)),
                None => RegDeleteValueW(self.0, &name),
            }
        } {
            ERROR_FILE_NOT_FOUND if v.is_none() => Ok(()),
            e => e.ok(),
        }
    }
    fn children(&self) -> Vec<String> {
        let mut out = vec![];
        unsafe {
            let mut buf = [0u16; 256];
            while RegEnumKeyW(self.0, out.len() as u32, Some(&mut buf)) == ERROR_SUCCESS {
                out.push(String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0).unwrap_or(0)]));
            }
        }
        out
    }
}
fn text(s: &str) -> Value {
    (REG_SZ, s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect())
}
fn list(s: &str) -> Value {
    (REG_MULTI_SZ, s.encode_utf16().chain([0, 0]).flat_map(u16::to_le_bytes).collect())
}
fn number(n: u32) -> Value {
    (REG_DWORD, n.to_le_bytes().into())
}
fn remove_tree(path: &str) -> Result<()> {
    match unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, &HSTRING::from(path)) } {
        ERROR_FILE_NOT_FOUND => Ok(()),
        e => e.ok(),
    }
}
/// The settings key of an output. Its access rules allow no more than reading and writing values.
fn output(guid: &str) -> Result<Key> {
    Key::open(&format!(r"{RENDER}\{guid}\FxProperties"), KEY_QUERY_VALUE | KEY_SET_VALUE)
}
/// The registry name in an output id such as `{0.0.0.00000000}.{fa18...}`.
fn guid(id: &str) -> Option<&str> {
    let g = id.rsplit_once('.')?.1;
    let inner = g.strip_prefix('{')?.strip_suffix('}')?;
    (inner.len() == 36 && inner.chars().all(|c| c.is_ascii_hexdigit() || c == '-')).then_some(g)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Installed {
    No,
    /// From another version of the app.
    Old,
    /// In place, but "Audio enhancements" is off for this output, so Windows does not run it.
    Off,
    Yes,
}
/// Whether this build can install the plug-in.
pub fn available() -> bool {
    !DLL.is_empty()
}

/// Whether this output uses the plug-in. Works without admin rights.
pub fn installed(id: &str) -> Installed {
    let read = |name| Key::open(&format!(r"{RENDER}\{}\FxProperties", guid(id)?), KEY_QUERY_VALUE).ok()?.get(name).ok()?;
    if read(EFFECT).is_none_or(|v| v != text(CLSID)) {
        return Installed::No;
    }
    static SAME: std::sync::Mutex<Option<(std::time::SystemTime, bool)>> = std::sync::Mutex::new(None);
    let dll = folder().join("arctmix_apo.dll");
    let Ok(time) = std::fs::metadata(&dll).and_then(|m| m.modified()) else { return Installed::No };
    let mut same = SAME.lock().unwrap();
    // asked every two seconds: read the file only when it has changed
    if same.is_none_or(|s| s.0 != time) {
        *same = Some((time, !available() || std::fs::read(&dll).is_ok_and(|d| d == DLL)));
    }
    match same.is_some_and(|s| s.1) {
        false => Installed::Old,
        true if read(DISABLED) == Some(number(1)) => Installed::Off,
        true => Installed::Yes,
    }
}

fn audio_service(on: bool) -> Result<()> {
    // Windows' own tool waits for the services and knows what depends on them
    let what = if on { "Start-Service Audiosrv" } else { "Stop-Service AudioEndpointBuilder -Force" };
    let shell = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or(r"C:\Windows".into())).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let run = Command::new(shell).args(["-NoProfile", "-NonInteractive", "-Command", &format!("$ErrorActionPreference='Stop'; {what}")]).status();
    match run {
        Ok(s) if s.success() => Ok(()),
        _ => Err(Error::new(windows::Win32::Foundation::E_FAIL, format!("{what} failed"))),
    }
}
/// Does `f` while no program can play, and brings the sound back whatever happens.
fn silent(f: impl FnOnce() -> Result<()>) -> Result<()> {
    let r = audio_service(false).and_then(|_| f());
    audio_service(true)?;
    r
}
/// The audio engine lets go of the file a moment after its service has stopped.
fn patient(f: impl Fn() -> std::io::Result<()>) -> Result<()> {
    let mut r = f();
    for _ in 0..30 {
        match &r {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => std::thread::sleep(std::time::Duration::from_millis(100)),
            _ => break,
        }
        r = f();
    }
    r.map_err(|e| Error::new(windows::Win32::Foundation::E_FAIL, e.to_string()))
}

/// Creates the file for the shared memory. Windows' audio engine (LS) and whoever is logged in (IU) may read and write it.
fn make_link() -> Result<()> {
    // not emptied: a running app still has it mapped during an update, and Windows would refuse
    patient(|| std::fs::File::options().create(true).truncate(false).write(true).open(path()).map(drop))?;
    View::open()?; // gives it its size
    unsafe {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let who = w!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;0x12019f;;;LS)(A;;0x12019f;;;IU)");
        ConvertStringSecurityDescriptorToSecurityDescriptorW(who, SDDL_REVISION_1, &mut sd, None)?;
        let r = SetFileSecurityW(&HSTRING::from(path().as_path()), DACL_SECURITY_INFORMATION, sd).ok();
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        r
    }
}

/// Runs this exe again with admin rights, for `install` or `remove`, and waits for it. Fails when the user says no.
pub fn elevated(args: &str) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let (exe, args) = (HSTRING::from(std::env::current_exe()?.as_path()), HSTRING::from(args));
        let mut e = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(exe.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            ..Default::default()
        };
        ShellExecuteExW(&mut e)?;
        WaitForSingleObject(e.hProcess, INFINITE);
        let mut code = 1;
        let _ = GetExitCodeProcess(e.hProcess, &mut code);
        let _ = CloseHandle(e.hProcess);
        if code == 0 { Ok(()) } else { Err(Error::new(windows::Win32::Foundation::E_FAIL, "the installer failed")) }
    }
}

pub fn install(id: &str) -> Result<()> {
    let bad = |m: &str| Error::new(windows::Win32::Foundation::E_INVALIDARG, m);
    let guid = guid(id).ok_or_else(|| bad("not an output id"))?;
    if DLL.is_empty() {
        return Err(bad("this build has no plug-in"));
    }
    let out = output(guid)?;
    let r = silent(|| {
        let dll = folder().join("arctmix_apo.dll");
        patient(|| std::fs::create_dir_all(folder()))?;
        patient(|| std::fs::write(&dll, DLL))?;
        make_link()?;
        let k = Key::create(&(class() + r"\InprocServer32"))?;
        k.put("", Some(&text(&dll.to_string_lossy())))?;
        k.put("ThreadingModel", Some(&text("Both")))?;
        let k = Key::create(&effect_entry())?;
        for (name, v) in [("FriendlyName", "Arct*Mix"), ("Copyright", "MIT"), ("APOInterface0", "{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}")] {
            k.put(name, Some(&text(v)))?;
        }
        let one = ["MajorVersion", "MinInputConnections", "MaxInputConnections", "MinOutputConnections", "MaxOutputConnections", "NumAPOInterfaces"];
        for (name, n) in one.map(|n| (n, 1)).into_iter().chain([("MinorVersion", 0), ("Flags", 15), ("MaxInstances", u32::MAX)]) {
            k.put(name, Some(&number(n)))?;
        }
        // a second install must not take our own entry for the original
        if out.get(EFFECT)? != Some(text(CLSID)) {
            let before = Key::create(&format!(r"{BACKUP}\{guid}"))?;
            for name in [EFFECT, MODES, DISABLED] {
                before.put(name, out.get(name)?.as_ref())?;
            }
        }
        out.put(MODES, Some(&list(MODE_DEFAULT)))?;
        out.put(DISABLED, Some(&number(0)))?;
        out.put(EFFECT, Some(&text(CLSID)))
    });
    if r.is_err() {
        let _ = remove();
    }
    r
}

/// Takes the plug-in off every output and puts back what was there before.
pub fn remove() -> Result<()> {
    silent(|| {
        for guid in Key::open(BACKUP, KEY_READ).map(|k| k.children()).unwrap_or_default() {
            let before = Key::open(&format!(r"{BACKUP}\{guid}"), KEY_READ)?;
            // the output may be gone, or have been given another effect since
            if let Ok(out) = output(&guid)
                && out.get(EFFECT)? == Some(text(CLSID))
            {
                for name in [EFFECT, MODES, DISABLED] {
                    out.put(name, before.get(name)?.as_ref())?;
                }
            }
        }
        for path in [&class(), &effect_entry(), r"SOFTWARE\ArctMix"] {
            remove_tree(path)?;
        }
        for file in [folder().join("arctmix_apo.dll"), path()].into_iter().filter(|f| f.exists()) {
            patient(|| std::fs::remove_file(&file))?;
        }
        let _ = std::fs::remove_dir(folder()); // stays if something else is in there
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_an_output_id_names_a_registry_key() {
        let good = "{0.0.0.00000000}.{fa18b265-5e79-4272-b986-1c2ab911c95d}";
        assert_eq!(super::guid(good), Some("{fa18b265-5e79-4272-b986-1c2ab911c95d}"));
        for bad in ["", "x", r"{0.0.0}.{..\..\..\Run-aaaaaaaaaaaaaaaaaaaaaaaaaa}", "{0.0.0}.fa18b265-5e79-4272-b986-1c2ab911c95d"] {
            assert_eq!(super::guid(bad), None, "{bad}");
        }
    }
}
