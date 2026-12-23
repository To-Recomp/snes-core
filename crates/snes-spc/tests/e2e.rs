//! Main-CPU-side simulation: IPL upload of an SPC program that plays a looping
//! BRR sample, then checks the produced audio.
use snes_spc::Spc;

/// Run the SPC until `port` reads `want` (bounded).
fn wait_port(spc: &mut Spc, port: u8, want: u8) {
    for _ in 0..100_000 {
        if spc.cpu_read(port) == want {
            return;
        }
        spc.run(8);
    }
    panic!(
        "timeout waiting for port{port}=={want:#x}, got {:#x}",
        spc.cpu_read(port)
    );
}

/// Documented IPL protocol as seen from the main CPU.
fn upload(spc: &mut Spc, blocks: &[(u16, &[u8])], entry: u16) {
    wait_port(spc, 0, 0xAA);
    wait_port(spc, 1, 0xBB);
    let mut cmd = 0xCCu8;
    for (dest, data) in blocks {
        spc.cpu_write(2, *dest as u8);
        spc.cpu_write(3, (*dest >> 8) as u8);
        spc.cpu_write(1, 1);
        spc.cpu_write(0, cmd);
        wait_port(spc, 0, cmd);
        for (i, b) in data.iter().enumerate() {
            spc.cpu_write(1, *b);
            spc.cpu_write(0, i as u8);
            wait_port(spc, 0, i as u8);
        }
        // next command value: last index + 2 (never equal to the pending counter)
        cmd = (data.len() as u8).wrapping_add(1);
    }
    spc.cpu_write(2, entry as u8);
    spc.cpu_write(3, (entry >> 8) as u8);
    spc.cpu_write(1, 0);
    spc.cpu_write(0, cmd);
    wait_port(spc, 0, cmd);
}

fn dsp_set(prog: &mut Vec<u8>, reg: u8, v: u8) {
    prog.extend_from_slice(&[0x8F, reg, 0xF2, 0x8F, v, 0xF3]); // MOV $F2,#reg ; MOV $F3,#v
}

/// A 16-sample looping BRR block: 8 samples high, 8 samples low (range 10, filter 0).
fn brr_square() -> [u8; 9] {
    [0xA3, 0x77, 0x77, 0x77, 0x77, 0x99, 0x99, 0x99, 0x99]
}

fn play(pitch: u16, vol_l: u8, vol_r: u8, samples: usize) -> Vec<i16> {
    let mut spc = Spc::new();
    let mut prog = Vec::new();
    for (r, v) in [
        (0x6C, 0x20), // FLG: unmuted, echo writes off
        (0x0C, 0x7F),
        (0x1C, 0x7F),
        (0x5D, 0x03), // DIR = $0300
        (0x04, 0x00), // SRCN
        (0x00, vol_l),
        (0x01, vol_r),
        (0x02, pitch as u8),
        (0x03, (pitch >> 8) as u8),
        (0x05, 0x00), // ADSR off
        (0x07, 0x7F), // GAIN direct
        (0x4C, 0x01), // KON voice 0
    ] {
        dsp_set(&mut prog, r, v);
    }
    prog.extend_from_slice(&[0x2F, 0xFE]); // BRA $
    let dir = [0x00, 0x04, 0x00, 0x04];
    upload(
        &mut spc,
        &[(0x0200, &prog), (0x0300, &dir), (0x0400, &brr_square())],
        0x0200,
    );
    // IPL is replaced by the uploaded program; discard audio up to now.
    let mut out = Vec::new();
    spc.take_audio(&mut out);
    out.clear();
    spc.run(32 * (samples as u32 + 64));
    spc.take_audio(&mut out);
    out
}

#[test]
fn ipl_signature_and_upload_land_in_ram() {
    let mut spc = Spc::new();
    spc.run(2000);
    assert_eq!((spc.cpu_read(0), spc.cpu_read(1)), (0xAA, 0xBB));
    let data: Vec<u8> = (0..300u32).map(|i| (i * 7 + 3) as u8).collect();
    upload(&mut spc, &[(0x0500, &data), (0x0300, &[1, 2, 3])], 0x0200);
    assert_eq!(&spc.ram()[0x500..0x500 + 300], &data[..]);
    assert_eq!(&spc.ram()[0x300..0x303], &[1, 2, 3]);
    spc.run(100);
    // jumped to $0200 (RAM there is zero = NOPs)
    assert!(spc.cpu.pc >= 0x0200 && spc.cpu.pc < 0x0300);
}

#[test]
fn reset_restarts_the_boot_rom_and_keeps_ram() {
    let mut spc = Spc::new();
    spc.run(2000);
    upload(&mut spc, &[(0x0500, &[9, 8, 7])], 0x0200);
    spc.run(5000);
    assert_ne!((spc.cpu_read(0), spc.cpu_read(1)), (0xAA, 0xBB));
    spc.reset();
    assert_eq!((spc.cpu_read(0), spc.cpu_read(1)), (0, 0), "ports cleared");
    spc.run(2000);
    assert_eq!(
        (spc.cpu_read(0), spc.cpu_read(1)),
        (0xAA, 0xBB),
        "signature again"
    );
    assert_eq!(&spc.ram()[0x500..0x503], &[9, 8, 7], "RAM kept");
    assert_eq!(spc.dsp().regs[snes_spc::dsp::FLG], 0xE0);
    // the boot ROM takes a new upload
    upload(&mut spc, &[(0x0600, &[1, 2])], 0x0200);
    assert_eq!(&spc.ram()[0x600..0x602], &[1, 2]);
}

