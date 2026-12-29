//! AML interpreter: the small programs a computer's firmware brings in its ACPI tables. They
//! say, on each machine in its own way, how to read the battery, where the touchpad hangs or
//! what a brightness key does (ACPI specification, chapter 20).
//!
//! No hardware here: everything goes through `Hw`, so it can be tried on any computer with the
//! tables of another.

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

type Seg = [u8; 4];
pub type Node = usize;
pub const ROOT: Node = 0;

/// What the programs touch.
pub trait Hw {
    fn mem_read(&mut self, at: u64, bytes: u8) -> u64;
    fn mem_write(&mut self, at: u64, bytes: u8, v: u64);
    fn io_read(&mut self, port: u16, bytes: u8) -> u32;
    fn io_write(&mut self, port: u16, bytes: u8, v: u32);
    fn pci_read(&mut self, bus: u8, dev: u8, func: u8, at: u16, bytes: u8) -> u32;
    fn pci_write(&mut self, bus: u8, dev: u8, func: u8, at: u16, bytes: u8, v: u32);
    fn ec_read(&mut self, at: u8) -> u8;
    fn ec_write(&mut self, at: u8, v: u8);
    fn cmos_read(&mut self, at: u8) -> u8;
    fn sleep_us(&mut self, us: u64);
    fn now_us(&mut self) -> u64;
}

type Shared<T> = Rc<RefCell<T>>;
fn shared<T>(t: T) -> Shared<T> {
    Rc::new(RefCell::new(t))
}

#[derive(Clone, Debug)]
pub enum Val {
    None,
    Int(u64),
    Str(String),
    Buf(Shared<Vec<u8>>),
    Pkg(Shared<Vec<Val>>),
    Ref(Place),
    /// A name inside a package, looked up when it is used.
    Name(Node, Rc<Path>),
}

/// Something that can be stored into.
#[derive(Clone, Debug)]
pub enum Place {
    Node(Node),
    Cell(Shared<Val>),
    Elem(Shared<Vec<Val>>, usize),
    Byte(Shared<Vec<u8>>, usize),
    Nowhere,
}

#[derive(Clone, Debug, Default)]
pub struct Path {
    root: bool,
    up: u8,
    segs: Vec<Seg>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Scope,
    Device,
    Processor,
    Power,
    Thermal,
}

#[derive(Clone, Copy, PartialEq)]
struct Shape {
    /// In bits.
    at: u32,
    bits: u32,
    access: u8,
    update: u8,
}

#[derive(Clone)]
enum Obj {
    Plain(Kind),
    Val(Val),
    Method { code: Rc<[u8]>, from: usize, to: usize, args: u8 },
    Osi,
    Region { space: u8, base: u64, len: u64 },
    Field { region: Node, bank: Option<(Node, u64)>, shape: Shape },
    Index { index: Node, data: Node, shape: Shape },
    BufField { buf: Shared<Vec<u8>>, at: u32, bits: u32 },
    Mutex,
    Event,
    Alias(Node),
}

struct Entry {
    name: Seg,
    parent: Node,
    children: BTreeMap<Seg, Node>,
    obj: Obj,
}

/// Why something stopped.
#[derive(Debug)]
pub enum Stop {
    Error(&'static str),
    Break,
    Continue,
    Return(Val),
}
type Res<T = Val> = Result<T, Stop>;
fn bad<T>(why: &'static str) -> Res<T> {
    Err(Stop::Error(why))
}

struct Frame {
    code: Rc<[u8]>,
    pc: usize,
    end: usize,
    scope: Node,
    locals: [Shared<Val>; 8],
    args: [Shared<Val>; 7],
}

impl Frame {
    fn new(code: Rc<[u8]>, pc: usize, end: usize, scope: Node) -> Self {
        let cell = |_| shared(Val::None);
        Self { code, pc, end, scope, locals: core::array::from_fn(cell), args: core::array::from_fn(cell) }
    }
    fn peek(&self) -> u8 {
        if self.pc < self.end { self.code[self.pc] } else { 0 }
    }
    fn byte(&mut self) -> Res<u8> {
        if self.pc >= self.end {
            return bad("se acaba el código");
        }
        self.pc += 1;
        Ok(self.code[self.pc - 1])
    }
    fn number(&mut self, n: usize) -> Res<u64> {
        let mut v = 0;
        for i in 0..n {
            v |= (self.byte()? as u64) << (8 * i);
        }
        Ok(v)
    }
    /// Where the thing that starts here with its length ends.
    fn length(&mut self) -> Res<usize> {
        let from = self.pc;
        let n = self.plain_length()?;
        let end = from + n as usize;
        if end > self.end || end < self.pc { bad("longitud imposible") } else { Ok(end) }
    }
    fn plain_length(&mut self) -> Res<u32> {
        let lead = self.byte()? as u32;
        let more = lead >> 6;
        let mut n = if more == 0 { lead & 0x3F } else { lead & 0xF };
        for i in 0..more {
            n |= (self.byte()? as u32) << (4 + 8 * i);
        }
        Ok(n)
    }
    fn seg(&mut self) -> Res<Seg> {
        Ok([self.byte()?, self.byte()?, self.byte()?, self.byte()?])
    }
    fn path(&mut self) -> Res<Path> {
        let mut p = Path::default();
        while matches!(self.peek(), b'\\' | b'^') {
            if self.byte()? == b'\\' {
                p.root = true;
            } else {
                p.up += 1;
            }
        }
        let n = match self.peek() {
            0 => {
                self.byte()?;
                0
            }
            0x2E => {
                self.byte()?;
                2
            }
            0x2F => {
                self.byte()?;
                self.byte()?
            }
            _ => 1,
        };
        for _ in 0..n {
            let s = self.seg()?;
            if !name_start(s[0]) {
                return bad("nombre imposible");
            }
            p.segs.push(s);
        }
        Ok(p)
    }
}

fn name_start(b: u8) -> bool {
    b.is_ascii_uppercase() || b == b'_'
}

pub struct Machine<H: Hw> {
    pub hw: H,
    nodes: Vec<Entry>,
    /// Integers of 32 bits, on old tables.
    narrow: bool,
    /// Steps left and time limit of what is running, and how deep it is.
    steps: u32,
    until: u64,
    depth: u32,
    calls: u32,
    /// `Notify`: who and what.
    pub notes: Vec<(Node, u64)>,
    /// What went wrong while loading, for the log.
    pub errors: u32,
    pub last_error: Option<&'static str>,
    /// The last name looked for in vain.
    pub missing: String,
}

const MAX_DEPTH: u32 = 160;
const MAX_CALLS: u32 = 24;

impl<H: Hw> Machine<H> {
    pub fn new(hw: H) -> Self {
        let mut m = Self {
            hw,
            nodes: alloc::vec![Entry { name: *b"\\___", parent: 0, children: BTreeMap::new(), obj: Obj::Plain(Kind::Scope) }],
            narrow: false,
            steps: 0,
            until: 0,
            depth: 0,
            calls: 0,
            notes: Vec::new(),
            errors: 0,
            last_error: None,
            missing: String::new(),
        };
        for s in [b"_GPE", b"_PR_", b"_SB_", b"_SI_", b"_TZ_"] {
            m.add(ROOT, *s, Obj::Plain(Kind::Scope));
        }
        m.add(ROOT, *b"_GL_", Obj::Mutex);
        m.add(ROOT, *b"_OSI", Obj::Osi);
        m.add(ROOT, *b"_REV", Obj::Val(Val::Int(2)));
        m.add(ROOT, *b"_OS_", Obj::Val(Val::Str(String::from("Microsoft Windows NT"))));
        m
    }

