//! RionAI actions: lets the assistant *do* things in OrbytOS, not only talk.
//!
//! RionAI's system prompt tells the model to append lines like
//! `>>ACCION escribir_nota | Lista de la compra | Leche\nPan` to its reply. Those lines are
//! removed from the visible answer and turned into [`RionAction`]s that the desktop runs
//! (open apps, write notes, create a Craft app, download with Dolphin, open a URL in Orbit…).
//! When RionAI is offline/unlinked, a small local parser recognises the same intents in the
//! user's own words, so "abre notas y escribe hola" still works.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::apps::AppId;

#[derive(Clone, Debug)]
pub enum RionAction {
    OpenApp(String),
    WriteNote { title: String, text: String },
    OpenUrl(String),
    Search(String),
    Download(String),
    /// `code` is filled in by RionAI (OrbytScript) before the action reaches the desktop.
    CreateApp { name: String, desc: String, code: Option<String> },
    Wallpaper(String),
}

impl RionAction {
    /// Short line shown under RionAI's answer so the user sees what was done.
    pub fn describe(&self) -> String {
        match self {
            RionAction::OpenApp(a) => format!("• Abriendo {}", a),
            RionAction::WriteNote { title, .. } => format!("• Nota \"{}\" escrita en Notas", title),
            RionAction::OpenUrl(u) => format!("• Abriendo {} en Orbit", u),
            RionAction::Search(q) => format!("• Buscando \"{}\" en Orbit", q),
            RionAction::Download(u) => format!("• Descargando {} con Dolphin", u),
            RionAction::CreateApp { name, code, .. } => {
                if code.is_some() {
                    format!("• App \"{}\" creada en Craft por RionAI", name)
                } else {
                    format!("• Proyecto \"{}\" creado en Craft", name)
                }
            }
            RionAction::Wallpaper(p) => format!("• Fondo de pantalla: {}", p),
        }
    }
}

/// Splits RionAI's reply into the visible text and the actions it asked for.
pub fn parse_reply(reply: &str) -> (String, Vec<RionAction>) {
    let mut text = String::new();
    let mut acts = Vec::new();
    for line in reply.lines() {
        let t = line.trim();
        let body = t
            .strip_prefix(">>ACCION")
            .or_else(|| t.strip_prefix(">> ACCION"))
            .or_else(|| t.strip_prefix(">>ACCIÓN"))
            .or_else(|| t.strip_prefix(">>ACTION"));
        if let Some(b) = body {
            if let Some(a) = parse_action_line(b.trim()) {
                acts.push(a);
            }
            continue;
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(line);
    }
    (String::from(text.trim()), acts)
}

fn parse_action_line(b: &str) -> Option<RionAction> {
    let mut parts = b.split('|').map(|p| p.trim());
    let verb = parts.next()?.to_lowercase();
    let a1 = String::from(parts.next().unwrap_or(""));
    let rest: Vec<&str> = parts.collect();
    let a2 = rest.join(" | ").replace("\\n", "\n");
    match verb.as_str() {
        "abrir_app" | "abrir" | "open_app" if !a1.is_empty() => Some(RionAction::OpenApp(a1)),
        "escribir_nota" | "nota" | "write_note" => Some(RionAction::WriteNote {
            title: if a1.is_empty() { String::from("Nota de RionAI") } else { a1 },
            text: a2,
        }),
        "abrir_url" | "url" | "open_url" if !a1.is_empty() => Some(RionAction::OpenUrl(a1)),
        "buscar" | "search" if !a1.is_empty() => Some(RionAction::Search(a1)),
        "descargar" | "download" if !a1.is_empty() => Some(RionAction::Download(a1)),
        "crear_app" | "create_app" => Some(RionAction::CreateApp {
            name: if a1.is_empty() { String::from("MiApp") } else { a1 },
            desc: a2,
            code: None,
        }),
        "fondo" | "wallpaper" if !a1.is_empty() => Some(RionAction::Wallpaper(a1)),
        _ => None,
    }
}

/// Maps an app name as the user/model writes it to a built-in app.
pub fn app_by_name(name: &str) -> Option<AppId> {
    let n = name.trim().to_lowercase();
    let n = n.trim_start_matches("la app ").trim_start_matches("app ").trim_start_matches("el ").trim_start_matches("la ");
    let table: &[(&[&str], AppId)] = &[
        (&["notas", "notes", "nota", "bloc de notas"], AppId::Notes),
        (&["craft", "craft studio"], AppId::Craft),
        (&["oreo", "maquina virtual", "máquina virtual", "virtual machine"], AppId::Oreo),
        (&["dolphin store", "tienda", "app store", "store"], AppId::DolphinStore),
        (&["messages", "mensajes", "chat"], AppId::Messages),
        (&["orbytdrop", "airdrop", "compartir archivos", "enviar archivo"], AppId::OrbytDrop),
        (&["copias de seguridad", "copia de seguridad", "backup", "copias"], AppId::Backup),
        (&["tiempo", "clima", "weather", "el tiempo", "meteo"], AppId::Weather),
        (&["pdfer", "pdf", "visor de pdf", "lector de pdf", "pdf viewer"], AppId::PdFer),
        (&["compresor", "zip", "descompresor", "archiver", "unzip"], AppId::Zipper),
        (&["rionai", "rion", "ia", "chat de ia", "chatbot"], AppId::RionAi),
        (&["dolphin", "descargas"], AppId::Dolphin),
        (&["orbit", "navegador", "browser", "internet", "web"], AppId::Browser),
        (&["terminal", "consola"], AppId::Terminal),
        (&["explorer", "explorador", "archivos", "finder"], AppId::Explorer),
        (&["fotos", "photos", "galeria", "galería"], AppId::Photos),
        (&["audiox", "adiox", "musica", "música", "music"], AppId::Audiox),
        (&["lookin", "videollamada", "facetime"], AppId::LookIn),
        (&["calendario", "calendar"], AppId::Calendar),
        (&["reloj", "clock"], AppId::Clock),
        (&["tareas", "tasks", "recordatorios"], AppId::Tasks),
        (&["calculadora", "calculator"], AppId::Calculator),
        (&["conversor", "converter"], AppId::Converter),
        (&["ajustes", "configuracion", "configuración", "settings", "preferencias"], AppId::Settings),
        (&["phone mirroring", "phone", "mirroring", "movil", "móvil", "telefono", "teléfono"], AppId::PhoneMirror),
        (&["monitor", "monitor de actividad", "activity monitor"], AppId::ActivityMonitor),
        (&["post-its", "postits", "post-it", "notas adhesivas"], AppId::PostIts),
        (&["dibujo", "paint", "paint studio", "canvas"], AppId::Paint),
        (&["llavero", "vault", "passvault", "keychain", "contraseñas", "keysafe", "key safe"], AppId::Vault),
        (&["translatekit", "translate kit", "apps de linux", "linux"], AppId::TranslateKit),
        (&["chromium", "navegador chromium"], AppId::Chromium),
        (&["discos", "diskutil", "utilidad de discos", "almacenamiento"], AppId::DiskUtil),
    ];
    for (names, id) in table {
        if names.iter().any(|k| n == *k || n.starts_with(k)) {
            return Some(*id);
        }
    }
    None
}

fn find_url(s: &str) -> Option<String> {
    for w in s.split_whitespace() {
        let w = w.trim_matches(|c: char| c == '"' || c == '\'' || c == ',' || c == '(' || c == ')');
        let lw = w.to_lowercase();
        if lw.starts_with("http://") || lw.starts_with("https://") {
            return Some(String::from(w.trim_end_matches('.')));
        }
        let host_like = lw.contains('.') && !lw.ends_with('.') && lw.split('.').last().is_some_and(|tld| (2..=6).contains(&tld.len()) && tld.chars().all(|c| c.is_ascii_alphabetic()));
        if host_like && !lw.contains('@') && lw.chars().all(|c| c.is_ascii_alphanumeric() || "-._/:?=&%#".contains(c)) {
            return Some(format!("https://{}", w.trim_end_matches('.')));
        }
    }
    None
}

/// Text after the first of `keys` found in `s` (case-insensitive), trimmed.
fn after<'a>(s: &'a str, lower: &str, keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(p) = lower.find(k) {
            let rest = s.get(p + k.len()..)?.trim();
            if !rest.is_empty() {
                return Some(rest.trim_matches(|c: char| c == '"' || c == '\'' || c == ':' || c == ' ' || c == '.'));
            }
        }
    }
    None
}

