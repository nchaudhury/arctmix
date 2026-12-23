//! Puts the audio plug-in into Windows and takes it out again. Needs admin rights, so it runs as its own short
//! process: `arctmix --plugin-install <output id>`, `--plugin-remove`, `--mic-on <microphone id>` and `--mic-off`. No Windows protection is changed.
use crate::link::{View, folder, path};
use std::path::PathBuf;
use std::process::Command;
use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SetFileSecurityW};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::core::{Error, HSTRING, PCWSTR, PWSTR, Result, w};

/// Raise this with every change to what the plug-in does (apo/, link.rs or dsp.rs), or nobody gets the change: users are
/// asked to update theirs only when this differs. A rebuild alone gives other bytes, which must not switch off the EQ.
const VERSION: u32 = 1;
/// The oldest plug-in that does all this app asks of it, the microphone aside: switching that on brings the current one.
const OLDEST: u32 = 0;
/// Empty in a build made without the plug-in.
static DLL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/plugin.dll"));
const CLSID: &str = "{6F1D2C0A-5B1E-4A7E-9C55-2F1F8A7D3E01}";
/// The same plug-in for the microphone. Its own id lets it know what it works on.
const CLSID_MIC: &str = "{6F1D2C0A-5B1E-4A7E-9C55-2F1F8A7D3E02}";
const RENDER: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render";
const CAPTURE: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture";
/// What the outputs had before, one key per output.
const BACKUP: &str = r"SOFTWARE\ArctMix\Before";
/// Not below the key above: version 0.5.0 deletes that one whole and knows nothing of microphones.
const BACKUP_MIC: &str = r"SOFTWARE\ArctMixMic";
/// The effect that gets each program's sound, and the kinds of sound it is for.
const EFFECT: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},5";
const MODES: &str = "{d3993a3f-99c2-4402-b5ec-a92a0367664b},5";
/// The effect after or before that, once for all programs. Windows' own voice effects work there.
const SHARED_EFFECT: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},6";
const SHARED_MODES: &str = "{d3993a3f-99c2-4402-b5ec-a92a0367664b},6";
const MODE_CALLS: &str = "{98951333-B9CD-48B1-A0A3-FF40682D73F7}";
const MODE_DEFAULT: &str = "{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}";

/// Windows' "Audio enhancements" switch for the output: 1 is off, and then no plug-in runs there.
const DISABLED: &str = "{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5";

/// Next to a microphone's saved values: the voice effect we copied to it.
const VOICE: &str = "voice";
/// The values the installer changes on an output, and on a microphone.
const OURS: [&str; 3] = [EFFECT, MODES, DISABLED];
const OURS_MIC: [&str; 5] = [EFFECT, MODES, DISABLED, SHARED_EFFECT, SHARED_MODES];