    fn arm(&mut self) {
        self.steps = 3_000_000;
        self.until = self.hw.now_us() + 4_000_000;
        (self.depth, self.calls) = (0, 0);
    }

    /// Takes in a table (with its header). The first one has to be the DSDT.
    pub fn load(&mut self, table: &[u8]) {
        if table.len() < 36 {
            return;
        }
        if table.starts_with(b"DSDT") {
            self.narrow = table[8] < 2;
        }
        let code: Rc<[u8]> = Rc::from(&table[36..]);
        let end = code.len();
        self.arm();
        let mut f = Frame::new(code, 0, end, ROOT);
        self.definitions(&mut f, end);
    }

    /// Runs a list of definitions. What fails is left out, not the whole table.
    fn definitions(&mut self, f: &mut Frame, end: usize) {
        while f.pc < end {
            let depth = self.depth;
            match self.term(f) {
                Ok(_) => {}
                Err(Stop::Error(e)) => {
                    self.errors += 1;
                    self.last_error = Some(e);
                    self.depth = depth;
                    break;
                }
                Err(_) => break,
            }
        }
        f.pc = end;
    }

    // ---- names ----

    fn add(&mut self, parent: Node, name: Seg, obj: Obj) -> Node {
        if let Some(&n) = self.nodes[parent].children.get(&name) {
            // The same device described in two places is one.
            if !matches!(obj, Obj::Plain(Kind::Scope)) {
                self.nodes[n].obj = obj;
            }
            return n;
        }
        let n = self.nodes.len();
        self.nodes.push(Entry { name, parent, children: BTreeMap::new(), obj });
        self.nodes[parent].children.insert(name, n);
        n
    }

    fn lookup(&self, scope: Node, p: &Path) -> Option<Node> {
        let mut at = if p.root { ROOT } else { scope };
        for _ in 0..p.up {
            at = self.nodes[at].parent;
        }
        if !p.root && p.up == 0 && p.segs.len() == 1 {
            loop {
                if let Some(&n) = self.nodes[at].children.get(&p.segs[0]) {
                    return Some(self.real(n));
                }
                if at == ROOT {
                    return None;
                }
                at = self.nodes[at].parent;
            }
        }
        for s in &p.segs {
            at = self.real(*self.nodes[at].children.get(s)?);
        }
        Some(at)
    }

    fn must(&mut self, scope: Node, p: &Path) -> Res<Node> {
        if let Some(n) = self.lookup(scope, p) {
            return Ok(n);
        }
        let l: Vec<&str> = p.segs.iter().map(|s| core::str::from_utf8(s).unwrap_or("????")).collect();
        self.missing = l.join(".");
        bad("un nombre que no existe")
    }

    fn real(&self, mut n: Node) -> Node {
        for _ in 0..8 {
            match self.nodes[n].obj {
                Obj::Alias(m) => n = m,
                _ => break,
            }
        }
        n
    }

    /// Creates what a definition names.
    fn define(&mut self, scope: Node, p: &Path, obj: Obj) -> Res<Node> {
        let Some((last, dir)) = p.segs.split_last() else { return bad("definición sin nombre") };
        let dir = Path { root: p.root, up: p.up, segs: dir.to_vec() };
        // `lookup` climbs for a single name; here it has to be exactly there.
        let mut at = if dir.root { ROOT } else { scope };
        for _ in 0..dir.up {
            at = self.nodes[at].parent;
        }
        for s in &dir.segs {
            match self.nodes[at].children.get(s) {
                Some(&n) => at = self.real(n),
                None => return bad("definición en un sitio que no existe"),
            }
        }
        Ok(self.add(at, *last, obj))
    }

    pub fn child(&self, n: Node, name: &str) -> Option<Node> {
        let s: Seg = name.as_bytes().try_into().ok()?;
        self.nodes[n].children.get(&s).map(|&n| self.real(n))
    }
    pub fn parent(&self, n: Node) -> Node {
        self.nodes[n].parent
    }
    pub fn name(&self, n: Node) -> String {
        if n == ROOT {
            return String::from("\\");
        }
        let mut parts = Vec::new();
        let mut at = n;
        while at != ROOT {
            parts.push(self.nodes[at].name);
            at = self.nodes[at].parent;
        }
        let mut s = String::from("\\");
        for (i, p) in parts.iter().rev().enumerate() {
            if i > 0 {
                s.push('.');
            }
            s.push_str(core::str::from_utf8(p).unwrap_or("????").trim_end_matches('_'));
        }
        s
    }
    pub fn len(&self) -> usize {
        self.nodes.len()
    }
    pub fn devices(&self) -> Vec<Node> {
        (0..self.nodes.len()).filter(|&n| matches!(self.nodes[n].obj, Obj::Plain(Kind::Device))).collect()
    }
    /// A path as written in resources: `\_SB.PC00.I2C0`.
    pub fn find(&self, scope: Node, path: &str) -> Option<Node> {
        let mut p = Path::default();
        let mut s = path;
        while let Some(r) = s.strip_prefix('\\').or_else(|| s.strip_prefix('^')) {
            if s.starts_with('\\') {
                p.root = true;
            } else {
                p.up += 1;
            }
            s = r;
        }
        for part in s.split('.').filter(|x| !x.is_empty()) {
            let mut seg = *b"____";
            if part.len() > 4 {
                return None;
            }
            seg[..part.len()].copy_from_slice(part.as_bytes());
            p.segs.push(seg);
        }
        self.lookup(scope, &p)
    }

    // ---- from outside ----

    /// Value of an object, running it if it is a method.
    pub fn eval(&mut self, n: Node, args: &[Val]) -> Result<Val, &'static str> {
        self.arm();
        let r = match self.nodes[n].obj {
            Obj::Method { .. } | Obj::Osi => self.call(n, args.to_vec()),
            _ => self.read(n),
        };
        match r {
            Ok(v) => Ok(v),
            Err(Stop::Error(e)) => Err(e),
            Err(_) => Err("código fuera de sitio"),
        }
    }
    pub fn eval_in(&mut self, n: Node, name: &str, args: &[Val]) -> Option<Val> {
        let m = self.child(n, name)?;
        self.eval(m, args).map_err(|e| self.last_error = Some(e)).ok()
    }
    pub fn int_in(&mut self, n: Node, name: &str) -> Option<u64> {
        let v = self.eval_in(n, name, &[])?;
        self.int(&v).ok()
    }

    /// `_STA`: 0xF if it does not say.
    pub fn status(&mut self, n: Node) -> u64 {
        if self.child(n, "_STA").is_none() { 0xF } else { self.int_in(n, "_STA").unwrap_or(0) }
    }

