//! Local AnkiConnect (v6) integration for syncing starred vocabulary cards
//! directly into Anki Desktop without leaving the user's machine.

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::AnkiSettings;
use crate::history::HistoryEntry;

const ANKI_CONNECT_VERSION: u32 = 6;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnkiSyncSummary {
    pub added: usize,
    pub skipped: usize,
    pub updated: usize,
    pub unconfirmed: usize,
    pub total: usize,
}

impl AnkiSyncSummary {
    pub fn status_message(&self) -> String {
        let counts = format!(
            "Anki 处理 {} 张卡片（新增 {} 张，重复 {} 张，更新 {} 张）",
            self.total, self.added, self.skipped, self.updated
        );
        if self.unconfirmed > 0 {
            format!(
                "未确认 {} 张，请先在 Anki 核对。\n{counts}",
                self.unconfirmed
            )
        } else {
            format!("{counts} · 未确认 0 张")
        }
    }
}

/// An explicit user-selected Anki note. Updates are never inferred from a
/// search result; the caller must pass the exact note chosen by the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnkiUpdateTarget {
    pub note_id: i64,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnkiConnectionInfo {
    pub endpoint: String,
    pub model: String,
    pub field_names: Vec<String>,
    pub version: u64,
    pub decks: Vec<String>,
    pub models: Vec<String>,
    pub summary: String,
}

fn client() -> Result<reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                // Never follow HTTP redirects so a loopback responder cannot
                // bounce local vocabulary payloads to an external host.
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(3))
                .timeout(REQUEST_TIMEOUT)
                .build()
                .map_err(|error| format!("初始化 AnkiConnect 客户端失败：{error}"))
        })
        .clone()
}

pub fn validate_endpoint(raw: &str) -> Result<reqwest::Url, String> {
    let trimmed = raw.trim();
    let effective = if trimmed.is_empty() {
        crate::config::DEFAULT_ANKI_ENDPOINT
    } else {
        trimmed
    };
    let url = reqwest::Url::parse(effective)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
        .ok_or_else(|| "请填写有效的 AnkiConnect 地址（如 http://127.0.0.1:8765）。".to_owned())?;
    let loopback = url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if !loopback {
        return Err(
            "为保障本地隐私，AnkiConnect 仅允许连接本机地址（127.0.0.1 / localhost）。".into(),
        );
    }
    Ok(url)
}

async fn invoke(url: &reqwest::Url, action: &str, params: Value) -> Result<Value, String> {
    let body = json!({
        "action": action,
        "version": ANKI_CONNECT_VERSION,
        "params": params,
    });
    let response = client()?
        .post(url.clone())
        .json(&body)
        .send()
        .await
        .map_err(|error| {
            if error.is_connect() || error.is_timeout() {
                "无法连接 AnkiConnect，请确认已打开 Anki 桌面版并安装 AnkiConnect 插件（2055492159）。"
                    .to_owned()
            } else {
                format!("AnkiConnect 请求失败：{error}")
            }
        })?;
    if response.status().is_redirection() {
        return Err("AnkiConnect 返回了重定向响应，为保障本地隐私已拦截该请求。".to_owned());
    }
    if !response.status().is_success() {
        return Err(format!(
            "AnkiConnect 返回异常状态：HTTP {}",
            response.status()
        ));
    }
    let payload: Value = crate::http_body::read_json(response)
        .await
        .map_err(|error| format!("AnkiConnect 响应解析失败：{error}"))?;
    if let Some(error) = payload.get("error").and_then(Value::as_str) {
        return Err(format!("AnkiConnect 错误：{error}"));
    }
    Ok(payload.get("result").cloned().unwrap_or(Value::Null))
}

fn parse_string_list(value: Value, label: &str) -> Result<Vec<String>, String> {
    let items = value
        .as_array()
        .ok_or_else(|| format!("AnkiConnect 返回的{label}格式异常。"))?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let text = item
            .as_str()
            .ok_or_else(|| format!("AnkiConnect 返回的{label}包含非文本项。"))?;
        out.push(text.to_owned());
    }
    Ok(out)
}

async fn model_fields(url: &reqwest::Url, model: &str) -> Result<Vec<String>, String> {
    let raw = invoke(url, "modelFieldNames", json!({ "modelName": model })).await?;
    let fields = parse_string_list(raw, "模板字段")?;
    if fields.is_empty() || fields.iter().any(|field| field.trim().is_empty()) {
        return Err(format!("卡片模板「{model}」缺少有效字段。"));
    }
    validate_note_field_names(&fields)?;
    Ok(fields)
}

pub async fn test_connection(endpoint: &str, model: &str) -> Result<AnkiConnectionInfo, String> {
    let url = validate_endpoint(endpoint)?;
    let version = invoke(&url, "version", json!({}))
        .await?
        .as_u64()
        .ok_or_else(|| "AnkiConnect 未返回有效版本号。".to_owned())?;
    let decks_raw = invoke(&url, "deckNames", json!({})).await?;
    let decks = parse_string_list(decks_raw, "牌组列表")?;
    let models_raw = invoke(&url, "modelNames", json!({})).await?;
    let models = parse_string_list(models_raw, "模板列表")?;
    let mut summary = format!(
        "已连接 AnkiConnect v{version}（检测到 {} 个牌组 / {} 个模板）",
        decks.len(),
        models.len()
    );
    let field_names = if models.iter().any(|name| name == model) {
        model_fields(&url, model).await?
    } else {
        summary.push_str("，未找到当前模板，请选择模板后重新测试。");
        Vec::new()
    };
    Ok(AnkiConnectionInfo {
        endpoint: endpoint.to_owned(),
        model: model.to_owned(),
        field_names,
        version,
        decks,
        models,
        summary,
    })
}

fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\n' => out.push_str("<br>"),
            '\r' => {}
            other => out.push(other),
        }
    }
    out
}

fn is_phonetic_field(lower: &str) -> bool {
    lower.contains("phonetic")
        || lower.contains("ipa")
        || lower.contains("pronunciation")
        || lower.contains("音标")
}

fn is_context_field(lower: &str) -> bool {
    lower.contains("context")
        || lower.contains("example")
        || lower.contains("sentence")
        || lower.contains("语境")
        || lower.contains("例句")
}

fn is_front_field(lower: &str) -> bool {
    lower.contains("front")
        || lower.contains("word")
        || lower.contains("term")
        || lower.contains("expression")
        || lower.contains("正面")
        || lower.contains("单词")
        || lower.contains("词汇")
}

