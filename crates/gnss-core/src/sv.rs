// SPDX-License-Identifier: Apache-2.0

//! LOC GNSS SV Info to `GnssSvInfo`.
//!
//! LOC names a satellite by its system ([`qmi::loc::system`]) and an id.
//! The ids are taken to follow the NMEA 0183 numbering (GPS 1-32, SBAS
//! 33-64 for PRN 120-151, GLONASS 65-88 for slots 1-24) and, for the newer
//! constellations, the offsets common in Qualcomm-based NMEA output
//! (BeiDou 201-263, Galileo 301-336). [`android_svid`] accepts both these
//! and Android's own ranges, so either numbering works; ids in neither
//! are dropped. The numbering is a **guess until the first hardware run**,
//! which lists the raw ids per system (they say nothing about the
//! position).

use crate::aidl::{sv_flags, ElapsedRealtime, GnssConstellationType, GnssSvInfo};
use qmi::loc::{sv_valid, system, SvInfo, SvInfoReport};

/// The Android constellation of a LOC system; `Unknown` for systems this
/// crate doesn't map.
pub fn constellation(loc_system: u32) -> GnssConstellationType {
    match loc_system {
        system::GPS => GnssConstellationType::Gps,
        system::GALILEO => GnssConstellationType::Galileo,
        system::SBAS => GnssConstellationType::Sbas,
        // libqmi: "COMPASS (BeiDou)".
        system::COMPASS | system::BDS => GnssConstellationType::Beidou,
        system::GLONASS => GnssConstellationType::Glonass,
        system::QZSS => GnssConstellationType::Qzss,
        _ => GnssConstellationType::Unknown,
    }
}

/// The `GnssSvInfo.svid` for a LOC satellite id in `c`, inside the ranges
/// the AIDL gives; `None` if the id fits no known numbering.
pub fn android_svid(c: GnssConstellationType, id: u16) -> Option<i32> {
    use GnssConstellationType as C;
    let id = i32::from(id);
    let svid = match (c, id) {
        (C::Gps, 1..=32) => id,
        (C::Sbas, 120..=151 | 183..=192) => id,
        (C::Sbas, 33..=64) => id + 87,
        (C::Glonass, 1..=25) => id,
        (C::Glonass, 65..=89) => id - 64,
        (C::Qzss, 183..=212) => id,
        (C::Qzss, 1..=10) => id + 192,
        (C::Galileo, 1..=36) => id,
        (C::Galileo, 301..=336) => id - 300,
        (C::Beidou, 1..=63) => id,
        (C::Beidou, 201..=263) => id - 200,
        _ => return None,
    };
    Some(svid)
}

/// Whether LOC id `id` of a satellite in `c` names it across all systems,
/// i.e. is in that system's range of the offset numbering, which doesn't
/// overlap another system's. Only then can the fix's used-satellite list
/// (bare ids, no system) be matched to it.
fn unique_id(c: GnssConstellationType, id: u16) -> bool {
    use GnssConstellationType as C;
    matches!(
        (c, id),
        (C::Gps, 1..=32)
            | (C::Sbas, 33..=64)
            | (C::Glonass, 65..=96)
            | (C::Qzss, 193..=200)
            | (C::Beidou, 201..=263)
            | (C::Galileo, 301..=336)
    )
}

/// The `GnssSvInfo` list for an SV Info report.
///
/// - A satellite without a valid system or id, or whose id doesn't map,
///   is left out.
/// - `USED_IN_FIX` for satellites whose LOC id is in `used` (the last
///   fix's [`qmi::loc::PositionReport::satellites_used`]), but only when
///   every satellite of the report has an id that is unique across
///   systems ([`unique_id`]): with per-system numbering, used id 5 could
///   be GPS 5 or Galileo 5, so no satellite is marked.
/// - C/N0, elevation and azimuth are 0 when the modem didn't report them
///   (the AIDL allows C/N0 0 for satellites only searched for); negative
///   or non-finite C/N0 is 0 too. LOC has one C/N0 per satellite, so
///   `basebandCN0DbHz` (a mandatory field) gets the same value.
/// - No ephemeris or almanac flags yet: libqmi documents the navigation
///   data byte as an enum ([`qmi::loc::nav_data`]), other descriptions as a
///   bit mask, and reporting them the wrong way round is worse than not
///   at all. The first hardware run decides.
pub fn gnss_sv_infos(r: &SvInfoReport, used: &[u16], elapsed_ns: i64) -> Vec<GnssSvInfo> {
    let unique = r
        .satellites
        .iter()
        .filter(|s| mapped(s).is_some())
        .all(|s| unique_id(constellation(s.system), s.sv_id));
    let used = if unique { used } else { &[] };
    r.satellites
        .iter()
        .filter_map(|s| gnss_sv_info(s, used, elapsed_ns))
        .collect()
}

/// The constellation and Android svid of a satellite with a valid system
/// and id that map.
fn mapped(s: &SvInfo) -> Option<(GnssConstellationType, i32)> {
    let need = sv_valid::SYSTEM | sv_valid::GNSS_SVID;
    if s.valid & need != need {
        return None;
    }
    let c = constellation(s.system);
    Some((c, android_svid(c, s.sv_id)?))
}

