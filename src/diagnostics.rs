//! Lightweight, privacy-first in-memory diagnostic ring buffer and report exporter.
//!
//! Never records API keys, credentials, raw user text, translations, or clipboard
//! payloads. Text is summarized only by character counts, script breakdown, and a
//! truncated SHA-256 fingerprint so reports can be safely shared for debugging.

use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{config, platform, screen, updater};

const MAX_MEMORY_ENTRIES: usize = 800;
const MAX_LOG_FILE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    System,
    Trigger,
    Selection,
    Clipboard,
    Replacement,
    Translate,
    Updater,
    Probe,
}

impl Category {
    fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Trigger => "trigger",
            Self::Selection => "selection",
            Self::Clipboard => "clipboard",
            Self::Replacement => "replacement",
            Self::Translate => "translate",
            Self::Updater => "updater",
            Self::Probe => "probe",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct DiagnosticEntry {
    pub seq: u64,
    pub ts: String,
    pub uptime_ms: u64,
    pub level: &'static str,
    pub category: &'static str,
    pub event: &'static str,
    pub fields: Value,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct HookHealth {
    pub keyboard_hook: Option<bool>,
    pub mouse_hook: Option<bool>,
    pub foreground_hook: Option<bool>,
}

struct DiagnosticsState {
    started_at: Instant,
    next_seq: u64,
    file_logging: bool,
    hooks: HookHealth,
    entries: VecDeque<DiagnosticEntry>,
}

impl DiagnosticsState {
    fn new() -> Self {
        Self {
            started_at: Instant::now(),
            next_seq: 1,
            file_logging: false,
            hooks: HookHealth::default(),
            entries: VecDeque::with_capacity(256),
        }
    }
}

fn state() -> &'static Mutex<DiagnosticsState> {
    static STATE: OnceLock<Mutex<DiagnosticsState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(DiagnosticsState::new()))
}

pub fn set_file_logging(enabled: bool) {
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    guard.file_logging = enabled;
}

pub fn record_hook_status(keyboard: bool, mouse: bool, foreground: bool) {
    {
        let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
        guard.hooks = HookHealth {
            keyboard_hook: Some(keyboard),
            mouse_hook: Some(mouse),
            foreground_hook: Some(foreground),
        };
    }
    let level = if keyboard && mouse && foreground {
        Level::Info
    } else {
        Level::Warn
    };
    record(
        level,
        Category::System,
        "hooks_initialized",
        json!({
            "keyboard": keyboard,
            "mouse": mouse,
            "foreground": foreground,
        }),
    );
}

fn retain_metadata(fields: &mut Value) {
    match fields {
        Value::Object(values) => values.retain(|key, value| {
            if value.is_string() {
                return matches!(
                    key.as_str(),
                    "exe"
                        | "class"
                        | "hwnd"
                        | "integrity"
                        | "fullscreen_reason"
                        | "control_class"
                        | "focused_control_hwnd"
                        | "focused_control_class"
                        | "owner_exe"
                        | "current_owner_exe"
                        | "clipboard_owner_exe"
                        | "source_lang"
                        | "target_lang"
                        | "detected"
                        | "local_detected"
                        | "from_target"
                        | "to_target"
                        | "fp"
                        | "action"
                        | "version"
                        | "tag"
                        | "stage"
                );
            }
            if key != "clipboard_formats" {
                retain_metadata(value);
            }
            true
        }),
        Value::Array(values) => {
            values.retain(|value| !value.is_string());
            values.iter_mut().for_each(retain_metadata);
        }
        Value::String(_) => *fields = Value::Null,
        _ => {}
    }
}

pub fn record(level: Level, category: Category, event: &'static str, mut fields: Value) {
    retain_metadata(&mut fields);
    let (entry, write_file) = {
        let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
        let seq = guard.next_seq;
        guard.next_seq = guard.next_seq.wrapping_add(1);
        let entry = DiagnosticEntry {
            seq,
            ts: utc_timestamp_iso8601(),
            uptime_ms: guard.started_at.elapsed().as_millis() as u64,
            level: level.as_str(),
            category: category.as_str(),
            event,
            fields,
        };
        if guard.entries.len() >= MAX_MEMORY_ENTRIES {
            guard.entries.pop_front();
        }
        guard.entries.push_back(entry.clone());
        (entry, guard.file_logging)
    };
    if write_file {
        append_to_log_file(&entry);
    }
}

