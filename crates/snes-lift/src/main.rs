//! `snes-lift gen <rom> <seeds> <out_dir>` | `snes-lift harvest <rom> <seeds> <coverage>... > new-seeds` |
//! `snes-lift stats <rom> <seeds>`.
use snes::Cartridge;
use snes_lift::seeds::{harvest, parse_coverage, parse_seeds, seeds_to_text, vector_seeds};
use snes_lift::{discover, generate, Options};

fn real_main() -> Result<(), String> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let rd = |p: &str| std::fs::read(p).map_err(|e| format!("{p}: {e}"));
    let rds = |p: &str| std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"));
    match a.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["gen", rom, seeds, out] => {
            let r = generate(&rd(rom)?, &parse_seeds(&rds(seeds)?)?, std::path::Path::new(out), &Options::default())?;
            eprintln!("{r:?}");
            Ok(())
        }
        ["stats", rom, seeds] => {
            let cart = Cartridge::new(rd(rom)?, None)?;
            let mut s = parse_seeds(&rds(seeds)?)?;
            s.extend(vector_seeds(&cart));
            let d = discover(&cart, &s);
            let insns: usize = d.blocks.iter().map(|b| b.insns.len()).sum();
            let bytes: usize = d.blocks.iter().map(|b| b.byte_len()).sum();
            println!("blocks {} instructions {insns} code bytes {bytes} dead seeds {}", d.blocks.len(), d.dead_seeds.len());
            Ok(())
        }
        ["harvest", rom, seeds, cov @ ..] if !cov.is_empty() => {
            let cart = Cartridge::new(rd(rom)?, None)?;
            let mut base = parse_seeds(&rds(seeds)?)?;
            base.extend(vector_seeds(&cart));
            let mut executed = Vec::new();
            for c in cov {
                executed.extend(parse_coverage(&rds(c)?)?);
            }
            let new = harvest(&cart, &base, &executed);
            eprintln!("{} new seeds", new.len());
            let mut all = parse_seeds(&rds(seeds)?)?;
            all.extend(new);
            print!("{}", seeds_to_text(&all));
            Ok(())
        }
        _ => Err("usage: snes-lift gen <rom> <seeds> <out_dir> | harvest <rom> <seeds> <coverage>... | stats <rom> <seeds>".into()),
    }
}

fn main() {
    if let Err(e) = real_main() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
