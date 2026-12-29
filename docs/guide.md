# Glosyn User Guide

[Home](../README.md) · [简体中文](guide.zh-CN.md) · [Shortcuts](#shortcuts) · [Data and privacy](#data-and-privacy) · [Upgrade and recovery](#upgrade-and-recovery)

## Selection and input

Select text and double-tap `Ctrl` or press `Ctrl+Alt+D`. To type or paste, press `Ctrl+Alt+A`. With auto-translation enabled, the panel can show cached results and offline dictionary entries while online engines are working.

- **Selection toolbar** — Enable the toolbar or micro-badge under Selection and Replacement. Choose and reorder quick actions such as Translate, Polish and Replace. Look under More for other actions.
- **Translation window** — Translate on the toolbar, the micro-badge and selection shortcuts use the same layout preference. Fresh installs start in compact mode. Existing preferences stay unchanged. Press `Ctrl+Alt+F` to switch the default or `Tab` to expand the compact window.
- **Reading a translation** — Select the target language at the top, or open Other translations to pick an alternative when available. Press `Enter` to copy the result. Copy the full source beside the original, click a pronunciation to hear the word, or use the speaker and pencil beside the translation. When Markdown is available, use the arrow beside Copy to copy the original formatting.
- **Translation tools** — Select … in the bottom bar for back-translation, tone and bilingual options. Press `Esc` to close the tools. A single available tool appears directly.
- **Language direction** — Choose your native and preferred foreign languages. Text in your native language is translated to the foreign language. Other languages are translated to your native language.
- **Follow** — Pin the panel and choose Follow, or enable it under Settings → Selection and Replacement. Pausing automatic selection in the tray also pauses Follow.
- **System tray** — Left-click to show or hide the panel. Right-click to translate a selection, screenshot or clipboard, pause automatic selection, switch local-only mode, open preferences or quit. When a shortcut conflicts, Preferences opens the shortcuts page.
- **Bilingual reading** — Open a multi-paragraph translation in bilingual view. Retrying or refining a paragraph sends only that paragraph. Edits affect the bilingual copy. Copy Markdown exports the entire bilingual text.

Type `/` in the input field to see commands. For example, `/en /tech 连接超时` requests technical English. Use `/zh`, `/ja` or `/ko` to specify a language, `/auto` for automatic direction and `/polish` for same-language editing. On their own, `/snip` starts screenshot translation, `/ocr` extracts text and `/settings` opens preferences.

## In-place replacement

| Starting point | Action |
| --- | --- |
| You already have a translation | Click Replace on an eligible card to use its result |
| You want to replace the selection | Press `Ctrl+Alt+R` or select Replace on the toolbar. In the preview, check the source and result, then press `Enter` to confirm. If the selection cannot be verified, Glosyn suggests copying instead |
| You want to edit a candidate | Click the pencil beside the translation. Press `Ctrl+Enter` to finish or `Esc` to cancel. An explicit replacement preview also offers Save and Replace |
| You want to improve text in the same language | Choose Polish on the toolbar or beside the original. For dictionary entries, look under … in the bottom bar. Review the result and select Apply or Copy result |

Ordinary translation never writes automatically and hides Replace when the selection cannot be verified. Canceling an edit or saving without changes returns you to reading mode. Use Switch back to translation beside the original to recover the previous translation or edit, even while polishing is pending or after it fails.

Use Tone and bilingual options in the bottom bar to change tone or append the original in another paragraph. Direct replacement and polishing write only the result. Application rules can require a preview or limit the action to copying.

**Which fields can Glosyn update?**

- Glosyn can update verifiable native Windows edit controls and text fields in Chrome and Edge. Partial selections in browser fields and multiline browser text use a preview and guarded paste.
- Direct replacement is off by default. Enable it in Selection and Replacement and set a language pair. When direction, target and formatting checks pass, eligible native fields and fully selected single-line browser fields support a direct write.
- In controls that expose only the text, use translation and copy. Reselect the original if the focus, text or selection changes. If the result is unconfirmed, check the target application before pasting again.

**Format checks** compare variables, placeholders such as `{name}` and `%s`, numbers, HTTP(S) URLs and code spans, including repeated occurrences. Glosyn checks full destinations of inline Markdown links and images separately, including soft line breaks, email addresses and relative paths. Destinations can change order. Edit the result or copy it if verification fails. Rich-text styling depends on the destination editor.

## Screenshots and pins

Press `Ctrl+Alt+S` and drag to select a region. Windows OCR extracts the text, then the current translation service receives it. Right-click to reselect or press `Esc` to cancel. Screenshot and OCR settings control the recognition language, default view and automatic overlay.

Screenshots have their own layout preference. In compact mode, select the target language at the top to translate again. Use the copy icon beside the source to copy recognized text, or press `Enter` to copy the translation. When available, the Text / Overlay switch is at the bottom left of the card. Local-only mode offers a dictionary lookup instead of translation and lets you copy the source if no entry is found.

| Task | Action |
| --- | --- |
| Extract text only | Hold `Ctrl` while dragging. Press `Enter` to copy the text or edit it before translating |
| Read a clipboard image | Press `Ctrl+V` in the panel or choose Translate clipboard in the tray. Pasting gives clipboard text priority |
| Adjust, copy or pin a crop | Hold `Shift` as you release the mouse. Adjust the crop, then press `C` to copy or `P` to pin |
| Work with a pin | Drag to move, scroll to zoom, `Ctrl+scroll` for opacity, `T` for OCR and translation, double-click or `Esc` to close |
| Repeat a crop or change language | In the snipping overlay, `R` captures the current contents of the last region and `L` cycles OCR languages |
| Read a translated overlay | Press `Alt+O` to switch between the overlay and text card. Copy the composite image or translation |

Glosyn supports up to four pins sharing a 128 MiB pixel budget. The overlay reuses the translation and keeps the text card when alignment is unreliable. Normal crop coordinates persist until exit. A local-only crop stays in the UI process. Re-enable local-only mode before running OCR again on a local-only pin.

If OCR fails for a specific language, check its OCR component in Windows Settings → Time & language → Language & region.

## Dictionary and vocabulary

- ECDICT supports English to Chinese lookup and Chinese to English reverse lookup. You can also enable Youdao Web. Cards group meanings by part of speech. Expand examples, click an inflection to copy it or click a related word to look it up. Speech uses Windows voices by default. Online Youdao pronunciation is optional.
- To use an external base dictionary, put `ecdict.csv.gz` or `ecdict.csv` in the dictionary folder. Add or override entries in `dictionary.csv`, `custom_dict.csv` or `custom_dict.tsv`. Reloading successfully refreshes lookups. A failed reload reports the problem and keeps the previous dictionary. Glosyn uses the embedded dictionary if the initial load fails.
- Star a word, then press `Ctrl+H` to browse history and vocabulary. Copy plain text or Markdown, or export `vocabulary.md` and `vocabulary-anki.tsv`.
- Context vocabulary and Anki sync are independent options under Learning and Data. Both start off. Enable context vocabulary for example sentences, review reminders and `/flash` quizzes. For Anki, connect to a local AnkiConnect instance and test the connection to check the model fields. Use Sync or `/anki` to send cards.

Normal sync skips duplicates. Updating one note requires a unique match for its tag, deck, model, language pair and case-sensitive headword. Updates replace the meaning and fill blank example and pronunciation fields. Glosyn skips untagged legacy notes and ambiguous fields. Check unconfirmed results in Anki.

## Naming and glossaries

Code identifiers and developer scenes can show a row of naming formats. Hover or focus to preview a name, then click to copy. Press `Alt+N` to toggle these controls for eligible phrases.

Bilibili Index and LLM services offer Standard, Technical, Academic, Natural and Explain styles. Add up to four custom prompts and choose a style with `Alt+1` through `Alt+9`. Per-application rules can set the style, target language, comment and line-break cleanup, and replacement policy. PDF cleanup rejoins wrapped prose and split words while preserving paragraphs, lists, fenced code and link boundaries. Copy Original retains the original text.

Select a translated term on a full result card, click the book icon, enter the source and confirm. You can undo the save. To enter several terms, open Developer and Advanced → Translation Styles and Glossary and save one rule per line.

```text
GPUI => GPUI
Selection Capture => 划词取词
glosyn.exe = glosyn.exe
ECDICT
```

Supported separators are `=>`, `->`, `=`, `:` and `：`. A bare term requests preservation of the original. Lines starting with `#` or `//` are comments. The match count shows how many terms entered the prompt. The model generates the final wording.

## Translation engines

Enable services under Translation Engines. Drag them or use the arrows to set the card order in the full panel and the priority in minimal mode. [Available services](../README.md#translation-services)

- The full panel sends requests in parallel. Minimal mode tries services sequentially by default. If you enable concurrent backup requests, a delay of 900 ms before the first token can send the same text to a second configured service and incur additional usage.
- Choose a preset for DeepSeek, Ollama, LM Studio or OpenRouter, or enter a compatible endpoint, model ID and key. A local Ollama endpoint is `http://localhost:11434/v1`. Loopback requests bypass the system proxy. Leave the key blank if the local server allows it.
- Fetch models if needed, test the connection and save. Credentials, endpoints and storage paths require an explicit save.

## Shortcuts

Record or disable [global shortcuts](../README.md#shortcuts) in Settings → Shortcuts. Disabled shortcuts keep the saved binding. For numbered copy, record a modifier and `1` once to reserve the entire number row for that modifier.

| Action | Default Shortcut |
| --- | --- |
| Submit in the full panel / copy a compact result / confirm an explicit replacement / copy OCR source | `Enter` |
| Finish editing a translation | `Ctrl+Enter` |
| Shortcut reference | Press `Shift+/` outside an input. Scroll with the wheel, arrow keys or Page Up / Page Down. Press `Esc` to close |
| Copy primary result | `Ctrl+Shift+C` |
| Copy visible result card 1–9 | `Ctrl+1` – `Ctrl+9` |
| Pin panel / History & vocabulary | `Ctrl+P` / `Ctrl+H` |
| Select a translation style | `Alt+1` – `Alt+9` |
| Toggle case conversion for phrases | `Alt+N` |
| Speak primary result / star current entry | `Alt+S` / `Ctrl+D` |
| Expand minimal window | `Tab` in Minimal mode |
| Paste clipboard image | `Ctrl+V` in the bubble |
| Cancel replacement or close panel | `Esc` |

In Settings press `Ctrl+K` or type `/` outside an input field to search. Use `Tab` to focus a sidebar category, `Enter` to open it, and `↑` / `↓` to switch pages. Adjust supported switches and service order in place or undo the last change. Drag the panel edge to resize it.

## Data and privacy

For **local-only mode**, enable **本次仅本机** in the tray before submitting and verify the indicator at the top of the panel. The built-in English–Chinese dictionary, Windows OCR, system speech and local text conversions are available. Glosyn pauses online and custom services (including loopback), Anki, update checks, downloads and installation. Quitting in this mode also skips installation.

Session text stays out of history, the persistent cache and the glossary. Close the translation panel or choose End and Clear to restore your settings for the next query. Glosyn leaves the session text unsent. Requests already sent cannot be recalled, and explicit copies remain on the system clipboard.

| Data | Location or controls |
| --- | --- |
| Preferences and paths | Glosyn uses `%APPDATA%\glosyn\` by default. `settings.json` holds preferences and `bootstrap.json` records custom paths |
| Credentials | The `glosyn` service in Windows Credential Manager |
| History and stars | `history.json` and its matching `history.json.wal`. Manage or move them under Learning and Data |
| Persistent translation cache | `translate-cache.bin` is enabled with history by default and can be disabled or cleared separately |
| Diagnostics | Export a report from Settings → About and Diagnostics |

Glosyn reads native controls and accessibility interfaces to capture a selection. It backs up the clipboard when needed and can offer recovery if another application changes it during capture. Terminals block simulated copy. Use screenshot OCR for text that is available only as pixels.

## Startup and updates

Run `glosyn.exe` to open the panel, `glosyn.exe --settings` for preferences or `glosyn.exe --hidden` to start in the tray. The resident process handles the tray and shortcuts. A second process displays the UI and normally exits after about 60 seconds of inactivity with windows hidden and pins closed. For troubleshooting, quit from the tray and run `glosyn.exe --single-process`.

Under Appearance and Overlay → Startup and Updates, choose Off, Silent Tray or Open Translation Panel for Windows sign-in. After moving the executable, launch it from the new location, choose Repair Startup Path and check Windows Startup Apps.

Under Settings → About and Diagnostics → Updates, checks are manual by default. You can choose notifications or background download with installation on exit. An orange dot on the tray icon indicates an update action. Right-click to find the action above Preferences. Hover over the tray icon to see download progress. Skipping a release suppresses automatic reminders and installation for that version. A manual check can still find it.

With automatic checks enabled, Glosyn normally checks about six seconds after startup and every four hours thereafter. Restarts within 15 minutes reuse recent checks for the same app version and channel, but pending releases are checked again online. After failures, Glosyn retries in 2, then 10, then 30 minutes and every 30 minutes thereafter. Local-only mode pauses checks.

Downloads continue with the panel hidden and can resume within the same task. Quitting the program ends the task. Advanced Options contains preview releases and mirrors. If a download is already offered, expand Advanced Options to check again.

Once the download passes verification, choose Restart to Update. With installation on exit enabled, quit from the tray to install and leave Glosyn closed. Use Restart to Update if Windows requires administrator approval. Save drafts, close pins or finish replacements when prompted.

## Upgrade and recovery

1. **Back up** the executable and the entire data directory after quitting from the tray. With custom paths, also save `%APPDATA%\glosyn\bootstrap.json` and your external dictionary folder. Windows Credential Manager stores API keys separately.
2. **Restore** with all instances closed. Use `settings.json`, `history.json` and the matching `history.json.wal` (if present) from one backup. If the backup contains only a snapshot, move the existing journal out of the destination first. Preserve originals and both folders if you see duplicate fields, a damaged journal or a snapshot mismatch. The journal may contain recent lookups, stars and reviews.
3. **If a restart update fails**, Glosyn checks file hashes and attempts to restore the previous executable. If startup fails, keep the program, data, `glosyn.exe.glosyn-update.json` and any `glosyn.exe.glosyn-update-*.old` backup beside the executable. Resolve tray or shortcut conflicts and restart. Check backup files and folder permissions if the recovery record persists.
4. **To roll back**, restore the executable and matching data from your pre-upgrade backup. Snapshot-only versions miss journal entries. If only an `.old` file remains, verify its hash against the matching release’s `SHA256SUMS.txt` before restoring it.
