//! The machine bus: memory map, I/O registers ($21xx/$40xx/$42xx/$43xx), master-clock accounting,
//! scanline events (NMI, IRQ, auto-joypad, DRAM refresh, HDMA, PPU rendering).
//!
//! Timing model: every CPU access first advances the master clock by its cost (6/8/12), processes
//! the events that became due, then performs the access. One line is 1364 master clocks (the
//! NTSC line 240 of odd frames is 1360 long). Within a line, events happen at fixed clocks:
//!
//! | clock | event |
//! |------:|-------|
//! | 2     | V-blank start (only on line `vstart`): RDNMI flag, NMI edge, `set_vblank(true)` |
//! | 12    | HDMA initialisation (line 0 only) |
//! | 130   | auto-joypad read starts (line `vstart`, if NMITIMEN bit 0), busy for 4224 clocks |
//! | 538   | DRAM refresh: the CPU is stalled 40 clocks |
//! | 1096  | H-blank (dot 274): the scanline is rendered, then HDMA runs (it affects the next line) |

use crate::cart::{Cartridge, Page, Region};
use snes_cpu::Bus;
use snes_ppu::{Ppu, HEIGHT, WIDTH};
use snes_spc::Spc;

pub const MASTER_HZ: u64 = 21_477_272;
pub const LINE_CLOCKS: u32 = 1364;
const SPC_HZ: u64 = 1_024_000;
const HBLANK_CLK: u32 = 1096;
const REFRESH_CLK: u32 = 538;
const REFRESH_STALL: u32 = 40;
const JOY_START_CLK: u32 = 130;
const JOY_BUSY_CLOCKS: u64 = 4224;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ev {
    VblankStart,
    HdmaInit,
    JoyStart,
    Refresh,
    Hblank,
}

/// DMA/HDMA channel registers $43x0-$43xA.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct Chan {
    pub dmap: u8,
    pub bbad: u8,
    pub a1t: u16,
    pub a1b: u8,
    pub das: u16,
    pub dasb: u8,
    pub a2a: u16,
    pub ntrl: u8,
    pub unused: u8,
}

#[derive(Clone)]
pub struct SnesBus {
    pub cart: Cartridge,
    pub wram: Box<[u8]>,
    /// Debug: one flag per WRAM byte the CPU/DMA read since the log was enabled (`Snes::enable_wram_read_log`).
    pub wram_reads: Option<Box<[bool]>>,
    pub ppu: Ppu,
    pub spc: Spc,
    pub fb: Vec<u32>,
    /// The finer or wider picture drawn next to `fb` when a quality is set (not machine state).
    pub hq: Option<snes_ppu::HqOut>,
    pub audio: Vec<i16>,

    // timing
    /// Master clock within the current line.
    pub clk: u32,
    /// Master clocks since power-on.
    pub total: u64,
    /// Current scanline (0 = first line after V-blank).
    pub v: u16,
    pub line_len: u32,
    pub lines: u16,
    /// First V-blank line (225 or 240).
    pub vstart: u16,
    pub odd_frame: bool,
    pub frame_done: bool,
    pub frames: u64,
    events: [(u32, Ev); 5],
    n_events: usize,
    ev_idx: usize,
    next_event: u32,
    irq_clk: u32,
    irq_done: bool,

    // CPU-visible state
    pub mdr: u8,
    ppu_open: u8,
    pub nmitimen: u8,
    pub wrio: u8,
    pub htime: u16,
    pub vtime: u16,
    pub fast_rom: bool,
    pub rdnmi: bool,
    pub nmi_pending: bool,
    pub timeup: bool,
    pub vblank: bool,
    pub sram_dirty: bool,
    wmadd: u32,

    // joypads
    pub pads: [u16; 2],
    strobe: bool,
    shift: [u16; 2],
    joy_auto: [u16; 4],
    joy_latched: [u16; 2],
    pub joy_busy: bool,
    joy_end: u64,

    // multiplier / divider
    wrmpya: u8,
    wrdiv: u16,
    mul: (u64, u8, u8),
    div: (u64, u16, u8),
    rdmpy_from_div: bool,

    // DMA / HDMA
    pub(crate) dma: [Chan; 8],
    pub(crate) hdma_en: u8,
    pub(crate) hdma_active: [bool; 8],
    pub(crate) hdma_do: [bool; 8],

    // SPC sync
    spc_total: u64,
    spc_acc: u64,
}

/// First master clock of dot `d` (dots 323 and 327 are 6 clocks long).
pub fn dot_start(d: u16) -> u32 {
    let d = d as u32;
    match d {
        0..=322 => d * 4,
        323 => 1292,
        324..=326 => 1298 + (d - 324) * 4,
        327 => 1310,
        _ => 1316 + (d - 328) * 4,
    }
}

/// Dot (0..=339) containing master clock `c` of a line.
pub fn dot_of(c: u32) -> u16 {
    (match c {
        0..=1291 => c / 4,
        1292..=1297 => 323,
        1298..=1309 => 324 + (c - 1298) / 4,
        1310..=1315 => 327,
        _ => 328 + (c - 1316) / 4,
    }) as u16
}

const PATTERNS: [&[u8]; 8] = [
    &[0],
    &[0, 1],
    &[0, 0],
    &[0, 0, 1, 1],
    &[0, 1, 2, 3],
    &[0, 1, 0, 1],
    &[0, 0],
    &[0, 0, 1, 1],
];

fn mul_value(a: u8, b: u8, steps: u32) -> u16 {
    let bits = if steps >= 8 {
        0xFF
    } else {
        (1u32 << steps) - 1
    } as u32;
    (a as u32 * (b as u32 & bits)) as u16
}

/// Restoring division after `steps` of 16 bit-steps: (quotient, remainder).
fn div_value(dividend: u16, divisor: u8, steps: u32) -> (u16, u16) {
    let (mut q, mut r) = (0u32, 0u32);
    for i in 0..steps.min(16) {
        r = (r << 1) | ((dividend as u32 >> (15 - i)) & 1);
        if r >= divisor as u32 {
            r -= divisor as u32;
            q |= 1 << (15 - i);
        }
    }
    (q as u16, r as u16)
}

