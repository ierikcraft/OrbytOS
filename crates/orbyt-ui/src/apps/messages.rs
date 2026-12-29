//! Messages — mensajería instantánea nativa de OrbytOS respaldada por PocketBase.
//!
//! Funciona exclusivamente con OrbytAccount: verifica si el correo destinatario
//! tiene una OrbytAccount asociada en `orbyt_accounts`, permite enviar mensajes
//! de texto, fotos, archivos adjuntos, stickers y reacciones rápidas, y usa
//! NotificationKit para avisar de nuevos mensajes en segundo plano.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::{draw_app_icon_64, AppIconKind};
use orbyt_gfx::image::{decode_image, resize_rgba_smart};
use orbyt_gfx::png::encode_png_rgba;
use orbyt_gfx::shapes::{
    draw_line_aa, draw_soft_shadow, fill_circle_aa, fill_rounded_rect, stroke_rounded_rect,
};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{fs, net, persist, thread, timer};

use crate::account;
use crate::apps::{AppAction, AppContext, AppId};
use crate::file_picker::{FilePickerModal, PickerResult};
use crate::notifications::{self, NotifKind};
use crate::pocketbase::{
    self, json_escape, json_obj_raw, pb_filter_escape, OrbytDirectoryUser, COL_CHATS, COL_MESSAGES,
};
use crate::prefs;
use crate::theme::{Theme, ThemeMode};

const SIDEBAR_W: i32 = 252;
const HEADER_H: i32 = 54;
const COMPOSER_H: i32 = 54;
const BG_POLL_INTERVAL_MS: u64 = 12_000;
const INITIAL_BOOT_DELAY_MS: u64 = 8_000;
const ACTIVE_POLL_INTERVAL_MS: u64 = 4_000;
const SEEN_PATH: &str = "/Users/orbyt/.messages_seen";
const MAX_PHOTO_UPLOAD_BYTES: usize = 160 * 1024;
const MAX_FILE_UPLOAD_BYTES: usize = 512 * 1024;

static LAST_BG_POLL_MS: AtomicU64 = AtomicU64::new(0);
static BG_POLL_RUNNING: AtomicBool = AtomicBool::new(false);
static PENDING_CHAT_EMAIL: SpinLock<Option<String>> = SpinLock::new(None);

pub fn set_pending_chat_email(email: &str) {
    let clean = email.trim().to_ascii_lowercase();
    if !clean.is_empty() {
        *PENDING_CHAT_EMAIL.lock() = Some(clean);
    }
}

const STICKERS: [&str; 6] = [
    "Hola! 👋",
    "Genial 😎",
    "Brutal 🔥",
    "Gracias 🙏",
    "Jaja 😂",
    "Listo ✅",
];

// Reacciones con emoji (EmojiKit las dibuja en color en cualquier texto).
const TAPBACKS: [&str; 6] = ["❤", "👍", "👎", "😂", "‼", "❓"];

#[derive(Clone)]
struct ChatThread {
    id: String,
    pair_key: String,
    peer_email: String,
    peer_name: String,
    last_preview: String,
    last_at: String,
    unread: bool,
}

#[derive(Clone)]
struct ChatMessage {
    id: String,
    sender_email: String,
    msg_type: String, // "text" | "photo" | "file" | "sticker"
    body: String,
    attachment_name: String,
    attachment_b64: String,
    reaction: String,
    read_by_recipient: bool,
    created_label: String,
    thumb: Option<(u32, u32, Vec<u8>)>,
}

#[derive(Clone, Copy)]
enum MsgHit {
    OpenAccountSettings,
    NewCompose,
    RefreshChats,
    SearchBox,
    SelectChat(usize),
    ToEmailBox,
    VerifyEmailBtn,
    MsgInputBox,
    SendBtn,
    ToggleAttachMenu,
    AttachPhoto,
    AttachFile,
    ToggleStickers,
    SendSticker(usize),
    BubbleAction(usize),
    PickTapback(usize, usize),
    SaveAttachment(usize),
    OpenEmoji,
}

pub struct MessagesApp {
    chats: Vec<ChatThread>,
    active_chat_idx: Option<usize>,
    messages: Vec<ChatMessage>,
    composing_new: bool,
    to_email_input: String,
    verified_peer: Option<OrbytDirectoryUser>,
    lookup_status: String,
    lookup_ok: Option<bool>,
    search_query: String,
    msg_input: String,
    focus_field: u8, // 0=none, 1=search, 2=to_email, 3=msg_input
    attach_menu_open: bool,
    stickers_open: bool,
    tapback_msg_idx: Option<usize>,
    picker: Option<(bool, FilePickerModal)>, // true=photo, false=general file
    scroll_msg: i32,
    status_note: String,
    synced_account: bool,
    last_poll_ms: u64,
    last_rect: Cell<Rect>,
    hits: Cell<Vec<(Rect, MsgHit)>>,
}

impl MessagesApp {
    pub fn new() -> Self {
        let mut app = Self {
            chats: Vec::new(),
            active_chat_idx: None,
            messages: Vec::new(),
            composing_new: false,
            to_email_input: String::new(),
            verified_peer: None,
            lookup_status: String::new(),
            lookup_ok: None,
            search_query: String::new(),
            msg_input: String::new(),
            focus_field: 3,
            attach_menu_open: false,
            stickers_open: false,
            tapback_msg_idx: None,
            picker: None,
            scroll_msg: 0,
            status_note: String::new(),
            synced_account: false,
            last_poll_ms: 0,
            last_rect: Cell::new(Rect::new(0, 0, 820, 540)),
            hits: Cell::new(Vec::new()),
        };
        if let Some(email) = PENDING_CHAT_EMAIL.lock().take() {
            app.open_chat_with_email(&email);
        }
        app
    }

    pub fn open_chat_with_email(&mut self, email: &str) {
        let clean = email.trim().to_ascii_lowercase();
        if clean.is_empty() {
            return;
        }
        if !self.synced_account && account::signed_in() {
            self.sync_and_load_chats();
        }
        if let Some(idx) = self.chats.iter().position(|c| c.peer_email == clean) {
            self.select_chat(idx);
        } else {
            self.composing_new = true;
            self.to_email_input = clean;
            self.verify_recipient_email();
        }
    }

    pub fn tick(&mut self) -> bool {
        if let Some(email) = PENDING_CHAT_EMAIL.lock().take() {
            self.open_chat_with_email(&email);
            return true;
        }
        if !account::signed_in()
            || !prefs::is_network_allowed()
            || !net::is_ready()
            || pocketbase::in_backoff()
        {
            return false;
        }
        let now = timer::uptime_ms();
        if !self.synced_account {
            self.sync_and_load_chats();
            if !self.synced_account {
                pocketbase::note_network_failure(60_000);
            }
            self.last_poll_ms = now;
            return true;
        }
        if now.saturating_sub(self.last_poll_ms) >= ACTIVE_POLL_INTERVAL_MS {
            self.last_poll_ms = now;
            let prev_len = self.messages.len();
            if self.active_chat_idx.is_some() {
                self.load_active_messages();
            }
            self.refresh_chats_only();
            return self.messages.len() != prev_len;
        }
        false
    }

