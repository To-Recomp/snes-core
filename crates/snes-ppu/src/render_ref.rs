//! Straightforward per-pixel scanline renderer kept as the oracle for the optimized `render.rs` (tests only).

use crate::{Ppu, HEIGHT, WIDTH};

/// One layer's pixels for the line. `pri` is 0 for transparent, otherwise `priority + 1`
/// (bit 7 set on OBJ pixels that take part in color math).
struct Line {
    color: [u16; 512],
    pri: [u8; 512],
    /// Pixels are stored per 512-wide hi-res column instead of per screen pixel.
    hi: bool,
}

impl Line {
    const fn new() -> Self {
        Line {
            color: [0; 512],
            pri: [0; 512],
            hi: false,
        }
    }
}

#[derive(Clone, Copy)]
struct Pick {
    /// 0-3 BG1-4, 4 OBJ, 5 backdrop.
    layer: u8,
    color: u16,
    math: bool,
}

/// Front-to-back (layer, priority) lists. Layers: 0-3 BG, 4 OBJ.
const ORD_M0: &[(u8, u8)] = &[
    (4, 3),
    (0, 1),
    (1, 1),
    (4, 2),
    (0, 0),
    (1, 0),
    (4, 1),
    (2, 1),
    (3, 1),
    (4, 0),
    (2, 0),
    (3, 0),
];
const ORD_M1: &[(u8, u8)] = &[
    (4, 3),
    (0, 1),
    (1, 1),
    (4, 2),
    (0, 0),
    (1, 0),
    (4, 1),
    (2, 1),
    (4, 0),
    (2, 0),
];
const ORD_M1_BG3: &[(u8, u8)] = &[
    (2, 1),
    (4, 3),
    (0, 1),
    (1, 1),
    (4, 2),
    (0, 0),
    (1, 0),
    (4, 1),
    (4, 0),
    (2, 0),
];
const ORD_M2: &[(u8, u8)] = &[
    (4, 3),
    (0, 1),
    (4, 2),
    (1, 1),
    (4, 1),
    (0, 0),
    (4, 0),
    (1, 0),
];
const ORD_M6: &[(u8, u8)] = &[(4, 3), (0, 1), (4, 2), (4, 1), (0, 0), (4, 0)];
const ORD_M7: &[(u8, u8)] = &[(4, 3), (4, 2), (4, 1), (0, 0), (4, 0)];
const ORD_M7X: &[(u8, u8)] = &[(4, 3), (4, 2), (1, 1), (4, 1), (0, 0), (4, 0), (1, 0)];

/// Bits per pixel of each BG in modes 0-6 (0 = BG absent).
const BPP: [[u8; 4]; 7] = [
    [2, 2, 2, 2],
    [4, 4, 2, 0],
    [4, 4, 0, 0],
    [8, 4, 0, 0],
    [8, 2, 0, 0],
    [4, 2, 0, 0],
    [4, 0, 0, 0],
];

/// OBJ (small w, small h, large w, large h) per OBSEL size field.
const OBJ_SIZES: [(u8, u8, u8, u8); 8] = [
    (8, 8, 16, 16),
    (8, 8, 32, 32),
    (8, 8, 64, 64),
    (16, 16, 32, 32),
    (16, 16, 64, 64),
    (32, 32, 64, 64),
    (16, 32, 32, 64),
    (16, 32, 32, 32),
];

fn sign13(v: u16) -> i32 {
    (((v << 3) as i16) >> 3) as i32
}

/// BGR555 to 8-bit channels after master brightness (0..=15).
fn expand(c: u16, bright: u32) -> [u32; 3] {
    let ch = |v: u32| {
        let v = v * bright / 15;
        (v << 3) | (v >> 2)
    };
    [
        ch((c & 31) as u32),
        ch(((c >> 5) & 31) as u32),
        ch(((c >> 10) & 31) as u32),
    ]
}

