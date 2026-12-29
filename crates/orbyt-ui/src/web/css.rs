//! CSS parsing: stylesheets (with @media / @supports / @layer / @import), declarations,
//! selectors (all combinators, attribute selectors, structural pseudo-classes, :not/:is/:where,
//! ::before/::after), specificity and matching against the DOM, media queries and colors.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::Color;

use super::dom::{Dom, NodeId, NodeKind};

#[derive(Clone, Debug)]
pub struct Decl {
    pub name: String,
    pub value: String,
    pub important: bool,
}

#[derive(Clone, Debug)]
pub struct Rule {
    pub selectors: Vec<Selector>,
    pub decls: Vec<Decl>,
    /// Raw media query text of every enclosing @media (all must match).
    pub media: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Stylesheet {
    pub rules: Vec<Rule>,
    pub imports: Vec<String>,
}

// ───────────────────────────── selectors ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Combinator {
    Descendant,
    Child,
    Adjacent,
    Sibling,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PseudoElem {
    Before,
    After,
    Marker,
    Placeholder,
    Other,
}

#[derive(Clone, Debug)]
pub enum AttrOp {
    Exists,
    Eq(String),
    Word(String),
    Dash(String),
    Prefix(String),
    Suffix(String),
    Contains(String),
}

#[derive(Clone, Debug)]
pub struct AttrSel {
    pub name: String,
    pub op: AttrOp,
    pub ci: bool,
}

#[derive(Clone, Debug)]
pub enum Pseudo {
    FirstChild,
    LastChild,
    OnlyChild,
    NthChild(i32, i32, bool),
    NthLastChild(i32, i32),
    FirstOfType,
    LastOfType,
    OnlyOfType,
    NthOfType(i32, i32),
    NthLastOfType(i32, i32),
    Not(Vec<Selector>),
    Is(Vec<Selector>),
    Where(Vec<Selector>),
    Has(Vec<Selector>),
    Root,
    Empty,
    Link,
    Checked,
    Disabled,
    Enabled,
    Required,
    Optional,
    Focus,
    Never,
    Always,
    Hover,
    Active,
    FocusWithin,
    Target,
    TargetWithin,
    PlaceholderShown,
    Open,
    Indeterminate,
    ReadOnly,
    ReadWrite,
    Invalid,
    Valid,
    InRange,
    OutOfRange,
    Default,
    Lang(String),
    Dir(bool),
    Modal,
}

#[derive(Clone, Debug, Default)]
pub struct Compound {
    pub tag: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub attrs: Vec<AttrSel>,
    pub pseudos: Vec<Pseudo>,
}

#[derive(Clone, Debug)]
pub struct Selector {
    /// Compounds left to right; `combs[i]` joins `parts[i]` to `parts[i + 1]`.
    pub parts: Vec<Compound>,
    pub combs: Vec<Combinator>,
    pub pseudo_elem: Option<PseudoElem>,
    pub specificity: u32,
}

impl Selector {
    pub fn subject(&self) -> &Compound {
        self.parts.last().unwrap()
    }
}

// ───────────────────────────── tokenizing helpers ─────────────────────────────

pub fn strip_comments(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let b = src.as_bytes();
    let mut i = 0;
    let mut start = 0;
    while i + 1 < b.len() {
        if b[i] == b'/' && b[i + 1] == b'*' {
            out.push_str(&src[start..i]);
            let end = src[i + 2..].find("*/").map(|e| i + 2 + e + 2).unwrap_or(b.len());
            i = end;
            start = end;
            continue;
        }
        if b[i] == b'"' || b[i] == b'\'' {
            let q = b[i];
            i += 1;
            while i < b.len() && b[i] != q {
                if b[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
        }
        i += 1;
    }
    if start < b.len() {
        out.push_str(&src[start..]);
    }
    out
}

/// Finds the index of the `}` that closes the block whose `{` is at `open`.
fn matching_brace(b: &[u8], open: usize) -> usize {
    let mut depth = 0i32;
    let mut i = open;
    while i < b.len() {
        match b[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            b'"' | b'\'' => {
                let q = b[i];
                i += 1;
                while i < b.len() && b[i] != q {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'\\' => i += 1,
            _ => {}
        }
        i += 1;
    }
    b.len()
}

/// Splits on `sep` at nesting depth 0 (outside (), [], quotes).
pub fn split_top(s: &str, sep: u8) -> Vec<&str> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            b'"' | b'\'' => {
                let q = b[i];
                i += 1;
                while i < b.len() && b[i] != q {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'\\' => i += 1,
            c if c == sep && depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(&s[start.min(s.len())..]);
    out
}

// ───────────────────────────── stylesheet parsing ─────────────────────────────

pub fn parse_stylesheet(src: &str) -> Stylesheet {
    let clean = strip_comments(src);
    let mut sheet = Stylesheet::default();
    parse_block_contents(&clean, &Vec::new(), &mut sheet, 0);
    sheet
}

fn parse_block_contents(src: &str, media: &Vec<String>, sheet: &mut Stylesheet, depth: usize) {
    if depth > 6 {
        return;
    }
    let b = src.as_bytes();
    let mut i = 0;
    let n = b.len();
    while i < n {
        while i < n && (b[i].is_ascii_whitespace() || b[i] == b';') {
            i += 1;
        }
        if i >= n {
            break;
        }
        if b[i] == b'}' {
            i += 1;
            continue;
        }
        // Prelude up to `{` or `;` (for statement at-rules).
        let start = i;
        let mut j = i;
        let mut paren = 0i32;
        while j < n {
            match b[j] {
                b'(' => paren += 1,
                b')' => paren -= 1,
                b'"' | b'\'' => {
                    let q = b[j];
                    j += 1;
                    while j < n && b[j] != q {
                        if b[j] == b'\\' {
                            j += 1;
                        }
                        j += 1;
                    }
                }
                b'\\' => j += 1,
                b'{' if paren <= 0 => break,
                b';' if paren <= 0 && b[start] == b'@' => break,
                _ => {}
            }
            j += 1;
        }
        let prelude = src[start..j.min(n)].trim();
        if j >= n {
            break;
        }
        if b[j] == b';' {
            // Statement at-rule.
            if let Some(rest) = strip_prefix_ci(prelude, "@import") {
                if let Some(u) = extract_url(rest) {
                    sheet.imports.push(u);
                }
            }
            i = j + 1;
            continue;
        }
        let close = matching_brace(b, j);
        let body = &src[j + 1..close.min(n)];
        i = close + 1;
        if prelude.starts_with('@') {
            let lower = prelude.to_ascii_lowercase();
            if let Some(q) = lower.strip_prefix("@media") {
                let mut m = media.clone();
                m.push(String::from(q.trim()));
                parse_block_contents(body, &m, sheet, depth + 1);
            } else if let Some(cond) = lower.strip_prefix("@supports") {
                if supports_ok(cond.trim()) {
                    parse_block_contents(body, media, sheet, depth + 1);
                }
            } else if lower.starts_with("@layer")
                || lower.starts_with("@container")
                || lower.starts_with("@scope")
                || lower.starts_with("@document")
                || lower.starts_with("@-moz-document")
                || lower.starts_with("@starting-style") && false
            {
                parse_block_contents(body, media, sheet, depth + 1);
            }
            // @font-face, @keyframes, @page, @counter-style, @property… are ignored.
            continue;
        }
        let Some(selectors) = parse_selector_list(prelude) else {
            continue;
        };
        let (decls, nested) = parse_declarations_nested(body);
        if !decls.is_empty() {
            sheet.rules.push(Rule { selectors: selectors.clone(), decls, media: media.clone() });
        }
        // CSS nesting: `.a { .b { … } &:hover { … } }`
        for (nsel, nbody) in nested {
            let mut full = String::new();
            for (pi, parent) in split_top(prelude, b',').iter().enumerate() {
                for (ci, child) in split_top(&nsel, b',').iter().enumerate() {
                    if pi + ci > 0 {
                        full.push(',');
                    }
                    let child = child.trim();
                    if child.contains('&') {
                        full.push_str(&child.replace('&', parent.trim()));
                    } else {
                        full.push_str(parent.trim());
                        full.push(' ');
                        full.push_str(child);
                    }
                }
            }
            if let Some(sels) = parse_selector_list(&full) {
                let (d2, _) = parse_declarations_nested(&nbody);
                if !d2.is_empty() {
                    sheet.rules.push(Rule { selectors: sels, decls: d2, media: media.clone() });
                }
            }
        }
    }
}

fn supports_ok(cond: &str) -> bool {
    let c = cond.trim();
    if c.starts_with("not") {
        return false;
    }
    // Reject feature tests for things this engine certainly lacks (so fallbacks apply).
    !(c.contains("-webkit-touch-callout") || c.contains("-moz-") || c.contains("selector(:has"))
}

fn strip_prefix_ci<'a>(s: &'a str, p: &str) -> Option<&'a str> {
    if s.len() >= p.len() && s[..p.len()].eq_ignore_ascii_case(p) {
        Some(&s[p.len()..])
    } else {
        None
    }
}

pub fn extract_url(s: &str) -> Option<String> {
    let t = s.trim();
    let inner = if let Some(r) = strip_prefix_ci(t, "url(") {
        let end = r.find(')')?;
        &r[..end]
    } else {
        t.split_whitespace().next().unwrap_or("")
    };
    let u = inner.trim().trim_matches(|c| c == '"' || c == '\'').trim();
    if u.is_empty() {
        None
    } else {
        Some(String::from(u))
    }
}

pub fn parse_declarations(body: &str) -> Vec<Decl> {
    parse_declarations_nested(body).0
}

fn parse_declarations_nested(body: &str) -> (Vec<Decl>, Vec<(String, String)>) {
    let mut out = Vec::new();
    let mut nested = Vec::new();
    let b = body.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        // One declaration (or a nested rule) up to `;` at depth 0.
        let start = i;
        let mut paren = 0i32;
        let mut nested_open: Option<usize> = None;
        while i < n {
            match b[i] {
                b'(' | b'[' => paren += 1,
                b')' | b']' => paren -= 1,
                b'"' | b'\'' => {
                    let q = b[i];
                    i += 1;
                    while i < n && b[i] != q {
                        if b[i] == b'\\' {
                            i += 1;
                        }
                        i += 1;
                    }
                }
                b'\\' => i += 1,
                b'{' if paren <= 0 => {
                    nested_open = Some(i);
                    break;
                }
                b';' if paren <= 0 => break,
                _ => {}
            }
            i += 1;
        }
        if let Some(open) = nested_open {
            let close = matching_brace(b, open);
            let sel = body[start..open].trim();
            if !sel.is_empty() && !sel.starts_with('@') {
                nested.push((String::from(sel), String::from(&body[open + 1..close.min(n)])));
            }
            i = close + 1;
            continue;
        }
        let decl = &body[start..i.min(n)];
        i += 1;
        let Some(colon) = decl.find(':') else { continue };
        let name = decl[..colon].trim();
        if name.is_empty() || name.contains(' ') {
            continue;
        }
        let mut value = decl[colon + 1..].trim();
        let mut important = false;
        if let Some(p) = rfind_ci(value, "!important") {
            important = true;
            value = value[..p].trim();
        }
        let name = if name.starts_with("--") { String::from(name) } else { name.to_ascii_lowercase() };
        out.push(Decl { name, value: String::from(value), important });
    }
    (out, nested)
}

fn rfind_ci(hay: &str, needle: &str) -> Option<usize> {
    let h = hay.as_bytes();
    let nb = needle.as_bytes();
    if nb.len() > h.len() {
        return None;
    }
    (0..=h.len() - nb.len()).rev().find(|&i| h[i..i + nb.len()].eq_ignore_ascii_case(nb))
}

// ───────────────────────────── selector parsing ─────────────────────────────

pub fn parse_selector_list(s: &str) -> Option<Vec<Selector>> {
    let mut out = Vec::new();
    for part in split_top(s, b',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        match parse_selector(p) {
            Some(sel) => out.push(sel),
            None => return None,
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '-' || c == '_' || (c as u32) >= 0x80
}

/// Reads an identifier (with CSS escapes) starting at `i`.
fn read_ident(cs: &[char], i: &mut usize) -> String {
    let mut out = String::new();
    while *i < cs.len() {
        let c = cs[*i];
        if c == '\\' {
            *i += 1;
            if *i >= cs.len() {
                break;
            }
            // Hex escape?
            let mut hex = String::new();
            while *i < cs.len() && hex.len() < 6 && cs[*i].is_ascii_hexdigit() {
                hex.push(cs[*i]);
                *i += 1;
            }
            if !hex.is_empty() {
                if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(ch);
                }
                if *i < cs.len() && cs[*i] == ' ' {
                    *i += 1;
                }
            } else {
                out.push(cs[*i]);
                *i += 1;
            }
            continue;
        }
        if is_ident_char(c) {
            out.push(c);
            *i += 1;
        } else {
            break;
        }
    }
    out
}

fn read_balanced(cs: &[char], i: &mut usize) -> String {
    // Assumes cs[*i] == '('.
    let mut depth = 0;
    let mut out = String::new();
    while *i < cs.len() {
        let c = cs[*i];
        *i += 1;
        if c == '(' {
            depth += 1;
            if depth == 1 {
                continue;
            }
        } else if c == ')' {
            depth -= 1;
            if depth == 0 {
                break;
            }
        }
        out.push(c);
    }
    out
}

pub fn parse_selector(s: &str) -> Option<Selector> {
    let cs: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut parts: Vec<Compound> = Vec::new();
    let mut combs: Vec<Combinator> = Vec::new();
    let mut cur = Compound::default();
    let mut cur_empty = true;
    let mut pending_comb: Option<Combinator> = None;
    let mut pseudo_elem: Option<PseudoElem> = None;
    let mut spec_a = 0u32;
    let mut spec_b = 0u32;
    let mut spec_c = 0u32;

    let flush = |cur: &mut Compound, cur_empty: &mut bool, parts: &mut Vec<Compound>, combs: &mut Vec<Combinator>, pending: &mut Option<Combinator>| {
        if *cur_empty {
            return;
        }
        if !parts.is_empty() {
            combs.push(pending.take().unwrap_or(Combinator::Descendant));
        }
        parts.push(core::mem::take(cur));
        *cur_empty = true;
    };

    while i < cs.len() {
        let c = cs[i];
        match c {
            ' ' | '\t' | '\n' | '\r' => {
                flush(&mut cur, &mut cur_empty, &mut parts, &mut combs, &mut pending_comb);
                i += 1;
            }
            '>' | '+' | '~' => {
                flush(&mut cur, &mut cur_empty, &mut parts, &mut combs, &mut pending_comb);
                pending_comb = Some(match c {
                    '>' => Combinator::Child,
                    '+' => Combinator::Adjacent,
                    _ => Combinator::Sibling,
                });
                i += 1;
            }
            '*' => {
                cur_empty = false;
                i += 1;
            }
            '#' => {
                i += 1;
                let id = read_ident(&cs, &mut i);
                if id.is_empty() {
                    return None;
                }
                cur.id = Some(id);
                cur_empty = false;
                spec_a += 1;
            }
            '.' => {
                i += 1;
                let cl = read_ident(&cs, &mut i);
                if cl.is_empty() {
                    return None;
                }
                cur.classes.push(cl);
                cur_empty = false;
                spec_b += 1;
            }
            '[' => {
                i += 1;
                let mut inner = String::new();
                let mut q: Option<char> = None;
                while i < cs.len() {
                    let ch = cs[i];
                    i += 1;
                    if let Some(qq) = q {
                        if ch == qq {
                            q = None;
                        }
                        inner.push(ch);
                        continue;
                    }
                    if ch == '"' || ch == '\'' {
                        q = Some(ch);
                        inner.push(ch);
                        continue;
                    }
                    if ch == ']' {
                        break;
                    }
                    inner.push(ch);
                }
                cur.attrs.push(parse_attr_sel(&inner)?);
                cur_empty = false;
                spec_b += 1;
            }
            ':' => {
                i += 1;
                let double = i < cs.len() && cs[i] == ':';
                if double {
                    i += 1;
                }
                let name = read_ident(&cs, &mut i).to_ascii_lowercase();
                let arg = if i < cs.len() && cs[i] == '(' { Some(read_balanced(&cs, &mut i)) } else { None };
                match name.as_str() {
                    "before" | "after" | "marker" | "placeholder" | "selection" | "first-line" | "first-letter"
                    | "backdrop" | "file-selector-button" | "cue" | "slotted" | "part" => {
                        pseudo_elem = Some(match name.as_str() {
                            "before" => PseudoElem::Before,
                            "after" => PseudoElem::After,
                            "marker" => PseudoElem::Marker,
                            "placeholder" => PseudoElem::Placeholder,
                            _ => PseudoElem::Other,
                        });
                        spec_c += 1;
                        cur_empty = false;
                    }
                    _ if double || name.starts_with("-webkit-") || name.starts_with("-moz-") || name.starts_with("-ms-") => {
                        pseudo_elem = Some(PseudoElem::Other);
                        cur_empty = false;
                    }
                    _ => {
                        let p = parse_pseudo(&name, arg.as_deref())?;
                        match &p {
                            Pseudo::Where(_) => {}
                            Pseudo::Not(l) | Pseudo::Is(l) | Pseudo::Has(l) => {
                                let m = l.iter().map(|s| s.specificity).max().unwrap_or(0);
                                spec_a += m >> 16;
                                spec_b += (m >> 8) & 0xFF;
                                spec_c += m & 0xFF;
                            }
                            _ => spec_b += 1,
                        }
                        cur.pseudos.push(p);
                        cur_empty = false;
                    }
                }
            }
            '&' => {
                // Stray nesting selector: treat as :root-ish (matches anything).
                cur_empty = false;
                i += 1;
            }
            _ if is_ident_char(c) || c == '\\' => {
                let tag = read_ident(&cs, &mut i);
                cur.tag = Some(tag.to_ascii_lowercase());
                cur_empty = false;
                spec_c += 1;
            }
            '|' => {
                i += 1;
            }
            _ => return None,
        }
    }
    flush(&mut cur, &mut cur_empty, &mut parts, &mut combs, &mut pending_comb);
    if parts.is_empty() {
        return None;
    }
    Some(Selector {
        parts,
        combs,
        pseudo_elem,
        specificity: (spec_a.min(255) << 16) | (spec_b.min(255) << 8) | spec_c.min(255),
    })
}

fn parse_attr_sel(inner: &str) -> Option<AttrSel> {
    let s = inner.trim();
    let mut ci = false;
    let ops = ["~=", "|=", "^=", "$=", "*=", "="];
    for op in ops {
        if let Some(p) = s.find(op) {
            let name = s[..p].trim().trim_start_matches('|').to_ascii_lowercase();
            let mut val = s[p + op.len()..].trim();
            if val.ends_with(" i") || val.ends_with(" I") {
                ci = true;
                val = val[..val.len() - 2].trim();
            } else if val.ends_with(" s") {
                val = val[..val.len() - 2].trim();
            }
            let v = String::from(val.trim_matches(|c| c == '"' || c == '\''));
            let op = match op {
                "~=" => AttrOp::Word(v),
                "|=" => AttrOp::Dash(v),
                "^=" => AttrOp::Prefix(v),
                "$=" => AttrOp::Suffix(v),
                "*=" => AttrOp::Contains(v),
                _ => AttrOp::Eq(v),
            };
            return Some(AttrSel { name, op, ci });
        }
    }
    if s.is_empty() {
        return None;
    }
    Some(AttrSel { name: s.to_ascii_lowercase(), op: AttrOp::Exists, ci })
}

fn parse_nth(arg: &str) -> Option<(i32, i32)> {
    let a = arg.trim().to_ascii_lowercase();
    let a = a.split(" of ").next().unwrap_or("").trim();
    match a {
        "odd" => return Some((2, 1)),
        "even" => return Some((2, 0)),
        _ => {}
    }
    let compact: String = a.chars().filter(|c| !c.is_whitespace()).collect();
    if let Some(np) = compact.find('n') {
        let a_part = &compact[..np];
        let b_part = &compact[np + 1..];
        let av = match a_part {
            "" | "+" => 1,
            "-" => -1,
            x => x.parse::<i32>().ok()?,
        };
        let bv = if b_part.is_empty() { 0 } else { b_part.trim_start_matches('+').parse::<i32>().ok()? };
        Some((av, bv))
    } else {
        Some((0, compact.parse::<i32>().ok()?))
    }
}

fn parse_pseudo(name: &str, arg: Option<&str>) -> Option<Pseudo> {
    Some(match name {
        "first-child" => Pseudo::FirstChild,
        "last-child" => Pseudo::LastChild,
        "only-child" => Pseudo::OnlyChild,
        "first-of-type" => Pseudo::FirstOfType,
        "last-of-type" => Pseudo::LastOfType,
        "only-of-type" => Pseudo::OnlyOfType,
        "nth-child" => {
            let (a, b) = parse_nth(arg?)?;
            Pseudo::NthChild(a, b, false)
        }
        "nth-last-child" => {
            let (a, b) = parse_nth(arg?)?;
            Pseudo::NthLastChild(a, b)
        }
        "nth-of-type" => {
            let (a, b) = parse_nth(arg?)?;
            Pseudo::NthOfType(a, b)
        }
        "nth-last-of-type" => {
            let (a, b) = parse_nth(arg?)?;
            Pseudo::NthLastOfType(a, b)
        }
        "not" => Pseudo::Not(parse_selector_list(arg?).unwrap_or_default()),
        "is" | "matches" | "-webkit-any" | "any" => Pseudo::Is(parse_forgiving(arg?)),
        "where" => Pseudo::Where(parse_forgiving(arg?)),
        "has" => Pseudo::Has(parse_forgiving(arg?.trim_start_matches(|c: char| c == '>' || c.is_whitespace()))),
        "root" => Pseudo::Root,
        "empty" => Pseudo::Empty,
        "link" | "any-link" => Pseudo::Link,
        "checked" => Pseudo::Checked,
        "disabled" => Pseudo::Disabled,
        "enabled" => Pseudo::Enabled,
        "required" => Pseudo::Required,
        "optional" => Pseudo::Optional,
        "focus" | "focus-visible" => Pseudo::Focus,
        "focus-within" => Pseudo::FocusWithin,
        "hover" => Pseudo::Hover,
        "active" => Pseudo::Active,
        "target" => Pseudo::Target,
        "target-within" => Pseudo::TargetWithin,
        "placeholder-shown" => Pseudo::PlaceholderShown,
        "open" | "popover-open" => Pseudo::Open,
        "modal" => Pseudo::Modal,
        "indeterminate" => Pseudo::Indeterminate,
        "read-only" => Pseudo::ReadOnly,
        "read-write" => Pseudo::ReadWrite,
        "invalid" | "user-invalid" => Pseudo::Invalid,
        "valid" | "user-valid" => Pseudo::Valid,
        "in-range" => Pseudo::InRange,
        "out-of-range" => Pseudo::OutOfRange,
        "default" => Pseudo::Default,
        "lang" => Pseudo::Lang(arg.map(|a| a.trim().trim_matches(|c| c == '"' || c == '\'').to_ascii_lowercase()).unwrap_or_default()),
        "dir" => Pseudo::Dir(arg.map(|a| a.trim().eq_ignore_ascii_case("rtl")).unwrap_or(false)),
        "visited" | "fullscreen" | "autofill" | "playing" | "paused" | "picture-in-picture" | "blank" | "current" | "past" | "future" => Pseudo::Never,
        "defined" | "scope" | "host" | "local-link" | "user-valid-ignored" => Pseudo::Always,
        _ => return None,
    })
}

fn parse_forgiving(arg: &str) -> Vec<Selector> {
    split_top(arg, b',').into_iter().filter_map(|p| parse_selector(p.trim())).collect()
}

// ───────────────────────────── matching ─────────────────────────────

/// Per-node sibling info: (index among element siblings, element sibling count,
/// index among same-type siblings, same-type count). 1-based indices.
#[derive(Clone, Copy, Default)]
pub struct SibInfo {
    pub idx: u32,
    pub count: u32,
    pub type_idx: u32,
    pub type_count: u32,
}

pub fn compute_sib_info(dom: &Dom) -> Vec<SibInfo> {
    let mut out = alloc::vec![SibInfo::default(); dom.nodes.len()];
    for p in 0..dom.nodes.len() {
        let kids = &dom.nodes[p].children;
        if kids.is_empty() {
            continue;
        }
        let elems: Vec<NodeId> = kids.iter().copied().filter(|&c| matches!(dom.nodes[c].kind, NodeKind::Element(_))).collect();
        let count = elems.len() as u32;
        for (i, &e) in elems.iter().enumerate() {
            let tag = dom.tag(e);
            let mut tidx = 0u32;
            let mut tcount = 0u32;
            for (j, &o) in elems.iter().enumerate() {
                if dom.tag(o) == tag {
                    tcount += 1;
                    if j <= i {
                        tidx += 1;
                    }
                }
            }
            out[e] = SibInfo { idx: i as u32 + 1, count, type_idx: tidx, type_count: tcount };
            if count > 400 {
                // Avoid O(n²) on huge lists: approximate type info with element info.
                out[e].type_idx = i as u32 + 1;
                out[e].type_count = count;
            }
        }
    }
    out
}

pub struct MatchCtx<'a> {
    pub dom: &'a Dom,
    pub sib: &'a [SibInfo],
    pub focused: Option<NodeId>,
    pub ui: UiState<'a>,
}

/// Interaction state used by dynamic pseudo-classes (:hover, :active, :target, :placeholder-shown…).
#[derive(Clone, Copy, Default)]
pub struct UiState<'a> {
    pub hover: Option<NodeId>,
    pub active: Option<NodeId>,
    pub target: Option<NodeId>,
    /// Live values of form controls (typed text), keyed by node.
    pub values: Option<&'a alloc::collections::BTreeMap<NodeId, String>>,
    /// Treat :hover / :active as matching any element (used to find hover-sensitive nodes).
    pub any_state: bool,
}

/// True when `inner` is `n` or one of its descendants.
fn is_inclusive_ancestor(dom: &Dom, n: NodeId, inner: Option<NodeId>) -> bool {
    let mut cur = inner;
    let mut guard = 0;
    while let Some(c) = cur {
        if c == n {
            return true;
        }
        guard += 1;
        if guard > 4096 {
            break;
        }
        cur = dom.nodes[c].parent;
    }
    false
}

fn control_value<'a>(cx: &'a MatchCtx, n: NodeId, e: &'a super::dom::ElementData) -> String {
    if let Some(v) = cx.ui.values.and_then(|m| m.get(&n)) {
        return v.clone();
    }
    if e.tag == "textarea" {
        return cx.dom.text_content(n);
    }
    String::from(e.attr("value").unwrap_or(""))
}

