//! Non-blocking bare-metal TCP + HTTP/1.1 server for direct LAN communication.
//!
//! Designed for single-threaded polled execution: never blocks inside RX/TX and
//! never holds the internal SpinLock while transmitting frames via e1000.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::memory::SpinLock;
use crate::net::proto::{self, IP_PROTO_TCP, pseudo_header_checksum, send_ipv4_to_mac};
use crate::timer;

const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_PSH: u8 = 0x08;
const TCP_ACK: u8 = 0x10;

const MAX_CONNS: usize = 8;
const MAX_PENDING_REQS: usize = 8;
pub const MAX_REQ_BYTES: usize = 512 * 1024;
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_OOO_SEGS: usize = 96;
const RCV_WINDOW: u16 = 32768;
const MSS: u16 = 1460;
const MAX_SEG_PAYLOAD: usize = 1400;

#[derive(Clone, Debug)]
pub struct HttpServerRequest {
    pub conn_id: u32,
    pub remote_ip: [u8; 4],
    pub method: String,
    pub path: String,
    pub query: String,
    pub body: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConnState {
    SynReceived,
    Established,
    WaitingApp,
    Sending,
    Closing,
}

struct ServerConn {
    id: u32,
    peer_mac: [u8; 6],
    peer_ip: [u8; 4],
    peer_port: u16,
    local_port: u16,
    state: ConnState,
    snd_nxt: u32,
    snd_una: u32,
    rcv_nxt: u32,
    rx_buf: Vec<u8>,
    ooo: Vec<(u32, Vec<u8>)>,
    ack_needed: bool,
    sent_100: bool,
    peer_fin: bool,
    tx_buf: Vec<u8>,
    tx_base_seq: u32,
    tx_fin_seq: u32,
    last_rx_ms: u64,
    last_tx_ms: u64,
    retries: u8,
}

impl ServerConn {
    fn rcv_window(&self) -> u16 {
        MAX_REQ_BYTES
            .saturating_sub(self.rx_buf.len())
            .min(RCV_WINDOW as usize) as u16
    }
}

struct TxAction {
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    window: u16,
    mss: Option<u16>,
    payload: Vec<u8>,
}

struct HttpServerState {
    listening_port: Option<u16>,
    next_conn_id: u32,
    conns: Vec<ServerConn>,
    ready_requests: VecDeque<HttpServerRequest>,
}

impl HttpServerState {
    const fn new() -> Self {
        Self {
            listening_port: None,
            next_conn_id: 1,
            conns: Vec::new(),
            ready_requests: VecDeque::new(),
        }
    }
}

static HTTP_SERVER: SpinLock<HttpServerState> = SpinLock::new(HttpServerState::new());

#[inline]
fn seq_gt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

#[inline]
fn seq_lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

fn send_tx_actions(actions: Vec<TxAction>) {
    for act in actions {
        let opt_len = if act.mss.is_some() { 4 } else { 0 };
        let hdr_len = 20 + opt_len;
        let payload_len = act.payload.len().min(MAX_SEG_PAYLOAD);
        let mut seg = vec![0u8; hdr_len + payload_len];
        seg[0..2].copy_from_slice(&act.src_port.to_be_bytes());
        seg[2..4].copy_from_slice(&act.dst_port.to_be_bytes());
        seg[4..8].copy_from_slice(&act.seq.to_be_bytes());
        seg[8..12].copy_from_slice(&act.ack.to_be_bytes());
        seg[12] = ((hdr_len / 4) as u8) << 4;
        seg[13] = act.flags;
        seg[14..16].copy_from_slice(&act.window.to_be_bytes());
        seg[16..18].copy_from_slice(&0u16.to_be_bytes());
        seg[18..20].copy_from_slice(&0u16.to_be_bytes());

        if let Some(mss_val) = act.mss {
            seg[20] = 2;
            seg[21] = 4;
            seg[22..24].copy_from_slice(&mss_val.to_be_bytes());
        }
        if payload_len > 0 {
            seg[hdr_len..].copy_from_slice(&act.payload[..payload_len]);
        }

        let csum = pseudo_header_checksum(act.src_ip, act.dst_ip, IP_PROTO_TCP, &seg);
        seg[16..18].copy_from_slice(&csum.to_be_bytes());
        let _ = send_ipv4_to_mac(act.dst_mac, act.src_ip, act.dst_ip, IP_PROTO_TCP, &seg);
    }
}

fn append_in_order(
    out: &mut Vec<u8>,
    ooo: &mut Vec<(u32, Vec<u8>)>,
    rcv_nxt: &mut u32,
    seg_seq: u32,
    payload: &[u8],
    max_bytes: usize,
) -> (bool, bool) {
    if payload.is_empty() {
        return (false, false);
    }

    let seg_end = seg_seq.wrapping_add(payload.len() as u32);
    if !seq_gt(seg_end, *rcv_nxt) {
        // Duplicate / old segment: still acknowledge current rcv_nxt
        return (false, true);
    }

    let mut advanced = false;
    if !seq_gt(seg_seq, *rcv_nxt) {
        let skip = rcv_nxt.wrapping_sub(seg_seq) as usize;
        if skip < payload.len() {
            let fresh = &payload[skip..];
            let space = max_bytes.saturating_sub(out.len());
            let take = fresh.len().min(space);
            out.extend_from_slice(&fresh[..take]);
            *rcv_nxt = rcv_nxt.wrapping_add(take as u32);
            advanced = true;
        }
    } else {
        if ooo.len() < MAX_OOO_SEGS && !ooo.iter().any(|(s, _)| *s == seg_seq) {
            ooo.push((seg_seq, payload.to_vec()));
        }
        // Out-of-order gap arrived -> signal duplicate ACK
        return (false, true);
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
                    *rcv_nxt = rcv_nxt.wrapping_add(take as u32);
                    advanced = true;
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

    (advanced, false)
}

#[derive(Debug, PartialEq, Eq)]
pub enum HttpParseState {
    Incomplete,
    Need100Continue,
    TooLarge,
    BadRequest,
    Ready {
        method: String,
        path: String,
        query: String,
        body: Vec<u8>,
    },
}

fn find_subseq(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn decode_chunked_complete(raw: &[u8]) -> Option<Result<Vec<u8>, ()>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let line_rel = find_subseq(&raw[pos..], b"\r\n")?;
        let line_end = pos + line_rel;
        let line = core::str::from_utf8(&raw[pos..line_end]).ok()?;
        let hex_part = line.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(hex_part, 16) else {
            return Some(Err(()));
        };
        pos = line_end + 2;
        if chunk_len == 0 {
            if raw[pos..].starts_with(b"\r\n") || find_subseq(&raw[pos..], b"\r\n\r\n").is_some() {
                return Some(Ok(out));
            }
            return None;
        }
        if out.len().saturating_add(chunk_len) > MAX_REQ_BYTES {
            return Some(Err(()));
        }
        if pos + chunk_len + 2 > raw.len() {
            return None;
        }
        out.extend_from_slice(&raw[pos..pos + chunk_len]);
        pos += chunk_len + 2;
    }
}

pub fn parse_http_buffer(raw: &[u8], peer_fin: bool, sent_100: bool) -> HttpParseState {
    let Some(hdr_end) = find_subseq(raw, b"\r\n\r\n") else {
        if raw.len() > MAX_HEADER_BYTES {
            return HttpParseState::BadRequest;
        }
        if peer_fin && !raw.is_empty() {
            return HttpParseState::BadRequest;
        }
        return HttpParseState::Incomplete;
    };

    let Ok(hdr_str) = core::str::from_utf8(&raw[..hdr_end]) else {
        return HttpParseState::BadRequest;
    };
    let mut lines = hdr_str.split("\r\n");
    let Some(req_line) = lines.next() else {
        return HttpParseState::BadRequest;
    };
    let mut parts = req_line.split_whitespace();
    let (Some(method_raw), Some(target_raw)) = (parts.next(), parts.next()) else {
        return HttpParseState::BadRequest;
    };

    let target_clean = if let Some(after_scheme) = target_raw
        .strip_prefix("http://")
        .or_else(|| target_raw.strip_prefix("https://"))
    {
        match after_scheme.find('/') {
            Some(idx) => &after_scheme[idx..],
            None => "/",
        }
    } else {
        target_raw
    };
    let (path_s, query_s) = match target_clean.find('?') {
        Some(idx) => (&target_clean[..idx], &target_clean[idx + 1..]),
        None => (target_clean, ""),
    };

    let mut content_len: Option<usize> = None;
    let mut is_chunked = false;
    let mut wants_100 = false;

    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim();
            let vl = v.trim();
            if kl.eq_ignore_ascii_case("content-length") {
                if let Ok(n) = vl.parse::<usize>() {
                    content_len = Some(n);
                }
            } else if kl.eq_ignore_ascii_case("transfer-encoding")
                && vl.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            } else if kl.eq_ignore_ascii_case("expect")
                && vl.to_ascii_lowercase().contains("100-continue")
            {
                wants_100 = true;
            }
        }
    }

    let body_start = hdr_end + 4;
    if is_chunked {
        match decode_chunked_complete(&raw[body_start..]) {
            Some(Ok(body)) => HttpParseState::Ready {
                method: method_raw.to_ascii_uppercase(),
                path: String::from(path_s),
                query: String::from(query_s),
                body,
            },
            Some(Err(())) => HttpParseState::TooLarge,
            None => {
                if wants_100 && !sent_100 {
                    HttpParseState::Need100Continue
                } else {
                    HttpParseState::Incomplete
                }
            }
        }
    } else if let Some(clen) = content_len {
        if clen > MAX_REQ_BYTES.saturating_sub(body_start) {
            return HttpParseState::TooLarge;
        }
        let avail = raw.len().saturating_sub(body_start);
        if avail < clen {
            if wants_100 && !sent_100 {
                return HttpParseState::Need100Continue;
            }
            if peer_fin {
                return HttpParseState::BadRequest;
            }
            return HttpParseState::Incomplete;
        }
        HttpParseState::Ready {
            method: method_raw.to_ascii_uppercase(),
            path: String::from(path_s),
            query: String::from(query_s),
            body: raw[body_start..body_start + clen].to_vec(),
        }
    } else {
        HttpParseState::Ready {
            method: method_raw.to_ascii_uppercase(),
            path: String::from(path_s),
            query: String::from(query_s),
            body: Vec::new(),
        }
    }
}

