//! `openai_compatible` adapter — POST JSON -> raw bytes.
//!
//! Mirrors `app/platform/adapters/openai_compatible.py`.

use crate::adapters::base::{build_auth_headers, http_post_json, join_url, render_template_str};
use crate::contracts::{ProviderAdapter, ProviderError, ProviderResult};
use async_trait::async_trait;
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::collections::BTreeMap;

/// Default canonical OpenAI speech request body mapping.
pub fn default_body_map() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert("model".to_string(), "{model}".to_string());
    map.insert("input".to_string(), "{text}".to_string());
    map.insert("voice".to_string(), "{voice}".to_string());
    map.insert("response_format".to_string(), "{format}".to_string());
    map.insert("speed".to_string(), "{speed}".to_string());
    map
}

/// Adapter for OpenAI-compatible speech endpoints (VoiceStudio/OmniVoice, CosyVoice, OpenAI).
#[derive(Debug, Clone)]
pub struct OpenAICompatibleAdapter {
    pub provider_id: String,
    pub base_url: String,
    pub path: String,
    pub method: String,
    pub auth: JsonValue,
    pub timeout_s: f64,
    pub extra_body: JsonMap<String, JsonValue>,
    pub body_map: BTreeMap<String, String>,
    pub response: JsonValue,
    pub limits: JsonValue,
}

impl OpenAICompatibleAdapter {
    pub fn new(provider_id: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            base_url: String::new(),
            path: String::new(),
            method: "POST".to_string(),
            auth: JsonValue::String("none".to_string()),
            timeout_s: 120.0,
            extra_body: JsonMap::new(),
            body_map: default_body_map(),
            response: JsonValue::Object(JsonMap::new()),
            limits: JsonValue::Object(JsonMap::new()),
        }
    }

    pub fn build_body(&self, context: &BTreeMap<String, JsonValue>) -> JsonValue {
        let mut body = JsonMap::new();
        for (field, template) in &self.body_map {
            let rendered = render_template_str(template, context);
            if rendered.is_empty() && field == "speed" {
                continue;
            }
            body.insert(
                field.clone(),
                coerce_json_scalar(JsonValue::String(rendered)),
            );
        }
        for (key, value) in &self.extra_body {
            body.insert(key.clone(), coerce_json_scalar(value.clone()));
        }
        JsonValue::Object(body)
    }

    pub fn build_headers(&self) -> ProviderResult<BTreeMap<String, String>> {
        let mut headers = build_auth_headers(&self.auth)?;
        let (_, extra_headers) = crate::audio::parse_voicestudio_endpoint(&self.base_url);
        for (k, v) in extra_headers {
            headers.entry(k).or_insert(v);
        }
        Ok(headers)
    }
}

/// Keep numeric strings typed as JSON numbers, matching Python `_coerce`.
pub fn coerce_json_scalar(value: JsonValue) -> JsonValue {
    let JsonValue::String(s) = value else {
        return value;
    };
    let text = s.trim();
    if text.is_empty() {
        return JsonValue::String(s);
    }
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let mut dot_count = 0usize;
    let is_numeric = !unsigned.is_empty()
        && unsigned.chars().all(|c| {
            if c == '.' {
                dot_count += 1;
                dot_count <= 1
            } else {
                c.is_ascii_digit()
            }
        });
    if !is_numeric {
        return JsonValue::String(s);
    }
    if text.contains('.') {
        if let Ok(f) = text.parse::<f64>() {
            if let Some(n) = serde_json::Number::from_f64(f) {
                return JsonValue::Number(n);
            }
        }
    } else if let Ok(i) = text.parse::<i64>() {
        return JsonValue::Number(serde_json::Number::from(i));
    }
    JsonValue::String(s)
}

#[async_trait]
impl ProviderAdapter for OpenAICompatibleAdapter {
    fn provider_id(&self) -> &str {
        &self.provider_id
    }

    fn kind(&self) -> &str {
        "openai_compatible"
    }

    fn endpoint(&self) -> String {
        let (clean_base, _) = crate::audio::parse_voicestudio_endpoint(&self.base_url);
        join_url(&clean_base, &self.path)
    }

    async fn fetch(&self, context: &BTreeMap<String, JsonValue>) -> ProviderResult<Vec<u8>> {
        let url = self.endpoint();
        let body = self.build_body(context);
        let headers = self.build_headers()?;
        let payload =
            http_post_json(&url, &body, &headers, self.timeout_s, &self.provider_id).await?;
        if payload.is_empty() {
            return Err(ProviderError::bad_output(
                &self.provider_id,
                format!("{}: endpoint {url} trả về body rỗng.", self.provider_id),
            ));
        }
        Ok(payload)
    }
}
