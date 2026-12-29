//! System updates: replaces `\EFI\BOOT\BOOTX64.EFI` (the whole OS) on the OrbytOS disk.
//!
//! The running system is never overwritten. An update goes into free clusters of the FAT32
//! boot partition, is read back and compared, and only then one directory sector (written
//! atomically by the disk) makes the new file BOOTX64.EFI and the old one BOOTPREV.EFI.
//! Losing power at any point leaves one of the two complete systems in place.
//!
//! The new system starts "on trial" (UPDATE.STA). The UEFI entry counts its attempts; once
//! the desktop works the kernel confirms it. After [`MAX_ATTEMPTS`] starts without that,
//! the entry starts BOOTPREV.EFI instead, and that kernel makes itself BOOTX64.EFI again.
//!
//! Only the disk that holds "ORBYTOS DATA" is touched, and only inside its boot partition.

use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::{persist, version};

const NAME_EFI: &[u8; 11] = b"EFI        ";
const NAME_BOOT: &[u8; 11] = b"BOOT       ";
const NAME_MAIN: &[u8; 11] = b"BOOTX64 EFI";
const NAME_PREV: &[u8; 11] = b"BOOTPREVEFI";
const NAME_STATE: &[u8; 11] = b"UPDATE  STA";
const EOC: u32 = 0x0FFF_FFFF;

/// Starts an update gets to reach the desktop before the previous system comes back.
pub const MAX_ATTEMPTS: u8 = 3;

/// Held for the seconds an install takes (a spin lock would keep interrupts off).
static INSTALLING: AtomicBool = AtomicBool::new(false);
static ON_TRIAL: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TrialStatus {
    Pending,
    Confirmed,
    Failed,
}

/// Contents of UPDATE.STA (one sector). Also used by the UEFI entry: no allocations here.
#[derive(Clone, Copy, Debug)]
pub struct TrialState {
    pub status: TrialStatus,
    pub attempts: u8,
    /// Build number of the update.
    pub build: u32,
    /// Size of BOOTPREV.EFI.
    pub prev_size: u32,
}

const STATE_MAGIC: &[u8; 8] = b"ORBYTUPD";

fn checksum(b: &[u8]) -> u32 {
    b.iter().fold(0x811C_9DC5u32, |h, &x| (h ^ x as u32).wrapping_mul(0x0100_0193))
}

impl TrialState {
    pub fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < 512 || &b[..8] != STATE_MAGIC || le32(b, 20) != checksum(&b[..20]) {
            return None;
        }
        let status = match b[8] {
            1 => TrialStatus::Pending,
            2 => TrialStatus::Confirmed,
            3 => TrialStatus::Failed,
            _ => return None,
        };
        Some(Self { status, attempts: b[9], build: le32(b, 12), prev_size: le32(b, 16) })
    }

    pub fn encode(&self, out: &mut [u8; 512]) {
        out.fill(0);
        out[..8].copy_from_slice(STATE_MAGIC);
        out[8] = match self.status {
            TrialStatus::Pending => 1,
            TrialStatus::Confirmed => 2,
            TrialStatus::Failed => 3,
        };
        out[9] = self.attempts;
        out[12..16].copy_from_slice(&self.build.to_le_bytes());
        out[16..20].copy_from_slice(&self.prev_size.to_le_bytes());
        let c = checksum(&out[..20]);
        out[20..24].copy_from_slice(&c.to_le_bytes());
    }
}

fn le16(b: &[u8], o: usize) -> u32 {
    u16::from_le_bytes([b[o], b[o + 1]]) as u32
}

fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// The mounted boot partition: geometry plus its FAT in memory.
struct Vol {
    kind: u8,
    spc: u64,
    fat_lba: u64,
    fats: u64,
    fat_sectors: u64,
    data_lba: u64,
    fsinfo_lba: u64,
    root: u32,
    /// The FAT as it is on disk (the top 4 bits of each entry are preserved).
    fat: Vec<u8>,
    clusters: u32,
}

