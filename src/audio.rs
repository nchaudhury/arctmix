//! The audio engine: records each program on its own, filters per channel, mixes, plays to the headset.
//! Programs are recorded at 48 kHz, the only rate Windows gives without loss here; filters run at 96 kHz.
use crate::dsp::{Band, Chain, Leveler, Limiter, RATE};
use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::*;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::*;
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{HRESULT, HSTRING, Interface, Ref, Result, implement, w};

pub const CHANNELS: usize = 4;
/// Source frames consumed per output frame.
const RATIO: f64 = 48_000.0 / RATE;
/// Windows hands over each program's sound in 10 ms packets.
const PACKET: usize = 480;
const MAX_MARGIN: usize = 1200;
/// Frames queued on a shared output: one 10 ms period plus 3 ms for scheduling.
const QUEUE: u32 = 1248;
/// Exclusive buffer lengths to try, in ms. The headset takes 3; a PC that misses deadlines moves up.
const PERIODS: [u32; 4] = [3, 4, 5, 10];
/// Frames of slack for late wake-ups, at 48 kHz.
const SLACK: usize = 72;
const IDLE: Duration = Duration::from_secs(10);

/// What the audio thread applies to one channel.
#[derive(Clone, PartialEq, Debug)]
pub struct Params {
    pub bands: Vec<Band>,
    pub gain: f32,
    pub level: f32,
}
impl Default for Params {
    fn default() -> Self {
        Self { bands: vec![], gain: 1.0, level: 0.0 }
    }
}

/// An opened recording of one program, handed from the thread that opened it to the audio thread.
struct Tap {
    pid: u32,
    client: IAudioClient,
    capture: IAudioCaptureClient,
}
// WASAPI objects are free-threaded, and both threads are in the multithreaded apartment
unsafe impl Send for Tap {}

#[derive(Default)]
struct Shared {
    params: Mutex<Vec<Params>>,
    /// Program id and channel.
    routes: Mutex<Vec<(u32, usize)>>,
    opened: Mutex<Vec<Tap>>,
    dirty: AtomicBool,
    quit: AtomicBool,
    peaks: [AtomicU32; CHANNELS],
    /// Use the headset exclusively, bypassing Windows' mixer.
    exclusive: AtomicBool,
    /// Index into PERIODS.
    period: AtomicU32,
    /// Measured delay in tenths of a millisecond, 0 while unknown.
    delay: AtomicU32,
}

/// The running engine. Dropping it stops the audio.
pub struct Engine {
    shared: Arc<Shared>,
    wake: usize,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Engine {
    pub fn start(output: String, params: Vec<Params>, exclusive: bool) -> Result<Self> {
        let wake = unsafe { CreateEventW(None, false, false, None)? }.0 as usize;
        let shared = Arc::new(Shared { params: Mutex::new(params), dirty: true.into(), exclusive: exclusive.into(), ..Default::default() });
        let s = shared.clone();
        let thread = std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let mut task = 0;
                let _ = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task);
                while !s.quit.load(Ordering::Acquire) {
                    // an error means the headset went away: wait for a nudge or retry
                    if let Err(_e) = run(&s, HANDLE(wake as _), &output) {
                        #[cfg(debug_assertions)]
                        eprintln!("audio: {_e}");
                        if !s.quit.load(Ordering::Acquire) {
                            WaitForSingleObject(HANDLE(wake as _), 2000);
                        }
                    }
                }
            })
            .ok();
        Ok(Self { shared, wake, thread })
    }
    fn nudge(&self) {
        self.shared.dirty.store(true, Ordering::Release);
        unsafe {
            let _ = SetEvent(HANDLE(self.wake as _));
        }
    }
    pub fn set(&self, params: Vec<Params>) {
        *self.shared.params.lock().unwrap() = params;
        self.nudge();
    }
    /// The programs to play and the channel for each. New ones are opened in the background.
    pub fn route(&self, routes: Vec<(u32, usize)>) {
        let mut now = self.shared.routes.lock().unwrap();
        if *now == routes {
            return;
        }
        for (pid, _) in routes.iter().filter(|r| !now.iter().any(|n| n.0 == r.0)) {
            let (s, pid, wake) = (self.shared.clone(), *pid, self.wake);
            std::thread::spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                match open_program(pid, HANDLE(wake as _)) {
                    Ok(tap) => {
                        s.opened.lock().unwrap().push(tap);
                        s.dirty.store(true, Ordering::Release);
                    }
                    // forget it, so the next scan tries again
                    Err(_e) => s.routes.lock().unwrap().retain(|r| r.0 != pid),
                }
            });
        }
        *now = routes;
        drop(now);
        self.nudge();
    }
    /// Milliseconds from a program's sound leaving Windows to the headset, and whether the output is exclusive.
    pub fn delay(&self) -> Option<(f32, bool)> {
        let d = self.shared.delay.load(Ordering::Relaxed);
        (d > 0).then(|| (d as f32 / 10.0, self.shared.exclusive.load(Ordering::Relaxed)))
    }
    /// Highest level per channel since the last call, 0..1.
    pub fn peaks(&self) -> [f32; CHANNELS] {
        std::array::from_fn(|i| f32::from_bits(self.shared.peaks[i].swap(0, Ordering::Relaxed)))
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shared.quit.store(true, Ordering::Release);
        self.nudge();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // the wake event stays open on purpose: a program may still be opening with it in the background
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct Opened(usize);
impl IActivateAudioInterfaceCompletionHandler_Impl for Opened_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        unsafe { SetEvent(HANDLE(self.0 as _)) }
    }
}
impl IAgileObject_Impl for Opened_Impl {}

