// SPDX-License-Identifier: Apache-2.0

//! QMI service numbers and the typed per-service clients' common part.
//!
//! Numbers are libqmi's `QmiService` values; the ones libqmi doesn't name
//! (49, 69, 77) are from `qrtr-lookup`'s list on doha (doha_android
//! `docs/mainline/MODEM.md`).

pub const WDS: u32 = 0x01;
pub const DMS: u32 = 0x02;
pub const NAS: u32 = 0x03;
pub const QOS: u32 = 0x04;
pub const WMS: u32 = 0x05;
pub const VOICE: u32 = 0x09;
pub const UIM: u32 = 0x0b;
pub const LOC: u32 = 0x10;
pub const TIME: u32 = 0x16;
pub const WDA: u32 = 0x1a;
pub const COEX: u32 = 0x22;
pub const PDC: u32 = 0x24;
pub const DSD: u32 = 0x2a;
pub const DPM: u32 = 0x2f;
pub const IPA_CTRL: u32 = 0x31;
pub const WLFW: u32 = 0x45;
pub const IMS_PRIV: u32 = 0x4d;

/// A short name for a service number, for listings.
pub fn name(service: u32) -> Option<&'static str> {
    Some(match service {
        WDS => "WDS",
        DMS => "DMS",
        NAS => "NAS",
        QOS => "QOS",
        WMS => "WMS",
        VOICE => "Voice",
        UIM => "UIM",
        LOC => "LOC",
        TIME => "Time",
        WDA => "WDA",
        COEX => "Coexistence",
        PDC => "PDC",
        DSD => "DSD",
        DPM => "DPM",
        IPA_CTRL => "IPA control",
        WLFW => "WLFW",
        IMS_PRIV => "IMS QMI priv",
        _ => return None,
    })
}

/// Defines a typed client struct wrapping [`crate::Client`] for one
/// service, with `new`, `client`, `into_client` and (on Linux and Android)
/// `connect`.
macro_rules! typed_client {
    ($(#[$doc:meta])* $name:ident, $service:expr) => {
        $(#[$doc])*
        pub struct $name<T: $crate::Transport> {
            client: $crate::Client<T>,
        }

        impl<T: $crate::Transport> $name<T> {
            /// The QMI service number.
            pub const SERVICE: u32 = $service;

            /// Wraps a client already pointed at the service.
            pub fn new(client: $crate::Client<T>) -> Self {
                $name {
                    client: client.for_service($service),
                }
            }

            /// The underlying client, for indications and other messages.
            pub fn client(&mut self) -> &mut $crate::Client<T> {
                &mut self.client
            }

            pub fn into_client(self) -> $crate::Client<T> {
                self.client
            }
        }

        #[cfg(any(target_os = "linux", target_os = "android"))]
        impl $name<qrtr::Socket> {
            /// Finds the service (any instance) through the QRTR name
            /// service, see [`crate::Client::connect`].
            pub fn connect(timeout: std::time::Duration) -> Result<Self, $crate::Error> {
                $crate::Client::connect($service, 0, timeout).map(Self::new)
            }
        }
    };
}

pub(crate) use typed_client;

/// Test helpers: a mock service that answers every request with a canned
/// payload per message id.
#[cfg(test)]
pub(crate) mod testutil {
    use crate::message::Header;
    use crate::transport::mock::Mock;
    use crate::{Message, MessageType, ResponseResult, TlvWriter, RESULT_TLV};
    use qrtr::Addr;
    use std::collections::HashMap;
    use std::time::Duration;

    pub const SERVER: Addr = Addr::new(0, 0x4100);
    pub const T: Duration = Duration::from_millis(100);

    /// Indications `(msg id, TLVs)` sent after a response.
    pub type Indications = Vec<(u16, Vec<u8>)>;

    /// A mock answering request `id` with `replies[id]`: the response
    /// TLVs (result TLV added in front), then the indications.
    pub fn service(replies: Vec<(u16, Vec<u8>, Indications)>) -> Mock {
        let mock = Mock::default();
        let map: HashMap<u16, (Vec<u8>, Indications)> =
            replies.into_iter().map(|(id, p, i)| (id, (p, i))).collect();
        mock.respond_with(move |_, req| {
            let h = Header::decode(req).unwrap();
            let (payload, inds) = map.get(&h.msg_id).expect("unexpected request").clone();
            let mut out = vec![(SERVER, response(h.txn_id, h.msg_id, &payload))];
            for (id, p) in inds {
                out.push((SERVER, indication(id, &p)));
            }
            out
        });
        mock
    }

    /// A mock answering every request with `result` and `tlvs`, for
    /// failures that carry data (a wrong PIN's retries, a card's status
    /// words).
    pub fn answering(result: ResponseResult, tlvs: Vec<u8>) -> Mock {
        let mock = Mock::default();
        mock.respond_with(move |_, req| {
            let h = Header::decode(req).unwrap();
            vec![(SERVER, response_with(result, h.txn_id, h.msg_id, &tlvs))]
        });
        mock
    }

    /// A success response: result TLV, then `tlvs`.
    pub fn response(txn: u16, id: u16, tlvs: &[u8]) -> Vec<u8> {
        response_with(ResponseResult::SUCCESS, txn, id, tlvs)
    }

    pub fn response_with(result: ResponseResult, txn: u16, id: u16, tlvs: &[u8]) -> Vec<u8> {
        let mut p = TlvWriter::new().put(RESULT_TLV, &result).finish().unwrap();
        p.extend_from_slice(tlvs);
        Message::new(MessageType::Response, txn, id, p)
            .unwrap()
            .encode()
    }

    pub fn indication(id: u16, tlvs: &[u8]) -> Vec<u8> {
        Message::new(MessageType::Indication, 0, id, tlvs.to_vec())
            .unwrap()
            .encode()
    }

    /// Parses `tlvs` as a message of type `t`, for the parsers.
    pub fn parsed(t: MessageType, id: u16, tlvs: &[u8]) -> Message {
        Message::new(t, 1, id, tlvs.to_vec()).unwrap()
    }

    /// The payload of the `n`th request sent.
    pub fn sent_payload(mock: &Mock, n: usize) -> (u16, Vec<u8>) {
        let sent = mock.sent.borrow();
        let m = Message::parse(&sent[n].1).unwrap();
        (m.msg_id(), m.payload().to_vec())
    }
}
