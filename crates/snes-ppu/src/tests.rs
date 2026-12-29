use super::*;

fn x8(v: u32) -> u32 {
    (v << 3) | (v >> 2)
}
fn rgb(r: u32, g: u32, b: u32) -> u32 {
    (x8(r) << 16) | (x8(g) << 8) | x8(b)
}
fn c15(r: u16, g: u16, b: u16) -> u16 {
    r | g << 5 | b << 10
}

fn new() -> Ppu {
    let mut p = Ppu::new();
    p.write(0x00, 0x0F); // full brightness, display on
    p
}

fn set_vram(p: &mut Ppu, addr: u16, v: u16) {
    p.write(0x15, 0x80);
    p.write(0x16, addr as u8);
    p.write(0x17, (addr >> 8) as u8);
    p.write(0x18, v as u8);
    p.write(0x19, (v >> 8) as u8);
}

fn set_cg(p: &mut Ppu, idx: u8, c: u16) {
    p.write(0x21, idx);
    p.write(0x22, c as u8);
    p.write(0x22, (c >> 8) as u8);
}

/// 4bpp tile row words for pixel values `px` (index 0 = leftmost).
fn row4(px: [u8; 8]) -> (u16, u16) {
    let (mut w0, mut w1) = (0u16, 0u16);
    for (i, &p) in px.iter().enumerate() {
        let b = 7 - i;
        w0 |= ((p & 1) as u16) << b | (((p >> 1) & 1) as u16) << (8 + b);
        w1 |= (((p >> 2) & 1) as u16) << b | (((p >> 3) & 1) as u16) << (8 + b);
    }
    (w0, w1)
}

fn put_tile4(p: &mut Ppu, base: u16, tile: u16, rows: [[u8; 8]; 8]) {
    for (r, px) in rows.iter().enumerate() {
        let (w0, w1) = row4(*px);
        let a = base + tile * 16 + r as u16;
        set_vram(p, a, w0);
        set_vram(p, a + 8, w1);
    }
}

fn put_tile2(p: &mut Ppu, base: u16, tile: u16, rows: [[u8; 8]; 8]) {
    for (r, px) in rows.iter().enumerate() {
        let (w0, _) = row4(*px);
        set_vram(p, base + tile * 8 + r as u16, w0);
    }
}

fn solid(v: u8) -> [[u8; 8]; 8] {
    [[v; 8]; 8]
}

const SEQ: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];

fn render_line(p: &mut Ppu, y: u16) -> Vec<u32> {
    let mut fb = vec![0u32; WIDTH * HEIGHT];
    p.render_scanline(y, &mut fb);
    let r = (y - 1) as usize;
    fb[r * WIDTH..(r + 1) * WIDTH].to_vec()
}

fn hide_sprites(p: &mut Ppu) {
    for i in 0..128 {
        p.oam[i * 4 + 1] = 0xF0;
    }
}

fn obj(p: &mut Ppu, i: usize, x: u8, y: u8, tile: u8, attr: u8, large: bool) {
    p.oam[i * 4] = x;
    p.oam[i * 4 + 1] = y;
    p.oam[i * 4 + 2] = tile;
    p.oam[i * 4 + 3] = attr;
    let sh = (i & 3) * 2;
    let b = &mut p.oam[512 + (i >> 2)];
    *b = (*b & !(3 << sh)) | ((large as u8) << 1) << sh;
}

/// Mode 1, BG1 map at 0x400, chars at 0x1000.
fn mode1_bg1(p: &mut Ppu) {
    p.write(0x05, 1);
    p.write(0x07, 0x04);
    p.write(0x0B, 0x01);
    p.write(0x2C, 0x01);
}

#[test]
fn mode1_4bpp_bg_tiles_flips_and_palette() {
    let mut p = new();
    mode1_bg1(&mut p);
    for i in 1..=8u8 {
        set_cg(&mut p, 2 * 16 + i, c15(i as u16, 0, 31 - i as u16));
    }
    set_cg(&mut p, 0, c15(0, 31, 0));
    let mut rows = solid(0);
    rows[1] = SEQ; // texel row 1 is shown on scanline 1 (BG rows are y + VOFS)
    rows[7] = [8, 7, 6, 5, 4, 3, 2, 1];
    put_tile4(&mut p, 0x1000, 1, rows);
    set_vram(&mut p, 0x400, 1 | 2 << 10); // (0,0) pal 2
    set_vram(&mut p, 0x401, 1 | 2 << 10 | 1 << 14); // hflip
    set_vram(&mut p, 0x402, 1 | 2 << 10 | 1 << 15); // vflip
    let l = render_line(&mut p, 1);
    for i in 0..8 {
        let v = (i + 1) as u32;
        assert_eq!(l[i], rgb(v, 0, 31 - v), "plain x={i}");
        assert_eq!(l[8 + i], rgb(8 - v + 1, 0, 31 - (8 - v + 1)), "hflip x={i}");
    }
    // vflip: scanline 1 is texel row 1 -> flipped row 6 (transparent) -> backdrop
    assert_eq!(l[16], rgb(0, 31, 0));
    // scanline 7 = texel row 7 -> vflip row 0 (transparent); plain row 7 reversed
    let l = render_line(&mut p, 7);
    assert_eq!(l[0], rgb(8, 0, 23));
    assert_eq!(l[7], rgb(1, 0, 30));
    assert_eq!(l[16], rgb(0, 31, 0));
    // vflip: scanline 6 = row 6 -> flipped row 1 = SEQ
    let l = render_line(&mut p, 6);
    assert_eq!(l[16], rgb(1, 0, 30));
    assert_eq!(l[23], rgb(8, 0, 23));
}

#[test]
fn bg_scroll_and_16x16_tiles() {
    let mut p = new();
    mode1_bg1(&mut p);
    p.write(0x05, 0x11); // mode 1, BG1 16x16
    set_cg(&mut p, 1, c15(31, 0, 0));
    set_cg(&mut p, 2, c15(0, 31, 0));
    set_cg(&mut p, 3, c15(0, 0, 31));
    set_cg(&mut p, 4, c15(31, 31, 0));
    // tile 0 -> color1, 1 -> color2, 16 -> color3, 17 -> color4
    put_tile4(&mut p, 0x1000, 0, solid(1));
    put_tile4(&mut p, 0x1000, 1, solid(2));
    put_tile4(&mut p, 0x1000, 16, solid(3));
    put_tile4(&mut p, 0x1000, 17, solid(4));
    set_vram(&mut p, 0x400, 0);
    let l = render_line(&mut p, 2); // texel row 2 -> top half
    assert_eq!(l[0], rgb(31, 0, 0));
    assert_eq!(l[8], rgb(0, 31, 0));
    let l = render_line(&mut p, 9); // texel row 9 -> bottom half
    assert_eq!(l[0], rgb(0, 0, 31));
    assert_eq!(l[15], rgb(31, 31, 0));
    // horizontal scroll of 8 shifts the second half into view
    p.write(0x0D, 8);
    p.write(0x0D, 0);
    let l = render_line(&mut p, 2);
    assert_eq!(l[0], rgb(0, 31, 0));
}

