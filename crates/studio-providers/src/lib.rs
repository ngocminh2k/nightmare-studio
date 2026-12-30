//! External provider registry, HTTP/CLI adapters, TTS, muse2api/CDP/Veo, LLM, Discovery, YouTube & Watchdog.

pub mod adapters;
pub mod audio;
pub mod capabilities;
pub mod contracts;
pub mod discovery;
pub mod health;
pub mod llm;
pub mod media;
pub mod models;
pub mod registry;
pub mod sfx;
pub mod story_tts;
pub mod tts;
pub mod watchdog;
pub mod youtube;

pub use capabilities::StudioCapabilities;
pub use contracts::{
    AudioProvider, ChatMessage, GeneratedAsset, LlmProvider, MediaProvider, MediaRequest,
    ProviderAdapter, ProviderError, ProviderErrorKind, ProviderResult, SourceProvider, SourceStory,
    StructuredLlmBridge, TtsRequest,
};
pub use health::{
    cooldown_seconds_for, is_quota_error, is_throttle_error, probe, provider_health,
    CircuitBreaker, HealthState, ProbeResult, QUOTA_MARKERS, THROTTLE_MARKERS,
};
pub use media::{CanvasCDPSettings, Muse2ApiMediaProvider};
pub use registry::{default_registry, ProviderRegistry, ResolvedRoute};
