use snes_frontend::save::{load_save, save_path_for};
use snes_frontend::{run_headless, run_windowed, HeadlessOpts, Poke, WindowOpts};
use std::path::PathBuf;

const USAGE: &str = "usage: snes-run <rom.sfc|rom.smc> [--headless] [--frames N] [--script keys.txt] [--dump-every K] \
[--dump-from N] [--dump-dir DIR] [--wav FILE] [--stats] [--poke FRAME:ADDR:VAL]... [--no-audio] [--scale N] [--save FILE]\n\
  script: one `frame keys_hex` per line (held until the next line); keys B=8000 Y=4000 Select=2000 Start=1000 Up=0800 Down=0400 Left=0200 Right=0100 A=0080 X=0040 L=0020 R=0010\n\
  --poke: write WRAM byte ADDR (hex, 17-bit offset or $7E0000.. address) to VAL (hex) before FRAME runs; cheating to reach game states";

fn main() {
    if let Err(e) = real_main() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn real_main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut rom: Option<PathBuf> = None;
    let mut headless = false;
    let mut h = HeadlessOpts { frames: 600, ..Default::default() };
    let mut w = WindowOpts::default();
    let mut save: Option<PathBuf> = None;
    let mut frames_given = false;
    while let Some(a) = args.next() {
        let mut val = |n: &str| args.next().ok_or(format!("{n} needs a value\n{USAGE}"));
        match a.as_str() {
            "--headless" => headless = true,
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
                println!("{USAGE}");
                return Ok(());
            }
            s if s.starts_with("--") => return Err(format!("unknown option {s}\n{USAGE}")),
            _ => rom = Some(a.into()),
        }
    }
    let rom = rom.ok_or(USAGE)?;
    if h.dump_dir.is_some() || h.script.is_some() || h.wav.is_some() || frames_given {
        headless = true;
    }
    let data = std::fs::read(&rom).map_err(|e| format!("{}: {e}", rom.display()))?;
    let save_path = save.unwrap_or_else(|| save_path_for(&rom));
    let sram = load_save(&save_path);
    let snes = snes::Snes::new(data, sram.as_deref())?;
    {
        let i = snes.info();
        eprintln!("{} | {:?} | rom {} KiB | sram {} KiB | {:?} | checksum {}", i.title, i.map, i.rom_size / 1024, i.sram_size / 1024, i.region, if i.checksum_ok { "ok" } else { "bad" });
    }
    if headless {
        h.save_path = Some(save_path);
        run_headless(snes, h)?;
        Ok(())
    } else {
        w.title = rom.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "snes".into());
        w.save_path = Some(save_path);
        run_windowed(snes, w)
    }
}
