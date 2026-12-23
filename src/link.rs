//! The memory the app and the audio plug-in share: a small mapped file next to the plug-in, because Windows' audio
//! engine may not create named memory. The app writes the settings and tells each stream its channel. Any program
//! of the logged-in user can write here, so the plug-in checks every number. Compiled into both sides.
use crate::dsp::Coef;
use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::*, fence};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::*;
use windows::core::Result;

/// Below Program Files, where only an administrator can swap the file that Windows' audio engine loads.
pub fn folder() -> PathBuf {
    PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or(r"C:\Program Files".into())).join("ArctMix")
}
/// Ends in a version: a changed layout needs a new name. Additions at the end do not: older plug-ins never look there.
pub fn path() -> PathBuf {
    folder().join("link1.bin")
}
pub const FILTERS: usize = 13;
pub const STREAMS: usize = 64;
/// Blocks of history per stream.
pub const PEAKS: usize = 32;
/// The microphone's number among the settings, after the four channels.
pub const MIC: usize = 4;
/// A stream whose program is not known yet.
pub const NONE: u32 = u32::MAX;
/// Without a sign of life from the app for this long, sound passes through untouched.
const DEAD_MS: u64 = 5000;

#[repr(C)]
pub struct Channel {
    /// Odd while the app is writing.
    seq: AtomicU32,
    gain: AtomicU32,
    level: AtomicU32,
    /// Highest level since the app last looked, as f32 bits.
    pub peak: AtomicU32,
    coefs: [[AtomicU64; 5]; FILTERS],
}

#[repr(C)]
pub struct Stream {
    /// Process id of the audio engine that uses this slot, 0 when free.
    pub owner: AtomicU32,
    /// Changes whenever the slot goes to another stream.
    pub turn: AtomicU32,
    pub channel: AtomicU32,
    /// Number of blocks so far. Block n left the peak of what the plug-in made of it in `peaks[n % PEAKS]`.
    pub blocks: AtomicU32,
    pub peaks: [AtomicU32; PEAKS],
}

#[repr(C)]
pub struct Link {
    /// The app's last sign of life, in GetTickCount64 time.
    pub alive: AtomicU64,
    /// Sample rate the filters are made for.
    pub rate: AtomicU32,
    /// Channel for streams whose program is not known yet.
    pub fallback: AtomicU32,
    pub channels: [Channel; MIC],
    pub streams: [Stream; STREAMS],
    // plug-ins up to version 0 end here
    pub mic: Channel,
    /// Sample rate the microphone's filters are made for, 0 while there is no microphone.
    pub mic_rate: AtomicU32,
}
const _: () = assert!(std::mem::offset_of!(Link, mic) == 11_376, "older plug-ins would read the wrong place");

/// What a stream does to its sound.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Setting {
    pub coefs: [Coef; FILTERS],
    pub gain: f32,
    pub level: f32,
}
impl Setting {
    pub const PLAIN: Self = Self { coefs: [Coef::FLAT; FILTERS], gain: 1.0, level: 0.0 };

    fn safe(&self) -> bool {
        // 24 dB is more than fader, boost and ChatMix can ask for
        (0.0..=16.0).contains(&self.gain) && (0.0..=1.0).contains(&self.level) && self.coefs.iter().all(Coef::stable)
    }
}

impl Channel {
    pub fn write(&self, s: &Setting) {
        let seq = self.seq.load(Relaxed) | 1;
        self.seq.store(seq, Relaxed);
        fence(Release);
        self.gain.store(s.gain.to_bits(), Relaxed);
        self.level.store(s.level.to_bits(), Relaxed);
        for (to, c) in self.coefs.iter().zip(&s.coefs) {
            for (to, x) in to.iter().zip([c.b[0], c.b[1], c.b[2], c.a[0], c.a[1]]) {
                to.store(x.to_bits(), Relaxed);
            }
        }
        self.seq.store(seq.wrapping_add(1), Release);
    }
    /// The settings and their version, unless they are being written, unsafe, or still version `seen`.
    pub fn read(&self, seen: Option<u32>) -> Option<(u32, Setting)> {
        let seq = self.seq.load(Acquire);
        if seq % 2 == 1 || seen == Some(seq) {
            return None;
        }
        let f = |x: &AtomicU32| f32::from_bits(x.load(Relaxed));
        let s = Setting {
            gain: f(&self.gain),
            level: f(&self.level),
            coefs: std::array::from_fn(|i| {
                let [b0, b1, b2, a0, a1] = std::array::from_fn(|k| f64::from_bits(self.coefs[i][k].load(Relaxed)));
                Coef { b: [b0, b1, b2], a: [a0, a1] }
            }),
        };
        fence(Acquire);
        (self.seq.load(Relaxed) == seq && s.safe()).then_some((seq, s))
    }
}

impl Link {
    /// The settings of a channel, or of the microphone.
    pub fn channel(&self, n: usize) -> Option<&Channel> {
        if n == MIC { Some(&self.mic) } else { self.channels.get(n) }
    }
    pub fn app_lives(&self, now: u64) -> bool {
        // the file outlives a restart of the PC, when the clock starts again at 0
        now.abs_diff(self.alive.load(Relaxed)) < DEAD_MS
    }

    /// Finds a slot for a new stream. Slots of an audio engine that is gone are taken over once no free one is left.
    pub fn claim(&self, me: u32) -> Option<&Stream> {
        let take = |from: fn(u32, u32) -> bool| {
            self.streams.iter().find(|s| {
                let old = s.owner.load(Relaxed);
                from(old, me) && s.owner.compare_exchange(old, me, AcqRel, Relaxed).is_ok()
            })
        };
        let s = take(|old, _| old == 0).or_else(|| take(|old, me| old != me))?;
        s.channel.store(NONE, Relaxed);
        s.peaks.iter().for_each(|p| p.store(0, Relaxed));
        s.turn.fetch_add(1, Release);
        Some(s)
    }
}

impl Stream {
    pub fn heard(&self, peak: f32) {
        let n = self.blocks.load(Relaxed);
        self.peaks[n as usize % PEAKS].store(peak.to_bits(), Relaxed);
        self.blocks.store(n.wrapping_add(1), Release);
    }
}

/// The mapped memory.
pub struct View(*const Link);
// everything inside is atomic
unsafe impl Send for View {}
unsafe impl Sync for View {}
impl View {
    pub fn open() -> Result<Self> {
        Self::map(&File::options().read(true).write(true).open(path())?)
    }
    /// Makes the file large enough if need be.
    pub fn map(file: &File) -> Result<Self> {
        unsafe {
            let section = CreateFileMappingW(HANDLE(file.as_raw_handle()), None, PAGE_READWRITE, 0, size_of::<Link>() as u32, None)?;
            let v = MapViewOfFile(section, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, size_of::<Link>());
            let r = if v.Value.is_null() { Err(windows::core::Error::from_thread()) } else { Ok(Self(v.Value.cast())) };
            let _ = CloseHandle(section);
            if let Ok(view) = &r {
                // the audio thread must never wait for the disk
                let _ = VirtualLock(view.0.cast(), size_of::<Link>());
            }
            r
        }
    }
}
impl std::ops::Deref for View {
    type Target = Link;
    fn deref(&self) -> &Link {
        unsafe { &*self.0 }
    }
}
impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.0 as _ });
        }
    }
}
