//! The audio engine. One thread per graph: capture N devices, filter, mix, play to one device.
//! Everything runs as 96 kHz stereo float; Windows converts at both ends.
use crate::dsp::{Band, Chain, Leveler, Limiter, RATE};
use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use std::time::{Duration, Instant};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::*;
use windows::core::{HSTRING, Result, w};

/// Frames left in each input after a read: 12.5 ms, enough to cover one late 10 ms packet.
const MARGIN: usize = 1200;
/// Frames queued on the output: one 10 ms period plus 5 ms for scheduling.
const QUEUE: u32 = 1440;
const IDLE: Duration = Duration::from_secs(10);

/// What the audio thread applies to one input.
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

#[derive(Clone, PartialEq, Debug)]
pub struct Source {
    pub device: String,
    pub loopback: bool,
}

#[derive(Default)]
struct Shared {
    params: Mutex<Vec<Params>>,
    dirty: AtomicBool,
    quit: AtomicBool,
    peaks: Vec<AtomicU32>,
    running: AtomicBool,
}

/// A running graph. Dropping it stops the audio.
pub struct Graph {
    shared: Arc<Shared>,
    wake: usize,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Graph {
    pub fn start(sources: Vec<Source>, output: String, params: Vec<Params>) -> Result<Self> {
        let wake = unsafe { CreateEventW(None, false, false, None)? }.0 as usize;
        let shared = Arc::new(Shared {
            params: Mutex::new(params),
            dirty: true.into(),
            peaks: sources.iter().map(|_| AtomicU32::new(0)).collect(),
            ..Default::default()
        });
        let s = shared.clone();
        let thread = std::thread::Builder::new()
            .name("audio".into())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let mut task = 0;
                let _ = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task);
                while !s.quit.load(Ordering::Acquire) {
                    // an error means a device went away: wait for a nudge or retry
                    if let Err(_e) = run(&s, HANDLE(wake as _), &sources, &output) {
                        #[cfg(debug_assertions)]
                        eprintln!("audio: {_e}");
                        s.running.store(false, Ordering::Relaxed);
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
        unsafe {
            let _ = SetEvent(HANDLE(self.wake as _));
        }
    }
    pub fn set(&self, params: Vec<Params>) {
        *self.shared.params.lock().unwrap() = params;
        self.shared.dirty.store(true, Ordering::Release);
        self.nudge();
    }
    /// Highest level per input since the last call, 0..1.
    pub fn peaks(&self) -> Vec<f32> {
        self.shared.peaks.iter().map(|p| f32::from_bits(p.swap(0, Ordering::Relaxed))).collect()
    }
}

impl Drop for Graph {
    fn drop(&mut self) {
        self.shared.quit.store(true, Ordering::Release);
        self.nudge();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        unsafe {
            let _ = CloseHandle(HANDLE(self.wake as _));
        }
    }
}

pub fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

/// Active endpoints as (id, name).
pub fn devices(flow: EDataFlow) -> Result<Vec<(String, String)>> {
    unsafe {
        let all = enumerator()?.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
        (0..all.GetCount()?)
            .map(|i| {
                let d = all.Item(i)?;
                let id = d.GetId()?;
                let name = d.OpenPropertyStore(STGM_READ)?.GetValue(&PKEY_Device_FriendlyName)?.to_string();
                let r = (id.to_string().unwrap_or_default(), name);
                CoTaskMemFree(Some(id.0 as _));
                Ok(r)
            })
            .collect()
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

/// Opens a device at 96 kHz float: stereo for output, the device's own channel count for input.
unsafe fn open(device: &str, flags: u32, output: bool) -> Result<(IAudioClient, Event, usize)> {
    unsafe {
        let client: IAudioClient = enumerator()?.GetDevice(&HSTRING::from(device))?.Activate(CLSCTX_ALL, None)?;
        let rate = RATE as u32;
        let stereo =
            WAVEFORMATEX { wFormatTag: 3, nChannels: 2, nSamplesPerSec: rate, nAvgBytesPerSec: rate * 8, nBlockAlign: 8, wBitsPerSample: 32, cbSize: 0 };
        let mixer = client.GetMixFormat()?; // always 32-bit float
        (*mixer).nSamplesPerSec = rate;
        (*mixer).nAvgBytesPerSec = rate * (*mixer).nBlockAlign as u32;
        let channels = if output { 2 } else { (*mixer).nChannels as usize };
        let flags = flags | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        let opened = client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 400_000, 0, if output { &stereo } else { mixer }, None);
        CoTaskMemFree(Some(mixer as _));
        opened?;
        let ev = Event::new()?;
        client.SetEventHandle(ev.0)?;
        Ok((client, ev, channels))
    }
}

/// Speaker layouts down to stereo with Sonar's measured weights. Windows' own downmix turns 7.1 devices down by 13.5 dB.
fn fold(f: &[f32]) -> [f32; 2] {
    match *f {
        [m] => [m, m],
        [l, r, c, lfe, bl, br, sl, sr] => [l + bl + sl + FOLD * (c + lfe), r + br + sr + FOLD * (c + lfe)],
        [l, r, ..] => [l, r],
        [] => [0.0; 2],
    }
}
const FOLD: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Fractional-delay filter table: 16-tap windowed sinc, so tiny clock corrections stay inaudible.
struct Sinc(Vec<[f32; TAPS]>);
const TAPS: usize = 16;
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

/// Buffers one input and plays it at the output's clock.
struct Lane {
    ring: VecDeque<[f32; 2]>,
    pos: f64,
    fill: f64,
    goal: f64,
    blocks: u32,
    playing: bool,
}
impl Lane {
    fn new() -> Self {
        Self { ring: VecDeque::with_capacity(MARGIN * 8), pos: 0.0, fill: 0.0, goal: 0.0, blocks: 0, playing: false }
    }

    fn read(&mut self, out: &mut [[f32; 2]], sinc: &Sinc) -> bool {
        if !self.playing {
            if self.ring.len() < out.len() + MARGIN {
                return false;
            }
            self.ring.drain(..self.ring.len() - out.len() - MARGIN);
            (self.playing, self.pos, self.fill, self.blocks) = (true, 0.0, 0.0, 0);
        }
        if self.ring.len() > out.len() + MARGIN * 4 {
            self.ring.drain(..self.ring.len() - out.len() - MARGIN);
        }
        // two devices never share a clock: once the usual fill level is known, hold it by leaning the
        // read speed. Learning the level first avoids a slow pitch glide after every start.
        const LEARN: u32 = 64;
        let left = self.ring.len() as f64 - out.len() as f64;
        self.blocks = self.blocks.saturating_add(1);
        let step = if self.blocks <= LEARN {
            self.fill += left / LEARN as f64;
            self.goal = self.fill.clamp(MARGIN as f64 * 0.5, MARGIN as f64 * 2.0);
            1.0
        } else {
            self.fill += (left - self.fill) * 0.01;
            1.0 + ((self.fill - self.goal) / MARGIN as f64 * 0.002).clamp(-0.002, 0.002)
        };
        let data = self.ring.make_contiguous();
        for o in out.iter_mut() {
            let i = self.pos as usize;
            let Some(win) = data.get(i..i + TAPS) else {
                // the source stopped: this lane starts again once it refills
                self.ring.clear();
                self.playing = false;
                break;
            };
            let ph = (self.pos - i as f64) * PHASES as f64;
            let (lo, hi, mix) = (&sinc.0[ph as usize], &sinc.0[ph as usize + 1], ph.fract() as f32);
            let mut acc = [0.0f32; 2];
            for t in 0..TAPS {
                let k = lo[t] + (hi[t] - lo[t]) * mix;
                acc[0] += win[t][0] * k;
                acc[1] += win[t][1] * k;
            }
            *o = acc;
            self.pos += step;
        }
        if self.playing {
            let used = self.pos as usize;
            self.ring.drain(..used.min(self.ring.len()));
            self.pos -= used as f64;
        }
        true
    }
}

struct Input {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    ready: Event,
    channels: usize,
    lane: Lane,
    chain: Chain,
    leveler: Leveler,
    gain: f32,
    want: f32,
}

fn run(s: &Shared, wake: HANDLE, sources: &[Source], output: &str) -> Result<()> {
    unsafe {
        let mut inputs = Vec::new();
        for src in sources {
            let (client, ready, channels) = open(&src.device, if src.loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 }, false)?;
            inputs.push(Input {
                capture: client.GetService()?,
                client,
                ready,
                channels,
                lane: Lane::new(),
                chain: Chain::default(),
                leveler: Leveler::default(),
                gain: 1.0,
                want: 1.0,
            });
        }
        let (out, out_ready, _) = open(output, 0, true)?;
        let render: IAudioRenderClient = out.GetService()?;
        let size = out.GetBufferSize()?;
        let mut handles = vec![wake, out_ready.0];
        handles.extend(inputs.iter().map(|i| i.ready.0));
        for i in &inputs {
            i.client.Start()?;
        }

        let sinc = Sinc::new();
        let mut limiter = Limiter::default();
        let (mut lane, mut mix) = (vec![[0f32; 2]; size as usize], vec![[0f32; 2]; size as usize]);
        let mut playing = false;
        let mut loud = Instant::now();
        s.dirty.store(true, Ordering::Release);
        loop {
            let wait = WaitForMultipleObjects(&handles, false, if playing { 1000 } else { INFINITE });
            if wait == WAIT_FAILED {
                return Err(windows::core::Error::from_thread());
            }
            if s.quit.load(Ordering::Acquire) {
                let _ = out.Stop();
                return Ok(());
            }
            if s.dirty.swap(false, Ordering::Acquire) {
                for (i, p) in inputs.iter_mut().zip(s.params.lock().unwrap().iter()) {
                    i.chain.set(p.bands.iter().copied());
                    i.leveler.amount = p.level;
                    i.want = p.gain;
                }
            }
            for (n, i) in inputs.iter_mut().enumerate() {
                while i.capture.GetNextPacketSize()? > 0 {
                    let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                    i.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                    let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                    let got: &[f32] = if silent || frames == 0 { &[] } else { std::slice::from_raw_parts(data.cast(), frames as usize * i.channels) };
                    let peak = got.iter().fold(0f32, |m, x| m.max(x.abs()));
                    if peak > 1e-6 {
                        loud = Instant::now();
                        s.peaks[n].fetch_max(peak.to_bits(), Ordering::Relaxed); // positive floats order like their bits
                    }
                    if playing || peak > 1e-6 {
                        if got.is_empty() {
                            i.lane.ring.extend(std::iter::repeat_n([0.0; 2], frames as usize));
                        } else {
                            i.lane.ring.extend(got.chunks_exact(i.channels).map(fold));
                        }
                    }
                    i.capture.ReleaseBuffer(frames)?;
                }
            }
            if !playing {
                if inputs.iter().all(|i| i.lane.ring.is_empty()) {
                    continue;
                }
                // start on silence so the first real block is not late
                let free = size - out.GetCurrentPadding()?;
                render.GetBuffer(free.min(QUEUE))?;
                render.ReleaseBuffer(free.min(QUEUE), AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
                out.Start()?;
                playing = true;
                s.running.store(true, Ordering::Relaxed);
                continue;
            }
            // top up to QUEUE, not to the whole buffer: this is what sets the latency
            let n = QUEUE.min(size).saturating_sub(out.GetCurrentPadding()?) as usize;
            if n < 240 {
                continue;
            }
            mix[..n].fill([0.0; 2]);
            for i in &mut inputs {
                let buf = &mut lane[..n];
                buf.fill([0.0; 2]);
                if !i.lane.read(buf, &sinc) {
                    continue;
                }
                i.chain.run(buf);
                i.leveler.run(buf);
                for (m, x) in mix.iter_mut().zip(buf.iter()) {
                    i.gain += (i.want - i.gain) * 0.002; // 5 ms glide, no zipper noise
                    m[0] += x[0] * i.gain;
                    m[1] += x[1] * i.gain;
                }
            }
            limiter.run(&mut mix[..n]);
            let dst = render.GetBuffer(n as u32)?;
            std::ptr::copy_nonoverlapping(mix.as_ptr(), dst.cast(), n);
            render.ReleaseBuffer(n as u32, 0)?;
            if loud.elapsed() > IDLE {
                // nothing audible: stop the output so we use no CPU and the headset can power off
                out.Stop()?;
                out.Reset()?;
                for i in &mut inputs {
                    i.lane = Lane::new();
                }
                playing = false;
                s.running.store(false, Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lane fed by a clock 200 ppm fast must neither run dry nor grow, and must not distort.
    #[test]
    fn lane_follows_a_drifting_clock() {
        let (sinc, mut lane, mut out) = (Sinc::new(), Lane::new(), vec![]);
        let (mut fed, mut t) = (0f64, 0u64);
        let (mut lo, mut hi) = (usize::MAX, 0);
        for block in 0..6000 {
            // packets arrive unevenly: nothing one period, two the next
            fed += if block % 2 == 0 { 0.0 } else { 1920.0 * 1.0002 };
            while (t as f64) < fed {
                lane.ring.push_back([(t as f64 * 0.065).sin() as f32; 2]);
                t += 1;
            }
            let mut b = vec![[0f32; 2]; 960];
            lane.read(&mut b, &sinc);
            if block > 3000 {
                lo = lo.min(lane.ring.len());
                hi = hi.max(lane.ring.len());
            }
            if block > 5000 {
                assert!(lane.playing, "ran dry");
                out.extend(b);
            }
        }
        assert!(lane.playing && lo > TAPS && hi < MARGIN * 3, "fill {lo}..{hi}");
        // a clean sine obeys x[n+1] + x[n-1] = 2 cos(w) x[n]; fit w, then measure what is left
        let (mut num, mut den) = (0f64, 0f64);
        for w in out.windows(3) {
            num += (w[0][0] + w[2][0]) as f64 * w[1][0] as f64;
            den += (w[1][0] as f64).powi(2);
        }
        let c = num / den;
        let worst = out.windows(3).map(|w| ((w[0][0] + w[2][0]) as f64 - c * w[1][0] as f64).abs()).fold(0.0, f64::max);
        assert!(worst < 1e-3, "residual {worst}");
    }

    #[test]
    fn lane_stops_cleanly_and_restarts() {
        let (sinc, mut lane) = (Sinc::new(), Lane::new());
        let mut b = vec![[1f32; 2]; 960];
        assert!(!lane.read(&mut b, &sinc));
        lane.ring.extend(std::iter::repeat_n([0.5; 2], 2200));
        assert!(lane.read(&mut b, &sinc) && lane.playing);
        while lane.playing {
            lane.read(&mut b, &sinc);
        }
        assert!(lane.ring.is_empty());
        lane.ring.extend(std::iter::repeat_n([0.5; 2], 2200));
        assert!(lane.read(&mut b, &sinc));
    }
}
