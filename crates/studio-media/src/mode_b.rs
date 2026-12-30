//! Mode B HyperFrames renderer, template resolver, composition builder, and action registry.
//!
//! Pure-Rust port of `app/mode_b.py` (D-21, D-31, D-73, D-76, D-93, D-94, D-95, D-97, D-128).

use crate::error::MediaError;
pub use crate::ffmpeg::{ffmpeg_video_encode_args, probe_video_mp4};
use crate::ffmpeg::{run_command_with_timeout, tail_str, to_ffmpeg_posix_path, which_bin};
use crate::mode_b_contract::{
    assert_valid_template, extract_layers, find_composition_root, inline_declarations, is_layer,
    layer_identity, parse_compound, parse_css, parse_html, resolve_z_index, CssRule, Element,
    LayerInfo,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

/// Hard clip duration ceiling (AGENTS §4.7 / D-97): rendered clips never exceed 10.0 seconds.
pub const MAX_CLIP_DURATION_SECONDS: f64 = studio_core::domain::MAX_CLIP_DURATION_SECONDS;

/// Contract paint-order z-index defaults (`templates/mode_b/CONTRACT.md` §5).
pub const DEFAULT_LAYER_Z_INDEX: &[(&str, i64)] = &[
    ("background", 0),
    ("character", 10),
    ("foreground", 20),
    ("fx", 30),
    ("text", 40),
];

const DEFAULT_WIDTH: u32 = 1920;
const DEFAULT_HEIGHT: u32 = 1080;

const INACTIVE_MOTION_VALUES: &[&str] = &["", "none", "static", "false", "0"];
const CAMERA_MOVE_KEYS: &[&str] = &[
    "zoom",
    "pan",
    "pan_x",
    "pan_y",
    "push",
    "dolly",
    "tilt",
    "scale_delta",
    "move",
    "amount",
];
const BUILTIN_PLACEHOLDERS: &[&str] = &[
    "scene_number",
    "scene_id",
    "composition_id",
    "duration",
    "duration_seconds",
    "width",
    "height",
];
const FALSEY_ENV_VALUES: &[&str] = &["0", "false", "no", "off"];

fn placeholder_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\{\{\s*([A-Za-z0-9_.:-]+)\s*\}\}").ok())
        .as_ref()
}

fn script_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<script\b[^>]*>(.*?)</script>").ok())
        .as_ref()
}

fn gsap_call_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"\b[A-Za-z_$][\w$]*\s*\.\s*(?:to|from|fromTo)\s*\(\s*["']([^"']+)["']"#).ok()
    })
    .as_ref()
}

fn slug_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[^a-z0-9_]+").ok()).as_ref()
}

// ---------------------------------------------------------------------------
// Data models
// ---------------------------------------------------------------------------

/// Clamp any positive finite clip duration to `MAX_CLIP_DURATION_SECONDS` (`10.0s`).
pub fn clamp_clip_duration(duration_seconds: f64) -> Result<f64, MediaError> {
    if !duration_seconds.is_finite() || duration_seconds <= 0.0 {
        return Err(MediaError::InvalidInput(format!(
            "duration_seconds must be a finite number > 0, got {duration_seconds}"
        )));
    }
    if duration_seconds > MAX_CLIP_DURATION_SECONDS {
        tracing::warn!(
            "Clamping Mode B clip duration from {:.3}s to {:.1}s (D-97 invariant).",
            duration_seconds,
            MAX_CLIP_DURATION_SECONDS
        );
        return Ok(MAX_CLIP_DURATION_SECONDS);
    }
    Ok(duration_seconds)
}

fn parse_scene_number(map: &Map<String, Value>) -> Result<u32, MediaError> {
    let raw = map
        .get("scene_number")
        .or_else(|| map.get("number"))
        .ok_or_else(|| {
            MediaError::InvalidInput(
                "SceneSpec requires 'scene_number' (or 'number') as an integer >= 1".to_string(),
            )
        })?;
    let val = match raw {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
    .ok_or_else(|| {
        MediaError::InvalidInput(format!(
            "Invalid scene_number {raw}: expected an integer >= 1"
        ))
    })?;
    if val < 1 || val > u32::MAX as u64 {
        return Err(MediaError::InvalidInput(format!(
            "scene_number must be >= 1, got {val}"
        )));
    }
    Ok(val as u32)
}

fn parse_duration_seconds(map: &Map<String, Value>) -> Result<f64, MediaError> {
    let raw = map
        .get("duration_seconds")
        .or_else(|| map.get("duration"))
        .ok_or_else(|| {
            MediaError::InvalidInput(
                "SceneSpec requires 'duration_seconds' (or 'duration') > 0".to_string(),
            )
        })?;
    let val = match raw {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
    .ok_or_else(|| {
        MediaError::InvalidInput(format!(
            "Invalid duration_seconds {raw}: expected a number > 0"
        ))
    })?;
    clamp_clip_duration(val)
}

fn extract_assets(map: &Map<String, Value>) -> Result<BTreeMap<String, String>, MediaError> {
    let mut assets = BTreeMap::new();
    match map.get("assets") {
        None | Some(Value::Null) => {}
        Some(Value::Object(obj)) => {
            for (k, v) in obj {
                if !v.is_null() {
                    let s = match v {
                        Value::String(st) => st.clone(),
                        other => other.to_string(),
                    };
                    assets.insert(k.clone(), s);
                }
            }
        }
        Some(_) => {
            return Err(MediaError::InvalidInput(
                "SceneSpec 'assets' must be a mapping of name -> path".to_string(),
            ));
        }
    }
    if let Some(frame_path) = map
        .get("frame")
        .and_then(|f| f.as_object())
        .and_then(|f| f.get("path"))
        .and_then(|p| p.as_str())
    {
        if !frame_path.trim().is_empty() {
            assets
                .entry("frame".to_string())
                .or_insert_with(|| frame_path.to_string());
            assets
                .entry("background".to_string())
                .or_insert_with(|| frame_path.to_string());
        }
    }
    if let Some(layers) = map.get("layers").and_then(|l| l.as_array()) {
        for item in layers {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let kind = obj
                .get("kind")
                .or_else(|| obj.get("layer"))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase());
            let path = obj.get("path").and_then(|v| v.as_str()).map(str::trim);
            if let (Some(k), Some(p)) = (kind, path) {
                if !k.is_empty() && !p.is_empty() {
                    assets.entry(k).or_insert_with(|| p.to_string());
                }
            }
        }
    }
    Ok(assets)
}

/// Thin, immutable Mode B scene descriptor preserving the full agent payload (D-73).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneSpec {
    pub scene_number: u32,
    pub duration_seconds: f64,
    #[serde(default)]
    pub template: String,
    #[serde(default)]
    pub variables: Map<String, Value>,
    #[serde(default)]
    pub assets: BTreeMap<String, String>,
    #[serde(default)]
    pub raw: Map<String, Value>,
}

impl SceneSpec {
    /// Construct a new `SceneSpec`, validating `scene_number >= 1` and hard-clamping duration `<= 10.0s`.
    pub fn new(
        scene_number: u32,
        duration_seconds: f64,
        template: impl Into<String>,
    ) -> Result<Self, MediaError> {
        if scene_number < 1 {
            return Err(MediaError::InvalidInput(format!(
                "scene_number must be >= 1, got {scene_number}"
            )));
        }
        let clamped = clamp_clip_duration(duration_seconds)?;
        Ok(Self {
            scene_number,
            duration_seconds: clamped,
            template: template.into(),
            variables: Map::new(),
            assets: BTreeMap::new(),
            raw: Map::new(),
        })
    }

