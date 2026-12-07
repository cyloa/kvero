//! Puts the icon into `kvero.exe` when building for Windows, as resource 1 (`icons/kvero.rc`):
//! Explorer, the Start menu and a shortcut show it, and the window takes it from there for its
//! title bar and taskbar button (`WindowOptions::icon_resource`). Other systems take the icon
//! from the desktop entry, so nothing is built for them.

fn main() {
    println!("cargo:rerun-if-changed=icons/kvero.rc");
    println!("cargo:rerun-if-changed=icons/kvero.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("icons/kvero.rc", embed_resource::NONE).manifest_required().expect("the icon resource compiles");
    }
}
