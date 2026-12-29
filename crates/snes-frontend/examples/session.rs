//! Interactive play session (interpreter): keeps one machine alive and executes commands read from stdin, one per line, so
//! a game can be driven step by step (taps, pokes, WRAM inspection, screenshots, in-memory checkpoints) without replaying
//! from power-on. Every frame and poke is recorded, `replay FILE` writes them as a `--script` plus `--poke` arguments
//! that reproduce the run in `snes-run`/`top-sfc` (also lifted or `--verify`). Cheating aid: say which states were
//! reached by `poke`.
//!
//! session ROM [--lock FILE] [--sram FILE]   with --lock, run/seq take an exclusive flock on FILE, kept until 10 min without input;
//!                         --sram starts with that battery RAM
//!
//! run N [HEX]            run N frames, optionally setting the held keys first
//! seq TOKEN...           TOKEN = KEY[+KEY...][.FRAMES] (KEY: A B X Y L R START SELECT UP DOWN LEFT RIGHT, `-` = none; default 4 frames)
//! poke ADDR VAL...       write WRAM bytes (hex; 17-bit offset or $7E0000..)       peek ADDR [LEN]    show WRAM
//! find HEX...            WRAM offsets of a byte string                              snap NAME / diff NAME   WRAM changes since a snapshot
//! mark NAME / back NAME  in-memory checkpoint of the whole machine and its log
//! break N ADDR          run up to N frames, stopping before the instruction at ADDR executes (mid-frame); poke, then `run` goes on
//! call ADDR [a=H] [x=H] [y=H] [d=H] [b=H] [p=H]   run the game's own subroutine at ADDR (JSL/RTL convention, stops at its RTL) between
//!                        frames with the given registers, then restore the CPU: lets a cheat use the game's code (add a party member...)
//! callrts ADDR [a=H] ...  same for a routine that ends with RTS (JSR convention; runs in the bank of ADDR)
//! probe ADDR [a=H] ...   like `call` (probert: like `callrts`) but on a throwaway copy of the machine: the session's machine is not
//! probert ADDR [a=H] ...  touched. For asking the game's parsers about data (a wrong entry point runs wild, I/O reads have side effects)
//! pcs N [BANK]           run N frames stepping instruction by instruction, list the addresses of the instructions that executed
//! scripttrace N [DISPATCH RESUME BASE]   run N frames, list every command the game's event-script interpreter ran: frame, script
//!                        offset, opcode, argument bytes, offset after (Tales of Phantasia: $C4:0050, $C4:0060, $7E:BFA0 by default)
//! savestate FILE / loadstate FILE   save state file (scratch; also read by `snes-run --load-state`)
//! watch N ADDR [LEN]     run N frames stepping instruction by instruction, report the PCs after which WRAM bytes changed
//! regwatch N             run N frames stepping instruction by instruction, report each new MOSAIC/SETINI/BG mode value (frame, PC after
//!                        which it appeared), i.e. writes by the CPU and by HDMA, also those undone before the frame ends
//! readers N ADDR [LEN]   same, report the PCs of the instructions that read WRAM bytes in the range (first read per PC and byte)
//! png FILE               screenshot                                                 wav FILE / wavstop   record audio
//! seen                  distinct display setups seen at frame ends, with first frame
//! ppu                    display register summary                                   hash   frame/audio hashes so far
//! load FILE FRAME        run the script FILE up to FRAME     oam   visible sprites
//! replay FILE            write script and poke list                                 sram FILE   write battery RAM
//! reset                  soft reset (RESET button): ROM, SRAM and WRAM kept
//! power                  power cycle: a new machine with the same ROM and the battery RAM as it is now (WRAM and the frame count start over)
//! release               give up the lock now
//! quit
use snes::key;
use snes_frontend::headless::{wav_bytes, write_png, write_png_sized};
use snes_frontend::Script;
use std::collections::HashMap;
use std::fs::File;
use std::io::BufRead;
use std::path::PathBuf;

