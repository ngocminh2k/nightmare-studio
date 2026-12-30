//! Rules engine: content rules are data, the engine only evaluates them (D-96).
//!
//! Mirrors `app/platform/rules.py`.
//! `when` is the VIOLATION condition: if it holds, emit a [`Finding`].
//! Token matching is word-boundary based so `"victorian"` never matches `"victor"`.

use crate::config_loader::{
    config_fingerprint, contains_whole_token, load_config, ConfigError, Fingerprint, RuleSpec,
    StudioConfig, SCOPES, SEVERITIES,
};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

pub const OVERRIDABLE_FIELDS: [&str; 7] = [
    "enabled",
    "severity",
    "scope",
    "stage",
    "message",
    "rationale",
    "expires_at",
];

const MAX_OBSERVED_CHARS: usize = 80;

pub fn severity_rank(severity: &str) -> Option<u8> {
    match severity {
        "block" => Some(3),
        "warn" => Some(2),
        "log" => Some(1),
        _ => None,
    }
}

fn date_only_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\d{4}-\d{2}-\d{2}$").unwrap_or_else(|e| panic!("invalid date regex: {e}"))
    })
}

/// One rule violation with rule id, severity, rendered message, and evidence (P-3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub rule_id: String,
    pub severity: String,
    pub message: String,
    pub evidence: BTreeMap<String, JsonValue>,
}

impl Finding {
    pub fn as_json(&self) -> JsonValue {
        let mut obj = JsonMap::new();
        obj.insert(
            "rule_id".to_string(),
            JsonValue::String(self.rule_id.clone()),
        );
        obj.insert(
            "severity".to_string(),
            JsonValue::String(self.severity.clone()),
        );
        obj.insert(
            "message".to_string(),
            JsonValue::String(self.message.clone()),
        );
        let ev: JsonMap<String, JsonValue> = self
            .evidence
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        obj.insert("evidence".to_string(), JsonValue::Object(ev));
        JsonValue::Object(obj)
    }
}

/// Verdict for a stage evaluation: allowed flag plus blocking and warning findings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub allow: bool,
    pub blocking: Vec<Finding>,
    pub warnings: Vec<Finding>,
}

impl Decision {
    pub fn findings(&self) -> Vec<&Finding> {
        self.blocking.iter().chain(self.warnings.iter()).collect()
    }
}

/// Alias requested by downstream callers.
pub type EvaluationResult = Decision;

struct ConditionResult {
    matched: bool,
    evidence: Vec<JsonMap<String, JsonValue>>,
}

#[derive(Debug, Clone)]
enum Subject<'a> {
    Missing,
    Present(&'a JsonValue),
}

fn resolve_path<'a>(context: &'a JsonValue, path: &str) -> Subject<'a> {
    let mut current = context;
    for part in path.split('.') {
        match current {
            JsonValue::Object(map) => {
                let Some(next) = map.get(part) else {
                    return Subject::Missing;
                };
                current = next;
            }
            JsonValue::Array(items) => {
                let Ok(idx) = part.parse::<isize>() else {
                    return Subject::Missing;
                };
                if idx < 0 || (idx as usize) >= items.len() {
                    return Subject::Missing;
                }
                current = &items[idx as usize];
            }
            _ => return Subject::Missing,
        }
    }
    Subject::Present(current)
}

fn subject<'a>(node: &'a JsonMap<String, JsonValue>, context: &'a JsonValue) -> Subject<'a> {
    if let Some(field) = node.get("field").and_then(JsonValue::as_str) {
        resolve_path(context, field)
    } else if let Some(lit) = node.get("literal") {
        Subject::Present(lit)
    } else {
        Subject::Missing
    }
}

fn as_text(val: Subject<'_>) -> String {
    match val {
        Subject::Missing => String::new(),
        Subject::Present(JsonValue::Null) => String::new(),
        Subject::Present(JsonValue::String(s)) => s.clone(),
        Subject::Present(JsonValue::Bool(true)) => "True".to_string(),
        Subject::Present(JsonValue::Bool(false)) => "False".to_string(),
        Subject::Present(other) => other.to_string(),
    }
}

fn as_number(val: Subject<'_>) -> Option<f64> {
    match val {
        Subject::Missing
        | Subject::Present(JsonValue::Null)
        | Subject::Present(JsonValue::Bool(_)) => None,
        Subject::Present(JsonValue::Number(n)) => n.as_f64(),
        Subject::Present(JsonValue::String(s)) => {
            s.trim().parse::<f64>().ok().filter(|v| v.is_finite())
        }
        _ => None,
    }
}

