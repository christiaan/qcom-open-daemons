// SPDX-License-Identifier: Apache-2.0

//! ioctl request numbers. bindgen can't expand the `_IOWR()` macros, so
//! they are rebuilt here from the struct sizes bindgen generated; on 32-bit
//! ARM the results must equal the command values observed on the phone
//! (camera-raw.md, "ABI"), which is checked at compile time.

use crate::uapi::*;
use core::mem::size_of;

const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

const fn ioc(dir: u32, ty: u8, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | nr
}
const fn iowr<T>(ty: u8, nr: u32) -> u32 {
    ioc(IOC_READ | IOC_WRITE, ty, nr, size_of::<T>())
}
const fn iow<T>(ty: u8, nr: u32) -> u32 {
    ioc(IOC_WRITE, ty, nr, size_of::<T>())
}
const fn ior<T>(ty: u8, nr: u32) -> u32 {
    ioc(IOC_READ, ty, nr, size_of::<T>())
}

const P: u32 = BASE_VIDIOC_PRIVATE;

pub const DAEMON_DISABLED: u32 = iow::<msm_v4l2_event_data>(b'V', P + 35);
pub const SENSOR_CFG: u32 = iowr::<sensorb_cfg_data>(b'V', P + 1);
pub const GET_SUBDEV_ID: u32 = iowr::<u32>(b'V', P + 3);
pub const CSIPHY_IO_CFG: u32 = iowr::<csiphy_cfg_data>(b'V', P + 4);
pub const CSID_IO_CFG: u32 = iowr::<csid_cfg_data>(b'V', P + 5);
pub const ISPIF_CFG: u32 = iowr::<ispif_cfg_data>(b'V', P);
pub const ISPIF_CFG_EXT: u32 = iowr::<ispif_cfg_data_ext>(b'V', P + 1);

pub const VFE_REG_CFG: u32 = iowr::<msm_vfe_cfg_cmd2>(b'V', msm_isp_ioctl_cmd_code_MSM_VFE_REG_CFG);
pub const ISP_ENQUEUE_BUF: u32 =
    iowr::<msm_isp_qbuf_info>(b'V', msm_isp_ioctl_cmd_code_MSM_ISP_ENQUEUE_BUF);
pub const ISP_RELEASE_BUF: u32 =
    iowr::<msm_isp_buf_request>(b'V', msm_isp_ioctl_cmd_code_MSM_ISP_RELEASE_BUF);
pub const ISP_REQUEST_STREAM: u32 =
    iowr::<msm_vfe_axi_stream_request_cmd>(b'V', msm_isp_ioctl_cmd_code_MSM_ISP_REQUEST_STREAM);
pub const ISP_CFG_STREAM: u32 =
    iowr::<msm_vfe_axi_stream_cfg_cmd>(b'V', msm_isp_ioctl_cmd_code_MSM_ISP_CFG_STREAM);
pub const ISP_RELEASE_STREAM: u32 =
    iowr::<msm_vfe_axi_stream_release_cmd>(b'V', msm_isp_ioctl_cmd_code_MSM_ISP_RELEASE_STREAM);
pub const ISP_INPUT_CFG: u32 =
    iowr::<msm_vfe_input_cfg>(b'V', msm_isp_ioctl_cmd_code_MSM_ISP_INPUT_CFG);
pub const ISP_UPDATE_STREAM: u32 =
    iowr::<msm_vfe_axi_stream_update_cmd>(b'V', msm_isp_ioctl_cmd_code_MSM_ISP_UPDATE_STREAM);
pub const ISP_SMMU_ATTACH: u32 =
    iowr::<msm_vfe_smmu_attach_cmd>(b'V', msm_isp_ioctl_cmd_code_MSM_ISP_SMMU_ATTACH);
pub const ISP_REQUEST_BUF_VER2: u32 =
    iowr::<msm_isp_buf_request_ver2>(b'V', msm_isp_ioctl_cmd_code_MSM_ISP_REQUEST_BUF_VER2);

pub const S_FMT: u32 = iowr::<v4l2_format>(b'V', 5);
pub const REQBUFS: u32 = iowr::<v4l2_requestbuffers>(b'V', 8);
pub const QBUF: u32 = iowr::<v4l2_buffer>(b'V', 15);
pub const DQBUF: u32 = iowr::<v4l2_buffer>(b'V', 17);
pub const STREAMON: u32 = iow::<i32>(b'V', 18);
pub const STREAMOFF: u32 = iow::<i32>(b'V', 19);
pub const S_PARM: u32 = iowr::<v4l2_streamparm>(b'V', 22);
pub const G_CTRL: u32 = iowr::<v4l2_control>(b'V', 27);
pub const DQEVENT: u32 = ior::<v4l2_event>(b'V', 89);
pub const SUBSCRIBE_EVENT: u32 = iow::<v4l2_event_subscription>(b'V', 90);

pub const ION_IOC_ALLOC: u32 = iowr::<ion_allocation_data>(b'I', 0);
pub const DMA_BUF_IOCTL_SYNC: u32 = iow::<dma_buf_sync>(b'b', 0);

/// The 32-bit command values seen on the phone (camera-raw.md table).
#[cfg(target_pointer_width = "32")]
const _: () = {
    assert!(DAEMON_DISABLED == 0x404056e3);
    assert!(SENSOR_CFG == 0xc0b056c1);
    assert!(GET_SUBDEV_ID == 0xc00456c3);
    assert!(CSIPHY_IO_CFG == 0xc00856c4);
    assert!(CSID_IO_CFG == 0xc00856c5);
    assert!(ISPIF_CFG == 0xc17056c0);
    assert!(ISPIF_CFG_EXT == 0xc00c56c1);
    assert!(VFE_REG_CFG == 0xc00c56c0);
    assert!(ISP_ENQUEUE_BUF == 0xc03456c2);
    assert!(ISP_RELEASE_BUF == 0xc01456c3);
    assert!(ISP_REQUEST_STREAM == 0xc09056c4);
    assert!(ISP_CFG_STREAM == 0xc02c56c5);
    assert!(ISP_RELEASE_STREAM == 0xc00456c6);
    assert!(ISP_INPUT_CFG == 0xc0ac56c7);
    assert!(ISP_UPDATE_STREAM == 0xc74c56cd);
    assert!(ISP_SMMU_ATTACH == 0xc00856cf);
    assert!(ISP_REQUEST_BUF_VER2 == 0xc02856dd);
    // The doc's values for S_FMT (0xc0d05605), QBUF (0xc058560f) and DQBUF
    // (0xc0585611) are the 64-bit forms: the kernel's v4l2 compat layer
    // converts the standard V4L2 ioctls before the driver (and the
    // observation hook) sees them. The 32-bit forms are below; REQBUFS and
    // S_PARM have the same size on both.
    assert!(S_FMT == 0xc0cc5605);
    assert!(REQBUFS == 0xc0145608);
    assert!(QBUF == 0xc044560f);
    assert!(DQBUF == 0xc0445611);
    assert!(S_PARM == 0xc0cc5616);
    assert!(size_of::<msm_ispif_param_data_ext>() == 724);
};
