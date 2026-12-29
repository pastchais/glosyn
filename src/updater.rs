//! GitHub Release update checker, SHA-256 verifier, standalone `.exe` / ZIP
//! payload loader, and atomic Windows self-replacement with single-instance handoff.

use std::collections::VecDeque;
use std::fs;
use std::io::{Read, Seek, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{config, diagnostics, platform};

mod archive;
mod handoff;
pub(crate) mod session;
pub(crate) mod signature;

pub use signature::SignedManifest;

const REPO_LATEST_API: &str = "https://api.github.com/repos/pastchais/glosyn/releases/latest";
const REPO_RELEASES_API: &str = "https://api.github.com/repos/pastchais/glosyn/releases?per_page=8";
const REPO_LATEST_WEB: &str = "https://github.com/pastchais/glosyn/releases/latest";
const REPO_DOWNLOAD_BASE: &str = "https://github.com/pastchais/glosyn/releases/download";
const REPO_TAG_BASE: &str = "https://github.com/pastchais/glosyn/releases/tag";
const JSDELIVR_VERSIONS_API: &str = "https://data.jsdelivr.com/v1/packages/gh/pastchais/glosyn";
pub const RELEASES_PAGE_URL: &str = "https://github.com/pastchais/glosyn/releases";
const MAX_ZIP_BYTES: usize = 128 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PendingWhatsNew {
    pub from_version: String,
    pub to_tag: String,
    pub to_version: String,
    pub notes: String,
    pub html_url: String,
    #[serde(default)]
    pub open_in_settings: bool,
}

fn pending_whats_new_path() -> std::path::PathBuf {
    config::data_dir()
        .join("updates")
        .join("pending-whats-new.json")
}

pub fn save_pending_whats_new(pending: &PendingWhatsNew) -> Result<(), String> {
    save_pending_whats_new_to(&pending_whats_new_path(), pending)
}

fn save_pending_whats_new_to(path: &Path, pending: &PendingWhatsNew) -> Result<(), String> {
    let json = serde_json::to_string_pretty(pending).map_err(|error| error.to_string())?;
    crate::atomic_file::write_text(path, &json, "pending-whats-new", "更新说明")
}

pub fn take_pending_whats_new(current_version: &str) -> Result<Option<PendingWhatsNew>, String> {
    take_pending_whats_new_from(&pending_whats_new_path(), current_version)
}

fn take_pending_whats_new_from(
    path: &Path,
    current_version: &str,
) -> Result<Option<PendingWhatsNew>, String> {
    let json = match fs::read_to_string(path) {
        Ok(json) => json,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("无法读取更新说明：{error}")),
    };
    let pending: PendingWhatsNew =
        serde_json::from_str(&json).map_err(|error| format!("更新说明格式无效：{error}"))?;
    fs::remove_file(path).map_err(|error| format!("无法清理已读取的更新说明：{error}"))?;
    if pending.to_version != current_version {
        return Ok(None);
    }
    Ok(Some(pending))
}

const BUILTIN_DOWNLOAD_MIRRORS: &[&str] = &[
    "https://cdn.gh-proxy.org/",
    "https://hk.gh-proxy.org/",
    "https://gh-proxy.com/",
    "https://gh-proxy.org/",
    "https://ghfast.top/",
    "https://githubproxy.cc/",
];
const BUILTIN_WEB_RELEASE_MIRRORS: &[&str] = &[
    "https://ghfast.top/",
    "https://cdn.gh-proxy.org/",
    "https://hk.gh-proxy.org/",
    "https://gh-proxy.com/",
];

const MIN_PAYLOAD_BYTES: u64 = 128 * 1024;
static LAST_GOOD_MIRROR: Mutex<Option<String>> = Mutex::new(None);

#[derive(Clone, Debug)]
pub struct StagedUpdate {
    archive: Arc<tempfile::TempPath>,
    exe_hash: String,
    pub needs_elevation: bool,
    is_zip: bool,
    signed_manifest: Option<SignedManifest>,
}