    /// Whether `_HID` or `_CID` is one of these ("PNP0C50").
    pub fn is(&mut self, n: Node, ids: &[&str]) -> bool {
        for k in ["_HID", "_CID"] {
            let Some(v) = self.eval_in(n, k, &[]) else { continue };
            let list = match &v {
                Val::Pkg(p) => p.borrow().clone(),
                _ => alloc::vec![v],
            };
            for v in list {
                let same = match &v {
                    Val::Str(s) => ids.contains(&s.as_str()),
                    Val::Int(i) => ids.iter().any(|x| eisa(x) == Some(*i as u32)),
                    _ => false,
                };
                if same {
                    return true;
                }
            }
        }
        false
    }

    /// Arguments for `eval`.
    pub fn buffer(b: &[u8]) -> Val {
        Val::Buf(shared(b.to_vec()))
    }
    pub fn empty_package() -> Val {
        Val::Pkg(shared(Vec::new()))
    }

    pub fn bytes(v: &Val) -> Option<Vec<u8>> {
        match v {
            Val::Buf(b) => Some(b.borrow().clone()),
            _ => None,
        }
    }
    /// The numbers of a package.
    pub fn numbers(&mut self, v: &Val) -> Option<Vec<u64>> {
        let Val::Pkg(p) = v else { return None };
        let list = p.borrow().clone();
        Some(list.iter().map(|v| self.settle(v.clone()).and_then(|v| self.int(&v)).unwrap_or(u64::MAX)).collect())
    }
    /// The devices or resources a package names.
    pub fn targets(&self, v: &Val) -> Vec<Node> {
        let Val::Pkg(p) = v else { return Vec::new() };
        p.borrow()
            .iter()
            .filter_map(|v| match v {
                Val::Name(s, p) => self.lookup(*s, p),
                Val::Ref(Place::Node(n)) => Some(*n),
                _ => None,
            })
            .collect()
    }

    /// Bus, device and function of a PCI device.
    pub fn pci_place(&mut self, mut n: Node) -> Option<(u8, u8, u8)> {
        // Up to the first that has an address.
        while self.child(n, "_ADR").is_none() {
            if n == ROOT {
                return None;
            }
            n = self.nodes[n].parent;
        }
        let mut chain = Vec::new();
        let mut at = n;
        let mut bus = 0;
        while at != ROOT {
            if self.is(at, &["PNP0A03", "PNP0A08"]) {
                bus = self.int_in(at, "_BBN").unwrap_or(0) as u8;
                break;
            }
            if let Some(a) = self.int_in(at, "_ADR") {
                chain.push(((a >> 16) as u8 & 0x1F, a as u8 & 7));
            }
            at = self.nodes[at].parent;
        }
        // The host bridge itself is device 0.
        let (dev, func) = chain.first().copied().unwrap_or((0, 0));
        for &(d, f) in chain.iter().skip(1).rev() {
            // What hangs from a bridge is on its second bus.
            let next = self.hw.pci_read(bus, d, f, 0x19, 1) as u8;
            if next == 0 || next == 0xFF {
                return None;
            }
            bus = next;
        }
        Some((bus, dev, func))
    }

    // ---- values ----

    fn cut(&self, v: u64) -> u64 {
        if self.narrow { v & 0xFFFF_FFFF } else { v }
    }
    fn width(&self) -> usize {
        if self.narrow { 4 } else { 8 }
    }

    fn int(&mut self, v: &Val) -> Res<u64> {
        let v = match v {
            Val::Int(i) => *i,
            Val::Str(s) => {
                let s = s.trim_start_matches("0x");
                let n = s.bytes().take_while(|b| b.is_ascii_hexdigit()).count().min(16);
                u64::from_str_radix(&s[..n], 16).unwrap_or(0)
            }
            Val::Buf(b) => b.borrow().iter().take(self.width()).enumerate().fold(0, |a, (i, b)| a | (*b as u64) << (8 * i)),
            Val::Ref(_) | Val::Name(..) => {
                let x = self.follow(v.clone())?;
                return if matches!(x, Val::Ref(_) | Val::Name(..)) { bad("no es un número") } else { self.int(&x) };
            }
            Val::None => 0,
            Val::Pkg(_) => return bad("no es un número"),
        };
        Ok(self.cut(v))
    }

    fn to_buf(&self, v: &Val) -> Vec<u8> {
        match v {
            Val::Buf(b) => b.borrow().clone(),
            Val::Str(s) => {
                let mut b = s.as_bytes().to_vec();
                b.push(0);
                b
            }
            Val::Int(i) => i.to_le_bytes()[..self.width()].to_vec(),
            _ => Vec::new(),
        }
    }

    fn to_str(&self, v: &Val) -> String {
        match v {
            Val::Str(s) => s.clone(),
            Val::Int(i) if self.narrow => alloc::format!("{:08X}", i),
            Val::Int(i) => alloc::format!("{:016X}", i),
            Val::Buf(b) => {
                let l: Vec<String> = b.borrow().iter().map(|x| alloc::format!("{:02X}", x)).collect();
                l.join(" ")
            }
            _ => String::new(),
        }
    }

    /// A name in a package becomes what it names.
    fn settle(&mut self, v: Val) -> Res {
        let Val::Name(scope, p) = &v else { return Ok(v) };
        let n = self.must(*scope, p)?;
        match self.nodes[n].obj {
            Obj::Val(_) | Obj::Field { .. } | Obj::Index { .. } | Obj::BufField { .. } => self.read(n),
            _ => Ok(Val::Ref(Place::Node(n))),
        }
    }

    fn follow(&mut self, v: Val) -> Res {
        match v {
            Val::Ref(p) => self.get(&p),
            Val::Name(..) => self.settle(v),
            v => Ok(v),
        }
    }

    fn get(&mut self, p: &Place) -> Res {
        match p {
            Place::Node(n) => self.read(*n),
            Place::Cell(c) => Ok(c.borrow().clone()),
            Place::Elem(p, i) => {
                let v = p.borrow().get(*i).cloned();
                match v {
                    Some(v) => self.settle(v),
                    None => bad("fuera del paquete"),
                }
            }
            Place::Byte(b, i) => b.borrow().get(*i).map_or_else(|| bad("fuera de la memoria"), |v| Ok(Val::Int(*v as u64))),
            Place::Nowhere => Ok(Val::None),
        }
    }

    /// The value of a named object (not running methods).
    fn read(&mut self, n: Node) -> Res {
        let Some(e) = self.nodes.get(n) else { return bad("ya no existe") };
        match e.obj.clone() {
            Obj::Val(v) => Ok(v),
            Obj::Field { shape, .. } | Obj::Index { shape, .. } => {
                let bits = shape.bits;
                let data = self.read_bits(n, shape)?;
                Ok(self.from_bits(data, bits))
            }
            Obj::BufField { buf, at, bits } => {
                let data = take_bits(&buf.borrow(), at, bits);
                Ok(self.from_bits(data, bits))
            }
            _ => Ok(Val::Ref(Place::Node(n))),
        }
    }

    fn from_bits(&self, data: Vec<u8>, bits: u32) -> Val {
        if bits as usize <= self.width() * 8 {
            Val::Int(data.iter().take(8).enumerate().fold(0, |a, (i, b)| a | (*b as u64) << (8 * i)))
        } else {
            Val::Buf(shared(data))
        }
    }

