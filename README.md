# qcom-open-daemons

Open-source replacements, written in Rust, for the closed Qualcomm
userspace daemons on Android phones, starting with the Motorola Moto G8
Plus (doha, SM6125). The goal is running Android on a mainline Linux
kernel, so this repo replaces the daemons that can't run there because
they depend on Qualcomm's downstream kernel interfaces. Daemons with
working open implementations for mainline aren't rewritten here: the
modem boot chain uses Linaro's `qrtr`, `pd-mapper`, `rmtfs` and
`tqftpserv`.

Status: early. Host-tested so far: `libs/mdmdetect`,
`daemons/netmgrd` (milestone 1), and the `qmi` crate's typed clients for
DMS, NAS, UIM, WMS and LOC with `tools/qmi-probe` (groundwork for a
clean-room radio HAL and GNSS HAL, doha_android#191), and `crates/ril-core`,
the radio HAL's state: QMI mapped to Android's radio AIDL types
(doha_android#193), with SIM file reads, PIN requests and operator names
(doha_android#200; how the AIDL service will use it is in its README), and
`daemons/radio-hal`, the clean-room radio AIDL HAL built on ril-core
(SIM and signal, doha_android#222; SMS, doha_android#228; mobile data
over WDS and rmnet behind a property that is off by default,
doha_android#229; CS calls over QMI Voice, doha_android#267), and
`crates/gnss-core`, the GNSS HAL's state: QMI LOC sessions and reports
mapped to Android's GNSS AIDL types (doha_android#196; same kind of
README), with `daemons/gnss-hal`, the clean-room GNSS AIDL HAL on it
(standalone fixes, satellites and NMEA; doha_android#227). Run on a phone:
`crates/qseecom` (4.14 backend) through `tools/fpc-probe`, which loads
the FPC fingerprint TA and reads its build info.

## Clean-room rule

This code is written **only** from:

- the interface documents in `docs/clean-room/` of
  [doha-mainline](https://github.com/christiaan/doha-mainline) (the
  documenting side of the clean room), and
- public specifications and open-source code under compatible licenses:
  AOSP HAL definitions, Linux and kernel UAPI headers, published QMI
  definitions (libqmi's `data/qmi-service-*.json`, used for message and
  TLV layouts only), Linaro's `qrtr`, `pd-mapper`, `rmtfs` and `tqftpserv`
  (BSD-3-Clause; keep their copyright notices when reusing code).

Never use the vendor binaries, their disassembly, decompiler output,
`strings` dumps, or any code derived from them, and never add such
material to this repository. A contributor (person or agent session) who
has studied the blobs for a component doesn't write that component's
code here. If the documents don't answer a question, ask for it to be
documented; don't look it up in the binary.

The plan, roles and test rules are in `doha-mainline/docs/clean-room/PLAN.md`.

References like `doha_android#222` name issues in the private development
tracker; the documents in doha-mainline carry what those issues found.

## Layout

```
crates/qrtr/      QRTR (AF_QIPCRTR) sockets and name-service messages
crates/qmi/       QMI message encoding and decoding (TLVs, client, server)
                  and typed clients for DMS, NAS, UIM, WMS, Voice, WDS, WDA, DPM and LOC
                  (UIM: card status, file reads, PIN operations)
crates/ril-core/  radio HAL state: QMI DMS, UIM and NAS mapped to Android's
                  IRadioModem/IRadioSim/IRadioNetwork types, SIM I/O and
                  PIN request mapping, no I/O of its own
crates/gnss-core/ GNSS HAL state: QMI LOC sessions, fixes, satellites and
                  NMEA mapped to Android's android.hardware.gnss types
crates/qseecom/   QSEECom client: load TrustZone apps, send them commands
daemons/<name>/   one directory per replacement daemon or open HAL service
                  (daemons/radio-hal: android.hardware.radio.* V5 over ril-core)
                  (daemons/gnss-hal: android.hardware.gnss V7 over gnss-core)
libs/<name>/      one directory per replacement vendor shared library
                  (C ABI, same file name and soname as the blob)
tools/<name>/     test tools, probes and proofs of concept (e.g. tools/camraw),
                  not installed by default
```

Each crate, daemon, library and tool has a `Cargo.toml` for host builds and tests and an
`Android.bp` for Soong.

## Building

On the host, for tests (the AOSP tree ships a Rust toolchain):

```
cargo test
```

The crates depend only on `std` and `libc`. Without network access, point
`libc` at the AOSP tree's copy in an untracked `.cargo/config.toml`, and
use the AOSP toolchain:

```
# .cargo/config.toml
[patch.crates-io]
libc = { path = "<aosp>/external/rust/android-crates-io/crates/libc" }

PATH=<aosp>/prebuilts/rust-toolchain/linux-x86/<version>/bin:$PATH cargo test --offline
```

To type-check for the phone, the AOSP toolchain's Android standard
library is built with `panic=abort`, which a `cdylib` (the `libs/`
crates) must match:

```
CARGO_PROFILE_DEV_PANIC=abort cargo clippy --offline --lib -p mdmdetect --target aarch64-linux-android
```

Tests that need a real `AF_QIPCRTR` socket run where the kernel has the
`qrtr` module loaded (it includes the name service since Linux 5.7) and
skip themselves elsewhere.

On Android: add this repository to the device manifest (for doha on a
test branch of doha-lineage, at `vendor/open/qcom-daemons`) and build the
modules named in the `Android.bp` files. Replacement daemons are installed
under their own names and enabled per daemon by overriding its init `.rc`
service. Replacement libraries have their own module name (e.g.
`libmdmdetect_open`) but install under the blob's file name, so the blob
must be left out of the build when one is added. None of them is part of
a release build until tested.

## License

Apache License 2.0, see [LICENSE](LICENSE). Source files carry
`SPDX-License-Identifier: Apache-2.0`.