    fn my_identity() -> Option<(String, String)> {
        if !account::signed_in() {
            return None;
        }
        let p = account::profile()?;
        let email = p.email.trim().to_ascii_lowercase();
        if email.is_empty() {
            return None;
        }
        let name = if p.name.trim().is_empty() {
            p.first_name()
        } else {
            p.name
        };
        Some((email, name))
    }

    fn sync_and_load_chats(&mut self) {
        match pocketbase::sync_current_account() {
            Ok(_) => {
                self.synced_account = true;
                self.status_note.clear();
                self.refresh_chats_only();
                if self.active_chat_idx.is_none() && !self.chats.is_empty() && !self.composing_new {
                    self.select_chat(0);
                }
            }
            Err(e) => {
                self.status_note = e;
            }
        }
    }

    fn refresh_chats_only(&mut self) {
        let Some((my_email, _)) = Self::my_identity() else {
            return;
        };
        let esc = pb_filter_escape(&my_email);
        let filter = format!("user_a_email='{}' || user_b_email='{}'", esc, esc);
        let Ok(items) = pocketbase::list_records(COL_CHATS, Some(&filter), Some("-updated"), 60) else {
            return;
        };
        let active_id = self
            .active_chat_idx
            .and_then(|i| self.chats.get(i))
            .map(|c| c.id.clone());

        let mut list = Vec::new();
        for j in &items {
            let ua = j.text_of("user_a_email").trim().to_ascii_lowercase();
            let ub = j.text_of("user_b_email").trim().to_ascii_lowercase();
            let (peer_email, peer_name) = if ua == my_email {
                let n = j.text_of("user_b_name");
                (ub.clone(), if n.is_empty() { ub } else { n })
            } else {
                let n = j.text_of("user_a_name");
                (ua.clone(), if n.is_empty() { ua } else { n })
            };
            list.push(ChatThread {
                id: j.text_of("id"),
                pair_key: j.text_of("pair_key"),
                peer_email,
                peer_name,
                last_preview: j.text_of("last_preview"),
                last_at: j.text_of("last_at"),
                unread: false,
            });
        }
        self.chats = list;
        if let Some(aid) = active_id {
            self.active_chat_idx = self.chats.iter().position(|c| c.id == aid);
        }
    }

    fn select_chat(&mut self, idx: usize) {
        if idx >= self.chats.len() {
            return;
        }
        self.active_chat_idx = Some(idx);
        self.composing_new = false;
        self.tapback_msg_idx = None;
        self.chats[idx].unread = false;
        self.scroll_msg = 0;
        self.focus_field = 3;
        self.load_active_messages();
    }

    fn load_active_messages(&mut self) {
        let Some(idx) = self.active_chat_idx else { return };
        let Some(chat) = self.chats.get(idx).cloned() else { return };
        let Some((my_email, _)) = Self::my_identity() else { return };

        let filter = format!("chat_id='{}'", pb_filter_escape(&chat.id));
        let Ok(items) = pocketbase::list_records(COL_MESSAGES, Some(&filter), Some("created"), 120) else {
            return;
        };

        let mut new_msgs = Vec::with_capacity(items.len());
        let mut seen_ids = load_seen_ids();
        let mut seen_dirty = false;

        for j in &items {
            let id = j.text_of("id");
            let sender_email = j.text_of("sender_email").trim().to_ascii_lowercase();
            let recipient_email = j.text_of("recipient_email").trim().to_ascii_lowercase();
            let msg_type = j.text_of("msg_type");
            let att_b64 = j.text_of("attachment_b64");
            let read_by = j.truthy("read_by_recipient");

            // Mark incoming unread messages as read
            if recipient_email == my_email && !read_by && !id.is_empty() {
                let body = json_obj_raw(&[("read_by_recipient", String::from("true"))]);
                let _ = pocketbase::update_record(COL_MESSAGES, &id, &body);
            }
            if !id.is_empty() && !seen_ids.iter().any(|s| s == &id) {
                seen_ids.push(id.clone());
                seen_dirty = true;
            }

            let thumb = if msg_type == "photo" && !att_b64.is_empty() {
                if let Some(existing) = self.messages.iter().find(|m| m.id == id).and_then(|m| m.thumb.clone()) {
                    Some(existing)
                } else {
                    decode_thumbnail(&att_b64)
                }
            } else {
                None
            };

            new_msgs.push(ChatMessage {
                id,
                sender_email,
                msg_type: if msg_type.is_empty() { String::from("text") } else { msg_type },
                body: j.text_of("body"),
                attachment_name: j.text_of("attachment_name"),
                attachment_b64: att_b64,
                reaction: j.text_of("reaction"),
                read_by_recipient: read_by,
                created_label: j.text_of("created_label"),
                thumb,
            });
        }
        if seen_dirty {
            save_seen_ids(&seen_ids);
        }
        self.messages = new_msgs;
    }

    fn verify_recipient_email(&mut self) {
        let email = self.to_email_input.trim().to_ascii_lowercase();
        if email.is_empty() || !email.contains('@') {
            self.verified_peer = None;
            self.lookup_ok = Some(false);
            self.lookup_status = String::from("Introduce un correo electrónico válido.");
            return;
        }
        pocketbase::reset_backoff();
        match pocketbase::lookup_orbyt_account_by_email(&email) {
            Ok(Some(user)) => {
                let disp = if user.name.is_empty() { user.email.clone() } else { user.name.clone() };
                self.lookup_ok = Some(true);
                self.lookup_status = format!("OrbytAccount verificado · {}", disp);
                self.verified_peer = Some(user);
                self.focus_field = 3;
            }
            Ok(None) => {
                self.verified_peer = None;
                self.lookup_ok = Some(false);
                self.lookup_status = String::from("Este correo no tiene una OrbytAccount asociada.");
            }
            Err(e) => {
                self.verified_peer = None;
                self.lookup_ok = Some(false);
                self.lookup_status = e;
            }
        }
    }

    fn ensure_chat_for_verified_peer(&mut self) -> Result<usize, String> {
        let peer = self
            .verified_peer
            .clone()
            .ok_or_else(|| String::from("Verifica primero que el correo tiene OrbytAccount."))?;
        let (my_email, my_name) = Self::my_identity()
            .ok_or_else(|| String::from("Inicia sesión en OrbytAccount primero."))?;

        let pair_key = make_pair_key(&my_email, &peer.email);
        if let Some(idx) = self.chats.iter().position(|c| c.pair_key == pair_key) {
            self.composing_new = false;
            self.active_chat_idx = Some(idx);
            return Ok(idx);
        }

        let filter = format!("pair_key='{}'", pb_filter_escape(&pair_key));
        let existing = pocketbase::list_records(COL_CHATS, Some(&filter), None, 1)?;
        let rec = if let Some(first) = existing.first() {
            first.clone()
        } else {
            let (a_em, a_nm, b_em, b_nm) = if my_email <= peer.email {
                (my_email.clone(), my_name.clone(), peer.email.clone(), peer.name.clone())
            } else {
                (peer.email.clone(), peer.name.clone(), my_email.clone(), my_name.clone())
            };
            let body = json_obj_raw(&[
                ("pair_key", json_escape(&pair_key)),
                ("user_a_email", json_escape(&a_em)),
                ("user_a_name", json_escape(&a_nm)),
                ("user_b_email", json_escape(&b_em)),
                ("user_b_name", json_escape(&b_nm)),
                ("last_preview", json_escape("")),
                ("last_at", json_escape(&pocketbase::now_hhmm())),
            ]);
            pocketbase::create_record(COL_CHATS, &body)?
        };
        let chat_id = rec.text_of("id");
        self.refresh_chats_only();
        if let Some(idx) = self.chats.iter().position(|c| c.id == chat_id || c.pair_key == pair_key) {
            self.composing_new = false;
            self.active_chat_idx = Some(idx);
            self.load_active_messages();
            Ok(idx)
        } else if !chat_id.is_empty() {
            let peer_disp = if peer.name.trim().is_empty() {
                peer.email.clone()
            } else {
                peer.name.clone()
            };
            self.chats.insert(
                0,
                ChatThread {
                    id: chat_id,
                    pair_key,
                    peer_email: peer.email,
                    peer_name: peer_disp,
                    last_preview: rec.text_of("last_preview"),
                    last_at: rec.text_of("last_at"),
                    unread: false,
                },
            );
            self.composing_new = false;
            self.active_chat_idx = Some(0);
            self.load_active_messages();
            Ok(0)
        } else {
            Err(String::from("No se pudo abrir la conversación en el servidor."))
        }
    }

