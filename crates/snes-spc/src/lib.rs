//! SPC700 + S-DSP (contract stub, see docs/DESIGN.md).

pub const SAMPLE_RATE: u32 = 32_000;

pub struct Spc {}

impl Spc {
    /// Power-on with the (own, clean-room) boot ROM mapped at $FFC0.
    pub fn new() -> Self {
        Spc {}
    }
    /// Main-CPU side of the four I/O ports ($2140-$2143 map to ports 0..3).
    pub fn cpu_read(&mut self, _port: u8) -> u8 {
        0
    }
    pub fn cpu_write(&mut self, _port: u8, _v: u8) {}
    /// Run the SPC700 for `cycles` of its 1.024 MHz clock (the DSP produces one stereo sample per 32 cycles).
    pub fn run(&mut self, _cycles: u32) {}
    /// Append the stereo (L, R interleaved) 32 kHz samples produced since the last call.
    pub fn take_audio(&mut self, _out: &mut Vec<i16>) {}
}

impl Default for Spc {
    fn default() -> Self {
        Self::new()
    }
}
