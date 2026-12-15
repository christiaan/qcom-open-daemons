// SPDX-License-Identifier: Apache-2.0

//! The C structs filled by `get_system_info`.
//!
//! Layout from `doha-mainline/docs/clean-room/libmdmdetect.md` ("Struct
//! layout"): only `int` and fixed `char` arrays, no pointers, so it is the
//! same on arm64 and arm32. The vendor callers are already compiled against
//! it, so every size and offset is checked at compile time below. The
//! field names `num_modems`, `mdm_list` and `type` are the public ones (from
//! `wcnss_service.c`); the others are ours.

use core::ffi::c_int;
use core::mem::{offset_of, size_of};

/// `type` of an external (eSoC) modem; public name `MDM_TYPE_EXTERNAL`.
pub const MDM_TYPE_EXTERNAL: c_int = 0;
/// `type` of an internal modem (`modem*` subsystem).
pub const MDM_TYPE_INTERNAL: c_int = 1;
/// `type` of the sensor DSP (`slpi`), only in `extra_list`.
pub const MDM_TYPE_SENSOR_DSP: c_int = 2;
/// `type` of the secure processor (`spss`), only in `extra_list`.
pub const MDM_TYPE_SECURE_PROC: c_int = 3;

/// Size of the short string fields (`name`, `link`, `esoc_node`,
/// `extra_link_info`), including the NUL. `MAX_NAME_LEN` in callers.
pub const NAME_LEN: usize = 32;
/// Size of the path fields (`powerup_node`, `drv_port`, `ramdump_path`).
pub const PATH_LEN: usize = 255;
/// Entries in `mdm_list`.
pub const MAX_MODEMS: usize = 4;
/// Entries in `extra_list`.
pub const MAX_ADDITIONAL: usize = 8;

/// One modem or remote processor (`struct mdm_info`, 900 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MdmInfo {
    pub type_: c_int,
    pub name: [u8; NAME_LEN],
    pub link: [u8; NAME_LEN],
    pub powerup_node: [u8; PATH_LEN],
    pub drv_port: [u8; PATH_LEN],
    pub ramdump_path: [u8; PATH_LEN],
    pub esoc_node: [u8; NAME_LEN],
    pub extra_link_info: [u8; NAME_LEN],
}

/// The whole answer (`struct dev_info`, 10808 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DevInfo {
    pub num_modems: c_int,
    pub num_additional: c_int,
    pub mdm_list: [MdmInfo; MAX_MODEMS],
    pub extra_list: [MdmInfo; MAX_ADDITIONAL],
}

const _: () = {
    assert!(size_of::<c_int>() == 4);

    assert!(size_of::<MdmInfo>() == 900);
    assert!(offset_of!(MdmInfo, type_) == 0);
    assert!(offset_of!(MdmInfo, name) == 4);
    assert!(offset_of!(MdmInfo, link) == 36);
    assert!(offset_of!(MdmInfo, powerup_node) == 68);
    assert!(offset_of!(MdmInfo, drv_port) == 323);
    assert!(offset_of!(MdmInfo, ramdump_path) == 578);
    assert!(offset_of!(MdmInfo, esoc_node) == 833);
    assert!(offset_of!(MdmInfo, extra_link_info) == 865);

    assert!(size_of::<DevInfo>() == 10808);
    assert!(offset_of!(DevInfo, num_modems) == 0);
    assert!(offset_of!(DevInfo, num_additional) == 4);
    assert!(offset_of!(DevInfo, mdm_list) == 8);
    assert!(offset_of!(DevInfo, extra_list) == 3608);
};

impl MdmInfo {
    /// An all-zero entry, as callers leave it after their `memset`.
    pub const fn zeroed() -> Self {
        MdmInfo {
            type_: 0,
            name: [0; NAME_LEN],
            link: [0; NAME_LEN],
            powerup_node: [0; PATH_LEN],
            drv_port: [0; PATH_LEN],
            ramdump_path: [0; PATH_LEN],
            esoc_node: [0; NAME_LEN],
            extra_link_info: [0; NAME_LEN],
        }
    }
}

impl DevInfo {
    /// An all-zero struct, as every caller passes it in.
    pub const fn zeroed() -> Self {
        DevInfo {
            num_modems: 0,
            num_additional: 0,
            mdm_list: [MdmInfo::zeroed(); MAX_MODEMS],
            extra_list: [MdmInfo::zeroed(); MAX_ADDITIONAL],
        }
    }
}

/// Stores `value` in a fixed `char` field: truncated to leave room for the
/// NUL, rest of the field zeroed.
pub(crate) fn set_str(field: &mut [u8], value: &[u8]) {
    let n = value.len().min(field.len() - 1);
    field[..n].copy_from_slice(&value[..n]);
    field[n..].fill(0);
}

/// The NUL-terminated string in a fixed `char` field (for tests and logs).
pub fn get_str(field: &[u8]) -> &[u8] {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    &field[..end]
}