pub fn info(category: Category, event: &'static str, fields: Value) {
    record(Level::Info, category, event, fields);
}

pub fn warn(category: Category, event: &'static str, fields: Value) {
    record(Level::Warn, category, event, fields);
}

pub fn error(category: Category, event: &'static str, fields: Value) {
    record(Level::Error, category, event, fields);
}

/// Summarize arbitrary user text without leaking any raw characters.
pub fn text_summary(text: &str) -> Value {
    let mut han = 0usize;
    let mut kana = 0usize;
    let mut hangul = 0usize;
    let mut latin = 0usize;
    let mut digits = 0usize;
    let mut other_alpha = 0usize;
    for c in text.chars() {
        if c.is_ascii_digit() {
            digits += 1;
        } else if c.is_alphabetic() {
            let u = c as u32;
            if matches!(
                u,
                0x3400..=0x4DBF
                    | 0x4E00..=0x9FFF
                    | 0xF900..=0xFAFF
                    | 0x20000..=0x2EBEF
                    | 0x30000..=0x3134F
            ) {
                han += 1;
            } else if matches!(u, 0x3041..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9D) {
                kana += 1;
            } else if matches!(u, 0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF) {
                hangul += 1;
            } else if matches!(
                u,
                0x0041..=0x005A | 0x0061..=0x007A | 0x00C0..=0x024F | 0x1E00..=0x1EFF
            ) {
                latin += 1;
            } else {
                other_alpha += 1;
            }
        }
    }
    let digest = Sha256::digest(text.as_bytes());
    let fp = hex::encode(&digest[..4]);
    json!({
        "chars": text.chars().count(),
        "bytes": text.len(),
        "lines": text.lines().count(),
        "han": han,
        "kana": kana,
        "hangul": hangul,
        "latin": latin,
        "digits": digits,
        "other_alpha": other_alpha,
        "fp": fp,
    })
}

pub fn log_file_path() -> PathBuf {
    config::data_dir().join("diagnostics.log")
}

pub fn diagnostics_dir() -> PathBuf {
    config::data_dir().join("diagnostics")
}

fn append_to_log_file(entry: &DiagnosticEntry) {
    static FILE_LOCK: Mutex<()> = Mutex::new(());
    let _guard = if std::thread::panicking() {
        let Ok(lock) = FILE_LOCK.try_lock() else {
            return;
        };
        lock
    } else {
        FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    };
    let path = log_file_path();
    let Some(parent) = path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    if fs::metadata(&path)
        .map(|m| m.len() >= MAX_LOG_FILE_BYTES)
        .unwrap_or(false)
    {
        let prev = parent.join("diagnostics.prev.log");
        let _ = fs::remove_file(&prev);
        let _ = fs::rename(&path, &prev);
    }
    if let Ok(line) = serde_json::to_string(entry)
        && let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path)
    {
        let _ = writeln!(file, "{line}");
    }
}

/// Install a panic hook that appends panic metadata to `diagnostics.log` before delegating.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        // A panic can originate inside diagnostics. Never wait for that same lock.
        if !state().try_lock().is_ok_and(|state| state.file_logging) {
            previous(panic_info);
            return;
        }
        let location = panic_info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".into());
        let entry = DiagnosticEntry {
            seq: 0,
            ts: utc_timestamp_iso8601(),
            uptime_ms: 0,
            level: "error",
            category: "system",
            event: "panic",
            fields: json!({
                "location": location,
            }),
        };
        append_to_log_file(&entry);
        previous(panic_info);
    }));
}

fn proxy_kind() -> &'static str {
    if platform::has_env_proxy() {
        "env"
    } else if platform::system_proxy_url().is_some() {
        "system"
    } else {
        "none"
    }
}

