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
  <a href="#quick-start">Quick Start</a> ·
  <a href="#usage-workflows">Usage Workflows</a> ·
  <a href="#translation-services">Translation Services</a> ·
  <a href="#shortcuts">Shortcuts</a> ·
  <a href="#data--privacy">Data &amp; Privacy</a> ·
  <a href="#build-from-source">Build from Source</a>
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

---

## Highlights

- **Instant Triggers**: Translate selected text via double-tap `Ctrl`, `Ctrl+Alt+D`, an optional floating micro-badge, or direct typing with `Ctrl+Alt+A`.
- **Local Screenshot OCR**: Snip any screen region with local Windows Media OCR — zero images leave your PC; hold `Ctrl` while dragging to extract text without translating.
- **Full & Minimal Reading Modes**: Minimal mode progressively cascades across online providers when a result is unavailable. Expand to compare translations and switch the preferred result with Compare Translations / Try Another Translation.
- **Bidirectional Language Preferences & Protected Replacement**: Set native and foreign languages for automatic direction switching. Level-2 replacement protects selected text in VS Code, WeChat, Feishu, Slack, Discord, and Firefox, including partial and multi-line selections, while excluding the `Win+V` clipboard-history gesture. Same-language text can be polished with Polish.
- **Screenshot & Clipboard OCR**: Run local Windows OCR on a snip or paste a clipboard image with `Ctrl+V` or the tray. Repeat the last crop with `R` while snipping and cycle OCR languages with `L` or in Settings.
- **Selection & Writing Helpers**: Pin a bubble and enable Follow to translate new selections in place, with the tray showing the same state. Local spelling suggestions appear in 0 ms and English word prefixes offer completions.
- **Structured Dictionary & Vocabulary**: Built-in offline ECDICT (EN↔ZH) and zero-key Youdao Web dictionary provide IPA, audio, examples, inflections, lookup-count reminders, Markdown and Anki TSV exports, plus a 30-second flashcard quiz.
- **Developer Utilities**: Auto-split code identifiers, compact horizontal naming-case buttons, custom prompt styles (`Alt+1`–`Alt+9`), and per-app scene and replacement rules.
- **Settings & Updates**: What's New is available from Settings. Most preferences apply instantly, LLM endpoints have one-click DeepSeek, Ollama, LM Studio, and OpenRouter presets, and bubble width can be adjusted by dragging its edge.
- **Native & Privacy-First**: Single standalone `glosyn.exe`, GPU-accelerated GPUI UI, headless tray idle, API keys stored in Windows Credential Manager, and SHA-256 verified updates.

## Quick Start

