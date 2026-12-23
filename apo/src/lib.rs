//! The audio plug-in: Windows' audio engine runs one of these for every program that plays to the headset, and it
//! applies that program's EQ and volume in place, without added delay. Under a second id it does the same to the
//! headset's microphone. Settings come from the app (link.rs).
//! The engine creates effects as part of a bigger COM object (aggregation), which the `windows` crate cannot
//! generate, so the COM layer is written out by hand. A panic or a fault here would stop all sound on the PC.
#[path = "../../src/dsp.rs"]
#[allow(dead_code, clippy::approx_constant)]
mod dsp;
#[path = "../../src/link.rs"]
#[allow(dead_code)]
mod link;
mod stream;

use core::ffi::c_void;
use link::{Link, View};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use stream::Sound;
use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::Apo::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::core::*;

const CLSID: GUID = GUID::from_u128(0x6f1d2c0a_5b1e_4a7e_9c55_2f1f8a7d3e01);
const CLSID_MIC: GUID = GUID::from_u128(0x6f1d2c0a_5b1e_4a7e_9c55_2f1f8a7d3e02);

/// The shared memory stays mapped for as long as the audio engine runs.
fn link() -> Option<&'static Link> {
    static LINK: OnceLock<Option<View>> = OnceLock::new();
    LINK.get_or_init(|| View::open().ok()).as_deref()
}

type Qi = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;
type Rc = unsafe extern "system" fn(*mut c_void) -> u32;
type Fmt = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT;
type Lock = unsafe extern "system" fn(*mut c_void, u32, *const *const APO_CONNECTION_DESCRIPTOR, u32, *const *const APO_CONNECTION_DESCRIPTOR) -> HRESULT;
type Process = unsafe extern "system" fn(*mut c_void, u32, *const *const APO_CONNECTION_PROPERTY, u32, *mut *mut APO_CONNECTION_PROPERTY);

#[repr(C)]
struct Unk {
    qi: Qi,
    add: Rc,
    rel: Rc,
}
#[repr(C)]
struct ApoVt {
    u: Unk,
    reset: unsafe extern "system" fn(*mut c_void) -> HRESULT,
    latency: unsafe extern "system" fn(*mut c_void, *mut i64) -> HRESULT,
    props: unsafe extern "system" fn(*mut c_void, *mut *mut APO_REG_PROPERTIES) -> HRESULT,
    init: unsafe extern "system" fn(*mut c_void, u32, *const u8) -> HRESULT,
    input: Fmt,
    output: Fmt,
    channels: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
}
#[repr(C)]
struct RtVt {
    u: Unk,
    process: Process,
    input: unsafe extern "system" fn(*mut c_void, u32) -> u32,
    output: unsafe extern "system" fn(*mut c_void, u32) -> u32,
}
#[repr(C)]
struct CfgVt {
    u: Unk,
    lock: Lock,
    unlock: unsafe extern "system" fn(*mut c_void) -> HRESULT,
}
#[repr(C)]
struct FxVt {
    u: Unk,
    list: unsafe extern "system" fn(*mut c_void, *mut *mut GUID, *mut u32, HANDLE) -> HRESULT,
}

/// The first five fields are the interface pointers handed out; interface `N` lives at slot `N`.
#[repr(C)]
struct Obj {
    own: &'static Unk,
    apo: &'static ApoVt,
    rt: &'static RtVt,
    cfg: &'static CfgVt,
    fx: &'static FxVt,
    outer: *mut c_void,
    refs: AtomicU32,
    mic: bool,
    channels: u32,
    frame_bytes: usize,
    /// None while unlocked, and for formats this plug-in leaves alone.
    sound: Option<Sound<'static>>,
}
unsafe fn obj<const N: usize>(p: *mut c_void) -> *mut Obj {
    unsafe { (p as *mut *mut c_void).sub(N) as *mut Obj }
}

