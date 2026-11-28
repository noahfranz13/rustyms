import casatools, numpy as np, time
NC,NF,NR=4,256,252720; TC,TF,TR=4,100,100
ntf=-(-NF//TF); ntr=-(-NR//TR)
def direct():
    raw=np.fromfile('sim.ms/table.f2_TSM1',dtype='<c8')            # little-endian complex64
    t=raw.reshape(ntr,ntf,TR,TF,TC)                                  # tile grid, Fortran->C reversed
    out=t.transpose(0,2,1,3,4).reshape(ntr*TR,ntf*TF,TC)[:NR,:NF,:]  # (row, chan, corr)
    return np.ascontiguousarray(out)
t0=time.perf_counter(); d=direct(); dt=time.perf_counter()-t0
print(f'direct numpy decode of DATA: {dt:.2f}s  {NR*NF*NC*8/dt/1e9:.2f} GB/s')
t0=time.perf_counter(); a=np.abs(d); print(f'np.abs on decoded: {time.perf_counter()-t0:.2f}s')
tb=casatools.table(); tb.open('sim.ms')
ref=tb.getcol('DATA',startrow=123000,nrow=3000)   # casatools gives (corr, chan, row)
print('matches casatools subset:', np.array_equal(ref.transpose(2,1,0), d[123000:126000]))
t0=time.perf_counter(); tb.getcol('DATA',startrow=0,nrow=5000); print(f'getcol 5000 rows: {time.perf_counter()-t0:.2f}s (getcell loop was 0.14s)')
t0=time.perf_counter(); x=tb.getcol('FLAG'); print(f'getcol FLAG (bool, {x.nbytes/1e9:.2f} GB): {time.perf_counter()-t0:.2f}s')