1. Download the latest portable `glosyn.exe` from [GitHub Releases](https://github.com/pastchais/glosyn/releases).
2. Run `glosyn.exe` and press `Ctrl+Alt+A` to open the panel and start typing. **Bilibili Index** and **Offline ECDICT Dictionary** work out of the box with zero configuration (**Youdao Web** and **Google Translate** can also be enabled without API keys).
3. Right-click the system tray icon (or run `glosyn.exe --settings`) to open **Preferences** and customize languages, shortcuts, and translation engines.

> [!TIP]
> Verify your download in PowerShell by comparing `Get-FileHash .\glosyn.exe` against `SHA256SUMS.txt` on the release page.

## Usage Workflows

### Interaction Overview

```mermaid
flowchart LR
    T["Triggers"] --> S["Selection: Double-tap Ctrl / Ctrl+Alt+D / Micro-badge"]
    T --> I["Direct Input: Ctrl+Alt+A"]
    T --> O["Screenshot: Ctrl+Alt+S"]
    T --> R["Replace: Ctrl+Alt+R"]

    S --> M["Full Panel / Minimal Overlay"]
    I --> M
    O -->|"Drag to snip"| M
    O -->|"Hold Ctrl + drag"| OT["Local text only → Enter to copy / edit & translate"]
    R --> RP["Preview & edit candidates → Enter to write back / copy fallback"]
```

### 1. Selection & Direct-Input Translation

- **Instant Selection**: Select text anywhere and **double-tap `Ctrl`** or press **`Ctrl+Alt+D`**.
- **Optional Floating Micro-Badge**: Enable the selection micro-badge under **Settings → Shortcuts** to show a lightweight icon near your cursor when selecting text — it never touches the clipboard until you click it.
- **Auto Direction**: Configure your native and foreign languages under **Settings → General → Translation & Overlay** so Glosyn automatically flips direction based on the detected input language.
- **Pin & Follow**: Pin the translation bubble, then enable Follow in the bubble or tray to replace its contents as you select new text. Pausing automatic selection in the tray pauses follow capture too.
- **Fast Input & Paste**: Press `Ctrl+Alt+A` to type or click **Paste & Translate**. With auto-translate enabled, local cache and offline ECDICT results appear in ~40 ms while online engines stream concurrently after debounce.

### 2. Screenshot OCR & Text-Only Extraction

- **Snip & Translate**: Press **`Ctrl+Alt+S`**, drag across any screen region, and release to recognize and translate locally (right-click to re-select, `Esc` to cancel).
- **Text-Only Extraction (`Ctrl` + Drag)**: Hold **`Ctrl`** while dragging to extract text without triggering translation — press `Enter` to copy the recognized text directly, or edit it before translating.
- **Clipboard Image OCR**: Paste an image with `Ctrl+V` in the bubble or choose the tray OCR action to recognize it locally and translate the extracted text.
- **Repeat & Language**: While the snipping overlay is open, press `R` to repeat the last crop or `L` to cycle OCR languages. Change the full language list under Settings → OCR.
- **Independent Minimal Mode**: Under **Settings → General → Translation & Overlay**, configure screenshot OCR to open in Minimal mode independently from selection translation, or press `Ctrl+Alt+F` anytime to toggle.

> [!NOTE]
> Local OCR relies on Windows Language OCR packs. If OCR fails on stripped/LTSC Windows builds or specific languages, install the corresponding language pack in Windows **Settings → Time & language → Language & region**.

### 3. In-Place Translation & Replacement (`Ctrl+Alt+R`)

1. Select text inside an editor, input box, or chat app and press **`Ctrl+Alt+R`**.
2. By default, Glosyn opens a cancelable **Replacement Preview**: expand the source, switch direction, compare provider candidates, or edit the translation (`Ctrl+Enter` to finish editing). For text already in the target language, choose Polish to improve wording without translating it.
3. Press **`Enter`** to apply the replacement. Level-2 protected paste supports VS Code, WeChat, Feishu, Slack, Discord, and Firefox, including multi-line and partial selections. Glosyn verifies the target and selection before writing. `Win+V` is excluded from the paste path. If an app rule is set to preview or copy-only, that policy takes precedence.

> [!TIP]
> Enable **Direct Replacement** under **Settings → General → Translation & Overlay** if you prefer skipping the preview step.

### 4. Dictionary Lookup & Vocabulary Export

- English words and Chinese reverse lookups surface structured **ECDICT** (and optional **Youdao Web**) cards featuring:
  - UK/US IPA phonetics and audio playback (local Windows TTS by default; optional online Youdao pronunciation in General settings);
  - Numbered part-of-speech senses with expandable bilingual examples (default sense count is configurable);
  - **Clickable inflections** (one-click copy) and **word-family links** (click to look up).
- Star entries to save them to your vocabulary. Lookup counts surface review reminders. Press **`Ctrl+H`** to browse history, copy plain text or Markdown (`MD`), export **`vocabulary.md`** or Anki-ready **`vocabulary-anki.tsv`**, and start the 30-second flashcard quiz.

### 5. Developer Utilities (Naming Cases · Styles · Glossaries)

- **Identifier Splitting & Case Conversion**: Code identifiers like `getUserProfile` or `user_auth_token` are split automatically for translation (URLs are skipped). When translating phrases into English identifiers, horizontal naming pills (`camelCase`, `PascalCase`, `snake_case`, `CONSTANT_CASE`, `kebab-case`) appear at the bottom with hover preview and one-click copy.
- **Per-Panel Translation Styles**: Bilibili Index and LLM providers support quick style switching beside the input bar: **Standard**, **Technical** (keeps code symbols/CLI flags/API names intact), **Academic**, **Natural**, and **Explain** (translation followed by 2–4 concise notes on key terms or error semantics).
- **Custom Styles & App Scenes**: Add up to four custom prompts and select styles with `Alt+1`–`Alt+9`. Per-app scene rules can choose a style, target language, comment/newline cleanup, and replacement policy. Built-in IDE, chat, PDF-reader, and browser-PDF scenes provide sensible starting presets.
- **On-Demand Custom Glossary**: Add rules under **Settings → General** — Glosyn injects only rules whose source terms actually appear in the current input:

<details>
<summary>Glossary syntax examples</summary>

```text
# Supports =>, ->, =, or : delimiters, plus # or // comments
GPUI => GPUI
Selection Capture => 划词取词
glosyn.exe = glosyn.exe

# Bare term keeps the original token untranslated
ECDICT
Windows Credential Manager
```

</details>

### 6. Settings & Release Notes

- **Instant-Apply Settings**: Most switches and lightweight preferences take effect as soon as they change. Translation services, credentials, storage paths, and other grouped edits retain their save workflow.
- **LLM Presets**: Add DeepSeek, local Ollama, LM Studio, or OpenRouter with a preset endpoint and model, then edit the fields as needed.
- **What's New & Bubble Width**: Open What's New from Settings to review release notes. Drag the bubble edge to resize it.

### Screenshots

| Minimal Overlay | In-Place Replacement Preview |
| :---: | :---: |
| <img src="assets/screenshots/minimal-overlay.png" alt="Minimal overlay mode" width="410" /> | <img src="assets/screenshots/replace-preview.png" alt="In-place replacement preview" width="410" /> |
| **Developer Naming Pills & Hover Preview** | **Global & In-Panel Shortcuts** |
| <img src="assets/screenshots/dev-naming.png" alt="Developer naming conversion with hover preview" width="410" /> | <img src="assets/screenshots/settings-hotkeys.png" alt="Shortcut preferences" width="410" /> |

## Translation Services

Enable engines under **Settings → Translation Services**, drag handles to prioritize, and save. Enabled engines run concurrently; list order determines both card order and the preferred result in Minimal mode.

| Category | Providers | Notes |
| --- | --- | --- |
| **Out-of-the-box** | Bilibili Index, Google Translate, Youdao Web, Offline ECDICT Dictionary | Zero API keys required; Bilibili Index & ECDICT are enabled by default |
| **LLM / Self-hosted** | SiliconFlow, Zhipu GLM, OpenAI, Custom OpenAI-compatible endpoints | Streaming, translation styles, and on-demand glossaries |
| **Provider API Keys** | DeepL, Azure, Baidu, Tencent Cloud, Volcengine, Youdao Cloud | Keys saved securely in Windows Credential Manager |

<details>
<summary>Connect local Ollama or any OpenAI-compatible server (3 steps)</summary>

1. Under **Settings → Translation Services**, click **Add Custom Service**.
2. Enter a display name, base URL (e.g., `http://localhost:11434/v1` for local Ollama — loopback addresses automatically bypass system proxies), model ID, and API key (optional for local servers).
3. Fetch available models if needed and click **Test Connection** before saving.

</details>

## Shortcuts

### Global Shortcuts

| Action | Default Shortcut | Notes |
| --- | --- | --- |
| Open translation panel | `Ctrl+Alt+A` | Shows panel and focuses input |
| Translate selected text | `Ctrl+Alt+D` or double-tap `Ctrl` | Double-tap `Ctrl` can be toggled separately |
| Translate and replace selection | `Ctrl+Alt+R` | Opens preview by default; `Enter` confirms |
| Screenshot OCR translation | `Ctrl+Alt+S` | Hold `Ctrl` while dragging for text-only extraction |
| Toggle minimal overlay | `Ctrl+Alt+F` | Switches between full panel and minimal mode |
| Pin-follow selection | Bubble Follow button or tray item | Follows selections while the bubble or minimal window is pinned; tray pause suspends capture |
| Clipboard image OCR | `Ctrl+V` in the bubble or tray OCR | Runs OCR locally when the clipboard contains an image and no text |

### In-Panel Shortcuts

| Action | Default Shortcut |
| --- | --- |
| Translate / confirm replacement / copy OCR source | `Enter` |
| Save edited replacement candidate | `Ctrl+Enter` |
| Copy primary result | `Ctrl+Shift+C` |
| Copy result card 1–9 | `Ctrl+1` – `Ctrl+9` |
| Pin panel / History & vocabulary | `Ctrl+P` / `Ctrl+H` |
| Select a translation style | `Alt+1` – `Alt+9` |
| Speak primary result / star current entry | `Alt+S` / `Ctrl+D` |
| Repeat the last crop | `R` in the snipping overlay |
| Cycle OCR language | `L` in the snipping overlay |
| Expand minimal window | `Tab` in Minimal mode |
| Paste clipboard image | `Ctrl+V` in the bubble |
| Cancel replacement or close panel | `Esc` |

> [!TIP]
> Every binding can be re-recorded or toggled under **Settings → Shortcuts** (toggling off preserves your saved binding). For numbered copy, record `Modifier + 1` once — e.g., setting `Alt+1` automatically maps card 3 to `Alt+3`.

## Data & Privacy

- **Local-first**: Screenshot OCR, language detection, and default TTS run locally on Windows. Selection capture uses native controls and UI Automation first, backing up/restoring the clipboard when fallback is needed (with in-panel recovery if another app modifies the clipboard in the meantime).
- **Secure credentials**: API keys are stored natively in **Windows Credential Manager** under `glosyn`, never in plaintext config files.
- **Portable data layout**: Default config and history live in `%APPDATA%\glosyn\` (`settings.json`, `history.json`, and exported `vocabulary.md`). Disable history or relocate the data and dictionary directories anytime in Settings.
- **Flashcards & Anki**: Review metadata stays in local history, and the starred deck exports to Anki TSV.
- **Verified updates & diagnostics**: Update checks are manual by default, supporting built-in mirrors, custom mirrors, or direct GitHub downloads with SHA-256 verification against official release metadata/checksums. Export diagnostics reports under **Settings → About** when troubleshooting.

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
