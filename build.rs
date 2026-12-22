fn main() {
    println!("cargo:rerun-if-changed=assets/arctis.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/arctis.ico").set("ProductName", "Arctis").set("FileDescription", "Arctis");
    if let Err(e) = res.compile() {
        // a missing resource compiler only costs the exe its icon, except in a release build on CI
        assert!(std::env::var_os("CI").is_none(), "{e}");
        println!("cargo:warning=no exe icon: {e}");
    }
}
