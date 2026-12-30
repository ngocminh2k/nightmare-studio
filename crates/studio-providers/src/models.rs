//! Model health snapshot for `GET /api/providers/models` and hot-swap alive checks.
//!
//! Pure parsing/building functions are separated from HTTP so they can be unit tested
//! without a gateway. No API keys are ever included in reasons or snapshots.

use crate::llm::ProviderSettings;
use crate::media::{
    flow_video_needed_credits, is_flow_bridge_model, parse_flow_profiles_doc, CanvasCDPSettings,
    FlowProfile,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelStatus {
    pub id: String,
    pub alive: bool,
    pub reason: Option<String>,
    pub roles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowProfileStatus {
    pub name: String,
    pub selected: bool,
    pub credits: Option<i64>,
    pub credits_limit: Option<i64>,
    pub credits_reset_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelsSnapshot {
    pub llm: Vec<ModelStatus>,
    pub image: Vec<ModelStatus>,
    pub video: Vec<ModelStatus>,
    pub flow_profiles: Vec<FlowProfileStatus>,
    pub checked_at: String,
    #[serde(skip)]
    pub health_available: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GatewayModelEntry {
    pub id: String,
    pub profiles: Vec<String>,
    pub profiles_error: Option<String>,
    pub roles: Vec<String>,
}

/// Trim, drop empty entries, preserve order, drop case-insensitive duplicates and the primary model.
pub fn normalize_model_list<I, S>(primary: Option<&str>, raw: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let primary_norm = primary
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty());
    let mut out: Vec<String> = Vec::new();
    for item in raw {
        let trimmed = item.as_ref().trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if primary_norm.as_deref() == Some(lower.as_str()) {
            continue;
        }
        if out.iter().any(|m| m.to_ascii_lowercase() == lower) {
            continue;
        }
        out.push(trimmed.to_string());
    }
    out
}

/// Accept a JSON array of strings, a comma/newline separated string, or null.
pub fn parse_model_list_value(value: &Value) -> Vec<String> {
    match value {
        Value::Null => Vec::new(),
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        Value::String(raw) => raw
            .split([',', '\n', '\r'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

pub fn normalize_video_resolution(raw: &str) -> Result<String, String> {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "360p" | "720p" => Ok(lower),
        _ => Err(format!(
            "mode_a_video_resolution must be '360p' or '720p', got '{raw}'"
        )),
    }
}

/// Extract `{data:[{id,...}]}` from gateway `/v1/models`.
pub fn parse_gateway_models_doc(doc: &Value) -> Vec<GatewayModelEntry> {
    let Some(arr) = doc.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in arr {
        let Some(id) = entry
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let profiles: Vec<String> = entry
            .get("profiles")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|p| {
                        p.as_str().map(str::to_string).or_else(|| {
                            p.get("name")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        })
                    })
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let profiles_error = entry
            .get("profiles_error")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let roles: Vec<String> = entry
            .get("roles")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        out.push(GatewayModelEntry {
            id: id.to_string(),
            profiles,
            profiles_error,
            roles,
        });
    }
    out
}

/// Extract model IDs from OpenAI-compatible `/models` documents (`data: [{id}]` or `data: ["id"]`).
pub fn parse_model_ids_doc(doc: &Value) -> Vec<String> {
    let Some(arr) = doc.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let id = item
            .as_str()
            .or_else(|| item.get("id").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(id) = id {
            if !out.iter().any(|m: &String| m.eq_ignore_ascii_case(id)) {
                out.push(id.to_string());
            }
        }
    }
    out
}

pub fn is_flow_model_id(id: &str) -> bool {
    is_flow_bridge_model(id)
}

fn gateway_llm_entries(entries: &[GatewayModelEntry]) -> Vec<String> {
    entries
        .iter()
        .filter(|e| {
            let lower = e.id.to_ascii_lowercase();
            if lower.starts_with("flow-") || lower.contains("image") || lower.contains("video") {
                return false;
            }
            e.roles.iter().any(|r| r.eq_ignore_ascii_case("chat"))
                || lower.starts_with("muse-spark")
                || lower.starts_with("muse-chat")
        })
        .map(|e| e.id.clone())
        .collect()
}

fn dedupe_status(list: Vec<ModelStatus>) -> Vec<ModelStatus> {
    let mut out: Vec<ModelStatus> = Vec::new();
    for item in list {
        if out
            .iter()
            .any(|m| m.id.eq_ignore_ascii_case(&item.id))
        {
            continue;
        }
        out.push(item);
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub fn build_models_snapshot(
    gateway_models: Option<&Value>,
    admin_profiles: Option<&[FlowProfile]>,
    gateway_error: Option<&str>,
    router_models: &[String],
    router_error: Option<&str>,
    llm_primary: &str,
    llm_fallbacks: &[String],
    image_catalog: &[String],
    video_catalog: &[String],
    needed_video_credits: u32,
) -> ModelsSnapshot {
    let entries = gateway_models
        .map(parse_gateway_models_doc)
        .unwrap_or_default();
    let health_available = gateway_error.is_none();

    let find_entry = |id: &str| -> Option<&GatewayModelEntry> {
        entries.iter().find(|e| e.id.eq_ignore_ascii_case(id.trim()))
    };

    let mut llm: Vec<ModelStatus> = Vec::new();
    for id in router_models {
        llm.push(ModelStatus {
            id: id.clone(),
            alive: true,
            reason: None,
            roles: vec!["chat".to_string()],
        });
    }
    if gateway_error.is_none() {
        for id in gateway_llm_entries(&entries) {
            llm.push(ModelStatus {
                id,
                alive: true,
                reason: None,
                roles: vec!["chat".to_string()],
            });
        }
    }
    let mut configured_llm = vec![llm_primary.trim().to_string()];
    configured_llm.extend(llm_fallbacks.iter().cloned());
    for id in configured_llm.into_iter().filter(|s| !s.is_empty()) {
        if llm.iter().any(|m| m.id.eq_ignore_ascii_case(&id)) {
            continue;
        }
        let lower = id.to_ascii_lowercase();
        let is_muse = lower.starts_with("muse-");
        let reason = if is_muse {
            gateway_error
                .map(str::to_string)
                .unwrap_or_else(|| "không có trong /v1/models của gateway Muse".to_string())
        } else {
            router_error
                .map(str::to_string)
                .or_else(|| gateway_error.map(str::to_string))
                .unwrap_or_else(|| "không có trong danh sách model".to_string())
        };
        llm.push(ModelStatus {
            id,
            alive: false,
            reason: Some(reason),
            roles: vec!["chat".to_string()],
        });
    }

    let eval_gateway_model = |id: &str, is_video: bool| -> ModelStatus {
        if let Some(err) = gateway_error {
            return ModelStatus {
                id: id.to_string(),
                alive: false,
                reason: Some(err.to_string()),
                roles: Vec::new(),
            };
        }
        let Some(entry) = find_entry(id) else {
            return ModelStatus {
                id: id.to_string(),
                alive: false,
                reason: Some("không có trong /v1/models".to_string()),
                roles: Vec::new(),
            };
        };
        let mut roles = entry.roles.clone();
        if roles.is_empty() {
            roles.push(if is_video { "video" } else { "image" }.to_string());
        }
        if is_flow_bridge_model(id) {
            if let Some(err) = &entry.profiles_error {
                return ModelStatus {
                    id: id.to_string(),
                    alive: false,
                    reason: Some(format!("Flow profiles lỗi: {err}")),
                    roles,
                };
            }
            if entry.profiles.is_empty() {
                return ModelStatus {
                    id: id.to_string(),
                    alive: false,
                    reason: Some("Flow không có profile khả dụng".to_string()),
                    roles,
                };
            }
            if is_video {
                if let Some(profiles) = admin_profiles {
                    let valid: Vec<&FlowProfile> = profiles
                        .iter()
                        .filter(|p| p.selected && !p.is_default && !p.missing)
                        .collect();
                    if valid.is_empty() {
                        return ModelStatus {
                            id: id.to_string(),
                            alive: false,
                            reason: Some("không có Flow profile hợp lệ".to_string()),
                            roles,
                        };
                    }
                    let best = valid.iter().filter_map(|p| p.credits).max();
                    let ok = valid
                        .iter()
                        .any(|p| p.credits.map(|c| c >= needed_video_credits as i64).unwrap_or(true));
                    if !ok {
                        let reason = match best {
                            Some(c) => format!(
                                "Flow hết credits (còn {} < cần {})",
                                c, needed_video_credits
                            ),
                            None => "Flow hết credits".to_string(),
                        };
                        return ModelStatus {
                            id: id.to_string(),
                            alive: false,
                            reason: Some(reason),
                            roles,
                        };
                    }
                }
            }
            return ModelStatus {
                id: id.to_string(),
                alive: true,
                reason: None,
                roles,
            };
        }
        ModelStatus {
            id: id.to_string(),
            alive: true,
            reason: None,
            roles,
        }
    };

    let image = dedupe_status(
        image_catalog
            .iter()
            .filter(|s| !s.trim().is_empty())
            .map(|id| eval_gateway_model(id, false))
            .collect(),
    );
    let video = dedupe_status(
        video_catalog
            .iter()
            .filter(|s| !s.trim().is_empty())
            .map(|id| eval_gateway_model(id, true))
            .collect(),
    );
    let flow_profiles = admin_profiles
        .map(|profiles| {
            profiles
                .iter()
                .map(|p| FlowProfileStatus {
                    name: p.name.clone(),
                    selected: p.selected,
                    credits: p.credits,
                    credits_limit: p.credits_limit,
                    credits_reset_at: p.credits_reset_at,
                })
                .collect()
        })
        .unwrap_or_default();

    ModelsSnapshot {
        llm: dedupe_status(llm),
        image,
        video,
        flow_profiles,
        checked_at: studio_core::domain::utc_now_py_iso(),
        health_available,
    }
}

pub fn model_catalog(primary: &str, defaults: &[&str], fallbacks: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for id in std::iter::once(primary)
        .chain(defaults.iter().copied())
        .chain(fallbacks.iter().map(String::as_str))
    {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.iter().any(|m: &String| m.eq_ignore_ascii_case(trimmed)) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn effective_media_settings(settings: &CanvasCDPSettings) -> (String, String, String, Vec<String>, Vec<String>) {
    let image_primary = settings.muse2api_image_model.trim().to_string();
    let video_primary = settings.muse2api_video_model.trim().to_string();
    let image_fallbacks = settings.muse2api_image_fallback_models.clone();
    let video_fallbacks = settings.muse2api_video_fallback_models.clone();
    let resolution = if settings.muse2api_video_resolution.trim().eq_ignore_ascii_case("360p") {
        "360p".to_string()
    } else {
        "720p".to_string()
    };
    (image_primary, video_primary, resolution, image_fallbacks, video_fallbacks)
}

pub fn snapshot_cache_key(
    media: &CanvasCDPSettings,
    llm: &ProviderSettings,
    needed_video_credits: u32,
) -> String {
    let (ip, vp, _res, ifb, vfb) = effective_media_settings(media);
    format!(
        "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
        media.muse2api_url.trim_end_matches('/'),
        ip,
        ifb.join(","),
        vp,
        vfb.join(","),
        needed_video_credits,
        llm.router_base_url.trim_end_matches('/'),
        llm.muse_base_url.trim_end_matches('/'),
        llm.llm_model,
        llm.llm_fallback_models.join(","),
        llm.llm_fallback_model,
        !media.muse2api_api_key.trim().is_empty()
    )
}

struct CachedSnapshot {
    stamp: Instant,
    key: String,
    snapshot: ModelsSnapshot,
}

fn snapshot_cache() -> &'static Mutex<Option<CachedSnapshot>> {
    static CACHE: OnceLock<Mutex<Option<CachedSnapshot>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

const SNAPSHOT_TTL: Duration = Duration::from_secs(60);

async fn get_json(client: &reqwest::Client, url: &str, key: Option<&str>) -> Result<Value, String> {
    let mut req = client.get(url).timeout(Duration::from_secs(10));
    if let Some(key) = key.filter(|k| !k.trim().is_empty()) {
        req = req.bearer_auth(key.trim());
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("không kết nối được gateway: {}", e.without_url()))?;
    if !resp.status().is_success() {
        return Err(format!("gateway trả HTTP {}", resp.status().as_u16()));
    }
    resp.json::<Value>()
        .await
        .map_err(|e| format!("gateway trả JSON không hợp lệ: {e}"))
}

pub async fn fetch_models_snapshot(
    media: &CanvasCDPSettings,
    llm: &ProviderSettings,
    needed_video_credits: u32,
) -> ModelsSnapshot {
    let base = media.muse2api_url.trim_end_matches('/').to_string();
    let key = media.muse2api_api_key.trim().to_string();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let (gateway_models, admin_profiles, gateway_error): (
        Option<Value>,
        Option<Vec<FlowProfile>>,
        Option<String>,
    ) = if base.is_empty() {
        (None, None, Some("Chưa cấu hình NIGHTMARE_MUSE2API_URL".to_string()))
    } else if key.is_empty() {
        (None, None, Some("Chưa cấu hình MUSE2API_KEY".to_string()))
    } else {
        match get_json(&client, &format!("{base}/v1/models"), Some(&key)).await {
            Ok(doc) => {
                let profiles = get_json(&client, &format!("{base}/admin/flow/profiles"), Some(&key))
                    .await
                    .ok()
                    .and_then(|d| parse_flow_profiles_doc(&d));
                (Some(doc), profiles, None)
            }
            Err(err) => (None, None, Some(format!("Gateway muse2api không phản hồi: {err}"))),
        }
    };

    let router_base = llm.router_base_url.trim_end_matches('/').to_string();
    let (router_models, router_error) = if router_base.is_empty() {
        (Vec::new(), Some("Chưa cấu hình NIGHTMARE_LLM_BASE_URL".to_string()))
    } else {
        let router_key = if llm.router_send_auth {
            Some(llm.router_api_key.as_str())
        } else {
            None
        };
        match get_json(&client, &format!("{router_base}/models"), router_key).await {
            Ok(doc) => (parse_model_ids_doc(&doc), None),
            Err(err) => (Vec::new(), Some(format!("9Router không phản hồi: {err}"))),
        }
    };

    let (ip, vp, _res, ifb, vfb) = effective_media_settings(media);
    let image_catalog = model_catalog(
        &ip,
        &["flow-image", "muse-image", "muse-image-2.0"],
        &ifb,
    );
    let video_catalog = model_catalog(
        &vp,
        &["flow-video", "muse-video", "muse-video-2.0"],
        &vfb,
    );

    build_models_snapshot(
        gateway_models.as_ref(),
        admin_profiles.as_deref(),
        gateway_error.as_deref(),
        &router_models,
        router_error.as_deref(),
        &llm.llm_model,
        &llm_fallback_models(llm),
        &image_catalog,
        &video_catalog,
        needed_video_credits,
    )
}

fn llm_fallback_models(llm: &ProviderSettings) -> Vec<String> {
    if !llm.llm_fallback_models.is_empty() {
        llm.llm_fallback_models.clone()
    } else if !llm.llm_fallback_model.trim().is_empty() {
        vec![llm.llm_fallback_model.clone()]
    } else {
        Vec::new()
    }
}

/// Cached snapshot (TTL 60s). `force` bypasses the cache.
pub async fn models_snapshot_cached(
    media: &CanvasCDPSettings,
    llm: &ProviderSettings,
    needed_video_credits: u32,
    force: bool,
) -> ModelsSnapshot {
    let key = snapshot_cache_key(media, llm, needed_video_credits);
    if !force {
        if let Ok(guard) = snapshot_cache().lock() {
            if let Some(cached) = guard.as_ref() {
                if cached.key == key && cached.stamp.elapsed() < SNAPSHOT_TTL {
                    return cached.snapshot.clone();
                }
            }
        }
    }
    let snapshot = fetch_models_snapshot(media, llm, needed_video_credits).await;
    if let Ok(mut guard) = snapshot_cache().lock() {
        *guard = Some(CachedSnapshot {
            stamp: Instant::now(),
            key,
            snapshot: snapshot.clone(),
        });
    }
    snapshot
}

/// User-triggered `POST /admin/flow/credits`; returns a safe error string on failure.
pub async fn refresh_flow_credits(media: &CanvasCDPSettings) -> Result<Value, String> {
    let base = media.muse2api_url.trim_end_matches('/').to_string();
    let key = media.muse2api_api_key.trim().to_string();
    if base.is_empty() {
        return Err("Chưa cấu hình NIGHTMARE_MUSE2API_URL".to_string());
    }
    if key.is_empty() {
        return Err("Chưa cấu hình MUSE2API_KEY".to_string());
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("không tạo được HTTP client: {e}"))?;
    let resp = client
        .post(format!("{base}/admin/flow/credits"))
        .bearer_auth(&key)
        .json(&json!({}))
        .send()
        .await
        .map_err(|e| format!("gọi /admin/flow/credits thất bại: {}", e.without_url()))?;
    let status = resp.status();
    let body = resp.json::<Value>().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(format!("gateway trả HTTP {}", status.as_u16()));
    }
    Ok(body)
}

/// Snapshot with strategy-configured models applied (shared by server endpoints and providers).
pub fn strategy_media_settings(
    base: &CanvasCDPSettings,
    image_model: Option<&str>,
    image_fallbacks: Vec<String>,
    video_model: Option<&str>,
    video_fallbacks: Vec<String>,
    resolution: Option<&str>,
    duration: Option<u32>,
) -> CanvasCDPSettings {
    let mut s = base.clone();
    if let Some(m) = image_model.map(str::trim).filter(|s| !s.is_empty()) {
        s.muse2api_image_model = m.to_string();
    }
    let image_primary = s.muse2api_image_model.clone();
    s.muse2api_image_fallback_models = normalize_model_list(Some(&image_primary), image_fallbacks);
    if let Some(m) = video_model.map(str::trim).filter(|s| !s.is_empty()) {
        s.muse2api_video_model = m.to_string();
    }
    let video_primary = s.muse2api_video_model.clone();
    s.muse2api_video_fallback_models = normalize_model_list(Some(&video_primary), video_fallbacks);
    if let Some(r) = resolution.and_then(|r| normalize_video_resolution(r).ok()) {
        s.muse2api_video_resolution = r;
    }
    if let Some(d) = duration.filter(|d| *d > 0) {
        s.muse2api_video_duration = d.clamp(3, 10);
    }
    s
}

pub fn needed_video_credits(duration: u32, resolution: &str) -> u32 {
    flow_video_needed_credits(duration, resolution)
}

pub fn model_alive_in_snapshot(snapshot: &ModelsSnapshot, is_video: bool, model: &str) -> Option<bool> {
    if !snapshot.health_available {
        return None;
    }
    let list = if is_video {
        &snapshot.video
    } else {
        &snapshot.image
    };
    list.iter()
        .find(|m| m.id.eq_ignore_ascii_case(model.trim()))
        .map(|m| m.alive)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_model_lists() {
        assert_eq!(
            normalize_model_list(
                Some("flow-image"),
                vec![" muse-image-2.0 ", "", "flow-image", "muse-image-2.0", "muse-image"]
            ),
            vec!["muse-image-2.0".to_string(), "muse-image".to_string()]
        );
        assert_eq!(
            parse_model_list_value(&json!("a, b,,a\nc")),
            vec!["a".to_string(), "b".to_string(), "a".to_string(), "c".to_string()]
        );
        assert!(parse_model_list_value(&Value::Null).is_empty());
        assert_eq!(normalize_video_resolution("720P").unwrap(), "720p");
        assert!(normalize_video_resolution("1080p").is_err());
    }

    #[test]
    fn builds_alive_rules_for_llm_image_and_flow_video() {
        let gateway = json!({
            "data": [
                {"id": "muse-spark", "owned_by": "muse"},
                {"id": "muse-image-2.0"},
                {"id": "flow-image", "profiles": ["Ava"]},
                {"id": "flow-video", "profiles": ["Ava"]}
            ]
        });
        let profiles = vec![
            FlowProfile { id: None, name: "Ava".into(), is_default: false, selected: true, missing: false, credits: Some(4), credits_limit: Some(100), credits_reset_at: Some(1000) },
            FlowProfile { id: None, name: "Old".into(), is_default: true, selected: true, missing: false, credits: Some(100), credits_limit: Some(100), credits_reset_at: None },
        ];
        let router = vec!["minh".to_string()];
        let snap = build_models_snapshot(
            Some(&gateway),
            Some(&profiles),
            None,
            &router,
            None,
            "muse-spark",
            &[],
            &["flow-image".into(), "muse-image-2.0".into(), "missing-image".into()],
            &["flow-video".into(), "muse-video".into()],
            6,
        );
        assert!(snap.health_available);
        assert!(snap.llm.iter().any(|m| m.id == "minh" && m.alive && m.roles == vec!["chat".to_string()]));
        assert!(snap.image.iter().find(|m| m.id == "flow-image").unwrap().alive);
        assert!(snap.image.iter().find(|m| m.id == "muse-image-2.0").unwrap().alive);
        assert!(!snap.image.iter().find(|m| m.id == "missing-image").unwrap().alive);
        // 6 credits needed; valid profile has 4 -> flow-video dead; muse-video absent -> dead.
        let fv = snap.video.iter().find(|m| m.id == "flow-video").unwrap();
        assert!(!fv.alive);
        assert!(fv.reason.as_deref().unwrap().contains("credits"));

        // With enough credits it becomes alive; missing credits (None) is also alive.
        let mut p2 = profiles.clone();
        p2[0].credits = Some(20);
        let snap2 = build_models_snapshot(
            Some(&gateway),
            Some(&p2),
            None,
            &[],
            None,
            "muse-spark",
            &[],
            &["flow-image".into()],
            &["flow-video".into()],
            6,
        );
        assert!(snap2.video.iter().find(|m| m.id == "flow-video").unwrap().alive);

        let mut p3 = profiles.clone();
        p3[0].credits = None;
        let snap3 = build_models_snapshot(
            Some(&gateway),
            Some(&p3),
            None,
            &[],
            None,
            "muse-spark",
            &[],
            &["flow-image".into()],
            &["flow-video".into()],
            6,
        );
        assert!(snap3.video.iter().find(|m| m.id == "flow-video").unwrap().alive);
    }

    #[test]
    fn gateway_failure_marks_all_dead_with_reason() {
        let snap = build_models_snapshot(
            None,
            None,
            Some("Gateway muse2api không phản hồi"),
            &[],
            Some("9Router không phản hồi"),
            "muse-spark",
            &["minh".to_string()],
            &["flow-image".into()],
            &["flow-video".into()],
            6,
        );
        assert!(!snap.health_available);
        assert!(snap.llm.iter().all(|m| !m.alive && m.reason.is_some()));
        assert!(snap.image.iter().all(|m| !m.alive && m.reason.as_deref().unwrap().contains("Gateway")));
        assert!(snap.video.iter().all(|m| !m.alive));
        assert!(snap.flow_profiles.is_empty());
    }

    #[test]
    fn parses_model_ids_and_profiles_error() {
        assert_eq!(
            parse_model_ids_doc(&json!({"data": [{"id": "a"}, {"id": "b"}, {"id": "a"}]})),
            vec!["a".to_string(), "b".to_string()]
        );
        let entries = parse_gateway_models_doc(&json!({"data": [{"id": "flow-image", "profiles_error": "boom"}]}));
        assert_eq!(entries[0].profiles_error.as_deref(), Some("boom"));
        let snap = build_models_snapshot(
            Some(&json!({"data": [{"id": "flow-image", "profiles": ["A"], "profiles_error": "boom"}]})),
            None,
            None,
            &[],
            None,
            "",
            &[],
            &["flow-image".into()],
            &[],
            6,
        );
        let fi = snap.image.iter().find(|m| m.id == "flow-image").unwrap();
        assert!(!fi.alive);
    }
}
