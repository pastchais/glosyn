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
- **完整与极简双模式**：完整面板并发对照多引擎与词典释义，极简浮窗优先展示首个完整译文（划词与截图 OCR 可独立配置默认模式）。
- **双向翻译与安全原地替换**：设定母语与常用外语后自动切换方向；`Ctrl+Alt+R` 先预览、可切换或编辑候选后再写回。
- **结构化词典与生词本**：内置 ECDICT 离线词典（英汉/汉英反查）与免密钥有道网页词典，提供音标发音、例句、词形变化、同根词与 `vocabulary.md` 导出。
- **面向开发者的增强**：自动拆词识别代码标识符、一键转换命名格式、面板内切换翻译风格（含「语法/代码解析」），支持按需注入自定义术语表。
- **原生轻量与隐私安全**：单一 `glosyn.exe` 硬件加速渲染、无窗体后台待机、凭据写入 Windows 凭据管理器，并支持 SHA-256 校验自更新。

## 快速上手

1. 前往 [GitHub Releases](https://github.com/pastchais/glosyn/releases) 下载最新版本的 `glosyn.exe`（绿色单文件，无需安装）。
2. 双击运行后在系统托盘后台待机，按 `Ctrl+Alt+A` 打开面板即可输入翻译；**Bilibili Index** 与 **ECDICT 离线词典** 开箱即用，**有道网页**与 **Google 翻译**也可零配置启用。
3. 右键系统托盘图标（或命令行运行 `glosyn.exe --settings`）打开「偏好设置」，配置常用语种、快捷键与更多翻译引擎。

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
- **悬浮微图标（可选）**：在「设置 → 快捷键 → 输入与划词」中开启 **划词悬浮微图标** 后，拖选或双击文本时会在光标旁显示轻量微图标，点击后才触发取词，平时不触碰剪贴板。
- **自动方向识别**：在「设置 → 通用 → 翻译与浮窗」设好**母语**和**常用外语**后，Glosyn 会根据文本语种自动在两者间切换翻译方向。
- **输入即译**：按 `Ctrl+Alt+A` 打开面板直接输入或点击「粘贴并翻译」。开启自动翻译后，停笔约 40 毫秒即优先返回本地缓存与离线词典结果，联网引擎在短暂防抖后并发补齐。

### 2. 截图 OCR 与「仅提取文字」

- **截图直接翻译**：按 **`Ctrl+Alt+S`** 后鼠标拖动框选屏幕区域，松开即可在本机完成文字识别并翻译；右键可重选，`Esc` 取消。
- **仅提字不翻译（`Ctrl` + 框选）**：截图框选时**按住 `Ctrl`**，松开后仅显示识别出的原文——按 `Enter` 直接复制，或点击「编辑原文」修改后再点击「翻译」。
- **独立极简模式**：在「设置 → 通用 → 翻译与浮窗」中，可为**截图 OCR** 单独开启或关闭默认极简浮窗，互不影响划词的默认视图；也可随时按 `Ctrl+Alt+F` 切换。

> [!NOTE]
> 本机截图 OCR 依赖系统内置的 **Windows 语言 OCR 包**。若精简版 / LTSC 系统或小语种识别报错，请在 Windows「设置 → 时间和语言 → 语言和区域」中添加对应语言包。

### 3. 原地翻译替换（写作 / 聊天提效）

1. 在编辑器、输入框或聊天软件中选中待翻译的文字，按下 **`Ctrl+Alt+R`**。
2. 默认打开可取消的**替换预览**：可点击「原文」对照、在预览栏切换语言方向、点选其他引擎译文，或点击「编辑」手动微调译文（`Ctrl+Enter` 完成编辑）。
3. 确认无误后按 **`Enter`** 写回原位置（写回前后会校验窗口焦点与选区一致性，并在写入后回读确认）；若当前应用不支持可靠写回（例如浏览器中的非单行全选区域），会自动保留译文供直接复制，不会误覆盖页面内容。

> [!TIP]
> 若经常使用同一方向做高频写回，可在「设置 → 通用 → 翻译与浮窗」中开启**直接替换**跳过预览步骤。

### 4. 词典查词与生词本

- 查询英文单词或中文词条时，自动展示 **ECDICT 离线词典**（以及启用的**有道网页词典**）结构化卡片：
  - 英 / 美音标与朗读发音（默认调用本机语音合成；可在通用设置开启「有道在线发音」获取在线读音）；
  - 按词性分条编号的义项，可展开双语例句并在设置中自定义默认展开条数；
  - **可点击的词形变化**（点击即复制）与**同根词**（点击直接跳转查询）。
- 点击面板右上角星标收藏词条，按 **`Ctrl+H`** 打开历史与生词本，支持单条纯文本复制、`MD` 格式复制，以及一键导出 **`vocabulary.md`**。

### 5. 开发者工作流（命名转换 · 翻译风格 · 术语表）

- **代码标识符拆词与命名转换**：选中或输入 `getUserProfile`、`user_auth_token` 等标识符时自动拆词翻译（自动跳过 URL）；当输入中文需求翻译为英文短语时，浮窗底部出现**横排命名快捷按钮**（`camelCase`、`PascalCase`、`snake_case`、`CONSTANT_CASE`、`kebab-case`），悬停预览结果、点击即复制。
- **面板内临时切换翻译风格**：Bilibili Index 与各 LLM 服务支持在输入栏旁一键切换风格：**直译**、**技术**（保留代码标识符/API/参数原文）、**学术**、**地道**、**解析**（先给完整译文，再附 2~4 条核心术语或报错解析）。
- **自定义术语表（按需注入）**：在「设置 → 通用 → 翻译风格与术语表」中按行填写规则，只有当本次待译文本命中对应词条时才注入提示词：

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

### 场景图集

| 极简浮窗模式 | 原地替换预览与候选编辑 |
| :---: | :---: |
| <img src="assets/screenshots/minimal-overlay.png" alt="极简浮窗模式" width="410" /> | <img src="assets/screenshots/replace-preview.png" alt="原地替换预览界面" width="410" /> |
| **开发者命名转换与悬停预览** | **全局与浮窗快捷键配置** |
| <img src="assets/screenshots/dev-naming.png" alt="开发者命名转换按钮与悬停预览" width="410" /> | <img src="assets/screenshots/settings-hotkeys.png" alt="快捷键配置界面" width="410" /> |

## 翻译服务

在「设置 → 翻译服务」勾选所需引擎，拖动左侧手柄调整顺序后点击「保存设置」。启用的引擎**并发请求**，排序决定卡片展示顺序以及极简浮窗优先呈现的译文。

| 类别 | 支持服务 | 说明 |
| --- | --- | --- |
| **开箱即用** | Bilibili Index、Google 翻译、有道网页、ECDICT 离线词典 | 无需 API Key，Bilibili Index 与 ECDICT 默认启用 |
| **大模型 / 自建接口** | 硅基流动、智谱 GLM、OpenAI、任意自定义兼容接口 | 支持流式输出、翻译风格切换与术语表 |
| **服务商 API Key** | DeepL、Azure、百度、腾讯云、火山引擎、有道智云 | 密钥存于 Windows 凭据管理器 |

<details>
<summary>接入本地 Ollama / 自定义 OpenAI 兼容接口（3 步）</summary>

1. 在「设置 → 翻译服务」点击 **添加自定义服务**。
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

### 浮窗内快捷键

| 操作 | 默认快捷键 |
| --- | --- |
| 确认翻译 / 确认写回 / 仅提字复制原文 | `Enter` |
| 完成替换候选编辑 | `Ctrl+Enter` |
| 复制首选译文 | `Ctrl+Shift+C` |
| 复制第 1 至 9 张卡片 | `Ctrl+1` – `Ctrl+9` |
| 固定浮窗 / 历史与生词本 | `Ctrl+P` / `Ctrl+H` |
| 取消替换或关闭浮窗 | `Esc` |

> [!TIP]
> 所有快捷键均可在「设置 → 快捷键」重新录制或独立开关（关闭后保留已录键位）。按序号复制只需录制一次「修饰键 + 1」，例如设为 `Alt+1` 后，第 3 张卡片会自动对应 `Alt+3`。

## 数据与隐私

- **本机优先**：截图 OCR、语种识别与默认朗读都在 Windows 本机完成；划词优先读取原生编辑框与 UI Automation，仅在必要时借用剪贴板并自动备份，若外部程序在期间修改过剪贴板，面板内会提供一键恢复入口。
- **原生凭据存储**：所有 API Key 保存在 **Windows 凭据管理器**（服务名 `glosyn`），不以明文写入配置文件。
- **清晰便携的数据目录**：默认位于 `%APPDATA%\glosyn\`（含 `settings.json`、`history.json` 与导出的 `vocabulary.md`）。可在「设置 → 通用 → 本地存储与词库」中关闭历史记录，或将配置与词典目录迁移到任意自定义路径。
- **可验证更新与排障诊断**：默认手动检查更新，支持自动镜像、自定义镜像或 GitHub 直连；安装前均根据 GitHub 官方发布记录或校验清单核验 SHA-256。遇到异常时可在「设置 → 关于 → 故障排查与诊断」导出诊断报告。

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
