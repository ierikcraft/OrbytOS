# Banda sonora original, sintetizada desde cero (sin muestras). 120 BPM, 69 s.
import numpy as np, wave, json, os
SR=48000; D=69.0; N=int(SR*D); L=np.zeros(N+SR*4); R=np.zeros(N+SR*4); rv=np.zeros((2,N+SR*4)); rng=np.random.default_rng(7)
def f(m): return 440*2**((m-69)/12)
def lp(x,fc,n=2):  # paso bajo por FFT, suave
    X=np.fft.rfft(x); w=np.fft.rfftfreq(len(x),1/SR); return np.fft.irfft(X/(1+(w/fc)**(2*n))**.5,len(x))
def hp(x,fc,n=2):
    X=np.fft.rfft(x); w=np.fft.rfftfreq(len(x),1/SR)+1e-9; return np.fft.irfft(X/(1+(fc/w)**(2*n))**.5,len(x))
def add(x,t,g=1,pan=0,send=0):
    i=int(t*SR); 
    if i<0: x=x[-i:]; i=0
    n=min(len(x),len(L)-i); 
    if n<=0: return
    l,r=g*np.cos((pan+1)*np.pi/4)*1.414,g*np.sin((pan+1)*np.pi/4)*1.414
    L[i:i+n]+=x[:n]*l; R[i:i+n]+=x[:n]*r; rv[0,i:i+n]+=x[:n]*l*send; rv[1,i:i+n]+=x[:n]*r*send
def T(d): return np.arange(int(d*SR))/SR
def env(d,a,r): t=T(d); return np.minimum(1,t/a)*np.minimum(1,(d-t)/r).clip(0)
def kick():
    t=T(.42); return np.tanh(1.6*np.sin(2*np.pi*(46*t+ 95/28*(1-np.exp(-28*t))))*np.exp(-7.5*t))+.18*np.exp(-300*t)*rng.normal(size=len(t))
def clap(): 
    t=T(.35); x=rng.normal(size=len(t)); e=sum(np.where(t>=d,np.exp(-(t-d)*(140 if d<.02 else 17)),0) for d in(0,.011,.022)); return lp(hp(x*e,900),7500)*.5
def hat(d=.05): t=T(.18); return hp(rng.normal(size=len(t))*np.exp(-t/d*2.6),7500)*.4
def pluck(m,d=.7,b=1): 
    t=T(d); F=f(m); x=sum(np.sin(2*np.pi*F*k*t+k)*np.exp(-t*(5+3.2*k/b))/k for k in range(1,8)); return x*np.minimum(1,t/.003)
def pad(ms,d,fc=1500,a=.5,r=.8):
    t=T(d); x=np.zeros((2,len(t)))
    for m in ms:
        for k,dt in enumerate((-.11,-.05,.0,.06,.12)):
            F=f(m+dt); s=sum(np.sin(2*np.pi*F*h*t+rng.uniform(0,6))/h for h in range(1,9)); x[k%2]+=s; x[(k+1)%2]+=s*.4
    e=env(d,a,r); return lp(x[0]*e,fc),lp(x[1]*e,fc)
def bass(m,d): t=T(d); F=f(m); return np.tanh(1.3*(np.sin(2*np.pi*F*t)+.35*np.sin(4*np.pi*F*t)*np.exp(-6*t)))*env(d,.008,.05)
def impact(big=1): 
    t=T(3); return np.sin(2*np.pi*(34*t+ 60/9*(1-np.exp(-9*t))))*np.exp(-1.7*t)*big+lp(rng.normal(size=len(t)),1800)*np.exp(-4.5*t)*.7*big
def riser(d): 
    t=T(d); x=rng.normal(size=len(t)); a=hp(x,500); b=hp(x,4000); p=t/d; return (a*(1-p)+b*p)*p**2.6*.5+np.sin(2*np.pi*(180*t+260*t*t/d))*p**3*.12