fn input_type(e: &super::dom::ElementData) -> String {
    e.attr("type").unwrap_or("text").to_ascii_lowercase()
}

fn is_text_control(e: &super::dom::ElementData) -> bool {
    match e.tag.as_str() {
        "textarea" => true,
        "input" => !matches!(input_type(e).as_str(), "checkbox" | "radio" | "submit" | "button" | "reset" | "image" | "hidden" | "range" | "color" | "file"),
        _ => false,
    }
}

/// Basic constraint validation: required, minlength/maxlength, pattern-less type checks, min/max.
fn control_valid(cx: &MatchCtx, n: NodeId, e: &super::dom::ElementData) -> bool {
    if !matches!(e.tag.as_str(), "input" | "textarea" | "select") || e.attr("disabled").is_some() {
        return true;
    }
    let ty = input_type(e);
    if e.tag == "input" && (ty == "checkbox" || ty == "radio") {
        return e.attr("required").is_none() || e.attr("checked").is_some();
    }
    let v = control_value(cx, n, e);
    if v.is_empty() {
        return e.attr("required").is_none();
    }
    let len = v.chars().count();
    if let Some(m) = e.attr("minlength").and_then(|x| x.trim().parse::<usize>().ok()) {
        if len < m {
            return false;
        }
    }
    if let Some(m) = e.attr("maxlength").and_then(|x| x.trim().parse::<usize>().ok()) {
        if len > m {
            return false;
        }
    }
    match ty.as_str() {
        "email" => {
            let at = v.find('@');
            return matches!(at, Some(p) if p > 0 && v[p + 1..].contains('.') && !v.ends_with('.')) && !v.contains(' ');
        }
        "url" => return v.contains("://"),
        "number" | "range" => {
            let Ok(x) = v.trim().parse::<f64>() else { return false };
            return in_range(e, x);
        }
        _ => {}
    }
    true
}

