//! Computed styles: the cascade (origin, !important, specificity, order), inheritance,
//! custom properties + var(), calc()/min()/max()/clamp(), shorthands and every property the
//! layout engine understands.

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::webfont::{FAMILY_MONO, FAMILY_SANS, FAMILY_SERIF, FAMILY_SYSTEM};
use orbyt_gfx::Color;

use super::css::{self, parse_color, split_top, Decl, MatchCtx, PseudoElem, Selector, Stylesheet};
use super::dom::{Dom, NodeId, NodeKind};

// ───────────────────────────── value types ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Len {
    Auto,
    None,
    Px(f32),
    Pct(f32),
    /// px + pct% of the base
    Calc(f32, f32),
    /// min(a, b) with a = (px, pct), b = (px, pct)
    Min([f32; 4]),
    Max([f32; 4]),
    MinContent,
    MaxContent,
    FitContent,
}

impl Len {
    pub fn is_auto(&self) -> bool {
        matches!(self, Len::Auto)
    }

    /// Resolves against `base` (the percentage basis). `None` for auto / none / unresolvable %.
    pub fn resolve(&self, base: Option<f32>) -> Option<f32> {
        match *self {
            Len::Px(v) => Some(v),
            Len::Pct(p) => base.map(|b| b * p / 100.0),
            Len::Calc(px, pct) => {
                if pct == 0.0 {
                    Some(px)
                } else {
                    base.map(|b| px + b * pct / 100.0)
                }
            }
            Len::Min(a) => {
                let x = if a[1] != 0.0 { base.map(|b| a[0] + b * a[1] / 100.0) } else { Some(a[0]) };
                let y = if a[3] != 0.0 { base.map(|b| a[2] + b * a[3] / 100.0) } else { Some(a[2]) };
                match (x, y) {
                    (Some(x), Some(y)) => Some(x.min(y)),
                    (Some(x), None) | (None, Some(x)) => Some(x),
                    _ => None,
                }
            }
            Len::Max(a) => {
                let x = if a[1] != 0.0 { base.map(|b| a[0] + b * a[1] / 100.0) } else { Some(a[0]) };
                let y = if a[3] != 0.0 { base.map(|b| a[2] + b * a[3] / 100.0) } else { Some(a[2]) };
                match (x, y) {
                    (Some(x), Some(y)) => Some(x.max(y)),
                    (Some(x), None) | (None, Some(x)) => Some(x),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    pub fn resolve_or(&self, base: Option<f32>, d: f32) -> f32 {
        self.resolve(base).unwrap_or(d)
    }

    pub fn has_pct(&self) -> bool {
        match *self {
            Len::Pct(_) => true,
            Len::Calc(_, p) => p != 0.0,
            Len::Min(a) | Len::Max(a) => a[1] != 0.0 || a[3] != 0.0,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display {
    None,
    Block,
    Inline,
    InlineBlock,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    ListItem,
    Table,
    InlineTable,
    TableRow,
    TableCell,
    TableRowGroup,
    TableHeaderGroup,
    TableFooterGroup,
    TableCaption,
    TableColumn,
    Contents,
    FlowRoot,
}

impl Display {
    pub fn is_inline_level(self) -> bool {
        matches!(self, Display::Inline | Display::InlineBlock | Display::InlineFlex | Display::InlineGrid | Display::InlineTable)
    }
    pub fn is_flex(self) -> bool {
        matches!(self, Display::Flex | Display::InlineFlex)
    }
    pub fn is_grid(self) -> bool {
        matches!(self, Display::Grid | Display::InlineGrid)
    }
    pub fn is_table(self) -> bool {
        matches!(self, Display::Table | Display::InlineTable)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Float {
    None,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clear {
    None,
    Left,
    Right,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Right,
    Center,
    Justify,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhiteSpace {
    Normal,
    NoWrap,
    Pre,
    PreWrap,
    PreLine,
}

impl WhiteSpace {
    pub fn collapses(self) -> bool {
        matches!(self, WhiteSpace::Normal | WhiteSpace::NoWrap | WhiteSpace::PreLine)
    }
    pub fn wraps(self) -> bool {
        !matches!(self, WhiteSpace::NoWrap | WhiteSpace::Pre)
    }
    pub fn keeps_newlines(self) -> bool {
        matches!(self, WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::PreLine)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextTransform {
    None,
    Upper,
    Lower,
    Capitalize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overflow {
    Visible,
    Hidden,
    Scroll,
    Auto,
    Clip,
}

impl Overflow {
    pub fn clips(self) -> bool {
        !matches!(self, Overflow::Visible)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlexDir {
    Row,
    RowReverse,
    Column,
    ColumnReverse,
}

impl FlexDir {
    pub fn is_row(self) -> bool {
        matches!(self, FlexDir::Row | FlexDir::RowReverse)
    }
    pub fn is_reverse(self) -> bool {
        matches!(self, FlexDir::RowReverse | FlexDir::ColumnReverse)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Justify {
    Normal,
    Start,
    End,
    Center,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
    Stretch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Auto,
    Normal,
    Stretch,
    Start,
    End,
    Center,
    Baseline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListStyle {
    None,
    Disc,
    Circle,
    Square,
    Decimal,
    DecimalZero,
    LowerAlpha,
    UpperAlpha,
    LowerRoman,
    UpperRoman,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VAlign {
    Baseline,
    Middle,
    Top,
    Bottom,
    TextTop,
    TextBottom,
    Sub,
    Super,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectFit {
    Fill,
    Contain,
    Cover,
    None,
    ScaleDown,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineHeight {
    Normal,
    Px(f32),
    Num(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BorderStyle {
    None,
    Solid,
    Dashed,
    Dotted,
    Double,
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Track {
    Px(f32),
    Pct(f32),
    Fr(f32),
    Auto,
    MinContent,
    MaxContent,
    /// minmax(min, max): min in px (auto/min-content → 0 marker -1), max track
    MinMax(f32, Box<Track>),
    FitContent(f32),
}

use alloc::boxed::Box;

#[derive(Clone, Debug, PartialEq, Default)]
pub struct GridTemplate {
    pub tracks: Vec<Track>,
    /// repeat(auto-fill|auto-fit, track…): (fit, tracks, insert index)
    pub auto_repeat: Option<(bool, Vec<Track>, usize)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridLine {
    Auto,
    Line(i32),
    Span(u32),
}

#[derive(Clone, Debug, PartialEq)]
pub enum BgImage {
    Linear { angle: f32, stops: Vec<(Color, Option<f32>)>, repeating: bool },
    Radial { stops: Vec<(Color, Option<f32>)>, circle: bool, at: (f32, f32), size: RadSize, repeating: bool },
    /// conic-gradient: start angle (deg), centre (fractions), stops in fractions of a turn.
    Conic { from: f32, at: (f32, f32), stops: Vec<(Color, Option<f32>)>, repeating: bool },
    Url(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RadSize {
    FarthestCorner,
    FarthestSide,
    ClosestSide,
    ClosestCorner,
    /// explicit radii (px); circle uses .0 for both
    Px(f32, f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outline {
    pub width: f32,
    pub color: Color,
    pub style: BorderStyle,
    pub offset: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadow {
    pub dx: f32,
    pub dy: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BgSize {
    Auto,
    Cover,
    Contain,
    /// explicit width / height (Auto keeps the aspect ratio)
    Len(Len, Len),
}

#[derive(Clone, Debug)]
pub struct Style {
    pub display: Display,
    pub position: Position,
    pub inset: [Len; 4],
    pub float: Float,
    pub clear: Clear,
    pub width: Len,
    pub height: Len,
    pub min_width: Len,
    pub min_height: Len,
    pub max_width: Len,
    pub max_height: Len,
    pub margin: [Len; 4],
    pub padding: [Len; 4],
    pub border_w: [f32; 4],
    pub border_c: [Color; 4],
    pub border_s: [BorderStyle; 4],
    pub radius: [Len; 4],
    pub bg: Color,
    pub bg_image: Option<BgImage>,
    pub bg_size: BgSize,
    pub color: Color,
    pub opacity: f32,
    pub font_size: f32,
    pub font_weight: u16,
    pub italic: bool,
    pub font_family: u8,
    pub line_height: LineHeight,
    pub text_align: TextAlign,
    pub text_align_set: bool,
    /// text-align: -webkit-center (also centers block children, like <center>).
    pub center_blocks: bool,
    pub decoration: u8,
    pub decoration_color: Option<Color>,
    pub text_transform: TextTransform,
    pub white_space: WhiteSpace,
    pub letter_spacing: f32,
    pub word_spacing: f32,
    pub text_indent: Len,
    pub ellipsis: bool,
    pub visible: bool,
    pub overflow_x: Overflow,
    pub overflow_y: Overflow,
    pub border_box: bool,
    pub flex_dir: FlexDir,
    pub flex_wrap: bool,
    pub justify: Justify,
    pub align_items: Align,
    pub align_self: Align,
    pub align_content: Justify,
    pub justify_items: Align,
    pub justify_self: Align,
    pub grow: f32,
    pub shrink: f32,
    pub basis: Len,
    pub order: i32,
    pub row_gap: Len,
    pub col_gap: Len,
    pub grid_cols: GridTemplate,
    pub grid_rows: GridTemplate,
    pub grid_auto_rows: Option<Track>,
    pub grid_col: (GridLine, GridLine),
    pub grid_row: (GridLine, GridLine),
    pub grid_areas: Option<Rc<Vec<Vec<String>>>>,
    pub grid_area: Option<String>,
    pub grid_flow_column: bool,
    pub list_style: ListStyle,
    pub list_inside: bool,
    pub z_index: Option<i32>,
    pub shadow: Option<Shadow>,
    pub object_fit: ObjectFit,
    pub valign: VAlign,
    pub content: Option<String>,
    pub aspect_ratio: Option<f32>,
    pub border_collapse: bool,
    pub border_spacing: f32,
    pub translate: (Len, Len),
    pub clipped_away: bool,
    pub columns: u16,
    pub vars: Rc<VarScope>,
    pub pointer: bool,
    /// filter / backdrop-filter / transform matrix / blend mode.
    pub fx: Option<Rc<super::fx::Fx>>,
    pub text_shadow: Option<Shadow>,
    pub outline: Option<Outline>,
    pub outline_offset: f32,
    pub bg_pos: (Len, Len),
    pub bg_repeat: (bool, bool),
    pub accent: Option<Color>,
    pub deco_style: u8,
}

impl Default for Style {
    fn default() -> Self {
        let black = Color::rgb(0, 0, 0);
        Style {
            display: Display::Inline,
            position: Position::Static,
            inset: [Len::Auto; 4],
            float: Float::None,
            clear: Clear::None,
            width: Len::Auto,
            height: Len::Auto,
            min_width: Len::Auto,
            min_height: Len::Auto,
            max_width: Len::None,
            max_height: Len::None,
            margin: [Len::Px(0.0); 4],
            padding: [Len::Px(0.0); 4],
            border_w: [0.0; 4],
            border_c: [black; 4],
            border_s: [BorderStyle::None; 4],
            radius: [Len::Px(0.0); 4],
            bg: Color::rgba(0, 0, 0, 0),
            bg_image: None,
            bg_size: BgSize::Auto,
            color: black,
            opacity: 1.0,
            font_size: 16.0,
            font_weight: 400,
            italic: false,
            font_family: FAMILY_SERIF,
            line_height: LineHeight::Normal,
            text_align: TextAlign::Left,
            text_align_set: false,
            center_blocks: false,
            decoration: 0,
            decoration_color: None,
            text_transform: TextTransform::None,
            white_space: WhiteSpace::Normal,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            text_indent: Len::Px(0.0),
            ellipsis: false,
            visible: true,
            overflow_x: Overflow::Visible,
            overflow_y: Overflow::Visible,
            border_box: false,
            flex_dir: FlexDir::Row,
            flex_wrap: false,
            justify: Justify::Normal,
            align_items: Align::Normal,
            align_self: Align::Auto,
            align_content: Justify::Normal,
            justify_items: Align::Normal,
            justify_self: Align::Auto,
            grow: 0.0,
            shrink: 1.0,
            basis: Len::Auto,
            order: 0,
            row_gap: Len::Px(0.0),
            col_gap: Len::Px(0.0),
            grid_cols: GridTemplate::default(),
            grid_rows: GridTemplate::default(),
            grid_auto_rows: None,
            grid_col: (GridLine::Auto, GridLine::Auto),
            grid_row: (GridLine::Auto, GridLine::Auto),
            grid_areas: None,
            grid_area: None,
            grid_flow_column: false,
            list_style: ListStyle::Disc,
            list_inside: false,
            z_index: None,
            shadow: None,
            object_fit: ObjectFit::Fill,
            valign: VAlign::Baseline,
            content: None,
            aspect_ratio: None,
            border_collapse: false,
            border_spacing: 0.0,
            translate: (Len::Px(0.0), Len::Px(0.0)),
            clipped_away: false,
            columns: 0,
            vars: Rc::new(VarScope::default()),
            pointer: false,
            fx: None,
            text_shadow: None,
            outline: None,
            outline_offset: 0.0,
            bg_pos: (Len::Pct(0.0), Len::Pct(0.0)),
            bg_repeat: (true, true),
            accent: None,
            deco_style: 0,
        }
    }
}

impl Style {
    /// Inherited properties from `parent`, everything else initial.
    pub fn inherit_from(parent: &Style) -> Style {
        let mut s = Style::default();
        s.color = parent.color;
        s.font_size = parent.font_size;
        s.font_weight = parent.font_weight;
        s.italic = parent.italic;
        s.font_family = parent.font_family;
        s.line_height = parent.line_height;
        s.text_align = parent.text_align;
        s.text_align_set = parent.text_align_set;
        s.center_blocks = parent.center_blocks;
        s.text_transform = parent.text_transform;
        s.white_space = parent.white_space;
        s.letter_spacing = parent.letter_spacing;
        s.word_spacing = parent.word_spacing;
        s.text_indent = parent.text_indent;
        s.visible = parent.visible;
        s.list_style = parent.list_style;
        s.list_inside = parent.list_inside;
        s.border_collapse = parent.border_collapse;
        s.border_spacing = parent.border_spacing;
        s.vars = parent.vars.clone();
        s.pointer = parent.pointer;
        s.text_shadow = parent.text_shadow;
        s.accent = parent.accent;
        // text-decoration is not inherited but propagates to inline descendants.
        s.decoration = parent.decoration;
        s.decoration_color = parent.decoration_color;
        s
    }

    pub fn line_height_px(&self, normal: f32) -> f32 {
        match self.line_height {
            LineHeight::Normal => normal,
            LineHeight::Px(v) => v,
            LineHeight::Num(n) => n * self.font_size,
        }
    }

    pub fn is_positioned(&self) -> bool {
        self.position != Position::Static
    }

    pub fn is_out_of_flow(&self) -> bool {
        matches!(self.position, Position::Absolute | Position::Fixed)
    }

    pub fn establishes_bfc(&self) -> bool {
        self.overflow_x.clips()
            || self.overflow_y.clips()
            || self.float != Float::None
            || self.is_out_of_flow()
            || matches!(self.display, Display::InlineBlock | Display::FlowRoot | Display::TableCell | Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid)
    }
}

// ───────────────────────────── length parsing ─────────────────────────────

#[derive(Clone, Copy)]
pub struct LenCtx {
    pub em: f32,
    pub rem: f32,
    pub vw: f32,
    pub vh: f32,
}

#[derive(Clone, Copy, Debug)]
struct Lin {
    px: f32,
    pct: f32,
    /// unitless number
    num: Option<f32>,
}

impl Lin {
    fn px(v: f32) -> Lin {
        Lin { px: v, pct: 0.0, num: None }
    }
}

fn unit_value(num: f32, unit: &str, cx: &LenCtx) -> Option<Lin> {
    let px = match unit {
        "px" => num,
        "" => return Some(Lin { px: num, pct: 0.0, num: Some(num) }),
        "%" => return Some(Lin { px: 0.0, pct: num, num: None }),
        "em" => num * cx.em,
        "rem" => num * cx.rem,
        "vw" | "svw" | "lvw" | "dvw" | "cqw" | "cqi" => num * cx.vw / 100.0,
        "vh" | "svh" | "lvh" | "dvh" | "cqh" | "cqb" => num * cx.vh / 100.0,
        "vmin" => num * cx.vw.min(cx.vh) / 100.0,
        "vmax" => num * cx.vw.max(cx.vh) / 100.0,
        "pt" => num * 4.0 / 3.0,
        "pc" => num * 16.0,
        "in" => num * 96.0,
        "cm" => num * 96.0 / 2.54,
        "mm" => num * 96.0 / 25.4,
        "q" => num * 96.0 / 101.6,
        "ch" => num * cx.em * 0.5,
        "ex" => num * cx.em * 0.5,
        "lh" | "rlh" => num * cx.em * 1.2,
        "fr" => return None,
        "deg" | "s" | "ms" | "turn" | "rad" => num,
        _ => return None,
    };
    Some(Lin::px(px))
}

fn split_num_unit(s: &str) -> Option<(f32, String)> {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let mut seen_digit = false;
    while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
        seen_digit = true;
        i += 1;
    }
    // exponent
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') && i + 1 < b.len() && (b[i + 1].is_ascii_digit() || b[i + 1] == b'-' || b[i + 1] == b'+') {
        i += 2;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
    }
    if !seen_digit {
        return None;
    }
    let num: f32 = s[..i].parse().ok()?;
    Some((num, s[i..].to_ascii_lowercase()))
}

// calc() evaluator ---------------------------------------------------------

struct CalcP<'a> {
    s: &'a [u8],
    i: usize,
    cx: LenCtx,
}

impl<'a> CalcP<'a> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn expr(&mut self) -> Option<Lin> {
        let mut a = self.term()?;
        loop {
            self.ws();
            if self.i >= self.s.len() {
                break;
            }
            let c = self.s[self.i];
            if c == b'+' || c == b'-' {
                self.i += 1;
                let b = self.term()?;
                let sign = if c == b'+' { 1.0 } else { -1.0 };
                a = Lin {
                    px: a.px + sign * b.px,
                    pct: a.pct + sign * b.pct,
                    num: match (a.num, b.num) {
                        (Some(x), Some(y)) => Some(x + sign * y),
                        _ => None,
                    },
                };
                if a.num.is_none() && b.num.is_some() {
                    a.px += sign * b.num.unwrap_or(0.0) * 0.0;
                }
            } else {
                break;
            }
        }
        Some(a)
    }

    fn term(&mut self) -> Option<Lin> {
        let mut a = self.factor()?;
        loop {
            self.ws();
            if self.i >= self.s.len() {
                break;
            }
            let c = self.s[self.i];
            if c == b'*' || c == b'/' {
                self.i += 1;
                let b = self.factor()?;
                if c == b'*' {
                    if let Some(k) = b.num {
                        a = Lin { px: a.px * k, pct: a.pct * k, num: a.num.map(|x| x * k) };
                    } else if let Some(k) = a.num {
                        a = Lin { px: b.px * k, pct: b.pct * k, num: None };
                    } else {
                        return None;
                    }
                } else {
                    let k = b.num?;
                    if k == 0.0 {
                        return None;
                    }
                    a = Lin { px: a.px / k, pct: a.pct / k, num: a.num.map(|x| x / k) };
                }
            } else {
                break;
            }
        }
        Some(a)
    }

    fn factor(&mut self) -> Option<Lin> {
        self.ws();
        if self.i >= self.s.len() {
            return None;
        }
        let c = self.s[self.i];
        if c == b'(' {
            self.i += 1;
            let v = self.expr();
            self.ws();
            if self.i < self.s.len() && self.s[self.i] == b')' {
                self.i += 1;
            }
            return v;
        }
        if c.is_ascii_alphabetic() {
            // nested function
            let st = self.i;
            while self.i < self.s.len() && (self.s[self.i].is_ascii_alphanumeric() || self.s[self.i] == b'-') {
                self.i += 1;
            }
            let name = core::str::from_utf8(&self.s[st..self.i]).ok()?.to_ascii_lowercase();
            if self.i < self.s.len() && self.s[self.i] == b'(' {
                let open = self.i;
                let mut depth = 0;
                let mut j = open;
                while j < self.s.len() {
                    if self.s[j] == b'(' {
                        depth += 1;
                    } else if self.s[j] == b')' {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    j += 1;
                }
                let inner = core::str::from_utf8(&self.s[open + 1..j.min(self.s.len())]).ok()?;
                self.i = (j + 1).min(self.s.len());
                return eval_func(&name, inner, self.cx);
            }
            // keywords: pi, e
            return match name.as_str() {
                "pi" => Some(Lin { px: 0.0, pct: 0.0, num: Some(3.14159) }),
                "e" => Some(Lin { px: 0.0, pct: 0.0, num: Some(2.71828) }),
                _ => None,
            };
        }
        // number with unit
        let st = self.i;
        if self.i < self.s.len() && (self.s[self.i] == b'-' || self.s[self.i] == b'+') {
            self.i += 1;
        }
        while self.i < self.s.len() && (self.s[self.i].is_ascii_digit() || self.s[self.i] == b'.') {
            self.i += 1;
        }
        while self.i < self.s.len() && (self.s[self.i].is_ascii_alphabetic() || self.s[self.i] == b'%') {
            self.i += 1;
        }
        let tok = core::str::from_utf8(&self.s[st..self.i]).ok()?;
        let (num, unit) = split_num_unit(tok)?;
        unit_value(num, &unit, &self.cx)
    }
}

fn eval_calc(inner: &str, cx: LenCtx) -> Option<Lin> {
    let mut p = CalcP { s: inner.as_bytes(), i: 0, cx };
    p.expr()
}

fn eval_func(name: &str, inner: &str, cx: LenCtx) -> Option<Lin> {
    match name {
        "calc" | "-webkit-calc" | "-moz-calc" => eval_calc(inner, cx),
        "min" | "max" => {
            let args: Vec<Lin> = split_top(inner, b',').iter().filter_map(|a| eval_calc(a.trim(), cx)).collect();
            if args.is_empty() {
                return None;
            }
            // Only px-only args can be compared here; mixed % → pick a px one if any (layout keeps sanity).
            let px_only: Vec<&Lin> = args.iter().filter(|a| a.pct == 0.0).collect();
            if px_only.len() == args.len() {
                let mut best = args[0];
                for a in &args[1..] {
                    let v = a.num.unwrap_or(a.px);
                    let bv = best.num.unwrap_or(best.px);
                    if (name == "min" && v < bv) || (name == "max" && v > bv) {
                        best = *a;
                    }
                }
                return Some(best);
            }
            Some(args[0])
        }
        "clamp" => {
            let args: Vec<Lin> = split_top(inner, b',').iter().filter_map(|a| eval_calc(a.trim(), cx)).collect();
            if args.len() != 3 {
                return args.first().copied();
            }
            if args.iter().all(|a| a.pct == 0.0) {
                let v = args[1].px.max(args[0].px).min(args[2].px.max(args[0].px));
                return Some(Lin::px(v));
            }
            Some(args[1])
        }
        "var" => None,
        "env" => {
            let parts = split_top(inner, b',');
            parts.get(1).and_then(|f| eval_calc(f.trim(), cx)).or(Some(Lin::px(0.0)))
        }
        _ => None,
    }
}

/// Parses a single length / percentage (incl. math functions). `auto`, `none`, keywords handled.
pub fn parse_len(v: &str, cx: &LenCtx) -> Option<Len> {
    let s = v.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    match lower.as_str() {
        "auto" => return Some(Len::Auto),
        "none" => return Some(Len::None),
        "0" | "+0" | "-0" => return Some(Len::Px(0.0)),
        "min-content" | "-webkit-min-content" => return Some(Len::MinContent),
        "max-content" | "-webkit-max-content" => return Some(Len::MaxContent),
        "fit-content" | "-webkit-fit-content" | "-moz-fit-content" | "stretch" | "-webkit-fill-available" | "-moz-available" => {
            return Some(if lower.contains("fill") || lower.contains("available") || lower == "stretch" { Len::Auto } else { Len::FitContent })
        }
        _ => {}
    }
    if let Some(open) = lower.find('(') {
        let name = &lower[..open];
        let inner = &s[open + 1..s.rfind(')').unwrap_or(s.len())];
        if name == "min" || name == "max" {
            let args: Vec<Lin> = split_top(inner, b',').iter().filter_map(|a| eval_calc(a.trim(), *cx)).collect();
            if args.len() >= 2 && args.iter().any(|a| a.pct != 0.0) {
                let a = [args[0].px, args[0].pct, args[1].px, args[1].pct];
                return Some(if name == "min" { Len::Min(a) } else { Len::Max(a) });
            }
        }
        if name == "fit-content" {
            return Some(Len::FitContent);
        }
        let l = eval_func(name, inner, *cx)?;
        if let Some(n) = l.num {
            if n == 0.0 {
                return Some(Len::Px(0.0));
            }
        }
        return Some(if l.pct != 0.0 { if l.px == 0.0 { Len::Pct(l.pct) } else { Len::Calc(l.px, l.pct) } } else { Len::Px(l.px) });
    }
    let (num, unit) = split_num_unit(s)?;
    let l = unit_value(num, &unit, cx)?;
    if l.num.is_some() {
        // Unitless non-zero lengths are invalid (quirks mode accepts them; so do we).
        return Some(Len::Px(num));
    }
    Some(if l.pct != 0.0 { Len::Pct(l.pct) } else { Len::Px(l.px) })
}

fn parse_px(v: &str, cx: &LenCtx) -> Option<f32> {
    parse_len(v, cx).and_then(|l| l.resolve(None))
}

fn parse_number(v: &str) -> Option<f32> {
    let s = v.trim();
    if let Some(p) = s.strip_suffix('%') {
        return p.trim().parse::<f32>().ok().map(|x| x / 100.0);
    }
    s.parse::<f32>().ok()
}

// ───────────────────────────── var() substitution ─────────────────────────────

/// CSS custom properties visible to an element: the ones it declares itself plus a link to
/// its parent's scope. Elements that declare variables used to copy the parent's whole map;
/// sites like github.com define thousands of variables and set more on every component, so
/// those copies cost hundreds of MB and much of the page's style time.
#[derive(Debug, Default)]
pub struct VarScope {
    own: BTreeMap<String, String>,
    parent: Option<Rc<VarScope>>,
    depth: u16,
}

impl VarScope {
    /// A child scope holding `own` on top of `parent`.
    pub fn child(parent: Rc<VarScope>, own: BTreeMap<String, String>) -> VarScope {
        let depth = parent.depth + 1;
        if depth > 24 {
            // Keep lookups short on very deep chains: flatten into one map.
            let mut flat = BTreeMap::new();
            parent.collect_into(&mut flat);
            flat.extend(own);
            return VarScope { own: flat, parent: None, depth: 0 };
        }
        VarScope { own, parent: Some(parent), depth }
    }

    pub fn get(&self, name: &str) -> Option<&String> {
        let mut cur = self;
        loop {
            if let Some(v) = cur.own.get(name) {
                return Some(v);
            }
            match &cur.parent {
                Some(p) => cur = p,
                None => return None,
            }
        }
    }

    fn collect_into(&self, out: &mut BTreeMap<String, String>) {
        if let Some(p) = &self.parent {
            p.collect_into(out);
        }
        for (k, v) in &self.own {
            out.insert(k.clone(), v.clone());
        }
    }
}

pub fn substitute_vars(v: &str, vars: &VarScope, depth: usize) -> Option<String> {
    if !v.contains("var(") {
        return Some(String::from(v));
    }
    if depth > 12 {
        return None;
    }
    let mut out = String::with_capacity(v.len());
    let b = v.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if v[i..].starts_with("var(") {
            let open = i + 3;
            let mut depth_p = 0;
            let mut j = open;
            while j < b.len() {
                if b[j] == b'(' {
                    depth_p += 1;
                } else if b[j] == b')' {
                    depth_p -= 1;
                    if depth_p == 0 {
                        break;
                    }
                }
                j += 1;
            }
            let inner = &v[open + 1..j.min(b.len())];
            let (name, fallback) = match inner.find(',') {
                Some(p) => (inner[..p].trim(), Some(inner[p + 1..].trim())),
                None => (inner.trim(), None),
            };
            let rep = match vars.get(name) {
                Some(val) if !val.trim().is_empty() || fallback.is_none() => substitute_vars(val, vars, depth + 1),
                _ => match fallback {
                    Some(f) => substitute_vars(f, vars, depth + 1),
                    None => None,
                },
            };
            out.push_str(&rep?);
            i = j + 1;
            continue;
        }
        let ch_len = match b[i] {
            x if x < 0x80 => 1,
            x if x >> 5 == 0b110 => 2,
            x if x >> 4 == 0b1110 => 3,
            _ => 4,
        };
        out.push_str(&v[i..(i + ch_len).min(b.len())]);
        i += ch_len;
    }
    Some(out)
}

// ───────────────────────────── property application ─────────────────────────────

pub(crate) fn parse_font_family(v: &str) -> u8 {
    for f in v.split(',') {
        let f = f.trim().trim_matches(|c| c == '"' || c == '\'').to_ascii_lowercase();
        let fam = match f.as_str() {
            "serif" | "times" | "times new roman" | "georgia" | "garamond" | "cambria" | "palatino" | "book antiqua"
            | "merriweather" | "lora" | "playfair display" | "pt serif" | "noto serif" | "source serif pro" | "libre baskerville"
            | "linux libertine" | "baskerville" | "charter" | "iowan old style" => Some(FAMILY_SERIF),
            "monospace" | "consolas" | "courier" | "courier new" | "menlo" | "monaco" | "sfmono-regular" | "sf mono"
            | "ui-monospace" | "lucida console" | "liberation mono" | "roboto mono" | "source code pro" | "fira code"
            | "fira mono" | "jetbrains mono" | "cascadia code" | "cascadia mono" | "dejavu sans mono" | "ubuntu mono" => Some(FAMILY_MONO),
            "system-ui" | "-apple-system" | "blinkmacsystemfont" | "segoe ui" | "ui-sans-serif" | "segoe ui variable"
            | "segoe ui emoji" => Some(FAMILY_SYSTEM),
            "sans-serif" | "arial" | "helvetica" | "helvetica neue" | "verdana" | "tahoma" | "trebuchet ms" | "liberation sans"
            | "noto sans" | "dejavu sans" | "lucida grande" | "geneva" | "calibri" => Some(FAMILY_SANS),
            _ => None,
        };
        if let Some(x) = fam {
            return x;
        }
    }
    // Unknown web fonts (Inter, Roboto, Open Sans, Poppins…) fall back to a sans face.
    FAMILY_SANS
}

fn font_size_keyword(v: &str, parent: f32) -> Option<f32> {
    Some(match v {
        "xx-small" => 9.0,
        "x-small" => 10.0,
        "small" => 13.0,
        "medium" => 16.0,
        "large" => 18.0,
        "x-large" => 24.0,
        "xx-large" => 32.0,
        "xxx-large" => 48.0,
        "smaller" => parent / 1.2,
        "larger" => parent * 1.2,
        _ => return None,
    })
}

fn parse_weight(v: &str, parent: u16) -> Option<u16> {
    Some(match v {
        "normal" => 400,
        "bold" => 700,
        "bolder" => {
            if parent < 350 {
                400
            } else if parent < 550 {
                700
            } else {
                900
            }
        }
        "lighter" => {
            if parent < 550 {
                100
            } else if parent < 750 {
                400
            } else {
                700
            }
        }
        x => x.parse::<f32>().ok()? as u16,
    })
}

fn parse_border_style(v: &str) -> Option<BorderStyle> {
    Some(match v {
        "none" | "hidden" => BorderStyle::None,
        "solid" => BorderStyle::Solid,
        "dashed" => BorderStyle::Dashed,
        "dotted" => BorderStyle::Dotted,
        "double" => BorderStyle::Double,
        "groove" | "ridge" | "inset" | "outset" => BorderStyle::Other,
        _ => return None,
    })
}

fn border_width_kw(v: &str) -> Option<f32> {
    Some(match v {
        "thin" => 1.0,
        "medium" => 3.0,
        "thick" => 5.0,
        _ => return None,
    })
}

/// Splits a value on whitespace at top level (keeps functions intact).
pub fn tokens(v: &str) -> Vec<&str> {
    let b = v.as_bytes();
    let mut out = Vec::new();
    let mut depth = 0;
    let mut start: Option<usize> = None;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'(' {
            depth += 1;
        } else if c == b')' {
            depth -= 1;
        } else if (c == b'"' || c == b'\'') && depth == 0 {
            let q = c;
            if start.is_none() {
                start = Some(i);
            }
            i += 1;
            while i < b.len() && b[i] != q {
                i += 1;
            }
        }
        if c.is_ascii_whitespace() && depth == 0 {
            if let Some(s) = start.take() {
                out.push(&v[s..i]);
            }
        } else if start.is_none() {
            start = Some(i);
        }
        i += 1;
    }
    if let Some(s) = start {
        out.push(&v[s..]);
    }
    out
}

fn four<T: Copy>(vals: &[T]) -> Option<[T; 4]> {
    Some(match vals.len() {
        1 => [vals[0]; 4],
        2 => [vals[0], vals[1], vals[0], vals[1]],
        3 => [vals[0], vals[1], vals[2], vals[1]],
        4 => [vals[0], vals[1], vals[2], vals[3]],
        _ => return None,
    })
}

fn parse_angle(t: &str) -> Option<f32> {
    let t = t.trim();
    if let Some(n) = t.strip_suffix("deg") {
        return n.parse().ok();
    }
    if let Some(n) = t.strip_suffix("turn") {
        return n.parse::<f32>().ok().map(|x| x * 360.0);
    }
    if let Some(n) = t.strip_suffix("rad") {
        return n.parse::<f32>().ok().map(|x| x * 57.29578);
    }
    if let Some(n) = t.strip_suffix("grad") {
        return n.parse::<f32>().ok().map(|x| x * 0.9);
    }
    None
}

fn parse_stops(args: &[&str], cur: Color) -> Vec<(Color, Option<f32>)> {
    let mut out = Vec::new();
    for a in args {
        let toks = tokens(a.trim());
        if toks.is_empty() {
            continue;
        }
        let col = if toks[0].eq_ignore_ascii_case("currentcolor") { Some(cur) } else { parse_color(toks[0]) };
        let Some(c) = col else { continue };
        let pos = toks.get(1).and_then(|p| p.trim().strip_suffix('%')).and_then(|p| p.parse::<f32>().ok()).map(|x| x / 100.0);
        out.push((c, pos));
        if let Some(p2) = toks.get(2).and_then(|p| p.trim().strip_suffix('%')).and_then(|p| p.parse::<f32>().ok()) {
            out.push((c, Some(p2 / 100.0)));
        }
    }
    out
}

pub fn parse_gradient(v: &str, cur: Color) -> Option<BgImage> {
    let lower = v.trim().to_ascii_lowercase();
    let open = lower.find('(')?;
    let name = lower[..open].trim_start_matches("-webkit-").trim_start_matches("-moz-");
    let inner = &v.trim()[open + 1..v.trim().rfind(')')?];
    let args = split_top(inner, b',');
    match name {
        "linear-gradient" | "repeating-linear-gradient" => {
            let first = args.first()?.trim().to_ascii_lowercase();
            let (angle, rest): (f32, &[&str]) = if let Some(a) = parse_angle(&first) {
                (a, &args[1..])
            } else if let Some(dir) = first.strip_prefix("to ") {
                let d = dir.trim();
                let a = match d {
                    "top" => 0.0,
                    "right" => 90.0,
                    "bottom" => 180.0,
                    "left" => 270.0,
                    "top right" | "right top" => 45.0,
                    "bottom right" | "right bottom" => 135.0,
                    "bottom left" | "left bottom" => 225.0,
                    "top left" | "left top" => 315.0,
                    _ => 180.0,
                };
                (a, &args[1..])
            } else {
                (180.0, &args[..])
            };
            let stops = parse_stops(rest, cur);
            if stops.is_empty() {
                return None;
            }
            Some(BgImage::Linear { angle, stops, repeating: name.starts_with("repeating") })
        }
        "radial-gradient" | "repeating-radial-gradient" => {
            let first = args.first()?.trim();
            let skip = parse_color(tokens(first).first().copied().unwrap_or("")).is_none();
            let stops = parse_stops(if skip { &args[1..] } else { &args[..] }, cur);
            if stops.is_empty() {
                return None;
            }
            let mut circle = false;
            let mut at = (0.5, 0.5);
            let mut size = RadSize::FarthestCorner;
            if skip {
                let fl = first.to_ascii_lowercase();
                let (shape_part, at_part) = match fl.find("at ") {
                    Some(i) => (&fl[..i], Some(&fl[i + 3..])),
                    None => (fl.as_str(), None),
                };
                let mut px: Vec<f32> = Vec::new();
                for t in tokens(shape_part) {
                    match t {
                        "circle" => circle = true,
                        "ellipse" => {}
                        "closest-side" => size = RadSize::ClosestSide,
                        "farthest-side" => size = RadSize::FarthestSide,
                        "closest-corner" => size = RadSize::ClosestCorner,
                        "farthest-corner" => size = RadSize::FarthestCorner,
                        _ => {
                            if let Some(v) = t.strip_suffix("px").and_then(|x| x.parse::<f32>().ok()) {
                                px.push(v);
                            } else if let Some(v) = t.strip_suffix("em").and_then(|x| x.parse::<f32>().ok()) {
                                px.push(v * 16.0);
                            }
                        }
                    }
                }
                if !px.is_empty() {
                    if px.len() == 1 {
                        circle = true;
                    }
                    size = RadSize::Px(px[0], *px.get(1).unwrap_or(&px[0]));
                }
                if let Some(a) = at_part {
                    at = parse_pos_frac(a);
                }
            }
            Some(BgImage::Radial { stops, circle, at, size, repeating: name.starts_with("repeating") })
        }
        "conic-gradient" | "repeating-conic-gradient" => {
            let first = args.first()?.trim().to_ascii_lowercase();
            let skip = first.starts_with("from") || first.starts_with("at") || first.starts_with("in ");
            let mut from = 0.0;
            let mut at = (0.5, 0.5);
            if skip {
                let (from_part, at_part) = match first.find("at ") {
                    Some(i) => (&first[..i], Some(&first[i + 3..])),
                    None => (first.as_str(), None),
                };
                if let Some(f) = from_part.trim().strip_prefix("from") {
                    from = parse_angle(f.trim()).unwrap_or(0.0);
                }
                if let Some(a) = at_part {
                    at = parse_pos_frac(a);
                }
            }
            let rest = if skip { &args[1..] } else { &args[..] };
            let mut stops: Vec<(Color, Option<f32>)> = Vec::new();
            for a in rest {
                let toks = tokens(a.trim());
                let Some(t0) = toks.first() else { continue };
                let col = if t0.eq_ignore_ascii_case("currentcolor") { Some(cur) } else { parse_color(t0) };
                let Some(c) = col else { continue };
                let posf = |p: &str| -> Option<f32> {
                    let p = p.trim();
                    if let Some(x) = p.strip_suffix('%') {
                        x.parse::<f32>().ok().map(|v| v / 100.0)
                    } else {
                        parse_angle(p).map(|d| d / 360.0)
                    }
                };
                stops.push((c, toks.get(1).and_then(|p| posf(p))));
                if let Some(p2) = toks.get(2).and_then(|p| posf(p)) {
                    stops.push((c, Some(p2)));
                }
            }
            if stops.is_empty() {
                return None;
            }
            Some(BgImage::Conic { from, at, stops, repeating: name.starts_with("repeating") })
        }
        _ => None,
    }
}

fn parse_track(t: &str, cx: &LenCtx) -> Option<Track> {
    let t = t.trim();
    let lower = t.to_ascii_lowercase();
    if let Some(n) = lower.strip_suffix("fr") {
        return n.parse::<f32>().ok().map(Track::Fr);
    }
    match lower.as_str() {
        "auto" => return Some(Track::Auto),
        "min-content" => return Some(Track::MinContent),
        "max-content" => return Some(Track::MaxContent),
        _ => {}
    }
    if let Some(inner) = lower.strip_prefix("minmax(") {
        let inner = inner.trim_end_matches(')');
        let parts = split_top(inner, b',');
        if parts.len() == 2 {
            let min = match parts[0].trim() {
                "auto" | "min-content" | "max-content" | "0" => -1.0,
                x => parse_len(x, cx).and_then(|l| l.resolve(None)).unwrap_or(-1.0),
            };
            let max = parse_track(parts[1], cx)?;
            return Some(Track::MinMax(min, Box::new(max)));
        }
        return None;
    }
    if let Some(inner) = lower.strip_prefix("fit-content(") {
        return parse_px(inner.trim_end_matches(')'), cx).map(Track::FitContent);
    }
    match parse_len(t, cx)? {
        Len::Px(p) => Some(Track::Px(p)),
        Len::Pct(p) => Some(Track::Pct(p)),
        Len::Calc(px, _) => Some(Track::Px(px)),
        Len::Min(a) | Len::Max(a) => Some(if a[1] != 0.0 { Track::Pct(a[1]) } else { Track::Px(a[0]) }),
        _ => Some(Track::Auto),
    }
}

pub fn parse_grid_template(v: &str, cx: &LenCtx) -> GridTemplate {
    let mut g = GridTemplate::default();
    if v.trim().eq_ignore_ascii_case("none") {
        return g;
    }
    for tok in tokens(v) {
        if tok.starts_with('[') {
            continue; // line names
        }
        let lower = tok.to_ascii_lowercase();
        if lower.starts_with("repeat(") && tok.ends_with(')') {
            let inner = &tok[7..tok.len() - 1];
            let parts = split_top(inner, b',');
            if parts.len() < 2 {
                continue;
            }
            let count = parts[0].trim().to_ascii_lowercase();
            let rest = parts[1..].join(",");
            let tracks: Vec<Track> = tokens(&rest).iter().filter(|t| !t.starts_with('[')).filter_map(|t| parse_track(t, cx)).collect();
            if count == "auto-fill" || count == "auto-fit" {
                g.auto_repeat = Some((count == "auto-fit", tracks, g.tracks.len()));
            } else if let Ok(n) = count.parse::<usize>() {
                for _ in 0..n.min(64) {
                    g.tracks.extend(tracks.iter().cloned());
                }
            }
            let _ = inner;
            continue;
        }
        if let Some(t) = parse_track(tok, cx) {
            g.tracks.push(t);
        }
    }
    g
}

fn parse_grid_line(v: &str) -> GridLine {
    let t = v.trim().to_ascii_lowercase();
    if t == "auto" || t.is_empty() {
        return GridLine::Auto;
    }
    if let Some(n) = t.strip_prefix("span") {
        let n = n.trim();
        return GridLine::Span(n.parse::<u32>().unwrap_or(1).max(1));
    }
    match t.parse::<i32>() {
        Ok(n) if n != 0 => GridLine::Line(n),
        _ => GridLine::Auto,
    }
}

fn parse_grid_pair(v: &str) -> (GridLine, GridLine) {
    let parts: Vec<&str> = v.split('/').collect();
    let a = parse_grid_line(parts[0]);
    let b = parts.get(1).map(|x| parse_grid_line(x)).unwrap_or(GridLine::Auto);
    (a, b)
}

fn parse_shadow(v: &str, cx: &LenCtx, cur: Color) -> Option<Shadow> {
    let first = split_top(v, b',').into_iter().find(|s| !s.contains("inset"))?;
    let mut nums: Vec<f32> = Vec::new();
    let mut color = Color::rgba(0, 0, 0, 64);
    for t in tokens(first) {
        if let Some(px) = parse_len(t, cx).and_then(|l| l.resolve(None)) {
            nums.push(px);
        } else if t.eq_ignore_ascii_case("currentcolor") {
            color = cur;
        } else if let Some(c) = parse_color(t) {
            color = c;
        }
    }
    if nums.len() < 2 || color.a == 0 {
        return None;
    }
    Some(Shadow {
        dx: nums[0],
        dy: nums[1],
        blur: nums.get(2).copied().unwrap_or(0.0),
        spread: nums.get(3).copied().unwrap_or(0.0),
        color,
    })
}

/// `filter` / `backdrop-filter` function list.
fn parse_filters(v: &str, cx: &LenCtx, cur: Color) -> Vec<super::fx::Filter> {
    use super::fx::{DropShadow, Filter};
    let mut out = Vec::new();
    for t in tokens(v) {
        let tl = t.to_ascii_lowercase();
        let Some(open) = tl.find('(') else { continue };
        let fname = tl[..open].trim();
        let inner = t[open + 1..t.len().saturating_sub(1)].trim();
        let amount = |def: f32| -> f32 {
            if inner.is_empty() {
                return def;
            }
            if let Some(p) = inner.strip_suffix('%') {
                p.trim().parse::<f32>().map(|x| x / 100.0).unwrap_or(def)
            } else {
                inner.parse::<f32>().unwrap_or(def)
            }
        };
        out.push(match fname {
            "grayscale" => Filter::Gray(amount(1.0)),
            "sepia" => Filter::Sepia(amount(1.0)),
            "invert" => Filter::Invert(amount(1.0)),
            "brightness" => Filter::Bright(amount(1.0)),
            "contrast" => Filter::Contrast(amount(1.0)),
            "saturate" => Filter::Saturate(amount(1.0)),
            "opacity" => Filter::Opacity(amount(1.0)),
            "hue-rotate" => Filter::Hue(super::fx::deg(parse_angle(inner).unwrap_or(0.0))),
            "blur" => Filter::Blur(parse_px(inner, cx).unwrap_or(0.0)),
            "drop-shadow" => {
                let mut nums: Vec<f32> = Vec::new();
                let mut color = Color::rgba(0, 0, 0, 128);
                for x in tokens(inner) {
                    if let Some(px) = parse_px(x, cx) {
                        nums.push(px);
                    } else if x.eq_ignore_ascii_case("currentcolor") {
                        color = cur;
                    } else if let Some(c) = parse_color(x) {
                        color = c;
                    }
                }
                if nums.len() < 2 {
                    continue;
                }
                Filter::Drop(DropShadow { dx: nums[0], dy: nums[1], blur: nums.get(2).copied().unwrap_or(0.0), color })
            }
            _ => continue,
        });
    }
    out
}

/// Linear part of a `transform` list (translations are kept by layout).
fn parse_transform_matrix(v: &str, cx: &LenCtx) -> super::fx::Mat {
    use super::fx;
    let mut m = fx::IDENT;
    let num = |x: &str| -> f32 {
        let x = x.trim();
        if let Some(p) = x.strip_suffix('%') {
            p.parse::<f32>().map(|v| v / 100.0).unwrap_or(1.0)
        } else {
            x.parse::<f32>().unwrap_or(1.0)
        }
    };
    let ang = |x: &str| -> f32 { fx::deg(parse_angle(x.trim()).unwrap_or(if x.trim() == "0" { 0.0 } else { 0.0 })) };
    for t in tokens(v) {
        let tl = t.to_ascii_lowercase();
        let Some(open) = tl.find('(') else { continue };
        let fname = &tl[..open];
        let inner = &t[open + 1..t.len().saturating_sub(1)];
        let args: Vec<&str> = split_top(inner, b',').into_iter().flat_map(|a| if a.contains(',') { alloc::vec![a] } else { tokens(a) }).collect();
        let step = match fname {
            "rotate" | "rotatez" => fx::rotate(ang(args.first().copied().unwrap_or("0"))),
            "rotate3d" if args.len() == 4 => fx::rotate(ang(args[3]) * if num(args[2]) < 0.0 { -1.0 } else { 1.0 }),
            "scale" | "scale3d" => {
                let sx = num(args.first().copied().unwrap_or("1"));
                let sy = args.get(1).map(|x| num(x)).unwrap_or(sx);
                fx::scale(sx, sy)
            }
            "scalex" => fx::scale(num(args.first().copied().unwrap_or("1")), 1.0),
            "scaley" => fx::scale(1.0, num(args.first().copied().unwrap_or("1"))),
            "skew" => fx::skew(ang(args.first().copied().unwrap_or("0")), ang(args.get(1).copied().unwrap_or("0"))),
            "skewx" => fx::skew(ang(args.first().copied().unwrap_or("0")), 0.0),
            "skewy" => fx::skew(0.0, ang(args.first().copied().unwrap_or("0"))),
            "matrix" if args.len() == 6 => {
                let n: Vec<f32> = args.iter().map(|x| x.trim().parse::<f32>().unwrap_or(0.0)).collect();
                [n[0], n[1], n[2], n[3], 0.0, 0.0]
            }
            "translate" | "translatex" | "translatey" | "translate3d" | "translatez" | "perspective" => continue,
            _ => continue,
        };
        let _ = cx;
        m = fx::mul(&m, &step);
    }
    m
}

/// `background-position` → (x, y) lengths (percentages refer to free space).
fn parse_bg_pos(v: &str, cx: &LenCtx) -> (Len, Len) {
    let t = tokens(v);
    let kw = |x: &str| -> Option<Len> {
        match x {
            "left" | "top" => Some(Len::Pct(0.0)),
            "center" => Some(Len::Pct(50.0)),
            "right" | "bottom" => Some(Len::Pct(100.0)),
            _ => None,
        }
    };
    let val = |x: &str| kw(x).or_else(|| parse_len(x, cx));
    match t.len() {
        0 => (Len::Pct(0.0), Len::Pct(0.0)),
        1 => {
            let a = t[0];
            if a == "top" || a == "bottom" {
                (Len::Pct(50.0), kw(a).unwrap())
            } else {
                (val(a).unwrap_or(Len::Pct(0.0)), Len::Pct(50.0))
            }
        }
        _ => {
            let (a, b) = (t[0], t[1]);
            if a == "top" || a == "bottom" || b == "left" || b == "right" {
                (val(b).unwrap_or(Len::Pct(50.0)), val(a).unwrap_or(Len::Pct(50.0)))
            } else if t.len() >= 4 {
                // edge offsets: right 10px bottom 5px
                let off = |edge: &str, l: Len| -> Len {
                    match (edge, l) {
                        ("right" | "bottom", Len::Px(p)) => Len::Calc(-p, 100.0),
                        (_, l) => l,
                    }
                };
                (off(t[0], val(t[1]).unwrap_or(Len::Pct(0.0))), off(t[2], val(t[3]).unwrap_or(Len::Pct(0.0))))
            } else {
                (val(a).unwrap_or(Len::Pct(0.0)), val(b).unwrap_or(Len::Pct(0.0)))
            }
        }
    }
}

fn parse_bg_repeat(v: &str) -> Option<(bool, bool)> {
    Some(match v.trim() {
        "no-repeat" => (false, false),
        "repeat-x" => (true, false),
        "repeat-y" => (false, true),
        "repeat" | "round" | "space" | "repeat repeat" => (true, true),
        "no-repeat no-repeat" => (false, false),
        "repeat no-repeat" => (true, false),
        "no-repeat repeat" => (false, true),
        _ => return None,
    })
}

/// "center", "left top", "30% 70%" → fractions (gradient centres).
fn parse_pos_frac(v: &str) -> (f32, f32) {
    let t = tokens(v.trim());
    let f = |x: &str| -> Option<f32> {
        match x {
            "left" | "top" => Some(0.0),
            "center" => Some(0.5),
            "right" | "bottom" => Some(1.0),
            _ => x.strip_suffix('%').and_then(|p| p.parse::<f32>().ok()).map(|p| p / 100.0),
        }
    };
    match t.len() {
        0 => (0.5, 0.5),
        1 => {
            if t[0] == "top" || t[0] == "bottom" {
                (0.5, f(t[0]).unwrap_or(0.5))
            } else {
                (f(t[0]).unwrap_or(0.5), 0.5)
            }
        }
        _ => {
            if t[0] == "top" || t[0] == "bottom" {
                (f(t[1]).unwrap_or(0.5), f(t[0]).unwrap_or(0.5))
            } else {
                (f(t[0]).unwrap_or(0.5), f(t[1]).unwrap_or(0.5))
            }
        }
    }
}

fn parse_list_style(v: &str) -> Option<ListStyle> {
    Some(match v {
        "none" => ListStyle::None,
        "disc" => ListStyle::Disc,
        "circle" => ListStyle::Circle,
        "square" => ListStyle::Square,
        "decimal" => ListStyle::Decimal,
        "decimal-leading-zero" => ListStyle::DecimalZero,
        "lower-alpha" | "lower-latin" => ListStyle::LowerAlpha,
        "upper-alpha" | "upper-latin" => ListStyle::UpperAlpha,
        "lower-roman" => ListStyle::LowerRoman,
        "upper-roman" => ListStyle::UpperRoman,
        _ => return None,
    })
}

fn parse_justify(v: &str) -> Option<Justify> {
    let v = v.trim_start_matches("safe ").trim_start_matches("unsafe ");
    Some(match v {
        "normal" => Justify::Normal,
        "flex-start" | "start" | "left" | "self-start" => Justify::Start,
        "flex-end" | "end" | "right" | "self-end" => Justify::End,
        "center" => Justify::Center,
        "space-between" => Justify::SpaceBetween,
        "space-around" => Justify::SpaceAround,
        "space-evenly" => Justify::SpaceEvenly,
        "stretch" => Justify::Stretch,
        _ => return None,
    })
}

fn parse_align(v: &str) -> Option<Align> {
    let v = v.trim_start_matches("safe ").trim_start_matches("unsafe ");
    Some(match v {
        "auto" => Align::Auto,
        "normal" => Align::Normal,
        "stretch" => Align::Stretch,
        "flex-start" | "start" | "self-start" | "left" => Align::Start,
        "flex-end" | "end" | "self-end" | "right" => Align::End,
        "center" => Align::Center,
        "baseline" | "first baseline" | "last baseline" => Align::Baseline,
        _ => return None,
    })
}

fn parse_display(v: &str) -> Option<Display> {
    Some(match v {
        "none" => Display::None,
        "block" | "block flow" | "run-in" => Display::Block,
        "inline" | "inline flow" => Display::Inline,
        "inline-block" | "inline flow-root" => Display::InlineBlock,
        "flex" | "block flex" | "-webkit-box" | "-webkit-flex" | "-ms-flexbox" => Display::Flex,
        "inline-flex" | "inline flex" | "-webkit-inline-box" | "-webkit-inline-flex" | "-ms-inline-flexbox" => Display::InlineFlex,
        "grid" | "block grid" | "-ms-grid" => Display::Grid,
        "inline-grid" | "inline grid" => Display::InlineGrid,
        "list-item" | "block list-item" => Display::ListItem,
        "table" | "block table" => Display::Table,
        "inline-table" | "inline table" => Display::InlineTable,
        "table-row" => Display::TableRow,
        "table-cell" => Display::TableCell,
        "table-row-group" => Display::TableRowGroup,
        "table-header-group" => Display::TableHeaderGroup,
        "table-footer-group" => Display::TableFooterGroup,
        "table-caption" => Display::TableCaption,
        "table-column" | "table-column-group" => Display::TableColumn,
        "contents" => Display::Contents,
        "flow-root" | "block flow-root" => Display::FlowRoot,
        _ => return None,
    })
}

/// Applies one declaration. `value` already has var() substituted. `parent` is for `inherit`.
pub fn apply(s: &mut Style, name: &str, value: &str, parent: &Style, cx: &LenCtx) {
    let v = value.trim();
    let lv = v.to_ascii_lowercase();
    let lv = lv.as_str();
    if lv == "inherit" {
        inherit_prop(s, name, parent);
        return;
    }
    if lv == "initial" || lv == "unset" || lv == "revert" || lv == "revert-layer" {
        let init = if lv == "unset" { Style::inherit_from(parent) } else { Style::default() };
        inherit_prop(s, name, &init);
        return;
    }
    let len = |x: &str| parse_len(x, cx);
    let color_of = |x: &str| -> Option<Color> {
        if x.eq_ignore_ascii_case("currentcolor") {
            Some(s.color)
        } else {
            parse_color(x)
        }
    };
    match name {
        "display" => {
            if let Some(d) = parse_display(lv) {
                s.display = d;
            }
        }
        "position" => {
            s.position = match lv {
                "relative" => Position::Relative,
                "absolute" => Position::Absolute,
                "fixed" => Position::Fixed,
                "sticky" | "-webkit-sticky" => Position::Sticky,
                _ => Position::Static,
            }
        }
        "top" => set_len(&mut s.inset[0], len(v)),
        "right" => set_len(&mut s.inset[1], len(v)),
        "bottom" => set_len(&mut s.inset[2], len(v)),
        "left" => set_len(&mut s.inset[3], len(v)),
        "inset" => {
            let vals: Vec<Len> = tokens(v).iter().filter_map(|t| len(t)).collect();
            if let Some(f) = four(&vals) {
                s.inset = f;
            }
        }
        "inset-inline" => {
            let vals: Vec<Len> = tokens(v).iter().filter_map(|t| len(t)).collect();
            if let Some(&a) = vals.first() {
                s.inset[3] = a;
                s.inset[1] = *vals.get(1).unwrap_or(&a);
            }
        }
        "inset-block" => {
            let vals: Vec<Len> = tokens(v).iter().filter_map(|t| len(t)).collect();
            if let Some(&a) = vals.first() {
                s.inset[0] = a;
                s.inset[2] = *vals.get(1).unwrap_or(&a);
            }
        }
        "inset-inline-start" => set_len(&mut s.inset[3], len(v)),
        "inset-inline-end" => set_len(&mut s.inset[1], len(v)),
        "inset-block-start" => set_len(&mut s.inset[0], len(v)),
        "inset-block-end" => set_len(&mut s.inset[2], len(v)),
        "float" => {
            s.float = match lv {
                "left" | "inline-start" => Float::Left,
                "right" | "inline-end" => Float::Right,
                _ => Float::None,
            }
        }
        "clear" => {
            s.clear = match lv {
                "left" => Clear::Left,
                "right" => Clear::Right,
                "both" => Clear::Both,
                _ => Clear::None,
            }
        }
        "width" | "inline-size" => set_len(&mut s.width, len(v)),
        "height" | "block-size" => set_len(&mut s.height, len(v)),
        "min-width" | "min-inline-size" => set_len(&mut s.min_width, len(v)),
        "min-height" | "min-block-size" => set_len(&mut s.min_height, len(v)),
        "max-width" | "max-inline-size" => set_len(&mut s.max_width, len(v)),
        "max-height" | "max-block-size" => set_len(&mut s.max_height, len(v)),
        "size" => {}
        "margin" => {
            let vals: Vec<Len> = tokens(v).iter().filter_map(|t| len(t)).collect();
            if let Some(f) = four(&vals) {
                s.margin = f;
            }
        }
        "margin-top" | "margin-block-start" => set_len(&mut s.margin[0], len(v)),
        "margin-right" | "margin-inline-end" => set_len(&mut s.margin[1], len(v)),
        "margin-bottom" | "margin-block-end" => set_len(&mut s.margin[2], len(v)),
        "margin-left" | "margin-inline-start" => set_len(&mut s.margin[3], len(v)),
        "margin-inline" | "margin-block" => {
            let vals: Vec<Len> = tokens(v).iter().filter_map(|t| len(t)).collect();
            if let Some(&a) = vals.first() {
                let b = *vals.get(1).unwrap_or(&a);
                if name == "margin-inline" {
                    s.margin[3] = a;
                    s.margin[1] = b;
                } else {
                    s.margin[0] = a;
                    s.margin[2] = b;
                }
            }
        }
        "padding" => {
            let vals: Vec<Len> = tokens(v).iter().filter_map(|t| len(t)).collect();
            if let Some(f) = four(&vals) {
                s.padding = f;
            }
        }
        "padding-top" | "padding-block-start" => set_len(&mut s.padding[0], len(v)),
        "padding-right" | "padding-inline-end" => set_len(&mut s.padding[1], len(v)),
        "padding-bottom" | "padding-block-end" => set_len(&mut s.padding[2], len(v)),
        "padding-left" | "padding-inline-start" => set_len(&mut s.padding[3], len(v)),
        "padding-inline" | "padding-block" => {
            let vals: Vec<Len> = tokens(v).iter().filter_map(|t| len(t)).collect();
            if let Some(&a) = vals.first() {
                let b = *vals.get(1).unwrap_or(&a);
                if name == "padding-inline" {
                    s.padding[3] = a;
                    s.padding[1] = b;
                } else {
                    s.padding[0] = a;
                    s.padding[2] = b;
                }
            }
        }
        "border" | "border-top" | "border-right" | "border-bottom" | "border-left" | "border-inline" | "border-block"
        | "border-inline-start" | "border-inline-end" | "border-block-start" | "border-block-end" | "outline" => {
            if name == "outline" {
                if lv == "none" || lv == "0" || lv.starts_with("0 ") || lv.contains("none") {
                    s.outline = None;
                    return;
                }
                let mut o = Outline { width: 3.0, color: s.color, style: BorderStyle::Solid, offset: s.outline_offset };
                for t in tokens(v) {
                    let tl = t.to_ascii_lowercase();
                    match tl.as_str() {
                        "solid" => o.style = BorderStyle::Solid,
                        "dashed" => o.style = BorderStyle::Dashed,
                        "dotted" => o.style = BorderStyle::Dotted,
                        "double" => o.style = BorderStyle::Double,
                        "auto" => o.color = Color::rgb(16, 108, 255),
                        "thin" => o.width = 1.0,
                        "medium" => o.width = 3.0,
                        "thick" => o.width = 5.0,
                        "groove" | "ridge" | "inset" | "outset" => o.style = BorderStyle::Other,
                        _ => {
                            if let Some(px) = parse_px(t, cx) {
                                o.width = px;
                            } else if let Some(c) = color_of(t) {
                                o.color = c;
                            }
                        }
                    }
                }
                s.outline = if o.width > 0.0 && o.color.a > 0 { Some(o) } else { None };
                return;
            }
            let sides: &[usize] = match name {
                "border-top" | "border-block-start" => &[0],
                "border-right" | "border-inline-end" => &[1],
                "border-bottom" | "border-block-end" => &[2],
                "border-left" | "border-inline-start" => &[3],
                "border-inline" => &[1, 3],
                "border-block" => &[0, 2],
                _ => &[0, 1, 2, 3],
            };
            let mut w: Option<f32> = None;
            let mut st: Option<BorderStyle> = None;
            let mut c: Option<Color> = None;
            for t in tokens(v) {
                let tl = t.to_ascii_lowercase();
                if let Some(bs) = parse_border_style(&tl) {
                    st = Some(bs);
                } else if let Some(k) = border_width_kw(&tl) {
                    w = Some(k);
                } else if let Some(px) = parse_len(t, cx).and_then(|l| l.resolve(None)) {
                    w = Some(px);
                } else if let Some(col) = color_of(t) {
                    c = Some(col);
                }
            }
            if lv == "none" || lv == "0" {
                st = Some(BorderStyle::None);
            }
            for &i in sides {
                s.border_s[i] = st.unwrap_or(BorderStyle::None);
                s.border_w[i] = w.unwrap_or(3.0);
                s.border_c[i] = c.unwrap_or(s.color);
            }
        }
        "border-width" => {
            let vals: Vec<f32> = tokens(v).iter().filter_map(|t| border_width_kw(t).or_else(|| parse_px(t, cx))).collect();
            if let Some(f) = four(&vals) {
                s.border_w = f;
            }
        }
        "border-top-width" | "border-right-width" | "border-bottom-width" | "border-left-width" | "border-block-start-width"
        | "border-inline-start-width" | "border-block-end-width" | "border-inline-end-width" => {
            if let Some(px) = border_width_kw(lv).or_else(|| parse_px(v, cx)) {
                s.border_w[side_index(name)] = px;
            }
        }
        "border-style" => {
            let vals: Vec<BorderStyle> = tokens(lv).iter().filter_map(|t| parse_border_style(t)).collect();
            if let Some(f) = four(&vals) {
                s.border_s = f;
            }
        }
        "border-top-style" | "border-right-style" | "border-bottom-style" | "border-left-style" => {
            if let Some(bs) = parse_border_style(lv) {
                s.border_s[side_index(name)] = bs;
            }
        }
        "border-color" => {
            let vals: Vec<Color> = tokens(v).iter().filter_map(|t| color_of(t)).collect();
            if let Some(f) = four(&vals) {
                s.border_c = f;
            }
        }
        "border-top-color" | "border-right-color" | "border-bottom-color" | "border-left-color" | "border-inline-start-color"
        | "border-inline-end-color" | "border-block-start-color" | "border-block-end-color" => {
            if let Some(c) = color_of(v) {
                s.border_c[side_index(name)] = c;
            }
        }
        "border-radius" => {
            let main = v.split('/').next().unwrap_or(v);
            let vals: Vec<Len> = tokens(main).iter().filter_map(|t| len(t)).collect();
            if let Some(f) = four(&vals) {
                s.radius = f;
            }
        }
        "border-top-left-radius" | "border-start-start-radius" => set_len(&mut s.radius[0], len(tokens(v).first().copied().unwrap_or(v))),
        "border-top-right-radius" | "border-start-end-radius" => set_len(&mut s.radius[1], len(tokens(v).first().copied().unwrap_or(v))),
        "border-bottom-right-radius" | "border-end-end-radius" => set_len(&mut s.radius[2], len(tokens(v).first().copied().unwrap_or(v))),
        "border-bottom-left-radius" | "border-end-start-radius" => set_len(&mut s.radius[3], len(tokens(v).first().copied().unwrap_or(v))),
        "border-collapse" => s.border_collapse = lv == "collapse",
        "border-spacing" => {
            if let Some(px) = tokens(v).first().and_then(|t| parse_px(t, cx)) {
                s.border_spacing = px;
            }
        }
        "background-color" => {
            if let Some(c) = color_of(v) {
                s.bg = c;
            }
        }
        "background" | "background-image" => {
            if name == "background" {
                s.bg = Color::rgba(0, 0, 0, 0);
                s.bg_image = None;
            }
            let layers = split_top(v, b',');
            for (li, layer) in layers.iter().enumerate() {
                let layer = layer.trim();
                let low = layer.to_ascii_lowercase();
                if low.contains("gradient(") {
                    if s.bg_image.is_none() {
                        // the gradient function token
                        for t in tokens(layer) {
                            if t.to_ascii_lowercase().contains("gradient(") {
                                s.bg_image = parse_gradient(t, s.color);
                                break;
                            }
                        }
                    }
                } else if low.contains("url(") {
                    if s.bg_image.is_none() {
                        if let Some(u) = css::extract_url(&layer[low.find("url(").unwrap()..]) {
                            if !u.starts_with("data:") {
                                s.bg_image = Some(BgImage::Url(u));
                            }
                        }
                    }
                } else if low == "none" && name == "background-image" {
                    s.bg_image = None;
                }
                if name == "background" && li == layers.len() - 1 {
                    for t in tokens(layer) {
                        if t.to_ascii_lowercase().contains('(') && !t.to_ascii_lowercase().starts_with("rgb") && !t.to_ascii_lowercase().starts_with("hsl") {
                            continue;
                        }
                        if let Some(c) = color_of(t) {
                            s.bg = c;
                        }
                    }
                    if low.contains("cover") {
                        s.bg_size = BgSize::Cover;
                    } else if low.contains("contain") {
                        s.bg_size = BgSize::Contain;
                    }
                    s.bg_repeat = (true, true);
                    s.bg_pos = (Len::Pct(0.0), Len::Pct(0.0));
                    let mut pos_toks: Vec<&str> = Vec::new();
                    let mut after_slash = false;
                    let mut size_toks: Vec<&str> = Vec::new();
                    for t in tokens(layer) {
                        let tl = t.to_ascii_lowercase();
                        if let Some(r) = parse_bg_repeat(&tl) {
                            s.bg_repeat = r;
                            continue;
                        }
                        if tl == "/" {
                            after_slash = true;
                            continue;
                        }
                        let is_pos = matches!(tl.as_str(), "left" | "right" | "top" | "bottom" | "center")
                            || (tl.as_bytes().first().map(|c| c.is_ascii_digit() || *c == b'-' || *c == b'.').unwrap_or(false) && parse_len(&tl, cx).is_some());
                        if after_slash && (is_pos || tl == "auto") {
                            size_toks.push(t);
                        } else if is_pos {
                            pos_toks.push(t);
                        }
                    }
                    if !pos_toks.is_empty() {
                        s.bg_pos = parse_bg_pos(&pos_toks.join(" "), cx);
                    }
                    if let Some(a) = size_toks.first().and_then(|x| parse_len(x, cx)) {
                        let b = size_toks.get(1).and_then(|x| parse_len(x, cx)).unwrap_or(Len::Auto);
                        s.bg_size = BgSize::Len(a, b);
                    }
                }
            }
        }
        "background-size" => {
            s.bg_size = if lv.starts_with("cover") {
                BgSize::Cover
            } else if lv.starts_with("contain") {
                BgSize::Contain
            } else {
                let first = split_top(lv, b',').first().copied().unwrap_or("").trim();
                let t = tokens(first);
                let a = t.first().and_then(|x| if *x == "auto" { Some(Len::Auto) } else { parse_len(x, cx) });
                let b = t.get(1).and_then(|x| if *x == "auto" { Some(Len::Auto) } else { parse_len(x, cx) }).unwrap_or(Len::Auto);
                match a {
                    Some(Len::Auto) | None if b == Len::Auto => BgSize::Auto,
                    Some(a) => BgSize::Len(a, b),
                    None => BgSize::Auto,
                }
            }
        }
        "color" => {
            if let Some(c) = if lv == "currentcolor" { Some(parent.color) } else { parse_color(v) } {
                s.color = c;
            }
        }
        "opacity" => {
            if let Some(n) = parse_number(v) {
                s.opacity = n.clamp(0.0, 1.0);
            }
        }
        "font-size" => {
            if let Some(px) = font_size_keyword(lv, parent.font_size) {
                s.font_size = px;
            } else {
                let fcx = LenCtx { em: parent.font_size, ..*cx };
                if let Some(l) = parse_len(v, &fcx) {
                    if let Some(px) = l.resolve(Some(parent.font_size)) {
                        if px >= 0.0 {
                            s.font_size = px;
                        }
                    }
                }
            }
        }
        "font-weight" => {
            if let Some(w) = parse_weight(lv, parent.font_weight) {
                s.font_weight = w;
            }
        }
        "font-style" => s.italic = lv.starts_with("italic") || lv.starts_with("oblique"),
        "font-family" => s.font_family = parse_font_family(v),
        "font" => apply_font_shorthand(s, v, parent, cx),
        "line-height" => {
            if lv == "normal" {
                s.line_height = LineHeight::Normal;
            } else if let Ok(n) = lv.parse::<f32>() {
                s.line_height = LineHeight::Num(n);
            } else if let Some(l) = parse_len(v, cx) {
                if let Some(px) = l.resolve(Some(s.font_size)) {
                    s.line_height = LineHeight::Px(px);
                }
            }
        }
        "text-align" => {
            s.text_align_set = true;
            s.center_blocks = matches!(lv, "-webkit-center" | "-moz-center");
            s.text_align = match lv {
                "center" | "-webkit-center" | "-moz-center" | "-internal-center" => TextAlign::Center,
                "right" | "end" | "-webkit-right" => TextAlign::Right,
                "justify" => TextAlign::Justify,
                _ => TextAlign::Left,
            }
        }
        "text-decoration" | "text-decoration-line" | "-webkit-text-decoration" => {
            let mut d = 0u8;
            for t in tokens(lv) {
                match t {
                    "underline" => d |= 1,
                    "line-through" => d |= 2,
                    "overline" => d |= 4,
                    _ => {
                        if name != "text-decoration-line" {
                            if let Some(c) = color_of(t) {
                                s.decoration_color = Some(c);
                            }
                        }
                    }
                }
            }
            s.decoration = d;
        }
        "text-decoration-color" => s.decoration_color = color_of(v),
        "text-transform" => {
            s.text_transform = match lv {
                "uppercase" => TextTransform::Upper,
                "lowercase" => TextTransform::Lower,
                "capitalize" => TextTransform::Capitalize,
                _ => TextTransform::None,
            }
        }
        "white-space" | "white-space-collapse" | "text-wrap-mode" | "text-wrap" => {
            match lv {
                "nowrap" => s.white_space = WhiteSpace::NoWrap,
                "pre" => s.white_space = WhiteSpace::Pre,
                "pre-wrap" | "break-spaces" | "preserve" => s.white_space = WhiteSpace::PreWrap,
                "pre-line" | "preserve-breaks" => s.white_space = WhiteSpace::PreLine,
                "normal" | "wrap" | "collapse" => s.white_space = WhiteSpace::Normal,
                "balance" | "pretty" | "stable" => {}
                _ => {}
            }
        }
        "letter-spacing" => s.letter_spacing = if lv == "normal" { 0.0 } else { parse_px(v, cx).unwrap_or(0.0) },
        "word-spacing" => s.word_spacing = if lv == "normal" { 0.0 } else { parse_px(v, cx).unwrap_or(0.0) },
        "text-indent" => set_len(&mut s.text_indent, len(tokens(v).first().copied().unwrap_or(v))),
        "text-overflow" => s.ellipsis = lv.contains("ellipsis"),
        "visibility" => s.visible = lv == "visible",
        "overflow" => {
            let t = tokens(lv);
            let a = parse_overflow(t.first().copied().unwrap_or("visible"));
            let b = t.get(1).map(|x| parse_overflow(x)).unwrap_or(a);
            s.overflow_x = a;
            s.overflow_y = b;
        }
        "overflow-x" | "overflow-inline" => s.overflow_x = parse_overflow(lv),
        "overflow-y" | "overflow-block" => s.overflow_y = parse_overflow(lv),
        "box-sizing" | "-webkit-box-sizing" | "-moz-box-sizing" => s.border_box = lv == "border-box",
        "flex-direction" | "-webkit-flex-direction" => {
            s.flex_dir = match lv {
                "row-reverse" => FlexDir::RowReverse,
                "column" => FlexDir::Column,
                "column-reverse" => FlexDir::ColumnReverse,
                _ => FlexDir::Row,
            }
        }
        "-webkit-box-orient" => {
            if lv == "vertical" {
                s.flex_dir = FlexDir::Column;
            }
        }
        "flex-wrap" | "-webkit-flex-wrap" => s.flex_wrap = lv.starts_with("wrap"),
        "flex-flow" => {
            for t in tokens(lv) {
                match t {
                    "row" => s.flex_dir = FlexDir::Row,
                    "row-reverse" => s.flex_dir = FlexDir::RowReverse,
                    "column" => s.flex_dir = FlexDir::Column,
                    "column-reverse" => s.flex_dir = FlexDir::ColumnReverse,
                    "wrap" | "wrap-reverse" => s.flex_wrap = true,
                    "nowrap" => s.flex_wrap = false,
                    _ => {}
                }
            }
        }
        "justify-content" | "-webkit-justify-content" | "-webkit-box-pack" => {
            let k = if lv == "justify" { "space-between" } else { lv };
            if let Some(j) = parse_justify(k) {
                s.justify = j;
            }
        }
        "align-items" | "-webkit-align-items" | "-webkit-box-align" => {
            if let Some(a) = parse_align(lv) {
                s.align_items = a;
            }
        }
        "align-self" | "-webkit-align-self" => {
            if let Some(a) = parse_align(lv) {
                s.align_self = a;
            }
        }
        "align-content" => {
            if let Some(j) = parse_justify(lv) {
                s.align_content = j;
            }
        }
        "justify-items" => {
            if let Some(a) = parse_align(lv.trim_start_matches("legacy ")) {
                s.justify_items = a;
            }
        }
        "justify-self" => {
            if let Some(a) = parse_align(lv) {
                s.justify_self = a;
            }
        }
        "place-items" => {
            let t = tokens(lv);
            if let Some(a) = t.first().and_then(|x| parse_align(x)) {
                s.align_items = a;
                s.justify_items = t.get(1).and_then(|x| parse_align(x)).unwrap_or(a);
            }
        }
        "place-content" => {
            let t = tokens(lv);
            if let Some(a) = t.first().and_then(|x| parse_justify(x)) {
                s.align_content = a;
                s.justify = t.get(1).and_then(|x| parse_justify(x)).unwrap_or(a);
            }
        }
        "place-self" => {
            let t = tokens(lv);
            if let Some(a) = t.first().and_then(|x| parse_align(x)) {
                s.align_self = a;
                s.justify_self = t.get(1).and_then(|x| parse_align(x)).unwrap_or(a);
            }
        }
        "flex-grow" | "-webkit-flex-grow" | "-webkit-box-flex" => {
            if let Ok(n) = lv.parse::<f32>() {
                s.grow = n.max(0.0);
            }
        }
        "flex-shrink" | "-webkit-flex-shrink" => {
            if let Ok(n) = lv.parse::<f32>() {
                s.shrink = n.max(0.0);
            }
        }
        "flex-basis" | "-webkit-flex-basis" => {
            if lv == "content" {
                s.basis = Len::Auto;
            } else {
                set_len(&mut s.basis, len(v));
            }
        }
        "flex" | "-webkit-flex" | "-ms-flex" => apply_flex(s, lv, cx),
        "order" | "-webkit-order" => {
            if let Ok(n) = lv.parse::<i32>() {
                s.order = n;
            }
        }
        "gap" | "grid-gap" => {
            let t = tokens(v);
            if let Some(a) = t.first().and_then(|x| len(x)) {
                s.row_gap = a;
                s.col_gap = t.get(1).and_then(|x| len(x)).unwrap_or(a);
            }
        }
        "row-gap" | "grid-row-gap" => set_len(&mut s.row_gap, len(v)),
        "column-gap" | "grid-column-gap" => {
            if lv != "normal" {
                set_len(&mut s.col_gap, len(v))
            }
        }
        "grid-template-columns" => s.grid_cols = parse_grid_template(v, cx),
        "grid-template-rows" => s.grid_rows = parse_grid_template(v, cx),
        "grid-auto-rows" => s.grid_auto_rows = tokens(v).first().and_then(|t| parse_track(t, cx)),
        "grid-auto-flow" => s.grid_flow_column = lv.starts_with("column"),
        "grid-template-areas" => {
            let mut rows = Vec::new();
            let b = v.as_bytes();
            let mut i = 0;
            while i < b.len() {
                if b[i] == b'"' || b[i] == b'\'' {
                    let q = b[i];
                    let st = i + 1;
                    i += 1;
                    while i < b.len() && b[i] != q {
                        i += 1;
                    }
                    let row: Vec<String> = v[st..i.min(b.len())].split_whitespace().map(String::from).collect();
                    if !row.is_empty() {
                        rows.push(row);
                    }
                }
                i += 1;
            }
            s.grid_areas = if rows.is_empty() { None } else { Some(Rc::new(rows)) };
        }
        "grid-template" => {
            // "rows / columns" or areas form: only the columns part is used.
            if let Some(p) = v.rfind('/') {
                s.grid_cols = parse_grid_template(&v[p + 1..], cx);
            }
        }
        "grid" => {
            if let Some(p) = v.rfind('/') {
                if !v[p + 1..].contains("auto-flow") {
                    s.grid_cols = parse_grid_template(&v[p + 1..], cx);
                }
            }
        }
        "grid-column" => s.grid_col = parse_grid_pair(lv),
        "grid-row" => s.grid_row = parse_grid_pair(lv),
        "grid-column-start" => s.grid_col.0 = parse_grid_line(lv),
        "grid-column-end" => s.grid_col.1 = parse_grid_line(lv),
        "grid-row-start" => s.grid_row.0 = parse_grid_line(lv),
        "grid-row-end" => s.grid_row.1 = parse_grid_line(lv),
        "grid-area" => {
            let parts: Vec<&str> = lv.split('/').map(|x| x.trim()).collect();
            if parts.len() == 1 && parts[0].chars().next().map(|c| c.is_alphabetic()).unwrap_or(false) && !parts[0].starts_with("span") && parts[0] != "auto" {
                s.grid_area = Some(String::from(v.trim()));
            } else {
                s.grid_row.0 = parse_grid_line(parts[0]);
                if let Some(x) = parts.get(1) {
                    s.grid_col.0 = parse_grid_line(x);
                }
                if let Some(x) = parts.get(2) {
                    s.grid_row.1 = parse_grid_line(x);
                }
                if let Some(x) = parts.get(3) {
                    s.grid_col.1 = parse_grid_line(x);
                }
            }
        }
        "list-style-type" => {
            if let Some(l) = parse_list_style(lv) {
                s.list_style = l;
            }
        }
        "list-style" => {
            for t in tokens(lv) {
                if let Some(l) = parse_list_style(t) {
                    s.list_style = l;
                } else if t == "inside" {
                    s.list_inside = true;
                } else if t == "outside" {
                    s.list_inside = false;
                }
            }
        }
        "list-style-position" => s.list_inside = lv == "inside",
        "z-index" => s.z_index = lv.parse::<i32>().ok(),
        "box-shadow" | "-webkit-box-shadow" => {
            s.shadow = if lv == "none" { None } else { parse_shadow(v, cx, s.color) };
        }
        "object-fit" => {
            s.object_fit = match lv {
                "contain" => ObjectFit::Contain,
                "cover" => ObjectFit::Cover,
                "none" => ObjectFit::None,
                "scale-down" => ObjectFit::ScaleDown,
                _ => ObjectFit::Fill,
            }
        }
        "vertical-align" => {
            s.valign = match lv {
                "middle" => VAlign::Middle,
                "top" => VAlign::Top,
                "bottom" => VAlign::Bottom,
                "text-top" => VAlign::TextTop,
                "text-bottom" => VAlign::TextBottom,
                "sub" => VAlign::Sub,
                "super" => VAlign::Super,
                _ => VAlign::Baseline,
            }
        }
        "content" => {
            s.content = parse_content(v);
        }
        "aspect-ratio" => {
            let t = lv.trim_start_matches("auto").trim();
            let parts: Vec<&str> = t.split('/').map(|x| x.trim()).collect();
            let a = parts.first().and_then(|x| x.parse::<f32>().ok());
            let b = parts.get(1).and_then(|x| x.parse::<f32>().ok()).unwrap_or(1.0);
            s.aspect_ratio = a.filter(|_| b > 0.0).map(|a| a / b);
        }
        "transform" | "-webkit-transform" | "-ms-transform" | "translate" => {
            s.translate = (Len::Px(0.0), Len::Px(0.0));
            if name != "translate" {
                let m = if lv == "none" { super::fx::IDENT } else { parse_transform_matrix(v, cx) };
                if !super::fx::is_ident(&m) || s.fx.is_some() {
                    let fxm = Rc::make_mut(s.fx.get_or_insert_with(|| Rc::new(super::fx::Fx::default())));
                    fxm.transform = m;
                    if fxm.is_noop() && fxm.origin == (super::fx::Org::Pct(0.5), super::fx::Org::Pct(0.5)) {
                        s.fx = None;
                    }
                }
            }
            if name == "translate" {
                let t = tokens(v);
                s.translate.0 = t.first().and_then(|x| len(x)).unwrap_or(Len::Px(0.0));
                s.translate.1 = t.get(1).and_then(|x| len(x)).unwrap_or(Len::Px(0.0));
                return;
            }
            for t in tokens(v) {
                let tl = t.to_ascii_lowercase();
                let Some(open) = tl.find('(') else { continue };
                let fname = &tl[..open];
                let inner = &t[open + 1..t.len().saturating_sub(1)];
                let args: Vec<&str> = split_top(inner, b',');
                match fname {
                    "translate" | "translate3d" => {
                        let a = args.first().and_then(|x| len(x.trim())).unwrap_or(Len::Px(0.0));
                        let b = args.get(1).and_then(|x| len(x.trim())).unwrap_or(Len::Px(0.0));
                        s.translate = (a, b);
                    }
                    "translatex" => s.translate.0 = args.first().and_then(|x| len(x.trim())).unwrap_or(Len::Px(0.0)),
                    "translatey" => s.translate.1 = args.first().and_then(|x| len(x.trim())).unwrap_or(Len::Px(0.0)),
                    "matrix" if args.len() == 6 => {
                        let e = args[4].trim().parse::<f32>().unwrap_or(0.0);
                        let f = args[5].trim().parse::<f32>().unwrap_or(0.0);
                        s.translate = (Len::Px(e), Len::Px(f));
                    }
                    "scale" | "scalex" | "scaley" => {
                        if args.first().and_then(|x| x.trim().parse::<f32>().ok()) == Some(0.0) {
                            s.clipped_away = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        "filter" | "-webkit-filter" | "backdrop-filter" | "-webkit-backdrop-filter" => {
            let list = if lv == "none" { Vec::new() } else { parse_filters(v, cx, s.color) };
            let back = name.ends_with("backdrop-filter");
            let fxm = Rc::make_mut(s.fx.get_or_insert_with(|| Rc::new(super::fx::Fx::default())));
            if back {
                fxm.backdrop = list;
            } else {
                fxm.filter = list;
            }
            if fxm.is_noop() {
                s.fx = None;
            }
        }
        "rotate" => {
            let a = if lv == "none" { 0.0 } else { tokens(lv).iter().rev().find_map(|t| parse_angle(t)).unwrap_or(0.0) };
            let fxm = Rc::make_mut(s.fx.get_or_insert_with(|| Rc::new(super::fx::Fx::default())));
            fxm.rotate = super::fx::deg(a);
            if fxm.is_noop() {
                s.fx = None;
            }
        }
        "scale" => {
            let t = tokens(lv);
            let num = |x: &str| -> Option<f32> {
                if let Some(p) = x.strip_suffix('%') {
                    p.parse::<f32>().ok().map(|v| v / 100.0)
                } else {
                    x.parse::<f32>().ok()
                }
            };
            let sx = if lv == "none" { 1.0 } else { t.first().and_then(|x| num(x)).unwrap_or(1.0) };
            let sy = if lv == "none" { 1.0 } else { t.get(1).and_then(|x| num(x)).unwrap_or(sx) };
            if sx == 0.0 || sy == 0.0 {
                s.clipped_away = true;
            }
            let fxm = Rc::make_mut(s.fx.get_or_insert_with(|| Rc::new(super::fx::Fx::default())));
            fxm.scale = (sx, sy);
            if fxm.is_noop() {
                s.fx = None;
            }
        }
        "transform-origin" | "-webkit-transform-origin" => {
            let t = tokens(lv);
            let comp = |x: &str, horiz: bool| -> Option<super::fx::Org> {
                use super::fx::Org;
                Some(match x {
                    "left" => Org::Pct(0.0),
                    "right" => Org::Pct(1.0),
                    "top" => Org::Pct(0.0),
                    "bottom" => Org::Pct(1.0),
                    "center" => Org::Pct(0.5),
                    _ => {
                        let _ = horiz;
                        match parse_len(x, cx)? {
                            Len::Pct(p) => Org::Pct(p / 100.0),
                            Len::Px(v) => Org::Px(v),
                            _ => return None,
                        }
                    }
                })
            };
            let mut ox = super::fx::Org::Pct(0.5);
            let mut oy = super::fx::Org::Pct(0.5);
            if let Some(a) = t.first() {
                if matches!(*a, "top" | "bottom") {
                    oy = comp(a, false).unwrap_or(oy);
                    if let Some(b) = t.get(1) {
                        ox = comp(b, true).unwrap_or(ox);
                    }
                } else {
                    ox = comp(a, true).unwrap_or(ox);
                    if let Some(b) = t.get(1) {
                        oy = comp(b, false).unwrap_or(oy);
                    }
                }
            }
            if let Some(f) = s.fx.as_mut() {
                Rc::make_mut(f).origin = (ox, oy);
            } else {
                let mut f = super::fx::Fx::default();
                f.origin = (ox, oy);
                s.fx = Some(Rc::new(f));
            }
        }
        "mix-blend-mode" => {
            let b = super::fx::Blend::parse(lv);
            let fxm = Rc::make_mut(s.fx.get_or_insert_with(|| Rc::new(super::fx::Fx::default())));
            fxm.blend = b;
            if fxm.is_noop() {
                s.fx = None;
            }
        }
        "text-shadow" => {
            s.text_shadow = if lv == "none" { None } else { parse_shadow(v, cx, s.color) };
        }
        "outline-color" => {
            if let Some(c) = color_of(v) {
                if let Some(o) = s.outline.as_mut() {
                    o.color = c;
                }
            }
        }
        "outline-width" => {
            if let Some(px) = parse_px(lv, cx) {
                if let Some(o) = s.outline.as_mut() {
                    o.width = px;
                }
            }
        }
        "outline-style" => {
            if lv == "none" {
                s.outline = None;
            } else if s.outline.is_none() {
                s.outline = Some(Outline { width: 3.0, color: s.color, style: BorderStyle::Solid, offset: s.outline_offset });
            }
            if let Some(o) = s.outline.as_mut() {
                o.style = match lv {
                    "dashed" => BorderStyle::Dashed,
                    "dotted" => BorderStyle::Dotted,
                    "double" => BorderStyle::Double,
                    _ => BorderStyle::Solid,
                };
            }
        }
        "outline-offset" => {
            if let Some(px) = parse_px(lv, cx) {
                s.outline_offset = px;
                if let Some(o) = s.outline.as_mut() {
                    o.offset = px;
                }
            }
        }
        "accent-color" => {
            s.accent = if lv == "auto" { None } else { color_of(v) };
        }
        "text-decoration-style" => {
            s.deco_style = match lv {
                "wavy" => 1,
                "dashed" => 2,
                "dotted" => 3,
                "double" => 4,
                _ => 0,
            };
        }
        "background-position" | "background-position-x" | "background-position-y" => {
            let first = split_top(v, b',').first().copied().unwrap_or("").trim();
            let p = parse_bg_pos(first, cx);
            match name {
                "background-position-x" => s.bg_pos.0 = p.0,
                "background-position-y" => s.bg_pos.1 = parse_bg_pos(&alloc::format!("center {}", first), cx).1,
                _ => s.bg_pos = p,
            }
        }
        "background-repeat" => {
            s.bg_repeat = parse_bg_repeat(lv).unwrap_or((true, true));
        }
        "clip" => {
            if lv.starts_with("rect(") {
                let nums: Vec<f32> = lv[5..].trim_end_matches(')').split(|c| c == ',' || c == ' ').filter_map(|x| parse_px(x, cx)).collect();
                if nums.len() == 4 && nums.iter().all(|&x| x <= 1.0) {
                    s.clipped_away = true;
                }
            }
        }
        "clip-path" => {
            if lv.starts_with("inset(50%") || lv.starts_with("inset(100%") || lv == "circle(0)" || lv.starts_with("polygon(0 0, 0 0") {
                s.clipped_away = true;
            }
        }
        "columns" | "column-count" => {
            if let Some(n) = tokens(lv).iter().find_map(|t| t.parse::<u16>().ok()) {
                s.columns = n;
            }
        }
        "cursor" => s.pointer = lv == "pointer",
        "-webkit-line-clamp" | "line-clamp" => {}
        _ => {}
    }
}

fn set_len(slot: &mut Len, v: Option<Len>) {
    if let Some(l) = v {
        *slot = l;
    }
}

fn side_index(name: &str) -> usize {
    if name.contains("top") || name.contains("block-start") {
        0
    } else if name.contains("right") || name.contains("inline-end") {
        1
    } else if name.contains("bottom") || name.contains("block-end") {
        2
    } else {
        3
    }
}

fn parse_overflow(v: &str) -> Overflow {
    match v {
        "hidden" => Overflow::Hidden,
        "scroll" => Overflow::Scroll,
        "auto" | "overlay" => Overflow::Auto,
        "clip" => Overflow::Clip,
        _ => Overflow::Visible,
    }
}

fn parse_content(v: &str) -> Option<String> {
    let t = v.trim();
    if t == "none" || t == "normal" {
        return None;
    }
    let mut out = String::new();
    let b = t.as_bytes();
    let mut i = 0;
    let mut any = false;
    while i < b.len() {
        if b[i] == b'"' || b[i] == b'\'' {
            let q = b[i];
            i += 1;
            let st = i;
            while i < b.len() && b[i] != q {
                if b[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            out.push_str(&unescape_css_string(&t[st..i.min(b.len())]));
            any = true;
        } else if t[i..].starts_with("attr(") {
            // resolved per element when the pseudo element is computed
            let end = t[i..].find(')').map(|e| i + e).unwrap_or(b.len());
            let name = t[i + 5..end].trim().split(|c: char| c.is_whitespace() || c == ',').next().unwrap_or("");
            out.push('\u{1}');
            out.push_str(name);
            out.push('\u{2}');
            any = true;
            i = end;
        }
        i += 1;
    }
    if any {
        Some(out)
    } else {
        None
    }
}

fn unescape_css_string(s: &str) -> String {
    let cs: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < cs.len() {
        if cs[i] == '\\' && i + 1 < cs.len() {
            i += 1;
            let mut hex = String::new();
            while i < cs.len() && hex.len() < 6 && cs[i].is_ascii_hexdigit() {
                hex.push(cs[i]);
                i += 1;
            }
            if !hex.is_empty() {
                if let Some(c) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(c);
                }
                if i < cs.len() && cs[i] == ' ' {
                    i += 1;
                }
                continue;
            }
            out.push(cs[i]);
            i += 1;
            continue;
        }
        out.push(cs[i]);
        i += 1;
    }
    out
}

fn apply_flex(s: &mut Style, lv: &str, cx: &LenCtx) {
    match lv {
        "none" => {
            s.grow = 0.0;
            s.shrink = 0.0;
            s.basis = Len::Auto;
            return;
        }
        "auto" => {
            s.grow = 1.0;
            s.shrink = 1.0;
            s.basis = Len::Auto;
            return;
        }
        "initial" => {
            s.grow = 0.0;
            s.shrink = 1.0;
            s.basis = Len::Auto;
            return;
        }
        _ => {}
    }
    let t = tokens(lv);
    let mut nums: Vec<f32> = Vec::new();
    let mut basis: Option<Len> = None;
    for x in &t {
        if let Ok(n) = x.parse::<f32>() {
            if nums.len() < 2 {
                nums.push(n);
                continue;
            }
        }
        if let Some(l) = parse_len(x, cx) {
            basis = Some(l);
        }
    }
    if let Some(&g) = nums.first() {
        s.grow = g;
        s.shrink = nums.get(1).copied().unwrap_or(1.0);
        s.basis = basis.unwrap_or(Len::Pct(0.0));
        if let Len::Pct(p) = s.basis {
            if p == 0.0 {
                s.basis = Len::Px(0.0);
            }
        }
    } else if let Some(b) = basis {
        s.grow = 1.0;
        s.shrink = 1.0;
        s.basis = b;
    }
}

fn apply_font_shorthand(s: &mut Style, v: &str, parent: &Style, cx: &LenCtx) {
    let lv = v.to_ascii_lowercase();
    match lv.trim() {
        "caption" | "icon" | "menu" | "message-box" | "small-caption" | "status-bar" | "-webkit-control" => {
            s.font_family = FAMILY_SYSTEM;
            s.font_size = 13.333;
            return;
        }
        _ => {}
    }
    let toks = tokens(v);
    // Find the size token (first token that parses as a length or keyword size).
    let mut size_idx = None;
    for (i, t) in toks.iter().enumerate() {
        let base = t.split('/').next().unwrap_or(t);
        let bl = base.to_ascii_lowercase();
        if font_size_keyword(&bl, parent.font_size).is_some() || (parse_len(base, cx).is_some() && bl.parse::<f32>().is_err() && bl != "normal" && bl != "auto") {
            size_idx = Some(i);
            break;
        }
    }
    let Some(si) = size_idx else { return };
    s.italic = false;
    s.font_weight = 400;
    s.line_height = LineHeight::Normal;
    for t in &toks[..si] {
        let tl = t.to_ascii_lowercase();
        if tl == "italic" || tl == "oblique" {
            s.italic = true;
        } else if let Some(w) = parse_weight(&tl, parent.font_weight) {
            if tl != "normal" {
                s.font_weight = w;
            }
        }
    }
    let size_tok = toks[si];
    let mut parts = size_tok.splitn(2, '/');
    let sz = parts.next().unwrap_or("");
    apply(s, "font-size", sz, parent, cx);
    let mut lh_tok: Option<&str> = parts.next().filter(|x| !x.is_empty());
    let mut fam_start = si + 1;
    if lh_tok.is_none() {
        if let Some(t) = toks.get(si + 1) {
            if *t == "/" {
                lh_tok = toks.get(si + 2).copied();
                fam_start = si + 3;
            } else if let Some(x) = t.strip_prefix('/') {
                lh_tok = Some(x);
                fam_start = si + 2;
            }
        }
    }
    if let Some(lh) = lh_tok {
        let lcx = LenCtx { em: s.font_size, ..*cx };
        apply(s, "line-height", lh, parent, &lcx);
    }
    if fam_start < toks.len() {
        s.font_family = parse_font_family(&toks[fam_start..].join(" "));
    }
}

fn inherit_prop(s: &mut Style, name: &str, p: &Style) {
    match name {
        "color" => s.color = p.color,
        "font-size" => s.font_size = p.font_size,
        "font-weight" => s.font_weight = p.font_weight,
        "font-style" => s.italic = p.italic,
        "font-family" => s.font_family = p.font_family,
        "font" => {
            s.font_size = p.font_size;
            s.font_weight = p.font_weight;
            s.italic = p.italic;
            s.font_family = p.font_family;
            s.line_height = p.line_height;
        }
        "line-height" => s.line_height = p.line_height,
        "text-align" => s.text_align = p.text_align,
        "background-color" => s.bg = p.bg,
        "background" | "background-image" => {
            s.bg = p.bg;
            s.bg_image = p.bg_image.clone();
        }
        "display" => s.display = p.display,
        "width" => s.width = p.width,
        "height" => s.height = p.height,
        "max-width" => s.max_width = p.max_width,
        "min-height" => s.min_height = p.min_height,
        "margin" => s.margin = p.margin,
        "padding" => s.padding = p.padding,
        "border-radius" => s.radius = p.radius,
        "border-color" => s.border_c = p.border_c,
        "border" => {
            s.border_c = p.border_c;
            s.border_w = p.border_w;
            s.border_s = p.border_s;
        }
        "visibility" => s.visible = p.visible,
        "white-space" => s.white_space = p.white_space,
        "text-decoration" => s.decoration = p.decoration,
        "text-transform" => s.text_transform = p.text_transform,
        "letter-spacing" => s.letter_spacing = p.letter_spacing,
        "position" => s.position = p.position,
        "flex-direction" => s.flex_dir = p.flex_dir,
        "opacity" => s.opacity = p.opacity,
        "overflow" => {
            s.overflow_x = p.overflow_x;
            s.overflow_y = p.overflow_y;
        }
        "box-sizing" => s.border_box = p.border_box,
        "list-style" | "list-style-type" => s.list_style = p.list_style,
        "fill" | "stroke" => {}
        _ => {}
    }
}

// ───────────────────────────── cascade ─────────────────────────────

pub const TIER_UA: u8 = 0;
pub const TIER_AUTHOR: u8 = 2;

#[derive(Clone, Copy)]
struct RuleRef {
    sheet: u16,
    rule: u32,
    sel: u16,
    tier: u8,
    order: u32,
}

pub struct RuleIndex {
    by_id: BTreeMap<String, Vec<RuleRef>>,
    by_class: BTreeMap<String, Vec<RuleRef>>,
    by_tag: BTreeMap<String, Vec<RuleRef>>,
    universal: Vec<RuleRef>,
    pseudo: Vec<RuleRef>,
}

impl RuleIndex {
    pub fn build(sheets: &[(Stylesheet, u8)]) -> RuleIndex {
        let mut idx = RuleIndex {
            by_id: BTreeMap::new(),
            by_class: BTreeMap::new(),
            by_tag: BTreeMap::new(),
            universal: Vec::new(),
            pseudo: Vec::new(),
        };
        let mut order = 0u32;
        for (si, (sheet, tier)) in sheets.iter().enumerate() {
            for (ri, rule) in sheet.rules.iter().enumerate() {
                order += 1;
                for (ki, sel) in rule.selectors.iter().enumerate() {
                    let r = RuleRef { sheet: si as u16, rule: ri as u32, sel: ki as u16, tier: *tier, order };
                    if let Some(pe) = sel.pseudo_elem {
                        if matches!(pe, PseudoElem::Before | PseudoElem::After | PseudoElem::Marker) {
                            idx.pseudo.push(r);
                        }
                        continue;
                    }
                    let subj = sel.subject();
                    if let Some(id) = &subj.id {
                        idx.by_id.entry(id.clone()).or_default().push(r);
                    } else if let Some(c) = subj.classes.first() {
                        idx.by_class.entry(c.clone()).or_default().push(r);
                    } else if let Some(t) = &subj.tag {
                        idx.by_tag.entry(t.clone()).or_default().push(r);
                    } else {
                        idx.universal.push(r);
                    }
                }
            }
        }
        idx
    }
}

pub struct StyleEngine<'a> {
    pub sheets: &'a [(Stylesheet, u8)],
    pub index: &'a RuleIndex,
    pub vw: f32,
    pub vh: f32,
    pub media_cache: BTreeMap<String, bool>,
}

pub struct Computed {
    pub styles: Vec<Option<Rc<Style>>>,
    pub before: BTreeMap<NodeId, Rc<Style>>,
    pub after: BTreeMap<NodeId, Rc<Style>>,
    pub marker: BTreeMap<NodeId, Rc<Style>>,
}

impl<'a> StyleEngine<'a> {
    fn media_ok(&mut self, rule: &css::Rule) -> bool {
        for m in &rule.media {
            let ok = match self.media_cache.get(m) {
                Some(&b) => b,
                None => {
                    let b = css::media_matches(m, self.vw, self.vh);
                    self.media_cache.insert(m.clone(), b);
                    b
                }
            };
            if !ok {
                return false;
            }
        }
        true
    }

    fn sel<'b>(&self, r: &RuleRef) -> (&'a Selector, &'a css::Rule) {
        let rule = &self.sheets[r.sheet as usize].0.rules[r.rule as usize];
        (&rule.selectors[r.sel as usize], rule)
    }

    pub fn compute_all(&mut self, dom: &Dom, focused: Option<NodeId>, ui: css::UiState) -> Computed {
        let sib = css::compute_sib_info(dom);
        let mut out = Computed {
            styles: alloc::vec![None; dom.nodes.len()],
            before: BTreeMap::new(),
            after: BTreeMap::new(),
            marker: BTreeMap::new(),
        };
        let root_style = Style::default();
        // Iterative pre-order walk carrying the parent style.
        let mut stack: Vec<(NodeId, Rc<Style>)> = alloc::vec![(dom.html, Rc::new(root_style))];
        let mut root_font = 16.0f32;
        while let Some((n, parent_style)) = stack.pop() {
            let NodeKind::Element(_) = &dom.nodes[n].kind else {
                continue;
            };
            let cx = MatchCtx { dom, sib: &sib, focused, ui };
            let st = Rc::new(self.compute_element(dom, n, &cx, &parent_style, root_font));
            if n == dom.html {
                root_font = st.font_size;
            }
            // pseudo elements
            if st.display != Display::None {
                for pe in [PseudoElem::Before, PseudoElem::After, PseudoElem::Marker] {
                    if let Some(mut ps) = self.compute_pseudo(dom, n, &cx, &st, root_font, pe) {
                        if let Some(c) = ps.content.as_ref().filter(|c| c.contains('\u{1}')) {
                            let mut outc = String::new();
                            let mut rest = c.as_str();
                            while let Some(a) = rest.find('\u{1}') {
                                outc.push_str(&rest[..a]);
                                let after = &rest[a + 1..];
                                let e = after.find('\u{2}').unwrap_or(after.len());
                                outc.push_str(dom.attr(n, &after[..e]).unwrap_or(""));
                                rest = after.get(e + 1..).unwrap_or("");
                            }
                            outc.push_str(rest);
                            ps.content = Some(outc);
                        }
                        match pe {
                            PseudoElem::Before => {
                                out.before.insert(n, Rc::new(ps));
                            }
                            PseudoElem::After => {
                                out.after.insert(n, Rc::new(ps));
                            }
                            _ => {
                                out.marker.insert(n, Rc::new(ps));
                            }
                        }
                    }
                }
            }
            for &c in dom.nodes[n].children.iter().rev() {
                stack.push((c, st.clone()));
            }
            out.styles[n] = Some(st);
        }
        out
    }

    fn collect(&mut self, dom: &Dom, n: NodeId, cx: &MatchCtx) -> Vec<(u64, &'a Decl)> {
        let e = dom.elem(n).unwrap();
        let mut cands: Vec<RuleRef> = Vec::new();
        if let Some(id) = e.id() {
            if let Some(v) = self.index.by_id.get(id) {
                cands.extend_from_slice(v);
            }
        }
        for c in &e.classes {
            if let Some(v) = self.index.by_class.get(c.as_str()) {
                cands.extend_from_slice(v);
            }
        }
        if let Some(v) = self.index.by_tag.get(e.tag.as_str()) {
            cands.extend_from_slice(v);
        }
        cands.extend_from_slice(&self.index.universal);
        let mut decls: Vec<(u64, &'a Decl)> = Vec::new();
        for r in cands {
            let (sel, rule) = self.sel(&r);
            if !css::matches_selector(cx, n, sel) {
                continue;
            }
            if !self.media_ok(rule) {
                continue;
            }
            push_decls(&mut decls, rule, r.tier, sel.specificity, r.order);
        }
        decls
    }

    fn compute_element(&mut self, dom: &Dom, n: NodeId, cx: &MatchCtx, parent: &Style, root_font: f32) -> Style {
        let mut decls = self.collect(dom, n, cx);
        // Presentational hints (tier 1) and inline style (tier 3/5).
        let hints = presentational_hints(dom, n);
        let inline: Vec<Decl> = dom.attr(n, "style").map(css::parse_declarations).unwrap_or_default();
        let hints_ref: Vec<(u64, &Decl)> = hints.iter().enumerate().map(|(i, d)| ((1u64 << 56) | i as u64, d)).collect();
        let inline_ref: Vec<(u64, &Decl)> = inline
            .iter()
            .enumerate()
            .map(|(i, d)| ((if d.important { 5u64 } else { 3u64 } << 56) | (0xFF_FFFFu64 << 32) | i as u64, d))
            .collect();
        let mut all: Vec<(u64, &Decl)> = Vec::with_capacity(decls.len() + hints_ref.len() + inline_ref.len());
        all.append(&mut decls);
        all.extend(hints_ref);
        all.extend(inline_ref);
        all.sort_by_key(|(k, _)| *k);
        let mut s = Style::inherit_from(parent);
        finish_style(&mut s, &all, parent, self.vw, self.vh, root_font);
        s
    }

    fn compute_pseudo(&mut self, _dom: &Dom, n: NodeId, cx: &MatchCtx, el: &Style, root_font: f32, which: PseudoElem) -> Option<Style> {
        let mut decls: Vec<(u64, &'a Decl)> = Vec::new();
        let pseudo = self.index.pseudo.clone();
        for r in pseudo.iter() {
            let (sel, rule) = self.sel(r);
            if sel.pseudo_elem != Some(which) {
                continue;
            }
            if !css::matches_selector(cx, n, sel) || !self.media_ok(rule) {
                continue;
            }
            push_decls(&mut decls, rule, r.tier, sel.specificity, r.order);
        }
        if decls.is_empty() {
            return None;
        }
        decls.sort_by_key(|(k, _)| *k);
        let mut s = Style::inherit_from(el);
        finish_style(&mut s, &decls, el, self.vw, self.vh, root_font);
        if which == PseudoElem::Marker {
            return Some(s);
        }
        let content = s.content.clone()?;
        // Icon-font glyphs (private use area) cannot be drawn: drop those.
        if content.chars().any(|c| ('\u{E000}'..='\u{F8FF}').contains(&c) || (c as u32) >= 0xF0000) {
            if s.display.is_inline_level() || s.display == Display::Inline {
                return None;
            }
            s.content = Some(String::new());
        }
        Some(s)
    }
}

fn push_decls<'a>(out: &mut Vec<(u64, &'a Decl)>, rule: &'a css::Rule, tier: u8, spec: u32, order: u32) {
    for (di, d) in rule.decls.iter().enumerate() {
        let t = if d.important {
            if tier == TIER_UA { 6u64 } else { 4u64 }
        } else {
            tier as u64
        };
        let key = (t << 56) | ((spec as u64 & 0xFF_FFFF) << 32) | ((order as u64 & 0xFF_FFFF) << 8) | (di as u64 & 0xFF);
        out.push((key, d));
    }
}

/// Applies the sorted declarations: custom properties, then font-size, then everything else.
fn finish_style(s: &mut Style, all: &[(u64, &Decl)], parent: &Style, vw: f32, vh: f32, root_font: f32) {
    // 1. custom properties
    let mut own: BTreeMap<String, String> = BTreeMap::new();
    for (_, d) in all {
        if d.name.starts_with("--") {
            own.insert(d.name.clone(), d.value.clone());
        }
    }
    if !own.is_empty() {
        s.vars = Rc::new(VarScope::child(parent.vars.clone(), own));
    }
    let vars = s.vars.clone();
    let base_cx = LenCtx { em: parent.font_size, rem: root_font, vw, vh };
    // 2. font-size / font first (em units of other properties depend on it)
    for (_, d) in all {
        if d.name == "font-size" || d.name == "font" {
            if let Some(v) = substitute_vars(&d.value, &vars, 0) {
                apply(s, &d.name, &v, parent, &base_cx);
            }
        }
    }
    let cx = LenCtx { em: s.font_size, rem: root_font, vw, vh };
    // 3. color before others (currentcolor)
    for (_, d) in all {
        if d.name == "color" {
            if let Some(v) = substitute_vars(&d.value, &vars, 0) {
                apply(s, "color", &v, parent, &cx);
            }
        }
    }
    for (_, d) in all {
        if d.name.starts_with("--") || d.name == "font-size" || d.name == "color" {
            continue;
        }
        if d.name == "font" {
            continue;
        }
        let Some(v) = substitute_vars(&d.value, &vars, 0) else { continue };
        apply(s, &d.name, &v, parent, &cx);
    }
    // Border widths are 0 when the style is none.
    for i in 0..4 {
        if s.border_s[i] == BorderStyle::None {
            s.border_w[i] = 0.0;
        }
    }
    // Floats / absolute boxes are blockified.
    if s.float != Float::None || s.is_out_of_flow() {
        s.display = match s.display {
            Display::Inline | Display::InlineBlock | Display::TableCell | Display::TableRow => Display::Block,
            Display::InlineFlex => Display::Flex,
            Display::InlineGrid => Display::Grid,
            Display::InlineTable => Display::Table,
            d => d,
        };
    }
}

/// HTML attributes that map to CSS (width/height on img/table/td, bgcolor, align…).
fn presentational_hints(dom: &Dom, n: NodeId) -> Vec<Decl> {
    let mut out = Vec::new();
    let Some(e) = dom.elem(n) else { return out };
    let mut push = |name: &str, value: String| out.push(Decl { name: String::from(name), value, important: false });
    let dim = |v: &str| -> Option<String> {
        let v = v.trim();
        if v.ends_with('%') {
            Some(String::from(v))
        } else {
            let num: String = v.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
            if num.is_empty() {
                None
            } else {
                Some(alloc::format!("{}px", num))
            }
        }
    };
    match e.tag.as_str() {
        "img" | "video" | "canvas" | "iframe" | "embed" | "object" | "svg" | "table" | "td" | "th" | "col" | "hr" | "input" | "picture" => {
            if let Some(w) = e.attr("width").and_then(dim) {
                push("width", w);
            }
            if let Some(h) = e.attr("height").and_then(dim) {
                if e.tag != "td" || true {
                    push("height", h);
                }
            }
        }
        _ => {}
    }
    if let Some(c) = e.attr("bgcolor") {
        push("background-color", String::from(c));
    }
    if e.tag == "font" {
        if let Some(c) = e.attr("color") {
            push("color", String::from(c));
        }
        if let Some(sz) = e.attr("size") {
            let px = match sz.trim() {
                "1" => "10px",
                "2" => "13px",
                "3" => "16px",
                "4" => "18px",
                "5" => "24px",
                "6" => "32px",
                "7" => "48px",
                "+1" => "18px",
                "+2" => "24px",
                "-1" => "13px",
                _ => "16px",
            };
            push("font-size", String::from(px));
        }
        if let Some(f) = e.attr("face") {
            push("font-family", String::from(f));
        }
    }
    if let Some(a) = e.attr("align") {
        let a = a.to_ascii_lowercase();
        match e.tag.as_str() {
            "img" | "table" if a == "left" || a == "right" => push("float", a),
            "table" if a == "center" => {
                push("margin-left", String::from("auto"));
                push("margin-right", String::from("auto"));
            }
            "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "td" | "th" | "tr" | "center" | "caption" | "thead" | "tbody" | "tfoot" => {
                push("text-align", if a == "center" || a == "middle" { String::from("-webkit-center") } else { a })
            }
            _ => {}
        }
    }
    if let Some(v) = e.attr("valign") {
        push("vertical-align", String::from(v));
    }
    if e.tag == "table" {
        if let Some(b) = e.attr("border") {
            let w = b.trim().parse::<u32>().unwrap_or(1);
            if w > 0 {
                push("border", alloc::format!("{}px outset #808080", w));
            }
        }
        if let Some(cs) = e.attr("cellspacing") {
            push("border-spacing", alloc::format!("{}px", cs.trim()));
        }
    }
    if matches!(e.tag.as_str(), "td" | "th") {
        // cellpadding / border inherited from the table
        let mut t = dom.nodes[n].parent;
        while let Some(p) = t {
            if dom.tag(p) == "table" {
                if let Some(cp) = dom.attr(p, "cellpadding") {
                    push("padding", alloc::format!("{}px", cp.trim()));
                }
                if let Some(b) = dom.attr(p, "border") {
                    if b.trim().parse::<u32>().unwrap_or(1) > 0 {
                        push("border", String::from("1px inset #808080"));
                    }
                }
                break;
            }
            t = dom.nodes[p].parent;
        }
        if e.attr("nowrap").is_some() {
            push("white-space", String::from("nowrap"));
        }
    }
    if e.tag == "body" {
        if let Some(c) = e.attr("text") {
            push("color", String::from(c));
        }
    }
    if e.attr("hidden").is_some() && e.attr("hidden") != Some("until-found") {
        push("display", String::from("none"));
    }
    if e.tag == "input" && e.attr("type").map(|t| t.eq_ignore_ascii_case("hidden")).unwrap_or(false) {
        push("display", String::from("none"));
    }
    if matches!(e.tag.as_str(), "ul" | "ol") {
        if let Some(t) = e.attr("type") {
            let ls = match t {
                "1" => "decimal",
                "a" => "lower-alpha",
                "A" => "upper-alpha",
                "i" => "lower-roman",
                "I" => "upper-roman",
                "circle" => "circle",
                "square" => "square",
                _ => "disc",
            };
            push("list-style-type", String::from(ls));
        }
    }
    out
}
