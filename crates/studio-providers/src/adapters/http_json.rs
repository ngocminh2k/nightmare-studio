//! `http_json` adapter — POST JSON -> JSON/binary, with optional async submit/poll.
//!
//! Mirrors `app/platform/adapters/http_json.py`.

use crate::adapters::base::{
    build_auth_headers, http_get, http_post_json, join_url, render_template, render_template_str,
    resolve_json_pointer,
};
use crate::contracts::{ProviderAdapter, ProviderError, ProviderResult};
use async_trait::async_trait;
use base64::Engine;
use serde_json::Value as JsonValue;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// Adapter talking to endpoints that accept JSON and return binary or JSON-pointer-addressed payloads.
#[derive(Debug, Clone)]
pub struct HttpJsonAdapter {
    pub provider_id: String,
    pub base_url: String,
    pub path: String,
    pub method: String,
    pub auth: JsonValue,
    pub timeout_s: f64,
    pub body: JsonValue,
    pub response: JsonValue,
    pub async_block: JsonValue,
    pub limits: JsonValue,
}

impl HttpJsonAdapter {
    pub fn new(provider_id: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            base_url: String::new(),
            path: String::new(),
            method: "POST".to_string(),
            auth: JsonValue::String("none".to_string()),
            timeout_s: 120.0,
            body: JsonValue::Object(Default::default()),
            response: JsonValue::Object(Default::default()),
            async_block: JsonValue::Object(Default::default()),
            limits: JsonValue::Object(Default::default()),
        }
    }

    pub fn response_mode(&self) -> &str {
        self.response
            .get("mode")
            .and_then(JsonValue::as_str)
            .unwrap_or("binary")
    }

    pub fn build_body(&self, context: &BTreeMap<String, JsonValue>) -> JsonValue {
        render_template(&self.body, context)
    }

    pub fn build_headers(&self) -> ProviderResult<BTreeMap<String, String>> {
        build_auth_headers(&self.auth)
    }

    fn has_async_block(&self) -> bool {
        self.async_block.as_object().is_some_and(|m| !m.is_empty())
    }

    async fn extract(&self, raw: &[u8]) -> ProviderResult<Vec<u8>> {
        if self.response_mode() == "binary" {
            if raw.is_empty() {
                return Err(ProviderError::bad_output(
                    &self.provider_id,
                    format!("{}: endpoint trả về body rỗng.", self.provider_id),
                ));
            }
            return Ok(raw.to_vec());
        }

        let document: JsonValue = serde_json::from_slice(raw).map_err(|e| {
            ProviderError::bad_output(
                &self.provider_id,
                format!(
                    "{}: response không phải JSON hợp lệ ({e}).",
                    self.provider_id
                ),
            )
        })?;
        let pointer = self
            .response
            .get("audio")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let value = resolve_json_pointer(&document, pointer)
            .map_err(|e| ProviderError::bad_output(&self.provider_id, e.message().to_string()))?;
        let encoding = self
            .response
            .get("encoding")
            .and_then(JsonValue::as_str)
            .unwrap_or("base64")
            .to_ascii_lowercase();

        self.decode_value(value, &encoding).await
    }

    async fn decode_value(&self, value: &JsonValue, encoding: &str) -> ProviderResult<Vec<u8>> {
        let text = match value {
            JsonValue::String(s) => s.as_str(),
            other => {
                return Err(ProviderError::bad_output(
                    &self.provider_id,
                    format!(
                        "{}: giá trị tại JSON pointer không phải chuỗi ({other}).",
                        self.provider_id
                    ),
                ));
            }
        };
        match encoding {
            "base64" => base64::engine::general_purpose::STANDARD
                .decode(text.trim())
                .map_err(|e| {
                    ProviderError::bad_output(
                        &self.provider_id,
                        format!(
                            "{}: audio base64 không giải mã được ({e}).",
                            self.provider_id
                        ),
                    )
                }),
            "url" => {
                let url = reqwest::Url::parse(text).map_err(|_| {
                    ProviderError::bad_output(&self.provider_id, "Invalid audio URL")
                })?;
                let base = reqwest::Url::parse(&self.base_url).ok();
                let headers = if base.is_some_and(|base| base.origin() == url.origin()) {
                    self.build_headers()?
                } else {
                    BTreeMap::new()
                };
                http_get(text, &headers, self.timeout_s, &self.provider_id).await
            }
            other => Err(ProviderError::bad_output(
                &self.provider_id,
                format!(
                    "{}: response.encoding '{other}' không hợp lệ. Cách sửa: dùng `base64` hoặc `url`.",
                    self.provider_id
                ),
            )),
        }
    }

    async fn fetch_async(&self, context: &BTreeMap<String, JsonValue>) -> ProviderResult<Vec<u8>> {
        let submit = self
            .async_block
            .get("submit")
            .and_then(JsonValue::as_object);
        let poll = self.async_block.get("poll").and_then(JsonValue::as_object);

        let submit_path = submit
            .and_then(|s| s.get("path"))
            .and_then(JsonValue::as_str)
            .unwrap_or(&self.path);
        if submit_path.contains("{voice}") && !context.get("voice").and_then(JsonValue::as_str)
            .is_some_and(safe_path_id)
        {
            return Err(ProviderError::invalid_input(&self.provider_id, "Invalid or missing voice ID"));
        }
        let submit_url = join_url(&self.base_url, &render_template_str(submit_path, context));
        let headers = self.build_headers()?;
        let body = self.build_body(context);

        let raw = http_post_json(
            &submit_url,
            &body,
            &headers,
            self.timeout_s,
            &self.provider_id,
        )
        .await?;
        let document: JsonValue = serde_json::from_slice(&raw).map_err(|e| {
            ProviderError::bad_output(
                &self.provider_id,
                format!(
                    "{}: response submit không phải JSON hợp lệ ({e}).",
                    self.provider_id
                ),
            )
        })?;

        let id_pointer = submit
            .and_then(|s| s.get("response_id"))
            .and_then(JsonValue::as_str)
            .unwrap_or("$.job_id");
        let job_id_val = resolve_json_pointer(&document, id_pointer)
            .map_err(|e| ProviderError::bad_output(&self.provider_id, e.message().to_string()))?;
        let job_id = match job_id_val {
            JsonValue::String(s) => s.clone(),
            other => other.to_string(),
        };

        if !safe_path_id(&job_id) {
            return Err(ProviderError::bad_output(&self.provider_id, "Invalid task ID"));
        }
        let Some(poll_cfg) = poll else {
            return Err(ProviderError::config(
                &self.provider_id,
                format!("{}: async.poll chưa được cấu hình.", self.provider_id),
            ));
        };

        let interval_s = poll_cfg
            .get("interval_s")
            .and_then(JsonValue::as_f64)
            .unwrap_or(2.0)
            .max(0.05);
        let poll_timeout_s = poll_cfg
            .get("timeout_s")
            .and_then(JsonValue::as_f64)
            .unwrap_or(self.timeout_s)
            .max(0.5);
        let path_tmpl = poll_cfg
            .get("path")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let mut poll_ctx = context.clone();
        poll_ctx.insert("job_id".to_string(), JsonValue::String(job_id.clone()));
        let poll_url = join_url(&self.base_url, &render_template_str(path_tmpl, &poll_ctx));
        let done_when = poll_cfg
            .get("done_when")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let fail_when = poll_cfg.get("fail_when").and_then(JsonValue::as_str);
        let audio_pointer = poll_cfg
            .get("audio")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let encoding = poll_cfg
            .get("encoding")
            .and_then(JsonValue::as_str)
            .unwrap_or("base64")
            .to_ascii_lowercase();

        let deadline = Instant::now() + Duration::from_secs_f64(poll_timeout_s);
        loop {
            let poll_raw = http_get(
                &poll_url,
                &headers,
                self.timeout_s.min(poll_timeout_s.max(1.0)),
                &self.provider_id,
            )
            .await?;
            let poll_doc: JsonValue = serde_json::from_slice(&poll_raw).map_err(|e| {
                ProviderError::bad_output(
                    &self.provider_id,
                    format!(
                        "{}: response poll không phải JSON hợp lệ ({e}).",
                        self.provider_id
                    ),
                )
            })?;
            if fail_when.is_some_and(|condition| !condition.is_empty() && matches_done_when(&poll_doc, condition)) {
                return Err(ProviderError::bad_output(&self.provider_id, "Provider reported a failed task"));
            }
            if matches_done_when(&poll_doc, done_when) {
                let value = resolve_json_pointer(&poll_doc, audio_pointer).map_err(|e| {
                    ProviderError::bad_output(&self.provider_id, e.message().to_string())
                })?;
                return self.decode_value(value, &encoding).await;
            }
            if Instant::now() >= deadline {
                return Err(ProviderError::unavailable(
                    &self.provider_id,
                    format!(
                        "{}: job {job_id} chưa xong sau {poll_timeout_s:.0}s (poll tại {poll_url}).",
                        self.provider_id
                    ),
                ));
            }
            tokio::time::sleep(Duration::from_secs_f64(interval_s)).await;
        }
    }
}

