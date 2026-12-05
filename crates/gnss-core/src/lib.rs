// SPDX-License-Identifier: Apache-2.0

//! The state behind a GNSS HAL: QMI LOC sessions on the modem's GNSS
//! engine, and LOC's position, satellite and NMEA reports mapped to the
//! types of Android's `android.hardware.gnss` AIDL (`IGnss`,
//! `IGnssCallback`).
//!
//! The state machine does no I/O and has no binder or AIDL dependency, so
//! it is tested on the host from hand-built QMI messages. The AIDL service
//! (a separate crate) owns the LOC client and the binder objects:
//!
//! 1. `IGnss` calls that change the session become
//!    [`Event::Framework`]`(`[`Request`]`)`; LOC indications go through
//!    [`Event::from_indication`]; the LOC client connecting and the service
//!    leaving are [`Event::ServiceUp`] and [`Event::ServiceGone`].
//! 2. [`GnssState::apply`] returns [`Action`]s in order: [`Command`]s to
//!    send with [`driver::send_all`] (whose [`driver::Failure::event`] is
//!    applied in turn) and [`Callback`]s to make on `IGnssCallback`.
//!
//! The mapping modules ([`location`], [`sv`], [`nmea`]) can also be used
//! on their own.
//!
//! Privacy: latitude, longitude, altitude and NMEA sentences are
//! [`qmi::Sensitive`], whose `Debug` hides the value, so logging any type
//! of this crate with `{:?}` prints no position. Tests use made-up
//! coordinates.
//!
//! Sources: the AIDL files in AOSP `hardware/interfaces/gnss/aidl`
//! (Android 17, version 7) for the Android side; libqmi's
//! `data/qmi-service-loc.json` and published enum documentation for QMI
//! LOC (through the `qmi` crate); NMEA 0183 for sentence checksums and
//! satellite numbering. No code from any GNSS HAL, `loc_api` or gpsd was
//! used.

pub mod aidl;
pub mod driver;
pub mod location;
pub mod nmea;
mod state;
pub mod sv;

pub use state::{
    operation_mode, start_request, Action, Callback, Command, Event, GnssState, Request,
    CAPABILITIES, EVENTS, MAX_STOP_ATTEMPTS, MIN_INTERVAL_MS,
};

/// When an event was received, from the service's clocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Now {
    /// `SystemClock.elapsedRealtimeNanos()` (`CLOCK_BOOTTIME`).
    pub elapsed_realtime_ns: i64,
    /// Wall clock, milliseconds since the Unix epoch.
    pub unix_time_ms: i64,
}
