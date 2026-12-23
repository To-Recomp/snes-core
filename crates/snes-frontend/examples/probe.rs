//! Finds which WRAM bytes a screen region depends on: runs a script up to a frame, then re-runs a window of
//! frames once per candidate byte with that byte poked, and reports the pokes that change the region.
//!
//! probe ROM --script keys.txt --at FRAME --window N --region X0,Y0,X1,Y1 [--values 01,ff,00] [--threads T]
//!       [--candidates all|reads] [--save-dir DIR]
//!
//! Candidates are the WRAM bytes the program read during the window (`reads`, default) or all 128 KiB (`all`).
//! Interpreter only. This is a cheating aid (poked states are not reachable by play): say so when reporting.
use snes_frontend::{headless::write_png, Script};
use std::path::PathBuf;

struct Args {
    rom: PathBuf,
    script: Option<PathBuf>,
    at: u64,
    window: u64,
    region: (usize, usize, usize, usize),
    values: Vec<u8>,
    threads: usize,
    all: bool,
    save_dir: Option<PathBuf>,
}

fn parse() -> Result<Args, String> {
    let mut a = Args {
        rom: PathBuf::new(),
        script: None,
        at: 0,
        window: 60,
        region: (0, 0, 256, 224),
        values: vec![1, 0xFF, 0],
        threads: 3,
        all: false,
        save_dir: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().ok_or(format!("{k} needs a value"));
        match k.as_str() {
            "--script" => a.script = Some(v()?.into()),
            "--at" => a.at = v()?.parse().map_err(|_| "bad --at")?,
            "--window" => a.window = v()?.parse().map_err(|_| "bad --window")?,
            "--region" => {
                let p: Vec<usize> = v()?
                    .split(',')
                    .map(|s| s.parse().unwrap_or(usize::MAX))
                    .collect();
                if p.len() != 4 || p.contains(&usize::MAX) {
                    return Err("bad --region".into());
                }
                a.region = (p[0], p[1], p[2], p[3]);
            }
            "--values" => {
                a.values = v()?
                    .split(',')
                    .map(|s| u8::from_str_radix(s, 16).unwrap_or(0))
                    .collect()
            }
            "--threads" => a.threads = v()?.parse().map_err(|_| "bad --threads")?,
            "--candidates" => a.all = v()? == "all",
            "--save-dir" => a.save_dir = Some(v()?.into()),
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            _ => a.rom = k.into(),
        }
    }
    if a.rom.as_os_str().is_empty() {
        return Err("usage: probe ROM --script keys.txt --at FRAME --window N --region X0,Y0,X1,Y1 [--values 01,ff] [--threads T] [--candidates all|reads] [--save-dir DIR]".into());
    }
    Ok(a)
}

fn region_pixels(s: &snes::Snes, r: (usize, usize, usize, usize)) -> Vec<u32> {
    let mut out = Vec::new();
    for y in r.1..r.3 {
        out.extend_from_slice(&s.fb()[y * snes::WIDTH + r.0..y * snes::WIDTH + r.2]);
    }
    out
}

/// Run frames `from+1..=from+window` with the script's keys; returns the region after the last frame.
fn run_window(
    s: &mut snes::Snes,
    script: &mut Option<Script>,
    from: u64,
    window: u64,
    r: (usize, usize, usize, usize),
) -> Vec<u32> {
    for f in from + 1..=from + window {
        if let Some(sc) = script.as_mut() {
            s.set_pad(0, sc.keys_at(f));
        }
        s.run_frame();
    }
    region_pixels(s, r)
}

fn main() {
    let a = match parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let text = a
        .script
        .as_ref()
        .map(|p| std::fs::read_to_string(p).expect("script"));
    let new_script = || text.as_ref().map(|t| Script::parse(t).expect("script"));
    let mut base = snes::Snes::new(std::fs::read(&a.rom).expect("rom"), None).expect("machine");
    let mut sc = new_script();
    for f in 1..=a.at {
        if let Some(s) = sc.as_mut() {
            base.set_pad(0, s.keys_at(f));
        }
        base.run_frame();
    }
    // Baseline run with the read log.
    let mut b = base.fork();
    b.enable_wram_read_log();
    let mut sb = new_script();
    if let Some(s) = sb.as_mut() {
        s.keys_at(a.at);
    }
    let want = run_window(&mut b, &mut sb, a.at, a.window, a.region);
    // Bytes the window itself changes are program state (counters, positions), not switches worth poking.
    let cands: Vec<usize> = if a.all {
        (0..0x20000).collect()
    } else {
        b.take_wram_read_log()
            .into_iter()
            .filter(|&i| b.peek_wram(i) == base.peek_wram(i))
            .collect()
    };
    eprintln!(
        "{} candidate bytes, region {:?}, window {} frames from {}",
        cands.len(),
        a.region,
        a.window,
        a.at
    );
    if let Some(d) = &a.save_dir {
        std::fs::create_dir_all(d).unwrap();
        write_png(&d.join("baseline.png"), b.fb(), 224).unwrap();
    }
    let chunk = cands.len().div_ceil(a.threads.max(1)).max(1);
    let results: Vec<(usize, u8, usize)> = std::thread::scope(|sc_| {
        let hs: Vec<_> = cands
            .chunks(chunk)
            .map(|c| {
                let (base, want, a, new_script) = (&base, &want, &a, &new_script);
                sc_.spawn(move || {
                    let mut out = Vec::new();
                    for &addr in c {
                        let cur = base.peek_wram(addr);
                        for &v in &a.values {
                            if v == cur {
                                continue;
                            }
                            let mut s = base.fork();
                            s.poke_wram(addr, v);
                            let mut sc = new_script();
                            if let Some(x) = sc.as_mut() {
                                x.keys_at(a.at);
                            }
                            let got = run_window(&mut s, &mut sc, a.at, a.window, a.region);
                            let diff = got.iter().zip(want.iter()).filter(|(x, y)| x != y).count();
                            if diff > 0 {
                                out.push((addr, v, diff));
                            }
                        }
                    }
                    out
                })
            })
            .collect();
        hs.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    for (addr, v, d) in &results {
        println!(
            "wram {addr:#07x} (was {:#04x}) <- {v:#04x}: {d} region pixels differ",
            base.peek_wram(*addr)
        );
    }
    eprintln!("{} pokes changed the region", results.len());
}
