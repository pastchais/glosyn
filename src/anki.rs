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
    pub unconfirmed: usize,
    pub total: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnkiConnectionInfo {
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

pub async fn test_connection(endpoint: &str) -> Result<AnkiConnectionInfo, String> {
    let url = validate_endpoint(endpoint)?;
    let version = invoke(&url, "version", json!({}))
        .await?
        .as_u64()
        .ok_or_else(|| "AnkiConnect 未返回有效版本号。".to_owned())?;
    let decks_raw = invoke(&url, "deckNames", json!({})).await?;
    let decks = parse_string_list(decks_raw, "牌组列表")?;
    let models_raw = invoke(&url, "modelNames", json!({})).await?;
    let models = parse_string_list(models_raw, "模板列表")?;
    let summary = format!(
        "已连接 AnkiConnect v{version}（检测到 {} 个牌组 / {} 个模板）",
        decks.len(),
        models.len()
    );
    Ok(AnkiConnectionInfo {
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
    lower.contains("back")
        || lower.contains("meaning")
        || lower.contains("translation")
        || lower.contains("gloss")
        || lower.contains("definition")
        || lower == "def"
        || lower.contains("释义")
        || lower.contains("译文")
        || lower.contains("翻译")
}

fn build_note_fields(
    field_names: &[String],
    entry: &HistoryEntry,
    include_context: bool,
) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    let word = escape_html(entry.source.trim());
    let phonetic = escape_html(entry.phonetic.trim());
    let meaning = escape_html(entry.translation.trim());
    let context = if include_context {
        escape_html(entry.context_sentence.trim())
    } else {
        String::new()
    };

    let front_html = if phonetic.is_empty() {
        word.clone()
    } else {
        format!("{word}<br><small>/{phonetic}/</small>")
    };
    let back_html = if context.is_empty() {
        meaning.clone()
    } else {
        format!("{meaning}<br><br><blockquote>{context}</blockquote>")
    };

    if field_names.len() >= 3 {
        let has_phonetic_slot = field_names
            .iter()
            .any(|f| is_phonetic_field(&f.to_ascii_lowercase()));
        let has_context_slot = field_names
            .iter()
            .any(|f| is_context_field(&f.to_ascii_lowercase()));
        let mut assigned = vec![false; field_names.len()];
        let mut assigned_front = false;
        let mut assigned_meaning = false;

        for (idx, name) in field_names.iter().enumerate() {
            let lower = name.to_ascii_lowercase();
            let value = if is_phonetic_field(&lower) {
                assigned[idx] = true;
                phonetic.clone()
            } else if is_context_field(&lower) {
                assigned[idx] = true;
                context.clone()
            } else if !assigned_front
                && (is_front_field(&lower) || (idx == 0 && !is_meaning_field(&lower)))
            {
                assigned[idx] = true;
                assigned_front = true;
                if has_phonetic_slot {
                    word.clone()
                } else {
                    front_html.clone()
                }
            } else if !assigned_meaning && is_meaning_field(&lower) {
                assigned[idx] = true;
                assigned_meaning = true;
                if has_context_slot {
                    meaning.clone()
                } else {
                    back_html.clone()
                }
            } else {
                String::new()
            };
            fields.insert(name.clone(), value);
        }

        if !assigned_front
            && let Some((idx, name)) = field_names
                .iter()
                .enumerate()
                .find(|(idx, _)| !assigned[*idx])
        {
            assigned[idx] = true;
            fields.insert(
                name.clone(),
                if has_phonetic_slot {
                    word.clone()
                } else {
                    front_html.clone()
                },
            );
        }
        if !assigned_meaning
            && let Some((idx, name)) = field_names
                .iter()
                .enumerate()
                .find(|(idx, _)| !assigned[*idx])
        {
            assigned[idx] = true;
            fields.insert(
                name.clone(),
                if has_context_slot {
                    meaning.clone()
                } else {
                    back_html.clone()
                },
            );
        } else if !assigned_meaning
            && has_context_slot
            && let Some(name) = field_names
                .iter()
                .find(|name| is_context_field(&name.to_ascii_lowercase()))
        {
            fields.insert(name.clone(), back_html.clone());
        }
    } else if let [first, second] = field_names {
        let first_lower = first.to_ascii_lowercase();
        let second_lower = second.to_ascii_lowercase();
        let first_is_front = is_front_field(&first_lower);
        let first_is_meaning = is_meaning_field(&first_lower);
        let second_is_front = is_front_field(&second_lower);
        let second_is_meaning = is_meaning_field(&second_lower);
        if first_is_front && !first_is_meaning && second_is_meaning && !second_is_front {
            fields.insert(first.clone(), front_html);
            fields.insert(second.clone(), back_html);
        } else if first_is_meaning && !first_is_front && second_is_front && !second_is_meaning {
            fields.insert(first.clone(), back_html);
            fields.insert(second.clone(), front_html);
        } else {
            fields.insert(first.clone(), front_html);
            fields.insert(second.clone(), back_html);
        }
    } else if let Some(first) = field_names.first() {
        fields.insert(first.clone(), format!("{front_html}<hr>{back_html}"));
    }
    fields
}

fn validate_note_field_names(field_names: &[String]) -> Result<(), String> {
    if field_names.len() < 3 {
        return Ok(());
    }

    let has_front_slot = field_names.iter().enumerate().any(|(index, name)| {
        let lower = name.to_ascii_lowercase();
        is_front_field(&lower)
            || (index == 0
                && !is_meaning_field(&lower)
                && !is_phonetic_field(&lower)
                && !is_context_field(&lower))
    });
    if !has_front_slot {
        return Err("Anki 卡片模板缺少安全的词头字段，无法保留原文。".into());
    }

    let has_meaning_slot = field_names.iter().enumerate().any(|(index, name)| {
        let lower = name.to_ascii_lowercase();
        is_meaning_field(&lower)
            || is_context_field(&lower)
            || (index > 0
                && !is_front_field(&lower)
                && !is_phonetic_field(&lower)
                && !is_context_field(&lower))
    });
    if !has_meaning_slot {
        return Err("Anki 卡片模板缺少安全的释义字段，无法保留译文。".into());
    }
    Ok(())
}

fn parse_tags(raw: &str) -> Vec<String> {
    let mut tags: Vec<String> = raw
        .split([',', ';', '，', '；', ' '])
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map(str::to_owned)
        .collect();
    if tags.is_empty() {
        tags.push("glosyn".into());
    }
    tags
}

async fn sync_selected(
    cfg: &AnkiSettings,
    selected: &[&HistoryEntry],
    include_context: bool,
) -> Result<AnkiSyncSummary, String> {
    if selected.is_empty() {
        return Err("暂无可同步的词条。".into());
    }
    let url = validate_endpoint(&cfg.endpoint)?;
    let deck = cfg.effective_deck();
    let model = cfg.effective_model();
    let tags = parse_tags(&cfg.tags);

    let _ = invoke(&url, "createDeck", json!({ "deck": deck })).await?;
    let field_names: Vec<String> = invoke(&url, "modelFieldNames", json!({ "modelName": model }))
        .await?
        .as_array()
        .ok_or_else(|| format!("Anki 中未找到卡片模板「{model}」。"))?
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    if field_names.is_empty() {
        return Err(format!("卡片模板「{model}」没有可用字段。"));
    }
    validate_note_field_names(&field_names)?;

    let notes: Vec<Value> = selected
        .iter()
        .map(|entry| {
            let fields = build_note_fields(&field_names, entry, include_context);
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
        if item.is_u64() || item.is_i64() {
            added += 1;
        } else {
            return Err("AnkiConnect 制卡结果包含无效卡片 ID。".to_owned());
        }
    }
    Ok(AnkiSyncSummary {
        added,
        skipped: total.saturating_sub(to_add.len()),
        unconfirmed,
        total,
    })
}

pub async fn sync_entries(
    cfg: &AnkiSettings,
    entries: &[HistoryEntry],
    include_context: bool,
) -> Result<AnkiSyncSummary, String> {
    let starred: Vec<&HistoryEntry> = entries
        .iter()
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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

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

        let err = test_connection(&endpoint).await.unwrap_err();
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
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut stream).await;
                let result = match req["action"].as_str().unwrap() {
                    "version" => json!(6),
                    "deckNames" => json!(["Default", "Glosyn", "English::Reading"]),
                    "modelNames" => json!(["Basic", "Cloze"]),
                    _ => Value::Null,
                };
                write_json_response(&mut stream, result).await;
            }
        });

        let info = test_connection(&endpoint).await.unwrap();
        assert_eq!(info.version, 6);
        assert_eq!(info.decks, vec!["Default", "Glosyn", "English::Reading"]);
        assert_eq!(info.models, vec!["Basic", "Cloze"]);
        assert!(info.summary.contains("3 个牌组"));
        assert!(info.summary.contains("2 个模板"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn sync_entries_creates_deck_skips_duplicates_and_reports_counts() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());

        let server = tokio::spawn(async move {
            let mut actions = Vec::new();
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut stream).await;
                let action = req["action"].as_str().unwrap().to_owned();
                let result = match action.as_str() {
                    "createDeck" => json!(12345),
                    "modelFieldNames" => json!(["Front", "Back"]),
                    "canAddNotes" => json!([true, false]),
                    "addNotes" => json!([999001]),
                    _ => Value::Null,
                };
                actions.push(action);
                write_json_response(&mut stream, result).await;
            }
            actions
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
                unconfirmed: 0,
                total: 2,
            }
        );
        let actions = server.await.unwrap();
        assert_eq!(
            actions,
            vec!["createDeck", "modelFieldNames", "canAddNotes", "addNotes"]
        );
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

        let err4 = test_connection(&endpoint).await.unwrap_err();
        assert!(err4.contains("valid api key"), "unexpected: {err4}");
        server.await.unwrap();
    }
}
