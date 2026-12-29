//! `Phone Mirroring`: vinculación directa por QR con OrbytLauncher en Android
//! usando el servidor TCP/HTTP bare-metal integrado en OrbytOS (sin puente en el host).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::glyphs;
use orbyt_gfx::icons::draw_phone_mirror_icon;
use orbyt_gfx::shapes::{
    draw_soft_shadow, fill_circle_aa, fill_rounded_rect, isqrt_u64, stroke_rounded_rect,
};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::io;
use orbyt_kernel::net::{self, http_server, phone_udp, url_encode};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::timer;

use crate::account;
use crate::apps::{AppAction, AppContext};
use crate::prefs;
use crate::qr::{self, QrCode};
use crate::theme::{Theme, ThemeMode};

const LISTEN_PORT: u16 = 18442;
const PHONE_TIMEOUT_MS: u64 = 6000;
const MAX_PENDING_EVENTS: usize = 48;
const UDP_EVENT_RETRY_MS: u64 = 45;
const INVITE_REBROADCAST_MS: u64 = 1200;
const INVITE_TIMEOUT_MS: u64 = 45_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MirrorTickResult {
    None,
    FrameOnly(Rect),
    Full,
}

pub struct PhoneMirrorApp {
    sid: String,
    tok: String,
    host_ip: String,
    port: u16,
    qr_text: String,
    qr: Option<QrCode>,
    server_online: bool,
    is_nat_ip: bool,
    net_err: String,
    session_nonce: u64,

    paired: bool,
    connected: bool,
    device_name: String,
    in_home: bool,
    can_control: bool,
    proj_active: bool,
    current_app: String,
    battery: i32,
    charging: bool,
    phone_w: u32,
    phone_h: u32,
    frame_seq: u32,
    frame_rgba: Option<(u32, u32, Vec<u8>)>,
    scaled_cache: RefCell<Option<(u32, i32, i32, Vec<u8>)>>,

    pending_events: Vec<String>,
    next_event_id: u32,
    unacked_udp_events: Vec<(u32, String, u64, u8)>,
    last_sent_target: Cell<(u16, u16)>,
    last_phone_rx_ms: u64,

    last_screen_rect: Cell<Rect>,
    last_nav_rects: Cell<[Rect; 4]>,
    last_disconnect_rect: Cell<Rect>,
    last_regen_rect: Cell<Rect>,
    last_dhcp_rect: Cell<Rect>,
    last_invite_btn_rect: Cell<Rect>,
    last_mode_toggle_rect: Cell<Rect>,

    invite_id: u32,
    invite_active: bool,
    invite_started_ms: u64,
    last_invite_tx_ms: u64,
    show_qr_mode: bool,
    last_account_tag: Option<u64>,
    discovered_phone: Option<phone_udp::DiscoveredPhone>,

    dragging: bool,
    drag_start: (i32, i32),
    drag_cur: (i32, i32),
    drag_start_ms: u64,
    touch_ripple: Option<(i32, i32, u64)>,
    status_toast: Option<(String, u64)>,
}

impl Drop for PhoneMirrorApp {
    fn drop(&mut self) {
        if !self.paired && self.invite_active {
            self.cancel_continuity_invite();
        } else {
            phone_udp::set_active_invite(None);
        }
        phone_udp::stop();
        http_server::stop();
    }
}

impl PhoneMirrorApp {
    pub fn new() -> Self {
        let acc_tag = account::continuity_account_tag();
        phone_udp::set_discovery_account(acc_tag);
        let mut app = Self {
            sid: String::new(),
            tok: String::new(),
            host_ip: String::new(),
            port: LISTEN_PORT,
            qr_text: String::new(),
            qr: None,
            server_online: false,
            is_nat_ip: false,
            net_err: String::new(),
            session_nonce: 1,
            paired: false,
            connected: false,
            device_name: String::from("Android"),
            in_home: true,
            can_control: true,
            proj_active: false,
            current_app: String::from("OrbytLauncher"),
            battery: -1,
            charging: false,
            phone_w: 1080,
            phone_h: 2400,
            frame_seq: 0,
            frame_rgba: None,
            scaled_cache: RefCell::new(None),
            pending_events: Vec::new(),
            next_event_id: 1,
            unacked_udp_events: Vec::new(),
            last_sent_target: Cell::new((0, 0)),
            last_phone_rx_ms: 0,
            last_screen_rect: Cell::new(Rect::new(0, 0, 0, 0)),
            last_nav_rects: Cell::new([Rect::new(0, 0, 0, 0); 4]),
            last_disconnect_rect: Cell::new(Rect::new(0, 0, 0, 0)),
            last_regen_rect: Cell::new(Rect::new(0, 0, 0, 0)),
            last_dhcp_rect: Cell::new(Rect::new(0, 0, 0, 0)),
            last_invite_btn_rect: Cell::new(Rect::new(0, 0, 0, 0)),
            last_mode_toggle_rect: Cell::new(Rect::new(0, 0, 0, 0)),
            invite_id: 1,
            invite_active: false,
            invite_started_ms: 0,
            last_invite_tx_ms: 0,
            show_qr_mode: false,
            last_account_tag: acc_tag,
            discovered_phone: phone_udp::peek_discovered_phone(),
            dragging: false,
            drag_start: (0, 0),
            drag_cur: (0, 0),
            drag_start_ms: 0,
            touch_ripple: None,
            status_toast: None,
        };
        app.ensure_server_ready();
        app
    }

    pub fn is_active(&self) -> bool {
        self.touch_ripple.is_some() || (!self.paired && self.invite_active)
    }

    fn show_toast(&mut self, msg: &str) {
        self.status_toast = Some((String::from(msg), timer::uptime_ms()));
    }

    fn start_continuity_invite(&mut self) {
        if !self.server_online || self.paired || self.is_nat_ip {
            return;
        }
        let Some(tag) = account::continuity_account_tag() else {
            return;
        };
        phone_udp::set_discovery_account(Some(tag));
        self.last_account_tag = Some(tag);
        let mut next_id = (self.next_entropy() as u32) & 0x7FFF_FFFF;
        if next_id == 0 || next_id == self.invite_id {
            next_id = self.invite_id.wrapping_add(1).max(1);
        }
        self.invite_id = next_id;
        let ip = net::guest_ip();
        if ip == [0, 0, 0, 0] {
            return;
        }
        let pc_name = prefs::snapshot().computer_name;
        let clean_pc = if pc_name.trim().is_empty() {
            "OrbytOS"
        } else {
            pc_name.trim()
        };
        let user_name = account::continuity_user_name();
        let pkt = phone_udp::build_discovery_packet(
            tag,
            phone_udp::INVITE_KIND_OPEN,
            self.invite_id,
            self.port,
            phone_udp::DEFAULT_UDP_PORT,
            ip,
            &self.sid,
            &self.tok,
            clean_pc,
            &user_name,
        );
        phone_udp::set_active_invite(Some(pkt.clone()));
        phone_udp::broadcast_discovery_packet(&pkt);
        let now = timer::uptime_ms();
        self.invite_active = true;
        self.invite_started_ms = now;
        self.last_invite_tx_ms = now;
        if let Some(ref mut dp) = self.discovered_phone {
            if dp.status == phone_udp::REPLY_DECLINED {
                dp.status = 0;
            }
        }
    }

    fn cancel_continuity_invite(&mut self) {
        self.invite_active = false;
        phone_udp::set_active_invite(None);
        if let Some(tag) = self.last_account_tag {
            let ip = net::guest_ip();
            let pkt = phone_udp::build_discovery_packet(
                tag,
                phone_udp::INVITE_KIND_CANCEL,
                self.invite_id,
                self.port,
                phone_udp::DEFAULT_UDP_PORT,
                ip,
                &self.sid,
                "",
                "OrbytOS",
                "",
            );
            phone_udp::broadcast_discovery_packet(&pkt);
        }
    }

    fn ensure_server_ready(&mut self) {
        if !prefs::is_network_allowed() {
            self.cancel_continuity_invite();
            phone_udp::stop();
            http_server::stop();
            self.server_online = false;
            self.net_err = String::from("Red desactivada en Ajustes del Sistema");
            return;
        }
        if !net::is_ready() {
            self.cancel_continuity_invite();
            phone_udp::stop();
            http_server::stop();
            self.server_online = false;
            self.net_err = String::from("Adaptador de red no detectado");
            return;
        }
        if !net::dhcp_acquired() && net::e1000::link_up() {
            let _ = net::dhcp_acquire(2000);
        }
        http_server::start(LISTEN_PORT);
        net::send_gratuitous_arp();
        self.server_online = true;
        self.net_err.clear();
        self.rotate_session_inner(true);
    }

    fn renew_dhcp_and_qr(&mut self) {
        if !prefs::is_network_allowed() {
            self.net_err = String::from("Activa la red en Ajustes primero");
            return;
        }
        if !net::is_ready() {
            self.net_err = String::from("Adaptador Ethernet no inicializado");
            return;
        }
        if net::dhcp_acquire(2500).is_some() {
            self.net_err.clear();
            self.show_toast("IP renovada por DHCP");
        } else {
            net::send_gratuitous_arp();
            self.show_toast("Sin respuesta DHCP del router");
        }
        if !self.server_online {
            http_server::start(LISTEN_PORT);
            self.server_online = true;
        }
        self.rotate_session();
    }

