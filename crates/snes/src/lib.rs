//! SNES machine: cartridge, bus, DMA/HDMA, timing and the wiring of CPU, PPU and SPC.
//! See docs/DESIGN.md.

pub mod bus;
pub mod cart;
pub mod lift;
pub mod trace;

pub use bus::SnesBus;
pub use cart::{CartInfo, Cartridge, MapMode, Region};
pub use lift::{
    ctx_of, BlockEntry, BlockFn, CodeProvider, Coverage, LiftStats, Verify, CTX_E, CTX_M, CTX_X,
    INT,
};
pub use snes_cpu::Cpu;
pub use snes_ppu::{HqOut, HEIGHT, WIDE_EXTRA, WIDTH};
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

const STATE_MAGIC: &[u8] = b"SNESSTATE1\0";

pub struct Snes {
    pub cpu: Cpu,
    pub bus: SnesBus,
    lift: Option<lift::Dispatch>,
}

impl Snes {
    /// Build a machine from a ROM image (with or without a 512 byte copier header) and optional
    /// battery RAM contents, and reset it.
    pub fn new(rom: Vec<u8>, sram: Option<&[u8]>) -> Result<Snes, String> {
        let cart = Cartridge::new(rom, sram)?;
        let mut s = Snes {
            cpu: Cpu::new(),
            bus: SnesBus::new(cart),
            lift: None,
        };
        s.reset();
        Ok(s)
    }

    /// Soft reset: I/O state and CPU back to power-on; ROM, SRAM and WRAM are kept.
    pub fn reset(&mut self) {
        self.bus.sync_spc();
        self.bus.spc.reset();
        self.bus.reset_io();
        self.cpu.reset(&mut self.bus);
        if let Some(d) = self.lift.as_mut() {
            if let Some(v) = d.verify.as_deref_mut() {
                // Restart the shadow machine from the reset state.
                v.shadow_cpu = self.cpu.clone();
                v.shadow_bus = self.bus.clone();
            }
        }
    }

    /// Run until the beginning of the next frame (line 0).
    pub fn run_frame(&mut self) {
        self.bus.frame_done = false;
        if self.lift.is_some() {
            self.run_frame_lifted();
        } else {
            while !self.bus.frame_done {
                let t = self.bus.total;
                self.cpu.step(&mut self.bus);
                if self.bus.total == t {
                    self.bus.idle(); // a CPU that did not touch the bus must not stall time
                }
            }
        }
        self.bus.sync_spc();
        let mut out = std::mem::take(&mut self.bus.audio);
        self.bus.spc.take_audio(&mut out);
        self.bus.audio = out;
        if self.lift.is_some() {
            self.finish_frame_lifted();
        }
    }

    /// Execute one instruction on the interpreter (same time accounting as [`Snes::run_frame`]); debugging aid.
    pub fn step_instruction(&mut self) {
        let t = self.bus.total;
        self.cpu.step(&mut self.bus);
        if self.bus.total == t {
            self.bus.idle();
        }
    }

    /// Interpreter-only: run the game's own subroutine at `target` (`JSL`/`RTL` convention: the routine ends with `RTL`)
    /// between instructions, with the registers `regs` sets on top of the current ones, then restore the CPU. Interrupts
    /// that come due run as usual. Returns the number of instructions executed and the registers at the `RTL`.
    /// For cheats that use the game's code (adding a party member, loading a map) instead of re-implementing it.
    pub fn call_long(
        &mut self,
        target: u32,
        regs: impl FnOnce(&mut Cpu),
        max_instructions: u64,
    ) -> Result<(u64, Cpu), String> {
        self.call_routine(target, false, regs, max_instructions)
    }

    /// Like [`Snes::call_long`] for a routine that ends with `RTS` (`JSR` convention: it runs in the bank of `target`, so
    /// `target`'s bank is also the program bank it returns in). Returns the number of instructions executed and the
    /// registers at the `RTS`.
    pub fn call_rts(
        &mut self,
        target: u32,
        regs: impl FnOnce(&mut Cpu),
        max_instructions: u64,
    ) -> Result<(u64, Cpu), String> {
        self.call_routine(target, true, regs, max_instructions)
    }

    /// [`Snes::call_long`] on a throwaway copy of the machine: this machine (RAM, I/O registers, DMA, timing, interrupt
    /// flags) is not touched, whatever the routine reads or writes. For asking the game's own parsers questions about data
    /// that may not be code (an I/O read such as `$4210` or `$4016` has side effects, a wrong entry point runs wild).
    pub fn probe_long(
        &self,
        target: u32,
        regs: impl FnOnce(&mut Cpu),
        max_instructions: u64,
    ) -> Result<(u64, Cpu), String> {
        self.fork().call_long(target, regs, max_instructions)
    }

    /// [`Snes::call_rts`] on a throwaway copy of the machine (see [`Snes::probe_long`]).
    pub fn probe_rts(
        &self,
        target: u32,
        regs: impl FnOnce(&mut Cpu),
        max_instructions: u64,
    ) -> Result<(u64, Cpu), String> {
        self.fork().call_rts(target, regs, max_instructions)
    }

