//! Mode C — direct code + LLM orchestration primitives, schemas, bridge, and asset helpers.
//!
//! Mirrors `app/mode_c.py` (D-129…D-152):
//! - Text calls ALWAYS route through `text_adapter` (9Router, D-149) — never silently fall back
//!   to Gemini image adapter.
//! - Image calls default `image_size = "1K"` (NOT `"2K"`).
//! - `ProviderErrorKind::BadOutput` maps to `PipelineError::Contract`, NOT quota `Blocked`.
//! - Every call is traced to `llm_call_traces` (D-134).

use crate::error::{PipelineError, PipelineResult};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;
use studio_core::config_loader::{default_config_root, yaml_to_json};
use studio_db::StudioRepository;
use studio_providers::contracts::{ProviderErrorKind, StructuredLlmBridge};

pub const ASSET_KIND_BACKGROUND: &str = "background";
pub const ASSET_KIND_CHARACTER: &str = "character";
pub const ASSET_KIND_PROP: &str = "prop";
pub const DEFAULT_IMAGE_SIZE: &str = "1K";
pub const MODE_C_QUOTA_BLOCKED_REASON: &str = "gemini_quota";

// ---------------------------------------------------------------------------
// Uppercase Gemini responseSchema JSON definitions (zero $ref/$defs)
// ---------------------------------------------------------------------------

pub static BEATS_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "OBJECT",
        "properties": {
            "beats": {
                "type": "ARRAY",
                "items": {
                    "type": "OBJECT",
                    "properties": {
                        "beat": { "type": "STRING" },
                        "tension": { "type": "NUMBER" }
                    },
                    "required": ["beat"]
                }
            }
        },
        "required": ["beats"]
    })
});

pub static SCRIPT_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "OBJECT",
        "properties": {
            "title": { "type": "STRING" },
            "script": { "type": "STRING" }
        },
        "required": ["script"]
    })
});

pub static STORYBOARD_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "OBJECT",
        "properties": {
            "scenes": {
                "type": "ARRAY",
                "items": {
                    "type": "OBJECT",
                    "properties": {
                        "number": { "type": "INTEGER" },
                        "narration": { "type": "STRING" },
                        "story_beat": { "type": "STRING" },
                        "visual_description": { "type": "STRING" },
                        "shot_type": { "type": "STRING" },
                        "target_duration_seconds": { "type": "NUMBER" },
                        "subject": { "type": "STRING" },
                        "environment": { "type": "STRING" }
                    },
                    "required": [
                        "number",
                        "narration",
                        "visual_description",
                        "subject",
                        "environment"
                    ]
                }
            }
        },
        "required": ["scenes"]
    })
});

pub static ACTING_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "OBJECT",
        "properties": {
            "summary": { "type": "STRING" },
            "scenes": {
                "type": "ARRAY",
                "items": {
                    "type": "OBJECT",
                    "properties": {
                        "scene_number": { "type": "INTEGER" },
                        "subject_type": { "type": "STRING" },
                        "rig_mode": { "type": "STRING" },
                        "motivation": { "type": "STRING" },
                        "action": { "type": "STRING" },
                        "active_joints": { "type": "ARRAY", "items": { "type": "STRING" } },
                        "motions": { "type": "ARRAY", "items": { "type": "STRING" } },
                        "required_action_asset": { "type": "STRING" },
                        "camera_motion": { "type": "STRING" },
                        "tension_level": { "type": "STRING" },
                        "voice_direction": { "type": "STRING" },
                        "template_hint": { "type": "STRING" },
                        "notes": { "type": "STRING" }
                    },
                    "required": ["scene_number", "subject_type", "rig_mode"]
                }
            }
        },
        "required": ["scenes"]
    })
});

pub static EPISODE_CAST_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "OBJECT",
        "properties": {
            "characters": {
                "type": "ARRAY",
                "items": {
                    "type": "OBJECT",
                    "properties": {
                        "name": { "type": "STRING" },
                        "aliases": { "type": "ARRAY", "items": { "type": "STRING" } },
                        "role": { "type": "STRING" },
                        "profile": { "type": "STRING" },
                        "from_roster": { "type": "BOOLEAN" }
                    },
                    "required": ["name", "profile"]
                }
            }
        },
        "required": ["characters"]
    })
});

