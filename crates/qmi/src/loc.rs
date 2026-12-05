// SPDX-License-Identifier: Apache-2.0

//! QMI LOC (Location service, 0x10): the modem's GNSS engine.
//!
//! Message and TLV ids from libqmi's `data/qmi-service-loc.json`; enum and
//! mask values from libqmi's published API documentation. Requests get a
//! plain response; some report their outcome later in an indication with
//! the same message id ([`Loc::set_operation_mode`] waits for it). Fixes,
//! NMEA sentences and satellite lists arrive as indications after
//! [`Loc::register_events`] and [`Loc::start`].
//!
//! Positions and NMEA sentences (they carry the position) are
//! [`Sensitive`].

use crate::service::typed_client;
use crate::tlv::{LenPrefix, Reader};
use crate::{Decode, DecodeError, Error, Message, Sensitive, TlvWriter, Transport};
use std::time::Duration;

/// Message ids.
pub mod msg {
    pub const REGISTER_EVENTS: u16 = 0x0021;
    pub const START: u16 = 0x0022;
    pub const STOP: u16 = 0x0023;
    /// Indications.
    pub const POSITION_REPORT: u16 = 0x0024;
    pub const GNSS_SV_INFO: u16 = 0x0025;
    pub const NMEA: u16 = 0x0026;
    pub const ENGINE_STATE: u16 = 0x002b;
    /// Request, response and the indication carrying the outcome.
    pub const SET_OPERATION_MODE: u16 = 0x004a;
}

/// Register Events mask bits (`QmiLocEventRegistrationFlag`).
pub mod event {
    pub const POSITION_REPORT: u64 = 1 << 0;
    pub const GNSS_SV_INFO: u64 = 1 << 1;
    pub const NMEA: u64 = 1 << 2;
    pub const NI_NOTIFY_VERIFY_REQUEST: u64 = 1 << 3;
    pub const INJECT_TIME_REQUEST: u64 = 1 << 4;
    pub const INJECT_PREDICTED_ORBITS_REQUEST: u64 = 1 << 5;
    pub const INJECT_POSITION_REQUEST: u64 = 1 << 6;
    pub const ENGINE_STATE: u64 = 1 << 7;
}

/// `QmiLocOperationMode`.
pub mod operation_mode {
    pub const DEFAULT: u32 = 1;
    pub const MSB: u32 = 2;
    pub const MSA: u32 = 3;
    pub const STANDALONE: u32 = 4;
    pub const CELL_ID: u32 = 5;
}

/// `QmiLocFixRecurrenceType`.
pub mod recurrence {
    pub const PERIODIC: u32 = 1;
    pub const SINGLE: u32 = 2;
}

/// `QmiLocIntermediateReportState`.
pub mod intermediate_report {
    pub const ENABLE: u32 = 1;
    pub const DISABLE: u32 = 2;
}

/// `QmiLocIndicationStatus`: TLV 0x01 of the outcome indications.
pub mod status {
    pub const SUCCESS: u32 = 0;
    pub const GENERAL_FAILURE: u32 = 1;
    pub const UNSUPPORTED: u32 = 2;
    pub const INVALID_PARAMETER: u32 = 3;
    pub const ENGINE_BUSY: u32 = 4;
    pub const PHONE_OFFLINE: u32 = 5;
    pub const TIMEOUT: u32 = 6;
}

/// `QmiLocSessionStatus` (Position Report TLV 0x01).
pub mod session_status {
    pub const SUCCESS: u32 = 0;
    pub const IN_PROGRESS: u32 = 1;
    pub const GENERAL_FAILURE: u32 = 2;
    pub const TIMEOUT: u32 = 3;
    pub const USER_END: u32 = 4;
    pub const BAD_PARAMETER: u32 = 5;
    pub const PHONE_OFFLINE: u32 = 6;
    pub const ENGINE_LOCKED: u32 = 7;
}

/// `QmiLocEngineState`.
pub mod engine_state {
    pub const ON: u32 = 1;
    pub const OFF: u32 = 2;
}