    /// Decode a `SceneSpec` from a JSON object, hard-clamping duration to `<= 10.0s`.
    pub fn from_value(value: &Value) -> Result<Self, MediaError> {
        let map = value.as_object().ok_or_else(|| {
            MediaError::InvalidInput("SceneSpec expects a JSON object".to_string())
        })?;
        let template = match map.get("template") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(_) => {
                return Err(MediaError::InvalidInput(
                    "SceneSpec 'template' must be a string".to_string(),
                ));
            }
        };
        let variables = match map.get("variables") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(obj)) => obj.clone(),
            Some(_) => {
                return Err(MediaError::InvalidInput(
                    "SceneSpec 'variables' must be a mapping".to_string(),
                ));
            }
        };
        Ok(Self {
            scene_number: parse_scene_number(map)?,
            duration_seconds: parse_duration_seconds(map)?,
            template,
            variables,
            assets: extract_assets(map)?,
            raw: map.clone(),
        })
    }

    /// Parse a `SceneSpec` from a JSON string.
    pub fn from_json(payload: &str) -> Result<Self, MediaError> {
        let value: Value = serde_json::from_str(payload)?;
        Self::from_value(&value)
    }

    /// Serialize back to a JSON object merging preserved `raw` fields.
    pub fn to_value(&self) -> Value {
        let mut merged = self.raw.clone();
        merged.insert("scene_number".to_string(), Value::from(self.scene_number));
        merged.insert(
            "duration_seconds".to_string(),
            Value::from(self.duration_seconds),
        );
        merged.insert("template".to_string(), Value::from(self.template.clone()));
        merged.insert(
            "variables".to_string(),
            Value::Object(self.variables.clone()),
        );
        let assets_obj: Map<String, Value> = self
            .assets
            .iter()
            .map(|(k, v)| (k.clone(), Value::from(v.clone())))
            .collect();
        merged.insert("assets".to_string(), Value::Object(assets_obj));
        Value::Object(merged)
    }
}

/// Advisory check for Mode B parallax/camera motion (D-21, D-31, R-MODB-06).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MotionCapabilityReport {
    pub independent_moving_layers: usize,
    pub has_camera_move: bool,
    pub meets_minimum: bool,
    pub warnings: Vec<String>,
    pub moving_layer_names: Vec<String>,
}

/// Verified output of a Mode B HyperFrames render.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModeBRenderResult {
    pub output_path: PathBuf,
    pub composition_path: PathBuf,
    pub duration_seconds: f64,
    pub fps: u32,
    pub warnings: Vec<String>,
    pub layers: Vec<LayerInfo>,
    pub motion: MotionCapabilityReport,
}

/// Default number of scenes bundled into one nested HyperFrames chapter composition.
pub const DEFAULT_BATCH_SCENES: usize = 16;
/// Default parallel Chrome worker count for batched HyperFrames chapter renders.
pub const DEFAULT_HYPERFRAMES_WORKERS: u32 = 4;

/// Resolve how many scenes are grouped per HyperFrames chapter render (`1` = legacy per-scene).
pub fn resolve_batch_scenes() -> usize {
    std::env::var("NIGHTMARE_MODE_B_BATCH_SCENES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, 64))
        .unwrap_or(DEFAULT_BATCH_SCENES)
}

/// Resolve parallel HyperFrames capture worker count (`1..=12`, default `4`).
pub fn resolve_hyperframes_workers() -> u32 {
    std::env::var("NIGHTMARE_HYPERFRAMES_WORKERS")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .map(|n| n.clamp(1, 12))
        .unwrap_or(DEFAULT_HYPERFRAMES_WORKERS)
}

/// Resolve HyperFrames render quality (`NIGHTMARE_MODE_B_QUALITY`, default `"looks"` CRF 16).
pub fn resolve_mode_b_quality() -> String {
    match std::env::var("NIGHTMARE_MODE_B_QUALITY") {
        Ok(raw) if !raw.trim().is_empty() => raw.trim().to_string(),
        _ => "looks".to_string(),
    }
}

/// One scene input inside a multi-scene HyperFrames chapter render batch.
#[derive(Debug, Clone)]
pub struct BatchSceneInput {
    pub spec: SceneSpec,
    pub template_html: String,
    pub output_path: PathBuf,
    pub composition_id: Option<String>,
}

/// Frame-quantized timeline slot for one sub-composition inside a chapter render.
#[derive(Debug, Clone, PartialEq)]
pub struct BatchSlot {
    pub start_frame: u64,
    pub frame_count: u64,
    pub start_seconds: f64,
    pub duration_seconds: f64,
}

/// Options passed to `render_clip` and `render_clips_batched`.
#[derive(Debug, Clone)]
pub struct RenderClipOptions {
    pub assets_root: Option<PathBuf>,
    pub fps: u32,
    pub quality: String,
    pub timeout_s: f64,
    pub use_gpu: Option<bool>,
    pub composition_id: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub hyperframes_bin: Option<String>,
}

impl Default for RenderClipOptions {
    fn default() -> Self {
        Self {
            assets_root: None,
            fps: 24,
            quality: resolve_mode_b_quality(),
            timeout_s: 300.0,
            use_gpu: None,
            composition_id: None,
            width: None,
            height: None,
            hyperframes_bin: None,
        }
    }
}

/// Classified placeholders extracted from a Mode B HTML template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplatePlaceholders {
    pub assets: Vec<String>,
    pub variables: Vec<String>,
}

// ---------------------------------------------------------------------------
// Path safety & template resolution
// ---------------------------------------------------------------------------

fn lexical_has_parent_escape(path: &Path) -> bool {
    let mut depth = 0isize;
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return true;
                }
            }
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return true,
        }
    }
    false
}

/// Return inline HTML directly, or safely load a template relative to `templates_dir`.
///
/// Rejects absolute paths, `..` traversal, and symlink escapes outside `templates_dir`.
pub fn resolve_template(template_ref: &str, templates_dir: &Path) -> Result<String, MediaError> {
    if template_ref.trim().is_empty() {
        return Err(MediaError::InvalidInput(
            "template_ref must be a non-empty string".to_string(),
        ));
    }
    if template_ref.contains('<') && template_ref.contains('>') {
        return Ok(template_ref.to_string());
    }

    let trimmed = template_ref.trim();
    let ref_path = Path::new(trimmed);
    if ref_path.is_absolute() || trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(MediaError::PathTraversal(format!(
            "Template path must be relative to templates_dir: '{trimmed}'"
        )));
    }
    if lexical_has_parent_escape(ref_path) {
        return Err(MediaError::PathTraversal(format!(
            "Template path escapes templates_dir: '{trimmed}'"
        )));
    }

    let base_dir = std::fs::canonicalize(templates_dir)
        .map_err(|_| MediaError::TemplateNotFound(templates_dir.join(ref_path)))?;

    let direct = base_dir.join(ref_path);
    if direct.exists() {
        let canonical = std::fs::canonicalize(&direct)?;
        if !canonical.starts_with(&base_dir) {
            return Err(MediaError::PathTraversal(format!(
                "Template path escapes templates_dir: '{trimmed}'"
            )));
        }
        if canonical.is_file() {
            return Ok(std::fs::read_to_string(&canonical)?);
        }
    }

    if !trimmed.to_ascii_lowercase().ends_with(".html") {
        let html_candidate = base_dir.join(format!("{trimmed}.html"));
        if html_candidate.exists() {
            let canonical = std::fs::canonicalize(&html_candidate)?;
            if !canonical.starts_with(&base_dir) {
                return Err(MediaError::PathTraversal(format!(
                    "Template path escapes templates_dir: '{trimmed}'"
                )));
            }
            if canonical.is_file() {
                return Ok(std::fs::read_to_string(&canonical)?);
            }
        }
    }

    Err(MediaError::TemplateNotFound(direct))
}

