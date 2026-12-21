//! WDC 65C816 core (contract stub, see docs/DESIGN.md).

/// Memory side of the CPU. Every method that touches the bus advances the machine clock by the access's cost.
pub trait Bus {
    /// Read one byte from a 24-bit address (bank << 16 | offset). Costs 6, 8 or 12 master clocks depending on the region.
    fn read(&mut self, addr: u32) -> u8;
    fn write(&mut self, addr: u32, v: u8);
    /// Internal cycle (no bus access): 6 master clocks.
    fn idle(&mut self);
    /// NMI edge latched since the last poll; the call consumes it.
    fn poll_nmi(&mut self) -> bool;
    /// IRQ line level (active = true).
    fn irq_line(&mut self) -> bool;
}

/// Architectural state, field names match the SingleStepTests/65816 JSON format.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cpu {
    pub pc: u16,
    pub s: u16,
    pub p: u8,
    pub a: u16,
    pub x: u16,
    pub y: u16,
    pub dbr: u8,
    pub d: u16,
    pub pbr: u8,
    pub e: bool,
    pub stopped: bool,
    pub waiting: bool,
}

impl Cpu {
    pub fn new() -> Self {
        Self::default()
    }
    /// Power-on/reset: load the reset vector.
    pub fn reset<B: Bus>(&mut self, _bus: &mut B) {
        todo!()
    }
    /// Execute one instruction, or service a pending interrupt, or burn one idle cycle while WAI/STP.
    pub fn step<B: Bus>(&mut self, _bus: &mut B) {
        todo!()
    }
}
