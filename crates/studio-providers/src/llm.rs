//! LLM provider configuration, 9Router chat-completion client, and SystemOne HTTP client.
//!
//! Mirrors `app/providers.py` and the remote client from `app/systemone.py`:
//! - 9Router API key: `NIGHTMARE_LLM_API_KEY`, else read-only query
//!   `%APPDATA%\9router\db\data.sqlite` (`SELECT key FROM apiKeys WHERE isActive = 1 ORDER BY createdAt DESC LIMIT 1`).
//! - Never leaks API keys in `public_provider_status` or error messages.

use crate::adapters::base::http_post_json;
use crate::contracts::{ChatMessage, LlmProvider, ProviderError, ProviderResult};
use async_trait::async_trait;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as JsonValue};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use studio_core::systemone::{
    DeterministicSystemOneClient, SystemOneClient, DEFAULT_SYSTEMONE_MODEL,
    SYSTEMONE_COOLDOWN_SECONDS, SYSTEMONE_MODEL_CANDIDATES,
};

/// Read the active local 9Router API key from `%APPDATA%\9router\db\data.sqlite` (read-only).
pub fn local_router_api_key() -> String {
    let Ok(app_data) = std::env::var("APPDATA") else {
        return String::new();
    };
    let trimmed = app_data.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let db_path = PathBuf::from(trimmed)
        .join("9router")
        .join("db")
        .join("data.sqlite");
    read_router_api_key_from_db(&db_path)
}

/// Read the most recent active API key from a 9Router SQLite database in read-only mode.
pub fn read_router_api_key_from_db(db_path: &Path) -> String {
    if !db_path.is_file() {
        return String::new();
    }
    let Ok(conn) = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return String::new();
    };
    conn.query_row(
        "SELECT key FROM apiKeys WHERE isActive = 1 ORDER BY createdAt DESC LIMIT 1",
        [],
        |row| row.get::<_, String>(0),
    )
    .unwrap_or_default()
}

/// Environment-backed provider configuration (never logged or returned with secret values).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderSettings {
    pub openai_api_key: String,
    pub youtube_client_id: String,
    pub youtube_client_secret: String,
    pub llm_mode: String,
    pub router_base_url: String,
    pub router_api_key: String,
    pub router_send_auth: bool,
    pub llm_model: String,
    pub llm_fallback_model: String,
    /// Ordered fallback models (hot-swapped from strategy). When non-empty this replaces
    /// the legacy single `llm_fallback_model`.
    pub llm_fallback_models: Vec<String>,
    /// Muse gateway base URL including `/v1` for `muse-*` LLM models.
    pub muse_base_url: String,
    /// Muse gateway API key (never exposed in status/errors).
    pub muse_api_key: String,
    pub llm_timeout_seconds: u64,
    pub llm_max_retries: usize,
    pub llm_retry_delay_seconds: u64,
}

impl std::fmt::Debug for ProviderSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderSettings")
            .field("llm_mode", &self.llm_mode)
            .field("router_base_url", &self.router_base_url)
            .field("has_router_api_key", &!self.router_api_key.is_empty())
            .field("llm_model", &self.llm_model)
            .field("llm_fallback_model", &self.llm_fallback_model)
            .field("llm_fallback_models", &self.llm_fallback_models)
            .field("muse_base_url", &self.muse_base_url)
            .field("has_muse_api_key", &!self.muse_api_key.is_empty())
            .finish()
    }
}

impl Default for ProviderSettings {
    fn default() -> Self {
        Self {
            openai_api_key: String::new(),
            youtube_client_id: String::new(),
            youtube_client_secret: String::new(),
            llm_mode: "router".to_string(),
            router_base_url: "http://localhost:20128/v1".to_string(),
            router_api_key: String::new(),
            router_send_auth: true,
            llm_model: "minh".to_string(),
            llm_fallback_model: "cl/google/gemini-3.8-flash".to_string(),
            llm_fallback_models: Vec::new(),
            muse_base_url: "http://127.0.0.1:18610/v1".to_string(),
            muse_api_key: String::new(),
            llm_timeout_seconds: 600,
            llm_max_retries: 3,
            llm_retry_delay_seconds: 15,
        }
    }
}