#[cfg(test)]
impl StagedUpdate {
    pub(crate) fn invalid_for_test() -> Self {
        Self {
            archive: Arc::new(tempfile::NamedTempFile::new().unwrap().into_temp_path()),
            exe_hash: "0".repeat(64),
            needs_elevation: false,
            is_zip: false,
            signed_manifest: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReleaseInfo {
    pub tag: String,
    pub version: String,
    pub prerelease: bool,
    pub published_at: String,
    pub html_url: String,
    pub notes: String,
    pub asset_url: Option<String>,
    pub asset_name: String,
    pub asset_size: Option<u64>,
    pub sums_name: Option<String>,
    pub inline_asset_sha256: Option<String>,
    pub inline_exe_sha256: Option<String>,
    #[serde(skip)]
    pub signed_manifest: Option<SignedManifest>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DownloadPhase {
    FetchingChecksums,
    Connecting,
    Downloading,
    Verifying,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DownloadProgress {
    pub phase: DownloadPhase,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub bytes_per_sec: Option<u64>,
    pub source: String,
    pub attempt: usize,
    pub total_sources: usize,
}

impl DownloadProgress {
    pub fn initial(total: Option<u64>) -> Self {
        Self {
            phase: DownloadPhase::FetchingChecksums,
            downloaded: 0,
            total,
            bytes_per_sec: None,
            source: String::new(),
            attempt: 0,
            total_sources: 0,
        }
    }

    pub fn percentage(&self) -> Option<u64> {
        self.total
            .filter(|&total| total > 0)
            .map(|total| self.downloaded.min(total).saturating_mul(100) / total)
    }
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KiB", bytes / 1024)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

pub fn download_fraction(progress: &DownloadProgress) -> Option<f32> {
    match progress.phase {
        DownloadPhase::Verifying => Some(1.0),
        DownloadPhase::Downloading => progress
            .total
            .filter(|&tot| tot > 0)
            .map(|tot| (progress.downloaded.min(tot) as f32) / (tot as f32)),
        _ => None,
    }
}

pub fn format_download_status(progress: &DownloadProgress, compact: bool) -> String {
    match progress.phase {
        DownloadPhase::FetchingChecksums => {
            if compact {
                "正在获取校验信息…".into()
            } else {
                "正在获取官方校验信息…".into()
            }
        }
        DownloadPhase::Connecting => {
            if compact {
                "正在连接更新源…".into()
            } else if !progress.source.is_empty() && progress.total_sources > 0 {
                format!(
                    "正在连接更新源 · {}（{}/{}）…",
                    progress.source,
                    progress.attempt.max(1),
                    progress.total_sources
                )
            } else {
                "正在优选可用下载源…".into()
            }
        }
        DownloadPhase::Verifying => {
            if compact {
                "正在校验更新…".into()
            } else {
                "正在校验 SHA-256 并准备安装…".into()
            }
        }
        DownloadPhase::Downloading => {
            let dl = format_bytes(progress.downloaded);
            let speed = progress
                .bytes_per_sec
                .filter(|&bps| bps > 0)
                .map(|bps| format!(" · {}/s", format_bytes(bps)))
                .unwrap_or_default();
            let src_prefix = if compact || progress.source.is_empty() {
                String::new()
            } else {
                format!(" · {}", progress.source)
            };
            match progress.total.zip(progress.percentage()) {
                Some((tot, pct)) => {
                    let tot_str = format_bytes(tot);
                    if compact {
                        format!("正在下载更新 · {dl} / {tot_str}（{pct}%）")
                    } else {
                        format!("正在下载{src_prefix} · {dl} / {tot_str}（{pct}%{speed}）")
                    }
                }
                None => {
                    if compact {
                        format!("正在下载更新 · 已下载 {dl}")
                    } else {
                        format!("正在下载{src_prefix} · 已下载 {dl}（总大小未知{speed}）")
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StagedInfo {
    pub needs_elevation: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate {
        checked_at: std::time::SystemTime,
    },
    Skipped {
        tag: String,
    },
    Available(ReleaseInfo),
    Downloading {
        info: ReleaseInfo,
        progress: DownloadProgress,
    },
    ReadyToRestart {
        info: ReleaseInfo,
        staged: StagedInfo,
    },
    SavingHistory {
        info: ReleaseInfo,
        staged: StagedInfo,
        on_exit: bool,
    },
    Installing,
    Restarting,
    Failed {
        message: String,
        info: Option<ReleaseInfo>,
        staged: Option<StagedInfo>,
    },
}

impl UpdateState {
    pub fn available_info(&self) -> Option<&ReleaseInfo> {
        match self {
            Self::Available(info)
            | Self::Downloading { info, .. }
            | Self::ReadyToRestart { info, .. } => Some(info),
            Self::Failed { info: Some(i), .. } => Some(i),
            _ => None,
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Checking
                | Self::Downloading { .. }
                | Self::SavingHistory { .. }
                | Self::Installing
                | Self::Restarting
        )
    }

    pub fn can_auto_check(&self) -> bool {
        !self.is_busy()
            && !matches!(
                self,
                Self::ReadyToRestart { .. }
                    | Self::Failed {
                        staged: Some(_),
                        ..
                    }
            )
    }

    pub fn blocks_work(&self) -> bool {
        matches!(
            self,
            Self::SavingHistory { .. } | Self::Installing | Self::Restarting
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SemVer {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<String>,
}

fn parse_semver(raw: &str) -> Option<SemVer> {
    let raw = raw.trim();
    let s = raw.strip_prefix(['v', 'V']).unwrap_or(raw);
    if s.is_empty() {
        return None;
    }
    let without_build = s.split('+').next().unwrap_or(s);
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) if !p.trim().is_empty() => (c, Some(p.trim().to_owned())),
        Some(_) => return None,
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
        pre,
    })
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => std::cmp::Ordering::Equal,
                // Stable release > pre-release of the same X.Y.Z
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (Some(_), None) => std::cmp::Ordering::Less,
                (Some(a), Some(b)) => compare_pre_identifiers(a, b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_pre_identifiers(a: &str, b: &str) -> std::cmp::Ordering {
    for (pa, pb) in a.split('.').zip(b.split('.')) {
        let ord = match (pa.parse::<u64>(), pb.parse::<u64>()) {
            (Ok(na), Ok(nb)) => na.cmp(&nb),
            (Ok(_), Err(_)) => std::cmp::Ordering::Less,
            (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
            (Err(_), Err(_)) => pa.cmp(pb),
        };
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    a.split('.').count().cmp(&b.split('.').count())
}

/// Returns `true` when `candidate` represents a strictly newer version than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn github_client() -> Result<reqwest::Client, String> {
    build_client(10, 15, 25, true)
}

fn github_client_no_proxy() -> Result<reqwest::Client, String> {
    build_client_with_proxy(10, 15, 25, true, false)
}

fn build_client(
    connect_secs: u64,
    read_secs: u64,
    total_secs: u64,
    official_only: bool,
) -> Result<reqwest::Client, String> {
    build_client_with_proxy(connect_secs, read_secs, total_secs, official_only, true)
}

fn build_client_with_proxy(
    connect_secs: u64,
    read_secs: u64,
    total_secs: u64,
    official_only: bool,
    use_proxy: bool,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(connect_secs))
        .read_timeout(Duration::from_secs(read_secs))
        .timeout(Duration::from_secs(total_secs))
        .user_agent(format!("Glosyn/{}", current_version()));
    if !use_proxy {
        builder = builder.no_proxy();
    }
    if official_only {
        builder = builder
            .https_only(true)
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                let host = attempt.url().host_str().unwrap_or_default();
                if attempt.previous().len() < 10
                    && attempt.url().scheme() == "https"
                    && (matches!(host, "github.com" | "api.github.com")
                        || host.ends_with(".githubusercontent.com"))
                {
                    attempt.follow()
                } else {
                    attempt.error("官方发布信息重定向无效")
                }
            }));
    }
    let system_proxy = if use_proxy {
        platform::system_proxy_url()
    } else {
        None
    };
    crate::http_client::build(builder, system_proxy.as_deref())
        .map_err(|e| format!("初始化网络客户端失败：{e}"))
}

pub fn apply_mirror(mirror: &str, github_url: &str) -> Option<String> {
    let raw = mirror.trim();
    if raw.is_empty() || raw.bytes().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let parsed = reqwest::Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return None;
    }
    if raw.contains("{url}") {
        Some(raw.replace("{url}", github_url))
    } else if raw.ends_with('/') {
        Some(format!("{raw}{github_url}"))
    } else {
        Some(format!("{raw}/{github_url}"))
    }
}

fn mirror_display_label(mirror: &str) -> String {
    reqwest::Url::parse(mirror.trim())
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| "自定义镜像".to_owned())
}

fn is_builtin_mirror(mirror: &str) -> bool {
    let norm = mirror.trim().trim_end_matches('/');
    BUILTIN_DOWNLOAD_MIRRORS
        .iter()
        .any(|m| m.trim_end_matches('/').eq_ignore_ascii_case(norm))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DownloadCandidate {
    key: String,
    label: String,
    url: String,
}

fn remember_good_mirror(key: &str) {
    if let Ok(mut guard) = LAST_GOOD_MIRROR.lock() {
        *guard = Some(key.to_owned());
    }
}

fn last_good_mirror() -> Option<String> {
    LAST_GOOD_MIRROR.lock().ok().and_then(|g| g.clone())
}

fn download_candidates_with_preferred(
    github_url: &str,
    mirror_setting: &str,
    has_proxy: bool,
    preferred_key: Option<&str>,
) -> Vec<DownloadCandidate> {
    let setting = mirror_setting.trim();
    let direct = DownloadCandidate {
        key: config::UPDATE_MIRROR_DIRECT.to_owned(),
        label: "GitHub 直连".to_owned(),
        url: github_url.to_owned(),
    };
    if setting.eq_ignore_ascii_case(config::UPDATE_MIRROR_DIRECT) {
        return vec![direct];
    }

    let mut out: Vec<DownloadCandidate> = Vec::new();
    let push_mirror = |out: &mut Vec<DownloadCandidate>, m: &str| {
        if let Some(url) = apply_mirror(m, github_url)
            && !out.iter().any(|existing| existing.url == url)
        {
            out.push(DownloadCandidate {
                key: m.trim().trim_end_matches('/').to_ascii_lowercase(),
                label: mirror_display_label(m),
                url,
            });
        }
    };

    if setting.is_empty() || setting.eq_ignore_ascii_case(config::UPDATE_MIRROR_AUTO) {
        if has_proxy {
            out.push(direct);
            for &m in BUILTIN_DOWNLOAD_MIRRORS {
                push_mirror(&mut out, m);
            }
        } else {
            for &m in BUILTIN_DOWNLOAD_MIRRORS {
                push_mirror(&mut out, m);
            }
            out.push(direct);
        }
        if let Some(pref) = preferred_key
            && let Some(pos) = out.iter().position(|c| c.key.eq_ignore_ascii_case(pref))
            && pos > 0
        {
            let preferred = out.remove(pos);
            out.insert(0, preferred);
        }
        return out;
    }

    push_mirror(&mut out, setting);
    if is_builtin_mirror(setting) {
        for &m in BUILTIN_DOWNLOAD_MIRRORS {
            push_mirror(&mut out, m);
        }
    }
    out.push(direct);
    out
}

#[cfg(test)]
fn download_candidates(
    github_url: &str,
    mirror_setting: &str,
    has_system_proxy: bool,
) -> Vec<(String, String)> {
    download_candidates_with_preferred(github_url, mirror_setting, has_system_proxy, None)
        .into_iter()
        .map(|c| (c.label, c.url))
        .collect()
}

fn parse_jsdelivr_latest_tag(json: &Value, include_prerelease: bool) -> Option<String> {
    let best = json
        .get("versions")?
        .as_array()?
        .iter()
        .filter_map(|item| {
            item.as_str()
                .or_else(|| item.get("version").and_then(Value::as_str))
        })
        .filter_map(|ver| {
            let semver = parse_semver(ver)?;
            if !include_prerelease && semver.pre.is_some() {
                return None;
            }
            Some((semver, ver.trim()))
        })
        .max_by(|(a, _), (b, _)| a.cmp(b))?;
    let raw = best.1;
    Some(if raw.starts_with(['v', 'V']) {
        raw.to_owned()
    } else {
        format!("v{raw}")
    })
}

fn parse_latest_web_tag(body: &str) -> Option<String> {
    let json: Value = serde_json::from_str(body.trim()).ok()?;
    let tag = json.get("tag_name")?.as_str()?.trim();
    parse_semver(tag)?;
    Some(tag.to_owned())
}

fn expected_payload_magic_ok(asset_name: &str, chunk: &[u8]) -> bool {
    if chunk.len() < 2 {
        return true;
    }
    if asset_name.to_ascii_lowercase().ends_with(".zip") {
        chunk.starts_with(b"PK")
    } else {
        chunk.starts_with(b"MZ") || chunk.starts_with(b"PK")
    }
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_github_asset_digest(asset: &Value) -> Option<String> {
    let raw = asset.get("digest").and_then(Value::as_str)?.trim();
    let hex = raw
        .strip_prefix("sha256:")
        .or_else(|| raw.strip_prefix("SHA256:"))?
        .trim();
    is_hex64(hex).then(|| hex.to_ascii_lowercase())
}

fn is_safe_asset_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 160
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// Find a safe Windows ZIP archive entry inside `SHA256SUMS.txt`.
pub(crate) fn find_zip_sha256(text: &str) -> Option<(String, String)> {
    let mut fallback = None;
    for line in text.lines() {
        let tokens: Vec<_> = line
            .split_whitespace()
            .filter(|s| *s != "-")
            .map(|s| s.trim_matches(['`', '*', ':']))
            .collect();
        if let [a, b] = tokens.as_slice() {
            for (name, hash) in [(a, b), (b, a)] {
                if !is_hex64(hash) || !is_safe_asset_filename(name) {
                    continue;
                }
                let lower = name.to_ascii_lowercase();
                if lower.ends_with(".zip") {
                    let entry = ((*name).to_owned(), hash.to_ascii_lowercase());
                    if lower.contains("windows") || lower.contains("glosyn") {
                        return Some(entry);
                    }
                    if fallback.is_none() {
                        fallback = Some(entry);
                    }
                }
            }
        }
    }
    fallback
}

/// Extract SHA-256 checksums from `SHA256SUMS.txt` or release body markdown.
pub fn find_sha256_for_name(text: &str, file_name: &str) -> Option<String> {
    for line in text.lines() {
        let tokens: Vec<_> = line
            .split_whitespace()
            .filter(|s| *s != "-")
            .map(|s| s.trim_matches(['`', '*', ':']))
            .collect();
        if let [a, b] = tokens.as_slice() {
            for (name, hash) in [(a, b), (b, a)] {
                if name.eq_ignore_ascii_case(file_name) && is_hex64(hash) {
                    return Some(hash.to_ascii_lowercase());
                }
            }
        }
    }
    None
}

fn parse_release_json(v: &Value) -> Option<ReleaseInfo> {
    if v.get("draft").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let tag = v.get("tag_name")?.as_str()?.trim().to_owned();
    let semver = parse_semver(&tag)?;
    let version = match &semver.pre {
        Some(pre) => format!("{}.{}.{}-{pre}", semver.major, semver.minor, semver.patch),
        None => format!("{}.{}.{}", semver.major, semver.minor, semver.patch),
    };
    let prerelease = semver.pre.is_some()
        || v.get("prerelease")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    let html_url = v
        .get("html_url")
        .and_then(Value::as_str)
        .unwrap_or(RELEASES_PAGE_URL)
        .to_owned();
    let published_at = v
        .get("published_at")
        .and_then(Value::as_str)
        .and_then(|s| s.split('T').next())
        .unwrap_or("")
        .to_owned();
    let raw_body = v.get("body").and_then(Value::as_str).unwrap_or("");

    type AssetCandidate = (String, String, Option<String>, Option<u64>);
    let mut exe_asset: Option<AssetCandidate> = None;
    let mut zip_asset: Option<AssetCandidate> = None;
    let mut sums_name = None;

    if let Some(assets) = v.get("assets").and_then(Value::as_array) {
        for asset in assets {
            let name = asset.get("name").and_then(Value::as_str).unwrap_or("");
            let url = asset
                .get("browser_download_url")
                .and_then(Value::as_str)
                .unwrap_or("");
            if name.is_empty() || url.is_empty() {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            let digest = parse_github_asset_digest(asset);
            let size = asset
                .get("size")
                .and_then(Value::as_u64)
                .filter(|&len| len > 0);
            if lower == "sha256sums.txt" {
                sums_name = Some(name.to_owned());
            } else if lower.ends_with(".exe") {
                let exact = lower == "glosyn.exe";
                let preferred = exact
                    || exe_asset.is_none()
                    || (lower.contains("glosyn")
                        && exe_asset
                            .as_ref()
                            .is_some_and(|(_, cur, _, _)| !cur.eq_ignore_ascii_case("glosyn.exe")));
                if preferred {
                    exe_asset = Some((url.to_owned(), name.to_owned(), digest, size));
                }
            } else if lower.ends_with(".zip") {
                if lower.contains("macos") || lower.contains("linux") {
                    continue;
                }
                let preferred =
                    lower.contains("windows") || lower.contains("glosyn") || zip_asset.is_none();
                if preferred {
                    zip_asset = Some((url.to_owned(), name.to_owned(), digest, size));
                }
            }
        }
    }

    // Prefer compressed ZIP archive over raw `.exe` to cut transfer size by >55%.
    let (asset_url, asset_name, asset_digest, asset_size) = match zip_asset.or(exe_asset) {
        Some((url, name, digest, size)) => (Some(url), name, digest, size),
        None => (None, String::new(), None, None),
    };

    let inline_asset_sha256 = asset_digest.or_else(|| {
        (!asset_name.is_empty())
            .then(|| find_sha256_for_name(raw_body, &asset_name))
            .flatten()
    });
    let inline_exe_sha256 = find_sha256_for_name(raw_body, "glosyn.exe");
    let notes = clean_release_notes(raw_body, &tag);

    Some(ReleaseInfo {
        tag,
        version,
        prerelease,
        published_at,
        html_url,
        notes,
        asset_url,
        asset_name,
        asset_size,
        sums_name,
        inline_asset_sha256,
        inline_exe_sha256,
        signed_manifest: None,
    })
}

fn clean_release_notes(raw: &str, tag: &str) -> String {
    const MAX_NOTES_CHARS: usize = 12_000;
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    let mut cur_heading = String::new();
    let mut cur_lines: Vec<String> = Vec::new();

    for line in normalized.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("## ") || trimmed.starts_with("### ") {
            if !cur_heading.is_empty() || !cur_lines.is_empty() {
                sections.push((
                    std::mem::take(&mut cur_heading),
                    std::mem::take(&mut cur_lines),
                ));
            }
            cur_heading = trimmed.to_owned();
        } else {
            cur_lines.push(line.trim_end().replace("``", "`"));
        }
    }
    if !cur_heading.is_empty() || !cur_lines.is_empty() {
        sections.push((cur_heading, cur_lines));
    }

    let is_checksum_heading = |h: &str| {
        let lower = h.trim_start_matches('#').trim().to_ascii_lowercase();
        lower.contains("sha-256")
            || lower.contains("sha256")
            || lower.contains("checksum")
            || lower.contains("校验")
    };
    let is_usage_heading = |h: &str| {
        let lower = h.trim_start_matches('#').trim().to_ascii_lowercase();
        lower == "usage" || lower == "使用说明" || lower == "安装说明"
    };
    let is_redundant_title = |h: &str| {
        let lower = h.trim_start_matches('#').trim().to_ascii_lowercase();
        let tag_lower = tag.trim().to_ascii_lowercase();
        !tag_lower.is_empty() && lower.contains(&tag_lower) && lower.starts_with("glosyn")
    };

    let has_changelog_content = sections.iter().any(|(h, lines)| {
        !is_checksum_heading(h)
            && !is_usage_heading(h)
            && !(is_redundant_title(h)
                && lines.iter().all(|l| {
                    let t = l.trim();
                    t.is_empty()
                        || t.starts_with("A lightweight, privacy-first native desktop translator")
                }))
            && (!h.is_empty() || lines.iter().any(|l| !l.trim().is_empty()))
    });

    let mut out_lines: Vec<String> = Vec::new();
    for (heading, lines) in sections {
        if is_checksum_heading(&heading) {
            continue;
        }
        if has_changelog_content && is_usage_heading(&heading) {
            continue;
        }
        let body: Vec<String> = lines
            .into_iter()
            .filter(|l| {
                !(has_changelog_content
                    && is_redundant_title(&heading)
                    && l.trim()
                        .starts_with("A lightweight, privacy-first native desktop translator"))
            })
            .collect();
        let body_has_text = body.iter().any(|l| !l.trim().is_empty());
        if !heading.is_empty() && !is_redundant_title(&heading) {
            if !out_lines.is_empty() && !out_lines.last().is_some_and(String::is_empty) {
                out_lines.push(String::new());
            }
            out_lines.push(heading);
        }
        if body_has_text {
            for line in body {
                if line.trim().is_empty() && out_lines.last().is_some_and(String::is_empty) {
                    continue;
                }
                out_lines.push(line);
            }
        }
    }

    let joined = out_lines.join("\n").trim().to_owned();
    if joined.chars().count() > MAX_NOTES_CHARS {
        let mut short: String = joined.chars().take(MAX_NOTES_CHARS).collect();
        short.push_str("\n\n…");
        short
    } else {
        joined
    }
}

fn official_sums_url(tag: &str, name: &str) -> Result<String, String> {
    if tag.len() > 128
        || !tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
        || parse_semver(tag).is_none()
    {
        return Err("发布版本标签无效".into());
    }
    if !name.eq_ignore_ascii_case("SHA256SUMS.txt")
        && !name.eq_ignore_ascii_case("SHA256SUMS.txt.sig")
    {
        return Err("发布校验清单名称无效".into());
    }
    Ok(format!("{REPO_DOWNLOAD_BASE}/{tag}/{name}"))
}

async fn official_sums(client: &reqwest::Client, tag: &str, name: &str) -> Result<String, String> {
    let response = client
        .get(official_sums_url(tag, name)?)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("无法获取 {tag} 的 GitHub 官方校验清单：{e}"))?;
    crate::http_body::read_text(response, crate::http_body::TEXT_LIMIT)
        .await
        .map_err(|e| format!("无法读取 {tag} 的官方校验清单：{e}"))
}

fn release_from_sums_text(
    tag: &str,
    sums: &str,
    signed_manifest: Option<SignedManifest>,
) -> Result<ReleaseInfo, String> {
    let semver = parse_semver(tag).ok_or_else(|| "发布版本标签无效".to_owned())?;
    let version = match &semver.pre {
        Some(pre) => format!("{}.{}.{}-{pre}", semver.major, semver.minor, semver.patch),
        None => format!("{}.{}.{}", semver.major, semver.minor, semver.patch),
    };
    let exe_sha = find_sha256_for_name(sums, "glosyn.exe");
    let zip_entry = find_zip_sha256(sums);
    let (asset_name, asset_sha) = if let Some((zip_name, zip_sha)) = zip_entry {
        (zip_name, zip_sha)
    } else if let Some(sha) = exe_sha.clone() {
        ("glosyn.exe".to_owned(), sha)
    } else {
        return Err(format!("{tag} 清单缺少 glosyn.exe 或发布压缩包的 SHA-256"));
    };
    let notes = if signed_manifest.is_some() {
        "已通过离线签名清单验证新版本，点击即可在应用内完成 SHA-256 校验并自动更新。"
    } else {
        "已通过加速镜像检测到新版本，点击即可在应用内完成 SHA-256 校验并自动更新。"
    };
    Ok(ReleaseInfo {
        tag: tag.to_owned(),
        version,
        prerelease: semver.pre.is_some(),
        published_at: String::new(),
        html_url: format!("{REPO_TAG_BASE}/{tag}"),
        notes: notes.into(),
        asset_url: Some(format!("{REPO_DOWNLOAD_BASE}/{tag}/{asset_name}")),
        asset_name,
        asset_size: None,
        sums_name: Some("SHA256SUMS.txt".into()),
        inline_asset_sha256: Some(asset_sha),
        inline_exe_sha256: exe_sha,
        signed_manifest,
    })
}

async fn release_from_official_sums(
    client: &reqwest::Client,
    tag: &str,
) -> Result<ReleaseInfo, String> {
    let sums = official_sums(client, tag, "SHA256SUMS.txt").await?;
    release_from_sums_text(tag, &sums, None)
}

async fn fetch_signed_manifest_from_urls(
    client: &reqwest::Client,
    sums_url: &str,
    sig_url: &str,
    tag: &str,
    public_key: &[u8; 32],
) -> Result<(String, SignedManifest), String> {
    let sums_resp = client
        .get(sums_url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("获取校验清单失败：{e}"))?;
    let sums_bytes = crate::http_body::read_bytes(sums_resp, signature::MAX_MANIFEST_BYTES)
        .await
        .map_err(|e| format!("读取校验清单失败：{e}"))?;

    let sig_resp = client
        .get(sig_url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("获取清单签名失败：{e}"))?;
    let sig_bytes = crate::http_body::read_bytes(sig_resp, signature::MAX_SIG_BYTES)
        .await
        .map_err(|e| format!("读取清单签名失败：{e}"))?;

    let text = signature::verify_signed_sums(&sums_bytes, &sig_bytes, tag, public_key)?;
    Ok((
        text,
        SignedManifest {
            sums: sums_bytes,
            sig: sig_bytes,
        },
    ))
}

async fn fetch_signed_manifest_via_mirrors(
    tag: &str,
    mirror_setting: &str,
    public_key: &[u8; 32],
) -> Result<(String, SignedManifest), String> {
    let sums_raw = official_sums_url(tag, "SHA256SUMS.txt")?;
    let sig_raw = official_sums_url(tag, "SHA256SUMS.txt.sig")?;
    let has_proxy = platform::has_system_or_env_proxy();
    let preferred = last_good_mirror();
    let sums_candidates = download_candidates_with_preferred(
        &sums_raw,
        mirror_setting,
        has_proxy,
        preferred.as_deref(),
    );
    let sig_candidates = download_candidates_with_preferred(
        &sig_raw,
        mirror_setting,
        has_proxy,
        preferred.as_deref(),
    );
    let client = build_client(5, 8, 12, false)?;
    let mut last_err = "没有可用的镜像验证签名清单".to_owned();
    for (sums_c, sig_c) in sums_candidates.into_iter().zip(sig_candidates) {
        match fetch_signed_manifest_from_urls(&client, &sums_c.url, &sig_c.url, tag, public_key)
            .await
        {
            Ok(verified) => return Ok(verified),
            Err(err) => last_err = format!("{}：{err}", sums_c.label),
        }
    }
    Err(last_err)
}

async fn fetch_release_notes_best_effort(tag: &str) -> Option<(String, String)> {
    let url = format!("https://api.github.com/repos/pastchais/glosyn/releases/tags/{tag}");
    for use_proxy in [true, false] {
        if !use_proxy && !platform::has_system_or_env_proxy() {
            continue;
        }
        let Ok(client) = build_client_with_proxy(4, 5, 6, true, use_proxy) else {
            continue;
        };
        let Ok(resp) = client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
        else {
            continue;
        };
        let Ok(resp) = resp.error_for_status() else {
            continue;
        };
        let Ok(json) = crate::http_body::read_json::<Value>(resp).await else {
            continue;
        };
        let raw_body = json.get("body").and_then(Value::as_str).unwrap_or("");
        let notes = clean_release_notes(raw_body, tag);
        let published_at = json
            .get("published_at")
            .and_then(Value::as_str)
            .and_then(|s| s.split('T').next())
            .unwrap_or("")
            .to_owned();
        if !notes.is_empty() || !published_at.is_empty() {
            return Some((notes, published_at));
        }
    }
    None
}

async fn release_from_verified_sums(
    official_client: &reqwest::Client,
    tag: &str,
    mirror_setting: &str,
    direct_only: bool,
) -> Result<ReleaseInfo, String> {
    let mut info = match release_from_official_sums(official_client, tag).await {
        Ok(info) => info,
        Err(official_err) => {
            if platform::has_system_or_env_proxy()
                && let Ok(no_proxy) = github_client_no_proxy()
                && let Ok(info) = release_from_official_sums(&no_proxy, tag).await
            {
                info
            } else if !direct_only
                && let Some(pk) = signature::builtin_public_key()
                && let Ok((sums_text, manifest)) =
                    fetch_signed_manifest_via_mirrors(tag, mirror_setting, &pk).await
            {
                release_from_sums_text(tag, &sums_text, Some(manifest))?
            } else {
                return Err(official_err);
            }
        }
    };
    if let Some((notes, published_at)) = fetch_release_notes_best_effort(tag).await {
        if !notes.is_empty() {
            info.notes = notes;
        }
        if !published_at.is_empty() {
            info.published_at = published_at;
        }
    }
    Ok(info)
}

async fn discover_latest_tag_fallback(
    official: &reqwest::Client,
    include_prerelease: bool,
    mirror: &str,
    direct_only: bool,
) -> Option<(String, bool)> {
    if !include_prerelease
        && let Some(tag) = fetch_web_tag(official, REPO_LATEST_WEB).await
        && parse_semver(&tag).is_some_and(|v| v.pre.is_none())
    {
        return Some((tag, true));
    }
    if direct_only {
        return None;
    }
    let client = build_client(5, 8, 10, false).ok()?;
    let mut best: Option<(SemVer, String)> = None;
    let mut consider = |tag: String| {
        if let Some(sv) = parse_semver(&tag) {
            if !include_prerelease && sv.pre.is_some() {
                return;
            }
            if best.as_ref().is_none_or(|(cur, _)| sv > *cur) {
                best = Some((sv, tag));
            }
        }
    };

    if let Ok(resp) = client.get(JSDELIVR_VERSIONS_API).send().await
        && resp.status().is_success()
        && let Ok(json) = crate::http_body::read_json::<Value>(resp).await
        && let Some(tag) = parse_jsdelivr_latest_tag(&json, include_prerelease)
    {
        consider(tag);
    }

    if !include_prerelease {
        let mut web_urls = Vec::new();
        let trimmed = mirror.trim();
        if !trimmed.is_empty()
            && !trimmed.eq_ignore_ascii_case(config::UPDATE_MIRROR_AUTO)
            && !is_builtin_mirror(trimmed)
            && let Some(u) = apply_mirror(trimmed, REPO_LATEST_WEB)
        {
            web_urls.push(u);
        }
        for &m in BUILTIN_WEB_RELEASE_MIRRORS {
            if let Some(u) = apply_mirror(m, REPO_LATEST_WEB)
                && !web_urls.contains(&u)
            {
                web_urls.push(u);
            }
        }
        for tag in
            futures_util::future::join_all(web_urls.iter().map(|url| fetch_web_tag(&client, url)))
                .await
                .into_iter()
                .flatten()
        {
            consider(tag);
        }
    }
    best.map(|(_, tag)| (tag, false))
}

async fn fetch_web_tag(client: &reqwest::Client, url: &str) -> Option<String> {
    let response = client
        .get(url)
        .header("Accept", "application/json")
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    if let Some(tag) = response
        .url()
        .as_str()
        .strip_prefix(REPO_TAG_BASE)
        .and_then(|p| p.strip_prefix('/'))
        && !tag.contains('/')
        && parse_semver(tag).is_some()
    {
        return Some(tag.to_owned());
    }
    parse_latest_web_tag(
        &crate::http_body::read_text(response, crate::http_body::TEXT_LIMIT)
            .await
            .ok()?,
    )
}

fn fallback_has_update(current: &str, tag: &str, official: bool) -> Result<bool, String> {
    if is_newer_version(current, tag) {
        Ok(true)
    } else if official {
        Ok(false)
    } else {
        Err(format!("镜像报告 {tag}，暂时无法向 GitHub 确认最新版本。"))
    }
}

async fn query_release_api(
    client: &reqwest::Client,
    url: &str,
    include_prerelease: bool,
) -> Result<Option<ReleaseInfo>, String> {
    let resp = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("网络不可达：{e}"))?;
    let status = resp.status();
    if status.is_success() {
        let json: Value = crate::http_body::read_json(resp)
            .await
            .map_err(|e| format!("解析版本信息失败：{e}"))?;
        let info = if include_prerelease {
            json.as_array()
                .ok_or("版本列表格式无效")?
                .iter()
                .filter_map(parse_release_json)
                .max_by(|a, b| parse_semver(&a.version).cmp(&parse_semver(&b.version)))
                .ok_or("版本列表中没有有效的发布版本")?
        } else {
            parse_release_json(&json)
                .filter(|info| !info.prerelease)
                .ok_or("未获取到有效的正式版信息")?
        };
        return if is_newer_version(current_version(), &info.version) {
            Ok(Some(info))
        } else {
            Ok(None)
        };
    }
    Err(if status.as_u16() == 403 || status.as_u16() == 429 {
        "GitHub API 请求频率受限".to_owned()
    } else {
        format!("HTTP {status}")
    })
}

/// Mirrors may discover a tag or transport a payload. Only official GitHub data authenticates it.
pub async fn check_for_updates(
    include_prerelease: bool,
    mirror: &str,
) -> Result<Option<ReleaseInfo>, String> {
    let mirror_setting = mirror.trim();
    let direct_only = mirror_setting.eq_ignore_ascii_case(config::UPDATE_MIRROR_DIRECT);
    let client = github_client()?;
    let url = if include_prerelease {
        REPO_RELEASES_API
    } else {
        REPO_LATEST_API
    };
    diagnostics::info(
        diagnostics::Category::Updater,
        "check_started",
        serde_json::json!({
            "include_prerelease": include_prerelease,
            "direct_only": direct_only,
            "has_proxy": platform::has_system_or_env_proxy(),
            "offline_key": signature::builtin_public_key().is_some(),
        }),
    );
    let primary_err = match query_release_api(&client, url, include_prerelease).await {
        Ok(result) => {
            diagnostics::info(
                diagnostics::Category::Updater,
                "check_api_ok",
                serde_json::json!({ "found": result.as_ref().map(|r| r.tag.as_str()) }),
            );
            return Ok(result);
        }
        Err(err) => {
            // If a stale/broken system proxy caused GitHub API to fail, retry direct once.
            if platform::has_system_or_env_proxy()
                && let Ok(direct_client) = github_client_no_proxy()
                && let Ok(result) = query_release_api(&direct_client, url, include_prerelease).await
            {
                diagnostics::info(
                    diagnostics::Category::Updater,
                    "check_api_no_proxy_ok",
                    serde_json::json!({ "found": result.as_ref().map(|r| r.tag.as_str()) }),
                );
                return Ok(result);
            }
            diagnostics::warn(
                diagnostics::Category::Updater,
                "check_api_failed",
                serde_json::json!({ "error": err }),
            );
            err
        }
    };

    if let Some((tag, confirmed)) =
        discover_latest_tag_fallback(&client, include_prerelease, mirror_setting, direct_only).await
    {
        if !fallback_has_update(current_version(), &tag, confirmed)? {
            return Ok(None);
        }
        let result = release_from_verified_sums(&client, &tag, mirror_setting, direct_only)
            .await
            .map(Some)
            .map_err(|e| format!("检测到 {tag}，暂时无法验证该版本，请重试。{e}"));
        if let Err(ref err) = result {
            diagnostics::warn(
                diagnostics::Category::Updater,
                "check_fallback_verify_failed",
                serde_json::json!({ "tag": tag, "error": err }),
            );
        }
        return result;
    }

    let err =
        format!("检查更新失败（{primary_err}）。可在下方切换加速镜像或配置自定义镜像地址后重试。");
    diagnostics::warn(
        diagnostics::Category::Updater,
        "check_failed",
        serde_json::json!({ "error": err }),
    );
    Err(err)
}

#[derive(Clone, Copy, Debug)]
struct DownloadPolicy {
    connect_timeout: Duration,
    read_timeout: Duration,
    total_timeout: Duration,
    stall_grace: Duration,
    stall_window: Duration,
    min_bytes_per_sec: u64,
    max_slow_windows: usize,
    min_payload_bytes: u64,
    max_resume_retries: usize,
    min_resume_offset: u64,
    hedge_delay: Duration,
    probe_batch_size: usize,
}

impl Default for DownloadPolicy {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(8),
            read_timeout: Duration::from_secs(15),
            total_timeout: Duration::from_secs(300),
            stall_grace: Duration::from_secs(8),
            stall_window: Duration::from_secs(8),
            min_bytes_per_sec: 16 * 1024,
            max_slow_windows: 2,
            min_payload_bytes: MIN_PAYLOAD_BYTES,
            max_resume_retries: 3,
            min_resume_offset: 256 * 1024,
            hedge_delay: Duration::from_millis(800),
            probe_batch_size: 3,
        }
    }
}

struct OpenedStream {
    candidate: DownloadCandidate,
    attempt: usize,
    client: reqwest::Client,
    response: reqwest::Response,
    initial: Vec<u8>,
    total: Option<u64>,
    etag: Option<String>,
}

fn parse_content_range(header: &str) -> Option<(u64, u64, u64)> {
    let rest = header.trim().strip_prefix("bytes ")?.trim();
    let (range, total) = rest.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start = start.trim().parse::<u64>().ok()?;
    let end = end.trim().parse::<u64>().ok()?;
    let total = total.trim().parse::<u64>().ok()?;
    (start <= end && end < total).then_some((start, end, total))
}

fn build_download_client(
    policy: DownloadPolicy,
    use_proxy: bool,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(policy.connect_timeout)
        .read_timeout(policy.read_timeout)
        .timeout(policy.total_timeout)
        .user_agent(format!("Glosyn/{}", current_version()));
    if !use_proxy {
        builder = builder.no_proxy();
    }
    let system_proxy = if use_proxy {
        platform::system_proxy_url()
    } else {
        None
    };
    crate::http_client::build(builder, system_proxy.as_deref())
        .map_err(|e| format!("初始化网络客户端失败：{e}"))
}

async fn probe_candidate(
    client: reqwest::Client,
    fallback_client: Option<reqwest::Client>,
    candidate: DownloadCandidate,
    attempt: usize,
    asset_name: String,
    expected_size: Option<u64>,
    policy: DownloadPolicy,
) -> Result<OpenedStream, String> {
    let (used_client, resp) = match client.get(&candidate.url).send().await {
        Ok(resp) => (client, resp),
        Err(first_err) => {
            if let Some(fb) = fallback_client
                && (first_err.is_connect() || first_err.is_timeout())
            {
                let resp = fb
                    .get(&candidate.url)
                    .send()
                    .await
                    .map_err(|e| format!("连接失败：{e}"))?;
                (fb, resp)
            } else {
                return Err(format!("连接失败：{first_err}"));
            }
        }
    };
    validate_stream(
        used_client,
        candidate,
        attempt,
        resp,
        &asset_name,
        expected_size,
        policy,
    )
    .await
}

async fn validate_stream(
    used_client: reqwest::Client,
    candidate: DownloadCandidate,
    attempt: usize,
    mut resp: reqwest::Response,
    asset_name: &str,
    expected_size: Option<u64>,
    policy: DownloadPolicy,
) -> Result<OpenedStream, String> {
    if resp.status() != reqwest::StatusCode::OK {
        return Err(format!("HTTP {}", resp.status()));
    }
    let content_length = resp.content_length();
    if content_length.is_some_and(|len| len as usize > MAX_ZIP_BYTES) {
        return Err("更新文件体积异常".into());
    }
    if let (Some(actual), Some(expected)) = (content_length, expected_size)
        && actual != expected
    {
        return Err(format!(
            "文件大小与官方不符（镜像 {}，官方 {}）",
            format_bytes(actual),
            format_bytes(expected)
        ));
    }
    if let Some(actual) = content_length
        && actual < policy.min_payload_bytes
    {
        return Err("下载文件过小".into());
    }
    let etag = resp
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|tag| tag.len() >= 2 && tag.starts_with('"') && tag.ends_with('"'))
        .map(str::to_owned);

    let mut initial = Vec::with_capacity(16 * 1024);
    while initial.len() < 2 {
        match tokio::time::timeout(policy.read_timeout, resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                if initial.len() + chunk.len() > MAX_ZIP_BYTES {
                    return Err("更新文件超过安全大小限制".into());
                }
                initial.extend_from_slice(&chunk);
            }
            Ok(Ok(None)) => break,
            Ok(Err(e)) => return Err(format!("读取首包失败：{e}")),
            Err(_) => return Err("等待首包超时".into()),
        }
    }
    if initial.len() < 2 {
        return Err("下载文件不完整".into());
    }
    if !expected_payload_magic_ok(asset_name, &initial) {
        return Err("镜像返回了非二进制响应（可能被拦截或限流）".into());
    }
    Ok(OpenedStream {
        candidate,
        attempt,
        client: used_client,
        response: resp,
        initial,
        total: content_length.or(expected_size),
        etag,
    })
}

enum RangeReply {
    Append(reqwest::Response, u64),
    Full(reqwest::Response),
}

async fn resume_stream(
    client: &reqwest::Client,
    url: &str,
    offset: u64,
    expected_total: Option<u64>,
    etag: Option<&str>,
) -> Result<RangeReply, String> {
    let etag = etag.ok_or("缺少强 ETag，需完整重下")?;
    let req = client
        .get(url)
        .header(reqwest::header::RANGE, format!("bytes={offset}-"))
        .header(reqwest::header::IF_RANGE, etag);
    let resp = req.send().await.map_err(|e| format!("续传连接失败：{e}"))?;
    if resp.status() == reqwest::StatusCode::OK {
        return Ok(RangeReply::Full(resp));
    }
    if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        return Err(format!("镜像不支持断点续传（HTTP {}）", resp.status()));
    }
    let content_range = resp
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_range)
        .ok_or_else(|| "断点续传响应缺少有效的 Content-Range".to_owned())?;
    let (start, end, range_total) = content_range;
    if start != offset
        || range_total > MAX_ZIP_BYTES as u64
        || end + 1 != range_total
        || resp
            .content_length()
            .is_some_and(|len| len != range_total - start)
    {
        return Err("断点续传偏移或总长不匹配".into());
    }
    if resp
        .headers()
        .get(reqwest::header::ETAG)
        .is_some_and(|actual| actual != etag)
    {
        return Err("续传文件的 ETag 已变化".into());
    }
    if let Some(prev_total) = expected_total
        && range_total != prev_total
    {
        return Err("续传文件大小发生变化".into());
    }
    Ok(RangeReply::Append(resp, range_total))
}

struct StreamedPayload {
    file: tempfile::NamedTempFile,
    asset_sha256: String,
    size: u64,
    is_zip: bool,
}

async fn stream_opened_to_file(
    mut opened: OpenedStream,
    cache_dir: &Path,
    total_sources: usize,
    policy: DownloadPolicy,
    on_progress: &(impl Fn(DownloadProgress) + Send + Sync),
) -> Result<StreamedPayload, String> {
    let is_zip = opened.initial.starts_with(b"PK");
    let mut file = tempfile::Builder::new()
        .prefix("glosyn-download-")
        .suffix(".tmp")
        .tempfile_in(cache_dir)
        .map_err(|e| format!("创建临时下载文件失败：{e}"))?;
    let mut hasher = Sha256::new();

    file.write_all(&opened.initial)
        .map_err(|e| format!("写入临时文件失败：{e}"))?;
    hasher.update(&opened.initial);

    let mut downloaded = opened.initial.len() as u64;
    let mut total = opened.total;
    let started = Instant::now();
    let mut window_start = started;
    let mut window_bytes: u64 = 0;
    let mut slow_windows: usize = 0;
    let mut rate_start = started;
    let mut rate_bytes: u64 = 0;
    let mut smoothed_bps: Option<u64> = None;
    let mut last_emit = Instant::now() - Duration::from_millis(200);
    let mut resume_retries = 0usize;

    let emit = |phase: DownloadPhase, dl: u64, tot: Option<u64>, bps: Option<u64>| {
        on_progress(DownloadProgress {
            phase,
            downloaded: dl,
            total: tot,
            bytes_per_sec: bps,
            source: opened.candidate.label.clone(),
            attempt: opened.attempt,
            total_sources,
        });
    };
    emit(DownloadPhase::Downloading, downloaded, total, None);

    loop {
        if started.elapsed() >= policy.total_timeout {
            return Err("下载总耗时超时".into());
        }
        let step_timeout = policy.read_timeout.min(
            policy
                .stall_window
                .saturating_sub(window_start.elapsed())
                .max(Duration::from_millis(250)),
        );
        let drop_err: String =
            match tokio::time::timeout(step_timeout, opened.response.chunk()).await {
                Ok(Ok(Some(bytes))) => {
                    if downloaded.saturating_add(bytes.len() as u64)
                        > total
                            .unwrap_or(MAX_ZIP_BYTES as u64)
                            .min(MAX_ZIP_BYTES as u64)
                    {
                        return Err("更新文件超过安全大小限制".into());
                    }
                    file.write_all(&bytes)
                        .map_err(|e| format!("写入临时文件失败：{e}"))?;
                    hasher.update(&bytes);
                    let n = bytes.len() as u64;
                    downloaded += n;
                    window_bytes += n;
                    rate_bytes += n;

                    let rate_elapsed = rate_start.elapsed();
                    if rate_elapsed >= Duration::from_millis(250) {
                        let instant_bps = (rate_bytes as f64 / rate_elapsed.as_secs_f64()) as u64;
                        smoothed_bps = Some(match smoothed_bps {
                            Some(prev) => (prev * 3 + instant_bps * 2) / 5,
                            None => instant_bps,
                        });
                        rate_start = Instant::now();
                        rate_bytes = 0;
                    }
                    if last_emit.elapsed() >= Duration::from_millis(80) {
                        emit(DownloadPhase::Downloading, downloaded, total, smoothed_bps);
                        last_emit = Instant::now();
                    }

                    if started.elapsed() >= policy.stall_grace
                        && window_start.elapsed() >= policy.stall_window
                    {
                        let bps = (window_bytes as f64
                            / window_start.elapsed().as_secs_f64().max(0.001))
                            as u64;
                        window_start = Instant::now();
                        window_bytes = 0;
                        if bps < policy.min_bytes_per_sec {
                            slow_windows += 1;
                            if slow_windows >= policy.max_slow_windows.max(1) {
                                return Err(format!("下载速度过慢（{}/s）", format_bytes(bps)));
                            }
                        } else {
                            slow_windows = 0;
                        }
                    }
                    continue;
                }
                Ok(Ok(None)) => {
                    if let Some(expected_len) = total
                        && downloaded != expected_len
                    {
                        format!(
                            "传输截断（已收 {} / 共 {}）",
                            format_bytes(downloaded),
                            format_bytes(expected_len)
                        )
                    } else {
                        break;
                    }
                }
                Ok(Err(e)) => format!("下载中断：{e}"),
                Err(_) => {
                    if started.elapsed() >= policy.stall_grace
                        && window_start.elapsed() >= policy.stall_window
                    {
                        let bps = (window_bytes as f64
                            / window_start.elapsed().as_secs_f64().max(0.001))
                            as u64;
                        window_start = Instant::now();
                        window_bytes = 0;
                        if bps < policy.min_bytes_per_sec {
                            slow_windows += 1;
                            if slow_windows >= policy.max_slow_windows.max(1) {
                                format!("下载速度过慢（{}/s）", format_bytes(bps))
                            } else {
                                continue;
                            }
                        } else {
                            slow_windows = 0;
                            continue;
                        }
                    } else if step_timeout >= policy.read_timeout {
                        "读取响应超时".into()
                    } else {
                        continue;
                    }
                }
            };

        if downloaded >= policy.min_resume_offset && resume_retries < policy.max_resume_retries {
            resume_retries += 1;
            let restart = match resume_stream(
                &opened.client,
                &opened.candidate.url,
                downloaded,
                total,
                opened.etag.as_deref(),
            )
            .await
            {
                Ok(RangeReply::Append(resumed_resp, resumed_total)) => {
                    opened.response = resumed_resp;
                    total = Some(resumed_total);
                    None
                }
                Ok(RangeReply::Full(resp)) => Some(resp),
                Err(error) => Some(
                    opened
                        .client
                        .get(&opened.candidate.url)
                        .send()
                        .await
                        .map_err(|retry| format!("{drop_err}；{error}；完整重下失败：{retry}"))?,
                ),
            };
            if let Some(response) = restart {
                let fresh = validate_stream(
                    opened.client.clone(),
                    opened.candidate.clone(),
                    opened.attempt,
                    response,
                    if is_zip { "glosyn.zip" } else { "glosyn.exe" },
                    total,
                    policy,
                )
                .await
                .map_err(|error| format!("{drop_err}；重新下载失败：{error}"))?;
                if fresh.initial.starts_with(b"PK") != is_zip {
                    return Err("更新文件格式发生变化".into());
                }
                file.as_file_mut()
                    .set_len(0)
                    .and_then(|()| file.rewind())
                    .and_then(|()| file.write_all(&fresh.initial))
                    .map_err(|error| format!("重置暂存文件失败：{error}"))?;
                hasher = Sha256::new();
                hasher.update(&fresh.initial);
                downloaded = fresh.initial.len() as u64;
                total = fresh.total;
                opened.response = fresh.response;
                opened.etag = fresh.etag;
                smoothed_bps = None;
            }
            window_start = Instant::now();
            window_bytes = 0;
            slow_windows = 0;
            rate_start = Instant::now();
            rate_bytes = 0;
            emit(DownloadPhase::Downloading, downloaded, total, smoothed_bps);
            continue;
        }
        return Err(drop_err);
    }

    if downloaded < policy.min_payload_bytes {
        return Err("下载文件不完整".into());
    }
    file.flush()
        .and_then(|()| file.as_file().sync_all())
        .map_err(|e| format!("落盘暂存更新失败：{e}"))?;
    emit(
        DownloadPhase::Verifying,
        downloaded,
        total.or(Some(downloaded)),
        smoothed_bps,
    );

    Ok(StreamedPayload {
        file,
        asset_sha256: hex::encode(hasher.finalize()),
        size: downloaded,
        is_zip,
    })
}

fn verify_streamed_payload(
    streamed: &mut StreamedPayload,
    asset_hash: Option<&str>,
    exe_hash: Option<&str>,
    min_payload_bytes: u64,
) -> Result<String, String> {
    verify_download(
        streamed.file.as_file_mut(),
        &streamed.asset_sha256,
        asset_hash,
        exe_hash,
        min_payload_bytes,
    )
}

fn verify_download(
    source: &mut (impl Read + Seek),
    actual_hash: &str,
    asset_hash: Option<&str>,
    exe_hash: Option<&str>,
    min_payload_bytes: u64,
) -> Result<String, String> {
    if asset_hash.is_none() && exe_hash.is_none() {
        return Err("发布方未提供独立的 SHA-256 校验值。".into());
    }
    if asset_hash.is_some_and(|hash| !hash.eq_ignore_ascii_case(actual_hash)) {
        return Err("更新文件 SHA-256 校验不匹配。".into());
    }
    let mut magic = [0; 2];
    source
        .rewind()
        .and_then(|()| source.read_exact(&mut magic))
        .map_err(|error| format!("读取暂存更新包失败：{error}"))?;
    let (digest, size) = match &magic {
        b"PK" => {
            let mut hasher = Sha256::new();
            let size = archive::extract_executable(source, &mut hasher)?;
            (hex::encode(hasher.finalize()), size)
        }
        b"MZ" => {
            let size = source
                .seek(std::io::SeekFrom::End(0))
                .map_err(|error| format!("读取暂存程序大小失败：{error}"))?;
            (actual_hash.to_owned(), size)
        }
        _ => return Err("发布包中的 Windows 程序无效。".into()),
    };
    if !(min_payload_bytes..=MAX_ZIP_BYTES as u64).contains(&size) {
        return Err("发布包中的 Windows 程序体积无效。".into());
    }
    if exe_hash.is_some_and(|hash| !hash.eq_ignore_ascii_case(&digest)) {
        return Err("程序 SHA-256 校验不匹配。".into());
    }
    Ok(digest)
}

fn summarize_attempt_errors(errors: &[String]) -> String {
    let mut compact = Vec::new();
    for err in errors.iter().take(3) {
        compact.push(err.as_str());
    }
    let summary = compact.join("；");
    if errors.len() > 3 {
        format!("{summary} 等共 {} 个源失败", errors.len())
    } else {
        summary
    }
}

struct DownloadTarget<'a> {
    asset_name: &'a str,
    expected_size: Option<u64>,
    asset_hash: Option<&'a str>,
    exe_hash: Option<&'a str>,
}

#[cfg(test)]
async fn download_from_candidates(
    client: &reqwest::Client,
    candidates: Vec<DownloadCandidate>,
    target: DownloadTarget<'_>,
    cache_dir: &Path,
    policy: DownloadPolicy,
    on_progress: &(impl Fn(DownloadProgress) + Send + Sync),
) -> Result<(StreamedPayload, String, String), String> {
    download_from_candidates_with_clients(
        client,
        None,
        candidates,
        target,
        cache_dir,
        policy,
        on_progress,
    )
    .await
}

async fn download_from_candidates_with_clients(
    proxy_client: &reqwest::Client,
    direct_client: Option<&reqwest::Client>,
    candidates: Vec<DownloadCandidate>,
    target: DownloadTarget<'_>,
    cache_dir: &Path,
    policy: DownloadPolicy,
    on_progress: &(impl Fn(DownloadProgress) + Send + Sync),
) -> Result<(StreamedPayload, String, String), String> {
    let total_sources = candidates.len();
    let mut queue: VecDeque<(usize, DownloadCandidate)> = candidates
        .into_iter()
        .enumerate()
        .map(|(i, c)| (i + 1, c))
        .collect();
    let mut attempt_errors: Vec<String> = Vec::new();

    while !queue.is_empty() {
        let batch_len = queue.len().min(policy.probe_batch_size.max(1));
        let mut batch = Vec::with_capacity(batch_len);
        for _ in 0..batch_len {
            if let Some(item) = queue.pop_front() {
                batch.push(item);
            }
        }

        let mut join_set = tokio::task::JoinSet::new();
        let mut spawned: Vec<(usize, DownloadCandidate)> = Vec::new();
        let mut failed_indices: Vec<usize> = Vec::new();
        let mut next_idx = 0usize;
        let mut winner: Option<OpenedStream> = None;
        let mut failed_attempts = Vec::new();

        let spawn_probe =
            |join_set: &mut tokio::task::JoinSet<(usize, String, Result<OpenedStream, String>)>,
             attempt: usize,
             cand: DownloadCandidate| {
                let label = cand.label.clone();
                // Built-in China mirrors work best directly without going through
                // overseas proxies, while still falling back to the proxy if needed
                // (e.g. corporate firewalls). GitHub direct tries proxy first and
                // falls back to direct if the proxy port is dead.
                let (primary, fallback) = match direct_client {
                    Some(direct) if is_builtin_mirror(&cand.key) => {
                        (direct.clone(), Some(proxy_client.clone()))
                    }
                    Some(direct) => (proxy_client.clone(), Some(direct.clone())),
                    None => (proxy_client.clone(), None),
                };
                let asset_name = target.asset_name.to_owned();
                let expected_size = target.expected_size;
                join_set.spawn(async move {
                    let res = probe_candidate(
                        primary,
                        fallback,
                        cand,
                        attempt,
                        asset_name,
                        expected_size,
                        policy,
                    )
                    .await;
                    (attempt, label, res)
                });
            };

        loop {
            if next_idx < batch.len() && join_set.is_empty() {
                let (attempt, cand) = batch[next_idx].clone();
                next_idx += 1;
                on_progress(DownloadProgress {
                    phase: DownloadPhase::Connecting,
                    downloaded: 0,
                    total: target.expected_size,
                    bytes_per_sec: None,
                    source: cand.label.clone(),
                    attempt,
                    total_sources,
                });
                spawned.push((attempt, cand.clone()));
                spawn_probe(&mut join_set, attempt, cand);
                continue;
            }

            if next_idx < batch.len() {
                let sleep = tokio::time::sleep(policy.hedge_delay);
                tokio::pin!(sleep);
                tokio::select! {
                    res = join_set.join_next() => {
                        match res {
                            Some(Ok((_, _, Ok(opened)))) => {
                                winner = Some(opened);
                                break;
                            }
                            Some(Ok((attempt, label, Err(err)))) => {
                                failed_indices.push(attempt);
                                failed_attempts.push(format!("{label}：{err}"));
                            }
                            Some(Err(_)) => {
                                failed_attempts.push("探活任务异常中止".into());
                            }
                            None => {}
                        }
                    }
                    _ = &mut sleep => {
                        let (attempt, cand) = batch[next_idx].clone();
                        next_idx += 1;
                        spawned.push((attempt, cand.clone()));
                        spawn_probe(&mut join_set, attempt, cand);
                    }
                }
            } else {
                match join_set.join_next().await {
                    Some(Ok((_, _, Ok(opened)))) => {
                        winner = Some(opened);
                        break;
                    }
                    Some(Ok((attempt, label, Err(err)))) => {
                        failed_indices.push(attempt);
                        failed_attempts.push(format!("{label}：{err}"));
                    }
                    Some(Err(_)) => failed_attempts.push("探活任务异常中止".into()),
                    None => break,
                }
            }
        }
        join_set.abort_all();
        attempt_errors.extend(failed_attempts);

        let Some(opened) = winner else {
            continue;
        };

        let winner_attempt = opened.attempt;
        let winner_label = opened.candidate.label.clone();
        let winner_key = opened.candidate.key.clone();

        // Canceled probes remain eligible: only a real failure rules out a source.
        // Every failed round removes its winner, so retrying canceled probes is bounded.
        for item in batch.into_iter().skip(next_idx).rev() {
            queue.push_front(item);
        }
        let mut aborted_requeue = Vec::new();
        for (attempt, cand) in spawned {
            if attempt != winner_attempt && !failed_indices.contains(&attempt) {
                aborted_requeue.push((attempt, cand));
            }
        }

        match stream_opened_to_file(opened, cache_dir, total_sources, policy, on_progress).await {
            Ok(mut streamed) => {
                match verify_streamed_payload(
                    &mut streamed,
                    target.asset_hash,
                    target.exe_hash,
                    policy.min_payload_bytes,
                ) {
                    Ok(expected_exe_hash) => {
                        return Ok((streamed, expected_exe_hash, winner_key));
                    }
                    Err(err) => {
                        attempt_errors.push(format!("{winner_label}：{err}"));
                    }
                }
            }
            Err(err) => {
                attempt_errors.push(format!("{winner_label}：{err}"));
            }
        }

        for item in aborted_requeue {
            queue.push_back(item);
        }
    }

    let err = format!(
        "所有下载源均失败（{}）。可在下方切换加速镜像或填写自定义镜像地址后重试。",
        summarize_attempt_errors(&attempt_errors)
    );
    diagnostics::warn(
        diagnostics::Category::Updater,
        "download_all_sources_failed",
        serde_json::json!({ "errors": attempt_errors }),
    );
    Err(err)
}

/// Keep the verified update payload alive until installation or cancellation.
pub async fn download_and_stage(
    info: &ReleaseInfo,
    mirror: &str,
    on_progress: impl Fn(DownloadProgress) + Send + Sync,
) -> Result<StagedUpdate, String> {
    let asset_url = info
        .asset_url
        .as_deref()
        .ok_or_else(|| "该版本未附带 Windows x64 程序，请前往 GitHub 手动下载。".to_owned())?;

    let has_proxy = platform::has_system_or_env_proxy();
    let direct_only = mirror
        .trim()
        .eq_ignore_ascii_case(config::UPDATE_MIRROR_DIRECT);
    let preferred = last_good_mirror();
    let candidates =
        download_candidates_with_preferred(asset_url, mirror, has_proxy, preferred.as_deref());
    if candidates.is_empty() {
        return Err("加速镜像地址无效，请在「关于」页检查镜像配置。".into());
    }
    diagnostics::info(
        diagnostics::Category::Updater,
        "download_started",
        serde_json::json!({
            "tag": info.tag,
            "asset": info.asset_name,
            "size": info.asset_size,
            "has_proxy": has_proxy,
            "candidates": candidates.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(),
        }),
    );

    on_progress(DownloadProgress {
        phase: DownloadPhase::FetchingChecksums,
        downloaded: 0,
        total: info.asset_size,
        bytes_per_sec: None,
        source: String::new(),
        attempt: 0,
        total_sources: candidates.len(),
    });

    let mut signed_manifest = info.signed_manifest.clone();
    let (asset_hash, exe_hash) = match release_hashes(&github_client()?, info).await {
        Ok(hashes) => hashes,
        Err(official_err) => {
            if has_proxy
                && let Ok(no_proxy) = github_client_no_proxy()
                && let Ok(hashes) = release_hashes(&no_proxy, info).await
            {
                hashes
            } else if !direct_only
                && let Some(pk) = signature::builtin_public_key()
                && let Ok((sums, manifest)) =
                    fetch_signed_manifest_via_mirrors(&info.tag, mirror, &pk).await
            {
                signed_manifest = Some(manifest);
                let asset = find_sha256_for_name(&sums, &info.asset_name);
                let exe = find_sha256_for_name(&sums, "glosyn.exe");
                if asset.is_none() && exe.is_none() {
                    return Err(official_err);
                }
                (asset, exe)
            } else {
                diagnostics::warn(
                    diagnostics::Category::Updater,
                    "fetch_hashes_failed",
                    serde_json::json!({ "tag": info.tag, "error": official_err }),
                );
                return Err(official_err);
            }
        }
    };
    let policy = DownloadPolicy::default();
    let proxy_client = build_download_client(policy, true)?;
    let direct_client = if has_proxy {
        build_download_client(policy, false).ok()
    } else {
        None
    };

    let cache = config::data_dir().join("updates");
    fs::create_dir_all(&cache).map_err(|e| e.to_string())?;

    let (streamed, expected, winning_key) = download_from_candidates_with_clients(
        &proxy_client,
        direct_client.as_ref(),
        candidates,
        DownloadTarget {
            asset_name: &info.asset_name,
            expected_size: info.asset_size,
            asset_hash: asset_hash.as_deref(),
            exe_hash: exe_hash.as_deref(),
        },
        &cache,
        policy,
        &on_progress,
    )
    .await?;

    remember_good_mirror(&winning_key);

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let needs_elevation =
        config::ensure_writable_dir(exe.parent().ok_or("无法定位安装目录")?).is_err();

    if needs_elevation
        && signed_manifest.is_none()
        && let Some(pk) = signature::builtin_public_key()
        && let Ok((_, manifest)) = fetch_signed_manifest_via_mirrors(&info.tag, mirror, &pk).await
    {
        signed_manifest = Some(manifest);
    }

    diagnostics::info(
        diagnostics::Category::Updater,
        "download_staged",
        serde_json::json!({
            "tag": info.tag,
            "source": winning_key,
            "bytes": streamed.size,
            "is_zip": streamed.is_zip,
            "needs_elevation": needs_elevation,
            "has_signed_manifest": signed_manifest.is_some(),
        }),
    );

    Ok(StagedUpdate {
        archive: Arc::new(streamed.file.into_temp_path()),
        exe_hash: expected,
        needs_elevation,
        is_zip: streamed.is_zip,
        signed_manifest,
    })
}

async fn release_hashes(
    client: &reqwest::Client,
    info: &ReleaseInfo,
) -> Result<(Option<String>, Option<String>), String> {
    if info.inline_asset_sha256.is_some() || info.inline_exe_sha256.is_some() {
        return Ok((
            info.inline_asset_sha256.clone(),
            info.inline_exe_sha256.clone(),
        ));
    }
    let name = info
        .sums_name
        .as_deref()
        .ok_or("GitHub 发布记录缺少 SHA-256 校验值或校验清单")?;
    let sums = official_sums(client, &info.tag, name).await?;
    let asset = find_sha256_for_name(&sums, &info.asset_name);
    let exe = find_sha256_for_name(&sums, "glosyn.exe");
    if asset.is_none() && exe.is_none() {
        return Err("官方清单缺少该程序的 SHA-256".into());
    }
    Ok((asset, exe))
}

#[cfg(test)]
pub(crate) fn extract_executable_bytes(
    payload: &[u8],
) -> Result<std::borrow::Cow<'_, [u8]>, String> {
    if payload.starts_with(b"MZ") {
        return Ok(std::borrow::Cow::Borrowed(payload));
    }
    let mut bytes = Vec::new();
    archive::extract_executable(&mut std::io::Cursor::new(payload), &mut bytes)?;
    Ok(std::borrow::Cow::Owned(bytes))
}

fn verified_hash(
    payload: &[u8],
    asset_hash: Option<&str>,
    exe_hash: Option<&str>,
) -> Result<String, String> {
    verify_download(
        &mut std::io::Cursor::new(payload),
        &sha256_hex(payload),
        asset_hash,
        exe_hash,
        128 * 1024,
    )
}

fn apply_staged(
    staged: &StagedUpdate,
    info: &ReleaseInfo,
    intent: session::InstallIntent,
) -> Result<(), String> {
    let current =
        std::env::current_exe().map_err(|error| format!("无法获取当前程序路径：{error}"))?;
    let launch = || {
        save_pending_whats_new(&PendingWhatsNew {
            from_version: current_version().to_owned(),
            to_tag: info.tag.clone(),
            to_version: info.version.clone(),
            notes: info.notes.clone(),
            html_url: info.html_url.clone(),
            open_in_settings: intent == session::InstallIntent::Settings,
        })?;
        if intent == session::InstallIntent::Exit {
            return Ok(());
        }
        let mut command = std::process::Command::new(&current);
        command.arg("--updated-from").arg(current_version());
        if intent == session::InstallIntent::Settings {
            command.arg("--settings");
        }
        if std::env::args_os().any(|arg| arg == "--single-process") {
            command.arg("--single-process");
        }
        handoff::launch_and_confirm(&mut command, 30_000)
    };
    if staged.needs_elevation {
        ensure_no_pending_recovery(&current)?;
        return handoff::install_elevated(
            &current,
            &info.tag,
            &staged.archive,
            staged.signed_manifest.as_ref(),
            launch,
        );
    }
    let file =
        fs::File::open(&*staged.archive).map_err(|error| format!("读取暂存更新包失败：{error}"))?;
    install_verified_reader(&current, file, staged.is_zip, &staged.exe_hash, launch)
}

#[cfg(test)]
fn install_verified(
    current: &Path,
    bytes: &[u8],
    expected: &str,
    launch: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    install_verified_reader(
        current,
        std::io::Cursor::new(bytes),
        false,
        expected,
        launch,
    )
}

fn install_verified_reader(
    current: &Path,
    mut source: impl Read + Seek,
    is_zip: bool,
    expected: &str,
    launch: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let _install_lock = lock_installation(current)?;
    ensure_no_pending_recovery(current)?;
    let mut candidate = tempfile::NamedTempFile::new_in(current.parent().ok_or("缺少安装目录")?)
        .map_err(|e| e.to_string())?;
    let mut digest = Sha256::new();
    let copied = if is_zip {
        archive::extract_executable(&mut source, &mut candidate)?
    } else {
        std::io::copy(
            &mut source.by_ref().take(MAX_ZIP_BYTES as u64 + 1),
            &mut candidate,
        )
        .map_err(|error| format!("暂存新版程序失败：{error}"))?
    };
    if copied as usize > MAX_ZIP_BYTES {
        return Err("暂存包超过大小上限。".into());
    }
    candidate
        .as_file()
        .sync_all()
        .and_then(|()| candidate.rewind())
        .and_then(|()| std::io::copy(&mut candidate, &mut digest))
        .map_err(|e| format!("暂存新版程序失败：{e}"))?;
    let exe_hash = hex::encode(digest.finalize());
    if !exe_hash.eq_ignore_ascii_case(expected) {
        return Err("安装目录中的程序与发布校验值不符。".into());
    }
    let record = BackupRecord {
        id: uuid::Uuid::new_v4().to_string(),
        original: current_file_sha256(current)?,
        installed: exe_hash,
    };
    let backup = record.path(current)?;
    let manifest = backup_manifest_path(current);
    crate::atomic_file::write_bytes(
        &manifest,
        &serde_json::to_vec(&record).map_err(|error| error.to_string())?,
        "update-backup",
        "更新恢复记录",
    )?;
    let candidate = candidate.into_temp_path();
    if let Err(error) = replace_executable_with_retries(current, &candidate, &backup) {
        if !backup.exists() && current_file_sha256(current).as_ref() == Ok(&record.original) {
            remove_recovery_record(&manifest)?;
        }
        return Err(error);
    }
    if let Err(error) = launch() {
        if let Err(restore) = record.restore(current, &backup) {
            return Err(format!(
                "{error}；回滚失败：{restore}，请检查旧版副本 {}",
                backup.display()
            ));
        }
        remove_recovery_record(&manifest)?;
        return Err(error);
    }
    Ok(())
}

fn lock_installation(current: &Path) -> Result<fs::File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
        .open(current.with_extension("exe.update.lock"))
        .map_err(|error| format!("无法锁定安装目录：{error}"))
}

