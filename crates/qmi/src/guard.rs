// SPDX-License-Identifier: Apache-2.0

//! The emergency call guard: keeps test builds from calling an emergency
//! service.
//!
//! [`crate::Client`] runs every encoded request through [`check`] right
//! before its only `send_to`, so a dial can't reach the modem's Voice
//! service around it, whichever function built the message. The guard is a
//! compile-time choice and **on by default**. Only the cargo feature
//! `allow-real-emergency-calls` of this crate (in Soong: `features` of
//! `libqmi_rust`) switches it off. **Only the owner decides to do that**
//! (doha_android#295); nobody turns it on for a test, a debug build or to
//! get a test to pass.
//!
//! What passes to Voice ([`inspect`]), everything else being refused:
//! - the messages in [`ALLOWED`], an allow-list: those that can't start a
//!   call, and Dial Call. USSD, supplementary services, Manage Calls and
//!   anything not named there are refused until someone adds them here
//!   together with a check of what they carry;
//! - Dial Call with exactly one number TLV (0x01), at most a call type TLV
//!   (0x10) of 0 (voice) and no other TLV. An emergency call setup carries
//!   no called number, so with an emergency call type *any* number would
//!   reach the emergency centre;
//! - and only if the number passes [`check_number`].
//!
//! A message that can't be parsed is refused, and so is one from a client
//! that wasn't told which service it talks to and would be refused on
//! Voice (see [`crate::Client::for_service`]).
//!
//! Numbers are mostly compared as a whole: 0201234112 and 0112345678 are
//! ordinary numbers. Only a few codes are refused at the start of a longer
//! number too ([`NEVER_LEADING`]). What is stripped first is in
//! [`check_number`]. A wrong refusal only costs a test call, so doubtful
//! numbers are refused.
//!
//! Not covered: calls the modem starts by itself (SIM toolkit, eCall),
//! SMS, and other programs with their own way to the modem.
//!
//! Sources: 3GPP TS 22.101 section 10 (emergency numbers), TS 31.102
//! (EF_ECC: three BCD bytes, so at most 6 digits), TS 22.030 (CLIR
//! prefixes), AOSP `packages/services/Telephony/ecc/input/eccdata.txt`.

use crate::service::VOICE;
use crate::voice::{call_type, msg};
use crate::{Message, MessageType};
use std::fmt;

/// Whether this build has the guard.
pub const ACTIVE: bool = !cfg!(feature = "allow-real-emergency-calls");

/// Why a request was not sent. Never contains the number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocked {
    /// Not a QMI request, or a Dial Call without exactly one number.
    Unparseable,
    /// A Voice message that isn't in [`ALLOWED`].
    Message(u16),
    /// A Dial Call with a call type other than voice.
    CallType,
    /// A Dial Call with a TLV whose effect isn't known.
    UnknownTlv(u8),
    /// An emergency number, or one short enough to be one.
    EmergencyNumber,
    /// A number that can't be read as plain digits.
    UnreadableNumber,
}

impl fmt::Display for Blocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("emergency call guard, nothing sent: ")?;
        match self {
            Blocked::Unparseable => write!(f, "message can't be parsed"),
            Blocked::Message(id) => write!(f, "Voice message 0x{id:04x} is not allowed"),
            Blocked::CallType => write!(f, "dial with a call type other than voice"),
            Blocked::UnknownTlv(t) => write!(f, "dial with unknown TLV 0x{t:02x}"),
            Blocked::EmergencyNumber => write!(f, "emergency or short number"),
            Blocked::UnreadableNumber => write!(f, "number is not plain digits"),
        }
    }
}

/// The Voice requests that may be sent. Only Dial Call can start a call.
pub const ALLOWED: [u16; 8] = [
    msg::INDICATION_REGISTER,
    msg::DIAL_CALL,
    msg::END_CALL,
    msg::ANSWER_CALL,
    msg::BURST_DTMF,
    msg::START_CONT_DTMF,
    msg::STOP_CONT_DTMF,
    msg::GET_ALL_CALL_INFO,
];

/// The check before every send; `service` is `None` if the client doesn't
/// know it, which is treated as Voice.
pub(crate) fn check(service: Option<u32>, datagram: &[u8]) -> Result<(), Blocked> {
    if ACTIVE && matches!(service, None | Some(VOICE)) {
        inspect(datagram)
    } else {
        Ok(())
    }
}

