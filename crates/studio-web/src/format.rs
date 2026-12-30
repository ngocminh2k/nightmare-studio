//! Presentation helpers. No thresholds live here — only labels and tones (UI spec U-6/U-9).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warn,
    Bad,
    Idle,
}

impl Tone {
    pub fn class_name(self) -> &'static str {
        match self {
            Tone::Ok => "ok",
            Tone::Warn => "warn",
            Tone::Bad => "bad",
            Tone::Idle => "idle",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Tone::Ok => "✓",
            Tone::Warn => "▲",
            Tone::Bad => "✕",
            Tone::Idle => "•",
        }
    }
}

pub fn label_for(value: Option<&str>) -> String {
    let Some(raw) = value.filter(|s| !s.is_empty()) else {
        return "chưa có".to_string();
    };
    match raw {
        "discovered" => "Mới phát hiện".to_string(),
        "selected" => "Đã chọn nguồn".to_string(),
        "rewritten" => "Đã viết lại".to_string(),
        "awaiting_script_review" => "Chờ duyệt kịch bản".to_string(),
        "script_approved" => "Kịch bản đã duyệt".to_string(),
        "storyboarded" => "Đã dựng storyboard".to_string(),
        "awaiting_asset_review" => "Chờ duyệt storyboard".to_string(),
        "assets_approved" => "Storyboard đã duyệt".to_string(),
        "assets_ready" => "Đủ ảnh scene".to_string(),
        "audio_ready" => "Đủ giọng đọc".to_string(),
        "video_ready" => "Đủ clip video".to_string(),
        "awaiting_final_review" => "Chờ duyệt bản cuối".to_string(),
        "final_approved" => "Bản cuối đã duyệt".to_string(),
        "published" => "Đã đăng".to_string(),
        "completed" => "Hoàn tất".to_string(),
        "failed" => "Lỗi".to_string(),
        "queued" => "Trong hàng đợi".to_string(),
        "running" => "Đang chạy".to_string(),
        "cancelled" => "Đã huỷ".to_string(),
        "pending" => "Chờ xử lý".to_string(),
        "submitted" => "Đã nộp".to_string(),
        "approved" => "Đã duyệt".to_string(),
        "changes_requested" => "Yêu cầu sửa".to_string(),
        "blocked" => "Bị chặn".to_string(),
        "generated" => "Đã tạo".to_string(),
        "never_generated" => "Chưa tạo".to_string(),
        "regenerated" => "Tạo lại".to_string(),
        "pass" => "Đạt".to_string(),
        "fail" => "Không đạt".to_string(),
        other => other.replace('_', " "),
    }
}

pub fn label_for_job(kind: Option<&str>) -> String {
    let Some(raw) = kind.filter(|s| !s.is_empty()) else {
        return "không rõ job".to_string();
    };
    match raw {
        "rewrite" => "Viết lời".to_string(),
        "storyboard" => "Chia scene".to_string(),
        "assets" => "Chuẩn bị asset".to_string(),
        "audio" => "Giọng đọc".to_string(),
        "video" => "Render video".to_string(),
        "assemble" => "Dựng master".to_string(),
        "publish" => "Ghi nhận đăng".to_string(),
        other => other.replace('_', " "),
    }
}

pub fn tone_for_status(status: Option<&str>) -> Tone {
    let Some(s) = status.filter(|s| !s.is_empty()) else {
        return Tone::Idle;
    };
    if matches!(s, "failed" | "fail" | "cancelled") {
        return Tone::Bad;
    }
    if s.starts_with("awaiting_") || matches!(s, "running" | "queued") {
        return Tone::Warn;
    }
    if matches!(
        s,
        "published" | "final_approved" | "completed" | "approved" | "pass" | "ready"
    ) {
        return Tone::Ok;
    }
    Tone::Idle
}

pub fn tone_for_level(level: Option<&str>) -> Tone {
    let Some(l) = level.filter(|s| !s.is_empty()) else {
        return Tone::Idle;
    };
    if matches!(l, "error" | "critical" | "failed") {
        return Tone::Bad;
    }
    if matches!(l, "warning" | "warn") {
        return Tone::Warn;
    }
    Tone::Idle
}

pub fn progress_of(value: Option<f64>) -> f64 {
    match value {
        Some(v) if !v.is_nan() => v.clamp(0.0, 100.0),
        _ => 0.0,
    }
}

