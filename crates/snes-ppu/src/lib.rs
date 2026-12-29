//! S-PPU1/2: registers $2100-$213F and per-scanline rendering.
//!
//! The machine talks to the PPU only through [`Ppu::write`] / [`Ppu::read`] (VRAM, CGRAM and OAM are reached
//! through their data registers, exactly as DMA does on hardware), [`Ppu::latch_counters`],
//! [`Ppu::set_vblank`] and [`Ppu::render_scanline`].

mod render;
pub use render::{HqOut, WIDE_EXTRA};
#[cfg(test)]
mod render_ref;
#[cfg(test)]
mod tests;

pub const WIDTH: usize = 256;
pub const HEIGHT: usize = 239;

const VRAM_WORDS: usize = 0x8000;

#[derive(Clone, PartialEq)]
pub struct Ppu {
    vram: Vec<u16>,
    cgram: [u16; 256],
    oam: [u8; 544],

    inidisp: u8,
    obsel: u8,
    /// OAM word-address reload value (9 bits) written through $2102/$2103.
    oam_reload: u16,
    /// Internal OAM byte address (10 bits).
    oam_addr: u16,
    oam_latch: u8,
    oam_rotate: bool,

    bgmode: u8,
    mosaic: u8,
    bgsc: [u8; 4],
    /// Character base of each BG in words.
    bgnba: [u8; 4],
    hofs: [u16; 4],
    vofs: [u16; 4],
    bgofs_latch: u8,
    bghofs_latch: u8,

    vmain: u8,
    vmadd: u16,
    vram_buf: u16,

    m7sel: u8,
    m7a: u16,
    m7b: u16,
    m7c: u16,
    m7d: u16,
    m7x: u16,
    m7y: u16,
    m7hofs: u16,
    m7vofs: u16,
    m7_latch: u8,

    cgadd: u8,
    cg_latch: u8,
    cg_wr_hi: bool,
    cg_rd_hi: bool,

    w12sel: u8,
    w34sel: u8,
    wobjsel: u8,
    wh: [u8; 4],
    wbglog: u8,
    wobjlog: u8,
    tm: u8,
    ts: u8,
    tmw: u8,
    tsw: u8,
    cgwsel: u8,
    cgadsub: u8,
    /// Fixed color, 5-bit R, G, B.
    fixed: [u8; 3],
    setini: u8,

    ppu1_bus: u8,
    ppu2_bus: u8,
    hcount: u16,
    vcount: u16,
    latched: bool,
    h_rd_hi: bool,
    v_rd_hi: bool,
    range_over: bool,
    time_over: bool,
    field: bool,
    vblank: bool,
}

impl Ppu {
    /// VRAM, CGRAM, OAM and every register and latch, for save states (see `snes-state`).
    pub fn state(&mut self, s: &mut dyn snes_state::Stream) {
        let Ppu {
            vram,
            cgram,
            oam,
            inidisp,
            obsel,
            oam_reload,
            oam_addr,
            oam_latch,
            oam_rotate,
            bgmode,
            mosaic,
            bgsc,
            bgnba,
            hofs,
            vofs,
            bgofs_latch,
            bghofs_latch,
            vmain,
            vmadd,
            vram_buf,
            m7sel,
            m7a,
            m7b,
            m7c,
            m7d,
            m7x,
            m7y,
            m7hofs,
            m7vofs,
            m7_latch,
            cgadd,
            cg_latch,
            cg_wr_hi,
            cg_rd_hi,
            w12sel,
            w34sel,
            wobjsel,
            wh,
            wbglog,
            wobjlog,
            tm,
            ts,
            tmw,
            tsw,
            cgwsel,
            cgadsub,
            fixed,
            setini,
            ppu1_bus,
            ppu2_bus,
            hcount,
            vcount,
            latched,
            h_rd_hi,
            v_rd_hi,
            range_over,
            time_over,
            field,
            vblank,
        } = self;
        s.u16s(vram);
        s.u16s(cgram);
        s.bytes(oam);
        for v in [inidisp, obsel] {
            s.u8(v);
        }
        s.u16(oam_reload);
        s.u16(oam_addr);
        s.u8(oam_latch);
        s.bool(oam_rotate);
        s.u8(bgmode);
        s.u8(mosaic);
        s.bytes(bgsc);
        s.bytes(bgnba);
        s.u16s(hofs);
        s.u16s(vofs);
        s.u8(bgofs_latch);
        s.u8(bghofs_latch);
        s.u8(vmain);
        s.u16(vmadd);
        s.u16(vram_buf);
        s.u8(m7sel);
        for v in [m7a, m7b, m7c, m7d, m7x, m7y, m7hofs, m7vofs] {
            s.u16(v);
        }
        s.u8(m7_latch);
        s.u8(cgadd);
        s.u8(cg_latch);
        s.bool(cg_wr_hi);
        s.bool(cg_rd_hi);
        for v in [w12sel, w34sel, wobjsel] {
            s.u8(v);
        }
        s.bytes(wh);
        for v in [wbglog, wobjlog, tm, ts, tmw, tsw, cgwsel, cgadsub] {
            s.u8(v);
        }
        s.bytes(fixed);
        s.u8(setini);
        s.u8(ppu1_bus);
        s.u8(ppu2_bus);
        s.u16(hcount);
        s.u16(vcount);
        for v in [
            latched, h_rd_hi, v_rd_hi, range_over, time_over, field, vblank,
        ] {
            s.bool(v);
        }
    }

