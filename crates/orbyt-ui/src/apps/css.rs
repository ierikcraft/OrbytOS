//! Lightweight `#![no_std]` CSS parser, color parser, and selector cascade for Orbit.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::Color;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CssDisplay {
    Block,
    Inline,
    Flex,
    Grid,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CssFlexDir {
    Row,
    Column,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CssJustify {
    Start,
    Center,
    SpaceBetween,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CssAlign {
    Start,
    Center,
    End,
    Stretch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CssTextAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, Default)]
pub struct CssStyle {
    pub color: Option<Color>,
    pub bg: Option<Color>,
    pub border_color: Option<Color>,
    pub border_width: Option<i32>,
    pub border_radius: Option<i32>,
    pub padding_x: Option<i32>,
    pub padding_y: Option<i32>,
    pub margin_top: Option<i32>,
    pub margin_bottom: Option<i32>,
    pub gap: Option<i32>,
    pub font_size: Option<i32>,
    pub bold: Option<bool>,
    pub text_align: Option<CssTextAlign>,
    pub display: Option<CssDisplay>,
    pub flex_dir: Option<CssFlexDir>,
    pub justify: Option<CssJustify>,
    pub align_items: Option<CssAlign>,
    pub flex_grow: Option<i32>,
    pub grid_cols: Option<usize>,
    pub width: Option<i32>,
    pub max_width: Option<i32>,
    pub height: Option<i32>,
    pub hidden_vis: Option<bool>,
}

impl CssStyle {
    pub fn merge(&mut self, other: &CssStyle) {
        if let Some(v) = other.color { self.color = Some(v); }
        if let Some(v) = other.bg { self.bg = Some(v); }
        if let Some(v) = other.border_color { self.border_color = Some(v); }
        if let Some(v) = other.border_width { self.border_width = Some(v); }
        if let Some(v) = other.border_radius { self.border_radius = Some(v); }
        if let Some(v) = other.padding_x { self.padding_x = Some(v); }
        if let Some(v) = other.padding_y { self.padding_y = Some(v); }
        if let Some(v) = other.margin_top { self.margin_top = Some(v); }
        if let Some(v) = other.margin_bottom { self.margin_bottom = Some(v); }
        if let Some(v) = other.gap { self.gap = Some(v); }
        if let Some(v) = other.font_size { self.font_size = Some(v); }
        if let Some(v) = other.bold { self.bold = Some(v); }
        if let Some(v) = other.text_align { self.text_align = Some(v); }
        if let Some(v) = other.display { self.display = Some(v); }
        if let Some(v) = other.flex_dir { self.flex_dir = Some(v); }
        if let Some(v) = other.justify { self.justify = Some(v); }
        if let Some(v) = other.align_items { self.align_items = Some(v); }
        if let Some(v) = other.flex_grow { self.flex_grow = Some(v); }
        if let Some(v) = other.grid_cols { self.grid_cols = Some(v); }
        if let Some(v) = other.width { self.width = Some(v); }
        if let Some(v) = other.max_width { self.max_width = Some(v); }
        if let Some(v) = other.height { self.height = Some(v); }
        if let Some(v) = other.hidden_vis { self.hidden_vis = Some(v); }
    }

    pub fn set_prop(&mut self, prop: &str, raw_val: &str) {
        let p = prop.trim();
        let v = raw_val.split("!important").next().unwrap_or(raw_val).trim();
        if v.is_empty() {
            return;
        }
        match p.to_ascii_lowercase().as_str() {
            "color" => {
                if let Some(c) = parse_color(v) { self.color = Some(c); }
            }
            "background" | "background-color" | "backgroundcolor" => {
                if let Some(c) = parse_color(v) {
                    self.bg = Some(c);
                } else {
                    for tok in v.split_whitespace() {
                        if let Some(c) = parse_color(tok) {
                            self.bg = Some(c);
                            break;
                        }
                    }
                }
            }
            "border" | "border-top" | "border-bottom" | "border-left" | "border-right" => {
                if v.eq_ignore_ascii_case("none") || v == "0" {
                    if p.eq_ignore_ascii_case("border") {
                        self.border_width = Some(0);
                        self.border_color = None;
                    }
                } else {
                    for tok in v.split_whitespace() {
                        if let Some(px) = parse_px(tok) {
                            self.border_width = Some(px.max(1));
                        } else if let Some(c) = parse_color(tok) {
                            self.border_color = Some(c);
                        }
                    }
                }
            }
            "border-color" | "bordercolor" => {
                if let Some(c) = parse_color(v) { self.border_color = Some(c); }
            }
            "border-width" | "borderwidth" => {
                if let Some(px) = parse_px(v) { self.border_width = Some(px.max(0)); }
            }
            "border-radius" | "borderradius" => {
                let first = v.split_whitespace().next().unwrap_or(v);
                if let Some(px) = parse_px(first) {
                    self.border_radius = Some(px.max(0));
                } else if first.ends_with('%') {
                    self.border_radius = Some(16);
                }
            }
            "padding" => {
                let parts: Vec<i32> = v.split_whitespace().filter_map(parse_px).collect();
                match parts.as_slice() {
                    [all] => {
                        self.padding_y = Some(*all);
                        self.padding_x = Some(*all);
                    }
                    [py, px, ..] => {
                        self.padding_y = Some(*py);
                        self.padding_x = Some(*px);
                    }
                    _ => {}
                }
            }
            "padding-left" | "paddingleft" | "padding-right" | "paddingright" => {
                if let Some(px) = parse_px(v) { self.padding_x = Some(px.max(0)); }
            }
            "padding-top" | "paddingtop" | "padding-bottom" | "paddingbottom" => {
                if let Some(px) = parse_px(v) { self.padding_y = Some(px.max(0)); }
            }
            "margin" => {
                let parts: Vec<Option<i32>> = v.split_whitespace().map(parse_px).collect();
                if let Some(Some(mt)) = parts.first() {
                    self.margin_top = Some(*mt);
                    self.margin_bottom = Some(parts.get(2).and_then(|x| *x).unwrap_or(*mt));
                }
            }
            "margin-top" | "margintop" => {
                if let Some(px) = parse_px(v) { self.margin_top = Some(px); }
            }
            "margin-bottom" | "marginbottom" => {
                if let Some(px) = parse_px(v) { self.margin_bottom = Some(px); }
            }
            "gap" | "grid-gap" | "column-gap" => {
                let first = v.split_whitespace().next().unwrap_or(v);
                if let Some(px) = parse_px(first) { self.gap = Some(px.max(0)); }
            }
            "font-size" | "fontsize" => {
                if let Some(px) = parse_px(v) { self.font_size = Some(px.clamp(10, 40)); }
            }
            "font-weight" | "fontweight" => {
                let low = v.to_ascii_lowercase();
                if low == "bold" || low == "600" || low == "700" || low == "800" || low == "900" {
                    self.bold = Some(true);
                } else if low == "normal" || low == "400" || low == "500" {
                    self.bold = Some(false);
                }
            }
            "text-align" | "textalign" => {
                match v.to_ascii_lowercase().as_str() {
                    "center" => self.text_align = Some(CssTextAlign::Center),
                    "right" | "end" => self.text_align = Some(CssTextAlign::Right),
                    "left" | "start" => self.text_align = Some(CssTextAlign::Left),
                    _ => {}
                }
            }
            "display" => {
                self.display = Some(match v.to_ascii_lowercase().as_str() {
                    "none" => CssDisplay::None,
                    "flex" | "inline-flex" => CssDisplay::Flex,
                    "grid" | "inline-grid" => CssDisplay::Grid,
                    "inline" => CssDisplay::Inline,
                    _ => CssDisplay::Block,
                });
            }
            "flex-direction" | "flexdirection" => {
                if v.eq_ignore_ascii_case("column") {
                    self.flex_dir = Some(CssFlexDir::Column);
                } else if v.eq_ignore_ascii_case("row") {
                    self.flex_dir = Some(CssFlexDir::Row);
                }
            }
            "justify-content" | "justifycontent" => {
                self.justify = Some(match v.to_ascii_lowercase().as_str() {
                    "center" => CssJustify::Center,
                    "space-between" | "space-around" | "space-evenly" => CssJustify::SpaceBetween,
                    "flex-end" | "end" => CssJustify::End,
                    _ => CssJustify::Start,
                });
            }
            "align-items" | "alignitems" => {
                self.align_items = Some(match v.to_ascii_lowercase().as_str() {
                    "center" => CssAlign::Center,
                    "flex-end" | "end" => CssAlign::End,
                    "stretch" => CssAlign::Stretch,
                    _ => CssAlign::Start,
                });
            }
            "flex" | "flex-grow" | "flexgrow" => {
                let first = v.split_whitespace().next().unwrap_or(v);
                if let Ok(n) = first.parse::<f32>() {
                    self.flex_grow = Some(if n > 0.0 { 1 } else { 0 });
                }
            }
            "visibility" => {
                if v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse") {
                    self.hidden_vis = Some(true);
                } else if v.eq_ignore_ascii_case("visible") {
                    self.hidden_vis = Some(false);
                }
            }
            "opacity" => {
                if let Ok(op) = v.parse::<f32>() {
                    self.hidden_vis = Some(op <= 0.01);
                }
            }
            "background-image" | "backgroundimage" => {
                if let Some(c) = parse_color(v) {
                    self.bg = Some(c);
                }
            }
            "flex-flow" | "flexflow" => {
                let low = v.to_ascii_lowercase();
                if low.contains("column") {
                    self.flex_dir = Some(CssFlexDir::Column);
                } else if low.contains("row") {
                    self.flex_dir = Some(CssFlexDir::Row);
                }
            }
            "grid-template-columns" | "gridtemplatecolumns" => {
                if let Some(cols) = parse_grid_cols(v) {
                    self.grid_cols = Some(cols);
                }
            }
            "width" => {
                if let Some(px) = parse_px(v) {
                    if px > 0 {
                        self.width = Some(px);
                    }
                }
            }
            "max-width" | "maxwidth" => {
                if let Some(px) = parse_px(v) {
                    if px > 0 {
                        self.max_width = Some(px);
                    }
                }
            }
            "height" => {
                if let Some(px) = parse_px(v) {
                    if px > 0 {
                        self.height = Some(px);
                    }
                }
            }
            _ => {}
        }
    }

    pub fn get_prop(&self, prop: &str) -> String {
        match prop.to_ascii_lowercase().as_str() {
            "display" => String::from(match self.display {
                Some(CssDisplay::None) => "none",
                Some(CssDisplay::Flex) => "flex",
                Some(CssDisplay::Grid) => "grid",
                Some(CssDisplay::Inline) => "inline",
                _ => "block",
            }),
            "color" => self.color.map(format_color).unwrap_or_default(),
            "background" | "background-color" | "backgroundcolor" => {
                self.bg.map(format_color).unwrap_or_default()
            }
            "border-color" | "bordercolor" => self.border_color.map(format_color).unwrap_or_default(),
            "border-radius" | "borderradius" => {
                self.border_radius.map(|v| format!("{}px", v)).unwrap_or_default()
            }
            "font-size" | "fontsize" => {
                self.font_size.map(|v| format!("{}px", v)).unwrap_or_default()
            }
            "width" => self.width.map(|v| format!("{}px", v)).unwrap_or_default(),
            "height" => self.height.map(|v| format!("{}px", v)).unwrap_or_default(),
            _ => String::new(),
        }
    }
}

