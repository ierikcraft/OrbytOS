//! Precision touchpads (the kind Windows asks for since 2013), over I2C or USB: reads where each
//! finger is and turns it into pointer motion, clicks and scrolling.
//!
//! - One finger moves; a tap clicks; tap and drag again holds the button.
//! - Two fingers scroll; a tap with two is a right click, with three a middle click.
//! - Pressing the pad clicks: right with two fingers on it or in its bottom right corner.

use alloc::vec::Vec;

#[derive(Clone, Copy, Debug)]
pub struct Field {
    bit: u32,
    size: u32,
}

impl Field {
    fn get(&self, data: &[u8]) -> i32 {
        (0..self.size.min(31)).fold(0, |v, k| {
            let b = self.bit + k;
            v | ((data.get(b as usize / 8).copied().unwrap_or(0) >> (b % 8) & 1) as i32) << k
        })
    }

    fn set(&self, data: &mut [u8], v: u32) {
        for k in 0..self.size.min(31) {
            let b = self.bit + k;
            if let (1, Some(d)) = (v >> k & 1, data.get_mut(b as usize / 8)) {
                *d |= 1 << (b % 8);
            }
        }
    }
}

/// One value of a report, as its descriptor tells.
struct Item {
    feature: bool,
    id: u8,
    field: Field,
    /// Page and usage.
    usage: u32,
    max: i32,
    phys: i32,
    /// Usage of the outermost collection, and number of the innermost.
    app: u32,
    group: u32,
}

/// Goes through a report descriptor. Returns the values and the sizes (bits) of each input report
/// and each feature report, padding included.
fn walk(desc: &[u8]) -> (Vec<Item>, Vec<u32>, Vec<u32>) {
    let mut out = Vec::new();
    #[derive(Clone, Copy, Default)]
    struct Global {
        page: u32,
        max: i32,
        phys: i32,
        size: u32,
        count: u32,
        id: u8,
    }
    let mut g = Global::default();
    let mut saved: Vec<Global> = Vec::new();
    let (mut usages, mut range): (Vec<u32>, (u32, u32)) = (Vec::new(), (0, 0));
    let mut inputs = alloc::vec![0u32; 256];
    let mut features = alloc::vec![0u32; 256];
    let mut open: Vec<(u32, u32)> = Vec::new();
    let mut groups = 0;
    let mut i = 0;
    while i < desc.len() {
        let p = desc[i];
        if p == 0xFE {
            i += 3 + desc.get(i + 1).copied().unwrap_or(0) as usize;
            continue;
        }
        let n = [0, 1, 2, 4][(p & 3) as usize];
        let Some(b) = desc.get(i + 1..i + 1 + n) else { break };
        let v = b.iter().rev().fold(0u32, |v, &x| v << 8 | x as u32);
        i += 1 + n;
        let full = |u: u32| if u > 0xFFFF { u } else { g.page << 16 | u };
        match p & 0xFC {
            0x80 | 0xB0 => {
                let feature = p & 0xFC == 0xB0;
                let at = if feature { &mut features } else { &mut inputs };
                let start = at[g.id as usize];
                at[g.id as usize] = start.saturating_add(g.size.saturating_mul(g.count)).min(1 << 16);
                // Neither padding nor arrays.
                if v & 3 == 2 && g.size <= 32 {
                    for k in 0..g.count.min(256) {
                        let u = match usages.get(k as usize).or(usages.last()) {
                            Some(&u) => u,
                            None if range.1 >= range.0 && range.1 != 0 => range.0.saturating_add(k).min(range.1),
                            None => break,
                        };
                        out.push(Item {
                            feature,
                            id: g.id,
                            field: Field { bit: start + k * g.size, size: g.size },
                            usage: full(u),
                            max: g.max,
                            phys: g.phys,
                            app: open.first().map_or(0, |o| o.0),
                            group: open.last().map_or(0, |o| o.1),
                        });
                    }
                }
            }
            0xA0 => {
                groups += 1;
                open.push((usages.first().map_or(0, |&u| full(u)), groups));
            }
            0xC0 => {
                open.pop();
            }
            0x04 => g.page = v,
            0x24 => g.max = v as i32,
            0x44 => g.phys = v as i32,
            0x74 => g.size = v,
            0x84 => g.id = v as u8,
            0x94 => g.count = v,
            0xA4 => saved.push(g),
            0xB4 => g = saved.pop().unwrap_or(g),
            0x08 => usages.push(v),
            0x18 => range.0 = v,
            0x28 => range.1 = v,
            _ => {}
        }
        // Main items use up the local ones.
        if p & 0x0C == 0 {
            usages.clear();
            range = (0, 0);
        }
    }
    (out, inputs, features)
}