    fn put(&mut self, p: &Place, v: Val) -> Res<()> {
        match p {
            Place::Nowhere => {}
            Place::Cell(c) => {
                // An argument that is a reference: what it refers to is written.
                let r = match &*c.borrow() {
                    Val::Ref(r) => Some(r.clone()),
                    _ => None,
                };
                match r {
                    // (`target` has emptied the locals, which are replaced instead.)
                    Some(r) if !matches!(v, Val::Ref(_)) => return self.put(&r, v),
                    _ => *c.borrow_mut() = copy(v),
                }
            }
            Place::Elem(p, i) => {
                let mut p = p.borrow_mut();
                match p.get_mut(*i) {
                    Some(x) => *x = copy(v),
                    None => return bad("fuera del paquete"),
                }
            }
            Place::Byte(b, i) => {
                let n = self.int(&v)? as u8;
                match b.borrow_mut().get_mut(*i) {
                    Some(x) => *x = n,
                    None => return bad("fuera de la memoria"),
                }
            }
            Place::Node(n) => return self.write(*n, v),
        }
        Ok(())
    }

    fn write(&mut self, n: Node, v: Val) -> Res<()> {
        let Some(e) = self.nodes.get(n) else { return bad("ya no existe") };
        match e.obj.clone() {
            Obj::Val(old) => {
                // It keeps the kind it had.
                let new = match old {
                    Val::Int(_) => Val::Int(self.int(&v)?),
                    Val::Str(_) => Val::Str(self.to_str(&v)),
                    Val::Buf(b) if !matches!(v, Val::Pkg(_) | Val::Ref(_)) => {
                        let mut d = self.to_buf(&v);
                        let mut b = b.borrow_mut();
                        if !b.is_empty() {
                            d.resize(b.len(), 0);
                        }
                        *b = d;
                        return Ok(());
                    }
                    _ => copy(v),
                };
                self.nodes[n].obj = Obj::Val(new);
            }
            Obj::Field { shape, .. } | Obj::Index { shape, .. } => {
                let d = self.to_buf(&v);
                self.write_bits(n, shape, &d)?;
            }
            Obj::BufField { buf, at, bits } => {
                let d = self.to_buf(&v);
                put_bits(&mut buf.borrow_mut(), at, bits, &d);
            }
            _ => return bad("ahí no se puede guardar"),
        }
        Ok(())
    }

    // ---- fields: bits of memory, ports, or the keyboard controller ----

    fn read_bits(&mut self, n: Node, s: Shape) -> Res<Vec<u8>> {
        let step = self.step(n, s);
        let mut all = Vec::new();
        let first = s.at / step * step;
        let mut at = first;
        while at < s.at + s.bits {
            let v = self.unit(n, at / 8, step as u8 / 8, None)?;
            all.extend_from_slice(&v.to_le_bytes()[..step as usize / 8]);
            at += step;
        }
        Ok(take_bits(&all, s.at - first, s.bits))
    }

    fn write_bits(&mut self, n: Node, s: Shape, d: &[u8]) -> Res<()> {
        let step = self.step(n, s);
        let mut at = s.at / step * step;
        while at < s.at + s.bits {
            let from = at.max(s.at);
            let to = (at + step).min(s.at + s.bits);
            let new = take_bits(d, from - s.at, to - from);
            let whole = to - from == step;
            let mut unit = match s.update {
                _ if whole => alloc::vec![0; 8],
                0 => self.unit(n, at / 8, step as u8 / 8, None)?.to_le_bytes().to_vec(),
                1 => alloc::vec![0xFF; 8],
                _ => alloc::vec![0; 8],
            };
            put_bits(&mut unit, from - at, to - from, &new);
            let v = u64::from_le_bytes(unit.try_into().unwrap_or([0; 8]));
            self.unit(n, at / 8, step as u8 / 8, Some(v))?;
            at += step;
        }
        Ok(())
    }

    /// How many bits are read at a time.
    fn step(&self, n: Node, s: Shape) -> u32 {
        let space = match self.nodes[n].obj {
            Obj::Field { region, .. } => match self.nodes[region].obj {
                Obj::Region { space, .. } => space,
                _ => 0,
            },
            _ => 1,
        };
        match s.access {
            1 => 8,
            _ if space == 3 || space == 5 => 8,
            2 => 16,
            3 => 32,
            4 if space == 0 => 64,
            4 => 32,
            // Any: the smallest that takes it whole.
            _ => {
                let fits = |w: u32| s.at / w == (s.at + s.bits - 1) / w;
                [8, 16, 32].into_iter().find(|&w| fits(w)).unwrap_or(if space == 0 { 32 } else { 8 })
            }
        }
    }

    /// Reads one piece, or writes it.
    fn unit(&mut self, n: Node, at: u32, bytes: u8, new: Option<u64>) -> Res<u64> {
        match self.nodes[n].obj.clone() {
            Obj::Index { index, data, .. } => {
                self.write(index, Val::Int(at as u64))?;
                match new {
                    Some(v) => self.write(data, Val::Int(v)).map(|_| 0),
                    None => {
                        let v = self.read(data)?;
                        self.int(&v)
                    }
                }
            }
            Obj::Field { region, bank, .. } => {
                if let Some((b, v)) = bank {
                    self.write(b, Val::Int(v))?;
                }
                let Obj::Region { space, base, len } = self.nodes[region].obj else { return bad("campo sin región") };
                if at as u64 + bytes as u64 > len.next_multiple_of(8) {
                    return bad("fuera de la región");
                }
                let a = base.wrapping_add(at as u64);
                let v = new.unwrap_or(0);
                Ok(match (space, new.is_some()) {
                    (0, false) => self.hw.mem_read(a, bytes),
                    (0, true) => {
                        self.hw.mem_write(a, bytes, v);
                        0
                    }
                    (1, false) => self.hw.io_read(a as u16, bytes) as u64,
                    (1, true) => {
                        self.hw.io_write(a as u16, bytes, v as u32);
                        0
                    }
                    (2, w) => {
                        let steps = (self.steps, self.until, self.depth, self.calls);
                        let place = self.pci_place(self.nodes[region].parent);
                        (self.steps, self.until, self.depth, self.calls) = steps;
                        let Some((b, d, f)) = place else { return bad("PCI sin sitio") };
                        if w {
                            self.hw.pci_write(b, d, f, a as u16, bytes, v as u32);
                            0
                        } else {
                            self.hw.pci_read(b, d, f, a as u16, bytes) as u64
                        }
                    }
                    (3, false) => self.hw.ec_read(a as u8) as u64,
                    (3, true) => {
                        self.hw.ec_write(a as u8, v as u8);
                        0
                    }
                    (5, false) => self.hw.cmos_read(a as u8) as u64,
                    // Nothing else is there to be written.
                    _ => 0,
                })
            }
            _ => bad("no es un campo"),
        }
    }

    // ---- running ----

