use alloc::vec;
use alloc::vec::Vec;

use crate::io;
use crate::net::e1000;
use crate::net::proto::{
    self, IP_PROTO_TCP, poll_rx_ipv4, pseudo_header_checksum, send_ipv4_packet,
};
use crate::timer;

const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_PSH: u8 = 0x08;
const TCP_ACK: u8 = 0x10;

fn send_tcp_segment(
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    mss: Option<u16>,
    payload: &[u8],
) -> bool {
    let opt_len = if mss.is_some() { 4 } else { 0 };
    let hdr_len = 20 + opt_len;
    let total_len = hdr_len + payload.len();
    if total_len > 1480 {
        return false;
    }

    let mut seg = vec![0u8; total_len];
    seg[0..2].copy_from_slice(&src_port.to_be_bytes());
    seg[2..4].copy_from_slice(&dst_port.to_be_bytes());
    seg[4..8].copy_from_slice(&seq.to_be_bytes());
    seg[8..12].copy_from_slice(&ack.to_be_bytes());
    seg[12] = ((hdr_len / 4) as u8) << 4;
    seg[13] = flags;
    seg[14..16].copy_from_slice(&65535u16.to_be_bytes());
    seg[16..18].copy_from_slice(&0u16.to_be_bytes());
    seg[18..20].copy_from_slice(&0u16.to_be_bytes());

    if let Some(mss_val) = mss {
        seg[20] = 2;
        seg[21] = 4;
        seg[22..24].copy_from_slice(&mss_val.to_be_bytes());
    }
    if !payload.is_empty() {
        seg[hdr_len..].copy_from_slice(payload);
    }

    let csum = pseudo_header_checksum(proto::guest_ip(), dst_ip, IP_PROTO_TCP, &seg);
    seg[16..18].copy_from_slice(&csum.to_be_bytes());

    send_ipv4_packet(dst_ip, IP_PROTO_TCP, &seg)
}

#[derive(Clone, Copy)]
struct ParsedTcp<'a> {
    seq: u32,
    ack: u32,
    flags: u8,
    payload: &'a [u8],
}

fn parse_tcp<'a>(
    rx_buf: &'a [u8],
    expected_src_ip: [u8; 4],
    expected_src_port: u16,
    expected_dst_port: u16,
    src_ip: [u8; 4],
    proto: u8,
    ihl: usize,
    total_len: usize,
) -> Option<ParsedTcp<'a>> {
    if proto != IP_PROTO_TCP || src_ip != expected_src_ip || total_len < ihl + 20 {
        return None;
    }
    let tcp = &rx_buf[14 + ihl..14 + total_len];
    let sport = u16::from_be_bytes([tcp[0], tcp[1]]);
    let dport = u16::from_be_bytes([tcp[2], tcp[3]]);
    if sport != expected_src_port || dport != expected_dst_port {
        return None;
    }
    let hdr_len = ((tcp[12] >> 4) as usize) * 4;
    if hdr_len < 20 || hdr_len > tcp.len() {
        return None;
    }
    let seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
    let ack = u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]);
    let flags = tcp[13];
    Some(ParsedTcp {
        seq,
        ack,
        flags,
        payload: &tcp[hdr_len..],
    })
}

#[inline]
fn seq_gt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

#[inline]
fn seq_lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

