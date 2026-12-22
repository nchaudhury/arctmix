//! Tray icon: the headset battery percentage, drawn at the exact size Windows asks for so it stays sharp.
use crate::hid::{Power, State};
use std::sync::OnceLock;
use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::Registry::*,
    UI::{HiDpi::*, Shell::*, WindowsAndMessaging::*},
};
use windows::core::w;

const AMBER: u32 = 0xfff0a63a;
const RED: u32 = 0xffe5484d;

/// Headphones, with a battery column between the cups if `battery`. Colours are 0xAARRGGBB.
fn pixels(size: usize, battery: bool, fg: u32) -> Vec<u32> {
    const SS: usize = 4; // 4x4 samples per pixel
    let s = (size * SS) as f32;
    let mut out = vec![0; size * size];
    for (i, px) in out.iter_mut().enumerate() {
        let (mut ink, mut bar) = (0u32, 0u32);
        for sub in 0..SS * SS {
            let x = ((i % size * SS + sub % SS) as f32 + 0.5) / s;
            let y = ((i / size * SS + sub / SS) as f32 + 0.5) / s;
            // band: upper half ring; cups: two rounded blocks at its ends
            let d = (x - 0.5).hypot(y - 0.5);
            let band = y < 0.5 && (0.36..0.47).contains(&d);
            let cup = |cx: f32| {
                let (dx, dy) = ((x - cx).abs() - 0.055, (y - 0.68).abs() - 0.18);
                dx.max(0.0).hypot(dy.max(0.0)) < 0.07
            };
            if band || cup(0.145) || cup(0.855) {
                ink += 1;
            }
            if battery && (0.36..0.64).contains(&x) && y < 0.93 && y > 0.43 {
                bar += 1;
            }
        }
        let (n, c) = if ink >= bar { (ink, fg) } else { (bar, AMBER) };
        *px = shade(c, n * 255 / (SS * SS) as u32);
    }
    out
}

/// GDI wants colour channels already multiplied by alpha.
fn shade(c: u32, a: u32) -> u32 {
    let ch = |sh: u32| ((c >> sh & 255) * a / 255) << sh;
    a << 24 | ch(16) | ch(8) | ch(0)
}

/// The percentage as large as the icon allows. Empty if Windows cannot draw it.
fn number(size: usize, percent: u32, fg: u32) -> Vec<u32> {
    let mut text: Vec<u16> = percent.to_string().encode_utf16().collect();
    let mut out = vec![0; size * size];
    unsafe {
        let Ok(bmp) = CreateDIBSection(None, &info(size), DIB_RGB_COLORS, &mut std::ptr::null_mut(), None, 0) else { return out };
        let dc = CreateCompatibleDC(None);
        // the width is per digit, so "100" gets narrower digits instead of shorter ones,
        // and thinner ones so that its zeros stay apart
        let font = CreateFontW(
            size as i32,
            (size / text.len().max(2)) as i32,
            0,
            0,
            if percent == 100 { FW_NORMAL } else { FW_SEMIBOLD }.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            w!("Segoe UI"),
        );
        let old = (SelectObject(dc, bmp.into()), SelectObject(dc, font.into()));
        SetTextColor(dc, COLORREF(0xffffff));
        SetBkMode(dc, TRANSPARENT);
        let mut r = RECT { left: 0, top: 0, right: size as i32, bottom: size as i32 };
        DrawTextW(dc, &mut text, &mut r, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP);
        SelectObject(dc, old.0);
        SelectObject(dc, old.1);
        GetDIBits(dc, bmp, 0, size as u32, Some(out.as_mut_ptr().cast()), &mut info(size), DIB_RGB_COLORS);
        let _ = DeleteObject(font.into());
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
    }
    // GDI text leaves alpha empty; white on black, any channel is the coverage
    out.iter_mut().for_each(|p| *p = shade(fg, *p & 255));
    out
}

fn info(size: usize) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            biHeight: -(size as i32),
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn icon(size: usize, px: &[u32]) -> HICON {
    unsafe {
        let mut bits = std::ptr::null_mut();
        let Ok(color) = CreateDIBSection(None, &info(size), DIB_RGB_COLORS, &mut bits, None, 0) else { return HICON::default() };
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits.cast(), size * size);
        let mask = CreateBitmap(size as i32, size as i32, 1, 1, None);
        let icon = CreateIconIndirect(&ICONINFO { fIcon: true.into(), hbmColor: color, hbmMask: mask, ..Default::default() }).unwrap_or_default();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

pub fn app_icon(size: usize) -> HICON {
    icon(size, &pixels(size, true, 0xffededee))
}

pub fn taskbar_created() -> u32 {
    static ID: OnceLock<u32> = OnceLock::new();
    *ID.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

fn light_taskbar() -> bool {
    let (mut v, mut len) = (0u32, 4u32);
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut v).cast()),
            Some(&mut len),
        )
    };
    r.is_ok() && v == 1
}

