// SPDX-License-Identifier: Apache-2.0

//! QMI UIM (User Identity Module service, 0x0b): card and application
//! status, and its indication.
//!
//! Message and TLV ids from libqmi's `data/qmi-service-uim.json`; enum
//! values from libqmi's published API documentation. Card status holds no
//! personal data (no ICCID or IMSI; reading those is Read Transparent,
//! not here).

use crate::service::typed_client;
use crate::tlv::{LenPrefix, Reader};
use crate::{Decode, DecodeError, Error, Message, TlvWriter, Transport};
use std::time::Duration;

/// Message ids.
pub mod msg {
    pub const REGISTER_EVENTS: u16 = 0x002e;
    pub const GET_CARD_STATUS: u16 = 0x002f;
    /// Indication.
    pub const CARD_STATUS: u16 = 0x0032;
}

/// Register Events mask bits (`QmiUimEventRegistrationFlag`).
pub mod event {
    pub const CARD_STATUS: u32 = 1 << 0;
    pub const SAP_CONNECTION: u32 = 1 << 1;
    pub const EXTENDED_CARD_STATUS: u32 = 1 << 2;
}

/// `QmiUimCardState`.
pub mod card_state {
    pub const ABSENT: u8 = 0;
    pub const PRESENT: u8 = 1;
    pub const ERROR: u8 = 2;

    pub fn name(v: u8) -> &'static str {
        match v {
            ABSENT => "absent",
            PRESENT => "present",
            ERROR => "error",
            _ => "?",
        }
    }
}

/// `QmiUimPinState`.
pub mod pin_state {
    pub const NOT_INITIALIZED: u8 = 0;
    pub const ENABLED_NOT_VERIFIED: u8 = 1;
    pub const ENABLED_VERIFIED: u8 = 2;
    pub const DISABLED: u8 = 3;
    pub const BLOCKED: u8 = 4;
    pub const PERMANENTLY_BLOCKED: u8 = 5;

    pub fn name(v: u8) -> &'static str {
        match v {
            NOT_INITIALIZED => "not-initialized",
            ENABLED_NOT_VERIFIED => "enabled-not-verified",
            ENABLED_VERIFIED => "enabled-verified",
            DISABLED => "disabled",
            BLOCKED => "blocked",
            PERMANENTLY_BLOCKED => "permanently-blocked",
            _ => "?",
        }
    }
}

/// `QmiUimCardApplicationType`.
pub mod app_type {
    pub const UNKNOWN: u8 = 0;
    pub const SIM: u8 = 1;
    pub const USIM: u8 = 2;
    pub const RUIM: u8 = 3;
    pub const CSIM: u8 = 4;
    pub const ISIM: u8 = 5;

    pub fn name(v: u8) -> &'static str {
        match v {
            SIM => "sim",
            USIM => "usim",
            RUIM => "ruim",
            CSIM => "csim",
            ISIM => "isim",
            _ => "unknown",
        }
    }
}

/// `QmiUimCardApplicationState`.
pub mod app_state {
    pub const UNKNOWN: u8 = 0;
    pub const DETECTED: u8 = 1;
    pub const PIN1_OR_UPIN_REQUIRED: u8 = 2;
    pub const PUK1_OR_PUK_REQUIRED: u8 = 3;
    pub const CHECK_PERSONALIZATION: u8 = 4;
    pub const PIN1_BLOCKED: u8 = 5;
    pub const ILLEGAL: u8 = 6;
    pub const READY: u8 = 7;

    pub fn name(v: u8) -> &'static str {
        match v {
            DETECTED => "detected",
            PIN1_OR_UPIN_REQUIRED => "pin-required",
            PUK1_OR_PUK_REQUIRED => "puk-required",
            CHECK_PERSONALIZATION => "check-personalization",
            PIN1_BLOCKED => "pin-blocked",
            ILLEGAL => "illegal",
            READY => "ready",
            _ => "unknown",
        }
    }
}