/// The directory sector of `\EFI\BOOT` that names BOOTX64.EFI.
struct BootDir {
    lba: u64,
    data: Vec<u8>,
}

fn write_at(kind: u8, lba: u64, data: &[u8]) -> Result<(), &'static str> {
    let n = (data.len() / 512) as u64;
    let (first, last) = persist::esp();
    if n == 0 || lba <= first || lba + n > last + 1 {
        return Err("escritura fuera de la partición de arranque");
    }
    persist::raw_write(kind, lba, n as u32, data)
}

impl Vol {
    fn mount() -> Result<Self, &'static str> {
        if !available() {
            return Err("OrbytOS no está instalado en un disco");
        }
        let kind = persist::disk();
        let (esp_first, esp_last) = persist::esp();
        let mut bpb = vec![0u8; 512];
        persist::raw_read(kind, esp_first, 1, &mut bpb)?;
        if &bpb[82..90] != b"FAT32   " || le16(&bpb, 11) != 512 || bpb[13] == 0 {
            return Err("la partición de arranque no es la FAT32 de OrbytOS");
        }
        let spc = bpb[13] as u64;
        let fats = bpb[16] as u64;
        let fat_sectors = le32(&bpb, 36) as u64;
        let total = (le32(&bpb, 32) as u64).min(esp_last + 1 - esp_first);
        let fat_lba = esp_first + le16(&bpb, 14) as u64;
        let data_lba = fat_lba + fats * fat_sectors;
        let used = data_lba - esp_first;
        if fats == 0 || fat_sectors == 0 || used >= total {
            return Err("partición de arranque dañada");
        }
        let clusters = ((total - used) / spc).min(fat_sectors * 128 - 2) as u32;
        let mut fat = vec![0u8; fat_sectors as usize * 512];
        persist::raw_read(kind, fat_lba, fat_sectors as u32, &mut fat)?;
        Ok(Self {
            kind,
            spc,
            fat_lba,
            fats,
            fat_sectors,
            data_lba,
            fsinfo_lba: esp_first + le16(&bpb, 48) as u64,
            root: le32(&bpb, 44),
            fat,
            clusters,
        })
    }

    fn valid(&self, c: u32) -> bool {
        c >= 2 && c < self.clusters + 2
    }

    fn get(&self, c: u32) -> u32 {
        le32(&self.fat, c as usize * 4) & 0x0FFF_FFFF
    }

    fn set(&mut self, c: u32, v: u32) {
        let o = c as usize * 4;
        let n = (le32(&self.fat, o) & 0xF000_0000) | (v & 0x0FFF_FFFF);
        self.fat[o..o + 4].copy_from_slice(&n.to_le_bytes());
    }

    fn lba(&self, c: u32) -> u64 {
        self.data_lba + (c as u64 - 2) * self.spc
    }

    fn cluster_bytes(&self) -> usize {
        self.spc as usize * 512
    }

    /// The clusters of a file; an error if the chain is broken.
    fn chain(&self, first: u32) -> Result<Vec<u32>, &'static str> {
        let mut out = Vec::new();
        let mut c = first;
        loop {
            if !self.valid(c) || out.len() > self.clusters as usize {
                return Err("tabla de archivos dañada");
            }
            out.push(c);
            c = self.get(c);
            if c >= 0x0FFF_FFF8 {
                return Ok(out);
            }
        }
    }

    fn free_chain(&mut self, first: u32) {
        if let Ok(list) = self.chain(first) {
            for c in list {
                self.set(c, 0);
            }
        }
    }

    /// Finds free clusters (without marking them).
    fn find_free(&self, n: usize) -> Result<Vec<u32>, &'static str> {
        let v: Vec<u32> = (2..self.clusters + 2).filter(|&c| self.get(c) == 0).take(n).collect();
        if v.len() < n {
            return Err("no hay sitio en la partición de arranque");
        }
        Ok(v)
    }

    fn link(&mut self, list: &[u32]) {
        for (i, &c) in list.iter().enumerate() {
            self.set(c, list.get(i + 1).copied().unwrap_or(EOC));
        }
    }

    /// Writes every copy of the FAT and marks the free-space hint as unknown.
    fn flush_fat(&self) -> Result<(), &'static str> {
        for i in 0..self.fats {
            write_at(self.kind, self.fat_lba + i * self.fat_sectors, &self.fat)?;
        }
        let mut s = vec![0u8; 512];
        persist::raw_read(self.kind, self.fsinfo_lba, 1, &mut s)?;
        if le32(&s, 0) == 0x4161_5252 && le32(&s, 484) == 0x6141_7272 {
            s[488..496].fill(0xFF);
            write_at(self.kind, self.fsinfo_lba, &s)?;
        }
        Ok(())
    }

    /// Calls `f(first LBA, offset in the file, bytes)` for each contiguous run.
    fn runs(
        &self,
        list: &[u32],
        len: usize,
        mut f: impl FnMut(u64, usize, usize) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let cb = self.cluster_bytes();
        let max = (256 / self.spc as usize).max(1);
        let mut i = 0;
        while i < list.len() && i * cb < len {
            let mut n = 1;
            while n < max && i + n < list.len() && list[i + n] == list[i] + n as u32 {
                n += 1;
            }
            f(self.lba(list[i]), i * cb, n * cb)?;
            i += n;
        }
        Ok(())
    }

    fn write_file(&self, list: &[u32], data: &[u8]) -> Result<(), &'static str> {
        self.runs(list, data.len(), |lba, off, n| {
            let end = (off + n).min(data.len());
            if end - off == n {
                write_at(self.kind, lba, &data[off..end])
            } else {
                let mut b = vec![0u8; n];
                b[..end - off].copy_from_slice(&data[off..end]);
                write_at(self.kind, lba, &b)
            }
        })
    }

    /// True if the disk really holds `data` in these clusters.
    fn verify_file(&self, list: &[u32], data: &[u8]) -> Result<bool, &'static str> {
        let mut same = true;
        self.runs(list, data.len(), |lba, off, n| {
            let mut b = vec![0u8; n];
            persist::raw_read(self.kind, lba, (n / 512) as u32, &mut b)?;
            let end = (off + n).min(data.len());
            same &= b[..end - off] == data[off..end];
            Ok(())
        })?;
        Ok(same)
    }

    /// Finds an entry of a directory: (sector LBA, sector, offset).
    fn find(&self, dir: u32, name: &[u8; 11]) -> Result<(u64, Vec<u8>, usize), &'static str> {
        for c in self.chain(dir)? {
            for s in 0..self.spc {
                let lba = self.lba(c) + s;
                let mut b = vec![0u8; 512];
                persist::raw_read(self.kind, lba, 1, &mut b)?;
                if let Some(o) = entry(&b, name) {
                    return Ok((lba, b, o));
                }
                if b.chunks(32).any(|e| e[0] == 0) {
                    return Err("falta el archivo de arranque");
                }
            }
        }
        Err("falta el archivo de arranque")
    }

    fn boot_dir(&self) -> Result<BootDir, &'static str> {
        let (_, s, o) = self.find(self.root, NAME_EFI)?;
        let (_, s, o) = self.find(first_cluster(&s[o..]), NAME_BOOT)?;
        let (lba, data, _) = self.find(first_cluster(&s[o..]), NAME_MAIN)?;
        Ok(BootDir { lba, data })
    }
}