const STEREO_48K: WAVEFORMATEX =
    WAVEFORMATEX { wFormatTag: 3, nChannels: 2, nSamplesPerSec: 48_000, nAvgBytesPerSec: 384_000, nBlockAlign: 8, wBitsPerSample: 32, cbSize: 0 };

/// Records one program and its child processes, whatever device they play to. Needs Windows 10 2004.
unsafe fn open_program(pid: u32, wake: HANDLE) -> Result<Tap> {
    unsafe {
        let mut p = AUDIOCLIENT_ACTIVATION_PARAMS { ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, ..Default::default() };
        p.Anonymous.ProcessLoopbackParams =
            AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS { TargetProcessId: pid, ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE };
        // the variant only points at `p`, so it must not free it
        let mut v = std::mem::ManuallyDrop::new(PROPVARIANT::default());
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_BLOB;
        inner.Anonymous.blob = BLOB { cbSize: size_of_val(&p) as u32, pBlobData: (&raw mut p).cast() };
        let done = CreateEventW(None, false, false, None)?;
        let handler: IActivateAudioInterfaceCompletionHandler = Opened(done.0 as usize).into();
        let op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*v), &handler)?;
        if WaitForSingleObject(done, 5000) != WAIT_OBJECT_0 {
            // leak the event: the handler may still use it
            return Err(ERROR_TIMEOUT.into());
        }
        let _ = CloseHandle(done);
        let (mut hr, mut unk) = (HRESULT(0), None);
        op.GetActivateResult(&mut hr, &mut unk)?;
        hr.ok()?;
        let client: IAudioClient = unk.ok_or(E_POINTER)?.cast()?;
        let flags =
            AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 400_000, 0, &STEREO_48K, None)?;
        client.SetEventHandle(wake)?;
        let capture = client.GetService()?;
        client.Start()?;
        Ok(Tap { pid, client, capture })
    }
}

/// Fractional-delay filter table: a windowed sinc long enough to double the rate and stay flat past 20 kHz.
struct Sinc(Vec<[f32; TAPS]>);
const TAPS: usize = 48;
const PHASES: usize = 256;
impl Sinc {
    fn new() -> Self {
        use std::f64::consts::PI;
        Self(
            (0..=PHASES)
                .map(|p| {
                    std::array::from_fn(|t| {
                        let x = t as f64 - (TAPS / 2 - 1) as f64 - p as f64 / PHASES as f64;
                        let sinc = if x.abs() < 1e-9 { 1.0 } else { (PI * x).sin() / (PI * x) };
                        let n = x / (TAPS / 2) as f64;
                        (sinc * (0.5 + 0.5 * (PI * n.clamp(-1.0, 1.0)).cos())) as f32
                    })
                })
                .collect(),
        )
    }
}

