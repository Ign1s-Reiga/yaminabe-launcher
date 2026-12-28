#![cfg(windows)]

mod files;
mod hook;
mod net;

use std::ffi::c_void;

/// A file that the sandbox must refuse, by which the agent tells that it holds.
const CHECK_VAR: &str = "YAMINABE_SANDBOX_CHECK";

const ACCESS_DENIED: i32 = 5;

/// Called by the JVM before any Java code runs. Anything but 0 stops the JVM.
///
/// The agent has only the game's own rights and guards nothing. It makes Java
/// cope with the sandbox, so a mod that undoes it gains nothing. The one check
/// here runs before the first mod, and stops a game whose sandbox does not hold.
#[unsafe(no_mangle)]
pub extern "system" fn Agent_OnLoad(_vm: *mut c_void, _options: *mut i8, _reserved: *mut c_void) -> i32 {
    let refused = std::env::var_os(CHECK_VAR)
        .is_some_and(|file| std::fs::read(file).is_err_and(|e| e.raw_os_error() == Some(ACCESS_DENIED)));
    if !refused {
        eprintln!("The sandbox does not protect the launcher's files, so the game was not started.");
        return 1;
    }
    match hook::java_libraries() {
        Ok(libraries) => {
            files::install(&libraries);
            net::install(&libraries);
            0
        }
        Err(e) => {
            eprintln!("The sandbox could not be set up for this Java: {e}");
            1
        }
    }
}