    fn next_entropy(&mut self) -> u64 {
        self.session_nonce = self.session_nonce.wrapping_add(1);
        let mac = net::e1000::mac_addr();
        let mac_u = ((mac[0] as u64) << 40)
            | ((mac[1] as u64) << 32)
            | ((mac[2] as u64) << 24)
            | ((mac[3] as u64) << 16)
            | ((mac[4] as u64) << 8)
            | (mac[5] as u64);
        let mut x = io::rdtsc()
            ^ timer::ticks().wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ mac_u
            ^ self.session_nonce.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x ^= x >> 30;
        x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x ^= x >> 27;
        x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    }

    fn rotate_session(&mut self) {
        self.rotate_session_inner(false);
    }

    fn rotate_session_inner(&mut self, auto_invite: bool) {
        const ALNUM: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
        const HEX: &[u8] = b"0123456789abcdef";

        let r1 = self.next_entropy();
        let r2 = self.next_entropy();

        let mut sid = String::with_capacity(6);
        for i in 0..6 {
            let idx = ((r1 >> (i * 5)) & 31) as usize;
            sid.push(ALNUM[idx] as char);
        }

        let mut tok = String::with_capacity(16);
        for i in 0..16 {
            let nibble = ((r2 >> (i * 4)) & 0xF) as usize;
            tok.push(HEX[nibble] as char);
        }

        let ip = net::guest_ip();
        self.sid = sid;
        self.tok = tok;
        self.host_ip = net::format_ip(ip);
        self.is_nat_ip = ip == [10, 0, 2, 15];
        self.port = LISTEN_PORT;

        let pc_name = prefs::snapshot().computer_name;
        let clean_pc = if pc_name.trim().is_empty() {
            "OrbytOS"
        } else {
            pc_name.trim()
        };
        self.qr_text = format!(
            "orbyt://pair?h={}&p={}&s={}&t={}&n={}",
            self.host_ip,
            self.port,
            self.sid,
            self.tok,
            url_encode(clean_pc)
        );
        self.qr = qr::encode(self.qr_text.as_bytes());
        if self.server_online {
            let auth = phone_udp::compute_auth_hash(&self.sid, &self.tok);
            phone_udp::start(phone_udp::DEFAULT_UDP_PORT, auth);
            self.last_account_tag = account::continuity_account_tag();
            phone_udp::set_discovery_account(self.last_account_tag);
            if auto_invite && !self.paired && !self.show_qr_mode && self.last_account_tag.is_some() {
                self.start_continuity_invite();
            }
        }
    }

    fn disconnect_phone(&mut self) {
        if phone_udp::has_peer() {
            let id = self.next_event_id.max(1);
            let _ = phone_udp::send_event(id, b"{\"type\":\"disconnect\"}");
        }
        self.paired = false;
        self.connected = false;
        self.in_home = true;
        self.can_control = true;
        self.proj_active = false;
        self.frame_seq = 0;
        self.frame_rgba = None;
        *self.scaled_cache.borrow_mut() = None;
        self.pending_events.clear();
        self.unacked_udp_events.clear();
        self.next_event_id = 1;
        self.last_sent_target.set((0, 0));
        self.dragging = false;
        self.invite_active = false;
        phone_udp::set_active_invite(None);
        self.rotate_session_inner(false);
    }

    fn send_input_json(&mut self, json_payload: &str) {
        if !self.paired {
            return;
        }
        if phone_udp::has_peer() {
            let id = self.next_event_id.max(1);
            self.next_event_id = id.wrapping_add(1).max(1);
            let _ = phone_udp::send_event(id, json_payload.as_bytes());
            if self.unacked_udp_events.len() >= MAX_PENDING_EVENTS {
                self.unacked_udp_events.remove(0);
            }
            self.unacked_udp_events.push((id, String::from(json_payload), timer::uptime_ms(), 0));
        } else if self.pending_events.len() < MAX_PENDING_EVENTS {
            self.pending_events.push(String::from(json_payload));
        }
    }