pub fn format_compact_number(value: Option<u64>) -> String {
    let Some(v) = value.filter(|&n| n > 0) else {
        return "—".to_string();
    };
    if v >= 1_000_000_000 {
        format!("{:.2}B", v as f64 / 1_000_000_000.0)
    } else if v >= 1_000_000 {
        format!("{:.2}M", v as f64 / 1_000_000.0)
    } else if v >= 1_000 {
        format!("{:.1}K", v as f64 / 1_000.0)
    } else {
        v.to_string()
    }
}

/// Format an integer using Vietnamese thousands separator (`.` e.g. `1.234`).
pub fn format_vn_int(value: usize) -> String {
    let s = value.to_string();
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push('.');
        }
        out.push(ch);
    }
    out
}

#[cfg(target_arch = "wasm32")]
fn js_date_from_iso(value: &str) -> Option<js_sys::Date> {
    let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_str(value));
    if date.get_time().is_nan() {
        None
    } else {
        Some(date)
    }
}

#[cfg(target_arch = "wasm32")]
fn date_locale_options(pairs: &[(&str, &str)]) -> js_sys::Object {
    let obj = js_sys::Object::new();
    for (k, v) in pairs {
        let _ = js_sys::Reflect::set(
            &obj,
            &wasm_bindgen::JsValue::from_str(k),
            &wasm_bindgen::JsValue::from_str(v),
        );
    }
    obj
}

