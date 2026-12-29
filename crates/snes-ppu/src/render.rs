//! Scanline renderer: BG modes 0-7, sprites, windows, color math, brightness.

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

/// Bits per pixel of BG `bg` in BG mode `mode` (0 = the layer does not exist; modes 0-6).
pub(crate) fn bpp(mode: usize, bg: usize) -> usize {
    BPP.get(mode).map_or(0, |m| m[bg] as usize)
}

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

fn unpack_pick(v: u32) -> Pick {
    Pick {
        layer: (v >> 16 & 7) as u8,
        color: v as u16,
        math: v >> 20 & 1 != 0,
    }
}

/// `SPREAD[b]`: bit `j` of `b` moved to bit 0 of byte lane `j` (bitplane byte to eight pixel lanes).
const SPREAD: [u64; 256] = {
    let mut t = [0u64; 256];
    let mut b = 0;
    while b < 256 {
        let mut j = 0;
        while j < 8 {
            t[b] |= (((b >> j) & 1) as u64) << (8 * j);
            j += 1;
        }
        b += 1;
    }
    t
};

/// Per-line constants of one BG for [`Ppu::render_bg_rows`].
struct BgGeom {
    mode: usize,
    bg: usize,
    cols: usize,
    chr: usize,
    base: usize,
    size: u8,
    tw: usize,
    th: usize,
    /// Horizontal scroll in output columns.
    hs: usize,
    /// Tile row and pixel row inside the tile of the line.
    ty: usize,
    iy0: usize,
    direct: bool,
}

fn sign13(v: u16) -> i32 {
    (((v << 3) as i16) >> 3) as i32
}

/// 5-bit channel to 8 bits after master brightness (0..=15): `CH_LUT[brightness][value]`.
const CH_LUT: [[u8; 32]; 16] = {
    let mut t = [[0u8; 32]; 16];
    let mut b = 0;
    while b < 16 {
        let mut v = 0;
        while v < 32 {
            let s = v * b / 15;
            t[b][v] = ((s << 3) | (s >> 2)) as u8;
            v += 1;
        }
        b += 1;
    }
    t
};

/// Columns the wide picture adds on each side of the 256 of the console (398 in all: 16:9 at 224 lines).
pub const WIDE_EXTRA: usize = 71;

/// An optional second picture, drawn together with the console's own: `scale` times its size in both directions, and
/// with `wide` 2 x [`WIDE_EXTRA`] more columns (before scaling). Only what the console draws as Mode 7 is rendered
/// again at the finer grid (the plane is sampled `scale` times per pixel, and beyond the screen's edges when wide);
/// every other scene is the console's picture repeated `scale` times, centred between black bars when wide, because
/// tile layers and sprites hold no data beyond 256 columns and none finer than a pixel.
#[derive(Clone)]
pub struct HqOut {
    pub scale: usize,
    pub wide: bool,
    buf: Vec<u32>,
}

impl HqOut {
    pub fn new(scale: usize, wide: bool) -> HqOut {
        let scale = scale.clamp(1, 4);
        let mut o = HqOut {
            scale,
            wide,
            buf: Vec::new(),
        };
        o.buf = vec![0; o.width() * HEIGHT * scale];
        o
    }

    /// Columns of a picture row.
    pub fn width(&self) -> usize {
        (WIDTH + if self.wide { 2 * WIDE_EXTRA } else { 0 }) * self.scale
    }

    /// The first `lines` console lines of the picture: `width()` x `lines * scale` pixels, XRGB8888.
    pub fn pixels(&self, lines: usize) -> &[u32] {
        &self.buf[..self.width() * lines * self.scale]
    }
}

