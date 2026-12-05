// SPDX-License-Identifier: Apache-2.0

//! LOC Position Report to `GnssLocation`.

use crate::aidl::{location_flags as f, ElapsedRealtime, GnssLocation};
use crate::Now;
use qmi::loc::{GpsTime, PositionReport};
use qmi::Sensitive;

/// Unix time of the GPS epoch, 1980-01-06 00:00:00 UTC, in milliseconds.
const GPS_EPOCH_UNIX_MS: i64 = 315_964_800_000;
const WEEK_MS: i64 = 7 * 24 * 3600 * 1000;

/// The `GnssLocation` for a position report, or `None` if it holds no
/// final fix ([`PositionReport::has_fix`]) or the latitude or longitude
/// is out of range.
///
/// - Each optional field is reported only when the modem sent it and it
///   is a finite number (accuracies also not negative); the bearing is
///   brought into 0..360. Accuracies are passed on as the modem reports
///   them; whether its circular horizontal and its vertical uncertainty
///   are at 68% confidence (what Android wants) is checked on the first
///   hardware run through [`PositionReport::horizontal_confidence_pct`] and
///   [`PositionReport::vertical_confidence_pct`].
/// - An altitude the modem assumed (TLV 0x2d) isn't reported.
/// - `timestampMillis`: the report's UTC time, else its GPS time with the
///   leap seconds it gives, else `now`'s wall clock. A time before the GPS
///   epoch (e.g. 0 from a modem that doesn't know the time yet) counts as
///   none.
/// - `elapsedRealtime`: `now`, the time the indication arrived.
pub fn gnss_location(p: &PositionReport, now: Now) -> Option<GnssLocation> {
    if !p.has_fix() {
        return None;
    }
    let lat = *p.latitude?.expose();
    let lon = *p.longitude?.expose();
    if !(lat.is_finite() && lon.is_finite() && lat.abs() <= 90.0 && lon.abs() <= 180.0) {
        return None;
    }
    let mut l = GnssLocation {
        gnss_location_flags: f::HAS_LAT_LONG,
        latitude_degrees: Sensitive::new(lat),
        longitude_degrees: Sensitive::new(lon),
        timestamp_millis: utc_ms(p).unwrap_or(now.unix_time_ms),
        elapsed_realtime: ElapsedRealtime::at(now.elapsed_realtime_ns),
        ..Default::default()
    };
    if let Some(v) = accuracy(p.horizontal_uncertainty_m) {
        l.gnss_location_flags |= f::HAS_HORIZONTAL_ACCURACY;
        l.horizontal_accuracy_meters = v;
    }
    let alt = p.altitude_ellipsoid_m.map(|a| f64::from(*a.expose()));
    if let Some(alt) = alt.filter(|a| a.is_finite() && p.altitude_assumed != Some(true)) {
        l.gnss_location_flags |= f::HAS_ALTITUDE;
        l.altitude_meters = Sensitive::new(alt);
        if let Some(v) = accuracy(p.vertical_uncertainty_m) {
            l.gnss_location_flags |= f::HAS_VERTICAL_ACCURACY;
            l.vertical_accuracy_meters = v;
        }
    }
    if let Some(v) = accuracy(p.horizontal_speed_mps) {
        l.gnss_location_flags |= f::HAS_SPEED;
        l.speed_meters_per_sec = v;
        if let Some(v) = accuracy(p.speed_uncertainty_mps) {
            l.gnss_location_flags |= f::HAS_SPEED_ACCURACY;
            l.speed_accuracy_meters_per_second = v;
        }
    }
    if let Some(h) = p.heading_deg.map(f64::from).filter(|h| h.is_finite()) {
        l.gnss_location_flags |= f::HAS_BEARING;
        // rem_euclid can round up to exactly 360 for tiny negatives.
        let b = h.rem_euclid(360.0);
        l.bearing_degrees = if b >= 360.0 { 0.0 } else { b };
        if let Some(v) = accuracy(p.heading_uncertainty_deg) {
            l.gnss_location_flags |= f::HAS_BEARING_ACCURACY;
            l.bearing_accuracy_degrees = v;
        }
    }
    Some(l)
}

/// A finite, non-negative value.
fn accuracy(v: Option<f32>) -> Option<f64> {
    v.map(f64::from).filter(|v| v.is_finite() && *v >= 0.0)
}

/// The fix's UTC time in milliseconds since the Unix epoch.
fn utc_ms(p: &PositionReport) -> Option<i64> {
    let utc = p.utc_timestamp_ms.and_then(|ms| i64::try_from(ms).ok());
    let gps = || Some(gps_to_unix_ms(p.gps_time?, p.leap_seconds?));
    [utc, gps()]
        .into_iter()
        .flatten()
        .find(|&ms| ms >= GPS_EPOCH_UNIX_MS)
}

/// GPS week and time of week to Unix milliseconds, given the GPS-UTC leap
/// seconds (GPS time runs ahead of UTC by that much).
pub fn gps_to_unix_ms(t: GpsTime, leap_seconds: u8) -> i64 {
    GPS_EPOCH_UNIX_MS + i64::from(t.weeks) * WEEK_MS + i64::from(t.time_of_week_ms)
        - i64::from(leap_seconds) * 1000
}

