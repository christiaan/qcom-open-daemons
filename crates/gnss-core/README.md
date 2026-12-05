# gnss-core

The state behind doha's clean-room GNSS HAL: sessions on the modem's GNSS
engine through QMI LOC, and LOC's reports mapped to the types of
Android's `android.hardware.gnss` AIDL (Android 17, interface version 7).
No binder or AIDL dependency: the state machine does no I/O and is
host-tested from hand-built QMI messages (`cargo test -p gnss-core`); a
small `driver` sends its commands with the `qmi` crate's `Loc` client.
Groundwork for GNSS on the mainline build, doha_android#196; plan in
doha_android's M5 GNSS research notes.

## What it covers

| Android | From QMI LOC | Module |
|---|---|---|
| `setPositionMode`, `start`, `stop` | Register Events, Set Operation Mode, Start, Stop | `state` (`GnssState`, `Command`), `driver` |
| `startSvStatus`/`stopSvStatus`, `startNmea`/`stopNmea` | (gates the callbacks below) | `state` |
| `gnssLocationCb(GnssLocation)` | Position Report indication | `location` |
| `gnssSvStatusCb(GnssSvInfo[])` | GNSS SV Info indication (+ the last fix's satellites used) | `sv` |
| `gnssNmeaCb(timestamp, nmea)` | NMEA indication | `nmea` |
| `gnssStatusCb` | `SESSION_BEGIN`/`END` on start/stop; `ENGINE_ON`/`OFF` from Engine State | `state` |
| `gnssSetCapabilitiesCb` | `CAPABILITIES` = `SCHEDULING` | `state` |

Mapping choices worth knowing:

- Session: standalone operation mode for every AIDL position mode (no
  A-GNSS yet, so no MSB/MSA capability), always periodic (no single-shot
  capability), no intermediate reports (only final fixes reach Android),
  interval = `minIntervalMs` but at least 1000 ms.
  `preferredAccuracyMeters`, `preferredTimeMs` and `lowPowerMode` have no
  LOC Start TLV and are ignored. Each start gets a new LOC session id
  (1..255); reports for other ids are dropped. A new position mode while
  running restarts the session (the same one again changes nothing).
- Recovery: `ServiceGone` forgets the modem's session and registration;
  `ServiceUp` registers again and, if the framework still wants a
  session, sets the mode and starts it. A failed command
  (`CommandFailed`) never retries by itself; `wants_retry()` tells the
  service to apply `Retry` after a back-off. A session whose Stop failed,
  or whose Start failed (it may have started anyway), is stopped by the
  next retry or start, at most 3 Stops, so the engine isn't left running.
- Location: only final fixes (`SUCCESS`) with a latitude in ±90 and a
  longitude in ±180. Optional fields need a finite value (accuracies not
  negative), accuracies only with their value; bearing into 0..360; an
  altitude the modem only assumed isn't reported. Time: the report's UTC,
  else GPS week/time of week minus its leap seconds, else the wall clock
  (times before 1980 count as missing);
  `elapsedRealtime` = when the indication arrived.
- Satellites: LOC system to `GnssConstellationType` (COMPASS and BDS are
  both BeiDou). Ids in NMEA-style numbering (SBAS 33-64, GLONASS 65-89,
  BeiDou 201-263, Galileo 301-336, QZSS 1-10) and in Android's ranges are
  both accepted; others are dropped. C/N0, elevation and azimuth are 0
  when not reported; `basebandCN0DbHz` = C/N0 (LOC has one value).
  `USED_IN_FIX` from the last fix's used-satellite list (bare LOC ids),
  only when every satellite in the report has an id that is unique across
  systems (GPS 1-32, SBAS 33-64, GLONASS 65-96, QZSS 193-200, BeiDou
  201-263, Galileo 301-336); with per-system ids nothing is marked. No
  ephemeris/almanac flags yet (libqmi's enum reading of the navigation
  data byte conflicts with a bit-mask reading).
- NMEA: one callback per sentence, `$...*hh` with a valid checksum only,
  CR LF appended; timestamp = wall clock in ms.
- Privacy: latitude, longitude, altitude and NMEA sentences are
  `qmi::Sensitive` (`Debug` prints `Sensitive(..)`), so `{:?}` of any type
  here is safe to log. Never log `expose()`d values.

## How the AIDL GNSS HAL will use it

The service (next ticket, e.g. `daemons/doha-gnss`, an
`android.hardware.gnss` v7 AIDL service in the `hal_gnss_default` domain
with QRTR socket access) owns the LOC client, a thread reading its
indications, and the binder objects; this crate is its model.

1. **Start-up**: `GnssState::new()`. `Loc::connect` (retry while the modem
   isn't up), then `apply(Event::ServiceUp, now)`.
2. **Every `apply`**: send the `Action::Send` commands, in order and in
   one batch, with `driver::send_all(&mut loc, ..)`; on `Err(f)` log
   `f.error` and apply `f.event()`. Make each `Action::Notify` callback on
   the registered `IGnssCallback`, converting the `aidl` mirror types field
   by field into the generated ones (`carrierFrequencyHz` = 0,
   `signalType` = null). Hold one lock around `apply` and the sends.
   `now` = `CLOCK_BOOTTIME` in ns and the wall clock in ms.
3. **Indication loop**: `loc.client().next_indication(..)`, then
   `Event::from_indication(&msg)` and `apply`. `Error::ServiceGone` (QRTR
   `DEL_SERVER`, a modem restart) is `Event::ServiceGone`; reconnect and
   apply `ServiceUp` when LOC is back. While `wants_retry()`, apply
   `Event::Retry` after a back-off (say 5 s, doubling).
4. **`IGnss` calls**: `setCallback` sends `CAPABILITIES` and a
   `GnssSystemInfo`; `setPositionMode`, `start`, `stop`, `start/stopSvStatus`,
   `start/stopNmea` are `Event::Framework(Request::..)`; `close()` is
   `Request::Stop` plus dropping the callback. Wakelock callbacks around
   each report delivery, as the AIDL suggests.
5. **Extensions** the AIDL marks non-null (`IGnssConfiguration`,
   `IGnssMeasurementInterface`, `IGnssPowerIndication`, `IGnssDebug`,
   `IGnssVisibilityControl`, `IAGnss`, `IAGnssRil`, `IGnssAntennaInfo`,
   `IGnssAssistanceInterface`) start as stubs that accept and do nothing;
   `getExtensionPsds` and the other nullable ones return null.
6. **Later**: time injection (`injectTime` → LOC Inject UTC Time, with
   `CAPABILITY_ON_DEMAND_TIME`) and XTRA through `IGnssPsds` (LOC Inject
   Predicted Orbits Data); both need new requests in the `qmi` crate.

## First hardware run (no coordinates in any log)

`tools/qmi-probe`'s GNSS mode already registers, sets standalone, starts
and counts reports. The things this crate assumes and that run must
check, logging only non-positional values:

- the raw LOC satellite ids per system (min/max), to confirm the
  numbering `sv::android_svid` accepts, and that `satellites_used` uses
  the same ids as the SV list (else no satellite gets `USED_IN_FIX`);
- the navigation-data byte of tracked satellites after a fix, with the
  SV-info-mask valid bit: values 0/1 only fit libqmi's enum, 0-3 a bit
  mask (bit 0 ephemeris, bit 1 almanac); then add the flags in `sv`;
- the Position Report's horizontal/vertical confidence TLVs (0x16, 0x1d):
  Android wants 68%; if the modem uses another level, scale the
  accuracies;
- that periodic fixes arrive as `SUCCESS` reports for our session id at
  the requested interval, and that Set Operation Mode standalone succeeds.
