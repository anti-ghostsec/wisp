//! Wisp, started as a plain program: how it's tried out away from Windows.
//! On Windows it's started by CEF's bootstrap.exe (renamed Wisp.exe), which
//! loads wisp.dll (`RunWinMain` in lib.rs) inside Chromium's sandbox.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(not(all(windows, feature = "sandbox")))]
fn main() {
    let args = cef::args::Args::new();
    std::process::exit(wisp::run(&args, std::ptr::null_mut()));
}

#[cfg(all(windows, feature = "sandbox"))]
fn main() {
    eprintln!("Wisp starts from Wisp.exe, which loads wisp.dll in Chromium's sandbox.");
    std::process::exit(1);
}
