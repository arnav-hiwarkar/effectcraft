# perf script (tid, time, ip, sym) on stdin: CPU and wall share by step of the pixel's way, cores in use
import sys,re,collections
STEP=[('patch: copy of the picture',r'patched|pipeline::patch|same_pixels'),
 ('encoder: planes in',r'craft_video::.*(::import|load_block|LowRes::new)'),
 ('decode',r'craft_video::(h264|hevc|prores|av1|vp9)::(?!enc)|craft_video::h264::dec|filmcraft_codecs'),
 ('footage: picture to planes',r'to_craft_frame|plane_u8|plane_u16'),
 ('footage: YUV to RGB',r'effectcraft_media::convert'),
 ('footage: RGBA8 to f32 / copies',r'footage_buf|footage_layout|copy_converted'),
 ('RGB to YUV',r'rgba_to_yuv|raster::yuv|luma_row|chroma_row|yuv420_row_pair|rgb.*to_yuv'),
 ('pack RGBA8',r'Pack|map_rgba8|to_rgba8|raster::pack'),
 ('encode',r'craft_video::.*(enc|Enc)|craft_video::par'),
 ('PNG',r'png|flate|zlib|deflate'),
 ('patch',r'pipeline::patch'),
 ('damage',r'find_damage|::damage'),
 ('effects',r'effectcraft_effects|adjust'),
 ('draw',r'raster::warp|raster::over|render::canvas'),
 ('text/shape',r'effectcraft_text|effectcraft_path|styled'),
 ('render, other',r'effectcraft_render'),
 ('mux/write',r'Mp4Writer|isobmff|export::out'),
 ('audio',r'craft_audio|audio'),
 ('media, other',r'effectcraft_media|craft_media'),
 ('export, other',r'effectcraft_export')]
STEP=[(n,re.compile(r)) for n,r in STEP]
DEC=re.compile(r'encode')
rows=[]; fault=collections.Counter(); own=collections.defaultdict(collections.Counter)
def flush(h,st):
    if h is None: return
    s=None
    for l in st:
        for n,r in STEP:
            if n=='decode' and DEC.search(l): continue
            if r.search(l): s=n; break
        if s: break
    s=s or ('start/idle runtime' if any('rayon' in l for l in st) else 'other')
    if any('page_fault' in l or 'asm_exc_page' in l for l in st): fault[s]+=1
    rows.append((h,s)); own[s][re.sub(r'^[0-9a-f]+ ','',st[0] if st else '?')[:130]]+=1
h=None; st=[]
for l in sys.stdin:
    if not l.strip(): flush(h,st); h=None; st=[]
    elif l[0] in '\t' or l.startswith('          '): st.append(l.strip())
    else:
        m=re.search(r'([\d.]+):\s*$',l)
        if m: h=float(m[1]); st=[]
        else: st.append(l.strip())
flush(h,st)
if not rows: print('no samples'); sys.exit()
t0=min(t for t,_ in rows); t1=max(t for t,_ in rows); B=0.01; N=int((t1-t0)/B)+1
bins=[collections.Counter() for _ in range(N)]
for t,s in rows: bins[int((t-t0)/B)][s]+=1
wall=collections.Counter(); cores=collections.Counter(); cpu=collections.Counter(); idle=0; hist=collections.Counter()
for b in bins:
    n=sum(b.values()); c=n/(499*B); hist[min(4,round(c))]+=1
    if not n: idle+=1; continue
    for s,k in b.items(): wall[s]+=k/n; cpu[s]+=k; cores[s]+=k*c
T=len(rows)
print(f'wall {t1-t0:.2f} s, {T/499/(t1-t0):.2f} cores in use; time with N cores busy: '+', '.join(f'{k}: {100*v/N:.0f}%' for k,v in sorted(hist.items())))
print(f'{"step":34}{"wall %":>8}{"cpu %":>8}{"cpu s":>8}{"cores":>7}{"faults %":>9}')
for s,v in wall.most_common(): print(f'{s:34}{100*v/N:8.1f}{100*cpu[s]/T:8.1f}{cpu[s]/499:8.2f}{cores[s]/cpu[s]:7.2f}{100*fault[s]/T:9.1f}')
print(f'{"nothing runs":34}{100*idle/N:8.1f}')
for s,_ in wall.most_common(7):
    print('  ',s,'|',' ; '.join(f'{100*k/T:.1f}% {n}' for n,k in own[s].most_common(6)))
