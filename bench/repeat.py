"""Paired first, repeat and revision exports. Run one corpus shard in fork CI."""
import hashlib
import json
import math
import os
import statistics
import subprocess
import sys
import tempfile
import time
import traceback
from fractions import Fraction
from pathlib import Path

from gen import CORPUS
from movie_gate import framehash, probe, require, video_hashes

ROOT = Path(os.environ['BENCH']).resolve()
PROJ = ROOT / 'proj'
REPS = 5
SECOND = 254016000000
BASE = ROOT / 'cli-base'
HEAD = ROOT / 'cli-repeat'
SHARDS = {
    'simple': ['title', 'cards', 'moving', 'grid'],
    'demo': ['demo', 'footage'],
    'heavy': ['three', 'fractal', 'mattes', 'mblur'],
    'large': ['moving4k', 'cards4k', 'odd'],
    'formats': ['alpha', 'deep'],
}


def invoke(*cmd):
    p = subprocess.run(cmd, text=True, capture_output=True, timeout=900)
    require(p.returncode == 0, f'{cmd[0]} exited {p.returncode}: {p.stderr[-1000:]}')
    return p.stdout


def sha(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def prepare(scene):
    invoke(sys.executable, Path(__file__).with_name('gen.py'), BASE, scene)
    name = 'EffectCraft Intro' if scene == 'demo' else 'Main'
    seed = PROJ / f'{scene}.ecproj'
    edit = PROJ / f'{scene}-edit.ecproj'
    op = ['run', 'comp.open', json.dumps(dict(comp=name))]
    invoke(BASE, '--project', seed, *op, 'layer.newText',
           json.dumps(dict(name='Revision', text='Revision', size=104, fill='#ff8800')),
           '--save-as', edit)
    project = json.loads(edit.read_text())
    comp, = [i['kind'] for i in project['items'].values() if i['name'] == name]
    rate = comp['frame_rate']
    fps = Fraction(rate['num'], rate['den'])
    n = math.ceil(comp['duration'] * fps / SECOND)
    # A short, visible insertion straddling one boundary. The project can have
    # a fractional rate, so map the half-open frame interval to exact ticks.
    interval = min(30, n // 3)
    start, end = interval - 2, interval + min(12, n // 6)
    layer, = [x for x in comp['layers'] if x['name'] == 'Revision']
    layer['in_point'] = int(start * SECOND / fps)
    layer['out_point'] = int(end * SECOND / fps)
    edit.write_text(json.dumps(project))
    audio = scene == 'footage'
    if audio:
        quieter = PROJ / 'quieter.ecproj'
        invoke(BASE, '--project', seed, *op, 'prop.set',
               json.dumps(dict(layer='scene.mp4', path='audio/levels', value=[-6, -6])),
               '--save-as', quieter)
    fmt = {'deep': 'hevc', 'alpha': 'png'}.get(scene, 'h264')
    opts = ['--audio', 'on' if audio else 'off', '--keyint', str(interval)]
    if fmt == 'hevc':
        opts += ['--profile', 'main10', '--rate-control', 'quality', '--video-quality', '70']
    if fmt == 'png':
        opts = ['--channels', 'rgba']
    w, h = comp['width'], comp['height']
    return dict(scene=scene, comp=name, frames=n, fps=str(fps), fmt=fmt, opts=opts,
                width=w if fmt == 'png' else w & ~1, height=h if fmt == 'png' else h & ~1,
                requested=[w, h], edit=[start, end], audio=audio, seed=sha(seed), revision=sha(edit))


def export(plan, root, label):
    scene = plan['scene']
    name = {'full': scene+'-edit', 'edit': scene+'-edit', 'quiet': 'quieter',
            'audio': 'quieter'}.get(label, scene)
    binary = BASE if label in ('base', 'full', 'quiet') else HEAD
    cache = root / 'cache'
    use = ['--disk-cache', cache] if label in ('cold', 'again', 'edit', 'audio') else []
    output = root / label
    output.mkdir()
    png = plan['fmt'] == 'png'
    path = output / ('f_[#####].png' if png else 'movie.mp4')
    metrics = root / (label + '.rss')
    start = time.monotonic_ns()
    result = invoke('/usr/bin/time', '-f', '%M', '-o', metrics, binary, 'render', '--json',
                    '--project', PROJ / (name+'.ecproj'), '--comp', plan['comp'],
                    '--format', plan['fmt'], '--out', path, *plan['opts'], *use)
    elapsed = time.monotonic_ns() - start
    timing = json.loads(result)['rendered'][0]['timing']
    require(timing['frames'] == plan['frames'], f'{label}: frame count {timing["frames"]}')
    files = sorted(output.iterdir())
    require(len(files) == (plan['frames'] if png else 1), 'missing output')
    require(all(f.stat().st_size > 0 for f in files), 'empty output')
    if png:
        require([f.name for f in files] == [f'f_{i:05}.png' for i in range(plan['frames'])], 'PNG numbering')
    digest = hashlib.sha256(''.join(map(sha, files)).encode()).hexdigest()
    return dict(ns=elapsed, kib=int(metrics.read_text()), timing=timing,
                bytes=sum(f.stat().st_size for f in files), digest=digest,
                cache=sum(f.stat().st_size for f in cache.rglob('*') if f.is_file()))


def decode(plan, path):
    n = plan['frames']
    if plan['fmt'] == 'png':
        files = sorted(path.glob('*.png'))
        for file in files:
            with file.open('rb') as f:
                header = f.read(26)
            require(header[:8] == b'\x89PNG\r\n\x1a\n' and header[24:] == b'\x08\x06'
                    and int.from_bytes(header[16:20],'big') == plan['width']
                    and int.from_bytes(header[20:24],'big') == plan['height'], 'invalid RGBA output')
        # The pattern belongs to the private output directory, never a user path.
        data = invoke('ffmpeg', '-v', 'error', '-xerror', '-nostdin', '-pattern_type', 'glob',
                      '-i', path / '*.png', '-pix_fmt', '+rgba', '-c:v', 'rawvideo',
                      '-threads:v', '1', '-f', 'framehash', '-hash', 'sha256', '-')
        frames = [l.split(',')[-1].strip() for l in data.splitlines() if not l.startswith('#')]
        require(len(frames) == n and all(len(bytes.fromhex(x)) == 32 for x in frames), 'bad PNG decode')
        return frames, None
    movie = path / 'movie.mp4'
    streams = probe(movie, '-show_streams')['streams']
    video, = [s for s in streams if s['codec_type'] == 'video']
    fps = Fraction(plan['fps'])
    tb = Fraction(video['time_base'])
    pix = 'yuv420p10le' if plan['fmt'] == 'hevc' else 'yuv420p'
    expected = dict(width=plan['width'], height=plan['height'], pix_fmt=pix,
                    color_primaries='bt709', color_transfer='bt709', color_space='bt709',
                    color_range='tv', codec_name=plan['fmt'])
    for field, value in expected.items():
        require(video.get(field) == value, f"{field}: {video.get(field)} != {value}")
    require(Fraction(video['avg_frame_rate']) == fps and video['duration_ts'] * tb == n / fps,
            'video duration or fps')
    packets = probe(movie, '-select_streams', 'v:0', '-show_packets',
                    '-show_entries', 'packet=pts,dts,duration,flags')['packets']
    require(len(packets) == n and sorted(p['pts'] * tb * fps for p in packets) == list(range(n)),
            'video packet count or PTS')
    require(all(p['duration'] * tb * fps == 1 for p in packets)
            and all(a['dts'] < b['dts'] for a, b in zip(packets, packets[1:])), 'DTS or duration')
    decoded = probe(movie, '-select_streams', 'v:0', '-show_frames',
                    '-show_entries', 'frame=pts,key_frame')['frames']
    require([f['pts'] * fps * tb for f in decoded] == list(range(n)), 'decoded timeline')
    linear = video_hashes(movie, pix)
    require(len(linear) == n, 'independent decode lost frames')
    keys = [i for i, f in enumerate(decoded) if i and f['key_frame']]
    require(keys and decoded[0]['key_frame'], 'missing sync frame')
    k = min(keys, key=lambda i: abs(2*i-n))
    seek = f'{math.ceil(k * 1000000 / fps) / 1000000:.6f}'
    got = probe(movie, '-select_streams', 'v:0', '-show_packets', '-read_intervals',
                seek+'%+#1', '-show_entries', 'packet=pts,flags')['packets']
    require(len(got) == 1 and 'K' in got[0]['flags'] and got[0]['pts'] == decoded[k]['pts'],
            'seek did not land on requested sync frame')
    require(video_hashes(movie, pix, seek) == linear[k:], 'random access mismatch')
    require(len(streams) == 1 + int(plan['audio']), 'audio track count')
    pcm = None
    if plan['audio']:
        audio, = [s for s in streams if s['codec_type'] == 'audio']
        require(audio['codec_name'] == 'aac' and audio['channels'] == 2
                and int(audio['sample_rate']) == 48000 and audio['start_pts'] == 0
                and audio['duration_ts'] * Fraction(audio['time_base']) == n / fps, 'audio description')
        frames = probe(movie, '-select_streams', 'a:0', '-show_frames',
                       '-show_entries', 'frame=pts,nb_samples')['frames']
        position = 0
        for frame in frames:
            require(frame['pts'] * Fraction(audio['time_base']) == Fraction(position, 48000)
                    and frame['nb_samples'] > 0, 'AAC discontinuity')
            position += frame['nb_samples']
        pcm = framehash(movie, '0:a:0', '-c:a', 'pcm_f64le')
        samples = sum(size for size, _ in pcm) // 16
        require(samples == position and 0 <= samples - 48000 * n / fps < 1024, 'AAC decode length outside padding')
    return linear, pcm


def trial(plan, rep, known):
    order = ['base', 'full', 'plain']
    cached = ['cold', 'again', 'edit']
    if plan['audio']:
        order += ['quiet']
        cached += ['audio']
    with tempfile.TemporaryDirectory(dir=ROOT) as root:
        root = Path(root)
        rows = {}
        for label in (order + cached if rep % 2 else cached + order[::-1]):
            rows[label] = export(plan, root, label)
        result = dict(scene=plan['scene'], rep=rep, rows=rows, errors=[])
        if any(row['timing'].get('reused_frames', 0) for name, row in rows.items()
               if name not in ('again','edit','audio')):
            result['errors'].append('unexpected warm cache')
        if rows['again']['timing'].get('reused_frames', 0) != plan['frames']:
            result['errors'].append('incomplete repeat reuse')
        if rows['edit']['timing'].get('reused_frames', 0) >= plan['frames']:
            result['errors'].append('all frames reused despite edit')
        print('PAIR', json.dumps(result), flush=True)
        seen = {}
        for name, row in rows.items():
            key = row['digest']
            if key not in known:
                try:
                    known[key] = decode(plan, root / name)
                except Exception as e:
                    known[key] = str(e)
            if isinstance(known[key], str):
                result['errors'].append(f"{name}: {known[key]}")
            else:
                seen[name] = known[key]
        for name in ('plain', 'cold', 'again'):
            if rows[name]['digest'] != rows['base']['digest']:
                result['errors'].append(name + ' differs from base')
        if len(seen) == len(rows):
            start, end = plan['edit']
            old, new, fresh = (seen[k][0] for k in ('base', 'edit', 'full'))
            if not all(old[i] != new[i] and old[i] != fresh[i] for i in range(start, end)):
                result['errors'].append('revision lost a changed frame')
            result['different_frames'] = sum(x != y for x, y in zip(new, fresh))
            if result['different_frames']:
                result['errors'].append('changed reconstruction requires quality review')
                if plan['fmt'] != 'png':
                    path = root / 'psnr.txt'
                    invoke('ffmpeg', '-v', 'error', '-xerror', '-i', root/'edit/movie.mp4',
                           '-i', root/'full/movie.mp4', '-lavfi', f'psnr=stats_file={path}',
                           '-an', '-f', 'null', '-')
                    result['psnr_vs_fresh'] = path.read_text().splitlines()
                    require(len(result['psnr_vs_fresh']) == plan['frames'], 'PSNR count')
            if plan['audio']:
                if seen['audio'] != seen['quiet'] or seen['audio'][1] == seen['base'][1]:
                    result['errors'].append('audio level change lost or unlike fresh')
                if seen['edit'][1] != seen['base'][1]:
                    result['errors'].append('picture edit changed audio')
        return result


def measure(scene):
    plan = prepare(scene)
    plan['binary'] = [sha(BASE),sha(HEAD)]
    plan['run'] = [os.environ['GITHUB_RUN_ID'],os.environ['GITHUB_RUN_ATTEMPT'],os.environ['GITHUB_SHA']]
    print('PLAN', json.dumps(plan), flush=True)
    known = {}
    results = [trial(plan, rep, known) for rep in range(1, REPS + 1)]
    return dict(plan=plan, pairs=results)


def summarize():
    rows = {}
    failed = []
    binaries = None
    for scene in CORPUS:
        path = Path('results') / (scene + '.json')
        if not path.exists():
            failed.append(scene)
            continue
        data = json.loads(path.read_text())
        pairs = data['pairs']
        binaries = binaries or data['plan']['binary']
        require(binaries == data['plan']['binary'] and data['plan']['run'] ==
                [os.environ['GITHUB_RUN_ID'],os.environ['GITHUB_RUN_ATTEMPT'],os.environ['GITHUB_SHA']],
                'inconsistent build')
        require(all(p['scene'] == scene and all(r['ns'] > 0 and r['kib'] > 0
                    for r in p['rows'].values()) for p in pairs), 'invalid raw row')
        require(data['plan']['scene'] == scene and [p['rep'] for p in pairs] == list(range(1, REPS+1)),
                'incomplete pairs')
        if any(p['errors'] for p in pairs):
            print('HELD', scene, sorted(set(e for p in pairs for e in p['errors'])))
            failed.append(scene)
        def ratio(a, b, metric):
            return statistics.median(p['rows'][a][metric]/p['rows'][b][metric] for p in pairs)
        row = {}
        for name, base in [('plain', 'base'), ('cold', 'base'), ('again', 'base'), ('edit', 'full')]:
            row[name] = ratio(base, name, 'ns')
            row[name+'_rss'] = ratio(base, name, 'kib')
        for name in ('again', 'edit'):
            row[name+'_reuse'] = [p['rows'][name]['timing'].get('reused_frames',0) for p in pairs]
        if data['plan']['audio']:
            row['audio'] = ratio('quiet', 'audio', 'ns')
            row['audio_reuse'] = [p['rows']['audio']['timing'].get('reused_frames',0) for p in pairs]
        if min(row[k] for k in ('cold','again','edit')) < 1:
            failed.append(scene)
        print('SCENE', scene, data['plan']['fmt'], data['plan']['frames'], row)
        rows[scene] = row
    if len(rows) == len(CORPUS):
        for col in ('plain','cold','again','edit','plain_rss','cold_rss','again_rss','edit_rss'):
            worst = min(rows, key=lambda s: rows[s][col])
            gm = statistics.geometric_mean(r[col] for r in rows.values())
            print('ALL (includes held rows, diagnostic only)', col, 'geomean', gm, 'worst',
                  worst, rows[worst][col], 'regression %', 100 * (1 / rows[worst][col] - 1))
    require(not failed, f'missing or held: {sorted(set(failed))}')


if __name__ == '__main__':
    if sys.argv[1] == 'summary':
        summarize()
    else:
        require(sorted(sum(SHARDS.values(), [])) == sorted(CORPUS), 'incomplete scene manifest')
        Path('results').mkdir(exist_ok=True)
        failed = []
        for scene in SHARDS[sys.argv[1]]:
            try:
                data = measure(scene)
                (Path('results') / (scene + '.json')).write_text(json.dumps(data))
                if any(p['errors'] for p in data['pairs']):
                    failed.append(scene)
            except Exception:
                traceback.print_exc()
                failed.append(scene)
        require(not failed, f'missing or held: {sorted(set(failed))}')
