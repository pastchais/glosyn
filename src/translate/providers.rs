use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aes::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::StreamExt;
use hmac::{Hmac, Mac};
use md5::Md5;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    ChatMessage, DictionaryEntry, DictionaryMeta, PosItem, ProviderResult, RefineRequest, Request,
    SenseItem, Service, ThinkFilter, TranslateError, dictionary, hunyuan_prompt,
    hunyuan_refine_prompt, index_refine_prompt, index_translate_prompt, normalize_pos_tag,
    parse_pos_items, refine_messages, short_detail_pos, split_thinking_blocks,
    translation_messages,
};
use crate::config::Settings;
use crate::keys::{self, Credentials};
use crate::languages;

type HmacSha256 = Hmac<Sha256>;

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";

pub async fn translate(
    service: Service,
    req: &Request,
    settings: &Settings,
    creds: &Credentials,
    emit: &StreamCallback<'_>,
) -> Result<ProviderResult, TranslateError> {
    if req.polish && !service.supports_polish() {
        return Err(TranslateError::Skip);
    }
    match service {
        Service::IndexTranslate
        | Service::SiliconFlow
        | Service::Zhipu
        | Service::OpenAI
        | Service::Custom(_) => {
            run_model(service, ModelRequest::Translate(req), settings, creds, emit).await
        }
        Service::Google => google(req).await,
        Service::Baidu => {
            creds.require(&[keys::BAIDU_APPID, keys::BAIDU_KEY])?;
            baidu(
                req,
                &creds.get(keys::BAIDU_APPID),
                &creds.get(keys::BAIDU_KEY),
            )
            .await
        }
        Service::Volcengine => {
            creds.require(&[keys::VOLCENGINE_ACCESS_KEY, keys::VOLCENGINE_SECRET_KEY])?;
            volcengine(
                req,
                &creds.get(keys::VOLCENGINE_ACCESS_KEY),
                &creds.get(keys::VOLCENGINE_SECRET_KEY),
            )
            .await
        }
        Service::DeepL => {
            creds.require(&[keys::DEEPL_KEY])?;
            deepl(req, &creds.get(keys::DEEPL_KEY)).await
        }
        Service::Tencent => {
            creds.require(&[keys::TENCENT_SECRET_ID, keys::TENCENT_SECRET_KEY])?;
            tencent(
                req,
                &creds.get(keys::TENCENT_SECRET_ID),
                &creds.get(keys::TENCENT_SECRET_KEY),
            )
            .await
        }
        Service::Youdao => {
            creds.require(&[keys::YOUDAO_APP_KEY, keys::YOUDAO_SECRET])?;
            youdao(
                req,
                &creds.get(keys::YOUDAO_APP_KEY),
                &creds.get(keys::YOUDAO_SECRET),
            )
            .await
        }
        Service::YoudaoWeb => {
            let web_key = creds.get(keys::YOUDAO_WEB_KEY);
            let dict_key = creds.get(keys::YOUDAO_WEB_DICT_KEY);
            let (effective_web_key, effective_dict_key) =
                resolve_youdao_web_keys(&web_key, &dict_key);
            youdao_web(req, effective_web_key, effective_dict_key).await
        }
        Service::Azure => {
            creds.require(&[keys::AZURE_KEY])?;
            azure(
                req,
                &creds.get(keys::AZURE_KEY),
                &creds.get(keys::AZURE_REGION),
            )
            .await
        }
        Service::Dictionary => {
            let req = req.clone();
            dictionary::in_background(move || dictionary::translate(&req))
                .await
                .map_err(TranslateError::Message)?
        }
        Service::SavedResult => Err(TranslateError::Skip),
    }
}

pub async fn refine(
    service: Service,
    req: &RefineRequest,
    settings: &Settings,
    creds: &Credentials,
    emit: &StreamCallback<'_>,
) -> Result<ProviderResult, TranslateError> {
    if !service.supports_polish() {
        return Err(TranslateError::Skip);
    }
    if req.source.trim().is_empty()
        || req.current_translation.trim().is_empty()
        || req.instruction.trim().is_empty()
    {
        return Err(TranslateError::Message("微调需要原文、译文和指令。".into()));
    }
    let result = run_model(service, ModelRequest::Refine(req), settings, creds, emit).await?;
    if result.text.len() > super::MAX_RESULT_BYTES {
        return Err(TranslateError::Message("译文过长，已停止生成。".into()));
    }
    Ok(result)
}

enum ModelRequest<'a> {
    Translate(&'a Request),
    Refine(&'a RefineRequest),
}

impl ModelRequest<'_> {
    fn source(&self) -> &str {
        match self {
            Self::Translate(req) => &req.text,
            Self::Refine(req) => &req.current_translation,
        }
    }

    fn messages(&self, settings: &Settings) -> Vec<ChatMessage> {
        match self {
            Self::Translate(req) => translation_messages(req, settings),
            Self::Refine(req) => refine_messages(req, settings),
        }
    }
}

async fn run_model(
    service: Service,
    req: ModelRequest<'_>,
    settings: &Settings,
    creds: &Credentials,
    emit: &StreamCallback<'_>,
) -> Result<ProviderResult, TranslateError> {
    creds.require(service.required_keys())?;
    match service {
        Service::IndexTranslate => index_translate(req, settings, emit).await,
        Service::SiliconFlow => {
            siliconflow(req, settings, &creds.get(keys::SILICONFLOW_KEY), emit).await
        }
        Service::Zhipu => zhipu(req, settings, &creds.get(keys::ZHIPU_KEY), emit).await,
        Service::OpenAI | Service::Custom(_) => openai(service, req, settings, creds, emit).await,
        _ => Err(TranslateError::Skip),
    }
}

fn client() -> Result<reqwest::Client, TranslateError> {
    type CachedClient = (Option<String>, Result<reqwest::Client, String>);
    static CLIENT: OnceLock<Mutex<CachedClient>> = OnceLock::new();
    let proxy = crate::platform::system_proxy_url();
    let build = |proxy: &Option<String>| {
        let builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .user_agent(USER_AGENT);
        crate::http_client::build(builder, proxy.as_deref())
            .map_err(|error| format!("初始化翻译网络客户端失败：{error}"))
    };
    let cache = CLIENT.get_or_init(|| Mutex::new((proxy.clone(), build(&proxy))));
    if let Ok(mut guard) = cache.lock() {
        if guard.0 != proxy || guard.1.is_err() {
            guard.0 = proxy.clone();
            guard.1 = build(&proxy);
        }
        return guard.1.clone().map_err(TranslateError::Message);
    }
    build(&proxy).map_err(TranslateError::Message)
}

/// Shared HTTP client for auxiliary runtime work such as audio downloads.
pub(crate) fn shared_client() -> Result<reqwest::Client, TranslateError> {
    client()
}

/// Default cooldown for [`should_prewarm_now`] so hover/typing bursts trigger
/// at most one lightweight connection probe per service.
pub const PREWARM_COOLDOWN: Duration = Duration::from_secs(15);
const PREWARM_TIMEOUT: Duration = Duration::from_secs(4);

fn prewarm_attempts() -> &'static Mutex<HashMap<String, Instant>> {
    static ATTEMPTS: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    ATTEMPTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Returns `true` when `service` may be prewarmed now, recording the attempt.
/// Callers gate [`prewarm_engine`] with this helper so frequent hover or typing
/// events do not keep sending packets.
pub fn should_prewarm_now(service: Service, cooldown: Duration) -> bool {
    let now = Instant::now();
    let Ok(mut attempts) = prewarm_attempts().lock() else {
        return false;
    };
    if let Some(previous) = attempts.get(&service.name())
        && now.saturating_duration_since(*previous) < cooldown
    {
        return false;
    }
    attempts.insert(service.name(), now);
    true
}

fn prewarm_origin(url: reqwest::Url) -> Option<reqwest::Url> {
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return None;
    }
    let mut origin = url;
    origin.set_path("/");
    origin.set_query(None);
    origin.set_fragment(None);
    Some(origin)
}

/// Resolve the side-effect-free origin to probe. Offline, unknown, and
/// unconfigured services return `None`.
fn prewarm_url(service: Service, settings: &Settings, creds: &Credentials) -> Option<reqwest::Url> {
    let remote = |raw: &str| reqwest::Url::parse(raw).ok().and_then(prewarm_origin);
    match service {
        Service::IndexTranslate => remote("https://index-translate.bilibili.com/"),
        Service::Google => remote("https://translate.googleapis.com/"),
        Service::YoudaoWeb => remote("https://fanyi.youdao.com/"),
        Service::DeepL => {
            let key = creds.get(keys::DEEPL_KEY);
            if key.trim().is_empty() {
                return None;
            }
            if key.trim_end().ends_with(":fx") {
                remote("https://api-free.deepl.com/")
            } else {
                remote("https://api.deepl.com/")
            }
        }
        Service::SiliconFlow => {
            creds.require(&[keys::SILICONFLOW_KEY]).ok()?;
            remote("https://api.siliconflow.cn/")
        }
        Service::Zhipu => {
            creds.require(&[keys::ZHIPU_KEY]).ok()?;
            remote("https://open.bigmodel.cn/")
        }
        Service::OpenAI => {
            creds.require(&[keys::OPENAI_KEY]).ok()?;
            prewarm_origin(settings.services.openai.endpoint().ok()?)
        }
        Service::Custom(id) => {
            let custom = settings.services.custom.iter().find(|s| s.id == id)?;
            prewarm_origin(custom.api.endpoint().ok()?)
        }
        Service::Baidu => {
            creds.require(&[keys::BAIDU_APPID, keys::BAIDU_KEY]).ok()?;
            remote("https://fanyi-api.baidu.com/")
        }
        Service::Volcengine => {
            creds
                .require(&[keys::VOLCENGINE_ACCESS_KEY, keys::VOLCENGINE_SECRET_KEY])
                .ok()?;
            remote("https://translate.volcengineapi.com/")
        }
        Service::Tencent => {
            creds
                .require(&[keys::TENCENT_SECRET_ID, keys::TENCENT_SECRET_KEY])
                .ok()?;
            remote("https://tmt.tencentcloudapi.com/")
        }
        Service::Youdao => {
            creds
                .require(&[keys::YOUDAO_APP_KEY, keys::YOUDAO_SECRET])
                .ok()?;
            remote("https://openapi.youdao.com/")
        }
        Service::Azure => {
            creds.require(&[keys::AZURE_KEY]).ok()?;
            remote("https://api.cognitive.microsofttranslator.com/")
        }
        Service::Dictionary | Service::SavedResult => None,
    }
}

/// The preferred enabled online engine that can be prewarmed with the current
/// config and credentials. Only the first eligible service is returned so a
/// hover burst probes one origin instead of every enabled engine.
pub fn prewarm_target(settings: &Settings, creds: &Credentials) -> Option<Service> {
    settings
        .services
        .active()
        .find(|service| prewarm_url(*service, settings, creds).is_some())
}

/// A hedge backup must be a configured online engine rather than a keyless
/// default web endpoint, so ordinary minimal fallback keeps its existing
/// deferred-cascade behavior. Custom engines are configured only when both
/// their endpoint and API key are present.
pub fn hedge_backup_ready(service: Service, settings: &Settings, creds: &Credentials) -> bool {
    if matches!(
        service,
        Service::Dictionary
            | Service::SavedResult
            | Service::IndexTranslate
            | Service::Google
            | Service::YoudaoWeb
    ) {
        return false;
    }
    if prewarm_url(service, settings, creds).is_none() {
        return false;
    }
    match service {
        Service::Custom(_) => !creds.get(&service.name()).trim().is_empty(),
        _ => true,
    }
}

