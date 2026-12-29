//! Orbit's native web engine: HTML → DOM → CSS cascade (+ Tailwind) → layout → paint.

pub mod css;
pub mod dom;
pub mod fx;
pub mod layout;
pub mod paint;
pub mod style;
pub mod svg;
pub mod tailwind;
pub mod ua;

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use orbyt_gfx::{Canvas, Color, Rect};

use dom::{Dom, NodeId, NodeKind};
use layout::{Frag, FragKind, ImageSizes, LayoutResult, Layouter};
use paint::{ImageSource, LoadedImage, PaintCtx};
use style::{Computed, RuleIndex, StyleEngine, TIER_AUTHOR, TIER_UA};

pub struct Img {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

pub struct VideoState {
    pub stream_id: Option<String>,
    pub src: String,
    pub poster: Option<String>,
    pub playing: bool,
    pub muted: bool,
    pub pos_ms: u64,
    pub dur_ms: u64,
    pub frame: Option<Img>,
    pub last_fetch_ms: u64,
    pub seq: u32,
    pub bridge_failed: bool,
    /// Message shown over the video (loading / error), empty when frames are flowing.
    pub status: String,
    pub retry_at_ms: u64,
}

/// Hook used to fetch resources (implemented by the browser with the kernel network stack).
pub trait Fetcher {
    fn text(&self, url: &str) -> Option<String>;
    fn image(&self, url: &str) -> Option<Img>;
    /// Starts downloading these text resources all at once and waits for them, so the
    /// `text` calls that follow are served from memory instead of one round trip each.
    fn prefetch(&self, _urls: &[String]) {}
}

/// Third-party trackers Orbit never downloads or runs.
const TRACKERS: [&str; 8] = ["googletagmanager", "google-analytics", "/gtag/", "doubleclick", "recaptcha", "hotjar", "connect.facebook.net", "/analytics.js"];
/// External stylesheets per page (they block the first paint).
const MAX_PAGE_CSS: usize = 12;

struct LayoutCache {
    width: f32,
    height: f32,
    gen: u64,
    result: Rc<LayoutResult>,
}

pub struct Page {
    pub url: String,
    /// HTTPS failed before a verified page could be presented.
    pub trust_unverified: bool,
    pub base: String,
    pub title: String,
    pub dom: Dom,
    pub sheets: Vec<(css::Stylesheet, u8)>,
    index: RuleIndex,
    computed: RefCell<Option<(f32, u64, Rc<Computed>)>>,
    layout_cache: RefCell<Option<LayoutCache>>,
    /// Bumped on every DOM / style mutation.
    pub gen: u64,
    pub images: BTreeMap<String, Img>,
    pub failed_images: BTreeSet<String>,
    pub image_queue: RefCell<Vec<String>>,
    pub focused: Option<NodeId>,
    pub values: BTreeMap<NodeId, String>,
    pub scripts: Vec<String>,
    /// (is ES module, URL) of each entry of `scripts` (QuickJS needs both).
    pub script_info: Vec<(bool, String)>,
    pub pending_nav: Option<String>,
    /// Form submission requested by script (`form.submit()` / `requestSubmit()`) with POST.
    pub pending_post: Option<FormSubmission>,
    pub tailwind_css: String,
    pub inline_style_changed: bool,
    /// Parsed standalone SVG images (by URL), drawn as vectors at their painted size.
    pub svg_docs: BTreeMap<String, Rc<svg::SvgDoc>>,
    svg_raster: RefCell<BTreeMap<(String, u32, u32, u32), Rc<Img>>>,
    svg_css: RefCell<Option<Rc<SvgCss>>>,
    pub videos: BTreeMap<NodeId, VideoState>,
    /// Viewport width/height and scroll offset seen at the last paint (for JS layout queries).
    pub js_view: core::cell::Cell<(f32, f32, f32)>,
    /// Scroll position requested by script (window.scrollTo, scrollIntoView…).
    pub scroll_req: Option<f32>,
    pub cookies: String,
    /// Scripts inserted at runtime (createElement('script')) waiting to run.
    pub pending_scripts: Vec<String>,
    /// Element under the pointer / being pressed / matched by the URL fragment.
    pub hovered: Option<NodeId>,
    pub active: Option<NodeId>,
    pub target: Option<NodeId>,
    /// Lazily computed: does any stylesheet use :hover / :active?
    hover_rules: core::cell::Cell<u8>,
}

// Orbit builds a Page on a worker and transfers its exclusive ownership back to the UI thread.
// The page's Rc/RefCell values are never accessed concurrently or shared outside the Page.
unsafe impl Send for Page {}

/// Page CSS rules relevant to inline SVG (indices into `sheets`) and sibling info for matching.
struct SvgCss {
    rules: Vec<(usize, usize)>,
    sib: Vec<css::SibInfo>,
}

const SVG_TAGS: &[&str] = &[
    "svg", "g", "path", "rect", "circle", "ellipse", "line", "polyline", "polygon", "use", "text", "tspan", "symbol", "stop",
];

/// Which painted vector to draw: an inline `<svg>` element or a standalone SVG image URL.
pub enum VectorRef<'a> {
    Node(NodeId),
    Url(&'a str),
}

pub const MAX_IMAGES: usize = 90;

pub fn resolve_url(base: &str, href: &str) -> String {
    crate::apps::browser_engine::resolve_href(base, href)
}

impl Page {
    /// Builds a page from HTML. `fetch` loads external stylesheets (synchronously).
    pub fn new(url: &str, html: &str, fetch: Option<&dyn Fetcher>) -> Page {
        let t_start = orbyt_kernel::timer::uptime_ms();
        orbyt_kernel::serial_println!("[WEB] cargando {} ({} bytes HTML), libre {} KiB", url, html.len(), orbyt_kernel::memory::free_bytes() / 1024);
        let mut dom = dom::parse_document(html);
        orbyt_kernel::serial_println!("[WEB] DOM listo en {} ms", orbyt_kernel::timer::uptime_ms() - t_start);
        let mut base = String::from(url);
        if let Some(b) = dom.find(dom.head, &|d: &Dom, n| d.tag(n) == "base") {
            if let Some(h) = dom.attr(b, "href") {
                base = resolve_url(url, h);
            }
        }
        let title = {
            let t = dom.title();
            if t.trim().is_empty() {
                String::from(url)
            } else {
                dom::collapse_ws(&t)
            }
        };
        let mut sheets: Vec<(css::Stylesheet, u8)> = Vec::new();
        sheets.push((css::parse_stylesheet(ua::UA_CSS), TIER_UA));
        if !html.trim_start().get(..9).map(|p| p.eq_ignore_ascii_case("<!doctype")).unwrap_or(false) {
            sheets.push((css::parse_stylesheet(ua::QUIRKS_CSS), TIER_UA));
        }
        let mut scripts = Vec::new();
        // (is ES module, script URL) for each entry of `scripts`.
        let mut script_info: Vec<(bool, String)> = Vec::new();
        let qjs = crate::orbit_engines::js_engine() == crate::orbit_engines::JsEngineKind::QuickJs;
        if qjs {
            crate::qjs::clear_import_map();
        }
        let mut js_bytes = 0usize;
        let mut uses_tailwind = false;
        let mut fetched_css = 0usize;
        let mut css_bytes = 0usize;
        let mut seen_css: BTreeSet<String> = BTreeSet::new();
        // Set when the page relies on app scripts Orbit does not run (ES modules, big bundles).
        let mut skipped_app_js = false;
        let mut videos: BTreeMap<NodeId, VideoState> = BTreeMap::new();
        let mut video_posters: Vec<String> = Vec::new();
        // Walk document order for <style>, <link rel=stylesheet>, <script>, <video>.
        let mut order: Vec<NodeId> = Vec::new();
        collect_elems(&dom, dom.html, &mut order);
        let mut perf_net_ms = 0u64;
        let mut perf_css_ms = 0u64;
        // Download every stylesheet and script the loop below will ask for in parallel first:
        // the page then costs about one round trip instead of one per resource.
        if let Some(f) = fetch {
            let mut urls: Vec<String> = Vec::new();
            let mut seen: BTreeSet<String> = BTreeSet::new();
            let mut n_css = 0usize;
            for &n in &order {
                match dom.tag(n) {
                    "link" => {
                        let rel = dom.attr(n, "rel").unwrap_or("").to_ascii_lowercase();
                        if !rel.split_whitespace().any(|r| r == "stylesheet") || rel.contains("alternate") {
                            continue;
                        }
                        if dom.attr(n, "media").map(|m| m.trim().to_ascii_lowercase().starts_with("print")).unwrap_or(false) {
                            continue;
                        }
                        let Some(href) = dom.attr(n, "href") else { continue };
                        let abs = resolve_url(&base, href);
                        if n_css < MAX_PAGE_CSS && seen.insert(abs.clone()) {
                            n_css += 1;
                            urls.push(abs);
                        }
                    }
                    "script" if qjs => {
                        let ty = dom.attr(n, "type").unwrap_or("").to_ascii_lowercase();
                        let module = ty == "module";
                        let classic = ty.is_empty() || ty.contains("javascript") || ty.contains("ecmascript");
                        if !(module || classic) || (dom.attr(n, "nomodule").is_some() && !module) {
                            continue;
                        }
                        let Some(src) = dom.attr(n, "src") else { continue };
                        let abs = resolve_url(&base, src);
                        let sl = abs.to_ascii_lowercase();
                        if sl.contains("tailwindcss") || sl.contains("cdn.tailwind") || TRACKERS.iter().any(|t| sl.contains(t)) {
                            continue;
                        }
                        if urls.len() < 80 && seen.insert(abs.clone()) {
                            urls.push(abs);
                        }
                    }
                    _ => {}
                }
            }
            if !urls.is_empty() {
                let t0 = orbyt_kernel::timer::uptime_ms();
                f.prefetch(&urls);
                perf_net_ms += orbyt_kernel::timer::uptime_ms() - t0;
                orbyt_kernel::serial_println!("[WEB] {} recursos descargados en paralelo en {} ms", urls.len(), orbyt_kernel::timer::uptime_ms() - t0);
            }
        }
        for &n in &order {
            match dom.tag(n) {
                "style" => {
                    let media = dom.attr(n, "media").map(String::from);
                    let txt = dom.text_content(n);
                    let mut sh = css::parse_stylesheet(&txt);
                    if let Some(m) = media {
                        wrap_media(&mut sh, &m);
                    }
                    load_imports(&mut sh, &base, fetch, &mut fetched_css, &mut css_bytes, 0, &mut sheets);
                    sheets.push((sh, TIER_AUTHOR));
                }
                "link" => {
                    let rel = dom.attr(n, "rel").unwrap_or("").to_ascii_lowercase();
                    if !rel.split_whitespace().any(|r| r == "stylesheet") || rel.contains("alternate") {
                        continue;
                    }
                    let Some(href) = dom.attr(n, "href") else { continue };
                    let abs = resolve_url(&base, href);
                    if let Some(m) = dom.attr(n, "media") {
                        let ml = m.trim().to_ascii_lowercase();
                        if ml == "print" || ml.starts_with("print") {
                            continue;
                        }
                    }
                    // The same stylesheet linked twice only applies once (pages built from
                    // components often repeat <link>s; github.com repeats one 800 KB sheet 4×).
                    if !seen_css.insert(abs.clone()) {
                        continue;
                    }
                    // Stylesheets are fetched sequentially before the first paint. Bound
                    // them so a page with dozens of remote sheets still becomes usable.
                    if fetched_css >= MAX_PAGE_CSS || css_bytes > 3_000_000 || orbyt_kernel::memory::engine_low() {
                        orbyt_kernel::serial_println!("[WEB] CSS omitido (límite): {}", abs);
                        continue;
                    }
                    if let Some(f) = fetch {
                        let t0 = orbyt_kernel::timer::uptime_ms();
                        let got = f.text(&abs);
                        perf_net_ms += orbyt_kernel::timer::uptime_ms() - t0;
                        orbyt_kernel::serial_println!("[WEB] CSS {} -> {:?} bytes", abs, got.as_ref().map(|t| t.len()));
                        if let Some(txt) = got {
                            fetched_css += 1;
                            css_bytes += txt.len();
                            let t0 = orbyt_kernel::timer::uptime_ms();
                            let mut sh = css::parse_stylesheet(&txt);
                            perf_css_ms += orbyt_kernel::timer::uptime_ms() - t0;
                            if let Some(m) = dom.attr(n, "media") {
                                wrap_media(&mut sh, m);
                            }
                            load_imports(&mut sh, &abs, fetch, &mut fetched_css, &mut css_bytes, 0, &mut sheets);
                            sheets.push((sh, TIER_AUTHOR));
                        }
                    }
                }
                "script" => {
                    let ty = dom.attr(n, "type").unwrap_or("").to_ascii_lowercase();
                    if let Some(src) = dom.attr(n, "src") {
                        let sl = src.to_ascii_lowercase();
                        if sl.contains("tailwindcss") || sl.contains("cdn.tailwind") || sl.contains("unpkg.com/@tailwindcss") {
                            uses_tailwind = true;
                            continue;
                        }
                    }
                    if qjs {
                        // QuickJS: a real modern engine, so ES modules and app bundles run too.
                        if ty == "importmap" {
                            crate::qjs::add_import_map(&dom.text_content(n), &base);
                            continue;
                        }
                        let module = ty == "module";
                        let classic = ty.is_empty() || ty.contains("javascript") || ty.contains("ecmascript");
                        // `nomodule` scripts are legacy fallbacks for browsers without modules.
                        if !(module || classic) || (dom.attr(n, "nomodule").is_some() && !module) {
                            continue;
                        }
                        if let Some(src) = dom.attr(n, "src") {
                            let abs = resolve_url(&base, src);
                            let sl = abs.to_ascii_lowercase();
                            if TRACKERS.iter().any(|t| sl.contains(t)) {
                                continue;
                            }
                            if scripts.len() >= 64 || js_bytes > 16_000_000 || orbyt_kernel::memory::engine_low() {
                                orbyt_kernel::serial_println!("[WEB] script omitido (límite): {}", abs);
                                skipped_app_js = true;
                                continue;
                            }
                            if let Some(f) = fetch {
                                let t0 = orbyt_kernel::timer::uptime_ms();
                                let got = f.text(&abs);
                                perf_net_ms += orbyt_kernel::timer::uptime_ms() - t0;
                                orbyt_kernel::serial_println!("[WEB] JS {} -> {:?} bytes", abs, got.as_ref().map(|t| t.len()));
                                if let Some(t) = got {
                                    if t.len() < 8_000_000 {
                                        js_bytes += t.len();
                                        scripts.push(t);
                                        script_info.push((module, abs));
                                    }
                                }
                            }
                            continue;
                        }
                        let t = dom.text_content(n);
                        if !t.trim().is_empty() && t.len() < 4_000_000 {
                            js_bytes += t.len();
                            scripts.push(t);
                            script_info.push((module, String::from(url)));
                        }
                        continue;
                    }
                    if let Some(src) = dom.attr(n, "src") {
                        let sl = src.to_ascii_lowercase();
                        if ty.contains("module") || ty.contains("json") {
                            skipped_app_js |= ty.contains("module");
                            continue;
                        }
                        // External scripts: only small same-site ones (frameworks are skipped).
                        if scripts.len() < 24 {
                            if let Some(f) = fetch {
                                let abs = resolve_url(&base, src);
                                let big = ["jquery", "react", "vue", "angular", "gtag", "analytics", "googletag", "recaptcha", "bundle", "vendor", "chunk", "polyfill"];
                                skipped_app_js |= big.iter().any(|b| sl.contains(b));
                                if !big.iter().any(|b| sl.contains(b)) {
                                    if let Some(t) = f.text(&abs) {
                                        if t.len() < 120_000 {
                                            scripts.push(t);
                                            script_info.push((false, abs));
                                        }
                                    }
                                }
                            }
                        }
                        continue;
                    }
                    if ty.is_empty() || ty.contains("javascript") || ty == "module" {
                        let t = dom.text_content(n);
                        if !t.trim().is_empty() && t.len() < 200_000 {
                            scripts.push(t);
                            script_info.push((false, String::from(url)));
                        }
                    }
                }
                "video" => {
                    let raw_src = dom.attr(n, "src").map(String::from).or_else(|| {
                        dom.find(n, &|d: &Dom, c| d.tag(c) == "source")
                            .and_then(|s| dom.attr(s, "src").map(String::from))
                    });
                    let src = raw_src.map(|s| resolve_url(&base, &s)).unwrap_or_default();
                    let poster = dom.attr(n, "poster").map(|p| resolve_url(&base, p));
                    if let Some(ref purl) = poster {
                        video_posters.push(purl.clone());
                    }
                    let autoplay = dom.attr(n, "autoplay").is_some();
                    let muted = dom.attr(n, "muted").is_some();
                    videos.insert(
                        n,
                        VideoState {
                            stream_id: None,
                            src,
                            poster,
                            playing: autoplay,
                            muted,
                            pos_ms: 0,
                            dur_ms: 60_000,
                            frame: None,
                            last_fetch_ms: 0,
                            seq: 0,
                            bridge_failed: false,
                            status: String::new(),
                            retry_at_ms: 0,
                        },
                    );
                }
                _ => {}
            }
        }
        // Content hidden with an inline `opacity:0` waits for the page's own scripts to fade it
        // in (github.com's hero, many landing pages). Those scripts don't run here, so show it.
        // With QuickJS too: if the page's JS fails or is cut short, the content must not stay
        // invisible; when it works it simply re-runs its own entrance animation.
        if skipped_app_js || qjs {
            unhide_entrance_animations(&mut dom, &order);
        }
        // Tailwind utilities for classes the page's CSS does not define.
        let mut classes: BTreeSet<String> = BTreeSet::new();
        for &n in &order {
            if let Some(e) = dom.elem(n) {
                for c in &e.classes {
                    classes.insert(c.clone());
                }
            }
        }
        let mut defined: BTreeSet<String> = BTreeSet::new();
        for (sh, tier) in &sheets {
            if *tier != TIER_AUTHOR {
                continue;
            }
            for r in &sh.rules {
                for s in &r.selectors {
                    for p in &s.parts {
                        for c in &p.classes {
                            defined.insert(c.clone());
                        }
                    }
                }
            }
        }
        let tw = tailwind::generate(&classes, &defined, uses_tailwind);
        if !tw.is_empty() {
            let sh = css::parse_stylesheet(&tw);
            // Tailwind preflight-like resets only when the Tailwind runtime is used.
            if uses_tailwind {
                sheets.insert(1, (css::parse_stylesheet(TW_PREFLIGHT), TIER_AUTHOR));
            }
            sheets.push((sh, TIER_AUTHOR));
        }
        let index = RuleIndex::build(&sheets);
        orbyt_kernel::serial_println!("[WEB] CSS listo a los {} ms (red CSS/JS {} ms, parseo CSS {} ms), libre {} KiB", orbyt_kernel::timer::uptime_ms() - t_start, perf_net_ms, perf_css_ms, orbyt_kernel::memory::free_bytes() / 1024);
        Page {
            url: String::from(url),
            trust_unverified: false,
            base,
            title,
            dom,
            sheets,
            index,
            computed: RefCell::new(None),
            layout_cache: RefCell::new(None),
            gen: 1,
            images: BTreeMap::new(),
            failed_images: BTreeSet::new(),
            image_queue: RefCell::new(video_posters),
            focused: None,
            values: BTreeMap::new(),
            scripts,
            script_info,
            pending_nav: None,
            tailwind_css: tw,
            inline_style_changed: false,
            svg_docs: BTreeMap::new(),
            svg_raster: RefCell::new(BTreeMap::new()),
            svg_css: RefCell::new(None),
            videos,
            js_view: core::cell::Cell::new((0.0, 0.0, 0.0)),
            scroll_req: None,
            cookies: String::new(),
            pending_post: None,
            pending_scripts: Vec::new(),
            hovered: None,
            active: None,
            target: None,
            hover_rules: core::cell::Cell::new(0),
        }
    }

