//! End-to-end checks of the wired machine (real CPU/PPU/SPC) on a synthetic LoROM.
use snes::{key, Snes};

/// 1 MiB LoROM, 2 KiB SRAM. Reset code: native mode, NMI + auto-joypad on, store $5A to SRAM, spin.
/// NMI handler: count frames at $7E:0010, copy JOY1 ($4218/9) to $7E:0011/12.
fn rom() -> Vec<u8> {
    let mut rom = vec![0u8; 0x100000];
    let main: &[u8] = &[
        0x78, // SEI
        0x18, 0xFB, // CLC XCE
        0xC2, 0x30, // REP #$30
        0xA2, 0xFF, 0x1F, // LDX #$1FFF
        0x9A, // TXS
        0xE2, 0x20, // SEP #$20
        0xA9, 0x80, 0x8D, 0x00, 0x21, // forced blank
        0xA9, 0x5A, 0x8F, 0x00, 0x00, 0x70, // LDA #$5A ; STA $700000
        0xA9, 0x81, 0x8D, 0x00, 0x42, // NMITIMEN = NMI + auto joypad
        0x58, // CLI
        0x80, 0xFE, // BRA *
    ];
    rom[..main.len()].copy_from_slice(main);
    let nmi: &[u8] = &[
        0xE6, 0x10, // INC $10
        0xAD, 0x18, 0x42, 0x85, 0x11, // LDA $4218 ; STA $11
        0xAD, 0x19, 0x42, 0x85, 0x12, // LDA $4219 ; STA $12
        0x40, // RTI
    ];
    rom[0x100..0x100 + nmi.len()].copy_from_slice(nmi);
    let h = 0x7FC0;
    rom[h..h + 5].copy_from_slice(b"TESTR");
    for b in &mut rom[h + 5..h + 21] {
        *b = b' ';
    }
    rom[h + 0x15] = 0x20;
    rom[h + 0x16] = 0x02;
    rom[h + 0x17] = 0x0A;
    rom[h + 0x18] = 0x01;
    rom[h + 0x1C..h + 0x20].copy_from_slice(&[0x34, 0x12, 0xCB, 0xED]);
    rom[h + 0x2A..h + 0x2C].copy_from_slice(&0x8100u16.to_le_bytes()); // native NMI
    rom[h + 0x3C..h + 0x3E].copy_from_slice(&0x8000u16.to_le_bytes()); // reset
    rom
}

#[test]
fn nmi_each_frame_and_auto_joypad() {
    let mut s = Snes::new(rom(), None).unwrap();
    s.set_pad(0, key::B | key::R);
    for _ in 0..10 {
        s.run_frame();
    }
    assert_eq!(s.peek_wram(0x10), 10, "one NMI per frame");
    assert_eq!(s.peek_wram(0x11), 0x10, "JOY1L");
    assert_eq!(s.peek_wram(0x12), 0x80, "JOY1H");
    s.set_pad(0, key::START | key::A);
    for _ in 0..3 {
        s.run_frame();
    }
    assert_eq!(s.peek_wram(0x11), 0x80);
    assert_eq!(s.peek_wram(0x12), 0x10);
    assert_eq!(s.frame_count(), 13);
}

#[test]
fn sram_round_trip_through_cpu() {
    let mut s = Snes::new(rom(), None).unwrap();
    assert!(!s.sram_dirty());
    s.run_frame();
    assert!(s.sram_dirty());
    assert_eq!(s.sram().len(), 2048);
    assert_eq!(s.sram()[0], 0x5A);
    let saved = s.sram().to_vec();
    // a fresh machine loads the saved image before running
    let s2 = Snes::new(rom(), Some(&saved)).unwrap();
    assert_eq!(s2.sram()[0], 0x5A);
}

#[test]
fn reset_keeps_wram_and_restarts_cpu() {
    let mut s = Snes::new(rom(), None).unwrap();
    s.run_frame();
    s.run_frame();
    s.poke_wram(0x1234, 0xAB);
    s.reset();
    assert_eq!(s.cpu_state().pc, 0x8000);
    assert_eq!(s.peek_wram(0x1234), 0xAB);
    assert_eq!(s.peek_wram(0x10), 2);
}