/// Best-effort TCP/TLS prewarm for an online engine using a credential-free
/// `HEAD` probe to its origin. Offline, unknown, or unconfigured services are
/// no-ops. Remote endpoints keep the explicit/system proxy policy (an invalid
/// proxy fails closed instead of connecting directly), while loopback model
/// endpoints keep their `no_proxy` bypass. No user text, credentials, or
/// billable completion endpoint is ever sent.
///
/// This performs one probe when called; gate hover/typing triggers with
/// [`should_prewarm_now`] (for example with [`PREWARM_COOLDOWN`]).
pub async fn prewarm_engine(service: Service, settings: &Settings, creds: &Credentials) {
    let Some(origin) = prewarm_url(service, settings, creds) else {
        return;
    };
    let client = match service {
        Service::OpenAI | Service::Custom(_) => model_client(&origin),
        _ => client(),
    };
    let Ok(client) = client else {
        return;
    };
    crate::http_client::head_probe(&client, origin, PREWARM_TIMEOUT).await;
}

fn timeout_error() -> TranslateError {
    TranslateError::GenerationTimeout
}

const STATUS_DETAIL_CHARS: usize = 200;

fn status_error(provider: &str, status: reqwest::StatusCode, body: &str) -> TranslateError {
    match status.as_u16() {
        401 | 403 => TranslateError::Auth,
        429 => TranslateError::Message("请求过于频繁，请稍后重试。".into()),
        456 => TranslateError::Quota,
        _ => {
            let detail = body.chars().take(STATUS_DETAIL_CHARS).collect::<String>();
            TranslateError::Message(format!("{provider}: 服务返回错误（HTTP {status}）{detail}"))
        }
    }
}

fn is_wrapped_in_quotes(text: &str) -> bool {
    let trimmed = text.trim();
    const PAIRS: &[(char, char)] = &[('"', '"'), ('\'', '\''), ('“', '”'), ('‘', '’')];
    PAIRS.iter().any(|&(open, close)| {
        let Some(inner) = trimmed
            .strip_prefix(open)
            .and_then(|s| s.strip_suffix(close))
        else {
            return false;
        };
        if open == close {
            !inner.contains(open)
        } else {
            !inner.contains(open) && !inner.contains(close)
        }
    })
}

fn clean_openai_text(text: &str, source: &str) -> String {
    let mut trimmed = text.trim();
    if !is_wrapped_in_quotes(source) {
        const PAIRS: &[(char, char)] = &[('"', '"'), ('\'', '\''), ('“', '”'), ('‘', '’')];
        for &(open, close) in PAIRS {
            if let Some(inner) = trimmed
                .strip_prefix(open)
                .and_then(|s| s.strip_suffix(close))
                .filter(|inner| {
                    if open == close {
                        !inner.contains(open)
                    } else {
                        !inner.contains(open) && !inner.contains(close)
                    }
                })
            {
                trimmed = inner.trim();
                break;
            }
        }
    }
    trimmed.to_string()
}

fn extract_json_chat(value: &Value) -> Option<String> {
    value
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .or_else(|| {
            value
                .pointer("/choices/0/delta/content")
                .and_then(Value::as_str)
        })
        .map(|s| s.to_string())
}

fn finish_reason(value: &Value) -> Option<String> {
    value
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
        .map(|s| s.to_string())
}

/// Byte offset in the current chunk, followed by newly received UTF-8 text.
type StreamCallback<'a> = dyn Fn(usize, String) + Send + Sync + 'a;

const MAX_MODEL_RESPONSE_BYTES: usize = super::MAX_RESULT_BYTES * 2;

fn append_response_bytes(buffer: &mut Vec<u8>, bytes: &[u8]) -> Result<(), TranslateError> {
    if bytes.len() > MAX_MODEL_RESPONSE_BYTES - buffer.len() {
        return Err(TranslateError::Message("响应体积过大，已停止生成。".into()));
    }
    buffer.extend_from_slice(bytes);
    Ok(())
}

struct SseDecoder {
    line: Vec<u8>,
    data: String,
    first_line: bool,
    skip_lf: bool,
}

impl SseDecoder {
    fn new() -> Self {
        Self {
            line: Vec::new(),
            data: String::new(),
            first_line: true,
            skip_lf: false,
        }
    }

    fn push(
        &mut self,
        chunk: &[u8],
        mut consume: impl FnMut(&str) -> Result<bool, TranslateError>,
    ) -> Result<bool, TranslateError> {
        for part in chunk.split_inclusive(|&byte| byte == b'\n' || byte == b'\r') {
            if std::mem::take(&mut self.skip_lf) && part == b"\n" {
                continue;
            }
            if matches!(part.last(), Some(b'\n' | b'\r')) {
                append_response_bytes(&mut self.line, &part[..part.len() - 1])?;
                self.skip_lf = part.last() == Some(&b'\r');
                if self.consume_line(&mut consume)? {
                    return Ok(true);
                }
            } else {
                append_response_bytes(&mut self.line, part)?;
            }
        }
        Ok(false)
    }

    fn consume_line(
        &mut self,
        consume: &mut impl FnMut(&str) -> Result<bool, TranslateError>,
    ) -> Result<bool, TranslateError> {
        let line = std::str::from_utf8(&self.line)
            .map_err(|_| TranslateError::Message("流式响应包含无效的 UTF-8 文本。".into()))?;
        let line = if std::mem::take(&mut self.first_line) {
            line.strip_prefix('\u{feff}').unwrap_or(line)
        } else {
            line
        };
        if line.is_empty() {
            self.line.clear();
            return self.dispatch(consume);
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        if field == "data" {
            let value = value.strip_prefix(' ').unwrap_or(value);
            if self.data.len() + value.len() + 1 > MAX_MODEL_RESPONSE_BYTES {
                return Err(TranslateError::Message("响应体积过大，已停止生成。".into()));
            }
            self.data.push_str(value);
            self.data.push('\n');
        }
        self.line.clear();
        Ok(false)
    }

    fn dispatch(
        &mut self,
        consume: &mut impl FnMut(&str) -> Result<bool, TranslateError>,
    ) -> Result<bool, TranslateError> {
        if self.data.is_empty() {
            return Ok(false);
        }
        self.data.pop();
        let done = consume(&self.data)?;
        self.data.clear();
        Ok(done)
    }

    fn finish(
        &mut self,
        mut consume: impl FnMut(&str) -> Result<bool, TranslateError>,
    ) -> Result<bool, TranslateError> {
        // Some compatible services close immediately after the final data line.
        if !self.line.is_empty() && self.consume_line(&mut consume)? {
            return Ok(true);
        }
        self.dispatch(&mut consume)
    }
}

fn process_sse_event(
    provider: &str,
    data: &str,
    text: &mut String,
    filter: &mut ThinkFilter,
    finish: &mut Option<String>,
    emit: &StreamCallback<'_>,
) -> Result<bool, TranslateError> {
    let data = data.trim();
    if data == "[DONE]" {
        return Ok(true);
    }
    if data.is_empty() {
        return Ok(false);
    }
    let value: Value = serde_json::from_str(data)
        .map_err(|e| TranslateError::Message(format!("{provider}: 流式响应格式无效（{e}）")))?;
    if let Some(err) = value.get("error") {
        return Err(TranslateError::Message(format!(
            "{provider}: {}",
            err.get("message")
                .and_then(Value::as_str)
                .unwrap_or("服务返回错误")
        )));
    }
    if let Some(delta) = extract_json_chat(&value) {
        let clean = filter.push(&delta);
        push_model_delta(text, clean, emit)?;
    }
    if let Some(reason) = finish_reason(&value) {
        *finish = Some(reason);
    }
    Ok(false)
}

/// Append one filtered model delta to the clean transcript and emit it with a
/// contiguous byte offset. Thinking drafts never reach `text` or the callback.
fn push_model_delta(
    text: &mut String,
    delta: String,
    emit: &StreamCallback<'_>,
) -> Result<(), TranslateError> {
    if delta.is_empty() {
        return Ok(());
    }
    if text.len() + delta.len() > super::MAX_RESULT_BYTES {
        return Err(TranslateError::Message("译文过长，已停止生成。".into()));
    }
    let offset = text.len();
    text.push_str(&delta);
    emit(offset, delta);
    Ok(())
}

fn model_client(url: &reqwest::Url) -> Result<reqwest::Client, TranslateError> {
    // Local model requests must reach the machine hosting the app, even with a system proxy.
    let loopback = url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if !loopback {
        return client();
    }
    static LOCAL: OnceLock<Result<reqwest::Client, reqwest::Error>> = OnceLock::new();
    LOCAL
        .get_or_init(|| reqwest::Client::builder().no_proxy().build())
        .as_ref()
        .cloned()
        .map_err(|e| TranslateError::Message(format!("无法连接本地模型：{e}")))
}

struct ChatCompletion {
    text: String,
    thinking: Option<String>,
}

async fn chat_completion(
    provider: &str,
    endpoint: &str,
    api_key: Option<&str>,
    source: &str,
    payload: Value,
    emit: &StreamCallback<'_>,
) -> Result<ChatCompletion, TranslateError> {
    let url = reqwest::Url::parse(endpoint)
        .map_err(|_| TranslateError::Message("翻译服务接口地址无效。".into()))?;
    let mut request = model_client(&url)?
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .json(&payload);
    if let Some(key) = api_key {
        request = request.bearer_auth(key);
    }
    let response = tokio::time::timeout(Duration::from_secs(30), request.send())
        .await
        .map_err(|_| timeout_error())?
        .map_err(|e| TranslateError::Message(format!("{provider}: 网络请求失败（{e}）")))?;

    if !response.status().is_success() {
        let status = response.status();
        let mut body = Vec::new();
        let preview_bytes = STATUS_DETAIL_CHARS * 4;
        let mut stream = response.bytes_stream();
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            while body.len() < preview_bytes
                && let Some(Ok(bytes)) = stream.next().await
            {
                let take = bytes.len().min(preview_bytes - body.len());
                body.extend_from_slice(&bytes[..take]);
            }
        })
        .await;
        return Err(status_error(
            provider,
            status,
            &String::from_utf8_lossy(&body),
        ));
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut sse: Option<bool> = if content_type.contains("text/event-stream") {
        Some(true)
    } else if content_type.contains("application/json") {
        Some(false)
    } else {
        None
    };

    let mut stream = response.bytes_stream();
    let mut buffer: Vec<u8> = Vec::new();
    let mut decoder = SseDecoder::new();
    let mut text = String::new();
    let mut filter = ThinkFilter::new();
    let mut thinking: Option<String> = None;
    let mut finish: Option<String> = None;
    let mut done = false;

    while !done {
        let next = tokio::time::timeout(Duration::from_secs(45), stream.next()).await;
        let item = match next {
            Ok(Some(item)) => item,
            Ok(None) => break,
            Err(_) => return Err(timeout_error()),
        };
        let bytes =
            item.map_err(|e| TranslateError::Message(format!("{provider}: 读取响应失败（{e}）")))?;
        let mut chunk = bytes.as_ref();
        if sse.is_none() {
            let first = chunk
                .iter()
                .position(|byte| !byte.is_ascii_whitespace())
                .unwrap_or(chunk.len());
            append_response_bytes(&mut buffer, &chunk[..first])?;
            chunk = &chunk[first..];
            let Some(first) = chunk.first() else {
                continue;
            };
            sse = Some(*first != b'{');
            buffer.clear();
        }
        if sse == Some(true) {
            done = decoder.push(chunk, |data| {
                process_sse_event(provider, data, &mut text, &mut filter, &mut finish, emit)
            })?;
        } else {
            append_response_bytes(&mut buffer, chunk)?;
        }
    }

    if sse == Some(true) && !done {
        done = decoder.finish(|data| {
            process_sse_event(provider, data, &mut text, &mut filter, &mut finish, emit)
        })?;
    }
    if sse == Some(true) {
        let tail = filter.finish();
        push_model_delta(&mut text, tail, emit)?;
        thinking = filter.thinking().map(str::to_owned);
    }
    if sse == Some(true) && !done && finish.as_deref().is_none_or(str::is_empty) {
        return Err(TranslateError::Message(format!(
            "{provider}: 译文传输未完成，请重试。"
        )));
    }

