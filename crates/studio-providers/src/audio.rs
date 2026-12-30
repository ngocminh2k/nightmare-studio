//! High-level audio providers (VoiceStudio, Edge TTS, Registry 4-layer TTS).
//!
//! Mirrors `app/audio.py`. Enforces AGENTS §4.1 & D-102:
//! - Missing `NIGHTMARE_AUDIO_MODE` is a hard configuration error.
//! - Synthetic/deterministic providers (`deterministic`, `mock`, `silence`, `pink_noise`)
//!   are rejected unless `NIGHTMARE_ALLOW_SYNTHETIC_MEDIA=1`.
//! - Never falls back to pink noise or silence.

use crate::adapters::base::{http_get_json, http_post_json, http_post_json_value};
use crate::contracts::{AudioProvider, ProviderError, ProviderResult, TtsRequest};
use crate::tts::{TtsService, VoiceRegistry};
use async_trait::async_trait;
use regex::Regex;
use reqwest::multipart::{Form, Part};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as JsonValue};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use studio_core::acting_direction::load_acting_policy;
use studio_core::config_loader::{
    strip_url_credentials, ALLOW_SYNTHETIC_ENV, SYNTHETIC_PROVIDER_IDS,
};
use studio_media::ffmpeg::concat_audio_files;
use tempfile::TempDir;
use tokio::process::Command;
use url::Url;

pub const LEGACY_AUDIO_MODES: [&str; 2] = ["voice_studio", "edge_tts"];

fn hex_id_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^[0-9a-f]{8}$").unwrap_or_else(|e| panic!("invalid hex id regex: {e}"))
    })
}

fn sentence_split_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[.!?]\s+").unwrap_or_else(|e| panic!("invalid sentence split regex: {e}"))
    })
}

/// Settings for audio narration and VoiceStudio synthesis.
///
/// `audio_mode` intentionally has no default: empty mode fails closed (D-102).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioSettings {
    pub audio_mode: String,
    pub voice_studio_url: String,
    pub default_voice: String,
    pub default_model: String,
    pub response_format: String,
    pub timeout_seconds: u64,
    pub num_step: u32,
    pub guidance_scale: f64,
    pub language: String,
    pub speed: f64,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            audio_mode: String::new(),
            voice_studio_url: "http://127.0.0.1:3900".to_string(),
            default_voice: "mrkane".to_string(),
            default_model: "omnivoice".to_string(),
            response_format: "mp3".to_string(),
            timeout_seconds: 60,
            num_step: 32,
            guidance_scale: 2.0,
            language: "en".to_string(),
            speed: 1.0,
        }
    }
}

impl AudioSettings {
    pub fn from_environment() -> Self {
        let env_str = |k: &str, d: &str| {
            std::env::var(k)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| d.to_string())
        };
        let audio_mode = std::env::var("NIGHTMARE_AUDIO_MODE")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let voice_studio_url = env_str("NIGHTMARE_VOICE_STUDIO_URL", "http://127.0.0.1:3900")
            .trim_end_matches('/')
            .to_string();
        Self {
            audio_mode,
            voice_studio_url,
            default_voice: env_str("NIGHTMARE_AUDIO_VOICE", "mrkane"),
            default_model: env_str("NIGHTMARE_AUDIO_MODEL", "omnivoice"),
            response_format: env_str("NIGHTMARE_AUDIO_FORMAT", "mp3"),
            timeout_seconds: env_str("NIGHTMARE_AUDIO_TIMEOUT_SECONDS", "60")
                .parse()
                .unwrap_or(60),
            num_step: env_str("NIGHTMARE_AUDIO_NUM_STEP", "32")
                .parse()
                .unwrap_or(32),
            guidance_scale: env_str("NIGHTMARE_AUDIO_GUIDANCE_SCALE", "2.0")
                .parse()
                .unwrap_or(2.0),
            language: env_str("NIGHTMARE_AUDIO_LANGUAGE", "en"),
            speed: env_str("NIGHTMARE_AUDIO_SPEED", "1.0")
                .parse()
                .unwrap_or(1.0),
        }
    }
}