impl SnesBus {
    /// All machine state outside the CPU, for save states (see `snes-state`): work RAM, PPU, sound system, battery RAM,
    /// timing and event queue, joypads, math unit, DMA/HDMA, frame buffer and audio not yet taken. The ROM and its
    /// mapping stay as built; the WRAM read log (a debugging aid) is dropped.
    pub fn state(&mut self, s: &mut dyn snes_state::Stream) {
        let SnesBus {
            cart,
            wram,
            wram_reads,
            hq: _,
            ppu,
            spc,
            fb,
            audio,
            clk,
            total,
            v,
            line_len,
            lines,
            vstart,
            odd_frame,
            frame_done,
            frames,
            events,
            n_events,
            ev_idx,
            next_event,
            irq_clk,
            irq_done,
            mdr,
            ppu_open,
            nmitimen,
            wrio,
            htime,
            vtime,
            fast_rom,
            rdnmi,
            nmi_pending,
            timeup,
            vblank,
            sram_dirty,
            wmadd,
            pads,
            strobe,
            shift,
            joy_auto,
            joy_latched,
            joy_busy,
            joy_end,
            wrmpya,
            wrdiv,
            mul,
            div,
            rdmpy_from_div,
            dma,
            hdma_en,
            hdma_active,
            hdma_do,
            spc_total,
            spc_acc,
        } = self;
        *wram_reads = None;
        cart.state(s);
        s.bytes(wram);
        ppu.state(s);
        spc.state(s);
        s.u32_vec(fb);
        s.i16_vec(audio);
        s.u32(clk);
        s.u64(total);
        s.u16(v);
        s.u32(line_len);
        s.u16(lines);
        s.u16(vstart);
        s.bool(odd_frame);
        s.bool(frame_done);
        s.u64(frames);
        for (c, e) in events.iter_mut() {
            s.u32(c);
            let mut k = *e as u8;
            s.u8(&mut k);
            *e = match k {
                0 => Ev::VblankStart,
                1 => Ev::HdmaInit,
                2 => Ev::JoyStart,
                3 => Ev::Refresh,
                _ => Ev::Hblank,
            };
        }
        s.usize(n_events);
        s.usize(ev_idx);
        s.u32(next_event);
        s.u32(irq_clk);
        s.bool(irq_done);
        s.u8(mdr);
        s.u8(ppu_open);
        s.u8(nmitimen);
        s.u8(wrio);
        s.u16(htime);
        s.u16(vtime);
        s.bool(fast_rom);
        s.bool(rdnmi);
        s.bool(nmi_pending);
        s.bool(timeup);
        s.bool(vblank);
        s.bool(sram_dirty);
        s.u32(wmadd);
        s.u16s(pads);
        s.bool(strobe);
        s.u16s(shift);
        s.u16s(joy_auto);
        s.u16s(joy_latched);
        s.bool(joy_busy);
        s.u64(joy_end);
        s.u8(wrmpya);
        s.u16(wrdiv);
        s.u64(&mut mul.0);
        s.u8(&mut mul.1);
        s.u8(&mut mul.2);
        s.u64(&mut div.0);
        s.u16(&mut div.1);
        s.u8(&mut div.2);
        s.bool(rdmpy_from_div);
        for c in dma.iter_mut() {
            let Chan {
                dmap,
                bbad,
                a1t,
                a1b,
                das,
                dasb,
                a2a,
                ntrl,
                unused,
            } = c;
            s.u8(dmap);
            s.u8(bbad);
            s.u16(a1t);
            s.u8(a1b);
            s.u16(das);
            s.u8(dasb);
            s.u16(a2a);
            s.u8(ntrl);
            s.u8(unused);
        }
        s.u8(hdma_en);
        for b in hdma_active.iter_mut().chain(hdma_do.iter_mut()) {
            s.bool(b);
        }
        s.u64(spc_total);
        s.u64(spc_acc);
    }

    pub fn new(cart: Cartridge) -> SnesBus {
        let ntsc = cart.info.region == Region::Ntsc;
        let mut b = SnesBus {
            cart,
            wram: vec![0u8; 0x20000].into_boxed_slice(),
            wram_reads: None,
            ppu: Ppu::new(),
            spc: Spc::new(),
            fb: vec![0; WIDTH * HEIGHT],
            hq: None,
            audio: Vec::new(),
            clk: 0,
            total: 0,
            v: 0,
            line_len: LINE_CLOCKS,
            lines: if ntsc { 262 } else { 312 },
            vstart: 225,
            odd_frame: false,
            frame_done: false,
            frames: 0,
            events: [(0, Ev::Refresh); 5],
            n_events: 0,
            ev_idx: 0,
            next_event: 0,
            irq_clk: u32::MAX,
            irq_done: true,
            mdr: 0,
            ppu_open: 0,
            nmitimen: 0,
            wrio: 0xFF,
            htime: 0x1FF,
            vtime: 0x1FF,
            fast_rom: false,
            rdnmi: false,
            nmi_pending: false,
            timeup: false,
            vblank: false,
            sram_dirty: false,
            wmadd: 0,
            pads: [0; 2],
            strobe: false,
            shift: [0; 2],
            joy_auto: [0; 4],
            joy_latched: [0; 2],
            joy_busy: false,
            joy_end: 0,
            wrmpya: 0xFF,
            wrdiv: 0xFFFF,
            mul: (0, 0, 0),
            div: (0, 0xFFFF, 1),
            rdmpy_from_div: false,
            dma: [Chan {
                dmap: 0xFF,
                bbad: 0xFF,
                a1t: 0xFFFF,
                a1b: 0xFF,
                das: 0xFFFF,
                dasb: 0xFF,
                a2a: 0xFFFF,
                ntrl: 0xFF,
                unused: 0xFF,
            }; 8],
            hdma_en: 0,
            hdma_active: [false; 8],
            hdma_do: [false; 8],
            spc_total: 0,
            spc_acc: 0,
        };
        b.begin_line();
        b
    }

    // ------------------------------------------------------------------ timing

    /// Pure time passage that cannot trigger event processing (used inside event handlers).
    #[inline]
    pub(crate) fn stall(&mut self, n: u32) {
        self.clk += n;
        self.total += n as u64;
    }

    #[inline]
    pub fn advance(&mut self, n: u32) {
        self.clk += n;
        self.total += n as u64;
        if self.clk >= self.next_event {
            self.service();
        }
    }

    /// Current H dot (0..=339).
    pub fn dot(&self) -> u16 {
        dot_of(self.clk.min(LINE_CLOCKS - 1))
    }

    fn begin_line(&mut self) {
        let v = self.v;
        self.vstart = self.ppu.visible_lines() + 1;
        let ntsc = self.lines == 262;
        self.line_len = if ntsc && v == 240 && self.odd_frame {
            1360
        } else {
            LINE_CLOCKS
        };
        if v == 0 {
            self.rdnmi = false;
            self.vblank = false;
            self.ppu.set_vblank(false);
        }
        let mut n = 0;
        let mut push = |c: u32, e: Ev, ev: &mut [(u32, Ev); 5]| {
            ev[n] = (c, e);
            n += 1;
        };
        let mut evs = [(0, Ev::Refresh); 5];
        if v == self.vstart {
            push(2, Ev::VblankStart, &mut evs);
        }
        if v == 0 {
            push(12, Ev::HdmaInit, &mut evs);
        }
        if v == self.vstart {
            push(JOY_START_CLK, Ev::JoyStart, &mut evs);
        }
        push(REFRESH_CLK, Ev::Refresh, &mut evs);
        push(HBLANK_CLK, Ev::Hblank, &mut evs);
        self.events = evs;
        self.n_events = n;
        self.ev_idx = 0;
        self.irq_done = false;
        self.irq_clk = self.compute_irq_clk();
        self.recompute_next();
    }

    fn compute_irq_clk(&self) -> u32 {
        let h = || {
            if self.htime <= 339 {
                let c = dot_start(self.htime) + 4;
                if c < self.line_len {
                    return c;
                }
            }
            u32::MAX
        };
        match (self.nmitimen >> 4) & 3 {
            0 => u32::MAX,
            1 => h(),
            2 => {
                if self.v == self.vtime {
                    4
                } else {
                    u32::MAX
                }
            }
            _ => {
                if self.v == self.vtime {
                    h()
                } else {
                    u32::MAX
                }
            }
        }
    }

    /// Re-evaluate the IRQ comparator after a register write: an IRQ whose moment already passed
    /// in this line does not fire retroactively.
    fn refresh_irq(&mut self) {
        self.irq_clk = self.compute_irq_clk();
        self.irq_done = self.irq_clk < self.clk;
        self.recompute_next();
    }

    fn recompute_next(&mut self) {
        let mut n = self.line_len;
        if self.ev_idx < self.n_events {
            n = n.min(self.events[self.ev_idx].0);
        }
        if !self.irq_done && self.irq_clk != u32::MAX {
            n = n.min(self.irq_clk);
        }
        if self.joy_busy {
            let rel = self
                .joy_end
                .saturating_sub(self.total)
                .min(u32::MAX as u64 / 2) as u32;
            n = n.min(self.clk + rel);
        }
        self.next_event = n;
    }

    fn service(&mut self) {
        loop {
            if self.joy_busy && self.total >= self.joy_end {
                self.joy_busy = false;
                self.joy_auto = [self.joy_latched[0], self.joy_latched[1], 0, 0];
                continue;
            }
            if self.ev_idx < self.n_events && self.events[self.ev_idx].0 <= self.clk {
                let ev = self.events[self.ev_idx].1;
                self.ev_idx += 1;
                self.handle(ev);
                continue;
            }
            if !self.irq_done && self.irq_clk <= self.clk {
                self.irq_done = true;
                self.timeup = true;
                continue;
            }
            if self.clk >= self.line_len {
                self.clk -= self.line_len;
                self.v += 1;
                if self.v >= self.lines {
                    self.v = 0;
                    self.odd_frame = !self.odd_frame;
                    self.frame_done = true;
                    self.frames += 1;
                }
                self.begin_line();
                continue;
            }
            break;
        }
        self.recompute_next();
    }

