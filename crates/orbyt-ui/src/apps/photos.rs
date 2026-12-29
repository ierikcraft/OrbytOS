//! Fotos — Visor, fototeca y editor de estudio nativo de OrbytOS.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::glyphs::{draw_chevron, draw_heart, draw_magnifier, draw_pause, draw_play, draw_repeat};
use orbyt_gfx::image::{decode_image, is_image_filename, resize_rgba_area};
use orbyt_gfx::png::encode_png_rgba;
use orbyt_gfx::shapes::{
    draw_line_aa, draw_soft_shadow, fill_circle_aa, fill_rounded_rect, fill_rounded_rect_vgradient,
    isqrt_u64, stroke_circle_subpixel, stroke_rounded_rect,
};
use orbyt_gfx::{blend_packed, Canvas, Color, Rect};
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{fs, persist, timer};

use crate::apps::{AppAction, AppContext};
use crate::theme::{Theme, ThemeMode};

const SIDEBAR_W: i32 = 192;
const HEADER_H: i32 = 54;
const DRAWER_W: i32 = 252;
const FILMSTRIP_H: i32 = 64;
const FAVS_PATH: &str = "/Users/orbyt/.photos_favs.txt";
const PIC_DIR: &str = "/Users/orbyt/Pictures";
const SCAN_DIRS: [(&str, &str); 5] = [
    ("/Users/orbyt/Pictures", "Imágenes"),
    ("/Users/orbyt/Movies", "Vídeos"),
    ("/Users/orbyt/Downloads", "Descargas"),
    ("/Users/orbyt/Desktop", "Escritorio"),
    ("/Users/orbyt/Documents", "Documentos"),
];
const ZOOM_STEPS: [i32; 4] = [100, 150, 225, 320];
const SLIDESHOW_INTERVAL_MS: u64 = 3500;

fn is_video_filename(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".avi")
}