impl ProviderSettings {
    pub fn from_environment() -> Self {
        let env_str = |k: &str| std::env::var(k).unwrap_or_default();
        let llm_mode = {
            let m = env_str("NIGHTMARE_LLM_MODE").trim().to_ascii_lowercase();
            if m.is_empty() {
                "muse2api".to_string()
            } else {
                m
            }
        };
        let is_muse = llm_mode == "muse2api";
        let muse_base = {
            let u = env_str("NIGHTMARE_MUSE2API_URL")
                .trim()
                .trim_end_matches('/')
                .to_string();
            if u.is_empty() {
                "http://127.0.0.1:18610".to_string()
            } else {
                u
            }
        };
        let router_api_key = if is_muse {
            let muse_k = env_str("MUSE2API_KEY");
            if !muse_k.trim().is_empty() {
                muse_k.trim().to_string()
            } else {
                let alt = env_str("NIGHTMARE_MUSE2API_KEY");
                if !alt.trim().is_empty() {
                    alt.trim().to_string()
                } else {
                    env_str("NIGHTMARE_LLM_API_KEY").trim().to_string()
                }
            }
        } else {
            let explicit = env_str("NIGHTMARE_LLM_API_KEY");
            if !explicit.is_empty() {
                explicit
            } else {
                local_router_api_key()
            }
        };
        let raw_model = env_str("NIGHTMARE_LLM_MODEL").trim().to_string();
        let muse_model = env_str("NIGHTMARE_MUSE2API_LLM_MODEL").trim().to_string();
        let llm_model = if is_muse {
            if !raw_model.is_empty() && raw_model != "mrkane" {
                raw_model
            } else if !muse_model.is_empty() {
                muse_model
            } else {
                "muse-spark".to_string()
            }
        } else if !raw_model.is_empty() && raw_model != "mrkane" {
            raw_model
        } else {
            "minh".to_string()
        };
        let raw_fb = env_str("NIGHTMARE_LLM_FALLBACK_MODEL").trim().to_string();
        let llm_fallback_model = if is_muse {
            raw_fb
        } else if !raw_fb.is_empty() && raw_fb != "gemini/gemini-3-flash-preview" {
            raw_fb
        } else {
            "cl/google/gemini-3.8-flash".to_string()
        };
        let router_send_auth = matches!(
            env_str("NIGHTMARE_LLM_SEND_AUTH")
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "" | "1" | "true" | "yes"
        );
        let router_base_url = {
            let u = env_str("NIGHTMARE_LLM_BASE_URL").trim().to_string();
            if !u.is_empty() {
                u
            } else if is_muse {
                format!("{muse_base}/v1")
            } else {
                "http://localhost:20128/v1".to_string()
            }
        };
        let muse_api_key = {
            let primary = env_str("MUSE2API_KEY");
            if !primary.trim().is_empty() {
                primary.trim().to_string()
            } else {
                env_str("NIGHTMARE_MUSE2API_API_KEY").trim().to_string()
            }
        };
        Self {
            openai_api_key: env_str("NIGHTMARE_OPENAI_API_KEY"),
            youtube_client_id: env_str("NIGHTMARE_YOUTUBE_CLIENT_ID"),
            youtube_client_secret: env_str("NIGHTMARE_YOUTUBE_CLIENT_SECRET"),
            llm_mode,
            router_base_url,
            router_api_key,
            router_send_auth,
            llm_model,
            llm_fallback_model,
            llm_fallback_models: Vec::new(),
            muse_base_url: format!("{muse_base}/v1"),
            muse_api_key,
            llm_timeout_seconds: env_str("NIGHTMARE_LLM_TIMEOUT_SECONDS")
                .trim()
                .parse()
                .unwrap_or(600),
            llm_max_retries: env_str("NIGHTMARE_LLM_MAX_RETRIES")
                .trim()
                .parse()
                .unwrap_or(3)
                .max(1),
            llm_retry_delay_seconds: env_str("NIGHTMARE_LLM_RETRY_DELAY_SECONDS")
                .trim()
                .parse()
                .unwrap_or(15),
        }
    }
}