#[test]
fn mode1_priority_with_and_without_bg3_priority() {
    let mut p = new();
    p.write(0x05, 1);
    p.write(0x07, 0x04);
    p.write(0x08, 0x08);
    p.write(0x09, 0x0C);
    p.write(0x0B, 0x31); // BG1 chars 0x1000, BG2 chars 0x3000
    p.write(0x0C, 0x02); // BG3 chars 0x2000
    p.write(0x2C, 0x17);
    set_cg(&mut p, 1, c15(31, 0, 0)); // BG1 pal0 c1
    set_cg(&mut p, 17, c15(0, 31, 0)); // BG2 pal1 c1
    set_cg(&mut p, 5, c15(0, 0, 31)); // BG3 pal1 c1
    put_tile4(&mut p, 0x1000, 0, solid(1));
    put_tile4(&mut p, 0x3000, 0, solid(1));
    put_tile2(&mut p, 0x2000, 0, solid(1));
    hide_sprites(&mut p);
    obj(&mut p, 0, 0, 0, 0, 0x00, false);
    // BG1 low priority, BG2 low priority, BG3 high priority.
    set_vram(&mut p, 0x400, 0);
    set_vram(&mut p, 0x800, 1 << 10);
    set_vram(&mut p, 0xC00, 1 << 10 | 1 << 13);
    // Without the BG3 bit BG1.0 beats BG3.1.
    assert_eq!(render_line(&mut p, 1)[0], rgb(31, 0, 0));
    // With the BG3-priority bit, BG3.1 is on top.
    p.write(0x05, 0x09);
    assert_eq!(render_line(&mut p, 1)[0], rgb(0, 0, 31));
    // BG2 high priority beats BG1 low priority (no BG3 bit).
    p.write(0x05, 0x01);
    set_vram(&mut p, 0x800, 1 << 10 | 1 << 13);
    assert_eq!(render_line(&mut p, 1)[0], rgb(0, 31, 0));
    // BG1.1 beats BG2.1.
    set_vram(&mut p, 0x400, 1 << 13);
    assert_eq!(render_line(&mut p, 1)[0], rgb(31, 0, 0));
}

#[test]
fn sprite_priority_against_bgs_in_mode1() {
    let mut p = new();
    mode1_bg1(&mut p);
    p.write(0x2C, 0x11);
    set_cg(&mut p, 1, c15(31, 0, 0));
    set_cg(&mut p, 128 + 1, c15(0, 31, 0));
    put_tile4(&mut p, 0x1000, 0, solid(1));
    put_tile4(&mut p, 0, 0, solid(1)); // OBJ tile 0
    hide_sprites(&mut p);
    set_vram(&mut p, 0x400, 0);
    for (pp, bg_hi, obj_on_top) in [
        (0u8, false, false),
        (1, false, false),
        (2, false, true),
        (1, true, false),
        (2, true, false),
        (3, true, true),
    ] {
        obj(&mut p, 0, 0, 0, 0, pp << 4, false);
        set_vram(&mut p, 0x400, (bg_hi as u16) << 13);
        let l = render_line(&mut p, 1);
        let want = if obj_on_top {
            rgb(0, 31, 0)
        } else {
            rgb(31, 0, 0)
        };
        assert_eq!(l[0], want, "pp={pp} bg_hi={bg_hi}");
    }
}

#[test]
fn sprites_8x8_16x16_and_flips() {
    let mut p = new();
    p.write(0x05, 1);
    p.write(0x2C, 0x10);
    for i in 1..=8u8 {
        set_cg(&mut p, 128 + i, c15(i as u16, 31, 0));
        set_cg(&mut p, 128 + 16 + i, c15(0, i as u16, 31));
    }
    hide_sprites(&mut p);
    let mut rows = solid(0);
    rows[0] = SEQ;
    rows[7] = [0, 0, 0, 0, 0, 0, 0, 8];
    put_tile4(&mut p, 0, 0, rows);
    obj(&mut p, 0, 10, 0, 0, 0x00, false);
    obj(&mut p, 1, 30, 0, 0, 0x40, false); // hflip
    obj(&mut p, 2, 50, 0, 0, 0x02, false); // palette 1
    let l = render_line(&mut p, 1); // sprite Y=0 appears on scanline 1
    for i in 0..8 {
        assert_eq!(l[10 + i], rgb(i as u32 + 1, 31, 0));
        assert_eq!(l[30 + i], rgb(8 - i as u32, 31, 0));
        assert_eq!(l[50 + i], rgb(0, i as u32 + 1, 31));
    }
    assert_eq!(l[9], 0);
    assert_eq!(l[18], 0);
    // vflip: scanline 1 shows tile row 7
    obj(&mut p, 3, 70, 0, 0, 0x80, false);
    let l = render_line(&mut p, 1);
    assert_eq!(l[77], rgb(8, 31, 0));
    assert_eq!(l[70], 0);
    // 16x16: OBSEL size 0 -> large = 16x16. tiles 0,1 / 16,17
    p.write(0x01, 0x00);
    hide_sprites(&mut p);
    put_tile4(&mut p, 0, 1, solid(2));
    put_tile4(&mut p, 0, 16, solid(3));
    put_tile4(&mut p, 0, 17, solid(4));
    for (n, c) in [(2u16, c15(1, 2, 3)), (3, c15(4, 5, 6)), (4, c15(7, 8, 9))] {
        set_cg(&mut p, 128 + n as u8, c);
    }
    obj(&mut p, 0, 100, 20, 0, 0x00, true);
    obj(&mut p, 1, 130, 20, 0, 0x40 | 0x80, true); // both flips
    let l = render_line(&mut p, 21); // row 0 of both
    assert_eq!(l[100], rgb(1, 31, 0));
    assert_eq!(l[108], rgb(1, 2, 3));
    // flipped sprite: row 0 shows tiles 16/17 with swapped columns: left = 17, right = 16
    assert_eq!(l[130], rgb(7, 8, 9));
    assert_eq!(l[138], rgb(4, 5, 6));
    let l = render_line(&mut p, 21 + 8); // row 8
    assert_eq!(l[100], rgb(4, 5, 6));
    assert_eq!(l[108], rgb(7, 8, 9));
    assert_eq!(l[130], rgb(1, 2, 3));
}