/// Parses an MJPEG RIFF/AVI container (`avih` frame duration + `movi` `00dc` JPEG frames).
fn parse_mjpeg_avi(data: &[u8]) -> Option<(u64, Vec<Vec<u8>>)> {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"AVI " {
        return None;
    }
    let mut frame_ms: u64 = 100;
    let mut frames: Vec<Vec<u8>> = Vec::new();

    fn walk_chunks(
        buf: &[u8],
        start: usize,
        end: usize,
        frame_ms: &mut u64,
        frames: &mut Vec<Vec<u8>>,
    ) {
        let mut pos = start;
        let lim = end.min(buf.len());
        while pos + 8 <= lim {
            let tag = &buf[pos..pos + 4];
            let size = u32::from_le_bytes([buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]]) as usize;
            let payload_start = pos + 8;
            let payload_end = payload_start.saturating_add(size).min(lim);
            if tag == b"LIST" && payload_start + 4 <= payload_end {
                walk_chunks(buf, payload_start + 4, payload_end, frame_ms, frames);
            } else if tag == b"avih" && payload_end - payload_start >= 4 {
                let us = u32::from_le_bytes([
                    buf[payload_start],
                    buf[payload_start + 1],
                    buf[payload_start + 2],
                    buf[payload_start + 3],
                ]) as u64;
                if us > 0 {
                    *frame_ms = (us / 1000).clamp(33, 500);
                }
            } else if (tag == b"00dc" || tag == b"00db") && payload_end > payload_start + 2 {
                let slice = &buf[payload_start..payload_end];
                if slice.starts_with(&[0xFF, 0xD8]) {
                    frames.push(slice.to_vec());
                }
            }
            let padded = size.saturating_add(size & 1);
            let next = payload_start.saturating_add(padded);
            if next <= pos {
                break;
            }
            pos = next;
        }
    }

    walk_chunks(data, 12, data.len(), &mut frame_ms, &mut frames);
    if frames.is_empty() {
        None
    } else {
        Some((frame_ms, frames))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Album {
    All,
    Favorites,
    Camera,
    Videos,
    Pictures,
    Downloads,
    Desktop,
    Documents,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TileDensity {
    Compact,
    Medium,
    Large,
}

impl TileDensity {
    fn label(self) -> &'static str {
        match self {
            TileDensity::Compact => "S",
            TileDensity::Medium => "M",
            TileDensity::Large => "L",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AspectMode {
    SquareFill,
    OriginalFit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RightDrawer {
    None,
    Info,
    Edit,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FilterPreset {
    Original,
    Vivid,
    Dramatic,
    Noir,
    Warm,
    Cool,
}

impl FilterPreset {
    const ALL: [FilterPreset; 6] = [
        FilterPreset::Original,
        FilterPreset::Vivid,
        FilterPreset::Dramatic,
        FilterPreset::Noir,
        FilterPreset::Warm,
        FilterPreset::Cool,
    ];

    fn label(self) -> &'static str {
        match self {
            FilterPreset::Original => "Original",
            FilterPreset::Vivid => "Vívido",
            FilterPreset::Dramatic => "Dramático",
            FilterPreset::Noir => "Noir",
            FilterPreset::Warm => "Cálido",
            FilterPreset::Cool => "Frío",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct EditParams {
    brightness: i32,
    contrast: i32,
    saturation: i32,
    warmth: i32,
    rot_90: u8,
    flip_h: bool,
    preset: Option<FilterPreset>,
}

impl EditParams {
    fn active_preset(self) -> FilterPreset {
        self.preset.unwrap_or(FilterPreset::Original)
    }

    fn is_identity(self) -> bool {
        self.brightness == 0
            && self.contrast == 0
            && self.saturation == 0
            && self.warmth == 0
            && self.rot_90 % 4 == 0
            && !self.flip_h
            && self.active_preset() == FilterPreset::Original
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SliderKind {
    Brightness,
    Contrast,
    Saturation,
    Warmth,
}

#[derive(Clone, Copy)]
enum DragMode {
    None,
    Pan {
        start_mx: i32,
        start_my: i32,
        orig_x: i32,
        orig_y: i32,
    },
    Slider {
        kind: SliderKind,
        track: Rect,
    },
    VideoScrub {
        bar: Rect,
    },
}

struct EditPreviewCache {
    photo_idx: usize,
    base_w: u32,
    base_h: u32,
    base_rgba: Vec<u8>,
    last_params: EditParams,
    out_w: u32,
    out_h: u32,
    out_rgba: Vec<u8>,
}

#[derive(Clone)]
enum HitAction {
    ToggleSidebar,
    SelectAlbum(Album),
    FocusSearch,
    ClearSearch,
    SetDensity(TileDensity),
    ToggleAspect,
    StartSlideshow,
    Refresh,
    OpenCamera,
    ToggleFav(usize),
    OpenPhoto(usize),
    ExitLightbox,
    LightboxToggleFav,
    ToggleDrawer(RightDrawer),
    RotateRight,
    FlipHoriz,
    SetWallpaper,
    ToggleSlideshow,
    DeleteClick,
    PrevPhoto,
    NextPhoto,
    ZoomOut,
    ZoomReset,
    ZoomIn,
    SelectPreset(FilterPreset),
    SliderStart { kind: SliderKind, track: Rect },
    ResetEdit,
    SaveEditCopy,
    RevealInExplorer,
    StagePanArea,
    VideoTogglePlay,
    VideoScrub(Rect),
}

#[derive(Clone)]
struct PhotoHit {
    rect: Rect,
    action: HitAction,
}

struct AviPlayer {
    entry_idx: usize,
    frames: Vec<Vec<u8>>,
    cur_frame: usize,
    frame_w: u32,
    frame_h: u32,
    frame_rgba: Vec<u8>,
    frame_ms: u64,
    playing: bool,
    last_advance_ms: u64,
}

struct PhotoEntry {
    path: String,
    name: String,
    stem: String,
    dir_path: String,
    folder_label: &'static str,
    format_label: &'static str,
    is_video: bool,
    frame_count: usize,
    file_size: usize,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    sq_w: u32,
    sq_h: u32,
    sq_rgba: Vec<u8>,
    fit_w: u32,
    fit_h: u32,
    fit_rgba: Vec<u8>,
    histogram: [u8; 48],
    palette: [Color; 5],
    /// `fs::file_stamp` of the file this entry was decoded from.
    stamp: Option<u64>,
}

pub struct PhotosApp {
    album: Album,
    density: TileDensity,
    aspect: AspectMode,
    sidebar_open: bool,
    search_query: String,
    search_focused: bool,
    photos: Vec<PhotoEntry>,
    favs: BTreeSet<String>,
    selected: Option<usize>,
    video_player: Option<AviPlayer>,
    zoom_idx: usize,
    pan_x: i32,
    pan_y: i32,
    drag_mode: DragMode,
    drawer: RightDrawer,
    edit: EditParams,
    edit_cache: RefCell<Option<EditPreviewCache>>,
    slideshow: bool,
    slideshow_last_ms: u64,
    confirm_delete: bool,
    scroll_y: i32,
    max_scroll: Cell<i32>,
    last_fs_gen: u64,
    /// Paths + stamps of the last scan, to skip no-op refreshes.
    scan_sig: Vec<(String, Option<u64>)>,
    /// Files opened from outside the scanned folders.
    extra_paths: Vec<String>,
    hits: RefCell<Vec<PhotoHit>>,
}

impl PhotosApp {
    pub fn new() -> Self {
        let favs = Self::load_favs();
        let mut app = Self {
            album: Album::All,
            density: TileDensity::Medium,
            aspect: AspectMode::SquareFill,
            sidebar_open: true,
            search_query: String::new(),
            search_focused: false,
            photos: Vec::new(),
            favs,
            selected: None,
            video_player: None,
            zoom_idx: 0,
            pan_x: 0,
            pan_y: 0,
            drag_mode: DragMode::None,
            drawer: RightDrawer::None,
            edit: EditParams::default(),
            edit_cache: RefCell::new(None),
            slideshow: false,
            slideshow_last_ms: 0,
            confirm_delete: false,
            scroll_y: 0,
            max_scroll: Cell::new(0),
            last_fs_gen: 0,
            scan_sig: Vec::new(),
            extra_paths: Vec::new(),
            hits: RefCell::new(Vec::new()),
        };
        app.remove_old_samples();
        app.refresh();
        app
    }

    fn load_favs() -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        if let Ok(raw) = fs::read_to_string(FAVS_PATH) {
            for line in raw.lines() {
                let p = line.trim();
                if !p.is_empty() {
                    set.insert(String::from(p));
                }
            }
        }
        set
    }

    fn save_favs(&self) {
        let mut s = String::new();
        for f in &self.favs {
            s.push_str(f);
            s.push('\n');
        }
        let _ = fs::write_file(FAVS_PATH, s.as_bytes());
        persist::mark_dirty();
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        let s: String = msg.into();
        crate::notifications::push(
            "orbyt_photos",
            "Fotos",
            "Fotos",
            &s,
            crate::notifications::NotifKind::Info,
        );
    }

    /// Earlier versions seeded three generated "photos"; they were never real pictures.
    fn remove_old_samples(&self) {
        let _ = fs::mkdir(PIC_DIR);
        let mut removed = false;
        for name in ["Atardecer_Orbyt.png", "Nebulosa_Azul.png", "Aurora_Boreal.png"] {
            let path = format!("{}/{}", PIC_DIR, name);
            if fs::exists(&path) && fs::remove(&path).is_ok() {
                removed = true;
            }
        }
        if removed {
            persist::mark_dirty();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_entry(
        path: String,
        name: String,
        dir_path: String,
        folder_label: &'static str,
        file_size: usize,
        is_video: bool,
        frame_count: usize,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> PhotoEntry {
        let stem = name
            .rsplit_once('.')
            .map(|(s, _)| String::from(s))
            .unwrap_or_else(|| name.clone());
        let format_label = format_from_name(&name);
        let (sq_w, sq_h, sq_rgba) = build_square_thumb(&rgba, width, height, 192);
        let (fit_w, fit_h, fit_rgba) = build_fit_thumb(&rgba, width, height, 220);
        let (histogram, palette) = compute_histogram_and_palette(&sq_rgba, sq_w, sq_h);
        PhotoEntry {
            path,
            name,
            stem,
            dir_path,
            folder_label,
            format_label,
            is_video,
            frame_count,
            file_size,
            width,
            height,
            rgba,
            sq_w,
            sq_h,
            sq_rgba,
            fit_w,
            fit_h,
            fit_rgba,
            histogram,
            palette,
            stamp: None,
        }
    }

    /// Decodes one file into a gallery entry (the slow part: only done for new
    /// or changed files).
    fn load_entry(full: &str, name: &str, dir: &str, folder_lbl: &'static str) -> Option<PhotoEntry> {
        let stamp = fs::file_stamp(full);
        let bytes = fs::read_file(full).ok()?;
        let (is_vid, frames, dec) = if is_video_filename(name) {
            let (_ms, frames) = parse_mjpeg_avi(&bytes)?;
            let dec = decode_image(frames.first()?).ok()?;
            (true, frames.len(), dec)
        } else {
            (false, 1, decode_image(&bytes).ok()?)
        };
        if dec.width == 0 || dec.height == 0 || dec.rgba.len() < dec.width as usize * dec.height as usize * 4 {
            return None;
        }
        let mut e = Self::make_entry(
            String::from(full),
            String::from(name),
            String::from(dir),
            folder_lbl,
            bytes.len(),
            is_vid,
            frames,
            dec.width,
            dec.height,
            dec.rgba,
        );
        e.stamp = stamp;
        Some(e)
    }

    /// Files the gallery shows: the scanned folders (normalised to the real
    /// home, so paths match what Explorer passes) plus files opened from
    /// elsewhere.
    fn scan_list(&self) -> Vec<(String, String, String, &'static str, Option<u64>)> {
        let mut out: Vec<(String, String, String, &'static str, Option<u64>)> = Vec::new();
        for &(dir, folder_lbl) in &SCAN_DIRS {
            let dir = fs::normalize_path("/", dir);
            let Ok(entries) = fs::list_dir(&dir) else {
                continue;
            };
            for ent in entries {
                if ent.is_dir || (!is_video_filename(&ent.name) && !is_image_filename(&ent.name)) {
                    continue;
                }
                let full = format!("{}/{}", dir, ent.name);
                if out.iter().any(|e| e.0 == full) {
                    continue;
                }
                let stamp = fs::file_stamp(&full);
                out.push((full, ent.name, dir.clone(), folder_lbl, stamp));
            }
        }
        for full in &self.extra_paths {
            if out.iter().any(|e| &e.0 == full) {
                continue;
            }
            let Some(stamp) = fs::file_stamp(full) else {
                continue;
            };
            let name = String::from(full.rsplit('/').next().unwrap_or("imagen"));
            let dir = full
                .rsplit_once('/')
                .map(|(d, _)| if d.is_empty() { String::from("/") } else { String::from(d) })
                .unwrap_or_else(|| String::from("/"));
            let fl = folder_label_for(&dir);
            out.push((full.clone(), name, dir, fl, Some(stamp)));
        }
        out
    }

    /// Re-syncs the gallery with the disk. Unchanged files keep their decoded
    /// image and thumbnails, so this is cheap when nothing in the photo folders
    /// changed (it runs on every filesystem change). Returns whether anything
    /// changed.
    pub fn refresh(&mut self) -> bool {
        let list = self.scan_list();
        let sig: Vec<(String, Option<u64>)> = list.iter().map(|e| (e.0.clone(), e.4)).collect();
        self.last_fs_gen = fs::generation();
        if !self.photos.is_empty() && sig == self.scan_sig {
            return false;
        }
        self.scan_sig = sig;
        self.extra_paths.retain(|p| fs::file_stamp(p).is_some());
        let prev_path = self.selected.and_then(|i| self.photos.get(i).map(|p| p.path.clone()));
        let prev_edit_path = self
            .edit_cache
            .borrow()
            .as_ref()
            .and_then(|c| self.photos.get(c.photo_idx).map(|p| (p.path.clone(), p.stamp)));
        let mut old: BTreeMap<String, PhotoEntry> = self.photos.drain(..).map(|p| (p.path.clone(), p)).collect();
        for (full, name, dir, folder_lbl, stamp) in list {
            if let Some(mut e) = old.remove(&full) {
                if stamp.is_some() && e.stamp == stamp {
                    e.folder_label = folder_lbl;
                    e.dir_path = dir;
                    self.photos.push(e);
                    continue;
                }
            }
            if let Some(e) = Self::load_entry(&full, &name, &dir, folder_lbl) {
                self.photos.push(e);
            }
        }
        self.photos.sort_by(|a, b| {
            let acam = is_camera_photo(&a.name, &a.path);
            let bcam = is_camera_photo(&b.name, &b.path);
            bcam.cmp(&acam)
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        });
        // The edit preview stays valid if its photo is still the same file.
        let keep_edit = prev_edit_path.and_then(|(p, st)| self.photos.iter().position(|e| e.path == p && e.stamp == st));
        match keep_edit {
            Some(i) => {
                if let Some(c) = self.edit_cache.borrow_mut().as_mut() {
                    c.photo_idx = i;
                }
            }
            None => *self.edit_cache.borrow_mut() = None,
        }
        let next_sel = prev_path.and_then(|p| self.photos.iter().position(|e| e.path == p));
        if let Some(i) = next_sel {
            self.selected = Some(i);
            if let Some(ref mut vp) = self.video_player {
                vp.entry_idx = i;
            }
        } else {
            self.selected = None;
            self.reset_viewer_transient();
        }
        true
    }

    pub fn open_file(&mut self, path: &str) {
        let norm = fs::normalize_path("/Users/orbyt", path);
        if !self.extra_paths.iter().any(|p| p == &norm) {
            self.extra_paths.push(norm.clone());
        }
        // Force a re-scan so a file that was just written is picked up.
        self.scan_sig.clear();
        self.refresh();
        if let Some(idx) = self.photos.iter().position(|p| p.path == norm) {
            self.album = Album::All;
            self.search_query.clear();
            self.select_photo(idx);
        } else {
            self.extra_paths.retain(|p| p != &norm);
            let name = norm.rsplit('/').next().unwrap_or("");
            self.set_toast(format!("No se pudo abrir «{}»: formato no compatible o archivo dañado", name));
        }
    }

    fn reset_viewer_transient(&mut self) {
        self.video_player = None;
        self.zoom_idx = 0;
        self.pan_x = 0;
        self.pan_y = 0;
        self.drag_mode = DragMode::None;
        self.confirm_delete = false;
        self.slideshow = false;
        self.drawer = RightDrawer::None;
        self.edit = EditParams::default();
        *self.edit_cache.borrow_mut() = None;
    }

    fn select_photo(&mut self, idx: usize) {
        self.selected = Some(idx);
        self.video_player = None;
        self.zoom_idx = 0;
        self.pan_x = 0;
        self.pan_y = 0;
        self.confirm_delete = false;
        self.edit = EditParams::default();
        *self.edit_cache.borrow_mut() = None;
        if let Some(entry) = self.photos.get(idx) {
            if entry.is_video {
                self.slideshow = false;
                if self.drawer == RightDrawer::Edit {
                    self.drawer = RightDrawer::None;
                }
                if let Ok(bytes) = fs::read_file(&entry.path) {
                    if let Some((frame_ms, frames)) = parse_mjpeg_avi(&bytes) {
                        if let Ok(dec) = decode_image(&frames[0]) {
                            self.video_player = Some(AviPlayer {
                                entry_idx: idx,
                                frames,
                                cur_frame: 0,
                                frame_w: dec.width,
                                frame_h: dec.height,
                                frame_rgba: dec.rgba,
                                frame_ms,
                                playing: true,
                                last_advance_ms: timer::uptime_ms(),
                            });
                        }
                    }
                }
            }
        }
    }

    fn seek_video(&mut self, frame_idx: usize) {
        if let Some(vp) = self.video_player.as_mut() {
            if vp.frames.is_empty() {
                return;
            }
            vp.cur_frame = frame_idx % vp.frames.len();
            vp.last_advance_ms = timer::uptime_ms();
            if let Ok(dec) = decode_image(&vp.frames[vp.cur_frame]) {
                vp.frame_w = dec.width;
                vp.frame_h = dec.height;
                vp.frame_rgba = dec.rgba;
            }
        }
    }

    pub fn is_playing_video(&self) -> bool {
        self.selected.is_some()
            && self.video_player.as_ref().map(|v| v.playing).unwrap_or(false)
    }

    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        let now = timer::uptime_ms();
        if fs::generation() != self.last_fs_gen && self.refresh() {
            changed = true;
        }
        if let Some(vp) = self.video_player.as_mut() {
            if self.selected == Some(vp.entry_idx)
                && vp.playing
                && vp.frames.len() > 1
                && now.saturating_sub(vp.last_advance_ms) >= vp.frame_ms
            {
                vp.last_advance_ms = now;
                vp.cur_frame = (vp.cur_frame + 1) % vp.frames.len();
                if let Ok(dec) = decode_image(&vp.frames[vp.cur_frame]) {
                    vp.frame_w = dec.width;
                    vp.frame_h = dec.height;
                    vp.frame_rgba = dec.rgba;
                }
                changed = true;
            }
        }
        if self.slideshow && self.selected.is_some() && now.saturating_sub(self.slideshow_last_ms) >= SLIDESHOW_INTERVAL_MS {
            self.slideshow_last_ms = now;
            self.step_photo(1);
            changed = true;
        }
        changed
    }

    fn matches_album(album: Album, p: &PhotoEntry, favs: &BTreeSet<String>) -> bool {
        match album {
            Album::All => true,
            Album::Favorites => favs.contains(&p.path),
            Album::Camera => is_camera_photo(&p.name, &p.path),
            Album::Videos => p.is_video,
            Album::Pictures => p.path.starts_with("/Users/orbyt/Pictures"),
            Album::Downloads => p.path.starts_with("/Users/orbyt/Downloads"),
            Album::Desktop => p.path.starts_with("/Users/orbyt/Desktop"),
            Album::Documents => p.path.starts_with("/Users/orbyt/Documents"),
        }
    }

    fn count_album(&self, album: Album) -> usize {
        self.photos
            .iter()
            .filter(|p| Self::matches_album(album, p, &self.favs))
            .count()
    }

    fn visible_indices(&self) -> Vec<usize> {
        let q = self.search_query.trim().to_ascii_lowercase();
        let mut out = Vec::new();
        for (i, p) in self.photos.iter().enumerate() {
            if !Self::matches_album(self.album, p, &self.favs) {
                continue;
            }
            if !q.is_empty() {
                let nl = p.name.to_ascii_lowercase();
                let fl = p.folder_label.to_ascii_lowercase();
                let fmt = p.format_label.to_ascii_lowercase();
                if !nl.contains(&q) && !fl.contains(&q) && !fmt.contains(&q) {
                    continue;
                }
            }
            out.push(i);
        }
        out
    }

    fn album_title(album: Album) -> &'static str {
        match album {
            Album::All => "Fototeca",
            Album::Favorites => "Favoritos",
            Album::Camera => "Cámara",
            Album::Videos => "Vídeos",
            Album::Pictures => "Imágenes",
            Album::Downloads => "Descargas",
            Album::Desktop => "Escritorio",
            Album::Documents => "Documentos",
        }
    }

    fn hit(&self, rect: Rect, action: HitAction) {
        self.hits.borrow_mut().push(PhotoHit { rect, action });
    }

    pub fn on_scroll(&mut self, delta: i32) {
        if self.selected.is_some() {
            if delta > 0 && self.zoom_idx + 1 < ZOOM_STEPS.len() {
                self.zoom_idx += 1;
            } else if delta < 0 && self.zoom_idx > 0 {
                self.zoom_idx -= 1;
                if self.zoom_idx == 0 {
                    self.pan_x = 0;
                    self.pan_y = 0;
                }
            }
        } else {
            self.scroll_y = (self.scroll_y - delta * 44).clamp(0, (self.max_scroll.get()).max(0));
        }
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        self.hits.borrow_mut().clear();
        canvas.push_clip(rect);
        if let Some(idx) = self.selected.filter(|&i| i < self.photos.len()) {
            self.render_lightbox(canvas, rect, idx, theme);
        } else {
            self.render_gallery(canvas, rect, theme, ctx);
        }
        canvas.pop_clip();
    }

    fn render_gallery(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        let dark = theme.mode == ThemeMode::Dark;
        let sb_w = if self.sidebar_open { SIDEBAR_W } else { 0 };

        if self.sidebar_open {
            self.render_sidebar(canvas, Rect::new(rect.x, rect.y, SIDEBAR_W, rect.h), theme);
        }

        let main_r = Rect::new(rect.x + sb_w, rect.y, (rect.w - sb_w).max(200), rect.h);
        let main_top = if dark { Color::rgb(26, 28, 34) } else { Color::rgb(246, 247, 250) };
        let main_bot = if dark { Color::rgb(21, 23, 28) } else { Color::rgb(239, 241, 246) };
        canvas.fill_rect_vgradient(main_r.x, main_r.y, main_r.w, main_r.h, main_top, main_bot);

        let visible = self.visible_indices();
        let total_bytes: usize = visible.iter().map(|&i| self.photos[i].file_size).sum();

        // Unified frosted/layered top header
        let hdr_r = Rect::new(main_r.x, main_r.y, main_r.w, HEADER_H);
        let hdr_bg = if dark { Color::rgba(32, 35, 43, 235) } else { Color::rgba(255, 255, 255, 235) };
        canvas.fill_rect(hdr_r.x, hdr_r.y, hdr_r.w, hdr_r.h, hdr_bg);
        canvas.fill_rect(hdr_r.x, hdr_r.bottom() - 1, hdr_r.w, 1, theme.divider);

        let mut lx = hdr_r.x + 14;
        if !self.sidebar_open {
            let sb_btn = Rect::new(lx, hdr_r.y + 13, 28, 28);
            self.draw_pill_icon_btn(canvas, sb_btn, false, theme);
            draw_sidebar_icon(canvas, sb_btn.x + 14, sb_btn.y + 14, theme.text_primary);
            self.hit(sb_btn, HitAction::ToggleSidebar);
            lx += 36;
        }

        let title = Self::album_title(self.album);
        let stats = if visible.is_empty() {
            String::from("0 fotos")
        } else {
            format!("{} fotos · {}", visible.len(), fmt_size(total_bytes))
        };

        // Reserve right tools cleanly from right edge
        let mut rx = hdr_r.right() - 12;

        // Refresh button
        let ref_btn = Rect::new(rx - 28, hdr_r.y + 13, 28, 28);
        self.draw_pill_icon_btn(canvas, ref_btn, false, theme);
        draw_repeat(canvas, ref_btn.x + 14, ref_btn.y + 14, 13, theme.text_secondary);
        self.hit(ref_btn, HitAction::Refresh);
        rx = ref_btn.x - 8;

        // Slideshow button (only highlighted if photos exist)
        let slide_btn = Rect::new(rx - 30, hdr_r.y + 13, 30, 28);
        let slide_bg = if dark { Color::rgba(255, 255, 255, 16) } else { Color::rgba(0, 0, 0, 12) };
        fill_rounded_rect(canvas, slide_btn.x, slide_btn.y, slide_btn.w, slide_btn.h, 8, slide_bg);
        draw_play(
            canvas,
            slide_btn.x + 15,
            slide_btn.y + 14,
            11,
            if visible.is_empty() { theme.text_muted } else { theme.accent },
        );
        if !visible.is_empty() {
            self.hit(slide_btn, HitAction::StartSlideshow);
        }
        rx = slide_btn.x - 8;

        // Aspect toggle pill (1:1 / Original)
        let asp_lbl = if self.aspect == AspectMode::SquareFill { "1:1" } else { "Orig" };
        let asp_w = 46;
        let asp_btn = Rect::new(rx - asp_w, hdr_r.y + 13, asp_w, 28);
        self.draw_pill_icon_btn(canvas, asp_btn, self.aspect == AspectMode::OriginalFit, theme);
        let aw = measure_text(asp_lbl, FontStyle::Ui12).0;
        let afg = if self.aspect == AspectMode::OriginalFit { Color::WHITE } else { theme.text_primary };
        draw_text(canvas, asp_btn.x + (asp_btn.w - aw) / 2, asp_btn.y + 7, asp_lbl, FontStyle::Ui12, afg);
        self.hit(asp_btn, HitAction::ToggleAspect);
        rx = asp_btn.x - 8;

        // 3-way density segmented control (S / M / L)
        let seg_w = 84;
        let seg_r = Rect::new(rx - seg_w, hdr_r.y + 13, seg_w, 28);
        let seg_track = if dark { Color::rgba(255, 255, 255, 14) } else { Color::rgba(0, 0, 0, 12) };
        fill_rounded_rect(canvas, seg_r.x, seg_r.y, seg_r.w, seg_r.h, 8, seg_track);
        let densities = [TileDensity::Compact, TileDensity::Medium, TileDensity::Large];
        let bw = seg_w / 3;
        for (i, d) in densities.iter().enumerate() {
            let br = Rect::new(seg_r.x + 2 + i as i32 * bw, seg_r.y + 2, bw - 2, seg_r.h - 4);
            let act = self.density == *d;
            if act {
                let knob = if dark { Color::rgb(68, 72, 84) } else { Color::WHITE };
                fill_rounded_rect(canvas, br.x, br.y, br.w, br.h, 6, knob);
            }
            let lbl = d.label();
            let lw = measure_text(lbl, FontStyle::Ui12).0;
            let lc = if act { theme.text_primary } else { theme.text_muted };
            draw_text(canvas, br.x + (br.w - lw) / 2, br.y + 5, lbl, FontStyle::Ui12, lc);
            self.hit(br, HitAction::SetDensity(*d));
        }
        rx = seg_r.x - 10;

        // Pill search bar if header has space
        let search_w = (rx - lx - 140).clamp(0, 186);
        if search_w >= 112 {
            let sr = Rect::new(rx - search_w, hdr_r.y + 13, search_w, 28);
            let sbg = if dark { Color::rgba(255, 255, 255, 13) } else { Color::rgba(0, 0, 0, 9) };
            fill_rounded_rect(canvas, sr.x, sr.y, sr.w, sr.h, 14, sbg);
            if self.search_focused {
                stroke_rounded_rect(canvas, sr.x, sr.y, sr.w, sr.h, 14, theme.accent);
            } else {
                stroke_rounded_rect(canvas, sr.x, sr.y, sr.w, sr.h, 14, theme.divider);
            }
            draw_magnifier(canvas, sr.x + 14, sr.y + 14, 11, theme.text_muted);
            let tx = sr.x + 26;
            let tw = (sr.w - if self.search_query.is_empty() { 36 } else { 52 }).max(30);
            if self.search_query.is_empty() {
                draw_text_clipped(canvas, tx, sr.y + 7, tw, "Buscar...", FontStyle::Ui12, theme.text_muted);
                if self.search_focused && ctx.cursor_blink_on {
                    canvas.fill_rect(tx, sr.y + 7, 2, 14, theme.accent);
                }
            } else {
                draw_text_clipped(canvas, tx, sr.y + 7, tw, &self.search_query, FontStyle::Ui12, theme.text_primary);
                if self.search_focused && ctx.cursor_blink_on {
                    let mw = measure_text(&self.search_query, FontStyle::Ui12).0.min(tw);
                    canvas.fill_rect(tx + mw + 1, sr.y + 7, 2, 14, theme.accent);
                }
                let clr = Rect::new(sr.right() - 22, sr.y + 4, 20, 20);
                fill_circle_aa(canvas, clr.x + 10, clr.y + 10, 7, theme.text_muted.with_alpha(90));
                draw_line_aa(canvas, clr.x + 7, clr.y + 7, clr.x + 13, clr.y + 13, 18, Color::WHITE);
                draw_line_aa(canvas, clr.x + 13, clr.y + 7, clr.x + 7, clr.y + 13, 18, Color::WHITE);
                self.hit(clr, HitAction::ClearSearch);
            }
            self.hit(sr, HitAction::FocusSearch);
            rx = sr.x - 12;
        }

        // Title + count pill
        let avail_title = (rx - lx).max(60);
        draw_text_clipped(canvas, lx, hdr_r.y + 10, avail_title, title, FontStyle::Ui14Bold, theme.text_primary);
        draw_text_clipped(canvas, lx, hdr_r.y + 30, avail_title, &stats, FontStyle::Ui12, theme.text_secondary);

        // Gallery grid viewport
        let vp = Rect::new(main_r.x, hdr_r.bottom(), main_r.w, (main_r.h - HEADER_H).max(20));
        canvas.push_clip(vp);

        if visible.is_empty() {
            self.max_scroll.set(0);
            self.render_empty_state(canvas, vp, theme);
        } else {
            let (pad, gap, target_w, radius, show_label) = match self.density {
                TileDensity::Compact => (12, 7, 110, 7, false),
                TileDensity::Medium => (16, 11, 152, 10, true),
                TileDensity::Large => (20, 14, 218, 12, true),
            };
            let usable_w = (vp.w - pad * 2 - 8).max(120);
            let cols = ((usable_w + gap) / (target_w + gap)).clamp(2, 7);
            let tile_w = ((usable_w - (cols - 1) * gap) / cols).max(86);
            let tile_h = match self.density {
                TileDensity::Compact => tile_w,
                TileDensity::Medium => (tile_w * 4 / 5).max(88),
                TileDensity::Large => (tile_w * 3 / 4).max(118),
            };

            let rows = (visible.len() as i32 + cols - 1) / cols;
            let total_h = pad * 2 + rows * tile_h + (rows - 1).max(0) * gap;
            let max_s = (total_h - vp.h).max(0);
            self.max_scroll.set(max_s);
            let scroll_y = self.scroll_y.clamp(0, (max_s).max(0));

            for (vi, &idx) in visible.iter().enumerate() {
                let col = (vi as i32) % cols;
                let row = (vi as i32) / cols;
                let cx = vp.x + pad + col * (tile_w + gap);
                let cy = vp.y + pad + row * (tile_h + gap) - scroll_y;
                if cy + tile_h < vp.y - 16 || cy > vp.bottom() + 16 {
                    continue;
                }
                let card = Rect::new(cx, cy, tile_w, tile_h);
                let p = &self.photos[idx];
                self.render_photo_tile(canvas, card, p, idx, radius, show_label, theme);
            }

            // Sleek pill scrollbar
            if max_s > 0 {
                let track_h = (vp.h - 16).max(24);
                let thumb_h = ((vp.h * track_h) / total_h.max(1)).clamp(24, (track_h).max(24));
                let thumb_y = vp.y + 8 + ((scroll_y * (track_h - thumb_h)) / max_s.max(1));
                let sb_col = if dark { Color::rgba(255, 255, 255, 65) } else { Color::rgba(0, 0, 0, 58) };
                fill_rounded_rect(canvas, vp.right() - 7, thumb_y, 4, thumb_h, 2, sb_col);
            }
        }

        canvas.pop_clip();
    }

    fn render_sidebar(&self, canvas: &mut Canvas, r: Rect, theme: &Theme) {
        let dark = theme.mode == ThemeMode::Dark;
        let top_bg = if dark { Color::rgb(21, 23, 29) } else { Color::rgb(236, 238, 244) };
        let bot_bg = if dark { Color::rgb(17, 19, 24) } else { Color::rgb(228, 231, 238) };
        canvas.fill_rect_vgradient(r.x, r.y, r.w, r.h, top_bg, bot_bg);
        canvas.fill_rect(r.right() - 1, r.y, 1, r.h, theme.divider);

        // Brand emblem + title + collapse button
        draw_photos_emblem(canvas, r.x + 24, r.y + 24, 11);
        draw_text(canvas, r.x + 42, r.y + 16, "Fotos", FontStyle::Ui14Bold, theme.text_primary);

        let col_btn = Rect::new(r.right() - 34, r.y + 12, 24, 24);
        let btn_bg = if dark { Color::rgba(255, 255, 255, 12) } else { Color::rgba(0, 0, 0, 9) };
        fill_rounded_rect(canvas, col_btn.x, col_btn.y, col_btn.w, col_btn.h, 6, btn_bg);
        draw_sidebar_icon(canvas, col_btn.x + 12, col_btn.y + 12, theme.text_secondary);
        self.hit(col_btn, HitAction::ToggleSidebar);

        let mut y = r.y + 52;
        draw_text(canvas, r.x + 14, y, "BIBLIOTECA", FontStyle::Ui12, theme.text_muted);
        y += 20;

        let library_items = [
            (Album::All, "Fototeca", 0u8),
            (Album::Favorites, "Favoritos", 1u8),
            (Album::Camera, "Cámara", 2u8),
            (Album::Videos, "Vídeos", 7u8),
        ];
        for (alb, lbl, icon_k) in library_items {
            let row = Rect::new(r.x + 10, y, r.w - 20, 30);
            self.draw_sidebar_row(canvas, row, alb, lbl, icon_k, theme);
            y += 33;
        }

        y += 12;
        draw_text(canvas, r.x + 14, y, "CARPETAS", FontStyle::Ui12, theme.text_muted);
        y += 20;

        let folder_items = [
            (Album::Pictures, "Imágenes", 3u8),
            (Album::Downloads, "Descargas", 4u8),
            (Album::Desktop, "Escritorio", 5u8),
            (Album::Documents, "Documentos", 6u8),
        ];
        for (alb, lbl, icon_k) in folder_items {
            if y + 32 > r.bottom() - 56 {
                break;
            }
            let row = Rect::new(r.x + 10, y, r.w - 20, 29);
            self.draw_sidebar_row(canvas, row, alb, lbl, icon_k, theme);
            y += 32;
        }

        // Bottom library summary pill
        let total_bytes: usize = self.photos.iter().map(|p| p.file_size).sum();
        let foot = Rect::new(r.x + 12, r.bottom() - 48, r.w - 24, 36);
        let foot_bg = if dark { Color::rgba(255, 255, 255, 10) } else { Color::rgba(255, 255, 255, 145) };
        fill_rounded_rect(canvas, foot.x, foot.y, foot.w, foot.h, 9, foot_bg);
        stroke_rounded_rect(canvas, foot.x, foot.y, foot.w, foot.h, 9, theme.divider);
        let summary = format!("{} fotos · {}", self.photos.len(), fmt_size(total_bytes));
        draw_text_clipped(canvas, foot.x + 10, foot.y + 6, foot.w - 20, &summary, FontStyle::Ui12, theme.text_secondary);
        let bar_w = foot.w - 20;
        fill_rounded_rect(canvas, foot.x + 10, foot.y + 24, bar_w, 4, 2, theme.divider);
        let fill_w = if self.photos.is_empty() {
            0
        } else {
            ((self.photos.len().min(60) as i32 * bar_w) / 60).max(16)
        };
        if fill_w > 0 {
            fill_rounded_rect(canvas, foot.x + 10, foot.y + 24, fill_w, 4, 2, theme.accent);
        }
    }

    fn draw_sidebar_row(&self, canvas: &mut Canvas, row: Rect, alb: Album, label: &str, icon_k: u8, theme: &Theme) {
        let dark = theme.mode == ThemeMode::Dark;
        let active = self.album == alb;
        if active {
            crate::liquidkit::select(canvas, "photos.sidebar", crate::liquidkit::id_of(label), orbyt_gfx::Rect::new(row.x, row.y, row.w, row.h), 8, theme.accent);
        }
        let icon_col = if active {
            Color::WHITE
        } else if alb == Album::Favorites {
            Color::rgb(244, 63, 94)
        } else {
            theme.accent
        };
        let icx = row.x + 15;
        let icy = row.y + row.h / 2;
        match icon_k {
            0 => draw_grid_icon(canvas, icx, icy, icon_col),
            1 => draw_heart(canvas, icx, icy, 12, true, icon_col),
            2 => draw_camera_glyph(canvas, icx, icy, icon_col),
            4 => draw_download_glyph(canvas, icx, icy, icon_col),
            5 => draw_monitor_glyph(canvas, icx, icy, icon_col),
            7 => draw_play(canvas, icx, icy, 10, icon_col),
            _ => draw_folder_glyph(canvas, icx, icy, icon_col),
        }

        let cnt = self.count_album(alb);
        let cs = format!("{}", cnt);
        let cw = measure_text(&cs, FontStyle::Ui12).0 + 10;
        let fg = if active { Color::WHITE } else { theme.text_primary };
        draw_text_clipped(canvas, row.x + 28, row.y + 7, (row.w - 36 - cw).max(30), label, FontStyle::Ui12, fg);

        let pill_r = Rect::new(row.right() - cw - 6, row.y + (row.h - 18) / 2, cw, 18);
        let pill_bg = if active {
            Color::rgba(255, 255, 255, 48)
        } else if dark {
            Color::rgba(255, 255, 255, 14)
        } else {
            Color::rgba(0, 0, 0, 12)
        };
        fill_rounded_rect(canvas, pill_r.x, pill_r.y, pill_r.w, pill_r.h, 6, pill_bg);
        let c_col = if active { Color::WHITE } else { theme.text_muted };
        draw_text(canvas, pill_r.x + 5, pill_r.y + 2, &cs, FontStyle::Ui12, c_col);

        self.hit(row, HitAction::SelectAlbum(alb));
    }

    fn render_photo_tile(
        &self,
        canvas: &mut Canvas,
        card: Rect,
        p: &PhotoEntry,
        idx: usize,
        radius: i32,
        show_label: bool,
        theme: &Theme,
    ) {
        let dark = theme.mode == ThemeMode::Dark;
        if self.density == TileDensity::Large {
            draw_soft_shadow(canvas, card.x, card.y, card.w, card.h, radius, 8, if dark { 70 } else { 32 });
        }

        match self.aspect {
            AspectMode::SquareFill => {
                blit_rgba_rounded(
                    canvas,
                    card,
                    p.sq_w as i32,
                    p.sq_h as i32,
                    &p.sq_rgba,
                    (0, 0, p.sq_w as i32, p.sq_h as i32),
                    radius,
                    255,
                );
            }
            AspectMode::OriginalFit => {
                let mat = if dark { Color::rgb(17, 19, 24) } else { Color::rgb(225, 228, 235) };
                fill_rounded_rect(canvas, card.x, card.y, card.w, card.h, radius, mat);
                let inner = Rect::new(card.x + 6, card.y + 6, (card.w - 12).max(10), (card.h - 12).max(10));
                let fit = fit_rect(p.fit_w as i32, p.fit_h as i32, inner);
                blit_rgba_rounded(
                    canvas,
                    fit,
                    p.fit_w as i32,
                    p.fit_h as i32,
                    &p.fit_rgba,
                    (0, 0, p.fit_w as i32, p.fit_h as i32),
                    (radius - 3).max(4),
                    255,
                );
            }
        }

        // Subtle inner rim for crisp Apple-like card separation
        let rim = if dark { Color::rgba(255, 255, 255, 24) } else { Color::rgba(0, 0, 0, 22) };
        stroke_rounded_rect(canvas, card.x, card.y, card.w, card.h, radius, rim);

        // Register photo click first (lower z-order than floating badge)
        self.hit(card, HitAction::OpenPhoto(idx));

        // Video or format pill on top-left
        if p.is_video {
            let vw = measure_text("VIDEO", FontStyle::Ui12).0 + 12;
            fill_rounded_rect(canvas, card.x + 8, card.y + 8, vw, 18, 6, Color::rgba(15, 23, 42, 195));
            draw_text(canvas, card.x + 14, card.y + 10, "VIDEO", FontStyle::Ui12, Color::WHITE);
        } else if self.density == TileDensity::Large {
            let fw = measure_text(p.format_label, FontStyle::Ui12).0 + 10;
            fill_rounded_rect(canvas, card.x + 8, card.y + 8, fw, 18, 6, Color::rgba(12, 14, 20, 155));
            draw_text(canvas, card.x + 13, card.y + 10, p.format_label, FontStyle::Ui12, Color::rgb(235, 238, 245));
        }

        // Floating glass favorite button on top-right
        let is_fav = self.favs.contains(&p.path);
        let fav_r = Rect::new(card.right() - 28, card.y + 7, 21, 21);
        let fav_bg = if is_fav { Color::rgba(244, 63, 94, 215) } else { Color::rgba(15, 18, 25, 130) };
        fill_circle_aa(canvas, fav_r.x + 10, fav_r.y + 10, 10, fav_bg);
        draw_heart(
            canvas,
            fav_r.x + 10,
            fav_r.y + 10,
            10,
            is_fav,
            if is_fav { Color::WHITE } else { Color::rgba(255, 255, 255, 210) },
        );
        self.hit(fav_r, HitAction::ToggleFav(idx));

        // Subtle dark gradient scrim at bottom for Medium / Large tiles
        if show_label {
            let scrim_h = 26;
            let sy = card.bottom() - scrim_h;
            let scrim_col = Color::rgba(8, 10, 14, 155);
            let inner_r = radius.saturating_sub(2);
            canvas.push_clip(Rect::new(card.x + 1, sy, card.w - 2, scrim_h - 1));
            fill_rounded_rect_vgradient(
                canvas,
                card.x + 1,
                card.y + 1,
                card.w - 2,
                card.h - 2,
                inner_r,
                Color::rgba(8, 10, 14, 0),
                scrim_col,
            );
            canvas.pop_clip();
            draw_text_clipped(
                canvas,
                card.x + 9,
                card.bottom() - 20,
                card.w - 18,
                &p.stem,
                FontStyle::Ui12,
                Color::rgba(250, 251, 255, 240),
            );
        }
    }

    fn render_empty_state(&self, canvas: &mut Canvas, vp: Rect, theme: &Theme) {
        let dark = theme.mode == ThemeMode::Dark;
        let cx = vp.x + vp.w / 2;
        let cy = vp.y + vp.h / 2 - 22;

        // Three layered mini Polaroid illustrations (left, right, center)
        let card_bg = if dark { Color::rgb(46, 50, 62) } else { Color::WHITE };
        let frame_c = if dark { Color::rgb(29, 32, 42) } else { Color::rgb(218, 224, 236) };
        let left_c = Rect::new(cx - 72, cy - 66, 58, 66);
        let right_c = Rect::new(cx + 14, cy - 66, 58, 66);
        let front_c = Rect::new(cx - 33, cy - 82, 66, 74);

        for (r, tint) in [
            (left_c, Color::rgb(99, 102, 241)),
            (right_c, Color::rgb(16, 185, 129)),
        ] {
            draw_soft_shadow(canvas, r.x, r.y, r.w, r.h, 8, 8, if dark { 75 } else { 35 });
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, card_bg);
            stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, theme.divider);
            fill_rounded_rect(canvas, r.x + 5, r.y + 5, r.w - 10, r.h - 18, 5, tint.with_alpha(95));
        }

        draw_soft_shadow(canvas, front_c.x, front_c.y, front_c.w, front_c.h, 9, 12, if dark { 95 } else { 42 });
        fill_rounded_rect(canvas, front_c.x, front_c.y, front_c.w, front_c.h, 9, card_bg);
        stroke_rounded_rect(canvas, front_c.x, front_c.y, front_c.w, front_c.h, 9, theme.divider);
        let art = Rect::new(front_c.x + 6, front_c.y + 6, front_c.w - 12, front_c.h - 20);
        fill_rounded_rect_vgradient(
            canvas,
            art.x,
            art.y,
            art.w,
            art.h,
            6,
            Color::rgb(56, 189, 248),
            Color::rgb(37, 99, 235),
        );
        fill_circle_aa(canvas, art.x + 14, art.y + 14, 5, Color::rgb(253, 224, 71));
        fill_rounded_rect(canvas, art.x + 4, art.bottom() - 16, art.w - 8, 13, 3, frame_c);

        let (title, sub, btn_lbl, act) = if !self.search_query.trim().is_empty() {
            (
                "Sin resultados",
                "Ninguna foto coincide con tu búsqueda actual.",
                "Limpiar búsqueda",
                HitAction::ClearSearch,
            )
        } else if self.album == Album::Favorites {
            (
                "Sin favoritos todavía",
                "Pulsa el corazón en cualquier foto para destacarla aquí.",
                "Ver toda la fototeca",
                HitAction::SelectAlbum(Album::All),
            )
        } else {
            (
                "Tu fototeca está vacía",
                "Haz una foto con Cámara o guarda imágenes en ~/Pictures.",
                "Abrir Cámara",
                HitAction::OpenCamera,
            )
        };

        let tw = measure_text(title, FontStyle::Ui14Bold).0;
        draw_text(canvas, cx - tw / 2, cy + 8, title, FontStyle::Ui14Bold, theme.text_primary);
        let sw = measure_text(sub, FontStyle::Ui12).0.min(vp.w - 40);
        draw_text_clipped(canvas, cx - sw / 2, cy + 30, vp.w - 40, sub, FontStyle::Ui12, theme.text_secondary);

        let bw = measure_text(btn_lbl, FontStyle::Ui12).0 + 32;
        let btn = Rect::new(cx - bw / 2, cy + 58, bw, 32);
        fill_rounded_rect(canvas, btn.x, btn.y, btn.w, btn.h, 16, theme.accent);
        draw_text(canvas, btn.x + 16, btn.y + 9, btn_lbl, FontStyle::Ui12, Color::WHITE);
        self.hit(btn, act);
    }

    // ─────────────────────────── Pro Studio Lightbox ───────────────────────────

    fn render_lightbox(&self, canvas: &mut Canvas, rect: Rect, idx: usize, theme: &Theme) {
        let p = &self.photos[idx];
        let dark = theme.mode == ThemeMode::Dark;
        let bg_top = if dark { Color::rgb(13, 15, 21) } else { Color::rgb(22, 24, 30) };
        let bg_bot = if dark { Color::rgb(8, 9, 13) } else { Color::rgb(16, 18, 24) };
        canvas.fill_rect_vgradient(rect.x, rect.y, rect.w, rect.h, bg_top, bg_bot);

        let drawer_w = if self.drawer != RightDrawer::None && rect.w >= 540 { DRAWER_W } else { 0 };
        let visible = self.visible_indices();
        let show_strip = visible.len() > 1 && rect.h >= 340;
        let strip_h = if show_strip { FILMSTRIP_H } else { 0 };
        let vid_bar_h = if p.is_video { 48 } else { 0 };

        let main_w = (rect.w - drawer_w).max(200);
        let stage = Rect::new(
            rect.x + 12,
            rect.y + 62,
            (main_w - 24).max(80),
            (rect.h - 68 - strip_h - vid_bar_h).max(80),
        );

        // Render main stage photo/video frame (full-res or cached studio preview)
        if !p.is_video {
            self.ensure_edit_cache(idx);
        }
        let zoom_pct = ZOOM_STEPS[self.zoom_idx];
        {
            let cache_ref = self.edit_cache.borrow();
            let (img_w, img_h, rgba_slice): (i32, i32, &[u8]) = if p.is_video {
                if let Some(vp) = self.video_player.as_ref().filter(|v| v.entry_idx == idx) {
                    (vp.frame_w.max(1) as i32, vp.frame_h.max(1) as i32, &vp.frame_rgba)
                } else {
                    (p.width.max(1) as i32, p.height.max(1) as i32, &p.rgba)
                }
            } else if self.drawer == RightDrawer::Edit || !self.edit.is_identity() {
                if let Some(ref c) = *cache_ref {
                    (c.out_w as i32, c.out_h as i32, &c.out_rgba)
                } else {
                    (p.width.max(1) as i32, p.height.max(1) as i32, &p.rgba)
                }
            } else {
                (p.width.max(1) as i32, p.height.max(1) as i32, &p.rgba)
            };

            let (base_w, base_h) = fit_dims(img_w, img_h, stage.w, stage.h);
            let draw_w = (base_w * zoom_pct / 100).max(16);
            let draw_h = (base_h * zoom_pct / 100).max(16);
            let (clamped_x, clamped_y) = self.clamp_pan(draw_w, draw_h, stage);
            let dx = stage.x + (stage.w - draw_w) / 2 + clamped_x;
            let dy = stage.y + (stage.h - draw_h) / 2 + clamped_y;

            canvas.push_clip(stage);
            let dst = Rect::new(dx, dy, draw_w, draw_h);
            draw_soft_shadow(canvas, dst.x, dst.y, dst.w, dst.h, 8, 14, 110);
            if self.zoom_idx == 0 {
                blit_rgba_rounded(canvas, dst, img_w, img_h, rgba_slice, (0, 0, img_w, img_h), 6, 255);
            } else {
                canvas.blit_rgba_scaled(dst.x, dst.y, dst.w, dst.h, img_w, img_h, rgba_slice, (0, 0, img_w, img_h), 255);
            }
            canvas.pop_clip();
        }
        self.hit(stage, HitAction::StagePanArea);

        // Floating frosted prev/next chevrons on stage sides
        if visible.len() > 1 {
            let cy = stage.y + stage.h / 2;
            let prev_r = Rect::new(stage.x + 8, cy - 18, 36, 36);
            let next_r = Rect::new(stage.right() - 44, cy - 18, 36, 36);
            canvas.blur_rect_fast(prev_r.x, prev_r.y, prev_r.w, prev_r.h);
            fill_circle_aa(canvas, prev_r.x + 18, prev_r.y + 18, 17, Color::rgba(28, 32, 42, 165));
            stroke_circle_subpixel(canvas, (prev_r.x + 18) * 16 + 8, (prev_r.y + 18) * 16 + 8, 17 * 16, 8, Color::rgba(255, 255, 255, 36));
            draw_chevron(canvas, prev_r.x + 17, prev_r.y + 18, 14, false, Color::WHITE);
            self.hit(prev_r, HitAction::PrevPhoto);

            canvas.blur_rect_fast(next_r.x, next_r.y, next_r.w, next_r.h);
            fill_circle_aa(canvas, next_r.x + 18, next_r.y + 18, 17, Color::rgba(28, 32, 42, 165));
            stroke_circle_subpixel(canvas, (next_r.x + 18) * 16 + 8, (next_r.y + 18) * 16 + 8, 17 * 16, 8, Color::rgba(255, 255, 255, 36));
            draw_chevron(canvas, next_r.x + 19, next_r.y + 18, 14, true, Color::WHITE);
            self.hit(next_r, HitAction::NextPhoto);
        }

        // Floating frosted zoom pill at bottom-right of stage
        let zp = Rect::new(stage.right() - 124, stage.bottom() - 36, 114, 28);
        canvas.blur_rect_fast(zp.x, zp.y, zp.w, zp.h);
        fill_rounded_rect(canvas, zp.x, zp.y, zp.w, zp.h, 14, Color::rgba(24, 27, 36, 185));
        stroke_rounded_rect(canvas, zp.x, zp.y, zp.w, zp.h, 14, Color::rgba(255, 255, 255, 34));
        let z_out = Rect::new(zp.x + 2, zp.y + 2, 28, 24);
        let z_rst = Rect::new(zp.x + 32, zp.y + 2, 50, 24);
        let z_in = Rect::new(zp.x + 84, zp.y + 2, 28, 24);
        draw_line_aa(canvas, z_out.x + 9, z_out.y + 12, z_out.x + 19, z_out.y + 12, 20, Color::WHITE);
        let ztxt = format!("{}%", zoom_pct);
        let zw = measure_text(&ztxt, FontStyle::Ui12).0;
        draw_text(canvas, z_rst.x + (z_rst.w - zw) / 2, z_rst.y + 5, &ztxt, FontStyle::Ui12, Color::rgb(232, 236, 244));
        draw_line_aa(canvas, z_in.x + 9, z_in.y + 12, z_in.x + 19, z_in.y + 12, 20, Color::WHITE);
        draw_line_aa(canvas, z_in.x + 14, z_in.y + 7, z_in.x + 14, z_in.y + 17, 20, Color::WHITE);
        self.hit(z_out, HitAction::ZoomOut);
        self.hit(z_rst, HitAction::ZoomReset);
        self.hit(z_in, HitAction::ZoomIn);

        // Floating Frosted Glass Top Bar
        let bar = Rect::new(rect.x + 12, rect.y + 10, (main_w - 24).max(180), 44);
        draw_soft_shadow(canvas, bar.x, bar.y, bar.w, bar.h, 12, 10, 80);
        canvas.blur_rect_fast(bar.x, bar.y, bar.w, bar.h);
        fill_rounded_rect(canvas, bar.x, bar.y, bar.w, bar.h, 12, Color::rgba(26, 29, 38, 185));
        stroke_rounded_rect(canvas, bar.x, bar.y, bar.w, bar.h, 12, Color::rgba(255, 255, 255, 32));

        let back_r = Rect::new(bar.x + 7, bar.y + 7, 88, 30);
        fill_rounded_rect(canvas, back_r.x, back_r.y, back_r.w, back_r.h, 8, Color::rgba(255, 255, 255, 20));
        draw_chevron(canvas, back_r.x + 14, back_r.y + 15, 11, false, Color::WHITE);
        draw_text(canvas, back_r.x + 24, back_r.y + 8, "Fototeca", FontStyle::Ui12, Color::WHITE);
        self.hit(back_r, HitAction::ExitLightbox);

        // Right icon controls inside top bar
        let mut bx = bar.right() - 7;
        let del_w = if self.confirm_delete { 74 } else { 30 };
        let del_r = Rect::new(bx - del_w, bar.y + 7, del_w, 30);
        let del_bg = if self.confirm_delete { Color::rgb(239, 68, 68) } else { Color::rgba(255, 255, 255, 16) };
        fill_rounded_rect(canvas, del_r.x, del_r.y, del_r.w, del_r.h, 8, del_bg);
        if self.confirm_delete {
            let dw = measure_text("¿Borrar?", FontStyle::Ui12).0;
            draw_text(canvas, del_r.x + (del_r.w - dw) / 2, del_r.y + 8, "¿Borrar?", FontStyle::Ui12, Color::WHITE);
        } else {
            draw_trash_glyph(canvas, del_r.x + 15, del_r.y + 15, Color::rgb(248, 113, 113));
        }
        self.hit(del_r, HitAction::DeleteClick);
        bx = del_r.x - 6;

        let sl_r = Rect::new(bx - 30, bar.y + 7, 30, 30);
        fill_rounded_rect(
            canvas,
            sl_r.x,
            sl_r.y,
            sl_r.w,
            sl_r.h,
            8,
            if self.slideshow { theme.accent } else { Color::rgba(255, 255, 255, 16) },
        );
        if self.slideshow {
            draw_pause(canvas, sl_r.x + 15, sl_r.y + 15, 11, Color::WHITE);
        } else {
            draw_play(canvas, sl_r.x + 15, sl_r.y + 15, 11, Color::WHITE);
        }
        self.hit(sl_r, HitAction::ToggleSlideshow);
        bx = sl_r.x - 6;

        if !p.is_video {
            let wp_r = Rect::new(bx - 30, bar.y + 7, 30, 30);
            fill_rounded_rect(canvas, wp_r.x, wp_r.y, wp_r.w, wp_r.h, 8, Color::rgba(255, 255, 255, 16));
            draw_monitor_glyph(canvas, wp_r.x + 15, wp_r.y + 15, Color::WHITE);
            self.hit(wp_r, HitAction::SetWallpaper);
            bx = wp_r.x - 6;

            let rot_r = Rect::new(bx - 30, bar.y + 7, 30, 30);
            fill_rounded_rect(canvas, rot_r.x, rot_r.y, rot_r.w, rot_r.h, 8, Color::rgba(255, 255, 255, 16));
            draw_repeat(canvas, rot_r.x + 15, rot_r.y + 15, 12, Color::WHITE);
            self.hit(rot_r, HitAction::RotateRight);
            bx = rot_r.x - 6;
        }

        let info_r = Rect::new(bx - 30, bar.y + 7, 30, 30);
        fill_rounded_rect(
            canvas,
            info_r.x,
            info_r.y,
            info_r.w,
            info_r.h,
            8,
            if self.drawer == RightDrawer::Info { theme.accent } else { Color::rgba(255, 255, 255, 16) },
        );
        draw_info_glyph(canvas, info_r.x + 15, info_r.y + 15, Color::WHITE);
        self.hit(info_r, HitAction::ToggleDrawer(RightDrawer::Info));
        bx = info_r.x - 6;

        if !p.is_video {
            let edit_r = Rect::new(bx - 30, bar.y + 7, 30, 30);
            fill_rounded_rect(
                canvas,
                edit_r.x,
                edit_r.y,
                edit_r.w,
                edit_r.h,
                8,
                if self.drawer == RightDrawer::Edit { theme.accent } else { Color::rgba(255, 255, 255, 16) },
            );
            draw_sliders_glyph(canvas, edit_r.x + 15, edit_r.y + 15, Color::WHITE);
            self.hit(edit_r, HitAction::ToggleDrawer(RightDrawer::Edit));
            bx = edit_r.x - 6;
        }

        let fav_on = self.favs.contains(&p.path);
        let fav_r = Rect::new(bx - 30, bar.y + 7, 30, 30);
        fill_rounded_rect(
            canvas,
            fav_r.x,
            fav_r.y,
            fav_r.w,
            fav_r.h,
            8,
            if fav_on { Color::rgb(244, 63, 94) } else { Color::rgba(255, 255, 255, 16) },
        );
        draw_heart(canvas, fav_r.x + 15, fav_r.y + 15, 13, fav_on, Color::WHITE);
        self.hit(fav_r, HitAction::LightboxToggleFav);
        bx = fav_r.x - 10;

        // Title + dimensions pill in center of bar
        let tx = back_r.right() + 12;
        let max_tw = (bx - tx).max(20);
        if max_tw > 60 {
            draw_text_clipped(canvas, tx, bar.y + 7, max_tw, &p.stem, FontStyle::Ui14Bold, Color::WHITE);
            let meta = if p.is_video {
                format!("{}x{} · {} f · {} · {}", p.width, p.height, p.frame_count, p.format_label, fmt_size(p.file_size))
            } else {
                format!("{}x{} · {} · {}", p.width, p.height, p.format_label, fmt_size(p.file_size))
            };
            draw_text_clipped(canvas, tx, bar.y + 24, max_tw, &meta, FontStyle::Ui12, Color::rgb(172, 180, 198));
        }

        if p.is_video {
            let bot = Rect::new(rect.x + 12, rect.bottom() - strip_h - 46, (main_w - 24).max(160), 40);
            draw_soft_shadow(canvas, bot.x, bot.y, bot.w, bot.h, 11, 8, 70);
            canvas.blur_rect_fast(bot.x, bot.y, bot.w, bot.h);
            fill_rounded_rect(canvas, bot.x, bot.y, bot.w, bot.h, 11, Color::rgba(22, 25, 34, 200));
            stroke_rounded_rect(canvas, bot.x, bot.y, bot.w, bot.h, 11, Color::rgba(255, 255, 255, 30));

            let (playing, cur_f, tot_f) = if let Some(vp) = self.video_player.as_ref().filter(|v| v.entry_idx == idx) {
                (vp.playing, vp.cur_frame, vp.frames.len().max(1))
            } else {
                (false, 0, p.frame_count.max(1))
            };
            let play_r = Rect::new(bot.x + 8, bot.y + 6, 86, 28);
            fill_rounded_rect(canvas, play_r.x, play_r.y, play_r.w, play_r.h, 7, theme.accent);
            let plbl = if playing { "Pausar" } else { "Reproducir" };
            let plw = measure_text(plbl, FontStyle::Ui12).0;
            draw_text(canvas, play_r.x + (play_r.w - plw) / 2, play_r.y + 7, plbl, FontStyle::Ui12, Color::WHITE);
            self.hit(play_r, HitAction::VideoTogglePlay);

            let bar_r = Rect::new(play_r.right() + 14, bot.y + 16, (bot.w - 186).max(40), 8);
            fill_rounded_rect(canvas, bar_r.x, bar_r.y, bar_r.w, bar_r.h, 4, Color::rgba(255, 255, 255, 38));
            let denom = tot_f.saturating_sub(1).max(1) as i32;
            let fill_w = if tot_f <= 1 { bar_r.w } else { ((cur_f as i32) * bar_r.w) / denom };
            if fill_w > 2 {
                fill_rounded_rect(canvas, bar_r.x, bar_r.y, fill_w.min(bar_r.w), bar_r.h, 4, theme.accent);
            }
            let kx = bar_r.x + fill_w.clamp(0, (bar_r.w).max(0));
            fill_circle_aa(canvas, kx, bar_r.y + 4, 6, Color::WHITE);
            self.hit(Rect::new(bar_r.x, bot.y + 4, bar_r.w, 32), HitAction::VideoScrub(bar_r));

            let cnt_s = format!("{}/{}", (cur_f + 1).min(tot_f), tot_f);
            draw_text(canvas, bar_r.right() + 12, bot.y + 13, &cnt_s, FontStyle::Ui12, Color::rgb(220, 226, 238));
        }

        // Bottom Interactive Filmstrip Scrubber
        if show_strip {
            let strip = Rect::new(rect.x + 12, rect.bottom() - FILMSTRIP_H, (main_w - 24).max(160), FILMSTRIP_H - 8);
            self.render_filmstrip(canvas, strip, &visible, idx, theme);
        }

        // Slide-out right drawer (Inspector or Studio Editor)
        if drawer_w > 0 {
            let dr = Rect::new(rect.right() - drawer_w, rect.y, drawer_w, rect.h);
            match self.drawer {
                RightDrawer::Info => self.render_info_drawer(canvas, dr, p, theme),
                RightDrawer::Edit => self.render_edit_drawer(canvas, dr, theme),
                RightDrawer::None => {}
            }
        }
    }

    fn render_filmstrip(&self, canvas: &mut Canvas, strip: Rect, visible: &[usize], sel_idx: usize, theme: &Theme) {
        canvas.blur_rect_fast(strip.x, strip.y, strip.w, strip.h);
        fill_rounded_rect(canvas, strip.x, strip.y, strip.w, strip.h, 12, Color::rgba(22, 25, 34, 190));
        stroke_rounded_rect(canvas, strip.x, strip.y, strip.w, strip.h, 12, Color::rgba(255, 255, 255, 28));

        let pos = visible.iter().position(|&x| x == sel_idx).unwrap_or(0);
        let item_w = 40;
        let item_h = 40;
        let gap = 6;
        let max_slots = ((strip.w - 24) / (item_w + gap)).max(1) as usize;
        let half = max_slots / 2;
        let start = pos.saturating_sub(half).min(visible.len().saturating_sub(max_slots));
        let end = (start + max_slots).min(visible.len());
        let count = (end - start) as i32;
        let total_w = count * item_w + (count - 1).max(0) * gap + 12;
        let mut x = strip.x + (strip.w - total_w) / 2;

        canvas.push_clip(strip);
        for &photo_i in &visible[start..end] {
            let p = &self.photos[photo_i];
            let active = photo_i == sel_idx;
            if active {
                x += 4;
            }
            let tr = Rect::new(x, strip.y + (strip.h - item_h) / 2, item_w, item_h);
            blit_rgba_rounded(
                canvas,
                tr,
                p.sq_w as i32,
                p.sq_h as i32,
                &p.sq_rgba,
                (0, 0, p.sq_w as i32, p.sq_h as i32),
                6,
                if active { 255 } else { 180 },
            );
            if active {
                stroke_rounded_rect(canvas, tr.x - 1, tr.y - 1, tr.w + 2, tr.h + 2, 7, theme.accent);
                stroke_rounded_rect(canvas, tr.x, tr.y, tr.w, tr.h, 6, Color::WHITE);
                x += 4;
            }
            self.hit(tr, HitAction::OpenPhoto(photo_i));
            x += item_w + gap;
        }
        canvas.pop_clip();
    }

    fn render_info_drawer(&self, canvas: &mut Canvas, dr: Rect, p: &PhotoEntry, theme: &Theme) {
        canvas.blur_rect_fast(dr.x, dr.y, dr.w, dr.h);
        fill_rounded_rect(canvas, dr.x, dr.y, dr.w, dr.h, 0, Color::rgba(24, 27, 36, 238));
        canvas.fill_rect(dr.x, dr.y, 1, dr.h, Color::rgba(255, 255, 255, 28));

        let mut y = dr.y + 14;
        let px = dr.x + 14;
        let pw = dr.w - 28;
        draw_text(canvas, px, y, "Inspector", FontStyle::Ui14Bold, Color::WHITE);
        y += 26;

        draw_text_clipped(canvas, px, y, pw, &p.name, FontStyle::Ui12, Color::rgb(232, 236, 245));
        y += 18;
        let badge_w = measure_text(p.folder_label, FontStyle::Ui12).0 + 14;
        fill_rounded_rect(canvas, px, y, badge_w, 18, 6, theme.accent.with_alpha(55));
        draw_text(canvas, px + 7, y + 2, p.folder_label, FontStyle::Ui12, theme.accent);
        y += 28;

        // 2x2 spec cards
        let cw = (pw - 8) / 2;
        let mp_tenth = ((p.width as u64 * p.height as u64) + 50_000) / 100_000;
        let mp_str = format!("{}.{} MP", mp_tenth / 10, mp_tenth % 10);
        let res_str = format!("{}×{}", p.width, p.height);
        let second_spec = if p.is_video {
            ("Fotogramas", format!("{}", p.frame_count))
        } else {
            ("Megapíxeles", mp_str)
        };
        let specs = [
            ("Resolución", res_str),
            second_spec,
            ("Tamaño", fmt_size(p.file_size)),
            ("Formato", String::from(p.format_label)),
        ];
        for (i, (k, v)) in specs.iter().enumerate() {
            let cx = px + (i as i32 % 2) * (cw + 8);
            let cy = y + (i as i32 / 2) * 48;
            let sr = Rect::new(cx, cy, cw, 42);
            fill_rounded_rect(canvas, sr.x, sr.y, sr.w, sr.h, 8, Color::rgba(255, 255, 255, 14));
            draw_text_clipped(canvas, sr.x + 8, sr.y + 6, sr.w - 16, k, FontStyle::Ui12, Color::rgb(154, 162, 180));
            draw_text_clipped(canvas, sr.x + 8, sr.y + 22, sr.w - 16, v, FontStyle::Ui12, Color::WHITE);
        }
        y += 104;

        // Luminance Histogram
        draw_text(canvas, px, y, "HISTOGRAMA DE LUZ", FontStyle::Ui12, Color::rgb(154, 162, 180));
        y += 18;
        let hist_r = Rect::new(px, y, pw, 62);
        fill_rounded_rect(canvas, hist_r.x, hist_r.y, hist_r.w, hist_r.h, 9, Color::rgba(0, 0, 0, 95));
        stroke_rounded_rect(canvas, hist_r.x, hist_r.y, hist_r.w, hist_r.h, 9, Color::rgba(255, 255, 255, 22));
        let bar_area_w = hist_r.w - 12;
        let bar_w = (bar_area_w / 48).max(2);
        for (bi, &val) in p.histogram.iter().enumerate() {
            let bx = hist_r.x + 6 + (bi as i32 * bar_area_w) / 48;
            let bh = ((val as i32 * (hist_r.h - 14)) / 255).max(1);
            let tone = (120 + (bi as i32 * 130) / 48) as u8;
            canvas.fill_rect(bx, hist_r.bottom() - 6 - bh, bar_w.max(1), bh, Color::rgb(tone, tone.saturating_add(6), 245));
        }
        y += 76;

        // Dominant Color Palette Swatches
        draw_text(canvas, px, y, "PALETA DOMINANTE", FontStyle::Ui12, Color::rgb(154, 162, 180));
        y += 20;
        let step = (pw - 24) / 4;
        for (i, &col) in p.palette.iter().enumerate() {
            let sx = px + 14 + i as i32 * step;
            fill_circle_aa(canvas, sx, y + 12, 13, col);
            stroke_circle_subpixel(canvas, sx * 16 + 8, (y + 12) * 16 + 8, 13 * 16, 8, Color::rgba(255, 255, 255, 90));
        }
        y += 40;

        // Quick action buttons
        if y + 72 <= dr.bottom() - 12 {
            let mut next_y = y;
            if !p.is_video {
                let wp_btn = Rect::new(px, next_y, pw, 30);
                fill_rounded_rect(canvas, wp_btn.x, wp_btn.y, wp_btn.w, wp_btn.h, 8, theme.accent);
                let wl = "Usar como fondo de pantalla";
                let ww = measure_text(wl, FontStyle::Ui12).0.min(pw - 16);
                draw_text_clipped(canvas, wp_btn.x + (wp_btn.w - ww) / 2, wp_btn.y + 8, pw - 12, wl, FontStyle::Ui12, Color::WHITE);
                self.hit(wp_btn, HitAction::SetWallpaper);
                next_y += 38;
            }

            let exp_btn = Rect::new(px, next_y, pw, 30);
            fill_rounded_rect(canvas, exp_btn.x, exp_btn.y, exp_btn.w, exp_btn.h, 8, Color::rgba(255, 255, 255, 18));
            let el = "Mostrar en Explorador";
            let ew = measure_text(el, FontStyle::Ui12).0.min(pw - 16);
            draw_text_clipped(canvas, exp_btn.x + (exp_btn.w - ew) / 2, exp_btn.y + 8, pw - 12, el, FontStyle::Ui12, Color::WHITE);
            self.hit(exp_btn, HitAction::RevealInExplorer);
        }
    }

    fn render_edit_drawer(&self, canvas: &mut Canvas, dr: Rect, theme: &Theme) {
        canvas.blur_rect_fast(dr.x, dr.y, dr.w, dr.h);
        fill_rounded_rect(canvas, dr.x, dr.y, dr.w, dr.h, 0, Color::rgba(24, 27, 36, 240));
        canvas.fill_rect(dr.x, dr.y, 1, dr.h, Color::rgba(255, 255, 255, 28));

        let mut y = dr.y + 14;
        let px = dr.x + 14;
        let pw = dr.w - 28;
        draw_text(canvas, px, y, "Estudio de edición", FontStyle::Ui14Bold, Color::WHITE);
        y += 26;

        // 2x3 Filter Preset Grid
        draw_text(canvas, px, y, "FILTROS", FontStyle::Ui12, Color::rgb(154, 162, 180));
        y += 18;
        let bw = (pw - 12) / 3;
        let act_preset = self.edit.active_preset();
        for (i, &preset) in FilterPreset::ALL.iter().enumerate() {
            let col = i as i32 % 3;
            let row = i as i32 / 3;
            let pr = Rect::new(px + col * (bw + 6), y + row * 29, bw, 24);
            let on = act_preset == preset;
            fill_rounded_rect(
                canvas,
                pr.x,
                pr.y,
                pr.w,
                pr.h,
                7,
                if on { theme.accent } else { Color::rgba(255, 255, 255, 16) },
            );
            let lbl = preset.label();
            let lw = measure_text(lbl, FontStyle::Ui12).0.min(pr.w - 8);
            draw_text_clipped(canvas, pr.x + (pr.w - lw) / 2, pr.y + 5, pr.w - 6, lbl, FontStyle::Ui12, Color::WHITE);
            self.hit(pr, HitAction::SelectPreset(preset));
        }
        y += 66;

        // 4 Sliders
        draw_text(canvas, px, y, "AJUSTES", FontStyle::Ui12, Color::rgb(154, 162, 180));
        y += 18;
        let sliders = [
            (SliderKind::Brightness, "Brillo", self.edit.brightness),
            (SliderKind::Contrast, "Contraste", self.edit.contrast),
            (SliderKind::Saturation, "Saturación", self.edit.saturation),
            (SliderKind::Warmth, "Calidez", self.edit.warmth),
        ];
        for (kind, lbl, val) in sliders {
            draw_text(canvas, px, y, lbl, FontStyle::Ui12, Color::rgb(225, 230, 240));
            let vs = if val > 0 { format!("+{}", val) } else { format!("{}", val) };
            let vw = measure_text(&vs, FontStyle::Ui12).0;
            draw_text(canvas, px + pw - vw, y, &vs, FontStyle::Ui12, if val != 0 { theme.accent } else { Color::rgb(148, 156, 174) });
            let track = Rect::new(px, y + 17, pw, 14);
            let bar_y = track.y + 5;
            fill_rounded_rect(canvas, track.x, bar_y, track.w, 4, 2, Color::rgba(255, 255, 255, 32));
            let mid_x = track.x + track.w / 2;
            canvas.fill_rect(mid_x, bar_y - 2, 1, 8, Color::rgba(255, 255, 255, 75));
            let kx = track.x + ((val.clamp(-100, 100) + 100) * track.w) / 200;
            if kx >= mid_x {
                fill_rounded_rect(canvas, mid_x, bar_y, (kx - mid_x).max(2), 4, 2, theme.accent);
            } else {
                fill_rounded_rect(canvas, kx, bar_y, (mid_x - kx).max(2), 4, 2, theme.accent);
            }
            fill_circle_aa(canvas, kx.clamp(track.x + 6, (track.right() - 6).max(track.x + 6)), bar_y + 2, 6, Color::WHITE);
            self.hit(track, HitAction::SliderStart { kind, track });
            y += 38;
        }

        // Rotate + Flip transform pills
        let half_w = (pw - 8) / 2;
        let rot_b = Rect::new(px, y + 2, half_w, 26);
        let flip_b = Rect::new(px + half_w + 8, y + 2, half_w, 26);
        fill_rounded_rect(canvas, rot_b.x, rot_b.y, rot_b.w, rot_b.h, 7, Color::rgba(255, 255, 255, 18));
        draw_text(canvas, rot_b.x + 14, rot_b.y + 6, "Rotar 90°", FontStyle::Ui12, Color::WHITE);
        self.hit(rot_b, HitAction::RotateRight);

        fill_rounded_rect(
            canvas,
            flip_b.x,
            flip_b.y,
            flip_b.w,
            flip_b.h,
            7,
            if self.edit.flip_h { theme.accent } else { Color::rgba(255, 255, 255, 18) },
        );
        draw_text(canvas, flip_b.x + 16, flip_b.y + 6, "Voltear H", FontStyle::Ui12, Color::WHITE);
        self.hit(flip_b, HitAction::FlipHoriz);

        // Bottom Reset + Save Copy buttons
        let bot_y = dr.bottom() - 42;
        let rst_b = Rect::new(px, bot_y, 92, 30);
        fill_rounded_rect(canvas, rst_b.x, rst_b.y, rst_b.w, rst_b.h, 8, Color::rgba(255, 255, 255, 18));
        let rl = "Restablecer";
        let rw = measure_text(rl, FontStyle::Ui12).0;
        draw_text(canvas, rst_b.x + (rst_b.w - rw) / 2, rst_b.y + 8, rl, FontStyle::Ui12, Color::WHITE);
        self.hit(rst_b, HitAction::ResetEdit);

        let save_b = Rect::new(rst_b.right() + 8, bot_y, (pw - 100).max(80), 30);
        fill_rounded_rect(canvas, save_b.x, save_b.y, save_b.w, save_b.h, 8, theme.accent);
        let sl = "Guardar copia";
        let sw = measure_text(sl, FontStyle::Ui12).0.min(save_b.w - 8);
        draw_text_clipped(canvas, save_b.x + (save_b.w - sw) / 2, save_b.y + 8, save_b.w - 6, sl, FontStyle::Ui12, Color::WHITE);
        self.hit(save_b, HitAction::SaveEditCopy);
    }

    fn draw_pill_icon_btn(&self, canvas: &mut Canvas, r: Rect, active: bool, theme: &Theme) {
        let dark = theme.mode == ThemeMode::Dark;
        let bg = if active {
            theme.accent
        } else if dark {
            Color::rgba(255, 255, 255, 16)
        } else {
            Color::rgba(0, 0, 0, 12)
        };
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, bg);
    }

    fn ensure_edit_cache(&self, idx: usize) {
        let p = &self.photos[idx];
        let mut cache_ref = self.edit_cache.borrow_mut();
        let need_base = cache_ref.as_ref().map_or(true, |c| c.photo_idx != idx);
        if need_base {
            let (bw, bh, brgba) = build_fit_thumb(&p.rgba, p.width, p.height, 640);
            let (ow, oh, orgba) = apply_edits(&brgba, bw, bh, self.edit);
            *cache_ref = Some(EditPreviewCache {
                photo_idx: idx,
                base_w: bw,
                base_h: bh,
                base_rgba: brgba,
                last_params: self.edit,
                out_w: ow,
                out_h: oh,
                out_rgba: orgba,
            });
            return;
        }
        if let Some(ref mut c) = *cache_ref {
            if c.last_params != self.edit {
                let (ow, oh, orgba) = apply_edits(&c.base_rgba, c.base_w, c.base_h, self.edit);
                c.last_params = self.edit;
                c.out_w = ow;
                c.out_h = oh;
                c.out_rgba = orgba;
            }
        }
    }

    fn clamp_pan(&self, draw_w: i32, draw_h: i32, stage: Rect) -> (i32, i32) {
        let max_px = ((draw_w - stage.w) / 2).max(0);
        let max_py = ((draw_h - stage.h) / 2).max(0);
        (self.pan_x.clamp(-max_px, (max_px).max(-max_px)), self.pan_y.clamp(-max_py, (max_py).max(-max_py)))
    }

    fn step_photo(&mut self, dir: i32) {
        let vis = self.visible_indices();
        if vis.is_empty() {
            return;
        }
        let pos = self
            .selected
            .and_then(|s| vis.iter().position(|&v| v == s))
            .unwrap_or(0) as i32;
        let len = vis.len() as i32;
        let next_pos = ((pos + dir) % len + len) % len;
        self.select_photo(vis[next_pos as usize]);
    }

    fn set_slider_from_x(&mut self, kind: SliderKind, track: Rect, mx: i32) {
        let v = (((mx - track.x) * 200) / track.w.max(1) - 100).clamp(-100, 100);
        let snapped = if v.abs() <= 4 { 0 } else { v };
        match kind {
            SliderKind::Brightness => self.edit.brightness = snapped,
            SliderKind::Contrast => self.edit.contrast = snapped,
            SliderKind::Saturation => self.edit.saturation = snapped,
            SliderKind::Warmth => self.edit.warmth = snapped,
        }
    }

    fn save_edited_copy(&mut self, idx: usize) {
        if self.edit.is_identity() {
            self.set_toast("Aplica un ajuste o filtro antes de guardar");
            return;
        }
        let stem = self.photos[idx].stem.clone();
        let (nw, nh, out_rgba) = apply_edits(&self.photos[idx].rgba, self.photos[idx].width, self.photos[idx].height, self.edit);
        let png = encode_png_rgba(nw, nh, &out_rgba);
        let _ = fs::mkdir(PIC_DIR);
        let mut target = format!("{}/{}_edit.png", PIC_DIR, stem);
        let mut n = 2u32;
        while fs::exists(&target) && n < 99 {
            target = format!("{}/{}_edit{}.png", PIC_DIR, stem, n);
            n += 1;
        }
        if fs::write_file(&target, &png).is_ok() {
            persist::mark_dirty();
            self.album = Album::All;
            self.refresh();
            if let Some(new_idx) = self.photos.iter().position(|p| p.path == target) {
                self.select_photo(new_idx);
            }
            self.set_toast("Copia editada guardada en Imágenes");
        } else {
            self.set_toast("No se pudo guardar la copia");
        }
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        let targets: Vec<(Rect, HitAction)> = self.hits.borrow().iter().map(|h| (h.rect, h.action.clone())).collect();
        for (r, act) in targets.into_iter().rev() {
            if !r.contains(mx, my) {
                continue;
            }
            if !matches!(act, HitAction::FocusSearch | HitAction::ClearSearch) {
                self.search_focused = false;
            }
            match act {
                HitAction::FocusSearch => {
                    self.search_focused = true;
                    return AppAction::None;
                }
                HitAction::ClearSearch => {
                    self.search_query.clear();
                    self.scroll_y = 0;
                    return AppAction::None;
                }
                HitAction::ToggleSidebar => {
                    self.sidebar_open = !self.sidebar_open;
                    return AppAction::None;
                }
                HitAction::SelectAlbum(alb) => {
                    self.album = alb;
                    self.scroll_y = 0;
                    return AppAction::None;
                }
                HitAction::SetDensity(d) => {
                    self.density = d;
                    self.scroll_y = 0;
                    return AppAction::None;
                }
                HitAction::ToggleAspect => {
                    self.aspect = if self.aspect == AspectMode::SquareFill {
                        AspectMode::OriginalFit
                    } else {
                        AspectMode::SquareFill
                    };
                    return AppAction::None;
                }
                HitAction::StartSlideshow => {
                    let vis = self.visible_indices();
                    if let Some(&first) = vis.first() {
                        self.select_photo(first);
                        self.slideshow = true;
                        self.slideshow_last_ms = timer::uptime_ms();
                    }
                    return AppAction::None;
                }
                HitAction::Refresh => {
                    self.refresh();
                    self.set_toast("Fototeca actualizada");
                    return AppAction::None;
                }
                HitAction::OpenCamera => {
                    return AppAction::OpenOrpId(String::from("camera"));
                }
                HitAction::ToggleFav(idx) => {
                    if let Some(p) = self.photos.get(idx) {
                        let path = p.path.clone();
                        if !self.favs.remove(&path) {
                            self.favs.insert(path);
                        }
                        self.save_favs();
                    }
                    return AppAction::None;
                }
                HitAction::OpenPhoto(idx) => {
                    self.search_focused = false;
                    self.select_photo(idx);
                    return AppAction::None;
                }
                HitAction::ExitLightbox => {
                    self.selected = None;
                    self.reset_viewer_transient();
                    return AppAction::None;
                }
                HitAction::LightboxToggleFav => {
                    if let Some(idx) = self.selected {
                        if let Some(p) = self.photos.get(idx) {
                            let path = p.path.clone();
                            let added = if self.favs.remove(&path) {
                                false
                            } else {
                                self.favs.insert(path);
                                true
                            };
                            self.save_favs();
                            self.set_toast(if added { "Añadida a Favoritos" } else { "Quitada de Favoritos" });
                        }
                    }
                    return AppAction::None;
                }
                HitAction::ToggleDrawer(d) => {
                    self.confirm_delete = false;
                    self.drawer = if self.drawer == d { RightDrawer::None } else { d };
                    return AppAction::None;
                }
                HitAction::RotateRight => {
                    self.edit.rot_90 = (self.edit.rot_90 + 1) % 4;
                    return AppAction::None;
                }
                HitAction::FlipHoriz => {
                    self.edit.flip_h = !self.edit.flip_h;
                    return AppAction::None;
                }
                HitAction::SetWallpaper => {
                    if let Some(idx) = self.selected {
                        if let Some(p) = self.photos.get(idx) {
                            let path = p.path.clone();
                            self.set_toast("Fondo de pantalla actualizado");
                            return AppAction::SetWallpaperImage(path);
                        }
                    }
                    return AppAction::None;
                }
                HitAction::ToggleSlideshow => {
                    self.slideshow = !self.slideshow;
                    self.slideshow_last_ms = timer::uptime_ms();
                    return AppAction::None;
                }
                HitAction::DeleteClick => {
                    if !self.confirm_delete {
                        self.confirm_delete = true;
                        return AppAction::None;
                    }
                    if let Some(idx) = self.selected {
                        if let Some(p) = self.photos.get(idx) {
                            let path = p.path.clone();
                            if fs::is_system_path(&path) {
                                self.confirm_delete = false;
                                self.set_toast("Archivo protegido del sistema");
                            } else {
                                let _ = fs::move_to_trash(&path);
                                self.favs.remove(&path);
                                self.save_favs();
                                self.selected = None;
                                self.reset_viewer_transient();
                                self.refresh();
                                self.set_toast("Foto movida a la Papelera");
                            }
                        }
                    }
                    return AppAction::None;
                }
                HitAction::PrevPhoto => {
                    self.step_photo(-1);
                    return AppAction::None;
                }
                HitAction::NextPhoto => {
                    self.step_photo(1);
                    return AppAction::None;
                }
                HitAction::ZoomOut => {
                    if self.zoom_idx > 0 {
                        self.zoom_idx -= 1;
                        if self.zoom_idx == 0 {
                            self.pan_x = 0;
                            self.pan_y = 0;
                        }
                    }
                    return AppAction::None;
                }
                HitAction::ZoomReset => {
                    self.zoom_idx = 0;
                    self.pan_x = 0;
                    self.pan_y = 0;
                    return AppAction::None;
                }
                HitAction::ZoomIn => {
                    if self.zoom_idx + 1 < ZOOM_STEPS.len() {
                        self.zoom_idx += 1;
                    }
                    return AppAction::None;
                }
                HitAction::SelectPreset(preset) => {
                    self.edit.preset = Some(preset);
                    return AppAction::None;
                }
                HitAction::SliderStart { kind, track } => {
                    self.set_slider_from_x(kind, track, mx);
                    self.drag_mode = DragMode::Slider { kind, track };
                    return AppAction::None;
                }
                HitAction::ResetEdit => {
                    self.edit = EditParams::default();
                    return AppAction::None;
                }
                HitAction::SaveEditCopy => {
                    if let Some(idx) = self.selected {
                        self.save_edited_copy(idx);
                    }
                    return AppAction::None;
                }
                HitAction::RevealInExplorer => {
                    if let Some(idx) = self.selected {
                        if let Some(p) = self.photos.get(idx) {
                            return AppAction::OpenExplorerDir(p.dir_path.clone());
                        }
                    }
                    return AppAction::None;
                }
                HitAction::StagePanArea => {
                    self.confirm_delete = false;
                    if self.zoom_idx > 0 {
                        self.drag_mode = DragMode::Pan {
                            start_mx: mx,
                            start_my: my,
                            orig_x: self.pan_x,
                            orig_y: self.pan_y,
                        };
                    }
                    return AppAction::None;
                }
                HitAction::VideoTogglePlay => {
                    if let Some(vp) = self.video_player.as_mut() {
                        vp.playing = !vp.playing;
                        vp.last_advance_ms = timer::uptime_ms();
                    }
                    return AppAction::None;
                }
                HitAction::VideoScrub(bar) => {
                    let tot = self.video_player.as_ref().map(|v| v.frames.len()).unwrap_or(0);
                    if tot > 1 {
                        let rel = (mx - bar.x).clamp(0, (bar.w).max(0)) as usize;
                        let target = (rel * (tot - 1)) / bar.w.max(1) as usize;
                        self.seek_video(target);
                    }
                    self.drag_mode = DragMode::VideoScrub { bar };
                    return AppAction::None;
                }
            }
        }
        self.search_focused = false;
        self.confirm_delete = false;
        let _ = rect;
        AppAction::None
    }

    pub fn on_mouse_drag(&mut self, rect: Rect, mx: i32, my: i32) -> bool {
        match self.drag_mode {
            DragMode::None => false,
            DragMode::Pan { start_mx, start_my, orig_x, orig_y } => {
                if let Some(idx) = self.selected.filter(|&i| i < self.photos.len()) {
                    let p = &self.photos[idx];
                    let drawer_w = if self.drawer != RightDrawer::None && rect.w >= 540 { DRAWER_W } else { 0 };
                    let visible = self.visible_indices();
                    let strip_h = if visible.len() > 1 && rect.h >= 340 { FILMSTRIP_H } else { 0 };
                    let stage = Rect::new(rect.x + 12, rect.y + 62, (rect.w - drawer_w - 24).max(80), (rect.h - 68 - strip_h).max(80));
                    let (bw, bh) = fit_dims(p.width.max(1) as i32, p.height.max(1) as i32, stage.w, stage.h);
                    let z = ZOOM_STEPS[self.zoom_idx];
                    self.pan_x = orig_x + (mx - start_mx);
                    self.pan_y = orig_y + (my - start_my);
                    let (cx, cy) = self.clamp_pan(bw * z / 100, bh * z / 100, stage);
                    self.pan_x = cx;
                    self.pan_y = cy;
                    return true;
                }
                false
            }
            DragMode::Slider { kind, track } => {
                self.set_slider_from_x(kind, track, mx);
                true
            }
            DragMode::VideoScrub { bar } => {
                let tot = self.video_player.as_ref().map(|v| v.frames.len()).unwrap_or(0);
                if tot > 1 {
                    let rel = (mx - bar.x).clamp(0, (bar.w).max(0)) as usize;
                    let target = (rel * (tot - 1)) / bar.w.max(1) as usize;
                    self.seek_video(target);
                    return true;
                }
                false
            }
        }
    }

    pub fn on_mouse_up(&mut self) {
        self.drag_mode = DragMode::None;
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if let Some(idx) = self.selected {
            match key.code {
                KeyCode::Escape => {
                    if self.confirm_delete {
                        self.confirm_delete = false;
                    } else if self.drawer != RightDrawer::None {
                        self.drawer = RightDrawer::None;
                    } else {
                        self.selected = None;
                        self.reset_viewer_transient();
                    }
                }
                KeyCode::Left => {
                    let is_vid = self.photos.get(idx).map(|p| p.is_video).unwrap_or(false);
                    if is_vid {
                        if let Some(vp) = self.video_player.as_mut() {
                            vp.playing = false;
                            let target = if vp.cur_frame == 0 {
                                vp.frames.len().saturating_sub(1)
                            } else {
                                vp.cur_frame - 1
                            };
                            self.seek_video(target);
                        }
                    } else {
                        self.step_photo(-1);
                    }
                }
                KeyCode::Right => {
                    let is_vid = self.photos.get(idx).map(|p| p.is_video).unwrap_or(false);
                    if is_vid {
                        if let Some(vp) = self.video_player.as_mut() {
                            vp.playing = false;
                            let next = vp.cur_frame + 1;
                            self.seek_video(next);
                        }
                    } else {
                        self.step_photo(1);
                    }
                }
                KeyCode::Char('+') | KeyCode::Char('=') => {
                    if self.zoom_idx + 1 < ZOOM_STEPS.len() {
                        self.zoom_idx += 1;
                    }
                }
                KeyCode::Char('-') => {
                    if self.zoom_idx > 0 {
                        self.zoom_idx -= 1;
                        if self.zoom_idx == 0 {
                            self.pan_x = 0;
                            self.pan_y = 0;
                        }
                    }
                }
                KeyCode::Char('0') => {
                    self.zoom_idx = 0;
                    self.pan_x = 0;
                    self.pan_y = 0;
                }
                KeyCode::Char('f') | KeyCode::Char('F') => {
                    if let Some(p) = self.photos.get(idx) {
                        let path = p.path.clone();
                        if !self.favs.remove(&path) {
                            self.favs.insert(path);
                        }
                        self.save_favs();
                    }
                }
                KeyCode::Char('i') | KeyCode::Char('I') => {
                    self.drawer = if self.drawer == RightDrawer::Info { RightDrawer::None } else { RightDrawer::Info };
                }
                KeyCode::Char('e') | KeyCode::Char('E') => {
                    if !self.photos.get(idx).map(|p| p.is_video).unwrap_or(false) {
                        self.drawer = if self.drawer == RightDrawer::Edit { RightDrawer::None } else { RightDrawer::Edit };
                    }
                }
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    if !self.photos.get(idx).map(|p| p.is_video).unwrap_or(false) {
                        self.edit.rot_90 = (self.edit.rot_90 + 1) % 4;
                    }
                }
                KeyCode::Char(' ') => {
                    let is_vid = self.photos.get(idx).map(|p| p.is_video).unwrap_or(false);
                    if is_vid {
                        if let Some(vp) = self.video_player.as_mut() {
                            vp.playing = !vp.playing;
                            vp.last_advance_ms = timer::uptime_ms();
                        }
                    } else {
                        self.slideshow = !self.slideshow;
                        self.slideshow_last_ms = timer::uptime_ms();
                    }
                }
                KeyCode::Delete => {
                    if !self.confirm_delete {
                        self.confirm_delete = true;
                    } else if let Some(p) = self.photos.get(idx) {
                        let path = p.path.clone();
                        if !fs::is_system_path(&path) {
                            let _ = fs::move_to_trash(&path);
                            self.favs.remove(&path);
                            self.save_favs();
                            self.selected = None;
                            self.reset_viewer_transient();
                            self.refresh();
                        }
                    }
                }
                _ => {}
            }
            return AppAction::None;
        }

        // Gallery keyboard shortcuts + search input
        if key.ctrl && matches!(key.code, KeyCode::Char('f') | KeyCode::Char('F')) {
            self.search_focused = true;
            return AppAction::None;
        }
        if self.search_focused {
            match key.code {
                KeyCode::Escape => {
                    if !self.search_query.is_empty() {
                        self.search_query.clear();
                        self.scroll_y = 0;
                    } else {
                        self.search_focused = false;
                    }
                }
                KeyCode::Backspace => {
                    self.search_query.pop();
                    self.scroll_y = 0;
                }
                KeyCode::Enter => {
                    self.search_focused = false;
                }
                KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() && self.search_query.len() < 40 => {
                    self.search_query.push(c);
                    self.scroll_y = 0;
                }
                _ => {}
            }
        }
        AppAction::None
    }
}

// ─────────────────────────── Image Processing & Drawing Helpers ───────────────────────────

fn is_camera_photo(name: &str, path: &str) -> bool {
    name.starts_with("foto_") || name.starts_with("video_") || path.starts_with("/Users/orbyt/Downloads")
}

fn folder_label_for(dir: &str) -> &'static str {
    for &(d, lbl) in &SCAN_DIRS {
        if dir == d {
            return lbl;
        }
    }
    "Imágenes"
}

fn format_from_name(name: &str) -> &'static str {
    let low = name.to_ascii_lowercase();
    if low.ends_with(".avi") {
        "AVI"
    } else if low.ends_with(".png") {
        "PNG"
    } else if low.ends_with(".jpg") || low.ends_with(".jpeg") || low.ends_with(".jfif") {
        "JPEG"
    } else if low.ends_with(".webp") {
        "WEBP"
    } else if low.ends_with(".gif") {
        "GIF"
    } else if low.ends_with(".bmp") {
        "BMP"
    } else {
        "IMG"
    }
}

fn fmt_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{} B", bytes)
    } else if bytes < 1024 * 1024 {
        format!("{} KB", (bytes + 512) / 1024)
    } else {
        let tenths = (bytes * 10 + (1024 * 512)) / (1024 * 1024);
        format!("{}.{} MB", tenths / 10, tenths % 10)
    }
}

fn fit_dims(iw: i32, ih: i32, max_w: i32, max_h: i32) -> (i32, i32) {
    let iw = iw.max(1) as i64;
    let ih = ih.max(1) as i64;
    let mw = max_w.max(1) as i64;
    let mh = max_h.max(1) as i64;
    if iw * mh > ih * mw {
        let fw = mw;
        let fh = ((fw * ih) / iw).max(1).min(mh);
        (fw as i32, fh as i32)
    } else {
        let fh = mh;
        let fw = ((fh * iw) / ih).max(1).min(mw);
        (fw as i32, fh as i32)
    }
}

fn fit_rect(iw: i32, ih: i32, bounds: Rect) -> Rect {
    let (w, h) = fit_dims(iw, ih, bounds.w, bounds.h);
    Rect::new(bounds.x + (bounds.w - w) / 2, bounds.y + (bounds.h - h) / 2, w, h)
}

/// Center-crops to a square without stretching and downscales smoothly.
fn build_square_thumb(rgba: &[u8], w: u32, h: u32, target: u32) -> (u32, u32, Vec<u8>) {
    if w == 0 || h == 0 || rgba.len() < (w as usize) * (h as usize) * 4 {
        return (1, 1, vec![0, 0, 0, 0]);
    }
    if w == h {
        let out = resize_rgba_area(rgba, w, h, target, target);
        return (target, target, out);
    }
    let side = w.min(h);
    let sx0 = ((w - side) / 2) as usize;
    let sy0 = ((h - side) / 2) as usize;
    let side_u = side as usize;
    let mut crop = vec![0u8; side_u * side_u * 4];
    for row in 0..side_u {
        let src_off = ((sy0 + row) * (w as usize) + sx0) * 4;
        let dst_off = row * side_u * 4;
        crop[dst_off..dst_off + side_u * 4].copy_from_slice(&rgba[src_off..src_off + side_u * 4]);
    }
    let out = resize_rgba_area(&crop, side, side, target, target);
    (target, target, out)
}

/// Downscales preserving the exact original aspect ratio.
fn build_fit_thumb(rgba: &[u8], w: u32, h: u32, max_side: u32) -> (u32, u32, Vec<u8>) {
    if w == 0 || h == 0 || rgba.len() < (w as usize) * (h as usize) * 4 {
        return (1, 1, vec![0, 0, 0, 0]);
    }
    if w <= max_side && h <= max_side {
        let len = (w as usize) * (h as usize) * 4;
        return (w, h, rgba[..len].to_vec());
    }
    let (dw, dh) = if w >= h {
        (max_side, ((h as u64 * max_side as u64) / w as u64).max(1) as u32)
    } else {
        (((w as u64 * max_side as u64) / h as u64).max(1) as u32, max_side)
    };
    (dw, dh, resize_rgba_area(rgba, w, h, dw, dh))
}

fn compute_histogram_and_palette(rgba: &[u8], w: u32, h: u32) -> ([u8; 48], [Color; 5]) {
    let mut bins = [0u32; 48];
    let mut buckets: [(u64, u64, u64, u32); 27] = [(0, 0, 0, 0); 27];
    let total = (w as usize) * (h as usize);
    let step = (total / 900).max(1);
    for idx in (0..total).step_by(step) {
        let off = idx * 4;
        if off + 3 >= rgba.len() {
            break;
        }
        let r = rgba[off] as u32;
        let g = rgba[off + 1] as u32;
        let b = rgba[off + 2] as u32;
        let lum = (r * 77 + g * 150 + b * 29) >> 8;
        let bi = ((lum * 47) / 255).min(47) as usize;
        bins[bi] += 1;

        let qr = (r * 3 / 256).min(2) as usize;
        let qg = (g * 3 / 256).min(2) as usize;
        let qb = (b * 3 / 256).min(2) as usize;
        let bk = &mut buckets[qr * 9 + qg * 3 + qb];
        bk.0 += r as u64;
        bk.1 += g as u64;
        bk.2 += b as u64;
        bk.3 += 1;
    }

    let max_b = *bins.iter().max().unwrap_or(&1).max(&1);
    let mut hist = [0u8; 48];
    for (i, &v) in bins.iter().enumerate() {
        hist[i] = ((v * 255) / max_b).min(255) as u8;
    }

    let mut ranked: Vec<(u32, Color)> = buckets
        .iter()
        .filter(|b| b.3 > 0)
        .map(|b| {
            let c = b.3 as u64;
            (b.3, Color::rgb((b.0 / c) as u8, (b.1 / c) as u8, (b.2 / c) as u8))
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0));

    let mut palette = [Color::rgb(64, 72, 92); 5];
    let mut picked = 0usize;
    for &(_, col) in &ranked {
        if picked >= 5 {
            break;
        }
        let too_close = palette[..picked].iter().any(|c| {
            (c.r as i32 - col.r as i32).abs()
                + (c.g as i32 - col.g as i32).abs()
                + (c.b as i32 - col.b as i32).abs()
                < 58
        });
        if !too_close {
            palette[picked] = col;
            picked += 1;
        }
    }
    if picked < 5 {
        for &(_, col) in &ranked {
            if picked >= 5 {
                break;
            }
            palette[picked] = col;
            picked += 1;
        }
    }
    (hist, palette)
}

fn apply_edits(src: &[u8], w: u32, h: u32, params: EditParams) -> (u32, u32, Vec<u8>) {
    let wu = w as usize;
    let hu = h as usize;
    if wu == 0 || hu == 0 || src.len() < wu * hu * 4 {
        return (w, h, src.to_vec());
    }

    // Preset adjustments layered onto manual sliders (fixed-point integer math).
    let (p_b, p_c, p_s, p_w) = match params.active_preset() {
        FilterPreset::Original => (0, 0, 0, 0),
        FilterPreset::Vivid => (6, 18, 42, 4),
        FilterPreset::Dramatic => (-6, 38, -22, -4),
        FilterPreset::Noir => (2, 34, -100, 0),
        FilterPreset::Warm => (4, 8, 12, 44),
        FilterPreset::Cool => (0, 10, 6, -42),
    };

    let b_add = ((params.brightness + p_b).clamp(-120, 120) * 160) / 100;
    let c_eff = (params.contrast + p_c).clamp(-90, 120);
    let c_mul = 256 + (c_eff * 220) / 100;
    let s_mul = (256 + ((params.saturation + p_s).clamp(-100, 120) * 256) / 100).max(0);
    let warm = ((params.warmth + p_w).clamp(-120, 120) * 42) / 100;

    let rot = params.rot_90 % 4;
    let (nw, nh) = if rot % 2 == 1 { (h, w) } else { (w, h) };
    let nwu = nw as usize;
    let nhu = nh as usize;
    let mut out = vec![0u8; nwu * nhu * 4];

    for sy in 0..hu {
        for sx in 0..wu {
            let soff = (sy * wu + sx) * 4;
            let mut r = src[soff] as i32;
            let mut g = src[soff + 1] as i32;
            let mut b = src[soff + 2] as i32;
            let a = src[soff + 3];

            if !params.is_identity() {
                r += b_add;
                g += b_add;
                b += b_add;

                r = 128 + (((r - 128) * c_mul) >> 8);
                g = 128 + (((g - 128) * c_mul) >> 8);
                b = 128 + (((b - 128) * c_mul) >> 8);

                let lum = (r * 77 + g * 150 + b * 29) >> 8;
                r = lum + (((r - lum) * s_mul) >> 8);
                g = lum + (((g - lum) * s_mul) >> 8);
                b = lum + (((b - lum) * s_mul) >> 8);

                r += warm;
                g += warm / 6;
                b -= warm;
            }

            let sx_f = if params.flip_h { wu - 1 - sx } else { sx };
            let (dx, dy) = match rot {
                1 => (hu - 1 - sy, sx_f),
                2 => (wu - 1 - sx_f, hu - 1 - sy),
                3 => (sy, wu - 1 - sx_f),
                _ => (sx_f, sy),
            };
            let doff = (dy * nwu + dx) * 4;
            out[doff] = r.clamp(0, 255) as u8;
            out[doff + 1] = g.clamp(0, 255) as u8;
            out[doff + 2] = b.clamp(0, 255) as u8;
            out[doff + 3] = a;
        }
    }

    (nw, nh, out)
}

/// Scaled RGBA blit with anti-aliased 16x sub-pixel rounded corners (`isqrt_u64`).
fn blit_rgba_rounded(
    canvas: &mut Canvas,
    dst: Rect,
    src_w: i32,
    src_h: i32,
    rgba: &[u8],
    src_rect: (i32, i32, i32, i32),
    radius: i32,
    opacity: u8,
) {
    if dst.w <= 0 || dst.h <= 0 || src_w <= 0 || src_h <= 0 || opacity == 0 {
        return;
    }
    if rgba.len() < (src_w as usize) * (src_h as usize) * 4 {
        return;
    }
    let r = radius.min(dst.w / 2).min(dst.h / 2).max(0);
    if r == 0 {
        canvas.blit_rgba_scaled(dst.x, dst.y, dst.w, dst.h, src_w, src_h, rgba, src_rect, opacity);
        return;
    }
    let (sx0, sy0, sw, sh) = src_rect;
    if sw <= 0 || sh <= 0 {
        return;
    }
    let clip = canvas.clip().intersect(dst);
    if clip.is_empty() {
        return;
    }

    let step_x = ((sw as i64) << 16) / dst.w as i64;
    let step_y = ((sh as i64) << 16) / dst.h as i64;
    let r16 = (r as i64) * 16;
    let cx_l = (dst.x + r) as i64 * 16;
    let cx_r = (dst.x + dst.w - r) as i64 * 16;
    let cy_t = (dst.y + r) as i64 * 16;
    let cy_b = (dst.y + dst.h - r) as i64 * 16;
    let fmt = canvas.format;
    let stride = canvas.width;

    for py in clip.y..clip.bottom() {
        let fy = ((py - dst.y) as i64 * step_y + step_y / 2) >> 16;
        let sy = (sy0 as i64 + fy).clamp(0, (src_h as i64 - 1).max(0)) as usize;
        let dst_row = py as usize * stride;
        let src_row = sy * src_w as usize;
        let in_top = py < dst.y + r;
        let in_bot = py >= dst.bottom() - r;
        let dy = if in_top {
            (py as i64) * 16 + 8 - cy_t
        } else if in_bot {
            (py as i64) * 16 + 8 - cy_b
        } else {
            0
        };
        let dy2 = dy * dy;

        for px in clip.x..clip.right() {
            let mut cov = 255u8;
            if in_top || in_bot {
                let dx_c = if px < dst.x + r {
                    (px as i64) * 16 + 8 - cx_l
                } else if px >= dst.right() - r {
                    (px as i64) * 16 + 8 - cx_r
                } else {
                    0
                };
                if dx_c != 0 {
                    let dist = isqrt_u64((dx_c * dx_c + dy2) as u64) as i64;
                    let sd = dist - r16;
                    if sd >= 8 {
                        continue;
                    } else if sd > -8 {
                        cov = (((8 - sd) * 255) / 16) as u8;
                    }
                }
            }

            let fx = ((px - dst.x) as i64 * step_x + step_x / 2) >> 16;
            let sx = (sx0 as i64 + fx).clamp(0, (src_w as i64 - 1).max(0)) as usize;
            let off = (src_row + sx) * 4;
            let mut a = rgba[off + 3] as u32;
            if opacity != 255 {
                a = (a * opacity as u32) / 255;
            }
            if cov != 255 {
                a = (a * cov as u32) / 255;
            }
            if a == 0 {
                continue;
            }
            let c = Color::rgb(rgba[off], rgba[off + 1], rgba[off + 2]);
            let d_idx = dst_row + px as usize;
            if a >= 255 {
                canvas.pixels[d_idx] = c.to_pixel(fmt);
            } else {
                canvas.pixels[d_idx] = blend_packed(canvas.pixels[d_idx], c, a as u8, fmt);
            }
        }
    }
}

// ─────────────────────────── Crisp Vector Icons ───────────────────────────

fn draw_photos_emblem(canvas: &mut Canvas, cx: i32, cy: i32, r: i32) {
    let petals: [(i32, i32, Color); 6] = [
        (0, -r / 2, Color::rgb(255, 69, 58)),
        (r * 43 / 100, -r / 4, Color::rgb(255, 159, 10)),
        (r * 43 / 100, r / 4, Color::rgb(52, 199, 89)),
        (0, r / 2, Color::rgb(50, 173, 230)),
        (-r * 43 / 100, r / 4, Color::rgb(88, 86, 214)),
        (-r * 43 / 100, -r / 4, Color::rgb(175, 82, 222)),
    ];
    for (dx, dy, c) in petals {
        fill_circle_aa(canvas, cx + dx, cy + dy, (r * 42 / 100).max(3), c.with_alpha(220));
    }
    fill_circle_aa(canvas, cx, cy, (r / 4).max(2), Color::WHITE);
}

fn draw_sidebar_icon(canvas: &mut Canvas, cx: i32, cy: i32, col: Color) {
    stroke_rounded_rect(canvas, cx - 6, cy - 5, 13, 10, 2, col);
    canvas.fill_rect(cx - 2, cy - 4, 1, 8, col);
}

fn draw_grid_icon(canvas: &mut Canvas, cx: i32, cy: i32, col: Color) {
    fill_rounded_rect(canvas, cx - 5, cy - 5, 4, 4, 1, col);
    fill_rounded_rect(canvas, cx + 1, cy - 5, 4, 4, 1, col);
    fill_rounded_rect(canvas, cx - 5, cy + 1, 4, 4, 1, col);
    fill_rounded_rect(canvas, cx + 1, cy + 1, 4, 4, 1, col);
}

fn draw_camera_glyph(canvas: &mut Canvas, cx: i32, cy: i32, col: Color) {
    fill_rounded_rect(canvas, cx - 6, cy - 3, 12, 8, 2, col);
    fill_rounded_rect(canvas, cx - 3, cy - 5, 6, 2, 1, col);
    fill_circle_aa(canvas, cx, cy + 1, 2, Color::rgba(20, 24, 32, 220));
}

fn draw_folder_glyph(canvas: &mut Canvas, cx: i32, cy: i32, col: Color) {
    fill_rounded_rect(canvas, cx - 6, cy - 4, 5, 3, 1, col);
    fill_rounded_rect(canvas, cx - 6, cy - 2, 12, 7, 2, col);
}

fn draw_download_glyph(canvas: &mut Canvas, cx: i32, cy: i32, col: Color) {
    draw_line_aa(canvas, cx, cy - 5, cx, cy + 2, 20, col);
    draw_line_aa(canvas, cx - 3, cy - 1, cx, cy + 2, 20, col);
    draw_line_aa(canvas, cx + 3, cy - 1, cx, cy + 2, 20, col);
    fill_rounded_rect(canvas, cx - 5, cy + 4, 10, 2, 1, col);
}

fn draw_monitor_glyph(canvas: &mut Canvas, cx: i32, cy: i32, col: Color) {
    stroke_rounded_rect(canvas, cx - 6, cy - 5, 12, 8, 2, col);
    canvas.fill_rect(cx - 1, cy + 3, 2, 2, col);
    canvas.fill_rect(cx - 4, cy + 5, 8, 1, col);
}

fn draw_info_glyph(canvas: &mut Canvas, cx: i32, cy: i32, col: Color) {
    stroke_circle_subpixel(canvas, cx * 16 + 8, cy * 16 + 8, 6 * 16, 10, col);
    fill_circle_aa(canvas, cx, cy - 3, 1, col);
    canvas.fill_rect(cx - 1, cy - 1, 2, 5, col);
}

fn draw_sliders_glyph(canvas: &mut Canvas, cx: i32, cy: i32, col: Color) {
    for (dy, kx) in [(-3, -2), (0, 2), (3, -1)] {
        canvas.fill_rect(cx - 5, cy + dy, 10, 1, col);
        fill_circle_aa(canvas, cx + kx, cy + dy, 2, col);
    }
}

fn draw_trash_glyph(canvas: &mut Canvas, cx: i32, cy: i32, col: Color) {
    canvas.fill_rect(cx - 5, cy - 4, 10, 1, col);
    canvas.fill_rect(cx - 2, cy - 6, 4, 2, col);
    stroke_rounded_rect(canvas, cx - 4, cy - 3, 8, 9, 2, col);
}