    fn handle(&mut self, ev: Ev) {
        match ev {
            Ev::VblankStart => {
                self.vblank = true;
                self.rdnmi = true;
                if self.nmitimen & 0x80 != 0 {
                    self.nmi_pending = true;
                }
                self.ppu.set_vblank(true);
            }
            Ev::HdmaInit => self.hdma_init(),
            Ev::JoyStart => {
                if self.nmitimen & 1 != 0 {
                    self.joy_busy = true;
                    self.joy_end = self.total + JOY_BUSY_CLOCKS;
                    self.joy_latched = self.pads;
                }
            }
            Ev::Refresh => self.stall(REFRESH_STALL),
            Ev::Hblank => {
                let visible = self.vstart - 1;
                if self.v >= 1 && self.v <= visible {
                    match self.hq.as_mut() {
                        Some(h) => self.ppu.render_scanline_hq(self.v, &mut self.fb, h),
                        None => self.ppu.render_scanline(self.v, &mut self.fb),
                    }
                }
                if self.v < self.vstart {
                    self.hdma_run();
                }
            }
        }
    }

    // ------------------------------------------------------------------ SPC

    /// Bring the SPC700 up to the master time. Called on every port access and at frame end, so
    /// the SPC never lags behind a CPU access to its ports (a lag of even 16 SPC cycles derails
    /// the IPL/driver handshakes of real games).
    pub fn sync_spc(&mut self) {
        let d = self.total - self.spc_total;
        self.spc_total = self.total;
        self.spc_acc += d * SPC_HZ;
        let c = self.spc_acc / MASTER_HZ;
        self.spc_acc %= MASTER_HZ;
        if c > 0 {
            self.spc.run(c as u32);
        }
    }

    // ------------------------------------------------------------------ differential checking

    /// Names of the state groups that differ between two machines of the same cartridge (empty = identical).
    /// Compares every register and memory the program can observe or that feeds later timing; not the frame
    /// buffer and not the pending audio (see [`SnesBus::output_diff`]).
    pub fn diff(&self, o: &SnesBus) -> Vec<String> {
        let mut out = Vec::new();
        macro_rules! cmp {
            ($($f:ident),* $(,)?) => {$(
                if self.$f != o.$f { out.push(format!("{}: {:?} vs {:?}", stringify!($f), self.$f, o.$f)); }
            )*};
        }
        cmp!(
            total,
            clk,
            v,
            line_len,
            lines,
            vstart,
            odd_frame,
            frame_done,
            frames,
            ev_idx,
            next_event,
            irq_clk,
            irq_done,
            mdr,
            ppu_open,
            nmitimen,
            wrio,
            htime,
            vtime,
            fast_rom,
            rdnmi,
            nmi_pending,
            timeup,
            vblank,
            sram_dirty,
            wmadd,
            pads,
            strobe,
            shift,
            joy_auto,
            joy_latched,
            joy_busy,
            joy_end,
            wrmpya,
            wrdiv,
            mul,
            div,
            rdmpy_from_div,
            hdma_en,
            hdma_active,
            hdma_do,
            spc_total,
            spc_acc
        );
        if self.dma != o.dma {
            out.push("dma channel registers".into());
        }
        if self.wram != o.wram {
            let i = self
                .wram
                .iter()
                .zip(o.wram.iter())
                .position(|(a, b)| a != b)
                .unwrap();
            out.push(format!(
                "wram[{i:#x}]: {:#04x} vs {:#04x}",
                self.wram[i], o.wram[i]
            ));
        }
        if self.cart.sram() != o.cart.sram() {
            out.push("sram".into());
        }
        if self.ppu != o.ppu {
            out.push("ppu state (registers/VRAM/CGRAM/OAM)".into());
        }
        if self.spc.cpu != o.spc.cpu {
            out.push(format!("spc cpu: {:?} vs {:?}", self.spc.cpu, o.spc.cpu));
        }
        if self.spc.core != o.spc.core {
            out.push("spc core (ram/dsp/timers/ports)".into());
        }
        out
    }

    /// Frame-buffer and audio differences (compared once per frame).
    pub fn output_diff(&self, o: &SnesBus) -> Vec<String> {
        let mut out = Vec::new();
        if self.fb != o.fb {
            out.push("frame buffer".into());
        }
        if self.audio != o.audio {
            out.push(format!(
                "audio ({} vs {} samples)",
                self.audio.len(),
                o.audio.len()
            ));
        }
        out
    }

    // ------------------------------------------------------------------ access cost

    #[inline]
    pub fn cost(&self, addr: u32) -> u32 {
        let bank = (addr >> 16) as u8;
        let off = addr as u16;
        match bank {
            0x00..=0x3F | 0x80..=0xBF => match off {
                0x0000..=0x1FFF => 8,
                0x2000..=0x3FFF => 6,
                0x4000..=0x41FF => 12,
                0x4200..=0x5FFF => 6,
                0x6000..=0x7FFF => 8,
                _ => {
                    if bank >= 0x80 && self.fast_rom {
                        6
                    } else {
                        8
                    }
                }
            },
            0x40..=0x7F => 8,
            _ => {
                if self.fast_rom {
                    6
                } else {
                    8
                }
            }
        }
    }

    // ------------------------------------------------------------------ memory

    /// Side-effect free read of ROM/WRAM/SRAM (0 for I/O and unmapped).
    pub fn peek(&self, addr: u32) -> u8 {
        match self.cart.page(addr) {
            Page::Wram(b) => self.wram[(b + (addr & 0x1FFF)) as usize],
            Page::Rom(b) => self.cart.rom_byte(b, addr),
            Page::Sram(b) => self.cart.sram_byte(b, addr),
            _ => 0,
        }
    }

    /// `read_mem` without I/O side effects (I/O reads as the open bus value).
    #[inline]
    fn read_mem_quiet(&self, addr: u32) -> u8 {
        match self.cart.page(addr) {
            Page::Io | Page::Open => self.mdr,
            _ => self.peek(addr),
        }
    }

    pub(crate) fn read_mem(&mut self, addr: u32) -> u8 {
        match self.cart.page(addr) {
            Page::Wram(b) => {
                let i = (b + (addr & 0x1FFF)) as usize;
                if let Some(log) = self.wram_reads.as_deref_mut() {
                    log[i] = true;
                }
                self.wram[i]
            }
            Page::Rom(b) => self.cart.rom_byte(b, addr),
            Page::Sram(b) => self.cart.sram_byte(b, addr),
            Page::Io => self.read_io(addr as u16),
            Page::Open => self.mdr,
        }
    }

    pub(crate) fn write_mem(&mut self, addr: u32, v: u8) {
        match self.cart.page(addr) {
            Page::Wram(b) => self.wram[(b + (addr & 0x1FFF)) as usize] = v,
            Page::Sram(b) => {
                if self.cart.sram_write(b, addr, v) {
                    self.sram_dirty = true;
                }
            }
            Page::Io => self.write_io(addr as u16, v),
            Page::Rom(_) | Page::Open => {}
        }
    }

    /// The A-bus cannot see $21xx, $420B/$420C or $43xx of the system banks.
    fn a_blocked(addr: u32) -> bool {
        let bank = (addr >> 16) as u8;
        bank & 0x40 == 0
            && matches!(addr as u16, 0x2100..=0x21FF | 0x4300..=0x437F | 0x420B | 0x420C)
    }

    pub(crate) fn read_a(&mut self, addr: u32) -> u8 {
        if Self::a_blocked(addr) {
            return self.mdr;
        }
        self.read_mem(addr)
    }

    pub(crate) fn write_a(&mut self, addr: u32, v: u8) {
        if !Self::a_blocked(addr) {
            self.write_mem(addr, v);
        }
    }

