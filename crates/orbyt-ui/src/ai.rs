//! IA de Craft: RionAI (por defecto) o tu propia clave de API de OpenAI, Grok (xAI) o Anthropic (Claude).
//!
//! Las llamadas van directas por HTTPS con la pila de red nativa de OrbytOS (DNS + TCP + TLS 1.3).
//! Proveedor, modelos y claves se guardan en las preferencias del sistema (`prefs::ai_config`), que
//! CoreVault cifra en disco cuando está activado. Las claves no se muestran nunca enteras: solo sus
//! 4 últimos caracteres. Las tres APIs reciben el mismo prompt de sistema de Craft que RionAI, así
//! que responden con bloques ```orb que «Aplicar código» entiende.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use orbyt_kernel::net;

use crate::json::{self, Json};
use crate::prefs;

/// Proveedores en el orden en que salen en Craft. `rion` es RionAI.
pub const PROVIDERS: [&str; 4] = ["rion", "openai", "grok", "anthropic"];

pub struct Provider {
    pub label: &'static str,
    pub name: &'static str,
    base: &'static str,
    default_model: &'static str,
    key_prefix: &'static str,
}

pub fn provider(id: &str) -> Option<Provider> {
    Some(match id {
        "openai" => Provider { label: "OpenAI", name: "OpenAI", base: "https://api.openai.com/v1", default_model: "gpt-5", key_prefix: "sk-" },
        "grok" => Provider { label: "Grok", name: "Grok (xAI)", base: "https://api.x.ai/v1", default_model: "grok-4", key_prefix: "xai-" },
        "anthropic" => Provider { label: "Claude", name: "Anthropic", base: "https://api.anthropic.com/v1", default_model: "claude-opus-5-5", key_prefix: "sk-ant-" },
        _ => return None,
    })
}

/// Etiqueta corta para los botones de Craft.
pub fn label(id: &str) -> &'static str {
    provider(id).map(|p| p.label).unwrap_or("RionAI")
}

// ───────────────────────── configuración (líneas clave=valor en prefs) ─────────────────────────

fn cfg_get(key: &str) -> Option<String> {
    let cfg = prefs::ai_config();
    cfg.lines().find_map(|l| l.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v.to_string()))
}

fn cfg_set(key: &str, value: Option<&str>) {
    let cfg = prefs::ai_config();
    let mut out = String::new();
    for l in cfg.lines() {
        if l.split_once('=').map(|(k, _)| k) != Some(key) && !l.is_empty() {
            out.push_str(l);
            out.push('\n');
        }
    }
    if let Some(v) = value {
        out.push_str(&format!("{}={}\n", key, v));
    }
    prefs::set_ai_config(&out);
}

fn valid_key(p: &Provider, k: &str) -> bool {
    k.starts_with(p.key_prefix) && (20..=400).contains(&k.len()) && k.bytes().all(|c| c.is_ascii_graphic() && c != b'"' && c != b'\\')
}

fn valid_model(m: &str) -> bool {
    !m.is_empty() && m.len() <= 100 && m.bytes().all(|c| c.is_ascii_alphanumeric() || b"-._:/".contains(&c))
}

fn key_for(id: &str) -> Option<String> {
    let p = provider(id)?;
    cfg_get(&format!("key.{}", id)).filter(|k| valid_key(&p, k))
}

/// Los 4 últimos caracteres de la clave guardada, para mostrarla sin revelarla.
pub fn key_hint(id: &str) -> Option<String> {
    key_for(id).map(|k| k[k.len() - 4..].to_string())
}

pub fn model_for(id: &str) -> String {
    cfg_get(&format!("model.{}", id))
        .filter(|m| valid_model(m))
        .unwrap_or_else(|| provider(id).map(|p| p.default_model.to_string()).unwrap_or_default())
}

pub fn set_model(id: &str, model: &str) {
    if provider(id).is_some() && valid_model(model) {
        cfg_set(&format!("model.{}", id), Some(model));
    }
}

/// Proveedor en uso: `rion` salvo que haya otro elegido con su clave guardada.
pub fn active() -> &'static str {
    let chosen = cfg_get("provider").unwrap_or_default();
    PROVIDERS
        .iter()
        .copied()
        .find(|p| *p == chosen && (*p == "rion" || key_for(p).is_some()))
        .unwrap_or("rion")
}

/// Pone en uso un proveedor (solo si tiene clave, salvo RionAI).
pub fn set_active(id: &str) -> Result<(), String> {
    if id != "rion" {
        let p = provider(id).ok_or("Proveedor desconocido")?;
        if key_for(id).is_none() {
            return Err(format!("Primero guarda tu clave de API de {}.", p.name));
        }
    }
    cfg_set("provider", Some(id));
    Ok(())
}

// ───────────────────────── llamadas HTTPS ─────────────────────────

