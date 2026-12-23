//! Hand-written checks for behaviour the SingleStepTests data does not cover:
//! interrupt entry and priority, WAI, STP, reset, IRQ poll latency, decimal-mode spot checks.

use snes_cpu::alu;
use snes_cpu::{Bus, Cpu};

struct TBus {
    mem: Vec<u8>,
    cycles: u32,
    nmi: bool,
    irq: bool,
}

impl TBus {
    fn new() -> Self {
        TBus {
            mem: vec![0; 1 << 24],
            cycles: 0,
            nmi: false,
            irq: false,
        }
    }
    fn vec(&mut self, addr: usize, target: u16) {
        self.mem[addr] = target as u8;
        self.mem[addr + 1] = (target >> 8) as u8;
    }
}

impl Bus for TBus {
    fn read(&mut self, a: u32) -> u8 {
        self.cycles += 1;
        self.mem[a as usize]
    }
    fn write(&mut self, a: u32, v: u8) {
        self.cycles += 1;
        self.mem[a as usize] = v;
    }
    fn idle(&mut self) {
        self.cycles += 1;
    }
    fn poll_nmi(&mut self) -> bool {
        std::mem::take(&mut self.nmi)
    }
    fn irq_line(&mut self) -> bool {
        self.irq
    }
}

fn native(pc: u16) -> Cpu {
    let mut c = Cpu::new();
    c.pc = pc;
    c.s = 0x1fff;
    c.e = false;
    c.p = 0x30;
    c.pbr = 0x12;
    c
}

fn run(c: &mut Cpu, b: &mut TBus) -> u32 {
    let before = b.cycles;
    c.step(b);
    b.cycles - before
}

#[test]
fn nmi_native_entry() {
    let mut b = TBus::new();
    b.vec(0xffea, 0x8123);
    b.vec(0xffee, 0x9000);
    let mut c = native(0x4567);
    c.p = 0x08 | 0x30; // decimal set, IRQs enabled
    b.nmi = true;
    b.irq = true; // NMI wins over a simultaneous IRQ
    assert_eq!(run(&mut c, &mut b), 8);
    assert_eq!((c.pc, c.pbr, c.s), (0x8123, 0, 0x1ffb));
    assert_eq!(c.p & 0x0c, 0x04, "I set, D cleared");
    assert_eq!(&b.mem[0x1ffc..0x2000], &[0x38, 0x67, 0x45, 0x12]); // P, PCL, PCH, PBR
                                                                   // The IRQ stays pending but is masked now.
    b.nmi = false;
    b.mem[0x8123] = 0xea; // NOP at the NMI handler (bank 0)
    assert_eq!(
        run(&mut c, &mut b),
        2,
        "IRQ is masked while I=1: the handler's NOP runs"
    );
}

#[test]
fn irq_respects_i_flag_and_uses_vector() {
    let mut b = TBus::new();
    b.vec(0xffee, 0x9000);
    b.mem[0x12_4567] = 0xea;
    let mut c = native(0x4567);
    b.irq = true;
    c.p = 0x34; // I set
    c.irq_inhibit = true;
    assert_eq!(run(&mut c, &mut b), 2);
    assert_eq!(c.pc, 0x4568);
    c.p = 0x30;
    c.irq_inhibit = false;
    assert_eq!(run(&mut c, &mut b), 8);
    assert_eq!(c.pc, 0x9000);
    assert_eq!(b.mem[0x1ffc], 0x30, "native IRQ pushes P unchanged");
}

#[test]
fn emulation_interrupts_push_b_flag_correctly() {
    let mut b = TBus::new();
    b.vec(0xfffe, 0xa000);
    b.vec(0xfffa, 0xb000);
    let mut c = Cpu::new();
    c.e = true;
    c.p = 0x30;
    c.s = 0x01ff;
    c.pc = 0x2000;
    b.mem[0x2000] = 0x00; // BRK
    assert_eq!(run(&mut c, &mut b), 7);
    assert_eq!(c.pc, 0xa000);
    assert_eq!(b.mem[0x1fd], 0x30, "BRK pushes B=1");
    assert_eq!(b.mem[0x1fe..0x200], [0x02, 0x20]);
    c.pc = 0x3000;
    c.s = 0x01ff;
    c.p = 0x30;
    b.nmi = true;
    assert_eq!(run(&mut c, &mut b), 7);
    assert_eq!(c.pc, 0xb000);
    assert_eq!(b.mem[0x1fd], 0x20, "hardware interrupt pushes B=0");
    assert_eq!(
        b.mem[0x1fe..0x200],
        [0x00, 0x30],
        "NMI pushes the unadvanced PC"
    );
}

#[test]
fn wai_wakes_on_masked_irq_without_vectoring() {
    let mut b = TBus::new();
    b.vec(0xffee, 0x9000);
    let mut c = native(0x4000);
    c.p = 0x34; // I set
    c.irq_inhibit = true;
    b.mem[0x12_4000] = 0xcb; // WAI
    b.mem[0x12_4001] = 0x1a; // INC A
    run(&mut c, &mut b);
    assert!(c.waiting);
    for _ in 0..5 {
        assert_eq!(
            run(&mut c, &mut b),
            1,
            "waiting burns one idle cycle per step"
        );
        assert!(c.waiting);
    }
    b.irq = true;
    run(&mut c, &mut b); // wakes and executes INC A
    assert!(!c.waiting);
    assert_eq!((c.pc, c.a), (0x4002, 1));
}

