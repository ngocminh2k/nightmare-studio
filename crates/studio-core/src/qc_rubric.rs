//! Machine-readable form of the PO-approved creative-quality rubric (QC role).
//!
//! Mirrors `app/qc_rubric.py` (`docs/product/agents/qc.md` §4, D-75, D-92, D-149).
//! Note: `ROUTE_ROLES` includes `"acting_director"` (matching `app/agent_roles.py:QC_ROUTE_ROLES`).

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as JsonValue};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

pub const PASS_THRESHOLD: f64 = 8.0;
pub const EVIDENCE_THRESHOLD: f64 = 8.0;
pub const SCORE_STEP: f64 = 0.5;
pub const MIN_SCORE: f64 = 0.0;
pub const MAX_SCORE: f64 = 10.0;

pub const AXIS_KEYS: [&str; 5] = ["hook", "consistency", "visual", "pacing", "retention"];
pub const ROUTE_ROLES: [&str; 4] = ["narrator", "director", "acting_director", "artist"];

pub const DIMENSION_ROUTES: [(&str, &str); 11] = [
    ("hook", "narrator"),
    ("consistency", "narrator"),
    ("retention", "narrator"),
    ("narrative", "narrator"),
    ("canon", "narrator"),
    ("ending", "narrator"),
    ("pacing", "director"),
    ("shot_type", "director"),
    ("framing", "director"),
    ("visual", "artist"),
    ("image", "artist"),
];

fn evidence_tag_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\s*([a-z_]+)\s*:\s*")
            .unwrap_or_else(|e| panic!("invalid evidence regex: {e}"))
    })
}

fn round2(val: f64) -> f64 {
    (val * 100.0).round_ties_even() / 100.0
}

