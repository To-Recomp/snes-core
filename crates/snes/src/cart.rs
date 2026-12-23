//! Cartridge: header detection (LoROM / HiROM / ExHiROM), address mapping, SRAM.
//!
//! The memory map is resolved once into a table of 8 KiB pages (`addr >> 13`, 2048 entries) so the
//! per-access cost on the bus is one table lookup.

/// Cartridge address-decoding scheme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapMode {
    LoRom,
    HiRom,
    ExHiRom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    Ntsc,
    Pal,
}

/// Facts read from the internal ROM header.
#[derive(Clone, Debug)]
pub struct CartInfo {
    pub title: String,
    pub map: MapMode,
    /// ROM image size in bytes (copier header stripped).
    pub rom_size: usize,
    /// Battery RAM size in bytes (0 = none).
    pub sram_size: usize,
    pub region: Region,
    /// Destination code byte ($FFD9).
    pub country: u8,
    /// Map-mode byte bit 4 (header advertises FastROM).
    pub fast_rom: bool,
    /// Checksum complement and checksum add up to $FFFF.
    pub checksum_ok: bool,
    /// Cartridge type byte ($FFD6).
    pub chipset: u8,
    /// Reset vector ($FFFC) as stored in the header.
    pub reset_vector: u16,
    /// A 512 byte copier header was present and removed.
    pub had_copier_header: bool,
}

/// What an 8 KiB page of the 24-bit address space is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    /// Nothing drives the bus.
    Open,
    /// System area of banks $00-$3F/$80-$BF ($2000-$5FFF I/O); `wram` marks the $0000-$1FFF mirror.
    Io,
    /// Work RAM; value = byte offset of the page start in the 128 KiB.
    Wram(u32),
    /// ROM; value = byte offset of the page start in the ROM image (already mirrored into range).
    Rom(u32),
    /// Battery RAM; value = logical offset (masked by the SRAM size on access).
    Sram(u32),
}

#[derive(Clone)]
pub struct Cartridge {
    pub info: CartInfo,
    rom: std::sync::Arc<[u8]>,
    sram: Vec<u8>,
    sram_mask: usize,
    pages: Vec<Page>,
}

/// Fold a logical ROM offset into a ROM of `len` bytes. Power-of-two sizes simply wrap; otherwise
/// the tail beyond the largest power of two is mirrored over the address range above it
/// (e.g. 6 MiB: $600000-$7FFFFF mirror $400000-$5FFFFF).
pub fn mirror_rom(mut off: usize, len: usize) -> usize {
    if len.is_power_of_two() {
        return off & (len - 1);
    }
    let span = len.next_power_of_two();
    off &= span - 1;
    if off < len {
        return off;
    }
    let big = span / 2;
    let tail = len - big;
    big + (off - big) % tail
}

fn plausible_title(t: &[u8]) -> bool {
    t.iter()
        .all(|&b| (0x20..=0x7E).contains(&b) || (0xA0..=0xDF).contains(&b) || b == 0)
}

/// Header plausibility score of the candidate header at `base`.
fn score(data: &[u8], base: usize, map: MapMode) -> i32 {
    if base + 0x40 > data.len() {
        return i32::MIN;
    }
    let h = &data[base..base + 0x40];
    let le16 = |o: usize| h[o] as u16 | (h[o + 1] as u16) << 8;
    let mut s = 0;
    if le16(0x1C) ^ le16(0x1E) == 0xFFFF {
        s += 4;
    }
    let mode = h[0x15];
    if mode & 0xE0 == 0x20 {
        s += 1;
    }
    let want = match map {
        MapMode::LoRom => 0,
        MapMode::HiRom => 1,
        MapMode::ExHiRom => 5,
    };
    if mode & 0x0F == want {
        s += 3;
    }
    if le16(0x3C) >= 0x8000 {
        s += 2;
    } else {
        s -= 4;
    }
    if plausible_title(&h[0..21]) {
        s += 1;
    } else {
        s -= 2;
    }
    let rom_kb = h[0x17];
    if (7..=0x0E).contains(&rom_kb) {
        let sz = 1024usize << rom_kb;
        if sz >= data.len() / 2 && sz <= data.len() * 2 {
            s += 1;
        }
    }
    if h[0x18] <= 8 {
        s += 1;
    } else {
        s -= 1;
    }
    if h[0x19] <= 0x14 {
        s += 1;
    }
    s
}

