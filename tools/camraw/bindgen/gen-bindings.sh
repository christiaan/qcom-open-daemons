#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Regenerates src/uapi.rs from the doha kernel's UAPI headers for 32-bit ARM.
# Usage: gen-bindings.sh <doha-kernel> <aosp-tree>
set -eu
export RUSTFMT="${RUSTFMT:-$2/prebuilts/rust-toolchain/linux-x86/1.91.1/bin/rustfmt}"
K=$1; A=$2
HERE=$(dirname "$0")
# Only the msm headers come from the kernel tree; the generic Linux headers
# come from bionic's sanitized copy (the raw kernel ones need kernel-only
# includes). The structs used here have the same layout in both.
INC=$(mktemp -d); trap 'rm -rf "$INC"' EXIT
mkdir -p "$INC/media" "$INC/linux"
for h in msmb_camera.h msm_camsensor_sdk.h msm_cam_sensor.h msmb_isp.h msmb_ispif.h; do
  ln -s "$K/include/uapi/media/$h" "$INC/media/$h"
done
ln -s "$K/include/uapi/linux/msm_ion.h" "$INC/linux/msm_ion.h"
ln -s "$K/drivers/staging/android/uapi/ion.h" "$INC/linux/ion.h"
"$A/prebuilts/clang-tools/linux-x86/bin/bindgen" "$HERE/wrapper.h" \
  --use-core --no-layout-tests --no-doc-comments --default-enum-style=consts \
  --allowlist-type 'msm_.*|sensorb_.*|csid_.*|csiphy_.*|ispif_.*|ion_.*|v4l2_.*|dma_buf_.*|camera_.*|sensor_.*|cam_.*' \
  --allowlist-var 'BASE_VIDIOC_PRIVATE|MSM_.*|ION_.*|V4L2_.*|VIDIOC_.*|ISP_.*|DMA_BUF_.*|CFG_.*|CSID_.*|CSIPHY_.*|ISPIF_.*|VFE_.*|MAX_.*|I2C_.*|SUB_MODULE_.*|RDI_.*|UPDATE_.*|.*_INTF_.*' \
  --raw-line '// SPDX-License-Identifier: GPL-2.0 WITH Linux-syscall-note' \
  --raw-line '// Generated from Linux kernel UAPI headers (see gen-bindings.sh).' \
  -o "$HERE/../src/uapi.rs" -- \
  --target=armv7a-linux-androideabi -ffreestanding -D__user= -D__KERNEL_STRICT_NAMES \
  -isystem "$A/prebuilts/clang-tools/linux-x86/lib64/clang/21/include" -I"$INC" \
  -I"$A/bionic/libc/kernel/android/uapi" -I"$A/bionic/libc/kernel/uapi/asm-arm" -I"$A/bionic/libc/kernel/uapi"
