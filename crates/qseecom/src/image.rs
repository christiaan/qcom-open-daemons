// SPDX-License-Identifier: Apache-2.0

//! Split TA images: `<name>.mdt` (ELF header and program headers) plus one
//! `<name>.bNN` file per program header, NN = 00 .. e_phnum-1.
//!
//! TrustZone takes them concatenated in one physically contiguous buffer,
//! `.mdt` first, with `mdt_len` = size of the `.mdt` and `img_len` = size
//! of the whole concatenation. That is what the 4.14 kernel's own loader
//! (`__qseecom_get_fw_data` in `drivers/misc/qseecom.c`) builds for
//! `cmnlib`, and what fingerprint-fpc.md section A describes for
//! `fpctzapp` (`.mdt` and `.b00`-`.b07` in one buffer).

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElfClass {
    Elf32,
    Elf64,
}

impl ElfClass {
    /// The `app_arch` value the kernel expects (`ELFCLASS32` / `ELFCLASS64`).
    pub fn app_arch(self) -> u32 {
        match self {
            ElfClass::Elf32 => crate::uapi::ELFCLASS32,
            ElfClass::Elf64 => crate::uapi::ELFCLASS64,
        }
    }
}

#[derive(Debug)]
pub enum ImageError {
    /// The `.mdt` isn't an ELF file of a known class.
    BadMdt(&'static str),
    /// A segment file or the total is too large for the 32-bit length fields.
    TooLarge,
    Io(String, io::Error),
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImageError::BadMdt(why) => write!(f, "bad .mdt: {why}"),
            ImageError::TooLarge => write!(f, "image too large"),
            ImageError::Io(path, e) => write!(f, "{path}: {e}"),
        }
    }
}

impl std::error::Error for ImageError {}

impl From<ImageError> for io::Error {
    fn from(e: ImageError) -> io::Error {
        match e {
            ImageError::Io(_, inner) => inner,
            other => io::Error::new(io::ErrorKind::InvalidData, other.to_string()),
        }
    }
}

/// A TA image ready to be copied into a load buffer.
#[derive(Clone, Debug)]
pub struct AppImage {
    /// TA name as TrustZone knows it (the file base name).
    pub name: String,
    pub class: ElfClass,
    /// Size of the `.mdt` part at the start of `data`.
    pub mdt_len: u32,
    /// `.mdt` followed by every `.bNN`.
    pub data: Vec<u8>,
}

const ELF_MAGIC: &[u8; 4] = b"\x7fELF";

/// Returns the ELF class and program header count of an `.mdt`.
pub fn parse_mdt(mdt: &[u8]) -> Result<(ElfClass, usize), ImageError> {
    if mdt.len() < 16 || &mdt[..4] != ELF_MAGIC {
        return Err(ImageError::BadMdt("no ELF magic"));
    }
    if mdt[5] != 1 {
        return Err(ImageError::BadMdt("not little-endian"));
    }
    // e_phnum is at 44 (ELF32) or 56 (ELF64).
    let (class, phnum_off) = match mdt[4] {
        1 => (ElfClass::Elf32, 44),
        2 => (ElfClass::Elf64, 56),
        _ => return Err(ImageError::BadMdt("unknown ELF class")),
    };
    if mdt.len() < phnum_off + 2 {
        return Err(ImageError::BadMdt("truncated ELF header"));
    }
    let phnum = u16::from_le_bytes([mdt[phnum_off], mdt[phnum_off + 1]]) as usize;
    if phnum == 0 {
        return Err(ImageError::BadMdt("no program headers"));
    }
    Ok((class, phnum))
}

