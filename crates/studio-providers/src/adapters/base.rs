//! Shared transport helpers for provider adapters.
//!
//! Mirrors `app/platform/adapters/base.py`: URL joining, `{placeholder}` template
//! rendering, `$.a.b[0]` JSON pointer resolution, auth header construction,
//! HTTP status classification, and credential-safe reqwest helpers.

use crate::contracts::{ProviderError, ProviderResult};
use regex::{Captures, Regex};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE, USER_AGENT};
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;
use studio_core::config_loader::strip_url_credentials;

pub const DEFAULT_USER_AGENT: &str = "NightmareStudio/1.0";

/// Placeholders an adapter may interpolate into a path, body template, or argv.
pub const TEMPLATE_FIELDS: [&str; 11] = [
    "text", "voice", "speed", "model", "format", "out", "language", "seed", "job_id",
    "provider", "language_code",
];

fn template_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let joined = TEMPLATE_FIELDS.join("|");
        Regex::new(&format!(r"\{{({joined})\}}"))
            .unwrap_or_else(|e| panic!("invalid static template regex: {e}"))
    })
}

fn pointer_validate_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\$((?:\.[A-Za-z0-9_-]+|\[\d+\])*)$")
            .unwrap_or_else(|e| panic!("invalid static json pointer regex: {e}"))
    })
}

fn pointer_token_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\.([A-Za-z0-9_-]+)|\[(\d+)\]")
            .unwrap_or_else(|e| panic!("invalid static json pointer token regex: {e}"))
    })
}

/// Convert a JSON value into its placeholder string form.
pub fn json_scalar_to_string(value: &JsonValue) -> String {
    match value {
        JsonValue::Null => String::new(),
        JsonValue::String(s) => s.clone(),
        JsonValue::Bool(b) => b.to_string(),
        JsonValue::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// Substitute `{placeholder}` markers inside a string using `context`.
pub fn render_template_str(template: &str, context: &BTreeMap<String, JsonValue>) -> String {
    template_regex()
        .replace_all(template, |caps: &Captures<'_>| {
            let key = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            context
                .get(key)
                .map(json_scalar_to_string)
                .unwrap_or_default()
        })
        .into_owned()
}

/// Substitute `{placeholder}` markers recursively inside a JSON template.
pub fn render_template(value: &JsonValue, context: &BTreeMap<String, JsonValue>) -> JsonValue {
    match value {
        JsonValue::String(s) => JsonValue::String(render_template_str(s, context)),
        JsonValue::Array(items) => {
            JsonValue::Array(items.iter().map(|v| render_template(v, context)).collect())
        }
        JsonValue::Object(map) => {
            let mut out = JsonMap::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), render_template(v, context));
            }
            JsonValue::Object(out)
        }
        other => other.clone(),
    }
}

/// Join a base URL and path without doubling or dropping the slash.
pub fn join_url(base_url: &str, path: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if path.is_empty() {
        return base.to_string();
    }
    if path.starts_with('/') {
        format!("{base}{path}")
    } else {
        format!("{base}/{path}")
    }
}

/// Resolve a `$.a.b[0].c` JSON pointer against `document`.
pub fn resolve_json_pointer<'a>(
    document: &'a JsonValue,
    pointer: &str,
) -> ProviderResult<&'a JsonValue> {
    let text = pointer.trim();
    if !pointer_validate_regex().is_match(text) {
        return Err(ProviderError::bad_output(
            "",
            format!(
                "JSON pointer '{pointer}' không hợp lệ (cần dạng $.a.b[0]). \
                 Cách sửa: khai báo pointer theo dạng `$.data.audio_base64`."
            ),
        ));
    }
    let mut current = document;
    for caps in pointer_token_regex().captures_iter(&text[1..]) {
        if let Some(key_match) = caps.get(1) {
            let key = key_match.as_str();
            current = current
                .as_object()
                .and_then(|o| o.get(key))
                .ok_or_else(|| {
                    ProviderError::bad_output(
                        "",
                        format!(
                            "JSON pointer '{pointer}' không tìm thấy key '{key}' trong response."
                        ),
                    )
                })?;
        } else if let Some(idx_match) = caps.get(2) {
            let idx: usize = idx_match.as_str().parse().map_err(|_| {
                ProviderError::bad_output(
                    "",
                    format!("JSON pointer '{pointer}' có chỉ số không hợp lệ."),
                )
            })?;
            current = current.as_array().and_then(|a| a.get(idx)).ok_or_else(|| {
                ProviderError::bad_output(
                    "",
                    format!(
                        "JSON pointer '{pointer}' không tìm thấy phần tử [{idx}] trong response."
                    ),
                )
            })?;
        }
    }
    Ok(current)
}

