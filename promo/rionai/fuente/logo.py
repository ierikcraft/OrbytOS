import numpy as np
from PIL import Image, ImageFilter
D='C:/Users/erikr/Downloads/'
im=Image.open(D+'Captura_de_pantalla_2026-11-05_181331-removebg-preview.png').convert('RGBA').crop((60,52,207,233))
a=np.asarray(im).astype(float); al=a[...,3]/255
# color fiable: solo interior (el borde trae un halo gris del recorte), extendido hacia fuera
core=np.asarray(Image.fromarray((al>0.98).astype('uint8')*255).filter(ImageFilter.MinFilter(5)))>0
w=core.astype(float); rgb=a[...,:3]*w[...,None]
for _ in range(14):
    acc=np.zeros_like(rgb); ww=np.zeros_like(w)
    for dy in(-1,0,1):
        for dx in(-1,0,1):
            acc+=np.roll(rgb,(dy,dx),(0,1)); ww+=np.roll(w,(dy,dx),(0,1))
    new=(w==0)&(ww>0); rgb[new]=acc[new]/ww[new][:,None]; w[new]=1
S=8; size=(im.width*S,im.height*S)
up=Image.fromarray(rgb.clip(0,255).astype('uint8')).resize(size,Image.BICUBIC).filter(ImageFilter.GaussianBlur(5))
A=np.asarray(Image.fromarray((al*255).astype('uint8')).resize(size,Image.BICUBIC).filter(ImageFilter.GaussianBlur(5))).astype(float)/255
A=np.clip((A-.5)*7+.5,0,1)
out=np.dstack([np.asarray(up),(A*255).astype('uint8')]).astype('uint8')
L=Image.fromarray(out,'RGBA'); L=L.crop(L.getchannel('A').getbbox()); L.save('film/logo.png'); print(L.size)
# cuadrado para el sistema
q=max(L.size); sq=Image.new('RGBA',(q,q)); sq.paste(L,((q-L.width)//2,(q-L.height)//2)); sq.resize((256,256),Image.LANCZOS).save('film/logo256.png')
A=W='tree/crates/orbyt-gfx/assets/'
for s in(96,28,20,14): open(A+f'rionlogo_{s}.rgba','wb').write(sq.resize((s,s),Image.LANCZOS).tobytes())
ic=Image.open(D+'Icon.png').convert('RGBA'); ic.save('film/icon.png')
for s in(128,64,48,24,26):
    m=round(s*10/192) if s!=26 else 0; k=s-2*m; b=Image.new('RGBA',(s,s)); b.paste(ic.resize((k,k),Image.LANCZOS),(m,m)); open(A+f'rionai_{s}.rgba','wb').write(b.tobytes())
bg=Image.new('RGBA',(1300,820),(12,12,16,255)); bg.paste(L.resize((L.width//2,L.height//2),Image.LANCZOS),(40,60),L.resize((L.width//2,L.height//2),Image.LANCZOS))
o=im.resize((im.width*4,im.height*4),Image.BICUBIC); bg.paste(o,(640,40),o); bg.save('logo_cmp.png')
