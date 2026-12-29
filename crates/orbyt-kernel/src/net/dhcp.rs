//! Minimal RFC 2131 DHCPv4 client for bare-metal LAN and VirtualBox Bridged networking.

use alloc::vec::Vec;

use crate::io;
use crate::net::e1000;
use crate::net::proto::{self, NetConfig};
use crate::timer;

const DHCP_CLIENT_PORT: u16 = 68;
const DHCP_SERVER_PORT: u16 = 67;
const MAGIC_COOKIE: [u8; 4] = [99, 130, 83, 99];

const DHCP_DISCOVER: u8 = 1;
const DHCP_OFFER: u8 = 2;
const DHCP_REQUEST: u8 = 3;
const DHCP_ACK: u8 = 5;
const DHCP_NAK: u8 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DhcpMessage {
    pub msg_type: u8,
    pub yiaddr: [u8; 4],
    pub siaddr: [u8; 4],
    pub mask: [u8; 4],
    pub gateway: [u8; 4],
    pub dns: [u8; 4],
    pub server_id: [u8; 4],
    pub lease_secs: u32,
}

fn build_bootp_base(mac: [u8; 6], xid: u32) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(320);
    pkt.resize(240, 0);
    pkt[0] = 1; // BOOTREQUEST
    pkt[1] = 1; // HTYPE: Ethernet
    pkt[2] = 6; // HLEN
    pkt[3] = 0; // HOPS
    pkt[4..8].copy_from_slice(&xid.to_be_bytes());
    // Elapsed secs = 0, flags = 0x8000 (BROADCAST bit for routers & Wi-Fi bridges)
    pkt[10..12].copy_from_slice(&0x8000u16.to_be_bytes());
    pkt[28..34].copy_from_slice(&mac);
    pkt[236..240].copy_from_slice(&MAGIC_COOKIE);
    pkt
}

fn finalize_dhcp_options(pkt: &mut Vec<u8>, mac: [u8; 6]) {
    // Option 61: Client identifier (hardware type 1 + MAC)
    pkt.push(61);
    pkt.push(7);
    pkt.push(1);
    pkt.extend_from_slice(&mac);

    // Option 12: Hostname
    const HOSTNAME: &[u8] = b"OrbytOS";
    pkt.push(12);
    pkt.push(HOSTNAME.len() as u8);
    pkt.extend_from_slice(HOSTNAME);

    // Option 55: Parameter Request List (Subnet Mask, Router, DNS, Lease Time)
    pkt.push(55);
    pkt.push(4);
    pkt.push(1);
    pkt.push(3);
    pkt.push(6);
    pkt.push(51);

    // Option 255: End
    pkt.push(255);

    if pkt.len() < 300 {
        pkt.resize(300, 0);
    }
}

pub fn build_discover(mac: [u8; 6], xid: u32) -> Vec<u8> {
    let mut pkt = build_bootp_base(mac, xid);
    // Option 53: DHCP Message Type = DISCOVER
    pkt.push(53);
    pkt.push(1);
    pkt.push(DHCP_DISCOVER);
    finalize_dhcp_options(&mut pkt, mac);
    pkt
}

pub fn build_request(
    mac: [u8; 6],
    xid: u32,
    offered_ip: [u8; 4],
    server_id: [u8; 4],
) -> Vec<u8> {
    let mut pkt = build_bootp_base(mac, xid);
    // Option 53: DHCP Message Type = REQUEST
    pkt.push(53);
    pkt.push(1);
    pkt.push(DHCP_REQUEST);

    // Option 50: Requested IP Address
    pkt.push(50);
    pkt.push(4);
    pkt.extend_from_slice(&offered_ip);

    // Option 54: Server Identifier (if known)
    if server_id != [0, 0, 0, 0] {
        pkt.push(54);
        pkt.push(4);
        pkt.extend_from_slice(&server_id);
    }

    finalize_dhcp_options(&mut pkt, mac);
    pkt
}