impl Ppu {
    pub(crate) fn render(&mut self, y: u16, fb: &mut [u32], mut hq: Option<&mut HqOut>) {
        if y == 0 || y as usize > HEIGHT {
            return;
        }
        let row = (y - 1) as usize;
        let out = &mut fb[row * WIDTH..row * WIDTH + WIDTH];
        if self.inidisp & 0x80 != 0 {
            out.fill(0);
            if let Some(h) = hq {
                h.replicate(row, out);
            }
            return;
        }
        let mode = self.bgmode & 7;
        let hires_bg = mode == 5 || mode == 6;
        let wide = hires_bg || self.setini & 8 != 0;
        let need = self.tm | self.ts;

        let mut lines = [
            Line::new(),
            Line::new(),
            Line::new(),
            Line::new(),
            Line::new(),
        ];
        if mode == 7 {
            self.render_mode7(y, need, &mut lines);
        } else {
            for bg in 0..4 {
                if need & (1 << bg) != 0 && BPP[mode as usize][bg] != 0 {
                    self.render_bg(bg, y, &mut lines[bg]);
                }
            }
        }
        if need & 0x10 != 0 {
            let (o, rng, time) = self.render_obj(y);
            lines[4] = o;
            self.range_over |= rng;
            self.time_over |= time;
        }
        // Layers with at least one opaque pixel on this line; the others can never win a pick.
        let mut live = 0u8;
        for (l, line) in lines.iter().enumerate() {
            let n = if line.hi { 512 } else { 256 };
            if line.pri[..n].iter().any(|&p| p != 0) {
                live |= 1 << l;
            }
        }

        // Window masks (true = masked out / inside the combined window) for BG1-4, OBJ, color. Only layers whose
        // window is enabled can be non-false.
        let mut win = [[false; 256]; 6];
        let mut win_on = 0u8;
        for (l, w) in win.iter_mut().enumerate() {
            if self.window_enabled(l) {
                win_on |= 1 << l;
                self.window_line(l, w);
            }
        }
        let per_pixel_en = win_on & 0x1F & (self.tmw | self.tsw) & live != 0;
        let mut main_en = [self.tm & live & 0x1F; 256];
        let mut sub_en = [self.ts & live & 0x1F; 256];
        if per_pixel_en {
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
                main_en[x] = m & live;
                sub_en[x] = s & live;
            }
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
        let mut ord = [(0u8, 0u8); 12];
        let mut nord = 0;
        for &(l, p) in order {
            if live & (1 << l) != 0 {
                ord[nord] = (l, p);
                nord += 1;
            }
        }
        let ord = &ord[..nord];

        let bright = (self.inidisp & 15) as usize;
        let lut = &CH_LUT[bright];
        let fixed =
            (self.fixed[0] as u16) | (self.fixed[1] as u16) << 5 | (self.fixed[2] as u16) << 10;
        let math = self.cgadsub & 0x3F != 0;
        let math_layers = self.cgadsub & 0x3F;
        let use_sub = self.cgwsel & 2 != 0;
        let color_at = |c: usize| -> u16 {
            let x = if wide { c >> 1 } else { c };
            // In hi-res output the odd (right) column is the main screen, the even (left) column the subscreen.
            let (m_en, s_en) = if wide && c & 1 == 0 {
                (sub_en[x], main_en[x])
            } else {
                (main_en[x], sub_en[x])
            };
            let main = self.pick(ord, &lines, c, x, m_en, fixed, false);
            if !math
                || self.math_prevented(win[5][x])
                || !main.math
                || math_layers & (1 << main.layer) == 0
            {
                return self.blend_none(main, win[5][x]);
            }
            // Color math applies to this pixel: only now is the subscreen needed.
            let sub = if use_sub {
                self.pick(ord, &lines, c, x, s_en, fixed, true)
            } else {
                Pick {
                    layer: 5,
                    color: fixed,
                    math: true,
                }
            };
            self.blend(main, sub, win[5][x], fixed)
        };
        let chan = |col: u16| -> [u32; 3] {
            [
                lut[(col & 31) as usize] as u32,
                lut[((col >> 5) & 31) as usize] as u32,
                lut[((col >> 10) & 31) as usize] as u32,
            ]
        };
        let mut hq_done = false;
        if let Some(h) = hq.as_deref_mut() {
            if mode == 7 && !wide {
                self.render_hq_mode7(y, h, &lines, &win, need, &chan);
                hq_done = true;
            }
        }
        if wide {
            for (x, o) in out.iter_mut().enumerate().take(256) {
                let (a, b) = (chan(color_at(2 * x)), chan(color_at(2 * x + 1)));
                *o = (((a[0] + b[0]) / 2) << 16) | (((a[1] + b[1]) / 2) << 8) | ((a[2] + b[2]) / 2);
            }
        } else {
            // Normal width: composite whole layers over the line (vectorizable), then color math per pixel.
            let mut pm = [0u32; 256];
            self.composite(ord, &lines, &main_en, self.cgram[0], &mut pm);
            let mut ps = [0u32; 256];
            if math && use_sub {
                self.composite(ord, &lines, &sub_en, fixed, &mut ps);
            }
            for x in 0..256 {
                let main = unpack_pick(pm[x]);
                let in_cwin = win[5][x];
                let col = if !math
                    || self.math_prevented(in_cwin)
                    || !main.math
                    || math_layers & (1 << main.layer) == 0
                {
                    self.blend_none(main, in_cwin)
                } else {
                    let sub = if use_sub {
                        unpack_pick(ps[x])
                    } else {
                        Pick {
                            layer: 5,
                            color: fixed,
                            math: true,
                        }
                    };
                    self.blend(main, sub, in_cwin, fixed)
                };
                let p = chan(col);
                out[x] = (p[0] << 16) | (p[1] << 8) | p[2];
            }
        }
        if let (Some(h), false) = (hq, hq_done) {
            h.replicate(row, out);
        }
    }

