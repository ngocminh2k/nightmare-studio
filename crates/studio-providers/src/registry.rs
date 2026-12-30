//! Declarative provider registry backed by `config/providers.yaml` (PLATFORM_ARCHITECTURE §4, D-101).
//!
//! Mirrors `app/platform/registry.py`. Enforces:
//! - No implicit fallback when `capabilities.<cap>.fallback` is empty.
//! - Synthetic providers (`deterministic`, `mock`, `silence`, `pink_noise`) are rejected
//!   unless `NIGHTMARE_ALLOW_SYNTHETIC_MEDIA=1`.

use crate::adapters::build_generic_adapter;
use crate::contracts::{MediaProvider, ProviderAdapter, ProviderError, ProviderResult};
use crate::health::{cooldown_seconds_for, CircuitBreaker};
use crate::media::{
    CanvasCDPSettings, GoogleFlowCDPMediaProvider, GoogleVeoMediaProvider, KiraAIMediaProvider,
    MediaNotConfiguredProvider, Muse2ApiMediaProvider,
};
use async_trait::async_trait;
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use studio_core::config_loader::{
    default_config_root, load_config, ProviderSpec, StudioConfig, ALLOW_SYNTHETIC_ENV,
    SYNTHETIC_PROVIDER_IDS,
};

/// Fallback media mode -> class mapping if `config/providers.yaml` omits `media_modes`.
pub fn default_media_mode_classes() -> BTreeMap<&'static str, &'static str> {
    let mut map = BTreeMap::new();
    map.insert("canvas_cdp", "CanvasCDPMediaProvider");
    map.insert("google_flow_cdp", "GoogleFlowCDPMediaProvider");
    map.insert("muse2api", "Muse2ApiMediaProvider");
    map.insert("kira_api", "KiraAIMediaProvider");
    map.insert("google_veo", "GoogleVeoMediaProvider");
    map.insert("google_veo_api", "GoogleVeoMediaProvider");
    map.insert("not_configured", "MediaNotConfiguredProvider");
    map
}

/// True when `NIGHTMARE_ALLOW_SYNTHETIC_MEDIA=1`.
pub fn synthetic_media_allowed() -> bool {
    std::env::var(ALLOW_SYNTHETIC_ENV)
        .map(|v| v.trim() == "1")
        .unwrap_or(false)
}

/// Resolved capability chain: primary first, then explicitly declared fallbacks.
#[derive(Debug, Clone)]
pub struct ResolvedRoute {
    pub capability: String,
    pub primary: ProviderSpec,
    pub fallback: Vec<ProviderSpec>,
}

impl ResolvedRoute {
    pub fn chain(&self) -> Vec<&ProviderSpec> {
        let mut out = Vec::with_capacity(1 + self.fallback.len());
        out.push(&self.primary);
        for fb in &self.fallback {
            out.push(fb);
        }
        out
    }
}

/// Resolves declared providers into runnable adapters and media providers.
#[derive(Debug, Clone)]
pub struct ProviderRegistry {
    pub config: StudioConfig,
    pub breaker: CircuitBreaker,
}

impl ProviderRegistry {
    pub fn new(config: StudioConfig, breaker: Option<CircuitBreaker>) -> Self {
        Self {
            config,
            breaker: breaker.unwrap_or_default(),
        }
    }

    pub fn from_dir(root: Option<&Path>) -> ProviderResult<Self> {
        let cfg = load_config(root)?;
        Ok(Self::new(cfg, None))
    }

    pub fn root(&self) -> &Path {
        &self.config.root
    }

    pub fn provider_ids(&self) -> Vec<String> {
        self.config.providers.keys().cloned().collect()
    }

    pub fn declared_capabilities(&self) -> Vec<String> {
        self.config.capabilities.keys().cloned().collect()
    }

    pub fn provider(&self, provider_id: &str) -> ProviderResult<&ProviderSpec> {
        Ok(self.config.provider(provider_id)?)
    }

    /// Resolve capability route (primary + declared fallbacks).
    pub fn route(&self, capability: &str) -> ProviderResult<ResolvedRoute> {
        let Some(route) = self.config.capabilities.get(capability) else {
            let declared: Vec<&str> = self
                .config
                .capabilities
                .keys()
                .map(String::as_str)
                .collect();
            return Err(ProviderError::config(
                capability,
                format!(
                    "{}: capability '{capability}' chưa được khai báo. \
                     Cách sửa: thêm mục `capabilities.{capability}` với `primary` + `fallback: []` \
                     (hoặc một trong: {declared:?}).",
                    self.root().join("providers.yaml").display()
                ),
            ));
        };
        let primary = self.config.provider(&route.primary)?.clone();
        let mut fallback = Vec::with_capacity(route.fallback.len());
        for fb_id in &route.fallback {
            fallback.push(self.config.provider(fb_id)?.clone());
        }
        Ok(ResolvedRoute {
            capability: capability.to_string(),
            primary,
            fallback,
        })
    }

