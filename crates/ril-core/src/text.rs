// SPDX-License-Identifier: Apache-2.0

//! Text codings SIM files and network names use: the GSM 7-bit default
//! alphabet and its extension table (3GPP TS 23.038 section 6.2.1), packed
//! or one septet per byte, UCS-2, and the SIM alpha field coding that
//! mixes them (ETSI TS 102 221 annex A).

use qmi::nas::{name_encoding, EncodedName};

/// The GSM 7-bit default alphabet (TS 23.038 6.2.1). 0x1B is the escape
/// to the extension table, decoded by [`gsm7`].
const GSM7: [char; 128] = [
    '@', '£', '$', '¥', 'è', 'é', 'ù', 'ì', 'ò', 'Ç', '\n', 'Ø', 'ø', '\r', 'Å', 'å', //
    'Δ', '_', 'Φ', 'Γ', 'Λ', 'Ω', 'Π', 'Ψ', 'Σ', 'Θ', 'Ξ', '\u{1b}', 'Æ', 'æ', 'ß', 'É', //
    ' ', '!', '"', '#', '¤', '%', '&', '\'', '(', ')', '*', '+', ',', '-', '.', '/', //
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', ':', ';', '<', '=', '>', '?', //
    '¡', 'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M', 'N', 'O', //
    'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z', 'Ä', 'Ö', 'Ñ', 'Ü', '§', //
    '¿', 'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k', 'l', 'm', 'n', 'o', //
    'p', 'q', 'r', 's', 't', 'u', 'v', 'w', 'x', 'y', 'z', 'ä', 'ö', 'ñ', 'ü', 'à', //
];

const ESC: u8 = 0x1b;

/// The default alphabet extension table (TS 23.038 6.2.1.1). A code not
/// in it shows as its default alphabet character, as the spec asks.
fn gsm7_ext(c: u8) -> char {
    match c {
        0x0a => '\u{c}',
        0x14 => '^',
        0x28 => '{',
        0x29 => '}',
        0x2f => '\\',
        0x3c => '[',
        0x3d => '~',
        0x3e => ']',
        0x40 => '|',
        0x65 => '€',
        _ => GSM7[(c & 0x7f) as usize],
    }
}

/// Decodes septets (one per item, high bit ignored).
pub fn gsm7(septets: impl IntoIterator<Item = u8>) -> String {
    let mut s = String::new();
    let mut esc = false;
    for c in septets {
        let c = c & 0x7f;
        if esc {
            s.push(gsm7_ext(c));
            esc = false;
        } else if c == ESC {
            esc = true;
        } else {
            s.push(GSM7[c as usize]);
        }
    }
    s
}

/// Unpacks 7-bit characters packed into octets, low bits first (TS 23.038
/// 6.1.2.1). `spare_bits` is the number of unused bits at the end of the
/// last octet (TS 24.008 Network Name IE); the character count follows
/// from it.
///
/// QMI sends 0 when the spare bit count is unknown. A name of 7n
/// characters in 7n octets (7 spare bits) would then decode with one
/// character too many from the fill: '@' (zero bits) or CR (TS 23.038
/// 6.1.2.3.1's fill for exactly this case). Such a last septet is
/// dropped.
pub fn gsm7_packed(bytes: &[u8], spare_bits: u8) -> String {
    let bits = (bytes.len() * 8).saturating_sub(spare_bits as usize & 7);
    let mut n = bits / 7;
    let septet = |i: usize| {
        let bit = i * 7;
        let (byte, shift) = (bit / 8, bit % 8);
        let lo = bytes[byte] as u16 >> shift;
        let hi = bytes
            .get(byte + 1)
            .map_or(0, |&b| (b as u16) << (8 - shift));
        ((lo | hi) & 0x7f) as u8
    };
    if spare_bits == 0 && n > 0 && bits.is_multiple_of(7) && matches!(septet(n - 1), 0x00 | 0x0d) {
        n -= 1;
    }
    gsm7((0..n).map(septet))
}

