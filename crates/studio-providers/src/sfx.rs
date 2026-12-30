//! SFX catalog discovery, LLM cue planning, and VoiceStudio MOSS-SoundEffect-v2.0 generation.
//!
//! Mirrors the discovery/planning/HTTP parts of `app/sfx_mixer.py`.
//! Actual FFmpeg audio mixing lives in `studio_media::audio_sync::mix_sfx_and_bgm_onto_track`.

use crate::adapters::base::{
    build_http_client, classify_http_status, http_get, http_get_json, safe_endpoint,
};
use crate::contracts::{ProviderError, ProviderResult, StructuredLlmBridge};
use base64::Engine;
use regex::Regex;
use reqwest::header::{HeaderValue, CONTENT_TYPE};
use serde_json::{json, Value as JsonValue};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use studio_core::config_loader::strip_url_credentials;
use studio_media::audio_sync::SfxCatalogEntry;

pub const DEFAULT_SFX_DIR: &str = "data/assets/sfx";
pub const DEFAULT_VOICE_STUDIO_URL: &str = "http://127.0.0.1:3900";
const AUDIO_EXTENSIONS: [&str; 5] = ["mp3", "wav", "ogg", "flac", "m4a"];

fn slug_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[^a-z0-9]+").unwrap_or_else(|e| panic!("slug regex: {e}")))
}

fn slugify(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let replaced = slug_regex().replace_all(&lower, "_");
    let trimmed = replaced.trim_matches('_');
    let capped: String = trimmed.chars().take(64).collect();
    if capped.is_empty() {
        "sfx".to_string()
    } else {
        capped
    }
}

/// JSON schema for LLM SFX cue planning (no `$ref`/`$defs`).
pub fn sfx_plan_schema() -> JsonValue {
    json!({
        "type": "OBJECT",
        "properties": {
            "cues": {
                "type": "ARRAY",
                "items": {
                    "type": "OBJECT",
                    "properties": {
                        "scene_number": {"type": "INTEGER"},
                        "sfx_id": {"type": "STRING"},
                        "generate_prompt": {"type": "STRING"},
                        "offset_s": {"type": "NUMBER"},
                        "volume": {"type": "NUMBER"},
                        "max_duration_s": {"type": "NUMBER"},
                        "reason": {"type": "STRING"},
                    },
                    "required": ["scene_number", "sfx_id"],
                }
            }
        },
        "required": ["cues"],
    })
}

fn collect_audio_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_audio_files(&path, out);
        } else if path.is_file() {
            let ok_ext = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| AUDIO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()));
            if ok_ext {
                out.push(path);
            }
        }
    }
}

/// Scan `sfx_dir` recursively and return a sorted, deterministic SFX catalog.
pub fn discover_sfx_catalog(sfx_dir: &Path) -> Vec<SfxCatalogEntry> {
    if !sfx_dir.is_dir() {
        return Vec::new();
    }
    let mut files = Vec::new();
    collect_audio_files(sfx_dir, &mut files);
    files.sort_by_key(|p| {
        p.strip_prefix(sfx_dir)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase()
    });

    let mut used_ids = HashSet::new();
    let mut catalog = Vec::with_capacity(files.len());
    for path in files {
        let rel_str = path
            .strip_prefix(sfx_dir)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let category = path
            .strip_prefix(sfx_dir)
            .unwrap_or(&path)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|| "root".to_string());
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("sfx")
            .to_string();
        let base_id = slugify(&stem);
        let mut sfx_id = base_id.clone();
        let mut suffix = 2usize;
        while used_ids.contains(&sfx_id) {
            sfx_id = format!("{base_id}_{suffix}");
            suffix += 1;
        }
        used_ids.insert(sfx_id.clone());
        let abs = std::fs::canonicalize(&path).unwrap_or(path);
        catalog.push(SfxCatalogEntry {
            id: sfx_id,
            name: stem,
            category,
            rel_path: rel_str,
            path: abs,
        });
    }
    catalog
}