def whoosh(d=.6): t=T(d); p=t/d; x=rng.normal(size=len(t)); return (lp(x,900)*(1-p)*2+hp(lp(x,5000),700)*p)*np.sin(np.pi*p)**2.2*.5
def click(): t=T(.05); return (np.sin(2*np.pi*2100*t)*np.exp(-t*190)+hp(rng.normal(size=len(t)),3000)*np.exp(-t*420)*.5)*.6
def tick(): t=T(.03); return lp(hp(rng.normal(size=len(t)),1500),6500)*np.exp(-t*260)*.5
def bell(m): t=T(2.2); F=f(m); return sum(a*np.sin(2*np.pi*F*k*t)*np.exp(-t*d) for k,a,d in((1,1,2),(2.01,.45,3.4),(3.98,.2,6)))
CH=[[53,57,60,64],[57,60,64,67],[48,55,60,64],[55,59,62,67]]; BS=[29,33,36,31]
def chord(t): return int(t//2)%4
# colchones
for b in range(0,34):
    t=b*2; q=chord(t); fc=600+min(t,4)*120 if t<8 else 1300 if t<30 else 2100 if t<44 else 1700 if t<54 else 2600
    if t>=64: q=0; 
    if t>66: continue
    d=2.5 if t<64 else 5
    l,r=pad(CH[q] if t<4 else CH[q]+[CH[q][1]+12],d,fc,.4 if t else 1.2,.6 if t<64 else 4); g=.030 if t<8 else .026
    i=int(t*SR); duck=np.ones(len(l))
    if 10<=t<62: tt=T(d); duck=1-.5*np.exp(-((tt%.5))*9)
    add(l*duck,t,g,-.8,.5); add(r*duck,t,g,.8,.5)
drums=lambda t: (10<=t<25.9) or (30<=t<43.9) or (44<=t<53.4) or (54<=t<62)
full=lambda t: 30<=t<43.9 or 54<=t<62
K,C,H,H2=kick(),clap(),hat(),hat(.16)
for i in range(int(D*4)):
    t=i/4
    if not drums(t): continue
    if i%2==0 and (full(t) or i%4==0 or i%8==6) and not(full(t) and i%2): add(K,t,.62 if full(t) else .5)
    if i%4==2 : add(C,t,.36 if full(t) else .2,.05,.35)
    if i%2==1: add(H2 if full(t) else H,t,.16,.25)
    add(H,t+.125*(1.06),.07 if full(t) else .045,-.35)
# bajo
for i in range(int(62*4)):
    t=i/4
    if t<10 or not drums(t) and not 26<=t<30: continue
    if 26<=t<30:
        if i%8==0: add(bass(BS[chord(t)]+12,1.8),t,.22)
        continue
    pat=(0,3,6) if not full(t) else (1,3,5,7)
    if i%8 in pat: add(bass(BS[chord(t)]+12,.34 if not full(t) else .21),t,.3)
# arpegio
A=[0,2,1,3,2,4,3,1]
for i in range(int(66*8)):
    t=i/8
    if t<4 or t>=64 : continue
    if t<10 and i%2: continue
    if 53.4<t<54: continue
    n=(CH[chord(t)]+[CH[chord(t)][0]+12])[A[i%8]]+(12 if full(t) and (i//8)%2 else 0)+12
    add(pluck(n,.6,1.4 if full(t) else .8),t,(.055 if t<10 else .07 if not full(t) else .085),np.sin(i*1.7)*.6,.45)
# transiciones
for t,g in((4,1),(30,.9),(54,.8),(62,1)): add(impact(g),t,.55,0,.4)
for t,g in((8,.5),(10,.5),(26,.7),(44,.5)): add(impact(g),t,.4,0,.4)
for t,d in((4,2.6),(10,1.4),(30,2.6),(54,1.4),(62,2)): add(riser(d),t-d,.4,0,.3)
for k,m in enumerate((76,81,84,88)): add(bell(m),4.05+k*.12,.09,(-1)**k*.5,.7); add(bell(m),62.05+k*.12,.10,(-1)**k*.5,.7)
# efectos ligados a la imagen
if os.path.exists('sfx.json'):
    for k,t,*g in json.load(open('sfx.json')):
        g=g[0] if g else 1; x={'click':click,'tick':tick,'whoosh':whoosh}[k](); add(x,t-(.3 if k=='whoosh' else 0),{'click':.42,'tick':.13,'whoosh':.3}[k]*g,.1 if k!='whoosh' else 0,.15)
# reverberación: ruido decreciente, estéreo
n=int(2.6*SR); t=np.arange(n)/SR
for c,b in enumerate((L,R)):
    ir=lp(hp(rng.normal(size=n)*np.exp(-t*2.6),250),5200); ir/=np.sqrt((ir**2).sum()); M=len(b)+n; b+=np.fft.irfft(np.fft.rfft(rv[c],M)*np.fft.rfft(ir,M),M)[:len(b)]*.5
x=np.stack([L,R])[:,:N]; x=np.stack([hp(c,28) for c in x]); x/=np.percentile(np.abs(x),99.7); x=np.tanh(x*.95)*.86
e=np.ones(N); k=int(2.2*SR); e[-k:]=np.cos(np.linspace(0,np.pi/2,k))**1.5; x*=e; x/=np.abs(x).max()/.89
w=wave.open('music.wav','wb'); w.setnchannels(2); w.setsampwidth(2); w.setframerate(SR); w.writeframes((x.T*32767).astype('<i2').tobytes()); w.close()
r=lambda a,b: 20*np.log10(np.sqrt((x[:,int(a*SR):int(b*SR)]**2).mean())+1e-9)
print('RMS dB:',[(a,round(r(a,a+4),1)) for a in range(0,68,4)],'pico',np.abs(x).max())
