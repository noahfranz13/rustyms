import casatools, numpy as np
sm=casatools.simulator(); me=casatools.measures(); qa=casatools.quanta()
cfg=casatools.ctsys.resolve('alma/simmos/vla.a.cfg')
x,y,z,d,names=[],[],[],[],[]
for l in open(cfg):
    if l.startswith('#') or not l.strip(): continue
    p=l.split(); x.append(float(p[0]));y.append(float(p[1]));z.append(float(p[2]));d.append(float(p[3]));names.append(p[4])
sm.open('sim.ms')
sm.setconfig(telescopename='VLA',x=x,y=y,z=z,dishdiameter=d,mount=['alt-az']*len(x),antname=names,padname=names,coordsystem='global',referencelocation=me.observatory('VLA'))
sm.setspwindow(spwname='C',freq='6GHz',deltafreq='1MHz',freqresolution='1MHz',nchannels=256,stokes='RR RL LR LL')
sm.setfeed(mode='perfect R L')
sm.setfield(sourcename='src',sourcedirection=me.direction('J2000','12h00m00','40d00m00'))
sm.setlimits(shadowlimit=0.001,elevationlimit='8deg'); sm.setauto(autocorrwt=0.0)
sm.settimes(integrationtime='5s',usehourangle=True,referencetime=me.epoch('utc','2026/01/01'))
sm.observe('src','C',starttime='0s',stoptime='3600s')
sm.setnoise(mode='simplenoise',simplenoise='1Jy'); sm.corrupt(); sm.close()