fn curated_prompt_catalog<'a>(
    catalog: &'a [SfxCatalogEntry],
    limit: usize,
) -> Vec<&'a SfxCatalogEntry> {
    let mut preferred = Vec::new();
    let mut secondary = Vec::new();
    for item in catalog {
        let cat = item.category.to_ascii_lowercase();
        if cat.contains("percussion") {
            secondary.push(item);
        } else {
            preferred.push(item);
        }
    }
    preferred.extend(secondary);
    preferred.into_iter().take(limit).collect()
}

/// Ask an LLM bridge to select scene-aligned SFX cues from the discovered catalog.
pub async fn plan_episode_sfx(
    bridge: &dyn StructuredLlmBridge,
    title: &str,
    scenes: &[JsonValue],
    acting_plan: Option<&JsonValue>,
    catalog: &[SfxCatalogEntry],
    max_cues: usize,
    allow_generated_fallback: bool,
) -> ProviderResult<Vec<JsonValue>> {
    if (catalog.is_empty() && !allow_generated_fallback) || scenes.is_empty() {
        return Ok(Vec::new());
    }
    let by_id: HashMap<String, &SfxCatalogEntry> = catalog
        .iter()
        .map(|i| (i.id.to_ascii_lowercase(), i))
        .collect();
    let by_name: HashMap<String, &SfxCatalogEntry> = catalog
        .iter()
        .map(|i| (i.name.to_ascii_lowercase(), i))
        .collect();
    let mut acting_by_scene: HashMap<u32, &JsonValue> = HashMap::new();
    if let Some(arr) = acting_plan
        .and_then(|p| p.get("scenes"))
        .and_then(JsonValue::as_array)
    {
        for row in arr {
            let sn = row
                .get("scene_number")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0) as u32;
            if sn > 0 {
                acting_by_scene.insert(sn, row);
            }
        }
    }

    let valid_scene_nums: HashSet<u32> = scenes
        .iter()
        .filter_map(|s| {
            s.get("number")
                .or_else(|| s.get("scene_number"))
                .and_then(JsonValue::as_u64)
                .map(|n| n as u32)
        })
        .collect();

    let catalog_lines: Vec<String> = curated_prompt_catalog(catalog, 120)
        .into_iter()
        .map(|i| format!("- {} ({}): {}", i.id, i.category, i.name))
        .collect();
    let mut scene_lines = Vec::new();
    for scene in scenes {
        let num = scene
            .get("number")
            .or_else(|| scene.get("scene_number"))
            .and_then(JsonValue::as_u64)
            .unwrap_or(0) as u32;
        if num == 0 {
            continue;
        }
        let act = acting_by_scene.get(&num).copied();
        let rig = act
            .and_then(|a| a.get("rig_mode"))
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let tension = act
            .and_then(|a| a.get("tension_level"))
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        let narr: String = scene
            .get("narration")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .replace('\n', " ")
            .chars()
            .take(180)
            .collect();
        let env = scene
            .get("environment")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim();
        scene_lines.push(format!(
            "Scene {num:03} [{env} | {rig} | {tension}]: {narr}"
        ));
    }

    let fallback_rule = if allow_generated_fallback {
        "2. Prefer exact `sfx_id` values from the catalog below. ONLY when a crucial story sound \
         is genuinely missing from the catalog, set `sfx_id` to \"generate\" and supply a vivid, \
         concise ENGLISH `generate_prompt` (<= 250 chars) for VoiceStudio MOSS-SoundEffect-v2.0.\n"
    } else {
        "2. Use ONLY exact `sfx_id` values from the catalog below. Never invent IDs.\n"
    };
    let system = format!(
        "You are a cinematic horror sound designer for Nightmare Studio. Select subtle, impactful SFX cues.\n\
         1. Pick at most {max_cues} well-spaced cues across the whole episode.\n\
         {fallback_rule}\
         3. Keep `volume` tasteful under narration (0.18 to 0.42; louder impacts up to 0.50).\n\
         4. Set `offset_s` (0.0 to 4.0) and `max_duration_s` (1.5 to 6.0).\n\
         Return ONLY valid JSON matching the schema."
    );
    let user_prompt = format!(
        "Episode: {title}\n\nAvailable SFX catalog (`sfx_id (category): name`):\n{}\n\nScenes:\n{}\n\n\
         Return JSON: {{\"cues\": [{{\"scene_number\": <int>, \"sfx_id\": \"<exact id or generate>\", \
         \"generate_prompt\": \"<only if sfx_id==generate>\", \"offset_s\": <float>, \"volume\": <float>, \
         \"max_duration_s\": <float>, \"reason\": \"<brief>\"}}]}}",
        if catalog_lines.is_empty() {
            "- (empty)".to_string()
        } else {
            catalog_lines.join("\n")
        },
        scene_lines.join("\n")
    );

    let payload = bridge
        .generate_json(
            "plan_episode_sfx",
            &user_prompt,
            &system,
            &sfx_plan_schema(),
        )
        .await?;
    let Some(raw_cues) = payload.get("cues").and_then(JsonValue::as_array) else {
        return Ok(Vec::new());
    };

    let mut seen_scenes = HashSet::new();
    let mut validated = Vec::new();
    for raw in raw_cues {
        let Some(sn) = raw
            .get("scene_number")
            .and_then(JsonValue::as_u64)
            .map(|n| n as u32)
        else {
            continue;
        };
        if !valid_scene_nums.contains(&sn) || seen_scenes.contains(&sn) {
            continue;
        }
        let raw_id = raw
            .get("sfx_id")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let offset_s = (raw
            .get("offset_s")
            .and_then(JsonValue::as_f64)
            .unwrap_or(0.4)
            .clamp(0.0, 5.0)
            * 100.0)
            .round()
            / 100.0;
        let volume = (raw
            .get("volume")
            .and_then(JsonValue::as_f64)
            .unwrap_or(0.30)
            .clamp(0.12, 0.55)
            * 1000.0)
            .round()
            / 1000.0;
        let max_dur = (raw
            .get("max_duration_s")
            .and_then(JsonValue::as_f64)
            .unwrap_or(3.5)
            .clamp(1.0, 7.0)
            * 100.0)
            .round()
            / 100.0;
        let reason = raw
            .get("reason")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim();

        if allow_generated_fallback && raw_id == "generate" {
            let gen_prompt: String = raw
                .get("generate_prompt")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .trim()
                .chars()
                .take(500)
                .collect();
            if gen_prompt.is_empty() {
                continue;
            }
            let preview: String = gen_prompt.chars().take(48).collect();
            seen_scenes.insert(sn);
            validated.push(json!({
                "scene_number": sn,
                "sfx_id": "generate",
                "generate_prompt": gen_prompt,
                "sfx_name": format!("MOSS SFX: {preview}"),
                "rel_path": "",
                "offset_s": offset_s,
                "volume": volume,
                "max_duration_s": max_dur,
                "reason": reason,
            }));
        } else if let Some(entry) = by_id.get(&raw_id).or_else(|| by_name.get(&raw_id)) {
            seen_scenes.insert(sn);
            validated.push(json!({
                "scene_number": sn,
                "sfx_id": entry.id,
                "sfx_name": entry.name,
                "rel_path": entry.rel_path,
                "offset_s": offset_s,
                "volume": volume,
                "max_duration_s": max_dur,
                "reason": reason,
            }));
        }
        if validated.len() >= max_cues {
            break;
        }
    }
    validated.sort_by_key(|c| {
        c.get("scene_number")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0)
    });
    Ok(validated)
}

