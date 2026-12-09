//! Low-latency UDP video stream (`ORVF`) and instant input/feedback (`ORVE`)
//! channel for bare-metal Phone Mirroring.
//!
//! Avoids per-frame TCP handshakes and polling intervals while keeping all large
//! reassembly buffers heap-allocated so stack and static BSS stay small.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use super::proto;
use crate::memory::SpinLock;
use crate::timer;

pub const DEFAULT_UDP_PORT: u16 = 18443;
pub const DISCOVERY_PORT: u16 = 18444;
pub const INVITE_KIND_OPEN: u8 = 1;
pub const INVITE_KIND_CANCEL: u8 = 2;
pub const REPLY_SHOWN: u8 = 1;
pub const REPLY_DECLINED: u8 = 2;
pub const REPLY_ACCEPTED: u8 = 3;
pub const CHUNK_STRIDE: usize = 1360;
const MAX_CHUNKS: usize = 128;
const MAX_FRAME_BYTES: usize = CHUNK_STRIDE * MAX_CHUNKS;
const MAX_APP_NAME_BYTES: usize = 64;
const MAGIC_VF: [u8; 4] = *b"ORVF";
const MAGIC_VE: [u8; 4] = *b"ORVE";
const MAGIC_VD: [u8; 4] = *b"ORVD";
const MAGIC_VP: [u8; 4] = *b"ORVP";
const MAGIC_VR: [u8; 4] = *b"ORVR";
const VF_HEADER_LEN: usize = 28;
const VE_HEADER_LEN: usize = 16;
const VD_HEADER_LEN: usize = 30;
const FEEDBACK_INTERVAL_MS: u64 = 750;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static HAS_PEER: AtomicBool = AtomicBool::new(false);
static PENDING_WORK: AtomicBool = AtomicBool::new(false);
static DISCOVERY_ACTIVE: AtomicBool = AtomicBool::new(false);
static DISCOVERY_PENDING: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
pub struct PhoneUdpMeta {
    pub in_home: bool,
    pub can_control: bool,
    pub proj_active: bool,
    pub charging: bool,
    pub battery: i32,
    pub phone_w: u32,
    pub phone_h: u32,
    pub app_name: String,
    pub ack_event_id: u32,
    pub last_rx_ms: u64,
}

impl Default for PhoneUdpMeta {
    fn default() -> Self {
        Self {
            in_home: true,
            can_control: true,
            proj_active: false,
            charging: false,
            battery: -1,
            phone_w: 1080,
            phone_h: 2400,
            app_name: String::from("OrbytLauncher"),
            ack_event_id: 0,
            last_rx_ms: 0,
        }
    }
}

pub struct PhoneUdpUpdate {
    pub frame_id: Option<u32>,
    pub jpeg: Option<Vec<u8>>,
    pub meta: PhoneUdpMeta,
}

struct ReassemblySlot {
    frame_id: u32,
    chunk_cnt: u16,
    received: u16,
    total_len: usize,
    last_chunk_seen: bool,
    seen: [u64; 2],
    last_touch_ms: u64,
    data: Vec<u8>,
}

impl ReassemblySlot {
    const fn empty() -> Self {
        Self {
            frame_id: 0,
            chunk_cnt: 0,
            received: 0,
            total_len: 0,
            last_chunk_seen: false,
            seen: [0; 2],
            last_touch_ms: 0,
            data: Vec::new(),
        }
    }

    fn reset(&mut self, frame_id: u32, chunk_cnt: u16, now_ms: u64) {
        self.frame_id = frame_id;
        self.chunk_cnt = chunk_cnt;
        self.received = 0;
        self.total_len = 0;
        self.last_chunk_seen = false;
        self.seen = [0; 2];
        self.last_touch_ms = now_ms;
        if self.data.len() < MAX_FRAME_BYTES {
            self.data.resize(MAX_FRAME_BYTES, 0);
        }
    }

    fn release(&mut self) {
        self.frame_id = 0;
        self.chunk_cnt = 0;
        self.received = 0;
        self.total_len = 0;
        self.last_chunk_seen = false;
        self.seen = [0; 2];
        self.last_touch_ms = 0;
        self.data = Vec::new();
    }
}

