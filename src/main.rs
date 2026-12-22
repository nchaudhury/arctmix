mod audio;
mod dsp;
mod hid;
mod sonar;

use dsp::{Band, Kind::*};

fn main() {
    // engine check: `arctis engine <seconds>` with the user's EQ on Game and Media
    let secs: u64 = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(5);
    unsafe { let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED); }
    let eq = [(LowShelf, 100.0, 2.0, 0.5), (Peak, 370.0, 4.0, 1.815), (Peak, 950.0, -3.5, 1.0), (Peak, 1500.0, 2.0, 2.0), (Peak, 2500.0, -2.0, 1.5),
         (Peak, 4000.0, 2.0, 4.0), (HighShelf, 5300.0, 4.0, 0.5), (Peak, 7350.0, 5.0, 3.5), (Peak, 8500.0, -4.0, 5.0), (Peak, 10800.0, -8.0, 2.0)].map(|(k, f, g, q)| Band::new(k, f, g, q));
    let with = |bass| audio::Params { bands: eq.into_iter().chain(dsp::tone_bands([bass, 0.0, 0.0])).collect(), gain: 1.0 };
    let d = sonar::Devices::find().unwrap().expect("devices");
    println!("GG processes: {}", sonar::gg_processes().len());
    let take = sonar::Takeover::begin().unwrap();
    let g = audio::Graph::start(d.channels.iter().map(|c| audio::Source { device: c.clone(), loopback: true }).collect(), d.headphones,
        vec![with(2.0), Default::default(), with(3.0), Default::default()]).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(secs));
    println!("peaks {:?}", g.peaks());
    drop(g);
    drop(take);
}