/// The RESET button restarts the sound CPU too: a game that boots after a reset waits for the boot ROM's $AA/$BB
/// signature, which the sound CPU only shows again if it was reset (it sat in an uploaded driver before).
#[test]
fn reset_restarts_the_sound_cpu_in_its_boot_rom() {
    let mut s = Snes::new(rom(), None).unwrap();
    s.run_frame();
    let spc = &mut s.bus.spc;
    assert_eq!((spc.cpu_read(0), spc.cpu_read(1)), (0xAA, 0xBB));
    // start an upload of one byte to $0500 and jump to $0200: the boot ROM acknowledges, then runs RAM
    for (port, v) in [(2, 0x00), (3, 0x05), (1, 1), (0, 0xCC)] {
        spc.cpu_write(port, v);
    }
    s.run_frame();
    for (port, v) in [(1, 0x42), (0, 0)] {
        s.bus.spc.cpu_write(port, v);
    }
    s.run_frame();
    for (port, v) in [(2, 0x00), (3, 0x02), (1, 0), (0, 0x02)] {
        s.bus.spc.cpu_write(port, v);
    }
    s.run_frame();
    s.run_frame();
    assert_ne!(s.bus.spc.cpu_read(0), 0xAA, "driver running");
    s.reset();
    s.run_frame();
    assert_eq!((s.bus.spc.cpu_read(0), s.bus.spc.cpu_read(1)), (0xAA, 0xBB));
    assert_eq!(s.bus.spc.ram()[0x500], 0x42, "RAM kept");
}

#[test]
fn frame_rate_is_ntsc() {
    let s = Snes::new(rom(), None).unwrap();
    assert!((s.fps() - 60.0988).abs() < 0.001);
}

#[test]
fn runs_are_deterministic() {
    let run = || {
        let mut s = Snes::new(rom(), None).unwrap();
        for _ in 0..5 {
            s.run_frame();
        }
        (s.cpu_state().clone(), s.peek_wram(0x10), s.bus.total)
    };
    assert_eq!(run(), run());
}

#[test]
fn call_long_runs_a_routine_and_restores_the_cpu() {
    let mut r = rom();
    // $00:8200: STA $7E:0020 ; INX ; RTL  (A and X come from the caller of `call_long`)
    r[0x200..0x200 + 7].copy_from_slice(&[0xE2, 0x20, 0x8F, 0x20, 0x00, 0x7E, 0x6B]);
    let mut s = Snes::new(r, None).unwrap();
    s.run_frame();
    let before = s.cpu_state().clone();
    let (n, end) = s
        .call_long(0x00_8200, |c| c.a = 0x5A, 1000)
        .expect("returns");
    assert_eq!(n, 3, "SEP, STA long, RTL");
    assert_eq!(s.peek_wram(0x20), 0x5A);
    assert_eq!(end.a & 0xFF, 0x5A);
    assert_eq!(
        s.cpu_state(),
        &before,
        "registers, stack pointer and PC are back where they were"
    );
    s.run_frame();
    assert_eq!(s.peek_wram(0x10), 2, "the game goes on, one more NMI");
}

#[test]
fn call_rts_runs_a_jsr_routine_and_restores_the_cpu() {
    let mut r = rom();
    // $00:8200: STA $7E:0020 ; INX ; RTS
    r[0x200..0x207].copy_from_slice(&[0xE2, 0x20, 0x8F, 0x20, 0x00, 0x7E, 0x60]);
    let mut s = Snes::new(r, None).unwrap();
    s.run_frame();
    let before = s.cpu_state().clone();
    let (n, end) = s
        .call_rts(0x00_8200, |c| c.a = 0x5A, 1000)
        .expect("returns");
    assert_eq!(n, 3, "SEP, STA long, RTS");
    assert_eq!(s.peek_wram(0x20), 0x5A);
    assert_eq!(end.a & 0xFF, 0x5A);
    assert_eq!(s.cpu_state(), &before);
    s.run_frame();
    assert_eq!(s.peek_wram(0x10), 2, "the game goes on, one more NMI");
}

#[test]
fn stepped_frame_feeds_pc_log() {
    let mut s = Snes::new(rom(), None).unwrap();
    s.run_frame();
    let mut log = snes::trace::PcLog::new(s.cpu_state());
    s.run_frame_stepped(|c, _| log.step(c));
    // the main loop (BRA *) and the NMI handler (INC $10 ... RTI) ran, nothing else
    assert!(log.seen.contains(&0x00_8100), "NMI entry");
    assert!(log.seen.iter().all(|a| (a >> 16) == 0));
    assert!(log.seen.len() < 20);
}

#[test]
fn call_long_gives_up_on_a_routine_that_never_returns() {
    let mut r = rom();
    r[0x200..0x202].copy_from_slice(&[0x80, 0xFE]); // BRA *
    let mut s = Snes::new(r, None).unwrap();
    s.run_frame();
    let before = s.cpu_state().clone();
    let e = s.call_long(0x00_8200, |_| {}, 500).unwrap_err();
    assert!(e.contains("00:8200"), "{e}");
    assert_eq!(s.cpu_state(), &before);
}

