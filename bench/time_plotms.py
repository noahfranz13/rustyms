import time
for i in range(2):
    t0=time.time()
    plotms(vis='sim.ms', xaxis='uvdist', yaxis='amp', ydatacolumn='data', showgui=False,
           plotfile=f'plotms_{i}.png', width=1200, height=800, overwrite=True, clearplots=True)
    print(f'PLOTMS_RUN {i}: {time.time()-t0:.1f}s', flush=True)
