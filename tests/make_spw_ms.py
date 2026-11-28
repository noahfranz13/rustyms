"""Simulate a small MS with two spectral windows observed at the same times,
for testing averaging across spws (avgspw).

Two spws of 16 channels (RR, LL) are observed simultaneously for 3 minutes.
SIGMA differs per spw so the weighted average is non-trivial, and a few
channels of spw 1 are flagged.

Usage: python3 make_spw_ms.py <output.ms>
"""
import shutil, sys
import numpy as np
import casatools
from casatasks import flagdata

out = sys.argv[1]
shutil.rmtree(out, ignore_errors=True)
sm, me, tb = casatools.simulator(), casatools.measures(), casatools.table()

cfg = casatools.ctsys.resolve("alma/simmos/vla.a.cfg")
rows = [l.split() for l in open(cfg) if l.strip() and not l.startswith("#")][:8]
x, y, z = ([float(r[i]) for r in rows] for i in range(3))
names = [r[4] for r in rows]

sm.open(out)
sm.setconfig(telescopename="VLA", x=x, y=y, z=z, dishdiameter=[25.0] * len(x),
             mount=["alt-az"] * len(x), antname=names, padname=names,
             coordsystem="global", referencelocation=me.observatory("VLA"))
sm.setspwindow(spwname="A", freq="5GHz", deltafreq="4MHz", freqresolution="4MHz", nchannels=16, stokes="RR LL")
sm.setspwindow(spwname="B", freq="6GHz", deltafreq="4MHz", freqresolution="4MHz", nchannels=16, stokes="RR LL")
sm.setfeed(mode="perfect R L")
sm.setfield(sourcename="src", sourcedirection=me.direction("J2000", "12h00m00", "40d00m00"))
sm.setlimits(shadowlimit=0.001, elevationlimit="8deg")
sm.setauto(autocorrwt=0.0)
sm.settimes(integrationtime="10s", usehourangle=True, referencetime=me.epoch("utc", "2026/01/01"))
for spw in ["A", "B"]:
    sm.observe("src", spw, starttime="0s", stoptime="180s")
sm.setnoise(mode="simplenoise", simplenoise="1Jy")
sm.corrupt()
sm.close()

tb.open(out, nomodify=False)
dd = tb.getcol("DATA_DESC_ID")
sigma = tb.getcol("SIGMA")
sigma[:, dd == 1] *= 2.0  # spw 1 gets a quarter of the weight
tb.putcol("SIGMA", sigma)
# The simulator gives each observe() call its own scan; real simultaneous
# spws share one (and plotms only averages within a scan).
tb.putcol("SCAN_NUMBER", np.ones(tb.nrows(), dtype=np.int32))
tb.close()
flagdata(vis=out, mode="manual", spw="1:3~5", flagbackup=False)
print("wrote", out)