    fn send_payload(
        &mut self,
        msg_type: &str,
        body_text: &str,
        att_name: &str,
        att_mime: &str,
        att_b64: &str,
    ) {
        let Some((my_email, my_name)) = Self::my_identity() else {
            self.status_note = String::from("Inicia sesión en OrbytAccount para enviar mensajes.");
            return;
        };
        pocketbase::reset_backoff();
        let chat_idx = if self.composing_new {
            if self.verified_peer.is_none() {
                self.verify_recipient_email();
            }
            match self.ensure_chat_for_verified_peer() {
                Ok(i) => i,
                Err(e) => {
                    self.status_note = e;
                    return;
                }
            }
        } else if let Some(i) = self.active_chat_idx {
            i
        } else {
            self.status_note = String::from("Selecciona un chat o pulsa '+' para iniciar uno.");
            return;
        };

        let Some(chat) = self.chats.get(chat_idx).cloned() else { return };
        let preview = match msg_type {
            "photo" => format!("Foto: {}", att_name),
            "file" => format!("Archivo: {}", att_name),
            "sticker" => format!("[{}]", body_text),
            _ => String::from(body_text),
        };
        let now_hhmm = pocketbase::now_hhmm();

        let payload = json_obj_raw(&[
            ("chat_id", json_escape(&chat.id)),
            ("sender_email", json_escape(&my_email)),
            ("sender_name", json_escape(&my_name)),
            ("recipient_email", json_escape(&chat.peer_email)),
            ("msg_type", json_escape(msg_type)),
            ("body", json_escape(body_text)),
            ("attachment_name", json_escape(att_name)),
            ("attachment_mime", json_escape(att_mime)),
            ("attachment_b64", json_escape(att_b64)),
            ("reaction", json_escape("")),
            ("read_by_recipient", String::from("false")),
            ("created_label", json_escape(&now_hhmm)),
        ]);

        match pocketbase::create_record(COL_MESSAGES, &payload) {
            Ok(_) => {
                let chat_upd = json_obj_raw(&[
                    ("last_preview", json_escape(&preview)),
                    ("last_at", json_escape(&now_hhmm)),
                ]);
                let _ = pocketbase::update_record(COL_CHATS, &chat.id, &chat_upd);
                if msg_type == "text" {
                    self.msg_input.clear();
                }
                self.attach_menu_open = false;
                self.stickers_open = false;
                self.scroll_msg = 0;
                self.status_note.clear();
                self.load_active_messages();
                self.refresh_chats_only();
            }
            Err(e) => {
                self.status_note = format!("Error enviando: {}", e);
            }
        }
    }

    fn send_text_message(&mut self) {
        let txt = String::from(self.msg_input.trim());
        if txt.is_empty() {
            return;
        }
        self.send_payload("text", &txt, "", "", "");
    }

    fn send_picked_file(&mut self, path: &str, as_photo: bool) {
        let Ok(raw) = fs::read_file(path) else {
            self.status_note = String::from("No se pudo leer el archivo seleccionado.");
            return;
        };
        let fname = path.rsplit('/').next().unwrap_or("archivo");
        if as_photo {
            let final_bytes = if raw.len() > MAX_PHOTO_UPLOAD_BYTES {
                match decode_image(&raw) {
                    Ok(dec) => {
                        let max_side = 420u32;
                        let (tw, th) = if dec.width >= dec.height && dec.width > max_side {
                            (max_side, (dec.height * max_side / dec.width.max(1)).max(1))
                        } else if dec.height > max_side {
                            ((dec.width * max_side / dec.height.max(1)).max(1), max_side)
                        } else {
                            (dec.width.max(1), dec.height.max(1))
                        };
                        let scaled = resize_rgba_smart(&dec.rgba, dec.width, dec.height, tw, th);
                        encode_png_rgba(tw, th, &scaled)
                    }
                    Err(_) => {
                        self.status_note = String::from("Formato de imagen no válido.");
                        return;
                    }
                }
            } else {
                raw
            };
            if final_bytes.len() > MAX_FILE_UPLOAD_BYTES {
                self.status_note = String::from("La imagen es demasiado grande incluso comprimida.");
                return;
            }
            let b64 = pocketbase::base64_encode(&final_bytes);
            self.send_payload("photo", "", fname, "image/png", &b64);
        } else {
            if raw.len() > MAX_FILE_UPLOAD_BYTES {
                self.status_note = String::from("Archivo demasiado grande (máx. 512 KB).");
                return;
            }
            let b64 = pocketbase::base64_encode(&raw);
            self.send_payload("file", &format!("{} B", raw.len()), fname, "application/octet-stream", &b64);
        }
    }

    fn save_attachment_and_open(&mut self, msg_idx: usize) -> AppAction {
        let Some(m) = self.messages.get(msg_idx).cloned() else {
            return AppAction::None;
        };
        let bytes = pocketbase::base64_decode(&m.attachment_b64);
        if bytes.is_empty() {
            self.status_note = String::from("Adjunto vacío.");
            return AppAction::None;
        }
        let clean_name = if m.attachment_name.trim().is_empty() {
            if m.msg_type == "photo" { "foto.png" } else { "archivo.bin" }
        } else {
            m.attachment_name.trim()
        };
        let _ = fs::mkdir("/Users/orbyt/Downloads");
        let dest = format!("/Users/orbyt/Downloads/{}", clean_name);
        if fs::write_file(&dest, &bytes).is_ok() {
            persist::mark_dirty();
            self.status_note = format!("Guardado en {}", dest);
            if m.msg_type == "photo" {
                return AppAction::OpenImageFile(dest);
            }
            notifications::push_with_action(
                "messages",
                "Messages",
                "Archivo guardado",
                &format!("Guardado en {}", dest),
                NotifKind::Success,
                Some(AppId::Explorer),
                Some(String::from("/Users/orbyt/Downloads")),
            );
        }
        AppAction::None
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        self.last_rect.set(rect);
        let mut hits: Vec<(Rect, MsgHit)> = Vec::new();
        let dark = theme.mode == ThemeMode::Dark;

        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.window_bg);

