// SPDX-License-Identifier: Apache-2.0

//! SIM elementary files the radio HAL reads itself, and their decoding:
//! EF ICCID (ETSI TS 102 221 section 13.2), EF IMSI, EF AD and EF SPN
//! (3GPP TS 31.102 sections 4.2.2, 4.2.18 and 4.2.12 for a USIM; TS
//! 51.011 sections 10.3.2, 10.3.18 and 10.3.11 for a SIM, same layouts).
//!
//! Android reads most SIM files itself through `iccIoForApp` (see
//! [`crate::iccio`]); the HAL needs these for `getImsiForApp`, the card
//! status' ICCID and operator names.

use crate::text;
use qmi::uim::{app_type, FileId};
use qmi::Sensitive;

/// The master file.
pub const MF: u16 = 0x3f00;
/// The current USIM (or ISIM) application's ADF.
pub const ADF: u16 = 0x7fff;
/// DF GSM on a SIM.
pub const DF_GSM: u16 = 0x7f20;

pub const EF_ICCID: u16 = 0x2fe2;
pub const EF_IMSI: u16 = 0x6f07;
pub const EF_AD: u16 = 0x6fad;
pub const EF_SPN: u16 = 0x6f46;

/// EF ICCID: in the MF on every card.
pub fn ef_iccid() -> FileId {
    FileId::new(EF_ICCID, &[MF])
}

/// An EF of the subscriber application of type `app_type` (QMI
/// [`app_type`]): in the ADF for a USIM, in DF GSM for a SIM. `None` for
/// other applications (CSIM, RUIM, ISIM keep these elsewhere or not at
/// all).
pub fn app_file(app_type: u8, id: u16) -> Option<FileId> {
    match app_type {
        app_type::USIM => Some(FileId::new(id, &[MF, ADF])),
        app_type::SIM => Some(FileId::new(id, &[MF, DF_GSM])),
        _ => None,
    }
}

/// The IMSI digits from EF IMSI: a length byte, then BCD with the two
/// digits of each byte swapped; the first nibble is the parity/type
/// field, not a digit, and an even digit count ends in a 0xF filler.
/// `None` unless it decodes to 6 to 15 digits (ITU-T E.212).
pub fn imsi_from_ef(ef: &[u8]) -> Option<Sensitive<String>> {
    let (&len, rest) = ef.split_first()?;
    let bytes = rest.get(..len as usize)?;
    let mut nibbles = bytes.iter().flat_map(|b| [b & 0x0f, b >> 4]).skip(1);
    let mut s = String::with_capacity(15);
    for n in nibbles.by_ref() {
        match n {
            0..=9 => s.push(char::from(b'0' + n)),
            0xf => break,
            _ => return None,
        }
    }
    // Only fillers may follow the first one.
    if nibbles.any(|n| n != 0xf) || !(6..=15).contains(&s.len()) {
        return None;
    }
    Some(Sensitive::new(s))
}

/// The MNC length (2 or 3) from EF AD's fourth byte (low 4 bits); `None`
/// if the file is shorter or names another length.
pub fn mnc_length_from_ad(ef: &[u8]) -> Option<usize> {
    match ef.get(3)? & 0x0f {
        n @ (2 | 3) => Some(n as usize),
        _ => None,
    }
}

/// MCC and MNC from the IMSI and EF AD's MNC length (2 if unknown, the
/// commonest), e.g. `("204", "08")`. The home network, not the
/// subscriber: these aren't sensitive.
pub fn home_plmn(imsi: &Sensitive<String>, mnc_length: Option<usize>) -> Option<(String, String)> {
    let digits = imsi.expose();
    let mnc_len = mnc_length.unwrap_or(2);
    if digits.len() < 3 + mnc_len {
        return None;
    }
    Some((digits[..3].to_string(), digits[3..3 + mnc_len].to_string()))
}

