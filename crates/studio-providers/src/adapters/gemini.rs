//! `gemini` adapter — direct Gemini API calls (Mode C, D-130).
//!
//! Mirrors `app/platform/adapters/gemini.py`:
//! - Primary path: Interactions API (`/v1beta/interactions` + `Api-Revision: 2026-05-20`).
//! - Fallback path: `:generateContent` when the path/model is unsupported (`not found` /
//!   `no longer available` / missing `steps[]` envelope).
//! - Default `image_size` is `"1K"` (NOT `"2K"`).
//! - Transparent image extraction delegates to `studio_media::image_ops`.

use crate::adapters::base::{build_auth_headers, http_post_json, join_url};
use crate::contracts::{ProviderError, ProviderResult, StructuredLlmBridge};
use async_trait::async_trait;
use base64::Engine;
use serde_json::{json, Map as JsonMap, Value as JsonValue};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;
use studio_core::config_loader::load_config;

pub use studio_media::image_ops::{clean_chroma_green_rgba, extract_transparent_rgba};

/// Mandatory header value for Gemini Interactions API.
pub const INTERACTIONS_API_REVISION: &str = "2026-05-20";
/// Default image size invariant from HEAD (`"1K"`, not `"2K"`).
pub const DEFAULT_GEMINI_IMAGE_SIZE: &str = "1K";
/// Default transient retry backoff schedule (seconds) for `:generateContent` image calls.
pub const DEFAULT_BACKOFF_SCHEDULE_S: [f64; 5] = [15.0, 30.0, 45.0, 60.0, 90.0];

/// True when the error indicates the endpoint/model path does not exist, rather than bad input or quota.
pub fn is_path_unsupported(err: &ProviderError) -> bool {
    let msg = err.message().to_ascii_lowercase();
    msg.contains("not found") || msg.contains("no longer available")
}

/// True when the error is a transient rate-limit / service-unavailable failure worth retrying.
pub fn is_transient_gemini_error(err: &ProviderError) -> bool {
    if matches!(err, ProviderError::Throttled { .. }) {
        return true;
    }
    let msg = err.message().to_ascii_lowercase();
    msg.contains("429")
        || msg.contains("resource_exhausted")
        || msg.contains("503")
        || msg.contains("unavailable")
}

/// Options for `GeminiAdapter::generate_image`.
#[derive(Debug, Clone)]
pub struct GeminiImageOptions {
    pub model: String,
    pub aspect_ratio: String,
    pub image_size: String,
    pub background: String,
    pub mime_type: String,
}

impl Default for GeminiImageOptions {
    fn default() -> Self {
        Self {
            model: String::new(),
            aspect_ratio: "1:1".to_string(),
            image_size: DEFAULT_GEMINI_IMAGE_SIZE.to_string(),
            background: "transparent".to_string(),
            mime_type: "image/png".to_string(),
        }
    }
}

/// Direct Gemini API adapter supporting Interactions API, `:generateContent` fallback, and images.
#[derive(Debug, Clone)]
pub struct GeminiAdapter {
    pub provider_id: String,
    pub base_url: String,
    pub text_path: String,
    pub image_path: String,
    pub fallback_text_path: String,
    pub auth: JsonValue,
    pub timeout_s: f64,
    pub text_model: String,
    pub image_model: String,
    pub api_revision: String,
    pub response: JsonValue,
    pub limits: JsonValue,
    pub backoff_schedule_s: Vec<f64>,
}

