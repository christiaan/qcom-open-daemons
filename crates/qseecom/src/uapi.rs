// SPDX-License-Identifier: Apache-2.0

//! Kernel ABI: the downstream `/dev/qseecom` ioctls (msm-4.14
//! `include/uapi/linux/qseecom.h`), legacy ion allocation
//! (`include/uapi/linux/ion.h`, `msm_ion.h`), and the mainline dma-heap
//! and dma-buf ioctls (`include/uapi/linux/dma-heap.h`, `dma-buf.h`).
//!
//! Pointer fields keep their native width, so the ioctl numbers (which
//! encode the structure size) are computed from `size_of`.

use core::ffi::{c_uint, c_void};
use core::mem::size_of;

pub const MAX_ION_FD: usize = 4;
pub const MAX_APP_NAME_SIZE: usize = 64;

/// `QSEECOM_IOC_MAGIC`.
pub const QSEECOM_IOC_MAGIC: u32 = 0x97;

/// ELF class values for `app_arch` (`ELFCLASS32`, `ELFCLASS64`).
pub const ELFCLASS32: u32 = 1;
pub const ELFCLASS64: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SendCmdReq {
    pub cmd_req_buf: *mut c_void,
    pub cmd_req_len: c_uint,
    pub resp_buf: *mut c_void,
    pub resp_len: c_uint,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IonFdInfo {
    pub fd: i32,
    pub cmd_buf_offset: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SendModfdCmdReq {
    pub cmd_req_buf: *mut c_void,
    pub cmd_req_len: c_uint,
    pub resp_buf: *mut c_void,
    pub resp_len: c_uint,
    pub ifd_data: [IonFdInfo; MAX_ION_FD],
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct LoadImgReq {
    pub mdt_len: u32,
    pub img_len: u32,
    pub ifd_data_fd: i32,
    pub img_name: [u8; MAX_APP_NAME_SIZE],
    pub app_arch: u32,
    pub app_id: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SetSbMemParamReq {
    pub ifd_data_fd: i32,
    pub virt_sb_base: *mut c_void,
    pub sb_len: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct QseosVersionReq {
    pub qseos_version: c_uint,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AppLoadQuery {
    pub app_name: [u8; MAX_APP_NAME_SIZE],
    pub app_id: u32,
    pub app_arch: u32,
}

/// Linux `_IOC` encoding (asm-generic, used by arm64 and x86).
pub const fn ioc(dir: u32, ty: u32, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | (ty << 8) | nr
}
pub const IOC_NONE: u32 = 0;
pub const IOC_WRITE: u32 = 1;
pub const IOC_READ: u32 = 2;

const fn qseecom_iowr(nr: u32, size: usize) -> u32 {
    ioc(IOC_READ | IOC_WRITE, QSEECOM_IOC_MAGIC, nr, size)
}

pub const QSEECOM_IOCTL_SEND_CMD_REQ: u32 = qseecom_iowr(3, size_of::<SendCmdReq>());
pub const QSEECOM_IOCTL_SEND_MODFD_CMD_REQ: u32 = qseecom_iowr(4, size_of::<SendModfdCmdReq>());
pub const QSEECOM_IOCTL_LOAD_APP_REQ: u32 = qseecom_iowr(7, size_of::<LoadImgReq>());
pub const QSEECOM_IOCTL_SET_MEM_PARAM_REQ: u32 = qseecom_iowr(8, size_of::<SetSbMemParamReq>());
pub const QSEECOM_IOCTL_UNLOAD_APP_REQ: u32 = ioc(IOC_NONE, QSEECOM_IOC_MAGIC, 9, 0);
pub const QSEECOM_IOCTL_GET_QSEOS_VERSION_REQ: u32 = qseecom_iowr(10, size_of::<QseosVersionReq>());
pub const QSEECOM_IOCTL_APP_LOADED_QUERY_REQ: u32 = qseecom_iowr(15, size_of::<AppLoadQuery>());

/// Legacy (4.14) ion: `struct ion_allocation_data`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct IonAllocationData {
    pub len: u64,
    pub heap_id_mask: u32,
    pub flags: u32,
    pub fd: u32,
    pub unused: u32,
}
pub const ION_IOC_ALLOC: u32 = ioc(
    IOC_READ | IOC_WRITE,
    b'I' as u32,
    0,
    size_of::<IonAllocationData>(),
);
/// `ION_QSECOM_HEAP_ID` in msm-4.14 `msm_ion.h`.
pub const ION_QSECOM_HEAP_ID: u32 = 27;

/// Mainline `struct dma_heap_allocation_data`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DmaHeapAllocationData {
    pub len: u64,
    pub fd: u32,
    pub fd_flags: u32,
    pub heap_flags: u64,
}
pub const DMA_HEAP_IOCTL_ALLOC: u32 = ioc(
    IOC_READ | IOC_WRITE,
    b'H' as u32,
    0,
    size_of::<DmaHeapAllocationData>(),
);

/// `struct dma_buf_sync`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DmaBufSync {
    pub flags: u64,
}
pub const DMA_BUF_IOCTL_SYNC: u32 = ioc(IOC_WRITE, b'b' as u32, 0, size_of::<DmaBufSync>());
pub const DMA_BUF_SYNC_READ: u64 = 1;
pub const DMA_BUF_SYNC_WRITE: u64 = 2;
pub const DMA_BUF_SYNC_RW: u64 = DMA_BUF_SYNC_READ | DMA_BUF_SYNC_WRITE;
pub const DMA_BUF_SYNC_START: u64 = 0;
pub const DMA_BUF_SYNC_END: u64 = 4;

/// Copies `name` into a NUL-terminated fixed-size name field. `None` if
/// it doesn't fit (63 bytes at most) or contains a NUL.
pub fn app_name(name: &str) -> Option<[u8; MAX_APP_NAME_SIZE]> {
    let b = name.as_bytes();
    if b.len() >= MAX_APP_NAME_SIZE || b.contains(&0) {
        return None;
    }
    let mut out = [0u8; MAX_APP_NAME_SIZE];
    out[..b.len()].copy_from_slice(b);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The sizes `strace` decoded on doha (aarch64), from
    // fingerprint-fpc.md section A.
    #[cfg(target_pointer_width = "64")]
    #[test]
    fn struct_sizes_lp64() {
        assert_eq!(size_of::<QseosVersionReq>(), 4);
        assert_eq!(size_of::<AppLoadQuery>(), 0x48);
        assert_eq!(size_of::<LoadImgReq>(), 0x54);
        assert_eq!(size_of::<SetSbMemParamReq>(), 0x18);
        assert_eq!(size_of::<SendModfdCmdReq>(), 0x40);
        assert_eq!(size_of::<SendCmdReq>(), 0x20);
        assert_eq!(size_of::<IonAllocationData>(), 24);
        assert_eq!(size_of::<DmaHeapAllocationData>(), 24);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn field_offsets_lp64() {
        assert_eq!(core::mem::offset_of!(SendModfdCmdReq, resp_buf), 16);
        // ifd_data follows resp_len directly (4-byte aligned), then 4 bytes of tail padding.
        assert_eq!(core::mem::offset_of!(SendModfdCmdReq, ifd_data), 28);
        assert_eq!(core::mem::offset_of!(LoadImgReq, img_name), 12);
        assert_eq!(core::mem::offset_of!(LoadImgReq, app_arch), 76);
        assert_eq!(core::mem::offset_of!(LoadImgReq, app_id), 80);
        assert_eq!(core::mem::offset_of!(SetSbMemParamReq, virt_sb_base), 8);
        assert_eq!(core::mem::offset_of!(AppLoadQuery, app_arch), 68);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn ioctl_numbers_lp64() {
        assert_eq!(QSEECOM_IOCTL_SEND_CMD_REQ, 0xc020_9703);
        assert_eq!(QSEECOM_IOCTL_SEND_MODFD_CMD_REQ, 0xc040_9704);
        assert_eq!(QSEECOM_IOCTL_LOAD_APP_REQ, 0xc054_9707);
        assert_eq!(QSEECOM_IOCTL_SET_MEM_PARAM_REQ, 0xc018_9708);
        assert_eq!(QSEECOM_IOCTL_UNLOAD_APP_REQ, 0x0000_9709);
        assert_eq!(QSEECOM_IOCTL_GET_QSEOS_VERSION_REQ, 0xc004_970a);
        assert_eq!(QSEECOM_IOCTL_APP_LOADED_QUERY_REQ, 0xc048_970f);
        assert_eq!(ION_IOC_ALLOC, 0xc018_4900);
        assert_eq!(DMA_HEAP_IOCTL_ALLOC, 0xc018_4800);
        assert_eq!(DMA_BUF_IOCTL_SYNC, 0x4008_6200);
    }

    #[test]
    fn app_name_field() {
        let n = app_name("fpctzapp").unwrap();
        assert_eq!(&n[..9], b"fpctzapp\0");
        assert!(n[9..].iter().all(|&b| b == 0));
        assert!(app_name(&"x".repeat(63)).is_some());
        assert!(app_name(&"x".repeat(64)).is_none());
        assert!(app_name("a\0b").is_none());
    }
}
