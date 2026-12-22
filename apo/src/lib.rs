//! Feasibility spike, not product code: a stream-effect audio plug-in that logs what it sees.
//! It logs from the audio thread, which real code must never do.
//! Windows' audio engine creates effects as part of a bigger COM object (aggregation), which the
//! `windows` crate cannot generate, so the COM layer here is written out by hand.
use core::ffi::c_void;
use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};
use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::Apo::*;
use windows::Win32::System::Com::*;
use windows::core::*;

const CLSID: GUID = GUID::from_u128(0x6f1d2c0a_5b1e_4a7e_9c55_2f1f8a7d3e01);
static NEXT: AtomicU32 = AtomicU32::new(1);

fn log(s: String) {
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).create(true).open(r"C:\arctis-apo\log.txt") {
        let t = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
        let _ = writeln!(f, "{t} {s}");
    }
}

type Qi = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;
type Rc = unsafe extern "system" fn(*mut c_void) -> u32;
#[repr(C)] struct Unk { qi: Qi, add: Rc, rel: Rc }
#[repr(C)] struct ApoVt { u: Unk, reset: unsafe extern "system" fn(*mut c_void) -> HRESULT, latency: unsafe extern "system" fn(*mut c_void, *mut i64) -> HRESULT,
    props: unsafe extern "system" fn(*mut c_void, *mut *mut APO_REG_PROPERTIES) -> HRESULT, init: unsafe extern "system" fn(*mut c_void, u32, *const u8) -> HRESULT,
    input: Fmt, output: Fmt, channels: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT }
type Fmt = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void, *mut *mut c_void) -> HRESULT;
#[repr(C)] struct RtVt { u: Unk, process: unsafe extern "system" fn(*mut c_void, u32, *const *const APO_CONNECTION_PROPERTY, u32, *mut *mut APO_CONNECTION_PROPERTY), cin: unsafe extern "system" fn(*mut c_void, u32) -> u32, cout: unsafe extern "system" fn(*mut c_void, u32) -> u32 }
#[repr(C)] struct CfgVt { u: Unk, lock: unsafe extern "system" fn(*mut c_void, u32, *const *const APO_CONNECTION_DESCRIPTOR, u32, *const *const APO_CONNECTION_DESCRIPTOR) -> HRESULT, unlock: unsafe extern "system" fn(*mut c_void) -> HRESULT }
#[repr(C)] struct FxVt { u: Unk, list: unsafe extern "system" fn(*mut c_void, *mut *mut GUID, *mut u32, HANDLE) -> HRESULT }