/// Translate a declared `auth` block (`"none"`, `{type: bearer, token}`, `{type: header, name, value}`)
/// into HTTP headers.
pub fn build_auth_headers(auth: &JsonValue) -> ProviderResult<BTreeMap<String, String>> {
    let mut headers = BTreeMap::new();
    match auth {
        JsonValue::Null => Ok(headers),
        JsonValue::String(s) => {
            if s.is_empty() || s.eq_ignore_ascii_case("none") {
                Ok(headers)
            } else {
                Err(ProviderError::config(
                    "auth",
                    format!(
                        "auth '{s}' không hợp lệ. Cách sửa: dùng `none`, \
                         `{{type: bearer, token: ...}}` hoặc `{{type: header, name: ..., value: ...}}`."
                    ),
                ))
            }
        }
        JsonValue::Object(map) => {
            let auth_type = map
                .get("type")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            match auth_type.as_str() {
                "" | "none" => Ok(headers),
                "bearer" => {
                    let token = map.get("token").and_then(JsonValue::as_str).unwrap_or("");
                    if !token.is_empty() {
                        headers.insert("Authorization".to_string(), format!("Bearer {token}"));
                    }
                    Ok(headers)
                }
                "header" => {
                    let name = map.get("name").and_then(JsonValue::as_str).unwrap_or("");
                    let value = map.get("value").and_then(JsonValue::as_str).unwrap_or("");
                    if name.eq_ignore_ascii_case("xi-api-key") && value.trim().is_empty() {
                        return Err(ProviderError::invalid_input("auth", "Missing NIGHTMARE_CELO_API_KEY"));
                    }
                    if !name.is_empty() {
                        headers.insert(name.to_string(), value.to_string());
                    }
                    Ok(headers)
                }
                other => Err(ProviderError::config(
                    "auth",
                    format!("auth.type '{other}' không hợp lệ. Cách sửa: dùng `bearer` hoặc `header`."),
                )),
            }
        }
        _ => Err(ProviderError::config(
            "auth",
            "auth phải là mapping hoặc chuỗi `none`.",
        )),
    }
}

/// Convert a header map to `reqwest::header::HeaderMap`, returning `ProviderError::InvalidInput` on malformed values.
pub fn to_header_map(headers: &BTreeMap<String, String>) -> ProviderResult<HeaderMap> {
    let mut out = HeaderMap::new();
    for (k, v) in headers {
        let name = HeaderName::from_bytes(k.as_bytes()).map_err(|e| {
            ProviderError::invalid_input("http", format!("Invalid HTTP header name '{k}': {e}"))
        })?;
        let val = HeaderValue::from_str(v).map_err(|e| {
            ProviderError::invalid_input(
                "http",
                format!("Invalid HTTP header value for '{k}': {e}"),
            )
        })?;
        out.insert(name, val);
    }
    Ok(out)
}

/// Build a configured `reqwest::Client` with timeout.
pub fn build_http_client(timeout_s: f64) -> ProviderResult<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                attempt.error("too many redirects")
            } else if attempt.previous().last().is_some_and(|previous| previous.origin() == attempt.url().origin()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .timeout(Duration::from_secs_f64(timeout_s.max(1.0)))
        .build()
        .map_err(|e| {
            ProviderError::unavailable("http", format!("Failed to build HTTP client: {e}"))
        })
}

/// Mask credentials embedded in URLs before emitting errors.
pub fn safe_endpoint(url: &str) -> String {
    strip_url_credentials(url)
}

/// Map an HTTP error status code to a classified `ProviderError` (`TTS_PROVIDER_SPEC` §8).
pub fn classify_http_status(
    status: u16,
    body_snippet: &str,
    provider_id: &str,
    endpoint: &str,
) -> ProviderError {
    let safe_ep = safe_endpoint(if endpoint.is_empty() {
        provider_id
    } else {
        endpoint
    });
    let detail: String = body_snippet.chars().take(500).collect();
    let msg = if detail.is_empty() {
        format!("HTTP {status} từ {safe_ep}")
    } else {
        format!("HTTP {status} từ {safe_ep}: {detail}")
    };
    match status {
        429 => ProviderError::throttled(provider_id, msg),
        402 | 403 => ProviderError::quota_exceeded(provider_id, msg),
        400..=499 => ProviderError::invalid_input(provider_id, msg),
        _ => ProviderError::unavailable(provider_id, msg),
    }
}

