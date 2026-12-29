//! RionAI: the chat app. The model is chosen in it: the ones that run on this computer (Aero,
//! and Kryon Mini with more than 16 GB of RAM) or RionAI's, which need a connection.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{
    draw_line_aa, draw_soft_shadow, fill_circle_aa, fill_rounded_rect, isqrt_u64, stroke_rounded_rect,
};
use orbyt_gfx::{emoji, Canvas, Color, Rect};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::{fs, persist, thread, timer};

use crate::aero::{self, Stage};
use crate::apps::{AppAction, AppContext};
use crate::i18n::tr;
use crate::json::{self, Json};
use crate::rion::{self, LinkRequest, LinkStatus, ONLINE_MODELS};
use crate::theme::{Theme, ThemeMode};
use crate::{clipboard, prefs};

const SIDE_W: i32 = 236;
const HEAD_H: i32 = 52;
const COLUMN: i32 = 700;
const LINE: i32 = 21;
const CODE_LINE: i32 = 18;
const MAX_INPUT: usize = 6000;
const MAX_CHATS: usize = 40;
const MAX_MSGS: usize = 80;
const PATH: &str = "/Users/orbyt/.rionai_chats";

fn t(es: &'static str, en: &'static str, ca: &'static str) -> &'static str {
    tr(prefs::language(), es, en, ca)
}

// ───────────────────────────── models ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Model {
    Local(usize),
    Online(usize),
}

impl Model {
    fn key(self) -> &'static str {
        match self {
            Model::Local(i) => aero::SPECS[i].short,
            Model::Online(i) => ONLINE_MODELS[i].id,
        }
    }

    fn from_key(key: &str) -> Option<Model> {
        let local = aero::SPECS.iter().position(|m| m.short == key).map(Model::Local);
        local.or_else(|| ONLINE_MODELS.iter().position(|m| m.id == key).map(Model::Online))
    }

    fn name(self) -> &'static str {
        match self {
            Model::Local(i) => aero::SPECS[i].short,
            Model::Online(i) => ONLINE_MODELS[i].name,
        }
    }

    /// Whether it can answer right now.
    fn ready(self) -> bool {
        match self {
            Model::Local(i) => aero::status_of(i).stage == Stage::Ready && aero::unsupported_model(i).is_none(),
            Model::Online(_) => rion::is_linked(),
        }
    }

    fn preferred() -> Model {
        if Model::Local(aero::AERO).ready() || !rion::is_linked() {
            Model::Local(aero::AERO)
        } else {
            Model::Online(0)
        }
    }
}

fn gb(bytes: u64) -> String {
    let tenths = (bytes + 50_000_000) / 100_000_000;
    let sep = t(",", ".", ",");
    format!("{}{}{} GB", tenths / 10, sep, tenths % 10)
}

// ───────────────────────────── conversations ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Who {
    User,
    Rion,
    Error,
}

struct Msg {
    who: Who,
    text: String,
    /// The model that answered.
    by: &'static str,
    /// Laid out for a width.
    page: RefCell<Option<Page>>,
}

impl Msg {
    fn new(who: Who, text: String, by: &'static str) -> Self {
        Msg { who, text, by, page: RefCell::new(None) }
    }
}

struct Chat {
    title: String,
    msgs: Vec<Msg>,
}

/// Leaves only what the fonts can draw.
fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\t' => out.push_str("    "),
            '\n' | ' '..='~' | '\u{A0}'..='\u{AC}' | '\u{AE}'..='\u{17F}' | '\u{400}'..='\u{45F}' => out.push(ch),
            '\u{2010}'..='\u{2012}' => out.push('-'),
            '\u{2550}'..='\u{256C}' => out.push(ch),
            '\u{2002}'..='\u{200A}' | '\u{202F}' => out.push(' '),
            _ if "ƒπαβγδεθλμσφωΔΣΩΦ–—‘’‚“”„†‡‰‹›€₧™№←→↑↓↔↕√∞≈≠≡≤≥∂∑∏∫∩−…•─│┌┐└┘├┤┬┴┼█░▒▓■□▪●○◆◇✓✗★☆".contains(ch) => out.push(ch),
            _ if emoji::is_emoji(ch) || emoji::is_invisible(ch) => out.push(ch),
            _ => {}
        }
    }
    out
}

/// What the model says, without its thoughts.
fn spoken(raw: &str) -> String {
    let mut s = String::from(raw);
    while let Some(a) = s.find("<think>") {
        match s[a..].find("</think>") {
            Some(b) => s.replace_range(a..a + b + 8, ""),
            None => s.truncate(a),
        }
    }
    String::from(clean(&s).trim())
}

fn load() -> (Vec<Chat>, Option<Model>) {
    let Some(j) = fs::read_to_string(PATH).ok().and_then(|s| json::parse(&s)) else {
        return (Vec::new(), None);
    };
    let mut chats = Vec::new();
    for c in j.get("chats").map(Json::as_array).unwrap_or(&[]) {
        let mut msgs = Vec::new();
        for m in c.get("m").map(Json::as_array).unwrap_or(&[]) {
            let who = if m.str_of("w") == Some("u") { Who::User } else { Who::Rion };
            let by = m.str_of("b").and_then(Model::from_key).map_or("", Model::name);
            msgs.push(Msg::new(who, String::from(m.str_of("t").unwrap_or("")), by));
        }
        if !msgs.is_empty() {
            chats.push(Chat { title: String::from(c.str_of("title").unwrap_or("")), msgs });
        }
    }
    (chats, j.str_of("model").and_then(Model::from_key))
}

fn save(chats: &[Chat], model: Model) {
    let mut o = String::from("{\"model\":");
    json::push_str(&mut o, model.key());
    o.push_str(",\"chats\":[");
    for (i, c) in chats.iter().enumerate() {
        if i > 0 {
            o.push(',');
        }
        o.push_str("{\"title\":");
        json::push_str(&mut o, &c.title);
        o.push_str(",\"m\":[");
        for (k, m) in c.msgs.iter().filter(|m| m.who != Who::Error).enumerate() {
            if k > 0 {
                o.push(',');
            }
            o.push_str(if m.who == Who::User { "{\"w\":\"u\",\"b\":" } else { "{\"w\":\"r\",\"b\":" });
            let key = ONLINE_MODELS.iter().find(|x| x.name == m.by).map_or(m.by, |x| x.id);
            json::push_str(&mut o, key);
            o.push_str(",\"t\":");
            json::push_str(&mut o, &m.text);
            o.push('}');
        }
        o.push_str("]}");
    }
    o.push_str("]}");
    let _ = fs::mkdir("/Users/orbyt");
    let _ = fs::write_file(PATH, o.as_bytes());
    persist::mark_dirty();
}

// ───────────────────────────── text layout ─────────────────────────────

struct Seg {
    x: i32,
    text: String,
    style: FontStyle,
    /// `code` between backticks.
    code: bool,
}

enum Row {
    Text { indent: i32, bullet: Option<String>, segs: Vec<Seg> },
    /// First row of a code block: its language and all of its text (to copy it).
    CodeHead { lang: String, code: String, rows: i32 },
    Code(String),
    Rule,
    Gap(i32),
}

impl Row {
    fn height(&self) -> i32 {
        match self {
            Row::Text { .. } => LINE,
            Row::CodeHead { .. } => 34,
            Row::Code(_) => CODE_LINE,
            Row::Rule => 17,
            Row::Gap(h) => *h,
        }
    }
}

struct Page {
    width: i32,
    len: usize,
    rows: Vec<Row>,
    height: i32,
    /// Width of the longest line.
    used: i32,
}

