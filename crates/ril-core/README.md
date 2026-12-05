# ril-core

The state behind doha's clean-room radio HAL: what the modem's QMI DMS,
UIM and NAS services report, mapped to the types of Android's
`IRadioModem`, `IRadioSim` and `IRadioNetwork` AIDL interfaces (Android
17, `android.hardware.radio.*` version 5). No I/O and no binder or AIDL
dependency: everything is host-tested from hand-built QMI messages
(`cargo test -p ril-core`). Groundwork for M9a (SIM and signal),
doha_android#193; plan in doha_android's M9 research notes.

## What it covers

| Android | From QMI | Module |
|---|---|---|
| `RadioState` (`radioStateChanged`) | DMS operating mode (Get Operating Mode, Event Report TLV 0x14) | `modem` |
| `CardStatus` (`getIccCardStatus`, `simStatusChanged`) | UIM Get Card Status / Card Status indication; ICCID from EF 0x2FE2 | `sim` |
| `RegStateResult` voice and data, `OperatorInfo` (`get*RegistrationState`, `getOperator`, `networkStateChanged`) | NAS Get Serving System / Serving System indication | `network` |
| `SignalStrength` (`getSignalStrength`, `currentSignalStrength`) | NAS Get Signal Info / Signal Info indication | `network` |

Mapping choices worth knowing:

- Radio: online is `ON`, the low-power modes `OFF`, everything else
  (offline, resetting, unknown) `UNAVAILABLE`. While the radio isn't on,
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
  the serving system messages: `reasonForDenial` is always `NONE`.
- Signal: ASU from RSSI, RSRP/RSRQ negated and clamped to the AIDL ranges,
  SNR in 0.1 dB passed through, WCDMA Ec/Io to the 27.007 Ec/No index;
  everything not reported is `VALUE_UNAVAILABLE`.
- SIM: QMI app states map to `APP_STATE_*` (a blocked PIN1 is `PUK`;
  personalization locks to `PersoSubstate`); at most 8 applications; the
  primary GW session application gives `gsmUmtsSubscriptionAppIndex`, the
  first ISIM `imsSubscriptionAppIndex`. `Config::slot` picks the card, so a
  second slot (XT2019-2) is a second `RilState`.
- Privacy: ICCID and cell location are `qmi::Sensitive` (`Debug` prints
  `Sensitive(..)`), so `{:?}` of any type here is safe to log. IMEI, IMSI
  and phone numbers don't pass through this crate.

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
     `nas.signal_info()` → `Event::SignalInfo`.
   After every `RadioStateChanged(On)`, ask NAS again for the serving
   system and signal.
2. **Indications**: for each QMI indication,
   `Event::from_indication(service, &msg)` and `state.apply(event)`; send
   each returned `Notification` as the AIDL indication of the same name
   (`RadioIndicationType::UNSOLICITED`). A QRTR `DEL_SERVER` for the modem's
   services is `Event::ModemGone`.
3. **ICCID**: after each `apply`, when `state.take_iccid_request()`
   returns a token, read EF ICCID (UIM Read Transparent, file 0x2FE2 under
   MF 0x3F00; not in the `qmi` crate yet), pass the bytes to
   `sim::iccid_from_ef` and apply `Event::Iccid(token, iccid)`. Each card
   gets one read (no retry loop on a failing card); a result for a card
   that has since been swapped is dropped.
4. **Getters** answer from `RilState`, converting the `aidl` mirror types
   field by field into the generated binder types, and filling what the
   mirrors leave out with the AIDL's unknown values (CDMA/EVDO signal,
   `atr`, `eid`, cell PCI/EARFCN, `accessTechnologySpecificInfo` =
   `noinit`). `card_status()` = `None` answers `RADIO_NOT_AVAILABLE`;
   `operator()` = `None` answers three empty strings.
5. **Requests** that change the modem: `setRadioPower(on)` →
   `dms.set_operating_mode(modem::operating_mode_for_power(on))`, then
   the Event Report (or a Get Operating Mode) moves the state;
   `setSignalStrengthReportingCriteria` → `nas.config_signal_info` with
   Android's thresholds.

Still missing for M9a, in the service ticket or the `qmi` crate: UIM Read
Transparent/Record (ICCID, IMSI via `getImsiForApp`, `iccIoForApp`), PIN
verify, NAS operator names beyond the serving system's PLMN description
(EONS/SPN), `IRadioConfig` and the stubs for the other interfaces.
