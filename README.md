<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/icon.png" />
    <source media="(prefers-color-scheme: light)" srcset="assets/icon-light.png" />
    <img alt="Glosyn" src="assets/icon.png" width="84" />
  </picture>
</p>

<h1 align="center">Glosyn</h1>

<p align="center">
  <strong>A lightweight, privacy-first native desktop translator &amp; dictionary for Windows.</strong><br />
  Built with Rust, GPUI and GPUI Kit — instant selection translation, local Windows OCR, concurrent engines, and offline ECDICT lookup in a single portable binary.
</p>

<p align="center">
  <strong>English</strong> · <a href="README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <a href="https://github.com/pastchais/glosyn/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/pastchais/glosyn/actions/workflows/ci.yml/badge.svg" /></a>
  <a href="https://github.com/pastchais/glosyn/releases"><img alt="Release" src="https://img.shields.io/github/v/release/pastchais/glosyn?include_prereleases" /></a>
  <img alt="Platform: Windows 10 / 11 x64" src="https://img.shields.io/badge/platform-Windows%2010%20%2F%2011%20x64-0078D4.svg" />
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg" /></a>
</p>

---

## Highlights

- **Instant Triggers**: Translate selected text with double-tap `Ctrl`, a non-intrusive floating micro-badge, custom hotkeys, or direct input.
- **Local Screenshot OCR**: Snip any region on screen and recognize text locally via Windows Media OCR — no image leaves your PC.
- **Two Reading Modes**: Compare multiple services side by side in the full floating panel, or switch to the minimal overlay to show the first complete result — selection translation and screenshot OCR can each default to Minimal mode independently.
- **Bidirectional Language Preferences and Replacement**: Set a native and a foreign language for automatic direction selection, then preview selected-text translations before writing them back. Guarded direct replacement is optional.
- **Structured Dictionary & Vocabulary**: Built-in ECDICT offline dictionary (English–Chinese and Chinese reverse lookup) and zero-key Youdao Web dictionary with UK/US IPA phonetics, pronunciation playback, numbered multi-sense POS breakdowns (with expandable bilingual examples and configurable default sense count), clickable inflections & word-family lookup, and Markdown vocabulary export.
- **Developer-Friendly Utilities**: Automatic URL-safe identifier splitting (`camelCase`, `snake_case`, `kebab-case`, `CONSTANT_CASE`, `PascalCase`), code-comment / Markdown stripping, temporary per-panel translation style switching (supported by Bilibili Index and LLM services), and on-demand custom glossary injection.
- **Native & Privacy-First**: Single standalone `glosyn.exe` with a GPU-accelerated GPUI interface, headless background idle, dark/light theme, adjustable UI scaling (`90%`–`125%`), taskbar-adaptive tray icon, API keys stored in Windows Credential Manager, and SHA-256 verified self-updates.

## Quick Start

1. Download the latest `glosyn.exe` from [GitHub Releases](https://github.com/pastchais/glosyn/releases).
2. Run `glosyn.exe` directly and press `Ctrl+Alt+A` to open the panel, type text, and press `Enter`. **Bilibili Index** and the **Offline ECDICT Dictionary** work out of the box with zero configuration (and **Youdao Web** / **Google Translate** can also be enabled without API keys).
3. Right-click the system tray icon (or run `glosyn.exe --settings`) to open **Preferences**. Verify integrity by comparing `Get-FileHash` SHA-256 values against `SHA256SUMS.txt`.

## Translation Services

Enable engines under **Settings → Translation Services**, drag handles to prioritize, and save. Enabled engines run concurrently; list order determines both card order and the preferred result in Minimal mode.

| Category | Providers |
| --- | --- |
| Out-of-the-box | Bilibili Index, Google Translate, Youdao Web, Offline ECDICT Dictionary |
| LLM / Self-hosted | SiliconFlow, Zhipu GLM, OpenAI-compatible endpoints |
| Provider API Keys | DeepL, Azure, Baidu, Tencent Cloud, Volcengine, Youdao Cloud |

**Custom OpenAI-compatible endpoints.** Click **Add Custom Service**, enter a display name, base URL, model ID, and API key (optional for local servers). Any Chat Completions-compatible server works — e.g., local Ollama at `http://localhost:11434/v1` (loopback addresses automatically bypass system proxies) — with built-in model listing and connection testing before saving.

## Shortcuts

| Action | Default Shortcut |
| --- | --- |
| Open translation panel | `Ctrl+Alt+A` |
| Translate selected text | `Ctrl+Alt+D` or double-tap `Ctrl` |
| Translate and replace selected text | `Ctrl+Alt+R` |
| Screenshot OCR translation | `Ctrl+Alt+S` |
| Toggle minimal overlay | `Ctrl+Alt+F` |
| Copy primary result | `Ctrl+Shift+C` |
| Copy result card 1–9 | `Ctrl+1` – `Ctrl+9` |
| Pin panel / History & vocabulary | `Ctrl+P` / `Ctrl+H` |

The replacement shortcut opens a cancelable preview by default. Direct replacement is off until enabled under **Settings → Translation & Overlay**. Browsers support replacement only when a verifiable single-line input is fully selected. Every binding can be re-recorded or toggled under **Settings → Shortcuts** (toggling off preserves your saved binding). For numbered copy, record `Modifier + 1` once — e.g., setting `Alt+1` automatically maps card 3 to `Alt+3`.

## Data & Privacy

- **Local-first**: Screenshot OCR, language detection, and default speech run locally on Windows. Selection capture uses UI Automation first and backs up/restores the clipboard (with in-panel recovery if needed). Online translation sends text to the enabled providers, and enabling Youdao online pronunciation in General settings sends an English word or short phrase to Youdao when you play it.
- **Secure credentials**: API keys are stored natively in **Windows Credential Manager** under `glosyn`.
- **Portable data layout**: Default config and history live in `%APPDATA%\glosyn\` (`settings.json`, `history.json`). You can disable history, migrate the data or custom dictionary directory in Settings, or export starred words to `vocabulary.md`.
- **Verified updates**: Update checks are manual by default. Built-in mirrors, custom mirrors, or GitHub can deliver the binary. Glosyn verifies its SHA-256 against official GitHub release metadata or the official checksum manifest before installation. If verification is unavailable, you can retry the update.

## Build from Source

Requires Windows x64, Rust stable (`1.89+`, MSVC toolchain), Visual Studio C++ Build Tools, and Windows SDK. Run in PowerShell 7:

```powershell
cargo run --locked -- --settings
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
./scripts/build-release.ps1
```

Release binaries are written to `target\release\glosyn.exe`.

- **Branches & CI**: `main` tracks stable releases, `dev` tracks active development. Both branches run automated Windows CI (format, Clippy, tests, preview `glosyn.exe` build). Pushing a `v*` tag builds and publishes `glosyn.exe` and `SHA256SUMS.txt` to GitHub Releases. See [.github/workflows/ci.yml](.github/workflows/ci.yml) and [.github/workflows/release.yml](.github/workflows/release.yml).

## Acknowledgments & License

Glosyn builds on the desktop selection-translation ergonomics of [doyuli/sotto](https://github.com/doyuli/sotto), re-engineered for Windows in Rust, GPUI and GPUI Kit. Offline dictionary data is powered by [ECDICT](https://github.com/skywind3000/ECDICT). Licensed under the [MIT License](LICENSE).
