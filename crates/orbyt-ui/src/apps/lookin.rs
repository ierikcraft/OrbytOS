use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::glyphs;
use orbyt_gfx::shapes::{draw_soft_shadow, fill_circle_aa, fill_rounded_rect, fill_rounded_rect_vgradient, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::net::{http_get, http_request};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::timer;

use crate::apps::{AppAction, AppContext};
use crate::prefs;
use crate::theme::Theme;

const FIREBASE_BASE: &str = "https://erikai-a56bf-default-rtdb.europe-west1.firebasedatabase.app";
const ID_ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";

const REACTIONS: [&str; 4] = ["+1", "<3", "Aplauso", "Fuego"];

fn reaction_label(tag: &str) -> String {
    String::from(match tag {
        "+1" => "Me gusta",
        "<3" => "Me encanta",
        "Aplauso" => "Aplausos",
        "Fuego" => "Fuego",
        other => other,
    })
}

struct LobbyLayout {
    card: Rect,
    name: Rect,
    room: Rect,
    create: Rect,
    join: Rect,
}

struct CallLayout {
    stage: Rect,
    bar: Rect,
    btns: [Rect; 5],
    top: Rect,
    copy: Rect,
    chat: Rect,
    picker: Rect,
    input: Rect,
    send: Rect,
}

/// iOS-style grouped text field with a leading label.
#[allow(clippy::too_many_arguments)]
fn draw_field(canvas: &mut Canvas, r: Rect, label: &str, txt: &str, placeholder: &str, focused: bool, blink: bool, dark: bool) {
    let bg = if dark { Color::rgb(48, 49, 54) } else { Color::rgb(242, 242, 247) };
    fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 10, bg);
    if focused {
        stroke_rounded_rect(canvas, r.x - 1, r.y - 1, r.w + 2, r.h + 2, 11, Color::rgba(52, 199, 89, 200));
    }
    let lab = if dark { Color::rgb(152, 152, 159) } else { Color::rgb(110, 110, 115) };
    draw_text(canvas, r.x + 12, r.y + 11, label, FontStyle::Ui12, lab);
    let tx = r.x + 82;
    let tw = r.w - 94;
    let main = if dark { Color::rgb(245, 245, 247) } else { Color::rgb(29, 29, 31) };
    if txt.is_empty() {
        draw_text_clipped(canvas, tx, r.y + 11, tw, placeholder, FontStyle::Ui12, if dark { Color::rgb(99, 99, 104) } else { Color::rgb(174, 174, 178) });
    } else {
        draw_text_clipped(canvas, tx, r.y + 11, tw, txt, FontStyle::Ui12, main);
    }
    if focused && blink {
        let cw = measure_text(txt, FontStyle::Ui12).0.min(tw);
        canvas.fill_rect(tx + cw + 1, r.y + 9, 1, 18, Color::rgb(52, 199, 89));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Lobby,
    InCall,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Caller,
    Callee,
}

impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Role::Caller => "caller",
            Role::Callee => "callee",
        }
    }
}

struct ChatMsg {
    from_me: bool,
    sender: String,
    text: String,
}

pub struct LookInApp {
    /// Focused field selected with Ctrl+A (copy/cut need a selection).
    sel_all: bool,
    mode: ViewMode,
    role: Role,
    name_input: String,
    room_input: String,
    chat_input: String,
    // 0=none, 1=name, 2=room_code, 3=chat
    focus: u8,
    room_id: String,
    remote_name: String,
    connected: bool,
    mic_on: bool,
    cam_on: bool,
    chat_open: bool,
    reaction_picker: bool,
    remote_cam_on: bool,
    remote_mic_on: bool,
    remote_frame: Option<(u32, u32, Vec<u8>)>,
    last_remote_ts: u64,
    local_frame: Option<(u32, u32, Vec<u8>)>,
    seen_msg_keys: Vec<String>,
    messages: Vec<ChatMsg>,
    floating_reaction: Option<(String, u64)>,
    call_start_ms: u64,
    last_poll_ms: u64,
    last_tx_ms: u64,
    status_msg: String,
    status_err: bool,
    frame_seq: u32,
    /// True while LookIn holds the real webcam through CameraKit.
    cam_held: bool,
    cam_seq: u64,
}

impl Drop for LookInApp {
    fn drop(&mut self) {
        if self.cam_held {
            self.cam_held = false;
            crate::orbytscript::terminal_camera_set(false);
        }
    }
}

/// Reintenta encender la webcam como mucho cada 3 s.
fn now_ok_to_retry(last_ms: u64) -> bool {
    orbyt_kernel::timer::uptime_ms().saturating_sub(last_ms) >= 3000 || last_ms == 0
}

impl LookInApp {
    /// Turns the real webcam on/off through CameraKit to match the call state.
    fn sync_camera(&mut self) {
        let want = self.mode == ViewMode::InCall && self.cam_on && !self.room_id.is_empty();
        if want != self.cam_held && (!want || now_ok_to_retry(self.last_tx_ms)) {
            if want {
                self.cam_held = crate::orbytscript::terminal_camera_set(true);
                self.cam_seq = 0;
                if !self.cam_held {
                    // Sin webcam: no se reintenta en cada tick.
                    self.last_tx_ms = orbyt_kernel::timer::uptime_ms();
                }
            } else {
                self.cam_held = false;
                crate::orbytscript::terminal_camera_set(false);
                self.local_frame = None;
            }
        }
    }

    pub fn new() -> Self {
        let p = prefs::snapshot();
        let default_name = if p.user_name.trim().is_empty() {
            String::from("Orbyt")
        } else {
            p.user_name.trim().into()
        };
        Self {
            sel_all: false,
            mode: ViewMode::Lobby,
            role: Role::Caller,
            name_input: default_name,
            room_input: String::new(),
            chat_input: String::new(),
            focus: 2,
            room_id: String::new(),
            remote_name: String::from("Esperando participante..."),
            connected: false,
            mic_on: true,
            cam_on: true,
            chat_open: true,
            reaction_picker: false,
            remote_cam_on: true,
            remote_mic_on: true,
            remote_frame: None,
            last_remote_ts: 0,
            local_frame: None,
            seen_msg_keys: Vec::new(),
            messages: Vec::new(),
            floating_reaction: None,
            call_start_ms: 0,
            last_poll_ms: 0,
            last_tx_ms: 0,
            status_msg: String::new(),
            status_err: false,
            frame_seq: 0,
            cam_held: false,
            cam_seq: 0,
        }
    }

    pub fn in_call(&self) -> bool {
        self.mode == ViewMode::InCall
    }

