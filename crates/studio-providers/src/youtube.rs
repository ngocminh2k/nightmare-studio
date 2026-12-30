//! Autonomous YouTube SEO, packaging, A/B thumbnail & scheduled resumable publishing engine.
//!
//! Mirrors `app/youtube_publisher.py` and `scripts/upload_youtube_episode.py`, fixing Python's
//! nonexistent `build_gemini_adapter` and `user_prompt=` bugs via clean typed Rust interfaces
//! (`StructuredLlmBridge` + `studio_media::image_ops::compose_thumbnail_with_hook`).

use crate::adapters::base::{
    build_http_client, classify_http_status, http_get_json, safe_endpoint,
};
use crate::adapters::gemini::build_gemini_adapter;
use crate::contracts::{ProviderError, ProviderResult, StructuredLlmBridge};
use chrono::{
    DateTime, Datelike, Duration as ChronoDuration, FixedOffset, NaiveTime, TimeZone, Utc,
};
use regex::Regex;
use reqwest::header::{
    HeaderValue, AUTHORIZATION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, LOCATION, RANGE,
};
use reqwest::multipart::{Form, Part};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as JsonValue};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use studio_core::config_loader::strip_url_credentials;
use studio_db::{EpisodePackageInput, StudioRepository};
use studio_media::image_ops::compose_thumbnail_with_hook;

/// 16 MB chunk size (multiple of 256 KB per YouTube Data API v3 resumable upload spec).
pub const CHUNK_SIZE_BYTES: usize = 16 * 1024 * 1024;
pub const VALID_PRIVACY: [&str; 3] = ["private", "unlisted", "public"];
pub const DEFAULT_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub const DEFAULT_OAUTH_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const DEFAULT_OAUTH_REDIRECT_HOST: &str = "127.0.0.1";
pub const DEFAULT_OAUTH_REDIRECT_PORT: u16 = 8080;
pub const DEFAULT_OAUTH_REDIRECT_URI: &str = "http://localhost:8080/";
pub const YOUTUBE_OAUTH_SCOPES: [&str; 3] = [
    "https://www.googleapis.com/auth/youtube.upload",
    "https://www.googleapis.com/auth/youtube.readonly",
    "https://www.googleapis.com/auth/yt-analytics.readonly",
];
pub const DEFAULT_YOUTUBE_API_BASE: &str = "https://www.googleapis.com/youtube/v3";
pub const DEFAULT_YOUTUBE_UPLOAD_BASE: &str = "https://www.googleapis.com/upload/youtube/v3";
pub const DEFAULT_AUTOCOMPLETE_URL: &str = "https://suggestqueries.google.com/complete/search";

pub const DEFAULT_COMPETITOR_HANDLES: [&str; 4] = [
    "@mrnightmare",
    "@LetsReadPodcast",
    "@LighthouseHorror",
    "@TheDarkSomnium",
];

pub const DEFAULT_AUTOCOMPLETE_SEEDS: [&str; 11] = [
    "reddit horror stories",
    "nosleep stories",
    "scary stories from reddit",
    "true scary stories",
    "creepy stories from reddit",
    "horror stories narration",
    "creepypasta narration",
    "disturbing reddit stories",
    "scary stories to fall asleep to",
    "nosleep horror story",
    "mr nightmare scary stories",
];

fn episode_id_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^[A-Za-z0-9_-]{1,128}$").unwrap_or_else(|e| panic!("episode id regex: {e}"))
    })
}

fn vn_offset() -> FixedOffset {
    FixedOffset::east_opt(7 * 3600).unwrap_or(FixedOffset::east_opt(0).unwrap_or_else(|| {
        #[allow(clippy::expect_used)]
        FixedOffset::west_opt(0).expect("UTC offset 0 is always valid")
    }))
}

/// JSON schema for LLM YouTube packaging generation (no `$ref`/`$defs`).
pub fn youtube_package_schema() -> JsonValue {
    json!({
        "type": "object",
        "properties": {
            "title_a": {"type": "string"},
            "title_b": {"type": "string"},
            "description": {"type": "string"},
            "tags": {"type": "array", "items": {"type": "string"}},
            "thumb_a_hook_lines": {"type": "array", "items": {"type": "string"}},
            "thumb_a_prompt": {"type": "string"},
            "thumb_b_hook_lines": {"type": "array", "items": {"type": "string"}},
            "thumb_b_prompt": {"type": "string"},
        },
        "required": [
            "title_a", "title_b", "description", "tags",
            "thumb_a_hook_lines", "thumb_a_prompt",
            "thumb_b_hook_lines", "thumb_b_prompt",
        ],
    })
}

/// Load key/value pairs from a `.env` file (strips UTF-8 BOM, ignores comments, trims quotes).
pub fn load_env(path: &Path) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    let Ok(raw) = std::fs::read_to_string(path) else {
        return values;
    };
    let text = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim().trim_matches('"').trim_matches('\'');
        if !key.is_empty() {
            values.insert(key.to_string(), val.to_string());
        }
    }
    values
}

/// Exchange a YouTube OAuth refresh token for a fresh access token (never logs secrets).
pub async fn refresh_access_token(
    env: &BTreeMap<String, String>,
    token_url: Option<&str>,
) -> ProviderResult<String> {
    let get = |k: &str| {
        env.get(k)
            .filter(|v| !v.is_empty())
            .cloned()
            .ok_or_else(|| {
                ProviderError::config("youtube", format!("Missing required YouTube env key: {k}"))
            })
    };
    let client_id = get("NIGHTMARE_YOUTUBE_CLIENT_ID")?;
    let client_secret = get("NIGHTMARE_YOUTUBE_CLIENT_SECRET")?;
    let refresh_token = get("NIGHTMARE_YOUTUBE_REFRESH_TOKEN")?;
    let target = token_url.unwrap_or(DEFAULT_TOKEN_URL);

    let client = build_http_client(30.0)?;
    let resp = client
        .post(target)
        .form(&[
            ("client_id", client_id.as_str()),
            ("client_secret", client_secret.as_str()),
            ("refresh_token", refresh_token.as_str()),
            ("grant_type", "refresh_token"),
        ])
        .send()
        .await
        .map_err(|e| {
            ProviderError::unavailable(
                "youtube",
                format!(
                    "OAuth token refresh failed at {}: {}",
                    safe_endpoint(target),
                    strip_url_credentials(&e.to_string())
                ),
            )
        })?;
    let status = resp.status().as_u16();
    let bytes = resp.bytes().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(classify_http_status(
            status,
            &String::from_utf8_lossy(&bytes),
            "youtube",
            target,
        ));
    }
    let payload: JsonValue = serde_json::from_slice(&bytes).map_err(|e| {
        ProviderError::bad_output("youtube", format!("Invalid OAuth token response JSON: {e}"))
    })?;
    let token = payload
        .get("access_token")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string();
    if token.is_empty() {
        return Err(ProviderError::bad_output(
            "youtube",
            "OAuth token response did not include access_token",
        ));
    }
    Ok(token)
}

fn env_key_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^[A-Z0-9_]+$").unwrap_or_else(|e| panic!("env key regex: {e}"))
    })
}

/// Build the Google OAuth2 authorization URL using the registered loopback redirect URI.
pub fn build_youtube_oauth_url(
    client_id: &str,
    redirect_uri: &str,
    state: &str,
) -> ProviderResult<String> {
    let cid = client_id.trim();
    let ruri = redirect_uri.trim();
    let st = state.trim();
    if cid.is_empty() || ruri.is_empty() || st.is_empty() {
        return Err(ProviderError::invalid_input(
            "youtube",
            "client_id, redirect_uri, and state must be non-empty",
        ));
    }
    let scope = YOUTUBE_OAUTH_SCOPES.join(" ");
    Ok(format!(
        "{DEFAULT_OAUTH_AUTH_URL}?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent&state={}",
        urlencoding::encode(cid),
        urlencoding::encode(ruri),
        urlencoding::encode(&scope),
        urlencoding::encode(st),
    ))
}