fn in_range(e: &super::dom::ElementData, x: f64) -> bool {
    if let Some(m) = e.attr("min").and_then(|x| x.trim().parse::<f64>().ok()) {
        if x < m {
            return false;
        }
    }
    if let Some(m) = e.attr("max").and_then(|x| x.trim().parse::<f64>().ok()) {
        if x > m {
            return false;
        }
    }
    true
}

fn lang_of(dom: &Dom, n: NodeId) -> String {
    let mut cur = Some(n);
    while let Some(c) = cur {
        if let Some(l) = dom.attr(c, "lang").or_else(|| dom.attr(c, "xml:lang")) {
            return l.to_ascii_lowercase();
        }
        cur = dom.nodes[c].parent;
    }
    String::new()
}

fn dir_rtl(dom: &Dom, n: NodeId) -> bool {
    let mut cur = Some(n);
    while let Some(c) = cur {
        if let Some(d) = dom.attr(c, "dir") {
            return d.eq_ignore_ascii_case("rtl");
        }
        cur = dom.nodes[c].parent;
    }
    false
}

fn nth_match(a: i32, b: i32, pos: i32) -> bool {
    if a == 0 {
        return pos == b;
    }
    let diff = pos - b;
    diff % a == 0 && diff / a >= 0
}

fn prev_elem(dom: &Dom, n: NodeId) -> Option<NodeId> {
    let p = dom.nodes[n].parent?;
    let kids = &dom.nodes[p].children;
    let pos = kids.iter().position(|&c| c == n)?;
    kids[..pos].iter().rev().copied().find(|&c| matches!(dom.nodes[c].kind, NodeKind::Element(_)))
}

