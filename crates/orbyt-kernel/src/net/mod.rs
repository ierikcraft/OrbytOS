pub mod aes_gcm;
pub mod bignum;
mod cards;
pub mod cookies;
pub mod dhcp;
pub mod ecc;
pub mod e1000;
pub mod http;
pub mod http_server;
pub mod ntp;
pub mod phone_udp;
pub mod rtl8169;
pub mod proto;
pub mod sha512;
pub mod tcp;
pub mod tls;
pub mod wifi;
pub mod x509;

pub mod other;
pub use dhcp::acquire as dhcp_acquire;
pub use http::{
    HttpResponse, http_get,
    http_get_with_headers, http_request, http_request_ex, parse_url, url_encode,
};
pub use proto::{
    DEFAULT_DNS_IP, DEFAULT_GATEWAY_IP, DEFAULT_GUEST_IP, DEFAULT_SUBNET_MASK, NetConfig,
    arp_entries, dhcp_acquired, dns_ip, dns_resolve, forget_dhcp, format_ip, format_mac, gateway_ip, guest_ip,
    net_config, parse_ipv4, ping, send_gratuitous_arp, set_config, subnet_mask,
};

/// Initialize the network card (Intel e1000/PCH or Realtek RTL8111/8168).
pub fn init() -> bool {
    #[cfg(target_arch = "wasm32")]
    return crate::web::net_available();
    #[cfg(not(target_arch = "wasm32"))]
    e1000::init()
}

/// True when the machine can reach the network (on OrbytOS Web: through OreoCloud).
pub fn is_ready() -> bool {
    #[cfg(target_arch = "wasm32")]
    return crate::web::net_available();
    #[cfg(not(target_arch = "wasm32"))]
    e1000::is_ready()
}

/// Non-blocking background poll: drains incoming RX frames, answers ARP/ICMP,
/// dispatches TCP segments to the listening HTTP server and UDP stream frames
/// to `phone_udp`, and ticks HTTP timers.
pub fn poll_background() {
    if cfg!(target_arch = "wasm32") || !e1000::is_ready() {
        return;
    }
    let mut rx_buf = [0u8; 2048];
    let listening_http = http_server::is_listening();
    let listening_udp = phone_udp::is_active();
    let listening_disc = phone_udp::discovery_is_active();
    for _ in 0..128 {
        let Some((src_eth, src_ip, proto, ihl, total_len)) =
            proto::poll_rx_ipv4_with_mac(&mut rx_buf)
        else {
            break;
        };
        if listening_http && proto == proto::IP_PROTO_TCP && total_len >= ihl + 20 {
            http_server::handle_tcp_rx(src_eth, src_ip, &rx_buf[14 + ihl..14 + total_len]);
        } else if (listening_udp || listening_disc)
            && proto == proto::IP_PROTO_UDP
            && total_len >= ihl + 8
        {
            let udp_seg = &rx_buf[14 + ihl..14 + total_len];
            let dst_port = u16::from_be_bytes([udp_seg[2], udp_seg[3]]);
            if listening_udp && dst_port == phone_udp::DEFAULT_UDP_PORT {
                phone_udp::handle_udp_rx(src_eth, src_ip, udp_seg);
            } else if listening_disc && dst_port == phone_udp::DISCOVERY_PORT {
                phone_udp::handle_discovery_rx(src_eth, src_ip, udp_seg);
            }
        }
    }
    if listening_http {
        http_server::tick_timers();
    }
}
