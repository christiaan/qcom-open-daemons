# gnss-hal-open

A clean-room GNSS HAL for Android 17: `android.hardware.gnss.IGnss/default`
(AIDL version 7) over the modem's QMI LOC service (service 0x10) on QRTR.
The GNSS engine is in the modem; this service starts and stops its
sessions and passes its fixes, satellites and NMEA to Android. Milestone
M11 of doha_android's mainline plan (doha_android#227). Built on
`crates/gnss-core` (the model: LOC mapped to Android's GNSS types) and
`crates/qmi` (the LOC client). Written from AOSP's AIDL files and
libqmi's `qmi-service-loc.json`; no code from any vendor GNSS HAL,
`loc_api` or gpsd was used.

## What works, what is a stub

| `IGnss` | State |
|---|---|
| `setCallback` | stores the callback, sends `gnssSetCapabilitiesCb(SCHEDULING)` and `gnssSetSystemInfoCb` |
| `setPositionMode` | interval (at least 1 s); every mode runs **standalone** (no MSB/MSA capability, as the AIDL allows); always periodic |
| `start`, `stop`, `close` | LOC Register Events (once per connection), Set Operation Mode standalone, Start (periodic, no intermediate reports), Stop; `gnssStatusCb` SESSION_BEGIN/END and ENGINE_ON/OFF |
| reports | `gnssLocationCb` for final fixes of our session only (a failed, timed-out or foreign-session report gives nothing: no fake fix), `gnssSvStatusCb` after `startSvStatus`, `gnssNmeaCb` per sentence after `startNmea`; each between `gnssAcquireWakelockCb`/`gnssReleaseWakelockCb` |
| `injectTime`, `injectLocation`, `injectBestLocation`, `deleteAidingData` | accepted and ignored |
| `getExtensionPsds`, `...Batching`, `...Geofence`, `...NavigationMessage`, `...MeasurementCorrections` | fail with `UNSUPPORTED_OPERATION`. The AIDL allows null, but Android 17's JNI only checks the status and wraps a null binder, which crashed system_server in `GnssPsdsAidl::setCallback` (doha_android#227); a failed status makes it keep no interface |
| `getExtensionGnssConfiguration`, `...Measurement`, `...PowerIndication`, `...AGnss`, `...AGnssRil`, `...GnssDebug`, `...VisibilityControl`, `...AntennaInfo`, `...AssistanceInterface` | stubs (`src/hal/stubs.rs`): accept every call, advertise no capability; power indication answers each request with an all-zero report, debug data is empty |

Not there yet: A-GNSS (SUPL), XTRA/PSDS injection, time injection (both
need new LOC requests in the `qmi` crate, and network access), raw
measurements, single-shot fixes, the 68% confidence check of the modem's
accuracies (see gnss-core's README, "First hardware run").

Recovery: a failed LOC command is retried after a back-off of 5 s,
doubling to 5 min, and never in a loop; a Start that failed may have
started anyway, so the next try stops it first. When LOC leaves (QRTR
`DEL_SERVER`, a modem restart) the session is forgotten and, once LOC is
back, registered and started again if the framework still wants it.

## Privacy

- No log line, at any level, carries a position, a satellite list or an
  NMEA sentence. gnss-core keeps latitude, longitude, altitude and NMEA
  in `qmi::Sensitive`, whose `Debug` prints `Sensitive(..)`; the binder
  glue `expose()`s them only into the parcel. Logged: start/stop, the
  position mode and interval, LOC command failures (session id, mode,
  interval), decode errors (message id and TLV), and the time to first
  fix in ms.
- Positions from the framework (`injectLocation`, `injectBestLocation`)
  are dropped unread; `IGnssDebug` returns no position.
- Tests use made-up coordinates (a point in the Atlantic Ocean).

## Layout

- `src/gnss.rs`: the engine. gnss-core's `GnssState`, the `Loc` client,
  sending commands through `gnss_core::driver`, retries with back-off,
  and the `Callbacks` the reports go to. No threads, no binder;
  host-tested against a mock LOC service (`src/testutil.rs`).
- `src/service.rs` (Linux, Android): the modem thread. Waits for LOC on
  QRTR, attaches, polls its socket and an eventfd (binder calls wake it
  to pick up a new retry time), detaches when LOC leaves and waits again.
  Binder threads run `IGnss` calls on the engine under the same mutex
  (blocking LOC requests, 5 s timeout each).
- `src/hal/` (Android only): `mod.rs` the `IGnss` service, the callback
  thread and `main`; `convert.rs` gnss-core's mirror types to the
  generated ones; `stubs.rs` the required extensions. Callbacks reach the
  framework from their own thread, in order, never under the engine's
  lock.

## Tests

```
cargo test --offline -p gnss-hal-open
```

(AOSP toolchain and `libc` from the tree, see the top-level README)
covers the engine with hand-built LOC messages: registration on attach,
standalone start with the interval, start before the modem is up, a fix
report to `GnssLocation`, SV info with used-in-fix, SV/NMEA gating,
failed and timed-out sessions and foreign session ids (no fix), an
undecodable report, refused Start and refused Set Operation Mode with
back-off, stop, engine state, a modem restart, and indications that
arrive while a request waits.

The binder glue has no host test. `gen/typecheck-android.sh` type-checks
the whole crate for `aarch64-linux-android` (vendor) without Soong, the
same way as radio-hal's: `AOSP=~/android/doha-24.0
gen/typecheck-android.sh` (writes only to `/tmp`). It passes with no
warnings on the LineageOS 24 tree; the service hasn't been built by
Soong or run yet.

## Product integration (doha mainline)

1. Make this repository visible to Soong (e.g. `vendor/open/qcom-daemons`)
   and add `gnss-hal-open` to `PRODUCT_PACKAGES`. It installs as
   `/vendor/bin/hw/gnss-hal-open` with `/vendor/etc/init/gnss-hal-open.rc`
   (`class hal`, user `gps`) and its VINTF fragment `gnss-hal-open.xml`
   (`android.hardware.gnss` V7, `IGnss/default`). Leave AOSP's default
   GNSS HAL (`android.hardware.gnss-service.example`, a mock that reports
   made-up fixes) and any vendor GNSS HAL out of the product.
2. Feature file: copy `frameworks/native/data/etc/android.hardware.location.gps.xml`
   to `$(TARGET_COPY_OUT_VENDOR)/etc/permissions/`, or LocationManager
   offers no GPS provider.
3. SELinux (permissive at first, like radio-hal-open): AOSP already
   has the `hal_gnss_default` domain (`hal_server_domain(..., hal_gnss)`,
   allowed to add `IGnss/default`, labelled `hal_gnss_service`). Add
   - file_contexts: `/vendor/bin/hw/gnss-hal-open u:object_r:hal_gnss_default_exec:s0`
   - `allow hal_gnss_default self:qipcrtr_socket create_socket_perms_no_ioctl;`
   - the framework's callback binder: covered by `hal_server_domain` /
     `binder_call(hal_gnss_server, ...)` in AOSP's policy.
4. The modem must be online with LOC published on QRTR node 0 (doha_android#222).
   Logcat: `logcat -s gnss-hal-open`.

## First hardware run: what to check

See gnss-core's README for the LOC assumptions (satellite numbering,
navigation-data flags, confidence levels). For this service:

- `lshal`/`service list` shows `android.hardware.gnss.IGnss/default`,
  `dumpsys location` lists the gps provider, the service doesn't
  restart in a loop;
- Register Events and Set Operation Mode (standalone) succeed with no
  SIM and no network;
- `start` brings ENGINE_ON; satellites appear (`GnssStatus` in a test
  app) before the first fix; the log's "first fix N ms after start"
  gives the time to first fix (cold start, no assistance: expect
  minutes outdoors);
- fixes arrive at the requested interval and stop after `stop`;
- after a modem restart the session comes back by itself.
