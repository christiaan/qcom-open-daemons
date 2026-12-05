// SPDX-License-Identifier: Apache-2.0

//! Rust mirrors of the `android.hardware.gnss` AIDL types this crate
//! fills in or reads, with the same names and numeric values (from the
//! AIDL files in AOSP `hardware/interfaces/gnss/aidl`, Android 17,
//! interface version 7). The AIDL service converts them field by field
//! into the generated binder types; this crate doesn't depend on those, so
//! it builds and tests on a host without Soong.
//!
//! Latitude, longitude and altitude are [`Sensitive`]: `{:?}` of a
//! [`GnssLocation`] prints no position.

use qmi::Sensitive;

/// `IGnssCallback.CAPABILITY_*` bits (`gnssSetCapabilitiesCb`).
pub mod capability {
    pub const SCHEDULING: i32 = 1 << 0;
    pub const MSB: i32 = 1 << 1;
    pub const MSA: i32 = 1 << 2;
    pub const SINGLE_SHOT: i32 = 1 << 3;
    pub const ON_DEMAND_TIME: i32 = 1 << 4;
}

/// `GnssLocation.HAS_*` bits (`gnssLocationFlags`).
pub mod location_flags {
    pub const HAS_LAT_LONG: i32 = 0x0001;
    pub const HAS_ALTITUDE: i32 = 0x0002;
    pub const HAS_SPEED: i32 = 0x0004;
    pub const HAS_BEARING: i32 = 0x0008;
    pub const HAS_HORIZONTAL_ACCURACY: i32 = 0x0010;
    pub const HAS_VERTICAL_ACCURACY: i32 = 0x0020;
    pub const HAS_SPEED_ACCURACY: i32 = 0x0040;
    pub const HAS_BEARING_ACCURACY: i32 = 0x0080;
}

/// `IGnssCallback.GnssSvFlags` bits (`GnssSvInfo.svFlag`).
pub mod sv_flags {
    pub const NONE: i32 = 0;
    pub const HAS_EPHEMERIS_DATA: i32 = 1 << 0;
    pub const HAS_ALMANAC_DATA: i32 = 1 << 1;
    pub const USED_IN_FIX: i32 = 1 << 2;
    pub const HAS_CARRIER_FREQUENCY: i32 = 1 << 3;
}

/// `android.hardware.gnss.ElapsedRealtime`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ElapsedRealtime {
    /// [`ElapsedRealtime::HAS_TIMESTAMP_NS`] and
    /// [`ElapsedRealtime::HAS_TIME_UNCERTAINTY_NS`] bits.
    pub flags: i32,
    /// `SystemClock.elapsedRealtimeNanos()` of the report.
    pub timestamp_ns: i64,
    pub time_uncertainty_ns: f64,
}

impl ElapsedRealtime {
    pub const HAS_TIMESTAMP_NS: i32 = 1 << 0;
    pub const HAS_TIME_UNCERTAINTY_NS: i32 = 1 << 1;

    /// A timestamp without an uncertainty.
    pub fn at(timestamp_ns: i64) -> Self {
        ElapsedRealtime {
            flags: Self::HAS_TIMESTAMP_NS,
            timestamp_ns,
            time_uncertainty_ns: 0.0,
        }
    }
}

/// `android.hardware.gnss.GnssLocation`. Fields whose `HAS_*` bit isn't
/// set in `gnss_location_flags` are 0.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct GnssLocation {
    /// [`location_flags`] bits.
    pub gnss_location_flags: i32,
    pub latitude_degrees: Sensitive<f64>,
    pub longitude_degrees: Sensitive<f64>,
    /// Metres above the WGS-84 ellipsoid.
    pub altitude_meters: Sensitive<f64>,
    pub speed_meters_per_sec: f64,
    /// 0 to 360 (exclusive).
    pub bearing_degrees: f64,
    /// Radial, 68% confidence.
    pub horizontal_accuracy_meters: f64,
    pub vertical_accuracy_meters: f64,
    pub speed_accuracy_meters_per_second: f64,
    pub bearing_accuracy_degrees: f64,
    /// UTC, milliseconds since the Unix epoch.
    pub timestamp_millis: i64,
    pub elapsed_realtime: ElapsedRealtime,
}

/// `android.hardware.gnss.GnssConstellationType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum GnssConstellationType {
    Unknown = 0,
    Gps = 1,
    Sbas = 2,
    Glonass = 3,
    Qzss = 4,
    Beidou = 5,
    Galileo = 6,
    Irnss = 7,
}

/// `IGnssCallback.GnssSvInfo`. `carrierFrequencyHz` (0: the
/// constellation's primary frequency, L1 for GPS) and `signalType`
/// (`null`) aren't mirrored: the LOC SV report doesn't carry the signal,
/// so the service fills them with those values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GnssSvInfo {
    pub svid: i32,
    pub constellation: GnssConstellationType,
    pub c_n0_dbhz: f32,
    pub baseband_c_n0_db_hz: f32,
    pub elevation_degrees: f32,
    pub azimuth_degrees: f32,
    /// [`sv_flags`] bits.
    pub sv_flag: i32,
    pub elapsed_realtime: Option<ElapsedRealtime>,
}

/// `IGnssCallback.GnssStatusValue` (`gnssStatusCb`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum GnssStatusValue {
    None = 0,
    SessionBegin = 1,
    SessionEnd = 2,
    EngineOn = 3,
    EngineOff = 4,
}

/// `IGnss.GnssPositionMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(i32)]
pub enum GnssPositionMode {
    #[default]
    Standalone = 0,
    MsBased = 1,
    MsAssisted = 2,
}

/// `IGnss.GnssPositionRecurrence`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(i32)]
pub enum GnssPositionRecurrence {
    #[default]
    Periodic = 0,
    Single = 1,
}

/// `IGnss.PositionModeOptions` (`setPositionMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PositionModeOptions {
    pub mode: GnssPositionMode,
    pub recurrence: GnssPositionRecurrence,
    pub min_interval_ms: i32,
    pub preferred_accuracy_meters: i32,
    pub preferred_time_ms: i32,
    pub low_power_mode: bool,
}
