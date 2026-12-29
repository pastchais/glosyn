# Glosyn 开发与发布

[中文使用指南](guide.zh-CN.md) · [English user guide](guide.md) · [更新日志](../CHANGELOG.md) · [项目首页](../README.zh-CN.md)

## 从任务找代码

| 任务 | 入口与职责 |
| --- | --- |
| 启动与常驻 | [main.rs](../src/main.rs) 解析启动参数。[resident.rs](../src/resident.rs) 管理托盘、热键和界面进程，[ipc.rs](../src/ipc.rs) 定义进程间消息，[desktop.rs](../src/desktop.rs) 管理 GPUI 窗口生命周期 |
| 界面与交互 | [ui](../src/ui/) 包含浮窗、设置、截图、贴图和引导。[app.rs](../src/app.rs) 管理应用状态，[app](../src/app/) 实现本机模式、截图和替换流程 |
| 划词与写回 | [trigger.rs](../src/trigger.rs) 识别手势。[selection.rs](../src/selection.rs) 读取选区并管理剪贴板。[目标校验](../src/selection/replacement.rs)负责控件和范围，[格式保护](../src/app/replacement/protection.rs)负责译文内容 |
| 翻译与查词 | [translate](../src/translate/) 包含服务适配、分段、场景、缓存、双语和词典。[slash.rs](../src/slash.rs) 解析输入命令，[ocr.rs](../src/ocr.rs) 调用本机文字识别 |
| 设置与数据 | [config.rs](../src/config.rs) 管理默认值和目录迁移，[keys.rs](../src/keys.rs) 访问 Windows 凭据管理器，[history.rs](../src/history.rs) 维护历史快照和增量日志，[anki.rs](../src/anki.rs) 对接本机 AnkiConnect |
| 更新与恢复 | [updater.rs](../src/updater.rs) 负责检查、下载和安装。[updater](../src/updater/) 包含归档读取、校验清单验签、进程交接和会话状态 |

### 离线词典

Cargo 执行 [build.rs](../build.rs)，调用[词典编译器](../src/translate/dictionary/compiler.rs)把 [ECDICT 源数据](../assets/ecdict.csv.gz) 转为 `OUT_DIR/ecdict.bin`。[运行时词典](../src/translate/dictionary.rs)把它嵌入可执行文件，并按需加载外置词库。

- [format.rs](../src/translate/dictionary/format.rs) 定义二进制布局、格式版本、分块上限和拼写候选掩码。修改格式时同步检查编译器、读取器及损坏输入测试。
- [columns.rs](../src/translate/dictionary/columns.rs) 统一内嵌编译和外置词库的音标、释义列识别，兼容两列、三列、标准 ECDICT 和自定义表头。
- [terms.rs](../src/translate/dictionary/terms.rs) 提供词性解析、查词清理和反查索引规则。内置词库、外置词库和覆盖词条共用这些规则。
- [assets](../assets/) 还包含应用图标、托盘资源和文档截图。根目录的 [CHANGELOG.md](../CHANGELOG.md) 同时供[应用内更新说明](../src/ui/whats_new.rs)和发布工作流读取。

## 本地运行与检查

使用 Windows x64、Rust stable MSVC、Visual Studio C++ 构建工具、Windows SDK 和 PowerShell 7。[Cargo.toml](../Cargo.toml) 声明最低 Rust 版本和发布配置，[Cargo.lock](../Cargo.lock) 锁定依赖。以下命令从仓库根目录执行。

打开调试版设置窗口。已有常驻实例时，先从托盘退出，避免启动请求转交给已运行的版本。

```powershell
cargo run --locked -- --settings
```

[Windows CI](../.github/workflows/ci.yml) 在 `main`、`dev` 分支推送和以这两个分支为目标的拉取请求上执行以下检查，并提供预览版 EXE 和校验清单。

```powershell
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
./scripts/build-release.ps1
```

### 定向回归

在 `cargo test --locked` 后加过滤词即可缩小范围。核对输出中的实际运行数量。[属性测试回归样本](../proptest-regressions/)用于重放历史失败输入，应随测试一起保留。

