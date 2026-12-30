//! Provider contracts (PLATFORM_ARCHITECTURE §4.4, D-101).
//!
//! Mirrors `app/platform/contracts.py`. Every external system is accessed through
//! async traits and classified `ProviderError` variants. Adapters perform I/O only
//! and never return placeholder artifacts (pink noise, silence, mock bytes).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use thiserror::Error;

/// Coarse failure classification matching Python `ProviderError.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderErrorKind {
    Unavailable,
    Throttled,
    InvalidInput,
    Quota,
    BadOutput,
    Config,
}

impl ProviderErrorKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::Throttled => "throttled",
            Self::InvalidInput => "invalid_input",
            Self::Quota => "quota",
            Self::BadOutput => "bad_output",
            Self::Config => "config",
        }
    }
}

/// Classified provider error so callers can distinguish retry, cooldown, block, and fatal errors.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum ProviderError {
    #[error("{message}")]
    Unavailable {
        provider_id: String,
        message: String,
    },
    #[error("{message}")]
    Throttled {
        provider_id: String,
        message: String,
        retry_at: Option<i64>,
    },
    #[error("{message}")]
    InvalidInput {
        provider_id: String,
        message: String,
    },
    #[error("{message}")]
    QuotaExceeded {
        provider_id: String,
        message: String,
        retry_at: Option<i64>,
    },
    #[error("{message}")]
    BadOutput {
        provider_id: String,
        message: String,
    },
    #[error("{message}")]
    Config {
        provider_id: String,
        message: String,
    },
}

impl ProviderError {
    pub fn unavailable(provider_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Unavailable {
            provider_id: provider_id.into(),
            message: message.into(),
        }
    }

    pub fn throttled(provider_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Throttled {
            provider_id: provider_id.into(),
            message: message.into(),
            retry_at: None,
        }
    }

    /// Throttled with an explicit resume time (Unix epoch seconds, UTC).
    pub fn throttled_until(
        provider_id: impl Into<String>,
        message: impl Into<String>,
        retry_at: i64,
    ) -> Self {
        Self::Throttled {
            provider_id: provider_id.into(),
            message: message.into(),
            retry_at: Some(retry_at),
        }
    }

    pub fn invalid_input(provider_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::InvalidInput {
            provider_id: provider_id.into(),
            message: message.into(),
        }
    }

    pub fn quota_exceeded(provider_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::QuotaExceeded {
            provider_id: provider_id.into(),
            message: message.into(),
            retry_at: None,
        }
    }

    /// Quota exceeded with an explicit resume time (Unix epoch seconds, UTC).
    pub fn quota_exceeded_until(
        provider_id: impl Into<String>,
        message: impl Into<String>,
        retry_at: i64,
    ) -> Self {
        Self::QuotaExceeded {
            provider_id: provider_id.into(),
            message: message.into(),
            retry_at: Some(retry_at),
        }
    }

    /// Unix epoch seconds when a throttled/quota error may be retried, if known.
    pub fn retry_at(&self) -> Option<i64> {
        match self {
            Self::Throttled { retry_at, .. } | Self::QuotaExceeded { retry_at, .. } => *retry_at,
            _ => None,
        }
    }

    pub fn is_quota_or_throttle(&self) -> bool {
        matches!(self, Self::Throttled { .. } | Self::QuotaExceeded { .. })
    }

    pub fn bad_output(provider_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::BadOutput {
            provider_id: provider_id.into(),
            message: message.into(),
        }
    }

    pub fn config(provider_id: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Config {
            provider_id: provider_id.into(),
            message: message.into(),
        }
    }

    pub fn kind(&self) -> ProviderErrorKind {
        match self {
            Self::Unavailable { .. } => ProviderErrorKind::Unavailable,
            Self::Throttled { .. } => ProviderErrorKind::Throttled,
            Self::InvalidInput { .. } => ProviderErrorKind::InvalidInput,
            Self::QuotaExceeded { .. } => ProviderErrorKind::Quota,
            Self::BadOutput { .. } => ProviderErrorKind::BadOutput,
            Self::Config { .. } => ProviderErrorKind::Config,
        }
    }

    pub fn kind_str(&self) -> &'static str {
        self.kind().as_str()
    }

    pub fn provider_id(&self) -> &str {
        match self {
            Self::Unavailable { provider_id, .. }
            | Self::Throttled { provider_id, .. }
            | Self::InvalidInput { provider_id, .. }
            | Self::QuotaExceeded { provider_id, .. }
            | Self::BadOutput { provider_id, .. }
            | Self::Config { provider_id, .. } => provider_id.as_str(),
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Unavailable { message, .. }
            | Self::Throttled { message, .. }
            | Self::InvalidInput { message, .. }
            | Self::QuotaExceeded { message, .. }
            | Self::BadOutput { message, .. }
            | Self::Config { message, .. } => message.as_str(),
        }
    }
}