#[test]
fn looping_sample_is_periodic_and_balanced() {
    // pitch $0800 = half rate: the 16-sample loop lasts 32 output samples
    let out = play(0x0800, 0x60, 0x30, 600);
    assert!(out.len() >= 2 * 600);
    let l: Vec<i32> = out.chunks(2).map(|c| c[0] as i32).collect();
    let r: Vec<i32> = out.chunks(2).map(|c| c[1] as i32).collect();
    assert!(l.iter().any(|&s| s.abs() > 1000), "audio is silent");
    // skip the first samples (upload leftovers / key-on delay), then exactly periodic
    let w = &l[100..];
    let period = (1..200)
        .find(|&p| (0..w.len() - p).all(|i| w[i] == w[i + p]))
        .expect("not periodic");
    assert_eq!(period, 32);
    // balance follows the voice volumes ($60:$30 = 2:1)
    let peak_l = l.iter().map(|s| s.abs()).max().unwrap() as f64;
    let peak_r = r.iter().map(|s| s.abs()).max().unwrap() as f64;
    let ratio = peak_l / peak_r;
    assert!((ratio - 2.0).abs() < 0.05, "ratio {ratio}");
    // sign: square wave has both polarities
    assert!(l.iter().any(|&s| s > 1000) && l.iter().any(|&s| s < -1000));
}

#[test]
fn pitch_scales_period() {
    let out = play(0x1000, 0x7F, 0x7F, 300);
    let l: Vec<i32> = out.chunks(2).map(|c| c[0] as i32).collect();
    let w = &l[100..];
    let period = (1..100)
        .find(|&p| (0..w.len() - p).all(|i| w[i] == w[i + p]))
        .unwrap();
    assert_eq!(period, 16);
    // negative right volume inverts that channel
    let out = play(0x1000, 0x40, 0xC0, 200);
    let (l, r) = (out[2 * 120] as i32, out[2 * 120 + 1] as i32);
    assert!(l.abs() > 500 && (l + r).abs() <= 2, "l={l} r={r}");
}

#[test]
fn timers_and_ports() {
    // uploaded program: enable timer 2 (64 kHz) with target 4, loop copying port0 -> port1
    // and the timer counter ($FF) -> port2
    let mut spc = Spc::new();
    let prog: Vec<u8> = vec![
        0x8F, 0x04, 0xFC, // MOV $FC,#4
        0x8F, 0x04, 0xF1, // MOV $F1,#$04 (timer 2 on; IPL stays mapped off? bit7 cleared)
        0xE4, 0xF4, // loop: MOV A,$F4
        0xC4, 0xF5, // MOV $F5,A
        0xE4, 0xFF, // MOV A,$FF (clears)
        0x60, // CLRC
        0x84, 0x10, // ADC A,$10
        0xC4, 0x10, // MOV $10,A (accumulate ticks in zero page)
        0xC4, 0xF6, // MOV $F6,A (publish on port 2)
        0x2F, 0xF1, // BRA loop
    ];
    upload(&mut spc, &[(0x0200, &prog)], 0x0200);
    spc.cpu_write(0, 0x5A);
    spc.run(1600);
    assert_eq!(spc.cpu_read(1), 0x5A);
    // 1600 cycles / (16 * 4) = 25 counter ticks, accumulated modulo reads
    let before = spc.cpu_read(2);
    spc.run(6400);
    let after = spc.cpu_read(2);
    let ticks = after.wrapping_sub(before) as u32;
    assert!((99..=101).contains(&ticks), "ticks {ticks}");
}

#[test]
fn host_port_write_landing_mid_loop_is_not_a_new_command() {
    // The host's port0 write may land between any two SPC instructions of the
    // wait loop; the byte must still be taken as data.
    for lag in 0..14 {
        let mut spc = Spc::new();
        spc.run(2000);
        spc.cpu_write(2, 0x00);
        spc.cpu_write(3, 0x05);
        spc.cpu_write(1, 1);
        spc.cpu_write(0, 0xCC);
        wait_port(&mut spc, 0, 0xCC);
        for i in 0..4u8 {
            spc.cpu_write(1, 0x40 + i);
            for _ in 0..lag {
                spc.step();
            }
            spc.cpu_write(0, i);
            wait_port(&mut spc, 0, i);
        }
        assert_eq!(
            &spc.ram()[0x500..0x504],
            &[0x40, 0x41, 0x42, 0x43],
            "lag {lag}"
        );
    }
}