/// Split a VoiceStudio URL (optionally containing `?pin=XXXXXX`) into
/// `(base_url, {"X-OmniVoice-Pin": "XXXXXX"})`.
pub fn parse_voicestudio_endpoint(raw_url: &str) -> (String, BTreeMap<String, String>) {
    let cleaned = raw_url.trim();
    if cleaned.is_empty() {
        return ("http://127.0.0.1:3900".to_string(), BTreeMap::new());
    }
    let Ok(parsed) = Url::parse(cleaned) else {
        return (cleaned.trim_end_matches('/').to_string(), BTreeMap::new());
    };
    let mut headers = BTreeMap::new();
    for (k, v) in parsed.query_pairs() {
        if k == "pin" {
            let pin = v.trim();
            if !pin.is_empty() {
                headers.insert("X-OmniVoice-Pin".to_string(), pin.to_string());
            }
        }
    }
    let mut base = format!("{}://{}", parsed.scheme(), parsed.host_str().unwrap_or(""));
    if let Some(port) = parsed.port() {
        base.push_str(&format!(":{port}"));
    }
    let path = parsed.path().trim_end_matches('/');
    base.push_str(path);
    (base, headers)
}

/// VoiceStudio TTS provider calling `/v1/audio/speech` with `/profiles` name->UUID caching
/// and `omnivoice` vs `cosyvoice` parameter gating.
#[derive(Clone)]
pub struct VoiceStudioAudioProvider {
    pub settings: AudioSettings,
    voice_id_cache: Arc<Mutex<HashMap<String, String>>>,
    active_engine_cache: Arc<Mutex<Option<String>>>,
}

impl std::fmt::Debug for VoiceStudioAudioProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VoiceStudioAudioProvider")
            .field(
                "url",
                &strip_url_credentials(&self.settings.voice_studio_url),
            )
            .field("model", &self.settings.default_model)
            .finish()
    }
}

impl VoiceStudioAudioProvider {
    pub fn new(settings: AudioSettings) -> Self {
        Self {
            settings,
            voice_id_cache: Arc::new(Mutex::new(HashMap::new())),
            active_engine_cache: Arc::new(Mutex::new(None)),
        }
    }

    async fn resolve_effective_model(&self) -> String {
        let configured = if self.settings.default_model.trim().is_empty() {
            "omnivoice".to_string()
        } else {
            self.settings.default_model.trim().to_string()
        };
        let cached = self
            .active_engine_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let active_engine = match cached {
            Some(eng) => Some(eng),
            None => {
                let (base_url, headers) =
                    parse_voicestudio_endpoint(&self.settings.voice_studio_url);
                let health_url = format!("{base_url}/health");
                let fetched = http_get_json(&health_url, &headers, 5.0, "voice_studio")
                    .await
                    .ok()
                    .and_then(|v| {
                        v.get("engine")
                            .and_then(JsonValue::as_str)
                            .map(|s| s.trim().to_ascii_lowercase())
                            .filter(|s| !s.is_empty())
                    });
                if let Some(ref eng) = fetched {
                    *self
                        .active_engine_cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(eng.clone());
                }
                fetched
            }
        };
        if let Some(eng) = active_engine {
            if !eng.starts_with("omnivoice") {
                return eng;
            }
        }
        configured
    }

    async fn resolve_voice_id(&self, voice: &str) -> String {
        {
            let cache = self
                .voice_id_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(id) = cache.get(voice) {
                return id.clone();
            }
        }
        if hex_id_regex().is_match(voice) {
            return voice.to_string();
        }
        let (base_url, headers) = parse_voicestudio_endpoint(&self.settings.voice_studio_url);
        let url = format!("{base_url}/profiles");
        if let Ok(JsonValue::Array(profiles)) =
            http_get_json(&url, &headers, 5.0, "voice_studio").await
        {
            let mut cache = self
                .voice_id_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for p in profiles {
                if let (Some(name), Some(id)) = (
                    p.get("name").and_then(JsonValue::as_str),
                    p.get("id").and_then(JsonValue::as_str),
                ) {
                    cache.insert(name.to_string(), id.to_string());
                }
            }
            if let Some(found) = cache.get(voice) {
                return found.clone();
            }
        }
        voice.to_string()
    }