struct PhoneUdpState {
    listen_port: u16,
    auth_hash: u32,
    peer: Option<([u8; 6], [u8; 4], u16)>,
    target_w: u16,
    target_h: u16,
    last_feedback_tx_ms: u64,
    latest_published_id: u32,
    slots: [ReassemblySlot; 2],
    ready_frame: Option<(u32, Vec<u8>)>,
    meta: PhoneUdpMeta,
    meta_dirty: bool,
}

impl PhoneUdpState {
    fn new() -> Self {
        Self {
            listen_port: DEFAULT_UDP_PORT,
            auth_hash: 0,
            peer: None,
            target_w: 252,
            target_h: 558,
            last_feedback_tx_ms: 0,
            latest_published_id: 0,
            slots: [ReassemblySlot::empty(), ReassemblySlot::empty()],
            ready_frame: None,
            meta: PhoneUdpMeta::default(),
            meta_dirty: false,
        }
    }
}

static STATE: SpinLock<Option<PhoneUdpState>> = SpinLock::new(None);

/// Computes the 32-bit FNV-1a authentication hash of `"{sid}:{tok}"`.
#[inline]
pub fn compute_auth_hash(sid: &str, tok: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in sid.as_bytes() {
        h = (h ^ (b as u32)).wrapping_mul(0x0100_0193);
    }
    h = (h ^ (b':' as u32)).wrapping_mul(0x0100_0193);
    for &b in tok.as_bytes() {
        h = (h ^ (b as u32)).wrapping_mul(0x0100_0193);
    }
    h
}

#[inline]
fn is_older_frame(candidate: u32, latest: u32) -> bool {
    latest != 0 && (candidate == latest || candidate.wrapping_sub(latest) >= 0x8000_0000)
}

#[inline]
fn is_newer_seq(candidate: u32, current: u32) -> bool {
    candidate != 0 && candidate != current && candidate.wrapping_sub(current) < 0x8000_0000
}

fn build_ve_packet(
    auth_hash: u32,
    event_id: u32,
    target_w: u16,
    target_h: u16,
    json_payload: &[u8],
) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(VE_HEADER_LEN + json_payload.len());
    pkt.extend_from_slice(&MAGIC_VE);
    pkt.extend_from_slice(&auth_hash.to_be_bytes());
    pkt.extend_from_slice(&event_id.to_be_bytes());
    pkt.extend_from_slice(&target_w.to_be_bytes());
    pkt.extend_from_slice(&target_h.to_be_bytes());
    pkt.extend_from_slice(json_payload);
    pkt
}

pub fn start(port: u16, auth_hash: u32) {
    let mut guard = STATE.lock();
    let st = guard.get_or_insert_with(PhoneUdpState::new);
    st.listen_port = port;
    st.auth_hash = auth_hash;
    st.peer = None;
    st.last_feedback_tx_ms = 0;
    st.latest_published_id = 0;
    st.slots[0].release();
    st.slots[1].release();
    st.ready_frame = None;
    st.meta = PhoneUdpMeta::default();
    st.meta_dirty = false;
    HAS_PEER.store(false, Ordering::Release);
    PENDING_WORK.store(false, Ordering::Release);
    ACTIVE.store(true, Ordering::Release);
}

pub fn set_auth(auth_hash: u32) {
    let mut guard = STATE.lock();
    if let Some(ref mut st) = *guard {
        st.auth_hash = auth_hash;
        st.peer = None;
        st.last_feedback_tx_ms = 0;
        st.latest_published_id = 0;
        st.slots[0].release();
        st.slots[1].release();
        st.ready_frame = None;
        st.meta = PhoneUdpMeta::default();
        st.meta_dirty = false;
        HAS_PEER.store(false, Ordering::Release);
        PENDING_WORK.store(false, Ordering::Release);
    }
}

pub fn stop() {
    ACTIVE.store(false, Ordering::Release);
    HAS_PEER.store(false, Ordering::Release);
    PENDING_WORK.store(false, Ordering::Release);
    let mut guard = STATE.lock();
    if let Some(ref mut st) = *guard {
        st.peer = None;
        st.slots[0].release();
        st.slots[1].release();
        st.ready_frame = None;
    }
    *guard = None;
}

#[inline]
pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

