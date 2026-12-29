//! EmojiKit — the system emoji picker.
//!
//! Any part of OrbytOS can open it: the global shortcut (`Ctrl+Alt+Espacio` or `Alt+.`),
//! the *Ventana* menu, a native app (`emojikit::open("messages")`) or an OrbytScript app
//! (`EmojiKit.open()`). The chosen emoji is typed into the focused window as a normal
//! key press, so every text field in the system accepts it with no extra code. OrbytScript
//! apps can also read the last pick with `EmojiKit.picked()`.

use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::emoji;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{draw_soft_shadow, fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::fs;
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};

use crate::theme::{Theme, ThemeMode};

const PANEL_W: i32 = 404;
const PANEL_H: i32 = 392;
const CELL: i32 = 34;
const GRID_TOP: i32 = 112;
const FOOTER_H: i32 = 34;
const MAX_RECENT: usize = 33;
/// Tab 0 is "Recientes"; tabs 1.. are the emoji categories.
const TAB_ICONS: [char; 9] = ['🕐', '😀', '👋', '🐶', '🍕', '⚽', '🚗', '💡', '❤'];

struct State {
    open: bool,
    owner: String,
    tab: usize,
    query: String,
    scroll_row: i32,
    hover: Option<usize>,
    recent: Vec<char>,
    recent_loaded: bool,
    /// Emoji waiting to be typed into the focused window.
    to_insert: Vec<char>,
    /// Last emoji chosen per owner (for `EmojiKit.picked()`).
    picks: Vec<(String, char)>,
}

static STATE: SpinLock<State> = SpinLock::new(State {
    open: false,
    owner: String::new(),
    tab: 1,
    query: String::new(),
    scroll_row: 0,
    hover: None,
    recent: Vec::new(),
    recent_loaded: false,
    to_insert: Vec::new(),
    picks: Vec::new(),
});

fn recent_path() -> String {
    alloc::format!("{}/.emojikit_recent", fs::home_dir())
}

fn ensure_recent(st: &mut State) {
    if st.recent_loaded {
        return;
    }
    st.recent_loaded = true;
    if let Ok(s) = fs::read_to_string(&recent_path()) {
        st.recent = s.chars().filter(|c| emoji::is_emoji(*c)).take(MAX_RECENT).collect();
    }
}

fn save_recent(st: &State) {
    let s: String = st.recent.iter().collect();
    let _ = fs::write_file(&recent_path(), s.as_bytes());
}

/// Opens the picker on behalf of `owner` (an app id; used by `EmojiKit.picked()`).
pub fn open(owner: &str) {
    let mut st = STATE.lock();
    ensure_recent(&mut st);
    st.open = true;
    st.owner = String::from(owner);
    st.query.clear();
    st.scroll_row = 0;
    st.hover = None;
    st.tab = if st.recent.is_empty() { 1 } else { 0 };
    drop(st);
    // Inflate the tiles now so the first frame of the picker is complete.
    emoji::preload();
}

pub fn toggle(owner: &str) {
    if is_open() {
        close();
    } else {
        open(owner);
    }
}

pub fn close() {
    STATE.lock().open = false;
}

pub fn is_open() -> bool {
    STATE.lock().open
}

/// Emoji the user picked that still have to be typed into the focused window.
pub fn take_insertions() -> Vec<char> {
    core::mem::take(&mut STATE.lock().to_insert)
}

/// Last emoji picked while `owner` had the picker open (consumed).
pub fn take_pick(owner: &str) -> Option<char> {
    let mut st = STATE.lock();
    let pos = st.picks.iter().position(|(o, _)| o == owner)?;
    Some(st.picks.remove(pos).1)
}

/// The recently used emoji, most recent first.
pub fn recent() -> Vec<char> {
    let mut st = STATE.lock();
    ensure_recent(&mut st);
    st.recent.clone()
}

fn choose(st: &mut State, ch: char) {
    st.recent.retain(|&c| c != ch);
    st.recent.insert(0, ch);
    st.recent.truncate(MAX_RECENT);
    save_recent(st);
    st.to_insert.push(ch);
    let owner = st.owner.clone();
    st.picks.retain(|(o, _)| o != &owner);
    st.picks.push((owner, ch));
}

fn panel_rect(sw: i32, sh: i32) -> Rect {
    Rect::new((sw - PANEL_W) / 2, ((sh - PANEL_H) / 2 + 40).max(40), PANEL_W, PANEL_H)
}

fn cols() -> i32 {
    (PANEL_W - 20) / CELL
}

fn grid_rect(p: Rect) -> Rect {
    Rect::new(p.x + 10, p.y + GRID_TOP, cols() * CELL, p.h - GRID_TOP - FOOTER_H - 4)
}

fn visible_rows(p: Rect) -> i32 {
    (grid_rect(p).h / CELL).max(1)
}

/// The emoji (catalogue indices) of the current tab or search.
fn items(st: &State) -> Vec<usize> {
    if !st.query.trim().is_empty() {
        return emoji::search(&st.query, 400);
    }
    if st.tab == 0 {
        return st.recent.iter().filter_map(|&c| emoji::index_of(c)).collect();
    }
    let cat = (st.tab - 1) as u8;
    (0..emoji::count())
        .filter(|&i| emoji::entry(i).map(|e| e.1 == cat).unwrap_or(false))
        .collect()
}

