// SPDX-License-Identifier: Apache-2.0

//! fpc-probe: loads the FPC fingerprint TA `fpctzapp` through QSEECom,
//! sends it the build-info command, prints the answer and unloads it.
//!
//! A test of the `qseecom` crate on a 4.14 kernel. Stop the closed HAL
//! first (`setprop ctl.stop vendor.fps_hal`): the probe refuses to run
//! while the TA is loaded, so it never shares the TA with the HAL.
//!
//! Usage: fpc-probe [image-dir [ta-name]]
//! (defaults: /vendor/firmware_mnt/image fpctzapp)

mod fpc;

#[cfg(any(target_os = "linux", target_os = "android"))]
fn main() {
    if let Err(e) = probe::run() {
        eprintln!("fpc-probe: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn main() {
    eprintln!("fpc-probe runs on Linux and Android only");
    std::process::exit(1);
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod probe {
    use std::error::Error;
    use std::path::PathBuf;

    use qseecom::{Allocator, AppImage, Backend, Legacy, ModFd, Region, Session};

    use crate::fpc;

    /// Shared-buffer size the HAL asks for; the kernel side rounds it up
    /// to a page (fingerprint-fpc.md section A).
    const SHARED_LEN: usize = 0x80;
    /// The build-info command goes in a fresh 4 KiB buffer.
    const CMD_BUF_LEN: usize = 0x1000;

    pub fn run() -> Result<(), Box<dyn Error>> {
        let mut args = std::env::args().skip(1);
        let dir = PathBuf::from(
            args.next()
                .unwrap_or_else(|| "/vendor/firmware_mnt/image".into()),
        );
        let name = args.next().unwrap_or_else(|| "fpctzapp".into());

        let qsee = Legacy::new()?;
        println!("qseos version: {:#x}", qsee.version()?);

        if let Some(s) = qsee.open_app(&name, SHARED_LEN)? {
            // Dropping `s` releases the reference we just took.
            return Err(format!(
                "{name} is already loaded (app id {}); stop the HAL first",
                s.app_id()
            )
            .into());
        }

        let image = AppImage::from_dir(&dir, &name)?;
        println!(
            "image: {name}, {:?}, mdt {} bytes, total {} bytes",
            image.class,
            image.mdt_len,
            image.img_len()
        );

        let mut s = qsee.load_app(&image, SHARED_LEN)?;
        println!("loaded: app id {}", s.app_id());

        let result = build_info(&qsee, &mut s);
        match s.unload() {
            Ok(()) => println!("unloaded"),
            Err(e) => eprintln!("unload failed: {e}"),
        }
        result
    }

    fn build_info(qsee: &Legacy, s: &mut qseecom::LegacySession) -> Result<(), Box<dyn Error>> {
        let mut cmd = qsee.allocator().alloc(CMD_BUF_LEN)?;
        cmd.sync(true)?;
        fpc::put_words(cmd.as_mut_slice(), &fpc::build_info_request());

        let shared = s.shared();
        shared[..2 * fpc::MSG_LEN].fill(0);
        shared[..fpc::MSG_LEN].copy_from_slice(&fpc::transport_request(cmd.len() as u32));

        s.send_modified_cmd(
            Region::new(0, fpc::MSG_LEN),
            Region::new(fpc::MSG_LEN, fpc::MSG_LEN),
            &[ModFd {
                buf: &cmd,
                offset: fpc::ADDR_OFFSET,
            }],
        )?;

        let resp = &s.shared()[fpc::MSG_LEN..2 * fpc::MSG_LEN];
        let resp_words: Vec<String> = (0..fpc::MSG_LEN / 4)
            .map(|i| format!("{:#x}", fpc::word(resp, i)))
            .collect();
        println!("response (64 bytes): {}", resp_words.join(" "));

        let b = fpc::decode_build_info(cmd.as_slice());
        println!(
            "build info: group {:#x} cmd {} features {:#x} log buffer {} max templates {} text length {:#x}",
            b.group, b.command, b.features, b.log_buffer_size, b.max_templates, b.text_len
        );
        match b.text {
            Some(t) => println!("build info text:\n{t}"),
            None => println!("build info text: length out of range"),
        }
        Ok(())
    }
}
