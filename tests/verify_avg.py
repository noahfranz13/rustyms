"""Check rustyms averaging against casatools' mstransform.

For each averaging setup, mstransform writes an averaged copy of the test
MS. rustyms then plots that copy without averaging (its plain output is
checked against casatools by verify.py) and the original MS with the same
averaging; plotted sample counts must match exactly and x/y ranges to
float32 precision.

Usage: python3 verify_avg.py <path/to/rustyms binary> <test.ms> <scratch dir>
"""
import os, re, shutil, subprocess, sys
import numpy as np
from casatasks import mstransform

BIN, MS, SCRATCH = sys.argv[1], sys.argv[2], sys.argv[3]
os.makedirs(SCRATCH, exist_ok=True)


def rustyms(vis, xaxis, yaxis, ydc, extra):
    png = os.path.join(SCRATCH, "verify_avg.png")
    args = [BIN, vis, "--xaxis", xaxis, "--yaxis", yaxis, "--ydatacolumn", ydc, "--plotfile", png, *extra]
    out = subprocess.run(args, capture_output=True, text=True)
    if out.returncode != 0:
        return f"error: {out.stderr.strip().splitlines()[-1]}"
    n = int(re.search(r"plotted (\d+) samples", out.stdout).group(1))
    rng = [tuple(map(float, m)) for m in re.findall(r"range: \[(\S+), (\S+)\]", out.stdout)]
    return n, rng[0], rng[1]


# (name, datacolumn, mstransform args, rustyms averaging flags)
SETUPS = [
    ("chan 4", "data", dict(chanaverage=True, chanbin=4), ["--avgchannel", "4"]),
    ("chan 4 corrected", "corrected", dict(chanaverage=True, chanbin=4), ["--avgchannel", "4"]),
    ("chan 5 (partial bin)", "data", dict(chanaverage=True, chanbin=5), ["--avgchannel", "5"]),
    ("time 30s", "data", dict(timeaverage=True, timebin="30s"), ["--avgtime", "30"]),
    ("time 25s", "corrected", dict(timeaverage=True, timebin="25s"), ["--avgtime", "25"]),
    ("time 60s + chan 8", "corrected", dict(timeaverage=True, timebin="60s", chanaverage=True, chanbin=8),
     ["--avgtime", "60", "--avgchannel", "8"]),
    ("time 400s avgscan", "data", dict(timeaverage=True, timebin="400s", timespan="scan"), ["--avgtime", "400", "--avgscan"]),
    ("time 400s avgscan+avgfield", "data", dict(timeaverage=True, timebin="400s", timespan="scan,state,field"),
     ["--avgtime", "400", "--avgscan", "--avgfield"]),
]
AXES = [("chan", "amp"), ("freq", "real"), ("time", "imag"), ("uvdist", "phase"), ("time", "amp")]

fails = total = 0
for name, dc, mst, flags in SETUPS:
    out = os.path.join(SCRATCH, "avg_" + re.sub(r"\W+", "_", name) + ".ms")
    shutil.rmtree(out, ignore_errors=True)
    mstransform(vis=MS, outputvis=out, datacolumn=dc, keepflags=True, **mst)
    for xaxis, yaxis in AXES:
        total += 1
        want = rustyms(out, xaxis, yaxis, "data", [])
        got = rustyms(MS, xaxis, yaxis, dc, flags)
        ok = (isinstance(want, tuple) and isinstance(got, tuple) and want[0] == got[0]
              and np.allclose(want[1], got[1], rtol=1e-5, atol=1e-6)
              and np.allclose(want[2], got[2], rtol=1e-5, atol=1e-6))
        fails += not ok
        print(f"{'PASS' if ok else 'FAIL'}  {name:28s} {yaxis} vs {xaxis}")
        if not ok:
            print(f"      mstransform: {want}\n      rustyms:     {got}")
print(f"\n{total - fails}/{total} passed")
sys.exit(1 if fails else 0)
