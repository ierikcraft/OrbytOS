//! DOM tree and a forgiving HTML parser (tokenizer + tree builder with the implicit-close
//! rules browsers apply), so real-world markup produces the same tree shape Chrome builds.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub type NodeId = usize;

pub const MAX_NODES: usize = 60_000;

#[derive(Clone, Debug)]
pub struct ElementData {
    pub tag: String,
    pub attrs: Vec<(String, String)>,
    pub classes: Vec<String>,
}

impl ElementData {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn id(&self) -> Option<&str> {
        self.attr("id").filter(|s| !s.is_empty())
    }

    pub fn has_class(&self, c: &str) -> bool {
        self.classes.iter().any(|x| x == c)
    }

    pub fn set_attr(&mut self, name: &str, value: &str) {
        let name = name.to_ascii_lowercase();
        if let Some(slot) = self.attrs.iter_mut().find(|(k, _)| *k == name) {
            slot.1 = String::from(value);
        } else {
            self.attrs.push((name.clone(), String::from(value)));
        }
        if name == "class" {
            self.classes = split_classes(value);
        }
    }

    pub fn remove_attr(&mut self, name: &str) {
        self.attrs.retain(|(k, _)| k != name);
        if name == "class" {
            self.classes.clear();
        }
    }

    pub fn sync_class_attr(&mut self) {
        let joined = self.classes.join(" ");
        if let Some(slot) = self.attrs.iter_mut().find(|(k, _)| k == "class") {
            slot.1 = joined;
        } else {
            self.attrs.push((String::from("class"), joined));
        }
    }
}

pub fn split_classes(v: &str) -> Vec<String> {
    v.split_ascii_whitespace().map(String::from).collect()
}

#[derive(Clone, Debug)]
pub enum NodeKind {
    Document,
    Element(ElementData),
    Text(String),
    Comment,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub kind: NodeKind,
}

#[derive(Clone, Debug)]
pub struct Dom {
    pub nodes: Vec<Node>,
    pub html: NodeId,
    pub head: NodeId,
    pub body: NodeId,
}

impl Dom {
    pub fn new() -> Self {
        let mut d = Dom { nodes: Vec::new(), html: 0, head: 0, body: 0 };
        d.nodes.push(Node { parent: None, children: Vec::new(), kind: NodeKind::Document });
        let html = d.create_element("html", Vec::new());
        d.append(0, html);
        let head = d.create_element("head", Vec::new());
        d.append(html, head);
        let body = d.create_element("body", Vec::new());
        d.append(html, body);
        d.html = html;
        d.head = head;
        d.body = body;
        d
    }

    pub fn create_element(&mut self, tag: &str, attrs: Vec<(String, String)>) -> NodeId {
        let classes = attrs
            .iter()
            .find(|(k, _)| k == "class")
            .map(|(_, v)| split_classes(v))
            .unwrap_or_default();
        self.nodes.push(Node {
            parent: None,
            children: Vec::new(),
            kind: NodeKind::Element(ElementData { tag: tag.to_ascii_lowercase(), attrs, classes }),
        });
        self.nodes.len() - 1
    }

    pub fn create_text(&mut self, text: &str) -> NodeId {
        self.nodes.push(Node { parent: None, children: Vec::new(), kind: NodeKind::Text(String::from(text)) });
        self.nodes.len() - 1
    }

    pub fn append(&mut self, parent: NodeId, child: NodeId) {
        self.detach(child);
        self.nodes[child].parent = Some(parent);
        self.nodes[parent].children.push(child);
    }

    pub fn insert_before(&mut self, parent: NodeId, child: NodeId, before: Option<NodeId>) {
        self.detach(child);
        self.nodes[child].parent = Some(parent);
        let pos = before
            .and_then(|b| self.nodes[parent].children.iter().position(|&c| c == b))
            .unwrap_or(self.nodes[parent].children.len());
        self.nodes[parent].children.insert(pos, child);
    }

    pub fn detach(&mut self, child: NodeId) {
        if let Some(p) = self.nodes[child].parent.take() {
            self.nodes[p].children.retain(|&c| c != child);
        }
    }