    /// The Mode 7 line `y` at `h.scale` times the resolution and, when wide, with the plane seen beyond both screen edges.
    /// Layers other than the two Mode 7 planes (sprites) and the window, enable and colour-math state are the console's
    /// own, taken at the screen column the hi-res column lies in (the edge column beyond the screen).
    fn render_hq_mode7(
        &self,
        y: u16,
        h: &mut HqOut,
        lines: &[Line; 5],
        win: &[[bool; 256]; 6],
        need: u8,
        chan: &dyn Fn(u16) -> [u32; 3],
    ) {
        let n = h.scale as i32;
        let e = if h.wide { WIDE_EXTRA as i32 } else { 0 };
        let w_hi = h.width();
        let ext = self.setini & 0x40 != 0;
        let want = [need & 1 != 0, ext && need & 2 != 0];
        let (a, b, c, d) = (
            self.m7a as i16 as i32,
            self.m7b as i16 as i32,
            self.m7c as i16 as i32,
            self.m7d as i16 as i32,
        );
        let (cx, cy) = (sign13(self.m7x), sign13(self.m7y));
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
        let mos_of = |bg: usize| {
            if self.mosaic & (1 << bg) != 0 {
                (self.mosaic >> 4) as i32 + 1
            } else {
                1
            }
        };
        let order: &[(u8, u8)] = if self.setini & 0x40 != 0 {
            ORD_M7X
        } else {
            ORD_M7
        };
        // Enabled layers per screen column, windows applied (no `live` filter: the extra columns may show what the screen does not).
        let mut main_en = [0u8; 256];
        let mut sub_en = [0u8; 256];
        for x in 0..256 {
            for l in 0..5 {
                let bit = 1u8 << l;
                if self.tm & bit != 0 && !(self.tmw & bit != 0 && win[l][x]) {
                    main_en[x] |= bit;
                }
                if self.ts & bit != 0 && !(self.tsw & bit != 0 && win[l][x]) {
                    sub_en[x] |= bit;
                }
            }
        }
        let fixed =
            (self.fixed[0] as u16) | (self.fixed[1] as u16) << 5 | (self.fixed[2] as u16) << 10;
        let math = self.cgadsub & 0x3F != 0;
        let math_layers = self.cgadsub & 0x3F;
        let use_sub = self.cgwsel & 2 != 0;
        let row0 = (y as usize - 1) * h.scale;
        let mut memo_key = [u64::MAX; 256];
        let mut memo_val = [0u32; 256];
        let shift = n.trailing_zeros();
        let fdiv = |v: i32| if n == 3 { v.div_euclid(3) } else { v >> shift };
        let (hx_t, vy_t) = ((a * hx) & !63, (b * vy) & !63);
        let (hx_c, vy_d) = ((c * hx) & !63, (d * vy) & !63);
        let mos = [mos_of(0), mos_of(1)];
        for s in 0..n {
            let mut rows = [(0i32, 0i32, 0i32); 2];
            for (bg, r) in rows.iter_mut().enumerate() {
                let yi = y as i32;
                let ym = yi - (yi - 1) % mos[bg];
                let sy = if vflip { 255 - ym } else { ym };
                let so = if mos[bg] > 1 { 0 } else { s };
                *r = (
                    vy_t + b * sy + (cx << 8),
                    vy_d + d * sy + (cy << 8),
                    if vflip { -so } else { so },
                );
            }
            let dst = &mut h.buf[(row0 + s as usize) * w_hi..(row0 + s as usize + 1) * w_hi];
            let mut col = 0usize;
            for x in -e..256 + e {
                let xn = x.clamp(0, 255) as usize;
                let inside = (0..256).contains(&x);
                let mut sxs = [0i32; 2];
                for bg in 0..2 {
                    let xm = x - x.rem_euclid(mos[bg]);
                    sxs[bg] = if hflip { 255 - xm } else { xm };
                }
                for k in 0..n {
                    let mut tex = [0u8; 2];
                    for bg in 0..2usize {
                        if !want[bg] {
                            continue;
                        }
                        let (bx, dy0, sdy) = rows[bg];
                        let sub = if mos[bg] > 1 { 0 } else { k };
                        let sdx = if hflip { -sub } else { sub };
                        let sx = sxs[bg];
                        let xp = hx_t + bx + a * sx + fdiv(b * sdy + a * sdx);
                        let yp = hx_c + dy0 + c * sx + fdiv(d * sdy + c * sdx);
                        let (mut tx, mut ty) = (xp >> 8, yp >> 8);
                        let out_of_range = (tx | ty) & !0x3FF != 0;
                        tex[bg] = if out_of_range && outside == 2 {
                            0
                        } else {
                            let tile = if out_of_range && outside == 3 {
                                0
                            } else {
                                tx &= 0x3FF;
                                ty &= 0x3FF;
                                self.vram[((ty >> 3) * 128 + (tx >> 3)) as usize & 0x7FFF] as usize
                                    & 0xFF
                            };
                            (self.vram
                                [(tile * 64 + (ty as usize & 7) * 8 + (tx as usize & 7)) & 0x7FFF]
                                >> 8) as u8
                        };
                    }
                    // Only the two Mode 7 texels vary inside a screen column: the same pair gives the same pixel again.
                    let key = tex[0] as u64 | (tex[1] as u64) << 8 | (inside as u64) << 16;
                    if memo_key[xn] == key {
                        dst[col] = memo_val[xn];
                        col += 1;
                        continue;
                    }
                    let l0 = if tex[0] == 0 {
                        (0u8, 0u16)
                    } else {
                        (
                            1,
                            if direct {
                                direct_color(tex[0], 0)
                            } else {
                                self.cgram[tex[0] as usize]
                            },
                        )
                    };
                    let t1 = tex[1] & 0x7F;
                    let l1 = if t1 == 0 {
                        (0u8, 0u16)
                    } else {
                        (1 + (tex[1] >> 7), self.cgram[t1 as usize])
                    };
                    let pick = |en: u8, sub: bool| -> Pick {
                        for &(l, p) in order {
                            if en & (1 << l) == 0 {
                                continue;
                            }
                            let (pri, color) = match l {
                                0 => l0,
                                1 => l1,
                                4 if inside => (lines[4].pri[xn], lines[4].color[xn]),
                                _ => continue,
                            };
                            if pri & 0x7F == p + 1 {
                                return Pick {
                                    layer: l,
                                    color,
                                    math: l != 4 || pri & 0x80 != 0,
                                };
                            }
                        }
                        Pick {
                            layer: 5,
                            color: if sub { fixed } else { self.cgram[0] },
                            math: true,
                        }
                    };
                    let in_cwin = win[5][xn];
                    let main = pick(main_en[xn], false);
                    let colr = if !math
                        || self.math_prevented(in_cwin)
                        || !main.math
                        || math_layers & (1 << main.layer) == 0
                    {
                        self.blend_none(main, in_cwin)
                    } else {
                        let sub = if use_sub {
                            pick(sub_en[xn], true)
                        } else {
                            Pick {
                                layer: 5,
                                color: fixed,
                                math: true,
                            }
                        };
                        self.blend(main, sub, in_cwin, fixed)
                    };
                    let p = chan(colr);
                    let v = (p[0] << 16) | (p[1] << 8) | p[2];
                    memo_key[xn] = key;
                    memo_val[xn] = v;
                    dst[col] = v;
                    col += 1;
                }
            }
        }
    }