#[test]
fn sprite_limits_and_flags() {
    let mut p = new();
    p.write(0x05, 1);
    p.write(0x2C, 0x10);
    set_cg(&mut p, 129, c15(31, 0, 0));
    put_tile4(&mut p, 0, 0, solid(1));
    hide_sprites(&mut p);
    // 32 sprites in range: all drawn, no flag.
    for i in 0..32 {
        obj(&mut p, i, (i * 8) as u8, 0, 0, 0, false);
    }
    let l = render_line(&mut p, 1);
    assert_eq!(l[31 * 8], rgb(31, 0, 0));
    assert_eq!(p.read(0x3E, 0) & 0xC0, 0);
    // 33rd: range over, not drawn.
    obj(&mut p, 32, 0x00, 0, 0, 0, false);
    obj(&mut p, 33, 255, 0, 0, 0, false);
    obj(&mut p, 33, 250, 0, 0, 0, false);
    let _ = render_line(&mut p, 1);
    assert_eq!(p.read(0x3E, 0) & 0xC0, 0x40);
    p.set_vblank(true);
    p.set_vblank(false);
    assert_eq!(p.read(0x3E, 0) & 0xC0, 0);

    // Time over: 5 x 64-wide sprites fit (40 slivers on screen > 34).
    let mut p = new();
    p.write(0x01, 0x40); // 16x16 / 32x32? size 2: 8x8 / 64x64
    p.write(0x01, 0x40);
    p.write(0x2C, 0x10);
    set_cg(&mut p, 129, c15(31, 0, 0));
    for t in 0..16 {
        put_tile4(&mut p, 0, t, solid(1));
    }
    hide_sprites(&mut p);
    for i in 0..5 {
        obj(&mut p, i, (i * 50) as u8, 0, 0, 0, true);
    }
    let _ = render_line(&mut p, 1);
    let st = p.read(0x3E, 0);
    assert_eq!(st & 0x80, 0x80);
    assert_eq!(st & 0x40, 0);
}

#[test]
fn sprite_priority_rotation_changes_first_sprite() {
    let mut p = new();
    p.write(0x2C, 0x10);
    set_cg(&mut p, 129, c15(31, 0, 0));
    set_cg(&mut p, 130, c15(0, 31, 0));
    put_tile4(&mut p, 0, 0, solid(1));
    put_tile4(&mut p, 0, 1, solid(2));
    hide_sprites(&mut p);
    obj(&mut p, 0, 0, 0, 0, 0, false);
    obj(&mut p, 1, 0, 0, 1, 0, false);
    assert_eq!(render_line(&mut p, 1)[0], rgb(31, 0, 0));
    // sprite 1 becomes the highest priority sprite
    p.write(0x02, 2);
    p.write(0x03, 0x80);
    assert_eq!(render_line(&mut p, 1)[0], rgb(0, 31, 0));
}

fn setup_m7(p: &mut Ppu) {
    p.write(0x05, 7);
    p.write(0x2C, 0x01);
    p.write(0x1A, 0);
    for (reg, v) in [(0x1B, 0x100u16), (0x1E, 0x100)] {
        p.write(reg, v as u8);
        p.write(reg, (v >> 8) as u8);
    }
    for reg in [0x1C, 0x1D, 0x1F, 0x20] {
        p.write(reg, 0);
        p.write(reg, 0);
    }
    for i in 1..=8u8 {
        set_cg(p, i, c15(i as u16 * 3, 0, 31 - i as u16));
    }
}

/// Mode 7 character data: word = tile*64 + row*8 + col, pixel in the high byte.
fn m7_pixel(p: &mut Ppu, tile: u16, row: u16, col: u16, v: u8) {
    let a = (tile * 64 + row * 8 + col) as usize;
    p.vram[a] = (p.vram[a] & 0xFF) | (v as u16) << 8;
}
fn m7_map(p: &mut Ppu, tx: u16, ty: u16, tile: u8) {
    let a = (ty * 128 + tx) as usize;
    p.vram[a] = (p.vram[a] & 0xFF00) | tile as u16;
}

#[test]
fn mode7_identity_and_rotated() {
    let mut p = new();
    setup_m7(&mut p);
    for row in 0..8 {
        for col in 0..8 {
            m7_pixel(
                &mut p,
                1,
                row,
                col,
                if col == 2 {
                    row as u8 + 1
                } else {
                    col as u8 + 1
                },
            );
        }
    }
    m7_map(&mut p, 0, 0, 1);
    let l = render_line(&mut p, 3); // texel row 3
    for (x, &px) in l.iter().enumerate().take(8) {
        let v = if x == 2 { 4 } else { x as u32 + 1 };
        assert_eq!(px, rgb(v * 3, 0, 31 - v), "identity x={x}");
    }
    assert_eq!(l[8], 0); // tile 0 -> transparent -> backdrop (black)

    // transpose matrix: A=0 B=0x100 C=0x100 D=0 -> texel (tx, ty) = (y, x)
    for (reg, v) in [(0x1B, 0u16), (0x1C, 0x100), (0x1D, 0x100), (0x1E, 0)] {
        p.write(reg, v as u8);
        p.write(reg, (v >> 8) as u8);
    }
    let l = render_line(&mut p, 2); // tx = 2 => column 2 holds row+1 and ty = x
    for (x, &px) in l.iter().enumerate().take(8) {
        let v = x as u32 + 1;
        assert_eq!(px, rgb(v * 3, 0, 31 - v), "transpose x={x}");
    }
    assert_eq!(l[8], 0);
    // 90-degree rotation via negative C: ty = -x wraps in the 1024 map
    for (reg, v) in [(0x1B, 0u16), (0x1C, 0x100), (0x1D, 0xFF00), (0x1E, 0)] {
        p.write(reg, v as u8);
        p.write(reg, (v >> 8) as u8);
    }
    m7_map(&mut p, 0, 127, 1);
    let l = render_line(&mut p, 2); // tx = 2, ty = -x: x=1..8 -> rows 1023..1016 -> map row 127 pixel rows 7..0
    for (x, &px) in l.iter().enumerate().take(9).skip(1) {
        let row = 8 - x; // ty & 7
        assert_eq!(
            px,
            rgb((row as u32 + 1) * 3, 0, 31 - (row as u32 + 1)),
            "rot x={x}"
        );
    }
    assert_eq!(l[0], rgb(3, 0, 30)); // ty = 0 -> tile (0,0): col 2 row 0 -> value 1
}

#[test]
fn mode7_outside_modes_and_flip() {
    let mut p = new();
    setup_m7(&mut p);
    for row in 0..8 {
        for col in 0..8 {
            m7_pixel(&mut p, 0, row, col, 5);
        }
    }
    // M7HOFS = -8 via BG1HOFS write: screen pixel 0 samples tx=-8 (outside).
    p.write(0x0D, 0xF8);
    p.write(0x0D, 0x1F);
    // wrap: tile (127, y) is tile 0 -> value 5
    assert_eq!(render_line(&mut p, 1)[0], rgb(15, 0, 26));
    p.write(0x1A, 0x80); // outside = transparent
    assert_eq!(render_line(&mut p, 1)[0], 0);
    p.write(0x1A, 0xC0); // outside = tile 0 pixels
    assert_eq!(render_line(&mut p, 1)[0], rgb(15, 0, 26));
    // horizontal flip: with zero scroll, pixel 255 shows texel 0
    p.write(0x0D, 0);
    p.write(0x0D, 0);
    p.write(0x1A, 0x01);
    for row in 0..8 {
        m7_pixel(&mut p, 1, row, 0, 2);
    }
    m7_map(&mut p, 0, 0, 1);
    m7_map(&mut p, 0, 1, 1);
    assert_eq!(render_line(&mut p, 1)[255], rgb(6, 0, 29));
}