unsafe extern "system" fn own_qi(p: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        let slot = match *iid {
            IUnknown::IID => 0,
            IAudioProcessingObject::IID => 1,
            IAudioProcessingObjectRT::IID => 2,
            IAudioProcessingObjectConfiguration::IID => 3,
            IAudioSystemEffects::IID | IAudioSystemEffects2::IID => 4,
            _ => {
                *out = std::ptr::null_mut();
                return E_NOINTERFACE;
            }
        };
        *out = (p as *mut *mut c_void).add(slot) as *mut c_void;
        let u = *(*out as *const *const Unk);
        ((*u).add)(*out);
        S_OK
    }
}
unsafe extern "system" fn own_add(p: *mut c_void) -> u32 {
    unsafe { (*obj::<0>(p)).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}
unsafe extern "system" fn own_rel(p: *mut c_void) -> u32 {
    unsafe {
        let o = obj::<0>(p);
        let n = (*o).refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if n == 0 {
            drop(Box::from_raw(o));
        }
        n
    }
}
// the interfaces belong to the outer object, or to our own one when there is none
unsafe extern "system" fn qi<const N: usize>(p: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        let o = (*obj::<N>(p)).outer;
        ((**(o as *const *const Unk)).qi)(o, iid, out)
    }
}
unsafe extern "system" fn add<const N: usize>(p: *mut c_void) -> u32 {
    unsafe {
        let o = (*obj::<N>(p)).outer;
        ((**(o as *const *const Unk)).add)(o)
    }
}
unsafe extern "system" fn rel<const N: usize>(p: *mut c_void) -> u32 {
    unsafe {
        let o = (*obj::<N>(p)).outer;
        ((**(o as *const *const Unk)).rel)(o)
    }
}
const fn unk<const N: usize>() -> Unk {
    Unk { qi: qi::<N>, add: add::<N>, rel: rel::<N> }
}

static OWN: Unk = Unk { qi: own_qi, add: own_add, rel: own_rel };
static APO: ApoVt = ApoVt { u: unk::<1>(), reset, latency, props, init, input: same, output: same, channels };
static RT: RtVt = RtVt { u: unk::<2>(), process, input: frames, output: frames };
static CFG: CfgVt = CfgVt { u: unk::<3>(), lock, unlock };
static FX: FxVt = FxVt { u: unk::<4>(), list };