/// Atomically upsert `KEY=VALUE` entries into a `.env` file while preserving comments and other keys.
pub fn upsert_env_file(path: &Path, updates: &BTreeMap<String, String>) -> ProviderResult<()> {
    for (k, v) in updates {
        if !env_key_regex().is_match(k) {
            return Err(ProviderError::invalid_input(
                "youtube",
                format!("Invalid .env key name: '{k}'"),
            ));
        }
        if v.contains('\r') || v.contains('\n') {
            return Err(ProviderError::invalid_input(
                "youtube",
                format!("Refusing newline injection in .env value for key '{k}'"),
            ));
        }
    }

    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let text = existing.strip_prefix('\u{feff}').unwrap_or(&existing);
    let mut written_keys = HashSet::new();
    let mut out_lines: Vec<String> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let replaced = if !trimmed.is_empty() && !trimmed.starts_with('#') {
            trimmed.split_once('=').and_then(|(raw_k, _)| {
                let key = raw_k.trim();
                updates.get(key).map(|new_val| {
                    written_keys.insert(key.to_string());
                    format!("{key}={new_val}")
                })
            })
        } else {
            None
        };
        out_lines.push(replaced.unwrap_or_else(|| line.to_string()));
    }
    for (k, v) in updates {
        if !written_keys.contains(k) {
            out_lines.push(format!("{k}={v}"));
        }
    }
    let content = if out_lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", out_lines.join("\n"))
    };

    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(".env");
    let staging = path.with_file_name(format!("{file_name}.{}.part", uuid::Uuid::new_v4().simple()));
    std::fs::write(&staging, content)?;
    if let Err(err) = std::fs::rename(&staging, path) {
        let _ = std::fs::remove_file(&staging);
        return Err(err.into());
    }
    Ok(())
}

/// Result of exchanging a Google OAuth2 authorization code (redacts tokens in `Debug`).
#[derive(Clone, Serialize, Deserialize)]
pub struct OAuthTokenExchange {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub scope: Option<String>,
}

impl std::fmt::Debug for OAuthTokenExchange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthTokenExchange")
            .field("has_access_token", &!self.access_token.is_empty())
            .field(
                "has_refresh_token",
                &self.refresh_token.as_deref().is_some_and(|s| !s.is_empty()),
            )
            .field("scope", &self.scope)
            .finish()
    }
}

/// Minimal public identity of the authenticated YouTube channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct YouTubeChannelIdentity {
    pub channel_id: String,
    pub channel_title: String,
}

/// Exchange a Google OAuth2 authorization code for access and refresh tokens.
pub async fn exchange_oauth_code(
    client_id: &str,
    client_secret: &str,
    code: &str,
    redirect_uri: &str,
    token_url: Option<&str>,
) -> ProviderResult<OAuthTokenExchange> {
    let target = token_url.unwrap_or(DEFAULT_TOKEN_URL);
    let client = build_http_client(30.0)?;
    let resp = client
        .post(target)
        .form(&[
            ("code", code.trim()),
            ("client_id", client_id.trim()),
            ("client_secret", client_secret.trim()),
            ("redirect_uri", redirect_uri.trim()),
            ("grant_type", "authorization_code"),
        ])
        .send()
        .await
        .map_err(|e| {
            ProviderError::unavailable(
                "youtube",
                format!(
                    "OAuth code exchange failed at {}: {}",
                    safe_endpoint(target),
                    strip_url_credentials(&e.to_string())
                ),
            )
        })?;
    let status = resp.status().as_u16();
    let bytes = resp.bytes().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(classify_http_status(
            status,
            &String::from_utf8_lossy(&bytes),
            "youtube",
            target,
        ));
    }
    let payload: JsonValue = serde_json::from_slice(&bytes).map_err(|e| {
        ProviderError::bad_output("youtube", format!("Invalid OAuth exchange JSON: {e}"))
    })?;
    let access_token = payload
        .get("access_token")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string();
    if access_token.is_empty() {
        return Err(ProviderError::bad_output(
            "youtube",
            "OAuth exchange response did not include access_token",
        ));
    }
    let refresh_token = payload
        .get("refresh_token")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let scope = payload
        .get("scope")
        .and_then(JsonValue::as_str)
        .map(str::to_string);
    Ok(OAuthTokenExchange {
        access_token,
        refresh_token,
        scope,
    })
}

/// Fetch the authenticated YouTube channel's id and title (`channels?part=id,snippet&mine=true`).
pub async fn fetch_authenticated_channel(
    access_token: &str,
    api_base: Option<&str>,
) -> ProviderResult<YouTubeChannelIdentity> {
    let base = api_base
        .unwrap_or(DEFAULT_YOUTUBE_API_BASE)
        .trim_end_matches('/');
    let mut headers = BTreeMap::new();
    headers.insert(
        "Authorization".to_string(),
        format!("Bearer {access_token}"),
    );
    let data = http_get_json(
        &format!("{base}/channels?part=id,snippet&mine=true"),
        &headers,
        20.0,
        "youtube",
    )
    .await?;
    let Some(first) = data
        .get("items")
        .and_then(JsonValue::as_array)
        .and_then(|a| a.first())
    else {
        return Err(ProviderError::bad_output(
            "youtube",
            "YouTube channels?mine=true returned no channel for this Google account",
        ));
    };
    let channel_id = first
        .get("id")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let channel_title = first
        .get("snippet")
        .and_then(|s| s.get("title"))
        .and_then(JsonValue::as_str)
        .unwrap_or(&channel_id)
        .trim()
        .to_string();
    if channel_id.is_empty() {
        return Err(ProviderError::bad_output(
            "youtube",
            "YouTube channel response did not include an id",
        ));
    }
    Ok(YouTubeChannelIdentity {
        channel_id,
        channel_title,
    })
}

/// Refresh the configured YouTube OAuth token and verify the authenticated channel identity.
pub async fn verify_youtube_oauth(
    env: &BTreeMap<String, String>,
    token_url: Option<&str>,
    api_base: Option<&str>,
) -> ProviderResult<YouTubeChannelIdentity> {
    let access_token = refresh_access_token(env, token_url).await?;
    fetch_authenticated_channel(&access_token, api_base).await
}