/// Whether `datagram`, an encoded message to Voice, may be sent.
pub fn inspect(datagram: &[u8]) -> Result<(), Blocked> {
    let m = Message::parse(datagram).map_err(|_| Blocked::Unparseable)?;
    if m.msg_type() != MessageType::Request {
        return Err(Blocked::Unparseable);
    }
    if !ALLOWED.contains(&m.msg_id()) {
        return Err(Blocked::Message(m.msg_id()));
    }
    if m.msg_id() != msg::DIAL_CALL {
        return Ok(());
    }
    let mut number = None;
    for (t, v) in m.tlvs() {
        match t {
            0x01 if number.is_none() => number = Some(v),
            0x01 => return Err(Blocked::Unparseable),
            0x10 if v == [call_type::VOICE] => {}
            0x10 => return Err(Blocked::CallType),
            _ => return Err(Blocked::UnknownTlv(t)),
        }
    }
    check_number(number.ok_or(Blocked::Unparseable)?)
}

/// The longest number the SIM can name as an emergency number (EF_ECC).
const MAX_SIM_ECC: usize = 6;

/// Emergency numbers: TS 22.101 (112, 911, and without a SIM 000, 08, 110,
/// 118, 119, 999) and every number in AOSP's `eccdata.txt`, revision 2, of
/// any country. Those of up to [`MAX_SIM_ECC`] digits matter only behind a
/// prefix; on their own they are refused for being short.
#[rustfmt::skip]
const EMERGENCY: &[&str] = &[
    "08", "15", "16", "17", "18", "000", "001", "002", "003", "016", "017", "019", "021", "024",
    "028", "061", "062", "080", "085", "091", "092", "100", "101", "102", "103", "104", "105",
    "106", "107", "108", "110", "111", "112", "113", "114", "115", "116", "117", "118", "119",
    "120", "121", "122", "123", "124", "125", "127", "128", "129", "130", "131", "132", "133",
    "140", "143", "144", "145", "147", "150", "155", "170", "177", "180", "185", "190", "191",
    "192", "193", "194", "196", "197", "198", "199", "211", "311", "333", "511", "888", "901",
    "902", "903", "911", "912", "913", "917", "919", "922", "933", "988", "990", "991", "993",
    "995", "997", "998", "999", "1006", "1190", "1191", "1195", "1414", "1515", "1548", "1669",
    "1717", "9999", "10111", "020112", "116000", "116111", "116117", "127799", "202099",
    "202914", "211111", "221222", "222222", "442020", "3312210", "900018018", "0800117117",
    "6644912802",
];

/// Refused at the start of a longer national number too: an exchange that
/// reads a number digit by digit may stop at 112. Full national numbers
/// don't start with these (they do after a `+`: India is +91).
const NEVER_LEADING: &[&str] = &["112", "911", "999", "000", "110", "118", "119"];

/// Trunk and international prefixes that may stand before a number.
const PREFIXES: &[&str] = &["0", "00", "011", "0011", "009", "810"];

/// Carrier selection codes, `x` being any digit: North America, the
/// Netherlands, China, Japan and Korea.
const CARRIERS: &[&str] = &[
    "101xxxx", "16xx", "179xx", "125xx", "10xxx", "00xx", "00xxx",
];

