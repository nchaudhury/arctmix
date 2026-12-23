#![windows_subsystem = "windows"]
// a misspelt or unimported message constant in a `match` would silently catch everything
#![deny(unreachable_patterns, non_snake_case, unused_variables)]
// the filters use Q 0.707, not the square root of one half
#![allow(clippy::approx_constant)]
mod app;
mod config;
#[allow(dead_code)] // half of it is for the plug-in
mod dsp;
mod hid;
#[allow(dead_code)] // half of it is for the plug-in
mod link;
mod plugin;
mod preset;
mod route;
mod setup;
mod spectrum;
mod tray;
mod ui;
mod update;

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use ui::{After, Page, Ui};
use windows::Win32::{
    Devices::HumanInterfaceDevice::GUID_DEVINTERFACE_HID,
    Foundation::*,
    Graphics::{Dwm::*, Gdi::*},
    Media::Audio::eRender,
    System::{Com::*, DataExchange::*, LibraryLoader::GetModuleHandleW, Memory::*, Power::*, Threading::*},
    UI::{Controls::Dialogs::*, HiDpi::*, Input::KeyboardAndMouse::*, Shell::ShellExecuteW, WindowsAndMessaging::*},
};
use windows::core::{HSTRING, Result, w};

const WM_TRAY: u32 = WM_APP;
const WM_HEADSET: u32 = WM_APP + 1;
const WM_OPEN: u32 = WM_APP + 2;
const WM_SOUND: u32 = WM_APP + 3;
const WM_PLUGIN: u32 = WM_APP + 4;
const WM_UPDATE: u32 = WM_APP + 5;
const WM_MOUSELEAVE: u32 = 0x02a3; // lives in a module we need nothing else from
const TICK: usize = 1;
const METERS: usize = 2;
const SETTLE: usize = 3;
const DEVICES: usize = 4;
static SECOND_CLICK: AtomicBool = AtomicBool::new(false);
const TITLE: windows::core::PCWSTR = w!("Arct*Mix");

thread_local!(static UI: RefCell<Option<Ui>> = const { RefCell::new(None) });
static HEAD: Mutex<Option<hid::State>> = Mutex::new(None);
static UPDATE: Mutex<Option<update::State>> = Mutex::new(None);
/// Start the exe again once this one has let go of everything.
static RESTART: AtomicBool = AtomicBool::new(false);
static WINDOW: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// None when called re-entrantly, for example from a menu's own message loop while drawing.
fn with<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    UI.with(|u| u.try_borrow_mut().ok()?.as_mut().map(f))
}
fn repaint(hwnd: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}
/// Catches the volume keys while they would do nothing: hotkey 0 is down, 1 mute, 2 up.
/// Runs on every tick: a key that another program holds is tried again until it is free.
fn volume_keys(hwnd: HWND) {
    thread_local!(static CAUGHT: std::cell::Cell<[bool; 3]> = const { std::cell::Cell::new([false; 3]) });
    let Some(want) = with(|u| u.app.wants_keys()) else { return };
    let mut caught = CAUGHT.get();
    for (id, key) in [VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP].into_iter().enumerate() {
        unsafe {
            if want && !caught[id] {
                caught[id] = RegisterHotKey(Some(hwnd), id as i32, HOT_KEY_MODIFIERS(0), key.0 as u32).is_ok();
            } else if !want && caught[id] {
                let _ = UnregisterHotKey(Some(hwnd), id as i32);
                caught[id] = false;
            }
        }
    }
    CAUGHT.set(caught);
}
fn look_for_update(hwnd: HWND) {
    if with(|u| u.app.update_due()) != Some(true) {
        return;
    }
    let window = hwnd.0 as usize;
    std::thread::spawn(move || {
        let state = std::env::current_exe().map_or(update::State::Failed, |exe| update::run(&exe, env!("CARGO_PKG_VERSION")));
        *UPDATE.lock().unwrap() = Some(state);
        unsafe { PostMessageW(Some(HWND(window as _)), WM_UPDATE, WPARAM(0), LPARAM(0)) }
    });
}
fn visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() }
}

fn open(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, if IsIconic(hwnd).as_bool() { SW_RESTORE } else { SW_SHOW });
        let _ = SetForegroundWindow(hwnd);
        SetTimer(Some(hwnd), METERS, 50, None);
        with(|u| u.app.tick());
        repaint(hwnd);
    }
}

