//! Headphones and speakers (A2DP): this computer is the source, and SBC the format.
//!
//! Either side may take the first step. When it is the headset, this answers; when it says
//! nothing, this asks. Also what headsets look for on the other side: its services (SDP) and
//! where to send their buttons (AVRCP).

use super::*;

const DISCOVER: u8 = 1;
const CAPS: u8 = 2;
const SET: u8 = 3;
const GET: u8 = 4;
const RECONF: u8 = 5;
const OPEN: u8 = 6;
const START: u8 = 7;
const CLOSE: u8 = 8;
const SUSPEND: u8 = 9;
const ABORT: u8 = 10;
const ALL_CAPS: u8 = 12;
const DELAY: u8 = 13;

/// Our end point: 48 kHz; stereo or joint; 16 blocks, 8 bands, by loudness; pools 2 to 53.
const OURS: [u8; 4] = [0x13, 0x15, 2, 53];

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Debug, Default)]
pub(super) enum Phase {
    #[default]
    Nothing,
    /// The format is agreed.
    Set,
    /// And the stream open.
    Open,
    Playing,
}

#[derive(Default)]
pub(super) struct Av {
    pub phase: Phase,
    /// Question under way: its label, what it is, and since when.
    asked: Option<(u8, u8, u64)>,
    label: u8,
    /// End points of the headset not looked at yet, and the one used.
    left: Vec<u8>,
    theirs: u8,
    format: [u8; 4],
    /// The headset is the one leading.
    led: bool,
    /// When to take the first step, if it does not.
    step: Option<u64>,
    seq: u16,
    stamp: u32,
    pub dropped: u32,
}

impl Av {
    /// Of a headset that comes by itself.
    pub fn led() -> Av {
        Av { led: true, ..Av::default() }
    }
}

/// The stream as the encoder needs it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sound {
    pub handle: u16,
    pub joint: bool,
    pub pool: u8,
    /// Frames in each packet.
    pub frames: usize,
    pub playing: bool,
}

/// What this computer says of itself: (attribute, value), first its kind of service.
const SERVICES: [(u32, &[(u16, &[u8])]); 2] = [
    (
        0x10001,
        &[
            (0x0001, &[0x35, 3, 0x19, 0x11, 0x0A]),
            (0x0004, &[0x35, 16, 0x35, 6, 0x19, 0x01, 0x00, 0x09, 0x00, 0x19, 0x35, 6, 0x19, 0x00, 0x19, 0x09, 0x01, 0x03]),
            (0x0005, &[0x35, 3, 0x19, 0x10, 0x02]),
            (0x0009, &[0x35, 8, 0x35, 6, 0x19, 0x11, 0x0D, 0x09, 0x01, 0x03]),
            (0x0311, &[0x09, 0, 1]),
        ],
    ),
    (
        0x10002,
        &[
            (0x0001, &[0x35, 3, 0x19, 0x11, 0x0C]),
            (0x0004, &[0x35, 16, 0x35, 6, 0x19, 0x01, 0x00, 0x09, 0x00, 0x17, 0x35, 6, 0x19, 0x00, 0x17, 0x09, 0x01, 0x03]),
            (0x0005, &[0x35, 3, 0x19, 0x10, 0x02]),
            (0x0009, &[0x35, 8, 0x35, 6, 0x19, 0x11, 0x0E, 0x09, 0x01, 0x03]),
            (0x0311, &[0x09, 0, 1]),
        ],
    ),
];

fn seq(body: Vec<u8>) -> Vec<u8> {
    let mut v = if body.len() < 256 { alloc::vec![0x35, body.len() as u8] } else { alloc::vec![0x36, (body.len() >> 8) as u8, body.len() as u8] };
    v.extend(body);
    v
}

