// SPDX-License-Identifier: Apache-2.0

//! LOC GNSS SV Info to `GnssSvInfo`.
//!
//! LOC names a satellite by its system ([`qmi::loc::system`]) and an id.
//! The ids are taken to follow the NMEA 0183 numbering (GPS 1-32, SBAS
//! 33-64 for PRN 120-151, GLONASS 65-96 for slots 1-32) and, for the newer
//! constellations, the offsets common in Qualcomm-based NMEA output
//! (BeiDou 201-263, Galileo 301-336). [`android_svid`] accepts both these
//! and Android's own ranges, so either numbering works; ids in neither
//! are dropped. The numbering is a **guess until the first hardware run**,
//! which lists the raw ids per system (they say nothing about the
//! position).

use crate::aidl::{sv_flags, ElapsedRealtime, GnssConstellationType, GnssSvInfo};
use qmi::loc::{nav_data, sv_valid, system, SvInfo, SvInfoReport};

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

/// The `GnssSvInfo.svid` for a LOC satellite id in `c`, in the ranges
/// the AIDL gives; `None` if the id fits no known numbering.
pub fn android_svid(c: GnssConstellationType, id: u16) -> Option<i32> {
    use GnssConstellationType as C;
    let id = i32::from(id);
    let svid = match (c, id) {
        (C::Gps, 1..=32) => id,
        (C::Sbas, 120..=158 | 183..=192) => id,
        (C::Sbas, 33..=64) => id + 87,
        (C::Glonass, 1..=25) => id,
        (C::Glonass, 65..=96) => id - 64,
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

/// The `GnssSvInfo` list for an SV Info report.
///
/// - A satellite without a valid system or id, or whose id doesn't map,
///   is left out.
/// - `USED_IN_FIX` for satellites whose LOC id is in `used` (the last
///   fix's [`qmi::loc::PositionReport::satellites_used`], same numbering).
/// - C/N0, elevation and azimuth are 0 when the modem didn't report them
///   (the AIDL allows C/N0 0 for satellites only searched for); negative
///   or non-finite C/N0 is 0 too. LOC has one C/N0 per satellite, so
///   `basebandCN0DbHz` (a mandatory field) gets the same value.
/// - Ephemeris and almanac flags from the navigation data per libqmi's
///   [`nav_data`] values (to check on hardware: after a fix, tracked
///   satellites should mostly have ephemeris).
pub fn gnss_sv_infos(r: &SvInfoReport, used: &[u16], elapsed_ns: i64) -> Vec<GnssSvInfo> {
    r.satellites
        .iter()
        .filter_map(|s| gnss_sv_info(s, used, elapsed_ns))
        .collect()
}

fn gnss_sv_info(s: &SvInfo, used: &[u16], elapsed_ns: i64) -> Option<GnssSvInfo> {
    let has = |bit| s.valid & bit != 0;
    if !has(sv_valid::SYSTEM) || !has(sv_valid::GNSS_SVID) {
        return None;
    }
    let c = constellation(s.system);
    let svid = android_svid(c, s.sv_id)?;
    let finite = |ok: bool, v: f32| if ok && v.is_finite() { v } else { 0.0 };
    let cn0 = finite(has(sv_valid::SNR), s.snr_dbhz).max(0.0);
    let mut flags = sv_flags::NONE;
    if has(sv_valid::SVINFO_MASK) {
        flags |= match s.nav_data {
            nav_data::HAS_EPHEMERIS => sv_flags::HAS_EPHEMERIS_DATA,
            nav_data::HAS_ALMANAC => sv_flags::HAS_ALMANAC_DATA,
            _ => sv_flags::NONE,
        };
    }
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
            nav_data: nav_data::HAS_EPHEMERIS,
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
        assert_eq!(android_svid(C::Glonass, 65), Some(1));
        assert_eq!(android_svid(C::Glonass, 88), Some(24));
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
        let mut almanac = sv(ALL, system::BDS, 210, 25.0);
        almanac.nav_data = nav_data::HAS_ALMANAC;
        let r = SvInfoReport {
            satellites: [r.satellites, vec![almanac]].concat(),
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
                sv_flag: sv_flags::HAS_EPHEMERIS_DATA | sv_flags::USED_IN_FIX,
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
        assert_eq!(l[2].sv_flag, sv_flags::HAS_EPHEMERIS_DATA);
        assert_eq!((l[3].svid, l[3].constellation), (10, C::Beidou));
        assert_eq!(
            l[3].sv_flag,
            sv_flags::HAS_ALMANAC_DATA | sv_flags::USED_IN_FIX
        );
    }
}