impl GeminiAdapter {
    pub fn new(provider_id: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            base_url: "https://generativelanguage.googleapis.com".to_string(),
            text_path: "/v1beta/interactions".to_string(),
            image_path: "/v1beta/interactions".to_string(),
            fallback_text_path: "/v1beta/models/{model}:generateContent".to_string(),
            auth: JsonValue::String("none".to_string()),
            timeout_s: 120.0,
            text_model: String::new(),
            image_model: String::new(),
            api_revision: INTERACTIONS_API_REVISION.to_string(),
            response: JsonValue::Object(JsonMap::new()),
            limits: JsonValue::Object(JsonMap::new()),
            backoff_schedule_s: DEFAULT_BACKOFF_SCHEDULE_S.to_vec(),
        }
    }

    pub fn endpoint(&self) -> String {
        join_url(
            &self.base_url,
            &self.text_path.replace("{model}", &self.text_model),
        )
    }

    pub fn build_headers(&self) -> ProviderResult<BTreeMap<String, String>> {
        build_auth_headers(&self.auth)
    }

    pub fn interaction_headers(&self) -> ProviderResult<BTreeMap<String, String>> {
        let mut headers = self.build_headers()?;
        if !self.api_revision.is_empty() {
            headers.insert("Api-Revision".to_string(), self.api_revision.clone());
        }
        Ok(headers)
    }

    /// Generate a structured JSON object via Interactions API, falling back to `:generateContent`.
    /// Returns `(parsed_object, raw_response, model_used)`.
    pub async fn generate_json(
        &self,
        prompt: &str,
        system_instruction: &str,
        schema: Option<&JsonValue>,
        model: &str,
    ) -> ProviderResult<(JsonValue, JsonValue, String)> {
        let target_model = if model.is_empty() {
            self.text_model.clone()
        } else {
            model.to_string()
        };

        match self
            .post_interaction(&target_model, prompt, system_instruction, schema)
            .await
        {
            Ok(doc) => match extract_interaction_text(&doc) {
                Some(text) => {
                    let parsed = parse_json_object(&text)?;
                    Ok((parsed, doc, target_model))
                }
                None => {
                    self.generate_content_json(&target_model, prompt, system_instruction, schema)
                        .await
                }
            },
            Err(err) if is_path_unsupported(&err) => {
                self.generate_content_json(&target_model, prompt, system_instruction, schema)
                    .await
            }
            Err(err) => Err(err),
        }
    }

    /// Generate plain text via Interactions API, falling back to `:generateContent`.
    /// Returns `(text, raw_response, model_used)`.
    pub async fn generate_text(
        &self,
        prompt: &str,
        system_instruction: &str,
        model: &str,
    ) -> ProviderResult<(String, JsonValue, String)> {
        let target_model = if model.is_empty() {
            self.text_model.clone()
        } else {
            model.to_string()
        };

        match self
            .post_interaction(&target_model, prompt, system_instruction, None)
            .await
        {
            Ok(doc) => match extract_interaction_text(&doc) {
                Some(text) => Ok((text, doc, target_model)),
                None => {
                    self.generate_content_text(&target_model, prompt, system_instruction)
                        .await
                }
            },
            Err(err) if is_path_unsupported(&err) => {
                self.generate_content_text(&target_model, prompt, system_instruction)
                    .await
            }
            Err(err) => Err(err),
        }
    }

    /// Generate image bytes via Interactions API or Vertex/`:generateContent`.
    /// Default `image_size` is `"1K"`. Returns `(image_bytes, raw_response, model_used)`.
    pub async fn generate_image(
        &self,
        prompt: &str,
        opts: &GeminiImageOptions,
    ) -> ProviderResult<(Vec<u8>, JsonValue, String)> {
        let target_model = if opts.model.is_empty() {
            self.image_model.clone()
        } else {
            opts.model.clone()
        };
        let image_size = if opts.image_size.trim().is_empty() {
            DEFAULT_GEMINI_IMAGE_SIZE
        } else {
            opts.image_size.trim()
        };

        if self.image_path.contains(":generateContent") {
            return self
                .generate_content_image(
                    prompt,
                    &target_model,
                    &opts.aspect_ratio,
                    image_size,
                    &opts.background,
                    &opts.mime_type,
                )
                .await;
        }

        let url = join_url(&self.base_url, &self.image_path);
        let payload = json!({
            "model": target_model,
            "input": [{"type": "text", "text": prompt}],
            "response_format": {
                "type": "image",
                "background": opts.background,
                "mime_type": opts.mime_type,
                "aspect_ratio": opts.aspect_ratio,
                "image_size": image_size,
            }
        });
        let raw = http_post_json(
            &url,
            &payload,
            &self.interaction_headers()?,
            self.timeout_s,
            &self.provider_id,
        )
        .await?;
        let doc = self.decode_object(&raw)?;
        let img = extract_interaction_image_bytes(&doc)?;
        Ok((img, doc, target_model))
    }

    async fn post_interaction(
        &self,
        target_model: &str,
        prompt: &str,
        system_instruction: &str,
        schema: Option<&JsonValue>,
    ) -> ProviderResult<JsonValue> {
        let input = if !system_instruction.trim().is_empty() {
            json!([
                {"type": "text", "text": system_instruction},
                {"type": "text", "text": prompt}
            ])
        } else {
            json!([{"type": "text", "text": prompt}])
        };
        let mut payload = json!({
            "model": target_model,
            "input": input,
        });
        if let (Some(sch), Some(obj)) = (schema, payload.as_object_mut()) {
            if !matches!(sch, JsonValue::Null) && sch.as_object().is_some_and(|m| !m.is_empty()) {
                obj.insert(
                    "response_format".to_string(),
                    json!({
                        "type": "text",
                        "mime_type": "application/json",
                        "schema": sch,
                    }),
                );
            }
        }
        let url = join_url(
            &self.base_url,
            &self.text_path.replace("{model}", target_model),
        );
        let raw = http_post_json(
            &url,
            &payload,
            &self.interaction_headers()?,
            self.timeout_s,
            &self.provider_id,
        )
        .await?;
        self.decode_object(&raw)
    }

    async fn generate_content_json(
        &self,
        target_model: &str,
        prompt: &str,
        system_instruction: &str,
        schema: Option<&JsonValue>,
    ) -> ProviderResult<(JsonValue, JsonValue, String)> {
        let url = join_url(
            &self.base_url,
            &self.fallback_text_path.replace("{model}", target_model),
        );
        let mut payload = json!({
            "contents": [{"parts": [{"text": prompt}]}]
        });
        if let Some(obj) = payload.as_object_mut() {
            if !system_instruction.trim().is_empty() {
                obj.insert(
                    "systemInstruction".to_string(),
                    json!({"parts": [{"text": system_instruction}]}),
                );
            }
            if let Some(sch) = schema {
                if sch.as_object().is_some_and(|m| !m.is_empty()) {
                    obj.insert(
                        "generationConfig".to_string(),
                        json!({
                            "responseMimeType": "application/json",
                            "responseSchema": sch,
                        }),
                    );
                }
            }
        }

        let raw = http_post_json(
            &url,
            &payload,
            &self.build_headers()?,
            self.timeout_s,
            &self.provider_id,
        )
        .await?;
        let doc = self.decode_object(&raw)?;
        let text = extract_candidate_text(&doc);
        if text.trim().is_empty() {
            return Err(ProviderError::bad_output(
                &self.provider_id,
                format!(
                    "{}: response không có candidates[0].content.parts[0].text.",
                    self.provider_id
                ),
            ));
        }
        let parsed = parse_json_object(&text)?;
        Ok((parsed, doc, target_model.to_string()))
    }

    async fn generate_content_text(
        &self,
        target_model: &str,
        prompt: &str,
        system_instruction: &str,
    ) -> ProviderResult<(String, JsonValue, String)> {
        let url = join_url(
            &self.base_url,
            &self.fallback_text_path.replace("{model}", target_model),
        );
        let mut payload = json!({
            "contents": [{"parts": [{"text": prompt}]}]
        });
        if !system_instruction.trim().is_empty() {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert(
                    "systemInstruction".to_string(),
                    json!({"parts": [{"text": system_instruction}]}),
                );
            }
        }
        let raw = http_post_json(
            &url,
            &payload,
            &self.build_headers()?,
            self.timeout_s,
            &self.provider_id,
        )
        .await?;
        let doc = self.decode_object(&raw)?;
        Ok((extract_candidate_text(&doc), doc, target_model.to_string()))
    }

    async fn generate_content_image(
        &self,
        prompt: &str,
        target_model: &str,
        aspect_ratio: &str,
        image_size: &str,
        background: &str,
        mime_type: &str,
    ) -> ProviderResult<(Vec<u8>, JsonValue, String)> {
        let want_transparent = background.trim().eq_ignore_ascii_case("transparent");
        let effective_prompt = if want_transparent {
            format!(
                "{}\n\n\
                 ISOLATION REQUIREMENT: Place the subject cleanly isolated on a flat, uniform, solid pure \
                 chroma-green (#00FF00) studio backdrop with crisp outer ink contours, zero background scenery, \
                 zero floor shadows, and zero green glow on the subject.",
                prompt.trim()
            )
        } else {
            prompt.trim().to_string()
        };

        let url = join_url(
            &self.base_url,
            &self.image_path.replace("{model}", target_model),
        );
        let payload = json!({
            "contents": [{"role": "user", "parts": [{"text": effective_prompt}]}],
            "generationConfig": {
                "responseModalities": ["IMAGE"],
                "imageConfig": {
                    "aspectRatio": aspect_ratio,
                    "imageSize": image_size,
                    "imageOutputOptions": {"mimeType": mime_type},
                }
            }
        });
        let headers = self.build_headers()?;

        let mut last_bytes: Option<Vec<u8>> = None;
        let max_attempts = self.backoff_schedule_s.len() + 1;
        for attempt in 0..max_attempts {
            match http_post_json(&url, &payload, &headers, self.timeout_s, &self.provider_id).await
            {
                Ok(bytes) => {
                    last_bytes = Some(bytes);
                    break;
                }
                Err(err) => {
                    if !is_transient_gemini_error(&err) || attempt >= self.backoff_schedule_s.len()
                    {
                        return Err(err);
                    }
                    let delay = self.backoff_schedule_s[attempt].max(0.0);
                    tokio::time::sleep(Duration::from_secs_f64(delay)).await;
                }
            }
        }
        let raw = last_bytes.ok_or_else(|| {
            ProviderError::unavailable(&self.provider_id, "gemini image request produced no bytes")
        })?;
        let doc = self.decode_object(&raw)?;
        let mut img_bytes = extract_candidate_image_bytes(&doc)?;
        if want_transparent {
            img_bytes = extract_transparent_rgba(&img_bytes)?;
        }
        if let Ok((cleaned, true)) =
            studio_media::google_flow_logo::remove_google_flow_logo_bytes(&img_bytes)
        {
            img_bytes = cleaned;
        }
        Ok((img_bytes, doc, target_model.to_string()))
    }

    fn decode_object(&self, raw: &[u8]) -> ProviderResult<JsonValue> {
        let doc: JsonValue = serde_json::from_slice(raw).map_err(|e| {
            ProviderError::bad_output(
                &self.provider_id,
                format!(
                    "{}: response không phải JSON hợp lệ ({e}).",
                    self.provider_id
                ),
            )
        })?;
        if !doc.is_object() {
            return Err(ProviderError::bad_output(
                &self.provider_id,
                format!("{}: response JSON không phải object.", self.provider_id),
            ));
        }
        Ok(doc)
    }
}