    pub fn elem(&self, n: NodeId) -> Option<&ElementData> {
        match &self.nodes.get(n)?.kind {
            NodeKind::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn elem_mut(&mut self, n: NodeId) -> Option<&mut ElementData> {
        match &mut self.nodes.get_mut(n)?.kind {
            NodeKind::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn tag(&self, n: NodeId) -> &str {
        self.elem(n).map(|e| e.tag.as_str()).unwrap_or("")
    }

    pub fn attr(&self, n: NodeId, name: &str) -> Option<&str> {
        self.elem(n).and_then(|e| e.attr(name))
    }

    pub fn is_attached(&self, mut n: NodeId) -> bool {
        loop {
            if n == 0 {
                return true;
            }
            match self.nodes.get(n).and_then(|x| x.parent) {
                Some(p) => n = p,
                None => return false,
            }
        }
    }

    pub fn text_content(&self, n: NodeId) -> String {
        let mut out = String::new();
        // The element's own raw text (script/style) is returned; nested ones are skipped.
        for &c in &self.nodes[n].children {
            self.collect_text(c, &mut out);
        }
        if let NodeKind::Text(t) = &self.nodes[n].kind {
            out.push_str(t);
        }
        out
    }

    fn collect_text(&self, n: NodeId, out: &mut String) {
        if orbyt_kernel::stackguard::engine_low() {
            return;
        }
        match &self.nodes[n].kind {
            NodeKind::Text(t) => out.push_str(t),
            NodeKind::Element(e) if e.tag == "script" || e.tag == "style" => {}
            _ => {
                for &c in &self.nodes[n].children {
                    self.collect_text(c, out);
                }
            }
        }
    }

    pub fn set_text_content(&mut self, n: NodeId, text: &str) {
        let kids = core::mem::take(&mut self.nodes[n].children);
        for k in kids {
            self.nodes[k].parent = None;
        }
        if !text.is_empty() {
            let t = self.create_text(text);
            self.append(n, t);
        }
    }

    /// Replaces the children of `n` with the parsed fragment.
    pub fn set_inner_html(&mut self, n: NodeId, html: &str) {
        let kids = core::mem::take(&mut self.nodes[n].children);
        for k in kids {
            self.nodes[k].parent = None;
        }
        parse_into(self, n, html);
    }

    pub fn inner_html(&self, n: NodeId) -> String {
        let mut out = String::new();
        for &c in &self.nodes[n].children {
            self.serialize(c, &mut out);
        }
        out
    }

    pub fn serialize(&self, n: NodeId, out: &mut String) {
        if orbyt_kernel::stackguard::engine_low() {
            return;
        }
        match &self.nodes[n].kind {
            NodeKind::Text(t) => {
                for ch in t.chars() {
                    match ch {
                        '<' => out.push_str("&lt;"),
                        '>' => out.push_str("&gt;"),
                        '&' => out.push_str("&amp;"),
                        _ => out.push(ch),
                    }
                }
            }
            NodeKind::Element(e) => {
                out.push('<');
                out.push_str(&e.tag);
                for (k, v) in &e.attrs {
                    out.push(' ');
                    out.push_str(k);
                    out.push_str("=\"");
                    out.push_str(&v.replace('"', "&quot;"));
                    out.push('"');
                }
                out.push('>');
                if is_void(&e.tag) {
                    return;
                }
                for &c in &self.nodes[n].children {
                    self.serialize(c, out);
                }
                out.push_str("</");
                out.push_str(&e.tag);
                out.push('>');
            }
            NodeKind::Comment => {}
            NodeKind::Document => {
                for &c in &self.nodes[n].children {
                    self.serialize(c, out);
                }
            }
        }
    }

    pub fn find_by_id(&self, id: &str) -> Option<NodeId> {
        self.find(self.html, &|d: &Dom, n| d.elem(n).and_then(|e| e.id()) == Some(id))
    }

    pub fn find(&self, root: NodeId, pred: &dyn Fn(&Dom, NodeId) -> bool) -> Option<NodeId> {
        let mut stack = alloc::vec![root];
        while let Some(n) = stack.pop() {
            if pred(self, n) {
                return Some(n);
            }
            for &c in self.nodes[n].children.iter().rev() {
                stack.push(c);
            }
        }
        None
    }

    pub fn find_all(&self, root: NodeId, pred: &dyn Fn(&Dom, NodeId) -> bool) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = alloc::vec![root];
        while let Some(n) = stack.pop() {
            if n != root && pred(self, n) {
                out.push(n);
            }
            for &c in self.nodes[n].children.iter().rev() {
                stack.push(c);
            }
        }
        out
    }

    pub fn ancestors_inclusive(&self, n: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut cur = Some(n);
        while let Some(c) = cur {
            out.push(c);
            cur = self.nodes[c].parent;
        }
        out
    }

    pub fn element_children(&self, n: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.nodes[n].children.iter().copied().filter(move |&c| matches!(self.nodes[c].kind, NodeKind::Element(_)))
    }

    pub fn title(&self) -> String {
        if let Some(t) = self.find(self.head, &|d: &Dom, n| d.tag(n) == "title") {
            return collapse_ws(&self.text_content(t));
        }
        if let Some(t) = self.find(self.html, &|d: &Dom, n| d.tag(n) == "title") {
            return collapse_ws(&self.text_content(t));
        }
        String::new()
    }
}

pub fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = true;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

pub fn is_void(tag: &str) -> bool {
    matches!(
        tag,
        "area" | "base" | "br" | "col" | "embed" | "hr" | "img" | "input" | "link" | "meta" | "param" | "source"
            | "track" | "wbr" | "keygen"
    )
}

fn is_raw_text(tag: &str) -> bool {
    matches!(tag, "script" | "style" | "textarea" | "title" | "xmp" | "noscript" | "iframe" | "noembed" | "noframes" | "plaintext")
}

fn closes_p(tag: &str) -> bool {
    matches!(
        tag,
        "address" | "article" | "aside" | "blockquote" | "center" | "details" | "dialog" | "dir" | "div" | "dl"
            | "fieldset" | "figcaption" | "figure" | "footer" | "form" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
            | "header" | "hgroup" | "hr" | "main" | "menu" | "nav" | "ol" | "p" | "pre" | "section" | "summary"
            | "table" | "ul" | "li" | "dd" | "dt" | "listing"
    )
}

fn is_head_tag(tag: &str) -> bool {
    matches!(tag, "title" | "meta" | "link" | "style" | "script" | "base" | "noscript" | "template")
}

// ───────────────────────────── entities ─────────────────────────────

static ENTITIES: &[(&str, &str)] = &[
    ("amp", "&"), ("lt", "<"), ("gt", ">"), ("quot", "\""), ("apos", "'"), ("nbsp", "\u{a0}"),
    ("copy", "©"), ("reg", "®"), ("trade", "™"), ("hellip", "…"), ("mdash", "—"), ("ndash", "–"),
    ("lsquo", "‘"), ("rsquo", "’"), ("ldquo", "“"), ("rdquo", "”"), ("sbquo", "‚"), ("bdquo", "„"),
    ("laquo", "«"), ("raquo", "»"), ("lsaquo", "‹"), ("rsaquo", "›"), ("bull", "•"), ("middot", "·"),
    ("deg", "°"), ("plusmn", "±"), ("times", "×"), ("divide", "÷"), ("minus", "−"), ("euro", "€"),
    ("pound", "£"), ("yen", "¥"), ("cent", "¢"), ("sect", "§"), ("para", "¶"), ("iexcl", "¡"),
    ("iquest", "¿"), ("ordf", "ª"), ("ordm", "º"), ("sup1", "¹"), ("sup2", "²"), ("sup3", "³"),
    ("frac12", "½"), ("frac14", "¼"), ("frac34", "¾"), ("micro", "µ"), ("larr", "←"), ("rarr", "→"),
    ("uarr", "↑"), ("darr", "↓"), ("harr", "↔"), ("crarr", "↵"), ("dagger", "†"), ("Dagger", "‡"),
    ("permil", "‰"), ("prime", "′"), ("Prime", "″"), ("star", "☆"), ("check", "✓"), ("thinsp", "\u{2009}"),
    ("ensp", " "), ("emsp", " "), ("zwj", ""), ("zwnj", ""), ("shy", "\u{ad}"), ("acute", "´"),
    ("uml", "¨"), ("cedil", "¸"), ("macr", "¯"), ("not", "¬"), ("brvbar", "¦"), ("curren", "¤"),
    ("aacute", "á"), ("eacute", "é"), ("iacute", "í"), ("oacute", "ó"), ("uacute", "ú"), ("yacute", "ý"),
    ("Aacute", "Á"), ("Eacute", "É"), ("Iacute", "Í"), ("Oacute", "Ó"), ("Uacute", "Ú"), ("Yacute", "Ý"),
    ("agrave", "à"), ("egrave", "è"), ("igrave", "ì"), ("ograve", "ò"), ("ugrave", "ù"),
    ("Agrave", "À"), ("Egrave", "È"), ("Igrave", "Ì"), ("Ograve", "Ò"), ("Ugrave", "Ù"),
    ("acirc", "â"), ("ecirc", "ê"), ("icirc", "î"), ("ocirc", "ô"), ("ucirc", "û"),
    ("Acirc", "Â"), ("Ecirc", "Ê"), ("Icirc", "Î"), ("Ocirc", "Ô"), ("Ucirc", "Û"),
    ("auml", "ä"), ("euml", "ë"), ("iuml", "ï"), ("ouml", "ö"), ("uuml", "ü"), ("yuml", "ÿ"),
    ("Auml", "Ä"), ("Euml", "Ë"), ("Iuml", "Ï"), ("Ouml", "Ö"), ("Uuml", "Ü"),
    ("atilde", "ã"), ("otilde", "õ"), ("ntilde", "ñ"), ("Atilde", "Ã"), ("Otilde", "Õ"), ("Ntilde", "Ñ"),
    ("ccedil", "ç"), ("Ccedil", "Ç"), ("aring", "å"), ("Aring", "Å"), ("aelig", "æ"), ("AElig", "Æ"),
    ("oslash", "ø"), ("Oslash", "Ø"), ("szlig", "ß"), ("eth", "ð"), ("thorn", "þ"), ("oelig", "œ"),
    ("OElig", "Œ"), ("scaron", "š"), ("Scaron", "Š"), ("hearts", "♥"), ("spades", "♠"), ("clubs", "♣"),
    ("diams", "♦"), ("le", "≤"), ("ge", "≥"), ("ne", "≠"), ("asymp", "≈"), ("infin", "∞"), ("equiv", "≡"),
    ("alpha", "α"), ("beta", "β"), ("gamma", "γ"), ("delta", "δ"), ("pi", "π"), ("sigma", "σ"),
    ("mu", "μ"), ("lambda", "λ"), ("omega", "ω"), ("Omega", "Ω"), ("Delta", "Δ"), ("sum", "∑"),
    ("radic", "√"), ("loz", "◊"), ("rArr", "⇒"), ("lArr", "⇐"), ("hArr", "⇔"),
];

pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return String::from(s);
    }
    let mut out = String::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'&' {
            // Find the end of the reference.
            let mut j = i + 1;
            while j < b.len() && j - i < 34 && (b[j].is_ascii_alphanumeric() || b[j] == b'#') {
                j += 1;
            }
            let name = &s[i + 1..j];
            let has_semi = j < b.len() && b[j] == b';';
            if let Some(num) = name.strip_prefix('#') {
                let v = if let Some(h) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                    u32::from_str_radix(h, 16).ok()
                } else {
                    num.parse::<u32>().ok()
                };
                if let Some(v) = v {
                    let v = match v {
                        0x80 => 0x20AC,
                        0x91 => 0x2018,
                        0x92 => 0x2019,
                        0x93 => 0x201C,
                        0x94 => 0x201D,
                        0x96 => 0x2013,
                        0x97 => 0x2014,
                        0x85 => 0x2026,
                        0x95 => 0x2022,
                        _ => v,
                    };
                    if let Some(ch) = char::from_u32(v) {
                        out.push(ch);
                    }
                    i = if has_semi { j + 1 } else { j };
                    continue;
                }
            } else if !name.is_empty() {
                if let Some((_, rep)) = ENTITIES.iter().find(|(k, _)| *k == name) {
                    out.push_str(rep);
                    i = if has_semi { j + 1 } else { j };
                    continue;
                }
            }
            out.push('&');
            i += 1;
            continue;
        }
        let ch_len = utf8_len(b[i]);
        out.push_str(&s[i..(i + ch_len).min(b.len())]);
        i += ch_len;
    }
    out
}

