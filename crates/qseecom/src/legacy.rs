// SPDX-License-Identifier: Apache-2.0

//! Backend for the downstream msm-4.14 `/dev/qseecom` char device.
//!
//! One open fd is one client. On a fresh fd the kernel accepts
//! `APP_LOADED_QUERY` (binds the fd to an already-loaded TA, `EEXIST`) or
//! `LOAD_APP` (loads it, or takes another reference if it is loaded);
//! after that `SET_MEM_PARAM` registers the shared buffer, and commands
//! must have their request and response inside it. `UNLOAD_APP`, or
//! closing the fd, drops the reference; TrustZone unloads the TA when the
//! last one goes (`drivers/misc/qseecom.c`; fingerprint-fpc.md
//! "Shutdown").

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::PathBuf;

use crate::buffer::{ioctl, Allocator, DmaBuf, IonAllocator};
use crate::image::AppImage;
use crate::uapi::{self, IonFdInfo};
use crate::{Backend, ModFd, Region, Session, MAX_MODFD};

pub struct Legacy<A: Allocator = IonAllocator> {
    path: PathBuf,
    alloc: A,
}

impl Legacy<IonAllocator> {
    /// `/dev/qseecom` with buffers from the ion `qsecom` heap.
    pub fn new() -> io::Result<Self> {
        Ok(Legacy {
            path: "/dev/qseecom".into(),
            alloc: IonAllocator::qsecom()?,
        })
    }
}

impl<A: Allocator> Legacy<A> {
    pub fn with_allocator(path: impl Into<PathBuf>, alloc: A) -> Self {
        Legacy {
            path: path.into(),
            alloc,
        }
    }

    pub fn allocator(&self) -> &A {
        &self.alloc
    }

    fn open(&self) -> io::Result<File> {
        OpenOptions::new().read(true).write(true).open(&self.path)
    }

    /// Opens a client fd and asks for the version first, as the closed
    /// client does on each new fd (fingerprint-fpc.md section A).
    fn open_client(&self) -> io::Result<File> {
        let f = self.open()?;
        version_of(&f)?;
        Ok(f)
    }

    /// `APP_LOADED_QUERY`: `Some(app_id)` if loaded (the fd is then bound
    /// to it), `None` if not.
    fn query(f: &File, name: &str) -> io::Result<Option<u32>> {
        let mut q = uapi::AppLoadQuery {
            app_name: name_field(name)?,
            app_id: 0,
            app_arch: 0,
        };
        // SAFETY: `q` is a qseecom_qseos_app_load_query.
        match unsafe {
            ioctl(
                f.as_raw_fd(),
                uapi::QSEECOM_IOCTL_APP_LOADED_QUERY_REQ,
                &mut q,
            )
        } {
            Ok(_) => Ok(None),
            Err(e) if e.raw_os_error() == Some(libc::EEXIST) => Ok(Some(q.app_id)),
            Err(e) => Err(e),
        }
    }

    fn session(&self, fd: File, app_id: u32, shared_len: usize) -> io::Result<LegacySession> {
        let shared = self.alloc.alloc(shared_len.max(1))?;
        let mut req = uapi::SetSbMemParamReq {
            ifd_data_fd: shared.as_raw_fd(),
            virt_sb_base: shared.as_ptr().cast(),
            sb_len: u32::try_from(shared.len()).map_err(|_| einval("shared buffer too large"))?,
        };
        // SAFETY: `req` is a qseecom_set_sb_mem_param_req whose base points
        // at `shared`, which the session keeps mapped for its lifetime.
        unsafe {
            ioctl(
                fd.as_raw_fd(),
                uapi::QSEECOM_IOCTL_SET_MEM_PARAM_REQ,
                &mut req,
            )
        }?;
        Ok(LegacySession { fd, app_id, shared })
    }
}

fn version_of(f: &File) -> io::Result<u32> {
    let mut v = uapi::QseosVersionReq::default();
    // SAFETY: `v` is a qseecom_qseos_version_req.
    unsafe {
        ioctl(
            f.as_raw_fd(),
            uapi::QSEECOM_IOCTL_GET_QSEOS_VERSION_REQ,
            &mut v,
        )
    }?;
    Ok(v.qseos_version)
}

fn einval(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.to_owned())
}

fn name_field(name: &str) -> io::Result<[u8; uapi::MAX_APP_NAME_SIZE]> {
    uapi::app_name(name).ok_or_else(|| einval("bad TA name"))
}