/// POST a JSON payload and return raw response bytes, classifying HTTP and network errors.
pub async fn http_post_json(
    url: &str,
    payload: &JsonValue,
    headers: &BTreeMap<String, String>,
    timeout_s: f64,
    provider_id: &str,
) -> ProviderResult<Vec<u8>> {
    let client = build_http_client(timeout_s)?;
    let mut hdr_map = to_header_map(headers)?;
    if !hdr_map.contains_key(CONTENT_TYPE) {
        hdr_map.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    if !hdr_map.contains_key(USER_AGENT) {
        hdr_map.insert(USER_AGENT, HeaderValue::from_static(DEFAULT_USER_AGENT));
    }

    let body = serde_json::to_vec(payload).map_err(|e| {
        ProviderError::invalid_input(provider_id, format!("Failed to serialize JSON body: {e}"))
    })?;

    let resp = client
        .post(url)
        .headers(hdr_map)
        .body(body)
        .send()
        .await
        .map_err(|e| {
            ProviderError::unavailable(
                provider_id,
                format!(
                    "Không kết nối được {}: {}",
                    safe_endpoint(url),
                    strip_url_credentials(&e.to_string())
                ),
            )
        })?;

    let status = resp.status();
    let bytes = resp.bytes().await.map_err(|e| {
        ProviderError::unavailable(
            provider_id,
            format!(
                "Lỗi đọc response từ {}: {}",
                safe_endpoint(url),
                strip_url_credentials(&e.to_string())
            ),
        )
    })?;

    if !status.is_success() {
        let snippet = String::from_utf8_lossy(&bytes);
        return Err(classify_http_status(
            status.as_u16(),
            &snippet,
            provider_id,
            url,
        ));
    }

    Ok(bytes.to_vec())
}

/// GET a URL and return raw response bytes, classifying HTTP and network errors.
pub async fn http_get(
    url: &str,
    headers: &BTreeMap<String, String>,
    timeout_s: f64,
    provider_id: &str,
) -> ProviderResult<Vec<u8>> {
    let client = build_http_client(timeout_s)?;
    let mut hdr_map = to_header_map(headers)?;
    if !hdr_map.contains_key(USER_AGENT) {
        hdr_map.insert(USER_AGENT, HeaderValue::from_static(DEFAULT_USER_AGENT));
    }

    let resp = client.get(url).headers(hdr_map).send().await.map_err(|e| {
        ProviderError::unavailable(
            provider_id,
            format!(
                "Không kết nối được {}: {}",
                safe_endpoint(url),
                strip_url_credentials(&e.to_string())
            ),
        )
    })?;

    let status = resp.status();
    let bytes = resp.bytes().await.map_err(|e| {
        ProviderError::unavailable(
            provider_id,
            format!(
                "Lỗi đọc response từ {}: {}",
                safe_endpoint(url),
                strip_url_credentials(&e.to_string())
            ),
        )
    })?;

    if !status.is_success() {
        let snippet = String::from_utf8_lossy(&bytes);
        return Err(classify_http_status(
            status.as_u16(),
            &snippet,
            provider_id,
            url,
        ));
    }

    Ok(bytes.to_vec())
}

/// GET a URL and parse its JSON body.
pub async fn http_get_json(
    url: &str,
    headers: &BTreeMap<String, String>,
    timeout_s: f64,
    provider_id: &str,
) -> ProviderResult<JsonValue> {
    let bytes = http_get(url, headers, timeout_s, provider_id).await?;
    serde_json::from_slice(&bytes).map_err(|e| {
        ProviderError::bad_output(
            provider_id,
            format!(
                "Response từ {} không phải JSON hợp lệ: {e}",
                safe_endpoint(url)
            ),
        )
    })
}

/// POST a JSON payload and parse its JSON body.
pub async fn http_post_json_value(
    url: &str,
    payload: &JsonValue,
    headers: &BTreeMap<String, String>,
    timeout_s: f64,
    provider_id: &str,
) -> ProviderResult<JsonValue> {
    let bytes = http_post_json(url, payload, headers, timeout_s, provider_id).await?;
    serde_json::from_slice(&bytes).map_err(|e| {
        ProviderError::bad_output(
            provider_id,
            format!(
                "Response từ {} không phải JSON hợp lệ: {e}",
                safe_endpoint(url)
            ),
        )
    })
}
