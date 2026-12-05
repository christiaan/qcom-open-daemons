// SPDX-License-Identifier: Apache-2.0

//! QMI DMS (Device Management Service, 0x02): firmware revision, device
//! ids and the modem's operating mode (radio power).
//!
//! Message and TLV ids from libqmi's `data/qmi-service-dms.json`; enum
//! values from libqmi's published API documentation.

use crate::service::typed_client;
use crate::{DecodeError, Error, Message, Sensitive, TlvWriter, Transport};
use std::time::Duration;

/// Message ids.
pub mod msg {
    /// Set Event Report request and the Event Report indication.
    pub const EVENT_REPORT: u16 = 0x0001;
    pub const GET_REVISION: u16 = 0x0023;
    pub const GET_IDS: u16 = 0x0025;
    pub const GET_OPERATING_MODE: u16 = 0x002d;
    pub const SET_OPERATING_MODE: u16 = 0x002e;
}

/// Operating mode values (`QmiDmsOperatingMode`).
pub mod operating_mode {
    pub const ONLINE: u8 = 0;
    pub const LOW_POWER: u8 = 1;
    pub const FACTORY_TEST: u8 = 2;
    pub const OFFLINE: u8 = 3;
    pub const RESETTING: u8 = 4;
    pub const SHUTTING_DOWN: u8 = 5;
    pub const PERSISTENT_LOW_POWER: u8 = 6;
    pub const MODE_ONLY_LOW_POWER: u8 = 7;

    pub fn name(v: u8) -> &'static str {
        match v {
            ONLINE => "online",
            LOW_POWER => "low-power",
            FACTORY_TEST => "factory-test",
            OFFLINE => "offline",
            RESETTING => "resetting",
            SHUTTING_DOWN => "shutting-down",
            PERSISTENT_LOW_POWER => "persistent-low-power",
            MODE_ONLY_LOW_POWER => "mode-only-low-power",
            _ => "?",
        }
    }
}

/// Get IDs response. Every id is [`Sensitive`]; absent TLVs are `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceIds {
    /// TLV 0x10 (CDMA).
    pub esn: Option<Sensitive<String>>,
    /// TLV 0x11, 15 digits.
    pub imei: Option<Sensitive<String>>,
    /// TLV 0x12 (CDMA).
    pub meid: Option<Sensitive<String>>,
    /// TLV 0x13, IMEI software version (two digits).
    pub imei_sv: Option<Sensitive<String>>,
}

impl DeviceIds {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        let s = |t| -> Result<Option<Sensitive<String>>, DecodeError> {
            Ok(m.decode_tlv(t, |r| Ok(r.lossy_string()))?
                .map(Sensitive::new))
        };
        Ok(DeviceIds {
            esn: s(0x10)?,
            imei: s(0x11)?,
            meid: s(0x12)?,
            imei_sv: s(0x13)?,
        })
    }
}

/// Get Operating Mode response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperatingMode {
    /// TLV 0x01, one of [`operating_mode`].
    pub mode: u8,
    /// TLV 0x10, a bit mask of offline reasons.
    pub offline_reason: Option<u16>,
    /// TLV 0x11.
    pub hardware_restricted: Option<bool>,
}

impl OperatingMode {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        Ok(OperatingMode {
            mode: m.require(0x01)?,
            offline_reason: m.get(0x10)?,
            hardware_restricted: m.get(0x11)?,
        })
    }
}

/// Event Report indication: the fields this crate reads. The modem sends
/// it for the events enabled with [`set_event_report_request`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EventReport {
    /// TLV 0x14, one of [`operating_mode`].
    pub operating_mode: Option<u8>,
}

impl EventReport {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        Ok(EventReport {
            operating_mode: m.get(0x14)?,
        })
    }
}

/// Set Event Report request that turns operating mode reporting (TLV
/// 0x14) on or off and leaves the other events as they are.
pub fn set_event_report_request(operating_mode: bool) -> Vec<u8> {
    TlvWriter::new()
        .put(0x14, &operating_mode)
        .finish()
        .expect("one byte")
}

/// Set Operating Mode request.
pub fn set_operating_mode_request(mode: u8) -> Vec<u8> {
    TlvWriter::new()
        .put(0x01, &mode)
        .finish()
        .expect("one byte")
}

typed_client!(
    /// DMS client.
    Dms,
    crate::service::DMS
);