/// List all `*.html` Mode B templates inside `templates_dir` in sorted order.
pub fn list_mode_b_templates(templates_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(templates_dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|ext| ext.to_str())
                    .map(|ext| ext.eq_ignore_ascii_case("html"))
                    .unwrap_or(false)
        })
        .collect();
    files.sort();
    files
}

/// Dynamically discover all `action_*.html` Mode B templates on disk.
pub fn discover_action_templates(templates_dir: &Path) -> BTreeMap<String, PathBuf> {
    let mut map = BTreeMap::new();
    for path in list_mode_b_templates(templates_dir) {
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if name.starts_with("action_") {
                map.insert(name.to_string(), path);
            }
        }
    }
    map
}

// ---------------------------------------------------------------------------
// Composition building
// ---------------------------------------------------------------------------

fn format_number(value: f64) -> String {
    let s = format!("{value:.3}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn stringify_json_value(value: &Value) -> String {
    match value {
        Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else if let Some(f) = n.as_f64() {
                format_number(f)
            } else {
                n.to_string()
            }
        }
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else if let Some(local) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(local)
    } else {
        path.to_path_buf()
    }
}

fn resolve_asset_path(raw_path: &str, assets_root: Option<&Path>) -> Result<String, MediaError> {
    let text = raw_path.trim();
    if text.is_empty()
        || text.starts_with("http://")
        || text.starts_with("https://")
        || text.starts_with("data:")
        || text.starts_with("file://")
    {
        return Ok(text.to_string());
    }
    let Some(root_raw) = assets_root else {
        return Ok(text.replace('\\', "/"));
    };

    let root = std::fs::canonicalize(root_raw).unwrap_or_else(|_| root_raw.to_path_buf());
    let candidate = Path::new(text);
    if candidate.is_absolute() {
        let resolved = std::fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf());
        if let Ok(rel) = resolved.strip_prefix(&root) {
            return Ok(format!("./{}", to_ffmpeg_posix_path(rel)));
        }
        return Ok(to_ffmpeg_posix_path(&resolved));
    }

    if lexical_has_parent_escape(candidate) {
        return Err(MediaError::PathTraversal(format!(
            "Asset path escapes assets_root: '{raw_path}'"
        )));
    }
    let joined = root.join(candidate);
    let resolved = if joined.exists() {
        std::fs::canonicalize(&joined)?
    } else if candidate.exists() {
        let abs_candidate = std::fs::canonicalize(candidate)?;
        if let Ok(rel) = abs_candidate.strip_prefix(&root) {
            return Ok(format!("./{}", to_ffmpeg_posix_path(rel)));
        }
        joined
    } else {
        joined
    };
    let rel = resolved.strip_prefix(&root).map_err(|_| {
        MediaError::PathTraversal(format!("Asset path escapes assets_root: '{raw_path}'"))
    })?;
    let rel_posix = to_ffmpeg_posix_path(rel);
    if text.starts_with("./") || text.starts_with(".\\") {
        Ok(format!("./{rel_posix}"))
    } else {
        Ok(rel_posix)
    }
}

fn build_placeholder_context(
    spec: &SceneSpec,
    assets_root: Option<&Path>,
    composition_id: Option<&str>,
    width: Option<u32>,
    height: Option<u32>,
) -> Result<HashMap<String, String>, MediaError> {
    let scene_id = format!("scene-{:03}", spec.scene_number);
    let dur_str = format_number(spec.duration_seconds);
    let mut ctx = HashMap::new();
    ctx.insert("scene_number".to_string(), spec.scene_number.to_string());
    ctx.insert("scene_id".to_string(), scene_id.clone());
    ctx.insert(
        "composition_id".to_string(),
        composition_id.unwrap_or(&scene_id).to_string(),
    );
    ctx.insert("duration".to_string(), dur_str.clone());
    ctx.insert("duration_seconds".to_string(), dur_str);
    ctx.insert(
        "width".to_string(),
        width.unwrap_or(DEFAULT_WIDTH).to_string(),
    );
    ctx.insert(
        "height".to_string(),
        height.unwrap_or(DEFAULT_HEIGHT).to_string(),
    );

    for (k, v) in &spec.variables {
        let rendered = stringify_json_value(v);
        ctx.insert(format!("variables.{k}"), rendered.clone());
        ctx.insert(format!("var:{k}"), rendered.clone());
        ctx.entry(k.clone()).or_insert(rendered);
    }
    for (k, raw_path) in &spec.assets {
        let resolved = resolve_asset_path(raw_path, assets_root)?;
        ctx.insert(format!("assets.{k}"), resolved.clone());
        ctx.insert(format!("asset:{k}"), resolved.clone());
        ctx.entry(k.clone()).or_insert(resolved);
    }
    Ok(ctx)
}

fn expand_placeholders(template_html: &str, context: &HashMap<String, String>) -> String {
    let Some(re) = placeholder_re() else {
        return template_html.to_string();
    };
    re.replace_all(template_html, |caps: &regex::Captures<'_>| {
        let key = &caps[1];
        match context.get(key) {
            Some(val) => val.clone(),
            None => caps[0].to_string(),
        }
    })
    .into_owned()
}

fn escape_html_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn rebuild_start_tag(element: &Element, updates: &BTreeMap<String, String>) -> String {
    let mut applied = HashSet::new();
    let mut rendered_attrs = Vec::new();
    for (raw_name, raw_val) in &element.raw_attrs {
        let lower = raw_name.to_ascii_lowercase();
        if let Some(new_val) = updates.get(&lower) {
            applied.insert(lower);
            rendered_attrs.push(format!("{raw_name}=\"{}\"", escape_html_attr(new_val)));
        } else if let Some(val) = raw_val {
            rendered_attrs.push(format!("{raw_name}=\"{}\"", escape_html_attr(val)));
        } else {
            rendered_attrs.push(raw_name.clone());
        }
    }
    for (key, val) in updates {
        if !applied.contains(key) {
            rendered_attrs.push(format!("{key}=\"{}\"", escape_html_attr(val)));
        }
    }
    let attr_blob = if rendered_attrs.is_empty() {
        String::new()
    } else {
        format!(" {}", rendered_attrs.join(" "))
    };
    let close = if element.self_closing { " />" } else { ">" };
    format!("<{}{attr_blob}{close}", element.tag)
}

fn append_inline_z_index(existing_style: &str, z_index: i64) -> String {
    let cleaned = existing_style.trim();
    if cleaned.is_empty() {
        format!("z-index: {z_index};")
    } else if cleaned.ends_with(';') {
        format!("{cleaned} z-index: {z_index};")
    } else {
        format!("{cleaned}; z-index: {z_index};")
    }
}

