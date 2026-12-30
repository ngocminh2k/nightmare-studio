//! SystemOne pacing, framing, and transition decision helpers.
//!
//! Mirrors `app/systemone.py`.
//! Pacing/framing vocabulary and decision tables live in `config/prompt/pacing_keywords.yaml` (D-96).

use crate::config_loader::{load_config, StudioConfig};
use anyhow::Result;
use regex::Regex;
use serde_json::{json, Map as JsonMap, Value as JsonValue};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::OnceLock;

pub const DEFAULT_SYSTEMONE_MODEL: &str = "openrouter/typesafe/jev-1.13";
pub const SYSTEMONE_MODEL_CANDIDATES: [&str; 2] =
    ["openrouter/typesafe/jev-1.13", "oc/jev-1.13-free"];
pub const SYSTEMONE_COOLDOWN_SECONDS: f64 = 600.0;

pub const VALID_SHOT_TYPES: [&str; 3] =
    ["close_up_detail", "wide_establishing", "character_portrait"];
pub const VALID_TRANSITIONS: [&str; 3] = ["cut", "dissolve", "fade_black"];

fn alpha_word_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[a-z]+").unwrap_or_else(|e| panic!("invalid word regex: {e}")))
}

fn round2(val: f64) -> f64 {
    (val * 100.0).round_ties_even() / 100.0
}

/// Interface for SystemOne decision evaluators (deterministic or remote 9Router client).
pub trait SystemOneClient: Send + Sync {
    fn evaluate(&self, state: &JsonValue, questions: &JsonValue) -> Result<JsonValue>;
}

/// Predictable offline evaluator driven strictly by `config/prompt/pacing_keywords.yaml`.
#[derive(Debug, Clone, Default)]
pub struct DeterministicSystemOneClient {
    config_dir: Option<PathBuf>,
    config: Option<StudioConfig>,
}

impl DeterministicSystemOneClient {
    pub fn new(config_dir: Option<PathBuf>) -> Self {
        Self {
            config_dir,
            config: None,
        }
    }

    pub fn from_config(config: StudioConfig) -> Self {
        Self {
            config_dir: None,
            config: Some(config),
        }
    }

    fn resolve_config(&self) -> Result<StudioConfig> {
        if let Some(ref cfg) = self.config {
            return Ok(cfg.clone());
        }
        Ok(load_config(self.config_dir.as_deref())?)
    }

    /// Whole-word match only (`[a-z]+`), matching Python `systemone._words()`.
    pub fn has_words(text: &str, keywords: &[&str]) -> bool {
        let lower = text.to_lowercase();
        let tokens: BTreeSet<&str> = alpha_word_regex()
            .find_iter(&lower)
            .map(|m| m.as_str())
            .collect();
        keywords.iter().any(|k| tokens.contains(k))
    }
}

fn is_truthy(val: Option<&JsonValue>) -> bool {
    match val {
        None | Some(JsonValue::Null) => false,
        Some(JsonValue::Bool(b)) => *b,
        Some(JsonValue::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(JsonValue::String(s)) => !s.is_empty(),
        Some(JsonValue::Array(a)) => !a.is_empty(),
        Some(JsonValue::Object(m)) => !m.is_empty(),
    }
}

impl SystemOneClient for DeterministicSystemOneClient {
    fn evaluate(&self, state: &JsonValue, questions: &JsonValue) -> Result<JsonValue> {
        let cfg = self.resolve_config()?;
        let text = if let Some(s) = state.as_str() {
            s.to_string()
        } else if let Some(obj) = state.as_object() {
            obj.get("narration")
                .or_else(|| obj.get("current_scene"))
                .and_then(JsonValue::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| state.to_string())
        } else {
            state.to_string()
        };

        let mut answers = JsonMap::new();
        if let Some(q_map) = questions.as_object() {
            for (q_id, q_spec) in q_map {
                if q_id == "transition" && state.is_object() && !is_truthy(state.get("next_scene"))
                {
                    let no_next = cfg
                        .pacing_keywords
                        .scalar_decision("no_next_scene")
                        .cloned()
                        .unwrap_or_else(|| JsonValue::String("fade_black".to_string()));
                    answers.insert(q_id.clone(), no_next);
                    continue;
                }
                match cfg.pacing_keywords.decide(q_id, &text) {
                    Ok(val) => {
                        answers.insert(q_id.clone(), val);
                    }
                    Err(_) => {
                        answers.insert(
                            q_id.clone(),
                            q_spec.get("default").cloned().unwrap_or(JsonValue::Null),
                        );
                    }
                }
            }
        }
        Ok(JsonValue::Object(answers))
    }
}

fn extract_score(val: Option<&JsonValue>) -> f64 {
    match val {
        Some(JsonValue::Object(map)) => map
            .get("score")
            .or_else(|| map.get("value"))
            .and_then(JsonValue::as_f64)
            .unwrap_or(2.0),
        Some(JsonValue::Number(n)) => n.as_f64().unwrap_or(2.0),
        Some(JsonValue::String(s)) => s.trim().parse::<f64>().unwrap_or(2.0),
        _ => 2.0,
    }
}

fn extract_choice<'a>(val: Option<&'a JsonValue>, fallback: &'a str) -> String {
    match val {
        Some(JsonValue::Object(map)) => map
            .get("choice")
            .or_else(|| map.get("value"))
            .and_then(JsonValue::as_str)
            .unwrap_or(fallback)
            .to_string(),
        Some(JsonValue::String(s)) => s.clone(),
        _ => fallback.to_string(),
    }
}