/// The first five fields are the interface pointers handed out; interface `N` lives at slot `N`.
#[repr(C)]
struct Obj { own: &'static Unk, apo: &'static ApoVt, rt: &'static RtVt, cfg: &'static CfgVt, fx: &'static FxVt, outer: *mut c_void, refs: AtomicU32, id: u32, frames: u32, peak: f32, crossings: u32, last: f32, channels: usize, rate: u32, logged: u32 }
unsafe fn obj<const N: usize>(p: *mut c_void) -> *mut Obj { unsafe { (p as *mut *mut c_void).sub(N) as *mut Obj } }

unsafe extern "system" fn own_qi(p: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT { unsafe {
    let i = *iid;
    let slot = if i == IUnknown::IID { 0 } else if i == IAudioProcessingObject::IID { 1 } else if i == IAudioProcessingObjectRT::IID { 2 } else if i == IAudioProcessingObjectConfiguration::IID { 3 }
        else if i == IAudioSystemEffects::IID || i == IAudioSystemEffects2::IID { 4 } else { *out = std::ptr::null_mut(); return E_NOINTERFACE };
    *out = (p as *mut *mut c_void).add(slot) as *mut c_void;
    let u = *(*out as *const *const Unk); ((*u).add)(*out);
    S_OK
}}
unsafe extern "system" fn own_add(p: *mut c_void) -> u32 { unsafe { (*obj::<0>(p)).refs.fetch_add(1, Ordering::Relaxed) + 1 } }
unsafe extern "system" fn own_rel(p: *mut c_void) -> u32 { unsafe { let o = obj::<0>(p); let n = (*o).refs.fetch_sub(1, Ordering::AcqRel) - 1; if n == 0 { log(format!("#{} released", (*o).id)); drop(Box::from_raw(o)); } n } }
// the interfaces belong to the outer object, or to our own one when there is none
unsafe extern "system" fn qi<const N: usize>(p: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT { unsafe { let o = (*obj::<N>(p)).outer; ((**(o as *const *const Unk)).qi)(o, iid, out) } }
unsafe extern "system" fn add<const N: usize>(p: *mut c_void) -> u32 { unsafe { let o = (*obj::<N>(p)).outer; ((**(o as *const *const Unk)).add)(o) } }
unsafe extern "system" fn rel<const N: usize>(p: *mut c_void) -> u32 { unsafe { let o = (*obj::<N>(p)).outer; ((**(o as *const *const Unk)).rel)(o) } }
const fn unk<const N: usize>() -> Unk { Unk { qi: qi::<N>, add: add::<N>, rel: rel::<N> } }

static OWN: Unk = Unk { qi: own_qi, add: own_add, rel: own_rel };
static APO: ApoVt = ApoVt { u: unk::<1>(), reset, latency, props, init, input: same, output: same, channels };
static RT: RtVt = RtVt { u: unk::<2>(), process, cin: frames, cout: frames };
static CFG: CfgVt = CfgVt { u: unk::<3>(), lock, unlock };
static FX: FxVt = FxVt { u: unk::<4>(), list };

unsafe extern "system" fn reset(_: *mut c_void) -> HRESULT { S_OK }
unsafe extern "system" fn latency(_: *mut c_void, t: *mut i64) -> HRESULT { unsafe { *t = 0; } S_OK }
unsafe extern "system" fn props(_: *mut c_void, out: *mut *mut APO_REG_PROPERTIES) -> HRESULT { unsafe {
    let p = CoTaskMemAlloc(size_of::<APO_REG_PROPERTIES>()) as *mut APO_REG_PROPERTIES;
    if p.is_null() { return E_OUTOFMEMORY; }
    p.write(APO_REG_PROPERTIES { clsid: CLSID, Flags: APO_FLAG(APO_FLAG_DEFAULT.0 | APO_FLAG_INPLACE.0), szFriendlyName: [0; 256], szCopyrightInfo: [0; 256], u32MajorVersion: 1, u32MinorVersion: 0,
        u32MinInputConnections: 1, u32MaxInputConnections: 1, u32MinOutputConnections: 1, u32MaxOutputConnections: 1, u32MaxInstances: u32::MAX, u32NumAPOInterfaces: 1, iidAPOInterfaceList: [IAudioProcessingObject::IID] });
    *out = p; S_OK
}}
unsafe extern "system" fn init(p: *mut c_void, size: u32, data: *const u8) -> HRESULT { unsafe {
    let (mut mode, mut discovery) = (GUID::zeroed(), BOOL(0));
    if size as usize == size_of::<APOInitSystemEffects2>() { let i = &*(data as *const APOInitSystemEffects2); (mode, discovery) = (i.AudioProcessingMode, i.InitializeForDiscoveryOnly); }
    log(format!("#{} init size={size} mode={mode:?} discovery={}", (*obj::<1>(p)).id, discovery.as_bool())); S_OK
}}
unsafe extern "system" fn same(_: *mut c_void, _: *mut c_void, want: *mut c_void, out: *mut *mut c_void) -> HRESULT { unsafe { if want.is_null() { return E_POINTER; } *out = want; ((**(want as *const *const Unk)).add)(want); S_OK } }
unsafe extern "system" fn channels(p: *mut c_void, n: *mut u32) -> HRESULT { unsafe { *n = (*obj::<1>(p)).channels as u32; } S_OK }
unsafe extern "system" fn lock(p: *mut c_void, n: u32, input: *const *const APO_CONNECTION_DESCRIPTOR, _: u32, _: *const *const APO_CONNECTION_DESCRIPTOR) -> HRESULT { unsafe {
    if n != 1 { return E_INVALIDARG; }
    let (o, d) = (&mut *obj::<3>(p), &**input);
    let Some(t) = d.pFormat.as_ref() else { return E_POINTER };
    let f = t.GetAudioFormat();
    (o.channels, o.rate) = ((*f).nChannels as usize, (*f).nSamplesPerSec);
    log(format!("#{} lock {} ch {} Hz {} bit, at most {} frames", o.id, o.channels, o.rate, { (*f).wBitsPerSample }, d.u32MaxFrameCount)); S_OK
}}
unsafe extern "system" fn unlock(p: *mut c_void) -> HRESULT { unsafe { log(format!("#{} unlock", (*obj::<3>(p)).id)); } S_OK }
unsafe extern "system" fn frames(_: *mut c_void, n: u32) -> u32 { n }
unsafe extern "system" fn list(_: *mut c_void, ids: *mut *mut GUID, n: *mut u32, _: HANDLE) -> HRESULT { unsafe { *ids = std::ptr::null_mut(); *n = 0; } S_OK }
unsafe extern "system" fn process(p: *mut c_void, _: u32, input: *const *const APO_CONNECTION_PROPERTY, _: u32, output: *mut *mut APO_CONNECTION_PROPERTY) { unsafe {
    let (s, i, o) = (&mut *obj::<2>(p), &**input, &mut **output);
    let n = i.u32ValidFrameCount as usize * s.channels;
    if i.u32BufferFlags == BUFFER_VALID && n > 0 {
        let x = std::slice::from_raw_parts(i.pBuffer as *const f32, n);
        for f in x.chunks_exact(s.channels) { s.peak = s.peak.max(f[0].abs()); if s.last < 0.0 && f[0] >= 0.0 { s.crossings += 1; } s.last = f[0]; }
        if i.pBuffer != o.pBuffer { std::ptr::copy(i.pBuffer as *const f32, o.pBuffer as *mut f32, n); }
    }
    o.u32ValidFrameCount = i.u32ValidFrameCount; o.u32BufferFlags = i.u32BufferFlags; s.frames += i.u32ValidFrameCount;
    if s.frames >= s.rate && s.rate > 0 {
        if s.logged < 2 { log(format!("#{} hears {:.0} Hz, peak {:.4}, block {} frames, in place {}", s.id, s.crossings as f32 * s.rate as f32 / s.frames as f32, s.peak, i.u32ValidFrameCount, i.pBuffer == o.pBuffer)); }
        (s.frames, s.peak, s.crossings, s.logged) = (0, 0.0, 0, s.logged + 1);
    }
}}

#[implement(IClassFactory)]
struct Factory;
impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, iid: *const GUID, out: *mut *mut c_void) -> Result<()> { unsafe {
        *out = std::ptr::null_mut();
        let host = outer.as_ref().map_or(std::ptr::null_mut(), |o| o.as_raw());
        if !host.is_null() && *iid != IUnknown::IID { return Err(CLASS_E_NOAGGREGATION.into()); }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let o = Box::into_raw(Box::new(Obj { own: &OWN, apo: &APO, rt: &RT, cfg: &CFG, fx: &FX, outer: host, refs: AtomicU32::new(1), id, frames: 0, peak: 0.0, crossings: 0, last: 0.0, channels: 2, rate: 0, logged: 0 }));
        if host.is_null() { (*o).outer = o as *mut c_void; }
        log(format!("#{id} created, part of another object: {}", !host.is_null()));
        let r = own_qi(o as *mut c_void, iid, out);
        own_rel(o as *mut c_void);
        r.ok()
    }}
    fn LockServer(&self, _: BOOL) -> Result<()> { Ok(()) }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn DllGetClassObject(clsid: *const GUID, iid: *const GUID, out: *mut *mut c_void) -> HRESULT { unsafe {
    *out = std::ptr::null_mut();
    if *clsid != CLSID { return CLASS_E_CLASSNOTAVAILABLE; }
    let f: IClassFactory = Factory.into();
    f.query(iid, out)
}}
#[unsafe(no_mangle)]
extern "system" fn DllCanUnloadNow() -> HRESULT { S_FALSE }
