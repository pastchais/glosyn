//! GitHub Release update checker, SHA-256 verifier, standalone `.exe` / ZIP
//! payload loader, and atomic Windows self-replacement with single-instance handoff.

use std::fs;
use std::io::{Read, Seek, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use flate2::read::DeflateDecoder;
use futures_util::StreamExt;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{config, platform};

mod handoff;

const REPO_LATEST_API: &str = "https://api.github.com/repos/pastchais/glosyn/releases/latest";
const REPO_RELEASES_API: &str = "https://api.github.com/repos/pastchais/glosyn/releases?per_page=8";
const REPO_LATEST_WEB: &str = "https://github.com/pastchais/glosyn/releases/latest";
const REPO_DOWNLOAD_BASE: &str = "https://github.com/pastchais/glosyn/releases/download";
const REPO_TAG_BASE: &str = "https://github.com/pastchais/glosyn/releases/tag";
const JSDELIVR_VERSIONS_API: &str = "https://data.jsdelivr.com/v1/packages/gh/pastchais/glosyn";
pub const RELEASES_PAGE_URL: &str = "https://github.com/pastchais/glosyn/releases";
const MAX_ZIP_BYTES: usize = 128 * 1024 * 1024;

const BUILTIN_DOWNLOAD_MIRRORS: &[&str] = &[
    "https://cdn.gh-proxy.org/",
    "https://hk.gh-proxy.org/",
    "https://gh-proxy.com/",
    "https://gh-proxy.org/",
    "https://ghfast.top/",
    "https://githubproxy.cc/",
];
const BUILTIN_WEB_RELEASE_MIRRORS: &[&str] = &["https://ghfast.top/"];

#[derive(Clone, Debug)]
pub struct StagedUpdate {
    archive: Arc<tempfile::TempPath>,
    exe_hash: String,
    pub needs_elevation: bool,
}

#[cfg(test)]
impl StagedUpdate {
    pub(crate) fn invalid_for_test() -> Self {
        Self {
            archive: Arc::new(tempfile::NamedTempFile::new().unwrap().into_temp_path()),
            exe_hash: "0".repeat(64),
            needs_elevation: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub tag: String,
    pub version: String,
    pub prerelease: bool,
    pub published_at: String,
    pub html_url: String,
    pub notes: String,
    pub asset_url: Option<String>,
    pub asset_name: String,
    pub sums_name: Option<String>,
    pub inline_asset_sha256: Option<String>,
    pub inline_exe_sha256: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate {
        checked_at: Instant,
    },
    Available(ReleaseInfo),
    Downloading {
        info: ReleaseInfo,
        downloaded: u64,
        total: Option<u64>,
        source: String,
    },
    ReadyToRestart {
        info: ReleaseInfo,
        staged: StagedUpdate,
    },
    SavingHistory {
        info: ReleaseInfo,
        staged: StagedUpdate,
        start_hidden: bool,
    },
    Installing,
    Restarting,
    Failed {
        message: String,
        info: Option<ReleaseInfo>,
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
    let s = raw.trim().trim_start_matches(['v', 'V']);
    if s.is_empty() {
        return None;
    }
    let without_build = s.split('+').next().unwrap_or(s);
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) => (c, (!p.trim().is_empty()).then(|| p.trim().to_owned())),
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
    build_client(6, 10, 12, true)
}

fn build_client(
    connect_secs: u64,
    read_secs: u64,
    total_secs: u64,
    official_only: bool,
) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(connect_secs))
        .read_timeout(Duration::from_secs(read_secs))
        .timeout(Duration::from_secs(total_secs))
        .user_agent(format!("Glosyn/{}", current_version()));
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
    if let Some(proxy_url) = platform::system_proxy_url()
        && let Ok(proxy) = reqwest::Proxy::all(&proxy_url)
    {
        builder = builder.proxy(proxy);
    }
    builder
        .build()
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

fn download_candidates(
    github_url: &str,
    mirror_setting: &str,
    has_system_proxy: bool,
) -> Vec<(String, String)> {
    let setting = mirror_setting.trim();
    let direct = ("GitHub 直连".to_owned(), github_url.to_owned());
    if setting.eq_ignore_ascii_case(config::UPDATE_MIRROR_DIRECT) {
        return vec![direct];
    }

    let mut out: Vec<(String, String)> = Vec::new();
    let push_mirror = |out: &mut Vec<(String, String)>, m: &str| {
        if let Some(url) = apply_mirror(m, github_url)
            && !out.iter().any(|(_, existing)| existing == &url)
        {
            out.push((mirror_display_label(m), url));
        }
    };

    if setting.is_empty() || setting.eq_ignore_ascii_case(config::UPDATE_MIRROR_AUTO) {
        if has_system_proxy {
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
    let prerelease = v
        .get("prerelease")
        .and_then(Value::as_bool)
        .unwrap_or(semver.pre.is_some());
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

    let mut exe_asset: Option<(String, String, Option<String>)> = None;
    let mut zip_asset: Option<(String, String, Option<String>)> = None;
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
            if lower == "sha256sums.txt" {
                sums_name = Some(name.to_owned());
            } else if lower.ends_with(".exe") {
                let exact = lower == "glosyn.exe";
                let preferred = exact
                    || exe_asset.is_none()
                    || (lower.contains("glosyn")
                        && exe_asset
                            .as_ref()
                            .is_some_and(|(_, cur, _)| !cur.eq_ignore_ascii_case("glosyn.exe")));
                if preferred {
                    exe_asset = Some((url.to_owned(), name.to_owned(), digest));
                }
            } else if lower.ends_with(".zip") {
                let preferred = lower.contains("windows") || zip_asset.is_none();
                if preferred {
                    zip_asset = Some((url.to_owned(), name.to_owned(), digest));
                }
            }
        }
    }

    let (asset_url, asset_name, asset_digest) = match exe_asset.or(zip_asset) {
        Some((url, name, digest)) => (Some(url), name, digest),
        None => (None, String::new(), None),
    };

    let inline_asset_sha256 = asset_digest.or_else(|| {
        (!asset_name.is_empty())
            .then(|| find_sha256_for_name(raw_body, &asset_name))
            .flatten()
    });
    let inline_exe_sha256 = find_sha256_for_name(raw_body, "glosyn.exe");
    let notes = clean_release_notes(raw_body);

    Some(ReleaseInfo {
        tag,
        version,
        prerelease,
        published_at,
        html_url,
        notes,
        asset_url,
        asset_name,
        sums_name,
        inline_asset_sha256,
        inline_exe_sha256,
    })
}

fn clean_release_notes(raw: &str) -> String {
    let mut lines = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("## ") || trimmed.starts_with("### ") {
            let heading = trimmed.trim_start_matches('#').trim();
            if !lines.is_empty() {
                lines.push(String::new());
            }
            lines.push(format!("【{heading}】"));
        } else {
            let cleaned = trimmed.replace("``", "`");
            lines.push(cleaned);
        }
    }
    let joined = lines.join("\n").trim().to_owned();
    if joined.chars().count() > 600 {
        let mut short: String = joined.chars().take(600).collect();
        short.push_str("\n…");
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
    if !name.eq_ignore_ascii_case("SHA256SUMS.txt") {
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

async fn release_from_official_sums(
    client: &reqwest::Client,
    tag: &str,
) -> Result<ReleaseInfo, String> {
    let semver = parse_semver(tag).ok_or_else(|| "发布版本标签无效".to_owned())?;
    let version = match &semver.pre {
        Some(pre) => format!("{}.{}.{}-{pre}", semver.major, semver.minor, semver.patch),
        None => format!("{}.{}.{}", semver.major, semver.minor, semver.patch),
    };
    let exe_url = format!("{REPO_DOWNLOAD_BASE}/{tag}/glosyn.exe");
    let sums = official_sums(client, tag, "SHA256SUMS.txt").await?;
    let sha256 = find_sha256_for_name(&sums, "glosyn.exe")
        .ok_or_else(|| format!("{tag} 官方清单缺少 glosyn.exe 的 SHA-256"))?;
    Ok(ReleaseInfo {
        tag: tag.to_owned(),
        version,
        prerelease: semver.pre.is_some(),
        published_at: String::new(),
        html_url: format!("{REPO_TAG_BASE}/{tag}"),
        notes: "已通过加速镜像检测到新版本，点击即可在应用内完成 SHA-256 校验并自动更新。".into(),
        asset_url: Some(exe_url),
        asset_name: "glosyn.exe".into(),
        sums_name: Some("SHA256SUMS.txt".into()),
        inline_asset_sha256: Some(sha256.clone()),
        inline_exe_sha256: Some(sha256),
    })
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
    if status.as_u16() == 404 {
        return Ok(None);
    }
    if status.is_success() {
        let json: Value = crate::http_body::read_json(resp)
            .await
            .map_err(|e| format!("解析版本信息失败：{e}"))?;
        let candidate = if include_prerelease {
            json.as_array()
                .ok_or("版本列表格式无效")?
                .iter()
                .filter_map(parse_release_json)
                .max_by(|a, b| parse_semver(&a.version).cmp(&parse_semver(&b.version)))
        } else {
            Some(parse_release_json(&json).ok_or("版本信息格式无效")?)
        };
        let Some(info) = candidate else {
            return Ok(None);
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
    let primary_err = match query_release_api(&client, url, include_prerelease).await {
        Ok(result) => return Ok(result),
        Err(err) => err,
    };

    if let Some((tag, confirmed)) =
        discover_latest_tag_fallback(&client, include_prerelease, mirror_setting, direct_only).await
    {
        if !fallback_has_update(current_version(), &tag, confirmed)? {
            return Ok(None);
        }
        return release_from_official_sums(&client, &tag)
            .await
            .map(Some)
            .map_err(|e| format!("检测到 {tag}，暂时无法验证该版本，请重试。{e}"));
    }

    Err(format!(
        "检查更新失败（{primary_err}）。可在下方切换加速镜像或配置自定义镜像地址后重试。"
    ))
}

async fn download_once(
    client: &reqwest::Client,
    url: &str,
    asset_name: &str,
    source: &str,
    on_progress: &(impl Fn(u64, Option<u64>, &str) + Send + Sync),
) -> Result<Vec<u8>, String> {
    on_progress(0, None, source);
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("连接失败：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let total = resp.content_length();
    if total.is_some_and(|len| len as usize > MAX_ZIP_BYTES) {
        return Err("更新文件体积异常".into());
    }

    let mut payload = Vec::with_capacity(total.unwrap_or(4 * 1024 * 1024) as usize);
    let mut stream = resp.bytes_stream();
    let mut last_emit = Instant::now() - Duration::from_millis(200);
    let mut magic_checked = false;

    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|e| format!("下载中断：{e}"))?;
        if payload.len() + bytes.len() > MAX_ZIP_BYTES {
            return Err("更新文件超过安全大小限制".into());
        }
        payload.extend_from_slice(&bytes);
        if !magic_checked && payload.len() >= 2 {
            magic_checked = true;
            if !expected_payload_magic_ok(asset_name, &payload) {
                return Err("镜像返回了非二进制响应（可能被拦截或限流）".into());
            }
        }
        if last_emit.elapsed() >= Duration::from_millis(60) {
            on_progress(payload.len() as u64, total, source);
            last_emit = Instant::now();
        }
    }
    if payload.len() < 128 * 1024 {
        return Err("下载文件不完整".into());
    }
    on_progress(payload.len() as u64, total, source);
    Ok(payload)
}

/// Keep the verified update payload alive until installation or cancellation.
pub async fn download_and_stage(
    info: &ReleaseInfo,
    mirror: &str,
    on_progress: impl Fn(u64, Option<u64>, &str) + Send + Sync,
) -> Result<StagedUpdate, String> {
    let asset_url = info
        .asset_url
        .as_deref()
        .ok_or_else(|| "该版本未附带 Windows x64 程序，请前往 GitHub 手动下载。".to_owned())?;

    let has_proxy = platform::system_proxy_url().is_some();
    let candidates = download_candidates(asset_url, mirror, has_proxy);
    if candidates.is_empty() {
        return Err("加速镜像地址无效，请在「关于」页检查镜像配置。".into());
    }

    let (asset_hash, exe_hash) = release_hashes(&github_client()?, info).await?;
    let client = build_client(8, 20, 300, false)?;
    let mut last_err = String::new();
    let mut verified_pair: Option<(Vec<u8>, String)> = None;

    for (source, url) in candidates {
        match download_once(&client, &url, &info.asset_name, &source, &on_progress).await {
            Ok(payload) => {
                match verified_hash(&payload, asset_hash.as_deref(), exe_hash.as_deref()) {
                    Ok(expected) => {
                        verified_pair = Some((payload, expected));
                        break;
                    }
                    Err(e) => {
                        last_err = format!("{source}：{e}");
                    }
                }
            }
            Err(e) => {
                last_err = format!("{source}：{e}");
            }
        }
    }

    let Some((payload, expected)) = verified_pair else {
        return Err(format!(
            "所有下载源均失败（{last_err}）。可在下方切换加速镜像或填写自定义镜像地址后重试。"
        ));
    };

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let needs_elevation =
        config::ensure_writable_dir(exe.parent().ok_or("无法定位安装目录")?).is_err();
    let cache = config::data_dir().join("updates");
    fs::create_dir_all(&cache).map_err(|e| e.to_string())?;
    let mut archive = tempfile::NamedTempFile::new_in(cache).map_err(|e| e.to_string())?;
    archive
        .write_all(&payload)
        .and_then(|()| archive.as_file().sync_all())
        .map_err(|e| e.to_string())?;
    Ok(StagedUpdate {
        archive: Arc::new(archive.into_temp_path()),
        exe_hash: expected,
        needs_elevation,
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

pub(crate) fn extract_executable_bytes(payload: &[u8]) -> Result<Vec<u8>, String> {
    if payload.starts_with(b"MZ") {
        Ok(payload.to_vec())
    } else {
        extract_file_from_zip(payload, "glosyn.exe")
    }
}

fn verified_hash(
    payload: &[u8],
    asset_hash: Option<&str>,
    exe_hash: Option<&str>,
) -> Result<String, String> {
    if asset_hash.is_none() && exe_hash.is_none() {
        return Err("发布方未提供独立的 SHA-256 校验值。".into());
    }
    if asset_hash.is_some_and(|hash| !hash.eq_ignore_ascii_case(&sha256_hex(payload))) {
        return Err("更新文件 SHA-256 校验不匹配。".into());
    }
    let bytes = extract_executable_bytes(payload)?;
    let digest = sha256_hex(&bytes);
    if exe_hash.is_some_and(|hash| !hash.eq_ignore_ascii_case(&digest)) {
        return Err("程序 SHA-256 校验不匹配。".into());
    }
    if bytes.len() < 128 * 1024 || !bytes.starts_with(b"MZ") {
        return Err("发布包中的 Windows 程序无效。".into());
    }
    Ok(digest)
}

fn read_archive(path: &Path) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(MAX_ZIP_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("读取暂存更新包失败：{e}"))?;
    if bytes.len() > MAX_ZIP_BYTES {
        return Err("暂存包超过大小上限。".into());
    }
    Ok(bytes)
}

pub fn apply_staged_and_restart(
    staged: &StagedUpdate,
    tag: &str,
    start_hidden: bool,
) -> Result<(), String> {
    let cur_exe = std::env::current_exe().map_err(|e| format!("无法获取当前程序路径：{e}"))?;
    let launch = || {
        let mut cmd = std::process::Command::new(&cur_exe);
        cmd.arg("--wait-pid")
            .arg(std::process::id().to_string())
            .arg("--updated-from")
            .arg(current_version());
        if start_hidden {
            cmd.arg("--hidden");
        }
        cmd.spawn()
            .map(|_| ())
            .map_err(|e| format!("启动新版本失败：{e}"))
    };
    if staged.needs_elevation {
        return handoff::install_elevated(&cur_exe, tag, &staged.archive, launch);
    }
    let bytes = extract_executable_bytes(&read_archive(&staged.archive)?)?;
    install_verified(&cur_exe, &bytes, &staged.exe_hash, launch)
}

fn install_verified(
    current: &Path,
    bytes: &[u8],
    expected: &str,
    launch: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
    let _install_lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
        .open(current.with_extension("exe.update.lock"))
        .map_err(|e| format!("无法锁定安装目录：{e}"))?;
    let mut candidate = tempfile::NamedTempFile::new_in(current.parent().ok_or("缺少安装目录")?)
        .map_err(|e| e.to_string())?;
    let mut digest = Sha256::new();
    candidate
        .write_all(bytes)
        .and_then(|()| candidate.as_file().sync_all())
        .and_then(|()| candidate.rewind())
        .and_then(|()| std::io::copy(&mut candidate, &mut digest))
        .map_err(|e| format!("暂存新版程序失败：{e}"))?;
    if !hex::encode(digest.finalize()).eq_ignore_ascii_case(expected) {
        return Err("安装目录中的程序与发布校验值不符。".into());
    }
    let candidate = candidate.into_temp_path();
    let backup = current.with_extension("exe.old");
    if backup.is_file() {
        let _ = fs::remove_file(&backup);
    }
    use windows::Win32::Storage::FileSystem::{REPLACE_FILE_FLAGS, ReplaceFileW};
    use windows::core::HSTRING;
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
    if let Err(e) = replacement {
        // ReplaceFile can report a partial failure after it has moved the old image to the backup.
        if !current.try_exists().map_err(|e| e.to_string())? && backup.is_file() {
            fs::rename(&backup, current).map_err(|restore| {
                format!("替换失败：{e}；恢复 {} 失败：{restore}", backup.display())
            })?;
        }
        return Err(format!("替换程序失败：{e}"));
    }
    if let Err(error) = launch() {
        fs::rename(&backup, current)
            .map_err(|e| format!("{error}；回滚失败：{e}，旧版保留在 {}", backup.display()))?;
        return Err(error);
    }
    // The replacement removes the backup only after its own initialization succeeds.
    Ok(())
}

pub use handoff::run_install_helper;

/// Clean up leftover `glosyn.exe.old` from a previous self-update on startup.
pub fn cleanup_old_binary() {
    if let Ok(cur) = std::env::current_exe() {
        let old = cur.with_extension("exe.old");
        if old.is_file() {
            let _ = fs::remove_file(&old);
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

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

fn u16_le(buf: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(buf.get(off..off + 2)?.try_into().ok()?))
}

fn u32_le(buf: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(buf.get(off..off + 4)?.try_into().ok()?))
}

/// Safe, zero-unsafe ZIP Central Directory extractor supporting Store (0) and
/// Deflate (8) entries with full IEEE CRC-32 and uncompressed length verification.
pub fn extract_file_from_zip(zip: &[u8], target_basename: &str) -> Result<Vec<u8>, String> {
    if zip.len() < 22 {
        return Err("ZIP 归档格式无效（体积过小）".into());
    }
    let min_eocd = zip.len().saturating_sub(65_557);
    let mut eocd_pos = None;
    for pos in (min_eocd..=zip.len() - 22).rev() {
        if u32_le(zip, pos) == Some(0x0605_4B50) {
            eocd_pos = Some(pos);
            break;
        }
    }
    let eocd = eocd_pos.ok_or_else(|| "ZIP 归档缺少中央目录尾记录".to_owned())?;
    let entry_count = u16_le(zip, eocd + 10).ok_or("ZIP 元数据损坏")? as usize;
    let cd_offset = u32_le(zip, eocd + 16).ok_or("ZIP 中央目录偏移无效")? as usize;

    let needle = target_basename.to_ascii_lowercase();
    let mut cursor = cd_offset;

    for _ in 0..entry_count {
        if u32_le(zip, cursor) != Some(0x0201_4B50) {
            return Err("ZIP 中央目录条目签名无效".into());
        }
        let method = u16_le(zip, cursor + 10).ok_or("ZIP 压缩方式字段损坏")?;
        let expected_crc = u32_le(zip, cursor + 16).ok_or("ZIP CRC 字段损坏")?;
        let comp_size = u32_le(zip, cursor + 20).ok_or("ZIP 压缩大小损坏")? as usize;
        let uncomp_size = u32_le(zip, cursor + 24).ok_or("ZIP 解压大小损坏")? as usize;
        let name_len = u16_le(zip, cursor + 28).ok_or("ZIP 文件名长度损坏")? as usize;
        let extra_len = u16_le(zip, cursor + 30).ok_or("ZIP 扩展字段损坏")? as usize;
        let comment_len = u16_le(zip, cursor + 32).ok_or("ZIP 注释字段损坏")? as usize;
        let local_off = u32_le(zip, cursor + 42).ok_or("ZIP 本地头偏移损坏")? as usize;

        let name_bytes = zip
            .get(cursor + 46..cursor + 46 + name_len)
            .ok_or("ZIP 文件名越界")?;
        let raw_name = String::from_utf8_lossy(name_bytes);
        let base = raw_name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&raw_name)
            .to_ascii_lowercase();

        cursor = cursor
            .checked_add(46 + name_len + extra_len + comment_len)
            .ok_or("ZIP 目录偏移溢出")?;

        if base != needle || raw_name.ends_with('/') || raw_name.ends_with('\\') {
            continue;
        }
        if uncomp_size > MAX_ZIP_BYTES {
            return Err("目标文件解压体积超出安全上限".into());
        }
        if u32_le(zip, local_off) != Some(0x0403_4B50) {
            return Err("ZIP 本地文件头签名无效".into());
        }
        let local_name_len = u16_le(zip, local_off + 26).ok_or("ZIP 本地头损坏")? as usize;
        let local_extra_len = u16_le(zip, local_off + 28).ok_or("ZIP 本地头损坏")? as usize;
        let data_start = local_off
            .checked_add(30 + local_name_len + local_extra_len)
            .ok_or("ZIP 数据偏移溢出")?;
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or("ZIP 压缩数据长度溢出")?;
        let comp_slice = zip.get(data_start..data_end).ok_or("ZIP 压缩数据越界")?;

        let out = match method {
            0 => comp_slice.to_vec(),
            8 => {
                let mut decoder = DeflateDecoder::new(comp_slice).take((uncomp_size as u64) + 1);
                let mut buf = Vec::with_capacity(uncomp_size);
                decoder
                    .read_to_end(&mut buf)
                    .map_err(|e| format!("解压 {target_basename} 失败：{e}"))?;
                buf
            }
            other => return Err(format!("不支持的 ZIP 压缩算法（method={other}）")),
        };

        if out.len() != uncomp_size {
            return Err("ZIP 解压后文件大小与记录不符".into());
        }
        if crc32_ieee(&out) != expected_crc {
            return Err("ZIP 文件 CRC-32 校验失败".into());
        }
        return Ok(out);
    }

    Err(format!("压缩包中未找到 {target_basename}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn malformed_api_response_and_missing_official_hash_are_errors() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/latest", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut headers).await.unwrap() > 0);
            }
            let mut socket = reader.into_inner();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\n<html>")
                .await
                .unwrap();
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        assert!(
            query_release_api(&client, &url, false)
                .await
                .unwrap_err()
                .contains("解析版本信息失败")
        );
        server.await.unwrap();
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
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(payload).unwrap();
        let comp = enc.finish().unwrap();
        let crc = crc32_ieee(payload);
        let name_b = entry_name.as_bytes();

        let mut zip = Vec::new();
        // Local file header
        zip.extend_from_slice(&0x0403_4B50_u32.to_le_bytes());
        zip.extend_from_slice(&20_u16.to_le_bytes());
        zip.extend_from_slice(&0_u16.to_le_bytes());
        zip.extend_from_slice(&8_u16.to_le_bytes()); // Deflate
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
        zip.extend_from_slice(&8_u16.to_le_bytes());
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
    fn extracts_deflated_nested_entry_and_verifies_crc() {
        let entry_name = "Glosyn-v0.1.0-windows-x64/glosyn.exe";
        let original = b"MZ-mock-pe-payload-for-glosyn-self-updater-verification";
        let zip = build_minimal_zip(entry_name, original);
        let extracted = extract_file_from_zip(&zip, "glosyn.exe").unwrap();
        assert_eq!(extracted, original);

        // Corrupting a compressed payload byte (after 30-byte local header + filename) must fail
        let mut corrupted = zip.clone();
        corrupted[30 + entry_name.len() + 2] ^= 0xFF;
        assert!(extract_file_from_zip(&corrupted, "glosyn.exe").is_err());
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
        install_verified(&current, b"new", &expected, || Ok(())).unwrap();
        assert_eq!(fs::read(&current).unwrap(), b"new");
        assert_eq!(fs::read(current.with_extension("exe.old")).unwrap(), b"old");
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
}