fn first_cluster(e: &[u8]) -> u32 {
    (le16(e, 20) << 16) | le16(e, 26)
}

/// Offset of the entry `name` in a directory sector (long-name and volume entries skipped).
fn entry(sector: &[u8], name: &[u8; 11]) -> Option<usize> {
    for (i, e) in sector.chunks(32).enumerate() {
        if e[0] == 0 {
            return None;
        }
        if &e[..11] == name && e[11] & 0x08 == 0 {
            return Some(i * 32);
        }
    }
    None
}

impl BootDir {
    /// (first cluster, size) of a file in this sector.
    fn file(&self, name: &[u8; 11]) -> Option<(u32, u32)> {
        let o = entry(&self.data, name)?;
        Some((first_cluster(&self.data[o..]), le32(&self.data, o + 28)))
    }

    fn put(&mut self, name: &[u8; 11], cluster: u32, size: u32) -> Result<(), &'static str> {
        let main = entry(&self.data, NAME_MAIN).ok_or("falta el archivo de arranque")?;
        let o = match entry(&self.data, name) {
            Some(o) => o,
            None => {
                let free = self
                    .data
                    .chunks(32)
                    .position(|e| e[0] == 0 || e[0] == 0xE5)
                    .ok_or("la carpeta de arranque está llena")?
                    * 32;
                // Dates and attributes like BOOTX64.EFI's.
                self.data.copy_within(main..main + 32, free);
                self.data[free..free + 11].copy_from_slice(name);
                free
            }
        };
        self.data[o + 20..o + 22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
        self.data[o + 26..o + 28].copy_from_slice(&(cluster as u16).to_le_bytes());
        self.data[o + 28..o + 32].copy_from_slice(&size.to_le_bytes());
        Ok(())
    }