#[test]
fn mode7_extbg_priority_bit() {
    let mut p = new();
    setup_m7(&mut p);
    p.write(0x33, 0x40);
    p.write(0x2C, 0x02);
    for row in 0..8 {
        for col in 0..8 {
            m7_pixel(&mut p, 1, row, col, if col == 0 { 0x83 } else { 0x04 });
        }
    }
    m7_map(&mut p, 0, 0, 1);
    let l = render_line(&mut p, 1);
    assert_eq!(l[0], rgb(9, 0, 28)); // index 3 (priority bit masked off)
    assert_eq!(l[1], rgb(12, 0, 27));
}

fn solid_bg1_row(p: &mut Ppu) {
    mode1_bg1(p);
    set_cg(p, 0, c15(0, 0, 31));
    set_cg(p, 1, c15(31, 0, 0));
    put_tile4(p, 0x1000, 0, solid(1));
    for i in 0..32 {
        set_vram(p, 0x400 + i, 0);
    }
}

#[test]
fn windows_and_logic() {
    let mut p = new();
    solid_bg1_row(&mut p);
    let red = rgb(31, 0, 0);
    let blue = rgb(0, 0, 31);
    p.write(0x26, 8);
    p.write(0x27, 15);
    p.write(0x23, 0x02); // BG1: window 1 enabled, not inverted
    p.write(0x2E, 0x01); // window masks BG1 on main screen
    let l = render_line(&mut p, 1);
    assert_eq!(l[7], red);
    assert_eq!(l[8], blue);
    assert_eq!(l[15], blue);
    assert_eq!(l[16], red);
    p.write(0x23, 0x03); // inverted: masks outside
    let l = render_line(&mut p, 1);
    assert_eq!(l[7], blue);
    assert_eq!(l[8], red);
    assert_eq!(l[16], blue);
    // Two windows XOR: w1 = [8,15], w2 = [12,20] -> masked [8,11] and [16,20]
    p.write(0x23, 0x0A);
    p.write(0x28, 12);
    p.write(0x29, 20);
    p.write(0x2A, 0x02);
    let l = render_line(&mut p, 1);
    assert_eq!(l[10], blue);
    assert_eq!(l[13], red);
    assert_eq!(l[18], blue);
    assert_eq!(l[21], red);
    // AND: masked [12,15]
    p.write(0x2A, 0x01);
    let l = render_line(&mut p, 1);
    assert_eq!(l[10], red);
    assert_eq!(l[13], blue);
    // OR: [8,20]
    p.write(0x2A, 0x00);
    let l = render_line(&mut p, 1);
    assert_eq!(l[8], blue);
    assert_eq!(l[20], blue);
    assert_eq!(l[21], red);
    // XNOR: masked outside the xor set
    p.write(0x2A, 0x03);
    let l = render_line(&mut p, 1);
    assert_eq!(l[0], blue);
    assert_eq!(l[10], red);
    assert_eq!(l[13], blue);
}

#[test]
fn window_does_not_mask_when_layer_not_in_window_mask() {
    let mut p = new();
    solid_bg1_row(&mut p);
    p.write(0x26, 8);
    p.write(0x27, 15);
    p.write(0x23, 0x02);
    // TMW bit clear: window ignored for the main screen
    assert_eq!(render_line(&mut p, 1)[10], rgb(31, 0, 0));
}

#[test]
fn color_math_add_half_sub_and_regions() {
    let mut p = new();
    mode1_bg1(&mut p);
    set_cg(&mut p, 0, c15(1, 1, 1));
    set_cg(&mut p, 1, c15(20, 10, 4));
    put_tile4(&mut p, 0x1000, 0, solid(1));
    set_vram(&mut p, 0x400, 0);
    p.write(0x32, 0xE0 | 6);
    p.write(0x32, 0x40 | 2);
    p.write(0x32, 0x80 | 8);
    let plain = render_line(&mut p, 1)[0];
    assert_eq!(plain, rgb(20, 10, 4));
    p.write(0x31, 0x01); // add to BG1
    assert_eq!(render_line(&mut p, 1)[0], rgb(26, 12, 12));
    p.write(0x31, 0x41); // add half
    assert_eq!(render_line(&mut p, 1)[0], rgb(13, 6, 6));
    p.write(0x31, 0xC1); // subtract half
    assert_eq!(render_line(&mut p, 1)[0], rgb(7, 4, 0));
    p.write(0x31, 0x81); // subtract
    assert_eq!(render_line(&mut p, 1)[0], rgb(14, 8, 0));
    // layer not enabled: no math
    p.write(0x31, 0x02);
    assert_eq!(render_line(&mut p, 1)[0], plain);
    // prevent math always
    p.write(0x31, 0x01);
    p.write(0x30, 0x30);
    assert_eq!(render_line(&mut p, 1)[0], plain);
    // clip to black always (prevent off)
    p.write(0x30, 0xC0);
    assert_eq!(render_line(&mut p, 1)[0], rgb(6, 2, 8)); // black + fixed
    p.write(0x31, 0x00);
    assert_eq!(render_line(&mut p, 1)[0], 0);
    // prevent inside color window
    p.write(0x30, 0x20);
    p.write(0x31, 0x01);
    p.write(0x26, 8);
    p.write(0x27, 15);
    p.write(0x25, 0x20); // color window 1 enabled
    let l = render_line(&mut p, 1);
    assert_eq!(l[7], rgb(26, 12, 12));
    assert_eq!(l[10], plain);
}

#[test]
fn color_math_with_subscreen_and_backdrop_math() {
    let mut p = new();
    mode1_bg1(&mut p);
    p.write(0x08, 0x08); // BG2 map at 0x800
    p.write(0x0B, 0x11); // BG2 chars at 0x1000 too
    set_cg(&mut p, 0, c15(2, 4, 6));
    set_cg(&mut p, 1, c15(20, 10, 4));
    set_cg(&mut p, 17, c15(10, 10, 10));
    put_tile4(&mut p, 0x1000, 0, solid(1));
    set_vram(&mut p, 0x400, 0);
    set_vram(&mut p, 0x800, 1 << 10);
    p.write(0x2C, 0x01);
    p.write(0x2D, 0x02);
    p.write(0x30, 0x02); // subscreen as source
    p.write(0x31, 0x41); // half add
                         // sub pixel = BG2 (10,10,10): (20+10)/2, (10+10)/2, (4+10)/2
    assert_eq!(render_line(&mut p, 1)[0], rgb(15, 10, 7));
    // Where the subscreen is backdrop (fixed color), the half is dropped.
    p.write(0x32, 0xE0 | 5);
    p.write(0x2D, 0x00);
    assert_eq!(render_line(&mut p, 1)[0], rgb(25, 15, 9));
    // backdrop on main screen with math enabled for the backdrop
    p.write(0x2C, 0x00);
    p.write(0x31, 0x20);
    p.write(0x30, 0x00);
    assert_eq!(render_line(&mut p, 1)[0], rgb(7, 9, 11));
}

#[test]
fn brightness_and_forced_blank() {
    let mut p = new();
    solid_bg1_row(&mut p);
    set_cg(&mut p, 1, c15(30, 15, 0));
    p.write(0x00, 0x07);
    // 30*7/15 = 14, 15*7/15 = 7
    assert_eq!(render_line(&mut p, 1)[0], rgb(14, 7, 0));
    p.write(0x00, 0x00);
    assert_eq!(render_line(&mut p, 1)[0], 0);
    p.write(0x00, 0x8F);
    assert_eq!(render_line(&mut p, 1)[0], 0);
}