pub static ART_SET_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "OBJECT",
        "properties": {
            "assets": {
                "type": "ARRAY",
                "items": {
                    "type": "OBJECT",
                    "properties": {
                        "kind": { "type": "STRING" },
                        "label": { "type": "STRING" },
                        "prompt": { "type": "STRING" }
                    },
                    "required": ["kind", "label", "prompt"]
                }
            }
        },
        "required": ["assets"]
    })
});

pub static SCENE_SPEC_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "OBJECT",
        "properties": {
            "specs": {
                "type": "ARRAY",
                "items": {
                    "type": "OBJECT",
                    "properties": {
                        "scene_number": { "type": "INTEGER" },
                        "template": { "type": "STRING" },
                        "duration_seconds": { "type": "NUMBER" },
                        "assets": {
                            "type": "OBJECT",
                            "properties": {
                                "background": { "type": "STRING" },
                                "character": { "type": "STRING" },
                                "prop": { "type": "STRING" }
                            }
                        },
                        "variables": { "type": "OBJECT" }
                    },
                    "required": ["scene_number", "template"]
                }
            }
        },
        "required": ["specs"]
    })
});

pub static EDL_SCHEMA: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "type": "OBJECT",
        "properties": {
            "edl": {
                "type": "ARRAY",
                "items": {
                    "type": "OBJECT",
                    "properties": {
                        "scene_number": { "type": "INTEGER" },
                        "start_seconds": { "type": "NUMBER" },
                        "end_seconds": { "type": "NUMBER" },
                        "playback_rate": { "type": "NUMBER" },
                        "transition": { "type": "STRING" }
                    },
                    "required": ["scene_number", "start_seconds", "end_seconds"]
                }
            }
        },
        "required": ["edl"]
    })
});

// ---------------------------------------------------------------------------
// Prompt loader (`config/prompt/mode_c.yaml`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeCStepPrompt {
    pub system: String,
    pub template: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeCPrompts {
    pub common_system: String,
    pub steps: BTreeMap<String, ModeCStepPrompt>,
}

impl ModeCPrompts {
    pub fn system(&self, step: &str) -> String {
        let step_sys = self.steps.get(step).map(|s| s.system.trim()).unwrap_or("");
        if step_sys.is_empty() {
            self.common_system.clone()
        } else if self.common_system.is_empty() {
            step_sys.to_string()
        } else {
            format!("{}\n{step_sys}", self.common_system)
        }
    }

    /// Render a Python `.format(...)`-compatible template, unescaping `{{` / `}}`.
    pub fn render(&self, step: &str, values: &[(&str, &str)]) -> PipelineResult<String> {
        let block = self.steps.get(step).ok_or_else(|| {
            PipelineError::Contract(format!("Mode C has no prompt for step '{step}'"))
        })?;
        render_python_template(&block.template, values, step)
    }
}

fn render_python_template(
    template: &str,
    values: &[(&str, &str)],
    step: &str,
) -> PipelineResult<String> {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::with_capacity(template.len() + 64);
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '{' {
            if i + 1 < chars.len() && chars[i + 1] == '{' {
                out.push('{');
                i += 2;
                continue;
            }
            let start = i + 1;
            let mut end = start;
            while end < chars.len() && chars[end] != '}' {
                end += 1;
            }
            if end >= chars.len() {
                return Err(PipelineError::Contract(format!(
                    "Mode C prompt '{step}' has unclosed '{{'"
                )));
            }
            let key: String = chars[start..end].iter().collect();
            let trimmed = key.trim();
            let Some((_, val)) = values.iter().find(|(k, _)| *k == trimmed) else {
                return Err(PipelineError::Contract(format!(
                    "Mode C prompt '{step}' needs placeholder '{trimmed}'"
                )));
            };
            out.push_str(val);
            i = end + 1;
            continue;
        }
        if ch == '}' && i + 1 < chars.len() && chars[i + 1] == '}' {
            out.push('}');
            i += 2;
            continue;
        }
        out.push(ch);
        i += 1;
    }
    Ok(out)
}