#[inline]
pub fn has_peer() -> bool {
    HAS_PEER.load(Ordering::Acquire)
}

#[inline]
pub fn has_pending_work() -> bool {
    PENDING_WORK.load(Ordering::Acquire)
}

pub fn set_target_size(w: u16, h: u16) {
    let mut guard = STATE.lock();
    if let Some(ref mut st) = *guard {
        st.target_w = w.clamp(120, 1080);
        st.target_h = h.clamp(180, 1920);
    }
}

/// Sends an immediate keepalive/resize `ORVE` packet (`event_id = 0`) to the active phone peer.
pub fn send_feedback_now() -> bool {
    let tx_info = {
        let mut guard = STATE.lock();
        let Some(ref mut st) = *guard else {
            return false;
        };
        let Some(peer) = st.peer else {
            return false;
        };
        st.last_feedback_tx_ms = timer::uptime_ms();
        let pkt = build_ve_packet(st.auth_hash, 0, st.target_w, st.target_h, &[]);
        (peer, st.listen_port, pkt)
    };
    let ((dst_mac, dst_ip, dst_port), src_port, pkt) = tx_info;
    proto::send_udp_to_mac(dst_mac, dst_ip, src_port, dst_port, &pkt)
}

/// Sends an input/navigation event immediately over UDP (`ORVE`) to the phone peer.
pub fn send_event(event_id: u32, json_payload: &[u8]) -> bool {
    if VE_HEADER_LEN + json_payload.len() > 1450 {
        return false;
    }
    let tx_info = {
        let mut guard = STATE.lock();
        let Some(ref mut st) = *guard else {
            return false;
        };
        let Some(peer) = st.peer else {
            return false;
        };
        st.last_feedback_tx_ms = timer::uptime_ms();
        let pkt = build_ve_packet(st.auth_hash, event_id, st.target_w, st.target_h, json_payload);
        (peer, st.listen_port, pkt)
    };
    let ((dst_mac, dst_ip, dst_port), src_port, pkt) = tx_info;
    proto::send_udp_to_mac(dst_mac, dst_ip, src_port, dst_port, &pkt)
}

pub fn take_update() -> Option<PhoneUdpUpdate> {
    PENDING_WORK.store(false, Ordering::Release);
    let mut guard = STATE.lock();
    let st = guard.as_mut()?;
    let frame = st.ready_frame.take();
    if frame.is_none() && !st.meta_dirty {
        return None;
    }
    st.meta_dirty = false;
    let (frame_id, jpeg) = match frame {
        Some((fid, bytes)) => (Some(fid), Some(bytes)),
        None => (None, None),
    };
    Some(PhoneUdpUpdate {
        frame_id,
        jpeg,
        meta: st.meta.clone(),
    })
}

