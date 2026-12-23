//! SPC700 core.
//!
//! The core is generic over a [`Bus`]; `step` executes one instruction and
//! returns its cost in SPC clock cycles (1.024 MHz). ALU/flag helpers are free
//! functions on a PSW byte so a lifter can reuse them.

pub const C: u8 = 0x01;
pub const Z: u8 = 0x02;
pub const I: u8 = 0x04;
pub const H: u8 = 0x08;
pub const B: u8 = 0x10;
pub const P: u8 = 0x20;
pub const V: u8 = 0x40;
pub const N: u8 = 0x80;

pub trait Bus {
    fn read(&mut self, addr: u16) -> u8;
    fn write(&mut self, addr: u16, v: u8);
    /// Instruction/operand fetch (not a timed data access).
    fn fetch(&mut self, addr: u16) -> u8 {
        self.read(addr)
    }
    /// Called before each data read/write of an instruction with the 0-based cycle of that
    /// instruction on which the access happens on hardware.
    fn timing(&mut self, _cycle: u8) {}
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cpu {
    pub a: u8,
    pub x: u8,
    pub y: u8,
    pub sp: u8,
    pub pc: u16,
    pub psw: u8,
    /// Set by SLEEP/STOP; the core then idles (3 cycles per step) at the same PC.
    pub halted: bool,
    op: u8,
    acc: u8,
}

impl Cpu {
    /// Registers, for save states (see `snes-state`).
    pub fn state(&mut self, s: &mut dyn snes_state::Stream) {
        let Cpu {
            a,
            x,
            y,
            sp,
            pc,
            psw,
            halted,
            op,
            acc,
        } = self;
        s.u8(a);
        s.u8(x);
        s.u8(y);
        s.u8(sp);
        s.u16(pc);
        s.u8(psw);
        s.bool(halted);
        s.u8(op);
        s.u8(acc);
    }
}

/// Base cycle counts by `[opcode & 15][opcode >> 4]`; taken branches add 2 (see `step`).
const COLS: [[u8; 16]; 16] = [
    [2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 3, 2, 2, 2],
    [8; 16],
    [4; 16],
    [5; 16],
    [3, 4, 3, 4, 3, 4, 3, 4, 3, 4, 3, 4, 4, 5, 3, 4],
    [4, 5, 4, 5, 4, 5, 4, 5, 4, 5, 4, 5, 5, 6, 4, 5],
    [3, 5, 3, 5, 3, 5, 3, 5, 3, 5, 3, 5, 4, 6, 3, 5],
    [6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 7, 7, 6, 6],
    [2, 5, 2, 5, 2, 5, 2, 5, 2, 5, 2, 5, 2, 4, 2, 3],
    [6, 5, 6, 5, 6, 5, 6, 5, 6, 5, 6, 5, 5, 5, 4, 4],
    [5, 6, 5, 6, 4, 4, 4, 5, 5, 5, 4, 5, 6, 5, 5, 5],
    [4, 5, 4, 5, 4, 5, 4, 5, 4, 5, 4, 5, 4, 5, 3, 4],
    [5, 2, 5, 2, 5, 2, 5, 2, 5, 2, 5, 2, 5, 2, 4, 2],
    [4, 2, 4, 2, 4, 2, 4, 2, 2, 2, 2, 2, 2, 2, 3, 2],
    [6, 4, 5, 3, 6, 4, 5, 3, 4, 12, 4, 3, 4, 6, 4, 4],
    [8, 6, 4, 8, 6, 3, 5, 6, 5, 5, 4, 4, 9, 3, 3, 3],
];

/// Base cycle count of an opcode (without the +2 of a taken branch).
pub fn base_cycles(op: u8) -> u32 {
    COLS[(op & 15) as usize][(op >> 4) as usize] as u32
}

#[inline]
pub fn set_nz(psw: &mut u8, v: u8) {
    *psw = (*psw & !(N | Z)) | (v & N) | if v == 0 { Z } else { 0 };
}

#[inline]
fn set_flag(psw: &mut u8, f: u8, on: bool) {
    if on {
        *psw |= f
    } else {
        *psw &= !f
    }
}

pub fn adc(psw: &mut u8, a: u8, b: u8) -> u8 {
    let c = (*psw & C) as u16;
    let sum = a as u16 + b as u16 + c;
    let r = sum as u8;
    set_flag(psw, C, sum > 0xFF);
    set_flag(psw, H, (a & 0xF) as u16 + (b & 0xF) as u16 + c > 0xF);
    set_flag(psw, V, (!(a ^ b) & (a ^ r) & 0x80) != 0);
    set_nz(psw, r);
    r
}

pub fn sbc(psw: &mut u8, a: u8, b: u8) -> u8 {
    adc(psw, a, !b)
}

pub fn cmp(psw: &mut u8, a: u8, b: u8) {
    let r = a.wrapping_sub(b);
    set_flag(psw, C, a >= b);
    set_nz(psw, r);
}

pub fn asl(psw: &mut u8, v: u8) -> u8 {
    set_flag(psw, C, v & 0x80 != 0);
    let r = v << 1;
    set_nz(psw, r);
    r
}
pub fn lsr(psw: &mut u8, v: u8) -> u8 {
    set_flag(psw, C, v & 1 != 0);
    let r = v >> 1;
    set_nz(psw, r);
    r
}
pub fn rol(psw: &mut u8, v: u8) -> u8 {
    let c = *psw & C;
    set_flag(psw, C, v & 0x80 != 0);
    let r = (v << 1) | c;
    set_nz(psw, r);
    r
}
pub fn ror(psw: &mut u8, v: u8) -> u8 {
    let c = *psw & C;
    set_flag(psw, C, v & 1 != 0);
    let r = (v >> 1) | (c << 7);
    set_nz(psw, r);
    r
}

/// The six-way ALU group (OR, AND, EOR, CMP, ADC, SBC selected by `f` = opcode >> 5).
pub fn alu(f: u8, psw: &mut u8, a: u8, b: u8) -> u8 {
    match f {
        0 => {
            let r = a | b;
            set_nz(psw, r);
            r
        }
        1 => {
            let r = a & b;
            set_nz(psw, r);
            r
        }
        2 => {
            let r = a ^ b;
            set_nz(psw, r);
            r
        }
        3 => {
            cmp(psw, a, b);
            a
        }
        4 => adc(psw, a, b),
        _ => sbc(psw, a, b),
    }
}

fn set_nz16(psw: &mut u8, v: u16) {
    *psw = (*psw & !(N | Z)) | ((v >> 8) as u8 & N) | if v == 0 { Z } else { 0 };
}

pub fn addw(psw: &mut u8, ya: u16, m: u16) -> u16 {
    *psw &= !C;
    let lo = adc(psw, ya as u8, m as u8);
    let hi = adc(psw, (ya >> 8) as u8, (m >> 8) as u8);
    let r = (hi as u16) << 8 | lo as u16;
    set_flag(psw, Z, r == 0);
    r
}

pub fn subw(psw: &mut u8, ya: u16, m: u16) -> u16 {
    *psw |= C;
    let lo = sbc(psw, ya as u8, m as u8);
    let hi = sbc(psw, (ya >> 8) as u8, (m >> 8) as u8);
    let r = (hi as u16) << 8 | lo as u16;
    set_flag(psw, Z, r == 0);
    r
}

pub fn cmpw(psw: &mut u8, ya: u16, m: u16) {
    set_flag(psw, C, ya >= m);
    set_nz16(psw, ya.wrapping_sub(m));
}

/// DIV YA,X -> (A quotient, Y remainder), updating V, H, N, Z.
pub fn div(psw: &mut u8, ya: u16, x: u8) -> (u8, u8) {
    let y = (ya >> 8) as u8;
    set_flag(psw, H, (y & 15) >= (x & 15));
    set_flag(psw, V, y >= x);
    let (ya, x32) = (ya as u32, x as u32);
    let (q, r) = if (y as u32) < (x32 << 1) {
        (ya / x32.max(1), ya % x32.max(1))
    } else {
        let t = ya - (x32 << 9);
        (255 - t / (256 - x32), x32 + t % (256 - x32))
    };
    set_nz(psw, q as u8);
    (q as u8, r as u8)
}

pub fn daa(psw: &mut u8, a: u8) -> u8 {
    let mut a = a as u16;
    if *psw & C != 0 || a > 0x99 {
        a += 0x60;
        *psw |= C;
    }
    if *psw & H != 0 || (a & 0xF) > 9 {
        a += 6;
    }
    set_nz(psw, a as u8);
    a as u8
}

pub fn das(psw: &mut u8, a: u8) -> u8 {
    let mut a = a as i16;
    if *psw & C == 0 || a > 0x99 {
        a -= 0x60;
        *psw &= !C;
    }
    if *psw & H == 0 || (a & 0xF) > 9 {
        a -= 6;
    }
    set_nz(psw, a as u8);
    a as u8
}

impl Cpu {
    pub fn new() -> Self {
        Cpu {
            sp: 0xEF,
            ..Default::default()
        }
    }

