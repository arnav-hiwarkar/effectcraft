# Own time by source function and line, seen through inlining. stdin: `perf script -F ip` (first ip of each sample)
import collections, re, subprocess, sys
exe, base = sys.argv[1], int(sys.argv[2], 16)
ips = collections.Counter()
for block in sys.stdin.read().split('\n\n'):
    l = block.split()
    if l:
        ips[int(l[0], 16)] += 1
total = sum(ips.values())
own = {ip: n for ip, n in ips.items() if ip - base >= 0 and ip - base < 1 << 32}
addrs = list(own)
out = subprocess.run(['llvm-symbolizer', '--obj=' + exe, '--demangle', '--inlines', '--functions=linkage'],
                     input='\n'.join(hex(a - base) for a in addrs) + '\n', capture_output=True, text=True).stdout
fn, line, chain, outer = (collections.Counter() for _ in range(4))
ours = re.compile(r'(crates/(?:video|raster|render|export|effects|path)/src/[^:]+):(\d+)')
for ip, block in zip(addrs, out.strip().split('\n\n')):
    rows = block.split('\n')
    pairs = [(re.sub(r'::h[0-9a-f]{16}$|<[^<>]*>', '', rows[i]), rows[i + 1]) for i in range(0, len(rows) - 1, 2)]
    mine = [(f, m.group(1).split('crates/')[-1], m.group(2)) for f, p in pairs if (m := ours.search(p))]
    n = own[ip]
    if not mine:
        fn['(library) ' + pairs[0][0][-70:]] += n
        continue
    f, path, at = mine[0]
    fn[f'{path} {f.split("::")[-1]}'] += n
    line[f'{path}:{at}'] += n
    outer[mine[-1][1] + ' ' + mine[-1][0][-60:]] += n
    chain[' < '.join(f'{x.split("::")[-1]}:{l}' for x, _, l in mine[:4])] += n
print(f'samples {total}, in the program {sum(own.values())}')
for name, c, k in (('functions', fn, 28), ('outermost', outer, 24), ('lines', line, 24)):
    print('##', name)
    for x, n in c.most_common(k):
        print(f'{100 * n / total:5.1f}%  {x}')