pub fn mode_c_prompts_from_json(raw: &Value, source_label: &str) -> PipelineResult<ModeCPrompts> {
    let Some(map) = raw.as_object() else {
        return Err(PipelineError::InvalidInput(format!(
            "Invalid Mode C prompt YAML at {source_label}"
        )));
    };
    let steps_obj = map
        .get("steps")
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
        .ok_or_else(|| {
            PipelineError::InvalidInput(format!(
                "Mode C prompt YAML has no 'steps' block: {source_label}"
            ))
        })?;

    let common_system = map
        .get("system")
        .and_then(|s| s.get("common"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    let mut steps = BTreeMap::new();
    for (name, block) in steps_obj {
        let Some(b) = block.as_object() else {
            continue;
        };
        steps.insert(
            name.clone(),
            ModeCStepPrompt {
                system: b
                    .get("system")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                template: b
                    .get("template")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            },
        );
    }
    Ok(ModeCPrompts {
        common_system,
        steps,
    })
}

/// Load Mode C prompt templates from `config/prompt/mode_c.yaml` (or explicit path).
pub fn load_mode_c_prompts(path: Option<&Path>) -> PipelineResult<ModeCPrompts> {
    let prompt_path = path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| default_config_root().join("prompt").join("mode_c.yaml"));
    let text = fs::read_to_string(&prompt_path)?;
    let yaml: serde_yaml::Value = serde_yaml::from_str(&text)?;
    let json = yaml_to_json(&yaml);
    mode_c_prompts_from_json(&json, &prompt_path.to_string_lossy())
}

// ---------------------------------------------------------------------------
// GeminiBridge — text (9Router) + image (Gemini) with full call tracing
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct GeminiBridge {
    pub image_adapter: Arc<dyn StructuredLlmBridge>,
    pub text_adapter: Option<Arc<dyn StructuredLlmBridge>>,
    pub repository: Option<StudioRepository>,
    pub episode_id: String,
    pub project_id: String,
    pub text_provider: String,
    pub text_model: String,
    pub image_provider: String,
    pub image_model: String,
    fallback_notices: Arc<Mutex<Vec<String>>>,
}

impl std::fmt::Debug for GeminiBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeminiBridge")
            .field("episode_id", &self.episode_id)
            .field("project_id", &self.project_id)
            .field("text_provider", &self.text_provider)
            .field("text_model", &self.text_model)
            .field("image_provider", &self.image_provider)
            .field("image_model", &self.image_model)
            .field("has_text_adapter", &self.text_adapter.is_some())
            .finish()
    }
}

