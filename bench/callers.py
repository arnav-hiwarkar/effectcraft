# perf script on stdin: own time by leaf function with the named code that called it, and time by nearest named function
import sys,re,collections
own=collections.Counter(); by=collections.Counter(); incl=collections.Counter(); part=collections.Counter(); total=0
N=re.compile(r'(?:effectcraft_|craft_|filmcraft_)\w+(?:::[A-Za-z_]\w*)+|<[^<>]*(?:effectcraft|craft_)[^<>]*>::\w+')
def name(s):
    s=re.sub(r'\+0x[0-9a-f]+.*','',s); m=N.findall(s)
    return m[-1].replace('effectcraft_','') if m else None
def flush(st):
    global total
    if not st: return
    total+=1; us=[]
    for s in st:
        n=name(s)
        if n and n not in us: us.append(n)
    leaf=re.sub(r'^[0-9a-f]+ ','',st[0]); leaf=name(leaf) or re.sub(r'<.*','',leaf)[:50]
    if any('page_fault' in s for s in st): leaf='PAGE FAULT'
    own[leaf+'  <=  '+' < '.join(u for u in us[:4] if u!=leaf)]+=1
    by[us[0] if us else leaf]+=1
    for u in us: incl[u]+=1
    j=' '.join(st)
    part['per-pixel effects (own part)']+=bool(re.search(r'effects::(color_fx|color2)::',j)); part['layer rounding (own part)']+=bool(re.search(r'color::quantize_rect|quantize_row',j)) and 'adjust_band' not in j
    part['encoder' if 'h264::' in j else 'find_damage' if 'find_damage' in j else 'layer pictures' if 'styled' in j else 'compositing' if 'draw_comp' in j or 'Canvas' in j else 'export' if 'effectcraft_export' in j else 'other']+=1
st=[]
for l in sys.stdin:
    if not l.strip(): flush(st); st=[]
    elif l[0] in ' \t': st.append(l.strip())
flush(st)
print('samples',total); print(', '.join(f'{k} {100*v/total:.1f}%' for k,v in part.most_common()))
for t,c,n in (('nearest named function',by,34),('own time and callers',own,25),('with callees',incl,45)):
    print('##',t)
    for k,v in c.most_common(n): print(f'{100*v/total:5.1f}%  {k[:300]}')
