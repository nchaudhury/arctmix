fn main() {
    // the audio plug-in travels inside the exe; build it first with `cargo build --release --manifest-path apo/Cargo.toml`
    const PLUGIN: &str = "apo/target/release/arctis_apo.dll";
    println!("cargo:rerun-if-changed={PLUGIN}");
    let plugin = std::fs::read(PLUGIN).unwrap_or_default();
    assert!(!plugin.is_empty() || std::env::var_os("ARCTIS_NEEDS_PLUGIN").is_none(), "{PLUGIN} is missing");
    std::fs::write(std::path::Path::new(&std::env::var_os("OUT_DIR").unwrap()).join("plugin.dll"), plugin).unwrap();

    println!("cargo:rerun-if-changed=assets/arctis.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/arctis.ico").set("ProductName", "Arctis").set("FileDescription", "Arctis");
    if let Err(e) = res.compile() {
        // a missing resource compiler only costs the exe its icon, except in a release build on CI
        assert!(std::env::var_os("CI").is_none(), "{e}");
        println!("cargo:warning=no exe icon: {e}");
    }
}
