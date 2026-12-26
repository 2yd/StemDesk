# StemDesk

面向 AI Agent 的离线 CLI DAW。工程使用声明式 JSON，Rust 引擎负责校验、编译、增量渲染与分析。默认每次只向 stdout 返回一行 JSON，完整的渲染数据保存在输出目录中。

## 快速开始

在 Linux、macOS 或 WSL2 中安装 Rust 和 Cargo，然后在仓库根目录执行以下命令。测试环境使用 Rust 1.101.0。内置音源的示例无需安装插件。

```sh
./setup
./desk check examples/tone.json
./desk view examples/tone.json
./desk render examples/tone.json --preview -o takes/first
./desk report takes/first --track master
```

`./setup` 运行 Release 构建，`./desk` 通过 Cargo 运行 Rust CLI。频繁调用时建议直接使用编译出的二进制，默认在 `target/release/desk`。Windows 可直接用 `cargo build --locked --release -p stemdesk-cli` 和 `target\release\desk.exe`。每次渲染指定一个新目录。旧 Python 原型不参与构建。

## 只用二进制上手

下文的 `desk` 指编译出的可执行文件。Agent 可先读 [AGENTS.md](AGENTS.md) 或运行 `desk guide`。只查需要的字段，避免把完整 Schema、工程或试听页读进上下文。

```sh
desk guide
desk list fx
desk list instruments
desk list nodes
desk describe compress attack
desk describe node.fm_osc
desk examples
desk examples neuro-bass -o bass.json
desk render bass.json --preview --focus Bass -o takes/bass
desk report takes/bass --timing
```

`describe NAME [FIELD]` 读取 format 2 的字段、类型和默认值。Param 可自动化，SignalOrParam 还接受模块节点 ID。遇到同名对象用 `fx.width`、`node.width`、`instrument.clap` 等前缀。参数单位、常用范围、用途与示例由提示表补充，跨字段约束以 check 为准。用 `list types` 找到嵌套类型，再按需 `describe LfoSpec` 或 `schema --type LfoSpec`。

[三个可运行的音色与混音练习](docs/cookbook.md) 包括 FM Bass、并行失真、侧链与自动化。示例内置，无需源码或插件。

## 查看工程

`./desk view song.json` 渲染并生成同目录的 `song.html`。用浏览器打开即可离线播放、独听轨道和总线、切换音符与波形、查看音源、效果器和路由。空格播放或暂停，L 循环，Esc 返回总混。

可用 `desk view song.json --only Lead,Room` 只嵌入指定轨道或总线和完整总混，`--only master` 只保留总混。工程仍按完整路由渲染。用 `-o views/song.html` 指定位置。再次运行会更新已有的 StemDesk 页面，保留其他 HTML 文件。支持 `--no-cache` 和 `--clap-path`。生成时需要工程素材和插件，查看时无需安装 StemDesk。文件内含完整的 24 位总混 WAV 和 16 位 FLAC 试听分轨，大型工程文件会较大。独听如需降低峰值，轨道详情会标出衰减量。

## 快速迭代与批量 A/B

```sh
desk examples sidechain -o song.json
desk render song.json --preview -o takes/a
desk iterate song.json --edit '{"tracks.Pad.fx.pump.depth":6}' --focus Pad --compare takes/a -o takes/b
desk report takes/b --compare takes/a --track Pad --fx pump
desk batch-ab song.json --variants '[{"tracks.Pad.fx.pump.depth":4},{"tracks.Pad.fx.pump.release":95}]' --focus Pad -o takes/ab
```

`iterate` 成功后修改工程并返回可恢复的快照 ID。已有上一版时直接传目录。没有保存上一版时可用 `--compare previous` 临时多渲染一次。批量 A/B 保持原工程不变，生成响度配平的 `v1.wav`、`v2.wav` 等，每份都先播放同一基准。详见[增量报告、缓存和失败处理](docs/iteration.md)。

## Agent 工作流

先用 `check` 获取全局结构，再用 `get` 查询所需参数。使用 `edit` 一次提交多项修改，验证后再决定是否恢复。以下示例操作临时副本。

```sh
cp examples/tone.json session.json
./desk save session.json dry
./desk get session.json bpm tracks.Tone.sends.Room
./desk edit session.json --ops '{"tracks.Tone.gain":-3,"tracks.Tone.sends.Room":-12}'
./desk render session.json --preview --focus Room -o takes/test
./desk diff session.json dry
./desk restore session.json dry
```

对于 format 2 工程，建议为效果器显式指定稳定的 `id`。下面的示例需要 Surge XT、Surge XT Effects 和 [工程中引用的本地预设](examples/showcase-v2.json)。只加载可信的插件和预设。即使缺少这些文件，也可以执行 `show` 和 `get`。

```sh
cp examples/showcase-v2.json song.json
./desk check song.json
./desk get song.json tracks.NeuroBass.gain tracks.NeuroBass.fx.sc_duck
./desk render song.json --section drop --mix-only --focus NeuroBass -o takes/before
./desk set song.json tracks.NeuroBass.fx.sc_duck.depth 6
./desk render song.json --section drop --mix-only --focus NeuroBass -o takes/after
./desk report takes/after --track NeuroBass --fx sc_duck
```

### 读取与编辑

