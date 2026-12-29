//! OrbytStyle (`.orst`): hojas de estilo para las apps de OrbytScript, al estilo CSS.
//!
//! ```text
//! $acento: #ff2d55;                     // variables
//! @import "colores.orst";               // otras hojas del paquete
//!
//! app { background: linear-gradient(180deg, #0f172a, #1e1b4b); color: #f8fafc;
//!       accent-color: $acento; font: 14 ui; padding: 20; gap: 12; }
//! card { radius: 18; background: rgba(255,255,255,0.06); border: 1 #ffffff22;
//!        shadow: 0 8 24 #0008; padding: 16; }
//! button.primary:hover { background: lighten($acento, 12); }
//! list_item:odd { background: #ffffff08; }
//! card button { radius: 999; }          // descendiente
//! @dark { … }  @light { … }  @media (max-width: 420) { … }
//! ```
//!
//! En el `.orb`, cualquier widget acepta clases y estilo en línea:
//! `card("Hola") .hero .grande { … }`, `text(msg).class(tipo)`, `button("Ok").style("radius: 0")`.
//! Si una app no trae ningún `.orst`, todo se dibuja con el estilo predeterminado de OrbytOS.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::shapes::{fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::{Canvas, Color, Rect};

use crate::theme::{Theme, ThemeMode};

// ───────────────────────────── element states ─────────────────────────────

pub const ST_HOVER: u32 = 1;
pub const ST_ACTIVE: u32 = 2;
pub const ST_FOCUS: u32 = 4;
pub const ST_ON: u32 = 8;
pub const ST_EMPTY: u32 = 16;

/// Properties that children inherit from their container (like CSS).
const INHERITED: &[&str] = &[
    "color",
    "font-family",
    "font-size",
    "font-weight",
    "text-align",
    "text-transform",
    "letter-spacing",
    "line-height",
    "text-shadow",
    "white-space",
    "accent-color",
    "surface-color",
    "line-color",
    "muted-color",
    "secondary-color",
    "danger-color",
    "success-color",
    "warning-color",
    "caret-color",
    "placeholder-color",
];

// ───────────────────────────── stylesheet ─────────────────────────────

#[derive(Clone, Debug)]
struct Compound {
    elem: Option<String>,
    classes: Vec<String>,
    pseudos: Vec<String>,
}

#[derive(Clone, Debug)]
struct Selector {
    /// Descendant chain: last compound is the element itself.
    parts: Vec<Compound>,
    spec: u32,
}

#[derive(Clone, Debug, PartialEq)]
enum Media {
    Dark,
    Light,
    MaxWidth(i32),
    MinWidth(i32),
}

#[derive(Clone, Debug)]
struct Rule {
    selectors: Vec<Selector>,
    decls: Vec<(String, String)>,
    media: Vec<Media>,
    order: usize,
}

#[derive(Clone, Debug, Default)]
pub struct StyleSheet {
    rules: Vec<Rule>,
    pub vars: BTreeMap<String, String>,
    pub uses_hover: bool,
    /// Parse warnings (shown in the app console).
    pub warnings: Vec<String>,
}

/// One element as seen by the selector engine.
pub struct ElemCtx<'a> {
    pub kind: &'a str,
    pub classes: &'a [String],
    pub states: u32,
    pub index: usize,
    pub count: usize,
}

#[derive(Clone, Debug)]
pub struct Ancestor {
    pub kind: String,
    pub classes: Vec<String>,
    pub states: u32,
}

pub struct Env<'a> {
    pub dark: bool,
    pub width: i32,
    pub overrides: &'a BTreeMap<String, String>,
}

