// spike tone <hz> <amp> <secs> | spike sessions | spike setfx <clsid|none>
use std::time::{Duration, Instant};
use windows::Win32::{Foundation::*, Media::Audio::{Endpoints::*, *}, System::{Com::*, Com::StructuredStorage::*, Threading::*}};
use windows::core::*;
#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown { fn u0(&self)->HRESULT; fn u1(&self)->HRESULT; fn u2(&self)->HRESULT; fn u3(&self)->HRESULT; fn u4(&self)->HRESULT; fn u5(&self)->HRESULT; fn u6(&self)->HRESULT; fn u7(&self)->HRESULT; fn u8(&self)->HRESULT;
    fn set_property(&self, dev: PCWSTR, fx: BOOL, key: *const PROPERTYKEY, v: *const PROPVARIANT) -> HRESULT; }
fn main() -> Result<()> { unsafe {
    let a: Vec<String> = std::env::args().collect(); CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
    let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?; let d = e.GetDefaultAudioEndpoint(eRender, eConsole)?;
    match a[1].as_str() {
        "tone" => { let (hz, amp, secs): (f32, f32, u64) = (a[2].parse().unwrap(), a[3].parse().unwrap(), a[4].parse().unwrap());
            let c: IAudioClient = d.Activate(CLSCTX_ALL, None)?; let f = c.GetMixFormat()?; let (ch, rate) = ((*f).nChannels as usize, { (*f).nSamplesPerSec } as f32);
            c.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, 0, 0, f, None)?; let ev = CreateEventW(None, false, false, None)?; c.SetEventHandle(ev)?; let r: IAudioRenderClient = c.GetService()?; let size = c.GetBufferSize()?;
            println!("pid {} plays {hz} Hz at {amp}, stream latency {:.2} ms, buffer {:.2} ms", std::process::id(), c.GetStreamLatency()? as f32 / 1e4, size as f32 / rate * 1e3);
            c.Start()?; let (t, mut k) = (Instant::now(), 0u64);
            while t.elapsed() < Duration::from_secs(secs) { WaitForSingleObject(ev, 100); let n = size - c.GetCurrentPadding()?; if n == 0 { continue; } let b = std::slice::from_raw_parts_mut(r.GetBuffer(n)? as *mut f32, n as usize * ch);
                for fr in b.chunks_exact_mut(ch) { fr.fill(amp * (std::f32::consts::TAU * (hz as f64 * k as f64 / rate as f64 % 1.0) as f32).sin()); k += 1; } r.ReleaseBuffer(n, 0)?; } }
        "sessions" => { let m: IAudioSessionManager2 = d.Activate(CLSCTX_ALL, None)?; for _ in 0..3 { let l = m.GetSessionEnumerator()?; for i in 0..l.GetCount()? { let s: IAudioSessionControl2 = l.GetSession(i)?.cast()?; let p: IAudioMeterInformation = s.cast()?; println!("  session pid {} state {:?} meter peak {:.4}", s.GetProcessId().unwrap_or(0), s.GetState()?, p.GetPeakValue()?); } std::thread::sleep(Duration::from_millis(400)); } }
        "setfx" => { let p: IPolicyConfig = CoCreateInstance(&GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9), None, CLSCTX_ALL)?; let id = d.GetId()?;
            let mut set = |fmt: u128, pid: u32, v: &PROPVARIANT| { let k = PROPERTYKEY { fmtid: GUID::from_u128(fmt), pid }; println!("  {pid}: {:?}", p.set_property(PCWSTR(id.0), true.into(), &k, v)); };
            let w = HSTRING::from("{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}"); let modes = InitPropVariantFromStringVector(Some(&[PCWSTR(w.as_ptr())]))?;
            const FX: u128 = 0xd04e05a6_594b_4fb6_a80d_01af5eed7d1d; const MODES: u128 = 0xd3993a3f_99c2_4402_b5ec_a92a0367664b;
            let zero = HSTRING::from("{00000000-0000-0000-0000-000000000000}"); let clsid = HSTRING::from(a[2].as_str());
            // a borrowed VT_LPWSTR: From<&str> would make a BSTR, which Windows stores as binary
            let text = |h: &HSTRING| { let mut v = std::mem::ManuallyDrop::new(PROPVARIANT::default()); let i = &mut *v.Anonymous.Anonymous; i.vt = windows::Win32::System::Variant::VT_LPWSTR; i.Anonymous.pwszVal = PWSTR(h.as_ptr() as *mut _); v };
            set(FX, 0, &text(&zero)); set(FX, 5, &text(&clsid)); set(MODES, 5, &modes);
            println!("{}", id.to_string().unwrap().rsplit('.').next().unwrap()); }
        _ => {}
    } Ok(()) }}