/// One application on a card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Application {
    /// [`app_type`].
    pub app_type: u8,
    /// [`app_state`].
    pub state: u8,
    pub personalization_state: u8,
    pub personalization_feature: u8,
    pub personalization_retries: u8,
    pub personalization_unblock_retries: u8,
    /// Application identifier (AID): names the application (e.g. USIM),
    /// not the subscriber.
    pub aid: Vec<u8>,
    pub upin_replaces_pin1: bool,
    pub pin1_state: u8,
    pub pin1_retries: u8,
    pub puk1_retries: u8,
    pub pin2_state: u8,
    pub pin2_retries: u8,
    pub puk2_retries: u8,
}

impl Decode for Application {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Application {
            app_type: r.read()?,
            state: r.read()?,
            personalization_state: r.read()?,
            personalization_feature: r.read()?,
            personalization_retries: r.read()?,
            personalization_unblock_retries: r.read()?,
            aid: r.prefixed_bytes(LenPrefix::U8)?.to_vec(),
            upin_replaces_pin1: r.read()?,
            pin1_state: r.read()?,
            pin1_retries: r.read()?,
            puk1_retries: r.read()?,
            pin2_state: r.read()?,
            pin2_retries: r.read()?,
            puk2_retries: r.read()?,
        })
    }
}

/// One card slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    /// [`card_state`].
    pub state: u8,
    /// [`pin_state`] of the universal PIN.
    pub upin_state: u8,
    pub upin_retries: u8,
    pub upuk_retries: u8,
    /// `QmiUimCardError`, meaningful when `state` is [`card_state::ERROR`].
    pub error: u8,
    pub applications: Vec<Application>,
}

impl Decode for Card {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Card {
            state: r.read()?,
            upin_state: r.read()?,
            upin_retries: r.read()?,
            upuk_retries: r.read()?,
            error: r.read()?,
            applications: r.var_array(LenPrefix::U8)?,
        })
    }
}

/// Index of the primary/secondary session application: card (slot) in the
/// high byte, application in the low byte; [`AppIndex::NONE`] for none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppIndex(pub u16);

impl AppIndex {
    pub const NONE: AppIndex = AppIndex(0xffff);

    /// `(card, application)`, or `None` for no application.
    pub fn get(self) -> Option<(u8, u8)> {
        (self != Self::NONE).then_some(((self.0 >> 8) as u8, self.0 as u8))
    }
}

/// Card Status (TLV 0x10 of the Get Card Status response and of the Card
/// Status indication).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardStatus {
    pub index_gw_primary: AppIndex,
    pub index_1x_primary: AppIndex,
    pub index_gw_secondary: AppIndex,
    pub index_1x_secondary: AppIndex,
    pub cards: Vec<Card>,
}

impl Decode for CardStatus {
    fn decode(r: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(CardStatus {
            index_gw_primary: AppIndex(r.read()?),
            index_1x_primary: AppIndex(r.read()?),
            index_gw_secondary: AppIndex(r.read()?),
            index_1x_secondary: AppIndex(r.read()?),
            cards: r.var_array(LenPrefix::U8)?,
        })
    }
}

impl CardStatus {
    /// From a Get Card Status response or a Card Status indication.
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        m.require(0x10)
    }

    /// The application at `index`, if there is one.
    pub fn app(&self, index: AppIndex) -> Option<&Application> {
        let (card, app) = index.get()?;
        self.cards
            .get(card as usize)?
            .applications
            .get(app as usize)
    }
}

/// Register Events request.
pub fn register_events_request(mask: u32) -> Vec<u8> {
    TlvWriter::new()
        .put(0x01, &mask)
        .finish()
        .expect("fixed size")
}

typed_client!(
    /// UIM client. [`msg::CARD_STATUS`] indications arrive on the
    /// underlying [`crate::Client`] after [`Uim::register_events`] with
    /// [`event::CARD_STATUS`].
    Uim,
    crate::service::UIM
);

impl<T: Transport> Uim<T> {
    /// Registers for `mask` ([`event`] bits); returns the mask the modem
    /// accepted (TLV 0x10), if it says.
    pub fn register_events(&mut self, mask: u32, timeout: Duration) -> Result<Option<u32>, Error> {
        let m = self.client.call(
            msg::REGISTER_EVENTS,
            &register_events_request(mask),
            timeout,
        )?;
        Ok(m.get(0x10)?)
    }

