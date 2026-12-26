# perf script (tid cpu time ip sym) on stdin -> share of the wall time with 0..4 cores busy, and what runs when few are
import sys,re,collections
W=0.004; bins=collections.defaultdict(lambda:(collections.Counter(),[])); t0=t1=None; tot=collections.Counter(); n=0
raw=[]; head=None
for l in sys.stdin:
    if len(raw)<6: raw.append(l)
    h=re.match(r"\s*(?:\S+\s+)?(\d+)\s+\[(\d+)\]\s+([\d.]+):(.*)",l)
    if h: head=h; rest=h[4]
    else: rest=l
    m=re.search(r"\b[0-9a-f]{5,}\s+(\S.*)",rest)
    if not m or not head: continue
    m=[None,head[1],head[2],head[3],m[1]]; m[1]=head[2]; head=None
    t=float(m[3]); t0=t if t0 is None else t0; t1=t; s=re.sub(r"craft_video::|effectcraft_|::\{closure#\d+\}|<|>","",m[4])[:90]
    b=bins[int((t-t0)/W)]; b[0][m[1]]+=1; b[1].append(s); tot[s]+=1; n+=1
if not n: sys.exit("no samples: "+repr(raw))
N=int((t1-t0)/W)+1; level=collections.Counter(); few=collections.Counter()
for i in range(N):
    c,ss=bins.get(i,(collections.Counter(),[])); k=round(sum(c.values())/(W*997)); k=min(k,4); level[k]+=1
    if k<=1: few.update(ss)
print("wall %.1f s, cores busy on average %.2f"%(t1-t0,n/997/(t1-t0)))
print("share of the wall time by busy cores:"," ".join("%d: %.0f%%"%(k,100*level[k]/N) for k in range(5)))
print("-- while at most one core is busy (share of all wall time)")
for s,v in few.most_common(14): print("%5.1f%% %s"%(100*v/997/(t1-t0),s))
print("-- all CPU time")
for s,v in tot.most_common(22): print("%5.1f%% %s"%(100*v/n,s))