    pub fn has_selection(&self) -> bool {
        self.sel_all
    }

    pub fn copy_to_clipboard(&self) {
        if !self.sel_all {
            return;
        }
        if self.mode == ViewMode::InCall {
            if self.focus == 3 && !self.chat_input.is_empty() {
                crate::clipboard::set_text(&self.chat_input);
            } else if !self.room_id.is_empty() {
                crate::clipboard::set_text(&self.room_id);
            }
        } else if self.focus == 1 && !self.name_input.is_empty() {
            crate::clipboard::set_text(&self.name_input);
        } else if !self.room_input.is_empty() {
            crate::clipboard::set_text(&self.room_input);
        }
    }

    pub fn cut_to_clipboard(&mut self) {
        if !core::mem::replace(&mut self.sel_all, false) {
            return;
        }
        let buf = match (self.mode, self.focus) {
            (ViewMode::Lobby, 1) => Some(&mut self.name_input),
            (ViewMode::Lobby, _) => Some(&mut self.room_input),
            (ViewMode::InCall, 3) => Some(&mut self.chat_input),
            _ => None,
        };
        if let Some(b) = buf {
            if !b.is_empty() {
                crate::clipboard::set_text(b);
                b.clear();
            }
        }
    }

    pub fn paste_from_clipboard(&mut self) {
        let clip = crate::clipboard::get_text();
        if clip.is_empty() {
            return;
        }
        if self.mode == ViewMode::Lobby {
            if self.focus == 1 {
                for ch in clip.chars().filter(|c| !c.is_control()) {
                    if self.name_input.len() >= 28 {
                        break;
                    }
                    self.name_input.push(ch);
                }
            } else {
                let norm = normalize_room_input(&clip);
                for ch in norm.chars() {
                    if self.room_input.len() >= 32 {
                        break;
                    }
                    self.room_input.push(ch);
                }
            }
        } else if self.focus == 3 {
            for ch in clip.chars().filter(|c| !c.is_control()) {
                if self.chat_input.len() >= 180 {
                    break;
                }
                self.chat_input.push(ch);
            }
        }
    }

    fn reset_call_state(&mut self) {
        self.connected = false;
        self.remote_cam_on = true;
        self.remote_mic_on = true;
        self.remote_frame = None;
        self.last_remote_ts = 0;
        self.local_frame = None;
        self.seen_msg_keys.clear();
        self.messages.clear();
        self.chat_input.clear();
        self.reaction_picker = false;
        self.floating_reaction = None;
    }

    fn display_name(&self) -> String {
        let t = self.name_input.trim();
        if t.is_empty() {
            String::from("Orbyt")
        } else {
            String::from(t)
        }
    }

    fn create_room(&mut self) {
        if !prefs::is_network_allowed() {
            self.status_msg = String::from("Sin conexión de red");
            self.status_err = true;
            return;
        }
        self.status_err = false;
        self.status_msg = String::from("Creando sala...");
        let id = gen_room_id();
        let name = self.display_name();
        let now = timer::uptime_ms() + 1_700_000_000_000;
        let payload = format!(
            "{{\"createdAt\":{},\"status\":\"waiting\",\"transport\":\"relay\",\"host\":{{\"name\":\"{}\",\"client\":\"orbytos\"}}}}",
            now,
            json_escape(&name)
        );
        match fb_request("PUT", &format!("rooms/{}", id), Some(&payload)) {
            Ok(_) => {
                self.reset_call_state();
                self.mode = ViewMode::InCall;
                self.role = Role::Caller;
                self.room_id = id;
                self.remote_name = String::from("Esperando participante...");
                self.call_start_ms = timer::uptime_ms();
                self.last_poll_ms = 0;
                self.last_tx_ms = 0;
                self.status_msg.clear();
            }
            Err(e) => {
                self.status_msg = format!("Error creando sala: {}", e);
                self.status_err = true;
            }
        }
    }

    fn join_room(&mut self) {
        if !prefs::is_network_allowed() {
            self.status_msg = String::from("Sin conexión de red");
            self.status_err = true;
            return;
        }
        let rid = normalize_room_input(&self.room_input);
        if rid.len() < 4 || rid.len() > 40 {
            self.status_msg = String::from("Introduce un código válido (ej. abc-defg-hij)");
            self.status_err = true;
            return;
        }
        self.status_err = false;
        self.status_msg = String::from("Conectando a la sala...");
        match fb_request("GET", &format!("rooms/{}", rid), None) {
            Ok(body) => {
                let trim = body.trim();
                if trim.is_empty() || trim == "null" {
                    self.status_msg = String::from("La sala no existe o finalizó.");
                    self.status_err = true;
                    return;
                }
                let host_name = json_find_nested_str(trim, "host", "name")
                    .or_else(|| json_find_str(trim, "name"))
                    .unwrap_or_else(|| String::from("Anfitrión"));
                let name = self.display_name();
                let now = timer::uptime_ms() + 1_700_000_000_000;
                let guest_json = format!(
                    "{{\"name\":\"{}\",\"client\":\"orbytos\",\"joinedAt\":{}}}",
                    json_escape(&name),
                    now
                );
                if fb_request("PUT", &format!("rooms/{}/guest", rid), Some(&guest_json)).is_err() {
                    self.status_msg = String::from("No se pudo reclamar la plaza de invitado.");
                    self.status_err = true;
                    return;
                }
                let _ = fb_request(
                    "PATCH",
                    &format!("rooms/{}", rid),
                    Some("{\"status\":\"connecting\",\"transport\":\"relay\"}"),
                );
                self.reset_call_state();
                self.mode = ViewMode::InCall;
                self.role = Role::Callee;
                self.room_id = rid;
                self.remote_name = host_name;
                self.connected = true;
                self.call_start_ms = timer::uptime_ms();
                self.last_poll_ms = 0;
                self.last_tx_ms = 0;
                self.focus = 3;
                self.status_msg.clear();
                self.send_relay_state();
            }
            Err(e) => {
                self.status_msg = format!("Error conectando: {}", e);
                self.status_err = true;
            }
        }
    }

    fn send_relay_state(&self) {
        if self.room_id.is_empty() {
            return;
        }
        let body = format!(
            "{{\"t\":\"state\",\"sender\":\"{}\",\"mic\":{},\"cam\":{},\"screen\":false,\"recording\":false,\"name\":\"{}\",\"ts\":{}}}",
            self.role.as_str(),
            self.mic_on,
            self.cam_on,
            json_escape(&self.display_name()),
            timer::uptime_ms()
        );
        let _ = fb_request("POST", &format!("rooms/{}/relay/messages", self.room_id), Some(&body));
    }

