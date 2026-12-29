//! Command line shared by `snes-run` and game players that link recompiled code (`top-sfc`).
use crate::save::{load_save, save_path_for};
use crate::{run_headless, run_windowed, HeadlessOpts, Poke, Script, WindowOpts};
use std::path::PathBuf;

fn usage(prog: &str) -> String {
    format!(
        "usage: {prog} <rom.sfc|rom.smc> [--headless] [--frames N] [--script keys.txt] [--dump-every K] \
[--dump-from N] [--dump-dir DIR] [--wav FILE] [--stats] [--poke FRAME:ADDR:VAL]... [--load-state FILE] [--save-state FRAME:FILE] [--hash-log FILE] [--quality SCALE[,wide]] [--no-audio] [--scale N] [--fullscreen] [--window] [--speed X] [--save FILE]\n\
  --speed X       window: emulation speed against real time (1 = real time, 0 = as fast as possible without sound); Tab held = 4x\n\
  --window        open the window even with --script/--frames/--wav/--poke (the script replaces keyboard and pad, --frames closes the window,\n\
                  --wav records what is sent to the sound device)\n\
  --interp        ignore recompiled code, interpret everything\n\
  --verify N      run every instruction on a shadow interpreter too; compare registers and time after each block and the\n\
                  full machine state after every N-th block (needs recompiled code, headless)\n\
  --coverage FILE write the executed instruction starts (addr e m x, first-seen order) to FILE; interpreter only, headless\n\
  --load-state F  restore a save state (written by --save-state or a session) before frame 1; script and --poke frames count from there (headless)
  --save-state N:F write a save state after frame N (headless); a state is tied to the ROM, works lifted or --interp, and is a scratch file
  --hash-log F    write `frame frame-hash audio-hash` per frame to F (headless); frames count from the loaded state\n\
  --quality S[,wide]  headless: dump pictures at S times the size (1..4), `wide` adds columns at each side; Mode 7 (the world map) is\n\
                  sampled finer and shows the plane beyond the edges, other scenes are repeated pixels (bars at the sides when wide)\n\
  script: one `frame keys_hex` per line (held until the next line); keys B=8000 Y=4000 Select=2000 Start=1000 Up=0800 Down=0400 Left=0200 Right=0100 A=0080 X=0040 L=0020 R=0010\n\
  --poke: write WRAM byte ADDR (hex, 17-bit offset or $7E0000.. address) to VAL (hex) before FRAME runs; cheating to reach game states"
    )
}