    /// Return the primary provider for `capability` (no silent fallback, P-5).
    pub fn primary_for(&self, capability: &str) -> ProviderResult<&ProviderSpec> {
        let route = self.config.capabilities.get(capability).ok_or_else(|| {
            let declared: Vec<&str> = self
                .config
                .capabilities
                .keys()
                .map(String::as_str)
                .collect();
            ProviderError::config(
                capability,
                format!(
                    "{}: capability '{capability}' chưa được khai báo (hiện có: {declared:?}).",
                    self.root().join("providers.yaml").display()
                ),
            )
        })?;
        Ok(self.config.provider(&route.primary)?)
    }

    /// Build a runnable generic adapter (`http_json`, `openai_compatible`, `command`).
    pub fn adapter(&self, provider_id: &str) -> ProviderResult<Arc<dyn ProviderAdapter>> {
        let spec = self.provider(provider_id)?;
        reject_synthetic(spec)?;
        let mut merged: JsonMap<String, JsonValue> =
            spec.settings.as_object().cloned().unwrap_or_default();
        merged
            .entry("extra_body".to_string())
            .or_insert_with(|| spec.extra_body.clone());
        merged
            .entry("response".to_string())
            .or_insert_with(|| spec.response.clone());
        if !spec.argv.is_empty() {
            merged.entry("argv".to_string()).or_insert_with(|| {
                JsonValue::Array(
                    spec.argv
                        .iter()
                        .map(|s| JsonValue::String(s.clone()))
                        .collect(),
                )
            });
        }
        build_generic_adapter(&spec.kind, &spec.id, &merged, Some(&spec.limits))
    }

    pub fn adapter_for(&self, capability: &str) -> ProviderResult<Arc<dyn ProviderAdapter>> {
        let primary_id = self.primary_for(capability)?.id.clone();
        self.adapter(&primary_id)
    }

    pub fn adapters_for(&self, capability: &str) -> ProviderResult<Vec<Arc<dyn ProviderAdapter>>> {
        let route = self.route(capability)?;
        route
            .chain()
            .into_iter()
            .map(|s| self.adapter(&s.id))
            .collect()
    }

    pub fn cooldown_seconds(&self, provider_id: &str, message: &str) -> ProviderResult<f64> {
        let spec = self.provider(provider_id)?;
        Ok(cooldown_seconds_for(spec, message, 1800.0))
    }

    pub fn is_blocked(&self, provider_id: &str) -> bool {
        self.breaker.is_blocked(provider_id)
    }

    /// Resolve a `MediaProvider` by mode name (`muse2api`, `google_flow_cdp`, `kira_api`,
    /// `google_veo`, `google_veo_api`, `not_configured`, or a declared generic provider id).
    pub fn media_provider(
        &self,
        mode: &str,
        settings: Option<CanvasCDPSettings>,
    ) -> ProviderResult<Arc<dyn MediaProvider>> {
        let key = mode.trim().to_ascii_lowercase();
        if key.is_empty() {
            return Err(ProviderError::config(
                "media",
                "Chưa cấu hình nhà cung cấp media (NIGHTMARE_MEDIA_MODE rỗng). \
                 Cách sửa: đặt NIGHTMARE_MEDIA_MODE=muse2api (hoặc một mode hợp lệ khác).",
            ));
        }
        let defaults = default_media_mode_classes();
        let class_name = self
            .config
            .media_modes
            .get(&key)
            .and_then(|v| v.get("class"))
            .and_then(JsonValue::as_str)
            .or_else(|| defaults.get(key.as_str()).copied());

        let active_settings = settings.unwrap_or_else(CanvasCDPSettings::from_environment);

        if let Some(cls) = class_name {
            return match cls {
                "MediaNotConfiguredProvider" => Ok(Arc::new(MediaNotConfiguredProvider)),
                "Muse2ApiMediaProvider" => {
                    Ok(Arc::new(Muse2ApiMediaProvider::new(active_settings)))
                }
                "GoogleFlowCDPMediaProvider" | "CanvasCDPMediaProvider" => {
                    Ok(Arc::new(GoogleFlowCDPMediaProvider::new(active_settings)))
                }
                "KiraAIMediaProvider" => Ok(Arc::new(KiraAIMediaProvider::new(active_settings))),
                "GoogleVeoMediaProvider" => {
                    Ok(Arc::new(GoogleVeoMediaProvider::new(active_settings)))
                }
                other => Err(ProviderError::config(
                    "media",
                    format!("media provider class '{other}' chưa được hỗ trợ."),
                )),
            };
        }

        if let Some(spec) = self.config.providers.get(&key) {
            let adapter = self.adapter(&key)?;
            return Ok(Arc::new(DeclaredMediaProvider {
                spec: spec.clone(),
                adapter,
            }));
        }

        let mut known: BTreeSet<String> = self.config.media_modes.keys().cloned().collect();
        for k in defaults.keys() {
            known.insert((*k).to_string());
        }
        Err(ProviderError::config(
            "media",
            format!(
                "NIGHTMARE_MEDIA_MODE='{key}' không hợp lệ. Cách sửa: dùng một trong {:?} \
                 hoặc khai báo provider trong {} (đã khai báo: {:?}).",
                known,
                self.root().join("providers.yaml").display(),
                self.provider_ids()
            ),
        ))
    }
}