#[cfg(target_arch = "wasm32")]
pub fn stamp(value: Option<&str>) -> String {
    let Some(raw) = value.filter(|s| !s.is_empty()) else {
        return "chưa ghi nhận".to_string();
    };
    let Some(date) = js_date_from_iso(raw) else {
        return raw.to_string();
    };
    let opts = date_locale_options(&[("dateStyle", "short"), ("timeStyle", "medium")]);
    date.to_locale_string("vi-VN", &opts)
        .as_string()
        .unwrap_or_else(|| raw.to_string())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn stamp(value: Option<&str>) -> String {
    match value.filter(|s| !s.is_empty()) {
        Some(raw) => raw.to_string(),
        None => "chưa ghi nhận".to_string(),
    }
}

#[cfg(target_arch = "wasm32")]
pub fn short_stamp(value: Option<&str>) -> String {
    let Some(raw) = value.filter(|s| !s.is_empty()) else {
        return "--:--".to_string();
    };
    let Some(date) = js_date_from_iso(raw) else {
        return "--:--".to_string();
    };
    let opts = date_locale_options(&[
        ("hour", "2-digit"),
        ("minute", "2-digit"),
        ("second", "2-digit"),
    ]);
    date.to_locale_time_string("vi-VN")
        .as_string()
        .filter(|s| !s.is_empty())
        .or_else(|| date.to_locale_string("vi-VN", &opts).as_string())
        .unwrap_or_else(|| "--:--".to_string())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn short_stamp(value: Option<&str>) -> String {
    let Some(raw) = value.filter(|s| !s.is_empty()) else {
        return "--:--".to_string();
    };
    if let Some(t_pos) = raw.find('T') {
        let rest = &raw[t_pos + 1..];
        if rest.len() >= 8 {
            return rest[..8].to_string();
        }
    }
    "--:--".to_string()
}

#[cfg(target_arch = "wasm32")]
pub fn clock_delay(iso: Option<&str>) -> String {
    let Some(raw) = iso.filter(|s| !s.is_empty()) else {
        return "chưa".to_string();
    };
    let Some(date) = js_date_from_iso(raw) else {
        return "chưa".to_string();
    };
    let diff_ms = js_sys::Date::now() - date.get_time();
    let secs = (diff_ms / 1000.0).round().max(0.0) as u64;
    format!("{secs}s trước")
}

#[cfg(not(target_arch = "wasm32"))]
pub fn clock_delay(iso: Option<&str>) -> String {
    match iso.filter(|s| !s.is_empty()) {
        Some(_) => "0s trước".to_string(),
        None => "chưa".to_string(),
    }
}

#[cfg(target_arch = "wasm32")]
pub fn format_vn_schedule(iso: Option<&str>) -> String {
    let Some(raw) = iso.filter(|s| !s.is_empty()) else {
        return "—".to_string();
    };
    let Some(date) = js_date_from_iso(raw) else {
        return raw.to_string();
    };
    let opts = date_locale_options(&[
        ("timeZone", "Asia/Ho_Chi_Minh"),
        ("hour", "2-digit"),
        ("minute", "2-digit"),
        ("day", "2-digit"),
        ("month", "2-digit"),
        ("year", "numeric"),
    ]);
    date.to_locale_string("vi-VN", &opts)
        .as_string()
        .unwrap_or_else(|| raw.to_string())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn format_vn_schedule(iso: Option<&str>) -> String {
    match iso.filter(|s| !s.is_empty()) {
        Some(raw) => raw.to_string(),
        None => "—".to_string(),
    }
}

/// Parse `flow_quota_wait:<kind>:<until_epoch_secs>` into `(Vietnamese kind label, until)`.
pub fn quota_wait_parts(raw: &str) -> Option<(&'static str, i64)> {
    let rest = raw.trim().strip_prefix("flow_quota_wait:")?;
    let mut parts = rest.split(':');
    let kind_raw = parts.next()?;
    let until_raw = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let kind = match kind_raw {
        "image" => "ảnh",
        "video" => "video",
        _ => return None,
    };
    let until = until_raw.trim().parse::<i64>().ok()?;
    if until <= 0 {
        return None;
    }
    Some((kind, until))
}

pub fn is_quota_wait_reason(raw: &str) -> bool {
    quota_wait_parts(raw).is_some()
}

/// Friendly label for `flow_quota_wait:*` blocked reasons; other reasons pass through.
pub fn format_blocked_reason(raw: &str) -> String {
    let Some((kind, until)) = quota_wait_parts(raw) else {
        return raw.to_string();
    };
    let when = format_epoch_local_hhmm_ddmm(until);
    format!("Đang chờ quota Google Flow ({kind}) — tự chạy lại lúc {when}")
}

#[cfg(target_arch = "wasm32")]
fn format_epoch_local_hhmm_ddmm(until_secs: i64) -> String {
    let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(
        (until_secs as f64) * 1000.0,
    ));
    format!(
        "{:02}:{:02} {:02}/{:02}",
        date.get_hours(),
        date.get_minutes(),
        date.get_date(),
        date.get_month() + 1
    )
}

#[cfg(not(target_arch = "wasm32"))]
fn format_epoch_local_hhmm_ddmm(until_secs: i64) -> String {
    // Deterministic UTC fallback for native unit tests.
    let days = until_secs.div_euclid(86_400);
    let secs = until_secs.rem_euclid(86_400);
    let hh = secs / 3600;
    let mm = (secs % 3600) / 60;
    let (_, month, day) = civil_from_days(days);
    format!("{hh:02}:{mm:02} {day:02}/{month:02}")
}

#[cfg(not(target_arch = "wasm32"))]
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_status_and_job_labels() {
        assert_eq!(label_for(None), "chưa có");
        assert_eq!(
            label_for(Some("awaiting_final_review")),
            "Chờ duyệt bản cuối"
        );
        assert_eq!(label_for(Some("custom_stage")), "custom stage");
        assert_eq!(label_for_job(Some("audio")), "Giọng đọc");
        assert_eq!(label_for_job(None), "không rõ job");
        assert_eq!(label_for_job(Some("sync_audio")), "sync audio");
    }

    #[test]
    fn maps_tones() {
        assert_eq!(tone_for_status(Some("failed")), Tone::Bad);
        assert_eq!(tone_for_status(Some("awaiting_script_review")), Tone::Warn);
        assert_eq!(tone_for_status(Some("running")), Tone::Warn);
        assert_eq!(tone_for_status(Some("published")), Tone::Ok);
        assert_eq!(tone_for_status(Some("draft")), Tone::Idle);
        assert_eq!(tone_for_level(Some("error")), Tone::Bad);
        assert_eq!(tone_for_level(Some("warning")), Tone::Warn);
        assert_eq!(tone_for_level(Some("info")), Tone::Idle);
    }

    #[test]
    fn formats_numbers_and_progress() {
        assert_eq!(format_compact_number(None), "—");
        assert_eq!(format_compact_number(Some(0)), "—");
        assert_eq!(format_compact_number(Some(950)), "950");
        assert_eq!(format_compact_number(Some(1_500)), "1.5K");
        assert_eq!(format_compact_number(Some(2_340_000)), "2.34M");
        assert_eq!(format_compact_number(Some(1_250_000_000)), "1.25B");
        assert_eq!(format_vn_int(0), "0");
        assert_eq!(format_vn_int(1234567), "1.234.567");
        assert_eq!(progress_of(Some(140.0)), 100.0);
        assert_eq!(progress_of(Some(-5.0)), 0.0);
        assert_eq!(progress_of(Some(f64::NAN)), 0.0);
        assert_eq!(progress_of(None), 0.0);
    }
}