    /// Side-effect free read of ROM, work RAM and battery RAM at a 24-bit address (0 for I/O and unmapped): a debugger's
    /// view. Never use the bus's `read` for this: `$4210`, `$4211`, `$4016`, `$2139`.. and friends change state when read.
    pub fn peek(&self, addr: u32) -> u8 {
        self.bus.peek(addr & 0xFF_FFFF)
    }

    fn call_routine(
        &mut self,
        target: u32,
        rts: bool,
        regs: impl FnOnce(&mut Cpu),
        max_instructions: u64,
    ) -> Result<(u64, Cpu), String> {
        let name = if rts { "call_rts" } else { "call_long" };
        assert!(
            self.lift.is_none(),
            "{name} needs an interpreter-only machine"
        );
        if self.cpu.e {
            return Err(format!("{name}: emulation mode"));
        }
        // Never executed: the routine returns here (RTL/RTS add one to the pulled PC). An RTS stays in the bank it runs in.
        let sentinel: (u8, u16) = (if rts { (target >> 16) as u8 } else { 0xFF }, 0xFFE0);
        let saved = self.cpu.clone();
        regs(&mut self.cpu);
        let ret = sentinel.1.wrapping_sub(1);
        let mut sp = self.cpu.s;
        let pushed: &[u8] = &[sentinel.0, (ret >> 8) as u8, ret as u8];
        for &b in if rts { &pushed[1..] } else { pushed } {
            self.bus.wram[sp as usize & 0x1FFFF] = b;
            sp = sp.wrapping_sub(1);
        }
        self.cpu.s = sp;
        self.cpu.pbr = (target >> 16) as u8;
        self.cpu.pc = target as u16;
        self.cpu.waiting = false;
        let mut n = 0;
        while (self.cpu.pbr, self.cpu.pc) != sentinel {
            if n == max_instructions {
                let at = (self.cpu.pbr, self.cpu.pc);
                self.cpu = saved;
                return Err(format!(
                    "{name}: no return after {n} instructions, at {:02x}:{:04x}",
                    at.0, at.1
                ));
            }
            self.step_instruction();
            n += 1;
        }
        let end = std::mem::replace(&mut self.cpu, saved);
        Ok((n, end))
    }

    /// Interpreter-only: run until the frame ends or `stop(cpu)` is true before an instruction executes; true if it stopped
    /// early (the machine is then mid-frame: the next `run_frame` goes on from there). For poking state at an exact point.
    pub fn run_frame_until(&mut self, mut stop: impl FnMut(&Cpu) -> bool) -> bool {
        assert!(
            self.lift.is_none(),
            "run_frame_until needs an interpreter-only machine"
        );
        self.bus.frame_done = false;
        while !self.bus.frame_done {
            if stop(&self.cpu) {
                return true;
            }
            self.step_instruction();
        }
        self.bus.sync_spc();
        let mut out = std::mem::take(&mut self.bus.audio);
        self.bus.spc.take_audio(&mut out);
        self.bus.audio = out;
        false
    }

    /// Interpreter-only frame that calls `hook(cpu, bus)` after every instruction: for watching which code writes (or,
    /// with [`Snes::enable_wram_read_log`] and clearing the flags in the hook, reads) a memory location (debugging aid, same timing as [`Snes::run_frame`] on the interpreter).
    pub fn run_frame_stepped(&mut self, mut hook: impl FnMut(&Cpu, &mut SnesBus)) {
        assert!(
            self.lift.is_none(),
            "run_frame_stepped needs an interpreter-only machine"
        );
        self.bus.frame_done = false;
        while !self.bus.frame_done {
            let t = self.bus.total;
            self.cpu.step(&mut self.bus);
            if self.bus.total == t {
                self.bus.idle();
            }
            hook(&self.cpu, &mut self.bus);
        }
        self.bus.sync_spc();
        let mut out = std::mem::take(&mut self.bus.audio);
        self.bus.spc.take_audio(&mut out);
        self.bus.audio = out;
    }

    /// `WIDTH` x `HEIGHT` XRGB8888, row 0 = scanline 1.
    pub fn fb(&self) -> &[u32] {
        &self.bus.fb
    }

    /// Draw a finer and/or wider picture next to [`Snes::fb`] from the next frame on: `scale` 1..=4 times the size, `wide`
    /// with [`snes_ppu::WIDE_EXTRA`] more columns on each side. Mode 7 (the world map) is sampled at the finer grid and shows
    /// the plane beyond the screen's edges; every other scene is the console's picture repeated and, when wide, centred
    /// between black bars. `fb` itself, the machine and its state are unchanged. (1, false) turns it off.
    pub fn set_quality(&mut self, scale: usize, wide: bool) {
        let scale = scale.clamp(1, 4);
        self.bus.hq = match (scale, wide, self.bus.hq.as_ref()) {
            (1, false, _) => None,
            (_, _, Some(h)) if h.scale == scale && h.wide == wide => return,
            _ => Some(snes_ppu::HqOut::new(scale, wide)),
        };
    }

