//! SPC700 + S-DSP + boot ROM (see docs/DESIGN.md).

pub mod cpu;
pub mod dsp;
pub mod gauss;
pub mod ipl;

use cpu::{Bus, Cpu};
use std::collections::VecDeque;
use dsp::Dsp;

pub const SAMPLE_RATE: u32 = 32_000;
/// SPC cycles per DSP output sample.
pub const CYCLES_PER_SAMPLE: u32 = 32;

#[derive(Clone, Copy, Default, PartialEq)]
struct Timer {
    enabled: bool,
    /// Stage 1: free-running divider (128 or 16 cycles).
    div: u32,
    /// Stage 2: counts divider ticks until it matches `target`.
    stage2: u8,
    target: u8,
    /// Stage 3: 4-bit output counter read at $FD-$FF.
    out: u8,
}

/// Everything the SPC700 can address: RAM, I/O registers, timers, the DSP.
#[derive(Clone, PartialEq)]
pub struct Core {
    pub ram: Box<[u8; 65536]>,
    pub dsp: Dsp,
    ctl: u8,
    test: u8,
    dsp_addr: u8,
    /// Main CPU -> SPC ports (read by the SPC at $F4-$F7).
    pub ports_in: [u8; 4],
    /// SPC -> main CPU ports (written by the SPC at $F4-$F7).
    pub ports_out: [u8; 4],
    timers: [Timer; 3],
    dsp_cycles: u32,
    /// Total SPC cycles executed since power-on.
    cyc: u64,
    /// Main-CPU port writes not yet visible to the SPC: (due cycle, port, value).
    pending: VecDeque<(u64, u8, u8)>,
    audio: Vec<i16>,
}

impl Core {
    fn tick(&mut self, cycles: u32) {
        self.cyc += cycles as u64;
        for (i, t) in self.timers.iter_mut().enumerate() {
            let period = if i == 2 { 16 } else { 128 };
            t.div += cycles;
            while t.div >= period {
                t.div -= period;
                if t.enabled {
                    t.stage2 = t.stage2.wrapping_add(1);
                    if t.stage2 == t.target {
                        t.stage2 = 0;
                        t.out = (t.out + 1) & 15;
                    }
                }
            }
        }
        self.dsp_cycles += cycles;
        while self.dsp_cycles >= CYCLES_PER_SAMPLE {
            self.dsp_cycles -= CYCLES_PER_SAMPLE;
            let (l, r) = self.dsp.sample(&mut self.ram);
            self.audio.push(l);
            self.audio.push(r);
        }
    }

    fn apply_due_writes(&mut self) {
        while let Some(&(due, p, v)) = self.pending.front() {
            if due > self.cyc {
                break;
            }
            self.pending.pop_front();
            self.ports_in[p as usize] = v;
        }
    }

    fn ipl_visible(&self, addr: u16) -> bool {
        addr >= 0xFFC0 && self.ctl & 0x80 != 0
    }
}

impl Bus for Core {
    fn read(&mut self, addr: u16) -> u8 {
        match addr {
            0xF2 => self.dsp_addr,
            0xF3 => self.dsp.read(self.dsp_addr),
            0xF4..=0xF7 => self.ports_in[(addr - 0xF4) as usize],
            0xFD..=0xFF => {
                let t = &mut self.timers[(addr - 0xFD) as usize];
                std::mem::take(&mut t.out)
            }
            0xF0 | 0xF1 | 0xFA..=0xFC => 0,
            _ if self.ipl_visible(addr) => ipl::IPL[(addr - 0xFFC0) as usize],
            _ => self.ram[addr as usize],
        }
    }

    fn write(&mut self, addr: u16, v: u8) {
        self.ram[addr as usize] = v;
        match addr {
            0xF0 => self.test = v,
            0xF1 => {
                for (i, t) in self.timers.iter_mut().enumerate() {
                    let on = v & (1 << i) != 0;
                    if on && !t.enabled {
                        t.stage2 = 0;
                        t.out = 0;
                    }
                    t.enabled = on;
                }
                if v & 0x10 != 0 {
                    self.ports_in[0] = 0;
                    self.ports_in[1] = 0;
                }
                if v & 0x20 != 0 {
                    self.ports_in[2] = 0;
                    self.ports_in[3] = 0;
                }
                self.ctl = v;
            }
            0xF2 => self.dsp_addr = v,
            0xF3 => self.dsp.write(self.dsp_addr, v),
            0xF4..=0xF7 => self.ports_out[(addr - 0xF4) as usize] = v,
            0xFA..=0xFC => self.timers[(addr - 0xFA) as usize].target = v,
            _ => {}
        }
    }
}

