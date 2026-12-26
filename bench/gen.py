import json,subprocess,sys,os
W=os.environ['BENCH']; BIN=sys.argv[1]
def build(name,c):
    a=f'{W}/proj/{name}.args'; open(a,'w').write(''.join(f'{i}\n{json.dumps(p)}\n' for i,p in c))
    r=subprocess.run([BIN,'--empty','run','--args-file',a,'--save-as',f'{W}/proj/{name}.ecproj'],capture_output=True,text=True)
    print(name,r.returncode,r.stderr[-400:])
    r.check_returncode()
def comp(n,w,h,d): return ('comp.new',dict(name=n,width=w,height=h,frameRate=30,duration=d))
def key(p,t,v): return ('prop.addKey',dict(path=p,time=t,value=v))
def st(p,v): return ('prop.set',dict(path=p,value=v))
def fx(e): return ('effect.apply',dict(effect=e))
def title(w,h,mb=False,d=6.0):
    s=w/1920; c=[comp('Main',w,h,d),('layer.newSolid',dict(name='BG',color='#182438'))]
    for i,(txt,y,sz) in enumerate([('EPISODE ONE',430,150),('The quick brown fox',600,80),('10.12.2026',720,50)]):
        c.append(('layer.newText',dict(text=txt,size=int(sz*s),fill='#f4f0e8')))
        a=0.1*i
        c+= [key('transform/position',a,[w*0.2,y*s,0]),key('transform/position',a+0.7,[w*0.5,y*s,0]),
             key('transform/position',d-0.7-a,[w*0.5,y*s,0]),key('transform/position',d-a-0.1,[w*0.85,y*s,0]),
             key('transform/opacity',a,0),key('transform/opacity',a+0.6,100)]
        c+= [fx('ec.perspective.dropshadow'),st('effects/#1/softness',20*s)]
        if i==0: c+=[fx('ec.stylize.glow'),st('effects/#2/radius',25*s)]
        if mb: c.append(('layer.setSwitch',dict(switch='motionBlur',value=True)))
    if mb: c.append(('comp.setSwitch',dict(switch='motionBlur',value=True)))
    return c
def moving(w,h,n=12,d=2.0):
    s=w/1920; c=[comp('Main',w,h,d),('layer.newSolid',dict(name='BG',color='#202838'))]
    for i in range(n):
        x=(i*397)%1920*s; y=(i*211)%1080*s
        if i%2: c.append(('layer.newText',dict(text=f'Layer {i}',size=int(90*s),fill='#ffcc55')))
        else: c.append(('layer.newShape',dict(kind=['rect','ellipse','star'][i%3],size=[260*s,260*s],fill='#55aaff')))
        c+=[key('transform/position',0,[x,y,0]),key('transform/position',d,[w-x,h-y,0]),key('transform/rotation',0,0),key('transform/rotation',d,120)]
        if i%3==0: c+=[fx('ec.blur.gaussian'),key('effects/#1/blurriness',0,2.0),key('effects/#1/blurriness',d,20*s)]
        if i%3==1: c+=[fx('ec.perspective.dropshadow'),st('effects/#1/softness',20*s)]
    c+=[('layer.newAdjustment',dict(name='Grade')),fx('ec.color.curves'),st('effects/#1/rgb','0,0.03 0.5,0.52 1,0.97')]
    return c
