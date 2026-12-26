# 缓存与区间渲染

## 估算和定位

```sh
desk explain-cache song.json --changed Bass
desk explain-cache song.json --changed Kick --source
desk cache stats song.json
desk report takes/a --timing
desk cache prune song.json --max-mib 512
```

每个双声道帧含两个 f64 数值，共 16 字节。48 kHz 下每条缓冲每分钟约 44 MiB。23 秒、28 个推子后节点约 472 MiB。如再存 19 份干声，同样时长就会多用约 320 MiB。原始音频可能是单声道、压缩或低位深，文件大小不能直接代表缓存占用。

- dry 存乐器、采样器和插件的干声。音频片段直接引用已有素材，跳过干声缓存，文件内容仍参与下游键计算。source_misses 统计实际计算的干声，包括这些片段。
- processed 存轨道、总线和 master 的处理结果及遥测。需要推子前信号时额外存一份。latency 存插件延迟与尾音信息。
- 调整增益或效果器会更换本节点和依赖它的处理结果。轨道干声发送与干声侧链可复用。改变音符、音源或素材还会影响干声依赖。改变区间、速度图、块长或采样率可能产生整套新键。未淘汰的旧键在撤销后仍可命中。
- explain-cache 对当前完整路由估算 PCM 大小，忽略延迟补偿、文件头与遥测。affected 假定拓扑和延迟不变，预测依赖范围，实际命中数以渲染结果为准。timing_ms 分列素材解码、图执行与缓存、裁剪和峰值保护及清理、编码、回读分析。旧报告的时间表为空。cache.elapsed_ms 包含前两项。
- 第三方音源重新计算时可能不同。需要固定演奏时使用 freeze，缓存不能替代保存工程与分轨。

## 容量和清理

同目录工程共用 `.stemdesk-cache`。使用自定义根目录时改用 `desk cache stats --cache-dir DIR`。统计范围是当前版本内符合命名规则的条目，按文件字节数计量，不含临时文件、其他版本和文件系统开销。

`render`、`view` 和 `freeze` 每次默认使用 1024 MiB 预算。传 `--cache-mib 512` 只改变本次。单次新写入受预算约束，结束时按最近使用时间清理至目标值。缓存读命中刷新修改时间。并发写入、清理失败或渲染过程中旧文件尚在时可能超出目标。只读目录和文件系统时间精度会影响淘汰顺序。大工程可能只有部分节点能缓存。

`--no-cache` 或 `--cache-mib 0` 跳过读写和清理。手动 prune 默认只预估，确认后加 `--apply` 才移除选中的条目，`--max-mib 0 --apply` 选择全部合规缓存。清理仅处理当前版本、分层路径和文件头匹配的文件，跳过符号链接、临时文件和检查时发生变化的条目。不要把缓存目录当作音频素材库。

## 比较同一区间

```sh
desk render song.json --preview --bars 3..5 --fast-range -o takes/sketch
desk report takes/sketch --timing
desk render song.json --preview --bars 3..5 --safety-gain-db -1.5 -o takes/check
```

普通音频片段按绝对帧定位。有效果器时默认保留历史预热。快速模式估算效果器预热，最多 4 小节且不超过 8 秒，也可改用 `--preroll-bars N` 指定。重叠音符仍可能需要更长预热。快速模式减少 DSP 计算，未命中时仍会解码完整素材。调制、延迟和混响可能与整段不同。

区间峰值与全曲可能不同。把全曲摘要的 safety_gain_db 传给区间渲染可统一衰减，若超过工程安全上限会进一步衰减。检查实际输出值。即使配平，前瞻、区间末端补零、抖动和尾音也可能产生差异。严格逐样本比较时请从同一次完整渲染中裁剪。