fn format_color(c: Color) -> String {
    if c.a == 255 {
        format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
    } else {
        format!("rgba({}, {}, {}, {:.2})", c.r, c.g, c.b, c.a as f32 / 255.0)
    }
}

pub fn parse_px(raw: &str) -> Option<i32> {
    let t = raw.trim();
    if t.is_empty() || t.ends_with('%') {
        return None;
    }
    if t == "0" {
        return Some(0);
    }
    let low = t.to_ascii_lowercase();
    if let Some(inside) = low.strip_prefix("clamp(").and_then(|s| s.strip_suffix(')')) {
        let parts: Vec<&str> = inside.split(',').collect();
        if parts.len() == 3 {
            return parse_px(parts[1]).or_else(|| parse_px(parts[2])).or_else(|| parse_px(parts[0]));
        }
    }
    if let Some(inside) = low.strip_prefix("min(").or_else(|| low.strip_prefix("max(")).and_then(|s| s.strip_suffix(')')) {
        for part in inside.split(',') {
            if let Some(px) = parse_px(part) {
                return Some(px);
            }
        }
        return None;
    }
    if let Some(s) = t.strip_suffix("px") {
        return s.trim().parse::<f32>().ok().map(|v| v as i32);
    }
    if let Some(s) = t.strip_suffix("rem").or_else(|| t.strip_suffix("em")) {
        return s.trim().parse::<f32>().ok().map(|v| (v * 16.0) as i32);
    }
    t.parse::<f32>().ok().map(|v| v as i32)
}