#[inline]
fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else if b >> 3 == 0b11110 {
        4
    } else {
        1
    }
}

// ───────────────────────────── parser ─────────────────────────────

/// Parses a full document.
pub fn parse_document(html: &str) -> Dom {
    let mut dom = Dom::new();
    let mut b = Builder { stack: alloc::vec![dom.html, dom.body], in_head: true, svg_depth: 0 };
    run(&mut dom, html, &mut b);
    dom
}

/// Parses an HTML fragment as children of `parent`.
pub fn parse_into(dom: &mut Dom, parent: NodeId, html: &str) {
    let mut b = Builder { stack: alloc::vec![parent], in_head: false, svg_depth: 0 };
    b.svg_depth = if dom.ancestors_inclusive(parent).iter().any(|&a| dom.tag(a) == "svg") { 1 } else { 0 };
    run(dom, html, &mut b);
}

struct Builder {
    stack: Vec<NodeId>,
    in_head: bool,
    svg_depth: usize,
}

impl Builder {
    fn current(&self) -> NodeId {
        *self.stack.last().unwrap()
    }

    fn insertion_parent(&mut self, dom: &Dom, tag: Option<&str>) -> NodeId {
        if self.in_head {
            match tag {
                Some(t) if is_head_tag(t) => return dom.head,
                None => return dom.head,
                _ => {
                    self.in_head = false;
                }
            }
        }
        self.current()
    }

