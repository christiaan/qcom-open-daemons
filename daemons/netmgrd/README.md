# netmgrd-open

Open replacement for Qualcomm's `/vendor/bin/netmgrd`, the data-path
manager that tells the modem how the AP data pipe is set up and creates the
rmnet MAP-mux netdevs a data call runs on. Written only from the layer-2
document `doha-mainline/docs/clean-room/netmgrd.md` ("the doc" below) and
public specifications: libqmi's QMI definitions, the Linux UAPI headers
(`if_link.h`; msm-4.14's `msm_rmnet.h` and `rmnet_config.h`), mainline
`drivers/net/ipa` behaviour. See the repository README for the clean-room
rule.

The binary is `netmgrd-open`, so it never clashes with the blob.

Status: **milestone 1**, host-tested only. Not yet run on a phone.

## What it does (milestone 1)

Start-up, in this order (doc, "Start-up order" and sections A-E):

1. Waits for the modem netdev (`rmnet_ipa0`) and picks the kernel backend.
2. DPM: the unnamed message `0x0022`, then Open Port with the AP-modem
   IPA endpoints (switch `dpm_enabled`; whether mainline needs it is the
   doc's open question 3). On 4.14 the endpoints come from
   `RMNET_IOCTL_GET_EP_PAIR`, on mainline from the config (default 1 and 9,
   IPA v4.2's `AP_MODEM_TX`/`AP_MODEM_RX`).
3. Brings the modem netdev up (4.14: the `rmnet_ipa` private ioctl
   sequence of doc B.2, once instead of the blob's 120 times) and does the
   configured start-up writes.
4. Creates the rmnet links over rtnetlink (`RTM_NEWLINK`, kind `rmnet`,
   `IFLA_RMNET_MUX_ID`, 31 TX queues): `rmnet_data0..10` (mux 1..11) and
   `r_rmnet_data0..8` (mux 12..20). Links left by an earlier instance
   (`EEXIST`) are reused.
5. WDA Set Data Format (RAW_IP, QMAPv4 both ways, DL 10 datagrams / 8192
   bytes, plus the observed unnamed TLVs 0x19/0x1a), then Get Data Format.
6. 4.14: `SET_EGRESS_DATA_FORMAT` 0x1A. Both: `IFLA_RMNET_FLAGS` 0x0D on
   every link. 4.14: `IFLA_RMNET_UL_AGG_PARAMS` on `rmnet_data0` from the
   modem's answer (off when it allows only one UL datagram, as observed).
7. Per link: 4.14 `ADD_MUX_CHANNEL` (forward links), per-link writes, one
   netmgr event (ID 10, as observed), and for each forward link one WDS
   client per IP family: Bind Mux Data Port, Set IP Family, Indication
   Register, Bind Subscription (any), Set Event Report.
8. Listens on `/dev/socket/netmgr/netmgr_connect_socket` (0660, backlog 20).

Then it waits for WDS Packet Service Status indications and brings a
forward link up while a call on its mux ID is connected, down when not
(switch `link_updown_on_call`; inferred, the doc didn't observe a call).
If a QMI service goes away (modem restart) the daemon exits and init
restarts it.

### Kernel backends

| | mainline (`drivers/net/ipa`) | downstream 4.14 (`rmnet_ipa`) |
|---|---|---|
| modem netdev | `IFF_UP` only | `GET_EPID`, `SET_LLP_IP`, `SET_MRU` 8192, `OPEN`, `IFF_UP` |
| DPM endpoints | config (1, 9) | `GET_EP_PAIR` |
| egress format | (IPA driver does it) | `SET_EGRESS_DATA_FORMAT` |
| mux channels | (rmnet demuxes) | `ADD_MUX_CHANNEL` per forward link |
| UL aggregation | TODO: ethtool coalesce (skipped when off) | `IFLA_RMNET_UL_AGG_PARAMS` (attr 4) |

`backend = auto` probes `rmnet_ipa0` with
`RMNET_IOCTL_EXTENDED`/`GET_SUPPORTED_FEATURES`: success means 4.14;
`EOPNOTSUPP`, `ENOTTY` or `EINVAL` mean mainline, whose IPA netdev has no
private ioctls.

### Not implemented yet

Each is a TODO in the code that names the doc section or open question:

- the netmgr client protocol beyond what the doc specifies: call-time
  events (numeric IDs and attributes `0x1001`-`0x100a` unknown) and the
  command socket's ping/user commands. Clients that connect are accepted
  and what they send is logged as hex; nothing is answered (open
  question 1). So `qcrild`/`libdsi_netctrl` won't see calls come up
  through this daemon yet.
- the call-time sequence (open question 2): Get Current Settings, sysctls,
  tc, INetd, events.
- QOS clients per link and QoS flows (doc E; QOS `0x002A`/`0x002F` unnamed).
- reverse-link (iWLAN) clients: WDS Bind Mux TLV 0x12, WDS `0x008D`, DFS
  (doc E; open question 4).
- the global DSD/DFS/DMS messages (doc F), modem-proxy port reservation
  (doc G), iptables/tc (doc H), netd HAL registration (doc J),
  `NETLINK_ROUTE`/`NETLINK_XFRM` watching, WDA Set Capability (the modem
  rejects it anyway), `/dev/diag`.
- mainline UL aggregation through ethtool coalesce parameters.

## Configuration

`netmgrd-open [-c FILE]`, default `/vendor/etc/netmgrd-open.conf`. A
missing default file means built-in defaults; a file named with `-c` must
exist. The format is ours, not the vendor `netmgr_config.xml`:
`key = value` lines, `#` comments, numbers in decimal or `0x` hex, booleans
`1/0`, `true/false`, `yes/no`, `on/off`. Unknown keys are errors.

| Key | Default | Meaning |
|---|---|---|
| `backend` | `auto` | `auto`, `mainline` or `downstream` |
| `phys_dev` | `rmnet_ipa0` | modem netdev the links sit on |
| `phys_dev_timeout_s` | 60 | wait this long for it to appear |
| `fwd_links`, `fwd_prefix` | 11, `rmnet_data` | forward links, mux 1.. |
| `rev_links`, `rev_prefix` | 9, `r_rmnet_data` | reverse links, mux after the forward ones |
| `num_tx_queues` | 31 | `IFLA_NUM_TX_QUEUES` at creation |
| `ep_type`, `ep_iface` | 4, 1 | QMI endpoint info (EMBEDDED, 1) |
| `service_timeout_s` | 0 | wait per QMI service; 0 = forever |
| `request_timeout_s` | 5 | wait per QMI response |
| `dpm_enabled` | true | send DPM Open Port |
| `dpm_query` | true | send DPM `0x0022` first |
| `dpm_rx_ep`, `dpm_tx_ep` | unset | override the Open Port endpoints |
| `wda_enabled` | true | send WDA Set/Get Data Format |
| `link_layer` | 2 | RAW_IP |
| `ul_agg_protocol`, `dl_agg_protocol` | 8, 8 | QMAPv4 |
| `dl_max_datagrams`, `dl_max_size` | 10, 8192 | DL aggregation request |
| `ul_max_datagrams`, `ul_max_size` | 0, 0 | UL aggregation request |
| `wda_extra_tlvs` | true | add the unnamed TLVs 0x19 = 0, 0x1a = 1 |
| `mru` | 8192 | 4.14 `SET_MRU` |
| `egress_format` | 0x1a | 4.14 `SET_EGRESS_DATA_FORMAT` |
| `rmnet_flags` | 0x0d | `IFLA_RMNET_FLAGS` (bits 0-3 only mean the same on both kernels) |
| `ul_agg_time_ns` | 3000000 | 4.14 UL aggregation time |
| `ip_families` | `4,6` | WDS clients per forward link |
| `wds_ind_tlv_1f` | true | first Indication Register carries unnamed TLV 0x1f = 1 |
| `link_updown_on_call` | true | follow call state with `IFF_UP` |
| `event_group` | 0x40000000 | netmgr event multicast group mask |
| `startup_link_event` | 10 | event sent per link at start; `none` to skip |
| `socket_path` | `/dev/socket/netmgr/netmgr_connect_socket` | empty = don't listen |
| `write` | none | `PATH VALUE` written once at start; repeatable |
| `link_write` | none | per forward link, `{ifname}` in PATH replaced; repeatable |
| `rev_link_write` | none | per reverse link; repeatable |

`netmgrd-open.conf` here is doha's file: the defaults plus the writes the
doc observed.

## Building and testing

Host tests (see the repository README for the offline setup):

```
cargo test -p netmgrd-open
CARGO_PROFILE_DEV_PANIC=abort cargo check -p netmgrd-open --target aarch64-linux-android
```

The tests check the QMI requests against the doc's observed bytes, the
rtnetlink and ioctl encodings, backend selection, and the whole start-up
sequence for both backends against recording mocks.

Soong modules: `netmgrd-open` (the binary), `netmgrd-open.rc` (init
service, `disabled`), `netmgrd-open.conf`, `netmgrd-open_test` (host
tests). None is installed unless listed in `PRODUCT_PACKAGES`.

## Trying it on a 4.14 test build

1. On a doha-lineage test branch: add this repo at
   `vendor/open/qcom-daemons`, add `netmgrd-open netmgrd-open.rc
   netmgrd-open.conf` to `PRODUCT_PACKAGES`, and label the binary in vendor
   `file_contexts`:
   `/vendor/bin/netmgrd-open u:object_r:vendor_netmgrd_exec:s0`
   (the stock domain allows exactly what the daemon needs).
2. On the phone, as root:
   `setprop ctl.stop vendor.netmgrd; setprop ctl.start vendor.netmgrd_open`,
   then `logcat -s netmgrd-open`, `ip -d link show` (20 rmnet links on
   `rmnet_ipa0`, flags), `ls -l /dev/socket/netmgr/`.
3. Roll back with `setprop ctl.stop vendor.netmgrd_open; setprop ctl.start
   vendor.netmgrd`, or a reboot.

Expected limit: with the stock `qcrild`, mobile data won't come up, since
the client protocol isn't implemented. Mobile-data tests follow the SIM
rule of the doha project.
