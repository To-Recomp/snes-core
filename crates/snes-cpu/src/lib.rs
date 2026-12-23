//! WDC 65C816 core: all 256 opcodes, emulation and native mode, cycle-exact bus traffic.
//!
//! Every bus cycle of an instruction is issued through [`Bus`] in hardware order: `read`/`write` for cycles that
//! drive an address with VDA/VPA/VPB, `idle` for internal-operation cycles. The bus implementation charges time.
//!
//! # Interrupt polling
//!
//! Interrupts are polled at the instruction boundary, i.e. at the start of [`Cpu::step`]:
//! NMI first (`Bus::poll_nmi`, edge, consumed), then IRQ (`Bus::irq_line`, level) if the I flag allows it.
//! The I flag used for the IRQ decision is the value *latched at the end of the previous instruction*; for
//! CLI, SEI and PLP (which change I on their last cycle) that is the value from before the instruction, so
//! an IRQ is recognised one instruction after `CLI` and still after the instruction following `SEI`, as on hardware.
//! Taking an interrupt costs 7 cycles (8 in native mode) and is performed by one `step` call.
//! WAI wakes on NMI or on any asserted IRQ line (even when masked); a masked IRQ simply resumes execution.
//! MVN/MVP move one byte per `step` (the instruction re-executes while A != $FFFF) so interrupts can occur between bytes.

pub mod alu;

use alu::{C, D, I, M, X};

/// Memory side of the CPU. Every method that touches the bus advances the machine clock by the access's cost.
pub trait Bus {
    /// Read one byte from a 24-bit address (bank << 16 | offset). Costs 6, 8 or 12 master clocks depending on the region.
    fn read(&mut self, addr: u32) -> u8;
    fn write(&mut self, addr: u32, v: u8);
    /// Internal cycle (no bus access): 6 master clocks.
    fn idle(&mut self);
    /// NMI edge latched since the last poll; the call consumes it.
    fn poll_nmi(&mut self) -> bool;
    /// IRQ line level (active = true).
    fn irq_line(&mut self) -> bool;
    /// Program-bus fetch cycle issued by lifted code: same cost as a `read` of `addr`, but the byte is supplied by
    /// the caller. The default simply reads.
    fn fetch(&mut self, addr: u32) -> u8 {
        self.read(addr)
    }
}

/// Compile-time context of an instruction body: how the M/X widths are obtained and whether operand bytes
/// come from the generated code (lifted) or from the bus (interpreter).
pub trait Ctx {
    const LIFTED: bool;
    /// 16-bit accumulator/memory width.
    fn m(c: &Cpu) -> bool;
    /// 16-bit index width.
    fn x(c: &Cpu) -> bool;
}

/// Interpreter context: widths come from `p`/`e` at run time, operand bytes are fetched through the bus.
pub struct Interp;

impl Ctx for Interp {
    const LIFTED: bool = false;
    #[inline(always)]
    fn m(c: &Cpu) -> bool {
        c.m_wide()
    }
    #[inline(always)]
    fn x(c: &Cpu) -> bool {
        c.x_wide()
    }
}

/// Lifted context: `M`/`X` (true = 16-bit) are constants and operand bytes are supplied by the caller.
pub struct Fixed<const M: bool, const X: bool>;

impl<const M: bool, const X: bool> Ctx for Fixed<M, X> {
    const LIFTED: bool = true;
    #[inline(always)]
    fn m(_: &Cpu) -> bool {
        M
    }
    #[inline(always)]
    fn x(_: &Cpu) -> bool {
        X
    }
}

/// Architectural state, field names match the SingleStepTests/65816 JSON state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cpu {
    pub pc: u16,
    pub s: u16,
    pub p: u8,
    pub a: u16,
    pub x: u16,
    pub y: u16,
    pub dbr: u8,
    pub d: u16,
    pub pbr: u8,
    pub e: bool,
    pub stopped: bool,
    pub waiting: bool,
    /// I flag as sampled by the interrupt poll at the end of the previous instruction (see module docs).
    pub irq_inhibit: bool,
    /// Operand cursor for lifted execution (opcode + up to 3 operand bytes).
    ops: [u8; 4],
    opi: u8,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Imm,
    Dp,
    DpX,
    DpY,
    Ind,
    IndX,
    IndY,
    IndL,
    IndLY,
    Abs,
    AbsX,
    AbsY,
    Long,
    LongX,
    Sr,
    SrIndY,
}

/// An effective address plus how a second (high) byte follows it.
#[derive(Clone, Copy)]
struct Addr {
    a: u32,
    /// Bank-0 16-bit wrapping (direct page, stack relative) instead of linear 24-bit.
    wrap16: bool,
}

