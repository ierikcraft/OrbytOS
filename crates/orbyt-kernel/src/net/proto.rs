use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::io;
use crate::memory::SpinLock;
use crate::net::e1000;
use crate::timer;

pub const DEFAULT_GUEST_IP: [u8; 4] = [10, 0, 2, 15];
pub const DEFAULT_SUBNET_MASK: [u8; 4] = [255, 255, 255, 0];
pub const DEFAULT_GATEWAY_IP: [u8; 4] = [10, 0, 2, 2];
pub const DEFAULT_DNS_IP: [u8; 4] = [10, 0, 2, 3];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetConfig {
    pub ip: [u8; 4],
    pub mask: [u8; 4],
    pub gateway: [u8; 4],
    pub dns: [u8; 4],
    pub dhcp_server: [u8; 4],
    pub lease_secs: u32,
    pub via_dhcp: bool,
}

impl NetConfig {
    pub const fn default_nat() -> Self {
        Self {
            ip: DEFAULT_GUEST_IP,
            mask: DEFAULT_SUBNET_MASK,
            gateway: DEFAULT_GATEWAY_IP,
            dns: DEFAULT_DNS_IP,
            dhcp_server: [0, 0, 0, 0],
            lease_secs: 0,
            via_dhcp: false,
        }
    }
}

const ETHERTYPE_IPV4: u16 = 0x0800;
const ETHERTYPE_ARP: u16 = 0x0806;

pub const IP_PROTO_ICMP: u8 = 1;
pub const IP_PROTO_TCP: u8 = 6;
pub const IP_PROTO_UDP: u8 = 17;

static NET_CONFIG: SpinLock<NetConfig> = SpinLock::new(NetConfig::default_nat());
static ARP_CACHE: SpinLock<Vec<([u8; 4], [u8; 6])>> = SpinLock::new(Vec::new());
static DNS_CACHE: SpinLock<Vec<(String, [u8; 4])>> = SpinLock::new(Vec::new());
static IP_IDENT: SpinLock<u16> = SpinLock::new(1);

pub fn net_config() -> NetConfig {
    *NET_CONFIG.lock()
}

pub fn guest_ip() -> [u8; 4] {
    NET_CONFIG.lock().ip
}

pub fn subnet_mask() -> [u8; 4] {
    NET_CONFIG.lock().mask
}

pub fn gateway_ip() -> [u8; 4] {
    NET_CONFIG.lock().gateway
}

pub fn dns_ip() -> [u8; 4] {
    NET_CONFIG.lock().dns
}

pub fn dhcp_acquired() -> bool {
    NET_CONFIG.lock().via_dhcp
}

pub fn set_config(cfg: NetConfig) {
    *NET_CONFIG.lock() = cfg;
    ARP_CACHE.lock().clear();
    DNS_CACHE.lock().clear();
}

pub fn format_ip(ip: [u8; 4]) -> String {
    alloc::format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

pub fn format_mac(mac: [u8; 6]) -> String {
    alloc::format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

pub fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let s = s.trim();
    let mut parts = [0u8; 4];
    let mut count = 0usize;
    for tok in s.split('.') {
        if count >= 4 || tok.is_empty() {
            return None;
        }
        let val: u16 = tok.parse().ok()?;
        if val > 255 {
            return None;
        }
        parts[count] = val as u8;
        count += 1;
    }
    if count == 4 { Some(parts) } else { None }
}

pub fn internet_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i + 1 < data.len() {
        let word = u16::from_be_bytes([data[i], data[i + 1]]) as u32;
        sum = sum.wrapping_add(word);
        i += 2;
    }
    if i < data.len() {
        sum = sum.wrapping_add((data[i] as u32) << 8);
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF).wrapping_add(sum >> 16);
    }
    !(sum as u16)
}