/// Extract text from an Interactions API envelope (`steps[] -> model_output -> content[] -> text`).
pub fn extract_interaction_text(document: &JsonValue) -> Option<String> {
    let steps = document.get("steps")?.as_array()?;
    let mut chunks = Vec::new();
    for step in steps {
        if step.get("type").and_then(JsonValue::as_str) != Some("model_output") {
            continue;
        }
        let Some(content) = step.get("content").and_then(JsonValue::as_array) else {
            continue;
        };
        for item in content {
            if item.get("type").and_then(JsonValue::as_str) == Some("text") {
                if let Some(text) = item.get("text").and_then(JsonValue::as_str) {
                    chunks.push(text);
                }
            }
        }
    }
    if chunks.is_empty() {
        None
    } else {
        Some(chunks.concat())
    }
}

/// Extract text from a `:generateContent` envelope (`candidates[0].content.parts[].text`).
pub fn extract_candidate_text(document: &JsonValue) -> String {
    let Some(first) = document
        .get("candidates")
        .and_then(JsonValue::as_array)
        .and_then(|arr| arr.first())
    else {
        return String::new();
    };
    let Some(parts) = first
        .get("content")
        .and_then(|c| c.get("parts"))
        .and_then(JsonValue::as_array)
    else {
        return String::new();
    };
    let mut out = String::new();
    for part in parts {
        if let Some(text) = part.get("text").and_then(JsonValue::as_str) {
            out.push_str(text);
        }
    }
    out
}

