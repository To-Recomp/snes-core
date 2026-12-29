//! Unthrottled headless runner: PNG dumps, input scripts, pokes, WAV output, summary hashes.
use crate::input::{Poke, Script};
use crate::save::write_save;
use crate::{fnv1a, AUDIO_RATE, FB_W, FNV_INIT};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Default)]
pub struct HeadlessOpts {
    pub frames: u64,
    pub dump_every: Option<u64>,
    pub dump_dir: Option<PathBuf>,
    pub dump_from: u64,
    pub script: Option<PathBuf>,
    pub pokes: Vec<Poke>,
    pub wav: Option<PathBuf>,
    pub stats: bool,
    pub save_path: Option<PathBuf>,
    /// `--coverage`: write the executed instruction starts here (interpreter only).
    pub coverage: Option<PathBuf>,
    /// `--load-state`: restore this save state before the first frame (script and poke frames count from there).
    pub load_state: Option<PathBuf>,
    /// `--save-state`: write a save state after this frame (1-based) of the run.
    pub save_state: Option<(u64, PathBuf)>,
    /// `--hash-log`: one line per frame, `frame frame-hash audio-hash` (frame = 1-based, from the loaded state when there is one).
    pub hash_log: Option<PathBuf>,
    /// `--quality`: internal resolution 1..=4 and the wide aspect: what the dumped pictures show (the hashes stay the console's).
    pub quality: (usize, bool),
}

/// Write the first `rows` rows of `fb` as an RGB PNG.
pub fn write_png(path: &Path, fb: &[u32], rows: usize) -> Result<(), String> {
    write_png_sized(path, fb, FB_W, rows)
}

/// Write the first `rows` rows of `width` pixels of `fb` as an RGB PNG.
pub fn write_png_sized(path: &Path, fb: &[u32], width: usize, rows: usize) -> Result<(), String> {
    let mut rgb = Vec::with_capacity(width * rows * 3);
    for &p in fb.iter().take(width * rows) {
        rgb.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
    }
    let f = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), width as u32, rows as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header().map_err(|e| e.to_string())?;
    w.write_image_data(&rgb).map_err(|e| e.to_string())
}

pub fn wav_bytes(samples: &[i16]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut v = Vec::with_capacity(44 + data_len as usize);
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data_len).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&2u16.to_le_bytes());
    v.extend_from_slice(&AUDIO_RATE.to_le_bytes());
    v.extend_from_slice(&(AUDIO_RATE * 4).to_le_bytes());
    v.extend_from_slice(&4u16.to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        v.extend_from_slice(&s.to_le_bytes());
    }
    v
}