/// Opens at the mouse, unless a place is given.
fn menu(hwnd: HWND, items: &[(usize, &str, bool)], place: Option<POINT>) -> usize {
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return 0 };
        for (id, text, checked) in items {
            let _ = if text.is_empty() {
                AppendMenuW(m, MF_SEPARATOR, 0, None)
            } else {
                // a single & would be swallowed as the mark for a shortcut letter
                AppendMenuW(m, if *checked { MF_CHECKED } else { MF_STRING }, *id, &HSTRING::from(text.replace('&', "&&")))
            };
        }
        let p = place.unwrap_or_else(|| {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            p
        });
        let _ = SetForegroundWindow(hwnd); // otherwise the menu stays open after a click elsewhere
        let r = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, hwnd, None);
        let _ = DestroyMenu(m);
        r.0 as usize
    }
}

fn after(hwnd: HWND, a: After) {
    // opened from the keyboard, a menu belongs under its control, not wherever the mouse was left
    let place = with(|u| u.focused()).flatten().map(|r| unsafe {
        let s = GetDpiForWindow(hwnd) as f32 / 96.0;
        let mut p = POINT { x: (r.left * s) as i32, y: (r.bottom * s) as i32 };
        let _ = ClientToScreen(hwnd, &mut p);
        p
    });
    let numbered = |names: &[String], checked: Option<usize>| {
        let items: Vec<(usize, &str, bool)> = names.iter().enumerate().map(|(i, n)| (i + 1, n.as_str(), Some(i) == checked)).collect();
        menu(hwnd, &items, place).checked_sub(1)
    };
    let choose_channel = |name: String, at: usize| {
        if let Some(c) = numbered(&config::NAMES.map(String::from), Some(at)) {
            with(|u| u.send_app(&name, c));
        }
    };
    match a {
        After::Nothing => {}
        After::AppMenu(i) => {
            if let Some(Some(a)) = with(|u| u.app.apps.get(i).cloned()) {
                choose_channel(a.name, a.channel);
            }
        }
        After::MoreMenu(c) => {
            let Some(names) = with(|u| u.app.apps.iter().filter(|a| a.channel == c).skip(2).map(|a| a.name.clone()).collect::<Vec<_>>()) else { return };
            if let Some(i) = numbered(&names, None) {
                choose_channel(names[i].clone(), c);
            }
        }
        After::Restart => {
            RESTART.store(true, Relaxed);
            let _ = unsafe { DestroyWindow(hwnd) };
            return;
        }
        After::Presets => preset_menu(hwnd, place),
        After::Plugin | After::MicEq => {
            let mic = matches!(a, After::MicEq);
            let args = with(|u| {
                let args = match (mic, u.app.plugin) {
                    (true, _) if u.app.mic_eq => "--mic-off".into(),
                    (true, _) => format!("--mic-on {}", u.app.mic_id()?),
                    (_, setup::Installed::Yes) => "--plugin-remove".into(),
                    _ => format!("--plugin-install {}", u.app.headset_id()?),
                };
                (!std::mem::replace(&mut u.app.installing, true)).then_some(args)
            });
            if let Some(Some(args)) = args {
                let window = hwnd.0 as usize;
                // the question for admin rights may stay open for long
                std::thread::spawn(move || {
                    // saying no to the question is not a failure
                    let failed = setup::elevated(&args).is_err_and(|e| e.code() != ERROR_CANCELLED.to_hresult());
                    unsafe { PostMessageW(Some(HWND(window as _)), WM_PLUGIN, WPARAM(failed as usize), LPARAM(mic as isize)) }
                });
            }
        }
    }
    repaint(hwnd);
}

// ---- the equalizer as text ----

const CF_UNICODETEXT: u32 = 13;

