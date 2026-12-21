//! SNES machine: cartridge, bus, DMA/HDMA, timing and the wiring of CPU, PPU and SPC.
//! See docs/DESIGN.md.

pub mod bus;
pub mod cart;

pub use bus::SnesBus;
pub use cart::{CartInfo, Cartridge, MapMode, Region};
pub use snes_cpu::Cpu;
pub use snes_ppu::{HEIGHT, WIDTH};
pub use snes_spc::SAMPLE_RATE;

use snes_cpu::Bus;

/// Joypad button bits of the auto-read word (`set_pad`).
pub mod key {
    pub const B: u16 = 0x8000;
    pub const Y: u16 = 0x4000;
    pub const SELECT: u16 = 0x2000;
    pub const START: u16 = 0x1000;
    pub const UP: u16 = 0x0800;
    pub const DOWN: u16 = 0x0400;
    pub const LEFT: u16 = 0x0200;
    pub const RIGHT: u16 = 0x0100;
    pub const A: u16 = 0x0080;
    pub const X: u16 = 0x0040;
    pub const L: u16 = 0x0020;
    pub const R: u16 = 0x0010;
}

pub struct Snes {
    pub cpu: Cpu,
    pub bus: SnesBus,
}

impl Snes {
    /// Build a machine from a ROM image (with or without a 512 byte copier header) and optional
    /// battery RAM contents, and reset it.
    pub fn new(rom: Vec<u8>, sram: Option<&[u8]>) -> Result<Snes, String> {
        let cart = Cartridge::new(rom, sram)?;
        let mut s = Snes { cpu: Cpu::new(), bus: SnesBus::new(cart) };
        s.reset();
        Ok(s)
    }

    /// Soft reset: I/O state and CPU back to power-on; ROM, SRAM and WRAM are kept.
    pub fn reset(&mut self) {
        self.bus.reset_io();
        self.cpu.reset(&mut self.bus);
    }

    /// Run until the beginning of the next frame (line 0).
    pub fn run_frame(&mut self) {
        self.bus.frame_done = false;
        while !self.bus.frame_done {
            let t = self.bus.total;
            self.cpu.step(&mut self.bus);
            if self.bus.total == t {
                self.bus.idle(); // a CPU that did not touch the bus must not stall time
            }
        }
        self.bus.sync_spc(true);
        let mut out = std::mem::take(&mut self.bus.audio);
        self.bus.spc.take_audio(&mut out);
        self.bus.audio = out;
    }

    /// `WIDTH` x `HEIGHT` XRGB8888, row 0 = scanline 1.
    pub fn fb(&self) -> &[u32] {
        &self.bus.fb
    }

    /// 224 or 239 meaningful rows.
    pub fn visible_lines(&self) -> usize {
        self.bus.ppu.visible_lines() as usize
    }

    /// Set the held buttons of controller `port` (0 or 1), auto-read word layout (see [`key`]).
    pub fn set_pad(&mut self, port: usize, keys: u16) {
        self.bus.pads[port & 1] = keys;
    }

    /// Move the stereo 32 kHz samples produced since the last call into `out`.
    pub fn take_audio(&mut self, out: &mut Vec<i16>) {
        out.append(&mut self.bus.audio);
    }

    /// Battery RAM contents (empty when the cartridge has none).
    pub fn sram(&self) -> &[u8] {
        self.bus.cart.sram()
    }

    pub fn load_sram(&mut self, data: &[u8]) {
        self.bus.cart.load_sram(data);
    }

    /// Battery RAM changed since the last [`Snes::clear_sram_dirty`].
    pub fn sram_dirty(&self) -> bool {
        self.bus.sram_dirty
    }

    pub fn clear_sram_dirty(&mut self) {
        self.bus.sram_dirty = false;
    }

    /// Cheat access to work RAM (`offset` is the 17-bit offset, $7E:0000 = 0).
    pub fn peek_wram(&self, offset: usize) -> u8 {
        self.bus.wram[offset & 0x1FFFF]
    }

    pub fn poke_wram(&mut self, offset: usize, v: u8) {
        self.bus.wram[offset & 0x1FFFF] = v;
    }

    pub fn cpu_state(&self) -> &Cpu {
        &self.cpu
    }

    pub fn info(&self) -> &CartInfo {
        &self.bus.cart.info
    }

    pub fn frame_count(&self) -> u64 {
        self.bus.frames
    }

    /// Frames per second of the cartridge's region.
    pub fn fps(&self) -> f64 {
        let lines = self.bus.lines as f64;
        bus::MASTER_HZ as f64 / (lines * bus::LINE_CLOCKS as f64)
    }
}