pub fn compound_matches(cx: &MatchCtx, n: NodeId, c: &Compound) -> bool {
    let Some(e) = cx.dom.elem(n) else { return false };
    if let Some(t) = &c.tag {
        if *t != e.tag {
            return false;
        }
    }
    if let Some(id) = &c.id {
        if e.id() != Some(id.as_str()) {
            return false;
        }
    }
    for cl in &c.classes {
        if !e.has_class(cl) {
            return false;
        }
    }
    for a in &c.attrs {
        let Some(v) = e.attr(&a.name) else { return false };
        let ok = match &a.op {
            AttrOp::Exists => true,
            AttrOp::Eq(x) => if a.ci { v.eq_ignore_ascii_case(x) } else { v == x },
            AttrOp::Word(x) => v.split_ascii_whitespace().any(|w| if a.ci { w.eq_ignore_ascii_case(x) } else { w == x }),
            AttrOp::Dash(x) => v == x || (v.starts_with(x.as_str()) && v.as_bytes().get(x.len()) == Some(&b'-')),
            AttrOp::Prefix(x) => !x.is_empty() && if a.ci { v.to_ascii_lowercase().starts_with(&x.to_ascii_lowercase()) } else { v.starts_with(x.as_str()) },
            AttrOp::Suffix(x) => !x.is_empty() && if a.ci { v.to_ascii_lowercase().ends_with(&x.to_ascii_lowercase()) } else { v.ends_with(x.as_str()) },
            AttrOp::Contains(x) => !x.is_empty() && if a.ci { v.to_ascii_lowercase().contains(&x.to_ascii_lowercase()) } else { v.contains(x.as_str()) },
        };
        if !ok {
            return false;
        }
    }
    for p in &c.pseudos {
        let si = cx.sib.get(n).copied().unwrap_or_default();
        let ok = match p {
            Pseudo::FirstChild => si.idx == 1,
            Pseudo::LastChild => si.idx == si.count,
            Pseudo::OnlyChild => si.count == 1,
            Pseudo::NthChild(a, b, _) => nth_match(*a, *b, si.idx as i32),
            Pseudo::NthLastChild(a, b) => nth_match(*a, *b, (si.count - si.idx + 1) as i32),
            Pseudo::FirstOfType => si.type_idx == 1,
            Pseudo::LastOfType => si.type_idx == si.type_count,
            Pseudo::OnlyOfType => si.type_count == 1,
            Pseudo::NthOfType(a, b) => nth_match(*a, *b, si.type_idx as i32),
            Pseudo::NthLastOfType(a, b) => nth_match(*a, *b, (si.type_count - si.type_idx + 1) as i32),
            Pseudo::Not(list) => !list.iter().any(|s| matches_selector(cx, n, s)),
            Pseudo::Is(list) | Pseudo::Where(list) => list.iter().any(|s| matches_selector(cx, n, s)),
            Pseudo::Has(list) => {
                let d = cx.dom;
                list.iter().any(|s| {
                    d.find(n, &|dd: &Dom, x| x != n && matches!(dd.nodes[x].kind, NodeKind::Element(_)) && {
                        let inner = MatchCtx { dom: dd, sib: cx.sib, focused: cx.focused, ui: cx.ui };
                        matches_selector(&inner, x, s)
                    })
                    .is_some()
                })
            }
            Pseudo::Root => n == cx.dom.html,
            Pseudo::Empty => cx.dom.nodes[n].children.iter().all(|&c| match &cx.dom.nodes[c].kind {
                NodeKind::Text(t) => t.is_empty(),
                NodeKind::Comment => true,
                _ => false,
            }),
            Pseudo::Link => e.tag == "a" && e.attr("href").is_some(),
            Pseudo::Checked => e.attr("checked").is_some() || e.attr("selected").is_some(),
            Pseudo::Disabled => e.attr("disabled").is_some(),
            Pseudo::Enabled => matches!(e.tag.as_str(), "input" | "button" | "select" | "textarea") && e.attr("disabled").is_none(),
            Pseudo::Required => e.attr("required").is_some(),
            Pseudo::Optional => matches!(e.tag.as_str(), "input" | "select" | "textarea") && e.attr("required").is_none(),
            Pseudo::Focus => cx.focused == Some(n),
            Pseudo::Never => false,
            Pseudo::Always => true,
            Pseudo::Hover => cx.ui.any_state || is_inclusive_ancestor(cx.dom, n, cx.ui.hover),
            Pseudo::Active => cx.ui.any_state || is_inclusive_ancestor(cx.dom, n, cx.ui.active),
            Pseudo::FocusWithin => is_inclusive_ancestor(cx.dom, n, cx.focused),
            Pseudo::Target => cx.ui.target == Some(n),
            Pseudo::TargetWithin => is_inclusive_ancestor(cx.dom, n, cx.ui.target),
            Pseudo::PlaceholderShown => is_text_control(e) && e.attr("placeholder").is_some() && control_value(cx, n, e).is_empty(),
            Pseudo::Open => matches!(e.tag.as_str(), "details" | "dialog") && e.attr("open").is_some(),
            Pseudo::Modal => e.tag == "dialog" && e.attr("open").is_some() && e.attr("data-orbit-modal").is_some(),
            Pseudo::Indeterminate => {
                (e.tag == "input" && input_type(e) == "checkbox" && e.attr("indeterminate").is_some())
                    || (e.tag == "progress" && e.attr("value").is_none())
            }
            Pseudo::ReadOnly | Pseudo::ReadWrite => {
                let rw = (is_text_control(e) && e.attr("readonly").is_none() && e.attr("disabled").is_none())
                    || e.attr("contenteditable").map(|v| v != "false").unwrap_or(false);
                rw == matches!(p, Pseudo::ReadWrite)
            }
            Pseudo::Invalid => !control_valid(cx, n, e) || (e.tag == "form" && cx.dom.find(n, &|d: &Dom, x| x != n && d.elem(x).map(|ee| !control_valid(cx, x, ee)).unwrap_or(false)).is_some()),
            Pseudo::Valid => matches!(e.tag.as_str(), "input" | "textarea" | "select" | "form" | "fieldset") && control_valid(cx, n, e),
            Pseudo::InRange | Pseudo::OutOfRange => {
                if e.tag != "input" || !matches!(input_type(e).as_str(), "number" | "range" | "date" | "time") || (e.attr("min").is_none() && e.attr("max").is_none()) {
                    false
                } else {
                    let ok = control_value(cx, n, e).trim().parse::<f64>().map(|x| in_range(e, x)).unwrap_or(true);
                    ok == matches!(p, Pseudo::InRange)
                }
            }
            Pseudo::Default => e.attr("checked").is_some() || e.attr("selected").is_some() || (e.tag == "button" && e.attr("type").map(|t| t.eq_ignore_ascii_case("submit")).unwrap_or(true) && cx.dom.nodes[n].parent.is_some()),
            Pseudo::Lang(l) => {
                let lv = lang_of(cx.dom, n);
                !l.is_empty() && (lv == *l || (lv.starts_with(l.as_str()) && lv.as_bytes().get(l.len()) == Some(&b'-')))
            }
            Pseudo::Dir(rtl) => dir_rtl(cx.dom, n) == *rtl,
        };
        if !ok {
            return false;
        }
    }
    true
}

