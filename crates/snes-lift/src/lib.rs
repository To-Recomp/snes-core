//! Static recompiler for the 65C816: discovers code in a SNES ROM and emits Rust blocks that call
//! `snes_cpu::Cpu::exec_lifted` instruction by instruction (see docs/adr/0001-lifter.md).

pub mod codegen;
pub mod decode;
pub mod discover;
pub mod gen;
pub mod seeds;

pub use discover::{discover, Block, Discovery, Insn, Seed};
pub use gen::{generate, Options, Report};