fn merge_variable_values(existing_raw: Option<&str>, variables: &Map<String, Value>) -> String {
    let mut merged = Map::new();
    if let Some(raw) = existing_raw {
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(raw) {
            for (k, v) in obj {
                merged.insert(k, v);
            }
        }
    }
    for (k, v) in variables {
        merged.insert(k.clone(), v.clone());
    }
    serde_json::to_string(&Value::Object(merged)).unwrap_or_else(|_| "{}".to_string())
}

fn next_default_z_index(identity: &str, used_z: &BTreeSet<i64>) -> i64 {
    if let Some(&(_, base)) = DEFAULT_LAYER_Z_INDEX.iter().find(|&&(k, _)| k == identity) {
        let mut candidate = base;
        while used_z.contains(&candidate) {
            candidate += 1;
        }
        return candidate;
    }
    used_z.iter().copied().max().unwrap_or(0) + 10
}

fn apply_span_edits(html_text: &str, mut edits: Vec<(usize, usize, String)>) -> String {
    if edits.is_empty() {
        return html_text.to_string();
    }
    edits.sort_by_key(|(start, _, _)| *start);
    let mut out = String::with_capacity(html_text.len() + 128);
    let mut cursor = 0usize;
    for (start, end, replacement) in edits {
        if start < cursor || end > html_text.len() {
            continue;
        }
        out.push_str(&html_text[cursor..start]);
        out.push_str(&replacement);
        cursor = end;
    }
    out.push_str(&html_text[cursor..]);
    out
}

/// Populate a Mode B HTML template with `spec` values without breaking its contract.
pub fn build_composition(
    spec: &SceneSpec,
    template_html: &str,
    assets_root: Option<&Path>,
    composition_id: Option<&str>,
    width: Option<u32>,
    height: Option<u32>,
) -> Result<String, MediaError> {
    let context = build_placeholder_context(spec, assets_root, composition_id, width, height)?;
    let orig_parsed = parse_html(template_html);
    let orig_root_comp_id = find_composition_root(&orig_parsed.elements)
        .and_then(|r| r.attrs.get("data-composition-id"))
        .cloned()
        .unwrap_or_default();

    let expanded = expand_placeholders(template_html, &context);
    let parsed = parse_html(&expanded);
    let rules = parse_css(&parsed.style_blocks.join("\n"));

    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    if let Some(root) = find_composition_root(&parsed.elements) {
        let mut updates = BTreeMap::new();
        let has_placeholder_comp_id = placeholder_re()
            .map(|re| re.is_match(&orig_root_comp_id))
            .unwrap_or(false);
        if let Some(cid) = composition_id {
            updates.insert("data-composition-id".to_string(), cid.to_string());
        } else if !has_placeholder_comp_id {
            updates.insert(
                "data-composition-id".to_string(),
                format!("scene-{:03}", spec.scene_number),
            );
        }

        if let Some(w) = width {
            updates.insert("data-width".to_string(), w.to_string());
        } else if root
            .attrs
            .get("data-width")
            .map(|s| s.trim().is_empty())
            .unwrap_or(true)
        {
            updates.insert("data-width".to_string(), DEFAULT_WIDTH.to_string());
        }

        if let Some(h) = height {
            updates.insert("data-height".to_string(), h.to_string());
        } else if root
            .attrs
            .get("data-height")
            .map(|s| s.trim().is_empty())
            .unwrap_or(true)
        {
            updates.insert("data-height".to_string(), DEFAULT_HEIGHT.to_string());
        }

        if !spec.variables.is_empty() {
            let merged = merge_variable_values(
                root.attrs.get("data-variable-values").map(String::as_str),
                &spec.variables,
            );
            updates.insert("data-variable-values".to_string(), merged);
        }

        if !updates.is_empty() {
            edits.push((
                root.span_start,
                root.span_end,
                rebuild_start_tag(root, &updates),
            ));
        }
    }

    let dur_str = format_number(spec.duration_seconds);
    let mut used_z: BTreeSet<i64> = parsed
        .elements
        .iter()
        .filter(|e| is_layer(e))
        .filter_map(|e| resolve_z_index(e, &rules).0)
        .collect();

    for element in &parsed.elements {
        if !is_layer(element) {
            continue;
        }
        let mut updates = BTreeMap::new();
        updates.insert("data-duration".to_string(), dur_str.clone());
        if element
            .attrs
            .get("data-start")
            .map(|s| s.trim().is_empty())
            .unwrap_or(true)
        {
            updates.insert("data-start".to_string(), "0".to_string());
        }
        let (z_val, raw_z) = resolve_z_index(element, &rules);
        if z_val.is_none() && raw_z.is_none() {
            let assigned = next_default_z_index(&layer_identity(element), &used_z);
            used_z.insert(assigned);
            let existing = element.attrs.get("style").map(String::as_str).unwrap_or("");
            updates.insert(
                "style".to_string(),
                append_inline_z_index(existing, assigned),
            );
        }
        edits.push((
            element.span_start,
            element.span_end,
            rebuild_start_tag(element, &updates),
        ));
    }

    Ok(apply_span_edits(&expanded, edits))
}

// ---------------------------------------------------------------------------
// Motion capability advisory check (D-21, D-31, R-MODB-06)
// ---------------------------------------------------------------------------

fn is_inactive_motion(val: &str) -> bool {
    INACTIVE_MOTION_VALUES.contains(&val.trim().to_ascii_lowercase().as_str())
}

fn has_active_css_motion(declarations: &HashMap<String, String>) -> bool {
    for prop in ["animation", "animation-name", "transition"] {
        if let Some(raw) = declarations.get(prop) {
            if !is_inactive_motion(raw) {
                return true;
            }
        }
    }
    false
}

fn element_has_css_motion(element: &Element, rules: &[CssRule]) -> bool {
    if has_active_css_motion(&inline_declarations(element)) {
        return true;
    }
    rules.iter().any(|rule| {
        has_active_css_motion(&rule.declarations)
            && rule.selectors.iter().any(|sel| sel.matches(element))
    })
}

fn gsap_target_matches(selector_text: &str, element: &Element) -> bool {
    let token = selector_text.split_whitespace().next().unwrap_or("");
    parse_compound(token)
        .map(|sel| sel.matches(element))
        .unwrap_or(false)
}

fn is_nonzero_motion(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n
            .as_f64()
            .map(|f| f.is_finite() && f != 0.0)
            .unwrap_or(false),
        Value::String(s) => !is_inactive_motion(s),
        Value::Object(obj) => obj.iter().any(|(k, v)| {
            if k.eq_ignore_ascii_case("type") {
                v.as_str().map(|s| !is_inactive_motion(s)).unwrap_or(false)
            } else {
                is_nonzero_motion(v)
            }
        }),
        Value::Array(arr) => arr.iter().any(is_nonzero_motion),
    }
}