    if sse != Some(true) {
        let value: Value = serde_json::from_slice(&buffer)
            .map_err(|e| TranslateError::Message(format!("{provider}: 无法解析响应（{e}）")))?;
        if let Some(err) = value.get("error") {
            return Err(TranslateError::Message(format!(
                "{provider}: {}",
                err.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("服务返回错误")
            )));
        }
        if let Some(content) = extract_json_chat(&value) {
            let (body, captured) = split_thinking_blocks(&content);
            text = body;
            thinking = captured;
        }
        if let Some(reason) = finish_reason(&value) {
            finish = Some(reason);
        }
    }

    if let Some(reason) = finish {
        match reason.as_str() {
            "length" => {
                return Err(TranslateError::Message(
                    "译文被截断，请缩短原文后重试。".into(),
                ));
            }
            "content_filter" => {
                return Err(TranslateError::Message(
                    "译文被服务拦截，请修改原文后重试。".into(),
                ));
            }
            "stop" | "eos" | "" => {}
            _ => {
                return Err(TranslateError::Message("未完成翻译，请重试。".into()));
            }
        }
    }

    let cleaned = clean_openai_text(&text, source);
    if cleaned.is_empty() {
        return Err(TranslateError::Message("未返回译文。".into()));
    }
    Ok(ChatCompletion {
        text: cleaned,
        thinking: thinking
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty()),
    })
}

async fn index_translate(
    req: ModelRequest<'_>,
    settings: &Settings,
    emit: &StreamCallback<'_>,
) -> Result<ProviderResult, TranslateError> {
    let prompt = match req {
        ModelRequest::Translate(request) => index_translate_prompt(request, settings),
        ModelRequest::Refine(request) => index_refine_prompt(request, settings),
    };
    let model = Service::IndexTranslate.model_name(&settings.services.index_translate.model);
    let payload = json!({
        "model": model,
        "messages": [{"role":"user","content":prompt}],
        "temperature": 0,
        "stream": true,
        "chat_template_kwargs": {"enable_thinking": false}
    });
    let completion = chat_completion(
        "Bilibili",
        "https://index-translate.bilibili.com/v1/chat/completions",
        None,
        req.source(),
        payload,
        emit,
    )
    .await?;
    Ok(ProviderResult {
        text: completion.text,
        thinking: completion.thinking,
        ..Default::default()
    })
}

async fn openai(
    service: Service,
    req: ModelRequest<'_>,
    settings: &Settings,
    creds: &Credentials,
    emit: &StreamCallback<'_>,
) -> Result<ProviderResult, TranslateError> {
    let (api, key) = openai_config(service, settings, creds)?;
    let endpoint = api.endpoint().map_err(TranslateError::Message)?;
    let model = service.model_name(&api.model);
    if model.is_empty() {
        return Err(TranslateError::Message("请填写模型名称。".into()));
    }
    let payload = json!({
        "model": model,
        "messages": req.messages(settings),
        "temperature": 0.1,
        "stream": true
    });
    let completion = chat_completion(
        service.label(&settings.services),
        endpoint.as_str(),
        (!key.is_empty()).then_some(key.as_str()),
        req.source(),
        payload,
        emit,
    )
    .await?;
    Ok(ProviderResult {
        text: completion.text,
        thinking: completion.thinking,
        ..Default::default()
    })
}

fn openai_config<'a>(
    service: Service,
    settings: &'a Settings,
    creds: &Credentials,
) -> Result<(&'a crate::config::OpenAISettings, String), TranslateError> {
    match service {
        Service::OpenAI => Ok((&settings.services.openai, creds.get(keys::OPENAI_KEY))),
        Service::Custom(id) => settings
            .services
            .custom
            .iter()
            .find(|s| s.id == id)
            .map(|s| (&s.api, creds.get(&service.name())))
            .ok_or_else(|| TranslateError::Message("自定义翻译服务已移除。".into())),
        _ => Err(TranslateError::Message("该服务不支持获取模型列表。".into())),
    }
}

pub async fn list_openai_models(
    service: Service,
    settings: &Settings,
    creds: &Credentials,
) -> Result<Vec<String>, String> {
    #[derive(serde::Deserialize)]
    struct Model {
        id: String,
    }
    #[derive(serde::Deserialize)]
    struct Models {
        data: Vec<Model>,
    }

    let (api, key) = openai_config(service, settings, creds).map_err(|e| e.user_message())?;
    let endpoint = api.models_endpoint()?;
    let mut request = model_client(&endpoint)
        .map_err(|e| e.user_message())?
        .get(endpoint)
        .timeout(Duration::from_secs(15));
    if !key.is_empty() {
        request = request.bearer_auth(key);
    }
    let response = request
        .send()
        .await
        .map_err(|e| format!("获取模型失败：{}", e.without_url()))?;
    let status = response.status();
    if !status.is_success() {
        return Err(match status.as_u16() {
            404 | 405 => "此接口未提供模型列表，可手动填写模型名。".into(),
            _ => status_error("获取模型", status, "").user_message(),
        });
    }
    let result: Models = crate::http_body::read_json(response)
        .await
        .map_err(|error| format!("模型列表读取失败，需要 data 数组和模型 id：{error}"))?;
    let mut models: Vec<_> = result
        .data
        .into_iter()
        .map(|m| m.id.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    models.sort_unstable();
    models.dedup();
    if models.is_empty() {
        return Err("接口未返回可用模型。".into());
    }
    Ok(models)
}

async fn siliconflow(
    req: ModelRequest<'_>,
    settings: &Settings,
    key: &str,
    emit: &StreamCallback<'_>,
) -> Result<ProviderResult, TranslateError> {
    let model = Service::SiliconFlow.model_name(&settings.services.siliconflow.model);
    let default_model = crate::config::SILICONFLOW_MODEL;
    let messages = if model.trim_start_matches("Pro/") == default_model {
        vec![ChatMessage {
            role: "user".into(),
            content: match req {
                ModelRequest::Translate(request) => hunyuan_prompt(request, settings),
                ModelRequest::Refine(request) => hunyuan_refine_prompt(request, settings),
            },
        }]
    } else {
        req.messages(settings)
    };
    let mut payload = json!({
        "model": model,
        "messages": messages,
        "temperature": 0.1,
        "stream": true
    });
    if model.trim_start_matches("Pro/").starts_with("Qwen/Qwen3") {
        payload["enable_thinking"] = json!(false);
    }
    let completion = chat_completion(
        "硅基流动",
        "https://api.siliconflow.cn/v1/chat/completions",
        Some(key),
        req.source(),
        payload,
        emit,
    )
    .await?;
    Ok(ProviderResult {
        text: completion.text,
        thinking: completion.thinking,
        ..Default::default()
    })
}

async fn zhipu(
    req: ModelRequest<'_>,
    settings: &Settings,
    key: &str,
    emit: &StreamCallback<'_>,
) -> Result<ProviderResult, TranslateError> {
    let model = Service::Zhipu.model_name(&settings.services.zhipu.model);
    let mut payload = json!({
        "model": model,
        "messages": req.messages(settings),
        "temperature": 0.1,
        "stream": true
    });
    if model.starts_with("glm-4.5") || model.starts_with("glm-4.6") || model.starts_with("glm-4.7")
    {
        payload["thinking"] = json!({"type": "disabled"});
    }
    let completion = chat_completion(
        "智谱",
        "https://open.bigmodel.cn/api/paas/v4/chat/completions",
        Some(key),
        req.source(),
        payload,
        emit,
    )
    .await?;
    Ok(ProviderResult {
        text: completion.text,
        thinking: completion.thinking,
        ..Default::default()
    })
}

async fn google(req: &Request) -> Result<ProviderResult, TranslateError> {
    let source = languages::source_for_provider("google", &req.source_lang);
    let target = languages::for_provider("google", &req.target_lang);
    let want_dict = !req.translation_only
        && (dictionary::is_english_word_query(&req.text)
            || dictionary::is_short_cjk_word_query(&req.text));
    let mut params = vec![
        ("client", "gtx"),
        ("dt", "t"),
        ("sl", source.as_str()),
        ("tl", target.as_str()),
        ("q", req.text.as_str()),
    ];
    if want_dict {
        params.push(("dt", "bd"));
    }
    let url = reqwest::Url::parse_with_params(
        "https://translate.googleapis.com/translate_a/single",
        &params,
    )
    .map_err(|e| TranslateError::Message(format!("Google: {e}")))?;
    let response = client()?
        .get(url)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                timeout_error()
            } else {
                TranslateError::Message("Google: 网络不可达（可能需要代理）".into())
            }
        })?;
    if !response.status().is_success() {
        let status = response.status();
        return Err(TranslateError::Message(format!(
            "Google: 服务返回错误（HTTP {status}）"
        )));
    }
    let value: Value = crate::http_body::read_json(response).await.map_err(|e| {
        if e.is_timeout() {
            timeout_error()
        } else {
            TranslateError::Message(format!("Google: 无法解析响应（{e}）"))
        }
    })?;
    let mut text = String::new();
    if let Some(items) = value.get(0).and_then(Value::as_array) {
        for item in items {
            if let Some(part) = item.get(0).and_then(Value::as_str) {
                text.push_str(part);
            }
        }
    }
    let detected = value
        .get(2)
        .and_then(Value::as_str)
        .map(|s| languages::from_detected("google", s))
        .unwrap_or_default();

    let mut dict_entry = None;
    if want_dict && let Some(bd_groups) = value.get(1).and_then(Value::as_array) {
        let mut pos_items = Vec::new();
        let mut lines = Vec::new();
        for group in bd_groups {
            let raw_pos = group.get(0).and_then(Value::as_str).unwrap_or("");
            let pos = normalize_pos_tag(raw_pos);
            if let Some(terms) = group.get(1).and_then(Value::as_array) {
                let words: Vec<&str> = terms.iter().filter_map(Value::as_str).take(6).collect();
                if !words.is_empty() {
                    let joined = words.join("，");
                    lines.push(if pos.is_empty() {
                        joined.clone()
                    } else {
                        format!("{pos} {joined}")
                    });
                    pos_items.push(PosItem::simple(pos, joined));
                }
            }
        }
        if !pos_items.is_empty() {
            let entry = DictionaryEntry {
                headword: dictionary::clean_lookup_word(&req.text).to_owned(),
                meanings: lines.join("\n"),
                pos_items,
                ..Default::default()
            };
            if text.is_empty() {
                text = entry.display_text();
            }
            dict_entry = Some(entry);
        }
    }

    if text.is_empty() {
        return Err(TranslateError::Message("Google: 未返回译文。".into()));
    }
    Ok(ProviderResult {
        text,
        detected_lang: detected,
        dictionary: dict_entry,
        thinking: None,
    })
}

fn deepl_request(req: &Request, key: &str) -> Result<reqwest::RequestBuilder, TranslateError> {
    let host = if key.trim_end().ends_with(":fx") {
        "https://api-free.deepl.com"
    } else {
        "https://api.deepl.com"
    };
    let mut form = vec![
        ("text".to_string(), req.text.clone()),
        (
            "target_lang".to_string(),
            languages::for_provider("deepl", &req.target_lang).to_uppercase(),
        ),
    ];
    if !req.source_lang.is_empty() && req.source_lang != "auto" {
        let source = match req.source_lang.as_str() {
            "en" => "EN".to_string(),
            "pt" => "PT".to_string(),
            "zh-HANS" => "ZH".to_string(),
            other => other.to_uppercase(),
        };
        form.push(("source_lang".to_string(), source));
    }

    Ok(client()?
        .post(format!("{host}/v2/translate"))
        .header(
            reqwest::header::AUTHORIZATION,
            ["DeepL-Auth-Key", key].join(" "),
        )
        .form(&form)
        .timeout(Duration::from_secs(20)))
}