fn replace_executable_with_retries(
    current: &Path,
    candidate: &Path,
    backup: &Path,
) -> Result<(), String> {
    use windows::Win32::Storage::FileSystem::{REPLACE_FILE_FLAGS, ReplaceFileW};
    use windows::core::HSTRING;

    let require_unused_backup = || match fs::symlink_metadata(backup) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("无法检查更新备份：{error}")),
        Ok(_) => Err(format!("已有恢复副本，未覆盖：{}", backup.display())),
    };

    // Newly written executables are briefly locked by Windows Defender / AV scanners.
    // Retry ReplaceFileW first, then fall back to two-step rename (which works even on
    // running executables across exFAT / synced folders where ReplaceFileW ACL copy fails).
    let mut last_err = String::new();
    for (attempt, delay_ms) in [0u64, 150, 350].into_iter().enumerate() {
        if delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
        require_unused_backup()?;
        let replacement = unsafe {
            ReplaceFileW(
                &HSTRING::from(current.as_os_str()),
                &HSTRING::from(candidate.as_os_str()),
                &HSTRING::from(backup.as_os_str()),
                REPLACE_FILE_FLAGS(0),
                None,
                None,
            )
        };
        match replacement {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = e.to_string();
                diagnostics::warn(
                    diagnostics::Category::Updater,
                    "replace_file_retry",
                    serde_json::json!({ "attempt": attempt + 1, "error": last_err }),
                );
                if !current.try_exists().unwrap_or(true) && backup.is_file() {
                    fs::rename(backup, current).map_err(|restore| {
                        format!("替换失败：{e}；恢复 {} 失败：{restore}", backup.display())
                    })?;
                }
            }
        }
    }

    for (attempt, delay_ms) in [200u64, 450, 800].into_iter().enumerate() {
        std::thread::sleep(Duration::from_millis(delay_ms));
        require_unused_backup()?;
        if let Err(err) = fs::rename(current, backup) {
            last_err = format!("重命名旧版失败：{err}");
            diagnostics::warn(
                diagnostics::Category::Updater,
                "rename_fallback_retry",
                serde_json::json!({ "stage": "backup", "attempt": attempt + 1, "error": last_err }),
            );
            continue;
        }
        match fs::rename(candidate, current) {
            Ok(()) => {
                diagnostics::info(
                    diagnostics::Category::Updater,
                    "rename_fallback_succeeded",
                    serde_json::json!({ "attempt": attempt + 1 }),
                );
                return Ok(());
            }
            Err(err) => {
                last_err = format!("写入新版失败：{err}");
                diagnostics::warn(
                    diagnostics::Category::Updater,
                    "rename_fallback_retry",
                    serde_json::json!({ "stage": "promote", "attempt": attempt + 1, "error": last_err }),
                );
                if let Err(restore) = fs::rename(backup, current) {
                    return Err(format!(
                        "替换失败：{err}；恢复 {} 失败：{restore}",
                        backup.display()
                    ));
                }
            }
        }
    }

    Err(format!(
        "替换程序失败（文件可能正被杀毒软件扫描或占用，请稍后点击「重试安装」）：{last_err}"
    ))
}

