# 三个不需要插件的练习

示例随二进制发布。每次给渲染指定新目录，`examples -o` 不覆盖文件。示例使用 format 2，小节从 1 开始，音符与自动化的拍数从 0 开始。下列命令在空目录运行，假定 desk 在 PATH 中。对已有工程操作时，先读取当前值，用 `--if-rev` 检查版本。

## 调 FM Bass 的颗粒感

```sh
desk examples neuro-bass -o bass.json
desk describe node.fm_osc index
desk get bass.json tracks.Bass.modular.nodes.fm.index
desk render bass.json --preview -o bass-a
desk edit bass.json --ops '{"tracks.Bass.modular.nodes.fm.index.lfo.depth":0.35,"tracks.Bass.fx.grit.drive":3}'
desk render bass.json --preview --focus Bass -o bass-b
desk ab bass-a/mix.wav bass-b/mix.wav -o bass-ab.wav
```

调制指数决定边带强弱。减小 LFO 深度，亮暗变化会收窄。单独改 `tracks.Bass.modular.nodes.teeth.delay_ms` 可控制梳状滤波的凹口间距，短延迟会把间距拉大。用 `describe comb` 查反馈范围。要比较单个变量，可以把这次 edit 拆成两轮。

## 保留低频的并行失真

```sh
desk examples parallel-distortion -o dirt.json
desk explain-cache dirt.json --changed Dirt
desk render dirt.json --preview -o grit-a
desk set dirt.json buses.Dirt.gain -18
desk render dirt.json --preview -o grit-b
desk view dirt.json --only Clean,Dirt
```

Clean 直达总混，同时发送给 Dirt。回路依次高通、折叠失真、低通。用回路推子控制混入量。听低频变薄时，先独听 Clean，再提高回路高通频率，并检查总混的 `sub_mono_safe`。

## 侧链与滤波自动化

```sh
desk examples sidechain -o pump.json
desk describe duck
desk get pump.json tracks.Pad.fx.pump tracks.Pad.fx.open.hz
desk edit pump.json --ops '{"tracks.Pad.fx.pump.release":95,"tracks.Pad.fx.open.hz":[[0,300],[2,1800],[3.9,600]]}'
desk render pump.json --preview --focus Pad -o pump-a
desk report pump-a --track Pad --fx pump
```

Pulse 的干声触发 Pad 衰减。缩短 release 可使音量更早回升。要调整触发强弱，改 threshold 或 Pulse 音源，改 Pulse 的推子不会改变干声侧链。Air 作为返回使用全湿混响，发送电平控制空间比例。

更复杂的自动化见 `desk describe AutomationCurve`、`desk describe Breakpoint`、`desk describe LfoSpec`。在 JSON 中用 `{"lfo":{"shape":"sine","rate":{"beats":2},"center":800,"depth":300}}` 替换低通 hz，可以得到 500 至 1100 Hz 的周期扫频。