fn sanitized_settings(settings: &config::Settings) -> Value {
    let excluded_count = settings
        .hotkeys
        .excluded_apps
        .split([',', ';', '\n', '\r'])
        .filter(|s| !s.trim().is_empty())
        .count();
    json!({
        "target_language": settings.target_language,
        "language_pair": settings.language_pair,
        "direct_replacement": settings.direct_replacement,
        "minimal_translation": settings.minimal_translation,
        "ocr_minimal": settings.ocr_minimal,
        "auto_hide": settings.bubble.auto_hide,
        "fullscreen_dnd": settings.fullscreen_dnd,
        "diagnostics_logging": settings.diagnostics_logging,
        "double_ctrl": settings.hotkeys.double_ctrl,
        "selection_badge": settings.hotkeys.selection_badge,
        "selection_badge_ibeam": settings.hotkeys.selection_badge_ibeam,
        "excluded_apps_count": excluded_count,
        "ui_scale": settings.ui_scale,
        "history_enabled": settings.history_enabled,
        "auto_translate_ms": settings.auto_translate_ms,
        "enabled_services": settings.services.enabled,
        "update_auto_check": settings.update.auto_check,
        "update_auto_update": settings.update.auto_update,
        "update_include_prerelease": settings.update.include_prerelease,
        "update_mirror_mode": if settings.update.mirror.eq_ignore_ascii_case(config::UPDATE_MIRROR_AUTO) {
            "auto"
        } else if settings.update.mirror.eq_ignore_ascii_case(config::UPDATE_MIRROR_DIRECT) {
            "direct"
        } else {
            "configured"
        },
        "offline_update_key_embedded": updater::signature::builtin_public_key().is_some(),
    })
}

fn update_state_summary(state: &updater::UpdateState) -> Value {
    match state {
        updater::UpdateState::Idle => json!({ "status": "idle" }),
        updater::UpdateState::Checking => json!({ "status": "checking" }),
        updater::UpdateState::UpToDate { .. } => json!({ "status": "up_to_date" }),
        updater::UpdateState::Skipped { tag } => json!({ "status": "skipped", "tag": tag }),
        updater::UpdateState::Available(info) => json!({ "status": "available", "tag": info.tag }),
        updater::UpdateState::Downloading { info, progress } => json!({
            "status": "downloading",
            "tag": info.tag,
            "downloaded": progress.downloaded,
            "total": progress.total,
        }),
        updater::UpdateState::ReadyToRestart { info, staged } => json!({
            "status": "ready_to_restart",
            "tag": info.tag,
            "needs_elevation": staged.needs_elevation,
        }),
        updater::UpdateState::SavingHistory { info, .. } => {
            json!({ "status": "saving_history", "tag": info.tag })
        }
        updater::UpdateState::Installing => json!({ "status": "installing" }),
        updater::UpdateState::Restarting => json!({ "status": "restarting" }),
        updater::UpdateState::Failed { info, staged, .. } => json!({
            "status": "failed",
            "tag": info.as_ref().map(|i| i.tag.as_str()),
            "has_staged": staged.is_some(),
        }),
    }
}

fn environment_snapshot(
    settings: &config::Settings,
    hotkey_errors: &[String],
    update_state: &updater::UpdateState,
) -> Value {
    let (hooks, event_count) = {
        let guard = state().lock().unwrap_or_else(|e| e.into_inner());
        (guard.hooks, guard.entries.len())
    };
    let monitors: Vec<Value> = screen::all_monitors()
        .into_iter()
        .map(|m| {
            json!({
                "x": m.x,
                "y": m.y,
                "width": m.width,
                "height": m.height,
                "work": [m.work_x, m.work_y, m.work_width, m.work_height],
                "scale": m.scale,
                "primary": m.is_primary,
            })
        })
        .collect();
    json!({
        "generated_at": utc_timestamp_iso8601(),
        "app_version": env!("CARGO_PKG_VERSION"),
        "git_hash": env!("GLOSYN_GIT_HASH"),
        "arch": std::env::consts::ARCH,
        "os": platform::windows_version_string(),
        "elevated": platform::is_current_process_elevated(),
        "proxy_kind": proxy_kind(),
        "hooks": hooks,
        "hotkey_error_count": hotkey_errors.len(),
        "monitors": monitors,
        "settings": sanitized_settings(settings),
        "updater": update_state_summary(update_state),
        "buffered_events": event_count,
    })
}