        // Gate: requiere OrbytAccount iniciada
        if !account::signed_in() {
            let cw = 390.min(rect.w - 40);
            let ch = 260;
            let card = Rect::new(rect.x + (rect.w - cw) / 2, rect.y + (rect.h - ch) / 2, cw, ch);
            draw_soft_shadow(canvas, card.x, card.y, card.w, card.h, 16, 10, 64);
            fill_rounded_rect(canvas, card.x, card.y, card.w, card.h, 16, theme.surface_elevated);
            stroke_rounded_rect(canvas, card.x, card.y, card.w, card.h, 16, theme.divider);

            draw_app_icon_64(canvas, card.x + (card.w - 64) / 2, card.y + 26, AppIconKind::Messages);
            let t = "Inicia sesión con tu OrbytAccount";
            let tw = measure_text(t, FontStyle::Ui14Bold).0;
            draw_text(canvas, card.x + (card.w - tw) / 2, card.y + 106, t, FontStyle::Ui14Bold, theme.text_primary);
            let s1 = "Para hablar con otros usuarios usando su correo";
            let s1w = measure_text(s1, FontStyle::Ui12).0;
            draw_text(canvas, card.x + (card.w - s1w) / 2, card.y + 136, s1, FontStyle::Ui12, theme.text_secondary);
            let s2 = "necesitas vincular tu OrbytAccount en Ajustes.";
            let s2w = measure_text(s2, FontStyle::Ui12).0;
            draw_text(canvas, card.x + (card.w - s2w) / 2, card.y + 154, s2, FontStyle::Ui12, theme.text_secondary);

            let btn = Rect::new(card.x + (card.w - 170) / 2, card.y + 194, 170, 36);
            fill_rounded_rect(canvas, btn.x, btn.y, btn.w, btn.h, 18, Color::rgb(10, 132, 255));
            let bw = measure_text("Abrir Ajustes", FontStyle::Ui14).0;
            draw_text(canvas, btn.x + (btn.w - bw) / 2, btn.y + 10, "Abrir Ajustes", FontStyle::Ui14, Color::WHITE);
            hits.push((btn, MsgHit::OpenAccountSettings));
            self.hits.set(hits);
            return;
        }

        // Left Sidebar (macOS Messages style)
        let sb = Rect::new(rect.x, rect.y, SIDEBAR_W.min(rect.w / 3), rect.h);
        canvas.fill_rect(sb.x, sb.y, sb.w, sb.h, theme.sidebar_bg);
        canvas.fill_rect(sb.right(), sb.y, 1, sb.h, theme.divider);

        // Sidebar top bar: "Messages" + compose '+' button + refresh
        draw_text(canvas, sb.x + 16, sb.y + 16, "Messages", FontStyle::Ui14Bold, theme.text_primary);

        let comp_btn = Rect::new(sb.right() - 40, sb.y + 12, 28, 28);
        fill_circle_aa(canvas, comp_btn.x + 14, comp_btn.y + 14, 13, Color::rgb(10, 132, 255));
        draw_line_aa(canvas, comp_btn.x + 14, comp_btn.y + 8, comp_btn.x + 14, comp_btn.y + 20, 24, Color::WHITE);
        draw_line_aa(canvas, comp_btn.x + 8, comp_btn.y + 14, comp_btn.x + 20, comp_btn.y + 14, 24, Color::WHITE);
        hits.push((comp_btn, MsgHit::NewCompose));

        let ref_btn = Rect::new(comp_btn.x - 34, sb.y + 12, 28, 28);
        let pill_bg = if dark { Color::rgb(46, 49, 58) } else { Color::rgb(230, 233, 240) };
        fill_circle_aa(canvas, ref_btn.x + 14, ref_btn.y + 14, 13, pill_bg);
        draw_text(canvas, ref_btn.x + 9, ref_btn.y + 7, "R", FontStyle::Ui12, theme.text_primary);
        hits.push((ref_btn, MsgHit::RefreshChats));

        // Search input
        let srch = Rect::new(sb.x + 12, sb.y + 48, sb.w - 24, 28);
        fill_rounded_rect(canvas, srch.x, srch.y, srch.w, srch.h, 8, pill_bg);
        if self.focus_field == 1 {
            stroke_rounded_rect(canvas, srch.x, srch.y, srch.w, srch.h, 8, Color::rgb(10, 132, 255));
        }
        if self.search_query.is_empty() {
            draw_text(canvas, srch.x + 10, srch.y + 7, "Buscar", FontStyle::Ui12, theme.text_muted);
        } else {
            let sh = tail_fit(&self.search_query, FontStyle::Ui12, srch.w - 20);
            draw_text_clipped(canvas, srch.x + 10, srch.y + 7, srch.w - 20, sh, FontStyle::Ui12, theme.text_primary);
        }
        hits.push((srch, MsgHit::SearchBox));

        // Conversation list
        let list_y0 = srch.bottom() + 10;
        let q = self.search_query.trim().to_ascii_lowercase();
        let mut cy = list_y0;
        for (i, chat) in self.chats.iter().enumerate() {
            if !q.is_empty()
                && !chat.peer_name.to_ascii_lowercase().contains(&q)
                && !chat.peer_email.to_ascii_lowercase().contains(&q)
            {
                continue;
            }
            if cy + 62 > sb.bottom() {
                break;
            }
            let row = Rect::new(sb.x + 8, cy, sb.w - 16, 58);
            let selected = !self.composing_new && self.active_chat_idx == Some(i);
            if selected {
                crate::liquidkit::select(canvas, "messages.chats", i as u64, orbyt_gfx::Rect::new(row.x, row.y, row.w, row.h), 10, Color::rgb(10, 132, 255));
            }
            let av_col = avatar_color(&chat.peer_email);
            fill_circle_aa(canvas, row.x + 28, row.y + 29, 18, av_col);
            let ini = chat.peer_name.chars().next().unwrap_or('U').to_ascii_uppercase();
            let mut ibuf = [0u8; 4];
            let istr = ini.encode_utf8(&mut ibuf);
            draw_text(canvas, row.x + 23, row.y + 21, istr, FontStyle::Ui14Bold, Color::WHITE);

            let fg_title = if selected { Color::WHITE } else { theme.text_primary };
            let fg_sub = if selected { Color::rgba(255, 255, 255, 215) } else { theme.text_secondary };
            draw_text_clipped(canvas, row.x + 54, row.y + 11, row.w - 102, &chat.peer_name, FontStyle::Ui14, fg_title);
            draw_text_clipped(canvas, row.right() - 44, row.y + 12, 36, &chat.last_at, FontStyle::Ui12, fg_sub);
            let prev = if chat.last_preview.is_empty() { &chat.peer_email } else { &chat.last_preview };
            draw_text_clipped(canvas, row.x + 54, row.y + 32, row.w - 64, prev, FontStyle::Ui12, fg_sub);
            if chat.unread && !selected {
                fill_circle_aa(canvas, row.x + 6, row.y + 29, 4, Color::rgb(10, 132, 255));
            }
            hits.push((row, MsgHit::SelectChat(i)));
            cy += 62;
        }