    pub fn ui_state(&self) -> css::UiState<'_> {
        css::UiState { hover: self.hovered, active: self.active, target: self.target, values: Some(&self.values), any_state: false }
    }

    /// Whether any rule depends on :hover / :active (else hover changes need no restyle).
    fn uses_hover_rules(&self) -> bool {
        if self.hover_rules.get() == 0 {
            let any = self.sheets.iter().any(|(sh, _)| sh.rules.iter().any(|r| r.selectors.iter().any(sel_has)));
            self.hover_rules.set(if any { 2 } else { 1 });
        }
        self.hover_rules.get() == 2
    }

    /// Nodes on the inclusive ancestor chain of `n`.
    fn chain(&self, n: Option<NodeId>) -> Vec<NodeId> {
        let mut v = Vec::new();
        let mut cur = n;
        while let Some(c) = cur {
            v.push(c);
            cur = self.dom.nodes[c].parent;
        }
        v
    }

    /// Would toggling the hover/active state of any node in `changed` alter matching?
    fn state_sensitive(&self, changed: &[NodeId]) -> bool {
        if !self.uses_hover_rules() {
            return false;
        }
        let sib = css::compute_sib_info(&self.dom);
        let on = css::MatchCtx { dom: &self.dom, sib: &sib, focused: self.focused, ui: css::UiState { any_state: true, ..self.ui_state() } };
        let off = css::MatchCtx { dom: &self.dom, sib: &sib, focused: self.focused, ui: css::UiState { hover: None, active: None, ..self.ui_state() } };
        for (sh, _) in &self.sheets {
            for r in &sh.rules {
                for sel in r.selectors.iter().filter(|s| sel_has(s)) {
                    for &n in changed {
                        if css::matches_selector(&on, n, sel) != css::matches_selector(&off, n, sel) {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    /// Pointer moved over `n`: updates :hover. Returns true if the page must repaint.
    pub fn set_hover(&mut self, n: Option<NodeId>) -> bool {
        let n = n.filter(|&x| self.dom.elem(x).is_some()).or_else(|| n.and_then(|x| self.dom.nodes[x].parent));
        if n == self.hovered {
            return false;
        }
        let old = self.chain(self.hovered);
        let new = self.chain(n);
        self.hovered = n;
        let changed: Vec<NodeId> = old.iter().filter(|x| !new.contains(x)).chain(new.iter().filter(|x| !old.contains(x))).copied().collect();
        if self.state_sensitive(&changed) {
            self.invalidate();
            return true;
        }
        false
    }

    /// Mouse button pressed / released over `n` (:active).
    pub fn set_active(&mut self, n: Option<NodeId>) -> bool {
        if n == self.active {
            return false;
        }
        let mut changed = self.chain(self.active);
        changed.extend(self.chain(n));
        self.active = n;
        if self.state_sensitive(&changed) {
            self.invalidate();
            return true;
        }
        false
    }

    /// URL fragment changed (:target).
    pub fn set_target_fragment(&mut self, frag: &str) {
        let t = if frag.is_empty() { None } else { self.dom.find_by_id(frag) };
        if t != self.target {
            self.target = t;
            self.invalidate();
        }
    }

    pub fn invalidate(&mut self) {
        self.gen += 1;
        self.svg_raster.borrow_mut().clear();
        *self.svg_css.borrow_mut() = None;
    }

    pub fn invalidate_layout_only(&mut self) {
        *self.layout_cache.borrow_mut() = None;
    }

    fn computed(&self, vw: f32, vh: f32) -> Rc<Computed> {
        if let Some((w, g, c)) = self.computed.borrow().as_ref() {
            if *w == vw && *g == self.gen {
                return c.clone();
            }
        }
        let t0 = orbyt_kernel::timer::uptime_ms();
        let mut eng = StyleEngine { sheets: &self.sheets, index: &self.index, vw, vh, media_cache: BTreeMap::new() };
        let c = Rc::new(eng.compute_all(&self.dom, self.focused, self.ui_state()));
        orbyt_kernel::serial_println!("[WEB] estilos calculados en {} ms ({} nodos)", orbyt_kernel::timer::uptime_ms() - t0, self.dom.nodes.len());
        *self.computed.borrow_mut() = Some((vw, self.gen, c.clone()));
        c
    }

    /// Lays out the page for a viewport (cached).
    pub fn layout(&self, vw: f32, vh: f32) -> Rc<LayoutResult> {
        if let Some(c) = self.layout_cache.borrow().as_ref() {
            if c.width == vw && c.height == vh && c.gen == self.gen {
                return c.result.clone();
            }
        }
        let comp = self.computed(vw, vh);
        let t0 = orbyt_kernel::timer::uptime_ms();
        let lay = Layouter::new(&self.dom, &comp.styles, &comp.before, &comp.after, self, vw, vh, self.focused);
        let r = Rc::new(lay.layout());
        orbyt_kernel::serial_println!("[WEB] layout listo en {} ms", orbyt_kernel::timer::uptime_ms() - t0);
        // queue images that are visible in the tree
        {
            let mut q = self.image_queue.borrow_mut();
            q.clear();
            let mut seen = BTreeSet::new();
            collect_image_urls(&r.root, &mut |u: &str| {
                if !u.is_empty() && !self.images.contains_key(u) && !self.failed_images.contains(u) && seen.insert(String::from(u)) {
                    q.push(String::from(u));
                }
            });
            for a in &r.abs {
                collect_image_urls(&a.frag, &mut |u: &str| {
                    if !u.is_empty() && !self.images.contains_key(u) && !self.failed_images.contains(u) && seen.insert(String::from(u)) {
                        q.push(String::from(u));
                    }
                });
            }
        }
        *self.layout_cache.borrow_mut() = Some(LayoutCache { width: vw, height: vh, gen: self.gen, result: r.clone() });
        r
    }

    /// Canvas background (propagated from <html> or <body>, like browsers do).
    pub fn canvas_bg(&self, vw: f32, vh: f32) -> Color {
        let comp = self.computed(vw, vh);
        let get = |n: NodeId| comp.styles.get(n).and_then(|s| s.as_ref()).map(|s| s.bg).filter(|c| c.a > 0);
        get(self.dom.html).or_else(|| get(self.dom.body)).map(|c| if c.a < 255 { blend_white(c) } else { c }).unwrap_or(Color::WHITE)
    }

    pub fn paint(&self, canvas: &mut Canvas, view: Rect, scroll_y: f32, caret_on: bool) -> f32 {
        let vw = view.w as f32;
        let vh = view.h as f32;
        self.js_view.set((vw, vh, scroll_y));
        let lr = self.layout(vw, vh);
        let bg = self.canvas_bg(vw, vh);
        canvas.fill_rect(view.x, view.y, view.w, view.h, bg);
        let vals = |n: usize| self.values.get(&n).cloned();
        let cx = PaintCtx { images: self, ox: view.x as f32, oy: view.y as f32, view, focused: self.focused, caret_on, input_values: &vals };
        paint::NOW_MS.store(orbyt_kernel::timer::uptime_ms(), core::sync::atomic::Ordering::Relaxed);
        paint::paint(canvas, &lr, &cx, scroll_y);
        lr.doc_h
    }

    pub fn doc_height(&self, vw: f32, vh: f32) -> f32 {
        self.layout(vw, vh).doc_h
    }

    /// Loads queued images for up to `budget` items. Returns true if anything changed.
    pub fn pump_images(&mut self, fetch: &dyn Fetcher, budget: usize) -> bool {
        let mut changed = false;
        for _ in 0..budget {
            let next = {
                let mut q = self.image_queue.borrow_mut();
                if q.is_empty() {
                    None
                } else {
                    Some(q.remove(0))
                }
            };
            let Some(url) = next else { break };
            if self.images.len() >= MAX_IMAGES {
                self.image_queue.borrow_mut().clear();
                break;
            }
            match self.load_image(fetch, &url) {
                Some(img) => {
                    self.images.insert(url, img);
                    changed = true;
                }
                None => {
                    self.failed_images.insert(url);
                }
            }
        }
        if changed {
            // image intrinsic sizes may change the layout
            self.gen += 1;
            // keep computed styles: only layout depends on images
            let prev = self.computed.borrow().as_ref().map(|(w, _, c)| (*w, c.clone()));
            if let Some((w, c)) = prev {
                *self.computed.borrow_mut() = Some((w, self.gen, c));
            }
        }
        changed
    }

    /// Removes one queued image URL so Orbit can fetch and decode it on a kernel worker.
    pub fn take_image_request(&mut self) -> Option<String> {
        if self.images.len() >= MAX_IMAGES {
            self.image_queue.borrow_mut().clear();
            return None;
        }
        let mut queue = self.image_queue.borrow_mut();
        if queue.is_empty() { None } else { Some(queue.remove(0)) }
    }

    /// Installs a worker result on the UI thread and invalidates layout if dimensions changed.
    pub fn finish_image_request(&mut self, url: String, image: Option<Img>) -> bool {
        match image {
            Some(img) => { self.images.insert(url, img); }
            None => { self.failed_images.insert(url); }
        }
        self.gen += 1;
        let prev = self.computed.borrow().as_ref().map(|(w, _, c)| (*w, c.clone()));
        if let Some((w, c)) = prev {
            *self.computed.borrow_mut() = Some((w, self.gen, c));
        }
        true
    }

    /// Loads one image: `data:` URIs are decoded locally (SVG, PNG); `.svg` URLs are fetched
    /// as text and kept as vectors; everything else goes through the fetcher.
    fn load_image(&mut self, fetch: &dyn Fetcher, url: &str) -> Option<Img> {
        if url.starts_with("data:") {
            let (mime, bytes) = svg::decode_data_uri(url)?;
            if mime.contains("svg") || bytes.windows(4).take(512).any(|w| w == b"<svg") {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                return self.add_svg(url, &text);
            }
            // PNG, JPEG, GIF, WebP… in a data: URI decode like any downloaded image.
            return crate::apps::browser_engine::decode_web_image("data:", &bytes);
        }
        let path = url.split(|c| c == '?' || c == '#').next().unwrap_or("").to_ascii_lowercase();
        if path.ends_with(".svg") {
            let text = fetch.text(url)?;
            return self.add_svg(url, &text);
        }
        fetch.image(url)
    }

    fn add_svg(&mut self, url: &str, src: &str) -> Option<Img> {
        let doc = svg::SvgDoc::parse(src)?;
        // raster at natural size (capped) for CSS backgrounds; <img> draws the vector
        let (nw, nh) = (doc.w.max(1.0), doc.h.max(1.0));
        let k = (1024.0 / nw).min(1024.0 / nh).min(1.0);
        let w = (nw * k + 0.5) as u32;
        let h = (nh * k + 0.5) as u32;
        let rgba = doc.render(w.max(1), h.max(1), Color::BLACK);
        self.svg_docs.insert(String::from(url), Rc::new(doc));
        Some(Img { w: w.max(1), h: h.max(1), rgba })
    }

    fn svg_css(&self) -> Rc<SvgCss> {
        if let Some(c) = self.svg_css.borrow().as_ref() {
            return c.clone();
        }
        let (vw, vh) = self.computed.borrow().as_ref().map(|(w, _, _)| (*w, 800.0)).unwrap_or((1280.0, 800.0));
        let mut rules = Vec::new();
        for (si, (sh, tier)) in self.sheets.iter().enumerate() {
            if *tier == TIER_UA {
                continue;
            }
            for (ri, r) in sh.rules.iter().enumerate() {
                let svg_specific = r.decls.iter().any(|d| svg::is_svg_prop(&d.name) && !matches!(d.name.as_str(), "display" | "visibility" | "opacity" | "color" | "font-size" | "font-family" | "font-weight"));
                let svg_subject = r.decls.iter().any(|d| svg::is_svg_prop(&d.name))
                    && r.selectors.iter().any(|sel| sel.subject().tag.as_deref().map_or(false, |t| SVG_TAGS.contains(&t)));
                if (svg_specific || svg_subject) && r.media.iter().all(|m| css::media_matches(m, vw, vh)) {
                    rules.push((si, ri));
                }
            }
        }
        let sib = css::compute_sib_info(&self.dom);
        let c = Rc::new(SvgCss { rules, sib });
        *self.svg_css.borrow_mut() = Some(c.clone());
        c
    }

    /// Draws an inline `<svg>` or a standalone SVG image at `(x, y, w, h)` (screen pixels).
    /// Returns false when `src` is not a vector this page knows.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_vector_impl(&self, canvas: &mut Canvas, src: VectorRef, x: f32, y: f32, w: f32, h: f32, color: Color, alpha: u8) -> bool {
        let key = match &src {
            VectorRef::Node(n) => {
                if self.dom.tag(*n) != "svg" {
                    return false;
                }
                format!("#{}", n)
            }
            VectorRef::Url(u) => {
                if !self.svg_docs.contains_key(*u) {
                    return false;
                }
                String::from(*u)
            }
        };
        if w < 0.5 || h < 0.5 {
            return true;
        }
        let iw = (orbyt_gfx::webfont::ceilf(w - 0.01) as u32).clamp(1, (svg::MAX_DIM).max(1));
        let ih = (orbyt_gfx::webfont::ceilf(h - 0.01) as u32).clamp(1, (svg::MAX_DIM).max(1));
        let dx = orbyt_gfx::webfont::roundf(x) as i32;
        let dy = orbyt_gfx::webfont::roundf(y) as i32;
        if canvas.clip().intersect(Rect::new(dx, dy, iw as i32, ih as i32)).is_empty() {
            return true;
        }
        let ck = (key, iw, ih, ((color.r as u32) << 24) | ((color.g as u32) << 16) | ((color.b as u32) << 8) | color.a as u32);
        let cached = self.svg_raster.borrow().get(&ck).cloned();
        let img = match cached {
            Some(i) => i,
            None => {
                let rgba = match &src {
                    VectorRef::Node(n) => {
                        let sc = self.svg_css();
                        let rules: Vec<&css::Rule> = sc.rules.iter().map(|&(si, ri)| &self.sheets[si].0.rules[ri]).collect();
                        svg::render(&self.dom, *n, iw, ih, color, &rules, &sc.sib, None)
                    }
                    VectorRef::Url(u) => self.svg_docs.get(*u).unwrap().render(iw, ih, color),
                };
                let img = Rc::new(Img { w: iw, h: ih, rgba });
                let mut c = self.svg_raster.borrow_mut();
                if c.len() > 160 {
                    c.clear();
                }
                c.insert(ck, img.clone());
                img
            }
        };
        canvas.blit_rgba_scaled(dx, dy, iw as i32, ih as i32, iw as i32, ih as i32, &img.rgba, (0, 0, iw as i32, ih as i32), alpha);
        true
    }

    pub fn has_pending_images(&self) -> bool {
        !self.image_queue.borrow().is_empty()
    }

    // ───────────────────────── hit testing ─────────────────────────

    /// Topmost node at page coordinates (x, y).
    pub fn hit(&self, vw: f32, vh: f32, x: f32, y: f32, scroll_y: f32) -> Option<NodeId> {
        let lr = self.layout(vw, vh);
        // absolute/fixed boxes are on top, last painted first
        for a in lr.abs.iter().rev() {
            let (px, py) = if a.fixed { (x, y - 0.0) } else { (x, y + scroll_y) };
            let view_top = if a.fixed { 0.0 } else { scroll_y };
            if let Some(n) = hit_frag(&a.frag, 0.0, 0.0, px, py, view_top) {
                return Some(n);
            }
        }
        hit_frag(&lr.root, 0.0, 0.0, x, y + scroll_y, scroll_y)
    }

    pub fn ancestors(&self, n: NodeId) -> Vec<NodeId> {
        self.dom.ancestors_inclusive(n)
    }

    /// The link (`<a href>` or interactive element with `href`) containing node n, resolved.
    pub fn link_at(&self, n: NodeId) -> Option<(NodeId, String)> {
        for a in self.dom.ancestors_inclusive(n) {
            let tag = self.dom.tag(a);
            if !matches!(tag, "link" | "base" | "head" | "meta") {
                if let Some(h) = self.dom.attr(a, "href") {
                    let h = h.trim();
                    if h.is_empty() || h.starts_with("javascript:") {
                        return Some((a, String::from(h)));
                    }
                    if h.starts_with('#') {
                        return Some((a, String::from(h)));
                    }
                    return Some((a, resolve_url(&self.base, h)));
                }
            }
        }
        None
    }

    /// Element id string used by the JS bridge.
    pub fn js_id(&self, n: NodeId) -> String {
        if let Some(id) = self.dom.attr(n, "id") {
            if !id.is_empty() && self.dom.find_by_id(id) == Some(n) {
                return String::from(id);
            }
        }
        format!("__o{}", n)
    }

    pub fn node_of(&self, id: &str) -> Option<NodeId> {
        if let Some(rest) = id.strip_prefix("__o") {
            let n: usize = rest.parse().ok()?;
            if n < self.dom.nodes.len() && matches!(self.dom.nodes[n].kind, NodeKind::Element(_) | NodeKind::Text(_)) {
                return Some(n);
            }
            return None;
        }
        if id == "body" {
            return Some(self.dom.body);
        }
        if id == "head" {
            return Some(self.dom.head);
        }
        if id == "html" || id == "document" {
            return Some(self.dom.html);
        }
        self.dom.find_by_id(id)
    }

    pub fn is_text_input(&self, n: NodeId) -> bool {
        match self.dom.tag(n) {
            "textarea" => true,
            "input" => {
                let t = self.dom.attr(n, "type").unwrap_or("text").to_ascii_lowercase();
                !matches!(t.as_str(), "checkbox" | "radio" | "submit" | "button" | "reset" | "image" | "hidden" | "range" | "color" | "file")
            }
            _ => self.dom.attr(n, "contenteditable").map(|v| v != "false").unwrap_or(false),
        }
    }

    pub fn value_of(&self, n: NodeId) -> String {
        if let Some(v) = self.values.get(&n) {
            return v.clone();
        }
        if self.dom.tag(n) == "textarea" {
            return self.dom.text_content(n);
        }
        if self.dom.tag(n) == "select" {
            let opts = self.dom.find_all(n, &|d: &Dom, x| d.tag(x) == "option");
            let sel = opts.iter().find(|&&o| self.dom.attr(o, "selected").is_some()).or(opts.first()).copied();
            return sel.map(|o| self.dom.attr(o, "value").map(String::from).unwrap_or_else(|| dom::collapse_ws(&self.dom.text_content(o)))).unwrap_or_default();
        }
        String::from(self.dom.attr(n, "value").unwrap_or(""))
    }

    pub fn set_value(&mut self, n: NodeId, v: String) {
        self.values.insert(n, v);
        // Text inputs have a fixed control box; changing their displayed value
        // needs repainting but not a whole-document layout. Textareas can grow
        // with their contents, so those still invalidate geometry.
        if self.dom.tag(n) == "textarea" {
            self.invalidate_layout_only();
        }
    }

    pub fn set_focus(&mut self, n: Option<NodeId>) {
        if self.focused != n {
            self.focused = n;
            self.invalidate();
        }
    }

    pub fn toggle_check(&mut self, n: NodeId) {
        let ty = self.dom.attr(n, "type").unwrap_or("").to_ascii_lowercase();
        if ty == "radio" {
            let name = self.dom.attr(n, "name").map(String::from);
            if let Some(name) = name {
                let others = self.dom.find_all(self.dom.html, &|d: &Dom, x| d.tag(x) == "input" && d.attr(x, "name") == Some(name.as_str()));
                for o in others {
                    if let Some(e) = self.dom.elem_mut(o) {
                        e.remove_attr("checked");
                    }
                }
            }
            if let Some(e) = self.dom.elem_mut(n) {
                e.set_attr("checked", "");
            }
        } else if let Some(e) = self.dom.elem_mut(n) {
            if e.attr("checked").is_some() {
                e.remove_attr("checked");
            } else {
                e.set_attr("checked", "");
            }
        }
        self.invalidate();
    }

    /// Toggles a <details> element when its <summary> is clicked.
    pub fn toggle_details(&mut self, n: NodeId) -> bool {
        for a in self.dom.ancestors_inclusive(n) {
            if self.dom.tag(a) == "summary" {
                if let Some(d) = self.dom.nodes[a].parent {
                    if self.dom.tag(d) == "details" {
                        if let Some(e) = self.dom.elem_mut(d) {
                            if e.attr("open").is_some() {
                                e.remove_attr("open");
                            } else {
                                e.set_attr("open", "");
                            }
                        }
                        self.invalidate();
                        return true;
                    }
                }
            }
        }
        false
    }

    /// GET form submission URL for the form containing n.
    /// Builds what submitting the form that contains `n` sends (HTML "constructing the
    /// entry list"): every named, enabled control — hidden fields (CSRF tokens), passwords,
    /// checked checkboxes/radios, selects, textareas, controls linked with `form="id"` —
    /// plus the button that submitted it. Honours method, enctype, action and the button's
    /// formaction / formmethod / formenctype.
    pub fn form_submission(&self, n: NodeId, submitter: Option<NodeId>) -> Option<FormSubmission> {
        let form = self.form_of(n).or_else(|| {
            let fid = self.dom.attr(n, "form")?;
            self.dom.find_by_id(fid)
        })?;
        let submitter = submitter.filter(|&b| {
            let tag = self.dom.tag(b);
            let ty = self.dom.attr(b, "type").unwrap_or(if tag == "button" { "submit" } else { "" }).to_ascii_lowercase();
            (tag == "button" && ty == "submit") || (tag == "input" && matches!(ty.as_str(), "submit" | "image"))
        });
        let pick = |name: &str| -> Option<String> {
            submitter.and_then(|b| self.dom.attr(b, name).map(String::from)).or_else(|| self.dom.attr(form, &name["form".len()..]).map(String::from))
        };
        let method = pick("formmethod").unwrap_or_default().to_ascii_lowercase();
        let method = if method == "post" { "POST" } else if method == "dialog" { return None } else { "GET" };
        let enctype = pick("formenctype").unwrap_or_default().to_ascii_lowercase();
        let action = pick("formaction").unwrap_or_default();

        let form_id = self.dom.attr(form, "id").map(String::from);
        let mut fields = self.dom.find_all(form, &|d: &Dom, x| matches!(d.tag(x), "input" | "select" | "textarea" | "button"));
        if let Some(fid) = &form_id {
            let outside = self.dom.find_all(self.dom.html, &|d: &Dom, x| matches!(d.tag(x), "input" | "select" | "textarea" | "button") && d.attr(x, "form") == Some(fid.as_str()));
            for o in outside {
                if !fields.contains(&o) {
                    fields.push(o);
                }
            }
        }
        let mut entries: Vec<(String, String)> = Vec::new();
        for f in fields {
            let Some(name) = self.dom.attr(f, "name") else { continue };
            if name.is_empty() || self.dom.attr(f, "disabled").is_some() {
                continue;
            }
            if self.dom.ancestors_inclusive(f).iter().any(|&a| self.dom.tag(a) == "fieldset" && self.dom.attr(a, "disabled").is_some()) {
                continue;
            }
            let tag = self.dom.tag(f);
            let ty = self.dom.attr(f, "type").unwrap_or(if tag == "button" { "submit" } else { "text" }).to_ascii_lowercase();
            if tag == "button" || matches!(ty.as_str(), "submit" | "button" | "reset" | "image") {
                if Some(f) == submitter {
                    if ty == "image" {
                        entries.push((format!("{}.x", name), String::from("0")));
                        entries.push((format!("{}.y", name), String::from("0")));
                    } else {
                        entries.push((String::from(name), String::from(self.dom.attr(f, "value").unwrap_or(""))));
                    }
                }
                continue;
            }
            if ty == "file" {
                entries.push((String::from(name), String::new()));
                continue;
            }
            if matches!(ty.as_str(), "checkbox" | "radio") {
                if self.dom.attr(f, "checked").is_none() {
                    continue;
                }
                entries.push((String::from(name), String::from(self.dom.attr(f, "value").unwrap_or("on"))));
                continue;
            }
            if tag == "select" && self.dom.attr(f, "multiple").is_some() {
                for o in self.dom.find_all(f, &|d: &Dom, x| d.tag(x) == "option" && d.attr(x, "selected").is_some()) {
                    let v = self.dom.attr(o, "value").map(String::from).unwrap_or_else(|| dom::collapse_ws(&self.dom.text_content(o)));
                    entries.push((String::from(name), v));
                }
                continue;
            }
            let mut v = self.value_of(f);
            if tag == "textarea" {
                v = v.replace("\r\n", "\n").replace('\n', "\r\n");
            }
            entries.push((String::from(name), v));
            if let Some(dn) = self.dom.attr(f, "dirname").filter(|d| !d.is_empty()) {
                entries.push((String::from(dn), String::from("ltr")));
            }
        }

        let base = if action.trim().is_empty() { self.url.clone() } else { resolve_url(&self.base, action.trim()) };
        let base = String::from(base.split('#').next().unwrap_or(""));
        let urlencoded = || entries.iter().map(|(k, v)| format!("{}={}", form_encode(k), form_encode(v))).collect::<Vec<_>>().join("&");
        if method == "GET" {
            let q = urlencoded();
            let path = base.split('?').next().unwrap_or("");
            let url = if q.is_empty() { format!("{}?", path).trim_end_matches('?').into() } else { format!("{}?{}", path, q) };
            return Some(FormSubmission { method: String::from("GET"), url, body: None, content_type: String::new() });
        }
        if enctype == "multipart/form-data" {
            let boundary = format!("----OrbitFormBoundary{:016x}", orbyt_kernel::timer::ticks().wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let mut body = String::new();
            for (k, v) in &entries {
                body.push_str(&format!("--{}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n{}\r\n", boundary, k.replace('"', "%22"), v));
            }
            body.push_str(&format!("--{}--\r\n", boundary));
            return Some(FormSubmission { method: String::from("POST"), url: base, body: Some(body), content_type: format!("multipart/form-data; boundary={}", boundary) });
        }
        if enctype == "text/plain" {
            let body = entries.iter().map(|(k, v)| format!("{}={}\r\n", k, v)).collect::<String>();
            return Some(FormSubmission { method: String::from("POST"), url: base, body: Some(body), content_type: String::from("text/plain") });
        }
        Some(FormSubmission { method: String::from("POST"), url: base, body: Some(urlencoded()), content_type: String::from("application/x-www-form-urlencoded") })
    }

    /// Name/value pairs of a form (for `new FormData(form)`).
    pub fn form_entries(&self, form: NodeId) -> Vec<(String, String)> {
        let Some(sub) = self.form_submission(form, None) else { return Vec::new() };
        let raw = match (&sub.body, sub.method.as_str()) {
            (Some(b), _) if sub.content_type.starts_with("application/x-www-form-urlencoded") => b.clone(),
            (None, _) => String::from(sub.url.split_once('?').map(|x| x.1).unwrap_or("")),
            _ => String::new(),
        };
        raw.split('&')
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (k, v) = p.split_once('=').unwrap_or((p, ""));
                (form_decode(k), form_decode(v))
            })
            .collect()
    }

    pub fn form_submit_url(&self, n: NodeId) -> Option<String> {
        let form = self.dom.ancestors_inclusive(n).into_iter().find(|&a| self.dom.tag(a) == "form")?;
        let action = self.dom.attr(form, "action").unwrap_or("");
        let method = self.dom.attr(form, "method").unwrap_or("get").to_ascii_lowercase();
        let _ = method;
        let mut q = String::new();
        let fields = self.dom.find_all(form, &|d: &Dom, x| matches!(d.tag(x), "input" | "select" | "textarea"));
        for f in fields {
            let Some(name) = self.dom.attr(f, "name") else { continue };
            if name.is_empty() {
                continue;
            }
            let ty = self.dom.attr(f, "type").unwrap_or("").to_ascii_lowercase();
            if matches!(ty.as_str(), "submit" | "button" | "reset" | "image" | "file") {
                continue;
            }
            if matches!(ty.as_str(), "checkbox" | "radio") && self.dom.attr(f, "checked").is_none() {
                continue;
            }
            let v = if matches!(ty.as_str(), "checkbox" | "radio") { String::from(self.dom.attr(f, "value").unwrap_or("on")) } else { self.value_of(f) };
            if !q.is_empty() {
                q.push('&');
            }
            q.push_str(&form_encode(name));
            q.push('=');
            q.push_str(&form_encode(&v));
        }
        let base = if action.trim().is_empty() { self.url.clone() } else { resolve_url(&self.base, action) };
        let base = base.split('?').next().unwrap_or("").split('#').next().unwrap_or("").to_string_owned();
        Some(if q.is_empty() { base } else { format!("{}?{}", base, q) })
    }

    pub fn form_of(&self, n: NodeId) -> Option<NodeId> {
        self.dom.ancestors_inclusive(n).into_iter().find(|&a| self.dom.tag(a) == "form")
    }

    /// Page y of an element with the given id (for #fragment navigation).
    pub fn anchor_y(&self, vw: f32, vh: f32, frag: &str) -> Option<f32> {
        let n = self.dom.find_by_id(frag).or_else(|| self.dom.find(self.dom.html, &|d: &Dom, x| d.tag(x) == "a" && d.attr(x, "name") == Some(frag)))?;
        let lr = self.layout(vw, vh);
        lr.boxes.get(&n).map(|b| b.1)
    }

    /// Page y positions of laid-out text fragments containing `needle` (case-insensitive).
    pub fn find_text_positions(&self, vw: f32, vh: f32, needle: &str) -> Vec<i32> {
        let mut out = Vec::new();
        let q = needle.trim().to_ascii_lowercase();
        if q.is_empty() {
            return out;
        }
        fn walk(f: &Frag, ox: f32, oy: f32, q: &str, out: &mut Vec<i32>) {
            let ax = ox + f.x + f.dx;
            let ay = oy + f.y + f.dy;
            if let FragKind::Text { text, .. } = &f.kind {
                if text.to_ascii_lowercase().contains(q) {
                    out.push((ay as i32).max(0));
                }
            }
            for c in &f.children {
                walk(c, ax, ay, q, out);
            }
        }
        let lr = self.layout(vw, vh);
        walk(&lr.root, 0.0, 0.0, &q, &mut out);
        for a in &lr.abs {
            walk(&a.frag, 0.0, 0.0, &q, &mut out);
        }
        out.sort_unstable();
        out
    }

    pub fn cursor_is_pointer(&self, n: NodeId) -> bool {
        self.link_at(n).is_some()
            || self.dom.ancestors_inclusive(n).iter().any(|&a| matches!(self.dom.tag(a), "button" | "summary" | "select") || self.dom.attr(a, "onclick").is_some())
    }

    fn apply_inline_style(&mut self, n: NodeId, prop: &str, val: &str) {
        let prop = camel_to_kebab(prop);
        let cur = String::from(self.dom.attr(n, "style").unwrap_or(""));
        let mut decls: Vec<(String, String)> = Vec::new();
        for part in cur.split(';') {
            if let Some((k, v)) = part.split_once(':') {
                let k = k.trim().to_ascii_lowercase();
                if !k.is_empty() && k != prop {
                    decls.push((k, String::from(v.trim())));
                }
            }
        }
        if !val.trim().is_empty() {
            decls.push((prop, String::from(val.trim())));
        }
        let mut s = String::new();
        for (k, v) in decls {
            s.push_str(&k);
            s.push_str(": ");
            s.push_str(&v);
            s.push_str("; ");
        }
        if let Some(e) = self.dom.elem_mut(n) {
            e.set_attr("style", s.trim_end());
        }
        self.invalidate();
    }

    fn inline_style_get(&self, n: NodeId, prop: &str) -> Option<String> {
        let prop = camel_to_kebab(prop);
        let cur = self.dom.attr(n, "style")?;
        for part in cur.split(';') {
            if let Some((k, v)) = part.split_once(':') {
                if k.trim().eq_ignore_ascii_case(&prop) {
                    return Some(String::from(v.trim()));
                }
            }
        }
        None
    }
}

trait ToOwnedString {
    fn to_string_owned(&self) -> String;
}
impl ToOwnedString for str {
    fn to_string_owned(&self) -> String {
        String::from(self)
    }
}

/// What a form submission sends (see `Page::form_submission`).
#[derive(Clone, Debug)]
pub struct FormSubmission {
    pub method: String,
    pub url: String,
    pub body: Option<String>,
    pub content_type: String,
}

fn form_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                let h = core::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|x| u8::from_str_radix(x, 16).ok());
                match h {
                    Some(v) => {
                        out.push(v);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn form_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn camel_to_kebab(p: &str) -> String {
    let mut out = String::new();
    for c in p.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    if out.starts_with("webkit-") || out.starts_with("moz-") {
        out.insert(0, '-');
    }
    out
}

fn blend_white(c: Color) -> Color {
    let a = c.a as u32;
    let m = |v: u8| ((v as u32 * a + 255 * (255 - a)) / 255) as u8;
    Color::rgb(m(c.r), m(c.g), m(c.b))
}

/// Drops inline `opacity: 0` (and the matching hidden transform) from elements that hold
/// visible content, for pages whose fade-in scripts can't run.
fn unhide_entrance_animations(dom: &mut Dom, order: &[NodeId]) {
    for &n in order {
        let Some(st) = dom.attr(n, "style") else { continue };
        let compact: String = st.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
        let hidden = compact.split(';').any(|d| d == "opacity:0" || d == "opacity:0.0" || d == "opacity:0!important");
        if !hidden {
            continue;
        }
        if dom.text_content(n).trim().is_empty() && dom.find(n, &|d: &Dom, x| matches!(d.tag(x), "img" | "svg" | "picture" | "video")).is_none() {
            continue;
        }
        let kept: Vec<&str> = st
            .split(';')
            .filter(|d| {
                let k = d.split(':').next().unwrap_or("").trim().to_ascii_lowercase();
                !d.trim().is_empty() && k != "opacity" && k != "transform" && k != "translate"
            })
            .collect();
        let new_style = kept.join(";");
        if let Some(e) = dom.elem_mut(n) {
            e.set_attr("style", &new_style);
        }
    }
}

/// Does a selector involve :hover / :active anywhere?
fn sel_has(sel: &css::Selector) -> bool {
    sel.parts.iter().any(|c| c.pseudos.iter().any(|p| match p {
        css::Pseudo::Hover | css::Pseudo::Active => true,
        css::Pseudo::Not(l) | css::Pseudo::Is(l) | css::Pseudo::Where(l) | css::Pseudo::Has(l) => l.iter().any(sel_has),
        _ => false,
    }))
}

fn collect_elems(dom: &Dom, root: NodeId, out: &mut Vec<NodeId>) {
    let mut stack = alloc::vec![root];
    while let Some(n) = stack.pop() {
        if let NodeKind::Element(_) = dom.nodes[n].kind {
            out.push(n);
        }
        for &c in dom.nodes[n].children.iter().rev() {
            stack.push(c);
        }
    }
}

fn wrap_media(sh: &mut css::Stylesheet, m: &str) {
    let m = m.trim();
    if m.is_empty() || m.eq_ignore_ascii_case("all") || m.eq_ignore_ascii_case("screen") {
        return;
    }
    for r in sh.rules.iter_mut() {
        r.media.insert(0, String::from(m));
    }
}

fn load_imports(sh: &mut css::Stylesheet, base: &str, fetch: Option<&dyn Fetcher>, count: &mut usize, bytes: &mut usize, depth: usize, out: &mut Vec<(css::Stylesheet, u8)>) {
    if depth > 2 {
        return;
    }
    let Some(f) = fetch else { return };
    let imports = core::mem::take(&mut sh.imports);
    for imp in imports {
        if *count >= 32 || *bytes > 8_000_000 {
            break;
        }
        let abs = resolve_url(base, &imp);
        if abs.contains("fonts.googleapis") {
            continue;
        }
        if let Some(txt) = f.text(&abs) {
            *count += 1;
            *bytes += txt.len();
            let mut s2 = css::parse_stylesheet(&txt);
            load_imports(&mut s2, &abs, fetch, count, bytes, depth + 1, out);
            out.push((s2, TIER_AUTHOR));
        }
    }
}

fn collect_image_urls(f: &Frag, cb: &mut dyn FnMut(&str)) {
    if let FragKind::Image { url } = &f.kind {
        cb(url);
    }
    if let Some(s) = &f.style {
        if let Some(style::BgImage::Url(u)) = &s.bg_image {
            if matches!(f.kind, FragKind::Box | FragKind::InlineBox) && f.w > 0.0 && f.h > 0.0 {
                cb(u);
            }
        }
    }
    for c in &f.children {
        collect_image_urls(c, cb);
    }
}

/// `view_top`: top of the viewport in the same (page) coordinates, for sticky boxes.
fn hit_frag(f: &Frag, px: f32, py: f32, x: f32, y: f32, view_top: f32) -> Option<NodeId> {
    if orbyt_kernel::stackguard::engine_low() {
        return None;
    }
    let fx = px + f.x + f.dx;
    let fy = py + f.y + f.dy;
    if let FragKind::AbsHolder(_) = f.kind {
        return None;
    }
    let inside = x >= fx && x < fx + f.w && y >= fy && y < fy + f.h;
    if f.clip && !inside {
        return None;
    }
    // children: last painted on top (sticky ones are painted after the rest)
    for c in f.children.iter().rev().filter(|c| c.sticky_top.is_some()) {
        let shift = layout::sticky_shift(c, fy, f.h, view_top);
        if let Some(n) = hit_frag(c, fx, fy + shift, x, y, view_top) {
            return Some(n);
        }
    }
    for c in f.children.iter().rev().filter(|c| c.sticky_top.is_none()) {
        if let Some(n) = hit_frag(c, fx, fy, x, y, view_top) {
            return Some(n);
        }
    }
    if inside {
        return f.node;
    }
    None
}

impl ImageSizes for Page {
    fn size_of(&self, url: &str) -> Option<(f32, f32)> {
        if let Some(d) = self.svg_docs.get(url) {
            return Some((d.w, d.h));
        }
        self.images.get(url).map(|i| (i.w as f32, i.h as f32))
    }
    fn resolve(&self, url: &str) -> String {
        resolve_url(&self.base, url)
    }
}

impl ImageSource for Page {
    fn get(&self, url: &str) -> Option<LoadedImage<'_>> {
        self.images.get(url).map(|i| LoadedImage { w: i.w, h: i.h, rgba: &i.rgba })
    }
    fn draw_vector(&self, canvas: &mut Canvas, src: VectorRef, x: f32, y: f32, w: f32, h: f32, color: Color, alpha: u8) -> bool {
        self.draw_vector_impl(canvas, src, x, y, w, h, color, alpha)
    }
    fn video_info(&self, node: usize) -> Option<paint::VideoOverlay<'_>> {
        let st = self.videos.get(&node)?;
        let frame = st.frame.as_ref().map(|i| LoadedImage { w: i.w, h: i.h, rgba: &i.rgba });
        let poster = st
            .poster
            .as_ref()
            .and_then(|u| self.images.get(u))
            .map(|i| LoadedImage { w: i.w, h: i.h, rgba: &i.rgba });
        Some(paint::VideoOverlay {
            frame,
            poster,
            playing: st.playing,
            muted: st.muted,
            pos_ms: st.pos_ms,
            dur_ms: st.dur_ms,
            status: if st.status.is_empty() { None } else { Some(st.status.as_str()) },
        })
    }
}

impl Page {
    pub fn has_playing_video(&self) -> bool {
        self.videos.values().any(|v| v.playing)
    }

    pub fn video_box(&self, vw: f32, vh: f32, n: NodeId) -> Option<(f32, f32, f32, f32)> {
        self.layout(vw, vh).boxes.get(&n).copied()
    }

    /// Video frames need a native video decoder (H.264/VP9/AV1), which OrbytOS does not
    /// have yet: the poster stays up with a clear message instead of a host helper.
    fn ensure_video_opened(&mut self, n: NodeId) {
        if let Some(v) = self.videos.get_mut(&n) {
            v.playing = false;
            v.status = String::from("Este vídeo no se puede reproducir: OrbytOS aún no tiene decodificador de vídeo propio");
        }
    }

    pub fn video_command(&mut self, n: NodeId, cmd: &str) {
        let wants_play = match self.videos.get(&n) {
            Some(v) => match cmd {
                "play" => true,
                "pause" => false,
                _ => !v.playing,
            },
            None => return,
        };
        if wants_play {
            self.ensure_video_opened(n);
        } else if let Some(v) = self.videos.get_mut(&n) {
            v.playing = false;
        }
    }

    pub fn click_video(&mut self, n: NodeId, rel_x: f32, rel_y: f32, box_w: f32, box_h: f32) -> bool {
        if !self.videos.contains_key(&n) {
            return false;
        }
        let in_controls = box_h >= 72.0 && box_w >= 120.0 && rel_y >= box_h - 34.0;
        if in_controls {
            if rel_x < 40.0 {
                self.video_command(n, "toggle");
                return true;
            }
            if rel_x >= box_w - 48.0 {
                if let Some(v) = self.videos.get_mut(&n) {
                    v.muted = !v.muted;
                }
                return true;
            }
            let right_pad = if box_w >= 240.0 { 132.0 } else { 52.0 };
            let track_x = 40.0;
            let track_w = (box_w - 40.0 - right_pad).max(30.0);
            if rel_x >= track_x && rel_x <= track_x + track_w {
                let ratio = ((rel_x - track_x) / track_w).clamp(0.0, 1.0);
                if let Some(v) = self.videos.get_mut(&n) {
                    v.pos_ms = (ratio * v.dur_ms.max(1) as f32) as u64;
                    v.last_fetch_ms = 0;
                }
                return true;
            }
        }
        self.video_command(n, "toggle");
        true
    }

    pub fn tick_videos(&mut self) -> bool {
        // Nothing decodes frames yet (see `ensure_video_opened`).
        false
    }
}

// ───────────────────────────── JS bridge ─────────────────────────────

impl crate::javakit::JsDomHost for Page {
    fn url(&self) -> String {
        self.url.clone()
    }
    fn get_title(&self) -> String {
        self.title.clone()
    }
    fn set_title(&mut self, t: String) {
        self.title = t;
    }
    fn has_element(&self, id: &str) -> bool {
        self.node_of(id).is_some()
    }
    fn get_element_text(&self, id: &str) -> Option<String> {
        let n = self.node_of(id)?;
        Some(self.dom.text_content(n))
    }
    fn set_element_text(&mut self, id: &str, text: String) {
        if let Some(n) = self.node_of(id) {
            if text.contains('<') && text.contains('>') {
                self.dom.set_inner_html(n, &text);
            } else {
                self.dom.set_text_content(n, &text);
            }
            self.invalidate();
        }
    }
    fn get_element_tag(&self, id: &str) -> Option<String> {
        let n = self.node_of(id)?;
        Some(self.dom.tag(n).to_ascii_uppercase())
    }
    fn write_html(&mut self, html: String) {
        let body = self.dom.body;
        dom::parse_into(&mut self.dom, body, &html);
        self.invalidate();
    }
    fn get_input_value(&self, id: &str) -> Option<String> {
        let n = self.node_of(id)?;
        Some(self.value_of(n))
    }
    fn set_input_value(&mut self, id: &str, val: String) {
        if let Some(n) = self.node_of(id) {
            self.values.insert(n, val);
            // Control values are painted from `values`; they do not change CSS.
            // Text inputs use a stable control box, so preserve both style and
            // layout caches while typing. Textareas and value-labelled buttons
            // can change their intrinsic size and need a layout pass.
            let tag = self.dom.tag(n);
            let ty = self.dom.attr(n, "type").unwrap_or("").to_ascii_lowercase();
            if tag != "input" || matches!(ty.as_str(), "button" | "submit" | "reset" | "image") {
                self.invalidate_layout_only();
            }
        }
    }
    fn get_style_prop(&self, id: &str, prop: &str) -> Option<String> {
        let n = self.node_of(id)?;
        Some(self.inline_style_get(n, prop).unwrap_or_default())
    }
    fn set_style_prop(&mut self, id: &str, prop: &str, val: String) {
        if let Some(n) = self.node_of(id) {
            self.apply_inline_style(n, prop, &val);
        }
    }
    fn query_selector(&mut self, sel: &str) -> Option<String> {
        self.query_selector_all_nodes(sel, true).first().map(|&n| cid(n))
    }
    fn query_selector_all(&mut self, sel: &str) -> Vec<String> {
        self.query_selector_all_nodes(sel, false).into_iter().map(cid).collect()
    }
    fn has_class(&self, id: &str, cls: &str) -> bool {
        self.node_of(id).and_then(|n| self.dom.elem(n)).map(|e| e.has_class(cls)).unwrap_or(false)
    }
    fn add_class(&mut self, id: &str, cls: &str) {
        if let Some(n) = self.node_of(id) {
            if let Some(e) = self.dom.elem_mut(n) {
                if !e.has_class(cls) {
                    e.classes.push(String::from(cls));
                    e.sync_class_attr();
                }
            }
            self.ensure_tailwind_for(cls);
            self.invalidate();
        }
    }
    fn remove_class(&mut self, id: &str, cls: &str) {
        if let Some(n) = self.node_of(id) {
            if let Some(e) = self.dom.elem_mut(n) {
                e.classes.retain(|c| c != cls);
                e.sync_class_attr();
            }
            self.invalidate();
        }
    }
    fn append_child_html(&mut self, parent_id: &str, tag: &str, text: String) -> Option<String> {
        let p = self.node_of(parent_id)?;
        let tag = tag.to_ascii_lowercase();
        let el = self.dom.create_element(&tag, Vec::new());
        if !text.is_empty() {
            if text.contains('<') {
                dom::parse_into(&mut self.dom, el, &text);
            } else {
                let t = self.dom.create_text(&text);
                self.dom.append(el, t);
            }
        }
        self.dom.append(p, el);
        self.invalidate();
        Some(self.js_id(el))
    }
    fn remove_element(&mut self, id: &str) {
        if let Some(n) = self.node_of(id) {
            self.dom.detach(n);
            self.invalidate();
        }
    }
    fn request_navigate(&mut self, url: String) {
        self.pending_nav = Some(resolve_url(&self.base, &url));
    }
    fn video_control(&mut self, id: &str, cmd: &str) {
        if let Some(n) = self.node_of(id) {
            self.video_command(n, cmd);
        }
    }

    // ── extended DOM API ──
    fn canon_id(&self, id: &str) -> Option<String> {
        self.node_of(id).map(cid)
    }
    fn set_text(&mut self, id: &str, text: String) {
        if let Some(n) = self.node_of(id) {
            if let NodeKind::Text(t) = &mut self.dom.nodes[n].kind {
                *t = text;
            } else {
                self.dom.set_text_content(n, &text);
            }
            self.invalidate();
        }
    }
    fn get_attr(&self, id: &str, name: &str) -> Option<String> {
        let n = self.node_of(id)?;
        self.dom.attr(n, name).map(String::from)
    }
    fn set_attr(&mut self, id: &str, name: &str, val: String) {
        let Some(n) = self.node_of(id) else { return };
        if let Some(e) = self.dom.elem_mut(n) {
            e.set_attr(name, &val);
        }
        if name == "class" && !self.tailwind_css.is_empty() {
            for c in dom::split_classes(&val) {
                self.ensure_tailwind_for(&c);
            }
        }
        if name == "value" {
            self.values.remove(&n);
        }
        if name == "src" && matches!(self.dom.tag(n), "img") {
            self.invalidate_layout_only();
        }
        self.invalidate();
    }
    fn remove_attr(&mut self, id: &str, name: &str) {
        if let Some(n) = self.node_of(id) {
            if let Some(e) = self.dom.elem_mut(n) {
                e.remove_attr(name);
            }
            self.invalidate();
        }
    }
    fn attr_names(&self, id: &str) -> Vec<String> {
        self.node_of(id).and_then(|n| self.dom.elem(n)).map(|e| e.attrs.iter().map(|(k, _)| k.clone()).collect()).unwrap_or_default()
    }
    fn parent_of(&self, id: &str) -> Option<String> {
        let n = self.node_of(id)?;
        let p = self.dom.nodes[n].parent?;
        match self.dom.nodes[p].kind {
            NodeKind::Element(_) => Some(cid(p)),
            _ => None,
        }
    }
    fn children_of(&self, id: &str, with_text: bool) -> Vec<String> {
        let Some(n) = self.node_of(id) else { return Vec::new() };
        self.dom.nodes[n]
            .children
            .iter()
            .filter(|&&c| match &self.dom.nodes[c].kind {
                NodeKind::Element(_) => true,
                NodeKind::Text(_) => with_text,
                _ => false,
            })
            .map(|&c| cid(c))
            .collect()
    }
    fn sibling_of(&self, id: &str, next: bool, elems_only: bool) -> Option<String> {
        let n = self.node_of(id)?;
        let p = self.dom.nodes[n].parent?;
        let kids = &self.dom.nodes[p].children;
        let pos = kids.iter().position(|&c| c == n)?;
        let ok = |c: NodeId| match &self.dom.nodes[c].kind {
            NodeKind::Element(_) => true,
            NodeKind::Text(_) => !elems_only,
            _ => false,
        };
        if next {
            kids[pos + 1..].iter().copied().find(|&c| ok(c)).map(cid)
        } else {
            kids[..pos].iter().rev().copied().find(|&c| ok(c)).map(cid)
        }
    }
    fn same_node(&self, a: &str, b: &str) -> bool {
        let x = self.node_of(a);
        x.is_some() && x == self.node_of(b)
    }
    fn node_type(&self, id: &str) -> u8 {
        match self.node_of(id).map(|n| &self.dom.nodes[n].kind) {
            Some(NodeKind::Text(_)) => 3,
            Some(NodeKind::Comment) => 8,
            Some(NodeKind::Document) => 9,
            _ => 1,
        }
    }
    fn create_element(&mut self, tag: &str) -> Option<String> {
        Some(cid(self.dom.create_element(tag, Vec::new())))
    }
    fn create_text(&mut self, text: &str) -> Option<String> {
        Some(cid(self.dom.create_text(text)))
    }
    fn insert_node(&mut self, parent: &str, child: &str, before: Option<&str>) -> bool {
        let (Some(p), Some(c)) = (self.node_of(parent), self.node_of(child)) else { return false };
        if p == c || self.dom.ancestors_inclusive(p).contains(&c) {
            return false;
        }
        let b = before.and_then(|b| self.node_of(b)).filter(|&b| self.dom.nodes[b].parent == Some(p));
        let moved: Vec<NodeId> = if self.dom.tag(c) == "#fragment" { self.dom.nodes[c].children.clone() } else { alloc::vec![c] };
        for k in &moved {
            self.dom.insert_before(p, *k, b);
        }
        // runtime-inserted scripts and utility classes
        for k in moved {
            let mut all = Vec::new();
            collect_elems(&self.dom, k, &mut all);
            for e in all {
                if self.dom.tag(e) == "script" && self.dom.is_attached(e) {
                    let ty = self.dom.attr(e, "type").unwrap_or("").to_ascii_lowercase();
                    if ty.is_empty() || ty.contains("javascript") || ty == "module" {
                        let src = self.dom.attr(e, "src").map(String::from);
                        let code = match src {
                            Some(u) if !u.is_empty() => {
                                let abs = resolve_url(&self.base, &u);
                                self.http_text(&abs, "GET", None).map(|r| r.1).unwrap_or_default()
                            }
                            _ => self.dom.text_content(e),
                        };
                        if !code.trim().is_empty() && self.pending_scripts.len() < 32 {
                            self.pending_scripts.push(code);
                        }
                    }
                }
                if !self.tailwind_css.is_empty() {
                    let cls: Vec<String> = self.dom.elem(e).map(|x| x.classes.clone()).unwrap_or_default();
                    for cl in cls {
                        self.ensure_tailwind_for(&cl);
                    }
                }
            }
        }
        self.invalidate();
        true
    }
    fn detach_node(&mut self, id: &str) {
        if let Some(n) = self.node_of(id) {
            self.dom.detach(n);
            self.invalidate();
        }
    }
    fn inner_html(&self, id: &str) -> Option<String> {
        Some(self.dom.inner_html(self.node_of(id)?))
    }
    fn set_inner_html(&mut self, id: &str, html: String) {
        if let Some(n) = self.node_of(id) {
            self.dom.set_inner_html(n, &html);
            if !self.tailwind_css.is_empty() {
                let mut all = Vec::new();
                collect_elems(&self.dom, n, &mut all);
                for e in all {
                    let cls: Vec<String> = self.dom.elem(e).map(|x| x.classes.clone()).unwrap_or_default();
                    for cl in cls {
                        self.ensure_tailwind_for(&cl);
                    }
                }
            }
            self.invalidate();
        }
    }
    fn outer_html(&self, id: &str) -> Option<String> {
        let n = self.node_of(id)?;
        let mut s = String::new();
        self.dom.serialize(n, &mut s);
        Some(s)
    }
    fn insert_adjacent_html(&mut self, id: &str, pos: &str, html: String) {
        let Some(n) = self.node_of(id) else { return };
        let tmp = self.dom.create_element("div", Vec::new());
        dom::parse_into(&mut self.dom, tmp, &html);
        let kids = self.dom.nodes[tmp].children.clone();
        let parent = self.dom.nodes[n].parent;
        match pos {
            "beforebegin" | "replace" => {
                if let Some(p) = parent {
                    for k in kids {
                        self.dom.insert_before(p, k, Some(n));
                    }
                    if pos == "replace" {
                        self.dom.detach(n);
                    }
                }
            }
            "afterend" => {
                if let Some(p) = parent {
                    let sib = self.dom.nodes[p].children.iter().position(|&c| c == n).and_then(|i| self.dom.nodes[p].children.get(i + 1).copied());
                    for k in kids {
                        self.dom.insert_before(p, k, sib);
                    }
                }
            }
            "afterbegin" => {
                let first = self.dom.nodes[n].children.first().copied();
                for k in kids {
                    self.dom.insert_before(n, k, first);
                }
            }
            _ => {
                for k in kids {
                    self.dom.append(n, k);
                }
            }
        }
        self.invalidate();
    }
    fn query_in(&mut self, root: &str, sel: &str, first: bool) -> Vec<String> {
        let Some(r) = self.node_of(root) else { return Vec::new() };
        let Some(list) = css::parse_selector_list(sel) else { return Vec::new() };
        let sib = css::compute_sib_info(&self.dom);
        let cx = css::MatchCtx { dom: &self.dom, sib: &sib, focused: self.focused, ui: self.ui_state() };
        let mut all = Vec::new();
        collect_elems(&self.dom, r, &mut all);
        let mut out = Vec::new();
        for n in all {
            if n != r && list.iter().any(|s| s.pseudo_elem.is_none() && css::matches_selector(&cx, n, s)) {
                out.push(cid(n));
                if first {
                    break;
                }
            }
        }
        out
    }
    fn matches_sel(&mut self, id: &str, sel: &str) -> bool {
        let Some(n) = self.node_of(id) else { return false };
        if !matches!(self.dom.nodes[n].kind, NodeKind::Element(_)) {
            return false;
        }
        let Some(list) = css::parse_selector_list(sel) else { return false };
        let sib = css::compute_sib_info(&self.dom);
        let cx = css::MatchCtx { dom: &self.dom, sib: &sib, focused: self.focused, ui: self.ui_state() };
        list.iter().any(|s| s.pseudo_elem.is_none() && css::matches_selector(&cx, n, s))
    }
    fn clone_node(&mut self, id: &str, deep: bool) -> Option<String> {
        let n = self.node_of(id)?;
        Some(cid(self.clone_rec(n, deep, 0)))
    }
    fn rect_of(&mut self, id: &str) -> Option<(f64, f64, f64, f64)> {
        let n = self.node_of(id)?;
        if !self.dom.is_attached(n) {
            return Some((0.0, 0.0, 0.0, 0.0));
        }
        let (vw, vh, _) = self.view_size();
        let lr = self.layout(vw, vh);
        if let Some(&(x, y, w, h)) = lr.boxes.get(&n) {
            return Some((x as f64, y as f64, w as f64, h as f64));
        }
        // inline element: union of descendant boxes, else the nearest boxed ancestor
        let mut all = Vec::new();
        collect_elems(&self.dom, n, &mut all);
        let mut u: Option<(f32, f32, f32, f32)> = None;
        for e in all {
            if let Some(&(x, y, w, h)) = lr.boxes.get(&e) {
                u = Some(match u {
                    None => (x, y, x + w, y + h),
                    Some((a, b, c, d)) => (a.min(x), b.min(y), c.max(x + w), d.max(y + h)),
                });
            }
        }
        if let Some((a, b, c, d)) = u {
            return Some((a as f64, b as f64, (c - a) as f64, (d - b) as f64));
        }
        for a in self.dom.ancestors_inclusive(n) {
            if let Some(&(x, y, w, _)) = lr.boxes.get(&a) {
                return Some((x as f64, y as f64, w as f64, 0.0));
            }
        }
        None
    }
    fn viewport(&self) -> (f64, f64) {
        let (w, h, _) = self.view_size();
        (w as f64, h as f64)
    }
    fn scroll_pos(&self) -> f64 {
        self.scroll_req.unwrap_or(self.js_view.get().2) as f64
    }
    fn scroll_to(&mut self, y: f64) {
        self.scroll_req = Some(y.max(0.0) as f32);
    }
    fn fetch(&mut self, url: &str, method: &str, body: Option<String>) -> Option<(u16, String)> {
        let abs = resolve_url(&self.base, url);
        self.http_text(&abs, method, body)
    }
    fn focus(&mut self, id: Option<&str>) {
        let n = id.and_then(|i| self.node_of(i));
        self.set_focus(n);
    }
    fn focused(&self) -> Option<String> {
        self.focused.map(cid)
    }
    fn checked(&self, id: &str) -> bool {
        self.node_of(id).map(|n| self.dom.attr(n, "checked").is_some()).unwrap_or(false)
    }
    fn set_checked(&mut self, id: &str, on: bool) {
        let Some(n) = self.node_of(id) else { return };
        let ty = self.dom.attr(n, "type").unwrap_or("").to_ascii_lowercase();
        if on && ty == "radio" {
            self.toggle_check(n);
        } else if let Some(e) = self.dom.elem_mut(n) {
            if on {
                e.set_attr("checked", "");
            } else {
                e.remove_attr("checked");
            }
        }
        self.invalidate();
    }
    fn computed_style(&mut self, id: &str, prop: &str) -> Option<String> {
        let n = self.node_of(id)?;
        if let Some(v) = self.inline_style_get(n, prop) {
            return Some(v);
        }
        let (vw, vh, _) = self.view_size();
        let comp = self.computed(vw, vh);
        let st = comp.styles.get(n).cloned().flatten()?;
        let rgb = |c: Color| if c.a == 255 { format!("rgb({}, {}, {})", c.r, c.g, c.b) } else { format!("rgba({}, {}, {}, {})", c.r, c.g, c.b, crate::javakit::format_num(c.a as f64 / 255.0)) };
        let kebab = |d: String| camel_to_kebab(&d).trim_start_matches('-').into();
        Some(match prop {
            "display" => kebab(format!("{:?}", st.display)),
            "position" => kebab(format!("{:?}", st.position)),
            "color" => rgb(st.color),
            "background-color" => rgb(st.bg),
            "opacity" => crate::javakit::format_num(st.opacity as f64),
            "font-size" => format!("{}px", crate::javakit::format_num(st.font_size as f64)),
            "visibility" => String::from("visible"),
            "width" | "height" => {
                let r = self.rect_of(id).unwrap_or((0.0, 0.0, 0.0, 0.0));
                format!("{}px", crate::javakit::format_num(if prop == "width" { r.2 } else { r.3 }))
            }
            _ => String::new(),
        })
    }
    fn cookie(&self) -> String {
        // Real cookie jar (HttpOnly cookies stay hidden from scripts). Pages that aren't
        // http(s) (orbyt://, file://) keep a private in-memory jar.
        if self.url.starts_with("http") {
            orbyt_kernel::net::cookies::document_cookie(&self.url)
        } else {
            self.cookies.clone()
        }
    }
    fn set_cookie(&mut self, c: String) {
        if self.url.starts_with("http") {
            orbyt_kernel::net::cookies::set_document_cookie(&self.url, &c);
            return;
        }
        let first = c.split(';').next().unwrap_or("").trim();
        let Some((k, v)) = first.split_once('=') else { return };
        let k = k.trim();
        let expired = c.to_ascii_lowercase().contains("max-age=0") || c.to_ascii_lowercase().contains("1970");
        let mut parts: Vec<String> = self.cookies.split("; ").filter(|p| !p.is_empty() && p.split('=').next() != Some(k)).map(String::from).collect();
        if !expired {
            parts.push(format!("{}={}", k, v.trim()));
        }
        self.cookies = parts.join("; ");
    }
    fn submit_form(&mut self, id: &str) {
        if let Some(n) = self.node_of(id) {
            if let Some(sub) = self.form_submission(n, None) {
                if sub.method == "GET" {
                    self.pending_nav = Some(sub.url);
                } else {
                    self.pending_post = Some(sub);
                }
            }
        }
    }
    fn form_entries_of(&self, id: &str) -> Vec<(String, String)> {
        self.node_of(id).map(|n| self.form_entries(n)).unwrap_or_default()
    }
    fn fetch_ex(&mut self, url: &str, method: &str, headers: &[(String, String)], body: Option<String>) -> Option<crate::javakit::FetchResult> {
        let abs = resolve_url(&self.base, url);
        self.http_full(&abs, method, headers, body)
    }
}

/// Canonical JS id of a node (stable even if its id attribute changes).
fn cid(n: NodeId) -> String {
    format!("__o{}", n)
}

impl Page {
    fn view_size(&self) -> (f32, f32, f32) {
        let (w, h, s) = self.js_view.get();
        if w > 0.0 { (w, h, s) } else { (1024.0, 700.0, 0.0) }
    }

    fn clone_rec(&mut self, n: NodeId, deep: bool, depth: usize) -> NodeId {
        let new = match self.dom.nodes[n].kind.clone() {
            NodeKind::Element(e) => self.dom.create_element(&e.tag, e.attrs.clone()),
            NodeKind::Text(t) => self.dom.create_text(&t),
            _ => self.dom.create_text(""),
        };
        if deep && depth < 64 {
            for c in self.dom.nodes[n].children.clone() {
                let k = self.clone_rec(c, true, depth + 1);
                self.dom.append(new, k);
            }
        }
        new
    }

    /// Blocking HTTP(S)/file request used by fetch(), XMLHttpRequest and dynamic scripts.
    fn http_text(&self, abs: &str, method: &str, body: Option<String>) -> Option<(u16, String)> {
        if let Some(p) = abs.strip_prefix("file://") {
            return orbyt_kernel::fs::read_to_string(p).ok().map(|t| (200, t));
        }
        if !(abs.starts_with("http://") || abs.starts_with("https://")) {
            return None;
        }
        if !crate::prefs::is_network_allowed() || !orbyt_kernel::net::is_ready() {
            return None;
        }
        let hdr = match body.as_deref().map(str::trim_start) {
            Some(b) if b.starts_with('{') || b.starts_with('[') => "Content-Type: application/json\r\n",
            Some(_) => "Content-Type: application/x-www-form-urlencoded\r\n",
            None => "",
        };
        let m = if method.is_empty() { "GET" } else { method };
        let referer = if self.url.starts_with("http") { Some(self.url.as_str()) } else { None };
        match orbyt_kernel::net::http_request_ex(m, abs, hdr, body.as_deref().map(|b| b.as_bytes()), referer, 8_000, 2_000_000) {
            Ok(r) => Some((r.status_code, String::from_utf8_lossy(&r.body).into_owned())),
            Err(_) => None,
        }
    }

    /// fetch()/XHR with request headers; returns status, final URL, response headers and body.
    fn http_full(&self, abs: &str, method: &str, headers: &[(String, String)], body: Option<String>) -> Option<crate::javakit::FetchResult> {
        if let Some(p) = abs.strip_prefix("file://") {
            return orbyt_kernel::fs::read_to_string(p).ok().map(|t| crate::javakit::FetchResult { status: 200, url: String::from(abs), headers: Vec::new(), body: t, redirected: false });
        }
        if abs.starts_with("data:") {
            let (meta, data) = abs[5..].split_once(',').unwrap_or(("", ""));
            let txt = if meta.ends_with(";base64") { String::from_utf8_lossy(&crate::javakit::base64_decode(data)).into_owned() } else { form_decode(data) };
            let ct = String::from(meta.trim_end_matches(";base64"));
            return Some(crate::javakit::FetchResult { status: 200, url: String::from(abs), headers: alloc::vec![(String::from("content-type"), ct)], body: txt, redirected: false });
        }
        if !(abs.starts_with("http://") || abs.starts_with("https://")) {
            return None;
        }
        if !crate::prefs::is_network_allowed() || !orbyt_kernel::net::is_ready() {
            return None;
        }
        let mut hdr = String::new();
        let mut has_ct = false;
        for (k, v) in headers {
            let k = k.trim();
            if k.is_empty() || k.contains(['\r', '\n', ':']) || v.contains(['\r', '\n']) {
                continue;
            }
            // Headers a page may not set (the browser controls them).
            let kl = k.to_ascii_lowercase();
            if matches!(kl.as_str(), "host" | "content-length" | "connection" | "cookie" | "cookie2" | "user-agent" | "accept-encoding" | "origin" | "referer") {
                continue;
            }
            if kl == "content-type" {
                has_ct = true;
            }
            hdr.push_str(&format!("{}: {}\r\n", k, v));
        }
        if !has_ct {
            match body.as_deref().map(str::trim_start) {
                Some(b) if b.starts_with('{') || b.starts_with('[') => hdr.push_str("Content-Type: application/json\r\n"),
                Some(_) => hdr.push_str("Content-Type: text/plain;charset=UTF-8\r\n"),
                None => {}
            }
        }
        let m = if method.is_empty() { "GET" } else { method };
        let referer = if self.url.starts_with("http") { Some(self.url.as_str()) } else { None };
        match orbyt_kernel::net::http_request_ex(m, abs, &hdr, body.as_deref().map(|b| b.as_bytes()), referer, 12_000, 9_000_000) {
            Ok(r) => Some(crate::javakit::FetchResult {
                status: r.status_code,
                url: r.final_url.clone(),
                redirected: r.redirected,
                body: String::from_utf8_lossy(&r.body).into_owned(),
                headers: r.headers.into_iter().filter(|(k, _)| k != "set-cookie").collect(),
            }),
            Err(_) => None,
        }
    }
}

impl Page {
    pub fn query_selector_all_nodes(&self, sel: &str, first_only: bool) -> Vec<NodeId> {
        let Some(list) = css::parse_selector_list(sel) else { return Vec::new() };
        let sib = css::compute_sib_info(&self.dom);
        let cx = css::MatchCtx { dom: &self.dom, sib: &sib, focused: self.focused, ui: self.ui_state() };
        let mut all = Vec::new();
        collect_elems(&self.dom, self.dom.html, &mut all);
        let mut out = Vec::new();
        for n in all {
            if list.iter().any(|s| s.pseudo_elem.is_none() && css::matches_selector(&cx, n, s)) {
                out.push(n);
                if first_only {
                    break;
                }
            }
        }
        out
    }

    /// When JS adds a utility class at runtime, generate its rule if needed.
    fn ensure_tailwind_for(&mut self, cls: &str) {
        let mut one = BTreeSet::new();
        one.insert(String::from(cls));
        let mut defined = BTreeSet::new();
        for (sh, _) in &self.sheets {
            for r in &sh.rules {
                for s in &r.selectors {
                    for p in &s.parts {
                        if p.classes.iter().any(|c| c == cls) {
                            defined.insert(String::from(cls));
                        }
                    }
                }
            }
        }
        if defined.contains(cls) {
            return;
        }
        let css_txt = tailwind::generate(&one, &defined, true);
        if !css_txt.is_empty() {
            self.sheets.push((css::parse_stylesheet(&css_txt), TIER_AUTHOR));
            self.index = RuleIndex::build(&self.sheets);
        }
    }
}

const TW_PREFLIGHT: &str = r#"
*, ::before, ::after { box-sizing: border-box; border-width: 0; border-style: solid; border-color: #e5e7eb; }
html { line-height: 1.5; font-family: ui-sans-serif, system-ui, sans-serif; tab-size: 4; }
body { margin: 0; line-height: inherit; }
hr { height: 0; color: inherit; border-top-width: 1px; }
h1, h2, h3, h4, h5, h6 { font-size: inherit; font-weight: inherit; }
a { color: inherit; text-decoration: inherit; }
b, strong { font-weight: bolder; }
code, kbd, samp, pre { font-family: ui-monospace, monospace; font-size: 1em; }
table { text-indent: 0; border-color: inherit; border-collapse: collapse; }
button, input, optgroup, select, textarea { font-family: inherit; font-size: 100%; font-weight: inherit; line-height: inherit; color: inherit; margin: 0; padding: 0; }
button, select { text-transform: none; }
button, [type='button'], [type='reset'], [type='submit'] { background-color: transparent; background-image: none; }
blockquote, dl, dd, h1, h2, h3, h4, h5, h6, hr, figure, p, pre { margin: 0; }
fieldset { margin: 0; padding: 0; }
ol, ul, menu { list-style: none; margin: 0; padding: 0; }
textarea { resize: vertical; }
input::placeholder, textarea::placeholder { color: #9ca3af; }
button, [role="button"] { cursor: pointer; }
img, svg, video, canvas, audio, iframe, embed, object { display: block; vertical-align: middle; }
img, video { max-width: 100%; height: auto; }
[hidden] { display: none; }
"#;