async fn deepl(req: &Request, key: &str) -> Result<ProviderResult, TranslateError> {
    let mut last_error = None;
    for attempt in 0..3 {
        let response = deepl_request(req, key)?.send().await;
        let response = match response {
            Ok(r) => r,
            Err(e) => {
                last_error = Some(TranslateError::Message(format!(
                    "DeepL: 网络请求失败（{e}）"
                )));
                break;
            }
        };
        let status = response.status();
        if (status.as_u16() == 429 || status.as_u16() == 529) && attempt < 2 {
            let retry = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(1)
                .min(30);
            tokio::time::sleep(Duration::from_secs(retry)).await;
            continue;
        }
        if !status.is_success() {
            let body = crate::http_body::error_detail(response).await;
            if status.as_u16() == 456 {
                return Err(TranslateError::Quota);
            }
            return Err(status_error("DeepL", status, &body));
        }
        let value: Value = crate::http_body::read_json(response)
            .await
            .map_err(|e| TranslateError::Message(format!("DeepL: 无法解析响应（{e}）")))?;
        let text = value
            .pointer("/translations/0/text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let detected = value
            .pointer("/translations/0/detected_source_language")
            .and_then(Value::as_str)
            .map(|s| languages::from_detected("deepl", s))
            .unwrap_or_default();
        if text.is_empty() {
            return Err(TranslateError::Message("DeepL: 未返回译文。".into()));
        }
        return Ok(ProviderResult {
            text,
            detected_lang: detected,
            dictionary: None,
            thinking: None,
        });
    }
    Err(last_error.unwrap_or(TranslateError::Message("DeepL: 请求失败。".into())))
}

fn to_base36(mut n: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap()
}

fn md5_hex(text: &str) -> String {
    hex::encode(Md5::digest(text.as_bytes()))
}

async fn baidu(req: &Request, appid: &str, secret: &str) -> Result<ProviderResult, TranslateError> {
    static NEXT_ALLOWED: Mutex<Option<Instant>> = Mutex::new(None);
    let now = Instant::now();
    let scheduled = {
        let mut guard = NEXT_ALLOWED.lock().unwrap();
        let at = match *guard {
            Some(next) if next > now => next,
            _ => now,
        };
        *guard = Some(at + Duration::from_millis(1050));
        at
    };
    if scheduled > now {
        tokio::time::sleep(scheduled - now).await;
    }

    let salt = to_base36(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64,
    );
    let sign = md5_hex(&format!("{appid}{}{salt}{secret}", req.text));
    let from = languages::source_for_provider("baidu", &req.source_lang);
    let to = languages::for_provider("baidu", &req.target_lang);
    let form = [
        ("q", req.text.as_str()),
        ("from", from.as_str()),
        ("to", to.as_str()),
        ("appid", appid),
        ("salt", salt.as_str()),
        ("sign", sign.as_str()),
    ];
    let response = client()?
        .post("https://fanyi-api.baidu.com/api/trans/vip/translate")
        .form(&form)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| TranslateError::Message(format!("百度: 网络请求失败（{e}）")))?;
    if !response.status().is_success() {
        let status = response.status();
        return Err(status_error("百度", status, ""));
    }
    let value: Value = crate::http_body::read_json(response)
        .await
        .map_err(|e| TranslateError::Message(format!("百度: 无法解析响应（{e}）")))?;
    if let Some(code) = value.get("error_code").and_then(Value::as_str) {
        return Err(match code {
            "52001" => TranslateError::Message("百度: 请求超时，请重试。".into()),
            "52002" => TranslateError::Message("百度: 服务暂不可用。".into()),
            "52003" => TranslateError::Auth,
            "54001" => TranslateError::Auth,
            "54003" => TranslateError::Message("请求过于频繁，请稍后重试。".into()),
            "54004" => TranslateError::Quota,
            "58002" => TranslateError::Access,
            "58003" => TranslateError::Access,
            _ => TranslateError::Message(format!("百度: 错误码 {code}")),
        });
    }
    let mut parts = Vec::new();
    if let Some(items) = value.get("trans_result").and_then(Value::as_array) {
        for item in items {
            if let Some(dst) = item.get("dst").and_then(Value::as_str) {
                parts.push(dst.to_string());
            }
        }
    }
    let text = parts.join("\n");
    if text.is_empty() {
        return Err(TranslateError::Message("百度: 未返回译文。".into()));
    }
    let detected = value
        .get("from")
        .and_then(Value::as_str)
        .map(|s| languages::from_detected("baidu", s))
        .unwrap_or_default();
    Ok(ProviderResult {
        text,
        detected_lang: detected,
        dictionary: None,
        thinking: None,
    })
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn utc_parts(secs: i64) -> (i32, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    (year, month, day, rem / 3600, (rem % 3600) / 60, rem % 60)
}

fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    ((y + if m <= 2 { 1 } else { 0 }) as i32, m as u32, d as u32)
}

fn tencent_request(
    req: &Request,
    secret_id: &str,
    secret_key: &str,
) -> Result<reqwest::RequestBuilder, TranslateError> {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (year, month, day, ..) = utc_parts(timestamp as i64);
    let date = format!("{year:04}-{month:02}-{day:02}");
    let payload = json!({
        "Source": languages::source_for_provider("tencent", &req.source_lang),
        "Target": languages::for_provider("tencent", &req.target_lang),
        "ProjectId": 0,
        "SourceText": req.text
    });
    let body = serde_json::to_string(&payload).unwrap();
    let canonical = format!(
        "POST\n/\n\ncontent-type:application/json; charset=utf-8\nhost:tmt.tencentcloudapi.com\nx-tc-action:texttranslate\n\ncontent-type;host;x-tc-action\n{}",
        sha256_hex(body.as_bytes())
    );
    let scope = format!("{date}/tmt/tc3_request");
    let string_to_sign = format!(
        "TC3-HMAC-SHA256\n{timestamp}\n{scope}\n{}",
        sha256_hex(canonical.as_bytes())
    );
    let secret_date = hmac_sha256(format!("TC3{secret_key}").as_bytes(), date.as_bytes());
    let secret_service = hmac_sha256(&secret_date, b"tmt");
    let secret_signing = hmac_sha256(&secret_service, b"tc3_request");
    let signature = hex::encode(hmac_sha256(&secret_signing, string_to_sign.as_bytes()));
    let authorization = format!(
        "TC3-HMAC-SHA256 Credential={secret_id}/{scope}, SignedHeaders=content-type;host;x-tc-action, Signature={signature}"
    );
    Ok(client()?
        .post("https://tmt.tencentcloudapi.com")
        .header("Content-Type", "application/json; charset=utf-8")
        .header("X-TC-Action", "TextTranslate")
        .header("X-TC-Version", "2018-03-21")
        .header("X-TC-Region", "ap-guangzhou")
        .header("X-TC-Timestamp", timestamp.to_string())
        .header("Authorization", authorization)
        .timeout(Duration::from_secs(20))
        .body(body))
}

async fn tencent(
    req: &Request,
    secret_id: &str,
    secret_key: &str,
) -> Result<ProviderResult, TranslateError> {
    let response = tencent_request(req, secret_id, secret_key)?
        .send()
        .await
        .map_err(|e| TranslateError::Message(format!("腾讯云: 网络请求失败（{e}）")))?;
    if !response.status().is_success() {
        let status = response.status();
        let body = crate::http_body::error_detail(response).await;
        return Err(status_error("腾讯云", status, &body));
    }
    let value: Value = crate::http_body::read_json(response)
        .await
        .map_err(|e| TranslateError::Message(format!("腾讯云: 无法解析响应（{e}）")))?;
    parse_tencent_response(&value)
}

fn parse_tencent_response(value: &Value) -> Result<ProviderResult, TranslateError> {
    if let Some(error) = value
        .pointer("/Response/Error/Code")
        .and_then(Value::as_str)
    {
        return Err(match error {
            "AuthFailure" | "UnauthorizedOperation" => TranslateError::Auth,
            "LimitExceeded" | "RequestLimitExceeded" => {
                TranslateError::Message("请求过于频繁，请稍后重试。".into())
            }
            other => TranslateError::Message(format!("腾讯云: {other}")),
        });
    }
    let text = value
        .pointer("/Response/TargetText")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if text.is_empty() {
        return Err(TranslateError::Message("腾讯云: 未返回译文。".into()));
    }
    let detected = value
        .pointer("/Response/Source")
        .and_then(Value::as_str)
        .map(|s| languages::from_detected("tencent", s))
        .unwrap_or_default();
    Ok(ProviderResult {
        text,
        detected_lang: detected,
        dictionary: None,
        thinking: None,
    })
}

fn youdao_input(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= 20 {
        text.to_string()
    } else {
        let prefix: String = chars.iter().take(10).collect();
        let suffix: String = chars.iter().skip(chars.len() - 10).collect();
        format!("{prefix}{}{suffix}", chars.len())
    }
}

async fn youdao(
    req: &Request,
    app_key: &str,
    secret: &str,
) -> Result<ProviderResult, TranslateError> {
    let salt = to_base36(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64,
    );
    let curtime = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .to_string();
    let input = youdao_input(&req.text);
    let sign = sha256_hex(format!("{app_key}{input}{salt}{curtime}{secret}").as_bytes());
    let from = languages::source_for_provider("youdao", &req.source_lang);
    let to = languages::for_provider("youdao", &req.target_lang);
    let form = [
        ("q", req.text.as_str()),
        ("from", from.as_str()),
        ("to", to.as_str()),
        ("appKey", app_key),
        ("salt", salt.as_str()),
        ("sign", sign.as_str()),
        ("signType", "v3"),
        ("curtime", curtime.as_str()),
    ];
    let response = client()?
        .post("https://openapi.youdao.com/api")
        .form(&form)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| TranslateError::Message(format!("有道: 网络请求失败（{e}）")))?;
    if !response.status().is_success() {
        let status = response.status();
        return Err(status_error("有道", status, ""));
    }
    let value: Value = crate::http_body::read_json(response)
        .await
        .map_err(|e| TranslateError::Message(format!("有道: 无法解析响应（{e}）")))?;
    if let Some(code) = value.get("errorCode").and_then(Value::as_str)
        && code != "0"
    {
        return Err(match code {
            "103" | "108" | "110" | "111" => TranslateError::Auth,
            "112" => TranslateError::Quota,
            "411" | "412" => TranslateError::Message("请求过于频繁，请稍后重试。".into()),
            other => TranslateError::Message(format!("有道: 错误码 {other}")),
        });
    }
    let mut parts = Vec::new();
    if let Some(items) = value.get("translation").and_then(Value::as_array) {
        for item in items {
            if let Some(s) = item.as_str() {
                parts.push(s.to_string());
            }
        }
    }
    let text = parts.join("\n");
    if text.is_empty() {
        return Err(TranslateError::Message("有道: 未返回译文。".into()));
    }
    let mut dict_entry = None;
    if !req.translation_only
        && let Some(basic) = value.get("basic")
        && let Some(explains) = basic.get("explains").and_then(Value::as_array)
    {
        let lines: Vec<&str> = explains
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !lines.is_empty() {
            let meanings = lines.join("\n");
            let mut word_forms = Vec::new();
            if let Some(wfs) = basic.get("wfs").and_then(Value::as_array) {
                for wf in wfs {
                    let inner = wf.get("wf").unwrap_or(wf);
                    let name = inner
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let val = inner
                        .get("value")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    if !name.is_empty() && !val.is_empty() {
                        word_forms.push((name.to_owned(), val.to_owned()));
                    }
                }
            }
            dict_entry = Some(DictionaryEntry {
                headword: dictionary::clean_lookup_word(&req.text).to_owned(),
                pos_items: parse_pos_items(&meanings),
                meanings,
                phonetic: basic
                    .get("phonetic")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                uk_phonetic: basic
                    .get("uk-phonetic")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                us_phonetic: basic
                    .get("us-phonetic")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                word_forms,
                metadata: parse_youdao_meta(basic, &value),
                ..Default::default()
            });
        }
    }

    let detected = value
        .get("l")
        .and_then(Value::as_str)
        .and_then(|l| l.split('2').next())
        .map(|s| languages::from_detected("youdao", s))
        .unwrap_or_default();
    Ok(ProviderResult {
        text,
        detected_lang: detected,
        dictionary: dict_entry,
        thinking: None,
    })
}