#[test]
fn mosaic_groups_columns_and_rows() {
    let mut p = new();
    mode1_bg1(&mut p);
    for i in 1..=8u8 {
        set_cg(&mut p, i, c15(i as u16, 0, 0));
    }
    let mut rows = solid(0);
    rows[0] = SEQ;
    rows[1] = SEQ;
    rows[2] = SEQ;
    rows[3] = [8, 7, 6, 5, 4, 3, 2, 1];
    put_tile4(&mut p, 0x1000, 0, rows);
    set_vram(&mut p, 0x400, 0);
    p.write(0x06, 0x31); // 4x4, BG1
    let l = render_line(&mut p, 1); // block starts at line 1 -> texel row 1
    for x in 0..4 {
        assert_eq!(l[x], rgb(1, 0, 0));
        assert_eq!(l[4 + x], rgb(5, 0, 0));
    }
    // line 2 is in the same block -> same row-1 data
    assert_eq!(render_line(&mut p, 2)[7], rgb(5, 0, 0));
    // line 4 is the last of the first block (rows 1..4): still row 1
    assert_eq!(render_line(&mut p, 4)[0], rgb(1, 0, 0));
    // line 5 starts a new block: texel row 5 -> transparent
    assert_eq!(render_line(&mut p, 5)[0], 0);
}

#[test]
fn hires_mode5_box_filters_columns() {
    let mut p = new();
    p.write(0x05, 5);
    p.write(0x07, 0x04);
    p.write(0x0B, 0x01);
    p.write(0x2C, 0x01);
    p.write(0x2D, 0x01);
    set_cg(&mut p, 1, c15(31, 0, 0));
    set_cg(&mut p, 2, c15(0, 0, 31));
    // tile 0 (left char) all color 1, tile 1 (right char) all color 2
    put_tile4(&mut p, 0x1000, 0, solid(1));
    put_tile4(&mut p, 0x1000, 1, solid(2));
    set_vram(&mut p, 0x400, 0);
    let l = render_line(&mut p, 1);
    // left 8 hires columns red = screen pixels 0..3; right 8 = pixels 4..7 blue
    assert_eq!(l[0], rgb(31, 0, 0));
    assert_eq!(l[3], rgb(31, 0, 0));
    assert_eq!(l[4], rgb(0, 0, 31));
    assert_eq!(l[7], rgb(0, 0, 31));
    // Scrolling by 2 screen pixels... pixel 2 now reads hires column 4+..: still red; pixel 2+? check boundary moves left
    p.write(0x0D, 2);
    p.write(0x0D, 0);
    let l = render_line(&mut p, 1);
    assert_eq!(l[1], rgb(31, 0, 0));
    assert_eq!(l[2], rgb(0, 0, 31));
}

#[test]
fn offset_per_tile_mode2() {
    let mut p = new();
    p.write(0x05, 2);
    p.write(0x07, 0x04);
    p.write(0x09, 0x08); // BG3 offset map at 0x800
    p.write(0x0B, 0x01);
    p.write(0x2C, 0x01);
    for i in 1..=2u8 {
        set_cg(&mut p, i, c15(i as u16 * 10, 0, 0));
    }
    put_tile4(&mut p, 0x1000, 0, solid(1));
    put_tile4(&mut p, 0x1000, 1, solid(2));
    for i in 0..8 {
        set_vram(&mut p, 0x400 + i, if i == 2 { 1 } else { 0 });
        set_vram(&mut p, 0x420 + i, 0);
    }
    // tile column 2 (t=2) takes its offset from BG3 map column 1: hscroll 8 for BG1 -> shows tile 3 (=0)...
    // Use horizontal offset of 16 px so column 2 displays map column 4 (tile 0) instead of tile 1 at column 2.
    set_vram(&mut p, 0x801, 0x2000 | 16);
    let l = render_line(&mut p, 1);
    assert_eq!(l[16], rgb(10, 0, 0)); // would be tile 1 (20) without offset
    assert_eq!(l[8], rgb(10, 0, 0));
    p.write(0x09, 0x0C);
    let l = render_line(&mut p, 1);
    assert_eq!(l[16], rgb(20, 0, 0));
    // vertical offset from the second row: column 1 gets VOFS 8 -> row 9 of tile row 1 (empty map -> tile 0 color 1)
}

#[test]
fn vram_translation_modes() {
    for (mode, addr) in [(1u8, 0x21u16), (2, 0x41), (3, 0x81)] {
        let mut p = new();
        p.write(0x15, 0x80 | (mode << 2));
        p.write(0x16, addr as u8);
        p.write(0x17, (addr >> 8) as u8);
        p.write(0x18, 0xAB);
        p.write(0x19, 0xCD);
        assert_eq!(p.vram[0x09], 0xCDAB, "mode {mode}");
    }
    // Upper address bits are preserved.
    let mut p = new();
    p.write(0x15, 0x84);
    p.write(0x16, 0x21);
    p.write(0x17, 0x12);
    p.write(0x18, 1);
    p.write(0x19, 0);
    assert_eq!(p.vram[0x1209], 1);
}

#[test]
fn vram_increment_and_prefetch_buffer() {
    let mut p = new();
    p.write(0x15, 0x80);
    p.write(0x16, 0x10);
    p.write(0x17, 0x00);
    for v in [0x1111u16, 0x2222, 0x3333] {
        p.write(0x18, v as u8);
        p.write(0x19, (v >> 8) as u8);
    }
    assert_eq!(&p.vram[0x10..0x13], &[0x1111, 0x2222, 0x3333]);
    // VMADD write prefetches vram[A]. A read returns the buffer, then refills it from the
    // current (pre-increment) address and increments, so the first read repeats the word.
    p.write(0x16, 0x10);
    p.write(0x17, 0x00);
    assert_eq!(p.read(0x39, 0xFF), 0x11); // low read, no increment (increment on high)
    assert_eq!(p.read(0x3A, 0xFF), 0x11);
    assert_eq!(p.read(0x39, 0xFF), 0x11);
    assert_eq!(p.read(0x3A, 0xFF), 0x11);
    assert_eq!(p.read(0x39, 0xFF), 0x22);
    assert_eq!(p.read(0x3A, 0xFF), 0x22);
    assert_eq!(p.read(0x3A, 0xFF), 0x33);
    // Increment on low, step 32.
    p.write(0x15, 0x01);
    p.write(0x16, 0x10);
    p.write(0x17, 0x00);
    p.vram[0x30] = 0xAABB;
    assert_eq!(p.read(0x39, 0), 0x11);
    assert_eq!(p.vmadd, 0x30);
    assert_eq!(p.read(0x39, 0), 0x11);
    assert_eq!(p.read(0x39, 0), 0xBB);
    // Writes do not touch the prefetch buffer.
    p.write(0x16, 0x40);
    p.write(0x15, 0x80);
    p.write(0x18, 0xFF);
    p.write(0x19, 0xFF);
    assert_eq!(p.read(0x39, 0), 0);
}

