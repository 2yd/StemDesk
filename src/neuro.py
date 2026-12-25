"""StemDesk DSP: stereo operators, swept resonances and split-band drive.
Frequency inputs are Hz and phases are measured in cycles. All processing
starts from dry oscillators or RNG. No sound-file loader is needed here.
"""
import numpy as np
from scipy import signal,ndimage
SR=48000
def sin(x): return np.sin(2*np.pi*x)
def osc(f,rate=SR):return np.cumsum(f)/rate
def lane(t,*points):return np.interp(t,*zip(*points))
def filt(x,lo,hi,order=3):
 b,ft=([lo,hi],'band') if lo and hi else ((lo,'high') if lo else (hi,'low'))
 return signal.sosfilt(signal.butter(order,b,fs=SR,btype=ft,output='sos'),x,axis=0)
def norm(x):return x/(np.sqrt((x*x).mean())+1e-10)
def pair(y,w):return np.stack([y+w,y-w],1)
def stereo(y):return pair(y,0) if y.ndim==1 else y
def shape(x,a,r):
 return np.minimum(1,np.arange(len(x))/(a*SR))*np.clip((len(x)-1-np.arange(len(x)))/(r*SR),0,1)
def fm(f,index,ratio=2,warp=0,phase=0):
 """Two-times oversampled nested phase modulation."""
 p=osc(np.repeat(f,2),2*SR)+phase
 idx=np.repeat(index,2) if np.ndim(index) else index
 w=np.repeat(warp,2) if np.ndim(warp) else warp
 z=sin(p+idx*sin(ratio*p+w*sin(3*p+.14)))
 return signal.resample_poly(np.tanh(2.25*z),1,2)
def split_drive(x,low=165,high=2600,drive=(1.1,2.8,1.7),gain=(1,1,1)):
 """Complementary residual bands, 2x oversampling inside nonlinearities."""
 a=filt(x,0,low,2); b=filt(x-a,0,high,2)
 def fn(y,k):
  u=signal.resample_poly(y,2,1,axis=0)
  return signal.resample_poly(np.tanh(u*k),1,2,axis=0)/max(k,1e-5)
 return sum(g*fn(z,d) for g,z,d in zip(gain,[a,b,x-a-b],drive))
def sweep(x,curves,n=1024,hop=96):
 """Apply moving log-frequency bells to a generated signal.
 Each bell = (Hz, octave sigma, dB). Scalars and audio-rate curves accepted.
 """
 f,t,z=signal.stft(x.T,SR,nperseg=n,noverlap=n-hop)
 idx=np.minimum(np.rint(t*SR).astype(int),len(x)-1)
 a=np.zeros((len(f),len(t)))
 def row(v):return np.asarray(v)[idx] if np.ndim(v) else v
 for hz,width,db in curves:
  u=np.log2(np.maximum(f[:,None],15)/row(hz))/row(width)
  a+=np.exp(-.5*u*u)*row(db)
 y=signal.istft(z*np.exp(a*.11512925465),SR,nperseg=n,noverlap=n-hop)[1]
 return y.T[:len(x)]
def comb(x,delay_ms,depth=.8):
 y=stereo(x);j=np.arange(len(x))
 return np.column_stack([y[:,k]+depth*np.interp(j-delay_ms*SR*.001*(1+.022*k),j,y[:,k],left=0) for k in range(2)])
def bandshape(x,points,n=1536):
 """Static colour. Target amplitudes are linear rms per passband."""
 return sum(amp*norm(filt(x,lo,hi,4)) for lo,hi,amp in points)
def width(x,amount=.55,low=300):
 x=stereo(x)
 m=x.mean(1);s=filt((x[:,0]-x[:,1])/2,low,None)
 return pair(m,s*(amount*max(.000001,np.std(filt(m,low,None)))/max(1e-6,np.std(s))))