fn tip(s: &State) -> String {
    let spare = format!("spare {}%", s.spare.min(8) as u32 * 100 / 8);
    match (s.present, s.percent(), s.power) {
        (false, ..) => "Arct*Mix: base station not found".into(),
        (_, None, _) => format!("Arct*Mix: headset off, {spare}"),
        // the headset reports eighths, so the number is approximate
        (_, Some(p), Power::Charging) => format!("Arct*Mix: about {p}%, charging, {spare}"),
        (_, Some(p), _) => format!("Arct*Mix: about {p}%, {spare}"),
    }
}

pub fn update(hwnd: HWND, s: &State, add: bool) {
    unsafe {
        let bar = FindWindowW(w!("Shell_TrayWnd"), None).unwrap_or(hwnd);
        let size = GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForWindow(bar)).max(16) as usize;
        let px = match s.percent() {
            Some(p) => number(
                size,
                p,
                if p <= 25 {
                    RED
                } else if light_taskbar() {
                    0xff1a1a1a
                } else {
                    0xffffffff
                },
            ),
            None => pixels(size, false, 0xff8c8c93),
        };
        let icon = icon(size, &px);
        let mut d = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE | NIF_SHOWTIP,
            uCallbackMessage: super::WM_TRAY,
            hIcon: icon,
            ..Default::default()
        };
        for (dst, c) in d.szTip.iter_mut().zip(tip(s).encode_utf16()) {
            *dst = c;
        }
        if add && Shell_NotifyIconW(NIM_ADD, &d).as_bool() {
            d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &d);
        } else {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
        }
        let _ = DestroyIcon(icon);
    }
}

pub fn remove(hwnd: HWND) {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Set ARCTMIX_TRAY to a folder to look at every number as a .ppm picture.
    #[test]
    fn number_is_drawn_and_differs_at_every_tray_size() {
        for size in [16, 20, 24, 28, 32, 40, 48] {
            let all: Vec<_> = (0..=8).map(|b| number(size, b * 100 / 8, 0xffffffff)).collect();
            for (i, px) in all.iter().enumerate() {
                assert!(px.iter().any(|p| p >> 24 > 200), "{size}: level {i} is blank");
                assert!(!all[..i].contains(px), "{size}: level {i} looks like another");
            }
            if let Some(dir) = std::env::var_os("ARCTMIX_TRAY") {
                let mut f = format!("P6 {size} {} 255\n", size * all.len()).into_bytes();
                f.extend(all.iter().flatten().flat_map(|p| [(p >> 24) as u8; 3]));
                std::fs::write(std::path::Path::new(&dir).join(format!("{size}.ppm")), f).unwrap();
            }
        }
    }

    /// The exe icon in assets/ is this same drawing. Set ARCTMIX_ICON to a path to write it again.
    #[test]
    fn exe_icon_matches_the_drawing() {
        let sizes = [16usize, 20, 24, 32, 48, 64, 96];
        let mut head = vec![0, 0, 1, 0, sizes.len() as u8, 0];
        let mut body = vec![];
        for size in sizes {
            let mut img = vec![];
            // BMP inside an ICO: doubled height, rows bottom-up, straight alpha, then an empty mask
            for v in [40, size as u32, size as u32 * 2, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
                img.extend(v.to_le_bytes());
            }
            let px = pixels(size, true, 0xffededee);
            for row in px.chunks(size).rev() {
                for p in row {
                    let a = p >> 24;
                    let ch = |sh: u32| (p >> sh & 255).checked_mul(255).and_then(|v| v.checked_div(a)).unwrap_or(0).min(255) as u8;
                    img.extend([ch(0), ch(8), ch(16), a as u8]);
                }
            }
            img.extend(vec![0; size.div_ceil(32) * 4 * size]);
            let dim = (size % 256) as u8;
            head.extend([dim, dim, 0, 0, 1, 0, 32, 0]);
            head.extend((img.len() as u32).to_le_bytes());
            head.extend((6 + 16 * sizes.len() as u32 + body.len() as u32).to_le_bytes());
            body.extend(img);
        }
        head.extend(body);
        if let Some(path) = std::env::var_os("ARCTMIX_ICON") {
            std::fs::write(path, &head).unwrap();
        }
        assert!(std::fs::read("assets/arctmix.ico").unwrap() == head, "assets/arctmix.ico is out of date");
    }

    #[test]
    fn tooltip_never_shows_a_level_for_a_headset_that_is_off() {
        let s = State { present: true, power: Power::Off, spare: 8, ..Default::default() };
        assert_eq!(tip(&s), "Arct*Mix: headset off, spare 100%");
        assert_eq!(tip(&State { power: Power::On, battery: 7, ..s }), "Arct*Mix: about 87%, spare 100%");
    }
}
