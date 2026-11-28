import casatools, time, numpy as np, os, subprocess
tb=casatools.table(); tb.open('sim.ms')
dm=tb.getdminfo()
for k,v in dm.items():
    if 'DATA' in v['COLUMNS']: print('DATA in', k, v['TYPE'], v.get('SPEC',{}).get('DEFAULTTILESHAPE'))
nrow=tb.nrows(); print('nrow',nrow)
def t(label,f,nbytes):
    t0=time.perf_counter(); f(); dt=time.perf_counter()-t0
    print(f'{label:45s} {dt:7.2f}s  {nbytes/dt/1e9:6.2f} GB/s'); return dt
size=os.path.getsize('sim.ms/table.f2_TSM1')
# warm cache for all three candidate files
for f in ['sim.ms/table.f2_TSM1','sim.ms/table.f4_TSM1','sim.ms/table.f5_TSM1']: subprocess.run(['cat',f],stdout=subprocess.DEVNULL)
t('raw read of one 2.4GB tile file (warm cache)', lambda: subprocess.run(['cat','sim.ms/table.f2_TSM1'],stdout=subprocess.DEVNULL), size)
data_bytes=nrow*256*4*8
t('tb.getcol DATA, whole column', lambda: tb.getcol('DATA'), data_bytes)
def chunked(n=20000):
    for s in range(0,nrow,n): tb.getcol('DATA',startrow=s,nrow=min(n,nrow-s))
t('tb.getcol DATA, 20k-row chunks', chunked, data_bytes)
N=5000
dt=t(f'tb.getcell DATA, {N} rows one-by-one', lambda: [tb.getcell('DATA',i) for i in range(N)], N*256*4*8)
print(f'   -> extrapolated full column: {dt*nrow/N:.1f}s')
t('tb.getcol DATA + np.abs (amp for plotting)', lambda: np.abs(tb.getcol('DATA')), data_bytes)
tb.close()
ms=casatools.ms(); ms.open('sim.ms')
def msget():
    ms.selectinit(datadescid=0); ms.getdata(['amplitude','uvdist'])
t('ms.getdata amplitude+uvdist (plotms-like)', msget, data_bytes)
ms.close()