fn canonical_layer_names(layer_elements: &[&Element]) -> HashMap<usize, String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for el in layer_elements {
        let ident = layer_identity(el);
        if !ident.is_empty() {
            *counts.entry(ident).or_insert(0) += 1;
        }
    }
    let mut names = HashMap::new();
    for el in layer_elements {
        let ident = layer_identity(el);
        let id = el.element_id();
        let name = if !ident.is_empty() && counts.get(&ident).copied().unwrap_or(0) == 1 {
            ident
        } else if !ident.is_empty() && !id.is_empty() {
            format!("{ident}#{id}")
        } else if !id.is_empty() {
            id.to_string()
        } else if !ident.is_empty() {
            ident
        } else {
            format!("{}[{}]", el.tag, el.index)
        };
        names.insert(el.index, name);
    }
    names
}

fn detect_spec_motion(spec_map: &Map<String, Value>, moving_layers: &mut BTreeSet<String>) -> bool {
    let mut has_camera = false;
    match spec_map.get("camera") {
        Some(Value::Object(cam)) => {
            let cam_type = cam.get("type").and_then(Value::as_str).unwrap_or("");
            has_camera = !is_inactive_motion(cam_type)
                || CAMERA_MOVE_KEYS
                    .iter()
                    .any(|&k| cam.get(k).map(is_nonzero_motion).unwrap_or(false));
        }
        Some(Value::String(s)) if !is_inactive_motion(s) => has_camera = true,
        _ => {}
    }

    if let Some(layers) = spec_map.get("layers").and_then(Value::as_array) {
        for (idx, item) in layers.iter().enumerate() {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let has_motion = obj.get("motion").map(is_nonzero_motion).unwrap_or(false)
                || obj.get("parallax").map(is_nonzero_motion).unwrap_or(false);
            if has_motion {
                let label = obj
                    .get("kind")
                    .or_else(|| obj.get("layer"))
                    .or_else(|| obj.get("id"))
                    .or_else(|| obj.get("name"))
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .unwrap_or_else(|| format!("layer-{idx}"));
                moving_layers.insert(label);
            }
        }
    }
    has_camera
}

/// Advisory check for >= 2 independent moving layers and a camera move (never returns Err).
pub fn motion_capability(template_html: &str, spec: Option<&SceneSpec>) -> MotionCapabilityReport {
    let parsed = parse_html(template_html);
    let rules = parse_css(&parsed.style_blocks.join("\n"));

    let mut gsap_targets = Vec::new();
    if let (Some(s_re), Some(g_re)) = (script_re(), gsap_call_re()) {
        for sc in s_re.captures_iter(template_html) {
            if let Some(script_body) = sc.get(1) {
                for gc in g_re.captures_iter(script_body.as_str()) {
                    if let Some(target) = gc.get(1) {
                        gsap_targets.push(target.as_str().trim().to_string());
                    }
                }
            }
        }
    }

    let layer_elements: Vec<&Element> = parsed.elements.iter().filter(|e| is_layer(e)).collect();
    let names = canonical_layer_names(&layer_elements);
    let mut moving_layers = BTreeSet::new();
    for el in layer_elements {
        let data_motion = el
            .attrs
            .get("data-motion")
            .map(String::as_str)
            .unwrap_or("");
        if !is_inactive_motion(data_motion)
            || element_has_css_motion(el, &rules)
            || gsap_targets.iter().any(|t| gsap_target_matches(t, el))
        {
            if let Some(name) = names.get(&el.index) {
                moving_layers.insert(name.clone());
            }
        }
    }

    let mut has_camera = parsed.elements.iter().any(|el| {
        if let Some(cam_attr) = el.attrs.get("data-camera") {
            if !is_inactive_motion(cam_attr) {
                return true;
            }
        }
        let is_cam_node = matches!(el.element_id(), "root" | "camera")
            || el.classes().contains(&"camera")
            || el.attrs.contains_key("data-camera");
        is_cam_node
            && (element_has_css_motion(el, &rules)
                || gsap_targets.iter().any(|t| gsap_target_matches(t, el)))
    });

    if let Some(sc) = spec {
        if detect_spec_motion(&sc.raw, &mut moving_layers) {
            has_camera = true;
        }
    }

    let count = moving_layers.len();
    let mut warnings = Vec::new();
    if count < 2 {
        warnings.push(format!(
            "Mode B motion warning: detected {count} independent moving layer(s) \
             (minimum 2 required to avoid a static slideshow; D-21/D-31/R-MODB-06)."
        ));
    }
    if !has_camera {
        warnings.push(
            "Mode B motion warning: no camera move detected \
             (camera push/pan/zoom required alongside moving layers; D-21/D-31/R-MODB-06)."
                .to_string(),
        );
    }

    MotionCapabilityReport {
        independent_moving_layers: count,
        has_camera_move: has_camera,
        meets_minimum: count >= 2 && has_camera,
        warnings,
        moving_layer_names: moving_layers.into_iter().collect(),
    }
}

// ---------------------------------------------------------------------------
// GPU resolution & HyperFrames CLI execution
// ---------------------------------------------------------------------------

/// Resolve whether Mode B rendering/encoding uses GPU acceleration.
///
/// Defaults to `true` unless `use_gpu == Some(false)` or `NIGHTMARE_MODE_B_GPU` is `0|false|no|off`.
pub fn resolve_gpu_enabled(use_gpu: Option<bool>) -> bool {
    if let Some(flag) = use_gpu {
        return flag;
    }
    let raw = std::env::var("NIGHTMARE_MODE_B_GPU").unwrap_or_else(|_| "1".to_string());
    !FALSEY_ENV_VALUES.contains(&raw.trim().to_ascii_lowercase().as_str())
}

fn validate_template_early(
    spec: &SceneSpec,
    template_html: &str,
    opts: &RenderClipOptions,
) -> Result<(), MediaError> {
    let has_placeholders = placeholder_re()
        .map(|re| re.is_match(template_html))
        .unwrap_or(false);
    if !has_placeholders {
        return assert_valid_template(template_html);
    }
    let ctx = build_placeholder_context(
        spec,
        opts.assets_root.as_deref(),
        opts.composition_id.as_deref(),
        opts.width,
        opts.height,
    )?;
    assert_valid_template(&expand_placeholders(template_html, &ctx))
}