/// Buffers one program and plays it at the output's clock.
struct Lane {
    margin: usize,
    /// Output frames since this lane ran dry.
    dry: u32,
    /// How often data came late. The first times are forgiven: the start of a stream is always uneven.
    late: u32,
    ring: VecDeque<[f32; 2]>,
    pos: f64,
    fill: f64,
    goal: f64,
    blocks: u32,
    playing: bool,
}
impl Lane {
    fn new(margin: usize) -> Self {
        Self { margin, dry: u32::MAX, late: 0, ring: VecDeque::new(), pos: 0.0, fill: 0.0, goal: 0.0, blocks: 0, playing: false }
    }

    /// Adds this lane to `out`. Returns false when it has nothing to play.
    fn mix_into(&mut self, out: &mut [[f32; 2]], sinc: &Sinc) -> bool {
        let need = (out.len() as f64 * RATIO) as usize;
        if !self.playing {
            self.dry = self.dry.saturating_add(out.len() as u32);
            // full again within about 100 ms: the data was late. Longer means the program had stopped
            if self.dry <= 9600 && self.ring.len() >= need {
                self.late += 1;
                if self.late > 2 {
                    self.margin = (self.margin * 3 / 2).min(MAX_MARGIN);
                }
                self.dry = u32::MAX;
            }
            if self.ring.len() < need + self.margin {
                return false;
            }
            self.ring.drain(..self.ring.len() - need - self.margin);
            (self.playing, self.pos, self.fill, self.blocks) = (true, 0.0, 0.0, 0);
        }
        if self.ring.len() > need + self.margin * 4 {
            self.ring.drain(..self.ring.len() - need - self.margin);
        }
        // two clocks never agree exactly: once the usual fill level is known, hold it by leaning the
        // read speed. Learning the level first avoids a slow pitch glide after every start.
        const LEARN: u32 = 64;
        let left = self.ring.len() as f64 - need as f64;
        self.blocks = self.blocks.saturating_add(1);
        let lean = if self.blocks <= LEARN {
            self.fill += left / LEARN as f64;
            self.goal = self.fill.clamp(self.margin as f64 * 0.5, self.margin as f64 * 2.0);
            0.0
        } else {
            self.fill += (left - self.fill) * 0.01;
            ((self.fill - self.goal) / self.margin as f64 * 0.002).clamp(-0.002, 0.002)
        };
        let step = RATIO * (1.0 + lean);
        let data = self.ring.make_contiguous();
        for o in out.iter_mut() {
            let i = self.pos as usize;
            let Some(win) = data.get(i..i + TAPS) else {
                // late or stopped: this lane starts again once it refills
                // late or stopped: this lane starts again once it refills
                self.dry = 0;
                self.ring.clear();
                self.playing = false;
                return true;
            };
            let ph = (self.pos - i as f64) * PHASES as f64;
            let (lo, hi, mix) = (&sinc.0[ph as usize], &sinc.0[ph as usize + 1], ph.fract() as f32);
            for t in 0..TAPS {
                let k = lo[t] + (hi[t] - lo[t]) * mix;
                o[0] += win[t][0] * k;
                o[1] += win[t][1] * k;
            }
            self.pos += step;
        }
        let used = (self.pos as usize).min(self.ring.len());
        self.ring.drain(..used);
        self.pos -= used as f64;
        true
    }
}

/// The margin a lane starts with: enough for the reads that happen between two packets, plus slack.
fn margin_for(need: usize) -> usize {
    PACKET.div_ceil(need) * need + TAPS + SLACK - need
}

