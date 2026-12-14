#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
#
# Type-checks gnss-hal-open for aarch64-linux-android (vendor) without
# Soong: generates the android.hardware.gnss V7 AIDL Rust backend with the
# tree's `aidl`, compiles it and this crate against the vendor rlibs
# (libbinder_rs, the Rust sysroot) an earlier build left in the tree's
# out/. Writes only to WORK. Needs a tree that has built an arm64 vendor
# image with Rust binder services (e.g. a LineageOS 24 build). Same method
# as daemons/radio-hal/gen/typecheck-android.sh.
#
# Usage: AOSP=<tree> gen/typecheck-android.sh [WORK]   (default WORK: /tmp/gnss-hal-typecheck)
set -e
TREE=${AOSP:?set AOSP to the source tree}
T=${1:-/tmp/gnss-hal-typecheck}
HERE=$(cd "$(dirname "$0")/.." && pwd)
Q=$(cd "$HERE/../.." && pwd)
I=$TREE/out/soong/.intermediates
V=android_vendor_arm64_armv8-a_cortex-a73_rlib_rlib-std
RUSTC=$(ls -d $TREE/prebuilts/rust-toolchain/linux-x86/1.*/bin/rustc | sort -V | tail -1)
AIDL=$TREE/out/host/linux-x86/bin/aidl
GLUE=$TREE/system/tools/aidl/build/aidl_rust_glue.py
A=$TREE/hardware/interfaces/gnss/aidl/aidl_api/android.hardware.gnss/7
mkdir -p $T/gen $T/out $T/lk $T/sysroot/lib/rustlib/aarch64-linux-android/lib
export RUSTC_BOOTSTRAP=1

# Soong's sysroot (std built by Soong, not the toolchain's) and binder's deps.
for m in $I/prebuilts/rust-toolchain/linux-x86/*; do
  f=$(find $m -path '*android_vendor_arm64*' -name '*.rlib' | head -1)
  [ -n "$f" ] && ln -sf $f $T/sysroot/lib/rustlib/aarch64-linux-android/lib/
done
for n in libbinder_rs libdowncast_rs libbinder_rs_ndk_compat libbinder_ndk_compat_bindgen \
         libbinder_ndk_sys libzerocopy liblog_rust libstatic_assertions liblibc; do
  ln -sf $(find $I -path "*/$V/$n.rlib" | head -1) $T/lk/$n.rlib
done
for n in zerocopy-derive/libzerocopy_derive async-trait/libasync_trait; do
  ln -sf $I/external/rust/android-crates-io/crates/$n/linux_glibc_x86_64/$(basename $n).so $T/lk/
done

SYS="--sysroot $T/sysroot -Zcrate-attr=feature(rustc_private) --edition 2021 --target aarch64-linux-android -C panic=abort -L dependency=$T/lk -L dependency=$T/out"
AIDLX="--extern binder=$T/lk/libbinder_rs.rlib --extern zerocopy=$T/lk/libzerocopy.rlib --extern async_trait=$T/lk/libasync_trait.so --extern static_assertions=$T/lk/libstatic_assertions.rlib --cfg android_vndk --cfg android_vendor --cfg feature=\"std\" --cap-lints allow"

n=android_hardware_gnss
if [ ! -f $T/out/lib$n.rlib ]; then
  rm -rf $T/gen/$n && mkdir -p $T/gen/$n
  $AIDL --lang=rust --structured --stability=vintf --version=7 -I $A -o $T/gen/$n $(find $A -name '*.aidl') >/dev/null
  python3 -I $GLUE $T/gen/$n.lib.rs $T/gen/$n $(find $T/gen/$n -name '*.rs')
  $RUSTC $SYS $AIDLX --crate-type rlib --crate-name $n -o $T/out/lib$n.rlib $T/gen/$n.lib.rs
fi

$RUSTC $SYS --cap-lints allow --crate-type rlib --crate-name libc --cfg 'feature="std"' -o $T/out/liblibc.rlib \
  $TREE/external/rust/android-crates-io/crates/libc/src/lib.rs
$RUSTC $SYS --crate-type rlib --crate-name qrtr --extern libc=$T/out/liblibc.rlib -o $T/out/libqrtr.rlib $Q/crates/qrtr/src/lib.rs
$RUSTC $SYS --crate-type rlib --crate-name qmi --extern qrtr=$T/out/libqrtr.rlib -o $T/out/libqmi.rlib $Q/crates/qmi/src/lib.rs
$RUSTC $SYS --crate-type rlib --crate-name gnss_core --extern qmi=$T/out/libqmi.rlib -o $T/out/libgnss_core.rlib $Q/crates/gnss-core/src/lib.rs
$RUSTC $SYS --cfg android_vndk --cfg android_vendor --crate-type bin --crate-name gnss_hal_open --emit=metadata \
  -o $T/out/gnss_hal_open.rmeta --extern binder=$T/lk/libbinder_rs.rlib --extern libc=$T/out/liblibc.rlib \
  --extern qrtr=$T/out/libqrtr.rlib --extern qmi=$T/out/libqmi.rlib --extern gnss_core=$T/out/libgnss_core.rlib \
  --extern $n=$T/out/lib$n.rlib $HERE/src/main.rs
echo "gnss-hal-open type-checks for aarch64-linux-android"