| 涉及的改动 | 过滤词 |
| --- | --- |
| 内嵌词典、外置词条、格式边界 | `translate::dictionary::tests::` |
| 多字节字符与流式传输边界 | `model_stream_preserves_unicode_across_sse_and_transport_boundaries` |
| 繁忙状态下的查询和设置草稿 | `blocked_translation_actions_preserve_the_displayed_result_and_can_retry`、`deferred_settings_save` |
| 控件定位、写回策略与格式 | `selection::replacement::tests::`、`app::replacement::tests::` |
| 更新、验签与应用内更新日志 | `updater::`、`ui::whats_new::tests::` |

桌面交互、系统 OCR 和性能基准中有需要独占进程或本机组件的测试。先列出这些用例，按完整名称逐个启动。原生窗口回归需要交互式桌面。性能测量与全量测试分开运行，避免争用系统热键和剪贴板。

```powershell
cargo test --locked --bin glosyn -- --ignored --list
cargo test --locked desktop::tests::native_panels_and_tray_lifecycle -- --ignored --exact --nocapture --test-threads=1
cargo test --release --locked ui::markdown::tests::measure_release_text_and_dictionary -- --ignored --exact --nocapture --test-threads=1
```

## 构建目录与清理

| 位置 | 内容与生命周期 |
| --- | --- |
| `target/release/glosyn.exe` | [发布构建脚本](../scripts/build-release.ps1)指定仓库内的 `target`，统一路径映射和链接参数 |
| `dist/` | CI 与发布工作流暂存可下载文件。可按版本清理旧 ZIP、EXE 和同批校验清单 |
| `.audit-target/`、`.measure/` | 本地审计与测量资料。可能同时包含独立工作树、补丁、脚本和测试结果，按具体构建目录清理 |

普通 Cargo 命令可能使用 `CARGO_TARGET_DIR` 指向的共享缓存。先核对路径。清理本项目的 Release 缓存时，指定仓库内的目录和构建配置，预览后去掉 `--dry-run` 执行。

```powershell
(cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json).target_directory
cargo clean --locked --target-dir ./target --release --dry-run
```

## 发布 Windows x64 版本

1. 核对 `Cargo.toml` 与 `Cargo.lock` 中的 `glosyn` 版本。在 [CHANGELOG.md](../CHANGELOG.md) 顶部增加对应的 `## v<版本号>` 小节。先运行本地检查。
2. [Release 工作流](../.github/workflows/release.yml)由 `v*` 标签或手动触发。标签必须匹配包版本，手动运行可留空使用包版本，也可选择草稿。
3. 工作流运行测试和发布构建，生成 `Glosyn-<tag>-windows-x64.zip`、`glosyn.exe` 和 `SHA256SUMS.txt`。ZIP 内只包含同一份 `glosyn.exe`。清单首行 `# glosyn-release: <tag>` 绑定版本，后续两行分别记录 ZIP 和 EXE 的 SHA-256。
4. 核对发布说明、清单及两份下载文件。可用 `Get-FileHash .\glosyn.exe -Algorithm SHA256` 核对 EXE，ZIP 采用同样的方法与对应行比较。

### 可选的离线验签

维护者首次启用签名时，在仓库外生成 Ed25519 私钥并妥善保管。已有签名密钥的项目沿用原密钥，以便已安装版本继续验证后续清单。

```powershell
$keyFile = Join-Path $env:USERPROFILE 'glosyn-release-signing.pem'
./scripts/sign-release.ps1 -GenerateKey $keyFile
./scripts/sign-release.ps1 -PublicKeyHex -KeyFile $keyFile
```

把 PEM 私钥内容存入仓库的 Actions Secret `GLOSYN_RELEASE_SIGNING_KEY`。[签名脚本](../scripts/sign-release.ps1)通过 [Rust 签名工具](../examples/sign_release.rs)导出公钥。工作流将公钥写入编译环境变量 `GLOSYN_UPDATE_PUBLIC_KEY`，并为校验清单生成 `SHA256SUMS.txt.sig`。未配置密钥时，发布流程提供普通校验清单，更新器可通过 GitHub 官方发布信息核验下载。

### 查询历史方案

当前操作以本页和使用指南为准。按标签查找早期的性能实验、验收记录和迭代计划，例如 `git ls-tree -r --name-only v0.8.0 -- docs`。用 `git show <标签>:<路径>` 查看当时的内容。
