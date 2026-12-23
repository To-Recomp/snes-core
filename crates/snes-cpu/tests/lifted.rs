//! Differential test: `step` (interpreter) vs `poll` + `exec_lifted` on the same states.
//! Uses the SingleStepTests/65816 initial states (see singlestep.rs for the data location); skips if absent.
//! For every opcode x {native with 4 M/X combinations, emulation}: native files give up to 50 states per M/X
//! combination, emulation files 200. Registers, memory and the ordered event trace (reads, writes, idles; a lifted
//! `fetch(a)` must match an interpreter `read(a)`) must be identical.

use snes_cpu::{Bus, Cpu};
use std::path::PathBuf;

mod common;
use common::{Parser, J};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ev {
    Read(u32),
    Write(u32, u8),
    Idle,
}

struct RBus {
    mem: Vec<u8>,
    ev: Vec<Ev>,
    lifted: bool,
    fetches: usize,
}

impl Bus for RBus {
    fn read(&mut self, a: u32) -> u8 {
        self.ev.push(Ev::Read(a));
        self.mem[(a & 0xff_ffff) as usize]
    }
    fn write(&mut self, a: u32, v: u8) {
        self.ev.push(Ev::Write(a, v));
        self.mem[(a & 0xff_ffff) as usize] = v;
    }
    fn idle(&mut self) {
        self.ev.push(Ev::Idle);
    }
    fn poll_nmi(&mut self) -> bool {
        false
    }
    fn irq_line(&mut self) -> bool {
        false
    }
    fn fetch(&mut self, a: u32) -> u8 {
        assert!(self.lifted);
        self.fetches += 1;
        self.ev.push(Ev::Read(a));
        // The byte is supplied by the caller; return garbage to prove it is not used.
        0xa5
    }
}

fn load(c: &mut Cpu, s: &J) {
    c.pc = s.get("pc").num() as u16;
    c.s = s.get("s").num() as u16;
    c.p = s.get("p").num() as u8;
    c.a = s.get("a").num() as u16;
    c.x = s.get("x").num() as u16;
    c.y = s.get("y").num() as u16;
    c.dbr = s.get("dbr").num() as u8;
    c.d = s.get("d").num() as u16;
    c.pbr = s.get("pbr").num() as u8;
    c.e = s.get("e").num() != 0;
}

fn lift(c: &mut Cpu, b: &mut RBus, addr: u32, op: u8, o: [u8; 3]) {
    let (m, x) = (c.m_wide(), c.x_wide());
    match (m, x) {
        (false, false) => c.exec_lifted::<_, false, false>(b, addr, op, o),
        (false, true) => c.exec_lifted::<_, false, true>(b, addr, op, o),
        (true, false) => c.exec_lifted::<_, true, false>(b, addr, op, o),
        (true, true) => c.exec_lifted::<_, true, true>(b, addr, op, o),
    }
}

#[test]
fn lifted_matches_interpreter() {
    let dir = std::env::var_os("SNES_65816_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/tmp/snes-tests/65816/v1"));
    let Ok(rd) = std::fs::read_dir(&dir) else {
        eprintln!(
            "SKIPPED: {} not found (see tests/singlestep.rs)",
            dir.display()
        );
        return;
    };
    let mut files: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    let mk = |lifted| RBus {
        mem: vec![0; 1 << 24],
        ev: Vec::new(),
        lifted,
        fetches: 0,
    };
    let (mut a, mut b) = (mk(false), mk(true));
    let (mut cases, mut bad) = (0usize, 0usize);
    for f in &files {
        let native = f
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with(".n.json");
        let data = std::fs::read(f).unwrap();
        let root = Parser { s: &data, i: 0 }.value();
        let mut per = [0usize; 4];
        for t in root.arr() {
            let init = t.get("initial");
            let mut cpu = Cpu::new();
            load(&mut cpu, init);
            let key = if native {
                ((cpu.p >> 4) & 3) as usize
            } else {
                0
            };
            if per[key] >= if native { 50 } else { 200 } {
                continue;
            }
            per[key] += 1;
            let mut addrs = Vec::new();
            for r in init.get("ram").arr() {
                let ad = r.arr()[0].num() as usize;
                let v = r.arr()[1].num() as u8;
                a.mem[ad] = v;
                b.mem[ad] = v;
                addrs.push(ad);
            }
            a.ev.clear();
            b.ev.clear();
            b.fetches = 0;
            let mut c2 = cpu.clone();
            let (pbr, pc) = (cpu.pbr as u32, cpu.pc);
            let at = |k: u16| a.mem[(pbr << 16 | pc.wrapping_add(k) as u32) as usize];
            let (op, ops) = (at(0), [at(1), at(2), at(3)]);
            cpu.step(&mut a);
            assert!(!c2.poll(&mut b));
            lift(&mut c2, &mut b, pbr << 16 | pc as u32, op, ops);
            cases += 1;
            let regs = |c: &Cpu| {
                (
                    c.pc, c.s, c.p, c.a, c.x, c.y, c.dbr, c.d, c.pbr, c.e, c.stopped, c.waiting,
                )
            };
            let mut touched = addrs.clone();
            touched.extend(a.ev.iter().filter_map(|e| {
                if let Ev::Write(x, _) = e {
                    Some(*x as usize)
                } else {
                    None
                }
            }));
            let mem_ok = touched.iter().all(|&x| a.mem[x] == b.mem[x]);
            if regs(&cpu) != regs(&c2)
                || cpu.irq_inhibit != c2.irq_inhibit
                || !mem_ok
                || a.ev != b.ev
            {
                bad += 1;
                if bad <= 5 {
                    eprintln!(
                        "MISMATCH {} regs {:x?} vs {:x?}\n  {:?}\n  {:?}",
                        t.get("name").str(),
                        regs(&cpu),
                        regs(&c2),
                        a.ev,
                        b.ev
                    );
                }
            }
            for x in touched {
                a.mem[x] = 0;
                b.mem[x] = 0;
            }
        }
    }
    eprintln!("lifted differential: {cases} cases, {bad} mismatches");
    assert_eq!(bad, 0);
}
