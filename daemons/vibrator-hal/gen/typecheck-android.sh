#!/bin/bash
# SPDX-License-Identifier: Apache-2.0
#
# Type-checks vibrator-hal-open for aarch64-linux-android (vendor) without
# Soong: generates the android.hardware.vibrator V4 AIDL Rust backend with the
# tree's `aidl`, compiles it and this crate against the vendor rlibs
# (libbinder_rs, the Rust sysroot) an earlier build left in the tree's
# out/. Writes only to WORK. Needs a tree that has built an arm64 vendor
# image with Rust binder services (e.g. a LineageOS 24 build). Same method as
# daemons/gnss-hal/gen/typecheck-android.sh.
#
# Usage: AOSP=<tree> gen/typecheck-android.sh [WORK]   (default WORK: /tmp/vibrator-hal-typecheck)
set -e
TREE=${AOSP:?set AOSP to the source tree}
T=${1:-/tmp/vibrator-hal-typecheck}
HERE=$(cd "$(dirname "$0")/.." && pwd)
I=$TREE/out/soong/.intermediates
V=android_vendor_arm64_armv8-a_cortex-a73_rlib_rlib-std
RUSTC=$(ls -d $TREE/prebuilts/rust-toolchain/linux-x86/1.*/bin/rustc | sort -V | tail -1)
AIDL=$TREE/out/host/linux-x86/bin/aidl
GLUE=$TREE/system/tools/aidl/build/aidl_rust_glue.py
A=$TREE/hardware/interfaces/vibrator/aidl/aidl_api/android.hardware.vibrator/4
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

# gen NAME VERSION API_DIR [DEP...]: the Rust backend of one AIDL interface;
# DEPs are earlier NAMEs, passed as --extern and as -I for the AIDL files.
gen() {
  n=$1; ver=$2; dir=$3; shift 3
  [ -f $T/out/lib$n.rlib ] && return
  inc="-I $TREE/frameworks/native/aidl/binder"; ext=""; imp=""
  for d in "$@"; do inc="$inc -I $T/api/$d"; ext="$ext --extern $d=$T/out/lib$d.rlib"; imp="$imp -I $d"; done
  mkdir -p $T/api/$n && cp -r $dir/. $T/api/$n/
  rm -rf $T/gen/$n && mkdir -p $T/gen/$n
  $AIDL --lang=rust --structured --stability=vintf --version=$ver -I $dir $inc -o $T/gen/$n $(find $dir -name '*.aidl') >/dev/null
  python3 -I $GLUE $imp $T/gen/$n.lib.rs $T/gen/$n $(find $T/gen/$n -name '*.rs')
  $RUSTC $SYS $AIDLX $ext --crate-type rlib --crate-name $n -o $T/out/lib$n.rlib $T/gen/$n.lib.rs
}
H=$TREE/hardware/interfaces
gen android_hardware_common 2 $H/common/aidl/aidl_api/android.hardware.common/2
gen android_hardware_common_fmq 1 $H/common/fmq/aidl/aidl_api/android.hardware.common.fmq/1 android_hardware_common
gen android_media_audio_common_types 5 $TREE/system/hardware/interfaces/media/aidl_api/android.media.audio.common.types/5 android_hardware_common
gen android_hardware_vibrator 4 $A android_hardware_common android_hardware_common_fmq android_media_audio_common_types
n=android_hardware_vibrator

$RUSTC $SYS --cap-lints allow --crate-type rlib --crate-name libc --cfg 'feature="std"' -o $T/out/liblibc.rlib \
  $TREE/external/rust/android-crates-io/crates/libc/src/lib.rs
$RUSTC $SYS --cfg android_vndk --cfg android_vendor --crate-type bin --crate-name vibrator_hal_open --emit=metadata \
  -o $T/out/vibrator_hal_open.rmeta --extern binder=$T/lk/libbinder_rs.rlib --extern libc=$T/out/liblibc.rlib \
  --extern $n=$T/out/lib$n.rlib $HERE/src/main.rs
echo "vibrator-hal-open type-checks for aarch64-linux-android"