pub fn pseudo_header_checksum(src: [u8; 4], dst: [u8; 4], proto: u8, payload: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    sum = sum.wrapping_add(u16::from_be_bytes([src[0], src[1]]) as u32);
    sum = sum.wrapping_add(u16::from_be_bytes([src[2], src[3]]) as u32);
    sum = sum.wrapping_add(u16::from_be_bytes([dst[0], dst[1]]) as u32);
    sum = sum.wrapping_add(u16::from_be_bytes([dst[2], dst[3]]) as u32);
    sum = sum.wrapping_add(proto as u32);
    sum = sum.wrapping_add(payload.len() as u32);

    let mut i = 0;
    while i + 1 < payload.len() {
        let word = u16::from_be_bytes([payload[i], payload[i + 1]]) as u32;
        sum = sum.wrapping_add(word);
        i += 2;
    }
    if i < payload.len() {
        sum = sum.wrapping_add((payload[i] as u32) << 8);
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF).wrapping_add(sum >> 16);
    }
    !(sum as u16)
}

fn cache_arp(ip: [u8; 4], mac: [u8; 6]) {
    if ip == [0, 0, 0, 0] || mac == [0; 6] || mac == [0xFF; 6] {
        return;
    }
    let mut cache = ARP_CACHE.lock();
    if let Some(entry) = cache.iter_mut().find(|(eip, _)| *eip == ip) {
        entry.1 = mac;
    } else {
        if cache.len() >= 32 {
            cache.remove(0);
        }
        cache.push((ip, mac));
    }
}

fn lookup_arp_cache(ip: [u8; 4]) -> Option<[u8; 6]> {
    ARP_CACHE.lock().iter().find(|(eip, _)| *eip == ip).map(|e| e.1)
}

pub fn arp_entries() -> Vec<([u8; 4], [u8; 6])> {
    ARP_CACHE.lock().clone()
}

pub fn send_eth_frame(dst_mac: [u8; 6], ethertype: u16, payload: &[u8]) -> bool {
    if payload.len() > 1500 {
        return false;
    }
    let src_mac = e1000::mac_addr();
    let frame_len = (14 + payload.len()).max(60);
    let mut frame = vec![0u8; frame_len];
    frame[0..6].copy_from_slice(&dst_mac);
    frame[6..12].copy_from_slice(&src_mac);
    frame[12..14].copy_from_slice(&ethertype.to_be_bytes());
    frame[14..14 + payload.len()].copy_from_slice(payload);
    e1000::send_frame(&frame)
}

fn send_arp_packet_raw(
    opcode: u16,
    sender_ip: [u8; 4],
    target_mac: [u8; 6],
    target_ip: [u8; 4],
    eth_dst: [u8; 6],
) -> bool {
    let src_mac = e1000::mac_addr();
    let mut pkt = [0u8; 28];
    pkt[0..2].copy_from_slice(&1u16.to_be_bytes()); // Ethernet
    pkt[2..4].copy_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
    pkt[4] = 6; // HLEN
    pkt[5] = 4; // PLEN
    pkt[6..8].copy_from_slice(&opcode.to_be_bytes());
    pkt[8..14].copy_from_slice(&src_mac);
    pkt[14..18].copy_from_slice(&sender_ip);
    pkt[18..24].copy_from_slice(&target_mac);
    pkt[24..28].copy_from_slice(&target_ip);
    send_eth_frame(eth_dst, ETHERTYPE_ARP, &pkt)
}

fn send_arp_packet(opcode: u16, target_mac: [u8; 6], target_ip: [u8; 4]) -> bool {
    let ip = guest_ip();
    let eth_dst = if opcode == 1 { [0xFF; 6] } else { target_mac };
    send_arp_packet_raw(opcode, ip, target_mac, target_ip, eth_dst)
}

/// Broadcast gratuitous ARP frames so routers and bridges immediately map our MAC/IP.
pub fn send_gratuitous_arp() {
    let ip = guest_ip();
    if ip == [0; 4] || !e1000::is_ready() {
        return;
    }
    let _ = send_arp_packet_raw(1, ip, [0; 6], ip, [0xFF; 6]);
    let _ = send_arp_packet_raw(2, ip, [0xFF; 6], ip, [0xFF; 6]);
}

fn same_subnet_mask(a: [u8; 4], b: [u8; 4], mask: [u8; 4]) -> bool {
    for i in 0..4 {
        if (a[i] & mask[i]) != (b[i] & mask[i]) {
            return false;
        }
    }
    true
}

pub fn next_hop_for(dst_ip: [u8; 4]) -> [u8; 4] {
    let cfg = net_config();
    if same_subnet_mask(dst_ip, cfg.ip, cfg.mask) {
        dst_ip
    } else {
        cfg.gateway
    }
}

