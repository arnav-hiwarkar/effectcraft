# perf script on stdin: which code causes page faults, and how many are second faults (read, then written)
import sys,re,collections
kinds=collections.Counter(); who={'wp':collections.Counter(),'new':collections.Counter()}; total=0
def flush(st):
    global total
    if not st: return
    total+=1
    if not any('page_fault' in s or 'user_addr_fault' in s for s in st): return
    k='wp' if any('do_wp_page' in s for s in st) else 'new'; kinds[k]+=1
    us=[]
    for s in st:
        if re.search(r'effectcraft|craft_|filmcraft',s):
            s=re.sub(r'\+0x[0-9a-f]+.*','',s); m=re.findall(r'(?:effectcraft_|craft_|filmcraft_)\w+(?:::[\w#{}<>]+)+|<[^<>]*(?:effectcraft|craft_)[^<>]*>::\w+',s)
            n=m[-1] if m else s[:80]
            if n not in us: us.append(n)
    who[k][' < '.join(us[:4])]+=1
st=[]
for l in sys.stdin:
    if not l.strip(): flush(st); st=[]
    elif l[0] in ' \t': st.append(l.strip())
flush(st)
print('samples',total,{k:f'{100*v/total:.1f}%' for k,v in kinds.items()})
for k in who:
    print('##',{'wp':'read first, then written','new':'first touch'}[k])
    for n,c in who[k].most_common(16): print(f'{100*c/total:5.1f}%  {n[:330]}')
