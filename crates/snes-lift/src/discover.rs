//! Code discovery: from seeds, follow control flow with E/M/X tracking over the ROM and partition the reachable
//! instructions into straight-line blocks.
//!
//! Phase 1 explores *nodes*: an instruction address plus the state before it (E/M/X context, what is known of the
//! carry right after CLC/SEC so that `CLC; XCE` / `SEC; XCE` resolve the mode switch, and the context saved by an
//! open PHP so that `PHP .. PLP` restores it). Phase 2 cuts blocks: a block starts at a leader (seed, jump/branch/
//! call target, return point, node with several fall-through predecessors) and runs along fall-through edges until
//! a control transfer, a barrier instruction, the next leader or the length cap.

use crate::decode::{flow, len, touches_stack, Flow, CTX_E, CTX_M, CTX_X};
use snes::Cartridge;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Transient context bits (never part of a block key): carry known / carry value right after CLC/SEC.
const C_KNOWN: u8 = 8;
const C_SET: u8 = 16;
/// Open PHP marker in the node's third component: `PHP_OPEN | saved ctx`.
const PHP_OPEN: u8 = 0x10;

/// Longest block in instructions (longer straight code is split at that point).
pub const MAX_BLOCK_INSNS: usize = 48;

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Seed {
    /// 24-bit address as executed (`pbr:pc`).
    pub addr: u32,
    /// `CTX_E`, or a combination of `CTX_M`/`CTX_X` (16-bit widths).
    pub ctx: u8,
}

#[derive(Clone, Debug)]
pub struct Insn {
    pub addr: u32,
    pub op: u8,
    /// Bytes after the opcode, zero padded.
    pub operands: [u8; 3],
    pub len: u8,
    /// Context in force when the instruction runs (normalised: `CTX_E` or M/X bits).
    pub ctx: u8,
}

impl Insn {
    pub fn m(&self) -> bool {
        self.ctx & CTX_E == 0 && self.ctx & CTX_M != 0
    }
    pub fn x(&self) -> bool {
        self.ctx & CTX_E == 0 && self.ctx & CTX_X != 0
    }
}

#[derive(Clone, Debug)]
pub struct Block {
    pub addr: u32,
    pub ctx: u8,
    pub insns: Vec<Insn>,
}

impl Block {
    pub fn byte_len(&self) -> usize {
        self.insns.iter().map(|i| i.len as usize).sum()
    }
}

#[derive(Debug, Default)]
pub struct Discovery {
    pub blocks: Vec<Block>,
    /// Seeds that gave no code (not ROM or unreadable).
    pub dead_seeds: Vec<Seed>,
}

impl Discovery {
    /// Every `(address, ctx)` that is an instruction start inside some block.
    pub fn covered(&self) -> HashSet<Seed> {
        let mut s = HashSet::new();
        for b in &self.blocks {
            for i in &b.insns {
                s.insert(Seed {
                    addr: i.addr,
                    ctx: i.ctx,
                });
            }
        }
        s
    }
}

type Key = (u32, u8, u8);

#[derive(Clone, Debug)]
struct Node {
    op: u8,
    len: u8,
    operands: [u8; 3],
    /// Fall-through successor, if the block continues.
    fall: Option<Key>,
}

fn transient(k: &Key) -> bool {
    k.1 & (C_KNOWN | C_SET) != 0 || k.2 != 0
}

fn read(cart: &Cartridge, addr: u32) -> Option<u8> {
    cart.rom_offset(addr).map(|o| cart.rom()[o as usize])
}

fn widths(ctx: u8) -> (bool, bool) {
    if ctx & CTX_E != 0 {
        (false, false)
    } else {
        (ctx & CTX_M != 0, ctx & CTX_X != 0)
    }
}

/// Canonical context of a seed: emulation mode has no M/X.
fn norm(ctx: u8) -> u8 {
    if ctx & CTX_E != 0 {
        CTX_E
    } else {
        ctx & (CTX_M | CTX_X)
    }
}