#[test]
fn signed_multiply_result() {
    let mut p = new();
    p.write(0x1B, 0xFE);
    p.write(0x1B, 0xFF); // A = -2
    p.write(0x1C, 0x00);
    p.write(0x1C, 0x03); // B high byte = 3
    assert_eq!(p.read(0x34, 0), 0xFA);
    assert_eq!(p.read(0x35, 0), 0xFF);
    assert_eq!(p.read(0x36, 0), 0xFF);
    // large positive: 0x7FFF * 0x7F
    p.write(0x1B, 0xFF);
    p.write(0x1B, 0x7F);
    p.write(0x1C, 0);
    p.write(0x1C, 0x7F);
    let v = p.read(0x34, 0) as u32 | (p.read(0x35, 0) as u32) << 8 | (p.read(0x36, 0) as u32) << 16;
    assert_eq!(v, 0x7FFF * 0x7F);
    // negative B byte
    p.write(0x1C, 0xFF);
    p.write(0x1C, 0x80); // -128
    let v = p.read(0x34, 0) as u32 | (p.read(0x35, 0) as u32) << 8 | (p.read(0x36, 0) as u32) << 16;
    assert_eq!(v, (0x7FFFi32 * -128) as u32 & 0xFF_FFFF);
}

#[test]
fn scroll_register_latch() {
    let mut p = new();
    p.write(0x0D, 0x12);
    p.write(0x0D, 0x34);
    assert_eq!(p.hofs[0], 0x012); // (0x34<<8) | (0x12 & !7) | (prev & 7), 10 bits
    p.write(0x0E, 0x05); // VOFS shares the BG latch: (5<<8) | 0x34
    assert_eq!(p.vofs[0], 0x134);
    p.write(0x0F, 0x01);
    p.write(0x0F, 0x01);
    // (1<<8) | (1 & !7 = 0) | (prev hofs latch 1 & 7)
    assert_eq!(p.hofs[1], 0x101);
    // A plain 16-bit write: low then high
    p.write(0x0D, 0x7F);
    p.write(0x0D, 0x01);
    assert_eq!(p.hofs[0] & !7, 0x178 & !7);
}

#[test]
fn counter_latch_and_status_reads() {
    let mut p = new();
    p.latch_counters(0x123, 50);
    assert_eq!(p.read(0x3C, 0), 0x23);
    assert_eq!(p.read(0x3C, 0) & 1, 1); // high bit of 0x123
    assert_eq!(p.read(0x3C, 0), 0x23); // flip-flop wrapped around
    assert_eq!(p.read(0x3D, 0), 50);
    assert_eq!(p.read(0x3D, 0) & 1, 0);
    let st = p.read(0x3F, 0);
    assert_eq!(st & 0x40, 0x40);
    assert_eq!(st & 0x0F, 3);
    // reading $213F cleared the flag and reset the flip-flops
    assert_eq!(p.read(0x3F, 0) & 0x40, 0);
    assert_eq!(p.read(0x3C, 0), 0x23);
    assert_eq!(p.read(0x3E, 0) & 0x0F, 1);
    // $2137 and write-only registers return the open bus value
    assert_eq!(p.read(0x37, 0x5A), 0x5A);
    assert_eq!(p.read(0x05, 0x5A), 0x5A);
}

#[test]
fn field_flag_toggles_each_frame() {
    let mut p = new();
    p.set_vblank(true);
    let a = p.read(0x3F, 0) & 0x80;
    p.set_vblank(false);
    p.set_vblank(true);
    let b = p.read(0x3F, 0) & 0x80;
    assert_ne!(a, b);
}

#[test]
fn oam_port_latch_and_high_table() {
    let mut p = new();
    p.write(0x02, 0x00);
    p.write(0x03, 0x00);
    // Even write only latches; the pair is committed on the odd write.
    p.write(0x04, 0x11);
    assert_eq!(p.oam[0], 0);
    p.write(0x04, 0x22);
    assert_eq!(&p.oam[0..2], &[0x11, 0x22]);
    p.write(0x04, 0x33);
    p.write(0x04, 0x44);
    // high table: word address 0x100
    p.write(0x02, 0x00);
    p.write(0x03, 0x01);
    for i in 0..32u8 {
        p.write(0x04, i + 1);
    }
    assert_eq!(p.oam[512], 1);
    assert_eq!(p.oam[543], 32);
    // addresses past 0x21F mirror the 32-byte high table
    p.write(0x02, 0x10);
    p.write(0x03, 0x01);
    p.write(0x04, 0x99);
    assert_eq!(p.oam[512], 0x99);
    // readback
    p.write(0x02, 0x00);
    p.write(0x03, 0x00);
    let r: Vec<u8> = (0..4).map(|_| p.read(0x38, 0)).collect();
    assert_eq!(r, vec![0x11, 0x22, 0x33, 0x44]);
}

#[test]
fn cgram_port_roundtrip_and_open_bus_bit() {
    let mut p = new();
    p.write(0x21, 5);
    p.write(0x22, 0x34);
    assert_eq!(p.cgram[5], 0); // not committed until the second byte
    p.write(0x22, 0xFF); // bit 7 is ignored
    assert_eq!(p.cgram[5], 0x7F34);
    assert_eq!(p.cgadd, 6);
    p.write(0x21, 5);
    assert_eq!(p.read(0x3B, 0), 0x34);
    let hi = p.read(0x3B, 0);
    assert_eq!(hi & 0x7F, 0x7F);
    assert_eq!(p.cgadd, 6);
}

#[test]
fn render_rows_land_in_the_right_framebuffer_row_and_visible_lines() {
    let mut p = new();
    solid_bg1_row(&mut p);
    let mut fb = vec![0xDEAD_BEEFu32; WIDTH * HEIGHT];
    p.render_scanline(10, &mut fb);
    assert_eq!(fb[9 * WIDTH], rgb(31, 0, 0));
    assert_eq!(fb[10 * WIDTH], 0xDEAD_BEEF);
    assert_eq!(p.visible_lines(), 224);
    p.write(0x33, 4);
    assert_eq!(p.visible_lines(), 239);
}

/// DMA from VRAM as games do it: set VMADD, read $2139/$213A once to discard the stale word, then stream.
/// The stream must be vram[A], vram[A+1], ... with no shift (a save/restore round trip must not drift).
#[test]
fn vram_dma_read_after_dummy_read_is_not_shifted() {
    let mut p = new();
    p.write(0x15, 0x80);
    p.write(0x16, 0x00);
    p.write(0x17, 0x40);
    for i in 0..8u16 {
        p.write(0x18, i as u8 + 1);
        p.write(0x19, 0x10 + i as u8);
    }
    p.write(0x16, 0x00);
    p.write(0x17, 0x40);
    p.read(0x39, 0);
    p.read(0x3A, 0);
    for i in 0..8u16 {
        assert_eq!(p.read(0x39, 0), i as u8 + 1, "low {i}");
        assert_eq!(p.read(0x3A, 0), 0x10 + i as u8, "high {i}");
    }
}

