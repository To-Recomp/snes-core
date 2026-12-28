//! A synthetic LoROM program that exercises what the lifter must get right: width changes, loops and branches,
//! 16-bit arithmetic, subroutines (JSR/JSL), an indirect jump, PHP/PLP, hardware multiplier, DMA to a PPU register
//! and NMI + IRQ interrupts that land between any two instructions. Shared by `build.rs` (which lifts it) and the
//! tests (which run it).
#![allow(dead_code)]

use std::collections::HashMap;

#[derive(Default)]
pub struct Asm {
    pub buf: Vec<u8>,
    labels: HashMap<&'static str, u16>,
    fix: Vec<(usize, &'static str, u8)>, // (position, label, kind 0=abs16 1=rel8 2=long)
}

pub const ORG: u16 = 0x8000;

impl Asm {
    pub fn here(&self) -> u16 {
        ORG + self.buf.len() as u16
    }
    pub fn label(&mut self, n: &'static str) {
        let h = self.here();
        self.labels.insert(n, h);
    }
    pub fn b(&mut self, bytes: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(bytes);
        self
    }
    pub fn abs(&mut self, op: u8, n: &'static str) -> &mut Self {
        self.buf.push(op);
        self.fix.push((self.buf.len(), n, 0));
        self.b(&[0, 0])
    }
    pub fn rel(&mut self, op: u8, n: &'static str) -> &mut Self {
        self.buf.push(op);
        self.fix.push((self.buf.len(), n, 1));
        self.b(&[0])
    }
    pub fn long(&mut self, op: u8, n: &'static str) -> &mut Self {
        self.buf.push(op);
        self.fix.push((self.buf.len(), n, 2));
        self.b(&[0, 0, 0])
    }
    pub fn addr(&self, n: &str) -> u16 {
        self.labels[n]
    }
    pub fn finish(mut self) -> (Vec<u8>, HashMap<&'static str, u16>) {
        for (pos, n, kind) in std::mem::take(&mut self.fix) {
            let t = self.labels[n];
            match kind {
                0 => self.buf[pos..pos + 2].copy_from_slice(&t.to_le_bytes()),
                1 => {
                    let from = ORG + pos as u16 + 1;
                    let d = t as i32 - from as i32;
                    assert!((-128..128).contains(&d), "branch to {n} out of range");
                    self.buf[pos] = d as i8 as u8;
                }
                _ => {
                    self.buf[pos..pos + 2].copy_from_slice(&t.to_le_bytes());
                    self.buf[pos + 2] = 0x80; // bank $80 mirror of bank 0: runs from `$80:xxxx`
                }
            }
        }
        (self.buf, self.labels)
    }
}

/// Returns the ROM image and the seeds (address, e, m, x) a coverage harvest would have found: the targets of
/// the indirect jump (not statically known).
/// A harvested seed: (address, e, m, x).
type Seed = (u32, bool, bool, bool);

pub fn program() -> (Vec<u8>, Vec<Seed>) {
    let mut a = Asm::default();
    // ---- reset (emulation mode) ----
    a.b(&[0x78]); // SEI
    a.b(&[0x18, 0xFB]); // CLC XCE -> native
    a.b(&[0xC2, 0x38]); // REP #$38 (16-bit A/X/Y, binary)
    a.b(&[0xA2, 0xFF, 0x1F, 0x9A]); // LDX #$1FFF TXS
    a.b(&[0xA9, 0x00, 0x00, 0x5B]); // LDA #0 ; TCD
    a.b(&[0xE2, 0x20]); // SEP #$20
    a.b(&[0xA9, 0x8F, 0x8D, 0x00, 0x21]); // force blank
                                          // DMA of the ROM table to VRAM ($2118)
    a.b(&[0xA9, 0x80, 0x8D, 0x15, 0x21]); // VMAIN
    a.b(&[0x9C, 0x16, 0x21, 0x9C, 0x17, 0x21]);
    a.b(&[0xA9, 0x01, 0x8D, 0x00, 0x43, 0xA9, 0x18, 0x8D, 0x01, 0x43]);
    a.b(&[0xC2, 0x20, 0xA9]);
    a.fix.push((a.buf.len(), "table", 0));
    a.b(&[0, 0, 0x8D, 0x02, 0x43]); // LDA #table ; STA $4302 (16-bit)
    a.b(&[0xA9, 0x20, 0x00, 0x8D, 0x05, 0x43]); // size 32 bytes
    a.b(&[0xE2, 0x20, 0xA9, 0x00, 0x8D, 0x04, 0x43]); // bank 0
    a.b(&[0xA9, 0x01, 0x8D, 0x0B, 0x42]); // start DMA channel 0
                                          // enable NMI + IRQ at H=$40, V=$60 (V-IRQ + H-IRQ)
    a.b(&[0xA9, 0x40, 0x8D, 0x07, 0x42, 0xA9, 0x00, 0x8D, 0x08, 0x42]);
    a.b(&[0xA9, 0x60, 0x8D, 0x09, 0x42, 0x9C, 0x0A, 0x42]);
    a.b(&[0xA9, 0xB1, 0x8D, 0x00, 0x42]); // NMITIMEN: NMI, H/V IRQ, joypad
    a.b(&[0xC2, 0x30]); // REP #$30
    a.b(&[
        0xA9, 0x00, 0x00, 0x85, 0x10, 0x85, 0x12, 0x85, 0x14, 0x85, 0x16,
    ]);
    a.b(&[0x58]); // CLI
                  // vector for the indirect jump lives in RAM at $20 (set to `later`)
    a.b(&[0xA9]);
    a.fix.push((a.buf.len(), "later", 0));
    a.b(&[0, 0, 0x85, 0x20]);
    // ---- main loop ----
    a.label("loop");
    a.b(&[0xA5, 0x10, 0x18, 0x69, 0x23, 0x01, 0x85, 0x10]); // counter += $0123
    a.b(&[0x0A, 0x2A, 0x49, 0x55, 0xAA, 0x85, 0x18]); // ASL ROL EOR #$AA55 -> $18
    a.b(&[0xAD, 0x10, 0x00, 0x29, 0x0F, 0x00, 0xAA]); // LDA $0010; AND #$000F; TAX
    a.abs(0x20, "sub"); // JSR sub
    a.long(0x22, "lsub"); // JSL lsub
    a.b(&[0xA0, 0x08, 0x00]); // LDY #8
    a.label("inner");
    a.b(&[0xE6, 0x12, 0x88]); // INC $12 ; DEY
    a.rel(0xD0, "inner"); // BNE inner
                          // PHP / mode switch / PLP
    a.b(&[0x08, 0xE2, 0x30, 0xA9, 0x7F, 0x69, 0x01, 0x85, 0x1A, 0x28]);
    // hardware multiplier with 8-bit writes
    a.b(&[
        0xE2, 0x20, 0xA5, 0x10, 0x8D, 0x02, 0x42, 0xA9, 0x07, 0x8D, 0x03, 0x42,
    ]);
    a.b(&[0xEA, 0xEA, 0xEA, 0xEA, 0xEA, 0xEA, 0xEA, 0xEA]);
    a.b(&[0xAD, 0x16, 0x42, 0x85, 0x1C, 0xAD, 0x17, 0x42, 0x85, 0x1D]);
    a.b(&[0xC2, 0x30]);
    // branch on a counter bit
    a.b(&[0xA5, 0x12, 0x89, 0x10, 0x00]); // LDA $12 ; BIT #$0010
    a.rel(0xF0, "skip");
    a.b(&[0xE6, 0x16]); // INC $16
    a.label("skip");
    // wait for any vblank/irq change: poll $4212 occasionally? keep deterministic: indirect jump
    a.b(&[0x6C, 0x20, 0x00]); // JMP ($0020) -> later
    a.label("later");
    a.b(&[0xA5, 0x14, 0x85, 0x1E]); // copy NMI counter
    a.rel(0x80, "loop"); // BRA loop (target out of rel range? kept near)
                         // ---- subroutines ----
    a.label("sub");
    a.b(&[0xDA, 0x8A, 0x0A, 0xAA, 0xBF]); // PHX TXA ASL TAX LDA long,X ...
    a.fix.push((a.buf.len(), "table", 0));
    a.b(&[0, 0, 0x80, 0x85, 0x22, 0xFA, 0x60]); // (..., $80:table,X) STA $22 PLX RTS
    a.label("lsub");
    a.b(&[0xE2, 0x20, 0xA9, 0xFF, 0x8D, 0x20, 0x01]); // SEP #$20 ; LDA #$FF ; STA $0120
    a.b(&[0xC2, 0x20, 0xE6, 0x24, 0x6B]); // REP #$20 ; INC $24 ; RTL
                                          // ---- NMI ----
    a.label("nmi");
    a.b(&[
        0xC2, 0x30, 0x48, 0xDA, 0xE6, 0x14, 0xA5, 0x14, 0x29, 0x03, 0x00, 0xAA, 0xE8, 0xCA, 0xFA,
        0x68, 0x40,
    ]);
    // ---- IRQ ----
    a.label("irq");
    a.b(&[0xE2, 0x20, 0x48, 0xAD, 0x11, 0x42, 0xE6, 0x26, 0x68, 0x40]); // SEP; PHA; LDA $4211; INC $26; PLA; RTI
                                                                        // ---- data table (16 words) ----
    a.label("table");
    for i in 0..16u16 {
        a.b(&(i.wrapping_mul(0x0111).wrapping_add(0x0202)).to_le_bytes());
    }
    let (code, labels) = a.finish();
    let mut rom = vec![0u8; 0x8000];
    rom[..code.len()].copy_from_slice(&code);
    let h = 0x7FC0;
    rom[h..h + 4].copy_from_slice(b"SYNT");
    rom[h + 4..h + 21].fill(b' ');
    rom[h + 0x15] = 0x20;
    rom[h + 0x17] = 0x08;
    rom[h + 0x1C..h + 0x20].copy_from_slice(&[0x34, 0x12, 0xCB, 0xED]);
    let put =
        |rom: &mut Vec<u8>, off: usize, v: u16| rom[off..off + 2].copy_from_slice(&v.to_le_bytes());
    put(&mut rom, 0x7FFC, ORG); // reset
    put(&mut rom, 0x7FEA, labels["nmi"]); // native NMI
    put(&mut rom, 0x7FEE, labels["irq"]); // native IRQ
    put(&mut rom, 0x7FFA, labels["nmi"]);
    put(&mut rom, 0x7FFE, labels["irq"]);
    // JMP ($0020) lands on `later` with 16-bit A/X/Y native
    let seeds = vec![(labels["later"] as u32, false, true, true)];
    (rom, seeds)
}