pub fn matches_selector(cx: &MatchCtx, n: NodeId, sel: &Selector) -> bool {
    let last = sel.parts.len() - 1;
    if !compound_matches(cx, n, &sel.parts[last]) {
        return false;
    }
    match_from(cx, n, sel, last)
}

/// `n` matched parts[idx]; check the parts to its left.
fn match_from(cx: &MatchCtx, n: NodeId, sel: &Selector, idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let comb = sel.combs[idx - 1];
    let target = &sel.parts[idx - 1];
    let dom = cx.dom;
    match comb {
        Combinator::Child => {
            let Some(p) = dom.nodes[n].parent else { return false };
            compound_matches(cx, p, target) && match_from(cx, p, sel, idx - 1)
        }
        Combinator::Descendant => {
            let mut cur = dom.nodes[n].parent;
            let mut steps = 0;
            while let Some(p) = cur {
                if compound_matches(cx, p, target) && match_from(cx, p, sel, idx - 1) {
                    return true;
                }
                cur = dom.nodes[p].parent;
                steps += 1;
                if steps > 256 {
                    break;
                }
            }
            false
        }
        Combinator::Adjacent => {
            let Some(p) = prev_elem(dom, n) else { return false };
            compound_matches(cx, p, target) && match_from(cx, p, sel, idx - 1)
        }
        Combinator::Sibling => {
            let mut cur = prev_elem(dom, n);
            while let Some(p) = cur {
                if compound_matches(cx, p, target) && match_from(cx, p, sel, idx - 1) {
                    return true;
                }
                cur = prev_elem(dom, p);
            }
            false
        }
    }
}

// ───────────────────────────── media queries ─────────────────────────────

pub fn media_matches(q: &str, vw: f32, vh: f32) -> bool {
    let q = q.trim();
    if q.is_empty() {
        return true;
    }
    split_top(q, b',').iter().any(|one| media_one(one.trim(), vw, vh))
}

fn media_one(q: &str, vw: f32, vh: f32) -> bool {
    let lower = q.to_ascii_lowercase();
    let mut s = lower.as_str().trim();
    let mut negate = false;
    if let Some(r) = s.strip_prefix("not ") {
        negate = true;
        s = r.trim();
    }
    if let Some(r) = s.strip_prefix("only ") {
        s = r.trim();
    }
    let mut ok = true;
    // Split on " and " at depth 0.
    let mut parts: Vec<&str> = Vec::new();
    {
        let b = s.as_bytes();
        let mut depth = 0;
        let mut start = 0;
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ => {}
            }
            if depth == 0 && s[i..].starts_with(" and ") {
                parts.push(&s[start..i]);
                start = i + 5;
                i += 5;
                continue;
            }
            i += 1;
        }
        parts.push(&s[start..]);
    }
    for p in parts {
        let p = p.trim();
        if p.is_empty() {
            continue;
        }
        if p.starts_with('(') {
            let inner = p.trim_start_matches('(').trim_end_matches(')').trim();
            if !media_feature(inner, vw, vh) {
                ok = false;
            }
        } else {
            match p {
                "all" | "screen" => {}
                _ => ok = false,
            }
        }
    }
    ok != negate
}

fn media_len(v: &str) -> Option<f32> {
    let v = v.trim();
    if let Some(n) = v.strip_suffix("px") {
        return n.trim().parse().ok();
    }
    if let Some(n) = v.strip_suffix("rem").or_else(|| v.strip_suffix("em")) {
        return n.trim().parse::<f32>().ok().map(|x| x * 16.0);
    }
    v.parse().ok()
}

fn media_feature(f: &str, vw: f32, vh: f32) -> bool {
    if f.starts_with("not ") {
        return !media_feature(&f[4..].trim().trim_start_matches('(').trim_end_matches(')'), vw, vh);
    }
    // Range syntax: (width >= 768px), (400px <= width <= 700px)
    for op in [">=", "<=", ">", "<"] {
        if f.contains(op) && !f.contains(':') {
            let parts: Vec<&str> = f.split(|c| c == '<' || c == '>').map(|x| x.trim_start_matches('=').trim()).collect();
            let feature_val = |name: &str| if name.contains("height") { vh } else { vw };
            if parts.len() == 2 {
                let (a, b) = (parts[0], parts[1]);
                let ge = f.contains(">=");
                let le = f.contains("<=");
                let gt = f.contains('>');
                if a == "width" || a == "height" {
                    let x = feature_val(a);
                    let Some(v) = media_len(b) else { return false };
                    return if gt { if ge { x >= v } else { x > v } } else if le { x <= v } else { x < v };
                } else {
                    let x = feature_val(b);
                    let Some(v) = media_len(a) else { return false };
                    return if gt { if ge { v >= x } else { v > x } } else if le { v <= x } else { v < x };
                }
            }
            if parts.len() == 3 {
                let lo = media_len(parts[0]).unwrap_or(0.0);
                let hi = media_len(parts[2]).unwrap_or(1e9);
                let x = feature_val(parts[1]);
                return x >= lo && x <= hi;
            }
            return false;
        }
    }
    let (name, val) = match f.find(':') {
        Some(p) => (f[..p].trim(), f[p + 1..].trim()),
        None => (f, ""),
    };
    match name {
        "min-width" => media_len(val).map(|v| vw >= v).unwrap_or(false),
        "max-width" => media_len(val).map(|v| vw <= v).unwrap_or(false),
        "min-height" => media_len(val).map(|v| vh >= v).unwrap_or(false),
        "max-height" => media_len(val).map(|v| vh <= v).unwrap_or(false),
        "min-device-width" => media_len(val).map(|v| vw >= v).unwrap_or(false),
        "max-device-width" => media_len(val).map(|v| vw <= v).unwrap_or(false),
        "width" => media_len(val).map(|v| (vw - v).abs() < 0.5).unwrap_or(true),
        "orientation" => (val == "landscape") == (vw >= vh),
        "prefers-color-scheme" => val == "light",
        "prefers-reduced-motion" => val == "no-preference",
        "prefers-contrast" => val == "no-preference",
        "hover" | "any-hover" => val.is_empty() || val == "hover",
        "pointer" | "any-pointer" => val.is_empty() || val == "fine",
        "color" | "grid" => true,
        "min-resolution" | "-webkit-min-device-pixel-ratio" | "min--moz-device-pixel-ratio" => {
            let v: f32 = val.trim_end_matches("dppx").trim_end_matches('x').trim_end_matches("dpi").parse().unwrap_or(2.0);
            if val.ends_with("dpi") { v <= 96.0 } else { v <= 1.0 }
        }
        "max-resolution" | "-webkit-max-device-pixel-ratio" => true,
        "display-mode" => val == "browser",
        "forced-colors" => val == "none",
        "scripting" => val == "enabled",
        "update" => val == "fast",
        _ => false,
    }
}