#[derive(Clone)]
pub struct Spc {
    pub cpu: Cpu,
    pub core: Core,
    /// Cycles owed to `run` (negative after overshooting an instruction).
    budget: i64,
}

impl Spc {
    /// Power-on with the (own, clean-room) boot ROM mapped at $FFC0.
    pub fn new() -> Self {
        let mut s = Spc {
            cpu: Cpu::new(),
            core: Core {
                ram: Box::new([0; 65536]),
                dsp: Dsp::new(),
                ctl: 0x80,
                test: 0,
                dsp_addr: 0,
                ports_in: [0; 4],
                ports_out: [0; 4],
                timers: [Timer::default(); 3],
                dsp_cycles: 0,
                cyc: 0,
                pending: VecDeque::new(),
                audio: Vec::new(),
            },
            budget: 0,
        };
        s.cpu.pc = 0xFFC0;
        s
    }

    /// Test helper: power-on with `ram` preloaded (the boot ROM stays mapped).
    pub fn new_with_ram(ram: &[u8]) -> Self {
        let mut s = Self::new();
        let n = ram.len().min(65536);
        s.core.ram[..n].copy_from_slice(&ram[..n]);
        s
    }

    /// Test helper: start executing at `pc` with the boot ROM unmapped.
    pub fn start_at(&mut self, pc: u16) {
        self.core.ctl &= 0x7F;
        self.cpu.pc = pc;
    }

    pub fn ram(&self) -> &[u8; 65536] {
        &self.core.ram
    }
    pub fn ram_mut(&mut self) -> &mut [u8; 65536] {
        &mut self.core.ram
    }
    pub fn dsp(&self) -> &Dsp {
        &self.core.dsp
    }
    pub fn dsp_mut(&mut self) -> &mut Dsp {
        &mut self.core.dsp
    }

    /// Main-CPU side of the four I/O ports ($2140-$2143 map to ports 0..3).
    pub fn cpu_read(&mut self, port: u8) -> u8 {
        self.core.ports_out[(port & 3) as usize]
    }
    /// Immediate write: visible to the SPC at its current clock. Only correct when the SPC
    /// has been run exactly up to the main CPU's time; with a lagging SPC use `cpu_write_in`.
    pub fn cpu_write(&mut self, port: u8, v: u8) {
        // an immediate write must not be overtaken by an older queued one
        self.core.pending.retain(|&(_, p, _)| p != port & 3);
        self.core.ports_in[(port & 3) as usize] = v;
    }
    /// Write that becomes visible `delay` SPC cycles after the SPC's current clock. A machine
    /// that lets the SPC lag the main CPU by `d` cycles passes `d` so the write is not applied
    /// in the SPC's past (an early-visible write can clobber a byte the SPC was about to read:
    /// the real driver acks before it has read all of its command ports). Writes are applied
    /// in call order, at instruction boundaries.
    pub fn cpu_write_in(&mut self, port: u8, v: u8, delay: u64) {
        let due = self.core.cyc + delay;
        self.core.pending.push_back((due, port & 3, v));
    }

    /// Execute one instruction (timers and DSP advance by its cycle count); returns the cycles.
    pub fn step(&mut self) -> u32 {
        self.core.apply_due_writes();
        let c = self.cpu.step(&mut self.core);
        self.core.tick(c);
        c
    }

    /// Run the SPC700 for `cycles` of its 1.024 MHz clock (the DSP produces one stereo sample per 32 cycles).
    pub fn run(&mut self, cycles: u32) {
        self.budget += cycles as i64;
        while self.budget > 0 {
            self.budget -= self.step() as i64;
        }
    }

    /// Append the stereo (L, R interleaved) 32 kHz samples produced since the last call.
    pub fn take_audio(&mut self, out: &mut Vec<i16>) {
        out.append(&mut self.core.audio);
    }
}

impl Default for Spc {
    fn default() -> Self {
        Self::new()
    }
}
