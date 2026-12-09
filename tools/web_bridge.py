#!/usr/bin/env python3
"""
OrbytOS Host Web Bridge (HTTPS / Search / Image Transcoder)

Runs on 127.0.0.1:8088 on the host OS. Inside VirtualBox NAT networking,
OrbytOS connects directly to 10.0.2.2:8088 over its bare-metal Intel e1000 + TCP/IP stack.
"""

from html import escape, unescape
from html.parser import HTMLParser
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import BytesIO
import gzip
import json
import os
import re
import struct
import sys
import threading
import unicodedata
import urllib.error
import urllib.parse
import urllib.request

from PIL import Image

HOST = "127.0.0.1"
PORT = 8088
BROWSER_UA = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36"
WIKI_UA = "OrbytOS-Orbit/1.0 (Educational Bare-Metal OS Project; python-urllib)"
BRIDGE_BASE = "http://10.0.2.2:8088"
MAX_IMAGES_PER_PAGE = 4
MAX_HTML_BYTES = 46_000


def select_user_agent(url: str) -> str:
    host = urllib.parse.urlparse(url).netloc.lower()
    if "wikimedia.org" in host or "wikipedia.org" in host or "wikibooks.org" in host:
        return WIKI_UA
    return BROWSER_UA


def fetch_raw(url: str, timeout: int = 12, accept: str = "text/html,application/xhtml+xml,*/*;q=0.8"):
    req = urllib.request.Request(
        url,
        headers={
            "User-Agent": select_user_agent(url),
            "Accept": accept,
            "Accept-Language": "es-ES,es;q=0.9,en;q=0.8",
            "Accept-Encoding": "gzip",
        },
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        data = resp.read(2_500_000)
        enc = (resp.headers.get("Content-Encoding") or "").lower()
        if "gzip" in enc:
            data = gzip.decompress(data)
        ctype = resp.headers.get("Content-Type") or "text/html; charset=utf-8"
        final_url = resp.geturl()
        return resp.status, ctype, final_url, data


def decode_text(data: bytes, ctype: str) -> str:
    charset = "utf-8"
    m = re.search(r"charset=([A-Za-z0-9_\-]+)", ctype, re.IGNORECASE)
    if m:
        charset = m.group(1)
    try:
        return data.decode(charset, errors="replace")
    except LookupError:
        return data.decode("utf-8", errors="replace")


def is_bot_blocked(status: int, html_text: str) -> bool:
    if status in (403, 429):
        lower = html_text.lower()
        if any(k in lower for k in ("captcha", "cloudflare", "cf-chl", "verify you are human", "robot")):
            return True
    return False


class OrbitHtmlCleaner(HTMLParser):
    SKIP_TAGS = {"script", "style", "noscript", "svg", "template", "iframe", "canvas", "form", "nav", "footer"}
    KEEP_TAGS = {
        "h1", "h2", "h3", "h4", "p", "li", "ul", "ol",
        "blockquote", "pre", "code", "b", "strong", "hr", "br", "a", "img",
    }

    def __init__(self, base_url: str):
        super().__init__(convert_charrefs=False)
        self.base_url = base_url
        self.title = ""
        self.in_title = False
        self.skip_depth = 0
        self.out = []
        self.open_links = 0
        self.image_count = 0

    def handle_starttag(self, tag, attrs):
        tag = tag.lower()
        attr_map = {k.lower(): (v or "") for k, v in attrs}
        if tag == "title":
            self.in_title = True
            return
        if tag in self.SKIP_TAGS:
            self.skip_depth += 1
            return
        if self.skip_depth > 0:
            return

        if tag == "a":
            href = attr_map.get("href", "").strip()
            if href and not href.startswith("#") and not href.lower().startswith("javascript:"):
                abs_url = urllib.parse.urljoin(self.base_url, href)
                if abs_url.startswith("http://") or abs_url.startswith("https://"):
                    self.out.append(f'<a href="{escape(abs_url, quote=True)}">')
                    self.open_links += 1
            return

        if tag == "img":
            if self.image_count >= MAX_IMAGES_PER_PAGE:
                return
            src = (
                attr_map.get("src")
                or attr_map.get("data-src")
                or attr_map.get("data-lazy-src")
                or ""
            ).strip()
            if not src or src.startswith("data:") or src.lower().endswith(".svg"):
                return
            # Skip tiny Wikipedia UI icons / maintenance banners / sprites
            lower_src = src.lower()
            if any(
                skip in lower_src
                for skip in (
                    "icon",
                    "logo-wordmark",
                    "wikimedia-button",
                    "poweredby",
                    "sprite",
                    "1x1",
                    "question_book",
                    "commons-emblem",
                    "ambox",
                    "padlock",
                )
            ):
                return
            try:
                w_attr = int(attr_map.get("width", "0") or 0)
                if 0 < w_attr < 36:
                    return
            except ValueError:
                pass
            abs_img = urllib.parse.urljoin(self.base_url, src)
            if not (abs_img.startswith("http://") or abs_img.startswith("https://")):
                return
            alt = escape((attr_map.get("alt") or "Imagen").strip()[:60], quote=True)
            bridge_img = f"{BRIDGE_BASE}/img?url={urllib.parse.quote(abs_img, safe='')}&maxw=320"
            self.out.append(f'\n<img src="{escape(bridge_img, quote=True)}" alt="{alt}">\n')
            self.image_count += 1
            return

        if tag in self.KEEP_TAGS:
            if tag in ("hr", "br"):
                self.out.append(f"<{tag}>")
            else:
                self.out.append(f"<{tag}>")

    def handle_endtag(self, tag):
        tag = tag.lower()
        if tag == "title":
            self.in_title = False
            return
        if tag in self.SKIP_TAGS:
            if self.skip_depth > 0:
                self.skip_depth -= 1
            return
        if self.skip_depth > 0:
            return
        if tag == "a":
            if self.open_links > 0:
                self.out.append("</a>")
                self.open_links -= 1
            return
        if tag in self.KEEP_TAGS and tag not in ("hr", "br", "img"):
            self.out.append(f"</{tag}>")

    def handle_data(self, data):
        if self.skip_depth > 0:
            return
        if self.in_title:
            self.title += data
            return
        self.out.append(escape(data, quote=False))

    def handle_entityref(self, name):
        ch = unescape(f"&{name};")
        if self.in_title:
            self.title += ch
        elif self.skip_depth == 0:
            self.out.append(escape(ch, quote=False))

    def handle_charref(self, name):
        ch = unescape(f"&#{name};")
        if self.in_title:
            self.title += ch
        elif self.skip_depth == 0:
            self.out.append(escape(ch, quote=False))


def extract_json_object(text: str, marker: str):
    idx = text.find(marker)
    if idx == -1:
        return None
    brace = text.find("{", idx)
    if brace == -1:
        return None
    depth = 0
    in_str = False
    esc = False
    for i in range(brace, min(len(text), brace + 450_000)):
        ch = text[i]
        if in_str:
            if esc:
                esc = False
            elif ch == "\\":
                esc = True
            elif ch == '"':
                in_str = False
            continue
        if ch == '"':
            in_str = True
        elif ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                try:
                    return json.loads(text[brace : i + 1])
                except json.JSONDecodeError:
                    return None
    return None


def build_youtube_page(final_url: str, html_text: str) -> bytes:
    parsed = urllib.parse.urlparse(final_url)
    qs = urllib.parse.parse_qs(parsed.query)

    # Search or home listing via ytInitialData
    if parsed.path.startswith("/results") or parsed.path == "/" or parsed.path.startswith("/@"):
        init_data = extract_json_object(html_text, "ytInitialData")
        items = []
        if init_data:
            raw_json = json.dumps(init_data)
            for m in re.finditer(
                r'"videoRenderer":\s*\{.*?"videoId":\s*"([A-Za-z0-9_\-]{6,20})".*?"title":\s*\{"runs":\s*\[\{"text":\s*"([^"]{1,120})"',
                raw_json,
            ):
                vid, vtitle = m.group(1), m.group(2)
                if not any(v[0] == vid for v in items):
                    items.append((vid, vtitle))
                if len(items) >= 10:
                    break
        list_html = ""
        for vid, vtitle in items:
            vurl = f"https://www.youtube.com/watch?v={vid}"
            thumb = f"{BRIDGE_BASE}/img?url={urllib.parse.quote(f'https://i.ytimg.com/vi/{vid}/hqdefault.jpg', safe='')}&maxw=260"
            list_html += (
                f'<h3><a href="{vurl}">{escape(vtitle)}</a></h3>'
                f'<img src="{thumb}" alt="{escape(vtitle, quote=True)}">'
                f'<p>{vurl}</p><hr>'
            )
        if not list_html:
            list_html = (
                "<p>YouTube bloqueó la vista de portada sin sesión o requiere JavaScript.</p>"
                '<p>Prueba abrir un vídeo concreto por URL, o busca en Wikipedia con el buscador de Orbit.</p>'
            )
        page = (
            "<html><head><title>YouTube - Orbit Web Bridge</title></head><body>"
            "<h1>YouTube en Orbit</h1>"
            "<p>Reproducción de vídeo MP4/WebM no soportada aún en OrbytOS; mostrando metadatos y miniaturas.</p><hr>"
            f"{list_html}</body></html>"
        )
        return page.encode("utf-8")

    # Individual video watch page
    player = extract_json_object(html_text, "ytInitialPlayerResponse") or {}
    details = player.get("videoDetails") or {}

    title = details.get("title") or ""
    if not title:
        m = re.search(r'<meta\s+property="og:title"\s+content="([^"]+)"', html_text)
        title = unescape(m.group(1)) if m else "Vídeo de YouTube"

    author = details.get("author") or ""
    if not author:
        m = re.search(r'<link\s+itemprop="name"\s+content="([^"]+)"', html_text)
        author = unescape(m.group(1)) if m else "Canal desconocido"

    desc = details.get("shortDescription") or ""
    if not desc:
        m = re.search(r'<meta\s+property="og:description"\s+content="([^"]+)"', html_text)
        desc = unescape(m.group(1)) if m else ""

    views = details.get("viewCount") or "?"
    secs_raw = details.get("lengthSeconds") or "0"
    try:
        secs = int(secs_raw)
        dur = f"{secs // 60}:{secs % 60:02d}"
    except ValueError:
        dur = "?"

    vid_id = details.get("videoId") or (qs.get("v", [""])[0])
    if not vid_id and "youtu.be" in parsed.netloc:
        vid_id = parsed.path.strip("/")

    thumb_url = f"https://i.ytimg.com/vi/{vid_id}/hqdefault.jpg" if vid_id else ""
    if not thumb_url:
        m = re.search(r'<meta\s+property="og:image"\s+content="([^"]+)"', html_text)
        if m:
            thumb_url = unescape(m.group(1))

    img_tag = ""
    if thumb_url:
        bridge_thumb = f"{BRIDGE_BASE}/img?url={urllib.parse.quote(thumb_url, safe='')}&maxw=340"
        img_tag = f'<img src="{escape(bridge_thumb, quote=True)}" alt="{escape(title, quote=True)}">'

    page = (
        f"<html><head><title>{escape(title)} - YouTube</title></head><body>"
        f"<h1>{escape(title)}</h1>"
        f"<p><strong>Canal:</strong> {escape(author)} | <strong>Duración:</strong> {dur} | <strong>Vistas:</strong> {escape(str(views))}</p>"
        f"{img_tag}"
        "<blockquote>Reproducción de vídeo/audio en tiempo real no disponible todavía en OrbytOS (sin códec H.264/VP9). "
        "Mostrando ficha, miniatura y descripción en tiempo real desde YouTube.</blockquote>"
        f"<h2>Descripción</h2><p>{escape(desc[:2200])}</p>"
        f'<hr><p>URL original: <a href="{escape(final_url, quote=True)}">{escape(final_url)}</a></p>'
        "</body></html>"
    )
    return page.encode("utf-8")


def build_clean_html(final_url: str, html_text: str) -> bytes:
    parsed = urllib.parse.urlparse(final_url)
    host = parsed.netloc.lower()
    if any(yt in host for yt in ("youtube.com", "youtu.be")):
        return build_youtube_page(final_url, html_text)

    # For Wikipedia, try narrowing to #mw-content-text if huge
    if "wikipedia.org" in host:
        marker = html_text.find('id="mw-content-text"')
        if marker != -1:
            tag_start = html_text.rfind("<", 0, marker)
            if tag_start == -1:
                tag_start = marker
            t_match = re.search(r"<title[^>]*>(.*?)</title>", html_text, re.IGNORECASE | re.DOTALL)
            t_html = f"<title>{t_match.group(1)}</title>" if t_match else "<title>Wikipedia</title>"
            h1_match = re.search(r"<h1[^>]*>.*?</h1>", html_text, re.IGNORECASE | re.DOTALL)
            h1_html = h1_match.group(0) if h1_match else ""
            html_text = f"<html><head>{t_html}</head><body>{h1_html}{html_text[tag_start:tag_start+180_000]}</body></html>"

    cleaner = OrbitHtmlCleaner(final_url)
    cleaner.feed(html_text[:280_000])
    cleaner.close()

    title = cleaner.title.strip() or final_url
    body_html = "".join(cleaner.out)
    while len(body_html.encode("utf-8")) > MAX_HTML_BYTES:
        cut = body_html.rfind("</", 0, int(len(body_html) * 0.8))
        if cut <= 0:
            body_html = body_html[: len(body_html) // 2]
            break
        body_html = body_html[: cut] + "</p>"

    doc = (
        f"<html><head><title>{escape(title)}</title></head>"
        f"<body>{body_html}</body></html>"
    )
    return doc.encode("utf-8", errors="replace")


def handle_search(query: str) -> bytes:
    results = []
    for lang in ("es", "en"):
        try:
            api = (
                f"https://{lang}.wikipedia.org/w/api.php?"
                f"action=opensearch&search={urllib.parse.quote(query)}&limit=8&namespace=0&format=json"
            )
            _, ctype, _, data = fetch_raw(api, timeout=10, accept="application/json")
            arr = json.loads(decode_text(data, ctype))
            titles = arr[1] if len(arr) > 1 else []
            descs = arr[2] if len(arr) > 2 else []
            urls = arr[3] if len(arr) > 3 else []
            for t, d, u in zip(titles, descs, urls):
                results.append((lang.upper(), t, d, u))
            if results:
                break
        except Exception:
            continue

    items_html = ""
    for lang, title, desc, url in results:
        snippet = escape(desc or "Artículo de Wikipedia")
        items_html += (
            f'<h3>[{lang}] <a href="{escape(url, quote=True)}">{escape(title)}</a></h3>'
            f"<p>{snippet}</p>"
            f'<p><code>{escape(url)}</code></p><hr>'
        )

    if not items_html:
        items_html = (
            f"<p>No se encontraron resultados directos en Wikipedia para «{escape(query)}».</p>"
            "<p>También puedes escribir una dirección completa arriba, por ejemplo: "
            '<a href="http://example.com">http://example.com</a> o '
            '<a href="https://es.wikipedia.org/wiki/Sistema_operativo">https://es.wikipedia.org/wiki/Sistema_operativo</a>.</p>'
        )

    page = (
        f"<html><head><title>Buscar: {escape(query)}</title></head><body>"
        f"<h1>Resultados para «{escape(query)}»</h1>"
        "<p>Motor de búsqueda en vivo a través de OrbytOS Web Bridge (Wikipedia API).</p><hr>"
        f"{items_html}</body></html>"
    )
    return page.encode("utf-8")


def _strip_tags(s: str) -> str:
    return " ".join(unescape(re.sub(r"<[^>]+>", "", s)).split())


def web_results(query: str, limit: int = 12) -> list:
    """Real web results (title, url, snippet) from DuckDuckGo's HTML endpoint, with Wikipedia as fallback."""
    out = []
    ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36"
    try:
        req = urllib.request.Request(
            "https://www.bing.com/search?" + urllib.parse.urlencode({"q": query, "setlang": "es", "cc": "ES"}),
            headers={"User-Agent": ua, "Accept-Language": "es-ES,es;q=0.9,en;q=0.6"},
        )
        with urllib.request.urlopen(req, timeout=12) as r:
            page = r.read().decode("utf-8", "replace")
        for block in page.split('<li class="b_algo"')[1:]:
            m = re.search(r'<h2[^>]*>\s*<a[^>]*href="([^"]+)"[^>]*>(.*?)</a>', block, re.S)
            if not m:
                continue
            href = unescape(m.group(1))
            if "bing.com/ck/a" in href:
                um = re.search(r"[?&]u=a1([^&]+)", href)
                if um:
                    import base64
                    b = um.group(1)
                    try:
                        href = base64.urlsafe_b64decode(b + "=" * (-len(b) % 4)).decode("utf-8", "replace")
                    except Exception:
                        pass
            if not href.startswith("http"):
                continue
            sm = re.search(r'<p[^>]*>(.*?)</p>', block, re.S)
            snippet = _strip_tags(sm.group(1)) if sm else ""
            snippet = re.sub(r"^\s*\S*?Web\s*", "", snippet) if snippet.startswith("Web") else snippet
            out.append((_strip_tags(m.group(2)), href, snippet))
            if len(out) >= limit:
                break
    except Exception as exc:
        print(f"[bing] {exc}", file=sys.stderr)
    if out:
        return out
    try:
        req = urllib.request.Request(
            "https://html.duckduckgo.com/html/",
            data=urllib.parse.urlencode({"q": query, "kl": "es-es"}).encode(),
            headers={
                "User-Agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36",
                "Accept-Language": "es-ES,es;q=0.9,en;q=0.6",
                "Content-Type": "application/x-www-form-urlencoded",
            },
        )
        with urllib.request.urlopen(req, timeout=12) as r:
            html_text = r.read().decode("utf-8", "replace")
        for block in html_text.split('class="result__a"')[1:]:
            m = re.search(r'href="([^"]+)"[^>]*>(.*?)</a>', block, re.S)
            if not m:
                continue
            href = unescape(m.group(1))
            if "uddg=" in href:
                href = urllib.parse.unquote(href.split("uddg=", 1)[1].split("&", 1)[0])
            elif href.startswith("//"):
                href = "https:" + href
            if "duckduckgo.com/y.js" in href or not href.startswith("http"):
                continue
            sm = re.search(r'class="result__snippet"[^>]*>(.*?)</a>', block, re.S)
            out.append((_strip_tags(m.group(2)), href, _strip_tags(sm.group(1)) if sm else ""))
            if len(out) >= limit:
                break
    except Exception as exc:
        print(f"[ddg] {exc}", file=sys.stderr)
    if not out:
        for lang in ("es", "en"):
            try:
                api = (f"https://{lang}.wikipedia.org/w/api.php?action=query&list=search&srsearch="
                       f"{urllib.parse.quote(query)}&srlimit=8&format=json")
                _, ctype, _, data = fetch_raw(api, timeout=10, accept="application/json")
                for it in json.loads(decode_text(data, ctype)).get("query", {}).get("search", []):
                    t = it.get("title", "")
                    out.append((t, f"https://{lang}.wikipedia.org/wiki/{urllib.parse.quote(t.replace(' ', '_'))}",
                                _strip_tags(it.get("snippet", ""))))
                if out:
                    break
            except Exception:
                continue
    return out


def encode_orbi_image(img_bytes: bytes, maxw: int = 320, maxh: int = 210, max_bytes: int = 220_000) -> bytes:
    im = Image.open(BytesIO(img_bytes)).convert("RGBA")
    w, h = im.size
    if w <= 0 or h <= 0:
        raise ValueError("Empty image dimensions")

    scale = min(1.0, maxw / float(w), maxh / float(h))
    nw = max(1, int(round(w * scale)))
    nh = max(1, int(round(h * scale)))

    # Keep total raw RGBA payload bounded for crisp & fast bare-metal TCP transfer (~220 KB max)
    while nw * nh * 4 > max_bytes and nw > 32 and nh > 24:
        nw = max(16, int(nw * 0.85))
        nh = max(16, int(nh * 0.85))

    if (nw, nh) != (w, h):
        im = im.resize((nw, nh), Image.Resampling.LANCZOS)

    rgba = im.tobytes("raw", "RGBA")
    header = b"ORBI" + struct.pack("<HH", nw, nh)
    return header + rgba


# ----------------------------------------------------------------------------- RionAI
# OrbytOS -> (GET /rion) -> este puente -> POST https://www.rionai.xyz/api/v1/rion (API pública de RionAI)
# La clave (rion_...) se queda en el host: variable de entorno RIONAI_API_KEY o el archivo ~/.rionai_key
RION_API_URL = os.environ.get("RIONAI_API_URL", "https://www.rionai.xyz/api/v1/rion")
RION_MODEL = os.environ.get("RIONAI_MODEL", "rionbolt-a8")
RION_MAX_TURNS = 12  # pares usuario/rion que se guardan por sesión
RION_SYSTEM = (
    "Estás integrado en OrbytOS, un sistema operativo bare-metal x86_64 escrito desde cero en Rust "
    "(arranque UEFI, kernel propio, gestor de ventanas propio y apps como Explorer, Orbit, Terminal, "
    "Notas, Calculadora y Ajustes). Vives en un panel de chat pequeño arriba a la izquierda de la pantalla: "
    "responde breve (pocas frases), solo texto plano, sin Markdown, sin emojis y sin tablas. "
    "Idioma preferido del usuario: {lang}. El botón del chat se oculta desde la Terminal con "
    "'rion toolbar off' y se vuelve a mostrar con 'rion toolbar on'.\n"
    "PUEDES HACER ACCIONES EN ORBYTOS. Cuando el usuario te pida hacer algo en el ordenador, "
    "respóndele en una frase corta y añade al final una línea por acción, exactamente con este formato "
    "(sin comillas, sin Markdown, una por línea):\n"
    ">>ACCION abrir_app | <Notas|Craft|Dolphin|Orbit|Terminal|Explorer|Fotos|Audiox|LookIn|Phone Mirroring|Calendario|Reloj|Tareas|Calculadora|Ajustes>\n"
    ">>ACCION escribir_nota | <título corto> | <texto completo de la nota; escribe la secuencia \\n para cada salto de línea>\n"
    ">>ACCION crear_app | <nombre de la app> | <descripción detallada de qué debe hacer y cómo es su interfaz>\n"
    ">>ACCION descargar | <URL completa a descargar con Dolphin>\n"
    ">>ACCION abrir_url | <URL completa para abrir en el navegador Orbit>\n"
    ">>ACCION buscar | <texto a buscar en Google desde Orbit>\n"
    ">>ACCION fondo | <ruta de una imagen para el fondo de pantalla>\n"
    "Las apps de Craft las creas TÚ con crear_app (Craft no tiene IA propia). Escribir una nota ya abre Notas, "
    "no añadas abrir_app además. No inventes URLs de descarga: usa solo las que te dé el usuario. "
    "Si el usuario solo pregunta algo, responde sin acciones."
)
RION_LANG_NAMES = {"es": "español", "en": "inglés", "ca": "catalán"}
# Glifos que las fuentes bitmap de OrbytOS pueden dibujar además del ASCII.
RION_EXTRA_GLYPHS = set("áéíóúñüàèòçïÁÉÍÓÚÑÜÀÈÒÇÏ·¿¡°×÷—•←→−…")
RION_REPLACE = {
    "\u2018": "'", "\u2019": "'", "\u201c": '"', "\u201d": '"', "\u2013": "-",
    "\u00a0": " ", "\u00ab": '"', "\u00bb": '"',
}

_rion_sessions: dict = {}
_rion_lock = threading.Lock()


def rion_font_safe(text: str) -> str:
    out = []
    for ch in text:
        ch = RION_REPLACE.get(ch, ch)
        if ch == "\n" or 0x20 <= ord(ch) < 0x7F or ch in RION_EXTRA_GLYPHS:
            out.append(ch)
        else:
            out.append(unicodedata.normalize("NFKD", ch).encode("ascii", "ignore").decode("ascii"))
    text = "".join(out)
    text = re.sub(r"\*\*|__|`|^#+\s*", "", text, flags=re.MULTILINE)
    return text.strip()


def rion_api_key() -> str:
    key = (os.environ.get("RIONAI_API_KEY") or "").strip()
    if key:
        return key
    path = os.path.join(os.path.expanduser("~"), ".rionai_key")
    try:
        with open(path, encoding="utf-8") as fh:
            return fh.read().strip()
    except OSError:
        return ""


RION_KEY_RE = re.compile(r"^rion_[A-Za-z0-9_-]{32,64}$")
RION_AUTH_URL = os.environ.get("RIONAI_AUTH_URL", "https://www.rionai.xyz/api/auth")
RION_LINK_PAGE = os.environ.get("RIONAI_LINK_PAGE", "rionai.xyz/orbytos")


def rion_post_json(url: str, payload: dict, timeout: int = 20) -> tuple:
    """POST JSON and return (status, parsed body or {})."""
    req = urllib.request.Request(
        url,
        data=json.dumps(payload).encode("utf-8"),
        method="POST",
        headers={"Content-Type": "application/json", "User-Agent": "OrbytOS-RionBridge/1.0"},
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8", errors="replace") or "{}")
    except urllib.error.HTTPError as err:
        try:
            return err.code, json.loads(err.read().decode("utf-8", errors="replace") or "{}")
        except Exception:
            return err.code, {}


def kv_lines(**fields) -> bytes:
    """Plain `key=value` lines: trivial to parse from the no_std side."""
    out = []
    for k, v in fields.items():
        v = rion_font_safe(str(v)).replace("\n", " ")
        out.append(f"{k}={v}")
    return ("\n".join(out) + "\n").encode("utf-8")


def rion_link_start(device_name: str) -> bytes:
    status, data = rion_post_json(
        RION_AUTH_URL,
        {"action": "ghost-device-start", "app": "orbytos", "device_name": device_name[:40] or "OrbytOS"},
    )
    if status != 200 or not data.get("ok"):
        return kv_lines(error=data.get("error") or f"rionai.xyz respondió HTTP {status}")
    return kv_lines(
        code=data.get("user_code", ""),
        url=RION_LINK_PAGE,
        full=data.get("verification_url", ""),
        dc=data.get("device_code", ""),
        interval=data.get("interval", 3),
    )


def rion_link_poll(device_code: str) -> bytes:
    status, data = rion_post_json(RION_AUTH_URL, {"action": "ghost-device-poll", "device_code": device_code})
    estado = data.get("estado") or ("error" if status != 200 else "pendiente")
    if estado == "aprobado":
        key = data.get("api_key") or ""
        if not RION_KEY_RE.match(key):
            return kv_lines(status="error", msg="rionai.xyz no devolvió una clave de API (¿app orbytos sin desplegar?)")
        return kv_lines(status="aprobado", key=key)
    return kv_lines(status=estado, msg=data.get("error") or "")


RION_CRAFT_SYSTEM = (
    "Eres el asistente de desarrollo de Craft Studio en OrbytOS. Tu trabajo es generar "
    "código válido de OrbytScript (.orb) que funcione directamente en el intérprete de OrbytOS.\n"
    "Sintaxis de OrbytScript:\n"
    "- Estado reactivo global: state nombre = valor (enteros, strings, bool, listas [a, b]).\n"
    "- Funciones: fn mi_fn(a, b) { let x = a + b; return x }\n"
    "- UI declarativa: ui { vstack { ... } }\n"
    "- Contenedores: vstack { }, hstack(gap) { }, grid(cols, gap) { }, card(\"Título\") { }, scroll { }\n"
    "- Controles: title(\"..\"), text(\"..\"), muted(\"..\"), badge(\"..\", \"green\"|\"amber\"|\"red\"), "
    "stat(\"Etiqueta\", valor), color_box(\"#hex\", altura), divider, spacer(px), progress(0..100), "
    "input(estado, \"placeholder\"), textarea(estado, \"placeholder\", alto), tabs(estado, \"Tab1\", \"Tab2\"), "
    "toggle(estado, \"etiqueta\"), slider(estado, min, max), button(\"Texto\", \"primary\"|\"danger\") { ... }, "
    "list_item(\"Título\", \"Subtítulo\") { ... }, camera_view(alto), mic_meter, image(ruta, tam).\n"
    "- Flujo UI: if cond { ... } else { ... }, for item in lista { ... }.\n"
    "- Builtins: len(x), str(x), int(x), contains(s, sub), upper(s), lower(s), trim(s), log(msg), toast(msg).\n"
    "- Módulos y Kits:\n"
    "  * SaveKit: almacenamiento privado en /Users/orbyt/.appdata/<app>/ SIN permisos salvo archivos .orp.\n"
    "    SaveKit.save(nombre, txt), SaveKit.load(nombre), SaveKit.append(nombre, txt), SaveKit.set(k, v), "
    "SaveKit.get(k, def), SaveKit.list(), SaveKit.delete(nombre), SaveKit.exists(nombre), SaveKit.dir().\n"
    "  * EditKit: edición y creación directa de archivos reales SIN FileKit (pide permiso persistente 1 vez).\n"
    "    EditKit.write(ruta, txt), EditKit.append(ruta, txt), EditKit.replace(ruta, viejo, nuevo), "
    "EditKit.read(ruta), EditKit.mkdir(ruta), EditKit.delete(ruta), EditKit.exists(ruta), EditKit.list(dir), EditKit.allowed().\n"
    "  * AppInstallKit: instala apps .orp mostrando diálogo seguro '¿Quiere instalar esta app?' al usuario.\n"
    "    AppInstallKit.install(id_o_ruta_o_url), AppInstallKit.installed(id), AppInstallKit.last_status(), AppInstallKit.last_app().\n"
    "  * AudioxKit: reproduce archivos .mp3/.wav o abre el reproductor Audiox.\n"
    "    AudioxKit.play(ruta_o_url), AudioxKit.open(ruta), AudioxKit.open_player(), AudioxKit.pause(), "
    "AudioxKit.resume(), AudioxKit.toggle(), AudioxKit.stop(), AudioxKit.seek(ms), AudioxKit.set_volume(0..100), "
    "AudioxKit.volume(), AudioxKit.set_loop(bool), AudioxKit.tone(hz, ms), AudioxKit.playing(), AudioxKit.track().\n"
    "  * AppInfoKit: indica si la app está minimizada, abierta en pantalla o con foco actual del usuario.\n"
    "    AppInfoKit.minimized(), AppInfoKit.open(), AppInfoKit.visible(), AppInfoKit.focused(), AppInfoKit.maximized(), "
    "AppInfoKit.state(), AppInfoKit.minimized_count(), AppInfoKit.focus_count().\n"
    "  * AccountKit: \"Continuar con OrbytAccount\" (como Iniciar sesión con Apple). La app se crea una cuenta con la OrbytAccount del sistema sin contraseñas ni formularios.\n"
    "    AccountKit.signin(estado, \"motivo\") abre la hoja del sistema y pone estado=true si el usuario acepta (la 2ª vez entra solo). AccountKit.signed_in(), AccountKit.available() (hay cuenta en el sistema), AccountKit.id() (ID privado y estable solo para esta app: úsalo como clave en SaveKit), AccountKit.name(), AccountKit.first_name(), AccountKit.email() (vacío si el usuario lo oculta), AccountKit.initial(), AccountKit.since(), AccountKit.signout().\n"
    "  * Otros Kits: FileKit.pick(estado, \".txt\"), CameraKit.start(), CameraKit.capture(ruta), "
    "MicroKit.start(), MicroKit.record(ruta), JavaKit.eval(js), ClipboardKit.copy(txt), ClipboardKit.paste(), "
    "ControlKit.volume(), ControlKit.set_volume(v), ControlKit.set_theme(\"dark\"|\"light\"), "
    "RionKit.ask(pregunta), DolphinKit.probe(url), NetKit.get(url).\n"
    '- OrbytStyle (.orst, como CSS): cada app puede tener su propio diseño en style.orst; sin él se usa el estilo de OrbytOS.\n'
    '  Selectores: tipo de widget (app, title, text, muted, card, button, input, textarea, toggle, slider, progress, tabs, badge, stat, list_item, vstack, hstack, grid, divider, image, color_box), .clase, combinaciones (button.primary), descendientes (card button), estados :hover :active :focus :on :empty :first :last :odd :even :nth-child(2n), y bloques @dark { } @light { } @media (max-width: 420) { }. Variables: $acento: #ff2d55; y luego color: $acento.\n'
    '  En el .orb se añaden clases así: card("Hola") .hero { ... }, button("Ok", "primary") .grande { ... }, text(x).class(tipo), y estilo en línea: text("Hola").style("color: red"). El 2º argumento de button y badge también es una clase.\n'
    '  Propiedades: background (color | linear-gradient(135deg, #a, #b, ...) | radial-gradient(#a, #b) | url("assets/fondo.png")), background-size (cover|contain|stretch|tile), color, opacity, font (ej. font: bold 14 | 32 display | mono), font-size (12|14|32|56), font-weight, letter-spacing, text-align, text-transform, text-decoration, text-shadow, white-space: normal (texto multilínea), prefix/suffix (texto antes/después), padding, margin, width (px o %), max-width, min-height, height, align (left|center|right), radius, border (ej. border: 2 #fff), border-bottom, outline, shadow (dx dy blur color | sm | md | lg), glow (blur color), gap, columns (grid), weights: 1 2 1 (hstack), align-items: center, justify-content: center, display: none|inline, visibility.\n'
    '  Paleta heredable en app {}: accent-color, surface-color, line-color, muted-color, secondary-color, danger-color, success-color.\n'
    '  Por widget: card (title-color, title-size), toggle (on-color, track-color, knob-color, switch-width), slider (track-color, fill, thumb-color, thumb-size, show-value), progress (fill, height, show-value), tabs (active-background, active-color, tab-color, tab-radius, tab-style: underline), input (placeholder-color, caret-color, type: password), list_item (subtitle-color, chevron), stat (label-color, value-color, value-size). Colores: #hex, #rrggbbaa, rgb(), rgba(), hsl(), nombres, lighten(c, 20), darken(c, 20), alpha(c, 0.5), mix(a, b, 50).\n'
    '  StyleKit: StyleKit.set("acento", "#0f0") cambia una variable, StyleKit.use("oscuro.orst") cambia de hoja, StyleKit.add("button { radius: 0 }"), StyleKit.reset().\n'
    '  Haz que cada app tenga una identidad visual propia y coherente con lo que hace (no repitas siempre el mismo estilo).\n'
    'Responde en español muy breve (1-2 frases) y proporciona exactamente UN bloque ```orb ... ``` completo y listo para ejecutar, seguido de UN bloque ```orst ... ``` con su diseño (style.orst).'
)


def rion_craft_answer(sid: str, prompt: str, current_code: str, os_key: str = "") -> tuple:
    key = os_key if RION_KEY_RE.match(os_key or "") else rion_api_key()
    if not key:
        return 401, "NO_KEY"
    user_msg = prompt.strip()
    if current_code.strip():
        user_msg = (
            f"Petición del usuario: {prompt.strip()}\n\n"
            f"Código actual en main.orb (úsalos como contexto si pide modificarlo):\n"
            f"```orb\n{current_code.strip()[:4500]}\n```"
        )
    payload = {
        "model": RION_MODEL,
        "prompt": user_msg,
        "history": [],
        "system": RION_CRAFT_SYSTEM,
        "max_tokens": 1400,
        "stream": False,
    }
    req = urllib.request.Request(
        RION_API_URL,
        data=json.dumps(payload).encode("utf-8"),
        method="POST",
        headers={
            "Content-Type": "application/json",
            "Authorization": f"Bearer {key}",
            "User-Agent": "OrbytOS-RionBridge/1.0",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=55) as resp:
            data = json.loads(resp.read().decode("utf-8", errors="replace"))
    except urllib.error.HTTPError as err:
        return err.code, f"RionAI HTTP {err.code}"
    except Exception as exc:
        return 502, f"RionAI: no se pudo conectar ({exc})."

    if not data.get("ok"):
        msg = (data.get("error") or {}).get("message") or "respuesta no válida"
        return 502, f"RionAI: {msg}"
    reply = (data.get("reply") or "").strip()
    out = []
    for ch in reply:
        ch = RION_REPLACE.get(ch, ch)
        if ch in "\n\r\t" or 0x20 <= ord(ch) < 0x7F or ch in RION_EXTRA_GLYPHS:
            out.append(ch)
        else:
            out.append(unicodedata.normalize("NFKD", ch).encode("ascii", "ignore").decode("ascii"))
    return 200, "".join(out).strip()


def rion_answer(sid: str, question: str, lang: str, os_key: str = "") -> str:
    # La clave que manda OrbytOS (equipo vinculado) tiene prioridad sobre la del host.
    key = os_key if RION_KEY_RE.match(os_key or "") else rion_api_key()
    if not key:
        return (
            "Este ordenador todavía no está vinculado a RionAI. Vincúlalo desde la Terminal con "
            "'rion link' o en el asistente de configuración."
        )
    with _rion_lock:
        history = list(_rion_sessions.get(sid, []))
    payload = {
        "model": RION_MODEL,
        "prompt": question,
        "history": history,
        "system": RION_SYSTEM.format(lang=RION_LANG_NAMES.get(lang, "español")),
        "max_tokens": 1024,
        "stream": False,
    }
    req = urllib.request.Request(
        RION_API_URL,
        data=json.dumps(payload).encode("utf-8"),
        method="POST",
        headers={
            "Content-Type": "application/json",
            "Authorization": f"Bearer {key}",
            "User-Agent": "OrbytOS-RionBridge/1.0",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=55) as resp:
            data = json.loads(resp.read().decode("utf-8", errors="replace"))
    except urllib.error.HTTPError as err:
        try:
            data = json.loads(err.read().decode("utf-8", errors="replace"))
            msg = (data.get("error") or {}).get("message") or f"HTTP {err.code}"
        except Exception:
            msg = f"HTTP {err.code}"
        return f"RionAI: {msg}"
    except Exception as exc:
        return f"RionAI: no se pudo conectar con rionai.xyz ({exc})."

    if not data.get("ok"):
        return "RionAI: " + ((data.get("error") or {}).get("message") or "respuesta no válida.")
    text = (data.get("reply") or "").strip() or "..."
    with _rion_lock:
        hist = _rion_sessions.setdefault(sid, [])
        hist.append({"role": "user", "text": question})
        hist.append({"role": "rion", "text": text})
        del hist[: max(0, len(hist) - RION_MAX_TURNS * 2)]
    return text


class BridgeHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        msg = fmt % args
        # Las rutas de RionAI llevan preguntas y códigos de vinculación en la URL: no se registran.
        msg = re.sub(r"(/rion[^?\s]*)\?\S*", r"\1?…", msg)
        sys.stderr.write(f"[WebBridge] {self.address_string()} - {msg}\n")

    def send_payload(self, status: int, content_type: str, body: bytes):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)

    def send_error_html(self, status: int, title: str, msg: str):
        html = (
            f"<html><head><title>{escape(title)}</title></head><body>"
            f"<h1>{escape(title)}</h1><blockquote>{escape(msg)}</blockquote>"
            "</body></html>"
        ).encode("utf-8")
        self.send_payload(status, "text/html; charset=utf-8", html)

    def do_GET(self):
        parsed = urllib.parse.urlparse(self.path)
        qs = urllib.parse.parse_qs(parsed.query)

        if parsed.path == "/ping":
            self.send_payload(200, "text/plain; charset=utf-8", b"OrbytOS Web Bridge OK")
            return

        if parsed.path == "/rion/reset":
            sid = (qs.get("sid", [""])[0] or "").strip()
            with _rion_lock:
                _rion_sessions.pop(sid, None)
            self.send_payload(200, "text/plain; charset=utf-8", b"OK")
            return

        if parsed.path == "/rion/link/start":
            name = (qs.get("name", ["OrbytOS"])[0] or "OrbytOS").strip()
            try:
                body = rion_link_start(name)
            except Exception as exc:
                body = kv_lines(error=f"No se pudo contactar con rionai.xyz ({exc})")
            self.send_payload(200, "text/plain; charset=utf-8", body)
            return

        if parsed.path == "/rion/link/poll":
            dc = (qs.get("dc", [""])[0] or "").strip()
            try:
                body = rion_link_poll(dc)
            except Exception as exc:
                body = kv_lines(status="error", msg=f"No se pudo contactar con rionai.xyz ({exc})")
            self.send_payload(200, "text/plain; charset=utf-8", body)
            return

        if parsed.path == "/rion":
            sid = (qs.get("sid", ["0"])[0] or "0").strip()[:32]
            lang = (qs.get("lang", ["es"])[0] or "es").strip().lower()
            q = (qs.get("q", [""])[0] or "").strip()[:2000]
            if not q:
                self.send_payload(400, "text/plain; charset=utf-8", "Pregunta vacía".encode("utf-8"))
                return
            try:
                answer = rion_answer(sid, q, lang, (self.headers.get("X-Rion-Key") or "").strip())
            except Exception as exc:
                answer = f"RionAI: error inesperado en el puente ({exc})."
            self.send_payload(200, "text/plain; charset=utf-8", rion_font_safe(answer).encode("utf-8"))
            return

        if parsed.path == "/ddg":
            q = (qs.get("q", [""])[0] or "").strip()[:300]
            rows = web_results(q) if q else []
            body = "".join(
                "\t".join(x.replace("\t", " ").replace("\n", " ") for x in row) + "\n" for row in rows
            )
            self.send_payload(200, "text/plain; charset=utf-8", rion_font_safe(body).encode("utf-8"))
            return

        if parsed.path == "/search":
            q = (qs.get("q", [""])[0] or "").strip()
            if not q:
                self.send_error_html(400, "Búsqueda vacía", "Introduce una palabra o URL en Orbit.")
                return
            try:
                body = handle_search(q)
                self.send_payload(200, "text/html; charset=utf-8", body)
            except Exception as exc:
                self.send_error_html(502, "Error de búsqueda", str(exc))
            return

        if parsed.path == "/img":
            target = (qs.get("url", [""])[0] or "").strip()
            if not (target.startswith("http://") or target.startswith("https://")):
                self.send_payload(400, "text/plain", b"Bad URL")
                return
            try:
                maxw = int(qs.get("maxw", ["320"])[0])
                maxw = max(32, min(1600, maxw))
                maxh = int(qs.get("maxh", ["210"])[0])
                maxh = max(24, min(1600, maxh))
            except ValueError:
                maxw, maxh = 320, 210
            big = maxw > 480 or maxh > 210
            try:
                _, _, _, raw = fetch_raw(target, timeout=10, accept="image/*,*/*;q=0.5")
                orbi = encode_orbi_image(raw, maxw=maxw, maxh=maxh, max_bytes=(1_400_000 if big else 220_000))
                self.send_payload(200, "application/octet-stream", orbi)
            except Exception as exc:
                self.send_payload(502, "text/plain; charset=utf-8", f"IMG error: {exc}".encode("utf-8"))
            return

        if parsed.path == "/fetch":
            target = (qs.get("url", [""])[0] or "").strip()
            if not (target.startswith("http://") or target.startswith("https://")):
                self.send_error_html(400, "URL inválida", f"Solo se admiten URLs http:// o https://: {target}")
                return
            try:
                status, ctype, final_url, raw = fetch_raw(target, timeout=12)
                if ctype.lower().startswith("image/"):
                    bridge_img = f"{BRIDGE_BASE}/img?url={urllib.parse.quote(final_url, safe='')}&maxw=420"
                    html = (
                        f"<html><head><title>Imagen</title></head><body>"
                        f"<h1>Imagen web</h1><img src=\"{escape(bridge_img, quote=True)}\" alt=\"Imagen\">"
                        f"<p>{escape(final_url)}</p></body></html>"
                    ).encode("utf-8")
                    self.send_payload(200, "text/html; charset=utf-8", html)
                    return

                text = decode_text(raw, ctype)
                if is_bot_blocked(status, text):
                    self.send_error_html(
                        200,
                        "Verificación requerida por el sitio",
                        f"El sitio ({final_url}) solicita verificación humana o CAPTCHA (HTTP {status}).",
                    )
                    return

                if "html" in ctype.lower() or "<html" in text[:500].lower():
                    out_html = build_clean_html(final_url, text)
                    self.send_payload(200, "text/html; charset=utf-8", out_html)
                else:
                    out_html = (
                        f"<html><head><title>{escape(final_url)}</title></head><body>"
                        f"<h1>Documento</h1><pre>{escape(text[:25000])}</pre></body></html>"
                    ).encode("utf-8")
                    self.send_payload(200, "text/html; charset=utf-8", out_html)
            except urllib.error.HTTPError as err:
                self.send_error_html(
                    200,
                    f"HTTP {err.code}",
                    f"El servidor devolvió error {err.code} ({err.reason}) para {target}.",
                )
            except Exception as exc:
                self.send_error_html(502, "Error de conexión", f"No se pudo cargar {target}: {exc}")
            return

        self.send_error_html(404, "Endpoint no encontrado", f"Ruta desconocida: {parsed.path}")

    def do_POST(self):
        parsed = urllib.parse.urlparse(self.path)
        if parsed.path != "/rion/craft":
            self.send_payload(404, "text/plain; charset=utf-8", b"Not Found")
            return
        try:
            length = min(int(self.headers.get("Content-Length", "0") or 0), 128 * 1024)
        except ValueError:
            length = 0
        raw = self.rfile.read(length) if length > 0 else b""
        body_txt = raw.decode("utf-8", errors="replace")
        sid = "craft-0"
        prompt = body_txt
        code = ""
        try:
            obj = json.loads(body_txt)
            if isinstance(obj, dict):
                sid = str(obj.get("sid", "craft-0"))
                prompt = str(obj.get("prompt", ""))
                code = str(obj.get("code", ""))
        except Exception:
            pass
        os_key = self.headers.get("X-Rion-Key") or ""
        status, reply = rion_craft_answer(sid, prompt, code, os_key)
        self.send_payload(status, "text/plain; charset=utf-8", reply.encode("utf-8"))


def main():
    server = ThreadingHTTPServer((HOST, PORT), BridgeHandler)
    server.daemon_threads = True
    print(f"[WebBridge] Listening on http://{HOST}:{PORT} (VirtualBox NAT 10.0.2.2:{PORT})", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()


if __name__ == "__main__":
    main()