/// `QmiLocSystem` (satellite constellation).
pub mod system {
    pub const GPS: u32 = 1;
    pub const GALILEO: u32 = 2;
    pub const SBAS: u32 = 3;
    pub const COMPASS: u32 = 4;
    pub const GLONASS: u32 = 5;
    pub const BDS: u32 = 6;
    pub const QZSS: u32 = 7;

    pub fn name(v: u32) -> &'static str {
        match v {
            GPS => "gps",
            GALILEO => "galileo",
            SBAS => "sbas",
            COMPASS => "compass",
            GLONASS => "glonass",
            BDS => "bds",
            QZSS => "qzss",
            _ => "?",
        }
    }
}

/// `QmiLocSatelliteStatus`.
pub mod sv_status {
    pub const IDLE: u32 = 0;
    pub const SEARCH: u32 = 1;
    pub const TRACK: u32 = 2;
}

/// `QmiLocHealthStatus`.
pub mod health {
    pub const UNHEALTHY: u8 = 0;
    pub const HEALTHY: u8 = 1;
}

/// `QmiLocNavigationData`: which orbit data the engine has for a
/// satellite ([`SvInfo::nav_data`], valid with [`sv_valid::SVINFO_MASK`]).
/// libqmi documents these as enum values; other descriptions of LOC treat
/// the byte as a bit mask (bit 0 ephemeris, bit 1 almanac). Not checked
/// against a modem yet.
pub mod nav_data {
    pub const HAS_EPHEMERIS: u8 = 0;
    pub const HAS_ALMANAC: u8 = 1;
}

/// `QmiLocSatelliteValidInformation` bits: which [`SvInfo`] fields hold
/// data.
pub mod sv_valid {
    pub const SYSTEM: u32 = 1 << 0;
    pub const GNSS_SVID: u32 = 1 << 1;
    pub const HEALTH_STATUS: u32 = 1 << 2;
    pub const PROCESS_STATUS: u32 = 1 << 3;
    pub const SVINFO_MASK: u32 = 1 << 4;
    pub const ELEVATION: u32 = 1 << 5;
    pub const AZIMUTH: u32 = 1 << 6;
    pub const SNR: u32 = 1 << 7;
}

/// Register Events request: TLV 0x01, [`event`] bits.
pub fn register_events_request(mask: u64) -> Vec<u8> {
    TlvWriter::new()
        .put(0x01, &mask)
        .finish()
        .expect("fixed size")
}

/// Set Operation Mode request.
pub fn set_operation_mode_request(mode: u32) -> Vec<u8> {
    TlvWriter::new()
        .put(0x01, &mode)
        .finish()
        .expect("fixed size")
}

/// Start request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Start {
    /// TLV 0x01: the client's id for this session, echoed in reports.
    pub session_id: u8,
    /// TLV 0x10, [`recurrence`].
    pub recurrence: Option<u32>,
    /// TLV 0x12, [`intermediate_report`].
    pub intermediate_reports: Option<u32>,
    /// TLV 0x13, milliseconds.
    pub min_interval_ms: Option<u32>,
}

impl Start {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = TlvWriter::new();
        w.put(0x01, &self.session_id);
        if let Some(v) = self.recurrence {
            w.put(0x10, &v);
        }
        if let Some(v) = self.intermediate_reports {
            w.put(0x12, &v);
        }
        if let Some(v) = self.min_interval_ms {
            w.put(0x13, &v);
        }
        w.finish().expect("small fixed-size TLVs")
    }
}

/// Stop request.
pub fn stop_request(session_id: u8) -> Vec<u8> {
    TlvWriter::new()
        .put(0x01, &session_id)
        .finish()
        .expect("one byte")
}

/// The [`status`] in TLV 0x01 of an outcome indication.
pub fn indication_status(m: &Message) -> Result<u32, DecodeError> {
    m.require(0x01)
}

/// NMEA indication: TLV 0x01, one or more sentences (`$...*hh`, CR LF
/// separated), NUL padding dropped. Sensitive: GGA, RMC and GNS sentences
/// hold the position.
pub fn parse_nmea(m: &Message) -> Result<Sensitive<String>, DecodeError> {
    m.decode_tlv(0x01, |r| Ok(r.lossy_string()))?
        .map(Sensitive::new)
        .ok_or(DecodeError::MissingTlv(0x01))
}