pub fn build_http_response(status: u16, content_type: &str, body: &[u8]) -> Vec<u8> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let hdr = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
        status,
        reason,
        content_type,
        body.len()
    );
    let mut out = hdr.into_bytes();
    out.extend_from_slice(body);
    out
}

fn queue_response_locked(
    conn: &mut ServerConn,
    src_ip: [u8; 4],
    status: u16,
    content_type: &str,
    body: &[u8],
    now: u64,
    actions: &mut Vec<TxAction>,
) {
    let resp = build_http_response(status, content_type, body);
    conn.tx_base_seq = conn.snd_nxt;
    conn.snd_una = conn.snd_nxt;
    conn.tx_fin_seq = conn.tx_base_seq.wrapping_add(resp.len() as u32);
    conn.tx_buf = resp;
    conn.state = ConnState::Sending;
    conn.last_tx_ms = now;
    conn.retries = 0;

    if conn.tx_buf.is_empty() {
        actions.push(TxAction {
            dst_mac: conn.peer_mac,
            src_ip,
            dst_ip: conn.peer_ip,
            src_port: conn.local_port,
            dst_port: conn.peer_port,
            seq: conn.tx_base_seq,
            ack: conn.rcv_nxt,
            flags: TCP_FIN | TCP_ACK,
            window: 0,
            mss: None,
            payload: Vec::new(),
        });
        conn.snd_nxt = conn.tx_fin_seq.wrapping_add(1);
        return;
    }

    let total = conn.tx_buf.len();
    let mut off = 0usize;
    while off < total {
        let end = (off + MAX_SEG_PAYLOAD).min(total);
        let is_last = end == total;
        let flags = if is_last {
            TCP_PSH | TCP_ACK | TCP_FIN
        } else {
            TCP_ACK
        };
        actions.push(TxAction {
            dst_mac: conn.peer_mac,
            src_ip,
            dst_ip: conn.peer_ip,
            src_port: conn.local_port,
            dst_port: conn.peer_port,
            seq: conn.tx_base_seq.wrapping_add(off as u32),
            ack: conn.rcv_nxt,
            flags,
            window: conn.rcv_window(),
            mss: None,
            payload: conn.tx_buf[off..end].to_vec(),
        });
        off = end;
    }
    conn.snd_nxt = conn.tx_fin_seq.wrapping_add(1);
}

