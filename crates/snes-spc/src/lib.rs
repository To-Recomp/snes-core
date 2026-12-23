//! SPC700 + S-DSP + boot ROM (see docs/DESIGN.md).

pub mod cpu;
pub mod dsp;
pub mod gauss;
pub mod ipl;
pub mod spcfile;
pub mod timing;

use cpu::{Bus, Cpu};
use dsp::Dsp;
use std::collections::VecDeque;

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
    /// Cycle within the current instruction of the access being performed.
    acc_cycle: u8,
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

    /// Make main-CPU port writes that happened at or before SPC cycle `t` visible.
    fn commit_writes(&mut self, t: u64) {
        while let Some(&(due, p, v)) = self.pending.front() {
            if due > t {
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
    fn timing(&mut self, cycle: u8) {
        self.acc_cycle = cycle;
    }

    fn read(&mut self, addr: u16) -> u8 {
        match addr {
            0xF2 => self.dsp_addr,
            0xF3 => self.dsp.read(self.dsp_addr),
            0xF4..=0xF7 => {
                // the read happens `acc_cycle` cycles into the instruction
                self.commit_writes(self.cyc + self.acc_cycle as u64);
                self.ports_in[(addr - 0xF4) as usize]
            }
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
                self.commit_writes(self.cyc + self.acc_cycle as u64);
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
    /// The sound CPU, DSP, RAM, timers, ports and the time-stamped port writes in flight, for save states
    /// (see `snes-state`). The boot ROM is constant and not part of it.
    pub fn state(&mut self, s: &mut dyn snes_state::Stream) {
        let Spc { cpu, core, budget } = self;
        cpu.state(s);
        let Core {
            ram,
            dsp,
            ctl,
            test,
            dsp_addr,
            ports_in,
            ports_out,
            timers,
            dsp_cycles,
            cyc,
            acc_cycle,
            pending,
            audio,
        } = core;
        s.bytes(&mut ram[..]);
        dsp.state(s);
        s.u8(ctl);
        s.u8(test);
        s.u8(dsp_addr);
        s.bytes(ports_in);
        s.bytes(ports_out);
        for t in timers.iter_mut() {
            let Timer {
                enabled,
                div,
                stage2,
                target,
                out,
            } = t;
            s.bool(enabled);
            s.u32(div);
            s.u8(stage2);
            s.u8(target);
            s.u8(out);
        }
        s.u32(dsp_cycles);
        s.u64(cyc);
        s.u8(acc_cycle);
        let mut n = pending.len();
        s.count(&mut n, 10);
        pending.resize(n, (0, 0, 0));
        for (due, port, v) in pending.iter_mut() {
            s.u64(due);
            s.u8(port);
            s.u8(v);
        }
        s.i16_vec(audio);
        let mut b = *budget as u64;
        s.u64(&mut b);
        *budget = b as i64;
    }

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
                acc_cycle: 0,
                pending: VecDeque::new(),
                audio: Vec::new(),
            },
            budget: 0,
        };
        s.cpu.pc = 0xFFC0;
        s
    }

    /// The console's RESET line: the sound CPU restarts in the boot ROM (control register back to its power-on
    /// value, timers stopped, ports cleared, port writes in flight dropped) and the DSP goes into soft reset
    /// (FLG = $E0: voices off, muted, echo writes off). RAM and the other DSP registers keep their contents.
    pub fn reset(&mut self) {
        let c = &mut self.core;
        c.ctl = 0x80;
        c.test = 0;
        c.dsp_addr = 0;
        c.ports_in = [0; 4];
        c.ports_out = [0; 4];
        c.timers = [Timer::default(); 3];
        c.pending.clear();
        c.dsp.write(dsp::FLG as u8, 0xE0);
        self.cpu = Cpu::new();
        self.cpu.pc = 0xFFC0;
        self.budget = 0;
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

    /// Timer state needed by `spcfile`: `(enabled, target)` of timer `i`.
    pub(crate) fn timer_cfg(&self, i: usize) -> (bool, u8) {
        (self.core.timers[i].enabled, self.core.timers[i].target)
    }

    /// Set the registers a `.spc` file carries: control ($F1), DSP address ($F2), timer targets ($FA-$FC) and the
    /// CPU-to-SPC ports; timers start counting from zero.
    pub(crate) fn load_io(&mut self, ctl: u8, dsp_addr: u8, targets: [u8; 3], ports_in: [u8; 4]) {
        self.core.ctl = ctl;
        self.core.dsp_addr = dsp_addr;
        self.core.ports_in = ports_in;
        for (i, t) in self.core.timers.iter_mut().enumerate() {
            *t = Timer {
                enabled: ctl & (1 << i) != 0,
                target: targets[i],
                ..Timer::default()
            };
        }
    }

    pub(crate) fn ctl(&self) -> u8 {
        self.core.ctl
    }
    pub(crate) fn dsp_addr(&self) -> u8 {
        self.core.dsp_addr
    }
    pub(crate) fn ports_in(&self) -> [u8; 4] {
        self.core.ports_in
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
    /// Main-CPU port write at the main CPU's current time. The SPC is run lazily (it has
    /// executed whole instructions up to `cyc`, `budget` more cycles are owed), so the write is
    /// time-stamped `cyc + budget` and becomes visible to an SPC port read only if that read
    /// happens at or after it, at the cycle within its instruction where it really occurs.
    pub fn cpu_write(&mut self, port: u8, v: u8) {
        self.cpu_write_in(port, v, 0);
    }
    /// As `cpu_write`, becoming visible `delay` SPC cycles later (for a machine that lets the
    /// SPC lag by more than the instruction in flight).
    pub fn cpu_write_in(&mut self, port: u8, v: u8, delay: u64) {
        let due = (self.core.cyc as i64 + self.budget).max(0) as u64 + delay;
        let at = self
            .core
            .pending
            .iter()
            .rposition(|p| p.0 <= due)
            .map_or(0, |i| i + 1);
        self.core.pending.insert(at, (due, port & 3, v));
    }

    fn next_cost(&self) -> i64 {
        let pc = self.cpu.pc;
        let op = if self.core.ipl_visible(pc) {
            ipl::IPL[(pc - 0xFFC0) as usize]
        } else {
            self.core.ram[pc as usize]
        };
        cpu::base_cycles(op) as i64
    }

    /// Execute one instruction (timers and DSP advance by its cycle count); returns the cycles.
    pub fn step(&mut self) -> u32 {
        let t = self.core.cyc;
        self.core.commit_writes(t);
        let c = self.cpu.step(&mut self.core);
        self.core.tick(c);
        c
    }

    /// Run the SPC700 for `cycles` of its 1.024 MHz clock (the DSP produces one stereo sample per 32 cycles).
    pub fn run(&mut self, cycles: u32) {
        self.budget += cycles as i64;
        // An instruction's bus accesses (port reads/acks) happen near its end, so it is
        // executed only once its whole duration fits before the requested time: effects are
        // then never visible to the main CPU earlier than on hardware.
        loop {
            let need = if self.cpu.halted { 3 } else { self.next_cost() };
            if self.budget < need {
                break;
            }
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