/// Parse `std::env::args` and run. `provider` is the recompiled code of the game (None: interpreter only).
pub fn run(prog: &str, provider: Option<&dyn snes::CodeProvider>) -> Result<(), String> {
    let usage = usage(prog);
    let mut args = std::env::args().skip(1);
    let mut rom: Option<PathBuf> = None;
    let (mut headless, mut interp, mut frames_given, mut window) = (false, false, false, false);
    let mut verify = 0u64;
    let mut h = HeadlessOpts {
        frames: 600,
        ..Default::default()
    };
    let mut w = WindowOpts::default();
    let mut save: Option<PathBuf> = None;
    while let Some(a) = args.next() {
        let mut val = |n: &str| args.next().ok_or(format!("{n} needs a value\n{usage}"));
        match a.as_str() {
            "--headless" => headless = true,
            "--interp" => interp = true,
            "--window" => window = true,
            "--fullscreen" => w.fullscreen = true,
            "--speed" => {
                w.speed = val("--speed")?
                    .parse()
                    .ok()
                    .filter(|s: &f64| *s >= 0.0 && s.is_finite())
                    .ok_or("bad --speed")?
            }
            "--verify" => verify = val("--verify")?.parse().map_err(|_| "bad --verify")?,
            "--coverage" => h.coverage = Some(val("--coverage")?.into()),
            "--frames" => {
                h.frames = val("--frames")?.parse().map_err(|_| "bad --frames")?;
                frames_given = true;
            }
            "--dump-every" => {
                h.dump_every = Some(
                    val("--dump-every")?
                        .parse()
                        .map_err(|_| "bad --dump-every")?,
                )
            }
            "--dump-from" => {
                h.dump_from = val("--dump-from")?.parse().map_err(|_| "bad --dump-from")?
            }
            "--dump-dir" => h.dump_dir = Some(val("--dump-dir")?.into()),
            "--script" => h.script = Some(val("--script")?.into()),
            "--poke" => h.pokes.push(Poke::parse(&val("--poke")?)?),
            "--load-state" => h.load_state = Some(val("--load-state")?.into()),
            "--save-state" => {
                let v = val("--save-state")?;
                let (n, f) = v.split_once(':').ok_or("--save-state wants FRAME:FILE")?;
                h.save_state = Some((n.parse().map_err(|_| "bad --save-state frame")?, f.into()));
            }
            "--hash-log" => h.hash_log = Some(val("--hash-log")?.into()),
            "--quality" => {
                let v = val("--quality")?;
                let (n, wide) = match v.split_once(',') {
                    Some((n, "wide")) => (n, true),
                    Some(_) => return Err("--quality wants SCALE or SCALE,wide".into()),
                    None => (v.as_str(), false),
                };
                h.quality = (
                    n.parse()
                        .ok()
                        .filter(|n| (1..=4).contains(n))
                        .ok_or("--quality scale is 1 to 4")?,
                    wide,
                );
            }
            "--wav" => h.wav = Some(val("--wav")?.into()),
            "--stats" => {
                h.stats = true;
                w.stats = true;
            }
            "--no-audio" => w.no_audio = true,
            "--scale" => w.scale = Some(val("--scale")?.parse().map_err(|_| "bad --scale")?),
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
    if window {
        if headless
            || h.dump_dir.is_some()
            || h.coverage.is_some()
            || h.load_state.is_some()
            || h.save_state.is_some()
            || verify > 0
        {
            return Err(format!(
                "--window excludes --headless, --dump-dir, --coverage, --load-state, --save-state and --verify\n{usage}"
            ));
        }
    } else if h.dump_dir.is_some()
        || h.script.is_some()
        || h.wav.is_some()
        || frames_given
        || verify > 0
        || h.coverage.is_some()
        || h.load_state.is_some()
        || h.save_state.is_some()
        || h.hash_log.is_some()
    {
        headless = true;
    }
    let data = std::fs::read(&rom).map_err(|e| format!("{}: {e}", rom.display()))?;
    // Headless and scripted runs are tests: they touch a save only when `--save` names one. Windowed play keeps `<rom>.srm`.
    let test_run = headless || (window && (h.script.is_some() || !h.pokes.is_empty()));
    let save_path = match (&save, test_run) {
        (Some(p), _) => Some(p.clone()),
        (None, false) => Some(save_path_for(&rom)),
        (None, true) => None,
    };
    let sram = save_path.as_deref().and_then(load_save);
    let mut snes = snes::Snes::new(data, sram.as_deref())?;
    {
        let i = snes.info();
        eprintln!(
            "{} | {:?} | rom {} KiB | sram {} KiB | {:?} | checksum {}",
            i.title,
            i.map,
            i.rom_size / 1024,
            i.sram_size / 1024,
            i.region,
            if i.checksum_ok { "ok" } else { "bad" }
        );
    }
    if let (false, Some(p)) = (interp, provider) {
        snes.set_code_provider(p);
        if let Some(l) = snes.lift_stats() {
            eprintln!(
                "recompiled code: {} of {} blocks match this ROM",
                l.blocks_usable, l.blocks_offered
            );
        }
    }
    if h.coverage.is_some() {
        snes.enable_coverage();
    }
    if verify > 0 {
        if h.coverage.is_some() {
            return Err("--verify and --coverage are exclusive".into());
        }
        snes.enable_verify(verify)
            .map_err(|e| format!("{e}{}", if interp { " (--interp given)" } else { "" }))?;
    }
    if headless {
        h.save_path = save_path;
        run_headless(snes, h)?;
        Ok(())
    } else {
        if window {
            if let Some(p) = &h.script {
                w.script = Some(Script::parse(
                    &std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?,
                )?);
            }
            w.max_frames = frames_given.then_some(h.frames);
            w.pokes = std::mem::take(&mut h.pokes);
            w.wav = h.wav.take();
        }
        w.title = rom
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "snes".into());
        w.save_path = save_path;
        run_windowed(snes, w)
    }
}