fn queue_retransmit_locked(
    conn: &mut ServerConn,
    src_ip: [u8; 4],
    actions: &mut Vec<TxAction>,
) {
    let acked = conn.snd_una.wrapping_sub(conn.tx_base_seq) as usize;
    if acked >= conn.tx_buf.len() {
        actions.push(TxAction {
            dst_mac: conn.peer_mac,
            src_ip,
            dst_ip: conn.peer_ip,
            src_port: conn.local_port,
            dst_port: conn.peer_port,
            seq: conn.tx_fin_seq,
            ack: conn.rcv_nxt,
            flags: TCP_FIN | TCP_ACK,
            window: conn.rcv_window(),
            mss: None,
            payload: Vec::new(),
        });
        return;
    }

    let total = conn.tx_buf.len();
    let mut off = acked;
    while off < total {
        let end = (off + MAX_SEG_PAYLOAD).min(total);
        let is_last = end == total;
        let flags = if is_last {
            TCP_PSH | TCP_ACK | TCP_FIN
        } else {
            TCP_ACK
        };
        actions.push(TxAction {
            dst_mac: conn.peer_mac,
            src_ip,
            dst_ip: conn.peer_ip,
            src_port: conn.local_port,
            dst_port: conn.peer_port,
            seq: conn.tx_base_seq.wrapping_add(off as u32),
            ack: conn.rcv_nxt,
            flags,
            window: conn.rcv_window(),
            mss: None,
            payload: conn.tx_buf[off..end].to_vec(),
        });
        off = end;
    }
}