fn format_g(val: f64) -> String {
    if (val - val.trunc()).abs() < 1e-12 {
        format!("{}", val as i64)
    } else {
        format!("{val}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RubricAxis {
    Hook,
    Consistency,
    Visual,
    Pacing,
    Retention,
}

impl RubricAxis {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Hook => "hook",
            Self::Consistency => "consistency",
            Self::Visual => "visual",
            Self::Pacing => "pacing",
            Self::Retention => "retention",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail,
}

impl Verdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Axis {
    pub key: String,
    pub name: String,
    pub question: String,
    pub anchors: BTreeMap<i32, String>,
}

pub fn default_axes() -> Vec<Axis> {
    vec![
        Axis {
            key: "hook".to_string(),
            name: "Hook (3 giây đầu)".to_string(),
            question: "3 giây đầu có khiến người xem dừng lại không?".to_string(),
            anchors: BTreeMap::from([
                (10, "lời mở đầu tạo ra một câu hỏi/không khí cụ thể ngay lập tức".to_string()),
                (7, "có hook nhưng chung chung".to_string()),
                (4, "mở đầu lơ lửng, phải đợi 10s mới có gì".to_string()),
                (0, "không có gì".to_string()),
            ]),
        },
        Axis {
            key: "consistency".to_string(),
            name: "Nhất quán & trí nhớ".to_string(),
            question: "Tập này có mâu thuẫn với canon/digest của các tập trước không? Nhân vật có hành xử đúng với những gì đã trải qua không?".to_string(),
            anchors: BTreeMap::from([
                (10, "không mâu thuẫn, có cảm giác \"nhân vật này đã sống qua những chuyện đó\"".to_string()),
                (7, "1 chi tiết lệch nhẹ".to_string()),
                (4, "1 sự kiện đã xảy ra bị phủ nhận/vô lý".to_string()),
                (0, "mâu thuẫn nặng".to_string()),
            ]),
        },
        Axis {
            key: "visual".to_string(),
            name: "Hình ảnh & sự rõ".to_string(),
            question: "Người xem có hiểu đang xem gì không? Nhân vật có đúng như bộ nhân vật Project không? Khung hình có bị rối không?".to_string(),
            anchors: BTreeMap::from([
                (10, "rõ, đúng nhân vật, có chiều sâu".to_string()),
                (7, "rõ nhưng generic".to_string()),
                (4, "khó đọc hoặc sai ngoại hình".to_string()),
                (0, "không hiểu đang xem gì".to_string()),
            ]),
        },
        Axis {
            key: "pacing".to_string(),
            name: "Nhịp (pacing)".to_string(),
            question: "Có nhịp thở không? Có cảnh tĩnh lặng cần thiết không, hay tất cả đều ồn ào?".to_string(),
            anchors: BTreeMap::from([
                (10, "nhịp đúng, có khoảng lặng đúng chỗ, không cảnh nào bị cắt vội".to_string()),
                (7, "nhịp ổn nhưng đều đều".to_string()),
                (4, "hoặc quá nhanh hoặc nhàm".to_string()),
                (0, "lộn xộn".to_string()),
            ]),
        },
        Axis {
            key: "retention".to_string(),
            name: "Khả năng giữ chân".to_string(),
            question: "Người xem có lý do ở lại tới cuối không? Có đoạn nào thừa không? Kết có closure hoặc dangling hook đủ mạnh không?".to_string(),
            anchors: BTreeMap::from([
                (10, "muốn xem tiếp, kết đắt".to_string()),
                (7, "ổn, kết hơi nhạt".to_string()),
                (4, "có đoạn thừa rõ".to_string()),
                (0, "bỏ dở không tiếc".to_string()),
            ]),
        },
    ]
}

/// Resolve project rubric axes overriding only declared axes (D-149).
pub fn project_axes(strategy: Option<&JsonValue>) -> Result<Vec<Axis>, String> {
    let base = default_axes();
    let Some(axes_block) = strategy
        .and_then(JsonValue::as_object)
        .and_then(|s| s.get("qc_rubric"))
        .and_then(JsonValue::as_object)
        .and_then(|r| r.get("axes"))
        .and_then(JsonValue::as_object)
    else {
        return Ok(base);
    };

    let valid: BTreeSet<&str> = AXIS_KEYS.into_iter().collect();
    let mut unknown: Vec<&str> = axes_block
        .keys()
        .filter(|k| !valid.contains(k.as_str()))
        .map(String::as_str)
        .collect();
    unknown.sort();
    if !unknown.is_empty() {
        let mut allowed: Vec<&str> = AXIS_KEYS.to_vec();
        allowed.sort();
        return Err(format!(
            "qc_rubric của project khai báo trục không có: {unknown:?}. Trục hợp lệ: {allowed:?}."
        ));
    }

    let mut resolved = Vec::with_capacity(base.len());
    for mut axis in base {
        if let Some(block) = axes_block.get(&axis.key).and_then(JsonValue::as_object) {
            if let Some(name) = block
                .get("name")
                .and_then(JsonValue::as_str)
                .filter(|s| !s.is_empty())
            {
                axis.name = name.to_string();
            }
            if let Some(q) = block
                .get("question")
                .and_then(JsonValue::as_str)
                .filter(|s| !s.is_empty())
            {
                axis.question = q.to_string();
            }
            if let Some(anchors_raw) = block.get("anchors").and_then(JsonValue::as_object) {
                for (score_key, text_val) in anchors_raw {
                    if let Ok(score_int) = score_key.parse::<i32>() {
                        let txt = text_val
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| text_val.to_string());
                        axis.anchors.insert(score_int, txt);
                    }
                }
            }
        }
        resolved.push(axis);
    }
    Ok(resolved)
}

pub fn project_axis_keys(strategy: Option<&JsonValue>) -> Result<Vec<String>, String> {
    Ok(project_axes(strategy)?.into_iter().map(|a| a.key).collect())
}

pub fn project_axis_anchors(
    strategy: Option<&JsonValue>,
) -> Result<BTreeMap<String, BTreeMap<i32, String>>, String> {
    Ok(project_axes(strategy)?
        .into_iter()
        .map(|a| (a.key, a.anchors))
        .collect())
}

pub fn route_for_dimension(dimension: &str) -> Result<&'static str, String> {
    for (dim, role) in DIMENSION_ROUTES {
        if dim == dimension {
            return Ok(role);
        }
    }
    let mut known: Vec<&str> = DIMENSION_ROUTES.iter().map(|(d, _)| *d).collect();
    known.sort();
    Err(format!(
        "unknown dimension '{dimension}'; expected one of {known:?}"
    ))
}

