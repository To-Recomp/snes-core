//! Pure 65C816 ALU and flag helpers.
//!
//! Every function takes the processor status byte `p` (plus operands) and returns the new result and/or new `p`;
//! none of them touch machine state, so a static recompiler can call them (or inline them) directly.
//! `wide` selects the 16-bit form (M=0 for accumulator ops, X=0 for index ops).

pub const C: u8 = 0x01;
pub const Z: u8 = 0x02;
pub const I: u8 = 0x04;
pub const D: u8 = 0x08;
pub const X: u8 = 0x10;
pub const M: u8 = 0x20;
pub const V: u8 = 0x40;
pub const N: u8 = 0x80;

#[inline]
pub fn mask(wide: bool) -> u32 {
    if wide {
        0xffff
    } else {
        0xff
    }
}

#[inline]
pub fn sign_bit(wide: bool) -> u32 {
    if wide {
        0x8000
    } else {
        0x80
    }
}

/// Update N and Z from `v` (already truncated to the operand width).
#[inline]
pub fn set_nz(p: u8, v: u16, wide: bool) -> u8 {
    let mut p = p & !(N | Z);
    if v as u32 & mask(wide) == 0 {
        p |= Z;
    }
    if v as u32 & sign_bit(wide) != 0 {
        p |= N;
    }
    p
}

#[inline]
fn with(p: u8, flag: u8, on: bool) -> u8 {
    if on {
        p | flag
    } else {
        p & !flag
    }
}

pub fn ora(p: u8, a: u16, v: u16, wide: bool) -> (u16, u8) {
    let r = a | v;
    (r, set_nz(p, r, wide))
}

pub fn and(p: u8, a: u16, v: u16, wide: bool) -> (u16, u8) {
    let r = a & v;
    (r, set_nz(p, r, wide))
}

pub fn eor(p: u8, a: u16, v: u16, wide: bool) -> (u16, u8) {
    let r = a ^ v;
    (r, set_nz(p, r, wide))
}

/// ADC: binary, or BCD when the D flag is set. Sets N V Z C.
pub fn adc(p: u8, a: u16, v: u16, wide: bool) -> (u16, u8) {
    let (a, v) = (a as u32, v as u32);
    let c = (p & C) as u32;
    let m = mask(wide);
    let sb = sign_bit(wide);
    let (res, carry, ov) = if p & D == 0 {
        let sum = a + v + c;
        (sum & m, sum > m, (!(a ^ v) & (a ^ sum) & sb) != 0)
    } else {
        let nibbles = if wide { 4 } else { 2 };
        let mut res = 0u32;
        let mut carry = c;
        let mut pre = 0u32;
        for i in 0..nibbles {
            let sh = 4 * i;
            let mut r = ((a >> sh) & 0xf) + ((v >> sh) & 0xf) + carry;
            if i == nibbles - 1 {
                // V is derived from the sum before the final nibble's decimal adjust.
                pre = res | (r << sh);
            }
            if r > 9 {
                r += 6;
            }
            carry = (r > 0xf) as u32;
            res |= (r & 0xf) << sh;
        }
        (res, carry != 0, (!(a ^ v) & (a ^ pre) & sb) != 0)
    };
    let mut np = set_nz(p, res as u16, wide);
    np = with(np, C, carry);
    np = with(np, V, ov);
    (res as u16, np)
}