impl GeminiBridge {
    pub fn new(
        image_adapter: Arc<dyn StructuredLlmBridge>,
        text_adapter: Option<Arc<dyn StructuredLlmBridge>>,
        repository: Option<StudioRepository>,
        episode_id: impl Into<String>,
        project_id: impl Into<String>,
    ) -> Self {
        Self {
            image_adapter,
            text_adapter,
            repository,
            episode_id: episode_id.into(),
            project_id: project_id.into(),
            text_provider: "router_text".to_string(),
            text_model: String::new(),
            image_provider: "gemini".to_string(),
            image_model: String::new(),
            fallback_notices: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn with_text_meta(mut self, provider: impl Into<String>, model: impl Into<String>) -> Self {
        self.text_provider = provider.into();
        self.text_model = model.into();
        self
    }

    pub fn with_image_meta(
        mut self,
        provider: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        self.image_provider = provider.into();
        self.image_model = model.into();
        self
    }

    pub fn fallback_notices(&self) -> Vec<String> {
        self.fallback_notices
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// D-149: text calls strictly use `text_adapter` (never silently fall back to Gemini).
    fn require_text_adapter(&self) -> PipelineResult<&Arc<dyn StructuredLlmBridge>> {
        self.text_adapter.as_ref().ok_or_else(|| {
            PipelineError::Contract(
                "Mode C cần adapter LLM text (9Router) nhưng không có. \
                 Cấu hình provider `router_text` trong config/providers.yaml."
                    .to_string(),
            )
        })
    }

    fn map_provider_error(step: &str, err: studio_providers::ProviderError) -> PipelineError {
        let msg = format!("{step}: {err}");
        // CRITICAL: ProviderBadOutput is a contract error, NOT a quota block!
        if err.kind() == ProviderErrorKind::BadOutput {
            PipelineError::Contract(msg)
        } else {
            PipelineError::blocked(MODE_C_QUOTA_BLOCKED_REASON, msg)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_trace(
        &self,
        step: &str,
        provider: &str,
        model: &str,
        modality: &str,
        request_payload: &Value,
        response: Option<&Value>,
        parsed: Option<&Value>,
        error: &str,
        started: Instant,
    ) {
        let Some(ref repo) = self.repository else {
            return;
        };
        if self.episode_id.is_empty() {
            return;
        }
        let duration_ms = started.elapsed().as_millis() as i64;
        if let Err(err) = repo.record_llm_call(
            &self.episode_id,
            step,
            provider,
            model,
            modality,
            request_payload,
            response,
            parsed,
            error,
            duration_ms,
            &self.project_id,
        ) {
            tracing::warn!(step, error = %err, "Failed to persist llm_call_traces row");
        }
    }

    pub async fn generate_json(
        &self,
        step: &str,
        prompt: &str,
        system_instruction: &str,
        schema: Option<&Value>,
        model: &str,
    ) -> PipelineResult<Value> {
        let adapter = self.require_text_adapter()?;
        let eff_model = if model.is_empty() {
            self.text_model.as_str()
        } else {
            model
        };
        let empty_schema = json!({});
        let active_schema = schema.unwrap_or(&empty_schema);
        let request_payload = json!({
            "kind": self.text_provider,
            "model": eff_model,
            "prompt": prompt,
            "system_instruction": system_instruction,
            "schema": active_schema,
        });
        let started = Instant::now();
        match adapter
            .generate_json(step, prompt, system_instruction, active_schema)
            .await
        {
            Ok(parsed) => {
                if !parsed.is_object() {
                    let msg = format!("{step}: LLM returned non-object JSON payload");
                    self.record_trace(
                        step,
                        &self.text_provider,
                        eff_model,
                        "text",
                        &request_payload,
                        Some(&parsed),
                        None,
                        &msg,
                        started,
                    );
                    return Err(PipelineError::Contract(msg));
                }
                self.record_trace(
                    step,
                    &self.text_provider,
                    eff_model,
                    "text",
                    &request_payload,
                    Some(&parsed),
                    Some(&parsed),
                    "",
                    started,
                );
                Ok(parsed)
            }
            Err(err) => {
                let err_msg = err.to_string();
                self.record_trace(
                    step,
                    &self.text_provider,
                    eff_model,
                    "text",
                    &request_payload,
                    None,
                    None,
                    &err_msg,
                    started,
                );
                Err(Self::map_provider_error(step, err))
            }
        }
    }

    pub async fn generate_text(
        &self,
        step: &str,
        prompt: &str,
        system_instruction: &str,
        model: &str,
    ) -> PipelineResult<String> {
        let adapter = self.require_text_adapter()?;
        let eff_model = if model.is_empty() {
            self.text_model.as_str()
        } else {
            model
        };
        let request_payload = json!({
            "kind": self.text_provider,
            "model": eff_model,
            "prompt": prompt,
            "system_instruction": system_instruction,
        });
        let started = Instant::now();
        match adapter
            .generate_text(step, prompt, system_instruction)
            .await
        {
            Ok(text) => {
                let parsed = json!({ "text": text });
                self.record_trace(
                    step,
                    &self.text_provider,
                    eff_model,
                    "text",
                    &request_payload,
                    Some(&parsed),
                    Some(&parsed),
                    "",
                    started,
                );
                Ok(text)
            }
            Err(err) => {
                let err_msg = err.to_string();
                self.record_trace(
                    step,
                    &self.text_provider,
                    eff_model,
                    "text",
                    &request_payload,
                    None,
                    None,
                    &err_msg,
                    started,
                );
                Err(Self::map_provider_error(step, err))
            }
        }
    }

    /// Generate PNG image bytes via Gemini image adapter.
    /// Defaults `image_size` to `"1K"` (NOT `"2K"`).
    pub async fn generate_image(
        &self,
        step: &str,
        prompt: &str,
        model: &str,
        aspect_ratio: &str,
        image_size: &str,
        background: &str,
    ) -> PipelineResult<Vec<u8>> {
        let eff_model = if model.is_empty() {
            self.image_model.as_str()
        } else {
            model
        };
        let eff_aspect = if aspect_ratio.trim().is_empty() {
            "1:1"
        } else {
            aspect_ratio.trim()
        };
        let eff_size = if image_size.trim().is_empty() {
            DEFAULT_IMAGE_SIZE
        } else {
            image_size.trim()
        };
        let eff_bg = if background.trim().is_empty() {
            "transparent"
        } else {
            background.trim()
        };

        let request_payload = json!({
            "model": eff_model,
            "input": [{ "type": "text", "text": prompt }],
            "response_format": {
                "type": "image",
                "background": eff_bg,
                "mime_type": "image/png",
                "aspect_ratio": eff_aspect,
                "image_size": eff_size,
            }
        });
        let started = Instant::now();
        match self
            .image_adapter
            .generate_image(step, prompt, eff_aspect, eff_size, eff_bg)
            .await
        {
            Ok(bytes) => {
                let parsed = json!({ "bytes": bytes.len() });
                self.record_trace(
                    step,
                    &self.image_provider,
                    eff_model,
                    "image",
                    &request_payload,
                    Some(&parsed),
                    Some(&parsed),
                    "",
                    started,
                );
                Ok(bytes)
            }
            Err(err) => {
                let err_msg = err.to_string();
                self.record_trace(
                    step,
                    &self.image_provider,
                    eff_model,
                    "image",
                    &request_payload,
                    None,
                    None,
                    &err_msg,
                    started,
                );
                Err(Self::map_provider_error(step, err))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Asset naming & lookup helpers (D-148, D-152)
// ---------------------------------------------------------------------------

pub fn write_png(path: &Path, data: &[u8]) -> PipelineResult<PathBuf> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, data)?;
    Ok(path.to_path_buf())
}

/// Convert text into a compact, accent-free ASCII slug (`đ`/`Đ` -> `d`).
pub fn ascii_slug(text: &str) -> String {
    studio_core::asset_library::ascii_slug(text)
}

pub fn asset_filename(kind: &str, label: &str) -> String {
    format!("{kind}_{}.png", ascii_slug(label))
}

pub fn scene_asset_key(kind: &str, label: &str) -> String {
    format!("{kind}_{}", ascii_slug(label))
}

/// Map `asset_key -> file path` from repository asset rows.
pub fn asset_key_map(assets: &[Value]) -> BTreeMap<String, String> {
    let mut mapping = BTreeMap::new();
    for asset in assets {
        let path = asset
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if path.is_empty() {
            continue;
        }
        let meta_key = asset
            .get("metadata")
            .and_then(|m| m.get("asset_key"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                let raw = asset.get("metadata_json").and_then(Value::as_str)?;
                let parsed: Value = serde_json::from_str(raw).ok()?;
                parsed
                    .get("asset_key")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .or_else(|| {
                asset
                    .get("key")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });
        let key = meta_key.unwrap_or_else(|| {
            let kind = asset
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or(ASSET_KIND_BACKGROUND);
            let label = asset.get("label").and_then(Value::as_str).unwrap_or("");
            scene_asset_key(kind, label)
        });
        mapping.insert(key, path.to_string());
    }
    mapping
}

pub fn normalize_asset_kind(raw: &str) -> &'static str {
    let text = raw.trim().to_lowercase();
    if text.contains("background")
        || text.contains("backdrop")
        || text.contains("scene")
        || text.contains("environment")
    {
        ASSET_KIND_BACKGROUND
    } else if text.contains("character") || text.contains("person") || text.contains("actor") {
        ASSET_KIND_CHARACTER
    } else if text.contains("prop") || text.contains("object") || text.contains("item") {
        ASSET_KIND_PROP
    } else {
        ASSET_KIND_PROP
    }
}

pub fn asset_background_is_transparent(kind: &str) -> bool {
    kind != ASSET_KIND_BACKGROUND
}
