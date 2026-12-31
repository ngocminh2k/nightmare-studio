//! Cài đặt (`/settings`) — "Phòng chiếu lúc nửa đêm" redesign (P4b, mockup 06).
//!
//! Tabs qua `?tab=` (link chia sẻ được): Provider (`provider`, mặc định) · YouTube (`youtube`) ·
//! Ngân sách & lịch (`ngansach`) · Nâng cao (`nangcao`).
//!
//! Mọi thao tác ghi đều gọi API thật: `PUT /api/settings`, `POST /api/providers/models/refresh-credits`,
//! `POST /api/kill`, `POST /api/youtube/oauth/start|verify`. Kill switch luôn hỏi xác nhận trước.
//! Dịch vụ nền chỉ báo "có cấu hình / chưa cấu hình / không theo dõi" vì máy chủ chưa có đầu dò cổng.

use serde_json::{json, Value};
use wasm_bindgen_futures::spawn_local;
use web_sys::{HtmlInputElement, HtmlSelectElement};
use yew::prelude::*;
use yew_router::prelude::{use_navigator, Navigator};

use crate::acp::AcpHealth;
use crate::api::{post_empty_json, post_json, put_json, use_query_param, use_resource};
use crate::components::app_shell::AppLink;
use crate::components::ui::noir::{Chip, ErrorNote, LoadingNote, PageHead};
use crate::format::stamp;
use crate::routes::Route;
use crate::views::advanced_panels::{AcpPanel, SystemLogsPanel};
use crate::types::{
    EditableSettingsConfig, FlowAccountsState, KillSwitchState, ModelsPayload, ModelStatusInfo,
    ProductionScheduleEntry, ProductionSchedules, Providers, SettingsPayload, Unavailable,
    YouTubeOAuthStatus,
};

// ── tabs ────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Provider,
    Youtube,
    Budget,
    Advanced,
}

impl Tab {
    const ALL: [Tab; 4] = [Tab::Provider, Tab::Youtube, Tab::Budget, Tab::Advanced];

    fn from_param(raw: &str) -> Tab {
        match raw.trim().to_ascii_lowercase().as_str() {
            "youtube" => Tab::Youtube,
            "ngansach" | "budget" => Tab::Budget,
            "nangcao" | "advanced" => Tab::Advanced,
            _ => Tab::Provider,
        }
    }

    fn slug(self) -> &'static str {
        match self {
            Tab::Provider => "provider",
            Tab::Youtube => "youtube",
            Tab::Budget => "ngansach",
            Tab::Advanced => "nangcao",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Tab::Provider => "Nhà cung cấp",
            Tab::Youtube => "YouTube",
            Tab::Budget => "Ngân sách",
            Tab::Advanced => "Nâng cao",
        }
    }

    fn href(self) -> String {
        format!("/settings?tab={}", self.slug())
    }
}

// ── provider / model helpers ────────────────────────────────────────────────

fn provider_configured(providers: &Providers, keys: &[&str]) -> bool {
    keys.iter().any(|k| {
        providers
            .get(*k)
            .and_then(|p| p.configured)
            .unwrap_or(false)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModelKind {
    Llm,
    Image,
    Video,
}

fn model_list(models: &ModelsPayload, kind: ModelKind) -> &[ModelStatusInfo] {
    match kind {
        ModelKind::Llm => &models.llm,
        ModelKind::Image => &models.image,
        ModelKind::Video => &models.video,
    }
}

fn model_alive(models: Option<&ModelsPayload>, kind: ModelKind, id: &str) -> Option<bool> {
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    model_list(models?, kind)
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(id))
        .map(|m| m.alive)
}

fn model_option_ids(models: Option<&ModelsPayload>, kind: ModelKind, current: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(m) = models {
        for s in model_list(m, kind) {
            let id = s.id.trim();
            if !id.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(id)) {
                out.push(id.to_string());
            }
        }
    }
    let cur = current.trim();
    if !cur.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(cur)) {
        out.push(cur.to_string());
    }
    out
}

fn model_option_label(models: Option<&ModelsPayload>, kind: ModelKind, id: &str) -> String {
    let Some(m) = models else {
        return id.to_string();
    };
    let list = model_list(m, kind);
    if list.is_empty() {
        return id.to_string();
    }
    match list.iter().find(|s| s.id.eq_ignore_ascii_case(id.trim())) {
        Some(s) if s.alive => format!("{id} · khả dụng"),
        Some(s) => {
            let reason = s
                .reason
                .clone()
                .filter(|r| !r.trim().is_empty())
                .unwrap_or_else(|| "không khả dụng".to_string());
            format!("{id} · {reason}")
        }
        None => format!("{id} · không có trong danh sách"),
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ProvRow {
    icon: &'static str,
    tone: &'static str,
    title: String,
    sub: String,
    ready: bool,
    state: &'static str,
}

fn icon_tone(tone: &str) -> Option<&'static str> {
    match tone {
        "e" => Some("ns-e"),
        "g" => Some("ns-g"),
        "v" => Some("ns-v"),
        "s" => Some("ns-s"),
        _ => None,
    }
}

fn ready_state(configured: bool, alive: Option<bool>) -> (bool, &'static str) {
    if !configured {
        (false, "Chưa cấu hình")
    } else if alive == Some(false) {
        (false, "Không khả dụng")
    } else {
        (true, "Sẵn sàng")
    }
}

fn prov_state_class(row: &ProvRow) -> Option<&'static str> {
    if row.ready || row.state == "Chưa rõ" {
        None
    } else if row.state == "Không khả dụng" {
        Some("ns-set-gold")
    } else {
        Some("ns-off")
    }
}

/// FIX-11: VoiceStudio "Sẵn sàng" khi provider TTS/local đã cấu hình (kể cả khi
/// `audio.configured=false` nhưng mode là giọng máy nhà như `mrkane`); thiếu dữ liệu → "Chưa rõ".
pub(crate) fn tts_state(providers: &Providers) -> (bool, &'static str) {
    let audio = providers.get("audio");
    let local = providers.get("local");
    let audio_cfg = audio.and_then(|p| p.configured);
    let local_cfg = local.and_then(|p| p.configured);
    let mode = audio
        .and_then(|p| p.mode.as_deref())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let local_mode = matches!(
        mode.as_str(),
        "voice_studio" | "voicestudio" | "mrkane" | "omnivoice" | "local" | "local workflow services"
    );
    let has_voice = audio
        .and_then(|p| p.voice.as_deref())
        .is_some_and(|v| !v.trim().is_empty());
    if audio_cfg == Some(true) || local_cfg == Some(true) || local_mode || has_voice {
        (true, "Sẵn sàng")
    } else if audio_cfg.is_none() && local_cfg.is_none() {
        (false, "Chưa rõ")
    } else {
        (false, "Chưa cấu hình")
    }
}

fn youtube_mode_label(raw: &str) -> String {
    let t = raw.trim();
    let lower = t.to_ascii_lowercase();
    match lower.as_str() {
        "" => "—".to_string(),
        "manual approval required" => "Duyệt thủ công trước khi đăng".to_string(),
        "auto" | "automatic" | "auto publish" => "Tự động đăng".to_string(),
        _ => t.to_string(),
    }
}

fn youtube_approval_label(providers: &Providers) -> String {
    let mode = providers
        .get("youtube")
        .and_then(|p| p.mode.clone())
        .unwrap_or_default();
    let lower = mode.to_ascii_lowercase();
    if lower.contains("manual") {
        "Bắt buộc".to_string()
    } else if mode.trim().is_empty() {
        "—".to_string()
    } else {
        mode
    }
}

fn provider_rows(
    cfg: &EditableSettingsConfig,
    providers: &Providers,
    models: Option<&ModelsPayload>,
) -> Vec<ProvRow> {
    let mut rows = Vec::with_capacity(5);

    let llm_model = cfg.mode_a_llm_model.trim();
    let (ready, state) = ready_state(
        provider_configured(providers, &["llm"]),
        model_alive(models, ModelKind::Llm, llm_model),
    );
    rows.push(ProvRow {
        icon: "LLM",
        tone: "e",
        title: if llm_model.is_empty() {
            "Chưa chọn model".to_string()
        } else {
            format!("muse2api · {llm_model}")
        },
        sub: "LLM · viết lời & kịch bản".to_string(),
        ready,
        state,
    });

    let media_configured = provider_configured(providers, &["muse2api", "media"]);
    let img_model = cfg.mode_a_image_model.trim();
    let (ready, state) = ready_state(
        media_configured,
        model_alive(models, ModelKind::Image, img_model),
    );
    rows.push(ProvRow {
        icon: "IMG",
        tone: "g",
        title: if img_model.is_empty() {
            "Chưa chọn model".to_string()
        } else {
            img_model.to_string()
        },
        sub: "Ảnh tĩnh · muse2api / Google Flow".to_string(),
        ready,
        state,
    });

    let vid_model = cfg.mode_a_video_model.trim();
    let (ready, state) = ready_state(
        media_configured,
        model_alive(models, ModelKind::Video, vid_model),
    );
    rows.push(ProvRow {
        icon: "VID",
        tone: "v",
        title: if vid_model.is_empty() {
            "Chưa chọn model".to_string()
        } else {
            vid_model.to_string()
        },
        sub: "Video · muse2api / Google Flow".to_string(),
        ready,
        state,
    });

    let audio = providers.get("audio");
    let voice = audio.and_then(|p| p.voice.clone()).unwrap_or_default();
    let (ready, state) = tts_state(providers);
    rows.push(ProvRow {
        icon: "TTS",
        tone: "s",
        title: if voice.trim().is_empty() {
            "VoiceStudio".to_string()
        } else {
            format!("VoiceStudio · {}", voice.trim())
        },
        sub: "OmniVoice · 127.0.0.1:3900".to_string(),
        ready,
        state,
    });

    // FIX-11: bỏ dòng YouTube trùng lặp — đã có thẻ YouTube riêng ở tab YouTube.
    rows
}

// ── services / oauth / acp / kill / budget summaries ────────────────────────

fn value_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
struct ServiceRow {
    port: &'static str,
    name: &'static str,
    detail: String,
    configured: Option<bool>,
    state: &'static str,
}

fn service_state(configured: Option<bool>) -> &'static str {
    match configured {
        Some(true) => "Có cấu hình",
        Some(false) => "Chưa cấu hình",
        None => "Không theo dõi",
    }
}

fn service_rows(providers: &Providers, flow: Option<&FlowAccountsState>) -> Vec<ServiceRow> {
    let flow_account = flow
        .and_then(|f| f.active_account.as_ref())
        .and_then(value_text);
    let flow_configured =
        provider_configured(providers, &["flowkit", "google_flow"]) || flow_account.is_some();
    let audio_configured = if providers.get("audio").is_some() || providers.get("local").is_some() {
        Some(tts_state(providers).0)
    } else {
        None
    };
    let muse_configured = providers
        .get("muse2api")
        .or_else(|| providers.get("media"))
        .and_then(|p| p.configured);
    let router_configured = providers.get("9router").and_then(|p| p.configured);

    vec![
        ServiceRow {
            port: "8100",
            name: "flowkit",
            detail: match &flow_account {
                Some(acc) => format!("Chrome CDP 9222 · 1 instance · tài khoản #{acc} · cấu hình trong .env"),
                None => "Chrome CDP 9222 · 1 instance · cấu hình trong .env".to_string(),
            },
            configured: Some(flow_configured),
            state: service_state(Some(flow_configured)),
        },
        ServiceRow {
            port: "3900",
            name: "VoiceStudio / OmniVoice",
            detail: "CUDA local · GPU 4 GB VRAM · cấu hình trong .env".to_string(),
            configured: audio_configured,
            state: service_state(audio_configured),
        },
        ServiceRow {
            port: "18610",
            name: "muse2api",
            detail: "LLM + Ảnh + Video gateway · cấu hình trong .env".to_string(),
            configured: muse_configured,
            state: service_state(muse_configured),
        },
        ServiceRow {
            port: "20128",
            name: "9Router",
            detail: "Đường produce cũ · không bắt buộc · cấu hình trong .env".to_string(),
            configured: router_configured,
            state: service_state(router_configured),
        },
    ]
}

