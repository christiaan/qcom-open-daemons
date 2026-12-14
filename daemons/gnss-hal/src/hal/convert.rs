// SPDX-License-Identifier: Apache-2.0

//! gnss-core's mirror types to and from the generated AIDL types, field by
//! field.

use super::g;
use gnss_core::aidl;

use g::ElapsedRealtime::ElapsedRealtime;
use g::GnssConstellationType::GnssConstellationType;
use g::GnssLocation::GnssLocation;
use g::IGnss::PositionModeOptions::PositionModeOptions;
use g::IGnssCallback::GnssStatusValue::GnssStatusValue;
use g::IGnssCallback::GnssSvInfo::GnssSvInfo;

fn elapsed(e: &aidl::ElapsedRealtime) -> ElapsedRealtime {
    ElapsedRealtime {
        flags: e.flags,
        timestampNs: e.timestamp_ns,
        timeUncertaintyNs: e.time_uncertainty_ns,
    }
}

pub fn location(l: &aidl::GnssLocation) -> GnssLocation {
    GnssLocation {
        gnssLocationFlags: l.gnss_location_flags,
        latitudeDegrees: *l.latitude_degrees.expose(),
        longitudeDegrees: *l.longitude_degrees.expose(),
        altitudeMeters: *l.altitude_meters.expose(),
        speedMetersPerSec: l.speed_meters_per_sec,
        bearingDegrees: l.bearing_degrees,
        horizontalAccuracyMeters: l.horizontal_accuracy_meters,
        verticalAccuracyMeters: l.vertical_accuracy_meters,
        speedAccuracyMetersPerSecond: l.speed_accuracy_meters_per_second,
        bearingAccuracyDegrees: l.bearing_accuracy_degrees,
        timestampMillis: l.timestamp_millis,
        elapsedRealtime: elapsed(&l.elapsed_realtime),
    }
}

/// `constellation` and `carrierFrequencyHz` are deprecated in favour of
/// `signalType`, but the framework still reads them when `signalType` is
/// null, which it is: the LOC SV report doesn't say which signal it
/// tracked (0 Hz: the constellation's primary frequency).
#[allow(deprecated)]
pub fn sv_info(s: &aidl::GnssSvInfo) -> GnssSvInfo {
    GnssSvInfo {
        svid: s.svid,
        constellation: GnssConstellationType(s.constellation as i32),
        cN0Dbhz: s.c_n0_dbhz,
        basebandCN0DbHz: s.baseband_c_n0_db_hz,
        elevationDegrees: s.elevation_degrees,
        azimuthDegrees: s.azimuth_degrees,
        carrierFrequencyHz: 0,
        svFlag: s.sv_flag,
        signalType: None,
        elapsedRealtime: s.elapsed_realtime.as_ref().map(elapsed),
    }
}

pub fn status(v: aidl::GnssStatusValue) -> GnssStatusValue {
    GnssStatusValue(v as i32)
}

pub fn position_mode(o: &PositionModeOptions) -> aidl::PositionModeOptions {
    use aidl::{GnssPositionMode as M, GnssPositionRecurrence as R};
    aidl::PositionModeOptions {
        mode: match o.mode.0 {
            1 => M::MsBased,
            2 => M::MsAssisted,
            _ => M::Standalone,
        },
        recurrence: match o.recurrence.0 {
            1 => R::Single,
            _ => R::Periodic,
        },
        min_interval_ms: o.minIntervalMs,
        preferred_accuracy_meters: o.preferredAccuracyMeters,
        preferred_time_ms: o.preferredTimeMs,
        low_power_mode: o.lowPowerMode,
    }
}