    fn is_wram_a(addr: u32) -> bool {
        let bank = (addr >> 16) as u8;
        bank == 0x7E || bank == 0x7F || (bank & 0x40 == 0 && (addr as u16) < 0x2000)
    }

    // ------------------------------------------------------------------ I/O

    fn status_4212(&self) -> u8 {
        let hblank = self.clk >= HBLANK_CLK || self.clk < 4;
        (self.vblank as u8) << 7 | (hblank as u8) << 6 | self.joy_busy as u8
    }

    fn math_regs(&self) -> (u16, u16) {
        let (ds, dividend, divisor) = self.div;
        let steps = ((self.total - ds.min(self.total)) / 6).min(16) as u32;
        let (q, r) = div_value(dividend, divisor, steps);
        let prod = if self.rdmpy_from_div {
            r
        } else {
            let (ms, a, b) = self.mul;
            let steps = ((self.total - ms.min(self.total)) / 6).min(8) as u32;
            mul_value(a, b, steps)
        };
        (q, prod)
    }

    pub(crate) fn read_io(&mut self, off: u16) -> u8 {
        match off {
            0x2100..=0x213F => {
                let reg = (off - 0x2100) as u8;
                if reg < 0x34 {
                    self.mdr
                } else {
                    if reg == 0x37 && self.wrio & 0x80 != 0 {
                        let (h, v) = (self.dot(), self.v);
                        self.ppu.latch_counters(h, v);
                    }
                    let v = self.ppu.read(reg, self.ppu_open);
                    self.ppu_open = v;
                    v
                }
            }
            0x2140..=0x217F => {
                self.sync_spc();
                self.spc.cpu_read((off & 3) as u8)
            }
            0x2180 => {
                let v = self.wram[self.wmadd as usize];
                self.wmadd = (self.wmadd + 1) & 0x1FFFF;
                v
            }
            0x4016 => {
                let bit = self.joy_bit(0);
                (self.mdr & 0xFC) | bit
            }
            0x4017 => {
                let bit = self.joy_bit(1);
                (self.mdr & 0xE0) | 0x1C | bit
            }
            0x4210 => {
                let v = (self.rdnmi as u8) << 7 | (self.mdr & 0x70) | 0x02;
                self.rdnmi = false;
                v
            }
            0x4211 => {
                let v = (self.timeup as u8) << 7 | (self.mdr & 0x7F);
                self.timeup = false;
                v
            }
            0x4212 => self.status_4212(),
            0x4213 => self.wrio,
            0x4214 => self.math_regs().0 as u8,
            0x4215 => (self.math_regs().0 >> 8) as u8,
            0x4216 => self.math_regs().1 as u8,
            0x4217 => (self.math_regs().1 >> 8) as u8,
            0x4218..=0x421F => {
                let i = (off - 0x4218) as usize;
                let w = self.joy_auto[i / 2];
                if i & 1 == 0 {
                    w as u8
                } else {
                    (w >> 8) as u8
                }
            }
            0x4300..=0x437F => {
                let c = self.dma[((off >> 4) & 7) as usize];
                match off & 0xF {
                    0 => c.dmap,
                    1 => c.bbad,
                    2 => c.a1t as u8,
                    3 => (c.a1t >> 8) as u8,
                    4 => c.a1b,
                    5 => c.das as u8,
                    6 => (c.das >> 8) as u8,
                    7 => c.dasb,
                    8 => c.a2a as u8,
                    9 => (c.a2a >> 8) as u8,
                    0xA => c.ntrl,
                    0xB | 0xF => c.unused,
                    _ => self.mdr,
                }
            }
            _ => self.mdr,
        }
    }

    fn joy_bit(&mut self, port: usize) -> u8 {
        if self.strobe {
            self.shift[port] = self.pads[port];
        }
        let bit = (self.shift[port] >> 15) as u8 & 1;
        if !self.strobe {
            self.shift[port] = (self.shift[port] << 1) | 1;
        }
        bit
    }