impl<T: Transport> Dms<T> {
    /// Firmware revision string (Get Revision, TLV 0x01). Not sensitive:
    /// it names the modem firmware build.
    pub fn revision(&mut self, timeout: Duration) -> Result<String, Error> {
        let m = self.client.call(msg::GET_REVISION, &[], timeout)?;
        Ok(m.decode_tlv(0x01, |r| Ok(r.lossy_string()))?
            .ok_or(DecodeError::MissingTlv(0x01))?)
    }

    /// IMEI and the other device ids.
    pub fn ids(&mut self, timeout: Duration) -> Result<DeviceIds, Error> {
        let m = self.client.call(msg::GET_IDS, &[], timeout)?;
        Ok(DeviceIds::parse(&m)?)
    }

    pub fn operating_mode(&mut self, timeout: Duration) -> Result<OperatingMode, Error> {
        let m = self.client.call(msg::GET_OPERATING_MODE, &[], timeout)?;
        Ok(OperatingMode::parse(&m)?)
    }

    /// Turns Event Report indications for operating mode changes on or
    /// off; they arrive on the underlying [`crate::Client`].
    pub fn set_event_report(
        &mut self,
        operating_mode: bool,
        timeout: Duration,
    ) -> Result<(), Error> {
        self.client.call(
            msg::EVENT_REPORT,
            &set_event_report_request(operating_mode),
            timeout,
        )?;
        Ok(())
    }

    /// Sets the operating mode: [`operating_mode::ONLINE`] turns the radio
    /// on, [`operating_mode::LOW_POWER`] off.
    pub fn set_operating_mode(&mut self, mode: u8, timeout: Duration) -> Result<(), Error> {
        self.client.call(
            msg::SET_OPERATING_MODE,
            &set_operating_mode_request(mode),
            timeout,
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::testutil::*;
    use crate::Client;

    #[test]
    fn revision_ids_and_mode() {
        let mock = service(vec![
            (
                msg::GET_REVISION,
                b"\x01\x0a\x00FW-1.2.3\x00\x00"[..].to_vec(),
                vec![],
            ),
            (
                msg::GET_IDS,
                [&[0x11, 15, 0][..], b"000000000000001", &[0x13, 2, 0], b"01"].concat(),
                vec![],
            ),
            (
                msg::GET_OPERATING_MODE,
                vec![0x01, 1, 0, 1, 0x10, 2, 0, 0x02, 0x00],
                vec![],
            ),
            (msg::SET_OPERATING_MODE, vec![], vec![]),
        ]);
        let mut dms = Dms::new(Client::new(&mock, SERVER));
        // NUL padding after the string is dropped.
        assert_eq!(dms.revision(T).unwrap(), "FW-1.2.3");
        let ids = dms.ids(T).unwrap();
        assert_eq!(ids.imei.as_ref().unwrap().expose(), "000000000000001");
        assert_eq!(ids.imei_sv.as_ref().unwrap().expose(), "01");
        assert_eq!(ids.esn, None);
        assert!(!format!("{ids:?}").contains("0000001"));
        assert_eq!(
            dms.operating_mode(T).unwrap(),
            OperatingMode {
                mode: operating_mode::LOW_POWER,
                offline_reason: Some(2),
                hardware_restricted: None,
            }
        );
        dms.set_operating_mode(operating_mode::ONLINE, T).unwrap();
        assert_eq!(
            sent_payload(&mock, 3),
            (msg::SET_OPERATING_MODE, vec![0x01, 1, 0, 0])
        );
        assert_eq!(sent_payload(&mock, 0), (msg::GET_REVISION, vec![]));
    }

    #[test]
    fn event_report() {
        assert_eq!(set_event_report_request(true), vec![0x14, 1, 0, 1]);
        let m = parsed(
            crate::MessageType::Indication,
            msg::EVENT_REPORT,
            &[0x15, 1, 0, 1, 0x14, 1, 0, 1],
        );
        assert_eq!(
            EventReport::parse(&m).unwrap().operating_mode,
            Some(operating_mode::LOW_POWER)
        );
        let m = parsed(crate::MessageType::Indication, msg::EVENT_REPORT, &[]);
        assert_eq!(EventReport::parse(&m), Ok(EventReport::default()));
    }

    #[test]
    fn revision_with_nul() {
        let m = parsed(
            crate::MessageType::Response,
            msg::GET_REVISION,
            &[0x01, 4, 0, b'a', b'b', 0, 0],
        );
        assert_eq!(
            m.decode_tlv(0x01, |r| Ok(r.lossy_string())),
            Ok(Some("ab".into()))
        );
    }
}
