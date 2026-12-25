# run.py label proj fmt [ENV=V ...] [--args ...] : one export; wall/user/sys/rss/faults + output hash
import sys,os,time,resource,subprocess,hashlib,glob,json,re,shutil
W=os.environ['BENCH']
lab,bin_,proj,fmt=sys.argv[1:5]; env=dict(os.environ); extra=[]
for a in sys.argv[5:]:
    if '=' in a and not a.startswith('--') and a.split('=')[0].isupper() or a.startswith('LD_'): k,v=a.split('=',1); env[k]=v
    else: extra.append(a)
ext={'h264':'mp4','hevc':'mp4','av1':'mp4','prores':'mov','png':'png','webm':'webm','uncompressed':'mov','exr':'exr'}[fmt]
d=f'{W}/out/{os.getpid()}'; os.makedirs(d); o=f'{d}/f_[#####].{ext}' if ext in('png','exr') else f'{d}/f.{ext}'
src=['--demo','--comp','EffectCraft Intro'] if proj=='demo' else ['--project',f'{W}/proj/{proj}.ecproj','--comp','Main']
t=time.time(); r=subprocess.run([f'{W}/{bin_}','render',*src,'--out',o,'--format',fmt,*extra],env=env,capture_output=True,text=True); wall=time.time()-t
u=resource.getrusage(resource.RUSAGE_CHILDREN)
h=hashlib.sha256(); fs=sorted(glob.glob(d+'/*.'+ext)); 
for f in fs: h.update(open(f,'rb').read())
q=''
if 'REF' in env and fs:
    x=subprocess.run(['ffmpeg','-hide_banner','-nostats','-i',fs[0],'-i',env['REF'],'-lavfi','[0:v][1:v]psnr','-an','-f','null','-'],capture_output=True,text=True).stderr
    m=re.search(r'PSNR.*',x); fr=re.findall(r'frame= *(\d+)',x)
    pk=subprocess.run(['ffprobe','-v','error','-select_streams','v','-show_entries','packet=size','-of','csv=p=0',fs[0]],capture_output=True,text=True).stdout.replace(',','').split()
    q=f" [{m.group(0) if m else x[-300:]} decoded {fr[-1:] } packets {len(pk)} video {sum(map(int,pk))/1e6:.3f}MB]"
sz=sum(os.path.getsize(f) for f in fs); shutil.rmtree(d)
tm=re.search(r'timing: (.*)',r.stderr); 
print(f"{lab:14} {proj:9} {fmt:6} wall {wall:7.2f} user {u.ru_utime:7.2f} sys {u.ru_stime:6.2f} rss {u.ru_maxrss/1024:6.0f}MB flt {u.ru_minflt/1e3:7.0f}k n{len(fs)} {sz/1e6:.2f}MB {h.hexdigest()[:10]}{q} | {tm.group(1)[:150] if tm else r.stderr[-300:]}",flush=True)