/// Extract base64 image bytes from an Interactions API envelope.
pub fn extract_interaction_image_bytes(document: &JsonValue) -> ProviderResult<Vec<u8>> {
    let Some(steps) = document.get("steps").and_then(JsonValue::as_array) else {
        return Err(ProviderError::bad_output(
            "gemini",
            "gemini: response không có steps[] (endpoint ảnh trả sai envelope?).",
        ));
    };
    for step in steps {
        if step.get("type").and_then(JsonValue::as_str) != Some("model_output") {
            continue;
        }
        let Some(content) = step.get("content").and_then(JsonValue::as_array) else {
            continue;
        };
        for item in content {
            if item.get("type").and_then(JsonValue::as_str) != Some("image") {
                continue;
            }
            if let Some(data) = item.get("data").and_then(JsonValue::as_str) {
                if !data.is_empty() {
                    return base64::engine::general_purpose::STANDARD
                        .decode(data.trim())
                        .map_err(|e| {
                            ProviderError::bad_output(
                                "gemini",
                                format!("gemini: ảnh base64 không giải mã được ({e})."),
                            )
                        });
                }
            }
        }
    }
    Err(ProviderError::bad_output(
        "gemini",
        "gemini: không tìm thấy ảnh trong steps[] -> model_output -> content[] -> image -> data.",
    ))
}

