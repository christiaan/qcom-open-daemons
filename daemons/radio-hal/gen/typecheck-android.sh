#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
#
# Type-checks radio-hal-open for aarch64-linux-android (vendor) without
# Soong: generates the radio AIDL Rust backends with the tree's `aidl`,
# compiles them and this crate against the vendor rlibs (libbinder_rs, the
# Rust sysroot) an earlier build left in the tree's out/. Writes only to
# WORK. Needs a tree that has built an arm64 vendor image with Rust binder
# services (e.g. a LineageOS 24 build).
#
# Usage: AOSP=<tree> gen/typecheck-android.sh [WORK]   (default WORK: /tmp/radio-hal-typecheck)
set -e
TREE=${AOSP:?set AOSP to the source tree}
T=${1:-/tmp/radio-hal-typecheck}
HERE=$(cd "$(dirname "$0")/.." && pwd)
Q=$(cd "$HERE/../.." && pwd)
I=$TREE/out/soong/.intermediates
V=android_vendor_arm64_armv8-a_cortex-a73_rlib_rlib-std
RUSTC=$(ls -d $TREE/prebuilts/rust-toolchain/linux-x86/1.*/bin/rustc | sort -V | tail -1)
AIDL=$TREE/out/host/linux-x86/bin/aidl
GLUE=$TREE/system/tools/aidl/build/aidl_rust_glue.py
A=$TREE/hardware/interfaces/radio/aidl/aidl_api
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

incs=""; for p in "" .config .data .messaging .modem .network .sim .voice; do incs="$incs -I $A/android.hardware.radio$p/5"; done
declare -A IMPORTS=([config]="" [modem]="" [network]="" [data]="" [voice]="" [sim]="config" [messaging]="network")
ext=""
for p in "" config modem network data voice sim messaging; do
  n=android_hardware_radio${p:+_$p}
  if [ ! -f $T/out/lib$n.rlib ]; then
    d=$A/android.hardware.radio${p:+.$p}/5/android/hardware/radio${p:+/$p}
    rm -rf $T/gen/$n && mkdir -p $T/gen/$n
    $AIDL --lang=rust --structured --stability=vintf --version=5 $incs -o $T/gen/$n $d/*.aidl >/dev/null
    imps=""; deps=""
    if [ -n "$p" ]; then
      for i in "" ${IMPORTS[$p]}; do in=android_hardware_radio${i:+_$i}; imps="$imps -I $in"; deps="$deps --extern $in=$T/out/lib$in.rlib"; done
    fi
    python3 -I $GLUE $T/gen/$n.lib.rs $T/gen/$n $(find $T/gen/$n -name '*.rs') $imps
    $RUSTC $SYS $AIDLX $deps --crate-type rlib --crate-name $n -o $T/out/lib$n.rlib $T/gen/$n.lib.rs
  fi
  ext="$ext --extern $n=$T/out/lib$n.rlib"
done

$RUSTC $SYS --cap-lints allow --crate-type rlib --crate-name libc --cfg 'feature="std"' -o $T/out/liblibc.rlib \
  $TREE/external/rust/android-crates-io/crates/libc/src/lib.rs
$RUSTC $SYS --crate-type rlib --crate-name qrtr --extern libc=$T/out/liblibc.rlib -o $T/out/libqrtr.rlib $Q/crates/qrtr/src/lib.rs
$RUSTC $SYS --crate-type rlib --crate-name qmi --extern qrtr=$T/out/libqrtr.rlib -o $T/out/libqmi.rlib $Q/crates/qmi/src/lib.rs
$RUSTC $SYS --crate-type rlib --crate-name ril_core --extern qmi=$T/out/libqmi.rlib -o $T/out/libril_core.rlib $Q/crates/ril-core/src/lib.rs
$RUSTC $SYS --cfg android_vndk --cfg android_vendor --crate-type bin --crate-name radio_hal_open --emit=metadata \
  -o $T/out/radio_hal_open.rmeta --extern binder=$T/lk/libbinder_rs.rlib --extern libc=$T/out/liblibc.rlib \
  --extern qrtr=$T/out/libqrtr.rlib --extern qmi=$T/out/libqmi.rlib --extern ril_core=$T/out/libril_core.rlib \
  $ext $HERE/src/main.rs
echo "radio-hal-open type-checks for aarch64-linux-android"