struct Sess {
    s: snes::Snes,
    rom: Vec<u8>,
    f: u64,
    keys: u16,
    script: Vec<(u64, u16)>,
    pokes: Vec<(u64, usize, u8)>,
    marks: HashMap<String, (snes::Snes, u64, u16, usize, usize)>,
    snaps: HashMap<String, Vec<u8>>,
    wav: Option<(PathBuf, Vec<i16>)>,
    buf: Vec<i16>,
    /// Distinct display setups (BG mode, SETINI, layers, windows, color math, mosaic) seen at the end of a frame, with the first frame.
    seen: std::collections::BTreeMap<String, u64>,
}

fn parse_hex(t: &str) -> Result<usize, String> {
    usize::from_str_radix(t.trim_start_matches("0x").trim_start_matches('$'), 16)
        .map_err(|_| format!("bad hex '{t}'"))
}

fn addr(t: &str) -> Result<usize, String> {
    let a = parse_hex(t)?;
    Ok(if (0x7E_0000..=0x7F_FFFF).contains(&a) {
        a - 0x7E_0000
    } else {
        a
    })
}

fn key_of(n: &str) -> Result<u16, String> {
    Ok(match n.to_ascii_uppercase().as_str() {
        "A" => key::A,
        "B" => key::B,
        "X" => key::X,
        "Y" => key::Y,
        "L" => key::L,
        "R" => key::R,
        "START" => key::START,
        "SELECT" => key::SELECT,
        "UP" => key::UP,
        "DOWN" => key::DOWN,
        "LEFT" => key::LEFT,
        "RIGHT" => key::RIGHT,
        "-" | "NONE" => 0,
        h => return Err(format!("unknown key '{h}'")),
    })
}

impl Sess {
    fn set_keys(&mut self, k: u16) {
        if k != self.keys || self.script.is_empty() {
            self.keys = k;
            self.script.push((self.f + 1, k));
        }
    }

    fn frames(&mut self, n: u64) {
        for _ in 0..n {
            self.f += 1;
            self.s.set_pad(0, self.keys);
            self.s.run_frame();
            let r = self.s.bus.ppu.debug_regs();
            let sig: String = r
                .split(' ')
                .filter(|t| {
                    ![
                        "inidisp", "hofs", "vofs", "wh=", "wh", "bgsc", "nba", "m7sel",
                    ]
                    .iter()
                    .any(|p| t.starts_with(p))
                        && !t.contains(']')
                })
                .collect::<Vec<_>>()
                .join(" ");
            if !self.seen.contains_key(&sig) {
                self.seen.insert(sig, self.f);
            }
            self.buf.clear();
            self.s.take_audio(&mut self.buf);
            if let Some((_, w)) = self.wav.as_mut() {
                w.extend_from_slice(&self.buf);
            }
        }
    }