/// Halves the rate for the exclusive output. Flat to 20 kHz, 0.4 ms long.
struct Half {
    taps: Vec<f32>,
    past: Vec<[f32; 2]>,
}
impl Half {
    const LEN: usize = 79;
    fn new() -> Self {
        use std::f64::consts::PI;
        let mid = (Self::LEN / 2) as f64;
        let mut taps: Vec<f64> = (0..Self::LEN)
            .map(|i| {
                let x = i as f64 - mid;
                let sinc = if x == 0.0 { 0.5 } else { (PI * x / 2.0).sin() / (PI * x) };
                let w = 2.0 * PI * i as f64 / (Self::LEN - 1) as f64;
                sinc * (0.42 - 0.5 * w.cos() + 0.08 * (2.0 * w).cos())
            })
            .collect();
        let sum: f64 = taps.iter().sum();
        taps.iter_mut().for_each(|t| *t /= sum);
        Self { taps: taps.into_iter().map(|t| t as f32).collect(), past: vec![[0.0; 2]; Self::LEN - 1] }
    }
    fn run(&mut self, x: &[[f32; 2]], mut put: impl FnMut([f32; 2])) {
        self.past.extend_from_slice(x);
        for at in (0..x.len()).step_by(2) {
            let mut acc = [0f32; 2];
            for (t, f) in self.taps.iter().zip(&self.past[at..]) {
                acc[0] += f[0] * t;
                acc[1] += f[1] * t;
            }
            put(acc);
        }
        self.past.drain(..x.len());
    }
}

struct Input {
    tap: Tap,
    channel: usize,
    lane: Lane,
    /// When the newest buffered frame left Windows, in 100 ns units.
    newest: u64,
}
impl Drop for Input {
    fn drop(&mut self) {
        unsafe {
            let _ = self.tap.client.Stop();
        }
    }
}

#[derive(Default)]
struct Strip {
    chain: Chain,
    leveler: Leveler,
    gain: f32,
    want: f32,
}

/// Everything between the recordings and the output buffer.
struct Mixer<'a> {
    s: &'a Shared,
    sinc: Sinc,
    limiter: Limiter,
    strips: [Strip; CHANNELS],
    inputs: Vec<Input>,
    lane: Vec<[f32; 2]>,
    playing: bool,
    loud: Instant,
    /// Margin for new lanes.
    margin: usize,
}

impl<'a> Mixer<'a> {
    fn new(s: &'a Shared, margin: usize) -> Self {
        s.dirty.store(true, Ordering::Release);
        s.delay.store(0, Ordering::Relaxed);
        Self {
            s,
            sinc: Sinc::new(),
            limiter: Limiter::default(),
            strips: Default::default(),
            inputs: vec![],
            lane: vec![],
            playing: false,
            loud: Instant::now(),
            margin,
        }
    }

    /// Takes over changed settings and routes, then empties every recording into its lane.
    fn collect(&mut self) {
        let s = self.s;
        if s.dirty.swap(false, Ordering::Acquire) {
            for (i, p) in self.strips.iter_mut().zip(s.params.lock().unwrap().iter()) {
                i.chain.set(p.bands.iter().copied());
                i.leveler.amount = p.level;
                i.want = p.gain;
            }
            let routes = s.routes.lock().unwrap().clone();
            let margin = self.margin;
            self.inputs.extend(s.opened.lock().unwrap().drain(..).map(|tap| Input { tap, channel: 0, lane: Lane::new(margin), newest: 0 }));
            self.inputs.retain_mut(|i| match routes.iter().find(|r| r.0 == i.tap.pid) {
                Some(r) => {
                    i.channel = r.1;
                    true
                }
                None => false,
            });
        }
        let (playing, loud) = (self.playing, &mut self.loud);
        self.inputs.retain_mut(|i| {
            // one program failing must not silence the others; the next scan opens it again
            let ok = unsafe { read(i, playing, loud) }.is_ok();
            if !ok {
                s.routes.lock().unwrap().retain(|r| r.0 != i.tap.pid);
            }
            ok
        });
    }