fn copy_eq(hwnd: HWND) {
    let Some(text) = with(|u| preset::text(u.eq())) else { return };
    // Windows' own programs expect these line ends
    let wide: Vec<u16> = text.replace('\n', "\r\n").encode_utf16().chain([0]).collect();
    let done = unsafe {
        OpenClipboard(Some(hwnd)).is_ok() && {
            let put = || -> Result<()> {
                EmptyClipboard()?;
                let m = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2)?;
                let p = GlobalLock(m);
                if p.is_null() {
                    return Err(windows::core::Error::from_thread());
                }
                std::ptr::copy_nonoverlapping(wide.as_ptr(), p.cast(), wide.len());
                let _ = GlobalUnlock(m);
                SetClipboardData(CF_UNICODETEXT, Some(HANDLE(m.0)))?; // from here on it is Windows' memory
                Ok(())
            };
            let r = put();
            let _ = CloseClipboard();
            r.is_ok()
        }
    };
    with(|u| u.tell(if done { "EQ copied as text. Paste it on another channel, or share it" } else { "The clipboard is in use by another program" }));
}
fn paste_eq(hwnd: HWND) {
    let text = unsafe {
        OpenClipboard(Some(hwnd)).ok().and_then(|_| {
            let read = || {
                let m = HGLOBAL(GetClipboardData(CF_UNICODETEXT).ok()?.0);
                let p = GlobalLock(m) as *const u16;
                // an EQ takes under 1 KB, so a long text need not be read to its end
                let s = (!p.is_null()).then(|| std::slice::from_raw_parts(p, (GlobalSize(m) / 2).min(50_000)));
                let s = s.map(|s| String::from_utf16_lossy(s.split(|c| *c == 0).next().unwrap_or_default()));
                let _ = GlobalUnlock(m);
                s
            };
            let s = read();
            let _ = CloseClipboard();
            s
        })
    };
    with(|u| u.load(&text.unwrap_or_default()));
}
fn save_eq(hwnd: HWND) {
    let dir = preset::folder();
    let _ = std::fs::create_dir_all(&dir);
    let (dir, mut name) = (HSTRING::from(dir.as_os_str()), [0u16; 1024]);
    let mut d = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: w!("EQ preset\0*.txt\0"),
        lpstrFile: windows::core::PWSTR(name.as_mut_ptr()),
        nMaxFile: name.len() as u32,
        lpstrInitialDir: windows::core::PCWSTR(dir.as_ptr()),
        lpstrTitle: w!("Save the EQ as a preset"),
        lpstrDefExt: w!("txt"),
        Flags: OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR | OFN_HIDEREADONLY | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    if !unsafe { GetSaveFileNameW(&mut d) }.as_bool() {
        return;
    }
    let path = String::from_utf16_lossy(name.split(|c| *c == 0).next().unwrap_or_default());
    with(|u| {
        let done = std::fs::write(&path, preset::text(u.eq())).is_ok();
        u.tell(if done { "Preset saved" } else { "The preset could not be saved there" })
    });
}
fn preset_menu(hwnd: HWND, place: Option<POINT>) {
    const MINE: usize = 100;
    let Some(now) = with(|u| preset::text(u.eq())) else { return };
    let current = |t: &str| preset::parse(t).is_ok_and(|e| preset::text(&e) == now);
    let mine: Vec<(String, Option<String>)> = preset::list().into_iter().map(|(name, path)| (name, preset::read(&path))).collect();
    let mut items: Vec<(usize, &str, bool)> =
        mine.iter().enumerate().map(|(i, (name, t))| (MINE + i, name.as_str(), t.as_deref().is_some_and(current))).collect();
    if !items.is_empty() {
        items.push((0, "", false));
    }
    // those are for headphones
    let built_in = if with(|u| u.channel) == Some(config::MIC) { &[][..] } else { &preset::BUILT_IN[..] };
    items.extend(built_in.iter().enumerate().map(|(i, (name, t))| (10 + i, *name, current(t))));
    if items.last().is_some_and(|i| i.0 != 0) {
        items.push((0, "", false));
    }
    items.extend([(1, "Save as\u{2026}", false), (2, "Open presets folder", false), (0, "", false)]);
    items.extend([(3, "Copy EQ as text\tCtrl+C", false), (4, "Paste EQ text\tCtrl+V", false)]);
    // the button next to the menu does the same when held, which the keyboard cannot
    if let Some(own) = with(|u| u.app.cfg.tuned.get(u.channel).map(|t| t.is_some())).flatten() {
        items.extend([(0, "", false), (5, "Save as default tuning", false)]);
        if own {
            items.push((6, "Reset default tuning", false));
        }
    }
    match menu(hwnd, &items, place) {
        0 => {}
        1 => save_eq(hwnd),
        2 => {
            let dir = preset::folder();
            let _ = std::fs::create_dir_all(&dir);
            unsafe { ShellExecuteW(Some(hwnd), w!("open"), &HSTRING::from(dir.as_os_str()), None, None, SW_SHOWNORMAL) };
        }
        3 => copy_eq(hwnd),
        4 => paste_eq(hwnd),
        n @ 5..=6 => {
            with(|u| u.set_default(n == 5));
        }
        n @ MINE.. => {
            with(|u| match &mine[n - MINE].1 {
                Some(t) => u.load(t),
                None => u.tell("That preset could not be read"),
            });
        }
        n => {
            with(|u| u.load(preset::BUILT_IN[n - 10].1));
        }
    }
}

