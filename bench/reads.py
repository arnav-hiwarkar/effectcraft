import sys,re,statistics as S
w=[];t=[];d=[];h=s=f=e=0;c=[]
for l in sys.stdin:
    m=re.match(r'FLOW frame (\d+) waited ([\d.]+) took ([\d.]+) decode ([\d.]+) hit (\d+) seek (\d+) fed (\d+) evicted (\d+)',l)
    if m: w.append(float(m[2]));t.append(float(m[3]));d.append(float(m[4]));h+=int(m[5]);s+=int(m[6]);f+=int(m[7]);e+=int(m[8])
    m=re.match(r'FLOW convert ([\d.]+)',l)
    if m: c.append(float(m[1]))
if t: print(f'reads {len(t)} hits {h} seeks {s} packets fed {f} evicted {e} | lock wait {sum(w):.0f} ms, reading {sum(t):.0f} ms of which decode calls {sum(d):.0f} ms, conversions {len(c)}: {sum(c):.0f} ms (median {S.median(c) if c else 0:.2f})')