fn tab_rect(p: Rect, i: usize) -> Rect {
    let w = (PANEL_W - 20) / TAB_ICONS.len() as i32;
    Rect::new(p.x + 10 + i as i32 * w, p.y + 76, w, 30)
}

fn search_rect(p: Rect) -> Rect {
    Rect::new(p.x + 12, p.y + 40, PANEL_W - 24, 28)
}

fn close_rect(p: Rect) -> Rect {
    Rect::new(p.right() - 34, p.y + 8, 24, 24)
}

pub fn render(canvas: &mut Canvas, theme: &Theme, mx: i32, my: i32) {
    let mut st = STATE.lock();
    if !st.open {
        return;
    }
    let p = panel_rect(canvas.width as i32, canvas.height as i32);
    let dark = theme.mode == ThemeMode::Dark;
    draw_soft_shadow(canvas, p.x, p.y, p.w, p.h, 14, 22, 130);
    if crate::widgets::blur_allowed() && !crate::prefs::a11y().reduce_transparency {
        canvas.blur_rect_glass(p.x, p.y, p.w, p.h);
    }
    let bg = if dark { Color::rgba(30, 32, 40, 236) } else { Color::rgba(248, 249, 252, 240) };
    fill_rounded_rect(canvas, p.x, p.y, p.w, p.h, 14, bg);
    stroke_rounded_rect(canvas, p.x, p.y, p.w, p.h, 14, theme.card_border);

    draw_text(canvas, p.x + 16, p.y + 12, "Emoji y símbolos", FontStyle::Ui14Bold, theme.text_primary);
    let badge = "EmojiKit";
    let bw = measure_text(badge, FontStyle::Ui12).0 + 12;
    let bx = p.x + 16 + measure_text("Emoji y símbolos", FontStyle::Ui14Bold).0 + 10;
    fill_rounded_rect(canvas, bx, p.y + 13, bw, 18, 6, theme.accent.with_alpha(40));
    draw_text(canvas, bx + 6, p.y + 14, badge, FontStyle::Ui12, theme.accent);
    let cr = close_rect(p);
    if cr.contains(mx, my) {
        fill_rounded_rect(canvas, cr.x, cr.y, cr.w, cr.h, 6, theme.surface_hover);
    }
    draw_text(canvas, cr.x + 7, cr.y + 3, "×", FontStyle::Ui14, theme.text_secondary);

    // Search field (typing always goes here while the picker is open).
    let sr = search_rect(p);
    let sbg = if dark { Color::rgba(255, 255, 255, 18) } else { Color::rgb(232, 235, 241) };
    fill_rounded_rect(canvas, sr.x, sr.y, sr.w, sr.h, 8, sbg);
    stroke_rounded_rect(canvas, sr.x, sr.y, sr.w, sr.h, 8, theme.accent.with_alpha(150));
    if st.query.is_empty() {
        draw_text(canvas, sr.x + 10, sr.y + 7, "Buscar emoji (p. ej. corazón, fiesta, gato)…", FontStyle::Ui12, theme.text_muted);
    } else {
        draw_text_clipped(canvas, sr.x + 10, sr.y + 7, sr.w - 20, &st.query, FontStyle::Ui12, theme.text_primary);
        let tw = measure_text(&st.query, FontStyle::Ui12).0.min(sr.w - 22);
        canvas.fill_rect(sr.x + 11 + tw, sr.y + 6, 2, 16, theme.accent);
    }

    // Category tabs.
    let searching = !st.query.trim().is_empty();
    for (i, &icon) in TAB_ICONS.iter().enumerate() {
        let r = tab_rect(p, i);
        let active = !searching && st.tab == i;
        if active {
            fill_rounded_rect(canvas, r.x + 3, r.y, r.w - 6, r.h, 8, theme.accent.with_alpha(55));
        } else if r.contains(mx, my) {
            fill_rounded_rect(canvas, r.x + 3, r.y, r.w - 6, r.h, 8, theme.surface_hover);
        }
        emoji::draw(canvas, r.x + (r.w - 20) / 2, r.y + 5, 20, icon);
    }
    canvas.fill_rect(p.x + 12, p.y + GRID_TOP - 4, PANEL_W - 24, 1, theme.divider);

    // Grid.
    let list = items(&st);
    let g = grid_rect(p);
    let c = cols();
    let rows_total = (list.len() as i32 + c - 1) / c;
    let max_scroll = (rows_total - visible_rows(p)).max(0);
    st.scroll_row = st.scroll_row.clamp(0, (max_scroll).max(0));
    let mut hover = None;
    canvas.push_clip(g);
    if list.is_empty() {
        let msg = if searching {
            "Ningún emoji coincide con la búsqueda."
        } else {
            "Aún no has usado ningún emoji."
        };
        draw_text(canvas, g.x + 8, g.y + 16, msg, FontStyle::Ui12, theme.text_muted);
    }
    for (n, &idx) in list.iter().enumerate().skip((st.scroll_row * c) as usize) {
        let row = n as i32 / c - st.scroll_row;
        if row >= visible_rows(p) + 1 {
            break;
        }
        let col = n as i32 % c;
        let cx = g.x + col * CELL;
        let cy = g.y + row * CELL;
        let cell = Rect::new(cx, cy, CELL, CELL);
        if cell.contains(mx, my) && g.contains(mx, my) {
            fill_rounded_rect(canvas, cx + 1, cy + 1, CELL - 2, CELL - 2, 8, theme.accent.with_alpha(60));
            hover = Some(idx);
        }
        emoji::draw_index(canvas, cx + 4, cy + 4, CELL - 8, idx, 255);
    }
    canvas.pop_clip();
    if max_scroll > 0 {
        let track_h = g.h;
        let thumb_h = ((visible_rows(p) * track_h) / rows_total.max(1)).clamp(24, (track_h).max(24));
        let ty = g.y + (st.scroll_row * (track_h - thumb_h)) / max_scroll.max(1);
        fill_rounded_rect(canvas, p.right() - 8, ty, 4, thumb_h, 2, theme.text_muted.with_alpha(130));
    }
    st.hover = hover;

    // Footer: name of the emoji under the cursor, or a hint.
    let fy = p.bottom() - FOOTER_H;
    canvas.fill_rect(p.x + 12, fy, PANEL_W - 24, 1, theme.divider);
    match hover.and_then(emoji::entry) {
        Some((ch, _, name)) => {
            emoji::draw(canvas, p.x + 14, fy + 7, 20, ch);
            draw_text_clipped(canvas, p.x + 42, fy + 9, PANEL_W - 60, name, FontStyle::Ui12, theme.text_primary);
        }
        None => {
            let hint = if searching {
                "Intro inserta el primero · Esc cierra"
            } else {
                "Clic para insertar en la app activa · Esc cierra"
            };
            draw_text_clipped(canvas, p.x + 14, fy + 9, PANEL_W - 28, hint, FontStyle::Ui12, theme.text_muted);
        }
    }
}