// ───────────────────────────── colors ─────────────────────────────

static NAMED: &[(&str, u32)] = &[
    ("aliceblue", 0xf0f8ff), ("antiquewhite", 0xfaebd7), ("aqua", 0x00ffff), ("aquamarine", 0x7fffd4),
    ("azure", 0xf0ffff), ("beige", 0xf5f5dc), ("bisque", 0xffe4c4), ("black", 0x000000),
    ("blanchedalmond", 0xffebcd), ("blue", 0x0000ff), ("blueviolet", 0x8a2be2), ("brown", 0xa52a2a),
    ("burlywood", 0xdeb887), ("cadetblue", 0x5f9ea0), ("chartreuse", 0x7fff00), ("chocolate", 0xd2691e),
    ("coral", 0xff7f50), ("cornflowerblue", 0x6495ed), ("cornsilk", 0xfff8dc), ("crimson", 0xdc143c),
    ("cyan", 0x00ffff), ("darkblue", 0x00008b), ("darkcyan", 0x008b8b), ("darkgoldenrod", 0xb8860b),
    ("darkgray", 0xa9a9a9), ("darkgreen", 0x006400), ("darkgrey", 0xa9a9a9), ("darkkhaki", 0xbdb76b),
    ("darkmagenta", 0x8b008b), ("darkolivegreen", 0x556b2f), ("darkorange", 0xff8c00), ("darkorchid", 0x9932cc),
    ("darkred", 0x8b0000), ("darksalmon", 0xe9967a), ("darkseagreen", 0x8fbc8f), ("darkslateblue", 0x483d8b),
    ("darkslategray", 0x2f4f4f), ("darkslategrey", 0x2f4f4f), ("darkturquoise", 0x00ced1), ("darkviolet", 0x9400d3),
    ("deeppink", 0xff1493), ("deepskyblue", 0x00bfff), ("dimgray", 0x696969), ("dimgrey", 0x696969),
    ("dodgerblue", 0x1e90ff), ("firebrick", 0xb22222), ("floralwhite", 0xfffaf0), ("forestgreen", 0x228b22),
    ("fuchsia", 0xff00ff), ("gainsboro", 0xdcdcdc), ("ghostwhite", 0xf8f8ff), ("gold", 0xffd700),
    ("goldenrod", 0xdaa520), ("gray", 0x808080), ("green", 0x008000), ("greenyellow", 0xadff2f),
    ("grey", 0x808080), ("honeydew", 0xf0fff0), ("hotpink", 0xff69b4), ("indianred", 0xcd5c5c),
    ("indigo", 0x4b0082), ("ivory", 0xfffff0), ("khaki", 0xf0e68c), ("lavender", 0xe6e6fa),
    ("lavenderblush", 0xfff0f5), ("lawngreen", 0x7cfc00), ("lemonchiffon", 0xfffacd), ("lightblue", 0xadd8e6),
    ("lightcoral", 0xf08080), ("lightcyan", 0xe0ffff), ("lightgoldenrodyellow", 0xfafad2), ("lightgray", 0xd3d3d3),
    ("lightgreen", 0x90ee90), ("lightgrey", 0xd3d3d3), ("lightpink", 0xffb6c1), ("lightsalmon", 0xffa07a),
    ("lightseagreen", 0x20b2aa), ("lightskyblue", 0x87cefa), ("lightslategray", 0x778899), ("lightslategrey", 0x778899),
    ("lightsteelblue", 0xb0c4de), ("lightyellow", 0xffffe0), ("lime", 0x00ff00), ("limegreen", 0x32cd32),
    ("linen", 0xfaf0e6), ("magenta", 0xff00ff), ("maroon", 0x800000), ("mediumaquamarine", 0x66cdaa),
    ("mediumblue", 0x0000cd), ("mediumorchid", 0xba55d3), ("mediumpurple", 0x9370db), ("mediumseagreen", 0x3cb371),
    ("mediumslateblue", 0x7b68ee), ("mediumspringgreen", 0x00fa9a), ("mediumturquoise", 0x48d1cc), ("mediumvioletred", 0xc71585),
    ("midnightblue", 0x191970), ("mintcream", 0xf5fffa), ("mistyrose", 0xffe4e1), ("moccasin", 0xffe4b5),
    ("navajowhite", 0xffdead), ("navy", 0x000080), ("oldlace", 0xfdf5e6), ("olive", 0x808000),
    ("olivedrab", 0x6b8e23), ("orange", 0xffa500), ("orangered", 0xff4500), ("orchid", 0xda70d6),
    ("palegoldenrod", 0xeee8aa), ("palegreen", 0x98fb98), ("paleturquoise", 0xafeeee), ("palevioletred", 0xdb7093),
    ("papayawhip", 0xffefd5), ("peachpuff", 0xffdab9), ("peru", 0xcd853f), ("pink", 0xffc0cb),
    ("plum", 0xdda0dd), ("powderblue", 0xb0e0e6), ("purple", 0x800080), ("rebeccapurple", 0x663399),
    ("red", 0xff0000), ("rosybrown", 0xbc8f8f), ("royalblue", 0x4169e1), ("saddlebrown", 0x8b4513),
    ("salmon", 0xfa8072), ("sandybrown", 0xf4a460), ("seagreen", 0x2e8b57), ("seashell", 0xfff5ee),
    ("sienna", 0xa0522d), ("silver", 0xc0c0c0), ("skyblue", 0x87ceeb), ("slateblue", 0x6a5acd),
    ("slategray", 0x708090), ("slategrey", 0x708090), ("snow", 0xfffafa), ("springgreen", 0x00ff7f),
    ("steelblue", 0x4682b4), ("tan", 0xd2b48c), ("teal", 0x008080), ("thistle", 0xd8bfd8),
    ("tomato", 0xff6347), ("turquoise", 0x40e0d0), ("violet", 0xee82ee), ("wheat", 0xf5deb3),
    ("white", 0xffffff), ("whitesmoke", 0xf5f5f5), ("yellow", 0xffff00), ("yellowgreen", 0x9acd32),
    // System colors (Chrome light theme)
    ("canvas", 0xffffff), ("canvastext", 0x000000), ("linktext", 0x0000ee), ("visitedtext", 0x551a8b),
    ("buttonface", 0xefefef), ("buttontext", 0x000000), ("buttonborder", 0x767676), ("field", 0xffffff),
    ("fieldtext", 0x000000), ("graytext", 0x6d6d6d), ("highlight", 0x0078d7), ("highlighttext", 0xffffff),
    ("mark", 0xffff00), ("marktext", 0x000000), ("activetext", 0xff0000), ("accentcolor", 0x0075ff),
];

fn clamp_u8(v: f32) -> u8 {
    if v <= 0.0 {
        0
    } else if v >= 255.0 {
        255
    } else {
        (v + 0.5) as u8
    }
}

fn parse_num_pct(s: &str, full: f32) -> Option<f32> {
    let s = s.trim();
    if let Some(p) = s.strip_suffix('%') {
        return p.trim().parse::<f32>().ok().map(|v| v / 100.0 * full);
    }
    if s == "none" {
        return Some(0.0);
    }
    s.parse::<f32>().ok()
}

