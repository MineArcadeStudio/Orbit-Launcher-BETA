# Draws the blue energy of the launcher's first-start intro (all made here, no outside art) and packs it into
# src-tauri/native/assets/intro.bin. Grey frames; src/intro.rs colours them. About 4 minutes; needs numpy and Pillow.
#   python scripts/make-intro.py <empty folder for the frames>
import sys, math, pathlib, struct, numpy as np
from PIL import Image
from multiprocessing import Pool
W,H,FPS,N=960,600,30,93
P=np.random.default_rng(5).permutation(256); P=np.concatenate([P,P])
A=np.random.default_rng(6).normal(size=(256,3)); A=(A/np.linalg.norm(A,axis=1)[:,None]).astype(np.float32)
def noise(x,y,z):
    z=np.broadcast_to(np.asarray(z,np.float32),x.shape)
    xi,yi,zi=(np.floor(v).astype(np.int32) for v in(x,y,z)); u,v,w=x-xi,y-yi,z-zi
    f=lambda t:t*t*t*(t*(t*6-15)+10)
    fu,fv,fw=f(u),f(v),f(w); out=0
    for a in(0,1):
        pa=P[(xi+a)&255]
        for b in(0,1):
            pb=P[(pa+yi+b)&255]
            for c in(0,1):
                g=A[P[(pb+zi+c)&255]]
                out=out+(g[...,0]*(u-a)+g[...,1]*(v-b)+g[...,2]*(w-c))*(fu if a else 1-fu)*(fv if b else 1-fv)*(fw if c else 1-fw)
    return out*1.5
ss=lambda a,b,x:(lambda t:t*t*(3-2*t))(np.clip((x-a)/(b-a),0,1))
def blur(a,s):
    k=2 if s>6 else 1
    n=[a.shape[0]+int(6*s),a.shape[1]+int(6*s)]
    fy=np.fft.fftfreq(n[0])[:,None]; fx=np.fft.rfftfreq(n[1])[None]
    p=np.pad(a,((0,n[0]-a.shape[0]),(0,n[1]-a.shape[1])),mode='reflect')
    return np.fft.irfft2(np.fft.rfft2(p)*np.exp(-2*(math.pi*s)**2*(fx**2+fy**2)),n)[:a.shape[0],:a.shape[1]]
HIT,GO=1.0,2.25      # the logo lands; everything rushes past
def flow(t):         # how far the energy has moved: in, out, then away
    if t<HIT: return 2.6*(t/HIT)**2-2.6
    if t<GO: return -1.15*(1-math.exp(-(t-HIT)*2.2))-.22*(t-HIT)
    a=-1.15*(1-math.exp(-(GO-HIT)*2.2))-.22*(GO-HIT)
    return a-2.7*(t-GO)**2-.22*(t-GO)
def frame(i):
    t=i/FPS
    y,x=np.mgrid[0:H,0:W].astype(np.float32); x=(x-W/2+.5)/(H/2); y=(y-H/2+.5)/(H/2)
    wx=noise(x*1.7,y*1.7,t*.35+3); wy=noise(x*1.7+9,y*1.7,t*.35+7)
    w2x=noise(x*5+2,y*5,t*.6+1); w2y=noise(x*5,y*5+6,t*.6+5)
    X=x+.20*wx+.045*w2x; Y=y+.20*wy+.045*w2y
    r=np.hypot(X,Y)+1e-3; lr=np.log(r+.04); th=np.arctan2(Y,X)
    swirl=1.5*(1-ss(0,HIT,t))+.35+.5*ss(GO,GO+.8,t)
    th=th+swirl*lr
    ct,st=np.cos(th),np.sin(th); z=lr*1.15+flow(t)
    n=noise(ct*2.1+t*.10,st*2.1,z)+.45*noise(ct*4.6,st*4.6+t*.2,z*2.1+4)+.2*noise(ct*10,st*10,z*3.6+t*.5)
    m=noise(ct*1.5+8,st*1.5-t*.22,z*.8+20)
    m=ss(.0,.52,m+.10)
    n2=noise(ct*3.4+30,st*3.4,z*1.5+9)+.35*noise(ct*8+3,st*8,z*3)
    line=np.exp(-(np.abs(n)/.020)**1.1)+.5*np.exp(-(np.abs(n2)/.016)**1.1)*ss(.15,.6,m)
    sheet=np.where(n>0,np.exp(-n*7),np.exp(n*30))
    rr=np.hypot(x,y)
    if t<HIT:                      # rushes in from the edges
        c=1.7*(1-(t/HIT)**1.6); q=1-(t/HIT)**3; env=ss(c-.25,c+.35*q+.001,rr)*(1-ss(c+q,c+.15+2.05*q,rr))*ss(0,.22,t)
    else:
        env=.05+.95*ss(.24,.70,rr)
        env*=1+1.1*math.exp(-(t-HIT)*3.5)
        s=2.6*(1-math.exp(-(t-HIT)*2.6))
        env=env*(1-ss(s-.1,s+.45,rr))
    if t>GO:                       # and clears from the middle out
        h=2.7*((t-GO)/.95)**1.8; env=env*ss(h-.25,h+.35,rr)*(1+1.2*ss(GO,GO+.4,t))
    e=(line*(.10+1.5*m)+sheet*m*.42)*env
    e=e/(1+.18*e)
    if t>=HIT-.1:                  # the hit: a flash and a ring
        d=t-HIT; k=math.exp(-abs(d)*(7 if d>0 else 30))
        e=e+k*(.9*np.exp(-(rr/.20)**2)+.35*np.exp(-(rr/.55)**2))
        if d>0:
            s=2.5*(1-math.exp(-d*2.6)); e=e+.6*math.exp(-d*3)*np.exp(-((r*.35+rr*.65-s)/(.008+.035*d))**2)
    b=e+.55*blur(e,3)+.55*blur(e,10)+.6*blur(e,34)
    v=1-np.exp(-1.25*b)
    v=np.sqrt(np.clip(v,0,1))*(1-.0*rr)
    v=v*255+np.random.default_rng(i).uniform(-.6,.6,v.shape)
    v[v<6]=0
    Image.fromarray(np.clip(v,0,255).astype('uint8')).save(f'{sys.argv[1]}/{i:03}.jpg',quality=82,optimize=True)
if __name__=='__main__':
    with Pool(9) as p: list(p.imap_unordered(frame,range(N)))
    out=pathlib.Path(__file__).parent.parent/'src-tauri/native/assets/intro.bin'
    out.write_bytes(b''.join(struct.pack('<I',len(b))+b for b in ((pathlib.Path(sys.argv[1])/f'{i:03}.jpg').read_bytes() for i in range(N))))
    print(N,'frames,',out.stat().st_size,'bytes')