fn observed(val: JsonValue) -> JsonValue {
    match val {
        JsonValue::Null | JsonValue::Bool(_) | JsonValue::Number(_) => val,
        JsonValue::String(s) => {
            if s.chars().count() <= MAX_OBSERVED_CHARS {
                JsonValue::String(s)
            } else {
                let truncated: String = s.chars().take(MAX_OBSERVED_CHARS - 3).collect();
                JsonValue::String(format!("{truncated}..."))
            }
        }
        other => {
            let s = other.to_string();
            if s.chars().count() <= MAX_OBSERVED_CHARS {
                JsonValue::String(s)
            } else {
                let truncated: String = s.chars().take(MAX_OBSERVED_CHARS - 3).collect();
                JsonValue::String(format!("{truncated}..."))
            }
        }
    }
}

fn observed_subject(val: Subject<'_>) -> JsonValue {
    match val {
        Subject::Missing => JsonValue::Null,
        Subject::Present(v) => observed(v.clone()),
    }
}

fn path_size(path_str: &str) -> u64 {
    if path_str.is_empty() {
        return 0;
    }
    let p = Path::new(path_str);
    match fs::metadata(p) {
        Ok(meta) if meta.is_file() => meta.len(),
        _ => 0,
    }
}

fn path_exists(path_str: &str) -> bool {
    if path_str.is_empty() {
        return false;
    }
    Path::new(path_str).is_file()
}

fn measure(node: &JsonMap<String, JsonValue>, context: &JsonValue) -> JsonValue {
    let op = node.get("op").and_then(JsonValue::as_str).unwrap_or("");
    let val = subject(node, context);
    match op {
        "min_chars" | "max_chars" | "min_chars_exceeded" => {
            JsonValue::Number((as_text(val).chars().count() as u64).into())
        }
        "min_words" | "max_words" => {
            JsonValue::Number((as_text(val).split_whitespace().count() as u64).into())
        }
        "numeric_gte" | "numeric_lte" | "numeric_lt" | "numeric_gt" => {
            if let Some(n) = as_number(val.clone()) {
                serde_json::Number::from_f64(n)
                    .map(JsonValue::Number)
                    .unwrap_or(JsonValue::Null)
            } else {
                observed_subject(val)
            }
        }
        "file_min_bytes" => JsonValue::Number(path_size(as_text(val).trim()).into()),
        _ => JsonValue::String(as_text(val)),
    }
}

fn format_json_scalar(val: &JsonValue) -> String {
    match val {
        JsonValue::String(s) => s.clone(),
        JsonValue::Number(n) => n.to_string(),
        JsonValue::Bool(b) => b.to_string(),
        JsonValue::Null => "None".to_string(),
        other => other.to_string(),
    }
}