    pub fn new() -> Self {
        Ppu {
            vram: vec![0; VRAM_WORDS],
            cgram: [0; 256],
            oam: [0; 544],
            inidisp: 0x80,
            obsel: 0,
            oam_reload: 0,
            oam_addr: 0,
            oam_latch: 0,
            oam_rotate: false,
            bgmode: 0,
            mosaic: 0,
            bgsc: [0; 4],
            bgnba: [0; 4],
            hofs: [0; 4],
            vofs: [0; 4],
            bgofs_latch: 0,
            bghofs_latch: 0,
            vmain: 0,
            vmadd: 0,
            vram_buf: 0,
            m7sel: 0,
            m7a: 0,
            m7b: 0,
            m7c: 0,
            m7d: 0,
            m7x: 0,
            m7y: 0,
            m7hofs: 0,
            m7vofs: 0,
            m7_latch: 0,
            cgadd: 0,
            cg_latch: 0,
            cg_wr_hi: false,
            cg_rd_hi: false,
            w12sel: 0,
            w34sel: 0,
            wobjsel: 0,
            wh: [0; 4],
            wbglog: 0,
            wobjlog: 0,
            tm: 0,
            ts: 0,
            tmw: 0,
            tsw: 0,
            cgwsel: 0,
            cgadsub: 0,
            fixed: [0; 3],
            setini: 0,
            ppu1_bus: 0,
            ppu2_bus: 0,
            hcount: 0,
            vcount: 0,
            latched: false,
            h_rd_hi: false,
            v_rd_hi: false,
            range_over: false,
            time_over: false,
            field: false,
            vblank: false,
        }
    }

    /// VRAM word address after the VMAIN translation mode.
    fn vram_index(&self) -> usize {
        let a = self.vmadd & 0x7FFF;
        let t = match (self.vmain >> 2) & 3 {
            0 => a,
            1 => (a & 0xFF00) | ((a & 0x00E0) >> 5) | ((a & 0x001F) << 3),
            2 => (a & 0xFE00) | ((a & 0x01C0) >> 6) | ((a & 0x003F) << 3),
            _ => (a & 0xFC00) | ((a & 0x0380) >> 7) | ((a & 0x007F) << 3),
        };
        (t & 0x7FFF) as usize
    }

    fn vram_step(&self) -> u16 {
        match self.vmain & 3 {
            0 => 1,
            1 => 32,
            _ => 128,
        }
    }

    fn vram_inc(&mut self) {
        self.vmadd = self.vmadd.wrapping_add(self.vram_step()) & 0x7FFF;
    }

    fn reload_vram_buf(&mut self) {
        self.vram_buf = self.vram[self.vram_index()];
    }

    fn oam_index(&self) -> usize {
        if self.oam_addr & 0x200 != 0 {
            512 + (self.oam_addr as usize & 0x1F)
        } else {
            self.oam_addr as usize
        }
    }

    /// $2134-$2136 signed multiply result.
    fn mpy(&self) -> i32 {
        (self.m7a as i16 as i32) * ((self.m7b >> 8) as i8 as i32)
    }

