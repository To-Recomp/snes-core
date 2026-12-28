//! Seed files (`addr e m x` per line), vector seeds and harvesting new seeds from coverage files.

use crate::decode::{len, CTX_E, CTX_M, CTX_X};
use crate::discover::{discover, Seed};
use snes::Cartridge;
use std::collections::HashSet;
use std::fmt::Write;

fn flag(t: &str) -> Result<Vec<bool>, String> {
    match t {
        "0" => Ok(vec![false]),
        "1" => Ok(vec![true]),
        "*" => Ok(vec![false, true]),
        _ => Err(format!("bad flag `{t}`")),
    }
}

fn parse_line(l: &str) -> Result<Vec<Seed>, String> {
    let mut it = l.split_whitespace();
    let a = it.next().ok_or("empty")?;
    let addr = u32::from_str_radix(a.trim_start_matches('$').trim_start_matches("0x"), 16)
        .map_err(|_| format!("bad address `{a}`"))?;
    if addr > 0xFF_FFFF {
        return Err(format!("address {a} beyond 24 bits"));
    }
    let (e, m, x) = (
        it.next().ok_or("missing e")?,
        it.next().ok_or("missing m")?,
        it.next().ok_or("missing x")?,
    );
    let mut out = Vec::new();
    for e in flag(e)? {
        if e {
            out.push(Seed { addr, ctx: CTX_E });
            continue;
        }
        for m in flag(m)? {
            for x in flag(x)? {
                out.push(Seed {
                    addr,
                    ctx: ((m as u8) * CTX_M) | ((x as u8) * CTX_X),
                });
            }
        }
    }
    Ok(out)
}

/// Parse a seeds file: `addr e m x` per line (hex address; e, m, x are `0`, `1` or `*`); `#` comments.
/// A coverage file's `miss` lines are skipped.
pub fn parse_seeds(text: &str) -> Result<Vec<Seed>, String> {
    let mut out = Vec::new();
    for (n, l) in text.lines().enumerate() {
        let l = l.split('#').next().unwrap().trim();
        if l.is_empty() || l.starts_with("miss ") {
            continue;
        }
        out.extend(parse_line(l).map_err(|e| format!("line {}: {e}", n + 1))?);
    }
    Ok(out)
}

pub fn seeds_to_text(seeds: &[Seed]) -> String {
    let mut s = String::from("# snes-lift seeds: addr e m x (addresses and modes only)\n");
    let mut v = seeds.to_vec();
    v.sort();
    v.dedup();
    for x in v {
        let e = x.ctx & CTX_E != 0;
        let _ = writeln!(
            s,
            "{:06x} {} {} {}",
            x.addr,
            e as u8,
            (x.ctx & CTX_M != 0) as u8,
            (x.ctx & CTX_X != 0) as u8
        );
    }
    s
}

/// Seeds for the interrupt vectors present in the cartridge: reset and the emulation-mode vectors in emulation
/// mode; the native vectors in every native M/X combination (the interrupted code's widths are unknown).
pub fn vector_seeds(cart: &Cartridge) -> Vec<Seed> {
    let rd = |a: u32| -> Option<u32> {
        let lo = cart.rom_offset(a).map(|o| cart.rom()[o as usize])?;
        let hi = cart.rom_offset(a + 1).map(|o| cart.rom()[o as usize])?;
        Some(lo as u32 | (hi as u32) << 8)
    };
    let mut v = Vec::new();
    for a in [0xFFFC, 0xFFFA, 0xFFFE, 0xFFF4, 0xFFF8] {
        if let Some(t) = rd(a) {
            v.push(Seed {
                addr: t,
                ctx: CTX_E,
            });
        }
    }
    for a in [0xFFE4, 0xFFE6, 0xFFE8, 0xFFEA, 0xFFEE] {
        if let Some(t) = rd(a) {
            for ctx in 0..4 {
                v.push(Seed { addr: t, ctx });
            }
        }
    }
    v
}

/// Extend `seeds` with the entry points of executed code that discovery from them does not reach: `executed` is
/// a coverage run's instruction starts in first-seen order. Returns the new seeds (not including `seeds`).
pub fn harvest(cart: &Cartridge, seeds: &[Seed], executed: &[Seed]) -> Vec<Seed> {
    let mut all: Vec<Seed> = seeds.to_vec();
    let mut added = Vec::new();
    for _round in 0..50 {
        let d = discover(cart, &all);
        let covered = d.covered();
        let mut known: HashSet<Seed> = all.iter().copied().collect();
        let mut new = Vec::new();
        // Heads of runs of consecutive uncovered instructions.
        let mut prev_end: Option<(u32, u8)> = None;
        for s in executed {
            let rom = cart.rom_offset(s.addr).is_some();
            if !rom || covered.contains(s) {
                prev_end = None;
                continue;
            }
            let head = match prev_end {
                Some((a, c)) => !(a == s.addr && c == s.ctx),
                None => true,
            };
            if head && known.insert(*s) {
                new.push(*s);
            }
            let op = cart.rom()[cart.rom_offset(s.addr).unwrap() as usize];
            let (mw, xw) = if s.ctx & CTX_E != 0 {
                (false, false)
            } else {
                (s.ctx & CTX_M != 0, s.ctx & CTX_X != 0)
            };
            // The following instruction usually keeps the context; REP/SEP style changes just make the next
            // instruction a run head, which is harmless.
            prev_end = Some((
                (s.addr & 0xFF_0000) | (s.addr as u16).wrapping_add(len(op, mw, xw) as u16) as u32,
                s.ctx,
            ));
        }
        if new.is_empty() {
            break;
        }
        all.extend(&new);
        added.extend(new);
    }
    added
}

/// Parse a coverage file's executed instruction starts (the non-`miss` lines).
pub fn parse_coverage(text: &str) -> Result<Vec<Seed>, String> {
    parse_seeds(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_expand() {
        let s = parse_seeds("# c\n008000 1 0 0\nc20010 0 * 1 # tail\nmiss 000000 0 0 0\n").unwrap();
        assert_eq!(s.len(), 3);
        assert_eq!(
            s[0],
            Seed {
                addr: 0x8000,
                ctx: CTX_E
            }
        );
        assert_eq!(
            s[1],
            Seed {
                addr: 0xC20010,
                ctx: CTX_X
            }
        );
        assert_eq!(
            s[2],
            Seed {
                addr: 0xC20010,
                ctx: CTX_M | CTX_X
            }
        );
        assert!(parse_seeds("zz 0 0 0").is_err());
        assert!(parse_seeds("008000 0 0").is_err());
        assert_eq!(parse_seeds(&seeds_to_text(&s)).unwrap().len(), 3);
    }
}