unsafe extern "system" fn reset(_: *mut c_void) -> HRESULT {
    S_OK
}
unsafe extern "system" fn latency(_: *mut c_void, t: *mut i64) -> HRESULT {
    unsafe { *t = 0 };
    S_OK
}
unsafe extern "system" fn props(this: *mut c_void, out: *mut *mut APO_REG_PROPERTIES) -> HRESULT {
    unsafe {
        let p = CoTaskMemAlloc(size_of::<APO_REG_PROPERTIES>()) as *mut APO_REG_PROPERTIES;
        if p.is_null() {
            return E_OUTOFMEMORY;
        }
        p.write(APO_REG_PROPERTIES {
            clsid: if (*obj::<1>(this)).mic { CLSID_MIC } else { CLSID },
            Flags: APO_FLAG(APO_FLAG_DEFAULT.0 | APO_FLAG_INPLACE.0),
            szFriendlyName: [0; 256],
            szCopyrightInfo: [0; 256],
            u32MajorVersion: 1,
            u32MinorVersion: 0,
            u32MinInputConnections: 1,
            u32MaxInputConnections: 1,
            u32MinOutputConnections: 1,
            u32MaxOutputConnections: 1,
            u32MaxInstances: u32::MAX,
            u32NumAPOInterfaces: 1,
            iidAPOInterfaceList: [IAudioProcessingObject::IID],
        });
        *out = p;
        S_OK
    }
}
unsafe extern "system" fn init(_: *mut c_void, _: u32, _: *const u8) -> HRESULT {
    S_OK
}
/// Any format is fine as long as both sides agree. If they do not, the plug-in must say so and name the other
/// side's format: only then does Windows convert the sound itself. A plain yes makes Windows promise programs formats
/// that it then cannot open, such as 44.1 kHz or 7.1 on a 48 kHz stereo headset.
unsafe extern "system" fn same(_: *mut c_void, other: *mut c_void, want: *mut c_void, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        let Some(wanted) = IAudioMediaType::from_raw_borrowed(&want) else { return E_POINTER };
        if out.is_null() {
            return E_POINTER;
        }
        let key = |t: &IAudioMediaType| {
            let mut f = UNCOMPRESSEDAUDIOFORMAT::default();
            t.GetUncompressedAudioFormat(&mut f).map(|_| (f.guidFormatType, f.dwSamplesPerFrame, f.dwBytesPerSampleContainer, f.fFramesPerSecond as u32))
        };
        let (given, answer) = match IAudioMediaType::from_raw_borrowed(&other) {
            Some(o) => match (key(o), key(wanted)) {
                (Ok(a), Ok(b)) if a == b => (wanted, S_OK),
                (Err(e), _) | (_, Err(e)) => return e.code(),
                _ => (o, S_FALSE),
            },
            None => (wanted, S_OK),
        };
        *out = given.clone().into_raw();
        answer
    }
}
unsafe extern "system" fn channels(p: *mut c_void, n: *mut u32) -> HRESULT {
    unsafe { *n = (*obj::<1>(p)).channels };
    S_OK
}
unsafe extern "system" fn lock(
    p: *mut c_void,
    n: u32,
    input: *const *const APO_CONNECTION_DESCRIPTOR,
    _: u32,
    _: *const *const APO_CONNECTION_DESCRIPTOR,
) -> HRESULT {
    unsafe {
        if n != 1 || input.is_null() || (*input).is_null() {
            return E_INVALIDARG;
        }
        let o = &mut *obj::<3>(p);
        let Some(t) = (**input).pFormat.as_ref() else { return E_POINTER };
        let mut f = UNCOMPRESSEDAUDIOFORMAT::default();
        if let Err(e) = t.GetUncompressedAudioFormat(&mut f) {
            return e.code();
        }
        (o.channels, o.frame_bytes) = (f.dwSamplesPerFrame, (f.dwSamplesPerFrame * f.dwBytesPerSampleContainer) as usize);
        const FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
        let ours = f.guidFormatType == FLOAT && f.dwBytesPerSampleContainer == 4 && (f.dwSamplesPerFrame == 2 || o.mic && f.dwSamplesPerFrame == 1);
        o.sound = None; // gives its slot back first
        o.sound = link().filter(|_| ours).map(|l| {
            let rate = f.fFramesPerSecond as u32;
            if o.mic { Sound::mic(l, rate) } else { Sound::new(l, std::process::id(), rate) }
        });
        S_OK
    }
}
unsafe extern "system" fn unlock(p: *mut c_void) -> HRESULT {
    unsafe { (*obj::<3>(p)).sound = None };
    S_OK
}
unsafe extern "system" fn frames(_: *mut c_void, n: u32) -> u32 {
    n
}
unsafe extern "system" fn list(_: *mut c_void, ids: *mut *mut GUID, n: *mut u32, _: HANDLE) -> HRESULT {
    unsafe { (*ids, *n) = (std::ptr::null_mut(), 0) };
    S_OK
}
unsafe extern "system" fn process(p: *mut c_void, _: u32, input: *const *const APO_CONNECTION_PROPERTY, _: u32, output: *mut *mut APO_CONNECTION_PROPERTY) {
    unsafe {
        let (o, i, out) = (&mut *obj::<2>(p), &**input, &mut **output);
        let n = i.u32ValidFrameCount as usize;
        if i.u32BufferFlags == BUFFER_VALID && n > 0 {
            if i.pBuffer != out.pBuffer {
                std::ptr::copy(i.pBuffer as *const u8, out.pBuffer as *mut u8, n * o.frame_bytes);
            }
            if let Some(s) = &mut o.sound {
                let now = GetTickCount64();
                if o.channels == 1 {
                    s.run_mono(std::slice::from_raw_parts_mut(out.pBuffer as *mut f32, n), now);
                } else {
                    s.run(std::slice::from_raw_parts_mut(out.pBuffer as *mut [f32; 2], n), now);
                }
            }
        }
        out.u32ValidFrameCount = i.u32ValidFrameCount;
        out.u32BufferFlags = i.u32BufferFlags;
    }
}

