/** Presentation helpers. No thresholds live here — only labels and tones (UI spec U-6/U-9). */

export type Tone = "ok" | "warn" | "bad" | "idle";

const statusLabels: Record<string, string> = {
  discovered: "Mới phát hiện",
  selected: "Đã chọn nguồn",
  rewritten: "Đã viết lại",
  awaiting_script_review: "Chờ duyệt kịch bản",
  script_approved: "Kịch bản đã duyệt",
  storyboarded: "Đã dựng storyboard",
  awaiting_asset_review: "Chờ duyệt storyboard",
  assets_approved: "Storyboard đã duyệt",
  assets_ready: "Đủ ảnh scene",
  audio_ready: "Đủ giọng đọc",
  video_ready: "Đủ clip video",
  awaiting_final_review: "Chờ duyệt bản cuối",
  final_approved: "Bản cuối đã duyệt",
  published: "Đã đăng",
  completed: "Hoàn tất",
  failed: "Lỗi",
  queued: "Trong hàng đợi",
  running: "Đang chạy",
  cancelled: "Đã huỷ",
  pending: "Chờ xử lý",
  submitted: "Đã nộp",
  approved: "Đã duyệt",
  changes_requested: "Yêu cầu sửa",
  blocked: "Bị chặn",
  generated: "Đã tạo",
  never_generated: "Chưa tạo",
  regenerated: "Tạo lại",
  pass: "Đạt",
  fail: "Không đạt",
};

export function labelFor(value: string | null | undefined): string {
  if (!value) return "chưa có";
  return statusLabels[value] ?? value.replaceAll("_", " ");
}

const jobKindLabels: Record<string, string> = {
  rewrite: "Viết lời",
  storyboard: "Chia scene",
  assets: "Chuẩn bị asset",
  audio: "Giọng đọc",
  video: "Render video",
  assemble: "Dựng master",
  publish: "Ghi nhận đăng",
};

export function labelForJob(kind: string | null | undefined): string {
  if (!kind) return "không rõ job";
  return jobKindLabels[kind] ?? kind.replaceAll("_", " ");
}

export function toneForStatus(status: string | null | undefined): Tone {
  if (!status) return "idle";
  if (["failed", "fail", "cancelled"].includes(status)) return "bad";
  if (status.startsWith("awaiting_")) return "warn";
  if (status === "running" || status === "queued") return "warn";
  if (["published", "final_approved", "completed", "approved", "pass", "ready"].includes(status)) return "ok";
  return "idle";
}

export function toneForLevel(level: string | null | undefined): Tone {
  if (!level) return "idle";
  if (["error", "critical", "failed"].includes(level)) return "bad";
  if (["warning", "warn"].includes(level)) return "warn";
  return "idle";
}

export function stamp(value?: string | null): string {
  if (!value) return "chưa ghi nhận";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return String(value);
  return date.toLocaleString("vi-VN", { dateStyle: "short", timeStyle: "medium" });
}

export function shortStamp(value?: string | null): string {
  if (!value) return "--:--";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "--:--";
  return date.toLocaleTimeString("vi-VN", { hour: "2-digit", minute: "2-digit", second: "2-digit" });
}

export function clockDelay(iso: string | null | undefined): string {
  if (!iso) return "chưa";
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return "chưa";
  return `${Math.max(0, Math.round((Date.now() - date.getTime()) / 1000))}s trước`;
}

export function progressOf(value?: number | null): number {
  if (typeof value !== "number" || Number.isNaN(value)) return 0;
  return Math.max(0, Math.min(100, value));
}