fn strip_comments(src: &str) -> String {
    let b: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut quote: Option<char> = None;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            out.push(c);
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            quote = Some(c);
            out.push(c);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < b.len() && b[i + 1] == '*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == '*' && b[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        if c == '/' && i + 1 < b.len() && b[i + 1] == '/' {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Finds the `}` matching the `{` at `open`.
fn matching_brace(s: &[char], open: usize) -> Option<usize> {
    let mut depth = 0;
    let mut quote: Option<char> = None;
    for (i, &c) in s.iter().enumerate().skip(open) {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_compound(raw: &str) -> Option<Compound> {
    let mut elem = None;
    let mut classes = Vec::new();
    let mut pseudos = Vec::new();
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0;
    let read_name = |i: &mut usize| -> String {
        let mut s = String::new();
        while *i < chars.len() {
            let c = chars[*i];
            if c.is_alphanumeric() || c == '_' || c == '-' {
                s.push(c);
                *i += 1;
            } else if c == '(' {
                // keep pseudo arguments: nth-child(2n+1)
                while *i < chars.len() && chars[*i] != ')' {
                    s.push(chars[*i]);
                    *i += 1;
                }
                if *i < chars.len() {
                    s.push(')');
                    *i += 1;
                }
            } else {
                break;
            }
        }
        s
    };
    if i < chars.len() && chars[i] == '*' {
        i += 1;
    } else if i < chars.len() && (chars[i].is_alphabetic() || chars[i] == '_') {
        let n = read_name(&mut i);
        elem = Some(normalize_elem(&n));
    }
    while i < chars.len() {
        match chars[i] {
            '.' => {
                i += 1;
                let n = read_name(&mut i);
                if n.is_empty() {
                    return None;
                }
                classes.push(n);
            }
            ':' => {
                i += 1;
                if i < chars.len() && chars[i] == ':' {
                    i += 1;
                }
                let n = read_name(&mut i);
                if n.is_empty() {
                    return None;
                }
                pseudos.push(n.to_ascii_lowercase());
            }
            '#' => {
                // #id is treated as a class
                i += 1;
                let n = read_name(&mut i);
                classes.push(n);
            }
            _ => return None,
        }
    }
    Some(Compound { elem, classes, pseudos })
}

fn normalize_elem(n: &str) -> String {
    let l = n.to_ascii_lowercase().replace('-', "_");
    match l.as_str() {
        "body" | "root" | "window" | "html" => String::from("app"),
        "listitem" | "item" | "li" => String::from("list_item"),
        "colorbox" => String::from("color_box"),
        "h1" | "heading" => String::from("title"),
        "p" | "label" => String::from("text"),
        "small" => String::from("muted"),
        "hr" => String::from("divider"),
        "img" => String::from("image"),
        "switch" => String::from("toggle"),
        "range" => String::from("slider"),
        "camera" => String::from("camera_view"),
        "mic" => String::from("mic_meter"),
        "column" | "col" | "stack" => String::from("vstack"),
        "row" => String::from("hstack"),
        _ => l,
    }
}

fn parse_selector(raw: &str) -> Option<Selector> {
    let cleaned = raw.replace('>', " ").replace('+', " ").replace('~', " ");
    let mut parts = Vec::new();
    let mut spec = 0;
    for p in cleaned.split_whitespace() {
        let c = parse_compound(p)?;
        spec += c.elem.is_some() as u32 + 10 * (c.classes.len() + c.pseudos.len()) as u32;
        parts.push(c);
    }
    if parts.is_empty() {
        return None;
    }
    Some(Selector { parts, spec })
}

fn parse_media(raw: &str) -> Vec<Media> {
    let l = raw.to_ascii_lowercase();
    let mut out = Vec::new();
    if l.contains("dark") {
        out.push(Media::Dark);
    }
    if l.contains("light") {
        out.push(Media::Light);
    }
    if l.contains("narrow") {
        out.push(Media::MaxWidth(420));
    }
    if l.contains("wide") {
        out.push(Media::MinWidth(700));
    }
    let num_after = |key: &str| -> Option<i32> {
        let i = l.find(key)? + key.len();
        let rest = l[i..].trim_start_matches(|c: char| c == ':' || c == ' ');
        let n: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        n.parse().ok()
    };
    if let Some(n) = num_after("max-width") {
        out.push(Media::MaxWidth(n));
    }
    if let Some(n) = num_after("min-width") {
        out.push(Media::MinWidth(n));
    }
    out
}

fn split_decls(body: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut paren = 0;
    let mut items = Vec::new();
    for c in body.chars() {
        if let Some(q) = quote {
            cur.push(c);
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                quote = Some(c);
                cur.push(c);
            }
            '(' => {
                paren += 1;
                cur.push(c);
            }
            ')' => {
                paren -= 1;
                cur.push(c);
            }
            ';' | '\n' if paren <= 0 => {
                items.push(core::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    items.push(cur);
    for it in items {
        let it = it.trim();
        if it.is_empty() {
            continue;
        }
        let sep = match (it.find(':'), it.find('=')) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            _ => continue,
        };
        let k = it[..sep].trim().to_ascii_lowercase().replace('_', "-");
        let v = it[sep + 1..].trim().trim_end_matches("!important").trim().to_string();
        if !k.is_empty() {
            for (ek, ev) in expand_shorthand(&k, &v) {
                out.push((ek, ev));
            }
        }
    }
    out
}

fn split_values(v: &str) -> Vec<String> {
    // splits on whitespace outside parentheses/quotes
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut paren = 0;
    let mut quote: Option<char> = None;
    for c in v.chars() {
        if let Some(q) = quote {
            cur.push(c);
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                quote = Some(c);
                cur.push(c);
            }
            '(' => {
                paren += 1;
                cur.push(c);
            }
            ')' => {
                paren -= 1;
                cur.push(c);
            }
            c if c.is_whitespace() && paren == 0 => {
                if !cur.is_empty() {
                    out.push(core::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn is_lengthish(s: &str) -> bool {
    let t = s.trim_end_matches("px");
    !t.is_empty() && t.trim_start_matches('-').chars().all(|c| c.is_ascii_digit())
}

/// Expands CSS-like shorthands (padding, margin, border, font, background…) into longhands.
fn expand_shorthand(k: &str, v: &str) -> Vec<(String, String)> {
    let one = |k: &str, v: &str| alloc::vec![(String::from(k), String::from(v))];
    let four = |prefix: &str, v: &str| -> Vec<(String, String)> {
        let p = split_values(v);
        let (t, r, b, l) = match p.len() {
            0 => return Vec::new(),
            1 => (p[0].clone(), p[0].clone(), p[0].clone(), p[0].clone()),
            2 => (p[0].clone(), p[1].clone(), p[0].clone(), p[1].clone()),
            3 => (p[0].clone(), p[1].clone(), p[2].clone(), p[1].clone()),
            _ => (p[0].clone(), p[1].clone(), p[2].clone(), p[3].clone()),
        };
        alloc::vec![
            (alloc::format!("{}-top", prefix), t),
            (alloc::format!("{}-right", prefix), r),
            (alloc::format!("{}-bottom", prefix), b),
            (alloc::format!("{}-left", prefix), l),
        ]
    };
    let border = |prefix: &str, v: &str| -> Vec<(String, String)> {
        let mut out = Vec::new();
        for part in split_values(v) {
            let pl = part.to_ascii_lowercase();
            if pl == "none" || pl == "0" {
                out.push((alloc::format!("{}-width", prefix), String::from("0")));
            } else if is_lengthish(&part) {
                out.push((alloc::format!("{}-width", prefix), part));
            } else if matches!(pl.as_str(), "solid" | "dashed" | "dotted" | "double") {
                out.push((alloc::format!("{}-style", prefix), pl));
            } else {
                out.push((alloc::format!("{}-color", prefix), part));
            }
        }
        out
    };
    match k {
        "padding" => four("padding", v),
        "margin" => four("margin", v),
        "padding-x" | "padding-inline" => alloc::vec![(String::from("padding-left"), String::from(v)), (String::from("padding-right"), String::from(v))],
        "padding-y" | "padding-block" => alloc::vec![(String::from("padding-top"), String::from(v)), (String::from("padding-bottom"), String::from(v))],
        "margin-x" | "margin-inline" => alloc::vec![(String::from("margin-left"), String::from(v)), (String::from("margin-right"), String::from(v))],
        "margin-y" | "margin-block" => alloc::vec![(String::from("margin-top"), String::from(v)), (String::from("margin-bottom"), String::from(v))],
        "border" => border("border", v),
        "border-bottom" | "underline" => border("border-bottom", v),
        "border-top" => border("border-top", v),
        "border-left" => border("border-left", v),
        "border-right" => border("border-right", v),
        "outline" => border("outline", v),
        "border-radius" | "corner-radius" | "rounded" => one("radius", v),
        "bg" | "background-color" => one("background", v),
        "fg" | "text-color" | "foreground" => one("color", v),
        "box-shadow" | "drop-shadow" => one("shadow", v),
        "glow" => {
            // glow: 16 #ff00aa  → centered colored shadow
            let p = split_values(v);
            let (blur, col) = match p.len() {
                0 => (String::from("12"), String::from("accent")),
                1 if is_lengthish(&p[0]) => (p[0].clone(), String::from("accent")),
                1 => (String::from("12"), p[0].clone()),
                _ => (p[0].clone(), p[1].clone()),
            };
            one("shadow", &alloc::format!("0 0 {} {}", blur, col))
        }
        "font" => {
            let mut out = Vec::new();
            for part in split_values(v) {
                let pl = part.to_ascii_lowercase();
                if is_lengthish(&pl) {
                    out.push((String::from("font-size"), pl));
                } else if matches!(pl.as_str(), "bold" | "normal" | "regular" | "600" | "700" | "800" | "900") {
                    out.push((String::from("font-weight"), pl));
                } else if matches!(pl.as_str(), "small" | "medium" | "large" | "xlarge" | "huge" | "hero" | "big") {
                    out.push((String::from("font-size"), pl));
                } else {
                    out.push((String::from("font-family"), pl));
                }
            }
            out
        }
        "size" => alloc::vec![(String::from("width"), String::from(v)), (String::from("height"), String::from(v))],
        "align" | "justify-self" | "align-self" => one("align", v),
        "text-decoration-line" => one("text-decoration", v),
        "accent" => one("accent-color", v),
        "surface" => one("surface-color", v),
        "line" | "divider-color" => one("line-color", v),
        "muted" => one("muted-color", v),
        _ => one(k, v),
    }
}

impl StyleSheet {
    /// Parses `.orst` source. `@import "x.orst"` entries are returned so the loader can append them.
    pub fn parse_into(&mut self, src: &str, imports: &mut Vec<String>) {
        let clean = strip_comments(src);
        let chars: Vec<char> = clean.chars().collect();
        self.parse_block(&chars, 0, chars.len(), &[], imports);
    }

    fn parse_block(&mut self, s: &[char], start: usize, end: usize, media: &[Media], imports: &mut Vec<String>) {
        let mut i = start;
        while i < end {
            // skip whitespace and stray semicolons
            while i < end && (s[i].is_whitespace() || s[i] == ';') {
                i += 1;
            }
            if i >= end {
                break;
            }
            // variables: $name: value;   or  --name: value;
            if s[i] == '$' || (s[i] == '-' && i + 1 < end && s[i + 1] == '-' && !s[i..end].iter().take_while(|&&c| c != ';' && c != '\n').any(|&c| c == '{')) {
                let line_end = (i..end).find(|&j| s[j] == ';' || s[j] == '\n').unwrap_or(end);
                let line: String = s[i..line_end].iter().collect();
                let body = line.trim_start_matches('$').trim_start_matches("--");
                if let Some(sep) = body.find(|c| c == ':' || c == '=') {
                    let name = body[..sep].trim().to_string();
                    let val = body[sep + 1..].trim().to_string();
                    if !name.is_empty() {
                        self.vars.insert(name, val);
                    }
                }
                i = line_end + 1;
                continue;
            }
            // at-rules
            if s[i] == '@' {
                let brace = (i..end).find(|&j| s[j] == '{' || s[j] == ';');
                match brace {
                    Some(j) if s[j] == ';' => {
                        let line: String = s[i..j].iter().collect();
                        if let Some(rest) = line.strip_prefix("@import") {
                            let p = rest.trim().trim_matches(|c| c == '"' || c == '\'').trim_start_matches("url(").trim_end_matches(')').trim_matches(|c| c == '"' || c == '\'');
                            if !p.is_empty() {
                                imports.push(String::from(p));
                            }
                        }
                        i = j + 1;
                    }
                    Some(j) => {
                        let head: String = s[i..j].iter().collect();
                        let close = matching_brace(s, j).unwrap_or(end);
                        let mut m: Vec<Media> = media.to_vec();
                        m.extend(parse_media(&head));
                        self.parse_block(s, j + 1, close.min(end), &m, imports);
                        i = close + 1;
                    }
                    None => break,
                }
                continue;
            }
            // rule: selectors { decls }
            let Some(open) = (i..end).find(|&j| s[j] == '{') else {
                let rest: String = s[i..end].iter().collect();
                if !rest.trim().is_empty() {
                    self.warnings.push(alloc::format!("OrbytStyle: texto sin regla: '{}'", rest.trim().chars().take(30).collect::<String>()));
                }
                break;
            };
            let close = matching_brace(s, open).unwrap_or(end);
            let sel_raw: String = s[i..open].iter().collect();
            let body: String = s[open + 1..close.min(end)].iter().collect();
            let mut selectors = Vec::new();
            for part in sel_raw.split(',') {
                if part.trim().is_empty() {
                    continue;
                }
                match parse_selector(part.trim()) {
                    Some(sel) => {
                        if sel.parts.iter().any(|c| c.pseudos.iter().any(|p| p == "hover" || p == "active" || p == "pressed")) {
                            self.uses_hover = true;
                        }
                        selectors.push(sel)
                    }
                    None => self.warnings.push(alloc::format!("OrbytStyle: selector no válido '{}'", part.trim())),
                }
            }
            if !selectors.is_empty() {
                let order = self.rules.len();
                self.rules.push(Rule { selectors, decls: split_decls(&body), media: media.to_vec(), order });
            }
            i = close + 1;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    fn compound_matches(c: &Compound, kind: &str, classes: &[String], states: u32, index: usize, count: usize) -> bool {
        if let Some(e) = &c.elem {
            if e != kind {
                // generic groups
                let ok = match e.as_str() {
                    "container" | "box" => matches!(kind, "vstack" | "hstack" | "grid" | "card" | "scroll"),
                    "control" | "field" => matches!(kind, "input" | "textarea"),
                    "label" => matches!(kind, "title" | "text" | "muted"),
                    _ => false,
                };
                if !ok {
                    return false;
                }
            }
        }
        if !c.classes.iter().all(|cl| classes.iter().any(|x| x == cl)) {
            return false;
        }
        for p in &c.pseudos {
            let ok = match p.as_str() {
                "hover" => states & ST_HOVER != 0,
                "active" | "pressed" => states & ST_ACTIVE != 0,
                "focus" | "focused" | "editing" => states & ST_FOCUS != 0,
                "on" | "checked" | "selected" | "current" => states & ST_ON != 0,
                "off" | "unchecked" => states & ST_ON == 0,
                "empty" => states & ST_EMPTY != 0,
                "filled" => states & ST_EMPTY == 0,
                "first" | "first-child" => index == 0,
                "last" | "last-child" => count > 0 && index + 1 == count,
                "only" | "only-child" => count == 1,
                "odd" => index % 2 == 0,
                "even" => index % 2 == 1,
                p if p.starts_with("nth-child(") || p.starts_with("nth(") => {
                    let arg = p.split('(').nth(1).unwrap_or("").trim_end_matches(')').trim();
                    nth_matches(arg, index + 1)
                }
                _ => false,
            };
            if !ok {
                return false;
            }
        }
        true
    }

    fn selector_matches(sel: &Selector, el: &ElemCtx, ancestors: &[Ancestor]) -> bool {
        let n = sel.parts.len();
        if !Self::compound_matches(&sel.parts[n - 1], el.kind, el.classes, el.states, el.index, el.count) {
            return false;
        }
        // descendant chain: match the remaining compounds right-to-left against ancestors
        let mut ai = ancestors.len();
        for c in sel.parts[..n - 1].iter().rev() {
            let mut found = false;
            while ai > 0 {
                ai -= 1;
                let a = &ancestors[ai];
                if Self::compound_matches(c, &a.kind, &a.classes, a.states, 0, 0) {
                    found = true;
                    break;
                }
            }
            if !found {
                return false;
            }
        }
        true
    }

    /// Cascade: inherited values from `parent`, then matching rules by (specificity, order), then inline.
    pub fn compute(&self, el: &ElemCtx, ancestors: &[Ancestor], parent: &Computed, env: &Env, inline: Option<&str>) -> Computed {
        let mut out = Computed::default();
        for &k in INHERITED {
            if let Some(v) = parent.map.get(k) {
                out.map.insert(String::from(k), v.clone());
            }
        }
        out.opacity = parent.opacity;
        let mut hits: Vec<(u32, usize, &Rule)> = Vec::new();
        for r in &self.rules {
            if !r.media.iter().all(|m| match m {
                Media::Dark => env.dark,
                Media::Light => !env.dark,
                Media::MaxWidth(n) => env.width <= *n,
                Media::MinWidth(n) => env.width >= *n,
            }) {
                continue;
            }
            let mut best = None;
            for sel in &r.selectors {
                if Self::selector_matches(sel, el, ancestors) {
                    best = Some(best.map_or(sel.spec, |b: u32| b.max(sel.spec)));
                }
            }
            if let Some(spec) = best {
                hits.push((spec, r.order, r));
            }
        }
        hits.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        let mut own: BTreeMap<String, String> = BTreeMap::new();
        for (_, _, r) in hits {
            for (k, v) in &r.decls {
                own.insert(k.clone(), v.clone());
            }
        }
        if let Some(inl) = inline {
            for (k, v) in split_decls(inl) {
                own.insert(k, v);
            }
        }
        for (k, v) in own {
            let v = self.subst_vars(&v, env.overrides);
            if v.eq_ignore_ascii_case("inherit") {
                if let Some(pv) = parent.map.get(&k) {
                    out.map.insert(k, pv.clone());
                }
                continue;
            }
            if k == "opacity" {
                let o = parse_opacity(&v);
                out.opacity = ((out.opacity as u32 * o as u32) / 255) as u8;
                continue;
            }
            out.own.insert(k.clone());
            out.map.insert(k, v);
        }
        out
    }

    fn subst_vars(&self, v: &str, overrides: &BTreeMap<String, String>) -> String {
        if !v.contains('$') && !v.contains("var(") {
            return String::from(v);
        }
        let mut cur = String::from(v);
        for _ in 0..4 {
            if !cur.contains('$') && !cur.contains("var(") {
                break;
            }
            let mut out = String::new();
            let ch: Vec<char> = cur.chars().collect();
            let mut i = 0;
            while i < ch.len() {
                let is_var_fn = ch[i] == 'v' && ch[i..].iter().take(6).collect::<String>().starts_with("var(--");
                if ch[i] == '$' || is_var_fn {
                    let mut j = if is_var_fn { i + 6 } else { i + 1 };
                    let mut name = String::new();
                    while j < ch.len() && (ch[j].is_alphanumeric() || ch[j] == '_' || ch[j] == '-') {
                        name.push(ch[j]);
                        j += 1;
                    }
                    if is_var_fn && j < ch.len() && ch[j] == ')' {
                        j += 1;
                    }
                    let val = overrides.get(&name).or_else(|| self.vars.get(&name)).cloned();
                    match val {
                        Some(vv) => out.push_str(&vv),
                        None => {
                            for c in &ch[i..j] {
                                out.push(*c);
                            }
                        }
                    }
                    i = j;
                } else {
                    out.push(ch[i]);
                    i += 1;
                }
            }
            cur = out;
        }
        cur
    }
}

fn nth_matches(arg: &str, pos: usize) -> bool {
    let a = arg.replace(' ', "");
    match a.as_str() {
        "odd" => return pos % 2 == 1,
        "even" => return pos % 2 == 0,
        _ => {}
    }
    if let Some(npos) = a.find('n') {
        let coef_s = &a[..npos];
        let coef: i64 = match coef_s {
            "" | "+" => 1,
            "-" => -1,
            s => s.parse().unwrap_or(1),
        };
        let off: i64 = a[npos + 1..].trim_start_matches('+').parse().unwrap_or(0);
        let p = pos as i64;
        if coef == 0 {
            return p == off;
        }
        let d = p - off;
        return d % coef == 0 && d / coef >= 0;
    }
    a.parse::<usize>().map(|n| n == pos).unwrap_or(false)
}

fn parse_opacity(v: &str) -> u8 {
    let t = v.trim();
    if let Some(p) = t.strip_suffix('%') {
        return (p.trim().parse::<u32>().unwrap_or(100).min(100) * 255 / 100) as u8;
    }
    if t.contains('.') {
        return (parse_frac(t) * 255 / 1000).min(255) as u8;
    }
    let n = t.parse::<u32>().unwrap_or(100);
    if n <= 1 {
        (n * 255) as u8
    } else {
        (n.min(100) * 255 / 100) as u8
    }
}

/// "0.35" → 350 (thousandths).
fn parse_frac(t: &str) -> u32 {
    let (ip, fp) = t.split_once('.').unwrap_or((t, ""));
    let i: u32 = ip.trim().parse().unwrap_or(0);
    let mut f = 0u32;
    let mut scale = 100;
    for c in fp.chars().take(3) {
        if let Some(d) = c.to_digit(10) {
            f += d * scale;
            scale /= 10;
        }
    }
    i * 1000 + f
}

// ───────────────────────────── computed style ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Align {
    Left,
    Center,
    Right,
    Stretch,
}

#[derive(Clone, Debug)]
pub enum Fill {
    None,
    Solid(Color),
    /// angle in degrees (CSS: 0 = to top, 90 = to right, 180 = to bottom)
    Linear(i32, Vec<Color>),
    Radial(Vec<Color>),
    Image(String, String),
}

#[derive(Clone, Copy, Debug)]
pub struct Shadow {
    pub dx: i32,
    pub dy: i32,
    pub blur: i32,
    pub spread: i32,
    pub color: Color,
    pub inset: bool,
}

#[derive(Clone, Debug)]
pub struct Computed {
    pub map: BTreeMap<String, String>,
    /// Keys set on this element itself (not inherited).
    pub own: BTreeSet<String>,
    pub opacity: u8,
}

impl Default for Computed {
    fn default() -> Self {
        Self { map: BTreeMap::new(), own: BTreeSet::new(), opacity: 255 }
    }
}

impl Computed {
    pub fn get(&self, k: &str) -> Option<&str> {
        self.map.get(k).map(|s| s.as_str())
    }

    pub fn has(&self, k: &str) -> bool {
        self.map.contains_key(k)
    }

    /// Color only if it was set on this very element (not inherited from a container).
    pub fn own_color(&self, k: &str, def: Color, th: &Theme) -> Color {
        if self.own.contains(k) {
            self.color(k, def, th)
        } else {
            self.fade(def)
        }
    }

    /// True if the element sets any box decoration (background, border, shadow, padding…).
    pub fn has_box(&self) -> bool {
        self.own.iter().any(|k| {
            k == "background" || k == "shadow" || k.starts_with("border") || k.starts_with("padding") || k == "outline-width" || k == "background-image"
        })
    }

    pub fn fade(&self, c: Color) -> Color {
        if self.opacity == 255 {
            c
        } else {
            Color::rgba(c.r, c.g, c.b, ((c.a as u32 * self.opacity as u32) / 255) as u8)
        }
    }

    pub fn color(&self, k: &str, def: Color, th: &Theme) -> Color {
        let c = self.get(k).and_then(|v| parse_color(v, th, self)).unwrap_or(def);
        self.fade(c)
    }

    pub fn color_opt(&self, k: &str, th: &Theme) -> Option<Color> {
        self.get(k).and_then(|v| parse_color(v, th, self)).map(|c| self.fade(c))
    }

    pub fn int(&self, k: &str, def: i32) -> i32 {
        self.get(k).and_then(parse_len).unwrap_or(def)
    }

    /// Like `int`, but a percentage is resolved against `base`.
    pub fn len_of(&self, k: &str, base: i32) -> Option<i32> {
        let v = self.get(k)?.trim();
        if v == "auto" || v == "none" {
            return None;
        }
        if v == "full" || v == "fill" || v == "100%" {
            return Some(base);
        }
        if let Some(p) = v.strip_suffix('%') {
            let n: i32 = p.trim().parse().ok()?;
            return Some(base * n / 100);
        }
        parse_len(v)
    }

    pub fn is(&self, k: &str, val: &str) -> bool {
        self.get(k).map(|v| v.trim().eq_ignore_ascii_case(val)).unwrap_or(false)
    }

    pub fn hidden(&self) -> bool {
        self.is("display", "none") || self.is("visible", "false")
    }

    pub fn invisible(&self) -> bool {
        self.is("visibility", "hidden")
    }

    pub fn pad(&self, def: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
        (
            self.int("padding-top", def.0),
            self.int("padding-right", def.1),
            self.int("padding-bottom", def.2),
            self.int("padding-left", def.3),
        )
    }

    pub fn margin(&self) -> (i32, i32, i32, i32) {
        (
            self.int("margin-top", 0),
            self.int("margin-right", 0),
            self.int("margin-bottom", 0),
            self.int("margin-left", 0),
        )
    }

    pub fn radius(&self, def: i32) -> i32 {
        self.int("radius", def)
    }

    pub fn fill(&self, k: &str, def: Fill, th: &Theme) -> Fill {
        let Some(v) = self.get(k) else { return self.fade_fill(def) };
        let f = parse_fill(v, th, self).unwrap_or(def);
        self.fade_fill(f)
    }

    fn fade_fill(&self, f: Fill) -> Fill {
        if self.opacity == 255 {
            return f;
        }
        match f {
            Fill::Solid(c) => Fill::Solid(self.fade(c)),
            Fill::Linear(a, v) => Fill::Linear(a, v.into_iter().map(|c| self.fade(c)).collect()),
            Fill::Radial(v) => Fill::Radial(v.into_iter().map(|c| self.fade(c)).collect()),
            other => other,
        }
    }

    pub fn shadow(&self, th: &Theme) -> Option<Shadow> {
        let v = self.get("shadow")?;
        let s = parse_shadow(v, th, self)?;
        Some(Shadow { color: self.fade(s.color), ..s })
    }

    pub fn text_shadow(&self, th: &Theme) -> Option<Shadow> {
        let v = self.get("text-shadow")?;
        let s = parse_shadow(v, th, self)?;
        Some(Shadow { color: self.fade(s.color), ..s })
    }

    pub fn font(&self, def: FontStyle) -> FontStyle {
        let fam = self.get("font-family").map(|s| s.trim().trim_matches('"').to_ascii_lowercase());
        let size = self.get("font-size").map(|s| s.trim().to_ascii_lowercase());
        let weight = self.get("font-weight").map(|s| s.trim().to_ascii_lowercase());
        if fam.is_none() && size.is_none() && weight.is_none() {
            return def;
        }
        let def_px = match def {
            FontStyle::Ui12 => 12,
            FontStyle::Ui14 | FontStyle::Ui14Bold | FontStyle::Mono14 => 14,
            FontStyle::Display32 => 32,
            FontStyle::Hero56 => 56,
            FontStyle::Clock120 => 120,
        };
        let px = match size.as_deref() {
            Some("small") | Some("xs") | Some("sm") => 12,
            Some("medium") | Some("md") | Some("normal") => 14,
            Some("large") | Some("lg") | Some("big") | Some("xlarge") | Some("xl") => 32,
            Some("huge") | Some("hero") | Some("xxl") => 56,
            Some(s) => parse_len(s).unwrap_or(def_px),
            None => def_px,
        };
        let bold = match weight.as_deref() {
            Some("bold") | Some("600") | Some("700") | Some("800") | Some("900") | Some("bolder") => true,
            Some(_) => false,
            None => def == FontStyle::Ui14Bold,
        };
        let mono = matches!(fam.as_deref(), Some("mono") | Some("monospace") | Some("code") | Some("consolas"));
        let display = matches!(fam.as_deref(), Some("display") | Some("rounded") | Some("heading"));
        if mono {
            return FontStyle::Mono14;
        }
        if px >= 44 {
            FontStyle::Hero56
        } else if px >= 22 || display {
            FontStyle::Display32
        } else if px >= 13 {
            if bold {
                FontStyle::Ui14Bold
            } else {
                FontStyle::Ui14
            }
        } else if bold {
            FontStyle::Ui14Bold
        } else {
            FontStyle::Ui12
        }
    }

    pub fn align(&self, k: &str, def: Align) -> Align {
        match self.get(k).map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("left") | Some("start") | Some("leading") => Align::Left,
            Some("center") | Some("middle") => Align::Center,
            Some("right") | Some("end") | Some("trailing") => Align::Right,
            Some("stretch") | Some("full") | Some("fill") => Align::Stretch,
            _ => def,
        }
    }

    pub fn transform(&self, s: &str) -> String {
        match self.get("text-transform").map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("uppercase") | Some("upper") => s.to_uppercase(),
            Some("lowercase") | Some("lower") => s.to_lowercase(),
            Some("capitalize") => {
                let mut out = String::with_capacity(s.len());
                let mut start = true;
                for c in s.chars() {
                    if start && c.is_alphabetic() {
                        out.extend(c.to_uppercase());
                        start = false;
                    } else {
                        out.push(c);
                        if c.is_whitespace() {
                            start = true;
                        }
                    }
                }
                out
            }
            _ => String::from(s),
        }
    }

    pub fn wraps(&self) -> bool {
        matches!(
            self.get("white-space").map(|s| s.trim().to_ascii_lowercase()).as_deref(),
            Some("normal") | Some("wrap") | Some("pre-wrap") | Some("break")
        ) || self.is("wrap", "true")
    }

    /// Color without opacity applied (use as a default for `color`/`fill`, which fade once).
    pub fn raw(&self, k: &str, def: Color, th: &Theme) -> Color {
        self.get(k).and_then(|v| parse_color(v, th, self)).unwrap_or(def)
    }

    // Palette (inheritable) with OrbytOS defaults — raw (not faded).
    pub fn accent(&self, th: &Theme) -> Color {
        self.raw("accent-color", th.accent, th)
    }
    pub fn surface(&self, th: &Theme) -> Color {
        self.raw("surface-color", th.surface_elevated, th)
    }
    pub fn line(&self, th: &Theme) -> Color {
        self.raw("line-color", th.divider, th)
    }
    pub fn muted(&self, th: &Theme) -> Color {
        self.raw("muted-color", th.text_muted, th)
    }
    pub fn secondary(&self, th: &Theme) -> Color {
        self.raw("secondary-color", th.text_secondary, th)
    }
    /// Text color (inherited `color`), faded.
    pub fn fg(&self, th: &Theme) -> Color {
        self.color("color", th.text_primary, th)
    }
    /// `color` only if set on this element, else `def` — faded.
    pub fn own_fg(&self, def: Color, th: &Theme) -> Color {
        self.own_color("color", def, th)
    }

    /// prefix/suffix + text-transform.
    pub fn decorate(&self, s: &str) -> String {
        let unq = |v: &str| String::from(v.trim().trim_matches(|c| c == '"' || c == '\''));
        let mut out = String::new();
        if let Some(p) = self.get("prefix").or_else(|| self.get("content-before")) {
            out.push_str(&unq(p));
        }
        out.push_str(s);
        if let Some(p) = self.get("suffix").or_else(|| self.get("content-after")) {
            out.push_str(&unq(p));
        }
        if let Some(c) = self.get("content") {
            out = unq(c);
        }
        self.transform(&out)
    }

    /// Font from `<prefix>-size` / `<prefix>-weight` / `<prefix>-font` (e.g. title-size on a card).
    pub fn sub_font(&self, prefix: &str, def: FontStyle) -> FontStyle {
        let mut c = Computed::default();
        for (k, ck) in [("size", "font-size"), ("weight", "font-weight"), ("font", "font-family")] {
            if let Some(v) = self.get(&alloc::format!("{}-{}", prefix, k)) {
                c.map.insert(String::from(ck), String::from(v));
            }
        }
        c.font(def)
    }
}

// ───────────────────────────── value parsing ─────────────────────────────

pub fn parse_len(v: &str) -> Option<i32> {
    let t = v.trim().trim_end_matches("px").trim();
    if t.is_empty() {
        return None;
    }
    if let Some(r) = t.strip_suffix("rem").or_else(|| t.strip_suffix("em")) {
        return Some((parse_frac(r.trim()) as i32 * 14) / 1000);
    }
    if t.contains('.') {
        let neg = t.starts_with('-');
        let n = (parse_frac(t.trim_start_matches('-')) as i32 + 500) / 1000;
        return Some(if neg { -n } else { n });
    }
    t.parse::<i32>().ok()
}

fn hex2(s: &str) -> Option<u8> {
    u8::from_str_radix(s, 16).ok()
}

fn named_color(n: &str) -> Option<Color> {
    let c = |r, g, b| Some(Color::rgb(r, g, b));
    match n {
        "white" => c(255, 255, 255),
        "black" => c(0, 0, 0),
        "red" => c(239, 68, 68),
        "green" => c(34, 197, 94),
        "blue" => c(59, 130, 246),
        "yellow" => c(250, 204, 21),
        "orange" => c(249, 115, 22),
        "amber" => c(245, 158, 11),
        "purple" => c(168, 85, 247),
        "violet" => c(139, 92, 246),
        "indigo" => c(99, 102, 241),
        "pink" => c(236, 72, 153),
        "rose" => c(244, 63, 94),
        "fuchsia" | "magenta" => c(217, 70, 239),
        "cyan" | "aqua" => c(6, 182, 212),
        "teal" => c(20, 184, 166),
        "emerald" => c(16, 185, 129),
        "lime" => c(132, 204, 22),
        "sky" => c(14, 165, 233),
        "gray" | "grey" => c(128, 128, 128),
        "slate" => c(100, 116, 139),
        "zinc" => c(113, 113, 122),
        "stone" => c(120, 113, 108),
        "silver" => c(192, 192, 192),
        "navy" => c(0, 0, 128),
        "maroon" => c(128, 0, 0),
        "olive" => c(128, 128, 0),
        "brown" => c(139, 69, 19),
        "gold" => c(255, 215, 0),
        "coral" => c(255, 127, 80),
        "salmon" => c(250, 128, 114),
        "crimson" => c(220, 20, 60),
        "turquoise" => c(64, 224, 208),
        "beige" => c(245, 245, 220),
        "ivory" => c(255, 255, 240),
        "khaki" => c(240, 230, 140),
        "lavender" => c(230, 230, 250),
        "mint" => c(152, 255, 152),
        "chocolate" => c(210, 105, 30),
        "tomato" => c(255, 99, 71),
        "plum" => c(221, 160, 221),
        "orchid" => c(218, 112, 214),
        "peach" => c(255, 218, 185),
        "cream" => c(255, 253, 208),
        "charcoal" => c(54, 69, 79),
        "midnight" => c(25, 25, 112),
        "transparent" | "none" | "clear" => Some(Color::rgba(0, 0, 0, 0)),
        _ => None,
    }
}

fn fn_args(v: &str) -> Option<(String, Vec<String>)> {
    let open = v.find('(')?;
    let close = v.rfind(')')?;
    if close < open {
        return None;
    }
    let name = v[..open].trim().to_ascii_lowercase();
    let inner = &v[open + 1..close];
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut depth = 0;
    for c in inner.chars() {
        match c {
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => args.push(core::mem::take(&mut cur).trim().to_string()),
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        args.push(cur.trim().to_string());
    }
    Some((name, args))
}

fn num_u8(s: &str) -> u8 {
    let t = s.trim();
    if let Some(p) = t.strip_suffix('%') {
        return (p.trim().parse::<u32>().unwrap_or(0).min(100) * 255 / 100) as u8;
    }
    t.parse::<u32>().unwrap_or(0).min(255) as u8
}

fn alpha_u8(s: &str) -> u8 {
    let t = s.trim();
    if t.ends_with('%') || t.contains('.') {
        return parse_opacity(t);
    }
    let n = t.parse::<u32>().unwrap_or(255);
    if n <= 1 {
        (n * 255) as u8
    } else {
        n.min(255) as u8
    }
}

fn hsl_to_rgb(h: i32, s: i32, l: i32) -> (u8, u8, u8) {
    // h 0..360, s,l 0..100 (integer math)
    let h = ((h % 360) + 360) % 360;
    let s = s.clamp(0, 100);
    let l = l.clamp(0, 100);
    let c = (100 - (2 * l - 100).abs()) * s / 100; // 0..100
    let hp = h * 1000 / 60; // 0..6000
    let x = c * (1000 - ((hp % 2000) - 1000).abs()) / 1000;
    let (r1, g1, b1) = match hp / 1000 {
        0 => (c, x, 0),
        1 => (x, c, 0),
        2 => (0, c, x),
        3 => (0, x, c),
        4 => (x, 0, c),
        _ => (c, 0, x),
    };
    let m = l - c / 2;
    let f = |v: i32| (((v + m) * 255 + 50) / 100).clamp(0, 255) as u8;
    (f(r1), f(g1), f(b1))
}

pub fn parse_color(v: &str, th: &Theme, st: &Computed) -> Option<Color> {
    let t = v.trim();
    let l = t.to_ascii_lowercase();
    if let Some(h) = l.strip_prefix('#') {
        return match h.len() {
            3 | 4 => {
                let d: Vec<u8> = h.chars().filter_map(|c| c.to_digit(16).map(|d| d as u8 * 17)).collect();
                if d.len() != h.len() {
                    return None;
                }
                Some(Color::rgba(d[0], d[1], d[2], *d.get(3).unwrap_or(&255)))
            }
            6 => Some(Color::rgb(hex2(&h[0..2])?, hex2(&h[2..4])?, hex2(&h[4..6])?)),
            8 => Some(Color::rgba(hex2(&h[0..2])?, hex2(&h[2..4])?, hex2(&h[4..6])?, hex2(&h[6..8])?)),
            _ => None,
        };
    }
    // theme / palette keywords
    match l.as_str() {
        "accent" | "accent-color" | "tint" => return Some(st.map.get("accent-color").and_then(|v| if v.trim() == "accent" { None } else { parse_color(v, th, &Computed::default()) }).unwrap_or(th.accent)),
        "text" | "primary" | "foreground" => return Some(th.text_primary),
        "secondary" | "text-secondary" => return Some(th.text_secondary),
        "muted" | "text-muted" => return Some(th.text_muted),
        "surface" | "card" => return Some(th.surface_elevated),
        "hover" | "surface-hover" => return Some(th.surface_hover),
        "divider" | "border" | "line" => return Some(th.divider),
        "window" | "background" | "bg" => return Some(th.window_bg),
        "sidebar" => return Some(th.sidebar_bg),
        "currentcolor" => return st.map.get("color").and_then(|v| parse_color(v, th, &Computed::default())).or(Some(th.text_primary)),
        _ => {}
    }
    if let Some(c) = named_color(&l) {
        return Some(c);
    }
    let (name, args) = fn_args(&l)?;
    match name.as_str() {
        "rgb" | "rgba" => {
            let a: Vec<String> = if args.len() == 1 { split_values(&args[0].replace('/', " ")) } else { args };
            if a.len() < 3 {
                return None;
            }
            Some(Color::rgba(num_u8(&a[0]), num_u8(&a[1]), num_u8(&a[2]), a.get(3).map(|s| alpha_u8(s)).unwrap_or(255)))
        }
        "hsl" | "hsla" => {
            let a: Vec<String> = if args.len() == 1 { split_values(&args[0].replace('/', " ")) } else { args };
            if a.len() < 3 {
                return None;
            }
            let n = |s: &str| s.trim().trim_end_matches('%').trim_end_matches("deg").parse::<i32>().unwrap_or(0);
            let (r, g, b) = hsl_to_rgb(n(&a[0]), n(&a[1]), n(&a[2]));
            Some(Color::rgba(r, g, b, a.get(3).map(|s| alpha_u8(s)).unwrap_or(255)))
        }
        "lighten" | "darken" | "alpha" | "fade" | "opacity" | "with-alpha" => {
            let base = parse_color(args.first()?, th, st)?;
            let amt = args.get(1).map(|s| s.trim().trim_end_matches('%').to_string()).unwrap_or_else(|| String::from("10"));
            match name.as_str() {
                "lighten" => {
                    let p = parse_len(&amt).unwrap_or(10).clamp(0, 100) as u8;
                    Some(base.lerp(Color::rgba(255, 255, 255, base.a), (p as u32 * 255 / 100) as u8))
                }
                "darken" => {
                    let p = parse_len(&amt).unwrap_or(10).clamp(0, 100) as u8;
                    Some(base.lerp(Color::rgba(0, 0, 0, base.a), (p as u32 * 255 / 100) as u8))
                }
                _ => Some(Color::rgba(base.r, base.g, base.b, alpha_u8(args.get(1).map(|s| s.as_str()).unwrap_or("1")))),
            }
        }
        "mix" => {
            let a = parse_color(args.first()?, th, st)?;
            let b = parse_color(args.get(1)?, th, st)?;
            let p = args.get(2).and_then(|s| parse_len(s.trim_end_matches('%'))).unwrap_or(50).clamp(0, 100);
            Some(a.lerp(b, (p as u32 * 255 / 100) as u8))
        }
        _ => None,
    }
}

fn parse_angle(s: &str) -> Option<i32> {
    let l = s.trim().to_ascii_lowercase();
    if let Some(d) = l.strip_suffix("deg") {
        return d.trim().parse().ok();
    }
    if let Some(t) = l.strip_suffix("turn") {
        return Some((parse_frac(t.trim()) as i32 * 360) / 1000);
    }
    let dir = l.trim_start_matches("to ").trim();
    Some(match dir {
        "top" | "up" => 0,
        "top right" | "right top" => 45,
        "right" | "horizontal" => 90,
        "bottom right" | "right bottom" | "diagonal" => 135,
        "bottom" | "down" | "vertical" => 180,
        "bottom left" | "left bottom" => 225,
        "left" => 270,
        "top left" | "left top" => 315,
        _ => return None,
    })
}

pub fn parse_fill(v: &str, th: &Theme, st: &Computed) -> Option<Fill> {
    let t = v.trim();
    let l = t.to_ascii_lowercase();
    if l == "none" || l == "transparent" {
        return Some(Fill::None);
    }
    if l.starts_with("url(") || l.starts_with("image(") || t.starts_with('"') {
        let inner = t.split_once('(').map(|(_, r)| r.trim_end_matches(')')).unwrap_or(t);
        let mut parts = inner.splitn(2, ',');
        let path = parts.next().unwrap_or("").trim().trim_matches(|c| c == '"' || c == '\'').to_string();
        let mode = parts.next().unwrap_or("cover").trim().to_ascii_lowercase();
        return Some(Fill::Image(path, mode));
    }
    if let Some((name, args)) = fn_args(&l) {
        match name.as_str() {
            "linear-gradient" | "gradient" | "lineal" => {
                let mut angle = 180;
                let mut stops = Vec::new();
                for (i, a) in args.iter().enumerate() {
                    if i == 0 {
                        if let Some(an) = parse_angle(a) {
                            angle = an;
                            continue;
                        }
                    }
                    // drop "50%" stop positions: evenly spaced stops
                    let col = split_values(a).into_iter().next().unwrap_or_default();
                    if let Some(c) = parse_color(&col, th, st) {
                        stops.push(c);
                    }
                }
                if stops.is_empty() {
                    return None;
                }
                if stops.len() == 1 {
                    return Some(Fill::Solid(stops[0]));
                }
                return Some(Fill::Linear(angle, stops));
            }
            "radial-gradient" | "radial" => {
                let stops: Vec<Color> = args
                    .iter()
                    .filter_map(|a| split_values(a).into_iter().next().and_then(|c| parse_color(&c, th, st)))
                    .collect();
                if stops.len() < 2 {
                    return stops.first().map(|c| Fill::Solid(*c));
                }
                return Some(Fill::Radial(stops));
            }
            _ => {}
        }
    }
    parse_color(t, th, st).map(Fill::Solid)
}

fn parse_shadow(v: &str, th: &Theme, st: &Computed) -> Option<Shadow> {
    let l = v.trim().to_ascii_lowercase();
    if l == "none" || l == "0" {
        return None;
    }
    match l.as_str() {
        "sm" | "small" => return Some(Shadow { dx: 0, dy: 2, blur: 6, spread: 0, color: Color::rgba(0, 0, 0, 60), inset: false }),
        "md" | "medium" | "true" | "yes" => return Some(Shadow { dx: 0, dy: 6, blur: 16, spread: 0, color: Color::rgba(0, 0, 0, 80), inset: false }),
        "lg" | "large" => return Some(Shadow { dx: 0, dy: 12, blur: 30, spread: 0, color: Color::rgba(0, 0, 0, 100), inset: false }),
        _ => {}
    }
    let mut nums = Vec::new();
    let mut color = Color::rgba(0, 0, 0, 90);
    let mut inset = false;
    for p in split_values(v) {
        if p.eq_ignore_ascii_case("inset") {
            inset = true;
        } else if let Some(n) = parse_len(&p) {
            nums.push(n);
        } else if let Some(c) = parse_color(&p, th, st) {
            color = c;
        }
    }
    Some(Shadow {
        dx: *nums.first().unwrap_or(&0),
        dy: *nums.get(1).unwrap_or(&4),
        blur: *nums.get(2).unwrap_or(&12),
        spread: *nums.get(3).unwrap_or(&0),
        color,
        inset,
    })
}

// ───────────────────────────── drawing ─────────────────────────────

fn isqrt(n: i64) -> i64 {
    if n <= 0 {
        return 0;
    }
    let mut x = n;
    let mut y = (x + 1) / 2;
    while y < x {
        x = y;
        y = (x + n / x) / 2;
    }
    x
}

fn grad_at(stops: &[Color], t: u32) -> Color {
    // t: 0..=1020 over all segments
    let n = stops.len();
    if n == 1 {
        return stops[0];
    }
    let segs = (n - 1) as u32;
    let pos = t.min(1020) * segs; // 0..1020*segs
    let seg = (pos / 1020).min(segs - 1) as usize;
    let local = pos - seg as u32 * 1020;
    stops[seg].lerp(stops[seg + 1], (local / 4).min(255) as u8)
}

/// Fills a rounded box with any `Fill` (solid, linear/radial gradient).
pub fn fill_box(canvas: &mut Canvas, x: i32, y: i32, w: i32, h: i32, radius: i32, fill: &Fill) {
    if w <= 0 || h <= 0 {
        return;
    }
    match fill {
        Fill::None | Fill::Image(..) => {}
        Fill::Solid(c) => fill_rounded_rect(canvas, x, y, w, h, radius, *c),
        Fill::Linear(_, stops) | Fill::Radial(stops) if stops.is_empty() => {}
        _ => {
            let clip = canvas.clip().intersect(Rect::new(x, y, w, h));
            if clip.is_empty() {
                return;
            }
            let r = radius.clamp(0, (w.min(h) / 2).max(0)) as i64;
            let r16 = r * 16;
            // direction for linear gradients, snapped to 45°
            let (vx, vy, stops, radial): (i64, i64, &Vec<Color>, bool) = match fill {
                Fill::Linear(a, s) => {
                    let a = ((*a % 360) + 360) % 360;
                    let oct = ((a + 22) / 45) % 8;
                    let (vx, vy) = [(0, -1), (1, -1), (1, 0), (1, 1), (0, 1), (-1, 1), (-1, 0), (-1, -1)][oct as usize];
                    (vx, vy, s, false)
                }
                Fill::Radial(s) => (0, 0, s, true),
                _ => return,
            };
            let (wi, hi) = (w as i64, h as i64);
            let proj = |i: i64, j: i64| i * vx + j * vy;
            let corners = [proj(0, 0), proj(wi - 1, 0), proj(0, hi - 1), proj(wi - 1, hi - 1)];
            let pmin = *corners.iter().min().unwrap();
            let pmax = *corners.iter().max().unwrap();
            let span = (pmax - pmin).max(1);
            let (cx, cy) = (wi / 2, hi / 2);
            let maxd = isqrt(cx * cx + cy * cy).max(1);
            for py in clip.y..clip.bottom() {
                let j = (py - y) as i64;
                // horizontal inset of the rounded corner at this row (1/16 px)
                let inset16 = if r > 0 && (j < r || j >= hi - r) {
                    let dy16 = if j < r { r16 - (j * 16 + 8) } else { (j * 16 + 8) - (hi - r) * 16 };
                    r16 - isqrt((r16 * r16 - dy16 * dy16).max(0))
                } else {
                    0
                };
                for px in clip.x..clip.right() {
                    let i = (px - x) as i64;
                    let left = i * 16 + 16 - inset16;
                    let right = (wi * 16 - inset16) - i * 16;
                    let cov = left.min(right).min(16);
                    if cov <= 0 {
                        continue;
                    }
                    let t = if radial {
                        let dx = i - cx;
                        let dy = j - cy;
                        (isqrt(dx * dx + dy * dy) * 1020 / maxd) as u32
                    } else {
                        ((proj(i, j) - pmin) * 1020 / span) as u32
                    };
                    let c = grad_at(stops, t);
                    canvas.blend_pixel(px, py, c, (cov * 255 / 16) as u8);
                }
            }
        }
    }
}

/// Border of any width (drawn inwards).
pub fn stroke_box(canvas: &mut Canvas, x: i32, y: i32, w: i32, h: i32, radius: i32, width: i32, color: Color) {
    if width <= 0 || color.a == 0 {
        return;
    }
    for i in 0..width.min(w / 2).min(h / 2) {
        stroke_rounded_rect(canvas, x + i, y + i, w - i * 2, h - i * 2, (radius - i).max(0), color);
    }
}

/// Soft (optionally colored) shadow / glow behind a box.
pub fn shadow_box(canvas: &mut Canvas, x: i32, y: i32, w: i32, h: i32, radius: i32, s: &Shadow) {
    if s.color.a == 0 || s.inset {
        return;
    }
    let blur = s.blur.clamp(0, 48);
    let (bx, by, bw, bh) = (x + s.dx - s.spread, y + s.dy - s.spread, w + s.spread * 2, h + s.spread * 2);
    if blur == 0 {
        fill_rounded_rect(canvas, bx, by, bw, bh, radius, s.color);
        return;
    }
    let steps = (blur / 2).max(1);
    let per = ((s.color.a as i32 * 2) / (steps + 1)).clamp(1, 255) as u8;
    for k in (1..=steps).rev() {
        let e = k * blur / steps;
        let a = ((per as i32 * (steps - k + 1)) / steps).clamp(1, 255) as u8;
        fill_rounded_rect(
            canvas,
            bx - e / 2,
            by - e / 2,
            bw + e,
            bh + e,
            radius + e / 2,
            Color::rgba(s.color.r, s.color.g, s.color.b, a / 2 + 1),
        );
    }
}

/// Inner shadow: darkens the inside edges.
pub fn inset_shadow_box(canvas: &mut Canvas, x: i32, y: i32, w: i32, h: i32, radius: i32, s: &Shadow) {
    if !s.inset || s.color.a == 0 {
        return;
    }
    let blur = s.blur.clamp(1, 24);
    for k in 0..blur {
        let a = (s.color.a as i32 * (blur - k) / blur / 2).clamp(0, 255) as u8;
        stroke_rounded_rect(canvas, x + k + s.dx.max(0), y + k + s.dy.max(0), w - k * 2, h - k * 2, (radius - k).max(0), Color::rgba(s.color.r, s.color.g, s.color.b, a));
    }
}

pub fn text_width(text: &str, font: FontStyle, spacing: i32) -> i32 {
    let n = text.chars().count() as i32;
    measure_text(text, font).0 + spacing * (n - 1).max(0)
}

/// Draws one line of text with alignment, letter spacing, decoration and shadow.
#[allow(clippy::too_many_arguments)]
pub fn draw_line(canvas: &mut Canvas, x: i32, y: i32, w: i32, text: &str, font: FontStyle, color: Color, st: &Computed, th: &Theme, def_align: Align) {
    if text.is_empty() || w <= 0 {
        return;
    }
    let spacing = st.int("letter-spacing", 0);
    let tw = text_width(text, font, spacing);
    let align = st.align("text-align", def_align);
    let tx = match align {
        Align::Center => x + ((w - tw) / 2).max(0),
        Align::Right => x + (w - tw).max(0),
        _ => x,
    };
    let lh = font.line_height();
    let draw = |canvas: &mut Canvas, ox: i32, oy: i32, col: Color| {
        if spacing == 0 {
            draw_text_clipped(canvas, ox, oy, (x + w - ox).max(1), text, font, col);
        } else {
            canvas.push_clip(Rect::new(x, oy - 2, w, lh + 4));
            let mut cx = ox;
            let mut buf = [0u8; 4];
            for c in text.chars() {
                let s = c.encode_utf8(&mut buf);
                draw_text(canvas, cx, oy, s, font, col);
                cx += measure_text(s, font).0 + spacing;
            }
            canvas.pop_clip();
        }
    };
    if let Some(sh) = st.text_shadow(th) {
        if sh.blur > 2 {
            for (ddx, ddy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                draw(canvas, tx + sh.dx + ddx, y + sh.dy + ddy, Color::rgba(sh.color.r, sh.color.g, sh.color.b, sh.color.a / 3));
            }
        }
        draw(canvas, tx + sh.dx, y + sh.dy, sh.color);
    }
    draw(canvas, tx, y, color);
    let deco = st.get("text-decoration").map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    let dw = tw.min(w);
    if deco.contains("underline") {
        canvas.fill_rect(tx, y + lh - 2, dw, 1, color);
    }
    if deco.contains("line-through") || deco.contains("strike") {
        canvas.fill_rect(tx, y + lh / 2, dw, 1, color);
    }
    if deco.contains("overline") {
        canvas.fill_rect(tx, y, dw, 1, color);
    }
}

/// Word-wraps `text` to `w` pixels.
pub fn wrap_lines(text: &str, font: FontStyle, spacing: i32, w: i32, max_lines: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for para in text.split('\n') {
        let mut cur = String::new();
        for word in para.split(' ') {
            let cand = if cur.is_empty() { String::from(word) } else { alloc::format!("{} {}", cur, word) };
            if text_width(&cand, font, spacing) <= w || cur.is_empty() {
                cur = cand;
            } else {
                lines.push(core::mem::replace(&mut cur, String::from(word)));
            }
        }
        lines.push(cur);
        if lines.len() >= max_lines {
            break;
        }
    }
    lines.truncate(max_lines.max(1));
    lines
}

pub fn env_dark(th: &Theme) -> bool {
    th.mode == ThemeMode::Dark
}

pub fn fill_is_none(f: &Fill) -> bool {
    match f {
        Fill::None => true,
        Fill::Solid(c) => c.a == 0,
        _ => false,
    }
}
