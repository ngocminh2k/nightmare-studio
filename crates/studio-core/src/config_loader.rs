//! Config-as-data loader for the platform layer (D-96, PLATFORM_ARCHITECTURE §3).
//!
//! Mirrors `app/platform/config_loader.py` and validates all YAML files under `config/`.
//! Everything that used to be a content keyword list, threshold, or provider branch
//! lives in `config/*.yaml`. This module reads, interpolates, validates, and caches
//! that data with hot-reload on `(relative_path, mtime_ns, size)` and resolved env vars.

use chrono::{NaiveDate, NaiveDateTime};
use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};
use serde_yaml::Value as YamlValue;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;
use thiserror::Error;

pub const CONFIG_DIR_ENV: &str = "NIGHTMARE_CONFIG_DIR";
pub const ALLOW_SYNTHETIC_ENV: &str = "NIGHTMARE_ALLOW_SYNTHETIC_MEDIA";
pub const MASK: &str = "***";

pub const ADAPTER_KINDS: [&str; 5] = [
    "openai_compatible",
    "http_json",
    "command",
    "gemini",
    "router_text",
];
pub const SEVERITIES: [&str; 3] = ["block", "warn", "log"];
pub const SCOPES: [&str; 3] = ["global", "project", "episode"];

pub const TOKEN_OPS: [&str; 3] = ["contains_any", "contains_none", "missing_any_token"];
pub const REGEX_OPS: [&str; 2] = ["regex", "regex_not"];
pub const LENGTH_OPS: [&str; 5] = [
    "min_chars",
    "max_chars",
    "min_chars_exceeded",
    "min_words",
    "max_words",
];
pub const NUMERIC_OPS: [&str; 4] = ["numeric_gte", "numeric_lte", "numeric_lt", "numeric_gt"];
pub const FILE_OPS: [&str; 2] = ["file_exists", "file_min_bytes"];
pub const RULE_OPS: [&str; 17] = [
    "contains_any",
    "contains_none",
    "missing_any_token",
    "regex",
    "regex_not",
    "min_chars",
    "max_chars",
    "min_chars_exceeded",
    "min_words",
    "max_words",
    "numeric_gte",
    "numeric_lte",
    "numeric_lt",
    "numeric_gt",
    "file_exists",
    "file_min_bytes",
    "enum_allowed",
];
pub const COMBINATORS: [&str; 3] = ["all_of", "any_of", "not_"];

/// Provider ids that synthesise fake media. Never allowed as primary/fallback
/// unless `NIGHTMARE_ALLOW_SYNTHETIC_MEDIA=1` (D-102, AGENTS §4.1).
pub const SYNTHETIC_PROVIDER_IDS: [&str; 4] = ["deterministic", "mock", "silence", "pink_noise"];

const LEAF_KEYS: [&str; 7] = [
    "op",
    "field",
    "value",
    "tokens",
    "pattern",
    "allowed",
    "case_sensitive",
];

const MAPPING_PROVIDER_KEYS: [&str; 7] = [
    "limits",
    "cost",
    "cooldown",
    "health",
    "request",
    "response",
    "extra_body",
];

const RULE_REQUIRED_KEYS: [&str; 6] = ["id", "stage", "severity", "when", "rationale", "message"];

const URL_SECRET_PARAMS: [&str; 8] = [
    "key",
    "api_key",
    "apikey",
    "access_token",
    "token",
    "auth",
    "secret",
    "password",
];

/// Raised when `config/` is missing, malformed, or references something unknown.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
#[error("{0}")]
pub struct ConfigError(pub String);

impl ConfigError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

fn env_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\$\{([A-Z][A-Z0-9_]*)(?::-([^}]*))?\}")
            .unwrap_or_else(|e| panic!("invalid static env regex: {e}"))
    })
}

fn secret_key_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(token|secret|password|passwd|api[_-]?key|apikey|auth|credential|bearer|private[_-]?key)",
        )
        .unwrap_or_else(|e| panic!("invalid static secret key regex: {e}"))
    })
}

fn expiry_date_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\d{4}-\d{2}-\d{2}$")
            .unwrap_or_else(|e| panic!("invalid static date regex: {e}"))
    })
}

fn word_token_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[a-z0-9']+").unwrap_or_else(|e| panic!("invalid static word regex: {e}"))
    })
}

fn alpha_word_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[a-z]+").unwrap_or_else(|e| panic!("invalid static alpha regex: {e}"))
    })
}

/// True when `token` occurs in `text` as a whole token (case-insensitive),
/// equivalent to Python `(?<![0-9A-Za-z]){re.escape(token)}(?![0-9A-Za-z])`.
pub fn contains_whole_token(text: &str, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let hay = text.to_lowercase();
    let needle = token.to_lowercase();
    let mut offset = 0usize;
    while offset <= hay.len() {
        let Some(rel) = hay[offset..].find(&needle) else {
            return false;
        };
        let start = offset + rel;
        let end = start + needle.len();
        let left_ok = hay[..start]
            .chars()
            .next_back()
            .map(|c| !c.is_ascii_alphanumeric())
            .unwrap_or(true);
        let right_ok = hay[end..]
            .chars()
            .next()
            .map(|c| !c.is_ascii_alphanumeric())
            .unwrap_or(true);
        if left_ok && right_ok {
            return true;
        }
        let step = hay[start..].chars().next().map(char::len_utf8).unwrap_or(1);
        offset = start + step;
    }
    false
}

// ---------------------------------------------------------------------------
// Secret masking & URL credential stripping
// ---------------------------------------------------------------------------

/// Return true when a config key name denotes a credential.
pub fn is_secret_key(key: &str) -> bool {
    secret_key_pattern().is_match(key)
}

/// Recursively replace non-empty credential values with `***`.
pub fn mask_secrets(value: &JsonValue) -> JsonValue {
    match value {
        JsonValue::Object(map) => {
            let mut out = JsonMap::with_capacity(map.len());
            for (k, v) in map {
                let is_empty = matches!(v, JsonValue::Null)
                    || matches!(v, JsonValue::String(s) if s.is_empty());
                if is_secret_key(k) && !is_empty {
                    out.insert(k.clone(), JsonValue::String(MASK.to_string()));
                } else {
                    out.insert(k.clone(), mask_secrets(v));
                }
            }
            JsonValue::Object(out)
        }
        JsonValue::Array(items) => JsonValue::Array(items.iter().map(mask_secrets).collect()),
        other => other.clone(),
    }
}

/// Strip sensitive query parameters (`key`, `api_key`, `access_token`, `token`, ...)
/// and optional `user:pass@` userinfo from a URL before logging or returning errors.
pub fn strip_url_credentials(raw_url: &str) -> String {
    let (without_fragment, fragment) = match raw_url.split_once('#') {
        Some((base, frag)) => (base, Some(frag)),
        None => (raw_url, None),
    };
    let (base, query) = match without_fragment.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (without_fragment, None),
    };

    let cleaned_base = if let Some(scheme_idx) = base.find("://") {
        let scheme_end = scheme_idx + 3;
        let rest = &base[scheme_end..];
        let authority_end = rest.find('/').unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        if let Some(at_idx) = authority.rfind('@') {
            format!(
                "{}{}{}",
                &base[..scheme_end],
                &authority[at_idx + 1..],
                &rest[authority_end..]
            )
        } else {
            base.to_string()
        }
    } else {
        base.to_string()
    };

    let mut result = cleaned_base;
    if let Some(q) = query {
        let kept: Vec<&str> = q
            .split('&')
            .filter(|part| {
                if part.is_empty() {
                    return false;
                }
                let param_name = part.split_once('=').map(|(k, _)| k).unwrap_or(part);
                let lower = param_name.to_ascii_lowercase();
                !URL_SECRET_PARAMS.contains(&lower.as_str())
            })
            .collect();
        if !kept.is_empty() {
            result.push('?');
            result.push_str(&kept.join("&"));
        }
    }
    if let Some(frag) = fragment {
        result.push('#');
        result.push_str(frag);
    }
    result
}