    pub(crate) fn write_io(&mut self, off: u16, v: u8) {
        match off {
            0x2100..=0x2133 => self.ppu.write((off - 0x2100) as u8, v),
            0x2140..=0x217F => {
                self.sync_spc();
                self.spc.cpu_write((off & 3) as u8, v);
            }
            0x2180 => {
                self.wram[self.wmadd as usize] = v;
                self.wmadd = (self.wmadd + 1) & 0x1FFFF;
            }
            0x2181 => self.wmadd = (self.wmadd & 0x1FF00) | v as u32,
            0x2182 => self.wmadd = (self.wmadd & 0x100FF) | (v as u32) << 8,
            0x2183 => self.wmadd = (self.wmadd & 0x0FFFF) | ((v as u32 & 1) << 16),
            0x4016 => {
                let was = self.strobe;
                self.strobe = v & 1 != 0;
                if self.strobe || was {
                    self.shift = self.pads;
                }
            }
            0x4200 => {
                let old = self.nmitimen;
                self.nmitimen = v;
                if old & 0x80 == 0 && v & 0x80 != 0 && self.rdnmi {
                    self.nmi_pending = true;
                }
                if v & 0x30 == 0 {
                    self.timeup = false;
                }
                self.refresh_irq();
            }
            0x4201 => {
                if self.wrio & 0x80 != 0 && v & 0x80 == 0 {
                    let (h, vv) = (self.dot(), self.v);
                    self.ppu.latch_counters(h, vv);
                }
                self.wrio = v;
            }
            0x4202 => self.wrmpya = v,
            0x4203 => {
                self.mul = (self.total, self.wrmpya, v);
                self.rdmpy_from_div = false;
            }
            0x4204 => self.wrdiv = (self.wrdiv & 0xFF00) | v as u16,
            0x4205 => self.wrdiv = (self.wrdiv & 0x00FF) | (v as u16) << 8,
            0x4206 => {
                self.div = (self.total, self.wrdiv, v);
                self.rdmpy_from_div = true;
            }
            0x4207 => {
                self.htime = (self.htime & 0x100) | v as u16;
                self.refresh_irq();
            }
            0x4208 => {
                self.htime = (self.htime & 0x0FF) | ((v as u16 & 1) << 8);
                self.refresh_irq();
            }
            0x4209 => {
                self.vtime = (self.vtime & 0x100) | v as u16;
                self.refresh_irq();
            }
            0x420A => {
                self.vtime = (self.vtime & 0x0FF) | ((v as u16 & 1) << 8);
                self.refresh_irq();
            }
            0x420B => {
                if v != 0 {
                    self.run_gp_dma(v);
                }
            }
            0x420C => self.hdma_en = v,
            0x420D => self.fast_rom = v & 1 != 0,
            0x4300..=0x437F => {
                let c = &mut self.dma[((off >> 4) & 7) as usize];
                match off & 0xF {
                    0 => c.dmap = v,
                    1 => c.bbad = v,
                    2 => c.a1t = (c.a1t & 0xFF00) | v as u16,
                    3 => c.a1t = (c.a1t & 0x00FF) | (v as u16) << 8,
                    4 => c.a1b = v,
                    5 => c.das = (c.das & 0xFF00) | v as u16,
                    6 => c.das = (c.das & 0x00FF) | (v as u16) << 8,
                    7 => c.dasb = v,
                    8 => c.a2a = (c.a2a & 0xFF00) | v as u16,
                    9 => c.a2a = (c.a2a & 0x00FF) | (v as u16) << 8,
                    0xA => c.ntrl = v,
                    0xB | 0xF => c.unused = v,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------ DMA

    fn read_b(&mut self, b: u8) -> u8 {
        self.read_io(0x2100 | b as u16)
    }

    fn write_b(&mut self, b: u8, v: u8) {
        self.write_io(0x2100 | b as u16, v)
    }

    /// One byte between A-bus `a` and B-bus `$2100+b`.
    fn dma_byte(&mut self, a: u32, b: u8, b_to_a: bool) {
        if b_to_a {
            let v = self.read_b(b);
            self.write_a(a, v);
        } else {
            let v = self.read_a(a);
            // WRAM -> $2180 does not work (both sides are the same RAM)
            if !(b == 0x80 && Self::is_wram_a(a)) {
                self.write_b(b, v);
            }
        }
    }

    /// General-purpose DMA for every channel set in `mask`; the CPU is held for the duration
    /// (8 clocks per byte, 8 per channel, 8 start-up).
    pub(crate) fn run_gp_dma(&mut self, mask: u8) {
        self.advance(8);
        for i in 0..8 {
            if mask & (1 << i) == 0 {
                continue;
            }
            self.advance(8);
            let ch = self.dma[i];
            let pat = PATTERNS[(ch.dmap & 7) as usize];
            let b_to_a = ch.dmap & 0x80 != 0;
            let step: i32 = if ch.dmap & 0x08 != 0 {
                0
            } else if ch.dmap & 0x10 != 0 {
                -1
            } else {
                1
            };
            let mut count = if ch.das == 0 {
                0x10000u32
            } else {
                ch.das as u32
            };
            let mut k = 0usize;
            while count > 0 {
                let boff = pat[k % pat.len()];
                k += 1;
                self.advance(8);
                let c = self.dma[i];
                let a = (c.a1b as u32) << 16 | c.a1t as u32;
                self.dma_byte(a, ch.bbad.wrapping_add(boff), b_to_a);
                self.dma[i].a1t = (c.a1t as i32 + step) as u16;
                count -= 1;
            }
            self.dma[i].das = 0;
        }
    }

    /// Read the next HDMA table byte of channel `i` (8 clocks).
    fn hdma_table_byte(&mut self, i: usize) -> u8 {
        let c = self.dma[i];
        self.stall(8);
        let v = self.read_a((c.a1b as u32) << 16 | c.a2a as u32);
        self.dma[i].a2a = c.a2a.wrapping_add(1);
        v
    }

    /// Load a table header (line counter and, for indirect mode, the data address).
    fn hdma_load_header(&mut self, i: usize) {
        let n = self.hdma_table_byte(i);
        self.dma[i].ntrl = n;
        if n == 0 {
            self.hdma_active[i] = false;
            return;
        }
        if self.dma[i].dmap & 0x40 != 0 {
            let lo = self.hdma_table_byte(i);
            let hi = self.hdma_table_byte(i);
            self.dma[i].das = lo as u16 | (hi as u16) << 8;
        }
        self.hdma_active[i] = true;
        self.hdma_do[i] = true;
    }

    pub(crate) fn hdma_init(&mut self) {
        self.hdma_active = [false; 8];
        self.hdma_do = [false; 8];
        if self.hdma_en == 0 {
            return;
        }
        self.stall(18);
        for i in 0..8 {
            if self.hdma_en & (1 << i) == 0 {
                continue;
            }
            self.stall(8);
            self.dma[i].a2a = self.dma[i].a1t;
            self.hdma_load_header(i);
        }
    }

    /// One scanline's worth of HDMA (called at H-blank of every line before V-blank).
    pub(crate) fn hdma_run(&mut self) {
        let mask = (0..8)
            .filter(|&i| self.hdma_en & (1 << i) != 0 && self.hdma_active[i])
            .fold(0u8, |m, i| m | 1 << i);
        if mask == 0 {
            return;
        }
        self.stall(18);
        for i in 0..8 {
            if mask & (1 << i) == 0 {
                continue;
            }
            self.stall(8);
            if self.hdma_do[i] {
                let c = self.dma[i];
                let pat = PATTERNS[(c.dmap & 7) as usize];
                let indirect = c.dmap & 0x40 != 0;
                let b_to_a = c.dmap & 0x80 != 0;
                for (k, &boff) in pat.iter().enumerate() {
                    let a = if indirect {
                        (c.dasb as u32) << 16 | c.das.wrapping_add(k as u16) as u32
                    } else {
                        (c.a1b as u32) << 16 | c.a2a.wrapping_add(k as u16) as u32
                    };
                    self.stall(8);
                    self.dma_byte(a, c.bbad.wrapping_add(boff), b_to_a);
                }
                if indirect {
                    self.dma[i].das = c.das.wrapping_add(pat.len() as u16);
                } else {
                    self.dma[i].a2a = c.a2a.wrapping_add(pat.len() as u16);
                }
            }
            let n = self.dma[i].ntrl;
            let cnt = (n & 0x7F).wrapping_sub(1) & 0x7F;
            self.dma[i].ntrl = (n & 0x80) | cnt;
            self.hdma_do[i] = n & 0x80 != 0;
            if cnt == 0 {
                self.hdma_load_header(i);
            }
        }
    }

    // ------------------------------------------------------------------ misc state

    /// Power-on / reset of everything except ROM, SRAM and WRAM contents.
    pub fn reset_io(&mut self) {
        self.nmitimen = 0;
        self.wrio = 0xFF;
        self.htime = 0x1FF;
        self.vtime = 0x1FF;
        self.fast_rom = false;
        self.rdnmi = false;
        self.nmi_pending = false;
        self.timeup = false;
        self.hdma_en = 0;
        self.hdma_active = [false; 8];
        self.hdma_do = [false; 8];
        self.joy_busy = false;
        self.strobe = false;
        self.v = 0;
        self.clk = 0;
        self.begin_line();
    }
}

impl Bus for SnesBus {
    #[inline]
    fn read(&mut self, addr: u32) -> u8 {
        let c = self.cost(addr);
        self.advance(c);
        let v = self.read_mem(addr & 0xFF_FFFF);
        self.mdr = v;
        v
    }

    #[inline]
    fn write(&mut self, addr: u32, v: u8) {
        let c = self.cost(addr);
        self.advance(c);
        self.mdr = v;
        self.write_mem(addr & 0xFF_FFFF, v);
    }

    /// Program byte fetch of lifted code: charged exactly like `read`, but the bytes are known statically, so the
    /// access has no effect beyond time (instruction fetches come from ROM or RAM, never from side-effecting I/O).
    #[inline]
    fn fetch(&mut self, addr: u32) -> u8 {
        let c = self.cost(addr);
        self.advance(c);
        let v = self.read_mem_quiet(addr & 0xFF_FFFF);
        self.mdr = v;
        v
    }

    #[inline]
    fn idle(&mut self) {
        self.advance(6);
    }

    #[inline]
    fn poll_nmi(&mut self) -> bool {
        std::mem::take(&mut self.nmi_pending)
    }

    #[inline]
    fn irq_line(&mut self) -> bool {
        self.timeup
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cart::{tests::make, MapMode};

    fn bus() -> SnesBus {
        SnesBus::new(Cartridge::new(make(MapMode::LoRom, 0x100000, 1, "T"), None).unwrap())
    }

    fn at(b: &mut SnesBus, v: u16, clk: u32) {
        // run idle cycles until the machine reaches (v, clk) (never overshoots by more than one cycle)
        let f = b.frames;
        while (b.v, b.clk) < (v, clk) && b.frames == f {
            b.idle();
        }
    }

    #[test]
    fn dot_table_covers_line() {
        assert_eq!(dot_of(0), 0);
        assert_eq!(dot_of(1291), 322);
        assert_eq!(dot_of(1292), 323);
        assert_eq!(dot_of(1297), 323);
        assert_eq!(dot_of(1298), 324);
        assert_eq!(dot_of(1310), 327);
        assert_eq!(dot_of(1316), 328);
        assert_eq!(dot_of(1363), 339);
        for d in 0..340u16 {
            assert_eq!(dot_of(dot_start(d)), d);
        }
        assert_eq!(dot_start(340), 1364);
    }

    #[test]
    fn speed_table() {
        let mut b = bus();
        assert_eq!(b.cost(0x00_0000), 8);
        assert_eq!(b.cost(0x00_2100), 6);
        assert_eq!(b.cost(0x00_4016), 12);
        assert_eq!(b.cost(0x00_4200), 6);
        assert_eq!(b.cost(0x00_6000), 8);
        assert_eq!(b.cost(0x00_8000), 8);
        assert_eq!(b.cost(0x80_8000), 8);
        assert_eq!(b.cost(0x7E_0000), 8);
        assert_eq!(b.cost(0x40_0000), 8);
        assert_eq!(b.cost(0xC0_0000), 8);
        b.write(0x00_420D, 1);
        assert_eq!(b.cost(0x80_8000), 6);
        assert_eq!(b.cost(0xC0_0000), 6);
        assert_eq!(b.cost(0x00_8000), 8);
        assert_eq!(b.cost(0x40_0000), 8);
        let t = b.total;
        b.read(0x80_8000);
        assert_eq!(b.total - t, 6);
        b.read(0x00_4016);
        assert_eq!(b.total - t, 18);
    }

    #[test]
    fn wram_and_mirror_and_port() {
        let mut b = bus();
        b.write(0x7E_1234, 0xAB);
        assert_eq!(b.read(0x00_1234), 0xAB);
        assert_eq!(b.read(0x80_1234), 0xAB);
        b.write(0x7F_FFFF, 0xCD);
        assert_eq!(b.wram[0x1FFFF], 0xCD);
        // WRAM port with auto increment
        b.write(0x00_2181, 0xFE);
        b.write(0x00_2182, 0xFF);
        b.write(0x00_2183, 0x01);
        b.write(0x00_2180, 0x11);
        b.write(0x00_2180, 0x22);
        assert_eq!(b.wram[0x1FFFE], 0x11);
        assert_eq!(b.wram[0x1FFFF], 0x22);
        b.write(0x00_2181, 0xFE);
        b.write(0x00_2182, 0xFF);
        b.write(0x00_2183, 0x01);
        assert_eq!(b.read(0x00_2180), 0x11);
        assert_eq!(b.read(0x00_2180), 0x22);
        assert_eq!(b.read(0x00_2180), 0); // wrapped to $00000
    }

    #[test]
    fn open_bus_returns_last_value() {
        let mut b = bus();
        b.write(0x7E_0000, 0x5A);
        // $4220-ish and unmapped LoROM $6000 return the last bus value
        assert_eq!(b.read(0x00_6000), 0x5A);
        b.read(0x7E_0000);
        assert_eq!(b.read(0x00_4250), 0x5A);
    }

    #[test]
    fn multiplier_latency_and_result() {
        let mut b = bus();
        b.write(0x4202, 200);
        b.write(0x4203, 100);
        // result is not ready immediately: 8 cycles (48 clocks) of shift-and-add
        let early = b.read(0x4216) as u16 | (b.read(0x4217) as u16) << 8;
        assert_ne!(early, 20000);
        b.advance(48);
        let lo = b.read(0x4216) as u16;
        let hi = b.read(0x4217) as u16;
        assert_eq!(lo | hi << 8, 20000);
        // partial results are the sum over processed multiplier bits
        assert_eq!(mul_value(7, 0b101, 1), 7);
        assert_eq!(mul_value(7, 0b101, 3), 35);
        assert_eq!(mul_value(255, 255, 8), 65025);
    }

    #[test]
    fn divider_latency_and_result() {
        let mut b = bus();
        b.write(0x4204, 0x34);
        b.write(0x4205, 0x12); // 0x1234 = 4660
        b.write(0x4206, 7);
        b.advance(96);
        let q = b.read(0x4214) as u16 | (b.read(0x4215) as u16) << 8;
        let r = b.read(0x4216) as u16 | (b.read(0x4217) as u16) << 8;
        assert_eq!((q, r), (4660 / 7, 4660 % 7));
        // not ready early
        b.write(0x4204, 0x34);
        b.write(0x4205, 0x12);
        b.write(0x4206, 7);
        let q = b.read(0x4214) as u16 | (b.read(0x4215) as u16) << 8;
        assert_ne!(q, 4660 / 7);
        // division by zero: quotient $FFFF, remainder = dividend
        b.write(0x4204, 0x34);
        b.write(0x4205, 0x12);
        b.write(0x4206, 0);
        b.advance(96);
        let q = b.read(0x4214) as u16 | (b.read(0x4215) as u16) << 8;
        let r = b.read(0x4216) as u16 | (b.read(0x4217) as u16) << 8;
        assert_eq!((q, r), (0xFFFF, 0x1234));
    }

    #[test]
    fn nmi_flag_at_vblank_and_clear_on_read() {
        let mut b = bus();
        b.write(0x4200, 0x80);
        at(&mut b, 224, 1000);
        b.advance(1364 - b.clk + 1);
        assert_eq!((b.v, b.clk), (225, 1));
        assert!(!b.poll_nmi(), "no NMI before dot 0.5 of line 225");
        assert!(!b.vblank);
        b.advance(2);
        assert!(b.vblank);
        assert!(b.poll_nmi());
        assert!(!b.poll_nmi(), "edge is consumed");
        assert_eq!(b.read(0x4212) & 0x80, 0x80);
        assert_eq!(b.read(0x4210) & 0x80, 0x80);
        assert_eq!(b.read(0x4210) & 0x80, 0);
        // flag clears at the end of V-blank, NMITIMEN off => no edge
        at(&mut b, 261, 1300);
        b.advance(100);
        assert_eq!(b.v, 0);
        assert_eq!(b.read(0x4212) & 0x80, 0);
    }

    #[test]
    fn nmi_not_raised_when_disabled_but_edge_on_enable() {
        let mut b = bus();
        at(&mut b, 225, 100);
        assert!(!b.poll_nmi());
        b.write(0x4200, 0x80);
        assert!(b.poll_nmi(), "enabling NMI while the flag is set fires");
        let mut b = bus();
        at(&mut b, 225, 100);
        b.read(0x4210);
        b.write(0x4200, 0x80);
        assert!(!b.poll_nmi(), "flag already acknowledged");
    }

    #[test]
    fn hv_status_flags() {
        let mut b = bus();
        at(&mut b, 10, 100);
        assert_eq!(b.read(0x4212) & 0x40, 0);
        at(&mut b, 10, 1100);
        assert_eq!(b.read(0x4212) & 0x40, 0x40);
    }

    #[test]
    fn irq_h_v_hv_timers() {
        // H only: every line at dot 100
        let mut b = bus();
        b.write(0x4207, 100);
        b.write(0x4208, 0);
        b.write(0x4200, 0x10);
        at(&mut b, 3, 0);
        b.read(0x4211);
        assert!(!b.irq_line());
        at(&mut b, 3, 100 * 4 + 20);
        assert!(b.irq_line());
        assert_eq!(b.read(0x4211) & 0x80, 0x80);
        assert!(!b.irq_line(), "TIMEUP clears on read");
        // next line again
        at(&mut b, 4, 100 * 4 + 20);
        assert!(b.irq_line());
        // V only: line 50
        let mut b = bus();
        b.write(0x4209, 50);
        b.write(0x420A, 0);
        b.write(0x4200, 0x20);
        at(&mut b, 49, 1300);
        assert!(!b.irq_line());
        at(&mut b, 50, 40);
        assert!(b.irq_line());
        b.read(0x4211);
        at(&mut b, 51, 40);
        assert!(!b.irq_line());
        // HV: line 20 dot 200
        let mut b = bus();
        b.write(0x4207, 200);
        b.write(0x4208, 0);
        b.write(0x4209, 20);
        b.write(0x420A, 0);
        b.write(0x4200, 0x30);
        at(&mut b, 20, 200 * 4 - 8);
        assert!(!b.irq_line());
        at(&mut b, 20, 200 * 4 + 20);
        assert!(b.irq_line());
        b.read(0x4211);
        at(&mut b, 21, 200 * 4 + 20);
        assert!(!b.irq_line());
        // disabling the timer via $4200 clears the flag
        let mut b = bus();
        b.write(0x4209, 5);
        b.write(0x420A, 0);
        b.write(0x4200, 0x20);
        at(&mut b, 5, 100);
        assert!(b.irq_line());
        b.write(0x4200, 0x00);
        assert!(!b.irq_line());
    }

    #[test]
    fn dram_refresh_stalls_every_line() {
        let mut b = bus();
        let mut cycles = 0u64;
        while b.frames == 0 {
            b.idle();
            cycles += 1;
        }
        // 262 lines * 1364 clocks, minus 40 clocks per line that the CPU never sees as cycles
        let expect = (262 * (1364 - 40)) as u64 / 6;
        assert!(cycles.abs_diff(expect) <= 8, "{cycles} vs {expect}");
    }

    #[test]
    fn short_line_on_odd_frames() {
        let mut b = bus();
        let t0 = b.total;
        while b.frames < 1 {
            b.idle();
        }
        while b.frames < 2 {
            b.idle();
        }
        // frame 2 (odd_frame toggles at wrap) one of the two had the 1360 line
        let two = b.total - t0;
        assert!(
            two >= 2 * 262 * 1364 - 4 && two < 2 * 262 * 1364 + 12,
            "{two}"
        );
    }

    #[test]
    fn manual_joypad_serial() {
        let mut b = bus();
        b.pads = [0b1010_0000_0000_0001 | 0x8000, 0x4000];
        b.write(0x4016, 1);
        b.write(0x4016, 0);
        let bits: Vec<u8> = (0..16).map(|_| b.read(0x4016) & 1).collect();
        let expect: Vec<u8> = (0..16)
            .map(|i| ((b.pads[0] >> (15 - i)) & 1) as u8)
            .collect();
        assert_eq!(bits, expect);
        assert_eq!(b.read(0x4016) & 1, 1, "after 16 bits the line reads 1");
        let bits2: Vec<u8> = {
            b.write(0x4016, 1);
            b.write(0x4016, 0);
            (0..16).map(|_| b.read(0x4017) & 1).collect()
        };
        assert_eq!(bits2[1], 1); // Y
        assert_eq!(bits2[0], 0);
        assert_eq!(b.read(0x4017) & 0x1C, 0x1C);
    }

    #[test]
    fn auto_joypad_busy_window_and_result() {
        let mut b = bus();
        b.pads = [0x8010, 0x0200];
        b.write(0x4200, 0x01);
        at(&mut b, 225, 50);
        assert_eq!(b.read(0x4212) & 1, 0);
        at(&mut b, 225, 200);
        assert_eq!(b.read(0x4212) & 1, 1, "busy");
        assert_eq!(b.read(0x4218), 0, "old data while busy");
        b.advance(3000);
        assert_eq!(b.read(0x4212) & 1, 1);
        b.advance(1500);
        assert_eq!(b.read(0x4212) & 1, 0);
        assert_eq!(b.read(0x4218), 0x10);
        assert_eq!(b.read(0x4219), 0x80);
        assert_eq!(b.read(0x421A), 0x00);
        assert_eq!(b.read(0x421B), 0x02);
        assert_eq!(b.read(0x421C), 0);
    }

    #[test]
    fn auto_joypad_disabled_does_nothing() {
        let mut b = bus();
        b.pads = [0xFFFF, 0xFFFF];
        at(&mut b, 228, 0);
        assert_eq!(b.read(0x4218), 0);
        assert_eq!(b.read(0x4212) & 1, 0);
    }

    #[test]
    fn rdio_and_wrio() {
        let mut b = bus();
        assert_eq!(b.read(0x4213), 0xFF);
        b.write(0x4201, 0x7F);
        assert_eq!(b.read(0x4213), 0x7F);
    }

    // ---------------------------------------------------------------- DMA

    /// Write bytes to the cartridge SRAM window through the bus (a valid DMA/HDMA source that is
    /// not WRAM: WRAM -> $2180 transfers do not work on hardware).
    fn put(b: &mut SnesBus, addr: u32, data: &[u8]) {
        for (i, &d) in data.iter().enumerate() {
            b.write(addr + i as u32, d);
        }
    }

    /// Registers of channel `c`.
    fn setup(b: &mut SnesBus, c: u16, dmap: u8, bbad: u8, a: u32, n: u16) {
        let base = 0x4300 + c * 0x10;
        b.write(base as u32, dmap);
        b.write(base as u32 + 1, bbad);
        b.write(base as u32 + 2, a as u8);
        b.write(base as u32 + 3, (a >> 8) as u8);
        b.write(base as u32 + 4, (a >> 16) as u8);
        b.write(base as u32 + 5, n as u8);
        b.write(base as u32 + 6, (n >> 8) as u8);
    }

    /// B-bus write recorder: WRAM port ($2180) writes land in WRAM so they can be inspected.
    fn wmadd(b: &mut SnesBus, a: u32) {
        b.write(0x2181, a as u8);
        b.write(0x2182, (a >> 8) as u8);
        b.write(0x2183, (a >> 16) as u8);
    }

    #[test]
    fn dma_mode0_to_wram_port() {
        let mut b = bus();
        put(
            &mut b,
            0x70_0100,
            &[0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17],
        );
        wmadd(&mut b, 0x2000);
        setup(&mut b, 0, 0x00, 0x80, 0x70_0100, 8);
        let t = b.total;
        b.write(0x420B, 1);
        for i in 0..8 {
            assert_eq!(b.wram[0x2000 + i], 0x10 + i as u8);
        }
        assert_eq!(b.read(0x4305), 0, "count register ends at zero");
        assert_eq!(b.read(0x4302), 0x08, "A address advanced");
        assert_eq!(b.read(0x4300), 0x00);
        // 8 clocks start + 8 channel + 8/byte + the write cycle + the read cycles
        let spent = b.total - t;
        assert!(
            spent >= 8 + 8 + 64 && spent < 8 + 8 + 64 + 8 + 40 + 40,
            "{spent}"
        );
    }

    #[test]
    fn dma_fixed_and_decrement_and_b_to_a() {
        let mut b = bus();
        put(&mut b, 0x70_0300, &[0x77]);
        wmadd(&mut b, 0x400);
        // fixed A address (bit 3)
        setup(&mut b, 1, 0x08, 0x80, 0x70_0300, 4);
        b.write(0x420B, 2);
        assert_eq!(&b.wram[0x400..0x404], &[0x77; 4]);
        assert_eq!(b.read(0x4312), 0x00, "fixed: A address unchanged");
        // decrement (bit 4)
        put(&mut b, 0x70_0500, &[1, 2, 3, 4]);
        wmadd(&mut b, 0x600);
        setup(&mut b, 2, 0x10, 0x80, 0x70_0503, 4);
        b.write(0x420B, 4);
        assert_eq!(&b.wram[0x600..0x604], &[4, 3, 2, 1]);
        // B -> A: read $2180 into SRAM
        for i in 0..4 {
            b.wram[0x700 + i] = 0xA0 + i as u8;
        }
        wmadd(&mut b, 0x700);
        setup(&mut b, 3, 0x80, 0x80, 0x70_0200, 4);
        b.write(0x420B, 8);
        assert_eq!(&b.cart.sram()[0x200..0x204], &[0xA0, 0xA1, 0xA2, 0xA3]);
    }

    #[test]
    fn dma_count_zero_means_65536() {
        let mut b = bus();
        wmadd(&mut b, 0);
        put(&mut b, 0x70_0000, &[0xEE]);
        setup(&mut b, 0, 0x08, 0x80, 0x70_0000, 0);
        b.write(0x420B, 1);
        assert_eq!(b.wram[0xFFFF], 0xEE);
        assert_eq!(b.wram[0x10000], 0);
    }

    #[test]
    fn dma_modes_use_documented_b_patterns() {
        // Record B-bus writes through the PPU register window by using the WRAM port for pattern 0
        // and checking the pattern table directly for the others.
        let expect: [&[u8]; 8] = [
            &[0],
            &[0, 1],
            &[0, 0],
            &[0, 0, 1, 1],
            &[0, 1, 2, 3],
            &[0, 1, 0, 1],
            &[0, 0],
            &[0, 0, 1, 1],
        ];
        assert_eq!(PATTERNS, expect);
        // Mode 1 (two registers) and mode 3 against two B-bus registers we can observe:
        // $2181/$2182 set the WRAM address, so a mode-1 transfer of [lo, hi] to $2181 programs it.
        let mut b = bus();
        b.wram[0x900] = 0x34;
        b.wram[0x901] = 0x12;
        setup(&mut b, 0, 0x01, 0x81, 0x7E_0900, 2);
        b.write(0x420B, 1);
        assert_eq!(b.wmadd, 0x1234);
        // Mode 2 (same register twice) to $2181: last write wins
        b.wram[0x910] = 0x11;
        b.wram[0x911] = 0x22;
        setup(&mut b, 0, 0x02, 0x81, 0x7E_0910, 2);
        b.write(0x420B, 1);
        assert_eq!(b.wmadd & 0xFF, 0x22);
        // Mode 4: $2181..$2184 -> 4 distinct regs: lo, mid, bank bit, ignored
        b.wram[0x920..0x924].copy_from_slice(&[0x55, 0x66, 0x01, 0x99]);
        setup(&mut b, 0, 0x04, 0x81, 0x7E_0920, 4);
        b.write(0x420B, 1);
        assert_eq!(b.wmadd, 0x1_6655);
        // Mode 3: [0,0,1,1] -> $2181,$2181,$2182,$2182
        b.wram[0x930..0x934].copy_from_slice(&[0xA1, 0xB2, 0xC3, 0xD4]);
        setup(&mut b, 0, 0x03, 0x81, 0x7E_0930, 4);
        b.write(0x420B, 1);
        assert_eq!(b.wmadd & 0xFFFF, 0xD4B2);
        // Mode 5: [0,1,0,1] -> $2181,$2182,$2181,$2182
        setup(&mut b, 0, 0x05, 0x81, 0x7E_0930, 4);
        b.write(0x420B, 1);
        assert_eq!(b.wmadd & 0xFFFF, 0xD4C3);
    }

    #[test]
    fn dma_channel_order_and_multiple() {
        let mut b = bus();
        put(&mut b, 0x70_0000, &[1]);
        put(&mut b, 0x70_0010, &[2]);
        wmadd(&mut b, 0xB00);
        setup(&mut b, 5, 0x08, 0x80, 0x70_0010, 1);
        setup(&mut b, 2, 0x08, 0x80, 0x70_0000, 1);
        b.write(0x420B, 0b0010_0100);
        assert_eq!(
            &b.wram[0xB00..0xB02],
            &[1, 2],
            "lower channel number goes first"
        );
    }

    #[test]
    fn dma_a_bus_cannot_read_b_registers() {
        let mut b = bus();
        wmadd(&mut b, 0xC00);
        b.wram[0xC00] = 0xFF;
        // source = $00:2180 (the WRAM port itself) is invisible to the A-bus: nothing is read,
        // so the port address advances only once (by the write) and the byte written is open bus.
        setup(&mut b, 0, 0x08, 0x80, 0x00_2180, 1);
        b.write(0x420B, 1);
        assert_eq!(b.wmadd, 0xC01);
        assert_eq!(b.wram[0xC00], 1, "open bus = last value on the CPU bus");
    }

    // ---------------------------------------------------------------- HDMA

    fn run_hdma_lines(b: &mut SnesBus, lines: u16) {
        // enter line 0 and run `lines` H-blanks
        while b.frames == 0 {
            b.idle();
        }
        let target = lines;
        while b.v < target {
            b.idle();
        }
        b.advance(1364 - b.clk.min(1363)); // finish the line
    }

    #[test]
    fn hdma_direct_walk_with_repeat() {
        let mut b = bus();
        // table at $7E:1000: 2 lines (non-repeat) value 0x11; repeat flag, 3 lines: 0x21,0x22,0x23; end.
        let t: &[u8] = &[0x02, 0x11, 0x83, 0x21, 0x22, 0x23, 0x00];
        put(&mut b, 0x70_0100, t);
        // target: WRAM port data register, with a log by incrementing the address after each write
        wmadd(&mut b, 0x3000);
        setup(&mut b, 0, 0x00, 0x80, 0x70_0100, 0);
        b.write(0x420C, 0x01);
        run_hdma_lines(&mut b, 8);
        // line 0,1: entry 1 (1 transfer for 2 lines); lines 2,3,4: repeat entry (3 transfers)
        assert_eq!(&b.wram[0x3000..0x3005], &[0x11, 0x21, 0x22, 0x23, 0x00]);
        assert_eq!(b.wmadd, 0x3004, "exactly four bytes were transferred");
        assert!(!b.hdma_active[0], "terminated by the zero line counter");
    }

    #[test]
    fn hdma_indirect_and_two_byte_mode() {
        let mut b = bus();
        // indirect: header: count 1 line (non-repeat), pointer -> $7E:2000, then end.
        let t: &[u8] = &[0x01, 0x00, 0x20, 0x00];
        b.wram[0x1100..0x1104].copy_from_slice(t);
        b.wram[0x2000..0x2002].copy_from_slice(&[0x78, 0x56]);
        // mode 1 -> $2181/$2182 programs the WRAM address with the two data bytes
        setup(&mut b, 3, 0x41, 0x81, 0x7E_1100, 0);
        b.write(0x4337, 0x7E);
        b.write(0x420C, 0x08);
        run_hdma_lines(&mut b, 3);
        assert_eq!(b.wmadd & 0xFFFF, 0x5678);
        assert_eq!(
            b.dma[3].das, 0x2002,
            "indirect address advanced by the bytes taken"
        );
    }

    #[test]
    fn hdma_repeat_mode_of_one_byte_each_line() {
        let mut b = bus();
        // $81: repeat, 1 line per header... use count 2 repeating, then 0
        let t: &[u8] = &[0x82, 0xA1, 0xA2, 0x00];
        put(&mut b, 0x70_0200, t);
        wmadd(&mut b, 0x3100);
        setup(&mut b, 0, 0x00, 0x80, 0x70_0200, 0);
        b.write(0x420C, 0x01);
        run_hdma_lines(&mut b, 5);
        assert_eq!(&b.wram[0x3100..0x3103], &[0xA1, 0xA2, 0x00]);
    }

    #[test]
    fn hdma_steals_cycles() {
        let idles_in_frame = |hdma: bool| {
            let mut b = bus();
            let mut t = vec![0xFFu8];
            t.extend(std::iter::repeat(0x01).take(127));
            t.push(0);
            put(&mut b, 0x70_0400, &t);
            wmadd(&mut b, 0x3200);
            setup(&mut b, 0, 0x00, 0x80, 0x70_0400, 0);
            if hdma {
                b.write(0x420C, 0x01);
            }
            while b.frames < 1 {
                b.idle();
            }
            let mut n = 0u32;
            while b.frames < 2 {
                b.idle();
                n += 1;
            }
            n
        };
        let (a, b) = (idles_in_frame(false), idles_in_frame(true));
        assert!(a > b + 500, "{a} vs {b}");
    }

    #[test]
    fn hdma_init_only_at_line_zero_and_reloads_each_frame() {
        let mut b = bus();
        let t: &[u8] = &[0x01, 0x42, 0x00];
        put(&mut b, 0x70_0300, t);
        wmadd(&mut b, 0x3300);
        setup(&mut b, 0, 0x00, 0x80, 0x70_0300, 0);
        b.write(0x420C, 0x01);
        // two full frames: one byte per frame
        let mut frames = 0;
        let start = b.frames;
        while b.frames < start + 3 {
            b.idle();
            frames += 1;
            if frames > 3_000_000 {
                panic!("stuck");
            }
        }
        // frame 0 had already passed its init moment; frames 1 and 2 each transferred one byte
        assert_eq!(
            b.wmadd,
            0x3300 + 2,
            "init re-armed the table at the start of each frame"
        );
    }

    // ---------------------------------------------------------------- SRAM through the bus

    #[test]
    fn sram_through_bus_marks_changes() {
        let mut b = bus();
        b.write(0x70_0010, 0x99);
        assert_eq!(b.read(0x70_0010), 0x99);
        assert_eq!(b.cart.sram()[0x10], 0x99);
    }
}