/// Offline understanding of the most common requests (used when RionAI did not answer
/// with actions itself, e.g. no link to rionai.xyz).
pub fn local_intents(q: &str) -> Vec<RionAction> {
    let mut out = Vec::new();
    let l = q.to_lowercase();
    let wants_open = ["abre ", "abrir ", "open ", "lanza ", "inicia "].iter().any(|k| l.starts_with(k) || l.contains(&format!(" {}", k)));

    // Craft app creation
    if (l.contains("crea") || l.contains("haz") || l.contains("create") || l.contains("make")) && l.contains("app") {
        let desc = String::from(q.trim());
        let name = after(q, &l, &["llamada ", "que se llame ", "called ", "named "])
            .map(|s| String::from(s.split_whitespace().take(3).collect::<Vec<_>>().join(" ")))
            .unwrap_or_else(|| String::from("MiApp"));
        out.push(RionAction::CreateApp { name, desc, code: None });
        return out;
    }
    // Downloads
    if l.contains("descarga") || l.contains("download") || l.contains("baja ") {
        if let Some(u) = find_url(q) {
            out.push(RionAction::Download(u));
            return out;
        }
    }
    // Notes
    if l.contains("nota") || l.contains("note") {
        if let Some(t) = after(q, &l, &["que diga ", "que ponga ", "escribe ", "escribir ", "con el texto ", "saying ", "write "]) {
            out.push(RionAction::WriteNote { title: String::from("Nota de RionAI"), text: String::from(t) });
            return out;
        }
    }
    // Search
    if let Some(t) = after(q, &l, &["busca en google ", "buscar en google ", "busca ", "buscar ", "search for ", "search ", "googlea "]) {
        if find_url(t).is_none() {
            out.push(RionAction::Search(String::from(t)));
            return out;
        }
    }
    // URLs
    if let Some(u) = find_url(q) {
        out.push(RionAction::OpenUrl(u));
        return out;
    }
    // Apps
    if wants_open {
        if let Some(rest) = after(q, &l, &["abre ", "abrir ", "open ", "lanza ", "inicia "]) {
            let first = rest.split(|c: char| c == ',' || c == '.').next().unwrap_or(rest);
            let first = first.split(" y ").next().unwrap_or(first);
            if app_by_name(first).is_some() {
                out.push(RionAction::OpenApp(String::from(first.trim())));
            }
        }
    }
    out
}