    /// `ahead` is how long, in ms, a frame written now waits before the headset gets it.
    fn render(&mut self, out: &mut [[f32; 2]], ahead: f64) {
        out.fill([0.0; 2]);
        self.lane.resize(out.len(), [0.0; 2]);
        let mut oldest = u64::MAX;
        for (c, strip) in self.strips.iter_mut().enumerate() {
            let buf = &mut self.lane[..];
            buf.fill([0.0; 2]);
            for i in self.inputs.iter_mut().filter(|i| i.channel == c) {
                let waiting = i.lane.ring.len() as u64 * 10_000_000 / 48_000;
                if i.lane.mix_into(buf, &self.sinc) && i.newest > 0 {
                    oldest = oldest.min(i.newest.saturating_sub(waiting));
                }
            }
            strip.chain.run(buf);
            strip.leveler.run(buf, 96);
            let mut peak = 0f32;
            for (m, x) in out.iter_mut().zip(buf.iter()) {
                strip.gain += (strip.want - strip.gain) * 0.002; // 5 ms glide, no zipper noise
                for k in 0..2 {
                    let y = x[k] * strip.gain;
                    peak = peak.max(y.abs());
                    m[k] += y;
                }
            }
            self.s.peaks[c].fetch_max(peak.to_bits(), Ordering::Relaxed); // positive floats order like their bits
        }
        self.limiter.run(out);
        if oldest != u64::MAX {
            // filters: half the interpolator, the limiter's look-ahead
            let filters = TAPS as f64 / 2.0 / 48.0 + crate::dsp::LOOK as f64 / 96.0;
            let ms = now_100ns().saturating_sub(oldest) as f64 / 1e4 + ahead + filters;
            let old = self.s.delay.load(Ordering::Relaxed) as f64 / 10.0;
            let smooth = if old == 0.0 { ms } else { old + (ms - old) * 0.02 };
            self.s.delay.store((smooth * 10.0).clamp(1.0, 9999.0) as u32, Ordering::Relaxed);
        }
    }

    fn waiting(&self) -> bool {
        self.inputs.iter().any(|i| !i.lane.ring.is_empty())
    }
    /// True once nothing was audible for a while: stopping the output lets the headset power off.
    fn idle(&self) -> bool {
        self.loud.elapsed() > IDLE
    }
    fn rest(&mut self) {
        self.playing = false;
        self.inputs.iter_mut().for_each(|i| i.lane = Lane::new(i.lane.margin));
    }
}

fn now_100ns() -> u64 {
    let (mut t, mut f) = (0i64, 0i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut t);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    (t as i128 * 10_000_000 / f.max(1) as i128) as u64
}

unsafe fn read(i: &mut Input, playing: bool, loud: &mut Instant) -> Result<()> {
    unsafe {
        while i.tap.capture.GetNextPacketSize()? > 0 {
            let (mut data, mut frames, mut flags, mut at) = (std::ptr::null_mut(), 0, 0, 0u64);
            i.tap.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut at))?;
            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || frames == 0;
            let got: &[[f32; 2]] = if silent { &[] } else { std::slice::from_raw_parts(data.cast(), frames as usize) };
            let heard = got.iter().flatten().any(|x| x.abs() > 1e-6);
            if heard {
                *loud = Instant::now();
            }
            if playing || heard {
                if silent {
                    i.lane.ring.extend(std::iter::repeat_n([0.0; 2], frames as usize));
                } else {
                    i.lane.ring.extend(got);
                }
                i.newest = if at == 0 { 0 } else { at + frames as u64 * 10_000_000 / 48_000 };
            }
            i.tap.capture.ReleaseBuffer(frames)?;
        }
        Ok(())
    }
}

/// Runs until the output must be reopened. Recordings end with it, so the routes are forgotten too and
/// the next scan opens every program again.
fn run(s: &Shared, wake: HANDLE, output: &str) -> Result<()> {
    let r = run_once(s, wake, output);
    s.routes.lock().unwrap().clear();
    s.opened.lock().unwrap().clear();
    r
}

fn run_once(s: &Shared, wake: HANDLE, output: &str) -> Result<()> {
    if s.exclusive.load(Ordering::Relaxed) {
        match run_exclusive(s, wake, output) {
            // another program holds the headset, or it cannot do this: share it instead
            Err(e) if [AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED, AUDCLNT_E_UNSUPPORTED_FORMAT].contains(&e.code()) => {
                s.exclusive.store(false, Ordering::Relaxed);
            }
            r => return r,
        }
    }
    run_shared(s, wake, output)
}