/// Polls one RX frame, handles ARP & incoming ICMP Echo Requests transparently,
/// and returns `(src_eth, src_ip, ip_proto, ip_hdr_len, total_ip_len)` into `buf` for IPv4.
/// Specifically, when returning `Some((src_eth, src_ip, proto, ip_hdr_len, total_ip_len))`,
/// the IPv4 packet occupies `buf[14 .. 14 + total_ip_len]`.
pub fn poll_rx_ipv4_with_mac(buf: &mut [u8]) -> Option<([u8; 6], [u8; 4], u8, usize, usize)> {
    let len = e1000::recv_frame(buf)?;
    if len < 14 {
        return None;
    }
    let src_eth = [buf[6], buf[7], buf[8], buf[9], buf[10], buf[11]];
    let ethertype = u16::from_be_bytes([buf[12], buf[13]]);
    let cfg = net_config();

    if ethertype == ETHERTYPE_ARP {
        if len >= 14 + 28 {
            let arp = &buf[14..42];
            let htype = u16::from_be_bytes([arp[0], arp[1]]);
            let ptype = u16::from_be_bytes([arp[2], arp[3]]);
            let opcode = u16::from_be_bytes([arp[6], arp[7]]);
            if htype == 1 && ptype == ETHERTYPE_IPV4 {
                let mut sender_mac = [0u8; 6];
                sender_mac.copy_from_slice(&arp[8..14]);
                let sender_ip = [arp[14], arp[15], arp[16], arp[17]];
                let target_ip = [arp[24], arp[25], arp[26], arp[27]];
                cache_arp(sender_ip, sender_mac);
                if opcode == 1 && cfg.ip != [0; 4] && target_ip == cfg.ip {
                    let _ = send_arp_packet(2, sender_mac, sender_ip);
                }
            }
        }
        return None;
    }

    if ethertype != ETHERTYPE_IPV4 || len < 14 + 20 {
        return None;
    }

    let ip_slice = &buf[14..len];
    let version = ip_slice[0] >> 4;
    let ihl = ((ip_slice[0] & 0x0F) as usize) * 4;
    if version != 4 || ihl < 20 || ip_slice.len() < ihl {
        return None;
    }
    let total_len = u16::from_be_bytes([ip_slice[2], ip_slice[3]]) as usize;
    if total_len < ihl || total_len > ip_slice.len() {
        return None;
    }
    let proto = ip_slice[9];
    let src_ip = [ip_slice[12], ip_slice[13], ip_slice[14], ip_slice[15]];
    let dst_ip = [ip_slice[16], ip_slice[17], ip_slice[18], ip_slice[19]];

    let subnet_bcast = [
        cfg.ip[0] | !cfg.mask[0],
        cfg.ip[1] | !cfg.mask[1],
        cfg.ip[2] | !cfg.mask[2],
        cfg.ip[3] | !cfg.mask[3],
    ];
    if dst_ip != cfg.ip && dst_ip != [255, 255, 255, 255] && dst_ip != subnet_bcast {
        return None;
    }

    if same_subnet_mask(src_ip, cfg.ip, cfg.mask) {
        cache_arp(src_ip, src_eth);
    }

    // Auto-reply to ICMP Echo Requests addressed directly to us (non-blocking)
    if dst_ip == cfg.ip && proto == IP_PROTO_ICMP && total_len >= ihl + 8 {
        let icmp = &ip_slice[ihl..total_len];
        if icmp[0] == 8 && icmp[1] == 0 {
            let mut reply = icmp.to_vec();
            reply[0] = 0;
            reply[2] = 0;
            reply[3] = 0;
            let csum = internet_checksum(&reply);
            reply[2..4].copy_from_slice(&csum.to_be_bytes());
            let _ = send_ipv4_to_mac(src_eth, cfg.ip, src_ip, IP_PROTO_ICMP, &reply);
            return None;
        }
    }

    Some((src_eth, src_ip, proto, ihl, total_len))
}

pub fn poll_rx_ipv4(buf: &mut [u8]) -> Option<([u8; 4], u8, usize, usize)> {
    poll_rx_ipv4_with_mac(buf).map(|(_, src_ip, proto, ihl, total_len)| (src_ip, proto, ihl, total_len))
}