/// The attributes of a service that were asked for, as one list.
fn attributes(k: usize, asked: &[u8]) -> Vec<u8> {
    let (handle, list) = SERVICES[k];
    let mut wanted = Vec::new();
    let mut p = asked;
    while let Some((1, v, next)) = element(p) {
        match *v {
            [a, b] => wanted.push((u16::from_be_bytes([a, b]), u16::from_be_bytes([a, b]))),
            [a, b, c, d] => wanted.push((u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d]))),
            _ => {}
        }
        p = next;
    }
    let want = |a: u16| wanted.iter().any(|w| (w.0..=w.1).contains(&a));
    let mut out = Vec::new();
    if want(0) {
        out.extend_from_slice(&[9, 0, 0, 0x0A]);
        out.extend_from_slice(&handle.to_be_bytes());
    }
    for (a, v) in list.iter().filter(|x| want(x.0)) {
        out.push(9);
        out.extend_from_slice(&a.to_be_bytes());
        out.extend_from_slice(v);
    }
    seq(out)
}

/// The services with all these identifiers.
fn matching(mut asked: &[u8]) -> Vec<usize> {
    let mut ids = Vec::new();
    while let Some((3, v, next)) = element(asked) {
        // Longer ones are the short one inside a fixed base.
        ids.push(match v.len() {
            2 => [v[0], v[1]],
            4 | 16 => [v[2], v[3]],
            _ => [0, 0],
        });
        asked = next;
    }
    let has = |k: &usize| ids.iter().all(|id| SERVICES[*k].1.iter().any(|(_, v)| v.windows(3).any(|w| w[0] == 0x19 && w[1..] == *id)));
    if ids.is_empty() { Vec::new() } else { (0..SERVICES.len()).filter(has).collect() }
}

/// The answer to a question about our services.
pub(super) fn sdp_reply(p: &[u8]) -> Option<Vec<u8>> {
    let (&code, tid, q) = (p.first()?, p.get(1..3)?, p.get(5..)?);
    let answer = |code: u8, body: &[u8]| {
        let mut v = alloc::vec![code, tid[0], tid[1], (body.len() >> 8) as u8, body.len() as u8];
        v.extend_from_slice(body);
        v
    };
    let bad = || Some(answer(1, &[0, 3]));
    let be = |b: &[u8]| b.get(..2).map_or(0, |b| (b[0] as usize) << 8 | b[1] as usize);
    let (all, max, rest) = match code {
        2 => {
            let Some((6, ids, _)) = element(q) else { return bad() };
            let found = matching(ids);
            let mut b = alloc::vec![0, found.len() as u8, 0, found.len() as u8];
            found.iter().for_each(|&k| b.extend_from_slice(&SERVICES[k].0.to_be_bytes()));
            b.push(0);
            return Some(answer(3, &b));
        }
        4 => {
            let handle = u32::from_be_bytes(q.get(..4)?.try_into().ok()?);
            let Some(k) = SERVICES.iter().position(|s| s.0 == handle) else { return Some(answer(1, &[0, 2])) };
            let Some((6, list, rest)) = q.get(6..).and_then(element) else { return bad() };
            (attributes(k, list), be(&q[4..]), rest)
        }
        6 => {
            let Some((6, ids, more)) = element(q) else { return bad() };
            let Some((6, list, rest)) = more.get(2..).and_then(element) else { return bad() };
            (seq(matching(ids).into_iter().flat_map(|k| attributes(k, list)).collect()), be(more), rest)
        }
        _ => return bad(),
    };
    // What does not fit goes in the next answer; it says where this one stopped.
    let from = if rest.first() == Some(&2) { be(&rest[1..]) } else { 0 };
    let Some(part) = all.get(from..) else { return bad() };
    let n = part.len().min(max.clamp(7, 512));
    let mut b = alloc::vec![(n >> 8) as u8, n as u8];
    b.extend_from_slice(&part[..n]);
    if n < part.len() {
        b.extend_from_slice(&[2, ((from + n) >> 8) as u8, (from + n) as u8]);
    } else {
        b.push(0);
    }
    Some(answer(code + 1, &b))
}