pub fn start(port: u16) {
    let my_ip = proto::guest_ip();
    let mut actions = Vec::new();
    {
        let mut srv = HTTP_SERVER.lock();
        if srv.listening_port == Some(port) {
            return;
        }
        for c in srv.conns.drain(..) {
            actions.push(TxAction {
                dst_mac: c.peer_mac,
                src_ip: my_ip,
                dst_ip: c.peer_ip,
                src_port: c.local_port,
                dst_port: c.peer_port,
                seq: c.snd_nxt,
                ack: c.rcv_nxt,
                flags: TCP_RST | TCP_ACK,
                window: 0,
                mss: None,
                payload: Vec::new(),
            });
        }
        srv.ready_requests.clear();
        srv.listening_port = Some(port);
    }
    send_tx_actions(actions);
}

pub fn stop() {
    let my_ip = proto::guest_ip();
    let mut actions = Vec::new();
    {
        let mut srv = HTTP_SERVER.lock();
        srv.listening_port = None;
        for c in srv.conns.drain(..) {
            actions.push(TxAction {
                dst_mac: c.peer_mac,
                src_ip: my_ip,
                dst_ip: c.peer_ip,
                src_port: c.local_port,
                dst_port: c.peer_port,
                seq: c.snd_nxt,
                ack: c.rcv_nxt,
                flags: TCP_RST | TCP_ACK,
                window: 0,
                mss: None,
                payload: Vec::new(),
            });
        }
        srv.ready_requests.clear();
    }
    send_tx_actions(actions);
}

pub fn is_listening() -> bool {
    HTTP_SERVER.lock().listening_port.is_some()
}

pub fn listening_port() -> Option<u16> {
    HTTP_SERVER.lock().listening_port
}

pub fn has_pending_requests() -> bool {
    !HTTP_SERVER.lock().ready_requests.is_empty()
}

pub fn pop_request() -> Option<HttpServerRequest> {
    HTTP_SERVER.lock().ready_requests.pop_front()
}

pub fn respond(conn_id: u32, status: u16, content_type: &str, body: &[u8]) {
    let my_ip = proto::guest_ip();
    let now = timer::uptime_ms();
    let mut actions = Vec::new();
    {
        let mut srv = HTTP_SERVER.lock();
        if let Some(conn) = srv.conns.iter_mut().find(|c| c.id == conn_id) {
            if matches!(conn.state, ConnState::WaitingApp | ConnState::Established) {
                queue_response_locked(conn, my_ip, status, content_type, body, now, &mut actions);
            }
        }
    }
    send_tx_actions(actions);
}