#[cfg(test)]
mod tests {
    use super::*;
    use qmi::loc::session_status;

    const NOW: Now = Now {
        elapsed_realtime_ns: 5_000_000_000,
        unix_time_ms: 1_700_000_000_000,
    };

    /// A made-up fix at (0.5, 0.25), not a real place.
    fn fix() -> PositionReport {
        PositionReport {
            session_status: session_status::SUCCESS,
            session_id: 1,
            latitude: Some(Sensitive::new(0.5)),
            longitude: Some(Sensitive::new(0.25)),
            ..Default::default()
        }
    }

    #[test]
    fn minimal_fix() {
        let l = gnss_location(&fix(), NOW).unwrap();
        assert_eq!(l.gnss_location_flags, f::HAS_LAT_LONG);
        assert_eq!(*l.latitude_degrees.expose(), 0.5);
        assert_eq!(*l.longitude_degrees.expose(), 0.25);
        // No time in the report: the wall clock.
        assert_eq!(l.timestamp_millis, NOW.unix_time_ms);
        assert_eq!(l.elapsed_realtime, ElapsedRealtime::at(5_000_000_000));
        let s = format!("{l:?}");
        assert!(!s.contains("0.5") && !s.contains("0.25"), "{s}");
    }

    #[test]
    fn all_fields() {
        let p = PositionReport {
            horizontal_uncertainty_m: Some(4.0),
            horizontal_speed_mps: Some(2.5),
            speed_uncertainty_mps: Some(0.5),
            altitude_ellipsoid_m: Some(Sensitive::new(12.0)),
            vertical_uncertainty_m: Some(6.0),
            heading_deg: Some(-90.0),
            heading_uncertainty_deg: Some(10.0),
            utc_timestamp_ms: Some(1_600_000_000_123),
            altitude_assumed: Some(false),
            ..fix()
        };
        let l = gnss_location(&p, NOW).unwrap();
        assert_eq!(l.gnss_location_flags, 0xff);
        assert_eq!(*l.altitude_meters.expose(), 12.0);
        assert_eq!(
            (l.horizontal_accuracy_meters, l.vertical_accuracy_meters),
            (4.0, 6.0)
        );
        assert_eq!(
            (l.speed_meters_per_sec, l.speed_accuracy_meters_per_second),
            (2.5, 0.5)
        );
        assert_eq!(
            (l.bearing_degrees, l.bearing_accuracy_degrees),
            (270.0, 10.0)
        );
        assert_eq!(l.timestamp_millis, 1_600_000_000_123);
        assert!(!format!("{l:?}").contains("12.0"));
    }

    #[test]
    fn dropped_fields() {
        let p = PositionReport {
            horizontal_uncertainty_m: Some(f32::NAN),
            altitude_ellipsoid_m: Some(Sensitive::new(12.0)),
            vertical_uncertainty_m: Some(6.0),
            altitude_assumed: Some(true),
            // Accuracy without the value it belongs to.
            speed_uncertainty_mps: Some(0.5),
            horizontal_speed_mps: Some(-1.0),
            heading_deg: Some(f32::INFINITY),
            heading_uncertainty_deg: Some(1.0),
            ..fix()
        };
        let l = gnss_location(&p, NOW).unwrap();
        assert_eq!(l.gnss_location_flags, f::HAS_LAT_LONG);
        assert_eq!(*l.altitude_meters.expose(), 0.0);
    }

    #[test]
    fn no_fix() {
        let mut p = fix();
        p.session_status = session_status::IN_PROGRESS;
        assert_eq!(gnss_location(&p, NOW), None);
        let mut p = fix();
        p.longitude = None;
        assert_eq!(gnss_location(&p, NOW), None);
        let mut p = fix();
        p.latitude = Some(Sensitive::new(90.5));
        assert_eq!(gnss_location(&p, NOW), None);
        let mut p = fix();
        p.longitude = Some(Sensitive::new(f64::NAN));
        assert_eq!(gnss_location(&p, NOW), None);
    }

    #[test]
    fn gps_time() {
        // GPS week 2000 started 2018-05-06 00:00:00 GPS time, 18 leap
        // seconds ahead of UTC: Unix 1525564800 + 18.
        let t = GpsTime {
            weeks: 2000,
            time_of_week_ms: 18_000,
        };
        assert_eq!(gps_to_unix_ms(t, 18), 1_525_564_800_000);
        let p = PositionReport {
            gps_time: Some(t),
            leap_seconds: Some(18),
            ..fix()
        };
        assert_eq!(
            gnss_location(&p, NOW).unwrap().timestamp_millis,
            1_525_564_800_000
        );
        // A zero UTC time: the GPS time.
        let p = PositionReport {
            utc_timestamp_ms: Some(0),
            gps_time: Some(t),
            leap_seconds: Some(18),
            ..fix()
        };
        assert_eq!(
            gnss_location(&p, NOW).unwrap().timestamp_millis,
            1_525_564_800_000
        );
        // GPS time without leap seconds: not trusted, the wall clock.
        let p = PositionReport {
            gps_time: Some(t),
            ..fix()
        };
        assert_eq!(
            gnss_location(&p, NOW).unwrap().timestamp_millis,
            NOW.unix_time_ms
        );
    }
}