/// The report inside what a "HID over I2C" read brought: its first two bytes tell the length, with
/// themselves. One longer than the read is still good: what it has first is what matters. `Err`
/// if those bytes make no sense for a device whose longest message is `max`.
pub fn unwrap_i2c(raw: &[u8], max: usize) -> Result<Option<&[u8]>, ()> {
    let len = match raw {
        [a, b, ..] => u16::from_le_bytes([*a, *b]) as usize,
        _ => return Err(()),
    };
    match len {
        0 | 2 => Ok(None),
        _ if len > 2 && len <= max.max(raw.len()) + 2 => Ok(raw.get(2..len.min(raw.len())).filter(|b| !b.is_empty())),
        _ => Err(()),
    }
}

struct Finger {
    group: u32,
    tip: Option<Field>,
    sure: Option<Field>,
    id: Option<Field>,
    x: Option<Field>,
    y: Option<Field>,
}

pub struct Layout {
    pub id: u8,
    fingers: Vec<Finger>,
    count: Option<Field>,
    buttons: [Option<Field>; 3],
    x_max: i32,
    y_max: i32,
    /// How many times taller than wide a unit is, in 1/256.
    aspect: i32,
    /// Bytes of a report, with its number.
    pub bytes: usize,
    /// Settings that switch it to this mode: (report, its data without the number).
    pub settings: Vec<(u8, Vec<u8>)>,
}

impl Layout {
    /// A pad without a descriptor, whose driver already knows where the fingers are. `right`: it
    /// has a button for that; if not, the bottom right corner does it.
    pub fn surface(x_max: i32, y_max: i32, aspect: i32, right: bool) -> Layout {
        let own = right.then_some(Field { bit: 0, size: 0 });
        Layout {
            id: 0,
            fingers: Vec::new(),
            count: None,
            buttons: [None, own, None],
            x_max: x_max.max(1),
            y_max: y_max.max(1),
            aspect: if (64..=1024).contains(&aspect) { aspect } else { 256 },
            bytes: 0,
            settings: Vec::new(),
        }
    }
}

/// The touchpad a report descriptor tells of, if it is a precision one.
pub fn parse(desc: &[u8]) -> Option<Layout> {
    let (items, inputs, features) = walk(desc);
    let pad = |i: &&Item| !i.feature && i.app == 0x0D_0005;
    let id = items.iter().filter(pad).find(|i| i.usage == 0x01_0030)?.id;
    let mut l = Layout {
        id,
        fingers: Vec::new(),
        count: None,
        buttons: [None; 3],
        x_max: 0,
        y_max: 0,
        aspect: 256,
        bytes: 0,
        settings: Vec::new(),
    };
    let (mut px, mut py) = (0i64, 0i64);
    for i in items.iter().filter(pad).filter(|i| i.id == id) {
        let f = Some(i.field);
        match i.usage {
            0x0D_0054 => l.count = f,
            0x09_0001..=0x09_0003 => l.buttons[(i.usage - 0x09_0001) as usize] = f,
            0x0D_0042 | 0x0D_0047 | 0x0D_0051 | 0x01_0030 | 0x01_0031 => {
                let at = match l.fingers.iter().position(|x| x.group == i.group) {
                    Some(at) => at,
                    None => {
                        l.fingers.push(Finger { group: i.group, tip: None, sure: None, id: None, x: None, y: None });
                        l.fingers.len() - 1
                    }
                };
                let g = &mut l.fingers[at];
                match i.usage {
                    0x0D_0042 => g.tip = f,
                    0x0D_0047 => g.sure = f,
                    0x0D_0051 => g.id = f,
                    0x01_0030 => (g.x, l.x_max, px) = (f, i.max, i.phys as i64),
                    _ => (g.y, l.y_max, py) = (f, i.max, i.phys as i64),
                }
            }
            _ => {}
        }
    }
    l.fingers.retain(|f| f.tip.is_some() && f.x.is_some() && f.y.is_some());
    if l.fingers.is_empty() || l.x_max <= 0 || l.y_max <= 0 {
        return None;
    }
    if px > 0 && py > 0 {
        let a = 256 * py * l.x_max as i64 / (px * l.y_max as i64);
        if (64..=1024).contains(&a) {
            l.aspect = a as i32;
        }
    }
    // All of it: ELAN pads end theirs with two constant bytes.
    l.bytes = inputs[id as usize].div_ceil(8) as usize + (id != 0) as usize;
    // Input mode: 3 = touchpad. Then, that it tells of both the surface and the button.
    let mut mode = false;
    for (usage, v) in [(0x0D_0052, 3), (0x0D_0057, 1), (0x0D_0058, 1)] {
        for i in items.iter().filter(|i| i.feature && i.usage == usage) {
            mode |= usage == 0x0D_0052;
            let bytes = features[i.id as usize].div_ceil(8) as usize;
            if bytes > 64 {
                continue;
            }
            let at = match l.settings.iter().position(|s| s.0 == i.id) {
                Some(at) => at,
                None => {
                    l.settings.push((i.id, alloc::vec![0; bytes]));
                    l.settings.len() - 1
                }
            };
            i.field.set(&mut l.settings[at].1, v);
        }
    }
    mode.then_some(l)
}