    fn drain_events_json_array(&mut self) -> String {
        if self.pending_events.is_empty() {
            return String::from("[]");
        }
        let mut out = String::from("[");
        for (i, ev) in self.pending_events.drain(..).enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&ev);
        }
        out.push(']');
        out
    }

    fn auth_ok(&self, sid: Option<&str>, tok: Option<&str>) -> bool {
        !self.sid.is_empty()
            && !self.tok.is_empty()
            && sid == Some(self.sid.as_str())
            && tok == Some(self.tok.as_str())
    }

    fn handle_http_request(&mut self, req: http_server::HttpServerRequest) -> bool {
        let now = timer::uptime_ms();
        let pc_name = prefs::snapshot().computer_name;
        let clean_pc = if pc_name.trim().is_empty() {
            "OrbytOS"
        } else {
            pc_name.trim()
        };

        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/ping") => {
                http_server::respond(
                    req.conn_id,
                    200,
                    "application/json",
                    b"{\"ok\":true,\"os\":\"OrbytOS\",\"direct\":true}",
                );
                false
            }
            ("POST", "/phone/pair") => {
                let txt = String::from_utf8_lossy(&req.body);
                let r_sid = json_str(&txt, "sid");
                let r_tok = json_str(&txt, "tok");
                if !self.auth_ok(r_sid.as_deref(), r_tok.as_deref()) {
                    http_server::respond(
                        req.conn_id,
                        403,
                        "application/json; charset=utf-8",
                        "{\"ok\":false,\"error\":\"Código o token inválido\"}".as_bytes(),
                    );
                    return false;
                }
                self.device_name = json_str(&txt, "device")
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| String::from("Android"));
                self.phone_w = json_i64(&txt, "w").unwrap_or(1080).clamp(240, 4096) as u32;
                self.phone_h = json_i64(&txt, "h").unwrap_or(2400).clamp(240, 4096) as u32;
                self.paired = true;
                self.connected = true;
                self.in_home = true;
                self.can_control = json_bool(&txt, "ctrl").unwrap_or(true);
                self.proj_active = json_bool(&txt, "proj").unwrap_or(false);
                self.current_app = String::from("OrbytLauncher");
                self.frame_seq = 0;
                self.frame_rgba = None;
                *self.scaled_cache.borrow_mut() = None;
                self.pending_events.clear();
                self.unacked_udp_events.clear();
                self.next_event_id = 1;
                self.last_phone_rx_ms = now;
                self.invite_active = false;
                phone_udp::set_active_invite(None);

                let mut sr = self.last_screen_rect.get();
                if sr.w <= 0 || sr.h <= 0 {
                    sr = self.compute_phone_rects(Rect::new(0, 0, 420, 636)).1;
                }
                let rw = sr.w.clamp(120, 1080) as u16;
                let rh = sr.h.clamp(180, 1920) as u16;
                phone_udp::set_auth(phone_udp::compute_auth_hash(&self.sid, &self.tok));
                phone_udp::set_target_size(rw, rh);
                self.last_sent_target.set((rw, rh));

                let resp = format!(
                    "{{\"ok\":true,\"pc_name\":\"{}\",\"direct\":true,\"udp_port\":{},\"rw\":{},\"rh\":{}}}",
                    json_escape_str(clean_pc),
                    phone_udp::DEFAULT_UDP_PORT,
                    rw,
                    rh
                );
                http_server::respond(req.conn_id, 200, "application/json", resp.as_bytes());
                true
            }
            ("POST", "/phone/frame") => {
                let r_sid = query_param(&req.query, "sid");
                let r_tok = query_param(&req.query, "tok");
                if !self.auth_ok(r_sid.as_deref(), r_tok.as_deref()) {
                    http_server::respond(
                        req.conn_id,
                        403,
                        "application/json; charset=utf-8",
                        "{\"ok\":false,\"error\":\"sesión expirada\"}".as_bytes(),
                    );
                    return false;
                }

                let new_home = query_param(&req.query, "home")
                    .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                    .unwrap_or(self.in_home);
                let new_ctrl = query_param(&req.query, "ctrl")
                    .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                    .unwrap_or(new_home);
                let new_proj = query_param(&req.query, "proj")
                    .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                    .unwrap_or(self.proj_active);
                let new_app = query_param(&req.query, "app")
                    .unwrap_or_else(|| self.current_app.clone());
                let new_bat = query_param(&req.query, "bat")
                    .and_then(|v| v.parse::<i32>().ok())
                    .unwrap_or(self.battery);
                let new_chg = query_param(&req.query, "chg")
                    .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                    .unwrap_or(self.charging);
                let new_pw = query_param(&req.query, "w")
                    .and_then(|v| v.parse::<u32>().ok())
                    .map(|v| v.clamp(240, 4096))
                    .unwrap_or(self.phone_w);
                let new_ph = query_param(&req.query, "h")
                    .and_then(|v| v.parse::<u32>().ok())
                    .map(|v| v.clamp(240, 4096))
                    .unwrap_or(self.phone_h);

                let mut changed = !self.paired
                    || !self.connected
                    || self.in_home != new_home
                    || self.can_control != new_ctrl
                    || self.proj_active != new_proj
                    || self.current_app != new_app
                    || self.battery != new_bat
                    || self.charging != new_chg
                    || self.phone_w != new_pw
                    || self.phone_h != new_ph;

                self.paired = true;
                self.connected = true;
                self.in_home = new_home;
                self.can_control = new_ctrl;
                self.proj_active = new_proj;
                self.current_app = new_app;
                self.battery = new_bat;
                self.charging = new_chg;
                self.phone_w = new_pw;
                self.phone_h = new_ph;
                self.last_phone_rx_ms = now;

                if !req.body.is_empty() {
                    if let Ok(dec) = orbyt_gfx::image::decode_image(&req.body) {
                        if dec.width >= 16 && dec.height >= 16 {
                            self.frame_rgba = Some((dec.width, dec.height, dec.rgba));
                            self.frame_seq = self.frame_seq.wrapping_add(1);
                            changed = true;
                        }
                    }
                }

                let events = self.drain_events_json_array();
                let resp = format!("{{\"ok\":true,\"seq\":{},\"events\":{}}}", self.frame_seq, events);
                http_server::respond(req.conn_id, 200, "application/json", resp.as_bytes());
                changed
            }
            ("POST", "/phone/state") => {
                let txt = String::from_utf8_lossy(&req.body);
                let r_sid = json_str(&txt, "sid");
                let r_tok = json_str(&txt, "tok");
                if !self.auth_ok(r_sid.as_deref(), r_tok.as_deref()) {
                    http_server::respond(
                        req.conn_id,
                        403,
                        "application/json; charset=utf-8",
                        "{\"ok\":false,\"error\":\"sesión expirada\"}".as_bytes(),
                    );
                    return false;
                }

                let new_home = json_bool(&txt, "home").unwrap_or(self.in_home);
                let new_ctrl = json_bool(&txt, "ctrl").unwrap_or(new_home);
                let new_proj = json_bool(&txt, "proj").unwrap_or(self.proj_active);
                let new_app = json_str(&txt, "app").unwrap_or_else(|| self.current_app.clone());
                let new_bat = json_i64(&txt, "bat").unwrap_or(self.battery as i64) as i32;
                let new_chg = json_bool(&txt, "chg").unwrap_or(self.charging);

                let changed = !self.paired
                    || !self.connected
                    || self.in_home != new_home
                    || self.can_control != new_ctrl
                    || self.proj_active != new_proj
                    || self.current_app != new_app
                    || self.battery != new_bat
                    || self.charging != new_chg;

                self.paired = true;
                self.connected = true;
                self.in_home = new_home;
                self.can_control = new_ctrl;
                self.proj_active = new_proj;
                self.current_app = new_app;
                self.battery = new_bat;
                self.charging = new_chg;
                self.last_phone_rx_ms = now;

                let events = self.drain_events_json_array();
                let resp = format!("{{\"ok\":true,\"events\":{}}}", events);
                http_server::respond(req.conn_id, 200, "application/json", resp.as_bytes());
                changed
            }
            ("GET", "/phone/events") => {
                let r_sid = query_param(&req.query, "sid");
                let r_tok = query_param(&req.query, "tok");
                if !self.auth_ok(r_sid.as_deref(), r_tok.as_deref()) {
                    http_server::respond(
                        req.conn_id,
                        403,
                        "application/json",
                        b"{\"ok\":false,\"connected\":false,\"events\":[]}",
                    );
                    return false;
                }

                let changed = !self.paired || !self.connected;
                self.paired = true;
                self.connected = true;
                self.last_phone_rx_ms = now;

                let events = self.drain_events_json_array();
                let resp = format!("{{\"ok\":true,\"connected\":true,\"events\":{}}}", events);
                http_server::respond(req.conn_id, 200, "application/json", resp.as_bytes());
                changed
            }
            ("POST", "/phone/disconnect") => {
                let txt = String::from_utf8_lossy(&req.body);
                let r_sid = json_str(&txt, "sid");
                let r_tok = json_str(&txt, "tok");
                if !self.auth_ok(r_sid.as_deref(), r_tok.as_deref()) {
                    http_server::respond(
                        req.conn_id,
                        403,
                        "application/json",
                        b"{\"ok\":false}",
                    );
                    return false;
                }
                http_server::respond(req.conn_id, 200, "application/json", b"{\"ok\":true}");
                self.disconnect_phone();
                true
            }
            _ => {
                http_server::respond(
                    req.conn_id,
                    404,
                    "application/json",
                    b"{\"ok\":false,\"error\":\"not found\"}",
                );
                false
            }
        }
    }

    pub fn tick(&mut self) -> bool {
        self.tick_detail() != MirrorTickResult::None
    }

    pub fn tick_detail(&mut self) -> MirrorTickResult {
        let now = timer::uptime_ms();
        let mut full_changed = false;
        let mut frame_changed = false;

        if let Some((_, _, t0)) = self.touch_ripple {
            if now.saturating_sub(t0) >= 240 {
                self.touch_ripple = None;
                full_changed = true;
            }
        }
        if let Some((_, t0)) = self.status_toast {
            if now.saturating_sub(t0) >= 2600 {
                self.status_toast = None;
                full_changed = true;
            }
        }

        if !prefs::is_network_allowed() {
            if self.server_online {
                phone_udp::stop();
                http_server::stop();
                self.server_online = false;
                self.connected = false;
                self.net_err = String::from("Red desactivada en Ajustes");
                full_changed = true;
            }
            return if full_changed {
                MirrorTickResult::Full
            } else {
                MirrorTickResult::None
            };
        }

        if !self.server_online && net::is_ready() {
            self.ensure_server_ready();
            if self.server_online {
                full_changed = true;
            }
        } else if self.server_online && !self.paired {
            let cur_ip = net::format_ip(net::guest_ip());
            if cur_ip != self.host_ip {
                self.rotate_session_inner(!self.show_qr_mode);
                full_changed = true;
            }
        }

        let cur_acc = account::continuity_account_tag();
        if cur_acc != self.last_account_tag {
            self.last_account_tag = cur_acc;
            phone_udp::set_discovery_account(cur_acc);
            if cur_acc.is_none() {
                self.invite_active = false;
                self.discovered_phone = None;
                phone_udp::set_active_invite(None);
            } else if !self.paired && !self.show_qr_mode {
                self.discovered_phone = phone_udp::peek_discovered_phone();
                self.start_continuity_invite();
            }
            full_changed = true;
        }

        if let Some(dp) = phone_udp::take_discovered_phone() {
            if dp.status == phone_udp::REPLY_DECLINED && dp.invite_id == self.invite_id {
                self.invite_active = false;
            }
            self.discovered_phone = Some(dp);
            full_changed = true;
        }

        if self.invite_active && !self.paired && self.server_online && !self.is_nat_ip {
            if now.saturating_sub(self.invite_started_ms) >= INVITE_TIMEOUT_MS {
                self.invite_active = false;
                phone_udp::set_active_invite(None);
                full_changed = true;
            } else if now.saturating_sub(self.last_invite_tx_ms) >= INVITE_REBROADCAST_MS {
                let pc_name = prefs::snapshot().computer_name;
                let clean_pc = if pc_name.trim().is_empty() {
                    "OrbytOS"
                } else {
                    pc_name.trim()
                };
                if let Some(tag) = self.last_account_tag {
                    let ip = net::guest_ip();
                    if ip != [0, 0, 0, 0] {
                        let pkt = phone_udp::build_discovery_packet(
                            tag,
                            phone_udp::INVITE_KIND_OPEN,
                            self.invite_id,
                            self.port,
                            phone_udp::DEFAULT_UDP_PORT,
                            ip,
                            &self.sid,
                            &self.tok,
                            clean_pc,
                            &account::continuity_user_name(),
                        );
                        phone_udp::set_active_invite(Some(pkt.clone()));
                        phone_udp::broadcast_discovery_packet(&pkt);
                    }
                }
                self.last_invite_tx_ms = now;
                full_changed = true;
            }
        }

        while let Some(req) = http_server::pop_request() {
            if self.handle_http_request(req) {
                full_changed = true;
            }
        }

        if let Some(upd) = phone_udp::take_update() {
            if upd.meta.ack_event_id > 0 && !self.unacked_udp_events.is_empty() {
                self.unacked_udp_events
                    .retain(|(id, _, _, _)| *id > upd.meta.ack_event_id);
            }
            let aspect_or_chrome_changed = !self.paired
                || !self.connected
                || self.in_home != upd.meta.in_home
                || self.can_control != upd.meta.can_control
                || self.proj_active != upd.meta.proj_active
                || self.current_app != upd.meta.app_name
                || self.battery != upd.meta.battery
                || self.charging != upd.meta.charging
                || self.phone_w != upd.meta.phone_w
                || self.phone_h != upd.meta.phone_h;
            if aspect_or_chrome_changed {
                full_changed = true;
            }
            self.paired = true;
            self.connected = true;
            self.in_home = upd.meta.in_home;
            self.can_control = upd.meta.can_control;
            self.proj_active = upd.meta.proj_active;
            self.current_app = upd.meta.app_name;
            self.battery = upd.meta.battery;
            self.charging = upd.meta.charging;
            self.phone_w = upd.meta.phone_w;
            self.phone_h = upd.meta.phone_h;
            if upd.meta.last_rx_ms > 0 {
                self.last_phone_rx_ms = upd.meta.last_rx_ms;
            }
            if let Some(jpeg) = upd.jpeg {
                if let Ok(dec) = orbyt_gfx::image::decode_image(&jpeg) {
                    if dec.width >= 16 && dec.height >= 16 {
                        self.frame_rgba = Some((dec.width, dec.height, dec.rgba));
                        self.frame_seq = self.frame_seq.wrapping_add(1);
                        *self.scaled_cache.borrow_mut() = None;
                        frame_changed = true;
                    }
                }
            }
        }

        if phone_udp::has_peer() && !self.unacked_udp_events.is_empty() {
            let mut i = 0usize;
            while i < self.unacked_udp_events.len() {
                if now.saturating_sub(self.unacked_udp_events[i].2) >= UDP_EVENT_RETRY_MS {
                    if self.unacked_udp_events[i].3 >= 4 {
                        self.unacked_udp_events.remove(i);
                        continue;
                    }
                    let id = self.unacked_udp_events[i].0;
                    let _ = phone_udp::send_event(id, self.unacked_udp_events[i].1.as_bytes());
                    self.unacked_udp_events[i].2 = now;
                    self.unacked_udp_events[i].3 += 1;
                }
                i += 1;
            }
        }

        if self.paired
            && self.connected
            && self.last_phone_rx_ms > 0
            && now.saturating_sub(self.last_phone_rx_ms) > PHONE_TIMEOUT_MS
        {
            self.connected = false;
            full_changed = true;
        }

        if full_changed {
            MirrorTickResult::Full
        } else if frame_changed {
            let sr = self.last_screen_rect.get();
            if self.paired
                && self.connected
                && !self.dragging
                && self.touch_ripple.is_none()
                && self.status_toast.is_none()
                && sr.w > 0
                && sr.h > 0
            {
                MirrorTickResult::FrameOnly(sr)
            } else {
                MirrorTickResult::Full
            }
        } else {
            MirrorTickResult::None
        }
    }

    fn compute_phone_rects(&self, rect: Rect) -> (Rect, Rect) {
        let top_h = 40;
        let bot_h = 48;
        let stage_x = rect.x + 14;
        let stage_y = rect.y + top_h + 4;
        let stage_w = (rect.w - 28).max(160);
        let stage_h = (rect.h - top_h - bot_h - 10).max(200);

        let pad_x = 9i32;
        let pad_top = 14i32;
        let pad_bot = 12i32;

        let avail_sw = (stage_w - pad_x * 2).max(120);
        let avail_sh = (stage_h - pad_top - pad_bot).max(180);

        let pw = (self.phone_w as i32).max(240);
        let ph = (self.phone_h as i32).max(320);

        // Fit phone aspect ratio cleanly inside available stage
        let mut sw = (avail_sh * pw) / ph;
        let mut sh = avail_sh;
        if sw > avail_sw {
            sw = avail_sw;
            sh = (avail_sw * ph) / pw;
        }
        sw = sw.max(120);
        sh = sh.max(180);

        let bx = stage_x + (stage_w - (sw + pad_x * 2)) / 2;
        let by = stage_y + (stage_h - (sh + pad_top + pad_bot)) / 2;
        let bezel = Rect::new(bx, by, sw + pad_x * 2, sh + pad_top + pad_bot);
        let screen = Rect::new(bx + pad_x, by + pad_top, sw, sh);
        (bezel, screen)
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, _ctx: &AppContext) {
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.window_bg);
        if !self.paired {
            self.render_pairing(canvas, rect, theme);
        } else {
            self.render_mirror(canvas, rect, theme);
        }
    }

    fn render_pairing(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        self.last_screen_rect.set(Rect::new(0, 0, 0, 0));
        self.last_disconnect_rect.set(Rect::new(0, 0, 0, 0));
        self.last_nav_rects.set([Rect::new(0, 0, 0, 0); 4]);
        self.last_regen_rect.set(Rect::new(0, 0, 0, 0));
        self.last_dhcp_rect.set(Rect::new(0, 0, 0, 0));
        self.last_invite_btn_rect.set(Rect::new(0, 0, 0, 0));
        self.last_mode_toggle_rect.set(Rect::new(0, 0, 0, 0));

        let dark = theme.mode == ThemeMode::Dark;
        let card_w = (rect.w - 36).clamp(280, 366);
        let card_h = (rect.h - 26).clamp(436, 540);
        let card = Rect::new(
            rect.x + (rect.w - card_w) / 2,
            rect.y + ((rect.h - card_h) / 2).max(10),
            card_w,
            card_h,
        );

        draw_soft_shadow(canvas, card.x, card.y, card.w, card.h, 12, 14, if dark { 85 } else { 36 });
        let card_bg = if dark { theme.sidebar_bg } else { Color::WHITE };
        fill_rounded_rect(canvas, card.x, card.y, card.w, card.h, 12, card_bg);
        stroke_rounded_rect(canvas, card.x, card.y, card.w, card.h, 12, theme.window_border);

        let prof = if account::signed_in() { account::profile() } else { None };
        let use_continuity = prof.is_some() && !self.show_qr_mode;

        // Header icon + title
        draw_phone_mirror_icon(canvas, card.x + 20, card.y + 16, 40);
        draw_text_clipped(
            canvas,
            card.x + 70,
            card.y + 18,
            card.w - 90,
            "Phone Mirroring",
            FontStyle::Ui14Bold,
            theme.text_primary,
        );
        let subtitle = if use_continuity {
            "Conexión automática en tu Wi-Fi"
        } else {
            "Escanea desde Ajustes de OrbytLauncher"
        };
        draw_text_clipped(
            canvas,
            card.x + 70,
            card.y + 38,
            card.w - 90,
            subtitle,
            FontStyle::Ui12,
            theme.text_secondary,
        );

        let by = card.bottom() - 50;

        if use_continuity {
            let pr = prof.as_ref().unwrap();
            let now = timer::uptime_ms();

            // Account pill
            let pill_x = card.x + 20;
            let pill_y = card.y + 72;
            let pill_w = card.w - 40;
            fill_rounded_rect(canvas, pill_x, pill_y, pill_w, 42, 9, theme.surface_elevated);
            stroke_rounded_rect(canvas, pill_x, pill_y, pill_w, 42, 9, theme.divider);
            fill_circle_aa(canvas, pill_x + 22, pill_y + 21, 13, theme.accent);
            let mut ibuf = [0u8; 4];
            let istr = pr.initial().encode_utf8(&mut ibuf);
            let iw = measure_text(istr, FontStyle::Ui12).0;
            draw_text(canvas, pill_x + 22 - iw / 2, pill_y + 14, istr, FontStyle::Ui12, Color::WHITE);
            let who = if pr.name.trim().is_empty() { pr.email.as_str() } else { pr.name.as_str() };
            draw_text_clipped(canvas, pill_x + 42, pill_y + 7, pill_w - 52, who, FontStyle::Ui14Bold, theme.text_primary);
            draw_text_clipped(canvas, pill_x + 42, pill_y + 24, pill_w - 52, &pr.email, FontStyle::Ui12, theme.text_secondary);

            // Center visual stage with subtle pulsing halo
            let stage_y = pill_y + 52;
            let stage_h = (by - 94 - stage_y).max(120);
            let cx = card.x + card.w / 2;
            let cy = stage_y + stage_h / 2 - 14;

            let pulse_phase = ((now / 120) % 16) as i32;
            let pulse_r = 42 + if self.invite_active { (pulse_phase * 14) / 16 } else { 0 };
            let pulse_a = if self.invite_active {
                ((16 - pulse_phase) * 3) as u8 + 12
            } else {
                26
            };
            fill_circle_aa(canvas, cx, cy, pulse_r + 10, theme.accent.with_alpha(pulse_a / 2));
            fill_circle_aa(canvas, cx, cy, pulse_r, theme.accent.with_alpha(pulse_a));
            draw_phone_mirror_icon(canvas, cx - 32, cy - 32, 64);

            let recent_dp = self
                .discovered_phone
                .as_ref()
                .filter(|dp| now.saturating_sub(dp.last_seen_ms) < 25_000);

            let (main_msg, main_col, sub_msg) = if !self.net_err.is_empty() {
                (self.net_err.clone(), Color::rgb(255, 95, 87), String::from("Activa Ethernet/Red en Ajustes"))
            } else if self.is_nat_ip {
                (
                    String::from("Red en modo NAT (10.0.2.15)"),
                    Color::rgb(255, 179, 64),
                    String::from("Usa Bridged en VirtualBox para verlo en tu Wi-Fi"),
                )
            } else if let Some(dp) = recent_dp {
                match dp.status {
                    s if s == phone_udp::REPLY_ACCEPTED && dp.invite_id == self.invite_id => (
                        format!("Conectando con {}...", dp.device_name),
                        Color::rgb(42, 194, 130),
                        String::from("Abriendo transmisión en directo"),
                    ),
                    s if s == phone_udp::REPLY_SHOWN && dp.invite_id == self.invite_id => (
                        format!("Tarjeta enviada a {}", dp.device_name),
                        theme.accent,
                        if dp.accessibility_active {
                            String::from("Pulsa 'Conectar' en la tarjeta emergente del móvil")
                        } else {
                            String::from("Pulsa 'Conectar' en la notificación del móvil")
                        },
                    ),
                    s if s == phone_udp::REPLY_DECLINED && dp.invite_id == self.invite_id => (
                        format!("{} cerró la invitación", dp.device_name),
                        Color::rgb(245, 162, 34),
                        String::from("Pulsa 'Enviar invitación' para volver a mostrarla"),
                    ),
                    _ => (
                        format!("Detectado: {}", dp.device_name),
                        Color::rgb(42, 194, 130),
                        if dp.accessibility_active {
                            String::from("Listo para tarjeta estilo AirPods en pantalla")
                        } else {
                            String::from("Listo para notificación en tu móvil")
                        },
                    ),
                }
            } else if self.invite_active {
                let dots = match (now / 420) % 4 {
                    0 => "",
                    1 => ".",
                    2 => "..",
                    _ => "...",
                };
                (
                    format!("Buscando móvil en tu Wi-Fi{}", dots),
                    theme.text_primary,
                    String::from("Abre OrbytLauncher con la misma OrbytAccount"),
                )
            } else {
                (
                    String::from("Listo para conectar sin QR"),
                    theme.text_primary,
                    String::from("Misma OrbytAccount en la misma red Wi-Fi"),
                )
            };

            let mw = measure_text(&main_msg, FontStyle::Ui14Bold).0.min(card.w - 36);
            draw_text_clipped(canvas, card.x + (card.w - mw) / 2, cy + 44, card.w - 36, &main_msg, FontStyle::Ui14Bold, main_col);
            let sw = measure_text(&sub_msg, FontStyle::Ui12).0.min(card.w - 36);
            draw_text_clipped(canvas, card.x + (card.w - sw) / 2, cy + 66, card.w - 36, &sub_msg, FontStyle::Ui12, theme.text_secondary);

            // Network status line
            let net_str = if self.host_ip.is_empty() {
                String::from("IP: --")
            } else {
                format!("Red: {}:{} · Puerto UDP {}", self.host_ip, self.port, phone_udp::DISCOVERY_PORT)
            };
            let nsw = measure_text(&net_str, FontStyle::Ui12).0.min(card.w - 36);
            draw_text_clipped(canvas, card.x + (card.w - nsw) / 2, by - 82, card.w - 36, &net_str, FontStyle::Ui12, theme.text_muted);

            // Primary Continuity button ("Enviar invitación" / "Reenviar invitación")
            let inv_btn = Rect::new(card.x + 20, by - 54, card.w - 40, 36);
            self.last_invite_btn_rect.set(inv_btn);
            fill_rounded_rect(canvas, inv_btn.x, inv_btn.y, inv_btn.w, inv_btn.h, 9, theme.accent);
            let inv_lbl = if self.invite_active { "Reenviar invitación" } else { "Enviar invitación al móvil" };
            let ilw = measure_text(inv_lbl, FontStyle::Ui14Bold).0;
            draw_text(canvas, inv_btn.x + (inv_btn.w - ilw) / 2, inv_btn.y + 9, inv_lbl, FontStyle::Ui14Bold, Color::WHITE);

            // Bottom dual secondary buttons: "Usar código QR" and "Renovar IP"
            let gap = 10;
            let btn_w = ((card.w - 40 - gap) / 2).clamp(112, 148);
            let total_bw = btn_w * 2 + gap;
            let bx0 = card.x + (card.w - total_bw) / 2;

            let mode_btn = Rect::new(bx0, by, btn_w, 32);
            self.last_mode_toggle_rect.set(mode_btn);
            fill_rounded_rect(canvas, mode_btn.x, mode_btn.y, mode_btn.w, mode_btn.h, 8, theme.surface_elevated);
            stroke_rounded_rect(canvas, mode_btn.x, mode_btn.y, mode_btn.w, mode_btn.h, 8, theme.window_border);
            let ml = "Usar código QR";
            let mlw = measure_text(ml, FontStyle::Ui12).0;
            draw_text(canvas, mode_btn.x + (mode_btn.w - mlw) / 2, mode_btn.y + 9, ml, FontStyle::Ui12, theme.text_primary);

            let dhcp_btn = Rect::new(bx0 + btn_w + gap, by, btn_w, 32);
            self.last_dhcp_rect.set(dhcp_btn);
            fill_rounded_rect(canvas, dhcp_btn.x, dhcp_btn.y, dhcp_btn.w, dhcp_btn.h, 8, theme.surface_elevated);
            stroke_rounded_rect(canvas, dhcp_btn.x, dhcp_btn.y, dhcp_btn.w, dhcp_btn.h, 8, theme.window_border);
            let l2 = "Renovar IP";
            let w_l2 = measure_text(l2, FontStyle::Ui12).0;
            draw_text(canvas, dhcp_btn.x + (dhcp_btn.w - w_l2) / 2, dhcp_btn.y + 9, l2, FontStyle::Ui12, theme.text_primary);
        } else {
            // QR Area
            let qr_avail = (card.w - 64).min(card.h - 246).clamp(142, 214);
            let qr_box_x = card.x + (card.w - qr_avail) / 2;
            let qr_box_y = card.y + 68;

            if self.server_online {
                if let Some(ref qr) = self.qr {
                    let quiet = 3usize;
                    let total_m = qr.size + quiet * 2;
                    let cell = ((qr_avail - 12) / total_m as i32).max(2);
                    let draw_sz = cell * total_m as i32;
                    let frame_sz = draw_sz + 14;
                    let fx = card.x + (card.w - frame_sz) / 2;
                    let fy = qr_box_y + (qr_avail - frame_sz) / 2;
                    fill_rounded_rect(canvas, fx, fy, frame_sz, frame_sz, 10, Color::WHITE);
                    stroke_rounded_rect(canvas, fx, fy, frame_sz, frame_sz, 10, Color::rgba(0, 0, 0, 28));

                    let ox = fx + 7 + (quiet as i32) * cell;
                    let oy = fy + 7 + (quiet as i32) * cell;
                    let dark_mod = Color::rgb(14, 16, 22);
                    for my in 0..qr.size {
                        for mx in 0..qr.size {
                            if qr.get(mx, my) {
                                canvas.fill_rect(
                                    ox + (mx as i32) * cell,
                                    oy + (my as i32) * cell,
                                    cell,
                                    cell,
                                    dark_mod,
                                );
                            }
                        }
                    }
                } else {
                    fill_rounded_rect(canvas, qr_box_x, qr_box_y, qr_avail, qr_avail, 10, theme.surface_elevated);
                    draw_text(canvas, qr_box_x + 28, qr_box_y + qr_avail / 2 - 7, "Generando QR...", FontStyle::Ui12, theme.text_secondary);
                }
            } else {
                fill_rounded_rect(canvas, qr_box_x, qr_box_y, qr_avail, qr_avail, 10, theme.surface_elevated);
                stroke_rounded_rect(canvas, qr_box_x, qr_box_y, qr_avail, qr_avail, 10, theme.window_border);
                let msg1 = "Red no disponible";
                let w1 = measure_text(msg1, FontStyle::Ui14Bold).0;
                draw_text(canvas, qr_box_x + (qr_avail - w1) / 2, qr_box_y + qr_avail / 2 - 22, msg1, FontStyle::Ui14Bold, Color::rgb(255, 159, 10));
                let msg2 = "Activa Ethernet/Red";
                let w2 = measure_text(msg2, FontStyle::Ui12).0;
                draw_text_clipped(canvas, qr_box_x + ((qr_avail - w2) / 2).max(8), qr_box_y + qr_avail / 2 + 2, qr_avail - 16, msg2, FontStyle::Ui12, theme.text_muted);
            }

            // Info panel (LAN IP + manual pairing code & token)
            let info_y = qr_box_y + qr_avail + 12;
            let info_w = card.w - 40;
            let info_x = card.x + 20;
            fill_rounded_rect(canvas, info_x, info_y, info_w, 52, 8, theme.surface_elevated);
            stroke_rounded_rect(canvas, info_x, info_y, info_w, 52, 8, theme.divider);

            let ip_line = if self.host_ip.is_empty() {
                String::from("IP: --")
            } else {
                format!("Red: {}:{}   Código: {}", self.host_ip, self.port, self.sid)
            };
            draw_text_clipped(canvas, info_x + 12, info_y + 9, info_w - 24, &ip_line, FontStyle::Ui12, theme.text_primary);

            let tok_line = if self.tok.is_empty() {
                String::from("Token: esperando interfaz de red...")
            } else {
                format!("Token manual: {}", self.tok)
            };
            draw_text_clipped(canvas, info_x + 12, info_y + 28, info_w - 24, &tok_line, FontStyle::Mono14, theme.text_secondary);

            // Status / account hint line
            let status_y = info_y + 60;
            let nat_hint;
            let direct_hint;
            let (status_str, status_col) = if !self.net_err.is_empty() {
                (self.net_err.as_str(), Color::rgb(255, 95, 87))
            } else if self.is_nat_ip {
                nat_hint = String::from("IP NAT (10.0.2.15) · Usa modo Bridged en VirtualBox");
                (nat_hint.as_str(), Color::rgb(255, 179, 64))
            } else {
                direct_hint = format!("Servidor directo en {}:{} · Esperando móvil...", self.host_ip, self.port);
                (direct_hint.as_str(), Color::rgb(42, 194, 130))
            };
            let sw = measure_text(status_str, FontStyle::Ui12).0.min(card.w - 32);
            draw_text_clipped(
                canvas,
                card.x + (card.w - sw) / 2,
                status_y,
                card.w - 32,
                status_str,
                FontStyle::Ui12,
                status_col,
            );
            if prof.is_none() {
                let acc_hint = "Inicia OrbytAccount en Ajustes para conectar sin QR";
                let ahw = measure_text(acc_hint, FontStyle::Ui12).0.min(card.w - 32);
                draw_text_clipped(canvas, card.x + (card.w - ahw) / 2, status_y + 18, card.w - 32, acc_hint, FontStyle::Ui12, theme.text_muted);
            }

            if prof.is_some() {
                let gap = 8;
                let btn_w = ((card.w - 40 - gap * 2) / 3).clamp(84, 108);
                let total_bw = btn_w * 3 + gap * 2;
                let bx0 = card.x + (card.w - total_bw) / 2;

                let regen_btn = Rect::new(bx0, by, btn_w, 32);
                self.last_regen_rect.set(regen_btn);
                fill_rounded_rect(canvas, regen_btn.x, regen_btn.y, regen_btn.w, regen_btn.h, 8, theme.accent);
                let l1 = if self.server_online { "Nuevo QR" } else { "Reintentar" };
                let w_l1 = measure_text(l1, FontStyle::Ui12).0;
                draw_text(canvas, regen_btn.x + (regen_btn.w - w_l1) / 2, regen_btn.y + 9, l1, FontStyle::Ui12, Color::WHITE);

                let mode_btn = Rect::new(bx0 + btn_w + gap, by, btn_w, 32);
                self.last_mode_toggle_rect.set(mode_btn);
                fill_rounded_rect(canvas, mode_btn.x, mode_btn.y, mode_btn.w, mode_btn.h, 8, theme.surface_elevated);
                stroke_rounded_rect(canvas, mode_btn.x, mode_btn.y, mode_btn.w, mode_btn.h, 8, theme.window_border);
                let ml = "Por cuenta";
                let mlw = measure_text(ml, FontStyle::Ui12).0;
                draw_text(canvas, mode_btn.x + (mode_btn.w - mlw) / 2, mode_btn.y + 9, ml, FontStyle::Ui12, theme.text_primary);

                let dhcp_btn = Rect::new(bx0 + (btn_w + gap) * 2, by, btn_w, 32);
                self.last_dhcp_rect.set(dhcp_btn);
                fill_rounded_rect(canvas, dhcp_btn.x, dhcp_btn.y, dhcp_btn.w, dhcp_btn.h, 8, theme.surface_elevated);
                stroke_rounded_rect(canvas, dhcp_btn.x, dhcp_btn.y, dhcp_btn.w, dhcp_btn.h, 8, theme.window_border);
                let l2 = "Renovar IP";
                let w_l2 = measure_text(l2, FontStyle::Ui12).0;
                draw_text(canvas, dhcp_btn.x + (dhcp_btn.w - w_l2) / 2, dhcp_btn.y + 9, l2, FontStyle::Ui12, theme.text_primary);
            } else {
                let gap = 10;
                let btn_w = ((card.w - 40 - gap) / 2).clamp(112, 148);
                let total_bw = btn_w * 2 + gap;
                let bx0 = card.x + (card.w - total_bw) / 2;

                let regen_btn = Rect::new(bx0, by, btn_w, 32);
                self.last_regen_rect.set(regen_btn);
                fill_rounded_rect(canvas, regen_btn.x, regen_btn.y, regen_btn.w, regen_btn.h, 8, theme.accent);
                let l1 = if self.server_online { "Nuevo QR" } else { "Reintentar" };
                let w_l1 = measure_text(l1, FontStyle::Ui14Bold).0;
                draw_text(canvas, regen_btn.x + (regen_btn.w - w_l1) / 2, regen_btn.y + 8, l1, FontStyle::Ui14Bold, Color::WHITE);

                let dhcp_btn = Rect::new(bx0 + btn_w + gap, by, btn_w, 32);
                self.last_dhcp_rect.set(dhcp_btn);
                fill_rounded_rect(canvas, dhcp_btn.x, dhcp_btn.y, dhcp_btn.w, dhcp_btn.h, 8, theme.surface_elevated);
                stroke_rounded_rect(canvas, dhcp_btn.x, dhcp_btn.y, dhcp_btn.w, dhcp_btn.h, 8, theme.window_border);
                let l2 = "Renovar IP";
                let w_l2 = measure_text(l2, FontStyle::Ui14Bold).0;
                draw_text(canvas, dhcp_btn.x + (dhcp_btn.w - w_l2) / 2, dhcp_btn.y + 8, l2, FontStyle::Ui14Bold, theme.text_primary);
            }
        }

        if let Some((ref msg, _)) = self.status_toast {
            let tw = measure_text(msg, FontStyle::Ui12).0 + 22;
            let tx = card.x + (card.w - tw) / 2;
            let ty = by - 34;
            fill_rounded_rect(canvas, tx, ty, tw, 26, 13, Color::rgba(20, 22, 28, 228));
            stroke_rounded_rect(canvas, tx, ty, tw, 26, 13, Color::rgba(255, 255, 255, 45));
            draw_text(canvas, tx + 11, ty + 6, msg, FontStyle::Ui12, Color::WHITE);
        }
    }

    fn render_mirror(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        self.last_regen_rect.set(Rect::new(0, 0, 0, 0));
        self.last_dhcp_rect.set(Rect::new(0, 0, 0, 0));
        self.last_invite_btn_rect.set(Rect::new(0, 0, 0, 0));
        self.last_mode_toggle_rect.set(Rect::new(0, 0, 0, 0));
        let dark = theme.mode == ThemeMode::Dark;

        // Top bar
        let bar_h = 38;
        canvas.fill_rect(rect.x, rect.y, rect.w, bar_h, theme.sidebar_bg);
        canvas.fill_rect(rect.x, rect.y + bar_h - 1, rect.w, 1, theme.divider);

        let dot_col = if self.connected {
            Color::rgb(42, 194, 130)
        } else {
            Color::rgb(245, 162, 34)
        };
        fill_circle_aa(canvas, rect.x + 18, rect.y + 19, 4, dot_col);

        let dev_max_w = (rect.w - 230).max(70);
        let title_str = if !self.in_home
            && !self.current_app.is_empty()
            && self.current_app != "OrbytLauncher"
            && self.current_app != "Otra app"
        {
            format!("{} · {}", self.device_name, self.current_app)
        } else {
            self.device_name.clone()
        };
        draw_text_clipped(
            canvas,
            rect.x + 28,
            rect.y + 11,
            dev_max_w,
            &title_str,
            FontStyle::Ui14Bold,
            theme.text_primary,
        );

        // Mode badge + Battery + Disconnect
        let disc_w = 88;
        let disc = Rect::new(rect.right() - disc_w - 10, rect.y + 6, disc_w, 26);
        self.last_disconnect_rect.set(disc);
        fill_rounded_rect(canvas, disc.x, disc.y, disc.w, disc.h, 7, theme.surface_elevated);
        stroke_rounded_rect(canvas, disc.x, disc.y, disc.w, disc.h, 7, theme.window_border);
        let dl = "Desvincular";
        let dw = measure_text(dl, FontStyle::Ui12).0;
        draw_text(canvas, disc.x + (disc.w - dw) / 2, disc.y + 6, dl, FontStyle::Ui12, Color::rgb(255, 95, 87));

        let mut right_edge = disc.x - 8;
        if self.battery >= 0 {
            let bat_s = if self.charging {
                format!("{}%+", self.battery)
            } else {
                format!("{}%", self.battery)
            };
            let bw = measure_text(&bat_s, FontStyle::Ui12).0 + 14;
            let bx = right_edge - bw;
            fill_rounded_rect(canvas, bx, rect.y + 8, bw, 22, 7, theme.surface_elevated);
            draw_text(canvas, bx + 7, rect.y + 12, &bat_s, FontStyle::Ui12, theme.text_secondary);
            right_edge = bx - 6;
        }

        let (mode_txt, mode_bg, mode_fg) = if !self.connected {
            ("Reconectando", Color::rgba(245, 162, 34, 34), Color::rgb(245, 162, 34))
        } else if self.can_control && !self.in_home {
            ("Control total", Color::rgba(42, 194, 130, 34), Color::rgb(42, 194, 130))
        } else if self.can_control {
            ("Home · Control", Color::rgba(42, 194, 130, 34), Color::rgb(42, 194, 130))
        } else {
            ("Solo vista", Color::rgba(245, 162, 34, 34), Color::rgb(245, 162, 34))
        };
        let mw = measure_text(mode_txt, FontStyle::Ui12).0 + 14;
        if right_edge - mw > rect.x + 110 {
            let mx_p = right_edge - mw;
            fill_rounded_rect(canvas, mx_p, rect.y + 8, mw, 22, 7, mode_bg);
            draw_text(canvas, mx_p + 7, rect.y + 12, mode_txt, FontStyle::Ui12, mode_fg);
        }

        // Smartphone bezel & screen
        let (bezel, screen) = self.compute_phone_rects(rect);
        self.last_screen_rect.set(screen);
        let tw = screen.w.clamp(120, 1080) as u16;
        let th = screen.h.clamp(180, 1920) as u16;
        if self.last_sent_target.get() != (tw, th) {
            self.last_sent_target.set((tw, th));
            phone_udp::set_target_size(tw, th);
            if self.paired && phone_udp::has_peer() {
                let _ = phone_udp::send_feedback_now();
            }
        }

        draw_soft_shadow(canvas, bezel.x, bezel.y, bezel.w, bezel.h, 22, 14, if dark { 95 } else { 46 });
        let bezel_col = Color::rgb(22, 24, 30);
        fill_rounded_rect(canvas, bezel.x, bezel.y, bezel.w, bezel.h, 22, bezel_col);
        stroke_rounded_rect(canvas, bezel.x, bezel.y, bezel.w, bezel.h, 22, Color::rgba(255, 255, 255, 44));

        // Top speaker / camera pill on bezel
        let sp_w = 40;
        fill_rounded_rect(
            canvas,
            bezel.x + (bezel.w - sp_w) / 2,
            bezel.y + 5,
            sp_w,
            5,
            2,
            Color::rgb(44, 48, 58),
        );

        // Screen content
        fill_rounded_rect(canvas, screen.x, screen.y, screen.w, screen.h, 16, Color::rgb(10, 12, 18));
        if self.frame_rgba.is_some() {
            self.blit_screen_contents(canvas, screen);
        } else {
            let wait_msg = if self.connected {
                "Cargando pantalla..."
            } else {
                "Esperando frame del móvil..."
            };
            let ww = measure_text(wait_msg, FontStyle::Ui12).0;
            draw_text_clipped(
                canvas,
                screen.x + ((screen.w - ww) / 2).max(8),
                screen.y + screen.h / 2 - 6,
                screen.w - 16,
                wait_msg,
                FontStyle::Ui12,
                Color::rgb(174, 182, 198),
            );
            stroke_rounded_rect(canvas, screen.x, screen.y, screen.w, screen.h, 16, Color::rgba(255, 255, 255, 36));
        }

        // Touch indicator
        if self.dragging && self.can_control && self.connected {
            let (tx, ty) = self.drag_cur;
            fill_circle_aa(canvas, tx, ty, 12, Color::rgba(255, 255, 255, 90));
            fill_circle_aa(canvas, tx, ty, 5, Color::rgba(255, 255, 255, 210));
        } else if let Some((rx, ry, t0)) = self.touch_ripple {
            let age = timer::uptime_ms().saturating_sub(t0);
            let alpha = (190u64.saturating_sub((age * 190) / 240)) as u8;
            let rad = 8 + ((age * 10) / 240) as i32;
            fill_circle_aa(canvas, rx, ry, rad, Color::rgba(255, 255, 255, alpha));
        }

        // Bottom phone navigation bar
        let nav_y = rect.bottom() - 42;
        let labels = ["Atrás", "Home", "Apps", "Ajustes"];
        let btn_w = ((rect.w - 50) / 4).clamp(60, 88);
        let gap = 8;
        let total_w = btn_w * 4 + gap * 3;
        let start_x = rect.x + (rect.w - total_w) / 2;
        let mut rects = [Rect::new(0, 0, 0, 0); 4];
        for (i, label) in labels.iter().enumerate() {
            let br = Rect::new(start_x + (i as i32) * (btn_w + gap), nav_y, btn_w, 30);
            rects[i] = br;
            let bg = if i == 1 {
                theme.accent.with_alpha(if self.connected { 230 } else { 90 })
            } else {
                theme.surface_elevated
            };
            fill_rounded_rect(canvas, br.x, br.y, br.w, br.h, 8, bg);
            if i != 1 {
                stroke_rounded_rect(canvas, br.x, br.y, br.w, br.h, 8, theme.window_border);
            }
            let fg = if i == 1 { Color::WHITE } else { theme.text_primary };
            let lw = measure_text(label, FontStyle::Ui12).0;
            draw_text(canvas, br.x + (br.w - lw) / 2, br.y + 8, label, FontStyle::Ui12, fg);
        }
        self.last_nav_rects.set(rects);

        // Status toast overlay
        if let Some((ref msg, _)) = self.status_toast {
            let tw = measure_text(msg, FontStyle::Ui12).0 + 22;
            let tx = rect.x + (rect.w - tw) / 2;
            let ty = nav_y - 36;
            fill_rounded_rect(canvas, tx, ty, tw, 26, 13, Color::rgba(20, 22, 28, 228));
            stroke_rounded_rect(canvas, tx, ty, tw, 26, 13, Color::rgba(255, 255, 255, 45));
            draw_text(canvas, tx + 11, ty + 6, msg, FontStyle::Ui12, Color::WHITE);
        }
        let _ = glyphs::draw_play;
    }

    fn blit_screen_contents(&self, canvas: &mut Canvas, screen: Rect) {
        let bezel_col = Color::rgb(22, 24, 30);
        if let Some((fw, fh, ref rgba)) = self.frame_rgba {
            if fw == screen.w.max(1) as u32 && fh == screen.h.max(1) as u32 {
                canvas.push_clip(screen);
                canvas.blit_rgba(screen.x, screen.y, screen.w, screen.h, rgba);
                canvas.pop_clip();
            } else {
                let need_resize = {
                    let cache = self.scaled_cache.borrow();
                    !matches!(
                        *cache,
                        Some((seq, cw, ch, _)) if seq == self.frame_seq && cw == screen.w && ch == screen.h
                    )
                };
                if need_resize {
                    let resized = orbyt_gfx::image::resize_rgba_area(
                        rgba,
                        fw,
                        fh,
                        screen.w.max(1) as u32,
                        screen.h.max(1) as u32,
                    );
                    *self.scaled_cache.borrow_mut() =
                        Some((self.frame_seq, screen.w, screen.h, resized));
                }
                if let Some((_, cw, ch, ref cached_rgba)) = *self.scaled_cache.borrow() {
                    if cw == screen.w && ch == screen.h {
                        canvas.push_clip(screen);
                        canvas.blit_rgba(screen.x, screen.y, screen.w, screen.h, cached_rgba);
                        canvas.pop_clip();
                    }
                }
            }
            mask_rounded_corners(canvas, screen, 16, bezel_col);
        }

        if self.connected && !self.in_home && (!self.proj_active || !self.can_control) {
            let banner_w = (screen.w - 20).max(100);
            let banner_h = 28;
            let bx = screen.x + 10;
            let by = screen.bottom() - banner_h - 10;
            fill_rounded_rect(canvas, bx, by, banner_w, banner_h, 14, Color::rgba(16, 18, 24, 215));
            stroke_rounded_rect(canvas, bx, by, banner_w, banner_h, 14, Color::rgba(255, 179, 64, 120));
            let btxt = if !self.proj_active {
                "Activa 'Ver todas las apps' en OrbytLauncher"
            } else {
                "Solo vista · Activa 'Control total' en Ajustes"
            };
            let btw = measure_text(btxt, FontStyle::Ui12).0.min(banner_w - 14);
            draw_text_clipped(
                canvas,
                bx + (banner_w - btw) / 2,
                by + 7,
                banner_w - 14,
                btxt,
                FontStyle::Ui12,
                Color::rgb(255, 214, 120),
            );
        }

        stroke_rounded_rect(canvas, screen.x, screen.y, screen.w, screen.h, 16, Color::rgba(255, 255, 255, 36));
    }

    pub fn render_screen_only(&self, canvas: &mut Canvas, expected_screen: Rect) -> bool {
        if !self.paired
            || !self.connected
            || self.frame_rgba.is_none()
            || self.dragging
            || self.touch_ripple.is_some()
            || self.status_toast.is_some()
        {
            return false;
        }
        if self.last_screen_rect.get() != expected_screen {
            return false;
        }
        self.blit_screen_contents(canvas, expected_screen);
        true
    }

    pub fn on_mouse_down(&mut self, _rect: Rect, mx: i32, my: i32) -> AppAction {
        if !self.paired {
            if self.last_invite_btn_rect.get().contains(mx, my) {
                if !self.server_online {
                    self.ensure_server_ready();
                } else if self.is_nat_ip {
                    self.renew_dhcp_and_qr();
                } else {
                    self.start_continuity_invite();
                    self.show_toast("Invitación enviada al móvil");
                }
            } else if self.last_mode_toggle_rect.get().contains(mx, my) {
                self.show_qr_mode = !self.show_qr_mode;
                if self.show_qr_mode {
                    self.cancel_continuity_invite();
                } else {
                    self.start_continuity_invite();
                }
            } else if self.last_regen_rect.get().contains(mx, my) {
                if self.server_online {
                    self.rotate_session();
                } else {
                    self.ensure_server_ready();
                }
            } else if self.last_dhcp_rect.get().contains(mx, my) {
                self.renew_dhcp_and_qr();
            }
            return AppAction::None;
        }

        if self.last_disconnect_rect.get().contains(mx, my) {
            self.disconnect_phone();
            return AppAction::None;
        }

        let nav_rects = self.last_nav_rects.get();
        let nav_cmds = ["back", "home", "apps", "settings"];
        for (i, nr) in nav_rects.iter().enumerate() {
            if nr.contains(mx, my) {
                if self.connected {
                    let payload = format!("{{\"type\":\"nav\",\"action\":\"{}\"}}", nav_cmds[i]);
                    self.send_input_json(&payload);
                } else {
                    self.show_toast("Esperando conexión con el móvil");
                }
                return AppAction::None;
            }
        }

        let sr = self.last_screen_rect.get();
        if sr.contains(mx, my) {
            if !self.connected {
                self.show_toast("Móvil desconectado");
                return AppAction::None;
            }
            if !self.can_control {
                self.show_toast("Activa 'Control total' en Ajustes de OrbytLauncher");
                return AppAction::None;
            }
            self.dragging = true;
            self.drag_start = (mx, my);
            self.drag_cur = (mx, my);
            self.drag_start_ms = timer::uptime_ms();
        }
        AppAction::None
    }

    pub fn on_mouse_drag(&mut self, _rect: Rect, mx: i32, my: i32) -> bool {
        if !self.dragging {
            return false;
        }
        let sr = self.last_screen_rect.get();
        if sr.w > 0 && sr.h > 0 {
            self.drag_cur = (
                mx.clamp(sr.x, (sr.right() - 1).max(sr.x)),
                my.clamp(sr.y, (sr.bottom() - 1).max(sr.y)),
            );
        }
        true
    }

    pub fn on_mouse_up(&mut self) {
        if !self.dragging {
            return;
        }
        self.dragging = false;
        if !self.connected || !self.can_control {
            return;
        }
        let sr = self.last_screen_rect.get();
        if sr.w <= 0 || sr.h <= 0 {
            return;
        }
        let (sx, sy) = self.drag_start;
        let (ex, ey) = self.drag_cur;
        let dx = ex - sx;
        let dy = ey - sy;
        let dist2 = dx * dx + dy * dy;
        let held_ms = timer::uptime_ms().saturating_sub(self.drag_start_ms);

        let nx1 = (((sx - sr.x) * 10000) / sr.w).clamp(0, 10000);
        let ny1 = (((sy - sr.y) * 10000) / sr.h).clamp(0, 10000);
        let nx2 = (((ex - sr.x) * 10000) / sr.w).clamp(0, 10000);
        let ny2 = (((ey - sr.y) * 10000) / sr.h).clamp(0, 10000);

        if dist2 < 144 {
            let kind = if held_ms >= 550 { "long_press" } else { "tap" };
            let payload = format!(
                "{{\"type\":\"{}\",\"x\":{}.{:04},\"y\":{}.{:04}}}",
                kind,
                nx1 / 10000,
                nx1 % 10000,
                ny1 / 10000,
                ny1 % 10000
            );
            self.send_input_json(&payload);
            self.touch_ripple = Some((ex, ey, timer::uptime_ms()));
        } else {
            let dur = held_ms.clamp(120, 600);
            let payload = format!(
                "{{\"type\":\"swipe\",\"x1\":{}.{:04},\"y1\":{}.{:04},\"x2\":{}.{:04},\"y2\":{}.{:04},\"ms\":{}}}",
                nx1 / 10000,
                nx1 % 10000,
                ny1 / 10000,
                ny1 % 10000,
                nx2 / 10000,
                nx2 % 10000,
                ny2 / 10000,
                ny2 % 10000,
                dur
            );
            self.send_input_json(&payload);
            self.touch_ripple = Some((ex, ey, timer::uptime_ms()));
        }
    }

    pub fn on_scroll(&mut self, _rect: Rect, mx: i32, my: i32, delta: i32) {
        if delta == 0 || !self.paired || !self.connected || !self.can_control {
            return;
        }
        let sr = self.last_screen_rect.get();
        if !sr.contains(mx, my) || sr.w <= 0 || sr.h <= 0 {
            return;
        }
        let nx = (((mx - sr.x) * 10000) / sr.w).clamp(0, 10000);
        let ny = (((my - sr.y) * 10000) / sr.h).clamp(0, 10000);
        let payload = format!(
            "{{\"type\":\"scroll\",\"x\":{}.{:04},\"y\":{}.{:04},\"dy\":{}}}",
            nx / 10000,
            nx % 10000,
            ny / 10000,
            ny % 10000,
            delta
        );
        self.send_input_json(&payload);
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed || !self.paired || !self.connected || !self.can_control {
            return AppAction::None;
        }
        let payload = match key.code {
            KeyCode::Backspace => String::from("{\"type\":\"key\",\"code\":\"backspace\"}"),
            KeyCode::Enter => String::from("{\"type\":\"key\",\"code\":\"enter\"}"),
            KeyCode::Escape => String::from("{\"type\":\"key\",\"code\":\"escape\"}"),
            KeyCode::Left => String::from("{\"type\":\"key\",\"code\":\"left\"}"),
            KeyCode::Right => String::from("{\"type\":\"key\",\"code\":\"right\"}"),
            KeyCode::Up => String::from("{\"type\":\"key\",\"code\":\"up\"}"),
            KeyCode::Down => String::from("{\"type\":\"key\",\"code\":\"down\"}"),
            KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() => {
                format!("{{\"type\":\"key\",\"text\":\"{}\"}}", json_escape_char(c))
            }
            _ => return AppAction::None,
        };
        self.send_input_json(&payload);
        AppAction::None
    }
}