/// Parses a raw Ethernet frame carrying an IPv4/UDP DHCP server reply matching `expected_mac` and `expected_xid`.
pub fn parse_reply_eth_frame(
    frame: &[u8],
    expected_mac: [u8; 6],
    expected_xid: u32,
) -> Option<DhcpMessage> {
    if frame.len() < 14 + 20 + 8 + 240 {
        return None;
    }
    let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
    if ethertype != 0x0800 {
        return None;
    }

    let ip_slice = &frame[14..];
    if (ip_slice[0] >> 4) != 4 {
        return None;
    }
    let ihl = ((ip_slice[0] & 0x0F) as usize) * 4;
    if ihl < 20 || ihl > ip_slice.len() {
        return None;
    }
    let ip_total_len = u16::from_be_bytes([ip_slice[2], ip_slice[3]]) as usize;
    if ip_total_len < ihl + 8 || ip_total_len > ip_slice.len() {
        return None;
    }
    if ip_slice[9] != proto::IP_PROTO_UDP {
        return None;
    }
    let ip_src = [ip_slice[12], ip_slice[13], ip_slice[14], ip_slice[15]];

    let udp_slice = &ip_slice[ihl..ip_total_len];
    let sport = u16::from_be_bytes([udp_slice[0], udp_slice[1]]);
    let dport = u16::from_be_bytes([udp_slice[2], udp_slice[3]]);
    let ulen = u16::from_be_bytes([udp_slice[4], udp_slice[5]]) as usize;
    if sport != DHCP_SERVER_PORT || dport != DHCP_CLIENT_PORT || ulen < 8 || ulen > udp_slice.len() {
        return None;
    }

    let dhcp = &udp_slice[8..ulen];
    if dhcp.len() < 240 {
        return None;
    }
    if dhcp[0] != 2 || dhcp[1] != 1 || dhcp[2] != 6 {
        return None;
    }
    let xid = u32::from_be_bytes([dhcp[4], dhcp[5], dhcp[6], dhcp[7]]);
    if xid != expected_xid || &dhcp[28..34] != &expected_mac {
        return None;
    }
    if dhcp[236..240] != MAGIC_COOKIE {
        return None;
    }

    let yiaddr = [dhcp[16], dhcp[17], dhcp[18], dhcp[19]];
    let siaddr = [dhcp[20], dhcp[21], dhcp[22], dhcp[23]];

    let mut msg_type = 0u8;
    let mut mask = [0u8; 4];
    let mut gateway = [0u8; 4];
    let mut dns = [0u8; 4];
    let mut server_id = [0u8; 4];
    let mut lease_secs = 0u32;

    let opts = &dhcp[240..];
    let mut i = 0usize;
    while i < opts.len() {
        let code = opts[i];
        if code == 0 {
            i += 1;
            continue;
        }
        if code == 255 {
            break;
        }
        if i + 1 >= opts.len() {
            break;
        }
        let len = opts[i + 1] as usize;
        if i + 2 + len > opts.len() {
            break;
        }
        let val = &opts[i + 2..i + 2 + len];
        match code {
            53 if len >= 1 => msg_type = val[0],
            1 if len == 4 => mask.copy_from_slice(val),
            3 if len >= 4 => gateway.copy_from_slice(&val[0..4]),
            6 if len >= 4 => dns.copy_from_slice(&val[0..4]),
            51 if len == 4 => lease_secs = u32::from_be_bytes([val[0], val[1], val[2], val[3]]),
            54 if len == 4 => server_id.copy_from_slice(val),
            _ => {}
        }
        i += 2 + len;
    }

    if msg_type == 0 {
        return None;
    }
    if msg_type != DHCP_NAK && yiaddr == [0, 0, 0, 0] {
        return None;
    }
    if mask == [0, 0, 0, 0] {
        mask = [255, 255, 255, 0];
    }
    if server_id == [0, 0, 0, 0] {
        server_id = if siaddr != [0, 0, 0, 0] { siaddr } else { ip_src };
    }
    if gateway == [0, 0, 0, 0] {
        gateway = server_id;
    }
    if dns == [0, 0, 0, 0] {
        dns = if gateway != [0, 0, 0, 0] {
            gateway
        } else {
            [1, 1, 1, 1]
        };
    }
    if lease_secs == 0 {
        lease_secs = 3600;
    }

    Some(DhcpMessage {
        msg_type,
        yiaddr,
        siaddr,
        mask,
        gateway,
        dns,
        server_id,
        lease_secs,
    })
}

