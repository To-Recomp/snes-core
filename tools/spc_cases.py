#!/usr/bin/env python3
"""Synthetic S-DSP test cases as .spc files, compared with an external reference renderer through `spc_compare.py`.

usage: spc_cases.py SPC_RENDER SPC_REF [WORK_DIR] [--only NAME]

Each case builds a snapshot whose SPC700 sits in a `BRA $` loop, with BRR samples, a source directory and DSP registers set
up to exercise one feature (BRR filters and ranges, loop and end flags, envelopes, noise, pitch modulation, echo with FIR
and feedback, volume signs, mute). The two renderers must agree within the tolerance of `spc_compare.py` after removing the
constant lag of the reference (see there). Envelope and noise rates depend on the phase of the free-running DSP counter,
which a snapshot cannot carry, so those cases use only constant gain or the "every sample" rate 31.
"""
import os, random, struct, subprocess, sys, tempfile
import numpy as np
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import spc_compare as sc

DIR, SAMPLES, ECHO = 0x0200, 0x0400, 0x8000
R = dict(VOLL=0x0, VOLR=0x1, PL=0x2, PH=0x3, SRCN=0x4, ADSR1=0x5, ADSR2=0x6, GAIN=0x7)
MVOLL, MVOLR, EVOLL, EVOLR, KON, KOFF, FLG, EFB, PMON, NON, EON, DIRR, ESA, EDL = 0x0C, 0x1C, 0x2C, 0x3C, 0x4C, 0x5C, 0x6C, 0x0D, 0x2D, 0x3D, 0x4D, 0x5D, 0x6D, 0x7D


def brr(blocks):
    """blocks: list of (range, filter, flags, 16 nibbles)."""
    out = bytearray()
    for rng, filt, flags, nib in blocks:
        out.append(rng << 4 | filt << 2 | flags)
        for i in range(0, 16, 2):
            out.append((nib[i] & 15) << 4 | (nib[i + 1] & 15))
    return bytes(out)


def make_sample(rnd, nblocks, loop, filt_mix=True, rng_choices=(2, 6, 9, 12)):
    blocks = []
    for b in range(nblocks):
        filt = rnd.choice([0, 1, 2, 3]) if (filt_mix and b > 0) else 0
        rng = rnd.choice(rng_choices)
        flags = 0
        if b == nblocks - 1:
            flags = 3 if loop else 1
        blocks.append((rng, filt, flags, [rnd.randrange(16) for _ in range(16)]))
    return brr(blocks)


def snapshot(setup):
    ram = bytearray(65536)
    regs = bytearray(128)
    ram[2:4] = bytes([0x2F, 0xFE])
    regs[DIRR] = DIR >> 8
    regs[FLG] = 0x20  # echo writes off, noise off
    regs[MVOLL] = regs[MVOLR] = 0x7F
    setup(ram, regs)
    f = bytearray(0x10200)
    f[:33] = b"SNES-SPC700 Sound File Data v0.30"
    f[33:37] = bytes([26, 26, 26, 30])
    f[0xA9:0xAC] = b"600"
    f[0xAC:0xB1] = b"00000"
    f[0x25:0x27] = (2).to_bytes(2, "little")
    f[0x2B] = 0xEF
    f[0x100:0x10100] = ram
    f[0x10100:0x10180] = regs
    return bytes(f)


def place(ram, regs, v, sample_addr, loop_addr, **kw):
    n = v
    ram[DIR + n * 4:DIR + n * 4 + 4] = struct.pack("<HH", sample_addr, loop_addr)
    regs[v * 16 + R["SRCN"]] = n
    for k, val in kw.items():
        regs[v * 16 + R[k.upper()]] = val & 255


def case_filters(ram, regs):
    rnd = random.Random(1)
    addr = SAMPLES
    for v in range(8):
        s = make_sample(rnd, 24, True)
        ram[addr:addr + len(s)] = s
        place(ram, regs, v, addr, addr + 9, volL=0x10 + v * 2, volR=0x20 - v, pl=0x40 + v * 90 & 255, ph=0x04 + v, adsr1=0, gain=0x60)
        addr += len(s) + 16
    regs[KON] = 0xFF


def case_end_noloop(ram, regs):
    rnd = random.Random(2)
    addr = SAMPLES
    for v in range(4):
        s = make_sample(rnd, 3 + v, False, rng_rng if False else (9, 12))
        ram[addr:addr + len(s)] = s
        place(ram, regs, v, addr, addr, voll=0x30, volr=0x30, pl=0x00, ph=0x10 + v * 4, adsr1=0, gain=0x7F)
        addr += len(s) + 16
    regs[KON] = 0x0F