    fn send_chat(&mut self) {
        let msg = self.chat_input.trim();
        if msg.is_empty() || self.room_id.is_empty() {
            return;
        }
        let clean = String::from(msg);
        self.chat_input.clear();
        self.messages.push(ChatMsg {
            from_me: true,
            sender: String::from("Tú"),
            text: clean.clone(),
        });
        let now = timer::uptime_ms();
        let body = format!(
            "{{\"t\":\"chat\",\"sender\":\"{}\",\"id\":\"o-{}\",\"text\":\"{}\",\"ts\":{}}}",
            self.role.as_str(),
            now,
            json_escape(&clean),
            now
        );
        let _ = fb_request("POST", &format!("rooms/{}/relay/messages", self.room_id), Some(&body));
    }

    fn send_reaction(&mut self, tag: &str) {
        self.reaction_picker = false;
        self.floating_reaction = Some((String::from(tag), timer::uptime_ms()));
        if self.room_id.is_empty() {
            return;
        }
        let body = format!(
            "{{\"t\":\"reaction\",\"sender\":\"{}\",\"emoji\":\"{}\",\"ts\":{}}}",
            self.role.as_str(),
            json_escape(tag),
            timer::uptime_ms()
        );
        let _ = fb_request("POST", &format!("rooms/{}/relay/messages", self.room_id), Some(&body));
    }

    fn hangup(&mut self, notify_remote: bool) {
        if notify_remote && !self.room_id.is_empty() {
            let bye = format!(
                "{{\"t\":\"bye\",\"sender\":\"{}\",\"ts\":{}}}",
                self.role.as_str(),
                timer::uptime_ms()
            );
            let _ = fb_request("POST", &format!("rooms/{}/relay/messages", self.room_id), Some(&bye));
            let _ = fb_request("DELETE", &format!("rooms/{}", self.room_id), None);
        }
        self.mode = ViewMode::Lobby;
        self.room_id.clear();
        self.reset_call_state();
        self.focus = 2;
        self.status_err = false;
        self.status_msg = String::from(if notify_remote {
            "Llamada finalizada."
        } else {
            "El participante ha abandonado la sala."
        });
    }

