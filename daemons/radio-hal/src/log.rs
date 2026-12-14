// SPDX-License-Identifier: Apache-2.0

//! Logging under the tag `radio-hal-open`: liblog on Android, stderr on the
//! host. Use the `debug!`, `info!`, `warn!` and `error!` macros from `main.rs`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Debug,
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
        Level::Debug => 3,
        Level::Info => 4,
        Level::Warn => 5,
        Level::Error => 6,
    };
    let text = CString::new(msg.replace('\0', " ")).unwrap_or_default();
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe { __android_log_write(prio, c"radio-hal-open".as_ptr(), text.as_ptr()) };
}

#[cfg(not(target_os = "android"))]
pub fn write(level: Level, msg: &str) {
    // Unit tests run the start-up sequence many times; keep them quiet,
    // but keep what was logged for the test to look at.
    if cfg!(test) {
        #[cfg(test)]
        CAPTURED.with(|c| c.borrow_mut().push(format!("{level:?}: {msg}")));
        return;
    }
    eprintln!("radio-hal-open {level:?}: {msg}");
}

#[cfg(test)]
thread_local! {
    static CAPTURED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The lines this test's thread logged so far (and forgets them).
#[cfg(test)]
pub fn take_captured() -> Vec<String> {
    CAPTURED.with(|c| std::mem::take(&mut *c.borrow_mut()))
}
