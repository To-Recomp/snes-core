# snes-core design

A project-agnostic Super Nintendo / Super Famicom engine in Rust, built for static recompilation projects (the 65816 lifter is `crates/snes-lift`, phase 2). No game-specific constant lives here; per-game facts live in the game repository.

## Clean-room rule (binding)

Write from hardware documentation (nesdev wiki `snes.nesdev.org`, Fullsnes by nocash, WDC datasheets, the "65816 Programming Manual") and from your own reasoning. NEVER read, copy or derive from `snesrecomp` (PolyForm Noncommercial) or from the source of other emulators (bsnes/ares, Mesen2, snes9x, ZSNES...). Third-party *test data* (SingleStepTests, test ROMs) may be downloaded into a scratch dir under `/var/tmp` for verification, never committed.

## Crates and contracts

| Crate | Role | Public contract |
|---|---|---|
| `snes-cpu` | 65C816 interpreter, cycle-accurate bus accesses | `trait Bus`, `struct Cpu` (fields match the SingleStepTests/65816 JSON state), `reset`, `step` |
| `snes-spc` | SPC700 + S-DSP + boot ROM | `Spc::{new, cpu_read, cpu_write, run, take_audio}` |
| `snes-ppu` | S-PPU1/2 | `Ppu::{read, write, latch_counters, set_vblank, render_scanline, visible_lines}` |
| `snes` | cartridge mapping (LoROM/HiROM/ExHiROM, SRAM), WRAM, bus, DMA/HDMA, H/V timing, NMI/IRQ, joypads, multiplier/divider, wiring | `Snes::{new, run_frame, fb, set_pad, take_audio, sram, ...}` |
| `snes-frontend` | window (winit+softbuffer), audio (cpal), headless runner, command line (`cli::run`, shared with game players), `snes-run` binary | see below |
| `snes-lift` | static recompiler: discovery from seeds, Rust generation (library for a game's `build.rs`, plus `snes-lift` CLI: `gen`, `harvest`, `stats`) | `generate`, `discover`, `seeds::{parse_seeds, harvest}`; runtime side in `snes::lift` (`CodeProvider`, `BlockEntry`) |

The signatures in the stub crates are the contract between slices; extend them additively, never change an existing signature without updating every user in the workspace.

### Timing model

Master clock 21 477 272 Hz (NTSC). The `Bus` implementation advances a master-clock counter by the cost of every access (6 fast / 8 slow / 12 XSlow, `idle` = 6) and processes scanline events (H/V position, NMI, IRQ, HDMA, DRAM refresh stall, DMA stalls) as the counter crosses them. The SPC700 is run lazily to the same master time (ratio 1 024 000 / 21 477 272). The PPU renders each scanline once, at the start of the line's horizontal blank, from the register state at that moment (HDMA writes happen before it).

### Frame buffer

`snes::Snes::fb()` returns `&[u32]`, `WIDTH` x `HEIGHT` = 256 x 239 XRGB8888, row 0 = scanline 1. When `visible_lines() == 224` only the first 224 rows are meaningful. Audio is stereo interleaved i16 at 32 000 Hz.

## Frontend

`snes-run <rom> [--headless --frames N --script keys.txt --dump-every N --dump-dir D --dump-from N --wav out.wav --save sram --stats --poke F:ADDR:VAL ...]`. Script format: one `frame keys_hex` per line (hold until next line); key bits are the SNES auto-read word (B=0x8000 Y=0x4000 Select=0x2000 Start=0x1000 Up=0x0800 Down=0x0400 Left=0x0200 Right=0x0100 A=0x0080 X=0x0040 L=0x0020 R=0x0010). `--poke FRAME:ADDR:VAL` writes one byte of WRAM (`ADDR` = 17-bit offset) at that frame, to reach game states by cheating (reports must say so). Headless prints `frames=N fb_hash=... audio_hash=...`.

Recompiled code (phase 2, see `docs/adr/0001-lifter.md`): `--interp` ignores it, `--verify N` runs every instruction on a shadow interpreter and compares registers and time after every block and the whole machine every N-th block (headless), `--coverage FILE` writes the executed instruction starts of an interpreter run (`addr e m x` lines, first-seen order) for seed harvesting; `--stats` also prints lifted coverage. `snes-run` itself has no recompiled code; game players (`top-sfc` in the Tales repository) call `snes_frontend::cli::run(name, Some(&provider))`.

## Verification

- CPU: SingleStepTests/65816 JSON (all 256 opcodes x native/emulation x M/X) fetched into `/var/tmp/snes-tests/`, a runner test (`cargo test -p snes-cpu --test singlestep`, skipped with a message when the directory is absent).
- SPC700: SingleStepTests/spc700 likewise. DSP: unit tests from documented behavior (BRR decode, envelope tables, gaussian table, echo).
- PPU: hand-built register/VRAM scenes with expected pixels; visual checks on test ROMs in scratch.
- Machine: DMA/HDMA, timing and mapping unit tests; boot of a retail ROM supplied by the user, never committed.
- Phase 2 (lifter): `snes-lift` unit and end-to-end tests (`cargo test -p snes-lift`: discovery on synthetic ROMs; a synthetic program with loops, 16-bit math, DMA, NMI and IRQ gives identical state interpreted, lifted and lifted+verified); `--verify` and frame-buffer/audio hash equality against `--interp` on retail ROM runs (game repository).

## Process rules

Heavy jobs one at a time, `nice -n 19 ionice -c3`, `cargo ... -j4`, `CARGO_TARGET_DIR` under `/var/tmp`, delete it afterwards. DCO sign-off on every commit (`git commit -s`), Conventional Commits. Commit only the paths you own (`git add <paths>`). No game data, ROMs, dumps or screenshots in git.
