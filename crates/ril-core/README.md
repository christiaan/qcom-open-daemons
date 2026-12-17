# ril-core

The state behind doha's clean-room radio HAL: what the modem's QMI DMS,
UIM and NAS services report, mapped to the types of Android's
`IRadioModem`, `IRadioSim` and `IRadioNetwork` AIDL interfaces (Android
17, `android.hardware.radio.*` version 5). No I/O and no binder or AIDL
dependency: everything is host-tested from hand-built QMI messages
(`cargo test -p ril-core`). Groundwork for M9a (SIM and signal),
doha_android#193 and #200; plan in doha_android's M9 research notes.

## What it covers

| Android | From QMI | Module |
|---|---|---|
| `RadioState` (`radioStateChanged`) | DMS operating mode (Get Operating Mode, Event Report TLV 0x14) | `modem` |
| `CardStatus` (`getIccCardStatus`, `simStatusChanged`) | UIM Get Card Status / Card Status indication; ICCID from EF 0x2FE2 | `sim` |
| `RegStateResult` voice and data, `OperatorInfo` (`get*RegistrationState`, `getOperator`, `networkStateChanged`) | NAS Get Serving System / Serving System indication | `network` |
| `SignalStrength` (`getSignalStrength`, `currentSignalStrength`) | NAS Get Signal Info / Signal Info indication | `network` |
| `OperatorInfo` names when the serving system has none | NAS Get PLMN Name; SIM SPN from NAS Get Operator Name / Operator Name indication | `state`, `network`, `text` |
| `iccIoForApp` (READ BINARY, READ RECORD, GET RESPONSE) | UIM Read Transparent, Read Record, Get File Attributes | `iccio` |
| `getImsiForApp` | UIM Read Transparent of EF IMSI | `iccio`, `files` |
| `supplyIccPin[2]ForApp`, `supplyIccPuk[2]ForApp`, `changeIccPin[2]ForApp`, `setFacilityLockForApp("SC")` | UIM Verify, Unblock, Change PIN, Set PIN Protection | `pin` |
| (no Android request) primary GW subscription | UIM Change Provisioning Session when the card status shows no GW session on the card (`sim::provisioning_target`) | `sim` |
| `iccOpenLogicalChannel`, `iccTransmitApdu{Logical,Basic}Channel`, `iccCloseLogicalChannel[WithSessionInfo]` | UIM Open Logical Channel, Send APDU, Logical Channel | `channel` |
| `setupDataCall` plan (IP families per `PdpProtocolType`, auth bits), `SetupDataCallResult`, `DataCallFailCause` (doha_android#229) | WDS Start Network, Get Current Settings, call end reasons (verbose 3GPP cause as is, internal reasons by name, then the generic reason) | `data` |

Mapping choices worth knowing:

- Radio: online is `ON`; resetting and shutting down (the services are
  about to leave) `UNAVAILABLE`; every other mode `OFF`, offline and
  factory test included. A modem that answers DMS is available: Android
  asks for nothing (not even `getBasebandVersion`) while the state is
  `UNAVAILABLE` (doha_android#222). `setRadioPower(false)` is satisfied
  by low power, offline and factory test without a request; a failed
  Set Operating Mode is judged by `modem::after_set_failure` (no effect:
  done; `DEVICE_NOT_READY` (52): retry with `modem::retry_delay`;
  `INVALID_TRANSITION` (60) from persistent/mode-only low power: through
  low power once). While the radio isn't on,
  the getters report no service and no signal and NAS data is dropped
  (it would be stale); after `RadioStateChanged(On)` the service queries
  NAS again, which also covers NAS indications that overtook DMS's.
- Serving System indications are merged into the previous one while the
  registration state and RAT stay the same, in case the modem leaves out
  unchanged TLVs (not checked on doha's modem yet).
- Registration: on LTE/NR the voice state reports the PS domain (as the
  AIDL says); on GSM/UMTS a CS-detached phone has no voice registration.
  Limited service becomes an `_EM` state only with
  `Config::emergency_calls` (off until `IRadioVoice` can dial).
  The RAT is the newest radio interface listed, refined by the data
  capabilities (EDGE, HSPA, HSPA+). Registration reject causes aren't in
  the serving system messages: `reasonForDenial` comes from the last NAS
  Network Reject indication (3GPP cause), on the not-registered states of
  the domain it names (PS also on the voice state on LTE/NR), until the
  next registration.
- Signal: ASU from RSSI, RSRP/RSRQ negated and clamped to the AIDL ranges,
  SNR in 0.1 dB passed through, WCDMA Ec/Io to the 27.007 Ec/No index;
  everything not reported is `VALUE_UNAVAILABLE`.
- SIM: QMI app states map to `APP_STATE_*` (a blocked PIN1 is `PUK`;
  personalization locks to `PersoSubstate`); at most 8 applications; the
  primary GW session application gives `gsmUmtsSubscriptionAppIndex`, the
  first ISIM `imsSubscriptionAppIndex`. `Config::slot` picks the card, so a
  second slot (XT2019-2) is a second `RilState`.
- SIM files (`iccio`): the session follows the AID: none means the card
  itself (EF ICCID and other MF files), the primary/secondary GW or 1x
  application's AID its provisioning session, any other AID a
  non-provisioning session. Paths are taken with or without the leading
  `3F00`. A failed read the card answered goes to Android as its status
  words with `RadioError::NONE` (Android's file handler reads them); a
  missing file or denied access without status words becomes `6A 82` /
  `69 82`. GET RESPONSE is answered in the TS 51.011 2G layout that
  Android's `IccFileHandler` parses (size, structure, record length),
  built from Get File Attributes. Writes (UPDATE BINARY/RECORD), STATUS
  and relative READ RECORD modes answer `REQUEST_NOT_SUPPORTED` for now.
- PINs (`pin`): codes are checked first (PIN 4-8 digits, PUK 8, ETSI TS
  102 221 9.5.1; else `INVALID_ARGUMENTS`), PIN1 goes out as the UPIN
  when the card says it replaces PIN1. A wrong code is
  `PASSWORD_INCORRECT` with the attempts left (PUK attempts for an
  unblock); a PIN that just got blocked is `PASSWORD_INCORRECT` with 0
  left (PIN1) or `SIM_PUK2` (PIN2); retries unknown are -1.
- Operator names: the serving system's description first; without one,
  the modem's name for that PLMN (NAS Get PLMN Name, which looks at the
  SIM's EF OPL/PNN, NITZ and its own table); without that, on the home
  network only, the SIM's service provider name. A card change or
  removal drops the SPN and the PLMN names (they come from the card's
  EF OPL/PNN too) and asks again. Android combines the
  SPN with `getOperator` itself following EF SPN's display rules, so
  roaming never shows the SPN as the network name. Name codings: GSM
  7-bit packed (TS 23.038/24.008) or UCS-2; UCS-2 is taken as
  little-endian as libqmi documents for the Operator Name TLVs (not
  checked on doha's modem yet).
- Privacy: ICCID, IMSI, SIM file contents and cell location are
  `qmi::Sensitive` (`Debug` prints `Sensitive(..)`), so `{:?}` of any type
  here is safe to log. PINs and PUKs only exist as `qmi::uim::Pin`, whose
  `Debug` prints `Pin(..)` and which zeroes its digits when dropped; the
  request payloads carrying them are `Sensitive` and `pin::Action`'s
  `Debug` leaves the codes out. IMEI and phone numbers don't pass through
  this crate.

## How the AIDL service will use it

The service (next ticket, e.g. `daemons/doha-ril`) owns the QMI clients
and the binder objects; this crate is its model.

1. **Start-up** (and again after the modem restarts): connect `Dms`, `Uim`
   and `Nas` clients, then
   - `dms.set_event_report(true)`, `dms.operating_mode()` →
     `Event::OperatingMode`;
   - `uim.register_events(startup::UIM_EVENTS)`, `uim.card_status()` →
     `Event::CardStatus`;
   - `nas.register_indications(&startup::nas_indications())`,
     `nas.config_signal_info(&startup::signal_thresholds())`,
     `nas.serving_system()` → `Event::ServingSystem`,
     `nas.signal_info()` → `Event::SignalInfo`,
     `nas.operator_name()` → `Event::OperatorName`, and again each time
     the card's subscription application turns ready (the modem reads
     EF SPN then). NAS Register Indications has no field for Operator
     Name indications in libqmi's definitions, so whether doha's modem
     sends them unasked is open; when one comes it is applied (one
     without the SPN TLV keeps the SPN).
   After every `RadioStateChanged(On)`, ask NAS again for the serving
   system and signal.
2. **Indications**: for each QMI indication,
   `Event::from_indication(service, &msg)` and `state.apply(event)`; send
   each returned `Notification` as the AIDL indication of the same name
   (`RadioIndicationType::UNSOLICITED`). A QRTR `DEL_SERVER` for the modem's
   services is `Event::ModemGone`.
3. **Follow-up reads**: after each `apply`,
   - when `state.take_iccid_request()` returns a token, read EF ICCID
     (`uim.read_transparent(&card_session, &files::ef_iccid(), 0, 10, t)`
     with `card_session = sim::card_session(slot)`), pass the bytes to `sim::iccid_from_ef` and apply
     `Event::Iccid(token, iccid)`. One read per card status (no retry loop
     on a failing card), also when a card was in already, as a swap may
     show up as one status only; a failed read forgets the ICCID, and a
     result for a card that has since been swapped is dropped.
   - when `state.take_plmn_name_request()` returns a request, send NAS
     Get PLMN Name with its `payload()` and apply `Event::PlmnName(numeric,
     nas::PlmnName::parse(&resp))` (`None` on failure). Asked once per
     PLMN.
4. **Getters** answer from `RilState`, converting the `aidl` mirror types
   field by field into the generated binder types, and filling what the
   mirrors leave out with the AIDL's unknown values (CDMA/EVDO signal,
   `atr`, `eid`, cell PCI/EARFCN, `accessTechnologySpecificInfo` =
   `noinit`). `card_status()` = `None` answers `RADIO_NOT_AVAILABLE`;
   `operator()` = `None` answers three empty strings.
5. **SIM requests** that don't change the state: `iccIoForApp` →
   `iccio::plan(&io, card, slot)`, send `req.payload()` with
   `Client::request` (not `call`: failures carry the card's status
   words), answer with `iccio::result(req.op, &resp)` (a QMI failure
   with "normal" status words, 90/91/9E/9F, is `SIM_ERR`, not a read of
   nothing);
   `getImsiForApp` → `iccio::imsi_request` / `imsi_result`; the PIN
   requests → `pin::plan(card, slot, aid, Which::Pin1/Pin2, Action::...)`,
   send `req.msg_id()` with `req.payload()` and wipe the payload with
   `qmi::wipe` after sending, answer with `pin::result(&req, &resp)`. `card` is the last `uim::CardStatus`
   (the service keeps it next to the state). A refused plan is answered
   at once with its `RadioError`. After a successful PIN request the
   modem sends a Card Status indication, which updates `getIccCardStatus`.
6. **Requests** that change the modem: `setRadioPower(on)` → Get
   Operating Mode, and unless `modem::power_satisfied`,
   `dms.set_operating_mode(modem::operating_mode_for_power(on))`, then
   the Event Report (or a Get Operating Mode) moves the state;
   `setSignalStrengthReportingCriteria` → `nas.config_signal_info` with
   Android's thresholds.

Still missing for M9a, in the service ticket or the `qmi` crate:
`iccIoForApp` writes (UPDATE BINARY/RECORD with PIN2), facility locks
(`getFacilityLockForApp`/`setFacilityLockForApp`: enabling or disabling
the PIN), EONS beyond Get PLMN Name (NITZ names, EF OPL/PNN read by the
HAL), `IRadioConfig` and the stubs for the other interfaces. Nothing of
#200 has run against doha's modem yet: the file path byte order (file
ids little-endian, like every QMI integer), the PLMN name codings and
the GET RESPONSE translation are checked only against the specs.