    pub fn tick(&mut self) -> bool {
        self.sync_camera();
        if self.mode != ViewMode::InCall || self.room_id.is_empty() || !prefs::is_network_allowed() {
            return false;
        }
        let now = timer::uptime_ms();
        let mut changed = false;

        if let Some((_, t0)) = self.floating_reaction {
            if now.saturating_sub(t0) >= 3200 {
                self.floating_reaction = None;
                changed = true;
            }
        }

        // 1. Poll room state, incoming messages & remote video frame
        if now.saturating_sub(self.last_poll_ms) >= 480 {
            self.last_poll_ms = now;
            if let Ok(body) = fb_request("GET", &format!("rooms/{}", self.room_id), None) {
                let trim = body.trim();
                if trim.is_empty() || trim == "null" {
                    self.hangup(false);
                    return true;
                }
                if self.role == Role::Caller && !self.connected {
                    if let Some(gname) = json_find_nested_str(trim, "guest", "name") {
                        self.remote_name = gname;
                        self.connected = true;
                        let _ = fb_request("PATCH", &format!("rooms/{}", self.room_id), Some("{\"status\":\"in-call\"}"));
                        self.send_relay_state();
                        changed = true;
                    }
                }
                let remote_frame_key = match self.role {
                    Role::Caller => "guestFrame",
                    Role::Callee => "hostFrame",
                };
                if let Some((fts, b64)) = extract_frame_tuple(trim, remote_frame_key) {
                    if fts != self.last_remote_ts {
                        self.last_remote_ts = fts;
                        let raw_b64 = b64.find("base64,").map(|i| &b64[i + 7..]).unwrap_or(&b64);
                        if let Some(img) = b64_decode(raw_b64) {
                            if let Ok(dec) = orbyt_gfx::image::decode_image(&img) {
                                self.remote_frame = Some((dec.width, dec.height, dec.rgba));
                                changed = true;
                            }
                        }
                    }
                }
                if let Some(msgs_slice) = extract_object_slice(trim, "\"messages\"") {
                    let parsed = parse_relay_messages(msgs_slice);
                    for (k, obj) in parsed {
                        if self.seen_msg_keys.contains(&k) {
                            continue;
                        }
                        self.seen_msg_keys.push(k);
                        let sender_role = json_find_str(&obj, "sender").unwrap_or_default();
                        if sender_role == self.role.as_str() {
                            continue;
                        }
                        let ty = json_find_str(&obj, "t").unwrap_or_default();
                        match ty.as_str() {
                            "chat" => {
                                if let Some(txt) = json_find_str(&obj, "text") {
                                    self.messages.push(ChatMsg {
                                        from_me: false,
                                        sender: self.remote_name.clone(),
                                        text: txt,
                                    });
                                    changed = true;
                                }
                            }
                            "reaction" => {
                                if let Some(em) = json_find_str(&obj, "emoji") {
                                    self.floating_reaction = Some((em, now));
                                    changed = true;
                                }
                            }
                            "state" => {
                                if let Some(nm) = json_find_str(&obj, "name") {
                                    if !nm.trim().is_empty() {
                                        self.remote_name = nm;
                                    }
                                }
                                if let Some(c) = json_find_bool(&obj, "cam") {
                                    self.remote_cam_on = c;
                                }
                                if let Some(m) = json_find_bool(&obj, "mic") {
                                    self.remote_mic_on = m;
                                }
                                changed = true;
                            }
                            "bye" => {
                                self.hangup(false);
                                return true;
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        // 2. Envía el frame local de la webcam USB (driver UVC del kernel) mientras la cámara está encendida.
        if self.cam_on && self.cam_held && now.saturating_sub(self.last_tx_ms) >= 450 {
            self.last_tx_ms = now;
            self.frame_seq = self.frame_seq.wrapping_add(1);
            let mut seq = self.cam_seq;
            if let crate::orbytscript::CamPoll::Frame(w, h, rgba) = crate::orbytscript::poll_camera_frame(&mut seq) {
                self.local_frame = Some((w, h, rgba));
                changed = true;
            }
            self.cam_seq = seq;
            // MJPEG: el frame de la cámara ya es un JPEG y se envía tal cual.
            if let Some((_, jpg)) = orbyt_kernel::usb::camera::jpeg_after(0) {
                let frame_slot = match self.role {
                    Role::Caller => "hostFrame",
                    Role::Callee => "guestFrame",
                };
                let body = format!(
                    "{{\"data\":\"data:image/jpeg;base64,{}\",\"ts\":{}}}",
                    b64_encode(&jpg),
                    now
                );
                let _ = fb_request("PUT", &format!("rooms/{}/relay/{}", self.room_id, frame_slot), Some(&body));
                changed = true;
            }
        }

        changed
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        if self.mode == ViewMode::Lobby {
            self.render_lobby(canvas, rect, theme, ctx);
        } else {
            self.render_call(canvas, rect, ctx);
        }
    }

    fn lobby_layout(rect: Rect) -> LobbyLayout {
        let card_w = (rect.w - 64).clamp(300, 420);
        let card_h = 392;
        let card = Rect::new(rect.x + (rect.w - card_w) / 2, rect.y + ((rect.h - card_h) / 2).max(12), card_w, card_h);
        let ix = card.x + 24;
        let iw = card.w - 48;
        let name = Rect::new(ix, card.y + 168, iw, 36);
        let room = Rect::new(ix, card.y + 212, iw, 36);
        let create = Rect::new(ix, card.y + 266, iw, 40);
        let join = Rect::new(ix, card.y + 314, iw, 40);
        LobbyLayout { card, name, room, create, join }
    }

    fn render_lobby(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        let dark = theme.mode == crate::theme::ThemeMode::Dark;
        let bg = if dark { Color::rgb(22, 23, 26) } else { Color::rgb(242, 242, 247) };
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, bg);
        let lay = Self::lobby_layout(rect);
        let card_bg = if dark { Color::rgb(36, 37, 41) } else { Color::WHITE };
        draw_soft_shadow(canvas, lay.card.x, lay.card.y, lay.card.w, lay.card.h, 18, 14, if dark { 90 } else { 38 });
        fill_rounded_rect(canvas, lay.card.x, lay.card.y, lay.card.w, lay.card.h, 18, card_bg);

        // Green FaceTime-style badge with a camera symbol
        let bcx = lay.card.x + lay.card.w / 2;
        let bcy = lay.card.y + 52;
        fill_rounded_rect_vgradient(canvas, bcx - 30, bcy - 30, 60, 60, 16, Color::rgb(94, 224, 120), Color::rgb(40, 190, 80));
        glyphs::draw_video(canvas, bcx, bcy, 32, Color::WHITE);

        let title = "LookIn";
        let tw = measure_text(title, FontStyle::Display32).0;
        let text_main = if dark { Color::rgb(245, 245, 247) } else { Color::rgb(29, 29, 31) };
        let text_sub = if dark { Color::rgb(152, 152, 159) } else { Color::rgb(110, 110, 115) };
        draw_text(canvas, bcx - tw / 2, lay.card.y + 94, title, FontStyle::Display32, text_main);
        let sub = "Videollamadas con OrbytOS y la web";
        let sw = measure_text(sub, FontStyle::Ui12).0;
        draw_text(canvas, bcx - sw / 2, lay.card.y + 136, sub, FontStyle::Ui12, text_sub);

        draw_field(canvas, lay.name, "Nombre", &self.name_input, "Tu nombre", self.focus == 1, ctx.cursor_blink_on, dark);
        draw_field(canvas, lay.room, "Enlace", &self.room_input, "Código o enlace de la sala", self.focus == 2, ctx.cursor_blink_on, dark);

        // Primary: green pill; secondary: tinted pill
        let green = Color::rgb(52, 199, 89);
        fill_rounded_rect(canvas, lay.create.x, lay.create.y, lay.create.w, lay.create.h, lay.create.h / 2, green);
        glyphs::draw_video(canvas, lay.create.x + lay.create.w / 2 - 62, lay.create.y + lay.create.h / 2, 18, Color::WHITE);
        let cl = "Nueva llamada";
        draw_text(canvas, lay.create.x + lay.create.w / 2 - 44, lay.create.y + 11, cl, FontStyle::Ui14Bold, Color::WHITE);

        let join_bg = if dark { Color::rgba(52, 199, 89, 40) } else { Color::rgba(52, 199, 89, 30) };
        fill_rounded_rect(canvas, lay.join.x, lay.join.y, lay.join.w, lay.join.h, lay.join.h / 2, join_bg);
        let jl = "Unirse con enlace";
        let jw = measure_text(jl, FontStyle::Ui14Bold).0;
        draw_text(canvas, lay.join.x + (lay.join.w - jw) / 2, lay.join.y + 11, jl, FontStyle::Ui14Bold, if dark { Color::rgb(100, 220, 130) } else { Color::rgb(36, 150, 64) });

        let (msg, col) = if !self.status_msg.is_empty() {
            (self.status_msg.as_str(), if self.status_err { Color::rgb(255, 69, 58) } else { green })
        } else {
            ("Funciona con l.erikhub.com y otros equipos OrbytOS", text_sub)
        };
        let mw = measure_text(msg, FontStyle::Ui12).0.min(rect.w - 24);
        draw_text_clipped(canvas, rect.x + (rect.w - mw) / 2, lay.card.bottom() + 14, rect.w - 24, msg, FontStyle::Ui12, col);
    }

    fn call_layout(&self, rect: Rect) -> CallLayout {
        let chat_w = if self.chat_open && rect.w >= 560 { 250 } else { 0 };
        let stage = Rect::new(rect.x, rect.y, rect.w - chat_w, rect.h);
        let n = 5;
        let bsz = 44;
        let gap = 14;
        let bar_w = n * bsz + (n - 1) * gap + 28;
        let bar = Rect::new(stage.x + (stage.w - bar_w) / 2, stage.bottom() - bsz - 30, bar_w, bsz + 16);
        let mut btns = [Rect::new(0, 0, 0, 0); 5];
        for (i, b) in btns.iter_mut().enumerate() {
            *b = Rect::new(bar.x + 14 + i as i32 * (bsz + gap), bar.y + 8, bsz, bsz);
        }
        let top = Rect::new(stage.x + 14, stage.y + 14, (stage.w - 28).min(420), 40);
        let copy = Rect::new(top.right() - 40, top.y + 6, 30, 28);
        let chat = Rect::new(stage.right(), rect.y, chat_w, rect.h);
        let picker = Rect::new(btns[2].x + bsz / 2 - 164, bar.y - 52, 328, 42);
        let input = Rect::new(chat.x + 12, chat.bottom() - 48, chat.w - 60, 34);
        let send = Rect::new(input.right() + 8, input.y + 2, 30, 30);
        CallLayout { stage, bar, btns, top, copy, chat, picker, input, send }
    }

    fn render_call(&self, canvas: &mut Canvas, rect: Rect, ctx: &AppContext) {
        let lay = self.call_layout(rect);
        let stage = lay.stage;
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, Color::rgb(12, 12, 14));

        // Full-bleed remote video
        if self.connected && self.remote_cam_on {
            if let Some((fw, fh, ref rgba)) = self.remote_frame {
                let src = cover_crop(fw as i32, fh as i32, stage.w, stage.h);
                canvas.blit_rgba_scaled(stage.x, stage.y, stage.w, stage.h, fw as i32, fh as i32, rgba, src, 255);
            } else {
                draw_avatar_stage(canvas, stage, &self.remote_name, "Recibiendo vídeo…");
            }
        } else {
            let sub = if !self.connected { "Comparte el enlace para que se unan" } else { "Cámara desactivada" };
            draw_avatar_stage(canvas, stage, &self.remote_name, sub);
        }

        // Top-left glass pill: who + timer + copy link
        let t = lay.top;
        fill_rounded_rect(canvas, t.x, t.y, t.w, t.h, t.h / 2, Color::rgba(30, 30, 34, 190));
        let dot = if self.connected { Color::rgb(52, 199, 89) } else { Color::rgb(255, 159, 10) };
        fill_circle_aa(canvas, t.x + 20, t.y + 20, 5, dot);
        let secs = timer::uptime_ms().saturating_sub(self.call_start_ms) / 1000;
        let who = if self.connected { self.remote_name.clone() } else { format!("Sala {}", self.room_id) };
        draw_text_clipped(canvas, t.x + 34, t.y + 6, t.w - 90, &who, FontStyle::Ui14Bold, Color::WHITE);
        let sub = if self.connected { format!("{:02}:{:02}", secs / 60, secs % 60) } else { String::from("Esperando…") };
        draw_text_clipped(canvas, t.x + 34, t.y + 23, t.w - 90, &sub, FontStyle::Ui12, Color::rgb(190, 190, 196));
        fill_rounded_rect(canvas, lay.copy.x, lay.copy.y, lay.copy.w, lay.copy.h, 8, Color::rgba(255, 255, 255, 30));
        glyphs::draw_copy(canvas, lay.copy.x + lay.copy.w / 2, lay.copy.y + lay.copy.h / 2, 16, Color::WHITE);

        // Remote mute badge
        if self.connected && !self.remote_mic_on {
            let bx = stage.x + 14;
            let by = t.bottom() + 8;
            fill_rounded_rect(canvas, bx, by, 34, 28, 14, Color::rgba(30, 30, 34, 190));
            glyphs::draw_mic(canvas, bx + 17, by + 14, 16, Color::WHITE);
            glyphs::draw_slash(canvas, bx + 17, by + 14, 16, Color::WHITE, Color::rgba(30, 30, 34, 255));
        }

        // Self-view PiP (top-right), rounded like FaceTime
        let pip_w = (stage.w / 4).clamp(110, 190);
        let pip_h = (pip_w * 3) / 4;
        let pip = Rect::new(stage.right() - pip_w - 16, stage.y + 16, pip_w, pip_h);
        draw_soft_shadow(canvas, pip.x, pip.y, pip.w, pip.h, 12, 10, 110);
        fill_rounded_rect(canvas, pip.x, pip.y, pip.w, pip.h, 12, Color::rgb(44, 44, 48));
        if self.cam_on {
            if let Some((lw, lh, ref rgba)) = self.local_frame {
                let src = cover_crop(lw as i32, lh as i32, pip.w, pip.h);
                canvas.blit_rgba_scaled(pip.x, pip.y, pip.w, pip.h, lw as i32, lh as i32, rgba, src, 255);
            } else {
                draw_text_clipped(canvas, pip.x + 10, pip.y + pip.h / 2 - 7, pip.w - 20, "Encendiendo cámara…", FontStyle::Ui12, Color::rgb(190, 190, 196));
            }
        } else {
            glyphs::draw_video(canvas, pip.x + pip.w / 2, pip.y + pip.h / 2, 26, Color::rgb(150, 150, 156));
            glyphs::draw_slash(canvas, pip.x + pip.w / 2, pip.y + pip.h / 2, 26, Color::rgb(150, 150, 156), Color::rgb(44, 44, 48));
        }
        stroke_rounded_rect(canvas, pip.x, pip.y, pip.w, pip.h, 12, Color::rgba(255, 255, 255, 60));

        // Floating reaction
        if let Some((ref tag, _)) = self.floating_reaction {
            let label = reaction_label(tag);
            let rw = measure_text(&label, FontStyle::Ui14Bold).0 + 32;
            let rx = stage.x + (stage.w - rw) / 2;
            let ry = stage.y + stage.h / 3;
            fill_rounded_rect(canvas, rx, ry, rw, 36, 18, Color::rgba(30, 30, 34, 210));
            draw_text(canvas, rx + 16, ry + 10, &label, FontStyle::Ui14Bold, Color::WHITE);
        }

        // Reaction picker (above the bar)
        if self.reaction_picker {
            let p = lay.picker;
            fill_rounded_rect(canvas, p.x, p.y, p.w, p.h, p.h / 2, Color::rgba(44, 44, 48, 240));
            for (i, &tag) in REACTIONS.iter().enumerate() {
                let b = Rect::new(p.x + 8 + i as i32 * 80, p.y + 6, 74, 30);
                fill_rounded_rect(canvas, b.x, b.y, b.w, b.h, 15, Color::rgba(255, 255, 255, 22));
                let l = reaction_label(tag);
                let lw = measure_text(&l, FontStyle::Ui12).0;
                draw_text(canvas, b.x + (b.w - lw) / 2, b.y + 8, &l, FontStyle::Ui12, Color::WHITE);
            }
        }

        // Bottom floating control bar (glass) with round buttons
        let bar = lay.bar;
        fill_rounded_rect(canvas, bar.x, bar.y, bar.w, bar.h, bar.h / 2, Color::rgba(38, 38, 42, 215));
        stroke_rounded_rect(canvas, bar.x, bar.y, bar.w, bar.h, bar.h / 2, Color::rgba(255, 255, 255, 30));
        let off_bg = Color::rgb(235, 235, 240);
        let on_bg = Color::rgba(255, 255, 255, 40);
        for (i, b) in lay.btns.iter().enumerate() {
            let (gx, gy) = (b.x + b.w / 2, b.y + b.h / 2);
            let r = b.w / 2;
            match i {
                0 => {
                    let bg = if self.mic_on { on_bg } else { off_bg };
                    let fg = if self.mic_on { Color::WHITE } else { Color::rgb(28, 28, 30) };
                    fill_circle_aa(canvas, gx, gy, r, bg);
                    glyphs::draw_mic(canvas, gx, gy, 22, fg);
                    if !self.mic_on {
                        glyphs::draw_slash(canvas, gx, gy, 22, fg, bg);
                    }
                }
                1 => {
                    let bg = if self.cam_on { on_bg } else { off_bg };
                    let fg = if self.cam_on { Color::WHITE } else { Color::rgb(28, 28, 30) };
                    fill_circle_aa(canvas, gx, gy, r, bg);
                    glyphs::draw_video(canvas, gx, gy, 22, fg);
                    if !self.cam_on {
                        glyphs::draw_slash(canvas, gx, gy, 22, fg, bg);
                    }
                }
                2 => {
                    fill_circle_aa(canvas, gx, gy, r, if self.reaction_picker { off_bg } else { on_bg });
                    glyphs::draw_smile(canvas, gx, gy, 22, if self.reaction_picker { Color::rgb(28, 28, 30) } else { Color::WHITE });
                }
                3 => {
                    fill_circle_aa(canvas, gx, gy, r, if self.chat_open { off_bg } else { on_bg });
                    glyphs::draw_bubble(canvas, gx, gy, 22, if self.chat_open { Color::rgb(28, 28, 30) } else { Color::WHITE });
                }
                _ => {
                    fill_circle_aa(canvas, gx, gy, r, Color::rgb(255, 59, 48));
                    glyphs::draw_hangup(canvas, gx, gy, 24, Color::WHITE);
                }
            }
        }

        // Messages sidebar
        if lay.chat.w > 0 {
            let c = lay.chat;
            canvas.fill_rect(c.x, c.y, c.w, c.h, Color::rgb(28, 28, 30));
            canvas.fill_rect(c.x, c.y, 1, c.h, Color::rgba(255, 255, 255, 26));
            draw_text(canvas, c.x + 16, c.y + 14, "Mensajes", FontStyle::Ui14Bold, Color::WHITE);
            let vp = Rect::new(c.x + 8, c.y + 44, c.w - 16, (c.h - 104).max(20));
            canvas.push_clip(vp);
            let mut y = vp.bottom() - 6;
            for m in self.messages.iter().rev() {
                let tw = measure_text(&m.text, FontStyle::Ui12).0.min(vp.w - 40);
                let bw = tw + 24;
                let bh = 30;
                y -= bh + if m.from_me { 6 } else { 20 };
                if y + bh + 20 < vp.y {
                    break;
                }
                let (bx, bg) = if m.from_me {
                    (vp.right() - bw - 4, Color::rgb(10, 132, 255))
                } else {
                    (vp.x + 4, Color::rgb(58, 58, 60))
                };
                if !m.from_me {
                    draw_text_clipped(canvas, bx + 8, y + bh + 2, vp.w - 16, &m.sender, FontStyle::Ui12, Color::rgb(142, 142, 147));
                }
                fill_rounded_rect(canvas, bx, y, bw, bh, 15, bg);
                draw_text_clipped(canvas, bx + 12, y + 8, bw - 20, &m.text, FontStyle::Ui12, Color::WHITE);
            }
            canvas.pop_clip();
            let inp = lay.input;
            fill_rounded_rect(canvas, inp.x, inp.y, inp.w, inp.h, inp.h / 2, Color::rgb(44, 44, 46));
            stroke_rounded_rect(canvas, inp.x, inp.y, inp.w, inp.h, inp.h / 2, if self.focus == 3 { Color::rgb(10, 132, 255) } else { Color::rgba(255, 255, 255, 30) });
            if self.chat_input.is_empty() {
                draw_text(canvas, inp.x + 14, inp.y + 10, "iMessage…", FontStyle::Ui12, Color::rgb(120, 120, 126));
            } else {
                draw_text_clipped(canvas, inp.x + 14, inp.y + 10, inp.w - 24, &self.chat_input, FontStyle::Ui12, Color::WHITE);
            }
            if self.focus == 3 && ctx.cursor_blink_on {
                let cw = measure_text(&self.chat_input, FontStyle::Ui12).0.min(inp.w - 26);
                canvas.fill_rect(inp.x + 15 + cw, inp.y + 9, 1, 16, Color::rgb(10, 132, 255));
            }
            let sd = lay.send;
            let can_send = !self.chat_input.trim().is_empty();
            glyphs::draw_send(
                canvas,
                sd.x + sd.w / 2,
                sd.y + sd.h / 2,
                28,
                if can_send { Color::rgb(10, 132, 255) } else { Color::rgb(72, 72, 74) },
                Color::WHITE,
            );
        }
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        if self.mode == ViewMode::Lobby {
            let lay = Self::lobby_layout(rect);
            if lay.name.contains(mx, my) {
                self.focus = 1;
            } else if lay.room.contains(mx, my) {
                self.focus = 2;
            } else if lay.create.contains(mx, my) {
                self.create_room();
            } else if lay.join.contains(mx, my) {
                self.join_room();
            } else {
                self.focus = 0;
            }
            return AppAction::None;
        }

        let lay = self.call_layout(rect);
        if lay.copy.contains(mx, my) {
            crate::clipboard::set_text(&self.room_id);
            return AppAction::None;
        }
        if self.reaction_picker && lay.picker.contains(mx, my) {
            for (i, &tag) in REACTIONS.iter().enumerate() {
                if Rect::new(lay.picker.x + 8 + i as i32 * 80, lay.picker.y + 6, 74, 30).contains(mx, my) {
                    self.send_reaction(tag);
                    self.reaction_picker = false;
                    return AppAction::None;
                }
            }
            return AppAction::None;
        }
        for (i, b) in lay.btns.iter().enumerate() {
            let (dx, dy) = (mx - (b.x + b.w / 2), my - (b.y + b.h / 2));
            if dx * dx + dy * dy <= (b.w / 2 + 2) * (b.w / 2 + 2) {
                match i {
                    0 => {
                        self.mic_on = !self.mic_on;
                        self.send_relay_state();
                    }
                    1 => {
                        self.cam_on = !self.cam_on;
                        self.send_relay_state();
                    }
                    2 => self.reaction_picker = !self.reaction_picker,
                    3 => self.chat_open = !self.chat_open,
                    _ => self.hangup(true),
                }
                return AppAction::None;
            }
        }
        if lay.chat.w > 0 {
            if lay.input.contains(mx, my) {
                self.focus = 3;
                return AppAction::None;
            }
            if lay.send.contains(mx, my) {
                self.send_chat();
                self.focus = 3;
                return AppAction::None;
            }
        }
        self.focus = 0;
        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if !(key.ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C') | KeyCode::Char('x') | KeyCode::Char('X') | KeyCode::Char('a') | KeyCode::Char('A'))) {
            self.sel_all = false;
        }
        if key.ctrl {
            match key.code {
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    self.sel_all = true;
                    return AppAction::None;
                }
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    self.copy_to_clipboard();
                    return AppAction::None;
                }
                KeyCode::Char('x') | KeyCode::Char('X') => {
                    self.cut_to_clipboard();
                    return AppAction::None;
                }
                KeyCode::Char('v') | KeyCode::Char('V') => {
                    self.paste_from_clipboard();
                    return AppAction::None;
                }
                _ => {}
            }
        }

        match self.mode {
            ViewMode::Lobby => match key.code {
                KeyCode::Tab => self.focus = if self.focus == 1 { 2 } else { 1 },
                KeyCode::Backspace => {
                    if self.focus == 1 {
                        self.name_input.pop();
                    } else if self.focus == 2 {
                        self.room_input.pop();
                    }
                }
                KeyCode::Enter => {
                    if self.room_input.trim().is_empty() {
                        self.create_room();
                    } else {
                        self.join_room();
                    }
                }
                KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() => {
                    if self.focus == 1 && self.name_input.len() < 28 {
                        self.name_input.push(c);
                    } else if self.focus == 2 && self.room_input.len() < 36 {
                        self.room_input.push(c);
                    }
                }
                _ => {}
            },
            ViewMode::InCall => match key.code {
                KeyCode::Backspace if self.focus == 3 => {
                    self.chat_input.pop();
                }
                KeyCode::Enter if self.focus == 3 => self.send_chat(),
                KeyCode::Char(c) if self.focus == 3 && !key.ctrl && !key.alt && !c.is_control() && self.chat_input.len() < 180 => {
                    self.chat_input.push(c);
                }
                _ => {}
            },
        }
        AppAction::None
    }
}

fn draw_dark_input(canvas: &mut Canvas, r: Rect, txt: &str, placeholder: &str, focused: bool, blink: bool) {
    fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 7, Color::rgb(17, 19, 32));
    stroke_rounded_rect(
        canvas,
        r.x,
        r.y,
        r.w,
        r.h,
        7,
        if focused { Color::rgb(139, 92, 246) } else { Color::rgba(255, 255, 255, 36) },
    );
    let tx = r.x + 10;
    let ty = r.y + (r.h - 14) / 2;
    let av = (r.w - 20).max(16);
    if txt.is_empty() {
        draw_text_clipped(canvas, tx, ty, av, placeholder, FontStyle::Ui12, Color::rgb(112, 120, 150));
        if focused && blink {
            canvas.fill_rect(tx, r.y + 7, 2, r.h - 14, Color::rgb(139, 92, 246));
        }
    } else {
        draw_text_clipped(canvas, tx, ty, av - 4, txt, FontStyle::Ui12, Color::WHITE);
        if focused && blink {
            let tw = measure_text(txt, FontStyle::Ui12).0.min(av - 4);
            canvas.fill_rect(tx + tw + 1, r.y + 7, 2, r.h - 14, Color::rgb(139, 92, 246));
        }
    }
}

fn draw_avatar_stage(canvas: &mut Canvas, stage: Rect, name: &str, sub: &str) {
    let cx = stage.x + stage.w / 2;
    let cy = stage.y + stage.h / 2 - 14;
    fill_circle_aa(canvas, cx, cy, 40, Color::rgb(142, 142, 147));
    fill_circle_aa(canvas, cx, cy, 38, Color::rgb(99, 99, 104));
    let ch = name.chars().next().unwrap_or('L').to_ascii_uppercase();
    let mut buf = [0u8; 4];
    let s = ch.encode_utf8(&mut buf);
    let lw = measure_text(s, FontStyle::Display32).0;
    draw_text(canvas, cx - lw / 2, cy - 16, s, FontStyle::Display32, Color::WHITE);
    let nw = measure_text(name, FontStyle::Ui14Bold).0;
    draw_text(canvas, cx - nw / 2, cy + 44, name, FontStyle::Ui14Bold, Color::WHITE);
    let sw = measure_text(sub, FontStyle::Ui12).0;
    draw_text_clipped(canvas, (cx - sw / 2).max(stage.x + 12), cy + 66, stage.w - 24, sub, FontStyle::Ui12, Color::rgb(174, 174, 178));
}

fn gen_room_id() -> String {
    let mut s = timer::ticks() ^ (timer::uptime_ms().wrapping_mul(6364136223846793005)) ^ 0x4C4F_4F4B;
    let mut chars = [b'a'; 10];
    for c in &mut chars {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let idx = ((s >> 32) as usize) % ID_ALPHABET.len();
        *c = ID_ALPHABET[idx];
    }
    format!(
        "{}-{}-{}",
        core::str::from_utf8(&chars[0..3]).unwrap_or("orb"),
        core::str::from_utf8(&chars[3..7]).unwrap_or("call"),
        core::str::from_utf8(&chars[7..10]).unwrap_or("777")
    )
}

/// Source rectangle that fills a `dw`×`dh` box with an `sw`×`sh` image without distortion
/// (centered crop, like FaceTime's full-bleed video).
fn cover_crop(sw: i32, sh: i32, dw: i32, dh: i32) -> (i32, i32, i32, i32) {
    if sw <= 0 || sh <= 0 || dw <= 0 || dh <= 0 {
        return (0, 0, sw.max(1), sh.max(1));
    }
    if (sw as i64) * (dh as i64) > (sh as i64) * (dw as i64) {
        let cw = ((sh as i64) * (dw as i64) / (dh as i64)) as i32;
        ((sw - cw) / 2, 0, cw.max(1), sh)
    } else {
        let ch = ((sw as i64) * (dh as i64) / (dw as i64)) as i32;
        (0, (sh - ch) / 2, sw, ch.max(1))
    }
}

fn normalize_room_input(raw: &str) -> String {
    let t = raw.trim();
    if let Some(pos) = t.find("room=") {
        let rest = &t[pos + 5..];
        let code = rest.split(|c: char| c == '&' || c == '#' || c.is_whitespace()).next().unwrap_or("");
        return code.to_ascii_lowercase();
    }
    t.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').map(|c| c.to_ascii_lowercase()).collect()
}

fn fb_request(method: &str, rel_path: &str, json_body: Option<&str>) -> Result<String, String> {
    let clean = rel_path.trim_matches('/');
    let hdr = if json_body.is_some() { "Content-Type: application/json\r\n" } else { "" };
    let tls_url = format!("{}/{}.json", FIREBASE_BASE, clean);
    let resp = http_request(method, &tls_url, hdr, json_body.map(|s| s.as_bytes()), 6000, 1024 * 1024)?;
    if resp.status_code >= 200 && resp.status_code < 300 {
        Ok(String::from_utf8_lossy(&resp.body).into_owned())
    } else {
        Err(format!("Firebase HTTP {}", resp.status_code))
    }
}

fn build_synth_cam_rgba(seq: u32, label: &str) -> (u32, u32, Vec<u8>) {
    let w = 128u32;
    let h = 96u32;
    let _ = label;
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    let shift = (seq * 7) % 128;
    for y in 0..h {
        for x in 0..w {
            let r = (36 + ((x + shift) % 128) / 2) as u8;
            let g = (42 + (y * 90) / h) as u8;
            let b = (110 + ((x * 95) / w)) as u8;
            let idx = ((y * w + x) * 4) as usize;
            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = b;
            rgba[idx + 3] = 255;
        }
    }
    let cx = 64i32 + ((seq as i32 * 5) % 24) - 12;
    for dy in -14..=14i32 {
        for dx in -14..=14i32 {
            if dx * dx + dy * dy <= 196 {
                let px = (cx + dx).clamp(0, (w as i32 - 1).max(0)) as usize;
                let py = (42 + dy).clamp(0, (h as i32 - 1).max(0)) as usize;
                let idx = (py * w as usize + px) * 4;
                rgba[idx] = 240;
                rgba[idx + 1] = 246;
                rgba[idx + 2] = 255;
            }
        }
    }
    (w, h, rgba)
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            _ => out.push(c),
        }
    }
    out
}