fn is_meaning_field(lower: &str) -> bool {
    matches!(
        lower,
        "back" | "meaning" | "translation" | "gloss" | "definition" | "def" | "背面"
    ) || lower.ends_with(" definition")
        || lower.ends_with(" translation")
        || lower.ends_with(" meaning")
        || lower.ends_with(" gloss")
        || lower.ends_with("释义")
        || lower.ends_with("译文")
        || lower.ends_with("翻译")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NoteField {
    Front,
    Meaning,
    Phonetic,
    Context,
    Combined,
    Unused,
}

fn field_roles(names: &[String]) -> Vec<NoteField> {
    use NoteField::*;
    let lower: Vec<_> = names
        .iter()
        .map(|name| name.trim().to_ascii_lowercase())
        .collect();
    if let [first, second] = lower.as_slice() {
        if is_meaning_field(first)
            && !is_front_field(first)
            && is_front_field(second)
            && !is_meaning_field(second)
        {
            return vec![Meaning, Front];
        }
        return vec![Front, Meaning];
    }
    if names.len() == 1 {
        return vec![Combined];
    }
    let mut roles = vec![Unused; names.len()];
    for (index, name) in lower.iter().enumerate() {
        let role = if is_phonetic_field(name) {
            Phonetic
        } else if is_context_field(name) {
            Context
        } else if is_meaning_field(name) {
            Meaning
        } else if is_front_field(name) || index == 0 {
            Front
        } else {
            continue;
        };
        if !roles.contains(&role) {
            roles[index] = role;
        }
    }
    if !roles.contains(&Meaning)
        && let Some(index) = roles
            .iter()
            .enumerate()
            .position(|(index, role)| {
                *role == Unused
                    && !is_phonetic_field(&lower[index])
                    && !is_front_field(&lower[index])
                    && !is_context_field(&lower[index])
            })
            .or_else(|| roles.iter().position(|role| *role == Context))
    {
        roles[index] = Meaning;
    }
    roles
}

fn build_note_fields(
    field_names: &[String],
    entry: &HistoryEntry,
    include_context: bool,
) -> BTreeMap<String, String> {
    let roles = field_roles(field_names);
    let mut word = escape_html(entry.source.trim());
    let phonetic = escape_html(entry.phonetic.trim());
    let mut meaning = escape_html(entry.translation.trim());
    let context = if include_context {
        escape_html(entry.context_sentence.trim())
    } else {
        String::new()
    };
    if !phonetic.is_empty() && !roles.contains(&NoteField::Phonetic) {
        word.push_str(&format!("<br><small>/{phonetic}/</small>"));
    }
    if !context.is_empty() && !roles.contains(&NoteField::Context) {
        meaning.push_str(&format!("<br><br><blockquote>{context}</blockquote>"));
    }
    field_names
        .iter()
        .zip(roles)
        .map(|(name, role)| {
            let value = match role {
                NoteField::Front => word.clone(),
                NoteField::Meaning => meaning.clone(),
                NoteField::Phonetic => phonetic.clone(),
                NoteField::Context => context.clone(),
                NoteField::Combined => format!("{word}<hr>{meaning}"),
                NoteField::Unused => String::new(),
            };
            (name.clone(), value)
        })
        .collect()
}

fn validate_note_field_names(field_names: &[String]) -> Result<(), String> {
    if field_names.is_empty()
        || field_names
            .iter()
            .enumerate()
            .any(|(index, name)| name.trim().is_empty() || field_names[..index].contains(name))
    {
        return Err("Anki 卡片模板含空白或重复字段。".into());
    }
    let roles = field_roles(field_names);
    if !roles.contains(&NoteField::Front) && !roles.contains(&NoteField::Combined) {
        return Err("Anki 卡片模板缺少安全的词头字段，无法保留原文。".into());
    }
    if !roles.contains(&NoteField::Meaning) && !roles.contains(&NoteField::Combined) {
        return Err("Anki 卡片模板缺少安全的释义字段，无法保留译文。".into());
    }
    Ok(())
}

fn preview_field_names(model: &str) -> Vec<String> {
    let lower = model.trim().to_ascii_lowercase();
    if lower.contains("cloze") {
        vec!["Text".into(), "Back Extra".into()]
    } else {
        vec!["Front".into(), "Back".into()]
    }
}

fn preview_plain(value: &str) -> String {
    value
        .replace("<br><br>", "\n")
        .replace("<br>", "\n")
        .replace("<small>", "")
        .replace("</small>", "")
        .replace("<blockquote>", "")
        .replace("</blockquote>", "")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

pub fn preview_field_mapping(
    model: &str,
    verified_fields: Option<&[String]>,
    entry: &HistoryEntry,
    include_context: bool,
) -> Vec<(String, String)> {
    let field_names =
        verified_fields.map_or_else(|| preview_field_names(model), <[String]>::to_vec);
    let planned = build_note_fields(&field_names, entry, include_context);
    field_names
        .into_iter()
        .filter_map(|name| planned.get(&name).map(|value| (name, preview_plain(value))))
        .collect()
}

fn front_matches_source(value: &str, source: &str) -> bool {
    let value = value.trim();
    let front = value
        .strip_suffix("/</small>")
        .and_then(|html| html.rsplit_once("<br><small>/"))
        .filter(|(_, phonetic)| !phonetic.is_empty() && !phonetic.contains(['<', '>']))
        .map_or(value, |(word, _)| word);
    front == escape_html(source.trim())
}

const BINDING_PREFIX: &str = "glosyn-v1-";

pub(crate) fn note_binding(entry: &HistoryEntry, names: &[String]) -> String {
    use sha2::{Digest, Sha256};
    let identity = serde_json::to_vec(&(
        entry.source.trim(),
        entry.source_lang.trim(),
        entry.target_lang.trim(),
        names,
    ))
    .expect("serializing strings");
    format!("{BINDING_PREFIX}{}", hex::encode(Sha256::digest(identity)))
}

fn matches_binding(note: &Value, binding: &str) -> bool {
    let Some(tags) = note["tags"].as_array() else {
        return false;
    };
    let mut bindings = tags
        .iter()
        .filter_map(Value::as_str)
        .filter(|tag| tag.to_ascii_lowercase().starts_with(BINDING_PREFIX));
    bindings.next() == Some(binding) && bindings.next().is_none()
}

/// Ownership marker written on every note created by Glosyn. Updates require
/// this tag so hand-made user notes are never matched by word alone.
pub const GLOSYN_NOTE_TAG: &str = "glosyn";

/// Effective custom tags plus the mandatory ownership marker, deduplicated.
pub fn effective_tags(raw: &str) -> Vec<String> {
    parse_tags(raw)
}

fn parse_tags(raw: &str) -> Vec<String> {
    let mut tags: Vec<String> = raw
        .split([',', ';', '，', '；', ' '])
        .map(str::trim)
        .filter(|tag| !tag.is_empty() && !tag.to_ascii_lowercase().starts_with(BINDING_PREFIX))
        .map(str::to_owned)
        .collect();
    if !tags
        .iter()
        .any(|tag| tag.eq_ignore_ascii_case(GLOSYN_NOTE_TAG))
    {
        tags.push(GLOSYN_NOTE_TAG.to_owned());
    }
    tags
}

fn note_is_glosyn_owned(note: &Value) -> bool {
    note.get("tags")
        .and_then(Value::as_array)
        .is_some_and(|tags| {
            tags.iter().any(|tag| {
                tag.as_str()
                    .is_some_and(|tag| tag.eq_ignore_ascii_case(GLOSYN_NOTE_TAG))
            })
        })
}

fn write_endpoint(cfg: &AnkiSettings) -> Result<reqwest::Url, String> {
    if !cfg.enabled {
        return Err("请先在设置中开启本地 Anki。".into());
    }
    validate_endpoint(cfg.effective_endpoint())
}

async fn sync_selected(
    cfg: &AnkiSettings,
    selected: &[&HistoryEntry],
    include_context: bool,
) -> Result<AnkiSyncSummary, String> {
    if selected.is_empty() {
        return Err("暂无可同步的词条。".into());
    }
    if selected
        .iter()
        .any(|entry| entry.source_lang.trim().is_empty() || entry.target_lang.trim().is_empty())
    {
        return Err("词条缺少语言标识，已取消制卡。".into());
    }
    let url = write_endpoint(cfg)?;
    let deck = cfg.effective_deck();
    let model = cfg.effective_model();
    let custom_tags = effective_tags(&cfg.tags);

    let _ = invoke(&url, "createDeck", json!({ "deck": deck })).await?;
    let field_names = model_fields(&url, model).await?;

    let notes: Vec<Value> = selected
        .iter()
        .map(|entry| {
            let fields = build_note_fields(&field_names, entry, include_context);
            let mut tags = custom_tags.clone();
            tags.push(note_binding(entry, &field_names));
            json!({
                "deckName": deck,
                "modelName": model,
                "fields": fields,
                "options": {
                    "allowDuplicate": false,
                    "duplicateScope": "deck",
                },
                "tags": tags,
            })
        })
        .collect();

    let can_add_raw = invoke(&url, "canAddNotes", json!({ "notes": &notes })).await?;
    let can_add_items = can_add_raw
        .as_array()
        .ok_or_else(|| "AnkiConnect 返回的查重结果格式异常。".to_owned())?;
    if can_add_items.len() != notes.len() {
        return Err(format!(
            "AnkiConnect 查重结果数量异常（期望 {} 条，实际 {} 条）。",
            notes.len(),
            can_add_items.len()
        ));
    }
    let mut can_add = Vec::with_capacity(notes.len());
    for item in can_add_items {
        let ok = item
            .as_bool()
            .ok_or_else(|| "AnkiConnect 查重结果包含非布尔值。".to_owned())?;
        can_add.push(ok);
    }

    let to_add: Vec<Value> = notes
        .into_iter()
        .zip(can_add)
        .filter_map(|(note, ok)| ok.then_some(note))
        .collect();
    let total = selected.len();
    if to_add.is_empty() {
        return Ok(AnkiSyncSummary {
            added: 0,
            skipped: total,
            updated: 0,
            unconfirmed: 0,
            total,
        });
    }

    let add_raw = invoke(&url, "addNotes", json!({ "notes": &to_add })).await?;
    let results = add_raw
        .as_array()
        .ok_or_else(|| "AnkiConnect 返回的制卡结果格式异常。".to_owned())?;
    if results.len() != to_add.len() {
        return Err(format!(
            "AnkiConnect 制卡结果数量异常（期望 {} 条，实际 {} 条）。",
            to_add.len(),
            results.len()
        ));
    }
    let mut added = 0usize;
    let mut unconfirmed = 0usize;
    for item in results {
        if item.is_null() {
            unconfirmed += 1;
            continue;
        }
        if item.as_i64().is_some_and(|id| id > 0) {
            added += 1;
        } else {
            return Err("AnkiConnect 制卡结果包含无效卡片 ID。".to_owned());
        }
    }
    Ok(AnkiSyncSummary {
        added,
        skipped: total.saturating_sub(to_add.len()),
        updated: 0,
        unconfirmed,
        total,
    })
}

pub async fn sync_entries<'entry>(
    cfg: &AnkiSettings,
    entries: impl IntoIterator<Item = &'entry HistoryEntry>,
    include_context: bool,
) -> Result<AnkiSyncSummary, String> {
    let starred: Vec<&HistoryEntry> = entries
        .into_iter()
        .filter(|entry| {
            entry.starred && !entry.source.trim().is_empty() && !entry.translation.trim().is_empty()
        })
        .collect();
    if starred.is_empty() {
        return Err("生词本暂无可同步的收藏词条。".into());
    }
    sync_selected(cfg, &starred, include_context).await
}

pub async fn sync_single_entry(
    cfg: &AnkiSettings,
    entry: &HistoryEntry,
    include_context: bool,
) -> Result<AnkiSyncSummary, String> {
    if entry.source.trim().is_empty() || entry.translation.trim().is_empty() {
        return Err("该词条缺少原文或译文，无法制卡。".into());
    }
    sync_selected(cfg, &[entry], include_context).await
}

fn extract_note_fields(note: &Value) -> Result<Vec<(String, String)>, String> {
    let fields = note
        .get("fields")
        .and_then(Value::as_object)
        .ok_or_else(|| "AnkiConnect 返回的卡片字段格式异常。".to_owned())?;
    let mut entries: Vec<(usize, String, String)> = Vec::with_capacity(fields.len());
    for (name, value) in fields {
        let order = value
            .get("order")
            .and_then(Value::as_u64)
            .and_then(|order| usize::try_from(order).ok())
            .ok_or("无法确认 Anki 模板字段顺序，已取消更新。")?;
        let text = value
            .get("value")
            .and_then(Value::as_str)
            .ok_or_else(|| "AnkiConnect 返回的卡片字段内容异常。".to_owned())?;
        entries.push((order, name.clone(), text.to_owned()));
    }
    entries.sort_by_key(|(order, _, _)| *order);
    if entries
        .iter()
        .enumerate()
        .any(|(index, (order, _, _))| *order != index)
    {
        return Err("Anki 模板字段顺序不连续或重复，已取消更新。".into());
    }
    Ok(entries
        .into_iter()
        .map(|(_, name, value)| (name, value))
        .collect())
}

fn anki_query_escape(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Explicit per-entry update from the vocabulary list: only proceeds when the
/// Anki query yields exactly one candidate, then runs the same strict target
/// verification as `update_entry`. Never called by default sync/add.
pub async fn update_single_entry(
    cfg: &AnkiSettings,
    entry: &HistoryEntry,
    include_context: bool,
) -> Result<AnkiSyncSummary, String> {
    let source = entry.source.trim();
    if source.is_empty() || entry.translation.trim().is_empty() {
        return Err("该词条缺少原文或译文，无法更新。".into());
    }
    let url = write_endpoint(cfg)?;
    let query = format!(
        "deck:\"{}\" note:\"{}\" tag:{} \"{}\"",
        anki_query_escape(cfg.effective_deck()),
        anki_query_escape(cfg.effective_model()),
        GLOSYN_NOTE_TAG,
        anki_query_escape(source)
    );
    let found = invoke(&url, "findNotes", json!({ "query": query })).await?;
    let notes = found
        .as_array()
        .ok_or_else(|| "AnkiConnect 返回的查重结果格式异常。".to_owned())?;
    if notes.is_empty() {
        return Err("未找到可更新的 Anki 卡片，已取消更新（不会自动新建）。".into());
    }
    if notes.len() != 1 {
        return Err(format!(
            "找到 {} 张可能匹配的 Anki 卡片，无法唯一确认目标，已取消更新。",
            notes.len()
        ));
    }
    let note_id = notes[0]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| "AnkiConnect 返回的卡片 ID 无效，已取消更新。".to_owned())?;
    let target = AnkiUpdateTarget {
        note_id,
        source: source.to_owned(),
    };
    update_entry(cfg, entry, include_context, &target).await
}

/// Update one explicitly selected note after confirming its model, deck and
/// front word match the local entry. Never called by the default add/sync path.
pub async fn update_entry(
    cfg: &AnkiSettings,
    entry: &HistoryEntry,
    include_context: bool,
    target: &AnkiUpdateTarget,
) -> Result<AnkiSyncSummary, String> {
    let url = write_endpoint(cfg)?;
    update_entry_at(&url, cfg, entry, include_context, target).await
}

fn unique_note(info: &Value, note_id: i64) -> Option<&Value> {
    let [note] = info.as_array()?.as_slice() else {
        return None;
    };
    (note["noteId"].as_i64() == Some(note_id)).then_some(note)
}

fn updated_fields(
    existing: &[(String, String)],
    entry: &HistoryEntry,
    include_context: bool,
) -> Result<BTreeMap<String, String>, String> {
    let names: Vec<_> = existing.iter().map(|(name, _)| name.clone()).collect();
    let roles = field_roles(&names);
    let front = roles
        .iter()
        .position(|role| *role == NoteField::Front)
        .ok_or("无法确认所选 Anki 卡片的词头字段。")?;
    if !front_matches_source(&existing[front].1, &entry.source) {
        return Err("所选 Anki 卡片的词头与当前词条不一致，已取消更新。".into());
    }
    let meaning = roles
        .iter()
        .position(|role| *role == NoteField::Meaning)
        .ok_or("无法确认模板中的释义字段，已取消更新。")?;
    let lower: Vec<_> = names
        .iter()
        .map(|name| name.trim().to_ascii_lowercase())
        .collect();
    if !is_front_field(&lower[front])
        || lower.iter().filter(|field| is_front_field(field)).count() != 1
        || !is_meaning_field(&lower[meaning])
        || lower.iter().filter(|field| is_meaning_field(field)).count() != 1
        || lower.iter().filter(|field| is_context_field(field)).count() > 1
        || lower
            .iter()
            .filter(|field| is_phonetic_field(field))
            .count()
            > 1
    {
        return Err("模板字段用途不明确，已取消更新。".into());
    }
    let mut fields = build_note_fields(&names, entry, include_context);
    for (index, (name, previous)) in existing.iter().enumerate() {
        match roles[index] {
            NoteField::Meaning => {
                if (!include_context || entry.context_sentence.trim().is_empty())
                    && let Some(start) = previous.find("<br><br><blockquote>")
                {
                    fields
                        .get_mut(name)
                        .ok_or("缺少 Anki 释义字段。")?
                        .push_str(&previous[start..]);
                }
            }
            NoteField::Context
                if previous.trim().is_empty()
                    && !fields[name].is_empty()
                    && matches!(
                        lower[index].as_str(),
                        "context" | "example" | "sentence" | "语境" | "例句"
                    ) => {}
            NoteField::Phonetic
                if previous.trim().is_empty()
                    && !fields[name].is_empty()
                    && matches!(
                        lower[index].as_str(),
                        "phonetic" | "ipa" | "pronunciation" | "音标"
                    ) => {}
            _ => {
                fields.remove(name);
            }
        }
    }
    Ok(fields)
}

async fn update_entry_at(
    url: &reqwest::Url,
    cfg: &AnkiSettings,
    entry: &HistoryEntry,
    include_context: bool,
    target: &AnkiUpdateTarget,
) -> Result<AnkiSyncSummary, String> {
    if target.note_id <= 0 {
        return Err("未明确选择要更新的 Anki 卡片。".into());
    }
    let source = entry.source.trim();
    let translation = entry.translation.trim();
    if source.is_empty() || translation.is_empty() {
        return Err("该词条缺少原文或译文，无法更新。".into());
    }
    if target.source.trim() != source {
        return Err("所选 Anki 卡片与当前词条不一致，已取消更新。".into());
    }
    let deck = cfg.effective_deck();
    let model = cfg.effective_model();

    let info = invoke(url, "notesInfo", json!({ "notes": [target.note_id] })).await?;
    let note = unique_note(&info, target.note_id)
        .ok_or_else(|| "所选 Anki 卡片 ID 无法唯一确认，已取消更新。".to_owned())?;
    if !note_is_glosyn_owned(note) {
        return Err("所选 Anki 卡片不是由 Glosyn 创建，已取消更新。".into());
    }
    if note.get("modelName").and_then(Value::as_str) != Some(model) {
        return Err("所选 Anki 卡片的模板与当前设置不一致，已取消更新。".into());
    }
    let existing_fields = extract_note_fields(note)?;
    let field_names: Vec<String> = existing_fields
        .iter()
        .map(|(name, _)| name.clone())
        .collect();
    validate_note_field_names(&field_names)?;
    let binding = note_binding(entry, &field_names);
    if entry.source_lang.trim().is_empty()
        || entry.target_lang.trim().is_empty()
        || !matches_binding(note, &binding)
    {
        return Err("词头、语言或字段标识不匹配，未更新。请在 Anki 中核对旧卡或模板。".into());
    }
    let planned = updated_fields(&existing_fields, entry, include_context)?;
    let cards = note
        .get("cards")
        .and_then(Value::as_array)
        .filter(|cards| {
            !cards.is_empty() && cards.iter().all(|id| id.as_i64().is_some_and(|id| id > 0))
        })
        .ok_or_else(|| "所选 Anki 卡片未关联有效卡片，已取消更新。".to_owned())?;
    let cards_info = invoke(url, "cardsInfo", json!({ "cards": cards })).await?;
    let card_items = cards_info
        .as_array()
        .filter(|items| items.len() == cards.len())
        .ok_or_else(|| "无法确认所选 Anki 卡片所在牌组，已取消更新。".to_owned())?;
    if card_items.iter().zip(cards).any(|(card, id)| {
        card["deckName"].as_str() != Some(deck)
            || card["note"].as_i64() != Some(target.note_id)
            || card["cardId"] != *id
    }) {
        return Err("所选 Anki 卡片不在当前牌组，已取消更新。".into());
    }

    invoke(
        url,
        "updateNoteFields",
        json!({ "note": { "id": target.note_id, "fields": planned } }),
    )
    .await?;

    let verified = invoke(url, "notesInfo", json!({ "notes": [target.note_id] })).await?;
    let confirmed = unique_note(&verified, target.note_id).is_some_and(|reread| {
        reread["modelName"].as_str() == Some(model)
            && note_is_glosyn_owned(reread)
            && matches_binding(reread, &binding)
            && reread["fields"]
                .as_object()
                .is_some_and(|fields| fields.len() == existing_fields.len())
            && existing_fields
                .iter()
                .enumerate()
                .all(|(order, (name, previous))| {
                    let expected = planned.get(name).unwrap_or(previous);
                    reread["fields"][name]["order"].as_u64() == Some(order as u64)
                        && reread["fields"][name]["value"].as_str() == Some(expected.as_str())
                })
    });
    Ok(AnkiSyncSummary {
        added: 0,
        skipped: 0,
        updated: usize::from(confirmed),
        unconfirmed: usize::from(!confirmed),
        total: 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn basic_binding() -> String {
        note_binding(
            &HistoryEntry {
                source: "alpha".into(),
                ..Default::default()
            },
            &["Front".into(), "Back".into()],
        )
    }

    async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Value {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let header_end;
        loop {
            let n = stream.read(&mut buf).await.unwrap();
            raw.extend_from_slice(&buf[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
        }
        let headers = String::from_utf8_lossy(&raw[..header_end]);
        let content_len: usize = headers
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while raw.len() < header_end + content_len {
            let n = stream.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
        }
        serde_json::from_slice(&raw[header_end..]).unwrap()
    }

    async fn write_json_response(stream: &mut tokio::net::TcpStream, result: Value) {
        let resp_body = serde_json::to_string(&json!({ "result": result, "error": null })).unwrap();
        let http = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            resp_body.len(),
            resp_body
        );
        stream.write_all(http.as_bytes()).await.unwrap();
    }

    #[test]
    fn rejects_non_loopback_endpoints_for_privacy() {
        assert!(validate_endpoint("").is_ok());
        assert!(validate_endpoint("http://127.0.0.1:8765").is_ok());
        assert!(validate_endpoint("http://localhost:8765").is_ok());
        assert!(validate_endpoint("http://[::1]:8765").is_ok());
        assert!(validate_endpoint("http://example.com:8765").is_err());
        assert!(validate_endpoint("not a url").is_err());
    }

    #[test]
    fn verifies_entire_escaped_anki_front_and_only_ignores_the_phonetic_suffix() {
        let source = "Alpha & Beta\n<gamma>";
        let escaped = "Alpha &amp; Beta<br>&lt;gamma&gt;";
        assert!(front_matches_source(escaped, source));
        assert!(front_matches_source(
            &format!("{escaped}<br><small>/æl.fə/</small>"),
            source
        ));
        assert!(!front_matches_source(escaped, "Alpha & Beta"));
        assert!(!front_matches_source(
            "alpha<br><small>/one<br>two/</small>",
            "alpha"
        ));
    }

    #[test]
    fn formats_basic_and_multifield_notes_with_escaped_html() {
        let entry = HistoryEntry {
            source: "ephemeral <x>".into(),
            phonetic: "ɪˈfemərəl".into(),
            translation: "短暂的 & 瞬息的".into(),
            context_sentence: "Beauty is ephemeral.".into(),
            starred: true,
            ..Default::default()
        };
        let basic = build_note_fields(&["Front".into(), "Back".into()], &entry, true);
        assert!(basic["Front"].contains("ephemeral &lt;x&gt;"));
        assert!(basic["Front"].contains("/ɪˈfemərəl/"));
        assert!(basic["Back"].contains("短暂的 &amp; 瞬息的"));
        assert!(basic["Back"].contains("<blockquote>Beauty is ephemeral.</blockquote>"));

        let no_ctx = build_note_fields(&["Front".into(), "Back".into()], &entry, false);
        assert!(!no_ctx["Back"].contains("Beauty is ephemeral."));

        let reversed_basic = build_note_fields(&["Back".into(), "Front".into()], &entry, true);
        assert!(reversed_basic["Front"].contains("ephemeral &lt;x&gt;"));
        assert!(reversed_basic["Back"].contains("短暂的 &amp; 瞬息的"));

        let conflicting_basic = build_note_fields(&["Word".into(), "Example".into()], &entry, true);
        assert!(conflicting_basic["Word"].contains("ephemeral &lt;x&gt;"));
        assert!(conflicting_basic["Example"].contains("短暂的 &amp; 瞬息的"));
        assert!(conflicting_basic["Example"].contains("Beauty is ephemeral."));

        let ambiguous_basic =
            build_note_fields(&["Back".into(), "Word Definition".into()], &entry, true);
        assert!(ambiguous_basic["Back"].contains("ephemeral &lt;x&gt;"));
        assert!(ambiguous_basic["Word Definition"].contains("短暂的 &amp; 瞬息的"));

        // Word / IPA / Gloss / Example must keep IPA intact and assign meaning to Gloss.
        let gloss_schema = build_note_fields(
            &[
                "Word".into(),
                "IPA".into(),
                "Gloss".into(),
                "Example".into(),
            ],
            &entry,
            true,
        );
        assert_eq!(gloss_schema["Word"], "ephemeral &lt;x&gt;");
        assert_eq!(gloss_schema["IPA"], "ɪˈfemərəl");
        assert_eq!(gloss_schema["Gloss"], "短暂的 &amp; 瞬息的");
        assert_eq!(gloss_schema["Example"], "Beauty is ephemeral.");

        let three_field_schema = build_note_fields(
            &["Word".into(), "IPA".into(), "Example".into()],
            &entry,
            true,
        );
        assert_eq!(three_field_schema["Word"], "ephemeral &lt;x&gt;");
        assert_eq!(three_field_schema["IPA"], "ɪˈfemərəl");
        assert!(three_field_schema["Example"].contains("短暂的 &amp; 瞬息的"));
        assert!(three_field_schema["Example"].contains("Beauty is ephemeral."));

        // Unknown 3rd field name must still fall back to unassigned slot, never overwriting IPA.
        let custom_schema = build_note_fields(
            &[
                "Word".into(),
                "IPA".into(),
                "Notes".into(),
                "Example".into(),
            ],
            &entry,
            true,
        );
        assert_eq!(custom_schema["Word"], "ephemeral &lt;x&gt;");
        assert_eq!(custom_schema["IPA"], "ɪˈfemərəl");
        assert_eq!(custom_schema["Notes"], "短暂的 &amp; 瞬息的");
        assert_eq!(custom_schema["Example"], "Beauty is ephemeral.");

        // Meaning/Definition in the first slot must keep the translation, with the word in Word.
        let meaning_first = build_note_fields(
            &["Meaning".into(), "Word".into(), "Example".into()],
            &entry,
            true,
        );
        assert_eq!(meaning_first["Meaning"], "短暂的 &amp; 瞬息的");
        assert!(meaning_first["Word"].contains("ephemeral &lt;x&gt;"));
        assert!(!meaning_first["Word"].contains("短暂的"));
        assert_eq!(meaning_first["Example"], "Beauty is ephemeral.");

        let definition_first = build_note_fields(
            &[
                "Definition".into(),
                "Word".into(),
                "IPA".into(),
                "Example".into(),
            ],
            &entry,
            true,
        );
        assert_eq!(definition_first["Definition"], "短暂的 &amp; 瞬息的");
        assert_eq!(definition_first["Word"], "ephemeral &lt;x&gt;");
        assert_eq!(definition_first["IPA"], "ɪˈfemərəl");
        assert_eq!(definition_first["Example"], "Beauty is ephemeral.");

        // A schema without a front field must never overwrite phonetics or the meaning slot.
        let no_front = build_note_fields(
            &["Meaning".into(), "IPA".into(), "Example".into()],
            &entry,
            true,
        );
        assert_eq!(no_front["Meaning"], "短暂的 &amp; 瞬息的");
        assert_eq!(no_front["IPA"], "ɪˈfemərəl");
        assert_eq!(no_front["Example"], "Beauty is ephemeral.");

        let no_front_phonetic_first = build_note_fields(
            &["IPA".into(), "Context".into(), "Meaning".into()],
            &entry,
            true,
        );
        assert_eq!(no_front_phonetic_first["IPA"], "ɪˈfemərəl");
        assert_eq!(no_front_phonetic_first["Context"], "Beauty is ephemeral.");
        assert_eq!(no_front_phonetic_first["Meaning"], "短暂的 &amp; 瞬息的");
    }

    #[test]
    fn preview_field_mapping_is_plain_text_and_model_aware() {
        let entry = HistoryEntry {
            source: "ephemeral <x>".into(),
            phonetic: "ɪˈfemərəl".into(),
            translation: "短暂的 & 瞬息的".into(),
            context_sentence: "Beauty is ephemeral.".into(),
            starred: true,
            ..Default::default()
        };
        let basic = preview_field_mapping("Basic", None, &entry, false);
        assert_eq!(basic.len(), 2);
        assert_eq!(basic[0].0, "Front");
        assert_eq!(basic[1].0, "Back");
        assert!(
            basic[0].1.contains("ephemeral <x>"),
            "front: {:?}",
            basic[0]
        );
        assert!(basic[0].1.contains("/ɪˈfemərəl/"));
        assert!(basic[1].1.contains("短暂的 & 瞬息的"));
        assert!(!basic[1].1.contains("Beauty is ephemeral."));
        assert!(basic.iter().all(|(_, value)| {
            !value.contains("&lt;") && !value.contains("&amp;") && !value.contains("<small>")
        }));
        let with_context = preview_field_mapping("Basic", None, &entry, true);
        assert!(with_context[1].1.contains("Beauty is ephemeral."));

        let cloze = preview_field_mapping("Cloze", None, &entry, true);
        assert_eq!(cloze.len(), 2);
        assert_eq!(cloze[0].0, "Text");
        assert_eq!(cloze[1].0, "Back Extra");
        assert!(cloze[0].1.contains("ephemeral <x>"));
        assert!(cloze[1].1.contains("短暂的 & 瞬息的"));
    }

    #[test]
    fn update_requires_a_unique_id_and_keeps_existing_context_without_new_input() {
        let note = json!({"noteId": 42});
        assert!(unique_note(&json!([note, note]), 42).is_none());
        assert!(unique_note(&json!([note]), 43).is_none());
        assert!(unique_note(&json!([{}]), 42).is_none());
        assert!(unique_note(&json!([note]), 42).is_some());

        let entry = HistoryEntry {
            source: "alpha".into(),
            translation: "<new>".into(),
            context_sentence: "new context".into(),
            ..Default::default()
        };
        let mut fields = vec![
            ("Front".into(), "alpha".into()),
            (
                "Back".into(),
                "old<br><br><blockquote>old example</blockquote>".into(),
            ),
            ("Feedback".into(), "personal notes".into()),
        ];
        let updated = updated_fields(&fields, &entry, false).unwrap();
        assert_eq!(updated.len(), 1);
        assert_eq!(
            updated["Back"],
            "&lt;new&gt;<br><br><blockquote>old example</blockquote>"
        );
        let with_context = updated_fields(&fields, &entry, true).unwrap();
        assert_eq!(
            with_context["Back"],
            "&lt;new&gt;<br><br><blockquote>new context</blockquote>"
        );
        fields.push(("Meaning".into(), "ambiguous".into()));
        assert!(updated_fields(&fields, &entry, true).is_err());
        fields.retain(|(name, _)| name == "Feedback" || name == "Front");
        assert!(updated_fields(&fields, &entry, true).is_err());
        let custom = [
            ("Front".into(), "alpha".into()),
            ("Back Extra".into(), "个人笔记".into()),
            ("中文释义".into(), "旧释义".into()),
            ("Example Notes".into(), "例句备注".into()),
        ];
        let updated = updated_fields(&custom, &entry, true).unwrap();
        assert_eq!(
            updated,
            BTreeMap::from([("中文释义".into(), "&lt;new&gt;".into())])
        );
        let annotated = [
            ("Front".into(), "alpha".into()),
            ("Back".into(), "old".into()),
            ("Example".into(), "用户例句".into()),
            ("IPA".into(), "用户音标".into()),
        ];
        let with_pronunciation = HistoryEntry {
            phonetic: "a".into(),
            ..entry
        };
        assert_eq!(
            updated_fields(&annotated, &with_pronunciation, true).unwrap(),
            BTreeMap::from([("Back".into(), "&lt;new&gt;".into())])
        );
        let mut blank = annotated;
        blank[2].1.clear();
        blank[3].1.clear();
        let filled = updated_fields(&blank, &with_pronunciation, true).unwrap();
        assert_eq!(filled["Example"], "new context");
        assert_eq!(filled["IPA"], "a");
    }

    #[test]
    fn sync_summary_status_message_reports_all_outcomes() {
        let summary = AnkiSyncSummary {
            added: 2,
            skipped: 3,
            updated: 4,
            unconfirmed: 5,
            total: 14,
        };
        let message = summary.status_message();
        assert!(!message.contains("已同步"));
        assert!(message.contains("14 张"), "{message}");
        assert!(message.contains("新增 2 张"), "{message}");
        assert!(message.contains("重复 3 张"), "{message}");
        assert!(message.contains("更新 4 张"), "{message}");
        assert_eq!(
            message.lines().next(),
            Some("未确认 5 张，请先在 Anki 核对。")
        );
    }

    #[tokio::test]
    async fn anki_update_uses_created_meaning_and_checks_language_and_case() {
        for case in [
            "language",
            "source_language",
            "meaning",
            "legacy",
            "identifier",
            "renamed",
            "order",
            "schema",
            "ambiguous",
            "two_heads",
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let cfg = AnkiSettings {
                enabled: true,
                endpoint: format!("http://{}", listener.local_addr().unwrap()),
                ..Default::default()
            };
            let mut entry = HistoryEntry {
                source: if matches!(case, "identifier" | "renamed") {
                    "userId"
                } else {
                    "ring"
                }
                .into(),
                translation: "铃铛".into(),
                ..Default::default()
            };
            let names = match case {
                "meaning" | "legacy" => vec!["Front", "中文释义", "Back Extra"],
                "ambiguous" => vec!["Front", "Back", "Meaning"],
                "two_heads" => vec!["Front", "Back", "Word"],
                _ => vec!["Front", "Back"],
            }
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
            let preview = preview_field_mapping("Basic", Some(&names), &entry, false);
            assert_eq!(preview[1].1, "铃铛");
            let writes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let observed = writes.clone();
            let server = tokio::spawn(async move {
                let mut note = json!({"noteId":42,"modelName":"Basic","cards":[7],"fields":{}});
                loop {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let request = read_http_request(&mut socket).await;
                    let result = match request["action"].as_str().unwrap() {
                        "createDeck" => json!(1),
                        "modelFieldNames" => json!(names),
                        "canAddNotes" => json!([true]),
                        "addNotes" => {
                            let created = &request["params"]["notes"][0];
                            note["tags"] = created["tags"].clone();
                            for (order, name) in names.iter().enumerate() {
                                let value = &created["fields"][name];
                                assert_eq!(value, &preview[order].1);
                                note["fields"][name] = json!({"order":order,"value":value});
                            }
                            if names.len() > 2 {
                                note["fields"][&names[2]]["value"] = json!("用户笔记");
                            }
                            match case {
                                "legacy" => note["tags"] = json!(["glosyn"]),
                                "renamed" => note["fields"]["Front"]["value"] = json!("userid"),
                                "order" => note["fields"]["Back"]["order"] = json!(0),
                                "schema" => {
                                    note["fields"]["Extra"] = json!({"order":2,"value":"笔记"})
                                }
                                _ => (),
                            }
                            json!([42])
                        }
                        "findNotes" => json!([42]),
                        "notesInfo" => json!([note]),
                        "cardsInfo" => json!([{"cardId":7,"note":42,"deckName":"Glosyn"}]),
                        "updateNoteFields" => {
                            let fields = &request["params"]["note"]["fields"];
                            observed.lock().unwrap().push(fields.clone());
                            for (key, value) in fields.as_object().unwrap() {
                                note["fields"][key]["value"] = value.clone();
                            }
                            Value::Null
                        }
                        other => panic!("unexpected {other}"),
                    };
                    write_json_response(&mut socket, result).await;
                }
            });
            assert_eq!(
                sync_single_entry(&cfg, &entry, false).await.unwrap().added,
                1
            );
            entry.translation = "圆环".into();
            if case == "language" {
                entry.target_lang = "ja".into();
                entry.translation = "指輪".into();
            }
            if case == "source_language" {
                entry.source_lang = "en".into();
            }
            if matches!(case, "identifier" | "renamed") {
                entry.source = "userid".into();
            }
            let result = update_single_entry(&cfg, &entry, false).await;
            server.abort();
            let writes = writes.lock().unwrap();
            if case == "meaning" {
                assert_eq!(result.unwrap().updated, 1);
                assert_eq!(*writes, [json!({"中文释义":"圆环"})]);
            } else {
                assert!(writes.is_empty(), "{case}: {writes:?}");
                let error = result.unwrap_err();
                assert!(
                    error.contains("字段") || error.contains("词头") || error.contains("标识"),
                    "{case}: {error}"
                );
            }
        }
    }

    #[tokio::test]
    async fn explicit_update_confirms_target_and_never_auto_creates() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut fields = json!({
                "Front": {"value": "alpha", "order": 0},
                "Back": {"value": "old", "order": 1}
            });
            let mut actions = Vec::new();
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut stream).await;
                let action = req["action"].as_str().unwrap().to_owned();
                let result = match action.as_str() {
                    "notesInfo" => json!([{
                        "noteId": 42,
                        "modelName": "Basic",
                        "fields": fields,
                        "cards": [7],
                        "tags": ["glosyn", basic_binding()]
                    }]),
                    "cardsInfo" => json!([{"cardId": 7, "note": 42, "deckName": "Glosyn"}]),
                    "updateNoteFields" => {
                        let planned = req.pointer("/params/note/fields").unwrap();
                        for (name, value) in planned.as_object().unwrap() {
                            fields[name]["value"] = value.clone();
                        }
                        json!(null)
                    }
                    other => panic!("unexpected action {other}"),
                };
                actions.push(action);
                write_json_response(&mut stream, result).await;
            }
            (actions, fields)
        });
        let cfg = AnkiSettings {
            enabled: true,
            endpoint,
            deck: "Glosyn".into(),
            model: "Basic".into(),
            ..Default::default()
        };
        let entry = HistoryEntry {
            source: "alpha".into(),
            translation: "阿尔法".into(),
            phonetic: "ˈælfə".into(),
            context_sentence: "Alpha test.".into(),
            starred: true,
            ..Default::default()
        };
        let target = AnkiUpdateTarget {
            note_id: 42,
            source: "alpha".into(),
        };
        let summary = update_entry(&cfg, &entry, true, &target).await.unwrap();
        assert_eq!(
            summary,
            AnkiSyncSummary {
                added: 0,
                skipped: 0,
                updated: 1,
                unconfirmed: 0,
                total: 1,
            }
        );
        let (actions, fields) = server.await.unwrap();
        assert_eq!(
            actions,
            ["notesInfo", "cardsInfo", "updateNoteFields", "notesInfo"]
        );
        assert!(fields["Front"]["value"].as_str().unwrap().contains("alpha"));
        assert!(fields["Back"]["value"].as_str().unwrap().contains("阿尔法"));
        assert!(
            fields["Back"]["value"]
                .as_str()
                .unwrap()
                .contains("Alpha test.")
        );
    }

    #[tokio::test]
    async fn explicit_update_rejects_unowned_wrong_model_deck_or_front_before_writing() {
        let cfg_for = |endpoint: String| AnkiSettings {
            enabled: true,
            endpoint,
            deck: "Glosyn".into(),
            model: "Basic".into(),
            ..Default::default()
        };
        let entry = HistoryEntry {
            source: "alpha".into(),
            translation: "阿尔法".into(),
            ..Default::default()
        };
        let target = AnkiUpdateTarget {
            note_id: 42,
            source: "alpha".into(),
        };
        let base_note = |model: &str, front: &str| {
            json!({
                "noteId": 42,
                "modelName": model,
                "fields": {
                    "Front": {"value": front, "order": 0},
                    "Back": {"value": "old", "order": 1}
                },
                "cards": [7],
                "tags": ["glosyn", basic_binding()]
            })
        };
        let mut wrong_id = base_note("Basic", "alpha");
        wrong_id["noteId"] = json!(43);
        let cases = [
            (wrong_id, Value::Null, "ID", vec!["notesInfo"]),
            (
                base_note("Basic", "alpha"),
                json!([{"cardId": 7, "note": 43, "deckName": "Glosyn"}]),
                "牌组",
                vec!["notesInfo", "cardsInfo"],
            ),
            (
                base_note("Other", "alpha"),
                Value::Null,
                "模板",
                vec!["notesInfo"],
            ),
            (
                base_note("Basic", "beta"),
                Value::Null,
                "词头",
                vec!["notesInfo"],
            ),
            (
                base_note("Basic", "alpha<br>beta"),
                Value::Null,
                "词头",
                vec!["notesInfo"],
            ),
            (
                base_note("Basic", "alpha<br><small>/a/</small><br>beta"),
                Value::Null,
                "词头",
                vec!["notesInfo"],
            ),
            (
                base_note("Basic", "alpha"),
                json!([{"cardId": 7, "note": 42, "deckName": "Other"}]),
                "牌组",
                vec!["notesInfo", "cardsInfo"],
            ),
            (
                json!({
                    "noteId": 42,
                    "modelName": "Basic",
                    "fields": {
                        "Front": {"value": "alpha", "order": 0},
                        "Back": {"value": "old", "order": 1}
                    },
                    "cards": [7],
                    "tags": ["vocab"]
                }),
                Value::Null,
                "Glosyn",
                vec!["notesInfo"],
            ),
            (
                json!({
                    "noteId": 42,
                    "modelName": "Basic",
                    "fields": {
                        "Front": {"value": "alpha", "order": 0},
                        "Back": {"value": "old", "order": 1}
                    },
                    "cards": [7]
                }),
                Value::Null,
                "Glosyn",
                vec!["notesInfo"],
            ),
        ];
        for (note, cards_info, expected_error, expected_actions) in cases {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let note_for_server = note.clone();
            let expected_count = expected_actions.len();
            let server = tokio::spawn(async move {
                let mut actions = Vec::new();
                for _ in 0..expected_count {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let req = read_http_request(&mut stream).await;
                    let action = req["action"].as_str().unwrap().to_owned();
                    let result = match action.as_str() {
                        "notesInfo" => json!([note_for_server]),
                        "cardsInfo" => cards_info.clone(),
                        other => panic!("unexpected action {other}"),
                    };
                    actions.push(action);
                    write_json_response(&mut stream, result).await;
                }
                actions
            });
            let err = update_entry(&cfg_for(endpoint), &entry, false, &target)
                .await
                .unwrap_err();
            assert!(err.contains(expected_error), "unexpected error: {err}");
            let actions = server.await.unwrap();
            assert_eq!(actions, expected_actions);
        }

        let unreachable = cfg_for("http://127.0.0.1:9".into());
        assert!(
            update_entry(
                &unreachable,
                &entry,
                false,
                &AnkiUpdateTarget {
                    note_id: 0,
                    source: "alpha".into()
                }
            )
            .await
            .unwrap_err()
            .contains("未明确选择")
        );
        assert!(
            update_entry(
                &unreachable,
                &entry,
                false,
                &AnkiUpdateTarget {
                    note_id: 42,
                    source: "beta".into()
                }
            )
            .await
            .unwrap_err()
            .contains("不一致")
        );
        assert!(
            update_entry(
                &cfg_for("http://example.com:8765".into()),
                &entry,
                false,
                &target
            )
            .await
            .unwrap_err()
            .contains("本机地址")
        );
    }

    #[tokio::test]
    async fn explicit_update_reports_unconfirmed_when_reread_differs() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut stream).await;
                let result = match req["action"].as_str().unwrap() {
                    "notesInfo" => json!([{
                        "noteId": 42,
                        "modelName": "Basic",
                        "fields": {
                            "Front": {"value": "alpha", "order": 0},
                            "Back": {"value": "stale", "order": 1}
                        },
                        "cards": [7],
                        "tags": ["glosyn", basic_binding()]
                    }]),
                    "cardsInfo" => json!([{"cardId": 7, "note": 42, "deckName": "Glosyn"}]),
                    "updateNoteFields" => json!(null),
                    other => panic!("unexpected action {other}"),
                };
                write_json_response(&mut stream, result).await;
            }
        });
        let cfg = AnkiSettings {
            enabled: true,
            endpoint,
            deck: "Glosyn".into(),
            model: "Basic".into(),
            ..Default::default()
        };
        let entry = HistoryEntry {
            source: "alpha".into(),
            translation: "阿尔法".into(),
            ..Default::default()
        };
        let target = AnkiUpdateTarget {
            note_id: 42,
            source: "alpha".into(),
        };
        let summary = update_entry(&cfg, &entry, false, &target).await.unwrap();
        assert_eq!(summary.updated, 0);
        assert_eq!(summary.unconfirmed, 1);
        assert_eq!(summary.total, 1);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn single_entry_update_requires_a_unique_confirmed_match() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut find_calls = 0usize;
            let mut update_calls = 0usize;
            let mut requests = Vec::new();
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut stream).await;
                let action = req["action"].as_str().unwrap().to_owned();
                requests.push(req.clone());
                let result = match action.as_str() {
                    "findNotes" => {
                        find_calls += 1;
                        match find_calls {
                            1 => json!([]),
                            2 => json!([1, 2]),
                            _ => json!([42]),
                        }
                    }
                    "notesInfo" => {
                        let back = if update_calls == 0 {
                            "old"
                        } else {
                            "阿尔法"
                        };
                        json!([{
                            "noteId": 42,
                            "modelName": "Basic",
                            "fields": {
                                "Front": {"value": "alpha", "order": 0},
                                "Back": {"value": back, "order": 1}
                            },
                            "cards": [7],
                            "tags": ["glosyn", basic_binding()]
                        }])
                    }
                    "cardsInfo" => json!([{"cardId": 7, "note": 42, "deckName": "Glosyn"}]),
                    "updateNoteFields" => {
                        update_calls += 1;
                        json!(null)
                    }
                    other => panic!("unexpected action {other}"),
                };
                write_json_response(&mut stream, result).await;
                if find_calls == 3 && update_calls == 1 && action == "notesInfo" {
                    break;
                }
            }
            requests
        });
        let cfg = AnkiSettings {
            enabled: true,
            endpoint,
            deck: "Glosyn".into(),
            model: "Basic".into(),
            ..Default::default()
        };
        let entry = HistoryEntry {
            source: "alpha".into(),
            translation: "阿尔法".into(),
            starred: true,
            ..Default::default()
        };
        let err = update_single_entry(&cfg, &entry, false).await.unwrap_err();
        assert!(err.contains("未找到"), "{err}");
        let err = update_single_entry(&cfg, &entry, false).await.unwrap_err();
        assert!(err.contains("无法唯一确认"), "{err}");
        let summary = update_single_entry(&cfg, &entry, false).await.unwrap();
        assert_eq!(summary.updated, 1);
        assert_eq!(summary.unconfirmed, 0);
        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 7);
        let query = requests[0]["params"]["query"].as_str().unwrap();
        assert!(query.contains("deck:\"Glosyn\""), "{query}");
        assert!(query.contains("note:\"Basic\""), "{query}");
        assert!(query.contains("tag:glosyn"), "{query}");
        assert!(query.contains("\"alpha\""), "{query}");
        let actions: Vec<_> = requests
            .iter()
            .map(|request| request["action"].as_str().unwrap())
            .collect();
        assert_eq!(
            actions,
            [
                "findNotes",
                "findNotes",
                "findNotes",
                "notesInfo",
                "cardsInfo",
                "updateNoteFields",
                "notesInfo"
            ]
        );
    }

    #[tokio::test]
    async fn blocks_http_redirects_to_external_hosts() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());

        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut stream).await;
            let http = "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://example.com/leak\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            stream.write_all(http.as_bytes()).await.unwrap();
        });

        let err = test_connection(&endpoint, "Basic").await.unwrap_err();
        assert!(
            err.contains("重定向"),
            "expected redirect privacy block error, got: {err}"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn test_connection_discovers_decks_and_models() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());

        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut stream).await;
                let result = match req["action"].as_str().unwrap() {
                    "version" => json!(6),
                    "deckNames" => json!(["Default", "Glosyn", "English::Reading"]),
                    "modelNames" => json!(["Basic", "Cloze"]),
                    "modelFieldNames" => {
                        assert_eq!(req["params"]["modelName"], "Basic");
                        json!(["Word", "IPA", "Meaning", "Example"])
                    }
                    _ => Value::Null,
                };
                write_json_response(&mut stream, result).await;
            }
        });

        let info = test_connection(&endpoint, "Basic").await.unwrap();
        assert_eq!(info.field_names, ["Word", "IPA", "Meaning", "Example"]);
        let sample = HistoryEntry {
            source: "word".into(),
            translation: "单词".into(),
            context_sentence: "a word".into(),
            ..Default::default()
        };
        let mapping = preview_field_mapping(&info.model, Some(&info.field_names), &sample, true);
        assert_eq!(mapping[2], ("Meaning".into(), "单词".into()));
        assert_eq!(mapping[3], ("Example".into(), "a word".into()));
        assert_eq!(info.version, 6);
        assert_eq!(info.decks, vec!["Default", "Glosyn", "English::Reading"]);
        assert_eq!(info.models, vec!["Basic", "Cloze"]);
        assert!(info.summary.contains("3 个牌组"));
        assert!(info.summary.contains("2 个模板"));
        server.await.unwrap();
    }

    #[test]
    fn created_notes_always_carry_the_glosyn_ownership_tag() {
        assert_eq!(effective_tags(""), vec!["glosyn"]);
        assert_eq!(effective_tags("vocab"), vec!["vocab", "glosyn"]);
        assert_eq!(
            effective_tags("vocab, glosyn; review"),
            vec!["vocab", "glosyn", "review"]
        );
    }

    #[tokio::test]
    async fn sync_entries_creates_deck_skips_duplicates_and_reports_counts() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());

        let server = tokio::spawn(async move {
            let mut actions = Vec::new();
            let mut added_tags = Vec::new();
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut stream).await;
                let action = req["action"].as_str().unwrap().to_owned();
                let result = match action.as_str() {
                    "createDeck" => json!(12345),
                    "modelFieldNames" => json!(["Front", "Back"]),
                    "canAddNotes" => json!([true, false]),
                    "addNotes" => {
                        added_tags = req["params"]["notes"][0]["tags"]
                            .as_array()
                            .map(|tags| {
                                tags.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_owned)
                                    .collect()
                            })
                            .unwrap_or_default();
                        json!([999001])
                    }
                    _ => Value::Null,
                };
                actions.push(action);
                write_json_response(&mut stream, result).await;
            }
            (actions, added_tags)
        });

        let cfg = AnkiSettings {
            enabled: true,
            endpoint,
            deck: "Glosyn".into(),
            model: "Basic".into(),
            tags: "glosyn,vocab".into(),
        };
        let entries = vec![
            HistoryEntry {
                source: "alpha".into(),
                translation: "阿尔法".into(),
                starred: true,
                ..Default::default()
            },
            HistoryEntry {
                source: "beta".into(),
                translation: "贝塔".into(),
                starred: true,
                ..Default::default()
            },
        ];
        let summary = sync_entries(&cfg, &entries, true).await.unwrap();
        assert_eq!(
            summary,
            AnkiSyncSummary {
                added: 1,
                skipped: 1,
                updated: 0,
                unconfirmed: 0,
                total: 2,
            }
        );
        let (actions, added_tags) = server.await.unwrap();
        assert_eq!(
            actions,
            vec!["createDeck", "modelFieldNames", "canAddNotes", "addNotes"]
        );
        assert_eq!(added_tags, vec!["glosyn", "vocab", &basic_binding()]);
    }

    #[tokio::test]
    async fn sync_entries_rejects_templates_without_word_or_meaning_field() {
        for field_names in [
            ["Meaning", "IPA", "Example"],
            ["IPA", "Context", "Meaning"],
            ["Word", "IPA", "Pronunciation"],
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let received = requests.clone();
            let server = tokio::spawn(async move {
                loop {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let request = read_http_request(&mut stream).await;
                    let result = match request["action"].as_str().unwrap() {
                        "createDeck" => json!(1),
                        "modelFieldNames" => json!(field_names),
                        "canAddNotes" => json!([true]),
                        "addNotes" => json!([999001]),
                        action => panic!("unexpected action {action}"),
                    };
                    received.lock().unwrap().push(request);
                    write_json_response(&mut stream, result).await;
                }
            });
            let cfg = AnkiSettings {
                enabled: true,
                endpoint,
                ..Default::default()
            };
            let entries = [HistoryEntry {
                source: "alpha".into(),
                translation: "甲".into(),
                phonetic: "æl.fə".into(),
                context_sentence: "Try it.".into(),
                starred: true,
                ..Default::default()
            }];

            let result = sync_entries(&cfg, &entries, true).await;
            server.abort();

            let requests = requests.lock().unwrap();
            assert!(
                result.is_err(),
                "incompatible fields {field_names:?} accepted: {result:?}, requests: {requests:?}"
            );
            assert!(result.unwrap_err().contains("字段"));
            let actions: Vec<_> = requests
                .iter()
                .map(|request| request["action"].as_str().unwrap())
                .collect();
            assert_eq!(actions, ["createDeck", "modelFieldNames"]);
        }
    }

    #[tokio::test]
    async fn sync_entries_keeps_null_add_results_unconfirmed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());

        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut stream).await;
                let result = match req["action"].as_str().unwrap() {
                    "createDeck" => json!(1),
                    "modelFieldNames" => json!(["Front", "Back"]),
                    "canAddNotes" => json!([true, true, false]),
                    "addNotes" => json!([999001, null]),
                    _ => Value::Null,
                };
                write_json_response(&mut stream, result).await;
            }
        });

        let cfg = AnkiSettings {
            enabled: true,
            endpoint,
            ..Default::default()
        };
        let entries = ["one", "two", "three"].map(|word| HistoryEntry {
            source: word.into(),
            translation: format!("{word} translation"),
            starred: true,
            ..Default::default()
        });
        let summary = sync_entries(&cfg, &entries, false).await.unwrap();

        assert_eq!(summary.added, 1);
        assert_eq!(summary.skipped, 1);
        assert_eq!(summary.unconfirmed, 1);
        assert_eq!(summary.total, 3);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_malformed_or_truncated_can_add_and_add_notes_responses() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());

        let server = tokio::spawn(async move {
            // Case 1: truncated canAddNotes (1 item for 2 notes)
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut stream).await;
                let result = match req["action"].as_str().unwrap() {
                    "createDeck" => json!(1),
                    "modelFieldNames" => json!(["Front", "Back"]),
                    "canAddNotes" => json!([true]),
                    _ => Value::Null,
                };
                write_json_response(&mut stream, result).await;
            }
            // Case 2: non-array addNotes result
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut stream).await;
                let result = match req["action"].as_str().unwrap() {
                    "createDeck" => json!(1),
                    "modelFieldNames" => json!(["Front", "Back"]),
                    "canAddNotes" => json!([true]),
                    "addNotes" => json!("unexpected"),
                    _ => Value::Null,
                };
                write_json_response(&mut stream, result).await;
            }
            // Case 3: non-numeric note ID in addNotes array
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut stream).await;
                let result = match req["action"].as_str().unwrap() {
                    "createDeck" => json!(1),
                    "modelFieldNames" => json!(["Front", "Back"]),
                    "canAddNotes" => json!([true]),
                    "addNotes" => json!(["not-a-note-id"]),
                    _ => Value::Null,
                };
                write_json_response(&mut stream, result).await;
            }
            // Case 4: deckNames error must propagate in test_connection
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut stream).await;
                if req["action"].as_str().unwrap() == "version" {
                    write_json_response(&mut stream, json!(6)).await;
                } else {
                    let body = serde_json::to_string(
                        &json!({ "result": null, "error": "valid api key must be provided" }),
                    )
                    .unwrap();
                    let http = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    stream.write_all(http.as_bytes()).await.unwrap();
                }
            }
        });

        let cfg = AnkiSettings {
            enabled: true,
            endpoint: endpoint.clone(),
            ..Default::default()
        };
        let two_entries = vec![
            HistoryEntry {
                source: "one".into(),
                translation: "一".into(),
                starred: true,
                ..Default::default()
            },
            HistoryEntry {
                source: "two".into(),
                translation: "二".into(),
                starred: true,
                ..Default::default()
            },
        ];
        let err1 = sync_entries(&cfg, &two_entries, false).await.unwrap_err();
        assert!(err1.contains("查重结果数量异常"), "unexpected: {err1}");

        let err2 = sync_single_entry(&cfg, &two_entries[0], false)
            .await
            .unwrap_err();
        assert!(err2.contains("制卡结果格式异常"), "unexpected: {err2}");

        let err3 = sync_single_entry(&cfg, &two_entries[0], false)
            .await
            .unwrap_err();
        assert!(err3.contains("无效卡片 ID"), "unexpected: {err3}");

        let err4 = test_connection(&endpoint, "Basic").await.unwrap_err();
        assert!(err4.contains("valid api key"), "unexpected: {err4}");
        server.await.unwrap();
    }
}
