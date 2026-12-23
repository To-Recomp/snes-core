#!/usr/bin/env python3
"""Compare this crate's S-DSP/SPC700 with an external reference renderer (not part of this repository) on .spc snapshots.

usage: spc_compare.py SPC_RENDER SPC_REF FILE.spc [SECONDS] [--keep DIR]

SPC_RENDER is the built `spc_render` example (cargo build --release -p snes-spc --example spc_render); SPC_REF is
any program `SPC_REF IN.spc SECONDS OUT.wav` that renders the raw DSP output of the snapshot as 32 kHz stereo 16-bit WAV (for example a thin harness around a third-party SNES APU library that the user fetches and builds separately; none is vendored or linked here). Snapshots come from
`snes-frontend`'s `session` example (`spc FILE`) or any player. Both renderers start from the same snapshot (voices idle,
those named by KON restarting), run the SPC program and render raw DSP output (no filter or equalizer), so after the lag
between their sample clocks (this DSP has no pipeline delay, up to 5 samples) is removed the output should match to the
last bit or two; the report gives, per second, the mean absolute difference and the reference level. Needs numpy.
Exit status 1 when the mean difference of any second exceeds 0.5 % of the reference RMS.
"""
import subprocess, sys, tempfile, os, wave
import numpy as np


def read_wav(p):
    w = wave.open(p)
    return np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16).reshape(-1, 2).astype(np.float64)


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    keep = None
    if "--keep" in sys.argv:
        keep = sys.argv[sys.argv.index("--keep") + 1]
        args.remove(keep)
    if len(args) < 3:
        sys.exit(__doc__)
    render, refbin, spc = args[0], args[1], args[2]
    secs = float(args[3]) if len(args) > 3 else 10.0
    d = keep or tempfile.mkdtemp(prefix="spc_compare")
    os.makedirs(d, exist_ok=True)
    ours, ref = os.path.join(d, "ours.wav"), os.path.join(d, "ref.wav")
    subprocess.run([render, spc, str(secs), ours], check=True)
    subprocess.run([refbin, spc, str(secs), ref], check=True)
    a, g = read_wav(ours), read_wav(ref)
    n = min(len(a), len(g))
    if n < 32000:
        sys.exit(f"reference is only {n} samples long (silent song?)")
    best = None
    for lag in range(-16, 17):
        x = a[max(lag, 0):n] if lag >= 0 else a[:n + lag]
        y = g[:n - lag] if lag >= 0 else g[-lag:n]
        m = min(len(x), len(y))
        diff = np.abs(x[:m] - y[:m]).mean()
        if best is None or diff < best[0]:
            best = (diff, lag)
    lag = best[1]
    x = a[max(lag, 0):n] if lag >= 0 else a[:n + lag]
    y = g[:n - lag] if lag >= 0 else g[-lag:n]
    m = min(len(x), len(y))
    x, y = x[:m], y[:m]
    print(f"{os.path.basename(spc)}: lag {lag} samples, {m / 32000:.1f} s compared")
    bad = False
    for s in range(m // 32000):
        xs, ys = x[s * 32000:(s + 1) * 32000], y[s * 32000:(s + 1) * 32000]
        rms = np.sqrt((ys ** 2).mean())
        md = np.abs(xs - ys).mean()
        print(f"  s{s:2d} ref rms {rms:7.1f}  mean|diff| {md:7.2f}  max|diff| {np.abs(xs - ys).max():6.0f}  exact {100 * (xs == ys).mean():5.1f} %")
        bad |= md > 0.005 * max(rms, 1)
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