        // Right Conversation Pane
        let main = Rect::new(sb.right() + 1, rect.y, (rect.w - sb.w - 1).max(240), rect.h);
        canvas.fill_rect(main.x, main.y, main.w, HEADER_H, theme.surface_elevated);
        canvas.fill_rect(main.x, main.y + HEADER_H, main.w, 1, theme.divider);

        if self.composing_new {
            draw_text(canvas, main.x + 16, main.y + 19, "Para:", FontStyle::Ui14, theme.text_secondary);
            let to_r = Rect::new(main.x + 58, main.y + 12, (main.w - 172).max(110), 30);
            fill_rounded_rect(canvas, to_r.x, to_r.y, to_r.w, to_r.h, 8, pill_bg);
            if self.focus_field == 2 {
                stroke_rounded_rect(canvas, to_r.x, to_r.y, to_r.w, to_r.h, 8, Color::rgb(10, 132, 255));
            }
            if self.to_email_input.is_empty() {
                draw_text_clipped(canvas, to_r.x + 10, to_r.y + 8, to_r.w - 20, "correo@orbytaccount.com", FontStyle::Ui12, theme.text_muted);
            } else {
                let sh = tail_fit(&self.to_email_input, FontStyle::Ui12, to_r.w - 20);
                draw_text_clipped(canvas, to_r.x + 10, to_r.y + 8, to_r.w - 20, sh, FontStyle::Ui12, theme.text_primary);
                if self.focus_field == 2 && ctx.cursor_blink_on {
                    let cw = measure_text(sh, FontStyle::Ui12).0;
                    canvas.fill_rect(to_r.x + 10 + cw + 1, to_r.y + 7, 1, 16, Color::rgb(10, 132, 255));
                }
            }
            hits.push((to_r, MsgHit::ToEmailBox));

            let chk_r = Rect::new(to_r.right() + 8, main.y + 12, 92, 30);
            fill_rounded_rect(canvas, chk_r.x, chk_r.y, chk_r.w, chk_r.h, 8, Color::rgb(10, 132, 255));
            draw_text(canvas, chk_r.x + 12, chk_r.y + 8, "Comprobar", FontStyle::Ui12, Color::WHITE);
            hits.push((chk_r, MsgHit::VerifyEmailBtn));
        } else if let Some(chat) = self.active_chat_idx.and_then(|i| self.chats.get(i)) {
            let av_col = avatar_color(&chat.peer_email);
            fill_circle_aa(canvas, main.x + 30, main.y + 27, 16, av_col);
            let ini = chat.peer_name.chars().next().unwrap_or('U').to_ascii_uppercase();
            let mut ibuf = [0u8; 4];
            draw_text(canvas, main.x + 25, main.y + 19, ini.encode_utf8(&mut ibuf), FontStyle::Ui14, Color::WHITE);
            draw_text_clipped(canvas, main.x + 56, main.y + 10, (main.w - 72).max(80), &chat.peer_name, FontStyle::Ui14Bold, theme.text_primary);
            draw_text_clipped(
                canvas,
                main.x + 56,
                main.y + 30,
                (main.w - 72).max(80),
                &format!("OrbytAccount · {}", chat.peer_email),
                FontStyle::Ui12,
                Color::rgb(10, 132, 255),
            );
        } else {
            draw_text(canvas, main.x + 18, main.y + 18, "Selecciona o crea una conversación", FontStyle::Ui14Bold, theme.text_secondary);
        }

        // Thread area
        let thread = Rect::new(main.x, main.y + HEADER_H + 1, main.w, (main.h - HEADER_H - 1 - COMPOSER_H).max(80));
        canvas.push_clip(thread);

        if self.composing_new && !self.lookup_status.is_empty() {
            let banner_col = match self.lookup_ok {
                Some(true) => Color::rgba(10, 132, 255, 36),
                Some(false) => Color::rgba(239, 68, 68, 42),
                None => pill_bg,
            };
            let txt_col = match self.lookup_ok {
                Some(true) => Color::rgb(56, 189, 248),
                Some(false) => Color::rgb(248, 113, 113),
                None => theme.text_secondary,
            };
            let br = Rect::new(thread.x + 18, thread.y + 12, thread.w - 36, 30);
            fill_rounded_rect(canvas, br.x, br.y, br.w, br.h, 8, banner_col);
            draw_text_clipped(canvas, br.x + 12, br.y + 8, br.w - 24, &self.lookup_status, FontStyle::Ui12, txt_col);
        } else if !self.status_note.is_empty() {
            let br = Rect::new(thread.x + 18, thread.y + 10, thread.w - 36, 26);
            fill_rounded_rect(canvas, br.x, br.y, br.w, br.h, 8, Color::rgba(245, 158, 11, 35));
            draw_text_clipped(canvas, br.x + 10, br.y + 6, br.w - 20, &self.status_note, FontStyle::Ui12, theme.text_primary);
        }

