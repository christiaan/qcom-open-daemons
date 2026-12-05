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
//! The mapping modules ([`modem`], [`sim`], [`network`]) can also be used
//! on their own.
//!
//! Privacy: ICCID and cell location are [`qmi::Sensitive`], whose `Debug`
//! hides the value, so logging any type of this crate with `{:?}` prints
//! no ICCID, IMSI, IMEI, phone number or location. (IMSI, IMEI and phone
//! numbers don't pass through this crate at all.)
//!
//! Sources: the AIDL files in AOSP `hardware/interfaces/radio/aidl`
//! (Android 17) for the Android side; libqmi's `data/qmi-service-*.json`
//! and published enum documentation for QMI (through the `qmi` crate);
//! 3GPP TS 27.007 and ETSI TS 102 221 for ASU, Ec/No and EF ICCID. No code
//! from any RIL was used.

pub mod aidl;
pub mod modem;
pub mod network;
pub mod sim;
pub mod startup;
mod state;

pub use state::{Config, Event, Notification, RilState};