#[inline]
fn bank_add(addr: u32, delta: i32) -> u32 {
    (addr & 0xFF_0000) | (addr as u16 as i32).wrapping_add(delta) as u16 as u32
}

/// State after a non-control instruction: `(ctx incl. carry bits, php)`; `None` = the E/M/X state is unknown, the
/// block must end after this instruction.
fn next_state(op: u8, operand: u8, ctx: u8, php: u8) -> Option<(u8, u8)> {
    let base = ctx & (CTX_E | CTX_M | CTX_X);
    let e = base & CTX_E != 0;
    let mut php_out = if op != 0x08 && touches_stack(op) {
        0
    } else {
        php
    };
    let c = match op {
        0xC2 if !e => {
            let mut c = base;
            if operand & 0x20 != 0 {
                c |= CTX_M;
            }
            if operand & 0x10 != 0 {
                c |= CTX_X;
            }
            c
        }
        0xE2 if !e => {
            let mut c = base;
            if operand & 0x20 != 0 {
                c &= !CTX_M;
            }
            if operand & 0x10 != 0 {
                c &= !CTX_X;
            }
            c
        }
        0x18 => base | C_KNOWN,
        0x38 => base | C_KNOWN | C_SET,
        0xFB => {
            if ctx & C_KNOWN == 0 {
                return None;
            }
            let new_e = ctx & C_SET != 0;
            if new_e == e {
                base
            } else if new_e {
                CTX_E
            } else {
                0
            }
        }
        0x08 => {
            php_out = PHP_OPEN | base;
            base
        }
        0x28 => {
            let saved = php;
            php_out = 0;
            if saved & PHP_OPEN != 0 && ((saved & CTX_E != 0) == e) {
                saved & (CTX_E | CTX_M | CTX_X)
            } else {
                return None;
            }
        }
        _ => base,
    };
    Some((c, php_out))
}

