<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/icon.png" />
    <source media="(prefers-color-scheme: light)" srcset="assets/icon-light.png" />
    <img alt="Glosyn" src="assets/icon.png" width="84" />
  </picture>
</p>

<h1 align="center">Glosyn</h1>

<p align="center">
  <strong>轻量、隐私优先的 Windows 原生桌面翻译与词典工具。</strong><br />
  基于 Rust、GPUI 与 GPUI Kit 构建 —— 单文件绿色便携，集划词翻译、本机截图 OCR、多引擎并发对照与 ECDICT 离线词典于一体。
</p>

<p align="center">
  <a href="README.md">English</a> · <strong>简体中文</strong>
</p>

<p align="center">
  <a href="#快速上手">快速上手</a> ·
  <a href="#使用方式">使用方式</a> ·
  <a href="#翻译服务">翻译服务</a> ·
  <a href="#快捷键">快捷键</a> ·
  <a href="#数据与隐私">数据与隐私</a> ·
  <a href="#从源码构建与分支约定">源码构建</a>
</p>

<p align="center">
  <a href="https://github.com/pastchais/glosyn/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/pastchais/glosyn/actions/workflows/ci.yml/badge.svg" /></a>
  <a href="https://github.com/pastchais/glosyn/releases"><img alt="Release" src="https://img.shields.io/github/v/release/pastchais/glosyn?include_prereleases" /></a>
  <img alt="Platform: Windows 10 / 11 x64" src="https://img.shields.io/badge/platform-Windows%2010%20%2F%2011%20x64-0078D4.svg" />
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg" /></a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/hero-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="assets/screenshots/hero-light.png" />
    <img alt="Glosyn 桌面翻译浮窗与离线词典面板" src="assets/screenshots/hero-light.png" width="460" />
  </picture>
</p>

---

## 核心特性

- **多种顺手触发**：划词后双击 `Ctrl`、全局快捷键 `Ctrl+Alt+D`、可选悬浮微图标，或按 `Ctrl+Alt+A` 直接输入即译。
- **本机离线截图 OCR**：调用 Windows Media OCR 本机识别框选区域，截图不上传任何服务器；按住 `Ctrl` 框选可仅提取文字。
- **完整与极简双模式**：极简浮窗会在在线服务无结果时按顺序逐级尝试后续引擎；展开完整面板可「对照译文 / 换个译法」并查看多引擎结果。
- **双向翻译与受保护替换**：设定母语与常用外语后自动切换方向。二级保护粘贴支持 VS Code、微信、飞书、Slack、Discord、Firefox，以及多行和部分选区，并排除 `Win+V` 剪贴板历史手势；同语种文本可使用「润色」。
- **截图与剪贴板图片 OCR**：使用 Windows 本机 OCR 识别框选区域，也可在浮窗按 `Ctrl+V` 或从托盘识别剪贴板图片。截图界面按 `R` 重复上次区域、按 `L` 切换 OCR 语言，也可在设置中选择。
- **跟随与写作辅助**：固定浮窗后开启「跟随」，新选区会在原窗口更新翻译，托盘状态同步显示。本地拼写建议 0 毫秒出现，英文前缀可补全单词。
- **结构化词典与生词本**：内置 ECDICT 离线词典（英汉/汉英反查）与免密钥有道网页词典，提供音标、发音、例句、查词次数提醒、Markdown 与 Anki TSV 导出，以及 30 秒闪卡测验。
- **面向开发者的增强**：自动拆分代码标识符、紧凑横排命名转换按钮、自定义提示词风格（`Alt+1`–`Alt+9`），以及按应用配置场景和替换规则。
- **设置与更新**：设置中可打开「更新内容」。多数偏好即时生效，DeepSeek、Ollama、LM Studio、OpenRouter 提供一键 LLM 预设，拖动浮窗边缘即可调整宽度。
- **原生轻量与隐私安全**：单一 `glosyn.exe` 硬件加速渲染、无窗体后台待机、凭据写入 Windows 凭据管理器，并支持 SHA-256 校验自更新。

## 快速上手

