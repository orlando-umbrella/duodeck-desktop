//! The few Windows calls the tray app needs.
use std::{
    ffi::c_void,
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateMutexW(attributes: *mut c_void, owner: i32, name: *const u16) -> *mut c_void;
    fn GetLastError() -> u32;
    fn GetCurrentPackageFullName(length: *mut u32, name: *mut u16) -> i32;
}

const ERROR_ALREADY_EXISTS: u32 = 183;
const APPMODEL_ERROR_NO_PACKAGE: i32 = 15700;
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// True for the first tray app of this user; a second one finds the name taken and should exit.
pub fn first_instance() -> bool {
    let name: Vec<u16> = "Local\\DuoDeckTray\0".encode_utf16().collect();
    // The handle lives as long as the process: that is what holds the name.
    unsafe {
        let handle = CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr());
        !handle.is_null() && GetLastError() != ERROR_ALREADY_EXISTS
    }
}

/// Whether the app runs from an installed MSIX package (which starts it at login itself).
pub fn packaged() -> bool {
    let mut length = 0u32;
    unsafe { GetCurrentPackageFullName(&mut length, std::ptr::null_mut()) != APPMODEL_ERROR_NO_PACKAGE }
}

fn system32(program: &str) -> String {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    format!(r"{root}\System32\{program}")
}

/// Runs a fixed system program with an argument array and no window; true when it exits 0.
pub fn quiet(program: &str, args: &[&str]) -> bool {
    Command::new(system32(program))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

/// Start at login for a program that is not packaged: the per-user Run key.
pub fn login_enabled() -> bool {
    quiet("reg.exe", &["query", RUN_KEY, "/v", "DuoDeck"])
}
pub fn set_login(on: bool, exe: &Path) -> bool {
    if on {
        let command = format!("\"{}\"", exe.display());
        quiet(
            "reg.exe",
            &["add", RUN_KEY, "/v", "DuoDeck", "/t", "REG_SZ", "/d", &command, "/f"],
        )
    } else {
        quiet("reg.exe", &["delete", RUN_KEY, "/v", "DuoDeck", "/f"])
    }
}

/// Shows a folder in Explorer. Explorer exits 1 even when it worked, so the result is ignored.
pub fn show_folder(folder: &Path) {
    let _ = Command::new(format!(r"{}\explorer.exe", std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())))
        .arg(folder)
        .spawn();
}