    /// Reset: PC from the reset vector at $FFFE, SP=$EF, PSW cleared.
    pub fn reset<Bs: Bus>(&mut self, bus: &mut Bs) {
        *self = Cpu::new();
        self.pc = rd16(bus, 0xFFFE);
    }

    /// Data read at the cycle (within the instruction) it occurs on hardware.
    #[inline]
    fn rd<Bs: Bus>(&mut self, bus: &mut Bs, a: u16) -> u8 {
        self.stamp(bus);
        bus.read(a)
    }
    #[inline]
    fn wr<Bs: Bus>(&mut self, bus: &mut Bs, a: u16, v: u8) {
        self.stamp(bus);
        bus.write(a, v)
    }
    #[inline]
    fn stamp<Bs: Bus>(&mut self, bus: &mut Bs) {
        let c = crate::timing::ACCESS_CYCLE[self.op as usize]
            [(self.acc as usize).min(crate::timing::MAX_ACCESSES - 1)];
        self.acc += 1;
        bus.timing(c);
    }

    #[inline]
    fn fetch<Bs: Bus>(&mut self, bus: &mut Bs) -> u8 {
        let v = bus.fetch(self.pc);
        self.pc = self.pc.wrapping_add(1);
        v
    }
    #[inline]
    fn fetch16<Bs: Bus>(&mut self, bus: &mut Bs) -> u16 {
        let lo = self.fetch(bus) as u16;
        lo | (self.fetch(bus) as u16) << 8
    }
    #[inline]
    fn dp(&self, o: u8) -> u16 {
        ((self.psw & P) as u16) << 3 | o as u16
    }
    fn dp16<Bs: Bus>(&mut self, bus: &mut Bs, o: u8) -> u16 {
        let lo = self.rd(bus, self.dp(o)) as u16;
        lo | (self.rd(bus, self.dp(o.wrapping_add(1))) as u16) << 8
    }
    fn push<Bs: Bus>(&mut self, bus: &mut Bs, v: u8) {
        self.wr(bus, 0x100 | self.sp as u16, v);
        self.sp = self.sp.wrapping_sub(1);
    }
    fn pop<Bs: Bus>(&mut self, bus: &mut Bs) -> u8 {
        self.sp = self.sp.wrapping_add(1);
        self.rd(bus, 0x100 | self.sp as u16)
    }
    fn push16<Bs: Bus>(&mut self, bus: &mut Bs, v: u16) {
        self.push(bus, (v >> 8) as u8);
        self.push(bus, v as u8);
    }
    fn pop16<Bs: Bus>(&mut self, bus: &mut Bs) -> u16 {
        let lo = self.pop(bus) as u16;
        lo | (self.pop(bus) as u16) << 8
    }
    /// Effective address of the A-operand addressing forms selected by `op & 0x1F`.
    fn ea<Bs: Bus>(&mut self, bus: &mut Bs, op: u8) -> u16 {
        match op & 0x1F {
            0x04 => {
                let d = self.fetch(bus);
                self.dp(d)
            }
            0x14 => {
                let d = self.fetch(bus).wrapping_add(self.x);
                self.dp(d)
            }
            0x05 => self.fetch16(bus),
            0x15 => self.fetch16(bus).wrapping_add(self.x as u16),
            0x16 => self.fetch16(bus).wrapping_add(self.y as u16),
            0x06 => self.dp(self.x),
            0x07 => {
                let d = self.fetch(bus).wrapping_add(self.x);
                self.dp16(bus, d)
            }
            _ => {
                // 0x17: [dp]+Y
                let d = self.fetch(bus);
                self.dp16(bus, d).wrapping_add(self.y as u16)
            }
        }
    }
    fn rel(&mut self, bus: &mut impl Bus, take: bool, cyc: &mut u32) {
        let r = self.fetch(bus) as i8;
        if take {
            self.pc = self.pc.wrapping_add(r as u16);
            *cyc += 2;
        }
    }
    fn bit_operand(&mut self, bus: &mut impl Bus) -> (u16, u8) {
        let v = self.fetch16(bus);
        (v & 0x1FFF, (v >> 13) as u8)
    }