fn append_in_order(
    out: &mut Vec<u8>,
    ooo: &mut Vec<(u32, Vec<u8>)>,
    rcv_nxt: &mut u32,
    seg_seq: u32,
    payload: &[u8],
    max_bytes: usize,
) -> bool {
    if payload.is_empty() {
        return false;
    }

    let seg_end = seg_seq.wrapping_add(payload.len() as u32);
    if !seq_gt(seg_end, *rcv_nxt) {
        return true;
    }

    if !seq_gt(seg_seq, *rcv_nxt) {
        let skip = rcv_nxt.wrapping_sub(seg_seq) as usize;
        if skip < payload.len() {
            let fresh = &payload[skip..];
            let space = max_bytes.saturating_sub(out.len());
            let take = fresh.len().min(space);
            out.extend_from_slice(&fresh[..take]);
            *rcv_nxt = rcv_nxt.wrapping_add(fresh.len() as u32);
        }
    } else {
        if ooo.len() < 32 && !ooo.iter().any(|(s, _)| *s == seg_seq) {
            ooo.push((seg_seq, payload.to_vec()));
        }
        return true;
    }

    loop {
        let mut progressed = false;
        let mut idx = 0usize;
        while idx < ooo.len() {
            let s_seq = ooo[idx].0;
            let s_end = s_seq.wrapping_add(ooo[idx].1.len() as u32);
            if !seq_gt(s_end, *rcv_nxt) {
                ooo.remove(idx);
                continue;
            }
            if !seq_gt(s_seq, *rcv_nxt) {
                let (_, data) = ooo.remove(idx);
                let skip = rcv_nxt.wrapping_sub(s_seq) as usize;
                if skip < data.len() {
                    let fresh = &data[skip..];
                    let space = max_bytes.saturating_sub(out.len());
                    let take = fresh.len().min(space);
                    out.extend_from_slice(&fresh[..take]);
                    *rcv_nxt = rcv_nxt.wrapping_add(fresh.len() as u32);
                    progressed = true;
                }
                continue;
            }
            idx += 1;
        }
        if !progressed {
            break;
        }
    }

    true
}

#[inline]
fn wait_tick() {
    if io::interrupts_enabled() {
        unsafe { io::hlt() };
    } else {
        core::hint::spin_loop();
    }
}

pub struct TcpStream {
    dst_ip: [u8; 4],
    dst_port: u16,
    local_port: u16,
    snd_nxt: u32,
    snd_una: u32,
    rcv_nxt: u32,
    ooo: Vec<(u32, Vec<u8>)>,
    rx_stage: Vec<u8>,
    rx_buf: Vec<u8>,
    peer_fin: bool,
    peer_rst: bool,
    closed: bool,
}

impl TcpStream {
    pub fn connect(dst_ip: [u8; 4], dst_port: u16, timeout_ms: u64) -> Result<Self, &'static str> {
        if !e1000::is_ready() {
            return Err("TCP: tarjeta de red no disponible");
        }

        let hop = proto::next_hop_for(dst_ip);
        if proto::arp_resolve(hop).is_none() {
            return Err("TCP: sin resolución ARP del gateway");
        }

        let local_port: u16 = 49152 + (crate::random::u16() & 0x3FFF);
        let iss: u32 = crate::random::u32();

        let mut rx_buf = vec![0u8; 2048];
        let mut rcv_nxt: u32 = 0;
        let mut connected = false;
        let start_ms = timer::uptime_ms();