        if !self.composing_new && self.active_chat_idx.is_some() {
            let my_email = Self::my_identity().map(|(e, _)| e).unwrap_or_default();
            let mut total_h = 18i32;
            let max_bubble_w = ((thread.w * 64) / 100).clamp(180, 380);
            let heights: Vec<i32> = self
                .messages
                .iter()
                .map(|m| Self::measure_bubble_h(m, max_bubble_w))
                .collect();
            for h in &heights {
                total_h += *h + 12;
            }
            let base_y = if total_h <= thread.h {
                thread.y + 14
            } else {
                thread.bottom() - total_h + self.scroll_msg
            };

            let mut y = base_y;
            let last_sent_idx = self.messages.iter().rposition(|m| m.sender_email == my_email);

            for (idx, m) in self.messages.iter().enumerate() {
                let bh = heights[idx];
                if y + bh >= thread.y && y <= thread.bottom() {
                    let mine = m.sender_email == my_email;
                    let bw = Self::measure_bubble_w(m, max_bubble_w);
                    let bx = if mine { thread.right() - 18 - bw } else { thread.x + 18 };
                    let b_rect = Rect::new(bx, y, bw, bh);
                    let b_col = if mine {
                        Color::rgb(10, 132, 255)
                    } else if dark {
                        Color::rgb(52, 54, 60)
                    } else {
                        Color::rgb(233, 233, 235)
                    };
                    let fg = if mine || dark { Color::WHITE } else { Color::rgb(24, 24, 28) };
                    fill_rounded_rect(canvas, b_rect.x, b_rect.y, b_rect.w, b_rect.h, 16, b_col);

                    // Tail corner accent
                    if mine {
                        canvas.fill_rect(b_rect.right() - 8, b_rect.bottom() - 8, 8, 8, b_col);
                    } else {
                        canvas.fill_rect(b_rect.x, b_rect.bottom() - 8, 8, 8, b_col);
                    }

                    match m.msg_type.as_str() {
                        "photo" => {
                            if let Some((tw, th, ref rgba)) = m.thumb {
                                let px = b_rect.x + 8;
                                let py = b_rect.y + 8;
                                canvas.blit_rgba(px, py, tw as i32, th as i32, rgba);
                                draw_text_clipped(
                                    canvas,
                                    px,
                                    py + th as i32 + 4,
                                    b_rect.w - 16,
                                    &format!("{} (clic para abrir)", m.attachment_name),
                                    FontStyle::Ui12,
                                    fg,
                                );
                            } else {
                                draw_text_clipped(canvas, b_rect.x + 12, b_rect.y + 10, b_rect.w - 24, &format!("Foto: {}", m.attachment_name), FontStyle::Ui12, fg);
                            }
                            hits.push((b_rect, MsgHit::SaveAttachment(idx)));
                        }
                        "file" => {
                            draw_text_clipped(canvas, b_rect.x + 12, b_rect.y + 8, b_rect.w - 24, &m.attachment_name, FontStyle::Ui12, fg);
                            draw_text_clipped(canvas, b_rect.x + 12, b_rect.y + 26, b_rect.w - 24, &format!("{} · Guardar archivo", m.body), FontStyle::Ui12, fg);
                            hits.push((b_rect, MsgHit::SaveAttachment(idx)));
                        }
                        "sticker" => {
                            let sw = measure_text(&m.body, FontStyle::Ui14Bold).0;
                            draw_text(canvas, b_rect.x + (b_rect.w - sw) / 2, b_rect.y + 10, &m.body, FontStyle::Ui14Bold, fg);
                            hits.push((b_rect, MsgHit::BubbleAction(idx)));
                        }
                        _ => {
                            let lines = wrap_lines(&m.body, FontStyle::Ui14, b_rect.w - 24);
                            for (li, line) in lines.iter().enumerate() {
                                draw_text(canvas, b_rect.x + 12, b_rect.y + 9 + li as i32 * 18, line, FontStyle::Ui14, fg);
                            }
                            hits.push((b_rect, MsgHit::BubbleAction(idx)));
                        }
                    }

                    // Tapback reaction badge
                    if !m.reaction.is_empty() {
                        let rx = if mine { b_rect.x - 10 } else { b_rect.right() - 16 };
                        let ry = b_rect.y - 8;
                        let rw = (measure_text(&m.reaction, FontStyle::Ui12).0 + 10).max(24);
                        fill_rounded_rect(canvas, rx, ry, rw, 18, 9, Color::rgb(59, 130, 246));
                        stroke_rounded_rect(canvas, rx, ry, rw, 18, 9, theme.window_bg);
                        draw_text(canvas, rx + 5, ry + 2, &m.reaction, FontStyle::Ui12, Color::WHITE);
                    }

                    // Tapback picker popup above selected bubble
                    if self.tapback_msg_idx == Some(idx) {
                        let pw = 192;
                        let px = b_rect.x.clamp(thread.x + 10, (thread.right() - pw - 10).max(thread.x + 10));
                        let py = (b_rect.y - 34).max(thread.y + 4);
                        let pop = Rect::new(px, py, pw, 28);
                        draw_soft_shadow(canvas, pop.x, pop.y, pop.w, pop.h, 14, 8, 60);
                        fill_rounded_rect(canvas, pop.x, pop.y, pop.w, pop.h, 14, theme.surface_elevated);
                        stroke_rounded_rect(canvas, pop.x, pop.y, pop.w, pop.h, 14, theme.divider);
                        for (ti, tag) in TAPBACKS.iter().enumerate() {
                            let tr = Rect::new(pop.x + 6 + ti as i32 * 30, pop.y + 3, 28, 22);
                            let lw = measure_text(tag, FontStyle::Ui12).0;
                            draw_text(canvas, tr.x + (tr.w - lw) / 2, tr.y + 4, tag, FontStyle::Ui12, theme.text_primary);
                            hits.push((tr, MsgHit::PickTapback(idx, ti)));
                        }
                    }

                    if Some(idx) == last_sent_idx {
                        let receipt = if m.read_by_recipient {
                            format!("Leído · {}", m.created_label)
                        } else {
                            format!("Entregado · {}", m.created_label)
                        };
                        let rw = measure_text(&receipt, FontStyle::Ui12).0;
                        draw_text(canvas, thread.right() - 18 - rw, b_rect.bottom() + 2, &receipt, FontStyle::Ui12, theme.text_muted);
                    }
                }
                y += bh + 14;
            }
        }
        canvas.pop_clip();

        // Bottom composer bar
        let comp = Rect::new(main.x, main.bottom() - COMPOSER_H, main.w, COMPOSER_H);
        canvas.fill_rect(comp.x, comp.y, comp.w, 1, theme.divider);
        canvas.fill_rect(comp.x, comp.y + 1, comp.w, COMPOSER_H - 1, theme.surface_elevated);

        let plus_r = Rect::new(comp.x + 14, comp.y + 12, 30, 30);
        fill_circle_aa(canvas, plus_r.x + 15, plus_r.y + 15, 14, pill_bg);
        draw_line_aa(canvas, plus_r.x + 15, plus_r.y + 9, plus_r.x + 15, plus_r.y + 21, 22, theme.text_primary);
        draw_line_aa(canvas, plus_r.x + 9, plus_r.y + 15, plus_r.x + 21, plus_r.y + 15, 22, theme.text_primary);
        hits.push((plus_r, MsgHit::ToggleAttachMenu));

        let send_r = Rect::new(comp.right() - 44, comp.y + 12, 30, 30);
        let can_send = !self.composing_new || self.verified_peer.is_some();
        fill_circle_aa(
            canvas,
            send_r.x + 15,
            send_r.y + 15,
            14,
            if can_send { Color::rgb(10, 132, 255) } else { theme.text_muted },
        );
        draw_line_aa(canvas, send_r.x + 15, send_r.y + 20, send_r.x + 15, send_r.y + 10, 22, Color::WHITE);
        draw_line_aa(canvas, send_r.x + 15, send_r.y + 10, send_r.x + 10, send_r.y + 15, 22, Color::WHITE);
        draw_line_aa(canvas, send_r.x + 15, send_r.y + 10, send_r.x + 20, send_r.y + 15, 22, Color::WHITE);
        hits.push((send_r, MsgHit::SendBtn));

        let in_r = Rect::new(plus_r.right() + 10, comp.y + 10, (send_r.x - plus_r.right() - 20).max(100), 34);
        fill_rounded_rect(canvas, in_r.x, in_r.y, in_r.w, in_r.h, 17, theme.window_bg);
        stroke_rounded_rect(
            canvas,
            in_r.x,
            in_r.y,
            in_r.w,
            in_r.h,
            17,
            if self.focus_field == 3 { Color::rgb(10, 132, 255) } else { theme.divider },
        );
        if self.msg_input.is_empty() {
            draw_text(canvas, in_r.x + 14, in_r.y + 10, "Mensaje...", FontStyle::Ui12, theme.text_muted);
        } else {
            let sh = tail_fit(&self.msg_input, FontStyle::Ui14, in_r.w - 58);
            draw_text_clipped(canvas, in_r.x + 14, in_r.y + 9, in_r.w - 58, sh, FontStyle::Ui14, theme.text_primary);
            if self.focus_field == 3 && ctx.cursor_blink_on {
                let cw = measure_text(sh, FontStyle::Ui14).0;
                canvas.fill_rect(in_r.x + 14 + cw + 1, in_r.y + 8, 1, 18, Color::rgb(10, 132, 255));
            }
        }
        // EmojiKit: botón de emoji dentro del campo de texto.
        let emo_r = Rect::new(in_r.right() - 32, in_r.y + 5, 24, 24);
        orbyt_gfx::emoji::draw(canvas, emo_r.x + 2, emo_r.y + 2, 20, '😀');
        hits.push((in_r, MsgHit::MsgInputBox));
        hits.push((emo_r, MsgHit::OpenEmoji));