/// SBC: binary, or BCD when the D flag is set. Sets N V Z C.
pub fn sbc(p: u8, a: u16, v: u16, wide: bool) -> (u16, u8) {
    let m = mask(wide);
    let sb = sign_bit(wide);
    let (a32, v32) = (a as u32, v as u32);
    let c = (p & C) as u32;
    // Overflow is always taken from the binary subtraction.
    let bin = a32 + (!v32 & m) + c;
    let ov = ((a32 ^ v32) & (a32 ^ bin) & sb) != 0;
    let (res, carry) = if p & D == 0 {
        (bin & m, bin > m)
    } else {
        let nibbles = if wide { 4 } else { 2 };
        let mut res = 0u32;
        let mut borrow = 1 - c as i32;
        for i in 0..nibbles {
            let sh = 4 * i;
            let mut r = ((a32 >> sh) & 0xf) as i32 - ((v32 >> sh) & 0xf) as i32 - borrow;
            if r < 0 {
                r -= 6;
                borrow = 1;
            } else {
                borrow = 0;
            }
            res |= ((r & 0xf) as u32) << sh;
        }
        (res, borrow == 0)
    };
    let mut np = set_nz(p, res as u16, wide);
    np = with(np, C, carry);
    np = with(np, V, ov);
    (res as u16, np)
}

/// CMP/CPX/CPY: sets N Z C from `r - v`.
pub fn cmp(p: u8, r: u16, v: u16, wide: bool) -> u8 {
    let m = mask(wide);
    let diff = (r as u32 & m).wrapping_sub(v as u32 & m);
    let np = set_nz(p, (diff & m) as u16, wide);
    with(np, C, (r as u32 & m) >= (v as u32 & m))
}

/// BIT with a memory operand: Z from `a & v`, N and V from the top two bits of `v`.
pub fn bit(p: u8, a: u16, v: u16, wide: bool) -> u8 {
    let m = mask(wide);
    let mut np = with(p, Z, (a as u32 & v as u32 & m) == 0);
    np = with(np, N, v as u32 & sign_bit(wide) != 0);
    with(np, V, v as u32 & (sign_bit(wide) >> 1) != 0)
}

/// BIT #imm: only Z is affected.
pub fn bit_imm(p: u8, a: u16, v: u16, wide: bool) -> u8 {
    with(p, Z, (a as u32 & v as u32 & mask(wide)) == 0)
}

/// TSB: returns (new memory value, new p).
pub fn tsb(p: u8, a: u16, v: u16, wide: bool) -> (u16, u8) {
    let np = with(p, Z, (a as u32 & v as u32 & mask(wide)) == 0);
    (v | a, np)
}

/// TRB: returns (new memory value, new p).
pub fn trb(p: u8, a: u16, v: u16, wide: bool) -> (u16, u8) {
    let np = with(p, Z, (a as u32 & v as u32 & mask(wide)) == 0);
    (v & !a, np)
}

pub fn asl(p: u8, v: u16, wide: bool) -> (u16, u8) {
    let r = ((v as u32) << 1 & mask(wide)) as u16;
    let np = with(set_nz(p, r, wide), C, v as u32 & sign_bit(wide) != 0);
    (r, np)
}

pub fn lsr(p: u8, v: u16, wide: bool) -> (u16, u8) {
    let r = v >> 1;
    // N is always clear after LSR.
    let np = with(set_nz(p, r, wide), C, v & 1 != 0);
    (r, np)
}

pub fn rol(p: u8, v: u16, wide: bool) -> (u16, u8) {
    let r = (((v as u32) << 1 | (p & C) as u32) & mask(wide)) as u16;
    let np = with(set_nz(p, r, wide), C, v as u32 & sign_bit(wide) != 0);
    (r, np)
}

pub fn ror(p: u8, v: u16, wide: bool) -> (u16, u8) {
    let r = (v >> 1) | if p & C != 0 { sign_bit(wide) as u16 } else { 0 };
    let np = with(set_nz(p, r, wide), C, v & 1 != 0);
    (r, np)
}

pub fn inc(p: u8, v: u16, wide: bool) -> (u16, u8) {
    let r = ((v as u32 + 1) & mask(wide)) as u16;
    (r, set_nz(p, r, wide))
}

pub fn dec(p: u8, v: u16, wide: bool) -> (u16, u8) {
    let r = ((v as u32).wrapping_sub(1) & mask(wide)) as u16;
    (r, set_nz(p, r, wide))
}