/// Compact clipboard-friendly environment summary for quick bug reports.
pub fn build_summary(
    settings: &config::Settings,
    hotkey_errors: &[String],
    update_state: &updater::UpdateState,
) -> String {
    let hooks = state().lock().unwrap_or_else(|e| e.into_inner()).hooks;
    let monitors = screen::all_monitors();
    let scales: Vec<String> = monitors
        .iter()
        .map(|m| {
            format!(
                "{}x{}@{}%",
                m.width,
                m.height,
                (m.scale * 100.0).round() as u32
            )
        })
        .collect();
    let pair = match &settings.language_pair {
        Some(p) => format!("{} <-> {}", p.native, p.foreign),
        None => format!("legacy({})", settings.target_language),
    };
    let elevated = match platform::is_current_process_elevated() {
        Some(true) => "管理员",
        Some(false) => "标准用户",
        None => "未知",
    };
    let mut out = format!(
        "Glosyn v{} ({}) / {} / {}\n\
权限: {} | 代理: {} | 屏幕: {}\n\
语言对: {} | 直接替换: {} | 划词: {} (I-Beam兜底: {}) | 全屏勿扰: {}\n\
钩子: kbd={:?}, mouse={:?}, fg={:?} | 离线签名公钥: {}\n\
更新状态: {}",
        env!("CARGO_PKG_VERSION"),
        env!("GLOSYN_GIT_HASH"),
        platform::windows_version_string(),
        std::env::consts::ARCH,
        elevated,
        proxy_kind(),
        if scales.is_empty() {
            "unknown".into()
        } else {
            scales.join(", ")
        },
        pair,
        settings.direct_replacement,
        if !settings.hotkeys.selection_badge {
            "关闭"
        } else if settings.selection_toolbar.micro_icon {
            "微图标"
        } else {
            "工具栏"
        },
        settings.hotkeys.selection_badge_ibeam,
        settings.fullscreen_dnd,
        hooks.keyboard_hook,
        hooks.mouse_hook,
        hooks.foreground_hook,
        updater::signature::builtin_public_key().is_some(),
        update_state_summary(update_state),
    );
    if !hotkey_errors.is_empty() {
        out.push_str(&format!("\n快捷键告警: {} 项", hotkey_errors.len()));
    }
    out
}

/// Export a sanitized diagnostic JSON bundle into `data_dir()/diagnostics/`.
pub fn export_report(
    settings: &config::Settings,
    hotkey_errors: &[String],
    update_state: &updater::UpdateState,
) -> Result<PathBuf, String> {
    export_report_to(&diagnostics_dir(), settings, hotkey_errors, update_state)
}

fn export_report_to(
    dir: &Path,
    settings: &config::Settings,
    hotkey_errors: &[String],
    update_state: &updater::UpdateState,
) -> Result<PathBuf, String> {
    let entries: Vec<DiagnosticEntry> = state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entries
        .iter()
        .cloned()
        .collect();
    let report = json!({
        "schema": "glosyn-diagnostics/v1",
        "privacy": "no_raw_text_no_credentials_no_clipboard_payloads",
        "environment": environment_snapshot(settings, hotkey_errors, update_state),
        "events": entries,
    });
    let pretty =
        serde_json::to_string_pretty(&report).map_err(|e| format!("序列化诊断报告失败：{e}"))?;
    let stamp = utc_timestamp_compact();
    let path = dir.join(format!("glosyn-diagnostics-{stamp}.json"));
    crate::atomic_file::write_text(&path, &pretty, "diagnostics", "诊断报告")?;
    Ok(path)
}