#[derive(Clone, Debug, PartialEq)]
struct OauthSummary {
    tone: &'static str,
    label: &'static str,
    detail: String,
    can_login: bool,
    pending_url: Option<String>,
}

fn oauth_summary(status: Option<&YouTubeOAuthStatus>) -> OauthSummary {
    let Some(s) = status else {
        return OauthSummary {
            tone: "muted",
            label: "Chưa tải",
            detail: "Chưa đọc được trạng thái OAuth.".to_string(),
            can_login: false,
            pending_url: None,
        };
    };
    let pending = s.session_status.eq_ignore_ascii_case("pending");
    let can_login = s.has_client_id && s.has_client_secret;
    let pending_url = if pending {
        s.auth_url.clone().filter(|u| !u.trim().is_empty())
    } else {
        None
    };
    let (tone, label, detail) = if pending {
        (
            "gold",
            "Đang chờ cấp quyền",
            "Đang chờ bạn cấp quyền trên trình duyệt…".to_string(),
        )
    } else if !can_login {
        (
            "ember",
            "Thiếu cấu hình",
            "Thiếu YOUTUBE_CLIENT_ID / YOUTUBE_CLIENT_SECRET trong .env.".to_string(),
        )
    } else if s.token_valid == Some(true) {
        ("sage", "Đã kết nối", "Token hợp lệ.".to_string())
    } else if s.token_valid == Some(false) {
        (
            "ember",
            "Token hết hạn",
            "Token hết hạn (invalid_grant) — cần đăng nhập lại.".to_string(),
        )
    } else if s.has_refresh_token {
        ("steel", "Đã cấu hình", "Chưa kiểm tra token.".to_string())
    } else {
        (
            "muted",
            "Chưa kết nối",
            "Chưa có mã làm mới (refresh token) — bấm Kết nối để đăng nhập.".to_string(),
        )
    };
    OauthSummary {
        tone,
        label,
        detail,
        can_login,
        pending_url,
    }
}

fn oauth_env_chips(status: Option<&YouTubeOAuthStatus>) -> Vec<(String, &'static str)> {
    let flag = |v: Option<bool>, name: &str| match v {
        Some(true) => (format!("{name} · có"), "sage"),
        Some(false) => (format!("{name} · thiếu"), "ember"),
        None => (format!("{name} · chưa rõ"), "muted"),
    };
    match status {
        Some(s) => vec![
            flag(Some(s.has_client_id), "CLIENT_ID"),
            flag(Some(s.has_client_secret), "CLIENT_SECRET"),
            flag(Some(s.has_refresh_token), "REFRESH_TOKEN"),
        ],
        None => vec![
            flag(None, "CLIENT_ID"),
            flag(None, "CLIENT_SECRET"),
            flag(None, "REFRESH_TOKEN"),
        ],
    }
}

#[derive(Clone, Debug, PartialEq)]
struct AcpSummary {
    tone: &'static str,
    label: &'static str,
    detail: String,
}

fn acp_summary(health: Option<&AcpHealth>) -> AcpSummary {
    let Some(h) = health else {
        return AcpSummary {
            tone: "muted",
            label: "Chưa đọc được",
            detail: "Không gọi được /api/acp/health.".to_string(),
        };
    };
    if !h.agy_installed {
        return AcpSummary {
            tone: "ember",
            label: "Chưa cài agy",
            detail: "Không tìm thấy lệnh agy trên máy này.".to_string(),
        };
    }
    AcpSummary {
        tone: "sage",
        label: "Sẵn sàng",
        detail: format!(
            "agy đã cài · {} agent · {} phiên đang chạy",
            h.agents_discovered.len(),
            h.active_sessions
        ),
    }
}

fn kill_summary(state: Option<&KillSwitchState>) -> (&'static str, &'static str) {
    match state {
        None => ("muted", "Chưa rõ"),
        Some(k) if k.active => ("ember", "Đang tạm dừng"),
        Some(_) => ("sage", "Sẵn sàng"),
    }
}

fn budget_summary(budget: Option<&Unavailable>) -> (&'static str, String, String) {
    let Some(b) = budget else {
        return (
            "muted",
            "Chưa rõ".to_string(),
            "Không có dữ liệu ngân sách.".to_string(),
        );
    };
    let (tone, label) = match b.state.trim().to_ascii_lowercase().as_str() {
        "ok" | "healthy" | "available" => ("sage", "Ổn định"),
        "" => ("muted", "Chưa rõ"),
        _ => ("gold", "Cần chú ý"),
    };
    (tone, label.to_string(), b.detail.clone().unwrap_or_default())
}

fn flow_active_and_total(flow: Option<&FlowAccountsState>) -> (String, String) {
    let Some(f) = flow else {
        return ("—".to_string(), "—".to_string());
    };
    let active = f
        .active_account
        .as_ref()
        .and_then(value_text)
        .map(|v| format!("#{v}"))
        .unwrap_or_else(|| "—".to_string());
    let total = f
        .total
        .map(|n| n.to_string())
        .or_else(|| f.accounts.as_ref().map(|a| a.len().to_string()))
        .unwrap_or_else(|| "—".to_string());
    (active, total)
}

fn flow_account_status(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ready" | "ok" | "active" => "Sẵn sàng",
        "blocked" | "throttled" | "hold" => "Bị chặn",
        "missing" | "no_project" | "unconfigured" => "Thiếu project",
        "expired" => "Hết hạn",
        _ => "Khác",
    }
}

/// (label, tone, is_active) cho từng tài khoản Google Flow — chỉ đọc.
fn flow_account_chips(flow: Option<&FlowAccountsState>) -> Vec<(String, &'static str, bool)> {
    let Some(f) = flow else {
        return Vec::new();
    };
    let active = f.active_account.as_ref().and_then(value_text);
    f.accounts
        .as_ref()
        .map(|list| {
            list.iter()
                .map(|a| {
                    let idx = value_text(&a.index);
                    let is_active = match (&active, &idx) {
                        (Some(x), Some(y)) => x == y,
                        _ => false,
                    };
                    let status = a.status.clone().unwrap_or_default();
                    let label = if status.trim().is_empty() {
                        a.label.clone()
                    } else {
                        format!("{} · {}", a.label, flow_account_status(&status))
                    };
                    (label, if is_active { "sage" } else { "muted" }, is_active)
                })
                .collect()
        })
        .unwrap_or_default()
}

// ── settings normalization (port of the legacy Settings screen) ─────────────

fn normalize_fallback_list(primary: &str, items: &[String]) -> Vec<String> {
    let primary_norm = primary.trim().to_ascii_lowercase();
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(&primary_norm) {
            continue;
        }
        if out.iter().any(|m| m.eq_ignore_ascii_case(trimmed)) {
            continue;
        }
        out.push(trimmed.to_string());
    }
    out
}

fn normalize_video_resolution(raw: &str) -> String {
    if raw.trim().eq_ignore_ascii_case("360p") {
        "360p".to_string()
    } else {
        "720p".to_string()
    }
}

fn is_flow_video_model(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("flow-") || lower.contains("omni") || lower.contains("veo")
}

fn clamp_video_duration_for_model(raw: u32, video_model: &str) -> u32 {
    if is_flow_video_model(video_model) {
        raw.clamp(3, 10)
    } else {
        raw.clamp(4, 10)
    }
}

fn normalize_shot_mode(raw: &str) -> String {
    if matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "oneshot" | "one_shot" | "one-shot"
    ) {
        "oneshot".to_string()
    } else {
        "multishot".to_string()
    }
}

fn clamp_multishot_max_seconds_for_model(raw: u32, video_model: &str) -> u32 {
    if is_flow_video_model(video_model) {
        raw.clamp(3, 10)
    } else {
        raw.clamp(8, 30)
    }
}

fn clamp_multishot_max_scenes_for_model(raw: u32, video_model: &str) -> u32 {
    if is_flow_video_model(video_model) {
        raw.clamp(2, 4)
    } else {
        raw.clamp(2, 6)
    }
}

fn clamp_bgm_volume(raw: f64) -> f64 {
    if raw.is_finite() {
        raw.clamp(0.05, 0.8)
    } else {
        0.18
    }
}

fn clamp_publish_hour(raw: u32) -> u32 {
    raw.min(23)
}

fn clamp_min_ctr(raw: f64) -> f64 {
    if raw.is_finite() {
        raw.clamp(1.0, 25.0)
    } else {
        4.0
    }
}

fn clamp_min_retention(raw: f64) -> f64 {
    if raw.is_finite() {
        raw.clamp(10.0, 90.0)
    } else {
        35.0
    }
}

fn normalize_production_schedules(schedules: &ProductionSchedules) -> ProductionSchedules {
    let trim = |entry: &ProductionScheduleEntry| ProductionScheduleEntry {
        enabled: entry.enabled,
        cron_local: entry.cron_local.trim().to_string(),
    };
    ProductionSchedules {
        flow: trim(&schedules.flow),
        code: trim(&schedules.code),
        gemini: trim(&schedules.gemini),
    }
}

fn normalize_editable(cfg: &EditableSettingsConfig) -> EditableSettingsConfig {
    EditableSettingsConfig {
        mode_a_video_duration: clamp_video_duration_for_model(
            cfg.mode_a_video_duration,
            &cfg.mode_a_video_model,
        ),
        mode_a_shot_mode: normalize_shot_mode(&cfg.mode_a_shot_mode),
        mode_a_multishot_max_seconds: clamp_multishot_max_seconds_for_model(
            cfg.mode_a_multishot_max_seconds,
            &cfg.mode_a_video_model,
        ),
        mode_a_multishot_max_scenes: clamp_multishot_max_scenes_for_model(
            cfg.mode_a_multishot_max_scenes,
            &cfg.mode_a_video_model,
        ),
        bgm_volume: clamp_bgm_volume(cfg.bgm_volume),
        publish_hour_vn: clamp_publish_hour(cfg.publish_hour_vn),
        min_ctr_pct: clamp_min_ctr(cfg.min_ctr_pct),
        min_avg_view_pct: clamp_min_retention(cfg.min_avg_view_pct),
        mode_a_llm_model: cfg.mode_a_llm_model.trim().to_string(),
        mode_a_llm_fallback_models: normalize_fallback_list(
            &cfg.mode_a_llm_model,
            &cfg.mode_a_llm_fallback_models,
        ),
        mode_a_image_fallback_models: normalize_fallback_list(
            &cfg.mode_a_image_model,
            &cfg.mode_a_image_fallback_models,
        ),
        mode_a_video_fallback_models: normalize_fallback_list(
            &cfg.mode_a_video_model,
            &cfg.mode_a_video_fallback_models,
        ),
        mode_a_video_resolution: normalize_video_resolution(&cfg.mode_a_video_resolution),
        production_schedules: cfg
            .production_schedules
            .as_ref()
            .map(normalize_production_schedules),
        ..cfg.clone()
    }
}

// ── form parsing / validation ───────────────────────────────────────────────

fn parse_number(raw: &str) -> Result<f64, String> {
    raw.trim()
        .replace(',', ".")
        .parse::<f64>()
        .map_err(|_| "không phải số".to_string())
}

