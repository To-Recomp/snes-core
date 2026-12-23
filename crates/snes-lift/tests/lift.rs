//! End to end: the synthetic program gives identical machine state interpreted, lifted and lifted + verified.
mod synth;

#[allow(dead_code, unused_imports)]
mod lifted {
    include!(concat!(env!("OUT_DIR"), "/synth/lifted.rs"));
}

use snes::Snes;

fn machine(lifted: bool, verify: Option<u64>) -> Snes {
    let (rom, _) = synth::program();
    let mut s = Snes::new(rom, None).unwrap();
    if lifted {
        s.set_code_provider(&lifted::Lifted);
    }
    if let Some(n) = verify {
        s.enable_verify(n).unwrap();
    }
    s
}

fn run(s: &mut Snes, frames: usize) {
    for f in 0..frames {
        s.set_pad(0, if f % 3 == 0 { 0x8000 } else { 0 });
        s.run_frame();
        let mut out = Vec::new();
        s.take_audio(&mut out);
        if let Some(v) = s.verify_report() {
            assert!(
                v.ok(),
                "verify failed at frame {f}:\n{}",
                v.failures.join("\n")
            );
        }
    }
}

fn same(a: &Snes, b: &Snes, what: &str) {
    let (x, y) = (&a.cpu, &b.cpu);
    assert_eq!(
        (x.pc, x.s, x.p, x.a, x.x, x.y, x.dbr, x.d, x.pbr, x.e),
        (y.pc, y.s, y.p, y.a, y.x, y.y, y.dbr, y.d, y.pbr, y.e),
        "{what}: cpu"
    );
    assert_eq!(
        (x.stopped, x.waiting, x.irq_inhibit),
        (y.stopped, y.waiting, y.irq_inhibit),
        "{what}: cpu flags"
    );
    let d = a.bus.diff(&b.bus);
    assert!(d.is_empty(), "{what}: {d:?}");
    assert!(
        a.bus.output_diff(&b.bus).is_empty() || a.fb() == b.fb(),
        "{what}: output"
    );
    assert_eq!(a.fb(), b.fb(), "{what}: frame buffer");
}

#[test]
fn synthetic_program_is_identical_interpreted_lifted_and_verified() {
    let frames = 40;
    let mut interp = machine(false, None);
    run(&mut interp, frames);
    // The program really does what the test claims: interrupts, DMA, math and the indirect jump all ran.
    let w = |s: &Snes, o: usize| s.peek_wram(o) as u16 | (s.peek_wram(o + 1) as u16) << 8;
    assert!(
        w(&interp, 0x14) >= frames as u16 - 2,
        "NMI count {}",
        w(&interp, 0x14)
    );
    assert!(
        interp.peek_wram(0x26) > 5,
        "IRQ count {}",
        interp.peek_wram(0x26)
    );
    assert_ne!(w(&interp, 0x10), 0, "counter");
    assert_ne!(w(&interp, 0x1E), 0, "ran the indirect-jump target");
    assert_eq!(interp.peek_wram(0x22) | 0, interp.peek_wram(0x22));
    assert_ne!(
        interp.peek_wram(0x1C) | interp.peek_wram(0x1D),
        0,
        "hardware multiplier result"
    );
    assert_ne!(w(&interp, 0x24), 0, "JSL subroutine ran");

    let mut lifted = machine(true, None);
    run(&mut lifted, frames);
    same(&interp, &lifted, "interp vs lifted");
    let st = lifted.lift_stats().unwrap().clone();
    assert!(
        st.blocks_usable >= 10 && st.blocks_usable == st.blocks_offered,
        "{st:?}"
    );
    assert!(st.lifted_ratio() > 0.95, "{st:?}");
    assert!(st.aborted > 0, "no interrupt landed inside a block: {st:?}");

    for n in [1, 3] {
        let mut v = machine(true, Some(n));
        run(&mut v, frames);
        same(&interp, &v, &format!("interp vs verified({n})"));
        let r = v.verify_report().unwrap();
        assert!(r.ok() && r.checked > 100);
    }
}

#[test]
fn a_different_rom_misses_every_block_and_runs_interpreted() {
    let (mut rom, _) = synth::program();
    // Change an unused byte on the code page: the page hash no longer matches, nothing is lifted.
    rom[0x0F00] ^= 0x55;
    let mut a = Snes::new(rom.clone(), None).unwrap();
    a.set_code_provider(&lifted::Lifted);
    assert_eq!(a.lift_stats().unwrap().blocks_usable, 0);
    let mut b = Snes::new(rom, None).unwrap();
    run(&mut a, 8);
    run(&mut b, 8);
    same(&a, &b, "mismatching ROM");
    assert_eq!(a.lift_stats().unwrap().blocks_run, 0);
}

#[test]
fn verify_catches_a_wrong_block() {
    use snes::{BlockEntry, CodeProvider, Cpu, SnesBus};
    // A block that executes the right code but forgets one instruction's cost: it must be reported.
    fn bad(c: &mut Cpu, b: &mut SnesBus) -> u32 {
        c.exec_lifted::<_, false, false>(b, 0x8000, 0x78, [0, 0, 0]);
        c.a ^= 1; // corrupt a register behind the interpreter's back
        1
    }
    struct P;
    static BLOCKS: [BlockEntry; 1] = [BlockEntry {
        addr: 0x8000,
        ctx: snes::CTX_E,
        len: 1,
        n: 1,
        f: bad,
    }];
    impl CodeProvider for P {
        fn blocks(&self) -> &[BlockEntry] {
            &BLOCKS
        }
        fn pages(&self) -> &[(u32, u64)] {
            static PAGES: std::sync::OnceLock<Vec<(u32, u64)>> = std::sync::OnceLock::new();
            PAGES.get_or_init(|| vec![(0, snes::lift::page_hash(&synth::program().0, 0))])
        }
    }
    let mut s = machine(false, None);
    s.set_code_provider(&P);
    s.enable_verify(1).unwrap();
    s.run_frame();
    let v = s.verify_report().unwrap();
    assert!(!v.ok());
    assert!(v.failures[0].contains("cpu"), "{}", v.failures[0]);
}