/// Engine State indication: [`engine_state`].
pub fn parse_engine_state(m: &Message) -> Result<u32, DecodeError> {
    m.require(0x01)
}

/// One satellite of the GNSS SV Info indication.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SvInfo {
    /// [`sv_valid`] bits.
    pub valid: u32,
    /// [`system`].
    pub system: u32,
    pub sv_id: u16,
    pub health: u8,
    /// [`sv_status`].
    pub status: u32,
    pub nav_data: u8,
    pub elevation_deg: f32,
    pub azimuth_deg: f32,
    /// C/N0 in dB-Hz.
    pub snr_dbhz: f32,
}

impl Decode for SvInfo {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(SvInfo {
            valid: r.read()?,
            system: r.read()?,
            sv_id: r.read()?,
            health: r.read()?,
            status: r.read()?,
            nav_data: r.read()?,
            elevation_deg: r.read()?,
            azimuth_deg: r.read()?,
            snr_dbhz: r.read()?,
        })
    }
}

/// GNSS SV Info indication.
#[derive(Debug, Clone, PartialEq)]
pub struct SvInfoReport {
    /// TLV 0x01.
    pub altitude_assumed: bool,
    /// TLV 0x10; empty if absent.
    pub satellites: Vec<SvInfo>,
}

impl SvInfoReport {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        Ok(SvInfoReport {
            altitude_assumed: m.require(0x01)?,
            satellites: m
                .decode_tlv(0x10, |r| r.var_array(LenPrefix::U8))?
                .unwrap_or_default(),
        })
    }
}

/// GPS week and time of week (Position Report TLV 0x27).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpsTime {
    /// Weeks since 1980-01-06 00:00:00 GPS time.
    pub weeks: u16,
    pub time_of_week_ms: u32,
}

impl Decode for GpsTime {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(GpsTime {
            weeks: r.read()?,
            time_of_week_ms: r.read()?,
        })
    }
}

/// `QmiLocTechnologyUsed` bits (Position Report TLV 0x23).
pub mod technology {
    pub const SATELLITE: u32 = 1 << 0;
    pub const CELLULAR: u32 = 1 << 1;
    pub const WIFI: u32 = 1 << 2;
    pub const SENSORS: u32 = 1 << 3;
    pub const REFERENCE_LOCATION: u32 = 1 << 4;
    pub const INJECTED_POSITION: u32 = 1 << 5;
    pub const AFLT: u32 = 1 << 6;
    pub const HYBRID: u32 = 1 << 7;
}

/// Position Report indication, the fields a GNSS HAL needs. The position
/// (latitude, longitude, altitude) is [`Sensitive`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PositionReport {
    /// TLV 0x01, [`session_status`].
    pub session_status: u32,
    /// TLV 0x02.
    pub session_id: u8,
    /// TLV 0x10, degrees.
    pub latitude: Option<Sensitive<f64>>,
    /// TLV 0x11, degrees.
    pub longitude: Option<Sensitive<f64>>,
    /// TLV 0x12, metres (circular).
    pub horizontal_uncertainty_m: Option<f32>,
    /// TLV 0x16, percent.
    pub horizontal_confidence_pct: Option<u8>,
    /// TLV 0x18, metres per second.
    pub horizontal_speed_mps: Option<f32>,
    /// TLV 0x19, metres per second.
    pub speed_uncertainty_mps: Option<f32>,
    /// TLV 0x1a, metres above the WGS-84 ellipsoid.
    pub altitude_ellipsoid_m: Option<Sensitive<f32>>,
    /// TLV 0x1c, metres.
    pub vertical_uncertainty_m: Option<f32>,
    /// TLV 0x1d, percent.
    pub vertical_confidence_pct: Option<u8>,
    /// TLV 0x20, degrees.
    pub heading_deg: Option<f32>,
    /// TLV 0x21, degrees.
    pub heading_uncertainty_deg: Option<f32>,
    /// TLV 0x23, [`technology`] bits.
    pub technology_used: Option<u32>,
    /// TLV 0x25, milliseconds since the Unix epoch.
    pub utc_timestamp_ms: Option<u64>,
    /// TLV 0x26, GPS-UTC leap seconds.
    pub leap_seconds: Option<u8>,
    /// TLV 0x27.
    pub gps_time: Option<GpsTime>,
    /// TLV 0x2c, satellite ids used in the fix.
    pub satellites_used: Vec<u16>,
    /// TLV 0x2d: the altitude was assumed, not measured.
    pub altitude_assumed: Option<bool>,
}