    /// CPU read of $2134-$213F (`reg` = low byte offset from $2100). `open_bus` is the last value on the PPU data bus.
    pub fn read(&mut self, reg: u8, open_bus: u8) -> u8 {
        match reg {
            0x34..=0x36 => {
                let m = self.mpy() as u32;
                let v = (m >> (8 * (reg - 0x34))) as u8;
                self.ppu1_bus = v;
                v
            }
            0x38 => {
                let v = self.oam[self.oam_index()];
                self.oam_addr = (self.oam_addr + 1) & 0x3FF;
                self.ppu1_bus = v;
                v
            }
            0x39 => {
                let v = self.vram_buf as u8;
                if self.vmain & 0x80 == 0 {
                    self.reload_vram_buf();
                    self.vram_inc();
                }
                self.ppu1_bus = v;
                v
            }
            0x3A => {
                let v = (self.vram_buf >> 8) as u8;
                if self.vmain & 0x80 != 0 {
                    self.reload_vram_buf();
                    self.vram_inc();
                }
                self.ppu1_bus = v;
                v
            }
            0x3B => {
                let c = self.cgram[self.cgadd as usize];
                let v = if !self.cg_rd_hi {
                    c as u8
                } else {
                    self.cgadd = self.cgadd.wrapping_add(1);
                    ((c >> 8) as u8 & 0x7F) | (self.ppu2_bus & 0x80)
                };
                self.cg_rd_hi = !self.cg_rd_hi;
                self.ppu2_bus = v;
                v
            }
            0x3C => {
                let v = if !self.h_rd_hi {
                    self.hcount as u8
                } else {
                    ((self.hcount >> 8) as u8 & 1) | (self.ppu2_bus & 0xFE)
                };
                self.h_rd_hi = !self.h_rd_hi;
                self.ppu2_bus = v;
                v
            }
            0x3D => {
                let v = if !self.v_rd_hi {
                    self.vcount as u8
                } else {
                    ((self.vcount >> 8) as u8 & 1) | (self.ppu2_bus & 0xFE)
                };
                self.v_rd_hi = !self.v_rd_hi;
                self.ppu2_bus = v;
                v
            }
            0x3E => {
                let v = (self.time_over as u8) << 7
                    | (self.range_over as u8) << 6
                    | (self.ppu1_bus & 0x10)
                    | 0x01;
                self.ppu1_bus = v;
                v
            }
            0x3F => {
                let v = (self.field as u8) << 7
                    | (self.latched as u8) << 6
                    | (self.ppu2_bus & 0x20)
                    | 0x03;
                self.latched = false;
                self.h_rd_hi = false;
                self.v_rd_hi = false;
                self.ppu2_bus = v;
                v
            }
            // $2137 (the machine latches the counters), $2100-$2133 (write-only), unmapped: open bus.
            _ => open_bus,
        }
    }