    /// Build the `/v1/audio/speech` JSON payload, omitting OmniVoice-only fields for CosyVoice 3.
    pub fn build_payload(
        &self,
        chunk_text: &str,
        selected_voice: &str,
        speed: f64,
        instruct: Option<&str>,
    ) -> JsonValue {
        let model_name = if self.settings.default_model.trim().is_empty() {
            "omnivoice"
        } else {
            self.settings.default_model.trim()
        };
        self.build_payload_for_model(model_name, chunk_text, selected_voice, speed, instruct)
    }

    /// Build the `/v1/audio/speech` JSON payload for an explicit effective engine name.
    pub fn build_payload_for_model(
        &self,
        model_name: &str,
        chunk_text: &str,
        selected_voice: &str,
        speed: f64,
        instruct: Option<&str>,
    ) -> JsonValue {
        let eff_model = if model_name.trim().is_empty() {
            "omnivoice"
        } else {
            model_name.trim()
        };
        let mut payload = json!({
            "model": eff_model,
            "input": chunk_text,
            "voice": selected_voice,
            "response_format": self.settings.response_format,
            "speed": speed,
        });
        if let Some(obj) = payload.as_object_mut() {
            // Only OmniVoice accepts num_step / guidance_scale; CosyVoice 3 rejects them with HTTP 400.
            if eff_model.to_ascii_lowercase().starts_with("omnivoice") {
                obj.insert("num_step".to_string(), json!(self.settings.num_step));
                obj.insert(
                    "guidance_scale".to_string(),
                    json!(self.settings.guidance_scale),
                );
            }
            if !self.settings.language.trim().is_empty() {
                obj.insert("language".to_string(), json!(self.settings.language));
            }
            if let Some(ins) = instruct.map(str::trim).filter(|s| !s.is_empty()) {
                obj.insert("instruct".to_string(), json!(ins));
            }
        }
        payload
    }

    async fn synthesize_single_chunk(
        &self,
        chunk_text: &str,
        selected_voice: &str,
        speed: f64,
        instruct: Option<&str>,
    ) -> ProviderResult<Vec<u8>> {
        let model_name = self.resolve_effective_model().await;
        let payload =
            self.build_payload_for_model(&model_name, chunk_text, selected_voice, speed, instruct);
        let (base_url, headers) = parse_voicestudio_endpoint(&self.settings.voice_studio_url);
        let endpoint = format!("{base_url}/v1/audio/speech");
        let bytes = http_post_json(
            &endpoint,
            &payload,
            &headers,
            self.settings.timeout_seconds as f64,
            "voice_studio",
        )
        .await?;
        if bytes.is_empty() {
            return Err(ProviderError::bad_output(
                "voice_studio",
                "VoiceStudio returned empty audio payload",
            ));
        }
        Ok(bytes)
    }
}

fn split_speech_chunks(clean_text: &str) -> Vec<String> {
    if clean_text.len() <= 400 {
        return vec![clean_text.to_string()];
    }
    let mut sentences = Vec::new();
    let mut last = 0usize;
    for m in sentence_split_regex().find_iter(clean_text) {
        let s = clean_text[last..m.start() + 1].trim();
        if !s.is_empty() {
            sentences.push(s.to_string());
        }
        last = m.end();
    }
    let tail = clean_text[last..].trim();
    if !tail.is_empty() {
        sentences.push(tail.to_string());
    }
    if sentences.is_empty() {
        sentences.push(clean_text.to_string());
    }

    let mut chunks = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut current_len = 0usize;
    for s in sentences {
        if !current.is_empty() && (current_len + s.len() + 1) > 350 {
            chunks.push(current.join(" "));
            current_len = s.len();
            current = vec![s];
        } else {
            current_len += s.len() + 1;
            current.push(s);
        }
    }
    if !current.is_empty() {
        chunks.push(current.join(" "));
    }
    chunks
}

#[async_trait]
impl AudioProvider for VoiceStudioAudioProvider {
    fn name(&self) -> &str {
        "voice_studio"
    }

