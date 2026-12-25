"""Run with .venv/bin/python -B -m unittest discover -s tests"""
from pathlib import Path
import sys, json, unittest, tempfile
import numpy as np
import soundfile as sf

ROOT=Path(__file__).resolve().parents[1]
sys.path.insert(0,str(ROOT/'src'))
import audio as a
import engine, instrument, project, main

class Desk(unittest.TestCase):
    def setUp(self):
        t=tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.d=Path(t.name)
        self.file=self.d/'test.json'
        time=np.arange(48000)/48000
        self.x=np.repeat((.4*np.sin(2*np.pi*1000*time))[:,None],2,axis=1)
        sf.write(self.d/'tone.wav',self.x,48000,subtype='FLOAT')
        main.generate(self.file,[self.d/'tone.wav'],120,1)
        self.p=json.loads(self.file.read_text())
        self.t=self.p['tracks']['tone']

    def test_reference_meter(self):
        self.assertAlmostEqual(a.loudness(self.x/.4),-.04,delta=.06)
        self.assertEqual(a.loudness(self.x*0),None)
        self.assertAlmostEqual(a.true_peak(self.x),.4,delta=.001)

    def test_post_fader(self):
        self.t['gain']=-6
        main.commit(self.file,self.p)
        engine.render(self.file,self.d/'one')
        v=a.read_audio(self.d/'one/tracks/tone.wav')
        np.testing.assert_allclose(v[:48000],self.x*a.amp(-6),atol=1e-6)
        np.testing.assert_allclose(v,a.read_audio(self.d/'one/mix.wav'),atol=1e-6)
        with self.assertRaises(ValueError):engine.render(self.file,self.d/'one')

    def test_automation_and_sends(self):
        self.t.update(gain=[[0,-20],[1,0]],output='music',sends={'parallel':-6})
        self.p['buses']={'music':{'gain':-6},'parallel':{}}
        main.commit(self.file,self.p)
        engine.render(self.file,self.d/'test')
        v=a.read_audio(self.d/'test/mix.wav')
        self.assertAlmostEqual(abs(v[25000:40000]).max(),.4*2*a.amp(-6),delta=.001)
        self.assertLess(abs(v[:500]).max(),.06)

    def test_key_when_solo(self):
        self.p['tracks']['key']=dict(file='tone.wav',mute=True)
        self.t['fx']=[dict(type='duck',key='key',threshold=-32,depth=6)]
        main.commit(self.file,self.p)
        engine.render(self.file,self.d/'duck',['tone'])
        v=a.read_audio(self.d/'duck/mix.wav')
        self.assertAlmostEqual(abs(v[30000:40000]).max(),.4*a.amp(-6),delta=.001)

    def test_guard_and_tail(self):
        self.t['gain']=20
        self.p['tail']=1
        main.commit(self.file,self.p)
        report=engine.render(self.file,self.d/'test',loop=True)
        self.assertEqual(report['mix']['frames'],96000)
        self.assertLessEqual(report['mix']['true_peak_dbtp'],-.99)

    def test_reject_bad_edit(self):
        before=self.file.read_bytes()
        self.t.update(fx=[{'type':'hp','hz':26000}])
        with self.assertRaises(ValueError):main.commit(self.file,self.p)
        self.assertEqual(before,self.file.read_bytes())

    def test_midi_and_macros(self):
        import mido,struct
        mid=mido.MidiFile(ticks_per_beat=480)
        tr=mid.add_track()
        tr.append(mido.Message('note_on', note=60, velocity=127))
        tr.append(mido.Message('note_off', note=60, time=240))
        mid.save(self.d/'note.mid')
        self.assertEqual(instrument.midi_notes(self.d/'note.mid',0),[[0,.5,60,1.]])
        xml=b'<root><meta name="Test"/><customcontroller><entry label="Space" v="0"/></customcontroller></root>'
        preset=self.d/'mock.fxp'
        preset.write_bytes(b'CcnK'+bytes(56)+b'sub3'+struct.pack('<I',len(xml))+bytes(24)+xml)
        data,info=instrument.patch(preset,{'Space':.25})
        self.assertEqual(info['macros']['Space'],.25)
        self.assertIn(b'v="0.25"',data)

    def test_neuro(self):
        import neuro
        t=np.arange(9601)/48000
        x=neuro.fm(90+10*t,.2+t)
        y=neuro.sweep(neuro.pair(x,x*.4),[(800+900*t,.5,4)])
        z=neuro.split_drive(neuro.comb(y,1.2+t))
        self.assertEqual(z.shape,(len(t),2))
        self.assertTrue(np.isfinite(z).all())
        self.assertGreater(z.std(),.02)

    def test_plugin(self):
        import os
        preset=os.environ.get('STEMDESK_TEST_FXP')
        if not preset or not instrument.BUNDLE.exists():
            self.skipTest('Requires Surge XT and STEMDESK_TEST_FXP')
        data,_=instrument.patch(Path(preset))
        x=instrument.synth(data,[[0,.5,68,.85]],48001,135)
        self.assertEqual(x.shape,(48001,2))
        self.assertGreater(x.std(),.001)

    def test_stack_freeze(self):
        self.t.pop('file')
        self.t.update(stack=dict(voices=[[0,.13,0],[21,.07,.7]],harmonics=[1,.25,.33],
                                 spread=[[0,.4],[2,1.5]],seed=42,glide=19),
                      notes=[[0,.5,60,.9],[.5,.5,62,1]])
        main.commit(self.file,self.p)
        frozen=Path(engine.freeze(self.file,self.d/'bounce')['project'])
        data,n=project.load(frozen)
        self.assertNotIn('stack',data['tracks']['tone'])
        live=engine.source(self.d,self.t,n,120)
        output=engine.source(frozen.parent,data['tracks']['tone'],n,120)
        self.assertGreater(live.std(),.005)
        np.testing.assert_array_equal(live,output)
        self.t['stack']['voices'][0][2]=2
        with self.assertRaises(ValueError):project.validate(self.file,self.p)

    def test_image(self):
        x=self.x.copy()
        x[:,1]*=-.4
        y=a.fx(x,dict(type='image',hz=3000,low=1.6,high=.5),135,{})
        np.testing.assert_allclose(x.mean(axis=1),y.mean(axis=1),atol=1e-6)
        self.assertGreater(y.std(),x.std()*1.4)

    def test_sweep(self):
        fx=dict(type='sweep',hz=[[0,5000],[.5,5000],[1,200]],q=[[0,.75],[1,1.5]])
        y=a.fx(self.x,fx,120,{})
        self.assertLess(y[-6000:].std(),y[6000:12000].std()*.01)
        self.t['fx']=[fx]
        project.validate(self.file,self.p)
        fx['hz'][0][1]=27000
        with self.assertRaises(ValueError):project.validate(self.file,self.p)

    def test_flat_frozen(self):
        result=engine.freeze(self.file,self.d/'immutable')
        for name in ['a','b']:engine.render(Path(result['project']),self.d/name)
        self.assertEqual((self.d/'a/mix.wav').read_bytes(),(self.d/'b/mix.wav').read_bytes())

    def test_effects(self):
        for typ in project.FX:
            conf={'type':typ,'wet':[[0,0],[1,1]]}
            if typ in ('bell','hp','lp','sweep','image'):conf.update(hz=1200)
            if typ=='duck':conf.update(key='dry')
            y=a.fx(self.x,conf,135,{'dry':abs(self.x[:,0])})
            self.assertTrue(np.isfinite(y).all(),typ)
            self.assertEqual(y.shape,self.x.shape)

if __name__=='__main__':unittest.main()