#[inline]
fn wait_tick() {
    if io::interrupts_enabled() {
        unsafe { io::hlt() };
    } else {
        core::hint::spin_loop();
    }
}

fn inspect_udp67_packet(frame: &[u8]) -> Option<(u32, [u8; 4], [u8; 6])> {
    if frame.len() < 14 + 20 + 8 + 34 || u16::from_be_bytes([frame[12], frame[13]]) != 0x0800 {
        return None;
    }
    let ip = &frame[14..];
    let ihl = ((ip[0] & 0x0F) as usize) * 4;
    if (ip[0] >> 4) != 4 || ihl < 20 || ip.len() < ihl + 8 || ip[9] != proto::IP_PROTO_UDP {
        return None;
    }
    let udp = &ip[ihl..];
    let sport = u16::from_be_bytes([udp[0], udp[1]]);
    let dport = u16::from_be_bytes([udp[2], udp[3]]);
    if sport != DHCP_SERVER_PORT || dport != DHCP_CLIENT_PORT || udp.len() < 8 + 34 {
        return None;
    }
    let dhcp = &udp[8..];
    let xid = u32::from_be_bytes([dhcp[4], dhcp[5], dhcp[6], dhcp[7]]);
    let yiaddr = [dhcp[16], dhcp[17], dhcp[18], dhcp[19]];
    let mut chaddr = [0u8; 6];
    chaddr.copy_from_slice(&dhcp[28..34]);
    Some((xid, yiaddr, chaddr))
}

