// SPDX-License-Identifier: Apache-2.0

//! `radio-hal-open`: a clean-room radio HAL for Android, serving the
//! `android.hardware.radio.*` AIDL interfaces (version 5, Android 17) for
//! one SIM slot over the modem's QMI DMS, NAS and UIM services on QRTR.
//! Written from AOSP's AIDL definitions, libqmi's QMI definitions (through
//! the `qmi` and `ril-core` crates) and the 3GPP/ETSI specifications those
//! cite; no RIL code was used. See README.md.
//!
//! Layout: [`radio`] is the slot (QMI clients, ril-core's model, the
//! requests), host-tested with a mock modem; `service` is the modem thread
//! (Linux and Android); `hal` is the binder glue (Android only).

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

#[cfg(target_os = "android")]
mod hal;
mod log;
mod radio;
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
    eprintln!("radio-hal-open: the binder services run on Android only; see README.md");
    ExitCode::from(2)
}