pub(crate) use handoff::Startup;
pub use handoff::run_install_helper;

#[derive(serde::Serialize, serde::Deserialize)]
struct BackupRecord {
    id: String,
    original: String,
    installed: String,
}

impl BackupRecord {
    fn path(&self, current: &Path) -> Result<std::path::PathBuf, String> {
        if !uuid::Uuid::parse_str(&self.id).is_ok_and(|uuid| uuid.to_string() == self.id) {
            return Err("更新恢复编号无效，保留旧版副本。".into());
        }
        let mut path = current.as_os_str().to_os_string();
        path.push(format!(".glosyn-update-{}.old", self.id));
        Ok(path.into())
    }

    fn verify_pair(&self, current: &Path, backup: &Path) -> Result<(), String> {
        if !fs::symlink_metadata(backup).is_ok_and(|metadata| metadata.is_file())
            || current_file_sha256(current)? != self.installed
            || current_file_sha256(backup)? != self.original
        {
            return Err("更新程序或旧版副本已变化，不覆盖或清理。".into());
        }
        Ok(())
    }

    fn restore(&self, current: &Path, backup: &Path) -> Result<(), String> {
        let mut last_error = String::new();
        for (attempt, delay_ms) in [0u64, 75, 200, 400].into_iter().enumerate() {
            if delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            self.verify_pair(current, backup)?;
            match fs::rename(backup, current) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    last_error = error.to_string();
                    diagnostics::warn(
                        diagnostics::Category::Updater,
                        "restore_file_retry",
                        serde_json::json!({ "attempt": attempt + 1, "error": last_error }),
                    );
                }
            }
        }
        Err(last_error)
    }
}