/// Whether the number in a Dial Call is an ordinary one.
///
/// In this order:
/// 1. anything but printable ASCII is refused;
/// 2. visual separators (space `-` `.` `/` `(` `)`) are dropped, and all
///    from the first pause or wait (`,` `;` `p` `w` `t`) on, as that is DTMF
///    for after the call is set up;
/// 3. CLIR prefixes `*31#` and `#31#` are dropped, then one `+`;
/// 4. what is left must be digits. So any other `*` or `#` (`*67`, USSD, a
///    forwarding code) is refused;
/// 5. up to 6 digits, `+` and `00` not counted, is refused. That covers
///    every number the SIM can add (EF_ECC), without having to read it,
///    and 112 behind most country codes. It costs short service numbers
///    such as a voicemail code;
/// 6. a longer number is refused if it is an [`EMERGENCY`] number as a
///    whole, or is once a trunk or international prefix, a country code
///    after `+`, `00` or `011`, or a carrier code is taken off; and, without
///    `+`, if it starts with one of [`NEVER_LEADING`].
pub fn check_number(number: &[u8]) -> Result<(), Blocked> {
    if !number.iter().all(|b| (0x20..0x7f).contains(b)) {
        return Err(Blocked::UnreadableNumber);
    }
    let plain: String = number
        .iter()
        .map(|&b| b as char)
        .filter(|c| !" -./()".contains(*c))
        .take_while(|c| !",;pPwWtT".contains(*c))
        .collect();
    let mut s = plain.as_str();
    while let Some(rest) = s.strip_prefix("*31#").or_else(|| s.strip_prefix("#31#")) {
        s = rest;
    }
    let plus = s.starts_with('+');
    let digits = s.strip_prefix('+').unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Blocked::UnreadableNumber);
    }

    let mut bare = digits;
    while let Some(rest) = bare.strip_prefix("00") {
        bare = rest;
    }
    // 011 is also an area code (Turin, Johannesburg), so a country code is
    // looked for behind it only in what is too short for a full number.
    let after_011 = digits.strip_prefix("011").filter(|d| d.len() <= 6);
    let international = plus || bare.len() < digits.len();
    let emergency = bare.len() <= MAX_SIM_ECC
        || (!plus && NEVER_LEADING.iter().any(|e| digits.starts_with(e)))
        || listed_behind_prefix(digits)
        || listed_behind_prefix(bare)
        || CARRIERS
            .iter()
            .filter_map(|c| strip_pattern(digits, c))
            .any(listed_behind_prefix)
        || (international && listed_behind_country_code(bare))
        || after_011.is_some_and(listed_behind_country_code);
    if emergency {
        return Err(Blocked::EmergencyNumber);
    }
    Ok(())
}

/// Whether `d` is an emergency number, as it is or after one prefix.
fn listed_behind_prefix(d: &str) -> bool {
    EMERGENCY.contains(&d)
        || PREFIXES
            .iter()
            .filter_map(|p| d.strip_prefix(p))
            .any(|rest| EMERGENCY.contains(&rest))
}

/// Whether `d` without its first 1 to 3 digits is an emergency number.
fn listed_behind_country_code(d: &str) -> bool {
    (1..=3).filter_map(|n| d.get(n..)).any(listed_behind_prefix)
}