/// Validate, compose, render via `hyperframes` CLI, and verify a Mode B MP4 clip.
///
/// Deletes partial/corrupt MP4 files whenever rendering, timeout, or `ffprobe` validation fails.
pub fn render_clip(
    spec: &SceneSpec,
    template_html: &str,
    output_path: &Path,
    opts: &RenderClipOptions,
) -> Result<ModeBRenderResult, MediaError> {
    if opts.fps < 1 {
        return Err(MediaError::InvalidInput(format!(
            "fps must be >= 1, got {}",
            opts.fps
        )));
    }
    if !opts.timeout_s.is_finite() || opts.timeout_s <= 0.0 {
        return Err(MediaError::InvalidInput(format!(
            "timeout_s must be > 0, got {}",
            opts.timeout_s
        )));
    }

    validate_template_early(spec, template_html, opts)?;
    let composed_html = build_composition(
        spec,
        template_html,
        opts.assets_root.as_deref(),
        opts.composition_id.as_deref(),
        opts.width,
        opts.height,
    )?;
    assert_valid_template(&composed_html)?;
    let layers = extract_layers(&composed_html);
    let motion = motion_capability(&composed_html, Some(spec));

    let abs_output_path = if output_path.is_absolute() {
        strip_verbatim_prefix(output_path)
    } else {
        strip_verbatim_prefix(&std::env::current_dir()?.join(output_path))
    };
    if let Some(parent) = abs_output_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let stem = abs_output_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("scene");
    let comp_dir = if let Some(ref root) = opts.assets_root {
        std::fs::create_dir_all(root)?;
        strip_verbatim_prefix(&std::fs::canonicalize(root).unwrap_or_else(|_| root.clone()))
    } else {
        let fallback_parent = abs_output_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        strip_verbatim_prefix(
            &std::fs::canonicalize(fallback_parent)
                .unwrap_or_else(|_| fallback_parent.to_path_buf()),
        )
    };
    let comp_filename = format!("{stem}.composition.html");
    let comp_path = comp_dir.join(&comp_filename);
    std::fs::write(&comp_path, &composed_html)?;

    let hf_bin = match opts.hyperframes_bin {
        Some(ref explicit) => PathBuf::from(explicit),
        None => which_bin("hyperframes")?,
    };
    let mut cmd = Command::new(&hf_bin);
    cmd.current_dir(&comp_dir)
        .args(["render", "-c", &comp_filename])
        .arg("-o")
        .arg(&abs_output_path)
        .args([
            "-f",
            &opts.fps.to_string(),
            "-q",
            &opts.quality,
            "--format",
            "mp4",
        ]);
    if resolve_gpu_enabled(opts.use_gpu) {
        cmd.args(["--gpu", "--browser-gpu"]);
    }

    let out = match run_command_with_timeout(
        &mut cmd,
        "hyperframes render",
        Duration::from_secs_f64(opts.timeout_s),
    ) {
        Ok(o) => o,
        Err(err) => {
            let _ = std::fs::remove_file(&abs_output_path);
            return Err(err);
        }
    };
    if !out.status.success() {
        let _ = std::fs::remove_file(&abs_output_path);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let detail = if !stderr.trim().is_empty() {
            tail_str(&stderr, 1000)
        } else {
            tail_str(&stdout, 1000)
        };
        return Err(MediaError::ModeBRender(format!(
            "HyperFrames render exited with code {:?}: {detail}",
            out.status.code()
        )));
    }

    let actual_duration = match probe_video_mp4(&abs_output_path) {
        Ok(d) => d,
        Err(err) => {
            let _ = std::fs::remove_file(&abs_output_path);
            return Err(err);
        }
    };

    Ok(ModeBRenderResult {
        output_path: abs_output_path,
        composition_path: comp_path,
        duration_seconds: actual_duration,
        fps: opts.fps,
        warnings: motion.warnings.clone(),
        layers,
        motion,
    })
}

/// Quantize raw scene durations onto exact integer frames at `fps`, clamped to `1.0..=10.0s`.
pub fn quantize_batch_slots(durations: &[f64], fps: u32) -> Vec<BatchSlot> {
    let eff_fps = fps.max(1) as f64;
    let min_frames = fps.max(1) as u64;
    let mut cursor_frame = 0u64;
    let mut slots = Vec::with_capacity(durations.len());
    for &raw in durations {
        let clamped = if raw.is_finite() {
            raw.clamp(1.0, MAX_CLIP_DURATION_SECONDS)
        } else {
            5.0_f64.clamp(1.0, MAX_CLIP_DURATION_SECONDS)
        };
        let frames = (clamped * eff_fps).round().max(min_frames as f64) as u64;
        let start_seconds = cursor_frame as f64 / eff_fps;
        let duration_seconds = frames as f64 / eff_fps;
        slots.push(BatchSlot {
            start_frame: cursor_frame,
            frame_count: frames,
            start_seconds,
            duration_seconds,
        });
        cursor_frame += frames;
    }
    slots
}

/// Generate a nested HyperFrames chapter wrapper HTML mounting sub-compositions via `data-composition-src`.
pub fn build_chapter_composition(
    chapter_id: &str,
    slots: &[(String, String, f64, f64)],
    width: u32,
    height: u32,
    fps: u32,
) -> String {
    let total_dur: f64 = slots.iter().map(|(_, _, _, d)| *d).sum();
    let mut slot_html = String::new();
    for (comp_id, filename, start_s, dur_s) in slots {
        slot_html.push_str(&format!(
            "    <div class=\"chapter-slot\" data-composition-id=\"{}\" data-composition-src=\"./{}\" data-start=\"{start_s:.6}\" data-duration=\"{dur_s:.6}\"></div>\n",
            escape_html_attr(comp_id),
            escape_html_attr(filename),
        ));
    }
    format!(
        "<!DOCTYPE html>\n\
<html lang=\"en\">\n\
<head>\n\
  <meta charset=\"utf-8\">\n\
  <title>{title}</title>\n\
  <style>\n\
    * {{ box-sizing: border-box; margin: 0; padding: 0; }}\n\
    html, body {{ width: {width}px; height: {height}px; overflow: hidden; background: #000; }}\n\
    #chapter-root {{ position: relative; width: {width}px; height: {height}px; overflow: hidden; background: #000; }}\n\
    .chapter-slot {{ position: absolute; inset: 0; width: {width}px; height: {height}px; }}\n\
  </style>\n\
</head>\n\
<body>\n\
  <div id=\"chapter-root\" data-composition-id=\"{cid}\" data-width=\"{width}\" data-height=\"{height}\" data-fps=\"{fps}\" data-duration=\"{total_dur:.6}\">\n\
{slot_html}  </div>\n\
</body>\n\
</html>\n",
        title = escape_html_attr(chapter_id),
        cid = escape_html_attr(chapter_id),
    )
}

/// Slice one frame-accurate clip from a rendered chapter MP4 (`h264_nvenc` when GPU enabled, auto-fallback `libx264`).
pub fn slice_chapter_clip(
    chapter_mp4: &Path,
    start_seconds: f64,
    frame_count: u64,
    fps: u32,
    output_path: &Path,
    use_gpu: bool,
) -> Result<f64, MediaError> {
    let ffmpeg = which_bin("ffmpeg")?;
    let abs_out = if output_path.is_absolute() {
        strip_verbatim_prefix(output_path)
    } else {
        strip_verbatim_prefix(&std::env::current_dir()?.join(output_path))
    };
    if let Some(parent) = abs_out.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let coarse = (start_seconds - 2.0).max(0.0);
    let fine = (start_seconds - coarse).max(0.0);
    let run_slice = |nvenc: bool| -> Result<std::process::Output, MediaError> {
        let mut cmd = Command::new(&ffmpeg);
        cmd.args([
            "-y",
            "-v",
            "error",
            "-ss",
            &format!("{coarse:.6}"),
            "-i",
        ])
        .arg(chapter_mp4)
        .args([
            "-ss",
            &format!("{fine:.6}"),
            "-frames:v",
            &frame_count.to_string(),
            "-r",
            &fps.max(1).to_string(),
        ]);
        if nvenc {
            cmd.args([
                "-c:v",
                "h264_nvenc",
                "-preset",
                "p4",
                "-cq",
                "20",
            ]);
        } else {
            cmd.args([
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-crf",
                "18",
            ]);
        }
        cmd.args(["-pix_fmt", "yuv420p", "-an", "-movflags", "+faststart"])
            .arg(&abs_out);
        run_command_with_timeout(&mut cmd, "ffmpeg slice_chapter_clip", Duration::from_secs(180))
    };

    let out = if use_gpu {
        let first = run_slice(true)?;
        if first.status.success() {
            first
        } else {
            tracing::warn!(
                output = %abs_out.display(),
                "h264_nvenc slice failed; falling back to libx264"
            );
            run_slice(false)?
        }
    } else {
        run_slice(false)?
    };
    if !out.status.success() {
        let _ = std::fs::remove_file(&abs_out);
        let detail = tail_str(&String::from_utf8_lossy(&out.stderr), 600);
        return Err(MediaError::ModeBRender(format!(
            "Failed slicing chapter clip {}: {detail}",
            abs_out.display()
        )));
    }
    match probe_video_mp4(&abs_out) {
        Ok(dur) => Ok(dur),
        Err(err) => {
            let _ = std::fs::remove_file(&abs_out);
            Err(err)
        }
    }
}