    fn call(&mut self, n: Node, args: Vec<Val>) -> Res {
        let (code, from, to) = match self.nodes[n].obj.clone() {
            Obj::Osi => {
                let s = args.first().map(|v| self.to_str(v)).unwrap_or_default();
                // What Windows says yes to, up to 10 version 2004.
                let yes = s.starts_with("Windows 20") && !matches!(s.as_str(), "Windows 2021" | "Windows 2022") && s.as_str() < "Windows 2021"
                    || matches!(s.as_str(), "Module Device" | "Processor Device" | "3.0 _SCP Extensions" | "Processor Aggregator Device");
                return Ok(Val::Int(if yes { self.cut(u64::MAX) } else { 0 }));
            }
            Obj::Method { code, from, to, .. } => (code, from, to),
            _ => return self.read(n),
        };
        if self.calls >= MAX_CALLS {
            return bad("demasiadas llamadas dentro de otras");
        }
        let mark = self.nodes.len();
        let mut f = Frame::new(code, from, to, n);
        for (i, a) in args.into_iter().enumerate().take(7) {
            f.args[i] = shared(a);
        }
        self.calls += 1;
        let r = self.block(&mut f, to);
        self.calls -= 1;
        // What it created goes with it.
        for i in mark..self.nodes.len() {
            let (p, name) = (self.nodes[i].parent, self.nodes[i].name);
            if p < mark {
                self.nodes[p].children.remove(&name);
            }
        }
        self.nodes.truncate(mark);
        match r {
            Ok(()) => Ok(Val::None),
            Err(Stop::Return(v)) => Ok(v),
            Err(Stop::Error(e)) => Err(Stop::Error(e)),
            Err(_) => bad("salto fuera de un bucle"),
        }
    }

    fn block(&mut self, f: &mut Frame, end: usize) -> Res<()> {
        while f.pc < end {
            self.term(f)?;
        }
        Ok(())
    }

    fn term(&mut self, f: &mut Frame) -> Res {
        if self.steps == 0 || self.steps % 1024 == 0 && self.hw.now_us() > self.until {
            return bad("tarda demasiado");
        }
        self.steps -= 1;
        if self.depth >= MAX_DEPTH {
            return bad("demasiado hondo");
        }
        self.depth += 1;
        let r = self.op(f);
        self.depth -= 1;
        r
    }

    fn arg(&mut self, f: &mut Frame) -> Res {
        let v = self.term(f)?;
        self.settle(v)
    }
    fn num(&mut self, f: &mut Frame) -> Res<u64> {
        let v = self.term(f)?;
        self.int(&v)
    }

    /// Where a result goes.
    fn target(&mut self, f: &mut Frame) -> Res<Place> {
        match f.peek() {
            0 => {
                f.pc += 1;
                Ok(Place::Nowhere)
            }
            b @ 0x60..=0x67 => {
                f.pc += 1;
                let c = &f.locals[b as usize - 0x60];
                // A local is replaced whatever it had.
                if matches!(*c.borrow(), Val::Ref(_)) {
                    *c.borrow_mut() = Val::None;
                }
                Ok(Place::Cell(c.clone()))
            }
            _ => self.super_name(f),
        }
    }

    fn super_name(&mut self, f: &mut Frame) -> Res<Place> {
        let b = f.peek();
        match b {
            0x60..=0x67 => {
                f.pc += 1;
                Ok(Place::Cell(f.locals[b as usize - 0x60].clone()))
            }
            0x68..=0x6E => {
                f.pc += 1;
                Ok(Place::Cell(f.args[b as usize - 0x68].clone()))
            }
            0x5B if f.code.get(f.pc + 1) == Some(&0x31) => {
                f.pc += 2;
                Ok(Place::Nowhere)
            }
            b if name_start(b) || matches!(b, b'\\' | b'^' | 0x2E | 0x2F) => {
                let p = f.path()?;
                Ok(Place::Node(self.must(f.scope, &p)?))
            }
            _ => match self.term(f)? {
                Val::Ref(p) => Ok(p),
                _ => bad("no es un sitio"),
            },
        }
    }

    fn data(&mut self, f: &mut Frame, end: usize) -> Res {
        // Package: how many, and then each of them.
        let n = f.byte()? as usize;
        self.package(f, end, n)
    }

    fn package(&mut self, f: &mut Frame, end: usize, n: usize) -> Res {
        if n > 4096 {
            return bad("paquete demasiado grande");
        }
        let mut v = Vec::with_capacity(n);
        while f.pc < end && v.len() < n {
            let b = f.peek();
            if name_start(b) || matches!(b, b'\\' | b'^' | 0x2E | 0x2F) {
                let p = f.path()?;
                v.push(Val::Name(f.scope, Rc::new(p)));
            } else {
                let x = self.term(f)?;
                v.push(x);
            }
        }
        v.resize(n, Val::None);
        f.pc = end;
        Ok(Val::Pkg(shared(v)))
    }

    fn math(&mut self, f: &mut Frame, op: impl Fn(u64, u64) -> u64) -> Res {
        let (a, b) = (self.num(f)?, self.num(f)?);
        let v = Val::Int(self.cut(op(a, b)));
        self.finish(f, v)
    }
    fn finish(&mut self, f: &mut Frame, v: Val) -> Res {
        let t = self.target(f)?;
        self.put(&t, v.clone())?;
        Ok(v)
    }
    fn compare(&mut self, f: &mut Frame, op: impl Fn(core::cmp::Ordering) -> bool) -> Res {
        let (a, b) = (self.term(f)?, self.term(f)?);
        let (a, b) = (self.follow(a)?, self.follow(b)?);
        let o = match &a {
            Val::Str(s) => s.as_bytes().cmp(self.to_str(&b).as_bytes()),
            Val::Buf(x) => x.borrow().cmp(&self.to_buf(&b)),
            _ => {
                let (a, b) = (self.int(&a)?, self.int(&b)?);
                a.cmp(&b)
            }
        };
        Ok(self.truth(op(o)))
    }
    fn truth(&self, b: bool) -> Val {
        Val::Int(if b { self.cut(u64::MAX) } else { 0 })
    }

    /// `CreateWordField` and family: a name for some bits of a buffer.
    fn buffer_field(&mut self, f: &mut Frame, bits: Option<u32>, in_bits: bool) -> Res {
        let v = self.term(f)?;
        let v = self.follow(v)?;
        let Val::Buf(buf) = v else { return bad("no es memoria") };
        let i = self.num(f)?;
        let bits = match bits {
            Some(b) => b,
            None => self.num(f)? as u32,
        };
        let at = if in_bits { i } else { i * 8 };
        if at + bits as u64 > buf.borrow().len() as u64 * 8 {
            return bad("fuera de la memoria");
        }
        let p = f.path()?;
        self.define(f.scope, &p, Obj::BufField { buf, at: at as u32, bits })?;
        Ok(Val::None)
    }

    /// The list of names of a `Field`.
    fn fields(&mut self, f: &mut Frame, end: usize, make: impl Fn(Shape) -> Obj) -> Res {
        let flags = f.byte()?;
        let (mut access, update) = (flags & 0xF, flags >> 5 & 3);
        let mut at = 0u32;
        while f.pc < end {
            match f.peek() {
                0 => {
                    f.pc += 1;
                    at = at.saturating_add(f.plain_length()?);
                }
                1 => {
                    f.pc += 1;
                    access = f.byte()? & 0xF;
                    f.byte()?;
                }
                2 => {
                    // A connection: a name, or a buffer.
                    f.pc += 1;
                    if f.peek() == 0x11 {
                        f.pc += 1;
                        f.pc = f.length()?;
                    } else {
                        f.path()?;
                    }
                }
                3 => {
                    f.pc += 1;
                    access = f.byte()? & 0xF;
                    f.byte()?;
                    f.byte()?;
                }
                _ => {
                    let name = f.seg()?;
                    let bits = f.plain_length()?;
                    if bits > 0 {
                        self.add(f.scope, name, make(Shape { at, bits, access, update }));
                    }
                    at = at.saturating_add(bits);
                }
            }
        }
        Ok(Val::None)
    }

