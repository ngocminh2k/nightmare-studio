use serde::Serialize;
use serde_json::Value;
use wasm_bindgen_futures::spawn_local;
use web_sys::{HtmlInputElement, HtmlSelectElement};
use yew::prelude::*;

use crate::api::{post_empty_json, post_json, put_json, use_resource};
use crate::components::ui::data_table::{KeyValue, KvItem};
use crate::components::ui::panel::{Field, Panel, PanelHead};
use crate::components::ui::state::{EmptyState, ErrorNote, StateBadge};
use crate::components::youtube_oauth::YouTubeOAuthControl;
use crate::format::{stamp, Tone};
use crate::types::{
    EditableSettingsConfig, FlowProfileInfo, ModelStatusInfo, ModelsPayload, ProductionScheduleEntry,
    ProductionSchedules, ProviderState, SchedulePayload, SettingsPayload,
};

#[derive(Serialize)]
struct KillSwitchBody {
    active: bool,
    reason: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModelKind {
    Llm,
    Image,
    Video,
}

fn model_statuses<'a>(models: &'a ModelsPayload, kind: ModelKind) -> &'a [ModelStatusInfo] {
    match kind {
        ModelKind::Llm => &models.llm,
        ModelKind::Image => &models.image,
        ModelKind::Video => &models.video,
    }
}

fn format_reset_time(epoch: i64) -> String {
    let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64((epoch * 1000) as f64));
    format!(
        "{:02}/{:02} {:02}:{:02}",
        d.get_date(),
        d.get_month() + 1,
        d.get_hours(),
        d.get_minutes()
    )
}

fn flow_credits_note(
    models: Option<&ModelsPayload>,
    kind: ModelKind,
    id: &str,
    resolution: &str,
    duration: u32,
) -> Option<String> {
    if !id.trim().to_ascii_lowercase().starts_with("flow-") {
        return None;
    }
    let profiles = &models?.flow_profiles;
    let rate = if resolution.trim().eq_ignore_ascii_case("360p") { 1 } else { 3 };
    let needed = duration.max(1) as i64 * rate;
    let mut selected: Vec<&FlowProfileInfo> = profiles.iter().filter(|p| p.selected).collect();
    if selected.is_empty() {
        selected = profiles.iter().collect();
    }
    if selected.is_empty() {
        return Some("chưa có profile Flow".to_string());
    }
    let parts: Vec<String> = selected
        .iter()
        .map(|p| {
            let credits = p
                .credits
                .map(|c| {
                    let suffix = if kind == ModelKind::Video && c < needed {
                        format!(" (<{needed})")
                    } else {
                        String::new()
                    };
                    format!("{c}{suffix}")
                })
                .unwrap_or_else(|| "∞".to_string());
            let limit = p.credits_limit.map(|l| format!("/{l}")).unwrap_or_default();
            let reset = p
                .credits_reset_at
                .map(|r| format!(" reset {}", format_reset_time(r)))
                .unwrap_or_default();
            format!("{}: {credits}{limit}{reset}", p.name)
        })
        .collect();
    Some(parts.join(" · "))
}

fn option_ids(models: Option<&ModelsPayload>, kind: ModelKind, current: &str) -> Vec<String> {
    let mut ids: Vec<String> = models
        .map(|m| {
            model_statuses(m, kind)
                .iter()
                .map(|s| s.id.clone())
                .filter(|id| !id.trim().is_empty())
                .collect()
        })
        .unwrap_or_default();
    let cur = current.trim();
    if !cur.is_empty() && !ids.iter().any(|id| id.eq_ignore_ascii_case(cur)) {
        ids.push(cur.to_string());
    }
    ids
}

fn option_label(
    models: Option<&ModelsPayload>,
    kind: ModelKind,
    id: &str,
    resolution: &str,
    duration: u32,
) -> String {
    let mut label = id.to_string();
    if let Some(models) = models {
        let status = model_statuses(models, kind)
            .iter()
            .find(|s| s.id.eq_ignore_ascii_case(id.trim()));
        match status {
            Some(s) if s.alive => {
                label.push_str(" · alive");
            }
            Some(s) => {
                label.push_str(&format!(
                    " · không alive: {}",
                    s.reason.clone().unwrap_or_else(|| "không rõ".to_string())
                ));
            }
            None => label.push_str(" · không có trong danh sách"),
        }
    }
    if let Some(note) = flow_credits_note(models, kind, id, resolution, duration) {
        label.push_str(&format!(" · {note}"));
    }
    label
}

#[derive(Properties, PartialEq)]
struct ModelPickerProps {
    kind: ModelKind,
    value: String,
    models: Option<ModelsPayload>,
    resolution: String,
    duration: u32,
    onchange: Callback<String>,
}

#[function_component(ModelPicker)]
fn model_picker(props: &ModelPickerProps) -> Html {
    let ids = option_ids(props.models.as_ref(), props.kind, &props.value);
    let onchange = props.onchange.clone();
    let value = props.value.clone();
    html! {
        <select
            value={value.clone()}
            onchange={Callback::from(move |e: Event| {
                if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                    onchange.emit(sel.value());
                }
            })}
        >
            { for ids.iter().map(|id| {
                let selected = id.trim().eq_ignore_ascii_case(value.trim());
                let label = option_label(
                    props.models.as_ref(),
                    props.kind,
                    id,
                    &props.resolution,
                    props.duration,
                );
                html! { <option value={id.clone()} selected={selected}>{ label }</option> }
            })}
        </select>
    }
}

#[derive(Clone, Properties, PartialEq)]
struct FallbackEditorProps {
    kind: ModelKind,
    primary: String,
    items: Vec<String>,
    models: Option<ModelsPayload>,
    resolution: String,
    duration: u32,
    onchange: Callback<Vec<String>>,
}

#[function_component(FallbackEditor)]
fn fallback_editor(props: &FallbackEditorProps) -> Html {
    let items = props.items.clone();
    let add = {
        let items = items.clone();
        let props = (*props).clone();
        Callback::from(move |_: MouseEvent| {
            let candidates = option_ids(props.models.as_ref(), props.kind, "");
            let next = candidates
                .into_iter()
                .find(|id| {
                    !id.trim().eq_ignore_ascii_case(props.primary.trim())
                        && !items.iter().any(|x| x.eq_ignore_ascii_case(id))
                })
                .or_else(|| Some(String::new()));
            if let Some(next) = next {
                let mut updated = items.clone();
                updated.push(next);
                props.onchange.emit(updated);
            }
        })
    };
    html! {
        <div class="stack" style="gap: 6px;">
            { for items.iter().enumerate().map(|(idx, item)| {
                let props: FallbackEditorProps = (*props).clone();
                let items = items.clone();
                let item = item.clone();
                let ids = option_ids(props.models.as_ref(), props.kind, &item)
                    .into_iter()
                    .filter(|id| {
                        id.eq_ignore_ascii_case(&item)
                            || (!id.eq_ignore_ascii_case(props.primary.trim())
                                && !items.iter().enumerate().any(|(i, x)| i != idx && x.eq_ignore_ascii_case(id)))
                    })
                    .collect::<Vec<_>>();
                let on_select = {
                    let props = props.clone();
                    let items = items.clone();
                    Callback::from(move |e: Event| {
                        if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                            let mut next = items.clone();
                            if let Some(slot) = next.get_mut(idx) {
                                *slot = sel.value();
                            }
                            props.onchange.emit(next);
                        }
                    })
                };
                let on_up = {
                    let props = props.clone();
                    let items = items.clone();
                    Callback::from(move |_: MouseEvent| {
                        if idx == 0 {
                            return;
                        }
                        let mut next = items.clone();
                        next.swap(idx - 1, idx);
                        props.onchange.emit(next);
                    })
                };
                let on_down = {
                    let props = props.clone();
                    let items = items.clone();
                    Callback::from(move |_: MouseEvent| {
                        if idx + 1 >= items.len() {
                            return;
                        }
                        let mut next = items.clone();
                        next.swap(idx, idx + 1);
                        props.onchange.emit(next);
                    })
                };
                let on_remove = {
                    let props = props.clone();
                    let items = items.clone();
                    Callback::from(move |_: MouseEvent| {
                        let mut next = items.clone();
                        if idx < next.len() {
                            next.remove(idx);
                        }
                        props.onchange.emit(next);
                    })
                };
                let selected = item.clone();
                html! {
                    <div class="row" key={format!("{idx}-{item}")} style="gap: 6px; align-items: center;">
                        <select value={selected.clone()} onchange={on_select}>
                            { for ids.iter().map(|id| {
                                let label = option_label(
                                    props.models.as_ref(),
                                    props.kind,
                                    id,
                                    &props.resolution,
                                    props.duration,
                                );
                                html! { <option value={id.clone()} selected={id.eq_ignore_ascii_case(&selected)}>{ label }</option> }
                            })}
                        </select>
                        <button type="button" class="button" disabled={idx == 0} onclick={on_up} title="Đưa lên">{ "↑" }</button>
                        <button type="button" class="button" disabled={idx + 1 >= items.len()} onclick={on_down} title="Đưa xuống">{ "↓" }</button>
                        <button type="button" class="button" onclick={on_remove} title="Xoá">{ "✕" }</button>
                    </div>
                }
            })}
            <div class="row wrap">
                <button type="button" class="button" onclick={add}>{ "+ Thêm fallback" }</button>
                { if items.is_empty() {
                    html! { <span class="muted" style="font-size: 12px;">{ "Để trống = tắt fallback" }</span> }
                } else { html! {} }}
            </div>
        </div>
    }
}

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

