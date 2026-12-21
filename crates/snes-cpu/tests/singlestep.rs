//! Runs the SingleStepTests/65816 v1 JSON suite against the CPU core.
//!
//! Fetch the data once (not committed):
//!   mkdir -p /var/tmp/snes-tests && git clone --depth 1 https://github.com/SingleStepTests/65816 /var/tmp/snes-tests/65816
//! Override the location with `SNES_65816_DIR` (directory holding the `*.json` files).
//! Checks registers, RAM, and the per-cycle bus trace (kind, and address+value for read/write cycles).

use snes_cpu::{Bus, Cpu};
use std::path::PathBuf;

#[derive(Debug)]
enum J {
    Null,
    Num(i64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    fn get(&self, k: &str) -> &J {
        match self {
            J::Obj(v) => &v.iter().find(|(n, _)| n == k).unwrap_or_else(|| panic!("missing {k}")).1,
            _ => panic!("not an object"),
        }
    }
    fn num(&self) -> i64 {
        match self {
            J::Num(n) => *n,
            _ => panic!("not a number: {self:?}"),
        }
    }
    fn arr(&self) -> &[J] {
        match self {
            J::Arr(v) => v,
            _ => panic!("not an array"),
        }
    }
    fn str(&self) -> &str {
        match self {
            J::Str(s) => s,
            _ => panic!("not a string"),
        }
    }
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn value(&mut self) -> J {
        self.ws();
        match self.s[self.i] {
            b'[' => {
                self.i += 1;
                let mut v = Vec::new();
                loop {
                    self.ws();
                    if self.s[self.i] == b']' {
                        self.i += 1;
                        return J::Arr(v);
                    }
                    v.push(self.value());
                    self.ws();
                    if self.s[self.i] == b',' {
                        self.i += 1;
                    }
                }
            }
            b'{' => {
                self.i += 1;
                let mut v = Vec::new();
                loop {
                    self.ws();
                    if self.s[self.i] == b'}' {
                        self.i += 1;
                        return J::Obj(v);
                    }
                    let k = match self.value() {
                        J::Str(k) => k,
                        _ => panic!("bad key"),
                    };
                    self.ws();
                    assert_eq!(self.s[self.i], b':');
                    self.i += 1;
                    v.push((k, self.value()));
                    self.ws();
                    if self.s[self.i] == b',' {
                        self.i += 1;
                    }
                }
            }
            b'"' => {
                self.i += 1;
                let st = self.i;
                while self.s[self.i] != b'"' {
                    self.i += 1;
                }
                let r = String::from_utf8_lossy(&self.s[st..self.i]).into_owned();
                self.i += 1;
                J::Str(r)
            }
            b'n' => {
                self.i += 4;
                J::Null
            }
            _ => {
                let st = self.i;
                while self.i < self.s.len() && (self.s[self.i] == b'-' || self.s[self.i].is_ascii_digit()) {
                    self.i += 1;
                }
                J::Num(std::str::from_utf8(&self.s[st..self.i]).unwrap().parse().unwrap())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cyc {
    Idle,
    Read(u32, u8),
    Write(u32, u8),
}

struct TestBus {
    mem: Vec<u8>,
    log: Vec<Cyc>,
}

impl Bus for TestBus {
    fn read(&mut self, addr: u32) -> u8 {
        let v = self.mem[(addr & 0xff_ffff) as usize];
        self.log.push(Cyc::Read(addr, v));
        v
    }
    fn write(&mut self, addr: u32, v: u8) {
        self.mem[(addr & 0xff_ffff) as usize] = v;
        self.log.push(Cyc::Write(addr, v));
    }
    fn idle(&mut self) {
        self.log.push(Cyc::Idle);
    }
    fn poll_nmi(&mut self) -> bool {
        false
    }
    fn irq_line(&mut self) -> bool {
        false
    }
}

fn load_state(c: &mut Cpu, s: &J) {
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
    c.stopped = false;
    c.waiting = false;
    c.irq_inhibit = false;
}

fn compare_regs(c: &Cpu, s: &J) -> Vec<String> {
    let mut d = Vec::new();
    let mut chk = |n: &str, got: i64, exp: i64| {
        if got != exp {
            d.push(format!("{n}: got {got:#x} expected {exp:#x}"));
        }
    };
    chk("pc", c.pc as i64, s.get("pc").num());
    chk("s", c.s as i64, s.get("s").num());
    chk("p", c.p as i64, s.get("p").num());
    chk("a", c.a as i64, s.get("a").num());
    chk("x", c.x as i64, s.get("x").num());
    chk("y", c.y as i64, s.get("y").num());
    chk("dbr", c.dbr as i64, s.get("dbr").num());
    chk("d", c.d as i64, s.get("d").num());
    chk("pbr", c.pbr as i64, s.get("pbr").num());
    chk("e", c.e as i64, s.get("e").num());
    d
}

fn run_case(bus: &mut TestBus, t: &J) -> Result<(), String> {
    let init = t.get("initial");
    let fin = t.get("final");
    let mut touched: Vec<usize> = Vec::new();
    for r in init.get("ram").arr() {
        let a = r.arr()[0].num() as usize;
        bus.mem[a] = r.arr()[1].num() as u8;
        touched.push(a);
    }
    bus.log.clear();
    let mut cpu = Cpu::new();
    load_state(&mut cpu, init);
    let op = t.get("name").str().split(' ').next().unwrap().to_owned();
    let start_pc = cpu.pc;
    // MVN/MVP move one byte per step; run until the instruction has completed (PC moved on).
    loop {
        cpu.step(bus);
        if !(op == "44" || op == "54") || cpu.pc != start_pc {
            break;
        }
    }
    let mut errs = compare_regs(&cpu, fin);

    for r in fin.get("ram").arr() {
        let a = r.arr()[0].num() as usize;
        let v = r.arr()[1].num() as u8;
        if bus.mem[a] != v {
            errs.push(format!("ram[{a:06x}]: got {:#x} expected {v:#x}", bus.mem[a]));
        }
    }
    let exp = t.get("cycles").arr();
    if exp.len() != bus.log.len() {
        errs.push(format!("cycle count: got {} expected {}", bus.log.len(), exp.len()));
    } else {
        for (i, (e, g)) in exp.iter().zip(&bus.log).enumerate() {
            let e = e.arr();
            let flags = e[2].str().as_bytes();
            let active = flags[0] != b'-' || flags[1] != b'-' || flags[2] != b'-';
            let ok = if !active {
                *g == Cyc::Idle
            } else {
                let addr = e[0].num() as u32;
                let val = match &e[1] {
                    J::Num(n) => Some(*n as u8),
                    _ => None,
                };
                match g {
                    Cyc::Read(a, v) => flags[3] == b'r' && *a == addr && val.is_none_or(|x| x == *v),
                    Cyc::Write(a, v) => flags[3] == b'w' && *a == addr && val == Some(*v),
                    Cyc::Idle => false,
                }
            };
            if !ok {
                errs.push(format!("cycle {i}: got {g:?} expected {:?} {}", e[0], e[2].str()));
                break;
            }
        }
    }
    for w in &bus.log {
        if let Cyc::Write(a, _) = w {
            touched.push(*a as usize & 0xff_ffff);
        }
    }
    for r in fin.get("ram").arr() {
        touched.push(r.arr()[0].num() as usize);
    }
    for a in touched {
        bus.mem[a] = 0;
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("; "))
    }
}

#[test]
fn singlestep_65816() {
    let dir = std::env::var_os("SNES_65816_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/tmp/snes-tests/65816/v1"));
    let Ok(rd) = std::fs::read_dir(&dir) else {
        eprintln!("SKIPPED: {} not found; clone https://github.com/SingleStepTests/65816 into /var/tmp/snes-tests/", dir.display());
        return;
    };
    let mut files: Vec<PathBuf> =
        rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
    files.sort();
    assert!(!files.is_empty(), "no .json files in {}", dir.display());
    let mut bus = TestBus { mem: vec![0; 1 << 24], log: Vec::new() };
    let (mut total, mut failed, mut failed_files) = (0usize, 0usize, 0usize);
    for f in &files {
        let data = std::fs::read(f).unwrap();
        let root = Parser { s: &data, i: 0 }.value();
        let (mut n, mut bad) = (0, 0);
        for t in root.arr() {
            n += 1;
            if let Err(e) = run_case(&mut bus, t) {
                if bad < 2 {
                    eprintln!("FAIL {} {}: {e}", f.file_name().unwrap().to_string_lossy(), t.get("name").str());
                }
                bad += 1;
            }
        }
        total += n;
        failed += bad;
        if bad > 0 {
            failed_files += 1;
            eprintln!("  {}: {bad}/{n} failed", f.file_name().unwrap().to_string_lossy());
        }
    }
    eprintln!("65816 singlestep: {} files, {total} cases, {failed} failed in {failed_files} files", files.len());
    assert_eq!(failed, 0, "{failed} of {total} cases failed");
}
