// SPDX-License-Identifier: Apache-2.0

//! QSEECom client: load Qualcomm TrustZone apps (TAs) and send them commands.
//!
//! Qualcomm phones run security-sensitive work (fingerprint matching,
//! keymaster) in TAs inside the Qualcomm Secure Execution Environment.
//! Linux loads a TA and passes it commands in physically contiguous memory
//! shared with TrustZone. This crate wraps that behind two traits:
//!
//! - [`Backend`]: the kernel interface that loads and finds TAs. The one
//!   implemented so far, [`Legacy`], is the downstream Qualcomm
//!   `/dev/qseecom` char device of msm-4.14 kernels. A mainline backend
//!   (see `doha-mainline/docs/clean-room/MAINLINE-ANALYSIS.md`, "ion and
//!   qseecom", Route A) can implement the same traits later.
//! - [`Session`]: one loaded TA with its shared buffer, for
//!   [`Session::send_cmd`] and [`Session::send_modified_cmd`] (a command
//!   that carries the physical address of a second buffer, patched in by
//!   the kernel).
//!
//! Memory shared with TrustZone comes from an [`Allocator`]: the downstream
//! ion heap `qsecom` on 4.14 ([`IonAllocator`]) or a mainline dma-heap
//! ([`DmaHeapAllocator`]).
//!
//! Sources: the ioctl ABI is our GPL kernel's UAPI header
//! `include/uapi/linux/qseecom.h` and its driver `drivers/misc/qseecom.c`
//! (how the kernel validates and patches requests); ion from
//! `include/uapi/linux/ion.h` and `msm_ion.h`; dma-heaps and dma-buf from
//! mainline `include/uapi/linux/dma-heap.h` and `dma-buf.h`; the split
//! image format (`.mdt` plus `.bNN`) from the kernel's own firmware
//! loader in `qseecom.c`; and the clean-room interface document
//! `doha-mainline/docs/clean-room/fingerprint-fpc.md`. No code was copied.
//!
//! The ABI structures ([`uapi`]) and the image loader ([`image`]) build on
//! every host so they can be tested anywhere. Everything that touches a
//! device exists only on Linux and Android.

pub mod image;
pub mod uapi;

#[cfg(any(target_os = "linux", target_os = "android"))]
mod buffer;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod legacy;

pub use image::{AppImage, ElfClass, ImageError};

#[cfg(any(target_os = "linux", target_os = "android"))]
pub use buffer::{Allocator, DmaBuf, DmaHeapAllocator, IonAllocator};
#[cfg(any(target_os = "linux", target_os = "android"))]
pub use legacy::{Legacy, LegacySession};

use std::io;

/// A byte range inside a session's shared buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub offset: usize,
    pub len: usize,
}

impl Region {
    pub const fn new(offset: usize, len: usize) -> Self {
        Region { offset, len }
    }

    /// True if the range lies inside a buffer of `size` bytes.
    pub fn fits(&self, size: usize) -> bool {
        self.offset
            .checked_add(self.len)
            .is_some_and(|end| end <= size)
    }
}

/// A kernel interface that finds and loads TAs.
pub trait Backend {
    type Session: Session;

    /// QSEE (TrustZone OS) version as the kernel reports it.
    fn version(&self) -> io::Result<u32>;

    /// Binds to `name` if it is already loaded (by another client or the
    /// bootloader); `Ok(None)` if it isn't.
    fn open_app(&self, name: &str, shared_len: usize) -> io::Result<Option<Self::Session>>;

    /// Loads `image` and opens a session with a shared buffer of at least
    /// `shared_len` bytes. If the TA is already loaded the kernel only
    /// takes another reference on it.
    fn load_app(&self, image: &AppImage, shared_len: usize) -> io::Result<Self::Session>;
}

/// The physical address of `buf` is written, as a 32-bit word, at byte
/// `offset` of the request before it goes to TrustZone (and cleared again
/// afterwards). On 4.14 that is the `ion_fd_info` of a modfd command.
pub struct ModFd<'a, B: ?Sized> {
    pub buf: &'a B,
    pub offset: u32,
}

/// Maximum number of [`ModFd`] entries per command (`MAX_ION_FD`).
pub const MAX_MODFD: usize = uapi::MAX_ION_FD;

/// One loaded TA.
pub trait Session {
    /// Buffer type that can be passed in a modified command.
    type Buf: ?Sized;

    /// The app ID TrustZone assigned.
    fn app_id(&self) -> u32;

    /// The buffer shared with TrustZone; requests and responses live here.
    fn shared(&mut self) -> &mut [u8];

    /// Sends the request in `req` and waits; the TA's answer is in `resp`.
    fn send_cmd(&mut self, req: Region, resp: Region) -> io::Result<()>;

    /// Like [`Session::send_cmd`], with the physical addresses of up to
    /// [`MAX_MODFD`] extra buffers patched into the request.
    fn send_modified_cmd(
        &mut self,
        req: Region,
        resp: Region,
        mods: &[ModFd<'_, Self::Buf>],
    ) -> io::Result<()>;

    /// Drops this client's reference on the TA; TrustZone unloads it when
    /// the last reference goes.
    fn unload(self) -> io::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::Region;

    #[test]
    fn region_fits() {
        assert!(Region::new(0, 64).fits(64));
        assert!(Region::new(0x40, 0x40).fits(0x1000));
        assert!(!Region::new(0x40, 0x40).fits(0x7f));
        assert!(!Region::new(usize::MAX, 2).fits(usize::MAX));
    }
}