impl Addr {
    #[inline]
    fn next(self) -> u32 {
        if self.wrap16 {
            self.a.wrapping_add(1) & 0xffff
        } else {
            self.a.wrapping_add(1) & 0xff_ffff
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Int {
    Brk,
    Cop,
    Irq,
    Nmi,
}

type Rmw = fn(u8, u16, bool) -> (u16, u8);

impl Cpu {
    /// Every register, for save states (see `snes-state`). The lifted-execution operand cursor is scratch set at the
    /// start of each instruction and is not part of the state.
    pub fn state(&mut self, s: &mut dyn snes_state::Stream) {
        let Cpu {
            pc,
            s: sp,
            p,
            a,
            x,
            y,
            dbr,
            d,
            pbr,
            e,
            stopped,
            waiting,
            irq_inhibit,
            ops: _,
            opi: _,
        } = self;
        s.u16(pc);
        s.u16(sp);
        s.u8(p);
        s.u16(a);
        s.u16(x);
        s.u16(y);
        s.u8(dbr);
        s.u16(d);
        s.u8(pbr);
        s.bool(e);
        s.bool(stopped);
        s.bool(waiting);
        s.bool(irq_inhibit);
    }
}

impl Cpu {
    pub fn new() -> Self {
        Self::default()
    }

    /// 16-bit accumulator/memory width (M=0 in native mode).
    #[inline]
    pub fn m_wide(&self) -> bool {
        !self.e && self.p & M == 0
    }

    /// 16-bit index width (X=0 in native mode).
    #[inline]
    pub fn x_wide(&self) -> bool {
        !self.e && self.p & X == 0
    }

    /// Replace the status register as PLP/RTI/SEP do: emulation mode forces M and X, X=1 clears the index high bytes.
    pub fn set_flags(&mut self, v: u8) {
        self.p = v;
        if self.e {
            self.p |= M | X;
        }
        if self.p & X != 0 {
            self.x &= 0xff;
            self.y &= 0xff;
        }
    }

    /// Power-on/reset: emulation mode, interrupts masked, then load the reset vector.
    /// Bus traffic: 5 internal cycles (the real chip performs dummy fetch/stack reads) and the 2 vector reads.
    pub fn reset<B: Bus>(&mut self, bus: &mut B) {
        self.e = true;
        self.p = (self.p | M | X | I) & !D;
        self.stopped = false;
        self.waiting = false;
        self.d = 0;
        self.dbr = 0;
        self.pbr = 0;
        self.x &= 0xff;
        self.y &= 0xff;
        self.s = 0x100 | (self.s & 0xff);
        self.irq_inhibit = true;
        for _ in 0..5 {
            bus.idle();
        }
        let lo = bus.read(0xfffc) as u16;
        let hi = bus.read(0xfffd) as u16;
        self.pc = hi << 8 | lo;
    }

    /// Execute one instruction, or service a pending interrupt, or burn one idle cycle while WAI/STP.
    pub fn step<B: Bus>(&mut self, bus: &mut B) {
        if self.poll(bus) {
            return;
        }
        if self.e {
            self.s = 0x100 | (self.s & 0xff);
        }
        let op = self.fetch8::<Interp, B>(bus);
        self.run::<Interp, B>(bus, op);
    }

    /// Interrupt poll at an instruction boundary (the first half of [`Cpu::step`]): NMI, IRQ, WAI/STP handling.
    /// Returns true if it consumed the boundary (an interrupt was entered, or one idle cycle was burnt while
    /// WAI/STP): the caller must then stop its block and re-dispatch from `pc`/`pbr`.
    pub fn poll<B: Bus>(&mut self, bus: &mut B) -> bool {
        if self.stopped {
            bus.idle();
            return true;
        }
        let nmi = bus.poll_nmi();
        if self.waiting {
            if nmi {
                self.waiting = false;
                self.interrupt::<Interp, B>(bus, Int::Nmi);
                return true;
            }
            if bus.irq_line() {
                self.waiting = false;
                if !self.irq_inhibit {
                    self.interrupt::<Interp, B>(bus, Int::Irq);
                    return true;
                }
                // Masked IRQ: fall through and run the instruction after WAI.
            } else {
                bus.idle();
                return true;
            }
        } else if nmi {
            self.interrupt::<Interp, B>(bus, Int::Nmi);
            return true;
        } else if !self.irq_inhibit && bus.irq_line() {
            self.interrupt::<Interp, B>(bus, Int::Irq);
            return true;
        }
        false
    }

    /// Run ONE instruction in lifted form, after a [`Cpu::poll`] that returned false.
    ///
    /// `addr` is the 24-bit address of the opcode, `op` the opcode and `operands` the bytes after it (unused ones
    /// 0). Bus traffic and timing are identical to the interpreter, except that each program-bus fetch cycle
    /// (opcode and operand bytes) calls `bus.fetch(address_of_that_byte)` and uses the supplied byte instead of
    /// reading memory. `pc`/`pbr`/`irq_inhibit` are updated exactly as `step` does. `M`/`X` are the 16-bit
    /// widths known at generation time (in emulation mode pass `false, false`); the caller guarantees they
    /// match the live flags. Intended for instructions other than WAI/STP/MVN/MVP/BRK/COP/WDM, which the
    /// lifter ends blocks at; they are nevertheless executed correctly (one MVN/MVP iteration per call, BRK/COP
    /// with the supplied signature byte, WDM skipping its byte).
    #[inline(always)]
    pub fn exec_lifted<B: Bus, const M: bool, const X: bool>(
        &mut self,
        bus: &mut B,
        addr: u32,
        op: u8,
        operands: [u8; 3],
    ) {
        if self.e {
            self.s = 0x100 | (self.s & 0xff);
        }
        self.pbr = (addr >> 16) as u8;
        bus.fetch(addr);
        self.pc = (addr as u16).wrapping_add(1);
        self.ops = [0, operands[0], operands[1], operands[2]];
        self.opi = 1;
        self.run::<Fixed<M, X>, B>(bus, op);
    }

    #[inline(always)]
    fn run<W: Ctx, B: Bus>(&mut self, bus: &mut B, op: u8) {
        let i_before = self.p & I != 0;
        self.exec::<W, B>(bus, op);
        if self.e {
            self.s = 0x100 | (self.s & 0xff);
        }
        // CLI/SEI/PLP change I on their last cycle, after the interrupt poll.
        self.irq_inhibit = if matches!(op, 0x58 | 0x78 | 0x28) {
            i_before
        } else {
            self.p & I != 0
        };
    }

    // ---- bus helpers -------------------------------------------------------------------------------------------

    #[inline]
    fn pc_addr(&self) -> u32 {
        (self.pbr as u32) << 16 | self.pc as u32
    }

    #[inline]
    fn fetch8<W: Ctx, B: Bus>(&mut self, bus: &mut B) -> u8 {
        let v = if W::LIFTED {
            let a = self.pc_addr();
            bus.fetch(a);
            let v = self.ops[self.opi as usize & 3];
            self.opi = self.opi.wrapping_add(1);
            v
        } else {
            bus.read(self.pc_addr())
        };
        self.pc = self.pc.wrapping_add(1);
        v
    }

    #[inline]
    fn fetch16<W: Ctx, B: Bus>(&mut self, bus: &mut B) -> u16 {
        let lo = self.fetch8::<W, B>(bus) as u16;
        let hi = self.fetch8::<W, B>(bus) as u16;
        hi << 8 | lo
    }

    #[inline]
    fn push<B: Bus>(&mut self, bus: &mut B, v: u8, new: bool) {
        bus.write(self.s as u32, v);
        self.s = if self.e && !new {
            0x100 | (self.s.wrapping_sub(1) & 0xff)
        } else {
            self.s.wrapping_sub(1)
        };
    }

    #[inline]
    fn pull<B: Bus>(&mut self, bus: &mut B, new: bool) -> u8 {
        self.s = if self.e && !new {
            0x100 | (self.s.wrapping_add(1) & 0xff)
        } else {
            self.s.wrapping_add(1)
        };
        bus.read(self.s as u32)
    }

    fn push16<B: Bus>(&mut self, bus: &mut B, v: u16, new: bool) {
        self.push(bus, (v >> 8) as u8, new);
        self.push(bus, v as u8, new);
    }

    fn pull16<B: Bus>(&mut self, bus: &mut B, new: bool) -> u16 {
        let lo = self.pull(bus, new) as u16;
        let hi = self.pull(bus, new) as u16;
        hi << 8 | lo
    }

    fn read16<B: Bus>(&mut self, bus: &mut B, ea: Addr) -> u16 {
        let lo = bus.read(ea.a) as u16;
        let hi = bus.read(ea.next()) as u16;
        hi << 8 | lo
    }

    fn read_data<B: Bus>(&mut self, bus: &mut B, ea: Addr, wide: bool) -> u16 {
        if wide {
            self.read16(bus, ea)
        } else {
            bus.read(ea.a) as u16
        }
    }

    fn write_data<B: Bus>(&mut self, bus: &mut B, ea: Addr, v: u16, wide: bool) {
        bus.write(ea.a, v as u8);
        if wide {
            bus.write(ea.next(), (v >> 8) as u8);
        }
    }

    // ---- addressing --------------------------------------------------------------------------------------------

    #[inline]
    fn dp_penalty<B: Bus>(&mut self, bus: &mut B) {
        if self.d & 0xff != 0 {
            bus.idle();
        }
    }

    /// Direct-page effective offset; emulation mode with DL=0 wraps indexing inside the page.
    #[inline]
    fn dp_eff(&self, o: u8, idx: u16) -> u16 {
        if self.e && self.d & 0xff == 0 {
            self.d | (o as u16).wrapping_add(idx) & 0xff
        } else {
            self.d.wrapping_add(o as u16).wrapping_add(idx)
        }
    }

    /// Offset of the byte after `p` in the direct page (page-wrapped in emulation mode with DL=0).
    #[inline]
    fn dp_next(&self, p: u16) -> u16 {
        if self.e && self.d & 0xff == 0 {
            p & 0xff00 | (p.wrapping_add(1) & 0xff)
        } else {
            p.wrapping_add(1)
        }
    }

    fn read_ptr16<B: Bus>(&mut self, bus: &mut B, p: u16) -> u16 {
        let lo = bus.read(p as u32) as u16;
        let hi = bus.read(self.dp_next(p) as u32) as u16;
        hi << 8 | lo
    }

    /// 24-bit pointer in the direct page (no page wrapping, 16-bit offset wrap).
    fn read_ptr24<B: Bus>(&mut self, bus: &mut B, p: u16) -> u32 {
        let lo = bus.read(p as u32) as u32;
        let mid = bus.read(p.wrapping_add(1) as u32) as u32;
        let hi = bus.read(p.wrapping_add(2) as u32) as u32;
        hi << 16 | mid << 8 | lo
    }

    #[inline]
    fn lin(a: u32) -> Addr {
        Addr {
            a: a & 0xff_ffff,
            wrap16: false,
        }
    }

    #[inline]
    fn bank0(a: u16) -> Addr {
        Addr {
            a: a as u32,
            wrap16: true,
        }
    }

    /// Indexed-address internal cycle: always for writes and 16-bit index, else only on a page crossing.
    fn index_cycle<W: Ctx, B: Bus>(&mut self, bus: &mut B, base: u32, ea: u32, write: bool) {
        if write || W::x(self) || (base ^ ea) & 0xff00 != 0 {
            bus.idle();
        }
    }

    /// Run the address cycles of `mode` and return the effective address. `w`: write/RMW access (forces index cycles).
    fn ea<W: Ctx, B: Bus>(&mut self, bus: &mut B, mode: Mode, w: bool) -> Addr {
        let dbr = (self.dbr as u32) << 16;
        match mode {
            Mode::Imm => unreachable!(),
            Mode::Dp => {
                let o = self.fetch8::<W, B>(bus);
                self.dp_penalty(bus);
                Self::bank0(self.dp_eff(o, 0))
            }
            Mode::DpX | Mode::DpY => {
                let o = self.fetch8::<W, B>(bus);
                self.dp_penalty(bus);
                bus.idle();
                let idx = if mode == Mode::DpX { self.x } else { self.y };
                Self::bank0(self.dp_eff(o, idx))
            }
            Mode::Ind => {
                let o = self.fetch8::<W, B>(bus);
                self.dp_penalty(bus);
                let p = self.dp_eff(o, 0);
                let ptr = self.read_ptr16(bus, p);
                Self::lin(dbr | ptr as u32)
            }
            Mode::IndX => {
                let o = self.fetch8::<W, B>(bus);
                self.dp_penalty(bus);
                bus.idle();
                let p = self.dp_eff(o, self.x);
                let ptr = self.read_ptr16(bus, p);
                Self::lin(dbr | ptr as u32)
            }
            Mode::IndY => {
                let o = self.fetch8::<W, B>(bus);
                self.dp_penalty(bus);
                let p = self.dp_eff(o, 0);
                let ptr = self.read_ptr16(bus, p);
                let base = dbr | ptr as u32;
                let ea = base.wrapping_add(self.y as u32) & 0xff_ffff;
                self.index_cycle::<W, B>(bus, base, ea, w);
                Self::lin(ea)
            }
            Mode::IndL => {
                let o = self.fetch8::<W, B>(bus);
                self.dp_penalty(bus);
                let p = self.dp_eff(o, 0);
                let ptr = self.read_ptr24(bus, p);
                Self::lin(ptr)
            }
            Mode::IndLY => {
                let o = self.fetch8::<W, B>(bus);
                self.dp_penalty(bus);
                let p = self.dp_eff(o, 0);
                let ptr = self.read_ptr24(bus, p);
                Self::lin(ptr.wrapping_add(self.y as u32))
            }
            Mode::Abs => {
                let a = self.fetch16::<W, B>(bus);
                Self::lin(dbr | a as u32)
            }
            Mode::AbsX | Mode::AbsY => {
                let a = self.fetch16::<W, B>(bus);
                let base = dbr | a as u32;
                let idx = if mode == Mode::AbsX { self.x } else { self.y };
                let ea = base.wrapping_add(idx as u32) & 0xff_ffff;
                self.index_cycle::<W, B>(bus, base, ea, w);
                Self::lin(ea)
            }
            Mode::Long | Mode::LongX => {
                let a = self.fetch16::<W, B>(bus) as u32;
                let bank = self.fetch8::<W, B>(bus) as u32;
                let base = bank << 16 | a;
                let idx = if mode == Mode::LongX {
                    self.x as u32
                } else {
                    0
                };
                Self::lin(base.wrapping_add(idx))
            }
            Mode::Sr => {
                let o = self.fetch8::<W, B>(bus);
                bus.idle();
                Self::bank0(self.s.wrapping_add(o as u16))
            }
            Mode::SrIndY => {
                let o = self.fetch8::<W, B>(bus);
                bus.idle();
                let p = self.s.wrapping_add(o as u16);
                let lo = bus.read(p as u32) as u32;
                let hi = bus.read(p.wrapping_add(1) as u32) as u32;
                bus.idle();
                let base = dbr | hi << 8 | lo;
                Self::lin(base.wrapping_add(self.y as u32))
            }
        }
    }

    fn read_operand<W: Ctx, B: Bus>(&mut self, bus: &mut B, mode: Mode, wide: bool) -> u16 {
        if mode == Mode::Imm {
            if wide {
                self.fetch16::<W, B>(bus)
            } else {
                self.fetch8::<W, B>(bus) as u16
            }
        } else {
            let ea = self.ea::<W, B>(bus, mode, false);
            self.read_data(bus, ea, wide)
        }
    }

    fn rmw<W: Ctx, B: Bus, F: FnOnce(u8, u16, bool) -> (u16, u8)>(
        &mut self,
        bus: &mut B,
        mode: Mode,
        f: F,
    ) {
        let wide = W::m(self);
        let ea = self.ea::<W, B>(bus, mode, true);
        let v = self.read_data(bus, ea, wide);
        bus.idle();
        let (r, p) = f(self.p, v, wide);
        self.p = p;
        // 16-bit read-modify-write stores the high byte first.
        if wide {
            bus.write(ea.next(), (r >> 8) as u8);
        }
        bus.write(ea.a, r as u8);
    }

    #[inline]
    fn set_a(&mut self, v: u16, wide: bool) {
        self.a = if wide { v } else { self.a & 0xff00 | v & 0xff };
    }

    #[inline]
    fn a_val(&self, wide: bool) -> u16 {
        if wide {
            self.a
        } else {
            self.a & 0xff
        }
    }

    // ---- instruction groups ------------------------------------------------------------------------------------

    fn alu_op<W: Ctx, B: Bus>(&mut self, bus: &mut B, op: u8, mode: Mode) {
        let wide = W::m(self);
        if op == 4 {
            let ea = self.ea::<W, B>(bus, mode, true);
            self.write_data(bus, ea, self.a, wide);
            return;
        }
        let v = self.read_operand::<W, B>(bus, mode, wide);
        let a = self.a_val(wide);
        let (r, p) = match op {
            0 => alu::ora(self.p, a, v, wide),
            1 => alu::and(self.p, a, v, wide),
            2 => alu::eor(self.p, a, v, wide),
            3 => alu::adc(self.p, a, v, wide),
            5 => (v, alu::set_nz(self.p, v, wide)),
            6 => {
                self.p = alu::cmp(self.p, a, v, wide);
                return;
            }
            _ => alu::sbc(self.p, a, v, wide),
        };
        self.p = p;
        self.set_a(r, wide);
    }

    fn compare<W: Ctx, B: Bus>(&mut self, bus: &mut B, reg: u16, mode: Mode) {
        let wide = W::x(self);
        let v = self.read_operand::<W, B>(bus, mode, wide);
        let r = if wide { reg } else { reg & 0xff };
        self.p = alu::cmp(self.p, r, v, wide);
    }

    fn load_index<W: Ctx, B: Bus>(&mut self, bus: &mut B, mode: Mode) -> u16 {
        let wide = W::x(self);
        let v = self.read_operand::<W, B>(bus, mode, wide);
        self.p = alu::set_nz(self.p, v, wide);
        v
    }

    fn store<W: Ctx, B: Bus>(&mut self, bus: &mut B, mode: Mode, v: u16, wide: bool) {
        let ea = self.ea::<W, B>(bus, mode, true);
        self.write_data(bus, ea, v, wide);
    }

    fn branch<W: Ctx, B: Bus>(&mut self, bus: &mut B, cond: bool) {
        let off = self.fetch8::<W, B>(bus) as i8;
        if cond {
            bus.idle();
            let t = self.pc.wrapping_add(off as u16);
            if self.e && (t ^ self.pc) & 0xff00 != 0 {
                bus.idle();
            }
            self.pc = t;
        }
    }

    /// Implied-mode transfer into the accumulator or an index register, setting N/Z.
    fn transfer(&mut self, src: u16, to_a: bool, to_x: bool, to_y: bool, wide: bool) {
        let v = if wide { src } else { src & 0xff };
        if to_a {
            self.set_a(v, wide);
        } else if to_x {
            self.x = v;
        } else if to_y {
            self.y = v;
        }
        self.p = alu::set_nz(self.p, v, wide);
    }

    fn interrupt<W: Ctx, B: Bus>(&mut self, bus: &mut B, kind: Int) {
        match kind {
            Int::Brk | Int::Cop => {
                // The opcode has been fetched; fetch the signature byte (PC advances past it).
                self.fetch8::<W, B>(bus);
            }
            Int::Irq | Int::Nmi => {
                bus.read(self.pc_addr());
                bus.read(self.pc_addr());
            }
        }
        if !self.e {
            let pbr = self.pbr;
            self.push(bus, pbr, true);
        }
        let pc = self.pc;
        self.push16(bus, pc, false);
        let mut pv = self.p;
        if self.e {
            // The B flag (bit 4) is set for software interrupts (BRK, COP) only.
            pv = if matches!(kind, Int::Brk | Int::Cop) {
                pv | X
            } else {
                pv & !X
            };
        }
        self.push(bus, pv, false);
        self.p |= I;
        self.p &= !D;
        let vec = match (self.e, kind) {
            (false, Int::Cop) => 0xffe4,
            (false, Int::Brk) => 0xffe6,
            (false, Int::Nmi) => 0xffea,
            (false, Int::Irq) => 0xffee,
            (true, Int::Cop) => 0xfff4,
            (true, Int::Nmi) => 0xfffa,
            (true, _) => 0xfffe,
        };
        let lo = bus.read(vec) as u16;
        let hi = bus.read(vec + 1) as u16;
        self.pbr = 0;
        self.pc = hi << 8 | lo;
        self.irq_inhibit = true;
        if self.e {
            self.s = 0x100 | (self.s & 0xff);
        }
    }

    fn block_move<W: Ctx, B: Bus>(&mut self, bus: &mut B, inc: bool) {
        let dst = self.fetch8::<W, B>(bus);
        let src = self.fetch8::<W, B>(bus);
        self.dbr = dst;
        let v = bus.read((src as u32) << 16 | self.x as u32);
        bus.write((dst as u32) << 16 | self.y as u32, v);
        let wide = W::x(self);
        let step = |r: u16| -> u16 {
            let n = if inc {
                r.wrapping_add(1)
            } else {
                r.wrapping_sub(1)
            };
            if wide {
                n
            } else {
                n & 0xff
            }
        };
        self.x = step(self.x);
        self.y = step(self.y);
        bus.idle();
        bus.idle();
        self.a = self.a.wrapping_sub(1);
        if self.a != 0xffff {
            self.pc = self.pc.wrapping_sub(3);
        }
    }

    #[inline(always)]
    fn exec<W: Ctx, B: Bus>(&mut self, bus: &mut B, op: u8) {
        use Mode::*;
        // Regular ALU group (ORA AND EOR ADC STA LDA CMP SBC) in all its addressing modes.
        let alu_mode = match op & 3 {
            1 if op != 0x89 => Some(match (op >> 2) & 7 {
                0 => IndX,
                1 => Dp,
                2 => Imm,
                3 => Abs,
                4 => IndY,
                5 => DpX,
                6 => AbsY,
                _ => AbsX,
            }),
            2 if op & 0x1c == 0x10 => Some(Ind),
            3 => match (op >> 2) & 7 {
                0 => Some(Sr),
                1 => Some(IndL),
                3 => Some(Long),
                4 => Some(SrIndY),
                5 => Some(IndLY),
                7 => Some(LongX),
                _ => None,
            },
            _ => None,
        };
        if let Some(mode) = alu_mode {
            self.alu_op::<W, B>(bus, op >> 5, mode);
            return;
        }
        let xw = W::x(self);
        let mw = W::m(self);
        match op {
            // -- control flow --
            0x00 => self.interrupt::<W, B>(bus, Int::Brk),
            0x02 => self.interrupt::<W, B>(bus, Int::Cop),
            0x10 => self.branch::<W, B>(bus, self.p & alu::N == 0),
            0x30 => self.branch::<W, B>(bus, self.p & alu::N != 0),
            0x50 => self.branch::<W, B>(bus, self.p & alu::V == 0),
            0x70 => self.branch::<W, B>(bus, self.p & alu::V != 0),
            0x80 => self.branch::<W, B>(bus, true),
            0x90 => self.branch::<W, B>(bus, self.p & C == 0),
            0xb0 => self.branch::<W, B>(bus, self.p & C != 0),
            0xd0 => self.branch::<W, B>(bus, self.p & alu::Z == 0),
            0xf0 => self.branch::<W, B>(bus, self.p & alu::Z != 0),
            0x82 => {
                let off = self.fetch16::<W, B>(bus);
                bus.idle();
                self.pc = self.pc.wrapping_add(off);
            }
            0x4c => {
                self.pc = self.fetch16::<W, B>(bus);
            }
            0x5c => {
                let a = self.fetch16::<W, B>(bus);
                let bank = self.fetch8::<W, B>(bus);
                self.pc = a;
                self.pbr = bank;
            }
            0x6c => {
                let a = self.fetch16::<W, B>(bus);
                let ea = Self::bank0(a);
                self.pc = self.read16(bus, ea);
            }
            0xdc => {
                let a = self.fetch16::<W, B>(bus);
                let lo = bus.read(a as u32) as u16;
                let hi = bus.read(a.wrapping_add(1) as u32) as u16;
                let bank = bus.read(a.wrapping_add(2) as u32);
                self.pc = hi << 8 | lo;
                self.pbr = bank;
            }
            0x7c => {
                let a = self.fetch16::<W, B>(bus);
                bus.idle();
                let p = a.wrapping_add(self.x);
                let lo = bus.read((self.pbr as u32) << 16 | p as u32) as u16;
                let hi = bus.read((self.pbr as u32) << 16 | p.wrapping_add(1) as u32) as u16;
                self.pc = hi << 8 | lo;
            }
            0x20 => {
                let a = self.fetch16::<W, B>(bus);
                bus.idle();
                let ret = self.pc.wrapping_sub(1);
                self.push16(bus, ret, false);
                self.pc = a;
            }
            0xfc => {
                let lo = self.fetch8::<W, B>(bus) as u16;
                let ret = self.pc;
                self.push16(bus, ret, true);
                let hi = self.fetch8::<W, B>(bus) as u16;
                bus.idle();
                let p = (hi << 8 | lo).wrapping_add(self.x);
                let l = bus.read((self.pbr as u32) << 16 | p as u32) as u16;
                let h = bus.read((self.pbr as u32) << 16 | p.wrapping_add(1) as u32) as u16;
                self.pc = h << 8 | l;
            }
            0x22 => {
                let a = self.fetch16::<W, B>(bus);
                let pbr = self.pbr;
                self.push(bus, pbr, true);
                bus.idle();
                let bank = self.fetch8::<W, B>(bus);
                let ret = self.pc.wrapping_sub(1);
                self.push16(bus, ret, true);
                self.pc = a;
                self.pbr = bank;
            }
            0x60 => {
                bus.idle();
                bus.idle();
                let r = self.pull16(bus, false);
                bus.idle();
                self.pc = r.wrapping_add(1);
            }
            0x6b => {
                bus.idle();
                bus.idle();
                let r = self.pull16(bus, true);
                let bank = self.pull(bus, true);
                self.pc = r.wrapping_add(1);
                self.pbr = bank;
            }
            0x40 => {
                bus.idle();
                bus.idle();
                let p = self.pull(bus, false);
                self.set_flags(p);
                self.pc = self.pull16(bus, false);
                if !self.e {
                    self.pbr = self.pull(bus, true);
                }
            }
            0xcb => {
                bus.idle();
                bus.idle();
                bus.idle();
                self.waiting = true;
            }
            0xdb => {
                bus.idle();
                bus.idle();
                bus.idle();
                self.stopped = true;
            }
            0x42 => {
                // WDM: the signature byte is skipped without a program-bus fetch.
                bus.idle();
                self.pc = self.pc.wrapping_add(1);
            }
            0xea => bus.idle(),
            // -- flags --
            0x18 => {
                bus.idle();
                self.p &= !C;
            }
            0x38 => {
                bus.idle();
                self.p |= C;
            }
            0x58 => {
                bus.idle();
                self.p &= !I;
            }
            0x78 => {
                bus.idle();
                self.p |= I;
            }
            0xb8 => {
                bus.idle();
                self.p &= !alu::V;
            }
            0xd8 => {
                bus.idle();
                self.p &= !D;
            }
            0xf8 => {
                bus.idle();
                self.p |= D;
            }
            0xc2 => {
                let m = self.fetch8::<W, B>(bus);
                bus.idle();
                let p = self.p & !m;
                self.set_flags(p);
            }
            0xe2 => {
                let m = self.fetch8::<W, B>(bus);
                bus.idle();
                let p = self.p | m;
                self.set_flags(p);
            }
            0xfb => {
                bus.idle();
                let c = self.p & C != 0;
                self.p = self.p & !C | self.e as u8;
                self.e = c;
                if self.e {
                    self.p |= M | X;
                    self.x &= 0xff;
                    self.y &= 0xff;
                    self.s = 0x100 | (self.s & 0xff);
                }
            }
            // -- stack --
            0x48 => {
                bus.idle();
                if mw {
                    let a = self.a;
                    self.push16(bus, a, false);
                } else {
                    let a = self.a as u8;
                    self.push(bus, a, false);
                }
            }
            0xda | 0x5a => {
                bus.idle();
                let r = if op == 0xda { self.x } else { self.y };
                if xw {
                    self.push16(bus, r, false);
                } else {
                    self.push(bus, r as u8, false);
                }
            }
            0x08 => {
                bus.idle();
                let p = self.p;
                self.push(bus, p, false);
            }
            0x0b => {
                bus.idle();
                let d = self.d;
                self.push16(bus, d, true);
            }
            0x8b => {
                bus.idle();
                let b = self.dbr;
                self.push(bus, b, true);
            }
            0x4b => {
                bus.idle();
                let b = self.pbr;
                self.push(bus, b, true);
            }
            0x68 => {
                bus.idle();
                bus.idle();
                let v = if mw {
                    self.pull16(bus, false)
                } else {
                    self.pull(bus, false) as u16
                };
                self.p = alu::set_nz(self.p, v, mw);
                self.set_a(v, mw);
            }
            0xfa | 0x7a => {
                bus.idle();
                bus.idle();
                let v = if xw {
                    self.pull16(bus, false)
                } else {
                    self.pull(bus, false) as u16
                };
                self.p = alu::set_nz(self.p, v, xw);
                if op == 0xfa {
                    self.x = v;
                } else {
                    self.y = v;
                }
            }
            0x28 => {
                bus.idle();
                bus.idle();
                let p = self.pull(bus, false);
                self.set_flags(p);
            }
            0x2b => {
                bus.idle();
                bus.idle();
                let v = self.pull16(bus, true);
                self.p = alu::set_nz(self.p, v, true);
                self.d = v;
            }
            0xab => {
                bus.idle();
                bus.idle();
                let v = self.pull(bus, true);
                self.p = alu::set_nz(self.p, v as u16, false);
                self.dbr = v;
            }
            0xf4 => {
                let v = self.fetch16::<W, B>(bus);
                self.push16(bus, v, true);
            }
            0xd4 => {
                let o = self.fetch8::<W, B>(bus);
                self.dp_penalty(bus);
                let p = self.dp_eff(o, 0);
                let v = self.read16(bus, Self::bank0(p)); // PEI never page-wraps
                self.push16(bus, v, true);
            }
            0x62 => {
                let off = self.fetch16::<W, B>(bus);
                bus.idle();
                let v = self.pc.wrapping_add(off);
                self.push16(bus, v, true);
            }
            // -- block moves --
            0x44 => self.block_move::<W, B>(bus, false),
            0x54 => self.block_move::<W, B>(bus, true),
            // -- transfers --
            0xaa => {
                bus.idle();
                self.transfer(self.a, false, true, false, xw);
            }
            0xa8 => {
                bus.idle();
                self.transfer(self.a, false, false, true, xw);
            }
            0x8a => {
                bus.idle();
                self.transfer(self.x, true, false, false, mw);
            }
            0x98 => {
                bus.idle();
                self.transfer(self.y, true, false, false, mw);
            }
            0x9b => {
                bus.idle();
                self.transfer(self.x, false, false, true, xw);
            }
            0xbb => {
                bus.idle();
                self.transfer(self.y, false, true, false, xw);
            }
            0xba => {
                bus.idle();
                self.transfer(self.s, false, true, false, xw);
            }
            0x9a => {
                bus.idle();
                self.s = if self.e {
                    0x100 | self.x & 0xff
                } else {
                    self.x
                };
            }
            0x1b => {
                bus.idle();
                self.s = if self.e {
                    0x100 | self.a & 0xff
                } else {
                    self.a
                };
            }
            0x3b => {
                bus.idle();
                self.a = self.s;
                self.p = alu::set_nz(self.p, self.a, true);
            }
            0x5b => {
                bus.idle();
                self.d = self.a;
                self.p = alu::set_nz(self.p, self.d, true);
            }
            0x7b => {
                bus.idle();
                self.a = self.d;
                self.p = alu::set_nz(self.p, self.a, true);
            }
            0xeb => {
                bus.idle();
                bus.idle();
                self.a = self.a.swap_bytes();
                self.p = alu::set_nz(self.p, self.a & 0xff, false);
            }
            // -- register inc/dec, accumulator shifts --
            0xe8 | 0xc8 | 0xca | 0x88 => {
                bus.idle();
                let (r, p) = match op {
                    0xe8 => alu::inc(self.p, self.x, xw),
                    0xc8 => alu::inc(self.p, self.y, xw),
                    0xca => alu::dec(self.p, self.x, xw),
                    _ => alu::dec(self.p, self.y, xw),
                };
                self.p = p;
                if op == 0xe8 || op == 0xca {
                    self.x = r;
                } else {
                    self.y = r;
                }
            }
            0x1a | 0x3a | 0x0a | 0x2a | 0x4a | 0x6a => {
                bus.idle();
                let f: Rmw = match op {
                    0x1a => alu::inc,
                    0x3a => alu::dec,
                    0x0a => alu::asl,
                    0x2a => alu::rol,
                    0x4a => alu::lsr,
                    _ => alu::ror,
                };
                let (r, p) = f(self.p, self.a_val(mw), mw);
                self.p = p;
                self.set_a(r, mw);
            }
            // -- memory read-modify-write --
            0x06 => self.rmw::<W, B, _>(bus, Dp, alu::asl),
            0x0e => self.rmw::<W, B, _>(bus, Abs, alu::asl),
            0x16 => self.rmw::<W, B, _>(bus, DpX, alu::asl),
            0x1e => self.rmw::<W, B, _>(bus, AbsX, alu::asl),
            0x26 => self.rmw::<W, B, _>(bus, Dp, alu::rol),
            0x2e => self.rmw::<W, B, _>(bus, Abs, alu::rol),
            0x36 => self.rmw::<W, B, _>(bus, DpX, alu::rol),
            0x3e => self.rmw::<W, B, _>(bus, AbsX, alu::rol),
            0x46 => self.rmw::<W, B, _>(bus, Dp, alu::lsr),
            0x4e => self.rmw::<W, B, _>(bus, Abs, alu::lsr),
            0x56 => self.rmw::<W, B, _>(bus, DpX, alu::lsr),
            0x5e => self.rmw::<W, B, _>(bus, AbsX, alu::lsr),
            0x66 => self.rmw::<W, B, _>(bus, Dp, alu::ror),
            0x6e => self.rmw::<W, B, _>(bus, Abs, alu::ror),
            0x76 => self.rmw::<W, B, _>(bus, DpX, alu::ror),
            0x7e => self.rmw::<W, B, _>(bus, AbsX, alu::ror),
            0xc6 => self.rmw::<W, B, _>(bus, Dp, alu::dec),
            0xce => self.rmw::<W, B, _>(bus, Abs, alu::dec),
            0xd6 => self.rmw::<W, B, _>(bus, DpX, alu::dec),
            0xde => self.rmw::<W, B, _>(bus, AbsX, alu::dec),
            0xe6 => self.rmw::<W, B, _>(bus, Dp, alu::inc),
            0xee => self.rmw::<W, B, _>(bus, Abs, alu::inc),
            0xf6 => self.rmw::<W, B, _>(bus, DpX, alu::inc),
            0xfe => self.rmw::<W, B, _>(bus, AbsX, alu::inc),
            0x04 | 0x0c => {
                let a = self.a_val(mw);
                self.rmw::<W, B, _>(bus, if op == 0x04 { Dp } else { Abs }, |p, v, w| {
                    alu::tsb(p, a, v, w)
                });
            }
            0x14 | 0x1c => {
                let a = self.a_val(mw);
                self.rmw::<W, B, _>(bus, if op == 0x14 { Dp } else { Abs }, |p, v, w| {
                    alu::trb(p, a, v, w)
                });
            }
            // -- BIT --
            0x24 | 0x2c | 0x34 | 0x3c => {
                let mode = match op {
                    0x24 => Dp,
                    0x2c => Abs,
                    0x34 => DpX,
                    _ => AbsX,
                };
                let v = self.read_operand::<W, B>(bus, mode, mw);
                self.p = alu::bit(self.p, self.a_val(mw), v, mw);
            }
            0x89 => {
                let v = self.read_operand::<W, B>(bus, Imm, mw);
                self.p = alu::bit_imm(self.p, self.a_val(mw), v, mw);
            }
            // -- STZ / STX / STY --
            0x64 => self.store::<W, B>(bus, Dp, 0, mw),
            0x74 => self.store::<W, B>(bus, DpX, 0, mw),
            0x9c => self.store::<W, B>(bus, Abs, 0, mw),
            0x9e => self.store::<W, B>(bus, AbsX, 0, mw),
            0x86 => self.store::<W, B>(bus, Dp, self.x, xw),
            0x8e => self.store::<W, B>(bus, Abs, self.x, xw),
            0x96 => self.store::<W, B>(bus, DpY, self.x, xw),
            0x84 => self.store::<W, B>(bus, Dp, self.y, xw),
            0x8c => self.store::<W, B>(bus, Abs, self.y, xw),
            0x94 => self.store::<W, B>(bus, DpX, self.y, xw),
            // -- LDX / LDY / CPX / CPY --
            0xa2 => self.x = self.load_index::<W, B>(bus, Imm),
            0xa6 => self.x = self.load_index::<W, B>(bus, Dp),
            0xae => self.x = self.load_index::<W, B>(bus, Abs),
            0xb6 => self.x = self.load_index::<W, B>(bus, DpY),
            0xbe => self.x = self.load_index::<W, B>(bus, AbsY),
            0xa0 => self.y = self.load_index::<W, B>(bus, Imm),
            0xa4 => self.y = self.load_index::<W, B>(bus, Dp),
            0xac => self.y = self.load_index::<W, B>(bus, Abs),
            0xb4 => self.y = self.load_index::<W, B>(bus, DpX),
            0xbc => self.y = self.load_index::<W, B>(bus, AbsX),
            0xe0 => self.compare::<W, B>(bus, self.x, Imm),
            0xe4 => self.compare::<W, B>(bus, self.x, Dp),
            0xec => self.compare::<W, B>(bus, self.x, Abs),
            0xc0 => self.compare::<W, B>(bus, self.y, Imm),
            0xc4 => self.compare::<W, B>(bus, self.y, Dp),
            0xcc => self.compare::<W, B>(bus, self.y, Abs),
            _ => unreachable!("opcode {op:#04x}"),
        }
    }
}
