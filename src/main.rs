mod dsp;
mod hid;

fn main() {
    // read-only headset check: prints state changes for two seconds
    let h = hid::Headset::start(|s| println!("{s:?}")).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(2));
    drop(h);
}