fn remove_recovery_record(path: &Path) -> Result<(), String> {
    fs::remove_file(path).map_err(|error| format!("无法清理恢复记录 {}：{error}", path.display()))
}

fn ensure_no_pending_recovery(current: &Path) -> Result<(), String> {
    match fs::symlink_metadata(backup_manifest_path(current)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("无法检查更新恢复记录：{error}")),
        Ok(_) => Err("上次更新的恢复记录仍在。请确认托盘和快捷键正常后重启 Glosyn；若仍未清理，请检查目录权限并核对旧版副本。".into()),
    }
}

fn cleanup_old_binary_at(current: &Path) -> Result<(), String> {
    let manifest = backup_manifest_path(current);
    let bytes = match fs::read(&manifest) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("读取更新恢复记录失败：{error}")),
    };
    let record: BackupRecord = serde_json::from_slice(&bytes)
        .map_err(|error| format!("更新恢复记录无效，保留旧版副本：{error}"))?;
    let backup = record.path(current)?;
    if !backup.try_exists().map_err(|error| error.to_string())? {
        let digest = current_file_sha256(current)?;
        if digest != record.original && digest != record.installed {
            return Err("当前程序与恢复记录不符，已保留恢复记录。".into());
        }
    } else {
        record.verify_pair(current, &backup)?;
        fs::remove_file(&backup)
            .map_err(|error| format!("无法清理旧版副本 {}：{error}", backup.display()))?;
    }
    remove_recovery_record(&manifest)
}

fn cleanup_after_startup() -> Result<(), String> {
    let current = std::env::current_exe().map_err(|error| error.to_string())?;
    if backup_manifest_path(&current).is_file() {
        let _lock = lock_installation(&current)?;
        cleanup_old_binary_at(&current)?;
    }
    Ok(())
}

fn backup_manifest_path(current: &Path) -> std::path::PathBuf {
    let mut name = current.as_os_str().to_os_string();
    name.push(".glosyn-update.json");
    Path::new(&name).to_owned()
}

fn current_file_sha256(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|error| format!("读取当前程序失败：{error}"))?;
    let mut digest = Sha256::new();
    std::io::copy(&mut file, &mut digest).map_err(|error| format!("读取当前程序失败：{error}"))?;
    Ok(hex::encode(digest.finalize()))
}