    /// CPU/DMA write to $2100-$2133.
    pub fn write(&mut self, reg: u8, v: u8) {
        match reg {
            0x00 => self.inidisp = v,
            0x01 => self.obsel = v,
            0x02 => {
                self.oam_reload = (self.oam_reload & 0x100) | v as u16;
                self.oam_addr = self.oam_reload << 1;
            }
            0x03 => {
                self.oam_reload = (self.oam_reload & 0xFF) | ((v as u16 & 1) << 8);
                self.oam_rotate = v & 0x80 != 0;
                self.oam_addr = self.oam_reload << 1;
            }
            0x04 => {
                let i = self.oam_index();
                if self.oam_addr & 0x200 != 0 {
                    self.oam[i] = v;
                } else if self.oam_addr & 1 == 0 {
                    self.oam_latch = v;
                } else {
                    self.oam[i - 1] = self.oam_latch;
                    self.oam[i] = v;
                }
                self.oam_addr = (self.oam_addr + 1) & 0x3FF;
            }
            0x05 => self.bgmode = v,
            0x06 => self.mosaic = v,
            0x07..=0x0A => self.bgsc[(reg - 7) as usize] = v,
            0x0B => {
                self.bgnba[0] = v & 0xF;
                self.bgnba[1] = v >> 4;
            }
            0x0C => {
                self.bgnba[2] = v & 0xF;
                self.bgnba[3] = v >> 4;
            }
            0x0D..=0x14 => {
                let bg = ((reg - 0x0D) >> 1) as usize;
                if reg & 1 == 1 {
                    // BGnHOFS
                    let val = ((v as u16) << 8)
                        | (self.bgofs_latch & !7) as u16
                        | (self.bghofs_latch & 7) as u16;
                    self.hofs[bg] = val & 0x3FF;
                    self.bgofs_latch = v;
                    self.bghofs_latch = v;
                    if bg == 0 {
                        self.m7hofs = ((v as u16) << 8) | self.m7_latch as u16;
                        self.m7_latch = v;
                    }
                } else {
                    let val = ((v as u16) << 8) | self.bgofs_latch as u16;
                    self.vofs[bg] = val & 0x3FF;
                    self.bgofs_latch = v;
                    if bg == 0 {
                        self.m7vofs = ((v as u16) << 8) | self.m7_latch as u16;
                        self.m7_latch = v;
                    }
                }
            }
            0x15 => self.vmain = v,
            0x16 => {
                self.vmadd = (self.vmadd & 0xFF00) | v as u16;
                self.reload_vram_buf();
            }
            0x17 => {
                self.vmadd = (self.vmadd & 0x00FF) | ((v as u16) << 8);
                self.reload_vram_buf();
            }
            0x18 => {
                let i = self.vram_index();
                self.vram[i] = (self.vram[i] & 0xFF00) | v as u16;
                if self.vmain & 0x80 == 0 {
                    self.vram_inc();
                }
            }
            0x19 => {
                let i = self.vram_index();
                self.vram[i] = (self.vram[i] & 0x00FF) | ((v as u16) << 8);
                if self.vmain & 0x80 != 0 {
                    self.vram_inc();
                }
            }
            0x1A => self.m7sel = v,
            0x1B..=0x20 => {
                let val = ((v as u16) << 8) | self.m7_latch as u16;
                self.m7_latch = v;
                match reg {
                    0x1B => self.m7a = val,
                    0x1C => self.m7b = val,
                    0x1D => self.m7c = val,
                    0x1E => self.m7d = val,
                    0x1F => self.m7x = val,
                    _ => self.m7y = val,
                }
            }
            0x21 => {
                self.cgadd = v;
                self.cg_wr_hi = false;
                self.cg_rd_hi = false;
            }
            0x22 => {
                if !self.cg_wr_hi {
                    self.cg_latch = v;
                } else {
                    self.cgram[self.cgadd as usize] =
                        ((v as u16 & 0x7F) << 8) | self.cg_latch as u16;
                    self.cgadd = self.cgadd.wrapping_add(1);
                }
                self.cg_wr_hi = !self.cg_wr_hi;
            }
            0x23 => self.w12sel = v,
            0x24 => self.w34sel = v,
            0x25 => self.wobjsel = v,
            0x26..=0x29 => self.wh[(reg - 0x26) as usize] = v,
            0x2A => self.wbglog = v,
            0x2B => self.wobjlog = v,
            0x2C => self.tm = v,
            0x2D => self.ts = v,
            0x2E => self.tmw = v,
            0x2F => self.tsw = v,
            0x30 => self.cgwsel = v,
            0x31 => self.cgadsub = v,
            0x32 => {
                let i = v & 0x1F;
                if v & 0x20 != 0 {
                    self.fixed[0] = i;
                }
                if v & 0x40 != 0 {
                    self.fixed[1] = i;
                }
                if v & 0x80 != 0 {
                    self.fixed[2] = i;
                }
            }
            0x33 => self.setini = v,
            _ => {}
        }
    }

    /// Latch the H/V counters (hardware: $2137 read or the external latch pin) at dot `h` (0..340) of scanline `v`.
    pub fn latch_counters(&mut self, h: u16, v: u16) {
        self.hcount = h & 0x1FF;
        self.vcount = v & 0x1FF;
        self.latched = true;
    }

    /// Called by the machine at the start of V-blank / at frame start (OAM address reload, flags).
    pub fn set_vblank(&mut self, vblank: bool) {
        if vblank {
            if !self.vblank {
                self.field = !self.field;
                if self.inidisp & 0x80 == 0 {
                    self.oam_addr = self.oam_reload << 1;
                }
            }
        } else {
            self.range_over = false;
            self.time_over = false;
        }
        self.vblank = vblank;
    }

    /// Render scanline `y` (1-based as on hardware, 1..=224 or 1..=239) using the current register state into row `y-1` of `fb`
    /// (`WIDTH` x `HEIGHT`, XRGB8888). Hi-res output is box-filtered to 256 columns.
    pub fn render_scanline(&mut self, y: u16, fb: &mut [u32]) {
        self.render(y, fb, None);
    }

    /// [`Ppu::render_scanline`], and the same line into `hq` (see [`HqOut`]).
    pub fn render_scanline_hq(&mut self, y: u16, fb: &mut [u32], hq: &mut HqOut) {
        self.render(y, fb, Some(hq));
    }

    /// 224 or 239 visible lines (SETINI bit 2).
    /// MOSAIC ($2106) as last written (debugging aid).
    pub fn mosaic(&self) -> u8 {
        self.mosaic
    }

    /// SETINI ($2133) as last written (debugging aid).
    pub fn setini(&self) -> u8 {
        self.setini
    }