    async fn generate_speech(
        &self,
        text: &str,
        output_path: &Path,
        voice: Option<&str>,
        speed: Option<f64>,
    ) -> ProviderResult<PathBuf> {
        self.generate_speech_with_instruct(text, output_path, voice, speed, None)
            .await
    }

    async fn generate_speech_with_instruct(
        &self,
        text: &str,
        output_path: &Path,
        voice: Option<&str>,
        speed: Option<f64>,
        instruct: Option<&str>,
    ) -> ProviderResult<PathBuf> {
        let clean_text = text.trim();
        if clean_text.is_empty() {
            return Err(ProviderError::invalid_input(
                "voice_studio",
                "Narration text cannot be empty",
            ));
        }
        let target_voice = voice.unwrap_or(&self.settings.default_voice).trim();
        let selected_voice = self.resolve_voice_id(target_voice).await;
        let eff_speed = speed.unwrap_or(self.settings.speed);

        if let Some(parent) = output_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }

        let chunks = split_speech_chunks(clean_text);
        if chunks.len() == 1 {
            let audio_bytes = self
                .synthesize_single_chunk(&chunks[0], &selected_voice, eff_speed, instruct)
                .await?;
            std::fs::write(output_path, audio_bytes)?;
            return Ok(output_path.to_path_buf());
        }

        let tmp = TempDir::new()?;
        let mut chunk_files = Vec::with_capacity(chunks.len());
        for (idx, chunk) in chunks.iter().enumerate() {
            let bytes = self
                .synthesize_single_chunk(chunk, &selected_voice, eff_speed, instruct)
                .await?;
            let path = tmp.path().join(format!("part_{idx:03}.mp3"));
            std::fs::write(&path, bytes)?;
            chunk_files.push(path);
        }

        // Fail loud if FFmpeg concat fails — never raw-append MP3 streams.
        concat_audio_files(&chunk_files, output_path).map_err(|e| {
            ProviderError::bad_output(
                "voice_studio",
                format!("VoiceStudio multi-chunk FFmpeg concat failed: {e}"),
            )
        })?;
        Ok(output_path.to_path_buf())
    }
}

/// Neural TTS provider using the local `edge-tts` CLI resolved via `which`.
#[derive(Debug, Clone)]
pub struct EdgeTtsAudioProvider {
    pub default_voice: String,
    pub timeout_seconds: u64,
}

impl EdgeTtsAudioProvider {
    pub fn new(default_voice: impl Into<String>) -> Self {
        Self {
            default_voice: default_voice.into(),
            timeout_seconds: 120,
        }
    }
}

#[async_trait]
impl AudioProvider for EdgeTtsAudioProvider {
    fn name(&self) -> &str {
        "edge_tts"
    }

    async fn generate_speech(
        &self,
        text: &str,
        output_path: &Path,
        voice: Option<&str>,
        speed: Option<f64>,
    ) -> ProviderResult<PathBuf> {
        let clean_text = text.trim();
        if clean_text.is_empty() {
            return Err(ProviderError::invalid_input(
                "edge_tts",
                "Narration text cannot be empty",
            ));
        }
        let bin = which::which("edge-tts").map_err(|_| {
            ProviderError::unavailable(
                "edge_tts",
                "edge-tts CLI not found on PATH; install edge-tts or use NIGHTMARE_AUDIO_MODE=voice_studio",
            )
        })?;
        let selected_voice = voice
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.default_voice);
        let rate_pct = ((speed.unwrap_or(1.0) - 1.0) * 100.0).round() as i64;
        let rate_arg = format!("{rate_pct:+}%");

        if let Some(parent) = output_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }

        let mut cmd = Command::new(bin);
        cmd.arg("--voice")
            .arg(selected_voice)
            .arg(format!("--rate={rate_arg}"))
            .arg("--text")
            .arg(clean_text)
            .arg("--write-media")
            .arg(output_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let output = tokio::time::timeout(
            Duration::from_secs(self.timeout_seconds.max(5)),
            cmd.output(),
        )
        .await
        .map_err(|_| ProviderError::unavailable("edge_tts", "edge-tts timed out"))?
        .map_err(|e| {
            ProviderError::unavailable("edge_tts", format!("edge-tts spawn failed: {e}"))
        })?;

        if !output.status.success() || !output_path.is_file() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(ProviderError::bad_output(
                "edge_tts",
                format!(
                    "edge-tts failed (exit {:?}): {}",
                    output.status.code(),
                    stderr.trim()
                ),
            ));
        }
        Ok(output_path.to_path_buf())
    }
}