fn collect_model_warnings(cfg: &EditableSettingsConfig, models: Option<&ModelsPayload>) -> Vec<String> {
    let Some(models) = models else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    let mut check = |kind: ModelKind, id: &str| {
        if id.trim().is_empty() || model_statuses(models, kind).is_empty() {
            return;
        }
        match model_statuses(models, kind)
            .iter()
            .find(|s| s.id.eq_ignore_ascii_case(id.trim()))
        {
            Some(s) if s.alive => {}
            Some(s) => out.push(format!(
                "{id}: {}",
                s.reason.clone().unwrap_or_else(|| "không alive".to_string())
            )),
            None => out.push(format!("{id}: không có trong danh sách model hiện tại")),
        }
    };
    check(ModelKind::Llm, &cfg.mode_a_llm_model);
    for m in &cfg.mode_a_llm_fallback_models {
        check(ModelKind::Llm, m);
    }
    check(ModelKind::Image, &cfg.mode_a_image_model);
    for m in &cfg.mode_a_image_fallback_models {
        check(ModelKind::Image, m);
    }
    check(ModelKind::Video, &cfg.mode_a_video_model);
    for m in &cfg.mode_a_video_fallback_models {
        check(ModelKind::Video, m);
    }
    out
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ScheduleMode {
    Flow,
    Code,
    Gemini,
}

impl ScheduleMode {
    const ALL: [ScheduleMode; 3] = [Self::Flow, Self::Code, Self::Gemini];

    fn key(self) -> &'static str {
        match self {
            ScheduleMode::Flow => "flow",
            ScheduleMode::Code => "code",
            ScheduleMode::Gemini => "gemini",
        }
    }

    fn title(self) -> &'static str {
        match self {
            ScheduleMode::Flow => "Mode A · Google Flow",
            ScheduleMode::Code => "Mode B · HyperFrames (code)",
            ScheduleMode::Gemini => "Mode C · Gemini API",
        }
    }

    fn entry(self, s: &ProductionSchedules) -> &ProductionScheduleEntry {
        match self {
            ScheduleMode::Flow => &s.flow,
            ScheduleMode::Code => &s.code,
            ScheduleMode::Gemini => &s.gemini,
        }
    }

    fn entry_mut(self, s: &mut ProductionSchedules) -> &mut ProductionScheduleEntry {
        match self {
            ScheduleMode::Flow => &mut s.flow,
            ScheduleMode::Code => &mut s.code,
            ScheduleMode::Gemini => &mut s.gemini,
        }
    }
}

fn parse_cron_field(raw: &str, name: &str, max: u32) -> Result<(), String> {
    if raw.is_empty() || !raw.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("{name} phải là số nguyên 0–{max}."));
    }
    let value = raw
        .parse::<u32>()
        .map_err(|_| format!("{name} phải là số nguyên 0–{max}."))?;
    if value > max {
        return Err(format!("{name} phải trong khoảng 0–{max}."));
    }
    Ok(())
}

/// Validates the daily cron form `M H * * *` (minutes 0–59, hours 0–23), mirroring the server rule.
fn validate_cron_local(raw: &str) -> Result<(), String> {
    let parts: Vec<&str> = raw.split_whitespace().collect();
    if parts.len() != 5 {
        return Err("Cron phải có 5 trường dạng 'M H * * *'.".to_string());
    }
    parse_cron_field(parts[0], "Phút", 59)?;
    parse_cron_field(parts[1], "Giờ", 23)?;
    if parts[2] != "*" || parts[3] != "*" || parts[4] != "*" {
        return Err("Chỉ hỗ trợ lịch hằng ngày dạng 'M H * * *' (3 trường cuối là '*').".to_string());
    }
    Ok(())
}

/// Legacy fallback when the API does not return `production_schedules` yet: flow mirrors the old
/// single schedule fields; code/gemini stay off with blank placeholders (no fake schedule).
fn legacy_schedules(cfg: &EditableSettingsConfig) -> ProductionSchedules {
    ProductionSchedules {
        flow: ProductionScheduleEntry {
            enabled: cfg.daily_publish_enabled,
            cron_local: cfg.production_cron_local.clone(),
        },
        code: ProductionScheduleEntry::default(),
        gemini: ProductionScheduleEntry::default(),
    }
}