/// What the pointer has to do.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Out {
    pub dx: i32,
    pub dy: i32,
    pub buttons: u8,
    /// Positive: down, and to the right.
    pub scroll: i32,
    pub scroll_x: i32,
}

/// Motion is measured in units: 1400 are the width of the pad.
const WIDTH: i64 = 1400;
const NOTCH: i32 = 45;
const TAP_MS: u64 = 220;
const TAP_SLACK: i32 = 28;
/// After a tap the button stays down this long, in case it is the start of a drag.
const HOLD_MS: u64 = 160;
/// A finger that no report mentions for this long has gone.
const LOST_MS: u64 = 500;

#[derive(Clone, Copy, Debug)]
struct Touch {
    id: i32,
    x: i32,
    y: i32,
}

pub struct Pad {
    pub layout: Layout,
    /// Fingers of a frame that comes in several reports, and how many are still to come.
    frame: Vec<Touch>,
    left: usize,
    last: Vec<Touch>,
    last_ms: u64,
    /// Since the first finger came: when, the most fingers, motion, and whether it can be a tap.
    since: u64,
    most: usize,
    moved: i32,
    tap: bool,
    /// Button that a tap holds, and until when. While dragging there is no limit.
    held: u8,
    until: u64,
    dragging: bool,
    /// Button of the pad being pressed.
    pressed: u8,
    buttons: u8,
    /// Fractions of motion (1/256) and of scrolling.
    rest: (i32, i32),
    roll: (i32, i32),
}

impl Pad {
    pub fn new(layout: Layout) -> Pad {
        Pad {
            layout,
            frame: Vec::new(),
            left: 0,
            last: Vec::new(),
            last_ms: 0,
            since: 0,
            most: 0,
            moved: 0,
            tap: false,
            held: 0,
            until: 0,
            dragging: false,
            pressed: 0,
            buttons: 0,
            rest: (0, 0),
            roll: (0, 0),
        }
    }

    /// A report, without its number.
    pub fn report(&mut self, now: u64, body: &[u8], out: &mut dyn FnMut(Out)) {
        let l = &self.layout;
        let count = l.count.map(|c| c.get(body) as usize);
        match count {
            // The rest of a frame that did not fit in the one before.
            Some(0) if self.left > 0 => {}
            Some(n) => {
                self.frame.clear();
                self.left = n.min(16);
            }
            None => {
                self.frame.clear();
                self.left = l.fingers.len();
            }
        }
        for (k, f) in l.fingers.iter().enumerate() {
            if self.left == 0 {
                break;
            }
            self.left -= 1;
            // Not a finger: the palm.
            if f.tip.is_none_or(|t| t.get(body) == 0) || f.sure.is_some_and(|s| s.get(body) == 0) {
                continue;
            }
            let (Some(x), Some(y)) = (f.x, f.y) else { continue };
            self.frame.push(Touch { id: f.id.map_or(k as i32, |i| i.get(body)), x: x.get(body), y: y.get(body) });
        }
        let raw = l.buttons.iter().enumerate().fold(0u8, |v, (k, b)| v | (b.is_some_and(|b| b.get(body) != 0) as u8) << k);
        if self.left == 0 {
            let touches = core::mem::take(&mut self.frame);
            self.touch(now, touches, raw, out);
        }
    }

    /// Where all the fingers are now: (number, x, y), with y growing towards the user; and the
    /// buttons of the pad.
    pub fn fingers(&mut self, now: u64, f: &[(i32, i32, i32)], raw: u8, out: &mut dyn FnMut(Out)) {
        self.touch(now, f.iter().map(|&(id, x, y)| Touch { id, x, y }).collect(), raw, out);
    }

