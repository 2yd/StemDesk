"""Stereo offline processing at 48 kHz. Floating point internally."""
import math
import numpy as np
import soundfile as sf
from scipy import signal, ndimage

SR = 48000
def db(x):
    return float(20*np.log10(max(float(x), 1e-9)))

def amp(x):
    return 10**(x/20)

def read_audio(path):
    data, rate = sf.read(str(path), dtype='float32', always_2d=True)
    if data.shape[1] == 1:
        data = data.repeat(2, axis=1)
    if data.shape[1] != 2 or not np.isfinite(data).all():
        raise ValueError(f'Expected finite mono/stereo audio: {path}')
    if rate != SR:
        g = math.gcd(rate, SR)
        data = signal.resample_poly(data, SR//g, rate//g, axis=0)
    return data

def true_peak(x):
    # Process overlapped windows so memory is bounded even for long bounces.
    peak = float(np.max(abs(x)))
    for i in range(0, len(x), SR*6):
        a = max(i-48, 0)
        segment = x[a:i+SR*6+48]
        up = signal.resample_poly(segment, 4, 1, axis=0, window=('kaiser', 8.0))
        peak = max(peak, float(abs(up[(i-a)*4:(i-a+SR*6)*4]).max()))
    return peak

def loudness(x):
    # BS.1770 stereo K-weighting at 48 kHz, 400 ms blocks, absolute and relative gates.
    sos = [[1.53512485958697,-2.69169618940638,1.19839281085285,1,-1.69065929318241,.73248077421585],
           [1,-2,1,1,-1.99004745483398,.99007225036621]]
    y = signal.sosfilt(sos, x, axis=0)
    hop = SR//10
    if len(y) < hop*4:
        y = np.pad(y, ((0,hop*4-len(y)),(0,0)))
    power = np.mean(y[:len(y)//hop*hop].reshape(-1,hop,2)**2, axis=1).sum(axis=1)
    energy = np.convolve(power, np.ones(4)*.25, mode='valid')
    valid = energy[energy > 10**((-70+.691)/10)]
    if not len(valid): return None
    gated = valid[valid >= valid.mean()*.1]
    return round(float(-.691 + 10*np.log10(gated.mean())), 2)

def stats(x):
    if not len(x) or not np.isfinite(x).all():
        raise ValueError('Non-finite or empty audio')
    energy = np.einsum('ij,ij->j',x,x,dtype=np.float64)
    norm = np.sqrt(energy.prod())
    corr = float(np.dot(x[:,0],x[:,1])/norm) if norm>1e-12 else None
    return dict(seconds=round(len(x)/SR,6), frames=len(x),
                peak_dbfs=round(db(abs(x).max()),3),true_peak_dbtp=round(db(true_peak(x)),3),
                lufs_i=loudness(x),rms_dbfs=round(db(np.sqrt(energy.sum()/(2*len(x)))),2),
                correlation=None if corr is None else round(corr,3))

def curve(value, n, bpm):
    if not isinstance(value,list): return float(value)
    beats, vals = np.array(value).T
    return np.interp(np.arange(n),beats*SR*60/bpm,vals).astype('f')[:,None]

def follow(x, attack, release):
    # Look back over the recent maximum, then use two causal lowpass stages.
    m = max(1,int(SR*attack/1000))
    a = ndimage.maximum_filter1d(x,size=m,origin=(m-1)//2,mode='constant')
    r = math.exp(-1/(SR*release*.001))
    a = np.maximum(a,signal.lfilter([1-r],[1,-r],a))
    c = math.exp(-3/m)
    return signal.lfilter([1-c],[1,-c],a)[:,None]

def fx(x, spec, bpm, keys):
    typ = spec['type']
    get = spec.get
    if typ == 'image':
        # Split only the side channel. The complementary bands preserve mono.
        side = (x[:,0]-x[:,1])*.5
        sos = signal.butter(2,spec['hz'],btype='low',fs=SR,output='sos')
        lo = signal.sosfiltfilt(sos,side,padlen=min(len(x)-1,18))
        change = lo*(get('low',1)-1)+(side-lo)*(get('high',1)-1)
        y = x+change[:,None]*np.array([1,-1])
    elif typ == 'sweep':
        from motion import lowpass
        y = lowpass(x,spec['hz'],get('q',.9),bpm)
    elif typ == 'gain':
        y = x*amp(get('db',0))
    elif typ == 'width':
        mid = x.mean(axis=1,keepdims=True)
        y = mid+(x-mid)*get('amount',1)
    elif typ in ('hp','lp'):
        y = signal.sosfilt(signal.butter(2,spec['hz'],btype='high' if typ=='hp' else 'low',
                                         fs=SR,output='sos'), x, axis=0)
    elif typ == 'bell':
        w = 2*np.pi*spec['hz']/SR
        a = np.sin(w)/(2*get('q',.8))
        A = amp(get('db',0)*.5)
        c = -2*np.cos(w)
        y = signal.lfilter([1+a*A,c,1-a*A],[1+a/A,c,1-a/A],x,axis=0)
    elif typ == 'saturate':
        y = np.tanh(amp(get('drive',3))*x)*amp(get('trim',-2))
    elif typ in ('compress','duck'):
        level = keys[spec['key']] if typ=='duck' else abs(x).max(axis=1)
        level = follow(level,get('attack',5),get('release',110))
        over = np.maximum(0,20*np.log10(level+1e-10)-get('threshold',-18))
        y = x*amp(-np.minimum(get('depth',24), over*(1-1/get('ratio',4))))
    elif typ == 'delay':
        d = max(1,round(SR*60/bpm*get('beats',.75)))
        y = np.zeros_like(x)
        fb = get('feedback',.32)
        for i in range(1,min(65,(len(x)-1)//d+1)):
            z = x[:-i*d]
            y[i*d:] += (z[:,::-1] if get('pingpong',True) and i%2 else z)*fb**(i-1)
    elif typ == 'room':
        rng = np.random.default_rng(57)
        t = np.arange(round(SR*get('seconds',1.4)))/SR
        impulse = rng.standard_normal((len(t),2))*np.exp(-6.91*t[:,None]/get('seconds',1.4))
        impulse[:int(SR*.009)] = 0
        impulse = signal.sosfilt(signal.butter(2,[170,9000],fs=SR,btype='band',output='sos'),impulse,axis=0)
        impulse /= np.sqrt((impulse**2).sum(axis=0))
        y = signal.oaconvolve(x,impulse,axes=0)[:len(x)]
    else: raise ValueError(typ)
    wet = curve(get('wet',.18 if typ in ('room','delay') else 1),len(x),bpm)
    return (x+(y-x)*wet).astype('f')

def strip(x, cfg, bpm, keys):
    for effect in cfg.get('fx',[]): x=fx(x,effect,bpm,keys)
    x = x*amp(curve(cfg.get('gain',0),len(x),bpm))
    pan = curve(cfg.get('pan',0),len(x),bpm)
    if isinstance(pan,float) and not pan: return x.astype('f',copy=False)
    return (x*np.sqrt(1-np.asarray(pan)*np.array([1,-1]))).astype('f')