fn tray_menu(hwnd: HWND) {
    let Some((anc, present, lock)) = with(|u| (u.app.head.anc as usize, u.app.head.present && !u.app.rival, u.app.cfg.lock_volume)) else { return };
    let mut items = vec![(1, "Open", false), (0, "", false)];
    if present {
        items.extend([(10, "Noise cancelling off", anc == 0), (11, "Transparency", anc == 1), (12, "Noise cancelling on", anc == 2), (0, "", false)]);
    }
    items.extend([(2, "Lock volume at 100%", lock), (0, "", false), (3, "Quit", false)]);
    match menu(hwnd, &items, None) {
        1 => open(hwnd),
        2 => {
            with(|u| u.outside(|a| a.toggle_lock()));
            repaint(hwnd)
        }
        3 => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        n @ 10..=12 => {
            with(|u| {
                if let Some(h) = &u.app.headset {
                    h.set(hid::Set::Anc(n as u8 - 10));
                }
            });
        }
        _ => {}
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let k = 96.0 / GetDpiForWindow(hwnd).max(96) as f32;
        let (px, py) = ((lp.0 as i16) as f32 * k, ((lp.0 >> 16) as i16) as f32 * k);
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                with(|u| u.paint(hwnd));
                let _ = EndPaint(hwnd, &ps);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_LBUTTONDOWN => {
                SetCapture(hwnd);
                if let Some(a) = with(|u| u.down(px, py)) {
                    after(hwnd, a);
                }
            }
            WM_LBUTTONDBLCLK => {
                SetCapture(hwnd);
                with(|u| u.reset_at(px, py));
                repaint(hwnd);
            }
            WM_LBUTTONUP => {
                let a = with(|u| u.up(px, py));
                let _ = ReleaseCapture();
                if let Some(a) = a {
                    after(hwnd, a);
                }
            }
            WM_MOUSEMOVE => {
                let _ =
                    TrackMouseEvent(&mut TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 });
                if with(|u| u.moved(px, py)) == Some(true) {
                    repaint(hwnd);
                }
            }
            WM_CAPTURECHANGED => {
                with(|u| u.cancel());
                repaint(hwnd);
            }
            WM_MOUSELEAVE => {
                with(|u| u.leave());
                repaint(hwnd);
            }
            WM_MOUSEWHEEL => {
                let mut p = POINT { x: (lp.0 as i16) as i32, y: ((lp.0 >> 16) as i16) as i32 };
                let _ = ScreenToClient(hwnd, &mut p);
                with(|u| u.wheel(p.x as f32 * k, p.y as f32 * k, ((wp.0 >> 16) as i16) as f32 / 120.0));
                repaint(hwnd);
            }
            WM_KEYDOWN => {
                let down = |key: VIRTUAL_KEY| GetKeyState(key.0 as i32) < 0;
                let key = VIRTUAL_KEY(wp.0 as u16);
                if down(VK_CONTROL) && !down(VK_MENU) && (key == VK_Z || key == VK_Y) {
                    with(|u| u.undo(key == VK_Y));
                    repaint(hwnd);
                } else if down(VK_CONTROL) && !down(VK_MENU) && (key == VK_C || key == VK_V) {
                    // the microphone's equalizer is not on screen while it is off
                    if with(|u| u.page == Page::Equalizer && (u.channel != config::MIC || u.app.mic_eq)) == Some(true) {
                        if key == VK_C {
                            copy_eq(hwnd)
                        } else {
                            paste_eq(hwnd)
                        }
                        repaint(hwnd);
                    }
                } else if let Some(a) = with(|u| u.key(key.0, down(VK_SHIFT))) {
                    after(hwnd, a);
                }
            }
            WM_CHAR => {
                if let Some(c) = char::from_u32(wp.0 as u32) {
                    with(|u| u.typed(c));
                    repaint(hwnd);
                }
            }
            WM_KILLFOCUS => {
                with(|u| u.finish());
                repaint(hwnd);
            }
            WM_TIMER if wp.0 == TICK => {
                let show = visible(hwnd);
                if with(|u| u.app.tick() | u.revealed() | u.expired()) == Some(true) && show {
                    repaint(hwnd);
                }
                volume_keys(hwnd);
                look_for_update(hwnd);
            }
            WM_TIMER if wp.0 == METERS => {
                // the spectrum needs more pictures to look smooth than the meters do
                SetTimer(Some(hwnd), METERS, if with(|u| u.page) == Some(Page::Equalizer) { 30 } else { 50 }, None);
                if with(|u| {
                    let old = (u.app.peaks, u.app.mic_peak);
                    u.app.read_peaks();
                    let shown = visible(hwnd);
                    u.app.read_mic(u.page == Page::Mixer && shown);
                    let moved = u.app.read_spectrum(u.page == Page::Equalizer && shown, u.channel);
                    let holding = u.holding();
                    match u.page {
                        Page::Mixer => old != (u.app.peaks, u.app.mic_peak),
                        Page::Equalizer => moved || holding,
                        _ => false,
                    }
                }) == Some(true)
                {
                    repaint(hwnd);
                }
            }
            // devices need a moment after a change; restart once things are quiet
            WM_TIMER if wp.0 == SETTLE => {
                let _ = KillTimer(Some(hwnd), SETTLE);
                with(|u| u.app.reset());
            }
            WM_TIMER if wp.0 == DEVICES => {
                let _ = KillTimer(Some(hwnd), DEVICES);
                with(|u| u.app.devices_changed(route::devices(eRender).unwrap_or_default()));
            }
            WM_POWERBROADCAST => {
                if wp.0 as u32 == PBT_APMRESUMEAUTOMATIC {
                    SetTimer(Some(hwnd), SETTLE, 1500, None);
                }
                return LRESULT(1);
            }
            WM_DEVICECHANGE => {
                if wp.0 as u32 == DBT_DEVICEARRIVAL || wp.0 as u32 == DBT_DEVICEREMOVECOMPLETE {
                    SetTimer(Some(hwnd), DEVICES, 1500, None);
                }
                return LRESULT(1);
            }
            WM_SOUND => {
                if with(|u| u.app.sync()) == Some(true) && visible(hwnd) {
                    repaint(hwnd);
                }
                volume_keys(hwnd);
            }
            WM_PLUGIN => {
                with(|u| u.app.plugin_changed(wp.0 != 0, lp.0 != 0));
                volume_keys(hwnd);
                repaint(hwnd);
            }
            WM_UPDATE => {
                if let Some(s) = UPDATE.lock().unwrap().take() {
                    with(|u| u.app.updated(s));
                }
                repaint(hwnd);
            }
            WM_HOTKEY => {
                with(|u| u.outside(|a| a.volume_key(wp.0 as i32 - 1)));
                if visible(hwnd) {
                    repaint(hwnd);
                }
            }
            WM_HEADSET => {
                if let Some(s) = HEAD.lock().unwrap().take() {
                    with(|u| u.outside(|a| a.head_changed(s)));
                    tray::update(hwnd, &s, false);
                }
                if visible(hwnd) {
                    repaint(hwnd);
                }
            }
            WM_TRAY => match lp.0 as u32 & 0xffff {
                WM_CONTEXTMENU => tray_menu(hwnd),
                // the second click of a double click must not undo the first
                WM_LBUTTONDBLCLK => SECOND_CLICK.store(true, Relaxed),
                WM_LBUTTONUP if SECOND_CLICK.swap(false, Relaxed) => {}
                WM_LBUTTONUP if visible(hwnd) => {
                    SendMessageW(hwnd, WM_CLOSE, None, None);
                }
                // 0x401 is the keyboard. It only opens, because Windows reports Enter twice
                WM_LBUTTONUP | 0x401 => open(hwnd),
                _ => {}
            },
            WM_OPEN => open(hwnd),
            WM_DPICHANGED => {
                let r = *(lp.0 as *const RECT);
                with(|u| u.drop_gfx());
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                refresh_tray(hwnd, false);
            }
            WM_SETTINGCHANGE => refresh_tray(hwnd, false),
            // the window hides; sound and tray keep going. Dropping the drawing surface returns its memory
            WM_CLOSE => {
                let _ = ShowWindow(hwnd, SW_HIDE);
                let _ = KillTimer(Some(hwnd), METERS);
                with(|u| {
                    u.app.read_mic(false);
                    u.app.read_spectrum(false, u.channel);
                    u.drop_gfx()
                });
            }
            WM_QUERYENDSESSION => return LRESULT(1),
            WM_ENDSESSION => {
                if wp.0 != 0 {
                    UI.with(|u| u.try_borrow_mut().ok().and_then(|mut u| u.take()));
                }
            }
            WM_DESTROY => {
                tray::remove(hwnd);
                let ui = UI.with(|u| u.try_borrow_mut().ok().and_then(|mut u| u.take()));
                drop(ui);
                PostQuitMessage(0);
            }
            m if m == tray::taskbar_created() => refresh_tray(hwnd, true),
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}