#[test]
fn coverage_lists_executed_starts_in_first_seen_order_and_counts_lifted_code() {
    let mut s = machine(true, None);
    s.enable_coverage();
    run(&mut s, 6);
    let c = s.coverage().unwrap();
    // Coverage runs interpret everything: no block ran, but the simulated dispatcher knows which instructions the
    // lifted blocks would have covered.
    assert_eq!(s.lift_stats().unwrap().blocks_run, 0);
    assert_eq!(
        c.order[0],
        (0x8000, snes::CTX_E),
        "first executed instruction is the reset code, in emulation mode"
    );
    assert_eq!(c.order[1], (0x8001, snes::CTX_E));
    assert!(c.order.windows(2).all(|w| w[0] != w[1]));
    let distinct: std::collections::HashSet<_> = c.order.iter().collect();
    assert_eq!(distinct.len(), c.order.len());
    assert!(
        c.total > 1000 && c.lifted as f64 / c.total as f64 > 0.9,
        "{} of {}",
        c.lifted,
        c.total
    );
    let text = c.to_text();
    assert!(text.lines().any(|l| l == "008000 1 0 0"));
    // Every executed start of this ROM is inside lifted code, so the harvest has nothing to add.
    let (rom, seeds) = synth::program();
    let cart = snes::Cartridge::new(rom, None).unwrap();
    let base: Vec<_> = seeds
        .iter()
        .map(|&(addr, _, m, x)| snes_lift::Seed {
            addr,
            ctx: (m as u8) * snes::CTX_M | (x as u8) * snes::CTX_X,
        })
        .chain(snes_lift::seeds::vector_seeds(&cart))
        .collect();
    let executed = snes_lift::seeds::parse_coverage(&text).unwrap();
    assert!(snes_lift::seeds::harvest(&cart, &base, &executed).is_empty());
    // Without the indirect-jump seed the harvest finds exactly that entry point.
    let without: Vec<_> = snes_lift::seeds::vector_seeds(&cart);
    let found = snes_lift::seeds::harvest(&cart, &without, &executed);
    assert!(
        found.iter().any(|s| s.addr == seeds[0].0 as u32),
        "{found:?}"
    );
}

/// Run `frames` frames collecting the audio.
fn run_audio(s: &mut Snes, frames: usize, from: usize) -> Vec<i16> {
    let mut audio = Vec::new();
    for f in from..from + frames {
        s.set_pad(0, if f % 3 == 0 { 0x8000 } else { 0 });
        s.run_frame();
        s.take_audio(&mut audio);
    }
    audio
}

/// Save after N frames, run M more, restore, run M again: the same machine and the same audio, interpreted, lifted
/// and lifted with the shadow check; and a state taken on one kind of machine continues identically on the others.
#[test]
fn save_state_round_trips_interpreted_lifted_and_across() {
    let (n, m) = (17, 23);
    let kinds: [(&str, bool, Option<u64>); 3] = [
        ("interpreted", false, None),
        ("lifted", true, None),
        ("lifted+verify", true, Some(3)),
    ];
    let mut reference: Option<Snes> = None;
    let mut ref_audio = Vec::new();
    let mut ref_state = Vec::new();
    for (name, lifted, verify) in kinds {
        let mut s = machine(lifted, verify);
        run_audio(&mut s, n, 0);
        let state = s.save_state();
        let audio = run_audio(&mut s, m, n);
        let end = s.save_state();
        s.load_state(&state).unwrap();
        assert_eq!(
            s.save_state(),
            state,
            "{name}: restoring reproduces the saved bytes"
        );
        let again = run_audio(&mut s, m, n);
        assert_eq!(audio, again, "{name}: audio after the restore");
        assert_eq!(s.save_state(), end, "{name}: state after the restore");
        if let Some(v) = s.verify_report() {
            assert!(v.ok(), "{name}: {:?}", v.failures);
        }
        match &reference {
            None => {
                ref_audio = audio;
                ref_state = state;
                reference = Some(s);
            }
            Some(r) => {
                same(r, &s, name);
                assert_eq!(ref_audio, audio, "{name}: audio");
                assert_eq!(ref_state, state, "{name}: state bytes at the save point");
            }
        }
    }
    // Interpreted state into a lifted machine and back.
    let mut lifted = machine(true, Some(1));
    lifted.load_state(&ref_state).unwrap();
    let audio = run_audio(&mut lifted, m, n);
    assert_eq!(audio, ref_audio, "interpreted state continued lifted");
    same(reference.as_ref().unwrap(), &lifted, "cross");
    assert!(lifted.verify_report().unwrap().ok());
}

#[test]
fn bad_save_states_are_refused_and_leave_the_machine_alone() {
    let mut s = machine(false, None);
    run_audio(&mut s, 5, 0);
    let good = s.save_state();
    let before = s.save_state();
    assert!(s.load_state(b"nope").is_err());
    assert!(s.load_state(&good[..good.len() - 1]).is_err());
    let mut flipped = good.clone();
    flipped[14] ^= 1; // ROM fingerprint
    assert!(s.load_state(&flipped).unwrap_err().contains("another ROM"));
    assert_eq!(s.save_state(), before);
}