/// Pluggable audio provider backed by the 4-layer `config/tts.yaml` stack (`TtsService`).
pub struct RegistryAudioProvider {
    pub service: Arc<TtsService>,
    pub default_voice: String,
}

impl RegistryAudioProvider {
    pub fn new(service: TtsService, default_voice: impl Into<String>) -> Self {
        let voice = default_voice.into();
        let resolved_voice = if voice.is_empty() {
            service
                .registry
                .voice_ids()
                .into_iter()
                .next()
                .unwrap_or_default()
        } else {
            voice
        };
        Self {
            service: Arc::new(service),
            default_voice: resolved_voice,
        }
    }
}

#[async_trait]
impl AudioProvider for RegistryAudioProvider {
    fn name(&self) -> &str {
        "tts_registry"
    }

    async fn generate_speech(
        &self,
        text: &str,
        output_path: &Path,
        voice: Option<&str>,
        speed: Option<f64>,
    ) -> ProviderResult<PathBuf> {
        let voice_id = voice
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.default_voice)
            .to_string();
        let mut req = TtsRequest::new(text, voice_id, output_path.to_path_buf());
        req.speed = speed.unwrap_or(1.0);
        req.fmt = "mp3".to_string();
        self.service.synthesize(&req).await
    }
}

/// Fail-closed audio provider selection driven by `NIGHTMARE_AUDIO_MODE` and `config/tts.yaml`.
///
/// Rejects empty mode AND synthetic/deterministic modes (`deterministic`, `mock`, `silence`,
/// `pink_noise`) — never falls back to pink noise or silence.
pub fn configured_audio_provider(
    settings: Option<&AudioSettings>,
    config_root: Option<&Path>,
) -> ProviderResult<Arc<dyn AudioProvider>> {
    let owned = settings
        .cloned()
        .unwrap_or_else(AudioSettings::from_environment);
    let mode = owned.audio_mode.trim().to_ascii_lowercase();

    if mode.is_empty() {
        return Err(ProviderError::config(
            "audio",
            "Chưa cấu hình nhà cung cấp TTS (NIGHTMARE_AUDIO_MODE rỗng). \
             Cách sửa: đặt NIGHTMARE_AUDIO_MODE=voice_studio hoặc trỏ tới một voice khai báo \
             trong config/tts.yaml (ví dụ `mrkane`). TUYỆT ĐỐI không dùng chế độ tổng hợp giả (AGENTS §4.1).",
        ));
    }

    if SYNTHETIC_PROVIDER_IDS.contains(&mode.as_str()) {
        let allowed = std::env::var(ALLOW_SYNTHETIC_ENV)
            .map(|v| v.trim() == "1")
            .unwrap_or(false);
        if !allowed {
            return Err(ProviderError::config(
                "audio",
                format!(
                    "audio mode '{mode}' sinh media giả (pink noise/silence) — bị cấm (AGENTS §4.1, D-102). \
                     Cách sửa: dùng provider thật; chỉ khi test mới đặt {ALLOW_SYNTHETIC_ENV}=1."
                ),
            ));
        }
        return Err(ProviderError::config(
            "audio",
            format!(
                "Synthetic audio mode '{mode}' has no pink-noise/silence generator in Rust; inject a test double instead."
            ),
        ));
    }

    if mode == "voice_studio" {
        return Ok(Arc::new(VoiceStudioAudioProvider::new(owned)));
    }
    if mode == "edge_tts" {
        let voice = if owned.default_voice.is_empty() {
            "en-GB-RyanNeural"
        } else {
            &owned.default_voice
        };
        return Ok(Arc::new(EdgeTtsAudioProvider::new(voice)));
    }

    let registry = VoiceRegistry::from_dir(config_root)?;
    if !registry.has_voice(&mode) {
        return Err(ProviderError::config(
            "audio",
            format!(
                "{}: voice '{mode}' chưa được khai báo (hiện có: {:?}).",
                registry.root().join("tts.yaml").display(),
                registry.voice_ids()
            ),
        ));
    }
    Ok(Arc::new(RegistryAudioProvider::new(
        TtsService::new(registry),
        mode,
    )))
}

