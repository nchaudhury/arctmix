mod audio;
mod config;
mod dsp;
mod hid;
mod route;
mod sonar;

fn main() {
    unsafe { let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED); }
    let d = sonar::Devices::find().unwrap().unwrap();
    for a in route::apps(&d.channels) { println!("{a:?} stored={:?}", route::app_device(a.pid)); }
    println!("mic in use: {}", route::in_use(d.mic_out.as_deref().unwrap()));
}
