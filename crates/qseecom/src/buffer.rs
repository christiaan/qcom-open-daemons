// SPDX-License-Identifier: Apache-2.0

//! Physically contiguous buffers shared with TrustZone, as mapped dma-bufs.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::ptr::NonNull;

use crate::uapi;

fn cvt(r: libc::c_int) -> io::Result<libc::c_int> {
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

/// `ioctl(2)` with a pointer argument. The request type differs between
/// libcs (`c_int` on bionic and musl, `c_ulong` on glibc), hence `as _`.
///
/// # Safety
/// `arg` must point to the structure `req` expects, valid for the call.
pub(crate) unsafe fn ioctl<T>(fd: RawFd, req: u32, arg: *mut T) -> io::Result<libc::c_int> {
    cvt(libc::ioctl(fd, req as _, arg))
}

/// A dma-buf, mapped read-write into this process.
pub struct DmaBuf {
    fd: OwnedFd,
    ptr: NonNull<u8>,
    len: usize,
}

impl DmaBuf {
    /// Maps a dma-buf fd of `len` bytes.
    pub fn from_fd(fd: OwnedFd, len: usize) -> io::Result<Self> {
        // SAFETY: plain syscall on an fd we own; the result is checked.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let ptr =
            NonNull::new(p.cast::<u8>()).ok_or_else(|| io::Error::other("mmap returned NULL"))?;
        Ok(DmaBuf { fd, ptr, len })
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: the mapping is `len` bytes, lives as long as `self`, and
        // this process only reaches it through `self`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: as in `as_slice`, and `&mut self` makes it exclusive.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    /// `DMA_BUF_IOCTL_SYNC` around CPU access (`start` true before, false
    /// after). The 4.14 qseecom driver also does its own cache maintenance
    /// on cached ion buffers; this is for the CPU side.
    pub fn sync(&self, start: bool) -> io::Result<()> {
        let mut s = uapi::DmaBufSync {
            flags: uapi::DMA_BUF_SYNC_RW
                | if start {
                    uapi::DMA_BUF_SYNC_START
                } else {
                    uapi::DMA_BUF_SYNC_END
                },
        };
        // SAFETY: `s` is a dma_buf_sync.
        unsafe { ioctl(self.fd.as_raw_fd(), uapi::DMA_BUF_IOCTL_SYNC, &mut s) }.map(|_| ())
    }
}

impl AsRawFd for DmaBuf {
    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

impl Drop for DmaBuf {
    fn drop(&mut self) {
        // SAFETY: unmaps exactly the mapping made in `from_fd`.
        unsafe { libc::munmap(self.ptr.as_ptr().cast(), self.len) };
    }
}

fn page_round(len: usize) -> usize {
    len.div_ceil(4096) * 4096
}

/// Source of physically contiguous buffers TrustZone can reach.
pub trait Allocator {
    /// Allocates and maps at least `len` bytes (rounded up to a page),
    /// zero-filled.
    fn alloc(&self, len: usize) -> io::Result<DmaBuf>;
}

/// Legacy ion (msm-4.14): `/dev/ion`, `ION_IOC_ALLOC` from one heap.
pub struct IonAllocator {
    dev: File,
    heap_id: u32,
    flags: u32,
}

impl IonAllocator {
    /// The `qsecom` heap (`ION_QSECOM_HEAP_ID`), uncached. On doha that
    /// heap is the `qseecom_mem` reserved region, so its buffers are
    /// contiguous.
    pub fn qsecom() -> io::Result<Self> {
        Self::new(uapi::ION_QSECOM_HEAP_ID, 0)
    }

    pub fn new(heap_id: u32, flags: u32) -> io::Result<Self> {
        let dev = OpenOptions::new().read(true).open("/dev/ion")?;
        Ok(IonAllocator {
            dev,
            heap_id,
            flags,
        })
    }
}

impl Allocator for IonAllocator {
    fn alloc(&self, len: usize) -> io::Result<DmaBuf> {
        let len = page_round(len);
        let mut req = uapi::IonAllocationData {
            len: len as u64,
            heap_id_mask: 1 << self.heap_id,
            flags: self.flags,
            ..Default::default()
        };
        // SAFETY: `req` is an ion_allocation_data.
        unsafe { ioctl(self.dev.as_raw_fd(), uapi::ION_IOC_ALLOC, &mut req) }?;
        // SAFETY: the kernel returned a new dma-buf fd that nothing else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(req.fd as RawFd) };
        let mut buf = DmaBuf::from_fd(fd, len)?;
        buf.as_mut_slice().fill(0);
        Ok(buf)
    }
}

/// Mainline dma-heap: `/dev/dma_heap/<name>`, `DMA_HEAP_IOCTL_ALLOC`.
/// For TrustZone the heap must hand out contiguous memory (a CMA or
/// carveout heap on the region TZ expects). Not tested yet.
pub struct DmaHeapAllocator {
    dev: File,
}

impl DmaHeapAllocator {
    pub fn new(name: &str) -> io::Result<Self> {
        let dev = OpenOptions::new()
            .read(true)
            .open(format!("/dev/dma_heap/{name}"))?;
        Ok(DmaHeapAllocator { dev })
    }
}

impl Allocator for DmaHeapAllocator {
    fn alloc(&self, len: usize) -> io::Result<DmaBuf> {
        let len = page_round(len);
        let mut req = uapi::DmaHeapAllocationData {
            len: len as u64,
            fd_flags: (libc::O_RDWR | libc::O_CLOEXEC) as u32,
            ..Default::default()
        };
        // SAFETY: `req` is a dma_heap_allocation_data.
        unsafe { ioctl(self.dev.as_raw_fd(), uapi::DMA_HEAP_IOCTL_ALLOC, &mut req) }?;
        // SAFETY: the kernel returned a new dma-buf fd that nothing else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(req.fd as RawFd) };
        let mut buf = DmaBuf::from_fd(fd, len)?;
        buf.as_mut_slice().fill(0);
        Ok(buf)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn page_round() {
        assert_eq!(super::page_round(1), 4096);
        assert_eq!(super::page_round(0x80), 4096);
        assert_eq!(super::page_round(4096), 4096);
        assert_eq!(super::page_round(2_224_000), 2_224_128);
    }
}