/// The `qseecom_load_img_req` for `image` in a buffer with fd `fd`.
pub fn load_req(image: &AppImage, fd: i32) -> io::Result<uapi::LoadImgReq> {
    Ok(uapi::LoadImgReq {
        mdt_len: image.mdt_len,
        img_len: image.img_len(),
        ifd_data_fd: fd,
        img_name: name_field(&image.name)?,
        app_arch: image.class.app_arch(),
        app_id: 0,
    })
}

/// The `qseecom_send_cmd_req` for `req`/`resp` in a shared buffer at
/// `base` of `sb_len` bytes, checked the way the kernel checks it.
pub fn send_cmd_req(
    base: *mut u8,
    sb_len: usize,
    req: Region,
    resp: Region,
) -> io::Result<uapi::SendCmdReq> {
    if req.len == 0 || !req.fits(sb_len) || !resp.fits(sb_len) || req.len + resp.len > sb_len {
        return Err(einval("request/response outside the shared buffer"));
    }
    // The kernel also wants the response pointer inside the buffer.
    if resp.offset >= sb_len {
        return Err(einval("response outside the shared buffer"));
    }
    Ok(uapi::SendCmdReq {
        cmd_req_buf: base.wrapping_add(req.offset).cast(),
        cmd_req_len: req.len as u32,
        resp_buf: base.wrapping_add(resp.offset).cast(),
        resp_len: resp.len as u32,
    })
}

/// The `qseecom_send_modfd_cmd_req`: `send_cmd_req` plus one
/// `ion_fd_info` per (fd, offset). Each offset must leave room for the
/// 32-bit address inside the request; unused entries are fd 0, which the
/// kernel skips.
pub fn send_modfd_req(
    base: *mut u8,
    sb_len: usize,
    req: Region,
    resp: Region,
    mods: &[(i32, u32)],
) -> io::Result<uapi::SendModfdCmdReq> {
    let c = send_cmd_req(base, sb_len, req, resp)?;
    if mods.len() > MAX_MODFD {
        return Err(einval("too many modfd buffers"));
    }
    let mut ifd_data = [IonFdInfo::default(); uapi::MAX_ION_FD];
    for (slot, &(fd, offset)) in ifd_data.iter_mut().zip(mods) {
        if fd <= 0 {
            return Err(einval("bad modfd fd"));
        }
        if offset as usize + 4 > req.len {
            return Err(einval("modfd offset outside the request"));
        }
        *slot = IonFdInfo {
            fd,
            cmd_buf_offset: offset,
        };
    }
    Ok(uapi::SendModfdCmdReq {
        cmd_req_buf: c.cmd_req_buf,
        cmd_req_len: c.cmd_req_len,
        resp_buf: c.resp_buf,
        resp_len: c.resp_len,
        ifd_data,
    })
}

impl<A: Allocator> Backend for Legacy<A> {
    type Session = LegacySession;

    fn version(&self) -> io::Result<u32> {
        version_of(&self.open()?)
    }

    fn open_app(&self, name: &str, shared_len: usize) -> io::Result<Option<LegacySession>> {
        let f = self.open_client()?;
        match Self::query(&f, name)? {
            Some(id) => self.session(f, id, shared_len).map(Some),
            None => Ok(None),
        }
    }

    fn load_app(&self, image: &AppImage, shared_len: usize) -> io::Result<LegacySession> {
        let f = self.open_client()?;
        if let Some(id) = Self::query(&f, &image.name)? {
            return self.session(f, id, shared_len);
        }
        let mut buf = self.alloc.alloc(image.data.len())?;
        buf.sync(true)?;
        buf.as_mut_slice()[..image.data.len()].copy_from_slice(&image.data);
        buf.sync(false)?;
        let mut req = load_req(image, buf.as_raw_fd())?;
        // SAFETY: `req` is a qseecom_load_img_req naming a live dma-buf.
        unsafe { ioctl(f.as_raw_fd(), uapi::QSEECOM_IOCTL_LOAD_APP_REQ, &mut req) }?;
        drop(buf);
        self.session(f, req.app_id, shared_len)
    }
}

/// One client fd bound to a loaded TA, with its shared buffer.
pub struct LegacySession {
    fd: File,
    app_id: u32,
    shared: DmaBuf,
}

impl Session for LegacySession {
    type Buf = DmaBuf;

    fn app_id(&self) -> u32 {
        self.app_id
    }

    fn shared(&mut self) -> &mut [u8] {
        self.shared.as_mut_slice()
    }