/// Render scenes in chapter-batched nested HyperFrames compositions (with per-scene fallback on chapter failure).
pub fn render_clips_batched(
    items: &[BatchSceneInput],
    opts: &RenderClipOptions,
) -> Result<Vec<ModeBRenderResult>, MediaError> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    if opts.fps < 1 {
        return Err(MediaError::InvalidInput(format!(
            "fps must be >= 1, got {}",
            opts.fps
        )));
    }
    if !opts.timeout_s.is_finite() || opts.timeout_s <= 0.0 {
        return Err(MediaError::InvalidInput(format!(
            "timeout_s must be > 0, got {}",
            opts.timeout_s
        )));
    }

    let batch_size = resolve_batch_scenes();
    if items.len() == 1 || batch_size <= 1 {
        let mut results = Vec::with_capacity(items.len());
        for item in items {
            let mut single_opts = opts.clone();
            if item.composition_id.is_some() {
                single_opts.composition_id = item.composition_id.clone();
            }
            results.push(render_clip(
                &item.spec,
                &item.template_html,
                &item.output_path,
                &single_opts,
            )?);
        }
        return Ok(results);
    }

    let hf_bin = match opts.hyperframes_bin {
        Some(ref explicit) => PathBuf::from(explicit),
        None => which_bin("hyperframes")?,
    };
    let use_gpu = resolve_gpu_enabled(opts.use_gpu);
    let workers = resolve_hyperframes_workers();
    let width = opts.width.unwrap_or(DEFAULT_WIDTH);
    let height = opts.height.unwrap_or(DEFAULT_HEIGHT);
    let mut all_results = Vec::with_capacity(items.len());

    for (chunk_idx, chunk) in items.chunks(batch_size).enumerate() {
        let raw_durations: Vec<f64> = chunk.iter().map(|i| i.spec.duration_seconds).collect();
        let slots = quantize_batch_slots(&raw_durations, opts.fps);
        let first_abs_out = if chunk[0].output_path.is_absolute() {
            strip_verbatim_prefix(&chunk[0].output_path)
        } else {
            strip_verbatim_prefix(&std::env::current_dir()?.join(&chunk[0].output_path))
        };
        let out_parent = first_abs_out
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(out_parent)?;
        let comp_dir = if let Some(ref root) = opts.assets_root {
            std::fs::create_dir_all(root)?;
            strip_verbatim_prefix(&std::fs::canonicalize(root).unwrap_or_else(|_| root.clone()))
        } else {
            strip_verbatim_prefix(
                &std::fs::canonicalize(out_parent).unwrap_or_else(|_| out_parent.to_path_buf()),
            )
        };

        struct PreparedScene {
            abs_out: PathBuf,
            comp_path: PathBuf,
            layers: Vec<LayerInfo>,
            motion: MotionCapabilityReport,
            slot: BatchSlot,
        }
        let mut prepared = Vec::with_capacity(chunk.len());
        let mut slot_tuples = Vec::with_capacity(chunk.len());
        for (item, slot) in chunk.iter().zip(slots.into_iter()) {
            let mut spec_quantized = item.spec.clone();
            spec_quantized.duration_seconds = slot.duration_seconds;
            let eff_cid = item
                .composition_id
                .clone()
                .or_else(|| opts.composition_id.clone())
                .unwrap_or_else(|| format!("scene-{:03}", spec_quantized.scene_number));
            let mut scene_opts = opts.clone();
            scene_opts.composition_id = Some(eff_cid.clone());
            validate_template_early(&spec_quantized, &item.template_html, &scene_opts)?;
            let composed_html = build_composition(
                &spec_quantized,
                &item.template_html,
                opts.assets_root.as_deref(),
                Some(&eff_cid),
                opts.width,
                opts.height,
            )?;
            assert_valid_template(&composed_html)?;
            let layers = extract_layers(&composed_html);
            let motion = motion_capability(&composed_html, Some(&spec_quantized));
            let abs_out = if item.output_path.is_absolute() {
                strip_verbatim_prefix(&item.output_path)
            } else {
                strip_verbatim_prefix(&std::env::current_dir()?.join(&item.output_path))
            };
            let stem = abs_out
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("scene");
            let comp_filename = format!("{stem}.composition.html");
            let comp_path = comp_dir.join(&comp_filename);
            std::fs::write(&comp_path, &composed_html)?;
            slot_tuples.push((eff_cid, comp_filename, slot.start_seconds, slot.duration_seconds));
            prepared.push(PreparedScene {
                abs_out,
                comp_path,
                layers,
                motion,
                slot,
            });
        }

        let chapter_id = format!("chapter-{chunk_idx:03}");
        let chapter_filename = format!("{chapter_id}.composition.html");
        let chapter_html_path = comp_dir.join(&chapter_filename);
        let chapter_mp4_path = out_parent.join(format!("_{chapter_id}.mp4"));
        let chapter_html =
            build_chapter_composition(&chapter_id, &slot_tuples, width, height, opts.fps);
        std::fs::write(&chapter_html_path, chapter_html)?;

        let mut cmd = Command::new(&hf_bin);
        cmd.current_dir(&comp_dir)
            .args(["render", "-c", &chapter_filename])
            .arg("-o")
            .arg(&chapter_mp4_path)
            .args([
                "-f",
                &opts.fps.to_string(),
                "-q",
                &opts.quality,
                "--format",
                "mp4",
                "--workers",
                &workers.to_string(),
                "--keyframe-interval",
                "1",
            ]);
        if use_gpu {
            cmd.args(["--gpu", "--browser-gpu"]);
        }

        let scaled_timeout_s = (opts.timeout_s * chunk.len() as f64).clamp(300.0, 3600.0);
        let render_res = run_command_with_timeout(
            &mut cmd,
            "hyperframes chapter render",
            Duration::from_secs_f64(scaled_timeout_s),
        );
        let chapter_ok = match &render_res {
            Ok(out) if out.status.success() && chapter_mp4_path.is_file() => true,
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let stdout = String::from_utf8_lossy(&out.stdout);
                let detail = if !stderr.trim().is_empty() {
                    tail_str(&stderr, 600)
                } else {
                    tail_str(&stdout, 600)
                };
                tracing::warn!(
                    chapter = %chapter_id,
                    code = ?out.status.code(),
                    detail = %detail,
                    "Batched chapter render failed; falling back to per-scene render"
                );
                false
            }
            Err(err) => {
                tracing::warn!(
                    chapter = %chapter_id,
                    error = %err,
                    "Batched chapter render errored; falling back to per-scene render"
                );
                false
            }
        };

        if chapter_ok {
            let mut slice_failed = false;
            let mut chunk_results = Vec::with_capacity(prepared.len());
            for p in &prepared {
                match slice_chapter_clip(
                    &chapter_mp4_path,
                    p.slot.start_seconds,
                    p.slot.frame_count,
                    opts.fps,
                    &p.abs_out,
                    use_gpu,
                ) {
                    Ok(actual_dur) => chunk_results.push(ModeBRenderResult {
                        output_path: p.abs_out.clone(),
                        composition_path: p.comp_path.clone(),
                        duration_seconds: actual_dur,
                        fps: opts.fps,
                        warnings: p.motion.warnings.clone(),
                        layers: p.layers.clone(),
                        motion: p.motion.clone(),
                    }),
                    Err(err) => {
                        tracing::warn!(
                            chapter = %chapter_id,
                            clip = %p.abs_out.display(),
                            error = %err,
                            "Chapter clip slice failed; falling back to per-scene render"
                        );
                        slice_failed = true;
                        break;
                    }
                }
            }
            let _ = std::fs::remove_file(&chapter_mp4_path);
            let _ = std::fs::remove_file(&chapter_html_path);
            if !slice_failed {
                all_results.extend(chunk_results);
                continue;
            }
        } else {
            let _ = std::fs::remove_file(&chapter_mp4_path);
            let _ = std::fs::remove_file(&chapter_html_path);
        }

        // Resilience fallback: render each scene in this chunk individually.
        for item in chunk {
            let mut single_opts = opts.clone();
            if item.composition_id.is_some() {
                single_opts.composition_id = item.composition_id.clone();
            }
            all_results.push(render_clip(
                &item.spec,
                &item.template_html,
                &item.output_path,
                &single_opts,
            )?);
        }
    }
    Ok(all_results)
}