fn mask_rounded_corners(canvas: &mut Canvas, r: Rect, radius: i32, bg: Color) {
    let rad = radius.min(r.w / 2).min(r.h / 2);
    if rad <= 1 {
        return;
    }
    let rad8 = (rad * 8) as i64;
    let r2 = (rad8 * rad8) as u64;
    for dy in 0..rad {
        for dx in 0..rad {
            let mut outside = 0u32;
            for sy in 0..4 {
                let py8 = (dy * 8 + sy * 2 + 1) as i64;
                let ddy = (rad8 - py8).max(0) as u64;
                for sx in 0..4 {
                    let px8 = (dx * 8 + sx * 2 + 1) as i64;
                    let ddx = (rad8 - px8).max(0) as u64;
                    if ddx * ddx + ddy * ddy > r2 {
                        outside += 1;
                    }
                }
            }
            if outside > 0 {
                let alpha = ((outside * 255 + 8) / 16).min(255) as u8;
                canvas.blend_pixel(r.x + dx, r.y + dy, bg, alpha);
                canvas.blend_pixel(r.right() - 1 - dx, r.y + dy, bg, alpha);
                canvas.blend_pixel(r.x + dx, r.bottom() - 1 - dy, bg, alpha);
                canvas.blend_pixel(r.right() - 1 - dx, r.bottom() - 1 - dy, bg, alpha);
            }
        }
    }
    let _ = isqrt_u64;
}