/// Safe presence-only readiness metadata suitable for the browser API (zero secrets!).
pub fn public_provider_status(settings: &ProviderSettings) -> JsonValue {
    json!({
        "openai": {
            "configured": !settings.openai_api_key.is_empty(),
            "mode": "optional",
        },
        "llm": {
            "configured": !settings.router_base_url.is_empty()
                && !settings.router_api_key.is_empty()
                && matches!(settings.llm_mode.as_str(), "router" | "muse2api"),
            "mode": format!("{}: {}", settings.llm_mode, settings.llm_model),
        },
        "youtube": {
            "configured": !settings.youtube_client_id.is_empty()
                && !settings.youtube_client_secret.is_empty(),
            "mode": "manual approval required",
        },
        "local": {
            "configured": true,
            "mode": "local workflow services",
        },
    })
}

/// Parse either standard JSON or OpenAI-style SSE content from a chat-completion response.
pub fn parse_chat_completion(raw: &str) -> ProviderResult<String> {
    let mut streamed = String::new();
    for line in raw.lines() {
        if !line.starts_with("data: ") || line == "data: [DONE]" {
            continue;
        }
        let Ok(chunk) = serde_json::from_str::<JsonValue>(&line[6..]) else {
            continue;
        };
        if let Some(piece) = chunk
            .get("choices")
            .and_then(JsonValue::as_array)
            .and_then(|a| a.first())
            .and_then(|c| c.get("delta"))
            .and_then(|d| d.get("content"))
            .and_then(JsonValue::as_str)
        {
            streamed.push_str(piece);
        }
    }
    if !streamed.is_empty() {
        return Ok(streamed.trim().to_string());
    }

    let mut parsed_obj: Option<JsonValue> = None;
    if let Ok(v) = serde_json::from_str::<JsonValue>(raw) {
        if v.is_object() {
            parsed_obj = Some(v);
        }
    }
    if parsed_obj.is_none() {
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with("data:") {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<JsonValue>(trimmed) {
                if v.is_object() {
                    parsed_obj = Some(v);
                    break;
                }
            }
        }
    }
    let data = parsed_obj.ok_or_else(|| {
        ProviderError::bad_output("llm", "LLM response did not contain a chat completion")
    })?;
    let payload = data.get("data").unwrap_or(&data);
    let content = payload
        .get("choices")
        .and_then(JsonValue::as_array)
        .and_then(|a| a.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim();
    if content.is_empty() {
        return Err(ProviderError::bad_output(
            "llm",
            "LLM response did not contain a chat completion",
        ));
    }
    Ok(content.to_string())
}

/// Offline provider for tests and explicit `NIGHTMARE_LLM_MODE=mock` mode.
#[derive(Debug, Clone, Default)]
pub struct DeterministicLLMProvider;

#[async_trait]
impl LlmProvider for DeterministicLLMProvider {
    fn name(&self) -> &str {
        "mock"
    }

    async fn generate(&self, messages: &[ChatMessage]) -> ProviderResult<String> {
        let last = messages
            .last()
            .ok_or_else(|| ProviderError::invalid_input("mock", "LLM messages cannot be empty"))?;
        Ok(last.content.trim().to_string())
    }
}

/// 9Router OpenAI-compatible LLM provider with retry and explicit model fallback.
#[derive(Debug, Clone)]
pub struct RouterLLMProvider {
    pub settings: ProviderSettings,
}

impl RouterLLMProvider {
    pub fn new(settings: ProviderSettings) -> Self {
        Self { settings }
    }

    /// Ordered `(base_url, model)` attempts: primary first, then configured fallbacks.
    /// `muse-*` models route to the Muse gateway, everything else to 9Router.
    pub fn models_to_try(&self) -> Vec<(String, String)> {
        let mut models: Vec<String> = Vec::new();
        let mut raw: Vec<&str> = vec![self.settings.llm_model.as_str()];
        if self.settings.llm_fallback_models.is_empty() {
            raw.push(self.settings.llm_fallback_model.as_str());
        } else {
            raw.extend(self.settings.llm_fallback_models.iter().map(String::as_str));
        }
        for candidate in raw {
            let trimmed = candidate.trim();
            if !trimmed.is_empty() && !models.iter().any(|m| m.eq_ignore_ascii_case(trimmed)) {
                models.push(trimmed.to_string());
            }
        }
        models
            .into_iter()
            .map(|model| (self.base_url_for_model(&model), model))
            .collect()
    }

    fn base_url_for_model(&self, model: &str) -> String {
        if is_muse_llm_model(model) {
            let base = self.settings.muse_base_url.trim_end_matches('/');
            if base.is_empty() {
                "http://127.0.0.1:18610/v1".to_string()
            } else {
                base.to_string()
            }
        } else {
            self.settings.router_base_url.trim_end_matches('/').to_string()
        }
    }

    async fn request_once(
        &self,
        base_url: &str,
        model: &str,
        messages: &[ChatMessage],
    ) -> ProviderResult<String> {
        let payload = json!({
            "model": model,
            "messages": messages,
            "stream": false,
        });
        let mut headers = BTreeMap::new();
        let auth_key = if is_muse_llm_model(model) {
            self.settings.muse_api_key.trim()
        } else if self.settings.router_send_auth {
            self.settings.router_api_key.trim()
        } else {
            ""
        };
        if !auth_key.is_empty() {
            headers.insert(
                "Authorization".to_string(),
                format!("Bearer {auth_key}"),
            );
        }
        let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
        let bytes = http_post_json(
            &url,
            &payload,
            &headers,
            self.settings.llm_timeout_seconds.max(5) as f64,
            "router",
        )
        .await?;
        let text = std::str::from_utf8(&bytes).map_err(|e| {
            ProviderError::bad_output("router", format!("Invalid UTF-8 from LLM router: {e}"))
        })?;
        parse_chat_completion(text)
    }
}

#[async_trait]
impl LlmProvider for RouterLLMProvider {
    fn name(&self) -> &str {
        "router"
    }

    async fn generate(&self, messages: &[ChatMessage]) -> ProviderResult<String> {
        let models = self.models_to_try();
        let retries = self.settings.llm_max_retries.max(1);
        let mut last_err: Option<ProviderError> = None;

        for (base_url, model) in &models {
            for attempt in 0..retries {
                match self.request_once(base_url, model, messages).await {
                    Ok(content) => return Ok(content),
                    Err(err @ ProviderError::QuotaExceeded { .. })
                    | Err(err @ ProviderError::InvalidInput { .. }) => {
                        last_err = Some(err);
                        break;
                    }
                    Err(err) => {
                        last_err = Some(err);
                    }
                }
                if attempt + 1 < retries {
                    let delay = self.settings.llm_retry_delay_seconds * (1u64 << attempt.min(6));
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                }
            }
        }
        let detail = last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown error".to_string());
        Err(ProviderError::unavailable(
            "router",
            format!("LLM request failed after model fallback: {detail}"),
        ))
    }
}

/// True when an LLM model ID belongs to the Muse gateway (`muse-spark`, `muse-*`).
pub fn is_muse_llm_model(model: &str) -> bool {
    model.trim().to_ascii_lowercase().starts_with("muse-")
}

/// Build the configured `LlmProvider` (`muse2api`, `router`, or `mock`).
pub fn configured_llm_provider(
    settings: &ProviderSettings,
) -> ProviderResult<Arc<dyn LlmProvider>> {
    match settings.llm_mode.as_str() {
        "mock" => Ok(Arc::new(DeterministicLLMProvider)),
        "router" | "muse2api" => Ok(Arc::new(RouterLLMProvider::new(settings.clone()))),
        other => Err(ProviderError::config(
            "llm",
            format!("NIGHTMARE_LLM_MODE must be 'muse2api', 'router', or 'mock', got '{other}'"),
        )),
    }
}

// ---------------------------------------------------------------------------
// RouterSystemOneClient (600s model cooldown + DeterministicSystemOneClient fallback)
// ---------------------------------------------------------------------------

fn epoch_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Remote 9Router client implementing `studio_core::systemone::SystemOneClient`
/// with 600s per-model cooldown and fallback to `DeterministicSystemOneClient`.
#[derive(Clone)]
pub struct RouterSystemOneClient {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub timeout_s: f64,
    pub cooldown_seconds: f64,
    pub fallback: DeterministicSystemOneClient,
    cooldowns: Arc<Mutex<HashMap<String, f64>>>,
}

impl std::fmt::Debug for RouterSystemOneClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RouterSystemOneClient")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("cooldown_seconds", &self.cooldown_seconds)
            .finish()
    }
}