// ---------------------------------------------------------------------------
// Loaded config data structures
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneRange {
    pub min: usize,
    pub max: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrategicConfig {
    pub target_duration_minutes: f64,
    pub scenes_per_episode: SceneRange,
    pub raw: JsonValue,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResourceSpec {
    pub name: String,
    pub concurrency: usize,
    pub reason: String,
    pub cooldown_s: Option<f64>,
    pub batch_size: Option<usize>,
    pub shared_lease_with: Vec<String>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderSpec {
    pub id: String,
    pub kind: String,
    pub capabilities: Vec<String>,
    pub limits: JsonValue,
    pub cost: JsonValue,
    pub cooldown: JsonValue,
    pub health: JsonValue,
    pub request: JsonValue,
    pub response: JsonValue,
    pub extra_body: JsonValue,
    pub argv: Vec<String>,
    pub settings: JsonValue,
}

impl fmt::Debug for ProviderSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderSpec")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("capabilities", &self.capabilities)
            .field("limits", &self.limits)
            .finish()
    }
}

impl ProviderSpec {
    pub fn setting(&self, key: &str) -> Option<&JsonValue> {
        self.settings.as_object().and_then(|m| m.get(key))
    }

    pub fn base_url(&self) -> Option<&str> {
        self.setting("base_url").and_then(JsonValue::as_str)
    }

    pub fn path(&self) -> Option<&str> {
        self.setting("path")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
    }

    pub fn masked_settings(&self) -> JsonValue {
        mask_secrets(&self.settings)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityRoute {
    pub primary: String,
    pub fallback: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleSpec {
    pub id: String,
    pub stage: Vec<String>,
    pub severity: String,
    pub rationale: String,
    pub message: String,
    pub when: JsonValue,
    pub scope: String,
    pub enabled: bool,
    pub expires_at: Option<String>,
    pub source: String,
}

impl RuleSpec {
    pub fn applies_to(&self, stage: &str) -> bool {
        self.stage.iter().any(|s| s == stage)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeatKeyword {
    pub priority: i64,
    pub keyword: String,
    pub beat: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeatKeywordsConfig {
    #[serde(rename = "match")]
    pub match_mode: String,
    pub keywords: Vec<BeatKeyword>,
    pub default_beat: String,
    pub allowed_beats: Vec<String>,
    pub beat_tag_pattern: Option<String>,
    pub hyphen_to_space: bool,
    pub source: String,
}

impl BeatKeywordsConfig {
    fn normalize(&self, text: &str) -> String {
        let lower = text.to_lowercase();
        if self.hyphen_to_space {
            lower.replace('-', " ")
        } else {
            lower
        }
    }

    pub fn matched_keyword(&self, text: &str) -> Option<&BeatKeyword> {
        let normalized = self.normalize(text);
        let tokens: BTreeSet<&str> = if self.match_mode == "word" {
            word_token_pattern()
                .find_iter(&normalized)
                .map(|m| m.as_str())
                .collect()
        } else {
            BTreeSet::new()
        };
        for kw in &self.keywords {
            if self.match_mode == "word" {
                if tokens.contains(kw.keyword.as_str()) {
                    return Some(kw);
                }
            } else if normalized.contains(&kw.keyword) {
                return Some(kw);
            }
        }
        None
    }

    pub fn tagged_beat(&self, visual: &str) -> Option<String> {
        let pat = self.beat_tag_pattern.as_deref()?;
        if visual.is_empty() {
            return None;
        }
        let re = Regex::new(&format!("(?i){pat}")).ok()?;
        let caps = re.captures(visual)?;
        let candidate = caps.get(1)?.as_str().to_lowercase();
        if self.allowed_beats.iter().any(|b| b == &candidate) {
            Some(candidate)
        } else {
            None
        }
    }

    pub fn find_beat(&self, text: &str, visual: &str) -> String {
        if let Some(tagged) = self.tagged_beat(visual) {
            return tagged;
        }
        self.matched_keyword(text)
            .map(|k| k.beat.clone())
            .unwrap_or_else(|| self.default_beat.clone())
    }
}

/// Declaration-ordered decision entry for `pacing_keywords.yaml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionEntry {
    pub category: String,
    pub value: JsonValue,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PacingDecision {
    Table(Vec<DecisionEntry>),
    Scalar(JsonValue),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PacingKeywordsConfig {
    #[serde(rename = "match")]
    pub match_mode: String,
    pub categories: BTreeMap<String, Vec<String>>,
    /// Preserves YAML declaration order so first-matching category wins.
    pub decisions: BTreeMap<String, PacingDecision>,
    pub source: String,
}

impl PacingKeywordsConfig {
    pub fn tokens(&self, text: &str) -> BTreeSet<String> {
        let lower = text.to_lowercase();
        alpha_word_pattern()
            .find_iter(&lower)
            .map(|m| m.as_str().to_string())
            .collect()
    }

    pub fn has_word(&self, text: &str, category: &str) -> Result<bool, ConfigError> {
        let Some(keywords) = self.categories.get(category) else {
            let declared: Vec<&str> = self.categories.keys().map(String::as_str).collect();
            return Err(ConfigError::new(format!(
                "Unknown pacing category '{category}'; declared categories: {declared:?}"
            )));
        };
        let tokens = self.tokens(text);
        Ok(keywords.iter().any(|k| tokens.contains(k.as_str())))
    }

    pub fn categories_for(&self, text: &str) -> Vec<String> {
        let tokens = self.tokens(text);
        self.categories
            .iter()
            .filter(|(_, kws)| kws.iter().any(|k| tokens.contains(k.as_str())))
            .map(|(name, _)| name.clone())
            .collect()
    }

    pub fn decide(&self, question: &str, text: &str) -> Result<JsonValue, ConfigError> {
        let Some(decision) = self.decisions.get(question) else {
            let declared: Vec<&str> = self.decisions.keys().map(String::as_str).collect();
            return Err(ConfigError::new(format!(
                "Pacing question '{question}' is not declared in the config; declared questions: {declared:?}"
            )));
        };
        match decision {
            PacingDecision::Scalar(v) => Ok(v.clone()),
            PacingDecision::Table(entries) => {
                let mut default_val = JsonValue::Null;
                for entry in entries {
                    if entry.category == "default" {
                        default_val = entry.value.clone();
                        continue;
                    }
                    if self.has_word(text, &entry.category)? {
                        return Ok(entry.value.clone());
                    }
                }
                Ok(default_val)
            }
        }
    }

    pub fn scalar_decision(&self, question: &str) -> Option<&JsonValue> {
        match self.decisions.get(question)? {
            PacingDecision::Scalar(v) => Some(v),
            PacingDecision::Table(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeatLightingConfig {
    pub beats: BTreeMap<String, (String, String)>,
    pub default_beat: String,
    pub source: String,
}

impl Default for BeatLightingConfig {
    fn default() -> Self {
        Self {
            beats: BTreeMap::new(),
            default_beat: "default".to_string(),
            source: String::new(),
        }
    }
}

impl BeatLightingConfig {
    pub fn for_beat(&self, beat: &str) -> (&str, &str) {
        if let Some((l, p)) = self.beats.get(beat) {
            (l.as_str(), p.as_str())
        } else if let Some((l, p)) = self.beats.get(&self.default_beat) {
            (l.as_str(), p.as_str())
        } else {
            ("", "")
        }
    }

    pub fn get(&self, beat: &str) -> Option<(&str, &str)> {
        self.beats.get(beat).map(|(l, p)| (l.as_str(), p.as_str()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharacterIdentityConfig {
    pub name_tokens: Vec<String>,
    pub name_pattern: String,
    pub name_replacement: String,
    pub reference_tokens: Vec<String>,
    pub costume_tokens: Vec<String>,
    pub reference_clause: String,
    pub costume_clause: String,
    pub environment_signals: Vec<String>,
    pub subject_signals: Vec<String>,
    pub detail_attribution_tokens: Vec<String>,
    pub source: String,
}

impl Default for CharacterIdentityConfig {
    fn default() -> Self {
        Self {
            name_tokens: Vec::new(),
            name_pattern: String::new(),
            name_replacement: "the figure".to_string(),
            reference_tokens: Vec::new(),
            costume_tokens: Vec::new(),
            reference_clause: ", matching reference image character identity".to_string(),
            costume_clause: String::new(),
            environment_signals: Vec::new(),
            subject_signals: Vec::new(),
            detail_attribution_tokens: Vec::new(),
            source: String::new(),
        }
    }
}

impl CharacterIdentityConfig {
    /// Whole-token match so `"victorian"` never matches `"victor"`.
    pub fn mentions_character(&self, text: &str) -> bool {
        let lowered = text.to_lowercase();
        self.name_tokens
            .iter()
            .any(|token| contains_whole_token(&lowered, token))
    }

    pub fn has_reference(&self, text: &str) -> bool {
        let lowered = text.to_lowercase();
        self.reference_tokens
            .iter()
            .any(|token| lowered.contains(&token.to_lowercase()))
    }

    /// Whole-token match so `"wearing"` / `"ringing"` never match `"ring"`.
    pub fn has_costume(&self, text: &str) -> bool {
        let lowered = text.to_lowercase();
        self.costume_tokens
            .iter()
            .any(|token| contains_whole_token(&lowered, token))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageRulesConfig {
    pub image_rules: String,
    pub style_lock: String,
    pub character_spec: String,
    pub background_prompt_guide: String,
    pub character_prompt_guide: String,
    pub prompt_output_format: String,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualityRubricConfig {
    pub strong_hook_pattern: String,
    pub abstract_openers_pattern: String,
    pub tension_beats: Vec<String>,
    pub long_scene_beats: Vec<String>,
    pub style_lock_marker: String,
    pub subject_markers: Vec<String>,
    pub source: String,
}

impl Default for QualityRubricConfig {
    fn default() -> Self {
        Self {
            strong_hook_pattern: String::new(),
            abstract_openers_pattern: String::new(),
            tension_beats: Vec::new(),
            long_scene_beats: Vec::new(),
            style_lock_marker: "STYLE LOCK".to_string(),
            subject_markers: Vec::new(),
            source: String::new(),
        }
    }
}

impl QualityRubricConfig {
    pub fn strong_hook(&self, text: &str) -> bool {
        if self.strong_hook_pattern.is_empty() {
            return false;
        }
        Regex::new(&format!("(?i){}", self.strong_hook_pattern))
            .map(|re| re.is_match(text))
            .unwrap_or(false)
    }

    pub fn abstract_opener(&self, text: &str) -> bool {
        if self.abstract_openers_pattern.is_empty() {
            return false;
        }
        Regex::new(&format!("(?i){}", self.abstract_openers_pattern))
            .map(|re| re.is_match(text))
            .unwrap_or(false)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StudioConfig {
    pub root: PathBuf,
    pub strategic: StrategicConfig,
    pub resources: BTreeMap<String, ResourceSpec>,
    pub providers: BTreeMap<String, ProviderSpec>,
    pub capabilities: BTreeMap<String, CapabilityRoute>,
    pub media_modes: BTreeMap<String, JsonValue>,
    pub rules: Vec<RuleSpec>,
    pub beat_keywords: BeatKeywordsConfig,
    pub pacing_keywords: PacingKeywordsConfig,
    pub beat_lighting: BeatLightingConfig,
    pub character_identity: CharacterIdentityConfig,
    pub quality_rubric: QualityRubricConfig,
    pub image_rules: ImageRulesConfig,
    pub tts: JsonValue,
    pub acting_direction: JsonValue,
    pub channel_manager: JsonValue,
    pub mode_c: JsonValue,
    pub narrator_victor_kane: JsonValue,
    pub story_voice_markup: JsonValue,
    pub warnings: Vec<String>,
}

impl StudioConfig {
    pub fn provider(&self, provider_id: &str) -> Result<&ProviderSpec, ConfigError> {
        self.providers.get(provider_id).ok_or_else(|| {
            let available: Vec<&str> = self.providers.keys().map(String::as_str).collect();
            ConfigError::new(format!(
                "{}: provider '{provider_id}' chưa được khai báo. Cách sửa: thêm block `providers.{provider_id}` hoặc dùng một trong: {available:?}.",
                self.root.join("providers.yaml").display()
            ))
        })
    }

    pub fn provider_for(&self, capability: &str) -> Result<&ProviderSpec, ConfigError> {
        let route = self.capabilities.get(capability).ok_or_else(|| {
            let available: Vec<&str> = self.capabilities.keys().map(String::as_str).collect();
            ConfigError::new(format!(
                "{}: capability '{capability}' chưa được khai báo. Cách sửa: thêm mục `capabilities.{capability}` với `primary` + `fallback: []` (hoặc một trong: {available:?}).",
                self.root.join("providers.yaml").display()
            ))
        })?;
        self.provider(&route.primary)
    }

    pub fn resource(&self, name: &str) -> Result<&ResourceSpec, ConfigError> {
        self.resources.get(name).ok_or_else(|| {
            let available: Vec<&str> = self.resources.keys().map(String::as_str).collect();
            ConfigError::new(format!(
                "{}: resource '{name}' chưa được khai báo. Cách sửa: thêm mục `resources.{name}` hoặc dùng một trong: {available:?}.",
                self.root.join("resources.yaml").display()
            ))
        })
    }
}

// ---------------------------------------------------------------------------
// Load context & YAML -> JSON conversion with interpolation
// ---------------------------------------------------------------------------

struct LoadContext {
    root: PathBuf,
    warnings: Vec<String>,
    env_used: BTreeMap<String, Option<String>>,
}

impl LoadContext {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            warnings: Vec::new(),
            env_used: BTreeMap::new(),
        }
    }

    fn rel(&self, path: &Path) -> String {
        let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        resolved
            .strip_prefix(&self.root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| path.to_string_lossy().to_string())
    }

    fn warn(&mut self, msg: String) {
        self.warnings.push(msg);
    }

    fn error(&self, path: &Path, key_path: &str, problem: &str, fix: &str) -> ConfigError {
        ConfigError::new(format!(
            "{}: `{key_path}` {problem}. Cách sửa: {fix}",
            self.rel(path)
        ))
    }

    fn require_file(&self, name: &str) -> Result<PathBuf, ConfigError> {
        let path = self.root.join(name);
        if !path.is_file() {
            return Err(ConfigError::new(format!(
                "{name}: không tìm thấy file cấu hình bắt buộc (đang tìm ở {}). Cách sửa: tạo {name} trong {} hoặc trỏ biến môi trường {CONFIG_DIR_ENV} vào thư mục config đúng.",
                path.display(),
                self.root.display()
            )));
        }
        Ok(path)
    }

    fn load_yaml_raw(&mut self, path: &Path) -> Result<YamlValue, ConfigError> {
        let text = fs::read_to_string(path).map_err(|e| {
            ConfigError::new(format!(
                "{}: không đọc được file ({e}). Cách sửa: kiểm tra quyền đọc file.",
                self.rel(path)
            ))
        })?;
        let raw: YamlValue = serde_yaml::from_str(&text).map_err(|e| {
            ConfigError::new(format!(
                "{}: YAML không hợp lệ ({e}). Cách sửa: sửa cú pháp YAML của file này (thường là thụt lề hoặc dấu ':' thiếu).",
                self.rel(path)
            ))
        })?;
        if raw.is_null() {
            return Err(ConfigError::new(format!(
                "{}: file rỗng. Cách sửa: thêm `version: 1` và nội dung cấu hình bắt buộc.",
                self.rel(path)
            )));
        }
        if !raw.is_mapping() {
            return Err(ConfigError::new(format!(
                "{}: nội dung gốc phải là mapping YAML (key: value). Cách sửa: bọc nội dung trong các khoá có tên, ví dụ `version: 1`.",
                self.rel(path)
            )));
        }
        Ok(self.interpolate_yaml(raw, path, ""))
    }

    fn load_yaml_json(&mut self, path: &Path) -> Result<JsonValue, ConfigError> {
        let yaml = self.load_yaml_raw(path)?;
        Ok(yaml_to_json(&yaml))
    }

    fn load_optional_prompt_yaml(&mut self, filename: &str) -> Result<JsonValue, ConfigError> {
        let path = self.root.join("prompt").join(filename);
        if !path.is_file() {
            return Ok(JsonValue::Object(JsonMap::new()));
        }
        self.load_yaml_json(&path)
    }

    fn interpolate_yaml(&mut self, val: YamlValue, path: &Path, key_path: &str) -> YamlValue {
        match val {
            YamlValue::String(s) => YamlValue::String(self.interpolate_text(&s, path, key_path)),
            YamlValue::Mapping(map) => {
                let mut out = serde_yaml::Mapping::with_capacity(map.len());
                for (k, v) in map {
                    let ks = yaml_key_to_string(&k);
                    let child_path = if key_path.is_empty() {
                        ks.clone()
                    } else {
                        format!("{key_path}.{ks}")
                    };
                    let interpolated = self.interpolate_yaml(v, path, &child_path);
                    out.insert(k, interpolated);
                }
                YamlValue::Mapping(out)
            }
            YamlValue::Sequence(items) => {
                let mut out = Vec::with_capacity(items.len());
                for (idx, item) in items.into_iter().enumerate() {
                    let child_path = format!("{key_path}[{idx}]");
                    out.push(self.interpolate_yaml(item, path, &child_path));
                }
                YamlValue::Sequence(out)
            }
            other => other,
        }
    }

    fn interpolate_text(&mut self, text: &str, path: &Path, key_path: &str) -> String {
        if !text.contains("${") {
            return text.to_string();
        }
        let rel = self.rel(path);
        let mut local_warnings: Vec<String> = Vec::new();
        let mut local_env: Vec<(String, Option<String>)> = Vec::new();

        let replaced = env_pattern().replace_all(text, |caps: &Captures<'_>| {
            let name = &caps[1];
            let default = caps.get(2).map(|m| m.as_str());
            let env_val = env::var(name).ok();
            local_env.push((name.to_string(), env_val.clone()));
            if let Some(v) = env_val {
                if !v.is_empty() {
                    return v;
                }
            }
            if let Some(d) = default {
                return d.to_string();
            }
            local_warnings.push(format!(
                "{rel}: `{key_path}` tham chiếu ${{{name}}} nhưng biến môi trường chưa đặt ⇒ thay bằng chuỗi rỗng. Cách sửa: thêm {name} vào .env hoặc dùng ${{{name}:-giá-trị-mặc-định}}."
            ));
            String::new()
        });

        for (k, v) in local_env {
            self.env_used.insert(k, v);
        }
        for w in local_warnings {
            self.warn(w);
        }
        replaced.into_owned()
    }
}

fn yaml_key_to_string(key: &YamlValue) -> String {
    match key {
        YamlValue::String(s) => s.clone(),
        YamlValue::Number(n) => n.to_string(),
        YamlValue::Bool(b) => b.to_string(),
        YamlValue::Null => "null".to_string(),
        other => format!("{other:?}"),
    }
}

pub fn yaml_to_json(val: &YamlValue) -> JsonValue {
    match val {
        YamlValue::Null => JsonValue::Null,
        YamlValue::Bool(b) => JsonValue::Bool(*b),
        YamlValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                JsonValue::Number(i.into())
            } else if let Some(u) = n.as_u64() {
                JsonValue::Number(u.into())
            } else if let Some(f) = n.as_f64() {
                serde_json::Number::from_f64(f)
                    .map(JsonValue::Number)
                    .unwrap_or(JsonValue::Null)
            } else {
                JsonValue::Null
            }
        }
        YamlValue::String(s) => JsonValue::String(s.clone()),
        YamlValue::Sequence(items) => JsonValue::Array(items.iter().map(yaml_to_json).collect()),
        YamlValue::Mapping(map) => {
            let mut out = JsonMap::with_capacity(map.len());
            for (k, v) in map {
                out.insert(yaml_key_to_string(k), yaml_to_json(v));
            }
            JsonValue::Object(out)
        }
        YamlValue::Tagged(tagged) => yaml_to_json(&tagged.value),
    }
}

// ---------------------------------------------------------------------------
// Small validators
// ---------------------------------------------------------------------------

fn as_object<'a>(
    ctx: &LoadContext,
    path: &Path,
    key_path: &str,
    raw: Option<&'a JsonValue>,
) -> Result<&'a JsonMap<String, JsonValue>, ConfigError> {
    match raw {
        Some(JsonValue::Object(m)) => Ok(m),
        Some(other) => Err(ctx.error(
            path,
            key_path,
            &format!(
                "phải là mapping (key: value) nhưng đang là {}",
                json_type_name(other)
            ),
            "sửa thành các dòng `ten_khoa: gia_tri`.",
        )),
        None => Err(ctx.error(
            path,
            key_path,
            "phải là mapping (key: value) nhưng đang là null",
            "sửa thành các dòng `ten_khoa: gia_tri`.",
        )),
    }
}

fn json_type_name(v: &JsonValue) -> &'static str {
    match v {
        JsonValue::Null => "null",
        JsonValue::Bool(_) => "bool",
        JsonValue::Number(_) => "number",
        JsonValue::String(_) => "string",
        JsonValue::Array(_) => "list",
        JsonValue::Object(_) => "dict",
    }
}

fn require_text(
    ctx: &LoadContext,
    path: &Path,
    key_path: &str,
    raw: Option<&JsonValue>,
    fix: &str,
    allow_empty: bool,
) -> Result<String, ConfigError> {
    match raw.and_then(JsonValue::as_str) {
        Some(s) if allow_empty || !s.trim().is_empty() => {
            if allow_empty {
                Ok(s.to_string())
            } else {
                Ok(s.trim().to_string())
            }
        }
        _ => Err(ctx.error(path, key_path, "phải là chuỗi khác rỗng", fix)),
    }
}

fn require_usize(
    ctx: &LoadContext,
    path: &Path,
    key_path: &str,
    raw: Option<&JsonValue>,
    minimum: usize,
    fix: &str,
) -> Result<usize, ConfigError> {
    let val = raw.and_then(|v| if v.is_boolean() { None } else { v.as_i64() });
    match val {
        Some(n) if n >= 0 && (n as usize) >= minimum => Ok(n as usize),
        _ => Err(ctx.error(
            path,
            key_path,
            &format!("phải là số nguyên >= {minimum} nhưng đang là {raw:?}"),
            fix,
        )),
    }
}

fn require_number(
    ctx: &LoadContext,
    path: &Path,
    key_path: &str,
    raw: Option<&JsonValue>,
    fix: &str,
) -> Result<f64, ConfigError> {
    let val = raw.and_then(|v| if v.is_boolean() { None } else { v.as_f64() });
    match val {
        Some(n) => Ok(n),
        None => Err(ctx.error(
            path,
            key_path,
            &format!("phải là số nhưng đang là {raw:?}"),
            fix,
        )),
    }
}

fn str_vec(
    ctx: &LoadContext,
    path: &Path,
    key_path: &str,
    raw: Option<&JsonValue>,
    fix: &str,
    allow_scalar: bool,
    trim: bool,
) -> Result<Vec<String>, ConfigError> {
    match raw {
        Some(JsonValue::String(s)) if allow_scalar && !s.trim().is_empty() => Ok(vec![if trim {
            s.trim().to_string()
        } else {
            s.to_string()
        }]),
        Some(JsonValue::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item.as_str() {
                    Some(s) if !s.trim().is_empty() => out.push(if trim {
                        s.trim().to_string()
                    } else {
                        s.to_string()
                    }),
                    _ => {
                        return Err(ctx.error(
                            path,
                            key_path,
                            &format!("phải là danh sách chuỗi nhưng đang là {raw:?}"),
                            fix,
                        ));
                    }
                }
            }
            Ok(out)
        }
        _ => Err(ctx.error(
            path,
            key_path,
            &format!("phải là danh sách chuỗi nhưng đang là {raw:?}"),
            fix,
        )),
    }
}

fn validate_expiry(
    ctx: &LoadContext,
    path: &Path,
    key_path: &str,
    raw: Option<&JsonValue>,
) -> Result<String, ConfigError> {
    let text = require_text(
        ctx,
        path,
        key_path,
        raw,
        "dùng định dạng ISO, ví dụ `expires_at: '2026-12-31'` hoặc '2026-12-31T23:59:59+00:00'.",
        false,
    )?;
    if expiry_date_pattern().is_match(&text) {
        NaiveDate::parse_from_str(&text, "%Y-%m-%d").map_err(|_| {
            ctx.error(
                path,
                key_path,
                &format!("không phải ngày ISO hợp lệ ('{text}')"),
                "dùng `YYYY-MM-DD` hoặc `YYYY-MM-DDTHH:MM:SS+00:00`.",
            )
        })?;
    } else {
        let normalized = text.replace('Z', "+00:00");
        let parsed = chrono::DateTime::parse_from_rfc3339(&normalized).is_ok()
            || NaiveDateTime::parse_from_str(&text, "%Y-%m-%dT%H:%M:%S").is_ok();
        if !parsed {
            return Err(ctx.error(
                path,
                key_path,
                &format!("không phải ngày ISO hợp lệ ('{text}')"),
                "dùng `YYYY-MM-DD` hoặc `YYYY-MM-DDTHH:MM:SS+00:00`.",
            ));
        }
    }
    Ok(text)
}

// ---------------------------------------------------------------------------
// Rule condition normalization
// ---------------------------------------------------------------------------

fn normalize_condition(
    ctx: &LoadContext,
    path: &Path,
    key_path: &str,
    raw: &JsonValue,
) -> Result<JsonValue, ConfigError> {
    if let JsonValue::Array(items) = raw {
        if items.is_empty() {
            return Err(ctx.error(
                path,
                key_path,
                "danh sách điều kiện rỗng",
                "thêm ít nhất một điều kiện con.",
            ));
        }
        let mut children = Vec::with_capacity(items.len());
        for (idx, item) in items.iter().enumerate() {
            children.push(normalize_condition(
                ctx,
                path,
                &format!("{key_path}[{idx}]"),
                item,
            )?);
        }
        let mut obj = JsonMap::new();
        obj.insert("all_of".to_string(), JsonValue::Array(children));
        return Ok(JsonValue::Object(obj));
    }

    let Some(map) = raw.as_object() else {
        return Err(ctx.error(
            path,
            key_path,
            &format!(
                "phải là điều kiện (mapping có `op`) nhưng đang là {}",
                json_type_name(raw)
            ),
            "dùng `op: <tên op>` + `field:`/`value:`, hoặc `all_of`/`any_of`/`not_`.",
        ));
    };

    let combinators: Vec<&str> = ["all_of", "any_of"]
        .into_iter()
        .filter(|name| map.contains_key(*name))
        .collect();
    if combinators.len() > 1 {
        return Err(ctx.error(
            path,
            key_path,
            &format!(
                "một node chỉ được có một tổ hợp ({COMBINATORS:?}) nhưng đang có {combinators:?}"
            ),
            "tách thành node riêng — ví dụ bọc chúng trong `all_of:` — để thứ tự đánh giá rõ ràng.",
        ));
    }
    if let Some(&comb) = combinators.first() {
        let unknown: Vec<&str> = map
            .keys()
            .filter(|k| k.as_str() != comb)
            .map(String::as_str)
            .collect();
        if !unknown.is_empty() {
            return Err(ctx.error(
                path,
                key_path,
                &format!("không được trộn khoá khác ({unknown:?}) với '{comb}'"),
                &format!("tách thành một node chỉ có `{comb}:`."),
            ));
        }
        let Some(JsonValue::Array(items)) = map.get(comb) else {
            return Err(ctx.error(
                path,
                &format!("{key_path}.{comb}"),
                "phải là danh sách điều kiện khác rỗng",
                "thêm ít nhất một điều kiện con có `op`.",
            ));
        };
        if items.is_empty() {
            return Err(ctx.error(
                path,
                &format!("{key_path}.{comb}"),
                "phải là danh sách điều kiện khác rỗng",
                "thêm ít nhất một điều kiện con có `op`.",
            ));
        }
        let mut children = Vec::with_capacity(items.len());
        for (idx, item) in items.iter().enumerate() {
            children.push(normalize_condition(
                ctx,
                path,
                &format!("{key_path}.{comb}[{idx}]"),
                item,
            )?);
        }
        let mut obj = JsonMap::new();
        obj.insert(comb.to_string(), JsonValue::Array(children));
        return Ok(JsonValue::Object(obj));
    }
    if let Some(inner) = map.get("not_") {
        let unknown: Vec<&str> = map
            .keys()
            .filter(|k| k.as_str() != "not_")
            .map(String::as_str)
            .collect();
        if !unknown.is_empty() {
            return Err(ctx.error(
                path,
                key_path,
                &format!("`not_` không được đi kèm khoá khác ({unknown:?})"),
                "dùng duy nhất `not_:` bọc một điều kiện con.",
            ));
        }
        let mut obj = JsonMap::new();
        obj.insert(
            "not_".to_string(),
            normalize_condition(ctx, path, &format!("{key_path}.not_"), inner)?,
        );
        return Ok(JsonValue::Object(obj));
    }

    normalize_leaf(ctx, path, key_path, map)
}

fn normalize_leaf(
    ctx: &LoadContext,
    path: &Path,
    key_path: &str,
    raw: &JsonMap<String, JsonValue>,
) -> Result<JsonValue, ConfigError> {
    let Some(op_val) = raw.get("op") else {
        return Err(ctx.error(
            path,
            key_path,
            "thiếu `op`",
            &format!(
                "thêm `op:` với một trong {RULE_OPS:?}, hoặc bọc bằng `all_of`/`any_of`/`not_`."
            ),
        ));
    };
    let Some(op) = op_val.as_str().filter(|s| RULE_OPS.contains(s)) else {
        return Err(ctx.error(
            path,
            &format!("{key_path}.op"),
            &format!("op {op_val:?} không tồn tại (op hợp lệ: {RULE_OPS:?})"),
            "dùng một op có trong danh sách trên.",
        ));
    };

    let unknown: Vec<&str> = raw
        .keys()
        .filter(|k| !LEAF_KEYS.contains(&k.as_str()))
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        return Err(ctx.error(
            path,
            key_path,
            &format!("có khoá không hợp lệ cho op '{op}': {unknown:?}"),
            &format!("chỉ dùng {LEAF_KEYS:?} cho một điều kiện."),
        ));
    }

    let has_field = raw.contains_key("field");
    let has_value = raw.contains_key("value");
    let is_threshold_op =
        LENGTH_OPS.contains(&op) || NUMERIC_OPS.contains(&op) || op == "file_min_bytes";
    if is_threshold_op {
        if !has_field {
            return Err(ctx.error(
                path,
                key_path,
                &format!("op '{op}' cần `field` (trường cần kiểm tra) và `value` (ngưỡng)"),
                &format!("ví dụ `field: motion_prompt`, `op: {op}`, `value: 650`."),
            ));
        }
    } else if has_field == has_value {
        return Err(ctx.error(
            path,
            key_path,
            "phải có đúng một trong `field` (đọc từ context) hoặc `value` (hằng số)",
            "thêm `field: <tên trường trong context>` hoặc `value: <hằng số>`.",
        ));
    }

    let mut leaf = JsonMap::new();
    leaf.insert("op".to_string(), JsonValue::String(op.to_string()));
    if has_field {
        let field = require_text(
            ctx,
            path,
            &format!("{key_path}.field"),
            raw.get("field"),
            "dùng tên trường trong context, ví dụ `motion_prompt`.",
            false,
        )?;
        leaf.insert("field".to_string(), JsonValue::String(field));
    } else if let Some(lit) = raw.get("value") {
        leaf.insert("literal".to_string(), lit.clone());
    }

    if TOKEN_OPS.contains(&op) {
        let Some(JsonValue::Array(tokens)) = raw.get("tokens") else {
            return Err(ctx.error(
                path,
                &format!("{key_path}.tokens"),
                "phải là danh sách token khác rỗng",
                "ví dụ `tokens: [coat, fur collar, vest, ring]`.",
            ));
        };
        if tokens.is_empty() {
            return Err(ctx.error(
                path,
                &format!("{key_path}.tokens"),
                "phải là danh sách token khác rỗng",
                "ví dụ `tokens: [coat, fur collar, vest, ring]`.",
            ));
        }
        let mut cleaned = Vec::with_capacity(tokens.len());
        for (idx, tok) in tokens.iter().enumerate() {
            cleaned.push(JsonValue::String(require_text(
                ctx,
                path,
                &format!("{key_path}.tokens[{idx}]"),
                Some(tok),
                "mỗi token phải là chuỗi khác rỗng.",
                false,
            )?));
        }
        leaf.insert("tokens".to_string(), JsonValue::Array(cleaned));
    }

    if REGEX_OPS.contains(&op) {
        let Some(pattern) = raw.get("pattern").and_then(JsonValue::as_str) else {
            return Err(ctx.error(
                path,
                &format!("{key_path}.pattern"),
                "phải là biểu thức chính quy khác rỗng",
                "ví dụ `pattern: '\\bvictor\\b'`.",
            ));
        };
        if pattern.is_empty() {
            return Err(ctx.error(
                path,
                &format!("{key_path}.pattern"),
                "phải là biểu thức chính quy khác rỗng",
                "ví dụ `pattern: '\\bvictor\\b'`.",
            ));
        }
        let case_sensitive = raw.get("case_sensitive").and_then(JsonValue::as_bool) == Some(true);
        let compile_pat = if case_sensitive {
            pattern.to_string()
        } else {
            format!("(?i){pattern}")
        };
        Regex::new(&compile_pat).map_err(|e| {
            ctx.error(
                path,
                &format!("{key_path}.pattern"),
                &format!("không compile được ({e})"),
                "sửa biểu thức chính quy cho hợp lệ.",
            )
        })?;
        leaf.insert(
            "pattern".to_string(),
            JsonValue::String(pattern.to_string()),
        );
        if raw.contains_key("case_sensitive") {
            leaf.insert(
                "case_sensitive".to_string(),
                JsonValue::Bool(case_sensitive),
            );
        }
    }

    if LENGTH_OPS.contains(&op) || op == "file_min_bytes" {
        let limit = require_usize(
            ctx,
            path,
            &format!("{key_path}.value"),
            raw.get("value"),
            0,
            "ví dụ `value: 650`.",
        )?;
        leaf.insert(
            "value".to_string(),
            JsonValue::Number((limit as u64).into()),
        );
    }

    if NUMERIC_OPS.contains(&op) {
        let threshold = require_number(
            ctx,
            path,
            &format!("{key_path}.value"),
            raw.get("value"),
            "ví dụ `value: 8.0`.",
        )?;
        let num = serde_json::Number::from_f64(threshold).ok_or_else(|| {
            ctx.error(
                path,
                &format!("{key_path}.value"),
                "phải là số hữu hạn",
                "ví dụ `value: 8.0`.",
            )
        })?;
        leaf.insert("value".to_string(), JsonValue::Number(num));
    }

    if op == "enum_allowed" {
        let Some(JsonValue::Array(allowed)) = raw.get("allowed") else {
            return Err(ctx.error(
                path,
                &format!("{key_path}.allowed"),
                "phải là danh sách giá trị khác rỗng",
                "ví dụ `allowed: [character_portrait, wide_establishing]`.",
            ));
        };
        if allowed.is_empty() {
            return Err(ctx.error(
                path,
                &format!("{key_path}.allowed"),
                "phải là danh sách giá trị khác rỗng",
                "ví dụ `allowed: [character_portrait, wide_establishing]`.",
            ));
        }
        leaf.insert("allowed".to_string(), JsonValue::Array(allowed.clone()));
    }

    Ok(JsonValue::Object(leaf))
}

// ---------------------------------------------------------------------------
// Section parsers
// ---------------------------------------------------------------------------

fn parse_strategic(ctx: &mut LoadContext) -> Result<StrategicConfig, ConfigError> {
    let path = ctx.require_file("strategic.yaml")?;
    let doc = ctx.load_yaml_json(&path)?;
    let map = as_object(ctx, &path, "strategic.yaml", Some(&doc))?;
    if !map.contains_key("target_duration_minutes") {
        return Err(ctx.error(
            &path,
            "target_duration_minutes",
            "bị thiếu",
            "thêm `target_duration_minutes: 15` (D-43).",
        ));
    }
    let target = require_number(
        ctx,
        &path,
        "target_duration_minutes",
        map.get("target_duration_minutes"),
        "dùng số phút, ví dụ `target_duration_minutes: 15`.",
    )?;
    if target <= 0.0 {
        return Err(ctx.error(
            &path,
            "target_duration_minutes",
            "phải > 0",
            "dùng số phút dương, ví dụ 15.",
        ));
    }
    let scenes_raw = map.get("scenes_per_episode").ok_or_else(|| {
        ctx.error(
            &path,
            "scenes_per_episode",
            "bị thiếu",
            "thêm `scenes_per_episode: {min: 180, max: 300}` (D-12/D-43).",
        )
    })?;
    let scenes = as_object(ctx, &path, "scenes_per_episode", Some(scenes_raw))?;
    let min = require_usize(
        ctx,
        &path,
        "scenes_per_episode.min",
        scenes.get("min"),
        1,
        "dùng số scene tối thiểu, ví dụ 180.",
    )?;
    let max = require_usize(
        ctx,
        &path,
        "scenes_per_episode.max",
        scenes.get("max"),
        1,
        "dùng số scene tối đa, ví dụ 300.",
    )?;
    if min > max {
        return Err(ctx.error(
            &path,
            "scenes_per_episode",
            &format!("min ({min}) lớn hơn max ({max})"),
            "đặt min <= max.",
        ));
    }
    Ok(StrategicConfig {
        target_duration_minutes: target,
        scenes_per_episode: SceneRange { min, max },
        raw: doc,
    })
}

fn parse_resources(ctx: &mut LoadContext) -> Result<BTreeMap<String, ResourceSpec>, ConfigError> {
    let path = ctx.require_file("resources.yaml")?;
    let doc = ctx.load_yaml_json(&path)?;
    let raw_resources = as_object(ctx, &path, "resources", doc.get("resources"))?;
    if raw_resources.is_empty() {
        return Err(ctx.error(
            &path,
            "resources",
            "phải là mapping khác rỗng",
            "khai báo semaphore, ví dụ `resources.flow.render: {concurrency: 1, reason: ...}`.",
        ));
    }
    let mut parsed = BTreeMap::new();
    for (name, block_val) in raw_resources {
        let key_path = format!("resources.{name}");
        let block = as_object(ctx, &path, &key_path, Some(block_val))?;
        let concurrency = require_usize(
            ctx,
            &path,
            &format!("{key_path}.concurrency"),
            block.get("concurrency"),
            1,
            "dùng số nguyên >= 1 (1 = chỉ một job giữ tài nguyên này tại một lúc).",
        )?;
        let reason = require_text(
            ctx,
            &path,
            &format!("{key_path}.reason"),
            block.get("reason"),
            "ghi 1 câu vì sao tài nguyên bị giới hạn (P-2: luật phải có lý do).",
            false,
        )?;
        let cooldown_s = match block.get("cooldown_s") {
            Some(v) if !v.is_null() => Some(require_number(
                ctx,
                &path,
                &format!("{key_path}.cooldown_s"),
                Some(v),
                "dùng số giây, ví dụ `cooldown_s: 5`.",
            )?),
            _ => None,
        };
        let batch_size = match block.get("batch_size") {
            Some(v) if !v.is_null() => Some(require_usize(
                ctx,
                &path,
                &format!("{key_path}.batch_size"),
                Some(v),
                1,
                "dùng số job tối đa giữ tài nguyên trước khi nhả (fairness, §5.4).",
            )?),
            _ => None,
        };
        let shared_lease_with = if let Some(shared) = block.get("shared_lease_with") {
            str_vec(
                ctx,
                &path,
                &format!("{key_path}.shared_lease_with"),
                Some(shared),
                "dùng tên resource đã khai báo, ví dụ `shared_lease_with: flow.render`.",
                true,
                true,
            )?
        } else {
            Vec::new()
        };
        parsed.insert(
            name.clone(),
            ResourceSpec {
                name: name.clone(),
                concurrency,
                reason,
                cooldown_s,
                batch_size,
                shared_lease_with,
            },
        );
    }
    let known: BTreeSet<String> = parsed.keys().cloned().collect();
    for spec in parsed.values() {
        for partner in &spec.shared_lease_with {
            if !known.contains(partner) {
                return Err(ctx.error(
                    &path,
                    &format!("resources.{}.shared_lease_with", spec.name),
                    &format!("trỏ tới resource '{partner}' không tồn tại"),
                    &format!("dùng một trong {known:?}."),
                ));
            }
        }
    }
    Ok(parsed)
}

type ProvidersParseOutput = (
    BTreeMap<String, ProviderSpec>,
    BTreeMap<String, CapabilityRoute>,
    BTreeMap<String, JsonValue>,
);

fn parse_providers(ctx: &mut LoadContext) -> Result<ProvidersParseOutput, ConfigError> {
    let path = ctx.require_file("providers.yaml")?;
    let doc = ctx.load_yaml_json(&path)?;
    let raw_providers = as_object(ctx, &path, "providers", doc.get("providers"))?;
    if raw_providers.is_empty() {
        return Err(ctx.error(
            &path,
            "providers",
            "phải là mapping khác rỗng",
            "khai báo ít nhất một provider, ví dụ `providers.voicestudio: {kind: openai_compatible, ...}`.",
        ));
    }

    let mut providers = BTreeMap::new();
    for (provider_id, block_val) in raw_providers {
        let key_path = format!("providers.{provider_id}");
        let block = as_object(ctx, &path, &key_path, Some(block_val))?;
        let kind = block
            .get("kind")
            .and_then(JsonValue::as_str)
            .filter(|k| ADAPTER_KINDS.contains(k))
            .ok_or_else(|| {
                ctx.error(
                    &path,
                    &format!("{key_path}.kind"),
                    &format!(
                        "adapter kind {:?} không tồn tại (kind hợp lệ: {ADAPTER_KINDS:?})",
                        block.get("kind")
                    ),
                    "dùng một trong các adapter kind có sẵn; nếu cần loại mới thì mở rộng adapter, không viết class riêng cho từng nhà cung cấp (P-4).",
                )
            })?
            .to_string();
        let capabilities = str_vec(
            ctx,
            &path,
            &format!("{key_path}.capabilities"),
            block.get("capabilities"),
            "liệt kê capability provider này phục vụ, ví dụ `capabilities: [tts]`.",
            true,
            true,
        )?;
        if let Some(base_url) = block.get("base_url") {
            if !base_url.is_string() {
                return Err(ctx.error(
                    &path,
                    &format!("{key_path}.base_url"),
                    "phải là chuỗi",
                    "ví dụ `base_url: \"${NIGHTMARE_MUSE2API_URL:-http://127.0.0.1:18610}\"`.",
                ));
            }
        }
        let argv = if let Some(raw_argv) = block.get("argv") {
            str_vec(
                ctx,
                &path,
                &format!("{key_path}.argv"),
                Some(raw_argv),
                "dùng danh sách tham số argv, ví dụ `argv: [edge-tts, --voice, '{voice}']`.",
                true,
                true,
            )?
        } else {
            Vec::new()
        };
        if kind == "command" && argv.is_empty() {
            return Err(ctx.error(
                &path,
                &format!("{key_path}.argv"),
                "bị thiếu cho kind `command`",
                "khai báo `argv` dạng danh sách, không nối chuỗi shell.",
            ));
        }
        if (kind == "http_json" || kind == "openai_compatible") && !block.contains_key("base_url") {
            return Err(ctx.error(
                &path,
                &format!("{key_path}.base_url"),
                "bị thiếu",
                "thêm `base_url`, có thể dùng biến môi trường: \"${NIGHTMARE_MUSE2API_URL:-http://127.0.0.1:18610}\".",
            ));
        }

        let mut sections: HashMap<&str, JsonValue> = HashMap::new();
        for name in MAPPING_PROVIDER_KEYS {
            let val = block
                .get(name)
                .cloned()
                .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
            let _ = as_object(ctx, &path, &format!("{key_path}.{name}"), Some(&val))?;
            sections.insert(name, val);
        }
        let empty_obj = || JsonValue::Object(JsonMap::new());
        providers.insert(
            provider_id.clone(),
            ProviderSpec {
                id: provider_id.clone(),
                kind,
                capabilities,
                limits: sections.remove("limits").unwrap_or_else(empty_obj),
                cost: sections.remove("cost").unwrap_or_else(empty_obj),
                cooldown: sections.remove("cooldown").unwrap_or_else(empty_obj),
                health: sections.remove("health").unwrap_or_else(empty_obj),
                request: sections.remove("request").unwrap_or_else(empty_obj),
                response: sections.remove("response").unwrap_or_else(empty_obj),
                extra_body: sections.remove("extra_body").unwrap_or_else(empty_obj),
                argv,
                settings: JsonValue::Object(block.clone()),
            },
        );
    }

    let raw_caps = as_object(ctx, &path, "capabilities", doc.get("capabilities"))?;
    if raw_caps.is_empty() {
        return Err(ctx.error(
            &path,
            "capabilities",
            "phải là mapping khác rỗng",
            "khai báo `capabilities.video: {primary: muse2api, fallback: []}` cho từng capability.",
        ));
    }

    let allow_synthetic_raw = env::var(ALLOW_SYNTHETIC_ENV).ok();
    let allow_synthetic = allow_synthetic_raw
        .as_deref()
        .map(|s| s.trim() == "1")
        .unwrap_or(false);
    ctx.env_used
        .insert(ALLOW_SYNTHETIC_ENV.to_string(), allow_synthetic_raw);

    let mut routes = BTreeMap::new();
    for (capability, block_val) in raw_caps {
        let key_path = format!("capabilities.{capability}");
        let block = as_object(ctx, &path, &key_path, Some(block_val))?;
        let primary = require_text(
            ctx,
            &path,
            &format!("{key_path}.primary"),
            block.get("primary"),
            "trỏ tới một provider đã khai báo ở `providers:`.",
            false,
        )?;
        let fallback = if let Some(fb) = block.get("fallback") {
            str_vec(
                ctx,
                &path,
                &format!("{key_path}.fallback"),
                Some(fb),
                "mặc định để rỗng (`fallback: []`) — không fallback ngầm (P-5).",
                true,
                true,
            )?
        } else {
            Vec::new()
        };
        for provider_id in std::iter::once(&primary).chain(fallback.iter()) {
            let Some(provider) = providers.get(provider_id) else {
                let known: Vec<&str> = providers.keys().map(String::as_str).collect();
                return Err(ctx.error(
                    &path,
                    &key_path,
                    &format!("trỏ tới provider '{provider_id}' không tồn tại"),
                    &format!("khai báo provider đó ở `providers:` hoặc dùng một trong {known:?}."),
                ));
            };
            if !provider.capabilities.iter().any(|c| c == capability) {
                return Err(ctx.error(
                    &path,
                    &key_path,
                    &format!("provider '{provider_id}' không khai báo capability '{capability}'"),
                    &format!("thêm '{capability}' vào `providers.{provider_id}.capabilities` hoặc chọn provider khác."),
                ));
            }
            if SYNTHETIC_PROVIDER_IDS.contains(&provider_id.as_str()) && !allow_synthetic {
                return Err(ctx.error(
                    &path,
                    &key_path,
                    &format!("provider '{provider_id}' sinh media giả (pink noise/silence) — bị cấm (AGENTS §4.1, D-102)"),
                    &format!("dùng provider thật; chỉ khi test mới đặt {ALLOW_SYNTHETIC_ENV}=1."),
                ));
            }
        }
        routes.insert(capability.clone(), CapabilityRoute { primary, fallback });
    }

    let media_modes = parse_media_modes(ctx, &path, doc.get("media_modes"))?;
    Ok((providers, routes, media_modes))
}

fn parse_media_modes(
    ctx: &LoadContext,
    path: &Path,
    raw: Option<&JsonValue>,
) -> Result<BTreeMap<String, JsonValue>, ConfigError> {
    let Some(raw_val) = raw else {
        return Ok(BTreeMap::new());
    };
    let map = as_object(ctx, path, "media_modes", Some(raw_val))?;
    let mut modes = BTreeMap::new();
    for (mode, block_val) in map {
        let key_path = format!("media_modes.{mode}");
        let block = as_object(ctx, path, &key_path, Some(block_val))?;
        let kind = block.get("kind").and_then(JsonValue::as_str).unwrap_or("");
        if kind != "media_class" {
            return Err(ctx.error(
                path,
                &format!("{key_path}.kind"),
                &format!("media mode kind '{kind}' không hợp lệ"),
                "media mode dùng kind `media_class` và khai báo class Python đã có trong app/media.py.",
            ));
        }
        let class_name = require_text(
            ctx,
            path,
            &format!("{key_path}.class"),
            block.get("class"),
            "tên class trong app/media.py, ví dụ `class: CanvasCDPMediaProvider`.",
            false,
        )?;
        let capabilities = str_vec(
            ctx,
            path,
            &format!("{key_path}.capabilities"),
            block.get("capabilities"),
            "liệt kê capability mode này phục vụ, ví dụ `capabilities: [image, video]`.",
            true,
            true,
        )?;
        let mut entry = JsonMap::new();
        entry.insert("kind".to_string(), JsonValue::String(kind.to_string()));
        entry.insert("class".to_string(), JsonValue::String(class_name));
        entry.insert(
            "capabilities".to_string(),
            JsonValue::Array(capabilities.into_iter().map(JsonValue::String).collect()),
        );
        entry.insert(
            "reason".to_string(),
            JsonValue::String(
                block
                    .get("reason")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_string(),
            ),
        );
        modes.insert(mode.clone(), JsonValue::Object(entry));
    }
    Ok(modes)
}

fn build_rule(
    ctx: &LoadContext,
    path: &Path,
    index: usize,
    raw: &JsonValue,
    seen: &mut HashMap<String, String>,
) -> Result<RuleSpec, ConfigError> {
    let mut key_path = format!("rules[{index}]");
    let block = as_object(ctx, path, &key_path, Some(raw))?;
    let rule_id = block
        .get("id")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ctx.error(
                path,
                &format!("{key_path}.id"),
                "bị thiếu",
                "đặt id duy nhất, ví dụ `id: MOTION-001-camera-language`.",
            )
        })?
        .to_string();
    key_path = format!("rules[{index}] (`{rule_id}`)");
    if let Some(prev_file) = seen.get(&rule_id) {
        return Err(ctx.error(
            path,
            &format!("{key_path}.id"),
            &format!("bị trùng (duplicate) với luật đã định nghĩa trong {prev_file}"),
            "đổi id cho duy nhất — mỗi vi phạm phải truy được về đúng một luật (P-3).",
        ));
    }
    seen.insert(rule_id.clone(), ctx.rel(path));

    let missing: Vec<&str> = RULE_REQUIRED_KEYS
        .into_iter()
        .filter(|k| !block.contains_key(*k))
        .collect();
    if missing.contains(&"stage") {
        return Err(ctx.error(
            path,
            &format!("{key_path}.stage"),
            "bị thiếu",
            "thêm `stage: storyboard` (hoặc danh sách stage).",
        ));
    }
    if missing.contains(&"severity") {
        return Err(ctx.error(
            path,
            &format!("{key_path}.severity"),
            "bị thiếu",
            &format!("thêm `severity: block|warn|log` cho luật này (hợp lệ: {SEVERITIES:?})."),
        ));
    }

    let stage = str_vec(
        ctx,
        path,
        &format!("{key_path}.stage"),
        block.get("stage"),
        "dùng `stage: storyboard` hoặc `stage: [image, video]`.",
        true,
        true,
    )?;
    let severity = block
        .get("severity")
        .and_then(JsonValue::as_str)
        .filter(|s| SEVERITIES.contains(s))
        .ok_or_else(|| {
            ctx.error(
                path,
                &format!("{key_path}.severity"),
                &format!(
                    "giá trị {:?} không hợp lệ (hợp lệ: {SEVERITIES:?})",
                    block.get("severity")
                ),
                "dùng `block` (dừng stage), `warn` (đi tiếp + ghi) hoặc `log` (chỉ ghi).",
            )
        })?
        .to_string();

    let when_raw = block.get("when").ok_or_else(|| {
        ctx.error(
            path,
            &format!("{key_path}.when"),
            "bị thiếu",
            "thêm điều kiện `when:` (điều kiện ĐẠT); engine báo finding khi điều kiện này sai.",
        )
    })?;
    let mut when = normalize_condition(ctx, path, &format!("{key_path}.when"), when_raw)?;
    if when.as_object().is_some_and(|m| m.contains_key("op")) {
        let mut wrapper = JsonMap::new();
        wrapper.insert("all_of".to_string(), JsonValue::Array(vec![when]));
        when = JsonValue::Object(wrapper);
    }

    if !block.contains_key("rationale") {
        return Err(ctx.error(
            path,
            &format!("{key_path}.rationale"),
            "bị thiếu",
            "ghi 1–2 câu vì sao luật tồn tại (P-2) — luật không có lý do thì không ai dám bỏ.",
        ));
    }
    let rationale = require_text(
        ctx,
        path,
        &format!("{key_path}.rationale"),
        block.get("rationale"),
        "ghi 1–2 câu vì sao luật tồn tại (P-2).",
        false,
    )?;
    let message = require_text(
        ctx,
        path,
        &format!("{key_path}.message"),
        block.get("message"),
        "viết 1 câu hiển thị cho người đọc biết chuyện gì sai.",
        false,
    )?;

    let enabled = match block.get("enabled") {
        None => true,
        Some(JsonValue::Bool(b)) => *b,
        Some(_) => {
            return Err(ctx.error(
                path,
                &format!("{key_path}.enabled"),
                "phải là true/false",
                "dùng `enabled: false` để tắt luật.",
            ));
        }
    };
    let scope = match block.get("scope") {
        None => "project".to_string(),
        Some(JsonValue::String(s)) if SCOPES.contains(&s.as_str()) => s.clone(),
        Some(other) => {
            return Err(ctx.error(
                path,
                &format!("{key_path}.scope"),
                &format!("giá trị {other:?} không hợp lệ (hợp lệ: {SCOPES:?})"),
                "dùng `global` (không ai tắt được), `project` hoặc `episode`.",
            ));
        }
    };
    let expires_at = match block.get("expires_at") {
        Some(v) if !v.is_null() => Some(validate_expiry(
            ctx,
            path,
            &format!("{key_path}.expires_at"),
            Some(v),
        )?),
        _ => None,
    };

    Ok(RuleSpec {
        id: rule_id,
        stage,
        severity,
        rationale,
        message,
        when,
        scope,
        enabled,
        expires_at,
        source: ctx.rel(path),
    })
}

fn parse_rules(ctx: &mut LoadContext) -> Result<Vec<RuleSpec>, ConfigError> {
    let rules_dir = ctx.root.join("rules");
    if !rules_dir.is_dir() {
        return Err(ConfigError::new(format!(
            "rules/: không tìm thấy thư mục luật (đang tìm ở {}). Cách sửa: tạo `config/rules/` với các file *.yaml, mỗi file có `version: 1` và `rules:`.",
            rules_dir.display()
        )));
    }
    let mut files: Vec<PathBuf> = fs::read_dir(&rules_dir)
        .map_err(|e| ConfigError::new(format!("rules/: không đọc được thư mục ({e})")))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|p| {
            p.is_file()
                && matches!(
                    p.extension().and_then(|e| e.to_str()),
                    Some("yaml") | Some("yml")
                )
        })
        .collect();
    files.sort();
    if files.is_empty() {
        return Err(ConfigError::new(
            "rules/: không có file luật nào. Cách sửa: thêm `config/rules/motion_prompt.yaml` (xem docs/product/PLATFORM_ARCHITECTURE.md §3.2).",
        ));
    }

    let mut seen = HashMap::new();
    let mut rules = Vec::new();
    for path in files {
        let doc = ctx.load_yaml_json(&path)?;
        let Some(JsonValue::Array(raw_rules)) = doc.get("rules") else {
            return Err(ctx.error(
                &path,
                "rules",
                "phải là danh sách luật khác rỗng",
                "thêm `rules:` với ít nhất một luật có `id`, `stage`, `severity`, `when`, `rationale`.",
            ));
        };
        if raw_rules.is_empty() {
            return Err(ctx.error(
                &path,
                "rules",
                "phải là danh sách luật khác rỗng",
                "thêm `rules:` với ít nhất một luật có `id`, `stage`, `severity`, `when`, `rationale`.",
            ));
        }
        for (idx, raw) in raw_rules.iter().enumerate() {
            rules.push(build_rule(ctx, &path, idx, raw, &mut seen)?);
        }
    }
    rules.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(rules)
}

fn parse_beat_keywords(ctx: &mut LoadContext) -> Result<BeatKeywordsConfig, ConfigError> {
    let path = ctx.require_file("prompt/beat_keywords.yaml")?;
    let doc = ctx.load_yaml_json(&path)?;
    let map = as_object(ctx, &path, "prompt/beat_keywords.yaml", Some(&doc))?;
    let match_mode = map
        .get("match")
        .and_then(JsonValue::as_str)
        .unwrap_or("substring")
        .to_string();
    if match_mode != "substring" && match_mode != "word" {
        return Err(ctx.error(
            &path,
            "match",
            &format!("giá trị '{match_mode}' không hợp lệ"),
            "dùng `match: substring` hoặc `match: word`.",
        ));
    }
    let Some(JsonValue::Array(raw_keywords)) = map.get("keywords") else {
        return Err(ctx.error(
            &path,
            "keywords",
            "phải là danh sách khác rỗng",
            "thêm `keywords: [{priority: 10, keyword: horror, beat: horror}, ...]`.",
        ));
    };
    if raw_keywords.is_empty() {
        return Err(ctx.error(
            &path,
            "keywords",
            "phải là danh sách khác rỗng",
            "thêm `keywords: [{priority: 10, keyword: horror, beat: horror}, ...]`.",
        ));
    }
    let allowed_beats = str_vec(
        ctx,
        &path,
        "allowed_beats",
        map.get("allowed_beats"),
        "liệt kê các beat có bảng lighting/palette.",
        true,
        true,
    )?;
    let default_beat = match map.get("default_beat") {
        None => "default".to_string(),
        Some(v) => require_text(
            ctx,
            &path,
            "default_beat",
            Some(v),
            "đặt `default_beat: default`.",
            false,
        )?,
    };
    if !allowed_beats.contains(&default_beat) {
        return Err(ctx.error(
            &path,
            "default_beat",
            &format!("'{default_beat}' không nằm trong allowed_beats"),
            &format!("thêm '{default_beat}' vào `allowed_beats` hoặc đổi `default_beat`."),
        ));
    }
    let mut keywords = Vec::with_capacity(raw_keywords.len());
    for (idx, raw) in raw_keywords.iter().enumerate() {
        let key_path = format!("keywords[{idx}]");
        let block = as_object(ctx, &path, &key_path, Some(raw))?;
        let priority = require_usize(
            ctx,
            &path,
            &format!("{key_path}.priority"),
            block.get("priority"),
            0,
            "dùng số nguyên; số nhỏ được xét trước.",
        )? as i64;
        let keyword = require_text(
            ctx,
            &path,
            &format!("{key_path}.keyword"),
            block.get("keyword"),
            "dùng từ khoá cần tìm, ví dụ `keyword: scream`.",
            false,
        )?;
        let beat = require_text(
            ctx,
            &path,
            &format!("{key_path}.beat"),
            block.get("beat"),
            &format!("dùng một beat trong `allowed_beats` ({allowed_beats:?})."),
            false,
        )?;
        if !allowed_beats.contains(&beat) {
            return Err(ctx.error(
                &path,
                &format!("{key_path}.beat"),
                &format!("beat '{beat}' không nằm trong allowed_beats"),
                &format!("dùng một trong {allowed_beats:?}."),
            ));
        }
        keywords.push(BeatKeyword {
            priority,
            keyword,
            beat,
        });
    }
    let beat_tag_pattern = match map.get("beat_tag_pattern") {
        Some(v) if !v.is_null() => {
            let pat = require_text(
                ctx,
                &path,
                "beat_tag_pattern",
                Some(v),
                "ví dụ `beat_tag_pattern: '\\[BEAT:\\s*(\\w+)\\]'`.",
                false,
            )?;
            Regex::new(&pat).map_err(|e| {
                ctx.error(
                    &path,
                    "beat_tag_pattern",
                    &format!("không compile được ({e})"),
                    "sửa biểu thức chính quy cho hợp lệ.",
                )
            })?;
            Some(pat)
        }
        _ => None,
    };
    keywords.sort_by_key(|k| k.priority);
    let hyphen_to_space = map
        .get("hyphen_to_space")
        .and_then(JsonValue::as_bool)
        .unwrap_or(true);
    Ok(BeatKeywordsConfig {
        match_mode,
        keywords,
        default_beat,
        allowed_beats,
        beat_tag_pattern,
        hyphen_to_space,
        source: ctx.rel(&path),
    })
}

fn parse_pacing_keywords(ctx: &mut LoadContext) -> Result<PacingKeywordsConfig, ConfigError> {
    let path = ctx.require_file("prompt/pacing_keywords.yaml")?;
    // Parse raw YAML first so decision table declaration order is preserved.
    let raw_yaml = ctx.load_yaml_raw(&path)?;
    let doc = yaml_to_json(&raw_yaml);
    let map = as_object(ctx, &path, "prompt/pacing_keywords.yaml", Some(&doc))?;
    let match_mode = map
        .get("match")
        .and_then(JsonValue::as_str)
        .unwrap_or("word")
        .to_string();
    if match_mode != "substring" && match_mode != "word" {
        return Err(ctx.error(
            &path,
            "match",
            &format!("giá trị '{match_mode}' không hợp lệ"),
            "dùng `match: word` hoặc `match: substring`.",
        ));
    }
    let raw_cats = as_object(ctx, &path, "categories", map.get("categories"))?;
    if raw_cats.is_empty() {
        return Err(ctx.error(
            &path,
            "categories",
            "phải là mapping khác rỗng",
            "khai báo `categories.action: [snapped, lunged, ...]`.",
        ));
    }
    let mut categories = BTreeMap::new();
    for (name, val) in raw_cats {
        categories.insert(
            name.clone(),
            str_vec(
                ctx,
                &path,
                &format!("categories.{name}"),
                Some(val),
                &format!("liệt kê từ khoá của category '{name}'."),
                true,
                true,
            )?,
        );
    }

    let mut decisions = BTreeMap::new();
    if let Some(root_map) = raw_yaml.as_mapping() {
        if let Some(dec_yaml) = root_map.get(YamlValue::String("decisions".to_string())) {
            if !dec_yaml.is_null() {
                let dec_map = dec_yaml.as_mapping().ok_or_else(|| {
                    ctx.error(
                        &path,
                        "decisions",
                        "phải là mapping",
                        "sửa thành các dòng `ten_cau_hoi: gia_tri`.",
                    )
                })?;
                for (q_key, q_val) in dec_map {
                    let q_name = yaml_key_to_string(q_key);
                    if let Some(tbl) = q_val.as_mapping() {
                        let entries = tbl
                            .iter()
                            .map(|(ck, cv)| DecisionEntry {
                                category: yaml_key_to_string(ck),
                                value: yaml_to_json(cv),
                            })
                            .collect();
                        decisions.insert(q_name, PacingDecision::Table(entries));
                    } else {
                        decisions.insert(q_name, PacingDecision::Scalar(yaml_to_json(q_val)));
                    }
                }
            }
        }
    }

    Ok(PacingKeywordsConfig {
        match_mode,
        categories,
        decisions,
        source: ctx.rel(&path),
    })
}

fn parse_beat_lighting(ctx: &mut LoadContext) -> Result<BeatLightingConfig, ConfigError> {
    let path = ctx.require_file("prompt/beat_lighting.yaml")?;
    let doc = ctx.load_yaml_json(&path)?;
    let map = as_object(ctx, &path, "prompt/beat_lighting.yaml", Some(&doc))?;
    let raw_beats = as_object(ctx, &path, "beats", map.get("beats"))?;
    if raw_beats.is_empty() {
        return Err(ctx.error(
            &path,
            "beats",
            "phải là mapping khác rỗng",
            "khai báo `beats: {horror: {lighting: ..., palette: ...}, ...}`.",
        ));
    }
    let mut beats = BTreeMap::new();
    for (name, block_val) in raw_beats {
        let key_path = format!("beats.{name}");
        let block = as_object(ctx, &path, &key_path, Some(block_val))?;
        let lighting = require_text(
            ctx,
            &path,
            &format!("{key_path}.lighting"),
            block.get("lighting"),
            "mô tả lighting của beat này.",
            false,
        )?;
        let palette = require_text(
            ctx,
            &path,
            &format!("{key_path}.palette"),
            block.get("palette"),
            "mô tả bảng màu của beat này.",
            false,
        )?;
        beats.insert(name.clone(), (lighting, palette));
    }
    let default_beat = match map.get("default_beat") {
        None => "default".to_string(),
        Some(v) => require_text(
            ctx,
            &path,
            "default_beat",
            Some(v),
            "đặt `default_beat: default`.",
            false,
        )?,
    };
    if !beats.contains_key(&default_beat) {
        return Err(ctx.error(
            &path,
            "default_beat",
            &format!("'{default_beat}' không nằm trong beats"),
            &format!("thêm beat '{default_beat}' vào `beats:` hoặc đổi `default_beat`."),
        ));
    }
    Ok(BeatLightingConfig {
        beats,
        default_beat,
        source: ctx.rel(&path),
    })
}

fn parse_character_identity(ctx: &mut LoadContext) -> Result<CharacterIdentityConfig, ConfigError> {
    let path = ctx.require_file("prompt/character_identity.yaml")?;
    let doc = ctx.load_yaml_json(&path)?;
    let map = as_object(ctx, &path, "prompt/character_identity.yaml", Some(&doc))?;
    let name_tokens = str_vec(
        ctx,
        &path,
        "name_tokens",
        map.get("name_tokens"),
        "danh sách tên nhân vật chính.",
        true,
        true,
    )?;
    let name_pattern = require_text(
        ctx,
        &path,
        "name_pattern",
        map.get("name_pattern"),
        "dùng biểu thức chính quy, ví dụ `name_pattern: '\\b(?:victor\\s+kane|victor)\\b'`.",
        false,
    )?;
    Regex::new(&format!("(?i){name_pattern}")).map_err(|e| {
        ctx.error(
            &path,
            "name_pattern",
            &format!("không compile được ({e})"),
            "sửa biểu thức chính quy cho hợp lệ.",
        )
    })?;
    let reference_tokens = str_vec(
        ctx,
        &path,
        "reference_tokens",
        map.get("reference_tokens"),
        "danh sách token khoá identity.",
        true,
        true,
    )?;
    let costume_tokens = str_vec(
        ctx,
        &path,
        "costume_tokens",
        map.get("costume_tokens"),
        "danh sách token trang phục.",
        true,
        true,
    )?;
    // Keep leading/trailing spaces on substring signals (" man ", " he ", ...).
    let environment_signals = str_vec(
        ctx,
        &path,
        "environment_signals",
        map.get("environment_signals"),
        "danh sách tín hiệu cảnh môi trường.",
        true,
        false,
    )?;
    let subject_signals = str_vec(
        ctx,
        &path,
        "subject_signals",
        map.get("subject_signals"),
        "danh sách tín hiệu có nhân vật trong khung hình.",
        true,
        false,
    )?;
    let detail_attribution_tokens = str_vec(
        ctx,
        &path,
        "detail_attribution_tokens",
        map.get("detail_attribution_tokens"),
        "danh sách bộ phận cơ thể được gán cho một người.",
        true,
        false,
    )?;
    let name_replacement = match map.get("name_replacement") {
        None => "the figure".to_string(),
        Some(v) => require_text(
            ctx,
            &path,
            "name_replacement",
            Some(v),
            "dùng `name_replacement: the figure`.",
            false,
        )?,
    };
    let reference_clause = match map.get("reference_clause") {
        None => ", matching reference image character identity".to_string(),
        Some(JsonValue::String(s)) => s.clone(),
        Some(_) => {
            return Err(ctx.error(
                &path,
                "reference_clause",
                "phải là chuỗi",
                "dùng `reference_clause: ', matching ...'`.",
            ));
        }
    };
    let costume_clause = match map.get("costume_clause") {
        None => String::new(),
        Some(JsonValue::String(s)) => s.clone(),
        Some(_) => {
            return Err(ctx.error(
                &path,
                "costume_clause",
                "phải là chuỗi",
                "dùng `costume_clause: ', wearing ...'`.",
            ));
        }
    };
    Ok(CharacterIdentityConfig {
        name_tokens,
        name_pattern,
        name_replacement,
        reference_tokens,
        costume_tokens,
        reference_clause,
        costume_clause,
        environment_signals,
        subject_signals,
        detail_attribution_tokens,
        source: ctx.rel(&path),
    })
}

fn parse_image_rules(ctx: &mut LoadContext) -> Result<ImageRulesConfig, ConfigError> {
    let path = ctx.require_file("prompt/image_rules.yaml")?;
    let doc = ctx.load_yaml_json(&path)?;
    let map = as_object(ctx, &path, "prompt/image_rules.yaml", Some(&doc))?;
    Ok(ImageRulesConfig {
        image_rules: require_text(
            ctx,
            &path,
            "image_rules",
            map.get("image_rules"),
            "khai báo khối luật prompt cho storyboard LLM.",
            false,
        )?,
        style_lock: require_text(
            ctx,
            &path,
            "style_lock",
            map.get("style_lock"),
            "khai báo câu STYLE LOCK chèn vào prompt dương.",
            false,
        )?,
        character_spec: require_text(
            ctx,
            &path,
            "character_spec",
            map.get("character_spec"),
            "khai báo mô tả ngoại hình nhân vật chính.",
            false,
        )?,
        background_prompt_guide: require_text(
            ctx,
            &path,
            "background_prompt_guide",
            map.get("background_prompt_guide"),
            "khai báo cách viết prompt nền cho Nano Banana.",
            false,
        )?,
        character_prompt_guide: require_text(
            ctx,
            &path,
            "character_prompt_guide",
            map.get("character_prompt_guide"),
            "khai báo cách viết prompt nhân vật cho Nano Banana.",
            false,
        )?,
        prompt_output_format: require_text(
            ctx,
            &path,
            "prompt_output_format",
            map.get("prompt_output_format"),
            "khai báo cấu trúc JSON mà LLM phải trả về.",
            false,
        )?,
        source: ctx.rel(&path),
    })
}

fn parse_quality_rubric(ctx: &mut LoadContext) -> Result<QualityRubricConfig, ConfigError> {
    let path = ctx.require_file("prompt/quality_rubric.yaml")?;
    let doc = ctx.load_yaml_json(&path)?;
    let map = as_object(ctx, &path, "prompt/quality_rubric.yaml", Some(&doc))?;

    let strong_hook_pattern = require_text(
        ctx,
        &path,
        "strong_hook_pattern",
        map.get("strong_hook_pattern"),
        "dùng biểu thức chính quy.",
        false,
    )?;
    Regex::new(&format!("(?i){strong_hook_pattern}")).map_err(|e| {
        ctx.error(
            &path,
            "strong_hook_pattern",
            &format!("không compile được ({e})"),
            "sửa biểu thức chính quy cho hợp lệ.",
        )
    })?;
    let abstract_openers_pattern = require_text(
        ctx,
        &path,
        "abstract_openers_pattern",
        map.get("abstract_openers_pattern"),
        "dùng biểu thức chính quy.",
        false,
    )?;
    Regex::new(&format!("(?i){abstract_openers_pattern}")).map_err(|e| {
        ctx.error(
            &path,
            "abstract_openers_pattern",
            &format!("không compile được ({e})"),
            "sửa biểu thức chính quy cho hợp lệ.",
        )
    })?;

    let tension_beats = str_vec(
        ctx,
        &path,
        "tension_beats",
        map.get("tension_beats"),
        "danh sách beat tạo tension.",
        true,
        true,
    )?;
    let long_scene_beats = str_vec(
        ctx,
        &path,
        "long_scene_beats",
        map.get("long_scene_beats"),
        "danh sách beat được phép kéo dài quá 5s.",
        true,
        true,
    )?;
    let style_lock_marker = match map.get("style_lock_marker") {
        None => "STYLE LOCK".to_string(),
        Some(v) => require_text(
            ctx,
            &path,
            "style_lock_marker",
            Some(v),
            "dùng `style_lock_marker: STYLE LOCK`.",
            false,
        )?,
    };
    let subject_markers = str_vec(
        ctx,
        &path,
        "subject_markers",
        map.get("subject_markers"),
        "danh sách mệnh đề subject.",
        true,
        true,
    )?;

    Ok(QualityRubricConfig {
        strong_hook_pattern,
        abstract_openers_pattern,
        tension_beats,
        long_scene_beats,
        style_lock_marker,
        subject_markers,
        source: ctx.rel(&path),
    })
}

fn parse_tts(
    ctx: &mut LoadContext,
    providers: &BTreeMap<String, ProviderSpec>,
) -> Result<JsonValue, ConfigError> {
    let path = ctx.root.join("tts.yaml");
    if !path.is_file() {
        return Ok(JsonValue::Object(JsonMap::new()));
    }
    let doc = ctx.load_yaml_json(&path)?;
    let map = as_object(ctx, &path, "tts.yaml", Some(&doc))?;

    let empty = JsonValue::Object(JsonMap::new());
    let adapters_val = map
        .get("adapters")
        .filter(|v| !v.is_null())
        .unwrap_or(&empty);
    let adapters = as_object(ctx, &path, "adapters", Some(adapters_val))?;
    for (adapter_id, block_val) in adapters {
        let key_path = format!("adapters.{adapter_id}");
        let block = as_object(ctx, &path, &key_path, Some(block_val))?;
        let kind = block
            .get("kind")
            .and_then(JsonValue::as_str)
            .filter(|k| ADAPTER_KINDS.contains(k))
            .ok_or_else(|| {
                ctx.error(
                    &path,
                    &format!("{key_path}.kind"),
                    &format!(
                        "adapter kind {:?} không tồn tại (kind hợp lệ: {ADAPTER_KINDS:?})",
                        block.get("kind")
                    ),
                    "dùng một trong các adapter kind có sẵn (P-4).",
                )
            })?;
        let has_argv = block
            .get("argv")
            .and_then(JsonValue::as_array)
            .is_some_and(|a| !a.is_empty());
        if kind == "command" && !has_argv {
            return Err(ctx.error(
                &path,
                &format!("{key_path}.argv"),
                "bị thiếu cho kind `command`",
                "khai báo `argv` dạng danh sách, không nối chuỗi shell.",
            ));
        }
    }

    let dsp_val = map
        .get("dsp")
        .filter(|v| !v.is_null())
        .or_else(|| map.get("dsp_chains").filter(|v| !v.is_null()))
        .unwrap_or(&empty);
    let dsp_chains = as_object(ctx, &path, "dsp", Some(dsp_val))?;

    let voices_val = map.get("voices").filter(|v| !v.is_null()).unwrap_or(&empty);
    let voices = as_object(ctx, &path, "voices", Some(voices_val))?;
    for (voice_name, voice_val) in voices {
        let key_path = format!("voices.{voice_name}");
        let voice = as_object(ctx, &path, &key_path, Some(voice_val))?;
        if let Some(adapter_id) = voice.get("adapter").filter(|v| !v.is_null()) {
            let aid = adapter_id.as_str().unwrap_or("");
            if !adapters.contains_key(aid) {
                let declared: Vec<&str> = adapters.keys().map(String::as_str).collect();
                return Err(ctx.error(
                    &path,
                    &format!("{key_path}.adapter"),
                    &format!("trỏ tới adapter '{aid}' không tồn tại"),
                    &format!("khai báo adapter đó ở `adapters:` hoặc dùng một trong {declared:?}."),
                ));
            }
        } else if let Some(provider_id) = voice.get("provider").filter(|v| !v.is_null()) {
            let pid = provider_id.as_str().unwrap_or("");
            let Some(spec) = providers.get(pid) else {
                return Err(ctx.error(
                    &path,
                    &format!("{key_path}.provider"),
                    &format!("trỏ tới provider '{pid}' không tồn tại"),
                    "dùng một provider có capability `tts`.",
                ));
            };
            if !spec.capabilities.iter().any(|c| c == "tts") {
                return Err(ctx.error(
                    &path,
                    &format!("{key_path}.provider"),
                    &format!("provider '{pid}' không khai báo capability 'tts'"),
                    &format!("thêm 'tts' vào `providers.{pid}.capabilities`."),
                ));
            }
        } else {
            let declared: Vec<&str> = adapters.keys().map(String::as_str).collect();
            return Err(ctx.error(
                &path,
                &key_path,
                "thiếu `adapter`",
                &format!(
                    "khai báo `adapter: <id>` trỏ tới một adapter ở `adapters:` ({declared:?})."
                ),
            ));
        }

        if let Some(dsp_val) = voice.get("dsp").filter(|v| !v.is_null()) {
            let dsp_name = dsp_val.as_str().filter(|s| !s.is_empty()).ok_or_else(|| {
                ctx.error(
                    &path,
                    &format!("{key_path}.dsp"),
                    "phải là tên chuỗi của một DSP chain",
                    "ví dụ `dsp: warm_broadcast_v1`.",
                )
            })?;
            if !dsp_chains.contains_key(dsp_name) {
                let declared: Vec<&str> = dsp_chains.keys().map(String::as_str).collect();
                return Err(ctx.error(
                    &path,
                    &format!("{key_path}.dsp"),
                    &format!(
                        "trỏ tới DSP chain '{dsp_name}' không tồn tại (đã khai báo: {declared:?})"
                    ),
                    "thêm chain đó vào `dsp:` trong cùng file, hoặc sửa tên (D-104).",
                ));
            }
        }
    }

    Ok(doc)
}

// ---------------------------------------------------------------------------
// Hot-reload cache
// ---------------------------------------------------------------------------

pub type Fingerprint = Vec<(String, u128, u64)>;

struct CacheEntry {
    fingerprint: Fingerprint,
    env_used: BTreeMap<String, Option<String>>,
    config: StudioConfig,
}

impl CacheEntry {
    fn env_matches(&self) -> bool {
        self.env_used
            .iter()
            .all(|(name, expected)| env::var(name).ok().as_ref() == expected.as_ref())
    }
}

fn config_cache() -> &'static Mutex<HashMap<String, CacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn collect_yaml_files(root: &Path, dir: &Path, out: &mut Fingerprint) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            collect_yaml_files(root, &path, out);
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("yaml") | Some("yml")
        ) {
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let rel = path
                .strip_prefix(root)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| path.to_string_lossy().to_string());
            out.push((rel, mtime_ns, meta.len()));
        }
    }
}

/// Public fingerprint of a config tree: sorted `(relative_posix_path, mtime_ns, size)`.
pub fn config_fingerprint(config_dir: Option<&Path>) -> Fingerprint {
    let root = resolve_config_root(config_dir);
    if !root.is_dir() {
        return Vec::new();
    }
    let mut entries = Vec::new();
    collect_yaml_files(&root, &root, &mut entries);
    entries.sort();
    entries
}

pub fn clear_config_cache() {
    if let Ok(mut guard) = config_cache().lock() {
        guard.clear();
    }
}

/// `$NIGHTMARE_CONFIG_DIR` when set, else `./config` if it contains `strategic.yaml`,
/// else `<workspace_root>/config` relative to `CARGO_MANIFEST_DIR`.
pub fn default_config_root() -> PathBuf {
    if let Ok(val) = env::var(CONFIG_DIR_ENV) {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let cwd_cfg = PathBuf::from("config");
    if cwd_cfg.join("strategic.yaml").is_file() {
        return cwd_cfg;
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config")
}

fn resolve_config_root(config_dir: Option<&Path>) -> PathBuf {
    let raw = config_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(default_config_root);
    fs::canonicalize(&raw).unwrap_or(raw)
}

/// Load and validate `config/`, cached per `(root, file mtimes/sizes, env fingerprint)`.
pub fn load_config(config_dir: Option<&Path>) -> Result<StudioConfig, ConfigError> {
    let root = resolve_config_root(config_dir);
    let cache_key = root.to_string_lossy().to_string();
    let fp = if root.is_dir() {
        let mut entries = Vec::new();
        collect_yaml_files(&root, &root, &mut entries);
        entries.sort();
        entries
    } else {
        Vec::new()
    };

    if let Ok(guard) = config_cache().lock() {
        if let Some(entry) = guard.get(&cache_key) {
            if entry.fingerprint == fp && entry.env_matches() {
                return Ok(entry.config.clone());
            }
        }
    }

    let mut ctx = LoadContext::new(root.clone());
    let strategic = parse_strategic(&mut ctx)?;
    let resources = parse_resources(&mut ctx)?;
    let (providers, capabilities, media_modes) = parse_providers(&mut ctx)?;
    let rules = parse_rules(&mut ctx)?;
    let beat_keywords = parse_beat_keywords(&mut ctx)?;
    let pacing_keywords = parse_pacing_keywords(&mut ctx)?;
    let beat_lighting = parse_beat_lighting(&mut ctx)?;
    let character_identity = parse_character_identity(&mut ctx)?;
    let quality_rubric = parse_quality_rubric(&mut ctx)?;
    let image_rules = parse_image_rules(&mut ctx)?;
    let tts = parse_tts(&mut ctx, &providers)?;
    let acting_direction = ctx.load_optional_prompt_yaml("acting_direction.yaml")?;
    let channel_manager = ctx.load_optional_prompt_yaml("channel_manager.yaml")?;
    let mode_c = ctx.load_optional_prompt_yaml("mode_c.yaml")?;
    let narrator_victor_kane = ctx.load_optional_prompt_yaml("narrator_victor_kane.yaml")?;
    let story_voice_markup = ctx.load_optional_prompt_yaml("story_voice_markup.yaml")?;

    let config = StudioConfig {
        root,
        strategic,
        resources,
        providers,
        capabilities,
        media_modes,
        rules,
        beat_keywords,
        pacing_keywords,
        beat_lighting,
        character_identity,
        quality_rubric,
        image_rules,
        tts,
        acting_direction,
        channel_manager,
        mode_c,
        narrator_victor_kane,
        story_voice_markup,
        warnings: ctx.warnings,
    };

    if let Ok(mut guard) = config_cache().lock() {
        guard.insert(
            cache_key,
            CacheEntry {
                fingerprint: fp,
                env_used: ctx.env_used,
                config: config.clone(),
            },
        );
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;
    use tempfile::TempDir;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn real_config_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config")
    }

    #[test]
    fn loads_all_real_yaml_files() {
        let cfg = load_config(Some(&real_config_dir())).expect("real config should load cleanly");
        assert_eq!(cfg.strategic.target_duration_minutes, 15.0);
        assert_eq!(cfg.strategic.scenes_per_episode.min, 180);
        assert_eq!(cfg.strategic.scenes_per_episode.max, 300);
        assert!(cfg.resources.contains_key("muse.video"));
        assert!(cfg.resources.contains_key("tts.gpu"));
        assert!(!cfg.providers.contains_key("flowkit"));
        assert!(cfg.providers.contains_key("voicestudio"));
        assert!(cfg.providers.contains_key("gemini"));
        assert!(cfg.providers.contains_key("router_text"));
        assert!(cfg.providers.contains_key("muse2api"));
        assert!(cfg.providers.contains_key("muse_llm"));
        assert_eq!(cfg.provider_for("llm_text").unwrap().id, "muse_llm");
        assert_eq!(cfg.provider_for("image").unwrap().id, "muse2api");
        assert_eq!(cfg.provider_for("video").unwrap().id, "muse2api");
        assert_eq!(cfg.provider_for("tts").unwrap().id, "voicestudio");
        assert_eq!(cfg.media_modes.len(), 7);
        assert!(cfg.media_modes.contains_key("muse2api"));
        assert!(!cfg.media_modes.contains_key("flowkit"));
        assert!(cfg.rules.len() >= 8);
        assert!(!cfg.beat_keywords.keywords.is_empty());
        assert!(cfg.pacing_keywords.categories.contains_key("portrait"));
        assert!(cfg.beat_lighting.beats.contains_key("horror"));
        assert!(cfg
            .character_identity
            .mentions_character("Victor walked in"));
        assert!(!cfg
            .character_identity
            .mentions_character("A Victorian manor"));
        assert!(!cfg.image_rules.style_lock.is_empty());
        assert!(!cfg.quality_rubric.tension_beats.is_empty());
        assert!(cfg.tts.get("voices").is_some());
        assert!(cfg.acting_direction.get("rig_modes").is_some());
        assert!(cfg.channel_manager.get("thumbnail_rules").is_some());
        assert!(cfg.mode_c.get("steps").is_some());
        assert!(cfg.narrator_victor_kane.get("protagonist").is_some());
        assert!(cfg.story_voice_markup.get("allowed_emotions").is_some());
    }

    #[test]
    fn preserves_lowercase_placeholders_and_interpolates_env() {
        let _guard = ENV_LOCK.lock().unwrap();
        env::set_var("STUDIO_TEST_INTERP_URL", "http://127.0.0.1:9999");
        let mut ctx = LoadContext::new(PathBuf::from("."));
        let out = ctx.interpolate_text(
            "${STUDIO_TEST_INTERP_URL:-http://fallback}/${request_id}/${STUDIO_TEST_UNSET:-def}",
            Path::new("providers.yaml"),
            "test",
        );
        env::remove_var("STUDIO_TEST_INTERP_URL");
        assert_eq!(out, "http://127.0.0.1:9999/${request_id}/def");
        assert!(ctx.warnings.is_empty());
    }

    #[test]
    fn masks_secrets_and_strips_url_credentials() {
        let val = json!({
            "api_key": "sk-live-1234",
            "token": "",
            "nested": {"authorization": "Bearer xyz", "password": "pw", "safe": "ok"},
            "items": [{"client_secret": "abc"}]
        });
        let masked = mask_secrets(&val);
        assert_eq!(masked["api_key"], MASK);
        assert_eq!(masked["token"], "");
        assert_eq!(masked["nested"]["authorization"], MASK);
        assert_eq!(masked["nested"]["password"], MASK);
        assert_eq!(masked["nested"]["safe"], "ok");
        assert_eq!(masked["items"][0]["client_secret"], MASK);

        assert_eq!(
            strip_url_credentials("https://generativelanguage.googleapis.com/v1/models?key=SECRET&foo=1&api_key=BAR&access_token=BAZ&token=QUX#frag"),
            "https://generativelanguage.googleapis.com/v1/models?foo=1#frag"
        );
        assert_eq!(
            strip_url_credentials("https://user:pass@example.com/api?token=abc"),
            "https://example.com/api"
        );
        assert_eq!(
            strip_url_credentials("http://127.0.0.1:8100/health"),
            "http://127.0.0.1:8100/health"
        );
    }

    #[test]
    fn provider_debug_never_leaks_secrets() {
        let spec = ProviderSpec {
            id: "gemini".to_string(),
            kind: "gemini".to_string(),
            capabilities: vec!["llm_text".to_string()],
            limits: json!({}),
            cost: json!({}),
            cooldown: json!({}),
            health: json!({}),
            request: json!({}),
            response: json!({}),
            extra_body: json!({}),
            argv: vec![],
            settings: json!({"api_key": "super-secret-value", "base_url": "https://example.com"}),
        };
        let dbg = format!("{spec:?}");
        assert!(!dbg.contains("super-secret-value"));
        assert_eq!(spec.masked_settings()["api_key"], MASK);
    }

    #[test]
    fn rejects_synthetic_providers_without_override() {
        let _guard = ENV_LOCK.lock().unwrap();
        let tmp = TempDir::new().unwrap();
        copy_dir_recursive(&real_config_dir(), tmp.path());
        let providers_path = tmp.path().join("providers.yaml");
        let modified = r#"version: 1
providers:
  pink_noise:
    kind: http_json
    capabilities: [tts]
    base_url: "http://127.0.0.1:1"
capabilities:
  tts:
    primary: pink_noise
    fallback: []
"#;
        fs::write(&providers_path, modified).unwrap();

        env::remove_var(ALLOW_SYNTHETIC_ENV);
        clear_config_cache();
        let err = load_config(Some(tmp.path())).unwrap_err();
        assert!(err.0.contains("pink_noise"), "got: {}", err.0);

        env::set_var(ALLOW_SYNTHETIC_ENV, "1");
        let ok = load_config(Some(tmp.path()));
        env::remove_var(ALLOW_SYNTHETIC_ENV);
        clear_config_cache();
        assert!(
            ok.is_ok(),
            "expected override to allow synthetic provider: {ok:?}"
        );
    }

    #[test]
    fn pacing_decisions_preserve_declaration_order() {
        let cfg = load_config(Some(&real_config_dir())).unwrap();
        // "face" is portrait, "hand" is detail; portrait is declared BEFORE detail in YAML.
        let ans = cfg
            .pacing_keywords
            .decide("shot_type", "his face and hand in shadow")
            .unwrap();
        assert_eq!(ans, json!("character_portrait"));
    }

    #[test]
    fn hot_reload_detects_yaml_edit() {
        let tmp = TempDir::new().unwrap();
        copy_dir_recursive(&real_config_dir(), tmp.path());
        clear_config_cache();
        let first = load_config(Some(tmp.path())).unwrap();
        assert_eq!(first.strategic.target_duration_minutes, 15.0);

        let strat_path = tmp.path().join("strategic.yaml");
        let text = fs::read_to_string(&strat_path).unwrap().replace(
            "target_duration_minutes: 15",
            "target_duration_minutes: 22.5",
        );
        fs::write(&strat_path, text).unwrap();

        let second = load_config(Some(tmp.path())).unwrap();
        assert_eq!(second.strategic.target_duration_minutes, 22.5);
    }

    fn copy_dir_recursive(src: &Path, dst: &Path) {
        fs::create_dir_all(dst).unwrap();
        for entry in fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let sp = entry.path();
            let dp = dst.join(entry.file_name());
            if sp.is_dir() {
                copy_dir_recursive(&sp, &dp);
            } else {
                fs::copy(&sp, &dp).unwrap();
            }
        }
    }
}