/// The answer to a button or a question of the remote control in the headset, and its button.
pub(super) fn control_reply(p: &[u8]) -> Option<(Vec<u8>, Option<u8>)> {
    if p.len() < 6 || p[0] & 0x0E != 0 {
        return None;
    }
    let mut v = p.to_vec();
    v[0] |= 2;
    if p[1..3] != [0x11, 0x0E] {
        v.truncate(3);
        v[0] |= 1;
        return Some((v, None));
    }
    let mut key = None;
    v[3] = match p[5] {
        0x30 => {
            v.truncate(6);
            v.extend_from_slice(&[7, 0x48, 0, 0x19, 0x58]);
            0x0C
        }
        0x31 => {
            v.truncate(6);
            v.extend_from_slice(&[7, 0x48, 0xFF, 0xFF, 0xFF]);
            0x0C
        }
        0x7C if p.len() >= 7 => {
            key = (p[6] & 0x80 == 0).then_some(p[6]);
            9
        }
        _ => 8,
    };
    Some((v, key))
}

/// The format of an end point, inside the list of what it can do.
fn codec(mut p: &[u8]) -> Option<[u8; 4]> {
    while p.len() >= 2 {
        let v = p.get(2..2 + p[1] as usize)?;
        // Sound, and SBC.
        if p[0] == 7 && v.len() >= 6 && v[0] >> 4 == 0 && v[1] == 0 {
            return v[2..6].try_into().ok();
        }
        p = &p[2 + v.len()..];
    }
    None
}

/// The best format that both can do.
fn choose(c: [u8; 4]) -> Option<[u8; 4]> {
    let both = [c[0] & OURS[0], c[1] & OURS[1]];
    let mode = if both[0] & 1 != 0 { 1 } else { both[0] & 2 };
    let max = c[3].min(51);
    (both[0] & 0x10 != 0 && mode != 0 && both[1] == OURS[1] && max >= c[2].max(2)).then_some([0x10 | mode, OURS[1], c[2].max(2), max])
}

impl Stack {
    /// The headset that can sound now.
    pub fn sound(&self) -> Option<Sound> {
        let l = self.links.iter().find(|l| l.bond.audio && l.ready)?;
        let c = l.chans.iter().find(|c| c.what == Use::Media)?;
        let (joint, pool) = (l.av.format[0] & 1 != 0, l.av.format[3]);
        let frames = ((c.mtu as usize).min(1000).saturating_sub(13) / crate_size(joint, pool)).clamp(1, 15);
        Some(Sound { handle: l.handle, joint, pool, frames, playing: l.av.phase == Phase::Playing })
    }

    /// Wakes the headset up, or lets it rest.
    pub fn play(&mut self, now: u64, on: bool) {
        self.now = now;
        let want = if on { (Phase::Open, START) } else { (Phase::Playing, SUSPEND) };
        if let Some(i) = self.links.iter().position(|l| l.bond.audio && l.ready && l.av.phase == want.0 && l.av.asked.is_none()) {
            let a = &mut self.links[i].av;
            // Nothing more after the order to rest.
            a.phase = Phase::Open;
            let to = a.theirs << 2;
            self.av_ask(i, want.1, &[to]);
            self.pump();
        }
    }

    /// Sends `n` encoded frames. If the headset does not keep up they are lost: late sound is worse.
    pub fn media(&mut self, now: u64, n: u8, frames: &[u8]) {
        self.now = now;
        let Some(l) = self.links.iter_mut().find(|l| l.av.phase == Phase::Playing) else { return };
        let Some(there) = l.chans.iter().find(|c| c.what == Use::Media).map(|c| c.there) else { return };
        let h = l.handle;
        let (seq, stamp) = (l.av.seq, l.av.stamp);
        l.av.stamp = stamp.wrapping_add(n as u32 * 128);
        if self.data.iter().filter(|d| le16(d, 0) & 0xFFF == h).count() > 12 {
            l.av.dropped += 1;
            return;
        }
        l.av.seq = seq.wrapping_add(1);
        let mut p = Vec::with_capacity(13 + frames.len());
        p.extend_from_slice(&[0x80, 0x60]);
        p.extend_from_slice(&seq.to_be_bytes());
        p.extend_from_slice(&stamp.to_be_bytes());
        p.extend_from_slice(&[0, 0, 0, 1, n]);
        p.extend_from_slice(frames);
        self.l2cap(h, there, &p);
        self.pump();
    }

