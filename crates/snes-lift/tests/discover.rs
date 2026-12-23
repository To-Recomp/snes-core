//! Discovery on synthetic ROM snippets: width tracking, branches, calls, unresolved transfers, barriers.
use snes::{Cartridge, CTX_E, CTX_M, CTX_X};
use snes_lift::{discover, Block, Discovery, Seed};

fn rom(code: &[u8]) -> Cartridge {
    let mut rom = vec![0u8; 0x8000];
    rom[..code.len()].copy_from_slice(code);
    let h = 0x7FC0;
    rom[h..h + 4].copy_from_slice(b"HEAD");
    rom[h + 4..h + 21].fill(b' ');
    rom[h + 0x15] = 0x20;
    rom[h + 0x17] = 0x08;
    rom[h + 0x1C..h + 0x20].copy_from_slice(&[0x34, 0x12, 0xCB, 0xED]);
    Cartridge::new(rom, None).unwrap()
}

fn seed(addr: u32, ctx: u8) -> Seed {
    Seed { addr, ctx }
}

fn at(d: &Discovery, addr: u32, ctx: u8) -> &Block {
    d.blocks
        .iter()
        .find(|b| b.addr == addr && b.ctx == ctx)
        .unwrap_or_else(|| {
            panic!(
                "no block {addr:06x}/{ctx}: {:?}",
                d.blocks.iter().map(|b| (b.addr, b.ctx)).collect::<Vec<_>>()
            )
        })
}

fn lens(b: &Block) -> Vec<u8> {
    b.insns.iter().map(|i| i.len).collect()
}

#[test]
fn rep_sep_change_immediate_widths() {
    // REP #$30; LDA #$1234; LDX #$5678; SEP #$10; LDX #$12; LDA #$9ABC; RTS
    let c = rom(&[
        0xC2, 0x30, 0xA9, 0x34, 0x12, 0xA2, 0x78, 0x56, 0xE2, 0x10, 0xA2, 0x12, 0xA9, 0xBC, 0x9A,
        0x60,
    ]);
    let d = discover(&c, &[seed(0x8000, 0)]);
    let b = at(&d, 0x8000, 0);
    assert_eq!(lens(b), vec![2, 3, 3, 2, 2, 3, 1]);
    assert_eq!(b.insns[1].ctx, CTX_M | CTX_X);
    assert!(b.insns[1].m() && b.insns[1].x());
    assert_eq!(b.insns[4].ctx, CTX_M);
    assert!(b.insns[4].m() && !b.insns[4].x());
}

#[test]
fn emulation_mode_ignores_rep_and_uses_narrow_widths() {
    let c = rom(&[0xC2, 0x30, 0xA9, 0x12, 0xA2, 0x34, 0x60]);
    let d = discover(&c, &[seed(0x8000, CTX_E)]);
    let b = at(&d, 0x8000, CTX_E);
    assert_eq!(lens(b), vec![2, 2, 2, 1]);
    assert!(b.insns.iter().all(|i| !i.m() && !i.x()));
}

#[test]
fn clc_xce_enters_native_and_sec_xce_leaves() {
    // CLC XCE REP #$20 LDA #$1234 SEC XCE LDA #$12 RTS
    let c = rom(&[
        0x18, 0xFB, 0xC2, 0x20, 0xA9, 0x34, 0x12, 0x38, 0xFB, 0xA9, 0x12, 0x60,
    ]);
    let d = discover(&c, &[seed(0x8000, CTX_E)]);
    let b = at(&d, 0x8000, CTX_E);
    assert_eq!(lens(b), vec![1, 1, 2, 3, 1, 1, 2, 1]);
    assert_eq!(b.insns[3].ctx, CTX_M);
    assert_eq!(b.insns[6].ctx, CTX_E);
}

#[test]
fn xce_with_unknown_carry_ends_the_block() {
    let c = rom(&[0xA9, 0x01, 0xFB, 0xA9, 0x12, 0x60]);
    let d = discover(&c, &[seed(0x8000, CTX_E)]);
    assert_eq!(lens(at(&d, 0x8000, CTX_E)), vec![2, 1]);
    assert_eq!(d.blocks.len(), 1);
}

#[test]
fn branches_split_blocks_and_keep_the_context() {
    // REP #$20; LDA #$0000; BNE +3; LDA #$1111; NOP; RTS  (target = the NOP)
    let c = rom(&[
        0xC2, 0x20, 0xA9, 0x00, 0x00, 0xD0, 0x03, 0xA9, 0x11, 0x11, 0xEA, 0x60,
    ]);
    let d = discover(&c, &[seed(0x8000, 0)]);
    assert_eq!(lens(at(&d, 0x8000, 0)), vec![2, 3, 2]);
    assert_eq!(lens(at(&d, 0x8007, CTX_M)), vec![3]); // fall-through
    assert_eq!(lens(at(&d, 0x800A, CTX_M)), vec![1, 1]); // taken target and a later leader: no overlap
    assert_eq!(d.blocks.len(), 3);
}

#[test]
fn backward_branch_loop() {
    // LDX #$05; DEX; BNE -3 ; RTS
    let c = rom(&[0xA2, 0x05, 0xCA, 0xD0, 0xFD, 0x60]);
    let d = discover(&c, &[seed(0x8000, 0)]);
    assert_eq!(lens(at(&d, 0x8000, 0)), vec![2]);
    assert_eq!(lens(at(&d, 0x8002, 0)), vec![1, 2]);
    assert_eq!(lens(at(&d, 0x8005, 0)), vec![1]);
}