/// Public web-frontend signing parameters used by `fanyi.youdao.com` and `dict.youdao.com`.
/// Users may optionally override either value in Settings without waiting for a release.
const DEFAULT_YOUDAO_WEB_KEY: &str = "asdjnjfenknafdfsdfsd";
const DEFAULT_YOUDAO_WEB_DICT_KEY: &str = "Mk6hqtUp33DGGtoS63tTJbMUYjRrG1Lu";

fn resolve_youdao_web_keys<'a>(
    configured_web_key: &'a str,
    configured_dict_key: &'a str,
) -> (&'a str, &'a str) {
    let web_key = match configured_web_key.trim() {
        "" => DEFAULT_YOUDAO_WEB_KEY,
        custom => custom,
    };
    let dict_key = match configured_dict_key.trim() {
        "" => DEFAULT_YOUDAO_WEB_DICT_KEY,
        custom => custom,
    };
    (web_key, dict_key)
}

fn youdao_web_base_params(key_id: &str, key: &str) -> Vec<(String, String)> {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .to_string();
    let sign = md5_hex(&format!(
        "client=fanyideskweb&mysticTime={ts}&product=webfanyi&key={key}"
    ));
    vec![
        ("client".into(), "fanyideskweb".into()),
        ("product".into(), "webfanyi".into()),
        ("appVersion".into(), "1.0.0".into()),
        ("vendor".into(), "web".into()),
        ("pointParam".into(), "client,mysticTime,product".into()),
        ("keyfrom".into(), "fanyi.web".into()),
        ("keyid".into(), key_id.into()),
        ("mysticTime".into(), ts),
        ("sign".into(), sign),
    ]
}

fn youdao_aes_decrypt(
    encoded: &str,
    aes_key: &str,
    aes_iv: &str,
) -> Result<String, TranslateError> {
    let data = URL_SAFE_NO_PAD
        .decode(encoded.trim_end_matches('='))
        .map_err(|e| TranslateError::Message(format!("有道网页: 解码失败（{e}）")))?;
    let key = hex::decode(md5_hex(aes_key))
        .map_err(|e| TranslateError::Message(format!("有道网页: 密钥格式异常（{e}）")))?;
    let iv = hex::decode(md5_hex(aes_iv))
        .map_err(|e| TranslateError::Message(format!("有道网页: IV 格式异常（{e}）")))?;
    let cipher = cbc::Decryptor::<aes::Aes128>::new_from_slices(&key, &iv)
        .map_err(|e| TranslateError::Message(format!("有道网页: 解密初始化失败（{e}）")))?;
    let mut buffer = data;
    let plain = cipher
        .decrypt_padded_mut::<Pkcs7>(&mut buffer)
        .map_err(|_| TranslateError::Message("有道网页: 解密失败。".into()))?;
    String::from_utf8(plain.to_vec())
        .map_err(|e| TranslateError::Message(format!("有道网页: 响应不是有效文本（{e}）")))
}

#[derive(Clone)]
struct YoudaoWebKeys {
    credential_hash: String,
    secret_key: String,
    aes_key: String,
    aes_iv: String,
    fetched_at: Instant,
}

fn youdao_web_client() -> Result<reqwest::Client, TranslateError> {
    struct CachedClient {
        proxy: Option<String>,
        client: Result<reqwest::Client, String>,
    }
    static CLIENT: OnceLock<Mutex<CachedClient>> = OnceLock::new();
    let proxy = crate::platform::system_proxy_url();
    let build = |proxy: &Option<String>| {
        let builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(15))
            .user_agent(USER_AGENT)
            .cookie_store(true);
        crate::http_client::build(builder, proxy.as_deref())
            .map_err(|e| format!("有道网页: 初始化失败（{e}）"))
    };
    let cache = CLIENT.get_or_init(|| {
        Mutex::new(CachedClient {
            proxy: proxy.clone(),
            client: build(&proxy),
        })
    });
    if let Ok(mut guard) = cache.lock() {
        if guard.proxy != proxy || guard.client.is_err() {
            guard.proxy = proxy.clone();
            guard.client = build(&proxy);
        }
        return guard.client.clone().map_err(TranslateError::Message);
    }
    build(&proxy).map_err(TranslateError::Message)
}

async fn get_youdao_web_keys(
    http: &reqwest::Client,
    bootstrap_key: &str,
    force_refresh: bool,
) -> Result<YoudaoWebKeys, TranslateError> {
    static KEYS: tokio::sync::Mutex<Option<YoudaoWebKeys>> = tokio::sync::Mutex::const_new(None);
    let mut guard = KEYS.lock().await;
    let credential_hash = sha256_hex(bootstrap_key.as_bytes());
    if !force_refresh
        && let Some(cached) = guard.as_ref()
        && cached.credential_hash == credential_hash
        && cached.fetched_at.elapsed() < Duration::from_secs(1800)
    {
        return Ok(cached.clone());
    }

    let _ = tokio::time::timeout(
        Duration::from_secs(8),
        http.get("https://fanyi.youdao.com").send(),
    )
    .await;
    let key_params = youdao_web_base_params("webfanyi-key-getter", bootstrap_key);
    let key_response = http
        .get("https://dict.youdao.com/webtranslate/key")
        .query(&key_params)
        .header("Referer", "https://fanyi.youdao.com/")
        .send()
        .await
        .map_err(|e| {
            TranslateError::Message(format!("有道网页: 获取密钥失败（{}）", e.without_url()))
        })?;
    let key_value: Value = crate::http_body::read_json(key_response)
        .await
        .map_err(|e| TranslateError::Message(format!("有道网页: 密钥响应无效（{e}）")))?;
    let data = key_value
        .get("data")
        .ok_or_else(|| TranslateError::Message("有道网页: 未获取到密钥。".into()))?;
    let secret_key = data
        .get("secretKey")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let aes_key = data
        .get("aesKey")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let aes_iv = data
        .get("aesIv")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if secret_key.is_empty() || aes_key.is_empty() || aes_iv.is_empty() {
        return Err(TranslateError::Message("有道网页: 密钥不完整。".into()));
    }
    let keys = YoudaoWebKeys {
        credential_hash,
        secret_key,
        aes_key,
        aes_iv,
        fetched_at: Instant::now(),
    };
    *guard = Some(keys.clone());
    Ok(keys)
}

async fn youdao_web(
    req: &Request,
    bootstrap_key: &str,
    dict_seed: &str,
) -> Result<ProviderResult, TranslateError> {
    let http = youdao_web_client()?;

    let word = dictionary::clean_lookup_word(&req.text);
    let lexical = if req.translation_only || dict_seed.is_empty() {
        None
    } else if req.target_lang == languages::ZH_HANS && dictionary::allows_english_lookup(req) {
        youdao_lookup(&http, word, dict_seed).await.ok()
    } else if req.target_lang == "en" && dictionary::is_short_cjk_word_query(word) {
        youdao_lookup_cjk(&http, word, dict_seed).await.ok()
    } else {
        None
    };
    for attempt in 0..2 {
        let keys = get_youdao_web_keys(&http, bootstrap_key, attempt > 0).await?;
        let mut form = youdao_web_base_params("webfanyi", &keys.secret_key);
        form.push(("i".into(), req.text.clone()));
        form.push((
            "from".into(),
            languages::source_for_provider("youdaoweb", &req.source_lang),
        ));
        form.push((
            "to".into(),
            languages::for_provider("youdaoweb", &req.target_lang),
        ));
        form.push(("dictResult".into(), "false".into()));
        form.push(("domain".into(), "0".into()));
        let response = http
            .post("https://dict.youdao.com/webtranslate")
            .form(&form)
            .header("Referer", "https://fanyi.youdao.com/")
            .send()
            .await
            .map_err(|e| TranslateError::Message(format!("有道网页: 翻译请求失败（{e}）")))?;
        let body = crate::http_body::read_text(response, crate::http_body::TEXT_LIMIT)
            .await
            .map_err(|e| TranslateError::Message(format!("有道网页: 读取响应失败（{e}）")))?;
        let plain = if body.trim_start().starts_with('{') {
            body
        } else {
            match youdao_aes_decrypt(body.trim(), &keys.aes_key, &keys.aes_iv) {
                Ok(text) => text,
                Err(_) if attempt == 0 => continue,
                Err(err) => return Err(err),
            }
        };
        let value: Value = serde_json::from_str(&plain)
            .map_err(|e| TranslateError::Message(format!("有道网页: 响应解析失败（{e}）")))?;
        if let Some(code) = value.get("code") {
            let code_text = code.to_string();
            if code_text != "0" && code_text != "\"0\"" {
                if attempt == 0 {
                    continue;
                }
                return Err(TranslateError::Message(format!(
                    "有道网页: 错误码 {code_text}"
                )));
            }
        }
        let mut paragraph_lines = Vec::new();
        if let Some(rows) = value.get("translateResult").and_then(Value::as_array) {
            for row in rows {
                let mut para = String::new();
                if let Some(items) = row.as_array() {
                    for item in items {
                        if let Some(tgt) = item.get("tgt").and_then(Value::as_str) {
                            para.push_str(tgt);
                        }
                    }
                }
                paragraph_lines.push(para);
            }
        }
        let text = paragraph_lines.join("\n").trim().to_owned();
        if text.is_empty() {
            return Err(TranslateError::Message("有道网页: 未返回译文。".into()));
        }
        let detected = value
            .get("type")
            .and_then(Value::as_str)
            .and_then(|t| t.split('2').next())
            .map(|s| languages::from_detected("youdaoweb", s))
            .unwrap_or_default();
        return Ok(ProviderResult {
            text,
            detected_lang: detected,
            dictionary: lexical,
            thinking: None,
        });
    }
    Err(TranslateError::Message(
        "有道网页: 翻译失败，请重试。".into(),
    ))
}

async fn youdao_jsonapi(
    http: &reqwest::Client,
    word: &str,
    dict_seed: &str,
) -> Result<Value, TranslateError> {
    let word = word.trim();
    let t = (word.chars().count() + "webdict".len()) % 10;
    let sign = md5_hex(&format!(
        "web{word}{t}{dict_seed}{}",
        md5_hex(&format!("{word}webdict"))
    ));
    let t_text = t.to_string();
    let form = [
        ("q", word),
        ("le", "en"),
        ("client", "web"),
        ("t", t_text.as_str()),
        ("sign", sign.as_str()),
        ("keyfrom", "webdict"),
    ];
    let response = http
        .post("https://dict.youdao.com/jsonapi_s?doctype=json&jsonversion=4")
        .form(&form)
        .header("Referer", "https://dict.youdao.com/")
        .send()
        .await
        .map_err(|e| TranslateError::Message(format!("有道词典: 请求失败（{e}）")))?;
    crate::http_body::read_json(response)
        .await
        .map_err(|e| TranslateError::Message(format!("有道词典: 响应解析失败（{e}）")))
}

fn collapse_inline_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn brief_derivative_gloss(raw: &str) -> String {
    let first_line = raw.lines().next().unwrap_or("").trim();
    if first_line.is_empty() {
        return String::new();
    }
    first_line
        .split(['；', ';', '，', ','])
        .map(str::trim)
        .filter(|seg| !seg.is_empty())
        .take(2)
        .collect::<Vec<_>>()
        .join("；")
}

