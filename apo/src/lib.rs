//! Feasibility spike, not product code: a stream-effect audio plug-in that logs what it sees.
//! It logs from the audio thread, which real code must never do.
use std::io::Write;
use std::sync::Mutex;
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

#[derive(Default)]
struct Seen { frames: u32, peak: f32, crossings: u32, last: f32, channels: usize, rate: u32 }

#[implement(IAudioProcessingObject, IAudioProcessingObjectRT, IAudioProcessingObjectConfiguration, IAudioSystemEffects2)]
struct Apo { id: u32, seen: Mutex<Seen> }

impl IAudioProcessingObject_Impl for Apo_Impl {
    fn Reset(&self) -> Result<()> { Ok(()) }
    fn GetLatency(&self) -> Result<i64> { Ok(0) }
    fn GetRegistrationProperties(&self) -> Result<*mut APO_REG_PROPERTIES> { unsafe {
        let p = CoTaskMemAlloc(size_of::<APO_REG_PROPERTIES>()) as *mut APO_REG_PROPERTIES;
        if p.is_null() { return Err(E_OUTOFMEMORY.into()); }
        p.write(APO_REG_PROPERTIES { clsid: CLSID, Flags: APO_FLAG(APO_FLAG_DEFAULT.0 | APO_FLAG_INPLACE.0), szFriendlyName: [0; 256], szCopyrightInfo: [0; 256], u32MajorVersion: 1, u32MinorVersion: 0,
            u32MinInputConnections: 1, u32MaxInputConnections: 1, u32MinOutputConnections: 1, u32MaxOutputConnections: 1, u32MaxInstances: u32::MAX, u32NumAPOInterfaces: 1, iidAPOInterfaceList: [IAudioProcessingObject::IID] });
        Ok(p)
    }}
    fn Initialize(&self, size: u32, data: *const u8) -> Result<()> { unsafe {
        let (mut mode, mut discovery) = (GUID::zeroed(), BOOL(0));
        if size as usize == size_of::<APOInitSystemEffects2>() {
            let i = &*(data as *const APOInitSystemEffects2);
            (mode, discovery) = (i.AudioProcessingMode, i.InitializeForDiscoveryOnly);
        }
        log(format!("#{} init size={size} mode={mode:?} discovery={}", self.id, discovery.as_bool()));
        Ok(())
    }}
    fn IsInputFormatSupported(&self, _: Ref<IAudioMediaType>, want: Ref<IAudioMediaType>) -> Result<IAudioMediaType> { want.ok().cloned() }
    fn IsOutputFormatSupported(&self, _: Ref<IAudioMediaType>, want: Ref<IAudioMediaType>) -> Result<IAudioMediaType> { want.ok().cloned() }
    fn GetInputChannelCount(&self) -> Result<u32> { Ok(self.seen.lock().unwrap().channels as u32) }
}

impl IAudioProcessingObjectConfiguration_Impl for Apo_Impl {
    fn LockForProcess(&self, n: u32, input: *const *const APO_CONNECTION_DESCRIPTOR, _: u32, _: *const *const APO_CONNECTION_DESCRIPTOR) -> Result<()> { unsafe {
        if n != 1 { return Err(E_INVALIDARG.into()); }
        let d = &**input;
        let f = d.pFormat.as_ref().ok_or(E_POINTER)?.GetAudioFormat();
        let (ch, rate, bits) = ((*f).nChannels, (*f).nSamplesPerSec, (*f).wBitsPerSample);
        *self.seen.lock().unwrap() = Seen { channels: ch as usize, rate, ..Default::default() };
        log(format!("#{} lock {ch} ch {rate} Hz {bits} bit, at most {} frames", self.id, d.u32MaxFrameCount));
        Ok(())
    }}
    fn UnlockForProcess(&self) -> Result<()> { log(format!("#{} unlock", self.id)); Ok(()) }
}

impl IAudioProcessingObjectRT_Impl for Apo_Impl {
    fn APOProcess(&self, _: u32, input: *const *const APO_CONNECTION_PROPERTY, _: u32, output: *mut *mut APO_CONNECTION_PROPERTY) { unsafe {
        let (i, o) = (&**input, &mut **output);
        let mut s = self.seen.lock().unwrap();
        let n = i.u32ValidFrameCount as usize * s.channels;
        if i.u32BufferFlags == BUFFER_VALID && n > 0 {
            let x = std::slice::from_raw_parts(i.pBuffer as *const f32, n);
            let mut peak = s.peak;
            for f in x.chunks_exact(s.channels) {
                peak = peak.max(f[0].abs());
                if s.last < 0.0 && f[0] >= 0.0 { s.crossings += 1; }
                s.last = f[0];
            }
            s.peak = peak;
            if i.pBuffer != o.pBuffer { std::ptr::copy(i.pBuffer as *const f32, o.pBuffer as *mut f32, n); }
        }
        o.u32ValidFrameCount = i.u32ValidFrameCount;
        o.u32BufferFlags = i.u32BufferFlags;
        s.frames += i.u32ValidFrameCount;
        if s.frames >= s.rate && s.rate > 0 {
            log(format!("#{} heard {:.0} Hz, peak {:.4}, block {} frames, in place {}", self.id, s.crossings as f32 * s.rate as f32 / s.frames as f32, s.peak, i.u32ValidFrameCount, i.pBuffer == o.pBuffer));
            (s.frames, s.peak, s.crossings) = (0, 0.0, 0);
        }
    }}
    fn CalcInputFrames(&self, n: u32) -> u32 { n }
    fn CalcOutputFrames(&self, n: u32) -> u32 { n }
}
impl IAudioSystemEffects_Impl for Apo_Impl {}
impl IAudioSystemEffects2_Impl for Apo_Impl {
    fn GetEffectsList(&self, ids: *mut *mut GUID, n: *mut u32, _: HANDLE) -> Result<()> { unsafe { *ids = std::ptr::null_mut(); *n = 0; } Ok(()) }
}

#[implement(IClassFactory)]
struct Factory;
impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, iid: *const GUID, out: *mut *mut core::ffi::c_void) -> Result<()> { unsafe {
        *out = std::ptr::null_mut();
        if !outer.is_null() { log("aggregation asked for".into()); return Err(CLASS_E_NOAGGREGATION.into()); }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let u: IUnknown = IAudioProcessingObject::from(Apo { id, seen: Default::default() }).cast()?;
        log(format!("#{id} created"));
        u.query(iid, out).ok()
    }}
    fn LockServer(&self, _: BOOL) -> Result<()> { Ok(()) }
}

#[unsafe(no_mangle)]
unsafe extern "system" fn DllGetClassObject(clsid: *const GUID, iid: *const GUID, out: *mut *mut core::ffi::c_void) -> HRESULT { unsafe {
    *out = std::ptr::null_mut();
    if *clsid != CLSID { return CLASS_E_CLASSNOTAVAILABLE; }
    IUnknown::from(IClassFactory::from(Factory).cast::<IUnknown>().unwrap()).query(iid, out)
}}
#[unsafe(no_mangle)]
extern "system" fn DllCanUnloadNow() -> HRESULT { S_FALSE }