fn process_established_http(
    conn: &mut ServerConn,
    ready_requests: &mut VecDeque<HttpServerRequest>,
    my_ip: [u8; 4],
    now: u64,
    actions: &mut Vec<TxAction>,
) {
    match parse_http_buffer(&conn.rx_buf, conn.peer_fin, conn.sent_100) {
        HttpParseState::Incomplete => {}
        HttpParseState::Need100Continue => {
            const CONT: &[u8] = b"HTTP/1.1 100 Continue\r\n\r\n";
            conn.sent_100 = true;
            actions.push(TxAction {
                dst_mac: conn.peer_mac,
                src_ip: my_ip,
                dst_ip: conn.peer_ip,
                src_port: conn.local_port,
                dst_port: conn.peer_port,
                seq: conn.snd_nxt,
                ack: conn.rcv_nxt,
                flags: TCP_PSH | TCP_ACK,
                window: conn.rcv_window(),
                mss: None,
                payload: CONT.to_vec(),
            });
            conn.snd_nxt = conn.snd_nxt.wrapping_add(CONT.len() as u32);
            conn.ack_needed = false;
            conn.last_tx_ms = now;
        }
        HttpParseState::TooLarge => {
            queue_response_locked(
                conn,
                my_ip,
                413,
                "application/json",
                b"{\"ok\":false,\"error\":\"payload too large\"}",
                now,
                actions,
            );
            conn.ack_needed = false;
        }
        HttpParseState::BadRequest => {
            queue_response_locked(
                conn,
                my_ip,
                400,
                "application/json",
                b"{\"ok\":false,\"error\":\"bad request\"}",
                now,
                actions,
            );
            conn.ack_needed = false;
        }
        HttpParseState::Ready {
            method,
            path,
            query,
            body,
        } => {
            conn.ack_needed = false;
            if method == "GET" && path == "/ping" {
                queue_response_locked(
                    conn,
                    my_ip,
                    200,
                    "application/json",
                    b"{\"ok\":true,\"os\":\"OrbytOS\",\"direct\":true}",
                    now,
                    actions,
                );
            } else if ready_requests.len() < MAX_PENDING_REQS {
                conn.state = ConnState::WaitingApp;
                ready_requests.push_back(HttpServerRequest {
                    conn_id: conn.id,
                    remote_ip: conn.peer_ip,
                    method,
                    path,
                    query,
                    body,
                });
            } else {
                queue_response_locked(
                    conn,
                    my_ip,
                    500,
                    "application/json",
                    b"{\"ok\":false,\"error\":\"server busy\"}",
                    now,
                    actions,
                );
            }
        }
    }
}

