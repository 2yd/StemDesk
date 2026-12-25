# StemDesk

可由终端或 agent 操作的离线音频工作站。工程是可比较的 JSON。支持多轨混音、包络自动化、内置振荡器、MIDI、分组与发送、响度匹配 A/B 和版本回退。

## 快速开始

使用 Python 3.11 和 uv，在仓库根目录运行。音频和内置合成器可独立工作。可选的 Surge XT 桥接需要 macOS、CLAP 版 Surge XT 和 clang++。

```sh
./setup
./desk check examples/tone.json
./desk render examples/tone.json -o takes/one
./desk analyze takes/one/mix.wav
.venv/bin/python -B -m unittest discover -s tests
```

每次渲染使用新目录。可设置 STEMDESK_PYTHON 指向已装依赖的 Python 解释器。可选插件集成测试接受环境变量 STEMDESK_TEST_FXP 指向本地可信音色文件。

## 改动和回退

```sh
./desk save examples/tone.json dry
./desk set examples/tone.json tracks.Tone.gain -3
./desk diff examples/tone.json dry
./desk render examples/tone.json --solo Tone -o takes/two
./desk ab takes/one/mix.wav takes/two/mix.wav -o takes/ab.wav
./desk restore examples/tone.json dry
```

用 `./desk init session.json kick.wav bass.wav --bpm 174 --bars 16` 从本地分轨建工程。用 `./desk freeze session.json -o frozen` 冻结合成器与音频源。

## Bass 合成扩展

`src/neuro.py` 是可从 Python 工程脚本调用的 DSP 模块。用 `fm` 生成相位调制波形，`sweep` 处理移动共振峰，`comb` 创建梳状滤波，`split_drive` 做三频段过采样失真。采样率为 48000 Hz，立体声数组维度为帧数 × 2。调用示例见 `tests/test_desk.py` 的 `test_neuro`。这些函数在制作音频轨时调用，JSON 混音工程仍使用下面列出的内置效果。

## 工程格式

- 顶层 `format` 为 1，`bpm` 固定，`bars` 是 4/4 小节数，`tail` 为秒。`tracks`、`buses` 是按 ID 命名的对象，`master` 是总输出。ID 用英文字母、数字、下划线和连字符，以字母或数字开头。
- 音频轨使用 `file` 和可选的 `start` 起始拍。路径相对于工程文件。支持单声道和双声道 WAV、FLAC 等 libsndfile 可读格式，导入时重采样到 48 kHz。改变 BPM 不会拉伸音频。
- 乐器轨使用 `patch` 指向 Surge XT 的 .fxp，再指定 `midi` 和可选的 `midi_track`，或直接写 `"notes": [[0,1,60,0.8]]`，四个数依次为起始拍、时长拍、MIDI 键号、力度。导入按工程 BPM 播放音符，不读 CC、弯音和速度变化。
- 信号依次经过轨道 `fx`、`gain`、`pan`，再到 `output` 指定的分组或主输出。`sends` 为推子后并联发送，值为 dB。总线只汇入主输出，暂不支持嵌套。Solo 和静音不移除作为侧链触发器的原始轨。
- 各级均可用 `fx` 数组，按顺序串联。未指定 wet 时，room 和 delay 默认 0.18，其余为 1。

| type | 参数 |
|---|---|
| hp、lp、bell | hz，bell 另有 db 与 q |
| gain、width | db 或 amount，宽度 1 为原宽度 |
| compress、duck | threshold、depth 单位 dB，ratio、attack、release，时间为毫秒。duck 还需 key 指向触发轨 ID |
| saturate | drive 和 trim，单位 dB |
| delay | beats、feedback、pingpong |
| room | seconds，固定种子的合成房间脉冲响应 |

## 0.2 合成与自动化
- 乐器 stack 可以替代 patch，搭配 midi 和 midi_track 或 notes。voices 的每一行依次为音分、线性增益、声像（−1 到 +1）。harmonics 从基频起列出正弦分量的相对振幅。合成时按最高瞬时频率截掉过高的泛音。seed 固定起始相位随机序列，spread 控制音分间距倍率并接受拍点自动化。attack、decay、release 和 glide 使用毫秒，sustain 使用线性比例，bend、drift 使用音分。滑音只用于相邻、间隙小于 35 毫秒的音符，适合单音旋律。
- 效果 sweep 是两级串联低通，hz 与 q 支持固定值和拍点曲线。第一级 Q 为 0.87，第二级 Q 可调。控制步长 1 毫秒，自动化为线性插值。建议平滑变化。
- 效果 image 只处理左右声道之差。hz 设置分频点，low 和 high 调节两段宽度。两者默认均为 1。采用离线双向滤波，折叠单声道时两侧的变化相消。

渲染采用 48 kHz 立体声浮点处理。分轨和总线以 32 位浮点存储，总混以 24 位 PCM 保存。真峰值通过 4 倍重采样估计，响度为带门限的 K 加权测量。引擎在内存中处理短工程，外部乐器仅支持 Surge XT CLAP。只加载可信预设。
