import json,subprocess,sys,os
W=os.environ['BENCH']; BIN=sys.argv[1]
def build(name,c):
    a=f'{W}/proj/{name}.args'; open(a,'w').write(''.join(f'{i}\n{json.dumps(p)}\n' for i,p in c))
    r=subprocess.run([BIN,'--empty','run','--args-file',a,'--save-as',f'{W}/proj/{name}.ecproj'],capture_output=True,text=True)
    print(name,r.returncode,r.stderr[:300])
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
def nest(inner,w,h,d):
    # `inner`'s comp as Board, and a new Main to put it in.
    return [(i,dict(p,name='Board') if i=='comp.new' else p) for i,p in inner]+[comp('Main',w,h,d)]
def zoom(w,h,d=3.0):
    # A still board pushed in on slowly, with a blurred copy behind and a moving title over it.
    still=[x for x in cards(w,h,14,d)]; cut=[i for i,x in enumerate(still) if x[0]=='layer.newShape'][-2]; s=w/1920
    c=nest(still[:cut],w,h,d)
    c+=[('layer.addItem',dict(item='Board')),st('transform/scale',[140,140,100]),fx('ec.blur.gaussian'),st('effects/#1/blurriness',30*s)]
    c+=[('layer.addItem',dict(item='Board')),key('transform/scale',0,[80,80,100]),key('transform/scale',d,[95,95,100])]
    c+=[('layer.newText',dict(text='Push in',size=int(120*s),fill='#ffcc55')),key('transform/position',0,[w*0.2,h*0.5,0]),key('transform/position',d,[w*0.8,h*0.5,0])]
    return c
