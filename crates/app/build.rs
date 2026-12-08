//! Puts the icon and the version information into `kvero.exe` when building for Windows
//! (`icons/kvero.rc`). The icon is resource 1: Explorer, the Start menu and a shortcut show it,
//! and the window takes it from there for its title bar and taskbar button
//! (`WindowOptions::icon_resource`). The version information is what Explorer's Details tab,
//! Task Manager and virus scanners read of the file; a binary without it looks more like
//! malware to their heuristics. Other systems take the icon from the desktop entry, so nothing
//! is built for them.

use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=icons/kvero.rc");
    println!("cargo:rerun-if-changed=icons/kvero.ico");
    println!("cargo:rerun-if-changed=../../LICENSE");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let here = Path::new(env("CARGO_MANIFEST_DIR").as_str()).to_path_buf();
    let template = std::fs::read_to_string(here.join("icons/kvero.rc")).expect("icons/kvero.rc is there");
    let license = std::fs::read_to_string(here.join("../../LICENSE")).expect("the LICENSE is there");
    // Forward slashes: both resource compilers (MSVC's rc and MinGW's windres) take them, and a
    // backslash in an .rc string is an escape to windres.
    let icon = here.join("icons/kvero.ico").display().to_string().replace('\\', "/");
    let numbers = format!("{},{},{},0", env("CARGO_PKG_VERSION_MAJOR"), env("CARGO_PKG_VERSION_MINOR"), env("CARGO_PKG_VERSION_PATCH"));
    let rc = template
        .replace("@ICON@", &rc_string(&icon))
        .replace("@VERSION_NUMBERS@", &numbers)
        .replace("@VERSION@", &rc_string(&env("CARGO_PKG_VERSION")))
        .replace("@COPYRIGHT@", &rc_string(copyright(&license)));
    let out = Path::new(env("OUT_DIR").as_str()).join("kvero.rc");
    std::fs::write(&out, rc).expect("the filled-in kvero.rc is written");
    embed_resource::compile(&out, embed_resource::NONE).manifest_required().expect("the resources compile");
}

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("cargo sets {name}"))
}

/// The LICENSE's copyright line, as the file has it.
fn copyright(license: &str) -> &str {
    license.lines().map(str::trim).find(|l| l.starts_with("Copyright")).expect("the LICENSE names its copyright holder")
}

/// `s` inside an .rc string, where a quote is written twice.
fn rc_string(s: &str) -> String {
    s.replace('"', "\"\"")
}