fn ensure_network() -> Result<(), String> {
    if !prefs::is_network_allowed() {
        return Err(String::from("La red está desactivada (modo avión o Wi-Fi apagado)."));
    }
    if !net::is_ready() {
        return Err(String::from("No hay conexión a Internet."));
    }
    if !net::dhcp_acquired() && net::guest_ip() == net::DEFAULT_GUEST_IP && net::e1000::link_up() {
        let _ = net::dhcp_acquire(2500);
    }
    Ok(())
}

fn headers(id: &str, key: &str) -> String {
    let mut h = String::from("User-Agent: OrbytOS-Craft/1.0\r\nAccept: application/json\r\nContent-Type: application/json\r\n");
    if id == "anthropic" {
        h.push_str(&format!("x-api-key: {}\r\nanthropic-version: 2026-10-21\r\n", key));
    } else {
        h.push_str(&format!("Authorization: Bearer {}\r\n", key));
    }
    h
}

fn api_error(name: &str, status: u16, body: &Json) -> String {
    let msg = body
        .get("error")
        .and_then(|e| e.str_of("message").map(str::to_string).or_else(|| match e {
            Json::Str(s) => Some(s.clone()),
            _ => None,
        }))
        .or_else(|| body.str_of("message").map(str::to_string))
        .unwrap_or_else(|| format!("HTTP {}", status));
    match status {
        401 | 403 => format!("{} rechazó la clave de API ({}).", name, msg),
        429 => format!("{}: límite de uso o saldo agotado ({}).", name, msg),
        404 => format!("{}: el modelo no existe o tu cuenta no tiene acceso ({}).", name, msg),
        _ => format!("{}: {}", name, msg),
    }
}

fn call(id: &str, key: &str, extra: &str, method: &str, path: &str, body: Option<&str>, timeout_ms: u64) -> Result<Json, String> {
    let p = provider(id).ok_or("Proveedor desconocido")?;
    ensure_network()?;
    let url = format!("{}{}", p.base, path);
    let resp = net::http_request(method, &url, &(headers(id, key) + extra), body.map(str::as_bytes), timeout_ms, 512 * 1024)
        .map_err(|e| format!("{}: {}", p.name, e))?;
    let text = core::str::from_utf8(&resp.body).unwrap_or("");
    let data = json::parse(text).unwrap_or(Json::Obj(Vec::new()));
    if resp.status_code != 200 {
        return Err(api_error(p.name, resp.status_code, &data));
    }
    Ok(data)
}

/// Modelos de texto de la cuenta (también comprueba que la clave funciona).
fn list_models(id: &str, key: &str) -> Result<Vec<String>, String> {
    let data = call(id, key, "", "GET", "/models", None, 30_000)?;
    let skip = ["embed", "tts", "whisper", "dall-e", "image", "audio", "realtime", "transcribe", "moderation", "search", "davinci", "babbage", "codex", "computer-use", "vision", "sora"];
    let mut ids: Vec<String> = data
        .get("data")
        .map(|d| d.as_array())
        .unwrap_or(&[])
        .iter()
        .filter_map(|m| m.str_of("id").map(str::to_string))
        .filter(|m| match id {
            "openai" => {
                let b = m.as_bytes();
                (m.starts_with("gpt-") || m.starts_with("chatgpt") || (b.first() == Some(&b'o') && b.get(1).map_or(false, u8::is_ascii_digit)))
                    && !skip.iter().any(|s| m.contains(s))
            }
            "grok" => m.contains("grok") && !skip.iter().any(|s| m.contains(s)),
            _ => true,
        })
        .filter(|m| valid_model(m))
        .collect();
    if id == "openai" {
        ids.sort();
        ids.reverse();
    }
    Ok(ids)
}

/// Comprueba la clave contra la API y la guarda; la pone en uso. Devuelve los modelos de la cuenta.
pub fn save_key(id: &str, key: &str) -> Result<Vec<String>, String> {
    let p = provider(id).ok_or("Proveedor desconocido")?;
    let key = key.trim();
    if !valid_key(&p, key) {
        return Err(format!("Eso no parece una clave de API de {} (empieza por «{}»).", p.name, p.key_prefix));
    }
    let models = list_models(id, key)?;
    cfg_set(&format!("key.{}", id), Some(key));
    if cfg_get(&format!("model.{}", id)).is_none() {
        let pick = models.iter().find(|m| m.as_str() == p.default_model).or_else(|| models.first()).cloned();
        set_model(id, pick.as_deref().unwrap_or(p.default_model));
    }
    cfg_set("provider", Some(id));
    Ok(models)
}

/// Borra la clave guardada (y vuelve a RionAI si era la que estaba en uso).
pub fn remove_key(id: &str) {
    cfg_set(&format!("key.{}", id), None);
    if cfg_get("provider").as_deref() == Some(id) {
        cfg_set("provider", Some("rion"));
    }
}

/// Modelos de la cuenta para un proveedor con clave guardada.
pub fn models(id: &str) -> Result<Vec<String>, String> {
    let key = key_for(id).ok_or("No hay clave guardada")?;
    list_models(id, &key)
}