#[test]
fn wai_wakes_on_unmasked_irq_and_nmi_by_vectoring() {
    let mut b = TBus::new();
    b.vec(0xffee, 0x9000);
    b.vec(0xffea, 0x9100);
    let mut c = native(0x4000);
    b.mem[0x12_4000] = 0xcb;
    run(&mut c, &mut b);
    b.irq = true;
    run(&mut c, &mut b);
    assert!(!c.waiting);
    assert_eq!(c.pc, 0x9000);
    assert_eq!(
        b.mem[0x1ffd..0x1fff],
        [0x01, 0x40],
        "returns to the instruction after WAI"
    );

    let mut c = native(0x4000);
    b.irq = false;
    run(&mut c, &mut b);
    c.p |= 0x04;
    c.irq_inhibit = true;
    b.nmi = true;
    run(&mut c, &mut b);
    assert_eq!(c.pc, 0x9100, "NMI wakes WAI even with I set");
}

#[test]
fn stp_halts_until_reset() {
    let mut b = TBus::new();
    b.vec(0xfffc, 0x8000);
    let mut c = native(0x4000);
    b.mem[0x12_4000] = 0xdb;
    run(&mut c, &mut b);
    assert!(c.stopped);
    b.nmi = true;
    b.irq = true;
    for _ in 0..4 {
        assert_eq!(run(&mut c, &mut b), 1);
    }
    assert_eq!(c.pc, 0x4001);
    assert!(b.nmi, "NMI is not even polled while stopped");
    c.reset(&mut b);
    assert!(!c.stopped);
    assert_eq!((c.pc, c.pbr, c.dbr, c.d, c.e), (0x8000, 0, 0, 0, true));
    assert_eq!(c.p & 0x3c, 0x34);
    assert_eq!(c.s >> 8, 1);
}

#[test]
fn cli_delays_irq_by_one_instruction() {
    let mut b = TBus::new();
    b.vec(0xffee, 0x9000);
    let mut c = native(0x4000);
    c.p = 0x34;
    c.irq_inhibit = true;
    b.irq = true;
    b.mem[0x12_4000] = 0x58; // CLI
    b.mem[0x12_4001] = 0xea; // NOP
    run(&mut c, &mut b);
    assert_eq!(c.pc, 0x4001);
    run(&mut c, &mut b); // NOP runs first
    assert_eq!(c.pc, 0x4002);
    run(&mut c, &mut b); // now the IRQ is taken
    assert_eq!(c.pc, 0x9000);
}

#[test]
fn block_move_steps_one_byte_per_call() {
    let mut b = TBus::new();
    let mut c = native(0x4000);
    c.p = 0x00; // 16-bit index registers
    c.a = 2; // three bytes
    c.x = 0x100;
    c.y = 0x200;
    b.mem[0x12_4000..0x12_4003].copy_from_slice(&[0x54, 0x7e, 0x7f]); // MVN dst=7e src=7f
    b.mem[0x7f_0100..0x7f_0103].copy_from_slice(&[1, 2, 3]);
    for _ in 0..3 {
        assert_eq!(run(&mut c, &mut b), 7);
    }
    assert_eq!(&b.mem[0x7e_0200..0x7e_0203], &[1, 2, 3]);
    assert_eq!(
        (c.a, c.pc, c.dbr, c.x, c.y),
        (0xffff, 0x4003, 0x7e, 0x103, 0x203)
    );
}

#[test]
fn decimal_mode_spot_checks() {
    // 8-bit: 0x58 + 0x46 = 0x104 -> 0x04 carry (BCD 58+46=104)
    let (r, p) = alu::adc(alu::D, 0x58, 0x46, false);
    assert_eq!((r, p & alu::C), (0x04, alu::C));
    // 16-bit: 9999 + 0001 = 10000
    let (r, p) = alu::adc(alu::D, 0x9999, 0x0001, true);
    assert_eq!((r, p & (alu::C | alu::Z)), (0, alu::C | alu::Z));
    // 8-bit SBC: 0x46 - 0x12 = 0x34 (carry set = no borrow)
    let (r, p) = alu::sbc(alu::D | alu::C, 0x46, 0x12, false);
    assert_eq!((r, p & alu::C), (0x34, alu::C));
    // 16-bit SBC with borrow: 0x1000 - 0x0001 = 0x0999
    let (r, p) = alu::sbc(alu::D | alu::C, 0x1000, 0x0001, true);
    assert_eq!((r, p & alu::C), (0x0999, alu::C));
    // 0x00 - 0x01 = 0x99 with borrow
    let (r, p) = alu::sbc(alu::D | alu::C, 0x00, 0x01, false);
    assert_eq!((r, p & alu::C), (0x99, 0));
}