| 命令 | 行为 |
|---|---|
| `check FILE` | 校验工程、素材和路由，返回轨道、总线、段落和时长 |
| `get FILE PATH...` | 返回 `result.values` 和工程内容版本 `result.rev`。只读取文件中实际存在的值 |
| `show FILE [--track ID 或 --bus ID]` | 读取原始工程字段。加 `--ir` 查看已校验、展开的编译结果 |
| `schema --type duck` | 获取一种 FX 的 Schema 和依赖定义。也可指定 `TrackSpec` 等类型。用 `schema -o project.schema.json` 导出完整 Schema |
| `set FILE PATH VALUE` | 改一项。值为 JSON，字符串要保留 JSON 双引号。允许新增末级字段 |
| `edit FILE --ops JSON` | 用路径到值的 JSON 对象批量赋值。所有目标都以修改前的版本解析，重叠路径会被拒绝 |
| `patch FILE --ops JSON` | RFC 6902 JSON Patch，使用 JSON Pointer 和数组下标。缺省字段用 add。加 `--merge` 使用 RFC 7396 |
| `save / history / diff / restore` | 保存原始文件快照、列出历史、查看结构变化或恢复原始文本。可用标签或快照 ID |

- `edit` 和 `patch` 还接受 `--file edits.json` 或 `--file -` 从 stdin 读取。处理复杂字符串时优先使用文件输入。
- 点路径支持数组下标和命名 FX。省略 ID 的 format 2 效果器可用编译器生成的名字，如 `hp_0`。第一次按这个名字修改参数会将 ID 写入文件。此前重新排序可能改变生成的名字。键名包含点时用 JSON Patch。
- `set`、`edit`、`patch` 和 `restore` 支持 `--if-rev REV`。用上次 `get` 的 `result.rev` 防止基于过期状态写入。多个 desk 写进程共享工程锁。外部编辑器不参与此锁。
- 修改后进行整体验证，失败不覆盖工程。成功改变文件时，`result.backup` 是写入前的快照 ID，`result.rev` 是新内容的版本。只修改已有标量时保留其他字段原文。移除字段或改变数组长度可能重排相应容器。

### 渲染与诊断

| 选项 | 用途 |
|---|---|
| 默认 | 输出 mix.wav、分轨、总线、report.json 和 settings.json。stdout 返回路径、总响度、真峰值、低频单声道安全标记、保护增益、警告和缓存统计 |
| `--preview` | 快速比较。保留相同的混音处理和 FX 遥测，跳过分轨导出、分轨及总线分析、掩蔽分析、逐小节统计和峰值归因。报告标记 `preview: true` |
| `--mix-only` | 不导出分轨 WAV，保留完整分析 |
| `--focus ID` | 在摘要中附加指定轨道、总线或 master 的 FX 遥测 |
| `--section NAME` 或 `--bars START..END` | 局部渲染，按小节编号从 1 开始，结束边界不包含在内 |
| `--full` | 将完整报告同时返回 stdout。`--verbose-report` 另启各轨逐小节数据 |
| `--no-cache` | 禁用缓存。第三方插件可能在重复计算时产生差异，做严格 A/B 比较时可先用 `freeze` 固定音源 |

用 `report DIR` 读取已保存的摘要。用 `report DIR --track ID` 查看单轨分析，或加 `--fx ID` 获取单个效果器的遥测。预览中未计算的轨道分析需要重新执行普通渲染。用 `analyze FILE --full` 查看包括频段数据的独立音频分析。

### 缓存和迁移

- `desk cache stats song.json` 查看占用。默认同目录共享 1024 MiB 预算，按最近使用清理。用 `--cache-mib N` 调整本次预算。音频片段跳过干声缓存，乐器音源与处理节点仍保留 f64 精度。
- `desk cache prune song.json --max-mib 512` 先估算，追加 `--apply` 执行。使用 `desk explain-cache song.json --changed Lead` 预测处理链受影响的节点，改动音源时加 `--source`。
- `--fast-range` 加快片段试听，可能改变有状态效果器的声音。用 `--safety-gain-db` 复用整段衰减，安全上限优先。详见[缓存、计时和区间比较](docs/cache.md)。
- `desk migrate old.json --dry-run` 检查 format 1 到 2 的迁移，`desk migrate old.json -o new.json` 在同目录写入新文件。补齐效果器 ID，保留旧 room 的 conv 模式与 delay 的最长延时。仅当两份工程在当前引擎上编译结果一致才写入。不会覆盖已有文件，也不保证与早期 Python 引擎逐样本相同。

### 程序接口

成功退出码为 0，stdout 包含 `{"ok":true,"result":...}`。全局 `--pretty` 启用缩进。失败时 stderr 返回带 `code` 和 `error` 的 JSON，命令行解析失败退出码为 2，执行失败为 1。`--help` 和 `--version` 返回人类可读文本。

- `REV_CONFLICT` 时重新读取受影响的路径，按最新值重新判断。
- `PARAM_OUT_OF_RANGE` 包含 `field`、`expected` 和 `actual`。单项 set 还返回 `path`。
- `PATH_NOT_FOUND` 时先查看父对象。通过 `PATCH_FAILED` 的 `operation` 和 `path` 定位失败的 JSON Patch 操作。

## 开发

```sh
./scripts/verify         # 格式和 Agent CLI 回归
./scripts/verify --full  # 格式、严格 Clippy 和工作区测试
```

当前命令参数以 `./desk --help` 与各子命令的帮助为准。
