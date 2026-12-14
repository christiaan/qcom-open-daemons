// SPDX-License-Identifier: Apache-2.0

//! The state behind a radio HAL: what the modem's QMI DMS, UIM and NAS
//! services report, mapped to the types of Android's `IRadioModem`,
//! `IRadioSim` and `IRadioNetwork` AIDL interfaces.
//!
//! The crate does no I/O and has no binder or AIDL dependency, so all of
//! it is tested on the host from hand-built QMI messages. The AIDL service
//! (a separate crate) owns the QMI clients and the binder objects:
//!
//! 1. When the modem's services appear, it sends the [`startup`] requests
//!    and feeds the responses to [`RilState::apply`] as [`Event`]s.
//! 2. Each QMI indication goes through [`Event::from_indication`] and
//!    [`RilState::apply`]; the returned [`Notification`]s are the
//!    unsolicited AIDL calls to make (`radioStateChanged`,
//!    `simStatusChanged`, `networkStateChanged`, `currentSignalStrength`).
//! 3. AIDL getters (`getIccCardStatus`, `getVoiceRegistrationState`,
//!    `getDataRegistrationState`, `getOperator`, `getSignalStrength`)
//!    answer from [`RilState`]'s accessors, converting the [`aidl`] mirror
//!    types field by field.
//!
//! 4. Requests that go to the modem and back without changing this state
//!    are planned and answered by [`iccio`] (`iccIoForApp`,
//!    `getImsiForApp`) and [`pin`] (PIN, PUK and PIN change requests):
//!    `plan` gives the QMI request or the `RadioError` to answer at once,
//!    `result` maps the response.
//!
//! 5. [`sms`] maps `IRadioMessaging` to QMI WMS: the routes to set, the
//!    Raw Send PDU and its answer, MT message kinds, ack causes, SMSC
//!    address and cell broadcast ranges.
//!
//! 6. [`voice`] maps `IRadioVoice` to QMI Voice: the dial string, call ids
//!    for hangup, the QMI call list as `Call`s and a table that tells when
//!    `callStateChanged` is due.
//!
//! 7. [`data`] maps `IRadioData` to QMI WDS: the IP families and
//!    authentication of a data profile, `SetupDataCallResult` from Get
//!    Current Settings and WDS call end reasons as `DataCallFailCause`.
//!
//! The mapping modules ([`modem`], [`sim`], [`network`], [`files`],
//! [`text`]) can also be used on their own.
//!
//! Privacy: ICCID, IMSI, SIM file contents and cell location are
//! [`qmi::Sensitive`], whose `Debug` hides the value, so logging any type
//! of this crate with `{:?}` prints no ICCID, IMSI, location or phone book
//! entry. PINs and PUKs only exist as [`qmi::uim::Pin`] (prints nothing);
//! [`pin::Action`]'s `Debug` leaves them out too. IMEI and phone numbers
//! don't pass through this crate.
//!
//! Sources: the AIDL files in AOSP `hardware/interfaces/radio/aidl`
//! (Android 17) for the Android side; libqmi's `data/qmi-service-*.json`
//! and published enum documentation for QMI (through the `qmi` crate);
//! 3GPP TS 27.007 for ASU, Ec/No and +CRSM, ETSI TS 102 221 for EF ICCID,
//! PIN formats and SIM alpha coding, 3GPP TS 31.102 and 51.011 for EF
//! IMSI, AD, SPN and the GET RESPONSE layout, 3GPP TS 23.038 and 24.008
//! for the GSM alphabet and network names. No code from any RIL was
//! used.

pub mod aidl;
pub mod channel;
pub mod data;
pub mod files;
pub mod iccio;
pub mod modem;
pub mod network;
pub mod pin;
pub mod sim;
pub mod sms;
pub mod startup;
mod state;
pub mod text;
pub mod voice;

pub use state::{CardToken, Config, Event, Notification, PlmnNameRequest, RilState};
