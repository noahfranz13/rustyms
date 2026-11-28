"""Simulate a small but varied VLA Measurement Set for testing rustyms.

Features: 2 fields, 2 spws with different channel counts and polarization
setups, 6 scans, autocorrelations, DATA/MODEL_DATA/CORRECTED_DATA that all
differ, non-uniform WEIGHT/SIGMA plus WEIGHT_SPECTRUM (but no SIGMA_SPECTRUM), and flags.

Usage: python3 make_test_ms.py <output.ms>
"""
import shutil, sys
import numpy as np
import casatools
from casatasks import clearcal, flagdata, initweights

out = sys.argv[1]
shutil.rmtree(out, ignore_errors=True)
sm, me, tb = casatools.simulator(), casatools.measures(), casatools.table()

cfg = casatools.ctsys.resolve("alma/simmos/vla.a.cfg")
rows = [l.split() for l in open(cfg) if l.strip() and not l.startswith("#")]
x, y, z = ([float(r[i]) for r in rows] for i in range(3))
names = [r[4] for r in rows]

sm.open(out)
sm.setconfig(telescopename="VLA", x=x, y=y, z=z, dishdiameter=[25.0] * len(x),
             mount=["alt-az"] * len(x), antname=names, padname=names,
             coordsystem="global", referencelocation=me.observatory("VLA"))
sm.setspwindow(spwname="A", freq="4GHz", deltafreq="2MHz", freqresolution="2MHz",
               nchannels=64, stokes="RR RL LR LL")
sm.setspwindow(spwname="B", freq="8GHz", deltafreq="4MHz", freqresolution="4MHz",
               nchannels=32, stokes="RR LL")
sm.setfeed(mode="perfect R L")
sm.setfield(sourcename="src1", sourcedirection=me.direction("J2000", "12h00m00", "40d00m00"))
sm.setfield(sourcename="src2", sourcedirection=me.direction("J2000", "12h30m00", "20d00m00"))
sm.setlimits(shadowlimit=0.001, elevationlimit="8deg")
sm.setauto(autocorrwt=1.0)
sm.settimes(integrationtime="10s", usehourangle=True,
            referencetime=me.epoch("utc", "2026/01/01"))
t = 0
for field, spw in [("src1", "A"), ("src2", "A"), ("src1", "B"),
                   ("src2", "B"), ("src1", "A"), ("src2", "B")]:
    sm.observe(field, spw, starttime=f"{t}s", stoptime=f"{t + 180}s")
    t += 200
sm.setnoise(mode="simplenoise", simplenoise="1Jy")
sm.corrupt()
sm.close()

clearcal(vis=out, addmodel=True)  # creates MODEL_DATA and CORRECTED_DATA columns
initweights(vis=out, wtmode="nyq", dowtsp=True)  # creates WEIGHT/SIGMA_SPECTRUM

rng = np.random.default_rng(42)
tb.open(out, nomodify=False)
for r in range(tb.nrows()):
    d = tb.getcell("DATA", r)
    tb.putcell("CORRECTED_DATA", r, (d * 1.5 * np.exp(0.5j)).astype(np.complex64))
    tb.putcell("MODEL_DATA", r, np.full(d.shape, 2.0 + 0.5j, dtype=np.complex64))
    w = rng.uniform(0.5, 2.0, d.shape[0]).astype(np.float32)
    tb.putcell("WEIGHT", r, w)
    tb.putcell("SIGMA", r, (1 / np.sqrt(w)).astype(np.float32))
    wsp = (w[:, None] * rng.uniform(0.8, 1.2, d.shape)).astype(np.float32)
    tb.putcell("WEIGHT_SPECTRUM", r, wsp)  # no SIGMA_SPECTRUM: exercises the fallback
tb.close()

# Two scan intents: target (state 0) for src1, phase calibrator (state 1) for src2.
tb.open(out + "/STATE", nomodify=False)
tb.addrows(1)
tb.putcol("OBS_MODE", np.array(["OBSERVE_TARGET#ON_SOURCE", "CALIBRATE_PHASE#ON_SOURCE"]))
tb.close()
tb.open(out, nomodify=False)
tb.putcol("STATE_ID", tb.getcol("FIELD_ID"))
tb.close()

flagdata(vis=out, mode="manual", antenna="W24", flagbackup=False)
flagdata(vis=out, mode="manual", spw="0:10~15", flagbackup=False)
flagdata(vis=out, mode="manual", scan="4", correlation="LL", flagbackup=False)
print("wrote", out)