    /// The whole tile map of BG `bg` (0-3) as the registers describe it now, drawn with its character data and palette
    /// (debugging aid): returns (width, height, XRGB8888 pixels) of the 32x32 to 64x64 tile plane, 8x8 tiles, no scroll, no
    /// priority, no mosaic; the scroll window and the tiles of the map's last tile in a row are for the caller to mark. Shows how
    /// much of the plane beyond the 256x224 screen a game keeps filled, i.e. what a wider picture could show. BG modes 0-6.
    pub fn debug_plane(&self, bg: usize) -> (usize, usize, Vec<u32>) {
        let mode = (self.bgmode & 7) as usize;
        let bpp = render::bpp(mode, bg);
        let sc = self.bgsc[bg];
        let (wide, tall) = (sc & 1 != 0, sc & 2 != 0);
        let (tw, th) = (if wide { 64 } else { 32 }, if tall { 64 } else { 32 });
        let base = ((sc & 0xFC) as usize) << 8;
        let chr = (self.bgnba[bg] as usize) << 12;
        let mut px = vec![0u32; tw * 8 * th * 8];
        if bpp == 0 {
            return (tw * 8, th * 8, px);
        }
        for ty in 0..th {
            for tx in 0..tw {
                let mut a = base + ((ty & 31) << 5) + (tx & 31);
                if tx & 32 != 0 {
                    a += 0x400;
                }
                if ty & 32 != 0 {
                    a += if wide { 0x800 } else { 0x400 };
                }
                let e = self.vram[a & 0x7FFF] as usize;
                for iy in 0..8 {
                    for ix in 0..8 {
                        let (fx, fy) = (
                            if e & 0x4000 != 0 { 7 - ix } else { ix },
                            if e & 0x8000 != 0 { 7 - iy } else { iy },
                        );
                        let t = chr + (e & 0x3FF) * bpp * 4 + fy;
                        let mut p = 0usize;
                        for k in 0..bpp / 2 {
                            let w = self.vram[(t + k * 8) & 0x7FFF] as usize;
                            let b = 7 - fx;
                            p |= (((w >> b) & 1) | (((w >> (8 + b)) & 1) << 1)) << (2 * k);
                        }
                        let pal = (e >> 10) & 7;
                        let idx = match bpp {
                            2 => (if mode == 0 { bg * 32 } else { 0 }) + pal * 4 + p,
                            4 => pal * 16 + p,
                            _ => p,
                        };
                        let c = self.cgram[idx & 255] as u32;
                        let ch = |v: u32| (v << 3) | (v >> 2);
                        px[(ty * 8 + iy) * tw * 8 + tx * 8 + ix] = if p == 0 {
                            0x00202020
                        } else {
                            ch(c & 31) << 16 | ch((c >> 5) & 31) << 8 | ch((c >> 10) & 31)
                        };
                    }
                }
            }
        }
        (tw * 8, th * 8, px)
    }

    /// Horizontal and vertical scroll of BG `bg` (0-3), pixels (debugging aid).
    pub fn debug_scroll(&self, bg: usize) -> (u16, u16) {
        (self.hofs[bg] & 0x3FF, self.vofs[bg] & 0x3FF)
    }

    /// One-line summary of the display registers (debugging aid): mode, layers, windows, color math, hi-res/interlace bits.
    pub fn debug_regs(&self) -> String {
        format!(
            "inidisp={:02x} bgmode={:02x} mosaic={:02x} tm={:02x} ts={:02x} tmw={:02x} tsw={:02x} w12={:02x} w34={:02x} wobj={:02x} wlog={:02x}/{:02x} wh={:02x?} cgwsel={:02x} cgadsub={:02x} setini={:02x} obsel={:02x} m7sel={:02x} bgsc={:02x?} nba={:02x?} hofs={:04x?} vofs={:04x?}",
            self.inidisp, self.bgmode, self.mosaic, self.tm, self.ts, self.tmw, self.tsw, self.w12sel, self.w34sel, self.wobjsel,
            self.wbglog, self.wobjlog, self.wh, self.cgwsel, self.cgadsub, self.setini, self.obsel, self.m7sel, self.bgsc, self.bgnba,
            self.hofs, self.vofs
        )
    }

    /// Raw OAM (512 bytes of sprite entries followed by 32 bytes of high bits).
    pub fn oam_bytes(&self) -> &[u8; 544] {
        &self.oam
    }

    pub fn cgram_words(&self) -> &[u16; 256] {
        &self.cgram
    }

    pub fn vram_words(&self) -> &[u16] {
        &self.vram
    }

    pub fn visible_lines(&self) -> u16 {
        if self.setini & 4 != 0 {
            239
        } else {
            224
        }
    }
}

impl Default for Ppu {
    fn default() -> Self {
        Self::new()
    }
}