fn parse_grid_cols(val: &str) -> Option<usize> {
    let low = val.trim().to_ascii_lowercase();
    if low == "none" || low.is_empty() {
        return None;
    }
    if let Some(inside) = low.strip_prefix("repeat(") {
        let count_s = inside.split(',').next().unwrap_or("").trim();
        if let Ok(n) = count_s.parse::<usize>() {
            return Some(n.clamp(1, 6));
        }
        if count_s == "auto-fit" || count_s == "auto-fill" {
            return Some(3);
        }
    }
    let mut tracks = 0usize;
    let mut depth = 0usize;
    let mut in_tok = false;
    for ch in low.chars() {
        match ch {
            '(' => {
                if !in_tok && depth == 0 {
                    tracks += 1;
                    in_tok = true;
                }
                depth += 1;
            }
            ')' => {
                depth = depth.saturating_sub(1);
            }
            c if c.is_ascii_whitespace() && depth == 0 => {
                in_tok = false;
            }
            _ => {
                if !in_tok && depth == 0 {
                    tracks += 1;
                    in_tok = true;
                }
            }
        }
    }
    if tracks > 0 {
        Some(tracks.clamp(1, 6))
    } else {
        None
    }
}

pub fn parse_color(raw: &str) -> Option<Color> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(hex) = t.strip_prefix('#') {
        let b = hex.as_bytes();
        let hex_nibble = |c: u8| -> Option<u8> {
            match c {
                b'0'..=b'9' => Some(c - b'0'),
                b'a'..=b'f' => Some(c - b'a' + 10),
                b'A'..=b'F' => Some(c - b'A' + 10),
                _ => None,
            }
        };
        if b.len() == 3 || b.len() == 4 {
            let r = hex_nibble(b[0])? * 17;
            let g = hex_nibble(b[1])? * 17;
            let bl = hex_nibble(b[2])? * 17;
            let a = if b.len() == 4 { hex_nibble(b[3])? * 17 } else { 255 };
            return Some(Color::rgba(r, g, bl, a));
        }
        if b.len() == 6 || b.len() == 8 {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let bl = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = if b.len() == 8 { u8::from_str_radix(&hex[6..8], 16).ok()? } else { 255 };
            return Some(Color::rgba(r, g, bl, a));
        }
        return None;
    }

    let low = t.to_ascii_lowercase();
    if (low.starts_with("linear-gradient(") || low.starts_with("radial-gradient(")) && low.ends_with(')') {
        if let Some(inside) = t.find('(').map(|p| &t[p + 1..t.len() - 1]) {
            for part in inside.split(',') {
                let p = part.trim();
                for tok in p.split_whitespace() {
                    if let Some(c) = parse_color(tok) {
                        return Some(c);
                    }
                }
            }
        }
    }
    if let Some(inner) = low.strip_prefix("rgba(").and_then(|s| s.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() == 4 {
            let r = parts[0].trim().parse::<u8>().ok()?;
            let g = parts[1].trim().parse::<u8>().ok()?;
            let b = parts[2].trim().parse::<u8>().ok()?;
            let af = parts[3].trim().parse::<f32>().ok()?;
            let a = if af <= 1.0 { (af.clamp(0.0, 1.0) * 255.0) as u8 } else { af.clamp(0.0, 255.0) as u8 };
            return Some(Color::rgba(r, g, b, a));
        }
    }
    if let Some(inner) = low.strip_prefix("rgb(").and_then(|s| s.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() == 3 {
            let r = parts[0].trim().parse::<u8>().ok()?;
            let g = parts[1].trim().parse::<u8>().ok()?;
            let b = parts[2].trim().parse::<u8>().ok()?;
            return Some(Color::rgb(r, g, b));
        }
    }

    match low.as_str() {
        "white" => Some(Color::WHITE),
        "black" => Some(Color::rgb(0, 0, 0)),
        "red" => Some(Color::rgb(239, 68, 68)),
        "blue" => Some(Color::rgb(59, 130, 246)),
        "green" => Some(Color::rgb(34, 197, 94)),
        "lime" => Some(Color::rgb(74, 222, 128)),
        "gray" | "grey" => Some(Color::rgb(136, 144, 156)),
        "silver" => Some(Color::rgb(192, 198, 208)),
        "yellow" => Some(Color::rgb(250, 204, 21)),
        "orange" => Some(Color::rgb(249, 115, 22)),
        "purple" => Some(Color::rgb(168, 85, 247)),
        "cyan" | "aqua" => Some(Color::rgb(56, 189, 248)),
        "pink" => Some(Color::rgb(244, 114, 182)),
        "navy" => Some(Color::rgb(30, 58, 138)),
        "teal" => Some(Color::rgb(20, 184, 166)),
        "maroon" => Some(Color::rgb(127, 29, 29)),
        "transparent" => Some(Color::rgba(0, 0, 0, 0)),
        _ => None,
    }
}