/// Handles one raw incoming UDP segment (starting at the 8-byte UDP header) on RX poll.
pub fn handle_udp_rx(src_eth: [u8; 6], src_ip: [u8; 4], udp_seg: &[u8]) {
    if !is_active() || udp_seg.len() < 8 {
        return;
    }
    let src_port = u16::from_be_bytes([udp_seg[0], udp_seg[1]]);
    let dst_port = u16::from_be_bytes([udp_seg[2], udp_seg[3]]);
    let udp_len = u16::from_be_bytes([udp_seg[4], udp_seg[5]]) as usize;
    if src_port == 0 || udp_len < 8 + VF_HEADER_LEN || udp_len > udp_seg.len() {
        return;
    }
    let payload = &udp_seg[8..udp_len];
    if payload[0..4] != MAGIC_VF {
        return;
    }
    let auth_hash = u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]);
    let frame_id = u32::from_be_bytes([payload[8], payload[9], payload[10], payload[11]]);
    let chunk_idx = u16::from_be_bytes([payload[12], payload[13]]);
    let chunk_cnt = u16::from_be_bytes([payload[14], payload[15]]);
    let phone_w = u16::from_be_bytes([payload[16], payload[17]]) as u32;
    let phone_h = u16::from_be_bytes([payload[18], payload[19]]) as u32;
    let flags = payload[20];
    let battery = (payload[21] as i8) as i32;
    let ack_event_id = u32::from_be_bytes([payload[22], payload[23], payload[24], payload[25]]);
    let app_name_len = u16::from_be_bytes([payload[26], payload[27]]) as usize;

    if app_name_len > MAX_APP_NAME_BYTES || VF_HEADER_LEN + app_name_len > payload.len() {
        return;
    }

    let now = timer::uptime_ms();
    let feedback_tx = {
        let mut guard = STATE.lock();
        let Some(ref mut st) = *guard else {
            return;
        };
        if dst_port != st.listen_port || auth_hash != st.auth_hash {
            return;
        }

        let was_first_peer = st.peer.is_none();
        st.peer = Some((src_eth, src_ip, src_port));
        HAS_PEER.store(true, Ordering::Release);

        let allow_meta = frame_id == 0 || !is_older_frame(frame_id, st.latest_published_id);
        let mut meta_changed = was_first_peer || frame_id == 0;

        if allow_meta {
            let new_home = (flags & 0x01) != 0;
            let new_ctrl = (flags & 0x02) != 0;
            let new_proj = (flags & 0x04) != 0;
            let new_chg = (flags & 0x08) != 0;
            let clamped_pw = phone_w.clamp(240, 4096);
            let clamped_ph = phone_h.clamp(240, 4096);

            if st.meta.in_home != new_home
                || st.meta.can_control != new_ctrl
                || st.meta.proj_active != new_proj
                || st.meta.charging != new_chg
                || st.meta.battery != battery
                || st.meta.phone_w != clamped_pw
                || st.meta.phone_h != clamped_ph
            {
                meta_changed = true;
            }

            if app_name_len > 0 && (chunk_idx == 0 || chunk_cnt == 0) {
                if let Ok(app_s) = core::str::from_utf8(&payload[VF_HEADER_LEN..VF_HEADER_LEN + app_name_len]) {
                    if st.meta.app_name != app_s {
                        st.meta.app_name.clear();
                        st.meta.app_name.push_str(app_s);
                        meta_changed = true;
                    }
                }
            }

            st.meta.in_home = new_home;
            st.meta.can_control = new_ctrl;
            st.meta.proj_active = new_proj;
            st.meta.charging = new_chg;
            st.meta.battery = battery;
            st.meta.phone_w = clamped_pw;
            st.meta.phone_h = clamped_ph;
        }
        if is_newer_seq(ack_event_id, st.meta.ack_event_id) {
            st.meta.ack_event_id = ack_event_id;
            meta_changed = true;
        }

        st.meta.last_rx_ms = now;
        if meta_changed {
            st.meta_dirty = true;
            PENDING_WORK.store(true, Ordering::Release);
        }

        if frame_id > 0
            && chunk_cnt >= 1
            && (chunk_cnt as usize) <= MAX_CHUNKS
            && chunk_idx < chunk_cnt
            && !is_older_frame(frame_id, st.latest_published_id)
        {
            let chunk_bytes = &payload[VF_HEADER_LEN + app_name_len..];
            let is_last = chunk_idx + 1 == chunk_cnt;
            let valid_len = if is_last {
                !chunk_bytes.is_empty() && chunk_bytes.len() <= CHUNK_STRIDE
            } else {
                chunk_bytes.len() == CHUNK_STRIDE
            };

            if valid_len {
                let slot_idx = if st.slots[0].frame_id == frame_id && st.slots[0].chunk_cnt == chunk_cnt {
                    0
                } else if st.slots[1].frame_id == frame_id && st.slots[1].chunk_cnt == chunk_cnt {
                    1
                } else if st.slots[0].frame_id == 0 {
                    st.slots[0].reset(frame_id, chunk_cnt, now);
                    0
                } else if st.slots[1].frame_id == 0 {
                    st.slots[1].reset(frame_id, chunk_cnt, now);
                    1
                } else if is_older_frame(st.slots[0].frame_id, st.slots[1].frame_id)
                    || st.slots[0].last_touch_ms <= st.slots[1].last_touch_ms
                {
                    st.slots[0].reset(frame_id, chunk_cnt, now);
                    0
                } else {
                    st.slots[1].reset(frame_id, chunk_cnt, now);
                    1
                };

                let slot = &mut st.slots[slot_idx];
                slot.last_touch_ms = now;
                let word = (chunk_idx as usize) / 64;
                let bit = 1u64 << ((chunk_idx as usize) % 64);
                if (slot.seen[word] & bit) == 0 {
                    let off = (chunk_idx as usize) * CHUNK_STRIDE;
                    slot.data[off..off + chunk_bytes.len()].copy_from_slice(chunk_bytes);
                    slot.seen[word] |= bit;
                    slot.received += 1;
                    if is_last {
                        slot.total_len = off + chunk_bytes.len();
                        slot.last_chunk_seen = true;
                    }
                    if slot.received == slot.chunk_cnt && slot.last_chunk_seen {
                        let completed = slot.data[..slot.total_len].to_vec();
                        slot.frame_id = 0;
                        slot.received = 0;
                        st.ready_frame = Some((frame_id, completed));
                        st.latest_published_id = frame_id;
                        PENDING_WORK.store(true, Ordering::Release);
                    }
                }
            }
        }

        if was_first_peer
            || frame_id == 0
            || now.saturating_sub(st.last_feedback_tx_ms) >= FEEDBACK_INTERVAL_MS
        {
            st.last_feedback_tx_ms = now;
            let pkt = build_ve_packet(st.auth_hash, 0, st.target_w, st.target_h, &[]);
            Some((src_eth, src_ip, src_port, st.listen_port, pkt))
        } else {
            None
        }
    };

    if let Some((dst_mac, dst_ip, dst_port, local_port, pkt)) = feedback_tx {
        let _ = proto::send_udp_to_mac(dst_mac, dst_ip, local_port, dst_port, &pkt);
    }
}