/// UCS-2 code units, big- or little-endian; a trailing odd byte is
/// dropped, unpaired surrogates become U+FFFD.
pub fn ucs2(bytes: &[u8], big_endian: bool) -> String {
    let units = bytes.chunks_exact(2).map(|p| {
        if big_endian {
            u16::from_be_bytes([p[0], p[1]])
        } else {
            u16::from_le_bytes([p[0], p[1]])
        }
    });
    char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// A SIM alpha field (EF SPN's name, EF ADN's alpha identifier, ...),
/// coded per ETSI TS 102 221 annex A: GSM default alphabet one character
/// per byte, or UCS-2 in one of three forms (first byte 0x80, 0x81 or
/// 0x82). Unused bytes are 0xFF.
pub fn sim_alpha(b: &[u8]) -> String {
    match b.first() {
        // UCS-2 big-endian; 0xFFFF fills the rest.
        Some(0x80) => {
            let n = b[1..]
                .chunks_exact(2)
                .take_while(|p| p != &[0xff, 0xff])
                .count();
            ucs2(&b[1..1 + 2 * n], true)
        }
        // Length, base, then bytes: below 0x80 a GSM character, else an
        // offset from the base (bits 15..8 of the base are the second
        // byte's bits shifted by 7 for 0x81, a full 16-bit base for 0x82).
        Some(&tag @ (0x81 | 0x82)) => {
            let (base, start) = if tag == 0x81 {
                (b.get(2).map(|&x| (x as u32) << 7), 3)
            } else {
                (
                    b.get(2..4).map(|x| u16::from_be_bytes([x[0], x[1]]) as u32),
                    4,
                )
            };
            let (Some(&n), Some(base)) = (b.get(1), base) else {
                return String::new();
            };
            let chars = b.get(start..).unwrap_or(&[]);
            let mut s = String::new();
            let mut esc = false;
            for &c in chars.iter().take(n as usize) {
                if c & 0x80 != 0 {
                    esc = false;
                    s.push(char::from_u32(base + (c & 0x7f) as u32).unwrap_or('\u{fffd}'));
                } else if esc {
                    s.push(gsm7_ext(c));
                    esc = false;
                } else if c == ESC {
                    esc = true;
                } else {
                    s.push(GSM7[c as usize]);
                }
            }
            s
        }
        _ => gsm7(b.iter().copied().take_while(|&c| c != 0xff)),
    }
}

/// A network name from QMI NAS (PLMN short/long names, NITZ names): GSM
/// 7-bit is packed with spare bits, as in the TS 24.008 Network Name IE;
/// UCS-2 is little-endian (libqmi documents it so for the Operator Name
/// TLVs; assumed the same for Get PLMN Name, not checked on doha's modem
/// yet).
pub fn network_name(n: &EncodedName) -> String {
    let s = match n.encoding {
        name_encoding::GSM => gsm7_packed(&n.bytes, n.spare_bits),
        name_encoding::UNICODE => ucs2(&n.bytes, false),
        _ => String::from_utf8_lossy(&n.bytes).into_owned(),
    };
    printable(&s)
}

/// The operator name of NAS Get Serving System's Current PLMN TLV (0x12),
/// from the raw description bytes. That TLV is a bare string with no
/// encoding field, and the modem fills it with whatever it has. doha's
/// modem sends packed GSM 7-bit (doha_android#222: "Mobile" is
/// `cd b7 38 cd 2e 03`, shown as garbage). Decided per name, in order:
/// 1. UCS-2LE if every second byte is NUL (4+ bytes);
/// 2. else cut at the first NUL; if what is left is valid UTF-8 with no
///    control character, it is plain text and stays as is;
/// 3. else packed GSM 7-bit ([`gsm7_packed`], so no trailing '@' from the
///    spare bits), accepted only if fully printable;
/// 4. else no name: the PLMN's name from the modem, the SPN or the
///    numeric PLMN stands in.
///
/// The choice between 2 and 3 is a heuristic: packed text always has a
/// byte >= 0x80 or a control byte unless it is very short or lucky (e.g.
/// "A" packs to 0x41), and such a name is read as plain text. A packed
/// name of 7n characters in 7n octets is handled by gsm7_packed.
pub fn serving_name(description: &[u8]) -> String {
    let ucs2_le = description.len() >= 4
        && description.len().is_multiple_of(2)
        && description.chunks_exact(2).all(|p| p[1] == 0 && p[0] != 0);
    if ucs2_le {
        return printable(&ucs2(description, false));
    }
    let end = description
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(description.len());
    let b = &description[..end];
    if let Ok(t) = std::str::from_utf8(b) {
        let t = printable(t);
        if !t.is_empty() {
            return t;
        }
    }
    printable(&gsm7_packed(b, 0))
}

/// `s` cleaned ([`clean`]), or empty if it holds a control character
/// or U+FFFD: Android shows those
/// as garbage.
pub fn printable(s: &str) -> String {
    let s = clean(s);
    if s.chars()
        .any(|c| c.is_control() || c == char::REPLACEMENT_CHARACTER)
    {
        return String::new();
    }
    s
}

/// Drops NULs and surrounding white space.
pub(crate) fn clean(s: &str) -> String {
    s.trim_matches(|c: char| c == '\0' || c.is_whitespace())
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gsm_default_alphabet() {
        assert_eq!(gsm7(*b"Test 123"), "Test 123");
        assert_eq!(gsm7([0x00, 0x01, 0x10, 0x5d, 0x7f]), "@£ΔÑà");
        // Escapes: € and [, then an unknown extension code.
        assert_eq!(gsm7([0x1b, 0x65, 0x1b, 0x3c, 0x1b, 0x41]), "€[A");
    }

    #[test]
    fn packed_septets() {
        // "hello" packed (the TS 23.038 example form): E8 32 9B FD 06,
        // 5 chars in 35 bits, so 5 spare bits.
        assert_eq!(gsm7_packed(&[0xe8, 0x32, 0x9b, 0xfd, 0x06], 5), "hello");
        // 8 characters fill 7 octets exactly.
        let eight = [0xc1, 0x60, 0x30, 0x18, 0x0c, 0x06, 0x83];
        assert_eq!(gsm7_packed(&eight, 0), "AAAAAAAA");
        assert_eq!(gsm7_packed(&[], 0), "");
        assert_eq!(gsm7_packed(&[0x41], 1), "A");
        // 7 characters in 7 octets with the spare count unknown (0): no
        // '@' from the fill.
        let seven = [0xc1, 0x60, 0x30, 0x18, 0x0c, 0x06, 0x01];
        assert_eq!(gsm7_packed(&seven, 0), "AAAAAAA");
        assert_eq!(gsm7_packed(&seven, 7), "AAAAAAA");
        // With the CR fill instead.
        let seven_cr = [0xc1, 0x60, 0x30, 0x18, 0x0c, 0x06, 0x1b];
        assert_eq!(gsm7_packed(&seven_cr, 0), "AAAAAAA");
    }

    #[test]
    fn sim_alpha_forms() {
        let mut spn = b"KPN".to_vec();
        spn.resize(16, 0xff);
        assert_eq!(sim_alpha(&spn), "KPN");
        // 0x80: UCS-2 BE "Ab", then padding.
        assert_eq!(sim_alpha(&[0x80, 0, b'A', 0, b'b', 0xff, 0xff]), "Ab");
        // 0x81: 3 chars, base 0x0400 (0x08 << 7): "Д" (0x0414), "A", "я".
        assert_eq!(sim_alpha(&[0x81, 3, 0x08, 0x94, b'A', 0xcf, 0xff]), "ДAя");
        // 0x82: 2 chars, base 0x0410: "А" (0x0410), "1".
        assert_eq!(sim_alpha(&[0x82, 2, 0x04, 0x10, 0x80, b'1']), "А1");
        // Truncated forms don't panic.
        assert_eq!(sim_alpha(&[0x81]), "");
        assert_eq!(sim_alpha(&[0x82, 5, 0x04]), "");
        assert_eq!(sim_alpha(&[0x80, 0]), "");
        assert_eq!(sim_alpha(&[0xff; 4]), "");
    }

    #[test]
    fn network_names() {
        let n = |encoding, spare_bits, bytes: &[u8]| EncodedName {
            encoding,
            spare_bits,
            bytes: bytes.to_vec(),
        };
        assert_eq!(
            network_name(&n(name_encoding::GSM, 5, &[0xe8, 0x32, 0x9b, 0xfd, 0x06])),
            "hello"
        );
        assert_eq!(
            network_name(&n(name_encoding::UNICODE, 0, &[b'O', 0, b'K', 0])),
            "OK"
        );
        assert_eq!(network_name(&n(name_encoding::ASCII7, 0, b" Net\0")), "Net");
        // Bytes that aren't text in the stated coding: no name, no garbage.
        assert_eq!(
            network_name(&n(name_encoding::ASCII7, 0, &[b'K', 0xe8, 0x32])),
            ""
        );
        assert_eq!(
            network_name(&n(name_encoding::UNSPECIFIED, 0, &[0x01, b'A'])),
            ""
        );
    }

    #[test]
    fn serving_names() {
        let n = |b: &[u8]| serving_name(b);
        assert_eq!(n(b"KPN"), "KPN");
        assert_eq!(n(b"KPN\0\0"), "KPN");
        assert_eq!(n(b"Ab"), "Ab");
        // Stale bytes after the terminator.
        assert_eq!(n(b"KPN\0\x01\x7fxx"), "KPN");
        // Nothing at all.
        assert_eq!(n(b"\0\0\0"), "");
        // UCS-2LE.
        assert_eq!(n(b"K\0P\0N\0"), "KPN");
        // Packed GSM 7-bit, the format doha's modem sends.
        assert_eq!(n(&[0xcd, 0xb7, 0x38, 0xcd, 0x2e, 0x03]), "Mobile");
        assert_eq!(n(&[0x4b, 0xa8, 0x13]), "KPN");
        // 8 characters in 7 octets, and 7 in 7 (fill septet).
        assert_eq!(n(&[0xc1, 0x60, 0x30, 0x18, 0x0c, 0x06, 0x83]), "AAAAAAAA");
        assert_eq!(n(&[0xc1, 0x60, 0x30, 0x18, 0x0c, 0x06, 0x01]), "AAAAAAA");
    }
}
