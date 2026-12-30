//! `router_text` adapter — LLM text via 9Router (Mode C, D-143, D-149).
//!
//! Mirrors `app/platform/adapters/router_text.py`:
//! - Forces `stream: true` because 9Router has a 60s upstream `headersTimeout`.
//! - Decodes SSE `data: {...}` streams cleanly into standard chat-completion JSON.
//! - Strips markdown code fences and escapes raw unescaped control chars (`\n`, `\r`, `\t`,
//!   `< 0x20`) inside JSON string literals before `serde_json::from_str` (Python `strict=False`).
//! - Never silently switches models when `fallback_model` is empty (D-149).

use crate::adapters::base::{build_auth_headers, http_post_json};
use crate::contracts::{ProviderError, ProviderResult, StructuredLlmBridge};
use async_trait::async_trait;
use serde_json::{json, Map as JsonMap, Value as JsonValue};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;
use studio_core::config_loader::load_config;

/// Adapter talking to 9Router OpenAI-compatible `/chat/completions` with forced streaming.
#[derive(Debug, Clone)]
pub struct RouterTextAdapter {
    pub provider_id: String,
    pub base_url: String,
    pub path: String,
    pub auth: JsonValue,
    pub timeout_s: f64,
    pub text_model: String,
    pub fallback_model: String,
    pub max_tokens: u64,
    pub max_retries: usize,
    pub retry_delay_seconds: f64,
    pub response: JsonValue,
    pub limits: JsonValue,
}