fn refresh_tray(hwnd: HWND, add: bool) {
    if let Some(s) = with(|u| u.app.head) {
        tray::update(hwnd, &s, add);
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--plugin-install", output] => return setup::install(output),
        ["--plugin-remove"] => return setup::remove(),
        ["--mic-on", mic] => return setup::mic_install(mic),
        ["--mic-off"] => return setup::mic_remove(),
        _ => {}
    }
    unsafe {
        let one = CreateMutexW(None, false, w!(r"Local\arctmix-app"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(h) = FindWindowW(w!("arctmix"), None) {
                let _ = PostMessageW(Some(h), WM_OPEN, WPARAM(0), LPARAM(0));
            }
            return Ok(());
        }
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)?;
        let inst = GetModuleHandleW(None)?.into();
        let icon = tray::app_icon(64);
        RegisterClassW(&WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(proc),
            hInstance: inst,
            lpszClassName: w!("arctmix"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: icon,
            ..Default::default()
        });
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let dpi = GetDpiForSystem();
        let px = |v: f32| (v * dpi as f32 / 96.0).round() as i32;
        let mut r = RECT { left: 0, top: 0, right: px(ui::SIZE.0), bottom: px(ui::SIZE.1) };
        AdjustWindowRectExForDpi(&mut r, style, false, Default::default(), dpi)?;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let mut area = RECT::default();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, Some((&raw mut area).cast()), Default::default())?;
        let hwnd = CreateWindowExW(
            Default::default(),
            w!("arctmix"),
            TITLE,
            style,
            (area.left + area.right - w) / 2,
            (area.top + area.bottom - h) / 2,
            w,
            h,
            None,
            None,
            Some(inst),
            None,
        )?;
        let (dark, caption) = (1i32, 0x00151414u32); // title bar in the window's own colour (BGR)
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&raw const dark).cast(), 4);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, (&raw const caption).cast(), 4);

        WINDOW.store(hwnd.0 as isize, std::sync::atomic::Ordering::Release);
        let headset = hid::Headset::start(|s| {
            *HEAD.lock().unwrap() = Some(s);
            let h = HWND(WINDOW.load(std::sync::atomic::Ordering::Acquire) as _);
            let _ = PostMessageW(Some(h), WM_HEADSET, WPARAM(0), LPARAM(0));
        })
        .ok();
        UI.set(Some(Ui::new(app::App::new(headset, (hwnd.0 as usize, WM_SOUND)))));
        tray::update(hwnd, &Default::default(), true);
        let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
            dbcc_size: size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
            dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
            dbcc_classguid: GUID_DEVINTERFACE_HID,
            ..Default::default()
        };
        let _dev = RegisterDeviceNotificationW(HANDLE(hwnd.0), (&raw const filter).cast(), DEVICE_NOTIFY_WINDOW_HANDLE)?;
        let _power = RegisterSuspendResumeNotification(HANDLE(hwnd.0), DEVICE_NOTIFY_WINDOW_HANDLE)?;
        SetTimer(Some(hwnd), TICK, 500, None);
        with(|u| u.app.tick());
        if !args.iter().any(|a| a == "--tray") {
            open(hwnd);
        }

        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        if RESTART.load(Relaxed) {
            let _ = CloseHandle(one); // or the new one would take this one for running and give up
            std::process::Command::new(std::env::current_exe()?).spawn()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_on_the_tray_icon_opens_the_window_and_the_next_one_hides_it() {
        unsafe {
            let class = w!("arctmix-test");
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), lpszClassName: class, ..Default::default() });
            let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, class, None, WS_POPUP, 0, 0, 1, 1, None, None, None, None).unwrap();
            let after = |events: &[u32]| {
                for e in events {
                    SendMessageW(hwnd, WM_TRAY, None, Some(LPARAM(*e as isize)));
                }
                visible(hwnd)
            };
            let click = [WM_LBUTTONDOWN, WM_LBUTTONUP];
            let double = [WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDBLCLK, WM_LBUTTONUP];
            assert!(after(&click));
            assert!(!after(&click));
            assert!(after(&double));
            assert!(!after(&double));
            assert!(after(&[0x401, 0x401]), "Enter arrives twice");
            let _ = DestroyWindow(hwnd);
        }
    }
}
