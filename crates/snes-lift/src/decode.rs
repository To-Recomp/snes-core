//! 65C816 opcode facts the lifter needs: instruction length (width dependent), control-flow class and the
//! opcodes that touch the M/X/E/C state it tracks.

/// How an instruction leaves control.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flow {
    /// Falls through to the next instruction.
    Next,
    /// Conditional 8-bit relative branch.
    Cond,
    /// BRA (8-bit relative) / BRL (16-bit relative).
    Bra,
    Brl,
    /// JMP abs (same bank) / JML long.
    Jmp,
    Jml,
    /// JMP (abs), JMP (abs,X), JML [abs]: target unknown statically.
    JmpInd,
    Jsr,
    Jsl,
    /// JSR (abs,X): callee unknown, returns after the instruction.
    JsrInd,
    /// RTS, RTL, RTI.
    Ret,
    /// WAI, STP, MVN, MVP, BRK, COP, WDM: the lifter ends blocks before them and the interpreter executes them.
    Barrier,
}

pub const CTX_E: u8 = snes::CTX_E;
pub const CTX_M: u8 = snes::CTX_M;
pub const CTX_X: u8 = snes::CTX_X;

pub fn flow(op: u8) -> Flow {
    match op {
        0x10 | 0x30 | 0x50 | 0x70 | 0x90 | 0xB0 | 0xD0 | 0xF0 => Flow::Cond,
        0x80 => Flow::Bra,
        0x82 => Flow::Brl,
        0x4C => Flow::Jmp,
        0x5C => Flow::Jml,
        0x6C | 0x7C | 0xDC => Flow::JmpInd,
        0x20 => Flow::Jsr,
        0x22 => Flow::Jsl,
        0xFC => Flow::JsrInd,
        0x60 | 0x6B | 0x40 => Flow::Ret,
        0x00 | 0x02 | 0x42 | 0xCB | 0xDB | 0x44 | 0x54 => Flow::Barrier,
        _ => Flow::Next,
    }
}

/// Instruction length in bytes for the given widths (true = 16-bit).
pub fn len(op: u8, m_wide: bool, x_wide: bool) -> u8 {
    match op {
        0x09 | 0x29 | 0x49 | 0x69 | 0x89 | 0xA9 | 0xC9 | 0xE9 => 2 + m_wide as u8,
        0xA0 | 0xA2 | 0xC0 | 0xE0 => 2 + x_wide as u8,
        0x08 | 0x0A | 0x0B | 0x18 | 0x1A | 0x1B | 0x28 | 0x2A | 0x2B | 0x38 | 0x3A | 0x3B
        | 0x40 | 0x48 | 0x4A | 0x4B | 0x58 | 0x5A | 0x5B | 0x60 | 0x68 | 0x6A | 0x6B | 0x78
        | 0x7A | 0x7B | 0x88 | 0x8A | 0x8B | 0x98 | 0x9A | 0x9B | 0xA8 | 0xAA | 0xAB | 0xB8
        | 0xBA | 0xBB | 0xC8 | 0xCA | 0xCB | 0xD8 | 0xDA | 0xDB | 0xE8 | 0xEA | 0xEB | 0xF8
        | 0xFA | 0xFB => 1,
        0x22 | 0x5C => 4,
        o if o & 0x0F == 0x0F => 4,
        0x20 | 0x44 | 0x54 | 0x62 | 0x82 | 0xF4 | 0x4C => 3,
        0x19 | 0x39 | 0x59 | 0x79 | 0x99 | 0xB9 | 0xD9 | 0xF9 => 3,
        o if matches!(o & 0x0F, 0x0C | 0x0D | 0x0E) => 3,
        _ => 2,
    }
}

/// Instructions that push or pull (they invalidate the PHP/PLP pairing the lifter tracks inside a block).
pub fn touches_stack(op: u8) -> bool {
    matches!(
        op,
        0x48 | 0xDA
            | 0x5A
            | 0x8B
            | 0x0B
            | 0x4B
            | 0xF4
            | 0xD4
            | 0x62
            | 0x68
            | 0xFA
            | 0x7A
            | 0xAB
            | 0x2B
            | 0x1B
            | 0x9A
            | 0x20
            | 0x22
            | 0xFC
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths() {
        assert_eq!(len(0xA9, false, false), 2);
        assert_eq!(len(0xA9, true, false), 3);
        assert_eq!(len(0xA2, false, true), 3);
        assert_eq!(len(0xA2, true, false), 2);
        assert_eq!(len(0xAD, false, false), 3);
        assert_eq!(len(0xAF, false, false), 4);
        assert_eq!(len(0x22, false, false), 4);
        assert_eq!(len(0x5C, false, false), 4);
        assert_eq!(len(0x4C, false, false), 3);
        assert_eq!(len(0xEA, false, false), 1);
        assert_eq!(len(0xC2, false, false), 2);
        assert_eq!(len(0x82, false, false), 3);
        assert_eq!(len(0xF4, false, false), 3);
        assert_eq!(len(0x54, false, false), 3);
        assert_eq!(len(0x42, false, false), 2);
        assert_eq!(len(0x7C, false, false), 3);
        assert_eq!(len(0xDC, false, false), 3);
        assert_eq!(len(0x9C, false, false), 3);
        assert_eq!(len(0x9E, false, false), 3);
        assert_eq!(len(0xBF, false, false), 4);
        assert_eq!(len(0x44, false, false), 3);
        assert_eq!(len(0x3C, false, false), 3);
        assert_eq!(len(0x89, true, false), 3);
        assert_eq!(len(0xE0, false, true), 3);
    }
}