    /// Execute one instruction; returns the cycles it took.
    pub fn step<Bs: Bus>(&mut self, bus: &mut Bs) -> u32 {
        if self.halted {
            return 3;
        }
        let op = self.fetch(bus);
        self.op = op;
        self.acc = 0;
        let mut cyc = base_cycles(op);
        let lo = op & 15;
        // ALU group: OR AND EOR CMP ADC SBC with all addressing forms.
        if op < 0xC0 && (4..=9).contains(&lo) {
            let f = op >> 5;
            let odd = op & 0x10 != 0;
            match lo {
                4..=7 => {
                    let ea = self.ea(bus, op);
                    let m = self.rd(bus, ea);
                    let r = alu(f, &mut self.psw, self.a, m);
                    if f != 3 {
                        self.a = r;
                    }
                }
                8 if !odd => {
                    let m = self.fetch(bus);
                    let r = alu(f, &mut self.psw, self.a, m);
                    if f != 3 {
                        self.a = r;
                    }
                }
                _ => {
                    let (src, dst) = if lo == 8 {
                        let imm = self.fetch(bus);
                        let d = self.fetch(bus);
                        (imm, self.dp(d))
                    } else if !odd {
                        let s = self.fetch(bus);
                        let d = self.fetch(bus);
                        (self.rd(bus, self.dp(s)), self.dp(d))
                    } else {
                        (self.rd(bus, self.dp(self.y)), self.dp(self.x))
                    };
                    let m = self.rd(bus, dst);
                    let r = alu(f, &mut self.psw, m, src);
                    if f != 3 {
                        self.wr(bus, dst, r);
                    }
                }
            }
            return cyc;
        }
        // Shift/inc/dec group.
        if op < 0xC0 && (lo == 0xB || lo == 0xC) {
            let f = op >> 5;
            let odd = op & 0x10 != 0;
            let shift = |psw: &mut u8, v: u8| -> u8 {
                match f {
                    0 => asl(psw, v),
                    1 => rol(psw, v),
                    2 => lsr(psw, v),
                    3 => ror(psw, v),
                    4 => {
                        let r = v.wrapping_sub(1);
                        set_nz(psw, r);
                        r
                    }
                    _ => {
                        let r = v.wrapping_add(1);
                        set_nz(psw, r);
                        r
                    }
                }
            };
            if lo == 0xC && odd {
                self.a = shift(&mut self.psw, self.a);
            } else {
                let ea = if lo == 0xB {
                    let d = self.fetch(bus).wrapping_add(if odd { self.x } else { 0 });
                    self.dp(d)
                } else {
                    self.fetch16(bus)
                };
                let m = self.rd(bus, ea);
                let r = shift(&mut self.psw, m);
                self.wr(bus, ea, r);
            }
            return cyc;
        }
        match op {
            0x00 => {}
            // Relative branches
            0x10 => self.rel(bus, self.psw & N == 0, &mut cyc),
            0x30 => self.rel(bus, self.psw & N != 0, &mut cyc),
            0x50 => self.rel(bus, self.psw & V == 0, &mut cyc),
            0x70 => self.rel(bus, self.psw & V != 0, &mut cyc),
            0x90 => self.rel(bus, self.psw & C == 0, &mut cyc),
            0xB0 => self.rel(bus, self.psw & C != 0, &mut cyc),
            0xD0 => self.rel(bus, self.psw & Z == 0, &mut cyc),
            0xF0 => self.rel(bus, self.psw & Z != 0, &mut cyc),
            0x2F => {
                // BRA: 4 cycles always (the table already includes the taken penalty)
                self.rel(bus, true, &mut cyc);
                cyc -= 2;
            }
            // TCALL n
            _ if lo == 1 => {
                let vec = 0xFFDEu16.wrapping_sub(((op >> 4) as u16) * 2);
                self.push16(bus, self.pc);
                self.pc = rd16(bus, vec);
            }
            // SET1/CLR1
            _ if lo == 2 => {
                let d = self.fetch(bus);
                let ea = self.dp(d);
                let m = self.rd(bus, ea);
                let bit = 1u8 << (op >> 5);
                self.wr(bus, ea, if op & 0x10 == 0 { m | bit } else { m & !bit });
            }
            // BBS/BBC
            _ if lo == 3 => {
                let d = self.fetch(bus);
                let m = self.rd(bus, self.dp(d));
                let set = m & (1 << (op >> 5)) != 0;
                self.rel(bus, set == (op & 0x10 == 0), &mut cyc);
            }
            // Flag ops
            0x20 => self.psw &= !P,
            0x40 => self.psw |= P,
            0x60 => self.psw &= !C,
            0x80 => self.psw |= C,
            0xA0 => self.psw |= I,
            0xC0 => self.psw &= !I,
            0xE0 => self.psw &= !(V | H),
            0xED => self.psw ^= C,
            // MOV A,<mem> / MOV <mem>,A
            0xE4..=0xE7 | 0xF4..=0xF7 => {
                let ea = self.ea(bus, op);
                self.a = self.rd(bus, ea);
                set_nz(&mut self.psw, self.a);
            }
            0xC4..=0xC7 | 0xD4..=0xD7 => {
                let ea = self.ea(bus, op);
                self.wr(bus, ea, self.a);
            }
            0xE8 => {
                self.a = self.fetch(bus);
                set_nz(&mut self.psw, self.a);
            }
            0xCD => {
                self.x = self.fetch(bus);
                set_nz(&mut self.psw, self.x);
            }
            0x8D => {
                self.y = self.fetch(bus);
                set_nz(&mut self.psw, self.y);
            }
            0xF8 => {
                let d = self.fetch(bus);
                self.x = self.rd(bus, self.dp(d));
                set_nz(&mut self.psw, self.x);
            }
            0xE9 => {
                let a = self.fetch16(bus);
                self.x = self.rd(bus, a);
                set_nz(&mut self.psw, self.x);
            }
            0xF9 => {
                let d = self.fetch(bus).wrapping_add(self.y);
                self.x = self.rd(bus, self.dp(d));
                set_nz(&mut self.psw, self.x);
            }
            0xEB => {
                let d = self.fetch(bus);
                self.y = self.rd(bus, self.dp(d));
                set_nz(&mut self.psw, self.y);
            }
            0xFB => {
                let d = self.fetch(bus).wrapping_add(self.x);
                self.y = self.rd(bus, self.dp(d));
                set_nz(&mut self.psw, self.y);
            }
            0xEC => {
                let a = self.fetch16(bus);
                self.y = self.rd(bus, a);
                set_nz(&mut self.psw, self.y);
            }
            0xCB => {
                let d = self.fetch(bus);
                self.wr(bus, self.dp(d), self.y);
            }
            0xDB => {
                let d = self.fetch(bus).wrapping_add(self.x);
                self.wr(bus, self.dp(d), self.y);
            }
            0xCC => {
                let a = self.fetch16(bus);
                self.wr(bus, a, self.y);
            }
            0xD8 => {
                let d = self.fetch(bus);
                self.wr(bus, self.dp(d), self.x);
            }
            0xD9 => {
                let d = self.fetch(bus).wrapping_add(self.y);
                self.wr(bus, self.dp(d), self.x);
            }
            0xC9 => {
                let a = self.fetch16(bus);
                self.wr(bus, a, self.x);
            }
            0x8F => {
                let imm = self.fetch(bus);
                let d = self.fetch(bus);
                self.wr(bus, self.dp(d), imm);
            }
            0xFA => {
                let s = self.fetch(bus);
                let d = self.fetch(bus);
                let v = self.rd(bus, self.dp(s));
                self.wr(bus, self.dp(d), v);
            }
            0x5D => {
                self.x = self.a;
                set_nz(&mut self.psw, self.x);
            }
            0x7D => {
                self.a = self.x;
                set_nz(&mut self.psw, self.a);
            }
            0xDD => {
                self.a = self.y;
                set_nz(&mut self.psw, self.a);
            }
            0xFD => {
                self.y = self.a;
                set_nz(&mut self.psw, self.y);
            }
            0x9D => {
                self.x = self.sp;
                set_nz(&mut self.psw, self.x);
            }
            0xBD => self.sp = self.x,
            0xAF => {
                self.wr(bus, self.dp(self.x), self.a);
                self.x = self.x.wrapping_add(1);
            }
            0xBF => {
                self.a = self.rd(bus, self.dp(self.x));
                self.x = self.x.wrapping_add(1);
                set_nz(&mut self.psw, self.a);
            }
            // 16-bit moves and arithmetic
            0xBA => {
                let d = self.fetch(bus);
                let w = self.dp16(bus, d);
                self.a = w as u8;
                self.y = (w >> 8) as u8;
                set_nz16(&mut self.psw, w);
            }
            0xDA => {
                let d = self.fetch(bus);
                self.wr(bus, self.dp(d), self.a);
                self.wr(bus, self.dp(d.wrapping_add(1)), self.y);
            }
            0x3A | 0x1A => {
                let d = self.fetch(bus);
                let w = self.dp16(bus, d);
                let r = if op == 0x3A {
                    w.wrapping_add(1)
                } else {
                    w.wrapping_sub(1)
                };
                self.wr(bus, self.dp(d), r as u8);
                self.wr(bus, self.dp(d.wrapping_add(1)), (r >> 8) as u8);
                set_nz16(&mut self.psw, r);
            }
            0x7A | 0x9A | 0x5A => {
                let d = self.fetch(bus);
                let w = self.dp16(bus, d);
                let ya = (self.y as u16) << 8 | self.a as u16;
                match op {
                    0x7A => {
                        let r = addw(&mut self.psw, ya, w);
                        self.a = r as u8;
                        self.y = (r >> 8) as u8;
                    }
                    0x9A => {
                        let r = subw(&mut self.psw, ya, w);
                        self.a = r as u8;
                        self.y = (r >> 8) as u8;
                    }
                    _ => cmpw(&mut self.psw, ya, w),
                }
            }
            0xCF => {
                let r = self.y as u16 * self.a as u16;
                self.a = r as u8;
                self.y = (r >> 8) as u8;
                set_nz(&mut self.psw, self.y);
            }
            0x9E => {
                let ya = (self.y as u16) << 8 | self.a as u16;
                let (q, r) = div(&mut self.psw, ya, self.x);
                self.a = q;
                self.y = r;
            }
            0xDF => self.a = daa(&mut self.psw, self.a),
            0xBE => self.a = das(&mut self.psw, self.a),
            0x9F => {
                self.a = self.a.rotate_left(4);
                set_nz(&mut self.psw, self.a);
            }
            // INC/DEC X, Y (shift group handles the rest)
            0x1D => {
                self.x = self.x.wrapping_sub(1);
                set_nz(&mut self.psw, self.x);
            }
            0x3D => {
                self.x = self.x.wrapping_add(1);
                set_nz(&mut self.psw, self.x);
            }
            0xDC => {
                self.y = self.y.wrapping_sub(1);
                set_nz(&mut self.psw, self.y);
            }
            0xFC => {
                self.y = self.y.wrapping_add(1);
                set_nz(&mut self.psw, self.y);
            }
            // CMP X / Y
            0xC8 => {
                let m = self.fetch(bus);
                cmp(&mut self.psw, self.x, m);
            }
            0x3E => {
                let d = self.fetch(bus);
                let m = self.rd(bus, self.dp(d));
                cmp(&mut self.psw, self.x, m);
            }
            0x1E => {
                let a = self.fetch16(bus);
                let m = self.rd(bus, a);
                cmp(&mut self.psw, self.x, m);
            }
            0xAD => {
                let m = self.fetch(bus);
                cmp(&mut self.psw, self.y, m);
            }
            0x7E => {
                let d = self.fetch(bus);
                let m = self.rd(bus, self.dp(d));
                cmp(&mut self.psw, self.y, m);
            }
            0x5E => {
                let a = self.fetch16(bus);
                let m = self.rd(bus, a);
                cmp(&mut self.psw, self.y, m);
            }
            // Stack
            0x2D => self.push(bus, self.a),
            0x4D => self.push(bus, self.x),
            0x6D => self.push(bus, self.y),
            0x0D => self.push(bus, self.psw),
            0xAE => {
                self.a = self.pop(bus);
            }
            0xCE => {
                self.x = self.pop(bus);
            }
            0xEE => {
                self.y = self.pop(bus);
            }
            0x8E => {
                self.psw = self.pop(bus);
            }
            // Jumps and calls
            0x5F => self.pc = self.fetch16(bus),
            0x1F => {
                let a = self.fetch16(bus).wrapping_add(self.x as u16);
                self.pc = rd16(bus, a);
            }
            0x3F => {
                let a = self.fetch16(bus);
                self.push16(bus, self.pc);
                self.pc = a;
            }
            0x4F => {
                let u = self.fetch(bus);
                self.push16(bus, self.pc);
                self.pc = 0xFF00 | u as u16;
            }
            0x6F => self.pc = self.pop16(bus),
            0x7F => {
                self.psw = self.pop(bus);
                self.pc = self.pop16(bus);
            }
            0x0F => {
                self.push16(bus, self.pc);
                self.push(bus, self.psw);
                self.psw = (self.psw | B) & !I;
                self.pc = rd16(bus, 0xFFDE);
            }
            // Compare-and-branch, decrement-and-branch
            0x2E => {
                let d = self.fetch(bus);
                let m = self.rd(bus, self.dp(d));
                self.rel(bus, self.a != m, &mut cyc);
            }
            0xDE => {
                let d = self.fetch(bus).wrapping_add(self.x);
                let m = self.rd(bus, self.dp(d));
                self.rel(bus, self.a != m, &mut cyc);
            }
            0x6E => {
                let d = self.fetch(bus);
                let ea = self.dp(d);
                let m = self.rd(bus, ea).wrapping_sub(1);
                self.wr(bus, ea, m);
                self.rel(bus, m != 0, &mut cyc);
            }
            0xFE => {
                self.y = self.y.wrapping_sub(1);
                self.rel(bus, self.y != 0, &mut cyc);
            }
            // TSET1 / TCLR1
            0x0E | 0x4E => {
                let a = self.fetch16(bus);
                let m = self.rd(bus, a);
                set_nz(&mut self.psw, self.a.wrapping_sub(m));
                self.wr(bus, a, if op == 0x0E { m | self.a } else { m & !self.a });
            }
            // Single-bit carry operations
            0x0A | 0x2A | 0x4A | 0x6A | 0x8A | 0xAA => {
                let (a, bit) = self.bit_operand(bus);
                let m = (self.rd(bus, a) >> bit) & 1;
                let c = self.psw & C;
                let r = match op {
                    0x0A => c | m,
                    0x2A => c | (m ^ 1),
                    0x4A => c & m,
                    0x6A => c & (m ^ 1),
                    0x8A => c ^ m,
                    _ => m,
                };
                set_flag(&mut self.psw, C, r != 0);
            }
            0xCA => {
                let (a, bit) = self.bit_operand(bus);
                let m = self.rd(bus, a);
                let c = self.psw & C;
                self.wr(bus, a, (m & !(1 << bit)) | (c << bit));
            }
            0xEA => {
                let (a, bit) = self.bit_operand(bus);
                let m = self.rd(bus, a);
                self.wr(bus, a, m ^ (1 << bit));
            }
            // SLEEP / STOP: halt the core (PC left after the opcode).
            0xEF | 0xFF => self.halted = true,
            _ => unreachable!("opcode {op:02X}"),
        }
        cyc
    }
}

fn rd16<Bs: Bus>(bus: &mut Bs, a: u16) -> u16 {
    let lo = bus.read(a) as u16;
    lo | (bus.read(a.wrapping_add(1)) as u16) << 8
}