    fn exec(&mut self, line: &str) -> Result<String, String> {
        let t: Vec<&str> = line.split_whitespace().collect();
        let Some(&cmd) = t.first() else {
            return Ok(String::new());
        };
        let a = &t[1..];
        let need = |n: usize| {
            if a.len() >= n {
                Ok(())
            } else {
                Err(format!("{cmd}: needs {n} argument(s)"))
            }
        };
        match cmd {
            "run" => {
                need(1)?;
                if let Some(h) = a.get(1) {
                    self.set_keys(parse_hex(h)? as u16);
                }
                self.frames(a[0].parse().map_err(|_| "bad N")?);
            }
            "seq" => {
                for tok in a {
                    let (ks, n) = match tok.split_once('.') {
                        Some((k, n)) => (k, n.parse::<u64>().map_err(|_| "bad frames")?),
                        None => (*tok, 4),
                    };
                    let mut m = 0;
                    for k in ks.split('+') {
                        m |= key_of(k)?;
                    }
                    self.set_keys(m);
                    self.frames(n);
                }
            }
            "reset" => self.s.reset(),
            "power" => {
                let sram = self.s.sram().to_vec();
                self.s = snes::Snes::new(self.rom.clone(), Some(&sram))?;
                self.f = 0;
                self.keys = 0;
                self.script.clear();
                self.pokes.clear();
            }
            "poke" => {
                need(2)?;
                let base = addr(a[0])?;
                for (i, v) in a[1..].iter().enumerate() {
                    let v = parse_hex(v)? as u8;
                    self.s.poke_wram(base + i, v);
                    self.pokes.push((self.f + 1, (base + i) & 0x1FFFF, v));
                }
            }
            "peek" => {
                need(1)?;
                let base = addr(a[0])?;
                let len = a
                    .get(1)
                    .map(|l| l.parse::<usize>().unwrap_or(16))
                    .unwrap_or(16);
                let mut o = String::new();
                for r in (0..len).step_by(16) {
                    o += &format!("{:05x}:", base + r);
                    for i in r..(r + 16).min(len) {
                        o += &format!(" {:02x}", self.s.peek_wram(base + i));
                    }
                    o += "\n";
                }
                return Ok(o);
            }
            "find" => {
                need(1)?;
                let pat: Vec<u8> = a
                    .iter()
                    .map(|h| parse_hex(h).map(|v| v as u8))
                    .collect::<Result<_, _>>()?;
                let w: Vec<u8> = (0..0x20000).map(|i| self.s.peek_wram(i)).collect();
                let hits: Vec<String> = w
                    .windows(pat.len())
                    .enumerate()
                    .filter(|(_, x)| *x == &pat[..])
                    .map(|(i, _)| format!("{i:05x}"))
                    .take(200)
                    .collect();
                return Ok(hits.join(" ") + "\n");
            }
            "watch" => {
                // watch FRAMES ADDR [LEN]: report the instruction after which a WRAM byte in the range changed
                need(2)?;
                let (n, base) = (a[0].parse::<u64>().map_err(|_| "bad N")?, addr(a[1])?);
                let len = a.get(2).and_then(|l| l.parse::<usize>().ok()).unwrap_or(1);
                let mut o = String::new();
                for _ in 0..n {
                    self.f += 1;
                    self.s.set_pad(0, self.keys);
                    let mut prev: Vec<u8> = (0..len).map(|i| self.s.peek_wram(base + i)).collect();
                    let f = self.f;
                    let mut ev = Vec::new();
                    self.s.run_frame_stepped(|c, b| {
                        for (i, p) in prev.iter_mut().enumerate().take(len) {
                            let v = b.wram[(base + i) & 0x1FFFF];
                            if v != *p {
                                ev.push(format!(
                                    "f{f} {:05x}:{:02x}>{v:02x} after pc={:02x}:{:04x} a={:04x} x={:04x} y={:04x}\n",
                                    base + i, *p, c.pbr, c.pc, c.a, c.x, c.y
                                ));
                                *p = v;
                            }
                        }
                    });
                    o += &ev.join("");
                    self.buf.clear();
                    self.s.take_audio(&mut self.buf);
                }
                return Ok(o);
            }
            "regwatch" => {
                need(1)?;
                let n = a[0].parse::<u64>().map_err(|_| "bad N")?;
                let mut seen = std::collections::BTreeMap::new();
                let mut o = String::new();
                for _ in 0..n {
                    self.f += 1;
                    self.s.set_pad(0, self.keys);
                    let (f, mut last) = (self.f, None);
                    self.s.run_frame_stepped(|c, b| {
                        let now = (b.ppu.mosaic(), b.ppu.setini());
                        if last != Some(now) {
                            last = Some(now);
                            seen.entry(now).or_insert((f, c.pbr, c.pc));
                        }
                    });
                    self.buf.clear();
                    self.s.take_audio(&mut self.buf);
                }
                for ((m, i), (f, b, pc)) in seen {
                    o += &format!("mosaic={m:02x} setini={i:02x}: first in frame {f}, after {b:02x}:{pc:04x}\n");
                }
                return Ok(o);
            }
            "readers" => {
                // readers FRAMES ADDR [LEN]: the instructions that read a WRAM byte in the range (CPU reads; WRAM-port DMA excluded)
                need(2)?;
                let (n, base) = (a[0].parse::<u64>().map_err(|_| "bad N")?, addr(a[1])?);
                let len = a.get(2).and_then(|l| l.parse::<usize>().ok()).unwrap_or(1);
                let mut seen = std::collections::BTreeSet::new();
                self.s.enable_wram_read_log();
                for _ in 0..n {
                    self.f += 1;
                    self.s.set_pad(0, self.keys);
                    let c = self.s.cpu_state();
                    let mut prev = (c.pbr, c.pc);
                    self.s.run_frame_stepped(|c, b| {
                        if let Some(log) = b.wram_reads.as_deref_mut() {
                            for i in 0..len {
                                let o = (base + i) & 0x1FFFF;
                                if std::mem::take(&mut log[o]) {
                                    seen.insert((prev.0, prev.1, o));
                                }
                            }
                        }
                        prev = (c.pbr, c.pc);
                    });
                    self.buf.clear();
                    self.s.take_audio(&mut self.buf);
                }
                self.s.bus.wram_reads = None;
                let mut by_pc: std::collections::BTreeMap<(u8, u16), Vec<usize>> =
                    Default::default();
                for (b, pc, o) in seen {
                    by_pc.entry((b, pc)).or_default().push(o);
                }
                return Ok(by_pc
                    .iter()
                    .map(|((b, pc), os)| {
                        let first = os
                            .iter()
                            .take(6)
                            .map(|o| format!("{o:05x}"))
                            .collect::<Vec<_>>()
                            .join(",");
                        format!(
                            "{b:02x}:{pc:04x} reads {} byte(s): {first}{}\n",
                            os.len(),
                            if os.len() > 6 { ",.." } else { "" }
                        )
                    })
                    .collect());
            }
            "break" => {
                need(2)?;
                let n = a[0].parse::<u64>().map_err(|_| "bad N")?;
                let t = parse_hex(a[1])?;
                let (bank, pc) = ((t >> 16) as u8, t as u16);
                for _ in 0..n {
                    self.f += 1;
                    self.s.set_pad(0, self.keys);
                    let stopped = self.s.run_frame_until(|c| c.pbr == bank && c.pc == pc);
                    if stopped {
                        return Ok(format!("stopped at {t:06x} in frame {}\n", self.f));
                    }
                    self.buf.clear();
                    self.s.take_audio(&mut self.buf);
                }
                return Err(format!("{t:06x} not reached in {n} frames"));
            }
            "call" | "callrts" | "probe" | "probert" => {
                need(1)?;
                let target = parse_hex(a[0])? as u32;
                let mut set = Vec::new();
                for kv in &a[1..] {
                    let (k, v) = kv.split_once('=').ok_or("reg=HEX")?;
                    if !matches!(k, "a" | "x" | "y" | "d" | "p" | "b") {
                        return Err(format!("{cmd}: unknown register {k}"));
                    }
                    set.push((k.to_string(), parse_hex(v)? as u16));
                }
                let regs = |c: &mut snes::Cpu| {
                    for (k, v) in &set {
                        match k.as_str() {
                            "a" => c.a = *v,
                            "x" => c.x = *v,
                            "y" => c.y = *v,
                            "d" => c.d = *v,
                            "b" => c.dbr = *v as u8,
                            _ => c.p = *v as u8,
                        }
                    }
                };
                let max = 20_000_000;
                let (n, end) = match cmd {
                    "call" => self.s.call_long(target, regs, max),
                    "callrts" => self.s.call_rts(target, regs, max),
                    "probe" => self.s.probe_long(target, regs, max),
                    _ => self.s.probe_rts(target, regs, max),
                }?;
                return Ok(format!(
                    "returned after {n} instructions, a={:04x} x={:04x} y={:04x} carry={}\n",
                    end.a,
                    end.x,
                    end.y,
                    end.p & 1
                ));
            }
            "pcs" => {
                // pcs FRAMES [BANK]: addresses of the instructions that executed (all, or those in one bank)
                need(1)?;
                let n = a[0].parse::<u64>().map_err(|_| "bad N")?;
                let bank = a.get(1).map(|b| parse_hex(b)).transpose()?;
                let mut log = snes::trace::PcLog::new(self.s.cpu_state());
                for _ in 0..n {
                    self.f += 1;
                    self.s.set_pad(0, self.keys);
                    self.s.run_frame_stepped(|c, _| log.step(c));
                    self.buf.clear();
                    self.s.take_audio(&mut self.buf);
                }
                let all: Vec<String> = log
                    .seen
                    .iter()
                    .filter(|&&p| bank.is_none_or(|b| (p >> 16) as usize == b))
                    .map(|p| format!("{:02x}:{:04x}", p >> 16, p & 0xFFFF))
                    .collect();
                return Ok(format!(
                    "{} instruction addresses\n{}\n",
                    all.len(),
                    all.join(" ")
                ));
            }
            "scripttrace" => {
                // scripttrace FRAMES [DISPATCH RESUME BASE]: the commands the event-script interpreter ran (Tales of Phantasia
                // by default: dispatch $C4:0050, handlers return to $C4:0060, script buffer at $7E:BFA0)
                need(1)?;
                let n = a[0].parse::<u64>().map_err(|_| "bad N")?;
                let (d, r, b) = if a.len() >= 4 {
                    (parse_hex(a[1])?, parse_hex(a[2])?, addr(a[3])?)
                } else {
                    (0xC4_0050, 0xC4_0060, 0xBFA0)
                };
                let mut tr = snes::trace::ScriptTracer::new(d as u32, r as u32, b);
                for _ in 0..n {
                    self.f += 1;
                    self.s.set_pad(0, self.keys);
                    let f = self.f;
                    self.s.run_frame_stepped(|c, bus| tr.step(f, c, &bus.wram));
                    self.buf.clear();
                    self.s.take_audio(&mut self.buf);
                }
                tr.finish();
                let mut o = String::new();
                for e in &tr.events {
                    let args: Vec<String> = e.args.iter().map(|x| format!("{x:02x}")).collect();
                    o += &format!(
                        "f{} @{:04x} op {:02x} [{}]{}\n",
                        e.frame,
                        e.offset,
                        e.op,
                        args.join(" "),
                        e.end
                            .map_or(" (not returned)".to_string(), |y| format!(" -> {y:04x}"))
                    );
                }
                return Ok(o);
            }
            "savestate" => {
                need(1)?;
                std::fs::write(a[0], self.s.save_state()).map_err(|e| e.to_string())?;
            }
            "loadstate" => {
                need(1)?;
                let d = std::fs::read(a[0]).map_err(|e| e.to_string())?;
                self.s.load_state(&d)?;
            }
            "dump" => {
                need(1)?;
                let w: Vec<u8> = (0..0x20000).map(|i| self.s.peek_wram(i)).collect();
                std::fs::write(a[0], w).map_err(|e| e.to_string())?;
            }
            "snap" => {
                need(1)?;
                self.snaps.insert(
                    a[0].into(),
                    (0..0x20000).map(|i| self.s.peek_wram(i)).collect(),
                );
            }
            "diff" => {
                need(1)?;
                let old = self.snaps.get(a[0]).ok_or("no such snapshot")?;
                let mut o = String::new();
                let mut n = 0;
                for (i, &ov) in old.iter().enumerate().take(0x20000) {
                    let v = self.s.peek_wram(i);
                    if v != ov {
                        n += 1;
                        if n <= 400 {
                            o += &format!("{i:05x}:{:02x}>{v:02x} ", ov);
                        }
                    }
                }
                return Ok(format!("{n} bytes changed\n{o}\n"));
            }
            "mark" => {
                need(1)?;
                self.marks.insert(
                    a[0].into(),
                    (
                        self.s.fork(),
                        self.f,
                        self.keys,
                        self.script.len(),
                        self.pokes.len(),
                    ),
                );
            }
            "back" => {
                need(1)?;
                let (m, f, k, sl, pl) = self.marks.get(a[0]).ok_or("no such mark")?;
                self.s = m.fork();
                self.f = *f;
                self.keys = *k;
                self.script.truncate(*sl);
                self.pokes.truncate(*pl);
            }
            "png" => {
                need(1)?;
                write_png(
                    std::path::Path::new(a[0]),
                    self.s.fb(),
                    self.s.visible_lines(),
                )?;
            }
            "wav" => {
                need(1)?;
                self.wav = Some((a[0].into(), Vec::new()));
            }
            "wavstop" => {
                if let Some((p, w)) = self.wav.take() {
                    std::fs::write(&p, wav_bytes(&w)).map_err(|e| e.to_string())?;
                    return Ok(format!("{} samples", w.len() / 2));
                }
            }
            "load" => {
                need(2)?;
                let mut sc =
                    Script::parse(&std::fs::read_to_string(a[0]).map_err(|e| e.to_string())?)?;
                let until: u64 = a[1].parse().map_err(|_| "bad frame")?;
                while self.f < until {
                    let k = sc.keys_at(self.f + 1);
                    self.set_keys(k);
                    self.frames(1);
                }
            }
            "oam" => {
                let o = self.s.bus.ppu.oam_bytes();
                let mut out = String::new();
                for i in 0..128 {
                    let hi = (o[512 + i / 4] >> ((i % 4) * 2)) & 3;
                    let (x, y, t, at) = (
                        o[i * 4] as u16 | ((hi & 1) as u16) << 8,
                        o[i * 4 + 1],
                        o[i * 4 + 2],
                        o[i * 4 + 3],
                    );
                    if !(224..=240).contains(&y) {
                        out += &format!(
                            "#{i} x={} y={y} tile={t:02x} attr={at:02x} {}\n",
                            if x >= 256 { x as i32 - 512 } else { x as i32 },
                            if hi & 2 != 0 { "large" } else { "small" }
                        );
                    }
                }
                return Ok(out);
            }
            "seen" => {
                return Ok(self
                    .seen
                    .iter()
                    .map(|(k, f)| format!("{f}: {k}\n"))
                    .collect())
            }
            "plane" => {
                // plane BG FILE: the whole tile map of BG 1-4, the 256x224 window of its scroll outlined in red (twice if wrapped)
                need(2)?;
                let bg: usize = a[0]
                    .parse::<usize>()
                    .map_err(|e| e.to_string())?
                    .clamp(1, 4)
                    - 1;
                let (w, h, mut px) = self.s.bus.ppu.debug_plane(bg);
                let (hx, vy) = self.s.bus.ppu.debug_scroll(bg);
                let (hx, vy) = (hx as usize % w, vy as usize % h);
                let rows = self.s.visible_lines();
                for dx in 0..256 {
                    for dy in [0, rows - 1] {
                        px[((vy + dy) % h) * w + (hx + dx) % w] = 0xFF0000;
                    }
                }
                for dy in 0..rows {
                    for dx in [0, 255] {
                        px[((vy + dy) % h) * w + (hx + dx) % w] = 0xFF0000;
                    }
                }
                write_png_sized(&PathBuf::from(a[1]), &px, w, h)?;
                return Ok(format!("BG{} plane {w}x{h}, scroll {hx},{vy}\n", bg + 1));
            }
            "ppu" => return Ok(self.s.bus.ppu.debug_regs() + "\n"),
            "hash" => {
                let rows = self.s.visible_lines();
                let h = self.s.fb()[..snes::WIDTH * rows]
                    .iter()
                    .fold(0xcbf29ce484222325u64, |h, p| {
                        (h ^ *p as u64).wrapping_mul(0x100000001b3)
                    });
                return Ok(format!("frame {} fb {h:016x}\n", self.f));
            }
            "replay" => {
                need(1)?;
                let mut o = String::new();
                for (f, k) in &self.script {
                    o += &format!("{f} {k:x}\n");
                }
                std::fs::write(a[0], o).map_err(|e| e.to_string())?;
                let pk: Vec<String> = self
                    .pokes
                    .iter()
                    .map(|(f, a, v)| format!("--poke {f}:{a:x}:{v:x}"))
                    .collect();
                std::fs::write(format!("{}.pokes", a[0]), pk.join(" "))
                    .map_err(|e| e.to_string())?;
                return Ok(format!("{} frames\n", self.f));
            }
            "spc" => {
                need(1)?;
                std::fs::write(a[0], self.s.export_spc()).map_err(|e| e.to_string())?;
            }
            "sram" => {
                need(1)?;
                std::fs::write(a[0], self.s.sram()).map_err(|e| e.to_string())?;
            }
            "cpu" => {
                let c = self.s.cpu_state();
                return Ok(format!(
                    "frame {} pc={:02x}:{:04x} p={:02x} a={:04x}\n",
                    self.f, c.pbr, c.pc, c.p, c.a
                ));
            }
            _ => return Err(format!("unknown command {cmd}")),
        }
        Ok(String::new())
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut rom = None;
    let mut lock = None;
    let mut sram = None;
    while let Some(a) = args.next() {
        if a == "--lock" {
            lock = args.next().map(|p| {
                File::options()
                    .create(true)
                    .append(true)
                    .open(p)
                    .expect("lock file")
            });
        } else if a == "--sram" {
            sram = args.next().map(|p| std::fs::read(p).expect("sram file"));
        } else {
            rom = Some(a);
        }
    }
    let rom =
        std::fs::read(rom.expect("usage: session ROM [--lock FILE] [--sram FILE]")).expect("rom");
    let s = snes::Snes::new(rom.clone(), sram.as_deref()).expect("machine");
    let mut se = Sess {
        s,
        rom,
        f: 0,
        keys: 0,
        script: Vec::new(),
        pokes: Vec::new(),
        marks: HashMap::new(),
        snaps: HashMap::new(),
        wav: None,
        buf: Vec::new(),
        seen: Default::default(),
    };
    // The lock is taken for commands that run frames and kept while commands keep coming, so an interactive burst
    // waits in the queue once; it is released after `IDLE` without input.
    const IDLE: std::time::Duration = std::time::Duration::from_secs(600);
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for l in std::io::stdin().lock().lines() {
            if tx.send(l.expect("stdin")).is_err() {
                break;
            }
        }
    });
    let mut held = false;
    loop {
        let line = match rx.recv_timeout(IDLE) {
            Ok(l) => l,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if let (true, Some(l)) = (held, &lock) {
                    l.unlock().expect("unlock");
                    held = false;
                }
                match rx.recv() {
                    Ok(l) => l,
                    Err(_) => break,
                }
            }
            Err(_) => break,
        };
        let line = line.trim();
        if line == "quit" {
            break;
        }
        if line == "release" {
            if let (true, Some(l)) = (held, &lock) {
                l.unlock().expect("unlock");
                held = false;
            }
            println!("ok {}", se.f);
            continue;
        }
        if matches!(line.split_whitespace().next(), Some("run" | "seq" | "load")) && !held {
            if let Some(l) = &lock {
                l.lock().expect("flock");
                held = true;
            }
        }
        match se.exec(line) {
            Ok(o) => println!("{o}ok {}", se.f),
            Err(e) => println!("ERR {e}"),
        }
    }
}
