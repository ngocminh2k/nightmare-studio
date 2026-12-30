//! Single capability resolution hub (`StudioCapabilities`).
//!
//! Enforces one authoritative call site per capability across the entire application:
//! - `llm_text` (chat/rewrite/storyboard/motion prompts)
//! - `structured_text` (JSON-schema text adapter resolved from `capabilities.llm_text.primary`)
//! - `media` (image + video via `muse2api` or configured mode)
//! - `audio` (TTS via `voicestudio` or configured mode, never synthetic/pink-noise)
//!
//! Pipeline branches toggle behavior declaratively rather than wiring duplicate providers.

use crate::adapters::{
    build_gemini_adapter, build_router_text_adapter, build_router_text_adapter_for, GeminiAdapter,
    RouterTextAdapter,
};
use crate::audio::{configured_audio_provider, AudioSettings};
use crate::contracts::{
    AudioProvider, LlmProvider, MediaProvider, ProviderResult, StructuredLlmBridge,
};
use crate::llm::{configured_llm_provider, ProviderSettings};
use crate::media::{configured_media_provider, CanvasCDPSettings};
use crate::registry::ProviderRegistry;
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Bridges any unified `MediaProvider` (`muse2api` — `muse-image`, `muse-image-2.0`,
/// `flow-image`, etc.) into `StructuredLlmBridge::generate_image` so Mode A, B, and C
/// share ONE single image call site.
///
/// Luật cho ảnh **nền trong suốt** (nhân vật/prop tách nền phục vụ Mode B/C):
/// 1. **Chính**: Google Flow Nano Banana qua gateway muse2api (`flow-image`,
///    `http://127.0.0.1:18610/v1`) — model Flow là Nano Banana, sinh alpha đúng.
/// 2. **Dự phòng duy nhất**: Gemini direct Nano Banana 3 (`gemini_bridge`) khi mọi
///    profile Flow hết quota.
/// 3. **Cấm**: `muse-image` / `muse-image-2.0` + chroma-key cutout — alpha lỗi
///    (đây là nguyên nhân asset cutout hỏng 2026-12-27).
#[derive(Clone)]
pub struct MediaImageBridge {
    pub media: Arc<dyn MediaProvider>,
    pub gemini_bridge: Option<Arc<dyn StructuredLlmBridge>>,
}

#[async_trait]
impl StructuredLlmBridge for MediaImageBridge {
    async fn generate_json(
        &self,
        _step: &str,
        _prompt: &str,
        _system_instruction: &str,
        _schema: &serde_json::Value,
    ) -> ProviderResult<serde_json::Value> {
        Err(crate::contracts::ProviderError::config(
            "media_image_bridge",
            "MediaImageBridge only handles image generation; route JSON text through structured_text.",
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
        let transparent = background.trim().eq_ignore_ascii_case("transparent");
        if transparent {
            match self
                .media
                .generate_image_with_options(
                    prompt,
                    &[],
                    (!aspect_ratio.trim().is_empty()).then_some(aspect_ratio.trim()),
                    Some("transparent"),
                    &tempfile::Builder::new()
                        .suffix(".png")
                        .tempfile()?
                        .path()
                        .to_path_buf(),
                )
                .await
            {
                Ok(path) => return Ok(std::fs::read(&path)?),
                Err(flow_err) => {
                    let gemini = self.gemini_bridge.as_ref().ok_or_else(|| {
                        crate::contracts::ProviderError::config(
                            "media_image_bridge",
                            format!(
                                "transparent asset failed on Google Flow ({flow_err}) and no \
                                 Gemini (Nano Banana 3) bridge is configured; muse-image cutout \
                                 is forbidden"
                            ),
                        )
                    })?;
                    return gemini
                        .generate_image(step, prompt, aspect_ratio, image_size, background)
                        .await;
                }
            }
        }
        let tmp = tempfile::Builder::new().suffix(".png").tempfile()?;
        let ar = (!aspect_ratio.trim().is_empty()).then_some(aspect_ratio.trim());
        let bg = (!background.trim().is_empty()).then_some(background.trim());
        let out_path = self
            .media
            .generate_image_with_options(prompt, &[], ar, bg, tmp.path())
            .await?;
        Ok(std::fs::read(&out_path)?)
    }
}

/// Composite bridge delegating JSON/text calls to `text` and image calls to `image`.
#[derive(Clone)]
pub struct CombinedCapabilitiesBridge {
    pub text: Arc<dyn StructuredLlmBridge>,
    pub image: Arc<dyn StructuredLlmBridge>,
}

#[async_trait]
impl StructuredLlmBridge for CombinedCapabilitiesBridge {
    async fn generate_json(
        &self,
        step: &str,
        prompt: &str,
        system_instruction: &str,
        schema: &serde_json::Value,
    ) -> ProviderResult<serde_json::Value> {
        self.text
            .generate_json(step, prompt, system_instruction, schema)
            .await
    }

    async fn generate_text(
        &self,
        step: &str,
        prompt: &str,
        system_instruction: &str,
    ) -> ProviderResult<String> {
        self.text
            .generate_text(step, prompt, system_instruction)
            .await
    }

    async fn generate_image(
        &self,
        step: &str,
        prompt: &str,
        aspect_ratio: &str,
        image_size: &str,
        background: &str,
    ) -> ProviderResult<Vec<u8>> {
        self.image
            .generate_image(step, prompt, aspect_ratio, image_size, background)
            .await
    }
}

/// Unified immutable bundle holding the single resolved provider for each capability.
#[derive(Clone)]
pub struct StudioCapabilities {
    pub llm_text: Option<Arc<dyn LlmProvider>>,
    pub structured_text: Option<Arc<RouterTextAdapter>>,
    pub media: Option<Arc<dyn MediaProvider>>,
    pub audio: Option<Arc<dyn AudioProvider>>,
    pub config_dir: Option<PathBuf>,
    pub image_model_override: Option<String>,
}

impl std::fmt::Debug for StudioCapabilities {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StudioCapabilities")
            .field("llm_text", &self.llm_text.as_ref().map(|p| p.name()))
            .field(
                "structured_text",
                &self
                    .structured_text
                    .as_ref()
                    .map(|p| p.provider_id.as_str()),
            )
            .field("media", &self.media.as_ref().map(|p| p.name()))
            .field("audio", &self.audio.as_ref().map(|p| p.name()))
            .field("config_dir", &self.config_dir)
            .field("image_model_override", &self.image_model_override)
            .finish()
    }
}

impl StudioCapabilities {
    /// Empty bundle (used when a test overrides only the capabilities it needs).
    pub fn empty(config_dir: Option<PathBuf>) -> Self {
        Self {
            llm_text: None,
            structured_text: None,
            media: None,
            audio: None,
            config_dir,
            image_model_override: None,
        }
    }

    /// Resolve every configured capability from `config/providers.yaml` and environment once.
    pub fn from_environment(config_dir: Option<&Path>) -> Self {
        let cfg_buf = config_dir.map(Path::to_path_buf);
        let llm_settings = ProviderSettings::from_environment();
        let llm_text = configured_llm_provider(&llm_settings).ok();
        let structured_text = Self::load_primary_structured_text(config_dir).map(Arc::new);

        let media_settings = CanvasCDPSettings::from_environment();
        let media = configured_media_provider(&media_settings, config_dir).ok();

        let audio_settings = AudioSettings::from_environment();
        let audio = configured_audio_provider(Some(&audio_settings), config_dir).ok();

        Self {
            llm_text,
            structured_text,
            media,
            audio,
            config_dir: cfg_buf,
            image_model_override: None,
        }
    }

    fn load_primary_structured_text(config_dir: Option<&Path>) -> Option<RouterTextAdapter> {
        let primary_id = ProviderRegistry::from_dir(config_dir)
            .ok()
            .and_then(|reg| reg.route("llm_text").ok().map(|r| r.primary.id));
        if let Some(id) = primary_id {
            if let Ok(adapter) = build_router_text_adapter_for(config_dir, &id) {
                return Some(adapter);
            }
        }
        build_router_text_adapter(config_dir).ok()
    }

    pub fn with_llm(mut self, llm: Arc<dyn LlmProvider>) -> Self {
        self.llm_text = Some(llm);
        self
    }

    pub fn with_media(mut self, media: Arc<dyn MediaProvider>) -> Self {
        self.media = Some(media);
        self
    }

    pub fn with_audio(mut self, audio: Arc<dyn AudioProvider>) -> Self {
        self.audio = Some(audio);
        self
    }

    pub fn with_image_model(mut self, model: impl Into<String>) -> Self {
        let trimmed = model.into().trim().to_string();
        self.image_model_override = (!trimmed.is_empty()).then_some(trimmed);
        self
    }

    /// Single call site returning the structured-text adapter (same `llm_text.primary`).
    pub fn resolve_structured_text(&self) -> Option<Arc<RouterTextAdapter>> {
        self.structured_text.clone().or_else(|| {
            Self::load_primary_structured_text(self.config_dir.as_deref()).map(Arc::new)
        })
    }

    /// Single call site returning the unified image bridge (routes Mode A/B/C through
    /// `self.media`, e.g. `muse2api`, unless `NIGHTMARE_MODE_C_IMAGE_PROVIDER=gemini` opts out).
    pub fn resolve_image_bridge(
        &self,
    ) -> ProviderResult<(Arc<dyn StructuredLlmBridge>, String, String)> {
        let force_gemini = std::env::var("NIGHTMARE_MODE_C_IMAGE_PROVIDER")
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("gemini");
        if !force_gemini {
            if let Some(ref media) = self.media {
                if media.name() != "not_configured" {
                    let model = self.image_model_override.clone().unwrap_or_else(|| {
                        CanvasCDPSettings::from_environment().muse2api_image_model
                    });
                    // Nano Banana 3 (Gemini direct) là dự phòng duy nhất cho ảnh
                    // tách nền khi mọi profile Flow hết quota.
                    let gemini: Arc<GeminiAdapter> = self.resolve_gemini_image()?;
                    let gemini_bridge: Arc<dyn StructuredLlmBridge> =
                        gemini as Arc<dyn StructuredLlmBridge>;
                    let bridge: Arc<dyn StructuredLlmBridge> = Arc::new(MediaImageBridge {
                        media: Arc::clone(media),
                        gemini_bridge: Some(gemini_bridge),
                    });
                    return Ok((bridge, media.name().to_string(), model));
                }
            }
        }
        let gemini = self.resolve_gemini_image()?;
        let model = gemini.image_model.clone();
        Ok((
            gemini as Arc<dyn StructuredLlmBridge>,
            "gemini".to_string(),
            model,
        ))
    }

    /// Single call site returning a composite bridge routing JSON/text to `structured_text`
    /// (`muse-spark`) and image generation to `MediaImageBridge` (`muse-image` / `flow-image`).
    pub fn resolve_combined_bridge(&self) -> ProviderResult<Arc<dyn StructuredLlmBridge>> {
        let image = self.resolve_image_bridge()?.0;
        let text: Arc<dyn StructuredLlmBridge> = match self.resolve_structured_text() {
            Some(rt) => rt as Arc<dyn StructuredLlmBridge>,
            None => self.resolve_gemini_image()? as Arc<dyn StructuredLlmBridge>,
        };
        Ok(Arc::new(CombinedCapabilitiesBridge { text, image }))
    }

    /// Single call site returning the Gemini image adapter (invoked only when opted into Gemini).
    pub fn resolve_gemini_image(&self) -> ProviderResult<Arc<GeminiAdapter>> {
        Ok(Arc::new(build_gemini_adapter(self.config_dir.as_deref())?))
    }

    /// Single call site returning the configured TTS audio provider (fails closed, no pink noise).
    pub fn resolve_audio(&self) -> ProviderResult<Arc<dyn AudioProvider>> {
        match &self.audio {
            Some(a) => Ok(Arc::clone(a)),
            None => configured_audio_provider(None, self.config_dir.as_deref()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fake Gemini bridge: chứng minh request `transparent` đi tới Gemini, không tới muse.
    struct FakeGemini;

    #[async_trait]
    impl StructuredLlmBridge for FakeGemini {
        async fn generate_json(
            &self,
            _step: &str,
            _prompt: &str,
            _system_instruction: &str,
            _schema: &serde_json::Value,
        ) -> ProviderResult<serde_json::Value> {
            unreachable!()
        }

        async fn generate_text(
            &self,
            _step: &str,
            _prompt: &str,
            _system_instruction: &str,
        ) -> ProviderResult<String> {
            unreachable!()
        }

        async fn generate_image(
            &self,
            _step: &str,
            _prompt: &str,
            _aspect_ratio: &str,
            _image_size: &str,
            _background: &str,
        ) -> ProviderResult<Vec<u8>> {
            Ok(b"GEMINI_TRANSPARENT".to_vec())
        }
    }

    struct FakeMedia;

    #[async_trait]
    impl MediaProvider for FakeMedia {
        fn name(&self) -> &str {
            "muse2api"
        }

        async fn generate_image(
            &self,
            prompt: &str,
            output_path: &Path,
        ) -> ProviderResult<PathBuf> {
            std::fs::write(output_path, prompt.as_bytes())?;
            Ok(output_path.to_path_buf())
        }

        async fn generate_video(
            &self,
            _image_path: &Path,
            _motion_prompt: &str,
            output_path: &Path,
            _duration_s: Option<u32>,
        ) -> ProviderResult<PathBuf> {
            Ok(output_path.to_path_buf())
        }
    }

    #[test]
    fn from_environment_resolves_primary_structured_text_from_yaml() {
        let config_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config");
        let caps = StudioCapabilities::from_environment(Some(&config_dir));
        let st = caps.resolve_structured_text();
        assert!(st.is_some(), "expected primary structured_text adapter");
        assert_eq!(st.unwrap().provider_id, "muse_llm");
    }

    #[tokio::test]
    async fn resolve_image_bridge_routes_through_single_media_provider() {
        std::env::remove_var("NIGHTMARE_MODE_C_IMAGE_PROVIDER");
        let caps = StudioCapabilities::empty(None).with_media(Arc::new(FakeMedia));
        let (bridge, provider_id, _model) = caps.resolve_image_bridge().unwrap();
        assert_eq!(provider_id, "muse2api");
        let bytes = bridge
            .generate_image("assets", "dark airport hall", "16:9", "1K", "opaque")
            .await
            .unwrap();
        assert_eq!(bytes, b"dark airport hall");
    }

    #[tokio::test]
    async fn media_image_bridge_forwards_aspect_ratio_and_background() {
        struct RecordingMedia {
            calls: std::sync::Mutex<Vec<(String, Option<String>, Option<String>, String)>>,
        }

        #[async_trait]
        impl MediaProvider for RecordingMedia {
            fn name(&self) -> &str {
                "muse2api"
            }

            async fn generate_image(
                &self,
                prompt: &str,
                output_path: &Path,
            ) -> ProviderResult<PathBuf> {
                std::fs::write(output_path, prompt.as_bytes())?;
                Ok(output_path.to_path_buf())
            }

            async fn generate_image_with_options(
                &self,
                prompt: &str,
                _reference_images: &[PathBuf],
                aspect_ratio: Option<&str>,
                background: Option<&str>,
                output_path: &Path,
            ) -> ProviderResult<PathBuf> {
                self.calls.lock().unwrap().push((
                    prompt.to_string(),
                    aspect_ratio.map(str::to_string),
                    background.map(str::to_string),
                    output_path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_string(),
                ));
                std::fs::write(output_path, b"PNG_BYTES")?;
                Ok(output_path.to_path_buf())
            }

            async fn generate_video(
                &self,
                _image_path: &Path,
                _motion_prompt: &str,
                output_path: &Path,
                _duration_s: Option<u32>,
            ) -> ProviderResult<PathBuf> {
                Ok(output_path.to_path_buf())
            }
        }

        let media = Arc::new(RecordingMedia {
            calls: std::sync::Mutex::new(Vec::new()),
        });
        let bridge = MediaImageBridge {
            media: media.clone(),
            gemini_bridge: Some(Arc::new(FakeGemini)),
        };
        let char_bytes = bridge
            .generate_image("make_art_set", "victor sprite", "16:9", "1K", "transparent")
            .await
            .unwrap();
        let bg_bytes = bridge
            .generate_image("make_art_set", "dark corridor", "16:9", "1K", "opaque")
            .await
            .unwrap();
        // Transparent đi qua Google Flow (muse2api gateway) trước — model flow-image
        // là Nano Banana. Gemini chỉ là dự phòng khi Flow fail (test riêng ở dưới).
        assert_eq!(char_bytes, b"PNG_BYTES");
        assert_eq!(bg_bytes, b"PNG_BYTES");

        let recorded = media.calls.lock().unwrap().clone();
        assert_eq!(
            recorded,
            vec![
                (
                    "victor sprite".to_string(),
                    Some("16:9".to_string()),
                    Some("transparent".to_string()),
                    "png".to_string(),
                ),
                (
                    "dark corridor".to_string(),
                    Some("16:9".to_string()),
                    Some("opaque".to_string()),
                    "png".to_string(),
                ),
            ]
        );
    }

    #[tokio::test]
    async fn media_image_bridge_transparent_falls_back_to_gemini_only_on_flow_failure() {
        struct FlowFailMedia;
        #[async_trait]
        impl MediaProvider for FlowFailMedia {
            fn name(&self) -> &str {
                "muse2api"
            }
            async fn generate_image(
                &self,
                _prompt: &str,
                _output_path: &Path,
            ) -> ProviderResult<PathBuf> {
                Err(crate::contracts::ProviderError::quota_exceeded(
                    "muse2api",
                    "All Google Flow profiles are temporarily exhausted",
                ))
            }
            async fn generate_image_with_options(
                &self,
                _prompt: &str,
                _reference_images: &[PathBuf],
                _aspect_ratio: Option<&str>,
                background: Option<&str>,
                _output_path: &Path,
            ) -> ProviderResult<PathBuf> {
                assert_eq!(background, Some("transparent"));
                Err(crate::contracts::ProviderError::quota_exceeded(
                    "muse2api",
                    "All Google Flow profiles are temporarily exhausted",
                ))
            }
            async fn generate_video(
                &self,
                _image_path: &Path,
                _motion_prompt: &str,
                output_path: &Path,
                _duration_s: Option<u32>,
            ) -> ProviderResult<PathBuf> {
                Ok(output_path.to_path_buf())
            }
        }
        let bridge = MediaImageBridge {
            media: Arc::new(FlowFailMedia),
            gemini_bridge: Some(Arc::new(FakeGemini)),
        };
        let bytes = bridge
            .generate_image("make_art_set", "victor sprite", "16:9", "1K", "transparent")
            .await
            .unwrap();
        assert_eq!(bytes, b"GEMINI_TRANSPARENT");
    }

    #[tokio::test]
    async fn media_image_bridge_rejects_transparent_without_gemini_bridge() {
        struct FlowFailMedia;
        #[async_trait]
        impl MediaProvider for FlowFailMedia {
            fn name(&self) -> &str {
                "muse2api"
            }
            async fn generate_image(
                &self,
                _prompt: &str,
                _output_path: &Path,
            ) -> ProviderResult<PathBuf> {
                Err(crate::contracts::ProviderError::quota_exceeded(
                    "muse2api",
                    "All Google Flow profiles are temporarily exhausted",
                ))
            }
            async fn generate_image_with_options(
                &self,
                _prompt: &str,
                _reference_images: &[PathBuf],
                _aspect_ratio: Option<&str>,
                _background: Option<&str>,
                _output_path: &Path,
            ) -> ProviderResult<PathBuf> {
                Err(crate::contracts::ProviderError::quota_exceeded(
                    "muse2api",
                    "All Google Flow profiles are temporarily exhausted",
                ))
            }
            async fn generate_video(
                &self,
                _image_path: &Path,
                _motion_prompt: &str,
                output_path: &Path,
                _duration_s: Option<u32>,
            ) -> ProviderResult<PathBuf> {
                Ok(output_path.to_path_buf())
            }
        }
        let bridge = MediaImageBridge {
            media: Arc::new(FlowFailMedia),
            gemini_bridge: None,
        };
        let err = bridge
            .generate_image("make_art_set", "victor sprite", "16:9", "1K", "transparent")
            .await
            .unwrap_err();
        // Flow fail + không có bridge Gemini ⇒ lỗi tường minh, không rơi vào muse-image cutout.
        assert!(
            err.to_string().contains("muse-image cutout is forbidden"),
            "error should name the forbidden muse cutout rule, got: {err}"
        );
    }

    #[tokio::test]
    async fn resolve_image_bridge_attaches_gemini_bridge_for_transparent_assets() {
        std::env::remove_var("NIGHTMARE_MODE_C_IMAGE_PROVIDER");
        let config_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config");
        let caps = StudioCapabilities::empty(Some(config_dir)).with_media(Arc::new(FakeMedia));
        let (bridge, provider_id, _model) = caps.resolve_image_bridge().unwrap();
        assert_eq!(provider_id, "muse2api");
        // Với config thật, GeminiAdapter được gắn ⇒ đường transparent có dự phòng
        // Gemini sẵn sàng (Flow fail ⇒ rơi sang Gemini, không bao giờ sang muse-image).
        let _ = bridge
            .generate_image("x", "sprite", "1:1", "1K", "transparent")
            .await;
    }

    #[test]
    fn with_image_model_overrides_resolve_image_bridge_model() {
        std::env::remove_var("NIGHTMARE_MODE_C_IMAGE_PROVIDER");
        let caps = StudioCapabilities::empty(None)
            .with_media(Arc::new(FakeMedia))
            .with_image_model("flow-image");
        let (_bridge, provider_id, model) = caps.resolve_image_bridge().unwrap();
        assert_eq!(provider_id, "muse2api");
        assert_eq!(model, "flow-image");
    }

    #[tokio::test]
    async fn combined_bridge_routes_json_to_text_and_images_to_media() {
        struct FakeText;
        #[async_trait]
        impl StructuredLlmBridge for FakeText {
            async fn generate_json(
                &self,
                step: &str,
                _prompt: &str,
                _system: &str,
                _schema: &serde_json::Value,
            ) -> ProviderResult<serde_json::Value> {
                Ok(serde_json::json!({ "step": step, "ok": true }))
            }
        }
        let bridge = CombinedCapabilitiesBridge {
            text: Arc::new(FakeText),
            image: Arc::new(MediaImageBridge {
                media: Arc::new(FakeMedia),
                gemini_bridge: Some(Arc::new(FakeGemini)),
            }),
        };
        let meta = bridge
            .generate_json("youtube_seo", "p", "s", &serde_json::json!({}))
            .await
            .unwrap();
        assert_eq!(meta["step"], "youtube_seo");
        assert_eq!(meta["ok"], true);
        let img = bridge
            .generate_image("youtube_thumbnail", "thumb prompt", "16:9", "1K", "opaque")
            .await
            .unwrap();
        assert_eq!(img, b"thumb prompt");
    }
}
