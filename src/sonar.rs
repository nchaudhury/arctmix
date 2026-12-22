//! Working with the installed Sonar virtual devices. Their driver carries an audio plug-in that keeps
//! playing to the headset by itself, even with SteelSeries GG closed. `Takeover` switches that off.
use crate::audio;
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS};
use windows::Win32::Media::Audio::{eCapture, eRender};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
use windows::core::{HSTRING, Result, w};

/// Endpoint ids this app works with. Channels are in the order Game, Chat, Media, Aux.
#[derive(Clone, PartialEq, Debug)]
pub struct Devices {
    pub channels: [String; 4],
    pub mic_in: Option<String>,
    pub mic_feed: Option<String>,
    pub mic_out: Option<String>,
    pub headphones: String,
}

impl Devices {
    /// None while the headset or the virtual devices are missing.
    pub fn find() -> Result<Option<Self>> {
        let (render, capture) = (audio::devices(eRender)?, audio::devices(eCapture)?);
        let by = |list: &[(String, String)], part: &str| list.iter().find(|d| d.1.contains(part)).map(|d| d.0.clone());
        let ch = |n| by(&render, n);
        Ok((|| {
            Some(Self {
                channels: [ch("Sonar - Gaming")?, ch("Sonar - Chat")?, ch("Sonar - Media")?, ch("Sonar - Aux")?],
                mic_in: by(&capture, "Arctis Nova Pro"),
                mic_feed: ch("Sonar - Microphone"),
                mic_out: by(&capture, "Sonar - Microphone"),
                headphones: ch("Arctis Nova Pro")?,
            })
        })())
    }
}

/// While this lives, the plug-in's own output is off. Needs no admin rights and applies at once.
pub struct Takeover(());
impl Takeover {
    pub fn begin() -> Result<Self> {
        redirect(0)?;
        Ok(Self(()))
    }
}
impl Drop for Takeover {
    fn drop(&mut self) {
        let _ = redirect(1);
    }
}

fn redirect(on: u32) -> Result<()> {
    for (channel, value) in [
        ("Game", w!("kSet_StreamRedirectionState")),
        ("Media", w!("kSet_StreamRedirectionState")),
        ("Aux", w!("kSet_StreamRedirectionState")),
        ("ChatRender", w!("kSet_CaptureStreamRedirectionState")),
    ] {
        let key = HSTRING::from(format!(r"SOFTWARE\SteelSeries ApS\Sonar.APO\{channel}\Settings\GlobalControl\Store"));
        unsafe {
            let mut k = HKEY::default();
            RegOpenKeyExW(HKEY_LOCAL_MACHINE, &key, None, KEY_SET_VALUE | KEY_WOW64_64KEY, &mut k).ok()?;
            let r = RegSetValueExW(k, value, None, REG_DWORD, Some(&on.to_le_bytes()));
            let _ = RegCloseKey(k);
            if r != ERROR_SUCCESS {
                return r.ok();
            }
        }
    }
    Ok(())
}

const GG: [&str; 6] =
    ["steelseriesggez.exe", "steelseriesggclient.exe", "steelseriesgg.exe", "steelseriessonar.exe", "steelseriesengine.exe", "steelseriesprism.exe"];

/// Process ids of SteelSeries GG, supervisor first so it cannot restart the others.
pub fn gg_processes() -> Vec<u32> {
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return vec![] };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = vec![];
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            let name = String::from_utf16_lossy(&e.szExeFile).trim_end_matches('\0').to_lowercase();
            if let Some(i) = GG.iter().position(|g| *g == name) {
                found.push((i, e.th32ProcessID));
            }
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found.sort();
        found.into_iter().map(|p| p.1).collect()
    }
}

/// GG has no clean exit for outside programs and ignores close requests.
pub fn close_gg() {
    for pid in gg_processes() {
        unsafe {
            if let Ok(p) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                let _ = TerminateProcess(p, 0);
                let _ = CloseHandle(p);
            }
        }
    }
}