def case_range_extremes(ram, regs):
    rnd = random.Random(3)
    addr = SAMPLES
    for v, rng in enumerate((0, 12, 13, 15)):
        blocks = [(rng, rnd.choice([0, 1, 2, 3]), 3 if b == 5 else 0, [rnd.randrange(16) for _ in range(16)]) for b in range(6)]
        s = brr(blocks)
        ram[addr:addr + len(s)] = s
        place(ram, regs, v, addr, addr, voll=0x7F, volr=0x60, pl=0x00, ph=0x10, adsr1=0, gain=0x7F)
        addr += len(s) + 16
    regs[KON] = 0x0F


def case_pmon(ram, regs):
    rnd = random.Random(4)
    addr = SAMPLES
    for v in range(4):
        s = make_sample(rnd, 8, True, True, (7, 9, 10))
        ram[addr:addr + len(s)] = s
        place(ram, regs, v, addr, addr, voll=0x30, volr=0x30, pl=0x00, ph=0x08, adsr1=0, gain=0x7F)
        addr += len(s) + 16
    regs[PMON] = 0b1110
    regs[KON] = 0x0F


def case_noise(ram, regs):
    rnd = random.Random(5)
    s = make_sample(rnd, 4, True)
    ram[SAMPLES:SAMPLES + len(s)] = s
    for v in range(4):
        place(ram, regs, v, SAMPLES, SAMPLES, voll=0x20 + v * 8, volr=0x30 - v * 8, pl=0x00, ph=0x10, adsr1=0, gain=0x40 + v * 16)
    regs[NON] = 0b1010
    regs[FLG] = 0x20 | 0x1F
    regs[KON] = 0x0F


def case_echo(ram, regs, edl=3, efb=0x50, fir=None, eon=0xFF, evol=(0x30, -0x30 & 255)):
    rnd = random.Random(6)
    addr = SAMPLES
    for v in range(4):
        s = make_sample(rnd, 10, True)
        ram[addr:addr + len(s)] = s
        place(ram, regs, v, addr, addr + 9, voll=0x30, volr=0x28, pl=0x80 + v * 31 & 255, ph=0x08 + v, adsr1=0, gain=0x5F)
        addr += len(s) + 16
    regs[ESA] = ECHO >> 8
    regs[EDL] = edl
    regs[EFB] = efb
    regs[EON] = eon
    regs[EVOLL], regs[EVOLR] = evol
    regs[FLG] = 0x00  # echo writes on
    fir = fir or [0x7F, 0x20, 0xE0, 0x10, 0xF0, 0x08, 0xF8, 0x04]
    for k, c in enumerate(fir):
        regs[k * 16 + 0x0F] = c & 255
    regs[KON] = 0x0F


def case_echo_fir_sat(ram, regs):
    case_echo(ram, regs, edl=2, efb=0x7F, fir=[0x7F] * 8, evol=(0x7F, 0x7F))


def case_edl0(ram, regs):
    case_echo(ram, regs, edl=0, efb=0x40)


def case_negvol(ram, regs):
    case_filters(ram, regs)
    regs[MVOLL] = 0x90
    regs[MVOLR] = 0x7F
    for v in range(8):
        regs[v * 16 + 1] = (-regs[v * 16 + 1]) & 255 if v % 2 else regs[v * 16 + 1]


CASES = {f.__name__[5:]: f for f in (case_filters, case_end_noloop, case_range_extremes, case_pmon, case_noise, case_echo,
                                      case_echo_fir_sat, case_edl0, case_negvol)}


def main():
    a = [x for x in sys.argv[1:] if not x.startswith("--")]
    only = sys.argv[sys.argv.index("--only") + 1] if "--only" in sys.argv else None
    if only:
        a.remove(only)
    if len(a) < 2:
        sys.exit(__doc__)
    render, ref = a[0], a[1]
    work = a[2] if len(a) > 2 else tempfile.mkdtemp(prefix="spc_cases")
    os.makedirs(work, exist_ok=True)
    worst = 0
    for name, fn in CASES.items():
        if only and name != only:
            continue
        p = os.path.join(work, name + ".spc")
        open(p, "wb").write(snapshot(fn))
        subprocess.run([render, p, "3", os.path.join(work, "o.wav")], check=True)
        subprocess.run([ref, p, "3", os.path.join(work, "r.wav")], check=True)
        x, y = sc.read_wav(os.path.join(work, "o.wav")), sc.read_wav(os.path.join(work, "r.wav"))
        n = min(len(x), len(y))
        best = None
        for lag in range(0, 12):
            d = np.abs(x[:n - lag] - y[lag:n]).mean()
            if best is None or d < best[0]:
                best = (d, lag)
        d, lag = best
        rms = np.sqrt((y ** 2).mean())
        rel = 100 * d / max(rms, 1)
        worst = max(worst, rel)
        print(f"{name:18s} lag {lag:2d} mean|diff| {d:8.2f} ref rms {rms:8.1f}  {rel:6.2f} %")
    sys.exit(1 if worst > 1.0 else 0)


if __name__ == "__main__":
    main()