impl RouterTextAdapter {
    pub fn new(provider_id: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            base_url: "http://localhost:20128/v1".to_string(),
            path: "/chat/completions".to_string(),
            auth: JsonValue::String("none".to_string()),
            timeout_s: 600.0,
            text_model: String::new(),
            fallback_model: String::new(),
            max_tokens: 0,
            max_retries: 3,
            retry_delay_seconds: 15.0,
            response: JsonValue::Object(JsonMap::new()),
            limits: JsonValue::Object(JsonMap::new()),
        }
    }

    pub fn endpoint(&self) -> String {
        format!("{}{}", self.base_url.trim_end_matches('/'), self.path)
    }

    pub fn build_headers(&self) -> ProviderResult<BTreeMap<String, String>> {
        build_auth_headers(&self.auth)
    }

    /// Primary model first, fallback model second (deduplicated; empty fallback omitted per D-149).
    pub fn models_to_try(&self) -> Vec<String> {
        let mut out = Vec::new();
        for candidate in [&self.text_model, &self.fallback_model] {
            if !candidate.is_empty() && !out.contains(candidate) {
                out.push(candidate.clone());
            }
        }
        out
    }

    /// Generate plain text via 9Router with retry/backoff. Returns `(text, raw_doc, model_used)`.
    pub async fn generate_text(
        &self,
        prompt: &str,
        system_instruction: &str,
        model: &str,
    ) -> ProviderResult<(String, JsonValue, String)> {
        let models = if !model.is_empty() {
            vec![model.to_string()]
        } else {
            self.models_to_try()
        };
        if models.is_empty() {
            return Err(ProviderError::config(
                &self.provider_id,
                format!("{}: chưa cấu hình text_model.", self.provider_id),
            ));
        }

        let retries = self.max_retries.max(1);
        let mut last_error: Option<ProviderError> = None;

        for candidate in &models {
            for attempt in 0..retries {
                match self
                    .request_once(candidate, prompt, system_instruction)
                    .await
                {
                    Ok(ok) => return Ok(ok),
                    Err(err @ ProviderError::BadOutput { .. }) => {
                        last_error = Some(err);
                        break;
                    }
                    Err(err @ ProviderError::InvalidInput { .. }) => {
                        last_error = Some(err);
                        break;
                    }
                    Err(err) => {
                        last_error = Some(err);
                    }
                }
                if attempt + 1 < retries {
                    let delay =
                        (self.retry_delay_seconds * (1u64 << attempt.min(6)) as f64).max(0.0);
                    tokio::time::sleep(Duration::from_secs_f64(delay)).await;
                }
            }
        }

        let detail = last_error
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown error".to_string());
        Err(ProviderError::unavailable(
            &self.provider_id,
            format!(
                "{}: 9Router không trả lời sau khi thử {} model × {} lần ({detail}).",
                self.provider_id,
                models.len(),
                retries
            ),
        ))
    }

    async fn request_once(
        &self,
        target_model: &str,
        prompt: &str,
        system_instruction: &str,
    ) -> ProviderResult<(String, JsonValue, String)> {
        let mut messages = Vec::new();
        if !system_instruction.trim().is_empty() {
            messages.push(json!({"role": "system", "content": system_instruction}));
        }
        messages.push(json!({"role": "user", "content": prompt}));

        let mut payload = json!({
            "model": target_model,
            "messages": messages,
            // Force stream: true to avoid 9Router's 60s upstream headersTimeout cutting long JSON.
            "stream": true,
        });
        if self.max_tokens > 0 {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("max_tokens".to_string(), json!(self.max_tokens));
            }
        }

        let raw = http_post_json(
            &self.endpoint(),
            &payload,
            &self.build_headers()?,
            self.timeout_s,
            &self.provider_id,
        )
        .await?;
        let doc = decode_router_response(&self.provider_id, &raw)?;
        let content = extract_choice_content(&doc);
        Ok((content, doc, target_model.to_string()))
    }

    /// Generate schema-guided JSON via prompt instruction, fence strip, and control-char sanitizer.
    pub async fn generate_json(
        &self,
        prompt: &str,
        system_instruction: &str,
        schema: Option<&JsonValue>,
        model: &str,
    ) -> ProviderResult<(JsonValue, JsonValue, String)> {
        let schema_str = match schema {
            Some(s) => serde_json::to_string(s).unwrap_or_else(|_| "{}".to_string()),
            None => "{}".to_string(),
        };
        let json_prompt = format!(
            "{prompt}\n\n\
             Trả về DUY NHẤT một JSON object đúng theo schema sau. \
             Không thêm chú thích, không bọc markdown, không thêm field ngoài schema.\n\
             Schema: {schema_str}"
        );
        let effective_system = format!(
            "{system_instruction}\n\nBạn là bộ phận sáng tạo của Nightmare Studio. Chỉ trả về JSON hợp lệ."
        )
        .trim()
        .to_string();

        let (text, raw, used_model) = self
            .generate_text(&json_prompt, &effective_system, model)
            .await?;
        match parse_router_json_object(&text) {
            Ok(parsed) => Ok((parsed, raw, used_model)),
            Err(first_err) => {
                let mut last_err = first_err;
                // Only try another model if explicitly configured in fallback_model (D-149).
                let others: Vec<String> = self
                    .models_to_try()
                    .into_iter()
                    .filter(|m| m != &used_model)
                    .collect();
                for other in &others {
                    match self
                        .generate_text(&json_prompt, &effective_system, other)
                        .await
                    {
                        Ok((alt_text, alt_raw, alt_model)) => {
                            match parse_router_json_object(&alt_text) {
                                Ok(parsed) => return Ok((parsed, alt_raw, alt_model)),
                                Err(e) => last_err = e,
                            }
                        }
                        Err(e) => last_err = e,
                    }
                }
                // Retry the same model (preserving consistent episode voice).
                let retries = self.max_retries.max(1);
                for attempt in 0..retries {
                    match self
                        .generate_text(&json_prompt, &effective_system, model)
                        .await
                    {
                        Ok((retry_text, retry_raw, retry_model)) => {
                            match parse_router_json_object(&retry_text) {
                                Ok(parsed) => return Ok((parsed, retry_raw, retry_model)),
                                Err(e) => last_err = e,
                            }
                        }
                        Err(e) => last_err = e,
                    }
                    if attempt + 1 < retries {
                        let delay =
                            (self.retry_delay_seconds * (1u64 << attempt.min(6)) as f64).max(0.0);
                        tokio::time::sleep(Duration::from_secs_f64(delay)).await;
                    }
                }
                Err(ProviderError::bad_output(
                    &self.provider_id,
                    format!(
                        "{}: model '{used_model}' không trả JSON hợp lệ sau {} lần thử: {last_err}",
                        self.provider_id, retries
                    ),
                ))
            }
        }
    }
}

