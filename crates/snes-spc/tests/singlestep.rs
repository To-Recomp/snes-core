//! Runs SingleStepTests/spc700 (`tests/fetch-singlestep.sh`); skipped when absent.
use serde::Deserialize;
use snes_spc::cpu::{Bus, Cpu};

#[derive(Deserialize)]
struct State {
    pc: u16,
    a: u8,
    x: u8,
    y: u8,
    sp: u8,
    psw: u8,
    ram: Vec<(u32, u8)>,
}
#[derive(Deserialize)]
struct Case {
    name: String,
    initial: State,
    #[serde(rename = "final")]
    fin: State,
    cycles: Vec<serde_json::Value>,
}

struct Flat(Vec<u8>);
impl Bus for Flat {
    fn read(&mut self, a: u16) -> u8 {
        self.0[a as usize]
    }
    fn write(&mut self, a: u16, v: u8) {
        self.0[a as usize] = v;
    }
}

#[test]
fn spc700_singlestep() {
    let dir = std::path::Path::new("/var/tmp/snes-tests/spc700/v1");
    if !dir.is_dir() {
        eprintln!(
            "skipping: {} absent (run tests/fetch-singlestep.sh)",
            dir.display()
        );
        return;
    }
    let (mut total, mut bad) = (0usize, 0usize);
    let mut cycle_bad = std::collections::BTreeSet::new();
    for op in 0..=255u8 {
        let path = dir.join(format!("{op:02x}.json"));
        let cases: Vec<Case> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for c in cases {
            total += 1;
            let mut cpu = Cpu::new();
            cpu.a = c.initial.a;
            cpu.x = c.initial.x;
            cpu.y = c.initial.y;
            cpu.sp = c.initial.sp;
            cpu.pc = c.initial.pc;
            cpu.psw = c.initial.psw;
            let mut bus = Flat(vec![0; 65536]);
            for &(a, v) in &c.initial.ram {
                bus.0[a as usize] = v;
            }
            let cyc = cpu.step(&mut bus);
            let mut ok = cpu.a == c.fin.a
                && cpu.x == c.fin.x
                && cpu.y == c.fin.y
                && cpu.sp == c.fin.sp
                && cpu.pc == c.fin.pc
                && cpu.psw == c.fin.psw;
            for &(a, v) in &c.fin.ram {
                ok &= bus.0[a as usize] == v;
            }
            if !ok {
                bad += 1;
                if bad <= 10 {
                    eprintln!("FAIL {}: got a={:02x} x={:02x} y={:02x} sp={:02x} pc={:04x} psw={:02x}; want a={:02x} x={:02x} y={:02x} sp={:02x} pc={:04x} psw={:02x}",
                        c.name, cpu.a, cpu.x, cpu.y, cpu.sp, cpu.pc, cpu.psw, c.fin.a, c.fin.x, c.fin.y, c.fin.sp, c.fin.pc, c.fin.psw);
                }
            }
            // SLEEP/STOP halt the core; the dataset pads them to 7 bus cycles, the manuals say 3.
            let halting = matches!(op, 0xEF | 0xFF);
            if cyc as usize != c.cycles.len() && !halting {
                cycle_bad.insert((op, cyc, c.cycles.len()));
            }
        }
    }
    eprintln!("{total} cases, {bad} state failures, cycle mismatches: {cycle_bad:?}");
    assert_eq!(bad, 0);
    assert!(cycle_bad.is_empty());
}
