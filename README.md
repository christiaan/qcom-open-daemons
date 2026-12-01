# qcom-open-daemons

Open-source replacements, written in Rust, for the closed Qualcomm
userspace daemons on Android phones, starting with the Motorola Moto G8
Plus (doha, SM6125). The goal is running Android on a mainline Linux
kernel, so this repo replaces the daemons that can't run there because
they depend on Qualcomm's downstream kernel interfaces. Daemons with
working open implementations for mainline aren't rewritten here: the
modem boot chain uses Linaro's `qrtr`, `pd-mapper`, `rmtfs` and
`tqftpserv`.

Status: skeleton only. Nothing here runs yet.

## Clean-room rule

This code is written **only** from:

- the interface documents in `doha_android/docs/clean-room/` (private
  repo; the documenting side of the clean room), and
- public specifications and open-source code under compatible licenses:
  AOSP HAL definitions, Linux and kernel UAPI headers, published QMI
  definitions, Linaro's `qrtr`, `pd-mapper`, `rmtfs` and `tqftpserv`
  (BSD-3-Clause; keep their copyright notices when reusing code).

Never use the vendor binaries, their disassembly, decompiler output,
`strings` dumps, or any code derived from them, and never add such
material to this repository. A contributor (person or agent session) who
has studied the blobs for a component doesn't write that component's
code here. If the documents don't answer a question, ask for it to be
documented; don't look it up in the binary.

The plan, roles and test rules are in `doha_android/docs/clean-room/PLAN.md`.

## Layout

```
crates/qrtr/      QRTR (AF_QIPCRTR) sockets and name-service messages
crates/qmi/       QMI message encoding and decoding (TLVs, services)
daemons/<name>/   one directory per replacement daemon
```

Each crate and daemon has a `Cargo.toml` for host builds and tests and an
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

Tests that need a real `AF_QIPCRTR` socket run where the kernel has the
`qrtr` module loaded (it includes the name service since Linux 5.7) and
skip themselves elsewhere.

On Android: add this repository to the device manifest (for doha on a
test branch of doha-lineage, at `vendor/open/qcom-daemons`) and build the
modules named in the `Android.bp` files. Replacements are installed under
their own names and enabled per daemon by overriding its init `.rc`
service; they are not part of any release build until tested.

## License

Apache License 2.0, see [LICENSE](LICENSE). Source files carry
`SPDX-License-Identifier: Apache-2.0`.
