//! Rust source for lifted blocks.

use crate::discover::Block;
use std::fmt::Write;

/// File header of every chunk: the names the block functions use.
pub const CHUNK_HEADER: &str = "use snes::{Cpu, SnesBus, INT};\n\n";

pub fn fn_name(b: &Block) -> String {
    format!("b{:06x}_{}", b.addr, b.ctx)
}

/// One block function: executes each instruction through `exec_lifted`, polling interrupts between them.
/// Returns the instruction count (| `INT` when an interrupt was taken at an inner boundary). Stops after the
/// instruction in which the frame ended, like the interpreter loop (frame boundaries must fall on the same
/// instruction, or input and output timing would differ).
pub fn emit_block(out: &mut String, b: &Block) {
    let _ = writeln!(
        out,
        "pub fn {}(c: &mut Cpu, b: &mut SnesBus) -> u32 {{",
        fn_name(b)
    );
    let n = b.insns.len();
    for (i, ins) in b.insns.iter().enumerate() {
        let _ = writeln!(
            out,
            "    c.exec_lifted::<_, {}, {}>(b, {:#08x}, {:#04x}, [{:#04x}, {:#04x}, {:#04x}]);",
            ins.m(),
            ins.x(),
            ins.addr,
            ins.op,
            ins.operands[0],
            ins.operands[1],
            ins.operands[2]
        );
        if i + 1 < n {
            let _ = writeln!(out, "    if b.frame_done {{ return {}; }}", i + 1);
            let _ = writeln!(out, "    if c.poll(b) {{ return {} | INT; }}", i + 1);
        }
    }
    let _ = writeln!(out, "    {n}\n}}\n");
}