fn cleanup_stale_updates_in(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("glosyn-download-") && name.ends_with(".tmp"))
            && entry.file_type().is_ok_and(|ty| ty.is_file())
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn read_release_fixture(
        status: &str,
        body: &str,
        include_prerelease: bool,
    ) -> Result<Option<ReleaseInfo>, String> {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/latest", listener.local_addr().unwrap());
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_http_request(&mut socket).await;
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let result = query_release_api(&client, &url, include_prerelease).await;
        server.await.unwrap();
        result
    }

    #[tokio::test]
    async fn inaccessible_or_invalid_release_feed_is_not_up_to_date() {
        assert!(
            read_release_fixture("404 Not Found", "{}", false)
                .await
                .is_err()
        );
        for body in ["[]", r#"[{"tag_name":"not-a-version"}]"#] {
            assert!(read_release_fixture("200 OK", body, true).await.is_err());
        }
        let current = format!(r#"{{"tag_name":"v{}"}}"#, current_version());
        assert!(
            read_release_fixture("200 OK", &current, false)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn stable_checks_reject_prereleases_even_if_the_host_mislabels_them() {
        for body in [
            r#"{"tag_name":"v99.0.0","prerelease":true}"#,
            r#"{"tag_name":"v99.0.0-beta.1","prerelease":false}"#,
        ] {
            assert!(read_release_fixture("200 OK", body, false).await.is_err());
            let release = read_release_fixture("200 OK", &format!("[{body}]"), true)
                .await
                .unwrap()
                .unwrap();
            assert!(release.prerelease);
        }
    }

    #[tokio::test]
    async fn malformed_api_response_and_missing_official_hash_are_errors() {
        assert!(
            read_release_fixture("200 OK", "<html>", false)
                .await
                .unwrap_err()
                .contains("解析版本信息失败")
        );
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let release = parse_release_json(&serde_json::json!({"tag_name":"v1.2.3"})).unwrap();
        assert!(release_hashes(&client, &release).await.is_err());
        assert_eq!(
            official_sums_url(&release.tag, "SHA256SUMS.txt").unwrap(),
            "https://github.com/pastchais/glosyn/releases/download/v1.2.3/SHA256SUMS.txt"
        );
    }
    use flate2::Compression;
    use flate2::write::DeflateEncoder;

    fn build_minimal_zip(entry_name: &str, payload: &[u8]) -> Vec<u8> {
        build_zip(entry_name, payload, 8)
    }

    fn build_zip(entry_name: &str, payload: &[u8], method: u16) -> Vec<u8> {
        let comp = if method == 0 {
            payload.to_vec()
        } else {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(payload).unwrap();
            enc.finish().unwrap()
        };
        let crc = crc32_ieee(payload);
        let name_b = entry_name.as_bytes();

        let mut zip = Vec::new();
        // Local file header
        zip.extend_from_slice(&0x0403_4B50_u32.to_le_bytes());
        zip.extend_from_slice(&20_u16.to_le_bytes());
        zip.extend_from_slice(&0_u16.to_le_bytes());
        zip.extend_from_slice(&method.to_le_bytes());
        zip.extend_from_slice(&0_u16.to_le_bytes());
        zip.extend_from_slice(&0_u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0_u16.to_le_bytes());
        zip.extend_from_slice(name_b);
        zip.extend_from_slice(&comp);

        let cd_offset = zip.len() as u32;
        // Central directory header
        zip.extend_from_slice(&0x0201_4B50_u32.to_le_bytes());
        zip.extend_from_slice(&20_u16.to_le_bytes());
        zip.extend_from_slice(&20_u16.to_le_bytes());
        zip.extend_from_slice(&0_u16.to_le_bytes());
        zip.extend_from_slice(&method.to_le_bytes());
        zip.extend_from_slice(&0_u16.to_le_bytes());
        zip.extend_from_slice(&0_u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0_u16.to_le_bytes());
        zip.extend_from_slice(&0_u16.to_le_bytes());
        zip.extend_from_slice(&0_u16.to_le_bytes());
        zip.extend_from_slice(&0_u16.to_le_bytes());
        zip.extend_from_slice(&0_u32.to_le_bytes());
        zip.extend_from_slice(&0_u32.to_le_bytes()); // local header offset
        zip.extend_from_slice(name_b);
        let cd_size = (zip.len() as u32) - cd_offset;

        // End of central directory
        zip.extend_from_slice(&0x0605_4B50_u32.to_le_bytes());
        zip.extend_from_slice(&0_u16.to_le_bytes());
        zip.extend_from_slice(&0_u16.to_le_bytes());
        zip.extend_from_slice(&1_u16.to_le_bytes());
        zip.extend_from_slice(&1_u16.to_le_bytes());
        zip.extend_from_slice(&cd_size.to_le_bytes());
        zip.extend_from_slice(&cd_offset.to_le_bytes());
        zip.extend_from_slice(&0_u16.to_le_bytes());
        zip
    }

    #[test]
    fn compares_semver_and_prereleases_accurately() {
        assert!(is_newer_version("0.2.0", "v0.2.1"));
        assert!(is_newer_version("0.2.0", "v0.3.0"));
        assert!(!is_newer_version("0.2.0", "v0.2.0"));
        assert!(!is_newer_version("0.3.0", "v0.2.9"));
        assert!(is_newer_version("0.2.0", "v0.3.0-beta.1"));
        assert!(is_newer_version("0.3.0-beta.1", "v0.3.0"));
        assert!(!is_newer_version("0.3.0", "v0.3.0-rc.1"));
    }

    #[test]
    fn semver_rejects_empty_prereleases_and_multiple_v_prefixes() {
        assert!(parse_semver("1.2.3-").is_none());
        assert!(parse_semver("vv1.2.3").is_none());
        assert_eq!(
            parse_semver("v1.2.3-alpha").unwrap().pre.as_deref(),
            Some("alpha")
        );
    }

    #[test]
    fn pending_whats_new_is_consumed_and_removed_for_matching_or_old_versions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pending-whats-new.json");
        let pending = PendingWhatsNew {
            from_version: "0.3.0".into(),
            to_tag: "v0.4.0".into(),
            to_version: "0.4.0".into(),
            notes: "New features".into(),
            html_url: "https://example.invalid/release".into(),
            open_in_settings: true,
        };
        save_pending_whats_new_to(&path, &pending).unwrap();
        assert_eq!(
            take_pending_whats_new_from(&path, "0.4.0").unwrap(),
            Some(pending.clone())
        );
        assert!(!path.exists());
        save_pending_whats_new_to(&path, &pending).unwrap();
        assert!(
            take_pending_whats_new_from(&path, "0.4.1")
                .unwrap()
                .is_none()
        );
        assert!(!path.exists());
    }

    #[test]
    fn pending_whats_new_defaults_to_regular_start_for_legacy_files() {
        let pending: PendingWhatsNew = serde_json::from_str(
            r#"{"from_version":"0.4.0","to_tag":"v0.5.0","to_version":"0.5.0","notes":"Notes","html_url":"https://example.invalid"}"#,
        )
        .unwrap();
        assert!(!pending.open_in_settings);
    }

    #[test]
    fn extracts_deflated_nested_entry_and_verifies_crc() {
        let entry_name = "Glosyn-v0.1.0-windows-x64/glosyn.exe";
        let original = b"MZ-mock-pe-payload-for-glosyn-self-updater-verification";
        let zip = build_minimal_zip(entry_name, original);
        let extracted = extract_executable_bytes(&zip).unwrap();
        assert_eq!(extracted.as_ref(), original);

        // Corrupting a compressed payload byte (after 30-byte local header + filename) must fail
        let mut corrupted = zip.clone();
        corrupted[30 + entry_name.len() + 2] ^= 0xFF;
        assert!(extract_executable_bytes(&corrupted).is_err());
    }

    #[test]
    fn zip_rejects_disagreeing_headers_and_invalid_windows_payloads() {
        let zip = build_minimal_zip("folder/glosyn.exe", b"MZtest");
        for offset in [6, 8, 30] {
            let mut damaged = zip.clone();
            damaged[offset] ^= 1;
            assert!(
                extract_executable_bytes(&damaged).is_err(),
                "unexpected acceptance after local header change at {offset}"
            );
        }
        let invalid = build_minimal_zip("glosyn.exe", b"not a Windows program");
        assert!(extract_executable_bytes(&invalid).is_err());
        assert!(extract_executable_bytes(&zip[..zip.len() - 1]).is_err());
    }

    #[test]
    fn zip_streams_stored_or_deflated_entries_and_propagates_write_failure() {
        use std::io::Cursor;

        let mut program = vec![0x42; 300_000];
        program[..2].copy_from_slice(b"MZ");
        let digest = sha256_hex(&program);
        for method in [0, 8] {
            let mut zip = build_zip("Nested\\Glosyn.EXE", &program, method);
            let length = zip.len();
            zip[length - 2..].copy_from_slice(&u16::MAX.to_le_bytes());
            zip.resize(length + u16::MAX as usize, 0);
            let asset_hash = sha256_hex(&zip);
            assert_eq!(
                verified_hash(&zip, Some(&asset_hash), Some(&digest)).unwrap(),
                digest
            );
            assert!(verified_hash(&zip, Some(&asset_hash), Some(&asset_hash)).is_err());
            let mut short = [0; 32];
            let result = archive::extract_executable(&mut Cursor::new(&zip), &mut &mut short[..]);
            assert!(result.is_err());
            assert_eq!(short, program[..short.len()]);
        }
    }

    #[test]
    fn zip_enforces_declared_size_and_crc_before_installation() {
        use std::io::Cursor;

        let name = "glosyn.exe";
        let program = b"MZverified";
        let zip = build_minimal_zip(name, program);
        let central = zip.len() - 22 - 46 - name.len();
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join(name);
        fs::write(&current, b"MZold").unwrap();
        let digest = sha256_hex(program);
        for (field, value) in [(14, 0_u32), (22, 3), (22, 11), (22, u32::MAX)] {
            let mut damaged = zip.clone();
            for offset in [field, central + field + 2] {
                damaged[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            }
            let result =
                install_verified_reader(&current, Cursor::new(damaged), true, &digest, || {
                    panic!("damaged package must not be installed")
                });
            assert!(result.is_err());
            assert_eq!(fs::read(&current).unwrap(), b"MZold");
        }
        install_verified_reader(&current, Cursor::new(zip), true, &digest, || {
            assert_eq!(fs::read(&current).unwrap(), program);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn parses_sha256_from_sums_file_and_markdown_notes() {
        let hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let sums = format!("{hash}  Glosyn-v0.1.0-windows-x64.zip\n");
        assert_eq!(
            find_sha256_for_name(&sums, "Glosyn-v0.1.0-windows-x64.zip").as_deref(),
            Some(hash)
        );
        let md = format!("- `glosyn.exe`: `{hash}`");
        assert!(find_sha256_for_name(&format!("{hash}  glosyn.exe.old"), "glosyn.exe").is_none());
        assert_eq!(
            find_sha256_for_name(&md, "glosyn.exe").as_deref(),
            Some(hash)
        );
    }

    #[test]
    fn release_hash_must_come_from_outside_the_archive() {
        let mut exe = vec![0; 128 * 1024];
        exe[..2].copy_from_slice(b"MZ");
        let zip = build_minimal_zip("glosyn.exe", &exe);
        let digest = sha256_hex(&exe);
        assert!(verified_hash(&zip, None, None).is_err());
        assert!(verified_hash(&zip, Some(&digest), None).is_err());
        assert_eq!(
            verified_hash(&zip, Some(&sha256_hex(&zip)), None).unwrap(),
            digest
        );
        assert_eq!(verified_hash(&zip, None, Some(&digest)).unwrap(), digest);
    }

    #[test]
    fn verifies_standalone_exe_asset_and_prefers_exe_in_release_json() {
        let mut exe = vec![0; 128 * 1024];
        exe[..2].copy_from_slice(b"MZ");
        let digest = sha256_hex(&exe);
        assert!(verified_hash(&exe, None, None).is_err());
        assert_eq!(verified_hash(&exe, Some(&digest), None).unwrap(), digest);
        assert_eq!(verified_hash(&exe, None, Some(&digest)).unwrap(), digest);
        assert!(verified_hash(b"MZshort", Some(&sha256_hex(b"MZshort")), None).is_err());

        let json = serde_json::json!({
            "tag_name": "v0.1.1",
            "html_url": "https://github.com/pastchais/glosyn/releases/tag/v0.1.1",
            "published_at": "2026-11-30T12:00:00Z",
            "body": format!("- `glosyn.exe`: `{digest}`"),
            "assets": [
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://example.invalid/SHA256SUMS.txt"
                },
                {
                    "name": "glosyn.exe",
                    "browser_download_url": "https://example.invalid/glosyn.exe"
                }
            ]
        });
        let info = parse_release_json(&json).unwrap();
        assert_eq!(info.asset_name, "glosyn.exe");
        assert_eq!(
            info.asset_url.as_deref(),
            Some("https://example.invalid/glosyn.exe")
        );
        assert_eq!(info.inline_asset_sha256.as_deref(), Some(digest.as_str()));
        assert_eq!(info.inline_exe_sha256.as_deref(), Some(digest.as_str()));

        // GitHub native asset.digest also satisfies verification without release notes or SHA256SUMS.txt
        let digest_only_json = serde_json::json!({
            "tag_name": "v0.1.2",
            "html_url": "https://github.com/pastchais/glosyn/releases/tag/v0.1.2",
            "published_at": "2026-11-30T12:00:00Z",
            "body": "Bug fixes and improvements.",
            "assets": [
                {
                    "name": "glosyn.exe",
                    "digest": format!("sha256:{digest}"),
                    "browser_download_url": "https://example.invalid/glosyn.exe"
                }
            ]
        });
        let info2 = parse_release_json(&digest_only_json).unwrap();
        assert_eq!(info2.inline_asset_sha256.as_deref(), Some(digest.as_str()));
        assert!(info2.inline_exe_sha256.is_none());
        assert_eq!(
            verified_hash(&exe, info2.inline_asset_sha256.as_deref(), None).unwrap(),
            digest
        );
    }

    #[test]
    fn builds_mirror_urls_and_candidate_orders_for_china_and_direct_modes() {
        let raw = "https://github.com/pastchais/glosyn/releases/download/v0.1.2/glosyn.exe";
        assert_eq!(
            apply_mirror("https://cdn.gh-proxy.org/", raw).as_deref(),
            Some(
                "https://cdn.gh-proxy.org/https://github.com/pastchais/glosyn/releases/download/v0.1.2/glosyn.exe"
            )
        );
        assert_eq!(
            apply_mirror("https://mirror.example.com", raw).as_deref(),
            Some(
                "https://mirror.example.com/https://github.com/pastchais/glosyn/releases/download/v0.1.2/glosyn.exe"
            )
        );
        assert_eq!(
            apply_mirror("https://worker.example.com/?url={url}", raw).as_deref(),
            Some(
                "https://worker.example.com/?url=https://github.com/pastchais/glosyn/releases/download/v0.1.2/glosyn.exe"
            )
        );
        assert!(apply_mirror("ftp://bad.example.com/", raw).is_none());
        assert!(apply_mirror("not a url", raw).is_none());

        let direct = download_candidates(raw, "direct", false);
        assert_eq!(direct.len(), 1);
        assert_eq!(direct[0].1, raw);

        let auto_no_proxy = download_candidates(raw, "auto", false);
        assert!(
            auto_no_proxy
                .first()
                .unwrap()
                .1
                .starts_with("https://cdn.gh-proxy.org/")
        );
        assert_eq!(auto_no_proxy.last().unwrap().1, raw);

        let auto_with_proxy = download_candidates(raw, "auto", true);
        assert_eq!(auto_with_proxy.first().unwrap().1, raw);
        assert!(auto_with_proxy.len() > 1);

        let custom = download_candidates(raw, "https://my.proxy.dev", false);
        assert_eq!(custom.len(), 2);
        assert_eq!(custom[0].0, "my.proxy.dev");
        assert_eq!(custom[1].1, raw);
    }

    #[test]
    fn parses_fallback_version_sources_and_rejects_html_masquerade() {
        assert!(fallback_has_update("1.2.0", "v1.1.0", false).is_err());
        assert!(!fallback_has_update("1.2.0", "v1.2.0", true).unwrap());
        assert!(fallback_has_update("1.2.0", "v1.3.0", false).unwrap());
        let jsdelivr = serde_json::json!({
            "versions": [
                { "version": "0.1.0" },
                { "version": "0.1.2" },
                { "version": "0.2.0-rc.1" }
            ]
        });
        assert_eq!(
            parse_jsdelivr_latest_tag(&jsdelivr, false).as_deref(),
            Some("v0.1.2")
        );
        assert_eq!(
            parse_jsdelivr_latest_tag(&jsdelivr, true).as_deref(),
            Some("v0.2.0-rc.1")
        );

        assert_eq!(
            parse_latest_web_tag(r#"{"id":1,"tag_name":"v0.1.2"}"#).as_deref(),
            Some("v0.1.2")
        );
        assert!(parse_latest_web_tag("<!DOCTYPE html><html>blocked</html>").is_none());

        assert!(expected_payload_magic_ok("glosyn.exe", b"MZ\x90\x00"));
        assert!(!expected_payload_magic_ok("glosyn.exe", b"<!DOCTYPE html>"));
        assert!(expected_payload_magic_ok("glosyn.zip", b"PK\x03\x04"));
        assert!(!expected_payload_magic_ok("glosyn.zip", b"<!DOCTYPE html>"));
    }

    #[test]
    fn installation_rechecks_staged_bytes_and_rolls_back_on_launch_failure() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("glosyn.exe");
        fs::write(&current, b"old").unwrap();
        let expected = sha256_hex(b"new");
        assert!(
            install_verified(&current, b"changed", &expected, || panic!(
                "unverified launch"
            ))
            .is_err()
        );
        assert_eq!(fs::read(&current).unwrap(), b"old");
        let error = install_verified(&current, b"new", &expected, || {
            assert_eq!(fs::read(&current).unwrap(), b"new");
            Err("launch failed".into())
        })
        .unwrap_err();
        assert_eq!(error, "launch failed");
        assert_eq!(fs::read(&current).unwrap(), b"old");
        assert!(!backup_manifest_path(&current).exists());
        let manual = current.with_extension("exe.manual.old");
        let legacy = current.with_extension("exe.old");
        fs::write(&manual, b"manual").unwrap();
        fs::write(&legacy, b"legacy").unwrap();
        install_verified(&current, b"new", &expected, || Ok(())).unwrap();
        assert_eq!(fs::read(&current).unwrap(), b"new");
        let backup = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .find(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("glosyn.exe.glosyn-update-")
            })
            .unwrap()
            .path();
        assert_eq!(fs::read(&backup).unwrap(), b"old");
        assert!(backup_manifest_path(&current).is_file());
        cleanup_old_binary_at(&current).unwrap();
        assert!(!backup.exists());
        assert_eq!(fs::read(manual).unwrap(), b"manual");
        assert_eq!(fs::read(legacy).unwrap(), b"legacy");
    }

    #[test]
    fn installation_refuses_to_discard_a_pending_startup_recovery_pair() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("glosyn.exe");
        fs::write(&current, b"old").unwrap();
        install_verified(&current, b"new", &sha256_hex(b"new"), || Ok(())).unwrap();
        let manifest = backup_manifest_path(&current);
        let saved = fs::read(&manifest).unwrap();
        let record: BackupRecord = serde_json::from_slice(&saved).unwrap();
        let backup = record.path(&current).unwrap();
        let error =
            install_verified(&current, b"next", &sha256_hex(b"next"), || Ok(())).unwrap_err();
        assert!(error.contains("恢复记录"), "{error}");
        assert_eq!(fs::read(&current).unwrap(), b"new");
        assert_eq!(fs::read(&manifest).unwrap(), saved);
        assert_eq!(fs::read(&backup).unwrap(), b"old");
        cleanup_old_binary_at(&current).unwrap();
        install_verified(&current, b"next", &sha256_hex(b"next"), || Ok(())).unwrap();
        assert_eq!(fs::read(&current).unwrap(), b"next");
    }

    #[test]
    fn post_install_cleanup_preserves_changed_or_unverified_backup() {
        for changed in ["backup", "current", "record"] {
            let dir = tempfile::tempdir().unwrap();
            let current = dir.path().join("glosyn.exe");
            fs::write(&current, b"old").unwrap();
            install_verified(&current, b"new", &sha256_hex(b"new"), || Ok(())).unwrap();
            let manifest = backup_manifest_path(&current);
            let mut record: BackupRecord =
                serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
            let backup = record.path(&current).unwrap();
            match changed {
                "backup" => fs::write(&backup, b"modified").unwrap(),
                "current" => fs::write(&current, b"modified").unwrap(),
                _ => {
                    record.id = "../foreign".into();
                    fs::write(&manifest, serde_json::to_vec(&record).unwrap()).unwrap();
                }
            }
            assert!(cleanup_old_binary_at(&current).is_err());
            assert!(backup.exists() && manifest.exists());
        }
    }

    #[test]
    fn installation_never_overwrites_an_existing_recovery_copy() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("glosyn.exe");
        let candidate = dir.path().join("candidate.exe");
        let backup = dir.path().join("previous.old");
        fs::write(&current, b"running").unwrap();
        fs::write(&candidate, b"new").unwrap();
        fs::write(&backup, b"previous").unwrap();
        assert!(replace_executable_with_retries(&current, &candidate, &backup).is_err());
        assert_eq!(fs::read(&backup).unwrap(), b"previous");
        assert_eq!(fs::read(&current).unwrap(), b"running");
    }

    #[test]
    fn failed_rollback_keeps_the_previous_binary_and_recovery_record() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("glosyn.exe");
        fs::write(&current, b"old").unwrap();
        let error = install_verified(&current, b"new", &sha256_hex(b"new"), || {
            fs::write(&current, b"changed").unwrap();
            Err("startup rejected".into())
        })
        .unwrap_err();
        assert!(error.contains("回滚失败"));
        let record: BackupRecord =
            serde_json::from_slice(&fs::read(backup_manifest_path(&current)).unwrap()).unwrap();
        assert_eq!(fs::read(record.path(&current).unwrap()).unwrap(), b"old");
        assert_eq!(fs::read(&current).unwrap(), b"changed");
    }

    #[test]
    fn replaces_running_image_and_launches_the_replacement() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        const CHILD: &str = "GLOSYN_TEST_WAIT_FOR_STDIN";
        if std::env::var_os(CHILD).is_some() {
            let mut byte = [0];
            assert_eq!(std::io::stdin().read(&mut byte).unwrap(), 0);
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("glosyn.exe");
        let test_binary = std::env::current_exe().unwrap();
        fs::copy(&test_binary, &current).unwrap();
        let mut previous = Command::new(&current)
            .args([
                "--exact",
                "updater::tests::replaces_running_image_and_launches_the_replacement",
            ])
            .env(CHILD, "1")
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let new = fs::read(&test_binary).unwrap();
        let failed = b"MZ-rejected-replacement";
        let error = install_verified(&current, failed, &sha256_hex(failed), || {
            assert!(previous.try_wait().unwrap().is_none());
            assert_eq!(fs::read(&current).unwrap(), failed);
            Err("not ready".into())
        })
        .unwrap_err();
        assert_eq!(error, "not ready");
        assert_eq!(current_file_sha256(&current).unwrap(), sha256_hex(&new));
        assert!(!backup_manifest_path(&current).exists());
        let result = install_verified(&current, &new, &sha256_hex(&new), || {
            assert!(previous.try_wait().unwrap().is_none());
            let status = Command::new(&current)
                .arg("--list")
                .creation_flags(0x08000000)
                .stdout(Stdio::null())
                .status()
                .map_err(|e| e.to_string())?;
            if status.success() {
                Ok(())
            } else {
                Err(status.to_string())
            }
        });
        drop(previous.stdin.take());
        assert!(previous.wait().unwrap().success());
        result.unwrap();
    }

    fn fast_test_policy(min_payload_bytes: u64) -> DownloadPolicy {
        DownloadPolicy {
            connect_timeout: Duration::from_secs(2),
            read_timeout: Duration::from_millis(600),
            total_timeout: Duration::from_secs(5),
            stall_grace: Duration::from_millis(120),
            stall_window: Duration::from_millis(180),
            min_bytes_per_sec: 16 * 1024,
            max_slow_windows: 1,
            min_payload_bytes,
            max_resume_retries: 2,
            min_resume_offset: 64,
            hedge_delay: Duration::from_millis(120),
            probe_batch_size: 3,
        }
    }

    fn mock_pe_payload(size: usize) -> Vec<u8> {
        let mut buf = vec![0u8; size];
        buf[..2].copy_from_slice(b"MZ");
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        for b in buf.iter_mut().skip(2) {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *b = (state & 0xFF) as u8;
        }
        buf
    }

    async fn read_http_request(socket: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut req = Vec::new();
        while !req.ends_with(b"\r\n\r\n") {
            let mut b = [0u8; 1];
            if socket.read(&mut b).await.unwrap_or(0) == 0 {
                break;
            }
            req.push(b[0]);
            if req.len() > 8192 {
                break;
            }
        }
        String::from_utf8_lossy(&req).into_owned()
    }

    #[test]
    fn prefers_zip_over_exe_and_captures_asset_size() {
        let exe_hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let zip_hash = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let json = serde_json::json!({
            "tag_name": "v0.3.0",
            "html_url": "https://github.com/pastchais/glosyn/releases/tag/v0.3.0",
            "published_at": "2026-12-08T12:00:00Z",
            "body": format!("- `Glosyn-v0.3.0-windows-x64.zip`: `{zip_hash}`\n- `glosyn.exe`: `{exe_hash}`"),
            "assets": [
                {
                    "name": "glosyn.exe",
                    "size": 21424128,
                    "browser_download_url": "https://example.invalid/glosyn.exe"
                },
                {
                    "name": "Glosyn-v0.3.0-windows-x64.zip",
                    "size": 9290482,
                    "browser_download_url": "https://example.invalid/Glosyn-v0.3.0-windows-x64.zip"
                }
            ]
        });
        let info = parse_release_json(&json).unwrap();
        assert_eq!(info.asset_name, "Glosyn-v0.3.0-windows-x64.zip");
        assert_eq!(info.asset_size, Some(9290482));
        assert_eq!(info.inline_asset_sha256.as_deref(), Some(zip_hash));
        assert_eq!(info.inline_exe_sha256.as_deref(), Some(exe_hash));

        // Manifest with both ZIP and EXE prefers ZIP and ignores comment lines
        let sums = format!(
            "# glosyn-release: v0.3.0\n{zip_hash}  Glosyn-v0.3.0-windows-x64.zip\n{exe_hash}  glosyn.exe\n"
        );
        let from_sums = release_from_sums_text("v0.3.0", &sums, None).unwrap();
        assert_eq!(from_sums.asset_name, "Glosyn-v0.3.0-windows-x64.zip");
        assert_eq!(from_sums.inline_asset_sha256.as_deref(), Some(zip_hash));
        assert_eq!(from_sums.inline_exe_sha256.as_deref(), Some(exe_hash));

        // Legacy manifest with only glosyn.exe falls back seamlessly
        let legacy_sums = format!("{exe_hash}  glosyn.exe\n");
        let legacy = release_from_sums_text("v0.2.9", &legacy_sums, None).unwrap();
        assert_eq!(legacy.asset_name, "glosyn.exe");
        assert_eq!(legacy.inline_asset_sha256.as_deref(), Some(exe_hash));
    }

    #[test]
    fn formats_download_progress_without_zero_total_bug() {
        let unknown = DownloadProgress {
            phase: DownloadPhase::Downloading,
            downloaded: 2 * 1024 * 1024,
            total: None,
            bytes_per_sec: Some(512 * 1024),
            source: "cdn.gh-proxy.org".into(),
            attempt: 1,
            total_sources: 7,
        };
        let full = format_download_status(&unknown, false);
        assert!(full.contains("2.0 MiB"));
        assert!(full.contains("总大小未知"));
        assert!(!full.contains("/ 0"));
        assert!(download_fraction(&unknown).is_none());

        let zero_total = DownloadProgress {
            total: Some(0),
            ..unknown.clone()
        };
        assert!(!format_download_status(&zero_total, false).contains("/ 0"));
        assert!(download_fraction(&zero_total).is_none());

        let known = DownloadProgress {
            phase: DownloadPhase::Downloading,
            downloaded: 4 * 1024 * 1024,
            total: Some(8 * 1024 * 1024),
            bytes_per_sec: Some(2 * 1024 * 1024),
            source: "ghfast.top".into(),
            attempt: 2,
            total_sources: 7,
        };
        let known_text = format_download_status(&known, false);
        assert!(known_text.contains("4.0 MiB / 8.0 MiB"));
        assert!(known_text.contains("50%"));
        assert!(known_text.contains("2.0 MiB/s"));
        assert_eq!(download_fraction(&known), Some(0.5));
        assert!(format_download_status(&known, true).contains("50%"));
    }

    #[test]
    fn promotes_last_good_mirror_only_in_auto_mode() {
        let raw = "https://github.com/pastchais/glosyn/releases/download/v0.3.0/Glosyn.zip";
        let auto =
            download_candidates_with_preferred(raw, "auto", false, Some("https://ghfast.top"));
        assert_eq!(auto[0].label, "ghfast.top");

        let direct =
            download_candidates_with_preferred(raw, "direct", false, Some("https://ghfast.top"));
        assert_eq!(direct.len(), 1);
        assert_eq!(direct[0].key, "direct");

        let explicit = download_candidates_with_preferred(
            raw,
            "https://hk.gh-proxy.org/",
            false,
            Some("https://ghfast.top"),
        );
        assert_eq!(explicit[0].label, "hk.gh-proxy.org");
    }

    #[tokio::test]
    async fn hedged_probe_rejects_bad_size_and_slow_mirror_and_succeeds_on_fast_source() {
        use tokio::io::AsyncWriteExt;

        let exe = mock_pe_payload(4096);
        let zip = build_minimal_zip("glosyn.exe", &exe);
        let zip_sha = sha256_hex(&zip);
        let exe_sha = sha256_hex(&exe);

        // Source 1: returns mismatched Content-Length -> rejected immediately at 0 bytes
        let bad_len_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bad_len_url = format!("http://{}/bad.zip", bad_len_listener.local_addr().unwrap());
        let bad_len_srv = tokio::spawn(async move {
            if let Ok((mut sock, _)) = bad_len_listener.accept().await {
                read_http_request(&mut sock).await;
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 99999\r\nConnection: close\r\n\r\nPK",
                    )
                    .await;
            }
        });

        // Source 2: hangs on first byte past hedge_delay so Source 3 wins via hedged race
        let stall_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stall_url = format!("http://{}/stall.zip", stall_listener.local_addr().unwrap());
        let stall_srv = tokio::spawn(async move {
            if let Ok((mut sock, _)) = stall_listener.accept().await {
                read_http_request(&mut sock).await;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });

        // Source 3: fast healthy ZIP server
        let good_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let good_url = format!("http://{}/good.zip", good_listener.local_addr().unwrap());
        let zip_clone = zip.clone();
        let good_srv = tokio::spawn(async move {
            let (mut sock, _) = good_listener.accept().await.unwrap();
            read_http_request(&mut sock).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                zip_clone.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(&zip_clone).await.unwrap();
        });

        let candidates = vec![
            DownloadCandidate {
                key: "bad-len".into(),
                label: "bad-len".into(),
                url: bad_len_url,
            },
            DownloadCandidate {
                key: "stall".into(),
                label: "stall".into(),
                url: stall_url,
            },
            DownloadCandidate {
                key: "good".into(),
                label: "good".into(),
                url: good_url,
            },
        ];
        let dir = tempfile::tempdir().unwrap();
        let policy = fast_test_policy(512);
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(policy.connect_timeout)
            .read_timeout(policy.read_timeout)
            .timeout(policy.total_timeout)
            .build()
            .unwrap();

        let (streamed, verified_exe, winning_key) = download_from_candidates(
            &client,
            candidates,
            DownloadTarget {
                asset_name: "Glosyn-v0.3.0-windows-x64.zip",
                expected_size: Some(zip.len() as u64),
                asset_hash: Some(&zip_sha),
                exe_hash: Some(&exe_sha),
            },
            dir.path(),
            policy,
            &|_| {},
        )
        .await
        .unwrap();

        stall_srv.abort();
        let _ = bad_len_srv.await;
        good_srv.await.unwrap();

        assert_eq!(winning_key, "good");
        assert!(streamed.is_zip);
        assert_eq!(verified_exe, exe_sha);
    }

    #[tokio::test]
    async fn hedged_download_retries_canceled_sources_until_success_or_exhaustion() {
        use tokio::io::AsyncWriteExt;

        async fn reply(socket: &mut tokio::net::TcpStream, payload: &[u8]) {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            socket.write_all(payload).await.unwrap();
        }

        for valid_last_source in [true, false] {
            let payload = mock_pe_payload(4096);
            let expected = sha256_hex(&payload);
            let mut corrupted = payload.clone();
            corrupted[100] ^= 1;
            let mut servers = tokio::task::JoinSet::new();
            let (first_probe, first_seen) = tokio::sync::oneshot::channel();
            let (second_probe, second_seen) = tokio::sync::oneshot::channel();
            let mut candidates = Vec::new();

            for (key, wait) in [("bad-a", first_seen), ("bad-c", second_seen)] {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let url = format!("http://{}/glosyn.exe", listener.local_addr().unwrap());
                candidates.push(DownloadCandidate {
                    key: key.into(),
                    label: key.into(),
                    url,
                });
                let data = corrupted.clone();
                servers.spawn(async move {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    read_http_request(&mut socket).await;
                    // Wait for the other probe to start before winning with invalid bytes.
                    wait.await.unwrap();
                    reply(&mut socket, &data).await;
                });
            }

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            candidates.insert(
                1,
                DownloadCandidate {
                    key: "last-source".into(),
                    label: "last-source".into(),
                    url: format!("http://{}/glosyn.exe", listener.local_addr().unwrap()),
                },
            );
            let final_payload = if valid_last_source {
                payload.clone()
            } else {
                corrupted
            };
            servers.spawn(async move {
                let mut canceled_probes = Vec::new();
                for signal in [first_probe, second_probe] {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    read_http_request(&mut socket).await;
                    signal.send(()).unwrap();
                    // Keep both responses pending until the downloader cancels them.
                    canceled_probes.push(socket);
                }
                let (mut socket, _) = listener.accept().await.unwrap();
                read_http_request(&mut socket).await;
                reply(&mut socket, &final_payload).await;
            });

            let mut policy = fast_test_policy(512);
            policy.probe_batch_size = 2;
            policy.hedge_delay = Duration::from_millis(10);
            policy.read_timeout = Duration::from_secs(2);
            let client = reqwest::Client::builder()
                .no_proxy()
                .read_timeout(policy.read_timeout)
                .timeout(policy.total_timeout)
                .build()
                .unwrap();
            let cache = tempfile::tempdir().unwrap();
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                download_from_candidates(
                    &client,
                    candidates,
                    DownloadTarget {
                        asset_name: "glosyn.exe",
                        expected_size: Some(payload.len() as u64),
                        asset_hash: Some(&expected),
                        exe_hash: Some(&expected),
                    },
                    cache.path(),
                    policy,
                    &|_| {},
                ),
            )
            .await
            .expect("download candidates must be exhausted in finite time");

            if valid_last_source {
                let (streamed, hash, key) = result.unwrap_or_else(|err| {
                    panic!("the healthy source was canceled twice, not failed: {err}")
                });
                assert_eq!(key, "last-source");
                assert_eq!(hash, expected);
                assert_eq!(fs::read(streamed.file.path()).unwrap(), payload);
            } else {
                let error = result.err().expect("all three invalid sources must fail");
                for key in ["bad-a", "bad-c", "last-source"] {
                    assert!(error.contains(key), "missing failure for {key}: {error}");
                }
            }
            tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(result) = servers.join_next().await {
                    result.unwrap();
                }
            })
            .await
            .expect("every source must have finished serving");
            assert_eq!(fs::read_dir(cache.path()).unwrap().count(), 0);
        }
    }

    #[tokio::test]
    async fn cuts_off_low_speed_trickle_and_switches_to_healthy_source() {
        use tokio::io::AsyncWriteExt;

        let exe = mock_pe_payload(4096);
        let exe_sha = sha256_hex(&exe);

        // Trickle server: sends header + 2 bytes immediately, then 16 bytes every 80ms (~200 B/s)
        let slow_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let slow_url = format!("http://{}/slow.exe", slow_listener.local_addr().unwrap());
        let slow_len = exe.len();
        let slow_srv = tokio::spawn(async move {
            if let Ok((mut sock, _)) = slow_listener.accept().await {
                read_http_request(&mut sock).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {slow_len}\r\nConnection: close\r\n\r\n"
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(b"MZ").await;
                for _ in 0..30 {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    if sock.write_all(&[0x41u8; 16]).await.is_err() {
                        break;
                    }
                }
            }
        });

        let fast_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fast_url = format!("http://{}/fast.exe", fast_listener.local_addr().unwrap());
        let exe_clone = exe.clone();
        let fast_srv = tokio::spawn(async move {
            let (mut sock, _) = fast_listener.accept().await.unwrap();
            read_http_request(&mut sock).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                exe_clone.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            sock.write_all(&exe_clone).await.unwrap();
        });

        let candidates = vec![
            DownloadCandidate {
                key: "slow".into(),
                label: "slow".into(),
                url: slow_url,
            },
            DownloadCandidate {
                key: "fast".into(),
                label: "fast".into(),
                url: fast_url,
            },
        ];
        let dir = tempfile::tempdir().unwrap();
        let mut policy = fast_test_policy(512);
        policy.probe_batch_size = 1; // force slow to win probe first so stall watchdog is exercised
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(policy.connect_timeout)
            .read_timeout(policy.read_timeout)
            .timeout(policy.total_timeout)
            .build()
            .unwrap();

        let (streamed, verified_exe, winning_key) = download_from_candidates(
            &client,
            candidates,
            DownloadTarget {
                asset_name: "glosyn.exe",
                expected_size: Some(exe.len() as u64),
                asset_hash: Some(&exe_sha),
                exe_hash: Some(&exe_sha),
            },
            dir.path(),
            policy,
            &|_| {},
        )
        .await
        .unwrap();

        slow_srv.abort();
        fast_srv.await.unwrap();

        assert_eq!(winning_key, "fast");
        assert!(!streamed.is_zip);
        assert_eq!(verified_exe, exe_sha);
    }

    #[tokio::test]
    async fn resume_rejects_changed_etag_or_inconsistent_range() {
        use tokio::io::AsyncWriteExt;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for (etag, range) in [
            ("\"v2\"", "bytes 3-5/6"),
            ("\"v1\"", "bytes 3-4/6"),
            ("\"v1\"", "bytes 2-5/6"),
            ("\"v1\"", "bytes 3-5/8"),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/update", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                read_http_request(&mut socket).await;
                let response = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: {range}\r\nETag: {etag}\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc"
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            });
            let response = resume_stream(&client, &url, 3, Some(6), Some("\"v1\"")).await;
            server.await.unwrap();
            assert!(response.is_err(), "{etag} {range}");
        }
    }

    #[tokio::test]
    async fn invalid_resume_discards_the_old_prefix_before_retrying() {
        use tokio::io::AsyncWriteExt;

        for status in [200, 416, 206] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/update", listener.local_addr().unwrap());
            let bytes = mock_pe_payload(4096);
            let expected = sha256_hex(&bytes);
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                read_http_request(&mut socket).await;
                socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nETag: \"old\"\r\nConnection: close\r\n\r\n").await.unwrap();
                let mut stale = bytes[..1024].to_vec();
                stale[23] ^= 1;
                socket.write_all(&stale).await.unwrap();
                drop(socket);
                let (mut socket, _) = listener.accept().await.unwrap();
                let range = read_http_request(&mut socket).await.to_lowercase();
                assert!(range.contains("range: bytes=1024-"));
                assert!(range.contains("if-range: \"old\""));
                if status != 200 {
                    let invalid = if status == 416 {
                        "416 Range Not Satisfiable\r\nContent-Range: bytes */4096"
                    } else {
                        "206 Partial Content\r\nContent-Range: bytes 1024-4095/4096\r\nETag: \"new\""
                    };
                    socket
                        .write_all(
                            format!("HTTP/1.1 {invalid}\r\nConnection: close\r\n\r\n").as_bytes(),
                        )
                        .await
                        .unwrap();
                    drop(socket);
                    (socket, _) = listener.accept().await.unwrap();
                    assert!(
                        !read_http_request(&mut socket)
                            .await
                            .to_lowercase()
                            .contains("range:")
                    );
                }
                socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nETag: \"new\"\r\nConnection: close\r\n\r\n").await.unwrap();
                socket.write_all(&bytes).await.unwrap();
            });
            let policy = fast_test_policy(512);
            let client = build_download_client(policy, false).unwrap();
            let opened = probe_candidate(
                client,
                None,
                DownloadCandidate {
                    key: "test".into(),
                    label: "test".into(),
                    url,
                },
                1,
                "glosyn.exe".into(),
                Some(4096),
                policy,
            )
            .await
            .unwrap();
            let dir = tempfile::tempdir().unwrap();
            let result = stream_opened_to_file(opened, dir.path(), 1, policy, &|_| {})
                .await
                .unwrap_or_else(|error| panic!("HTTP {status}: {error}"));
            server.await.unwrap();
            assert_eq!(result.asset_sha256, expected);
            assert_eq!(result.file.as_file().metadata().unwrap().len(), 4096);
        }
    }

    #[tokio::test]
    async fn resumes_truncated_download_via_http_range_206() {
        use tokio::io::AsyncWriteExt;

        let exe = mock_pe_payload(4096);
        let exe_sha = sha256_hex(&exe);
        let split = 1024usize;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/resume.exe", listener.local_addr().unwrap());
        let exe_clone = exe.clone();
        let srv = tokio::spawn(async move {
            // Request 1: drop connection after sending first `split` bytes
            let (mut sock1, _) = listener.accept().await.unwrap();
            let req1 = read_http_request(&mut sock1).await;
            assert!(!req1.to_ascii_lowercase().contains("range:"));
            let head1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n",
                exe_clone.len()
            );
            sock1.write_all(head1.as_bytes()).await.unwrap();
            sock1.write_all(&exe_clone[..split]).await.unwrap();
            drop(sock1);

            // Request 2: expect Range + If-Range and serve 206 Partial Content for remainder
            let (mut sock2, _) = listener.accept().await.unwrap();
            let req2 = read_http_request(&mut sock2).await;
            let lower = req2.to_ascii_lowercase();
            assert!(lower.contains(&format!("range: bytes={split}-")), "{req2}");
            assert!(lower.contains("if-range: \"v1\""), "{req2}");
            let rest = &exe_clone[split..];
            let head2 = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {split}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                exe_clone.len() - 1,
                exe_clone.len(),
                rest.len()
            );
            sock2.write_all(head2.as_bytes()).await.unwrap();
            sock2.write_all(rest).await.unwrap();
        });

        let dir = tempfile::tempdir().unwrap();
        let policy = fast_test_policy(512);
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(policy.connect_timeout)
            .read_timeout(policy.read_timeout)
            .timeout(policy.total_timeout)
            .build()
            .unwrap();

        let (streamed, verified_exe, winning_key) = download_from_candidates(
            &client,
            vec![DownloadCandidate {
                key: "resume".into(),
                label: "resume".into(),
                url,
            }],
            DownloadTarget {
                asset_name: "glosyn.exe",
                expected_size: Some(exe.len() as u64),
                asset_hash: Some(&exe_sha),
                exe_hash: Some(&exe_sha),
            },
            dir.path(),
            policy,
            &|_| {},
        )
        .await
        .unwrap();

        srv.await.unwrap();
        assert_eq!(winning_key, "resume");
        assert_eq!(verified_exe, exe_sha);
        assert_eq!(streamed.size, exe.len() as u64);
    }

    #[tokio::test]
    async fn streams_chunked_without_content_length_and_cleans_stale_updates() {
        use tokio::io::AsyncWriteExt;

        let exe = mock_pe_payload(2048);
        let exe_sha = sha256_hex(&exe);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/chunked.exe", listener.local_addr().unwrap());
        let exe_clone = exe.clone();
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            read_http_request(&mut sock).await;
            sock.write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
            for chunk in exe_clone.chunks(512) {
                sock.write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                    .await
                    .unwrap();
                sock.write_all(chunk).await.unwrap();
                sock.write_all(b"\r\n").await.unwrap();
            }
            sock.write_all(b"0\r\n\r\n").await.unwrap();
        });

        let dir = tempfile::tempdir().unwrap();
        let stale = dir.path().join("glosyn-download-orphan.tmp");
        let user_file = dir.path().join("manual.tmp");
        fs::write(&user_file, b"user").unwrap();
        fs::write(&stale, b"leftover").unwrap();
        cleanup_stale_updates_in(dir.path());
        assert!(!stale.exists());
        assert!(user_file.exists());

        let policy = DownloadPolicy {
            stall_grace: DownloadPolicy::default().stall_grace,
            ..fast_test_policy(512)
        };
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let seen_zero_total = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen_zero_ref = seen_zero_total.clone();

        let (_streamed, verified, _) = download_from_candidates(
            &client,
            vec![DownloadCandidate {
                key: "chunked".into(),
                label: "chunked".into(),
                url,
            }],
            DownloadTarget {
                asset_name: "glosyn.exe",
                expected_size: None,
                asset_hash: Some(&exe_sha),
                exe_hash: None,
            },
            dir.path(),
            policy,
            &move |p| {
                if p.total == Some(0) {
                    seen_zero_ref.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            },
        )
        .await
        .unwrap();

        srv.await.unwrap();
        assert_eq!(verified, exe_sha);
        assert!(!seen_zero_total.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[tokio::test]
    async fn fetches_and_verifies_signed_manifest_from_local_mirror() {
        use ring::rand::SystemRandom;
        use ring::signature::{Ed25519KeyPair, KeyPair};
        use tokio::io::AsyncWriteExt;

        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pk: [u8; 32] = pair.public_key().as_ref().try_into().unwrap();

        let exe_sha = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
        let manifest = format!("# glosyn-release: v0.3.0\n{exe_sha}  glosyn.exe\n");
        let sig_hex = format!("{}\n", hex::encode(pair.sign(manifest.as_bytes()).as_ref()));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let manifest_clone = manifest.clone();
        let sig_clone = sig_hex.clone();
        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut sock).await;
                let body = if req.contains("SHA256SUMS.txt.sig") {
                    sig_clone.as_bytes()
                } else {
                    manifest_clone.as_bytes()
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                sock.write_all(head.as_bytes()).await.unwrap();
                sock.write_all(body).await.unwrap();
            }
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let (text, signed) = fetch_signed_manifest_from_urls(
            &client,
            &format!("{base}/SHA256SUMS.txt"),
            &format!("{base}/SHA256SUMS.txt.sig"),
            "v0.3.0",
            &pk,
        )
        .await
        .unwrap();
        srv.await.unwrap();

        assert_eq!(text, manifest);
        assert_eq!(signed.sums, manifest.as_bytes());
        assert_eq!(signed.sig, sig_hex.as_bytes());
    }

    #[test]
    fn clean_release_notes_preserves_markdown_and_strips_checksum_and_usage() {
        let long_item = "- 优化自动更新镜像探测与断网降级回退逻辑，避免误报失败。\n".repeat(25);
        let raw = format!(
            "## Glosyn v0.3.0\n\n### 更新内容\n{long_item}\n### Usage\nDownload `glosyn.exe` and double click.\n\n### SHA-256 Checksum\n- `glosyn.exe`: `0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef`\n"
        );
        let cleaned = clean_release_notes(&raw, "v0.3.0");
        assert!(
            cleaned.chars().count() > 600,
            "should not truncate at 600 chars"
        );
        assert!(cleaned.contains("### 更新内容"));
        assert!(!cleaned.contains("SHA-256 Checksum"));
        assert!(!cleaned.contains("### Usage"));
        assert!(!cleaned.starts_with("## Glosyn v0.3.0"));

        // When a release only has Usage + SHA-256 (e.g. legacy release), keep Usage instead of empty
        let legacy = "## Glosyn v0.2.11\n\n### Usage\nDownload and run `glosyn.exe`.\n\n### SHA-256 Checksum\n- `glosyn.exe`: `aaaa`\n";
        let legacy_cleaned = clean_release_notes(legacy, "v0.2.11");
        assert!(legacy_cleaned.contains("Download and run `glosyn.exe`."));
        assert!(!legacy_cleaned.contains("SHA-256 Checksum"));
    }
}