/// Explore from `seeds` and cut blocks.
pub fn discover(cart: &Cartridge, seeds: &[Seed]) -> Discovery {
    let mut nodes: HashMap<Key, Node> = HashMap::new();
    let mut leaders: HashSet<Key> = HashSet::new();
    let mut dead = Vec::new();
    let mut work: Vec<Key> = Vec::new();

    fn add_leader(k: Key, leaders: &mut HashSet<Key>, work: &mut Vec<Key>) {
        if leaders.insert(k) {
            work.push(k);
        }
    }
    for s in seeds {
        add_leader(
            (s.addr & 0xFF_FFFF, norm(s.ctx), 0),
            &mut leaders,
            &mut work,
        );
    }

    let mut fall_in: HashMap<Key, u32> = HashMap::new();
    while let Some(start) = work.pop() {
        let mut key = start;
        loop {
            if nodes.contains_key(&key) {
                break;
            }
            let (addr, ctx, php) = key;
            let Some(op) = read(cart, addr) else {
                if key == start {
                    dead.push(Seed { addr, ctx: ctx & 7 });
                }
                break;
            };
            let (mw, xw) = widths(ctx);
            let l = len(op, mw, xw);
            // No instruction may straddle the end of its bank, and every byte must be ROM.
            if (addr as u16 as u32) + l as u32 > 0x10000 {
                break;
            }
            let mut operands = [0u8; 3];
            let mut ok = true;
            for i in 1..l as usize {
                match read(cart, addr + i as u32) {
                    Some(b) => operands[i - 1] = b,
                    None => ok = false,
                }
            }
            if !ok {
                break;
            }
            let fl = flow(op);
            let next = addr + l as u32;
            let base = ctx & (CTX_E | CTX_M | CTX_X);
            let mut node = Node {
                op,
                len: l,
                operands,
                fall: None,
            };
            match fl {
                Flow::Next => {
                    if let Some((nc, np)) = next_state(op, operands[0], ctx, php) {
                        node.fall = Some((next, nc, np));
                    }
                }
                Flow::Cond => {
                    let t = bank_add(addr + 2, operands[0] as i8 as i32);
                    add_leader((t, base, 0), &mut leaders, &mut work);
                    add_leader((next, base, 0), &mut leaders, &mut work);
                }
                Flow::Bra => {
                    let t = bank_add(addr + 2, operands[0] as i8 as i32);
                    add_leader((t, base, 0), &mut leaders, &mut work);
                }
                Flow::Brl => {
                    let rel = (operands[0] as u16 | (operands[1] as u16) << 8) as i16 as i32;
                    let t = bank_add(addr + 3, rel);
                    add_leader((t, base, 0), &mut leaders, &mut work);
                }
                Flow::Jmp | Flow::Jsr => {
                    let t = (addr & 0xFF_0000) | operands[0] as u32 | (operands[1] as u32) << 8;
                    add_leader((t, base, 0), &mut leaders, &mut work);
                    if fl == Flow::Jsr {
                        add_leader((next, base, 0), &mut leaders, &mut work);
                    }
                }
                Flow::Jml | Flow::Jsl => {
                    let t =
                        operands[0] as u32 | (operands[1] as u32) << 8 | (operands[2] as u32) << 16;
                    add_leader((t, base, 0), &mut leaders, &mut work);
                    if fl == Flow::Jsl {
                        add_leader((next, base, 0), &mut leaders, &mut work);
                    }
                }
                Flow::JsrInd => add_leader((next, base, 0), &mut leaders, &mut work),
                Flow::JmpInd | Flow::Ret => {}
                Flow::Barrier => {
                    // Executed by the interpreter; the code after it (if it comes back) starts a block.
                    if op != 0xDB {
                        add_leader((next, base, 0), &mut leaders, &mut work);
                    }
                }
            }
            let fall = node.fall;
            nodes.insert(key, node);
            match fall {
                Some(f) => {
                    *fall_in.entry(f).or_insert(0) += 1;
                    key = f;
                }
                None => break,
            }
        }
    }

    // Nodes entered by several fall-through edges are leaders too (no code is duplicated across blocks).
    for (k, n) in &fall_in {
        if *n >= 2 && !transient(k) {
            leaders.insert(*k);
        }
    }

    // Phase 2: cut blocks.
    let mut queue: Vec<Key> = leaders
        .iter()
        .copied()
        .filter(|k| nodes.contains_key(k))
        .collect();
    queue.sort();
    queue.reverse();
    let mut done: HashSet<Key> = HashSet::new();
    let mut blocks: BTreeMap<(u32, u8), Block> = BTreeMap::new();
    while let Some(start) = queue.pop() {
        if transient(&start) || !done.insert(start) {
            continue;
        }
        let mut insns = Vec::new();
        let mut key = start;
        while let Some(n) = nodes.get(&key) {
            let fl = flow(n.op);
            if fl == Flow::Barrier {
                break;
            }
            insns.push(Insn {
                addr: key.0,
                op: n.op,
                operands: n.operands,
                len: n.len,
                ctx: key.1 & 7,
            });
            if fl != Flow::Next {
                break;
            }
            let Some(nk) = n.fall else { break };
            if !nodes.contains_key(&nk) {
                break;
            }
            if !transient(&nk) && (leaders.contains(&nk) || insns.len() >= MAX_BLOCK_INSNS) {
                if leaders.insert(nk) {
                    queue.push(nk);
                }
                break;
            }
            key = nk;
        }
        if !insns.is_empty() {
            blocks.insert(
                (start.0, start.1 & 7),
                Block {
                    addr: start.0,
                    ctx: start.1 & 7,
                    insns,
                },
            );
        }
    }
    Discovery {
        blocks: blocks.into_values().collect(),
        dead_seeds: dead,
    }
}