/// The optimized renderer must give the pixels of the straightforward per-pixel one (`render_ref`) for any register,
/// VRAM, CGRAM and OAM contents: random scenes over every BG mode, hi-res, mosaic, windows, color math, sprites.
#[test]
fn optimized_renderer_matches_reference_on_random_scenes() {
    let mut s = 0x1234_5678_9ABC_DEF1u64;
    let mut rnd = move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s >> 11) as u32
    };
    let mut fa = vec![0u32; WIDTH * HEIGHT];
    let mut fb = vec![0u32; WIDTH * HEIGHT];
    let mut busy_lines = 0;
    for scene in 0..3000 {
        let mut p = Ppu::new();
        let sparse = rnd() % 3;
        for w in p.vram.iter_mut() {
            *w = if rnd() % 3 <= sparse { 0 } else { rnd() as u16 };
        }
        for c in p.cgram.iter_mut() {
            *c = (rnd() & 0x7FFF) as u16;
        }
        for b in p.oam.iter_mut() {
            *b = rnd() as u8;
        }
        p.write(0x00, (rnd() & 0x0F) as u8);
        p.write(0x01, rnd() as u8);
        p.write(
            0x05,
            (rnd() & 0x7F) as u8 & if rnd() % 2 == 0 { 0x0F } else { 0xFF },
        );
        p.write(0x06, if rnd() % 3 == 0 { rnd() as u8 } else { 0 });
        for r in 0x07..=0x0A {
            p.write(r, rnd() as u8);
        }
        p.write(0x0B, rnd() as u8);
        p.write(0x0C, rnd() as u8);
        for r in 0x0D..=0x14 {
            p.write(r, rnd() as u8);
            p.write(r, rnd() as u8);
        }
        p.write(0x1A, rnd() as u8);
        for r in 0x1B..=0x20 {
            p.write(r, rnd() as u8);
            p.write(r, rnd() as u8);
        }
        for r in 0x23..=0x25 {
            p.write(r, if rnd() % 2 == 0 { rnd() as u8 } else { 0 });
        }
        for r in 0x26..=0x29 {
            p.write(r, rnd() as u8);
        }
        p.write(0x2A, rnd() as u8);
        p.write(0x2B, rnd() as u8);
        p.write(0x2C, rnd() as u8);
        p.write(0x2D, rnd() as u8);
        p.write(0x2E, if rnd() % 2 == 0 { rnd() as u8 } else { 0 });
        p.write(0x2F, if rnd() % 2 == 0 { rnd() as u8 } else { 0 });
        p.write(0x30, rnd() as u8);
        p.write(0x31, rnd() as u8);
        for ch in 0..3u8 {
            p.write(0x32, (0x20 << ch) | (rnd() & 31) as u8);
        }
        p.write(0x33, rnd() as u8 & 0x4D);
        p.field = rnd() % 2 == 0;
        for _ in 0..3 {
            let y = 1 + (rnd() % 224) as u16;
            let (mut pa, mut pb) = (p.clone(), p.clone());
            fa.fill(0xAAAA_AAAA);
            fb.fill(0xAAAA_AAAA);
            pa.render_scanline(y, &mut fa);
            pb.ref_render(y, &mut fb);
            assert!(
                fa == fb,
                "scene {scene} line {y}: pixels differ at {:?}",
                fa.iter().zip(fb.iter()).position(|(a, b)| a != b)
            );
            assert_eq!(
                (pa.range_over, pa.time_over),
                (pb.range_over, pb.time_over),
                "scene {scene} line {y}: OBJ limit flags"
            );
            let row = &fa[(y as usize - 1) * WIDTH..y as usize * WIDTH];
            busy_lines += (row.iter().any(|&p| p != row[0])) as u32;
        }
    }
    assert!(
        busy_lines > 3000,
        "the random scenes must draw something ({busy_lines} lines with more than one color)"
    );
}

/// Pseudo-hires (SETINI bit 3) in a normal BG mode: the 512 output columns alternate subscreen (left) and main screen
/// (right) and the display shows their average.
#[test]
fn pseudo_hires_averages_subscreen_and_main_columns() {
    let mut p = new();
    mode1_bg1(&mut p);
    p.write(0x33, 0x08);
    set_cg(&mut p, 1, c15(31, 0, 0));
    put_tile4(&mut p, 0x1000, 0, solid(1));
    set_vram(&mut p, 0x400, 0);
    // BG2 on the subscreen: palette 1 color 1 = green 31
    p.write(0x2D, 0x02);
    set_cg(&mut p, 17, c15(0, 31, 0));
    put_tile4(&mut p, 0x2000, 0, solid(1));
    p.write(0x08, 0x08); // BG2 map at 0x800
    p.write(0x0B, 0x21); // BG1 chars 0x1000, BG2 chars 0x2000
    set_vram(&mut p, 0x800, 0x0400); // tile 0, palette 1
    let l = render_line(&mut p, 1);
    assert_eq!(
        l[5],
        (x8(31) / 2) << 16 | (x8(31) / 2) << 8,
        "main red averaged with sub green"
    );
}

/// Layers whose whole line is transparent must not change the output (the renderer skips them).
#[test]
fn empty_layers_and_empty_tiles_are_transparent() {
    let mut p = new();
    mode1_bg1(&mut p);
    p.write(0x2C, 0x1F);
    set_cg(&mut p, 0, c15(1, 2, 3));
    hide_sprites(&mut p);
    let l = render_line(&mut p, 1);
    assert!(l.iter().all(|&c| c == rgb(1, 2, 3)), "backdrop only");
}

fn lcg(s: &mut u32) -> u32 {
    *s = s.wrapping_mul(1664525).wrapping_add(1013904223);
    *s >> 8
}

/// Random writes to $2101-$2133 (video, background, window, color-math and VRAM/CGRAM/OAM port registers) and reads
/// of the counter latches.
fn churn(p: &mut Ppu, seed: &mut u32, n: usize) {
    for _ in 0..n {
        let r = lcg(seed);
        p.write(0x01 + (r >> 3) as u8 % 51, (r >> 11) as u8);
        if r & 7 == 0 {
            p.read(0x37 + (r >> 14) as u8 % 6, 0);
        }
    }
}