        // Floating attach menu
        if self.attach_menu_open {
            let menu = Rect::new(plus_r.x, comp.y - 110, 148, 102);
            draw_soft_shadow(canvas, menu.x, menu.y, menu.w, menu.h, 12, 8, 60);
            fill_rounded_rect(canvas, menu.x, menu.y, menu.w, menu.h, 12, theme.surface_elevated);
            stroke_rounded_rect(canvas, menu.x, menu.y, menu.w, menu.h, 12, theme.divider);
            let opts: [(&str, MsgHit); 3] = [
                ("Foto", MsgHit::AttachPhoto),
                ("Archivo", MsgHit::AttachFile),
                ("Stickers", MsgHit::ToggleStickers),
            ];
            for (i, (lbl, act)) in opts.iter().enumerate() {
                let r = Rect::new(menu.x + 6, menu.y + 6 + i as i32 * 30, menu.w - 12, 28);
                draw_text(canvas, r.x + 10, r.y + 7, lbl, FontStyle::Ui12, theme.text_primary);
                hits.push((r, *act));
            }
        }

        // Stickers bar
        if self.stickers_open {
            let bar = Rect::new(plus_r.x + 156, comp.y - 44, (main.w - 180).max(200), 36);
            draw_soft_shadow(canvas, bar.x, bar.y, bar.w, bar.h, 12, 8, 60);
            fill_rounded_rect(canvas, bar.x, bar.y, bar.w, bar.h, 12, theme.surface_elevated);
            stroke_rounded_rect(canvas, bar.x, bar.y, bar.w, bar.h, 12, theme.divider);
            let mut sx = bar.x + 8;
            for (i, st) in STICKERS.iter().enumerate() {
                let sw = measure_text(st, FontStyle::Ui12).0 + 14;
                if sx + sw > bar.right() - 6 {
                    break;
                }
                let sr = Rect::new(sx, bar.y + 6, sw, 24);
                fill_rounded_rect(canvas, sr.x, sr.y, sr.w, sr.h, 12, Color::rgb(10, 132, 255));
                draw_text(canvas, sr.x + 7, sr.y + 5, st, FontStyle::Ui12, Color::WHITE);
                hits.push((sr, MsgHit::SendSticker(i)));
                sx += sw + 6;
            }
        }

        self.hits.set(hits);

        if let Some((_, ref picker)) = self.picker {
            picker.render(canvas, rect, theme);
        }
    }

    fn measure_bubble_w(m: &ChatMessage, max_w: i32) -> i32 {
        match m.msg_type.as_str() {
            "photo" => {
                let tw = m.thumb.as_ref().map(|t| t.0 as i32 + 16).unwrap_or(180);
                tw.clamp(140, (max_w).max(140))
            }
            "file" => (measure_text(&m.attachment_name, FontStyle::Ui12).0 + 36).clamp(160, (max_w).max(160)),
            "sticker" => (measure_text(&m.body, FontStyle::Ui14Bold).0 + 32).clamp(90, (max_w).max(90)),
            _ => {
                let w = measure_text(&m.body, FontStyle::Ui14).0 + 26;
                w.clamp(56, (max_w).max(56))
            }
        }
    }

    fn measure_bubble_h(m: &ChatMessage, max_w: i32) -> i32 {
        match m.msg_type.as_str() {
            "photo" => m.thumb.as_ref().map(|t| t.1 as i32 + 30).unwrap_or(44),
            "file" => 48,
            "sticker" => 40,
            _ => {
                let lines = wrap_lines(&m.body, FontStyle::Ui14, max_w - 24);
                (lines.len() as i32 * 18 + 16).max(34)
            }
        }
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        if let Some((as_photo, mut picker)) = self.picker.take() {
            match picker.on_mouse_down(rect, mx, my) {
                PickerResult::Open => self.picker = Some((as_photo, picker)),
                PickerResult::Cancelled => {}
                PickerResult::Selected(path) => self.send_picked_file(&path, as_photo),
            }
            return AppAction::None;
        }

        let hits = self.hits.take();
        // Check newest (top-most) hitboxes first so popovers win over bubbles beneath them.
        let mut clicked = None;
        for (r, h) in hits.iter().rev() {
            if r.contains(mx, my) {
                clicked = Some(*h);
                break;
            }
        }
        self.hits.set(hits);

        let Some(hit) = clicked else {
            self.attach_menu_open = false;
            self.tapback_msg_idx = None;
            return AppAction::None;
        };

        match hit {
            MsgHit::OpenAccountSettings => {
                return AppAction::OpenSettingsTab(crate::apps::settings::SettingsTab::Account);
            }
            MsgHit::NewCompose => {
                self.composing_new = true;
                self.to_email_input.clear();
                self.verified_peer = None;
                self.lookup_status.clear();
                self.lookup_ok = None;
                self.focus_field = 2;
                self.attach_menu_open = false;
            }
            MsgHit::RefreshChats => {
                pocketbase::reset_backoff();
                self.sync_and_load_chats();
            }
            MsgHit::SearchBox => self.focus_field = 1,
            MsgHit::SelectChat(idx) => self.select_chat(idx),
            MsgHit::ToEmailBox => self.focus_field = 2,
            MsgHit::VerifyEmailBtn => self.verify_recipient_email(),
            MsgHit::MsgInputBox => self.focus_field = 3,
            MsgHit::OpenEmoji => {
                self.focus_field = 3;
                crate::emojikit::open("messages");
            }
            MsgHit::SendBtn => self.send_text_message(),
            MsgHit::ToggleAttachMenu => {
                self.attach_menu_open = !self.attach_menu_open;
                if !self.attach_menu_open {
                    self.stickers_open = false;
                }
            }
            MsgHit::AttachPhoto => {
                self.attach_menu_open = false;
                self.stickers_open = false;
                self.picker = Some((
                    true,
                    FilePickerModal::new("Enviar foto", "/Users/orbyt", ".png,.jpg,.jpeg,.gif,.webp,.bmp"),
                ));
            }
            MsgHit::AttachFile => {
                self.attach_menu_open = false;
                self.stickers_open = false;
                self.picker = Some((false, FilePickerModal::new("Enviar archivo", "/Users/orbyt", "")));
            }
            MsgHit::ToggleStickers => {
                self.stickers_open = !self.stickers_open;
            }
            MsgHit::SendSticker(idx) => {
                if let Some(st) = STICKERS.get(idx) {
                    self.send_payload("sticker", st, "", "", "");
                }
            }
            MsgHit::BubbleAction(idx) => {
                self.tapback_msg_idx = if self.tapback_msg_idx == Some(idx) { None } else { Some(idx) };
            }
            MsgHit::PickTapback(msg_idx, tag_idx) => {
                if let (Some(m), Some(tag)) = (self.messages.get(msg_idx).cloned(), TAPBACKS.get(tag_idx)) {
                    let body = json_obj_raw(&[("reaction", json_escape(tag))]);
                    if pocketbase::update_record(COL_MESSAGES, &m.id, &body).is_ok() {
                        if let Some(local) = self.messages.get_mut(msg_idx) {
                            local.reaction = String::from(*tag);
                        }
                    }
                }
                self.tapback_msg_idx = None;
            }
            MsgHit::SaveAttachment(idx) => return self.save_attachment_and_open(idx),
        }
        AppAction::None
    }

    pub fn on_scroll(&mut self, delta: i32) {
        if let Some((_, ref mut picker)) = self.picker {
            picker.on_scroll(delta);
            return;
        }
        self.scroll_msg = (self.scroll_msg - delta * 28).max(0);
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if let Some((as_photo, mut picker)) = self.picker.take() {
            match picker.on_key(self.last_rect.get(), key) {
                PickerResult::Open => self.picker = Some((as_photo, picker)),
                PickerResult::Cancelled => {}
                PickerResult::Selected(path) => self.send_picked_file(&path, as_photo),
            }
            return AppAction::None;
        }
        if key.code == KeyCode::Escape {
            self.attach_menu_open = false;
            self.stickers_open = false;
            self.tapback_msg_idx = None;
            return AppAction::None;
        }

        let target = match self.focus_field {
            1 => &mut self.search_query,
            2 => &mut self.to_email_input,
            3 => &mut self.msg_input,
            _ => return AppAction::None,
        };
        match key.code {
            KeyCode::Backspace => {
                target.pop();
            }
            KeyCode::Enter => match self.focus_field {
                2 => self.verify_recipient_email(),
                3 => self.send_text_message(),
                _ => {}
            },
            KeyCode::Char(ch) if !key.ctrl && !key.alt && !ch.is_control() && target.len() < 320 => {
                target.push(ch);
            }
            _ => {}
        }
        AppAction::None
    }
}

