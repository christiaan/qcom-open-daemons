// SPDX-License-Identifier: Apache-2.0

//! `vibrator-hal-open`: a clean-room vibrator HAL for Android, serving
//! `android.hardware.vibrator.IVibrator/default` (AIDL version 4) over a
//! Linux force-feedback input device (on doha, the AW8695 driver's
//! "aw8695-haptics"). Written from AOSP's AIDL definitions and the
//! kernel's input FF API; no vendor code. See README.md.
//!
//! Layout: [`vib`] is the engine (one FF_RUMBLE effect, timers,
//! callbacks) behind the `FfDevice` trait, host-tested with a fake;
//! `evdev` is the real device; `hal` is the binder glue (Android only).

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

#[cfg(any(target_os = "linux", target_os = "android"))]
mod evdev;
#[cfg(target_os = "android")]
mod hal;
mod log;
mod vib;

use std::process::ExitCode;

#[cfg(target_os = "android")]
fn main() -> ExitCode {
    hal::main()
}

#[cfg(not(target_os = "android"))]
fn main() -> ExitCode {
    eprintln!("vibrator-hal-open: the binder service runs on Android only; see README.md");
    ExitCode::from(2)
}
