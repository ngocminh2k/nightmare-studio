//! Helpers cho panel LLM Trace của Mode C (D-134). Ba cột payload trong
//! `llm_call_traces` là **chuỗi JSON** như API trả về; secret đã được mask ở
//! server nên hiển thị thẳng.

use serde_json::Value;

use crate::types::LlmCallTrace;

pub fn label_for_trace_step(step: Option<&str>) -> String {
    let Some(raw) = step.filter(|s| !s.is_empty()) else {
        return "chưa rõ bước".to_string();
    };
    match raw {
        "extract_beats" => "Trích beats".to_string(),
        "write_script" => "Viết lời".to_string(),
        "build_storyboard" => "Chia scene".to_string(),
        "direct_acting" => "Đạo diễn diễn xuất".to_string(),
        "make_art_set" => "Tạo bộ ảnh".to_string(),
        "make_scene_specs" => "Đặc tả scene".to_string(),
        "render_clips" => "Render clip".to_string(),
        "assemble" => "Dựng master".to_string(),
        other => other.replace('_', " "),
    }
}

pub fn label_for_modality(modality: Option<&str>) -> String {
    let Some(raw) = modality.filter(|s| !s.is_empty()) else {
        return "chưa rõ".to_string();
    };
    match raw {
        "text" => "Chữ".to_string(),
        "image" => "Ảnh".to_string(),
        other => other.to_string(),
    }
}

/// Dưới 1s giữ đơn vị ms, từ 1s trở lên đổi sang giây — một quy tắc cho mọi dòng.
pub fn format_duration(ms: Option<f64>) -> String {
    match ms {
        Some(v) if v.is_finite() => {
            if v < 1000.0 {
                format!("{} ms", v.round() as i64)
            } else {
                format!("{:.2} s", v / 1000.0)
            }
        }
        _ => "—".to_string(),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TracePayload {
    pub ok: bool,
    pub value: Option<Value>,
    pub text: String,
}

/// Parse một cột payload. JSON hỏng hoặc rỗng ⇒ trả về text thô, không ném lỗi.
pub fn parse_trace_payload(raw: Option<&str>) -> TracePayload {
    let Some(source) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return TracePayload {
            ok: false,
            value: None,
            text: String::new(),
        };
    };
    match serde_json::from_str::<Value>(source) {
        Ok(value) => {
            // Payload là chuỗi JSON thuần (ví dụ nội dung prompt) ⇒ in thẳng, không bọc dấu nháy.
            let text = match &value {
                Value::String(s) => s.clone(),
                other => serde_json::to_string_pretty(other).unwrap_or_else(|_| source.to_string()),
            };
            TracePayload {
                ok: true,
                value: Some(value),
                text,
            }
        }
        Err(_) => TracePayload {
            ok: false,
            value: None,
            text: source.to_string(),
        },
    }
}

pub fn trace_failed(trace: &LlmCallTrace) -> bool {
    !trace.error.trim().is_empty()
}

pub fn trace_status_label(trace: &LlmCallTrace) -> &'static str {
    if trace_failed(trace) {
        "lỗi"
    } else {
        "thành công"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_trace(error: &str) -> LlmCallTrace {
        LlmCallTrace {
            id: "t-1".to_string(),
            episode_id: "e-1".to_string(),
            project_id: "p-1".to_string(),
            step: "write_script".to_string(),
            provider: "gemini".to_string(),
            model: "gemini-3.8-flash".to_string(),
            modality: "text".to_string(),
            error: error.to_string(),
            created_at: "2026-12-17T00:00:00Z".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn parses_json_and_plain_strings() {
        let parsed = parse_trace_payload(Some(r#"{"systemInstruction":"bạn là biên tập viên"}"#));
        assert!(parsed.ok);
        assert!(parsed.text.contains("systemInstruction"));

        let unwrapped = parse_trace_payload(Some(r#""nội dung prompt thô""#));
        assert!(unwrapped.ok);
        assert_eq!(unwrapped.text, "nội dung prompt thô");

        let pretty = parse_trace_payload(Some(r#"{"a":1}"#));
        assert_eq!(pretty.text, "{\n  \"a\": 1\n}");
    }

    #[test]
    fn handles_invalid_and_empty_payloads() {
        let bad = parse_trace_payload(Some("{ không phải JSON"));
        assert!(!bad.ok);
        assert!(bad.value.is_none());
        assert_eq!(bad.text, "{ không phải JSON");

        for empty in [None, Some(""), Some("   ")] {
            assert_eq!(
                parse_trace_payload(empty),
                TracePayload {
                    ok: false,
                    value: None,
                    text: String::new(),
                }
            );
        }
    }

    #[test]
    fn formats_duration_and_labels() {
        assert_eq!(format_duration(Some(1234.0)), "1.23 s");
        assert_eq!(format_duration(Some(999.0)), "999 ms");
        assert_eq!(format_duration(Some(1000.0)), "1.00 s");
        assert_eq!(format_duration(Some(0.0)), "0 ms");
        assert_eq!(format_duration(None), "—");
        assert_eq!(format_duration(Some(f64::NAN)), "—");

        assert_eq!(label_for_trace_step(Some("write_script")), "Viết lời");
        assert_eq!(label_for_trace_step(Some("make_art_set")), "Tạo bộ ảnh");
        assert_eq!(
            label_for_trace_step(Some("step_bi_khong_biet")),
            "step bi khong biet"
        );
        assert_eq!(label_for_trace_step(Some("")), "chưa rõ bước");
        assert_eq!(label_for_modality(Some("text")), "Chữ");
        assert_eq!(label_for_modality(Some("image")), "Ảnh");
        assert_eq!(label_for_modality(Some("video")), "video");

        assert!(!trace_failed(&sample_trace("")));
        assert_eq!(trace_status_label(&sample_trace("")), "thành công");
        assert!(trace_failed(&sample_trace("429 quota exceeded")));
        assert_eq!(
            trace_status_label(&sample_trace("429 quota exceeded")),
            "lỗi"
        );
    }
}
