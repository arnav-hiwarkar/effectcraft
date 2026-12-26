# tails_run.py SCENE: whole exports of each format by cli-all and cli-tails in turn, lines as med.py reads them
import glob, hashlib, json, os, resource, shutil, subprocess, sys, time
W, p = os.environ['BENCH'], sys.argv[1]
demo = p == 'demo'; comp = 'EffectCraft Intro' if demo else 'Main'
src = ['--demo'] if demo else ['--project', f'{W}/proj/{p}.ecproj']
jobs = {f: (f, []) for f in ('png', 'jpeg', 'tiff', 'tga')}
jobs |= {'png-alpha': ('png', ['--channels', 'alpha']), 'png-premul': ('png', None), 'tiff-premul': ('tiff', None)}
jobs |= {f'prores-{q}': ('prores', ['--prores', q]) for q in ('proxy', 'lt', 'standard', 'hq')}
jobs['prores-4444'] = ('prores', ['--prores', '4444', '--channels', 'rgba'])
for f in ('png', 'tiff'):
    q = {'comp': comp, 'output': f'{W}/out/x_[#####].{f}', 'format': f, 'channels': 'rgba'}
    r = subprocess.run([f'{W}/cli-all', 'run', *src, 'renderQueue.add', json.dumps(q), 'renderQueue.setOutputModule', json.dumps({'alphaMode': 'premultiplied'}), '--save-as', f'{W}/{f}.ecproj'], capture_output=True, text=True)
    print('queue', f, r.returncode, (r.stdout + r.stderr)[-300:].replace('\n', ' '))
for rep in range(3):
    for name, (f, args) in jobs.items():
        for b in ('all', 'tails') if rep % 2 == 0 else ('tails', 'all'):
            shutil.rmtree(f'{W}/out', ignore_errors=True); os.makedirs(f'{W}/out')
            o = f'{W}/out/x.mov' if f == 'prores' else f'{W}/out/x_[#####].{f}'
            cmd = [*src, '--comp', comp, '--out', o, '--format', f, *args] if args is not None else ['--project', f'{W}/{f}.ecproj', '--queue']
            pid0 = time.time(); q = subprocess.Popen([f'{W}/cli-{b}', 'render', *cmd], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
            err = q.stderr.read()[-200:]; _, st, u = os.wait4(q.pid, 0); wall = time.time() - pid0
            h, size, fs = hashlib.sha256(), 0, sorted(glob.glob(f'{W}/out/*'))
            for x in fs:
                d = open(x, 'rb').read(); h.update(d); size += len(d)
            print(f'{b:6} {p:7} {name:16} wall {wall:7.2f} user {u.ru_utime + u.ru_stime:7.2f} rss {u.ru_maxrss // 1024:6}MB n{len(fs)} {size / 1e6:.2f}MB {h.hexdigest()[:10]} | {"" if st == 0 else err}', flush=True)