/// Extract structured per-sense definitions, granular `detailPos`, and a primary
/// bilingual example from Youdao `jsonapi_s`'s `/expand_ec/word` payload.
fn parse_youdao_expand_ec(value: &Value) -> (Vec<PosItem>, Vec<String>) {
    let mut pos_items = Vec::new();
    let mut lines = Vec::new();
    let Some(blocks) = value.pointer("/expand_ec/word").and_then(Value::as_array) else {
        return (pos_items, lines);
    };
    for block in blocks {
        let raw_pos = block
            .get("pos")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let Some(trans_list) = block.get("transList").and_then(Value::as_array) else {
            continue;
        };
        let is_note_pos = raw_pos.starts_with('【');
        let pos = if raw_pos.is_empty() || is_note_pos {
            String::new()
        } else {
            normalize_pos_tag(raw_pos)
        };
        let mut senses = Vec::new();
        let mut summary_parts = Vec::new();
        for tr in trans_list {
            let trans = tr.get("trans").and_then(Value::as_str).unwrap_or("").trim();
            if trans.is_empty() {
                continue;
            }
            let meaning = if is_note_pos {
                format!("{raw_pos} {trans}")
            } else {
                trans.to_owned()
            };
            let content = tr.get("content");
            let detail_pos = content
                .and_then(|c| c.get("detailPos"))
                .and_then(Value::as_str)
                .map(|raw| short_detail_pos(raw, &pos))
                .unwrap_or_default();
            let (example_en, example_zh) = content
                .and_then(|c| c.get("sents"))
                .and_then(Value::as_array)
                .and_then(|sents| {
                    sents
                        .iter()
                        .find_map(|s| {
                            let en = collapse_inline_whitespace(
                                s.get("sentOrig").and_then(Value::as_str).unwrap_or(""),
                            );
                            let zh = collapse_inline_whitespace(
                                s.get("sentTrans").and_then(Value::as_str).unwrap_or(""),
                            );
                            (!en.is_empty() && !zh.is_empty()).then_some((en, zh))
                        })
                        .or_else(|| {
                            sents.iter().find_map(|s| {
                                let en = collapse_inline_whitespace(
                                    s.get("sentOrig").and_then(Value::as_str).unwrap_or(""),
                                );
                                (!en.is_empty()).then_some((en, String::new()))
                            })
                        })
                })
                .unwrap_or_default();
            summary_parts.push(meaning.clone());
            senses.push(SenseItem {
                meaning,
                detail_pos,
                example_en,
                example_zh,
            });
        }
        if senses.is_empty() {
            continue;
        }
        let joined = summary_parts.join("；");
        lines.push(if pos.is_empty() {
            joined.clone()
        } else {
            format!("{pos} {joined}")
        });
        pos_items.push(PosItem {
            pos,
            meaning: joined,
            senses,
        });
    }
    (pos_items, lines)
}

fn parse_youdao_derivatives(value: &Value, headword: &str) -> Vec<(String, String)> {
    let mut derivatives = Vec::new();
    let Some(rels) = value.pointer("/rel_word/rels").and_then(Value::as_array) else {
        return derivatives;
    };
    'outer: for rel_wrap in rels {
        let rel = rel_wrap.get("rel").unwrap_or(rel_wrap);
        let pos = normalize_pos_tag(rel.get("pos").and_then(Value::as_str).unwrap_or(""));
        let Some(words) = rel.get("words").and_then(Value::as_array) else {
            continue;
        };
        let mut added_for_pos = 0usize;
        for w in words {
            let wd = w.get("word").and_then(Value::as_str).unwrap_or("").trim();
            if wd.is_empty() || wd.eq_ignore_ascii_case(headword.trim()) {
                continue;
            }
            let brief = brief_derivative_gloss(w.get("tran").and_then(Value::as_str).unwrap_or(""));
            let desc = if brief.is_empty() {
                wd.to_owned()
            } else {
                format!("{wd} {brief}")
            };
            derivatives.push((pos.clone(), desc));
            added_for_pos += 1;
            if derivatives.len() >= 6 {
                break 'outer;
            }
            if added_for_pos >= 2 {
                break;
            }
        }
    }
    derivatives
}

fn text_values(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(text) => Some(text.trim().to_owned()),
                Value::Number(number) => Some(number.to_string()),
                _ => None,
            })
            .filter(|text| !text.is_empty())
            .collect(),
        Some(Value::String(text)) => text
            .split([',', ';', '，', '；', '|', ' '])
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect(),
        Some(Value::Number(number)) => vec![number.to_string()],
        _ => Vec::new(),
    }
}

fn parse_youdao_meta(primary: &Value, root: &Value) -> DictionaryMeta {
    let mut meta = DictionaryMeta::default();
    let containers = [
        Some(primary),
        root.pointer("/ec/word/0"),
        root.pointer("/expand_ec/word/0"),
    ];
    for container in containers.into_iter().flatten() {
        for key in ["collins", "collins_star", "collinsStar", "star"] {
            if let Some(raw) = container.get(key) {
                let parsed = match raw {
                    Value::Number(number) => number.as_u64().map(|n| n as u8),
                    Value::String(text) => text.trim().parse::<u8>().ok(),
                    _ => None,
                };
                if let Some(stars) = parsed.filter(|stars| (1..=5).contains(stars)) {
                    meta.collins = meta.collins.max(stars);
                    break;
                }
            }
        }
        if let Some(raw) = container
            .get("oxford")
            .or_else(|| container.get("is_oxford"))
        {
            meta.oxford |= match raw {
                Value::Bool(flag) => *flag,
                Value::Number(number) => number.as_u64().is_some_and(|value| value > 0),
                Value::String(text) => {
                    let text = text.trim().to_ascii_lowercase();
                    matches!(text.as_str(), "1" | "true" | "yes" | "y")
                }
                _ => false,
            };
        }
        for key in ["exam_type", "examType", "tag", "tags"] {
            for tag in text_values(container.get(key)) {
                for part in tag.split([',', ';', '，', '；', '|', ' ']) {
                    meta.add_exam_tag(part);
                }
            }
        }
        for (key, slot) in [("bnc", 0u8), ("frq", 1u8), ("frequency", 1u8)] {
            if let Some(raw) = container.get(key) {
                let parsed = match raw {
                    Value::Number(number) => number.as_u64().and_then(|n| u32::try_from(n).ok()),
                    Value::String(text) => text.trim().parse::<u32>().ok(),
                    _ => None,
                };
                if let Some(value) = parsed.filter(|value| *value > 0) {
                    if slot == 0 && meta.bnc.is_none() {
                        meta.bnc = Some(value);
                    } else if slot == 1 && meta.frq.is_none() {
                        meta.frq = Some(value);
                    }
                }
            }
        }
    }
    meta
}

fn merge_exchange_forms(entry: &mut DictionaryEntry, exchange: Option<&Value>) {
    let Some(raw) = exchange else {
        return;
    };
    let text = match raw {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("/"),
        _ => return,
    };
    let (base_lemma, forms) = super::parse_exchange_forms(&text);
    if entry.base_lemma.is_none()
        && let Some(base) = base_lemma
        && !base.eq_ignore_ascii_case(&entry.headword)
    {
        entry.base_lemma = Some(base);
    }
    for (label, value) in forms {
        if !entry
            .word_forms
            .iter()
            .any(|(_, existing)| existing.eq_ignore_ascii_case(&value))
        {
            entry.word_forms.push((label, value));
        }
    }
}

async fn youdao_lookup(
    http: &reqwest::Client,
    word: &str,
    dict_seed: &str,
) -> Result<DictionaryEntry, TranslateError> {
    let value = youdao_jsonapi(http, word, dict_seed).await?;
    let word_data = value
        .pointer("/ec/word/0")
        .or_else(|| value.pointer("/ec/word"))
        .ok_or_else(|| TranslateError::Message("有道词典未找到该词条".into()))?;

    let (mut pos_items, mut lines) = parse_youdao_expand_ec(&value);
    if pos_items.is_empty()
        && let Some(items) = word_data.get("trs").and_then(Value::as_array)
    {
        for item in items {
            let raw_pos = item.get("pos").and_then(Value::as_str).unwrap_or("").trim();
            let tran = item
                .get("tran")
                .and_then(Value::as_str)
                .or_else(|| item.pointer("/tr/0/l/i/0").and_then(Value::as_str))
                .unwrap_or("")
                .trim();
            if tran.is_empty() {
                continue;
            }
            if !raw_pos.is_empty() {
                let pos = normalize_pos_tag(raw_pos);
                lines.push(format!("{pos} {tran}"));
                pos_items.push(PosItem::simple(pos, tran));
            } else if let Some((pos, rest)) = super::split_pos_line(tran) {
                lines.push(format!("{pos} {rest}"));
                pos_items.push(PosItem::simple(pos, rest));
            } else {
                lines.push(tran.to_owned());
                pos_items.push(PosItem::simple(String::new(), tran));
            }
        }
    }
    if lines.is_empty() {
        return Err(TranslateError::Message("有道词典未找到该词条".into()));
    }

    let mut word_forms = Vec::new();
    if let Some(wfs) = word_data.get("wfs").and_then(Value::as_array) {
        for wf in wfs {
            let inner = wf.get("wf").unwrap_or(wf);
            let name = inner
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let val = inner
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if !name.is_empty() && !val.is_empty() {
                word_forms.push((name.to_owned(), val.to_owned()));
            }
        }
    }

    let derivatives = parse_youdao_derivatives(&value, word);

    let base_lemma = word_data
        .get("prototype")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case(word.trim()))
        .map(ToOwned::to_owned);

    let metadata = parse_youdao_meta(word_data, &value);
    let mut entry = DictionaryEntry {
        headword: word.trim().to_owned(),
        base_lemma,
        meanings: lines.join("\n"),
        pos_items,
        phonetic: word_data
            .get("phonetic")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        uk_phonetic: word_data
            .get("ukphone")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        us_phonetic: word_data
            .get("usphone")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        word_forms,
        derivatives,
        metadata,
    };
    merge_exchange_forms(&mut entry, word_data.get("exchange"));
    Ok(entry)
}

async fn youdao_lookup_cjk(
    http: &reqwest::Client,
    cjk_word: &str,
    dict_seed: &str,
) -> Result<DictionaryEntry, TranslateError> {
    let value = youdao_jsonapi(http, cjk_word, dict_seed).await?;
    let ce_word = value
        .pointer("/ce/word/0")
        .or_else(|| value.pointer("/ce/word"))
        .ok_or_else(|| TranslateError::Message("有道汉英词典未找到该词条".into()))?;

    let mut by_pos: Vec<(String, Vec<String>)> = Vec::new();
    if let Some(trs) = ce_word.get("trs").and_then(Value::as_array) {
        for item in trs {
            let raw_pos = item
                .get("pos")
                .and_then(Value::as_str)
                .or_else(|| item.pointer("/tr/0/l/pos").and_then(Value::as_str))
                .unwrap_or("")
                .trim();
            let eng = item
                .get("text")
                .and_then(Value::as_str)
                .or_else(|| item.get("tran").and_then(Value::as_str))
                .or_else(|| item.pointer("/tr/0/l/i/1/#text").and_then(Value::as_str))
                .or_else(|| item.pointer("/tr/0/l/i/0/#text").and_then(Value::as_str))
                .unwrap_or("")
                .trim();
            if eng.is_empty() {
                continue;
            }
            let pos = if raw_pos.is_empty() {
                String::new()
            } else {
                normalize_pos_tag(raw_pos)
            };
            if let Some((_, list)) = by_pos.iter_mut().find(|(p, _)| *p == pos) {
                if list.len() < 5 && !list.iter().any(|x| x.eq_ignore_ascii_case(eng)) {
                    list.push(eng.to_owned());
                }
            } else {
                by_pos.push((pos, vec![eng.to_owned()]));
            }
        }
    }

    if by_pos.is_empty() {
        let word = cjk_word.to_owned();
        let result = dictionary::in_background(move || dictionary::lookup_cjk_pos(&word))
            .await
            .map_err(TranslateError::Message)??;
        return result.ok_or_else(|| TranslateError::Message("有道汉英词典未找到该词条".into()));
    }

    let mut pos_items = Vec::new();
    let mut lines = Vec::new();
    for (pos, words) in by_pos {
        let joined = words.join(" / ");
        lines.push(if pos.is_empty() {
            joined.clone()
        } else {
            format!("{pos} {joined}")
        });
        pos_items.push(PosItem::simple(pos, joined));
    }
    let phonetic = ce_word
        .get("phone")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    Ok(DictionaryEntry {
        headword: cjk_word.trim().to_owned(),
        meanings: lines.join("\n"),
        pos_items,
        phonetic,
        ..Default::default()
    })
}