fn region_of(country: u8) -> Region {
    match country {
        0x02..=0x0C | 0x11 => Region::Pal,
        _ => Region::Ntsc,
    }
}

impl Cartridge {
    /// Parse a ROM image with or without a 512 byte copier header. `sram` initialises battery RAM
    /// (truncated or zero-extended to the header's size).
    pub fn new(mut data: Vec<u8>, sram: Option<&[u8]>) -> Result<Cartridge, String> {
        let had_copier_header = data.len() & 0x7FFF == 0x200;
        if had_copier_header {
            data.drain(..0x200);
        }
        if data.len() < 0x8000 {
            return Err(format!("ROM too small ({} bytes)", data.len()));
        }
        let mut best: Option<(i32, MapMode, usize)> = None;
        let cands: [(MapMode, usize); 3] = [
            (MapMode::ExHiRom, 0x40FFC0),
            (MapMode::HiRom, 0xFFC0),
            (MapMode::LoRom, 0x7FC0),
        ];
        for (map, base) in cands {
            if map == MapMode::ExHiRom && data.len() <= 0x400000 {
                continue;
            }
            let s = score(&data, base, map);
            if s != i32::MIN && best.map_or(true, |b| s > b.0) {
                best = Some((s, map, base));
            }
        }
        let (s, map, base) = best.ok_or("no SNES header found")?;
        if s < 3 {
            return Err(format!("no plausible SNES header (best score {s})"));
        }
        let h = &data[base..base + 0x40];
        let title: String = h[0..21]
            .iter()
            .map(|&b| {
                if (0x20..0x7F).contains(&b) {
                    b as char
                } else if b == 0 {
                    ' '
                } else {
                    '?'
                }
            })
            .collect();
        let sram_size = if h[0x18] == 0 {
            0
        } else {
            1024usize << h[0x18].min(7)
        };
        let info = CartInfo {
            title: title.trim_end().to_string(),
            map,
            rom_size: data.len(),
            sram_size,
            region: region_of(h[0x19]),
            country: h[0x19],
            fast_rom: h[0x15] & 0x10 != 0,
            checksum_ok: (h[0x1C] as u16 | (h[0x1D] as u16) << 8)
                ^ (h[0x1E] as u16 | (h[0x1F] as u16) << 8)
                == 0xFFFF,
            chipset: h[0x16],
            reset_vector: h[0x3C] as u16 | (h[0x3D] as u16) << 8,
            had_copier_header,
        };
        let mut c = Cartridge {
            info,
            rom: data.into(),
            sram: vec![0; sram_size],
            sram_mask: sram_size.wrapping_sub(1),
            pages: Vec::new(),
        };
        if let Some(s) = sram {
            c.load_sram(s);
        }
        c.build_pages();
        Ok(c)
    }

    /// Copy `data` into battery RAM (as much as fits).
    pub fn load_sram(&mut self, data: &[u8]) {
        let n = data.len().min(self.sram.len());
        self.sram[..n].copy_from_slice(&data[..n]);
    }

    /// Battery RAM, for save states (ROM, mapping and header are fixed by the cartridge itself).
    pub fn state(&mut self, s: &mut dyn snes_state::Stream) {
        let Cartridge {
            info: _,
            rom: _,
            sram,
            sram_mask: _,
            pages: _,
        } = self;
        s.bytes(sram);
    }

    /// FNV-1a of the ROM image: ties a save state to the cartridge it was taken on.
    pub fn rom_fingerprint(&self) -> u64 {
        self.rom.iter().fold(0xcbf29ce484222325u64, |h, &b| {
            (h ^ b as u64).wrapping_mul(0x100000001b3)
        })
    }

    pub fn sram(&self) -> &[u8] {
        &self.sram
    }