/// Return the next free daily Vietnam-time (`UTC+7`, e.g. `17:00`) slot formatted as UTC ISO-8601 `...Z`.
pub fn next_daily_vn_publish_iso(
    hour_vn: u32,
    minute_vn: u32,
    now_utc: Option<DateTime<Utc>>,
    occupied_dates: &HashSet<String>,
) -> String {
    let vn = vn_offset();
    let now_vn = now_utc.unwrap_or_else(Utc::now).with_timezone(&vn);
    let target_time =
        NaiveTime::from_hms_opt(hour_vn.min(23), minute_vn.min(59), 0).unwrap_or(NaiveTime::MIN);
    let mut candidate_date = now_vn.date_naive();
    let mut candidate = vn
        .from_local_datetime(&candidate_date.and_time(target_time))
        .single()
        .unwrap_or(now_vn);
    if candidate <= now_vn + ChronoDuration::minutes(15) {
        candidate_date += ChronoDuration::days(1);
        candidate = vn
            .from_local_datetime(&candidate_date.and_time(target_time))
            .single()
            .unwrap_or(now_vn + ChronoDuration::days(1));
    }
    while occupied_dates.contains(&format!(
        "{:04}-{:02}-{:02}",
        candidate_date.year(),
        candidate_date.month(),
        candidate_date.day()
    )) {
        candidate_date += ChronoDuration::days(1);
        candidate = vn
            .from_local_datetime(&candidate_date.and_time(target_time))
            .single()
            .unwrap_or(candidate + ChronoDuration::days(1));
    }
    candidate
        .with_timezone(&Utc)
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

/// Query existing scheduled `publishAt` dates (`YYYY-MM-DD` in `UTC+7`) on our channel.
pub async fn fetch_occupied_vn_publish_dates(
    access_token: &str,
    api_base: Option<&str>,
) -> HashSet<String> {
    let base = api_base
        .unwrap_or(DEFAULT_YOUTUBE_API_BASE)
        .trim_end_matches('/');
    let mut headers = BTreeMap::new();
    headers.insert(
        "Authorization".to_string(),
        format!("Bearer {access_token}"),
    );
    let mut occupied = HashSet::new();
    let Ok(ch) = http_get_json(
        &format!("{base}/channels?part=contentDetails&mine=true"),
        &headers,
        20.0,
        "youtube",
    )
    .await
    else {
        return occupied;
    };
    let Some(up_pl) = ch
        .get("items")
        .and_then(JsonValue::as_array)
        .and_then(|a| a.first())
        .and_then(|i| i.get("contentDetails"))
        .and_then(|c| c.get("relatedPlaylists"))
        .and_then(|r| r.get("uploads"))
        .and_then(JsonValue::as_str)
    else {
        return occupied;
    };
    let Ok(pl) = http_get_json(
        &format!(
            "{base}/playlistItems?part=snippet&playlistId={}&maxResults=15",
            urlencoding::encode(up_pl)
        ),
        &headers,
        20.0,
        "youtube",
    )
    .await
    else {
        return occupied;
    };
    let vids: Vec<String> = pl
        .get("items")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|i| {
                    i.get("snippet")
                        .and_then(|s| s.get("resourceId"))
                        .and_then(|r| r.get("videoId"))
                        .and_then(JsonValue::as_str)
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default();
    if vids.is_empty() {
        return occupied;
    }
    let Ok(det) = http_get_json(
        &format!("{base}/videos?part=status&id={}", vids.join(",")),
        &headers,
        20.0,
        "youtube",
    )
    .await
    else {
        return occupied;
    };
    let vn = vn_offset();
    if let Some(items) = det.get("items").and_then(JsonValue::as_array) {
        for item in items {
            if let Some(pub_str) = item
                .get("status")
                .and_then(|s| s.get("publishAt"))
                .and_then(JsonValue::as_str)
            {
                if let Ok(dt) = DateTime::parse_from_rfc3339(pub_str) {
                    let local = dt.with_timezone(&vn);
                    occupied.insert(format!(
                        "{:04}-{:02}-{:02}",
                        local.year(),
                        local.month(),
                        local.day()
                    ));
                }
            }
        }
    }
    occupied
}

/// Validate `episode_id` and return a normalized child path strictly inside `outputs_root`.
pub fn safe_episode_output_dir(outputs_root: &Path, episode_id: &str) -> ProviderResult<PathBuf> {
    let safe_id = episode_id.trim();
    if !episode_id_regex().is_match(safe_id) {
        return Err(ProviderError::invalid_input(
            "youtube",
            format!("Invalid episode_id: '{episode_id}'"),
        ));
    }
    let root = std::fs::canonicalize(outputs_root).unwrap_or_else(|_| outputs_root.to_path_buf());
    let candidate = root.join(safe_id);
    if !candidate.starts_with(&root) || candidate == root {
        return Err(ProviderError::invalid_input(
            "youtube",
            "Episode output path escapes outputs root",
        ));
    }
    Ok(candidate)
}

fn safe_child_path(base_dir: &Path, filename: &str) -> ProviderResult<PathBuf> {
    if filename.contains("..") || filename.contains('/') || filename.contains('\\') {
        return Err(ProviderError::invalid_input(
            "youtube",
            format!("Path escapes base directory: '{filename}'"),
        ));
    }
    Ok(base_dir.join(filename))
}

/// Return the highest-priority rendered master video file for an episode.
pub fn resolve_master_video_path(output_dir: &Path) -> Option<PathBuf> {
    for name in [
        "final_master_with_voiceover_story.mp4",
        "final_master_with_voiceover.mp4",
        "final_no_voiceover.mp4",
    ] {
        let candidate = output_dir.join(name);
        if candidate.is_file() && std::fs::metadata(&candidate).map(|m| m.len()).unwrap_or(0) > 0 {
            return Some(candidate);
        }
    }
    None
}

fn fmt_srt_time(seconds: f64) -> String {
    let ms_total = (seconds.max(0.0) * 1000.0).round() as u64;
    let hours = ms_total / 3_600_000;
    let rem = ms_total % 3_600_000;
    let minutes = rem / 60_000;
    let rem = rem % 60_000;
    let secs = rem / 1000;
    let ms = rem % 1000;
    format!("{hours:02}:{minutes:02}:{secs:02},{ms:03}")
}

fn fmt_chapter_time(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    let hours = total / 3600;
    let rem = total % 3600;
    let minutes = rem / 60;
    let secs = rem % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes:02}:{secs:02}")
    }
}

fn load_alignment_scenes(alignment_path: &Path) -> Vec<JsonValue> {
    let Ok(raw) = std::fs::read_to_string(alignment_path) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<JsonValue>(&raw) else {
        return Vec::new();
    };
    match parsed {
        JsonValue::Object(map) => map
            .get("scenes")
            .and_then(JsonValue::as_array)
            .map(|a| a.iter().filter(|v| v.is_object()).cloned().collect())
            .unwrap_or_default(),
        JsonValue::Array(arr) => arr.into_iter().filter(|v| v.is_object()).collect(),
        _ => Vec::new(),
    }
}

/// Write sequential `.srt` subtitle cues from `story_alignment.json` or `timeline.json`.
pub fn generate_srt_from_alignment(alignment_path: &Path, out_srt: &Path) -> ProviderResult<usize> {
    let scenes = load_alignment_scenes(alignment_path);
    let mut lines = Vec::new();
    let mut cue_idx = 0usize;
    for scene in scenes {
        let text = scene
            .get("narration")
            .or_else(|| scene.get("text"))
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim();
        if text.is_empty() {
            continue;
        }
        let start = scene
            .get("start_time")
            .or_else(|| scene.get("start"))
            .and_then(JsonValue::as_f64)
            .unwrap_or(0.0);
        let mut end = scene
            .get("end_time")
            .or_else(|| scene.get("end"))
            .and_then(JsonValue::as_f64)
            .unwrap_or(start + 3.0);
        if end <= start {
            end = start + 1.0;
        }
        cue_idx += 1;
        lines.push(format!(
            "{cue_idx}\n{} --> {}\n{text}\n",
            fmt_srt_time(start),
            fmt_srt_time(end)
        ));
    }
    if let Some(parent) = out_srt.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(out_srt, lines.join("\n"))?;
    Ok(cue_idx)
}

/// Sample evenly spaced chapter anchor timestamps starting strictly at `00:00`.
pub fn extract_chapters_from_alignment(
    alignment_path: &Path,
    num_chapters: usize,
) -> Vec<JsonValue> {
    let scenes = load_alignment_scenes(alignment_path);
    extract_chapters_from_scenes(&scenes, num_chapters)
}

fn load_audio_manifest_scenes(manifest_path: &Path) -> Vec<JsonValue> {
    let Ok(raw) = std::fs::read_to_string(manifest_path) else {
        return Vec::new();
    };
    let Ok(doc) = serde_json::from_str::<JsonValue>(&raw) else {
        return Vec::new();
    };
    let Some(clips) = doc.get("clips").and_then(JsonValue::as_array) else {
        return Vec::new();
    };
    let mut cursor = 0.0f64;
    let mut scenes = Vec::with_capacity(clips.len());
    for clip in clips {
        let dur = clip
            .get("duration_seconds")
            .and_then(JsonValue::as_f64)
            .filter(|d| d.is_finite() && *d > 0.0)
            .unwrap_or(0.0);
        let text = clip
            .get("narration")
            .or_else(|| clip.get("text"))
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim();
        let start = cursor;
        let end = cursor + dur;
        cursor = end;
        if !text.is_empty() && dur > 0.0 {
            scenes.push(json!({
                "scene_number": clip.get("scene_number").cloned().unwrap_or_else(|| json!(scenes.len() + 1)),
                "start_time": start,
                "end_time": end,
                "narration": text,
            }));
        }
    }
    scenes
}

/// Generate sequential `.srt` subtitle cues from a Mode C `audio_manifest.json`.
pub fn generate_srt_from_audio_manifest(
    manifest_path: &Path,
    out_srt: &Path,
) -> ProviderResult<usize> {
    let scenes = load_audio_manifest_scenes(manifest_path);
    let mut lines = Vec::new();
    let mut cue_idx = 0usize;
    for scene in scenes {
        let text = scene
            .get("narration")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim();
        if text.is_empty() {
            continue;
        }
        let start = scene
            .get("start_time")
            .and_then(JsonValue::as_f64)
            .unwrap_or(0.0);
        let mut end = scene
            .get("end_time")
            .and_then(JsonValue::as_f64)
            .unwrap_or(start + 3.0);
        if end <= start {
            end = start + 1.0;
        }
        cue_idx += 1;
        lines.push(format!(
            "{cue_idx}\n{} --> {}\n{text}\n",
            fmt_srt_time(start),
            fmt_srt_time(end)
        ));
    }
    if let Some(parent) = out_srt.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(out_srt, lines.join("\n"))?;
    Ok(cue_idx)
}

/// Sample evenly spaced chapter anchors from `audio_manifest.json`, starting at `00:00`.
pub fn extract_chapters_from_audio_manifest(
    manifest_path: &Path,
    num_chapters: usize,
) -> Vec<JsonValue> {
    let scenes = load_audio_manifest_scenes(manifest_path);
    extract_chapters_from_scenes(&scenes, num_chapters)
}