def cards(w,h,n=14,d=3.0):
    # A usual layout: a still background, panels, captions and shadows, with two moving layers on top.
    s=w/1920; c=[comp('Main',w,h,d),('layer.newSolid',dict(name='BG',color='#203048'))]
    for i in range(n):
        x=(200+(i%5)*380)*s; y=(180+(i//5)*340)*s
        c+=[('layer.newShape',dict(kind='rect',size=[330*s,280*s],fill='#f0ead8' if i%2 else '#c8d8e8')),st('transform/position',[x,y,0])]
        if i%2: c+=[fx('ec.perspective.dropshadow'),st('effects/#1/softness',24*s)]
        c+=[('layer.newText',dict(text=f'Caption {i}',size=int(48*s),fill='#202020')),st('transform/position',[x,y,0])]
    for i in range(2):
        c+=[('layer.newShape',dict(kind='star',size=[240*s,240*s],fill='#ff6644')),key('transform/position',0,[200*s,(300+400*i)*s,0]),key('transform/position',d,[1700*s,(300+400*i)*s,0]),key('transform/rotation',0,0),key('transform/rotation',d,180)]
    return c

# Reuse the fork's authored procedural benchmarks (10wh/bench-draw2 8553f068d).
# photo.png and every video here are generated in the temporary CI working directory.
def sw(n,v=True): return ('layer.setSwitch',dict(switch=n,value=v))
def ren(n): return ('layer.rename',dict(name=n))
def text(t,size,fill='#ffffff'): return ('layer.newText',dict(text=t,size=size,fill=fill))
def shape(k,w,h,fill): return ('layer.newShape',dict(kind=k,size=[w,h],fill=fill))
def photo():
    # A picture with soft areas and fine detail, written without other packages.
    import zlib,struct,math,random
    f=f'{W}/proj/photo.png'
    if os.path.exists(f): return f
    r=random.Random(5); w,h=2400,1350; b=bytearray()
    cx=[(r.random()*w,r.random()*h,r.uniform(80,400),[r.randrange(40,220) for _ in 'rgb']) for _ in range(9)]
    row=[]
    sx=[math.sin(x/97)*30+math.sin(x/11)*8 for x in range(w)]
    for y in range(h):
        b.append(0); k=math.cos(y/83)*30; g=90+80*y//h; n=r.randbytes(w)
        near=[(x0,rr*rr-(y-y0)**2,c) for x0,y0,rr,c in cx if abs(y-y0)<rr]
        line=[(int(g+sx[x]+k)+(n[x]&7),int(g*0.8+k)+(n[x]&7),int(150-g*0.4+sx[x])+(n[x]&7)) for x in range(w)]
        for x0,q,c in near:
            d=int(q**0.5)
            for x in range(max(0,int(x0)-d),min(w,int(x0)+d)):
                m=n[x]&15; line[x]=(c[0]+m,c[1]+m,c[2]+m)
        for p in line: b+=bytes([max(0,min(255,v)) for v in p])
    ch=lambda t,d: struct.pack('>I',len(d))+t+d+struct.pack('>I',zlib.crc32(t+d))
    open(f,'wb').write(b'\x89PNG\r\n\x1a\n'+ch(b'IHDR',struct.pack('>IIBBBBB',w,h,8,2,0,0,0))+ch(b'IDAT',zlib.compress(bytes(b),6))+ch(b'IEND',b''))
    return f
def kenburns(d,push=True):
    c=[('file.import',dict(paths=[photo()])),('layer.addItem',dict(item='photo.png'))]
    if push: c+=[key('transform/scale',0,[82,82,100]),key('transform/scale',d,[95,95,100])]
    return c
def mattes(d=1.0):
    # Pictures seen through moving letters and shapes.
    c=[comp('Main',1920,1080,d),('layer.newSolid',dict(name='BG',color='#101820'))]
    for i in range(6):
        y=100+i*170
        c+=[('layer.addItem',dict(item='photo.png')) if i else kenburns(d,False)[0]]+([('layer.addItem',dict(item='photo.png'))] if not i else [])
        c+=[ren(f'Fill {i}'),st('transform/scale',[60,60,100]),key('transform/position',0,[900,y,0]),key('transform/position',d,[1020,y,0])]
        c+=[text(f'MATTE NUMBER {i}',150),ren(f'Matte {i}'),key('transform/position',0,[700,y,0]),key('transform/position',d,[1200,y,0])]
        c+=[('layer.setTrackMatte',dict(layer=f'Fill {i}',matte=f'Matte {i}',kind='alpha' if i%2 else 'lumaInverted'))]
    return c
def mblur(d=1.0):
    return moving(1920,1080,12,d)[:-3]+[('layer.setSwitch',dict(layers=[f'#{i+1}' for i in range(12)],switch='motionBlur',value=True)),('comp.setSwitch',dict(switch='motionBlur',value=True))]
def three(d=1.0,light=True):
    # Cards standing in space, a camera going past them, a light with shadows.
    c=[comp('Main',1920,1080,d),('layer.newSolid',dict(name='Floor',color='#8090a0',width=4000,height=4000)),sw('threeD'),st('transform/position',[960,900,0]),st('transform/rotationX',90)]
    for i in range(12):
        c+=[shape('rounded' if 0 else 'rect',360,240,['#ff6644','#44aaff','#f0ead8'][i%3]) if i%3 else text(f'Card {i}',160,'#ffffff'),sw('threeD')]
        c+=[st('transform/position',[200+(i%4)*500,600-(i%2)*180,-600+(i//4)*600]),st('transform/rotationY',-20+i*4)]
        if light: c+=[('layer.castsShadows',dict(value=True))]
    if light: c+=[('layer.newLight',dict(kind='Spot',name='Key',castsShadows=True,intensity=110,coneAngle=100,shadowDiffusion=20,position=[600,-600,-1500],poi=[960,600,0])),('layer.newLight',dict(kind='Ambient',name='Fill',intensity=35))]
    return c+[('layer.newCamera',dict(name='Cam',type='twoNode',preset='35mm',poi=[960,560,0])),key('transform/position',0,[300,300,-2200]),key('transform/position',d,[1600,350,-1900])]
def smoke(d=1.0):
    # Moving noise behind, letters and a picture bent by turbulence and by the noise.
    c=[comp('Noise',1920,1080,d),('layer.newSolid',dict(name='N',color='#000000')),fx('ec.noise.fractal'),key('effects/#1/evolution',0,0),key('effects/#1/evolution',d,180)]
    c+=[comp('Main',1920,1080,d)]+kenburns(d,False)+[('layer.addItem',dict(item='Noise')),ren('Map'),('layer.setBlendMode',dict(mode='screen')),st('transform/opacity',40)]
    c+=[text('SMOKE AND HEAT',220),fx('ec.distort.turbulentdisplace'),key('effects/#1/evolution',0,0),key('effects/#1/evolution',d,120)]
    c+=[text('displaced',160),st('transform/position',[960,820,0]),fx('ec.distort.displacementmap'),st('effects/#1/displacementMapLayer',82),st('effects/#1/maxHorizontal',40),st('effects/#1/maxVertical',40)]
    return c

# The footage case reimports a movie of our generated moving scene, following
# 10wh/bench-flow-bytes 7343fe764. No external media is fetched.
for name, commands in {
    'title': title(1920,1080), 'cards': cards(1920,1080), 'moving': moving(1920,1080),
    'moving4k': moving(3840,2160,12,0.6), 'smoke': smoke(), 'three': three(),
    'mattes': mattes(), 'mblur': mblur(),
}.items():
    build(name,commands)
subprocess.run([BIN,'--demo','run','comp.open','{"comp":"EffectCraft Intro"}',
                'comp.settings','{"name":"Main","duration":2.002}',
                '--save-as', f'{W}/proj/demo.ecproj'],check=True)
clip = f'{W}/proj/source.mp4'
subprocess.run([BIN,'render','--project',f'{W}/proj/moving.ecproj','--comp','Main',
                '--out',clip,'--format','h264','--bitrate','15000'],check=True)
build('footage',[('file.import',dict(paths=[clip])),comp('Main',1920,1080,2.0),
                 ('layer.addItem',dict(item='source.mp4'))])
build('odd', moving(641,361,3,0.4))
