import json,glob,statistics as st,sys
for f in sorted(sys.argv[1:]):
  for r in json.load(open(f))['results']:
    w=sorted(m['time_wall_clock']['value'] for m in r['measurements'])
    c=sorted(m['time_cpu']['value'] for m in r['measurements'])
    print(f.split('/')[-1].ljust(20), r['command'][:36].ljust(36), 'wall median %.3f range %.3f-%.3f n %d | cpu median %.1f'%(st.median(w),w[0],w[-1],len(w),st.median(c)))