fn parse_alpha(s: &str) -> Option<f32> {
    let s = s.trim();
    if let Some(p) = s.strip_suffix('%') {
        return p.trim().parse::<f32>().ok().map(|v| v / 100.0);
    }
    s.parse::<f32>().ok()
}

fn func_args(inner: &str) -> (Vec<&str>, Option<&str>) {
    // Accepts both "r, g, b, a" and "r g b / a".
    let (main, alpha) = match inner.find('/') {
        Some(p) => (&inner[..p], Some(inner[p + 1..].trim())),
        None => (inner, None),
    };
    let parts: Vec<&str> = if main.contains(',') {
        main.split(',').map(|x| x.trim()).filter(|x| !x.is_empty()).collect()
    } else {
        main.split_whitespace().collect()
    };
    (parts, alpha)
}

fn hue_to_rgb(p: f32, q: f32, mut t: f32) -> f32 {
    if t < 0.0 {
        t += 1.0;
    }
    if t > 1.0 {
        t -= 1.0;
    }
    if t < 1.0 / 6.0 {
        return p + (q - p) * 6.0 * t;
    }
    if t < 0.5 {
        return q;
    }
    if t < 2.0 / 3.0 {
        return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
    }
    p
}

pub fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (u8, u8, u8) {
    let mut h = h % 360.0;
    if h < 0.0 {
        h += 360.0;
    }
    let h = h / 360.0;
    if s <= 0.0 {
        let v = clamp_u8(l * 255.0);
        return (v, v, v);
    }
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    (
        clamp_u8(hue_to_rgb(p, q, h + 1.0 / 3.0) * 255.0),
        clamp_u8(hue_to_rgb(p, q, h) * 255.0),
        clamp_u8(hue_to_rgb(p, q, h - 1.0 / 3.0) * 255.0),
    )
}

/// Parses a CSS color. `transparent` → alpha 0. Returns None for `currentcolor` (caller handles).
pub fn parse_color(v: &str) -> Option<Color> {
    let s = v.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        let h: Vec<u8> = hex.bytes().collect();
        let d = |c: u8| -> Option<u8> { (c as char).to_digit(16).map(|x| x as u8) };
        return match h.len() {
            3 | 4 => {
                let r = d(h[0])?;
                let g = d(h[1])?;
                let b = d(h[2])?;
                let a = if h.len() == 4 { d(h[3])? * 17 } else { 255 };
                Some(Color::rgba(r * 17, g * 17, b * 17, a))
            }
            6 | 8 => {
                let r = d(h[0])? * 16 + d(h[1])?;
                let g = d(h[2])? * 16 + d(h[3])?;
                let b = d(h[4])? * 16 + d(h[5])?;
                let a = if h.len() == 8 { d(h[6])? * 16 + d(h[7])? } else { 255 };
                Some(Color::rgba(r, g, b, a))
            }
            _ => None,
        };
    }
    let lower = s.to_ascii_lowercase();
    if lower == "transparent" {
        return Some(Color::rgba(0, 0, 0, 0));
    }
    if let Some(open) = lower.find('(') {
        let fname = &lower[..open];
        let inner = lower[open + 1..].trim_end_matches(')');
        let (parts, alpha_sep) = func_args(inner);
        match fname {
            "rgb" | "rgba" => {
                if parts.len() < 3 {
                    return None;
                }
                let r = parse_num_pct(parts[0], 255.0)?;
                let g = parse_num_pct(parts[1], 255.0)?;
                let b = parse_num_pct(parts[2], 255.0)?;
                let a = alpha_sep.and_then(parse_alpha).or_else(|| parts.get(3).and_then(|x| parse_alpha(x))).unwrap_or(1.0);
                return Some(Color::rgba(clamp_u8(r), clamp_u8(g), clamp_u8(b), clamp_u8(a * 255.0)));
            }
            "hsl" | "hsla" => {
                if parts.len() < 3 {
                    return None;
                }
                let h: f32 = parts[0].trim_end_matches("deg").parse().ok()?;
                let sat = parse_num_pct(parts[1], 1.0)?;
                let l = parse_num_pct(parts[2], 1.0)?;
                let sat = if parts[1].ends_with('%') { sat } else { sat / 100.0 };
                let l = if parts[2].ends_with('%') { l } else { l / 100.0 };
                let a = alpha_sep.and_then(parse_alpha).or_else(|| parts.get(3).and_then(|x| parse_alpha(x))).unwrap_or(1.0);
                let (r, g, b) = hsl_to_rgb(h, sat, l);
                return Some(Color::rgba(r, g, b, clamp_u8(a * 255.0)));
            }
            "light-dark" => {
                let args = split_top(inner, b',');
                return args.first().and_then(|a| parse_color(a.trim()));
            }
            "color-mix" => return color_mix(inner),
            "oklab" | "oklch" | "lab" | "lch" | "hwb" | "color" => {
                let a = alpha_sep.and_then(parse_alpha).unwrap_or(1.0);
                let (r, g, b) = wide_gamut_rgb(fname, &parts)?;
                return Some(Color::rgba(clamp_u8((r * 255.0) as f32), clamp_u8((g * 255.0) as f32), clamp_u8((b * 255.0) as f32), clamp_u8(a * 255.0)));
            }
            _ => return None,
        }
    }
    NAMED
        .iter()
        .find(|(n, _)| *n == lower)
        .map(|(_, v)| Color::rgb((v >> 16) as u8, (v >> 8) as u8, *v as u8))
}

// ───────────────────────────── modern color spaces ─────────────────────────────

fn powf(x: f64, y: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    crate::javakit_rt::exp(crate::javakit_rt::ln(x) * y)
}

fn srgb_encode(c: f64) -> f64 {
    let a = c.abs();
    let v = if a <= 0.003_130_8 { 12.92 * a } else { 1.055 * powf(a, 1.0 / 2.4) - 0.055 };
    if c < 0.0 { -v } else { v }
}

fn srgb_decode(c: f64) -> f64 {
    let a = c.abs();
    let v = if a <= 0.040_45 { a / 12.92 } else { powf((a + 0.055) / 1.055, 2.4) };
    if c < 0.0 { -v } else { v }
}

/// Angle in degrees from `120`, `120deg`, `0.5turn`, `2rad`, `100grad`.
fn parse_hue(s: &str) -> Option<f64> {
    let s = s.trim();
    if s == "none" {
        return Some(0.0);
    }
    let (num, mul) = if let Some(v) = s.strip_suffix("deg") {
        (v, 1.0)
    } else if let Some(v) = s.strip_suffix("grad") {
        (v, 0.9)
    } else if let Some(v) = s.strip_suffix("rad") {
        (v, 180.0 / core::f64::consts::PI)
    } else if let Some(v) = s.strip_suffix("turn") {
        (v, 360.0)
    } else {
        (s, 1.0)
    };
    num.trim().parse::<f64>().ok().map(|v| v * mul)
}

/// Number or percentage; `pct_full` is what 100% means.
fn num_or_pct(s: &str, pct_full: f64) -> Option<f64> {
    let s = s.trim();
    if s == "none" {
        return Some(0.0);
    }
    if let Some(p) = s.strip_suffix('%') {
        return p.trim().parse::<f64>().ok().map(|v| v / 100.0 * pct_full);
    }
    s.parse::<f64>().ok()
}

fn oklab_to_linear(l: f64, a: f64, b: f64) -> (f64, f64, f64) {
    let l_ = l + 0.396_337_777_4 * a + 0.215_803_757_3 * b;
    let m_ = l - 0.105_561_345_8 * a - 0.063_854_172_8 * b;
    let s_ = l - 0.089_484_177_5 * a - 1.291_485_548 * b;
    let (l3, m3, s3) = (l_ * l_ * l_, m_ * m_ * m_, s_ * s_ * s_);
    (
        4.076_741_662_1 * l3 - 3.307_711_591_3 * m3 + 0.230_969_929_2 * s3,
        -1.268_438_004_6 * l3 + 2.609_757_401_1 * m3 - 0.341_319_396_5 * s3,
        -0.004_196_086_3 * l3 - 0.703_418_614_7 * m3 + 1.707_614_701 * s3,
    )
}

fn linear_to_oklab(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let l = 0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b;
    let m = 0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b;
    let s = 0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b;
    let (l_, m_, s_) = (crate::javakit_rt::cbrt(l), crate::javakit_rt::cbrt(m), crate::javakit_rt::cbrt(s));
    (
        0.210_454_255_3 * l_ + 0.793_617_785 * m_ - 0.004_072_046_8 * s_,
        1.977_998_495_1 * l_ - 2.428_592_205 * m_ + 0.450_593_709_9 * s_,
        0.025_904_037_1 * l_ + 0.782_771_766_2 * m_ - 0.808_675_766 * s_,
    )
}

