//! Layout: CSS box model and formatting contexts → a fragment tree ready to paint.
//!
//! Supported: block flow with margin collapsing, inline formatting (line breaking, mixed fonts,
//! baseline alignment, inline-block/atomic boxes, inline backgrounds, text-align, white-space,
//! text-transform, letter-spacing), floats and clear, list markers, flexbox (direction, wrap,
//! grow/shrink/basis, justify/align incl. auto margins, gaps, order), CSS grid (fixed / % / fr /
//! auto / minmax / repeat(auto-fill), spans, explicit lines, template areas), tables (auto
//! layout, colspan, border-spacing / collapse, vertical-align), relative / absolute / fixed /
//! sticky positioning, transforms (translate), z-index, overflow clipping, aspect-ratio,
//! min/max sizes, box-sizing, replaced elements (img, svg, video, iframe, form controls).

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::webfont::{self, FontSel};
use orbyt_gfx::Color;

use super::dom::{Dom, NodeId, NodeKind};
use super::style::*;

const INF: f32 = 1.0e7;

// ───────────────────────────── fragments ─────────────────────────────

#[derive(Clone, Debug)]
pub enum FragKind {
    Box,
    Text { text: String, font: FontSel, color: Color, deco: u8, deco_color: Color, ascent: f32, spacing: f32 },
    Image { url: String },
    Control { kind: Control },
    Bullet { style: ListStyle, color: Color, size: f32 },
    /// An inline element's background / border on one line.
    InlineBox,
    /// Placeholder of an absolutely positioned element (static position).
    AbsHolder(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Text { value: String, placeholder: String, password: bool },
    Check { checked: bool, radio: bool },
    Select { label: String },
    Button { label: String },
    TextArea { value: String, placeholder: String },
    Range { min: f32, max: f32, value: f32 },
    /// progress value 0..1, None = indeterminate
    Progress { frac: Option<f32> },
    /// meter value 0..1 and level (0 optimum, 1 sub-optimum, 2 bad)
    Meter { frac: f32, level: u8 },
    ColorWell { color: Color },
    Audio,
    File { label: String },
    Video,
    Frame,
    Svg,
    Canvas,
}

#[derive(Clone, Debug)]
pub struct Frag {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Visual offset (position: relative / transforms) applied when painting.
    pub dx: f32,
    pub dy: f32,
    pub node: Option<NodeId>,
    pub style: Option<Rc<Style>>,
    pub kind: FragKind,
    pub children: Vec<Frag>,
    pub clip: bool,
    pub baseline: Option<f32>,
    pub fixed: bool,
    pub z: Option<i64>,
    /// `position: sticky` with a `top`: distance kept from the top of the viewport while
    /// the parent box is on screen (applied when painting and hit-testing).
    pub sticky_top: Option<f32>,
}

/// Extra downward offset of a sticky child `c` whose parent box spans `parent_y..+parent_h`
/// (same coordinate space as `view_top`, the top edge of the viewport): it follows the
/// viewport once scrolled past `top`, but never leaves its parent.
pub fn sticky_shift(c: &Frag, parent_y: f32, parent_h: f32, view_top: f32) -> f32 {
    let Some(top) = c.sticky_top else { return 0.0 };
    let cy = parent_y + c.y + c.dy;
    let want = view_top + top - cy;
    if want <= 0.0 {
        return 0.0;
    }
    let room = (parent_y + parent_h) - (cy + c.h);
    want.min(room.max(0.0))
}

impl Frag {
    pub fn new(kind: FragKind) -> Frag {
        Frag {
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
            dx: 0.0,
            dy: 0.0,
            node: None,
            style: None,
            kind,
            children: Vec::new(),
            clip: false,
            baseline: None,
            fixed: false,
            z: None,
            sticky_top: None,
        }
    }
}

/// A laid-out absolutely positioned box, in page coordinates.
pub struct AbsFrag {
    pub frag: Frag,
    pub z: i64,
    pub fixed: bool,
    pub clip: Option<(f32, f32, f32, f32)>,
    pub order: usize,
    /// Combined opacity of the element's ancestors (abs boxes are painted outside their parents).
    pub alpha: f32,
}

pub struct LayoutResult {
    pub root: Frag,
    pub abs: Vec<AbsFrag>,
    pub doc_h: f32,
    pub doc_w: f32,
    /// Border boxes of element nodes in page coordinates (first fragment).
    pub boxes: BTreeMap<NodeId, (f32, f32, f32, f32)>,
}

// ───────────────────────────── box items ─────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Elem(NodeId),
    Text(NodeId),
    /// ::before (false) / ::after (true) of the element
    Pseudo(NodeId, bool),
}

#[derive(Clone)]
pub struct Item {
    pub kind: ItemKind,
    pub style: Rc<Style>,
}

impl Item {
    fn node(&self) -> NodeId {
        match self.kind {
            ItemKind::Elem(n) | ItemKind::Text(n) | ItemKind::Pseudo(n, _) => n,
        }
    }
    fn is_inline_level(&self) -> bool {
        match self.kind {
            ItemKind::Text(_) => true,
            _ => self.style.display.is_inline_level() && self.style.float == Float::None && !self.style.is_out_of_flow(),
        }
    }
    fn out_of_flow(&self) -> bool {
        !matches!(self.kind, ItemKind::Text(_)) && (self.style.float != Float::None || self.style.is_out_of_flow())
    }
}

pub trait ImageSizes {
    /// Intrinsic size of a loaded image, if available.
    fn size_of(&self, url: &str) -> Option<(f32, f32)>;
    fn resolve(&self, url: &str) -> String;
}

// ───────────────────────────── floats ─────────────────────────────

#[derive(Default)]
struct Bfc {
    /// (left?, x0, x1, y0, y1) in BFC coordinates
    floats: Vec<(bool, f32, f32, f32, f32)>,
}

impl Bfc {
    /// Free horizontal band at y for height h, within [x0, x1].
    fn band(&self, y: f32, h: f32, x0: f32, x1: f32) -> (f32, f32) {
        let mut l = x0;
        let mut r = x1;
        for &(left, fx0, fx1, fy0, fy1) in &self.floats {
            if fy1 <= y || fy0 >= y + h.max(0.01) {
                continue;
            }
            if left {
                l = l.max(fx1);
            } else {
                r = r.min(fx0);
            }
        }
        (l, r)
    }

    fn clear_y(&self, c: Clear) -> f32 {
        let mut y = f32::MIN;
        for &(left, _, _, _, fy1) in &self.floats {
            let hit = match c {
                Clear::Both => true,
                Clear::Left => left,
                Clear::Right => !left,
                Clear::None => false,
            };
            if hit {
                y = y.max(fy1);
            }
        }
        y
    }

    fn bottom(&self) -> f32 {
        self.floats.iter().map(|f| f.4).fold(f32::MIN, f32::max)
    }
}

// ───────────────────────────── context ─────────────────────────────

struct AbsPending {
    item: Item,
    holder: usize,
    cb: Option<NodeId>,
    fixed: bool,
}

pub struct Layouter<'a> {
    pub dom: &'a Dom,
    pub styles: &'a [Option<Rc<Style>>],
    pub before: &'a BTreeMap<NodeId, Rc<Style>>,
    pub after: &'a BTreeMap<NodeId, Rc<Style>>,
    pub images: &'a dyn ImageSizes,
    pub vw: f32,
    pub vh: f32,
    pub focused: Option<NodeId>,
    fonts: BTreeMap<(u8, u32, u16, bool), FontSel>,
    intrinsic: BTreeMap<(usize, u8), (f32, f32)>,
    pending: Vec<AbsPending>,
    /// Positioned-ancestor stack while laying out (for absolute containing blocks).
    pos_stack: Vec<NodeId>,
    holder_pos: BTreeMap<usize, (f32, f32)>,
    /// Definite height of the block that contains the inline content being laid out
    /// (percent heights of inline-blocks / images resolve against it).
    inline_cbh: Option<f32>,
    next_holder: usize,
    #[allow(dead_code)]
    measuring: u32,
    depth: u32,
}

pub fn font_key(s: &Style) -> (u8, u32, u16, bool) {
    (s.font_family, (s.font_size * 4.0) as u32, s.font_weight, s.italic)
}

impl<'a> Layouter<'a> {
    pub fn new(
        dom: &'a Dom,
        styles: &'a [Option<Rc<Style>>],
        before: &'a BTreeMap<NodeId, Rc<Style>>,
        after: &'a BTreeMap<NodeId, Rc<Style>>,
        images: &'a dyn ImageSizes,
        vw: f32,
        vh: f32,
        focused: Option<NodeId>,
    ) -> Self {
        Layouter {
            dom,
            styles,
            before,
            after,
            images,
            vw,
            vh,
            focused,
            fonts: BTreeMap::new(),
            intrinsic: BTreeMap::new(),
            pending: Vec::new(),
            pos_stack: Vec::new(),
            holder_pos: BTreeMap::new(),
            inline_cbh: None,
            next_holder: 0,
            measuring: 0,
            depth: 0,
        }
    }

    pub fn font(&mut self, s: &Style) -> FontSel {
        let k = font_key(s);
        if let Some(f) = self.fonts.get(&k) {
            return *f;
        }
        let f = webfont::select(s.font_family, s.font_size, s.font_weight, s.italic);
        self.fonts.insert(k, f);
        f
    }

    fn style_of(&self, n: NodeId) -> Option<Rc<Style>> {
        self.styles.get(n).and_then(|s| s.clone())
    }

    /// The box-generating children of an element (display:contents flattened, pseudos added).
    fn children_items(&self, n: NodeId) -> Vec<Item> {
        let mut out = Vec::new();
        self.push_children(n, &mut out, 0);
        out
    }

    fn push_children(&self, n: NodeId, out: &mut Vec<Item>, depth: usize) {
        if let Some(b) = self.before.get(&n) {
            if b.display != Display::None && b.content.is_some() {
                out.push(Item { kind: ItemKind::Pseudo(n, false), style: b.clone() });
            }
        }
        let parent_style = self.style_of(n);
        for &c in &self.dom.nodes[n].children {
            match &self.dom.nodes[c].kind {
                NodeKind::Text(t) => {
                    if t.is_empty() {
                        continue;
                    }
                    if let Some(ps) = &parent_style {
                        out.push(Item { kind: ItemKind::Text(c), style: ps.clone() });
                    }
                }
                NodeKind::Element(_) => {
                    let Some(st) = self.style_of(c) else { continue };
                    if st.display == Display::None {
                        continue;
                    }
                    if st.display == Display::Contents && depth < 32 {
                        self.push_children(c, out, depth + 1);
                        continue;
                    }
                    out.push(Item { kind: ItemKind::Elem(c), style: st });
                }
                _ => {}
            }
        }
        if let Some(a) = self.after.get(&n) {
            if a.display != Display::None && a.content.is_some() {
                out.push(Item { kind: ItemKind::Pseudo(n, true), style: a.clone() });
            }
        }
    }

    fn tag(&self, it: &Item) -> &str {
        match it.kind {
            ItemKind::Elem(n) => self.dom.tag(n),
            _ => "",
        }
    }

    // ───────────────────────── entry ─────────────────────────

    pub fn layout(mut self) -> LayoutResult {
        let html = self.dom.html;
        let st = self.style_of(html).unwrap_or_else(|| Rc::new(Style::default()));
        let root_item = Item { kind: ItemKind::Elem(html), style: st };
        let mut bfc = Bfc::default();
        let mut root = self.layout_box(&root_item, self.vw, Some(self.vh), Sizing::Stretch, &mut bfc, 0.0, 0.0);
        let mt = self.margins(&root_item.style, self.vw)[0];
        root.y = mt;
        let mut doc_h = root.y + root.h;
        doc_h = doc_h.max(bfc.bottom());

        // Page coordinates of everything laid out so far.
        let mut boxes: BTreeMap<NodeId, (f32, f32, f32, f32)> = BTreeMap::new();
        collect_boxes(&root, 0.0, 0.0, &mut boxes, &mut self.holder_pos);

        // Absolutely positioned boxes (their own descendants may queue more).
        let mut abs: Vec<AbsFrag> = Vec::new();
        let mut placed_abs: alloc::collections::BTreeSet<NodeId> = alloc::collections::BTreeSet::new();
        let mut i = 0;
        while i < self.pending.len() && i < 4000 {
            let p = AbsPending {
                item: self.pending[i].item.clone(),
                holder: self.pending[i].holder,
                cb: self.pending[i].cb,
                fixed: self.pending[i].fixed,
            };
            i += 1;
            // Only boxes whose placeholder is in the final fragment tree: intermediate layout
            // passes (flex/grid measuring, re-layouts) queue the same element several times.
            if !self.holder_pos.contains_key(&p.holder) {
                continue;
            }
            if let ItemKind::Elem(n) = p.item.kind {
                if !placed_abs.insert(n) {
                    continue;
                }
            }
            let (cbx, cby, cbw, cbh, clip) = if p.fixed {
                (0.0, 0.0, self.vw, self.vh, None)
            } else if let Some(cb) = p.cb {
                match boxes.get(&cb) {
                    Some(&(x, y, w, h)) => {
                        let cs = self.style_of(cb);
                        let (bl, bt, br, bb) = cs.as_ref().map(|s| (s.border_w[3], s.border_w[0], s.border_w[1], s.border_w[2])).unwrap_or((0.0, 0.0, 0.0, 0.0));
                        let clip = cs.as_ref().filter(|s| s.overflow_x.clips() || s.overflow_y.clips()).map(|_| (x, y, w, h));
                        (x + bl, y + bt, (w - bl - br).max(0.0), (h - bt - bb).max(0.0), clip)
                    }
                    None => continue,
                }
            } else {
                (0.0, 0.0, self.vw, self.vh.max(doc_h.min(self.vh)), None)
            };
            // Ancestors' opacity also applies to this out-of-flow box (opacity:0 hides it).
            let mut alpha = 1.0f32;
            if let ItemKind::Elem(n) = p.item.kind {
                let mut cur = self.dom.nodes[n].parent;
                while let Some(a) = cur {
                    if let Some(st) = self.style_of(a) {
                        alpha *= st.opacity;
                    }
                    cur = self.dom.nodes[a].parent;
                }
            }
            if alpha < 0.004 {
                continue;
            }
            let static_pos = self.holder_pos.get(&p.holder).copied().unwrap_or((cbx, cby));
            let mut f = self.layout_abs(&p.item, cbx, cby, cbw, cbh, static_pos);
            let z = self.stack_key(if let ItemKind::Elem(n) = p.item.kind { Some(n) } else { None }, p.item.style.z_index);
            f.fixed = p.fixed;
            collect_boxes(&f, 0.0, 0.0, &mut boxes, &mut self.holder_pos);
            if !p.fixed {
                doc_h = doc_h.max((f.y + f.h).min(doc_h + 4000.0));
            }
            abs.push(AbsFrag { frag: f, z, fixed: p.fixed, clip, order: i, alpha });
        }
        abs.sort_by(|a, b| a.z.cmp(&b.z).then(a.order.cmp(&b.order)));
        LayoutResult { doc_w: root.w, root, abs, doc_h, boxes }
    }

    /// Paint-order key: the chain of z-indices of the enclosing stacking contexts
    /// (positioned ancestors with a z-index), outermost first, then the element's own
    /// z-index, packed so that keys compare like those chains.
    fn stack_key(&self, node: Option<NodeId>, own: Option<i32>) -> i64 {
        let mut chain: Vec<i32> = Vec::new();
        if let Some(n) = node {
            let mut cur = self.dom.nodes[n].parent;
            while let Some(a) = cur {
                if let Some(st) = self.style_of(a) {
                    if let (Some(za), true) = (st.z_index, st.is_positioned()) {
                        chain.push(za);
                    }
                }
                cur = self.dom.nodes[a].parent;
            }
        }
        chain.reverse();
        chain.push(own.unwrap_or(0));
        let mut key: i64 = 0;
        for lvl in 0..5 {
            let z = chain.get(lvl).copied().unwrap_or(0).clamp(-999, 999) as i64 + 1000;
            key = key * 2000 + z;
        }
        key - 1000 * (2000i64.pow(4) + 2000i64.pow(3) + 2000i64.pow(2) + 2000 + 1)
    }

    /// An inline `<svg>` with a viewBox but no width/height attributes has no intrinsic size.
    fn svg_fills_width(&self, it: &Item) -> bool {
        let ItemKind::Elem(n) = it.kind else { return false };
        self.dom.tag(n) == "svg"
            && self.dom.attr(n, "width").is_none()
            && self.dom.attr(n, "height").is_none()
            && (self.dom.attr(n, "viewbox").is_some() || self.dom.attr(n, "viewBox").is_some())
    }

    // ───────────────────────── sizes ─────────────────────────