fn shot_duration_question() -> JsonValue {
    json!({
        "type": "score",
        "levels": 5,
        "instructions": "Score how fast this beat should play.",
        "criteria": [
            "Sudden violent action, physical shock, panic, or rapid movement",
            "Tense immediate exchange or sharp revelation",
            "Standard investigative narrative or deliberate dialogue",
            "Creeping mystery, slow environmental observation, rising tension",
            "Lingering uncanny stillness, dead silence, motionless dread, or atmospheric horror"
        ],
        "description": "Pacing score for shot duration (0=fast action 4s to 4=slow dread 8s)"
    })
}

fn shot_type_question() -> JsonValue {
    json!({
        "type": "choice",
        "choices": VALID_SHOT_TYPES,
        "instructions": "Pick the framing that best serves the beat.",
        "criteria": {
            "close_up_detail": "Focus on small props, fingers, rings, keys, notes, or specific objects",
            "wide_establishing": "Broad view of location, buildings, foggy streets, empty rooms, landscape",
            "character_portrait": "Focus on a person face, expression, psychological reaction, cold stare"
        },
        "description": "Framing choice for horror scene composition"
    })
}

fn transition_question() -> JsonValue {
    json!({
        "type": "choice",
        "choices": VALID_TRANSITIONS,
        "instructions": "Pick the transition that best serves the beat.",
        "criteria": {
            "cut": "Abrupt shift, sudden shock, immediate continuation of action",
            "dissolve": "Gradual psychological blend, eerie lingering passage of time, atmospheric mood",
            "fade_black": "Complete visual cutoff, terminal silence, end of sequence or blackout"
        },
        "description": "Visual transition between horror scenes"
    })
}

/// Evaluate narration pacing and clamp duration to `4.0..=8.0` seconds.
pub fn calculate_shot_duration(client: &dyn SystemOneClient, narration: &str) -> Result<f64> {
    let questions = json!({ "shot_duration": shot_duration_question() });
    let result = client.evaluate(&JsonValue::String(narration.to_string()), &questions)?;
    let score = extract_score(result.get("shot_duration"));
    Ok(round2(4.0 + score).clamp(4.0, 8.0))
}

/// Classify visual framing among `close_up_detail`, `wide_establishing`, `character_portrait`.
pub fn classify_shot_type(client: &dyn SystemOneClient, narration: &str) -> Result<String> {
    let questions = json!({ "shot_type": shot_type_question() });
    let result = client.evaluate(&JsonValue::String(narration.to_string()), &questions)?;
    let choice = extract_choice(result.get("shot_type"), "wide_establishing");
    if VALID_SHOT_TYPES.contains(&choice.as_str()) {
        Ok(choice)
    } else {
        Ok("wide_establishing".to_string())
    }
}

/// Decide visual transition among `cut`, `dissolve`, `fade_black`.
pub fn decide_scene_transition(
    client: &dyn SystemOneClient,
    current_scene: &str,
    next_scene: &str,
) -> Result<String> {
    let state = json!({
        "current_scene": current_scene,
        "next_scene": next_scene,
    });
    let questions = json!({ "transition": transition_question() });
    let result = client.evaluate(&state, &questions)?;
    let choice = extract_choice(result.get("transition"), "cut");
    if VALID_TRANSITIONS.contains(&choice.as_str()) {
        Ok(choice)
    } else {
        Ok("cut".to_string())
    }
}