/// Phần trăm 0–100 (người dùng nhập; normalize mới siết về ngưỡng máy chủ).
fn parse_pct(raw: &str, label: &str) -> Result<f64, String> {
    let v = parse_number(raw).map_err(|_| format!("{label}: nhập số trong khoảng 0–100."))?;
    if !v.is_finite() || !(0.0..=100.0).contains(&v) {
        return Err(format!("{label}: phải trong khoảng 0–100."));
    }
    Ok(v)
}

/// Âm lượng nhạc nền 0–1.
fn parse_bgm(raw: &str) -> Result<f64, String> {
    let v = parse_number(raw)
        .map_err(|_| "Âm lượng nhạc nền: nhập số trong khoảng 0–1.".to_string())?;
    if !v.is_finite() || !(0.0..=1.0).contains(&v) {
        return Err("Âm lượng nhạc nền: phải trong khoảng 0–1.".to_string());
    }
    Ok(v)
}

fn parse_scene_count(raw: &str) -> Result<u32, String> {
    let v: u32 = raw
        .trim()
        .parse()
        .map_err(|_| "Số cảnh tối đa: nhập số nguyên 2–6.".to_string())?;
    if !(2..=6).contains(&v) {
        return Err("Số cảnh tối đa: phải trong khoảng 2–6.".to_string());
    }
    Ok(v)
}

fn parse_fallback_csv(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in raw.split(',') {
        let t = item.trim();
        if t.is_empty() || out.iter().any(|x| x.eq_ignore_ascii_case(t)) {
            continue;
        }
        out.push(t.to_string());
    }
    out
}

fn production_mode_options(current: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = [
        ("flow", "Mode A · Google Flow"),
        ("code", "Mode B · HyperFrames"),
        ("gemini", "Mode C · Gemini"),
    ]
    .into_iter()
    .map(|(k, l)| (k.to_string(), l.to_string()))
    .collect();
    let cur = current.trim();
    if !cur.is_empty() && !out.iter().any(|(k, _)| k == cur) {
        out.push((cur.to_string(), format!("{cur} (không rõ)")));
    }
    out
}

fn or_dash(s: &str) -> String {
    if s.trim().is_empty() {
        "—".to_string()
    } else {
        s.to_string()
    }
}

// ── draft ───────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    LlmModel,
    ImageModel,
    VideoModel,
    MinCtr,
    MinAvg,
    Bgm,
    MaxScenes,
    ImageFallback,
    LlmFallback,
    DailyPublish,
    ProductionMode,
}

#[derive(Clone, Debug, PartialEq)]
struct Draft {
    cfg: EditableSettingsConfig,
    min_ctr_raw: String,
    min_avg_raw: String,
    bgm_raw: String,
    max_scenes_raw: String,
    image_fallback_raw: String,
    llm_fallback_raw: String,
}

fn num_text(v: f64) -> String {
    format!("{v}")
}

impl Draft {
    fn from_cfg(cfg: &EditableSettingsConfig) -> Draft {
        Draft {
            cfg: cfg.clone(),
            min_ctr_raw: num_text(cfg.min_ctr_pct),
            min_avg_raw: num_text(cfg.min_avg_view_pct),
            bgm_raw: num_text(cfg.bgm_volume),
            max_scenes_raw: cfg.mode_a_multishot_max_scenes.to_string(),
            image_fallback_raw: cfg.mode_a_image_fallback_models.join(", "),
            llm_fallback_raw: cfg.mode_a_llm_fallback_models.join(", "),
        }
    }

    fn apply(&mut self, field: Field, value: String) {
        match field {
            Field::LlmModel => self.cfg.mode_a_llm_model = value.trim().to_string(),
            Field::ImageModel => self.cfg.mode_a_image_model = value.trim().to_string(),
            Field::VideoModel => self.cfg.mode_a_video_model = value.trim().to_string(),
            Field::MinCtr => self.min_ctr_raw = value,
            Field::MinAvg => self.min_avg_raw = value,
            Field::Bgm => self.bgm_raw = value,
            Field::MaxScenes => self.max_scenes_raw = value,
            Field::ImageFallback => self.image_fallback_raw = value,
            Field::LlmFallback => self.llm_fallback_raw = value,
            Field::DailyPublish => self.cfg.daily_publish_enabled = value == "true",
            Field::ProductionMode => self.cfg.default_production_mode = value,
        }
    }

    /// Parse + validate raw inputs, then normalize exactly like the legacy screen.
    fn to_editable(&self) -> Result<EditableSettingsConfig, String> {
        let mut cfg = self.cfg.clone();
        cfg.min_ctr_pct = parse_pct(&self.min_ctr_raw, "CTR tối thiểu")?;
        cfg.min_avg_view_pct = parse_pct(&self.min_avg_raw, "Tỷ lệ xem trung bình tối thiểu")?;
        cfg.bgm_volume = parse_bgm(&self.bgm_raw)?;
        cfg.mode_a_multishot_max_scenes = parse_scene_count(&self.max_scenes_raw)?;
        cfg.mode_a_image_fallback_models = parse_fallback_csv(&self.image_fallback_raw);
        cfg.mode_a_llm_fallback_models = parse_fallback_csv(&self.llm_fallback_raw);
        Ok(normalize_editable(&cfg))
    }
}

// ── DOM event helpers ───────────────────────────────────────────────────────

fn on_input(on_field: &Callback<(Field, String)>, field: Field) -> Callback<InputEvent> {
    let cb = on_field.clone();
    Callback::from(move |e: InputEvent| {
        if let Some(input) = e.target_dyn_into::<HtmlInputElement>() {
            cb.emit((field, input.value()));
        }
    })
}

fn on_select(on_field: &Callback<(Field, String)>, field: Field) -> Callback<Event> {
    let cb = on_field.clone();
    Callback::from(move |e: Event| {
        if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
            cb.emit((field, sel.value()));
        }
    })
}

fn on_check(on_field: &Callback<(Field, String)>, field: Field) -> Callback<Event> {
    let cb = on_field.clone();
    Callback::from(move |e: Event| {
        if let Some(input) = e.target_dyn_into::<HtmlInputElement>() {
            cb.emit((field, input.checked().to_string()));
        }
    })
}

fn tab_link(tab: Tab, active: Tab, navigator: Option<Navigator>) -> Html {
    let is_on = tab == active;
    let href = tab.href();
    let onclick = {
        let nav = navigator.clone();
        Callback::from(move |e: MouseEvent| {
            if e.button() != 0 || e.meta_key() || e.ctrl_key() || e.shift_key() || e.alt_key() {
                return;
            }
            if let Some(nav) = &nav {
                e.prevent_default();
                let _ = nav.push_with_query(&Route::Settings, &[("tab", tab.slug())]);
            }
        })
    };
    html! {
        <a
            key={tab.slug()}
            href={href}
            class={classes!(is_on.then_some("ns-on"))}
            role="tab"
            aria-selected={is_on.to_string()}
            onclick={onclick}
        >
            { tab.label() }
        </a>
    }
}

fn model_select_row(
    id: &'static str,
    label: &'static str,
    kind: ModelKind,
    ids: &[String],
    current: &str,
    models: Option<&ModelsPayload>,
    disabled: bool,
    on_field: &Callback<(Field, String)>,
) -> Html {
    let field = match kind {
        ModelKind::Llm => Field::LlmModel,
        ModelKind::Image => Field::ImageModel,
        ModelKind::Video => Field::VideoModel,
    };
    let onchange = on_select(on_field, field);
    html! {
        <div class="ns-set-sel-row">
            <label for={id}>{ label }</label>
            <select id={id} class="ns-p-select" value={current.to_string()} onchange={onchange} disabled={disabled}>
                { for ids.iter().map(|mid| html! {
                    <option
                        key={mid.clone()}
                        value={mid.clone()}
                        selected={mid.eq_ignore_ascii_case(current.trim())}
                    >
                        { model_option_label(models, kind, mid) }
                    </option>
                }) }
            </select>
        </div>
    }
}

// ── component ───────────────────────────────────────────────────────────────