    fn margins(&self, s: &Style, cbw: f32) -> [f32; 4] {
        [
            s.margin[0].resolve(Some(cbw)).unwrap_or(0.0),
            s.margin[1].resolve(Some(cbw)).unwrap_or(0.0),
            s.margin[2].resolve(Some(cbw)).unwrap_or(0.0),
            s.margin[3].resolve(Some(cbw)).unwrap_or(0.0),
        ]
    }

    fn padding(&self, s: &Style, cbw: f32) -> [f32; 4] {
        [
            s.padding[0].resolve(Some(cbw)).unwrap_or(0.0).max(0.0),
            s.padding[1].resolve(Some(cbw)).unwrap_or(0.0).max(0.0),
            s.padding[2].resolve(Some(cbw)).unwrap_or(0.0).max(0.0),
            s.padding[3].resolve(Some(cbw)).unwrap_or(0.0).max(0.0),
        ]
    }

    /// Horizontal padding + border.
    fn pb_x(&self, s: &Style, cbw: f32) -> f32 {
        let p = self.padding(s, cbw);
        p[1] + p[3] + s.border_w[1] + s.border_w[3]
    }

    fn pb_y(&self, s: &Style, cbw: f32) -> f32 {
        let p = self.padding(s, cbw);
        p[0] + p[2] + s.border_w[0] + s.border_w[2]
    }

    /// Specified border-box width, if definite.
    fn spec_width(&self, s: &Style, cbw: Option<f32>) -> Option<f32> {
        let base = cbw;
        let w = match s.width {
            Len::MinContent | Len::MaxContent | Len::FitContent | Len::Auto | Len::None => return None,
            l => l.resolve(base)?,
        };
        Some(if s.border_box { w } else { w + self.pb_x(s, cbw.unwrap_or(0.0)) })
    }

    fn spec_height(&self, s: &Style, cbh: Option<f32>, cbw: f32) -> Option<f32> {
        let h = match s.height {
            Len::Auto | Len::None | Len::MinContent | Len::MaxContent | Len::FitContent => return None,
            l => l.resolve(cbh)?,
        };
        Some(if s.border_box { h } else { h + self.pb_y(s, cbw) })
    }

    fn clamp_w(&self, s: &Style, w: f32, cbw: f32) -> f32 {
        let pb = if s.border_box { 0.0 } else { self.pb_x(s, cbw) };
        let mut v = w;
        if let Some(mx) = s.max_width.resolve(Some(cbw)) {
            v = v.min(mx + pb);
        }
        if let Some(mn) = s.min_width.resolve(Some(cbw)) {
            v = v.max(mn + pb);
        }
        v.max(self.pb_x(s, cbw))
    }

    /// Like `clamp_w` for intrinsic (content-based) sizes: percentage limits are ignored
    /// because there is no containing block width yet.
    fn clamp_w_intrinsic(&self, s: &Style, w: f32) -> f32 {
        let pb = if s.border_box { 0.0 } else { self.pb_x(s, 0.0) };
        let mut v = w;
        if !s.max_width.has_pct() {
            if let Some(mx) = s.max_width.resolve(Some(0.0)) {
                v = v.min(mx + pb);
            }
        }
        if !s.min_width.has_pct() {
            if let Some(mn) = s.min_width.resolve(Some(0.0)) {
                v = v.max(mn + pb);
            }
        }
        v.max(self.pb_x(s, 0.0))
    }

    fn clamp_h(&self, s: &Style, h: f32, cbh: Option<f32>, cbw: f32) -> f32 {
        let pb = if s.border_box { 0.0 } else { self.pb_y(s, cbw) };
        let mut v = h;
        if let Some(mx) = s.max_height.resolve(cbh) {
            v = v.min(mx + pb);
        }
        if let Some(mn) = s.min_height.resolve(cbh) {
            v = v.max(mn + pb);
        }
        v.max(self.pb_y(s, cbw))
    }

    // ───────────────────────── replaced elements ─────────────────────────

    fn is_replaced(&self, it: &Item) -> bool {
        match it.kind {
            ItemKind::Elem(n) => matches!(
                self.dom.tag(n),
                "img" | "svg" | "video" | "canvas" | "iframe" | "embed" | "object" | "input" | "select" | "textarea" | "audio" | "meter" | "progress"
            ),
            _ => false,
        }
    }

    fn img_url(&self, n: NodeId) -> Option<String> {
        let d = self.dom;
        let pick = |v: &str| -> Option<String> {
            let first = v.split(',').next()?.trim().split_whitespace().next()?;
            if first.is_empty() {
                None
            } else {
                Some(String::from(first))
            }
        };
        let src = d.attr(n, "src").filter(|s| !s.trim().is_empty() && !(s.starts_with("data:") && s.len() < 200 && s.contains("gif")));
        let lazy = d.attr(n, "data-src").or_else(|| d.attr(n, "data-lazy-src")).or_else(|| d.attr(n, "data-original"));
        let srcset = d.attr(n, "srcset").or_else(|| d.attr(n, "data-srcset")).and_then(pick);
        let url = lazy.map(String::from).or_else(|| src.map(String::from)).or(srcset).or_else(|| {
            // <picture><source srcset>
            let p = d.nodes[n].parent?;
            if d.tag(p) != "picture" {
                return None;
            }
            d.nodes[p].children.iter().find(|&&c| d.tag(c) == "source").and_then(|&c| d.attr(c, "srcset")).and_then(pick)
        })?;
        Some(self.images.resolve(&url))
    }

    /// Intrinsic (content-box) size of a replaced element.
    fn replaced_size(&mut self, it: &Item) -> (f32, f32, Option<f32>) {
        let ItemKind::Elem(n) = it.kind else { return (0.0, 0.0, None) };
        let s = it.style.clone();
        let tag = self.dom.tag(n);
        let attr_num = |name: &str| self.dom.attr(n, name).and_then(|v| v.trim().trim_end_matches("px").parse::<f32>().ok());
        let font = self.font(&s);
        let lh = s.line_height_px(font.normal_line_height());
        match tag {
            "img" => {
                let url = self.img_url(n);
                if let Some((w, h)) = url.as_deref().and_then(|u| self.images.size_of(u)) {
                    return (w, h, Some(w / h.max(1.0)));
                }
                let (aw, ah) = (attr_num("width"), attr_num("height"));
                match (aw, ah) {
                    (Some(w), Some(h)) => (w, h, Some(w / h.max(1.0))),
                    (Some(w), None) => (w, w * 0.6, None),
                    (None, Some(h)) => (h, h, None),
                    _ => {
                        // Not loaded yet: alt text width (Chrome shows the alt text).
                        let alt = self.dom.attr(n, "alt").unwrap_or("");
                        if alt.is_empty() || url.is_some() {
                            (0.0, 0.0, None)
                        } else {
                            (font.measure(alt).min(300.0), lh, None)
                        }
                    }
                }
            }
            "svg" => {
                let vb = self.dom.attr(n, "viewbox").or_else(|| self.dom.attr(n, "viewBox")).and_then(|v| {
                    let p: Vec<f32> = v.split(|c: char| c == ',' || c.is_whitespace()).filter_map(|x| x.parse().ok()).collect();
                    if p.len() == 4 && p[2] > 0.0 && p[3] > 0.0 {
                        Some((p[2], p[3]))
                    } else {
                        None
                    }
                });
                let w = attr_num("width");
                let h = attr_num("height");
                match (w, h, vb) {
                    (Some(w), Some(h), _) => (w, h, Some(w / h.max(1.0))),
                    (Some(w), None, Some((vw, vh))) => (w, w * vh / vw, Some(vw / vh)),
                    (None, Some(h), Some((vw, vh))) => (h * vw / vh, h, Some(vw / vh)),
                    (None, None, Some((vw, vh))) => (300.0, 300.0 * vh / vw, Some(vw / vh)),
                    _ => (300.0, 150.0, None),
                }
            }
            "video" => {
                let w = attr_num("width").unwrap_or(480.0);
                let h = attr_num("height").unwrap_or(270.0);
                (w, h, Some(w / h.max(1.0)))
            }
            "canvas" | "iframe" | "embed" | "object" => {
                let w = attr_num("width").unwrap_or(300.0);
                let h = attr_num("height").unwrap_or(150.0);
                (w, h, Some(w / h.max(1.0)))
            }
            "audio" => (300.0, 54.0, None),
            "meter" | "progress" => (160.0, 16.0, None),
            "select" => {
                let mut best = 0.0f32;
                for c in self.dom.find_all(n, &|d: &Dom, x| d.tag(x) == "option") {
                    best = best.max(font.measure(&super::dom::collapse_ws(&self.dom.text_content(c))));
                }
                (best + 24.0, lh, None)
            }
            "textarea" => {
                let cols = attr_num("cols").unwrap_or(20.0);
                let rows = attr_num("rows").unwrap_or(2.0);
                let cw = font.measure("0");
                (cols * cw + 4.0, rows * lh, None)
            }
            "input" => {
                let ty = self.dom.attr(n, "type").unwrap_or("text").to_ascii_lowercase();
                match ty.as_str() {
                    "checkbox" | "radio" => (13.0, 13.0, None),
                    "submit" | "button" | "reset" => {
                        let label = self.dom.attr(n, "value").map(String::from).unwrap_or_else(|| String::from(match ty.as_str() {
                            "reset" => "Reset",
                            "submit" => "Submit",
                            _ => "",
                        }));
                        (font.measure(&label), lh, None)
                    }
                    "image" => {
                        let w = attr_num("width").unwrap_or(24.0);
                        let h = attr_num("height").unwrap_or(24.0);
                        (w, h, None)
                    }
                    "range" => (129.0, 16.0, None),
                    "color" => (44.0, 19.0, None),
                    "file" => (240.0, lh, None),
                    _ => {
                        let size = attr_num("size").unwrap_or(20.0);
                        let avg = font.measure("abcdefghijklmnopqrstuvwxyz") / 26.0;
                        (size * avg + 2.0 * 0.0 + if size == 20.0 { 147.0 - 20.0 * avg } else { 0.0 }, lh, None)
                    }
                }
            }
            _ => (0.0, 0.0, None),
        }
    }

    fn control_for(&self, it: &Item) -> Option<FragKind> {
        let ItemKind::Elem(n) = it.kind else { return None };
        let d = self.dom;
        Some(match d.tag(n) {
            "img" => FragKind::Image { url: self.img_url(n).unwrap_or_default() },
            "svg" => FragKind::Control { kind: Control::Svg },
            "video" => FragKind::Control { kind: Control::Video },
            "iframe" | "embed" | "object" => FragKind::Control { kind: Control::Frame },
            "canvas" => FragKind::Control { kind: Control::Canvas },
            "select" => {
                let opts = d.find_all(n, &|dd: &Dom, x| dd.tag(x) == "option");
                let sel = opts.iter().find(|&&o| d.attr(o, "selected").is_some()).or(opts.first()).copied();
                let label = sel.map(|o| super::dom::collapse_ws(&d.text_content(o))).unwrap_or_default();
                FragKind::Control { kind: Control::Select { label } }
            }
            "textarea" => FragKind::Control {
                kind: Control::TextArea {
                    value: d.attr(n, "value").map(String::from).unwrap_or_else(|| d.text_content(n)),
                    placeholder: String::from(d.attr(n, "placeholder").unwrap_or("")),
                },
            },
            "input" => {
                let ty = d.attr(n, "type").unwrap_or("text").to_ascii_lowercase();
                match ty.as_str() {
                    "checkbox" | "radio" => FragKind::Control { kind: Control::Check { checked: d.attr(n, "checked").is_some(), radio: ty == "radio" } },
                    "submit" | "button" | "reset" => FragKind::Control {
                        kind: Control::Button {
                            label: d.attr(n, "value").map(String::from).unwrap_or_else(|| String::from(match ty.as_str() {
                                "reset" => "Reset",
                                "submit" => "Submit",
                                _ => "",
                            })),
                        },
                    },
                    "image" => FragKind::Image { url: d.attr(n, "src").map(|s| self.images.resolve(s)).unwrap_or_default() },
                    "range" => {
                        let num = |k: &str, def: f32| d.attr(n, k).and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(def);
                        let (mn, mx) = (num("min", 0.0), num("max", 100.0));
                        let v = num("value", (mn + mx) / 2.0);
                        FragKind::Control { kind: Control::Range { min: mn, max: mx, value: v } }
                    }
                    "color" => {
                        let v = String::from(d.attr(n, "value").unwrap_or("#000000"));
                        let color = super::css::parse_color(v.trim()).unwrap_or(Color::rgb(0, 0, 0));
                        FragKind::Control { kind: Control::ColorWell { color } }
                    }
                    "file" => FragKind::Control { kind: Control::File { label: String::from("Ningún archivo seleccionado") } },
                    _ => FragKind::Control {
                        kind: Control::Text {
                            value: String::from(d.attr(n, "value").unwrap_or("")),
                            placeholder: String::from(d.attr(n, "placeholder").unwrap_or("")),
                            password: ty == "password",
                        },
                    },
                }
            }
            "audio" => FragKind::Control { kind: Control::Audio },
            "progress" => {
                let mx = d.attr(n, "max").and_then(|v| v.trim().parse::<f32>().ok()).filter(|m| *m > 0.0).unwrap_or(1.0);
                let frac = d.attr(n, "value").and_then(|v| v.trim().parse::<f32>().ok()).map(|v| (v / mx).clamp(0.0, 1.0));
                FragKind::Control { kind: Control::Progress { frac } }
            }
            "meter" => {
                let num = |k: &str| d.attr(n, k).and_then(|v| v.trim().parse::<f32>().ok());
                let mn = num("min").unwrap_or(0.0);
                let mx = num("max").unwrap_or(1.0).max(mn + 1e-6);
                let v = num("value").unwrap_or(0.0).clamp(mn, (mx).max(mn));
                let low = num("low").unwrap_or(mn);
                let high = num("high").unwrap_or(mx);
                let opt = num("optimum").unwrap_or((mn + mx) / 2.0);
                let region = |x: f32| if x < low { 0 } else if x > high { 2 } else { 1 };
                let (rv, ro) = (region(v), region(opt));
                let level = if rv == ro { 0 } else if (rv as i32 - ro as i32).abs() == 1 { 1 } else { 2 };
                FragKind::Control { kind: Control::Meter { frac: (v - mn) / (mx - mn), level } }
            }
            _ => return None,
        })
    }

    // ───────────────────────── intrinsic widths ─────────────────────────

    /// (min-content, max-content) border-box widths.
    fn intrinsic(&mut self, it: &Item) -> (f32, f32) {
        let key = match it.kind {
            ItemKind::Elem(n) => (n, 0u8),
            ItemKind::Pseudo(n, a) => (n, if a { 2 } else { 1 }),
            ItemKind::Text(n) => (n, 3),
        };
        if let Some(v) = self.intrinsic.get(&key) {
            return *v;
        }
        if self.depth > 160 {
            return (0.0, 0.0);
        }
        self.depth += 1;
        let v = self.compute_intrinsic(it);
        self.depth -= 1;
        self.intrinsic.insert(key, v);
        v
    }

