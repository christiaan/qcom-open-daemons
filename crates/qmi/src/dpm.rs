// SPDX-License-Identifier: Apache-2.0

//! QMI DPM (Data Port Mapper, 0x2f): tells the modem which hardware pipes
//! connect it to the AP. Until the port is open, the modem refuses WDA Set
//! Data Format for that endpoint.
//!
//! Message and TLV ids from libqmi's `data/qmi-service-dpm.json`.

use crate::service::typed_client;
use crate::wds::Endpoint;
use crate::{Encode, Error, TlvWriter, Transport};
use std::time::Duration;

/// Message ids.
pub mod msg {
    pub const OPEN_PORT: u16 = 0x0020;
}

/// An element of Open Port's Hardware Data Ports TLV (0x11). The pipe
/// numbers are the modem's view: it receives on the pipe the AP sends on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HardwarePort {
    pub endpoint: Endpoint,
    /// The AP's transmit pipe.
    pub rx_pipe: u32,
    /// The AP's receive pipe.
    pub tx_pipe: u32,
}

impl Encode for HardwarePort {
    fn encode(&self, out: &mut Vec<u8>) {
        self.endpoint.encode(out);
        self.rx_pipe.encode(out);
        self.tx_pipe.encode(out);
    }
}

/// Open Port request with one hardware data port.
pub fn open_port_request(p: &HardwarePort) -> Vec<u8> {
    let mut v = vec![1u8]; // element count
    p.encode(&mut v);
    TlvWriter::new()
        .put(0x11, v.as_slice())
        .finish()
        .expect("small fixed-size TLV")
}

typed_client!(
    /// DPM client.
    Dpm,
    crate::service::DPM
);

impl<T: Transport> Dpm<T> {
    /// Opens the port. It stays open when this client goes away.
    pub fn open_port(&mut self, p: &HardwarePort, timeout: Duration) -> Result<(), Error> {
        self.client
            .call(msg::OPEN_PORT, &open_port_request(p), timeout)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::testutil::*;
    use crate::wds::endpoint_type;
    use crate::{error_code, Client, ResponseResult};

    const PORT: HardwarePort = HardwarePort {
        endpoint: Endpoint {
            ep_type: endpoint_type::EMBEDDED,
            iface: 1,
        },
        rx_pipe: 1,
        tx_pipe: 9,
    };

    #[test]
    fn open_port() {
        let want = vec![
            0x11, 17, 0, 1, // one element
            4, 0, 0, 0, 1, 0, 0, 0, // EMBEDDED, interface 1
            1, 0, 0, 0, 9, 0, 0, 0, // RX 1, TX 9
        ];
        let mock = service(vec![(msg::OPEN_PORT, vec![], vec![])]);
        let mut d = Dpm::new(Client::new(&mock, SERVER));
        d.open_port(&PORT, T).unwrap();
        assert_eq!(sent_payload(&mock, 0), (0x0020, want));
    }

    #[test]
    fn open_port_refused() {
        let mock = answering(
            ResponseResult {
                result: 1,
                error: error_code::NO_EFFECT,
            },
            vec![],
        );
        let mut d = Dpm::new(Client::new(&mock, SERVER));
        assert!(matches!(d.open_port(&PORT, T), Err(Error::Qmi(_))));
    }
}
