# B5：发布体积实验

日期：2026-12-07。基线：`702d595`（v0.2.6）。

采用依赖 `opt-level="z"`、应用包 `glosyn` 保持 `"s"` 的配置。实测 EXE 减少 1,961,472 字节（1.87 MiB，8.39%）；保留 unwind、内嵌离线词典及现有图形/网络能力。没有升级依赖版本。

## 构建条件与体积

- Windows x64 MSVC，Intel i5-13500H、32 GiB 内存。
- rustc 1.100.1 / LLVM 23.1.5，Cargo 1.100.1。
- 同一源码、依赖版本、发布脚本、路径 remap、LTO、单 codegen unit 和 strip 设置；候选在隔离源码副本构建。
- 基线与裁剪版本的 lock 差异仅为 arboard 移除 image、objc2-core-foundation、objc2-core-graphics 三条依赖边。
- 表格记录本机实际 PE 文件大小，不使用历史 GitHub 产物替代同机基线；构建时间、调试测试 EXE 大小不作为发布大小。

| 配置 | EXE 字节 | MiB | 相对原基线 | 决定 |
| --- | ---: | ---: | ---: | --- |
| 原 `s` | 23,376,384 | 22.2935 | — | 比较基线 |
| 关闭 arboard 图片特性，仍用 `s` | 23,376,896 | 22.2939 | +512 字节 | 收紧未使用能力，不能宣称减包收益 |
| 裁剪后全量 `z` | 20,873,216 | 19.9063 | −10.71% | 热点变慢较多，不采用 |
| 裁剪后依赖 `z`、应用 `s` | 21,414,912 | 20.4229 | −8.39% | 采用 |

采用配置的 `.text` 从 15,484,928 降至 13,506,048 字节，`.rdata` 从 6,974,464 降至 6,951,936 字节，`.pdata` 从 663,040 增至 698,880 字节。整体收益主要来自代码生成。

把最终 Cargo.toml 复制到隔离副本后，移除临时 opt-level 环境变量再次使用发布脚本构建，EXE 仍为 21,414,912 字节；所有受版本管理源码与最终工作区一致。文件大小可复现不代表 PE 时间戳或 PDB 标识逐字节可复现。

实际依赖树显示，GPUI 在 Windows 下明确启用了多种图片解码器；应用本身关闭 image 默认特性不会去掉这些传递特性。没有为裁剪它们维护 GPUI 分叉。组件资源已经使用默认图标集合与按需选取的应用图标，没有嵌入全量图标库。

cargo-bloat 0.12.1 在 MSVC 下会强制 `strip=false`、开启 debug。读取原发布 PDB 仅得到 161 个公共代码地址和 583 个精确过程长度，大部分 Rust 符号已消失；不能将地址空隙误算成某个函数或 crate 的大小。因此不提供失真的 crate 排行。

## 性能与取舍

停止并行编译后，以三个 Release 测试 EXE 交错运行 7 轮，每轮为新进程；函数稳态部分每轮采样 21 次。下表为 7 轮中位数，单位 ms。

| 边界 | `s` | `z` | 依赖 `z`、应用 `s` |
| --- | ---: | ---: | ---: |
| 首次英文查词（含内嵌词典加载） | 62.57 | 67.97 | 66.04 |
| 首次反向索引/查词 | 78.18 | 107.48 | 93.36 |
| 已加载的英文查词 | 0.00504 | 0.00713 | 0.00569 |
| 4,000 字结果文本派生 | 0.2160 | 0.2650 | 0.2291 |
| 18,000 字结果文本派生 | 0.8312 | 1.3745 | 1.0621 |
| 18,000 字不变结果的缓存同步 | 0.000635 | 0.000739 | 0.000674 |

18,000 字派生的每轮 P95 中位数为 0.985 / 1.602 / 1.528 ms。采用配置增加约 0.23 ms 的派生中位耗时、约 15.18 ms 的首次反向索引耗时，换取 8.39% 减包。它不是所有路径都更快。