fn is_half_step(value: f64) -> bool {
    let doubled = value * 2.0;
    (doubled - doubled.round()).abs() < 1e-9
}

fn is_json_number(val: &JsonValue) -> Option<f64> {
    if val.is_boolean() {
        return None;
    }
    val.as_f64().filter(|v| v.is_finite())
}

pub fn overall_score(
    scores: &BTreeMap<String, f64>,
    axis_keys: Option<&[&str]>,
) -> Result<f64, String> {
    let keys: Vec<&str> = axis_keys
        .map(|k| k.to_vec())
        .unwrap_or_else(|| AXIS_KEYS.to_vec());
    let missing: Vec<&str> = keys
        .iter()
        .copied()
        .filter(|k| !scores.contains_key(*k))
        .collect();
    if !missing.is_empty() {
        return Err(format!("missing axis score(s): {}", missing.join(", ")));
    }
    let total: f64 = keys.iter().map(|k| scores[*k]).sum();
    Ok(round2(total / keys.len() as f64))
}

fn evidence_by_axis<'a>(evidence: &'a [String]) -> (Vec<&'a str>, BTreeMap<&'a str, Vec<&'a str>>) {
    let mut untagged = Vec::new();
    let mut tagged: BTreeMap<&'a str, Vec<&'a str>> = BTreeMap::new();
    let re = evidence_tag_regex();
    for item in evidence {
        if let Some(caps) = re.captures(item) {
            if let Some(tag) = caps.get(1).map(|m| m.as_str()) {
                if AXIS_KEYS.contains(&tag) {
                    tagged.entry(tag).or_default().push(item.as_str());
                    continue;
                }
            }
        }
        untagged.push(item.as_str());
    }
    (untagged, tagged)
}

