<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/icon.png" />
    <source media="(prefers-color-scheme: light)" srcset="assets/icon-light.png" />
    <img alt="Glosyn" src="assets/icon.png" width="84" />
  </picture>
</p>

<h1 align="center">Glosyn</h1>

<p align="center">
  <strong>Desktop translator and offline dictionary for Windows</strong><br />
  Translate selected text, replace it in place, read screenshots and compare engines from a single portable executable.
</p>

<p align="center">
  <strong>English</strong> · <a href="README.zh-CN.md">简体中文</a> ·
  <a href="https://github.com/pastchais/glosyn/releases">Download</a> ·
  <a href="docs/guide.md">User guide</a> ·
  <a href="docs/README.md">Development and releases (中文)</a> ·
  <a href="CHANGELOG.md">Changelog</a>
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
    <img alt="Glosyn floating translation panel and offline dictionary" src="assets/screenshots/hero-light.png" width="460" />
  </picture>
</p>

## Quick Start

1. Download `glosyn.exe` for Windows 10 or 11 x64 from [GitHub Releases](https://github.com/pastchais/glosyn/releases), or extract it from the ZIP. [Back up your data](docs/guide.md#upgrade-and-recovery) before upgrading.
2. Launch Glosyn and choose your native and preferred foreign languages. Select some text and double-tap `Ctrl` to translate it.
3. Right-click the tray icon to open **Preferences** and customize engines, the selection toolbar and shortcuts. Glosyn enables Bilibili Index (online) and ECDICT (offline) by default.

> [!TIP]
> Run `Get-FileHash .\glosyn.exe -Algorithm SHA256` in PowerShell and compare the result with the `glosyn.exe` line in `SHA256SUMS.txt` for that release. The ZIP has its own line for verification before extraction.

## Shortcuts

| Action | Default shortcut |
| --- | --- |
| Translate selected text | Double-tap `Ctrl` or press `Ctrl+Alt+D` |
| Type or paste text | `Ctrl+Alt+A` |
| Preview and replace selected text | `Ctrl+Alt+R`, then `Enter` to confirm |
| Translate a screenshot | `Ctrl+Alt+S`, hold `Ctrl` while dragging for text only |
| Switch between the full panel and minimal overlay | `Ctrl+Alt+F` |
| Browse history and vocabulary | `Ctrl+H` in the panel |

## Usage Workflows

- **Reading** — Pin the panel and enable Follow to translate each new selection in the same window. Switch to bilingual view for multiple paragraphs. [Selection and input](docs/guide.md#selection-and-input)
- **Writing** — Click Replace on an eligible result card. Glosyn checks the target field, the original selection and the text format. Copy the translation if Glosyn cannot verify the target. [In-place replacement](docs/guide.md#in-place-replacement)
- **Screenshots** — Select a region or paste an image in the panel. Windows recognizes the text locally. Press `Alt+O` to view a translated overlay. [Screenshots and pins](docs/guide.md#screenshots-and-pins)
- **Vocabulary** — Star words and export them as Markdown or Anki TSV. Optionally send them to AnkiConnect on this computer. [Dictionary and vocabulary](docs/guide.md#dictionary-and-vocabulary)
- **Code** — Preview and copy identifier names, use `/en /tech` for technical English or save preferred translations in a glossary. [Naming and glossaries](docs/guide.md#naming-and-glossaries)

<details>
<summary>See the minimal overlay, replacement preview, naming tools and shortcut settings</summary>

| Minimal Overlay | In-Place Replacement Preview |
| :---: | :---: |
| <img src="assets/screenshots/minimal-overlay.png" alt="Minimal overlay mode" width="410" /> | <img src="assets/screenshots/replace-preview.png" alt="In-place replacement preview" width="410" /> |
| **Naming tools and hover preview** | **Global & In-Panel Shortcuts** |
| <img src="assets/screenshots/dev-naming.png" alt="Developer naming conversion with hover preview" width="410" /> | <img src="assets/screenshots/settings-hotkeys.png" alt="Shortcut preferences" width="410" /> |

</details>

## Translation Services

The full panel queries applicable enabled engines in parallel. Minimal mode tries them in priority order by default. Drag engines to change that order. [Configure engines and local models](docs/guide.md#translation-engines)

| Category | Providers | Notes |
| --- | --- | --- |
| **No API key** | Bilibili Index, Google Translate, Youdao Web, Offline ECDICT Dictionary | Bilibili Index and ECDICT are on by default |
| **LLM / Self-hosted** | SiliconFlow, Zhipu GLM, OpenAI, Custom OpenAI-compatible endpoints | Streaming, translation styles, and on-demand glossaries |
| **Provider API Keys** | DeepL, Azure, Baidu, Tencent Cloud, Volcengine, Youdao Cloud | Keys saved securely in Windows Credential Manager |

## Data & Privacy

Windows recognizes images locally. Translation services receive the extracted text or the text you enter. For sensitive content, enable **本次仅本机** (local only for this session) in the tray before submitting and check the indicator in the panel. This mode offers the built-in dictionary, OCR, system speech and local conversions. [Local mode and storage](docs/guide.md#data-and-privacy)

Glosyn stores data in `%APPDATA%\glosyn\` by default and keeps API keys in Windows Credential Manager. Back up and restore `history.json` together with its matching `history.json.wal` when present. [Upgrade and recovery](docs/guide.md#upgrade-and-recovery)

## Build from Source

Install stable Rust (MSVC), Visual Studio C++ Build Tools and the Windows SDK on Windows x64. Run the release script from the repository root in PowerShell 7.

```powershell
./scripts/build-release.ps1
```

The executable is written to `target\release\glosyn.exe`. [Project layout, debugging, tests and releases (中文)](docs/README.md)

## Acknowledgments & License

Glosyn builds on the desktop selection-translation ergonomics of [doyuli/sotto](https://github.com/doyuli/sotto), re-engineered for Windows in Rust, GPUI and GPUI Kit. Offline dictionary data is powered by [ECDICT](https://github.com/skywind3000/ECDICT). Licensed under the [MIT License](LICENSE).