/// Splits a paragraph into pieces with their style: **bold**, `code`, and the rest.
fn inline(text: &str, bold: bool) -> Vec<(String, FontStyle, bool)> {
    let mut out: Vec<(String, FontStyle, bool)> = Vec::new();
    let mut cur = String::new();
    let (mut strong, mut code) = (bold, false);
    let mut rest = text;
    let style = |strong: bool, code: bool| match (code, strong) {
        (true, _) => FontStyle::Mono14,
        (_, true) => FontStyle::Ui14Bold,
        _ => FontStyle::Ui14,
    };
    while let Some(ch) = rest.chars().next() {
        let mark = if ch == '`' {
            1
        } else if !code && (rest.starts_with("**") || rest.starts_with("__")) {
            2
        } else {
            0
        };
        // A mark that is never closed is just text.
        let closes = mark > 0 && ((mark == 1 && code) || (mark == 2 && strong && !bold) || rest[mark..].contains(&rest[..mark]));
        if closes {
            if !cur.is_empty() {
                out.push((core::mem::take(&mut cur), style(strong, code), code));
            }
            if mark == 1 {
                code = !code;
            } else if !bold {
                strong = !strong;
            }
            rest = &rest[mark..];
        } else {
            cur.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    if !cur.is_empty() {
        out.push((cur, style(strong, code), code));
    }
    out
}

/// Breaks the pieces of a paragraph into lines of at most `width`.
fn flow(pieces: &[(String, FontStyle, bool)], width: i32) -> Vec<Vec<Seg>> {
    let mut lines = Vec::new();
    let mut line: Vec<Seg> = Vec::new();
    let mut x = 0;
    for (text, style, code) in pieces {
        let mut rest = text.as_str();
        while !rest.is_empty() {
            let spaces = rest.len() - rest.trim_start_matches(' ').len();
            let word_end = rest[spaces..].find(' ').map_or(rest.len(), |i| i + spaces);
            let mut word = &rest[..word_end];
            rest = &rest[word_end..];
            let mut w = measure_text(word, *style).0;
            if x + w > width && x > 0 {
                lines.push(core::mem::take(&mut line));
                x = 0;
                word = &word[spaces..];
                w = measure_text(word, *style).0;
            }
            // Longer than a whole line: cut it wherever it fills up.
            while w > width {
                let mut acc = 0;
                let mut cut = word.len();
                for (i, ch) in word.char_indices() {
                    let mut b = [0u8; 4];
                    acc += measure_text(ch.encode_utf8(&mut b), *style).0;
                    if acc > width && i > 0 {
                        cut = i;
                        break;
                    }
                }
                if cut == word.len() {
                    break;
                }
                lines.push(alloc::vec![Seg { x: 0, text: String::from(&word[..cut]), style: *style, code: *code }]);
                word = &word[cut..];
                w = measure_text(word, *style).0;
            }
            match line.last_mut() {
                Some(s) if s.style == *style && s.code == *code => s.text.push_str(word),
                _ if word.is_empty() => {}
                last => {
                    // Room for the background of `code`.
                    if x > 0 && (*code || last.is_some_and(|s| s.code)) {
                        x += 4;
                    }
                    line.push(Seg { x, text: String::from(word), style: *style, code: *code });
                }
            }
            x += w;
        }
    }
    lines.push(line);
    lines
}

fn list_item(s: &str) -> Option<(Option<String>, &str)> {
    for b in ["- ", "* ", "+ ", "• "] {
        if let Some(r) = s.strip_prefix(b) {
            return Some((None, r));
        }
    }
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=3).contains(&digits) {
        let r = s[digits..].strip_prefix(". ").or_else(|| s[digits..].strip_prefix(") "))?;
        return Some((Some(format!("{}.", &s[..digits])), r));
    }
    None
}

fn layout(text: &str, width: i32, markdown: bool) -> Page {
    let mut rows: Vec<Row> = Vec::new();
    let mut lines = text.split('\n');
    while let Some(raw) = lines.next() {
        if !markdown {
            rows.extend(flow(&[(String::from(raw), FontStyle::Ui14, false)], width).into_iter().map(|segs| Row::Text { indent: 0, bullet: None, segs }));
            continue;
        }
        let s = raw.trim_start();
        let depth = ((raw.len() - s.len()) / 2).min(4) as i32;
        if let Some(lang) = s.strip_prefix("```") {
            let mut code = String::new();
            for l in lines.by_ref() {
                if l.trim_start().starts_with("```") {
                    break;
                }
                code.push_str(l);
                code.push('\n');
            }
            let cols = ((width - 28) / measure_text("0", FontStyle::Mono14).0.max(1)).max(8) as usize;
            let mut body = Vec::new();
            for l in code.trim_end().split('\n') {
                let chars: Vec<char> = l.chars().collect();
                if chars.is_empty() {
                    body.push(Row::Code(String::new()));
                }
                body.extend(chars.chunks(cols).map(|c| Row::Code(c.iter().collect())));
            }
            rows.push(Row::Gap(4));
            rows.push(Row::CodeHead { lang: String::from(lang.trim()), code: String::from(code.trim_end()), rows: body.len() as i32 });
            rows.append(&mut body);
            rows.push(Row::Gap(20));
        } else if s.is_empty() {
            if !matches!(rows.last(), None | Some(Row::Gap(_))) {
                rows.push(Row::Gap(9));
            }
        } else if s.len() >= 3 && (s.bytes().all(|b| b == b'-') || s.bytes().all(|b| b == b'*')) {
            rows.push(Row::Rule);
        } else if s.starts_with('#') && s.trim_start_matches('#').starts_with(' ') {
            if !matches!(rows.last(), None | Some(Row::Gap(_))) {
                rows.push(Row::Gap(9));
            }
            let title = s.trim_start_matches('#').trim().replace("**", "");
            rows.extend(flow(&inline(&title, true), width).into_iter().map(|segs| Row::Text { indent: 0, bullet: None, segs }));
            rows.push(Row::Gap(4));
        } else if let Some((number, body)) = list_item(s) {
            let indent = 20 + depth * 16 + if number.is_some() { 6 } else { 0 };
            let mut bullet = Some(number.unwrap_or_else(|| String::from("•")));
            for segs in flow(&inline(body, false), width - indent) {
                rows.push(Row::Text { indent, bullet: bullet.take(), segs });
            }
            rows.push(Row::Gap(3));
        } else {
            let quote = s.strip_prefix("> ");
            let indent = if quote.is_some() { 14 } else { 0 };
            for segs in flow(&inline(quote.unwrap_or(s), false), width - indent) {
                rows.push(Row::Text { indent, bullet: None, segs });
            }
        }
    }
    while matches!(rows.last(), Some(Row::Gap(_))) && !matches!(rows.iter().rev().nth(1), Some(Row::Code(_))) {
        rows.pop();
    }
    let used = rows
        .iter()
        .map(|r| match r {
            Row::Text { indent, segs, .. } => indent + segs.last().map_or(0, |s| s.x + measure_text(&s.text, s.style).0),
            _ => width,
        })
        .max()
        .unwrap_or(0);
    Page { width, len: text.len(), height: rows.iter().map(Row::height).sum(), rows, used }
}

// ───────────────────────────── look ─────────────────────────────

struct Look {
    bg: Color,
    side: Color,
    /// Bubbles, the composer.
    raised: Color,
    hover: Color,
    line: Color,
    text: Color,
    soft: Color,
    faint: Color,
    code: Color,
    menu: Color,
    accent: Color,
    danger: Color,
    ok: Color,
    dark: bool,
}

impl Look {
    fn of(theme: &Theme) -> Look {
        let dark = theme.mode == ThemeMode::Dark;
        let g = |v: u8| Color::rgb(v, v, v.saturating_add(2));
        let (a, d, k) = (theme.accent, theme.danger, theme.success);
        if dark {
            Look { bg: g(17), side: g(10), raised: g(36), hover: g(44), line: g(50), text: g(238), soft: g(170), faint: g(122), code: g(10), menu: g(30), accent: a, danger: d, ok: k, dark }
        } else {
            Look { bg: g(253), side: g(246), raised: g(242), hover: g(232), line: g(222), text: g(18), soft: g(84), faint: g(128), code: g(246), menu: g(253), accent: a, danger: d, ok: k, dark }
        }
    }
}

/// RionAI's four-pointed star, with its gradient, `r` pixels from the centre to each point.
fn draw_star(canvas: &mut Canvas, cx: i32, cy: i32, r: i32, alpha: u8) {
    if r <= 0 {
        return;
    }
    // A point is inside when f(|x|) + f(|y|) <= 1, with f between a line and a square root.
    let n = r * 4;
    let f: Vec<i32> = (0..n)
        .map(|i| {
            let u = ((i * 2 + 1) as u64 * 32768) / n as u64;
            (isqrt_u64(u * 65536) as i32 * 82 + u as i32 * 18) / 100
        })
        .collect();
    let (a, b, c) = (Color::rgb(76, 156, 255), Color::rgb(142, 104, 255), Color::rgb(255, 106, 178));
    for y in -r..r {
        for x in -r..r {
            let mut hit = 0;
            for sy in 0..4 {
                let v = y * 4 + sy;
                let fy = f[if v < 0 { -v - 1 } else { v } as usize];
                for sx in 0..4 {
                    let h = x * 4 + sx;
                    hit += (fy + f[if h < 0 { -h - 1 } else { h } as usize] <= 65536) as i32;
                }
            }
            if hit > 0 {
                let p = ((x + y + 2 * r) * 510 / (4 * r)).clamp(0, 510);
                let col = if p < 255 { a.lerp(b, p as u8) } else { b.lerp(c, (p - 255) as u8) };
                canvas.blend_pixel(cx + x, cy + y, col, (hit * alpha as i32 / 16) as u8);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Icon {
    New,
    Side,
    Down,
    Up,
    Copy,
    Again,
    Check,
    Lock,
    Get,
    Pause,
    Cross,
    Globe,
    Chip,
    Bin,
}

/// Icons of about 14 px, centred at (x, y).
fn draw_icon(c: &mut Canvas, icon: Icon, x: i32, y: i32, col: Color) {
    let mut l = |x0: i32, y0: i32, x1: i32, y1: i32| draw_line_aa(c, x + x0, y + y0, x + x1, y + y1, 24, col);
    match icon {
        Icon::New => {
            l(-6, -4, -6, 6);
            l(-6, 6, 4, 6);
            l(4, 6, 4, 1);
            l(-6, -4, -1, -4);
            l(-2, 2, 6, -6);
        }
        Icon::Side => {
            stroke_rounded_rect(c, x - 8, y - 7, 16, 14, 4, col);
            c.fill_rect(x - 3, y - 6, 1, 12, col);
        }
        Icon::Down => {
            l(-4, -2, 0, 2);
            l(0, 2, 4, -2);
        }
        Icon::Up => {
            l(0, -6, 0, 6);
            l(-5, -1, 0, -6);
            l(5, -1, 0, -6);
        }
        Icon::Copy => {
            stroke_rounded_rect(c, x - 3, y - 3, 10, 10, 3, col);
            draw_line_aa(c, x - 6, y - 5, x - 6, y + 3, 20, col);
            draw_line_aa(c, x - 5, y - 6, x + 3, y - 6, 20, col);
        }
        Icon::Again => {
            l(-6, 0, -4, -4);
            l(-4, -4, 0, -6);
            l(0, -6, 5, -3);
            l(6, 0, 4, 4);
            l(4, 4, 0, 6);
            l(0, 6, -5, 3);
            l(5, -7, 5, -3);
            l(5, -3, 1, -3);
            l(-5, 7, -5, 3);
            l(-5, 3, -1, 3);
        }
        Icon::Check => {
            l(-5, 0, -1, 4);
            l(-1, 4, 6, -4);
        }
        Icon::Lock => {
            fill_rounded_rect(c, x - 6, y - 1, 12, 9, 2, col);
            stroke_rounded_rect(c, x - 4, y - 7, 8, 11, 4, col);
        }
        Icon::Get => {
            l(0, -6, 0, 3);
            l(-4, -1, 0, 3);
            l(4, -1, 0, 3);
            l(-6, 7, 6, 7);
        }
        Icon::Pause => {
            c.fill_rect(x - 4, y - 5, 3, 10, col);
            c.fill_rect(x + 1, y - 5, 3, 10, col);
        }
        Icon::Cross => {
            l(-4, -4, 4, 4);
            l(-4, 4, 4, -4);
        }
        Icon::Globe => {
            stroke_rounded_rect(c, x - 7, y - 7, 14, 14, 7, col);
            stroke_rounded_rect(c, x - 3, y - 7, 6, 14, 3, col);
            c.fill_rect(x - 6, y, 12, 1, col);
        }
        Icon::Chip => {
            stroke_rounded_rect(c, x - 5, y - 5, 10, 10, 2, col);
            c.fill_rect(x - 2, y - 2, 4, 4, col);
            for d in [-3, 0, 3] {
                c.fill_rect(x + d, y - 8, 1, 2, col);
                c.fill_rect(x + d, y + 6, 1, 2, col);
                c.fill_rect(x - 8, y + d, 2, 1, col);
                c.fill_rect(x + 6, y + d, 2, 1, col);
            }
        }
        Icon::Bin => {
            l(-6, -4, 6, -4);
            l(-2, -6, 2, -6);
            l(-4, -4, -3, 6);
            l(4, -4, 3, 6);
            l(-3, 6, 3, 6);
        }
    }
}

// ───────────────────────────── the app ─────────────────────────────

/// An answer on its way.
struct Job {
    owner: u64,
    local: bool,
    cancel: AtomicBool,
    done: SpinLock<Option<Result<String, String>>>,
}

impl Job {
    fn stop(&self) {
        self.cancel.store(true, Ordering::Release);
        if self.local {
            aero::cancel_of(self.owner);
        }
    }
}

enum Link {
    Asking,
    Code(LinkRequest),
    Failed(String),
    Linked,
}

struct Linking {
    state: SpinLock<Link>,
    closed: AtomicBool,
}

#[derive(Clone, PartialEq, Eq)]
enum Hit {
    Side,
    New,
    Chat(usize),
    Delete(usize),
    Picker,
    Model(Model),
    Get(usize),
    Pause(usize),
    Remove(usize),
    LinkStart,
    LinkClose,
    Idea(usize),
    Input,
    Send,
    Copy(usize),
    CopyCode(String),
    Again,
    Bottom,
    Inside,
}

pub struct RionAiApp {
    chats: Vec<Chat>,
    /// The conversation on screen (`None`: a new one).
    open: Option<usize>,
    model: Model,
    input: String,
    caret: usize,
    /// From the end of the conversation, in pixels.
    scroll: i32,
    max_scroll: Cell<i32>,
    side_open: bool,
    side_scroll: i32,
    picker: bool,
    /// Asked once: the next click really deletes.
    sure_chat: Option<usize>,
    sure_model: Option<usize>,
    job: Option<(Arc<Job>, &'static str)>,
    /// How much of the last answer is on screen, in bytes (the online ones arrive whole).
    shown: Option<(usize, u64)>,
    link: Option<Arc<Linking>>,
    copied: Option<(Hit, u64)>,
    mouse: (i32, i32),
    hits: RefCell<Vec<(Rect, Hit)>>,
    partial: RefCell<Option<Msg>>,
    was_live: bool,
}

impl Drop for RionAiApp {
    fn drop(&mut self) {
        if let Some((job, _)) = &self.job {
            job.stop();
        }
        if let Some(l) = &self.link {
            l.closed.store(true, Ordering::Release);
        }
    }
}

fn ideas() -> [(&'static str, &'static str); 4] {
    [
        (t("Explícame algo", "Explain something", "Explica'm alguna cosa"), t("cómo funciona un agujero negro", "how a black hole works", "com funciona un forat negre")),
        (t("Escribe un correo", "Write an email", "Escriu un correu"), t("para pedir un día libre", "asking for a day off", "per demanar un dia lliure")),
        (t("Dame ideas", "Give me ideas", "Dona'm idees"), t("para cenar algo rápido y sano", "for a quick, healthy dinner", "per sopar ràpid i sa")),
        (t("Ayúdame a programar", "Help me code", "Ajuda'm a programar"), t("una función que ordene una lista", "a function that sorts a list", "una funció que ordeni una llista")),
    ]
}

impl RionAiApp {
    pub fn new() -> Self {
        let (chats, model) = load();
        RionAiApp {
            chats,
            open: None,
            model: model.filter(|m| m.ready()).unwrap_or_else(Model::preferred),
            input: String::new(),
            caret: 0,
            scroll: 0,
            max_scroll: Cell::new(0),
            side_open: true,
            side_scroll: 0,
            picker: false,
            sure_chat: None,
            sure_model: None,
            job: None,
            shown: None,
            link: None,
            copied: None,
            mouse: (-1, -1),
            hits: RefCell::new(Vec::new()),
            partial: RefCell::new(None),
            was_live: false,
        }
    }

    pub fn is_busy(&self) -> bool {
        self.job.is_some() || self.shown.is_some()
    }

    fn downloading() -> bool {
        (0..aero::SPECS.len()).any(|i| matches!(aero::status_of(i).stage, Stage::Downloading | Stage::Checking))
    }

    pub fn tick(&mut self) -> bool {
        self.collect();
        if let Some((n, last)) = self.shown {
            let now = timer::uptime_ms();
            let text = self.open.and_then(|c| self.chats[c].msgs.last()).map_or("", |m| m.text.as_str());
            // At least 160 bytes a second, and never more than about two seconds in all.
            let step = ((now - last) as usize * (text.len() / 2).max(160) / 1000).max(1);
            let mut to = n + step;
            while to < text.len() && !text.is_char_boundary(to) {
                to += 1;
            }
            self.shown = if to >= text.len() { None } else { Some((to, now)) };
        }
        if self.link.as_ref().is_some_and(|l| matches!(*l.state.lock(), Link::Linked)) {
            self.link = None;
        }
        if self.copied.as_ref().is_some_and(|(_, at)| timer::uptime_ms() - at > 1600) {
            self.copied = None;
        }
        let live = self.is_busy() || self.link.is_some() || self.copied.is_some() || (Self::downloading() && (self.picker || !self.model.ready()));
        let r = live || self.was_live;
        self.was_live = live;
        r
    }

    fn store(&self) {
        save(&self.chats, self.model);
    }

    fn stop(&mut self) {
        self.shown = None;
        let Some((job, by)) = self.job.take() else { return };
        // What it had said stays.
        let text = if job.local { spoken(&aero::partial_of(job.owner)) } else { String::new() };
        job.stop();
        if let (Some(c), false) = (self.open, text.is_empty()) {
            self.chats[c].msgs.push(Msg::new(Who::Rion, text, by));
        }
        self.store();
    }

    /// Takes the answer once it is whole.
    fn collect(&mut self) {
        let Some((job, by)) = &self.job else { return };
        let Some(r) = job.done.lock().take() else { return };
        let (by, local) = (*by, job.local);
        self.job = None;
        let Some(c) = self.open else { return };
        let m = match r {
            Ok(s) if spoken(&s).is_empty() => Msg::new(Who::Error, String::from(t("No ha contestado nada. Prueba otra vez.", "It did not answer anything. Try again.", "No ha contestat res. Torna-ho a provar.")), by),
            Ok(s) => Msg::new(Who::Rion, spoken(&s), by),
            Err(e) => Msg::new(Who::Error, clean(&e), by),
        };
        if m.who == Who::Rion && !local {
            self.shown = Some((0, timer::uptime_ms()));
        }
        self.chats[c].msgs.push(m);
        self.store();
    }

    fn leave(&mut self) {
        self.stop();
        self.scroll = 0;
        self.sure_chat = None;
    }

    fn send(&mut self) {
        let text = String::from(clean(&self.input).trim());
        if text.is_empty() || self.is_busy() {
            return;
        }
        if !self.model.ready() {
            self.picker = true;
            return;
        }
        self.input.clear();
        self.caret = 0;
        let chat = match self.open {
            // The one being used goes to the top.
            Some(i) => self.chats.remove(i),
            None => {
                let first = text.lines().next().unwrap_or("");
                let mut title: String = first.chars().take(44).collect();
                if title.len() < first.len() {
                    title.push('…');
                }
                Chat { title, msgs: Vec::new() }
            }
        };
        self.chats.insert(0, chat);
        self.chats.truncate(MAX_CHATS);
        self.open = Some(0);
        self.chats[0].msgs.push(Msg::new(Who::User, text, ""));
        self.ask();
    }

    /// Asks the chosen model to answer the last message of the open conversation.
    fn ask(&mut self) {
        static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);
        let Some(c) = self.open else { return };
        let msgs = &mut self.chats[c].msgs;
        msgs.retain(|m| m.who != Who::Error);
        if msgs.len() > MAX_MSGS {
            let extra = msgs.len() - MAX_MSGS;
            msgs.drain(..extra);
        }
        // (user?, text), the last ones.
        let mut talk: Vec<(bool, String)> = msgs.iter().rev().take(16).map(|m| (m.who == Who::User, m.text.clone())).collect();
        talk.reverse();
        self.scroll = 0;
        self.picker = false;
        *self.partial.borrow_mut() = None;
        let model = self.model;
        let job = Arc::new(Job {
            owner: NEXT_OWNER.fetch_add(1, Ordering::Relaxed),
            local: matches!(model, Model::Local(_)),
            cancel: AtomicBool::new(false),
            done: SpinLock::new(None),
        });
        let j = job.clone();
        let run = move || {
            let r = match model {
                Model::Local(i) => {
                    let turns: Vec<aero::Turn> = talk.iter().map(|(user, text)| aero::Turn { user: *user, text }).collect();
                    let system = rion::app_system(aero::SPECS[i].name, aero::SPECS[i].params);
                    aero::chat_as(j.owner, i, &system, &turns, 1024, &|| j.cancel.load(Ordering::Acquire))
                }
                Model::Online(i) => rion::ask_online(ONLINE_MODELS[i].id, &talk),
            };
            *j.done.lock() = Some(r);
        };
        if thread::spawn("rionai:respuesta", run).is_err() {
            *job.done.lock() = Some(Err(String::from(t("No queda memoria para contestar.", "Not enough memory to answer.", "No queda memòria per contestar."))));
        }
        self.job = Some((job, model.name()));
        self.store();
    }

    fn start_link(&mut self) {
        let l = Arc::new(Linking { state: SpinLock::new(Link::Asking), closed: AtomicBool::new(false) });
        let k = l.clone();
        let run = move || {
            let closed = || k.closed.load(Ordering::Acquire);
            let req = match rion::link_start("OrbytOS") {
                Ok(r) => r,
                Err(e) => {
                    *k.state.lock() = Link::Failed(e);
                    return;
                }
            };
            *k.state.lock() = Link::Code(req.clone());
            let mut misses = 0;
            while !closed() {
                for _ in 0..30 {
                    if closed() {
                        return;
                    }
                    thread::sleep_ms(100);
                }
                let next = match rion::link_poll(&req) {
                    LinkStatus::Pending => {
                        misses = 0;
                        continue;
                    }
                    LinkStatus::Linked => {
                        persist::mark_dirty();
                        Link::Linked
                    }
                    LinkStatus::Denied => Link::Failed(String::from(t("Has rechazado la vinculación.", "You rejected the link.", "Has rebutjat la vinculació."))),
                    LinkStatus::Expired => Link::Failed(String::from(t("El código ha caducado.", "The code has expired.", "El codi ha caducat."))),
                    LinkStatus::Error(e) => {
                        misses += 1;
                        if misses < 4 {
                            continue;
                        }
                        Link::Failed(e)
                    }
                };
                *k.state.lock() = next;
                return;
            }
        };
        if thread::spawn("rionai:vincular", run).is_ok() {
            self.link = Some(l);
        }
    }

    // ───────────────────────────── input ─────────────────────────────

    pub fn on_hover(&mut self, mx: i32, my: i32) -> bool {
        let at = |x: i32, y: i32| self.hits.borrow().iter().rposition(|(r, _)| r.contains(x, y));
        let changed = at(mx, my) != at(self.mouse.0, self.mouse.1);
        self.mouse = (mx, my);
        changed
    }

    pub fn on_mouse_down(&mut self, _rect: Rect, mx: i32, my: i32) -> AppAction {
        self.mouse = (mx, my);
        let hit = self.hits.borrow().iter().rev().find(|(r, _)| r.contains(mx, my)).map(|(_, h)| h.clone());
        let (sure_chat, sure_model) = (self.sure_chat.take(), self.sure_model.take());
        let Some(hit) = hit else {
            self.picker = false;
            return AppAction::None;
        };
        if !matches!(hit, Hit::Picker | Hit::Model(_) | Hit::Get(_) | Hit::Pause(_) | Hit::Remove(_) | Hit::Inside) {
            self.picker = false;
        }
        match hit {
            Hit::Side => self.side_open = !self.side_open,
            Hit::New => {
                self.leave();
                self.open = None;
            }
            Hit::Chat(i) => {
                if self.open != Some(i) {
                    self.leave();
                    self.open = Some(i);
                }
            }
            Hit::Delete(i) => {
                if sure_chat != Some(i) {
                    self.sure_chat = Some(i);
                    return AppAction::None;
                }
                if self.open == Some(i) {
                    self.leave();
                    self.open = None;
                }
                self.chats.remove(i);
                self.open = self.open.map(|o| if o > i { o - 1 } else { o });
                self.store();
            }
            Hit::Picker => self.picker = !self.picker,
            Hit::Model(m) => {
                self.model = m;
                self.picker = false;
                self.store();
                if matches!(m, Model::Online(_)) && !m.ready() {
                    self.start_link();
                }
            }
            Hit::Get(i) => aero::get_model(i),
            Hit::Pause(i) => aero::pause_download_of(i),
            Hit::Remove(i) => {
                if sure_model == Some(i) {
                    aero::delete_model_of(i);
                } else {
                    self.sure_model = Some(i);
                }
            }
            Hit::LinkStart => self.start_link(),
            Hit::LinkClose => {
                if let Some(l) = self.link.take() {
                    l.closed.store(true, Ordering::Release);
                }
            }
            Hit::Idea(i) => {
                let (a, b) = ideas()[i];
                self.input = format!("{}: {}", a, b);
                self.caret = self.input.len();
                self.send();
            }
            Hit::Send => {
                if self.is_busy() {
                    self.stop();
                } else {
                    self.send();
                }
            }
            Hit::Copy(i) => {
                if let Some(m) = self.open.and_then(|c| self.chats[c].msgs.get(i)) {
                    clipboard::set_text(&m.text);
                    self.copied = Some((Hit::Copy(i), timer::uptime_ms()));
                }
            }
            Hit::CopyCode(s) => {
                clipboard::set_text(&s);
                self.copied = Some((Hit::CopyCode(s), timer::uptime_ms()));
            }
            Hit::Again => {
                if let (Some(c), false) = (self.open, self.is_busy()) {
                    if !self.model.ready() {
                        self.picker = true;
                    } else {
                        while self.chats[c].msgs.last().is_some_and(|m| m.who != Who::User) {
                            self.chats[c].msgs.pop();
                        }
                        self.ask();
                    }
                }
            }
            Hit::Bottom => self.scroll = 0,
            Hit::Input | Hit::Inside => {}
        }
        AppAction::None
    }

    pub fn on_scroll(&mut self, delta: i32) {
        if self.side_open && self.mouse.0 >= 0 && self.mouse.0 < SIDE_W {
            self.side_scroll = (self.side_scroll + delta * 28).clamp(0, (self.chats.len() as i32 * 36 - 100).max(0));
        } else {
            self.scroll = (self.scroll - delta * 42).clamp(0, self.max_scroll.get());
        }
    }

    fn insert(&mut self, s: &str) {
        let room = MAX_INPUT.saturating_sub(self.input.len());
        let mut n = s.len().min(room);
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        self.input.insert_str(self.caret, &s[..n]);
        self.caret += n;
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        let before = self.input[..self.caret].chars().next_back().map_or(0, char::len_utf8);
        let after = self.input[self.caret..].chars().next().map_or(0, char::len_utf8);
        match key.code {
            KeyCode::Escape => {
                if self.link.is_some() {
                    return self.click(Hit::LinkClose);
                } else if self.picker {
                    self.picker = false;
                } else if self.is_busy() {
                    self.stop();
                }
            }
            KeyCode::Enter if key.shift => self.insert("\n"),
            KeyCode::Enter => self.send(),
            KeyCode::Backspace => {
                self.caret -= before;
                self.input.drain(self.caret..self.caret + before);
            }
            KeyCode::Delete => {
                self.input.drain(self.caret..self.caret + after);
            }
            KeyCode::Left => self.caret -= before,
            KeyCode::Right => self.caret += after,
            KeyCode::Home => self.caret = 0,
            KeyCode::End => self.caret = self.input.len(),
            KeyCode::PageUp => self.scroll = (self.scroll + 300).min(self.max_scroll.get()),
            KeyCode::PageDown => self.scroll = (self.scroll - 300).max(0),
            KeyCode::Char(ch) if key.ctrl && !key.alt => match ch.to_ascii_lowercase() {
                'v' => self.insert(&clean(&clipboard::get_text())),
                'n' => return self.click(Hit::New),
                'm' => self.picker = !self.picker,
                _ => {}
            },
            KeyCode::Char(ch) if !key.ctrl && !key.alt && !ch.is_control() => {
                let mut b = [0u8; 4];
                self.insert(ch.encode_utf8(&mut b));
            }
            _ => {}
        }
        AppAction::None
    }

    fn click(&mut self, hit: Hit) -> AppAction {
        match hit {
            Hit::LinkClose => {
                if let Some(l) = self.link.take() {
                    l.closed.store(true, Ordering::Release);
                }
            }
            _ => {
                self.leave();
                self.open = None;
            }
        }
        AppAction::None
    }

    // ───────────────────────────── drawing ─────────────────────────────

    fn hot(&self, r: Rect) -> bool {
        r.contains(self.mouse.0, self.mouse.1)
    }

    fn hit(&self, r: Rect, h: Hit) {
        self.hits.borrow_mut().push((r, h));
    }

    fn icon_button(&self, canvas: &mut Canvas, x: i32, y: i32, icon: Icon, col: Color, look: &Look, hit: Hit) {
        let r = Rect::new(x, y, 30, 30);
        if self.hot(r) {
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, look.hover);
        }
        draw_icon(canvas, icon, x + 15, y + 15, col);
        self.hit(r, hit);
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme, ctx: &AppContext) {
        let look = Look::of(theme);
        self.hits.borrow_mut().clear();
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, look.bg);
        let side = if self.side_open { SIDE_W } else { 0 };
        if self.side_open {
            self.render_side(canvas, Rect::new(rect.x, rect.y, SIDE_W, rect.h), &look);
        }
        let main = Rect::new(rect.x + side, rect.y, rect.w - side, rect.h);
        let col_w = COLUMN.min(main.w - 48);
        let col_x = main.x + (main.w - col_w) / 2;

        if self.open.is_none() {
            self.render_empty(canvas, main, col_x, col_w, &look, ctx);
        } else {
            let box_h = self.composer_height(col_w);
            let area = Rect::new(main.x, main.y + HEAD_H, main.w, main.h - HEAD_H - box_h - 40);
            self.render_talk(canvas, area, col_x, col_w, &look);
            self.render_composer(canvas, col_x, area.bottom() + 8, col_w, box_h, &look, ctx);
            let note = t("RionAI puede equivocarse. Comprueba lo importante.", "RionAI can make mistakes. Check important info.", "RionAI es pot equivocar. Comprova el que sigui important.");
            let nw = measure_text(note, FontStyle::Ui12).0;
            draw_text(canvas, main.x + (main.w - nw) / 2, main.bottom() - 23, note, FontStyle::Ui12, look.faint);
        }
        self.render_head(canvas, main, &look);
        if self.link.is_some() {
            self.render_link(canvas, main, &look);
        }
    }

    fn render_side(&self, canvas: &mut Canvas, r: Rect, look: &Look) {
        canvas.fill_rect(r.x, r.y, r.w, r.h, look.side);
        canvas.fill_rect(r.right() - 1, r.y, 1, r.h, look.line);
        draw_star(canvas, r.x + 24, r.y + 26, 11, 255);
        draw_text(canvas, r.x + 42, r.y + 17, "RionAI", FontStyle::Ui14Bold, look.text);
        self.icon_button(canvas, r.right() - 40, r.y + 11, Icon::Side, look.soft, look, Hit::Side);

        let new = Rect::new(r.x + 10, r.y + 54, r.w - 20, 36);
        fill_rounded_rect(canvas, new.x, new.y, new.w, new.h, 10, if self.hot(new) { look.hover } else { look.raised });
        draw_icon(canvas, Icon::New, new.x + 18, new.y + 18, look.text);
        draw_text(canvas, new.x + 36, new.y + 9, t("Nuevo chat", "New chat", "Xat nou"), FontStyle::Ui14, look.text);
        self.hit(new, Hit::New);

        if self.chats.is_empty() {
            draw_text(canvas, r.x + 20, r.y + 108, t("Aquí verás tus chats", "Your chats will be here", "Aquí veuràs els teus xats"), FontStyle::Ui12, look.faint);
            return;
        }
        draw_text(canvas, r.x + 20, r.y + 106, t("Tus chats", "Your chats", "Els teus xats"), FontStyle::Ui12, look.faint);
        let list = Rect::new(r.x, r.y + 126, r.w - 1, r.h - 134);
        canvas.push_clip(list);
        for (i, c) in self.chats.iter().enumerate() {
            let row = Rect::new(r.x + 10, list.y + i as i32 * 36 - self.side_scroll, r.w - 20, 34);
            if row.bottom() <= list.y || row.y >= list.bottom() {
                continue;
            }
            let (hot, sure) = (self.hot(row) && self.hot(list), self.sure_chat == Some(i));
            if self.open == Some(i) {
                fill_rounded_rect(canvas, row.x, row.y, row.w, row.h, 9, look.raised);
            } else if hot {
                fill_rounded_rect(canvas, row.x, row.y, row.w, row.h, 9, look.hover);
            }
            let room = row.w - 24 - if sure { 58 } else if hot { 24 } else { 0 };
            draw_text_clipped(canvas, row.x + 12, row.y + 8, room, &c.title, FontStyle::Ui14, if self.open == Some(i) { look.text } else { look.soft });
            // Half hidden rows are not clickable outside of the list.
            let seen = Rect::new(row.x, row.y.max(list.y), row.w, row.bottom().min(list.bottom()) - row.y.max(list.y));
            self.hit(seen, Hit::Chat(i));
            if sure {
                let b = Rect::new(row.right() - 66, row.y + 5, 60, 24);
                fill_rounded_rect(canvas, b.x, b.y, b.w, b.h, 7, look.danger);
                let s = t("Borrar", "Delete", "Esborra");
                draw_text(canvas, b.x + (b.w - measure_text(s, FontStyle::Ui12).0) / 2, b.y + 4, s, FontStyle::Ui12, Color::rgb(255, 255, 255));
                self.hit(b, Hit::Delete(i));
            } else if hot {
                let b = Rect::new(row.right() - 30, row.y + 2, 30, 30);
                draw_icon(canvas, Icon::Bin, b.x + 14, b.y + 15, if self.hot(b) { look.danger } else { look.faint });
                self.hit(b, Hit::Delete(i));
            }
        }
        canvas.pop_clip();
    }

    fn render_head(&self, canvas: &mut Canvas, main: Rect, look: &Look) {
        canvas.fill_rect(main.x, main.y, main.w, HEAD_H - 2, look.bg);
        let mut x = main.x + 14;
        if !self.side_open {
            self.icon_button(canvas, x, main.y + 11, Icon::Side, look.soft, look, Hit::Side);
            self.icon_button(canvas, x + 34, main.y + 11, Icon::New, look.soft, look, Hit::New);
            x += 74;
        }
        let name = self.model.name();
        let nw = measure_text(name, FontStyle::Ui14Bold).0;
        let pill = Rect::new(x, main.y + 9, nw + 44, 34);
        if self.hot(pill) || self.picker {
            fill_rounded_rect(canvas, pill.x, pill.y, pill.w, pill.h, 10, look.raised);
        }
        draw_text(canvas, x + 12, pill.y + 8, name, FontStyle::Ui14Bold, look.text);
        draw_icon(canvas, Icon::Down, x + nw + 26, pill.y + 18, look.faint);

        let local = matches!(self.model, Model::Local(_));
        let place = if local { t("En este equipo", "On this computer", "En aquest equip") } else { "Online" };
        let pw = measure_text(place, FontStyle::Ui12).0;
        let bx = main.right() - pw - 48;
        draw_icon(canvas, if local { Icon::Chip } else { Icon::Globe }, bx + 14, main.y + 26, look.faint);
        draw_text(canvas, bx + 28, main.y + 18, place, FontStyle::Ui12, look.faint);
        self.hit(pill, Hit::Picker);
        if self.picker {
            self.render_picker(canvas, Rect::new(x, pill.bottom() + 6, 400.min(main.right() - x - 10), 0), look);
        }
    }

    fn render_picker(&self, canvas: &mut Canvas, at: Rect, look: &Look) {
        const ROW: i32 = 50;
        let linked = rion::is_linked();
        let rows = (aero::SPECS.len() + ONLINE_MODELS.len()) as i32;
        let r = Rect::new(at.x, at.y, at.w, rows * ROW + 2 * 28 + 18);
        draw_soft_shadow(canvas, r.x, r.y + 6, r.w, r.h, 16, 22, if look.dark { 120 } else { 50 });
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 16, look.menu);
        stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 16, look.line);
        self.hit(r, Hit::Inside);
        let mut y = r.y + 8;
        let group = |canvas: &mut Canvas, y: i32, a: &str, b: &str| {
            draw_text(canvas, r.x + 18, y + 7, a, FontStyle::Ui12, look.soft);
            draw_text(canvas, r.right() - 18 - measure_text(b, FontStyle::Ui12).0, y + 7, b, FontStyle::Ui12, look.faint);
        };
        group(canvas, y, t("En este equipo", "On this computer", "En aquest equip"), t("sin conexión y privado", "offline and private", "sense connexió i privat"));
        y += 28;
        for i in 0..aero::SPECS.len() {
            self.render_local(canvas, Rect::new(r.x + 8, y, r.w - 16, ROW - 2), i, look);
            y += ROW;
        }
        canvas.fill_rect(r.x + 18, y + 1, r.w - 36, 1, look.line);
        y += 2;
        group(canvas, y, "Online", if linked { t("requieren conexión", "need a connection", "necessiten connexió") } else { t("requieren conexión y vincular", "need a connection and linking", "necessiten connexió i vincular") });
        y += 28;
        for (i, m) in ONLINE_MODELS.iter().enumerate() {
            let row = Rect::new(r.x + 8, y, r.w - 16, ROW - 2);
            let chosen = self.model == Model::Online(i);
            if self.hot(row) {
                fill_rounded_rect(canvas, row.x, row.y, row.w, row.h, 10, look.hover);
            }
            draw_icon(canvas, Icon::Globe, row.x + 22, row.y + 24, if chosen { look.accent } else { look.soft });
            draw_text(canvas, row.x + 46, row.y + 6, m.name, FontStyle::Ui14Bold, look.text);
            draw_text_clipped(canvas, row.x + 46, row.y + 26, row.w - 90, t(m.about.0, m.about.1, m.about.2), FontStyle::Ui12, look.faint);
            if chosen && linked {
                draw_icon(canvas, Icon::Check, row.right() - 22, row.y + 24, look.accent);
            }
            self.hit(row, Hit::Model(Model::Online(i)));
            y += ROW;
        }
    }

    /// Draws a pill at the right end of `row` and says where it starts.
    fn pill(&self, canvas: &mut Canvas, row: Rect, text: &str, bg: Color, fg: Color, hit: Hit) -> i32 {
        let w = measure_text(text, FontStyle::Ui12).0 + 24;
        let b = Rect::new(row.right() - w - 10, row.y + (row.h - 26) / 2, w, 26);
        fill_rounded_rect(canvas, b.x, b.y, b.w, b.h, 13, if self.hot(b) { bg.lerp(fg, 40) } else { bg });
        draw_text(canvas, b.x + 12, b.y + 5, text, FontStyle::Ui12, fg);
        self.hit(b, hit);
        b.x
    }

    fn render_local(&self, canvas: &mut Canvas, row: Rect, i: usize, look: &Look) {
        let spec = &aero::SPECS[i];
        let why = aero::unsupported_model(i);
        let s = aero::status_of(i);
        let ready = why.is_none() && s.stage == Stage::Ready;
        let chosen = self.model == Model::Local(i) && ready;
        if ready && self.hot(row) {
            fill_rounded_rect(canvas, row.x, row.y, row.w, row.h, 10, look.hover);
        }
        let tint = if why.is_some() { look.faint } else if chosen { look.accent } else { look.soft };
        draw_icon(canvas, if why.is_some() { Icon::Lock } else { Icon::Chip }, row.x + 22, row.y + 24, tint);
        draw_text(canvas, row.x + 46, row.y + 6, spec.short, FontStyle::Ui14Bold, if why.is_some() { look.soft } else { look.text });
        let nx = row.x + 46 + measure_text(spec.short, FontStyle::Ui14Bold).0 + 8;
        draw_text(canvas, nx, row.y + 8, &format!("{} · {}", spec.params, gb(spec.slot.size)), FontStyle::Ui12, look.faint);
        let mut end = row.right() - 12;
        let mut about = String::from(if i == aero::AERO {
            t("Rápido, para el día a día", "Fast, for everyday things", "Ràpid, per al dia a dia")
        } else {
            t("Más listo y más lento", "Smarter and slower", "Més llest i més lent")
        });
        let mut col = look.faint;
        let white = Color::rgb(255, 255, 255);
        if let Some(w) = why {
            about = w;
        } else {
            let pct = s.done * 100 / spec.slot.size;
            match s.stage {
                Stage::Ready => {
                    self.hit(row, Hit::Model(Model::Local(i)));
                    if self.sure_model == Some(i) {
                        end = self.pill(canvas, row, t("Borrar del disco", "Delete from disk", "Esborra del disc"), look.danger, white, Hit::Remove(i));
                    } else {
                        if self.hot(row) {
                            let b = Rect::new(row.right() - 62, row.y + 9, 28, 30);
                            draw_icon(canvas, Icon::Bin, b.x + 14, b.y + 15, if self.hot(b) { look.danger } else { look.faint });
                            self.hit(b, Hit::Remove(i));
                        }
                        if chosen {
                            draw_icon(canvas, Icon::Check, row.right() - 22, row.y + 24, look.accent);
                        }
                        end = row.right() - 66;
                    }
                }
                Stage::Downloading => {
                    about = format!("{} %  ·  {}/s", pct, if s.speed >= 1_000_000 { format!("{} MB", s.speed / 1_000_000) } else { format!("{} KB", s.speed / 1000) });
                    end = self.pill(canvas, row, t("Pausar", "Pause", "Pausa"), look.hover, look.text, Hit::Pause(i));
                    let w = end - row.x - 60;
                    fill_rounded_rect(canvas, row.x + 46, row.bottom() - 4, w, 3, 1, look.line);
                    fill_rounded_rect(canvas, row.x + 46, row.bottom() - 4, (w as i64 * pct as i64 / 100).max(3) as i32, 3, 1, look.accent);
                }
                Stage::Checking => about = format!("{} {} %", t("Comprobando la descarga…", "Checking the download…", "Comprovant la baixada…"), pct),
                _ => {
                    if !s.error.is_empty() {
                        about = s.error.clone();
                        col = look.danger;
                    }
                    let label = if s.done > 0 { format!("{} · {} %", t("Seguir", "Resume", "Continua"), pct) } else { String::from(t("Descargar", "Download", "Baixa")) };
                    end = self.pill(canvas, row, &label, look.accent, white, Hit::Get(i));
                }
            }
        }
        draw_text_clipped(canvas, row.x + 46, row.y + 26, end - row.x - 52, &about, FontStyle::Ui12, col);
    }

    fn render_empty(&self, canvas: &mut Canvas, main: Rect, x: i32, w: i32, look: &Look, ctx: &AppContext) {
        let box_h = self.composer_height(w);
        let top = main.y + ((main.h - box_h - 270) / 2).max(HEAD_H);
        draw_star(canvas, main.x + main.w / 2, top + 36, 34, 255);
        let hello = t("¿En qué te ayudo?", "How can I help?", "En què t'ajudo?");
        let (hw, _) = measure_text(hello, FontStyle::Display32);
        draw_text(canvas, main.x + (main.w - hw) / 2, top + 84, hello, FontStyle::Display32, look.text);
        let y = top + 144;
        self.render_composer(canvas, x, y, w, box_h, look, ctx);

        let y = y + box_h + 14;
        if !self.model.ready() {
            self.render_missing(canvas, Rect::new(x, y, w, 64), look);
            return;
        }
        let gap = 10;
        let cw = (w - gap) / 2;
        for (i, (a, b)) in ideas().iter().enumerate() {
            let r = Rect::new(x + (i as i32 % 2) * (cw + gap), y + (i as i32 / 2) * (54 + gap), cw, 54);
            if self.hot(r) {
                fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 14, look.raised);
            }
            stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 14, look.line);
            draw_text_clipped(canvas, r.x + 16, r.y + 8, r.w - 32, a, FontStyle::Ui14Bold, look.text);
            draw_text_clipped(canvas, r.x + 16, r.y + 29, r.w - 32, b, FontStyle::Ui12, look.faint);
            self.hit(r, Hit::Idea(i));
        }
    }

    /// What the chosen model needs before it can answer.
    fn render_missing(&self, canvas: &mut Canvas, r: Rect, look: &Look) {
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 16, look.raised);
        let white = Color::rgb(255, 255, 255);
        let (title, about, end) = match self.model {
            Model::Online(_) => (
                String::from(t("Vincula este equipo con RionAI", "Link this computer to RionAI", "Vincula aquest equip amb RionAI")),
                String::from(t("Los modelos online usan tu cuenta de rionai.xyz.", "Online models use your rionai.xyz account.", "Els models online fan servir el teu compte de rionai.xyz.")),
                self.pill(canvas, r, t("Vincular", "Link", "Vincula"), look.accent, white, Hit::LinkStart),
            ),
            Model::Local(i) => {
                let (spec, s) = (&aero::SPECS[i], aero::status_of(i));
                let pct = s.done * 100 / spec.slot.size;
                match (aero::unsupported_model(i), s.stage) {
                    (Some(why), _) => (
                        format!("{} {}", spec.short, t("no funciona en este equipo", "does not work on this computer", "no funciona en aquest equip")),
                        why,
                        self.pill(canvas, r, t("Elegir otro", "Choose another", "Tria'n un altre"), look.accent, white, Hit::Picker),
                    ),
                    (_, Stage::Downloading) => {
                        let end = self.pill(canvas, r, t("Pausar", "Pause", "Pausa"), look.hover, look.text, Hit::Pause(i));
                        fill_rounded_rect(canvas, r.x + 18, r.bottom() - 9, r.w - 36, 3, 1, look.line);
                        fill_rounded_rect(canvas, r.x + 18, r.bottom() - 9, ((r.w - 36) as i64 * pct as i64 / 100).max(3) as i32, 3, 1, look.accent);
                        (format!("{} {}… {} %", t("Descargando", "Downloading", "Baixant"), spec.short, pct), format!("{} / {}", gb(s.done), gb(spec.slot.size)), end)
                    }
                    (_, Stage::Checking) => (String::from(t("Comprobando la descarga…", "Checking the download…", "Comprovant la baixada…")), format!("{} %", pct), r.right()),
                    _ => (
                        format!("{} {}", t("Descarga", "Download", "Baixa"), spec.name),
                        if s.error.is_empty() { format!("{} · {}", gb(spec.slot.size), t("después funciona sin conexión", "then it works offline", "després funciona sense connexió")) } else { s.error.clone() },
                        self.pill(canvas, r, if s.done > 0 { t("Seguir", "Resume", "Continua") } else { t("Descargar", "Download", "Baixa") }, look.accent, white, Hit::Get(i)),
                    ),
                }
            }
        };
        let room = end - r.x - 32;
        draw_text_clipped(canvas, r.x + 18, r.y + 11, room, &title, FontStyle::Ui14Bold, look.text);
        draw_text_clipped(canvas, r.x + 18, r.y + 33, room, &about, FontStyle::Ui12, look.soft);
    }

    // ── the box to write in

    /// Lines of the input as byte ranges.
    fn input_lines(&self, width: i32) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let (mut start, mut x, mut space) = (0, 0, None);
        for (i, ch) in self.input.char_indices() {
            if ch == '\n' {
                out.push((start, i));
                (start, x, space) = (i + 1, 0, None);
                continue;
            }
            let mut b = [0u8; 4];
            let w = measure_text(ch.encode_utf8(&mut b), FontStyle::Ui14).0;
            if x + w > width && i > start {
                // At the last space, or right here if the word fills the line.
                let cut = space.unwrap_or(i);
                out.push((start, cut));
                start = cut;
                x = measure_text(&self.input[start..i], FontStyle::Ui14).0;
                space = None;
            }
            x += w;
            if ch == ' ' {
                space = Some(i + 1);
            }
        }
        out.push((start, self.input.len()));
        out
    }

    fn composer_height(&self, w: i32) -> i32 {
        (self.input_lines(w - 36).len() as i32).clamp(1, 7) * LINE + 60
    }

    fn render_composer(&self, canvas: &mut Canvas, x: i32, y: i32, w: i32, h: i32, look: &Look, ctx: &AppContext) {
        draw_soft_shadow(canvas, x, y + 2, w, h, 24, 12, if look.dark { 60 } else { 22 });
        fill_rounded_rect(canvas, x, y, w, h, 24, if look.dark { look.raised } else { look.menu });
        stroke_rounded_rect(canvas, x, y, w, h, 24, look.line);
        self.hit(Rect::new(x, y, w, h), Hit::Input);

        let lines = self.input_lines(w - 36);
        let rows = (lines.len() as i32).clamp(1, 7);
        let at = lines.iter().rposition(|&(a, _)| a <= self.caret).unwrap_or(0);
        let first = (at + 1).saturating_sub(rows as usize);
        if self.input.is_empty() {
            draw_text(canvas, x + 18, y + 14, t("Pregunta lo que quieras", "Ask anything", "Pregunta el que vulguis"), FontStyle::Ui14, look.faint);
        }
        for (k, &(a, b)) in lines.iter().enumerate().skip(first).take(rows as usize) {
            let ly = y + 14 + (k - first) as i32 * LINE;
            draw_text(canvas, x + 18, ly, &self.input[a..b], FontStyle::Ui14, look.text);
            if k == at && ctx.cursor_blink_on {
                let cx = x + 18 + measure_text(&self.input[a..self.caret.clamp(a, b)], FontStyle::Ui14).0;
                canvas.fill_rect(cx, ly + 1, 2, 17, look.accent);
            }
        }

        // Bottom row: the model at the left, send or stop at the right.
        let by = y + h - 40;
        let name = self.model.name();
        let nw = measure_text(name, FontStyle::Ui12).0;
        let chip = Rect::new(x + 10, by + 2, nw + 48, 28);
        if self.hot(chip) {
            fill_rounded_rect(canvas, chip.x, chip.y, chip.w, chip.h, 14, look.hover);
        }
        draw_icon(canvas, if matches!(self.model, Model::Local(_)) { Icon::Chip } else { Icon::Globe }, chip.x + 16, chip.y + 14, look.soft);
        draw_text(canvas, chip.x + 30, chip.y + 6, name, FontStyle::Ui12, look.soft);
        self.hit(chip, Hit::Picker);

        let busy = self.is_busy();
        let on = busy || !self.input.trim().is_empty();
        let (cx, cy) = (x + w - 26, by + 16);
        fill_circle_aa(canvas, cx, cy, 16, if on { look.text } else { look.hover });
        if busy {
            fill_rounded_rect(canvas, cx - 5, cy - 5, 11, 11, 2, look.bg);
        } else {
            draw_icon(canvas, Icon::Up, cx, cy, if on { look.bg } else { look.faint });
        }
        self.hit(Rect::new(cx - 17, cy - 17, 34, 34), Hit::Send);
    }

    // ── the conversation

    fn page_height(m: &Msg, width: i32) -> i32 {
        let mut p = m.page.borrow_mut();
        if !p.as_ref().is_some_and(|p| p.width == width && p.len == m.text.len()) {
            *p = Some(layout(&m.text, width, m.who == Who::Rion));
        }
        p.as_ref().map_or(0, |p| p.height)
    }

    fn render_talk(&self, canvas: &mut Canvas, area: Rect, x: i32, w: i32, look: &Look) {
        let Some(chat) = self.open.and_then(|c| self.chats.get(c)) else { return };
        canvas.push_clip(area);
        let now = timer::uptime_ms();
        let bubble = w * 3 / 4 - 32;
        let body = w - 40;

        // What is arriving counts as one more message.
        let mut coming = self.partial.borrow_mut();
        let hidden = self.shown.map(|(n, _)| (chat.msgs.len() - 1, n));
        let arriving = match (&self.job, hidden) {
            (Some((job, by)), _) if job.local => Some((spoken(&aero::partial_of(job.owner)), *by)),
            (Some((_, by)), _) => Some((String::new(), *by)),
            (None, Some((i, n))) => chat.msgs[i].text.get(..n).map(|s| (String::from(s), chat.msgs[i].by)),
            _ => None,
        };
        match arriving {
            Some((text, by)) => {
                if !coming.as_ref().is_some_and(|m| m.text == text) {
                    *coming = Some(Msg::new(Who::Rion, text, by));
                }
            }
            None => *coming = None,
        }
        let whole = hidden.map_or(chat.msgs.len(), |(i, _)| i);
        let all = chat.msgs[..whole].iter().chain(coming.as_ref());

        let heights: Vec<i32> = all
            .clone()
            .map(|m| match m.who {
                Who::User => Self::page_height(m, bubble) + 20 + 22,
                Who::Rion => Self::page_height(m, body).max(LINE) + 44,
                Who::Error => Self::page_height(m, body - 24) + 20 + 40,
            })
            .collect();
        let total: i32 = heights.iter().sum::<i32>() + 16;
        let max = (total - area.h).max(0);
        self.max_scroll.set(max);
        let mut y = area.y + 12 - (max - self.scroll.min(max));
        for (i, (m, h)) in all.zip(&heights).enumerate() {
            let top = y;
            y += h;
            if y <= area.y || top >= area.bottom() {
                continue;
            }
            let pages = m.page.borrow();
            let Some(p) = pages.as_ref() else { continue };
            let live = i >= whole;
            match m.who {
                Who::User => {
                    let bw = p.used + 32;
                    fill_rounded_rect(canvas, x + w - bw, top, bw, p.height + 20, 18, look.raised);
                    self.draw_page(canvas, p, x + w - bw + 16, top + 10, area, look);
                }
                Who::Error => {
                    stroke_rounded_rect(canvas, x, top, w, p.height + 20, 14, look.danger);
                    self.draw_page(canvas, p, x + 16, top + 10, area, look);
                    self.text_button(canvas, x, top + p.height + 26, Icon::Again, t("Reintentar", "Try again", "Torna-ho a provar"), look, Hit::Again);
                }
                Who::Rion => {
                    let pulse = if live && p.used == 0 { (now / 4 % 256) as i32 } else { 255 };
                    let wave = if live && p.used == 0 { 90 + (pulse - 128).abs() * 165 / 128 } else { 255 };
                    draw_star(canvas, x + 12, top + 10, 12, wave.min(255) as u8);
                    if live && p.used == 0 {
                        let what = match &self.job {
                            Some((job, _)) if job.local => aero::activity_of(job.owner),
                            _ => None,
                        };
                        let what = what.unwrap_or_else(|| String::from(t("Pensando…", "Thinking…", "Pensant…")));
                        draw_text(canvas, x + 38, top + 1, &what, FontStyle::Ui14, look.faint);
                        continue;
                    }
                    self.draw_page(canvas, p, x + 38, top, area, look);
                    let by = top + p.height + 6;
                    if live {
                        continue;
                    }
                    let last = i + 1 == chat.msgs.len();
                    let row = Rect::new(x, top, w, *h);
                    if last || self.hot(row) {
                        let done = self.copied.as_ref().is_some_and(|(c, _)| *c == Hit::Copy(i));
                        self.icon_button(canvas, x + 30, by, if done { Icon::Check } else { Icon::Copy }, if done { look.ok } else { look.faint }, look, Hit::Copy(i));
                        let mut nx = x + 62;
                        if last {
                            self.icon_button(canvas, nx, by, Icon::Again, look.faint, look, Hit::Again);
                            nx += 32;
                        }
                        draw_text(canvas, nx + 6, by + 8, m.by, FontStyle::Ui12, look.faint);
                    }
                }
            }
        }
        canvas.pop_clip();
        // Nothing outside of the area is clickable through what covers it.
        self.hits.borrow_mut().retain(|(r, h)| {
            !matches!(h, Hit::Copy(_) | Hit::CopyCode(_) | Hit::Again) || (r.y >= area.y - 8 && r.bottom() <= area.bottom() + 8)
        });
        if self.scroll > 40 && max > 0 {
            let (cx, cy) = (x + w / 2, area.bottom() - 22);
            fill_circle_aa(canvas, cx, cy, 17, look.line);
            fill_circle_aa(canvas, cx, cy, 16, look.menu);
            draw_icon(canvas, Icon::Down, cx, cy + 1, look.text);
            self.hit(Rect::new(cx - 17, cy - 17, 34, 34), Hit::Bottom);
        }
    }

    fn text_button(&self, canvas: &mut Canvas, x: i32, y: i32, icon: Icon, text: &str, look: &Look, hit: Hit) {
        let r = Rect::new(x, y, measure_text(text, FontStyle::Ui12).0 + 40, 28);
        if self.hot(r) {
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 8, look.hover);
        }
        draw_icon(canvas, icon, x + 15, y + 14, look.soft);
        draw_text(canvas, x + 30, y + 6, text, FontStyle::Ui12, look.soft);
        self.hit(r, hit);
    }

    fn draw_page(&self, canvas: &mut Canvas, p: &Page, x: i32, mut y: i32, area: Rect, look: &Look) {
        for row in &p.rows {
            let h = row.height();
            // The head of a block draws the background of all of it.
            let reach = if let Row::CodeHead { rows, .. } = row { h + rows * CODE_LINE + 12 } else { h };
            if y + reach > area.y && y < area.bottom() {
                match row {
                    Row::Text { indent, bullet, segs } => {
                        if let Some(b) = bullet {
                            let bx = if b == "•" { x + indent - 14 } else { x + indent - 6 - measure_text(b, FontStyle::Ui14).0 };
                            draw_text(canvas, bx.max(x), y + 1, b, FontStyle::Ui14, look.soft);
                        }
                        for s in segs {
                            let sx = x + indent + s.x;
                            if s.code {
                                let lead = s.text.len() - s.text.trim_start().len();
                                let off = measure_text(&s.text[..lead], s.style).0;
                                let sw = measure_text(s.text.trim(), s.style).0;
                                fill_rounded_rect(canvas, sx + off - 3, y + 1, sw + 6, 19, 5, look.hover);
                            }
                            draw_text(canvas, sx, y + if s.code { 3 } else { 1 }, &s.text, s.style, look.text);
                        }
                    }
                    Row::CodeHead { lang, code, rows } => {
                        fill_rounded_rect(canvas, x, y, p.width, reach, 12, look.code);
                        stroke_rounded_rect(canvas, x, y, p.width, reach, 12, look.line);
                        draw_text(canvas, x + 14, y + 8, if lang.is_empty() { t("código", "code", "codi") } else { lang }, FontStyle::Ui12, look.faint);
                        let done = self.copied.as_ref().is_some_and(|(c, _)| matches!(c, Hit::CopyCode(s) if s == code));
                        let label = if done { t("Copiado", "Copied", "Copiat") } else { t("Copiar", "Copy", "Copia") };
                        let bw = measure_text(label, FontStyle::Ui12).0 + 40;
                        self.text_button(canvas, x + p.width - bw - 4, y + 3, if done { Icon::Check } else { Icon::Copy }, label, look, Hit::CopyCode(code.clone()));
                        let _ = rows;
                    }
                    Row::Code(s) => draw_text(canvas, x + 14, y, s, FontStyle::Mono14, look.text),
                    Row::Rule => canvas.fill_rect(x, y + 8, p.width, 1, look.line),
                    Row::Gap(_) => {}
                }
            }
            y += h;
        }
    }

    fn render_link(&self, canvas: &mut Canvas, main: Rect, look: &Look) {
        let Some(l) = &self.link else { return };
        canvas.fill_rect_alpha(main.x, main.y, main.w, main.h, Color::rgba(0, 0, 0, if look.dark { 150 } else { 80 }));
        self.hit(main, Hit::Inside);
        let r = Rect::new(main.x + (main.w - 380) / 2, main.y + (main.h - 270) / 2, 380, 270);
        fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, 22, look.menu);
        stroke_rounded_rect(canvas, r.x, r.y, r.w, r.h, 22, look.line);
        let mid = |canvas: &mut Canvas, y: i32, s: &str, st: FontStyle, c: Color| {
            let tw = measure_text(s, st).0.min(r.w - 40);
            draw_text_clipped(canvas, r.x + (r.w - tw) / 2, r.y + y, r.w - 40, s, st, c);
        };
        draw_star(canvas, r.x + r.w / 2, r.y + 38, 20, 255);
        mid(canvas, 68, t("Vincula este equipo con RionAI", "Link this computer to RionAI", "Vincula aquest equip amb RionAI"), FontStyle::Ui14Bold, look.text);
        match &*l.state.lock() {
            Link::Asking | Link::Linked => mid(canvas, 128, t("Pidiendo un código…", "Asking for a code…", "Demanant un codi…"), FontStyle::Ui14, look.soft),
            Link::Code(req) => {
                mid(canvas, 98, t("En tu móvil u otro ordenador, entra en", "On your phone or another computer, go to", "Al mòbil o en un altre ordinador, entra a"), FontStyle::Ui12, look.soft);
                mid(canvas, 116, &req.url, FontStyle::Ui14Bold, look.accent);
                mid(canvas, 138, t("y escribe este código:", "and type this code:", "i escriu aquest codi:"), FontStyle::Ui12, look.soft);
                mid(canvas, 160, &req.code, FontStyle::Display32, look.text);
            }
            Link::Failed(e) => {
                for (i, line) in flow(&[(clean(e), FontStyle::Ui14, false)], r.w - 50).iter().take(3).enumerate() {
                    let s: String = line.iter().map(|s| s.text.as_str()).collect();
                    mid(canvas, 108 + i as i32 * LINE, &s, FontStyle::Ui14, look.danger);
                }
                let s = t("Pedir otro código", "Ask for another code", "Demana un altre codi");
                let b = Rect::new(r.x + r.w / 2 - 80, r.y + 180, 160, 30);
                fill_rounded_rect(canvas, b.x, b.y, b.w, b.h, 15, look.accent);
                mid(canvas, 187, s, FontStyle::Ui12, Color::rgb(255, 255, 255));
                self.hit(b, Hit::LinkStart);
            }
        }
        let b = Rect::new(r.x + r.w / 2 - 60, r.bottom() - 48, 120, 32);
        fill_rounded_rect(canvas, b.x, b.y, b.w, b.h, 16, if self.hot(b) { look.line } else { look.hover });
        mid(canvas, r.h - 40, t("Cancelar", "Cancel", "Cancel·la"), FontStyle::Ui12, look.text);
        self.hit(b, Hit::LinkClose);
    }
}