/// Returns (frame-buffer hash, audio hash) of the whole run. The frame hash covers the visible rows
/// of every frame.
pub fn run_headless(mut snes: snes::Snes, mut o: HeadlessOpts) -> Result<(u64, u64), String> {
    let mut script = match &o.script {
        Some(p) => Some(Script::parse(
            &std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?,
        )?),
        None => None,
    };
    if let Some(d) = &o.dump_dir {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    if let Some(p) = &o.load_state {
        let d = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
        snes.load_state(&d)
            .map_err(|e| format!("{}: {e}", p.display()))?;
    }
    snes.set_quality(o.quality.0, o.quality.1);
    let mut hash_log = String::new();
    o.pokes.sort_by_key(|p| p.frame);
    let mut next_poke = 0;
    let (mut fh, mut ah) = (FNV_INIT, FNV_INIT);
    let mut audio: Vec<i16> = Vec::new();
    let mut buf: Vec<i16> = Vec::new();
    let t0 = Instant::now();
    for f in 1..=o.frames {
        while next_poke < o.pokes.len() && o.pokes[next_poke].frame <= f {
            let p = o.pokes[next_poke];
            snes.poke_wram(p.addr, p.val);
            next_poke += 1;
        }
        if let Some(s) = script.as_mut() {
            snes.set_pad(0, s.keys_at(f));
        }
        snes.run_frame();
        if let Some(v) = snes.verify_report() {
            if !v.ok() {
                return Err(format!(
                    "verify FAILED at frame {f} after {} blocks:\n{}",
                    v.blocks,
                    v.failures.join("\n")
                ));
            }
        }
        let rows = snes.visible_lines();
        let (mut frame_h, mut audio_h) = (FNV_INIT, FNV_INIT);
        for p in &snes.fb()[..FB_W * rows] {
            fh = fnv1a(fh, &p.to_le_bytes());
            frame_h = fnv1a(frame_h, &p.to_le_bytes());
        }
        buf.clear();
        snes.take_audio(&mut buf);
        for s in &buf {
            ah = fnv1a(ah, &s.to_le_bytes());
            audio_h = fnv1a(audio_h, &s.to_le_bytes());
        }
        if o.hash_log.is_some() {
            hash_log.push_str(&format!("{f} {frame_h:016x} {audio_h:016x}\n"));
        }
        // After the sound of the frame was taken: the state has none pending, so a run resumed from it hashes what the
        // uninterrupted run hashes from the next frame on.
        if let Some((at, p)) = &o.save_state {
            if *at == f {
                std::fs::write(p, snes.save_state())
                    .map_err(|e| format!("{}: {e}", p.display()))?;
            }
        }
        if o.wav.is_some() {
            audio.extend_from_slice(&buf);
        }
        if let Some(d) = &o.dump_dir {
            let due = match o.dump_every {
                Some(k) => f % k == 0,
                None => f == o.frames,
            };
            if due && f >= o.dump_from {
                let path = d.join(format!("frame_{f:06}.png"));
                match snes.hq_fb() {
                    Some((px, w, h)) => write_png_sized(&path, px, w, h)?,
                    None => write_png(&path, snes.fb(), rows)?,
                }
            }
        }
    }
    if let Some(p) = &o.hash_log {
        std::fs::write(p, &hash_log).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    if let Some(p) = &o.wav {
        std::fs::write(p, wav_bytes(&audio)).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    if snes.sram_dirty() {
        if let Some(p) = &o.save_path {
            write_save(p, snes.sram());
        }
        snes.clear_sram_dirty();
    }
    if let Some(p) = &o.coverage {
        if let Some(c) = snes.coverage() {
            std::fs::write(p, c.to_text()).map_err(|e| format!("{}: {e}", p.display()))?;
        }
    }
    if let Some(v) = snes.verify_report() {
        eprintln!(
            "verify: ok, {} blocks run on the shadow interpreter, {} fully compared (every {})",
            v.blocks, v.checked, v.every
        );
    }
    if o.stats {
        if let Some(l) = snes.lift_stats() {
            eprintln!(
                "lift: blocks {}/{} usable, {} block runs ({} cut by interrupts), instructions lifted {} interpreted {} ({:.2}% lifted), {} lookup misses",
                l.blocks_usable, l.blocks_offered, l.blocks_run, l.aborted, l.insns_lifted, l.insns_interp, 100.0 * l.lifted_ratio(), l.misses
            );
        }
        let dt = t0.elapsed().as_secs_f64();
        let c = snes.cpu_state();
        eprintln!(
            "{} frames in {dt:.2}s ({:.1} fps), pc={:02x}:{:04x} p={:02x} a={:04x}",
            o.frames,
            o.frames as f64 / dt,
            c.pbr,
            c.pc,
            c.p,
            c.a
        );
    }
    println!("frames={} fb_hash={fh:016x} audio_hash={ah:016x}", o.frames);
    Ok((fh, ah))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 32 KiB LoROM that forced-blanks and spins.
    fn rom() -> Vec<u8> {
        let mut rom = vec![0u8; 0x8000];
        let code: &[u8] = &[
            0x78, 0x18, 0xFB, 0xE2, 0x20, 0xA9, 0x8F, 0x8D, 0x00, 0x21, 0x80, 0xFE,
        ];
        rom[..code.len()].copy_from_slice(code);
        let h = 0x7FC0;
        rom[h..h + 4].copy_from_slice(b"HEAD");
        rom[h + 4..h + 21].fill(b' ');
        rom[h + 0x15] = 0x20;
        rom[h + 0x17] = 0x08;
        rom[h + 0x1C..h + 0x20].copy_from_slice(&[0x34, 0x12, 0xCB, 0xED]);
        rom[h + 0x3C..h + 0x3E].copy_from_slice(&0x8000u16.to_le_bytes());
        rom
    }

    #[test]
    fn headless_run_is_deterministic_and_writes_outputs() {
        let dir = std::env::temp_dir().join(format!("snes-headless-test-{}", std::process::id()));
        let go = |dump: bool| {
            let o = HeadlessOpts {
                frames: 4,
                dump_every: Some(2),
                dump_dir: dump.then(|| dir.clone()),
                wav: dump.then(|| dir.join("a.wav")),
                pokes: vec![Poke {
                    frame: 2,
                    addr: 0x40,
                    val: 7,
                }],
                ..Default::default()
            };
            run_headless(snes::Snes::new(rom(), None).unwrap(), o).unwrap()
        };
        let a = go(true);
        let b = go(false);
        assert_eq!(a, b);
        assert!(dir.join("frame_000002.png").exists() && dir.join("frame_000004.png").exists());
        assert!(!dir.join("frame_000001.png").exists());
        let wav = std::fs::read(dir.join("a.wav")).unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 32_000);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn wav_header_sizes() {
        let w = wav_bytes(&[1, -1, 2, -2]);
        assert_eq!(w.len(), 44 + 8);
        assert_eq!(u32::from_le_bytes(w[40..44].try_into().unwrap()), 8);
    }
}