pub fn parse_inline_style(raw: &str) -> CssStyle {
    let mut style = CssStyle::default();
    for decl in raw.split(';') {
        if let Some((prop, val)) = decl.split_once(':') {
            style.set_prop(prop, val);
        }
    }
    style
}

#[derive(Clone, Debug)]
struct CssRule {
    selector: String,
    style: CssStyle,
}

#[derive(Clone, Debug, Default)]
pub struct Stylesheet {
    rules: Vec<CssRule>,
    vars: BTreeMap<String, String>,
}

fn strip_css_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let b = src.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(b.len());
        } else {
            let ch = src[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn expand_css_vars(raw: &str, vars: &BTreeMap<String, String>, depth: u8) -> String {
    if depth > 4 || !raw.contains("var(") {
        return String::from(raw);
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(pos) = rest.find("var(") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 4..];
        let mut paren = 1usize;
        let bytes = after.as_bytes();
        let mut end = 0usize;
        while end < bytes.len() && paren > 0 {
            if bytes[end] == b'(' {
                paren += 1;
            } else if bytes[end] == b')' {
                paren -= 1;
            }
            end += 1;
        }
        if paren != 0 {
            out.push_str("var(");
            rest = after;
            break;
        }
        let inner = &after[..end - 1];
        let (var_name, fallback) = match inner.split_once(',') {
            Some((n, f)) => (n.trim(), Some(f.trim())),
            None => (inner.trim(), None),
        };
        if let Some(val) = vars.get(var_name) {
            out.push_str(&expand_css_vars(val, vars, depth + 1));
        } else if let Some(fb) = fallback {
            out.push_str(&expand_css_vars(fb, vars, depth + 1));
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

fn parse_style_with_vars(decls: &str, vars: &BTreeMap<String, String>) -> CssStyle {
    let mut style = CssStyle::default();
    for decl in decls.split(';') {
        if let Some((prop, val)) = decl.split_once(':') {
            let p = prop.trim();
            if p.starts_with("--") {
                continue;
            }
            let expanded = expand_css_vars(val, vars, 0);
            style.set_prop(p, &expanded);
        }
    }
    style
}

fn selector_matches(
    sel: &str,
    low_tag: &str,
    low_id: Option<&str>,
    low_classes: &[String],
) -> Option<u8> {
    if sel.contains(':') {
        return None;
    }
    if sel == "*" {
        return Some(0);
    }
    if let Some(eid) = low_id {
        if sel.strip_prefix('#') == Some(eid) {
            return Some(4);
        }
    }
    if sel.contains('.') {
        let mut parts = sel.split('.');
        let tag_part = parts.next().unwrap_or("");
        if !tag_part.is_empty() && tag_part != low_tag {
            return None;
        }
        let mut count = 0usize;
        for req_cls in parts {
            if req_cls.is_empty() || !low_classes.iter().any(|c| c == req_cls) {
                return None;
            }
            count += 1;
        }
        if count == 0 {
            return None;
        }
        return Some(if !tag_part.is_empty() { 3 } else if count > 1 { 3 } else { 2 });
    }
    if sel == low_tag {
        return Some(1);
    }
    None
}

impl Stylesheet {
    pub fn parse(raw_css: &str) -> Self {
        let clean = strip_css_comments(raw_css);
        let mut sheet = Self::default();
        sheet.append(&clean);
        sheet
    }

    pub fn append(&mut self, raw_css: &str) {
        let clean = strip_css_comments(raw_css);
        let mut i = 0usize;
        let b = clean.as_bytes();
        while i < b.len() {
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= b.len() {
                break;
            }
            let Some(brace_rel) = clean[i..].find('{') else {
                break;
            };
            if let Some(semi_rel) = clean[i..i + brace_rel].find(';') {
                if clean[i..].trim_start().starts_with('@') {
                    i += semi_rel + 1;
                    continue;
                }
            }
            let sel_raw = clean[i..i + brace_rel].trim();
            let block_start = i + brace_rel + 1;
            let mut depth = 1usize;
            let mut j = block_start;
            while j < b.len() && depth > 0 {
                if b[j] == b'{' {
                    depth += 1;
                } else if b[j] == b'}' {
                    depth -= 1;
                }
                j += 1;
            }
            if depth != 0 {
                break;
            }
            let decls = &clean[block_start..j - 1];
            if sel_raw.starts_with("@media") {
                let low_m = sel_raw.to_ascii_lowercase();
                if !low_m.contains("prefers-color-scheme: light") && !low_m.contains("print") {
                    self.append(decls);
                }
            } else if !sel_raw.starts_with('@') && !sel_raw.is_empty() {
                // Collect CSS custom properties (--var) from :root / html / body / *
                let low_sel = sel_raw.to_ascii_lowercase();
                if low_sel.contains(":root") || low_sel == "html" || low_sel == "body" || low_sel == "*" {
                    for decl in decls.split(';') {
                        if let Some((p, v)) = decl.split_once(':') {
                            let pname = p.trim();
                            if pname.starts_with("--") {
                                self.vars.insert(String::from(pname), String::from(v.trim()));
                            }
                        }
                    }
                }
                let style = parse_style_with_vars(decls, &self.vars);
                for part in sel_raw.split(',') {
                    let s = part.trim();
                    if !s.is_empty() {
                        let leaf = s.split_whitespace().last().unwrap_or(s);
                        self.rules.push(CssRule {
                            selector: leaf.to_ascii_lowercase(),
                            style: style.clone(),
                        });
                    }
                }
            }
            i = j;
        }
    }

    pub fn compute(
        &self,
        tag: &str,
        id: Option<&str>,
        classes: &[String],
        inline: Option<&str>,
    ) -> CssStyle {
        let mut out = CssStyle::default();
        let low_tag = tag.to_ascii_lowercase();
        let low_id = id.map(|s| s.to_ascii_lowercase());
        let low_classes: Vec<String> = classes.iter().map(|c| c.to_ascii_lowercase()).collect();

        for cls in classes {
            apply_tailwind_class(&mut out, cls);
        }
        for spec in 0..=4u8 {
            for r in &self.rules {
                if selector_matches(&r.selector, &low_tag, low_id.as_deref(), &low_classes) == Some(spec) {
                    out.merge(&r.style);
                }
            }
        }
        if let Some(inl) = inline {
            if !inl.trim().is_empty() {
                out.merge(&parse_style_with_vars(inl, &self.vars));
            }
        }
        if out.hidden_vis == Some(true)
            || (matches!(out.width, Some(w) if w <= 2) && matches!(out.height, Some(h) if h <= 2))
        {
            out.display = Some(CssDisplay::None);
        }
        out
    }
}

fn tw_scale_px(tok: &str) -> Option<i32> {
    if let Some(arb) = tok.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return parse_px(arb);
    }
    if tok == "px" {
        return Some(1);
    }
    if tok == "0" {
        return Some(0);
    }
    if let Ok(n) = tok.parse::<f32>() {
        return Some((n * 4.0) as i32);
    }
    None
}

fn tw_color(tok: &str) -> Option<Color> {
    let base = tok.split('/').next().unwrap_or(tok);
    if let Some(arb) = base.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return parse_color(arb);
    }
    match base {
        "white" => Some(Color::WHITE),
        "black" => Some(Color::rgb(0, 0, 0)),
        "transparent" => Some(Color::rgba(0, 0, 0, 0)),
        "slate-950" | "zinc-950" | "neutral-950" | "gray-950" => Some(Color::rgb(9, 11, 17)),
        "slate-900" | "zinc-900" | "neutral-900" | "gray-900" => Some(Color::rgb(17, 24, 39)),
        "slate-800" | "zinc-800" | "neutral-800" | "gray-800" => Some(Color::rgb(31, 41, 55)),
        "slate-700" | "zinc-700" | "neutral-700" | "gray-700" => Some(Color::rgb(55, 65, 81)),
        "slate-600" | "zinc-600" | "neutral-600" | "gray-600" => Some(Color::rgb(75, 85, 99)),
        "slate-500" | "zinc-500" | "neutral-500" | "gray-500" => Some(Color::rgb(107, 114, 128)),
        "slate-400" | "zinc-400" | "neutral-400" | "gray-400" => Some(Color::rgb(156, 163, 175)),
        "slate-300" | "zinc-300" | "neutral-300" | "gray-300" => Some(Color::rgb(209, 213, 219)),
        "slate-200" | "zinc-200" | "neutral-200" | "gray-200" => Some(Color::rgb(229, 231, 235)),
        "slate-100" | "zinc-100" | "neutral-100" | "gray-100" => Some(Color::rgb(243, 244, 246)),
        "slate-50" | "zinc-50" | "neutral-50" | "gray-50" => Some(Color::rgb(249, 250, 251)),
        "red-700" => Some(Color::rgb(185, 28, 28)),
        "red-600" | "red-500" => Some(Color::rgb(239, 68, 68)),
        "red-400" => Some(Color::rgb(248, 113, 113)),
        "orange-600" | "orange-500" => Some(Color::rgb(249, 115, 22)),
        "amber-500" | "yellow-500" => Some(Color::rgb(234, 179, 8)),
        "amber-400" | "yellow-400" => Some(Color::rgb(250, 204, 21)),
        "green-600" | "emerald-600" => Some(Color::rgb(22, 163, 74)),
        "green-500" | "emerald-500" => Some(Color::rgb(34, 197, 94)),
        "green-400" | "emerald-400" => Some(Color::rgb(74, 222, 128)),
        "teal-500" => Some(Color::rgb(20, 184, 166)),
        "cyan-500" | "sky-500" => Some(Color::rgb(14, 165, 233)),
        "cyan-400" | "sky-400" => Some(Color::rgb(56, 189, 248)),
        "blue-700" => Some(Color::rgb(29, 78, 216)),
        "blue-600" => Some(Color::rgb(37, 99, 235)),
        "blue-500" => Some(Color::rgb(59, 130, 246)),
        "blue-400" => Some(Color::rgb(96, 165, 250)),
        "indigo-600" => Some(Color::rgb(79, 70, 229)),
        "indigo-500" => Some(Color::rgb(99, 102, 241)),
        "purple-600" | "violet-600" => Some(Color::rgb(147, 51, 234)),
        "purple-500" | "violet-500" => Some(Color::rgb(168, 85, 247)),
        "pink-500" | "rose-500" => Some(Color::rgb(236, 72, 153)),
        _ => None,
    }
}

pub fn apply_tailwind_class(out: &mut CssStyle, raw_cls: &str) {
    let mut c = raw_cls.trim();
    // Strip responsive/dark prefixes; skip interactive pseudo-states
    while let Some((pfx, rest)) = c.split_once(':') {
        if matches!(pfx, "hover" | "focus" | "focus-within" | "active" | "disabled" | "group-hover") {
            return;
        }
        c = rest;
    }
    match c {
        "hidden" | "sr-only" | "invisible" | "opacity-0" => { out.display = Some(CssDisplay::None); return; }
        "block" => { out.display = Some(CssDisplay::Block); return; }
        "inline" | "inline-block" => { out.display = Some(CssDisplay::Inline); return; }
        "flex" | "inline-flex" => { out.display = Some(CssDisplay::Flex); return; }
        "grid" | "inline-grid" => { out.display = Some(CssDisplay::Grid); return; }
        "flex-row" => { out.flex_dir = Some(CssFlexDir::Row); return; }
        "flex-col" => { out.flex_dir = Some(CssFlexDir::Column); return; }
        "flex-1" | "grow" | "flex-grow" => { out.flex_grow = Some(1); return; }
        "items-center" => { out.align_items = Some(CssAlign::Center); return; }
        "items-start" => { out.align_items = Some(CssAlign::Start); return; }
        "items-end" => { out.align_items = Some(CssAlign::End); return; }
        "items-stretch" => { out.align_items = Some(CssAlign::Stretch); return; }
        "justify-center" => { out.justify = Some(CssJustify::Center); return; }
        "justify-between" | "justify-around" | "justify-evenly" => { out.justify = Some(CssJustify::SpaceBetween); return; }
        "justify-end" => { out.justify = Some(CssJustify::End); return; }
        "justify-start" => { out.justify = Some(CssJustify::Start); return; }
        "text-left" => { out.text_align = Some(CssTextAlign::Left); return; }
        "text-center" => { out.text_align = Some(CssTextAlign::Center); return; }
        "text-right" => { out.text_align = Some(CssTextAlign::Right); return; }
        "font-bold" | "font-extrabold" | "font-semibold" => { out.bold = Some(true); return; }
        "font-normal" | "font-medium" | "font-light" => { out.bold = Some(false); return; }
        "text-xs" => { out.font_size = Some(11); return; }
        "text-sm" => { out.font_size = Some(12); return; }
        "text-base" => { out.font_size = Some(14); return; }
        "text-lg" => { out.font_size = Some(17); return; }
        "text-xl" => { out.font_size = Some(20); return; }
        "text-2xl" => { out.font_size = Some(24); return; }
        "text-3xl" => { out.font_size = Some(28); return; }
        "text-4xl" | "text-5xl" => { out.font_size = Some(32); return; }
        "border" => { out.border_width = Some(1); return; }
        "border-0" => { out.border_width = Some(0); return; }
        "border-2" => { out.border_width = Some(2); return; }
        "rounded-none" => { out.border_radius = Some(0); return; }
        "rounded-sm" => { out.border_radius = Some(3); return; }
        "rounded" | "rounded-md" => { out.border_radius = Some(6); return; }
        "rounded-lg" => { out.border_radius = Some(8); return; }
        "rounded-xl" => { out.border_radius = Some(12); return; }
        "rounded-2xl" | "rounded-3xl" => { out.border_radius = Some(16); return; }
        "rounded-full" => { out.border_radius = Some(18); return; }
        "max-w-xs" => { out.max_width = Some(320); return; }
        "max-w-sm" => { out.max_width = Some(384); return; }
        "max-w-md" => { out.max_width = Some(448); return; }
        "max-w-lg" => { out.max_width = Some(512); return; }
        "max-w-xl" => { out.max_width = Some(576); return; }
        "max-w-2xl" => { out.max_width = Some(672); return; }
        "max-w-3xl" | "max-w-4xl" | "max-w-5xl" | "max-w-6xl" | "max-w-7xl" => { out.max_width = Some(960); return; }
        _ => {}
    }

    if let Some(cols_s) = c.strip_prefix("grid-cols-") {
        if let Ok(n) = cols_s.parse::<usize>() {
            out.grid_cols = Some(n.clamp(1, 6));
        }
        return;
    }
    if let Some(v) = c.strip_prefix("p-") {
        if let Some(px) = tw_scale_px(v) { out.padding_x = Some(px); out.padding_y = Some(px); }
        return;
    }
    if let Some(v) = c.strip_prefix("px-") {
        if let Some(px) = tw_scale_px(v) { out.padding_x = Some(px); }
        return;
    }
    if let Some(v) = c.strip_prefix("py-") {
        if let Some(px) = tw_scale_px(v) { out.padding_y = Some(px); }
        return;
    }
    if let Some(v) = c.strip_prefix("mt-") {
        if let Some(px) = tw_scale_px(v) { out.margin_top = Some(px); }
        return;
    }
    if let Some(v) = c.strip_prefix("mb-") {
        if let Some(px) = tw_scale_px(v) { out.margin_bottom = Some(px); }
        return;
    }
    if let Some(v) = c.strip_prefix("my-") {
        if let Some(px) = tw_scale_px(v) { out.margin_top = Some(px); out.margin_bottom = Some(px); }
        return;
    }
    if let Some(v) = c.strip_prefix("gap-").or_else(|| c.strip_prefix("space-y-")).or_else(|| c.strip_prefix("space-x-")) {
        if let Some(px) = tw_scale_px(v) { out.gap = Some(px); }
        return;
    }
    if let Some(v) = c.strip_prefix("w-") {
        if let Some(px) = tw_scale_px(v) { if px > 0 { out.width = Some(px); } }
        return;
    }
    if let Some(v) = c.strip_prefix("h-") {
        if let Some(px) = tw_scale_px(v) { if px > 0 { out.height = Some(px); } }
        return;
    }
    if let Some(v) = c.strip_prefix("max-w-[") {
        if let Some(px) = v.strip_suffix(']').and_then(parse_px) { if px > 0 { out.max_width = Some(px); } }
        return;
    }
    if let Some(v) = c.strip_prefix("bg-") {
        if let Some(col) = tw_color(v) { out.bg = Some(col); }
        return;
    }
    if let Some(v) = c.strip_prefix("text-") {
        if let Some(col) = tw_color(v) { out.color = Some(col); }
        return;
    }
    if let Some(v) = c.strip_prefix("border-") {
        if let Some(col) = tw_color(v) {
            out.border_color = Some(col);
            out.border_width.get_or_insert(1);
        }
    }
}