    fn open_index(&self, dom: &Dom, tag: &str, scope_stop: &[&str]) -> Option<usize> {
        for i in (0..self.stack.len()).rev() {
            let t = dom.tag(self.stack[i]);
            if t == tag {
                return Some(i);
            }
            if scope_stop.contains(&t) {
                return None;
            }
        }
        None
    }

    fn close_to(&mut self, idx: usize) {
        if idx >= 1 {
            self.stack.truncate(idx);
        } else {
            self.stack.truncate(1);
        }
    }
}

const SCOPE: &[&str] = &["html", "body", "table", "td", "th", "button", "object", "marquee", "template", "svg"];
const LIST_SCOPE: &[&str] = &["html", "body", "table", "td", "th", "ol", "ul", "template"];
const TABLE_SCOPE: &[&str] = &["html", "table", "template"];

fn run(dom: &mut Dom, html: &str, b: &mut Builder) {
    let bytes = html.as_bytes();
    let mut i = 0usize;
    let mut text_start = 0usize;
    let n = bytes.len();
    while i < n {
        if dom.nodes.len() >= MAX_NODES {
            break;
        }
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        // Flush text before the tag.
        if i > text_start {
            add_text(dom, b, &html[text_start..i]);
        }
        // Comment
        if html[i..].starts_with("<!--") {
            let end = html[i + 4..].find("-->").map(|e| i + 4 + e + 3).unwrap_or(n);
            i = end;
            text_start = i;
            continue;
        }
        if i + 1 < n && (bytes[i + 1] == b'!' || bytes[i + 1] == b'?') {
            if html[i..].len() > 9 && html[i..i + 9].eq_ignore_ascii_case("<![CDATA[") {
                let end = html[i..].find("]]>").map(|e| i + e).unwrap_or(n);
                add_text(dom, b, &html[i + 9..end.max(i + 9)]);
                i = (end + 3).min(n);
                text_start = i;
                continue;
            }
            let end = html[i..].find('>').map(|e| i + e + 1).unwrap_or(n);
            i = end;
            text_start = i;
            continue;
        }
        let closing = i + 1 < n && bytes[i + 1] == b'/';
        let name_start = if closing { i + 2 } else { i + 1 };
        if name_start >= n || !bytes[name_start].is_ascii_alphabetic() {
            // Not a tag: literal '<'.
            i += 1;
            continue;
        }
        let mut j = name_start;
        while j < n && !bytes[j].is_ascii_whitespace() && bytes[j] != b'>' && bytes[j] != b'/' {
            j += 1;
        }
        let tag = html[name_start..j].to_ascii_lowercase();
        // Find the end of the tag, honoring quotes.
        let mut k = j;
        let mut quote = 0u8;
        while k < n {
            let c = bytes[k];
            if quote != 0 {
                if c == quote {
                    quote = 0;
                }
            } else if c == b'"' || c == b'\'' {
                // Quotes only matter inside attribute values (after '=').
                let mut p = k;
                while p > j && bytes[p - 1].is_ascii_whitespace() {
                    p -= 1;
                }
                if p > j && bytes[p - 1] == b'=' {
                    quote = c;
                }
            } else if c == b'>' {
                break;
            }
            k += 1;
        }
        let tag_end = (k + 1).min(n);
        let inner = &html[j..k.min(n)];
        let self_closing = inner.trim_end().ends_with('/');
        i = tag_end;
        text_start = i;

        if closing {
            end_tag(dom, b, &tag);
            continue;
        }
        let attrs = parse_attrs(inner);
        start_tag(dom, b, &tag, attrs, self_closing);

        // Raw text elements: consume until the matching close tag.
        if is_raw_text(&tag) && !self_closing && b.svg_depth == 0 {
            let close = alloc::format!("</{}", tag);
            let rel = find_ci(&html[i..], &close);
            let end = rel.map(|r| i + r).unwrap_or(n);
            let raw = &html[i..end];
            let el = b.current();
            if !raw.is_empty() {
                let txt = if tag == "textarea" || tag == "title" { decode_entities(raw) } else { String::from(raw) };
                let t = dom.create_text(&txt);
                dom.append(el, t);
            }
            if dom.tag(el) == tag {
                b.stack.pop();
            }
            i = html[end..].find('>').map(|e| end + e + 1).unwrap_or(n);
            text_start = i;
        }
    }
    if n > text_start {
        add_text(dom, b, &html[text_start..n]);
    }
}