#[inline]
fn wait_tick() {
    if io::interrupts_enabled() {
        unsafe { io::hlt() };
    } else {
        core::hint::spin_loop();
    }
}

pub fn arp_resolve(ip: [u8; 4]) -> Option<[u8; 6]> {
    if !e1000::is_ready() || ip == [0, 0, 0, 0] {
        return None;
    }
    if let Some(mac) = lookup_arp_cache(ip) {
        return Some(mac);
    }

    let mut rx_buf = vec![0u8; 2048];
    for attempt in 0..3 {
        let _ = send_arp_packet(1, [0; 6], ip);
        let wait_until = timer::uptime_ms() + 180 + (attempt as u64) * 60;
        while timer::uptime_ms() < wait_until {
            while poll_rx_ipv4(&mut rx_buf).is_some() {}
            if let Some(mac) = lookup_arp_cache(ip) {
                return Some(mac);
            }
            wait_tick();
        }
    }
    None
}

/// Send an IPv4 packet directly to a known destination MAC without calling `arp_resolve`.
pub fn send_ipv4_to_mac(
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    proto: u8,
    payload: &[u8],
) -> bool {
    if payload.len() > 1480 {
        return false;
    }

    let ip_id = {
        let mut guard = IP_IDENT.lock();
        let val = *guard;
        *guard = val.wrapping_add(1);
        val
    };

    let total_len = (20 + payload.len()) as u16;
    let mut pkt = vec![0u8; total_len as usize];
    pkt[0] = 0x45; // IPv4, IHL=5
    pkt[1] = 0;
    pkt[2..4].copy_from_slice(&total_len.to_be_bytes());
    pkt[4..6].copy_from_slice(&ip_id.to_be_bytes());
    pkt[6..8].copy_from_slice(&0x4000u16.to_be_bytes()); // Don't fragment
    pkt[8] = 64; // TTL
    pkt[9] = proto;
    pkt[10] = 0;
    pkt[11] = 0;
    pkt[12..16].copy_from_slice(&src_ip);
    pkt[16..20].copy_from_slice(&dst_ip);

    let csum = internet_checksum(&pkt[0..20]);
    pkt[10..12].copy_from_slice(&csum.to_be_bytes());
    pkt[20..].copy_from_slice(payload);

    send_eth_frame(dst_mac, ETHERTYPE_IPV4, &pkt)
}

pub fn send_ipv4_packet(dst_ip: [u8; 4], proto: u8, payload: &[u8]) -> bool {
    let cfg = net_config();
    let subnet_bcast = [
        cfg.ip[0] | !cfg.mask[0],
        cfg.ip[1] | !cfg.mask[1],
        cfg.ip[2] | !cfg.mask[2],
        cfg.ip[3] | !cfg.mask[3],
    ];
    let dst_mac = if dst_ip == [255, 255, 255, 255] || dst_ip == subnet_bcast {
        [0xFF; 6]
    } else {
        let hop = next_hop_for(dst_ip);
        let Some(mac) = arp_resolve(hop) else {
            return false;
        };
        mac
    };
    send_ipv4_to_mac(dst_mac, cfg.ip, dst_ip, proto, payload)
}