// ---------------------------------------------------------------------------
// Dynamic Novel Action Template Synthesis & Generic Spec Builder (D-128)
// ---------------------------------------------------------------------------

/// Inspect a Mode B template and classify its asset vs variable placeholders.
pub fn extract_template_placeholders(template_html: &str) -> TemplatePlaceholders {
    let mut assets = BTreeSet::new();
    let mut variables = BTreeSet::new();
    if let Some(re) = placeholder_re() {
        for caps in re.captures_iter(template_html) {
            let token = &caps[1];
            if BUILTIN_PLACEHOLDERS.contains(&token) {
                continue;
            }
            if let Some(rest) = token.strip_prefix("assets.") {
                assets.insert(rest.to_string());
            } else if let Some(rest) = token.strip_prefix("asset:") {
                assets.insert(rest.to_string());
            } else if let Some(rest) = token.strip_prefix("variables.") {
                variables.insert(rest.to_string());
            } else if let Some(rest) = token.strip_prefix("var:") {
                variables.insert(rest.to_string());
            } else {
                variables.insert(token.to_string());
            }
        }
    }
    TemplatePlaceholders {
        assets: assets.into_iter().collect(),
        variables: variables.into_iter().collect(),
    }
}

/// Validate an agent-authored novel action HTML template and save it to `templates_dir`.
pub fn register_novel_action_template(
    slug: &str,
    html_source: &str,
    templates_dir: &Path,
    overwrite: bool,
) -> Result<PathBuf, MediaError> {
    let lower = slug.trim().to_ascii_lowercase();
    let raw_slug = match slug_re() {
        Some(re) => re.replace_all(&lower, "_").into_owned(),
        None => lower,
    };
    let trimmed = raw_slug.trim_matches('_');
    let clean_slug = trimmed.strip_prefix("action_").unwrap_or(trimmed);
    if clean_slug.is_empty() {
        return Err(MediaError::InvalidInput(
            "Novel action template slug must contain alphanumeric characters".to_string(),
        ));
    }

    // Validate contract with dummy placeholder substitution before writing a single byte.
    let placeholders = extract_template_placeholders(html_source);
    let mut dummy = SceneSpec::new(1, 5.0, format!("action_{clean_slug}.html"))?;
    for k in &placeholders.assets {
        dummy.assets.insert(k.clone(), format!("{k}.png"));
    }
    for k in &placeholders.variables {
        dummy.variables.insert(k.clone(), Value::from("0"));
    }
    let ctx = build_placeholder_context(&dummy, None, None, None, None)?;
    assert_valid_template(&expand_placeholders(html_source, &ctx))?;

    std::fs::create_dir_all(templates_dir)?;
    let target = templates_dir.join(format!("action_{clean_slug}.html"));
    if target.exists() && !overwrite {
        return Err(MediaError::TemplateAlreadyExists(target));
    }
    std::fs::write(&target, html_source)?;
    Ok(target)
}

/// Build a validated `SceneSpec` generically for any Mode B template (built-in or novel action).
pub fn build_dynamic_scene_spec(
    scene: &Value,
    duration_seconds: f64,
    templates_dir: &Path,
) -> Result<SceneSpec, MediaError> {
    let map = scene
        .as_object()
        .ok_or_else(|| MediaError::InvalidInput("scene must be a JSON object".to_string()))?;
    let template_name = map
        .get("template")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if template_name.is_empty() {
        return Err(MediaError::InvalidInput(
            "Scene requires a 'template' name".to_string(),
        ));
    }
    let tpl_html = resolve_template(template_name, templates_dir)?;
    let req = extract_template_placeholders(&tpl_html);

    let mut assets = BTreeMap::new();
    if let Some(obj) = map.get("assets").and_then(Value::as_object) {
        for (k, v) in obj {
            if !v.is_null() {
                let s = match v {
                    Value::String(st) => st.clone(),
                    other => other.to_string(),
                };
                assets.insert(k.clone(), s);
            }
        }
    }
    if !assets.contains_key("background") {
        if let Some(bg) = map.get("bg").and_then(Value::as_str) {
            if !bg.trim().is_empty() {
                assets.insert("background".to_string(), bg.to_string());
            }
        }
    }
    let mut variables = Map::new();
    if let Some(obj) = map.get("variables").and_then(Value::as_object) {
        for (k, v) in obj {
            if !v.is_null() {
                variables.insert(k.clone(), v.clone());
            }
        }
    }

    let missing_assets: Vec<&str> = req
        .assets
        .iter()
        .filter(|k| !assets.contains_key(k.as_str()))
        .map(String::as_str)
        .collect();
    if !missing_assets.is_empty() {
        return Err(MediaError::InvalidInput(format!(
            "Scene {:?} missing required asset(s) for {template_name}: {missing_assets:?}",
            map.get("scene_number")
        )));
    }
    let missing_vars: Vec<&str> = req
        .variables
        .iter()
        .filter(|k| !variables.contains_key(k.as_str()) && !assets.contains_key(k.as_str()))
        .map(String::as_str)
        .collect();
    if !missing_vars.is_empty() {
        return Err(MediaError::InvalidInput(format!(
            "Scene {:?} missing required variable(s) for {template_name}: {missing_vars:?}",
            map.get("scene_number")
        )));
    }

    let scene_number = map
        .get("scene_number")
        .or_else(|| map.get("number"))
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .max(1) as u32;
    let clamped = clamp_clip_duration(duration_seconds.max(1.0))?;

    Ok(SceneSpec {
        scene_number,
        duration_seconds: clamped,
        template: template_name.to_string(),
        variables,
        assets,
        raw: map.clone(),
    })
}
