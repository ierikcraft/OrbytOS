//! Simple Network Time Protocol (SNTP v4, RFC 4330) client over UDP port 123.

use alloc::vec;

use crate::net::proto;
use crate::{io, rtc, serial_println, timer};

/// Offset between NTP epoch (1900-01-01) and Unix epoch (1970-01-01), in seconds.
const NTP_TO_UNIX_EPOCH: u32 = 2_208_988_800;

/// Synchronizes the kernel clock against `server` (defaults to `pool.ntp.org` with
/// Cloudflare `162.159.200.1` fallback) and returns the synced Unix timestamp (UTC).
pub fn sync(server: &str, timeout_ms: u64) -> Result<i64, &'static str> {
    if !super::is_ready() {
        return Err("NTP: interfaz de red no inicializada");
    }

    let host = if server.trim().is_empty() { "pool.ntp.org" } else { server.trim() };
    let target_ip = match proto::dns_resolve(host) {
        Ok(ip) => ip,
        Err(_) if server.trim().is_empty() => [162, 159, 200, 1],
        Err(e) => return Err(e),
    };

    let _ = proto::arp_resolve(proto::next_hop_for(target_ip));

    let src_port: u16 = 49152 + ((timer::ticks() as u16) & 0x3FFF);
    let mut req = [0u8; 48];
    // LI=0, VN=4, Mode=3 (Client) -> 0x23
    req[0] = 0x23;

    let port = proto::UdpPort::open(src_port);
    if !proto::send_udp(target_ip, src_port, 123, &req) {
        return Err("NTP: no se pudo enviar paquete UDP");
    }

    let mut rx_buf = vec![0u8; 2048];
    let deadline = timer::uptime_ms() + timeout_ms.max(500);
    while timer::uptime_ms() < deadline {
        while let Some((src_ip, ip_proto, ihl, total_len)) = port.poll(&mut rx_buf) {
            if ip_proto != proto::IP_PROTO_UDP || src_ip != target_ip || total_len < ihl + 8 + 48 {
                continue;
            }
            let udp = &rx_buf[14 + ihl..14 + total_len];
            let sport = u16::from_be_bytes([udp[0], udp[1]]);
            let dport = u16::from_be_bytes([udp[2], udp[3]]);
            if sport != 123 || dport != src_port {
                continue;
            }
            let payload = &udp[8..];
            if payload.len() < 48 {
                continue;
            }
            let ntp_secs = u32::from_be_bytes([payload[40], payload[41], payload[42], payload[43]]);
            if ntp_secs < NTP_TO_UNIX_EPOCH {
                return Err("NTP: marca de tiempo inválida");
            }
            let unix_secs = (ntp_secs - NTP_TO_UNIX_EPOCH) as i64;
            let raw_unix = rtc::datetime_to_unix(rtc::read_raw_datetime());
            let delta = unix_secs - raw_unix;
            rtc::set_unix_offset(delta);
            let dt = rtc::read_datetime();
            serial_println!(
                "[OK] NTP sincronizado ({}) -> {:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
                proto::format_ip(target_ip),
                dt.year,
                dt.month,
                dt.day,
                dt.hour,
                dt.minute,
                dt.second
            );
            return Ok(unix_secs);
        }
        if io::interrupts_enabled() {
            unsafe { io::hlt() };
        } else {
            core::hint::spin_loop();
        }
    }

    Err("NTP: tiempo de espera agotado")
}