pub fn missing_evidence_requirements(
    scores: &BTreeMap<String, f64>,
    evidence: &[String],
) -> Vec<String> {
    let (untagged, tagged) = evidence_by_axis(evidence);
    let mut missing = Vec::new();
    for key in AXIS_KEYS {
        let Some(&score) = scores.get(key) else {
            continue;
        };
        if score >= EVIDENCE_THRESHOLD {
            continue;
        }
        if !untagged.is_empty() || tagged.get(key).is_some_and(|v| !v.is_empty()) {
            continue;
        }
        missing.push(key.to_string());
    }
    missing
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FailingScene {
    pub scene_number: i64,
    pub dimension: String,
    pub score: f64,
    pub reason: String,
    pub route_to: String,
}

impl FailingScene {
    pub fn to_json(&self) -> JsonValue {
        json!({
            "scene_number": self.scene_number,
            "dimension": self.dimension,
            "score": self.score,
            "reason": self.reason,
            "route_to": self.route_to,
        })
    }

    pub fn from_json(payload: &JsonValue) -> Result<Self, String> {
        let obj = payload
            .as_object()
            .ok_or_else(|| format!("invalid failing scene {payload}"))?;
        let scene_number = obj
            .get("scene_number")
            .and_then(|v| if v.is_boolean() { None } else { v.as_i64() })
            .ok_or_else(|| format!("invalid failing scene {payload}: missing scene_number"))?;
        let dimension = obj
            .get("dimension")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("invalid failing scene {payload}: missing dimension"))?
            .to_string();
        let score = obj
            .get("score")
            .and_then(is_json_number)
            .ok_or_else(|| format!("invalid failing scene {payload}: missing score"))?;
        let reason = obj
            .get("reason")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("invalid failing scene {payload}: missing reason"))?
            .to_string();
        let route_to = obj
            .get("route_to")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("invalid failing scene {payload}: missing route_to"))?
            .to_string();
        Ok(Self {
            scene_number,
            dimension,
            score,
            reason,
            route_to,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RubricVerdict {
    pub episode_id: String,
    pub scores: BTreeMap<String, f64>,
    pub overall: f64,
    pub verdict: String,
    pub failing_scenes: Vec<FailingScene>,
    pub evidence: Vec<String>,
}

impl RubricVerdict {
    pub fn to_json(&self) -> JsonValue {
        json!({
            "episode_id": self.episode_id,
            "scores": self.scores,
            "overall": self.overall,
            "verdict": self.verdict,
            "failing_scenes": self.failing_scenes.iter().map(FailingScene::to_json).collect::<Vec<_>>(),
            "evidence": self.evidence,
        })
    }

    pub fn from_json(payload: &JsonValue) -> Result<Self, String> {
        assert_valid_verdict(payload)?;
        let obj = payload
            .as_object()
            .ok_or_else(|| "verdict payload must be a JSON object".to_string())?;
        let mut scores = BTreeMap::new();
        if let Some(sc_map) = obj.get("scores").and_then(JsonValue::as_object) {
            for key in AXIS_KEYS {
                if let Some(num) = sc_map.get(key).and_then(is_json_number) {
                    scores.insert(key.to_string(), num);
                }
            }
        }
        let mut failing_scenes = Vec::new();
        if let Some(arr) = obj.get("failing_scenes").and_then(JsonValue::as_array) {
            for item in arr {
                failing_scenes.push(FailingScene::from_json(item)?);
            }
        }
        let evidence = obj
            .get("evidence")
            .and_then(JsonValue::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(JsonValue::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            episode_id: obj
                .get("episode_id")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string(),
            scores,
            overall: obj.get("overall").and_then(is_json_number).unwrap_or(0.0),
            verdict: obj
                .get("verdict")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string(),
            failing_scenes,
            evidence,
        })
    }
}

/// Return list of rubric violations (empty == valid).
pub fn validate_verdict(payload: &JsonValue, axis_keys: Option<&[&str]>) -> Vec<String> {
    let mut violations = Vec::new();
    let keys: Vec<&str> = axis_keys
        .map(|k| k.to_vec())
        .unwrap_or_else(|| AXIS_KEYS.to_vec());

    let Some(obj) = payload.as_object() else {
        return vec!["verdict payload must be a JSON object".to_string()];
    };

    let ep_ok = obj
        .get("episode_id")
        .and_then(JsonValue::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if !ep_ok {
        violations.push("episode_id is required and must be a non-empty string".to_string());
    }

    let scores_map = match obj.get("scores").and_then(JsonValue::as_object) {
        Some(m) => Some(m),
        None => {
            violations
                .push("scores is required and must be an object of the 5 axis keys".to_string());
            None
        }
    };

    let mut usable_scores = BTreeMap::new();
    if let Some(scores) = scores_map {
        for key in scores.keys() {
            if !keys.contains(&key.as_str()) {
                violations.push(format!(
                    "unknown axis '{key}'; expected one of {}",
                    keys.join(", ")
                ));
            }
        }
        for key in &keys {
            let Some(val) = scores.get(*key) else {
                violations.push(format!("missing axis '{key}' in scores"));
                continue;
            };
            let Some(score) = is_json_number(val) else {
                violations.push(format!("score for axis '{key}' must be a number"));
                continue;
            };
            usable_scores.insert((*key).to_string(), score);
            if !(MIN_SCORE..=MAX_SCORE).contains(&score) {
                violations.push(format!(
                    "score for axis '{key}' must be within {}-{}",
                    format_g(MIN_SCORE),
                    format_g(MAX_SCORE)
                ));
            } else if !is_half_step(score) {
                violations.push(format!(
                    "score for axis '{key}' must be an integer or a multiple of 0.5"
                ));
            }
        }
    } else {
        for key in &keys {
            violations.push(format!("missing axis '{key}' in scores"));
        }
    }

    let overall_opt = obj.get("overall").and_then(is_json_number);
    match overall_opt {
        None => violations.push("overall is required and must be a number".to_string()),
        Some(overall) => {
            if usable_scores.len() == keys.len() {
                if let Ok(expected) = overall_score(&usable_scores, Some(&keys)) {
                    if (round2(overall) - expected).abs() > 1e-9 {
                        violations.push(format!(
                            "overall {} does not match the average of the 5 axes ({})",
                            format_g(overall),
                            format_g(expected)
                        ));
                    }
                }
            }
        }
    }

    let verdict_opt = obj.get("verdict").and_then(JsonValue::as_str);
    match verdict_opt {
        Some("pass") | Some("fail") => {
            let verdict = verdict_opt.unwrap_or("");
            if let Some(overall) = overall_opt {
                let expected = if overall >= PASS_THRESHOLD {
                    Verdict::Pass.as_str()
                } else {
                    Verdict::Fail.as_str()
                };
                if verdict != expected {
                    violations.push(format!(
                        "verdict '{verdict}' is inconsistent with overall {} (pass requires overall >= {})",
                        format_g(overall),
                        format_g(PASS_THRESHOLD)
                    ));
                }
            }
        }
        _ => violations.push("verdict must be one of pass, fail".to_string()),
    }

    let failing_scenes_slice = match obj.get("failing_scenes").and_then(JsonValue::as_array) {
        Some(arr) => arr.as_slice(),
        None => {
            violations.push("failing_scenes is required and must be a list".to_string());
            &[]
        }
    };

    for (idx, scene) in failing_scenes_slice.iter().enumerate() {
        let Some(sc_obj) = scene.as_object() else {
            violations.push(format!("failing_scenes[{idx}] must be an object"));
            continue;
        };
        let dim_ok = sc_obj
            .get("dimension")
            .and_then(JsonValue::as_str)
            .is_some_and(|d| keys.contains(&d));
        if !dim_ok {
            violations.push(format!(
                "failing_scenes[{idx}].dimension {:?} is not one of the 5 rubric axes",
                sc_obj.get("dimension")
            ));
        }
        let route_ok = sc_obj
            .get("route_to")
            .and_then(JsonValue::as_str)
            .is_some_and(|r| ROUTE_ROLES.contains(&r));
        if !route_ok {
            violations.push(format!(
                "failing_scenes[{idx}].route_to {:?} must be one of {}",
                sc_obj.get("route_to"),
                ROUTE_ROLES.join(", ")
            ));
        }
        if sc_obj.get("score").and_then(is_json_number).is_none() {
            violations.push(format!("failing_scenes[{idx}].score must be a number"));
        }
        let num_ok = sc_obj
            .get("scene_number")
            .is_some_and(|v| !v.is_boolean() && v.as_i64().is_some());
        if !num_ok {
            violations.push(format!(
                "failing_scenes[{idx}].scene_number must be an integer"
            ));
        }
        let reason_ok = sc_obj
            .get("reason")
            .and_then(JsonValue::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !reason_ok {
            violations.push(format!("failing_scenes[{idx}].reason is required"));
        }
    }

    let evidence_vec: Vec<String> = match obj.get("evidence").and_then(JsonValue::as_array) {
        Some(arr) if arr.iter().all(JsonValue::is_string) => arr
            .iter()
            .filter_map(JsonValue::as_str)
            .map(str::to_string)
            .collect(),
        _ => {
            violations.push("evidence is required and must be a list of strings".to_string());
            Vec::new()
        }
    };

    for key in missing_evidence_requirements(&usable_scores, &evidence_vec) {
        violations.push(format!(
            "axis '{key}' is scored below {} but has no supporting evidence",
            format_g(EVIDENCE_THRESHOLD)
        ));
    }

    if verdict_opt == Some("fail") && failing_scenes_slice.is_empty() {
        violations.push(
            "a 'fail' verdict must name at least one failing scene in failing_scenes".to_string(),
        );
    }
    if verdict_opt == Some("pass") {
        for (idx, scene) in failing_scenes_slice.iter().enumerate() {
            if let Some(score) = scene.get("score").and_then(is_json_number) {
                if score < EVIDENCE_THRESHOLD {
                    violations.push(format!(
                        "a 'pass' verdict must not list failing_scenes[{idx}] scored below {}",
                        format_g(EVIDENCE_THRESHOLD)
                    ));
                }
            }
        }
    }

    violations
}

pub fn assert_valid_verdict(payload: &JsonValue) -> Result<(), String> {
    let violations = validate_verdict(payload, None);
    if violations.is_empty() {
        Ok(())
    } else {
        Err(format!("invalid QC verdict: {}", violations.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_roles_includes_acting_director() {
        assert!(ROUTE_ROLES.contains(&"acting_director"));
        assert_eq!(route_for_dimension("hook").unwrap(), "narrator");
        assert_eq!(route_for_dimension("pacing").unwrap(), "director");
        assert_eq!(route_for_dimension("visual").unwrap(), "artist");
        assert!(route_for_dimension("bogus").is_err());
    }

    #[test]
    fn validates_passing_and_failing_verdicts_with_evidence_rule() {
        let pass = json!({
            "episode_id": "ep-1",
            "scores": {"hook": 8.5, "consistency": 8.0, "visual": 8.0, "pacing": 8.0, "retention": 8.5},
            "overall": 8.2,
            "verdict": "pass",
            "failing_scenes": [],
            "evidence": [],
        });
        assert!(validate_verdict(&pass, None).is_empty());
        assert_eq!(RubricVerdict::from_json(&pass).unwrap().overall, 8.2);

        let bad_step = json!({
            "episode_id": "ep-1",
            "scores": {"hook": 8.3, "consistency": 8.0, "visual": 8.0, "pacing": 8.0, "retention": 8.0},
            "overall": 8.06,
            "verdict": "pass",
            "failing_scenes": [],
            "evidence": [],
        });
        let errs = validate_verdict(&bad_step, None);
        assert!(errs.iter().any(|e| e.contains("multiple of 0.5")));

        let fail_no_evidence = json!({
            "episode_id": "ep-1",
            "scores": {"hook": 6.5, "consistency": 8.0, "visual": 8.0, "pacing": 8.0, "retention": 8.0},
            "overall": 7.7,
            "verdict": "fail",
            "failing_scenes": [{
                "scene_number": 1,
                "dimension": "hook",
                "score": 6.5,
                "reason": "slow opening",
                "route_to": "acting_director",
            }],
            "evidence": ["visual: unrelated note"],
        });
        let errs = validate_verdict(&fail_no_evidence, None);
        assert!(
            errs.iter().any(|e| e.contains("no supporting evidence")),
            "got {errs:?}"
        );

        let fail_valid = json!({
            "episode_id": "ep-1",
            "scores": {"hook": 6.5, "consistency": 8.0, "visual": 8.0, "pacing": 8.0, "retention": 8.0},
            "overall": 7.7,
            "verdict": "fail",
            "failing_scenes": [{
                "scene_number": 1,
                "dimension": "hook",
                "score": 6.5,
                "reason": "slow opening",
                "route_to": "acting_director",
            }],
            "evidence": ["hook: scene 1 starts with exposition"],
        });
        assert!(validate_verdict(&fail_valid, None).is_empty());
    }

    #[test]
    fn project_axes_override_and_reject_unknown() {
        let strategy = json!({
            "qc_rubric": {
                "axes": {
                    "hook": {"question": "Custom hook question?", "anchors": {"10": "instant chill"}}
                }
            }
        });
        let axes = project_axes(Some(&strategy)).unwrap();
        let hook = axes.iter().find(|a| a.key == "hook").unwrap();
        assert_eq!(hook.question, "Custom hook question?");
        assert_eq!(hook.anchors.get(&10).unwrap(), "instant chill");

        let bad = json!({"qc_rubric": {"axes": {"made_up": {}}}});
        assert!(project_axes(Some(&bad)).unwrap_err().contains("made_up"));
    }
}