fn find_ci(hay: &str, needle: &str) -> Option<usize> {
    let h = hay.as_bytes();
    let nb = needle.as_bytes();
    if nb.len() > h.len() {
        return None;
    }
    (0..=h.len() - nb.len()).find(|&i| h[i..i + nb.len()].eq_ignore_ascii_case(nb))
}

fn add_text(dom: &mut Dom, b: &mut Builder, raw: &str) {
    if raw.is_empty() {
        return;
    }
    let all_ws = raw.bytes().all(|c| c.is_ascii_whitespace());
    if b.in_head {
        if all_ws {
            return;
        }
        b.in_head = false;
    }
    let parent = b.current();
    // Inside tables, stray whitespace is dropped (it would be foster-parented otherwise).
    if all_ws && matches!(dom.tag(parent), "table" | "tbody" | "thead" | "tfoot" | "tr" | "select" | "ul" | "ol" | "colgroup") {
        return;
    }
    let text = decode_entities(raw);
    // Merge with a previous text sibling.
    if let Some(&last) = dom.nodes[parent].children.last() {
        if let NodeKind::Text(t) = &mut dom.nodes[last].kind {
            t.push_str(&text);
            return;
        }
    }
    let t = dom.create_text(&text);
    dom.append(parent, t);
}

pub fn parse_attrs(s: &str) -> Vec<(String, String)> {
    let b = s.as_bytes();
    let mut out: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    let n = b.len();
    while i < n {
        while i < n && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        if i >= n {
            break;
        }
        let ks = i;
        while i < n && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'>' && !(b[i] == b'/' && i + 1 >= n) {
            i += 1;
        }
        let key = s[ks..i].to_ascii_lowercase();
        while i < n && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut val = String::new();
        if i < n && b[i] == b'=' {
            i += 1;
            while i < n && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < n && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                i += 1;
                let vs = i;
                while i < n && b[i] != q {
                    i += 1;
                }
                val = decode_entities(&s[vs..i]);
                i += 1;
            } else {
                let vs = i;
                while i < n && !b[i].is_ascii_whitespace() {
                    i += 1;
                }
                val = decode_entities(&s[vs..i]);
            }
        }
        if !key.is_empty() && !out.iter().any(|(k, _)| *k == key) {
            out.push((key, val));
        }
    }
    out
}