/// CIE Lab (D50) → linear sRGB (D65, Bradford adapted).
fn lab_to_linear(l: f64, a: f64, b: f64) -> (f64, f64, f64) {
    let k = 24389.0 / 27.0;
    let e = 216.0 / 24389.0;
    let fy = (l + 16.0) / 116.0;
    let fx = fy + a / 500.0;
    let fz = fy - b / 200.0;
    let x = if fx * fx * fx > e { fx * fx * fx } else { (116.0 * fx - 16.0) / k };
    let y = if l > k * e { fy * fy * fy } else { l / k };
    let z = if fz * fz * fz > e { fz * fz * fz } else { (116.0 * fz - 16.0) / k };
    let (x, y, z) = (x * 0.964_22, y, z * 0.825_21);
    (
        3.134_136 * x - 1.617_386 * y - 0.490_662 * z,
        -0.978_795 * x + 1.916_254 * y + 0.033_443 * z,
        0.071_955 * x - 0.228_977 * y + 1.405_386 * z,
    )
}

fn hue_cos_sin(h: f64) -> (f64, f64) {
    let r = h * core::f64::consts::PI / 180.0;
    (crate::javakit_rt::cos(r), crate::javakit_rt::sin(r))
}

/// Gamma-encoded sRGB (0..1, clamped) for the modern color functions.
fn wide_gamut_rgb(fname: &str, parts: &[&str]) -> Option<(f64, f64, f64)> {
    let lin = |c: (f64, f64, f64)| (srgb_encode(c.0), srgb_encode(c.1), srgb_encode(c.2));
    let rgb = match fname {
        "oklab" => {
            if parts.len() < 3 {
                return None;
            }
            let l = num_or_pct(parts[0], 1.0)?;
            lin(oklab_to_linear(l, num_or_pct(parts[1], 0.4)?, num_or_pct(parts[2], 0.4)?))
        }
        "oklch" => {
            if parts.len() < 3 {
                return None;
            }
            let l = num_or_pct(parts[0], 1.0)?;
            let c = num_or_pct(parts[1], 0.4)?;
            let (hc, hs) = hue_cos_sin(parse_hue(parts[2])?);
            lin(oklab_to_linear(l, c * hc, c * hs))
        }
        "lab" => {
            if parts.len() < 3 {
                return None;
            }
            let l = num_or_pct(parts[0], 100.0)?;
            lin(lab_to_linear(l, num_or_pct(parts[1], 125.0)?, num_or_pct(parts[2], 125.0)?))
        }
        "lch" => {
            if parts.len() < 3 {
                return None;
            }
            let l = num_or_pct(parts[0], 100.0)?;
            let c = num_or_pct(parts[1], 150.0)?;
            let (hc, hs) = hue_cos_sin(parse_hue(parts[2])?);
            lin(lab_to_linear(l, c * hc, c * hs))
        }
        "hwb" => {
            if parts.len() < 3 {
                return None;
            }
            let h = parse_hue(parts[0])?;
            let mut w = num_or_pct(parts[1], 1.0)?;
            let mut bl = num_or_pct(parts[2], 1.0)?;
            if !parts[1].ends_with('%') && w > 1.0 {
                w /= 100.0;
            }
            if !parts[2].ends_with('%') && bl > 1.0 {
                bl /= 100.0;
            }
            if w + bl >= 1.0 {
                let g = w / (w + bl);
                (g, g, g)
            } else {
                let (r, g, b) = hsl_to_rgb(h as f32, 1.0, 0.5);
                let f = |c: u8| c as f64 / 255.0 * (1.0 - w - bl) + w;
                (f(r), f(g), f(b))
            }
        }
        _ => {
            // color(<space> c1 c2 c3)
            if parts.len() < 4 {
                return None;
            }
            let c = |i: usize| num_or_pct(parts[i], 1.0);
            let (a, b, d) = (c(1)?, c(2)?, c(3)?);
            match parts[0] {
                "srgb-linear" => lin((a, b, d)),
                "display-p3" => {
                    let (a, b, d) = (srgb_decode(a), srgb_decode(b), srgb_decode(d));
                    lin((
                        1.224_940_2 * a - 0.224_940_2 * b,
                        -0.042_056_9 * a + 1.042_056_9 * b,
                        -0.019_637_6 * a - 0.078_636_1 * b + 1.098_273_7 * d,
                    ))
                }
                "xyz" | "xyz-d65" => lin((
                    3.240_970 * a - 1.537_383 * b - 0.498_611 * d,
                    -0.969_244 * a + 1.875_968 * b + 0.041_555 * d,
                    0.055_630 * a - 0.203_977 * b + 1.056_972 * d,
                )),
                _ => (a, b, d),
            }
        }
    };
    let cl = |v: f64| if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
    Some((cl(rgb.0), cl(rgb.1), cl(rgb.2)))
}

/// `color-mix(in <space>, A [p%], B [q%])`, interpolated in sRGB, linear sRGB or Oklab.
fn color_mix(inner: &str) -> Option<Color> {
    let args = split_top(inner, b',');
    if args.len() < 3 {
        return None;
    }
    let space = args[0].trim().trim_start_matches("in").trim();
    let space = space.split_whitespace().next().unwrap_or("srgb");
    let item = |a: &str| -> Option<(Color, Option<f64>)> {
        let a = a.trim();
        // percentage may be before or after the color
        let toks: Vec<&str> = a.rsplitn(2, ' ').collect();
        if toks.len() == 2 && toks[0].ends_with('%') {
            return Some((parse_color(toks[1].trim())?, toks[0].trim_end_matches('%').parse::<f64>().ok().map(|v| v / 100.0)));
        }
        let toks: Vec<&str> = a.splitn(2, ' ').collect();
        if toks.len() == 2 && toks[0].ends_with('%') {
            return Some((parse_color(toks[1].trim())?, toks[0].trim_end_matches('%').parse::<f64>().ok().map(|v| v / 100.0)));
        }
        Some((parse_color(a)?, None))
    };
    let (c1, p1) = item(args[1])?;
    let (c2, p2) = item(args[2])?;
    let (mut p1, mut p2) = match (p1, p2) {
        (Some(a), Some(b)) => (a, b),
        (Some(a), None) => (a, 1.0 - a),
        (None, Some(b)) => (1.0 - b, b),
        (None, None) => (0.5, 0.5),
    };
    let sum = p1 + p2;
    if sum <= 0.0 {
        return None;
    }
    let alpha_mul = if sum < 1.0 { sum } else { 1.0 };
    p1 /= sum;
    p2 /= sum;
    let a1 = c1.a as f64 / 255.0;
    let a2 = c2.a as f64 / 255.0;
    let alpha = a1 * p1 + a2 * p2;
    let ch = |c: Color| (c.r as f64 / 255.0, c.g as f64 / 255.0, c.b as f64 / 255.0);
    let (x1, x2) = (ch(c1), ch(c2));
    let conv = |c: (f64, f64, f64)| -> (f64, f64, f64) {
        match space {
            "srgb-linear" => (srgb_decode(c.0), srgb_decode(c.1), srgb_decode(c.2)),
            "oklab" | "oklch" | "lab" | "lch" | "xyz" | "xyz-d65" | "xyz-d50" => linear_to_oklab(srgb_decode(c.0), srgb_decode(c.1), srgb_decode(c.2)),
            _ => c,
        }
    };
    let back = |c: (f64, f64, f64)| -> (f64, f64, f64) {
        match space {
            "srgb-linear" => (srgb_encode(c.0), srgb_encode(c.1), srgb_encode(c.2)),
            "oklab" | "oklch" | "lab" | "lch" | "xyz" | "xyz-d65" | "xyz-d50" => {
                let l = oklab_to_linear(c.0, c.1, c.2);
                (srgb_encode(l.0), srgb_encode(l.1), srgb_encode(l.2))
            }
            _ => c,
        }
    };
    let (y1, y2) = (conv(x1), conv(x2));
    // premultiplied interpolation
    let mix = |u: f64, v: f64| if alpha > 0.0 { (u * a1 * p1 + v * a2 * p2) / alpha } else { u * p1 + v * p2 };
    let r = back((mix(y1.0, y2.0), mix(y1.1, y2.1), mix(y1.2, y2.2)));
    let f = |v: f64| clamp_u8((v.clamp(0.0, 1.0) * 255.0) as f32);
    Some(Color::rgba(f(r.0), f(r.1), f(r.2), clamp_u8((alpha * alpha_mul * 255.0) as f32)))
}

/// Heuristic boxed selector used by Pseudo lists (kept for API completeness).
pub type BoxedSelector = Box<Selector>;