#[test]
fn run_frame_until_stops_before_the_instruction_and_run_frame_goes_on() {
    let mut s = Snes::new(rom(), None).unwrap();
    s.run_frame();
    // the NMI handler's second instruction: LDA $4218
    assert!(s.run_frame_until(|c| c.pbr == 0 && c.pc == 0x8102));
    assert_eq!(s.peek_wram(0x10), 2, "INC $10 ran, the LDA has not");
    assert_eq!(s.cpu_state().pc, 0x8102);
    s.set_pad(0, key::A);
    s.run_frame();
    assert_eq!(
        s.peek_wram(0x10),
        2,
        "the interrupted handler finished, no second NMI yet"
    );
    assert_eq!(
        s.peek_wram(0x12),
        0,
        "it read the pad as the hardware latched it before the stop"
    );
    assert!(!s.run_frame_until(|_| false), "no stop: a whole frame");
    assert_eq!(s.peek_wram(0x10), 3);
    assert_eq!(
        s.peek_wram(0x11),
        0x80,
        "the next frame's auto-read sees the new keys"
    );
}

#[test]
fn wram_read_log_can_be_cleared_per_instruction_in_the_stepped_hook() {
    let mut s = Snes::new(rom(), None).unwrap();
    s.run_frame();
    s.enable_wram_read_log();
    let mut readers = Vec::new();
    let mut prev = (s.cpu_state().pbr, s.cpu_state().pc);
    s.run_frame_stepped(|c, b| {
        if let Some(log) = b.wram_reads.as_deref_mut() {
            if std::mem::take(&mut log[0x10]) {
                readers.push(prev);
            }
        }
        prev = (c.pbr, c.pc);
    });
    // the NMI handler's `INC $10` is the only reader of $7E:0010 (a read-modify-write)
    assert_eq!(readers, vec![(0, 0x8100)]);
}

/// A routine at $00:8200 that touches everything a careless debugger would: it reads I/O registers that change state when
/// read ($4210, $4016, $2139), writes WRAM, the WRAM port, PPU and DMA registers, then ends with RTS.
fn noisy_routine(r: &mut [u8]) {
    let code: &[u8] = &[
        0xE2, 0x20, // SEP #$20
        0xAD, 0x10, 0x42, // LDA $4210 (RDNMI: clears the NMI flag)
        0xAD, 0x16, 0x40, // LDA $4016 (shifts the joypad register)
        0xAD, 0x39, 0x21, // LDA $2139 (VMDATAL read: advances the VRAM prefetch)
        0xA9, 0xA5, // LDA #$A5
        0x8F, 0x20, 0x00, 0x7E, // STA $7E:0020
        0x8D, 0x80, 0x21, // STA $2180 (WRAM port: moves the port address)
        0x8D, 0x00, 0x43, // STA $4300 (DMA channel 0 setup)
        0x8D, 0x00, 0x21, // STA $2100 (INIDISP)
        0x60, // RTS
    ];
    r[0x200..0x200 + code.len()].copy_from_slice(code);
}

#[test]
fn probe_runs_the_routine_on_a_copy_and_leaves_the_machine_alone() {
    let mut r = rom();
    noisy_routine(&mut r);
    let mut s = Snes::new(r, None).unwrap();
    // inside the NMI handler: the NMI flag ($4210 bit 7) is set and nobody has read it yet
    s.run_frame();
    assert!(s.run_frame_until(|c| c.pbr == 0 && c.pc == 0x8102));
    let before = s.save_state();
    let (n, end) = s.probe_rts(0x00_8200, |_| {}, 1000).expect("returns");
    assert_eq!(n, 10);
    assert_eq!(end.a & 0xFF, 0xA5, "the routine really ran");
    assert_eq!(
        s.save_state(),
        before,
        "RAM, I/O, DMA, timing and CPU are exactly as they were"
    );
    assert_eq!(s.peek_wram(0x20), 0);

    // control: the same routine as a cheat (`call_rts`) does change the machine, so the test can tell the two apart
    s.call_rts(0x00_8200, |_| {}, 1000).unwrap();
    assert_ne!(s.save_state(), before);
    assert_eq!(s.peek_wram(0x20), 0xA5);
}

#[test]
fn peek_reads_no_register_and_changes_nothing() {
    let mut s = Snes::new(rom(), None).unwrap();
    s.run_frame();
    assert!(s.run_frame_until(|c| c.pbr == 0 && c.pc == 0x8102));
    let before = s.save_state();
    for addr in [
        0x4210, 0x4211, 0x4212, 0x4016, 0x4017, 0x2137, 0x2139, 0x213A, 0x2180, 0x4218,
    ] {
        assert_eq!(
            s.peek(addr),
            0,
            "I/O at {addr:04x} reads as 0 for a debugger"
        );
        assert_eq!(s.peek(0x80_0000 | addr), 0);
    }
    assert_eq!(s.peek(0x00_8100), 0xE6, "ROM is visible (INC $10)");
    assert_eq!(s.peek(0x7E_0010), 2, "so is work RAM");
    assert_eq!(s.save_state(), before);
    // the NMI flag is still set for the game: the handler's own read of $4210 would see it
    let mut probe = s.fork();
    assert_eq!(snes_cpu::Bus::read(&mut probe.bus, 0x4210) & 0x80, 0x80);
}