    fn touch(&mut self, now: u64, t: Vec<Touch>, raw: u8, out: &mut dyn FnMut(Out)) {
        let (was, n) = (self.last.len(), t.len());
        self.last_ms = now;
        if was == 0 && n > 0 {
            (self.since, self.most, self.moved, self.tap) = (now, 0, 0, true);
            if self.held == 1 {
                self.dragging = true;
            }
        }
        self.most = self.most.max(n);

        // The pad's own button. What it is gets decided when it goes down.
        if raw != 0 {
            self.tap = false;
            if self.pressed == 0 {
                let l = &self.layout;
                let corner = l.buttons[1].is_none()
                    && n == 1
                    && t[0].x as i64 * 100 > l.x_max as i64 * 60
                    && t[0].y as i64 * 100 > l.y_max as i64 * 82;
                self.pressed = if raw & 1 != 0 && (n == 2 || corner) { 2 } else { raw };
            }
        } else {
            self.pressed = 0;
        }

        // Motion of each finger that was already there, in units / 256.
        let k = WIDTH * 256 / self.layout.x_max as i64;
        let aspect = self.layout.aspect as i64;
        let moves: Vec<(i32, i32)> = t
            .iter()
            .filter_map(|a| self.last.iter().find(|b| b.id == a.id).map(|b| (a, b)))
            .map(|(a, b)| {
                let units = |d: i64| d.clamp(-WIDTH * 256, WIDTH * 256) as i32;
                (units((a.x - b.x) as i64 * k), units((a.y - b.y) as i64 * k * aspect / 256))
            })
            .collect();
        let size = |m: &(i32, i32)| m.0.abs() + m.1.abs();
        let far = moves.iter().copied().max_by_key(size).unwrap_or((0, 0));
        self.moved = self.moved.saturating_add(size(&far) / 256);
        if self.moved > TAP_SLACK || now > self.since + TAP_MS {
            self.tap = false;
        }

        let mut o = Out::default();
        if n == was && !moves.is_empty() {
            if n == 1 || self.pressed != 0 || self.dragging {
                // Slow is precise, fast goes far.
                let gain = (60 + size(&far) / 256 * 6).min(220);
                self.rest.0 += far.0 / 100 * gain;
                self.rest.1 += far.1 / 100 * gain;
                // Fingers never stand quite still.
                if !self.tap {
                    (o.dx, o.dy) = (self.rest.0 / 256, self.rest.1 / 256);
                    self.rest.0 -= o.dx * 256;
                    self.rest.1 -= o.dy * 256;
                }
            } else if n == 2 && !self.tap {
                // The content goes with the fingers.
                self.roll.0 -= (moves.iter().map(|m| m.0).sum::<i32>()) / moves.len() as i32;
                self.roll.1 -= (moves.iter().map(|m| m.1).sum::<i32>()) / moves.len() as i32;
                // Up and down, or sideways: not both.
                if self.roll.0.abs() > self.roll.1.abs() {
                    self.roll.1 = 0;
                } else {
                    self.roll.0 = 0;
                }
                (o.scroll_x, o.scroll) = (self.roll.0 / (NOTCH * 256), self.roll.1 / (NOTCH * 256));
                self.roll.0 -= o.scroll_x * NOTCH * 256;
                self.roll.1 -= o.scroll * NOTCH * 256;
            }
        } else {
            (self.rest, self.roll) = ((0, 0), (0, 0));
        }
        self.last = t;

        if n == 0 && was > 0 {
            let again = self.dragging;
            self.dragging = false;
            if self.tap {
                if again {
                    // Second tap of a double click: let go, and press once more.
                    self.held = 0;
                    self.emit(Out::default(), out);
                }
                self.held = [1, 2, 4][self.most.clamp(1, 3) - 1];
                self.until = now + if self.held == 1 { HOLD_MS } else { 30 };
            } else {
                self.held = 0;
            }
        }
        self.emit(o, out);
    }

    /// Lets go of what a tap pressed. Call often.
    pub fn tick(&mut self, now: u64, out: &mut dyn FnMut(Out)) {
        if !self.last.is_empty() && now > self.last_ms + LOST_MS {
            self.tap = false;
            self.left = 0;
            self.touch(now, Vec::new(), 0, out);
        }
        if self.held != 0 && !self.dragging && now >= self.until {
            self.held = 0;
            self.emit(Out::default(), out);
        }
    }

    fn emit(&mut self, mut o: Out, out: &mut dyn FnMut(Out)) {
        o.buttons = self.pressed | self.held;
        if o != (Out { buttons: self.buttons, ..Out::default() }) {
            self.buttons = o.buttons;
            out(o);
        }
    }
}