#[function_component(SettingsNoirView)]
pub fn settings_noir_view() -> Html {
    let tab_raw = use_query_param("tab");
    let tab = Tab::from_param(&tab_raw);
    let navigator = use_navigator();

    let settings = use_resource::<SettingsPayload>(Some("settings".to_string()), Some(30_000));
    let providers_res = use_resource::<Providers>(Some("providers".to_string()), Some(30_000));
    let models = use_resource::<ModelsPayload>(Some("providers/models".to_string()), Some(60_000));
    let oauth = use_resource::<YouTubeOAuthStatus>(
        Some("youtube/oauth/status".to_string()),
        Some(15_000),
    );
    let kill = use_resource::<KillSwitchState>(Some("kill".to_string()), Some(30_000));
    let acp = use_resource::<AcpHealth>(
        (tab == Tab::Advanced).then(|| "acp/health".to_string()),
        Some(60_000),
    );

    let draft = use_state(|| None::<Draft>);
    let busy = use_state(|| None::<&'static str>);
    let notice = use_state(String::new);
    let error = use_state(String::new);

    let base_cfg: Option<EditableSettingsConfig> =
        settings.data.as_ref().and_then(|s| s.editable_config.clone());

    // Seed the form once from the first payload; 30s polling must not wipe user edits.
    {
        let draft = draft.clone();
        use_effect_with(base_cfg.clone(), move |base| {
            if draft.is_none() {
                if let Some(cfg) = base {
                    draft.set(Some(Draft::from_cfg(cfg)));
                }
            }
            || ()
        });
    }

    // Switching tabs clears the previous action's message.
    {
        let notice = notice.clone();
        let error = error.clone();
        use_effect_with(tab, move |_| {
            notice.set(String::new());
            error.set(String::new());
            || ()
        });
    }

    let mut providers: Providers = providers_res.data.clone().unwrap_or_default();
    if let Some(s) = settings.data.as_ref() {
        for (k, v) in &s.providers {
            providers.insert(k.clone(), v.clone());
        }
    }

    let effective_draft: Option<Draft> = (*draft)
        .clone()
        .or_else(|| base_cfg.as_ref().map(Draft::from_cfg));
    let form_cfg: EditableSettingsConfig = effective_draft
        .as_ref()
        .map(|d| d.cfg.clone())
        .unwrap_or_default();
    let has_form = effective_draft.is_some();

    let saving = *busy == Some("save");
    let credits_busy = *busy == Some("credits");
    let kill_busy = *busy == Some("kill");
    let oauth_busy = *busy == Some("oauth");

    // ── draft mutations ─────────────────────────────────────────────────────
    let on_field = {
        let draft = draft.clone();
        let base_cfg = base_cfg.clone();
        Callback::from(move |(field, value): (Field, String)| {
            let mut d = (*draft)
                .clone()
                .or_else(|| base_cfg.as_ref().map(Draft::from_cfg))
                .unwrap_or_else(|| Draft::from_cfg(&EditableSettingsConfig::default()));
            d.apply(field, value);
            draft.set(Some(d));
        })
    };

    // ── PUT /api/settings ───────────────────────────────────────────────────
    let on_save = {
        let draft = draft.clone();
        let base_cfg = base_cfg.clone();
        let busy = busy.clone();
        let notice = notice.clone();
        let error = error.clone();
        let r_settings = settings.refresh.clone();
        let r_models = models.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            if busy.is_some() {
                return;
            }
            let current = (*draft)
                .clone()
                .or_else(|| base_cfg.as_ref().map(Draft::from_cfg));
            let Some(current) = current else {
                error.set("Chưa tải được cấu hình — chưa thể lưu.".to_string());
                return;
            };
            let payload = match current.to_editable() {
                Ok(p) => p,
                Err(msg) => {
                    error.set(msg);
                    return;
                }
            };
            busy.set(Some("save"));
            error.set(String::new());
            notice.set(String::new());
            let draft = draft.clone();
            let busy = busy.clone();
            let notice = notice.clone();
            let error = error.clone();
            let r_settings = r_settings.clone();
            let r_models = r_models.clone();
            spawn_local(async move {
                match put_json::<_, SettingsPayload>("settings", &payload).await {
                    Ok(updated) => {
                        match updated.editable_config.as_ref() {
                            Some(cfg) => draft.set(Some(Draft::from_cfg(cfg))),
                            None => draft.set(None),
                        }
                        notice.set(
                            "Đã lưu cấu hình vào channel_manager.yaml & studio.db.".to_string(),
                        );
                        r_settings.emit(());
                        r_models.emit(());
                    }
                    Err(msg) => error.set(if msg.is_empty() {
                        "Không lưu được cấu hình.".to_string()
                    } else {
                        msg
                    }),
                }
                busy.set(None);
            });
        })
    };

    // ── POST /api/providers/models/refresh-credits ──────────────────────────
    let on_refresh_credits = {
        let busy = busy.clone();
        let notice = notice.clone();
        let error = error.clone();
        let r_models = models.refresh.clone();
        let r_settings = settings.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            if busy.is_some() {
                return;
            }
            busy.set(Some("credits"));
            error.set(String::new());
            notice.set(String::new());
            let busy = busy.clone();
            let notice = notice.clone();
            let error = error.clone();
            let r_models = r_models.clone();
            let r_settings = r_settings.clone();
            spawn_local(async move {
                match post_empty_json::<ModelsPayload>("providers/models/refresh-credits").await {
                    Ok(payload) => {
                        match payload.refresh_error.clone().filter(|e| !e.trim().is_empty()) {
                            Some(err) => notice.set(format!("Đã kiểm tra lại một phần: {err}")),
                            None => notice.set("Đã kiểm tra lại models/credits.".to_string()),
                        }
                        r_models.emit(());
                        r_settings.emit(());
                    }
                    Err(msg) => error.set(if msg.is_empty() {
                        "Không kiểm tra lại được models/credits.".to_string()
                    } else {
                        format!("Không kiểm tra lại được: {msg}")
                    }),
                }
                busy.set(None);
            });
        })
    };

    // ── POST /api/kill (always confirmed) ───────────────────────────────────
    let kill_state: Option<KillSwitchState> = kill.data.clone().or_else(|| {
        settings
            .data
            .as_ref()
            .and_then(|s| s.safety.as_ref())
            .and_then(|s| s.kill_switch.clone())
    });
    let kill_active = kill_state.as_ref().map(|k| k.active).unwrap_or(false);
    let on_toggle_kill = {
        let busy = busy.clone();
        let notice = notice.clone();
        let error = error.clone();
        let r_kill = kill.refresh.clone();
        let r_settings = settings.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            if busy.is_some() {
                return;
            }
            let next_active = !kill_active;
            let prompt = if next_active {
                "Dừng TẤT CẢ pipeline? Hệ thống sẽ tạm dừng sản xuất tự động (công tắc dừng khẩn) cho tới khi bạn mở lại."
            } else {
                "Mở lại hệ thống sản xuất tự động?"
            };
            let confirmed = web_sys::window()
                .and_then(|w| w.confirm_with_message(prompt).ok())
                .unwrap_or(false);
            if !confirmed {
                return;
            }
            busy.set(Some("kill"));
            error.set(String::new());
            notice.set(String::new());
            let busy = busy.clone();
            let notice = notice.clone();
            let error = error.clone();
            let r_kill = r_kill.clone();
            let r_settings = r_settings.clone();
            spawn_local(async move {
                let body = json!({
                    "active": next_active,
                    "reason": if next_active { "Tạm dừng từ màn Cài đặt" } else { "" },
                });
                match post_json::<_, Value>("kill", &body).await {
                    Ok(_) => {
                        notice.set(if next_active {
                            "Đã dừng toàn bộ pipeline — hệ thống đang tạm dừng.".to_string()
                        } else {
                            "Đã mở lại hệ thống sản xuất tự động.".to_string()
                        });
                        r_kill.emit(());
                        r_settings.emit(());
                    }
                    Err(msg) => error.set(if msg.is_empty() {
                        "Không gửi được lệnh dừng khẩn.".to_string()
                    } else {
                        msg
                    }),
                }
                busy.set(None);
            });
        })
    };

    // ── POST /api/youtube/oauth/verify ──────────────────────────────────────
    let on_oauth_verify = {
        let busy = busy.clone();
        let notice = notice.clone();
        let error = error.clone();
        let r_oauth = oauth.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            if busy.is_some() {
                return;
            }
            busy.set(Some("oauth"));
            error.set(String::new());
            notice.set(String::new());
            let busy = busy.clone();
            let notice = notice.clone();
            let error = error.clone();
            let r_oauth = r_oauth.clone();
            spawn_local(async move {
                match post_empty_json::<YouTubeOAuthStatus>("youtube/oauth/verify").await {
                    Ok(status) => {
                        if !status.error.trim().is_empty() {
                            error.set(status.error.clone());
                        } else {
                            let label = status
                                .channel_title
                                .clone()
                                .filter(|t| !t.trim().is_empty())
                                .or_else(|| {
                                    status
                                        .channel_id
                                        .clone()
                                        .filter(|c| !c.trim().is_empty())
                                })
                                .unwrap_or_else(|| "kênh YouTube".to_string());
                            match status.token_valid {
                                Some(true) => {
                                    notice.set(format!("Token hợp lệ — đã kết nối kênh {label}."))
                                }
                                Some(false) => error.set(
                                    "Token không hợp lệ hoặc đã hết hạn — hãy đăng nhập lại."
                                        .to_string(),
                                ),
                                None => notice.set("Đã kiểm tra xong trạng thái kết nối.".to_string()),
                            }
                        }
                        r_oauth.emit(());
                    }
                    Err(msg) => error.set(if msg.is_empty() {
                        "Không kiểm tra được kết nối YouTube.".to_string()
                    } else {
                        msg
                    }),
                }
                busy.set(None);
            });
        })
    };

    // ── POST /api/youtube/oauth/start ───────────────────────────────────────
    let on_oauth_start = {
        let busy = busy.clone();
        let notice = notice.clone();
        let error = error.clone();
        let r_oauth = oauth.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            if busy.is_some() {
                return;
            }
            busy.set(Some("oauth"));
            error.set(String::new());
            notice.set(String::new());
            let busy = busy.clone();
            let notice = notice.clone();
            let error = error.clone();
            let r_oauth = r_oauth.clone();
            spawn_local(async move {
                match post_empty_json::<YouTubeOAuthStatus>("youtube/oauth/start").await {
                    Ok(status) => {
                        if let Some(url) = status.auth_url.clone().filter(|u| !u.trim().is_empty()) {
                            if let Some(w) = web_sys::window() {
                                let _ = w.open_with_url_and_target(&url, "_blank");
                            }
                            notice.set(
                                "Đã mở trang đăng nhập Google ở tab mới. Cấp quyền xong thì bấm \"Kiểm tra kết nối\"."
                                    .to_string(),
                            );
                        } else if !status.error.trim().is_empty() {
                            error.set(status.error.clone());
                        } else {
                            notice.set(
                                "Đã gửi yêu cầu đăng nhập — chờ Google phản hồi rồi bấm \"Kiểm tra kết nối\"."
                                    .to_string(),
                            );
                        }
                        r_oauth.emit(());
                    }
                    Err(msg) => error.set(if msg.is_empty() {
                        "Không bắt đầu được đăng nhập YouTube.".to_string()
                    } else {
                        msg
                    }),
                }
                busy.set(None);
            });
        })
    };

    // ── derived view data ───────────────────────────────────────────────────
    let oauth_sum = oauth_summary(oauth.data.as_ref());
    let (kill_tone, kill_label) = kill_summary(kill_state.as_ref());
    let approval = youtube_approval_label(&providers);
    let yt_channel = oauth
        .data
        .as_ref()
        .and_then(|s| s.channel_title.clone().or_else(|| s.channel_id.clone()))
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "Chưa rõ".to_string());
    let ro_cfg = base_cfg.as_ref().unwrap_or(&form_cfg);
    let model_opt = models.data.as_ref();

    // ── tabs ────────────────────────────────────────────────────────────────
    let provider_tab = {
        let rows = provider_rows(&form_cfg, &providers, model_opt);
        let svc_rows = service_rows(
            &providers,
            settings.data.as_ref().and_then(|s| s.flow_accounts.as_ref()),
        );
        let llm_ids = model_option_ids(model_opt, ModelKind::Llm, &form_cfg.mode_a_llm_model);
        let img_ids = model_option_ids(model_opt, ModelKind::Image, &form_cfg.mode_a_image_model);
        let vid_ids = model_option_ids(model_opt, ModelKind::Video, &form_cfg.mode_a_video_model);
        let kill_info: Option<String> = kill_state.as_ref().filter(|k| k.active).map(|k| {
            let reason = k
                .reason
                .clone()
                .filter(|r| !r.trim().is_empty())
                .unwrap_or_else(|| "không ghi lý do".to_string());
            format!(
                "Đang tạm dừng từ {} · lý do: {reason}",
                stamp(k.updated_at.as_deref())
            )
        });
        let safety_detail = settings
            .data
            .as_ref()
            .and_then(|s| s.safety.as_ref())
            .and_then(|s| s.detail.clone())
            .map(|d| d.replace("Kill switch", "Công tắc dừng khẩn"))
            .filter(|d| !d.trim().is_empty());

        html! {
            <div class="ns-grid-2">
                <div class="ns-stack">
                    <section class="ns-card ns-card-pad">
                        <div class="ns-section-head">
                            <h3 class="ns-h2">{ "Nhà cung cấp đang dùng" }</h3>
                            <span class="ns-eyebrow">{ "nhà cung cấp · model" }</span>
                        </div>
                        { for rows.iter().map(|row| html! {
                            <div class="ns-prov" key={row.icon}>
                                <span class={classes!("ns-p-ic", icon_tone(row.tone))}>{ row.icon }</span>
                                <div class="ns-p-tx">
                                    <b>{ row.title.clone() }</b>
                                    <span>{ row.sub.clone() }</span>
                                </div>
                                <span class={classes!("ns-p-state", prov_state_class(row))}>
                                    <span class="ns-dot"></span>
                                    { row.state }
                                </span>
                            </div>
                        }) }
                        <div class="ns-grp-label">{ "Model cho Mode A" }</div>
                        { model_select_row("ns-set-llm", "LLM", ModelKind::Llm, &llm_ids, &form_cfg.mode_a_llm_model, model_opt, !has_form, &on_field) }
                        { model_select_row("ns-set-img", "Ảnh", ModelKind::Image, &img_ids, &form_cfg.mode_a_image_model, model_opt, !has_form, &on_field) }
                        { model_select_row("ns-set-vid", "Video", ModelKind::Video, &vid_ids, &form_cfg.mode_a_video_model, model_opt, !has_form, &on_field) }
                        <div class="ns-actions ns-set-actions">
                            <button
                                type="button"
                                class="ns-btn ns-primary ns-sm"
                                disabled={saving || !has_form}
                                aria-busy={saving.then_some("true")}
                                onclick={on_save.clone()}
                            >
                                { if saving { "Đang lưu…" } else { "Lưu" } }
                            </button>
                            <button
                                type="button"
                                class="ns-btn ns-ghost ns-sm"
                                disabled={credits_busy}
                                aria-busy={credits_busy.then_some("true")}
                                onclick={on_refresh_credits.clone()}
                            >
                                { if credits_busy { "Đang kiểm tra…" } else { "Làm mới hạn mức" } }
                            </button>
                        </div>
                        <p class="ns-set-svc-note">
                            { "Thay đổi có hiệu lực từ job kế tiếp. \"Làm mới hạn mức\" kiểm tra lại danh sách model và credit Google Flow." }
                        </p>
                    </section>

                    <section class="ns-card ns-card-pad">
                        <div class="ns-section-head">
                            <h3 class="ns-h2">{ "Dịch vụ nền" }</h3>
                            <span class="ns-eyebrow">{ "cổng mặc định" }</span>
                        </div>
                        { for svc_rows.iter().map(|row| html! {
                            <div class="ns-prov" key={row.port}>
                                <span class="ns-p-ic">{ row.port }</span>
                                <div class="ns-p-tx">
                                    <b>{ row.name }</b>
                                    <span>{ row.detail.clone() }</span>
                                </div>
                                <span class={classes!("ns-p-state", (row.configured != Some(true)).then_some("ns-off"))}>
                                    <span class="ns-dot"></span>
                                    { row.state }
                                </span>
                            </div>
                        }) }
                        <p class="ns-set-svc-note">
                            { "Chỉ phản ánh cấu hình đã khai báo — máy chủ chưa có đầu dò cổng dịch vụ nên không hiển thị trạng thái trực tuyến." }
                        </p>
                    </section>
                </div>

                <div class="ns-stack">
                    <section class="ns-card ns-card-pad">
                        <div class="ns-section-head">
                            <h3 class="ns-h2">{ "YouTube" }</h3>
                            <Chip tone={oauth_sum.tone} dot={true}>{ oauth_sum.label }</Chip>
                        </div>
                        <ul class="ns-kv">
                            <li><span>{ "Kênh" }</span><b class="ns-kv-wrap">{ yt_channel.clone() }</b></li>
                            <li>
                                <span>{ "Đăng tự động" }</span>
                                <b class={classes!(ro_cfg.daily_publish_enabled.then_some("ns-good"))}>
                                    { if ro_cfg.daily_publish_enabled {
                                        format!("Bật · {:02}:00 hằng ngày", ro_cfg.publish_hour_vn)
                                    } else {
                                        "Tắt".to_string()
                                    } }
                                </b>
                            </li>
                            <li>
                                <span>{ "Duyệt trước khi đăng" }</span>
                                <b class={classes!((approval == "Bắt buộc").then_some("ns-warn"))}>{ approval.clone() }</b>
                            </li>
                        </ul>
                        <div class="ns-actions ns-set-actions">
                            <button
                                type="button"
                                class="ns-btn ns-ghost ns-sm"
                                disabled={oauth_busy}
                                onclick={on_oauth_verify.clone()}
                            >
                                { "Kiểm tra kết nối" }
                            </button>
                            <a class="ns-link" href={Tab::Youtube.href()}>{ "Mở tab YouTube →" }</a>
                        </div>
                    </section>

                    <section class="ns-card ns-card-pad ns-danger-card">
                        <div class="ns-section-head">
                            <h3 class="ns-h2">{ "Công tắc dừng khẩn" }</h3>
                            <Chip tone={kill_tone} dot={true}>{ kill_label }</Chip>
                        </div>
                        <p class="ns-set-note">
                            { "Dừng mọi pipeline và vô hiệu lịch ngay lập tức. Tập đang chạy được giữ nguyên để chạy tiếp sau." }
                        </p>
                        { if let Some(info) = kill_info.clone() {
                            html! { <p class="ns-set-note ns-warn">{ info }</p> }
                        } else { html! {} }}
                        <div class="ns-actions ns-set-actions">
                            <button
                                type="button"
                                class={classes!("ns-btn", kill_active.then_some("ns-primary"), (!kill_active).then_some("ns-danger"))}
                                disabled={kill_busy}
                                aria-busy={kill_busy.then_some("true")}
                                onclick={on_toggle_kill.clone()}
                            >
                                { if kill_busy { "Đang gửi…" } else if kill_active { "Mở lại hệ thống" } else { "Dừng tất cả pipeline" } }
                            </button>
                        </div>
                        { if let Some(detail) = safety_detail.clone() {
                            html! { <p class="ns-set-svc-note">{ detail }</p> }
                        } else { html! {} }}
                    </section>
                </div>
            </div>
        }
    };

    let youtube_tab = {
        let status = oauth.data.as_ref();
        let pending_url = oauth_sum.pending_url.clone();
        let yt_mode_raw = youtube_mode_label(
            providers
                .get("youtube")
                .and_then(|p| p.mode.as_deref())
                .unwrap_or(""),
        );
        let flags = oauth_env_chips(status);

        html! {
            <div class="ns-stack">
                <section class="ns-card ns-card-pad">
                    <div class="ns-section-head">
                        <h3 class="ns-h2">{ "Kết nối YouTube" }</h3>
                        <Chip tone={oauth_sum.tone} dot={true}>{ oauth_sum.label }</Chip>
                    </div>
                    <p class="ns-set-note">{ oauth_sum.detail.clone() }</p>
                    <div class="ns-set-chips">
                        { for flags.into_iter().map(|(label, tone)| html! {
                            <Chip key={label.clone()} tone={tone}>{ label.clone() }</Chip>
                        }) }
                    </div>
                    { if let Some(s) = status {
                        html! {
                            <ul class="ns-kv">
                                <li>
                                    <span>{ "Kênh" }</span>
                                    <b class="ns-kv-wrap">{ s.channel_title.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "—".to_string()) }</b>
                                </li>
                                <li>
                                    <span>{ "Mã kênh (Channel ID)" }</span>
                                    <b class="ns-kv-wrap">{ s.channel_id.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "—".to_string()) }</b>
                                </li>
                                <li>
                                    <span>{ "Địa chỉ gọi lại (Callback URI)" }</span>
                                    <b class="ns-kv-wrap">{ or_dash(&s.redirect_uri) }</b>
                                </li>
                                <li><span>{ "Kiểm tra lúc" }</span><b>{ stamp(s.last_verified_at.as_deref()) }</b></li>
                                <li><span>{ "Cập nhật lúc" }</span><b>{ stamp(s.updated_at.as_deref()) }</b></li>
                                <li><span>{ "Hết hạn token" }</span><b>{ stamp(s.expires_at.as_deref()) }</b></li>
                                { if !s.error.trim().is_empty() {
                                    html! {
                                        <li>
                                            <span>{ "Lỗi" }</span>
                                            <b class="ns-kv-wrap ns-warn">{ s.error.clone() }</b>
                                        </li>
                                    }
                                } else { html! {} }}
                            </ul>
                        }
                    } else if oauth.loading {
                        html! { <LoadingNote /> }
                    } else {
                        html! {
                            <p class="ns-set-warn">
                                { if oauth.error.is_empty() { "Chưa đọc được trạng thái OAuth.".to_string() } else { oauth.error.clone() } }
                            </p>
                        }
                    }}
                    <div class="ns-actions ns-set-actions">
                        <button
                            type="button"
                            class="ns-btn ns-primary ns-sm"
                            disabled={!oauth_sum.can_login || oauth_busy || pending_url.is_some()}
                            aria-busy={oauth_busy.then_some("true")}
                            onclick={on_oauth_start.clone()}
                        >
                            { if oauth_busy {
                                "Đang gọi Google…"
                            } else if oauth_sum.pending_url.is_some() {
                                "Đang chờ cấp quyền…"
                            } else {
                                "Kết nối / Đăng nhập"
                            } }
                        </button>
                        <button
                            type="button"
                            class="ns-btn ns-ghost ns-sm"
                            disabled={oauth_busy}
                            onclick={on_oauth_verify.clone()}
                        >
                            { "Kiểm tra kết nối" }
                        </button>
                        { if let Some(url) = pending_url.clone() {
                            html! {
                                <a class="ns-btn ns-ghost ns-sm" href={url} target="_blank" rel="noopener noreferrer">
                                    { "Mở trang đăng nhập Google ↗" }
                                </a>
                            }
                        } else { html! {} }}
                    </div>
                    <p class="ns-set-svc-note">
                        { "Đăng nhập mở trang cấp quyền của Google ở tab mới. Sau khi cấp quyền, bấm \"Kiểm tra kết nối\" để xác nhận token." }
                    </p>
                </section>

                <section class="ns-card ns-card-pad">
                    <div class="ns-section-head">
                        <h3 class="ns-h2">{ "Chế độ đăng YouTube" }</h3>
                        <span class="ns-eyebrow">{ "chỉ đọc" }</span>
                    </div>
                    <ul class="ns-kv">
                        <li><span>{ "Chế độ nhà cung cấp" }</span><b class="ns-kv-wrap">{ yt_mode_raw }</b></li>
                        <li>
                            <span>{ "Duyệt trước khi đăng" }</span>
                            <b class={classes!((approval == "Bắt buộc").then_some("ns-warn"))}>{ approval.clone() }</b>
                        </li>
                        <li>
                            <span>{ "Đăng tự động" }</span>
                            <b class={classes!(ro_cfg.daily_publish_enabled.then_some("ns-good"))}>
                                { if ro_cfg.daily_publish_enabled { "Bật" } else { "Tắt" } }
                            </b>
                        </li>
                        <li><span>{ "Giờ đăng (giờ VN)" }</span><b>{ format!("{:02}:00", ro_cfg.publish_hour_vn) }</b></li>
                    </ul>
                    <p class="ns-set-svc-note">
                        { "Chỉ đọc. Bật/tắt đăng tự động sửa ở tab Ngân sách; chế độ nhà cung cấp đọc từ cấu hình máy chủ." }
                    </p>
                </section>
            </div>
        }
    };

    let budget_tab = {
        let (b_tone, b_label, b_detail) = budget_summary(
            settings.data.as_ref().and_then(|s| s.budget.as_ref()),
        );
        html! {
            <section class="ns-card ns-card-pad">
                <div class="ns-section-head">
                    <h3 class="ns-h2">{ "Ngân sách & lịch" }</h3>
                    <Chip tone={b_tone} dot={true}>{ b_label }</Chip>
                </div>
                { if !b_detail.trim().is_empty() {
                    html! { <p class="ns-set-note">{ b_detail.clone() }</p> }
                } else { html! {} }}
                { if let Some(d) = effective_draft.as_ref() {
                    html! {
                        <div class="ns-set-form ns-set-actions">
                            <div class="ns-set-grid">
                                <div class="ns-set-field">
                                    <label for="ns-set-ctr">{ "CTR tối thiểu (%)" }</label>
                                    <input
                                        id="ns-set-ctr"
                                        type="text"
                                        inputmode="decimal"
                                        class="ns-set-input"
                                        value={d.min_ctr_raw.clone()}
                                        oninput={on_input(&on_field, Field::MinCtr)}
                                        disabled={saving}
                                        spellcheck="false"
                                    />
                                </div>
                                <div class="ns-set-field">
                                    <label for="ns-set-ret">{ "Tỷ lệ xem trung bình tối thiểu (%)" }</label>
                                    <input
                                        id="ns-set-ret"
                                        type="text"
                                        inputmode="decimal"
                                        class="ns-set-input"
                                        value={d.min_avg_raw.clone()}
                                        oninput={on_input(&on_field, Field::MinAvg)}
                                        disabled={saving}
                                        spellcheck="false"
                                    />
                                </div>
                                <div class="ns-set-field">
                                    <label for="ns-set-bgm">{ "Âm lượng nhạc nền (0–1)" }</label>
                                    <input
                                        id="ns-set-bgm"
                                        type="text"
                                        inputmode="decimal"
                                        class="ns-set-input"
                                        value={d.bgm_raw.clone()}
                                        oninput={on_input(&on_field, Field::Bgm)}
                                        disabled={saving}
                                        spellcheck="false"
                                    />
                                </div>
                                <div class="ns-set-field">
                                    <label for="ns-set-scenes">{ "Số cảnh tối đa mỗi multishot" }</label>
                                    <input
                                        id="ns-set-scenes"
                                        type="text"
                                        inputmode="numeric"
                                        class="ns-set-input"
                                        value={d.max_scenes_raw.clone()}
                                        oninput={on_input(&on_field, Field::MaxScenes)}
                                        disabled={saving}
                                        spellcheck="false"
                                    />
                                </div>
                                <div class="ns-set-field">
                                    <label for="ns-set-mode">{ "Chế độ sản xuất mặc định" }</label>
                                    <select
                                        id="ns-set-mode"
                                        class="ns-p-select"
                                        value={d.cfg.default_production_mode.clone()}
                                        onchange={on_select(&on_field, Field::ProductionMode)}
                                        disabled={saving}
                                    >
                                        { for production_mode_options(&d.cfg.default_production_mode).into_iter().map(|(key, label)| html! {
                                            <option
                                                key={key.clone()}
                                                value={key.clone()}
                                                selected={key == d.cfg.default_production_mode}
                                            >
                                                { label }
                                            </option>
                                        }) }
                                    </select>
                                </div>
                                <div class="ns-set-field">
                                    <label>{ "Đăng YouTube" }</label>
                                    <label class="ns-set-check">
                                        <input
                                            type="checkbox"
                                            checked={d.cfg.daily_publish_enabled}
                                            onchange={on_check(&on_field, Field::DailyPublish)}
                                            disabled={saving}
                                        />
                                        { "Đăng tự động hằng ngày" }
                                    </label>
                                </div>
                                <div class="ns-set-field">
                                    <label for="ns-set-img-fb">{ "Model ảnh dự phòng (cách nhau bởi dấu phẩy)" }</label>
                                    <input
                                        id="ns-set-img-fb"
                                        type="text"
                                        class="ns-set-input"
                                        value={d.image_fallback_raw.clone()}
                                        oninput={on_input(&on_field, Field::ImageFallback)}
                                        disabled={saving}
                                        spellcheck="false"
                                        placeholder="muse-image-2.0"
                                    />
                                </div>
                                <div class="ns-set-field">
                                    <label for="ns-set-llm-fb">{ "Model LLM dự phòng (cách nhau bởi dấu phẩy)" }</label>
                                    <input
                                        id="ns-set-llm-fb"
                                        type="text"
                                        class="ns-set-input"
                                        value={d.llm_fallback_raw.clone()}
                                        oninput={on_input(&on_field, Field::LlmFallback)}
                                        disabled={saving}
                                        spellcheck="false"
                                        placeholder="để trống = tắt"
                                    />
                                </div>
                            </div>
                            <div class="ns-actions ns-set-actions">
                                <button
                                    type="button"
                                    class="ns-btn ns-primary"
                                    disabled={saving}
                                    aria-busy={saving.then_some("true")}
                                    onclick={on_save.clone()}
                                >
                                    { if saving { "Đang lưu…" } else { "Lưu thay đổi" } }
                                </button>
                                <AppLink route={Route::Schedule} class="ns-btn ns-ghost">{ "Mở lịch →" }</AppLink>
                            </div>
                            <p class="ns-set-svc-note">
                                { "Khi lưu, giá trị được chuẩn hoá theo giới hạn máy chủ: CTR 1–25%, tỷ lệ xem 10–90%, âm lượng nhạc nền 0.05–0.8, số cảnh 2–4 (Google Flow) hoặc 2–6." }
                            </p>
                        </div>
                    }
                } else {
                    html! { <p class="ns-set-note">{ "Máy chủ chưa trả cấu hình có thể sửa (editable_config)." }</p> }
                }}
            </section>
        }
    };

    let advanced_tab = {
        let acp_sum = acp_summary(acp.data.as_ref());
        let flow = settings.data.as_ref().and_then(|s| s.flow_accounts.as_ref());
        let (flow_active, flow_total) = flow_active_and_total(flow);
        let flow_chips = flow_account_chips(flow);
        let system = settings.data.as_ref().map(|s| &s.system);

        let acp_body = match acp.data.as_ref() {
            Some(h) => html! {
                <>
                    <ul class="ns-kv">
                        <li>
                            <span>{ "agy" }</span>
                            <b class={classes!(h.agy_installed.then_some("ns-good"), (!h.agy_installed).then_some("ns-warn"))}>
                                { if h.agy_installed { "Đã cài" } else { "Chưa cài" } }
                            </b>
                        </li>
                        <li>
                            <span>{ "Đường dẫn agy" }</span>
                            <b class="ns-kv-wrap">{ or_dash(&h.agy_path) }</b>
                        </li>
                        <li><span>{ "Phiên đang chạy" }</span><b>{ h.active_sessions.to_string() }</b></li>
                        <li>
                            <span>{ "Địa chỉ MCP" }</span>
                            <b class="ns-kv-wrap">{ or_dash(&h.mcp_url) }</b>
                        </li>
                    </ul>
                    { if !h.live_session_ids.is_empty() {
                        html! {
                            <div class="ns-set-chips">
                                { for h.live_session_ids.iter().map(|sid| html! {
                                    <Chip key={sid.clone()} tone="violet">{ sid.clone() }</Chip>
                                }) }
                            </div>
                        }
                    } else { html! {} }}
                    <div class="ns-grp-label">{ format!("Trợ lý phát hiện ({})", h.agents_discovered.len()) }</div>
                    { if h.agents_discovered.is_empty() {
                        html! { <p class="ns-set-note">{ "Chưa phát hiện agent nào." }</p> }
                    } else {
                        html! {
                            <div class="ns-set-chips">
                                { for h.agents_discovered.iter().map(|a| html! {
                                    <Chip key={a.clone()} tone="steel">{ a.clone() }</Chip>
                                }) }
                            </div>
                        }
                    }}
                </>
            },
            None if acp.loading => html! { <LoadingNote /> },
            None => html! {
                <p class="ns-set-warn">
                    { if acp.error.is_empty() { "Chưa đọc được trạng thái Trợ lý AI.".to_string() } else { acp.error.clone() } }
                </p>
            },
        };

        let env_body = match system {
            Some(sys) => html! {
                <ul class="ns-kv">
                    <li><span>{ "Cơ sở dữ liệu" }</span><b class="ns-kv-wrap">{ or_dash(&sys.database_path) }</b></li>
                    <li><span>{ "Thư mục xuất" }</span><b class="ns-kv-wrap">{ or_dash(&sys.output_root) }</b></li>
                    <li><span>{ "Tệp nhật ký" }</span><b class="ns-kv-wrap">{ or_dash(&sys.log_files) }</b></li>
                </ul>
            },
            None => html! { <p class="ns-set-note">{ "Chưa đọc được thông tin hệ thống." }</p> },
        };

        html! {
            <section class="ns-card ns-card-pad">
                <div class="ns-section-head">
                    <h3 class="ns-h2">{ "Nâng cao" }</h3>
                    <span class="ns-eyebrow">{ "dành cho kỹ thuật" }</span>
                </div>

                <details class="ns-set-fold">
                    <summary>
                        <span>{ "Trợ lý AI (ACP)" }</span>
                        <span class="ns-chev" aria-hidden="true">{ "›" }</span>
                    </summary>
                    <div class="ns-set-fold-body">
                        <p class="ns-set-note">{ acp_sum.detail.clone() }</p>
                        { acp_body }
                        <p class="ns-set-note">{ "Phiên agent chạy qua MCP ở URL trên; theo dõi job và lời gọi LLM ở mục “Nhật ký hệ thống” bên dưới." }</p>
                    </div>
                </details>

                <details class="ns-set-fold" open=true>
                    <summary>
                        <span>{ "Trợ lý AI (ACP)" }</span>
                        <span class="ns-chev" aria-hidden="true">{ "›" }</span>
                    </summary>
                    <div class="ns-set-fold-body">
                        <AcpPanel health={acp.data.clone()} health_error={AttrValue::from(acp.error.clone())} />
                    </div>
                </details>

                <details class="ns-set-fold" open=true>
                    <summary>
                        <span>{ "Nhật ký hệ thống" }</span>
                        <span class="ns-chev" aria-hidden="true">{ "›" }</span>
                    </summary>
                    <div class="ns-set-fold-body">
                        <SystemLogsPanel />
                    </div>
                </details>

                <details class="ns-set-fold">
                    <summary>
                        <span>{ ".env & thư mục hệ thống" }</span>
                        <span class="ns-chev" aria-hidden="true">{ "›" }</span>
                    </summary>
                    <div class="ns-set-fold-body">
                        { env_body }
                        <p class="ns-set-note">
                            { "File .env nằm ở thư mục gốc repo — chỉ sửa tay trên máy chủ, giao diện không mở file này." }
                        </p>
                    </div>
                </details>

                <details class="ns-set-fold">
                    <summary>
                        <span>{ "Quy tắc nội dung (YAML)" }</span>
                        <span class="ns-chev" aria-hidden="true">{ "›" }</span>
                    </summary>
                    <div class="ns-set-fold-body">
                        <p class="ns-set-note">
                            { "Quy tắc nội dung & kênh là dữ liệu trong config/rules/*.yaml (có mức độ và lý do), không sửa qua giao diện. Sửa file rồi khởi động lại máy chủ." }
                        </p>
                    </div>
                </details>

                <details class="ns-set-fold">
                    <summary>
                        <span>{ "Tài khoản Google Flow (chỉ đọc)" }</span>
                        <span class="ns-chev" aria-hidden="true">{ "›" }</span>
                    </summary>
                    <div class="ns-set-fold-body">
                        <ul class="ns-kv">
                            <li><span>{ "Đang dùng" }</span><b>{ flow_active.clone() }</b></li>
                            <li><span>{ "Tổng số tài khoản" }</span><b>{ flow_total.clone() }</b></li>
                        </ul>
                        { if flow_chips.is_empty() {
                            html! { <p class="ns-set-note">{ "Chưa đọc được danh sách tài khoản Google Flow." }</p> }
                        } else {
                            html! {
                                <div class="ns-set-chips">
                                    { for flow_chips.iter().map(|(label, tone, active)| html! {
                                        <Chip key={label.clone()} tone={*tone} dot={*active}>{ label.clone() }</Chip>
                                    }) }
                                </div>
                            }
                        }}
                        <p class="ns-set-note">
                            { "Đổi tài khoản bằng scripts/switch-account.ps1 trên máy chủ — chỉ dùng một tài khoản mỗi lúc." }
                        </p>
                    </div>
                </details>
            </section>
        }
    };

    let body = if settings.data.is_none() && settings.loading {
        html! { <LoadingNote /> }
    } else if settings.data.is_none() && !settings.error.is_empty() {
        html! { <ErrorNote message={settings.error.clone()} /> }
    } else {
        match tab {
            Tab::Provider => provider_tab,
            Tab::Youtube => youtube_tab,
            Tab::Budget => budget_tab,
            Tab::Advanced => advanced_tab,
        }
    };

    html! {
        <>
            <PageHead
                eyebrow="Hệ thống"
                title="Cài đặt"
                sub="Nhà cung cấp · dịch vụ nền · kênh YouTube · an toàn"
            >
                <div class="ns-seg" role="tablist" aria-label="Nhóm cài đặt">
                    { for Tab::ALL.iter().map(|t| tab_link(*t, tab, navigator.clone())) }
                </div>
            </PageHead>
            { if !notice.is_empty() {
                html! { <p class="ns-notice" role="status">{ (*notice).clone() }</p> }
            } else { html! {} }}
            { if !error.is_empty() {
                html! { <ErrorNote message={(*error).clone()} /> }
            } else { html! {} }}
            { body }
        </>
    }
}

// ── tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ProviderState;
    use std::collections::HashMap;

    fn sample_cfg() -> EditableSettingsConfig {
        EditableSettingsConfig {
            project_id: "p1".to_string(),
            default_production_mode: "flow".to_string(),
            mode_b_gpu: true,
            mode_a_video_model: "flow-video".to_string(),
            mode_a_image_model: "flow-image".to_string(),
            mode_a_video_duration: 6,
            mode_a_shot_mode: "multishot".to_string(),
            mode_a_multishot_max_seconds: 10,
            mode_a_multishot_max_scenes: 4,
            bgm_volume: 0.22,
            daily_publish_enabled: true,
            publish_hour_vn: 17,
            production_cron_local: "0 9 * * *".to_string(),
            min_ctr_pct: 4.0,
            min_avg_view_pct: 35.0,
            mode_a_llm_model: "muse-spark".to_string(),
            mode_a_llm_fallback_models: vec![],
            mode_a_image_fallback_models: vec!["muse-image-2.0".to_string()],
            mode_a_video_fallback_models: vec![],
            mode_a_video_resolution: "360p".to_string(),
            production_schedules: None,
        }
    }

    fn state(configured: Option<bool>, mode: Option<&str>, voice: Option<&str>) -> ProviderState {
        ProviderState {
            configured,
            mode: mode.map(str::to_string),
            voice: voice.map(str::to_string),
            ..Default::default()
        }
    }

    fn sample_models() -> ModelsPayload {
        ModelsPayload {
            llm: vec![ModelStatusInfo {
                id: "muse-spark".to_string(),
                alive: true,
                reason: None,
                roles: vec!["llm".to_string()],
            }],
            image: vec![
                ModelStatusInfo {
                    id: "flow-image".to_string(),
                    alive: true,
                    reason: None,
                    roles: vec!["image".to_string()],
                },
                ModelStatusInfo {
                    id: "muse-image".to_string(),
                    alive: false,
                    reason: Some("hết quota".to_string()),
                    roles: vec!["image".to_string()],
                },
            ],
            video: vec![ModelStatusInfo {
                id: "flow-video".to_string(),
                alive: true,
                reason: None,
                roles: vec!["video".to_string()],
            }],
            ..Default::default()
        }
    }

    #[test]
    fn tab_from_param_defaults_and_parses() {
        assert_eq!(Tab::from_param(""), Tab::Provider);
        assert_eq!(Tab::from_param("provider"), Tab::Provider);
        assert_eq!(Tab::from_param(" YouTube "), Tab::Youtube);
        assert_eq!(Tab::from_param("ngansach"), Tab::Budget);
        assert_eq!(Tab::from_param("budget"), Tab::Budget);
        assert_eq!(Tab::from_param("nangcao"), Tab::Advanced);
        assert_eq!(Tab::from_param("advanced"), Tab::Advanced);
        assert_eq!(Tab::from_param("weird"), Tab::Provider);
    }

    #[test]
    fn tab_slugs_labels_and_hrefs_are_unique() {
        let mut slugs: Vec<&str> = Tab::ALL.iter().map(|t| t.slug()).collect();
        slugs.sort_unstable();
        slugs.dedup();
        assert_eq!(slugs.len(), Tab::ALL.len());
        assert_eq!(Tab::Provider.href(), "/settings?tab=provider");
        assert_eq!(Tab::Youtube.href(), "/settings?tab=youtube");
        assert_eq!(Tab::Budget.href(), "/settings?tab=ngansach");
        assert_eq!(Tab::Advanced.href(), "/settings?tab=nangcao");
        assert_eq!(Tab::Budget.label(), "Ngân sách");
    }

    #[test]
    fn draft_from_cfg_formats_numbers_and_csv() {
        let d = Draft::from_cfg(&sample_cfg());
        assert_eq!(d.min_ctr_raw, "4");
        assert_eq!(d.min_avg_raw, "35");
        assert_eq!(d.bgm_raw, "0.22");
        assert_eq!(d.max_scenes_raw, "4");
        assert_eq!(d.image_fallback_raw, "muse-image-2.0");
        assert_eq!(d.llm_fallback_raw, "");
    }

    #[test]
    fn draft_apply_updates_fields() {
        let mut d = Draft::from_cfg(&sample_cfg());
        d.apply(Field::MinCtr, "6.5".to_string());
        d.apply(Field::Bgm, "0.3".to_string());
        d.apply(Field::DailyPublish, "false".to_string());
        d.apply(Field::ProductionMode, "code".to_string());
        d.apply(Field::ImageModel, " muse-image-2.0 ".to_string());
        d.apply(Field::LlmFallback, "a, b".to_string());
        assert_eq!(d.min_ctr_raw, "6.5");
        assert_eq!(d.bgm_raw, "0.3");
        assert!(!d.cfg.daily_publish_enabled);
        assert_eq!(d.cfg.default_production_mode, "code");
        assert_eq!(d.cfg.mode_a_image_model, "muse-image-2.0");
        assert_eq!(d.llm_fallback_raw, "a, b");
    }

    #[test]
    fn draft_to_editable_rejects_bad_numbers() {
        let mut d = Draft::from_cfg(&sample_cfg());
        d.min_ctr_raw = "abc".to_string();
        assert!(d.to_editable().unwrap_err().contains("CTR tối thiểu"));
        d.min_ctr_raw = "101".to_string();
        assert!(d.to_editable().unwrap_err().contains("0–100"));
        d.min_ctr_raw = "4".to_string();
        d.bgm_raw = "1.5".to_string();
        assert!(d.to_editable().unwrap_err().contains("0–1"));
        d.bgm_raw = "0.2".to_string();
        d.max_scenes_raw = "9".to_string();
        assert!(d.to_editable().unwrap_err().contains("2–6"));
        d.max_scenes_raw = "x".to_string();
        assert!(d.to_editable().is_err());
    }

    #[test]
    fn draft_to_editable_parses_and_normalizes() {
        let mut d = Draft::from_cfg(&sample_cfg());
        d.min_ctr_raw = "30".to_string();
        d.min_avg_raw = "5".to_string();
        d.bgm_raw = "1".to_string();
        d.max_scenes_raw = "6".to_string();
        d.image_fallback_raw = "flow-image, muse-image-2.0 , flow-image".to_string();
        d.llm_fallback_raw = "Muse-Spark, pro-1, pro-1, ".to_string();
        let out = d.to_editable().unwrap();
        assert_eq!(out.min_ctr_pct, 25.0);
        assert_eq!(out.min_avg_view_pct, 10.0);
        assert_eq!(out.bgm_volume, 0.8);
        assert_eq!(out.mode_a_multishot_max_scenes, 4);
        assert_eq!(out.mode_a_image_fallback_models, vec!["muse-image-2.0".to_string()]);
        assert_eq!(out.mode_a_llm_fallback_models, vec!["pro-1".to_string()]);
        assert_eq!(out.mode_a_video_resolution, "360p");
    }

    #[test]
    fn parse_pct_accepts_bounds_and_comma() {
        assert_eq!(parse_pct("0", "x").unwrap(), 0.0);
        assert_eq!(parse_pct("100", "x").unwrap(), 100.0);
        assert_eq!(parse_pct("4,5", "x").unwrap(), 4.5);
        assert!(parse_pct("-1", "x").is_err());
        assert!(parse_pct("100.1", "x").is_err());
        assert!(parse_pct("NaN", "x").is_err());
        assert!(parse_pct("", "x").is_err());
    }

    #[test]
    fn parse_bgm_accepts_bounds() {
        assert_eq!(parse_bgm("0").unwrap(), 0.0);
        assert_eq!(parse_bgm("1").unwrap(), 1.0);
        assert_eq!(parse_bgm("0,5").unwrap(), 0.5);
        assert!(parse_bgm("1.01").is_err());
        assert!(parse_bgm("-0.1").is_err());
        assert!(parse_bgm("abc").is_err());
    }

    #[test]
    fn parse_fallback_csv_dedupes_and_trims() {
        assert_eq!(
            parse_fallback_csv(" a, b , A, ,c"),
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
        assert!(parse_fallback_csv(" , , ").is_empty());
    }

    #[test]
    fn normalize_editable_clamps_model_dependent_fields() {
        let mut cfg = sample_cfg();
        cfg.mode_a_video_duration = 2;
        cfg.mode_a_shot_mode = "one-shot".to_string();
        cfg.mode_a_multishot_max_seconds = 4;
        cfg.mode_a_multishot_max_scenes = 9;
        cfg.publish_hour_vn = 30;
        cfg.mode_a_video_resolution = "1080p".to_string();
        let flow = normalize_editable(&cfg);
        assert_eq!(flow.mode_a_video_duration, 3);
        assert_eq!(flow.mode_a_shot_mode, "oneshot");
        assert_eq!(flow.mode_a_multishot_max_seconds, 4);
        assert_eq!(flow.mode_a_multishot_max_scenes, 4);
        assert_eq!(flow.publish_hour_vn, 23);
        assert_eq!(flow.mode_a_video_resolution, "720p");

        let mut non_flow = cfg.clone();
        non_flow.mode_a_video_model = "muse-video".to_string();
        non_flow.mode_a_video_duration = 1;
        non_flow.mode_a_multishot_max_seconds = 4;
        non_flow.mode_a_multishot_max_scenes = 9;
        let nf = normalize_editable(&non_flow);
        assert_eq!(nf.mode_a_video_duration, 4);
        assert_eq!(nf.mode_a_multishot_max_seconds, 8);
        assert_eq!(nf.mode_a_multishot_max_scenes, 6);
    }

    #[test]
    fn normalize_editable_clamps_pct_bgm_and_schedules() {
        let mut cfg = sample_cfg();
        cfg.min_ctr_pct = 0.2;
        cfg.min_avg_view_pct = 99.0;
        cfg.bgm_volume = f64::NAN;
        cfg.mode_a_image_fallback_models =
            vec![" FLOW-IMAGE ".to_string(), "muse-image".to_string()];
        let out = normalize_editable(&cfg);
        assert_eq!(out.min_ctr_pct, 1.0);
        assert_eq!(out.min_avg_view_pct, 90.0);
        assert_eq!(out.bgm_volume, 0.18);
        assert_eq!(out.mode_a_image_fallback_models, vec!["muse-image".to_string()]);

        cfg.production_schedules = Some(ProductionSchedules {
            flow: ProductionScheduleEntry {
                enabled: true,
                cron_local: " 0 9 * * * ".to_string(),
            },
            code: ProductionScheduleEntry::default(),
            gemini: ProductionScheduleEntry::default(),
        });
        let with_sched = normalize_editable(&cfg);
        let sched = with_sched.production_schedules.unwrap();
        assert_eq!(sched.flow.cron_local, "0 9 * * *");
        assert!(sched.flow.enabled);
    }

    #[test]
    fn normalize_fallback_list_keeps_order_and_drops_primary() {
        let items = vec![
            "A".to_string(),
            "".to_string(),
            " b ".to_string(),
            "a".to_string(),
            "B".to_string(),
        ];
        assert_eq!(normalize_fallback_list("a", &items), vec!["b".to_string()]);
    }

    #[test]
    fn model_option_ids_appends_missing_current() {
        let models = sample_models();
        let ids = model_option_ids(Some(&models), ModelKind::Image, "flow-image");
        assert_eq!(ids, vec!["flow-image".to_string(), "muse-image".to_string()]);
        let ids = model_option_ids(Some(&models), ModelKind::Image, "brand-new");
        assert_eq!(ids.last().map(String::as_str), Some("brand-new"));
        assert_eq!(ids.len(), 3);
        assert!(model_option_ids(None, ModelKind::Llm, "").is_empty());
        assert_eq!(
            model_option_ids(None, ModelKind::Llm, "muse-spark"),
            vec!["muse-spark".to_string()]
        );
    }

    #[test]
    fn model_option_label_marks_alive_dead_and_unknown() {
        let models = sample_models();
        assert_eq!(
            model_option_label(Some(&models), ModelKind::Image, "flow-image"),
            "flow-image · khả dụng"
        );
        assert_eq!(
            model_option_label(Some(&models), ModelKind::Image, "muse-image"),
            "muse-image · hết quota"
        );
        assert_eq!(
            model_option_label(Some(&models), ModelKind::Llm, "ghost"),
            "ghost · không có trong danh sách"
        );
        assert_eq!(model_option_label(None, ModelKind::Llm, "muse-spark"), "muse-spark");
        assert_eq!(
            model_option_label(Some(&ModelsPayload::default()), ModelKind::Llm, "muse-spark"),
            "muse-spark"
        );
    }

    #[test]
    fn provider_rows_cover_four_rows_with_honest_state() {
        let cfg = sample_cfg();
        let models = sample_models();
        let mut providers: HashMap<String, ProviderState> = HashMap::new();
        providers.insert("llm".to_string(), state(Some(true), Some("muse2api: muse-spark"), None));
        providers.insert("muse2api".to_string(), state(Some(true), None, None));
        providers.insert("audio".to_string(), state(Some(false), Some("mrkane"), Some("mrkane")));
        providers.insert("youtube".to_string(), state(Some(true), Some("manual approval required"), None));

        let rows = provider_rows(&cfg, &providers, Some(&models));
        // FIX-11: bỏ dòng YouTube trùng lặp (đã có thẻ YouTube riêng).
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].icon, "LLM");
        assert_eq!(rows[0].title, "muse2api · muse-spark");
        assert!(rows[0].ready);
        assert_eq!(rows[0].state, "Sẵn sàng");
        assert_eq!(rows[1].title, "flow-image");
        assert!(rows[1].ready);
        assert_eq!(rows[2].title, "flow-video");
        assert!(rows[2].ready);
        assert_eq!(rows[3].title, "VoiceStudio · mrkane");
        // audio.configured=false nhưng mode mrkane là giọng máy nhà → vẫn "Sẵn sàng".
        assert!(rows[3].ready);
        assert_eq!(rows[3].state, "Sẵn sàng");
        assert_eq!(prov_state_class(&rows[3]), None);
        assert_eq!(youtube_approval_label(&providers), "Bắt buộc");
        assert_eq!(youtube_mode_label("manual approval required"), "Duyệt thủ công trước khi đăng");
        assert_eq!(youtube_mode_label(""), "—");
        // Thiếu dữ liệu audio/local → "Chưa rõ".
        let mut partial: HashMap<String, ProviderState> = HashMap::new();
        partial.insert("audio".to_string(), state(None, None, None));
        assert_eq!(tts_state(&partial), (false, "Chưa rõ"));
        assert_eq!(tts_state(&HashMap::new()), (false, "Chưa rõ"));
        assert_eq!(
            tts_state(&{
                let mut p = HashMap::new();
                p.insert("local".to_string(), state(Some(true), Some("local workflow services"), None));
                p
            }),
            (true, "Sẵn sàng")
        );
    }

    #[test]
    fn provider_rows_flags_dead_model_not_ready() {
        let mut cfg = sample_cfg();
        cfg.mode_a_image_model = "muse-image".to_string();
        let models = sample_models();
        let mut providers = HashMap::new();
        providers.insert("muse2api".to_string(), state(Some(true), None, None));
        let rows = provider_rows(&cfg, &providers, Some(&models));
        assert!(!rows[1].ready);
        assert_eq!(rows[1].state, "Không khả dụng");
        assert_eq!(prov_state_class(&rows[1]), Some("ns-set-gold"));
        // Không có model list hay provider: vẫn giữ trạng thái "Chưa cấu hình".
        let empty = provider_rows(&cfg, &HashMap::new(), None);
        assert!(empty.iter().all(|r| !r.ready));
        assert_eq!(empty[0].state, "Chưa cấu hình");
        assert_eq!(empty[3].state, "Chưa rõ");
        // Model chưa có trong danh sách thì không kết luận là chết.
        cfg.mode_a_image_model = "custom-image".to_string();
        let rows = provider_rows(&cfg, &providers, Some(&models));
        assert!(rows[1].ready);
        assert_eq!(rows[1].state, "Sẵn sàng");
    }

    #[test]
    fn service_rows_list_four_ports_and_states() {
        let mut providers = HashMap::new();
        providers.insert("audio".to_string(), state(Some(false), None, None));
        providers.insert("muse2api".to_string(), state(Some(true), None, None));
        let flow = FlowAccountsState {
            state: "ok".to_string(),
            active_account: Some(Value::Number(7.into())),
            total: Some(7),
            accounts: None,
        };
        let rows = service_rows(&providers, Some(&flow));
        assert_eq!(rows.len(), 4);
        assert_eq!(rows.iter().map(|r| r.port).collect::<Vec<_>>(), vec!["8100", "3900", "18610", "20128"]);
        assert_eq!(rows[0].state, "Có cấu hình");
        assert!(rows[0].detail.contains("tài khoản #7"));
        assert_eq!(rows[1].state, "Chưa cấu hình");
        assert_eq!(rows[2].state, "Có cấu hình");
        assert_eq!(rows[3].configured, None);
        assert_eq!(rows[3].state, "Không theo dõi");

        let no_flow = service_rows(&HashMap::new(), None);
        assert_eq!(no_flow[0].state, "Chưa cấu hình");
        assert_eq!(no_flow[1].state, "Không theo dõi");
        assert_eq!(no_flow[2].state, "Không theo dõi");
    }

    #[test]
    fn oauth_summary_covers_every_state() {
        let base = YouTubeOAuthStatus {
            has_client_id: true,
            has_client_secret: true,
            has_refresh_token: false,
            configured: true,
            session_status: "idle".to_string(),
            ..Default::default()
        };

        let none = oauth_summary(None);
        assert_eq!((none.tone, none.label, none.can_login), ("muted", "Chưa tải", false));

        let unconnected = oauth_summary(Some(&base));
        assert_eq!((unconnected.tone, unconnected.label), ("muted", "Chưa kết nối"));
        assert!(unconnected.can_login);

        let mut pending = base.clone();
        pending.session_status = "pending".to_string();
        pending.auth_url = Some("https://accounts.google.com/o/oauth2/auth".to_string());
        let p = oauth_summary(Some(&pending));
        assert_eq!((p.tone, p.label), ("gold", "Đang chờ cấp quyền"));
        assert_eq!(p.pending_url.as_deref(), Some("https://accounts.google.com/o/oauth2/auth"));

        let mut missing = base.clone();
        missing.has_client_id = false;
        let m = oauth_summary(Some(&missing));
        assert_eq!((m.tone, m.label, m.can_login), ("ember", "Thiếu cấu hình", false));

        let mut configured = base.clone();
        configured.has_refresh_token = true;
        let c = oauth_summary(Some(&configured));
        assert_eq!((c.tone, c.label), ("steel", "Đã cấu hình"));

        let mut valid = configured.clone();
        valid.token_valid = Some(true);
        let v = oauth_summary(Some(&valid));
        assert_eq!((v.tone, v.label), ("sage", "Đã kết nối"));

        let mut invalid = configured.clone();
        invalid.token_valid = Some(false);
        let i = oauth_summary(Some(&invalid));
        assert_eq!((i.tone, i.label), ("ember", "Token hết hạn"));
    }

    #[test]
    fn oauth_env_chips_reflect_flags() {
        let status = YouTubeOAuthStatus {
            has_client_id: true,
            has_client_secret: false,
            has_refresh_token: true,
            ..Default::default()
        };
        let chips = oauth_env_chips(Some(&status));
        assert_eq!(chips[0], ("CLIENT_ID · có".to_string(), "sage"));
        assert_eq!(chips[1], ("CLIENT_SECRET · thiếu".to_string(), "ember"));
        assert_eq!(chips[2], ("REFRESH_TOKEN · có".to_string(), "sage"));
        let unknown = oauth_env_chips(None);
        assert!(unknown.iter().all(|(label, tone)| label.ends_with("chưa rõ") && *tone == "muted"));
    }

    #[test]
    fn acp_summary_installed_missing_and_unavailable() {
        let none = acp_summary(None);
        assert_eq!((none.tone, none.label), ("muted", "Chưa đọc được"));

        let missing = acp_summary(Some(&AcpHealth::default()));
        assert_eq!((missing.tone, missing.label), ("ember", "Chưa cài agy"));

        let ready = acp_summary(Some(&AcpHealth {
            agy_installed: true,
            agents_discovered: vec!["director".to_string(), "narrator".to_string()],
            active_sessions: 2,
            ..Default::default()
        }));
        assert_eq!((ready.tone, ready.label), ("sage", "Sẵn sàng"));
        assert!(ready.detail.contains("2 agent"));
        assert!(ready.detail.contains("2 phiên"));
    }

    #[test]
    fn kill_summary_and_state_parse_extra_fields() {
        assert_eq!(kill_summary(None), ("muted", "Chưa rõ"));
        let halted: KillSwitchState =
            serde_json::from_str(r#"{"active":true,"enabled":false,"reason":"x","updated_at":""}"#)
                .unwrap();
        assert_eq!(kill_summary(Some(&halted)), ("ember", "Đang tạm dừng"));
        let running: KillSwitchState =
            serde_json::from_str(r#"{"active":false,"reason":"","updated_at":""}"#).unwrap();
        assert_eq!(kill_summary(Some(&running)), ("sage", "Sẵn sàng"));
    }

    #[test]
    fn budget_summary_maps_state() {
        let ok = Unavailable {
            state: "ok".to_string(),
            detail: Some("Mode A dùng muse2api".to_string()),
            ..Default::default()
        };
        assert_eq!(budget_summary(Some(&ok)), ("sage", "Ổn định".to_string(), "Mode A dùng muse2api".to_string()));
        let warn = Unavailable {
            state: "degraded".to_string(),
            detail: None,
            ..Default::default()
        };
        assert_eq!(budget_summary(Some(&warn)).0, "gold");
        assert_eq!(budget_summary(None).0, "muted");
    }

    #[test]
    fn flow_accounts_summary_and_chips() {
        let flow = FlowAccountsState {
            state: "ok".to_string(),
            active_account: Some(Value::Number(2.into())),
            total: Some(2),
            accounts: Some(vec![
                crate::types::FlowAccountEntry {
                    index: Value::Number(1.into()),
                    label: "Account 1".to_string(),
                    project_id: None,
                    status: Some("ready".to_string()),
                },
                crate::types::FlowAccountEntry {
                    index: Value::Number(2.into()),
                    label: "Account 2".to_string(),
                    project_id: None,
                    status: None,
                },
            ]),
        };
        assert_eq!(
            flow_active_and_total(Some(&flow)),
            ("#2".to_string(), "2".to_string())
        );
        let chips = flow_account_chips(Some(&flow));
        assert_eq!(chips.len(), 2);
        assert_eq!(chips[0], ("Account 1 · Sẵn sàng".to_string(), "muted", false));
        assert_eq!(chips[1], ("Account 2".to_string(), "sage", true));
        assert_eq!(flow_active_and_total(None), ("—".to_string(), "—".to_string()));
        assert!(flow_account_chips(None).is_empty());
    }

    #[test]
    fn production_mode_options_and_or_dash() {
        let opts = production_mode_options("flow");
        assert_eq!(opts.len(), 3);
        assert_eq!(opts[0], ("flow".to_string(), "Mode A · Google Flow".to_string()));
        let extra = production_mode_options("legacy");
        assert_eq!(extra.len(), 4);
        assert_eq!(extra[3].0, "legacy");
        assert_eq!(or_dash("  "), "—");
        assert_eq!(or_dash("x"), "x");
    }
}