    fn remove(&mut self, name: &[u8; 11]) {
        if let Some(o) = entry(&self.data, name) {
            self.data[o] = 0xE5;
        }
    }

    fn write(&self, kind: u8) -> Result<(), &'static str> {
        write_at(kind, self.lba, &self.data)
    }
}

/// True if this system runs from an OrbytOS disk it can update.
pub fn available() -> bool {
    !cfg!(target_arch = "wasm32") && persist::available()
}

fn read_state(vol: &Vol, dir: &BootDir) -> Option<(u64, TrialState)> {
    let (c, _) = dir.file(NAME_STATE)?;
    if !vol.valid(c) {
        return None;
    }
    let mut b = vec![0u8; 512];
    persist::raw_read(vol.kind, vol.lba(c), 1, &mut b).ok()?;
    Some((vol.lba(c), TrialState::parse(&b)?))
}

/// Installs `efi` (its signature already checked by the caller) for the next start.
pub fn install(efi: &[u8], build: u32) -> Result<(), &'static str> {
    if efi.len() < 4096 || &efi[..2] != b"MZ" {
        return Err("la actualización no es un sistema de OrbytOS");
    }
    if build <= version::BUILD {
        return Err("la actualización no es más nueva que este sistema");
    }
    if INSTALLING.swap(true, Ordering::AcqRel) {
        return Err("ya se está instalando una actualización");
    }
    let r = install_inner(efi, build);
    INSTALLING.store(false, Ordering::Release);
    r
}

fn install_inner(efi: &[u8], build: u32) -> Result<(), &'static str> {
    // BOOTPREV.EFI is about to become this system: it must be one that works.
    confirm();
    let mut vol = Vol::mount()?;
    let mut dir = vol.boot_dir()?;
    if let Some((_, st)) = read_state(&vol, &dir) {
        if st.status == TrialStatus::Pending && st.build != version::BUILD {
            return Err("ya hay una actualización instalada: reinicia para usarla");
        }
    }
    let running = dir.file(NAME_MAIN).ok_or("falta el archivo de arranque")?;
    // The system before this one makes room for the new one.
    if let Some((c, _)) = dir.file(NAME_PREV) {
        dir.remove(NAME_PREV);
        dir.write(vol.kind)?;
        if c != running.0 {
            vol.free_chain(c);
            vol.flush_fat()?;
        }
    }

    let n = efi.len().div_ceil(vol.cluster_bytes());
    let old_state = dir.file(NAME_STATE).map(|(c, _)| c).filter(|&c| vol.valid(c));
    let mut list = vol.find_free(n + 1)?;
    let spare = list.pop().ok_or("no hay sitio en la partición de arranque")?;
    vol.write_file(&list, efi)?;
    if !vol.verify_file(&list, efi)? {
        return Err("el disco no ha guardado bien la actualización");
    }
    vol.link(&list);
    let state = old_state.unwrap_or(spare);
    if old_state.is_none() {
        vol.set(state, EOC);
    }
    vol.flush_fat()?;
    let mut sec = [0u8; 512];
    TrialState { status: TrialStatus::Pending, attempts: 0, build, prev_size: running.1 }.encode(&mut sec);
    write_at(vol.kind, vol.lba(state), &sec)?;

    // The switch: one sector.
    dir.put(NAME_PREV, running.0, running.1)?;
    dir.put(NAME_STATE, state, 512)?;
    dir.put(NAME_MAIN, list[0], efi.len() as u32)?;
    dir.write(vol.kind)?;
    crate::serial_println!(
        "[UPDATE] Compilación {} instalada ({} bytes); la {} queda de reserva",
        build,
        efi.len(),
        version::BUILD
    );
    Ok(())
}