/// Decode either a raw JSON chat completion or an SSE `data: {...}` stream.
pub fn decode_router_response(provider_id: &str, raw: &[u8]) -> ProviderResult<JsonValue> {
    let text = std::str::from_utf8(raw).map_err(|e| {
        ProviderError::bad_output(
            provider_id,
            format!("{provider_id}: response không phải UTF-8 hợp lệ ({e})."),
        )
    })?;
    let stripped = text.trim_start();
    if stripped.starts_with("data:") || text.contains("\ndata:") {
        return decode_sse_stream(provider_id, text);
    }
    let doc: JsonValue = serde_json::from_str(text).map_err(|e| {
        ProviderError::bad_output(
            provider_id,
            format!("{provider_id}: response không phải JSON hợp lệ ({e})."),
        )
    })?;
    if !doc.is_object() {
        return Err(ProviderError::bad_output(
            provider_id,
            format!("{provider_id}: response JSON không phải object."),
        ));
    }
    Ok(doc)
}

/// Assemble OpenAI-style SSE chunks (`data: {...}`) into a normalized chat-completion JSON object.
pub fn decode_sse_stream(provider_id: &str, text: &str) -> ProviderResult<JsonValue> {
    let mut chunks = String::new();
    let mut used_model = String::new();
    let mut finish_reason = String::new();
    let mut usage: Option<JsonValue> = None;
    let mut seen_event = false;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        let Some(rest) = line.strip_prefix("data:") else {
            continue;
        };
        let payload = rest.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let Ok(event) = serde_json::from_str::<JsonValue>(payload) else {
            continue;
        };
        if !event.is_object() {
            continue;
        }
        seen_event = true;
        if let Some(err_val) = event
            .get("error")
            .filter(|v| !v.is_null() && **v != json!(false))
        {
            return Err(ProviderError::unavailable(
                provider_id,
                format!("{provider_id}: upstream SSE error ({err_val})."),
            ));
        }
        if used_model.is_empty() {
            if let Some(m) = event.get("model").and_then(JsonValue::as_str) {
                used_model = m.to_string();
            }
        }
        if let Some(u) = event.get("usage").filter(|v| v.is_object()) {
            usage = Some(u.clone());
        }
        if let Some(choices) = event.get("choices").and_then(JsonValue::as_array) {
            for choice in choices {
                if let Some(piece) = choice
                    .get("delta")
                    .and_then(|d| d.get("content"))
                    .and_then(JsonValue::as_str)
                {
                    if !piece.is_empty() {
                        chunks.push_str(piece);
                    }
                }
                if let Some(piece) = choice
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(JsonValue::as_str)
                {
                    if !piece.is_empty() {
                        chunks.push_str(piece);
                    }
                }
                if let Some(fr) = choice.get("finish_reason").and_then(JsonValue::as_str) {
                    if !fr.is_empty() {
                        finish_reason = fr.to_string();
                    }
                }
            }
        }
    }

    if !seen_event {
        return Err(ProviderError::bad_output(
            provider_id,
            format!("{provider_id}: SSE stream không chứa event hợp lệ."),
        ));
    }

    let mut result = json!({
        "model": used_model,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": chunks},
            "finish_reason": if finish_reason.is_empty() { "stop" } else { &finish_reason },
        }]
    });
    if let (Some(u), Some(obj)) = (usage, result.as_object_mut()) {
        obj.insert("usage".to_string(), u);
    }
    Ok(result)
}

/// Extract `choices[0].message.content` from a chat-completion envelope.
pub fn extract_choice_content(document: &JsonValue) -> String {
    document
        .get("choices")
        .and_then(JsonValue::as_array)
        .and_then(|arr| arr.first())
        .and_then(|first| first.get("message"))
        .and_then(|msg| msg.get("content"))
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string()
}

/// Strip leading/trailing markdown code fences (` ```json `, ` ```JSON `, ` ``` `).
pub fn strip_markdown_fences(text: &str) -> String {
    let mut cleaned = text.trim();
    for fence in ["```json", "```JSON", "```"] {
        if let Some(rest) = cleaned.strip_prefix(fence) {
            cleaned = rest;
            break;
        }
    }
    if let Some(rest) = cleaned.strip_suffix("```") {
        cleaned = rest;
    }
    cleaned.trim().to_string()
}