    pub fn card_status(&mut self, timeout: Duration) -> Result<CardStatus, Error> {
        let m = self.client.call(msg::GET_CARD_STATUS, &[], timeout)?;
        Ok(CardStatus::parse(&m)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::testutil::*;
    use crate::{Client, MessageType};

    /// One present card with a ready USIM (test AID, not a real card's).
    fn card_status_tlv() -> Vec<u8> {
        let mut app = vec![
            app_type::USIM,
            app_state::READY,
            2, // personalization ready
            0,
            0,
            0,
            4, // AID length
            0xa0,
            0x00,
            0x00,
            0x00,
            0, // UPIN doesn't replace PIN1
            pin_state::DISABLED,
            3,
            10,
            pin_state::ENABLED_NOT_VERIFIED,
            3,
            10,
        ];
        let mut v = vec![
            0x00,
            0x00, // GW primary: card 0, app 0
            0xff,
            0xff, // 1x primary: none
            0xff,
            0xff,
            0xff,
            0xff, //
            1,    // one card
            card_state::PRESENT,
            pin_state::NOT_INITIALIZED,
            0,
            0,
            0,
            1, // one application
        ];
        v.append(&mut app);
        let mut tlv = vec![0x10, v.len() as u8, 0];
        tlv.append(&mut v);
        tlv
    }

    #[test]
    fn card_status() {
        let mock = service(vec![
            (msg::GET_CARD_STATUS, card_status_tlv(), vec![]),
            (
                msg::REGISTER_EVENTS,
                vec![0x10, 4, 0, 1, 0, 0, 0],
                vec![(msg::CARD_STATUS, card_status_tlv())],
            ),
        ]);
        let mut uim = Uim::new(Client::new(&mock, SERVER));
        let cs = uim.card_status(T).unwrap();
        assert_eq!(cs.index_gw_primary.get(), Some((0, 0)));
        assert_eq!(cs.index_1x_primary.get(), None);
        assert_eq!(cs.cards.len(), 1);
        assert_eq!(cs.cards[0].state, card_state::PRESENT);
        let app = cs.app(cs.index_gw_primary).unwrap();
        assert_eq!(
            (app.app_type, app.state),
            (app_type::USIM, app_state::READY)
        );
        assert_eq!(app.aid, [0xa0, 0, 0, 0]);
        assert_eq!(
            (app.pin1_state, app.pin1_retries, app.puk1_retries),
            (3, 3, 10)
        );
        assert_eq!(app.pin2_state, pin_state::ENABLED_NOT_VERIFIED);
        assert!(cs.app(cs.index_1x_primary).is_none());

        assert_eq!(uim.register_events(event::CARD_STATUS, T).unwrap(), Some(1));
        assert_eq!(
            sent_payload(&mock, 1),
            (msg::REGISTER_EVENTS, vec![0x01, 4, 0, 1, 0, 0, 0])
        );
        let ind = uim.client().next_indication(Some(T)).unwrap().unwrap();
        assert_eq!(ind.msg_id(), msg::CARD_STATUS);
        assert_eq!(CardStatus::parse(&ind).unwrap(), cs);
    }

    #[test]
    fn card_absent_and_truncated() {
        let tlv = [
            0x10, 15, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1, 0, 0, 0, 0, 0, 0,
        ];
        let m = parsed(MessageType::Response, msg::GET_CARD_STATUS, &tlv);
        let cs = CardStatus::parse(&m).unwrap();
        assert_eq!(cs.cards[0].state, card_state::ABSENT);
        assert!(cs.cards[0].applications.is_empty());
        assert!(cs.app(cs.index_gw_primary).is_none());

        // An application count with no applications behind it.
        let tlv = [
            0x10, 15, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1, 1, 0, 0, 0, 0, 1,
        ];
        let m = parsed(MessageType::Response, msg::GET_CARD_STATUS, &tlv);
        assert!(matches!(
            CardStatus::parse(&m),
            Err(DecodeError::Truncated { .. })
        ));
    }
}