/// Select active TTS backend on VoiceStudio (`omnivoice` / `cosyvoice`), checking `/health` first.
pub async fn ensure_voicestudio_engine(
    base_url: &str,
    backend_id: &str,
    timeout_s: f64,
) -> ProviderResult<JsonValue> {
    let (clean_base, headers) = parse_voicestudio_endpoint(base_url);
    if let Ok(health) = http_get_json(
        &format!("{clean_base}/health"),
        &headers,
        10.0,
        "voice_studio",
    )
    .await
    {
        let current = health
            .get("engine")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        if current.eq_ignore_ascii_case(backend_id.trim()) {
            let mut out = health.as_object().cloned().unwrap_or_default();
            out.insert("family".to_string(), json!("tts"));
            out.insert("active".to_string(), json!(backend_id));
            out.insert("already_active".to_string(), json!(true));
            return Ok(JsonValue::Object(out));
        }
    }
    let payload = json!({"family": "tts", "backend_id": backend_id});
    http_post_json_value(
        &format!("{clean_base}/engines/select"),
        &payload,
        &headers,
        timeout_s,
        "voice_studio",
    )
    .await
}

/// Ensure `voice_name` exists on `target_url` by cloning `ref_audio` and metadata from `source_url`.
pub async fn sync_voicestudio_voice_profile(
    source_url: &str,
    target_url: &str,
    voice_name: &str,
    timeout_s: f64,
) -> ProviderResult<JsonValue> {
    let (src_base, src_hdrs) = parse_voicestudio_endpoint(source_url);
    let (dst_base, dst_hdrs) = parse_voicestudio_endpoint(target_url);

    let dst_profiles = http_get_json(
        &format!("{dst_base}/profiles"),
        &dst_hdrs,
        timeout_s,
        "voice_studio",
    )
    .await?;
    if let Some(arr) = dst_profiles.as_array() {
        for p in arr {
            if p.get("name")
                .and_then(JsonValue::as_str)
                .is_some_and(|n| n.trim().eq_ignore_ascii_case(voice_name.trim()))
            {
                return Ok(p.clone());
            }
        }
    }

    let src_profiles = http_get_json(
        &format!("{src_base}/profiles"),
        &src_hdrs,
        timeout_s,
        "voice_studio",
    )
    .await?;
    let src_prof = src_profiles
        .as_array()
        .and_then(|arr| {
            arr.iter().find(|p| {
                p.get("name")
                    .and_then(JsonValue::as_str)
                    .is_some_and(|n| n.trim().eq_ignore_ascii_case(voice_name.trim()))
            })
        })
        .cloned()
        .ok_or_else(|| {
            ProviderError::unavailable(
                "voice_studio",
                format!(
                    "Voice profile '{voice_name}' not found on source VoiceStudio {}",
                    strip_url_credentials(&src_base)
                ),
            )
        })?;

    let src_id = src_prof.get("id").and_then(JsonValue::as_str).unwrap_or("");
    let wav_bytes = crate::adapters::base::http_get(
        &format!("{src_base}/profiles/{src_id}/audio"),
        &src_hdrs,
        timeout_s,
        "voice_studio",
    )
    .await?;

    let str_of = |key: &str, def: &str| {
        src_prof
            .get(key)
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(def)
            .to_string()
    };
    let seed = src_prof
        .get("seed")
        .map(|v| match v {
            JsonValue::Number(n) => n.to_string(),
            JsonValue::String(s) => s.clone(),
            _ => "770661142".to_string(),
        })
        .unwrap_or_else(|| "770661142".to_string());

    let audio_part = Part::bytes(wav_bytes)
        .file_name(format!("{voice_name}.wav"))
        .mime_str("audio/wav")
        .map_err(|e| ProviderError::invalid_input("voice_studio", e.to_string()))?;

    let form = Form::new()
        .text("name", str_of("name", voice_name))
        .text("ref_text", str_of("ref_text", ""))
        .text("instruct", str_of("instruct", ""))
        .text("language", str_of("language", "Auto"))
        .text("seed", seed)
        .text("kind", "clone")
        .part("ref_audio", audio_part);

    let client = crate::adapters::base::build_http_client(timeout_s)?;
    let hdr_map = crate::adapters::base::to_header_map(&dst_hdrs)?;
    let resp = client
        .post(format!("{dst_base}/profiles"))
        .headers(hdr_map)
        .multipart(form)
        .send()
        .await
        .map_err(|e| {
            ProviderError::unavailable(
                "voice_studio",
                format!(
                    "Failed syncing profile to {}: {}",
                    strip_url_credentials(&dst_base),
                    strip_url_credentials(&e.to_string())
                ),
            )
        })?;
    let status = resp.status();
    let bytes = resp.bytes().await.map_err(|e| {
        ProviderError::unavailable("voice_studio", format!("Failed reading sync response: {e}"))
    })?;
    if !status.is_success() {
        return Err(crate::adapters::base::classify_http_status(
            status.as_u16(),
            &String::from_utf8_lossy(&bytes),
            "voice_studio",
            &dst_base,
        ));
    }
    serde_json::from_slice(&bytes).map_err(|e| {
        ProviderError::bad_output("voice_studio", format!("Invalid profile sync JSON: {e}"))
    })
}

