//! AC'97 sound (PCs up to about 2005, and virtual machines), playback only.
//!
//! As with USB speakers, `hda` mixes what programs play and this driver carries it to the
//! card, 10 ms at a time, from the timer tick.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::io::{inb, inl, inw, outb, outl, outw};
use crate::memory::SpinLock;
use crate::usb::xhci::DmaBuf;
use crate::{hda, pci, serial_println, timer};

const FRAMES: usize = 480;
const ENTRIES: usize = 32;
/// Blocks kept queued.
const AHEAD: usize = 6;

struct Card {
    bus: u16,
    pcm: DmaBuf,
    _list: DmaBuf,
    /// Block that sounds now, and how many are queued from it on.
    head: usize,
    queued: usize,
}

static CARD: SpinLock<Option<Card>> = SpinLock::new(None);
static READY: AtomicBool = AtomicBool::new(false);

pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

pub fn init() -> bool {
    for d in pci::devices().iter().filter(|d| d.class_code == 4 && d.subclass == 1) {
        let bar = |i: u8| unsafe { pci::read_config(d.bus, d.slot, d.func, 0x10 + 4 * i) };
        // The same registers in Intel, AMD, NVIDIA and SiS boards. VIA's are others.
        if !matches!(d.vendor_id, 0x8086 | 0x1022 | 0x10DE) || bar(0) & 1 == 0 || bar(1) & 1 == 0 {
            continue;
        }
        let (mixer, bus) = ((bar(0) & 0xFFFC) as u16, (bar(1) & 0xFFFC) as u16);
        if start(d, mixer, bus).is_some() {
            READY.store(true, Ordering::Release);
            hda::set_usb_sink(true);
            timer::set_tick_hook(pump);
            let before = hda::played_ms();
            timer::sleep_ms(400);
            serial_println!(
                "[OK] Audio AC'97 [{:04x}:{:04x}]: {} ms reproducidos en 400 ms",
                d.vendor_id, d.device_id, hda::played_ms() - before
            );
            return true;
        }
        serial_println!("[WARN] Audio AC'97 [{:04x}:{:04x}]: no responde", d.vendor_id, d.device_id);
    }
    false
}

fn start(d: &pci::PciDevice, mixer: u16, bus: u16) -> Option<()> {
    unsafe {
        let cmd = pci::read_config(d.bus, d.slot, d.func, 4) & 0xFFFF;
        pci::write_config(d.bus, d.slot, d.func, 4, cmd | 5);
        // Out of reset, and wait for the codec.
        outl(bus + 0x2C, inl(bus + 0x2C) & !0xC | 2);
        let t0 = timer::uptime_ms();
        while inl(bus + 0x30) & 1 << 8 == 0 {
            if timer::uptime_ms() > t0 + 1000 {
                return None;
            }
            timer::sleep_ms(4);
        }
        outw(mixer, 0);
        timer::sleep_ms(10);
        for (reg, v) in [(0x02, 0), (0x04, 0), (0x06, 0), (0x18, 0x0808)] {
            outw(mixer + reg, v);
        }
        if inw(mixer + 0x28) & 1 != 0 {
            outw(mixer + 0x2A, inw(mixer + 0x2A) | 1);
            outw(mixer + 0x2C, hda::RATE as u16);
        }
        outb(bus + 0x1B, 2);
        timer::sleep_ms(4);
    }
    let pcm = DmaBuf::new(ENTRIES * FRAMES * 4, 4096)?;
    let list = DmaBuf::new(ENTRIES * 8, 4096)?;
    if pcm.phys() + pcm.len() as u64 > 1 << 32 || list.phys() + 4096 > 1 << 32 {
        return None;
    }
    for i in 0..ENTRIES {
        list.w32(i * 8, pcm.phys() as u32 + (i * FRAMES * 4) as u32);
        list.w32(i * 8 + 4, FRAMES as u32 * 2);
    }
    unsafe { outl(bus + 0x10, list.phys() as u32) };
    *CARD.lock() = Some(Card { bus, pcm, _list: list, head: 0, queued: 0 });
    Some(())
}

fn pump() {
    // USB speakers go first.
    if crate::usb::audio::active() {
        return;
    }
    let mut g = CARD.lock();
    let Some(c) = g.as_mut() else { return };
    unsafe {
        let now = inb(c.bus + 0x14) as usize % ENTRIES;
        let stopped = inw(c.bus + 0x16) & 1 != 0;
        let done = if stopped { c.queued } else { (now + ENTRIES - c.head) % ENTRIES }.min(c.queued);
        c.head = (c.head + done) % ENTRIES;
        c.queued -= done;
        hda::usb_played((done * FRAMES) as u64);
        while c.queued < AHEAD {
            let at = (c.head + c.queued) % ENTRIES;
            let mut pcm = [[0i16; 2]; FRAMES];
            hda::pull(&mut pcm, (c.queued * FRAMES) as u64);
            for (f, o) in pcm.iter().zip(c.pcm.slice_mut(at * FRAMES * 4, FRAMES * 4).chunks_exact_mut(4)) {
                o[..2].copy_from_slice(&f[0].to_le_bytes());
                o[2..].copy_from_slice(&f[1].to_le_bytes());
            }
            c.queued += 1;
            outb(c.bus + 0x15, at as u8); // last valid block
        }
        outw(c.bus + 0x16, 0x1C);
        outb(c.bus + 0x1B, 1); // run
    }
}