pub fn handle_tcp_rx(src_eth: [u8; 6], src_ip: [u8; 4], tcp: &[u8]) {
    if tcp.len() < 20 {
        return;
    }
    let sport = u16::from_be_bytes([tcp[0], tcp[1]]);
    let dport = u16::from_be_bytes([tcp[2], tcp[3]]);
    let hdr_len = ((tcp[12] >> 4) as usize) * 4;
    if hdr_len < 20 || hdr_len > tcp.len() {
        return;
    }
    let seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
    let ack = u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]);
    let flags = tcp[13];
    let payload = &tcp[hdr_len..];

    let my_ip = proto::guest_ip();
    let now = timer::uptime_ms();
    let mut actions = Vec::new();

    {
        let mut srv = HTTP_SERVER.lock();
        let Some(listen_port) = srv.listening_port else {
            return;
        };
        if dport != listen_port {
            return;
        }

        let existing_idx = srv
            .conns
            .iter()
            .position(|c| c.peer_ip == src_ip && c.peer_port == sport && c.local_port == dport);

        if (flags & TCP_RST) != 0 {
            if let Some(idx) = existing_idx {
                srv.conns.remove(idx);
            }
            return;
        }

        if let Some(idx) = existing_idx {
            let mut drop_conn = false;

            if (flags & TCP_SYN) != 0 && (flags & TCP_ACK) == 0 {
                let c = &mut srv.conns[idx];
                c.peer_mac = src_eth;
                c.last_rx_ms = now;
                if c.state == ConnState::SynReceived {
                    actions.push(TxAction {
                        dst_mac: src_eth,
                        src_ip: my_ip,
                        dst_ip: src_ip,
                        src_port: dport,
                        dst_port: sport,
                        seq: c.snd_nxt.wrapping_sub(1),
                        ack: c.rcv_nxt,
                        flags: TCP_SYN | TCP_ACK,
                        window: c.rcv_window(),
                        mss: Some(MSS),
                        payload: Vec::new(),
                    });
                    c.last_tx_ms = now;
                } else {
                    // Old port reused with fresh SYN: close previous slot and re-open below
                    drop_conn = true;
                }
            }

            if drop_conn {
                srv.conns.remove(idx);
            } else if (flags & TCP_SYN) == 0 {
                let state = srv.conns[idx].state;
                let c = &mut srv.conns[idx];
                c.peer_mac = src_eth;
                c.last_rx_ms = now;

                match state {
                    ConnState::SynReceived => {
                        if (flags & TCP_ACK) != 0 && ack == c.snd_nxt {
                            c.snd_una = ack;
                            c.state = ConnState::Established;
                            if !payload.is_empty() {
                                let (adv, dup) = append_in_order(
                                    &mut c.rx_buf,
                                    &mut c.ooo,
                                    &mut c.rcv_nxt,
                                    seq,
                                    payload,
                                    MAX_REQ_BYTES,
                                );
                                if adv {
                                    c.ack_needed = true;
                                } else if dup {
                                    actions.push(TxAction {
                                        dst_mac: c.peer_mac,
                                        src_ip: my_ip,
                                        dst_ip: c.peer_ip,
                                        src_port: c.local_port,
                                        dst_port: c.peer_port,
                                        seq: c.snd_nxt,
                                        ack: c.rcv_nxt,
                                        flags: TCP_ACK,
                                        window: c.rcv_window(),
                                        mss: None,
                                        payload: Vec::new(),
                                    });
                                }
                            }
                            if (flags & TCP_FIN) != 0 {
                                let fin_seq = seq.wrapping_add(payload.len() as u32);
                                if !seq_gt(fin_seq, c.rcv_nxt) && !c.peer_fin {
                                    if fin_seq == c.rcv_nxt {
                                        c.rcv_nxt = c.rcv_nxt.wrapping_add(1);
                                    }
                                    c.peer_fin = true;
                                    c.ack_needed = true;
                                }
                            }
                        }
                    }
                    ConnState::Established => {
                        if !payload.is_empty() {
                            let (adv, dup) = append_in_order(
                                &mut c.rx_buf,
                                &mut c.ooo,
                                &mut c.rcv_nxt,
                                seq,
                                payload,
                                MAX_REQ_BYTES,
                            );
                            if adv {
                                c.ack_needed = true;
                            } else if dup {
                                actions.push(TxAction {
                                    dst_mac: c.peer_mac,
                                    src_ip: my_ip,
                                    dst_ip: c.peer_ip,
                                    src_port: c.local_port,
                                    dst_port: c.peer_port,
                                    seq: c.snd_nxt,
                                    ack: c.rcv_nxt,
                                    flags: TCP_ACK,
                                    window: c.rcv_window(),
                                    mss: None,
                                    payload: Vec::new(),
                                });
                            }
                        }
                        if (flags & TCP_FIN) != 0 {
                            let fin_seq = seq.wrapping_add(payload.len() as u32);
                            if !seq_gt(fin_seq, c.rcv_nxt) && !c.peer_fin {
                                if fin_seq == c.rcv_nxt {
                                    c.rcv_nxt = c.rcv_nxt.wrapping_add(1);
                                }
                                c.peer_fin = true;
                                c.ack_needed = true;
                            }
                        }
                    }
                    ConnState::WaitingApp => {
                        if (flags & TCP_FIN) != 0 {
                            let fin_seq = seq.wrapping_add(payload.len() as u32);
                            if !seq_gt(fin_seq, c.rcv_nxt) && !c.peer_fin {
                                if fin_seq == c.rcv_nxt {
                                    c.rcv_nxt = c.rcv_nxt.wrapping_add(1);
                                }
                                c.peer_fin = true;
                                actions.push(TxAction {
                                    dst_mac: c.peer_mac,
                                    src_ip: my_ip,
                                    dst_ip: c.peer_ip,
                                    src_port: c.local_port,
                                    dst_port: c.peer_port,
                                    seq: c.snd_nxt,
                                    ack: c.rcv_nxt,
                                    flags: TCP_ACK,
                                    window: c.rcv_window(),
                                    mss: None,
                                    payload: Vec::new(),
                                });
                            }
                        }
                    }
                    ConnState::Sending => {
                        if (flags & TCP_ACK) != 0
                            && seq_gt(ack, c.snd_una)
                            && !seq_gt(ack, c.snd_nxt)
                        {
                            c.snd_una = ack;
                        }
                        if (flags & TCP_FIN) != 0 {
                            let fin_seq = seq.wrapping_add(payload.len() as u32);
                            if !seq_gt(fin_seq, c.rcv_nxt) && !c.peer_fin {
                                if fin_seq == c.rcv_nxt {
                                    c.rcv_nxt = c.rcv_nxt.wrapping_add(1);
                                }
                                c.peer_fin = true;
                                actions.push(TxAction {
                                    dst_mac: c.peer_mac,
                                    src_ip: my_ip,
                                    dst_ip: c.peer_ip,
                                    src_port: c.local_port,
                                    dst_port: c.peer_port,
                                    seq: c.snd_nxt,
                                    ack: c.rcv_nxt,
                                    flags: TCP_ACK,
                                    window: 0,
                                    mss: None,
                                    payload: Vec::new(),
                                });
                            }
                        }
                        if c.snd_una == c.snd_nxt {
                            if c.peer_fin {
                                srv.conns.remove(idx);
                            } else {
                                c.state = ConnState::Closing;
                            }
                        }
                    }
                    ConnState::Closing => {
                        if (flags & TCP_ACK) != 0
                            && seq_gt(ack, c.snd_una)
                            && !seq_gt(ack, c.snd_nxt)
                        {
                            c.snd_una = ack;
                        }
                        if (flags & TCP_FIN) != 0 {
                            let fin_seq = seq.wrapping_add(payload.len() as u32);
                            if !seq_gt(fin_seq, c.rcv_nxt) && !c.peer_fin {
                                if fin_seq == c.rcv_nxt {
                                    c.rcv_nxt = c.rcv_nxt.wrapping_add(1);
                                }
                                c.peer_fin = true;
                                actions.push(TxAction {
                                    dst_mac: c.peer_mac,
                                    src_ip: my_ip,
                                    dst_ip: c.peer_ip,
                                    src_port: c.local_port,
                                    dst_port: c.peer_port,
                                    seq: c.snd_nxt,
                                    ack: c.rcv_nxt,
                                    flags: TCP_ACK,
                                    window: 0,
                                    mss: None,
                                    payload: Vec::new(),
                                });
                            }
                        }
                        if c.peer_fin && c.snd_una == c.snd_nxt {
                            srv.conns.remove(idx);
                        }
                    }
                }

                // Evaluate HTTP completeness cleanly without double-borrowing `srv`
                if idx < srv.conns.len() && srv.conns[idx].state == ConnState::Established {
                    let st = &mut *srv;
                    process_established_http(
                        &mut st.conns[idx],
                        &mut st.ready_requests,
                        my_ip,
                        now,
                        &mut actions,
                    );
                }

                send_tx_actions_after_unlock(srv, actions);
                return;
            }
        }

        // Unknown connection (or replaced SYN): handle brand new SYN or reply RST
        if (flags & TCP_SYN) != 0 && (flags & TCP_ACK) == 0 {
            if srv.conns.len() >= MAX_CONNS {
                // Reap oldest completed/closing/stale slot if full
                if let Some(evict) = srv
                    .conns
                    .iter()
                    .position(|c| matches!(c.state, ConnState::Closing | ConnState::SynReceived))
                {
                    srv.conns.remove(evict);
                } else {
                    actions.push(TxAction {
                        dst_mac: src_eth,
                        src_ip: my_ip,
                        dst_ip: src_ip,
                        src_port: dport,
                        dst_port: sport,
                        seq: 0,
                        ack: seq.wrapping_add(1),
                        flags: TCP_RST | TCP_ACK,
                        window: 0,
                        mss: None,
                        payload: Vec::new(),
                    });
                    drop(srv);
                    send_tx_actions(actions);
                    return;
                }
            }

            let id = srv.next_conn_id;
            srv.next_conn_id = srv.next_conn_id.wrapping_add(1).max(1);
            let iss = crate::random::u32().wrapping_add(id);
            let rcv_nxt = seq.wrapping_add(1);
            let snd_nxt = iss.wrapping_add(1);

            actions.push(TxAction {
                dst_mac: src_eth,
                src_ip: my_ip,
                dst_ip: src_ip,
                src_port: dport,
                dst_port: sport,
                seq: iss,
                ack: rcv_nxt,
                flags: TCP_SYN | TCP_ACK,
                window: RCV_WINDOW,
                mss: Some(MSS),
                payload: Vec::new(),
            });

            srv.conns.push(ServerConn {
                id,
                peer_mac: src_eth,
                peer_ip: src_ip,
                peer_port: sport,
                local_port: dport,
                state: ConnState::SynReceived,
                snd_nxt,
                snd_una: iss,
                rcv_nxt,
                rx_buf: Vec::new(),
                ooo: Vec::new(),
                ack_needed: false,
                sent_100: false,
                peer_fin: false,
                tx_buf: Vec::new(),
                tx_base_seq: snd_nxt,
                tx_fin_seq: snd_nxt,
                last_rx_ms: now,
                last_tx_ms: now,
                retries: 0,
            });
        } else {
            actions.push(TxAction {
                dst_mac: src_eth,
                src_ip: my_ip,
                dst_ip: src_ip,
                src_port: dport,
                dst_port: sport,
                seq: ack,
                ack: 0,
                flags: TCP_RST,
                window: 0,
                mss: None,
                payload: Vec::new(),
            });
        }
    }

    send_tx_actions(actions);
}

