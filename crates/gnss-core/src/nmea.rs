// SPDX-License-Identifier: Apache-2.0

//! LOC NMEA indications to `gnssNmeaCb` sentences.
//!
//! One indication can carry several sentences. The AIDL wants one
//! sentence per call, starting with `$` and ending with CR LF. Sentences
//! hold the position (GGA, RMC, GNS, GLL), so they stay [`Sensitive`].

use qmi::Sensitive;

/// The sentences in an NMEA indication's text, each ending in CR LF.
/// Pieces that don't start with `$` or whose `*hh` checksum is missing or
/// wrong are dropped (a truncated or corrupted sentence would show up in
/// apps as a bad fix).
pub fn sentences(text: &Sensitive<String>) -> Vec<Sensitive<String>> {
    text.expose()
        .split(['\r', '\n'])
        .map(|s| s.trim_end_matches('\0'))
        .filter(|s| valid(s))
        .map(|s| Sensitive::new(format!("{s}\r\n")))
        .collect()
}

/// `$`, a body and `*` with the body's XOR checksum as two hex digits.
fn valid(s: &str) -> bool {
    let Some(rest) = s.strip_prefix('$') else {
        return false;
    };
    let Some((body, sum)) = rest.rsplit_once('*') else {
        return false;
    };
    if body.is_empty()
        || !body.is_ascii()
        || sum.len() != 2
        || !sum.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return false;
    }
    let Ok(sum) = u8::from_str_radix(sum, 16) else {
        return false;
    };
    body.bytes().fold(0, |a, b| a ^ b) == sum
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `$` + body + `*` + checksum.
    fn sentence(body: &str) -> String {
        format!("${body}*{:02X}", body.bytes().fold(0u8, |a, b| a ^ b))
    }

    #[test]
    fn splits_and_checks() {
        // No position in these: a GSV with made-up satellites and an empty
        // GGA.
        let gsv = sentence("GPGSV,1,1,01,05,30,120,31");
        let gga = sentence("GPGGA,,,,,,0,,,,,,,,");
        let text = format!("{gsv}\r\n{gga}\r\n$GPXXX*00\r\nnoise\r\n\0\0");
        let out = sentences(&Sensitive::new(text));
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].expose(), &format!("{gsv}\r\n"));
        assert_eq!(out[1].expose(), &format!("{gga}\r\n"));
        assert_eq!(format!("{:?}", out[0]), "Sensitive(..)");

        // A single sentence without line end, lower-case checksum.
        let body = "GPGSA,A,1,,,,,,,,,,,,,,,";
        let s = format!("${body}*{:02x}", body.bytes().fold(0u8, |a, b| a ^ b));
        assert!(s.ends_with(|c: char| c.is_ascii_lowercase()));
        assert_eq!(sentences(&Sensitive::new(s)).len(), 1);
    }

    #[test]
    fn rejects() {
        for bad in [
            "",
            "$",
            "$*00",
            "GPGGA*56",
            "$GPGGA",
            "$GPGGA*5",
            "$GPGGA*ZZ",
            // XOR of "AD" is 5: a sign must not pass as a hex digit.
            "$AD*+5",
        ] {
            assert!(!valid(bad), "{bad}");
        }
    }
}