/// Query VoiceStudio `GET /api/sfx/status` (MOSS-SoundEffect-v2.0 availability).
pub async fn check_voicestudio_sfx_status(base_url: &str, timeout_s: f64) -> JsonValue {
    let endpoint = format!("{}/api/sfx/status", base_url.trim_end_matches('/'));
    let headers = BTreeMap::new();
    match http_get_json(&endpoint, &headers, timeout_s, "voicestudio_sfx").await {
        Ok(data) if data.is_object() => data,
        Ok(_) => json!({"available": false}),
        Err(err) => json!({"available": false, "error": err.to_string()}),
    }
}

/// Deterministic SHA256 cache key + filename for generated SFX audio.
pub fn sfx_cache_filename(prompt: &str, duration_seconds: f64) -> (String, String) {
    let normalized = prompt
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let mut hasher = Sha256::new();
    hasher.update(format!("{normalized}|{duration_seconds:.1}").as_bytes());
    let digest = hex::encode(hasher.finalize());
    let slug: String = slugify(prompt).chars().take(40).collect();
    let sfx_id = format!("gen_{slug}_{}", &digest[..8]);
    let filename = format!("{sfx_id}.mp3");
    (sfx_id, filename)
}

/// Generate (or reuse cached) SFX via VoiceStudio MOSS-SoundEffect-v2.0.
///
/// Prefers `POST /elevenlabs/v1/sound-generation` (direct audio stream),
/// falling back on HTTP 404/405 to `POST /api/sfx/generate`.
pub async fn generate_voicestudio_sfx(
    prompt: &str,
    duration_seconds: f64,
    output_dir: &Path,
    base_url: &str,
    seed: Option<i64>,
    timeout_s: f64,
) -> ProviderResult<(String, PathBuf)> {
    let clean_prompt: String = prompt.trim().chars().take(500).collect();
    if clean_prompt.is_empty() {
        return Err(ProviderError::invalid_input(
            "voicestudio_sfx",
            "SFX prompt cannot be empty.",
        ));
    }
    let clamped_dur = (duration_seconds.clamp(1.0, 30.0) * 10.0).round() / 10.0;
    std::fs::create_dir_all(output_dir)?;
    let (sfx_id, filename) = sfx_cache_filename(&clean_prompt, clamped_dur);
    let target = output_dir.join(&filename);
    if target.is_file() && std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0) >= 1000 {
        return Ok((sfx_id, target));
    }

    let root_url = base_url.trim_end_matches('/');
    let client = build_http_client(timeout_s)?;
    let mut audio_bytes: Vec<u8> = Vec::new();

    // Route 1: ElevenLabs-compatible direct audio stream.
    let el_url = format!("{root_url}/elevenlabs/v1/sound-generation");
    let el_resp = client
        .post(&el_url)
        .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
        .json(&json!({"text": clean_prompt, "duration_seconds": clamped_dur}))
        .send()
        .await
        .map_err(|e| {
            ProviderError::unavailable(
                "voicestudio_sfx",
                format!(
                    "Cannot reach VoiceStudio SFX at {}: {}",
                    safe_endpoint(root_url),
                    strip_url_credentials(&e.to_string())
                ),
            )
        })?;
    let el_status = el_resp.status().as_u16();
    let el_ctype = el_resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let el_bytes = el_resp.bytes().await.unwrap_or_default();
    if (200..300).contains(&el_status) {
        if !el_ctype.contains("json") && el_bytes.len() >= 1000 {
            audio_bytes = el_bytes.to_vec();
        }
    } else if el_status != 404 && el_status != 405 {
        return Err(classify_http_status(
            el_status,
            &String::from_utf8_lossy(&el_bytes),
            "voicestudio_sfx",
            &el_url,
        ));
    }

    // Route 2: Native /api/sfx/generate fallback.
    if audio_bytes.is_empty() {
        let mut body = json!({"prompt": clean_prompt, "duration": clamped_dur});
        if let (Some(s), Some(obj)) = (seed, body.as_object_mut()) {
            obj.insert("seed".to_string(), json!(s));
        }
        let native_url = format!("{root_url}/api/sfx/generate");
        let resp = client
            .post(&native_url)
            .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                ProviderError::unavailable(
                    "voicestudio_sfx",
                    format!(
                        "Cannot reach VoiceStudio SFX fallback at {}: {}",
                        safe_endpoint(&native_url),
                        strip_url_credentials(&e.to_string())
                    ),
                )
            })?;
        let status = resp.status().as_u16();
        let ctype = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let raw = resp.bytes().await.unwrap_or_default();
        if !(200..300).contains(&status) {
            return Err(classify_http_status(
                status,
                &String::from_utf8_lossy(&raw),
                "voicestudio_sfx",
                &native_url,
            ));
        }
        if !ctype.contains("json") {
            audio_bytes = raw.to_vec();
        } else {
            let meta: JsonValue = serde_json::from_slice(&raw).map_err(|e| {
                ProviderError::bad_output("voicestudio_sfx", format!("Invalid SFX JSON: {e}"))
            })?;
            let audio_url = meta
                .get("audio_url")
                .or_else(|| meta.get("url"))
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .trim();
            let audio_b64 = meta
                .get("audio_base64")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .trim();
            if !audio_url.is_empty() {
                let full_url = if audio_url.starts_with("http") {
                    audio_url.to_string()
                } else {
                    format!("{root_url}/{}", audio_url.trim_start_matches('/'))
                };
                audio_bytes =
                    http_get(&full_url, &BTreeMap::new(), 60.0, "voicestudio_sfx").await?;
            } else if !audio_b64.is_empty() {
                audio_bytes = base64::engine::general_purpose::STANDARD
                    .decode(audio_b64)
                    .map_err(|e| {
                        ProviderError::bad_output(
                            "voicestudio_sfx",
                            format!("Invalid audio_base64: {e}"),
                        )
                    })?;
            }
        }
    }

    if audio_bytes.len() < 1000 {
        return Err(ProviderError::bad_output(
            "voicestudio_sfx",
            format!(
                "VoiceStudio SFX returned empty/too-short payload ({} bytes).",
                audio_bytes.len()
            ),
        ));
    }
    std::fs::write(&target, audio_bytes)?;
    Ok((sfx_id, target))
}