fn gnss_sv_info(s: &SvInfo, used: &[u16], elapsed_ns: i64) -> Option<GnssSvInfo> {
    let (c, svid) = mapped(s)?;
    let has = |bit| s.valid & bit != 0;
    let finite = |ok: bool, v: f32| if ok && v.is_finite() { v } else { 0.0 };
    let cn0 = finite(has(sv_valid::SNR), s.snr_dbhz).max(0.0);
    let mut flags = sv_flags::NONE;
    if used.contains(&s.sv_id) {
        flags |= sv_flags::USED_IN_FIX;
    }
    Some(GnssSvInfo {
        svid,
        constellation: c,
        c_n0_dbhz: cn0,
        baseband_c_n0_db_hz: cn0,
        elevation_degrees: finite(has(sv_valid::ELEVATION), s.elevation_deg),
        azimuth_degrees: finite(has(sv_valid::AZIMUTH), s.azimuth_deg),
        sv_flag: flags,
        elapsed_realtime: Some(ElapsedRealtime::at(elapsed_ns)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use qmi::loc::sv_status;
    use GnssConstellationType as C;

    const ALL: u32 = sv_valid::SYSTEM
        | sv_valid::GNSS_SVID
        | sv_valid::SVINFO_MASK
        | sv_valid::ELEVATION
        | sv_valid::AZIMUTH
        | sv_valid::SNR;

    fn sv(valid: u32, system: u32, sv_id: u16, snr: f32) -> SvInfo {
        SvInfo {
            valid,
            system,
            sv_id,
            health: 1,
            status: sv_status::TRACK,
            nav_data: 0,
            elevation_deg: 30.0,
            azimuth_deg: 120.0,
            snr_dbhz: snr,
        }
    }

    #[test]
    fn svid_ranges() {
        assert_eq!(android_svid(C::Gps, 7), Some(7));
        assert_eq!(android_svid(C::Gps, 33), None);
        assert_eq!(android_svid(C::Sbas, 33), Some(120));
        assert_eq!(android_svid(C::Sbas, 136), Some(136));
        assert_eq!(android_svid(C::Sbas, 152), None);
        assert_eq!(android_svid(C::Glonass, 65), Some(1));
        assert_eq!(android_svid(C::Glonass, 88), Some(24));
        assert_eq!(android_svid(C::Glonass, 90), None);
        assert_eq!(android_svid(C::Glonass, 40), None);
        assert_eq!(android_svid(C::Beidou, 201), Some(1));
        assert_eq!(android_svid(C::Beidou, 263), Some(63));
        assert_eq!(android_svid(C::Galileo, 336), Some(36));
        assert_eq!(android_svid(C::Galileo, 37), None);
        assert_eq!(android_svid(C::Qzss, 1), Some(193));
        assert_eq!(android_svid(C::Qzss, 195), Some(195));
        assert_eq!(android_svid(C::Unknown, 1), None);
        assert_eq!(constellation(system::COMPASS), C::Beidou);
        assert_eq!(constellation(99), C::Unknown);
    }

    #[test]
    fn report_mapping() {
        let r = SvInfoReport {
            altitude_assumed: false,
            satellites: vec![
                sv(ALL, system::GPS, 5, 31.5),
                // Only searched: no C/N0, elevation or azimuth.
                sv(
                    sv_valid::SYSTEM | sv_valid::GNSS_SVID,
                    system::GLONASS,
                    70,
                    9.0,
                ),
                sv(ALL, system::GALILEO, 305, -3.0),
                // No id: left out.
                sv(sv_valid::SYSTEM | sv_valid::SNR, system::GPS, 6, 20.0),
                // Unknown system: left out.
                sv(ALL, 42, 7, 20.0),
            ],
        };
        let r = SvInfoReport {
            satellites: [r.satellites, vec![sv(ALL, system::BDS, 210, 25.0)]].concat(),
            ..r
        };
        let l = gnss_sv_infos(&r, &[5, 210], 77);
        assert_eq!(l.len(), 4);
        assert_eq!(
            l[0],
            GnssSvInfo {
                svid: 5,
                constellation: C::Gps,
                c_n0_dbhz: 31.5,
                baseband_c_n0_db_hz: 31.5,
                elevation_degrees: 30.0,
                azimuth_degrees: 120.0,
                sv_flag: sv_flags::USED_IN_FIX,
                elapsed_realtime: Some(ElapsedRealtime::at(77)),
            }
        );
        assert_eq!((l[1].svid, l[1].constellation), (6, C::Glonass));
        assert_eq!(
            (l[1].c_n0_dbhz, l[1].elevation_degrees, l[1].azimuth_degrees),
            (0.0, 0.0, 0.0)
        );
        assert_eq!(l[1].sv_flag, sv_flags::NONE);
        assert_eq!((l[2].svid, l[2].c_n0_dbhz), (5, 0.0));
        assert_eq!(l[2].sv_flag, sv_flags::NONE);
        assert_eq!((l[3].svid, l[3].constellation), (10, C::Beidou));
        assert_eq!(l[3].sv_flag, sv_flags::USED_IN_FIX);
    }

    #[test]
    fn used_needs_unique_ids() {
        // Per-system numbering: used id 5 could be either satellite.
        let r = SvInfoReport {
            altitude_assumed: false,
            satellites: vec![
                sv(ALL, system::GPS, 5, 30.0),
                sv(ALL, system::GALILEO, 5, 30.0),
            ],
        };
        let l = gnss_sv_infos(&r, &[5], 0);
        assert_eq!(l.len(), 2);
        assert!(l.iter().all(|s| s.sv_flag == sv_flags::NONE));
        // A satellite that is dropped anyway doesn't count.
        let r = SvInfoReport {
            altitude_assumed: false,
            satellites: vec![sv(ALL, system::GPS, 5, 30.0), sv(ALL, 42, 5, 30.0)],
        };
        assert_eq!(gnss_sv_infos(&r, &[5], 0)[0].sv_flag, sv_flags::USED_IN_FIX);
    }
}