    /// Logical ROM offset -> page descriptor (mirrored into the image).
    fn rom_page(&self, logical: usize) -> Page {
        Page::Rom(mirror_rom(logical, self.rom.len()) as u32)
    }

    fn build_pages(&mut self) {
        let has_sram = !self.sram.is_empty();
        let map = self.info.map;
        let mut pages = vec![Page::Open; 2048];
        for bank in 0usize..256 {
            for p in 0usize..8 {
                let off = p * 0x2000;
                let upper = p >= 4;
                let page = match bank {
                    0x7E => Page::Wram(off as u32),
                    0x7F => Page::Wram(0x10000 + off as u32),
                    0x00..=0x3F | 0x80..=0xBF => match p {
                        0 => Page::Wram(0),
                        1 | 2 => Page::Io,
                        3 => {
                            if has_sram && map != MapMode::LoRom && (bank & 0x7F) >= 0x20 {
                                Page::Sram(((bank & 0x1F) * 0x2000) as u32)
                            } else {
                                Page::Open
                            }
                        }
                        _ => {
                            let b = bank & 0x7F;
                            match map {
                                MapMode::LoRom => self.rom_page(b * 0x8000 + (off - 0x8000)),
                                MapMode::HiRom => self.rom_page(b * 0x10000 + off),
                                MapMode::ExHiRom => {
                                    if bank < 0x80 {
                                        self.rom_page(0x400000 + b * 0x10000 + off)
                                    } else {
                                        self.rom_page(b * 0x10000 + off)
                                    }
                                }
                            }
                        }
                    },
                    _ => {
                        // $40-$7D and $C0-$FF
                        let b = bank & 0x3F;
                        match map {
                            MapMode::LoRom => {
                                let b7 = bank & 0x7F;
                                if b7 >= 0x70 && !upper && has_sram {
                                    Page::Sram(((b7 - 0x70) * 0x8000 + off) as u32)
                                } else {
                                    self.rom_page(b7 * 0x8000 + (off & 0x7FFF))
                                }
                            }
                            MapMode::HiRom => self.rom_page(b * 0x10000 + off),
                            MapMode::ExHiRom => {
                                if bank < 0x80 {
                                    self.rom_page(0x400000 + b * 0x10000 + off)
                                } else {
                                    self.rom_page(b * 0x10000 + off)
                                }
                            }
                        }
                    }
                };
                pages[bank * 8 + p] = page;
            }
        }
        self.pages = pages;
    }

    #[inline]
    pub fn page(&self, addr: u32) -> Page {
        self.pages[((addr >> 13) & 0x7FF) as usize]
    }

    #[inline]
    pub fn rom_byte(&self, page_base: u32, addr: u32) -> u8 {
        self.rom[page_base as usize + (addr & 0x1FFF) as usize]
    }

    #[inline]
    pub fn sram_byte(&self, page_base: u32, addr: u32) -> u8 {
        self.sram[(page_base as usize + (addr & 0x1FFF) as usize) & self.sram_mask]
    }

    /// Returns true when the stored byte changed.
    #[inline]
    pub fn sram_write(&mut self, page_base: u32, addr: u32, v: u8) -> bool {
        let i = (page_base as usize + (addr & 0x1FFF) as usize) & self.sram_mask;
        let changed = self.sram[i] != v;
        self.sram[i] = v;
        changed
    }

    pub fn rom(&self) -> &[u8] {
        &self.rom
    }

