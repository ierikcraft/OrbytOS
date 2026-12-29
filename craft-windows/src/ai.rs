//! IA de Craft: RionAI (por defecto) o tu propia clave de API de OpenAI, Grok (xAI) o Anthropic (Claude).
//!
//! - Las claves se guardan cifradas con DPAPI de Windows (solo tu usuario de Windows puede descifrarlas) en
//!   `%USERPROFILE%\CraftOrbytOS\.ia_<proveedor>.key`, y nunca vuelven a la interfaz: solo sus 4 últimos caracteres.
//! - Viajan a la API en un archivo de configuración temporal de curl, nunca en la línea de comandos.
//! - Proveedor y modelo elegidos: `%USERPROFILE%\CraftOrbytOS\.ia_config` (texto, sin secretos).
//! - Las tres APIs reciben el mismo prompt de sistema que RionAI (`rion_craft_prompt.txt`), así que todas
//!   responden con bloques ```orb que el botón «Aplicar código» entiende.

use super::*;

pub const PROVIDERS: [&str; 3] = ["openai", "grok", "anthropic"];

struct Provider {
    name: &'static str,
    base: &'static str,
    default_model: &'static str,
    key_prefix: &'static str,
}

fn provider(id: &str) -> Option<Provider> {
    Some(match id {
        "openai" => Provider { name: "OpenAI", base: "https://api.openai.com/v1", default_model: "gpt-5", key_prefix: "sk-" },
        "grok" => Provider { name: "Grok (xAI)", base: "https://api.x.ai/v1", default_model: "grok-4", key_prefix: "xai-" },
        "anthropic" => Provider { name: "Anthropic", base: "https://api.anthropic.com/v1", default_model: "claude-opus-5-5", key_prefix: "sk-ant-" },
        _ => return None,
    })
}

// ───────────────────────── JSON mínimo (para leer las respuestas) ─────────────────────────

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn get(&self, k: &str) -> Option<&Json> {
        match self {
            Json::Obj(v) => v.iter().find(|(n, _)| n == k).map(|(_, j)| j),
            _ => None,
        }
    }
    pub fn at(&self, i: usize) -> Option<&Json> {
        match self {
            Json::Arr(v) => v.get(i),
            _ => None,
        }
    }
    pub fn str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn arr(&self) -> &[Json] {
        match self {
            Json::Arr(v) => v,
            _ => &[],
        }
    }
    pub fn parse(s: &str) -> Option<Json> {
        let mut p = Parser { b: s.as_bytes(), i: 0 };
        let v = p.value()?;
        p.ws();
        (p.i == p.b.len()).then_some(v)
    }
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\n' | b'\r' | b'\t') {
            self.i += 1;
        }
    }
    fn lit(&mut self, w: &str, v: Json) -> Option<Json> {
        self.b[self.i..].starts_with(w.as_bytes()).then(|| {
            self.i += w.len();
            v
        })
    }
    fn value(&mut self) -> Option<Json> {
        self.ws();
        match *self.b.get(self.i)? {
            b'{' => {
                self.i += 1;
                let mut v = Vec::new();
                self.ws();
                if self.b.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Some(Json::Obj(v));
                }
                loop {
                    self.ws();
                    let Json::Str(k) = self.string()? else { return None };
                    self.ws();
                    if self.b.get(self.i) != Some(&b':') {
                        return None;
                    }
                    self.i += 1;
                    v.push((k, self.value()?));
                    self.ws();
                    match self.b.get(self.i)? {
                        b',' => self.i += 1,
                        b'}' => {
                            self.i += 1;
                            return Some(Json::Obj(v));
                        }
                        _ => return None,
                    }
                }
            }
            b'[' => {
                self.i += 1;
                let mut v = Vec::new();
                self.ws();
                if self.b.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Some(Json::Arr(v));
                }
                loop {
                    v.push(self.value()?);
                    self.ws();
                    match self.b.get(self.i)? {
                        b',' => self.i += 1,
                        b']' => {
                            self.i += 1;
                            return Some(Json::Arr(v));
                        }
                        _ => return None,
                    }
                }
            }
            b'"' => self.string(),
            b't' => self.lit("true", Json::Bool(true)),
            b'f' => self.lit("false", Json::Bool(false)),
            b'n' => self.lit("null", Json::Null),
            _ => {
                let st = self.i;
                while self.i < self.b.len() && matches!(self.b[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                    self.i += 1;
                }
                std::str::from_utf8(&self.b[st..self.i]).ok()?.parse().ok().map(Json::Num)
            }
        }
    }
    fn hex4(&mut self) -> Option<u32> {
        let h = std::str::from_utf8(self.b.get(self.i..self.i + 4)?).ok()?;
        self.i += 4;
        u32::from_str_radix(h, 16).ok()
    }
    fn string(&mut self) -> Option<Json> {
        if self.b.get(self.i) != Some(&b'"') {
            return None;
        }
        self.i += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let c = *self.b.get(self.i)?;
            self.i += 1;
            match c {
                b'"' => return String::from_utf8(out).ok().map(Json::Str),
                b'\\' => {
                    let e = *self.b.get(self.i)?;
                    self.i += 1;
                    let ch = match e {
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'u' => {
                            let mut cp = self.hex4()?;
                            if (0xD800..0xDC00).contains(&cp) && self.b.get(self.i..self.i + 2) == Some(b"\\u") {
                                self.i += 2;
                                let lo = self.hex4()?;
                                cp = 0x10000 + ((cp - 0xD800) << 10) + (lo.wrapping_sub(0xDC00) & 0x3FF);
                            }
                            char::from_u32(cp).unwrap_or('\u{FFFD}')
                        }
                        o => o as char,
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                c => out.push(c),
            }
        }
    }
}