// -----------------------------------------------------------------------------
// Continuity Discovery (UDP 18444: ORVD / ORVP / ORVR)
// -----------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct DiscoveredPhone {
    pub device_name: String,
    pub status: u8,
    pub invite_id: u32,
    pub last_seen_ms: u64,
    pub accessibility_active: bool,
}

struct DiscoveryState {
    account_tag: u64,
    known_phone: Option<([u8; 6], [u8; 4], u16, DiscoveredPhone)>,
    active_invite_pkt: Option<Vec<u8>>,
}

static DISC_STATE: SpinLock<Option<DiscoveryState>> = SpinLock::new(None);

fn truncate_utf8(s: &str, max_bytes: usize) -> &[u8] {
    let b = s.as_bytes();
    if b.len() <= max_bytes {
        return b;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &b[..end]
}

/// Symmetric XOR token mask derived from `account_tag` and session ID (`sid`).
pub fn mask_token(tok: &[u8], account_tag: u64, sid: &[u8]) -> Vec<u8> {
    let mut sid_hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in sid {
        sid_hash ^= b as u64;
        sid_hash = sid_hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let mut out = Vec::with_capacity(tok.len());
    for (i, &byte) in tok.iter().enumerate() {
        let mut z = account_tag ^ sid_hash ^ ((i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        out.push(byte ^ (z as u8));
    }
    out
}

pub fn set_discovery_account(account_tag: Option<u64>) {
    match account_tag {
        Some(tag) => {
            let mut guard = DISC_STATE.lock();
            if let Some(ref st) = *guard {
                if st.account_tag == tag {
                    DISCOVERY_ACTIVE.store(true, Ordering::Release);
                    return;
                }
            }
            *guard = Some(DiscoveryState {
                account_tag: tag,
                known_phone: None,
                active_invite_pkt: None,
            });
            DISCOVERY_PENDING.store(false, Ordering::Release);
            DISCOVERY_ACTIVE.store(true, Ordering::Release);
        }
        None => {
            DISCOVERY_ACTIVE.store(false, Ordering::Release);
            DISCOVERY_PENDING.store(false, Ordering::Release);
            *DISC_STATE.lock() = None;
        }
    }
}

#[inline]
pub fn discovery_is_active() -> bool {
    DISCOVERY_ACTIVE.load(Ordering::Acquire)
}

#[inline]
pub fn discovery_has_update() -> bool {
    DISCOVERY_PENDING.load(Ordering::Acquire)
}

pub fn peek_discovered_phone() -> Option<DiscoveredPhone> {
    let guard = DISC_STATE.lock();
    guard
        .as_ref()
        .and_then(|st| st.known_phone.as_ref().map(|x| x.3.clone()))
}

pub fn take_discovered_phone() -> Option<DiscoveredPhone> {
    if !DISCOVERY_PENDING.swap(false, Ordering::AcqRel) {
        return None;
    }
    let guard = DISC_STATE.lock();
    guard
        .as_ref()
        .and_then(|st| st.known_phone.as_ref().map(|x| x.3.clone()))
}

#[allow(clippy::too_many_arguments)]
pub fn build_discovery_packet(
    account_tag: u64,
    kind: u8,
    invite_id: u32,
    http_port: u16,
    udp_port: u16,
    host_ip: [u8; 4],
    sid: &str,
    tok: &str,
    pc_name: &str,
    user_name: &str,
) -> Vec<u8> {
    let sid_b = truncate_utf8(sid, 16);
    let tok_raw = truncate_utf8(tok, 32);
    let tok_b = mask_token(tok_raw, account_tag, sid_b);
    let pc_b = truncate_utf8(pc_name, 48);
    let user_b = truncate_utf8(user_name, 48);

    let mut pkt = Vec::with_capacity(
        VD_HEADER_LEN + sid_b.len() + tok_b.len() + pc_b.len() + user_b.len(),
    );
    pkt.extend_from_slice(&MAGIC_VD);
    pkt.push(1);
    pkt.push(kind);
    pkt.extend_from_slice(&http_port.to_be_bytes());
    pkt.extend_from_slice(&udp_port.to_be_bytes());
    pkt.extend_from_slice(&account_tag.to_be_bytes());
    pkt.extend_from_slice(&invite_id.to_be_bytes());
    pkt.extend_from_slice(&host_ip);
    pkt.push(sid_b.len() as u8);
    pkt.push(tok_b.len() as u8);
    pkt.push(pc_b.len() as u8);
    pkt.push(user_b.len() as u8);
    pkt.extend_from_slice(sid_b);
    pkt.extend_from_slice(&tok_b);
    pkt.extend_from_slice(pc_b);
    pkt.extend_from_slice(user_b);
    pkt
}

pub fn set_active_invite(pkt: Option<Vec<u8>>) {
    let mut guard = DISC_STATE.lock();
    if let Some(ref mut st) = *guard {
        st.active_invite_pkt = pkt;
    }
}

pub fn broadcast_discovery_packet(pkt: &[u8]) {
    let unicast = {
        let now = timer::uptime_ms();
        let guard = DISC_STATE.lock();
        guard.as_ref().and_then(|st| {
            st.known_phone.as_ref().and_then(|&(mac, ip, port, ref dp)| {
                if now.saturating_sub(dp.last_seen_ms) < 60_000 {
                    Some((mac, ip, port))
                } else {
                    None
                }
            })
        })
    };

    if let Some((dst_mac, dst_ip, dst_port)) = unicast {
        let _ = proto::send_udp_to_mac(dst_mac, dst_ip, DISCOVERY_PORT, dst_port, pkt);
    }

    let cfg = proto::net_config();
    if cfg.ip != [0; 4] {
        let subnet_bcast = [
            cfg.ip[0] | !cfg.mask[0],
            cfg.ip[1] | !cfg.mask[1],
            cfg.ip[2] | !cfg.mask[2],
            cfg.ip[3] | !cfg.mask[3],
        ];
        let _ = proto::send_raw_udp_broadcast(
            cfg.ip,
            subnet_bcast,
            DISCOVERY_PORT,
            DISCOVERY_PORT,
            pkt,
        );
        if subnet_bcast != [255, 255, 255, 255] {
            let _ = proto::send_raw_udp_broadcast(
                cfg.ip,
                [255, 255, 255, 255],
                DISCOVERY_PORT,
                DISCOVERY_PORT,
                pkt,
            );
        }
    }
}

pub fn handle_discovery_rx(src_eth: [u8; 6], src_ip: [u8; 4], udp_seg: &[u8]) {
    if !discovery_is_active() || udp_seg.len() < 8 {
        return;
    }
    let src_port = u16::from_be_bytes([udp_seg[0], udp_seg[1]]);
    let dst_port = u16::from_be_bytes([udp_seg[2], udp_seg[3]]);
    let udp_len = u16::from_be_bytes([udp_seg[4], udp_seg[5]]) as usize;
    if dst_port != DISCOVERY_PORT || udp_len < 8 + 17 || udp_len > udp_seg.len() {
        return;
    }
    let payload = &udp_seg[8..udp_len];
    let now = timer::uptime_ms();

    let mut auto_reply: Option<([u8; 6], [u8; 4], u16, Vec<u8>)> = None;

    if payload[0..4] == MAGIC_VP && payload[4] == 1 {
        let flags = payload[5];
        let reply_port = u16::from_be_bytes([payload[6], payload[7]]);
        let account_tag = u64::from_be_bytes([
            payload[8],
            payload[9],
            payload[10],
            payload[11],
            payload[12],
            payload[13],
            payload[14],
            payload[15],
        ]);
        let dev_len = payload[16] as usize;
        if dev_len > 48 || 17 + dev_len > payload.len() {
            return;
        }
        let dev_name = core::str::from_utf8(&payload[17..17 + dev_len])
            .unwrap_or("Android")
            .trim();
        let clean_name = if dev_name.is_empty() {
            String::from("Android")
        } else {
            String::from(dev_name)
        };
        let tx_port = if reply_port > 0 {
            reply_port
        } else if src_port > 0 {
            src_port
        } else {
            DISCOVERY_PORT
        };
        let a11y_active = (flags & 0x01) != 0;
        let already_paired = (flags & 0x02) != 0;

        let mut guard = DISC_STATE.lock();
        let Some(ref mut st) = *guard else {
            return;
        };
        if st.account_tag != account_tag {
            return;
        }

        let (prev_status, prev_inv) = match st.known_phone {
            Some((_, _, _, ref prev)) if prev.device_name == clean_name => {
                (prev.status, prev.invite_id)
            }
            _ => (0, 0),
        };
        st.known_phone = Some((
            src_eth,
            src_ip,
            tx_port,
            DiscoveredPhone {
                device_name: clean_name,
                status: prev_status,
                invite_id: prev_inv,
                last_seen_ms: now,
                accessibility_active: a11y_active,
            },
        ));
        DISCOVERY_PENDING.store(true, Ordering::Release);

        if !already_paired {
            if let Some(ref pkt) = st.active_invite_pkt {
                auto_reply = Some((src_eth, src_ip, tx_port, pkt.clone()));
            }
        }
    } else if payload[0..4] == MAGIC_VR && payload.len() >= 19 && payload[4] == 1 {
        let status = payload[5];
        let invite_id = u32::from_be_bytes([payload[6], payload[7], payload[8], payload[9]]);
        let account_tag = u64::from_be_bytes([
            payload[10],
            payload[11],
            payload[12],
            payload[13],
            payload[14],
            payload[15],
            payload[16],
            payload[17],
        ]);
        let dev_len = payload[18] as usize;
        if dev_len > 48 || 19 + dev_len > payload.len() {
            return;
        }
        let dev_name = core::str::from_utf8(&payload[19..19 + dev_len])
            .unwrap_or("Android")
            .trim();
        let clean_name = if dev_name.is_empty() {
            String::from("Android")
        } else {
            String::from(dev_name)
        };

        let mut guard = DISC_STATE.lock();
        let Some(ref mut st) = *guard else {
            return;
        };
        if st.account_tag != account_tag {
            return;
        }

        let tx_port = st.known_phone.as_ref().map(|x| x.2).unwrap_or(DISCOVERY_PORT);
        let prev_a11y = st
            .known_phone
            .as_ref()
            .map(|x| x.3.accessibility_active)
            .unwrap_or(false);
        st.known_phone = Some((
            src_eth,
            src_ip,
            tx_port,
            DiscoveredPhone {
                device_name: clean_name,
                status,
                invite_id,
                last_seen_ms: now,
                accessibility_active: prev_a11y,
            },
        ));
        if status == REPLY_DECLINED || status == REPLY_ACCEPTED {
            st.active_invite_pkt = None;
        }
        DISCOVERY_PENDING.store(true, Ordering::Release);
    }

    if let Some((dst_mac, dst_ip, dst_port, pkt)) = auto_reply {
        let _ = proto::send_udp_to_mac(dst_mac, dst_ip, DISCOVERY_PORT, dst_port, &pkt);
    }
}