基准进程的采样峰值工作集分别约 40.07 / 40.64 / 39.44 MiB，只代表词典和文本基准，不代表整个桌面应用内存。

原生剪贴板恢复/设置场景各运行 3 轮，启动进程到第一张稳定截图的中位数分别为 753 / 691 / 732 ms，均通过。该指标包含测试等待及截图开销，也不是机器冷启动或帧耗时。没有把文本派生耗时包装成完整 Markdown 排版、GPU 渲染或整窗 P95。

## 故障边界与属性测试

- 扩展原有独立剪贴板子进程测试：64 组随机 Unicode 文本、HTML、二进制注册格式，经真实备份/临时复制/恢复后必须保持原内容；Unicode 文本排除 Win32 字符串终止符 NUL。原有空元数据格式回归保留。
- 生成用例与原有用例共用一个隔离子进程，避免多个默认命名窗口站互相干扰；没有操作用户当前剪贴板。
- 新增 48 组后台查词任务序列属性：panic 必须返回明确错误、释放并发许可，后续正常任务必须成功；最终追加成功任务防止只验证错误而遗漏恢复。
- 新增手动 Release 基准测试，只有显式指定 `--ignored --exact` 才运行，不在 CI 中断言毫秒阈值。
- `panic=abort` 未采用：历史线程退出时的 flush 通知、音频捕获异常、Tokio 后台查词错误传播均依赖 unwind；不能为减包取消这些恢复边界。

本批未复现新的产品数据错误；没有为了“修 bug”改动无证据的问题。修正的是属性测试隔离方式，正式改动集中于依赖与发布优化配置。

## 验证与限制

- Debug 全量：159 passed，5 ignored；Clippy、fmt、diff 检查通过。
- 三种 Release 配置均为 159 passed，5 ignored；5 项为 4 个原生交互测试和 1 个手动基准。
- 原生剪贴板恢复与快捷键设置在 Debug 和三种 Release 配置中通过，截图已人工检查。
- 完整面板拖动、设置最小化、隐藏划词测试在当前桌面分别遇到 SetCursorPos 失败、输入无效、焦点变化/取消，未通过。裁剪前测试程序也复现了最小化失败。本批不把这三项记为通过，也没有改断言掩盖失败。
- Windows 对 `.measure` / `.audit-target` 中 EXE 的运行权限限制曾导致临时文件、窗口站访问失败；同一哈希的测试 EXE 放在项目 `target/b5-verification` 后全部自动测试通过。相关环境失败种子仅留在测量目录，不作为产品回归提交。
- 三种产物的内嵌 gzip 词典、深浅色图标、托盘图标逐字节存在性检查通过；本批没有验证所有在线翻译服务的真实额度与网络路径。

## 复现

```powershell
# 正式采用的发布配置；输出 target/release/glosyn.exe。
./scripts/build-release.ps1

# 全量自动测试。
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings

# Release 文本/词典基准：单独运行，确保此时没有并行编译。
cargo test --release --locked ui::markdown::tests::measure_release_text_and_dictionary -- --ignored --exact --nocapture --test-threads=1

# 后台 panic 恢复属性及真实剪贴板生成测试。
cargo test --locked failed_background_queries_report_errors_and_release_capacity
cargo test --locked selection::tests::clipboard_backup_restores_text_with_an_empty_registered_format -- --exact --nocapture
```

A/B 时在独立副本中统一修改两处 profile：全 `s` 为 release 与 package 均 `s`，全 `z` 为两者均 `z`，采用配置为 release `z` / package `s`。仅设置 `CARGO_PROFILE_RELEASE_OPT_LEVEL` 不会覆盖 package 的 `s`，不能据此声称测了全量 `z`。每个候选保留发布脚本的路径 remap，分开保存产物，实际测量时停止编译，交错启动测试进程。

本机原始证据保存在 Git 忽略的 `.measure/b5/`：`pe-comparison.json`、`performance.csv`、`performance-summary.json`、`native-performance.csv`、`build-environment.json`、构建及测试日志。该目录的工具和测量数据不进入发布包。