// ───────────────────────── claves cifradas (DPAPI) ─────────────────────────

#[repr(C)]
struct DataBlob {
    len: u32,
    data: *mut u8,
}

#[link(name = "crypt32")]
extern "system" {
    fn CryptProtectData(input: *const DataBlob, desc: *const u16, entropy: *const DataBlob, reserved: *mut std::ffi::c_void, prompt: *mut std::ffi::c_void, flags: u32, out: *mut DataBlob) -> i32;
    fn CryptUnprotectData(input: *const DataBlob, desc: *mut *mut u16, entropy: *const DataBlob, reserved: *mut std::ffi::c_void, prompt: *mut std::ffi::c_void, flags: u32, out: *mut DataBlob) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn LocalFree(p: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
}

const ENTROPY: &[u8] = b"CraftOrbytOS-IA-v1";
const CRYPTPROTECT_UI_FORBIDDEN: u32 = 1;

fn dpapi(data: &[u8], protect: bool) -> Option<Vec<u8>> {
    let input = DataBlob { len: data.len() as u32, data: data.as_ptr() as *mut u8 };
    let ent = DataBlob { len: ENTROPY.len() as u32, data: ENTROPY.as_ptr() as *mut u8 };
    let mut out = DataBlob { len: 0, data: std::ptr::null_mut() };
    let ok = unsafe {
        if protect {
            CryptProtectData(&input, std::ptr::null(), &ent, std::ptr::null_mut(), std::ptr::null_mut(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, std::ptr::null_mut(), &ent, std::ptr::null_mut(), std::ptr::null_mut(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        }
    };
    if ok == 0 || out.data.is_null() {
        return None;
    }
    let v = unsafe { std::slice::from_raw_parts(out.data, out.len as usize).to_vec() };
    unsafe { LocalFree(out.data as *mut _) };
    Some(v)
}

fn key_path(p: &str) -> PathBuf {
    home().join("CraftOrbytOS").join(format!(".ia_{}.key", p))
}

fn valid_api_key(p: &Provider, k: &str) -> bool {
    k.starts_with(p.key_prefix) && (20..=400).contains(&k.len()) && k.bytes().all(|c| c.is_ascii_graphic() && c != b'"' && c != b'\\')
}

fn load_key(p: &str) -> Option<String> {
    let blob = fs::read(key_path(p)).ok()?;
    let k = String::from_utf8(dpapi(&blob, false)?).ok()?;
    let prov = provider(p)?;
    valid_api_key(&prov, &k).then_some(k)
}

fn save_key(p: &str, key: &str) -> Result<(), String> {
    let blob = dpapi(key.as_bytes(), true).ok_or("Windows no pudo cifrar la clave")?;
    let _ = fs::create_dir_all(home().join("CraftOrbytOS"));
    fs::write(key_path(p), blob).map_err(|e| e.to_string())
}

// ───────────────────────── configuración ─────────────────────────

fn config_path() -> PathBuf {
    home().join("CraftOrbytOS").join(".ia_config")
}

/// (provider in use, model chosen per provider)
fn load_config() -> (String, Vec<(String, String)>) {
    let mut prov = String::from("rion");
    let mut models = Vec::new();
    if let Ok(t) = fs::read_to_string(config_path()) {
        for line in t.lines() {
            if let Some((k, v)) = line.split_once('=') {
                let (k, v) = (k.trim(), v.trim());
                if k == "provider" && (v == "rion" || provider(v).is_some()) {
                    prov = v.to_string();
                } else if let Some(p) = k.strip_prefix("model.") {
                    if provider(p).is_some() && valid_model(v) {
                        models.push((p.to_string(), v.to_string()));
                    }
                }
            }
        }
    }
    (prov, models)
}

fn save_config(prov: &str, models: &[(String, String)]) -> Result<(), String> {
    let mut t = format!("provider={}\n", prov);
    for (p, m) in models {
        t.push_str(&format!("model.{}={}\n", p, m));
    }
    let _ = fs::create_dir_all(home().join("CraftOrbytOS"));
    fs::write(config_path(), t).map_err(|e| e.to_string())
}

fn valid_model(m: &str) -> bool {
    !m.is_empty() && m.len() <= 100 && m.bytes().all(|c| c.is_ascii_alphanumeric() || b"-._:/".contains(&c))
}

fn model_for(p: &str) -> String {
    let (_, models) = load_config();
    models.into_iter().find(|(k, _)| k == p).map(|(_, m)| m).unwrap_or_else(|| provider(p).map(|x| x.default_model.to_string()).unwrap_or_default())
}

/// The provider in use: "rion" unless another one is chosen and has a key.
pub fn active_provider() -> String {
    let (p, _) = load_config();
    if p != "rion" && load_key(&p).is_none() {
        return "rion".into();
    }
    p
}

/// JSON for the UI: provider in use, model per provider and the last 4 characters of each saved key.
pub fn config_json() -> String {
    let (prov, _) = load_config();
    let mut parts = Vec::new();
    for p in PROVIDERS {
        let key = load_key(p).map(|k| k.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect::<String>());
        parts.push(format!(
            "{}:{{\"model\":{},\"key\":{}}}",
            json_escape(p),
            json_escape(&model_for(p)),
            key.map(|k| json_escape(&k)).unwrap_or_else(|| "null".into())
        ));
    }
    format!("{{\"provider\":{},\"active\":{},{}}}", json_escape(&prov), json_escape(&active_provider()), parts.join(","))
}

/// POST /api/ai/config {"provider":"…","model":"…"}: chooses the provider (and its model).
pub fn set_config(body: &[u8]) -> Result<String, String> {
    let j = Json::parse(&String::from_utf8_lossy(body)).ok_or("Petición no válida")?;
    let (mut prov, mut models) = load_config();
    if let Some(p) = j.get("provider").and_then(Json::str) {
        if p != "rion" {
            let info = provider(p).ok_or("Proveedor desconocido")?;
            if load_key(p).is_none() {
                return Err(format!("Primero guarda tu clave de API de {}.", info.name));
            }
        }
        prov = p.to_string();
    }
    if let (Some(p), Some(m)) = (j.get("for").and_then(Json::str), j.get("model").and_then(Json::str)) {
        provider(p).ok_or("Proveedor desconocido")?;
        if !valid_model(m) {
            return Err("Nombre de modelo no válido".into());
        }
        models.retain(|(k, _)| k != p);
        models.push((p.to_string(), m.to_string()));
    }
    save_config(&prov, &models)?;
    Ok(config_json())
}

// ───────────────────────── llamadas a las APIs ─────────────────────────

fn auth_headers(p: &str, key: &str) -> Vec<String> {
    if p == "anthropic" {
        vec![format!("x-api-key: {}", key), "anthropic-version: 2026-10-21".into()]
    } else {
        vec![format!("Authorization: Bearer {}", key)]
    }
}

fn api_error(name: &str, status: u16, resp: &str) -> String {
    let msg = Json::parse(resp)
        .and_then(|j| {
            j.get("error")
                .and_then(|e| e.get("message").and_then(Json::str).map(str::to_string).or_else(|| e.str().map(str::to_string)))
                .or_else(|| j.get("message").and_then(Json::str).map(str::to_string))
        })
        .unwrap_or_else(|| format!("HTTP {}", status));
    match status {
        401 | 403 => format!("{} rechazó la clave de API ({}). Revísala en la pestaña IA.", name, msg),
        429 => format!("{}: límite de uso o saldo agotado ({}).", name, msg),
        404 => format!("{}: el modelo no existe o tu cuenta no tiene acceso ({}).", name, msg),
        _ => format!("{}: {}", name, msg),
    }
}

/// Text-chat models of the account, newest first as the API lists them. Also checks that the key works.
fn list_models(p: &str, key: &str) -> Result<Vec<String>, String> {
    let info = provider(p).ok_or("Proveedor desconocido")?;
    let (status, resp) = https_send("GET", &format!("{}/models", info.base), None, &auth_headers(p, key), 30)?;
    if status != 200 {
        return Err(api_error(info.name, status, &resp));
    }
    let j = Json::parse(&resp).ok_or_else(|| format!("{}: respuesta no válida", info.name))?;
    let skip = ["embed", "tts", "whisper", "dall-e", "image", "audio", "realtime", "transcribe", "moderation", "search", "davinci", "babbage", "codex", "computer-use", "vision", "sora"];
    let mut ids: Vec<String> = j
        .get("data")
        .map(|d| d.arr())
        .unwrap_or(&[])
        .iter()
        .filter_map(|m| m.get("id").and_then(Json::str).map(str::to_string))
        .filter(|id| match p {
            "openai" => (id.starts_with("gpt-") || id.starts_with("chatgpt") || id.as_bytes().first() == Some(&b'o') && id.as_bytes().get(1).map_or(false, u8::is_ascii_digit)) && !skip.iter().any(|s| id.contains(s)),
            "grok" => id.contains("grok") && !skip.iter().any(|s| id.contains(s)),
            _ => true,
        })
        .collect();
    if p == "openai" {
        ids.sort();
        ids.reverse();
    }
    Ok(ids)
}

/// POST /api/ai/key {"provider":"…","key":"…"}: checks the key against the API and saves it encrypted.
/// Returns the account's models (one per line). An empty key deletes the saved one.
pub fn set_key(body: &[u8]) -> Result<String, String> {
    let j = Json::parse(&String::from_utf8_lossy(body)).ok_or("Petición no válida")?;
    let p = j.get("provider").and_then(Json::str).unwrap_or("");
    let info = provider(p).ok_or("Proveedor desconocido")?;
    let key = j.get("key").and_then(Json::str).unwrap_or("").trim().to_string();
    if key.is_empty() {
        let _ = fs::remove_file(key_path(p));
        let (prov, models) = load_config();
        if prov == p {
            save_config("rion", &models)?;
        }
        return Ok(String::new());
    }
    if !valid_api_key(&info, &key) {
        return Err(format!("Eso no parece una clave de API de {} (empieza por «{}»).", info.name, info.key_prefix));
    }
    let models = list_models(p, &key)?;
    save_key(p, &key)?;
    // First key for this provider: use it and pick a model the account really has.
    let (_, mut cfg_models) = load_config();
    if !cfg_models.iter().any(|(k, _)| k == p) {
        let pick = models.iter().find(|m| m.as_str() == info.default_model).or_else(|| models.first()).cloned().unwrap_or_else(|| info.default_model.to_string());
        cfg_models.push((p.to_string(), pick));
    }
    save_config(p, &cfg_models)?;
    Ok(models.join("\n"))
}

/// GET /api/ai/models?p=…: the account's models for a provider with a saved key.
pub fn models(p: &str) -> Result<String, String> {
    let key = load_key(p).ok_or("No hay clave guardada para ese proveedor")?;
    Ok(list_models(p, &key)?.join("\n"))
}

/// Same user message RionAI gets: the request plus the current main.orb as context.
fn user_message(body: &[u8]) -> Result<String, String> {
    let j = Json::parse(&String::from_utf8_lossy(body)).ok_or("Petición no válida")?;
    let prompt = j.get("prompt").and_then(Json::str).unwrap_or("").trim().to_string();
    if prompt.is_empty() {
        return Err("Escribe qué quieres crear".into());
    }
    let code = j.get("code").and_then(Json::str).unwrap_or("").trim().to_string();
    Ok(if code.is_empty() {
        prompt
    } else {
        let code: String = code.chars().take(12000).collect();
        format!("Petición del usuario: {}\n\nCódigo actual en main.orb (úsalo como contexto si pide modificarlo):\n```orb\n{}\n```", prompt, code)
    })
}

/// Models that take Anthropic's server-side fallback (a refusal is retried on another model).
fn anthropic_fallback(model: &str) -> bool {
    ["claude-fable-5-2", "claude-fable-5-1", "claude-opus-5-5", "claude-opus-5", "claude-sonnet-5-5"].contains(&model)
}

/// POST /api/ai/ask: asks the provider in use for OrbytScript code.
pub fn ask(body: &[u8]) -> Result<String, String> {
    let p = active_provider();
    if p == "rion" {
        return ask_rion(body);
    }
    let info = provider(&p).ok_or("Proveedor desconocido")?;
    let key = load_key(&p).ok_or_else(|| format!("Falta tu clave de API de {}.", info.name))?;
    let model = model_for(&p);
    let user = user_message(body)?;
    let mut headers = auth_headers(&p, &key);
    let (url, payload) = if p == "anthropic" {
        let mut extra = String::new();
        if anthropic_fallback(&model) {
            headers.push("anthropic-beta: server-side-fallback-2026-07-01".into());
            extra.push_str(",\"fallbacks\":\"default\"");
        }
        (
            format!("{}/messages", info.base),
            format!(
                "{{\"model\":{},\"max_tokens\":16000,\"system\":{},\"messages\":[{{\"role\":\"user\",\"content\":{}}}]{}}}",
                json_escape(&model),
                json_escape(RION_CRAFT_SYSTEM),
                json_escape(&user),
                extra
            ),
        )
    } else {
        (
            format!("{}/chat/completions", info.base),
            format!(
                "{{\"model\":{},\"messages\":[{{\"role\":\"system\",\"content\":{}}},{{\"role\":\"user\",\"content\":{}}}]}}",
                json_escape(&model),
                json_escape(RION_CRAFT_SYSTEM),
                json_escape(&user)
            ),
        )
    };
    let (status, resp) = https_send("POST", &url, Some(payload.as_bytes()), &headers, 300)?;
    if status != 200 {
        return Err(api_error(info.name, status, &resp));
    }
    let j = Json::parse(&resp).ok_or_else(|| format!("{}: respuesta no válida", info.name))?;
    let (text, cut) = if p == "anthropic" {
        let stop = j.get("stop_reason").and_then(Json::str).unwrap_or("");
        if stop == "refusal" {
            return Err(format!("{} ({}) ha rechazado la petición. Prueba a reformularla.", info.name, model));
        }
        let t: Vec<&str> = j
            .get("content")
            .map(|c| c.arr())
            .unwrap_or(&[])
            .iter()
            .filter(|b| b.get("type").and_then(Json::str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Json::str))
            .collect();
        (t.join(""), stop == "max_tokens")
    } else {
        let choice = j.get("choices").and_then(|c| c.at(0));
        let t = choice.and_then(|c| c.get("message")).and_then(|m| m.get("content")).and_then(Json::str).unwrap_or("").to_string();
        (t, choice.and_then(|c| c.get("finish_reason")).and_then(Json::str) == Some("length"))
    };
    if text.trim().is_empty() {
        return Err(format!("{} no devolvió texto.", info.name));
    }
    Ok(if cut { format!("{}\n\n(La respuesta se cortó por largo.)", text.trim()) } else { text.trim().to_string() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_parse() {
        let j = Json::parse(r#"{"a":[1,{"t":"text","text":"hola \"tú\" é😀\n"}],"b":null,"c":true}"#).unwrap();
        assert_eq!(j.get("a").unwrap().at(1).unwrap().get("text").unwrap().str(), Some("hola \"tú\" é😀\n"));
        assert!(Json::parse("{\"a\":}").is_none());
    }

    #[test]
    fn dpapi_roundtrip() {
        let enc = dpapi(b"sk-ant-secreto", true).unwrap();
        assert_ne!(enc, b"sk-ant-secreto");
        assert_eq!(dpapi(&enc, false).unwrap(), b"sk-ant-secreto");
    }
}