/// Perform DHCP DISCOVER -> OFFER -> REQUEST -> ACK handshake over UDP 68->67.
pub fn acquire(timeout_ms: u64) -> Option<NetConfig> {
    #[cfg(target_arch = "wasm32")]
    return crate::web::net_available().then(crate::web::net_config);
    if !e1000::is_ready() || timeout_ms < 200 {
        return None;
    }

    let total_deadline = timer::uptime_ms() + timeout_ms;
    let link_wait = (timeout_ms / 2).min(2000);
    let settle_deadline = timer::uptime_ms() + link_wait;
    while !e1000::link_up() && timer::uptime_ms() < settle_deadline {
        wait_tick();
    }
    if !e1000::link_up() {
        crate::serial_println!("[NET] DHCP: enlace e1000 aún caído, aplazando");
        return None;
    }

    let mac = e1000::mac_addr();
    let mut rx_buf = [0u8; 2048];
    let mut rx_total: u32 = 0;
    let mut udp67_seen: u32 = 0;
    let mut mismatch_logs: u8 = 0;

    // Drain any buffered pre-existing packets
    while e1000::recv_frame(&mut rx_buf).is_some() {}

    for round in 0..3u32 {
        let now = timer::uptime_ms();
        if now >= total_deadline {
            break;
        }
        let mut xid = crate::random::u32() ^ round;
        if xid == 0 {
            xid = 0x4F52_4254 + round;
        }

        let discover = build_discover(mac, xid);
        if !proto::send_raw_udp_broadcast(
            [0, 0, 0, 0],
            [255, 255, 255, 255],
            DHCP_CLIENT_PORT,
            DHCP_SERVER_PORT,
            &discover,
        ) {
            return None;
        }

        let remaining = total_deadline.saturating_sub(timer::uptime_ms());
        let offer_wait = ((timeout_ms * 2) / 9).clamp(350, 950).min(remaining);
        let offer_deadline = timer::uptime_ms() + offer_wait;
        let mut offered: Option<DhcpMessage> = None;

        while timer::uptime_ms() < offer_deadline {
            while let Some(len) = e1000::recv_frame(&mut rx_buf) {
                rx_total = rx_total.saturating_add(1);
                let frame = &rx_buf[..len];
                if let Some(msg) = parse_reply_eth_frame(frame, mac, xid) {
                    udp67_seen = udp67_seen.saturating_add(1);
                    if msg.msg_type == DHCP_OFFER || msg.msg_type == DHCP_ACK {
                        offered = Some(msg);
                        break;
                    }
                } else if let Some((rx_xid, rx_yi, rx_ch)) = inspect_udp67_packet(frame) {
                    udp67_seen = udp67_seen.saturating_add(1);
                    if mismatch_logs < 2 {
                        mismatch_logs += 1;
                        crate::serial_println!(
                            "[NET] DHCP RX udp67 ignorado: xid={:#x}(esp={:#x}) yi={:?} mac_ok={}",
                            rx_xid,
                            xid,
                            rx_yi,
                            rx_ch == mac
                        );
                    }
                }
            }
            if offered.is_some() {
                break;
            }
            wait_tick();
        }

        let Some(offer) = offered else {
            continue;
        };

        let request = build_request(mac, xid, offer.yiaddr, offer.server_id);
        let mut restart_discover = false;

        for _req_try in 0..2 {
            let now_req = timer::uptime_ms();
            if now_req >= total_deadline {
                break;
            }
            if !proto::send_raw_udp_broadcast(
                [0, 0, 0, 0],
                [255, 255, 255, 255],
                DHCP_CLIENT_PORT,
                DHCP_SERVER_PORT,
                &request,
            ) {
                break;
            }

            let req_rem = total_deadline.saturating_sub(timer::uptime_ms());
            let ack_wait = (timeout_ms / 6).clamp(350, 750).min(req_rem);
            let ack_deadline = timer::uptime_ms() + ack_wait;

            while timer::uptime_ms() < ack_deadline {
                while let Some(len) = e1000::recv_frame(&mut rx_buf) {
                    rx_total = rx_total.saturating_add(1);
                    let frame = &rx_buf[..len];
                    if let Some(ack) = parse_reply_eth_frame(frame, mac, xid) {
                        udp67_seen = udp67_seen.saturating_add(1);
                        if ack.msg_type == DHCP_NAK {
                            restart_discover = true;
                            break;
                        }
                        if ack.msg_type == DHCP_ACK {
                            let cfg = NetConfig {
                                ip: ack.yiaddr,
                                mask: ack.mask,
                                gateway: ack.gateway,
                                dns: ack.dns,
                                dhcp_server: ack.server_id,
                                lease_secs: ack.lease_secs,
                                via_dhcp: true,
                            };
                            proto::set_config(cfg);
                            proto::send_gratuitous_arp();
                            if cfg.gateway != [0, 0, 0, 0] {
                                let _ = proto::arp_resolve(cfg.gateway);
                            }
                            return Some(cfg);
                        }
                    } else if let Some((rx_xid, rx_yi, rx_ch)) = inspect_udp67_packet(frame) {
                        udp67_seen = udp67_seen.saturating_add(1);
                        if mismatch_logs < 2 {
                            mismatch_logs += 1;
                            crate::serial_println!(
                                "[NET] DHCP ACK RX ignorado: xid={:#x}(esp={:#x}) yi={:?} mac_ok={}",
                                rx_xid,
                                xid,
                                rx_yi,
                                rx_ch == mac
                            );
                        }
                    }
                }
                if restart_discover {
                    break;
                }
                wait_tick();
            }
            if restart_discover {
                break;
            }
        }
    }

    crate::serial_println!(
        "[NET] DHCP: sin OFFER/ACK (link_up={}, rx_frames={}, udp67={})",
        e1000::link_up(),
        rx_total,
        udp67_seen
    );
    None
}