/// Inspect the current foreground window's compatibility signals (no raw text captured).
pub fn probe_foreground_window(settings: &config::Settings) -> Result<String, String> {
    let hwnd = platform::foreground_window();
    if hwnd == 0 {
        return Err("未能检测到前台窗口。".into());
    }
    let pid = platform::window_process_id(hwnd);
    let exe = platform::process_executable_name(hwnd).unwrap_or_else(|| "unknown".into());
    let class = platform::window_class_name(hwnd).unwrap_or_else(|| "unknown".into());
    let integrity = platform::window_integrity_relation(hwnd);
    let fs_reason = platform::fullscreen_reason();
    let is_shell = platform::is_shell_window(hwnd);
    let is_self = pid == std::process::id();
    let excluded = crate::trigger::is_app_excluded(&exe, &settings.hotkeys.excluded_apps);
    let rect = platform::window_rect(hwnd);
    let visible_rect = platform::visible_window_rect(hwnd);
    let cursor = screen::cursor_position();
    let cursor_ibeam = platform::is_cursor_ibeam();
    let selection_probe = crate::selection::probe_window_metadata(hwnd);

    let payload = json!({
        "hwnd": format!("0x{hwnd:x}"),
        "pid": pid,
        "exe": exe,
        "class": class,
        "is_self": is_self,
        "is_shell": is_shell,
        "excluded_by_list": excluded,
        "integrity": integrity.as_str(),
        "fullscreen_reason": fs_reason.as_str(),
        "window_rect": rect,
        "visible_rect": visible_rect,
        "cursor": cursor,
        "cursor_ibeam": cursor_ibeam,
        "selection_probe": selection_probe,
    });
    record(Level::Info, Category::Probe, "window_probe", payload);

    let mut summary = format!(
        "已采样 {exe} ({class}) · 权限: {}",
        match integrity {
            platform::IntegrityRelation::ElevatedTarget => "管理员提权(可能被UIPI拦截)",
            platform::IntegrityRelation::Accessible => "正常",
            platform::IntegrityRelation::Unknown => "未知",
        }
    );
    if fs_reason.is_busy() {
        summary.push_str(&format!(" · 全屏判定: {}", fs_reason.as_str()));
    }
    if excluded {
        summary.push_str(" · 在免打扰名单中");
    }
    if let Some(uia_ok) = selection_probe
        .get("uia_has_selection")
        .and_then(Value::as_bool)
    {
        summary.push_str(if uia_ok {
            " · UIA已读到选区"
        } else {
            " · UIA未暴露选区"
        });
    }
    Ok(summary)
}

fn utc_parts() -> (i32, u32, u32, u32, u32, u32, u32) {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = (rem / 3600) as u32;
    let min = ((rem % 3600) / 60) as u32;
    let sec = (rem % 60) as u32;
    // Howard Hinnant's civil_from_days algorithm (Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + i64::from(month <= 2)) as i32;
    (year, month, day, hour, min, sec, millis)
}

fn utc_timestamp_iso8601() -> String {
    let (y, m, d, hh, mm, ss, ms) = utc_parts();
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{ms:03}Z")
}

fn utc_timestamp_compact() -> String {
    let (y, m, d, hh, mm, ss, _) = utc_parts();
    format!("{y:04}{m:02}{d:02}-{hh:02}{mm:02}{ss:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_summary_never_exposes_raw_text_and_counts_scripts() {
        let summary = text_summary("i need 爱你 123");
        let serialized = summary.to_string();
        assert!(!serialized.contains("need"));
        assert!(!serialized.contains("爱你"));
        assert_eq!(summary["han"], 2);
        assert_eq!(summary["latin"], 5);
        assert_eq!(summary["digits"], 3);
        assert_eq!(summary["fp"].as_str().unwrap().len(), 8);
    }

    #[test]
    fn exports_sanitized_report_with_buffered_events() {
        let dir = tempfile::tempdir().unwrap();
        let settings = config::Settings {
            glossary: "secretTerm = 内部代号".into(),
            ..Default::default()
        };
        info(
            Category::System,
            "unit_test_event",
            json!({
                "ok": true, "text": "fake-source-text", "source": text_summary("fake-source-text"),
                "selection_probe": { "clipboard": "fake-clipboard", "uia_has_selection": true },
                "errors": ["fake-api-key"], "error": "secretTerm",
            }),
        );
        let failed = updater::UpdateState::Failed {
            message: "https://test.invalid/?key=fake-api-key".into(),
            info: None,
            staged: None,
        };
        let errors = vec!["fake-api-key".to_owned()];
        let path = export_report_to(dir.path(), &settings, &errors, &failed).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        let summary = build_summary(&settings, &errors, &failed);
        for secret in ["fake-source-text", "fake-clipboard", "fake-api-key"] {
            assert!(!raw.contains(secret) && !summary.contains(secret));
        }
        assert!(raw.contains("uia_has_selection") && raw.contains("fp"));
        assert!(!raw.contains("secretTerm"));
        assert!(!raw.contains("内部代号"));
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["schema"], "glosyn-diagnostics/v1");
        assert!(
            parsed["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["event"] == "unit_test_event")
        );
    }
}
