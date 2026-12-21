# 0001: static recompiler for the 65816 (`snes-lift`)

Status: accepted (phase 2)

## Context

Phase 1 delivered a cycle-exact interpreter. Phase 2 adds a lifter whose generated Rust is linked into a game build and must be observably identical to the interpreter: same registers, memory, device state, bus traffic and master clock, including where interrupts land.

## Decisions

**Blocks and keys.** A block is straight-line ROM code that ends at a control transfer, at the length cap (48 instructions), or before WAI/STP/MVN/MVP/BRK/COP/WDM (those run on the interpreter). A block is keyed by the 24-bit address it executes from and the context `(e, m, x)` (`snes::ctx_of`: `CTX_E`, or the 16-bit `CTX_M`/`CTX_X` bits in native mode). Mirrors of the same ROM byte are separate blocks (the fetch cost depends on the address as executed). Code outside ROM (WRAM, SRAM) is never lifted.

**Generated code.** One function per block: `c.exec_lifted::<_, M, X>(bus, addr, opcode, operands)` per instruction, `if b.frame_done { return n }` and `if c.poll(b) { return n | INT }` between instructions. It returns the number of instructions executed. Nothing is emitted but opcodes, operands, addresses and per-page ROM hashes. The source is split in `chunk_NNN.rs` files (400 blocks each) included from `lifted.rs`.

**Binding to the dump.** The provider (`snes::CodeProvider`) lists blocks and `(page, FNV-1a 64)` of the 4 KiB ROM-image pages they were generated from. At install the machine hashes its own ROM pages and keeps only blocks whose first and last byte pages match; a different dump keeps none and runs interpreted. Lookup at run time is one hash probe on `(pbr:pc, ctx)` with no per-lookup hashing.

**Dispatch.** At an instruction boundary the run loop looks up the block for the live `(pbr:pc, ctx)` (not while WAI/STP is active). On a hit it polls interrupts once (`Cpu::poll`) and runs the block; on a miss it does one `Cpu::step`. Indirect jumps, returns into un-lifted code, RAM code and un-seeded code therefore run on the interpreter and re-enter lifted code at the next known block. A block that is interrupted at an inner boundary returns with `INT`; the remainder of that block runs interpreted up to the next block start.

**Frame boundaries.** The interpreter loop stops at the instruction during which the frame ended. Blocks stop at the same instruction (`frame_done` check), otherwise the scripted input and per-frame outputs shift relative to the interpreter. (Found by the hash comparison: audio differed from the interpreter's before this check existed, although `--verify` was green, because verify only follows the lifted run's own decisions.)

**Discovery** (`discover.rs`). Seeds: the cartridge's vectors (reset and emulation vectors in emulation mode; native vectors in all four native M/X combinations, as the interrupted code's widths are unknown) and a seeds file. Flow is followed with E/M/X tracking: REP/SEP, `CLC/SEC; XCE` (carry known only for the instruction right after CLC/SEC), PHP..PLP pairs within a straight run. Anything else that changes the flags (XCE with unknown carry, an unmatched PLP, RTI) ends the block with no continuation. JSR/JSL continuations assume the context survives the call. JMP (abs)/(abs,X)/[abs], JSR (abs,X) and returns have no static target. Nodes are `(address, context)` pairs; blocks are cut at leaders so no instruction is lifted twice in the same context.

**Seeds from traces.** Jump tables and indirect jumps are found by running the game: `--coverage FILE` writes every executed instruction start (`addr e m x`, first-seen order) and `snes-lift harvest` adds, round by round, the heads of runs of executed starts that discovery does not reach. A seeds file is addresses and modes only, so it can be committed; nothing derived from ROM bytes is.

**Verification** (`--verify N`). Deviation from the first plan (clone CPU+machine per checked block): a *shadow machine* cloned once runs every instruction the lifted run executes through the interpreter, in lockstep (`n` steps per block of `n` instructions, plus one for an interrupt taken inside it). After every block the architectural CPU state and the master clock are compared; every N-th block also all memories and devices (`SnesBus::diff`: WRAM, SRAM, PPU state with VRAM/CGRAM/OAM, SPC RAM/DSP/timers/ports, DMA/HDMA, timing, joypads, math unit); at each frame end the frame buffer and audio. The first 20 mismatches are kept with the preceding block addresses and the run fails. Reason: a clone per check costs ~600 KB of copying per block (tens of TB for a game run); the shadow costs one more interpreter run and is stronger, every block is checked, not every N-th. Its weakness is that the shadow follows the lifted run's dispatch decisions, so run-level hash equality against `--interp` stays a required test as well (it catches the frame-boundary class above); a block that runs past the frame end is reported by `--verify` too.

**Coverage** (`--coverage FILE`). Interpreter only. Counts how many executed instructions the provider's blocks would have covered (simulated dispatch) and lists distinct executed starts in first-seen order plus the starts where lookup found nothing (`miss` lines).

## Consequences

- The runtime is in `snes` (`lift.rs`), the generator in `snes-lift`, the CLI shared by `snes-run` and game players in `snes-frontend::cli`.
- `snes-ppu`, `snes-spc`, `snes` derive `Clone`/`PartialEq` additively; the ROM is behind an `Arc`.
- Limits: indirect-jump targets and return points into code never seeded run interpreted (still correct); MVN/MVP/WAI loops are interpreted one step at a time; RAM-resident code is interpreted; the context after an unmatched PLP/RTI is only known at run time.
