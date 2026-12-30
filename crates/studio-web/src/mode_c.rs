//! Mode C (code + LLM) — hợp đồng với `POST /api/episodes/mode-c`.
//!
//! Nút "Tạo video Mode C" ở Control gọi endpoint này: server tạo tập
//! (`production_mode="gemini"`) rồi chạy pipeline **nền**
//! rewrite → storyboard → assets → audio → video → assemble → quality gate.
//! Với `approve_all=true` Mode C tự duyệt final → `final_approved` và chỉ publish khi auto-publish bật.

use serde::{Deserialize, Serialize};

/// Đường dẫn API (tương đối) — `api_path()` thêm tiền tố `/api`.
pub const MODE_C_ENDPOINT: &str = "episodes/mode-c";

/// Mode lưu trong DB/UI của Mode C (D-142: tên mode là `gemini`).
pub const MODE_C_PRODUCTION_MODE: &str = "gemini";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModeCStartInput {
    pub title: String,
    pub source_url: String,
    pub source_text: String,
    pub approve_all: bool,
}

/// Body đúng hợp đồng HTTP (snake_case như Pydantic/Axum model ở server).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeCStartPayload {
    pub title: String,
    pub source_url: String,
    pub source_text: String,
    pub approve_all: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeCStartedEpisode {
    pub id: String,
    pub title: String,
    pub status: String,
}

/// Chuyển input của form sang body API; khoảng trắng thừa bị cắt.
pub fn build_mode_c_payload(input: &ModeCStartInput) -> ModeCStartPayload {
    ModeCStartPayload {
        title: input.title.trim().to_string(),
        source_url: input.source_url.trim().to_string(),
        source_text: input.source_text.trim().to_string(),
        approve_all: input.approve_all,
    }
}

/// Kiểm tra phía UI trước khi gọi API — trả về thông điệp lỗi, hoặc `""` khi hợp lệ.
///
/// `source_text` là **bắt buộc**: bước ① của Mode C nén nguồn thành beats rồi ②
/// viết lời tường thuật — không có nội dung gốc thì không có lời.
pub fn validate_mode_c_input(input: &ModeCStartInput) -> &'static str {
    if input.title.trim().is_empty() {
        return "Cần có tiêu đề tập.";
    }
    if input.source_text.trim().is_empty() {
        return "Cần có nội dung truyện — Mode C viết lời tường thuật từ đây.";
    }
    ""
}

/// Câu thông báo sau khi bấm nút — nói rõ tập nào vừa chạy nền.
pub fn describe_mode_c_start(episode: &ModeCStartedEpisode) -> String {
    format!(
        "Đã bắt đầu Mode C: \"{}\" ({}) — pipeline đang chạy nền.",
        episode.title, episode.id
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_input() -> ModeCStartInput {
        ModeCStartInput {
            title: "I Found an Abandoned Tunnel In Rural Appalachia".to_string(),
            source_url: "https://www.reddit.com/r/nosleep/comments/abc/".to_string(),
            source_text: "The tunnel was there before the map was drawn.".to_string(),
            approve_all: true,
        }
    }

    #[test]
    fn keeps_endpoint_and_production_mode() {
        assert_eq!(MODE_C_ENDPOINT, "episodes/mode-c");
        assert_eq!(MODE_C_PRODUCTION_MODE, "gemini");
    }

    #[test]
    fn builds_trimmed_snake_case_payload() {
        let mut input = valid_input();
        input.title = "  Tunnel  ".to_string();
        input.source_url = " https://example.test/x ".to_string();
        let payload = build_mode_c_payload(&input);
        assert_eq!(
            payload,
            ModeCStartPayload {
                title: "Tunnel".to_string(),
                source_url: "https://example.test/x".to_string(),
                source_text: "The tunnel was there before the map was drawn.".to_string(),
                approve_all: true,
            }
        );
    }

    #[test]
    fn preserves_approve_all_false() {
        let mut input = valid_input();
        input.approve_all = false;
        assert!(!build_mode_c_payload(&input).approve_all);
    }

    #[test]
    fn validates_required_fields() {
        let mut missing_title = valid_input();
        missing_title.title = "   ".to_string();
        assert!(validate_mode_c_input(&missing_title).contains("tiêu đề"));

        let mut missing_text = valid_input();
        missing_text.source_text = "  ".to_string();
        assert!(validate_mode_c_input(&missing_text).contains("nội dung truyện"));

        assert_eq!(validate_mode_c_input(&valid_input()), "");
    }

    #[test]
    fn describes_started_episode() {
        let msg = describe_mode_c_start(&ModeCStartedEpisode {
            id: "ep-1".to_string(),
            title: "Tunnel".to_string(),
            status: "selected".to_string(),
        });
        assert!(msg.contains("Tunnel"));
        assert!(msg.contains("ep-1"));
        assert!(msg.contains("nền"));
    }
}
