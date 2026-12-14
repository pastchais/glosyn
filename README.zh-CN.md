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
  <a href="https://github.com/pastchais/glosyn/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/pastchais/glosyn/actions/workflows/ci.yml/badge.svg" /></a>
  <a href="https://github.com/pastchais/glosyn/releases"><img alt="Release" src="https://img.shields.io/github/v/release/pastchais/glosyn?include_prereleases" /></a>
  <img alt="Platform: Windows 10 / 11 x64" src="https://img.shields.io/badge/platform-Windows%2010%20%2F%2011%20x64-0078D4.svg" />
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg" /></a>
</p>

---

## 核心特性

- **多种顺手触发**：支持划词后双击 `Ctrl`、低打扰悬浮微标、自定义全局快捷键或直接输入即译。
- **本机离线截图 OCR**：框选屏幕任意区域，调用 Windows Media OCR 本机识别文字，截图不上传任何服务器。
- **完整与极简双模式**：完整面板并发对照多家译文，极简浮窗优先呈现首个完整译文；划词翻译与截图翻译可分别独立设置默认使用极简模式。
- **母语双向翻译与原地替换**：设置母语和常用外语后自动选择方向；选中文字可先预览译文，再确认写回，方向明确时也可开启直接替换。
- **结构化词典与生词本**：内置 ECDICT 离线词典（支持英汉查词与中文反查）并支持免密钥有道网页词典，提供英/美音标、真人发音、按词性分条编号的义项与可展开双语例句（默认展示条数可在设置中调整）、可点击复制的词形变化、点击即查的同根词，以及 `vocabulary.md` 生词本导出。
- **面向开发者的增强能力**：自动识别（自动跳过 URL）并一键转换 `camelCase`、`PascalCase`、`snake_case`、`CONSTANT_CASE`、`kebab-case`，支持代码注释/Markdown 清洗、面板内临时切换翻译风格（支持 Bilibili Index 与各 LLM 服务）以及按需注入的自定义术语表。
- **原生体验与隐私安全**：单一独立 `glosyn.exe`，基于 GPUI 的硬件加速原生界面与无窗体后台待机、深/浅主题、界面字号缩放（`90%`–`125%`）及任务栏自适应图标、API Key 原生存入 Windows 凭据管理器，并支持 SHA-256 校验的自更新。

## 快速上手

1. 前往 [GitHub Releases](https://github.com/pastchais/glosyn/releases) 下载最新版本的 `glosyn.exe`。
2. 直接运行 `glosyn.exe`，按 `Ctrl+Alt+A` 打开面板，输入文字后按 `Enter`。默认启用 **Bilibili Index** 与 **ECDICT 离线词典**，**有道网页**与 **Google 翻译**同样支持零配置启用。
3. 右键系统托盘图标（或运行 `glosyn.exe --settings`）打开「偏好设置」。可通过 `Get-FileHash` 将文件 SHA-256 与发布页的 `SHA256SUMS.txt` 核对。

## 翻译服务

在「设置 → 翻译服务」勾选所需引擎，拖动左侧手柄排序后点击「保存设置」。启用的引擎并发执行，排序决定卡片顺序及极简浮窗的首选结果。

| 类别 | 支持服务 |
| --- | --- |
| 开箱即用 | Bilibili Index、Google 翻译、有道网页、ECDICT 离线英汉词典 |
| 大模型 / 自建接口 | 硅基流动、智谱 GLM、任意 OpenAI 兼容接口 |
| 服务商 API Key | DeepL、Azure、百度、腾讯云、火山引擎、有道智云 |

**接入自定义 OpenAI 兼容模型。** 点击「添加自定义服务」，填写显示名称、接口地址、模型 ID 及密钥（本地模型可留空）。任何兼容 Chat Completions 的服务均可接入（如本机 Ollama 填 `http://localhost:11434/v1`，本地回环地址会自动绕过系统代理），支持拉取模型列表并在保存前逐个「测试连接」。

## 快捷键

| 操作 | 默认快捷键 |
| --- | --- |
| 打开翻译面板 | `Ctrl+Alt+A` |
| 翻译选中文字 | `Ctrl+Alt+D` 或双击 `Ctrl` |
| 翻译并替换选中文字 | `Ctrl+Alt+R` |
| 框选截图翻译 | `Ctrl+Alt+S` |
| 切换极简浮窗 | `Ctrl+Alt+F` |
| 复制首选译文 | `Ctrl+Shift+C` |
| 复制第 1 至 9 张卡片 | `Ctrl+1` – `Ctrl+9` |
| 固定浮窗 / 历史与生词本 | `Ctrl+P` / `Ctrl+H` |

替换快捷键默认打开可取消的译文预览；直接替换默认关闭，可在「设置 → 翻译与浮窗」启用。浏览器仅支持可验证的单行输入框全文选中替换。所有快捷键均可在「设置 → 快捷键」重新录制或独立开关（关闭后保留已录键位）。按序号复制仅需录制一次「修饰键 + 1」，例如设为 `Alt+1` 后，第 3 张卡片自动对应 `Alt+3`。

## 数据与隐私

- **本机优先**：截图 OCR、语种识别与默认朗读都在 Windows 本机完成；划词优先走 UI Automation，需要剪贴板回退时会自动备份并在面板内提供恢复入口。在线翻译将原文发往已启用的服务，开启「设置 → 通用 → 有道在线发音」后，点击朗读英文单词或短语会将它发送给有道。
- **原生凭据存储**：所有 API Key 保存在 **Windows 凭据管理器**（服务名 `glosyn`），不以明文写入配置文件。
- **清晰的数据目录**：默认目录为 `%APPDATA%\glosyn\`（含 `settings.json` 与 `history.json`）。可在设置中关闭历史记录、迁移数据或自定义词典目录，或导出 `vocabulary.md`。
- **可验证更新与国内加速**：默认手动检查更新，可在「设置 → 关于」选择自动镜像、自定义镜像或 GitHub 直连。程序包可以通过镜像下载，预期 SHA-256 来自 GitHub 官方发布记录或官方校验清单。无法验证来源时会提示重试。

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

- **分支与流水线**：`main` 为稳定分支，`dev` 为开发分支。两分支均配置自动化 Windows CI（格式化、Clippy、单元测试与预览 `glosyn.exe` 构建）；推送 `v*` 标签自动构建并直接发布 `glosyn.exe` 与 `SHA256SUMS.txt` 至 GitHub Releases。详见 [.github/workflows/ci.yml](.github/workflows/ci.yml) · [.github/workflows/release.yml](.github/workflows/release.yml)。

## 致谢与开源协议

Glosyn 延续了上游 [doyuli/sotto](https://github.com/doyuli/sotto) 的桌面取词交互，并以 Rust、GPUI 与 GPUI Kit 面向 Windows 重新打造。离线英汉词典使用 [ECDICT](https://github.com/skywind3000/ECDICT) 数据。项目基于 [MIT 许可证](LICENSE) 开源。
