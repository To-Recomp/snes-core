//! S-DSP: 8 BRR voices, envelopes, noise, pitch modulation, echo. One call to
//! [`Dsp::sample`] produces one stereo sample (every 32 SPC cycles).

use crate::gauss::GAUSS;

/// Envelope/noise rate periods in samples, indexed by rate 0..31 (0 = never).
pub const RATE_PERIOD: [u16; 32] = [
    0, 2048, 1536, 1280, 1024, 768, 640, 512, 384, 320, 256, 192, 160, 128, 96, 80, 64, 48, 40, 32,
    24, 20, 16, 12, 10, 8, 6, 5, 4, 3, 2, 1,
];
/// Phase offsets added to the global counter, by rate.
pub const RATE_OFFSET: [u16; 32] = [
    0, 0, 1040, 536, 0, 1040, 536, 0, 1040, 536, 0, 1040, 536, 0, 1040, 536, 0, 1040, 536, 0, 1040,
    536, 0, 1040, 536, 0, 1040, 536, 0, 1040, 0, 0,
];

pub const R_VOLL: usize = 0x0;
pub const R_VOLR: usize = 0x1;
pub const R_PL: usize = 0x2;
pub const R_PH: usize = 0x3;
pub const R_SRCN: usize = 0x4;
pub const R_ADSR1: usize = 0x5;
pub const R_ADSR2: usize = 0x6;
pub const R_GAIN: usize = 0x7;
pub const R_ENVX: usize = 0x8;
pub const R_OUTX: usize = 0x9;
pub const MVOLL: usize = 0x0C;
pub const MVOLR: usize = 0x1C;
pub const EVOLL: usize = 0x2C;
pub const EVOLR: usize = 0x3C;
pub const KON: usize = 0x4C;
pub const KOFF: usize = 0x5C;
pub const FLG: usize = 0x6C;
pub const ENDX: usize = 0x7C;
pub const EFB: usize = 0x0D;
pub const PMON: usize = 0x2D;
pub const NON: usize = 0x3D;
pub const EON: usize = 0x4D;
pub const DIR: usize = 0x5D;
pub const ESA: usize = 0x6D;
pub const EDL: usize = 0x7D;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EnvState {
    Attack,
    Decay,
    Sustain,
    Release,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Voice {
    pub env: i32,
    pub state: EnvState,
    /// Samples left before a keyed-on voice starts (5 at key-on).
    pub kon_delay: u8,
    /// Address of the next BRR block to decode.
    pub brr_addr: u16,
    /// Header of the block currently being consumed.
    pub hdr: u8,
    /// Decoded samples of the current block (15-bit domain).
    pub blk: [i16; 16],
    /// Next sample of `blk` to hand out (16 = block exhausted).
    pub blk_pos: usize,
    pub p1: i32,
    pub p2: i32,
    /// Interpolation window, oldest first, in the 16-bit (x2) domain.
    pub win: [i32; 4],
    /// Pitch counter: bits 12.. select samples, bits 4..11 the Gaussian phase.
    pub counter: u32,
    pub out: i32,
}

impl Voice {
    fn state(&mut self, s: &mut dyn snes_state::Stream) {
        let Voice {
            env,
            state,
            kon_delay,
            brr_addr,
            hdr,
            blk,
            blk_pos,
            p1,
            p2,
            win,
            counter,
            out,
        } = self;
        s.i32(env);
        let mut st = *state as u8;
        s.u8(&mut st);
        *state = match st {
            0 => EnvState::Attack,
            1 => EnvState::Decay,
            2 => EnvState::Sustain,
            _ => EnvState::Release,
        };
        s.u8(kon_delay);
        s.u16(brr_addr);
        s.u8(hdr);
        s.i16s(blk);
        s.usize(blk_pos);
        s.i32(p1);
        s.i32(p2);
        s.i32s(win);
        s.u32(counter);
        s.i32(out);
    }
}

impl Voice {
    fn new() -> Self {
        Voice {
            env: 0,
            state: EnvState::Release,
            kon_delay: 0,
            brr_addr: 0,
            hdr: 0,
            blk: [0; 16],
            blk_pos: 16,
            p1: 0,
            p2: 0,
            win: [0; 4],
            counter: 0,
            out: 0,
        }
    }
}

#[inline]
fn clamp16(v: i32) -> i32 {
    v.clamp(-32768, 32767)
}

/// Decode one 9-byte BRR block (`hdr` + 8 data bytes) into 16 samples in the
/// 15-bit domain, updating the filter history `p1` (newest) / `p2`.
pub fn brr_decode(hdr: u8, data: &[u8; 8], p1: &mut i32, p2: &mut i32) -> [i16; 16] {
    let range = (hdr >> 4) as u32;
    let filter = (hdr >> 2) & 3;
    let mut out = [0i16; 16];
    for (i, o) in out.iter_mut().enumerate() {
        let byte = data[i >> 1];
        let nib = if i & 1 == 0 { byte >> 4 } else { byte & 15 };
        let mut s = ((nib as i8) << 4 >> 4) as i32;
        s = if range <= 12 {
            (s << range) >> 1
        } else if s < 0 {
            -2048
        } else {
            0
        };
        let (a, b) = (*p1, *p2);
        match filter {
            1 => s += a + ((-a) >> 4),
            2 => s += (a << 1) + ((-(a * 3)) >> 5) - b + (b >> 4),
            3 => s += (a << 1) + ((-(a * 13)) >> 6) - b + ((b * 3) >> 4),
            _ => {}
        }
        let s = ((clamp16(s) as i16) << 1) >> 1;
        *p2 = *p1;
        *p1 = s as i32;
        *o = s;
    }
    out
}

/// One step of the 15-bit noise LFSR.
pub fn noise_step(n: u16) -> u16 {
    ((n >> 1) & 0x3FFF) | (((n ^ (n >> 1)) & 1) << 14)
}

/// Gaussian interpolation of a window (oldest first, 16-bit domain) at phase `i` (0..255).
pub fn gauss_interp(w: &[i32; 4], i: usize) -> i32 {
    let mut o = (GAUSS[0xFF - i] as i32 * w[0]) >> 11;
    o += (GAUSS[0x1FF - i] as i32 * w[1]) >> 11;
    o += (GAUSS[0x100 + i] as i32 * w[2]) >> 11;
    o = o as i16 as i32;
    o += (GAUSS[i] as i32 * w[3]) >> 11;
    clamp16(o) & !1
}

#[derive(Clone, PartialEq)]
pub struct Dsp {
    pub regs: [u8; 128],
    pub voices: [Voice; 8],
    /// Global rate counter (counts down from $77FF).
    pub counter: u16,
    pub noise: u16,
    kon_pending: u8,
    echo_offset: u16,
    echo_length: u16,
    fir_hist: [[i32; 8]; 2],
    fir_pos: usize,
}

impl Default for Dsp {
    fn default() -> Self {
        Self::new()
    }
}

impl Dsp {
    /// Registers and every internal counter, for save states (see `snes-state`).
    pub fn state(&mut self, s: &mut dyn snes_state::Stream) {
        let Dsp {
            regs,
            voices,
            counter,
            noise,
            kon_pending,
            echo_offset,
            echo_length,
            fir_hist,
            fir_pos,
        } = self;
        s.bytes(regs);
        voices.iter_mut().for_each(|v| v.state(s));
        s.u16(counter);
        s.u16(noise);
        s.u8(kon_pending);
        s.u16(echo_offset);
        s.u16(echo_length);
        fir_hist.iter_mut().for_each(|h| s.i32s(h));
        s.usize(fir_pos);
    }
}

impl Dsp {
    pub fn new() -> Self {
        let mut regs = [0u8; 128];
        regs[FLG] = 0xE0;
        Dsp {
            regs,
            voices: std::array::from_fn(|_| Voice::new()),
            counter: 0,
            noise: 0x4000,
            kon_pending: 0,
            echo_offset: 0,
            echo_length: 0,
            fir_hist: [[0; 8]; 2],
            fir_pos: 0,
        }
    }

    /// State as after loading a `.spc` file: the 128 registers, every voice idle, the voices named by KON
    /// starting at the first sample, noise and echo restarted (what a snapshot cannot carry).
    pub fn load_regs(&mut self, regs: &[u8; 128]) {
        *self = Dsp::new();
        self.regs = *regs;
        self.kon_pending = regs[KON];
    }

    pub fn read(&self, addr: u8) -> u8 {
        self.regs[(addr & 0x7F) as usize]
    }

    pub fn write(&mut self, addr: u8, v: u8) {
        if addr >= 0x80 {
            return;
        }
        match addr as usize {
            KON => self.kon_pending |= v,
            ENDX => {
                self.regs[ENDX] = 0;
                return;
            }
            _ => {}
        }
        self.regs[addr as usize] = v;
    }

    /// True when `rate` fires on the current global counter value.
    pub fn rate_event(counter: u16, rate: u8) -> bool {
        if rate == 0 {
            return false;
        }
        let r = rate as usize;
        (counter as u32 + RATE_OFFSET[r] as u32).is_multiple_of(RATE_PERIOD[r] as u32)
    }

    fn step_env(&mut self, v: usize) {
        let base = v << 4;
        let (adsr1, adsr2, gain) = (
            self.regs[base + R_ADSR1],
            self.regs[base + R_ADSR2],
            self.regs[base + R_GAIN],
        );
        let counter = self.counter;
        let vo = &mut self.voices[v];
        if vo.state == EnvState::Release {
            vo.env = (vo.env - 8).max(0);
            return;
        }
        if adsr1 & 0x80 != 0 {
            if vo.state == EnvState::Decay && (vo.env >> 8) == (adsr2 >> 5) as i32 {
                vo.state = EnvState::Sustain;
            }
            let rate = match vo.state {
                EnvState::Attack => (adsr1 & 15) * 2 + 1,
                EnvState::Decay => ((adsr1 >> 4) & 7) * 2 + 16,
                _ => adsr2 & 0x1F,
            };
            if Self::rate_event(counter, rate) {
                if vo.state == EnvState::Attack {
                    vo.env += if rate == 31 { 1024 } else { 32 };
                } else {
                    vo.env -= ((vo.env - 1) >> 8) + 1;
                }
            }
            vo.env = vo.env.clamp(0, 0x7FF);
            if vo.state == EnvState::Attack && vo.env >= 0x7E0 {
                vo.state = EnvState::Decay;
            }
        } else if gain & 0x80 == 0 {
            vo.env = ((gain & 0x7F) as i32) << 4;
        } else if Self::rate_event(counter, gain & 0x1F) {
            match (gain >> 5) & 3 {
                0 => vo.env -= 32,
                1 => vo.env -= ((vo.env - 1) >> 8) + 1,
                2 => vo.env += 32,
                _ => vo.env += if vo.env < 0x600 { 32 } else { 8 },
            }
            vo.env = vo.env.clamp(0, 0x7FF);
        }
    }

    /// Fetch the next BRR sample of voice `v`, decoding blocks as needed.
    fn next_brr(&mut self, ram: &[u8; 65536], v: usize) -> i32 {
        let dir = ((self.regs[DIR] as usize) << 8) + ((self.regs[(v << 4) + R_SRCN] as usize) << 2);
        let vo = &mut self.voices[v];
        if vo.blk_pos == 16 {
            if vo.hdr & 1 != 0 {
                self.regs[ENDX] |= 1 << v;
                if vo.hdr & 2 != 0 {
                    vo.brr_addr = rd16(ram, dir + 2);
                } else {
                    vo.state = EnvState::Release;
                    vo.env = 0;
                    vo.brr_addr = rd16(ram, dir + 2);
                }
            }
            let a = vo.brr_addr as usize;
            vo.hdr = ram[a];
            let mut data = [0u8; 8];
            for (k, d) in data.iter_mut().enumerate() {
                *d = ram[(a + 1 + k) & 0xFFFF];
            }
            vo.blk = brr_decode(vo.hdr, &data, &mut vo.p1, &mut vo.p2);
            vo.brr_addr = vo.brr_addr.wrapping_add(9);
            vo.blk_pos = 0;
        }
        let s = vo.blk[vo.blk_pos] as i32;
        vo.blk_pos += 1;
        s << 1
    }

    fn start_voice(&mut self, ram: &[u8; 65536], v: usize) {
        let dir = ((self.regs[DIR] as usize) << 8) + ((self.regs[(v << 4) + R_SRCN] as usize) << 2);
        let vo = &mut self.voices[v];
        vo.brr_addr = rd16(ram, dir);
        vo.hdr = 0;
        vo.blk_pos = 16;
        vo.p1 = 0;
        vo.p2 = 0;
        vo.win = [0; 4];
        vo.counter = 0;
        vo.env = 0;
        vo.state = EnvState::Attack;
        // Hardware prefetch: the BRR decoder fills the four-sample interpolation buffer during the key-on delay, so the
        // first output is the Gaussian at phase 0 over samples 0..3, centred on the second BRR sample.
        for _ in 0..4 {
            let s = self.next_brr(ram, v);
            let w = &mut self.voices[v].win;
            *w = [w[1], w[2], w[3], s];
        }
    }

    /// Produce one stereo sample, reading/writing `ram` for BRR data and echo.
    pub fn sample(&mut self, ram: &mut [u8; 65536]) -> (i16, i16) {
        self.counter = if self.counter == 0 {
            0x77FF
        } else {
            self.counter - 1
        };
        let flg = self.regs[FLG];
        if Self::rate_event(self.counter, flg & 0x1F) {
            self.noise = noise_step(self.noise);
        }
        let koff = self.regs[KOFF];
        let (pmon, non, eon) = (self.regs[PMON], self.regs[NON], self.regs[EON]);
        let kon = std::mem::take(&mut self.kon_pending);
        let (mut main_l, mut main_r, mut echo_l, mut echo_r) = (0i32, 0i32, 0i32, 0i32);
        let mut prev_out = 0i32;
        for v in 0..8 {
            let bit = 1u8 << v;
            let base = v << 4;
            if flg & 0x80 != 0 {
                self.voices[v].state = EnvState::Release;
                self.voices[v].env = 0;
            } else if koff & bit != 0 && self.voices[v].kon_delay == 0 {
                self.voices[v].state = EnvState::Release;
            }
            if kon & bit != 0 {
                self.voices[v].kon_delay = 5;
                self.regs[ENDX] &= !bit;
            }
            if self.voices[v].kon_delay > 0 {
                self.voices[v].kon_delay -= 1;
                if self.voices[v].kon_delay == 0 {
                    self.start_voice(ram, v);
                } else {
                    self.voices[v].env = 0;
                }
                self.voices[v].out = 0;
                self.regs[base + R_ENVX] = 0;
                self.regs[base + R_OUTX] = 0;
                prev_out = 0;
                continue;
            }
            self.step_env(v);
            let mut pitch =
                self.regs[base + R_PL] as i32 | ((self.regs[base + R_PH] & 0x3F) as i32) << 8;
            if pmon & bit != 0 && v > 0 {
                pitch = ((pitch * ((prev_out >> 5) + 0x400)) >> 10).clamp(0, 0x3FFF);
            }
            let vo = &self.voices[v];
            let env = vo.env;
            let mut s = gauss_interp(&vo.win, ((vo.counter >> 4) & 0xFF) as usize);
            if non & bit != 0 {
                s = ((self.noise << 1) as i16) as i32;
            }
            let out = (s * env) >> 11;
            self.voices[v].out = out;
            self.regs[base + R_ENVX] = (env >> 4) as u8;
            self.regs[base + R_OUTX] = (out >> 8) as u8;
            prev_out = out;
            let l = (out * self.regs[base + R_VOLL] as i8 as i32) >> 7;
            let r = (out * self.regs[base + R_VOLR] as i8 as i32) >> 7;
            main_l = clamp16(main_l + l);
            main_r = clamp16(main_r + r);
            if eon & bit != 0 {
                echo_l = clamp16(echo_l + l);
                echo_r = clamp16(echo_r + r);
            }
            // Advance the pitch counter and pull in new BRR samples.
            let c = (self.voices[v].counter & 0xFFF) + pitch as u32;
            self.voices[v].counter = c & 0xFFF;
            for _ in 0..(c >> 12) {
                let s = self.next_brr(ram, v);
                let w = &mut self.voices[v].win;
                *w = [w[1], w[2], w[3], s];
            }
        }

        // Echo
        if self.echo_offset == 0 {
            self.echo_length = ((self.regs[EDL] & 15) as u16) << 11;
        }
        let addr = (((self.regs[ESA] as usize) << 8) + self.echo_offset as usize) & 0xFFFF;
        let rd = |a: usize| -> i32 {
            i16::from_le_bytes([ram[a & 0xFFFF], ram[(a + 1) & 0xFFFF]]) as i32
        };
        let (el, er) = (rd(addr) >> 1, rd(addr + 2) >> 1);
        self.fir_hist[0][self.fir_pos] = el;
        self.fir_hist[1][self.fir_pos] = er;
        self.fir_pos = (self.fir_pos + 1) & 7;
        let mut fir = [0i32; 2];
        for (ch, f) in fir.iter_mut().enumerate() {
            let mut sum = 0i32;
            for k in 0..8 {
                // k = 0 is the oldest sample, k = 7 the newest.
                let h = self.fir_hist[ch][(self.fir_pos + k) & 7];
                sum += (h * self.regs[(k << 4) + 0x0F] as i8 as i32) >> 6;
                if k == 6 {
                    sum = sum as i16 as i32;
                }
            }
            *f = clamp16(sum) & !1;
        }
        if flg & 0x20 == 0 {
            let efb = self.regs[EFB] as i8 as i32;
            let wl = clamp16(echo_l + ((fir[0] * efb) >> 7)) & !1;
            let wr = clamp16(echo_r + ((fir[1] * efb) >> 7)) & !1;
            let l = (wl as i16).to_le_bytes();
            let r = (wr as i16).to_le_bytes();
            for (k, b) in [l[0], l[1], r[0], r[1]].into_iter().enumerate() {
                ram[(addr + k) & 0xFFFF] = b;
            }
        }
        self.echo_offset += 4;
        if self.echo_offset >= self.echo_length {
            self.echo_offset = 0;
        }

        if flg & 0x40 != 0 {
            return (0, 0);
        }
        let mix = |main: i32, mvol: usize, f: i32, evol: usize| -> i16 {
            let m = (main * self.regs[mvol] as i8 as i32) >> 7;
            let e = (f * self.regs[evol] as i8 as i32) >> 7;
            clamp16(m + e) as i16
        };
        (
            mix(main_l, MVOLL, fir[0], EVOLL),
            mix(main_r, MVOLR, fir[1], EVOLR),
        )
    }
}

fn rd16(ram: &[u8; 65536], a: usize) -> u16 {
    ram[a & 0xFFFF] as u16 | (ram[(a + 1) & 0xFFFF] as u16) << 8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(n: &[u8; 16]) -> [u8; 8] {
        let mut d = [0u8; 8];
        for i in 0..8 {
            d[i] = n[2 * i] << 4 | n[2 * i + 1];
        }
        d
    }

    #[test]
    fn brr_filter0_and_range() {
        let mut nib = [0u8; 16];
        nib[..4].copy_from_slice(&[0x7, 0x8, 0xF, 0x1]);
        let (mut p1, mut p2) = (0, 0);
        let o = brr_decode(0x40, &pack(&nib), &mut p1, &mut p2);
        assert_eq!(&o[..5], &[56, -64, -8, 8, 0]);
        assert_eq!((p1, p2), (0, 0));
        // range 0 halves (arithmetic shift): -1 -> -1, 7 -> 3
        let mut nib = [0u8; 16];
        nib[..2].copy_from_slice(&[0xF, 0x7]);
        let o = brr_decode(0x00, &pack(&nib), &mut 0, &mut 0);
        assert_eq!(&o[..2], &[-1, 3]);
        // range 13..15: -2048 or 0
        let mut nib = [0u8; 16];
        nib[..2].copy_from_slice(&[0x8, 0x7]);
        let o = brr_decode(0xD0, &pack(&nib), &mut 0, &mut 0);
        assert_eq!(&o[..2], &[-2048, 0]);
    }

    #[test]
    fn brr_filter1() {
        let mut nib = [0u8; 16];
        nib[0] = 2;
        let (mut p1, mut p2) = (100, 0);
        let o = brr_decode(0x04, &pack(&nib), &mut p1, &mut p2);
        // 1 + 100 + floor(-100/16) = 94 ; 0 + 94 + floor(-94/16) = 88
        assert_eq!(&o[..2], &[94, 88]);
    }

    #[test]
    fn brr_filter2() {
        let (mut p1, mut p2) = (64, 32);
        let o = brr_decode(0x08, &pack(&[0; 16]), &mut p1, &mut p2);
        // 128 + floor(-192/32) - 32 + 32/16 = 92 ; 184 + floor(-276/32) - 64 + 4 = 115
        assert_eq!(&o[..2], &[92, 115]);
    }

    #[test]
    fn brr_filter3() {
        let (mut p1, mut p2) = (64, 32);
        let o = brr_decode(0x0C, &pack(&[0; 16]), &mut p1, &mut p2);
        // 128 + floor(-832/64) - 32 + 96/16 = 89 ; 178 + floor(-1157/64) - 64 + 192/16 = 107
        assert_eq!(&o[..2], &[89, 107]);
    }

    #[test]
    fn brr_clamps_and_wraps_to_15_bit() {
        // large positive history through filter 3 saturates to 16 bit then wraps at 15 bit
        let (mut p1, mut p2) = (16000, 16000);
        let o = brr_decode(0x0C, &pack(&[7; 16]), &mut p1, &mut p2);
        for s in o {
            assert!((-16384..=16383).contains(&(s as i32)));
        }
    }

    #[test]
    fn rate_tables() {
        assert_eq!(RATE_PERIOD.len(), 32);
        assert_eq!(RATE_OFFSET.len(), 32);
        for rate in 1..32u8 {
            let n = (0..0x7800u32)
                .filter(|&c| Dsp::rate_event(c as u16, rate))
                .count() as u32;
            assert_eq!(n, 0x7800 / RATE_PERIOD[rate as usize] as u32, "rate {rate}");
        }
        assert!(!Dsp::rate_event(0, 0));
        assert!(Dsp::rate_event(123, 31));
    }

    #[test]
    fn gauss_kernel_normalised() {
        assert_eq!(GAUSS.len(), 512);
        for i in 0..256 {
            let s = GAUSS[0xFF - i] as i32
                + GAUSS[0x1FF - i] as i32
                + GAUSS[0x100 + i] as i32
                + GAUSS[i] as i32;
            assert!((0x7FD..=0x802).contains(&s), "i={i} sum={s:#x}");
        }
    }

    #[test]
    fn gauss_constant_sample() {
        for &c in &[0x2000i32, -0x2000, 14336 * 2] {
            for i in [0usize, 1, 100, 255] {
                let o = gauss_interp(&[c; 4], i);
                assert!((o - c).abs() <= c.abs() / 512 + 6, "c={c} i={i} o={o}");
            }
        }
    }

    #[test]
    fn noise_lfsr() {
        let mut n = 0x4000u16;
        let mut seq = vec![];
        for _ in 0..4 {
            n = noise_step(n);
            seq.push(n);
        }
        assert_eq!(seq, [0x2000, 0x1000, 0x0800, 0x0400]);
        // after 13 shifts only bit 1 is set: feedback = bit0 ^ bit1 = 1 re-enters at bit 14
        let mut n = 0x4000u16;
        for _ in 0..13 {
            n = noise_step(n);
        }
        assert_eq!(n, 2);
        assert_eq!(noise_step(n), 0x4001);
        // maximal length
        let start = 0x4000u16;
        let mut n = start;
        let mut period = 0;
        loop {
            n = noise_step(n);
            period += 1;
            if n == start {
                break;
            }
        }
        assert_eq!(period, 32767);
    }

    fn setup_voice(ram: &mut [u8; 65536], dsp: &mut Dsp) {
        // DIR=$03 -> entry 0 at $0300: start=loop=$0400; one looping block of +3584
        ram[0x300..0x304].copy_from_slice(&[0x00, 0x04, 0x00, 0x04]);
        ram[0x400] = 0xA3; // range 10, filter 0, loop+end
        for b in &mut ram[0x401..0x409] {
            *b = 0x77;
        }
        for (r, v) in [
            (DIR, 3),
            (FLG, 0x20),
            (MVOLL, 0x7F),
            (MVOLR, 0x7F),
            (R_VOLL, 0x7F),
            (R_VOLR, 0x7F),
            (R_PL, 0x00),
            (R_PH, 0x10),
            (R_ADSR1, 0x00),
            (R_GAIN, 0x7F),
        ] {
            dsp.write(r as u8, v);
        }
    }

    #[test]
    fn key_on_delay_is_five_samples() {
        let mut ram = Box::new([0u8; 65536]);
        let mut dsp = Dsp::new();
        setup_voice(&mut ram, &mut dsp);
        assert_eq!(dsp.sample(&mut ram), (0, 0));
        dsp.write(KON as u8, 1);
        let mut first = None;
        for n in 0..30 {
            let (l, _) = dsp.sample(&mut ram);
            if l != 0 && first.is_none() {
                first = Some(n);
            }
        }
        assert_eq!(first, Some(5));
        assert_eq!(dsp.read(ENDX as u8) & 1, 1);
    }

    #[test]
    fn first_output_interpolates_the_first_four_brr_samples() {
        let mut ram = Box::new([0u8; 65536]);
        let mut dsp = Dsp::new();
        setup_voice(&mut ram, &mut dsp);
        // range 12, filter 0: samples 0, 4<<11, 0, 0, ... (second nibble pair is the second sample)
        ram[0x400] = 0xC3;
        ram[0x401..0x409].copy_from_slice(&[0x04, 0x00, 0x00, 0x00, 0, 0, 0, 0]);
        dsp.write(R_VOLL as u8, 0x7F);
        dsp.write(KON as u8, 1);
        let first = (0..20)
            .map(|_| dsp.sample(&mut ram).0)
            .find(|&l| l != 0)
            .expect("voice must sound");
        // Hardware rule: window = [s0, s1, s2, s3] at phase 0, weights G[255], G[511], G[256], G[0]; s1 = 4<<11 (x2 domain).
        let s1 = 2 * (4 << 11);
        let g = gauss_interp(&[0, s1, 0, 0], 0);
        let env = 0x7F0;
        let out = ((g * env) >> 11) as i32;
        let l = clamp16(((out * 0x7F) >> 7) as i32);
        let expect = ((l * 0x7F) >> 7) as i16;
        assert_eq!(first, expect);
    }

    #[test]
    fn adsr_attack_decay_sustain_release() {
        let mut ram = Box::new([0u8; 65536]);
        let mut dsp = Dsp::new();
        setup_voice(&mut ram, &mut dsp);
        // attack rate 15 (rate 31: +1024/sample), decay rate 7, sustain level 3, sustain rate 0
        dsp.write(R_ADSR1 as u8, 0x80 | 0x70 | 0x0F);
        dsp.write(R_ADSR2 as u8, 0x60);
        dsp.write(KON as u8, 1);
        for _ in 0..7 {
            dsp.sample(&mut ram);
        }
        assert_eq!(dsp.voices[0].env, 0x7FF);
        for _ in 0..40000 {
            dsp.sample(&mut ram);
        }
        assert_eq!(dsp.voices[0].state, EnvState::Sustain);
        assert_eq!(dsp.voices[0].env >> 8, 3);
        dsp.write(KOFF as u8, 1);
        for _ in 0..200 {
            dsp.sample(&mut ram);
        }
        assert_eq!(dsp.voices[0].env, 0);
    }

    #[test]
    fn echo_fir_impulse() {
        let mut ram = Box::new([0u8; 65536]);
        let mut dsp = Dsp::new();
        // ESA=$10 EDL=0 -> the 4-byte buffer at $1000 is re-read every sample
        for (r, v) in [
            (ESA, 0x10),
            (EDL, 0),
            (FLG, 0x00),
            (EVOLL, 0x40),
            (EVOLR, 0x40),
            (EFB, 0),
            (0x7F, 0x40),
            (0x6F, 0x20),
        ] {
            dsp.write(r as u8, v);
        }
        ram[0x1000..0x1002].copy_from_slice(&0x4000i16.to_le_bytes());
        // impulse is the newest FIR input first (tap 7 = $40), then tap 6 ($20)
        let (l0, r0) = dsp.sample(&mut ram);
        let (l1, _) = dsp.sample(&mut ram);
        let (l2, _) = dsp.sample(&mut ram);
        assert_eq!(l0, 0x1000); // (0x2000*0x40>>6) * 0x40 >> 7
        assert_eq!(r0, 0);
        assert_eq!(l1, 0x800); // (0x2000*0x20>>6) * 0x40 >> 7
        assert_eq!(l2, 0);
    }

    #[test]
    fn echo_feedback_recirculates() {
        let mut ram = Box::new([0u8; 65536]);
        let mut dsp = Dsp::new();
        for (r, v) in [
            (ESA, 0x10),
            (EDL, 0),
            (FLG, 0x00),
            (EVOLL, 0x7F),
            (EFB, 0x40),
            (0x7F, 0x40),
        ] {
            dsp.write(r as u8, v);
        }
        ram[0x1000..0x1002].copy_from_slice(&0x4000i16.to_le_bytes());
        // FIR with only the newest tap at 1/1: fir = in; written back = fir*efb>>7 = in/2
        dsp.sample(&mut ram);
        assert_eq!(i16::from_le_bytes([ram[0x1000], ram[0x1001]]), 0x1000);
        dsp.sample(&mut ram);
        assert_eq!(i16::from_le_bytes([ram[0x1000], ram[0x1001]]), 0x0400);
    }

    #[test]
    fn mute_flag_silences_output() {
        let mut ram = Box::new([0u8; 65536]);
        let mut dsp = Dsp::new();
        setup_voice(&mut ram, &mut dsp);
        dsp.write(KON as u8, 1);
        dsp.write(FLG as u8, 0x60);
        for _ in 0..20 {
            assert_eq!(dsp.sample(&mut ram), (0, 0));
        }
    }
}