impl Ppu {
    pub(crate) fn ref_render(&mut self, y: u16, fb: &mut [u32]) {
        if y == 0 || y as usize > HEIGHT {
            return;
        }
        let row = (y - 1) as usize;
        let out = &mut fb[row * WIDTH..row * WIDTH + WIDTH];
        if self.inidisp & 0x80 != 0 {
            out.fill(0);
            return;
        }
        let mode = self.bgmode & 7;
        let hires_bg = mode == 5 || mode == 6;
        let wide = hires_bg || self.setini & 8 != 0;
        let ncols = if wide { 512 } else { 256 };
        let need = self.tm | self.ts;

        let mut lines = [
            Line::new(),
            Line::new(),
            Line::new(),
            Line::new(),
            Line::new(),
        ];
        if mode == 7 {
            self.ref_render_mode7(y, need, &mut lines);
        } else {
            for bg in 0..4 {
                if need & (1 << bg) != 0 && BPP[mode as usize][bg] != 0 {
                    self.ref_render_bg(bg, y, &mut lines[bg]);
                }
            }
        }
        if need & 0x10 != 0 {
            let (o, rng, time) = self.ref_render_obj(y);
            lines[4] = o;
            self.range_over |= rng;
            self.time_over |= time;
        }

        // Window masks (true = masked out / inside the combined window) for BG1-4, OBJ, color.
        let mut win = [[false; 256]; 6];
        for (l, w) in win.iter_mut().enumerate() {
            self.ref_window_line(l, w);
        }
        let mut main_en = [0u8; 256];
        let mut sub_en = [0u8; 256];
        for x in 0..256 {
            let mut m = 0u8;
            let mut s = 0u8;
            for (l, w) in win.iter().enumerate().take(5) {
                let b = 1u8 << l;
                if self.tm & b != 0 && !(self.tmw & b != 0 && w[x]) {
                    m |= b;
                }
                if self.ts & b != 0 && !(self.tsw & b != 0 && w[x]) {
                    s |= b;
                }
            }
            main_en[x] = m;
            sub_en[x] = s;
        }

        let order: &[(u8, u8)] = match mode {
            0 => ORD_M0,
            1 => {
                if self.bgmode & 8 != 0 {
                    ORD_M1_BG3
                } else {
                    ORD_M1
                }
            }
            2..=5 => ORD_M2,
            6 => ORD_M6,
            _ => {
                if self.setini & 0x40 != 0 {
                    ORD_M7X
                } else {
                    ORD_M7
                }
            }
        };

        let bright = (self.inidisp & 15) as u32;
        let fixed =
            (self.fixed[0] as u16) | (self.fixed[1] as u16) << 5 | (self.fixed[2] as u16) << 10;
        let mut cols = [[0u32; 3]; 512];
        for (c, slot) in cols.iter_mut().enumerate().take(ncols) {
            let x = if wide { c >> 1 } else { c };
            // In hi-res output the odd (right) column is the main screen, the even (left) column the subscreen.
            let (m_en, s_en) = if wide && c & 1 == 0 {
                (sub_en[x], main_en[x])
            } else {
                (main_en[x], sub_en[x])
            };
            let main = self.ref_pick(order, &lines, c, x, m_en, fixed, false);
            let col = if self.cgadsub & 0x3F == 0 {
                self.ref_blend_none(main, win[5][x])
            } else {
                let sub = self.ref_pick(order, &lines, c, x, s_en, fixed, true);
                self.ref_blend(main, sub, win[5][x], fixed)
            };
            *slot = expand(col, bright);
        }
        for x in 0..256 {
            let p = if wide {
                let (a, b) = (cols[2 * x], cols[2 * x + 1]);
                [(a[0] + b[0]) / 2, (a[1] + b[1]) / 2, (a[2] + b[2]) / 2]
            } else {
                cols[x]
            };
            out[x] = (p[0] << 16) | (p[1] << 8) | p[2];
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ref_pick(
        &self,
        order: &[(u8, u8)],
        lines: &[Line; 5],
        c: usize,
        x: usize,
        en: u8,
        fixed: u16,
        sub: bool,
    ) -> Pick {
        for &(l, p) in order {
            if en & (1 << l) == 0 {
                continue;
            }
            let line = &lines[l as usize];
            let i = if line.hi { c } else { x };
            if line.pri[i] & 0x7F == p + 1 {
                return Pick {
                    layer: l,
                    color: line.color[i],
                    math: l != 4 || line.pri[i] & 0x80 != 0,
                };
            }
        }
        Pick {
            layer: 5,
            color: if sub { fixed } else { self.cgram[0] },
            math: true,
        }
    }

    fn ref_blend_none(&self, main: Pick, in_cwin: bool) -> u16 {
        if self.ref_clip_black(in_cwin) {
            0
        } else {
            main.color
        }
    }

    fn ref_clip_black(&self, in_cwin: bool) -> bool {
        match self.cgwsel >> 6 {
            0 => false,
            1 => !in_cwin,
            2 => in_cwin,
            _ => true,
        }
    }

    fn ref_blend(&self, main: Pick, sub: Pick, in_cwin: bool, fixed: u16) -> u16 {
        let m = if self.ref_clip_black(in_cwin) {
            0
        } else {
            main.color
        };
        let prevent = match (self.cgwsel >> 4) & 3 {
            0 => false,
            1 => !in_cwin,
            2 => in_cwin,
            _ => true,
        };
        if prevent || !main.math || self.cgadsub & (1 << main.layer) == 0 {
            return m;
        }
        let use_sub = self.cgwsel & 2 != 0;
        let (s, halve_ok) = if use_sub {
            (sub.color, sub.layer != 5)
        } else {
            (fixed, true)
        };
        let halve = self.cgadsub & 0x40 != 0 && halve_ok;
        let subtract = self.cgadsub & 0x80 != 0;
        let mut r = 0u16;
        for ch in 0..3 {
            let a = ((m >> (5 * ch)) & 31) as i32;
            let b = ((s >> (5 * ch)) & 31) as i32;
            let mut v = if subtract { a - b } else { a + b };
            if v < 0 {
                v = 0;
            }
            if halve {
                v >>= 1;
            }
            if v > 31 {
                v = 31;
            }
            r |= (v as u16) << (5 * ch);
        }
        r
    }

    /// Combined window state for layer `l` (0-3 BG, 4 OBJ, 5 color) across screen x.
    fn ref_window_line(&self, l: usize, w: &mut [bool; 256]) {
        let sel = match l {
            0 => self.w12sel & 15,
            1 => self.w12sel >> 4,
            2 => self.w34sel & 15,
            3 => self.w34sel >> 4,
            4 => self.wobjsel & 15,
            _ => self.wobjsel >> 4,
        };
        let logic = match l {
            0..=3 => (self.wbglog >> (2 * l)) & 3,
            4 => self.wobjlog & 3,
            _ => (self.wobjlog >> 2) & 3,
        };
        let en1 = sel & 2 != 0;
        let en2 = sel & 8 != 0;
        for (x, o) in w.iter_mut().enumerate() {
            let x = x as u8;
            let w1 = (x >= self.wh[0] && x <= self.wh[1]) ^ (sel & 1 != 0);
            let w2 = (x >= self.wh[2] && x <= self.wh[3]) ^ (sel & 4 != 0);
            *o = match (en1, en2) {
                (false, false) => false,
                (true, false) => w1,
                (false, true) => w2,
                (true, true) => match logic {
                    0 => w1 | w2,
                    1 => w1 & w2,
                    2 => w1 ^ w2,
                    _ => !(w1 ^ w2),
                },
            };
        }
    }

    fn ref_map_entry(&self, base: usize, size: u8, tx: usize, ty: usize) -> u16 {
        let wide = size & 1 != 0;
        let tall = size & 2 != 0;
        let tx = tx & if wide { 63 } else { 31 };
        let ty = ty & if tall { 63 } else { 31 };
        let mut a = base + ((ty & 31) << 5) + (tx & 31);
        if tx & 32 != 0 {
            a += 0x400;
        }
        if ty & 32 != 0 {
            a += if wide { 0x800 } else { 0x400 };
        }
        self.vram[a & 0x7FFF]
    }

    fn ref_render_bg(&self, bg: usize, y: u16, line: &mut Line) {
        let mode = (self.bgmode & 7) as usize;
        let bpp = BPP[mode][bg] as usize;
        let hires = mode == 5 || mode == 6;
        line.hi = hires;
        let cols = if hires { 512 } else { 256 };
        let chr = (self.bgnba[bg] as usize) << 12;
        let sc = self.bgsc[bg];
        let base = ((sc & 0xFC) as usize) << 8;
        let size = sc & 3;
        let big = self.bgmode & (0x10 << bg) != 0;
        let tw = if hires || big { 16 } else { 8 };
        let th = if big { 16 } else { 8 };
        let mos = if self.mosaic & (1 << bg) != 0 {
            (self.mosaic >> 4) as usize + 1
        } else {
            1
        };
        let yi = y as usize;
        let ym = yi - (yi - 1) % mos;
        let yv = if self.setini & 1 != 0 && hires {
            ym * 2 + self.field as usize
        } else {
            ym
        };
        let opt = (mode == 2 || mode == 4 || mode == 6) && bg < 2;
        let hof = self.hofs[bg] as usize;
        let vof = self.vofs[bg] as usize;
        let direct = self.cgwsel & 1 != 0 && bpp == 8;
        let (osc, obase) = (self.bgsc[2] & 3, ((self.bgsc[2] & 0xFC) as usize) << 8);

        for c in 0..cols {
            let (xs, sub) = if hires { (c >> 1, c & 1) } else { (c, 0) };
            let xm = xs - xs % mos;
            let (mut h, mut v) = (hof, vof);
            if opt {
                let t = (xm + (hof & 7)) >> 3;
                if t >= 1 {
                    let col = (t - 1) + (self.hofs[2] as usize >> 3);
                    let rowo = self.vofs[2] as usize >> 3;
                    let bit = 0x2000u16 << bg;
                    let (he, ve) = if mode == 4 {
                        let e = self.ref_map_entry(obase, osc, col, rowo);
                        if e & 0x8000 != 0 {
                            (0, e)
                        } else {
                            (e, 0)
                        }
                    } else {
                        (
                            self.ref_map_entry(obase, osc, col, rowo),
                            self.ref_map_entry(obase, osc, col, rowo + 1),
                        )
                    };
                    if he & bit != 0 {
                        h = (he as usize & 0x3F8) | (hof & 7);
                    }
                    if ve & bit != 0 {
                        v = ve as usize & 0x3FF;
                    }
                }
            }
            let px = if hires { (xm + h) * 2 + sub } else { xm + h };
            let py = yv + v;
            let e = self.ref_map_entry(base, size, px / tw, py / th) as usize;
            let (mut ix, mut iy) = (px % tw, py % th);
            if e & 0x4000 != 0 {
                ix = tw - 1 - ix;
            }
            if e & 0x8000 != 0 {
                iy = th - 1 - iy;
            }
            let chr_n = ((e & 0x3FF) + (ix >> 3) + ((iy >> 3) << 4)) & 0x3FF;
            let a = chr + chr_n * bpp * 4 + (iy & 7);
            let bit = 7 - (ix & 7);
            let mut p = 0usize;
            for k in 0..bpp / 2 {
                let w = self.vram[(a + k * 8) & 0x7FFF] as usize;
                p |= (((w >> bit) & 1) | (((w >> (8 + bit)) & 1) << 1)) << (2 * k);
            }
            if p == 0 {
                line.pri[c] = 0;
                continue;
            }
            let pal = (e >> 10) & 7;
            let color = if direct {
                direct_color(p as u8, pal as u8)
            } else {
                let idx = match bpp {
                    2 => (if mode == 0 { bg * 32 } else { 0 }) + pal * 4 + p,
                    4 => pal * 16 + p,
                    _ => p,
                };
                self.cgram[idx & 255]
            };
            line.color[c] = color;
            line.pri[c] = 1 + ((e >> 13) & 1) as u8;
        }
    }

    fn ref_render_mode7(&self, y: u16, need: u8, lines: &mut [Line; 5]) {
        let ext = self.setini & 0x40 != 0;
        let want1 = need & 1 != 0;
        let want2 = ext && need & 2 != 0;
        if !want1 && !want2 {
            return;
        }
        let a = self.m7a as i16 as i32;
        let b = self.m7b as i16 as i32;
        let c = self.m7c as i16 as i32;
        let d = self.m7d as i16 as i32;
        let cx = sign13(self.m7x);
        let cy = sign13(self.m7y);
        let clip = |v: i32| {
            if v & 0x2000 != 0 {
                v | !0x3FF
            } else {
                v & 0x3FF
            }
        };
        let hx = clip(sign13(self.m7hofs) - cx);
        let vy = clip(sign13(self.m7vofs) - cy);
        let hflip = self.m7sel & 1 != 0;
        let vflip = self.m7sel & 2 != 0;
        let outside = self.m7sel >> 6;
        let direct = self.cgwsel & 1 != 0;

        let mos_size = |bg: usize| {
            if self.mosaic & (1 << bg) != 0 {
                (self.mosaic >> 4) as i32 + 1
            } else {
                1
            }
        };
        for (bg, want) in [(0usize, want1), (1usize, want2)] {
            if !want {
                continue;
            }
            let mos = mos_size(bg);
            let yi = y as i32;
            let ym = yi - (yi - 1) % mos;
            let sy = if vflip { 255 - ym } else { ym };
            let line = &mut lines[bg];
            for x in 0..256i32 {
                let xm = x - x % mos;
                let sx = if hflip { 255 - xm } else { xm };
                let xp = ((a * hx) & !63) + ((b * vy) & !63) + b * sy + (cx << 8) + a * sx;
                let yp = ((c * hx) & !63) + ((d * vy) & !63) + d * sy + (cy << 8) + c * sx;
                let (mut tx, mut ty) = (xp >> 8, yp >> 8);
                let out_of_range = (tx | ty) & !0x3FF != 0;
                let texel = if out_of_range && outside == 2 {
                    0
                } else {
                    let tile = if out_of_range && outside == 3 {
                        0
                    } else {
                        tx &= 0x3FF;
                        ty &= 0x3FF;
                        self.vram[((ty >> 3) * 128 + (tx >> 3)) as usize & 0x7FFF] as usize & 0xFF
                    };
                    (self.vram[(tile * 64 + (ty as usize & 7) * 8 + (tx as usize & 7)) & 0x7FFF]
                        >> 8) as u8
                };
                let i = x as usize;
                if bg == 0 {
                    if texel == 0 {
                        line.pri[i] = 0;
                    } else {
                        line.color[i] = if direct {
                            direct_color(texel, 0)
                        } else {
                            self.cgram[texel as usize]
                        };
                        line.pri[i] = 1;
                    }
                } else {
                    let t = texel & 0x7F;
                    if t == 0 {
                        line.pri[i] = 0;
                    } else {
                        line.color[i] = self.cgram[t as usize];
                        line.pri[i] = 1 + (texel >> 7);
                    }
                }
            }
        }
    }

    /// Evaluate and draw sprites for scanline `y`. Returns (line, range over, time over).
    fn ref_render_obj(&self, y: u16) -> (Line, bool, bool) {
        let mut line = Line::new();
        let mut range_over = false;
        let mut time_over = false;
        let (sw, sh, lw, lh) = OBJ_SIZES[(self.obsel >> 5) as usize];
        let name_base = ((self.obsel & 7) as usize) << 13;
        let name_gap = (((self.obsel >> 3) & 3) as usize + 1) << 12;
        let first = if self.oam_rotate {
            (self.oam_reload >> 1) as usize & 0x7F
        } else {
            0
        };

        let mut found = [(0usize, 0i32, 0u8, 0u8); 32];
        let mut nfound = 0;
        for k in 0..128 {
            let i = (first + k) & 0x7F;
            let hi = self.oam[512 + (i >> 2)] >> ((i & 3) * 2);
            let large = hi & 2 != 0;
            let (w, h) = if large { (lw, lh) } else { (sw, sh) };
            let mut x = self.oam[i * 4] as i32 | ((hi & 1) as i32) << 8;
            if x >= 256 {
                x -= 512;
            }
            let row = (y as i32 - 1 - self.oam[i * 4 + 1] as i32) & 0xFF;
            if row >= h as i32 || x + w as i32 <= 0 || x >= 256 {
                continue;
            }
            if nfound == 32 {
                range_over = true;
                break;
            }
            found[nfound] = (i, x, row as u8, large as u8);
            nfound += 1;
        }

        let mut slivers = 0;
        for &(i, x, row, large) in &found[..nfound] {
            let (w, h) = if large != 0 { (lw, lh) } else { (sw, sh) };
            let tile = self.oam[i * 4 + 2] as usize;
            let attr = self.oam[i * 4 + 3];
            let hflip = attr & 0x40 != 0;
            let vflip = attr & 0x80 != 0;
            let row = if vflip {
                h as usize - 1 - row as usize
            } else {
                row as usize
            };
            let tiles_w = (w / 8) as usize;
            let table = name_base + if attr & 1 != 0 { name_gap } else { 0 };
            let pal = 128 + ((attr >> 1) & 7) as usize * 16;
            let pp = (attr >> 4) & 3;
            let math = if (attr >> 1) & 7 >= 4 { 0x80 } else { 0 };
            for tc in 0..tiles_w {
                let sx = x + tc as i32 * 8;
                if sx + 8 <= 0 || sx >= 256 {
                    continue;
                }
                if slivers >= 34 {
                    time_over = true;
                    continue;
                }
                slivers += 1;
                let col = if hflip { tiles_w - 1 - tc } else { tc };
                let chr = ((((tile >> 4) + (row >> 3)) & 0xF) << 4) | ((tile + col) & 0xF);
                let a = table + chr * 16 + (row & 7);
                let w0 = self.vram[a & 0x7FFF] as usize;
                let w1 = self.vram[(a + 8) & 0x7FFF] as usize;
                for px in 0..8usize {
                    let sxp = sx + px as i32;
                    if !(0..256).contains(&sxp) {
                        continue;
                    }
                    let bit = if hflip { px } else { 7 - px };
                    let p = ((w0 >> bit) & 1)
                        | (((w0 >> (8 + bit)) & 1) << 1)
                        | (((w1 >> bit) & 1) << 2)
                        | (((w1 >> (8 + bit)) & 1) << 3);
                    let o = sxp as usize;
                    if p == 0 || line.pri[o] != 0 {
                        continue;
                    }
                    line.color[o] = self.cgram[pal + p];
                    line.pri[o] = pp + 1 + math;
                }
            }
        }
        (line, range_over, time_over)
    }
}

fn direct_color(p: u8, pal: u8) -> u16 {
    let r = ((p & 7) as u16) << 2 | ((pal & 1) as u16) << 1;
    let g = (((p >> 3) & 7) as u16) << 2 | (((pal >> 1) & 1) as u16) << 1;
    let b = (((p >> 6) & 3) as u16) << 3 | (((pal >> 2) & 1) as u16) << 2;
    r | g << 5 | b << 10
}