/// Resolve any `sfx_id == "generate"` cues via VoiceStudio MOSS-SoundEffect-v2.0.
/// Returns `(resolved_cues, expanded_catalog)` leaving inputs immutable.
pub async fn materialize_generated_sfx_cues(
    cues: &[JsonValue],
    catalog: &[SfxCatalogEntry],
    generated_dir: &Path,
    base_url: &str,
) -> (Vec<JsonValue>, Vec<SfxCatalogEntry>) {
    let mut expanded = catalog.to_vec();
    let mut catalog_ids: HashSet<String> =
        expanded.iter().map(|i| i.id.to_ascii_lowercase()).collect();
    let needs_gen = cues.iter().any(|c| {
        c.get("sfx_id")
            .and_then(JsonValue::as_str)
            .is_some_and(|id| id.trim().eq_ignore_ascii_case("generate"))
    });
    let sfx_ready = if needs_gen {
        let status = check_voicestudio_sfx_status(base_url, 10.0).await;
        let ok = status
            .get("available")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        if !ok {
            tracing::warn!(
                "VoiceStudio MOSS-SoundEffect unavailable ({status}); skipping generated SFX cues."
            );
        }
        ok
    } else {
        false
    };

    let mut resolved = Vec::new();
    for raw in cues {
        let mut cue = raw.clone();
        let is_gen = cue
            .get("sfx_id")
            .and_then(JsonValue::as_str)
            .is_some_and(|id| id.trim().eq_ignore_ascii_case("generate"));
        if !is_gen {
            resolved.push(cue);
            continue;
        }
        let gen_prompt = cue
            .get("generate_prompt")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if gen_prompt.is_empty() || !sfx_ready {
            continue;
        }
        let dur = cue
            .get("max_duration_s")
            .and_then(JsonValue::as_f64)
            .unwrap_or(4.0);
        match generate_voicestudio_sfx(&gen_prompt, dur, generated_dir, base_url, None, 300.0).await
        {
            Ok((sfx_id, file_path)) => {
                let fname = file_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("sfx.mp3")
                    .to_string();
                if let Some(obj) = cue.as_object_mut() {
                    obj.insert("sfx_id".to_string(), json!(sfx_id));
                    obj.insert("rel_path".to_string(), json!(format!("generated/{fname}")));
                }
                resolved.push(cue);
                if catalog_ids.insert(sfx_id.to_ascii_lowercase()) {
                    let abs = std::fs::canonicalize(&file_path).unwrap_or(file_path);
                    expanded.push(SfxCatalogEntry {
                        id: sfx_id,
                        name: gen_prompt.chars().take(64).collect(),
                        category: "generated".to_string(),
                        rel_path: format!("generated/{fname}"),
                        path: abs,
                    });
                }
            }
            Err(err) => {
                tracing::warn!("Failed to generate SFX ({gen_prompt}): {err}");
            }
        }
    }
    (resolved, expanded)
}
