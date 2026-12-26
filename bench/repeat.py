# repeat.py PROJECT: a first export, the same again, and one after an edit of one second, with and without the kept pieces.
import sys,os,json,time,glob,shutil,hashlib,subprocess,re
W=os.environ['BENCH']; D=os.path.dirname(os.path.abspath(__file__)); p=sys.argv[1]
comp='EffectCraft Intro' if p=='demo' else 'Main'; A=f'{W}/proj/{p}.ecproj'; B=f'{W}/proj/{p}-edited.ecproj'
FPS=30000/1001 if p=='demo' else 30; FROM=0.5 if p=='moving' else 2.5; SECOND=254016000000
def sh(*a): return subprocess.run(a,capture_output=True,text=True)
def cli(*a):
    r=sh(f'{W}/cli-base',*a)
    if r.returncode: sys.exit(r.stdout+r.stderr)
if p=='demo': cli('--demo','run','comp.open',json.dumps(dict(comp=comp)),'--save-as',A)
else: print(sh('python3',f'{D}/gen.py',f'{W}/cli-base',p).stdout,end='')
cli('--project',A,'run','comp.open',json.dumps(dict(comp=comp)),'layer.newText',json.dumps(dict(text='Revision',size=90,fill='#ff8800')),'--save-as',B)
j=json.load(open(B)); items=j['items']; n=0
for i in (items.values() if isinstance(items,dict) else items):
    for l in i['kind'].get('layers',[]):
        if l['name']=='Revision': l['in_point'],l['out_point']=int(FROM*SECOND),int((FROM+1)*SECOND); n+=1
assert n==1; json.dump(j,open(B,'w'))
EXT=dict(h264='mp4',hevc='mp4',av1='mp4',webm='webm',prores='mov',png='png')
def export(label,bin_,proj,fmt,*extra):
    d=f'{W}/out/{label}'; shutil.rmtree(d,ignore_errors=True); os.makedirs(d); e=EXT[fmt]
    o=f'{d}/f_[#####].png' if fmt=='png' else f'{d}/f.{e}'
    c=['/usr/bin/time','-f','@%e %U %S %M',f'{W}/{bin_}','render','--project',proj,'--comp',comp,'--out',o,'--format',fmt,*extra]
    r=subprocess.run(c,capture_output=True,text=True); m=re.search(r'@([\d.]+) ([\d.]+) ([\d.]+) (\d+)',r.stderr)
    fs=sorted(glob.glob(d+'/*')); h=hashlib.sha256()
    for f in fs: h.update(open(f,'rb').read())
    kept=re.search(r'earlier export: (\d+)',r.stderr); w,u,s,k=m.groups()
    print(f"{label:9} {p:7} {fmt:6} wall {w:>6} user {u:>7} sys {s:>5} rss {int(k)//1024:5}MB {sum(map(os.path.getsize,fs))/1e6:8.3f}MB {h.hexdigest()[:10]} reused {kept.group(1) if kept else 0} exit {r.returncode} {r.stderr[-300:] if r.returncode else ''}",flush=True)
    return fs,h.hexdigest()
def packets(f): return [l.split(',')[-1].strip() for l in sh('ffmpeg','-v','error','-i',f,'-map','0:v','-c','copy','-f','framemd5','-').stdout.splitlines() if l[:1].isdigit()]
def times(f): return sh('ffprobe','-v','error','-show_entries','packet=stream_index,pts,dts,duration','-of','csv=p=0',f).stdout
for i in range(5): t=time.time(); sh(f'{W}/cli-repeat','--project',A,'info'); print(f'start-up {p} {time.time()-t:.3f}')
for fmt in ('h264','prores','hevc','png'):
    for rep in range(3):
        c=f'{W}/cache'; shutil.rmtree(c,ignore_errors=True); K=['--disk-cache',c]
        base=export('base','cli-base',A,fmt); plain=export('plain','cli-repeat',A,fmt); first=export('first','cli-repeat',A,fmt,*K)
        size=sum(os.path.getsize(f) for f in glob.glob(c+'/**',recursive=True) if os.path.isfile(f))
        again=export('again','cli-repeat',A,fmt,*K); edited=export('edited','cli-repeat',B,fmt,*K); full=export('full','cli-base',B,fmt); back=export('back','cli-repeat',A,fmt,*K)
        if rep: continue
        print(f'  same bytes: plain {plain[1]==base[1]} first {first[1]==base[1]} again {again[1]==base[1]} edited=full {edited[1]==full[1]} back {back[1]==base[1]}; cache after first {size/1e6:.1f}MB')
        if fmt=='png':
            r=lambda f: open(f,'rb').read()
            print(f"  frames {len(edited[0])}: as before the edit {sum(r(a)==r(b) for a,b in zip(edited[0],base[0]))}, as a full export {sum(r(a)==r(b) for a,b in zip(edited[0],full[0]))}")
            continue
        e,f,o=edited[0][0],full[0][0],base[0][0]; pe,pf,po=packets(e),packets(f),packets(o)
        print(f'  packets {len(pe)}/{len(pf)}: as before the edit {sum(a==b for a,b in zip(pe,po))}, as a full export {sum(a==b for a,b in zip(pe,pf))}; times as a full export {times(e)==times(f)}')
        print('  decode errors:',repr(sh('ffmpeg','-v','error','-i',e,'-f','null','-').stderr[-300:]))
        src=sh('ffmpeg','-v','info','-i',e,'-i',f,'-lavfi','[0:v][1:v]psnr','-an','-f','null','-').stderr
        print('  against the full export:',(re.findall(r'PSNR.*',src) or [src[-300:]])[-1])