#[implement(IClassFactory)]
struct Factory {
    mic: bool,
}
impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        unsafe {
            *out = std::ptr::null_mut();
            let host = outer.as_ref().map_or(std::ptr::null_mut(), |o| o.as_raw());
            if !host.is_null() && *iid != IUnknown::IID {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            link(); // here rather than on the audio thread
            let o = Box::into_raw(Box::new(Obj {
                own: &OWN,
                apo: &APO,
                rt: &RT,
                cfg: &CFG,
                fx: &FX,
                outer: host,
                refs: AtomicU32::new(1),
                mic: self.mic,
                channels: 2,
                frame_bytes: 8,
                sound: None,
            }));
            if host.is_null() {
                (*o).outer = o as *mut c_void;
            }
            let r = own_qi(o as *mut c_void, iid, out);
            own_rel(o as *mut c_void);
            r.ok()
        }
    }
    fn LockServer(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
}

/// # Safety
/// Called by COM.
#[unsafe(no_mangle)]
unsafe extern "system" fn DllGetClassObject(clsid: *const GUID, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        *out = std::ptr::null_mut();
        if *clsid != CLSID && *clsid != CLSID_MIC {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let f: IClassFactory = Factory { mic: *clsid == CLSID_MIC }.into();
        f.query(iid, out)
    }
}
/// Never unloaded while the audio engine runs.
#[unsafe(no_mangle)]
extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Media::Audio::WAVEFORMATEX;

    #[implement(IAudioMediaType)]
    struct Format(u32, f32);
    impl IAudioMediaType_Impl for Format_Impl {
        fn IsCompressedFormat(&self) -> Result<BOOL> {
            Ok(false.into())
        }
        fn IsEqual(&self, _: Ref<IAudioMediaType>) -> Result<u32> {
            Err(E_NOTIMPL.into())
        }
        fn GetUncompressedAudioFormat(&self, f: *mut UNCOMPRESSEDAUDIOFORMAT) -> Result<()> {
            unsafe { *f = UNCOMPRESSEDAUDIOFORMAT { dwSamplesPerFrame: self.0, dwBytesPerSampleContainer: 4, fFramesPerSecond: self.1, ..Default::default() } };
            Ok(())
        }
        fn GetAudioFormat(&self) -> *mut WAVEFORMATEX {
            std::ptr::null_mut()
        }
    }

    #[test]
    fn a_format_the_headset_does_not_have_is_left_to_windows() {
        let headset: IAudioMediaType = Format(2, 48_000.0).into();
        let ask = |channels, rate, other: *mut c_void| unsafe {
            let want: IAudioMediaType = Format(channels, rate).into();
            let mut out = std::ptr::null_mut();
            let r = same(std::ptr::null_mut(), other, want.as_raw(), &mut out);
            let got = IAudioMediaType::from_raw(out);
            (r, got == want, got == headset)
        };
        assert_eq!(ask(2, 48_000.0, headset.as_raw()), (S_OK, true, false));
        for (channels, rate) in [(2, 44_100.0), (2, 96_000.0), (1, 48_000.0), (6, 48_000.0), (8, 48_000.0)] {
            assert_eq!(ask(channels, rate, headset.as_raw()), (S_FALSE, false, true), "{channels} at {rate}");
        }
        assert_eq!(ask(8, 48_000.0, std::ptr::null_mut()), (S_OK, true, false), "nothing to compare with");
    }
}
