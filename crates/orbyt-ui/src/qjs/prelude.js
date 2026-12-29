// Orbit DOM for QuickJS — the browser environment (window, document, elements,
// events, timers, fetch/XHR, storage…) built on OrbitEngine through the single
// native bridge `__host(op, ...args)` (see src/qjs/mod.rs).
(function () {
'use strict';
const G = globalThis;
const H = G.__host;
delete G.__host;

// ───────────────────────── utilities ─────────────────────────
const camelToKebab = (p) => p.startsWith('--') ? p : p.replace(/[A-Z]/g, (m) => '-' + m.toLowerCase()).replace(/^(webkit|moz|ms)-/, '-$1-');
const kebabToCamel = (p) => p.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
const str = (v) => (v === undefined || v === null) ? '' : String(v);
const defineGetters = (proto, map) => {
  for (const k of Object.keys(map)) {
    const d = map[k];
    Object.defineProperty(proto, k, typeof d === 'function' ? { get: d, configurable: true } : Object.assign({ configurable: true }, d));
  }
};

function inspect(v, depth) {
  depth = depth || 0;
  if (typeof v === 'string') return depth ? JSON.stringify(v) : v;
  if (v === undefined) return 'undefined';
  if (v === null) return 'null';
  if (typeof v === 'function') return 'ƒ ' + (v.name || 'anónima') + '()';
  if (typeof v === 'symbol' || typeof v === 'bigint') return String(v) + (typeof v === 'bigint' ? 'n' : '');
  if (typeof v !== 'object') return String(v);
  if (v instanceof Error) return (v.name || 'Error') + ': ' + v.message;
  if (v instanceof Node) return v.nodeType === 1 ? '<' + v.tagName.toLowerCase() + (v.id ? '#' + v.id : '') + '>' : '#text';
  if (depth > 2) return Array.isArray(v) ? '[…]' : '{…}';
  try {
    if (Array.isArray(v)) return '[' + v.slice(0, 50).map((x) => inspect(x, depth + 1)).join(', ') + (v.length > 50 ? ', …' : '') + ']';
    if (v instanceof Map) return 'Map(' + v.size + ')';
    if (v instanceof Set) return 'Set(' + v.size + ')';
    if (v instanceof Promise) return 'Promise';
    const keys = Object.keys(v).slice(0, 30);
    return '{' + keys.map((k) => k + ': ' + inspect(v[k], depth + 1)).join(', ') + '}';
  } catch (e) {
    return '[object]';
  }
}

const logArgs = (args) => Array.prototype.map.call(args, (a) => inspect(a)).join(' ');
const counters = new Map();
const timersLabel = new Map();
G.console = {
  log() { H('log', 'log', logArgs(arguments)); },
  info() { H('log', 'log', logArgs(arguments)); },
  debug() { H('log', 'log', logArgs(arguments)); },
  trace() { H('log', 'log', logArgs(arguments)); },
  warn() { H('log', 'warn', logArgs(arguments)); },
  error() { H('log', 'error', logArgs(arguments)); },
  assert(c) { if (!c) H('log', 'error', 'Assertion failed: ' + logArgs(Array.prototype.slice.call(arguments, 1))); },
  table(t) { H('log', 'log', inspect(t)); },
  dir(o) { H('log', 'log', inspect(o)); },
  group() { if (arguments.length) H('log', 'log', logArgs(arguments)); },
  groupCollapsed() { if (arguments.length) H('log', 'log', logArgs(arguments)); },
  groupEnd() {},
  count(l) { l = l || 'default'; const n = (counters.get(l) || 0) + 1; counters.set(l, n); H('log', 'log', l + ': ' + n); },
  countReset(l) { counters.delete(l || 'default'); },
  time(l) { timersLabel.set(l || 'default', performance.now()); },
  timeEnd(l) { l = l || 'default'; const t = timersLabel.get(l); if (t !== undefined) { H('log', 'log', l + ': ' + (performance.now() - t).toFixed(1) + ' ms'); timersLabel.delete(l); } },
  timeLog(l) { l = l || 'default'; const t = timersLabel.get(l); if (t !== undefined) H('log', 'log', l + ': ' + (performance.now() - t).toFixed(1) + ' ms'); },
};

// ───────────────────────── timers ─────────────────────────
const timers = new Map();
let timerSeq = 1;
const syncTimers = () => H('timers', String(timers.size));
const perfOrigin = Number(H('uptime'));
G.performance = {
  now: () => Number(H('uptime')) - perfOrigin,
  timeOrigin: Number(H('now')),
  mark() {}, measure() {}, getEntriesByType: () => [], getEntriesByName: () => [], getEntries: () => [],
  clearMarks() {}, clearMeasures() {},
};
function addTimer(fn, ms, args, repeat, raf) {
  const id = timerSeq++;
  ms = Number(ms) || 0;
  if (ms < 0) ms = 0;
  timers.set(id, { fn, ms, args, repeat, raf, due: performance.now() + (raf ? 16 : ms) });
  syncTimers();
  return id;
}
function clearTimer(id) {
  if (timers.delete(Number(id))) syncTimers();
}
G.setTimeout = (fn, ms, ...args) => addTimer(fn, ms, args, false, false);
G.setInterval = (fn, ms, ...args) => addTimer(fn, Math.max(Number(ms) || 0, 4), args, true, false);
G.clearTimeout = clearTimer;
G.clearInterval = clearTimer;
G.requestAnimationFrame = (fn) => addTimer(fn, 16, [], false, true);
G.cancelAnimationFrame = clearTimer;
G.requestIdleCallback = (fn) => addTimer(() => fn({ didTimeout: false, timeRemaining: () => 10 }), 1, [], false, false);
G.cancelIdleCallback = clearTimer;
G.queueMicrotask = (fn) => { Promise.resolve().then(fn); };
G.setImmediate = (fn, ...args) => addTimer(fn, 0, args, false, false);

// ───────────────────────── events ─────────────────────────
class Event {
  constructor(type, init) {
    init = init || {};
    this.type = String(type);
    this.bubbles = !!init.bubbles;
    this.cancelable = init.cancelable !== false;
    this.composed = !!init.composed;
    this.defaultPrevented = false;
    this.target = null;
    this.currentTarget = null;
    this.eventPhase = 0;
    this.isTrusted = false;
    this.timeStamp = performance.now();
    this._stop = false;
    this._stopNow = false;
  }
  preventDefault() { if (this.cancelable) this.defaultPrevented = true; }
  stopPropagation() { this._stop = true; }
  stopImmediatePropagation() { this._stop = true; this._stopNow = true; }
  composedPath() { return this._path || []; }
  get returnValue() { return !this.defaultPrevented; }
  set returnValue(v) { if (v === false) this.preventDefault(); }
  get srcElement() { return this.target; }
  initEvent(type, bubbles, cancelable) { this.type = type; this.bubbles = !!bubbles; this.cancelable = !!cancelable; }
}
class CustomEvent extends Event { constructor(t, i) { super(t, i); this.detail = i && i.detail !== undefined ? i.detail : null; } }
class UIEvent extends Event { constructor(t, i) { super(t, i); this.view = G; this.detail = (i && i.detail) || 0; } }
class MouseEvent extends UIEvent {
  constructor(t, i) {
    super(t, i); i = i || {};
    for (const k of ['clientX', 'clientY', 'screenX', 'screenY', 'pageX', 'pageY', 'offsetX', 'offsetY', 'button', 'buttons', 'movementX', 'movementY']) this[k] = i[k] || 0;
    for (const k of ['ctrlKey', 'shiftKey', 'altKey', 'metaKey']) this[k] = !!i[k];
    this.relatedTarget = i.relatedTarget || null;
  }
  getModifierState(k) { return k === 'Control' ? this.ctrlKey : k === 'Shift' ? this.shiftKey : k === 'Alt' ? this.altKey : false; }
}
class PointerEvent extends MouseEvent { constructor(t, i) { super(t, i); this.pointerId = 1; this.pointerType = 'mouse'; this.isPrimary = true; } }
class KeyboardEvent extends UIEvent {
  constructor(t, i) {
    super(t, i); i = i || {};
    this.key = i.key || ''; this.code = i.code || ''; this.keyCode = i.keyCode || 0; this.which = i.which || this.keyCode;
    this.charCode = i.charCode || 0; this.repeat = !!i.repeat; this.location = 0; this.isComposing = false;
    for (const k of ['ctrlKey', 'shiftKey', 'altKey', 'metaKey']) this[k] = !!i[k];
  }
  getModifierState(k) { return k === 'Control' ? this.ctrlKey : k === 'Shift' ? this.shiftKey : k === 'Alt' ? this.altKey : false; }
}
class FocusEvent extends UIEvent { constructor(t, i) { super(t, i); this.relatedTarget = (i && i.relatedTarget) || null; } }
class InputEvent extends UIEvent { constructor(t, i) { super(t, i); this.data = (i && i.data) || null; this.inputType = (i && i.inputType) || 'insertText'; } }
class SubmitEvent extends Event { constructor(t, i) { super(t, i); this.submitter = (i && i.submitter) || null; } }
class ErrorEvent extends Event { constructor(t, i) { super(t, i); i = i || {}; this.message = i.message || ''; this.error = i.error || null; } }
class ProgressEvent extends Event { constructor(t, i) { super(t, i); i = i || {}; this.loaded = i.loaded || 0; this.total = i.total || 0; this.lengthComputable = !!i.lengthComputable; } }
class MessageEvent extends Event { constructor(t, i) { super(t, i); i = i || {}; this.data = i.data; this.origin = i.origin || ''; this.source = i.source || null; } }
class PopStateEvent extends Event { constructor(t, i) { super(t, i); this.state = i ? i.state : null; } }
class HashChangeEvent extends Event { constructor(t, i) { super(t, i); i = i || {}; this.oldURL = i.oldURL || ''; this.newURL = i.newURL || ''; } }
Object.assign(G, { Event, CustomEvent, UIEvent, MouseEvent, PointerEvent, KeyboardEvent, FocusEvent, InputEvent, SubmitEvent, ErrorEvent, ProgressEvent, MessageEvent, PopStateEvent, HashChangeEvent, WheelEvent: MouseEvent, TouchEvent: UIEvent, AnimationEvent: Event, TransitionEvent: Event });

class EventTarget {
  addEventListener(type, fn, opts) {
    if (!fn) return;
    const capture = typeof opts === 'boolean' ? opts : !!(opts && opts.capture);
    const once = !!(opts && typeof opts === 'object' && opts.once);
    if (!this.__ls) Object.defineProperty(this, '__ls', { value: new Map(), enumerable: false });
    let list = this.__ls.get(type);
    if (!list) this.__ls.set(type, list = []);
    if (list.some((l) => l.fn === fn && l.capture === capture)) return;
    const entry = { fn, capture, once };
    list.push(entry);
    if (opts && typeof opts === 'object' && opts.signal) opts.signal.addEventListener('abort', () => this.removeEventListener(type, fn, opts));
  }
  removeEventListener(type, fn, opts) {
    const list = this.__ls && this.__ls.get(type);
    if (!list) return;
    const capture = typeof opts === 'boolean' ? opts : !!(opts && opts.capture);
    const i = list.findIndex((l) => l.fn === fn && l.capture === capture);
    if (i >= 0) list.splice(i, 1);
  }
  dispatchEvent(ev) {
    if (!(ev instanceof Event)) throw new TypeError('dispatchEvent: no es un Event');
    const path = this instanceof Node ? ancestorsOf(this) : [this];
    if (this instanceof Node && path[path.length - 1] !== G) { path.push(document, G); }
    return !runEvent(ev, path);
  }
}
G.EventTarget = EventTarget;

function invoke(target, ev, phaseCapture) {
  const list = target.__ls && target.__ls.get(ev.type);
  ev.currentTarget = target;
  if (list && list.length) {
    for (const l of list.slice()) {
      if (phaseCapture !== undefined && l.capture !== phaseCapture && target !== ev.target) continue;
      if (l.once) target.removeEventListener(ev.type, l.fn, l.capture);
      try {
        const r = typeof l.fn === 'function' ? l.fn.call(target, ev) : l.fn.handleEvent(ev);
        if (r === false) ev.preventDefault();
      } catch (e) { reportError(e); }
      if (ev._stopNow) return;
    }
  }
  if (phaseCapture !== true) {
    const h = target['on' + ev.type];
    if (typeof h === 'function') {
      try { if (h.call(target, ev) === false) ev.preventDefault(); } catch (e) { reportError(e); }
    }
  }
}

// path: target first, then ancestors (… document, window). Returns defaultPrevented.
function runEvent(ev, path) {
  ev.target = path[0];
  ev._path = path;
  for (let i = path.length - 1; i > 0 && !ev._stop; i--) { ev.eventPhase = 1; invoke(path[i], ev, true); }
  if (!ev._stop) { ev.eventPhase = 2; invoke(path[0], ev, undefined); }
  if (ev.bubbles) for (let i = 1; i < path.length && !ev._stop; i++) { ev.eventPhase = 3; invoke(path[i], ev, false); }
  ev.eventPhase = 0;
  ev.currentTarget = null;
  return ev.defaultPrevented;
}

function reportError(e) {
  H('log', 'error', (e && e.stack) ? (e.name || 'Error') + ': ' + e.message + '\n' + e.stack : 'Uncaught ' + inspect(e));
  try {
    const ev = new ErrorEvent('error', { message: e && e.message, error: e });
    invoke(G, ev, undefined);
  } catch (_) {}
}
G.reportError = reportError;

// ───────────────────────── nodes ─────────────────────────
const cache = new Map();
const tagClass = {};

function wrap(id) {
  if (id === null || id === undefined) return null;
  let n = cache.get(id);
  if (n) return n;
  const t = Number(H('nodeType', id));
  if (t === 3) n = new Text(id);
  else if (t === 8) n = new Comment(id);
  else {
    const tag = str(H('tag', id)).toLowerCase();
    if (tag === '#fragment') n = new DocumentFragment(id);
    else n = new (tagClass[tag] || HTMLElement)(id);
  }
  cache.set(id, n);
  return n;
}
const ids = (list) => list.map(wrap);
const idOf = (n) => (n && n.__id !== undefined) ? n.__id : null;

function ancestorsOf(n) {
  const out = [];
  let cur = n;
  while (cur) { out.push(cur); cur = cur.parentNode; }
  return out;
}

class NodeList extends Array {
  item(i) { return this[i] || null; }
  static get [Symbol.species]() { return Array; }
}
const nodeList = (arr) => { const l = new NodeList(); for (const x of arr) l.push(x); return l; };

function toNode(x) {
  if (x instanceof Node) return x;
  return document.createTextNode(str(x));
}

class Node extends EventTarget {
  constructor(id) { super(); Object.defineProperty(this, '__id', { value: id, enumerable: false }); }
  get nodeType() { return 1; }
  get ownerDocument() { return document; }
  get parentNode() { const p = H('parent', this.__id); return p === null ? (this.__id === document.documentElement.__id ? document : null) : wrap(p); }
  get parentElement() { const p = H('parent', this.__id); return wrap(p); }
  get childNodes() { return nodeList(ids(H('children', this.__id, '1'))); }
  get firstChild() { const c = H('children', this.__id, '1'); return wrap(c[0]); }
  get lastChild() { const c = H('children', this.__id, '1'); return wrap(c[c.length - 1]); }
  get nextSibling() { return wrap(H('sibling', this.__id, '1', '0')); }
  get previousSibling() { return wrap(H('sibling', this.__id, '0', '0')); }
  get isConnected() { let n = this; while (n.parentNode && n.parentNode !== document) n = n.parentNode; return n.parentNode === document; }
  get textContent() { return str(H('text', this.__id)); }
  set textContent(v) { H('setText', this.__id, str(v)); }
  get nodeValue() { return this.nodeType === 1 ? null : this.textContent; }
  set nodeValue(v) { if (this.nodeType !== 1) this.textContent = v; }
  hasChildNodes() { return H('children', this.__id, '1').length > 0; }
  getRootNode() { return this.isConnected ? document : this; }
  contains(o) { while (o) { if (o === this) return true; o = o.parentNode; } return false; }
  isSameNode(o) { return o === this; }
  isEqualNode(o) { return !!o && o.outerHTML === this.outerHTML; }
  compareDocumentPosition(o) { return this.contains(o) ? 20 : o && o.contains(this) ? 10 : 4; }
  appendChild(c) { H('insert', this.__id, idOf(c), null); return c; }
  insertBefore(c, ref) { H('insert', this.__id, idOf(c), ref ? idOf(ref) : null); return c; }
  removeChild(c) { H('detach', idOf(c)); return c; }
  replaceChild(n, o) { H('insert', this.__id, idOf(n), idOf(o)); H('detach', idOf(o)); return o; }
  cloneNode(deep) { return wrap(H('clone', this.__id, deep ? '1' : '0')); }
  normalize() {}
}
class CharacterData extends Node {
  get data() { return this.textContent; }
  set data(v) { this.textContent = v; }
  get length() { return this.textContent.length; }
  get nextElementSibling() { return wrap(H('sibling', this.__id, '1', '1')); }
  get previousElementSibling() { return wrap(H('sibling', this.__id, '0', '1')); }
  remove() { H('detach', this.__id); }
  appendData(s) { this.textContent += s; }
}
class Text extends CharacterData { get nodeType() { return 3; } get nodeName() { return '#text'; } get wholeText() { return this.textContent; } }
class Comment extends CharacterData { get nodeType() { return 8; } get nodeName() { return '#comment'; } }

// ───────────────────────── elements ─────────────────────────
class DOMTokenList {
  constructor(el) { this._el = el; }
  _list() { return str(this._el.getAttribute('class')).split(/\s+/).filter(Boolean); }
  get length() { return this._list().length; }
  get value() { return str(this._el.getAttribute('class')); }
  set value(v) { this._el.setAttribute('class', v); }
  item(i) { return this._list()[i] || null; }
  contains(c) { return H('hasClass', this._el.__id, c); }
  add(...cs) { for (const c of cs) H('addClass', this._el.__id, c); }
  remove(...cs) { for (const c of cs) H('removeClass', this._el.__id, c); }
  toggle(c, force) {
    const has = this.contains(c);
    const want = force === undefined ? !has : !!force;
    if (want && !has) this.add(c); else if (!want && has) this.remove(c);
    return want;
  }
  replace(a, b) { if (!this.contains(a)) return false; this.remove(a); this.add(b); return true; }
  supports() { return true; }
  forEach(fn, t) { this._list().forEach(fn, t); }
  entries() { return this._list().entries(); }
  keys() { return this._list().keys(); }
  values() { return this._list().values(); }
  [Symbol.iterator]() { return this._list()[Symbol.iterator](); }
  toString() { return this.value; }
}

function styleProxy(el) {
  const target = {
    getPropertyValue: (p) => str(H('style', el.__id, camelToKebab(p))),
    setProperty: (p, v) => { H('setStyle', el.__id, camelToKebab(p), str(v)); },
    removeProperty: (p) => { const old = str(H('style', el.__id, camelToKebab(p))); H('setStyle', el.__id, camelToKebab(p), ''); return old; },
    getPropertyPriority: () => '',
    item: () => '',
  };
  return new Proxy(target, {
    get(t, p) {
      if (typeof p === 'symbol') return undefined;
      if (p in t) return t[p];
      if (p === 'cssText') return str(el.getAttribute('style'));
      if (p === 'length') return str(el.getAttribute('style')).split(';').filter((s) => s.trim()).length;
      if (p === 'cssFloat') p = 'float';
      return str(H('style', el.__id, camelToKebab(p)));
    },
    set(t, p, v) {
      if (typeof p === 'symbol') return true;
      if (p === 'cssText') { el.setAttribute('style', str(v)); return true; }
      if (p === 'cssFloat') p = 'float';
      H('setStyle', el.__id, camelToKebab(p), v === null ? '' : str(v));
      return true;
    },
    has(t, p) { return typeof p === 'string'; },
  });
}

function datasetProxy(el) {
  return new Proxy({}, {
    get(t, p) { if (typeof p !== 'string') return undefined; const v = el.getAttribute('data-' + camelToKebab(p)); return v === null ? undefined : v; },
    set(t, p, v) { el.setAttribute('data-' + camelToKebab(p), str(v)); return true; },
    deleteProperty(t, p) { el.removeAttribute('data-' + camelToKebab(p)); return true; },
    has(t, p) { return el.hasAttribute('data-' + camelToKebab(p)); },
    ownKeys() { return el.getAttributeNames().filter((n) => n.startsWith('data-')).map((n) => kebabToCamel(n.slice(5))); },
    getOwnPropertyDescriptor(t, p) { const v = this.get(t, p); return v === undefined ? undefined : { value: v, enumerable: true, configurable: true, writable: true }; },
  });
}

function insertNodes(parent, nodes, beforeId) {
  for (const x of nodes) H('insert', parent.__id, idOf(toNode(x)), beforeId);
}

class Element extends Node {
  get nodeType() { return 1; }
  get tagName() { return str(H('tag', this.__id)).toUpperCase(); }
  get nodeName() { return this.tagName; }
  get localName() { return this.tagName.toLowerCase(); }
  get namespaceURI() { return 'http://www.w3.org/1999/xhtml'; }
  get id() { return str(this.getAttribute('id')); }
  set id(v) { this.setAttribute('id', v); }
  get className() { return str(this.getAttribute('class')); }
  set className(v) { this.setAttribute('class', v); }
  get classList() { return this.__cl || (Object.defineProperty(this, '__cl', { value: new DOMTokenList(this) }), this.__cl); }
  get style() { return this.__st || (Object.defineProperty(this, '__st', { value: styleProxy(this) }), this.__st); }
  set style(v) { this.setAttribute('style', str(v)); }
  get dataset() { return this.__ds || (Object.defineProperty(this, '__ds', { value: datasetProxy(this) }), this.__ds); }
  getAttribute(n) { const v = H('attr', this.__id, String(n).toLowerCase()); return v === undefined ? null : v; }
  getAttributeNS(_, n) { return this.getAttribute(n); }
  setAttribute(n, v) { H('setAttr', this.__id, String(n).toLowerCase(), str(v)); }
  setAttributeNS(_, n, v) { this.setAttribute(n, v); }
  removeAttribute(n) { H('removeAttr', this.__id, String(n).toLowerCase()); }
  removeAttributeNS(_, n) { this.removeAttribute(n); }
  hasAttribute(n) { return this.getAttribute(n) !== null; }
  hasAttributes() { return this.getAttributeNames().length > 0; }
  toggleAttribute(n, force) { const has = this.hasAttribute(n); const want = force === undefined ? !has : !!force; if (want && !has) this.setAttribute(n, ''); else if (!want && has) this.removeAttribute(n); return want; }
  getAttributeNames() { return H('attrNames', this.__id); }
  get attributes() {
    const list = this.getAttributeNames().map((name) => ({ name, value: this.getAttribute(name), nodeName: name, nodeValue: this.getAttribute(name), localName: name }));
    list.getNamedItem = (n) => list.find((a) => a.name === n) || null;
    list.item = (i) => list[i] || null;
    return list;
  }
  get children() {
    const l = nodeList(ids(H('children', this.__id, '0')));
    l.namedItem = (n) => l.find((e) => e.id === n || e.getAttribute('name') === n) || null;
    return l;
  }
  get childElementCount() { return H('children', this.__id, '0').length; }
  get firstElementChild() { return wrap(H('children', this.__id, '0')[0]); }
  get lastElementChild() { const c = H('children', this.__id, '0'); return wrap(c[c.length - 1]); }
  get nextElementSibling() { return wrap(H('sibling', this.__id, '1', '1')); }
  get previousElementSibling() { return wrap(H('sibling', this.__id, '0', '1')); }
  get innerHTML() { return str(H('innerHTML', this.__id)); }
  set innerHTML(v) { H('setInnerHTML', this.__id, str(v)); }
  get outerHTML() { return str(H('outerHTML', this.__id)); }
  set outerHTML(v) { H('insertAdjacent', this.__id, 'beforebegin', str(v)); this.remove(); }
  get innerText() { return this.textContent; }
  set innerText(v) { this.textContent = v; }
  get outerText() { return this.textContent; }
  append(...ns) { insertNodes(this, ns, null); }
  prepend(...ns) { const f = this.firstChild; insertNodes(this, ns, f ? f.__id : null); }
  before(...ns) { const p = this.parentNode; if (p) insertNodes(p, ns, this.__id); }
  after(...ns) { const p = this.parentNode; if (p) { const nx = this.nextSibling; insertNodes(p, ns, nx ? nx.__id : null); } }
  replaceWith(...ns) { const p = this.parentNode; if (p) { insertNodes(p, ns, this.__id); this.remove(); } }
  replaceChildren(...ns) { this.innerHTML = ''; this.append(...ns); }
  remove() { H('detach', this.__id); }
  insertAdjacentHTML(pos, html) { H('insertAdjacent', this.__id, String(pos).toLowerCase(), str(html)); }
  insertAdjacentText(pos, t) { this.insertAdjacentElement(pos, document.createTextNode(t)); }
  insertAdjacentElement(pos, el) {
    switch (String(pos).toLowerCase()) {
      case 'beforebegin': this.before(el); break;
      case 'afterbegin': this.prepend(el); break;
      case 'beforeend': this.append(el); break;
      case 'afterend': this.after(el); break;
    }
    return el;
  }
  querySelector(s) { return wrap(H('queryIn', this.__id, String(s), '1')[0]); }
  querySelectorAll(s) { return nodeList(ids(H('queryIn', this.__id, String(s), '0'))); }
  getElementsByTagName(t) { return this.querySelectorAll(t === '*' ? '*' : t); }
  getElementsByClassName(c) { return this.querySelectorAll(String(c).trim().split(/\s+/).map((x) => '.' + x).join('')); }
  matches(s) { return H('matches', this.__id, String(s)); }
  webkitMatchesSelector(s) { return this.matches(s); }
  closest(s) { let e = this; while (e && e.nodeType === 1) { if (e.matches(s)) return e; e = e.parentElement; } return null; }
  getBoundingClientRect() {
    const r = H('rect', this.__id) || [0, 0, 0, 0];
    const sy = scrollY();
    const top = r[1] - sy;
    return { x: r[0], y: top, left: r[0], top, width: r[2], height: r[3], right: r[0] + r[2], bottom: top + r[3], toJSON() { return this; } };
  }
  getClientRects() { const r = this.getBoundingClientRect(); return r.width || r.height ? [r] : []; }
  get offsetWidth() { return Math.round(this.getBoundingClientRect().width); }
  get offsetHeight() { return Math.round(this.getBoundingClientRect().height); }
  get offsetTop() { return Math.round((H('rect', this.__id) || [0, 0])[1]); }
  get offsetLeft() { return Math.round((H('rect', this.__id) || [0])[0]); }
  get offsetParent() { return this.parentElement; }
  get clientWidth() { return this.offsetWidth; }
  get clientHeight() { return this.offsetHeight; }
  get clientTop() { return 0; }
  get clientLeft() { return 0; }
  get scrollWidth() { return this.offsetWidth; }
  get scrollHeight() { return this.offsetHeight; }
  get scrollTop() { return this === document.documentElement || this === document.body ? scrollY() : 0; }
  set scrollTop(v) { if (this === document.documentElement || this === document.body) H('scrollTo', String(v)); }
  get scrollLeft() { return 0; }
  set scrollLeft(v) {}
  scrollIntoView() { const r = H('rect', this.__id); if (r) H('scrollTo', String(Math.max(0, r[1] - 10))); }
  scrollTo() {}
  scrollBy() {}
  scroll() {}
  focus() { H('focus', this.__id); }
  blur() { if (document.activeElement === this) H('focus', null); }
  click() {
    const ev = new MouseEvent('click', { bubbles: true, cancelable: true });
    const ok = this.dispatchEvent(ev);
    if (!ok) return;
    const tag = this.localName;
    if (tag === 'a' && this.hasAttribute('href')) {
      const href = this.getAttribute('href');
      if (!href.startsWith('javascript:') && !href.startsWith('#')) H('navigate', href);
    } else if (tag === 'input' && (this.type === 'checkbox' || this.type === 'radio')) {
      this.checked = this.type === 'radio' ? true : !this.checked;
      this.dispatchEvent(new Event('input', { bubbles: true }));
      this.dispatchEvent(new Event('change', { bubbles: true }));
    } else if ((tag === 'button' && this.type === 'submit') || (tag === 'input' && this.type === 'submit')) {
      const f = this.form;
      if (f) f.requestSubmit(this);
    }
  }
  attachShadow() { const sr = document.createElement('div'); this.appendChild(sr); this.__shadow = sr; return sr; }
  get shadowRoot() { return this.__shadow || null; }
  animate() { return { finished: Promise.resolve(), cancel() {}, play() {}, pause() {}, finish() {}, onfinish: null, addEventListener() {} }; }
  getAnimations() { return []; }
  setPointerCapture() {}
  releasePointerCapture() {}
  hasPointerCapture() { return false; }
  requestFullscreen() { return Promise.resolve(); }
  toString() { return '[object HTML' + this.tagName + 'Element]'; }
}

const reflect = (proto, names) => {
  for (const n of names) {
    Object.defineProperty(proto, kebabToCamel(n), {
      get() { return str(this.getAttribute(n)); },
      set(v) { this.setAttribute(n, v); },
      configurable: true,
    });
  }
};
const reflectBool = (proto, names) => {
  for (const n of names) {
    Object.defineProperty(proto, n === 'readonly' ? 'readOnly' : n === 'novalidate' ? 'noValidate' : n, {
      get() { return this.hasAttribute(n); },
      set(v) { this.toggleAttribute(n, !!v); },
      configurable: true,
    });
  }
};
const absUrl = (u) => { try { return new URL(u, document.baseURI).href; } catch (e) { return u; } };

class HTMLElement extends Element {
  get title() { return str(this.getAttribute('title')); }
  set title(v) { this.setAttribute('title', v); }
  get hidden() { return this.hasAttribute('hidden'); }
  set hidden(v) { this.toggleAttribute('hidden', !!v); }
  get tabIndex() { const t = this.getAttribute('tabindex'); return t === null ? -1 : Number(t); }
  set tabIndex(v) { this.setAttribute('tabindex', v); }
  get lang() { return str(this.getAttribute('lang')); }
  get dir() { return str(this.getAttribute('dir')); }
  get contentEditable() { return str(this.getAttribute('contenteditable')) || 'inherit'; }
  get isContentEditable() { return this.hasAttribute('contenteditable'); }
}
for (const ev of ['click', 'dblclick', 'mousedown', 'mouseup', 'mouseover', 'mouseout', 'mousemove', 'mouseenter', 'mouseleave', 'keydown', 'keyup', 'keypress', 'input', 'change', 'submit', 'focus', 'blur', 'load', 'error', 'scroll', 'resize', 'pointerdown', 'pointerup', 'touchstart', 'touchend', 'contextmenu', 'wheel', 'reset', 'select', 'toggle', 'transitionend', 'animationend']) {
  Object.defineProperty(EventTarget.prototype, 'on' + ev, {
    get() { return this.__on && this.__on[ev] || null; },
    set(fn) { if (!this.__on) Object.defineProperty(this, '__on', { value: {} }); this.__on[ev] = typeof fn === 'function' ? fn : null; },
    configurable: true,
  });
}

function formControl(cls) {
  defineGetters(cls.prototype, {
    form: function () { const f = this.getAttribute('form'); return f ? document.getElementById(f) : this.closest('form'); },
    value: {
      get() { return str(H('value', this.__id)); },
      set(v) { H('setValue', this.__id, str(v)); },
    },
    name: { get() { return str(this.getAttribute('name')); }, set(v) { this.setAttribute('name', v); } },
    labels: function () { return this.id ? document.querySelectorAll('label[for="' + this.id + '"]') : []; },
    validity: function () { const ok = this.checkValidity(); return { valid: ok, valueMissing: !ok, typeMismatch: false, patternMismatch: false, tooLong: false, tooShort: false, rangeUnderflow: false, rangeOverflow: false, stepMismatch: false, badInput: false, customError: !!this.__custom }; },
    validationMessage: function () { return this.__custom || (this.checkValidity() ? '' : 'Rellena este campo.'); },
    willValidate: function () { return true; },
  });
  reflectBool(cls.prototype, ['disabled', 'required', 'readonly', 'autofocus', 'multiple']);
  reflect(cls.prototype, ['placeholder', 'autocomplete', 'pattern', 'min', 'max', 'step', 'inputmode', 'accept']);
  cls.prototype.checkValidity = function () { if (this.__custom) return false; return !(this.required && !this.value); };
  cls.prototype.reportValidity = function () { return this.checkValidity(); };
  cls.prototype.setCustomValidity = function (m) { this.__custom = str(m); };
  cls.prototype.select = function () { this.focus(); };
  cls.prototype.setSelectionRange = function () {};
}
class HTMLInputElement extends HTMLElement {
  get type() { return (str(this.getAttribute('type')) || 'text').toLowerCase(); }
  set type(v) { this.setAttribute('type', v); }
  get checked() { return H('checked', this.__id); }
  set checked(v) { H('setChecked', this.__id, v ? '1' : '0'); }
  get defaultValue() { return str(this.getAttribute('value')); }
  set defaultValue(v) { this.setAttribute('value', v); }
  get defaultChecked() { return this.hasAttribute('checked'); }
  get valueAsNumber() { return Number(this.value); }
  set valueAsNumber(v) { this.value = String(v); }
  get files() { return []; }
  get selectionStart() { return this.value.length; }
  get selectionEnd() { return this.value.length; }
}
class HTMLTextAreaElement extends HTMLElement { get type() { return 'textarea'; } get defaultValue() { return this.textContent; } }
class HTMLSelectElement extends HTMLElement {
  get type() { return this.multiple ? 'select-multiple' : 'select-one'; }
  get options() { const o = this.querySelectorAll('option'); o.selectedIndex = this.selectedIndex; return o; }
  get selectedIndex() { const v = this.value; const o = this.querySelectorAll('option'); const i = o.findIndex((x) => x.value === v); return i; }
  set selectedIndex(i) { const o = this.querySelectorAll('option')[i]; if (o) this.value = o.value; }
  get selectedOptions() { const i = this.selectedIndex; return i >= 0 ? [this.options[i]] : []; }
  get length() { return this.options.length; }
  item(i) { return this.options[i] || null; }
  add(o) { this.appendChild(o); }
}
class HTMLButtonElement extends HTMLElement {
  get type() { return (str(this.getAttribute('type')) || 'submit').toLowerCase(); }
  set type(v) { this.setAttribute('type', v); }
}
class HTMLOptionElement extends HTMLElement {
  get value() { const v = this.getAttribute('value'); return v === null ? this.textContent.trim() : v; }
  set value(v) { this.setAttribute('value', v); }
  get text() { return this.textContent; }
  set text(v) { this.textContent = v; }
  get label() { return str(this.getAttribute('label')) || this.text; }
  get selected() { const s = this.closest('select'); return s ? s.value === this.value : this.hasAttribute('selected'); }
  set selected(v) { const s = this.closest('select'); if (s && v) s.value = this.value; }
  get index() { const s = this.closest('select'); return s ? s.querySelectorAll('option').indexOf(this) : 0; }
}
formControl(HTMLInputElement);
formControl(HTMLTextAreaElement);
formControl(HTMLSelectElement);
formControl(HTMLButtonElement);
Object.defineProperty(HTMLButtonElement.prototype, 'value', { get() { return str(this.getAttribute('value')); }, set(v) { this.setAttribute('value', v); }, configurable: true });

class HTMLFormElement extends HTMLElement {
  get elements() { const l = this.querySelectorAll('input,select,textarea,button,fieldset,output'); l.namedItem = (n) => l.find((e) => e.name === n || e.id === n) || null; return new Proxy(l, { get(t, p) { if (p in t || typeof p === 'symbol') return t[p]; return t.namedItem(p); } }); }
  get length() { return this.elements.length; }
  submit() { H('submit', this.__id); }
  requestSubmit(submitter) {
    const ev = new SubmitEvent('submit', { bubbles: true, cancelable: true, submitter: submitter || null });
    if (this.dispatchEvent(ev)) H('submit', this.__id);
  }
  reset() { for (const e of this.elements) { if (e.type === 'checkbox' || e.type === 'radio') e.checked = e.defaultChecked; else if (e.defaultValue !== undefined) e.value = e.defaultValue; } }
  checkValidity() { return this.elements.every((e) => !e.checkValidity || e.checkValidity()); }
  reportValidity() { return this.checkValidity(); }
}
reflect(HTMLFormElement.prototype, ['method', 'enctype', 'target', 'name', 'autocomplete']);
reflectBool(HTMLFormElement.prototype, ['novalidate']);
Object.defineProperty(HTMLFormElement.prototype, 'action', { get() { return absUrl(str(this.getAttribute('action')) || location.href); }, set(v) { this.setAttribute('action', v); } });

class HTMLAnchorElement extends HTMLElement {
  get href() { const h = this.getAttribute('href'); return h === null ? '' : absUrl(h); }
  set href(v) { this.setAttribute('href', v); }
  toString() { return this.href; }
}
for (const k of ['protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin']) {
  Object.defineProperty(HTMLAnchorElement.prototype, k, { get() { try { return new URL(this.href)[k]; } catch (e) { return ''; } }, configurable: true });
}
reflect(HTMLAnchorElement.prototype, ['target', 'rel', 'download', 'hreflang', 'type']);
class HTMLImageElement extends HTMLElement {
  constructor(id) { super(id); }
  get src() { const s = this.getAttribute('src'); return s ? absUrl(s) : ''; }
  set src(v) { this.setAttribute('src', v); setTimeout(() => this.dispatchEvent(new Event('load')), 0); }
  get complete() { return true; }
  get naturalWidth() { return this.offsetWidth; }
  get naturalHeight() { return this.offsetHeight; }
  get width() { return this.offsetWidth; }
  set width(v) { this.setAttribute('width', v); }
  get height() { return this.offsetHeight; }
  set height(v) { this.setAttribute('height', v); }
  decode() { return Promise.resolve(); }
}
reflect(HTMLImageElement.prototype, ['alt', 'srcset', 'sizes', 'loading', 'decoding', 'crossorigin', 'referrerpolicy']);
class HTMLScriptElement extends HTMLElement {
  get src() { const s = this.getAttribute('src'); return s ? absUrl(s) : ''; }
  set src(v) { this.setAttribute('src', v); }
  get text() { return this.textContent; }
  set text(v) { this.textContent = v; }
}
reflect(HTMLScriptElement.prototype, ['type', 'integrity', 'nonce']);
reflectBool(HTMLScriptElement.prototype, ['async', 'defer', 'nomodule']);
class HTMLLinkElement extends HTMLElement { get href() { const h = this.getAttribute('href'); return h ? absUrl(h) : ''; } set href(v) { this.setAttribute('href', v); } }
reflect(HTMLLinkElement.prototype, ['rel', 'as', 'type', 'media', 'crossorigin']);
class HTMLMediaElement extends HTMLElement {
  play() { H('video', this.__id, 'play'); return Promise.resolve(); }
  pause() { H('video', this.__id, 'pause'); }
  load() {}
  canPlayType() { return 'maybe'; }
  get paused() { return true; }
  get currentTime() { return 0; }
  set currentTime(v) {}
  get duration() { return NaN; }
  get muted() { return this.hasAttribute('muted'); }
  set muted(v) { this.toggleAttribute('muted', !!v); }
  get volume() { return 1; }
  set volume(v) {}
  get src() { const s = this.getAttribute('src'); return s ? absUrl(s) : ''; }
  set src(v) { this.setAttribute('src', v); }
}
class HTMLCanvasElement extends HTMLElement {
  getContext() { return null; }
  toDataURL() { return 'data:,'; }
  get width() { return Number(this.getAttribute('width')) || 300; }
  set width(v) { this.setAttribute('width', v); }
  get height() { return Number(this.getAttribute('height')) || 150; }
  set height(v) { this.setAttribute('height', v); }
}
class HTMLTemplateElement extends HTMLElement {
  get content() {
    const f = document.createDocumentFragment();
    f.innerHTML = this.innerHTML;
    return f;
  }
}
class HTMLLabelElement extends HTMLElement { get htmlFor() { return str(this.getAttribute('for')); } set htmlFor(v) { this.setAttribute('for', v); } get control() { const f = this.htmlFor; return f ? document.getElementById(f) : this.querySelector('input,select,textarea'); } }
class HTMLDialogElement extends HTMLElement {
  get open() { return this.hasAttribute('open'); }
  set open(v) { this.toggleAttribute('open', !!v); }
  show() { this.open = true; }
  showModal() { this.open = true; }
  close(rv) { this.open = false; this.returnValue = rv; this.dispatchEvent(new Event('close')); }
}
class HTMLDetailsElement extends HTMLElement { get open() { return this.hasAttribute('open'); } set open(v) { this.toggleAttribute('open', !!v); } }
class HTMLIFrameElement extends HTMLElement { get contentWindow() { return null; } get contentDocument() { return null; } get src() { return str(this.getAttribute('src')); } set src(v) { this.setAttribute('src', v); } }
class HTMLUnknownElement extends HTMLElement {}
class SVGElement extends Element { get ownerSVGElement() { return this.closest('svg'); } }

Object.assign(tagClass, {
  input: HTMLInputElement, textarea: HTMLTextAreaElement, select: HTMLSelectElement, button: HTMLButtonElement,
  option: HTMLOptionElement, form: HTMLFormElement, a: HTMLAnchorElement, img: HTMLImageElement, script: HTMLScriptElement,
  link: HTMLLinkElement, video: HTMLMediaElement, audio: HTMLMediaElement, canvas: HTMLCanvasElement, template: HTMLTemplateElement,
  label: HTMLLabelElement, dialog: HTMLDialogElement, details: HTMLDetailsElement, iframe: HTMLIFrameElement,
});
for (const t of ['svg', 'path', 'g', 'circle', 'rect', 'line', 'polyline', 'polygon', 'ellipse', 'use', 'text', 'tspan', 'defs', 'symbol', 'stop', 'lineargradient', 'radialgradient', 'clippath', 'mask']) tagClass[t] = SVGElement;

class DocumentFragment extends Node {
  get nodeType() { return 11; }
  get nodeName() { return '#document-fragment'; }
  get children() { return nodeList(ids(H('children', this.__id, '0'))); }
  get childElementCount() { return H('children', this.__id, '0').length; }
  get firstElementChild() { return wrap(H('children', this.__id, '0')[0]); }
  get lastElementChild() { const c = H('children', this.__id, '0'); return wrap(c[c.length - 1]); }
  get innerHTML() { return str(H('innerHTML', this.__id)); }
  set innerHTML(v) { H('setInnerHTML', this.__id, str(v)); }
  append(...ns) { insertNodes(this, ns, null); }
  prepend(...ns) { const f = this.firstChild; insertNodes(this, ns, f ? f.__id : null); }
  replaceChildren(...ns) { this.innerHTML = ''; this.append(...ns); }
  querySelector(s) { return wrap(H('queryIn', this.__id, String(s), '1')[0]); }
  querySelectorAll(s) { return nodeList(ids(H('queryIn', this.__id, String(s), '0'))); }
  getElementById(i) { return this.querySelector('#' + i); }
}

Object.assign(G, {
  Node, Element, HTMLElement, Text, Comment, CharacterData, DocumentFragment, NodeList, HTMLCollection: NodeList, DOMTokenList,
  HTMLInputElement, HTMLTextAreaElement, HTMLSelectElement, HTMLButtonElement, HTMLOptionElement, HTMLFormElement,
  HTMLAnchorElement, HTMLImageElement, HTMLScriptElement, HTMLLinkElement, HTMLMediaElement, HTMLVideoElement: HTMLMediaElement,
  HTMLAudioElement: HTMLMediaElement, HTMLCanvasElement, HTMLTemplateElement, HTMLLabelElement, HTMLDialogElement,
  HTMLDetailsElement, HTMLIFrameElement, HTMLUnknownElement, SVGElement, SVGSVGElement: SVGElement,
  HTMLDivElement: HTMLElement, HTMLSpanElement: HTMLElement, HTMLParagraphElement: HTMLElement, HTMLHeadingElement: HTMLElement,
  HTMLBodyElement: HTMLElement, HTMLHtmlElement: HTMLElement, HTMLHeadElement: HTMLElement, HTMLStyleElement: HTMLElement,
  HTMLMetaElement: HTMLElement, HTMLUListElement: HTMLElement, HTMLLIElement: HTMLElement, HTMLTableElement: HTMLElement,
});
Node.ELEMENT_NODE = 1; Node.TEXT_NODE = 3; Node.COMMENT_NODE = 8; Node.DOCUMENT_NODE = 9; Node.DOCUMENT_FRAGMENT_NODE = 11;
Node.DOCUMENT_POSITION_CONTAINED_BY = 16; Node.DOCUMENT_POSITION_CONTAINS = 8; Node.DOCUMENT_POSITION_FOLLOWING = 4; Node.DOCUMENT_POSITION_PRECEDING = 2;

// ───────────────────────── document ─────────────────────────
let readyState = 'loading';
class Document extends Node {
  constructor() { super('document'); }
  get nodeType() { return 9; }
  get nodeName() { return '#document'; }
  get documentElement() { return wrap(H('canon', 'html')); }
  get head() { return wrap(H('canon', 'head')); }
  get body() { return wrap(H('canon', 'body')); }
  get parentNode() { return null; }
  get parentElement() { return null; }
  get childNodes() { return nodeList([this.documentElement]); }
  get children() { return nodeList([this.documentElement]); }
  get firstChild() { return this.documentElement; }
  get firstElementChild() { return this.documentElement; }
  get title() { return str(H('title')); }
  set title(v) { H('setTitle', str(v)); }
  get cookie() { return str(H('cookie')); }
  set cookie(v) { H('setCookie', str(v)); }
  get readyState() { return readyState; }
  get URL() { return location.href; }
  get documentURI() { return location.href; }
  get baseURI() { const b = this.querySelector('base[href]'); return b ? new URL(b.getAttribute('href'), location.href).href : location.href; }
  get domain() { return location.hostname; }
  get referrer() { return ''; }
  get location() { return location; }
  set location(v) { location.href = v; }
  get defaultView() { return G; }
  get activeElement() { return wrap(H('focused')) || this.body; }
  get hidden() { return false; }
  get visibilityState() { return 'visible'; }
  get compatMode() { return 'CSS1Compat'; }
  get characterSet() { return 'UTF-8'; }
  get charset() { return 'UTF-8'; }
  get contentType() { return 'text/html'; }
  get currentScript() { return null; }
  get scrollingElement() { return this.documentElement; }
  get forms() { return this.querySelectorAll('form'); }
  get images() { return this.querySelectorAll('img'); }
  get links() { return this.querySelectorAll('a[href]'); }
  get scripts() { return this.querySelectorAll('script'); }
  get styleSheets() { return []; }
  get fonts() { return { ready: Promise.resolve(), check: () => true, load: () => Promise.resolve([]), add() {}, addEventListener() {}, status: 'loaded' }; }
  get implementation() { return { createHTMLDocument: () => document, hasFeature: () => true }; }
  getElementById(i) { return wrap(H('canon', String(i))); }
  querySelector(s) { return wrap(H('qs', String(s))); }
  querySelectorAll(s) { return nodeList(ids(H('qsa', String(s)))); }
  getElementsByTagName(t) { return this.querySelectorAll(t); }
  getElementsByClassName(c) { return this.querySelectorAll(String(c).trim().split(/\s+/).map((x) => '.' + x).join('')); }
  getElementsByName(n) { return this.querySelectorAll('[name="' + n + '"]'); }
  createElement(tag) { return wrap(H('createElement', String(tag).toLowerCase())); }
  createElementNS(_, tag) { return wrap(H('createElement', String(tag).toLowerCase())); }
  createTextNode(t) { return wrap(H('createText', str(t))); }
  createComment() { return wrap(H('createText', '')); }
  createDocumentFragment() { return wrap(H('createElement', '#fragment')); }
  createEvent(kind) { return new (G[kind] || Event)(''); }
  createRange() {
    return {
      selectNodeContents() {}, setStart() {}, setEnd() {}, collapse() {}, getBoundingClientRect: () => ({ x: 0, y: 0, top: 0, left: 0, width: 0, height: 0, right: 0, bottom: 0 }),
      createContextualFragment: (html) => { const f = document.createDocumentFragment(); f.innerHTML = html; return f; },
      cloneContents: () => document.createDocumentFragment(),
    };
  }
  createTreeWalker(root) { const all = [root, ...root.querySelectorAll('*')]; let i = 0; return { currentNode: root, nextNode() { i++; return this.currentNode = all[i] || null; } }; }
  importNode(n, deep) { return n.cloneNode(deep); }
  adoptNode(n) { return n; }
  hasFocus() { return true; }
  write(...s) { H('write', s.join('')); }
  writeln(...s) { H('write', s.join('') + '\n'); }
  open() { return this; }
  close() {}
  execCommand() { return false; }
  queryCommandSupported() { return false; }
  getSelection() { return G.getSelection(); }
  elementFromPoint() { return this.body; }
  elementsFromPoint() { return [this.body]; }
  exitFullscreen() { return Promise.resolve(); }
  get fullscreenElement() { return null; }
}
const document = new Document();
G.Document = Document;
G.HTMLDocument = Document;
G.document = document;

// ───────────────────────── URL ─────────────────────────
const DEFAULT_PORTS = { 'http:': '80', 'https:': '443', 'ws:': '80', 'wss:': '443', 'ftp:': '21' };
function encodeQ(s) { return encodeURIComponent(s).replace(/%20/g, '+').replace(/[!'()~]/g, (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase()); }
function decodeQ(s) { try { return decodeURIComponent(s.replace(/\+/g, ' ')); } catch (e) { return s; } }
class URLSearchParams {
  constructor(init) {
    this._l = [];
    if (init === undefined || init === null) return;
    if (typeof init === 'string') {
      const s = init.startsWith('?') ? init.slice(1) : init;
      for (const part of s.split('&')) {
        if (!part) continue;
        const i = part.indexOf('=');
        this._l.push(i < 0 ? [decodeQ(part), ''] : [decodeQ(part.slice(0, i)), decodeQ(part.slice(i + 1))]);
      }
    } else if (init instanceof URLSearchParams) {
      this._l = init._l.map((p) => p.slice());
    } else if (typeof init === 'object') {
      if (typeof init[Symbol.iterator] === 'function') for (const [k, v] of init) this._l.push([String(k), String(v)]);
      else for (const k of Object.keys(init)) this._l.push([k, String(init[k])]);
    }
  }
  _up() { if (this._url) this._url._search = this._l.length ? '?' + this.toString() : ''; }
  append(k, v) { this._l.push([String(k), String(v)]); this._up(); }
  delete(k) { this._l = this._l.filter((p) => p[0] !== k); this._up(); }
  get(k) { const p = this._l.find((x) => x[0] === k); return p ? p[1] : null; }
  getAll(k) { return this._l.filter((x) => x[0] === k).map((x) => x[1]); }
  has(k) { return this._l.some((x) => x[0] === k); }
  set(k, v) { const i = this._l.findIndex((x) => x[0] === k); if (i < 0) this._l.push([String(k), String(v)]); else { this._l[i][1] = String(v); this._l = this._l.filter((x, j) => j <= i || x[0] !== k); } this._up(); }
  sort() { this._l.sort((a, b) => a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0); this._up(); }
  forEach(fn, t) { for (const [k, v] of this._l) fn.call(t, v, k, this); }
  keys() { return this._l.map((p) => p[0])[Symbol.iterator](); }
  values() { return this._l.map((p) => p[1])[Symbol.iterator](); }
  entries() { return this._l.map((p) => [p[0], p[1]])[Symbol.iterator](); }
  [Symbol.iterator]() { return this.entries(); }
  get size() { return this._l.length; }
  toString() { return this._l.map(([k, v]) => encodeQ(k) + '=' + encodeQ(v)).join('&'); }
}
function normPath(p) {
  const out = [];
  for (const seg of p.split('/')) {
    if (seg === '..') { if (out.length > 1) out.pop(); }
    else if (seg !== '.') out.push(seg);
  }
  let r = out.join('/');
  if (!r.startsWith('/')) r = '/' + r;
  if ((p.endsWith('/.') || p.endsWith('/..')) && !r.endsWith('/')) r += '/';
  return r;
}
class URL {
  constructor(url, base) {
    url = String(url).trim();
    const m = /^([a-zA-Z][a-zA-Z0-9+.-]*):(.*)$/.exec(url);
    if (m) {
      this._protocol = m[1].toLowerCase() + ':';
      let rest = m[2];
      if (rest.startsWith('//')) this._parseAuthority(rest.slice(2));
      else { this._host = ''; this._hostname = ''; this._port = ''; this._user = ''; this._pass = ''; this._setPath(rest, true); }
    } else {
      if (base === undefined) throw new TypeError('URL no válida: ' + url);
      const b = base instanceof URL ? base : new URL(base);
      this._protocol = b._protocol;
      if (url.startsWith('//')) { this._parseAuthority(url.slice(2)); return; }
      this._hostname = b._hostname; this._port = b._port; this._user = b._user; this._pass = b._pass;
      if (url === '') { this._path = b._path; this._search = b._search; this._hash = ''; }
      else if (url.startsWith('#')) { this._path = b._path; this._search = b._search; this._hash = url; }
      else if (url.startsWith('?')) { this._path = b._path; this._splitQuery(url); }
      else if (url.startsWith('/')) this._setPath(url, false);
      else { const dir = b._path.slice(0, b._path.lastIndexOf('/') + 1); this._setPath(dir + url, false); }
    }
  }
  _parseAuthority(s) {
    let end = s.search(/[\/?#]/);
    if (end < 0) end = s.length;
    let auth = s.slice(0, end);
    this._user = ''; this._pass = '';
    const at = auth.lastIndexOf('@');
    if (at >= 0) { const cred = auth.slice(0, at).split(':'); this._user = cred[0]; this._pass = cred[1] || ''; auth = auth.slice(at + 1); }
    const pm = /^(\[[^\]]*\]|[^:]*)(?::(\d*))?$/.exec(auth);
    this._hostname = (pm ? pm[1] : auth).toLowerCase();
    this._port = pm && pm[2] && pm[2] !== DEFAULT_PORTS[this._protocol] ? pm[2] : '';
    this._setPath(s.slice(end) || '/', false);
  }
  _splitQuery(s) {
    const h = s.indexOf('#');
    if (h >= 0) { this._hash = s.slice(h); s = s.slice(0, h); } else this._hash = '';
    this._search = s === '?' ? '' : s;
  }
  _setPath(s, opaque) {
    let q = s.search(/[?#]/);
    if (q < 0) q = s.length;
    const p = s.slice(0, q);
    this._path = opaque ? p : normPath(p || '/');
    this._splitQuery(s.slice(q));
  }
  get protocol() { return this._protocol; }
  set protocol(v) { this._protocol = String(v).replace(/:?$/, ':'); }
  get username() { return this._user; }
  get password() { return this._pass; }
  get hostname() { return this._hostname; }
  set hostname(v) { this._hostname = String(v); }
  get port() { return this._port; }
  set port(v) { this._port = String(v); }
  get host() { return this._hostname + (this._port ? ':' + this._port : ''); }
  set host(v) { const [h, p] = String(v).split(':'); this._hostname = h; this._port = p || ''; }
  get origin() { return this._hostname ? this._protocol + '//' + this.host : 'null'; }
  get pathname() { return this._path; }
  set pathname(v) { this._path = normPath(String(v)); }
  get search() { return this._search; }
  set search(v) { v = String(v); this._search = v && !v.startsWith('?') ? '?' + v : (v === '?' ? '' : v); if (this._sp) this._sp._l = new URLSearchParams(this._search)._l; }
  get hash() { return this._hash; }
  set hash(v) { v = String(v); this._hash = v && !v.startsWith('#') ? '#' + v : (v === '#' ? '' : v); }
  get searchParams() { if (!this._sp) { this._sp = new URLSearchParams(this._search); this._sp._url = this; } return this._sp; }
  get href() {
    const auth = this._user ? this._user + (this._pass ? ':' + this._pass : '') + '@' : '';
    return this._protocol + (this._hostname || this._protocol === 'file:' ? '//' + auth + this.host : '') + this._path + this._search + this._hash;
  }
  set href(v) { const u = new URL(v); Object.assign(this, u); }
  toString() { return this.href; }
  toJSON() { return this.href; }
  static canParse(u, b) { try { new URL(u, b); return true; } catch (e) { return false; } }
  static createObjectURL() { return 'blob:' + location.origin + '/' + Math.random().toString(36).slice(2); }
  static revokeObjectURL() {}
}
G.URL = URL;
G.URLSearchParams = URLSearchParams;
G.webkitURL = URL;

// ───────────────────────── location / history / navigator ─────────────────────────
let curUrl = new URL(str(H('url')) || 'about:blank');
const location = {
  get href() { return curUrl.href; },
  set href(v) { H('navigate', str(v)); },
  assign(v) { H('navigate', str(v)); },
  replace(v) { H('navigate', str(v)); },
  reload() { H('navigate', curUrl.href); },
  toString() { return curUrl.href; },
};
for (const k of ['protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'origin']) {
  Object.defineProperty(location, k, {
    get() { return curUrl[k]; },
    set(v) { if (k === 'origin') return; const u = new URL(curUrl.href); u[k] = v; H('navigate', u.href); },
    enumerable: true,
  });
}
Object.defineProperty(location, 'hash', {
  get() { return curUrl.hash; },
  set(v) {
    const old = curUrl.href;
    curUrl.hash = v;
    const el = curUrl.hash && document.getElementById(decodeURIComponent(curUrl.hash.slice(1)));
    if (el) el.scrollIntoView();
    invoke(G, new HashChangeEvent('hashchange', { oldURL: old, newURL: curUrl.href }), undefined);
  },
  enumerable: true,
});
G.location = location;

const histStack = [{ state: null, url: curUrl.href }];
let histPos = 0;
G.history = {
  get length() { return histStack.length; },
  get state() { return histStack[histPos].state; },
  scrollRestoration: 'auto',
  pushState(state, _t, url) {
    if (url !== undefined && url !== null) curUrl = new URL(String(url), curUrl);
    histStack.length = histPos + 1;
    histStack.push({ state, url: curUrl.href });
    histPos++;
  },
  replaceState(state, _t, url) {
    if (url !== undefined && url !== null) curUrl = new URL(String(url), curUrl);
    histStack[histPos] = { state, url: curUrl.href };
  },
  go(n) {
    const p = histPos + (Number(n) || 0);
    if (p < 0 || p >= histStack.length || !n) return;
    histPos = p;
    curUrl = new URL(histStack[p].url);
    setTimeout(() => invoke(G, new PopStateEvent('popstate', { state: histStack[p].state }), undefined), 0);
  },
  back() { this.go(-1); },
  forward() { this.go(1); },
};

G.navigator = {
  userAgent: 'Mozilla/5.0 (OrbytOS; x86_64) AppleWebKit/537.36 (KHTML, like Gecko) OrbitEngine/1.0 QuickJS/2026-06-04 Safari/537.36',
  appName: 'Netscape', appVersion: '5.0 (OrbytOS)', appCodeName: 'Mozilla', product: 'Gecko', vendor: 'OrbytOS',
  platform: 'OrbytOS x86_64', language: 'es-ES', languages: ['es-ES', 'es', 'en'], onLine: true, cookieEnabled: true,
  hardwareConcurrency: 1, maxTouchPoints: 0, doNotTrack: '1', webdriver: false, pdfViewerEnabled: false, deviceMemory: 1,
  userAgentData: { brands: [{ brand: 'Orbit', version: '1' }], mobile: false, platform: 'OrbytOS', getHighEntropyValues: () => Promise.resolve({}) },
  clipboard: { writeText: () => Promise.resolve(), readText: () => Promise.resolve(''), write: () => Promise.resolve() },
  serviceWorker: { register: () => Promise.reject(new Error('Service workers no disponibles')), getRegistrations: () => Promise.resolve([]), ready: new Promise(() => {}), controller: null, addEventListener() {} },
  permissions: { query: () => Promise.resolve({ state: 'denied', addEventListener() {} }) },
  mediaDevices: { getUserMedia: () => Promise.reject(new Error('NotAllowedError')), enumerateDevices: () => Promise.resolve([]) },
  geolocation: { getCurrentPosition(_, err) { if (err) err({ code: 1, message: 'denegado' }); }, watchPosition() { return 0; }, clearWatch() {} },
  credentials: { get: () => Promise.resolve(null), create: () => Promise.reject(new Error('NotSupportedError')), preventSilentAccess: () => Promise.resolve() },
  locks: { request: (n, o, fn) => Promise.resolve((fn || o)()) },
  sendBeacon: () => true,
  vibrate: () => false,
  share: () => Promise.reject(new Error('NotSupported')),
  canShare: () => false,
  storage: { estimate: () => Promise.resolve({ usage: 0, quota: 1 << 26 }), persist: () => Promise.resolve(false) },
  javaEnabled: () => false,
};

// ───────────────────────── storage ─────────────────────────
class Storage {
  constructor() { Object.defineProperty(this, '_m', { value: new Map() }); }
  get length() { return this._m.size; }
  key(i) { return Array.from(this._m.keys())[i] ?? null; }
  getItem(k) { k = String(k); return this._m.has(k) ? this._m.get(k) : null; }
  setItem(k, v) { this._m.set(String(k), String(v)); }
  removeItem(k) { this._m.delete(String(k)); }
  clear() { this._m.clear(); }
}
G.Storage = Storage;
G.localStorage = new Storage();
G.sessionStorage = new Storage();

// ───────────────────────── encoding ─────────────────────────
const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
G.btoa = (s) => {
  s = String(s);
  let out = '';
  for (let i = 0; i < s.length; i += 3) {
    const a = s.charCodeAt(i), b = s.charCodeAt(i + 1), c = s.charCodeAt(i + 2);
    if (a > 255 || b > 255 || c > 255) throw new DOMException('caracteres fuera de Latin1', 'InvalidCharacterError');
    const n = (a << 16) | ((b || 0) << 8) | (c || 0);
    out += B64[n >> 18 & 63] + B64[n >> 12 & 63] + (i + 1 < s.length ? B64[n >> 6 & 63] : '=') + (i + 2 < s.length ? B64[n & 63] : '=');
  }
  return out;
};
G.atob = (s) => {
  s = String(s).replace(/[\s=]/g, '').replace(/-/g, '+').replace(/_/g, '/');
  let out = '', buf = 0, bits = 0;
  for (const ch of s) {
    const v = B64.indexOf(ch);
    if (v < 0) throw new DOMException('base64 no válido', 'InvalidCharacterError');
    buf = (buf << 6) | v; bits += 6;
    if (bits >= 8) { bits -= 8; out += String.fromCharCode((buf >> bits) & 255); }
  }
  return out;
};
class TextEncoder {
  get encoding() { return 'utf-8'; }
  encode(s) {
    s = str(s);
    const out = [];
    for (const ch of s) {
      let c = ch.codePointAt(0);
      if (c < 0x80) out.push(c);
      else if (c < 0x800) out.push(0xc0 | c >> 6, 0x80 | c & 63);
      else if (c < 0x10000) out.push(0xe0 | c >> 12, 0x80 | c >> 6 & 63, 0x80 | c & 63);
      else out.push(0xf0 | c >> 18, 0x80 | c >> 12 & 63, 0x80 | c >> 6 & 63, 0x80 | c & 63);
    }
    return new Uint8Array(out);
  }
  encodeInto(s, dst) { const e = this.encode(s); const n = Math.min(e.length, dst.length); dst.set(e.subarray(0, n)); return { read: s.length, written: n }; }
}
class TextDecoder {
  constructor(label) { this.encoding = (label || 'utf-8').toLowerCase(); }
  decode(buf) {
    if (!buf) return '';
    const b = buf instanceof Uint8Array ? buf : ArrayBuffer.isView(buf) ? new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength) : new Uint8Array(buf);
    if (this.encoding !== 'utf-8' && this.encoding !== 'utf8') { let s = ''; for (const x of b) s += String.fromCharCode(x); return s; }
    let s = '';
    for (let i = 0; i < b.length;) {
      const c = b[i++];
      let cp;
      if (c < 0x80) cp = c;
      else if (c >= 0xf0) cp = ((c & 7) << 18) | ((b[i++] & 63) << 12) | ((b[i++] & 63) << 6) | (b[i++] & 63);
      else if (c >= 0xe0) cp = ((c & 15) << 12) | ((b[i++] & 63) << 6) | (b[i++] & 63);
      else if (c >= 0xc0) cp = ((c & 31) << 6) | (b[i++] & 63);
      else cp = 0xfffd;
      s += String.fromCodePoint(cp);
    }
    return s;
  }
}
G.TextEncoder = TextEncoder;
G.TextDecoder = TextDecoder;

class DOMException extends Error {
  constructor(message, name) { super(message); this.name = name || 'Error'; }
}
G.DOMException = DOMException;

let rnd = Number(H('rand')) || 1;
function randByte() { rnd ^= rnd << 13; rnd ^= rnd >>> 17; rnd ^= rnd << 5; rnd >>>= 0; return (rnd ^ (Math.random() * 256)) & 255; }
G.crypto = {
  getRandomValues(a) { const b = new Uint8Array(a.buffer, a.byteOffset, a.byteLength); for (let i = 0; i < b.length; i++) b[i] = randByte(); return a; },
  randomUUID() { const b = this.getRandomValues(new Uint8Array(16)); b[6] = (b[6] & 15) | 64; b[8] = (b[8] & 63) | 128; const h = Array.from(b, (x) => x.toString(16).padStart(2, '0')).join(''); return h.slice(0, 8) + '-' + h.slice(8, 12) + '-' + h.slice(12, 16) + '-' + h.slice(16, 20) + '-' + h.slice(20); },
  subtle: { digest: () => Promise.reject(new Error('crypto.subtle no disponible')) },
};
G.structuredClone = (v) => v === undefined ? undefined : JSON.parse(JSON.stringify(v));

// ───────────────────────── network ─────────────────────────
class Headers {
  constructor(init) {
    this._h = new Map();
    if (!init) return;
    if (init instanceof Headers) init.forEach((v, k) => this.append(k, v));
    else if (Array.isArray(init)) for (const [k, v] of init) this.append(k, v);
    else for (const k of Object.keys(init)) this.append(k, init[k]);
  }
  append(k, v) { k = String(k).toLowerCase(); const o = this._h.get(k); this._h.set(k, o === undefined ? String(v) : o + ', ' + v); }
  set(k, v) { this._h.set(String(k).toLowerCase(), String(v)); }
  get(k) { const v = this._h.get(String(k).toLowerCase()); return v === undefined ? null : v; }
  has(k) { return this._h.has(String(k).toLowerCase()); }
  delete(k) { this._h.delete(String(k).toLowerCase()); }
  forEach(fn, t) { for (const [k, v] of this._h) fn.call(t, v, k, this); }
  keys() { return this._h.keys(); }
  values() { return this._h.values(); }
  entries() { return this._h.entries(); }
  [Symbol.iterator]() { return this._h.entries(); }
  getSetCookie() { return []; }
}
G.Headers = Headers;

class Blob {
  constructor(parts, opts) {
    this._s = (parts || []).map((p) => p instanceof Blob ? p._s : typeof p === 'string' ? p : ArrayBuffer.isView(p) || p instanceof ArrayBuffer ? new TextDecoder().decode(p) : String(p)).join('');
    this.type = (opts && opts.type) || '';
  }
  get size() { return new TextEncoder().encode(this._s).length; }
  text() { return Promise.resolve(this._s); }
  arrayBuffer() { return Promise.resolve(new TextEncoder().encode(this._s).buffer); }
  slice(a, b, t) { return new Blob([this._s.slice(a, b)], { type: t }); }
}
class File extends Blob { constructor(parts, name, opts) { super(parts, opts); this.name = name; this.lastModified = Date.now(); } }
G.Blob = Blob;
G.File = File;
G.FileReader = class FileReader extends EventTarget {
  readAsText(b) { b.text().then((t) => { this.result = t; this.readyState = 2; const e = new ProgressEvent('load'); if (this.onload) this.onload(e); this.dispatchEvent(e); }); }
  readAsDataURL(b) { b.text().then((t) => { this.result = 'data:' + (b.type || 'application/octet-stream') + ';base64,' + btoa(unescape(encodeURIComponent(t))); if (this.onload) this.onload(new ProgressEvent('load')); }); }
  readAsArrayBuffer(b) { b.arrayBuffer().then((t) => { this.result = t; if (this.onload) this.onload(new ProgressEvent('load')); }); }
  abort() {}
};

class FormData {
  constructor(form) {
    this._l = [];
    if (form && form.__id !== undefined) for (const [k, v] of H('formEntries', form.__id)) this._l.push([k, v]);
  }
  append(k, v) { this._l.push([String(k), v instanceof Blob ? v : String(v)]); }
  set(k, v) { this.delete(k); this.append(k, v); }
  get(k) { const p = this._l.find((x) => x[0] === k); return p ? p[1] : null; }
  getAll(k) { return this._l.filter((x) => x[0] === k).map((x) => x[1]); }
  has(k) { return this._l.some((x) => x[0] === k); }
  delete(k) { this._l = this._l.filter((x) => x[0] !== k); }
  forEach(fn, t) { for (const [k, v] of this._l) fn.call(t, v, k, this); }
  keys() { return this._l.map((p) => p[0])[Symbol.iterator](); }
  values() { return this._l.map((p) => p[1])[Symbol.iterator](); }
  entries() { return this._l.map((p) => [p[0], p[1]])[Symbol.iterator](); }
  [Symbol.iterator]() { return this.entries(); }
}
G.FormData = FormData;

class AbortSignal extends EventTarget {
  constructor() { super(); this.aborted = false; this.reason = undefined; this.onabort = null; }
  throwIfAborted() { if (this.aborted) throw this.reason; }
  static abort(r) { const c = new AbortController(); c.abort(r); return c.signal; }
  static timeout(ms) { const c = new AbortController(); setTimeout(() => c.abort(new DOMException('timeout', 'TimeoutError')), ms); return c.signal; }
  static any(list) { const c = new AbortController(); for (const s of list) s.addEventListener('abort', () => c.abort(s.reason)); return c.signal; }
}
class AbortController {
  constructor() { this.signal = new AbortSignal(); }
  abort(reason) {
    const s = this.signal;
    if (s.aborted) return;
    s.aborted = true;
    s.reason = reason === undefined ? new DOMException('La operación se canceló', 'AbortError') : reason;
    const ev = new Event('abort');
    invoke(s, ev, undefined);
  }
}
G.AbortController = AbortController;
G.AbortSignal = AbortSignal;

function encodeBody(body, headers) {
  if (body === undefined || body === null) return null;
  if (typeof body === 'string') return body;
  if (body instanceof URLSearchParams) { if (!headers.has('content-type')) headers.set('content-type', 'application/x-www-form-urlencoded;charset=UTF-8'); return body.toString(); }
  if (body instanceof FormData) {
    const sp = new URLSearchParams();
    body.forEach((v, k) => sp.append(k, v instanceof Blob ? v._s : v));
    if (!headers.has('content-type')) headers.set('content-type', 'application/x-www-form-urlencoded;charset=UTF-8');
    return sp.toString();
  }
  if (body instanceof Blob) return body._s;
  if (ArrayBuffer.isView(body) || body instanceof ArrayBuffer) return new TextDecoder().decode(body);
  return String(body);
}

function hostFetch(url, method, headers, body) {
  let hs = '';
  headers.forEach((v, k) => { hs += k + '\n' + String(v).replace(/[\r\n]/g, ' ') + '\n'; });
  return H('fetch', url, method, hs, body);
}

class Response {
  constructor(body, init) {
    init = init || {};
    this._body = body === undefined || body === null ? '' : typeof body === 'string' ? body : body instanceof Blob ? body._s : String(body);
    this.status = init.status === undefined ? 200 : init.status;
    this.statusText = init.statusText || '';
    this.headers = init.headers instanceof Headers ? init.headers : new Headers(init.headers);
    this.url = init.url || '';
    this.redirected = !!init.redirected;
    this.type = 'basic';
    this.bodyUsed = false;
  }
  get ok() { return this.status >= 200 && this.status < 300; }
  get body() { return null; }
  _use() { this.bodyUsed = true; return this._body; }
  text() { return Promise.resolve(this._use()); }
  json() { return Promise.resolve().then(() => JSON.parse(this._use())); }
  arrayBuffer() { return Promise.resolve(new TextEncoder().encode(this._use()).buffer); }
  blob() { return Promise.resolve(new Blob([this._use()], { type: this.headers.get('content-type') || '' })); }
  formData() { return Promise.resolve(new FormData()); }
  clone() { return new Response(this._body, { status: this.status, statusText: this.statusText, headers: this.headers, url: this.url }); }
  static json(v, init) { const h = new Headers(init && init.headers); h.set('content-type', 'application/json'); return new Response(JSON.stringify(v), Object.assign({}, init, { headers: h })); }
  static error() { return new Response('', { status: 0 }); }
  static redirect(u, s) { return new Response('', { status: s || 302, headers: { location: u } }); }
}
class Request {
  constructor(input, init) {
    init = init || {};
    const src = input instanceof Request ? input : null;
    this.url = src ? src.url : new URL(String(input), location.href).href;
    this.method = String(init.method || (src && src.method) || 'GET').toUpperCase();
    this.headers = new Headers(init.headers || (src && src.headers));
    this._body = init.body !== undefined ? init.body : src ? src._body : null;
    this.signal = init.signal || (src && src.signal) || null;
    this.credentials = init.credentials || 'same-origin';
    this.mode = init.mode || 'cors';
    this.cache = init.cache || 'default';
    this.redirect = init.redirect || 'follow';
  }
  clone() { return new Request(this); }
  text() { return Promise.resolve(str(this._body)); }
  json() { return Promise.resolve().then(() => JSON.parse(str(this._body))); }
}
G.Response = Response;
G.Request = Request;

G.fetch = function fetch(input, init) {
  return new Promise((resolve, reject) => {
    let req;
    try { req = new Request(input, init); } catch (e) { reject(new TypeError('fetch: URL no válida')); return; }
    if (req.signal && req.signal.aborted) { reject(req.signal.reason); return; }
    // Runs after the current script so pages can finish their setup first.
    setTimeout(() => {
      if (req.signal && req.signal.aborted) { reject(req.signal.reason); return; }
      let r;
      try {
        const body = encodeBody(req._body, req.headers);
        r = hostFetch(req.url, req.method, req.headers, req.method === 'GET' || req.method === 'HEAD' ? null : body);
      } catch (e) { reject(e); return; }
      if (!r) { reject(new TypeError('Failed to fetch')); return; }
      resolve(new Response(r.body, { status: r.status, headers: r.headers, url: r.url, redirected: r.redirected }));
    }, 0);
  });
};

const XHR_STATES = { UNSENT: 0, OPENED: 1, HEADERS_RECEIVED: 2, LOADING: 3, DONE: 4 };
class XMLHttpRequestUpload extends EventTarget {}
class XMLHttpRequest extends EventTarget {
  constructor() {
    super();
    this.readyState = 0; this.status = 0; this.statusText = ''; this.responseText = ''; this.responseXML = null;
    this.responseType = ''; this.responseURL = ''; this.timeout = 0; this.withCredentials = false;
    this.upload = new XMLHttpRequestUpload();
    this.onreadystatechange = null; this.onload = null; this.onerror = null; this.onloadend = null; this.onabort = null; this.ontimeout = null; this.onprogress = null; this.onloadstart = null;
    this._h = new Headers(); this._rh = new Headers(); this._aborted = false;
  }
  open(method, url, async) { this._m = String(method).toUpperCase(); this._u = new URL(String(url), location.href).href; this._async = async !== false; this._set(1); }
  setRequestHeader(k, v) { this._h.append(k, v); }
  overrideMimeType() {}
  getResponseHeader(k) { return this._rh.get(k); }
  getAllResponseHeaders() { let s = ''; this._rh.forEach((v, k) => { s += k + ': ' + v + '\r\n'; }); return s; }
  abort() { this._aborted = true; this._fire('abort'); }
  _set(s) { this.readyState = s; const e = new Event('readystatechange'); invoke(this, e, undefined); }
  _fire(t) { const e = new ProgressEvent(t, { loaded: this.responseText.length, total: this.responseText.length, lengthComputable: true }); invoke(this, e, undefined); }
  get response() {
    if (this.responseType === 'json') { try { return JSON.parse(this.responseText); } catch (e) { return null; } }
    if (this.responseType === 'arraybuffer') return new TextEncoder().encode(this.responseText).buffer;
    if (this.responseType === 'blob') return new Blob([this.responseText]);
    if (this.responseType === 'document') return null;
    return this.responseText;
  }
  send(body) {
    const run = () => {
      if (this._aborted) return;
      this._fire('loadstart');
      let r = null;
      try { r = hostFetch(this._u, this._m, this._h, this._m === 'GET' || this._m === 'HEAD' ? null : encodeBody(body, this._h)); } catch (e) { r = null; }
      if (this._aborted) return;
      if (!r) { this.status = 0; this._set(4); this._fire('error'); this._fire('loadend'); return; }
      this.status = r.status; this.statusText = String(r.status); this.responseURL = r.url;
      this._rh = new Headers(r.headers);
      this._set(2); this._set(3);
      this.responseText = r.body;
      this._set(4);
      this._fire('load'); this._fire('loadend');
    };
    if (this._async) setTimeout(run, 0); else run();
  }
}
Object.assign(XMLHttpRequest, XHR_STATES);
Object.assign(XMLHttpRequest.prototype, XHR_STATES);
G.XMLHttpRequest = XMLHttpRequest;

G.WebSocket = class WebSocket extends EventTarget {
  constructor(url) { super(); this.url = url; this.readyState = 3; setTimeout(() => { const e = new Event('error'); if (this.onerror) this.onerror(e); invoke(this, e, undefined); const c = new Event('close'); if (this.onclose) this.onclose(c); invoke(this, c, undefined); }, 0); }
  send() {} close() {}
};
G.EventSource = class EventSource extends EventTarget { constructor(url) { super(); this.url = url; this.readyState = 2; } close() {} };
G.BroadcastChannel = class BroadcastChannel extends EventTarget { constructor(n) { super(); this.name = n; } postMessage() {} close() {} };
G.MessageChannel = class MessageChannel {
  constructor() {
    const mk = () => { const p = new EventTarget(); p.onmessage = null; p.start = () => {}; p.close = () => {}; return p; };
    this.port1 = mk(); this.port2 = mk();
    this.port1.postMessage = (d) => setTimeout(() => { const e = new MessageEvent('message', { data: d }); if (this.port2.onmessage) this.port2.onmessage(e); invoke(this.port2, e, undefined); }, 0);
    this.port2.postMessage = (d) => setTimeout(() => { const e = new MessageEvent('message', { data: d }); if (this.port1.onmessage) this.port1.onmessage(e); invoke(this.port1, e, undefined); }, 0);
  }
};
G.Worker = class Worker extends EventTarget { constructor() { super(); throw new Error('Web Workers no disponibles en Orbit'); } };

// ───────────────────────── observers & CSS ─────────────────────────
G.MutationObserver = class MutationObserver { constructor(cb) { this._cb = cb; } observe() {} disconnect() {} takeRecords() { return []; } };
G.ResizeObserver = class ResizeObserver {
  constructor(cb) { this._cb = cb; }
  observe(el) { setTimeout(() => { const r = el.getBoundingClientRect(); try { this._cb([{ target: el, contentRect: r, borderBoxSize: [{ inlineSize: r.width, blockSize: r.height }], contentBoxSize: [{ inlineSize: r.width, blockSize: r.height }] }], this); } catch (e) { reportError(e); } }, 0); }
  unobserve() {} disconnect() {}
};
// Everything counts as visible: lazy loaders then load their content.
G.IntersectionObserver = class IntersectionObserver {
  constructor(cb, opts) { this._cb = cb; this.root = (opts && opts.root) || null; this.rootMargin = (opts && opts.rootMargin) || '0px'; this.thresholds = [0]; }
  observe(el) { setTimeout(() => { const r = el.getBoundingClientRect(); try { this._cb([{ target: el, isIntersecting: true, intersectionRatio: 1, boundingClientRect: r, intersectionRect: r, rootBounds: null, time: performance.now() }], this); } catch (e) { reportError(e); } }, 0); }
  unobserve() {} disconnect() {} takeRecords() { return []; }
};
G.PerformanceObserver = class PerformanceObserver { constructor() {} observe() {} disconnect() {} static get supportedEntryTypes() { return []; } };

function viewport() { return H('viewport') || [1024, 700, 0]; }
function scrollY() { return viewport()[2]; }
function evalMedia(q) {
  q = String(q).toLowerCase().trim();
  if (!q || q === 'all' || q === 'screen') return true;
  if (q.startsWith('print')) return false;
  const [w, h] = viewport();
  return q.split(',').some((part) => part.split(/\s+and\s+/).every((c) => {
    c = c.trim().replace(/^only\s+/, '');
    if (c === 'screen' || c === 'all') return true;
    if (c === 'print' || c.startsWith('not ')) return c.startsWith('not ') && c.includes('print');
    const m = /^\(\s*([a-z-]+)\s*(?::\s*([^)]+))?\)$/.exec(c);
    if (!m) return false;
    const v = (m[2] || '').trim();
    const px = parseFloat(v) * (v.endsWith('em') || v.endsWith('rem') ? 16 : 1);
    switch (m[1]) {
      case 'min-width': return w >= px;
      case 'max-width': return w <= px;
      case 'min-height': return h >= px;
      case 'max-height': return h <= px;
      case 'prefers-color-scheme': return v === 'light';
      case 'prefers-reduced-motion': return v === 'no-preference';
      case 'orientation': return v === (w >= h ? 'landscape' : 'portrait');
      case 'hover': case 'any-hover': return v === 'hover' || !v;
      case 'pointer': case 'any-pointer': return v === 'fine' || !v;
      case 'display-mode': return v === 'browser';
      default: return false;
    }
  }));
}
G.matchMedia = (q) => {
  const mql = new EventTarget();
  mql.media = String(q);
  mql.matches = evalMedia(q);
  mql.onchange = null;
  mql.addListener = (fn) => mql.addEventListener('change', fn);
  mql.removeListener = (fn) => mql.removeEventListener('change', fn);
  return mql;
};
G.getComputedStyle = (el, pseudo) => {
  if (!el || el.__id === undefined) throw new TypeError('getComputedStyle: no es un Element');
  const t = { getPropertyValue: (p) => pseudo ? '' : str(H('computed', el.__id, camelToKebab(p))), getPropertyPriority: () => '' };
  return new Proxy(t, {
    get(o, p) { if (typeof p === 'symbol') return undefined; if (p in o) return o[p]; if (p === 'length') return 0; return pseudo ? '' : str(H('computed', el.__id, camelToKebab(p))); },
  });
};
G.CSS = { supports: () => false, escape: (s) => String(s).replace(/([^a-zA-Z0-9_ -￿-])/g, '\\$1') };
G.getSelection = () => ({ rangeCount: 0, isCollapsed: true, toString: () => '', removeAllRanges() {}, addRange() {}, getRangeAt: () => document.createRange(), collapse() {}, selectAllChildren() {} });
G.customElements = (() => {
  const reg = new Map();
  return {
    define(name, cls) { reg.set(name, cls); },
    get: (n) => reg.get(n),
    whenDefined: (n) => reg.has(n) ? Promise.resolve(reg.get(n)) : new Promise(() => {}),
    upgrade() {},
  };
})();
G.Image = function Image(w, h) { const i = document.createElement('img'); if (w) i.setAttribute('width', w); if (h) i.setAttribute('height', h); return i; };
G.Option = function Option(text, value) { const o = document.createElement('option'); o.textContent = text || ''; if (value !== undefined) o.setAttribute('value', value); return o; };
G.Audio = function Audio(src) { const a = document.createElement('audio'); if (src) a.setAttribute('src', src); return a; };
G.DOMParser = class DOMParser { parseFromString(s) { const f = document.createElement('div'); f.innerHTML = s; return { body: f, documentElement: f, querySelector: (q) => f.querySelector(q), querySelectorAll: (q) => f.querySelectorAll(q), getElementById: (i) => f.querySelector('#' + i), getElementsByTagName: (t) => f.querySelectorAll(t), title: '' }; } };
G.XMLSerializer = class XMLSerializer { serializeToString(n) { return n.outerHTML || n.textContent || ''; } };

// ───────────────────────── window ─────────────────────────
Object.setPrototypeOf(G, EventTarget.prototype);
G.window = G; G.self = G; G.top = G; G.parent = G; G.frames = G; G.globalThis = G;
G.opener = null; G.frameElement = null; G.closed = false; G.name = '';
G.length = 0;
G.origin = curUrl.origin;
G.isSecureContext = curUrl.protocol === 'https:';
G.devicePixelRatio = 1;
G.screen = { width: 1920, height: 1080, availWidth: 1920, availHeight: 1040, colorDepth: 24, pixelDepth: 24, orientation: { type: 'landscape-primary', angle: 0, addEventListener() {} } };
G.visualViewport = { get width() { return viewport()[0]; }, get height() { return viewport()[1]; }, scale: 1, offsetLeft: 0, offsetTop: 0, addEventListener() {}, removeEventListener() {} };
defineGetters(G, {
  innerWidth: () => viewport()[0],
  innerHeight: () => viewport()[1],
  outerWidth: () => viewport()[0],
  outerHeight: () => viewport()[1] + 80,
  scrollX: () => 0,
  scrollY: () => scrollY(),
  pageXOffset: () => 0,
  pageYOffset: () => scrollY(),
  screenX: () => 0,
  screenY: () => 0,
});
G.scrollTo = (x, y) => { if (x && typeof x === 'object') y = x.top; if (y !== undefined) H('scrollTo', String(Number(y) || 0)); };
G.scroll = G.scrollTo;
G.scrollBy = (x, y) => { if (x && typeof x === 'object') y = x.top; H('scrollTo', String(scrollY() + (Number(y) || 0))); };
G.alert = (m) => { H('alert', str(m)); };
G.confirm = (m) => { H('alert', str(m)); return true; };
G.prompt = () => null;
G.print = () => {};
G.focus = () => {};
G.blur = () => {};
G.close = () => {};
G.stop = () => {};
G.open = (url) => { if (url) H('navigate', str(url)); return null; };
G.postMessage = (data) => { setTimeout(() => invoke(G, new MessageEvent('message', { data, origin: G.origin, source: G }), undefined), 0); };
G.getMatchedCSSRules = () => [];
G.dataLayer = G.dataLayer || [];
G.gtag = G.gtag || function () {};

// ───────────────────────── dates in Spanish (no Intl in QuickJS) ─────────────────────────
const DIAS = ['domingo', 'lunes', 'martes', 'miércoles', 'jueves', 'viernes', 'sábado'];
const MESES = ['enero', 'febrero', 'marzo', 'abril', 'mayo', 'junio', 'julio', 'agosto', 'septiembre', 'octubre', 'noviembre', 'diciembre'];
const p2 = (n) => String(n).padStart(2, '0');
function fmtDate(d, o) {
  if (isNaN(d.getTime())) return 'Invalid Date';
  o = o || {};
  const parts = [];
  if (o.dateStyle === 'full') o = { weekday: 'long', day: 'numeric', month: 'long', year: 'numeric' };
  else if (o.dateStyle === 'long') o = { day: 'numeric', month: 'long', year: 'numeric' };
  if (o.month === 'long' || o.month === 'short') {
    let m = MESES[d.getMonth()];
    if (o.month === 'short') m = m.slice(0, 3);
    let s = (o.day ? d.getDate() + ' de ' : '') + m + (o.year ? ' de ' + d.getFullYear() : '');
    if (o.weekday) s = (o.weekday === 'short' ? DIAS[d.getDay()].slice(0, 3) : DIAS[d.getDay()]) + ', ' + s;
    parts.push(s);
  } else if (o.weekday && !o.day && !o.month && !o.year) {
    parts.push(o.weekday === 'short' ? DIAS[d.getDay()].slice(0, 3) : DIAS[d.getDay()]);
  } else {
    const dd = o.day === '2-digit' ? p2(d.getDate()) : d.getDate();
    const mm = o.month === '2-digit' ? p2(d.getMonth() + 1) : d.getMonth() + 1;
    parts.push((o.year === undefined && (o.day || o.month)) ? dd + '/' + mm : dd + '/' + mm + '/' + d.getFullYear());
  }
  return parts.join(' ');
}
function fmtTime(d, o) {
  if (isNaN(d.getTime())) return 'Invalid Date';
  o = o || {};
  const withSec = o.second !== undefined || (o.hour === undefined && o.minute === undefined && o.timeStyle !== 'short');
  return d.getHours() + ':' + p2(d.getMinutes()) + (withSec ? ':' + p2(d.getSeconds()) : '');
}
Date.prototype.toLocaleDateString = function (_l, o) { return fmtDate(this, o); };
Date.prototype.toLocaleTimeString = function (_l, o) { return fmtTime(this, o); };
Date.prototype.toLocaleString = function (_l, o) {
  if (o && (o.hour || o.minute) && !(o.day || o.month || o.year || o.weekday)) return fmtTime(this, o);
  if (o && (o.day || o.month || o.year || o.weekday) && !(o.hour || o.minute)) return fmtDate(this, o);
  return fmtDate(this, o) + ', ' + fmtTime(this, o);
};

// ───────────────────────── hooks used by Orbit (Rust) ─────────────────────────
const fired = new WeakSet();
G.__orbyt = {
  // DOMContentLoaded / load: fires listeners not run yet (scripts may add more later).
  ready() {
    readyState = 'interactive';
    const fire = (target, type) => {
      const list = target.__ls && target.__ls.get(type);
      const ev = new Event(type);
      ev.target = target === G ? document : target;
      if (list) for (const l of list.slice()) {
        if (fired.has(l)) continue;
        fired.add(l);
        try { typeof l.fn === 'function' ? l.fn.call(target, ev) : l.fn.handleEvent(ev); } catch (e) { reportError(e); }
      }
      const h = target['on' + type];
      if (typeof h === 'function' && !fired.has(h)) { fired.add(h); try { h.call(target, ev); } catch (e) { reportError(e); } }
    };
    fire(document, 'DOMContentLoaded');
    fire(G, 'DOMContentLoaded');
    readyState = 'complete';
    fire(document, 'readystatechange');
    fire(G, 'load');
    fire(G, 'pageshow');
  },
  dispatch(chain, type, extra) {
    const path = chain.map(wrap).filter(Boolean);
    if (!path.length) return false;
    path.push(document, G);
    let ev;
    if (/^key/.test(type)) ev = new KeyboardEvent(type, Object.assign({ bubbles: true, cancelable: true }, extra));
    else if (/^(mouse|pointer)(enter|leave)$/.test(type)) ev = new (type.startsWith('pointer') ? PointerEvent : MouseEvent)(type, Object.assign({}, extra, { bubbles: false, cancelable: false }));
    else if (/^(click|dblclick|mouse|pointer|contextmenu)/.test(type)) ev = new (type.startsWith('pointer') ? PointerEvent : MouseEvent)(type, Object.assign({ bubbles: true, cancelable: true }, extra));
    else if (type === 'input') ev = new InputEvent(type, { bubbles: true });
    else if (type === 'submit') ev = new SubmitEvent(type, { bubbles: true, cancelable: true });
    else if (type === 'focus' || type === 'blur') ev = new FocusEvent(type, {});
    else ev = new Event(type, { bubbles: type !== 'scroll' && type !== 'load', cancelable: true });
    for (const k of Object.keys(extra || {})) { try { ev[k] = extra[k]; } catch (e) {} }
    ev.isTrusted = true;
    return runEvent(ev, path);
  },
  runTimers() {
    const now = performance.now();
    const due = [];
    for (const [id, t] of timers) if (t.due <= now) due.push([id, t]);
    if (!due.length) return false;
    due.sort((a, b) => a[1].due - b[1].due || a[0] - b[0]);
    for (const [id, t] of due) {
      if (!timers.has(id)) continue;
      if (t.repeat) t.due = now + t.ms; else timers.delete(id);
      try {
        if (typeof t.fn === 'function') { if (t.raf) t.fn(now); else t.fn.apply(G, t.args); }
        else if (typeof t.fn === 'string') (0, eval)(t.fn);
      } catch (e) { reportError(e); }
    }
    syncTimers();
    return true;
  },
};
Object.defineProperty(G, '__orbyt', { enumerable: false });
})();