/// Polling en segundo plano de mensajes entrantes usando NotificationKit (no bloqueante).
pub fn background_poll() {
    let Some((my_email, _)) = MessagesApp::my_identity() else {
        return;
    };
    if !prefs::is_network_allowed() || !net::is_ready() || pocketbase::in_backoff() {
        return;
    }
    let now = timer::uptime_ms();
    let last = LAST_BG_POLL_MS.load(Ordering::Acquire);
    if last == 0 {
        // Espera tras arrancar el escritorio antes del primer poll para no interferir con el arranque.
        LAST_BG_POLL_MS.store(
            now.saturating_sub(BG_POLL_INTERVAL_MS.saturating_sub(INITIAL_BOOT_DELAY_MS)).max(1),
            Ordering::Release,
        );
        return;
    }
    if now.saturating_sub(last) < BG_POLL_INTERVAL_MS {
        return;
    }
    if BG_POLL_RUNNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    if thread::spawn("msg-poll", move || {
        let filter = format!(
            "recipient_email='{}' && read_by_recipient=false",
            pb_filter_escape(&my_email)
        );
        match pocketbase::list_records_timeout(
            COL_MESSAGES,
            Some(&filter),
            Some("-created"),
            15,
            pocketbase::BG_TIMEOUT_MS,
        ) {
            Ok(items) => {
                if !items.is_empty() {
                    let mut seen = load_seen_ids();
                    let mut changed = false;
                    for j in items.iter().rev() {
                        let id = j.text_of("id");
                        if id.is_empty() || seen.iter().any(|s| s == &id) {
                            continue;
                        }
                        seen.push(id);
                        changed = true;

                        let sender_name = {
                            let n = j.text_of("sender_name");
                            if n.is_empty() { j.text_of("sender_email") } else { n }
                        };
                        let sender_email = j.text_of("sender_email").trim().to_ascii_lowercase();
                        let mtype = j.text_of("msg_type");
                        let preview = match mtype.as_str() {
                            "photo" => format!("Foto: {}", j.text_of("attachment_name")),
                            "file" => format!("Archivo: {}", j.text_of("attachment_name")),
                            "sticker" => format!("[{}]", j.text_of("body")),
                            _ => j.text_of("body"),
                        };
                        notifications::push_with_action(
                            "messages",
                            "Messages",
                            &sender_name,
                            &preview,
                            NotifKind::Info,
                            Some(AppId::Messages),
                            Some(sender_email),
                        );
                    }
                    if changed {
                        save_seen_ids(&seen);
                    }
                }
            }
            Err(_) => {
                pocketbase::note_network_failure(120_000);
            }
        }
        LAST_BG_POLL_MS.store(timer::uptime_ms().max(1), Ordering::Release);
        BG_POLL_RUNNING.store(false, Ordering::Release);
    })
    .is_err()
    {
        BG_POLL_RUNNING.store(false, Ordering::Release);
    }
}

fn load_seen_ids() -> Vec<String> {
    fs::read_to_string(SEEN_PATH)
        .unwrap_or_default()
        .lines()
        .map(|l| String::from(l.trim()))
        .filter(|l| !l.is_empty())
        .collect()
}

fn save_seen_ids(ids: &[String]) {
    let start = ids.len().saturating_sub(200);
    let out = ids[start..].join("\n");
    let _ = fs::mkdir("/Users/orbyt");
    let _ = fs::write_file(SEEN_PATH, out.as_bytes());
}

fn decode_thumbnail(b64: &str) -> Option<(u32, u32, Vec<u8>)> {
    let raw = pocketbase::base64_decode(b64);
    let dec = decode_image(&raw).ok()?;
    let max_w = 200u32;
    let max_h = 150u32;
    let mut tw = dec.width.max(1);
    let mut th = dec.height.max(1);
    if tw > max_w {
        th = (th * max_w / tw).max(1);
        tw = max_w;
    }
    if th > max_h {
        tw = (tw * max_h / th).max(1);
        th = max_h;
    }
    let rgba = resize_rgba_smart(&dec.rgba, dec.width, dec.height, tw, th);
    Some((tw, th, rgba))
}

fn make_pair_key(a: &str, b: &str) -> String {
    let a = a.trim().to_ascii_lowercase();
    let b = b.trim().to_ascii_lowercase();
    if a <= b {
        format!("{}|{}", a, b)
    } else {
        format!("{}|{}", b, a)
    }
}

fn avatar_color(email: &str) -> Color {
    const PALETTE: [Color; 6] = [
        Color::rgb(10, 132, 255),
        Color::rgb(48, 209, 88),
        Color::rgb(175, 82, 222),
        Color::rgb(255, 159, 10),
        Color::rgb(255, 55, 95),
        Color::rgb(90, 200, 250),
    ];
    let mut h = 0usize;
    for b in email.bytes() {
        h = h.wrapping_mul(31).wrapping_add(b as usize);
    }
    PALETTE[h % PALETTE.len()]
}

fn wrap_lines(text: &str, style: FontStyle, max_w: i32) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let cand = if cur.is_empty() { String::from(word) } else { format!("{} {}", cur, word) };
        if measure_text(&cand, style).0 <= max_w {
            cur = cand;
        } else {
            if !cur.is_empty() {
                out.push(cur);
            }
            cur = String::from(word);
        }
    }
    if !cur.is_empty() || out.is_empty() {
        out.push(cur);
    }
    out
}

fn tail_fit<'a>(text: &'a str, style: FontStyle, max_w: i32) -> &'a str {
    if measure_text(text, style).0 <= max_w {
        return text;
    }
    for (idx, _) in text.char_indices() {
        let sub = &text[idx..];
        if measure_text(sub, style).0 <= max_w {
            return sub;
        }
    }
    ""
}