/// Resolve CosyVoice 3 `(instruct, speed)` from Step 4 acting direction + YAML policy.
pub fn resolve_scene_voice_direction(
    acting_row: Option<&JsonValue>,
    default_speed: f64,
    policy_path: Option<&Path>,
) -> (String, f64) {
    let policy = load_acting_policy(policy_path).ok();
    let tension = acting_row
        .and_then(|r| r.get("tension_level"))
        .and_then(JsonValue::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let rig = acting_row
                .and_then(|r| r.get("rig_mode"))
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if rig == "uncanny_horror_rig" {
                "dread".to_string()
            } else if rig == "purposeful_prop_action" {
                "uneasy".to_string()
            } else {
                "calm".to_string()
            }
        });
    let preset = policy.as_ref().and_then(|p| {
        p.voice_directions
            .get(&tension)
            .or_else(|| p.voice_directions.get("calm"))
    });
    let explicit = acting_row
        .and_then(|r| r.get("voice_direction"))
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .unwrap_or("");
    let instruct = if !explicit.is_empty() {
        explicit.to_string()
    } else {
        preset
            .and_then(|p| p.get("instruct"))
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let raw_speed = preset
        .and_then(|p| p.get("speed"))
        .and_then(JsonValue::as_f64)
        .unwrap_or(default_speed);
    let clamped = (raw_speed.clamp(0.70, 1.15) * 100.0).round() / 100.0;
    (instruct, clamped)
}

/// Add subtle `[breath]` cue prefix on dread/climax scenes when acting policy requests it.
pub fn decorate_text_for_cosyvoice(
    text: &str,
    acting_row: Option<&JsonValue>,
    policy_path: Option<&Path>,
) -> String {
    let clean = text.trim();
    if clean.is_empty() || clean.contains("[breath]") {
        return clean.to_string();
    }
    let Ok(policy) = load_acting_policy(policy_path) else {
        return clean.to_string();
    };
    let tension = acting_row
        .and_then(|r| r.get("tension_level"))
        .and_then(JsonValue::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let rig = acting_row
                .and_then(|r| r.get("rig_mode"))
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if rig == "uncanny_horror_rig" {
                "dread".to_string()
            } else {
                String::new()
            }
        });
    let breath_prefix = policy
        .voice_directions
        .get(&tension)
        .and_then(|p| p.get("breath_prefix"))
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    if breath_prefix {
        format!("[breath] {clean}")
    } else {
        clean.to_string()
    }
}
