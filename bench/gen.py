import json,subprocess,sys,os
W=os.environ['BENCH']; BIN=sys.argv[1]
def build(name,c):
    a=f'{W}/proj/{name}.args'; open(a,'w').write(''.join(f'{i}\n{json.dumps(p)}\n' for i,p in c))
    r=subprocess.run([BIN,'--empty','run','--args-file',a,'--save-as',f'{W}/proj/{name}.ecproj'],capture_output=True,text=True)
    print(name,r.returncode,r.stderr[-400:])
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
def levels(w,h):
    # the cards with a Levels grade over them
    return cards(w,h)+[('layer.newAdjustment',dict(name='Grade')),fx('ec.color.levels'),st('effects/#1/gamma',1.2),st('effects/#1/inBlack',0.03)]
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
def footage(files,w=1920,h=1080,d=4.0,scale=None,edit=False,pip=False,depth=None,cm=None):
    c=[('file.projectSettings',dict(cm or {},bitDepth=depth or 8))] if depth or cm else []
    c+=[('file.import',dict(paths=[f'{W}/clips/{f}' for f in files])),comp('Main',w,h,d),('layer.addItem',dict(item=files[0]))]
    if scale: c.append(st('transform/scale',[scale,scale,100]))
    if pip: c+=[('layer.addItem',dict(item=files[1])),st('transform/scale',[36,36,100]),key('transform/position',0,[w*0.78,h*0.24,0]),key('transform/position',d,[w*0.74,h*0.30,0]),fx('ec.perspective.dropshadow'),st('effects/#1/softness',24)]
    if edit:
        c+=[('layer.newAdjustment',dict(name='Grade')),fx('ec.color.curves'),st('effects/#1/rgb','0,0.03 0.5,0.55 1,0.97')]
        c+=[('layer.newShape',dict(kind='rect',size=[760,150],fill='#101820')),st('transform/opacity',80),key('transform/position',0.2,[-400,900,0]),key('transform/position',0.9,[480,900,0])]
        c+=[('layer.newText',dict(text='Jane Example, Director',size=60,fill='#f4f0e8')),key('transform/position',0.3,[-400,900,0]),key('transform/position',1.0,[480,900,0])]
    return c
CM=dict(workingSpace='p3',outputSpace='rec709')
LIN=dict(workingSpace='rec709',outputSpace='rec709',linearize=True)
P=dict(clipcm=footage(['a.mp4'],cm=CM),editcm=footage(['a.mp4'],edit=True,cm=CM),editlin=footage(['a.mp4'],edit=True,depth=16,cm=LIN),cardscm=[('file.projectSettings',dict(CM,bitDepth=8))]+cards(1920,1080),clip=footage(['a.mp4']),clippr=footage(['a.mov']),clip10=footage(['a10.mp4']),clip4k=footage(['a4k.mp4'],d=2.0,scale=50),edit=footage(['a.mp4'],edit=True),edit16=footage(['a.mp4'],edit=True,depth=16),pr16=footage(['a.mov'],edit=True,depth=16),pip=footage(['a.mp4','b.mp4'],pip=True,edit=True),levels=levels(1920,1080),zoom=zoom(1920,1080),zoom4k=zoom(3840,2160,1.0),grid=grid(1920,1080),cards=cards(1920,1080),cards4k=cards(3840,2160,14,1.0),title=title(1920,1080),title4k=title(3840,2160),moving=moving(1920,1080),moving4k=moving(3840,2160,12,0.6),titlemb=title(1920,1080,True))
for n in sys.argv[2:] or P: build(n,P[n])
