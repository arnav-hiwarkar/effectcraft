"""Fork-only path separation diagnostic. Both exports use the same unmodified CLI."""

import hashlib
import json
import os
import shutil
import statistics
import subprocess
import time
from fractions import Fraction
from pathlib import Path

CLI = Path('cli-main').resolve()
OUT = Path('evidence')
A, B = Path('early.mp4').resolve(), Path('later.mp4').resolve()
W, H = 1920, 1080
FRAME = W * H * 3 // 2
SECOND = 254016000000
FF = ['ffmpeg', '-nostdin', '-v', 'error', '-xerror']
START = time.monotonic()


def require(ok, why):
    if not ok:
        raise ValueError(why)


def save(name, data):
    (OUT / (name + '.json')).write_text(json.dumps(data, indent=2) + '\n')


def sha(file):
    with file.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def label(i):
    # Two independent banks, each with a visibility pilot and nine frame bits.
    banks = [0] * 20
    start = 0 if i < 180 else 10
    banks[start:start+10] = [1] + [(i >> bit) & 1 for bit in range(9)]
    return [0, 1] + banks  # Always-black and always-white calibration.


def generate():
    # Own synthetic fixture made on the runner. Moving fractal and grain follow
    # the fork's 91d707d59 clips.sh recipe. No external footage or saved assets.
    src = ('mandelbrot=size=1920x1080:rate=30:start_scale=2:end_scale=0.4:'
           'end_pts=300,format=yuv420p,noise=alls=5:allf=t')
    raw = ['-f', 'rawvideo', '-pix_fmt', 'yuv420p']
    with subprocess.Popen([*FF, '-f', 'lavfi', '-i', src, '-frames:v', '300',
                           *raw, '-'], stdout=subprocess.PIPE) as gen, \
         subprocess.Popen([*FF, *raw, '-s', '1920x1080', '-r', '30', '-i', '-',
                           '-c:v', 'libx264', '-crf', '20', '-preset', 'medium',
                           '-g', '300', '-bf', '2', '-x264-params',
                           'scenecut=0:open-gop=0:b-adapt=0', '-color_range', 'tv',
                           '-color_primaries', 'bt709', '-color_trc', 'bt709',
                           '-colorspace', 'bt709', A], stdin=subprocess.PIPE) as enc:
        for i in range(300):
            frame = bytearray(gen.stdout.read(FRAME))
            require(len(frame) == FRAME, 'short generated frame')
            stripe = b''.join(bytes([235 if b else 16]) * 40 for b in label(i))
            for y in range(64, 104):
                off = y * W + 64
                frame[off:off+len(stripe)] = stripe
            for plane in (W * H, W * H * 5 // 4):
                for y in range(32, 52):
                    off = plane + y * W // 2 + 32
                    frame[off:off+440] = bytes([128]) * 440
            enc.stdin.write(frame)
        enc.stdin.close()
        require(gen.wait() == 0 and enc.wait() == 0, 'source pipeline failed')
    shutil.copyfile(A, B)
    require(sha(A) == sha(B) and not A.samefile(B), 'independent copy')
    print('input sha256', sha(A))


def project(arm):
    upper = A if arm == 'shared' else B
    # Same grade and lower-third animation as 91d707d59 bench/gen.py edit.
    def position(t, x):
        return 'prop.addKey', dict(path='transform/position', time=t, value=[x, 900, 0])

    ops = [
        ('file.import', dict(paths=[str(A), str(B)])),
        ('comp.new', dict(name='Main', width=W, height=H, frameRate=30, duration=4)),
        ('layer.addItem', dict(item=A.name, out=4)),
        ('layer.addItem', dict(item=upper.name)),
        ('layer.timing', {'start': -6, 'in': 0, 'out': 4}),
        ('prop.set', dict(path='transform/opacity', value=50)),
        ('layer.newAdjustment', dict(name='Grade')),
        ('effect.apply', dict(effect='ec.color.curves')),
        ('prop.set', dict(path='effects/#1/rgb', value='0,0.03 0.5,0.55 1,0.97')),
        ('layer.newShape', dict(kind='rect', size=[760, 150], fill='#101820')),
        ('prop.set', dict(path='transform/opacity', value=80)),
        position(0.2, -400), position(0.9, 480),
        ('layer.newText', dict(text='Delayed exposure', size=60, fill='#f4f0e8')),
        position(0.3, -400), position(1.0, 480),
    ]
    path = Path(arm + '.ecproj').resolve()
    args = [arg for op, p in ops for arg in (op, json.dumps(p))]
    subprocess.run([CLI, '--empty', 'run', *args, '--save-as', path], check=True,
                   stdout=subprocess.DEVNULL)
    items = json.loads(path.read_text())['items']
    comp, = [i['kind'] for i in items.values() if i['name'] == 'Main']
    require(comp['duration'] == 4 * SECOND and len(comp['layers']) == 5, 'composition')
    layers = [l for l in comp['layers'] if l['source']['type'] == 'Footage']
    require(len(layers) == 2, 'layer count')
    for layer, source, offset in zip(layers, (upper, A), (-6, 0)):
        require(items[str(layer['source']['item'])]['name'] == source.name, 'path selection')
        require(layer['start_time'] == offset * SECOND and layer['stretch'] == 100
                and layer['in_point'] == 0 and layer['out_point'] == 4 * SECOND, 'layer span')
    save(arm + '-inputs', {'sha256': sha(path), 'commands': ops,
                           'sources': [l['source'] for l in layers]})
    return path


def probe(path, tag, n):
    fields = ('stream=codec_name,pix_fmt,width,height,avg_frame_rate,time_base,duration_ts,'
              'color_range,color_space,color_transfer,color_primaries:frame=pts,key_frame,pict_type')
    doc = json.loads(subprocess.check_output(
        ['ffprobe', '-v', 'error', '-of', 'json', '-show_streams', '-show_frames',
         '-show_entries', fields, path]))
    save(tag + '-probe', doc)
    s, = doc['streams']
    frames = doc['frames']
    require(s['codec_name'] == 'h264' and s['pix_fmt'] == 'yuv420p'
            and (s['width'], s['height']) == (W, H), tag + ' video format')
    tb = Fraction(s['time_base'])
    require(len(frames) == n and Fraction(s['avg_frame_rate']) == 30
            and s['duration_ts'] * tb == Fraction(n, 30), tag + ' video duration')
    require(all(f['pts'] * tb == Fraction(i, 30) for i, f in enumerate(frames)),
            tag + ' presentation sequence')
    keys = [i for i, f in enumerate(frames) if f['key_frame']]
    require(keys and keys[0] == 0, tag + ' missing starting sync')
    if path == A:
        packets = json.loads(subprocess.check_output(
            ['ffprobe', '-v', 'error', '-of', 'json', '-show_packets',
             '-show_entries', 'packet=pts,dts,flags', path]))['packets']
        save('source-packets', packets)
        require(len(packets) == n and keys == [0] and packets[0]['pts'] == 0
                and [i for i, p in enumerate(packets) if 'K' in p['flags']] == [0]
                and any(f['pict_type'] == 'B' for f in frames), 'single GOP with B pictures')
    return s, keys


def inspect(path, tag, n):
    stream, keys = probe(path, tag, n)
    hashes, pilots = [], []
    args = [*FF, '-err_detect', 'explode', '-i', path, '-map', '0:v:0',
            '-fps_mode', 'passthrough', '-pix_fmt', '+yuv420p', '-threads:v', '1',
            '-c:v', 'rawvideo', '-f', 'rawvideo', '-']
    with subprocess.Popen(args, stdout=subprocess.PIPE) as decoder:
        for i in range(n):
            frame = decoder.stdout.read(FRAME)
            require(len(frame) == FRAME, f'{tag} short frame {i}')
            hashes.append(hashlib.sha256(frame).hexdigest())
            # Average the interior of each 40x40 cell in the native Y plane.
            luminance = []
            for j in range(22):
                start = 76 + 40 * j
                luminance.append(sum(sum(frame[y*W+start:y*W+start+16])
                                     for y in range(76, 92)) / 256)
            black, white = luminance[:2]
            require(white - black > 120, f'{tag} missing calibration {i}')
            norm = [(x - black) / (white - black) for x in luminance]
            if path == A:
                expected = label(i)
            else:
                expected = [(x + y) / 2 for x, y in zip(label(i), label(i+180))]
                pilots.append([norm[2], norm[12]])
            require(all(abs(x - y) < 0.20 for x, y in zip(norm, expected)),
                    f'{tag} wrong exposure or time at {i} measured={norm} expected={expected}')
        require(not decoder.stdout.read(1) and decoder.wait() == 0, tag + ' trailing data or decode failure')
    save(tag + '-decoded', {'native_sha256': hashes, 'visibility': pilots})
    return stream, keys, hashes


def export(arm, path, pair):
    tag = f'{pair}-{arm}'
    output = Path(tag + '.mp4')
    stats = OUT / (tag + '.time')
    cmd = ['/usr/bin/time', '-o', stats, '-f', '%U %S %M', CLI, 'render', '--json',
           '--project', path, '--comp', 'Main', '--format', 'h264', '--bitrate', '20000',
           '--keyint', '30', '--audio', 'off', '--out', output]
    # Fresh process, default scheduling, no project caches carried between trials.
    env = dict(os.environ, EFFECTCRAFT_CONFIG_DIR=str(Path('config-' + tag).resolve()))
    print('starting', tag)
    require(sha(A) == sha(B), 'mismatched inputs')
    start = time.monotonic_ns()
    response = subprocess.run(cmd, stdout=subprocess.PIPE, env=env, check=True)
    elapsed = (time.monotonic_ns() - start) / 1e9
    user, system, rss = stats.read_text().split()
    rendered, = json.loads(response.stdout)['rendered']
    timing = rendered['timing']
    row = dict(arm=arm, pair=pair, wall_s=elapsed, user_s=float(user), system_s=float(system),
               rss_kib=int(rss), timing=timing, size=output.stat().st_size, sha256=sha(output))
    print('measured, awaiting checks', json.dumps(row))
    save(tag + '-raw', row)
    require(row['size'] > 0 and row['rss_kib'] > 0 and timing['frames'] == 120
            and timing.get('gpu_fallback_frames', 0) == 0, tag + ' incomplete')
    stream, keys, hashes = inspect(output, tag, 120)
    return row, (stream, keys, hashes, timing['renderer'], timing['encoder'])


def main():
    generate()
    original = sha(A)
    inspect(A, 'source', 300)
    paths = {arm: project(arm) for arm in ('shared', 'separate')}
    reference = None
    rows = []
    for pair in range(1, 5):
        order = ['separate', 'shared'] if pair % 2 else ['shared', 'separate']
        by_arm = {}
        for arm in order:
            row, signature = export(arm, paths[arm], pair)
            if reference is None:
                reference = signature
            require(reference == signature, 'decoded video, timing, keyframes or settings changed')
            by_arm[arm] = row
        require(sha(A) == original == sha(B), 'source changed')
        a, b = by_arm['shared'], by_arm['separate']
        rows.append(dict(order=order, arms=by_arm, wall_ratio=a['wall_s']/b['wall_s'],
                         rss_ratio=a['rss_kib']/b['rss_kib']))
        print('validated pair', pair, rows[-1]['wall_ratio'], rows[-1]['rss_ratio'])
        save('pairs', rows)
        if rows[0]['wall_ratio'] < 5:
            break
        if time.monotonic() - START + 1.25 * (a['wall_s'] + b['wall_s']) + 60 > 87 * 60:
            break

    summary = {'pairs': len(rows), 'scope': 'Shared path divided by separate paths. One topology only.'}
    for key in ('wall_ratio', 'rss_ratio'):
        values = [row[key] for row in rows]
        summary[key] = dict(median=statistics.median(values), worst=min(values),
                            geomean=statistics.geometric_mean(values))
    summary['repeatable_10x_diagnostic'] = len(rows) >= 3 and summary['wall_ratio']['worst'] >= 10
    save('summary', summary)
    print(json.dumps(summary))


if __name__ == '__main__':
    main()