    fn compute_intrinsic(&mut self, it: &Item) -> (f32, f32) {
        if orbyt_kernel::stackguard::engine_low() {
            return (0.0, 0.0);
        }
        let s = it.style.clone();
        if let ItemKind::Text(n) = it.kind {
            return self.text_intrinsic(n, &s);
        }
        let pbx = self.pb_x(&s, 0.0);
        if let ItemKind::Pseudo(_, _) = it.kind {
            let font = self.font(&s);
            let t = s.content.clone().unwrap_or_default();
            let w = self.spec_width(&s, None).unwrap_or(font.measure(&t) + pbx);
            return (w, w);
        }
        if let Some(w) = self.spec_width(&s, None) {
            let w = self.clamp_w_intrinsic(&s, w);
            return (w, w);
        }
        if self.is_replaced(it) {
            let (w, h, ratio) = self.replaced_size(it);
            let mut w = w;
            if let (Some(hh), Some(r)) = (self.spec_height(&s, None, 0.0), ratio) {
                w = (hh - self.pb_y(&s, 0.0)) * r;
            } else if let (Some(hh), true) = (s.height.resolve(None), h > 0.0) {
                if let Some(r) = ratio {
                    w = hh * r;
                }
            }
            let bw = self.clamp_w_intrinsic(&s, w + pbx);
            // Percentage max-width (max-width:100%) makes the min-content contribution 0.
            let minc = if s.max_width.has_pct() || s.width.has_pct() { 0.0 } else { bw };
            return (minc, bw);
        }
        let kids = self.children_items(it.node_for_children());
        let (mn, mx) = if s.display.is_flex() {
            let row = s.flex_dir.is_row();
            let gap = s.col_gap.resolve(None).unwrap_or(0.0);
            let mut mn = 0.0f32;
            let mut mx = 0.0f32;
            let mut count = 0;
            for k in kids.iter().filter(|k| !k.out_of_flow()) {
                if let ItemKind::Text(t) = k.kind {
                    if self.text_is_blank(t) {
                        continue;
                    }
                }
                let (a, b) = self.intrinsic(k);
                let m = self.margins(&k.style, 0.0);
                let mm = m[1] + m[3];
                if row {
                    mx += b + mm;
                    if s.flex_wrap {
                        mn = mn.max(a + mm);
                    } else {
                        mn += a + mm;
                    }
                    count += 1;
                } else {
                    mn = mn.max(a + mm);
                    mx = mx.max(b + mm);
                }
            }
            if row && count > 1 {
                mx += gap * (count - 1) as f32;
                if !s.flex_wrap {
                    mn += gap * (count - 1) as f32;
                }
            }
            (mn, mx)
        } else if s.display.is_grid() {
            let ncols = s.grid_cols.tracks.len().max(1);
            let gap = s.col_gap.resolve(None).unwrap_or(0.0);
            let mut fixed = 0.0f32;
            let mut all_fixed = !s.grid_cols.tracks.is_empty() && s.grid_cols.auto_repeat.is_none();
            for t in &s.grid_cols.tracks {
                match t {
                    Track::Px(p) => fixed += p,
                    _ => all_fixed = false,
                }
            }
            let mut mn = 0.0f32;
            let mut mx = 0.0f32;
            for k in kids.iter().filter(|k| !k.out_of_flow()) {
                if let ItemKind::Text(t) = k.kind {
                    if self.text_is_blank(t) {
                        continue;
                    }
                }
                let (a, b) = self.intrinsic(k);
                mn = mn.max(a);
                mx = mx.max(b);
            }
            if all_fixed {
                let w = fixed + gap * (ncols as f32 - 1.0);
                (w, w)
            } else {
                (mn, mx * ncols as f32 + gap * (ncols as f32 - 1.0))
            }
        } else if s.display.is_table() {
            self.table_intrinsic(it)
        } else {
            self.flow_intrinsic(&kids)
        };
        let mut mn = mn + pbx;
        let mut mx = mx.max(mn - pbx) + pbx;
        if let Some(m) = s.min_width.resolve(None) {
            let m = if s.border_box { m } else { m + pbx };
            mn = mn.max(m);
            mx = mx.max(m);
        }
        if let Some(m) = s.max_width.resolve(None) {
            let m = if s.border_box { m } else { m + pbx };
            mx = mx.min(m).max(pbx);
            mn = mn.min(mx);
        }
        (mn, mx.max(mn))
    }

    fn text_is_blank(&self, n: NodeId) -> bool {
        match &self.dom.nodes[n].kind {
            NodeKind::Text(t) => t.chars().all(|c| c.is_ascii_whitespace()),
            _ => false,
        }
    }

    fn text_intrinsic(&mut self, n: NodeId, s: &Style) -> (f32, f32) {
        let text = match &self.dom.nodes[n].kind {
            NodeKind::Text(t) => transform_text(t, s.text_transform),
            _ => return (0.0, 0.0),
        };
        let font = self.font(s);
        let ls = s.letter_spacing;
        if !s.white_space.collapses() {
            let mut mx = 0.0f32;
            for line in text.split('\n') {
                mx = mx.max(font.measure_spaced(line, ls));
            }
            let mn = if s.white_space.wraps() {
                text.split_whitespace().map(|w| font.measure_spaced(w, ls)).fold(0.0, f32::max)
            } else {
                mx
            };
            return (mn, mx);
        }
        let mut mn = 0.0f32;
        let mut total = 0.0f32;
        let space = font.advance(' ') + s.word_spacing;
        let mut first = true;
        for w in text.split_ascii_whitespace() {
            let ww = font.measure_spaced(w, ls);
            mn = mn.max(ww);
            if !first {
                total += space;
            }
            total += ww;
            first = false;
        }
        if text.starts_with(|c: char| c.is_ascii_whitespace()) && !first {
            total += space;
        }
        if !s.white_space.wraps() {
            mn = total;
        }
        (mn, total)
    }

    fn flow_intrinsic(&mut self, kids: &[Item]) -> (f32, f32) {
        let mut mn = 0.0f32;
        let mut mx = 0.0f32;
        let mut line = 0.0f32;
        let mut line_min_acc = 0.0f32;
        for k in kids {
            if k.style.is_out_of_flow() {
                continue;
            }
            let inline = k.is_inline_level() || k.style.float != Float::None;
            if inline {
                if let ItemKind::Elem(n) = k.kind {
                    if self.dom.tag(n) == "br" {
                        mx = mx.max(line);
                        line = 0.0;
                        continue;
                    }
                }
                let (a, b) = if matches!(k.kind, ItemKind::Elem(_)) && k.style.display == Display::Inline && !self.is_replaced(k) {
                    // Inline element: its content flows with the line.
                    let inner = self.children_items(k.node());
                    let (a, b) = self.flow_intrinsic(&inner);
                    let p = self.pb_x(&k.style, 0.0);
                    let m = self.margins(&k.style, 0.0);
                    (a, b + p + m[1] + m[3])
                } else if let ItemKind::Pseudo(_, _) = k.kind {
                    let font = self.font(&k.style);
                    let t = k.style.content.clone().unwrap_or_default();
                    let w = font.measure(&t) + self.pb_x(&k.style, 0.0);
                    let w = self.spec_width(&k.style, None).unwrap_or(w);
                    (w, w)
                } else {
                    let (a, b) = self.intrinsic(k);
                    let m = self.margins(&k.style, 0.0);
                    (a + m[1] + m[3], b + m[1] + m[3])
                };
                mn = mn.max(a);
                if !k.style.white_space.wraps() && matches!(k.kind, ItemKind::Text(_)) {
                    line_min_acc += a;
                    mn = mn.max(line_min_acc);
                } else {
                    line_min_acc = 0.0;
                }
                line += b;
            } else {
                mx = mx.max(line);
                line = 0.0;
                let (a, b) = self.intrinsic(k);
                let m = self.margins(&k.style, 0.0);
                mn = mn.max(a + m[1] + m[3]);
                mx = mx.max(b + m[1] + m[3]);
            }
        }
        mx = mx.max(line);
        (mn, mx.max(mn))
    }

    // ───────────────────────── box layout ─────────────────────────