/// Left click. Returns `true` if the picker used it; a click outside closes the picker and
/// is passed on (returns `false`).
pub fn on_mouse_down(sw: i32, sh: i32, mx: i32, my: i32) -> bool {
    let mut st = STATE.lock();
    if !st.open {
        return false;
    }
    let p = panel_rect(sw, sh);
    if !p.contains(mx, my) {
        st.open = false;
        return false;
    }
    if close_rect(p).contains(mx, my) {
        st.open = false;
        return true;
    }
    for i in 0..TAB_ICONS.len() {
        if tab_rect(p, i).contains(mx, my) {
            st.tab = i;
            st.query.clear();
            st.scroll_row = 0;
            return true;
        }
    }
    let g = grid_rect(p);
    if g.contains(mx, my) {
        let col = (mx - g.x) / CELL;
        let row = (my - g.y) / CELL + st.scroll_row;
        let n = (row * cols() + col) as usize;
        let list = items(&st);
        if col < cols() {
            if let Some(&idx) = list.get(n) {
                if let Some((ch, _, _)) = emoji::entry(idx) {
                    choose(&mut st, ch);
                }
            }
        }
    }
    true
}

pub fn on_scroll(sw: i32, sh: i32, mx: i32, my: i32, delta: i32) -> bool {
    let mut st = STATE.lock();
    if !st.open || !panel_rect(sw, sh).contains(mx, my) {
        return false;
    }
    st.scroll_row = (st.scroll_row + delta.signum()).max(0);
    true
}

/// Keys while the picker is open: typing searches, Enter inserts the first match,
/// arrows/PageUp/PageDown scroll, Esc closes. Returns `true` if consumed.
pub fn on_key(key: KeyEvent) -> bool {
    let mut st = STATE.lock();
    if !st.open {
        return false;
    }
    if !key.pressed {
        return true;
    }
    match key.code {
        KeyCode::Escape => st.open = false,
        KeyCode::Backspace => {
            st.query.pop();
            st.scroll_row = 0;
        }
        KeyCode::Enter => {
            let first = items(&st).first().copied().and_then(emoji::entry);
            if let Some((ch, _, _)) = first {
                choose(&mut st, ch);
                st.open = false;
            }
        }
        KeyCode::Down | KeyCode::PageDown => st.scroll_row += if key.code == KeyCode::Down { 1 } else { 5 },
        KeyCode::Up | KeyCode::PageUp => {
            st.scroll_row = (st.scroll_row - if key.code == KeyCode::Up { 1 } else { 5 }).max(0)
        }
        KeyCode::Tab => {
            st.tab = (st.tab + 1) % TAB_ICONS.len();
            st.query.clear();
            st.scroll_row = 0;
        }
        KeyCode::Char(c) if !key.ctrl && !key.alt && !c.is_control() && st.query.chars().count() < 32 => {
            st.query.push(c);
            st.scroll_row = 0;
        }
        _ => {}
    }
    true
}