    /// The picture of [`Snes::set_quality`] with its width and height in pixels (None when it is off).
    pub fn hq_fb(&self) -> Option<(&[u32], usize, usize)> {
        let h = self.bus.hq.as_ref()?;
        let rows = self.visible_lines();
        Some((h.pixels(rows), h.width(), rows * h.scale))
    }

    /// 224 or 239 meaningful rows.
    pub fn visible_lines(&self) -> usize {
        self.bus.ppu.visible_lines() as usize
    }

    /// Set the held buttons of controller `port` (0 or 1), auto-read word layout (see [`key`]).
    pub fn set_pad(&mut self, port: usize, keys: u16) {
        self.bus.pads[port & 1] = keys;
        if let Some(v) = self.lift.as_mut().and_then(|d| d.verify.as_deref_mut()) {
            v.shadow_bus.pads[port & 1] = keys;
        }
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
        if let Some(v) = self.lift.as_mut().and_then(|d| d.verify.as_deref_mut()) {
            v.shadow_bus.cart.load_sram(data);
        }
    }

    /// Battery RAM changed since the last [`Snes::clear_sram_dirty`].
    pub fn sram_dirty(&self) -> bool {
        self.bus.sram_dirty
    }

    pub fn clear_sram_dirty(&mut self) {
        self.bus.sram_dirty = false;
        if let Some(v) = self.lift.as_mut().and_then(|d| d.verify.as_deref_mut()) {
            v.shadow_bus.sram_dirty = false;
        }
    }

    /// Cheat access to work RAM (`offset` is the 17-bit offset, $7E:0000 = 0).
    pub fn peek_wram(&self, offset: usize) -> u8 {
        self.bus.wram[offset & 0x1FFFF]
    }

    pub fn poke_wram(&mut self, offset: usize, v: u8) {
        self.bus.wram[offset & 0x1FFFF] = v;
        if let Some(sh) = self.lift.as_mut().and_then(|d| d.verify.as_deref_mut()) {
            sh.shadow_bus.wram[offset & 0x1FFFF] = v;
        }
    }

    /// Start recording which WRAM bytes the program reads (debugging aid for finding the flags a screen depends on).
    pub fn enable_wram_read_log(&mut self) {
        self.bus.wram_reads = Some(vec![false; 0x20000].into_boxed_slice());
    }

    /// WRAM offsets read since [`Snes::enable_wram_read_log`] (and clear the log).
    pub fn take_wram_read_log(&mut self) -> Vec<usize> {
        match self.bus.wram_reads.as_deref_mut() {
            Some(l) => l
                .iter_mut()
                .enumerate()
                .filter_map(|(i, f)| std::mem::take(f).then_some(i))
                .collect(),
            None => Vec::new(),
        }
    }

    /// The sound CPU and DSP state as a `.spc` file (see `snes_spc::spcfile`).
    pub fn export_spc(&mut self) -> Vec<u8> {
        self.bus.sync_spc();
        snes_spc::spcfile::export(&self.bus.spc)
    }

    /// An interpreter-only copy of the machine (no recompiled code, no verification): for what-if experiments
    /// such as poking a flag and re-running a few frames.
    pub fn fork(&self) -> Snes {
        Snes {
            cpu: self.cpu.clone(),
            bus: self.bus.clone(),
            lift: None,
        }
    }

    /// The whole machine as bytes: CPU, work RAM, PPU memories and registers, sound system, battery RAM, timing,
    /// DMA and joypads (not the ROM, which the state is tied to by a fingerprint). Take it between frames; it works
    /// the same on a recompiled and on an interpreted machine, and a state restores into either.
    pub fn save_state(&mut self) -> Vec<u8> {
        let mut w = snes_state::Writer::default();
        w.buf.extend_from_slice(STATE_MAGIC);
        let mut fp = self.bus.cart.rom_fingerprint();
        snes_state::Stream::u64(&mut w, &mut fp);
        self.cpu.state(&mut w);
        self.bus.state(&mut w);
        w.buf
    }

    /// Restore a state written by [`Snes::save_state`] on the same ROM. On error the machine is unchanged.
    pub fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        let rest = data
            .strip_prefix(STATE_MAGIC)
            .ok_or("not a snes-core save state")?;
        let mut r = snes_state::Reader::new(rest);
        let mut fp = 0u64;
        snes_state::Stream::u64(&mut r, &mut fp);
        if fp != self.bus.cart.rom_fingerprint() {
            return Err("save state is from another ROM".into());
        }
        let (mut cpu, mut bus) = (self.cpu.clone(), self.bus.clone());
        cpu.state(&mut r);
        bus.state(&mut r);
        r.finish()?;
        if let Some(v) = self.lift.as_mut().and_then(|d| d.verify.as_deref_mut()) {
            v.shadow_cpu = cpu.clone();
            v.shadow_bus = bus.clone();
        }
        self.cpu = cpu;
        self.bus = bus;
        Ok(())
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