    /// ROM image offset of the byte a CPU access to `addr` (24-bit) reads, or None when `addr` is not ROM.
    pub fn rom_offset(&self, addr: u32) -> Option<u32> {
        match self.page(addr) {
            Page::Rom(b) => Some(b + (addr & 0x1FFF)),
            _ => None,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Synthetic ROM with a valid header for `map` at the right place.
    pub(crate) fn make_rom(map: MapMode, len: usize, sram_kb_exp: u8, title: &str) -> Vec<u8> {
        let mut rom = vec![0u8; len];
        // fill each 8K page with its index so mapping can be identified: byte = (offset >> 13) as u8
        for (i, b) in rom.iter_mut().enumerate() {
            *b = ((i >> 13) & 0xFF) as u8;
        }
        let base = match map {
            MapMode::LoRom => 0x7FC0,
            MapMode::HiRom => 0xFFC0,
            MapMode::ExHiRom => 0x40FFC0,
        };
        let h = &mut rom[base..base + 0x40];
        h.fill(0);
        for (i, c) in title.bytes().enumerate().take(21) {
            h[i] = c;
        }
        h[0x15] = match map {
            MapMode::LoRom => 0x20,
            MapMode::HiRom => 0x21,
            MapMode::ExHiRom => 0x25,
        };
        h[0x16] = if sram_kb_exp > 0 { 0x02 } else { 0x00 };
        h[0x17] = (len.trailing_zeros() as u8).saturating_sub(10)
            + if len.is_power_of_two() { 0 } else { 1 };
        h[0x18] = sram_kb_exp;
        h[0x19] = 0;
        h[0x1C] = 0x34;
        h[0x1D] = 0x12;
        h[0x1E] = 0xCB;
        h[0x1F] = 0xED;
        h[0x3C] = 0x00;
        h[0x3D] = 0x80;
        rom
    }
    pub(crate) use make_rom as make;

    #[test]
    fn detects_lorom() {
        let c = Cartridge::new(make(MapMode::LoRom, 0x100000, 3, "LOROM TEST"), None).unwrap();
        assert_eq!(c.info.map, MapMode::LoRom);
        assert_eq!(c.info.title, "LOROM TEST");
        assert_eq!(c.info.sram_size, 8192);
        assert!(c.info.checksum_ok);
        assert_eq!(c.info.region, Region::Ntsc);
    }

    #[test]
    fn detects_hirom() {
        let c = Cartridge::new(make(MapMode::HiRom, 0x200000, 0, "HIROM TEST"), None).unwrap();
        assert_eq!(c.info.map, MapMode::HiRom);
        assert_eq!(c.info.sram_size, 0);
    }

    #[test]
    fn detects_exhirom() {
        let c = Cartridge::new(make(MapMode::ExHiRom, 0x600000, 3, "EXHIROM TEST"), None).unwrap();
        assert_eq!(c.info.map, MapMode::ExHiRom);
        assert_eq!(c.info.rom_size, 0x600000);
    }

    #[test]
    fn strips_copier_header() {
        let rom = make(MapMode::HiRom, 0x100000, 0, "COPIER");
        let mut with = vec![0xAAu8; 0x200];
        with.extend_from_slice(&rom);
        let c = Cartridge::new(with, None).unwrap();
        assert!(c.info.had_copier_header);
        assert_eq!(c.info.map, MapMode::HiRom);
        assert_eq!(c.info.rom_size, 0x100000);
        assert_eq!(c.info.title, "COPIER");
        // reset vector in file is unchanged after the strip
        assert_eq!(c.info.reset_vector, 0x8000);
    }

    #[test]
    fn rejects_garbage() {
        assert!(Cartridge::new(vec![0x55; 0x10000], None).is_err());
        assert!(Cartridge::new(vec![0; 100], None).is_err());
    }

    fn page_off(c: &Cartridge, addr: u32) -> Option<u32> {
        match c.page(addr) {
            Page::Rom(b) => Some(b + (addr & 0x1FFF)),
            _ => None,
        }
    }

    #[test]
    fn exhirom_map() {
        let c = Cartridge::new(make(MapMode::ExHiRom, 0x600000, 3, "EX"), None).unwrap();
        // $C0-$FF full banks -> ROM $000000.. (first 4 MiB)
        assert_eq!(page_off(&c, 0xC0_0000), Some(0));
        assert_eq!(page_off(&c, 0xC1_2345), Some(0x1_2345));
        assert_eq!(page_off(&c, 0xFF_FFFF), Some(0x3F_FFFF));
        // $40-$7D -> ROM $400000..
        assert_eq!(page_off(&c, 0x40_0000), Some(0x40_0000));
        assert_eq!(page_off(&c, 0x5F_FFFF), Some(0x5F_FFFF));
        // beyond the 6 MiB image mirrors the last 2 MiB: $60:0000 == $40:0000
        assert_eq!(page_off(&c, 0x60_0000), Some(0x40_0000));
        assert_eq!(page_off(&c, 0x7D_8000), Some(0x5D_8000));
        // $00-$3F upper halves -> $400000 + bank*64K + addr ($00:FFFC is the header vector at $40FFFC)
        assert_eq!(page_off(&c, 0x00_FFFC), Some(0x40_FFFC));
        assert_eq!(page_off(&c, 0x01_8000), Some(0x41_8000));
        // $80-$BF upper halves -> $000000 + (bank-$80)*64K + addr
        assert_eq!(page_off(&c, 0x80_8000), Some(0x00_8000));
        assert_eq!(page_off(&c, 0xBF_FFFF), Some(0x3F_FFFF));
        // lower halves of system banks are not ROM
        assert_eq!(page_off(&c, 0x00_0000), None);
        assert_eq!(c.page(0x00_2100), Page::Io);
        assert_eq!(c.page(0x7E_0000), Page::Wram(0));
        assert_eq!(c.page(0x7F_E000), Page::Wram(0x1E000));
        // SRAM window
        assert!(matches!(c.page(0x20_6000), Page::Sram(0)));
        assert!(matches!(c.page(0x3F_7FFF), Page::Sram(0x3E000)));
        assert!(matches!(c.page(0xA0_6000), Page::Sram(0)));
        assert_eq!(c.page(0x10_6000), Page::Open);
    }

    #[test]
    fn hirom_map() {
        let c = Cartridge::new(make(MapMode::HiRom, 0x200000, 3, "HI"), None).unwrap();
        assert_eq!(page_off(&c, 0xC0_0000), Some(0));
        assert_eq!(page_off(&c, 0xDF_FFFF), Some(0x1F_FFFF));
        // 2 MiB ROM mirrors in the remaining banks
        assert_eq!(page_off(&c, 0xE0_0000), Some(0));
        assert_eq!(page_off(&c, 0x40_1234), Some(0x1234));
        assert_eq!(page_off(&c, 0x00_8000), Some(0x8000));
        assert_eq!(page_off(&c, 0x3F_FFFF), Some(0x1F_FFFF));
    }

    #[test]
    fn lorom_map() {
        let c = Cartridge::new(make(MapMode::LoRom, 0x100000, 3, "LO"), None).unwrap();
        assert_eq!(page_off(&c, 0x00_8000), Some(0));
        assert_eq!(page_off(&c, 0x01_8000), Some(0x8000));
        assert_eq!(page_off(&c, 0x80_FFFF), Some(0x7FFF));
        assert_eq!(page_off(&c, 0x40_0000), Some(0));
        assert!(matches!(c.page(0x70_0000), Page::Sram(0)));
        assert!(matches!(c.page(0xF0_0000), Page::Sram(0)));
        assert_eq!(page_off(&c, 0x70_8000), Some(0x8_0000));
    }

    #[test]
    fn mirror_non_pow2() {
        assert_eq!(mirror_rom(0x7F_FFFF, 0x60_0000), 0x5F_FFFF);
        assert_eq!(mirror_rom(0x60_0000, 0x60_0000), 0x40_0000);
        assert_eq!(mirror_rom(0x3F_FFFF, 0x60_0000), 0x3F_FFFF);
    }

    #[test]
    fn sram_round_trip_and_mask() {
        let mut c =
            Cartridge::new(make(MapMode::LoRom, 0x100000, 1, "S"), Some(&[1, 2, 3])).unwrap();
        assert_eq!(c.sram().len(), 2048);
        assert_eq!(&c.sram()[..4], &[1, 2, 3, 0]);
        let Page::Sram(b) = c.page(0x70_0000) else {
            panic!()
        };
        assert!(c.sram_write(b, 0x70_0005, 9));
        assert!(!c.sram_write(b, 0x70_0005, 9));
        // 2 KiB mirrored across the 32 KiB window
        assert_eq!(c.sram_byte(b, 0x70_0005), 9);
        let Page::Sram(b2) = c.page(0x70_2000) else {
            panic!()
        };
        assert_eq!(c.sram_byte(b2, 0x70_2005), 9);
    }
}