fn effective_schedules(
    cfg: &EditableSettingsConfig,
    top: Option<&ProductionSchedules>,
) -> ProductionSchedules {
    cfg.production_schedules
        .clone()
        .or_else(|| top.cloned())
        .unwrap_or_else(|| legacy_schedules(cfg))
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

fn validate_production_schedules(
    schedules: &ProductionSchedules,
) -> Option<(ScheduleMode, String)> {
    ScheduleMode::ALL.iter().find_map(|&mode| {
        let entry = mode.entry(schedules);
        // A disabled mode with a blank cron is simply "no schedule", not an invalid form.
        if !entry.enabled && entry.cron_local.trim().is_empty() {
            return None;
        }
        validate_cron_local(&entry.cron_local)
            .err()
            .map(|err| (mode, err))
    })
}

fn update_schedule<F>(
    draft: &UseStateHandle<Option<EditableSettingsConfig>>,
    cfg: &EditableSettingsConfig,
    top: Option<&ProductionSchedules>,
    mode: ScheduleMode,
    f: F,
) where
    F: FnOnce(&mut ProductionScheduleEntry),
{
    let mut schedules = effective_schedules(cfg, top);
    f(mode.entry_mut(&mut schedules));
    let mut next = cfg.clone();
    next.production_schedules = Some(schedules);
    draft.set(Some(next));
}

fn normalize_settings_for_save(cfg: &EditableSettingsConfig) -> EditableSettingsConfig {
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

fn value_key_str(val: Option<&Value>) -> String {
    match val {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => "—".to_string(),
    }
}

fn format_provider_summary(state: &ProviderState) -> String {
    let base = state
        .mode
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| state.model.as_deref().filter(|s| !s.is_empty()))
        .unwrap_or("—");

    let mut preset = Vec::new();
    if let Some(voice) = state.voice.as_deref().filter(|s| !s.is_empty()) {
        preset.push(voice.to_string());
    }
    if let Some(model) = state
        .model
        .as_deref()
        .filter(|s| !s.is_empty() && *s != base)
    {
        preset.push(model.to_string());
    }
    if let Some(lang) = state.language.as_deref().filter(|s| !s.is_empty()) {
        preset.push(lang.to_string());
    }
    if let Some(speed) = state.speed.filter(|s| s.is_finite()) {
        preset.push(format!("speed={speed}"));
    }
    if let Some(step) = state.num_step {
        preset.push(format!("step={step}"));
    }
    if let Some(gs) = state.guidance_scale.filter(|g| g.is_finite()) {
        preset.push(format!("gs={gs}"));
    }

    if preset.is_empty() {
        base.to_string()
    } else {
        format!("{base} · {}", preset.join(" · "))
    }
}

fn update_form<F>(
    draft: &UseStateHandle<Option<EditableSettingsConfig>>,
    current: &EditableSettingsConfig,
    f: F,
) where
    F: FnOnce(&mut EditableSettingsConfig),
{
    let mut next = current.clone();
    f(&mut next);
    draft.set(Some(next));
}

/// Settings (`/settings`): live editable studio configuration for Mode A (Flow) + Mode B (GPU) + Mode C (Gemini) + Schedule + Kill Switch.
#[function_component(SettingsView)]
pub fn settings_view() -> Html {
    let settings = use_resource::<SettingsPayload>(Some("settings".to_string()), Some(30_000));
    let data = settings.data.as_ref();
    let models = use_resource::<ModelsPayload>(Some("providers/models".to_string()), Some(60_000));
    let models_data = models.data.clone();
    let schedule_res = use_resource::<SchedulePayload>(Some("schedule".to_string()), None);
    let schedule_payload = schedule_res.data.as_ref();
    let top_schedules = data.and_then(|d| d.production_schedules.clone());
    let timezone = data
        .and_then(|d| d.timezone.clone())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            schedule_payload
                .and_then(|s| s.cadence.as_ref())
                .and_then(|c| c.timezone.clone())
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            schedule_payload
                .and_then(|s| s.automation.as_ref())
                .and_then(|a| {
                    a.modes
                        .iter()
                        .find_map(|m| m.timezone.clone().filter(|t| !t.trim().is_empty()))
                })
        })
        .unwrap_or_else(|| "—".to_string());
    let refreshing_models = use_state(|| false);
    let models_msg = use_state(String::new);
    let save_warn = use_state(String::new);

    let on_refresh_models = {
        let refreshing_models = refreshing_models.clone();
        let models_msg = models_msg.clone();
        let refresh = models.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            refreshing_models.set(true);
            models_msg.set(String::new());
            let refreshing_models = refreshing_models.clone();
            let models_msg = models_msg.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                match post_empty_json::<ModelsPayload>("providers/models/refresh-credits").await {
                    Ok(payload) => {
                        models_msg.set(match payload.refresh_error {
                            Some(err) => format!("Đã kiểm tra lại một phần: {err}"),
                            None => "Đã kiểm tra lại models/credits.".to_string(),
                        });
                    }
                    Err(msg) => models_msg.set(format!("Không kiểm tra lại được: {msg}")),
                }
                refresh.emit(());
                refreshing_models.set(false);
            });
        })
    };

    let draft_form = use_state(|| None::<EditableSettingsConfig>);
    let saving = use_state(|| false);
    let save_msg = use_state(String::new);
    let save_err = use_state(String::new);
    let toggling_kill = use_state(|| false);

    let form = (*draft_form)
        .clone()
        .or_else(|| data.and_then(|d| d.editable_config.clone()));

    let on_save = {
        let form = form.clone();
        let draft_form = draft_form.clone();
        let saving = saving.clone();
        let save_msg = save_msg.clone();
        let save_err = save_err.clone();
        let save_warn = save_warn.clone();
        let models_data = models_data.clone();
        let top_schedules = top_schedules.clone();
        let refresh = settings.refresh.clone();
        let models_refresh = models.refresh.clone();
        let schedule_refresh = schedule_res.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            let Some(current) = form.clone() else {
                return;
            };
            let has_schedules = current.production_schedules.is_some() || top_schedules.is_some();
            let effective = effective_schedules(&current, top_schedules.as_ref());
            if has_schedules {
                if let Some((mode, err)) = validate_production_schedules(&effective) {
                    save_msg.set(String::new());
                    save_err.set(format!("{}: {err}", mode.title()));
                    return;
                }
            }
            let mut normalized = normalize_settings_for_save(&current);
            if has_schedules {
                normalized.production_schedules = Some(normalize_production_schedules(&effective));
            }
            let warnings = collect_model_warnings(&normalized, models_data.as_ref());
            saving.set(true);
            save_msg.set(String::new());
            save_err.set(String::new());
            save_warn.set(if warnings.is_empty() {
                String::new()
            } else {
                format!("Cảnh báo (không chặn lưu): {}", warnings.join("; "))
            });
            let models_refresh = models_refresh.clone();
            let schedule_refresh = schedule_refresh.clone();
            let draft_form = draft_form.clone();
            let saving = saving.clone();
            let save_msg = save_msg.clone();
            let save_err = save_err.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                match put_json::<_, SettingsPayload>("settings", &normalized).await {
                    Ok(updated) => {
                        if let Some(cfg) = updated.editable_config {
                            draft_form.set(Some(cfg));
                        } else {
                            draft_form.set(Some(normalized));
                        }
                        save_msg.set(
                            "Đã lưu cấu hình vào channel_manager.yaml & studio.db.".to_string(),
                        );
                        refresh.emit(());
                        models_refresh.emit(());
                        schedule_refresh.emit(());
                    }
                    Err(msg) => {
                        save_err.set(if msg.is_empty() {
                            "Không lưu được cấu hình".to_string()
                        } else {
                            msg
                        });
                    }
                }
                saving.set(false);
            });
        })
    };

    let kill_active = data
        .and_then(|d| d.safety.as_ref())
        .and_then(|s| s.kill_switch.as_ref())
        .is_some_and(|k| k.active);

    let on_toggle_kill = {
        let toggling_kill = toggling_kill.clone();
        let save_err = save_err.clone();
        let refresh = settings.refresh.clone();
        Callback::from(move |_: MouseEvent| {
            toggling_kill.set(true);
            save_err.set(String::new());
            let next_active = !kill_active;
            let body = KillSwitchBody {
                active: next_active,
                reason: if next_active {
                    "Tạm dừng từ màn Settings".to_string()
                } else {
                    String::new()
                },
            };
            let toggling_kill = toggling_kill.clone();
            let save_err = save_err.clone();
            let refresh = refresh.clone();
            spawn_local(async move {
                match post_json::<_, Value>("kill", &body).await {
                    Ok(_) => refresh.emit(()),
                    Err(msg) => {
                        save_err.set(if msg.is_empty() {
                            "Không đổi được trạng thái Kill switch".to_string()
                        } else {
                            msg
                        });
                    }
                }
                toggling_kill.set(false);
            });
        })
    };

    let combined_error = if !settings.error.is_empty() {
        settings.error.clone()
    } else {
        (*save_err).clone()
    };

    let flow_acc = data.and_then(|d| d.flow_accounts.as_ref());
    let mut providers_sorted: Vec<(&String, &ProviderState)> = data
        .map(|d| d.providers.iter().collect())
        .unwrap_or_default();
    providers_sorted.sort_by(|(a, _), (b, _)| a.cmp(b));

    html! {
        <>
            <ErrorNote message={combined_error} />

            <Panel class_name="block" aria_label="Cấu hình trực tiếp">
                <div class="panel-head" style="align-items: center; flex-wrap: wrap;">
                    <div>
                        <p class="eyebrow">{ "Cấu hình vận hành (Ghi thẳng YAML & studio.db)" }</p>
                        <h2>{ "Chế độ sản xuất Mode A / Mode B / Mode C · Lịch đăng · Ngưỡng Channel Manager" }</h2>
                    </div>
                    <div class="row wrap">
                        { if !save_msg.is_empty() {
                            html! { <span class="notice">{ (*save_msg).clone() }</span> }
                        } else {
                            html! {}
                        }}
                        { if !save_warn.is_empty() {
                            html! { <span class="notice" style="color: var(--warn, #d97706);">{ (*save_warn).clone() }</span> }
                        } else {
                            html! {}
                        }}
                        <button
                            type="button"
                            class="button primary"
                            disabled={*saving || form.is_none()}
                            onclick={on_save}
                        >
                            { if *saving { "Đang lưu…" } else { "Lưu cấu hình" } }
                        </button>
                    </div>
                </div>

                { if let Some(cfg) = form.clone() {
                    let on_mode = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |e: Event| {
                            if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                                update_form(&draft, &cfg, |c| c.default_production_mode = sel.value());
                            }
                        })
                    };
                    let on_video_model = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |next_model: String| {
                            update_form(&draft, &cfg, |c| {
                                let was_flow = is_flow_video_model(&c.mode_a_video_model);
                                let now_flow = is_flow_video_model(&next_model);
                                c.mode_a_video_model = next_model.clone();
                                if now_flow {
                                    c.mode_a_video_duration = c.mode_a_video_duration.clamp(3, 10);
                                    c.mode_a_multishot_max_seconds = 10;
                                    c.mode_a_multishot_max_scenes =
                                        c.mode_a_multishot_max_scenes.clamp(2, 4);
                                } else if was_flow {
                                    c.mode_a_video_duration = c.mode_a_video_duration.clamp(4, 10);
                                    if c.mode_a_multishot_max_seconds <= 10 {
                                        c.mode_a_multishot_max_seconds = 24;
                                    }
                                }
                            });
                        })
                    };
                    let on_image_model = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |next_model: String| {
                            update_form(&draft, &cfg, |c| c.mode_a_image_model = next_model);
                        })
                    };
                    let on_duration = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |e: InputEvent| {
                            if let Some(inp) = e.target_dyn_into::<HtmlInputElement>() {
                                if let Ok(v) = inp.value().parse::<u32>() {
                                    update_form(&draft, &cfg, |c| c.mode_a_video_duration = v);
                                }
                            }
                        })
                    };
                    let on_shot_mode = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |e: Event| {
                            if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                                update_form(&draft, &cfg, |c| c.mode_a_shot_mode = sel.value());
                            }
                        })
                    };
                    let on_ms_seconds = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |e: InputEvent| {
                            if let Some(inp) = e.target_dyn_into::<HtmlInputElement>() {
                                if let Ok(v) = inp.value().parse::<u32>() {
                                    update_form(&draft, &cfg, |c| {
                                        c.mode_a_multishot_max_seconds = v
                                    });
                                }
                            }
                        })
                    };
                    let on_ms_scenes = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |e: InputEvent| {
                            if let Some(inp) = e.target_dyn_into::<HtmlInputElement>() {
                                if let Ok(v) = inp.value().parse::<u32>() {
                                    update_form(&draft, &cfg, |c| {
                                        c.mode_a_multishot_max_scenes = v
                                    });
                                }
                            }
                        })
                    };
                    let on_bgm = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |e: InputEvent| {
                            if let Some(inp) = e.target_dyn_into::<HtmlInputElement>() {
                                if let Ok(v) = inp.value().parse::<f64>() {
                                    if v.is_finite() {
                                        update_form(&draft, &cfg, |c| c.bgm_volume = v);
                                    }
                                }
                            }
                        })
                    };
                    let on_gpu = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |e: Event| {
                            if let Some(inp) = e.target_dyn_into::<HtmlInputElement>() {
                                update_form(&draft, &cfg, |c| c.mode_b_gpu = inp.checked());
                            }
                        })
                    };
                    let on_hour = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |e: InputEvent| {
                            if let Some(inp) = e.target_dyn_into::<HtmlInputElement>() {
                                if let Ok(v) = inp.value().parse::<u32>() {
                                    update_form(&draft, &cfg, |c| c.publish_hour_vn = v);
                                }
                            }
                        })
                    };
                    let on_cron = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |e: InputEvent| {
                            if let Some(inp) = e.target_dyn_into::<HtmlInputElement>() {
                                update_form(&draft, &cfg, |c| c.production_cron_local = inp.value());
                            }
                        })
                    };
                    let on_ctr = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |e: InputEvent| {
                            if let Some(inp) = e.target_dyn_into::<HtmlInputElement>() {
                                if let Ok(v) = inp.value().parse::<f64>() {
                                    if v.is_finite() {
                                        update_form(&draft, &cfg, |c| c.min_ctr_pct = v);
                                    }
                                }
                            }
                        })
                    };
                    let on_retention = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |e: InputEvent| {
                            if let Some(inp) = e.target_dyn_into::<HtmlInputElement>() {
                                if let Ok(v) = inp.value().parse::<f64>() {
                                    if v.is_finite() {
                                        update_form(&draft, &cfg, |c| c.min_avg_view_pct = v);
                                    }
                                }
                            }
                        })
                    };
                    let on_daily = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |e: Event| {
                            if let Some(inp) = e.target_dyn_into::<HtmlInputElement>() {
                                update_form(&draft, &cfg, |c| c.daily_publish_enabled = inp.checked());
                            }
                        })
                    };

                    let is_flow_vid = is_flow_video_model(&cfg.mode_a_video_model);
                    let one_shot_min = if is_flow_vid { "3" } else { "4" };
                    let one_shot_label = if is_flow_vid {
                        "Độ dài clip đơn One-shot (3–10s · Omni Flash 1.2)"
                    } else {
                        "Độ dài clip đơn One-shot (4–10s · Muse)"
                    };
                    let ms_min = if is_flow_vid { "3" } else { "8" };
                    let ms_max = if is_flow_vid { "10" } else { "30" };
                    let ms_label = if is_flow_vid {
                        "Độ dài tối đa nhóm Multi-shot (3–10s · tự gom tối đa 10s)"
                    } else {
                        "Độ dài tối đa nhóm Multi-shot (8–30s · Muse mặc định 24s)"
                    };
                    let ms_scenes_max = if is_flow_vid { "4" } else { "6" };
                    let ms_scenes_label = if is_flow_vid {
                        "Số cảnh tối đa / nhóm (2–4)"
                    } else {
                        "Số cảnh tối đa / nhóm (2–6)"
                    };

                    html! {
                        <div class="columns-2">
                            <div class="stack">
                                <Field label="Chế độ sản xuất mặc định (Cả Mode A, Mode B & Mode C đều hoạt động)">
                                    <select value={cfg.default_production_mode.clone()} onchange={on_mode}>
                                        <option value="code" selected={cfg.default_production_mode == "code"}>
                                            { "Mode B — HyperFrames GPU + 8-Agent (0 Flow credit)" }
                                        </option>
                                        <option value="flow" selected={cfg.default_production_mode == "flow"}>
                                            { "Mode A — muse2api (Meta Muse Ảnh/Video + LLM + Flow bridge)" }
                                        </option>
                                        <option value="gemini" selected={cfg.default_production_mode == "gemini"}>
                                            { "Mode C — Gemini API trực tiếp (code + LLM, 0 Flow credit)" }
                                        </option>
                                    </select>
                                </Field>

                                <div class="columns-2">
                                    <Field label="Mode A · Model Video">
                                        <ModelPicker
                                            kind={ModelKind::Video}
                                            value={cfg.mode_a_video_model.clone()}
                                            models={models_data.clone()}
                                            resolution={cfg.mode_a_video_resolution.clone()}
                                            duration={cfg.mode_a_video_duration}
                                            onchange={on_video_model.clone()}
                                        />
                                    </Field>
                                    <Field label="Mode A · Model Ảnh">
                                        <ModelPicker
                                            kind={ModelKind::Image}
                                            value={cfg.mode_a_image_model.clone()}
                                            models={models_data.clone()}
                                            resolution={cfg.mode_a_video_resolution.clone()}
                                            duration={cfg.mode_a_video_duration}
                                            onchange={on_image_model.clone()}
                                        />
                                    </Field>
                                </div>

                                <div class="columns-2">
                                    <Field label={one_shot_label}>
                                        <input
                                            type="number"
                                            min={one_shot_min}
                                            max="10"
                                            value={cfg.mode_a_video_duration.to_string()}
                                            oninput={on_duration}
                                        />
                                    </Field>
                                    <Field label="Âm lượng nhạc nền Horror BGM (0.05–0.80)">
                                        <input
                                            type="number"
                                            step="0.02"
                                            min="0.05"
                                            max="0.8"
                                            value={cfg.bgm_volume.to_string()}
                                            oninput={on_bgm}
                                        />
                                    </Field>
                                </div>

                                <Field label="Chế độ dựng Video Mode A">
                                    <select value={cfg.mode_a_shot_mode.clone()} onchange={on_shot_mode}>
                                        <option value="multishot" selected={cfg.mode_a_shot_mode != "oneshot"}>
                                            { "Multi-shot (Mặc định — gom nhiều cảnh / clip)" }
                                        </option>
                                        <option value="oneshot" selected={cfg.mode_a_shot_mode == "oneshot"}>
                                            { "One-shot (Tùy chọn — 1 cảnh / clip)" }
                                        </option>
                                    </select>
                                </Field>

                                <div class="columns-2">
                                    <Field label={ms_label}>
                                        <input
                                            type="number"
                                            min={ms_min}
                                            max={ms_max}
                                            value={cfg.mode_a_multishot_max_seconds.to_string()}
                                            oninput={on_ms_seconds}
                                        />
                                    </Field>
                                    <Field label={ms_scenes_label}>
                                        <input
                                            type="number"
                                            min="2"
                                            max={ms_scenes_max}
                                            value={cfg.mode_a_multishot_max_scenes.to_string()}
                                            oninput={on_ms_scenes}
                                        />
                                    </Field>
                                </div>

                                <label class="row" style="cursor: pointer; padding-top: 4px;">
                                    <input
                                        type="checkbox"
                                        checked={cfg.mode_b_gpu}
                                        onchange={on_gpu}
                                        style="width: 16px; height: 16px;"
                                    />
                                    <span>{ "Bật GPU NVENC & Chrome GPU cho Mode B (`--gpu --browser-gpu`)" }</span>
                                </label>
                            </div>

                            <div class="stack">
                                <div class="columns-2">
                                    <Field label="Giờ tự động Public hàng ngày (GMT+7)">
                                        <input
                                            type="number"
                                            min="0"
                                            max="23"
                                            value={cfg.publish_hour_vn.to_string()}
                                            oninput={on_hour}
                                        />
                                    </Field>
                                    <Field label="Cron sản xuất sáng (Local)">
                                        <input value={cfg.production_cron_local.clone()} oninput={on_cron} />
                                    </Field>
                                </div>

                                <div class="columns-2">
                                    <Field label="Ngưỡng cảnh báo CTR thấp (%)">
                                        <input
                                            type="number"
                                            step="0.5"
                                            min="1"
                                            max="25"
                                            value={cfg.min_ctr_pct.to_string()}
                                            oninput={on_ctr}
                                        />
                                    </Field>
                                    <Field label="Ngưỡng cảnh báo Retention thấp (%)">
                                        <input
                                            type="number"
                                            step="1"
                                            min="10"
                                            max="90"
                                            value={cfg.min_avg_view_pct.to_string()}
                                            oninput={on_retention}
                                        />
                                    </Field>
                                </div>

                                <label class="row" style="cursor: pointer; padding-top: 4px;">
                                    <input
                                        type="checkbox"
                                        checked={cfg.daily_publish_enabled}
                                        onchange={on_daily}
                                        style="width: 16px; height: 16px;"
                                    />
                                    <span>{ "Bật lịch xuất bản tự động 1 tập/ngày" }</span>
                                </label>
                            </div>
                        </div>
                    }
                } else {
                    html! {
                        <EmptyState
                            title="Đang tải cấu hình…"
                            reason={Some("Đang đọc /api/settings.".to_string())}
                        />
                    }
                }}
            </Panel>

            <Panel class_name="block" aria_label="Lịch sản xuất theo Mode">
                <PanelHead
                    eyebrow="Scheduler · theo Mode"
                    title={html! { "Lịch sản xuất theo Mode" }}
                    level={2}
                />
                <p class="muted" style="margin: 0 0 10px; font-size: 12.5px;">
                    { format!(
                        "Mỗi Mode có lịch sản xuất riêng (giờ địa phương theo múi giờ {}). Cron dạng M H * * * — phút 0–59, giờ 0–23. Lưu bằng nút 'Lưu cấu hình' phía trên.",
                        timezone
                    ) }
                </p>
                { if let Some(cfg) = form.clone() {
                    let schedules = effective_schedules(&cfg, top_schedules.as_ref());
                    html! {
                        <div class="stack">
                            { for ScheduleMode::ALL.iter().map(|&mode| {
                                let entry = mode.entry(&schedules).clone();
                                let err = if !entry.enabled && entry.cron_local.trim().is_empty() {
                                    None
                                } else {
                                    validate_cron_local(&entry.cron_local).err()
                                };
                                let next_run = schedule_payload
                                    .and_then(|s| s.automation.as_ref())
                                    .and_then(|a| a.modes.iter().find(|m| m.mode == mode.key()))
                                    .and_then(|m| m.next_run_at.clone())
                                    .filter(|s| !s.trim().is_empty());
                                let mode_tz = schedule_payload
                                    .and_then(|s| s.automation.as_ref())
                                    .and_then(|a| a.modes.iter().find(|m| m.mode == mode.key()))
                                    .and_then(|m| m.timezone.clone())
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or_else(|| timezone.clone());
                                let on_toggle = {
                                    let draft = draft_form.clone();
                                    let cfg = cfg.clone();
                                    let top = top_schedules.clone();
                                    Callback::from(move |e: Event| {
                                        if let Some(inp) = e.target_dyn_into::<HtmlInputElement>() {
                                            let checked = inp.checked();
                                            update_schedule(&draft, &cfg, top.as_ref(), mode, move |entry| {
                                                entry.enabled = checked;
                                            });
                                        }
                                    })
                                };
                                let on_cron = {
                                    let draft = draft_form.clone();
                                    let cfg = cfg.clone();
                                    let top = top_schedules.clone();
                                    Callback::from(move |e: InputEvent| {
                                        if let Some(inp) = e.target_dyn_into::<HtmlInputElement>() {
                                            let value = inp.value();
                                            update_schedule(&draft, &cfg, top.as_ref(), mode, move |entry| {
                                                entry.cron_local = value;
                                            });
                                        }
                                    })
                                };
                                html! {
                                    <div
                                        key={mode.key()}
                                        class="row wrap"
                                        style="gap: 0.75rem; align-items: flex-start; padding: 10px 12px; border: 1px solid var(--line); border-radius: 8px; background: var(--panel2);"
                                    >
                                        <div style="flex: 1 1 180px; min-width: 0;">
                                            <strong>{ mode.title() }</strong>
                                            <div class="muted" style="font-size: 12px;">
                                                <code>{ mode.key() }</code>
                                            </div>
                                        </div>
                                        <label class="row" style="gap: 6px; cursor: pointer; align-items: center; min-height: 36px;">
                                            <input
                                                type="checkbox"
                                                checked={entry.enabled}
                                                onchange={on_toggle}
                                                style="width: 16px; height: 16px;"
                                            />
                                            <span>{ if entry.enabled { "Đang bật" } else { "Đang tắt" } }</span>
                                        </label>
                                        <div class="stack" style="gap: 4px; flex: 1 1 220px;">
                                            <label class="field" style="gap: 4px;">
                                                <span>{ format!("Cron {} (M H * * *)", mode.key()) }</span>
                                                <input
                                                    value={entry.cron_local.clone()}
                                                    oninput={on_cron}
                                                    placeholder="M H * * *"
                                                    aria-invalid={err.is_some().then_some("true")}
                                                />
                                            </label>
                                            { if let Some(message) = err {
                                                html! {
                                                    <span class="notice error" role="alert" style="font-size: 12px;">
                                                        { message }
                                                    </span>
                                                }
                                            } else {
                                                html! {}
                                            }}
                                        </div>
                                        <div class="muted" style="font-size: 12px; flex: 1 1 180px;">
                                            <div>{ format!("Múi giờ: {mode_tz}") }</div>
                                            <div>
                                                { match next_run.as_deref() {
                                                    Some(ts) => format!("Chạy kế tiếp: {}", stamp(Some(ts))),
                                                    None => "Chạy kế tiếp: —".to_string(),
                                                }}
                                            </div>
                                        </div>
                                    </div>
                                }
                            })}
                        </div>
                    }
                } else {
                    html! {
                        <EmptyState
                            title="Đang tải lịch sản xuất…"
                            reason={Some("Đang đọc /api/settings.".to_string())}
                        />
                    }
                }}
            </Panel>

            <Panel class_name="block" aria_label="Model & fallback">
                <div class="panel-head" style="align-items: center; flex-wrap: wrap;">
                    <div>
                        <p class="eyebrow">{ "Mode A · LLM / Ảnh / Video" }</p>
                        <h2>{ "Model chính, fallback & độ phân giải video" }</h2>
                        <p class="muted" style="margin: 2px 0 0; font-size: 12px;">
                            { match &models_data {
                                Some(m) if !m.checked_at.is_empty() => format!("Kiểm tra lúc {}", m.checked_at),
                                _ => "Chưa có dữ liệu trạng thái model".to_string(),
                            }}
                            { if !models.error.is_empty() { format!(" · Lỗi: {}", models.error) } else { String::new() } }
                        </p>
                    </div>
                    <div class="row wrap">
                        { if !models_msg.is_empty() {
                            html! { <span class="notice">{ (*models_msg).clone() }</span> }
                        } else { html! {} }}
                        <button type="button" class="button" disabled={*refreshing_models || *saving} onclick={on_refresh_models}>
                            { if *refreshing_models { "Đang kiểm tra…" } else { "Kiểm tra lại models/credits" } }
                        </button>
                    </div>
                </div>
                { if let Some(cfg) = form {
                    let on_resolution = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |e: Event| {
                            if let Some(sel) = e.target_dyn_into::<HtmlSelectElement>() {
                                let value = sel.value();
                                update_form(&draft, &cfg, |c| c.mode_a_video_resolution = value);
                            }
                        })
                    };
                    let on_llm_model = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |next_model: String| {
                            update_form(&draft, &cfg, |c| c.mode_a_llm_model = next_model);
                        })
                    };
                    let on_llm_fallbacks = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |next: Vec<String>| {
                            update_form(&draft, &cfg, |c| c.mode_a_llm_fallback_models = next);
                        })
                    };
                    let on_image_model = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |next_model: String| {
                            update_form(&draft, &cfg, |c| c.mode_a_image_model = next_model);
                        })
                    };
                    let on_image_fallbacks = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |next: Vec<String>| {
                            update_form(&draft, &cfg, |c| c.mode_a_image_fallback_models = next);
                        })
                    };
                    let on_video_model = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |next_model: String| {
                            update_form(&draft, &cfg, |c| {
                                let was_flow = is_flow_video_model(&c.mode_a_video_model);
                                let now_flow = is_flow_video_model(&next_model);
                                c.mode_a_video_model = next_model.clone();
                                if now_flow {
                                    c.mode_a_video_duration = c.mode_a_video_duration.clamp(3, 10);
                                    c.mode_a_multishot_max_seconds = 10;
                                    c.mode_a_multishot_max_scenes =
                                        c.mode_a_multishot_max_scenes.clamp(2, 4);
                                } else if was_flow {
                                    c.mode_a_video_duration = c.mode_a_video_duration.clamp(4, 10);
                                    if c.mode_a_multishot_max_seconds <= 10 {
                                        c.mode_a_multishot_max_seconds = 24;
                                    }
                                }
                            });
                        })
                    };
                    let on_video_fallbacks = {
                        let draft = draft_form.clone();
                        let cfg = cfg.clone();
                        Callback::from(move |next: Vec<String>| {
                            update_form(&draft, &cfg, |c| c.mode_a_video_fallback_models = next);
                        })
                    };
                    let warnings = collect_model_warnings(&cfg, models_data.as_ref());
                    html! {
                        <div class="stack">
                            <div class="columns-2">
                                <Field label="LLM chính (Mode A)">
                                    <ModelPicker
                                        kind={ModelKind::Llm}
                                        value={cfg.mode_a_llm_model.clone()}
                                        models={models_data.clone()}
                                        resolution={cfg.mode_a_video_resolution.clone()}
                                        duration={cfg.mode_a_video_duration}
                                        onchange={on_llm_model}
                                    />
                                </Field>
                                <Field label="LLM fallback (theo thứ tự)">
                                    <FallbackEditor
                                        kind={ModelKind::Llm}
                                        primary={cfg.mode_a_llm_model.clone()}
                                        items={cfg.mode_a_llm_fallback_models.clone()}
                                        models={models_data.clone()}
                                        resolution={cfg.mode_a_video_resolution.clone()}
                                        duration={cfg.mode_a_video_duration}
                                        onchange={on_llm_fallbacks}
                                    />
                                </Field>
                            </div>
                            <div class="columns-2">
                                <Field label="Ảnh chính">
                                    <ModelPicker
                                        kind={ModelKind::Image}
                                        value={cfg.mode_a_image_model.clone()}
                                        models={models_data.clone()}
                                        resolution={cfg.mode_a_video_resolution.clone()}
                                        duration={cfg.mode_a_video_duration}
                                        onchange={on_image_model}
                                    />
                                </Field>
                                <Field label="Ảnh fallback (theo thứ tự)">
                                    <FallbackEditor
                                        kind={ModelKind::Image}
                                        primary={cfg.mode_a_image_model.clone()}
                                        items={cfg.mode_a_image_fallback_models.clone()}
                                        models={models_data.clone()}
                                        resolution={cfg.mode_a_video_resolution.clone()}
                                        duration={cfg.mode_a_video_duration}
                                        onchange={on_image_fallbacks}
                                    />
                                </Field>
                            </div>
                            <div class="columns-2">
                                <Field label="Video chính">
                                    <ModelPicker
                                        kind={ModelKind::Video}
                                        value={cfg.mode_a_video_model.clone()}
                                        models={models_data.clone()}
                                        resolution={cfg.mode_a_video_resolution.clone()}
                                        duration={cfg.mode_a_video_duration}
                                        onchange={on_video_model}
                                    />
                                </Field>
                                <Field label="Video fallback (theo thứ tự)">
                                    <FallbackEditor
                                        kind={ModelKind::Video}
                                        primary={cfg.mode_a_video_model.clone()}
                                        items={cfg.mode_a_video_fallback_models.clone()}
                                        models={models_data.clone()}
                                        resolution={cfg.mode_a_video_resolution.clone()}
                                        duration={cfg.mode_a_video_duration}
                                        onchange={on_video_fallbacks}
                                    />
                                </Field>
                            </div>
                            <div class="columns-2">
                                <Field label="Độ phân giải video Mode A">
                                    <select value={cfg.mode_a_video_resolution.clone()} onchange={on_resolution}>
                                        <option value="360p" selected={cfg.mode_a_video_resolution == "360p"}>
                                            { "360p · 1 credit/giây" }
                                        </option>
                                        <option value="720p" selected={cfg.mode_a_video_resolution != "360p"}>
                                            { "720p · 3 credits/giây" }
                                        </option>
                                    </select>
                                </Field>
                                <div class="stack" style="gap: 4px;">
                                    { if warnings.is_empty() {
                                        html! { <span class="muted" style="font-size: 12px;">{ "Tất cả model đang chọn đều alive." }</span> }
                                    } else {
                                        html! {
                                            <span class="notice" style="color: var(--warn, #d97706); font-size: 12px;">
                                                { format!("Cảnh báo (vẫn lưu được): {}", warnings.join("; ")) }
                                            </span>
                                        }
                                    }}
                                </div>
                            </div>
                        </div>
                    }
                } else {
                    html! {}
                }}
            </Panel>

            { if let Some(events) = data.map(|d| d.fallback_events.clone()).filter(|e| !e.is_empty()) {
                html! {
                    <Panel class_name="block" aria_label="Fallback đã dùng">
                        <PanelHead eyebrow="Hot swap" title={html! { "Model dự phòng đã dùng gần đây" }} level={3} />
                        <ul class="queue-list">
                            { for events.iter().map(|ev| html! { <li>{ ev.clone() }</li> }) }
                        </ul>
                    </Panel>
                }
            } else {
                html! {}
            }}

            <YouTubeOAuthControl compact={false} on_reauthed={settings.refresh.clone()} />

            <div class="columns-2">
                <Panel class_name="block" aria_label="Tài khoản Google Flow (Mode A)">
                    <PanelHead
                        eyebrow="Mode A · Google Flow Registry"
                        title={html! { format!("Tài khoản Flow ({})", flow_acc.and_then(|f| f.total).unwrap_or(0)) }}
                        level={3}
                    />
                    { if let Some(accounts) = flow_acc
                        .and_then(|f| f.accounts.as_deref())
                        .filter(|a| !a.is_empty())
                    {
                        let active_str = value_key_str(flow_acc.and_then(|f| f.active_account.as_ref()));
                        html! {
                            <div class="stack">
                                <div class="row wrap">
                                    <StateBadge tone={Tone::Ok}>
                                        { format!("Account đang active: #{active_str}") }
                                    </StateBadge>
                                    <span class="muted" style="font-size: 12px;">
                                        { "Đọc trực tiếp từ data/flow-accounts.json" }
                                    </span>
                                </div>
                                <ul class="queue-list" style="max-height: 220px; overflow-y: auto;">
                                    { for accounts.iter().map(|acc| {
                                        let idx_str = value_key_str(Some(&acc.index));
                                        let is_active = idx_str == active_str;
                                        let badge_label = if is_active {
                                            "active"
                                        } else {
                                            acc.status.as_deref().unwrap_or("ready")
                                        };
                                        html! {
                                            <li key={idx_str.clone()}>
                                                <span>
                                                    <strong>{ format!("#{idx_str}") }</strong>
                                                    { format!(" · {}", acc.label) }
                                                </span>
                                                <StateBadge tone={if is_active { Tone::Ok } else { Tone::Idle }}>
                                                    { badge_label }
                                                </StateBadge>
                                            </li>
                                        }
                                    })}
                                </ul>
                            </div>
                        }
                    } else {
                        html! {
                            <EmptyState
                                title="Chưa có flow-accounts.json"
                                reason={Some("Không tìm thấy danh sách tài khoản Google Flow.".to_string())}
                            />
                        }
                    }}
                </Panel>

                <Panel class_name="block" aria_label="Kill Switch & Provider">
                    <PanelHead
                        eyebrow="An toàn & Kết nối"
                        title={html! { "Kill Switch · Providers" }}
                        level={3}
                    />
                    <div class="verdict" style="margin-bottom: 12px;">
                        <div class="row wrap" style="justify-content: space-between;">
                            <div>
                                <strong>{ "Global Kill Switch" }</strong>
                                <p class="muted" style="margin: 2px 0 0; font-size: 12px;">
                                    { if kill_active {
                                        "ĐANG DỪNG — mọi worker sẽ ngừng ở ranh giới job kế tiếp."
                                    } else {
                                        "Đang mở — hệ thống chạy tự động bình thường."
                                    }}
                                </p>
                            </div>
                            <button
                                type="button"
                                class={if kill_active { "button primary" } else { "button danger" }}
                                disabled={*toggling_kill}
                                onclick={on_toggle_kill}
                            >
                                { if kill_active { "Mở lại hệ thống" } else { "Dừng khẩn cấp" } }
                            </button>
                        </div>
                    </div>

                    { if !providers_sorted.is_empty() {
                        html! {
                            <ul class="provider-list">
                                { for providers_sorted.iter().map(|(name, state)| {
                                    let configured = state.configured.unwrap_or(false);
                                    html! {
                                        <li key={(*name).clone()}>
                                            <span>{ *name }</span>
                                            <StateBadge tone={if configured { Tone::Ok } else { Tone::Warn }}>
                                                { if configured { "đã cấu hình" } else { "chưa cấu hình" } }
                                            </StateBadge>
                                            <small class="muted">{ format_provider_summary(state) }</small>
                                        </li>
                                    }
                                })}
                            </ul>
                        }
                    } else {
                        html! {}
                    }}
                </Panel>
            </div>

            <Panel class_name="block" aria_label="Hệ thống">
                <PanelHead eyebrow="System" title={html! { "Đường dẫn & Database" }} level={3} />
                { if let Some(d) = data {
                    html! {
                        <KeyValue
                            items={vec![
                                KvItem {
                                    label: "Database".to_string(),
                                    value: html! { <code>{ &d.system.database_path }</code> },
                                },
                                KvItem {
                                    label: "Output root".to_string(),
                                    value: html! { <code>{ &d.system.output_root }</code> },
                                },
                                KvItem {
                                    label: "Cập nhật".to_string(),
                                    value: html! { { stamp(Some(d.generated_at.as_str())) } },
                                },
                            ]}
                        />
                    }
                } else {
                    html! {}
                }}
            </Panel>
        </>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clamps_duration_to_max_ten_seconds_and_normalizes_bounds() {
        let flow_cfg = EditableSettingsConfig {
            project_id: "p1".to_string(),
            default_production_mode: "flow".to_string(),
            mode_b_gpu: true,
            mode_a_video_model: "Omni Flash 1.2".to_string(),
            mode_a_image_model: "flow-image".to_string(),
            mode_a_video_duration: 15,
            mode_a_shot_mode: "ONE_SHOT".to_string(),
            mode_a_multishot_max_seconds: 24,
            mode_a_multishot_max_scenes: 6,
            bgm_volume: 1.5,
            daily_publish_enabled: true,
            publish_hour_vn: 29,
            production_cron_local: "0 6 * * *".to_string(),
            min_ctr_pct: 0.2,
            min_avg_view_pct: 99.0,
            mode_a_llm_model: "muse-spark".to_string(),
            mode_a_llm_fallback_models: vec![
                "gpt-4o-mini".to_string(),
                " ".to_string(),
                "muse-spark".to_string(),
                "gpt-4o-mini".to_string(),
            ],
            mode_a_image_fallback_models: vec!["muse-image-2.0".to_string()],
            mode_a_video_fallback_models: Vec::new(),
            mode_a_video_resolution: "1080p".to_string(),
            production_schedules: None,
        };
        let norm = normalize_settings_for_save(&flow_cfg);
        assert_eq!(norm.mode_a_video_duration, 10);
        assert_eq!(norm.mode_a_shot_mode, "oneshot");
        assert_eq!(norm.mode_a_multishot_max_seconds, 10);
        assert_eq!(norm.mode_a_multishot_max_scenes, 4);
        assert_eq!(clamp_video_duration_for_model(2, "flow-video"), 3);
        assert_eq!(clamp_multishot_max_seconds_for_model(2, "flow-video"), 3);

        let muse_cfg = EditableSettingsConfig {
            mode_a_video_model: "muse-video-2.0".to_string(),
            mode_a_multishot_max_seconds: 45,
            mode_a_multishot_max_scenes: 9,
            ..flow_cfg
        };
        let muse_norm = normalize_settings_for_save(&muse_cfg);
        assert_eq!(muse_norm.mode_a_multishot_max_seconds, 30);
        assert_eq!(muse_norm.mode_a_multishot_max_scenes, 6);
        assert_eq!(clamp_video_duration_for_model(2, "muse-video-2.0"), 4);
        assert_eq!(clamp_multishot_max_seconds_for_model(2, "muse-video-2.0"), 8);
        assert_eq!(normalize_shot_mode("anything"), "multishot");
        assert_eq!(norm.bgm_volume, 0.8);
        assert_eq!(norm.publish_hour_vn, 23);
        assert_eq!(norm.min_ctr_pct, 1.0);
        assert_eq!(norm.min_avg_view_pct, 90.0);
        assert_eq!(
            norm.mode_a_llm_fallback_models,
            vec!["gpt-4o-mini".to_string()]
        );
        assert_eq!(norm.mode_a_video_resolution, "720p");
        assert_eq!(
            normalize_fallback_list(
                "flow-image",
                &[
                    " muse-image-2.0 ".to_string(),
                    "flow-image".to_string(),
                    "MUSE-IMAGE-2.0".to_string(),
                    "muse-image".to_string(),
                ],
            ),
            vec!["muse-image-2.0".to_string(), "muse-image".to_string()]
        );
    }

    #[test]
    fn formats_provider_summary_with_audio_preset() {
        let audio = ProviderState {
            configured: Some(true),
            mode: Some("voice_studio".to_string()),
            voice: Some("mrkane".to_string()),
            model: Some("omnivoice".to_string()),
            language: Some("en".to_string()),
            speed: Some(0.88),
            num_step: Some(32),
            guidance_scale: Some(2.0),
            warning: None,
        };
        assert_eq!(
            format_provider_summary(&audio),
            "voice_studio · mrkane · omnivoice · en · speed=0.88 · step=32 · gs=2"
        );

        let llm = ProviderState {
            configured: Some(true),
            mode: Some("router".to_string()),
            ..Default::default()
        };
        assert_eq!(format_provider_summary(&llm), "router");
    }

    #[test]
    fn formats_flow_account_index_values() {
        assert_eq!(value_key_str(Some(&json!(7))), "7");
        assert_eq!(value_key_str(Some(&json!("acc-2"))), "acc-2");
        assert_eq!(value_key_str(None), "—");
    }

    fn base_cfg() -> EditableSettingsConfig {
        EditableSettingsConfig {
            project_id: "p1".to_string(),
            default_production_mode: "flow".to_string(),
            mode_b_gpu: false,
            mode_a_video_model: "flow-video".to_string(),
            mode_a_image_model: "flow-image".to_string(),
            mode_a_video_duration: 8,
            mode_a_shot_mode: "multishot".to_string(),
            mode_a_multishot_max_seconds: 10,
            mode_a_multishot_max_scenes: 4,
            bgm_volume: 0.2,
            daily_publish_enabled: true,
            publish_hour_vn: 17,
            production_cron_local: "15 6 * * *".to_string(),
            min_ctr_pct: 4.0,
            min_avg_view_pct: 35.0,
            mode_a_llm_model: "muse-spark".to_string(),
            mode_a_llm_fallback_models: Vec::new(),
            mode_a_image_fallback_models: Vec::new(),
            mode_a_video_fallback_models: Vec::new(),
            mode_a_video_resolution: "720p".to_string(),
            production_schedules: None,
        }
    }

    #[test]
    fn validates_daily_cron_format_and_ranges() {
        assert!(validate_cron_local("0 9 * * *").is_ok());
        assert!(validate_cron_local("59 23 * * *").is_ok());
        assert!(validate_cron_local("05 00 * * *").is_ok());
        assert!(validate_cron_local("0 9 * * * ").is_ok());

        assert!(validate_cron_local("").is_err());
        assert!(validate_cron_local("0 9 * *").is_err());
        assert!(validate_cron_local("0 9 * * * *").is_err());
        assert!(validate_cron_local("60 9 * * *").is_err());
        assert!(validate_cron_local("0 24 * * *").is_err());
        assert!(validate_cron_local("* 9 * * *").is_err());
        assert!(validate_cron_local("0 9 1 * *").is_err());
        assert!(validate_cron_local("0 9 * * 1").is_err());
        assert!(validate_cron_local("a 9 * * *").is_err());
    }

    #[test]
    fn maps_legacy_settings_and_scheduler_data_without_hardcoded_schedules() {
        let cfg = base_cfg();
        let derived = effective_schedules(&cfg, None);
        assert!(derived.flow.enabled);
        assert_eq!(derived.flow.cron_local, "15 6 * * *");
        assert!(!derived.code.enabled);
        assert_eq!(derived.code.cron_local, "");
        assert!(!derived.gemini.enabled);
        assert_eq!(derived.gemini.cron_local, "");

        let top = ProductionSchedules {
            flow: ProductionScheduleEntry {
                enabled: false,
                cron_local: "0 7 * * *".to_string(),
            },
            code: ProductionScheduleEntry {
                enabled: true,
                cron_local: "30 10 * * *".to_string(),
            },
            gemini: ProductionScheduleEntry {
                enabled: false,
                cron_local: "0 12 * * *".to_string(),
            },
        };
        let from_top = effective_schedules(&cfg, Some(&top));
        assert_eq!(from_top.flow.cron_local, "0 7 * * *");
        assert!(from_top.code.enabled);
        assert_eq!(from_top.gemini.cron_local, "0 12 * * *");

        let embedded = ProductionSchedules {
            flow: ProductionScheduleEntry {
                enabled: true,
                cron_local: " 1 2 * * * ".to_string(),
            },
            ..top.clone()
        };
        let cfg_with_embedded = EditableSettingsConfig {
            production_schedules: Some(embedded),
            ..cfg.clone()
        };
        let from_cfg = effective_schedules(&cfg_with_embedded, Some(&top));
        assert_eq!(from_cfg.flow.cron_local, " 1 2 * * * ");
        let normalized = normalize_production_schedules(&from_cfg);
        assert_eq!(normalized.flow.cron_local, "1 2 * * *");
        assert_eq!(normalized.code.cron_local, "30 10 * * *");

        let mut invalid = normalized.clone();
        invalid.gemini.cron_local = "99 9 * * *".to_string();
        let (mode, err) = validate_production_schedules(&invalid).expect("gemini invalid");
        assert_eq!(mode, ScheduleMode::Gemini);
        assert!(err.contains("phút") || err.contains("Phút"));
        assert!(validate_production_schedules(&normalized).is_none());

        let only_flow = ProductionSchedules {
            flow: ProductionScheduleEntry {
                enabled: true,
                cron_local: "0 9 * * *".to_string(),
            },
            code: ProductionScheduleEntry::default(),
            gemini: ProductionScheduleEntry::default(),
        };
        assert!(validate_production_schedules(&only_flow).is_none());
        let mut bad_enabled = only_flow.clone();
        bad_enabled.code.enabled = true;
        assert_eq!(
            validate_production_schedules(&bad_enabled).map(|(m, _)| m),
            Some(ScheduleMode::Code)
        );
    }

    #[test]
    fn serializes_production_schedules_in_put_body_only_when_present() {
        let without = base_cfg();
        let body = serde_json::to_value(&without).expect("serialize legacy config");
        assert!(body.get("production_schedules").is_none());

        let with = EditableSettingsConfig {
            production_schedules: Some(ProductionSchedules {
                flow: ProductionScheduleEntry {
                    enabled: true,
                    cron_local: "0 9 * * *".to_string(),
                },
                ..Default::default()
            }),
            ..base_cfg()
        };
        let body = serde_json::to_value(&with).expect("serialize config");
        assert_eq!(body["production_schedules"]["flow"]["cron_local"], "0 9 * * *");
        assert_eq!(body["production_schedules"]["gemini"]["enabled"], false);
    }
}