fn reject_synthetic(spec: &ProviderSpec) -> ProviderResult<()> {
    let low = spec.id.to_ascii_lowercase();
    if SYNTHETIC_PROVIDER_IDS.contains(&low.as_str()) && !synthetic_media_allowed() {
        return Err(ProviderError::config(
            &spec.id,
            format!(
                "provider '{}' sinh media giả (pink noise/silence) — bị cấm \
                 (AGENTS §4.1, D-102). Cách sửa: dùng provider thật; chỉ khi test mới đặt {ALLOW_SYNTHETIC_ENV}=1.",
                spec.id
            ),
        ));
    }
    Ok(())
}

/// A media provider served by one of the declared generic adapters (`http_json`, `command`, etc.).
pub struct DeclaredMediaProvider {
    pub spec: ProviderSpec,
    pub adapter: Arc<dyn ProviderAdapter>,
}

impl DeclaredMediaProvider {
    fn declared_params(&self, kind: &str) -> BTreeMap<String, JsonValue> {
        let mut out = BTreeMap::new();
        let Some(block) = self.spec.request.get(kind).and_then(JsonValue::as_object) else {
            return out;
        };
        for (k, v) in block {
            out.insert(k.clone(), v.clone());
        }
        if let Some(body) = block.get("body").and_then(JsonValue::as_object) {
            for (k, v) in body {
                out.insert(k.clone(), v.clone());
            }
        }
        out
    }
}

#[async_trait]
impl MediaProvider for DeclaredMediaProvider {
    fn name(&self) -> &str {
        &self.spec.id
    }

    async fn generate_image(&self, prompt: &str, output_path: &Path) -> ProviderResult<PathBuf> {
        let mut context = self.declared_params("image");
        context.insert("text".to_string(), JsonValue::String(prompt.to_string()));
        context.insert("prompt".to_string(), JsonValue::String(prompt.to_string()));
        context.insert(
            "out".to_string(),
            JsonValue::String(output_path.to_string_lossy().into_owned()),
        );
        context.insert("kind".to_string(), JsonValue::String("image".to_string()));
        self.adapter.fetch_to_file(&context, output_path).await
    }

    async fn generate_video(
        &self,
        image_path: &Path,
        motion_prompt: &str,
        output_path: &Path,
        _duration_s: Option<u32>,
    ) -> ProviderResult<PathBuf> {
        let mut context = self.declared_params("video");
        context.insert(
            "text".to_string(),
            JsonValue::String(motion_prompt.to_string()),
        );
        context.insert(
            "prompt".to_string(),
            JsonValue::String(motion_prompt.to_string()),
        );
        context.insert(
            "out".to_string(),
            JsonValue::String(output_path.to_string_lossy().into_owned()),
        );
        context.insert("kind".to_string(), JsonValue::String("video".to_string()));
        context.insert(
            "image".to_string(),
            JsonValue::String(image_path.to_string_lossy().into_owned()),
        );
        self.adapter.fetch_to_file(&context, output_path).await
    }
}

/// Build a `ProviderRegistry` from the default or specified config directory.
pub fn default_registry(root: Option<&Path>) -> ProviderResult<ProviderRegistry> {
    let target = root
        .map(Path::to_path_buf)
        .unwrap_or_else(default_config_root);
    ProviderRegistry::from_dir(Some(&target))
}