fn run_exclusive(s: &Shared, wake: HANDLE, output: &str) -> Result<()> {
    const RATE_OUT: u32 = 48_000;
    const PCM: windows::core::GUID = windows::core::GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
    unsafe {
        let device = crate::route::enumerator()?.GetDevice(&HSTRING::from(output))?;
        let format = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: 0xfffe,
                nChannels: 2,
                nSamplesPerSec: RATE_OUT,
                nAvgBytesPerSec: RATE_OUT * 6,
                nBlockAlign: 6,
                wBitsPerSample: 24,
                cbSize: 22,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 24 },
            dwChannelMask: 3,
            SubFormat: PCM,
        };
        let step = (s.period.load(Ordering::Relaxed) as usize).min(PERIODS.len() - 1);
        let period = PERIODS[step] as i64 * 10_000;
        let out: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        if let Err(e) = out.Initialize(AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, period, period, (&raw const format).cast(), None) {
            // a headset that wants longer buffers: try the next length at once
            if [AUDCLNT_E_INVALID_DEVICE_PERIOD, AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED].contains(&e.code()) && step + 1 < PERIODS.len() {
                s.period.store(step as u32 + 1, Ordering::Relaxed);
                return run_exclusive(s, wake, output);
            }
            return Err(e);
        }
        let ready = Event::new()?;
        out.SetEventHandle(ready.0)?;
        let render: IAudioRenderClient = out.GetService()?;
        let n = out.GetBufferSize()?;
        let ms = n as f64 / 48.0;
        let mut m = Mixer::new(s, margin_for(n as usize));
        let mut half = Half::new();
        let mut mix = vec![[0f32; 2]; n as usize * 2];
        let (mut last, mut missed, mut since) = (Instant::now(), 0, Instant::now());
        loop {
            // the output comes first in the list, so it wins when both are ready
            let w = WaitForMultipleObjects(&[ready.0, wake], false, 1000);
            if w == WAIT_FAILED {
                return Err(windows::core::Error::from_thread());
            }
            if s.quit.load(Ordering::Acquire) {
                let _ = out.Stop();
                return Ok(());
            }
            m.collect();
            if !m.playing {
                if m.waiting() {
                    render.GetBuffer(n)?;
                    render.ReleaseBuffer(n, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
                    out.Start()?;
                    m.playing = true;
                    last = Instant::now();
                }
                continue;
            }
            if w != WAIT_OBJECT_0 {
                if w == WAIT_TIMEOUT {
                    return Err(AUDCLNT_E_DEVICE_INVALIDATED.into()); // the headset stopped asking for sound
                }
                continue;
            }
            // two whole periods without a turn means the headset ran out
            if last.elapsed().as_secs_f64() * 1e3 > 1.9 * ms {
                if since.elapsed() > Duration::from_secs(60) {
                    (missed, since) = (0, Instant::now());
                }
                missed += 1;
                if missed > 3 && step + 1 < PERIODS.len() {
                    s.period.store(step as u32 + 1, Ordering::Relaxed);
                    let _ = out.Stop();
                    return Ok(());
                }
            }
            last = Instant::now();
            m.render(&mut mix, 2.0 * ms + Half::LEN as f64 / 2.0 / 96.0);
            let dst = std::slice::from_raw_parts_mut(render.GetBuffer(n)?, n as usize * 6);
            let mut bytes = dst.as_chunks_mut::<3>().0.iter_mut();
            half.run(&mix, |f| {
                for x in f {
                    let v = (x * 8_388_607.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
                    if let Some(b) = bytes.next() {
                        b.copy_from_slice(&v.to_le_bytes()[..3]);
                    }
                }
            });
            render.ReleaseBuffer(n, 0)?;
            if m.idle() {
                out.Stop()?;
                out.Reset()?;
                m.rest();
            }
        }
    }
}