async fn azure(req: &Request, key: &str, region: &str) -> Result<ProviderResult, TranslateError> {
    let mut params = vec![
        ("api-version".to_string(), "3.0".to_string()),
        (
            "to".to_string(),
            languages::for_provider("azure", &req.target_lang),
        ),
    ];
    if !req.source_lang.is_empty() && req.source_lang != "auto" {
        params.push((
            "from".to_string(),
            languages::for_provider("azure", &req.source_lang),
        ));
    }
    let url = reqwest::Url::parse_with_params(
        "https://api.cognitive.microsofttranslator.com/translate",
        &params,
    )
    .map_err(|e| TranslateError::Message(format!("Azure: {e}")))?;
    let mut request = client()?
        .post(url)
        .header("Ocp-Apim-Subscription-Key", key)
        .header("Content-Type", "application/json")
        .json(&json!([{"Text": req.text}]));
    if !region.is_empty() && region != "global" {
        request = request.header("Ocp-Apim-Subscription-Region", region);
    }
    let response = request
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| TranslateError::Message(format!("Azure: 网络请求失败（{e}）")))?;
    let status = response.status();
    if !status.is_success() {
        let body = crate::http_body::error_detail(response).await;
        return Err(match status.as_u16() {
            401 => TranslateError::Auth,
            403 => TranslateError::Quota,
            429 => TranslateError::Message("请求过于频繁，请稍后重试。".into()),
            _ => status_error("Azure", status, &body),
        });
    }
    let value: Value = crate::http_body::read_json(response)
        .await
        .map_err(|e| TranslateError::Message(format!("Azure: 无法解析响应（{e}）")))?;
    let text = value
        .pointer("/0/translations/0/text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if text.is_empty() {
        return Err(TranslateError::Message("Azure: 未返回译文。".into()));
    }
    let detected = value
        .pointer("/0/detectedLanguage/language")
        .and_then(Value::as_str)
        .map(|s| languages::from_detected("azure", s))
        .unwrap_or_default();
    Ok(ProviderResult {
        text,
        detected_lang: detected,
        dictionary: None,
        thinking: None,
    })
}

fn volcengine_string_to_sign(
    x_date: &str,
    date: &str,
    query: &str,
    body_hash: &str,
) -> (String, String) {
    let canonical = format!(
        "POST\n/\n{query}\ncontent-type:application/json\nhost:translate.volcengineapi.com\nx-content-sha256:{body_hash}\nx-date:{x_date}\n\ncontent-type;host;x-content-sha256;x-date\n{body_hash}"
    );
    let scope = format!("{date}/cn-north-1/translate/request");
    let string_to_sign = format!(
        "HMAC-SHA256\n{x_date}\n{scope}\n{}",
        sha256_hex(canonical.as_bytes())
    );
    (scope, string_to_sign)
}

