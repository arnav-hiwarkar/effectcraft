# Summary of the encoder's own lines (LABP, LABQ, LABV) on stdin: totals in seconds, histogram of quantisers
import sys, re, collections
sums, q, n = collections.defaultdict(lambda: collections.Counter()), collections.Counter(), collections.Counter()
over = []
for l in sys.stdin:
    w = l.split()
    if l.startswith('LABQ'):
        q[int(w[1])] += 1; over.append(int(w[3]) / max(1, int(w[5])))
    elif l.startswith('LAB'):
        n[w[0]] += 1
        for k, v in zip(w[1::2], w[2::2]): sums[w[0]][k] += int(v)
for t, c in sums.items():
    print('  ', t, f'{n[t]} frames;', ', '.join(f'{k} {v / 1e6:.2f} s' if k != 'bytes' else f'bytes {v}' for k, v in c.items()))
if q:
    print('   quantiser histogram', dict(sorted(q.items())), 'probes', sum(k * v for k, v in q.items()), f'last probe / budget {sum(over) / len(over):.2f}')
