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
use windows::Win32::System::Threading::*;
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{HRESULT, HSTRING, Interface, Ref, Result, implement, w};

pub const CHANNELS: usize = 4;
/// Source frames consumed per output frame.
const RATIO: f64 = 48_000.0 / RATE;
/// Source frames left in each lane after a read: 6 ms to start with. A lane that runs dry widens its own
/// margin, so a PC that delivers late pays with a little delay instead of repeated clicks.
const MARGIN: usize = 288;
const MAX_MARGIN: usize = 1200;
/// Frames queued on the output: one 10 ms period plus 3 ms for scheduling.
const QUEUE: u32 = 1248;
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
}

/// The running engine. Dropping it stops the audio.
pub struct Engine {
    shared: Arc<Shared>,
    wake: usize,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Engine {
    pub fn start(output: String, params: Vec<Params>) -> Result<Self> {
        let wake = unsafe { CreateEventW(None, false, false, None)? }.0 as usize;
        let shared = Arc::new(Shared { params: Mutex::new(params), dirty: true.into(), ..Default::default() });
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
    /// Output blocks since this lane ran dry.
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
            self.dry = self.dry.saturating_add(1);
            // full again within about 100 ms: the data was late. Longer means the program had stopped
            if self.dry <= 10 && self.ring.len() >= need {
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

struct Input {
    tap: Tap,
    channel: usize,
    lane: Lane,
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

fn run(s: &Shared, wake: HANDLE, output: &str) -> Result<()> {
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

        let sinc = Sinc::new();
        let mut limiter = Limiter::default();
        let mut strips: [Strip; CHANNELS] = Default::default();
        let (mut buf, mut mix) = (vec![[0f32; 2]; size as usize], vec![[0f32; 2]; size as usize]);
        let mut inputs: Vec<Input> = vec![];
        let mut playing = false;
        let mut loud = Instant::now();
        s.dirty.store(true, Ordering::Release);
        loop {
            if WaitForSingleObject(wake, 1000) == WAIT_FAILED {
                return Err(windows::core::Error::from_thread());
            }
            if s.quit.load(Ordering::Acquire) {
                let _ = out.Stop();
                return Ok(());
            }
            if s.dirty.swap(false, Ordering::Acquire) {
                for (i, p) in strips.iter_mut().zip(s.params.lock().unwrap().iter()) {
                    i.chain.set(p.bands.iter().copied());
                    i.leveler.amount = p.level;
                    i.want = p.gain;
                }
                let routes = s.routes.lock().unwrap().clone();
                inputs.extend(s.opened.lock().unwrap().drain(..).map(|tap| Input { tap, channel: 0, lane: Lane::new(MARGIN) }));
                inputs.retain_mut(|i| match routes.iter().find(|r| r.0 == i.tap.pid) {
                    Some(r) => {
                        i.channel = r.1;
                        true
                    }
                    None => false,
                });
            }
            inputs.retain_mut(|i| {
                let mut read = || -> Result<()> {
                    while i.tap.capture.GetNextPacketSize()? > 0 {
                        let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                        i.tap.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                        let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || frames == 0;
                        let got: &[[f32; 2]] = if silent { &[] } else { std::slice::from_raw_parts(data.cast(), frames as usize) };
                        let heard = got.iter().flatten().any(|x| x.abs() > 1e-6);
                        if heard {
                            loud = Instant::now();
                        }
                        if playing || heard {
                            if silent {
                                i.lane.ring.extend(std::iter::repeat_n([0.0; 2], frames as usize));
                            } else {
                                i.lane.ring.extend(got);
                            }
                        }
                        i.tap.capture.ReleaseBuffer(frames)?;
                    }
                    Ok(())
                };
                // one program failing must not silence the others; the next scan opens it again
                let ok = read().is_ok();
                if !ok {
                    s.routes.lock().unwrap().retain(|r| r.0 != i.tap.pid);
                }
                ok
            });
            if !playing {
                if inputs.iter().all(|i| i.lane.ring.is_empty()) {
                    continue;
                }
                // start on silence so the first real block is not late
                let free = (size - out.GetCurrentPadding()?).min(QUEUE);
                render.GetBuffer(free)?;
                render.ReleaseBuffer(free, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
                out.Start()?;
                playing = true;
                continue;
            }
            // top up to QUEUE, not to the whole buffer: this is what sets the latency
            let n = QUEUE.min(size).saturating_sub(out.GetCurrentPadding()?) as usize & !1;
            if n < 240 {
                continue;
            }
            mix[..n].fill([0.0; 2]);
            for (c, strip) in strips.iter_mut().enumerate() {
                let buf = &mut buf[..n];
                buf.fill([0.0; 2]);
                for i in inputs.iter_mut().filter(|i| i.channel == c) {
                    i.lane.mix_into(buf, &sinc);
                }
                strip.chain.run(buf);
                strip.leveler.run(buf);
                let mut peak = 0f32;
                for (m, x) in mix.iter_mut().zip(buf.iter()) {
                    strip.gain += (strip.want - strip.gain) * 0.002; // 5 ms glide, no zipper noise
                    for k in 0..2 {
                        let y = x[k] * strip.gain;
                        peak = peak.max(y.abs());
                        m[k] += y;
                    }
                }
                s.peaks[c].fetch_max(peak.to_bits(), Ordering::Relaxed); // positive floats order like their bits
            }
            limiter.run(&mut mix[..n]);
            let dst = render.GetBuffer(n as u32)?;
            std::ptr::copy_nonoverlapping(mix.as_ptr(), dst.cast(), n);
            render.ReleaseBuffer(n as u32, 0)?;
            if loud.elapsed() > IDLE {
                // nothing audible: stop the output so the headset can power off
                out.Stop()?;
                out.Reset()?;
                inputs.iter_mut().for_each(|i| i.lane = Lane::new(i.lane.margin));
                playing = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