fn render_message(message: &str, evidence: &[JsonMap<String, JsonValue>]) -> String {
    if !message.contains('{') {
        return message.to_string();
    }
    let mut values: HashMap<&str, String> = HashMap::new();
    for entry in evidence {
        for key in ["observed", "limit", "op", "field"] {
            if !values.contains_key(key) {
                if let Some(val) = entry.get(key) {
                    values.insert(key, format_json_scalar(val));
                }
            }
        }
    }
    // Best-effort substitution matching Python `.format(**values)`: leave unknown placeholders intact.
    let mut out = String::with_capacity(message.len());
    let chars: Vec<char> = message.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '{' {
            if i + 1 < chars.len() && chars[i + 1] == '{' {
                out.push('{');
                i += 2;
                continue;
            }
            if let Some(close_rel) = chars[i + 1..].iter().position(|&c| c == '}') {
                let key: String = chars[i + 1..i + 1 + close_rel].iter().collect();
                if let Some(replacement) = values.get(key.as_str()) {
                    out.push_str(replacement);
                } else {
                    out.push('{');
                    out.push_str(&key);
                    out.push('}');
                }
                i = i + 1 + close_rel + 1;
                continue;
            }
        } else if chars[i] == '}' && i + 1 < chars.len() && chars[i + 1] == '}' {
            out.push('}');
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn first_leaf(node: &JsonValue) -> Option<&JsonMap<String, JsonValue>> {
    let map = node.as_object()?;
    if let Some(JsonValue::Array(items)) = map.get("all_of").or_else(|| map.get("any_of")) {
        return items.iter().find_map(first_leaf);
    }
    if let Some(inner) = map.get("not_") {
        return first_leaf(inner);
    }
    Some(map)
}

/// Every leaf of a condition tree, in declaration order.
pub fn iter_leaves(node: &JsonValue) -> Vec<&JsonMap<String, JsonValue>> {
    let Some(map) = node.as_object() else {
        return Vec::new();
    };
    if let Some(JsonValue::Array(items)) = map.get("all_of").or_else(|| map.get("any_of")) {
        return items.iter().flat_map(iter_leaves).collect();
    }
    if let Some(inner) = map.get("not_") {
        return iter_leaves(inner);
    }
    vec![map]
}

fn evaluate_condition(node: &JsonValue, context: &JsonValue) -> ConditionResult {
    let Some(map) = node.as_object() else {
        return ConditionResult {
            matched: false,
            evidence: Vec::new(),
        };
    };

    if let Some(JsonValue::Array(items)) = map.get("all_of") {
        let mut all_ev = Vec::new();
        for child in items {
            let res = evaluate_condition(child, context);
            if !res.matched {
                return ConditionResult {
                    matched: false,
                    evidence: Vec::new(),
                };
            }
            all_ev.extend(res.evidence);
        }
        return ConditionResult {
            matched: true,
            evidence: all_ev,
        };
    }

    if let Some(JsonValue::Array(items)) = map.get("any_of") {
        let mut matched_any = false;
        let mut ev = Vec::new();
        for child in items {
            let res = evaluate_condition(child, context);
            if res.matched {
                matched_any = true;
                ev.extend(res.evidence);
            }
        }
        return ConditionResult {
            matched: matched_any,
            evidence: ev,
        };
    }

    if let Some(inner) = map.get("not_") {
        let res = evaluate_condition(inner, context);
        if res.matched {
            return ConditionResult {
                matched: false,
                evidence: Vec::new(),
            };
        }
        let mut entry = JsonMap::new();
        entry.insert("op".to_string(), JsonValue::String("not_".to_string()));
        if let Some(leaf) = first_leaf(inner) {
            entry.insert(
                "inner_op".to_string(),
                leaf.get("op").cloned().unwrap_or(JsonValue::Null),
            );
            entry.insert(
                "field".to_string(),
                leaf.get("field").cloned().unwrap_or(JsonValue::Null),
            );
            entry.insert("observed".to_string(), observed(measure(leaf, context)));
        } else {
            entry.insert("inner_op".to_string(), JsonValue::Null);
            entry.insert("field".to_string(), JsonValue::Null);
            entry.insert("observed".to_string(), JsonValue::Null);
        }
        return ConditionResult {
            matched: true,
            evidence: vec![entry],
        };
    }

    evaluate_leaf(map, context)
}

fn evaluate_leaf(node: &JsonMap<String, JsonValue>, context: &JsonValue) -> ConditionResult {
    let op = node.get("op").and_then(JsonValue::as_str).unwrap_or("");
    let val = subject(node, context);
    let text = as_text(val.clone());
    let mut entry = JsonMap::new();
    entry.insert("op".to_string(), JsonValue::String(op.to_string()));
    entry.insert(
        "field".to_string(),
        node.get("field").cloned().unwrap_or(JsonValue::Null),
    );

    let matched = match op {
        "contains_any" | "contains_none" | "missing_any_token" => {
            let tokens: Vec<String> = node
                .get("tokens")
                .and_then(JsonValue::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(JsonValue::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let present: Vec<String> = tokens
                .iter()
                .filter(|t| contains_whole_token(&text, t))
                .cloned()
                .collect();
            let is_match = if op == "contains_any" {
                !present.is_empty()
            } else {
                present.is_empty()
            };
            entry.insert("observed".to_string(), observed(JsonValue::String(text)));
            entry.insert(
                "tokens".to_string(),
                JsonValue::Array(tokens.into_iter().map(JsonValue::String).collect()),
            );
            entry.insert(
                "matched_tokens".to_string(),
                JsonValue::Array(present.into_iter().take(5).map(JsonValue::String).collect()),
            );
            is_match
        }
        "regex" | "regex_not" => {
            let pattern = node
                .get("pattern")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            let case_sensitive =
                node.get("case_sensitive").and_then(JsonValue::as_bool) == Some(true);
            let compile_pat = if case_sensitive {
                pattern.to_string()
            } else {
                format!("(?i){pattern}")
            };
            let found = Regex::new(&compile_pat)
                .map(|re| re.is_match(&text))
                .unwrap_or(false);
            let is_match = if op == "regex" { found } else { !found };
            entry.insert("observed".to_string(), observed(JsonValue::String(text)));
            entry.insert(
                "pattern".to_string(),
                JsonValue::String(pattern.to_string()),
            );
            entry.insert("matched".to_string(), JsonValue::Bool(found));
            is_match
        }
        "min_chars" | "max_chars" | "min_chars_exceeded" => {
            let length = text.chars().count() as u64;
            let limit = node.get("value").and_then(JsonValue::as_u64).unwrap_or(0);
            let is_match = match op {
                "min_chars" => length >= limit,
                "max_chars" => length <= limit,
                _ => length > limit,
            };
            entry.insert("observed".to_string(), JsonValue::Number(length.into()));
            entry.insert("limit".to_string(), JsonValue::Number(limit.into()));
            is_match
        }
        "min_words" | "max_words" => {
            let words = text.split_whitespace().count() as u64;
            let limit = node.get("value").and_then(JsonValue::as_u64).unwrap_or(0);
            let is_match = if op == "min_words" {
                words >= limit
            } else {
                words <= limit
            };
            entry.insert("observed".to_string(), JsonValue::Number(words.into()));
            entry.insert("limit".to_string(), JsonValue::Number(limit.into()));
            is_match
        }
        "numeric_gte" | "numeric_lte" | "numeric_lt" | "numeric_gt" => {
            let limit_val = node.get("value").cloned().unwrap_or(JsonValue::Null);
            let limit = limit_val.as_f64().unwrap_or(0.0);
            entry.insert("limit".to_string(), limit_val);
            if let Some(num) = as_number(val.clone()) {
                let is_match = match op {
                    "numeric_gte" => num >= limit,
                    "numeric_lte" => num <= limit,
                    "numeric_lt" => num < limit,
                    _ => num > limit,
                };
                entry.insert(
                    "observed".to_string(),
                    serde_json::Number::from_f64(num)
                        .map(JsonValue::Number)
                        .unwrap_or(JsonValue::Null),
                );
                is_match
            } else {
                entry.insert(
                    "reason".to_string(),
                    JsonValue::String("not_numeric".to_string()),
                );
                entry.insert("observed".to_string(), observed_subject(val));
                false
            }
        }
        "enum_allowed" => {
            let allowed = node
                .get("allowed")
                .and_then(JsonValue::as_array)
                .cloned()
                .unwrap_or_default();
            let is_match = match val {
                Subject::Missing => true,
                Subject::Present(v) => !allowed.contains(v),
            };
            entry.insert("observed".to_string(), observed_subject(val));
            entry.insert("allowed".to_string(), JsonValue::Array(allowed));
            is_match
        }
        "file_exists" => {
            let p = text.trim().to_string();
            let is_match = !path_exists(&p);
            entry.insert("observed".to_string(), observed(JsonValue::String(p)));
            is_match
        }
        "file_min_bytes" => {
            let p = text.trim().to_string();
            let size = path_size(&p);
            let limit = node.get("value").and_then(JsonValue::as_u64).unwrap_or(0);
            entry.insert("observed".to_string(), JsonValue::Number(size.into()));
            entry.insert("limit".to_string(), JsonValue::Number(limit.into()));
            entry.insert("path".to_string(), JsonValue::String(p));
            size < limit
        }
        _ => false,
    };

    if matched {
        ConditionResult {
            matched: true,
            evidence: vec![entry],
        }
    } else {
        ConditionResult {
            matched: false,
            evidence: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Expiry helpers
// ---------------------------------------------------------------------------

enum ParsedExpiry {
    Date(NaiveDate),
    DateTime(DateTime<Utc>),
}

fn parse_expiry(text: &str) -> Result<ParsedExpiry, ConfigError> {
    if date_only_regex().is_match(text) {
        let d = NaiveDate::parse_from_str(text, "%Y-%m-%d")
            .map_err(|_| ConfigError::new(format!("invalid ISO expiry date '{text}'")))?;
        return Ok(ParsedExpiry::Date(d));
    }
    let normalized = text.replace('Z', "+00:00");
    if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
        return Ok(ParsedExpiry::DateTime(dt.with_timezone(&Utc)));
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S") {
        return Ok(ParsedExpiry::DateTime(naive.and_utc()));
    }
    Err(ConfigError::new(format!(
        "invalid ISO expiry datetime '{text}'"
    )))
}

fn is_expired(expires_at: &str, now: DateTime<Utc>) -> bool {
    match parse_expiry(expires_at) {
        Ok(ParsedExpiry::DateTime(dt)) => now > dt,
        // Date-only expiry remains valid for the entire UTC day.
        Ok(ParsedExpiry::Date(d)) => now.date_naive() > d,
        Err(_) => false,
    }
}

// ---------------------------------------------------------------------------
// RuleSet
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RuleSet {
    rules: Vec<RuleSpec>,
    warnings: Vec<String>,
}

impl RuleSet {
    pub fn new(
        rules: impl IntoIterator<Item = RuleSpec>,
        warnings: impl IntoIterator<Item = String>,
    ) -> Self {
        let mut sorted: Vec<RuleSpec> = rules.into_iter().collect();
        sorted.sort_by(|a, b| a.id.cmp(&b.id));
        Self {
            rules: sorted,
            warnings: warnings.into_iter().collect(),
        }
    }

    pub fn rules(&self) -> &[RuleSpec] {
        &self.rules
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    pub fn rules_for(&self, stage: &str) -> Vec<&RuleSpec> {
        self.rules.iter().filter(|r| r.applies_to(stage)).collect()
    }

    pub fn rule(&self, rule_id: &str) -> Option<&RuleSpec> {
        self.rules.iter().find(|r| r.id == rule_id)
    }

    pub fn threshold(&self, rule_id: &str, op: Option<&str>, field: Option<&str>) -> Option<f64> {
        let rule = self.rule(rule_id)?;
        for leaf in iter_leaves(&rule.when) {
            if let Some(expected_op) = op {
                if leaf.get("op").and_then(JsonValue::as_str) != Some(expected_op) {
                    continue;
                }
            }
            if let Some(expected_field) = field {
                if leaf.get("field").and_then(JsonValue::as_str) != Some(expected_field) {
                    continue;
                }
            }
            let Some(val) = leaf.get("value") else {
                continue;
            };
            if val.is_boolean() {
                continue;
            }
            if let Some(n) = val.as_f64() {
                return Some(n);
            }
        }
        None
    }

    pub fn load(
        config: &StudioConfig,
        overrides: Option<&BTreeMap<String, JsonValue>>,
        now: Option<DateTime<Utc>>,
    ) -> Result<Self, ConfigError> {
        let moment = now.unwrap_or_else(Utc::now);
        let mut warnings = config.warnings.clone();
        let known_ids: BTreeSet<&str> = config.rules.iter().map(|r| r.id.as_str()).collect();

        if let Some(ov_map) = overrides {
            for rule_id in ov_map.keys() {
                if !known_ids.contains(rule_id.as_str()) {
                    warnings.push(format!(
                        "override cho luật '{rule_id}' không tồn tại trong config/rules — bị bỏ qua (override chỉ đè luật đã khai báo; D-71)."
                    ));
                }
            }
        }

        let mut active = Vec::new();
        for orig_rule in &config.rules {
            let mut rule = orig_rule.clone();
            if let Some(ov_val) = overrides.and_then(|m| m.get(&rule.id)) {
                rule = Self::apply_override(rule, ov_val, &mut warnings)?;
            }
            if let Some(ref exp) = rule.expires_at {
                if is_expired(exp, moment) {
                    warnings.push(format!(
                        "luật {} đã expired ({exp}) nên bị bỏ qua — xoá khỏi {} hoặc gia hạn `expires_at` (PLATFORM_ARCHITECTURE §3.4).",
                        rule.id, rule.source
                    ));
                    continue;
                }
            }
            if !rule.enabled {
                continue;
            }
            active.push(rule);
        }
        Ok(Self::new(active, warnings))
    }

    fn apply_override(
        mut rule: RuleSpec,
        ov_val: &JsonValue,
        warnings: &mut Vec<String>,
    ) -> Result<RuleSpec, ConfigError> {
        let Some(ov_map) = ov_val.as_object() else {
            return Err(ConfigError::new(format!(
                "override cho luật '{}' phải là mapping (ví dụ `{{severity: log}}`). Cách sửa: sửa project_strategy để mỗi override là một mapping.",
                rule.id
            )));
        };
        let unknown: Vec<&str> = ov_map
            .keys()
            .filter(|k| !OVERRIDABLE_FIELDS.contains(&k.as_str()))
            .map(String::as_str)
            .collect();
        if !unknown.is_empty() {
            return Err(ConfigError::new(format!(
                "override cho luật '{}' có khoá không đè được: {unknown:?}. Cách sửa: chỉ dùng {OVERRIDABLE_FIELDS:?} (điều kiện `when` phải sửa trong config/rules).",
                rule.id
            )));
        }
        if rule.scope == "global" {
            warnings.push(format!(
                "luật {} có scope `global` — project override bị bỏ qua (chỉ sửa được bằng PR vào config/rules).",
                rule.id
            ));
            return Ok(rule);
        }

        if let Some(en_val) = ov_map.get("enabled") {
            let Some(enabled) = en_val.as_bool() else {
                return Err(ConfigError::new(format!(
                    "override '{}': `enabled` phải là true/false.",
                    rule.id
                )));
            };
            rule.enabled = enabled;
            if !enabled {
                warnings.push(format!(
                    "project override tắt luật {} (enabled: false) — ghi lại để truy vết (D-71).",
                    rule.id
                ));
            }
        }
        if let Some(sev_val) = ov_map.get("severity") {
            let sev = sev_val.as_str().unwrap_or("");
            if !SEVERITIES.contains(&sev) {
                return Err(ConfigError::new(format!(
                    "override '{}': severity {sev_val:?} không hợp lệ (hợp lệ: {SEVERITIES:?}).",
                    rule.id
                )));
            }
            if sev == "block" && rule.severity != "block" {
                warnings.push(format!(
                    "project override nâng luật {} lên `block` — cần PO duyệt (D-100).",
                    rule.id
                ));
            }
            rule.severity = sev.to_string();
        }
        if let Some(scope_val) = ov_map.get("scope") {
            let sc = scope_val.as_str().unwrap_or("");
            if !SCOPES.contains(&sc) {
                return Err(ConfigError::new(format!(
                    "override '{}': scope {scope_val:?} không hợp lệ (hợp lệ: {SCOPES:?}).",
                    rule.id
                )));
            }
            rule.scope = sc.to_string();
        }
        if let Some(stage_val) = ov_map.get("stage") {
            let stages: Vec<String> = match stage_val {
                JsonValue::String(s) if !s.trim().is_empty() => vec![s.trim().to_string()],
                JsonValue::Array(items) if !items.is_empty() => {
                    let mut out = Vec::with_capacity(items.len());
                    for item in items {
                        let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                            return Err(ConfigError::new(format!(
                                "override '{}': `stage` phải là chuỗi hoặc danh sách chuỗi.",
                                rule.id
                            )));
                        };
                        out.push(s.to_string());
                    }
                    out
                }
                _ => {
                    return Err(ConfigError::new(format!(
                        "override '{}': `stage` phải là chuỗi hoặc danh sách chuỗi.",
                        rule.id
                    )));
                }
            };
            rule.stage = stages;
        }
        if let Some(msg_val) = ov_map.get("message") {
            let Some(msg) = msg_val.as_str().filter(|s| !s.trim().is_empty()) else {
                return Err(ConfigError::new(format!(
                    "override '{}': `message` phải là chuỗi khác rỗng.",
                    rule.id
                )));
            };
            rule.message = msg.to_string();
        }
        if let Some(rat_val) = ov_map.get("rationale") {
            let Some(rat) = rat_val.as_str().filter(|s| !s.trim().is_empty()) else {
                return Err(ConfigError::new(format!(
                    "override '{}': `rationale` phải là chuỗi khác rỗng.",
                    rule.id
                )));
            };
            rule.rationale = rat.to_string();
        }
        if let Some(exp_val) = ov_map.get("expires_at") {
            let Some(exp) = exp_val.as_str().filter(|s| !s.trim().is_empty()) else {
                return Err(ConfigError::new(format!(
                    "override '{}': `expires_at` phải là chuỗi ngày ISO.",
                    rule.id
                )));
            };
            parse_expiry(exp)?;
            rule.expires_at = Some(exp.to_string());
        }
        Ok(rule)
    }

    pub fn evaluate(&self, stage: &str, context: &JsonValue) -> Vec<Finding> {
        let mut findings = Vec::new();
        for rule in &self.rules {
            if !rule.applies_to(stage) {
                continue;
            }
            let res = evaluate_condition(&rule.when, context);
            if !res.matched {
                continue;
            }
            let mut evidence = BTreeMap::new();
            evidence.insert("stage".to_string(), JsonValue::String(stage.to_string()));
            evidence.insert(
                "rule_file".to_string(),
                JsonValue::String(rule.source.clone()),
            );
            evidence.insert("scope".to_string(), JsonValue::String(rule.scope.clone()));
            evidence.insert(
                "matched".to_string(),
                JsonValue::Array(
                    res.evidence
                        .iter()
                        .cloned()
                        .map(JsonValue::Object)
                        .collect(),
                ),
            );
            findings.push(Finding {
                rule_id: rule.id.clone(),
                severity: rule.severity.clone(),
                message: render_message(&rule.message, &res.evidence),
                evidence,
            });
        }
        findings
    }
}

// ---------------------------------------------------------------------------
// Policy
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Policy {
    fail_on: Vec<String>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            fail_on: vec!["block".to_string()],
        }
    }
}

impl Policy {
    pub fn new(fail_on: &[&str]) -> Result<Self, ConfigError> {
        let unknown: Vec<&&str> = fail_on
            .iter()
            .filter(|s| severity_rank(s).is_none())
            .collect();
        if !unknown.is_empty() {
            return Err(ConfigError::new(format!(
                "Policy(fail_on=...) nhận severity không hợp lệ: {unknown:?}; hợp lệ: {SEVERITIES:?}"
            )));
        }
        Ok(Self {
            fail_on: fail_on.iter().map(|s| (*s).to_string()).collect(),
        })
    }

    pub fn fail_on(&self) -> &[String] {
        &self.fail_on
    }

    pub fn decide(&self, findings: &[Finding]) -> EvaluationResult {
        let mut blocking = Vec::new();
        let mut warnings = Vec::new();
        for f in findings {
            if self.fail_on.iter().any(|s| s == &f.severity) {
                blocking.push(f.clone());
            } else {
                warnings.push(f.clone());
            }
        }
        Decision {
            allow: blocking.is_empty(),
            blocking,
            warnings,
        }
    }
}

// ---------------------------------------------------------------------------
// Shared RuleSet cache
// ---------------------------------------------------------------------------

struct RuleSetCacheEntry {
    fingerprint: Fingerprint,
    rule_set: RuleSet,
}

fn ruleset_cache() -> &'static Mutex<HashMap<String, RuleSetCacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, RuleSetCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn clear_ruleset_cache() {
    if let Ok(mut guard) = ruleset_cache().lock() {
        guard.clear();
    }
}

pub fn load_rule_set(config_dir: Option<&Path>) -> Result<RuleSet, ConfigError> {
    let key_path = config_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(crate::config_loader::default_config_root);
    let resolved = fs::canonicalize(&key_path).unwrap_or(key_path);
    let cache_key = resolved.to_string_lossy().to_string();
    let fp = config_fingerprint(Some(&resolved));

    if let Ok(guard) = ruleset_cache().lock() {
        if let Some(entry) = guard.get(&cache_key) {
            if entry.fingerprint == fp {
                return Ok(entry.rule_set.clone());
            }
        }
    }

    let cfg = load_config(Some(&resolved))?;
    let rs = RuleSet::load(&cfg, None, None)?;
    if let Ok(mut guard) = ruleset_cache().lock() {
        guard.insert(
            cache_key,
            RuleSetCacheEntry {
                fingerprint: fp,
                rule_set: rs.clone(),
            },
        );
    }
    Ok(rs)
}

pub fn findings_to_messages(findings: &[Finding]) -> Vec<String> {
    findings
        .iter()
        .map(|f| format!("{} [{}]", f.message, f.rule_id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;
    use tempfile::TempDir;

    fn real_config() -> StudioConfig {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config");
        load_config(Some(&dir)).unwrap()
    }

    #[test]
    fn word_boundary_prevents_victorian_matching_victor() {
        let rs = RuleSet::load(&real_config(), None, None).unwrap();
        let prompt = "16:9 wide shot of a Victorian manor in moonlight, charcoal palette, STYLE LOCK: 2.5D dark comic-book illustration.";
        let findings = rs.evaluate("image", &json!({"prompt": prompt}));
        assert!(
            findings.is_empty(),
            "Victorian must not trigger CHAR-001: {findings:?}"
        );

        let findings_hit = rs.evaluate("image", &json!({"prompt": "Victor stands in a doorway."}));
        assert_eq!(findings_hit.len(), 1);
        assert_eq!(findings_hit[0].rule_id, "CHAR-001-reference-identity");
    }

    #[test]
    fn motion_max_chars_interpolates_observed_and_limit() {
        let rs = RuleSet::load(&real_config(), None, None).unwrap();
        let long_prompt = format!("slow camera {}", "a".repeat(5000));
        let findings = rs.evaluate("storyboard", &json!({"motion_prompt": long_prompt}));
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].rule_id, "MOTION-002-max-chars");
        assert!(findings[0].message.contains("5012"));
        assert!(findings[0].message.contains("5000"));

        let policy = Policy::default();
        let decision = policy.decide(&findings);
        assert!(!decision.allow);
        assert_eq!(decision.blocking.len(), 1);
    }

    #[test]
    fn motion_missing_camera_is_warn_only() {
        let rs = RuleSet::load(&real_config(), None, None).unwrap();
        let findings = rs.evaluate("storyboard", &json!({"motion_prompt": "a quiet hallway"}));
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].rule_id, "MOTION-001-camera-language");
        assert_eq!(findings[0].severity, "warn");
        let decision = Policy::default().decide(&findings);
        assert!(decision.allow);
        assert_eq!(decision.warnings.len(), 1);
    }

    #[test]
    fn threshold_reads_quality_pass_line() {
        let rs = RuleSet::load(&real_config(), None, None).unwrap();
        assert_eq!(
            rs.threshold(
                "QUALITY-001-pass-threshold",
                Some("numeric_lt"),
                Some("avg")
            ),
            Some(8.0)
        );
        let below = rs.evaluate("quality", &json!({"avg": 7.9}));
        assert_eq!(below.len(), 1);
        let at_pass = rs.evaluate("quality", &json!({"avg": 8.0}));
        assert!(at_pass.is_empty());
    }

    #[test]
    fn overrides_respect_global_scope_and_expiry() {
        let mut cfg = real_config();
        cfg.rules.push(RuleSpec {
            id: "GLOBAL-001".to_string(),
            stage: vec!["storyboard".to_string()],
            severity: "block".to_string(),
            rationale: "engine invariant".to_string(),
            message: "must not disable".to_string(),
            when: json!({"all_of": [{"op": "min_chars", "field": "x", "value": 1}]}),
            scope: "global".to_string(),
            enabled: true,
            expires_at: None,
            source: "test".to_string(),
        });
        cfg.rules.push(RuleSpec {
            id: "EXP-001".to_string(),
            stage: vec!["storyboard".to_string()],
            severity: "warn".to_string(),
            rationale: "temporary rule".to_string(),
            message: "expired".to_string(),
            when: json!({"all_of": [{"op": "min_chars", "field": "x", "value": 1}]}),
            scope: "project".to_string(),
            enabled: true,
            expires_at: Some("2026-01-10".to_string()),
            source: "test".to_string(),
        });

        let mut overrides = BTreeMap::new();
        overrides.insert("GLOBAL-001".to_string(), json!({"enabled": false}));
        overrides.insert(
            "MOTION-001-camera-language".to_string(),
            json!({"enabled": false}),
        );

        // On 2026-01-10 itself, date-only expiry is still active.
        let same_day = DateTime::parse_from_rfc3339("2026-01-10T23:59:59+00:00")
            .unwrap()
            .with_timezone(&Utc);
        let rs_active = RuleSet::load(&cfg, Some(&overrides), Some(same_day)).unwrap();
        assert!(rs_active.rule("GLOBAL-001").is_some());
        assert!(rs_active.rule("MOTION-001-camera-language").is_none());
        assert!(rs_active.rule("EXP-001").is_some());

        // Next day, expired rule is dropped.
        let next_day = DateTime::parse_from_rfc3339("2026-01-11T00:00:00+00:00")
            .unwrap()
            .with_timezone(&Utc);
        let rs_expired = RuleSet::load(&cfg, Some(&overrides), Some(next_day)).unwrap();
        assert!(rs_expired.rule("EXP-001").is_none());
        assert!(rs_expired.warnings().iter().any(|w| w.contains("expired")));
    }

    #[test]
    fn evaluates_all_ops_and_combinators() {
        let tmp = TempDir::new().unwrap();
        let file_path = tmp.path().join("sample.bin");
        fs::write(&file_path, vec![1u8; 64]).unwrap();
        let missing_path = tmp.path().join("nope.bin");

        let ops_cases = vec![
            (
                json!({"op": "contains_any", "field": "s", "tokens": ["foo"]}),
                json!({"s": "a foo b"}),
                true,
            ),
            (
                json!({"op": "contains_none", "field": "s", "tokens": ["foo"]}),
                json!({"s": "a bar b"}),
                true,
            ),
            (
                json!({"op": "missing_any_token", "field": "s", "tokens": ["foo"]}),
                json!({"s": "a foo"}),
                false,
            ),
            (
                json!({"op": "regex", "field": "s", "pattern": "^abc", "case_sensitive": true}),
                json!({"s": "ABC"}),
                false,
            ),
            (
                json!({"op": "regex_not", "field": "s", "pattern": "^abc"}),
                json!({"s": "xyz"}),
                true,
            ),
            (
                json!({"op": "min_chars", "field": "s", "value": 3}),
                json!({"s": "abc"}),
                true,
            ),
            (
                json!({"op": "max_chars", "field": "s", "value": 3}),
                json!({"s": "abc"}),
                true,
            ),
            (
                json!({"op": "min_chars_exceeded", "field": "s", "value": 3}),
                json!({"s": "abc"}),
                false,
            ),
            (
                json!({"op": "min_words", "field": "s", "value": 2}),
                json!({"s": "one two"}),
                true,
            ),
            (
                json!({"op": "max_words", "field": "s", "value": 2}),
                json!({"s": "one two three"}),
                false,
            ),
            (
                json!({"op": "numeric_gte", "field": "n", "value": 5}),
                json!({"n": 5}),
                true,
            ),
            (
                json!({"op": "numeric_lte", "field": "n", "value": 5}),
                json!({"n": 4.5}),
                true,
            ),
            (
                json!({"op": "numeric_lt", "field": "n", "value": 5}),
                json!({"n": 5}),
                false,
            ),
            (
                json!({"op": "numeric_gt", "field": "n", "value": 5}),
                json!({"n": 5.1}),
                true,
            ),
            (
                json!({"op": "enum_allowed", "field": "e", "allowed": ["a", "b"]}),
                json!({"e": "c"}),
                true,
            ),
            (
                json!({"op": "enum_allowed", "field": "e", "allowed": ["a", "b"]}),
                json!({"e": "a"}),
                false,
            ),
            (
                json!({"op": "file_exists", "field": "p"}),
                json!({"p": missing_path.to_string_lossy()}),
                true,
            ),
            (
                json!({"op": "file_exists", "field": "p"}),
                json!({"p": file_path.to_string_lossy()}),
                false,
            ),
            (
                json!({"op": "file_min_bytes", "field": "p", "value": 100}),
                json!({"p": file_path.to_string_lossy()}),
                true,
            ),
            (
                json!({"op": "file_min_bytes", "field": "p", "value": 32}),
                json!({"p": file_path.to_string_lossy()}),
                false,
            ),
            (
                json!({"not_": {"op": "numeric_gt", "field": "n", "value": 10}}),
                json!({"n": 5}),
                true,
            ),
        ];

        for (when, ctx, expect_match) in ops_cases {
            let res = evaluate_condition(&when, &ctx);
            assert_eq!(res.matched, expect_match, "when={when} ctx={ctx}");
        }
    }
}