    /// Whoever takes the first step, it is soon after the link is encrypted.
    pub(super) fn av_later(&mut self, i: usize, ms: u64) {
        self.links[i].av.step = Some(self.now + ms);
    }

    pub(super) fn av_tick(&mut self) {
        for i in 0..self.links.len() {
            let now = self.now;
            let l = &mut self.links[i];
            if !l.bond.audio {
                continue;
            }
            let h = l.handle;
            if l.av.asked.is_some_and(|a| now > a.2 + 6000) {
                l.av.asked = None;
                self.failed(h, "los auriculares no contestan");
                return;
            }
            if l.av.step.is_some_and(|t| now >= t) {
                l.av.step = None;
                let up = |c: &Channel| c.what == Use::Signal && c.ours && c.theirs;
                if !l.chans.iter().any(|c| c.what == Use::Signal) {
                    self.open_channel(i, Use::Signal);
                } else if l.chans.iter().any(up) && l.av.phase == Phase::Nothing && l.av.asked.is_none() {
                    self.av_ask(i, DISCOVER, &[]);
                }
            }
        }
    }

    /// One of its channels works.
    pub(super) fn av_channel(&mut self, i: usize, what: Use) {
        if what == Use::Signal {
            // Time for it to begin, if it opened the channel.
            let wait = if self.links[i].av.led { 1500 } else { 0 };
            self.av_later(i, wait);
            self.av_tick();
        } else if what == Use::Media && !self.links[i].ready {
            self.now_ready(i);
        }
    }

    /// One was closed: the stream, or everything.
    pub(super) fn av_closed(&mut self, i: usize, what: Use) {
        let h = self.links[i].handle;
        match what {
            Use::Signal => self.drop_link(h),
            Use::Media => {
                let l = &mut self.links[i];
                l.av.phase = Phase::Nothing;
                if core::mem::take(&mut l.ready) {
                    self.acts.push(Act::Gone(h));
                }
                self.links[i].opened = self.now;
                self.av_later(i, 2000);
            }
            _ => {}
        }
    }

    fn av_say(&mut self, i: usize, p: &[u8]) {
        let l = &self.links[i];
        if let Some(there) = l.chans.iter().find(|c| c.what == Use::Signal).map(|c| c.there) {
            self.l2cap(l.handle, there, p);
        }
    }

    fn av_ask(&mut self, i: usize, what: u8, body: &[u8]) {
        let a = &mut self.links[i].av;
        a.label = (a.label + 1) & 15;
        a.asked = Some((a.label, what, self.now));
        let mut p = alloc::vec![a.label << 4, what];
        p.extend_from_slice(body);
        self.av_say(i, &p);
    }

    pub(super) fn av_signal(&mut self, i: usize, p: &[u8]) {
        // Everything here fits in a packet; the ones in pieces are never worth it.
        let (Some(&head), Some(&what)) = (p.first(), p.get(1)) else { return };
        if head >> 2 & 3 != 0 {
            return;
        }
        let (label, body) = (head >> 4, &p[2..]);
        if head & 3 == 0 {
            self.av_asked(i, label, what & 0x3F, body);
        } else if self.links[i].av.asked.is_some_and(|a| a.0 == label && a.1 == what & 0x3F) {
            self.links[i].av.asked = None;
            self.av_answered(i, what & 0x3F, head & 3 == 2, body);
        }
    }

