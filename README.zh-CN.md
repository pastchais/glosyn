<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/icon.png" />
    <source media="(prefers-color-scheme: light)" srcset="assets/icon-light.png" />
    <img alt="Glosyn" src="assets/icon.png" width="84" />
  </picture>
</p>

<h1 align="center">Glosyn</h1>

<p align="center">
  <strong>Windows 桌面翻译与离线词典</strong><br />
  划词翻译、原地替换、截图取字和多引擎对照，打包在一个可直接运行的 EXE 中。
</p>

<p align="center">
  <a href="README.md">English</a> · <strong>简体中文</strong> ·
  <a href="https://github.com/pastchais/glosyn/releases">下载</a> ·
  <a href="docs/guide.zh-CN.md">使用指南</a> ·
  <a href="docs/README.md">开发与发布</a> ·
  <a href="CHANGELOG.md">更新日志</a>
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

## 快速上手

1. 从 [GitHub Releases](https://github.com/pastchais/glosyn/releases) 下载 Windows 10 / 11 x64 版 `glosyn.exe`，或解压同版 ZIP。升级前请先[备份数据](docs/guide.zh-CN.md#升级与恢复)。
2. 双击运行，在引导中选择母语和常用外语。选中一段文字，双击 `Ctrl` 查看译文。
3. 右键托盘图标打开「偏好设置」，调整翻译引擎、划词工具栏和快捷键。默认启用在线的 Bilibili Index 和离线的 ECDICT 词典。

> [!TIP]
> 在 PowerShell 中运行 `Get-FileHash .\glosyn.exe -Algorithm SHA256`，与同一发布页 `SHA256SUMS.txt` 中的 `glosyn.exe` 行核对。下载 ZIP 时也可先核对对应 ZIP 行。

## 快捷键

| 想做的事 | 默认操作 |
| --- | --- |
| 翻译选中的文字 | 双击 `Ctrl` 或按 `Ctrl+Alt+D` |
| 输入或粘贴文本 | `Ctrl+Alt+A` |
| 预览译文并替换选区 | `Ctrl+Alt+R`，核对后按 `Enter` |
| 截图翻译 | `Ctrl+Alt+S`，按住 `Ctrl` 框选可仅提取文字 |
| 切换完整面板和极简浮窗 | `Ctrl+Alt+F` |
| 查看历史与生词本 | 在浮窗中按 `Ctrl+H` |

## 使用方式

- **阅读**时可固定浮窗并开启「跟随」。继续划词会在原窗口更新结果。多段文本可切换到双语对照。[划词与输入](docs/guide.zh-CN.md#划词与输入)
- **写作**时，可在支持写回的结果卡上直接点「替换」。Glosyn 会核对目标控件、原选区和格式。无法验证目标时，可复制译文。[原地替换](docs/guide.zh-CN.md#原地替换)
- **看图**时，可框选屏幕或在浮窗粘贴图片。Windows 在本机识别文字，按 `Alt+O` 查看叠字。[截图与贴图](docs/guide.zh-CN.md#截图与贴图)
- **查词**时，星标保存词条。生词本支持 Markdown、Anki TSV 导出和可选的本机 AnkiConnect 同步。[词典与生词本](docs/guide.zh-CN.md#词典与生词本)
- **读写代码**时，可预览并复制命名格式，用 `/en /tech` 指定英语和技术风格，或为常用译法添加术语。[命名与术语](docs/guide.zh-CN.md#命名与术语)

<details>
<summary>查看极简浮窗、替换预览、命名转换与快捷键设置</summary>

| 极简浮窗模式 | 原地替换预览与候选编辑 |
| :---: | :---: |
| <img src="assets/screenshots/minimal-overlay.png" alt="极简浮窗模式" width="410" /> | <img src="assets/screenshots/replace-preview.png" alt="原地替换预览界面" width="410" /> |
| **开发者命名转换与悬停预览** | **全局与浮窗快捷键配置** |
| <img src="assets/screenshots/dev-naming.png" alt="开发者命名转换按钮与悬停预览" width="410" /> | <img src="assets/screenshots/settings-hotkeys.png" alt="快捷键配置界面" width="410" /> |

</details>

## 翻译服务

完整面板并发请求已启用且适用的服务。极简模式默认按优先级依次尝试，拖动引擎可调整顺序。[引擎配置与本地模型](docs/guide.zh-CN.md#翻译引擎)

| 类别 | 支持服务 | 说明 |
| --- | --- | --- |
| **开箱即用** | Bilibili Index、Google 翻译、有道网页、ECDICT 离线词典 | 无需 API Key，Bilibili Index 与 ECDICT 默认启用 |
| **大模型 / 自建接口** | 硅基流动、智谱 GLM、OpenAI、任意自定义兼容接口 | 支持流式输出、翻译风格切换与术语表 |
| **服务商 API Key** | DeepL、Azure、百度、腾讯云、火山引擎、有道智云 | 密钥存于 Windows 凭据管理器 |

## 数据与隐私

截图识别在本机完成。翻译时，所选服务会收到识别出的文字或输入的原文。处理敏感内容前，在托盘开启「本次仅本机」，确认浮窗顶部的本机标识。此时可用内置词典、OCR、系统朗读和本地转换。[本机模式与数据管理](docs/guide.zh-CN.md#数据与隐私)

数据默认位于 `%APPDATA%\glosyn\`，API 密钥保存在 Windows 凭据管理器。备份或恢复历史时，配对保留 `history.json` 和对应的 `history.json.wal`（若有）。[升级与恢复](docs/guide.zh-CN.md#升级与恢复)

## 从源码构建

在 Windows x64 上安装 Rust stable（MSVC）、Visual Studio C++ 构建工具和 Windows SDK，在仓库根目录用 PowerShell 7 运行以下命令。

```powershell
./scripts/build-release.ps1
```

生成的单文件程序位于 `target\release\glosyn.exe`。[项目结构、调试、测试与发布](docs/README.md)

## 致谢与开源协议

Glosyn 延续了上游 [doyuli/sotto](https://github.com/doyuli/sotto) 的桌面取词交互，并以 Rust、GPUI 与 GPUI Kit 面向 Windows 重新打造。离线英汉词典使用 [ECDICT](https://github.com/skywind3000/ECDICT) 数据。项目基于 [MIT 许可证](LICENSE) 开源。