fn extract_chapters_from_scenes(scenes: &[JsonValue], num_chapters: usize) -> Vec<JsonValue> {
    if scenes.is_empty() {
        return vec![json!({"timestamp": "00:00", "seconds": 0.0, "excerpt": "Opening"})];
    }
    let total = scenes.len();
    let count = num_chapters.clamp(1, total);
    let mut anchors = Vec::with_capacity(count);
    for i in 0..count {
        let idx = if i == 0 {
            0
        } else {
            ((i as f64 * total as f64 / count as f64).round() as usize).min(total - 1)
        };
        let scene = &scenes[idx];
        let start = if i == 0 {
            0.0
        } else {
            scene
                .get("start_time")
                .or_else(|| scene.get("start"))
                .and_then(JsonValue::as_f64)
                .unwrap_or(0.0)
        };
        let excerpt: String = scene
            .get("narration")
            .or_else(|| scene.get("text"))
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .chars()
            .take(140)
            .collect();
        let rounded = (start * 100.0).round() / 100.0;
        anchors.push(json!({
            "timestamp": if i == 0 { "00:00".to_string() } else { fmt_chapter_time(start) },
            "seconds": rounded,
            "excerpt": excerpt,
        }));
    }
    anchors
}

fn load_title_rules_guidance() -> String {
    let cm_path = Path::new("config").join("prompt").join("channel_manager.yaml");
    let Ok(raw) = std::fs::read_to_string(&cm_path) else {
        return String::new();
    };
    let Ok(doc) = serde_yaml::from_str::<JsonValue>(&raw) else {
        return String::new();
    };
    let Some(tr) = doc.get("title_rules") else {
        return String::new();
    };
    let max_chars = tr
        .get("max_chars")
        .and_then(JsonValue::as_u64)
        .unwrap_or(78);
    let forbidden: Vec<&str> = tr
        .get("forbidden_substrings")
        .and_then(JsonValue::as_array)
        .map(|a| a.iter().filter_map(JsonValue::as_str).collect())
        .unwrap_or_default();
    let patterns: Vec<&str> = tr
        .get("winning_patterns")
        .and_then(JsonValue::as_array)
        .map(|a| a.iter().filter_map(JsonValue::as_str).collect())
        .unwrap_or_default();
    let mut lines = vec![format!(
        "CHANNEL MANAGER TITLE RULES (hard limit: <= {max_chars} chars, name the uncanny hook directly):"
    )];
    if !forbidden.is_empty() {
        lines.push(format!("- FORBIDDEN substrings: {}", forbidden.join(", ")));
    }
    for pat in patterns {
        lines.push(format!("- WINNING PATTERN: {pat}"));
    }
    lines.join("\n")
}