    /// A definition with things inside.
    fn body(&mut self, f: &mut Frame, end: usize, kind: Kind, skip: usize) -> Res {
        let p = f.path()?;
        f.pc += skip;
        let n = if kind == Kind::Scope {
            match self.lookup(f.scope, &p) {
                Some(n) => n,
                None if p.segs.is_empty() => ROOT,
                // Of a device that this machine does not have.
                None => {
                    f.pc = end;
                    return Ok(Val::None);
                }
            }
        } else {
            self.define(f.scope, &p, Obj::Plain(kind))?
        };
        let old = core::mem::replace(&mut f.scope, n);
        self.definitions(f, end);
        f.scope = old;
        Ok(Val::None)
    }

    #[inline(never)]
    fn op(&mut self, f: &mut Frame) -> Res {
        let b = f.peek();
        if name_start(b) || matches!(b, b'\\' | b'^' | 0x2E | 0x2F) {
            return self.named(f);
        }
        f.byte()?;
        Ok(match b {
            0x00 => Val::Int(0),
            0x01 => Val::Int(1),
            0xFF => Val::Int(self.cut(u64::MAX)),
            0x0A => Val::Int(f.number(1)?),
            0x0B => Val::Int(f.number(2)?),
            0x0C => Val::Int(f.number(4)?),
            0x0E => Val::Int(f.number(8)?),
            0x0D => {
                let mut s = String::new();
                loop {
                    match f.byte()? {
                        0 => break,
                        c => s.push(c as char),
                    }
                }
                Val::Str(s)
            }
            0x60..=0x67 => f.locals[b as usize - 0x60].borrow().clone(),
            0x68..=0x6E => f.args[b as usize - 0x68].borrow().clone(),
            0xA3 | 0xCC => Val::None,
            0x5B => return self.extended(f),
            0x06 | 0x08 | 0x10..=0x15 => return self.definition(f, b),
            0x9F..=0xA5 => return self.flow(f, b),
            0x70..=0x82 | 0x85 | 0x90..=0x95 => return self.arithmetic(f, b),
            _ => return self.objects(f, b),
        })
    }

    #[inline(never)]
    fn named(&mut self, f: &mut Frame) -> Res {
        let p = f.path()?;
        let n = self.must(f.scope, &p)?;
        let count = match &self.nodes[n].obj {
            Obj::Method { args, .. } => *args,
            Obj::Osi => 1,
            _ => return self.read(n),
        };
        let mut args = Vec::new();
        for _ in 0..count {
            let v = self.arg(f)?;
            args.push(v);
        }
        self.call(n, args)
    }

    #[inline(never)]
    fn definition(&mut self, f: &mut Frame, b: u8) -> Res {
        match b {
            0x06 => {
                let (from, to) = (f.path()?, f.path()?);
                if let Some(n) = self.lookup(f.scope, &from) {
                    self.define(f.scope, &to, Obj::Alias(n))?;
                }
            }
            0x08 => {
                let p = f.path()?;
                let v = self.term(f)?;
                self.define(f.scope, &p, Obj::Val(copy(v)))?;
            }
            0x10 => {
                let end = f.length()?;
                return self.body(f, end, Kind::Scope, 0);
            }
            0x11 => {
                let end = f.length()?;
                let n = self.num(f)? as usize;
                if n > 1 << 20 || f.pc > end {
                    return bad("memoria imposible");
                }
                let mut v = f.code[f.pc..end].to_vec();
                v.resize(n.max(v.len()), 0);
                f.pc = end;
                return Ok(Val::Buf(shared(v)));
            }
            0x12 => {
                let end = f.length()?;
                return self.data(f, end);
            }
            0x13 => {
                let end = f.length()?;
                let n = self.num(f)? as usize;
                return self.package(f, end, n);
            }
            0x14 => {
                let end = f.length()?;
                let p = f.path()?;
                let args = f.byte()? & 7;
                let m = Obj::Method { code: f.code.clone(), from: f.pc, to: end, args };
                f.pc = end;
                self.define(f.scope, &p, m)?;
            }
            // External: something defined in another table.
            _ => {
                f.path()?;
                f.number(2)?;
            }
        }
        Ok(Val::None)
    }

    #[inline(never)]
    fn flow(&mut self, f: &mut Frame, b: u8) -> Res {
        match b {
            0x9F => return Err(Stop::Continue),
            0xA5 => return Err(Stop::Break),
            0xA4 => {
                let v = self.arg(f)?;
                return Err(Stop::Return(copy(v)));
            }
            0xA0 => {
                let end = f.length()?;
                let yes = self.num(f)? != 0;
                if yes {
                    self.block(f, end)?;
                }
                f.pc = end;
                if f.peek() == 0xA1 && f.pc < f.end {
                    f.pc += 1;
                    let end = f.length()?;
                    if !yes {
                        self.block(f, end)?;
                    }
                    f.pc = end;
                }
            }
            0xA1 => f.pc = f.length()?,
            _ => {
                let end = f.length()?;
                let top = f.pc;
                while self.num(f)? != 0 {
                    match self.block(f, end) {
                        Ok(()) | Err(Stop::Continue) => {}
                        Err(Stop::Break) => break,
                        Err(e) => return Err(e),
                    }
                    f.pc = top;
                }
                f.pc = end;
            }
        }
        Ok(Val::None)
    }

    #[inline(never)]
    fn arithmetic(&mut self, f: &mut Frame, b: u8) -> Res {
        use core::cmp::Ordering::{Equal, Greater, Less};
        match b {
            0x70 => {
                let v = self.arg(f)?;
                self.finish(f, v)
            }
            0x71 => Ok(Val::Ref(self.super_name(f)?)),
            0x72 => self.math(f, u64::wrapping_add),
            0x74 => self.math(f, u64::wrapping_sub),
            0x77 => self.math(f, u64::wrapping_mul),
            0x79 => self.math(f, |a, b| if b > 63 { 0 } else { a << b }),
            0x7A => self.math(f, |a, b| if b > 63 { 0 } else { a >> b }),
            0x7B => self.math(f, |a, b| a & b),
            0x7C => self.math(f, |a, b| !(a & b)),
            0x7D => self.math(f, |a, b| a | b),
            0x7E => self.math(f, |a, b| !(a | b)),
            0x7F => self.math(f, |a, b| a ^ b),
            0x85 => self.math(f, |a, b| if b == 0 { 0 } else { a % b }),
            0x73 => {
                let (a, b) = (self.arg(f)?, self.arg(f)?);
                let v = match &a {
                    Val::Str(s) => {
                        let mut s = s.clone();
                        s.push_str(&self.to_str(&b));
                        Val::Str(s)
                    }
                    Val::Int(_) => {
                        let n = Val::Int(self.int(&b)?);
                        Val::Buf(shared([self.to_buf(&a), self.to_buf(&n)].concat()))
                    }
                    _ => Val::Buf(shared([self.to_buf(&a), self.to_buf(&b)].concat())),
                };
                self.finish(f, v)
            }
            0x75 | 0x76 => {
                let p = self.super_name(f)?;
                let v = self.get(&p)?;
                let n = self.int(&v)?;
                let v = Val::Int(self.cut(if b == 0x75 { n.wrapping_add(1) } else { n.wrapping_sub(1) }));
                self.put(&p, v.clone())?;
                Ok(v)
            }
            0x78 => {
                let (a, b) = (self.num(f)?, self.num(f)?);
                if b == 0 {
                    return bad("división por cero");
                }
                let rest = self.target(f)?;
                self.put(&rest, Val::Int(a % b))?;
                self.finish(f, Val::Int(a / b))
            }
            0x80 => {
                let v = !self.num(f)?;
                let v = Val::Int(self.cut(v));
                self.finish(f, v)
            }
            0x81 | 0x82 => {
                let v = self.num(f)?;
                let n = if v == 0 { 0 } else if b == 0x81 { 64 - v.leading_zeros() } else { v.trailing_zeros() + 1 };
                self.finish(f, Val::Int(n as u64))
            }
            0x90 | 0x91 => {
                let (a, c) = (self.num(f)? != 0, self.num(f)? != 0);
                Ok(self.truth(if b == 0x90 { a && c } else { a || c }))
            }
            0x92 => {
                let v = self.num(f)? == 0;
                Ok(self.truth(v))
            }
            0x93 => self.compare(f, |o| o == Equal),
            0x94 => self.compare(f, |o| o == Greater),
            _ => self.compare(f, |o| o == Less),
        }
    }