fn run_shared(s: &Shared, wake: HANDLE, output: &str) -> Result<()> {
    unsafe {
        let out: IAudioClient = crate::route::enumerator()?.GetDevice(&HSTRING::from(output))?.Activate(CLSCTX_ALL, None)?;
        let rate = RATE as u32;
        let format = WAVEFORMATEX { nSamplesPerSec: rate, nAvgBytesPerSec: rate * 8, ..STEREO_48K };
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        out.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 400_000, 0, &format, None)?;
        // programs and output share one event, so ten programs cost no more wake-ups than one
        out.SetEventHandle(wake)?;
        let render: IAudioRenderClient = out.GetService()?;
        let size = out.GetBufferSize()?;
        let mut m = Mixer::new(s, 288);
        let mut mix = vec![[0f32; 2]; size as usize];
        loop {
            if WaitForSingleObject(wake, 1000) == WAIT_FAILED {
                return Err(windows::core::Error::from_thread());
            }
            if s.quit.load(Ordering::Acquire) {
                let _ = out.Stop();
                return Ok(());
            }
            m.collect();
            if !m.playing {
                if m.waiting() {
                    // start on silence so the first real block is not late
                    let free = (size - out.GetCurrentPadding()?).min(QUEUE);
                    render.GetBuffer(free)?;
                    render.ReleaseBuffer(free, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
                    out.Start()?;
                    m.playing = true;
                }
                continue;
            }
            // top up to QUEUE, not to the whole buffer: this is what sets the latency
            let queued = out.GetCurrentPadding()?;
            let n = QUEUE.min(size).saturating_sub(queued) as usize & !1;
            if n < 240 {
                continue;
            }
            // Windows' mixer adds a period of its own and one in the driver
            m.render(&mut mix[..n], queued as f64 / 96.0 + 20.0);
            let dst = render.GetBuffer(n as u32)?;
            std::ptr::copy_nonoverlapping(mix.as_ptr(), dst.cast(), n);
            render.ReleaseBuffer(n as u32, 0)?;
            if m.idle() {
                out.Stop()?;
                out.Reset()?;
                m.rest();
            }
        }
    }
}

