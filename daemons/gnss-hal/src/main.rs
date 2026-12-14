// SPDX-License-Identifier: Apache-2.0

//! `gnss-hal-open`: a clean-room GNSS HAL for Android, serving
//! `android.hardware.gnss.IGnss/default` (AIDL version 7, Android 17) over
//! the modem's QMI LOC service on QRTR. Written from AOSP's AIDL
//! definitions and libqmi's QMI LOC definitions (through the `qmi` and
//! `gnss-core` crates); no code from any vendor GNSS HAL or `loc_api` was
//! used. See README.md.
//!
//! Layout: [`gnss`] is the engine (gnss-core's state, the LOC client, the
//! callbacks), host-tested with a mock LOC service; `service` is the
//! modem thread (Linux and Android); `hal` is the binder glue (Android
//! only).

#![cfg_attr(not(target_os = "android"), allow(dead_code))]

macro_rules! log_at {
    ($lvl:ident, $($arg:tt)*) => {
        $crate::log::write($crate::log::Level::$lvl, &format!($($arg)*))
    };
}
macro_rules! info { ($($arg:tt)*) => { log_at!(Info, $($arg)*) }; }
macro_rules! warn { ($($arg:tt)*) => { log_at!(Warn, $($arg)*) }; }
#[allow(unused_macros)]
macro_rules! error { ($($arg:tt)*) => { log_at!(Error, $($arg)*) }; }

mod gnss;
#[cfg(target_os = "android")]
mod hal;
mod log;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod service;
#[cfg(test)]
mod testutil;

use std::process::ExitCode;

#[cfg(target_os = "android")]
fn main() -> ExitCode {
    hal::main()
}

#[cfg(not(target_os = "android"))]
fn main() -> ExitCode {
    eprintln!("gnss-hal-open: the binder service runs on Android only; see README.md");
    ExitCode::from(2)
}