    fn av_answered(&mut self, i: usize, what: u8, ok: bool, b: &[u8]) {
        let h = self.links[i].handle;
        let a = &mut self.links[i].av;
        match what {
            DISCOVER if ok => {
                // (number and in use, sound and sink)
                a.left = b.chunks_exact(2).filter(|e| e[0] & 2 == 0 && e[1] >> 4 == 0 && e[1] & 8 != 0).map(|e| e[0] >> 2).collect();
                a.left.reverse();
                self.av_next(i);
            }
            CAPS => match codec(b).filter(|_| ok).and_then(choose) {
                Some(f) => {
                    a.format = f;
                    let q = [a.theirs << 2, 1 << 2, 1, 0, 7, 6, 0, 0, f[0], f[1], f[2], f[3]];
                    self.av_ask(i, SET, &q);
                }
                None => self.av_next(i),
            },
            SET if ok => {
                a.phase = Phase::Set;
                let to = a.theirs << 2;
                self.av_ask(i, OPEN, &[to]);
            }
            // It chose for itself meanwhile: then it leads.
            SET if a.phase != Phase::Nothing => {}
            SET => self.av_next(i),
            OPEN if ok => {
                a.phase = Phase::Open;
                self.open_channel(i, Use::Media);
            }
            START if ok => a.phase = Phase::Playing,
            // Not now; it is asked again while there is something to hear.
            START | SUSPEND => {}
            _ => {
                self.log(format!("audio: orden {what} rechazada: {b:02x?}"));
                self.failed(h, "no acepta el sonido de este equipo");
            }
        }
    }

    /// The next end point of the headset, until one can be used.
    fn av_next(&mut self, i: usize) {
        let h = self.links[i].handle;
        let a = &mut self.links[i].av;
        match a.left.pop() {
            Some(s) => {
                a.theirs = s;
                self.av_ask(i, CAPS, &[s << 2]);
            }
            None => self.failed(h, "no admite el formato de sonido de Bluetooth"),
        }
    }

    /// The headset leads.
    fn av_asked(&mut self, i: usize, label: u8, what: u8, b: &[u8]) {
        let yes = [label << 4 | 2, what];
        let no = [label << 4 | 3, what];
        let caps = [1, 0, 7, 6, 0, 0, OURS[0], OURS[1], OURS[2], OURS[3]];
        let a = &mut self.links[i].av;
        let mut r = yes.to_vec();
        match what {
            DISCOVER => {
                r.extend_from_slice(&[1 << 2 | ((a.phase != Phase::Nothing) as u8) << 1, 0]);
                if a.phase == Phase::Nothing && a.asked.is_none() {
                    a.step = Some(self.now + 2500);
                }
            }
            CAPS | ALL_CAPS => r.extend_from_slice(&caps),
            SET if b.len() >= 2 => {
                let good = codec(&b[2..]).filter(|f| choose([f[0], f[1], f[2], f[3]]).is_some() && f[3] <= OURS[3]);
                match good {
                    Some(f) if a.phase == Phase::Nothing => {
                        (a.phase, a.theirs, a.format, a.step, a.asked) = (Phase::Set, b[1] >> 2, f, None, None);
                    }
                    // In use already, or a format that is not ours.
                    _ => {
                        r = no.to_vec();
                        r.extend_from_slice(&[0, if good.is_some() { 0x13 } else { 0x29 }]);
                    }
                }
            }
            GET => {
                let f = a.format;
                r.extend_from_slice(&[1, 0, 7, 6, 0, 0, f[0], f[1], f[2], f[3]]);
            }
            OPEN if a.phase == Phase::Set => a.phase = Phase::Open,
            START if a.phase >= Phase::Open => a.phase = Phase::Playing,
            SUSPEND if a.phase == Phase::Playing => a.phase = Phase::Open,
            CLOSE | ABORT => a.phase = Phase::Nothing,
            DELAY => {}
            START | SUSPEND => {
                r = no.to_vec();
                r.extend_from_slice(&[1 << 2, 0x31]);
            }
            RECONF => {
                r = no.to_vec();
                r.extend_from_slice(&[0, 0x29]);
            }
            OPEN => {
                r = no.to_vec();
                r.push(0x31);
            }
            // Not known.
            _ => r[0] = label << 4 | 1,
        }
        self.av_say(i, &r);
    }
}

fn crate_size(joint: bool, pool: u8) -> usize {
    super::super::sbc::size(joint, pool)
}
