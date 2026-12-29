//! Window, audio and headless runner for `snes::Snes` (see docs/DESIGN.md).
pub mod audio;
pub mod cli;
pub mod headless;
pub mod input;
#[cfg(feature = "plain-window")]
pub mod pad;
pub mod player;
pub mod resample;
pub mod save;
pub mod states;
pub mod windowed;

pub use headless::{run_headless, HeadlessOpts};
pub use input::{Poke, Script};
pub use windowed::{run_windowed, WindowOpts};

pub const FB_W: usize = snes::WIDTH;
pub const AUDIO_RATE: u32 = snes::SAMPLE_RATE;

pub fn fnv1a(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}
pub const FNV_INIT: u64 = 0xcbf29ce484222325;