/// Harvest empirical competitor YouTube tags/views and US search autocomplete.
#[allow(clippy::too_many_arguments)]
pub async fn harvest_youtube_seo_evidence(
    access_token: &str,
    out_path: &Path,
    handles: &[&str],
    autocomplete_seeds: &[&str],
    api_base: Option<&str>,
    autocomplete_url: Option<&str>,
) -> ProviderResult<JsonValue> {
    let base = api_base
        .unwrap_or(DEFAULT_YOUTUBE_API_BASE)
        .trim_end_matches('/');
    let ac_base = autocomplete_url.unwrap_or(DEFAULT_AUTOCOMPLETE_URL);
    let mut auth = BTreeMap::new();
    auth.insert(
        "Authorization".to_string(),
        format!("Bearer {access_token}"),
    );

    let mut video_ids = Vec::new();
    let mut seen_ids = HashSet::new();

    for handle in handles {
        let q = urlencoding::encode(handle);
        let Ok(ch) = http_get_json(
            &format!("{base}/channels?part=contentDetails&forHandle={q}"),
            &auth,
            20.0,
            "youtube",
        )
        .await
        else {
            continue;
        };
        let Some(uploads) = ch
            .get("items")
            .and_then(JsonValue::as_array)
            .and_then(|a| a.first())
            .and_then(|i| i.get("contentDetails"))
            .and_then(|c| c.get("relatedPlaylists"))
            .and_then(|r| r.get("uploads"))
            .and_then(JsonValue::as_str)
        else {
            continue;
        };
        if let Ok(pl) = http_get_json(
            &format!(
                "{base}/playlistItems?part=snippet&playlistId={}&maxResults=12",
                urlencoding::encode(uploads)
            ),
            &auth,
            20.0,
            "youtube",
        )
        .await
        {
            if let Some(items) = pl.get("items").and_then(JsonValue::as_array) {
                for entry in items {
                    if let Some(vid) = entry
                        .get("snippet")
                        .and_then(|s| s.get("resourceId"))
                        .and_then(|r| r.get("videoId"))
                        .and_then(JsonValue::as_str)
                    {
                        if seen_ids.insert(vid.to_string()) {
                            video_ids.push(vid.to_string());
                        }
                    }
                }
            }
        }
    }

    if let Ok(srch) = http_get_json(
        &format!(
            "{base}/search?part=id&type=video&order=viewCount&maxResults=15&q={}",
            urlencoding::encode("r/nosleep reddit horror story narration")
        ),
        &auth,
        20.0,
        "youtube",
    )
    .await
    {
        if let Some(items) = srch.get("items").and_then(JsonValue::as_array) {
            for entry in items {
                if let Some(vid) = entry
                    .get("id")
                    .and_then(|i| i.get("videoId"))
                    .and_then(JsonValue::as_str)
                {
                    if seen_ids.insert(vid.to_string()) {
                        video_ids.push(vid.to_string());
                    }
                }
            }
        }
    }

    let mut videos = Vec::new();
    let mut tag_counts: HashMap<String, usize> = HashMap::new();
    for batch in video_ids.chunks(45) {
        if let Ok(det) = http_get_json(
            &format!(
                "{base}/videos?part=snippet,statistics&id={}",
                batch.join(",")
            ),
            &auth,
            20.0,
            "youtube",
        )
        .await
        {
            if let Some(items) = det.get("items").and_then(JsonValue::as_array) {
                for item in items {
                    let sn = item.get("snippet");
                    let st = item.get("statistics");
                    let views = st
                        .and_then(|s| s.get("viewCount"))
                        .and_then(|v| match v {
                            JsonValue::Number(n) => n.as_u64(),
                            JsonValue::String(s) => s.parse().ok(),
                            _ => None,
                        })
                        .unwrap_or(0);
                    let tags: Vec<String> = sn
                        .and_then(|s| s.get("tags"))
                        .and_then(JsonValue::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(JsonValue::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    for t in &tags {
                        *tag_counts.entry(t.to_ascii_lowercase()).or_insert(0) += 1;
                    }
                    videos.push(json!({
                        "video_id": item.get("id"),
                        "channel": sn.and_then(|s| s.get("channelTitle")).and_then(JsonValue::as_str).unwrap_or(""),
                        "title": sn.and_then(|s| s.get("title")).and_then(JsonValue::as_str).unwrap_or(""),
                        "views": views,
                        "tags": tags,
                    }));
                }
            }
        }
    }
    videos.sort_by_key(|r| {
        std::cmp::Reverse(r.get("views").and_then(JsonValue::as_u64).unwrap_or(0))
    });

    let mut sorted_tags: Vec<(String, usize)> = tag_counts.into_iter().collect();
    sorted_tags.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let top_tags: Vec<JsonValue> = sorted_tags
        .into_iter()
        .take(45)
        .map(|(tag, count)| json!({"tag": tag, "count": count}))
        .collect();

    let mut autocomplete = serde_json::Map::new();
    for seed in autocomplete_seeds {
        let url = format!(
            "{ac_base}?client=firefox&ds=yt&hl=en&gl=US&q={}",
            urlencoding::encode(seed)
        );
        let suggestions: Vec<JsonValue> =
            match http_get_json(&url, &BTreeMap::new(), 15.0, "youtube_ac").await {
                Ok(JsonValue::Array(arr)) if arr.len() > 1 => arr[1]
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(JsonValue::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .take(10)
                            .map(|s| json!(s))
                            .collect()
                    })
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
        autocomplete.insert((*seed).to_string(), JsonValue::Array(suggestions));
    }

    let total_views: u64 = videos
        .iter()
        .map(|v| v.get("views").and_then(JsonValue::as_u64).unwrap_or(0))
        .sum();
    let evidence = json!({
        "generated_at": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "videos_analyzed": videos.len(),
        "total_views_analyzed": total_views,
        "top_tags": top_tags,
        "autocomplete": autocomplete,
        "top_videos": videos.into_iter().take(25).collect::<Vec<_>>(),
    });
    if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(
        out_path,
        serde_json::to_string_pretty(&evidence).unwrap_or_else(|_| "{}".to_string()),
    )?;
    Ok(evidence)
}

/// Return normalized SEO evidence counters across current and legacy JSON layouts.
pub fn summarize_seo_evidence_meta(evidence: &JsonValue) -> JsonValue {
    let top_tags = evidence
        .get("top_tags")
        .or_else(|| evidence.get("top_benchmark_tags"))
        .and_then(JsonValue::as_array);
    let top_tags_count = top_tags.map(|a| a.len()).unwrap_or(0);
    let mut videos_count = evidence
        .get("videos_analyzed")
        .and_then(JsonValue::as_u64)
        .unwrap_or(0) as usize;
    if videos_count == 0 {
        let mut ch_vids = 0usize;
        if let Some(channels) = evidence.get("channels") {
            let iter_vals: Vec<&JsonValue> = match channels {
                JsonValue::Object(m) => m.values().collect(),
                JsonValue::Array(a) => a.iter().collect(),
                _ => Vec::new(),
            };
            for ch in iter_vals {
                ch_vids += ch
                    .get("top_videos")
                    .or_else(|| ch.get("videos"))
                    .and_then(JsonValue::as_array)
                    .map(|a| a.len())
                    .unwrap_or(0);
            }
        }
        let srch_len = evidence
            .get("top_search_videos_with_tags")
            .and_then(JsonValue::as_array)
            .map(|a| a.len())
            .unwrap_or(0);
        videos_count = ch_vids + srch_len;
    }
    json!({
        "available": videos_count > 0 || top_tags_count > 0,
        "generated_at": evidence.get("generated_at").cloned().unwrap_or(JsonValue::Null),
        "videos_analyzed": videos_count,
        "top_tags_count": top_tags_count,
    })
}

pub fn summarize_seo_evidence(evidence: &JsonValue) -> String {
    let mut top_tags = Vec::new();
    if let Some(arr) = evidence
        .get("top_tags")
        .or_else(|| evidence.get("top_benchmark_tags"))
        .and_then(JsonValue::as_array)
    {
        for row in arr.iter().take(25) {
            if let Some(tag) = row.get("tag").and_then(JsonValue::as_str) {
                let cnt = row.get("count").and_then(JsonValue::as_u64).unwrap_or(1);
                top_tags.push(format!("{tag} ({cnt}x)"));
            } else if let Some(pair) = row.as_array() {
                if pair.len() >= 2 {
                    let t = pair[0].as_str().unwrap_or("");
                    let cnt = pair[1].as_u64().unwrap_or(1);
                    top_tags.push(format!("{t} ({cnt}x)"));
                }
            }
        }
    }
    let mut ac_lines = Vec::new();
    if let Some(map) = evidence
        .get("autocomplete")
        .or_else(|| evidence.get("youtube_autocomplete_us"))
        .or_else(|| evidence.get("youtube_autocomplete"))
        .and_then(JsonValue::as_object)
    {
        for (seed, val) in map.iter().take(8) {
            if let Some(items) = val.as_array() {
                let joined: Vec<&str> =
                    items.iter().filter_map(JsonValue::as_str).take(6).collect();
                if !joined.is_empty() {
                    ac_lines.push(format!("- {seed}: {}", joined.join(", ")));
                }
            }
        }
    }
    let mut top_titles = Vec::new();
    if let Some(arr) = evidence
        .get("top_videos")
        .or_else(|| evidence.get("top_search_videos_with_tags"))
        .and_then(JsonValue::as_array)
    {
        for v in arr.iter().take(10) {
            let t = v.get("title").and_then(JsonValue::as_str).unwrap_or("");
            let views = v.get("views").and_then(JsonValue::as_u64).unwrap_or(0);
            top_titles.push(format!("- {t} ({views} views)"));
        }
    }
    let meta = summarize_seo_evidence_meta(evidence);
    let vid_count = meta
        .get("videos_analyzed")
        .and_then(JsonValue::as_u64)
        .unwrap_or(0);
    format!(
        "EMPIRICAL SEO EVIDENCE ({vid_count} competitor videos analyzed):\n\
         PROVEN HIGH-FREQUENCY TAGS: {}\n\
         US YOUTUBE AUTOCOMPLETE QUERIES:\n{}\n\
         TOP VIRAL COMPETITOR TITLES:\n{}",
        top_tags.join(", "),
        ac_lines.join("\n"),
        top_titles.join("\n")
    )
}

fn clamp_hook_lines(raw_lines: &[String], fallback: (&str, &str)) -> Vec<String> {
    let cleaned: Vec<String> = raw_lines
        .iter()
        .map(|s| {
            s.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_uppercase()
        })
        .filter(|s| !s.is_empty())
        .collect();
    let cap18 = |s: &str| s.chars().take(18).collect::<String>();
    if cleaned.len() >= 2 {
        return vec![cap18(&cleaned[0]), cap18(&cleaned[1])];
    }
    if cleaned.len() == 1 {
        let words: Vec<&str> = cleaned[0].split_whitespace().collect();
        if words.len() >= 2 {
            let mid = (words.len() / 2).max(1);
            return vec![
                cap18(&words[..mid].join(" ")),
                cap18(&words[mid..].join(" ")),
            ];
        }
        return vec![cap18(&cleaned[0]), fallback.1.to_string()];
    }
    vec![fallback.0.to_string(), fallback.1.to_string()]
}

/// Build validated YouTube Data API v3 video metadata (`snippet` + `status`).
pub fn build_video_metadata(
    title: &str,
    description: &str,
    tags: &[String],
    category_id: &str,
    privacy_status: &str,
    publish_at: Option<&str>,
    default_language: &str,
) -> ProviderResult<JsonValue> {
    if !VALID_PRIVACY.contains(&privacy_status) {
        return Err(ProviderError::invalid_input(
            "youtube",
            format!(
                "Invalid privacy_status '{privacy_status}'; expected one of {VALID_PRIVACY:?}."
            ),
        ));
    }
    let clean_title: String = title.trim().chars().take(100).collect();
    let clean_desc: String = description.trim().chars().take(5000).collect();
    let mut dedup_tags = Vec::new();
    let mut seen = HashSet::new();
    let mut total_chars = 0usize;
    for raw in tags {
        let t = raw.trim();
        let low = t.to_ascii_lowercase();
        if t.is_empty() || seen.contains(&low) {
            continue;
        }
        if total_chars + t.chars().count() > 480 {
            break;
        }
        seen.insert(low);
        total_chars += t.chars().count();
        dedup_tags.push(t.to_string());
    }
    let eff_privacy = if publish_at.is_some_and(|s| !s.trim().is_empty()) {
        "private"
    } else {
        privacy_status
    };
    let mut status = json!({
        "privacyStatus": eff_privacy,
        "selfDeclaredMadeForKids": false,
    });
    if let (Some(pa), Some(obj)) = (
        publish_at.filter(|s| !s.trim().is_empty()),
        status.as_object_mut(),
    ) {
        obj.insert("publishAt".to_string(), json!(pa));
    }
    Ok(json!({
        "snippet": {
            "title": clean_title,
            "description": clean_desc,
            "tags": dedup_tags,
            "categoryId": category_id,
            "defaultLanguage": default_language,
            "defaultAudioLanguage": default_language,
        },
        "status": status,
    }))
}

/// Generate evidence-backed YouTube metadata, chapters & A/B thumbnail specs via typed LLM bridge.
pub async fn build_episode_youtube_package(
    episode: &JsonValue,
    output_dir: &Path,
    evidence_path: &Path,
    schedule_utc: &str,
    bridge: &dyn StructuredLlmBridge,
) -> ProviderResult<JsonValue> {
    build_episode_youtube_package_with_learnings(
        episode,
        output_dir,
        evidence_path,
        schedule_utc,
        bridge,
        &[],
    )
    .await
}

/// Generate empirical YouTube SEO packaging JSON injecting `channel_manager.yaml` title rules
/// and recent actionable `channel_learnings`.
pub async fn build_episode_youtube_package_with_learnings(
    episode: &JsonValue,
    output_dir: &Path,
    evidence_path: &Path,
    schedule_utc: &str,
    bridge: &dyn StructuredLlmBridge,
    learnings: &[String],
) -> ProviderResult<JsonValue> {
    let evidence: JsonValue = if evidence_path.is_file() {
        serde_json::from_str(&std::fs::read_to_string(evidence_path)?).unwrap_or_else(
            |_| json!({"videos_analyzed": 0, "top_tags": [], "autocomplete": {}, "top_videos": []}),
        )
    } else {
        json!({"videos_analyzed": 0, "top_tags": [], "autocomplete": {}, "top_videos": []})
    };

    let mut alignment_path = safe_child_path(output_dir, "story_alignment.json")?;
    if !alignment_path.is_file() {
        alignment_path = safe_child_path(output_dir, "timeline.json")?;
    }
    let audio_manifest_path = safe_child_path(output_dir, "audio_manifest.json")?;
    let mut chapters = extract_chapters_from_alignment(&alignment_path, 6);
    if chapters.len() <= 1 && audio_manifest_path.is_file() {
        let from_manifest = extract_chapters_from_audio_manifest(&audio_manifest_path, 6);
        if from_manifest.len() > chapters.len() {
            chapters = from_manifest;
        }
    }
    let chapter_guide = chapters
        .iter()
        .map(|c| {
            format!(
                "{} — {}",
                c.get("timestamp")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("00:00"),
                c.get("excerpt").and_then(JsonValue::as_str).unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let script_excerpt: String = episode
        .get("script_final")
        .or_else(|| episode.get("script_draft"))
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .chars()
        .take(3600)
        .collect();

    let title_rules_block = load_title_rules_guidance();
    let learnings_block = if learnings.is_empty() {
        String::new()
    } else {
        let bullets = learnings
            .iter()
            .take(10)
            .map(|l| format!("- {l}"))
            .collect::<Vec<_>>()
            .join("\n");
        format!("\nRECENT CHANNEL LEARNINGS (apply strictly):\n{bullets}\n")
    };

    let system_instruction = "You are the Channel Manager & YouTube Horror SEO Strategist for 'Mr. Kane's Horror Stories'. \
        Every tag and title pattern MUST be grounded strictly in the provided empirical SEO evidence, title rules, and channel learnings. \
        Title A MUST use a sharp warning-condition imperative ('If ... DON'T ...') or concrete uncanny curiosity hook (<= 78 chars). \
        Title B MUST be a distinct high-CTR hook angle — NEVER use generic '| Reddit Horror Story', '(Full Story)', or keyword-list titles. \
        Thumbnails MUST follow the viral Left-Text -> Right-Subject layout (pitch-black empty left 50% \
        for text overlay, photorealistic dread or night CCTV subject on right 45%, zero text inside image).";
    let rules_section = if title_rules_block.is_empty() {
        String::new()
    } else {
        format!("\n{title_rules_block}\n")
    };
    let user_prompt = format!(
        "EPISODE ORIGINAL TITLE: {}\nSOURCE URL: {}\n\n{}{}{}\n\
         EXACT CHAPTER TIMESTAMPS (preserve timestamps verbatim, write atmospheric 2-5 word titles):\n{chapter_guide}\n\n\
         SCRIPT EXCERPT:\n{script_excerpt}\n\n\
         Return strict JSON with title_a, title_b, description, tags (14-16), thumb_a_hook_lines (2 lines), \
         thumb_a_prompt, thumb_b_hook_lines (2 lines), thumb_b_prompt.",
        episode.get("title").and_then(JsonValue::as_str).unwrap_or(""),
        episode.get("source_url").and_then(JsonValue::as_str).unwrap_or(""),
        summarize_seo_evidence(&evidence),
        rules_section,
        learnings_block,
    );

    let raw = bridge
        .generate_json(
            "youtube_package",
            &user_prompt,
            system_instruction,
            &youtube_package_schema(),
        )
        .await?;

    let schedule_vn = if !schedule_utc.trim().is_empty() {
        DateTime::parse_from_rfc3339(schedule_utc)
            .map(|dt| {
                dt.with_timezone(&vn_offset())
                    .format("%Y-%m-%d %H:%M VN")
                    .to_string()
            })
            .unwrap_or_default()
    } else {
        String::new()
    };

    let str_list = |k: &str| -> Vec<String> {
        raw.get(k)
            .and_then(JsonValue::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(JsonValue::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };

    let orig_title = episode
        .get("title")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let title_a: String = raw
        .get("title_a")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(orig_title)
        .trim()
        .chars()
        .take(100)
        .collect();
    let title_b: String = raw
        .get("title_b")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(orig_title)
        .trim()
        .chars()
        .take(100)
        .collect();
    let description: String = raw
        .get("description")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(5000)
        .collect();
    let tags: Vec<String> = str_list("tags").into_iter().take(18).collect();
    let hook_a = clamp_hook_lines(&str_list("thumb_a_hook_lines"), ("DO NOT", "LOOK BACK"));
    let hook_b = clamp_hook_lines(&str_list("thumb_b_hook_lines"), ("NO ONE", "WAS THERE"));

    let pkg = json!({
        "episode_id": episode.get("id").and_then(JsonValue::as_str).unwrap_or(""),
        "original_title": orig_title,
        "source_url": episode.get("source_url").and_then(JsonValue::as_str).unwrap_or(""),
        "schedule_utc": schedule_utc,
        "schedule_vn": schedule_vn,
        "title_a": title_a,
        "title_b": title_b,
        "description": description,
        "tags": tags,
        "thumb_a_hook_lines": hook_a,
        "thumb_a_prompt": raw.get("thumb_a_prompt").and_then(JsonValue::as_str).unwrap_or("").trim(),
        "thumb_b_hook_lines": hook_b,
        "thumb_b_prompt": raw.get("thumb_b_prompt").and_then(JsonValue::as_str).unwrap_or("").trim(),
        "seo_evidence_generated_at": evidence.get("generated_at").and_then(JsonValue::as_str).unwrap_or(""),
    });

    std::fs::create_dir_all(output_dir)?;
    std::fs::write(
        safe_child_path(output_dir, "youtube_package.json")?,
        serde_json::to_string_pretty(&pkg).unwrap_or_else(|_| "{}".to_string()),
    )?;
    std::fs::write(
        safe_child_path(output_dir, "youtube_description.txt")?,
        &description,
    )?;
    Ok(pkg)
}

/// Generate and compose 1280x720 (<1.95 MB) `thumbnail_a.jpg` and `thumbnail_b.jpg`.
pub async fn generate_episode_thumbnails(
    output_dir: &Path,
    pkg: &JsonValue,
    bridge: &dyn StructuredLlmBridge,
    overwrite: bool,
) -> ProviderResult<BTreeMap<String, PathBuf>> {
    std::fs::create_dir_all(output_dir)?;
    let mut outputs = BTreeMap::new();
    for (variant, prompt_key, hook_key) in [
        ("a", "thumb_a_prompt", "thumb_a_hook_lines"),
        ("b", "thumb_b_prompt", "thumb_b_hook_lines"),
    ] {
        let final_jpg = safe_child_path(output_dir, &format!("thumbnail_{variant}.jpg"))?;
        let raw_png = safe_child_path(output_dir, &format!("thumbnail_{variant}_raw.png"))?;
        if !final_jpg.is_file() || overwrite {
            if !raw_png.is_file() || overwrite {
                let prompt = pkg
                    .get(prompt_key)
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .trim();
                if prompt.is_empty() {
                    return Err(ProviderError::invalid_input(
                        "youtube",
                        format!("Missing {prompt_key} in youtube_package.json"),
                    ));
                }
                let img_bytes = bridge
                    .generate_image("youtube_thumbnail", prompt, "16:9", "1K", "opaque")
                    .await?;
                std::fs::write(&raw_png, img_bytes)?;
            }
            let hook_lines: Vec<String> = pkg
                .get(hook_key)
                .and_then(JsonValue::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(JsonValue::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            compose_thumbnail_with_hook(&raw_png, &final_jpg, &hook_lines, 1)?;
        }
        outputs.insert(format!("thumbnail_{variant}"), final_jpg);
    }
    Ok(outputs)
}

/// Resumable YouTube Data API v3 upload using 16 MB chunks and HTTP 308 Range resume.
pub async fn upload_video_resumable(
    video_path: &Path,
    metadata: &JsonValue,
    access_token: &str,
    chunk_size: usize,
    upload_base: Option<&str>,
) -> ProviderResult<String> {
    if !video_path.is_file() {
        return Err(ProviderError::invalid_input(
            "youtube",
            format!("Video file not found: {}", video_path.display()),
        ));
    }
    let file_size = std::fs::metadata(video_path)?.len();
    let base = upload_base
        .unwrap_or(DEFAULT_YOUTUBE_UPLOAD_BASE)
        .trim_end_matches('/');
    let init_url = format!("{base}/videos?uploadType=resumable&part=snippet,status");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(600))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| {
            ProviderError::unavailable("youtube", format!("Failed to build HTTP client: {e}"))
        })?;
    let auth_val = HeaderValue::from_str(&format!("Bearer {access_token}"))
        .map_err(|e| ProviderError::invalid_input("youtube", e.to_string()))?;

    let init_resp = client
        .post(&init_url)
        .header(AUTHORIZATION, auth_val.clone())
        .header(
            CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=UTF-8"),
        )
        .header(
            "X-Upload-Content-Length",
            HeaderValue::from_str(&file_size.to_string())
                .unwrap_or_else(|_| HeaderValue::from_static("0")),
        )
        .header(
            "X-Upload-Content-Type",
            HeaderValue::from_static("video/mp4"),
        )
        .json(metadata)
        .send()
        .await
        .map_err(|e| {
            ProviderError::unavailable(
                "youtube",
                format!(
                    "YouTube resumable init failed: {}",
                    strip_url_credentials(&e.to_string())
                ),
            )
        })?;
    let init_status = init_resp.status().as_u16();
    let upload_url = init_resp
        .headers()
        .get(LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if !(200..300).contains(&init_status) {
        let body =
            String::from_utf8_lossy(&init_resp.bytes().await.unwrap_or_default()).into_owned();
        return Err(classify_http_status(
            init_status,
            &body,
            "youtube",
            &init_url,
        ));
    }
    if upload_url.is_empty() {
        return Err(ProviderError::bad_output(
            "youtube",
            "YouTube resumable upload init did not return a Location header.",
        ));
    }

    let eff_chunk = chunk_size.max(256 * 1024);
    if file_size as usize <= eff_chunk {
        let data = std::fs::read(video_path)?;
        let resp = client
            .put(&upload_url)
            .header(AUTHORIZATION, auth_val)
            .header(CONTENT_TYPE, HeaderValue::from_static("video/mp4"))
            .header(
                CONTENT_LENGTH,
                HeaderValue::from_str(&file_size.to_string())
                    .unwrap_or_else(|_| HeaderValue::from_static("0")),
            )
            .body(data)
            .send()
            .await
            .map_err(|e| {
                ProviderError::unavailable("youtube", strip_url_credentials(&e.to_string()))
            })?;
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.unwrap_or_default();
        if !(200..300).contains(&status) {
            return Err(classify_http_status(
                status,
                &String::from_utf8_lossy(&bytes),
                "youtube",
                &upload_url,
            ));
        }
        let payload: JsonValue = serde_json::from_slice(&bytes).map_err(|e| {
            ProviderError::bad_output("youtube", format!("Invalid YouTube upload JSON: {e}"))
        })?;
        return payload
            .get("id")
            .and_then(JsonValue::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                ProviderError::bad_output("youtube", "YouTube upload response missing video id")
            });
    }

    let mut file = std::fs::File::open(video_path)?;
    let mut offset: u64 = 0;
    let mut buf = vec![0u8; eff_chunk];
    while offset < file_size {
        file.seek(SeekFrom::Start(offset))?;
        let read_n = file.read(&mut buf)?;
        if read_n == 0 {
            break;
        }
        let end = offset + read_n as u64 - 1;
        let range_hdr = format!("bytes {offset}-{end}/{file_size}");
        let resp = client
            .put(&upload_url)
            .header(AUTHORIZATION, auth_val.clone())
            .header(CONTENT_TYPE, HeaderValue::from_static("video/mp4"))
            .header(
                CONTENT_LENGTH,
                HeaderValue::from_str(&read_n.to_string())
                    .unwrap_or_else(|_| HeaderValue::from_static("0")),
            )
            .header(
                CONTENT_RANGE,
                HeaderValue::from_str(&range_hdr)
                    .map_err(|e| ProviderError::invalid_input("youtube", e.to_string()))?,
            )
            .body(buf[..read_n].to_vec())
            .send()
            .await
            .map_err(|e| {
                ProviderError::unavailable("youtube", strip_url_credentials(&e.to_string()))
            })?;
        let status = resp.status().as_u16();
        if status == 308 {
            let next_offset = resp
                .headers()
                .get(RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.rsplit_once('-').map(|(_, hi)| hi))
                .and_then(|hi| hi.trim().parse::<u64>().ok())
                .map(|hi| hi + 1)
                .unwrap_or(end + 1);
            offset = next_offset;
            continue;
        }
        let bytes = resp.bytes().await.unwrap_or_default();
        if !(200..300).contains(&status) {
            return Err(classify_http_status(
                status,
                &String::from_utf8_lossy(&bytes),
                "youtube",
                &upload_url,
            ));
        }
        let payload: JsonValue = serde_json::from_slice(&bytes).map_err(|e| {
            ProviderError::bad_output("youtube", format!("Invalid YouTube chunk JSON: {e}"))
        })?;
        if let Some(id) = payload.get("id").and_then(JsonValue::as_str) {
            return Ok(id.to_string());
        }
        offset = end + 1;
    }

    Err(ProviderError::bad_output(
        "youtube",
        "YouTube resumable upload reached EOF without returning a video id.",
    ))
}

/// Upload a custom JPEG thumbnail for a YouTube video.
pub async fn upload_thumbnail(
    video_id: &str,
    thumb_jpg: &Path,
    access_token: &str,
    upload_base: Option<&str>,
) -> ProviderResult<JsonValue> {
    let base = upload_base
        .unwrap_or(DEFAULT_YOUTUBE_UPLOAD_BASE)
        .trim_end_matches('/');
    let url = format!(
        "{base}/thumbnails/set?videoId={}",
        urlencoding::encode(video_id)
    );
    let client = build_http_client(60.0)?;
    let bytes = std::fs::read(thumb_jpg)?;
    let resp = client
        .post(&url)
        .bearer_auth(access_token)
        .header(CONTENT_TYPE, HeaderValue::from_static("image/jpeg"))
        .body(bytes)
        .send()
        .await
        .map_err(|e| {
            ProviderError::unavailable("youtube", strip_url_credentials(&e.to_string()))
        })?;
    let status = resp.status().as_u16();
    let body = resp.bytes().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(classify_http_status(
            status,
            &String::from_utf8_lossy(&body),
            "youtube",
            &url,
        ));
    }
    serde_json::from_slice(&body).map_err(|e| {
        ProviderError::bad_output("youtube", format!("Invalid thumbnail upload JSON: {e}"))
    })
}

/// Upload an English SRT caption track via multipart upload.
pub async fn upload_captions_srt(
    video_id: &str,
    srt_path: &Path,
    access_token: &str,
    language: &str,
    name: &str,
    upload_base: Option<&str>,
) -> ProviderResult<JsonValue> {
    let base = upload_base
        .unwrap_or(DEFAULT_YOUTUBE_UPLOAD_BASE)
        .trim_end_matches('/');
    let url = format!("{base}/captions?part=snippet&uploadType=multipart");
    let meta = json!({
        "snippet": {
            "videoId": video_id,
            "language": language,
            "name": name,
            "isDraft": false,
        }
    });
    let meta_part = Part::text(meta.to_string())
        .mime_str("application/json; charset=UTF-8")
        .map_err(|e| ProviderError::invalid_input("youtube", e.to_string()))?;
    let srt_part = Part::bytes(std::fs::read(srt_path)?)
        .file_name("subtitles.srt")
        .mime_str("application/octet-stream")
        .map_err(|e| ProviderError::invalid_input("youtube", e.to_string()))?;
    let form = Form::new()
        .part("metadata", meta_part)
        .part("media", srt_part);
    let client = build_http_client(60.0)?;
    let resp = client
        .post(&url)
        .bearer_auth(access_token)
        .multipart(form)
        .send()
        .await
        .map_err(|e| {
            ProviderError::unavailable("youtube", strip_url_credentials(&e.to_string()))
        })?;
    let status = resp.status().as_u16();
    let body = resp.bytes().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(classify_http_status(
            status,
            &String::from_utf8_lossy(&body),
            "youtube",
            &url,
        ));
    }
    serde_json::from_slice(&body).map_err(|e| {
        ProviderError::bad_output("youtube", format!("Invalid captions upload JSON: {e}"))
    })
}

/// One-call pipeline: SEO evidence -> SRT -> LLM metadata -> Thumbnail A/B -> DB save.
#[allow(clippy::too_many_arguments)]
pub async fn prepare_episode_youtube_package(
    episode: &JsonValue,
    output_dir: &Path,
    repository: Option<&StudioRepository>,
    evidence_path: Option<&Path>,
    schedule_vn_hour: u32,
    refresh_seo: bool,
    overwrite_thumbnails: bool,
    bridge: Option<&dyn StructuredLlmBridge>,
    env_path: Option<&Path>,
) -> ProviderResult<JsonValue> {
    let data_root = output_dir
        .parent()
        .and_then(Path::parent)
        .unwrap_or_else(|| Path::new("data"));
    let ev_path = evidence_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| data_root.join("youtube_seo_evidence.json"));
    let env_file = env_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(".env"));
    let env_map = load_env(&env_file);

    if refresh_seo || !ev_path.is_file() {
        if let Ok(token) = refresh_access_token(&env_map, None).await {
            let _ = harvest_youtube_seo_evidence(
                &token,
                &ev_path,
                &DEFAULT_COMPETITOR_HANDLES,
                &DEFAULT_AUTOCOMPLETE_SEEDS,
                None,
                None,
            )
            .await;
        }
    }

    let mut alignment_path = safe_child_path(output_dir, "story_alignment.json")?;
    if !alignment_path.is_file() {
        alignment_path = safe_child_path(output_dir, "timeline.json")?;
    }
    let audio_manifest_path = safe_child_path(output_dir, "audio_manifest.json")?;
    let srt_path = safe_child_path(output_dir, "subtitles.srt")?;
    let srt_cues = if alignment_path.is_file() {
        generate_srt_from_alignment(&alignment_path, &srt_path)?
    } else if audio_manifest_path.is_file() {
        generate_srt_from_audio_manifest(&audio_manifest_path, &srt_path)?
    } else {
        0
    };

    let schedule_utc = match refresh_access_token(&env_map, None).await {
        Ok(tok) => {
            let occupied = fetch_occupied_vn_publish_dates(&tok, None).await;
            next_daily_vn_publish_iso(schedule_vn_hour, 0, None, &occupied)
        }
        Err(_) => next_daily_vn_publish_iso(schedule_vn_hour, 0, None, &HashSet::new()),
    };

    let owned_combined;
    let owned_adapter;
    let active_bridge: &dyn StructuredLlmBridge = match bridge {
        Some(b) => b,
        None => match crate::capabilities::StudioCapabilities::from_environment(None)
            .resolve_combined_bridge()
        {
            Ok(combined) => {
                owned_combined = combined;
                owned_combined.as_ref()
            }
            Err(_) => {
                owned_adapter = build_gemini_adapter(None)?;
                &owned_adapter
            }
        },
    };

    let recent_learnings: Vec<String> = repository
        .and_then(|repo| {
            let pid = episode
                .get("project_id")
                .and_then(JsonValue::as_str)
                .filter(|s| !s.is_empty());
            repo.list_channel_learnings(pid, 10).ok()
        })
        .map(|rows| {
            rows.into_iter()
                .filter_map(|r| r.get("lesson").and_then(JsonValue::as_str).map(str::to_string))
                .filter(|s| !s.trim().is_empty())
                .collect()
        })
        .unwrap_or_default();

    let pkg = build_episode_youtube_package_with_learnings(
        episode,
        output_dir,
        &ev_path,
        &schedule_utc,
        active_bridge,
        &recent_learnings,
    )
    .await?;
    let thumbs =
        generate_episode_thumbnails(output_dir, &pkg, active_bridge, overwrite_thumbnails).await?;

    let thumb_a = thumbs
        .get("thumbnail_a")
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let thumb_b = thumbs
        .get("thumbnail_b")
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    if let Some(repo) = repository {
        if let Some(ep_id) = episode.get("id").and_then(JsonValue::as_str) {
            let srt_text = if srt_path.is_file() {
                std::fs::read_to_string(&srt_path).unwrap_or_default()
            } else {
                String::new()
            };
            let tags: Vec<String> = pkg
                .get("tags")
                .and_then(JsonValue::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(JsonValue::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let input = EpisodePackageInput {
                title: pkg
                    .get("title_a")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_string(),
                description: pkg
                    .get("description")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_string(),
                tags,
                chapters: Vec::new(),
                srt_text,
                thumbnail_a_path: thumb_a.clone(),
                thumbnail_b_path: thumb_b.clone(),
                scheduled_for: Some(schedule_utc),
                publish_status: Some("ready".to_string()),
            };
            let _ = repo.save_episode_package(ep_id, &input);
        }
    }

    Ok(json!({
        "package": pkg,
        "srt_cues": srt_cues,
        "thumbnail_a": thumb_a,
        "thumbnail_b": thumb_b,
    }))
}

/// Upload master video + chosen A/B thumbnail + schedule to YouTube and record receipt in `studio.db`.
#[allow(clippy::too_many_arguments)]
pub async fn publish_episode_to_youtube(
    episode_id: &str,
    output_dir: &Path,
    repository: Option<&StudioRepository>,
    thumbnail_variant: &str,
    title_variant: &str,
    privacy: &str,
    publish_at: Option<&str>,
    schedule_vn_hour: Option<u32>,
    access_token: Option<&str>,
    env_path: Option<&Path>,
    api_base: Option<&str>,
    upload_base: Option<&str>,
) -> ProviderResult<JsonValue> {
    let Some(video_path) = resolve_master_video_path(output_dir) else {
        return Err(ProviderError::invalid_input(
            "youtube",
            format!("No rendered master video found in {}", output_dir.display()),
        ));
    };

    let pkg_file = safe_child_path(output_dir, "youtube_package.json")?;
    let pkg: JsonValue = if pkg_file.is_file() {
        serde_json::from_str(&std::fs::read_to_string(&pkg_file)?).unwrap_or_else(|_| json!({}))
    } else {
        json!({})
    };
    let desc_file = safe_child_path(output_dir, "youtube_description.txt")?;
    let description = if desc_file.is_file() {
        std::fs::read_to_string(&desc_file).unwrap_or_default()
    } else {
        pkg.get("description")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string()
    };

    let t_var = if title_variant.eq_ignore_ascii_case("b") {
        "b"
    } else {
        "a"
    };
    let th_var = if thumbnail_variant.eq_ignore_ascii_case("b") {
        "b"
    } else {
        "a"
    };
    let title = pkg
        .get(format!("title_{t_var}"))
        .or_else(|| pkg.get("title_a"))
        .or_else(|| pkg.get("original_title"))
        .and_then(JsonValue::as_str)
        .unwrap_or(episode_id)
        .trim()
        .to_string();
    let tags: Vec<String> = pkg
        .get("tags")
        .and_then(JsonValue::as_array)
        .map(|a| {
            a.iter()
                .filter_map(JsonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let mut thumb_path = safe_child_path(output_dir, &format!("thumbnail_{th_var}.jpg"))?;
    if !thumb_path.is_file() {
        thumb_path = safe_child_path(output_dir, "thumbnail_a.jpg")?;
    }

    let token = match access_token {
        Some(t) if !t.is_empty() => t.to_string(),
        _ => {
            let env_file = env_path
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(".env"));
            refresh_access_token(&load_env(&env_file), None).await?
        }
    };

    let resolved_publish_at = match publish_at.map(str::trim).filter(|s| !s.is_empty()) {
        Some(pa) => Some(pa.to_string()),
        None if privacy == "private" => match schedule_vn_hour {
            Some(hr) => {
                let occupied = fetch_occupied_vn_publish_dates(&token, api_base).await;
                Some(next_daily_vn_publish_iso(hr, 0, None, &occupied))
            }
            None => None,
        },
        None => None,
    };

    let metadata = build_video_metadata(
        &title,
        &description,
        &tags,
        "24",
        privacy,
        resolved_publish_at.as_deref(),
        "en",
    )?;
    let video_id = upload_video_resumable(
        &video_path,
        &metadata,
        &token,
        CHUNK_SIZE_BYTES,
        upload_base,
    )
    .await?;
    let watch_url = format!("https://www.youtube.com/watch?v={video_id}");
    let studio_url = format!("https://studio.youtube.com/video/{video_id}/edit");

    let thumb_ok = if thumb_path.is_file() {
        upload_thumbnail(&video_id, &thumb_path, &token, upload_base)
            .await
            .is_ok()
    } else {
        false
    };

    let eff_privacy = metadata
        .get("status")
        .and_then(|s| s.get("privacyStatus"))
        .and_then(JsonValue::as_str)
        .unwrap_or(privacy);
    let eff_title = metadata
        .get("snippet")
        .and_then(|s| s.get("title"))
        .and_then(JsonValue::as_str)
        .unwrap_or(&title);
    let tags_count = metadata
        .get("snippet")
        .and_then(|s| s.get("tags"))
        .and_then(JsonValue::as_array)
        .map(|a| a.len())
        .unwrap_or(0);
    let video_file = video_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();

    let receipt = json!({
        "episode_id": episode_id,
        "youtube_video_id": video_id,
        "watch_url": watch_url,
        "studio_url": studio_url,
        "privacy": eff_privacy,
        "publish_at": resolved_publish_at,
        "title": eff_title,
        "title_variant": t_var,
        "thumbnail_variant": th_var,
        "tags_count": tags_count,
        "thumbnail_uploaded": thumb_ok,
        "captions_uploaded": false,
        "video_file": video_file,
    });
    std::fs::write(
        safe_child_path(output_dir, "youtube_publication.json")?,
        serde_json::to_string_pretty(&receipt).unwrap_or_else(|_| "{}".to_string()),
    )?;

    if let Some(repo) = repository {
        let status_str = if resolved_publish_at.is_some() {
            "scheduled"
        } else {
            eff_privacy
        };
        let _ = repo.record_publication(
            episode_id,
            "youtube",
            &video_id,
            &watch_url,
            status_str,
            resolved_publish_at.as_deref(),
            &studio_url,
            Some(&receipt),
        );
    }
    Ok(receipt)
}