    /// Lays out a block-level box. `cbw` is the containing block width, `avail` the space
    /// available for this box (equals cbw for normal flow).
    fn layout_box(&mut self, it: &Item, cbw: f32, cbh: Option<f32>, sizing: Sizing, parent_bfc: &mut Bfc, bx: f32, by: f32) -> Frag {
        // Stop before the kernel stack runs out on very deep pages.
        if self.depth > 400 || orbyt_kernel::stackguard::engine_low() {
            return Frag::new(FragKind::Box);
        }
        self.depth += 1;
        let anon;
        let it = if let ItemKind::Text(_) = it.kind {
            // anonymous block box: inherits text properties only
            let mut st = Style::inherit_from(&it.style);
            st.display = Display::Block;
            anon = Item { kind: it.kind, style: Rc::new(st) };
            &anon
        } else {
            it
        };
        let f = self.layout_box_inner(it, cbw, cbh, sizing, parent_bfc, bx, by);
        self.depth -= 1;
        f
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_box_inner(&mut self, it: &Item, cbw: f32, cbh: Option<f32>, sizing: Sizing, parent_bfc: &mut Bfc, bx: f32, by: f32) -> Frag {
        let s = it.style.clone();
        let m = self.margins(&s, cbw);
        let pad = self.padding(&s, cbw);
        let bw = s.border_w;
        let pbx = pad[1] + pad[3] + bw[1] + bw[3];
        let pby = pad[0] + pad[2] + bw[0] + bw[2];

        // ── width (border box)
        let replaced = self.is_replaced(it);
        let mut rsize: Option<(f32, f32, Option<f32>)> = None;
        let width = match sizing {
            Sizing::Exact(w) => w,
            _ => {
                if let Some(w) = self.spec_width(&s, Some(cbw)) {
                    w
                } else if replaced {
                    let (w, h, ratio) = self.replaced_size(it);
                    rsize = Some((w, h, ratio));
                    let w2 = match (self.spec_height(&s, cbh, cbw), ratio) {
                        (Some(hh), Some(r)) => (hh - pby) * r,
                        _ if self.svg_fills_width(it) => {
                            // <svg viewBox> without width/height: as wide as the available space
                            let avail = match sizing {
                                Sizing::Shrink(a) => a,
                                _ => cbw,
                            };
                            (avail - m[1] - m[3] - pbx).max(0.0)
                        }
                        _ => w,
                    };
                    w2 + pbx
                } else if matches!(s.width, Len::MaxContent) {
                    self.intrinsic(it).1
                } else if matches!(s.width, Len::MinContent) {
                    self.intrinsic(it).0
                } else {
                    match sizing {
                        Sizing::Stretch => (cbw - m[1] - m[3]).max(0.0),
                        Sizing::Shrink(avail) => {
                            let (mn, mx) = self.intrinsic(it);
                            mx.min(avail - m[1] - m[3]).max(mn)
                        }
                        Sizing::Exact(w) => w,
                    }
                }
            }
        };
        let width = if matches!(sizing, Sizing::Exact(_)) { width.max(pbx) } else { self.clamp_w(&s, width, cbw) };
        let content_w = (width - pbx).max(0.0);

        // ── height (definite?)
        let mut fixed_h = self.spec_height(&s, cbh, cbw);
        if let Sizing::Exact(_) = sizing {}
        if fixed_h.is_none() {
            if let Some(r) = s.aspect_ratio.or_else(|| if replaced { rsize.and_then(|x| x.2).or_else(|| self.replaced_size(it).2) } else { None }) {
                if r > 0.0 && (s.aspect_ratio.is_some() || replaced) {
                    let ch = content_w / r;
                    let bb = if s.border_box && s.aspect_ratio.is_some() { width / r } else { ch + pby };
                    fixed_h = Some(bb);
                }
            }
        }
        if replaced && fixed_h.is_none() {
            let (_, h, _) = rsize.unwrap_or_else(|| self.replaced_size(it));
            fixed_h = Some(h + pby);
        }
        let content_h_def = fixed_h.map(|h| (self.clamp_h(&s, h, cbh, cbw) - pby).max(0.0));
        // A replaced element shrunk by max-height keeps its aspect ratio (auto width).
        let width = match (replaced, rsize, content_h_def, fixed_h) {
            (true, Some((_, _, Some(r))), Some(ch), Some(fh)) if r > 0.0 && ch + pby + 0.5 < fh && self.spec_width(&s, Some(cbw)).is_none() && !matches!(sizing, Sizing::Exact(_)) => {
                (ch * r + pbx).min(width)
            }
            _ => width,
        };
        let content_w = (width - pbx).max(0.0);

        let mut frag = Frag::new(FragKind::Box);
        frag.node = match it.kind {
            ItemKind::Elem(n) => Some(n),
            ItemKind::Pseudo(n, _) => Some(n),
            _ => None,
        };
        if matches!(it.kind, ItemKind::Elem(_)) {
            frag.style = Some(s.clone());
        } else {
            frag.style = Some(s.clone());
        }
        frag.w = width;
        frag.clip = s.overflow_x.clips() || s.overflow_y.clips() || (replaced && self.tag(it) != "svg");
        let ox = bw[3] + pad[3];
        let oy = bw[0] + pad[0];

        let pushed_pos = s.is_positioned() && matches!(it.kind, ItemKind::Elem(_));
        if pushed_pos {
            self.pos_stack.push(it.node());
        }

        let mut content_h;
        if replaced {
            if let Some(kind) = self.control_for(it) {
                let mut inner = Frag::new(kind);
                inner.x = ox;
                inner.y = oy;
                inner.w = content_w;
                inner.h = content_h_def.unwrap_or(0.0);
                inner.node = frag.node;
                inner.style = Some(s.clone());
                frag.children.push(inner);
            }
            content_h = content_h_def.unwrap_or(0.0);
            let font = self.font(&s);
            frag.baseline = Some(oy + content_h.min(font.ascent() + 2.0).max(0.0));
            if self.tag(it) == "img" || self.tag(it) == "svg" || self.tag(it) == "video" || self.tag(it) == "canvas" || self.tag(it) == "iframe" {
                frag.baseline = None;
            }
        } else {
            let own_bfc = s.establishes_bfc() || matches!(it.kind, ItemKind::Elem(n) if n == self.dom.html || n == self.dom.body) && false;
            let mut local_bfc = Bfc::default();
            let (bfc, off_x, off_y): (&mut Bfc, f32, f32) = if own_bfc || s.display.is_flex() || s.display.is_grid() {
                (&mut local_bfc, ox, oy)
            } else {
                (parent_bfc, bx + ox, by + oy)
            };
            let is_pseudo = matches!(it.kind, ItemKind::Pseudo(_, _));
            let (kids, h, base) = if let ItemKind::Text(_) = it.kind {
                // anonymous block around a text run (flex/grid item, table cell content)
                let r = self.layout_inline(it, core::slice::from_ref(it), content_w, bfc, off_x, off_y);
                (r.frags, r.height, r.baseline)
            } else if is_pseudo {
                let r = self.layout_flow(it, &[], content_w, content_h_def, bfc, off_x, off_y, own_bfc);
                (r.frags, r.height, r.baseline)
            } else if s.display.is_flex() {
                let (k, h) = self.layout_flex(it, content_w, content_h_def, cbw);
                let b = first_baseline(&k);
                (k, h, b)
            } else if s.display.is_grid() {
                let (k, h) = self.layout_grid(it, content_w, content_h_def);
                let b = first_baseline(&k);
                (k, h, b)
            } else if s.display.is_table() {
                let (k, h) = self.layout_table(it, content_w);
                let b = first_baseline(&k);
                (k, h, b)
            } else {
                let items = if let ItemKind::Pseudo(_, _) = it.kind { Vec::new() } else { self.children_items(it.node()) };
                let r = self.layout_flow(it, &items, content_w, content_h_def, bfc, off_x, off_y, own_bfc);
                (r.frags, r.height, r.baseline)
            };
            content_h = h;
            if own_bfc {
                let fb = local_bfc.bottom();
                if fb > f32::MIN && s.height.is_auto() {
                    content_h = content_h.max(fb);
                }
            }
            for mut k in kids {
                k.x += ox;
                k.y += oy;
                frag.children.push(k);
            }
            frag.baseline = base.map(|b| b + oy);
            if let Some(h) = content_h_def {
                content_h = h;
            }
        }

        // list marker
        if s.display == Display::ListItem && s.list_style != ListStyle::None && !s.list_inside {
            if let ItemKind::Elem(n) = it.kind {
                self.add_marker(&mut frag, n, &s, ox, oy);
            }
        }

        let mut height = content_h + pby;
        if content_h_def.is_none() {
            height = self.clamp_h(&s, height, cbh, cbw);
        }
        frag.h = height;
        if pushed_pos {
            self.pos_stack.pop();
        }
        self.apply_relative(&mut frag, &s, cbw, cbh);
        frag
    }

    fn apply_relative(&self, frag: &mut Frag, s: &Style, cbw: f32, cbh: Option<f32>) {
        if s.position == Position::Relative || s.position == Position::Sticky {
            let l = s.inset[3].resolve(Some(cbw));
            let r = s.inset[1].resolve(Some(cbw));
            let t = s.inset[0].resolve(cbh);
            let b = s.inset[2].resolve(cbh);
            if s.position == Position::Relative {
                frag.dx += l.or_else(|| r.map(|x| -x)).unwrap_or(0.0);
                frag.dy += t.or_else(|| b.map(|x| -x)).unwrap_or(0.0);
            } else {
                frag.sticky_top = t;
            }
        }
        let tx = s.translate.0.resolve(Some(frag.w)).unwrap_or(0.0);
        let ty = s.translate.1.resolve(Some(frag.h)).unwrap_or(0.0);
        frag.dx += tx;
        frag.dy += ty;
        if s.is_positioned() && s.z_index.is_some() {
            frag.z = Some(self.stack_key(frag.node, s.z_index));
        }
    }

    fn add_marker(&mut self, frag: &mut Frag, n: NodeId, s: &Style, ox: f32, oy: f32) {
        let font = self.font(s);
        let lh = s.line_height_px(font.normal_line_height());
        let base = frag.baseline.unwrap_or(oy + (lh - (font.ascent() + font.descent())) / 2.0 + font.ascent());
        match s.list_style {
            ListStyle::Disc | ListStyle::Circle | ListStyle::Square => {
                let size = (s.font_size * 0.36).max(4.0);
                let mut b = Frag::new(FragKind::Bullet { style: s.list_style, color: s.color, size });
                b.w = size;
                b.h = size;
                b.x = ox - size - s.font_size * 0.55;
                b.y = base - font.ascent() * 0.36 - size / 2.0;
                frag.children.push(b);
            }
            _ => {
                let idx = self.list_index(n);
                let label = alloc::format!("{}.", list_label(idx, s.list_style));
                let w = font.measure(&label) + font.advance(' ');
                let mut t = Frag::new(FragKind::Text {
                    text: label,
                    font,
                    color: s.color,
                    deco: 0,
                    deco_color: s.color,
                    ascent: font.ascent(),
                    spacing: 0.0,
                });
                t.w = w;
                t.h = font.ascent() + font.descent();
                t.x = ox - w;
                t.y = base - font.ascent();
                frag.children.push(t);
            }
        }
    }

    fn list_index(&self, n: NodeId) -> i32 {
        let d = self.dom;
        let Some(p) = d.nodes[n].parent else { return 1 };
        let start = d.attr(p, "start").and_then(|v| v.trim().parse::<i32>().ok()).unwrap_or(1);
        let reversed = d.attr(p, "reversed").is_some();
        let lis: Vec<NodeId> = d.nodes[p].children.iter().copied().filter(|&c| d.tag(c) == "li").collect();
        let pos = lis.iter().position(|&c| c == n).unwrap_or(0) as i32;
        if let Some(v) = d.attr(n, "value").and_then(|v| v.trim().parse::<i32>().ok()) {
            return v;
        }
        if reversed {
            let total = lis.len() as i32;
            d.attr(p, "start").and_then(|v| v.trim().parse::<i32>().ok()).unwrap_or(total) - pos
        } else {
            start + pos
        }
    }

    // ───────────────────────── block flow ─────────────────────────

    #[allow(clippy::too_many_arguments)]
    fn layout_flow(&mut self, owner: &Item, items: &[Item], cw: f32, ch: Option<f32>, bfc: &mut Bfc, off_x: f32, off_y: f32, own_bfc: bool) -> FlowResult {
        let s = owner.style.clone();
        let mut frags: Vec<Frag> = Vec::new();
        let mut cursor = 0.0f32;
        let mut prev_mb: Option<f32> = None; // pending bottom margin to collapse
        let mut baseline: Option<f32> = None;
        let mut i = 0;
        let pad = self.padding(&s, cw);
        let collapse_top = !own_bfc && s.border_w[0] == 0.0 && pad[0] == 0.0;
        let _ = collapse_top;
        // Pseudo element as the box: its content is text.
        if let ItemKind::Pseudo(_, _) = owner.kind {
            let txt = s.content.clone().unwrap_or_default();
            if !txt.is_empty() {
                let r = self.layout_inline_items(&[IItem::Text { text: txt, style: s.clone(), node: owner.node() }], &s, cw, bfc, off_x, off_y);
                return FlowResult { frags: r.frags, height: r.height, baseline: r.baseline };
            }
            return FlowResult { frags, height: 0.0, baseline: None };
        }
        while i < items.len() {
            let it = &items[i];
            if it.is_inline_level() || (it.out_of_flow() && run_continues(items, i)) {
                // Collect an inline run (floats / abs boxes inside it travel along).
                let mut j = i;
                while j < items.len() && (items[j].is_inline_level() || (items[j].out_of_flow() && run_continues(items, j))) {
                    j += 1;
                }
                let run = &items[i..j];
                i = j;
                let only_ws = run.iter().all(|r| match r.kind {
                    ItemKind::Text(t) => self.text_is_blank(t) && r.style.white_space.collapses(),
                    _ => false,
                });
                if only_ws {
                    continue;
                }
                let y = cursor + prev_mb.take().map(|m| m.max(0.0)).unwrap_or(0.0);
                let saved_cbh = core::mem::replace(&mut self.inline_cbh, ch);
                let r = self.layout_inline(owner, run, cw, bfc, off_x, off_y + y);
                self.inline_cbh = saved_cbh;
                for mut f in r.frags {
                    f.y += y;
                    frags.push(f);
                }
                if baseline.is_none() {
                    baseline = r.baseline.map(|b| b + y);
                }
                if r.height > 0.0 {
                    cursor = y + r.height;
                } else {
                    cursor = y;
                }
                continue;
            }
            i += 1;
            let cs = it.style.clone();
            if cs.is_out_of_flow() {
                let holder = self.holder_frag(it, cursor + prev_mb.unwrap_or(0.0).max(0.0), 0.0);
                frags.push(holder);
                continue;
            }
            if cs.float != Float::None {
                let f = self.place_float(it, cw, bfc, off_x, off_y + cursor);
                let mut f = f;
                f.x -= off_x;
                f.y -= off_y;
                frags.push(f);
                continue;
            }
            // clear
            if cs.clear != Clear::None {
                let cy = bfc.clear_y(cs.clear);
                if cy > f32::MIN {
                    let local = cy - off_y;
                    let pending = prev_mb.unwrap_or(0.0).max(0.0);
                    if local > cursor + pending {
                        cursor = local;
                        prev_mb = None;
                    }
                }
            }
            let m = self.margins(&cs, cw);
            let mt = m[0];
            let collapsed_top = match prev_mb {
                Some(pm) => collapse(pm, mt),
                None => mt,
            };
            let y = cursor + collapsed_top;
            // Boxes that establish a BFC sit beside floats.
            let mut x_off = 0.0;
            let mut avail = cw;
            if cs.establishes_bfc() && !bfc.floats.is_empty() {
                let (l, r) = bfc.band(off_y + y, 1.0, off_x, off_x + cw);
                x_off = l - off_x;
                avail = (r - l).max(0.0);
            }
            let auto_l = cs.margin[3].is_auto();
            let auto_r = cs.margin[1].is_auto();
            let mut f = self.layout_box(it, avail, ch, Sizing::Stretch, bfc, off_x + x_off + m[3], off_y + y);
            // Horizontal position: margins, auto margins centering.
            let free = avail - f.w - m[1] - m[3];
            let mut x = x_off + m[3];
            if auto_l && auto_r {
                x = x_off + (avail - f.w) / 2.0;
            } else if auto_l {
                x = x_off + free + m[3];
            } else if s.center_blocks && m[1] == 0.0 && m[3] == 0.0 && f.w < avail {
                x = x_off + (avail - f.w) / 2.0;
            }
            f.x = x;
            f.y = y;
            let empty = f.h == 0.0 && f.children.is_empty();
            if baseline.is_none() {
                baseline = f.baseline.map(|b| b + y);
            }
            if empty {
                // Margins collapse through empty boxes.
                prev_mb = Some(collapse(collapsed_top, m[2]));
                frags.push(f);
                continue;
            }
            cursor = y + f.h;
            prev_mb = Some(m[2]);
            frags.push(f);
        }
        let mut height = cursor + prev_mb.map(|m| m.max(0.0)).unwrap_or(0.0);
        if own_bfc {
            let fb = bfc.bottom();
            if fb > f32::MIN {
                height = height.max(fb - off_y);
            }
        }
        if let Some(h) = ch {
            let _ = h;
        }
        FlowResult { frags, height, baseline }
    }

    fn holder_frag(&mut self, it: &Item, y: f32, x: f32) -> Frag {
        let id = self.next_holder;
        self.next_holder += 1;
        let fixed = it.style.position == Position::Fixed;
        let cb = if fixed { None } else { self.pos_stack.last().copied() };
        self.pending.push(AbsPending { item: it.clone(), holder: id, cb, fixed });
        let mut f = Frag::new(FragKind::AbsHolder(id));
        f.x = x;
        f.y = y;
        f
    }

    fn place_float(&mut self, it: &Item, cw: f32, bfc: &mut Bfc, off_x: f32, y: f32) -> Frag {
        let s = it.style.clone();
        let m = self.margins(&s, cw);
        let mut tmp_bfc = Bfc::default();
        let mut f = self.layout_box(it, cw, None, Sizing::Shrink(cw), &mut tmp_bfc, 0.0, 0.0);
        let ow = f.w + m[1] + m[3];
        let oh = f.h + m[0] + m[2];
        let left = s.float == Float::Left;
        let mut fy = y;
        if s.clear != Clear::None {
            let cy = bfc.clear_y(s.clear);
            if cy > fy {
                fy = cy;
            }
        }
        // Find a y where it fits.
        for _ in 0..64 {
            let (l, r) = bfc.band(fy, oh, off_x, off_x + cw);
            if r - l >= ow - 0.5 || (l <= off_x + 0.5 && r >= off_x + cw - 0.5) {
                let fx = if left { l } else { r - ow };
                f.x = fx + m[3];
                f.y = fy + m[0];
                bfc.floats.push((left, fx, fx + ow, fy, fy + oh));
                return f;
            }
            // move below the lowest float bottom that intersects
            let next = bfc
                .floats
                .iter()
                .filter(|fl| fl.3 <= fy + oh && fl.4 > fy)
                .map(|fl| fl.4)
                .fold(f32::MAX, f32::min);
            if next == f32::MAX {
                break;
            }
            fy = next;
        }
        let fx = if left { off_x } else { off_x + cw - ow };
        f.x = fx + m[3];
        f.y = fy + m[0];
        bfc.floats.push((left, fx, fx + ow, fy, fy + oh));
        f
    }

    // ───────────────────────── inline formatting ─────────────────────────

    fn layout_inline(&mut self, owner: &Item, run: &[Item], cw: f32, bfc: &mut Bfc, off_x: f32, off_y: f32) -> InlineResult {
        let mut iitems: Vec<IItem> = Vec::new();
        for r in run {
            self.flatten_inline(r, &mut iitems, 0);
        }
        self.layout_inline_items(&iitems, &owner.style, cw, bfc, off_x, off_y)
    }

    fn flatten_inline(&mut self, it: &Item, out: &mut Vec<IItem>, depth: usize) {
        if orbyt_kernel::stackguard::engine_low() {
            return;
        }
        match it.kind {
            ItemKind::Text(n) => {
                if let NodeKind::Text(t) = &self.dom.nodes[n].kind {
                    let parent = self.dom.nodes[n].parent.unwrap_or(n);
                    out.push(IItem::Text { text: transform_text(t, it.style.text_transform), style: it.style.clone(), node: parent });
                }
            }
            ItemKind::Pseudo(n, _) => {
                if it.style.out_of_flow_or_block() {
                    out.push(IItem::Atomic(it.clone()));
                    return;
                }
                let t = it.style.content.clone().unwrap_or_default();
                let has_box = it.style.bg.a > 0 || it.style.border_w.iter().any(|&b| b > 0.0) || self.pb_x(&it.style, 0.0) > 0.0;
                if has_box {
                    out.push(IItem::Open(it.clone()));
                }
                if !t.is_empty() {
                    out.push(IItem::Text { text: transform_text(&t, it.style.text_transform), style: it.style.clone(), node: n });
                }
                if has_box {
                    out.push(IItem::Close(it.clone()));
                }
            }
            ItemKind::Elem(n) => {
                let s = &it.style;
                if s.float != Float::None {
                    out.push(IItem::Float(it.clone()));
                    return;
                }
                if s.is_out_of_flow() {
                    out.push(IItem::Abs(it.clone()));
                    return;
                }
                let tag = self.dom.tag(n);
                if tag == "br" {
                    out.push(IItem::Br(it.style.clone()));
                    return;
                }
                if tag == "wbr" {
                    out.push(IItem::Wbr);
                    return;
                }
                if s.display == Display::Inline && !self.is_replaced(it) && depth < 48 {
                    out.push(IItem::Open(it.clone()));
                    let kids = self.children_items(n);
                    for k in &kids {
                        if k.is_inline_level() || k.out_of_flow() {
                            self.flatten_inline(k, out, depth + 1);
                        } else {
                            // Block inside inline: treat as an atomic line-breaking box.
                            out.push(IItem::BlockInInline(k.clone()));
                        }
                    }
                    out.push(IItem::Close(it.clone()));
                    return;
                }
                out.push(IItem::Atomic(it.clone()));
            }
        }
    }

    #[allow(unused_assignments)]
    fn layout_inline_items(&mut self, items: &[IItem], owner: &Style, cw: f32, bfc: &mut Bfc, off_x: f32, off_y: f32) -> InlineResult {
        let mut lb = LineBuilder::new(owner, cw);
        let strut_font = self.font(owner);
        lb.strut(owner, strut_font);
        let mut y = 0.0f32;
        let indent = owner.text_indent.resolve(Some(cw)).unwrap_or(0.0);
        lb.cur_x = indent;
        let (mut line_l, mut line_r) = bfc.band(off_y, strut_font.normal_line_height(), off_x, off_x + cw);
        lb.set_bounds(line_l - off_x, line_r - off_x);
        let mut lines: Vec<Line> = Vec::new();
        let mut floats_out: Vec<Frag> = Vec::new();
        let mut open_stack: Vec<(Item, f32)> = Vec::new();
        #[allow(unused_assignments)]
        let mut last_space = true; // collapse leading spaces
        let mut pending_frags: Vec<Frag> = Vec::new();

        macro_rules! new_line {
            ($forced:expr) => {{
                let line = lb.finish($forced);
                y += line.height;
                lines.push(line);
                let probe = strut_font.normal_line_height();
                let (l, r) = bfc.band(off_y + y, probe, off_x, off_x + cw);
                line_l = l;
                line_r = r;
                lb.reset(owner, strut_font);
                lb.set_bounds(line_l - off_x, line_r - off_x);
                // reopen inline boxes that continue on the next line
                for (oi, _) in open_stack.iter() {
                    lb.push_open_continuation(oi.clone());
                }
                last_space = true;
            }};
        }

        for ii in items {
            match ii {
                IItem::Text { text, style, node } => {
                    let font = self.font(style);
                    let ws = style.white_space;
                    let ls = style.letter_spacing;
                    let space_w = font.advance(' ') + style.word_spacing + ls;
                    if ws.collapses() {
                        let keep_nl = ws.keeps_newlines();
                        let mut segs: Vec<(&str, bool, bool)> = Vec::new(); // (word, space_before, newline_before)
                        let mut space_before = false;
                        let mut nl_before = false;
                        let mut start: Option<usize> = None;
                        for (bi, ch) in text.char_indices() {
                            if ch == ' ' || ch == '\t' || ch == '\n' || ch == '\r' || ch == '\u{c}' {
                                if let Some(st) = start.take() {
                                    segs.push((&text[st..bi], space_before, nl_before));
                                    nl_before = false;
                                }
                                if ch == '\n' && keep_nl {
                                    nl_before = true;
                                    space_before = false;
                                } else {
                                    space_before = true;
                                }
                            } else if start.is_none() {
                                start = Some(bi);
                            }
                        }
                        if let Some(st) = start {
                            segs.push((&text[st..], space_before, nl_before));
                            space_before = false;
                        }
                        for (word, sp, nl) in segs {
                            if nl {
                                new_line!(true);
                            }
                            let lead = sp && !last_space;
                            let ww = font.measure_spaced(word, ls);
                            let lead_w = if lead { space_w } else { 0.0 };
                            if ws.wraps() && lb.has_content() && lb.cur_x + lead_w + ww > lb.right + 0.01 {
                                new_line!(false);
                                lb.add_text(word, false, 0.0, ww, style, font, *node);
                            } else {
                                lb.add_text(word, lead, lead_w, ww, style, font, *node);
                            }
                            last_space = false;
                        }
                        if space_before && !last_space {
                            // trailing space: becomes the leading space of the next word
                            lb.add_trailing_space(space_w);
                            last_space = true;
                        }
                    } else {
                        // pre / pre-wrap: keep spaces, break at newlines
                        let mut first = true;
                        for line in text.split('\n') {
                            if !first {
                                new_line!(true);
                            }
                            first = false;
                            let line = line.replace('\t', "        ").replace('\r', "");
                            if line.is_empty() {
                                continue;
                            }
                            if ws.wraps() {
                                // break at spaces when needed
                                let mut rest: &str = &line;
                                while !rest.is_empty() {
                                    let take = fit_prefix(rest, font, ls, (lb.right - lb.cur_x).max(0.0), lb.has_content());
                                    if take == 0 {
                                        new_line!(false);
                                        continue;
                                    }
                                    let part = &rest[..take];
                                    let w = font.measure_spaced(part, ls);
                                    lb.add_text(part, false, 0.0, w, style, font, *node);
                                    rest = &rest[take..];
                                    if !rest.is_empty() {
                                        new_line!(false);
                                    }
                                }
                            } else {
                                let w = font.measure_spaced(&line, ls);
                                lb.add_text(&line, false, 0.0, w, style, font, *node);
                            }
                        }
                        last_space = false;
                    }
                }
                IItem::Br(st) => {
                    let f = self.font(st);
                    lb.strut(st, f);
                    new_line!(true);
                }
                IItem::Wbr => lb.allow_break(),
                IItem::Open(it) => {
                    let m = self.margins(&it.style, cw);
                    let p = self.padding(&it.style, cw);
                    let lw = m[3] + p[3] + it.style.border_w[3];
                    if lw > 0.0 && lb.has_content() && lb.cur_x + lw > lb.right && it.style.white_space.wraps() {
                        new_line!(false);
                    }
                    let f = self.font(&it.style);
                    lb.strut(&it.style, f);
                    lb.open(it.clone(), lw);
                    open_stack.push((it.clone(), lw));
                    if lw > 0.0 {
                        last_space = false;
                    }
                }
                IItem::Close(it) => {
                    let m = self.margins(&it.style, cw);
                    let p = self.padding(&it.style, cw);
                    let rw = m[1] + p[1] + it.style.border_w[1];
                    lb.close(it.node(), rw, it);
                    if let Some(pos) = open_stack.iter().rposition(|(o, _)| o.node() == it.node() && o.kind == it.kind) {
                        open_stack.remove(pos);
                    }
                }
                IItem::BlockInInline(it) => {
                    if lb.has_content() {
                        new_line!(true);
                    }
                    let m = self.margins(&it.style, cw);
                    let mut tmp = Bfc::default();
                    let icbh = self.inline_cbh;
                    let f = self.layout_box(it, cw, icbh, Sizing::Stretch, &mut tmp, 0.0, 0.0);
                    let oh = f.h + m[0] + m[2];
                    let mut x = m[3];
                    if owner.center_blocks && m[1] == 0.0 && m[3] == 0.0 && f.w < cw {
                        x = (cw - f.w) / 2.0;
                    }
                    let w = f.w;
                    lines.push(Line {
                        items: alloc::vec![Placed::Atomic { frag: f, valign: VAlign::Top, mt: m[0], mb: m[2], x }],
                        ascent: oh,
                        descent: 0.0,
                        height: oh,
                        width: w,
                        left: 0.0,
                        right: cw,
                        has_content: true,
                    });
                    y += oh;
                    let (l, r) = bfc.band(off_y + y, strut_font.normal_line_height(), off_x, off_x + cw);
                    lb.reset(owner, strut_font);
                    lb.set_bounds(l - off_x, r - off_x);
                    for (oi, _) in open_stack.iter() {
                        lb.push_open_continuation(oi.clone());
                    }
                    last_space = true;
                }
                IItem::Atomic(it) => {
                    let block = false;
                    if block && lb.has_content() {
                        new_line!(true);
                    }
                    let m = self.margins(&it.style, cw);
                    let mut tmp = Bfc::default();
                    let sizing = if block { Sizing::Stretch } else { Sizing::Shrink((lb.right - lb.left).max(0.0)) };
                    let icbh = self.inline_cbh;
                    let f = self.layout_box(it, cw, icbh, sizing, &mut tmp, 0.0, 0.0);
                    let ow = f.w + m[1] + m[3];
                    let nowrap_ctx = !owner.white_space.wraps();
                    if !nowrap_ctx && lb.has_content() && lb.cur_x + ow > lb.right + 0.01 {
                        new_line!(false);
                    }
                    lb.add_atomic(f, m, &it.style);
                    last_space = false;
                    if block {
                        new_line!(true);
                    }
                }
                IItem::Float(it) => {
                    let line_top = off_y + y;
                    let f = self.place_float(it, cw, bfc, off_x, line_top);
                    let mut f = f;
                    f.x -= off_x;
                    f.y -= off_y;
                    floats_out.push(f);
                    let (l, r) = bfc.band(off_y + y, strut_font.normal_line_height(), off_x, off_x + cw);
                    lb.set_bounds(l - off_x, r - off_x);
                    if lb.cur_x < lb.left {
                        lb.shift_to(lb.left);
                    }
                }
                IItem::Abs(it) => {
                    let h = self.holder_frag(it, y, lb.cur_x);
                    pending_frags.push(h);
                }
            }
        }
        if lb.has_content() || lb.has_boxes() || lines.is_empty() && lb.forced_once {
            let line = lb.finish(true);
            y += line.height;
            lines.push(line);
        }
        // Emit fragments.
        let mut frags: Vec<Frag> = Vec::new();
        let mut ly = 0.0f32;
        let mut baseline = None;
        let last_idx = lines.len().saturating_sub(1);
        for (li, line) in lines.into_iter().enumerate() {
            let align = if owner.text_align == TextAlign::Justify && li == last_idx { TextAlign::Left } else { owner.text_align };
            let shift = match align {
                TextAlign::Center => ((line.right - line.left) - line.width).max(0.0) / 2.0,
                TextAlign::Right => ((line.right - line.left) - line.width).max(0.0),
                _ => 0.0,
            };
            if baseline.is_none() && line.has_content {
                baseline = Some(ly + line.ascent);
            }
            let lh = line.height;
            line.emit(&mut frags, ly, shift, self);
            ly += lh;
        }
        frags.extend(floats_out);
        frags.extend(pending_frags);
        InlineResult { frags, height: y, baseline }
    }

    // ───────────────────────── flexbox ─────────────────────────

    fn layout_flex(&mut self, owner: &Item, cw: f32, ch: Option<f32>, _cbw: f32) -> (Vec<Frag>, f32) {
        let s = owner.style.clone();
        let row = s.flex_dir.is_row();
        let kids = self.children_items(owner.node());
        let mut items: Vec<Item> = Vec::new();
        let mut out_frags: Vec<Frag> = Vec::new();
        for k in kids {
            if k.style.is_out_of_flow() {
                let h = self.holder_frag(&k, 0.0, 0.0);
                out_frags.push(h);
                continue;
            }
            if let ItemKind::Text(t) = k.kind {
                if self.text_is_blank(t) {
                    continue;
                }
                items.push(anon_text(&k));
                continue;
            }
            items.push(k);
        }
        // order
        let mut order: Vec<usize> = (0..items.len()).collect();
        order.sort_by_key(|&i| items[i].style.order);
        if s.flex_dir.is_reverse() {
            order.reverse();
        }
        let main_size = if row { Some(cw) } else { ch };
        let gap_main = if row { s.col_gap.resolve(Some(cw)).unwrap_or(0.0) } else { s.row_gap.resolve(Some(cw)).unwrap_or(0.0) };
        let gap_cross = if row { s.row_gap.resolve(Some(cw)).unwrap_or(0.0) } else { s.col_gap.resolve(Some(cw)).unwrap_or(0.0) };

        struct FI {
            idx: usize,
            base: f32,
            hyp: f32,
            min: f32,
            max: f32,
            m: [f32; 4],
            auto_m: [bool; 4],
            target: f32,
            frozen: bool,
            frag: Option<Frag>,
            cross: f32,
        }
        let mut fis: Vec<FI> = Vec::new();
        for &i in &order {
            let it = &items[i];
            let st = it.style.clone();
            let m = self.margins(&st, cw);
            let auto_m = [st.margin[0].is_auto(), st.margin[1].is_auto(), st.margin[2].is_auto(), st.margin[3].is_auto()];
            let pb_main = if row { self.pb_x(&st, cw) } else { self.pb_y(&st, cw) };
            // flex base size (border box)
            let basis = match st.basis {
                Len::Auto => None,
                l => l.resolve(main_size).map(|v| if st.border_box { v } else { v + pb_main }),
            };
            let base = if let Some(b) = basis {
                b
            } else if row {
                if let Some(w) = self.spec_width(&st, Some(cw)) {
                    w
                } else {
                    self.intrinsic(it).1
                }
            } else if let Some(h) = self.spec_height(&st, ch, cw) {
                h
            } else {
                // content height at the cross size
                let cross_w = self.flex_cross_width(it, cw, &s);
                let mut tmp = Bfc::default();
                let f = self.layout_box(it, cw, None, Sizing::Exact(cross_w), &mut tmp, 0.0, 0.0);
                f.h
            };
            // min / max main
            let (min_main, max_main) = if row {
                let pbx = self.pb_x(&st, cw);
                let auto_min = if st.min_width.is_auto() && !st.overflow_x.clips() {
                    let mc = self.intrinsic(it).0;
                    match self.spec_width(&st, Some(cw)) {
                        Some(w) => mc.min(w),
                        None => mc,
                    }
                } else {
                    st.min_width.resolve(Some(cw)).map(|v| if st.border_box { v } else { v + pbx }).unwrap_or(0.0)
                };
                let mx = st.max_width.resolve(Some(cw)).map(|v| if st.border_box { v } else { v + pbx }).unwrap_or(INF);
                (auto_min, mx)
            } else {
                let pby = self.pb_y(&st, cw);
                let auto_min = if st.min_height.is_auto() && !st.overflow_y.clips() {
                    // content height at the cross size
                    let cross_w = self.flex_cross_width(it, cw, &s);
                    let mut tmp = Bfc::default();
                    let f = self.layout_box(it, cw, None, Sizing::Exact(cross_w), &mut tmp, 0.0, 0.0);
                    let c = f.h;
                    match self.spec_height(&st, ch, cw) {
                        Some(h) => c.min(h),
                        None => c,
                    }
                } else {
                    0.0
                };
                let mn = st.min_height.resolve(ch).map(|v| if st.border_box { v } else { v + pby }).unwrap_or(auto_min);
                let mx = st.max_height.resolve(ch).map(|v| if st.border_box { v } else { v + pby }).unwrap_or(INF);
                (mn, mx)
            };
            let hyp = base.max(min_main).min(max_main.max(min_main));
            fis.push(FI { idx: i, base, hyp, min: min_main, max: max_main, m, auto_m, target: hyp, frozen: false, frag: None, cross: 0.0 });
        }
        let mm = |fi: &FI| if row { fi.m[1] + fi.m[3] } else { fi.m[0] + fi.m[2] };

        // lines
        let mut lines: Vec<Vec<usize>> = Vec::new();
        {
            let limit = main_size.unwrap_or(INF);
            let mut cur: Vec<usize> = Vec::new();
            let mut used = 0.0f32;
            for (k, fi) in fis.iter().enumerate() {
                let outer = fi.hyp + mm(fi);
                let add = if cur.is_empty() { outer } else { outer + gap_main };
                if s.flex_wrap && !cur.is_empty() && used + add > limit + 0.5 {
                    lines.push(core::mem::take(&mut cur));
                    used = 0.0;
                    cur.push(k);
                    used += outer;
                } else {
                    cur.push(k);
                    used += add;
                }
            }
            if !cur.is_empty() {
                lines.push(cur);
            }
        }

        // resolve flexible lengths per line
        let container_main = main_size;
        for line in &lines {
            let Some(cm) = container_main else {
                for &k in line {
                    fis[k].target = fis[k].hyp;
                }
                continue;
            };
            let gaps = gap_main * (line.len().saturating_sub(1)) as f32;
            let sum_hyp: f32 = line.iter().map(|&k| fis[k].hyp + mm(&fis[k])).sum::<f32>() + gaps;
            let growing = sum_hyp < cm;
            for &k in line {
                let it = &items[fis[k].idx];
                let factor = if growing { it.style.grow } else { it.style.shrink };
                fis[k].frozen = factor == 0.0 || (growing && fis[k].base > fis[k].hyp) || (!growing && fis[k].base < fis[k].hyp);
                fis[k].target = fis[k].hyp;
            }
            for _ in 0..6 {
                let used: f32 = line.iter().map(|&k| if fis[k].frozen { fis[k].target } else { fis[k].base } + mm(&fis[k])).sum::<f32>() + gaps;
                let mut free = cm - used;
                let unfrozen: Vec<usize> = line.iter().copied().filter(|&k| !fis[k].frozen).collect();
                if unfrozen.is_empty() {
                    break;
                }
                let mut total_violation = 0.0f32;
                if growing {
                    let sum_g: f32 = unfrozen.iter().map(|&k| items[fis[k].idx].style.grow).sum();
                    if sum_g < 1.0 {
                        free *= sum_g.max(0.0);
                    }
                    for &k in &unfrozen {
                        let g = items[fis[k].idx].style.grow;
                        let t = fis[k].base + if sum_g > 0.0 { free * g / sum_g } else { 0.0 };
                        let c = t.max(fis[k].min).min(fis[k].max.max(fis[k].min));
                        total_violation += c - t;
                        fis[k].target = c;
                    }
                } else {
                    let sum_s: f32 = unfrozen.iter().map(|&k| items[fis[k].idx].style.shrink * fis[k].base).sum();
                    for &k in &unfrozen {
                        let sc = items[fis[k].idx].style.shrink * fis[k].base;
                        let t = fis[k].base + if sum_s > 0.0 { free * sc / sum_s } else { 0.0 };
                        let c = t.max(fis[k].min).min(fis[k].max.max(fis[k].min));
                        total_violation += c - t;
                        fis[k].target = c;
                    }
                }
                if total_violation.abs() < 0.01 {
                    for &k in &unfrozen {
                        fis[k].frozen = true;
                    }
                    break;
                }
                for &k in &unfrozen {
                    let t = fis[k].target;
                    let clamped_min = (t - fis[k].min).abs() < 0.01 && total_violation > 0.0;
                    let clamped_max = (t - fis[k].max).abs() < 0.01 && total_violation < 0.0;
                    if clamped_min || clamped_max {
                        fis[k].frozen = true;
                    }
                }
            }
        }

        // layout items at their main size, measure cross sizes
        for fi in fis.iter_mut() {
            let it = items[fi.idx].clone();
            let mut tmp = Bfc::default();
            let f = if row {
                self.layout_box(&it, cw, ch, Sizing::Exact(fi.target.max(0.0)), &mut tmp, 0.0, 0.0)
            } else {
                let cross_w = self.flex_cross_width(&it, cw, &s);
                let mut f = self.layout_box(&it, cw, Some(fi.target), Sizing::Exact(cross_w), &mut tmp, 0.0, 0.0);
                if (f.h - fi.target).abs() > 0.5 {
                    let st = it.style.clone();
                    let needs = st.grow > 0.0 || st.shrink > 0.0 && f.h > fi.target || !st.basis.is_auto();
                    if needs {
                        f = self.relayout_height(&it, cw, cross_w, fi.target);
                    }
                }
                f
            };
            fi.cross = if row { f.h + fi.m[0] + fi.m[2] } else { f.w + fi.m[1] + fi.m[3] };
            if !row {
                fi.target = f.h;
            }
            fi.frag = Some(f);
        }

        // line cross sizes
        let mut line_cross: Vec<f32> = lines.iter().map(|l| l.iter().map(|&k| fis[k].cross).fold(0.0, f32::max)).collect();
        let definite_cross = if row { ch } else { Some(cw) };
        if lines.len() == 1 {
            if let Some(dc) = definite_cross {
                line_cross[0] = dc;
            }
        }
        // align-content: stretch distributes extra space among lines
        let total_cross: f32 = line_cross.iter().sum::<f32>() + gap_cross * (lines.len().saturating_sub(1)) as f32;
        let mut cross_offset = 0.0f32;
        let mut cross_between = gap_cross;
        if let (Some(dc), true) = (definite_cross, lines.len() > 1) {
            let free = dc - total_cross;
            if free > 0.0 {
                match s.align_content {
                    Justify::Normal | Justify::Stretch => {
                        let add = free / lines.len() as f32;
                        for c in line_cross.iter_mut() {
                            *c += add;
                        }
                    }
                    Justify::Center => cross_offset = free / 2.0,
                    Justify::End => cross_offset = free,
                    Justify::SpaceBetween => cross_between += free / (lines.len() - 1) as f32,
                    Justify::SpaceAround => {
                        let g = free / lines.len() as f32;
                        cross_offset = g / 2.0;
                        cross_between += g;
                    }
                    Justify::SpaceEvenly => {
                        let g = free / (lines.len() + 1) as f32;
                        cross_offset = g;
                        cross_between += g;
                    }
                    Justify::Start => {}
                }
            }
        }

        // place
        let mut frags = out_frags;
        let mut cross_pos = cross_offset;
        let mut used_cross_total = 0.0f32;
        for (li, line) in lines.iter().enumerate() {
            let lc = line_cross[li];
            let gaps = gap_main * (line.len().saturating_sub(1)) as f32;
            let used: f32 = line.iter().map(|&k| fis[k].target + mm(&fis[k])).sum::<f32>() + gaps;
            let avail_main = container_main.unwrap_or(used);
            let mut free = avail_main - used;
            // auto margins absorb free space first
            let auto_count: usize = line.iter().map(|&k| {
                let a = fis[k].auto_m;
                if row { a[1] as usize + a[3] as usize } else { a[0] as usize + a[2] as usize }
            }).sum();
            let auto_each = if auto_count > 0 && free > 0.0 { free / auto_count as f32 } else { 0.0 };
            if auto_count > 0 {
                free = 0.0;
            }
            let n = line.len() as f32;
            let (mut pos, between) = match s.justify {
                Justify::Center => (free / 2.0, 0.0),
                Justify::End => (free, 0.0),
                Justify::SpaceBetween if n > 1.0 && free > 0.0 => (0.0, free / (n - 1.0)),
                Justify::SpaceAround if free > 0.0 => (free / n / 2.0, free / n),
                Justify::SpaceEvenly if free > 0.0 => (free / (n + 1.0), free / (n + 1.0)),
                _ => (0.0, 0.0),
            };
            if s.flex_dir.is_reverse() && container_main.is_some() && matches!(s.justify, Justify::Normal | Justify::Start) {
                pos = free;
            }
            for (pi, &k) in line.iter().enumerate() {
                let it = items[fis[k].idx].clone();
                let st = it.style.clone();
                let mut f = fis[k].frag.take().unwrap();
                let m = fis[k].m;
                let a = fis[k].auto_m;
                let (ms, me) = if row { (m[3], m[1]) } else { (m[0], m[2]) };
                let (as_, ae) = if row { (a[3], a[1]) } else { (a[0], a[2]) };
                let lead = ms + if as_ { auto_each } else { 0.0 };
                let trail = me + if ae { auto_each } else { 0.0 };
                pos += lead;
                // cross alignment
                let align = match st.align_self {
                    Align::Auto => s.align_items,
                    a => a,
                };
                let (cms, cme) = if row { (m[0], m[2]) } else { (m[3], m[1]) };
                let cross_auto = if row { st.height.is_auto() } else { st.width.is_auto() };
                let item_cross = if row { f.h } else { f.w };
                let mut cpos = cms;
                match align {
                    Align::Normal | Align::Stretch | Align::Auto if cross_auto => {
                        let target = (lc - cms - cme).max(0.0);
                        if row && (f.h - target).abs() > 0.5 {
                            let target = self.clamp_h(&st, target, ch, cw);
                            f = self.relayout_height(&it, cw, f.w, target);
                        } else if !row && (f.w - target).abs() > 0.5 {
                            let mut tmp = Bfc::default();
                            let tw = self.clamp_w(&st, target, cw);
                            let mut nf = self.layout_box(&it, cw, Some(fis[k].target), Sizing::Exact(tw), &mut tmp, 0.0, 0.0);
                            if (nf.h - fis[k].target).abs() > 0.5 && (st.grow > 0.0 || !st.basis.is_auto()) {
                                nf = self.relayout_height(&it, cw, tw, fis[k].target);
                            }
                            f = nf;
                        }
                    }
                    Align::Center => cpos = cms + (lc - cms - cme - item_cross) / 2.0,
                    Align::End => cpos = lc - cme - item_cross,
                    _ => {}
                }
                if row {
                    f.x = pos;
                    f.y = cross_pos + cpos;
                    pos += f.w + trail;
                } else {
                    f.y = pos;
                    f.x = cross_pos + cpos;
                    pos += f.h + trail;
                }
                if pi + 1 < line.len() {
                    pos += gap_main + between;
                }
                frags.push(f);
            }
            used_cross_total = cross_pos + lc;
            cross_pos += lc + cross_between;
        }
        let height = if row {
            ch.unwrap_or(used_cross_total)
        } else {
            match ch {
                Some(h) => h,
                None => frags.iter().filter(|f| !matches!(f.kind, FragKind::AbsHolder(_))).map(|f| f.y + f.h).fold(0.0, f32::max)
                    + fis.iter().map(|fi| fi.m[2]).last().unwrap_or(0.0),
            }
        };
        (frags, height)
    }

    fn flex_cross_width(&mut self, it: &Item, cw: f32, container: &Style) -> f32 {
        let st = it.style.clone();
        let m = self.margins(&st, cw);
        if let Some(w) = self.spec_width(&st, Some(cw)) {
            return self.clamp_w(&st, w, cw);
        }
        let align = match st.align_self {
            Align::Auto => container.align_items,
            a => a,
        };
        let avail = (cw - m[1] - m[3]).max(0.0);
        if matches!(align, Align::Stretch | Align::Normal) && !st.margin[1].is_auto() && !st.margin[3].is_auto() {
            self.clamp_w(&st, avail, cw)
        } else {
            let (mn, mx) = self.intrinsic(it);
            self.clamp_w(&st, mx.min(avail).max(mn), cw)
        }
    }

    fn relayout_height(&mut self, it: &Item, cw: f32, width: f32, height: f32) -> Frag {
        let mut st = (*it.style).clone();
        st.height = Len::Px(if st.border_box { height } else { (height - self.pb_y(&st, cw)).max(0.0) });
        st.min_height = Len::Auto;
        st.max_height = Len::None;
        st.aspect_ratio = None;
        let it2 = Item { kind: it.kind, style: Rc::new(st) };
        let mut tmp = Bfc::default();
        let mut f = self.layout_box(&it2, cw, Some(height), Sizing::Exact(width), &mut tmp, 0.0, 0.0);
        f.style = Some(it.style.clone());
        f
    }

    // ───────────────────────── grid ─────────────────────────

    fn layout_grid(&mut self, owner: &Item, cw: f32, ch: Option<f32>) -> (Vec<Frag>, f32) {
        let s = owner.style.clone();
        let kids = self.children_items(owner.node());
        let mut items: Vec<Item> = Vec::new();
        let mut frags: Vec<Frag> = Vec::new();
        for k in kids {
            if k.style.is_out_of_flow() {
                let h = self.holder_frag(&k, 0.0, 0.0);
                frags.push(h);
                continue;
            }
            if let ItemKind::Text(t) = k.kind {
                if self.text_is_blank(t) {
                    continue;
                }
                items.push(anon_text(&k));
                continue;
            }
            items.push(k);
        }
        items.sort_by_key(|k| k.style.order);
        let col_gap = s.col_gap.resolve(Some(cw)).unwrap_or(0.0);
        let row_gap = s.row_gap.resolve(Some(cw)).unwrap_or(0.0);

        // expand track list (auto-fill)
        let mut tracks = s.grid_cols.tracks.clone();
        if let Some((_, rep, at)) = &s.grid_cols.auto_repeat {
            let fixed: f32 = tracks.iter().map(|t| track_min_px(t, cw)).sum();
            let rep_min: f32 = rep.iter().map(|t| track_min_px(t, cw).max(1.0)).sum();
            let mut count = 1usize;
            while count < 200 {
                let next = fixed + rep_min * (count + 1) as f32 + col_gap * ((tracks.len() + rep.len() * (count + 1)) as f32 - 1.0);
                if next > cw + 0.5 {
                    break;
                }
                count += 1;
            }
            let mut expanded = Vec::new();
            for _ in 0..count {
                expanded.extend(rep.iter().cloned());
            }
            let at = (*at).min(tracks.len());
            tracks.splice(at..at, expanded);
        }
        // template areas
        let areas = s.grid_areas.clone();
        if tracks.is_empty() {
            let n = areas.as_ref().map(|a| a.first().map(|r| r.len()).unwrap_or(1)).unwrap_or(1);
            for _ in 0..n {
                tracks.push(Track::Fr(1.0));
            }
            if areas.is_none() {
                tracks = alloc::vec![Track::Fr(1.0)];
            }
        }

        // placement
        let ncols0 = tracks.len().max(1);
        let mut placed: Vec<(usize, usize, usize, usize)> = Vec::new(); // (row, col, rspan, cspan)
        let mut occ: Vec<Vec<bool>> = Vec::new();
        let mut cursor = (0usize, 0usize);
        let mut ncols = ncols0;
        let occupy = |occ: &mut Vec<Vec<bool>>, r: usize, c: usize, rs: usize, cs: usize, ncols: usize| {
            while occ.len() < r + rs {
                occ.push(alloc::vec![false; ncols]);
            }
            for rr in r..r + rs {
                if occ[rr].len() < ncols {
                    occ[rr].resize(ncols, false);
                }
                for cc in c..(c + cs).min(ncols) {
                    occ[rr][cc] = true;
                }
            }
        };
        let free_at = |occ: &Vec<Vec<bool>>, r: usize, c: usize, rs: usize, cs: usize| -> bool {
            for rr in r..r + rs {
                for cc in c..c + cs {
                    if occ.get(rr).and_then(|row| row.get(cc)).copied().unwrap_or(false) {
                        return false;
                    }
                }
            }
            true
        };
        for it in &items {
            let st = &it.style;
            let mut col_start: Option<usize> = None;
            let mut cspan = 1usize;
            let mut row_start: Option<usize> = None;
            let mut rspan = 1usize;
            if let (Some(name), Some(ar)) = (&st.grid_area, &areas) {
                let mut minr = usize::MAX;
                let mut maxr = 0;
                let mut minc = usize::MAX;
                let mut maxc = 0;
                for (ri, row) in ar.iter().enumerate() {
                    for (ci, cell) in row.iter().enumerate() {
                        if cell == name {
                            minr = minr.min(ri);
                            maxr = maxr.max(ri);
                            minc = minc.min(ci);
                            maxc = maxc.max(ci);
                        }
                    }
                }
                if minr != usize::MAX {
                    row_start = Some(minr);
                    rspan = maxr - minr + 1;
                    col_start = Some(minc);
                    cspan = maxc - minc + 1;
                }
            }
            if col_start.is_none() {
                let (a, b) = st.grid_col;
                match (a, b) {
                    (GridLine::Line(x), GridLine::Line(y)) => {
                        let xs = line_index(x, ncols);
                        let ys = line_index(y, ncols);
                        col_start = Some(xs.min(ys));
                        cspan = (xs.max(ys) - xs.min(ys)).max(1);
                    }
                    (GridLine::Line(x), GridLine::Span(n)) => {
                        col_start = Some(line_index(x, ncols));
                        cspan = n as usize;
                    }
                    (GridLine::Line(x), GridLine::Auto) => col_start = Some(line_index(x, ncols)),
                    (GridLine::Span(n), GridLine::Line(y)) => {
                        let ye = line_index(y, ncols);
                        cspan = n as usize;
                        col_start = Some(ye.saturating_sub(cspan));
                    }
                    (GridLine::Span(n), _) | (GridLine::Auto, GridLine::Span(n)) => cspan = n as usize,
                    _ => {}
                }
                let (ra, rb) = st.grid_row;
                match (ra, rb) {
                    (GridLine::Line(x), GridLine::Line(y)) => {
                        let xs = (x.max(1) - 1) as usize;
                        let ys = (y.max(1) - 1) as usize;
                        row_start = Some(xs.min(ys));
                        rspan = (xs.max(ys) - xs.min(ys)).max(1);
                    }
                    (GridLine::Line(x), GridLine::Span(n)) => {
                        row_start = Some((x.max(1) - 1) as usize);
                        rspan = n as usize;
                    }
                    (GridLine::Line(x), _) => row_start = Some((x.max(1) - 1) as usize),
                    (GridLine::Span(n), _) | (_, GridLine::Span(n)) => rspan = n as usize,
                    _ => {}
                }
            }
            cspan = cspan.clamp(1, 64);
            rspan = rspan.clamp(1, 64);
            if let Some(cs0) = col_start {
                if cs0 + cspan > ncols {
                    ncols = cs0 + cspan;
                }
            }
            if cspan > ncols {
                ncols = cspan;
            }
            let (r, c) = match (row_start, col_start) {
                (Some(r), Some(c)) => (r, c),
                (None, Some(c)) => {
                    let mut r = 0;
                    while !free_at(&occ, r, c, rspan, cspan) {
                        r += 1;
                    }
                    (r, c)
                }
                (Some(r), None) => {
                    let mut c = 0;
                    while c + cspan <= ncols && !free_at(&occ, r, c, rspan, cspan) {
                        c += 1;
                    }
                    (r, c.min(ncols.saturating_sub(cspan)))
                }
                (None, None) => {
                    let (mut r, mut c) = cursor;
                    loop {
                        if c + cspan > ncols {
                            r += 1;
                            c = 0;
                            continue;
                        }
                        if free_at(&occ, r, c, rspan, cspan) {
                            break;
                        }
                        c += 1;
                    }
                    cursor = (r, c + cspan);
                    (r, c)
                }
            };
            occupy(&mut occ, r, c, rspan, cspan, ncols);
            placed.push((r, c, rspan, cspan));
        }
        while tracks.len() < ncols {
            tracks.push(Track::Auto);
        }
        let ncols = tracks.len();

        // column sizes
        let avail = (cw - col_gap * (ncols as f32 - 1.0)).max(0.0);
        let mut widths = alloc::vec![0.0f32; ncols];
        let mut is_fr = alloc::vec![0.0f32; ncols];
        let mut auto_cols: Vec<usize> = Vec::new();
        for (ci, t) in tracks.iter().enumerate() {
            match t {
                Track::Px(p) => widths[ci] = *p,
                Track::Pct(p) => widths[ci] = cw * p / 100.0,
                Track::Fr(f) => is_fr[ci] = *f,
                Track::MinMax(mn, mx) => match **mx {
                    Track::Fr(f) => {
                        is_fr[ci] = f;
                        widths[ci] = mn.max(0.0);
                    }
                    Track::Px(p) => widths[ci] = p.max(mn.max(0.0)),
                    Track::Pct(p) => widths[ci] = (cw * p / 100.0).max(mn.max(0.0)),
                    _ => {
                        widths[ci] = mn.max(0.0);
                        auto_cols.push(ci);
                    }
                },
                Track::FitContent(_) | Track::Auto | Track::MinContent | Track::MaxContent => auto_cols.push(ci),
            }
        }
        // auto columns: max-content of single-span items (min-content for min-content tracks)
        for &ci in &auto_cols {
            let mut best = 0.0f32;
            for (ii, &(_, c, _, cs)) in placed.iter().enumerate() {
                if c == ci && cs == 1 {
                    let (mn, mx) = self.intrinsic(&items[ii].clone());
                    let m = self.margins(&items[ii].style, cw);
                    let v = match tracks[ci] {
                        Track::MinContent => mn,
                        Track::FitContent(lim) => mx.min(lim).max(mn),
                        _ => mx,
                    };
                    best = best.max(v + m[1] + m[3]);
                }
            }
            widths[ci] = widths[ci].max(best);
        }
        let fixed_sum: f32 = widths.iter().sum();
        let fr_sum: f32 = is_fr.iter().sum();
        if fr_sum > 0.0 {
            let mut free = (avail - fixed_sum).max(0.0);
            // fr tracks (with minmax(0,1fr) min = 0); `1fr` alone has min auto: respect min-content
            let unit = free / fr_sum.max(1.0).max(fr_sum);
            for ci in 0..ncols {
                if is_fr[ci] > 0.0 {
                    let add = unit * is_fr[ci];
                    widths[ci] += add;
                }
            }
            free = 0.0;
            let _ = free;
        } else if !auto_cols.is_empty() {
            // auto tracks stretch to fill the remaining space
            let used: f32 = widths.iter().sum();
            if used < avail && matches!(s.justify, Justify::Normal | Justify::Stretch) {
                let extra = (avail - used) / auto_cols.len() as f32;
                for &ci in &auto_cols {
                    widths[ci] += extra;
                }
            } else if used > avail {
                // shrink auto columns proportionally toward min-content
                let over = used - avail;
                let sum_auto: f32 = auto_cols.iter().map(|&c| widths[c]).sum();
                if sum_auto > 0.0 {
                    for &ci in &auto_cols {
                        widths[ci] = (widths[ci] - over * widths[ci] / sum_auto).max(0.0);
                    }
                }
            }
        }
        let mut col_x = alloc::vec![0.0f32; ncols + 1];
        let total_w: f32 = widths.iter().sum::<f32>() + col_gap * (ncols as f32 - 1.0);
        let start_x = match s.justify {
            Justify::Center => ((cw - total_w) / 2.0).max(0.0),
            Justify::End => (cw - total_w).max(0.0),
            _ => 0.0,
        };
        {
            let mut x = start_x;
            for ci in 0..ncols {
                col_x[ci] = x;
                x += widths[ci] + col_gap;
            }
            col_x[ncols] = x - col_gap;
        }

        // lay out items, compute row heights
        let nrows = placed.iter().map(|p| p.0 + p.2).max().unwrap_or(0);
        let mut row_h = alloc::vec![0.0f32; nrows];
        for (ri, rh) in row_h.iter_mut().enumerate() {
            if let Some(t) = s.grid_rows.tracks.get(ri) {
                match t {
                    Track::Px(p) => *rh = *p,
                    Track::MinMax(mn, _) if *mn > 0.0 => *rh = *mn,
                    _ => {}
                }
            } else if let Some(Track::Px(p)) = &s.grid_auto_rows {
                *rh = *p;
            } else if let Some(Track::MinMax(mn, _)) = &s.grid_auto_rows {
                *rh = mn.max(0.0);
            }
        }
        let mut laid: Vec<Frag> = Vec::new();
        for (ii, &(r, c, rs, cs)) in placed.iter().enumerate() {
            let it = items[ii].clone();
            let st = it.style.clone();
            let m = self.margins(&st, cw);
            let cell_w = col_x[(c + cs).min(ncols)] - col_gap * if c + cs < ncols { 1.0 } else { 0.0 } - col_x[c];
            let cell_w = if c + cs >= ncols { col_x[ncols] - col_x[c] } else { cell_w };
            let jalign = match st.justify_self {
                Align::Auto => s.justify_items,
                a => a,
            };
            let mut tmp = Bfc::default();
            let avail_w = (cell_w - m[1] - m[3]).max(0.0);
            let sizing = if self.spec_width(&st, Some(cell_w)).is_some() || matches!(jalign, Align::Start | Align::End | Align::Center) {
                Sizing::Shrink(avail_w + m[1] + m[3])
            } else {
                Sizing::Exact(self.clamp_w(&st, avail_w, cell_w))
            };
            let f = self.layout_box(&it, cell_w, None, sizing, &mut tmp, 0.0, 0.0);
            let need = f.h + m[0] + m[2];
            if rs == 1 {
                if r < row_h.len() {
                    row_h[r] = row_h[r].max(need);
                }
            } else {
                let have: f32 = (r..r + rs).map(|x| row_h.get(x).copied().unwrap_or(0.0)).sum::<f32>() + row_gap * (rs - 1) as f32;
                if need > have && r + rs - 1 < row_h.len() {
                    row_h[r + rs - 1] += need - have;
                }
            }
            laid.push(f);
        }
        // fr rows with definite container height
        if let Some(hh) = ch {
            let fr_rows: Vec<(usize, f32)> = s.grid_rows.tracks.iter().enumerate().filter_map(|(i, t)| match t {
                Track::Fr(f) => Some((i, *f)),
                Track::MinMax(_, mx) => if let Track::Fr(f) = **mx { Some((i, f)) } else { None },
                _ => None,
            }).collect();
            // minmax(0, Nfr): the track takes its share of the free space even if content is taller
            let zero_min: Vec<usize> = s.grid_rows.tracks.iter().enumerate().filter_map(|(i, t)| match t {
                Track::MinMax(mn, _) if *mn <= 0.0 => Some(i),
                _ => None,
            }).collect();
            if !fr_rows.is_empty() {
                let used: f32 = row_h.iter().enumerate().filter(|(i, _)| !fr_rows.iter().any(|(j, _)| j == i)).map(|(_, h)| *h).sum::<f32>()
                    + row_gap * (nrows.saturating_sub(1)) as f32;
                let free = (hh - used).max(0.0);
                let tot: f32 = fr_rows.iter().map(|x| x.1).sum();
                for (i, f) in fr_rows {
                    if i < row_h.len() {
                        let share = free * f / tot.max(1.0);
                        row_h[i] = if zero_min.contains(&i) { share } else { row_h[i].max(share) };
                    }
                }
            }
        }
        let mut row_y = alloc::vec![0.0f32; nrows + 1];
        {
            let mut y = 0.0;
            for ri in 0..nrows {
                row_y[ri] = y;
                y += row_h[ri] + row_gap;
            }
            row_y[nrows] = if nrows > 0 { y - row_gap } else { 0.0 };
        }
        for (ii, mut f) in laid.into_iter().enumerate() {
            let (r, c, rs, cs) = placed[ii];
            let it = items[ii].clone();
            let st = it.style.clone();
            let m = self.margins(&st, cw);
            let cell_x = col_x[c];
            let cell_w = if c + cs >= ncols { col_x[ncols] - col_x[c] } else { col_x[c + cs] - col_gap - col_x[c] };
            let cell_y = row_y[r];
            let cell_h = if r + rs >= nrows { row_y[nrows] - row_y[r] } else { row_y[r + rs] - row_gap - row_y[r] };
            let align = match st.align_self {
                Align::Auto => s.align_items,
                a => a,
            };
            let jalign = match st.justify_self {
                Align::Auto => s.justify_items,
                a => a,
            };
            // percentage heights resolve against the grid area once the row size is known
            if st.height.has_pct() || st.max_height.has_pct() || st.min_height.has_pct() {
                let avail_w = (cell_w - m[1] - m[3]).max(0.0);
                let sizing = if self.spec_width(&st, Some(cell_w)).is_some() || matches!(jalign, Align::Start | Align::End | Align::Center) {
                    Sizing::Shrink(avail_w + m[1] + m[3])
                } else {
                    Sizing::Exact(self.clamp_w(&st, avail_w, cell_w))
                };
                let mut tmp = Bfc::default();
                f = self.layout_box(&it, cell_w, Some((cell_h - m[0] - m[2]).max(0.0)), sizing, &mut tmp, 0.0, 0.0);
            }
            let mut y = cell_y + m[0];
            match align {
                Align::Normal | Align::Stretch | Align::Auto if st.height.is_auto() => {
                    let target = (cell_h - m[0] - m[2]).max(0.0);
                    if (f.h - target).abs() > 0.5 {
                        let w = f.w;
                        f = self.relayout_height(&it, cell_w, w, target);
                    }
                }
                Align::Center => y = cell_y + (cell_h - f.h) / 2.0,
                Align::End => y = cell_y + cell_h - f.h - m[2],
                _ => {}
            }
            let mut x = cell_x + m[3];
            match jalign {
                Align::Center => x = cell_x + (cell_w - f.w) / 2.0,
                Align::End => x = cell_x + cell_w - f.w - m[1],
                _ => {
                    if st.margin[3].is_auto() && st.margin[1].is_auto() {
                        x = cell_x + (cell_w - f.w) / 2.0;
                    }
                }
            }
            f.x = x;
            f.y = y;
            frags.push(f);
        }
        let height = ch.unwrap_or(row_y[nrows]);
        (frags, height)
    }

    // ───────────────────────── tables ─────────────────────────

    fn table_rows(&self, owner: &Item) -> (Vec<Item>, Vec<(Item, Vec<Item>)>) {
        // returns (captions, rows with their cells)
        let mut caps = Vec::new();
        let mut head = Vec::new();
        let mut body = Vec::new();
        let mut foot = Vec::new();
        for k in self.children_items(owner.node()) {
            if let ItemKind::Text(_) = k.kind {
                continue;
            }
            match k.style.display {
                Display::TableCaption => caps.push(k),
                Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup => {
                    let target = match k.style.display {
                        Display::TableHeaderGroup => &mut head,
                        Display::TableFooterGroup => &mut foot,
                        _ => &mut body,
                    };
                    for r in self.children_items(k.node()) {
                        if let ItemKind::Text(_) = r.kind {
                            continue;
                        }
                        let cells = self.row_cells(&r);
                        target.push((r, cells));
                    }
                }
                Display::TableRow => {
                    let cells = self.row_cells(&k);
                    body.push((k, cells));
                }
                Display::TableColumn => {}
                _ => {
                    // stray content: its own row with one cell
                    body.push((k.clone(), alloc::vec![k]));
                }
            }
        }
        head.extend(body);
        head.extend(foot);
        (caps, head)
    }

    fn row_cells(&self, row: &Item) -> Vec<Item> {
        if row.style.display != Display::TableRow {
            return alloc::vec![row.clone()];
        }
        self.children_items(row.node())
            .into_iter()
            .filter(|c| match c.kind {
                ItemKind::Text(t) => !self.text_is_blank(t),
                _ => true,
            })
            .collect()
    }

    fn colspan(&self, it: &Item) -> usize {
        match it.kind {
            ItemKind::Elem(n) => self.dom.attr(n, "colspan").and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(1).clamp(1, 64),
            _ => 1,
        }
    }

    fn table_columns(&mut self, owner: &Item) -> (Vec<f32>, Vec<f32>, usize) {
        let (_, rows) = self.table_rows(owner);
        let ncols = rows.iter().map(|(_, cells)| cells.iter().map(|c| self.colspan(c)).sum::<usize>()).max().unwrap_or(0);
        let mut mins = alloc::vec![0.0f32; ncols];
        let mut maxs = alloc::vec![0.0f32; ncols];
        let mut spans: Vec<(usize, usize, f32, f32)> = Vec::new();
        for (_, cells) in &rows {
            let mut c = 0;
            for cell in cells {
                let span = self.colspan(cell);
                let (mn, mx) = self.cell_intrinsic(cell);
                if span == 1 {
                    if c < ncols {
                        mins[c] = mins[c].max(mn);
                        maxs[c] = maxs[c].max(mx);
                    }
                } else {
                    spans.push((c, span, mn, mx));
                }
                c += span;
            }
        }
        for (c, span, mn, mx) in spans {
            let end = (c + span).min(ncols);
            if c >= end {
                continue;
            }
            let cur_min: f32 = mins[c..end].iter().sum();
            let cur_max: f32 = maxs[c..end].iter().sum();
            let k = (end - c) as f32;
            if mn > cur_min {
                for x in &mut mins[c..end] {
                    *x += (mn - cur_min) / k;
                }
            }
            if mx > cur_max {
                for x in &mut maxs[c..end] {
                    *x += (mx - cur_max) / k;
                }
            }
        }
        for i in 0..ncols {
            maxs[i] = maxs[i].max(mins[i]);
        }
        (mins, maxs, ncols)
    }

    fn cell_intrinsic(&mut self, cell: &Item) -> (f32, f32) {
        let (mn, mx) = self.intrinsic(cell);
        if let Some(w) = self.spec_width(&cell.style, None) {
            return (mn.max(w), mx.max(w).max(mn.max(w)));
        }
        (mn, mx)
    }

    fn table_intrinsic(&mut self, it: &Item) -> (f32, f32) {
        let (mins, maxs, n) = self.table_columns(it);
        let sp = if it.style.border_collapse { 0.0 } else { it.style.border_spacing };
        let extra = sp * (n as f32 + 1.0);
        (mins.iter().sum::<f32>() + extra, maxs.iter().sum::<f32>() + extra)
    }

    fn layout_table(&mut self, owner: &Item, cw: f32) -> (Vec<Frag>, f32) {
        let s = owner.style.clone();
        let (caps, rows) = self.table_rows(owner);
        let (mins, maxs, ncols) = self.table_columns(owner);
        let collapse_b = s.border_collapse;
        let sp = if collapse_b { 0.0 } else { s.border_spacing };
        let avail = (cw - sp * (ncols as f32 + 1.0)).max(0.0);
        let sum_min: f32 = mins.iter().sum();
        let sum_max: f32 = maxs.iter().sum();
        let mut widths = alloc::vec![0.0f32; ncols];
        let width_specified = !s.width.is_auto();
        if avail >= sum_max {
            for i in 0..ncols {
                widths[i] = maxs[i];
            }
            if width_specified && sum_max > 0.0 {
                let extra = avail - sum_max;
                for i in 0..ncols {
                    widths[i] += extra * maxs[i] / sum_max;
                }
            } else if width_specified && ncols > 0 {
                for w in widths.iter_mut() {
                    *w += (avail - sum_max) / ncols as f32;
                }
            }
        } else if avail >= sum_min && sum_max > sum_min {
            let t = (avail - sum_min) / (sum_max - sum_min);
            for i in 0..ncols {
                widths[i] = mins[i] + (maxs[i] - mins[i]) * t;
            }
        } else {
            widths[..ncols].copy_from_slice(&mins[..ncols]);
        }
        let mut frags = Vec::new();
        let mut y = 0.0f32;
        let table_w: f32 = widths.iter().sum::<f32>() + sp * (ncols as f32 + 1.0);
        let (bottom_caps, caps): (Vec<Item>, Vec<Item>) = caps.into_iter().partition(|c| matches!(c.kind, ItemKind::Elem(n) if self.dom.tag(n) == "figcaption"));
        for cap in &caps {
            let mut tmp = Bfc::default();
            let mut f = self.layout_box(cap, table_w.max(cw.min(table_w)), None, Sizing::Stretch, &mut tmp, 0.0, 0.0);
            f.y = y;
            y += f.h;
            frags.push(f);
        }
        y += sp;
        for (row, cells) in &rows {
            let mut row_frag = Frag::new(FragKind::Box);
            row_frag.node = Some(row.node());
            row_frag.style = Some(row.style.clone());
            let mut cell_frags: Vec<(Frag, VAlign)> = Vec::new();
            let mut c = 0;
            let mut x = sp;
            let mut row_h = self.spec_height(&row.style, None, cw).unwrap_or(0.0);
            for cell in cells {
                let span = self.colspan(cell);
                let end = (c + span).min(ncols);
                let w: f32 = if c < end { widths[c..end].iter().sum::<f32>() + sp * (end - c - 1) as f32 } else { 0.0 };
                let mut tmp = Bfc::default();
                let mut f = self.layout_box(cell, w, None, Sizing::Exact(w), &mut tmp, 0.0, 0.0);
                f.x = x;
                if collapse_b && c > 0 {
                    f.x -= cell.style.border_w[3].min(1.0);
                }
                row_h = row_h.max(f.h);
                x += w + sp;
                c = end;
                let va = cell.style.valign;
                cell_frags.push((f, va));
            }
            for (mut f, va) in cell_frags {
                let content_h = f.h;
                let delta = match va {
                    VAlign::Middle | VAlign::Baseline => {
                        if va == VAlign::Baseline && row.style.valign != VAlign::Middle {
                            (row_h - content_h) / 2.0 * 0.0 + (row_h - content_h) / 2.0
                        } else {
                            (row_h - content_h) / 2.0
                        }
                    }
                    VAlign::Bottom => row_h - content_h,
                    _ => 0.0,
                };
                if delta > 0.0 {
                    for k in f.children.iter_mut() {
                        k.y += delta;
                    }
                }
                f.h = row_h;
                f.y = 0.0;
                row_frag.children.push(f);
            }
            row_frag.x = 0.0;
            row_frag.y = y;
            row_frag.w = table_w;
            row_frag.h = row_h;
            if collapse_b && y > 0.0 {
                row_frag.y -= 1.0f32.min(row_h);
            }
            y = row_frag.y + row_h + sp;
            frags.push(row_frag);
        }
        for cap in &bottom_caps {
            let mut tmp = Bfc::default();
            let mut f = self.layout_box(cap, table_w.max(cw.min(table_w)), None, Sizing::Stretch, &mut tmp, 0.0, 0.0);
            let m = self.margins(&cap.style, table_w);
            f.y = y + m[0];
            f.x = m[3];
            y = f.y + f.h + m[2];
            frags.push(f);
        }
        (frags, y)
    }

    // ───────────────────────── absolute ─────────────────────────

    fn layout_abs(&mut self, it: &Item, cbx: f32, cby: f32, cbw: f32, cbh: f32, static_pos: (f32, f32)) -> Frag {
        let s = it.style.clone();
        let m = self.margins(&s, cbw);
        let l = s.inset[3].resolve(Some(cbw));
        let r = s.inset[1].resolve(Some(cbw));
        let t = s.inset[0].resolve(Some(cbh));
        let b = s.inset[2].resolve(Some(cbh));
        let mut tmp = Bfc::default();
        let sizing = if let Some(w) = self.spec_width(&s, Some(cbw)) {
            Sizing::Exact(self.clamp_w(&s, w, cbw))
        } else if let (Some(l), Some(r)) = (l, r) {
            Sizing::Exact(self.clamp_w(&s, (cbw - l - r - m[1] - m[3]).max(0.0), cbw))
        } else {
            let avail = cbw - l.unwrap_or(0.0).max(0.0) - r.unwrap_or(0.0).max(0.0);
            Sizing::Shrink(avail.max(0.0))
        };
        let mut f = if let (None, Some(t), Some(b)) = (self.spec_height(&s, Some(cbh), cbw), t, b) {
            let target = (cbh - t - b - m[0] - m[2]).max(0.0);
            let probe = self.layout_box(it, cbw, Some(cbh), sizing, &mut tmp, 0.0, 0.0);
            self.relayout_height(it, cbw, probe.w, self.clamp_h(&s, target, Some(cbh), cbw))
        } else {
            self.layout_box(it, cbw, Some(cbh), sizing, &mut tmp, 0.0, 0.0)
        };
        // horizontal
        let x = match (l, r) {
            (Some(l), Some(r)) if s.margin[1].is_auto() && s.margin[3].is_auto() => cbx + l + ((cbw - l - r) - f.w) / 2.0,
            (Some(l), _) => cbx + l + m[3],
            (None, Some(r)) => cbx + cbw - r - m[1] - f.w,
            (None, None) => static_pos.0 + m[3],
        };
        let y = match (t, b) {
            (Some(t), Some(b)) if s.margin[0].is_auto() && s.margin[2].is_auto() => cby + t + ((cbh - t - b) - f.h) / 2.0,
            (Some(t), _) => cby + t + m[0],
            (None, Some(b)) => cby + cbh - b - m[2] - f.h,
            (None, None) => static_pos.1 + m[0],
        };
        // layout_box applied translate/relative offsets into dx/dy already
        f.x = x;
        f.y = y;
        f
    }
}

impl Item {
    fn node_for_children(&self) -> NodeId {
        self.node()
    }
}

impl Style {
    fn out_of_flow_or_block(&self) -> bool {
        self.is_out_of_flow() || self.float != Float::None || !self.display.is_inline_level() && self.display != Display::Inline
    }
}

fn anon_text(k: &Item) -> Item {
    let mut st = Style::inherit_from(&k.style);
    st.display = Display::Block;
    Item { kind: k.kind, style: Rc::new(st) }
}

fn run_continues(items: &[Item], i: usize) -> bool {
    // An out-of-flow box belongs to an inline run if the run has inline content around it.
    let prev_inline = i > 0 && items[i - 1].is_inline_level();
    let next_inline = items.get(i + 1).map(|x| x.is_inline_level()).unwrap_or(false);
    prev_inline || next_inline
}

fn collapse(a: f32, b: f32) -> f32 {
    if a >= 0.0 && b >= 0.0 {
        a.max(b)
    } else if a < 0.0 && b < 0.0 {
        a.min(b)
    } else {
        a + b
    }
}

fn line_index(x: i32, ncols: usize) -> usize {
    if x > 0 {
        (x - 1) as usize
    } else {
        // negative lines count from the end (-1 = last line)
        let lines = ncols as i32 + 1;
        (lines + x).max(0) as usize
    }
}

fn track_min_px(t: &Track, cw: f32) -> f32 {
    match t {
        Track::Px(p) => *p,
        Track::Pct(p) => cw * p / 100.0,
        Track::MinMax(mn, mx) => {
            if *mn > 0.0 {
                *mn
            } else {
                track_min_px(mx, cw)
            }
        }
        _ => 0.0,
    }
}

fn first_baseline(frags: &[Frag]) -> Option<f32> {
    frags.iter().find_map(|f| f.baseline.map(|b| b + f.y))
}

fn fit_prefix(s: &str, font: FontSel, ls: f32, avail: f32, has_content: bool) -> usize {
    let mut w = 0.0;
    let mut last_space: Option<usize> = None;
    for (i, ch) in s.char_indices() {
        w += font.advance(ch) + ls;
        if ch == ' ' {
            last_space = Some(i + 1);
        }
        if w > avail {
            if let Some(ls_) = last_space {
                return ls_;
            }
            return if has_content { 0 } else { i.max(ch.len_utf8()) };
        }
    }
    s.len()
}

pub fn transform_text(t: &str, tt: TextTransform) -> String {
    match tt {
        TextTransform::None => String::from(t),
        TextTransform::Upper => t.chars().flat_map(|c| c.to_uppercase()).collect(),
        TextTransform::Lower => t.chars().flat_map(|c| c.to_lowercase()).collect(),
        TextTransform::Capitalize => {
            let mut out = String::with_capacity(t.len());
            let mut start = true;
            for c in t.chars() {
                if start && c.is_alphabetic() {
                    out.extend(c.to_uppercase());
                    start = false;
                } else {
                    out.push(c);
                    if c.is_whitespace() || c == '-' {
                        start = true;
                    } else if c.is_alphanumeric() {
                        start = false;
                    }
                }
            }
            out
        }
    }
}

fn list_label(idx: i32, ls: ListStyle) -> String {
    match ls {
        ListStyle::LowerAlpha | ListStyle::UpperAlpha => {
            let mut n = idx.max(1) as u32;
            let mut s = Vec::new();
            while n > 0 {
                n -= 1;
                s.push((b'a' + (n % 26) as u8) as char);
                n /= 26;
            }
            let st: String = s.into_iter().rev().collect();
            if ls == ListStyle::UpperAlpha {
                st.to_uppercase()
            } else {
                st
            }
        }
        ListStyle::LowerRoman | ListStyle::UpperRoman => {
            let mut n = idx.max(1);
            let table = [(1000, "m"), (900, "cm"), (500, "d"), (400, "cd"), (100, "c"), (90, "xc"), (50, "l"), (40, "xl"), (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i")];
            let mut s = String::new();
            for (v, r) in table {
                while n >= v {
                    s.push_str(r);
                    n -= v;
                }
            }
            if ls == ListStyle::UpperRoman {
                s.to_uppercase()
            } else {
                s
            }
        }
        ListStyle::DecimalZero => alloc::format!("{:02}", idx),
        _ => alloc::format!("{}", idx),
    }
}

/// Walks a fragment tree computing page coordinates: element boxes and abs placeholders.
pub fn collect_boxes(f: &Frag, px: f32, py: f32, boxes: &mut BTreeMap<NodeId, (f32, f32, f32, f32)>, holders: &mut BTreeMap<usize, (f32, f32)>) {
    if orbyt_kernel::stackguard::engine_low() {
        return;
    }
    let x = px + f.x + f.dx;
    let y = py + f.y + f.dy;
    if let FragKind::AbsHolder(id) = f.kind {
        holders.insert(id, (x, y));
        return;
    }
    if let (Some(n), FragKind::Box) = (f.node, &f.kind) {
        boxes.entry(n).or_insert((x, y, f.w, f.h));
    }
    for c in &f.children {
        collect_boxes(c, x, y, boxes, holders);
    }
}

#[derive(Clone, Copy, Debug)]
enum Sizing {
    Stretch,
    Shrink(f32),
    Exact(f32),
}

struct FlowResult {
    frags: Vec<Frag>,
    height: f32,
    baseline: Option<f32>,
}

struct InlineResult {
    frags: Vec<Frag>,
    height: f32,
    baseline: Option<f32>,
}

enum IItem {
    Text { text: String, style: Rc<Style>, node: NodeId },
    Open(Item),
    Close(Item),
    Atomic(Item),
    BlockInInline(Item),
    Br(Rc<Style>),
    Wbr,
    Float(Item),
    Abs(Item),
}

// ───────────────────────────── line builder ─────────────────────────────

enum Placed {
    Text { text: String, style: Rc<Style>, font: FontSel, node: NodeId, x: f32, w: f32 },
    Atomic { frag: Frag, valign: VAlign, mt: f32, mb: f32, x: f32 },
    BoxStart { item: Item, x: f32 },
    BoxEnd { node: NodeId, x: f32 },
}

struct Line {
    items: Vec<Placed>,
    ascent: f32,
    #[allow(dead_code)]
    descent: f32,
    height: f32,
    width: f32,
    left: f32,
    right: f32,
    has_content: bool,
}

impl Line {
    fn emit(self, out: &mut Vec<Frag>, ly: f32, shift: f32, lay: &mut Layouter) {
        let base = ly + self.ascent;
        // inline box backgrounds first
        let mut opens: Vec<(Item, f32)> = Vec::new();
        let mut boxes: Vec<Frag> = Vec::new();
        let mut texts: Vec<Frag> = Vec::new();
        let line_end = self.left + self.width;
        for p in &self.items {
            match p {
                Placed::BoxStart { item, x } => opens.push((item.clone(), *x)),
                Placed::BoxEnd { node, x } => {
                    if let Some(pos) = opens.iter().rposition(|(i, _)| i.node() == *node) {
                        let (item, sx) = opens.remove(pos);
                        boxes.push(inline_box_frag(&item, sx + shift, *x + shift, base, lay));
                    }
                }
                _ => {}
            }
        }
        for (item, sx) in opens {
            boxes.push(inline_box_frag(&item, sx + shift, line_end + shift, base, lay));
        }
        out.extend(boxes.into_iter().rev());
        // merge adjacent text pieces with the same style & node
        let mut cur: Option<(String, Rc<Style>, FontSel, NodeId, f32, f32)> = None;
        let flush = |cur: &mut Option<(String, Rc<Style>, FontSel, NodeId, f32, f32)>, texts: &mut Vec<Frag>| {
            if let Some((t, st, font, node, x, w)) = cur.take() {
                let mut f = Frag::new(FragKind::Text {
                    text: t,
                    font,
                    color: st.color,
                    deco: st.decoration,
                    deco_color: st.decoration_color.unwrap_or(st.color),
                    ascent: font.ascent(),
                    spacing: st.letter_spacing,
                });
                f.x = x + shift;
                let vshift = match st.valign {
                    VAlign::Super => -st.font_size * 0.4,
                    VAlign::Sub => st.font_size * 0.2,
                    _ => 0.0,
                };
                f.y = base - font.ascent() + vshift;
                f.w = w;
                f.h = font.ascent() + font.descent();
                f.node = Some(node);
                f.style = Some(st);
                texts.push(f);
            }
        };
        for p in self.items {
            match p {
                Placed::Text { text, style, font, node, x, w } => {
                    let same = cur.as_ref().map(|c| Rc::ptr_eq(&c.1, &style) && c.3 == node && x - (c.4 + c.5) > -0.6 && x - (c.4 + c.5) < font.advance(' ') + style.word_spacing + style.letter_spacing + 0.6).unwrap_or(false);
                    if same {
                        let c = cur.as_mut().unwrap();
                        // keep the gap (space) between merged words
                        let gap = x - (c.4 + c.5);
                        if gap > 0.1 {
                            c.0.push(' ');
                        }
                        c.0.push_str(&text);
                        c.5 = x + w - c.4;
                    } else {
                        flush(&mut cur, &mut texts);
                        cur = Some((text, style, font, node, x, w));
                    }
                }
                Placed::Atomic { mut frag, valign, mt, mb, x } => {
                    flush(&mut cur, &mut texts);
                    frag.x = x + shift;
                    let oh = frag.h + mt + mb;
                    frag.y = match valign {
                        VAlign::Top => ly + mt,
                        VAlign::Bottom => ly + self.height - oh + mt,
                        VAlign::Middle => base - oh / 2.0 - self.ascent * 0.18 + mt,
                        _ => match frag.baseline {
                            Some(b) => base - b,
                            None => base - oh + mt,
                        },
                    };
                    texts.push(frag);
                }
                _ => {}
            }
        }
        flush(&mut cur, &mut texts);
        out.extend(texts);
    }
}

fn inline_box_frag(item: &Item, x0: f32, x1: f32, base: f32, lay: &mut Layouter) -> Frag {
    let s = item.style.clone();
    let font = lay.font(&s);
    let p = [
        s.padding[0].resolve(None).unwrap_or(0.0),
        s.padding[1].resolve(None).unwrap_or(0.0),
        s.padding[2].resolve(None).unwrap_or(0.0),
        s.padding[3].resolve(None).unwrap_or(0.0),
    ];
    let mut f = Frag::new(FragKind::InlineBox);
    let top = base - font.ascent() - p[0] - s.border_w[0];
    let bottom = base + font.descent() + p[2] + s.border_w[2];
    let m3 = s.margin[3].resolve(None).unwrap_or(0.0);
    f.x = x0 + m3;
    f.y = top;
    f.w = (x1 - x0 - m3).max(0.0);
    f.h = bottom - top;
    f.node = Some(item.node());
    f.style = Some(s.clone());
    if s.position == Position::Relative {
        f.dx = s.inset[3].resolve(None).unwrap_or(0.0);
        f.dy = s.inset[0].resolve(None).unwrap_or(0.0);
    }
    f
}

struct LineBuilder {
    items: Vec<Placed>,
    cur_x: f32,
    left: f32,
    right: f32,
    ascent: f32,
    #[allow(dead_code)]
    descent: f32,
    content: bool,
    boxes: bool,
    trailing_space: f32,
    forced_once: bool,
}

impl LineBuilder {
    fn new(_owner: &Style, cw: f32) -> Self {
        LineBuilder { items: Vec::new(), cur_x: 0.0, left: 0.0, right: cw, ascent: 0.0, descent: 0.0, content: false, boxes: false, trailing_space: 0.0, forced_once: false }
    }

    fn set_bounds(&mut self, l: f32, r: f32) {
        if !self.content && self.cur_x <= self.left + 0.01 {
            self.cur_x = self.cur_x - self.left + l;
        }
        self.left = l;
        self.right = r.max(l);
    }

    fn shift_to(&mut self, x: f32) {
        self.cur_x = x;
    }

    fn strut(&mut self, s: &Style, font: FontSel) {
        let lh = s.line_height_px(font.normal_line_height());
        let (a, d) = half_leading(font, lh);
        self.ascent = self.ascent.max(a);
        self.descent = self.descent.max(d);
    }

    fn reset(&mut self, owner: &Style, font: FontSel) {
        self.items.clear();
        self.cur_x = self.left;
        self.ascent = 0.0;
        self.descent = 0.0;
        self.content = false;
        self.boxes = false;
        self.trailing_space = 0.0;
        self.strut(owner, font);
    }

    fn has_content(&self) -> bool {
        self.content
    }

    fn has_boxes(&self) -> bool {
        self.boxes
    }

    fn allow_break(&mut self) {}

    fn add_text(&mut self, word: &str, lead: bool, lead_w: f32, w: f32, style: &Rc<Style>, font: FontSel, node: NodeId) {
        let mut x = self.cur_x;
        if lead && self.content {
            x += lead_w;
        } else if lead && !self.content {
            // leading space at the start of a line is removed
        }
        if self.trailing_space > 0.0 && self.content && !lead {
            x += self.trailing_space;
        }
        self.trailing_space = 0.0;
        self.items.push(Placed::Text { text: String::from(word), style: style.clone(), font, node, x, w });
        self.cur_x = x + w;
        self.content = true;
        let lh = style.line_height_px(font.normal_line_height());
        let (a, d) = half_leading(font, lh);
        let vshift = match style.valign {
            VAlign::Super => style.font_size * 0.4,
            VAlign::Sub => -style.font_size * 0.2,
            _ => 0.0,
        };
        self.ascent = self.ascent.max(a + vshift);
        self.descent = self.descent.max(d - vshift);
    }

    fn add_trailing_space(&mut self, w: f32) {
        if self.content {
            self.trailing_space = w;
        }
    }

    fn open(&mut self, item: Item, lw: f32) {
        if self.trailing_space > 0.0 && self.content {
            self.cur_x += self.trailing_space;
            self.trailing_space = 0.0;
        }
        self.items.push(Placed::BoxStart { item, x: self.cur_x });
        self.cur_x += lw;
        self.boxes = true;
        if lw > 0.0 {
            self.content = true;
        }
    }

    fn push_open_continuation(&mut self, item: Item) {
        self.items.push(Placed::BoxStart { item, x: self.cur_x });
    }

    fn close(&mut self, node: NodeId, rw: f32, it: &Item) {
        let _ = it;
        self.items.push(Placed::BoxEnd { node, x: self.cur_x });
        self.cur_x += rw;
        if rw > 0.0 {
            self.content = true;
        }
    }

    fn add_atomic(&mut self, frag: Frag, m: [f32; 4], s: &Style) {
        if self.trailing_space > 0.0 && self.content {
            self.cur_x += self.trailing_space;
        }
        self.trailing_space = 0.0;
        let x = self.cur_x + m[3];
        let oh = frag.h + m[0] + m[2];
        match s.valign {
            VAlign::Middle => {
                self.ascent = self.ascent.max(oh / 2.0 + 3.0);
                self.descent = self.descent.max(oh / 2.0 - 3.0);
            }
            VAlign::Top | VAlign::Bottom => {
                let tot = self.ascent + self.descent;
                if oh > tot {
                    self.descent += oh - tot;
                }
            }
            _ => match frag.baseline {
                Some(b) => {
                    self.ascent = self.ascent.max(b + m[0]);
                    self.descent = self.descent.max(frag.h - b + m[2]);
                }
                None => self.ascent = self.ascent.max(oh),
            },
        }
        self.cur_x = x + frag.w + m[1];
        self.items.push(Placed::Atomic { frag, valign: s.valign, mt: m[0], mb: m[2], x });
        self.content = true;
    }

    fn finish(&mut self, forced: bool) -> Line {
        if forced {
            self.forced_once = true;
        }
        let items = core::mem::take(&mut self.items);
        let has_content = self.content;
        let height = if has_content || forced || self.boxes { self.ascent + self.descent } else { 0.0 };
        Line {
            items,
            ascent: self.ascent,
            descent: self.descent,
            height,
            width: (self.cur_x - self.left).max(0.0),
            left: self.left,
            right: self.right,
            has_content,
        }
    }
}

fn half_leading(font: FontSel, lh: f32) -> (f32, f32) {
    let a = font.ascent();
    let d = font.descent();
    let extra = (lh - (a + d)) / 2.0;
    (a + extra, d + extra)
}
