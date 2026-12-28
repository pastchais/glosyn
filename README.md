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

- **Instant Triggers**: Double-tap `Ctrl`, press `Ctrl+Alt+D` or use the selection toolbar or micro-badge. Press `Ctrl+Alt+A` to type directly.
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

1. Download and extract the Windows x64 ZIP or download `glosyn.exe` directly from [GitHub Releases](https://github.com/pastchais/glosyn/releases). Both contain the same portable executable. Before upgrading, [back up your data](#upgrade-and-recovery).
2. Run `glosyn.exe` to open the translation panel. Press `Ctrl+Alt+A` to bring it back after hiding it. **Bilibili Index** and **Offline ECDICT Dictionary** work out of the box with zero configuration (**Youdao Web** and **Google Translate** can also be enabled without API keys).
3. Right-click the system tray icon (or run `glosyn.exe --settings`) to open **Preferences** and customize languages, shortcuts, and translation engines.

Use `glosyn.exe --hidden` to start in the tray. Seeing two processes for the same executable is normal: one handles the tray and hotkeys, the other displays the UI. With windows hidden and all pins closed, the UI process exits after about 60 seconds of inactivity. For troubleshooting, quit from the tray and run `glosyn.exe --single-process` to use compatibility mode.

> [!TIP]
> Run `Get-FileHash .\glosyn.exe -Algorithm SHA256` in PowerShell and compare the result with the `glosyn.exe` line in `SHA256SUMS.txt` for that release. The ZIP has its own line for verification before extraction.

## Usage Workflows

### Interaction Overview

```mermaid
flowchart LR
    T["Triggers"] --> S["Selection: Double-tap Ctrl / Ctrl+Alt+D / Toolbar / Micro-badge"]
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
- **Selection toolbar**: Search for `toolbar` in Settings to choose the toolbar or micro-badge. Pick and reorder quick actions such as Translate, Polish and Replace. Other available actions appear under More.
- **Automatic direction**: Choose your native and preferred foreign languages during onboarding or in settings. Text in your native language is translated to the foreign language; other languages are translated to your native language.
- **Pin & Follow**: Pin the translation bubble, then enable Follow in the bubble or tray to replace its contents as you select new text. Pausing automatic selection in the tray pauses follow capture too.
- **Fast input**: Press `Ctrl+Alt+A` to type or paste. Auto-translate shows local cache and offline dictionary results before the online services finish.
- **Local only for this session**: Before sending, enable **本次仅本机** in the tray and check the banner. Only the built-in English–Chinese dictionary, Windows OCR, local speech and text conversions are available. Glosyn skips online and custom services (including loopback), Anki, update checks, downloads and installation. Quitting in this mode skips installation. End the session before installing a staged update. Session text stays out of history, the persistent cache and glossary. If sentence translation is unavailable, copy the original. Close the translation panel or choose **End and clear** to restore normal behavior for the next query. No private text is resubmitted. Already sent requests cannot be recalled, and explicit copies remain on the system clipboard.
- **Bilingual reading**: Switch a multi-paragraph result to bilingual view. Retry or refine a single segment without resending the rest. Edits affect the bilingual copy only; copy the whole document as Markdown.

### 2. Screenshot OCR & Text-Only Extraction

- **Snip & translate**: Press **`Ctrl+Alt+S`** and drag. OCR runs on Windows; the selected translation service receives the recognized text. Right-click to reselect or press `Esc` to cancel.
- **Pin or copy**: Hold `Shift` when releasing the mouse to adjust the crop. Press `P` to pin or `C` to copy the image. Drag a pin to move it, scroll to zoom, `Ctrl+scroll` to change opacity, `T` for OCR translation, and `Esc` or double-click to close. Up to four pins can share a 128 MiB pixel budget.
- **Translated overlay**: Press `Alt+O` after screenshot translation to switch views. Copy the composite image or translation text. The overlay reuses the result and falls back to a text card if alignment is unreliable. Auto-overlay is optional in Screenshot & OCR settings.
- **Text-Only Extraction (`Ctrl` + Drag)**: Hold **`Ctrl`** while dragging to extract text without triggering translation — press `Enter` to copy the recognized text directly, or edit it before translating.
- **Clipboard Image OCR**: Paste an image with `Ctrl+V` in the bubble or choose the tray OCR action to recognize it locally and translate the extracted text.
- **Repeat & Language**: Press `R` to recapture the current contents of the last area. There is no continuous recording. Regular crop coordinates survive UI recycling until exit; local-only coordinates never reach the resident process. Re-enable local-only mode to query a local-only pin again. Press `L` to cycle OCR languages.
- **Independent Minimal Mode**: Under **Settings → Screenshot & OCR**, set the default view for screenshots independently of selection translation. Press `Ctrl+Alt+F` to switch views.

> [!NOTE]
> Local OCR relies on Windows Language OCR packs. If OCR fails on stripped/LTSC Windows builds or specific languages, install the corresponding language pack in Windows **Settings → Time & language → Language & region**.

### 3. In-Place Translation & Replacement (`Ctrl+Alt+R`)

1. Select text inside an editor, input box, or chat app and press **`Ctrl+Alt+R`**.
2. Check the target app and original selection in the preview header. The initial direction follows your native and usual foreign languages. Switch direction, compare results or edit the translation (`Ctrl+Enter` to finish). Expand the tone and bilingual options to change tone or append the original in a new paragraph. Direct replacement and same-language polishing do not append it automatically.
3. Press **`Enter`** to apply the replacement. Verifiable single-line and multi-line input fields in Chrome and Edge support selection replacement; VS Code, WeChat, Feishu, Slack, Discord, and Firefox also support protected pasting. Glosyn verifies the target and selection before writing and waits for the result instead of reporting a timeout as success. `Win+V` is excluded from the paste path. If an app rule is set to preview or copy-only, that policy takes precedence.

> [!TIP]
> **Format checks apply even to direct replacement.** Glosyn checks the content and counts of variables, format tokens (such as `{name}` and `%s`), numbers, HTTP(S) links and code spans. It checks full destinations and counts separately for inline Markdown links and images, including links across soft line breaks, email addresses and relative paths. Reordering is fine. If the checks find a mismatch or cannot identify the markup reliably, edit the result or copy it instead. Reselect if the destination window, selection or original text changes. These checks do not guarantee rich-text formatting.

### 4. Dictionary Lookup & Vocabulary Export

- English words and Chinese reverse lookups surface structured **ECDICT** (and optional **Youdao Web**) cards featuring:
  - UK/US IPA phonetics and audio playback (local Windows TTS by default; enable online Youdao pronunciation under **Settings → Appearance & Overlay**);
  - Numbered part-of-speech senses with expandable bilingual examples (default sense count is configurable);
  - **Clickable inflections** (one-click copy) and **word-family links** (click to look up).
- Star entries to save them to your vocabulary. Press **`Ctrl+H`** to browse history, copy plain text or Markdown and export **`vocabulary.md`** or **`vocabulary-anki.tsv`**. Enable context vocabulary under Learning & Data for review reminders, example sentences and flashcards.
- Switching or successfully reloading an external dictionary invalidates its old lookup cache. A failed reload reports the problem and keeps the previous dictionary. On a failed first load, Glosyn warns you and uses the embedded dictionary.

### 5. Developer Utilities (Naming Cases · Styles · Glossaries)

- **Case conversion**: Code identifiers and developer scenes show horizontal shortcuts in your chosen order. Hover or focus to preview; click to copy. Ordinary OCR sentences do not show them by default. Press `Alt+N` to show conversions for eligible phrases.
- **Per-Panel Translation Styles**: Bilibili Index and LLM providers support quick style switching beside the input bar: **Standard**, **Technical** (keeps code symbols/CLI flags/API names intact), **Academic**, **Natural**, and **Explain** (translation followed by 2–4 concise notes on key terms or error semantics).
- **Custom Styles & App Scenes**: Add up to four custom prompts and select styles with `Alt+1`–`Alt+9`. Per-app scene rules can choose a style, target language, comment/newline cleanup, and replacement policy. Built-in IDE, chat, PDF-reader, and browser-PDF scenes provide sensible starting presets.
- **PDF line breaks**: With newline cleanup enabled, Glosyn rejoins wrapped prose and split English words while preserving paragraphs, lists, fenced code and link boundaries. This affects the translation request, not the original text available to copy.
- **Save a glossary term**: Select a translated word on a full result card, click the book icon, enter the source term and confirm the translation. Short results can also be edited directly in the dialog. Undo from the confirmation notice. Subsequent results from glossary-aware engines show how many terms matched the prompt, not a guarantee that the model used them. Edit conflicts in Settings.
- **On-Demand Custom Glossary**: Add rules under **Settings → Developer & Advanced → Translation Styles & Glossary** and save the settings. Glosyn injects only rules whose source terms appear in the current input:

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

- **Search and undo**: Press `Ctrl+K` or type `/` outside a text field. Adjust matching settings in place, reorder active services or undo the last change. Credentials, endpoints and storage paths still require explicit saving.
- **Windows sign-in** offers Off, Silent tray and Open translation panel under Appearance & Overlay → Startup & Updates. Changes save immediately. Existing automatic startup preferences use the silent tray. After moving the executable, launch it from the new location, select Repair startup path and check Windows Startup Apps.
- **Update checks** are manual by default. Notify only checks for new versions. Download in background and install on exit keeps the download running when the panel closes or the UI process exits. An interrupted transfer can resume within the same task. Quitting Glosyn ends the transfer.
- **Installing an update** requires a verified download. Choose Restart to update, or quit from the tray if you selected installation on exit. Glosyn stays closed after that installation. Use Restart to update if Windows requires administrator approval. Save drafts, close pinned images or finish replacements when prompted. Preview releases and mirrors are under Details & Advanced Options.
- **Interface scaling** applies the percentage shown on each button. Existing 122% and 92% preferences remain active and display their actual value until you pick another size.
- **Minimal mode**: New installs and configurations without an explicit preference try services sequentially; existing choices are kept. Search settings for “hedge” to allow a second enabled, configured engine to receive the same source after 900 ms without a response from the primary. This may incur additional usage. Full mode still queries enabled services in parallel.
- **LLM Presets**: Add DeepSeek, local Ollama, LM Studio, or OpenRouter with a preset endpoint and model, then edit the fields as needed.
- **What's New & Bubble Width**: Open What's New from Settings to review release notes. Drag the bubble edge to resize it.

### Screenshots

| Minimal Overlay | In-Place Replacement Preview |
| :---: | :---: |
| <img src="assets/screenshots/minimal-overlay.png" alt="Minimal overlay mode" width="410" /> | <img src="assets/screenshots/replace-preview.png" alt="In-place replacement preview" width="410" /> |
| **Developer Naming Pills & Hover Preview** | **Global & In-Panel Shortcuts** |
| <img src="assets/screenshots/dev-naming.png" alt="Developer naming conversion with hover preview" width="410" /> | <img src="assets/screenshots/settings-hotkeys.png" alt="Shortcut preferences" width="410" /> |

## Translation Services

Under **Settings → Translation Engines**, enable engines and prioritize them by dragging or using the arrows. These changes take effect immediately. Save credentials and endpoint changes explicitly. Full mode runs enabled engines concurrently; their order determines card order and the preferred engine in Minimal mode.

| Category | Providers | Notes |
| --- | --- | --- |
| **Out-of-the-box** | Bilibili Index, Google Translate, Youdao Web, Offline ECDICT Dictionary | Zero API keys required; Bilibili Index & ECDICT are enabled by default |
| **LLM / Self-hosted** | SiliconFlow, Zhipu GLM, OpenAI, Custom OpenAI-compatible endpoints | Streaming, translation styles, and on-demand glossaries |
| **Provider API Keys** | DeepL, Azure, Baidu, Tencent Cloud, Volcengine, Youdao Cloud | Keys saved securely in Windows Credential Manager |

<details>
<summary>Connect local Ollama or any OpenAI-compatible server (3 steps)</summary>

1. Under **Settings → Translation Engines**, click **Add Custom Service**.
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
| Toggle case conversion for phrases | `Alt+N` |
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
- **Local storage**: The default folder is `%APPDATA%\glosyn\`. Learning & Data settings control history, storage paths and the local translation cache (`translate-cache.bin`), which is enabled with history by default and can be disabled or cleared separately.
- **Context vocabulary and Anki**: Both are off by default and can be enabled independently. Export starred entries as TSV or send them to a local AnkiConnect instance. Test the connection to preview the selected model’s fields. Sync skips duplicates. Each new note carries a tag based on the headword, language pair and ordered model fields. Explicit updates require a unique note, matching tag, deck, model and case-sensitive headword. They replace the meaning and fill only blank fields for separate examples and pronunciation. Glosyn skips legacy notes without this tag and ambiguous fields. Check unconfirmed results in Anki.
- **Verified updates & diagnostics**: Update checks are manual by default, supporting built-in mirrors, custom mirrors, or direct GitHub downloads with SHA-256 verification against official release metadata/checksums. Export diagnostic reports under **Settings → About & Diagnostics** when troubleshooting.

### Upgrade and Recovery

1. **Before upgrading**, quit from the tray and back up the executable and the entire data folder. If you use custom paths, include `%APPDATA%\glosyn\bootstrap.json` and your external dictionary folder. Windows Credential Manager stores API keys separately.
2. **To restore v0.8 data**, exit all instances and restore `settings.json`, `history.json` and its matching `history.json.wal` (if present) from the same backup. If the backup contains only a snapshot, move any existing journal out of the destination folder first.
   If Glosyn reports duplicate fields, a damaged journal or a snapshot mismatch, back up the originals before retrying. Keep both folders intact during a move. Don't delete the journal to dismiss the error: it may contain recent lookups, stars and reviews. Legacy entries without a usable source, translation or target language stay out of flashcard review.
3. **If a restart update fails**, Glosyn checks the file hashes and attempts to restore the previous executable. If the first manual launch fails after installation on exit, preserve the current program, data and any `glosyn.exe.glosyn-update.json` record and `glosyn.exe.glosyn-update-*.old` backup beside the executable. Glosyn keeps the backup if the tray or an enabled global shortcut is unavailable. Resolve the conflict or disable the unused shortcut, then restart. If the recovery record remains, check the backup and folder permissions before another installation.
4. **To return to v0.7.1**, quit Glosyn and restore the program and data you backed up before upgrading. The v0.7.1 updater can leave an `.old` file without a recovery record. Verify its hash against that release’s checksum before copying it back as `glosyn.exe`, or download and verify a fresh copy. Never point v0.7.1 at a v0.8 data folder: it reads only the history snapshot and can lose journal entries.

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

- **Branches & CI** use `main` for stable releases and `dev` for development. Both run Windows CI with formatting, Clippy, tests and a preview build. Pushing a `v*` tag matching the package version publishes `Glosyn-<tag>-windows-x64.zip`, `glosyn.exe` and `SHA256SUMS.txt`. See [.github/workflows/ci.yml](.github/workflows/ci.yml) and [.github/workflows/release.yml](.github/workflows/release.yml).

## Acknowledgments & License

Glosyn builds on the desktop selection-translation ergonomics of [doyuli/sotto](https://github.com/doyuli/sotto), re-engineered for Windows in Rust, GPUI and GPUI Kit. Offline dictionary data is powered by [ECDICT](https://github.com/skywind3000/ECDICT). Licensed under the [MIT License](LICENSE).