def grid(w,h,d=2.0):
    # One moving comp shown nine times.
    c=nest(moving(w,h,6,d),w,h,d)
    for i in range(9): c+=[('layer.addItem',dict(item='Board')),st('transform/scale',[32,32,100]),st('transform/position',[w*(i%3+0.5)/3,h*(i//3+0.5)/3,0])]
    return c
# Heavier scenes: one kind of drawing each, as real projects use it.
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
def look(d=1.0):
    # A picture pushed in on, under a usual look: grade, vignette, grain, with a title.
    c=[comp('Main',1920,1080,d)]+kenburns(d)
    c+=[fx('ec.color.lumetri'),st('effects/#1/basicCorrection/tone/exposure',0.4)]
    c+=[('layer.newAdjustment',dict(name='Look')),fx('ec.color.curves'),st('effects/#1/rgb','0,0.03 0.5,0.52 1,0.97'),fx('ec.stylize.ccvignette'),fx('ec.noise.noise'),st('effects/#3/amount',4)]
    return c+[text('A long way home',120),fx('ec.perspective.dropshadow'),st('effects/#1/softness',20)]
def fxstack(d=1.0,n=8):
    # Moving layers with a blur, a glow and a shadow each, none of them changing.
    c=[comp('Main',1920,1080,d)]+kenburns(d,False)
    for i in range(n):
        x,y=(i*397)%1700+100,(i*211)%900+90
        c+=[text(f'Neon {i}',110,'#66e0ff') if i%2 else shape(['rect','star'][i//2%2],300,240,'#ff5577')]
        c+=[fx('ec.blur.gaussian'),st('effects/#1/blurriness',4),fx('ec.stylize.glow'),st('effects/#2/radius',40),fx('ec.perspective.dropshadow'),st('effects/#3/softness',30),st('effects/#3/distance',12)]
        c+=[key('transform/position',0,[x,y,0]),key('transform/position',d,[1920-x,1080-y,0])]
    return c
def fxanim(d=1.0,n=8):
    # The same with effects that change in every frame.
    c=fxstack(d,n)
    for i in range(n): c+=[('prop.addKey',dict(layer=f'#{i+1}',path=f'effects/#2/radius',time=t,value=v)) for t,v in ((0,10),(d,60))]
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
def masks(d=1.0):
    # Pictures cut out with wide soft masks that move.
    c=[comp('Main',1920,1080,d)]+kenburns(d,False)+[('layer.newSolid',dict(name='Tint',color='#102040')),st('transform/opacity',70)]
    c+=[('layer.addMask',dict(shape='ellipse',rect=[400,200,900,700])),st('masks/#1/feather',[220,220]),('layer.mask.invert',dict()),key('masks/#1/expansion',0,0),key('masks/#1/expansion',d,160)]
    for i in range(4):
        c+=[('layer.addItem',dict(item='photo.png')),st('transform/scale',[40,40,100]),('layer.addMask',dict(shape='ellipse',rect=[300,150,1700,1000])),st('masks/#1/feather',[150,150])]
        c+=[key('transform/position',0,[300+400*i,300+130*i,0]),key('transform/position',d,[1500-300*i,300+130*i,0])]
    return c
def comps(d=1.0,n=20):
    # Many small comps, each moving inside, some with a shadow or a fade.
    c=[]
    for k in range(4):
        c+=[comp(f'P{k}',480,320,d),('layer.newSolid',dict(name='B',color=['#ff6644','#44aaff','#f0ead8','#66cc88'][k])),text(f'Item {k}',80,'#202020'),key('transform/position',0,[100,160,0]),key('transform/position',d,[380,160,0]),shape('star',90,90,'#ffffff'),st('transform/position',[400,80,0]),key('transform/rotation',0,0),key('transform/rotation',d,180)]
    c+=[comp('Main',1920,1080,d),('layer.newSolid',dict(name='BG',color='#203048'))]
    for i in range(n):
        x,y=220+(i%5)*370,150+(i//5)*260
        c+=[('layer.addItem',dict(item=f'P{i%4}')),st('transform/scale',[70,70,100]),key('transform/position',0,[x,y,0]),key('transform/position',d,[x+60,y+20,0])]
        if i%2: c+=[fx('ec.perspective.dropshadow'),st('effects/#1/softness',24)]
    return c
def typing(d=2.0):
    # Lines of text coming in letter by letter.
    c=[comp('Main',1920,1080,d)]+kenburns(d,False)
    for i in range(6):
        c+=[text('Every letter comes in alone, softly',90),st('transform/position',[960,150+i*150,0]),('layer.addTextAnimator',dict(properties=['position','opacity','blur'])),st('text/animators/#1/properties/position',[0,80,0]),st('text/animators/#1/properties/opacity',0),st('text/animators/#1/properties/blur',[20,20])]
        c+=[key('text/animators/#1/selectors/#1/start',0.1*i,0),key('text/animators/#1/selectors/#1/start',min(d,0.1*i+1.4),100)]
    return c
def smoke(d=1.0):
    # Moving noise behind, letters and a picture bent by turbulence and by the noise.
    c=[comp('Noise',1920,1080,d),('layer.newSolid',dict(name='N',color='#000000')),fx('ec.noise.fractal'),key('effects/#1/evolution',0,0),key('effects/#1/evolution',d,180)]
    c+=[comp('Main',1920,1080,d)]+kenburns(d,False)+[('layer.addItem',dict(item='Noise')),ren('Map'),('layer.setBlendMode',dict(mode='screen')),st('transform/opacity',40)]
    c+=[text('SMOKE AND HEAT',220),fx('ec.distort.turbulentdisplace'),key('effects/#1/evolution',0,0),key('effects/#1/evolution',d,120)]
    c+=[text('displaced',160),st('transform/position',[960,820,0]),fx('ec.distort.displacementmap'),st('effects/#1/displacementMapLayer',82),st('effects/#1/maxHorizontal',40),st('effects/#1/maxVertical',40)]
    return c
def particles(d=1.0):
    return [comp('Main',1920,1080,d)]+kenburns(d,False)+[('layer.newSolid',dict(name='P',color='#000000')),fx('ec.sim.ccparticleworld'),text('Celebrate',200),fx('ec.perspective.dropshadow'),st('effects/#1/softness',20)]
def scattered(d=2.0):
    # A still board with small things changing in its corners and between: clocks, lights, arrows.
    c=cards(1920,1080,14,d)[:-10]
    for i,(x,y) in enumerate([(70,60),(1850,60),(70,1020),(1850,1020),(960,540),(500,900),(1400,200)]):
        c+=[shape('star',70,70,'#ff6644'),st('transform/position',[x,y,0]),key('transform/rotation',0,0),key('transform/rotation',d,180)]
    return c
# Per-pixel effects on layers: none, one or three of them; `on` the layer or on an adjustment layer over it.
GRADES=[('ec.color.levels',[('inBlack',0.03),('gamma',1.1)]),('ec.color.curves',[('rgb','0,0.03 0.5,0.52 1,0.97')]),('ec.color.huesaturation',[('saturation',15)])]
def grades(n):
    return [x for i,(e,ps) in enumerate(GRADES[:n]) for x in [fx(e)]+[st(f'effects/#{i+1}/{p}',v) for p,v in ps]]
def clip():
    # The photo as a film, for scenes with footage that changes in every frame.
    f=f'{W}/proj/clip.mp4'
    if not os.path.exists(f):
        build('clip',[comp('Main',1920,1080,2.0)]+kenburns(2.0))
        print(subprocess.run([BIN,'render','--project',f'{W}/proj/clip.ecproj','--comp','Main','--out',f,'--format','h264'],capture_output=True,text=True).stderr[-200:])
    return f
def vid(n,adj=False,d=2.0,k=1):
    c=[comp('Main',1920,1080,d),('file.import',dict(paths=[clip()])),('layer.addItem',dict(item='clip.mp4'))]
    return c+[('layer.newAdjustment',dict(name='Grade'))]*adj+grades(n)
def board(n,adj=False,d=2.0):
    # A moving flat-colour comp as a layer.
    c=nest(moving(1920,1080,6,d)[:-3],1920,1080,d)+[('layer.addItem',dict(item='Board'))]
    return c+[('layer.newAdjustment',dict(name='Grade'))]*adj+grades(n)
def clear(n,d=2.0):
    # The same without its background, over the photo.
    b=nest(moving(1920,1080,6,d)[:-3],1920,1080,d); b=[x for x in b if x[0]!='layer.newSolid']
    return b+kenburns(d,False)+[('layer.addItem',dict(item='Board'))]+grades(n)
def still(n,keyed,d=2.0):
    # A photo pushed in on, its grade still or changing.
    c=[comp('Main',1920,1080,d)]+kenburns(d)+grades(n)
    return c+([key('effects/#1/gamma',0,0.8),key('effects/#1/gamma',d,1.3)] if keyed else [])
def levels(d=3.0): return cards(1920,1080,14,d)+[('layer.newAdjustment',dict(name='Grade')),fx('ec.color.levels'),st('effects/#1/gamma',1.2),st('effects/#1/inBlack',0.03)]
def deep(c,bits): return [('file.projectSettings',dict(bitDepth=bits))]+c
P=dict(demo=lambda:[comp("Main",64,64,1.0)],look=look,look16=lambda:deep(look(),16),moving4k=lambda:moving(3840,2160,12,0.6),moving=lambda:moving(1920,1080),levels=levels,vid0=lambda:vid(0),vid1=lambda:vid(1),vid3=lambda:vid(3),vidadj3=lambda:vid(3,True),board0=lambda:board(0),board1=lambda:board(1),board3=lambda:board(3),boardadj3=lambda:board(3,True),clear0=lambda:clear(0),clear1=lambda:clear(1),clear3=lambda:clear(3),still0=lambda:still(0,False),still3=lambda:still(3,False),key1=lambda:still(1,True),key3=lambda:still(3,True))
for n in sys.argv[2:] or P: build(n,P[n]())