impl PositionReport {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        Ok(PositionReport {
            session_status: m.require(0x01)?,
            session_id: m.require(0x02)?,
            latitude: m.get::<f64>(0x10)?.map(Sensitive::new),
            longitude: m.get::<f64>(0x11)?.map(Sensitive::new),
            horizontal_uncertainty_m: m.get(0x12)?,
            horizontal_confidence_pct: m.get(0x16)?,
            horizontal_speed_mps: m.get(0x18)?,
            speed_uncertainty_mps: m.get(0x19)?,
            altitude_ellipsoid_m: m.get::<f32>(0x1a)?.map(Sensitive::new),
            vertical_uncertainty_m: m.get(0x1c)?,
            vertical_confidence_pct: m.get(0x1d)?,
            heading_deg: m.get(0x20)?,
            heading_uncertainty_deg: m.get(0x21)?,
            technology_used: m.get(0x23)?,
            utc_timestamp_ms: m.get(0x25)?,
            leap_seconds: m.get(0x26)?,
            gps_time: m.get(0x27)?,
            satellites_used: m
                .decode_tlv(0x2c, |r| r.var_array(LenPrefix::U8))?
                .unwrap_or_default(),
            altitude_assumed: m.get(0x2d)?,
        })
    }

    /// A final fix with a position in it.
    pub fn has_fix(&self) -> bool {
        self.session_status == session_status::SUCCESS
            && self.latitude.is_some()
            && self.longitude.is_some()
    }
}

typed_client!(
    /// LOC client.
    Loc,
    crate::service::LOC
);

impl<T: Transport> Loc<T> {
    /// Chooses the indications to receive ([`event`] bits).
    pub fn register_events(&mut self, mask: u64, timeout: Duration) -> Result<(), Error> {
        self.client.call(
            msg::REGISTER_EVENTS,
            &register_events_request(mask),
            timeout,
        )?;
        Ok(())
    }

    /// Sets the operation mode and waits up to `timeout` (in all) for the
    /// outcome indication; returns its [`status`]. An outcome left queued
    /// by an earlier call that timed out is dropped first, see
    /// [`crate::Client::call_and_wait`]. Other indications that arrive
    /// meanwhile go to the handler if one is set, else stay queued.
    pub fn set_operation_mode(&mut self, mode: u32, timeout: Duration) -> Result<u32, Error> {
        let ind = self
            .client
            .call_and_wait(
                msg::SET_OPERATION_MODE,
                &set_operation_mode_request(mode),
                msg::SET_OPERATION_MODE,
                timeout,
            )?
            .ok_or(Error::Timeout)?;
        Ok(indication_status(&ind)?)
    }

    /// Starts a positioning session.
    pub fn start(&mut self, req: &Start, timeout: Duration) -> Result<(), Error> {
        self.client.call(msg::START, &req.encode(), timeout)?;
        Ok(())
    }