/// Autoprueba de arranque, solo con `ORBYT_AI_SELFTEST=1` al compilar: prueba claves falsas contra las
/// tres APIs (deben responder «clave rechazada», lo que demuestra que DNS + TLS + HTTP llegan) y deja
/// una clave falsa de Anthropic guardada para ver la pestaña IA de Craft en ese estado.
pub fn selftest() {
    use orbyt_kernel::serial_println;
    serial_println!("[AITEST] inicio");
    if !net::dhcp_acquired() {
        match net::dhcp_acquire(5000) {
            Some(cfg) => serial_println!("[AITEST] DHCP {}", net::format_ip(cfg.ip)),
            None => serial_println!("[AITEST] DHCP falló"),
        }
    }
    let fake = [
        ("openai", "sk-proj-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"),
        ("grok", "xai-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"),
        ("anthropic", "sk-ant-api03-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"),
    ];
    for (id, key) in fake {
        let t0 = orbyt_kernel::timer::uptime_ms();
        match save_key(id, key) {
            Ok(m) => serial_println!("[AITEST] {}: aceptada?! {} modelos", id, m.len()),
            Err(e) => serial_println!("[AITEST] {}: {} ({} ms)", id, e, orbyt_kernel::timer::uptime_ms() - t0),
        }
    }
    serial_println!("[AITEST] formato: {:?}", save_key("openai", "hola").err());
    serial_println!("[AITEST] activo sin clave: {} / usar anthropic: {:?}", active(), set_active("anthropic").err());
    cfg_set("key.anthropic", Some("sk-ant-api03-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxAbCd"));
    cfg_set("provider", Some("anthropic"));
    serial_println!("[AITEST] con clave: activo={} pista={:?} modelo={}", active(), key_hint("anthropic"), model_for("anthropic"));
    match ask("Responde solo OK", "Hola") {
        Ok(t) => serial_println!("[AITEST] ask: {}", t),
        Err(e) => serial_println!("[AITEST] ask (clave falsa): {}", e),
    }
    serial_println!("[AITEST] fin");
}

/// Modelos con el respaldo de Anthropic en el servidor (una negativa se reintenta en otro modelo).
fn anthropic_fallback(model: &str) -> bool {
    ["claude-fable-5-2", "claude-fable-5-1", "claude-opus-5-5", "claude-opus-5", "claude-sonnet-5-5"].contains(&model)
}

/// Pide al proveedor en uso (que no sea RionAI) una respuesta a `user` con el prompt de sistema `system`.
pub fn ask(system: &str, user: &str) -> Result<String, String> {
    let id = active();
    let p = provider(id).ok_or("RionAI no va por aquí")?;
    let key = key_for(id).ok_or_else(|| format!("Falta tu clave de API de {}.", p.name))?;
    let model = model_for(id);
    let mut body = String::from("{\"model\":");
    json::push_str(&mut body, &model);
    let data = if id == "anthropic" {
        body.push_str(",\"max_tokens\":16000,\"system\":");
        json::push_str(&mut body, system);
        body.push_str(",\"messages\":[{\"role\":\"user\",\"content\":");
        json::push_str(&mut body, user);
        body.push_str("}]");
        let mut extra = "";
        if anthropic_fallback(&model) {
            body.push_str(",\"fallbacks\":\"default\"");
            extra = "anthropic-beta: server-side-fallback-2026-07-01\r\n";
        }
        body.push('}');
        call(id, &key, extra, "POST", "/messages", Some(&body), 300_000)?
    } else {
        body.push_str(",\"messages\":[{\"role\":\"system\",\"content\":");
        json::push_str(&mut body, system);
        body.push_str("},{\"role\":\"user\",\"content\":");
        json::push_str(&mut body, user);
        body.push_str("}]}");
        call(id, &key, "", "POST", "/chat/completions", Some(&body), 300_000)?
    };
    let (text, cut) = if id == "anthropic" {
        let stop = data.str_of("stop_reason").unwrap_or("");
        if stop == "refusal" {
            return Err(format!("{} ({}) ha rechazado la petición. Prueba a reformularla.", p.name, model));
        }
        let mut t = String::new();
        for b in data.get("content").map(|c| c.as_array()).unwrap_or(&[]) {
            if b.str_of("type") == Some("text") {
                t.push_str(b.str_of("text").unwrap_or(""));
            }
        }
        (t, stop == "max_tokens")
    } else {
        let choice = data.get("choices").and_then(|c| c.as_array().first());
        let t = choice.and_then(|c| c.get("message")).and_then(|m| m.str_of("content")).unwrap_or("").to_string();
        (t, choice.and_then(|c| c.str_of("finish_reason")) == Some("length"))
    };
    let text = text.trim();
    if text.is_empty() {
        return Err(format!("{} no devolvió texto.", p.name));
    }
    Ok(if cut { format!("{}\n\n(La respuesta se cortó por largo.)", text) } else { text.to_string() })
}