/// What the start-up check found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BootOutcome {
    Normal,
    /// First starts of an update that has not been confirmed yet.
    OnTrial,
    /// The update with this build number did not start: the previous system is back.
    RolledBack(u32),
}

/// Call once the disks are ready. Finishes a rollback decided by the UEFI entry.
pub fn check_boot() -> BootOutcome {
    if !available() {
        return BootOutcome::Normal;
    }
    check_boot_inner().unwrap_or_else(|e| {
        crate::serial_println!("[UPDATE] No se pudo comprobar el arranque: {}", e);
        BootOutcome::Normal
    })
}

fn check_boot_inner() -> Result<BootOutcome, &'static str> {
    let mut vol = Vol::mount()?;
    let mut dir = vol.boot_dir()?;
    let Some((_, st)) = read_state(&vol, &dir) else {
        return Ok(BootOutcome::Normal);
    };
    let mine = st.build == version::BUILD;
    match st.status {
        TrialStatus::Pending if mine => {
            ON_TRIAL.store(true, Ordering::Release);
            crate::serial_println!("[UPDATE] Compilación {} a prueba (arranque {})", st.build, st.attempts);
            Ok(BootOutcome::OnTrial)
        }
        TrialStatus::Failed if !mine => {
            let (Some(bad), Some(prev)) = (dir.file(NAME_MAIN), dir.file(NAME_PREV)) else {
                return Ok(BootOutcome::Normal);
            };
            let state = dir.file(NAME_STATE).map(|f| f.0);
            // One sector again: this system becomes BOOTX64.EFI and UPDATE.STA disappears.
            dir.put(NAME_MAIN, prev.0, prev.1)?;
            dir.remove(NAME_PREV);
            dir.remove(NAME_STATE);
            dir.write(vol.kind)?;
            if bad.0 != prev.0 {
                vol.free_chain(bad.0);
            }
            if let Some(c) = state {
                vol.free_chain(c);
            }
            vol.flush_fat()?;
            crate::serial_println!(
                "[UPDATE] La compilación {} no arrancaba: vuelve la {}",
                st.build,
                version::BUILD
            );
            Ok(BootOutcome::RolledBack(st.build))
        }
        _ => Ok(BootOutcome::Normal),
    }
}

/// True while this system is an update that has not reached a working desktop yet.
pub fn on_trial() -> bool {
    ON_TRIAL.load(Ordering::Acquire)
}

/// The desktop works: keep this update.
pub fn confirm() {
    if !ON_TRIAL.swap(false, Ordering::AcqRel) {
        return;
    }
    match confirm_inner() {
        Ok(()) => crate::serial_println!("[UPDATE] Compilación {} confirmada", version::BUILD),
        Err(e) => {
            ON_TRIAL.store(true, Ordering::Release);
            crate::serial_println!("[UPDATE] No se pudo confirmar la actualización: {}", e);
        }
    }
}

fn confirm_inner() -> Result<(), &'static str> {
    let vol = Vol::mount()?;
    let dir = vol.boot_dir()?;
    let (lba, mut st) = read_state(&vol, &dir).ok_or("falta UPDATE.STA")?;
    if st.build != version::BUILD || st.status != TrialStatus::Pending {
        return Ok(());
    }
    st.status = TrialStatus::Confirmed;
    let mut b = [0u8; 512];
    st.encode(&mut b);
    write_at(vol.kind, lba, &b)
}
