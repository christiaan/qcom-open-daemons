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

/// The binder glue only builds for Android, so this host test reads its
/// source: no `getExtension*` may answer with a null binder, because
/// the framework's JNI wraps whatever a successful call returns and
/// system_server then crashes on the null (doha_android#227).
#[cfg(test)]
mod extension_tests {
    const HAL: &str = include_str!("hal/mod.rs");

    /// The body of each `fn getExtension*` in `hal/mod.rs`.
    fn getters() -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut rest = HAL;
        while let Some(i) = rest.find("fn getExtension") {
            let after = &rest[i + 3..];
            let name: String = after.chars().take_while(|c| c.is_alphanumeric()).collect();
            let open = after.find("{\n").expect("getter body");
            let close = after[open..].find("\n    }\n").expect("getter end") + open;
            out.push((name, after[open..close].to_string()));
            rest = &after[close..];
        }
        out
    }

    #[test]
    fn every_extension_getter_is_there() {
        let names: Vec<String> = getters().into_iter().map(|(n, _)| n).collect();
        assert_eq!(names.len(), 14, "{names:?}");
    }

    #[test]
    fn no_getter_returns_a_null_binder() {
        for (name, body) in getters() {
            assert!(!body.contains("None"), "{name} returns None");
        }
    }

    #[test]
    fn nullable_getters_fail_unsupported() {
        let nullable = [
            "getExtensionPsds",
            "getExtensionGnssBatching",
            "getExtensionGnssGeofence",
            "getExtensionGnssNavigationMessage",
            "getExtensionMeasurementCorrections",
        ];
        for (name, body) in getters() {
            let expect_unsupported = nullable.contains(&name.as_str());
            assert_eq!(body.contains("not_offered()"), expect_unsupported, "{name}");
            if !expect_unsupported {
                assert!(body.contains("Ok(stubs::"), "{name} must return a stub");
            }
        }
        assert!(HAL.contains("Err(Status::from(ExceptionCode::UNSUPPORTED_OPERATION))"));
    }
}
