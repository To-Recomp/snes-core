//! Debugging observers for [`Snes::run_frame_stepped`](crate::Snes::run_frame_stepped): which instructions ran, and what an
//! event-script interpreter in the game executed. Both are fed the CPU after every instruction.
use snes_cpu::Cpu;
use std::collections::BTreeSet;

/// Addresses (`bank << 16 | pc`) of the instructions that executed.
pub struct PcLog {
    next: u32,
    pub seen: BTreeSet<u32>,
}

impl PcLog {
    /// `start`: the CPU before the first instruction of the run.
    pub fn new(start: &Cpu) -> Self {
        PcLog {
            next: addr(start),
            seen: BTreeSet::new(),
        }
    }

    /// Call after each instruction with the CPU as it is then.
    pub fn step(&mut self, cpu: &Cpu) {
        self.seen.insert(self.next);
        self.next = addr(cpu);
    }
}

fn addr(c: &Cpu) -> u32 {
    (c.pbr as u32) << 16 | c.pc as u32
}

/// One command an event-script interpreter ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptEvent {
    pub frame: u64,
    /// Offset of the command byte in the script buffer.
    pub offset: u16,
    pub op: u8,
    /// The bytes the handler consumed (empty when it did not return to the loop: `end` is then `None`).
    pub args: Vec<u8>,
    /// Script offset after the handler returned.
    pub end: Option<u16>,
}

/// Follows a bytecode loop that fetches a command byte, leaves the offset of the byte after it in Y and calls a handler
/// that reads its own arguments from the buffer and returns to the loop with Y behind them.
/// `dispatch`: address of the instruction executed once the command is in the low byte of A (Y = offset after it);
/// `resume`: address the handlers return to; `base`: WRAM offset of script offset 0.
pub struct ScriptTracer {
    dispatch: u32,
    resume: u32,
    base: usize,
    open: Option<ScriptEvent>,
    pub events: Vec<ScriptEvent>,
}

impl ScriptTracer {
    pub fn new(dispatch: u32, resume: u32, base: usize) -> Self {
        ScriptTracer {
            dispatch,
            resume,
            base,
            open: None,
            events: Vec::new(),
        }
    }

    /// Call after each instruction with the frame number, the CPU as it is then and WRAM.
    pub fn step(&mut self, frame: u64, cpu: &Cpu, wram: &[u8]) {
        let at = addr(cpu);
        if at == self.dispatch {
            self.events.extend(self.open.take());
            self.open = Some(ScriptEvent {
                frame,
                offset: cpu.y.wrapping_sub(1),
                op: cpu.a as u8,
                args: Vec::new(),
                end: None,
            });
        } else if at == self.resume {
            if let Some(mut e) = self.open.take() {
                let first = e.offset.wrapping_add(1);
                if cpu.y >= first {
                    e.args = (first..cpu.y)
                        .map(|o| wram[(self.base + o as usize) & 0x1FFFF])
                        .collect();
                }
                e.end = Some(cpu.y);
                self.events.push(e);
            }
        }
    }

    /// The commands still open (a handler that has not returned yet) are added to `events`.
    pub fn finish(&mut self) {
        self.events.extend(self.open.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cpu(pbr: u8, pc: u16, a: u16, y: u16) -> Cpu {
        let mut c = Cpu::new();
        (c.pbr, c.pc, c.a, c.y) = (pbr, pc, a, y);
        c
    }

    #[test]
    fn pc_log_lists_executed_instructions_not_the_next_one() {
        let mut l = PcLog::new(&cpu(0, 0x8000, 0, 0));
        l.step(&cpu(0, 0x8002, 0, 0));
        l.step(&cpu(0xC4, 0x0010, 0, 0));
        l.step(&cpu(0, 0x8002, 0, 0));
        assert_eq!(
            l.seen.into_iter().collect::<Vec<_>>(),
            [0x00_8000, 0x00_8002, 0xC4_0010]
        );
    }

    #[test]
    fn script_tracer_reports_command_arguments_and_the_unreturned_one() {
        let mut w = vec![0u8; 0x20000];
        w[0x100..0x106].copy_from_slice(&[0x0F, 0x00, 0x3A, 0x13, 0x07, 0x99]);
        let mut t = ScriptTracer::new(0xC4_0050, 0xC4_0060, 0x100);
        // command 0F at offset 0, handler takes 2 bytes (Y 1 -> 3)
        t.step(7, &cpu(0xC4, 0x0050, 0x0F, 1), &w);
        t.step(7, &cpu(0xC4, 0x0060, 0, 3), &w);
        // command 13 at offset 3: a handler that never comes back before the next dispatch
        t.step(8, &cpu(0xC4, 0x0050, 0x13, 4), &w);
        t.step(9, &cpu(0xC4, 0x0050, 0x07, 5), &w);
        t.finish();
        assert_eq!(
            t.events,
            [
                ScriptEvent {
                    frame: 7,
                    offset: 0,
                    op: 0x0F,
                    args: vec![0x00, 0x3A],
                    end: Some(3)
                },
                ScriptEvent {
                    frame: 8,
                    offset: 3,
                    op: 0x13,
                    args: vec![],
                    end: None
                },
                ScriptEvent {
                    frame: 9,
                    offset: 4,
                    op: 0x07,
                    args: vec![],
                    end: None
                },
            ]
        );
    }
}
