//! S-PPU1/2 (contract stub, see docs/DESIGN.md).

pub const WIDTH: usize = 256;
pub const HEIGHT: usize = 239;

pub struct Ppu {}

impl Ppu {
    pub fn new() -> Self {
        Ppu {}
    }
    /// CPU read of $2134-$213F (`reg` = low byte offset from $2100). `open_bus` is the last value on the PPU data bus.
    pub fn read(&mut self, _reg: u8, _open_bus: u8) -> u8 {
        0
    }
    /// CPU/DMA write to $2100-$2133.
    pub fn write(&mut self, _reg: u8, _v: u8) {}
    /// Latch the H/V counters (hardware: $2137 read or the external latch pin) at dot `h` (0..340) of scanline `v`.
    pub fn latch_counters(&mut self, _h: u16, _v: u16) {}
    /// Called by the machine at the start of V-blank / at frame start (OAM address reload, flags).
    pub fn set_vblank(&mut self, _vblank: bool) {}
    /// Render scanline `y` (1-based as on hardware, 1..=224 or 1..=239) using the current register state into row `y-1` of `fb`
    /// (`WIDTH` x `HEIGHT`, XRGB8888). Hi-res output is box-filtered to 256 columns.
    pub fn render_scanline(&mut self, _y: u16, _fb: &mut [u32]) {}
    /// 224 or 239 visible lines (SETINI bit 2).
    pub fn visible_lines(&self) -> u16 {
        224
    }
}

impl Default for Ppu {
    fn default() -> Self {
        Self::new()
    }
}