#[test]
fn calls_follow_target_and_return_point() {
    // JSR $8008; LDA #$12; RTS; (pad) ; $8008: JSL $808010 ; RTS
    let mut code = vec![0x20, 0x08, 0x80, 0xA9, 0x12, 0x60, 0xEA, 0xEA];
    code.extend_from_slice(&[0x22, 0x10, 0x80, 0x80, 0x60, 0xEA, 0xEA, 0xEA]);
    code.extend_from_slice(&[0xE8, 0x6B]); // $8010 (bank $80 mirror): INX RTL
    let d = discover(&rom(&code), &[seed(0x8000, 0)]);
    assert_eq!(lens(at(&d, 0x8000, 0)), vec![3]);
    assert_eq!(lens(at(&d, 0x8003, 0)), vec![2, 1]); // return point of the JSR
    assert_eq!(lens(at(&d, 0x8008, 0)), vec![4]);
    assert_eq!(lens(at(&d, 0x808010, 0)), vec![1, 1]); // JSL target keeps its 24-bit address
    assert_eq!(lens(at(&d, 0x800C, 0)), vec![1]); // return point of the JSL (bank 0: where the call was)
}

#[test]
fn indirect_jumps_and_returns_are_not_followed() {
    // JMP ($1234) ; LDA #$01 (unreachable)
    let d = discover(&rom(&[0x6C, 0x34, 0x12, 0xA9, 0x01]), &[seed(0x8000, 0)]);
    assert_eq!(d.blocks.len(), 1);
    assert_eq!(lens(&d.blocks[0]), vec![3]);
    // JSR ($8100,X) resumes after the call
    let d = discover(
        &rom(&[0xFC, 0x00, 0x81, 0xA9, 0x01, 0x60]),
        &[seed(0x8000, 0)],
    );
    assert_eq!(lens(at(&d, 0x8003, 0)), vec![2, 1]);
}

#[test]
fn plp_ends_the_block_unless_it_matches_a_php() {
    // PHP; REP #$30; LDA #$1234; PLP; LDA #$12; RTS   (state before PHP: 8-bit)
    let d = discover(
        &rom(&[0x08, 0xC2, 0x30, 0xA9, 0x34, 0x12, 0x28, 0xA9, 0x12, 0x60]),
        &[seed(0x8000, 0)],
    );
    let b = at(&d, 0x8000, 0);
    assert_eq!(lens(b), vec![1, 2, 3, 1, 2, 1]);
    assert_eq!(b.insns[4].ctx, 0);
    // a PLP with an unknown source ends the block: nothing after it is lifted from this seed
    let d = discover(&rom(&[0x28, 0xA9, 0x12, 0x60]), &[seed(0x8000, 0)]);
    assert_eq!(lens(at(&d, 0x8000, 0)), vec![1]);
    assert_eq!(d.blocks.len(), 1);
    // ... and a stack operation between PHP and PLP forgets the pairing
    let d = discover(
        &rom(&[0x08, 0x48, 0x68, 0x28, 0xA9, 0x12, 0x60]),
        &[seed(0x8000, 0)],
    );
    assert_eq!(lens(at(&d, 0x8000, 0)), vec![1, 1, 1, 1]);
}

#[test]
fn barriers_end_blocks_before_them() {
    // NOP; WAI; NOP; RTS   NOP; MVN; NOP; RTS   BRK #0 ...
    for (op, n) in [
        (0xCBu8, 1usize),
        (0x44, 3),
        (0x54, 3),
        (0x00, 2),
        (0x02, 2),
        (0x42, 2),
        (0xDB, 1),
    ] {
        let mut code = vec![0xEA, op];
        code.extend(std::iter::repeat(0).take(n - 1));
        code.extend_from_slice(&[0xEA, 0x60]);
        let d = discover(&rom(&code), &[seed(0x8000, 0)]);
        assert_eq!(lens(at(&d, 0x8000, 0)), vec![1], "op {op:02x}");
        if op != 0xDB {
            // the instruction after the barrier starts its own block
            assert_eq!(
                lens(at(&d, 0x8001 + n as u32, 0)),
                vec![1, 1],
                "op {op:02x}"
            );
        } else {
            assert_eq!(d.blocks.len(), 1);
        }
    }
}

#[test]
fn code_outside_rom_is_not_lifted_and_long_runs_are_split() {
    let d = discover(&rom(&[0xEA, 0x60]), &[seed(0x7E0000, 0), seed(0x002000, 0)]);
    assert!(d.blocks.is_empty());
    assert_eq!(d.dead_seeds.len(), 2);
    let mut code = vec![0xEA; 130];
    code.push(0x60);
    let d = discover(&rom(&code), &[seed(0x8000, 0)]);
    let sizes: Vec<usize> = d.blocks.iter().map(|b| b.insns.len()).collect();
    assert_eq!(sizes, vec![48, 48, 35]);
    assert_eq!(d.blocks[1].addr, 0x8030);
}

#[test]
fn instructions_do_not_straddle_the_bank_end() {
    // LDA abs (3 bytes) at $FFFE would run past the end of the bank.
    let mut code = vec![0xEA; 0x7FFF];
    code.push(0);
    code[0x7FFE] = 0xAD;
    let c = rom(&code);
    let d = discover(&c, &[seed(0xFFFE, 0)]);
    assert!(d.blocks.is_empty());
}
