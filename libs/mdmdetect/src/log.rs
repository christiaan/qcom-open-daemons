// SPDX-License-Identifier: Apache-2.0

//! One error line per failed call, under the log tag `libmdmdetect` (as
//! the vendor library logs). On Android through liblog; on the host to
//! stderr, for tests.

#[cfg(target_os = "android")]
pub(crate) fn error(msg: &str) {
    use core::ffi::{c_char, c_int};
    use std::ffi::CString;

    const ANDROID_LOG_ERROR: c_int = 6;

    #[link(name = "log")]
    extern "C" {
        fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
    }

    let text = CString::new(msg.replace('\0', " ")).unwrap_or_default();
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe { __android_log_write(ANDROID_LOG_ERROR, c"libmdmdetect".as_ptr(), text.as_ptr()) };
}

#[cfg(not(target_os = "android"))]
pub(crate) fn error(msg: &str) {
    eprintln!("libmdmdetect: {msg}");
}