struct Event(HANDLE);
impl Event {
    fn new() -> Result<Self> {
        unsafe { Ok(Self(CreateEventW(None, false, false, None)?)) }
    }
}
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const MARGIN: usize = 288;

    /// Feeds a sine in uneven packets from a clock 200 ppm fast; returns the settled output.
    fn play(freq: f64) -> (Vec<f32>, usize, usize) {
        let (sinc, mut lane, mut out) = (Sinc::new(), Lane::new(MARGIN), vec![]);
        let (mut fed, mut t) = (0f64, 0u64);
        let (mut lo, mut hi) = (usize::MAX, 0);
        for block in 0..6000 {
            fed += if block % 2 == 0 { 0.0 } else { 960.0 * 1.0002 };
            while (t as f64) < fed {
                lane.ring.push_back([(t as f64 * std::f64::consts::TAU * freq / 48_000.0).sin() as f32; 2]);
                t += 1;
            }
            let mut b = vec![[0f32; 2]; 960];
            lane.mix_into(&mut b, &sinc);
            if block > 3000 {
                (lo, hi) = (lo.min(lane.ring.len()), hi.max(lane.ring.len()));
            }
            if block > 5000 {
                assert!(lane.playing, "ran dry");
                out.extend(b.iter().map(|f| f[0]));
            }
        }
        (out, lo, hi)
    }

    #[test]
    fn lane_follows_a_drifting_clock_without_distortion() {
        let (out, lo, hi) = play(500.0);
        assert!(lo > TAPS && hi < MAX_MARGIN * 3, "fill {lo}..{hi}");
        // a clean sine obeys x[n+1] + x[n-1] = 2 cos(w) x[n]; fit w, then measure what is left
        let (mut num, mut den) = (0f64, 0f64);
        for w in out.windows(3) {
            num += (w[0] + w[2]) as f64 * w[1] as f64;
            den += (w[1] as f64).powi(2);
        }
        let worst = out.windows(3).map(|w| ((w[0] + w[2]) as f64 - num / den * w[1] as f64).abs()).fold(0.0, f64::max);
        assert!(worst < 1e-3, "residual {worst}");
    }

    #[test]
    fn doubling_the_rate_keeps_the_whole_audible_range() {
        for freq in [100.0, 10_000.0, 19_000.0, 20_000.0] {
            let (out, ..) = play(freq);
            let rms = (out.iter().map(|x| (*x as f64).powi(2)).sum::<f64>() / out.len() as f64).sqrt();
            let db = 20.0 * (rms * 2f64.sqrt()).log10();
            assert!(db.abs() < 0.05, "{freq} Hz: {db} dB");
        }
    }

    #[test]
    fn only_late_data_widens_the_buffer() {
        let (sinc, mut lane) = (Sinc::new(), Lane::new(MARGIN));
        let mut b = vec![[0f32; 2]; 960];
        let feed = |lane: &mut Lane, n| lane.ring.extend(std::iter::repeat_n([0.5; 2], n));
        assert!(!lane.mix_into(&mut b, &sinc));
        // plays for `blocks`, runs dry, waits `gap` blocks, then the program continues
        let mut run = |lane: &mut Lane, blocks, gap| {
            feed(lane, 1100);
            for _ in 0..blocks {
                feed(lane, 480);
                assert!(lane.mix_into(&mut b, &sinc));
            }
            while lane.playing {
                lane.mix_into(&mut b, &sinc);
            }
            assert!(lane.ring.is_empty());
            for _ in 0..gap {
                assert!(!lane.mix_into(&mut b, &sinc));
            }
            feed(lane, 2000);
            assert!(lane.mix_into(&mut b, &sinc));
        };
        for _ in 0..5 {
            run(&mut lane, 100, 50);
        }
        assert_eq!(lane.margin, MARGIN, "a program that stops must not add delay");
        run(&mut lane, 10, 2);
        run(&mut lane, 10, 2);
        assert_eq!(lane.margin, MARGIN, "nor must an uneven start");
        run(&mut lane, 100, 2);
        assert_eq!(lane.margin, MARGIN * 3 / 2, "data that keeps coming late does");
    }

    /// Any packet pattern: no panic, and the buffer stays bounded.
    #[test]
    fn lane_survives_random_delivery() {
        let (sinc, mut lane, mut seed) = (Sinc::new(), Lane::new(MARGIN), 1u32);
        for _ in 0..20_000 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let n = [0, 0, 480, 480, 960, 3000][(seed >> 16) as usize % 6];
            lane.ring.extend(std::iter::repeat_n([0.1; 2], n));
            let mut b = vec![[0f32; 2]; 240 + (seed >> 8) as usize % 1000 / 2 * 2];
            lane.mix_into(&mut b, &sinc);
            assert!(lane.ring.len() < 20_000 && b.iter().all(|f| f[0].abs() < 0.2));
        }
    }

    /// The exclusive path: 3 ms reads between 10 ms packets, then half the rate, must stay gapless and flat.
    #[test]
    fn exclusive_path_is_gapless_and_flat() {
        for freq in [100.0, 1000.0, 15_000.0, 20_000.0] {
            let (sinc, mut lane, mut half, mut out) = (Sinc::new(), Lane::new(margin_for(144)), Half::new(), vec![]);
            let mut t = 0u64;
            for tick in 0..30_000u64 {
                // one millisecond per tick; every third packet is up to 1 ms late
                if tick % 10 == u64::from(tick / 10 % 3 == 0) {
                    for _ in 0..PACKET {
                        lane.ring.push_back([(t as f64 * std::f64::consts::TAU * freq / 48_000.0).sin() as f32; 2]);
                        t += 1;
                    }
                }
                if tick % 3 == 0 {
                    let mut b = vec![[0f32; 2]; 288];
                    lane.mix_into(&mut b, &sinc);
                    assert!(tick < 100 || lane.playing, "gap at {tick} ms");
                    half.run(&b, |f| out.push(f[0] as f64));
                }
            }
            let tail = &out[out.len() - 48_000..];
            let db = 20.0 * ((tail.iter().map(|x| x * x).sum::<f64>() / tail.len() as f64).sqrt() * 2f64.sqrt()).log10();
            assert!(db.abs() < 0.05 && lane.margin == margin_for(144), "{freq} Hz: {db} dB, margin {}", lane.margin);
        }
    }
}
