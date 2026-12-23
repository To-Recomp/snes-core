//! Interpreter micro-benchmark: `cargo test -p snes-cpu --release --test bench -- --ignored --nocapture`.

use snes_cpu::{Bus, Cpu};
use std::time::Instant;

struct B {
    mem: Vec<u8>,
    n: u64,
}
impl Bus for B {
    #[inline]
    fn read(&mut self, a: u32) -> u8 {
        self.n += 1;
        self.mem[(a & 0xffff) as usize]
    }
    #[inline]
    fn write(&mut self, a: u32, v: u8) {
        self.n += 1;
        self.mem[(a & 0xffff) as usize] = v;
    }
    #[inline]
    fn idle(&mut self) {
        self.n += 1;
    }
    #[inline]
    fn poll_nmi(&mut self) -> bool {
        false
    }
    #[inline]
    fn irq_line(&mut self) -> bool {
        false
    }
}

#[test]
#[ignore]
fn interpreter_speed() {
    let prog: [u8; 18] = [
        0xbd, 0x00, 0x20, 0x18, 0x69, 0x01, 0x9d, 0x00, 0x30, 0xe6, 0x10, 0x0a, 0xe8, 0xd0, 0xf1,
        0x4c, 0x00, 0x80,
    ];
    for (name, e) in [("emulation", true), ("native8", false)] {
        let mut best = f64::MAX;
        for _ in 0..5 {
            let mut b = B {
                mem: vec![0; 0x10000],
                n: 0,
            };
            b.mem[0x8000..0x8012].copy_from_slice(&prog);
            let mut c = Cpu::new();
            c.e = e;
            c.p = 0x30;
            c.pc = 0x8000;
            c.s = 0x1ff;
            let steps = 20_000_000u64;
            let t = Instant::now();
            for _ in 0..steps {
                c.step(&mut b);
            }
            let dt = t.elapsed().as_secs_f64();
            std::hint::black_box((&c, b.n));
            best = best.min(dt);
        }
        eprintln!("{name}: {:.1} M steps/s", 20.0 / best);
    }
}
