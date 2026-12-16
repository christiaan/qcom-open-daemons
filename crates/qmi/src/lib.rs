// SPDX-License-Identifier: Apache-2.0

//! QMI messages over QRTR: header, TLVs, a client and a server.
//!
//! QMI (Qualcomm MSM Interface) services on the remote processors, and the
//! daemons that replace Qualcomm's closed ones, exchange messages over
//! QRTR datagrams. Each datagram is one message: a 7-byte header ([`Header`]:
//! request, response or indication; transaction id; message id; length)
//! followed by TLVs. Every response carries the result TLV 0x02
//! ([`ResponseResult`]).
//!
//! - Build payloads with [`TlvWriter`] and values implementing [`Encode`];
//!   read them with [`Message::get`], [`Message::decode_tlv`] and
//!   [`Reader`].
//! - [`Client`] sends requests to one service and matches responses by
//!   transaction id; indications go to a callback or a queue.
//! - [`Server`] receives requests and client departures and sends
//!   responses and indications.
//!
//! - Typed clients for the modem services a RIL and a GNSS HAL need:
//!   [`dms::Dms`] (revision, ids, operating mode), [`nas::Nas`] (serving
//!   system, signal, operator names, their indications), [`uim::Uim`]
//!   (card status, SIM file reads, PIN verify/unblock/change),
//!   [`wms::Wms`] (raw SMS send, read, event report, ack), [`voice::Voice`]
//!   (dial, answer, end, call list and its indication, DTMF),
//!   [`wds::Wds`], [`wda::Wda`] and [`dpm::Dpm`] (packet data calls, data
//!   format, opening the data port) and
//!   [`loc::Loc`] (GNSS session, NMEA, satellites, position). Each module also has the
//!   request encoders and response/indication parsers on their own, and
//!   [`service`] has the service numbers. Identifiers, PDUs, SIM file
//!   contents, cell ids and positions decode to [`Sensitive`], whose
//!   `Debug` hides the value; PINs and PUKs exist only as [`uim::Pin`],
//!   which prints nothing.
//!
//! [`guard`] keeps every client from starting an emergency call, unless the
//! crate is built with the feature `allow-real-emergency-calls`.
//!
//! Both are blocking with timeouts and generic over a [`Transport`], which
//! [`qrtr::Socket`] implements on Linux and Android. The socket's fd can be
//! polled, so an async wrapper can be added later without changing this
//! crate.
//!
//! Sources: the kernel's `include/linux/soc/qcom/qmi.h` (header layout,
//! `qmi_response_type_v01`, common error codes), `drivers/soc/qcom/qmi_encdec.c`
//! (value encoding) and `qmi_interface.c` (transactions, lookups, service
//! registration), Linaro's `qrtr` `lib/qmi.c`, and libqmi for protocol
//! facts (the service modules' message and TLV layouts are from its
//! `data/qmi-service-*.json`). No code was copied from any of them.
//!
//! ```
//! use qmi::{Message, MessageType, ResponseResult, TlvWriter, RESULT_TLV};
//!
//! let mut w = TlvWriter::new();
//! w.put(RESULT_TLV, &ResponseResult::SUCCESS).put_str(0x10, "ok");
//! let msg = Message::new(MessageType::Response, 1, 0x20, w.finish().unwrap()).unwrap();
//! let back = Message::parse(&msg.encode()).unwrap();
//! back.check_result().unwrap();
//! assert_eq!(back.get_str(0x10).unwrap().as_deref(), Some("ok"));
//! ```

mod client;
mod error;
pub mod guard;
mod message;
mod sensitive;
mod server;
pub mod service;
pub mod tlv;
mod transport;

pub mod dms;
pub mod dpm;
pub mod loc;
pub mod nas;
pub mod uim;
pub mod voice;
pub mod wda;
pub mod wds;
pub mod wms;

pub use client::{Client, IndicationHandler};
pub use error::{DecodeError, EncodeError, Error};
pub use message::{
    error_code, result_code, Header, Message, MessageType, ResponseResult, HEADER_LEN,
    MAX_MESSAGE_LEN, RESULT_TLV,
};
pub use sensitive::{wipe, Sensitive};
pub use server::{Event, Server};
pub use tlv::{Decode, Encode, LenPrefix, Reader, TlvWriter};
pub use transport::Transport;

/// End-to-end tests over real QRTR sockets; they run where the kernel has
/// `AF_QIPCRTR` and skip themselves elsewhere.
#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
mod qrtr_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn client_server_over_qrtr() {
        let t = Duration::from_secs(2);
        let service = 0x7200_0000 | (std::process::id() & 0xffff);
        let instance = qrtr::service_instance(1, 0);
        let mut server = match Server::publish(service, instance) {
            Ok(s) => s,
            Err(Error::Io(e)) if e.raw_os_error() == Some(libc::EAFNOSUPPORT) => {
                eprintln!("AF_QIPCRTR not available on this host, skipping");
                return;
            }
            Err(e) => panic!("publish: {e}"),
        };
        let handle = std::thread::spawn(move || loop {
            match server.next_event(Some(t)).unwrap().expect("request") {
                Event::Request { from, msg } => {
                    let x: u32 = msg.require(0x01).unwrap();
                    server
                        .indicate(
                            from,
                            0x30,
                            &TlvWriter::new().put(0x01, &(x + 1)).finish().unwrap(),
                        )
                        .unwrap();
                    let mut w = TlvWriter::new();
                    w.put(RESULT_TLV, &ResponseResult::SUCCESS)
                        .put(0x10, &(x * 2));
                    server
                        .respond(from, msg.header(), &w.finish().unwrap())
                        .unwrap();
                    return;
                }
                // DEL_CLIENT for sockets other tests closed.
                _ => continue,
            }
        });

        let mut client = Client::connect(service, instance, t).unwrap();
        let resp = client
            .request(
                0x20,
                &TlvWriter::new().put(0x01, &21u32).finish().unwrap(),
                t,
            )
            .unwrap();
        resp.check_result().unwrap();
        assert_eq!(resp.get::<u32>(0x10), Ok(Some(42)));
        let ind = client
            .next_indication(Some(t))
            .unwrap()
            .expect("indication");
        assert_eq!((ind.msg_id(), ind.get::<u32>(0x01)), (0x30, Ok(Some(22))));
        handle.join().unwrap();

        // The server socket is closed now; the name service tells the
        // client's lookup with DEL_SERVER.
        assert!(matches!(
            client.next_indication(Some(t)),
            Err(Error::ServiceGone)
        ));
    }
}