/// Escape raw unescaped control characters (`\n`, `\r`, `\t`, `< 0x20`) inside JSON string
/// literals so `serde_json::from_str` behaves like Python `json.loads(cleaned, strict=False)`.
pub fn sanitize_json_control_chars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_string = false;
    let mut escaped = false;

    for ch in input.chars() {
        if !in_string {
            if ch == '"' {
                in_string = true;
            }
            out.push(ch);
            continue;
        }
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' => {
                out.push(ch);
                escaped = true;
            }
            '"' => {
                out.push(ch);
                in_string = false;
            }
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            other => out.push(other),
        }
    }
    out
}

/// Strip fences, sanitize raw control chars inside strings, and parse into a JSON object.
pub fn parse_router_json_object(text: &str) -> ProviderResult<JsonValue> {
    let cleaned = strip_markdown_fences(text);
    if cleaned.is_empty() {
        return Err(ProviderError::bad_output(
            "router_text",
            "router_text: model trả về nội dung rỗng.",
        ));
    }
    let sanitized = sanitize_json_control_chars(&cleaned);
    let parsed: JsonValue = serde_json::from_str(&sanitized).map_err(|e| {
        ProviderError::bad_output(
            "router_text",
            format!("router_text: model không trả về JSON hợp lệ ({e})."),
        )
    })?;
    if !parsed.is_object() {
        return Err(ProviderError::bad_output(
            "router_text",
            "router_text: JSON trả về không phải object.",
        ));
    }
    Ok(parsed)
}

/// Build a `RouterTextAdapter` from `config/providers.yaml` (`providers.router_text`).
pub fn build_router_text_adapter(config_dir: Option<&Path>) -> ProviderResult<RouterTextAdapter> {
    build_router_text_adapter_for(config_dir, "router_text")
}

/// Build a `RouterTextAdapter` for any declared `router_text`-kind provider (e.g. `"muse_llm"`).
pub fn build_router_text_adapter_for(
    config_dir: Option<&Path>,
    provider_id: &str,
) -> ProviderResult<RouterTextAdapter> {
    let cfg = load_config(config_dir)?;
    let spec = cfg.provider(provider_id)?;
    let mut adapter = RouterTextAdapter::new(&spec.id);
    if let Some(s) = spec.settings.as_object() {
        if let Some(v) = s.get("base_url").and_then(JsonValue::as_str) {
            adapter.base_url = v.to_string();
        }
        if let Some(v) = s.get("path").and_then(JsonValue::as_str) {
            adapter.path = v.to_string();
        }
        if let Some(v) = s.get("auth") {
            adapter.auth = v.clone();
        }
        if let Some(v) = s.get("text_model").and_then(JsonValue::as_str) {
            adapter.text_model = v.to_string();
        }
        if let Some(v) = s.get("fallback_model").and_then(JsonValue::as_str) {
            adapter.fallback_model = v.to_string();
        }
        if let Some(v) = s.get("max_tokens") {
            adapter.max_tokens = match v {
                JsonValue::Number(n) => n.as_u64().unwrap_or(0),
                JsonValue::String(st) => st.trim().parse::<u64>().unwrap_or(0),
                _ => 0,
            };
        }
        if let Some(v) = s.get("max_retries").and_then(JsonValue::as_u64) {
            adapter.max_retries = (v as usize).max(1);
        }
        if let Some(v) = s.get("retry_delay_seconds").and_then(JsonValue::as_f64) {
            adapter.retry_delay_seconds = v;
        }
    }
    if let Some(t) = spec.limits.get("timeout_s").and_then(JsonValue::as_f64) {
        adapter.timeout_s = t;
    }
    adapter.response = spec.response.clone();
    adapter.limits = spec.limits.clone();
    Ok(adapter)
}

#[async_trait]
impl StructuredLlmBridge for RouterTextAdapter {
    async fn generate_json(
        &self,
        _step: &str,
        prompt: &str,
        system_instruction: &str,
        schema: &JsonValue,
    ) -> ProviderResult<JsonValue> {
        let (parsed, _, _) = self
            .generate_json(prompt, system_instruction, Some(schema), "")
            .await?;
        Ok(parsed)
    }

    async fn generate_text(
        &self,
        _step: &str,
        prompt: &str,
        system_instruction: &str,
    ) -> ProviderResult<String> {
        let (text, _, _) = self.generate_text(prompt, system_instruction, "").await?;
        Ok(text)
    }
}