/// A random register/VRAM/OAM/CGRAM history, saved and restored into a fresh PPU, gives an equal PPU that keeps
/// behaving like the original: same state after more writes, same rendered lines.
#[test]
fn state_round_trips_through_bytes() {
    let mut seed = 99u32;
    let mut a = new();
    churn(&mut a, &mut seed, 6000);
    a.write(0x15, 0x80);
    a.write(0x16, 0);
    a.write(0x17, 0);
    for _ in 0..0x8000 {
        let r = lcg(&mut seed);
        a.write(0x18, r as u8);
        a.write(0x19, (r >> 8) as u8);
    }
    for i in 0..=255u8 {
        set_cg(&mut a, i, lcg(&mut seed) as u16 & 0x7FFF);
    }
    a.write(0x00, 0x0F);
    a.write(0x2C, 0x1F);
    let mut w = snes_state::Writer::default();
    a.state(&mut w);
    let mut b = Ppu::new();
    let mut r = snes_state::Reader::new(&w.buf);
    b.state(&mut r);
    r.finish().unwrap();
    assert!(a == b, "PPU differs after a state round trip");

    let mut seed2 = seed;
    churn(&mut a, &mut seed, 500);
    churn(&mut b, &mut seed2, 500);
    assert!(a == b, "PPU diverged after the restore");
    for p in [&mut a, &mut b] {
        p.write(0x2C, 0x17);
        p.write(0x2D, 0x00);
        p.write(0x00, 0x0F);
        p.write(0x2E, 0);
        p.write(0x2F, 0);
    }
    let (mut fa, mut fb) = (vec![0u32; WIDTH * HEIGHT], vec![0u32; WIDTH * HEIGHT]);
    for y in 1..224 {
        a.render_scanline(y, &mut fa);
        b.render_scanline(y, &mut fb);
    }
    assert!(fa == fb, "rendering diverged after the restore");
    assert!(fa.iter().any(|&p| p != fa[0]), "the scene is not blank");

    // Truncated or padded input is rejected.
    let mut r = snes_state::Reader::new(&w.buf[..w.buf.len() - 1]);
    Ppu::new().state(&mut r);
    assert!(r.finish().is_err());
    let padded = [&w.buf[..], &[0u8]].concat();
    let mut r = snes_state::Reader::new(&padded);
    Ppu::new().state(&mut r);
    assert!(r.finish().is_err());
}

/// The eight OBSEL size pairs (small, large) in pixels, from the hardware documentation.
#[test]
fn sprite_size_pairs_follow_obsel() {
    const PAIRS: [((usize, usize), (usize, usize)); 8] = [
        ((8, 8), (16, 16)),
        ((8, 8), (32, 32)),
        ((8, 8), (64, 64)),
        ((16, 16), (32, 32)),
        ((16, 16), (64, 64)),
        ((32, 32), (64, 64)),
        ((16, 32), (32, 64)),
        ((16, 32), (32, 32)),
    ];
    for (sel, (small, large)) in PAIRS.iter().enumerate() {
        for (is_large, (w, h)) in [(false, *small), (true, *large)] {
            let mut p = new();
            p.write(0x2C, 0x10);
            p.write(0x01, (sel as u8) << 5);
            set_cg(&mut p, 129, c15(31, 0, 0));
            for r in 0..8u16 {
                for c in 0..8u16 {
                    put_tile4(&mut p, 0, r * 16 + c, solid(1));
                }
            }
            hide_sprites(&mut p);
            obj(&mut p, 0, 0, 0, 0, 0, is_large);
            let last = render_line(&mut p, h as u16);
            assert_eq!(
                last[w - 1],
                rgb(31, 0, 0),
                "size {sel} large={is_large}: last pixel of the last row"
            );
            assert_eq!(last[w], 0, "size {sel} large={is_large}: width is {w}");
            assert_eq!(
                render_line(&mut p, h as u16 + 1)[0],
                0,
                "size {sel} large={is_large}: height is {h}"
            );
        }
    }
}

fn render_hq(p: &mut Ppu, y: u16, scale: usize, wide: bool) -> (Vec<u32>, HqOut) {
    let mut fb = vec![0u32; WIDTH * HEIGHT];
    let mut hq = HqOut::new(scale, wide);
    p.render_scanline_hq(y, &mut fb, &mut hq);
    (
        fb[(y as usize - 1) * WIDTH..y as usize * WIDTH].to_vec(),
        hq,
    )
}

fn hq_row(hq: &HqOut, y: u16, sub: usize) -> &[u32] {
    let w = hq.width();
    let r = (y as usize - 1) * hq.scale + sub;
    &hq.pixels(y as usize)[r * w..(r + 1) * w]
}

/// A Mode 7 plane that is a checker of eight distinct texels per tile, turned and scaled by a matrix.
fn m7_scene() -> Ppu {
    let mut p = new();
    setup_m7(&mut p);
    for row in 0..8 {
        for col in 0..8 {
            m7_pixel(&mut p, 1, row, col, ((row ^ col) & 7) as u8 + 1);
        }
    }
    for ty in 0..128 {
        for tx in 0..128 {
            m7_map(&mut p, tx, ty, 1);
        }
    }
    // A rotation by about 20 degrees and a 1.25x zoom out.
    for (reg, v) in [
        (0x1B, 0x00F0u16),
        (0x1C, 0xFF60),
        (0x1D, 0x00A0),
        (0x1E, 0x00F0),
    ] {
        p.write(reg, v as u8);
        p.write(reg, (v >> 8) as u8);
    }
    p
}

#[test]
fn hq_picture_at_scale_one_is_the_console_picture() {
    let mut p = m7_scene();
    let (native, hq) = render_hq(&mut p, 100, 1, false);
    assert_eq!(hq_row(&hq, 100, 0), &native[..]);
}

#[test]
fn hq_wide_keeps_the_console_columns_in_the_middle_and_sees_the_plane_beyond() {
    let mut p = m7_scene();
    let (native, hq) = render_hq(&mut p, 100, 1, true);
    let row = hq_row(&hq, 100, 0);
    assert_eq!(row.len(), 256 + 2 * WIDE_EXTRA);
    assert_eq!(&row[WIDE_EXTRA..WIDE_EXTRA + 256], &native[..]);
    // The checker continues past the edge: the extra columns are not the backdrop.
    assert!(row[..WIDE_EXTRA].iter().all(|&c| c != 0));
    assert!(row[WIDE_EXTRA + 256..].iter().all(|&c| c != 0));
}

#[test]
fn hq_samples_mode7_finer_than_the_console_and_keeps_every_other_scene_as_it_is() {
    let mut p = m7_scene();
    let (native, hq) = render_hq(&mut p, 100, 3, false);
    // The first sub-pixel of the first sub-row is the console's own sample.
    for x in 0..256 {
        assert_eq!(hq_row(&hq, 100, 0)[x * 3], native[x], "x={x}");
    }
    // The other sub-samples see different texels somewhere (a rotated plane has no pixel-sized texels).
    assert!((0..256).any(|x| hq_row(&hq, 100, 1)[x * 3 + 1] != native[x]));
    // Mode 1 scene: the console's pixels repeated, black bars when wide.
    let mut q = new();
    q.write(0x05, 0);
    q.write(0x2C, 1);
    set_cg(&mut q, 1, c15(31, 0, 0));
    put_tile2(&mut q, 0, 1, solid(1));
    set_vram(&mut q, 0, 1);
    let (native, hq) = render_hq(&mut q, 1, 2, true);
    let (w, m) = (hq.width(), WIDE_EXTRA * 2);
    for sub in 0..2 {
        let row = hq_row(&hq, 1, sub);
        assert_eq!(row.len(), w);
        assert!(row[..m].iter().all(|&c| c == 0) && row[w - m..].iter().all(|&c| c == 0));
        for x in 0..256 {
            assert_eq!(row[m + 2 * x], native[x]);
            assert_eq!(row[m + 2 * x + 1], native[x]);
        }
    }
}