async fn volcengine(
    req: &Request,
    access_key: &str,
    secret_key: &str,
) -> Result<ProviderResult, TranslateError> {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let (year, month, day, hour, minute, second) = utc_parts(timestamp as i64);
    let date = format!("{year:04}{month:02}{day:02}");
    let x_date = format!("{date}T{hour:02}{minute:02}{second:02}Z");
    let mut payload = json!({
        "TargetLanguage": languages::for_provider("volcengine", &req.target_lang),
        "TextList": [req.text]
    });
    if !req.source_lang.is_empty() && req.source_lang != "auto" {
        payload["SourceLanguage"] = json!(languages::for_provider("volcengine", &req.source_lang));
    }
    let body = serde_json::to_string(&payload).unwrap();
    let body_hash = sha256_hex(body.as_bytes());
    let query = "Action=TranslateText&Version=2020-06-01";
    let (scope, string_to_sign) = volcengine_string_to_sign(&x_date, &date, query, &body_hash);
    let k_date = hmac_sha256(secret_key.as_bytes(), date.as_bytes());
    let k_region = hmac_sha256(&k_date, b"cn-north-1");
    let k_service = hmac_sha256(&k_region, b"translate");
    let k_signing = hmac_sha256(&k_service, b"request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));
    let authorization = format!(
        "HMAC-SHA256 Credential={access_key}/{scope}, SignedHeaders=content-type;host;x-content-sha256;x-date, Signature={signature}"
    );
    let response = client()?
        .post("https://translate.volcengineapi.com/?Action=TranslateText&Version=2020-06-01")
        .header("Content-Type", "application/json")
        .header("X-Date", x_date)
        .header("X-Content-Sha256", body_hash)
        .header("Authorization", authorization)
        .timeout(Duration::from_secs(20))
        .body(body)
        .send()
        .await
        .map_err(|e| TranslateError::Message(format!("火山引擎: 网络请求失败（{e}）")))?;
    let status = response.status();
    if !status.is_success() {
        let body = crate::http_body::error_detail(response).await;
        return Err(status_error("火山引擎", status, &body));
    }
    let value: Value = crate::http_body::read_json(response)
        .await
        .map_err(|e| TranslateError::Message(format!("火山引擎: 无法解析响应（{e}）")))?;
    if let Some(meta) = value.pointer("/ResponseMetadata/Error") {
        let code = meta.get("Code").and_then(Value::as_str).unwrap_or("");
        return Err(match code {
            "InvalidAccessKey" | "SignatureDoesNotMatch" | "InvalidCredential" => {
                TranslateError::Auth
            }
            "AccessDenied" => TranslateError::Access,
            "FlowLimitExceeded" => TranslateError::Message("请求过于频繁，请稍后重试。".into()),
            other => TranslateError::Message(format!("火山引擎: {other}")),
        });
    }
    let text = value
        .pointer("/TranslationList/0/Translation")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if text.is_empty() {
        return Err(TranslateError::Message("火山引擎: 未返回译文。".into()));
    }
    let detected = value
        .pointer("/TranslationList/0/DetectedSourceLanguage")
        .and_then(Value::as_str)
        .map(|s| languages::from_detected("volcengine", s))
        .unwrap_or_default();
    Ok(ProviderResult {
        text,
        detected_lang: detected,
        dictionary: None,
        thinking: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_budget_applies_to_lines_and_events_and_resets_after_dispatch() {
        let mut decoder = SseDecoder::new();
        let mut lengths = Vec::new();
        let line = format!("data: {}\n", "a".repeat(MAX_MODEL_RESPONSE_BYTES / 2));
        decoder.push(line.as_bytes(), |_| Ok(false)).unwrap();
        let done = decoder
            .push(b"\ndata: b\r\n\r\ndata: end\n\nunused", |data| {
                lengths.push(data.len());
                Ok(data == "end")
            })
            .unwrap();
        assert!(done && decoder.line.is_empty() && decoder.data.is_empty());
        assert_eq!(lengths, [MAX_MODEL_RESPONSE_BYTES / 2, 1, 3]);
        decoder.push(line.as_bytes(), |_| Ok(false)).unwrap();
        assert!(decoder.push(line.as_bytes(), |_| Ok(false)).is_err());
        let mut decoder = SseDecoder::new();
        assert!(
            decoder
                .push(&vec![b' '; MAX_MODEL_RESPONSE_BYTES + 1], |_| Ok(false))
                .is_err()
        );
    }

    #[test]
    fn streaming_callback_emits_each_byte_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let delivered = AtomicUsize::new(0);
        let mut text = String::new();
        let mut filter = ThinkFilter::new();
        let mut finish = None;
        for _ in 0..4096 {
            process_sse_event(
                "test",
                r#"{"choices":[{"delta":{"content":"word"}}]}"#,
                &mut text,
                &mut filter,
                &mut finish,
                &|offset, part| {
                    assert_eq!(delivered.fetch_add(part.len(), Ordering::Relaxed), offset);
                },
            )
            .unwrap();
        }
        assert_eq!(text.len(), 16_384);
        assert_eq!(delivered.into_inner(), text.len());
    }

    #[test]
    fn deepl_and_tencent_use_the_official_wire_formats() {
        let req = Request {
            text: "hello".into(),
            source_lang: "en".into(),
            target_lang: "zh-HANS".into(),
            translation_only: true,
            polish: false,
        };
        for (key, host) in [("test:fx", "api-free.deepl.com"), ("test", "api.deepl.com")] {
            let built = deepl_request(&req, key).unwrap().build().unwrap();
            assert_eq!(built.url().host_str(), Some(host));
            let auth = built.headers()[reqwest::header::AUTHORIZATION]
                .to_str()
                .unwrap();
            assert_eq!(auth.split_once(' '), Some(("DeepL-Auth-Key", key)));
        }
        let built = tencent_request(&req, "id", "test")
            .unwrap()
            .build()
            .unwrap();
        let fields: Value =
            serde_json::from_slice(built.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(fields["SourceText"], "hello");
        assert!(fields.get("Text").is_none());
        let response = json!({"Response": {"Source":"en", "Target":"zh", "TargetText":"你好", "RequestId":"example"}});
        assert_eq!(parse_tencent_response(&response).unwrap().text, "你好");
    }

    #[test]
    fn polish_skips_providers_that_cannot_rewrite() {
        let req = Request {
            text: "hello".into(),
            source_lang: "en".into(),
            target_lang: "en".into(),
            translation_only: true,
            polish: true,
        };
        let settings = Settings::default();
        let creds = Credentials::default();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let emit = |_: usize, _: String| {};
        let error = runtime
            .block_on(translate(Service::Google, &req, &settings, &creds, &emit))
            .unwrap_err();
        assert!(error.is_skip());
        assert!(Service::IndexTranslate.supports_polish());
        assert!(!Service::Dictionary.supports_polish());
    }

    #[test]
    fn youdao_web_is_zero_key_with_optional_overrides() {
        assert!(Service::YoudaoWeb.required_keys().is_empty());
        assert_eq!(
            resolve_youdao_web_keys("", "  "),
            (DEFAULT_YOUDAO_WEB_KEY, DEFAULT_YOUDAO_WEB_DICT_KEY)
        );
        assert_eq!(
            resolve_youdao_web_keys(" custom-web ", "custom-dict"),
            ("custom-web", "custom-dict")
        );
    }

    #[test]
    fn cleans_only_spurious_outer_quote_pairs() {
        assert_eq!(clean_openai_text("“你好世界”", "Hello world"), "你好世界");
        assert_eq!(clean_openai_text("\"Hello\"", "你好"), "Hello");
        // Keep trailing quote when only part of the sentence is quoted.
        assert_eq!(
            clean_openai_text("他说“你好”", "He said \"hello\""),
            "他说“你好”"
        );
        // Keep outer quotes when the source text was itself quoted.
        assert_eq!(
            clean_openai_text("“你好世界”", "\"Hello world\""),
            "“你好世界”"
        );
        assert_eq!(
            clean_openai_text("\"Hello\" and \"World\"", "你好"),
            "\"Hello\" and \"World\""
        );
    }

    #[test]
    fn volcengine_string_to_sign_uses_iso_x_date() {
        let (scope, sts) = volcengine_string_to_sign(
            "20261129T050000Z",
            "20261129",
            "Action=TranslateText&Version=2020-06-01",
            "deadbeef",
        );
        assert_eq!(scope, "20261129/cn-north-1/translate/request");
        let lines: Vec<&str> = sts.lines().collect();
        assert_eq!(lines[0], "HMAC-SHA256");
        assert_eq!(lines[1], "20261129T050000Z");
        assert_eq!(lines[2], scope);
    }

    #[test]
    fn parses_youdao_expand_ec_senses_and_structured_derivatives() {
        let payload = json!({
            "expand_ec": {
                "word": [{
                    "pos": "v.",
                    "transList": [
                        {
                            "trans": "充电",
                            "content": {
                                "detailPos": "vt.&vi.",
                                "sents": [{
                                    "sentOrig": "Forgot to <b>charge</b> the battery.",
                                    "sentTrans": "忘了给电池充电。"
                                }]
                            }
                        },
                        {
                            "trans": "控告",
                            "content": {
                                "detailPos": "vt.",
                                "sents": []
                            }
                        }
                    ]
                }]
            },
            "rel_word": {
                "rels": [{
                    "rel": {
                        "pos": "n.",
                        "words": [
                            { "word": "charger", "tran": "充电器；军马；袭击者；控诉者" },
                            { "word": "charge", "tran": "费用" }
                        ]
                    }
                }]
            }
        });

        let (pos_items, lines) = parse_youdao_expand_ec(&payload);
        assert_eq!(pos_items.len(), 1);
        assert_eq!(pos_items[0].pos, "v.");
        assert_eq!(pos_items[0].senses.len(), 2);
        assert_eq!(pos_items[0].senses[0].detail_pos, "vt.&vi.");
        assert_eq!(
            pos_items[0].senses[0].example_en,
            "Forgot to <b>charge</b> the battery."
        );
        assert_eq!(pos_items[0].senses[0].example_zh, "忘了给电池充电。");
        assert_eq!(pos_items[0].senses[1].detail_pos, "vt.");
        assert_eq!(lines, vec!["v. 充电；控告"]);

        let derivs = parse_youdao_derivatives(&payload, "charge");
        assert_eq!(derivs, vec![("n.".into(), "charger 充电器；军马".into())]);
    }

    #[tokio::test]
    async fn chat_completion_filters_think_blocks_across_sse_events() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 4096];
            let _ = stream.read(&mut request).await.unwrap();
            let body = concat!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"<thi\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"nk>草稿 <b>x</b>\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"</THOUGHT>\\n\\n你\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"好 < 世界 😀\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"<\"}}]}\n\n",
                "data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n",
            );
            stream.write_all(body.as_bytes()).await.unwrap();
        });

        let emitted = std::sync::Mutex::new(Vec::new());
        let payload = json!({"model": "test", "messages": [], "stream": true});
        let result = chat_completion(
            "test",
            &endpoint,
            None,
            "source",
            payload,
            &|offset, text| {
                emitted.lock().unwrap().push((offset, text));
            },
        )
        .await
        .unwrap();
        server.await.unwrap();

        assert_eq!(result.text, "你好 < 世界 😀<");
        assert_eq!(result.thinking.as_deref(), Some("草稿 <b>x</b>"));
        let emitted = emitted.into_inner().unwrap();
        let mut joined = String::new();
        for (offset, text) in &emitted {
            assert_eq!(*offset, joined.len());
            joined.push_str(text);
        }
        assert_eq!(joined, result.text);
        assert!(!joined.to_ascii_lowercase().contains("think"));
        assert!(!joined.contains("草稿"));
    }

    #[tokio::test]
    async fn chat_completion_cleans_non_streaming_think_blocks() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 4096];
            let _ = stream.read(&mut request).await.unwrap();
            let payload = json!({
                "choices": [{
                    "message": {"content": "<think>draft</think>\n最终译文"},
                    "finish_reason": "stop"
                }]
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                payload.len(),
                payload
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        });

        let payload = json!({"model": "test", "messages": [], "stream": false});
        let result = chat_completion("test", &endpoint, None, "source", payload, &|_, _| {})
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(result.text, "最终译文");
        assert_eq!(result.thinking.as_deref(), Some("draft"));
    }

    #[tokio::test]
    async fn chat_completion_without_think_blocks_does_not_invent_thinking() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 4096];
            let _ = stream.read(&mut request).await.unwrap();
            let payload = json!({
                "choices": [{
                    "message": {"content": "普通译文"},
                    "finish_reason": "stop"
                }]
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                payload.len(),
                payload
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        });

        let payload = json!({"model": "test", "messages": [], "stream": false});
        let result = chat_completion("test", &endpoint, None, "source", payload, &|_, _| {})
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(result.text, "普通译文");
        assert!(result.thinking.is_none());
    }

    #[test]
    fn prewarm_skips_offline_and_unconfigured_services() {
        assert_eq!(PREWARM_COOLDOWN, Duration::from_secs(15));
        let mut settings = Settings::default();
        settings.services.add_custom();
        let custom = settings.services.custom.last_mut().unwrap();
        custom.api.base_url = "http://127.0.0.1:9/v1".into();
        let service = Service::Custom(custom.id);
        let creds = Credentials::default();

        assert!(prewarm_url(Service::Dictionary, &settings, &creds).is_none());
        assert!(prewarm_url(Service::SavedResult, &settings, &creds).is_none());
        assert!(prewarm_url(Service::OpenAI, &settings, &creds).is_none());
        assert!(prewarm_url(Service::SiliconFlow, &settings, &creds).is_none());
        assert!(prewarm_url(Service::Zhipu, &settings, &creds).is_none());
        assert!(prewarm_url(Service::DeepL, &settings, &creds).is_none());
        assert!(prewarm_url(Service::Baidu, &settings, &creds).is_none());
        assert!(prewarm_url(service, &settings, &creds).is_some());
        assert_eq!(
            prewarm_url(Service::Google, &settings, &creds)
                .unwrap()
                .as_str(),
            "https://translate.googleapis.com/"
        );

        let mut edits = std::collections::HashMap::new();
        edits.insert(keys::DEEPL_KEY.to_owned(), "free-key:fx".to_owned());
        let creds = Credentials::default().with_edits(&edits, &std::collections::HashSet::new());
        assert_eq!(
            prewarm_url(Service::DeepL, &settings, &creds)
                .unwrap()
                .as_str(),
            "https://api-free.deepl.com/"
        );
    }

    #[test]
    fn prewarm_target_selects_only_the_first_configured_active_service() {
        let mut settings = Settings::default();
        settings.services.order = vec![
            Service::Dictionary.name(),
            Service::OpenAI.name(),
            Service::Google.name(),
            Service::YoudaoWeb.name(),
        ];
        settings.services.enabled = settings.services.order.clone();
        let creds = Credentials::default();

        // Dictionary is offline and OpenAI is unconfigured, so Google is first usable.
        assert_eq!(
            prewarm_target(&settings, &creds),
            Some(Service::Google),
            "must skip offline/unconfigured entries and select exactly one target"
        );

        settings
            .services
            .move_service(&Service::YoudaoWeb.name(), 0);
        assert_eq!(
            prewarm_target(&settings, &creds),
            Some(Service::YoudaoWeb),
            "selection must follow user order"
        );

        settings.services.enabled = vec![Service::Dictionary.name(), Service::OpenAI.name()];
        assert_eq!(prewarm_target(&settings, &creds), None);
    }

    #[test]
    fn hedge_backup_ready_requires_a_configured_online_backup() {
        let mut settings = Settings::default();
        settings.services.add_custom();
        let custom = settings.services.custom.last_mut().unwrap();
        custom.api.base_url = "http://127.0.0.1:9/v1".into();
        custom.api.model = "test".into();
        let custom = Service::Custom(custom.id);
        let creds = Credentials::default();
        assert!(!hedge_backup_ready(Service::Dictionary, &settings, &creds));
        assert!(!hedge_backup_ready(Service::Google, &settings, &creds));
        assert!(!hedge_backup_ready(Service::YoudaoWeb, &settings, &creds));
        assert!(!hedge_backup_ready(Service::DeepL, &settings, &creds));
        assert!(!hedge_backup_ready(custom, &settings, &creds));

        let edits = std::collections::HashMap::from([
            (keys::DEEPL_KEY.to_owned(), "deepl-key".to_owned()),
            (custom.name(), "custom-key".to_owned()),
        ]);
        let creds = Credentials::default().with_edits(&edits, &std::collections::HashSet::new());
        assert!(hedge_backup_ready(Service::DeepL, &settings, &creds));
        assert!(hedge_backup_ready(custom, &settings, &creds));
        assert!(!hedge_backup_ready(Service::Google, &settings, &creds));
    }

    #[tokio::test]
    async fn prewarm_engine_loopback_head_is_secret_free_and_cooldown_gated() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut settings = Settings::default();
        settings.services.add_custom();
        let custom = settings.services.custom.last_mut().unwrap();
        custom.api.base_url = format!("http://{addr}/v1");
        let service = Service::Custom(custom.id);
        let mut edits = std::collections::HashMap::new();
        edits.insert(service.name(), "super-secret-token".to_owned());
        let creds = Credentials::default().with_edits(&edits, &std::collections::HashSet::new());

        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) =
                    tokio::time::timeout(Duration::from_secs(3), listener.accept())
                        .await
                        .unwrap()
                        .unwrap();
                let mut bytes = Vec::new();
                while !bytes.ends_with(b"\r\n\r\n") {
                    let mut byte = [0u8; 1];
                    stream.read_exact(&mut byte).await.unwrap();
                    bytes.push(byte[0]);
                    assert!(bytes.len() < 8192);
                }
                requests.push(String::from_utf8(bytes).unwrap());
                stream
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
            }
            requests
        });

        let cooldown = Duration::from_millis(250);
        assert!(should_prewarm_now(service, cooldown));
        prewarm_engine(service, &settings, &creds).await;
        // A rapid second hover/typing trigger is throttled by the gate.
        assert!(!should_prewarm_now(service, cooldown));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(should_prewarm_now(service, cooldown));
        prewarm_engine(service, &settings, &creds).await;

        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 2);
        for request in &requests {
            assert!(request.starts_with("HEAD / HTTP/1.1\r\n"), "{request:?}");
            let lower = request.to_ascii_lowercase();
            assert!(!lower.contains("authorization"));
            assert!(!lower.contains("super-secret-token"));
            assert!(!lower.contains("content-length:") || lower.contains("content-length: 0"));
        }

        // Offline dictionary and unconfigured engines complete without a probe.
        prewarm_engine(Service::Dictionary, &settings, &creds).await;
        prewarm_engine(Service::OpenAI, &settings, &creds).await;
    }

    #[test]
    fn youdao_metadata_and_exchange_forms_are_parsed_and_deduplicated() {
        let payload = json!({
            "ec": {
                "word": [{
                    "collins": "4",
                    "oxford": "1",
                    "exam_type": ["CET6", "考研"],
                    "bnc": 1234,
                    "frq": "567",
                    "exchange": "p:went/d:gone/i:going/3:goes/0:go"
                }]
            },
            "expand_ec": {
                "word": [{
                    "collins": 5,
                    "star": 3,
                    "is_oxford": true,
                    "tag": "ielts gre",
                    "bnc": 9999,
                    "frq": 8888
                }]
            }
        });
        let primary = payload.pointer("/ec/word/0").unwrap();
        let meta = parse_youdao_meta(primary, &payload);
        assert_eq!(meta.collins, 5);
        assert!(meta.oxford);
        assert_eq!(meta.exam_tags, ["CET6", "考研", "IELTS", "GRE"]);
        assert_eq!(meta.bnc, Some(1234));
        assert_eq!(meta.frq, Some(567));

        let mut entry = DictionaryEntry {
            headword: "go".into(),
            meanings: "v. 去".into(),
            word_forms: vec![("过去式".into(), "went".into())],
            metadata: meta,
            ..Default::default()
        };
        merge_exchange_forms(&mut entry, payload.pointer("/ec/word/0/exchange"));
        assert_eq!(entry.base_lemma, None);
        assert_eq!(
            entry.word_forms,
            vec![
                ("过去式".into(), "went".into()),
                ("过去分词".into(), "gone".into()),
                ("现在分词".into(), "going".into()),
                ("第三人称单数".into(), "goes".into()),
            ]
        );
        merge_exchange_forms(&mut entry, Some(&json!("p:went/0:go")));
        assert_eq!(entry.word_forms.len(), 4);

        let mut inflected = DictionaryEntry {
            headword: "went".into(),
            ..Default::default()
        };
        merge_exchange_forms(&mut inflected, Some(&json!("p:went/0:go")));
        assert_eq!(inflected.base_lemma.as_deref(), Some("go"));
    }
}
