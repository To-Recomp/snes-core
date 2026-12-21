//! Command line shared by `snes-run` and game players that link recompiled code (`top-sfc`).
use crate::save::{load_save, save_path_for};
use crate::{run_headless, run_windowed, HeadlessOpts, Poke, WindowOpts};
use std::path::PathBuf;

fn usage(prog: &str) -> String {
    format!(
        "usage: {prog} <rom.sfc|rom.smc> [--headless] [--frames N] [--script keys.txt] [--dump-every K] \
[--dump-from N] [--dump-dir DIR] [--wav FILE] [--stats] [--poke FRAME:ADDR:VAL]... [--no-audio] [--scale N] [--save FILE]\n\
  --interp        ignore recompiled code, interpret everything\n\
  --verify N      run every instruction on a shadow interpreter too; compare registers and time after each block and the\n\
                  full machine state after every N-th block (needs recompiled code, headless)\n\
  --coverage FILE write the executed instruction starts (addr e m x, first-seen order) to FILE; interpreter only, headless\n\
  script: one `frame keys_hex` per line (held until the next line); keys B=8000 Y=4000 Select=2000 Start=1000 Up=0800 Down=0400 Left=0200 Right=0100 A=0080 X=0040 L=0020 R=0010\n\
  --poke: write WRAM byte ADDR (hex, 17-bit offset or $7E0000.. address) to VAL (hex) before FRAME runs; cheating to reach game states"
    )
}

/// Parse `std::env::args` and run. `provider` is the recompiled code of the game (None: interpreter only).
pub fn run(prog: &str, provider: Option<&dyn snes::CodeProvider>) -> Result<(), String> {
    let usage = usage(prog);
    let mut args = std::env::args().skip(1);
    let mut rom: Option<PathBuf> = None;
    let (mut headless, mut interp, mut frames_given) = (false, false, false);
    let mut verify = 0u64;
    let mut h = HeadlessOpts { frames: 600, ..Default::default() };
    let mut w = WindowOpts::default();
    let mut save: Option<PathBuf> = None;
    while let Some(a) = args.next() {
        let mut val = |n: &str| args.next().ok_or(format!("{n} needs a value\n{usage}"));
        match a.as_str() {
            "--headless" => headless = true,
            "--interp" => interp = true,
            "--verify" => verify = val("--verify")?.parse().map_err(|_| "bad --verify")?,
            "--coverage" => h.coverage = Some(val("--coverage")?.into()),
            "--frames" => {
                h.frames = val("--frames")?.parse().map_err(|_| "bad --frames")?;
                frames_given = true;
            }
            "--dump-every" => h.dump_every = Some(val("--dump-every")?.parse().map_err(|_| "bad --dump-every")?),
            "--dump-from" => h.dump_from = val("--dump-from")?.parse().map_err(|_| "bad --dump-from")?,
            "--dump-dir" => h.dump_dir = Some(val("--dump-dir")?.into()),
            "--script" => h.script = Some(val("--script")?.into()),
            "--poke" => h.pokes.push(Poke::parse(&val("--poke")?)?),
            "--wav" => h.wav = Some(val("--wav")?.into()),
            "--stats" => {
                h.stats = true;
                w.stats = true;
            }
            "--no-audio" => w.no_audio = true,
            "--scale" => w.scale = val("--scale")?.parse().map_err(|_| "bad --scale")?,
            "--save" => save = Some(val("--save")?.into()),
            "-h" | "--help" => {
                println!("{usage}");
                return Ok(());
            }
            s if s.starts_with("--") => return Err(format!("unknown option {s}\n{usage}")),
            _ => rom = Some(a.into()),
        }
    }
    let rom = rom.ok_or(usage.clone())?;
    if h.dump_dir.is_some() || h.script.is_some() || h.wav.is_some() || frames_given || verify > 0 || h.coverage.is_some() {
        headless = true;
    }
    let data = std::fs::read(&rom).map_err(|e| format!("{}: {e}", rom.display()))?;
    // Headless runs are tests: they touch a save only when `--save` names one. Windowed play keeps `<rom>.srm`.
    let save_path = match (&save, headless) {
        (Some(p), _) => Some(p.clone()),
        (None, false) => Some(save_path_for(&rom)),
        (None, true) => None,
    };
    let sram = save_path.as_deref().and_then(load_save);
    let mut snes = snes::Snes::new(data, sram.as_deref())?;
    {
        let i = snes.info();
        eprintln!("{} | {:?} | rom {} KiB | sram {} KiB | {:?} | checksum {}", i.title, i.map, i.rom_size / 1024, i.sram_size / 1024, i.region, if i.checksum_ok { "ok" } else { "bad" });
    }
    if let (false, Some(p)) = (interp, provider) {
        snes.set_code_provider(p);
        if let Some(l) = snes.lift_stats() {
            eprintln!("recompiled code: {} of {} blocks match this ROM", l.blocks_usable, l.blocks_offered);
        }
    }
    if h.coverage.is_some() {
        snes.enable_coverage();
    }
    if verify > 0 {
        if h.coverage.is_some() {
            return Err("--verify and --coverage are exclusive".into());
        }
        snes.enable_verify(verify).map_err(|e| format!("{e}{}", if interp { " (--interp given)" } else { "" }))?;
    }
    if headless {
        h.save_path = save_path;
        run_headless(snes, h)?;
        Ok(())
    } else {
        w.title = rom.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "snes".into());
        w.save_path = save_path;
        run_windowed(snes, w)
    }
}
