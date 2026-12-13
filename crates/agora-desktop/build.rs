//! Gives the Windows program its icon (assets/icon.ico, Agora's logo) and its version information,
//! which Explorer, the taskbar, shortcuts and the installer's uninstall entry show. Cross builds
//! from Linux (x86_64-pc-windows-gnu) use mingw's windres.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/icon.ico").set("ProductName", "Agora Desktop").set("FileDescription", "Agora Desktop");
    if let Err(e) = res.compile() {
        panic!("could not embed the icon in the Windows program: {e}");
    }
}