    #[inline(never)]
    fn objects(&mut self, f: &mut Frame, b: u8) -> Res {
        match b {
            0x83 => {
                let v = self.term(f)?;
                match v {
                    Val::Str(s) => {
                        let n = self.find(f.scope, &s);
                        n.map_or_else(|| bad("un nombre que no existe"), |n| self.read(n))
                    }
                    v => self.follow(v),
                }
            }
            0x84 => {
                // Two lists of resources in one: without the first end mark.
                let (a, b) = (self.arg(f)?, self.arg(f)?);
                let (mut a, b) = (self.to_buf(&a), self.to_buf(&b));
                if a.len() >= 2 && a[a.len() - 2] == 0x79 {
                    a.truncate(a.len() - 2);
                }
                a.extend_from_slice(&b);
                self.finish(f, Val::Buf(shared(a)))
            }
            0x86 => {
                let p = self.super_name(f)?;
                let v = self.num(f)?;
                let n = match p {
                    Place::Node(n) => Some(n),
                    p => match self.get(&p)? {
                        Val::Ref(Place::Node(n)) => Some(n),
                        _ => None,
                    },
                };
                if let Some(n) = n.filter(|_| self.notes.len() < 64) {
                    self.notes.push((n, v));
                }
                Ok(Val::None)
            }
            0x87 => {
                let p = self.super_name(f)?;
                let v = self.get(&p)?;
                let v = if matches!(v, Val::Ref(_)) { self.follow(v)? } else { v };
                Ok(Val::Int(match &v {
                    Val::Buf(b) => b.borrow().len(),
                    Val::Str(s) => s.len(),
                    Val::Pkg(p) => p.borrow().len(),
                    _ => return bad("no tiene tamaño"),
                } as u64))
            }
            0x88 => {
                let v = self.term(f)?;
                let v = self.follow(v)?;
                let i = self.num(f)? as usize;
                let p = match v {
                    Val::Pkg(p) => {
                        if i >= p.borrow().len() {
                            return bad("fuera del paquete");
                        }
                        Place::Elem(p, i)
                    }
                    Val::Buf(b) => {
                        if i >= b.borrow().len() {
                            return bad("fuera de la memoria");
                        }
                        Place::Byte(b, i)
                    }
                    Val::Str(s) => Place::Byte(shared(s.into_bytes()), i),
                    _ => return bad("no tiene partes"),
                };
                self.finish(f, Val::Ref(p))
            }
            0x89 => {
                // Match: the first that fulfils both conditions.
                let v = self.arg(f)?;
                let (o1, a) = (f.byte()?, self.num(f)?);
                let (o2, b) = (f.byte()?, self.num(f)?);
                let from = self.num(f)? as usize;
                let Some(l) = self.numbers(&v) else { return bad("no es un paquete") };
                let ok = |o, x: u64, y| match o {
                    0 => true,
                    1 => x == y,
                    2 => x <= y,
                    3 => x < y,
                    4 => x >= y,
                    _ => x > y,
                };
                let i = (from..l.len()).find(|&i| ok(o1, l[i], a) && ok(o2, l[i], b));
                Ok(Val::Int(i.map_or(self.cut(u64::MAX), |i| i as u64)))
            }
            0x8A => self.buffer_field(f, Some(32), false),
            0x8B => self.buffer_field(f, Some(16), false),
            0x8C => self.buffer_field(f, Some(8), false),
            0x8D => self.buffer_field(f, Some(1), true),
            0x8F => self.buffer_field(f, Some(64), false),
            0x8E => {
                let p = self.super_name(f)?;
                let mut v = Val::Ref(p);
                for _ in 0..4 {
                    match v {
                        Val::Ref(Place::Node(n)) => {
                            let k = match &self.nodes[n].obj {
                                Obj::Val(x) => {
                                    v = x.clone();
                                    if matches!(v, Val::Ref(_)) {
                                        continue;
                                    }
                                    break;
                                }
                                Obj::Field { .. } | Obj::Index { .. } => 5,
                                Obj::Plain(Kind::Device) => 6,
                                Obj::Event => 7,
                                Obj::Method { .. } | Obj::Osi => 8,
                                Obj::Mutex => 9,
                                Obj::Region { .. } => 10,
                                Obj::Plain(Kind::Power) => 11,
                                Obj::Plain(Kind::Processor) => 12,
                                Obj::Plain(Kind::Thermal) => 13,
                                Obj::BufField { .. } => 14,
                                _ => 0,
                            };
                            return Ok(Val::Int(k));
                        }
                        Val::Ref(p) => v = self.get(&p)?,
                        _ => break,
                    }
                }
                Ok(Val::Int(match v {
                    Val::Int(_) => 1,
                    Val::Str(_) => 2,
                    Val::Buf(_) => 3,
                    Val::Pkg(_) => 4,
                    _ => 0,
                }))
            }
            0x96 => {
                let v = self.arg(f)?;
                let v = Val::Buf(shared(self.to_buf(&v)));
                self.finish(f, v)
            }
            0x97 | 0x98 => {
                let v = self.arg(f)?;
                let one = |n: u64| if b == 0x97 { alloc::format!("{}", n) } else { alloc::format!("0x{:X}", n) };
                let s = match &v {
                    Val::Str(s) => s.clone(),
                    Val::Buf(b) => b.borrow().iter().map(|&x| one(x as u64)).collect::<Vec<_>>().join(","),
                    _ => one(self.int(&v)?),
                };
                self.finish(f, Val::Str(s))
            }
            0x99 => {
                let v = self.arg(f)?;
                let n = match &v {
                    Val::Str(s) if !s.starts_with("0x") => s.parse().unwrap_or(0),
                    _ => self.int(&v)?,
                };
                self.finish(f, Val::Int(n))
            }
            0x9C => {
                let v = self.arg(f)?;
                let max = self.num(f)?;
                let s = self.to_buf(&v).into_iter().take_while(|&c| c != 0).take(max.min(4096) as usize).map(|c| c as char).collect();
                self.finish(f, Val::Str(s))
            }
            0x9D => {
                let v = self.arg(f)?;
                let p = self.super_name(f)?;
                match p {
                    Place::Node(n) if matches!(self.nodes[n].obj, Obj::Val(_)) => self.nodes[n].obj = Obj::Val(copy(v.clone())),
                    p => self.put(&p, v.clone())?,
                }
                Ok(v)
            }
            0x9E => {
                let v = self.arg(f)?;
                let (i, n) = (self.num(f)?.min(1 << 20) as usize, self.num(f)?.min(1 << 20) as usize);
                let v = match &v {
                    Val::Str(s) => Val::Str(s.chars().skip(i).take(n).collect()),
                    v => Val::Buf(shared(self.to_buf(v).into_iter().skip(i).take(n).collect())),
                };
                self.finish(f, v)
            }
            _ => bad("instrucción desconocida"),
        }
    }

