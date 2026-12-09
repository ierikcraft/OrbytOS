//! `Craft Studio`: OrbytOS IDE for building, previewing, drawing/importing PNG icons,
//! and packaging multi-file OrbytScript applications into `.orp` / `.orbytpackage`.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicBool, Ordering};
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::image::resize_rgba_smart as smart_resize;
use orbyt_gfx::png::{decode_png, encode_png_rgba, resize_rgba_nearest};
use orbyt_gfx::shapes::{fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::fs;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::persist;

use crate::apps::dolphin;
use crate::apps::AppAction;
use crate::file_picker::{FilePickerModal, PickerResult};
use crate::orbytscript::OrbytRuntime;
use crate::orp::{self, OrpPackage};
use crate::rion;
use crate::theme::{Theme, ThemeMode};

pub const CRAFT_ORP_PATH: &str = "/Applications/craft.orp";
static CRAFT_INSTALLED: AtomicBool = AtomicBool::new(false);

pub fn is_installed() -> bool {
    CRAFT_INSTALLED.load(Ordering::Acquire)
}

pub fn set_installed(installed: bool) {
    CRAFT_INSTALLED.store(installed, Ordering::Release);
}

/// Packages Craft as `/Users/orbyt/Downloads/craft.orp` and installs `/Applications/craft.orp`,
/// unlocking Craft across Launchpad, Spotlight, and `open craft`.
pub fn install_desktop_app() -> (&'static str, usize, bool) {
    let already = CRAFT_INSTALLED.load(Ordering::Acquire);
    let bytes = orp::build_craft_orp_bytes();
    let _ = fs::mkdir(dolphin::DOWNLOADS_DIR);
    let _ = fs::write_file("/Users/orbyt/Downloads/craft.orp", &bytes);
    let _ = orp::install_orp_bytes(&bytes);
    CRAFT_INSTALLED.store(true, Ordering::Release);
    persist::mark_dirty();
    (CRAFT_ORP_PATH, bytes.len(), already)
}

const STARTER_MAIN: &str = r#"import "helpers.orb"

state count = 0
state archivo = ""
state foto = "assets/icon.png"
state vol_lvl = 75
state pass_ok = false
state cmd_out = ""
state js_out = ""

fn sumar(n) {
    count += n
    log("Contador -> {count}")
}

ui {
    vstack(8) {
        title("Hola OrbytOS!")
        muted("CPU: {SystemKit.cores()} hilos • RAM {SystemKit.heap_used()}/{SystemKit.ram_total()}M")
        card("Camara y Microfono") {
            camera_view(84)
            mic_meter()
            hstack(6) {
                button("Camara", "primary") {
                    if CameraKit.active() { CameraKit.stop() } else { CameraKit.start() }
                }
                button("Micro", "secondary") {
                    if MicroKit.active() { MicroKit.stop() } else { MicroKit.start() }
                }
                button("Foto", "secondary") {
                    foto = CameraKit.capture("/Users/orbyt/Downloads/foto.png")
                }
            }
        }
        card("ControlKit, ConsoleKit y Dolphin") {
            muted("Volumen actual: {SystemKit.volume()}% • Brillo: {SystemKit.brightness()}%")
            hstack(6) {
                button("Vol -", "secondary") { vol_lvl = ControlKit.volume_down(10) }
                button("Vol +", "primary") { vol_lvl = ControlKit.volume_up(10) }
                button("Bloquear", "danger") { ControlKit.lock() }
            }
            hstack(6) {
                button("FileKit", "secondary") { FileKit.pick(archivo) }
                button("PassKit", "secondary") { PassKit.auth(pass_ok, "Verificar identidad") }
                button("Dolphin .orp", "primary") { archivo = DolphinKit.download("pomodoro") }
            }
            hstack(6) {
                button("Consola", "secondary") { cmd_out = ConsoleKit.run("uname") }
                button("ls /", "secondary") { cmd_out = ConsoleKit.run("ls /") }
                button("JavaKit", "primary") {
                    if !JavaKit.has("clicks") { JavaKit.run_file("script.js") }
                    js_out = JavaKit.call("saludar", 1)
                }
            }
            if pass_ok {
                badge("PassKit: Autenticado", "green")
            }
            if len(js_out) > 0 {
                badge("{js_out}", "green")
            }
            if len(ConsoleKit.last_output()) > 0 {
                badge("Consola: {ConsoleKit.last_output()}", "blue")
            }
            if len(archivo) > 0 {
                badge("Archivo: {FileKit.name(archivo)}", "green")
            }
        }
        card("Contador y Assets ({count})") {
            progress(math.clamp(count * 10, 0, 100))
            hstack(6) {
                button("+1", "primary") { sumar(1) }
                button("Reset", "danger") { count = 0 }
            }
            image(foto, 36)
        }
    }
}
"#;

const STARTER_HELPERS: &str = r#"// Funciones auxiliares compartidas
fn label_turbo(on) {
    if on {
        return "TURBO"
    }
    return "Normal"
}
"#;

/// Starter OrbytStyle sheet (like CSS): restyles the whole app.
const STARTER_ORST: &str = r#"/* style.orst — OrbytStyle: el diseño de tu app (como CSS).
   Sin este archivo la app usa el estilo predeterminado de OrbytOS.
   Selectores: widget (button, card, text…), .clase, :hover :focus :on :odd :first,
   descendientes (card button), @dark / @light / @media (max-width: 420). */

$acento: #7c3aed;
$fondo: #0f0a1e;

app {
    background: linear-gradient(160deg, $fondo, #1e1b4b);
    color: #ede9fe;
    accent-color: $acento;
    muted-color: #a78bfa;
    line-color: #ffffff1f;
    surface-color: #ffffff12;
    padding: 20;
    gap: 12;
}

title { font: 32 display; letter-spacing: 1; }
muted { text-transform: uppercase; letter-spacing: 2; }

card {
    radius: 18;
    background: #ffffff0d;
    border: 1 #ffffff1a;
    shadow: 0 10 30 #0006;
    padding: 16;
    title-color: #c4b5fd;
}

button { radius: 999; height: 36; padding: 0 18; }
button.primary { background: linear-gradient(90deg, $acento, #db2777); }
button:hover { shadow: 0 0 16 $acento; }
button.danger { background: transparent; border: 1 #f87171; color: #f87171; }

input, textarea { radius: 12; background: #0008; border-color: #ffffff22; }
input:focus { border: 2 $acento; }

toggle { on-color: $acento; }
progress { height: 8; fill: linear-gradient(90deg, #22d3ee, $acento); }
list_item:odd { background: #ffffff08; }
badge { radius: 6; }

@light {
    app { background: #faf5ff; color: #2e1065; surface-color: #ffffff; line-color: #e9d5ff; }
}
"#;

const STARTER_JS: &str = r#"// Script JavaScript ejecutado con JavaKit
let clicks = 0;

function saludar(n) {
    clicks += n;
    console.log("JavaKit click #" + clicks);
    return "JS #" + clicks + " • " + [2, 4, 6].map(x => x * clicks).join(", ");
}
"#;

const SWATCHES: [([u8; 4], &str); 10] = [
    ([37, 99, 235, 255], "Azul"),
    ([14, 165, 233, 255], "Cian"),
    ([16, 185, 129, 255], "Verde"),
    ([245, 158, 11, 255], "Ambar"),
    ([239, 68, 68, 255], "Rojo"),
    ([168, 85, 247, 255], "Violeta"),
    ([236, 72, 153, 255], "Rosa"),
    ([255, 255, 255, 255], "Blanco"),
    ([17, 24, 39, 255], "Negro"),
    ([0, 0, 0, 0], "Borrar"),
];

const SB_W: i32 = 228;
const PV_W: i32 = 258;
const TB_H: i32 = 38;
const FOOT_H: i32 = 24;

const AI_CHIPS: [(&str, &str); 4] = [
    ("Notas SaveKit", "Crea una app de notas privadas con SaveKit"),
    ("Editor EditKit", "Crea un editor directo de archivos con EditKit"),
    ("Instalar .orp", "Crea un instalador seguro con AppInstallKit"),
    ("Dashboard Kits", "Crea un panel completo con tabs, SaveKit, EditKit y AppInstallKit"),
];

const CRAFT_TEMPLATES: [(&str, &str); 6] = [
    (
        "Suite Kits (Save + Edit + Install)",
        r#"// Suite completa: SaveKit (sin permiso salvo .orp), EditKit (1 permiso) y AppInstallKit
state tab = "Save"
state nota = SaveKit.get("nota", "Dato privado sin permisos")
state archivo = "/Users/orbyt/Documents/craft_edit.txt"
state contenido = "Editado directamente con EditKit."
state origen = "pomodoro"
state estado = "Listo"

ui {
    vstack {
        title("Suite OrbytKits")
        tabs(tab, "Save", "Edit", "Instalar")
        if tab == "Save" {
            badge("SaveKit: sin permiso (salvo .orp)", "green")
            input(nota, "Texto guardado en appdata")
            hstack(6) {
                button("Guardar", "primary") {
                    SaveKit.set("nota", nota)
                    estado = "Guardado en SaveKit"
                    toast("SaveKit guardado")
                }
                button("Probar .orp", "danger") {
                    SaveKit.save("test_pkg.orp", "bloqueado sin permiso")
                }
            }
            button("Test ConsoleKit block", "") {
                estado = ConsoleKit.run("kit - list")
            }
        } else if tab == "Edit" {
            if EditKit.allowed() {
                badge("EditKit: permiso concedido", "green")
            } else {
                badge("EditKit: pedirá permiso 1 vez", "amber")
            }
            input(archivo, "/Users/orbyt/Documents/archivo.txt")
            textarea(contenido, "Contenido...", 68)
            hstack(6) {
                button("Guardar EditKit", "primary") {
                    EditKit.write(archivo, contenido)
                    estado = EditKit.last_path()
                    toast("EditKit listo")
                }
                button("Leer", "") {
                    contenido = EditKit.read(archivo)
                }
            }
        } else {
            muted("AppInstallKit pide confirmación al usuario")
            input(origen, "pomodoro, ruta .orp o URL")
            hstack(6) {
                button("Instalar", "primary") {
                    AppInstallKit.install(origen)
                }
                button("Paleta", "") {
                    AppInstallKit.install("palette")
                }
            }
            stat("Estado", AppInstallKit.last_status())
        }
        muted(estado)
    }
}
"#,
    ),
    (
        "Notas Privadas (SaveKit)",
        r#"// Notas privadas en /Users/orbyt/.appdata/ sin pedir permisos
state titulo = "apunte.txt"
state texto = "Mis ideas rápidas..."
state lista = SaveKit.list()

ui {
    vstack {
        title("Notas SaveKit")
        hstack(6) {
            input(titulo, "Nombre del archivo")
            button("Guardar", "primary") {
                SaveKit.save(titulo, texto)
                lista = SaveKit.list()
                toast("Guardado en SaveKit")
            }
        }
        textarea(texto, "Escribe aquí...", 96)
        card("Guardados") {
            for f in lista {
                list_item(f, "Abrir nota") {
                    titulo = f
                    texto = SaveKit.load(f)
                }
            }
        }
    }
}
"#,
    ),
    (
        "Editor Directo (EditKit)",
        r#"// EditKit crea y modifica archivos sin FileKit (1 permiso persistente)
state ruta = "/Users/orbyt/Documents/nota_directa.txt"
state texto = "Creado sin abrir selector de archivos."

ui {
    vstack {
        title("Editor EditKit")
        input(ruta, "/Users/orbyt/Documents/archivo.txt")
        textarea(texto, "Contenido...", 100)
        hstack(6) {
            button("Crear / Guardar", "primary") {
                EditKit.write(ruta, texto)
                toast("Guardado con EditKit")
            }
            button("Leer", "") {
                texto = EditKit.read(ruta)
            }
        }
        muted(EditKit.last_error())
    }
}
"#,
    ),
    (
        "Instalador Seguro (AppInstallKit)",
        r#"// Instala paquetes .orp mostrando '¿Quiere instalar esta app?'
state pkg_src = "pomodoro"

ui {
    vstack {
        title("Centro AppInstallKit")
        muted("Acepta ID oficial, ruta local o URL .orp")
        input(pkg_src, "pomodoro, palette, counter, URL...")
        button("Solicitar instalación", "primary") {
            AppInstallKit.install(pkg_src)
        }
        grid(2, 6) {
            button("Pomodoro", "") { AppInstallKit.install("pomodoro") }
            button("Contador", "") { AppInstallKit.install("counter") }
        }
        stat("Estado", AppInstallKit.last_status())
    }
}
"#,
    ),
    (
        "Panel RionAI + JavaKit",
        r#"// Asistente RionKit + expresiones JS con JavaKit
state pregunta = "Resume qué es OrbytOS en una línea"
state respuesta = "Pulsa Preguntar a RionAI"
state expr = "Math.pow(2, 10)"
state js_res = JavaKit.eval(expr)

ui {
    vstack {
        title("RionAI + JavaKit")
        input(pregunta, "Pregunta para RionAI...")
        button("Preguntar a RionAI", "primary") {
            respuesta = RionKit.ask(pregunta)
        }
        card("Respuesta") {
            text(respuesta)
        }
        input(expr, "Expresión JS")
        hstack(6) {
            button("Eval JS", "") { js_res = JavaKit.eval(expr) }
            stat("Resultado", js_res)
        }
    }
}
"#,
    ),
    (
        "AudioxKit + AppInfoKit",
        r#"// Reproductor AudioxKit + Estado en vivo AppInfoKit
state ruta = "/Users/orbyt/Music/Orbyt_Chime.wav"

ui {
    vstack {
        title("AudioxKit + AppInfoKit")
        card("Estado de ventana (AppInfoKit)") {
            hstack(8) {
                stat("Estado", AppInfoKit.state())
                stat("Abierta", str(AppInfoKit.open()))
                stat("Usuario en app", str(AppInfoKit.focused()))
            }
            hstack(8) {
                stat("Minimizada", str(AppInfoKit.minimized()))
                stat("Veces min.", str(AppInfoKit.minimized_count()))
                stat("Focos", str(AppInfoKit.focus_count()))
            }
        }
        card("Reproductor (AudioxKit)") {
            hstack(8) {
                stat("Pista", AudioxKit.track())
                stat("Sonando", str(AudioxKit.playing()))
            }
            input(ruta, "Ruta .mp3 o .wav")
            hstack(8) {
                button("Reproducir", "primary") {
                    AudioxKit.play(ruta)
                }
                button("Pausa / Seguir", "") {
                    AudioxKit.toggle()
                }
                button("Abrir Audiox", "") {
                    AudioxKit.open(ruta)
                }
                button("Tono", "") {
                    AudioxKit.tone(523, 180)
                }
            }
            if AudioxKit.last_error() != "" {
                muted("Error: " + AudioxKit.last_error())
            }
        }
    }
}
"#,
    ),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidebarTab {
    Files,
    AppMeta,
    Icon,
    Ai,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FocusArea {
    Editor,
    Preview,
    Meta(usize),
    Rename,
    AiPrompt,
}

pub struct CraftApp {
    /// Ctrl+A selection of the focused editor / field (copy and cut need a selection).
    sel_all: bool,
    project_name: String,
    app_id: String,
    app_name: String,
    app_version: String,
    app_author: String,
    app_category: String,
    app_desc: String,
    files: BTreeMap<String, Vec<u8>>,
    active_file: String,
    lines: Vec<String>,
    cursor_line: usize,
    cursor_col: usize,
    scroll_line: usize,
    sidebar_tab: SidebarTab,
    focus: FocusArea,
    icon_pixels: Vec<u8>, // 16x16x4 RGBA
    /// Smooth 48x48 preview of an imported (high-resolution) icon; None = show the pixel art.
    icon_prev48: Option<Vec<u8>>,
    selected_swatch: usize,
    renaming: bool,
    rename_input: String,
    rename_select_all: bool,
    png_picker: Option<(bool, FilePickerModal)>,
    last_rect: Cell<Rect>,
    runtime: RefCell<OrbytRuntime>,
    status_msg: String,
    counter: u32,
    ai_input: String,
    ai_reply: String,
    ai_generated_code: Option<String>,
    ai_pending: Option<String>,
    ai_session_id: u64,
    template_idx: usize,
    /// Prompt handed over to RionAI (Craft has no AI of its own: RionAI builds the app).
    rion_request: Option<String>,
}

impl CraftApp {
    pub fn new() -> Self {
        let mut app = Self {
            project_name: String::from("MiApp"),
            app_id: String::from("mi_app"),
            app_name: String::from("Mi App"),
            app_version: String::from("1.0.0"),
            app_author: String::from("Developer"),
            app_category: String::from("Utilidades"),
            app_desc: String::from("App creada con Craft en OrbytOS"),
            files: BTreeMap::new(),
            active_file: String::from("main.orb"),
            lines: vec![String::new()],
            cursor_line: 0,
            cursor_col: 0,
            scroll_line: 0,
            sidebar_tab: SidebarTab::Files,
            focus: FocusArea::Editor,
            icon_pixels: Self::default_icon_rgba(),
            icon_prev48: None,
            selected_swatch: 7,
            renaming: false,
            rename_input: String::new(),
            rename_select_all: false,
            sel_all: false,
            png_picker: None,
            last_rect: Cell::new(Rect::new(0, 0, 0, 0)),
            runtime: RefCell::new(OrbytRuntime::empty()),
            status_msg: String::from("Listo — edita codigo y prueba a la derecha en vivo"),
            counter: 1,
            ai_input: String::from("Crea una app de notas con SaveKit"),
            ai_reply: String::from("Describe tu app y RionAI la creará aquí en Craft."),
            ai_generated_code: None,
            ai_pending: None,
            ai_session_id: orbyt_kernel::timer::uptime_ms().max(1),
            template_idx: 0,
            rion_request: None,
        };
        app.init_or_load_project();
        app
    }

    pub fn is_busy(&self) -> bool {
        self.ai_pending.is_some()
    }

    pub fn set_window_info(&self, info: crate::orbytscript::AppWindowInfo) {
        self.runtime.borrow().set_window_info(info);
    }

    pub fn tick(&mut self) -> bool {
        if let Some(prompt) = self.ai_pending.take() {
            let current = self.lines.join("\n");
            let (reply, code_opt) = rion::ask_craft(self.ai_session_id, &prompt, &current);
            self.ai_reply = reply;
            if let Some(code) = code_opt {
                self.ai_generated_code = Some(code);
                self.status_msg = String::from("RionAI Craft: código listo (pulsa Aplicar código)");
            } else {
                self.status_msg = String::from("RionAI Craft: respuesta recibida");
            }
            return true;
        }
        false
    }

    fn toolbar_rects(rect: Rect) -> (Rect, Rect, Rect, Rect, Rect) {
        let b_inst = Rect::new(rect.right() - 92, rect.y + 6, 82, 26);
        let b_pack = Rect::new(b_inst.x - 122, rect.y + 6, 114, 26);
        let b_run = Rect::new(b_pack.x - 86, rect.y + 6, 78, 26);
        let b_tpl = Rect::new(b_run.x - 96, rect.y + 6, 88, 26);
        let b_new = Rect::new(b_tpl.x - 98, rect.y + 6, 90, 26);
        (b_new, b_tpl, b_run, b_pack, b_inst)
    }

    fn sidebar_tab_rects(rect: Rect) -> [(SidebarTab, &'static str, Rect); 4] {
        let body_y = rect.y + TB_H + 1;
        let x0 = rect.x + 6;
        let y0 = body_y + 8;
        [
            (SidebarTab::Files, "Archivos", Rect::new(x0, y0, 64, 24)),
            (SidebarTab::AppMeta, "App", Rect::new(x0 + 68, y0, 44, 24)),
            (SidebarTab::Icon, "Icono", Rect::new(x0 + 116, y0, 52, 24)),
            (SidebarTab::Ai, "IA", Rect::new(x0 + 172, y0, 48, 24)),
        ]
    }

    fn ai_panel_rects(rect: Rect, body_y: i32, body_h: i32) -> ([Rect; 4], Rect, Rect, Rect, Rect) {
        let sb_content_y = body_y + 40;
        let cw = (SB_W - 22) / 2;
        let cy0 = sb_content_y + 24;
        let chips = [
            Rect::new(rect.x + 8, cy0, cw, 22),
            Rect::new(rect.x + 14 + cw, cy0, cw, 22),
            Rect::new(rect.x + 8, cy0 + 26, cw, 22),
            Rect::new(rect.x + 14 + cw, cy0 + 26, cw, 22),
        ];
        let prompt_r = Rect::new(rect.x + 8, cy0 + 56, SB_W - 16, 66);
        let btn_y = prompt_r.bottom() + 8;
        let bw = (SB_W - 22) / 2;
        let gen_r = Rect::new(rect.x + 8, btn_y, bw, 26);
        let apply_r = Rect::new(gen_r.right() + 6, btn_y, bw, 26);
        let reply_y = btn_y + 34;
        let reply_h = ((body_y + body_h) - reply_y - 8).max(40);
        let reply_r = Rect::new(rect.x + 8, reply_y, SB_W - 16, reply_h);
        (chips, prompt_r, gen_r, apply_r, reply_r)
    }

    /// Craft does not generate code itself: the request goes to RionAI, which then
    /// creates the project here (see `create_project_from_rion`).
    fn start_ai_generate(&mut self) {
        let q = self.ai_input.trim();
        if q.is_empty() {
            self.ai_reply = String::from("Escribe primero qué app quieres crear.");
            return;
        }
        self.rion_request = Some(format!("Crea una app en Craft llamada {}: {}", self.app_name, q));
        self.ai_reply = String::from("Se lo he pasado a RionAI: mira su panel arriba a la derecha. Cuando termine, la app aparecerá aquí.");
        self.status_msg = String::from("RionAI está creando la app...");
    }

    pub fn take_rion_request(&mut self) -> Option<String> {
        self.rion_request.take()
    }

    /// Called by RionAI: makes (or opens) project `name` and fills main.orb with `code`.
    pub fn create_project_from_rion(&mut self, name: &str, desc: &str, code: Option<&str>) {
        self.flush_active_file();
        let clean: String = name
            .trim()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else if c == ' ' { '_' } else { '_' })
            .collect::<String>()
            .trim_matches('_')
            .into();
        let clean = if clean.is_empty() { String::from("MiApp") } else { clean };
        self.project_name = clean.clone();
        self.app_name = String::from(name.trim());
        self.app_id = clean.to_ascii_lowercase();
        if !desc.trim().is_empty() {
            self.app_desc = desc.trim().chars().take(120).collect();
        }
        self.init_or_load_project();
        if let Some(c) = code {
            self.replace_main_code(c);
            self.reload_runtime();
            self.ai_generated_code = Some(String::from(c));
            self.status_msg = format!("RionAI creó \"{}\": ya funciona en la vista previa", self.app_name);
            self.ai_reply = String::from("App creada por RionAI. Puedes editarla o empaquetarla como .orp.");
        } else {
            self.status_msg = format!("Proyecto \"{}\" listo", self.app_name);
        }
        self.sidebar_tab = SidebarTab::Files;
        self.focus = FocusArea::Editor;
    }

    fn apply_ai_code(&mut self) {
        if let Some(code) = self.ai_generated_code.clone() {
            self.replace_main_code(&code);
            self.status_msg = String::from("Código de RionAI aplicado a main.orb y previsualizado");
        }
    }

    fn apply_next_template(&mut self) {
        let idx = self.template_idx % CRAFT_TEMPLATES.len();
        self.template_idx = (idx + 1) % CRAFT_TEMPLATES.len();
        let (title, code) = CRAFT_TEMPLATES[idx];
        self.replace_main_code(code);
        self.status_msg = format!("Plantilla {}/{}: {}", idx + 1, CRAFT_TEMPLATES.len(), title);
    }

    fn replace_main_code(&mut self, code: &str) {
        // RionAI may send an OrbytStyle sheet along with the code: save it as style.orst.
        let code = if let Some(i) = code.find(crate::rion::ORST_MARKER) {
            let style = code[i + crate::rion::ORST_MARKER.len()..].trim_end().trim_end_matches("*/").trim();
            if !style.is_empty() {
                let mut sheet = String::from("/* style.orst — diseño creado por RionAI (OrbytStyle) */\n\n");
                sheet.push_str(style);
                sheet.push('\n');
                let _ = fs::write_file(&format!("{}/style.orst", self.project_dir()), sheet.as_bytes());
                self.files.insert(String::from("style.orst"), sheet.into_bytes());
            }
            code[..i].trim_end()
        } else {
            code
        };
        let mut ls: Vec<String> = code
            .split('\n')
            .map(|s| String::from(s.trim_end_matches('\r')))
            .collect();
        if ls.is_empty() {
            ls.push(String::new());
        }
        self.active_file = String::from("main.orb");
        self.lines = ls;
        self.cursor_line = 0;
        self.cursor_col = 0;
        self.scroll_line = 0;
        self.flush_active_file();
    }

    fn default_icon_rgba() -> Vec<u8> {
        let mut rgba = vec![0u8; 16 * 16 * 4];
        for y in 0..16usize {
            for x in 0..16usize {
                let off = (y * 16 + x) * 4;
                let corner = (x == 0 && (y == 0 || y == 15)) || (x == 15 && (y == 0 || y == 15));
                if corner {
                    continue;
                }
                let star = (x == 8 && (4..=11).contains(&y))
                    || (y == 8 && (4..=11).contains(&x))
                    || ((x == 6 || x == 10) && (y == 6 || y == 10));
                if star {
                    rgba[off..off + 4].copy_from_slice(&[255, 255, 255, 255]);
                } else {
                    let r = ((37 * (15 - y) + 14 * y) / 15) as u8;
                    let g = ((99 * (15 - y) + 165 * y) / 15) as u8;
                    let b = ((235 * (15 - y) + 233 * y) / 15) as u8;
                    rgba[off..off + 4].copy_from_slice(&[r, g, b, 255]);
                }
            }
        }
        rgba
    }

    fn project_dir(&self) -> String {
        format!("/Users/orbyt/Projects/{}", self.project_name)
    }

    fn init_or_load_project(&mut self) {
        let dir = self.project_dir();
        let main_p = format!("{}/main.orb", dir);
        if !fs::exists(&main_p) {
            let _ = fs::mkdir(&format!("{}/assets", dir));
            let _ = fs::write_file(&main_p, STARTER_MAIN.as_bytes());
            let _ = fs::write_file(&format!("{}/helpers.orb", dir), STARTER_HELPERS.as_bytes());
            let _ = fs::write_file(&format!("{}/script.js", dir), STARTER_JS.as_bytes());
            let icon_png = encode_png_rgba(16, 16, &self.icon_pixels);
            let _ = fs::write_file(&format!("{}/assets/icon.png", dir), &icon_png);
        }

        self.files.clear();
        self.load_dir_recursive(&dir, "");
        if !self.files.contains_key("main.orb") {
            self.files.insert(String::from("main.orb"), STARTER_MAIN.as_bytes().to_vec());
        }
        if let Some(icon_b) = self.files.get("assets/icon.png") {
            if let Ok(dec) = decode_png(icon_b) {
                self.icon_pixels = smart_resize(&dec.rgba, dec.width, dec.height, 16, 16);
                self.icon_prev48 = if dec.width > 16 || dec.height > 16 {
                    Some(smart_resize(&dec.rgba, dec.width, dec.height, 48, 48))
                } else {
                    None
                };
            }
        }
        self.open_editor_file("main.orb");
        self.reload_runtime();
    }

    fn load_dir_recursive(&mut self, abs_dir: &str, rel_prefix: &str) {
        let entries = fs::list_dir(abs_dir).unwrap_or_default();
        for e in entries {
            if e.name.starts_with('.') {
                continue;
            }
            let rel = if rel_prefix.is_empty() {
                e.name.clone()
            } else {
                format!("{}/{}", rel_prefix, e.name)
            };
            let full = format!("{}/{}", abs_dir, e.name);
            if e.is_dir {
                self.load_dir_recursive(&full, &rel);
            } else if let Ok(data) = fs::read_file(&full) {
                if !orp::is_orp_filename(&e.name) {
                    self.files.insert(rel, data);
                }
            }
        }
    }

    fn open_editor_file(&mut self, rel: &str) {
        if rel.to_ascii_lowercase().ends_with(".png") {
            self.active_file = String::from(rel);
            self.status_msg = format!("Asset PNG: {} ({} B)", rel, self.files.get(rel).map(|v| v.len()).unwrap_or(0));
            return;
        }
        if let Some(bytes) = self.files.get(rel) {
            let txt = core::str::from_utf8(bytes).unwrap_or("");
            let mut ls: Vec<String> = txt.split('\n').map(|s| String::from(s.trim_end_matches('\r'))).collect();
            if ls.is_empty() {
                ls.push(String::new());
            }
            self.active_file = String::from(rel);
            self.lines = ls;
            self.cursor_line = 0;
            self.cursor_col = 0;
            self.scroll_line = 0;
        }
    }

    fn flush_active_file(&mut self) {
        if self.active_file.to_ascii_lowercase().ends_with(".png") {
            return;
        }
        let text = self.lines.join("\n");
        let bytes = text.as_bytes().to_vec();
        self.files.insert(self.active_file.clone(), bytes.clone());
        let full = format!("{}/{}", self.project_dir(), self.active_file);
        let _ = fs::write_file(&full, &bytes);
        self.reload_runtime();
    }

    fn save_icon_png(&mut self) {
        self.icon_prev48 = None; // painted by hand → pixel art again
        let png = encode_png_rgba(16, 16, &self.icon_pixels);
        let full = format!("{}/assets/icon.png", self.project_dir());
        let _ = fs::write_file(&full, &png);
        self.files.insert(String::from("assets/icon.png"), png);
        self.reload_runtime();
    }

    fn reload_runtime(&mut self) {
        let mut rt = self.runtime.borrow_mut();
        rt.set_app_id(&self.app_id, &self.app_name);
        rt.load_files(&self.files, "main.orb");
    }

    fn start_rename(&mut self) {
        if self.active_file == "main.orb" {
            self.status_msg = String::from("main.orb es la entrada principal (no renombrable)");
            return;
        }
        self.png_picker = None;
        self.renaming = true;
        self.rename_input = self.active_file.rsplit('/').next().unwrap_or(&self.active_file).to_string();
        self.rename_select_all = true;
        self.focus = FocusArea::Rename;
    }

    fn commit_rename(&mut self) {
        let clean = self.rename_input.trim().trim_matches('/');
        if clean.is_empty() || clean.contains("..") || clean.starts_with('.') {
            self.status_msg = String::from("Nombre de archivo invalido");
            return;
        }
        if clean.eq_ignore_ascii_case("main.orb") && self.active_file != "main.orb" {
            self.status_msg = String::from("No se puede sobrescribir main.orb");
            return;
        }
        let final_rel = if !clean.contains('/') && self.active_file.contains('/') {
            let dir_part = self.active_file.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
            format!("{}/{}", dir_part, clean)
        } else {
            String::from(clean)
        };
        if final_rel == self.active_file {
            self.renaming = false;
            self.focus = FocusArea::Editor;
            return;
        }
        if self.files.contains_key(&final_rel) {
            self.status_msg = format!("Ya existe {}", final_rel);
            return;
        }
        let old_full = format!("{}/{}", self.project_dir(), self.active_file);
        let new_full = format!("{}/{}", self.project_dir(), final_rel);
        if let Some((parent, _)) = new_full.rsplit_once('/') {
            let _ = fs::mkdir(parent);
        }
        if let Err(e) = fs::rename(&old_full, &new_full) {
            self.status_msg = format!("Error al renombrar: {}", e);
            return;
        }
        if let Some(bytes) = self.files.remove(&self.active_file) {
            self.files.insert(final_rel.clone(), bytes);
        }
        self.active_file = final_rel.clone();
        self.renaming = false;
        self.focus = FocusArea::Editor;
        self.reload_runtime();
        persist::mark_dirty();
        self.status_msg = format!("Renombrado a {}", final_rel);
    }

    fn import_fs_png(&mut self, src_path: &str, as_app_icon: bool) {
        let Ok(bytes) = fs::read_file(src_path) else {
            self.status_msg = format!("No se pudo leer {}", src_path);
            return;
        };
        let Ok(dec) = decode_png(&bytes) else {
            self.status_msg = format!("PNG invalido: {}", src_path);
            return;
        };
        let _ = fs::mkdir(&format!("{}/assets", self.project_dir()));
        if as_app_icon {
            // The PNG is kept at full resolution; the 16x16 grid is only an editable preview.
            self.icon_pixels = smart_resize(&dec.rgba, dec.width, dec.height, 16, 16);
            self.icon_prev48 = if dec.width > 16 || dec.height > 16 {
                Some(smart_resize(&dec.rgba, dec.width, dec.height, 48, 48))
            } else {
                None
            };
            let _ = fs::write_file(&format!("{}/assets/icon.png", self.project_dir()), &bytes);
            self.files.insert(String::from("assets/icon.png"), bytes);
            self.status_msg = format!("Icono importado desde {}", src_path);
        } else {
            let leaf = src_path.rsplit('/').next().unwrap_or("imagen.png");
            let rel = format!("assets/{}", leaf);
            let _ = fs::write_file(&format!("{}/{}", self.project_dir(), rel), &bytes);
            self.files.insert(rel.clone(), bytes);
            self.active_file = rel.clone();
            self.status_msg = format!("PNG importado en {}", rel);
        }
        self.reload_runtime();
        persist::mark_dirty();
    }

    fn build_package(&self) -> OrpPackage {
        let mut pkg = OrpPackage::new(&self.app_id, &self.app_name);
        pkg.version = self.app_version.clone();
        pkg.author = self.app_author.clone();
        pkg.category = self.app_category.clone();
        pkg.description = self.app_desc.clone();
        pkg.entry = String::from("main.orb");
        pkg.icon_png = String::from("assets/icon.png");
        pkg.files = self.files.clone();
        pkg
    }

    fn package_orp(&mut self, also_install: bool) {
        self.flush_active_file();
        let pkg = self.build_package();
        let bytes = orp::encode_orp(&pkg);
        let proj_orp = format!("{}/{}.orp", self.project_dir(), pkg.id);
        let dl_orp = format!("{}/{}.orp", dolphin::DOWNLOADS_DIR, pkg.id);
        let _ = fs::write_file(&proj_orp, &bytes);
        let _ = fs::mkdir(dolphin::DOWNLOADS_DIR);
        let _ = fs::write_file(&dl_orp, &bytes);

        if also_install {
            match orp::install_orp_bytes(&bytes) {
                Ok((inst, _, _)) => {
                    persist::mark_dirty();
                    self.status_msg = format!("Instalado {} ({} B) -> Launchpad!", inst, bytes.len());
                }
                Err(e) => {
                    self.status_msg = format!("Error instalando .orp: {}", e);
                }
            }
        } else {
            persist::mark_dirty();
            self.status_msg = format!("Empaquetado {} ({} B)", dl_orp, bytes.len());
        }
    }

    fn run_live_window(&mut self) -> AppAction {
        self.flush_active_file();
        let pkg = self.build_package();
        let bytes = orp::encode_orp(&pkg);
        let preview_path = format!("{}/.preview.orp", self.project_dir());
        let _ = fs::write_file(&preview_path, &bytes);
        AppAction::PreviewOrpFile(preview_path)
    }

    fn render_syntax_line(canvas: &mut Canvas, x: i32, y: i32, max_x: i32, line: &str, theme: &Theme) {
        if let Some(c_pos) = line.find("//") {
            Self::render_code_tokens(canvas, x, y, max_x, &line[..c_pos], theme);
            let before_w = measure_text(&line[..c_pos], FontStyle::Mono14).0;
            if x + before_w < max_x {
                draw_text_clipped(
                    canvas,
                    x + before_w,
                    y,
                    max_x - (x + before_w),
                    &line[c_pos..],
                    FontStyle::Mono14,
                    theme.text_muted,
                );
            }
        } else {
            Self::render_code_tokens(canvas, x, y, max_x, line, theme);
        }
    }

    fn render_code_tokens(canvas: &mut Canvas, mut cx: i32, y: i32, max_x: i32, s: &str, theme: &Theme) {
        let b = s.as_bytes();
        let mut i = 0usize;
        while i < b.len() && cx < max_x {
            if b[i] == b'"' {
                let start = i;
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' && i + 1 < b.len() {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                if i < b.len() {
                    i += 1;
                }
                let seg = &s[start..i];
                draw_text_clipped(canvas, cx, y, max_x - cx, seg, FontStyle::Mono14, Color::rgb(74, 222, 128));
                cx += measure_text(seg, FontStyle::Mono14).0;
                continue;
            }
            let ch = s[i..].chars().next().unwrap_or(' ');
            if ch.is_alphabetic() || ch == '_' {
                let start = i;
                while i < b.len() {
                    let c = s[i..].chars().next().unwrap_or('\0');
                    if c.is_alphanumeric() || c == '_' {
                        i += c.len_utf8();
                    } else {
                        break;
                    }
                }
                let word = &s[start..i];
                let col = match word {
                    "state" | "fn" | "ui" | "import" | "let" | "const" | "var" | "function" | "if" | "else"
                    | "while" | "for" | "in" | "of" | "return" | "break" | "continue" | "try" | "catch" | "throw"
                    | "true" | "false" | "null" | "undefined" | "typeof" => Color::rgb(192, 132, 252),
                    "vstack" | "hstack" | "grid" | "card" | "scroll" | "title" | "text" | "muted" | "badge"
                    | "stat" | "color_box" | "tabs" | "textarea" | "list_item"
                    | "divider" | "spacer" | "button" | "input" | "toggle" | "progress" | "image"
                    | "slider" | "camera_view" | "mic_meter" => {
                        Color::rgb(56, 189, 248)
                    }
                    "math" | "sys" | "fs" | "str" | "list" | "console" | "Math" | "document" | "JSON" | "Array" | "Object"
                    | "FileKit" | "SystemKit" | "ControlKit" | "CameraKit" | "MicroKit" | "DolphinKit"
                    | "PassKit" | "AccountKit" | "ConsoleKit" | "JavaKit" | "EditKit" | "SaveKit" | "AppInstallKit"
                    | "AudioxKit" | "AppInfoKit"
                    | "ClipboardKit" | "NetKit" | "RionKit"
                    | "len" | "int" | "push" | "pop" | "remove" | "slice" | "clear" | "map" | "filter" | "reduce" | "forEach" | "join" | "alert"
                    | "contains" | "upper" | "lower" | "trim" | "log" | "toast" => Color::rgb(250, 204, 21),
                    _ => theme.text_primary,
                };
                draw_text_clipped(canvas, cx, y, max_x - cx, word, FontStyle::Mono14, col);
                cx += measure_text(word, FontStyle::Mono14).0;
            } else if ch.is_ascii_digit() {
                let start = i;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                let seg = &s[start..i];
                draw_text_clipped(canvas, cx, y, max_x - cx, seg, FontStyle::Mono14, Color::rgb(251, 146, 60));
                cx += measure_text(seg, FontStyle::Mono14).0;
            } else {
                let end = i + ch.len_utf8();
                let seg = &s[i..end];
                draw_text_clipped(canvas, cx, y, max_x - cx, seg, FontStyle::Mono14, theme.text_secondary);
                cx += measure_text(seg, FontStyle::Mono14).0;
                i = end;
            }
        }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, blink_on: bool) {
        self.last_rect.set(rect);
        let tb_h = TB_H;
        let sb_w = SB_W;
        let pv_w = PV_W;
        let foot_h = FOOT_H;

        canvas.fill_rect(rect.x, rect.y, rect.w, tb_h, theme.surface_elevated);
        canvas.fill_rect(rect.x, rect.y + tb_h, rect.w, 1, theme.divider);

        // Top toolbar
        let (b_new, b_tpl, b_run, b_pack, b_inst) = Self::toolbar_rects(rect);
        let hdr = format!("Craft Studio  •  {}", self.app_name);
        let hdr_w = (b_new.x - (rect.x + 14) - 8).max(60);
        draw_text_clipped(canvas, rect.x + 14, rect.y + 10, hdr_w, &hdr, FontStyle::Ui14Bold, theme.text_primary);

        fill_rounded_rect(canvas, b_new.x, b_new.y, b_new.w, b_new.h, 6, theme.window_bg);
        stroke_rounded_rect(canvas, b_new.x, b_new.y, b_new.w, b_new.h, 6, theme.divider);
        draw_text(canvas, b_new.x + 9, b_new.y + 6, "+ Proyecto", FontStyle::Ui12, theme.text_primary);

        fill_rounded_rect(canvas, b_tpl.x, b_tpl.y, b_tpl.w, b_tpl.h, 6, theme.window_bg);
        stroke_rounded_rect(canvas, b_tpl.x, b_tpl.y, b_tpl.w, b_tpl.h, 6, theme.divider);
        draw_text(canvas, b_tpl.x + 11, b_tpl.y + 6, "Plantillas", FontStyle::Ui12, theme.text_primary);

        fill_rounded_rect(canvas, b_run.x, b_run.y, b_run.w, b_run.h, 6, Color::rgb(22, 163, 74));
        draw_text(canvas, b_run.x + 12, b_run.y + 6, "> Probar", FontStyle::Ui12, Color::WHITE);

        fill_rounded_rect(canvas, b_pack.x, b_pack.y, b_pack.w, b_pack.h, 6, theme.window_bg);
        stroke_rounded_rect(canvas, b_pack.x, b_pack.y, b_pack.w, b_pack.h, 6, theme.accent);
        draw_text(canvas, b_pack.x + 8, b_pack.y + 6, "Empaquetar .orp", FontStyle::Ui12, theme.accent);

        fill_rounded_rect(canvas, b_inst.x, b_inst.y, b_inst.w, b_inst.h, 6, theme.accent);
        draw_text(canvas, b_inst.x + 16, b_inst.y + 6, "Instalar", FontStyle::Ui12, Color::WHITE);

        // Main regions
        let body_y = rect.y + tb_h + 1;
        let body_h = (rect.h - tb_h - 1 - foot_h).max(100);
        let ed_x = rect.x + sb_w + 1;
        let ed_w = (rect.w - sb_w - 1 - pv_w - 1).max(160);
        let pv_x = ed_x + ed_w + 1;

        canvas.fill_rect(rect.x, body_y, sb_w, body_h, theme.sidebar_bg);
        canvas.fill_rect(rect.x + sb_w, body_y, 1, body_h, theme.divider);
        canvas.fill_rect(ed_x, body_y, ed_w, body_h, if theme.mode == ThemeMode::Dark { Color::rgb(17, 20, 28) } else { theme.window_bg });
        canvas.fill_rect(ed_x + ed_w, body_y, 1, body_h, theme.divider);
        canvas.fill_rect(pv_x, body_y, pv_w, body_h, theme.window_bg);

        // Sidebar tabs
        for (t, lbl, tr) in Self::sidebar_tab_rects(rect) {
            let active = self.sidebar_tab == t;
            fill_rounded_rect(canvas, tr.x, tr.y, tr.w, tr.h, 5, if active { theme.accent } else { theme.surface_elevated });
            let lw = measure_text(lbl, FontStyle::Ui12).0;
            draw_text(canvas, tr.x + ((tr.w - lw) / 2).max(2), tr.y + 5, lbl, FontStyle::Ui12, if active { Color::WHITE } else { theme.text_primary });
        }

        let sb_content_y = body_y + 40;
        match self.sidebar_tab {
            SidebarTab::Files => {
                // Action buttons row 1: + .orb | + .js | + .png
                let b_orb = Rect::new(rect.x + 8, sb_content_y, 50, 22);
                let b_js = Rect::new(rect.x + 61, sb_content_y, 50, 22);
                let b_orst = Rect::new(rect.x + 114, sb_content_y, 53, 22);
                let b_png = Rect::new(rect.x + 170, sb_content_y, 50, 22);
                for (r, l, c) in [
                    (b_orb, "+ .orb", theme.accent),
                    (b_js, "+ .js", Color::rgb(250, 204, 21)),
                    (b_orst, "+ .orst", Color::rgb(236, 72, 153)),
                    (b_png, "+ .png", theme.text_primary),
                ] {
                    fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 5, theme.surface_elevated);
                    let lw = measure_text(l, FontStyle::Ui12).0;
                    draw_text(canvas, r.x + ((r.w - lw) / 2).max(2), r.y + 4, l, FontStyle::Ui12, c);
                }

                // Action buttons row 2: Renombrar | PNG FS | Borrar
                let r2_y = sb_content_y + 26;
                let b_ren = Rect::new(rect.x + 8, r2_y, 82, 22);
                let b_fs_png = Rect::new(rect.x + 94, r2_y, 68, 22);
                let b_del = Rect::new(rect.x + 166, r2_y, 54, 22);
                fill_rounded_rect(
                    canvas,
                    b_ren.x,
                    b_ren.y,
                    b_ren.w,
                    b_ren.h,
                    5,
                    if self.renaming { theme.accent } else { theme.surface_elevated },
                );
                draw_text(
                    canvas,
                    b_ren.x + 9,
                    b_ren.y + 4,
                    "Renombrar",
                    FontStyle::Ui12,
                    if self.renaming { Color::WHITE } else { theme.text_primary },
                );
                let fs_png_open = self.png_picker.as_ref().is_some_and(|(as_icon, _)| !*as_icon);
                fill_rounded_rect(
                    canvas,
                    b_fs_png.x,
                    b_fs_png.y,
                    b_fs_png.w,
                    b_fs_png.h,
                    5,
                    if fs_png_open { theme.accent } else { theme.surface_elevated },
                );
                draw_text(
                    canvas,
                    b_fs_png.x + 11,
                    b_fs_png.y + 4,
                    "PNG FS",
                    FontStyle::Ui12,
                    if fs_png_open { Color::WHITE } else { theme.accent },
                );
                fill_rounded_rect(canvas, b_del.x, b_del.y, b_del.w, b_del.h, 5, theme.surface_elevated);
                draw_text(canvas, b_del.x + 8, b_del.y + 4, "Borrar", FontStyle::Ui12, Color::rgb(248, 113, 113));

                let mut list_y = sb_content_y + 54;
                if self.renaming {
                    let box_r = Rect::new(rect.x + 8, list_y, sb_w - 50, 22);
                    let ok_r = Rect::new(box_r.right() + 4, list_y, 30, 22);
                    fill_rounded_rect(canvas, box_r.x, box_r.y, box_r.w, box_r.h, 5, theme.surface_elevated);
                    stroke_rounded_rect(
                        canvas,
                        box_r.x,
                        box_r.y,
                        box_r.w,
                        box_r.h,
                        5,
                        if self.focus == FocusArea::Rename { theme.accent } else { theme.divider },
                    );
                    if self.rename_select_all && !self.rename_input.is_empty() {
                        let sel_w = measure_text(&self.rename_input, FontStyle::Ui12).0.min(box_r.w - 12);
                        fill_rounded_rect(canvas, box_r.x + 5, box_r.y + 3, sel_w + 2, 16, 3, theme.accent.with_alpha(95));
                    }
                    draw_text_clipped(canvas, box_r.x + 6, box_r.y + 4, box_r.w - 12, &self.rename_input, FontStyle::Ui12, theme.text_primary);
                    if self.focus == FocusArea::Rename && blink_on && !self.rename_select_all {
                        let cw = measure_text(&self.rename_input, FontStyle::Ui12).0.min(box_r.w - 14);
                        canvas.fill_rect(box_r.x + 6 + cw, box_r.y + 4, 2, 14, theme.accent);
                    }
                    fill_rounded_rect(canvas, ok_r.x, ok_r.y, ok_r.w, ok_r.h, 5, theme.accent);
                    draw_text(canvas, ok_r.x + 6, ok_r.y + 4, "OK", FontStyle::Ui12, Color::WHITE);
                    list_y += 28;
                }

                for (i, (fname, _)) in self.files.iter().enumerate().take(12) {
                    let iy = list_y + i as i32 * 24;
                    let active = *fname == self.active_file;
                    if active {
                        fill_rounded_rect(canvas, rect.x + 8, iy, sb_w - 16, 22, 5, theme.accent.with_alpha(55));
                    }
                    draw_text_clipped(
                        canvas,
                        rect.x + 14,
                        iy + 4,
                        sb_w - 28,
                        fname,
                        FontStyle::Ui12,
                        if active { theme.accent } else { theme.text_primary },
                    );
                }
            }
            SidebarTab::AppMeta => {
                let fields = [
                    ("Nombre", &self.app_name),
                    ("ID (.orp)", &self.app_id),
                    ("Version", &self.app_version),
                    ("Autor", &self.app_author),
                    ("Categoria", &self.app_category),
                    ("Descripcion", &self.app_desc),
                ];
                for (i, (lbl, val)) in fields.iter().enumerate() {
                    let fy = sb_content_y + i as i32 * 44;
                    draw_text(canvas, rect.x + 10, fy, lbl, FontStyle::Ui12, theme.text_secondary);
                    let box_r = Rect::new(rect.x + 10, fy + 16, sb_w - 20, 22);
                    let foc = self.focus == FocusArea::Meta(i);
                    fill_rounded_rect(canvas, box_r.x, box_r.y, box_r.w, box_r.h, 5, theme.surface_elevated);
                    stroke_rounded_rect(canvas, box_r.x, box_r.y, box_r.w, box_r.h, 5, if foc { theme.accent } else { theme.divider });
                    draw_text_clipped(canvas, box_r.x + 8, box_r.y + 4, box_r.w - 16, val, FontStyle::Ui12, theme.text_primary);
                }
            }
            SidebarTab::Icon => {
                draw_text(canvas, rect.x + 10, sb_content_y, "Dibuja icono (16x16):", FontStyle::Ui12, theme.text_secondary);
                let gx = rect.x + (sb_w - 144) / 2;
                let gy = sb_content_y + 18;
                let cell = 9i32;
                for y in 0..16i32 {
                    for x in 0..16i32 {
                        let off = ((y as usize) * 16 + x as usize) * 4;
                        let r = self.icon_pixels[off];
                        let g = self.icon_pixels[off + 1];
                        let b = self.icon_pixels[off + 2];
                        let a = self.icon_pixels[off + 3];
                        let px = gx + x * cell;
                        let py = gy + y * cell;
                        let checker = if (x + y) % 2 == 0 { Color::rgb(65, 70, 82) } else { Color::rgb(85, 92, 106) };
                        canvas.fill_rect(px, py, cell, cell, checker);
                        if a > 0 {
                            canvas.fill_rect_alpha(px, py, cell, cell, Color::rgba(r, g, b, a));
                        }
                        canvas.stroke_rect(px, py, cell, cell, Color::rgba(0, 0, 0, 40));
                    }
                }
                let sw_y = gy + 150;
                for (i, (rgba, _)) in SWATCHES.iter().enumerate() {
                    let col = (i % 5) as i32;
                    let row = (i / 5) as i32;
                    let sr = Rect::new(rect.x + 30 + col * 34, sw_y + row * 24, 26, 19);
                    if rgba[3] == 0 {
                        fill_rounded_rect(canvas, sr.x, sr.y, sr.w, sr.h, 4, Color::rgb(90, 90, 100));
                        draw_text(canvas, sr.x + 8, sr.y + 2, "X", FontStyle::Ui12, Color::WHITE);
                    } else {
                        fill_rounded_rect(canvas, sr.x, sr.y, sr.w, sr.h, 4, Color::rgb(rgba[0], rgba[1], rgba[2]));
                    }
                    if i == self.selected_swatch {
                        stroke_rounded_rect(canvas, sr.x - 1, sr.y - 1, sr.w + 2, sr.h + 2, 5, Color::WHITE);
                    }
                }
                let imp_y = sw_y + 52;
                let prev48 = match &self.icon_prev48 {
                    Some(p) => p.clone(),
                    None => resize_rgba_nearest(&self.icon_pixels, 16, 16, 48, 48),
                };
                canvas.blit_rgba(rect.x + 14, imp_y, 48, 48, &prev48);
                let imp_btn = Rect::new(rect.x + 72, imp_y + 12, sb_w - 84, 24);
                fill_rounded_rect(canvas, imp_btn.x, imp_btn.y, imp_btn.w, imp_btn.h, 5, theme.surface_elevated);
                stroke_rounded_rect(canvas, imp_btn.x, imp_btn.y, imp_btn.w, imp_btn.h, 5, theme.accent);
                draw_text(canvas, imp_btn.x + 14, imp_btn.y + 5, "Subir .png", FontStyle::Ui12, theme.accent);
            }
            SidebarTab::Ai => {
                draw_text(canvas, rect.x + 10, sb_content_y, "RionAI Craft", FontStyle::Ui14Bold, theme.text_primary);
                let online = rion::is_linked();
                let (st_lbl, st_col) = if online {
                    ("En línea", Color::rgb(34, 197, 94))
                } else {
                    ("Local", Color::rgb(245, 158, 11))
                };
                let bw = measure_text(st_lbl, FontStyle::Ui12).0 + 12;
                let bx = rect.x + sb_w - bw - 8;
                fill_rounded_rect(canvas, bx, sb_content_y - 1, bw, 18, 9, st_col.with_alpha(45));
                draw_text(canvas, bx + 6, sb_content_y + 1, st_lbl, FontStyle::Ui12, st_col);

                let (chips, prompt_r, gen_r, apply_r, reply_r) = Self::ai_panel_rects(rect, body_y, body_h);
                for (i, (label, _)) in AI_CHIPS.iter().enumerate() {
                    let cr = chips[i];
                    fill_rounded_rect(canvas, cr.x, cr.y, cr.w, cr.h, 5, theme.surface_elevated);
                    stroke_rounded_rect(canvas, cr.x, cr.y, cr.w, cr.h, 5, theme.divider);
                    draw_text_clipped(canvas, cr.x + 6, cr.y + 4, cr.w - 10, label, FontStyle::Ui12, theme.text_primary);
                }

                let focused = self.focus == FocusArea::AiPrompt;
                fill_rounded_rect(canvas, prompt_r.x, prompt_r.y, prompt_r.w, prompt_r.h, 6, theme.surface_elevated);
                stroke_rounded_rect(
                    canvas,
                    prompt_r.x,
                    prompt_r.y,
                    prompt_r.w,
                    prompt_r.h,
                    6,
                    if focused { theme.accent } else { theme.divider },
                );
                let pw = prompt_r.w - 14;
                if self.ai_input.is_empty() && !focused {
                    draw_text_clipped(canvas, prompt_r.x + 7, prompt_r.y + 7, pw, "Describe la app que quieres...", FontStyle::Ui12, theme.text_muted);
                } else {
                    let words: Vec<&str> = self.ai_input.split_whitespace().collect();
                    let mut lines_p: Vec<String> = Vec::new();
                    let mut cur = String::new();
                    for w in words {
                        let cand = if cur.is_empty() { String::from(w) } else { format!("{} {}", cur, w) };
                        if measure_text(&cand, FontStyle::Ui12).0 <= pw {
                            cur = cand;
                        } else {
                            if !cur.is_empty() {
                                lines_p.push(cur);
                            }
                            cur = String::from(w);
                        }
                    }
                    lines_p.push(cur);
                    let start_l = lines_p.len().saturating_sub(3);
                    let vis_l = &lines_p[start_l..];
                    for (li, line) in vis_l.iter().enumerate() {
                        draw_text_clipped(canvas, prompt_r.x + 7, prompt_r.y + 6 + li as i32 * 17, pw, line, FontStyle::Ui12, theme.text_primary);
                    }
                    if focused && blink_on {
                        let last = vis_l.last().map(|s| s.as_str()).unwrap_or("");
                        let cw = measure_text(last, FontStyle::Ui12).0.min(pw);
                        let ly = prompt_r.y + 6 + (vis_l.len().saturating_sub(1) as i32) * 17;
                        canvas.fill_rect(prompt_r.x + 8 + cw, ly + 1, 2, 14, theme.accent);
                    }
                }

                fill_rounded_rect(canvas, gen_r.x, gen_r.y, gen_r.w, gen_r.h, 6, theme.accent);
                let gen_lbl = if self.rion_request.is_some() { "Enviando..." } else { "Con RionAI" };
                let gw = measure_text(gen_lbl, FontStyle::Ui12).0;
                draw_text(canvas, gen_r.x + (gen_r.w - gw) / 2, gen_r.y + 6, gen_lbl, FontStyle::Ui12, Color::WHITE);

                let has_code = self.ai_generated_code.is_some();
                fill_rounded_rect(
                    canvas,
                    apply_r.x,
                    apply_r.y,
                    apply_r.w,
                    apply_r.h,
                    6,
                    if has_code { Color::rgb(22, 163, 74) } else { theme.surface_elevated },
                );
                if !has_code {
                    stroke_rounded_rect(canvas, apply_r.x, apply_r.y, apply_r.w, apply_r.h, 6, theme.divider);
                }
                let apply_lbl = "Aplicar código";
                let aw = measure_text(apply_lbl, FontStyle::Ui12).0;
                draw_text_clipped(
                    canvas,
                    apply_r.x + ((apply_r.w - aw) / 2).max(4),
                    apply_r.y + 6,
                    apply_r.w - 8,
                    apply_lbl,
                    FontStyle::Ui12,
                    if has_code { Color::WHITE } else { theme.text_muted },
                );

                fill_rounded_rect(canvas, reply_r.x, reply_r.y, reply_r.w, reply_r.h, 6, theme.window_bg);
                stroke_rounded_rect(canvas, reply_r.x, reply_r.y, reply_r.w, reply_r.h, 6, theme.divider);
                let rw = reply_r.w - 14;
                let max_rlines = ((reply_r.h - 12) / 16).max(1) as usize;
                let mut cur_r = String::new();
                let mut row_i = 0usize;
                for w in self.ai_reply.split_whitespace() {
                    let cand = if cur_r.is_empty() { String::from(w) } else { format!("{} {}", cur_r, w) };
                    if measure_text(&cand, FontStyle::Ui12).0 <= rw {
                        cur_r = cand;
                    } else {
                        if row_i < max_rlines {
                            draw_text_clipped(canvas, reply_r.x + 7, reply_r.y + 6 + row_i as i32 * 16, rw, &cur_r, FontStyle::Ui12, theme.text_secondary);
                            row_i += 1;
                        }
                        cur_r = String::from(w);
                    }
                }
                if !cur_r.is_empty() && row_i < max_rlines {
                    draw_text_clipped(canvas, reply_r.x + 7, reply_r.y + 6 + row_i as i32 * 16, rw, &cur_r, FontStyle::Ui12, theme.text_secondary);
                }
            }
        }

        // Center Editor Header + Code Lines (or Asset PNG viewer)
        let is_png_asset = self.active_file.to_ascii_lowercase().ends_with(".png");
        let ed_hdr_h = 26;
        canvas.fill_rect(ed_x, body_y, ed_w, ed_hdr_h, theme.surface_elevated.with_alpha(130));
        canvas.fill_rect(ed_x, body_y + ed_hdr_h, ed_w, 1, theme.divider);
        let ed_hdr = if is_png_asset {
            format!("{}   •   Imagen PNG", self.active_file)
        } else {
            format!("{}   •   Ln {}, Col {}", self.active_file, self.cursor_line + 1, self.cursor_col + 1)
        };
        draw_text_clipped(canvas, ed_x + 10, body_y + 5, ed_w - 20, &ed_hdr, FontStyle::Ui12, theme.text_secondary);

        if is_png_asset {
            if let Some(bytes) = self.files.get(&self.active_file) {
                if let Ok(dec) = decode_png(bytes) {
                    let prev_sz = 128i32;
                    let px = ed_x + (ed_w - prev_sz) / 2;
                    let py = body_y + ed_hdr_h + 44;
                    for row in 0..8i32 {
                        for col in 0..8i32 {
                            let c = if (row + col) % 2 == 0 { Color::rgb(62, 68, 82) } else { Color::rgb(82, 90, 108) };
                            canvas.fill_rect(px + col * 16, py + row * 16, 16, 16, c);
                        }
                    }
                    let (iw, ih) = (dec.width.max(1) as i32, dec.height.max(1) as i32);
                    let (tw, th) = if iw >= ih { (prev_sz, (prev_sz * ih / iw).max(1)) } else { ((prev_sz * iw / ih).max(1), prev_sz) };
                    let scaled = smart_resize(&dec.rgba, dec.width, dec.height, tw as u32, th as u32);
                    canvas.blit_rgba(px + (prev_sz - tw) / 2, py + (prev_sz - th) / 2, tw, th, &scaled);
                    stroke_rounded_rect(canvas, px - 1, py - 1, prev_sz + 2, prev_sz + 2, 6, theme.divider);
                    let dim_lbl = format!("{} × {} px • {} B", dec.width, dec.height, bytes.len());
                    let lw = measure_text(&dim_lbl, FontStyle::Ui12).0;
                    draw_text(canvas, ed_x + (ed_w - lw) / 2, py + prev_sz + 14, &dim_lbl, FontStyle::Ui12, theme.text_secondary);
                }
            }
        } else {
            let code_y = body_y + ed_hdr_h + 4;
            let line_h = FontStyle::Mono14.line_height() + 3;
            let max_vis = ((body_h - ed_hdr_h - 8) / line_h).max(1) as usize;
            let gutter_w = 34;

            canvas.push_clip(Rect::new(ed_x, code_y, ed_w, body_h - ed_hdr_h - 4));
            for vis in 0..max_vis {
                let lidx = self.scroll_line + vis;
                if lidx >= self.lines.len() {
                    break;
                }
                let ry = code_y + vis as i32 * line_h;
                if self.sel_all && self.focus == FocusArea::Editor {
                    let lw = measure_text(&self.lines[lidx], FontStyle::Mono14).0 + 6;
                    canvas.fill_rect_alpha(ed_x + gutter_w + 2, ry, lw.min(ed_w - gutter_w - 4), line_h, theme.accent.with_alpha(80));
                } else if lidx == self.cursor_line && self.focus == FocusArea::Editor {
                    canvas.fill_rect_alpha(ed_x + gutter_w, ry, ed_w - gutter_w, line_h, theme.accent.with_alpha(26));
                }
                let lnum = format!("{:>3}", lidx + 1);
                draw_text(canvas, ed_x + 4, ry, &lnum, FontStyle::Mono14, theme.text_muted);
                Self::render_syntax_line(canvas, ed_x + gutter_w + 4, ry, ed_x + ed_w - 6, &self.lines[lidx], theme);

                if lidx == self.cursor_line && self.focus == FocusArea::Editor && blink_on {
                    let prefix: String = self.lines[lidx].chars().take(self.cursor_col).collect();
                    let cx = ed_x + gutter_w + 4 + measure_text(&prefix, FontStyle::Mono14).0;
                    if cx < ed_x + ed_w - 4 {
                        canvas.fill_rect(cx, ry, 2, line_h - 2, theme.accent);
                    }
                }
            }
            canvas.pop_clip();
        }

        // Right Pane: Live Preview + Console
        let pv_hdr_h = 26;
        canvas.fill_rect(pv_x, body_y, pv_w, pv_hdr_h, theme.surface_elevated.with_alpha(130));
        canvas.fill_rect(pv_x, body_y + pv_hdr_h, pv_w, 1, theme.divider);
        draw_text(canvas, pv_x + 10, body_y + 5, "Vista en vivo", FontStyle::Ui12, theme.text_primary);
        let reset_r = Rect::new(pv_x + pv_w - 74, body_y + 3, 66, 20);
        fill_rounded_rect(canvas, reset_r.x, reset_r.y, reset_r.w, reset_r.h, 5, theme.surface_elevated);
        draw_text(canvas, reset_r.x + 8, reset_r.y + 3, "Reiniciar", FontStyle::Ui12, theme.accent);

        let con_h = 104;
        let pv_area = Rect::new(pv_x, body_y + pv_hdr_h + 1, pv_w, (body_h - pv_hdr_h - 1 - con_h).max(80));
        self.runtime.borrow_mut().render(canvas, pv_area, theme, blink_on);

        let con_y = pv_area.bottom();
        canvas.fill_rect(pv_x, con_y, pv_w, 1, theme.divider);
        canvas.fill_rect(pv_x, con_y + 1, pv_w, con_h - 1, theme.sidebar_bg);
        draw_text(canvas, pv_x + 10, con_y + 6, "Consola OrbytScript", FontStyle::Ui12, theme.text_secondary);

        let rt = self.runtime.borrow();
        if let Some(err) = rt.last_error() {
            draw_text_clipped(canvas, pv_x + 10, con_y + 26, pv_w - 20, err, FontStyle::Ui12, Color::rgb(248, 113, 113));
        } else {
            let logs = rt.console_logs();
            let start = logs.len().saturating_sub(4);
            if logs.is_empty() {
                draw_text(canvas, pv_x + 10, con_y + 28, "(sin salida todavia)", FontStyle::Ui12, theme.text_muted);
            }
            for (i, msg) in logs[start..].iter().enumerate() {
                draw_text_clipped(canvas, pv_x + 10, con_y + 26 + i as i32 * 18, pv_w - 20, msg, FontStyle::Ui12, theme.text_primary);
            }
        }
        drop(rt);

        // Footer bar
        let fy = body_y + body_h;
        canvas.fill_rect(rect.x, fy, rect.w, 1, theme.divider);
        canvas.fill_rect(rect.x, fy + 1, rect.w, foot_h - 1, theme.surface_elevated);
        draw_text_clipped(canvas, rect.x + 12, fy + 5, rect.w - 24, &self.status_msg, FontStyle::Ui12, theme.text_secondary);

        if let Some((_, ref picker)) = self.png_picker {
            picker.render(canvas, rect, theme);
        }
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        if let Some((as_icon, mut picker)) = self.png_picker.take() {
            match picker.on_mouse_down(rect, mx, my) {
                PickerResult::Open => {
                    self.png_picker = Some((as_icon, picker));
                }
                PickerResult::Cancelled => {}
                PickerResult::Selected(path) => {
                    self.import_fs_png(&path, as_icon);
                }
            }
            return AppAction::None;
        }
        let tb_h = TB_H;
        let sb_w = SB_W;
        let pv_w = PV_W;
        let foot_h = FOOT_H;

        let (b_new, b_tpl, b_run, b_pack, b_inst) = Self::toolbar_rects(rect);

        if b_new.contains(mx, my) {
            self.counter += 1;
            self.project_name = format!("Proyecto_{}", self.counter);
            self.app_id = format!("app_{}", self.counter);
            self.app_name = format!("Mi App {}", self.counter);
            self.icon_pixels = Self::default_icon_rgba();
            self.icon_prev48 = None;
            self.init_or_load_project();
            self.status_msg = format!("Creado {}", self.project_dir());
            return AppAction::None;
        }
        if b_tpl.contains(mx, my) {
            self.apply_next_template();
            return AppAction::None;
        }
        if b_run.contains(mx, my) {
            return self.run_live_window();
        }
        if b_pack.contains(mx, my) {
            self.package_orp(false);
            return AppAction::None;
        }
        if b_inst.contains(mx, my) {
            self.package_orp(true);
            return AppAction::None;
        }

        let body_y = rect.y + tb_h + 1;
        let body_h = (rect.h - tb_h - 1 - foot_h).max(100);
        let ed_x = rect.x + sb_w + 1;
        let ed_w = (rect.w - sb_w - 1 - pv_w - 1).max(160);
        let pv_x = ed_x + ed_w + 1;

        // Sidebar clicks
        if mx >= rect.x && mx < rect.x + sb_w && my >= body_y && my < body_y + body_h {
            for (t, _, tr) in Self::sidebar_tab_rects(rect) {
                if tr.contains(mx, my) {
                    self.sidebar_tab = t;
                    self.renaming = false;
                    self.png_picker = None;
                    if t == SidebarTab::Ai {
                        self.focus = FocusArea::AiPrompt;
                    }
                    return AppAction::None;
                }
            }
            let sb_content_y = body_y + 40;
            match self.sidebar_tab {
                SidebarTab::Files => {
                    if Rect::new(rect.x + 114, sb_content_y, 53, 22).contains(mx, my) {
                        // OrbytStyle: style.orst first, then tema_N.orst
                        let fname = if self.files.contains_key("style.orst") {
                            self.counter += 1;
                            format!("tema_{}.orst", self.counter)
                        } else {
                            String::from("style.orst")
                        };
                        let _ = fs::write_file(&format!("{}/{}", self.project_dir(), fname), STARTER_ORST.as_bytes());
                        self.files.insert(fname.clone(), STARTER_ORST.as_bytes().to_vec());
                        self.renaming = false;
                        self.png_picker = None;
                        self.open_editor_file(&fname);
                        self.focus = FocusArea::Editor;
                        self.status_msg = format!("{} creado: el diseño se aplica al ejecutar", fname);
                        return AppAction::None;
                    }
                    if Rect::new(rect.x + 8, sb_content_y, 50, 22).contains(mx, my) {
                        let fname = format!("modulo_{}.orb", self.counter);
                        self.counter += 1;
                        let tpl = format!("// {}\nfn saludar_{}() {{\n    return \"Hola desde {}\"\n}}\n", fname, self.counter, fname);
                        let _ = fs::write_file(&format!("{}/{}", self.project_dir(), fname), tpl.as_bytes());
                        self.files.insert(fname.clone(), tpl.as_bytes().to_vec());
                        self.renaming = false;
                        self.png_picker = None;
                        self.open_editor_file(&fname);
                        self.focus = FocusArea::Editor;
                        return AppAction::None;
                    }
                    if Rect::new(rect.x + 61, sb_content_y, 50, 22).contains(mx, my) {
                        let fname = format!("script_{}.js", self.counter);
                        self.counter += 1;
                        let tpl = format!("// {} — JavaKit\nfunction run_{}() {{\n    console.log(\"Hola desde {}\");\n    return \"OK\";\n}}\n", fname, self.counter, fname);
                        let _ = fs::write_file(&format!("{}/{}", self.project_dir(), fname), tpl.as_bytes());
                        self.files.insert(fname.clone(), tpl.as_bytes().to_vec());
                        self.renaming = false;
                        self.png_picker = None;
                        self.open_editor_file(&fname);
                        self.focus = FocusArea::Editor;
                        return AppAction::None;
                    }
                    if Rect::new(rect.x + 170, sb_content_y, 50, 22).contains(mx, my) {
                        let fname = format!("assets/img_{}.png", self.counter);
                        self.counter += 1;
                        let png = encode_png_rgba(16, 16, &self.icon_pixels);
                        let _ = fs::mkdir(&format!("{}/assets", self.project_dir()));
                        let _ = fs::write_file(&format!("{}/{}", self.project_dir(), fname), &png);
                        self.files.insert(fname.clone(), png);
                        self.active_file = fname.clone();
                        self.status_msg = format!("Creado {}", fname);
                        return AppAction::None;
                    }
                    // Row 2: Renombrar | PNG FS | Borrar
                    let r2_y = sb_content_y + 26;
                    if Rect::new(rect.x + 8, r2_y, 82, 22).contains(mx, my) {
                        if self.renaming {
                            self.renaming = false;
                            self.focus = FocusArea::Editor;
                        } else {
                            self.start_rename();
                        }
                        return AppAction::None;
                    }
                    if Rect::new(rect.x + 94, r2_y, 68, 22).contains(mx, my) {
                        self.renaming = false;
                        self.png_picker = Some((
                            false,
                            FilePickerModal::new("Importar PNG al proyecto", "/Users/orbyt", ".png"),
                        ));
                        return AppAction::None;
                    }
                    if Rect::new(rect.x + 166, r2_y, 54, 22).contains(mx, my) {
                        if self.active_file != "main.orb" {
                            let _ = fs::remove(&format!("{}/{}", self.project_dir(), self.active_file));
                            self.files.remove(&self.active_file);
                            self.renaming = false;
                            self.open_editor_file("main.orb");
                            self.reload_runtime();
                        }
                        return AppAction::None;
                    }

                    let mut list_y = sb_content_y + 54;
                    if self.renaming {
                        let box_r = Rect::new(rect.x + 8, list_y, sb_w - 50, 22);
                        let ok_r = Rect::new(box_r.right() + 4, list_y, 30, 22);
                        if box_r.contains(mx, my) {
                            self.focus = FocusArea::Rename;
                            return AppAction::None;
                        }
                        if ok_r.contains(mx, my) {
                            self.commit_rename();
                            return AppAction::None;
                        }
                        list_y += 28;
                    }

                    let names: Vec<String> = self.files.keys().cloned().collect();
                    for (i, fname) in names.iter().enumerate().take(12) {
                        if Rect::new(rect.x + 8, list_y + i as i32 * 24, sb_w - 16, 22).contains(mx, my) {
                            self.flush_active_file();
                            self.renaming = false;
                            self.open_editor_file(fname);
                            self.focus = FocusArea::Editor;
                            return AppAction::None;
                        }
                    }
                }
                SidebarTab::AppMeta => {
                    for i in 0..6 {
                        let fy = sb_content_y + i as i32 * 44;
                        if Rect::new(rect.x + 10, fy + 16, sb_w - 20, 22).contains(mx, my) {
                            self.focus = FocusArea::Meta(i);
                            return AppAction::None;
                        }
                    }
                }
                SidebarTab::Icon => {
                    let gx = rect.x + (sb_w - 144) / 2;
                    let gy = sb_content_y + 18;
                    let cell = 9;
                    if mx >= gx && mx < gx + 16 * cell && my >= gy && my < gy + 16 * cell {
                        let px = ((mx - gx) / cell) as usize;
                        let py = ((my - gy) / cell) as usize;
                        let off = (py * 16 + px) * 4;
                        let rgba = SWATCHES[self.selected_swatch].0;
                        self.icon_pixels[off..off + 4].copy_from_slice(&rgba);
                        self.save_icon_png();
                        return AppAction::None;
                    }
                    let sw_y = gy + 150;
                    for i in 0..SWATCHES.len() {
                        let col = (i % 5) as i32;
                        let row = (i / 5) as i32;
                        if Rect::new(rect.x + 30 + col * 34, sw_y + row * 24, 26, 19).contains(mx, my) {
                            self.selected_swatch = i;
                            return AppAction::None;
                        }
                    }
                    let imp_y = sw_y + 52;
                    if Rect::new(rect.x + 72, imp_y + 12, sb_w - 84, 24).contains(mx, my) {
                        self.png_picker = Some((
                            true,
                            FilePickerModal::new("Elegir icono PNG", "/Users/orbyt", ".png"),
                        ));
                        return AppAction::None;
                    }
                }
                SidebarTab::Ai => {
                    let (chips, prompt_r, gen_r, apply_r, _) = Self::ai_panel_rects(rect, body_y, body_h);
                    for (i, (_, full_prompt)) in AI_CHIPS.iter().enumerate() {
                        if chips[i].contains(mx, my) {
                            self.ai_input = String::from(*full_prompt);
                            self.focus = FocusArea::AiPrompt;
                            self.start_ai_generate();
                            return AppAction::None;
                        }
                    }
                    if prompt_r.contains(mx, my) {
                        self.focus = FocusArea::AiPrompt;
                        return AppAction::None;
                    }
                    if gen_r.contains(mx, my) {
                        self.start_ai_generate();
                        return AppAction::None;
                    }
                    if apply_r.contains(mx, my) {
                        self.apply_ai_code();
                        return AppAction::None;
                    }
                }
            }
            return AppAction::None;
        }

        // Right Preview / Console clicks
        if mx >= pv_x && mx < rect.right() && my >= body_y && my < body_y + body_h {
            self.focus = FocusArea::Preview;
            if Rect::new(pv_x + pv_w - 74, body_y + 3, 66, 20).contains(mx, my) {
                self.reload_runtime();
                return AppAction::None;
            }
            let mut rt = self.runtime.borrow_mut();
            rt.on_mouse_down(mx, my);
            return rt.take_action();
        }

        // Center Editor click -> position cursor
        if mx >= ed_x && mx < ed_x + ed_w && my >= body_y + 30 && my < body_y + body_h {
            self.focus = FocusArea::Editor;
            let code_y = body_y + 30;
            let line_h = FontStyle::Mono14.line_height() + 3;
            let vis = ((my - code_y) / line_h).max(0) as usize;
            let lidx = (self.scroll_line + vis).min(self.lines.len().saturating_sub(1));
            self.cursor_line = lidx;
            let rel_x = (mx - (ed_x + 38)).max(0);
            let chars = self.lines[lidx].chars().count();
            let mut best = chars;
            for c in 0..=chars {
                let pref: String = self.lines[lidx].chars().take(c).collect();
                if measure_text(&pref, FontStyle::Mono14).0 >= rel_x {
                    best = c;
                    break;
                }
            }
            self.cursor_col = best;
        }

        AppAction::None
    }

    pub fn has_selection(&self) -> bool {
        self.sel_all
    }

    pub fn copy_to_clipboard(&self) {
        if !self.sel_all {
            return;
        }
        if self.focus == FocusArea::AiPrompt {
            crate::clipboard::set_text(&self.ai_input);
            return;
        }
        if let FocusArea::Meta(idx) = self.focus {
            let val = match idx {
                0 => &self.app_name,
                1 => &self.app_id,
                2 => &self.app_version,
                3 => &self.app_author,
                4 => &self.app_category,
                _ => &self.app_desc,
            };
            crate::clipboard::set_text(val);
            return;
        }
        crate::clipboard::set_text(&self.lines.join("\n"));
    }

    pub fn cut_to_clipboard(&mut self) {
        if !core::mem::replace(&mut self.sel_all, false) {
            return;
        }
        if self.focus == FocusArea::AiPrompt {
            crate::clipboard::set_text(&self.ai_input);
            self.ai_input.clear();
            return;
        }
        if let FocusArea::Meta(_) = self.focus {
            return;
        }
        crate::clipboard::set_text(&self.lines.join("\n"));
        self.lines.clear();
        self.lines.push(String::new());
        self.cursor_line = 0;
        self.cursor_col = 0;
        self.scroll_line = 0;
        self.flush_active_file();
    }

    pub fn paste_from_clipboard(&mut self) {
        let clip = crate::clipboard::get_text();
        if clip.is_empty() {
            return;
        }
        if core::mem::replace(&mut self.sel_all, false) {
            // pasting over a selection replaces it
            match self.focus {
                FocusArea::AiPrompt => self.ai_input.clear(),
                FocusArea::Meta(_) => {}
                _ => {
                    self.lines.clear();
                    self.lines.push(String::new());
                    self.cursor_line = 0;
                    self.cursor_col = 0;
                    self.scroll_line = 0;
                }
            }
        }
        if self.focus == FocusArea::AiPrompt {
            for ch in clip.chars().filter(|c| !c.is_control()) {
                if self.ai_input.len() >= 220 {
                    break;
                }
                self.ai_input.push(ch);
            }
            return;
        }
        if let FocusArea::Meta(idx) = self.focus {
            let max_l = if idx == 5 { 96 } else { 32 };
            let target = match idx {
                0 => &mut self.app_name,
                1 => &mut self.app_id,
                2 => &mut self.app_version,
                3 => &mut self.app_author,
                4 => &mut self.app_category,
                _ => &mut self.app_desc,
            };
            for ch in clip.chars().filter(|c| !c.is_control()) {
                if target.len() >= max_l {
                    break;
                }
                target.push(ch);
            }
            return;
        }
        if self.lines.is_empty() {
            self.lines.push(String::new());
            self.cursor_line = 0;
            self.cursor_col = 0;
        }
        let byte_idx = |s: &str, ch: usize| s.char_indices().nth(ch).map(|(i, _)| i).unwrap_or(s.len());
        for ch in clip.chars() {
            if ch == '\r' {
                continue;
            }
            if ch == '\n' {
                let b = byte_idx(&self.lines[self.cursor_line], self.cursor_col);
                let tail = self.lines[self.cursor_line][b..].to_string();
                self.lines[self.cursor_line].truncate(b);
                self.cursor_line += 1;
                self.lines.insert(self.cursor_line, tail);
                self.cursor_col = 0;
            } else {
                let b = byte_idx(&self.lines[self.cursor_line], self.cursor_col);
                self.lines[self.cursor_line].insert(b, ch);
                self.cursor_col += 1;
            }
        }
        self.flush_active_file();
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if let Some((as_icon, mut picker)) = self.png_picker.take() {
            match picker.on_key(self.last_rect.get(), key) {
                PickerResult::Open => {
                    self.png_picker = Some((as_icon, picker));
                }
                PickerResult::Cancelled => {}
                PickerResult::Selected(path) => {
                    self.import_fs_png(&path, as_icon);
                }
            }
            return AppAction::None;
        }
        if self.focus != FocusArea::Preview {
            if key.ctrl && matches!(key.code, KeyCode::Char('a') | KeyCode::Char('A')) {
                self.sel_all = true;
                return AppAction::None;
            }
            if !(key.ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C') | KeyCode::Char('x') | KeyCode::Char('X') | KeyCode::Char('a') | KeyCode::Char('A'))) {
                self.sel_all = false;
            }
        }
        if self.focus == FocusArea::Preview {
            let mut rt = self.runtime.borrow_mut();
            rt.on_key(key);
            return rt.take_action();
        }
        if self.focus == FocusArea::AiPrompt {
            if key.ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
                self.copy_to_clipboard();
                return AppAction::None;
            }
            if key.ctrl && matches!(key.code, KeyCode::Char('x') | KeyCode::Char('X')) {
                self.cut_to_clipboard();
                return AppAction::None;
            }
            if key.ctrl && matches!(key.code, KeyCode::Char('v') | KeyCode::Char('V')) {
                self.paste_from_clipboard();
                return AppAction::None;
            }
            match key.code {
                KeyCode::Enter => self.start_ai_generate(),
                KeyCode::Backspace => {
                    self.ai_input.pop();
                }
                KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() && self.ai_input.len() < 220 => {
                    self.ai_input.push(c);
                }
                _ => {}
            }
            return AppAction::None;
        }
        if self.focus == FocusArea::Rename {
            match key.code {
                KeyCode::Escape => {
                    self.renaming = false;
                    self.rename_select_all = false;
                    self.focus = FocusArea::Editor;
                }
                KeyCode::Enter => {
                    self.rename_select_all = false;
                    self.commit_rename();
                }
                KeyCode::Backspace => {
                    if self.rename_select_all {
                        self.rename_input.clear();
                        self.rename_select_all = false;
                    } else {
                        self.rename_input.pop();
                    }
                }
                KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() && self.rename_input.len() < 40 => {
                    if self.rename_select_all {
                        self.rename_input.clear();
                        self.rename_select_all = false;
                    }
                    self.rename_input.push(c);
                }
                _ => {}
            }
            return AppAction::None;
        }
        if let FocusArea::Meta(idx) = self.focus {
            if key.ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
                self.copy_to_clipboard();
                return AppAction::None;
            }
            if key.ctrl && matches!(key.code, KeyCode::Char('v') | KeyCode::Char('V')) {
                self.paste_from_clipboard();
                return AppAction::None;
            }
            let max_l = if idx == 5 { 96 } else { 32 };
            let target = match idx {
                0 => &mut self.app_name,
                1 => &mut self.app_id,
                2 => &mut self.app_version,
                3 => &mut self.app_author,
                4 => &mut self.app_category,
                _ => &mut self.app_desc,
            };
            match key.code {
                KeyCode::Backspace => {
                    target.pop();
                }
                KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() && target.len() < max_l => {
                    target.push(c);
                }
                _ => {}
            }
            return AppAction::None;
        }

        let mut edited = false;
        let line_len = |s: &str| s.chars().count();
        let byte_idx = |s: &str, ch: usize| s.char_indices().nth(ch).map(|(i, _)| i).unwrap_or(s.len());

        if key.ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
            self.copy_to_clipboard();
            return AppAction::None;
        }
        if key.ctrl && matches!(key.code, KeyCode::Char('x') | KeyCode::Char('X')) {
            self.cut_to_clipboard();
            return AppAction::None;
        }
        if key.ctrl && matches!(key.code, KeyCode::Char('v') | KeyCode::Char('V')) {
            self.paste_from_clipboard();
            return AppAction::None;
        }

        match key.code {
            KeyCode::Up => {
                if self.cursor_line > 0 {
                    self.cursor_line -= 1;
                    self.cursor_col = self.cursor_col.min(line_len(&self.lines[self.cursor_line]));
                }
            }
            KeyCode::Down => {
                if self.cursor_line + 1 < self.lines.len() {
                    self.cursor_line += 1;
                    self.cursor_col = self.cursor_col.min(line_len(&self.lines[self.cursor_line]));
                }
            }
            KeyCode::Left => {
                if self.cursor_col > 0 {
                    self.cursor_col -= 1;
                } else if self.cursor_line > 0 {
                    self.cursor_line -= 1;
                    self.cursor_col = line_len(&self.lines[self.cursor_line]);
                }
            }
            KeyCode::Right => {
                let len = line_len(&self.lines[self.cursor_line]);
                if self.cursor_col < len {
                    self.cursor_col += 1;
                } else if self.cursor_line + 1 < self.lines.len() {
                    self.cursor_line += 1;
                    self.cursor_col = 0;
                }
            }
            KeyCode::Home => self.cursor_col = 0,
            KeyCode::End => self.cursor_col = line_len(&self.lines[self.cursor_line]),
            KeyCode::Tab => {
                let b = byte_idx(&self.lines[self.cursor_line], self.cursor_col);
                self.lines[self.cursor_line].insert_str(b, "    ");
                self.cursor_col += 4;
                edited = true;
            }
            KeyCode::Enter => {
                let b = byte_idx(&self.lines[self.cursor_line], self.cursor_col);
                let tail = self.lines[self.cursor_line][b..].to_string();
                self.lines[self.cursor_line].truncate(b);
                self.cursor_line += 1;
                self.lines.insert(self.cursor_line, tail);
                self.cursor_col = 0;
                edited = true;
            }
            KeyCode::Backspace => {
                if self.cursor_col > 0 {
                    let b_prev = byte_idx(&self.lines[self.cursor_line], self.cursor_col - 1);
                    self.lines[self.cursor_line].remove(b_prev);
                    self.cursor_col -= 1;
                    edited = true;
                } else if self.cursor_line > 0 {
                    let cur = self.lines.remove(self.cursor_line);
                    self.cursor_line -= 1;
                    self.cursor_col = line_len(&self.lines[self.cursor_line]);
                    self.lines[self.cursor_line].push_str(&cur);
                    edited = true;
                }
            }
            KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() => {
                let b = byte_idx(&self.lines[self.cursor_line], self.cursor_col);
                self.lines[self.cursor_line].insert(b, c);
                self.cursor_col += 1;
                edited = true;
            }
            _ => {}
        }

        if self.cursor_line < self.scroll_line {
            self.scroll_line = self.cursor_line;
        } else if self.cursor_line >= self.scroll_line + 20 {
            self.scroll_line = self.cursor_line.saturating_sub(19);
        }
        if edited {
            self.flush_active_file();
        }
        AppAction::None
    }

    pub fn on_scroll(&mut self, rect: Rect, mx: i32, delta: i32) {
        if let Some((_, ref mut picker)) = self.png_picker {
            picker.on_scroll(delta);
            return;
        }
        let pv_x = rect.right() - 258;
        if mx >= pv_x {
            self.runtime.borrow_mut().on_scroll(delta);
        } else if delta > 0 {
            self.scroll_line = (self.scroll_line + delta as usize * 3).min(self.lines.len().saturating_sub(1));
        } else if delta < 0 {
            self.scroll_line = self.scroll_line.saturating_sub((-delta) as usize * 3);
        }
    }
}