/// Extract base64 image bytes from a `:generateContent` envelope (`inlineData` / `inline_data`).
pub fn extract_candidate_image_bytes(document: &JsonValue) -> ProviderResult<Vec<u8>> {
    let Some(candidates) = document.get("candidates").and_then(JsonValue::as_array) else {
        return Err(ProviderError::bad_output(
            "gemini",
            "gemini: generateContent image response không có candidates[].",
        ));
    };
    for cand in candidates {
        let Some(parts) = cand
            .get("content")
            .and_then(|c| c.get("parts"))
            .and_then(JsonValue::as_array)
        else {
            continue;
        };
        for part in parts {
            let inline = part.get("inlineData").or_else(|| part.get("inline_data"));
            if let Some(data) = inline
                .and_then(|i| i.get("data"))
                .and_then(JsonValue::as_str)
            {
                if !data.is_empty() {
                    return base64::engine::general_purpose::STANDARD
                        .decode(data.trim())
                        .map_err(|e| {
                            ProviderError::bad_output(
                                "gemini",
                                format!("gemini: inlineData ảnh base64 không giải mã được ({e})."),
                            )
                        });
                }
            }
        }
    }
    Err(ProviderError::bad_output(
        "gemini",
        "gemini: không tìm thấy inlineData ảnh trong candidates[].content.parts[].",
    ))
}

fn parse_json_object(text: &str) -> ProviderResult<JsonValue> {
    let parsed: JsonValue = serde_json::from_str(text).map_err(|e| {
        ProviderError::bad_output(
            "gemini",
            format!("gemini: text trả về không phải JSON hợp lệ ({e})."),
        )
    })?;
    if !parsed.is_object() {
        return Err(ProviderError::bad_output(
            "gemini",
            "gemini: JSON trả về không phải object.",
        ));
    }
    Ok(parsed)
}

/// Build a `GeminiAdapter` from `config/providers.yaml` (`providers.gemini`).
pub fn build_gemini_adapter(config_dir: Option<&Path>) -> ProviderResult<GeminiAdapter> {
    let cfg = load_config(config_dir)?;
    let spec = cfg.provider("gemini")?;
    let settings = spec.settings.as_object();
    let mut adapter = GeminiAdapter::new(&spec.id);
    if let Some(s) = settings {
        if let Some(v) = s.get("base_url").and_then(JsonValue::as_str) {
            adapter.base_url = v.to_string();
        }
        if let Some(v) = s.get("text_path").and_then(JsonValue::as_str) {
            adapter.text_path = v.to_string();
        }
        if let Some(v) = s.get("image_path").and_then(JsonValue::as_str) {
            adapter.image_path = v.to_string();
        }
        if let Some(v) = s.get("fallback_text_path").and_then(JsonValue::as_str) {
            adapter.fallback_text_path = v.to_string();
        }
        if let Some(v) = s.get("auth") {
            adapter.auth = v.clone();
        }
        if let Some(v) = s.get("text_model").and_then(JsonValue::as_str) {
            adapter.text_model = v.to_string();
        }
        if let Some(v) = s.get("image_model").and_then(JsonValue::as_str) {
            adapter.image_model = v.to_string();
        }
        if let Some(v) = s.get("api_revision").and_then(JsonValue::as_str) {
            adapter.api_revision = v.to_string();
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
impl StructuredLlmBridge for GeminiAdapter {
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

    async fn generate_image(
        &self,
        _step: &str,
        prompt: &str,
        aspect_ratio: &str,
        image_size: &str,
        background: &str,
    ) -> ProviderResult<Vec<u8>> {
        let opts = GeminiImageOptions {
            aspect_ratio: aspect_ratio.to_string(),
            image_size: if image_size.trim().is_empty() {
                DEFAULT_GEMINI_IMAGE_SIZE.to_string()
            } else {
                image_size.trim().to_string()
            },
            background: background.to_string(),
            ..GeminiImageOptions::default()
        };
        let (bytes, _, _) = self.generate_image(prompt, &opts).await?;
        Ok(bytes)
    }
}