/// Send an ICMP Echo Request and return round-trip time in milliseconds.
pub fn ping(target_ip: [u8; 4], seq: u16, timeout_ms: u64) -> Option<u64> {
    if !e1000::is_ready() {
        return None;
    }
    let id: u16 = 0x4F52; // "OR"
    let payload_data = b"OrbytOS-ICMP-Ping-Payload-2026!";
    let mut icmp = vec![0u8; 8 + payload_data.len()];
    icmp[0] = 8; // Echo Request
    icmp[1] = 0;
    icmp[4..6].copy_from_slice(&id.to_be_bytes());
    icmp[6..8].copy_from_slice(&seq.to_be_bytes());
    icmp[8..].copy_from_slice(payload_data);
    let csum = internet_checksum(&icmp);
    icmp[2..4].copy_from_slice(&csum.to_be_bytes());

    let hop = next_hop_for(target_ip);
    let _ = arp_resolve(hop)?;

    let t0 = timer::uptime_ms();
    if !send_ipv4_packet(target_ip, IP_PROTO_ICMP, &icmp) {
        return None;
    }

    let mut rx_buf = vec![0u8; 2048];
    let deadline = t0 + timeout_ms;
    while timer::uptime_ms() < deadline {
        while let Some((src_ip, proto, ihl, total_len)) = poll_rx_ipv4(&mut rx_buf) {
            if proto == IP_PROTO_ICMP && src_ip == target_ip && total_len >= ihl + 8 {
                let pkt = &rx_buf[14 + ihl..14 + total_len];
                let r_type = pkt[0];
                let r_id = u16::from_be_bytes([pkt[4], pkt[5]]);
                let r_seq = u16::from_be_bytes([pkt[6], pkt[7]]);
                if r_type == 0 && r_id == id && r_seq == seq {
                    let rtt = timer::uptime_ms().saturating_sub(t0);
                    return Some(rtt);
                }
            }
        }
        wait_tick();
    }
    None
}