    pub fn stop(&mut self, session_id: u8, timeout: Duration) -> Result<(), Error> {
        self.client
            .call(msg::STOP, &stop_request(session_id), timeout)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::testutil::*;
    use crate::{Client, Encode, MessageType};

    #[test]
    fn requests_bytes() {
        assert_eq!(
            register_events_request(event::NMEA | event::GNSS_SV_INFO | event::ENGINE_STATE),
            [0x01, 8, 0, 0x86, 0, 0, 0, 0, 0, 0, 0]
        );
        let start = Start {
            session_id: 1,
            recurrence: Some(recurrence::PERIODIC),
            intermediate_reports: None,
            min_interval_ms: Some(1000),
        };
        assert_eq!(
            start.encode(),
            [0x01, 1, 0, 1, 0x10, 4, 0, 1, 0, 0, 0, 0x13, 4, 0, 0xe8, 0x03, 0, 0]
        );
        assert_eq!(stop_request(1), [0x01, 1, 0, 1]);
    }

    #[test]
    fn set_operation_mode_waits_for_outcome() {
        let mock = service(vec![
            (msg::REGISTER_EVENTS, vec![], vec![]),
            (
                msg::SET_OPERATION_MODE,
                vec![],
                vec![
                    // An NMEA sentence first: stays queued.
                    (msg::NMEA, [&[0x01, 6, 0][..], b"$GPXX\0"].concat()),
                    (msg::SET_OPERATION_MODE, vec![0x01, 4, 0, 0, 0, 0, 0]),
                ],
            ),
            (msg::START, vec![], vec![]),
            (msg::STOP, vec![], vec![]),
        ]);
        let mut loc = Loc::new(Client::new(&mock, SERVER));
        loc.register_events(event::NMEA, T).unwrap();
        assert_eq!(
            loc.set_operation_mode(operation_mode::STANDALONE, T)
                .unwrap(),
            status::SUCCESS
        );
        assert_eq!(
            sent_payload(&mock, 1),
            (msg::SET_OPERATION_MODE, vec![0x01, 4, 0, 4, 0, 0, 0])
        );
        let nmea = loc.client().next_indication(Some(T)).unwrap().unwrap();
        assert_eq!(parse_nmea(&nmea).unwrap().expose(), "$GPXX");
        let start = Start {
            session_id: 7,
            recurrence: None,
            intermediate_reports: None,
            min_interval_ms: None,
        };
        loc.start(&start, T).unwrap();
        loc.stop(7, T).unwrap();
        assert_eq!(sent_payload(&mock, 3), (msg::STOP, vec![0x01, 1, 0, 7]));
    }

    #[test]
    fn outcome_indication_missing() {
        let mock = service(vec![(msg::SET_OPERATION_MODE, vec![], vec![])]);
        let mut loc = Loc::new(Client::new(&mock, SERVER));
        assert!(matches!(
            loc.set_operation_mode(operation_mode::STANDALONE, T),
            Err(Error::Timeout)
        ));
    }

    #[test]
    fn stale_outcome_is_dropped() {
        let mock = service(vec![(
            msg::SET_OPERATION_MODE,
            vec![],
            vec![(msg::SET_OPERATION_MODE, vec![0x01, 4, 0, 0, 0, 0, 0])],
        )]);
        // The outcome of an earlier call that timed out, already queued.
        mock.push(
            SERVER,
            indication(msg::SET_OPERATION_MODE, &[0x01, 4, 0, 5, 0, 0, 0]),
        );
        let mut loc = Loc::new(Client::new(&mock, SERVER));
        assert!(loc.client().process(Some(T)).unwrap());
        assert_eq!(
            loc.set_operation_mode(operation_mode::STANDALONE, T)
                .unwrap(),
            status::SUCCESS
        );
    }

    #[test]
    fn outcome_before_response_not_lost_to_handler() {
        use crate::message::Header;
        use std::sync::{Arc, Mutex};
        let mock = crate::transport::mock::Mock::default();
        mock.respond_with(|_, req| {
            let h = Header::decode(req).unwrap();
            vec![
                (SERVER, indication(msg::NMEA, &[0x01, 1, 0, 0])),
                (SERVER, indication(h.msg_id, &[0x01, 4, 0, 0, 0, 0, 0])),
                (SERVER, response(h.txn_id, h.msg_id, &[])),
            ]
        });
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut loc = Loc::new(Client::new(&mock, SERVER));
        let s = seen.clone();
        loc.client()
            .set_indication_handler(move |m| s.lock().unwrap().push(m.msg_id()));
        assert_eq!(
            loc.set_operation_mode(operation_mode::STANDALONE, T)
                .unwrap(),
            status::SUCCESS
        );
        assert_eq!(*seen.lock().unwrap(), [msg::NMEA]);
    }

    fn sv(system: u32, id: u16, status: u32, snr: f32) -> Vec<u8> {
        let mut v = Vec::new();
        (sv_valid::SYSTEM | sv_valid::GNSS_SVID | sv_valid::SNR).encode(&mut v);
        system.encode(&mut v);
        id.encode(&mut v);
        1u8.encode(&mut v);
        status.encode(&mut v);
        0u8.encode(&mut v);
        45.0f32.encode(&mut v);
        180.0f32.encode(&mut v);
        snr.encode(&mut v);
        v
    }

    #[test]
    fn sv_info() {
        let mut list = vec![2u8];
        list.extend(sv(system::GPS, 5, sv_status::TRACK, 31.5));
        list.extend(sv(system::GLONASS, 70, sv_status::SEARCH, 0.0));
        assert_eq!(list.len(), 1 + 2 * 28);
        let mut tlvs = vec![0x01, 1, 0, 0, 0x10, list.len() as u8, 0];
        tlvs.extend(list);
        let m = parsed(MessageType::Indication, msg::GNSS_SV_INFO, &tlvs);
        let r = SvInfoReport::parse(&m).unwrap();
        assert!(!r.altitude_assumed);
        assert_eq!(r.satellites.len(), 2);
        assert_eq!(
            (
                r.satellites[0].system,
                r.satellites[0].sv_id,
                r.satellites[0].snr_dbhz
            ),
            (system::GPS, 5, 31.5)
        );
        assert_eq!(r.satellites[1].status, sv_status::SEARCH);
        assert_eq!(r.satellites[1].elevation_deg, 45.0);

        // No list: no satellites.
        let m = parsed(MessageType::Indication, msg::GNSS_SV_INFO, &[0x01, 1, 0, 1]);
        assert!(SvInfoReport::parse(&m).unwrap().satellites.is_empty());
    }

    #[test]
    fn position_report_hides_position() {
        let mut w = TlvWriter::new();
        // A made-up position (0.5, 0.25), not a real place.
        w.put(0x01, &session_status::SUCCESS)
            .put(0x02, &1u8)
            .put(0x10, &0.5f64)
            .put(0x11, &0.25f64)
            .put(0x12, &12.0f32)
            .put(0x16, &68u8)
            .put(0x18, &1.5f32)
            .put(0x20, &90.0f32)
            .put(0x23, &technology::SATELLITE)
            .put(0x26, &18u8)
            .put_bytes(0x27, &[0x10, 0x09, 0x40, 0x42, 0x0f, 0x00])
            .put_var_array(0x2c, &[3u16, 5, 9], LenPrefix::U8)
            .put(0x2d, &false);
        let m = parsed(
            MessageType::Indication,
            msg::POSITION_REPORT,
            &w.finish().unwrap(),
        );
        let p = PositionReport::parse(&m).unwrap();
        assert!(p.has_fix());
        assert_eq!(*p.latitude.unwrap().expose(), 0.5);
        assert_eq!(p.horizontal_uncertainty_m, Some(12.0));
        assert_eq!(p.satellites_used, [3, 5, 9]);
        assert_eq!(p.horizontal_confidence_pct, Some(68));
        assert_eq!(
            (p.horizontal_speed_mps, p.heading_deg),
            (Some(1.5), Some(90.0))
        );
        assert_eq!(p.technology_used, Some(technology::SATELLITE));
        assert_eq!(
            (p.leap_seconds, p.gps_time),
            (
                Some(18),
                Some(GpsTime {
                    weeks: 0x0910,
                    time_of_week_ms: 1_000_000
                })
            )
        );
        assert_eq!(p.altitude_assumed, Some(false));
        assert_eq!(p.vertical_uncertainty_m, None);
        assert!(!format!("{p:?}").contains("0.25"));

        let m = parsed(
            MessageType::Indication,
            msg::POSITION_REPORT,
            &[0x01, 4, 0, 1, 0, 0, 0, 0x02, 1, 0, 1],
        );
        let p = PositionReport::parse(&m).unwrap();
        assert_eq!(p.session_status, session_status::IN_PROGRESS);
        assert!(!p.has_fix());
    }

    #[test]
    fn engine_state_and_nmea() {
        let m = parsed(
            MessageType::Indication,
            msg::ENGINE_STATE,
            &[0x01, 4, 0, 1, 0, 0, 0],
        );
        assert_eq!(parse_engine_state(&m), Ok(engine_state::ON));
        let m = parsed(MessageType::Indication, msg::NMEA, &[]);
        assert_eq!(parse_nmea(&m), Err(DecodeError::MissingTlv(0x01)));
    }
}