/// Evaluate duration (`4.0..=8.0`), shot type, and transition in one unified SystemOne call.
pub fn evaluate_scene_director(
    client: &dyn SystemOneClient,
    narration: &str,
    next_narration: &str,
) -> Result<(f64, String, String)> {
    let state = json!({
        "current_scene": narration,
        "next_scene": next_narration,
    });
    let questions = json!({
        "shot_duration": shot_duration_question(),
        "shot_type": shot_type_question(),
        "transition": transition_question(),
    });
    let result = client.evaluate(&state, &questions)?;

    let score = extract_score(result.get("shot_duration"));
    let duration = round2(4.0 + score).clamp(4.0, 8.0);

    let raw_shot = extract_choice(result.get("shot_type"), "wide_establishing");
    let shot_type = if VALID_SHOT_TYPES.contains(&raw_shot.as_str()) {
        raw_shot
    } else {
        "wide_establishing".to_string()
    };

    let raw_trans = extract_choice(result.get("transition"), "cut");
    let transition = if VALID_TRANSITIONS.contains(&raw_trans.as_str()) {
        raw_trans
    } else {
        "cut".to_string()
    };

    Ok((duration, shot_type, transition))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn real_client() -> DeterministicSystemOneClient {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config");
        DeterministicSystemOneClient::new(Some(dir))
    }

    struct ExtremeScoreClient(f64);
    impl SystemOneClient for ExtremeScoreClient {
        fn evaluate(&self, _state: &JsonValue, _questions: &JsonValue) -> Result<JsonValue> {
            Ok(json!({
                "shot_duration": {"score": self.0},
                "shot_type": {"choice": "invalid"},
                "transition": {"choice": "invalid"}
            }))
        }
    }

    #[test]
    fn deterministic_pacing_framing_and_transition() {
        let client = real_client();
        assert_eq!(
            calculate_shot_duration(&client, "The door snapped shut!").unwrap(),
            4.0
        );
        assert_eq!(
            calculate_shot_duration(&client, "Dead silence surrounded the doll.").unwrap(),
            8.0
        );
        assert_eq!(
            calculate_shot_duration(&client, "We drove north.").unwrap(),
            6.0
        );

        assert_eq!(
            classify_shot_type(&client, "His face froze in shadow.").unwrap(),
            "character_portrait"
        );
        assert_eq!(
            classify_shot_type(&client, "A rusted key rested on the table.").unwrap(),
            "close_up_detail"
        );
        assert_eq!(
            classify_shot_type(&client, "The empty hallway stretched ahead.").unwrap(),
            "wide_establishing"
        );
        // "drowned eyes" must not match "eye" (whole-word matching).
        assert_eq!(
            classify_shot_type(&client, "The house had drowned eyes.").unwrap(),
            "wide_establishing"
        );

        assert_eq!(
            decide_scene_transition(&client, "Dead silence.", "").unwrap(),
            "fade_black"
        );
        assert_eq!(
            decide_scene_transition(&client, "He stared in silence.", "Next.").unwrap(),
            "dissolve"
        );
        assert_eq!(
            decide_scene_transition(&client, "It snapped forward.", "Next.").unwrap(),
            "cut"
        );

        let (dur, shot, trans) =
            evaluate_scene_director(&client, "She stared at the silence.", "").unwrap();
        assert_eq!(dur, 8.0);
        assert_eq!(shot, "wide_establishing");
        assert_eq!(trans, "fade_black");
    }

    #[test]
    fn clamps_duration_to_four_through_eight_seconds() {
        assert_eq!(
            calculate_shot_duration(&ExtremeScoreClient(-5.0), "x").unwrap(),
            4.0
        );
        assert_eq!(
            calculate_shot_duration(&ExtremeScoreClient(12.0), "x").unwrap(),
            8.0
        );
        let (dur, shot, trans) =
            evaluate_scene_director(&ExtremeScoreClient(99.0), "x", "y").unwrap();
        assert_eq!(dur, 8.0);
        assert_eq!(shot, "wide_establishing");
        assert_eq!(trans, "cut");
    }
}