fn json_find_str(json: &str, key: &str) -> Option<String> {
    let pat = format!("\"{}\"", key);
    let mut pos = 0;
    while let Some(found) = json[pos..].find(&pat) {
        let after = pos + found + pat.len();
        let rest = json[after..].trim_start();
        if let Some(after_colon) = rest.strip_prefix(':') {
            let val_s = after_colon.trim_start();
            if let Some(q) = val_s.strip_prefix('"') {
                return Some(read_json_string(q));
            }
        }
        pos = after;
    }
    None
}

fn json_find_bool(json: &str, key: &str) -> Option<bool> {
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

fn json_find_u64(json: &str, key: &str) -> Option<u64> {
    let pat = format!("\"{}\"", key);
    let found = json.find(&pat)?;
    let val = json[found + pat.len()..].trim_start().strip_prefix(':')?.trim_start();
    let digits: String = val.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u64>().ok()
}

fn json_find_nested_str(json: &str, outer: &str, inner: &str) -> Option<String> {
    let obj = extract_object_slice(json, &format!("\"{}\"", outer))?;
    json_find_str(obj, inner)
}

fn extract_frame_tuple(json: &str, key: &str) -> Option<(u64, String)> {
    let obj = extract_object_slice(json, &format!("\"{}\"", key))?;
    let data = json_find_str(obj, "data")?;
    let ts = json_find_u64(obj, "ts").unwrap_or(1);
    Some((ts, data))
}

fn read_json_string(after_open_quote: &str) -> String {
    let mut out = String::new();
    let mut esc = false;
    for ch in after_open_quote.chars() {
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
    out
}

fn extract_object_slice<'a>(json: &'a str, key_token: &str) -> Option<&'a str> {
    let pos = json.find(key_token)?;
    let after = json[pos + key_token.len()..].trim_start().strip_prefix(':')?.trim_start();
    if !after.starts_with('{') {
        return None;
    }
    let bytes = after.as_bytes();
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    for (i, &b) in bytes.iter().enumerate() {
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(&after[..=i]);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn parse_relay_messages(obj_slice: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes = obj_slice.as_bytes();
    if bytes.len() < 2 {
        return out;
    }
    let mut i = 1;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'}' {
            break;
        }
        if bytes[i] != b'"' {
            break;
        }
        i += 1;
        let k_start = i;
        while i < bytes.len() && bytes[i] != b'"' {
            i += 1;
        }
        let key = String::from(&obj_slice[k_start..i]);
        i += 1;
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b':') {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'{' {
            let obj_start = i;
            let mut depth = 0i32;
            let mut in_str = false;
            let mut esc = false;
            while i < bytes.len() {
                let b = bytes[i];
                if in_str {
                    if esc {
                        esc = false;
                    } else if b == b'\\' {
                        esc = true;
                    } else if b == b'"' {
                        in_str = false;
                    }
                } else {
                    match b {
                        b'"' => in_str = true,
                        b'{' => depth += 1,
                        b'}' => {
                            depth -= 1;
                            if depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                i += 1;
            }
            out.push((key, String::from(&obj_slice[obj_start..i])));
        } else {
            while i < bytes.len() && bytes[i] != b',' && bytes[i] != b'}' {
                i += 1;
            }
        }
    }
    out
}

const B64_TBL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(((data.len() + 2) / 3) * 4);
    let mut i = 0;
    while i + 3 <= data.len() {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | (data[i + 2] as u32);
        out.push(B64_TBL[((n >> 18) & 63) as usize] as char);
        out.push(B64_TBL[((n >> 12) & 63) as usize] as char);
        out.push(B64_TBL[((n >> 6) & 63) as usize] as char);
        out.push(B64_TBL[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = data.len() - i;
    if rem == 1 {
        let n = (data[i] as u32) << 16;
        out.push(B64_TBL[((n >> 18) & 63) as usize] as char);
        out.push(B64_TBL[((n >> 12) & 63) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem == 2 {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8);
        out.push(B64_TBL[((n >> 18) & 63) as usize] as char);
        out.push(B64_TBL[((n >> 12) & 63) as usize] as char);
        out.push(B64_TBL[((n >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}

fn b64_val(b: u8) -> i8 {
    match b {
        b'A'..=b'Z' => (b - b'A') as i8,
        b'a'..=b'z' => (b - b'a' + 26) as i8,
        b'0'..=b'9' => (b - b'0' + 52) as i8,
        b'+' => 62,
        b'/' => 63,
        _ => -1,
    }
}

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((s.len() * 3) / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for &b in s.as_bytes() {
        if b == b'=' || b.is_ascii_whitespace() {
            continue;
        }
        let v = b64_val(b);
        if v < 0 {
            return None;
        }
        buf = (buf << 6) | (v as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}