/// `d` without the leading `pattern`, in which `x` is any digit.
fn strip_pattern<'a>(d: &'a str, pattern: &str) -> Option<&'a str> {
    let head = d.get(..pattern.len())?;
    head.bytes()
        .zip(pattern.bytes())
        .all(|(c, p)| p == b'x' || p == c)
        .then(|| &d[pattern.len()..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::testutil::*;
    use crate::transport::mock::Mock;
    use crate::voice::{dial_request, Voice};
    use crate::{Client, Error, TlvWriter};

    const EMERGENCY_TYPE: u8 = call_type::EMERGENCY;

    #[rustfmt::skip]
    const REFUSED: &[&str] = &[
        "112", "911", "999", "000", "08", "110", "118", "119", "113", "115", "1", "",
        // Separators and CLIR.
        "1-1-2", "1 1 2", "(1)1.2", "*31#112", "#31#112", "#31#*31#112", "*31# +112", "#31#911",
        // International, country code, trunk, carrier codes.
        "+112", "00112", "0000112", "+31112", "0031112", "+310112", "+353112", "+353 0 112",
        "00353112", "0112", "011911", "01133112", "0011000", "1655112", "17951110",
        "1010288911", "10288911", "+31116111", "0116117", "001112", "00700119", "00766119",
        // DTMF and pauses behind it, or in front of it.
        "112,1", "112;1234567", "112p1234567", "112W1234567", "1,12345678", ",112", "p112",
        "*31#112,,0201234567",
        // SIM-defined (EF_ECC): never more than 6 digits.
        "1233", "144", "123456", "+123456",
        // The longer ones in AOSP's database.
        "3312210", "900018018", "0800117117", "6644912802",
        // An emergency number with more digits behind it.
        "1123456789", "9112345678", "#31#1120201234567", "11201234567",
        // Not plain digits: codes, other prefixes, odd characters.
        "*#06#", "*21*112#", "**21*0612345678#", "*67112", "*670201234567", "*31*112",
        "0201234567#", "112#", "+31+112", "++112", "+*31#112", "tel:112", "0201234567a",
        "\u{ff11}\u{ff11}\u{ff12}", "112\0", "\n112", "1\u{a0}12", "0201234567\0",
    ];

    #[rustfmt::skip]
    const ORDINARY: &[&str] = &[
        "0201234567", "+31201234567", "0031201234567", "0612345678", "+31612345678",
        "*31#0201234567", "#31#+31201234567", "020-123 45 67", "(020) 1234567",
        "0201234567,112", "0201234567;123",
        // An emergency number in it, but not as a whole.
        "+911123456789", "00911123456789", "0112345678", "0201234112", "0201230911", "+31612345112",
        "+31112345678", "0800112112", "08001234", "01189998819", "+12125550911", "12125550112",
        "0101234112",
    ];

    /// A modem that would accept any dial (call id 1).
    fn modem() -> Mock {
        answering(crate::ResponseResult::SUCCESS, vec![0x10, 1, 0, 1])
    }

    #[test]
    #[cfg(not(feature = "allow-real-emergency-calls"))]
    fn on_by_default() {
        const { assert!(ACTIVE) }
    }

    #[test]
    fn numbers() {
        for n in REFUSED {
            assert!(check_number(n.as_bytes()).is_err(), "{n:?} passed");
        }
        for n in ORDINARY {
            assert_eq!(check_number(n.as_bytes()), Ok(()), "{n:?}");
        }
        assert!(check_number(&[0xff, b'1', b'1', b'2']).is_err());
        // Every listed number, also dressed up.
        for e in EMERGENCY {
            for n in [
                e.to_string(),
                format!("+{e}"),
                format!("00{e}"),
                format!("+31{e}"),
                format!("00353{e}"),
                format!("0{e}"),
                format!("1655{e}"),
                format!("*31#{e}"),
                format!("#31#+31{e}"),
                format!("{e},,123"),
            ] {
                assert_eq!(
                    check_number(n.as_bytes()),
                    Err(Blocked::EmergencyNumber),
                    "{n}"
                );
            }
        }
        // Any number of up to 6 digits: whatever EF_ECC holds.
        for len in 1..=MAX_SIM_ECC {
            for d in 0..=9 {
                assert!(check_number(d.to_string().repeat(len).as_bytes()).is_err());
            }
        }
    }

    /// Full-length Dutch numbers pass, but for a handful.
    #[test]
    fn few_false_positives() {
        for area in [
            "020", "010", "0162", "06", "+3120", "+316", "003110", "+120255",
        ] {
            let len = if area.starts_with('+') || area.starts_with("00") {
                12
            } else {
                10
            };
            let free = (len - area.len()) as u32;
            let step = 7919; // a prime: spread over the range
            let (mut all, mut refused) = (0u32, 0u32);
            for i in (0..10u64.pow(free)).step_by(step) {
                let n = format!("{area}{i:0w$}", w = free as usize);
                all += 1;
                refused += u32::from(check_number(n.as_bytes()).is_err());
            }
            assert!(refused * 1000 <= all, "{area}: {refused} of {all}");
        }
    }

    #[test]
    fn refused_dials_never_reach_the_transport() {
        if !ACTIVE {
            return;
        }
        let mock = modem();
        let mut v = Voice::new(Client::new(&mock, SERVER));
        for n in REFUSED {
            assert!(matches!(v.dial(n, T), Err(Error::Blocked(_))), "{n:?}");
            // The same without `Voice::dial`, on the raw client.
            let p = dial_request(n, Some(0)).unwrap();
            let r = v.client().request(msg::DIAL_CALL, &p, T);
            assert!(matches!(r, Err(Error::Blocked(_))), "{n:?}");
        }
        // An emergency call type, whatever the number.
        for t in 1..=255 {
            let p = dial_request("0201234567", Some(t)).unwrap();
            let r = v.client().call(msg::DIAL_CALL, &p, T);
            assert!(matches!(r, Err(Error::Blocked(Blocked::CallType))), "{t}");
        }
        let p = dial_request("112", Some(EMERGENCY_TYPE)).unwrap();
        assert!(v
            .client()
            .call_and_wait(msg::DIAL_CALL, &p, 0x2e, T)
            .is_err());
        // `Voice::dial_as`, the emergency path's call (#295).
        for n in ["112", "0201234567"] {
            let r = v.dial_as(n, Some(EMERGENCY_TYPE), T);
            assert!(matches!(r, Err(Error::Blocked(Blocked::CallType))), "{n}");
        }
        assert!(mock.sent.borrow().is_empty());
    }

    #[test]
    fn odd_dials_and_other_messages_never_reach_the_transport() {
        if !ACTIVE {
            return;
        }
        let mock = modem();
        let mut v = Voice::new(Client::new(&mock, SERVER));
        let number = |w: &mut TlvWriter| {
            w.put_str(0x01, "0201234567");
        };
        let dial = |f: &dyn Fn(&mut TlvWriter)| {
            let mut w = TlvWriter::new();
            f(&mut w);
            w.finish().unwrap()
        };
        for p in [
            vec![],
            // Two numbers; an unknown TLV; a call type that isn't one byte,
            // or comes twice.
            dial(&|w| {
                number(w);
                w.put_str(0x01, "112");
            }),
            dial(&|w| {
                number(w);
                w.put(0x11, &1u8);
            }),
            dial(&|w| {
                number(w);
                w.put(0x10, &0u32);
            }),
            dial(&|w| {
                number(w);
                w.put(0x10, &0u8).put(0x10, &EMERGENCY_TYPE);
            }),
        ] {
            let r = v.client().request(msg::DIAL_CALL, &p, T);
            assert!(matches!(r, Err(Error::Blocked(_))), "{p:02x?}");
        }
        // Everything off the list: USSD (0x3a, 0x43), supplementary
        // services, Manage Calls (0x31), IP calls (0x4e) ...
        let p = dial_request("0201234567", None).unwrap();
        for id in (0..=u16::MAX).filter(|id| !ALLOWED.contains(id)) {
            let r = v.client().request(id, &p, T);
            assert!(matches!(r, Err(Error::Blocked(Blocked::Message(i))) if i == id));
        }
        assert!(mock.sent.borrow().is_empty());
    }

    /// Unwrapping or rewrapping a Voice client doesn't lose the guard, and
    /// a client that was never told its service has it too.
    #[test]
    fn raw_clients_are_guarded() {
        if !ACTIVE {
            return;
        }
        let mock = modem();
        let p = dial_request("112", None).unwrap();
        let mut unknown = Client::new(&mock, SERVER);
        assert!(unknown.request(msg::DIAL_CALL, &p, T).is_err());
        let c = Voice::new(Client::new(&mock, SERVER)).into_client();
        let mut c = crate::nas::Nas::new(c).into_client();
        assert!(c.request(msg::DIAL_CALL, &p, T).is_err());
        assert!(mock.sent.borrow().is_empty());
    }

    #[test]
    fn ordinary_dials_go_out_unchanged() {
        let mock = modem();
        let mut v = Voice::new(Client::new(&mock, SERVER));
        for (i, n) in ORDINARY.iter().enumerate() {
            assert_eq!(v.dial(n, T).unwrap(), 1, "{n}");
            let want = dial_request(n, None).unwrap();
            assert_eq!(sent_payload(&mock, i), (msg::DIAL_CALL, want));
        }
        let p = dial_request("0201234567", Some(0)).unwrap();
        v.client().call(msg::DIAL_CALL, &p, T).unwrap();
        assert_eq!(
            sent_payload(&mock, ORDINARY.len()),
            (
                msg::DIAL_CALL,
                b"\x01\x0a\x000201234567\x10\x01\x00\x00".to_vec()
            )
        );
        // The other Voice requests, and 0x20 of another service.
        v.answer(1, T).unwrap();
        v.end(1, T).unwrap();
        v.burst_dtmf(1, "112", T).unwrap();
        let mut uim = crate::uim::Uim::new(Client::new(&mock, SERVER));
        uim.client().call(0x20, &[0x01, 1, 0, 9], T).unwrap();
        assert_eq!(mock.sent.borrow().len(), ORDINARY.len() + 5);
    }

    #[test]
    fn malformed_datagrams_are_refused() {
        let ok = Message::new(
            MessageType::Request,
            1,
            msg::DIAL_CALL,
            dial_request("0201234567", None).unwrap(),
        )
        .unwrap()
        .encode();
        assert_eq!(inspect(&ok), Ok(()));
        for n in 0..ok.len() {
            assert!(inspect(&ok[..n]).is_err(), "{n} bytes");
        }
        let mut other = ok.clone();
        other[0] = 2; // a response
        assert_eq!(inspect(&other), Err(Blocked::Unparseable));
    }

    #[test]
    fn reason_names_no_number() {
        let e = Error::Blocked(check_number(b"112").unwrap_err()).to_string();
        assert!(e.contains("guard") && !e.contains("112"), "{e}");
    }

    /// Reads the source: fails when someone adds a way to send to the modem
    /// around [`crate::Client`], or switches the guard off in a build file.
    /// Only under cargo: Soong runs the test without the source tree.
    #[test]
    fn no_send_path_around_the_guard() {
        let Some(dir) = option_env!("CARGO_MANIFEST_DIR") else {
            return;
        };
        let root = std::path::Path::new(dir).join("../..");
        // What may stand where: file, text, how often outside tests.
        let known = [
            // The one guarded send, and the only real client.
            ("crates/qmi/src/client.rs", ".send_to(", 1),
            ("crates/qmi/src/client.rs", "Client::new(", 1),
            ("crates/qmi/src/client.rs", "pub fn for_service(", 1),
            (
                "crates/qmi/src/service.rs",
                "client.for_service($service)",
                1,
            ),
            ("crates/qmi/src/client.rs", "Socket::open(", 1),
            // Responses and indications, never requests.
            ("crates/qmi/src/server.rs", ".send_to(", 2),
            ("crates/qmi/src/server.rs", "Socket::open(", 1),
            // Forwarding in the trait's implementations.
            ("crates/qmi/src/transport.rs", ".send_to(", 1),
            ("crates/qmi/src/transport.rs", "Socket::send_to(", 1),
            // The socket itself: the system call, name service packets.
            ("crates/qrtr/src/socket.rs", "libc::sendto(", 1),
            ("crates/qrtr/src/socket.rs", "libc::socket(", 1),
            ("crates/qrtr/src/socket.rs", ".send_to(", 1),
            ("crates/qrtr/src/socket.rs", "Socket::open(", 2),
            // Netlink (routes and links).
            ("daemons/radio-hal/src/rmnet.rs", "libc::sendto(", 1),
            ("daemons/radio-hal/src/rmnet.rs", "libc::socket(", 1),
        ];
        let patterns = [
            ".send_to(",
            "::send_to(",
            "Client::new(",
            "Socket::open(",
            "sendto(",
            "sendmsg(",
            "sendmmsg(",
            "libc::send(",
            ".for_service(",
            " for_service(",
            "libc::socket(",
            "libc::connect(",
            "libc::syscall(",
            "\"/dev/",
        ];
        let mut files = Vec::new();
        for d in [
            "crates/qmi/src",
            "crates/qrtr/src",
            "crates/ril-core/src",
            "daemons/radio-hal/src",
        ] {
            rust_files(&root.join(d), &mut files);
        }
        assert!(files.len() > 30, "source not found under {root:?}");
        let mut found = Vec::new();
        for f in &files {
            let name = f.strip_prefix(&root).unwrap().to_str().unwrap().to_owned();
            if name.ends_with("/testutil.rs") {
                continue;
            }
            let text = std::fs::read_to_string(f).unwrap();
            // Up to the first test module, comments left out.
            let code = text.split("#[cfg(test)]\nmod ").next().unwrap();
            let code = code.split("#[cfg(test)]\npub(crate) mod ").next().unwrap();
            for line in code.lines().map(str::trim) {
                if line.starts_with("//") {
                    continue;
                }
                for p in patterns {
                    if line.contains(p) {
                        found.push((name.clone(), line.to_owned()));
                        break;
                    }
                }
            }
        }
        for (file, line) in &found {
            println!("{file}: {line}");
        }
        for (file, text, n) in known {
            let have = found.iter().filter(|(f, l)| f == file && l.contains(text));
            assert_eq!(have.count(), n, "{file}: {text}");
        }
        for (file, line) in &found {
            assert!(
                known.iter().any(|(f, t, _)| f == file && line.contains(t)),
                "{file} may send to the modem around the emergency call guard: {line}"
            );
        }

        // No build file switches the guard off; the feature is only declared.
        let mut build = vec![root.join("Cargo.toml"), root.join("Android.bp")];
        for top in ["crates", "daemons", "libs", "tools"] {
            for e in std::fs::read_dir(root.join(top)).unwrap() {
                let p = e.unwrap().path();
                build.extend([p.join("Cargo.toml"), p.join("Android.bp")]);
            }
        }
        for f in build.iter().filter(|f| f.exists()) {
            let text = std::fs::read_to_string(f).unwrap();
            for line in text.lines().map(str::trim) {
                let comment = line.starts_with("//") || line.starts_with('#');
                assert!(
                    comment
                        || !line.contains("allow-real-emergency-calls")
                        || line == "allow-real-emergency-calls = []",
                    "{f:?} switches the emergency call guard off: {line}"
                );
            }
        }
    }

    fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                rust_files(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
}
