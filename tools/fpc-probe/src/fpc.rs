// SPDX-License-Identifier: Apache-2.0

//! The parts of the HAL ↔ `fpctzapp` protocol this probe needs, from
//! `doha-mainline/docs/clean-room/fingerprint-fpc.md` sections A and C.
//!
//! Transport: a 64-byte request in the shared buffer whose word 0 is the
//! command buffer's length and word 1 its physical address (patched in by
//! the kernel: modfd offset 4); a 64-byte response right after it. The TA
//! command itself is in the separate command buffer, as little-endian
//! 32-bit words: group, command, then command-specific fields.

/// Size of the request and of the response in the shared buffer.
pub const MSG_LEN: usize = 0x40;
/// Offset in the request where the kernel writes the command buffer's
/// physical address.
pub const ADDR_OFFSET: u32 = 4;

/// "get build info": group 0x0C, command 1.
pub const GROUP_BUILD_INFO: u32 = 0x0C;
pub const CMD_BUILD_INFO: u32 = 1;
/// Space the HAL offers for the build-info text (word 5).
pub const BUILD_INFO_TEXT_SPACE: u32 = 0x400;
/// The build-info text follows the six header words (seen on doha: a
/// JSON object of component versions, `text_len` bytes).
pub const BUILD_INFO_TEXT_OFFSET: usize = 6 * 4;

pub fn put_words(buf: &mut [u8], words: &[u32]) {
    for (chunk, w) in buf.chunks_exact_mut(4).zip(words) {
        chunk.copy_from_slice(&w.to_le_bytes());
    }
}

pub fn word(buf: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(buf[i * 4..i * 4 + 4].try_into().unwrap())
}

/// The 64-byte modfd request for a command buffer of `cmd_len` bytes.
pub fn transport_request(cmd_len: u32) -> [u8; MSG_LEN] {
    let mut r = [0u8; MSG_LEN];
    put_words(&mut r, &[cmd_len, 0]);
    r
}

/// The build-info command words.
pub fn build_info_request() -> [u32; 6] {
    [
        GROUP_BUILD_INFO,
        CMD_BUILD_INFO,
        0,
        0,
        0,
        BUILD_INFO_TEXT_SPACE,
    ]
}

#[derive(Debug, PartialEq, Eq)]
pub struct BuildInfo {
    pub group: u32,
    pub command: u32,
    pub features: u32,
    pub log_buffer_size: u32,
    pub max_templates: u32,
    pub text_len: u32,
    /// The text, cut at the first NUL; `None` if `text_len` doesn't fit.
    pub text: Option<String>,
}

/// Decodes the command buffer after the TA answered.
pub fn decode_build_info(cmd: &[u8]) -> BuildInfo {
    let text_len = word(cmd, 5);
    let end = BUILD_INFO_TEXT_OFFSET.checked_add(text_len as usize);
    let text = match end {
        Some(end) if text_len <= BUILD_INFO_TEXT_SPACE && end <= cmd.len() => {
            let raw = &cmd[BUILD_INFO_TEXT_OFFSET..end];
            let raw = raw.split(|&b| b == 0).next().unwrap_or(raw);
            Some(String::from_utf8_lossy(raw).into_owned())
        }
        _ => None,
    };
    BuildInfo {
        group: word(cmd, 0),
        command: word(cmd, 1),
        features: word(cmd, 2),
        log_buffer_size: word(cmd, 3),
        max_templates: word(cmd, 4),
        text_len,
        text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_encoding() {
        // fingerprint-fpc.md section C, row 1: `0x0C, 1, 0, 0, 0, 0x400`.
        let mut cmd = [0u8; 24];
        put_words(&mut cmd, &build_info_request());
        assert_eq!(
            cmd,
            [0x0c, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0]
        );
        // Section A: word 0 = 0x1000 for a 4 KiB buffer, word 1 = 0.
        let t = transport_request(0x1000);
        assert_eq!(&t[..8], &[0, 0x10, 0, 0, 0, 0, 0, 0]);
        assert!(t[8..].iter().all(|&b| b == 0));
    }

    #[test]
    fn answer_decoding() {
        // Section C, row 1 answer: `0x0C, 1, 6, 0, 5, 0x288`, then text.
        let mut cmd = vec![0u8; 4096];
        put_words(&mut cmd, &[0x0c, 1, 6, 0, 5, 0x288]);
        cmd[24..29].copy_from_slice(b"hello");
        let b = decode_build_info(&cmd);
        assert_eq!(
            (
                b.group,
                b.command,
                b.features,
                b.log_buffer_size,
                b.max_templates,
                b.text_len
            ),
            (0x0c, 1, 6, 0, 5, 0x288)
        );
        assert_eq!(b.text.as_deref(), Some("hello"));
        put_words(&mut cmd[20..], &[0x1_0000]);
        assert_eq!(decode_build_info(&cmd).text, None);
    }
}