/// EF SPN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spn {
    /// The display condition byte (bit 1: show the PLMN name on the home
    /// network too; bit 2: SPN not needed while roaming).
    pub display_condition: u8,
    pub name: String,
}

/// EF SPN: display condition, then the name in SIM alpha coding
/// ([`text::sim_alpha`]). `None` for an empty or unset name.
pub fn spn_from_ef(ef: &[u8]) -> Option<Spn> {
    let (&display_condition, name) = ef.split_first()?;
    let name = text::clean(&text::sim_alpha(name));
    (!name.is_empty()).then_some(Spn {
        display_condition,
        name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imsi() {
        // 001010123456789 (15 digits, odd): parity nibble 9 (odd, IMSI).
        let ef = [0x08, 0x09, 0x10, 0x10, 0x10, 0x32, 0x54, 0x76, 0x98];
        let imsi = imsi_from_ef(&ef).unwrap();
        assert_eq!(imsi.expose(), "001010123456789");
        assert_eq!(format!("{imsi:?}"), "Sensitive(..)");
        // 14 digits (even): parity nibble 1 and a filler at the end.
        let ef = [0x08, 0x01, 0x10, 0x10, 0x10, 0x32, 0x54, 0x76, 0xf8, 0xff];
        assert_eq!(imsi_from_ef(&ef).unwrap().expose(), "00101012345678");
        // Erased file, a digit after the filler, a bad nibble, too short.
        assert_eq!(imsi_from_ef(&[0xff; 9]), None);
        assert_eq!(
            imsi_from_ef(&[0x08, 0x09, 0x10, 0x10, 0x10, 0x32, 0xf4, 0x76, 0x98]),
            None
        );
        assert_eq!(imsi_from_ef(&[0x02, 0x09, 0xa0]), None);
        assert_eq!(imsi_from_ef(&[0x03, 0x09, 0x10, 0x10]), None);
        assert_eq!(imsi_from_ef(&[0x08, 0x09]), None);
        assert_eq!(imsi_from_ef(&[]), None);

        assert_eq!(
            home_plmn(&imsi_from_ef(&ef).unwrap(), Some(3)),
            Some(("001".into(), "010".into()))
        );
        let imsi = imsi_from_ef(&[0x08, 0x09, 0x10, 0x10, 0x10, 0x32, 0x54, 0x76, 0x98]).unwrap();
        assert_eq!(home_plmn(&imsi, None), Some(("001".into(), "01".into())));
    }

    #[test]
    fn ad_and_spn() {
        assert_eq!(mnc_length_from_ad(&[0x00, 0x00, 0x00, 0x02]), Some(2));
        assert_eq!(mnc_length_from_ad(&[0x80, 0x00, 0x00, 0xf3, 0x00]), Some(3));
        assert_eq!(mnc_length_from_ad(&[0x00, 0x00, 0x00]), None);
        assert_eq!(mnc_length_from_ad(&[0x00, 0x00, 0x00, 0x0f]), None);

        let mut ef = vec![0x01];
        ef.extend_from_slice(b"Test SPN");
        ef.resize(17, 0xff);
        assert_eq!(
            spn_from_ef(&ef),
            Some(Spn {
                display_condition: 1,
                name: "Test SPN".into()
            })
        );
        assert_eq!(spn_from_ef(&[0x00, 0xff, 0xff]), None);
        assert_eq!(spn_from_ef(&[]), None);
    }

    #[test]
    fn paths() {
        assert_eq!(ef_iccid(), FileId::new(0x2fe2, &[0x3f00]));
        assert_eq!(
            app_file(app_type::USIM, EF_IMSI),
            Some(FileId::new(0x6f07, &[0x3f00, 0x7fff]))
        );
        assert_eq!(
            app_file(app_type::SIM, EF_SPN),
            Some(FileId::new(0x6f46, &[0x3f00, 0x7f20]))
        );
        assert_eq!(app_file(app_type::ISIM, EF_IMSI), None);
    }
}
