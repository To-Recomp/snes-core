//! Render a `.spc` snapshot with this crate's SPC700 + S-DSP: spc_render IN.spc SECONDS OUT.wav
//! (32 kHz stereo 16-bit). `tools/spc_compare.py` compares such a render with another player's.
use snes_spc::{spcfile, SAMPLE_RATE};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() != 4 {
        eprintln!("usage: spc_render IN.spc SECONDS OUT.wav");
        std::process::exit(2);
    }
    let mut spc = spcfile::import(&std::fs::read(&a[1]).expect("read")).expect("spc file");
    let secs: f64 = a[2].parse().expect("seconds");
    let want = (secs * SAMPLE_RATE as f64) as usize * 2;
    let mut out: Vec<i16> = Vec::new();
    while out.len() < want {
        spc.run(1024);
        spc.take_audio(&mut out);
    }
    out.truncate(want);
    let mut w = Vec::new();
    let n = (out.len() * 2) as u32;
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + n).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    for v in [
        16u32,
        0x0002_0001,
        SAMPLE_RATE,
        SAMPLE_RATE * 4,
        0x0010_0004,
    ] {
        w.extend_from_slice(&v.to_le_bytes());
    }
    w.extend_from_slice(b"data");
    w.extend_from_slice(&n.to_le_bytes());
    for s in out {
        w.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(&a[3], w).expect("write");
}