impl From<studio_core::config_loader::ConfigError> for ProviderError {
    fn from(err: studio_core::config_loader::ConfigError) -> Self {
        Self::config("config", err.0)
    }
}

impl From<studio_media::MediaError> for ProviderError {
    fn from(err: studio_media::MediaError) -> Self {
        Self::bad_output("media", err.to_string())
    }
}

impl From<std::io::Error> for ProviderError {
    fn from(err: std::io::Error) -> Self {
        Self::unavailable("io", err.to_string())
    }
}

pub type ProviderResult<T> = Result<T, ProviderError>;

/// One chat message in OpenAI-compatible `{role, content}` format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".to_string(),
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".to_string(),
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".to_string(),
            content: content.into(),
        }
    }
}

/// One media job: a prompt in, one file out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaRequest {
    pub prompt: String,
    pub out_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_path: Option<PathBuf>,
    #[serde(default)]
    pub params: BTreeMap<String, JsonValue>,
}

impl MediaRequest {
    pub fn image(prompt: impl Into<String>, out_path: PathBuf) -> Self {
        Self {
            prompt: prompt.into(),
            out_path,
            image_path: None,
            params: BTreeMap::new(),
        }
    }

    pub fn video(prompt: impl Into<String>, image_path: PathBuf, out_path: PathBuf) -> Self {
        Self {
            prompt: prompt.into(),
            out_path,
            image_path: Some(image_path),
            params: BTreeMap::new(),
        }
    }
}

/// One TTS synthesis request (TTS_PROVIDER_SPEC §5.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TtsRequest {
    pub text: String,
    pub voice_id: String,
    pub out_path: PathBuf,
    #[serde(default = "default_speed")]
    pub speed: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default = "default_format")]
    pub fmt: String,
}

fn default_speed() -> f64 {
    1.0
}

fn default_format() -> String {
    "mp3".to_string()
}

impl TtsRequest {
    pub fn new(text: impl Into<String>, voice_id: impl Into<String>, out_path: PathBuf) -> Self {
        Self {
            text: text.into(),
            voice_id: voice_id.into(),
            out_path,
            speed: 1.0,
            language: None,
            fmt: "mp3".to_string(),
        }
    }

    pub fn word_count(&self) -> usize {
        self.text.split_whitespace().count()
    }
}

/// Artifact metadata produced by a media or audio generation call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeneratedAsset {
    pub path: PathBuf,
    pub provider_id: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub mime_type: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub metadata: JsonMap<String, JsonValue>,
}

impl GeneratedAsset {
    pub fn from_file(
        path: PathBuf,
        provider_id: impl Into<String>,
        model: impl Into<String>,
        mime_type: impl Into<String>,
    ) -> Self {
        let size_bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        Self {
            path,
            provider_id: provider_id.into(),
            model: model.into(),
            mime_type: mime_type.into(),
            size_bytes,
            metadata: JsonMap::new(),
        }
    }
}

/// Story fetched from an external discovery provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceStory {
    pub title: String,
    pub url: String,
    pub text: String,
}

/// Low-level transport adapter (`http_json`, `openai_compatible`, `command`).
#[async_trait]
pub trait ProviderAdapter: Send + Sync {
    fn provider_id(&self) -> &str;
    fn kind(&self) -> &str;
    fn endpoint(&self) -> String;

    async fn fetch(&self, context: &BTreeMap<String, JsonValue>) -> ProviderResult<Vec<u8>>;

    async fn fetch_to_file(
        &self,
        context: &BTreeMap<String, JsonValue>,
        out_path: &Path,
    ) -> ProviderResult<PathBuf> {
        let bytes = self.fetch(context).await?;
        if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(out_path, bytes)?;
        Ok(out_path.to_path_buf())
    }
}

/// Chat-completion LLM provider contract.
#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn name(&self) -> &str;

    async fn generate(&self, messages: &[ChatMessage]) -> ProviderResult<String>;
}

/// Structured text/JSON/image bridge used by Mode C, story markup, SFX planning, and YouTube packaging.
#[async_trait]
pub trait StructuredLlmBridge: Send + Sync {
    async fn generate_json(
        &self,
        step: &str,
        prompt: &str,
        system_instruction: &str,
        schema: &JsonValue,
    ) -> ProviderResult<JsonValue>;