    /// Topmost enabled opaque pixel of every column (normal-width lines), packed as `color | layer << 16 | math << 20`;
    /// `backdrop` where nothing is drawn. Back to front, so the same winner as [`Ppu::pick`] walking front to back.
    fn composite(
        &self,
        ord: &[(u8, u8)],
        lines: &[Line; 5],
        en: &[u8; 256],
        backdrop: u16,
        out: &mut [u32; 256],
    ) {
        out.fill(backdrop as u32 | 5 << 16 | 1 << 20);
        for &(l, p) in ord.iter().rev() {
            let line = &lines[l as usize];
            let (pri, color) = (&line.pri[..256], &line.color[..256]);
            for x in 0..256 {
                let hit = (en[x] >> l) & 1 != 0 && pri[x] & 0x7F == p + 1;
                let math = (l != 4 || pri[x] & 0x80 != 0) as u32;
                let v = color[x] as u32 | (l as u32) << 16 | math << 20;
                out[x] = if hit { v } else { out[x] };
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn pick(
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

    fn blend_none(&self, main: Pick, in_cwin: bool) -> u16 {
        if self.clip_black(in_cwin) {
            0
        } else {
            main.color
        }
    }

    fn clip_black(&self, in_cwin: bool) -> bool {
        match self.cgwsel >> 6 {
            0 => false,
            1 => !in_cwin,
            2 => in_cwin,
            _ => true,
        }
    }

    /// "Prevent color math" region test of CGWSEL bits 4-5.
    fn math_prevented(&self, in_cwin: bool) -> bool {
        match (self.cgwsel >> 4) & 3 {
            0 => false,
            1 => !in_cwin,
            2 => in_cwin,
            _ => true,
        }
    }

    fn blend(&self, main: Pick, sub: Pick, in_cwin: bool, fixed: u16) -> u16 {
        let m = if self.clip_black(in_cwin) {
            0
        } else {
            main.color
        };
        let prevent = self.math_prevented(in_cwin);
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

    fn window_enabled(&self, l: usize) -> bool {
        let sel = match l {
            0 => self.w12sel & 15,
            1 => self.w12sel >> 4,
            2 => self.w34sel & 15,
            3 => self.w34sel >> 4,
            4 => self.wobjsel & 15,
            _ => self.wobjsel >> 4,
        };
        sel & 0xA != 0
    }

    /// Combined window state for layer `l` (0-3 BG, 4 OBJ, 5 color) across screen x.
    fn window_line(&self, l: usize, w: &mut [bool; 256]) {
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

    fn map_entry(&self, base: usize, size: u8, tx: usize, ty: usize) -> u16 {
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

    fn render_bg(&self, bg: usize, y: u16, line: &mut Line) {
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

        if !opt && mos == 1 {
            // No offset-per-tile, no mosaic: whole 8-pixel tile rows at a time.
            let hs = if hires { hof * 2 } else { hof };
            let py = yv + vof;
            let g = BgGeom {
                mode,
                bg,
                cols,
                chr,
                base,
                size,
                tw,
                th,
                hs,
                ty: py / th,
                iy0: py % th,
                direct,
            };
            match bpp {
                2 => self.render_bg_rows::<1>(&g, line),
                4 => self.render_bg_rows::<2>(&g, line),
                _ => self.render_bg_rows::<4>(&g, line),
            }
            return;
        }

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
                        let e = self.map_entry(obase, osc, col, rowo);
                        if e & 0x8000 != 0 {
                            (0, e)
                        } else {
                            (e, 0)
                        }
                    } else {
                        (
                            self.map_entry(obase, osc, col, rowo),
                            self.map_entry(obase, osc, col, rowo + 1),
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
            let e = self.map_entry(base, size, px / tw, py / th) as usize;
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

    /// Fast path of [`Ppu::render_bg`] (no offset-per-tile, no mosaic): one map entry and one row of bitplane words per
    /// 8-pixel run instead of per pixel. `NP` = bitplane pairs (bpp / 2).
    fn render_bg_rows<const NP: usize>(&self, g: &BgGeom, line: &mut Line) {
        let mut c = 0;
        while c < g.cols {
            let px = c + g.hs;
            let ix = px & (g.tw - 1);
            let e = self.map_entry(g.base, g.size, px / g.tw, g.ty) as usize;
            let hflip = e & 0x4000 != 0;
            let iy = if e & 0x8000 != 0 {
                g.th - 1 - g.iy0
            } else {
                g.iy0
            };
            let ixf = if hflip { g.tw - 1 - ix } else { ix };
            let chr_n = ((e & 0x3FF) + (ixf >> 3) + ((iy >> 3) << 4)) & 0x3FF;
            let a = g.chr + chr_n * NP * 8 + (iy & 7);
            let n = (8 - (ix & 7)).min(g.cols - c);
            // Eight pixels at once: byte lane `bit` of `row` holds the pixel whose bit position in the plane words is `bit`.
            let mut row = 0u64;
            for k in 0..NP {
                let w = self.vram[(a + k * 8) & 0x7FFF] as usize;
                row |= (SPREAD[w & 0xFF] | SPREAD[w >> 8] << 1) << (2 * k);
            }
            if row == 0 {
                line.pri[c..c + n].fill(0);
                c += n;
                continue;
            }
            let pal = (e >> 10) & 7;
            let pri = 1 + ((e >> 13) & 1) as u8;
            let pbase = match NP {
                1 => (if g.mode == 0 { g.bg * 32 } else { 0 }) + pal * 4,
                2 => pal * 16,
                _ => 0,
            };
            for j in 0..n {
                let ixj = ix + j;
                let ixf = if hflip { g.tw - 1 - ixj } else { ixj };
                let p = ((row >> (8 * (7 - (ixf & 7)))) & 0xFF) as usize;
                if p == 0 {
                    line.pri[c + j] = 0;
                } else {
                    line.color[c + j] = if g.direct {
                        direct_color(p as u8, pal as u8)
                    } else {
                        self.cgram[(pbase + p) & 255]
                    };
                    line.pri[c + j] = pri;
                }
            }
            c += n;
        }
    }

    fn render_mode7(&self, y: u16, need: u8, lines: &mut [Line; 5]) {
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
    fn render_obj(&self, y: u16) -> (Line, bool, bool) {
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
                if w0 | w1 == 0 {
                    continue;
                }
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

impl HqOut {
    /// The console's own row `row` (`WIDTH` pixels) repeated `scale` times in both directions, black beyond it when wide.
    fn replicate(&mut self, row: usize, src: &[u32]) {
        let (n, w) = (self.scale, self.width());
        let margin = if self.wide { WIDE_EXTRA * n } else { 0 };
        let first = row * n * w;
        {
            let dst = &mut self.buf[first..first + w];
            dst[..margin].fill(0);
            dst[w - margin..].fill(0);
            for (x, &p) in src.iter().enumerate() {
                dst[margin + x * n..margin + (x + 1) * n].fill(p);
            }
        }
        for k in 1..n {
            self.buf.copy_within(first..first + w, first + k * w);
        }
    }
}

fn direct_color(p: u8, pal: u8) -> u16 {
    let r = ((p & 7) as u16) << 2 | ((pal & 1) as u16) << 1;
    let g = (((p >> 3) & 7) as u16) << 2 | (((pal >> 1) & 1) as u16) << 1;
    let b = (((p >> 6) & 3) as u16) << 3 | (((pal >> 2) & 1) as u16) << 2;
    r | g << 5 | b << 10
}