/// A driver that acks a command before it has read its last data port (the Tales of
/// Phantasia sound driver does): the host's next write must not land before that read.
#[test]
fn deferred_write_does_not_overtake_spc_read() {
    fn run(deferred: bool) -> u8 {
        let mut spc = Spc::new();
        let prog = [
            0xE4, 0xF4, // wait: MOV A,$F4
            0x68, 0x01, // CMP A,#1
            0xD0, 0xFA, // BNE wait
            0x8F, 0x80, 0xF4, // MOV $F4,#$80 (ack)
            0x00, 0x00, // NOP NOP
            0xE4, 0xF7, // MOV A,$F7 (last data byte, read after the ack)
            0xC4, 0x10, // MOV $10,A
            0x2F, 0xFE, // BRA $
        ];
        upload(&mut spc, &[(0x0200, &prog)], 0x0200);
        spc.run(200);
        spc.cpu_write(3, 0xE0);
        spc.cpu_write(0, 1);
        while spc.cpu_read(0) != 0x80 {
            spc.step();
        }
        // The host sees the ack and writes the next command's port 3 about 10 SPC cycles
        // later, while the machine has only run the SPC up to the ack.
        if deferred {
            spc.cpu_write_in(3, 0x24, 10);
        } else {
            spc.cpu_write(3, 0x24);
        }
        spc.run(100);
        spc.ram()[0x10]
    }
    assert_eq!(run(true), 0xE0);
    assert_eq!(
        run(false),
        0x24,
        "control: an immediate write is visible in the SPC's past"
    );
}

fn spc_with_program(code: &[u8]) -> Spc {
    let mut ram = vec![0u8; 0x300];
    ram[0x200..0x200 + code.len()].copy_from_slice(code);
    let mut spc = Spc::new_with_ram(&ram);
    spc.start_at(0x200);
    spc
}

/// Port reads happen on their own cycle of the instruction: `MOV $10,$F7` (5 cycles) reads
/// the port on cycle 2, so a host write at cycle 3 must not be seen but one at cycle 1 must.
#[test]
fn port_read_is_stamped_with_its_instruction_cycle() {
    for (write_at, want) in [(1u32, 0x99u8), (3, 0x20)] {
        let mut spc = spc_with_program(&[0xFA, 0xF7, 0x10, 0x2F, 0xFE]);
        spc.cpu_write(3, 0x20);
        spc.run(write_at);
        spc.cpu_write(3, 0x99);
        spc.run(20);
        assert_eq!(spc.ram()[0x10], want, "write at cycle {write_at}");
    }
}

/// A port write by the SPC (cycle 4 of `MOV $F4,#$80`) is not visible to the main CPU before
/// the instruction has completed.
#[test]
fn port_write_not_visible_before_instruction_completes() {
    let mut spc = spc_with_program(&[0x8F, 0x80, 0xF4, 0x2F, 0xFE]);
    spc.run(1);
    assert_eq!(spc.cpu_read(0), 0);
    spc.run(10);
    assert_eq!(spc.cpu_read(0), 0x80);
}

/// Save in the middle of a note (voice mid-BRR-block, envelope running, a timer ticking, a host port write in flight),
/// restore into a fresh sound system: it continues sample for sample like the original.
#[test]
fn state_round_trips_mid_note() {
    let mut spc = Spc::new();
    let mut prog = Vec::new();
    for (r, v) in [
        (0x6C, 0x20u8),
        (0x0C, 0x7F),
        (0x1C, 0x7F),
        (0x5D, 0x03),
        (0x04, 0x00),
        (0x00, 0x60),
        (0x01, 0x30),
        (0x02, 0x00),
        (0x03, 0x0F),
        (0x05, 0xFF), // ADSR on
        (0x06, 0xE0),
        (0x4C, 0x01),
    ] {
        dsp_set(&mut prog, r, v);
    }
    prog.extend_from_slice(&[0x8F, 0x10, 0xFA]); // MOV $FA,#$10 (timer 0 target)
    prog.extend_from_slice(&[0x8F, 0x01, 0xF1]); // MOV $F1,#$01 (timer 0 on)
    prog.extend_from_slice(&[0x2F, 0xFE]);
    upload(
        &mut spc,
        &[
            (0x0200, &prog),
            (0x0300, &[0x00, 0x04, 0x00, 0x04]),
            (0x0400, &brr_square()),
        ],
        0x0200,
    );
    spc.run(32 * 900);
    spc.cpu_write_in(1, 0x5A, 3000);
    let mut sink = Vec::new();
    spc.take_audio(&mut sink);

    let mut w = snes_state::Writer::default();
    spc.state(&mut w);
    let mut copy = Spc::new();
    let mut r = snes_state::Reader::new(&w.buf);
    copy.state(&mut r);
    r.finish().unwrap();

    let (mut a, mut b) = (Vec::new(), Vec::new());
    spc.run(32 * 2000);
    copy.run(32 * 2000);
    spc.take_audio(&mut a);
    copy.take_audio(&mut b);
    assert!(a.len() > 3000);
    assert!(a.iter().any(|&s| s != 0), "the note sounds");
    assert_eq!(a, b, "audio diverged after the restore");
    assert!(spc.ram()[..] == copy.ram()[..]);
    assert_eq!(spc.cpu_read(1), copy.cpu_read(1));
}