fn safe_path_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Evaluate a `done_when` condition of the form `$.status == "done"`.
pub fn matches_done_when(document: &JsonValue, done_when: &str) -> bool {
    let text = done_when.trim();
    if text.is_empty() {
        return true;
    }
    let Some((pointer, expected)) = parse_done_when(text) else {
        return false;
    };
    let Ok(actual) = resolve_json_pointer(document, pointer) else {
        return false;
    };
    let actual_str = match actual {
        JsonValue::String(s) => s.clone(),
        other => other.to_string(),
    };
    actual_str == expected
}

/// Parse `$.status == "done"` into `("$.status", "done")`.
pub fn parse_done_when(text: &str) -> Option<(&str, &str)> {
    let (ptr, rest) = text.split_once("==")?;
    let ptr = ptr.trim();
    let expected = rest.trim().trim_matches('"').trim_matches('\'');
    Some((ptr, expected))
}

#[async_trait]
impl ProviderAdapter for HttpJsonAdapter {
    fn provider_id(&self) -> &str {
        &self.provider_id
    }

    fn kind(&self) -> &str {
        "http_json"
    }

    fn endpoint(&self) -> String {
        join_url(&self.base_url, &self.path)
    }

    async fn fetch(&self, context: &BTreeMap<String, JsonValue>) -> ProviderResult<Vec<u8>> {
        if self.has_async_block() {
            return self.fetch_async(context).await;
        }
        let url = self.endpoint();
        let headers = self.build_headers()?;
        let body = self.build_body(context);
        let raw = http_post_json(&url, &body, &headers, self.timeout_s, &self.provider_id).await?;
        self.extract(&raw).await
    }
}
