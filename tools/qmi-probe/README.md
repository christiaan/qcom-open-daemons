# qmi-probe

Test tool for the `qmi` crate's typed clients: asks the modem's QMI
services over QRTR what a radio HAL and a GNSS HAL will need, and prints
it without any identifier or location. Groundwork for doha_android#191
(M9-0) and the GNSS plan; meant for the mainline kernel product, where
the modem runs under Android init and its services are on QRTR node 0.

## Commands

```
qmi-probe [-t MS] list            QRTR services on all nodes
qmi-probe [-t MS] info            DMS revision, ids (presence only), operating
                                  mode; UIM card status; NAS serving system
                                  and signal
qmi-probe [-t MS] watch SECONDS   NAS serving-system/signal and UIM
                                  card-status indications, one line each
qmi-probe [-t MS] radio on|off    DMS operating mode online / low-power
qmi-probe [-t MS] gnss SECONDS [--mode standalone|default|keep]
                                  LOC session (periodic, 1 s); counts NMEA
                                  sentences, satellites and fixes
```

`-t` is the per-request timeout in milliseconds (default 5000). Exit
status: 0 all steps worked, 1 a step failed (the line says which), 2 bad
arguments. `list`, `info` and `watch` only read. `radio` changes the
modem's operating mode; `gnss` sets the LOC operation mode (unless
`--mode keep`) and runs a positioning session, stopped at the end.

## What it never prints

IMEI, IMEI-SV, ESN, MEID: only "present (N chars)" or "absent". ICCID,
IMSI and phone numbers are never read. Cell location (LAC, cell id, LTE
TAC): only "present (not shown)". NMEA sentences and position reports:
only counts (sentence types, GGA fix-quality digit, GSV satellites in
view, satellites tracked, maximum C/N0, fixes and time to first fix). The
crate decodes these values to `qmi::Sensitive`, whose `Debug` output
hides them, so a stray `{:?}` can't leak them either. It does print the
firmware revision and the network operator (MCC/MNC and name).

## Building

Host (tests: NMEA counting, the summaries' redaction, argument parsing):

```
cargo test --offline -p qmi -p qmi-probe
```

For the phone, with the AOSP Rust toolchain and an NDK (r29 here) as
the linker:

```
R=<aosp>/prebuilts/rust-toolchain/linux-x86/1.93.1/bin
NDK=<android-ndk-r29>
PATH=$R:$PATH CARGO_PROFILE_RELEASE_PANIC=abort \
CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android30-clang \
  cargo build --offline --release -p qmi-probe --target aarch64-linux-android
```

Output: `target/aarch64-linux-android/release/qmi-probe` (~0.9 MB,
bionic, dynamically linked). In an AOSP tree: `m qmi-probe`
(`Android.bp`, vendor).

## First hardware run (next ticket)

Mainline product booted with the modem up (`qrtr-lookup` lists node 0),
adb root:

```
adb push target/aarch64-linux-android/release/qmi-probe /data/local/tmp/
adb shell /data/local/tmp/qmi-probe list
adb shell /data/local/tmp/qmi-probe info
adb shell /data/local/tmp/qmi-probe watch 30
adb shell /data/local/tmp/qmi-probe radio on    # LTE attach with a SIM in
adb shell /data/local/tmp/qmi-probe info
adb shell /data/local/tmp/qmi-probe gnss 120
adb shell /data/local/tmp/qmi-probe radio off
```

`radio on` with a SIM in lets the modem attach to LTE, and an LTE attach
brings up the default bearer on the network side even though no data
reaches Android (nothing starts a WDS call, there is no IPA/rmnet path
yet). So run it only with the SIM that doha_android's CLAUDE.md allows
mobile data on. The mainline product has no telephony framework, so
`getprop gsm.sim.operator.alpha` is empty there: check which SIM is in
before flashing it, or physically.

`watch` sets Signal Info thresholds first (RSSI and RSRP every 10 dB):
the modem sends no Signal Info indications without them.

What the run settles (written from libqmi's JSON and its published enum
documentation, not checked against this modem yet):

- The enum values the summaries name (operating mode, registration and
  attach state, radio interface, card/PIN/application state, LOC status
  and session status). A wrong one shows as an odd name next to the raw
  number in the output.
- The Serving System indication's TLV numbering (it differs from the
  response from 0x19 on; `watch` shows whether the cell location and
  service status come through).
- Whether LOC sends NMEA in TLV 0x01 of indication 0x26 on this
  firmware: `gnss` reports "other indications" and decode errors, and an
  NMEA count of 0 with SV reports > 0 points at another TLV.
- Whether GNSS runs without a SIM and in standalone mode.
