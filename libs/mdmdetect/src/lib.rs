// SPDX-License-Identifier: Apache-2.0

//! Open replacement for the vendor library `libmdmdetect.so`.
//!
//! Qualcomm's vendor daemons (qcrild, the GNSS HAL, `pm-service`,
//! `pm-proxy`, `rmt_storage`, `cnss-daemon`, and `libdsutils` users) call
//! `get_system_info()` to learn which modems and remote processors the board
//! has. This library answers the same way the closed one does, as described
//! in `doha-mainline/docs/clean-room/libmdmdetect.md`:
//!
//! - On the downstream 4.14 kernel it walks
//!   `/sys/bus/msm_subsys/devices/*/name` and reports every `modem*`
//!   subsystem as an internal modem (`slpi` and `spss` as additional
//!   processors). On doha that is one entry, `modem`, which `pm-service`
//!   and its clients need for their vote on `/dev/subsys_modem`.
//! - On a mainline kernel there is no `msm_subsys` bus, so the call fails
//!   (returns 1 with both counters 0), exactly as the closed library does
//!   there; the callers fall back to their defaults. Built with feature
//!   `remoteproc`, it reports modems from `/sys/class/remoteproc` instead.
//!
//! Only `get_system_info` is exported from the vendor API: it is the only
//! symbol any doha binary imports. `mdmdetect_get_system_info_at` is ours,
//! for tests against a fake sysfs tree.

#![deny(unsafe_op_in_unsafe_fn)]

pub mod detect;
pub mod layout;
mod log;

use core::ffi::{c_char, c_int, CStr};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;

pub use detect::{fill, Error, Options};
pub use layout::{DevInfo, MdmInfo};

/// Return value for success.
const OK: c_int = 0;
/// Return value for every failure (callers test non-zero, or `> 0`).
const FAILED: c_int = 1;

fn run(opts: Options, info: *mut DevInfo) -> c_int {
    if info.is_null() {
        log::error("get_system_info: NULL argument");
        return FAILED;
    }
    // SAFETY: the caller passes a writable `struct dev_info` (10808 bytes,
    // int-aligned), checked non-NULL above. We only write fields of it.
    let info = unsafe { &mut *info };
    match catch_unwind(AssertUnwindSafe(|| fill(&opts, info))) {
        Ok(Ok(())) => OK,
        Ok(Err(e)) => {
            log::error(&format!("get_system_info: {e}"));
            FAILED
        }
        Err(_) => FAILED,
    }
}

/// Fills `*info` with the board's modems and additional remote processors.
///
/// Returns 0 on success (including "none found"), 1 on failure; on failure
/// `num_modems` and `num_additional` hold what was counted so far (normally
/// 0). Only the counters and the reported entries are written: callers
/// zero the struct first. Keeps no state, so it is thread-safe.
///
/// # Safety
///
/// `info` must be NULL or point to a writable `struct dev_info`.
#[no_mangle]
pub unsafe extern "C" fn get_system_info(info: *mut DevInfo) -> c_int {
    run(Options::default(), info)
}

/// Like [`get_system_info`], with `root` standing in for `/` (NULL: `/`).
/// Not part of the vendor API; for tests against a fake sysfs tree.
///
/// # Safety
///
/// `root` must be NULL or a NUL-terminated string; `info` as for
/// [`get_system_info`].
#[no_mangle]
pub unsafe extern "C" fn mdmdetect_get_system_info_at(
    root: *const c_char,
    info: *mut DevInfo,
) -> c_int {
    let mut opts = Options::default();
    if !root.is_null() {
        // SAFETY: the caller passes a NUL-terminated string.
        let root = unsafe { CStr::from_ptr(root) };
        opts.root = PathBuf::from(OsStr::from_bytes(root.to_bytes()));
    }
    run(opts, info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::ptr;

    #[test]
    fn null_info_fails() {
        // SAFETY: NULL is allowed.
        assert_eq!(unsafe { get_system_info(ptr::null_mut()) }, FAILED);
        assert_eq!(
            unsafe { mdmdetect_get_system_info_at(ptr::null(), ptr::null_mut()) },
            FAILED
        );
    }

    #[test]
    fn missing_root_through_the_c_entry_point() {
        let mut info = DevInfo::zeroed();
        info.num_modems = 7;
        info.num_additional = 7;
        let root = c"/nonexistent/mdmdetect-root";
        // SAFETY: valid string and struct.
        let ret = unsafe { mdmdetect_get_system_info_at(root.as_ptr(), &mut info) };
        assert_eq!(ret, FAILED);
        assert_eq!((info.num_modems, info.num_additional), (0, 0));
    }
}