1. 前往 [GitHub Releases](https://github.com/pastchais/glosyn/releases) 下载最新版本的 `glosyn.exe`（绿色单文件，无需安装）。
2. 双击 `glosyn.exe` 打开翻译面板，隐藏后按 `Ctrl+Alt+A` 再次唤起。**Bilibili Index** 与 **ECDICT 离线词典** 开箱即用，**有道网页**与 **Google 翻译**也可零配置启用。
3. 右键系统托盘图标（或命令行运行 `glosyn.exe --settings`）打开「偏好设置」，配置常用语种、快捷键与更多翻译引擎。

只想在托盘待机时，用 `glosyn.exe --hidden` 启动。打开界面后，任务管理器里出现两个同名进程是正常的：一个负责托盘和快捷键，另一个显示界面。隐藏窗口并关闭所有贴图后，空闲约 60 秒会释放界面进程。排障时可先从托盘退出，再用 `glosyn.exe --single-process` 启动兼容模式。

> [!TIP]
> 下载后可在 PowerShell 中通过 `Get-FileHash .\glosyn.exe` 对比发布页 `SHA256SUMS.txt` 校验文件完整性。

## 使用方式

### 交互流程一览

```mermaid
flowchart LR
    T["触发方式"] --> S["划词: 双击 Ctrl / Ctrl+Alt+D / 微图标"]
    T --> I["输入: Ctrl+Alt+A 直接输入或粘贴"]
    T --> O["截图: Ctrl+Alt+S"]
    T --> R["替换: Ctrl+Alt+R"]

    S --> M["完整面板 / 极简浮窗"]
    I --> M
    O -->|"直接框选"| M
    O -->|"按住 Ctrl 框选"| OT["仅本机提字 → Enter 复制 / 编辑后翻译"]
    R --> RP["预览译文 → 可切换或编辑候选 → Enter 写回 / 回退复制"]
```

### 1. 划词与输入翻译

- **划词取词**：在任意应用中选中文字后，**双击 `Ctrl`** 或按 **`Ctrl+Alt+D`** 即可弹出浮窗。
- **悬浮微图标（可选）**：在设置中搜索「微图标」开启。选中文字后，左键点击翻译；右键可选原地替换、朗读、仅查词或复制纯文本。
- **自动方向识别**：在首次引导或设置中搜索「母语」，选择母语和常用外语。原文是母语时译向常用外语，其他语种译向母语。
- **固定并跟随选区**：固定翻译浮窗后开启「跟随」，新选区会在同一浮窗内更新；托盘开关与浮窗状态同步，托盘暂停自动划词时也会暂停跟随捕获。
- **输入即译**：按 `Ctrl+Alt+A` 输入或粘贴文字。开启自动翻译后优先显示本地缓存和离线词典结果，再由联网引擎补齐。
- **本次仅本机**：发送前在托盘勾选，确认浮窗顶部出现本机标识。仅用内置中英词典、Windows OCR、系统朗读和本地转换；不调用在线服务、自配接口（包括回环地址）或 Anki，暂停更新检查和下载。不把本次原文、译文写入历史、持久缓存或术语表。没有本地整句译文时可复制原文。关闭翻译浮窗或选择「结束并清空」后，下次查询恢复原设置，不会自动重发本次文字。已经发出的请求无法撤回，主动复制的内容仍由系统剪贴板管理。
- **双语对照**：多段译文可切换到逐段阅读。重译、微调只发送所选段落；编辑仅改变对照视图，不改原结果。点击「复制 Markdown」复制整篇双语内容。

### 2. 截图 OCR 与「仅提取文字」

- **截图直接翻译**：按 **`Ctrl+Alt+S`** 拖动框选，松开后本地 OCR 识别，识别出的文字交给当前翻译服务。右键重选，`Esc` 取消。
- **贴图与复制**：按住 `Shift` 松开鼠标进入微调，按 `P` 贴图或 `C` 复制图片。拖动贴图移动，滚轮缩放，`Ctrl+滚轮` 调透明度，`T` 识别并翻译，`Esc` 或双击关闭。最多同时保留 4 张、合计 128 MiB。
- **原位叠字**：截图翻译完成后按 `Alt+O` 切换叠字与译文卡，可复制合成图或纯译文。复用已有译文，无法可靠对齐时保留文本视图；可以在「截图与 OCR」中开启自动叠字。
- **仅提字不翻译（`Ctrl` + 框选）**：截图框选时**按住 `Ctrl`**，松开后仅显示识别出的原文——按 `Enter` 直接复制，或点击「编辑原文」修改后再点击「翻译」。
- **剪贴板图片 OCR**：在浮窗按 `Ctrl+V` 粘贴图片，或从托盘选择截图 OCR；图片会在本机识别并翻译。
- **重复截图与 OCR 语种**：按 `R` 重新截取上次区域的当前内容，不持续采屏。普通选区在界面回收后仍可复用，退出程序后清除；仅本机选区不传给常驻端。本机贴图需再次开启仅本机才能重查。按 `L` 循环切换识别语言。
- **独立极简模式**：在「设置 → 截图与 OCR」中单独设置截图翻译的默认视图，不影响划词翻译；也可随时按 `Ctrl+Alt+F` 切换。

> [!NOTE]
> 本机截图 OCR 依赖系统内置的 **Windows 语言 OCR 包**。若精简版 / LTSC 系统或小语种识别报错，请在 Windows「设置 → 时间和语言 → 语言和区域」中添加对应语言包。

### 3. 原地翻译替换（写作 / 聊天提效）

1. 在编辑器、输入框或聊天软件中选中待翻译的文字，按下 **`Ctrl+Alt+R`**。
2. 先核对预览首行的目标应用和原选区。方向遵循母语与常用外语，可切换方向、比较候选或编辑译文（`Ctrl+Enter` 完成编辑）。展开「语气与双语」选择语气，或在译文后另起一段附上原文。直接替换和同语种润色不自动追加原文。
3. 确认无误后按 **`Enter`** 写回原位置。二级保护粘贴支持 VS Code、微信、飞书、Slack、Discord、Firefox、多行及部分选区，写入前会校验目标与选区；`Win+V` 不会触发替换粘贴。按应用规则可强制预览或仅复制译文。

> [!TIP]
> **格式保护也适用于直接替换**。写回前会核对变量、格式标记（如 `{name}`、`%s`）、数字、HTTP(S) 链接和代码片段的内容与次数。不一致时先编辑或复制，不能直接写回。目标窗口、选区或原文发生变化时，请重新选中。检查的是文本，不保证保留富文本样式。

### 4. 词典查词与生词本

- 查询英文单词或中文词条时，自动展示 **ECDICT 离线词典**（以及启用的**有道网页词典**）结构化卡片：
  - 英 / 美音标与朗读发音（默认使用本机语音合成；可在「设置 → 外观与浮窗」开启「有道在线发音」）；
  - 按词性分条编号的义项，可展开双语例句并在设置中自定义默认展开条数；
  - **可点击的词形变化**（点击即复制）与**同根词**（点击直接跳转查询）。
- 点击星标收藏词条，查词次数会提供复习提醒。按 **`Ctrl+H`** 打开历史与生词本，支持纯文本、`MD` 复制，导出 **`vocabulary.md`** 和 **`vocabulary-anki.tsv`**，以及 30 秒闪卡测验。
- 外置词典切换或重载成功后，不复用旧词库的释义缓存。重载失败时保留上一份可用词典并提示；首次加载失败会提示并使用内置词典。

### 5. 开发者工作流（命名转换 · 翻译风格 · 术语表）

- **命名转换**：代码标识符和开发场景按需显示横排按钮，保留自定义顺序；悬停或键盘聚焦可预览，单击即复制。普通截图短句默认不显示，可按 `Alt+N` 为可转换的短语调出命名按钮。
- **面板内临时切换翻译风格**：Bilibili Index 与各 LLM 服务支持在输入栏旁一键切换风格：**直译**、**技术**（保留代码标识符/API/参数原文）、**学术**、**地道**、**解析**（先给完整译文，再附 2~4 条核心术语或报错解析）。
- **自定义风格与应用场景**：最多添加 4 组自定义提示词并用 Alt+1–Alt+9 快捷选择。按应用规则可设置风格、目标语种、代码注释 / 换行清理和替换策略；IDE、聊天工具、PDF 阅读器及浏览器 PDF 有内置预设。
- **PDF 断行**：启用换行清理后，合并正文软换行和跨行断开的英文词，保留段落、列表、围栏代码和链接边界。清理只影响送译文本，仍可复制原文。
- **从译文记术语**：在完整结果卡选中译词，点书本图标，填写原词并确认译法；未选中时可直接编辑短文本。保存提示可撤销。下次翻译时，支持术语表的引擎在结果卡标出匹配数；匹配表示进入提示词，不保证模型一定采用。已有冲突词条请在设置中修改。
- **自定义术语表（按需注入）**：在「设置 → 开发者与进阶 → 翻译风格与术语表」中按行填写规则，点击「保存设置」。只有待译文本命中对应词条时才注入提示词：

<details>
<summary>展开查看术语表写法示例</summary>

```text
# 支持 =>、->、=、: 或 ： 分隔；支持 # 或 // 注释
GPUI => GPUI
Selection Capture => 划词取词
glosyn.exe = glosyn.exe

# 仅写词条本身，表示翻译时保留原文不译
ECDICT
Windows Credential Manager
```

</details>

### 6. 设置与更新说明

- **搜索与撤销**：按 `Ctrl+K` 或在非输入区按 `/` 搜索所有分组。可直接在结果中改开关、调整引擎顺序并撤销上次改动；凭据、接口地址和存储路径需明确保存。
- **启动与更新**：设置首页可选登录后关闭自启、静默驻留托盘或打开面板，选择立即保存。移动程序后可修复路径，仍需确认 Windows 允许启动。更新可选手动检查、仅提醒、后台下载并在退出时安装；收起面板不会安装。校验失败不安装；有未完成的工作时按提示处理后重试。
- **极简模式**：新装和缺少旧开关的配置默认依次尝试，保留已有明确选择。搜索「备用引擎」或「对冲」可开启「等待过久时同时请求备用引擎」。主引擎 900 ms 仍无首字时，可能把同一原文发给另一个已启用且已配置的服务，产生额外用量。完整模式仍并发请求已启用的服务。
- **LLM 一键预设**：添加 DeepSeek、本机 Ollama、LM Studio 或 OpenRouter 时可直接带入接口地址和模型，再按需修改。
- **更新内容与浮窗宽度**：可在设置中打开「更新内容」；拖动浮窗边缘即可调整宽度。

### 场景图集

| 极简浮窗模式 | 原地替换预览与候选编辑 |
| :---: | :---: |
| <img src="assets/screenshots/minimal-overlay.png" alt="极简浮窗模式" width="410" /> | <img src="assets/screenshots/replace-preview.png" alt="原地替换预览界面" width="410" /> |
| **开发者命名转换与悬停预览** | **全局与浮窗快捷键配置** |
| <img src="assets/screenshots/dev-naming.png" alt="开发者命名转换按钮与悬停预览" width="410" /> | <img src="assets/screenshots/settings-hotkeys.png" alt="快捷键配置界面" width="410" /> |

## 翻译服务

在「设置 → 翻译引擎」启用所需引擎，拖动或用箭头调整优先级，改动即时生效。修改密钥或接口后需点击「保存设置」。完整模式并发请求已启用的引擎，排序决定卡片展示顺序和极简模式的首选引擎。

| 类别 | 支持服务 | 说明 |
| --- | --- | --- |
| **开箱即用** | Bilibili Index、Google 翻译、有道网页、ECDICT 离线词典 | 无需 API Key，Bilibili Index 与 ECDICT 默认启用 |
| **大模型 / 自建接口** | 硅基流动、智谱 GLM、OpenAI、任意自定义兼容接口 | 支持流式输出、翻译风格切换与术语表 |
| **服务商 API Key** | DeepL、Azure、百度、腾讯云、火山引擎、有道智云 | 密钥存于 Windows 凭据管理器 |

<details>
<summary>接入本地 Ollama / 自定义 OpenAI 兼容接口（3 步）</summary>

1. 在「设置 → 翻译引擎」点击 **添加自定义服务**。
2. 填写显示名称、接口地址（例如本机 Ollama 填写 `http://localhost:11434/v1`，本地回环地址会自动绕过系统代理）、模型 ID 与密钥（本地模型可留空）。
3. 可点击拉取模型列表，保存前使用 **测试连接** 确认状态正常即可。

</details>

## 快捷键

### 全局快捷键

| 操作 | 默认快捷键 | 说明 |
| --- | --- | --- |
| 打开翻译面板 | `Ctrl+Alt+A` | 唤起主浮窗并聚焦输入框 |
| 翻译选中文字 | `Ctrl+Alt+D` 或双击 `Ctrl` | 双击 `Ctrl` 可在设置中独立开关 |
| 翻译并替换选中文字 | `Ctrl+Alt+R` | 默认进入可取消预览，按 `Enter` 写回 |
| 框选截图翻译 | `Ctrl+Alt+S` | 框选时按住 `Ctrl` 切换为「仅提取文字」 |
| 切换极简浮窗 | `Ctrl+Alt+F` | 在完整面板与极简浮窗间切换 |
| 固定浮窗跟随划词 | 浮窗「跟随」按钮或托盘菜单 | 固定时跟随；托盘暂停后同步停止捕获 |
| 剪贴板图片 OCR | 浮窗 `Ctrl+V` 或托盘 OCR | 剪贴板含图片且无文本时本机识别 |

### 浮窗内快捷键

| 操作 | 默认快捷键 |
| --- | --- |
| 确认翻译 / 确认写回 / 仅提字复制原文 | `Enter` |
| 完成替换候选编辑 | `Ctrl+Enter` |
| 复制首选译文 | `Ctrl+Shift+C` |
| 复制第 1 至 9 张卡片 | `Ctrl+1` – `Ctrl+9` |
| 固定浮窗 / 历史与生词本 | `Ctrl+P` / `Ctrl+H` |
| 切换翻译风格 | `Alt+1` – `Alt+9` |
| 切换短语命名转换 | `Alt+N` |
| 朗读首选译文 / 收藏词条 | `Alt+S` / `Ctrl+D` |
| 重译上次截图区域 | 截图界面 `R` |
| 循环切换 OCR 语种 | 截图界面 `L`，也可在设置中选择 |
| 展开极简浮窗 | 极简模式下按 `Tab` |
| 粘贴剪贴板图片 | 浮窗中按 `Ctrl+V`，有文本时交由编辑器处理 |
| 取消替换或关闭浮窗 | `Esc` |

> [!TIP]
> 所有快捷键均可在「设置 → 快捷键」重新录制或独立开关（关闭后保留已录键位）。按序号复制只需录制一次「修饰键 + 1」，例如设为 `Alt+1` 后，第 3 张卡片会自动对应 `Alt+3`。

## 数据与隐私

- **本机优先**：截图 OCR、语种识别与默认朗读都在 Windows 本机完成；划词优先读取原生编辑框与 UI Automation，仅在必要时借用剪贴板并自动备份，若外部程序在期间修改过剪贴板，面板内会提供一键恢复入口。
- **原生凭据存储**：所有 API Key 保存在 **Windows 凭据管理器**（服务名 `glosyn`），不以明文写入配置文件。
- **本地存储**：默认目录为 `%APPDATA%\glosyn\`。「学习与数据」中可关闭历史、管理本地译文缓存或迁移目录。持久化缓存默认随历史启用，文件为 `translate-cache.bin`，可单独关闭和清空。
- **历史备份与回退**：先从托盘退出程序，再一起备份或恢复同一时间的 `history.json` 和 `history.json.wal`（若存在）。旧版 v0.7.1 不读取增量日志；不要让它直接写入新版数据目录。需要回退时请使用升级前的备份。
- **语境生词本与 Anki**：两项默认关闭，可分别启用。星标词条可导出为 TSV，或通过本机 AnkiConnect 发送。「测试连接」会读取当前模板的字段；常规同步跳过重复项，不自动覆盖。仅单条「更新」会在唯一匹配并核验标签、牌组、模板和词头后写入可确认字段。若显示「未确认」，请在 Anki 中核对。
- **可验证更新与排障诊断**：默认手动检查更新，支持自动镜像、自定义镜像或 GitHub 直连；安装前均根据 GitHub 官方发布记录或校验清单核验 SHA-256。遇到异常时可在「设置 → 关于与诊断 → 故障排查与诊断」导出诊断报告。

## 从源码构建与分支约定

需要 Windows x64、Rust stable（`1.89+`，MSVC 工具链）、Visual Studio C++ 构建工具与 Windows SDK。在 PowerShell 7 中运行：

```powershell
cargo run --locked -- --settings
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
./scripts/build-release.ps1
```

发布产物位于 `target\release\glosyn.exe`。

- **分支与流水线**：`main` 为稳定分支，`dev` 为开发分支。两分支均配置自动化 Windows CI（格式化、Clippy、单元测试与预览 `glosyn.exe` 构建）；推送 `v*` 标签自动构建并发布 `glosyn.exe` 与 `SHA256SUMS.txt` 至 GitHub Releases。详见 [.github/workflows/ci.yml](.github/workflows/ci.yml) · [.github/workflows/release.yml](.github/workflows/release.yml)。

## 致谢与开源协议

Glosyn 延续了上游 [doyuli/sotto](https://github.com/doyuli/sotto) 的桌面取词交互，并以 Rust、GPUI 与 GPUI Kit 面向 Windows 重新打造。离线英汉词典使用 [ECDICT](https://github.com/skywind3000/ECDICT) 数据。项目基于 [MIT 许可证](LICENSE) 开源。