pub fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn query_param(query: &str, key: &str) -> Option<String> {
    if query.is_empty() {
        return None;
    }
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.find('=') {
            Some(idx) => (&pair[..idx], &pair[idx + 1..]),
            None => (pair, ""),
        };
        if url_decode(k) == key {
            return Some(url_decode(v));
        }
    }
    None
}

fn json_escape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ if !ch.is_control() => out.push(ch),
            _ => {}
        }
    }
    out
}

fn json_escape_char(c: char) -> String {
    match c {
        '"' => String::from("\\\""),
        '\\' => String::from("\\\\"),
        _ => {
            let mut s = String::new();
            s.push(c);
            s
        }
    }
}

fn json_str(json: &str, key: &str) -> Option<String> {
    let pat = format!("\"{}\"", key);
    let mut pos = 0usize;
    while let Some(found) = json[pos..].find(&pat) {
        let after = pos + found + pat.len();
        if let Some(after_colon) = json[after..].trim_start().strip_prefix(':') {
            let val = after_colon.trim_start();
            if let Some(rest) = val.strip_prefix('"') {
                let mut out = String::new();
                let mut esc = false;
                for ch in rest.chars() {
                    if esc {
                        esc = false;
                        match ch {
                            'n' => out.push('\n'),
                            '"' => out.push('"'),
                            '\\' => out.push('\\'),
                            '/' => out.push('/'),
                            _ => out.push(ch),
                        }
                    } else if ch == '\\' {
                        esc = true;
                    } else if ch == '"' {
                        break;
                    } else {
                        out.push(ch);
                    }
                }
                return Some(out);
            }
        }
        pos = after;
    }
    None
}

fn json_bool(json: &str, key: &str) -> Option<bool> {
    let pat = format!("\"{}\"", key);
    let found = json.find(&pat)?;
    let val = json[found + pat.len()..].trim_start().strip_prefix(':')?.trim_start();
    if val.starts_with("true") {
        Some(true)
    } else if val.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn json_i64(json: &str, key: &str) -> Option<i64> {
    let pat = format!("\"{}\"", key);
    let found = json.find(&pat)?;
    let val = json[found + pat.len()..].trim_start().strip_prefix(':')?.trim_start();
    let mut digits = String::new();
    for (i, ch) in val.chars().enumerate() {
        if (i == 0 && ch == '-') || ch.is_ascii_digit() {
            digits.push(ch);
        } else {
            break;
        }
    }
    digits.parse::<i64>().ok()
}
