#![cfg_attr(windows, windows_subsystem = "windows")]
#[cfg(any(windows, test))]
mod dashboard;
#[cfg(windows)]
mod win32;
#[cfg(windows)]
fn main() {
    win32::run();
}
#[cfg(not(windows))]
fn main() {
    eprintln!("passgo-desktop requires Windows; use the passgo CLI on this platform");
}
