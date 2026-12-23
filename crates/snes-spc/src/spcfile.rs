//! `.spc` snapshot files (SPC700 state, 64 KiB RAM, DSP registers): export of a running machine and import for
//! rendering a song on its own. The format cannot hold the DSP's internal voice state, so an imported machine starts
//! with every voice idle and only the voices named by KON restart; that is the same start state other players use, which
//! makes the rendered audio comparable sample for sample.

use crate::Spc;

const MAGIC: &[u8; 33] = b"SNES-SPC700 Sound File Data v0.30";
pub const FILE_LEN: usize = 0x10200;

/// The state of `spc` as a v0.30 `.spc` file (an ID666 tag with only a 600 s play length).
pub fn export(spc: &Spc) -> Vec<u8> {
    let mut f = vec![0u8; FILE_LEN];
    f[..33].copy_from_slice(MAGIC);
    f[33] = 26;
    f[34] = 26;
    f[35] = 26; // ID666 tag present: only the play length is set, so players do not cut the song short
    f[36] = 30;
    f[0xA9..0xAC].copy_from_slice(b"600");
    f[0xAC..0xB1].copy_from_slice(b"00000");
    let c = &spc.cpu;
    f[0x25..0x27].copy_from_slice(&c.pc.to_le_bytes());
    f[0x27] = c.a;
    f[0x28] = c.x;
    f[0x29] = c.y;
    f[0x2A] = c.psw;
    f[0x2B] = c.sp;
    let ram = spc.ram();
    f[0x100..0x10100].copy_from_slice(ram);
    // I/O registers live in RAM at $F0-$FF in the file: control, DSP address, ports, timer targets.
    let io = &mut f[0x100 + 0xF0..0x100 + 0x100];
    io[0x1] = spc.ctl();
    io[0x2] = spc.dsp_addr();
    io[4..8].copy_from_slice(&spc.ports_in());
    for i in 0..3 {
        io[0xA + i] = spc.timer_cfg(i).1;
    }
    f[0x10100..0x10180].copy_from_slice(&spc.dsp().regs);
    f[0x101C0..0x10200].copy_from_slice(&ram[0xFFC0..]);
    f
}

/// A machine in the state of a `.spc` file (the boot ROM stays unmapped unless the file's control register maps it).
pub fn import(data: &[u8]) -> Result<Spc, String> {
    if data.len() < FILE_LEN || &data[..27] != &MAGIC[..27] {
        return Err("not a .spc file".into());
    }
    let mut spc = Spc::new();
    let ram = spc.ram_mut();
    ram.copy_from_slice(&data[0x100..0x10100]);
    let io = &data[0x100 + 0xF0..0x100 + 0x100];
    let mut regs = [0u8; 128];
    regs.copy_from_slice(&data[0x10100..0x10180]);
    spc.dsp_mut().load_regs(&regs);
    spc.load_io(
        io[1],
        io[2],
        [io[0xA], io[0xB], io[0xC]],
        [io[4], io[5], io[6], io[7]],
    );
    spc.cpu.pc = u16::from_le_bytes([data[0x25], data[0x26]]);
    spc.cpu.a = data[0x27];
    spc.cpu.x = data[0x28];
    spc.cpu.y = data[0x29];
    spc.cpu.psw = data[0x2A];
    spc.cpu.sp = data[0x2B];
    // The extra-RAM block is what $FFC0.. holds when the boot ROM is unmapped.
    spc.ram_mut()[0xFFC0..].copy_from_slice(&data[0x101C0..0x10200]);
    Ok(spc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_import_keeps_cpu_ram_dsp_and_io() {
        let mut a = Spc::new();
        a.start_at(0x0400);
        a.ram_mut()[0x0400] = 0xE8; // MOV A,#$5A
        a.ram_mut()[0x0401] = 0x5A;
        a.ram_mut()[0x1234] = 0xAB;
        a.ram_mut()[0xFFC1] = 0x77;
        a.dsp_mut().regs[0x0C] = 0x7F;
        a.dsp_mut().regs[0x4C] = 0x03;
        a.load_io(0x07, 0x4C, [8, 9, 10], [1, 2, 3, 4]);
        a.step();
        let f = export(&a);
        assert_eq!(f.len(), FILE_LEN);
        let b = import(&f).unwrap();
        assert_eq!(
            (b.cpu.pc, b.cpu.a, b.cpu.psw, b.cpu.sp),
            (a.cpu.pc, a.cpu.a, a.cpu.psw, a.cpu.sp)
        );
        assert_eq!(b.cpu.a, 0x5A);
        assert_eq!(b.ram()[0x1234], 0xAB);
        assert_eq!(b.ram()[0xFFC1], 0x77);
        assert_eq!(b.dsp().regs[0x0C], 0x7F);
        assert_eq!(b.ports_in(), [1, 2, 3, 4]);
        assert_eq!(
            [b.timer_cfg(0), b.timer_cfg(1), b.timer_cfg(2)],
            [(true, 8), (true, 9), (true, 10)]
        );
        assert_eq!(export(&b)[..0x100], f[..0x100]);
        assert!(import(&f[..100]).is_err());
    }

    #[test]
    fn import_restarts_only_the_voices_named_by_kon() {
        let mut a = Spc::new();
        a.start_at(0x0400);
        for v in a.dsp_mut().voices.iter_mut() {
            v.env = 0x7FF; // a playing voice: not representable in the file
        }
        a.dsp_mut().regs[0x4C] = 0x02;
        let b = import(&export(&a)).unwrap();
        assert!(b.dsp().voices.iter().all(|v| v.env == 0));
    }
}