impl RouterSystemOneClient {
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: Option<String>,
        config_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            api_key: api_key.into(),
            model: model.unwrap_or_else(|| DEFAULT_SYSTEMONE_MODEL.to_string()),
            timeout_s: 30.0,
            cooldown_seconds: SYSTEMONE_COOLDOWN_SECONDS,
            fallback: DeterministicSystemOneClient::new(config_dir),
            cooldowns: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn candidates(&self) -> Vec<String> {
        let mut out = vec![self.model.clone()];
        for c in SYSTEMONE_MODEL_CANDIDATES {
            if !out.iter().any(|m| m == c) {
                out.push(c.to_string());
            }
        }
        out
    }

    pub fn is_on_cooldown(&self, model: &str, now: f64) -> bool {
        let map = self.cooldowns.lock().unwrap_or_else(|e| e.into_inner());
        map.get(model).copied().unwrap_or(0.0) > now
    }

    pub fn mark_cooldown(&self, model: &str, now: f64) {
        let mut map = self.cooldowns.lock().unwrap_or_else(|e| e.into_inner());
        map.insert(model.to_string(), now + self.cooldown_seconds);
    }

    /// Async evaluation against 9Router candidates with fallback to deterministic rules.
    pub async fn evaluate_async(&self, state: &JsonValue, questions: &JsonValue) -> JsonValue {
        let now = epoch_now();
        let prompt = format!(
            "Evaluate the following horror scene state and answer every question strictly as JSON.\n\
             STATE: {state}\nQUESTIONS: {questions}\nReturn JSON object keyed by question id."
        );
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let mut headers = BTreeMap::new();
        if !self.api_key.is_empty() {
            headers.insert(
                "Authorization".to_string(),
                format!("Bearer {}", self.api_key),
            );
        }

        for candidate in self.candidates() {
            if self.is_on_cooldown(&candidate, now) {
                continue;
            }
            let payload = json!({
                "model": candidate,
                "messages": [
                    {"role": "system", "content": "You are SystemOne cinematic pacing evaluator. Return JSON only."},
                    {"role": "user", "content": prompt}
                ],
                "stream": false,
            });
            match http_post_json(&url, &payload, &headers, self.timeout_s, "systemone").await {
                Ok(bytes) => {
                    if let Ok(raw) = std::str::from_utf8(&bytes) {
                        if let Ok(content) = parse_chat_completion(raw) {
                            if let Ok(parsed) =
                                crate::adapters::router_text::parse_router_json_object(&content)
                            {
                                return parsed;
                            }
                        }
                    }
                    self.mark_cooldown(&candidate, epoch_now());
                }
                Err(_) => {
                    self.mark_cooldown(&candidate, epoch_now());
                }
            }
        }
        self.fallback
            .evaluate(state, questions)
            .unwrap_or_else(|_| json!({}))
    }
}

impl SystemOneClient for RouterSystemOneClient {
    fn evaluate(&self, state: &JsonValue, questions: &JsonValue) -> anyhow::Result<JsonValue> {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let client = self.clone();
            let s = state.clone();
            let q = questions.clone();
            let res =
                tokio::task::block_in_place(move || handle.block_on(client.evaluate_async(&s, &q)));
            return Ok(res);
        }
        self.fallback.evaluate(state, questions)
    }
}