    #[inline(never)]
    fn extended(&mut self, f: &mut Frame) -> Res {
        match f.byte()? {
            0x01 => {
                let p = f.path()?;
                f.byte()?;
                self.define(f.scope, &p, Obj::Mutex)?;
            }
            0x02 => {
                let p = f.path()?;
                self.define(f.scope, &p, Obj::Event)?;
            }
            0x12 => {
                // CondRefOf: only if it exists.
                let b = f.peek();
                let p = if name_start(b) || matches!(b, b'\\' | b'^' | 0x2E | 0x2F) {
                    let p = f.path()?;
                    self.lookup(f.scope, &p).map(Place::Node)
                } else {
                    self.super_name(f).ok()
                };
                let t = self.target(f)?;
                let yes = p.is_some();
                if let Some(p) = p {
                    self.put(&t, Val::Ref(p))?;
                }
                return Ok(self.truth(yes));
            }
            0x13 => return self.buffer_field(f, None, true),
            0x1F => {
                for _ in 0..6 {
                    self.term(f)?;
                }
                return Ok(Val::Int(0));
            }
            // Load: more tables, for the processors. Not needed here.
            0x20 => {
                f.path()?;
                let t = self.target(f)?;
                self.put(&t, Val::Int(0))?;
                return Ok(Val::Int(0));
            }
            0x21 => {
                let n = self.num(f)?.min(1000);
                self.hw.sleep_us(n);
            }
            0x22 => {
                let n = self.num(f)?.min(2000);
                self.hw.sleep_us(n * 1000);
            }
            // Nobody else runs these programs: always free.
            0x23 => {
                self.super_name(f)?;
                f.number(2)?;
                return Ok(Val::Int(0));
            }
            0x25 => {
                self.super_name(f)?;
                self.num(f)?;
                return Ok(Val::Int(0));
            }
            0x24 | 0x26 | 0x27 => {
                self.super_name(f)?;
            }
            0x28 => {
                let v = self.num(f)?;
                let n = (0..16).rev().fold(0u64, |a, i| a.wrapping_mul(10).wrapping_add(v >> (4 * i) & 0xF));
                return self.finish(f, Val::Int(n));
            }
            0x29 => {
                let mut v = self.num(f)?;
                let mut n = 0;
                for i in 0..16 {
                    n |= (v % 10) << (4 * i);
                    v /= 10;
                }
                return self.finish(f, Val::Int(n));
            }
            0x30 => return Ok(Val::Int(2)),
            0x31 => {}
            0x32 => {
                f.number(5)?;
                self.term(f)?;
                return bad("el firmware da un error grave");
            }
            0x33 => return Ok(Val::Int(self.hw.now_us() * 10)),
            0x80 => {
                let p = f.path()?;
                let space = f.byte()?;
                let (base, len) = (self.num(f)?, self.num(f)?);
                self.define(f.scope, &p, Obj::Region { space, base, len })?;
            }
            0x81 => {
                let end = f.length()?;
                let p = f.path()?;
                let Some(region) = self.lookup(f.scope, &p) else {
                    f.pc = end;
                    return Ok(Val::None);
                };
                return self.fields(f, end, |shape| Obj::Field { region, bank: None, shape });
            }
            0x82 => {
                let end = f.length()?;
                return self.body(f, end, Kind::Device, 0);
            }
            0x83 => {
                let end = f.length()?;
                return self.body(f, end, Kind::Processor, 6);
            }
            0x84 => {
                let end = f.length()?;
                return self.body(f, end, Kind::Power, 3);
            }
            0x85 => {
                let end = f.length()?;
                return self.body(f, end, Kind::Thermal, 0);
            }
            0x86 => {
                let end = f.length()?;
                let (a, b) = (f.path()?, f.path()?);
                let (Some(index), Some(data)) = (self.lookup(f.scope, &a), self.lookup(f.scope, &b)) else {
                    f.pc = end;
                    return Ok(Val::None);
                };
                return self.fields(f, end, |shape| Obj::Index { index, data, shape });
            }
            0x87 => {
                let end = f.length()?;
                let (a, b) = (f.path()?, f.path()?);
                let v = self.num(f)?;
                let (Some(region), Some(bank)) = (self.lookup(f.scope, &a), self.lookup(f.scope, &b)) else {
                    f.pc = end;
                    return Ok(Val::None);
                };
                return self.fields(f, end, |shape| Obj::Field { region, bank: Some((bank, v)), shape });
            }
            0x88 => {
                let p = f.path()?;
                for _ in 0..3 {
                    self.term(f)?;
                }
                self.define(f.scope, &p, Obj::Region { space: 0xFF, base: 0, len: 0 })?;
            }
            _ => return bad("instrucción desconocida"),
        }
        Ok(Val::None)
    }
}

/// What is stored is a copy, not the same memory.
fn copy(v: Val) -> Val {
    match v {
        Val::Buf(b) => Val::Buf(shared(b.borrow().clone())),
        Val::Pkg(p) => Val::Pkg(shared(p.borrow().iter().cloned().map(copy).collect())),
        v => v,
    }
}

fn take_bits(b: &[u8], at: u32, bits: u32) -> Vec<u8> {
    let mut out = alloc::vec![0u8; bits.div_ceil(8) as usize];
    for i in 0..bits {
        let k = at + i;
        if b.get(k as usize / 8).is_some_and(|x| x >> (k % 8) & 1 != 0) {
            out[i as usize / 8] |= 1 << (i % 8);
        }
    }
    out
}

fn put_bits(b: &mut [u8], at: u32, bits: u32, new: &[u8]) {
    for i in 0..bits {
        let k = at + i;
        let Some(x) = b.get_mut(k as usize / 8) else { return };
        let on = new.get(i as usize / 8).is_some_and(|x| x >> (i % 8) & 1 != 0);
        *x = *x & !(1 << (k % 8)) | (on as u8) << (k % 8);
    }
}

/// An id such as "PNP0C50" as the number it is packed into.
pub fn eisa(id: &str) -> Option<u32> {
    let b = id.as_bytes();
    if b.len() != 7 || !b[..3].iter().all(u8::is_ascii_uppercase) {
        return None;
    }
    let c = |x: u8| (x - b'@') as u32 & 0x1F;
    let n = u32::from_str_radix(&id[3..], 16).ok()?;
    Some((c(b[0]) << 26 | c(b[1]) << 21 | c(b[2]) << 16 | n).swap_bytes())
}