    async fn generate_text(
        &self,
        step: &str,
        prompt: &str,
        system_instruction: &str,
    ) -> ProviderResult<String> {
        let _ = (step, prompt, system_instruction);
        Err(ProviderError::config(
            "llm_bridge",
            "generate_text is not implemented by this bridge",
        ))
    }

    async fn generate_image(
        &self,
        step: &str,
        prompt: &str,
        aspect_ratio: &str,
        image_size: &str,
        background: &str,
    ) -> ProviderResult<Vec<u8>> {
        let _ = (step, prompt, aspect_ratio, image_size, background);
        Err(ProviderError::config(
            "llm_bridge",
            "generate_image is not implemented by this bridge",
        ))
    }
}

/// Scene image and motion clip provider contract.
#[async_trait]
pub trait MediaProvider: Send + Sync {
    fn name(&self) -> &str;

    async fn generate_image(&self, prompt: &str, output_path: &Path) -> ProviderResult<PathBuf>;

    /// Generate an image with explicit multi-character reference images (`@Image1..@ImageN`).
    async fn generate_image_with_references(
        &self,
        prompt: &str,
        reference_images: &[PathBuf],
        output_path: &Path,
    ) -> ProviderResult<PathBuf> {
        let _ = reference_images;
        self.generate_image(prompt, output_path).await
    }

    /// Generate an image with optional references, aspect ratio, and background (`transparent` / `opaque`).
    async fn generate_image_with_options(
        &self,
        prompt: &str,
        reference_images: &[PathBuf],
        aspect_ratio: Option<&str>,
        background: Option<&str>,
        output_path: &Path,
    ) -> ProviderResult<PathBuf> {
        let _ = (aspect_ratio, background);
        self.generate_image_with_references(prompt, reference_images, output_path)
            .await
    }

    async fn generate_video(
        &self,
        image_path: &Path,
        motion_prompt: &str,
        output_path: &Path,
        duration_s: Option<u32>,
    ) -> ProviderResult<PathBuf>;

    /// Generate a single multi-shot clip anchored to multiple reference frames (`@Image1..@ImageN`).
    async fn generate_video_multishot(
        &self,
        image_paths: &[PathBuf],
        motion_prompt: &str,
        output_path: &Path,
        duration_s: Option<u32>,
    ) -> ProviderResult<PathBuf> {
        let Some(first) = image_paths.first() else {
            return Err(ProviderError::invalid_input(
                self.name(),
                "generate_video_multishot requires at least one reference image",
            ));
        };
        self.generate_video(first, motion_prompt, output_path, duration_s)
            .await
    }

    /// Maximum supported duration (seconds) for one multi-shot video request.
    fn multishot_max_duration_s(&self) -> u32 {
        10
    }

    /// Maximum supported reference images per multi-shot video request.
    fn multishot_max_images(&self) -> usize {
        4
    }

    /// Whether the provider binds multi-shot reference images via `@Image1`/`@Image2` tags.
    fn multishot_uses_at_image_tags(&self) -> bool {
        false
    }

    /// Configured video model name for multi-model gateways (`None` when not applicable).
    fn video_model_name(&self) -> Option<&str> {
        None
    }

    /// Best-effort trace of the last successful generation: `(model, fallback_from)`.
    /// Providers that support fallback override this; concurrent calls may race.
    fn last_model_info(&self) -> Option<(String, Option<String>)> {
        None
    }
}

/// Speech synthesis provider contract.
#[async_trait]
pub trait AudioProvider: Send + Sync {
    fn name(&self) -> &str;

    async fn generate_speech(
        &self,
        text: &str,
        output_path: &Path,
        voice: Option<&str>,
        speed: Option<f64>,
    ) -> ProviderResult<PathBuf>;

    async fn generate_speech_with_instruct(
        &self,
        text: &str,
        output_path: &Path,
        voice: Option<&str>,
        speed: Option<f64>,
        _instruct: Option<&str>,
    ) -> ProviderResult<PathBuf> {
        self.generate_speech(text, output_path, voice, speed).await
    }

    async fn generate_continuous_speech(
        &self,
        text: &str,
        output_path: &Path,
        voice: Option<&str>,
        speed: Option<f64>,
    ) -> ProviderResult<PathBuf> {
        self.generate_speech(text, output_path, voice, speed).await
    }
}

/// Story discovery source contract.
#[async_trait]
pub trait SourceProvider: Send + Sync {
    fn name(&self) -> &str;

    async fn discover(
        &self,
        existing_urls: &std::collections::HashSet<String>,
    ) -> ProviderResult<SourceStory>;
}
