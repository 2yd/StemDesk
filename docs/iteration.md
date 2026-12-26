# 快速迭代

## 决定是否写回

| 目的 | 用法 | 工程 |
|---|---|---|
| 已决定修改参数，渲染后写回 | `desk iterate FILE --edit JSON --compare A -o B` | 成功改动返回 backup 和 rev |
| 只比较现有结果 | `desk report B --compare A [--track ID] [--fx FX]` | 只读，不渲染 |
| 同一个起点试听多个方案 | `desk batch-ab FILE --variants JSON -o DIR` | 只读，输出一组 A/B 文件 |

使用 `get` 读出 result.rev，以 `--if-rev REV` 传给 iterate 或 batch-ab。两者都接受 `--file edits.json` 或 `--file -` 从标准输入读取参数。iterate 接收一个与 edit 相同的点路径赋值对象，batch-ab 接收这些对象组成的数组。批量方案按输入顺序编号，每次从同一份原文开始，不叠加之前的修改。

两种试听命令默认 preview，支持 `--focus ID`、`--bars 3..5` 或 `--section NAME`、`--fast-range`、`--clap-path`、`--cache-dir`、`--cache-mib` 和 `--no-cache`。使用新目录，省略 -o 时自动在 takes 下创建带时间戳的目录。

## 节省上下文

```sh
desk examples neuro-bass -o bass.json
desk render bass.json --preview -o dry
desk iterate bass.json --edit '{"tracks.Bass.fx.grit.drive":8}' --compare dry --focus Bass -o driven
desk report driven --compare dry --track Bass --fx grit
```

传保存好的目录或 report.json 只需渲染新版本。没有比较目标时返回常规摘要。特殊值 `--compare previous` 会临时渲染当前磁盘上的工程再比较，不查找最近的输出目录。若需要逐轨分析，加 `--mix-only`。最终导出使用 render。

iterate 持有工程编辑锁，校验与渲染通过后保存原文快照并替换工程。失败时不会把候选修改写回。可以用 `desk restore FILE BACKUP --if-rev REV` 撤销。外部编辑器不遵守锁，写回前会重新核对文件。输出目录和工程是两次单独发布，写回阶段冲突或失败可能留下已完成的试听结果。

## 如何读变化量

- 数值为新值减基准，保留至多三位小数。报告只含选定指标的变化，空对象不代表两个 WAV 相同。总混返回综合响度、真峰值、RMS、安全衰减，以及绝对变化至少 0.10 dB 的频段相对电平。低频单声道安全标志和警告有变化时返回新状态。
- `--focus` 或报告的 `--track` 追加效果器遥测，按 ID 配对。新增和移除分别标为 added、removed。两边都有完整分轨分析时也比较该通道 RMS。单独查询一个效果器时仍保留总混变化。详情在各自的 report.json 中。
- 要求起始 BPM、采样率、小节范围、帧数和循环模式相同。预热时长不同时标注 preroll_changed。仍需自行保证比较内容和速度图相同。比较数据来自配平前的原始渲染。

## 批量试听

```sh
desk batch-ab bass.json --variants '[{"tracks.Bass.fx.grit.drive":5},{"tracks.Bass.fx.cut.hz":45}]' --focus Bass -o sweep
desk report sweep/v2 --compare sweep/base --track Bass
```

- sweep/base 和 sweep/v1、sweep/v2 包含原始预览、设置和报告。sweep/batch.json 保存方案和摘要。sweep/v1.wav、sweep/v2.wav 各自播放基准、0.5 秒静音、该方案，使用与 desk ab 相同的响度与真峰值处理。响度在每对内匹配，不同文件的播放电平可能不同。
- 批次内复用基准音频及其响度。除磁盘缓存外，最多保留 256 MiB 处理后 PCM 引用，批次结束释放。此限制不代表进程总内存。关闭缓存会跳过节点复用。磁盘默认预算仍为每目录 1024 MiB，详见[缓存说明](cache.md)。
- 批次先写临时目录，任一方案无效时不发布半成品，已算出的缓存仍可能复用。需要严格固定第三方音源时先 freeze。选中方案后将 batch.json 中对应的赋值对象传给 iterate 或 edit，并带上批次返回的 rev。