        'connect: for attempt in 0..3 {
            if !send_tcp_segment(dst_ip, local_port, dst_port, iss, 0, TCP_SYN, Some(1460), &[]) {
                return Err("TCP: fallo enviando SYN");
            }
            let step_deadline = (timer::uptime_ms() + 350 + (attempt as u64) * 250).min(start_ms + timeout_ms);
            while timer::uptime_ms() < step_deadline {
                while let Some((src_ip, proto, ihl, total_len)) = poll_rx_ipv4(&mut rx_buf) {
                    if let Some(pkt) = parse_tcp(&rx_buf, dst_ip, dst_port, local_port, src_ip, proto, ihl, total_len) {
                        if (pkt.flags & TCP_RST) != 0 {
                            return Err("TCP: conexión rechazada (RST)");
                        }
                        if (pkt.flags & (TCP_SYN | TCP_ACK)) == (TCP_SYN | TCP_ACK)
                            && pkt.ack == iss.wrapping_add(1)
                        {
                            rcv_nxt = pkt.seq.wrapping_add(1);
                            connected = true;
                            break 'connect;
                        }
                    }
                }
                wait_tick();
            }
        }

        if !connected {
            return Err("TCP: tiempo de conexión agotado");
        }

        let snd_nxt = iss.wrapping_add(1);
        let _ = send_tcp_segment(dst_ip, local_port, dst_port, snd_nxt, rcv_nxt, TCP_ACK, None, &[]);

        Ok(Self {
            dst_ip,
            dst_port,
            local_port,
            snd_nxt,
            snd_una: snd_nxt,
            rcv_nxt,
            ooo: Vec::new(),
            rx_stage: Vec::new(),
            rx_buf,
            peer_fin: false,
            peer_rst: false,
            closed: false,
        })
    }

    pub fn is_closed(&self) -> bool {
        self.peer_fin || self.peer_rst || self.closed
    }

    fn process_incoming_burst(&mut self, out: &mut Vec<u8>, max_total: usize) -> bool {
        let mut got_any = false;
        while let Some((src_ip, proto, ihl, total_len)) = poll_rx_ipv4(&mut self.rx_buf) {
            if let Some(pkt) = parse_tcp(
                &self.rx_buf,
                self.dst_ip,
                self.dst_port,
                self.local_port,
                src_ip,
                proto,
                ihl,
                total_len,
            ) {
                got_any = true;
                if (pkt.flags & TCP_ACK) != 0
                    && seq_gt(pkt.ack, self.snd_una)
                    && !seq_gt(pkt.ack, self.snd_nxt)
                {
                    self.snd_una = pkt.ack;
                }
                if !pkt.payload.is_empty() {
                    if append_in_order(
                        out,
                        &mut self.ooo,
                        &mut self.rcv_nxt,
                        pkt.seq,
                        pkt.payload,
                        max_total,
                    ) {
                        let _ = send_tcp_segment(
                            self.dst_ip,
                            self.local_port,
                            self.dst_port,
                            self.snd_nxt,
                            self.rcv_nxt,
                            TCP_ACK,
                            None,
                            &[],
                        );
                    }
                }
                if (pkt.flags & TCP_FIN) != 0 {
                    let fin_seq = pkt.seq.wrapping_add(pkt.payload.len() as u32);
                    if !seq_gt(fin_seq, self.rcv_nxt) {
                        if fin_seq == self.rcv_nxt {
                            self.rcv_nxt = self.rcv_nxt.wrapping_add(1);
                        }
                        let _ = send_tcp_segment(
                            self.dst_ip,
                            self.local_port,
                            self.dst_port,
                            self.snd_nxt,
                            self.rcv_nxt,
                            TCP_ACK,
                            None,
                            &[],
                        );
                        self.peer_fin = true;
                        break;
                    }
                }
                if (pkt.flags & TCP_RST) != 0 {
                    self.peer_rst = true;
                    break;
                }
                if out.len() >= max_total {
                    break;
                }
            }
        }
        got_any
    }

    pub fn send(&mut self, data: &[u8], timeout_ms: u64) -> Result<(), &'static str> {
        let deadline = timer::uptime_ms() + timeout_ms;
        let mut offset = 0usize;
        while offset < data.len() && timer::uptime_ms() < deadline {
            if self.peer_rst {
                return Err("TCP: conexión reiniciada al enviar");
            }
            let end = (offset + 1400).min(data.len());
            let chunk = &data[offset..end];
            let seg_seq = self.snd_nxt;
            let seg_end = seg_seq.wrapping_add(chunk.len() as u32);
            self.snd_nxt = seg_end;

            let mut acked = false;
            for attempt in 0..4u64 {
                let now = timer::uptime_ms();
                if now >= deadline {
                    break;
                }
                if !send_tcp_segment(
                    self.dst_ip,
                    self.local_port,
                    self.dst_port,
                    seg_seq,
                    self.rcv_nxt,
                    TCP_PSH | TCP_ACK,
                    None,
                    chunk,
                ) {
                    return Err("TCP: fallo enviando datos");
                }

                let ack_deadline = (now + 450 + attempt * 250).min(deadline);
                while seq_lt(self.snd_una, seg_end) && timer::uptime_ms() < ack_deadline {
                    let mut stage = core::mem::take(&mut self.rx_stage);
                    let _ = self.process_incoming_burst(&mut stage, 512 * 1024);
                    self.rx_stage = stage;
                    if self.peer_rst {
                        return Err("TCP: conexión reiniciada al enviar");
                    }
                    if seq_lt(self.snd_una, seg_end) {
                        wait_tick();
                    }
                }
                if !seq_lt(self.snd_una, seg_end) {
                    acked = true;
                    break;
                }
            }

            if !acked {
                return Err("TCP: tiempo agotado enviando datos");
            }
            offset = end;
        }
        if offset < data.len() {
            return Err("TCP: tiempo agotado enviando datos");
        }
        Ok(())
    }

    /// Reads until `out.len() >= min_total`, EOF/RST, or `timeout_ms`/`idle_ms` expires.
    pub fn recv_into(
        &mut self,
        out: &mut Vec<u8>,
        min_total: usize,
        timeout_ms: u64,
        idle_ms: Option<u64>,
        max_total: usize,
    ) -> Result<usize, &'static str> {
        let before = out.len();
        if !self.rx_stage.is_empty() {
            let space = max_total.saturating_sub(out.len());
            let take = self.rx_stage.len().min(space);
            out.extend_from_slice(&self.rx_stage[..take]);
            self.rx_stage.drain(..take);
        }

        let start = timer::uptime_ms();
        let deadline = start + timeout_ms;
        let mut last_rx_ms = start;

        while out.len() < min_total && out.len() < max_total && !self.peer_fin && !self.peer_rst && timer::uptime_ms() < deadline {
            if self.process_incoming_burst(out, max_total) {
                last_rx_ms = timer::uptime_ms();
                continue;
            }
            if let Some(idle) = idle_ms {
                if out.len() > before && timer::uptime_ms().saturating_sub(last_rx_ms) > idle {
                    break;
                }
            }
            wait_tick();
        }

        if self.peer_rst && out.len() == before && out.is_empty() {
            return Err("TCP: conexión cerrada por RST");
        }
        Ok(out.len() - before)
    }

    pub fn close(&mut self) {
        if !self.closed {
            self.closed = true;
            if !self.peer_rst {
                let _ = send_tcp_segment(
                    self.dst_ip,
                    self.local_port,
                    self.dst_port,
                    self.snd_nxt,
                    self.rcv_nxt,
                    TCP_FIN | TCP_ACK,
                    None,
                    &[],
                );
            }
        }
    }
}