#[inline]
fn send_tx_actions_after_unlock<T>(guard: T, actions: Vec<TxAction>) {
    drop(guard);
    send_tx_actions(actions);
}

pub fn tick_timers() {
    let my_ip = proto::guest_ip();
    let now = timer::uptime_ms();
    let mut actions = Vec::new();

    {
        let mut srv = HTTP_SERVER.lock();
        if srv.listening_port.is_none() {
            return;
        }

        let mut i = 0usize;
        while i < srv.conns.len() {
            let age_rx = now.saturating_sub(srv.conns[i].last_rx_ms);
            let age_tx = now.saturating_sub(srv.conns[i].last_tx_ms);
            let mut remove = false;

            match srv.conns[i].state {
                ConnState::SynReceived => {
                    if age_rx > 3000 {
                        remove = true;
                    } else if age_tx >= 450 && srv.conns[i].retries < 3 {
                        let c = &mut srv.conns[i];
                        c.retries += 1;
                        c.last_tx_ms = now;
                        actions.push(TxAction {
                            dst_mac: c.peer_mac,
                            src_ip: my_ip,
                            dst_ip: c.peer_ip,
                            src_port: c.local_port,
                            dst_port: c.peer_port,
                            seq: c.snd_nxt.wrapping_sub(1),
                            ack: c.rcv_nxt,
                            flags: TCP_SYN | TCP_ACK,
                            window: c.rcv_window(),
                            mss: Some(MSS),
                            payload: Vec::new(),
                        });
                    }
                }
                ConnState::Established => {
                    let c = &mut srv.conns[i];
                    if c.ack_needed {
                        c.ack_needed = false;
                        actions.push(TxAction {
                            dst_mac: c.peer_mac,
                            src_ip: my_ip,
                            dst_ip: c.peer_ip,
                            src_port: c.local_port,
                            dst_port: c.peer_port,
                            seq: c.snd_nxt,
                            ack: c.rcv_nxt,
                            flags: TCP_ACK,
                            window: c.rcv_window(),
                            mss: None,
                            payload: Vec::new(),
                        });
                    }
                    if age_rx > 6000 {
                        actions.push(TxAction {
                            dst_mac: c.peer_mac,
                            src_ip: my_ip,
                            dst_ip: c.peer_ip,
                            src_port: c.local_port,
                            dst_port: c.peer_port,
                            seq: c.snd_nxt,
                            ack: c.rcv_nxt,
                            flags: TCP_RST | TCP_ACK,
                            window: 0,
                            mss: None,
                            payload: Vec::new(),
                        });
                        remove = true;
                    }
                }
                ConnState::WaitingApp => {
                    if age_rx > 5000 {
                        let c = &srv.conns[i];
                        actions.push(TxAction {
                            dst_mac: c.peer_mac,
                            src_ip: my_ip,
                            dst_ip: c.peer_ip,
                            src_port: c.local_port,
                            dst_port: c.peer_port,
                            seq: c.snd_nxt,
                            ack: c.rcv_nxt,
                            flags: TCP_RST | TCP_ACK,
                            window: 0,
                            mss: None,
                            payload: Vec::new(),
                        });
                        remove = true;
                    }
                }
                ConnState::Sending => {
                    let c = &mut srv.conns[i];
                    if seq_lt(c.snd_una, c.snd_nxt) && age_tx >= 350 {
                        if c.retries < 4 {
                            c.retries += 1;
                            c.last_tx_ms = now;
                            queue_retransmit_locked(c, my_ip, &mut actions);
                        } else {
                            actions.push(TxAction {
                                dst_mac: c.peer_mac,
                                src_ip: my_ip,
                                dst_ip: c.peer_ip,
                                src_port: c.local_port,
                                dst_port: c.peer_port,
                                seq: c.snd_nxt,
                                ack: c.rcv_nxt,
                                flags: TCP_RST | TCP_ACK,
                                window: 0,
                                mss: None,
                                payload: Vec::new(),
                            });
                            remove = true;
                        }
                    } else if age_rx > 5000 {
                        remove = true;
                    }
                }
                ConnState::Closing => {
                    if age_rx > 1200 {
                        remove = true;
                    }
                }
            }

            if remove {
                let removed_id = srv.conns.remove(i).id;
                srv.ready_requests.retain(|r| r.conn_id != removed_id);
            } else {
                i += 1;
            }
        }
    }

    send_tx_actions(actions);
}