fn build_udp_datagram(
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Option<Vec<u8>> {
    let udp_len = 8 + payload.len();
    if udp_len > 1480 {
        return None;
    }
    let mut udp = vec![0u8; udp_len];
    udp[0..2].copy_from_slice(&src_port.to_be_bytes());
    udp[2..4].copy_from_slice(&dst_port.to_be_bytes());
    udp[4..6].copy_from_slice(&(udp_len as u16).to_be_bytes());
    udp[6] = 0;
    udp[7] = 0;
    udp[8..].copy_from_slice(payload);

    let mut csum = pseudo_header_checksum(src_ip, dst_ip, IP_PROTO_UDP, &udp);
    if csum == 0 {
        csum = 0xFFFF;
    }
    udp[6..8].copy_from_slice(&csum.to_be_bytes());
    Some(udp)
}

pub fn send_udp(dst_ip: [u8; 4], src_port: u16, dst_port: u16, payload: &[u8]) -> bool {
    let src_ip = guest_ip();
    let Some(udp) = build_udp_datagram(src_ip, dst_ip, src_port, dst_port, payload) else {
        return false;
    };
    send_ipv4_packet(dst_ip, IP_PROTO_UDP, &udp)
}

/// Sends a UDP datagram directly to a known L2 MAC address without ARP resolution.
pub fn send_udp_to_mac(
    dst_mac: [u8; 6],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> bool {
    let src_ip = guest_ip();
    let Some(udp) = build_udp_datagram(src_ip, dst_ip, src_port, dst_port, payload) else {
        return false;
    };
    send_ipv4_to_mac(dst_mac, src_ip, dst_ip, IP_PROTO_UDP, &udp)
}

pub fn send_raw_udp_broadcast(
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> bool {
    let Some(udp) = build_udp_datagram(src_ip, dst_ip, src_port, dst_port, payload) else {
        return false;
    };
    send_ipv4_to_mac([0xFF; 6], src_ip, dst_ip, IP_PROTO_UDP, &udp)
}

fn skip_dns_name(msg: &[u8], mut offset: usize) -> Option<usize> {
    let mut guard = 0usize;
    while offset < msg.len() && guard < 128 {
        guard += 1;
        let len = msg[offset];
        if len == 0 {
            return Some(offset + 1);
        }
        if (len & 0xC0) == 0xC0 {
            if offset + 1 >= msg.len() {
                return None;
            }
            return Some(offset + 2);
        }
        offset = offset.checked_add(1 + (len as usize))?;
    }
    None
}

fn parse_dns_a_response(msg: &[u8], expected_id: u16) -> Option<[u8; 4]> {
    if msg.len() < 12 {
        return None;
    }
    let id = u16::from_be_bytes([msg[0], msg[1]]);
    if id != expected_id {
        return None;
    }
    let flags = u16::from_be_bytes([msg[2], msg[3]]);
    let rcode = flags & 0x000F;
    if (flags & 0x8000) == 0 || rcode != 0 {
        return None;
    }
    let qdcount = u16::from_be_bytes([msg[4], msg[5]]) as usize;
    let ancount = u16::from_be_bytes([msg[6], msg[7]]) as usize;

    let mut pos = 12usize;
    for _ in 0..qdcount {
        pos = skip_dns_name(msg, pos)?;
        if pos + 4 > msg.len() {
            return None;
        }
        pos += 4; // QTYPE + QCLASS
    }

    for _ in 0..ancount {
        pos = skip_dns_name(msg, pos)?;
        if pos + 10 > msg.len() {
            return None;
        }
        let rtype = u16::from_be_bytes([msg[pos], msg[pos + 1]]);
        let rclass = u16::from_be_bytes([msg[pos + 2], msg[pos + 3]]);
        let rdlength = u16::from_be_bytes([msg[pos + 8], msg[pos + 9]]) as usize;
        pos += 10;
        if pos + rdlength > msg.len() {
            return None;
        }
        if rtype == 1 && rclass == 1 && rdlength == 4 {
            return Some([msg[pos], msg[pos + 1], msg[pos + 2], msg[pos + 3]]);
        }
        pos += rdlength;
    }
    None
}

/// Resolve a hostname (or IPv4 literal) to an IPv4 address using the configured DNS server.
pub fn dns_resolve(domain: &str) -> Result<[u8; 4], &'static str> {
    let host = domain.trim().trim_end_matches('.');
    if host.is_empty() {
        return Err("DNS: dominio vacío");
    }
    if let Some(ip) = parse_ipv4(host) {
        return Ok(ip);
    }
    if host.eq_ignore_ascii_case("gateway") || host.eq_ignore_ascii_case("host") {
        return Ok(gateway_ip());
    }

    {
        let cache = DNS_CACHE.lock();
        if let Some((_, ip)) = cache.iter().find(|(d, _)| d.eq_ignore_ascii_case(host)) {
            return Ok(*ip);
        }
    }

    if !e1000::is_ready() {
        return Err("DNS: interfaz de red no inicializada");
    }

    let primary_dns = dns_ip();

    // Encode DNS query packet
    let tx_id: u16 = 0x4F00 ^ ((timer::ticks() as u16) & 0x00FF);
    let mut query = Vec::with_capacity(64);
    query.extend_from_slice(&tx_id.to_be_bytes());
    query.extend_from_slice(&0x0100u16.to_be_bytes()); // Recursion desired
    query.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    query.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT
    query.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
    query.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT

    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err("DNS: nombre inválido");
        }
        query.push(label.len() as u8);
        query.extend_from_slice(label.as_bytes());
    }
    query.push(0);
    query.extend_from_slice(&1u16.to_be_bytes()); // QTYPE = A
    query.extend_from_slice(&1u16.to_be_bytes()); // QCLASS = IN

    let src_port: u16 = 50000 + ((timer::ticks() as u16) & 0x0FFF);
    let mut rx_buf = vec![0u8; 2048];

    for attempt in 0..2 {
        let dns_target = if attempt == 1 && primary_dns != [1, 1, 1, 1] {
            [1, 1, 1, 1]
        } else {
            primary_dns
        };
        let _ = arp_resolve(next_hop_for(dns_target));
        if !send_udp(dns_target, src_port, 53, &query) {
            continue;
        }
        let deadline = timer::uptime_ms() + 1500;
        while timer::uptime_ms() < deadline {
            while let Some((_src_ip, proto, ihl, total_len)) = poll_rx_ipv4(&mut rx_buf) {
                if proto == IP_PROTO_UDP && total_len >= ihl + 8 {
                    let udp = &rx_buf[14 + ihl..14 + total_len];
                    let sport = u16::from_be_bytes([udp[0], udp[1]]);
                    let dport = u16::from_be_bytes([udp[2], udp[3]]);
                    let ulen = u16::from_be_bytes([udp[4], udp[5]]) as usize;
                    if sport == 53 && dport == src_port && ulen >= 8 && ulen <= udp.len() {
                        if let Some(ip) = parse_dns_a_response(&udp[8..ulen], tx_id) {
                            let mut cache = DNS_CACHE.lock();
                            if cache.len() >= 32 {
                                cache.remove(0);
                            }
                            cache.push((String::from(host), ip));
                            return Ok(ip);
                        }
                    }
                }
            }
            wait_tick();
        }
    }

    Err("DNS: sin respuesta (timeout)")
}