fn start_tag(dom: &mut Dom, b: &mut Builder, tag: &str, attrs: Vec<(String, String)>, self_closing: bool) {
    match tag {
        "html" => {
            merge_attrs(dom, dom.html, attrs);
            return;
        }
        "head" => {
            merge_attrs(dom, dom.head, attrs);
            return;
        }
        "body" => {
            merge_attrs(dom, dom.body, attrs);
            b.in_head = false;
            return;
        }
        "frameset" | "frame" => return,
        _ => {}
    }
    let in_svg = b.svg_depth > 0;
    if !in_svg {
        // Implicit closes.
        if closes_p(tag) {
            if let Some(idx) = b.open_index(dom, "p", SCOPE) {
                b.close_to(idx);
            }
        }
        match tag {
            "li" => {
                if let Some(idx) = b.open_index(dom, "li", LIST_SCOPE) {
                    b.close_to(idx);
                }
            }
            "dt" | "dd" => {
                let a = b.open_index(dom, "dt", LIST_SCOPE);
                let d = b.open_index(dom, "dd", LIST_SCOPE);
                if let Some(idx) = a.max(d) {
                    b.close_to(idx);
                }
            }
            "option" => {
                if let Some(idx) = b.open_index(dom, "option", &["select", "datalist", "body"]) {
                    b.close_to(idx);
                }
            }
            "optgroup" => {
                if let Some(idx) = b.open_index(dom, "option", &["select", "body"]) {
                    b.close_to(idx);
                }
                if let Some(idx) = b.open_index(dom, "optgroup", &["select", "body"]) {
                    b.close_to(idx);
                }
            }
            "tr" => {
                if let Some(idx) = b.open_index(dom, "tr", TABLE_SCOPE) {
                    b.close_to(idx);
                }
            }
            "td" | "th" => {
                let a = b.open_index(dom, "td", TABLE_SCOPE);
                let c = b.open_index(dom, "th", TABLE_SCOPE);
                if let Some(idx) = a.max(c) {
                    b.close_to(idx);
                }
            }
            "thead" | "tbody" | "tfoot" => {
                for t in ["tr", "thead", "tbody", "tfoot"] {
                    if let Some(idx) = b.open_index(dom, t, TABLE_SCOPE) {
                        b.close_to(idx);
                    }
                }
            }
            "a" => {
                if let Some(idx) = b.open_index(dom, "a", SCOPE) {
                    b.close_to(idx);
                }
            }
            "button" => {
                if let Some(idx) = b.open_index(dom, "button", SCOPE) {
                    b.close_to(idx);
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let top = dom.tag(b.current());
                if matches!(top, "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
                    b.stack.pop();
                }
            }
            "form" => {}
            _ => {}
        }
    }
    let parent = b.insertion_parent(dom, Some(tag));
    let el = dom.create_element(tag, attrs);
    dom.append(parent, el);
    if tag == "svg" || tag == "math" {
        b.svg_depth += 1;
        if self_closing {
            b.svg_depth -= 1;
            return;
        }
        b.stack.push(el);
        return;
    }
    if is_void(tag) || (self_closing && (in_svg || !is_known_html(tag))) {
        return;
    }
    if parent == dom.head && b.in_head {
        // Head children (title/style/script) are pushed so their raw text lands inside them.
        b.stack.push(el);
        return;
    }
    b.stack.push(el);
}

fn is_known_html(tag: &str) -> bool {
    !tag.contains('-') && !tag.contains(':')
}

fn merge_attrs(dom: &mut Dom, n: NodeId, attrs: Vec<(String, String)>) {
    if let Some(e) = dom.elem_mut(n) {
        for (k, v) in attrs {
            if e.attr(&k).is_none() {
                e.set_attr(&k, &v);
            }
        }
    }
}

fn end_tag(dom: &mut Dom, b: &mut Builder, tag: &str) {
    match tag {
        "html" | "body" | "head" => {
            if tag == "head" {
                b.in_head = false;
            }
            return;
        }
        "br" => {
            start_tag(dom, b, "br", Vec::new(), true);
            return;
        }
        "p" => {
            if b.open_index(dom, "p", SCOPE).is_none() {
                // `</p>` with no open p creates an empty paragraph.
                start_tag(dom, b, "p", Vec::new(), false);
                b.stack.pop();
                return;
            }
        }
        _ => {}
    }
    if tag == "svg" || tag == "math" {
        b.svg_depth = b.svg_depth.saturating_sub(1);
    }
    // Pop up to the matching open element (if any).
    for idx in (1..b.stack.len()).rev() {
        let t = dom.tag(b.stack[idx]);
        if t == tag {
            b.stack.truncate(idx);
            if b.stack.is_empty() {
                b.stack.push(dom.body);
            }
            return;
        }
        // Don't let a stray end tag escape a table cell / table.
        if b.svg_depth == 0 && matches!(t, "td" | "th" | "table") && !matches!(tag, "td" | "th" | "tr" | "table" | "tbody" | "thead" | "tfoot") {
            return;
        }
    }
}

/// Returns a lowercase tag name or "" (for convenience in matchers).
pub fn lower(s: &str) -> String {
    s.to_ascii_lowercase()
}

pub fn to_string_lossy(s: &str) -> String {
    s.to_string()
}