impl Drop for TcpStream {
    fn drop(&mut self) {
        self.close();
    }
}

/// Perform a blocking bare-metal TCP request-response exchange.
pub fn tcp_request(
    dst_ip: [u8; 4],
    dst_port: u16,
    req_bytes: &[u8],
    timeout_ms: u64,
    max_bytes: usize,
) -> Result<Vec<u8>, &'static str> {
    let mut stream = TcpStream::connect(dst_ip, dst_port, timeout_ms)?;
    stream.send(req_bytes, timeout_ms)?;
    let mut out = Vec::new();
    let deadline = timer::uptime_ms() + timeout_ms;
    // Read burst by burst and stop as soon as the HTTP response is complete, instead of
    // waiting for the server to close the connection (or for an idle timeout).
    loop {
        let now = timer::uptime_ms();
        if now >= deadline || out.len() >= max_bytes || stream.is_closed() {
            break;
        }
        // Before the first byte wait up to the deadline; afterwards 1.5 s of silence ends it.
        let wait = if out.is_empty() { deadline - now } else { (deadline - now).min(1500) };
        let want = out.len() + 1;
        let n = stream.recv_into(&mut out, want, wait, None, max_bytes)?;
        if super::http::response_complete(&out) {
            break;
        }
        if n == 0 && !out.is_empty() {
            break; // idle timeout after data: treat as end of response
        }
    }
    stream.close();
    if out.is_empty() && !stream.peer_fin {
        Err("TCP: sin datos de respuesta (timeout)")
    } else {
        Ok(out)
    }
}
