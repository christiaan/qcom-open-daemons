// SPDX-License-Identifier: Apache-2.0

//! QMI WDA (Wireless Data Administrative service, 0x1a): the data format
//! of the AP-modem data pipe (link layer, aggregation), set once before
//! the first call.
//!
//! Message and TLV ids from libqmi's `data/qmi-service-wda.json`; enum
//! values from libqmi's `qmi-enums-wda.h`.

use crate::service::typed_client;
use crate::wds::Endpoint;
use crate::{DecodeError, Error, Message, TlvWriter, Transport};
use std::time::Duration;

/// Message ids.
pub mod msg {
    pub const SET_DATA_FORMAT: u16 = 0x0020;
}

/// `QmiWdaLinkLayerProtocol`.
pub mod link_layer {
    pub const IEEE_802_3: u32 = 0x01;
    pub const RAW_IP: u32 = 0x02;
}

/// `QmiWdaDataAggregationProtocol`.
pub mod aggregation {
    pub const DISABLED: u32 = 0x00;
    pub const QMAP: u32 = 0x05;
    pub const QMAPV4: u32 = 0x08;
    pub const QMAPV5: u32 = 0x09;
}

/// A Set Data Format request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataFormat {
    /// TLV 0x11, one of [`link_layer`].
    pub link_layer: u32,
    /// TLVs 0x12 (uplink) and 0x13 (downlink), one of [`aggregation`].
    pub ul_aggregation: u32,
    pub dl_aggregation: u32,
    /// TLVs 0x15 and 0x16, sent when not 0.
    pub dl_max_datagrams: u32,
    pub dl_max_size: u32,
    /// TLV 0x17.
    pub endpoint: Endpoint,
}

impl DataFormat {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = TlvWriter::new();
        w.put(0x11, &self.link_layer)
            .put(0x12, &self.ul_aggregation)
            .put(0x13, &self.dl_aggregation);
        if self.dl_max_datagrams != 0 {
            w.put(0x15, &self.dl_max_datagrams);
        }
        if self.dl_max_size != 0 {
            w.put(0x16, &self.dl_max_size);
        }
        w.put(0x17, &self.endpoint);
        w.finish().expect("small fixed-size TLVs")
    }
}

/// What the modem settled on (Set Data Format response); absent TLVs are
/// `None`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DataFormatResult {
    pub link_layer: Option<u32>,
    pub ul_aggregation: Option<u32>,
    pub dl_aggregation: Option<u32>,
    pub dl_max_datagrams: Option<u32>,
    pub dl_max_size: Option<u32>,
    pub ul_max_datagrams: Option<u32>,
    pub ul_max_size: Option<u32>,
}

impl DataFormatResult {
    pub fn parse(m: &Message) -> Result<Self, DecodeError> {
        Ok(DataFormatResult {
            link_layer: m.get(0x11)?,
            ul_aggregation: m.get(0x12)?,
            dl_aggregation: m.get(0x13)?,
            dl_max_datagrams: m.get(0x15)?,
            dl_max_size: m.get(0x16)?,
            ul_max_datagrams: m.get(0x17)?,
            ul_max_size: m.get(0x18)?,
        })
    }
}

typed_client!(
    /// WDA client.
    Wda,
    crate::service::WDA
);

impl<T: Transport> Wda<T> {
    pub fn set_data_format(
        &mut self,
        f: &DataFormat,
        timeout: Duration,
    ) -> Result<DataFormatResult, Error> {
        let m = self
            .client
            .call(msg::SET_DATA_FORMAT, &f.encode(), timeout)?;
        Ok(DataFormatResult::parse(&m)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::testutil::*;
    use crate::wds::endpoint_type;
    use crate::Client;

    #[test]
    fn set_data_format() {
        let f = DataFormat {
            link_layer: link_layer::RAW_IP,
            ul_aggregation: aggregation::QMAP,
            dl_aggregation: aggregation::QMAP,
            dl_max_datagrams: 0,
            dl_max_size: 0,
            endpoint: Endpoint {
                ep_type: endpoint_type::EMBEDDED,
                iface: 1,
            },
        };
        let want = [
            &[0x11, 4, 0, 2, 0, 0, 0][..],
            &[0x12, 4, 0, 5, 0, 0, 0],
            &[0x13, 4, 0, 5, 0, 0, 0],
            &[0x17, 8, 0, 4, 0, 0, 0, 1, 0, 0, 0],
        ]
        .concat();
        assert_eq!(f.encode(), want);
        let mock = service(vec![(
            msg::SET_DATA_FORMAT,
            vec![
                0x11, 4, 0, 2, 0, 0, 0, 0x13, 4, 0, 5, 0, 0, 0, 0x16, 4, 0, 0, 0x20, 0, 0,
            ],
            vec![],
        )]);
        let mut w = Wda::new(Client::new(&mock, SERVER));
        let r = w.set_data_format(&f, T).unwrap();
        assert_eq!(r.link_layer, Some(link_layer::RAW_IP));
        assert_eq!(r.dl_aggregation, Some(aggregation::QMAP));
        assert_eq!(r.dl_max_size, Some(8192));
        assert_eq!(r.ul_aggregation, None);
        assert_eq!(sent_payload(&mock, 0), (msg::SET_DATA_FORMAT, want));
    }

    /// The request the radio HAL sends: QMAPv4, 10 packets, 8192 bytes.
    #[test]
    fn qmapv4_request_bytes() {
        let f = DataFormat {
            link_layer: link_layer::RAW_IP,
            ul_aggregation: aggregation::QMAPV4,
            dl_aggregation: aggregation::QMAPV4,
            dl_max_datagrams: 10,
            dl_max_size: 8192,
            endpoint: Endpoint {
                ep_type: endpoint_type::EMBEDDED,
                iface: 1,
            },
        };
        let want = [
            &[0x11, 4, 0, 2, 0, 0, 0][..],
            &[0x12, 4, 0, 8, 0, 0, 0],
            &[0x13, 4, 0, 8, 0, 0, 0],
            &[0x15, 4, 0, 10, 0, 0, 0],
            &[0x16, 4, 0, 0, 0x20, 0, 0],
            &[0x17, 8, 0, 4, 0, 0, 0, 1, 0, 0, 0],
        ]
        .concat();
        assert_eq!(f.encode(), want);
    }
}