fn class(id: &str) -> String {
    format!(r"SOFTWARE\Classes\CLSID\{id}")
}
fn effect_entry(id: &str) -> String {
    format!(r"SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\{id}")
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
    /// The text of the first value that starts with `start`.
    fn find(&self, start: &str) -> Option<String> {
        for i in 0.. {
            let (mut name, mut n, mut buf, mut len) = ([0u16; 256], 256, vec![0u8; 4096], 4096);
            let r = unsafe { RegEnumValueW(self.0, i, Some(PWSTR(name.as_mut_ptr())), &mut n, None, None, Some(buf.as_mut_ptr()), Some(&mut len)) };
            match r {
                ERROR_SUCCESS => {
                    let s = read_text(&buf[..len as usize]);
                    if s.starts_with(start) {
                        return Some(s);
                    }
                }
                ERROR_MORE_DATA => {}
                _ => break,
            }
        }
        None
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
fn read_text(bytes: &[u8]) -> String {
    let wide: Vec<u16> = bytes.as_chunks().0.iter().map(|b| u16::from_le_bytes(*b)).take_while(|c| *c != 0).collect();
    String::from_utf16_lossy(&wide)
}
fn text(s: &str) -> Value {
    (REG_SZ, s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect())
}
fn list(all: &[&str]) -> Value {
    let end = |s: &&str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
    (REG_MULTI_SZ, all.iter().flat_map(end).chain([0]).flat_map(u16::to_le_bytes).collect())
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
/// The settings key of an output or microphone. Its access rules allow no more than reading and writing values.
fn device(root: &str, guid: &str) -> Result<Key> {
    Key::open(&format!(r"{root}\{guid}\FxProperties"), KEY_QUERY_VALUE | KEY_SET_VALUE)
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
    if !folder().join("arctmix_apo.dll").exists() {
        return Installed::No;
    }
    let version = Key::open(&effect_entry(CLSID), KEY_QUERY_VALUE).and_then(|k| k.get("MinorVersion")).ok().flatten();
    if available() && !(OLDEST..=VERSION).any(|v| version == Some(number(v))) {
        Installed::Old
    } else if read(DISABLED) == Some(number(1)) {
        Installed::Off
    } else {
        Installed::Yes
    }
}

/// Whether the equalizer is in this microphone. Works without admin rights.
pub fn mic_on(id: &str) -> bool {
    let read = |name| Key::open(&format!(r"{CAPTURE}\{}\FxProperties", guid(id)?), KEY_QUERY_VALUE).ok()?.get(name).ok()?;
    read(EFFECT) == Some(text(CLSID_MIC)) && read(DISABLED) != Some(number(1))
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

fn bad(m: &str) -> Error {
    Error::new(windows::Win32::Foundation::E_INVALIDARG, m)
}
/// Puts the plug-in's file in place and makes it known to Windows under `id`.
fn put_plugin(id: &str) -> Result<()> {
    let (dll, new) = (folder().join("arctmix_apo.dll"), folder().join("arctmix_apo.new"));
    patient(|| std::fs::create_dir_all(folder()))?;
    // the headset's sound depends on this file too: a full disk must not leave half of it
    patient(|| std::fs::write(&new, DLL))?;
    patient(|| std::fs::rename(&new, &dll))?;
    make_link()?;
    let k = Key::create(&(class(id) + r"\InprocServer32"))?;
    k.put("", Some(&text(&dll.to_string_lossy())))?;
    k.put("ThreadingModel", Some(&text("Both")))?;
    let k = Key::create(&effect_entry(id))?;
    for (name, v) in [("FriendlyName", "Arct*Mix"), ("Copyright", "MIT"), ("APOInterface0", "{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}")] {
        k.put(name, Some(&text(v)))?;
    }
    let one = ["MajorVersion", "MinInputConnections", "MaxInputConnections", "MinOutputConnections", "MaxOutputConnections", "NumAPOInterfaces"];
    for (name, n) in one.map(|n| (n, 1)).into_iter().chain([("MinorVersion", VERSION), ("Flags", 15), ("MaxInstances", u32::MAX)]) {
        k.put(name, Some(&number(n)))?;
    }
    Ok(())
}
/// Saves what a device has now, unless that is our own entry from an earlier install. Our entry has to be the first
/// change after this and the last one `restore` takes back: it marks a device whose saved values still count.
fn save(to: &str, guid: &str, dev: &Key, id: &str, names: &[&str]) -> Result<()> {
    if dev.get(EFFECT)? != Some(text(id)) {
        let before = Key::create(&format!(r"{to}\{guid}"))?;
        // something else took our place, but the voice effects next to it are still our copy, not the original
        let copied = has_our_voice(&before, dev)?;
        for name in names.iter().filter(|n| !copied || ![SHARED_EFFECT, SHARED_MODES].contains(n)) {
            before.put(name, dev.get(name)?.as_ref())?;
        }
    }
    Ok(())
}
/// Whether the device's voice effects are the ones we put there, which `before` notes.
fn has_our_voice(before: &Key, dev: &Key) -> Result<bool> {
    let ours = before.get(VOICE)?;
    Ok(ours.is_some() && ours == dev.get(SHARED_EFFECT)?)
}
/// Gives every device its saved values back.
fn restore(from: &str, root: &str, id: &str, names: &[&str]) -> Result<()> {
    for guid in Key::open(from, KEY_READ).map(|k| k.children()).unwrap_or_default() {
        let before = Key::open(&format!(r"{from}\{guid}"), KEY_READ)?;
        // the device may be gone, or have been given another effect since
        let Ok(dev) = device(root, &guid) else { continue };
        let ours = dev.get(EFFECT)? == Some(text(id));
        let voice = has_our_voice(&before, &dev)?;
        for name in names.iter().rev().filter(|n| if [SHARED_EFFECT, SHARED_MODES].contains(n) { ours || voice } else { ours }) {
            dev.put(name, before.get(name)?.as_ref())?;
        }
    }
    Ok(())
}

pub fn install(id: &str) -> Result<()> {
    let guid = guid(id).ok_or_else(|| bad("not an output id"))?;
    if DLL.is_empty() {
        return Err(bad("this build has no plug-in"));
    }
    let out = device(RENDER, guid)?;
    let r = silent(|| {
        put_plugin(CLSID)?;
        save(BACKUP, guid, &out, CLSID, &OURS)?;
        out.put(EFFECT, Some(&text(CLSID)))?;
        out.put(MODES, Some(&list(&[MODE_DEFAULT])))?;
        out.put(DISABLED, Some(&number(0)))
    });
    if r.is_err() {
        let _ = remove();
    }
    r
}

/// Takes the plug-in off every output and microphone and puts back what was there before.
pub fn remove() -> Result<()> {
    silent(|| {
        restore(BACKUP, RENDER, CLSID, &OURS)?;
        restore(BACKUP_MIC, CAPTURE, CLSID_MIC, &OURS_MIC)?;
        for path in [&class(CLSID), &effect_entry(CLSID), &class(CLSID_MIC), &effect_entry(CLSID_MIC), r"SOFTWARE\ArctMix", BACKUP_MIC] {
            remove_tree(path)?;
        }
        for file in [folder().join("arctmix_apo.dll"), folder().join("arctmix_apo.new"), path()].into_iter().filter(|f| f.exists()) {
            patient(|| std::fs::remove_file(&file))?;
        }
        let _ = std::fs::remove_dir(folder()); // stays if something else is in there
        Ok(())
    })
}

/// Windows' own voice effects for a microphone, such as noise removal: the effect and the kinds of sound it is for.
/// Windows adds them only to a microphone without effects, so next to ours they need an entry too.
fn voice_effects(mic: &Key) -> Result<Option<(Value, Value)>> {
    // someone who switched the effects off, or a maker's effect that is there already, stays as it is
    if mic.get(DISABLED)? == Some(number(1)) || mic.get(SHARED_EFFECT)?.is_some() {
        return Ok(None);
    }
    let Some(pack) = mic.find(r"SWD\DRIVERENUM\") else { return Ok(None) };
    let driver = Key::open(&format!(r"SYSTEM\CurrentControlSet\Enum\{pack}"), KEY_QUERY_VALUE)?.get("Driver")?;
    let driver = driver.map(|v| read_text(&v.1)).ok_or_else(|| bad("the voice effects have no driver"))?;
    let root = format!(r"SYSTEM\CurrentControlSet\Control\Class\{driver}\EffectPackRegistration");
    for entry in Key::open(&root, KEY_READ)?.children() {
        let fx = Key::open(&format!(r"{root}\{entry}\FxProperties"), KEY_QUERY_VALUE)?;
        if let (Some(effect), Some(modes), None) = (fx.get(SHARED_EFFECT)?, fx.get(SHARED_MODES)?, fx.get(EFFECT)?) {
            return Ok(Some((effect, modes)));
        }
    }
    // better no equalizer than a microphone that lost its noise removal
    Err(bad("the voice effects are of an unknown kind"))
}

/// Puts the equalizer into a microphone, after Windows' own voice effects.
pub fn mic_install(id: &str) -> Result<()> {
    let guid = guid(id).ok_or_else(|| bad("not a microphone id"))?;
    if DLL.is_empty() {
        return Err(bad("this build has no plug-in"));
    }
    let mic = device(CAPTURE, guid)?;
    // before the sound stops: an unknown kind of voice effect ends this without any change
    let voice = voice_effects(&mic)?;
    let r = silent(|| {
        put_plugin(CLSID_MIC)?;
        // the file is new for the headset's output as well
        Key::create(&effect_entry(CLSID))?.put("MinorVersion", Some(&number(VERSION)))?;
        save(BACKUP_MIC, guid, &mic, CLSID_MIC, &OURS_MIC)?;
        mic.put(EFFECT, Some(&text(CLSID_MIC)))?;
        if let Some((effect, modes)) = &voice {
            Key::create(&format!(r"{BACKUP_MIC}\{guid}"))?.put(VOICE, Some(effect))?;
            mic.put(SHARED_MODES, Some(modes))?;
            mic.put(SHARED_EFFECT, Some(effect))?;
        }
        mic.put(MODES, Some(&list(&[MODE_DEFAULT, MODE_CALLS])))?;
        if mic.get(DISABLED)?.is_some() {
            mic.put(DISABLED, Some(&number(0)))?;
        }
        Ok(())
    });
    if r.is_err() {
        let _ = mic_remove();
    }
    r
}

pub fn mic_remove() -> Result<()> {
    silent(|| {
        restore(BACKUP_MIC, CAPTURE, CLSID_MIC, &OURS_MIC)?;
        for path in [&class(CLSID_MIC), &effect_entry(CLSID_MIC), BACKUP_MIC] {
            remove_tree(path)?;
        }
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

    #[test]
    fn a_list_ends_each_entry_and_itself() {
        assert_eq!(super::list(&["a", "b"]).1, [97, 0, 0, 0, 98, 0, 0, 0, 0, 0]);
        assert_eq!(super::read_text(&super::text("x\u{e9}").1), "x\u{e9}");
    }

    /// `cargo test live_voice -- --ignored --nocapture`
    #[test]
    #[ignore = "reads this PC's microphones"]
    fn live_voice_effects_are_found() {
        use super::*;
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).unwrap() };
        let all = crate::route::devices(windows::Win32::Media::Audio::eCapture).unwrap();
        let mic = all.iter().find(|d| d.headset).unwrap();
        let k = Key::open(&format!(r"{CAPTURE}\{}\FxProperties", guid(&mic.id).unwrap()), KEY_QUERY_VALUE).unwrap();
        println!("on: {}, {:?}", mic_on(&mic.id), voice_effects(&k).unwrap().map(|v| read_text(&v.0.1)));
    }
}