    fn send_cmd(&mut self, req: Region, resp: Region) -> io::Result<()> {
        let mut r = send_cmd_req(self.shared.as_ptr(), self.shared.len(), req, resp)?;
        // SAFETY: `r` points inside the registered shared buffer.
        unsafe {
            ioctl(
                self.fd.as_raw_fd(),
                uapi::QSEECOM_IOCTL_SEND_CMD_REQ,
                &mut r,
            )
        }
        .map(|_| ())
    }

    /// The extra buffers' CPU writes are flushed before the call
    /// (`DMA_BUF_SYNC_END`) and their caches invalidated after it
    /// (`DMA_BUF_SYNC_START`), so read them before the next write.
    fn send_modified_cmd(
        &mut self,
        req: Region,
        resp: Region,
        mods: &[ModFd<'_, DmaBuf>],
    ) -> io::Result<()> {
        let fds: Vec<(i32, u32)> = mods.iter().map(|m| (m.buf.as_raw_fd(), m.offset)).collect();
        let mut r = send_modfd_req(self.shared.as_ptr(), self.shared.len(), req, resp, &fds)?;
        for m in mods {
            m.buf.sync(false)?;
        }
        // SAFETY: `r` points inside the registered shared buffer and names
        // live dma-bufs.
        let res = unsafe {
            ioctl(
                self.fd.as_raw_fd(),
                uapi::QSEECOM_IOCTL_SEND_MODFD_CMD_REQ,
                &mut r,
            )
        };
        for m in mods {
            m.buf.sync(true)?;
        }
        res.map(|_| ())
    }

    /// Dropping a session without this closes its fd, which drops the
    /// reference too.
    fn unload(self) -> io::Result<()> {
        // SAFETY: UNLOAD_APP takes no argument.
        unsafe {
            ioctl(
                self.fd.as_raw_fd(),
                uapi::QSEECOM_IOCTL_UNLOAD_APP_REQ,
                std::ptr::null_mut::<u8>(),
            )
        }
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::ElfClass;

    #[test]
    fn modfd_request_for_fpc_command() {
        // fingerprint-fpc.md section A: 64-byte request at +0, 64-byte
        // response at +0x40, one buffer patched in at offset 4.
        let mut sb = vec![0u8; 4096];
        let base = sb.as_mut_ptr();
        let r = send_modfd_req(
            base,
            4096,
            Region::new(0, 0x40),
            Region::new(0x40, 0x40),
            &[(9, 4)],
        )
        .unwrap();
        assert_eq!(r.cmd_req_buf as usize, base as usize);
        assert_eq!(r.cmd_req_len, 0x40);
        assert_eq!(r.resp_buf as usize, base as usize + 0x40);
        assert_eq!(r.resp_len, 0x40);
        assert_eq!(
            r.ifd_data[0],
            IonFdInfo {
                fd: 9,
                cmd_buf_offset: 4
            }
        );
        assert!(r.ifd_data[1..].iter().all(|i| *i == IonFdInfo::default()));
    }

    #[test]
    fn rejects_what_the_kernel_rejects() {
        let mut sb = vec![0u8; 4096];
        let b = sb.as_mut_ptr();
        let ok = (Region::new(0, 0x40), Region::new(0x40, 0x40));
        assert!(send_cmd_req(b, 4096, Region::new(0, 0), ok.1).is_err());
        assert!(send_cmd_req(b, 4096, Region::new(4000, 0x100), ok.1).is_err());
        assert!(send_cmd_req(b, 4096, Region::new(0, 4000), Region::new(0x40, 0x100)).is_err());
        assert!(send_modfd_req(b, 4096, ok.0, ok.1, &[(9, 0x3d)]).is_err());
        assert!(send_modfd_req(b, 4096, ok.0, ok.1, &[(9, 0x3c)]).is_ok());
        assert!(send_modfd_req(b, 4096, ok.0, ok.1, &[(0, 4)]).is_err());
        assert!(send_modfd_req(b, 4096, ok.0, ok.1, &[(9, 4); 5]).is_err());
    }

    #[test]
    fn load_request() {
        let img = AppImage {
            name: "fpctzapp".into(),
            class: ElfClass::Elf32,
            mdt_len: 7260,
            data: vec![0; 9000],
        };
        let r = load_req(&img, 12).unwrap();
        assert_eq!(
            (r.mdt_len, r.img_len, r.ifd_data_fd, r.app_arch),
            (7260, 9000, 12, 1)
        );
        assert_eq!(&r.img_name[..9], b"fpctzapp\0");
    }
}