impl AppImage {
    /// Builds an image from an `.mdt` and its segment files, in order.
    pub fn from_parts(name: &str, mdt: &[u8], segments: &[Vec<u8>]) -> Result<Self, ImageError> {
        let (class, phnum) = parse_mdt(mdt)?;
        if segments.len() != phnum {
            return Err(ImageError::BadMdt("segment count differs from e_phnum"));
        }
        let total = mdt.len() + segments.iter().map(Vec::len).sum::<usize>();
        if u32::try_from(total).is_err() {
            return Err(ImageError::TooLarge);
        }
        let mut data = Vec::with_capacity(total);
        data.extend_from_slice(mdt);
        for s in segments {
            data.extend_from_slice(s);
        }
        Ok(AppImage {
            name: name.to_owned(),
            class,
            mdt_len: mdt.len() as u32,
            data,
        })
    }

    /// Reads `<dir>/<name>.mdt` and `<dir>/<name>.b00` .. `.bNN`.
    pub fn from_dir(dir: &Path, name: &str) -> Result<Self, ImageError> {
        let read = |file: String| {
            let path = dir.join(&file);
            fs::read(&path).map_err(|e| ImageError::Io(path.display().to_string(), e))
        };
        let mdt = read(format!("{name}.mdt"))?;
        let (_, phnum) = parse_mdt(&mdt)?;
        let segments = (0..phnum)
            .map(|i| read(format!("{name}.b{i:02}")))
            .collect::<Result<Vec<_>, _>>()?;
        Self::from_parts(name, &mdt, &segments)
    }

    /// Size of the whole concatenation (the kernel's `img_len`).
    pub fn img_len(&self) -> u32 {
        self.data.len() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mdt32(phnum: u16) -> Vec<u8> {
        let mut m = vec![0u8; 52 + 32 * phnum as usize];
        m[..4].copy_from_slice(ELF_MAGIC);
        m[4] = 1; // ELFCLASS32
        m[5] = 1; // little-endian
        m[44..46].copy_from_slice(&phnum.to_le_bytes());
        m
    }

    #[test]
    fn concatenates_mdt_then_segments() {
        let mdt = mdt32(3);
        let segs = vec![vec![0xa0; 5], vec![], vec![0xb2; 7]];
        let img = AppImage::from_parts("fpctzapp", &mdt, &segs).unwrap();
        assert_eq!(img.class, ElfClass::Elf32);
        assert_eq!(img.class.app_arch(), 1);
        assert_eq!(img.mdt_len as usize, mdt.len());
        assert_eq!(img.img_len() as usize, mdt.len() + 12);
        assert_eq!(&img.data[..mdt.len()], &mdt[..]);
        assert_eq!(&img.data[mdt.len()..mdt.len() + 5], &[0xa0; 5]);
        assert_eq!(&img.data[mdt.len() + 5..], &[0xb2; 7]);
    }

    #[test]
    fn elf64_phnum() {
        let mut m = vec![0u8; 64];
        m[..4].copy_from_slice(ELF_MAGIC);
        m[4] = 2;
        m[5] = 1;
        m[56..58].copy_from_slice(&8u16.to_le_bytes());
        assert_eq!(parse_mdt(&m).unwrap(), (ElfClass::Elf64, 8));
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse_mdt(b"not an elf file at all").is_err());
        let mut m = mdt32(2);
        m[4] = 3;
        assert!(parse_mdt(&m).is_err());
        assert!(AppImage::from_parts("x", &mdt32(2), &[vec![1]]).is_err());
        assert!(parse_mdt(&mdt32(0)).is_err());
    }

    #[test]
    fn reads_split_files() {
        let dir = std::env::temp_dir().join(format!("qseecom-image-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("ta.mdt"), mdt32(2)).unwrap();
        fs::write(dir.join("ta.b00"), [1, 2]).unwrap();
        fs::write(dir.join("ta.b01"), [3]).unwrap();
        let img = AppImage::from_dir(&dir, "ta").unwrap();
        assert_eq!(&img.data[img.mdt_len as usize..], &[1, 2, 3]);
        fs::remove_file(dir.join("ta.b01")).unwrap();
        assert!(matches!(
            AppImage::from_dir(&dir, "ta"),
            Err(ImageError::Io(..))
        ));
        fs::remove_dir_all(&dir).unwrap();
    }
}
