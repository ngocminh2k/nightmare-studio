/**
 * Mode C (code + LLM) — hợp đồng với `POST /api/episodes/mode-c` (app/main.py).
 *
 * Nút "Tạo video Mode C" ở Control gọi endpoint này: server tạo tập
 * (`production_mode="gemini"`) rồi chạy pipeline **nền**
 * rewrite → storyboard → assets → audio → video → assemble → quality gate.
 * Mode C dừng ở `awaiting_final_review`, không tự publish (D-140).
 */

/** Đường dẫn API (tương đối) — `apiPath()` thêm tiền tố `/api`. */
export const MODE_C_ENDPOINT = "episodes/mode-c";

/** Mode lưu trong DB/UI của Mode C (D-142: tên mode là `gemini`). */
export const MODE_C_PRODUCTION_MODE = "gemini";

export type ModeCStartInput = {
  title: string;
  sourceUrl: string;
  sourceText: string;
  approveAll: boolean;
};

/** Body đúng hợp đồng HTTP (snake_case như Pydantic model ở server). */
export type ModeCStartPayload = {
  title: string;
  source_url: string;
  source_text: string;
  approve_all: boolean;
};

export type ModeCStartedEpisode = {
  id: string;
  title: string;
  status: string;
};

/** Chuyển input của form sang body API; khoảng trắng thừa bị cắt. */
export function buildModeCPayload(input: ModeCStartInput): ModeCStartPayload {
  return {
    title: input.title.trim(),
    source_url: input.sourceUrl.trim(),
    source_text: input.sourceText.trim(),
    approve_all: input.approveAll,
  };
}

/**
 * Kiểm tra phía UI trước khi gọi API — trả về thông điệp lỗi, hoặc "" khi hợp lệ.
 *
 * `source_text` là **bắt buộc**: bước ① của Mode C nén nguồn thành beats rồi ②
 * viết lời tường thuật — không có nội dung gốc thì không có lời.
 */
export function validateModeCInput(input: ModeCStartInput): string {
  if (!input.title.trim()) return "Cần có tiêu đề tập.";
  if (!input.sourceText.trim()) return "Cần có nội dung truyện — Mode C viết lời tường thuật từ đây.";
  return "";
}

/** Câu thông báo sau khi bấm nút — nói rõ tập nào vừa chạy nền. */
export function describeModeCStart(episode: ModeCStartedEpisode): string {
  return `Đã bắt đầu Mode C: "${episode.title}" (${episode.id}) — pipeline đang chạy nền.`;
}
