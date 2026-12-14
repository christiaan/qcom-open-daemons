// SPDX-License-Identifier: Apache-2.0

//! Logging under the tag `gnss-hal-open`: liblog on Android, stderr on the
//! host. Use the `info!`, `warn!` and `error!` macros from `main.rs`.
//!
//! Privacy: no message at any level carries a position, a satellite list
//! or an NMEA sentence. gnss-core keeps those in `qmi::Sensitive`, whose
//! `Debug` hides the value, so `{:?}` of its types is safe; never log an
//! `expose()`d value.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

#[cfg(target_os = "android")]
pub fn write(level: Level, msg: &str) {
    use core::ffi::{c_char, c_int};
    use std::ffi::CString;

    #[link(name = "log")]
    extern "C" {
        fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
    }

    // android/log.h priorities.
    let prio: c_int = match level {
        Level::Info => 4,
        Level::Warn => 5,
        Level::Error => 6,
    };
    let text = CString::new(msg.replace('\0', " ")).unwrap_or_default();
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe { __android_log_write(prio, c"gnss-hal-open".as_ptr(), text.as_ptr()) };
}

#[cfg(not(target_os = "android"))]
pub fn write(level: Level, msg: &str) {
    // Keep unit tests quiet.
    if cfg!(test) {
        return;
    }
    eprintln!("gnss-hal-open {level:?}: {msg}");
}
